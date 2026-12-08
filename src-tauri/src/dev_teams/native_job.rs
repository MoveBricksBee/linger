//! A suspended owned child is assigned before it can execute or spawn descendants.
use super::Result;
use std::{
    io::{Read, Write},
    process::{Command, ExitStatus},
};
#[cfg(target_os = "macos")]
use crate::session_autonomy::macos_writer;

pub(super) type Input = Box<dyn Write + Send>;
type Output = Box<dyn Read + Send>;

fn owner_prefix(pid: u32, stamp: u64) -> String {
    if cfg!(target_os = "macos") {
        format!("MacLingerTeamJob-{pid}-{stamp:x}:")
    } else {
        format!("Local\\LingerNativeJob-{pid}-{stamp:x}-")
    }
}

pub(super) fn matches_owner(name: &str, pid: u32, stamp: u64) -> bool {
    if name.len() > 200 || !name.starts_with(&owner_prefix(pid, stamp)) {
        return false;
    }
    #[cfg(target_os = "macos")]
    return name.split_once(':').is_some_and(|(_, scope)| macos_writer::is_scope(scope));
    #[cfg(not(target_os = "macos"))]
    name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'\\' | b'-' | b'_'))
}
#[cfg(windows)]
mod windows_job {
    use super::Result;
    use std::{
        os::windows::io::AsRawHandle,
        process::Child,
        sync::atomic::{AtomicU64, Ordering},
    };
    use windows::{
        core::{HRESULT, PCWSTR},
        Win32::{
            Foundation::{
                CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS,
                ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, FILETIME, HANDLE,
            },
            System::{
                Diagnostics::ToolHelp::*,
                JobObjects::*,
                Threading::{
                    GetCurrentProcess, GetProcessTimes, OpenThread, ResumeThread,
                    THREAD_SUSPEND_RESUME,
                },
            },
        },
    };
    const JOB_OBJECT_QUERY_ACCESS: u32 = 0x0004;
    static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

    pub(super) fn owner_stamp() -> Result<(u32, u64)> {
        unsafe {
            let mut created = FILETIME::default();
            let mut exited = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
            .map_err(|e| e.to_string())?;
            let created =
                (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
            Ok((std::process::id(), created))
        }
    }
    fn unique_name() -> Result<String> {
        let (pid, created) = owner_stamp()?;
        let next = NEXT_JOB
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(1)
            })
            .map_err(|_| "team_native_job_name_exhausted")?;
        Ok(format!("{}{next:x}", super::owner_prefix(pid, created)))
    }
    fn wide_name(name: &str) -> Result<Vec<u16>> {
        if name.is_empty() || name.contains('\0') {
            return Err("team_native_job_name_invalid".into());
        }
        Ok(name.encode_utf16().chain(Some(0)).collect())
    }
    fn active(handle: HANDLE) -> Result<u32> {
        unsafe {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            QueryInformationJobObject(
                Some(handle),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of_val(&info) as u32,
                None,
            )
            .map_err(|e| e.to_string())?;
            Ok(info.ActiveProcesses)
        }
    }
    pub(super) fn is_drained(name: &str) -> Result<bool> {
        let wide = wide_name(name)?;
        unsafe {
            let handle = match OpenJobObjectW(JOB_OBJECT_QUERY_ACCESS, false, PCWSTR(wide.as_ptr()))
            {
                Ok(handle) => handle,
                Err(error) if error.code() == HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0) => {
                    return Ok(true);
                }
                Err(error) => return Err(format!("team_native_job_query: {error}")),
            };
            let result = active(handle).map(|count| count == 0);
            let _ = CloseHandle(handle);
            result
        }
    }
    pub(super) struct Job {
        handle: HANDLE,
        name: String,
        registration: Option<super::super::window_lease::Registration>,
    }
    unsafe impl Send for Job {}
    impl Job {
        fn create(name: String) -> Result<Self> {
            let wide = wide_name(&name)?;
            unsafe {
                SetLastError(ERROR_SUCCESS);
                let handle =
                    CreateJobObjectW(None, PCWSTR(wide.as_ptr())).map_err(|e| e.to_string())?;
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(handle);
                    return Err("team_native_job_already_exists".into());
                }
                Ok(Self {
                    handle,
                    name,
                    registration: None,
                })
            }
        }
        pub(super) fn new(child: &Child) -> Result<Self> {
            unsafe {
                let name = unique_name()?;
                let mut job = Self::create(name.clone())?;
                let handle = job.handle;
                let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                    | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                    | JOB_OBJECT_LIMIT_JOB_MEMORY;
                limits.BasicLimitInformation.ActiveProcessLimit = 128;
                limits.JobMemoryLimit = 2 * 1024 * 1024 * 1024;
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&limits) as u32,
                )
                .map_err(|e| e.to_string())?;
                // This Job owns the native host's lifetime, not its permission boundary.
                // UI restrictions on an outer Job prevent MXC's nested sandbox launch
                // (CreateProcessW ERROR_NOT_SUPPORTED). MXC applies command permissions.
                AssignProcessToJobObject(handle, HANDLE(child.as_raw_handle()))
                    .map_err(|e| e.to_string())?;
                job.registration = super::super::window_lease::register_native_job(&name)?;
                let snapshot =
                    CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).map_err(|e| e.to_string())?;
                let mut entry = THREADENTRY32 {
                    dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
                    ..Default::default()
                };
                let mut found = false;
                let mut next = Thread32First(snapshot, &mut entry);
                while next.is_ok() {
                    if entry.th32OwnerProcessID == child.id() {
                        let thread = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)
                            .map_err(|e| e.to_string());
                        let _ = CloseHandle(snapshot);
                        let thread = thread?;
                        let status = ResumeThread(thread);
                        let _ = CloseHandle(thread);
                        if status == u32::MAX {
                            return Err("team_native_resume_failed".into());
                        }
                        found = true;
                        break;
                    }
                    next = Thread32Next(snapshot, &mut entry);
                }
                if !found {
                    let _ = CloseHandle(snapshot);
                    return Err("team_native_primary_thread_missing".into());
                }
                Ok(job)
            }
        }
        pub(super) fn terminate(&self) -> Result<()> {
            unsafe { TerminateJobObject(self.handle, 1).map_err(|e| e.to_string()) }
        }
        pub(super) fn active(&self) -> Result<u32> {
            active(self.handle).map_err(|error| format!("{}: {error}", self.name))
        }
        pub(super) fn complete(&mut self) -> Result<()> {
            if let Some(registration) = self.registration.take() {
                registration.complete()?;
            }
            Ok(())
        }
    }
    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn owner_stamp_is_stable_and_names_are_unique() {
            let (pid, created) = owner_stamp().unwrap();
            assert_eq!(pid, std::process::id());
            assert!(created > 0);
            assert_eq!(owner_stamp().unwrap(), (pid, created));
            let first = unique_name().unwrap();
            let second = unique_name().unwrap();
            assert!(first.starts_with(&format!("Local\\LingerNativeJob-{pid}-")));
            assert_ne!(first, second);
        }

        #[test]
        fn named_empty_and_destroyed_jobs_are_drained_and_existing_names_are_rejected() {
            let name = unique_name().unwrap();
            let job = Job::create(name.clone()).unwrap();
            assert!(is_drained(&name).unwrap());
            assert!(matches!(
                Job::create(name.clone()),
                Err(error) if error == "team_native_job_already_exists"
            ));
            drop(job);
            assert!(is_drained(&name).unwrap());
        }

        #[test]
        fn invalid_names_and_wrong_object_types_fail_closed() {
            assert!(is_drained("").is_err());
            assert!(is_drained("Local\\LingerNativeJob-null\0suffix").is_err());
            let name = unique_name().unwrap();
            let wide = wide_name(&name).unwrap();
            unsafe {
                let event = windows::Win32::System::Threading::CreateEventW(
                    None,
                    false,
                    false,
                    PCWSTR(wide.as_ptr()),
                )
                .unwrap();
                let result = is_drained(&name);
                let _ = CloseHandle(event);
                assert!(result.is_err());
            }
        }

        #[test]
        fn active_owned_job_is_not_drained_until_stop() {
            let mut command = std::process::Command::new("cmd.exe");
            command.args(["/C", "ping -n 60 127.0.0.1 > NUL"]);
            let mut owned = super::super::OwnedChild::spawn(&mut command).unwrap();
            let name = owned.job.name.clone();
            assert!(!is_drained(&name).unwrap());
            owned.stop().unwrap();
            assert!(is_drained(&name).unwrap());
            drop(owned);
            assert!(is_drained(&name).unwrap());
        }
    }
}
pub(super) fn is_drained(name: &str) -> Result<bool> {
    #[cfg(windows)]
    return windows_job::is_drained(name);
    #[cfg(target_os = "macos")]
    return macos_writer::drained(name.split_once(':').ok_or("team_native_job_name_invalid")?.1);
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = name;
        Err("team_native_platform_not_certified".into())
    }
}
pub(super) fn owner_stamp() -> Result<(u32, u64)> {
    #[cfg(windows)]
    return windows_job::owner_stamp();
    #[cfg(target_os = "macos")]
    return macos_writer::owner_stamp();
    #[cfg(not(any(windows, target_os = "macos")))]
    Err("team_native_platform_not_certified".into())
}
pub(super) struct OwnedChild {
    #[cfg(windows)]
    child: std::process::Child,
    #[cfg(windows)]
    job: windows_job::Job,
    #[cfg(target_os = "macos")]
    child: macos_writer::Process,
    #[cfg(target_os = "macos")]
    registration: Option<super::window_lease::Registration>,
    #[cfg(target_os = "macos")]
    input_shutdown: Option<std::os::unix::net::UnixStream>,
}
impl OwnedChild {
    pub(super) fn spawn(command: &mut Command) -> Result<Self> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000 | 0x4);
            let mut child = command
                .spawn()
                .map_err(|e| format!("team_native_start: {e}"))?;
            match windows_job::Job::new(&child) {
                Ok(job) => Ok(Self { child, job }),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    Err(error)
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            let (pid, stamp) = owner_stamp()?;
            let prefix = owner_prefix(pid, stamp);
            let mut registration = None;
            let child = macos_writer::Process::spawn(command, macos_writer::Io::Rpc, |scope| {
                registration = super::window_lease::register_native_job(&format!("{prefix}{scope}"))?;
                Ok(())
            })?;
            Ok(Self { child, registration, input_shutdown: None })
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = command;
            Err("team_native_platform_not_certified".into())
        }
    }

    pub(super) fn take_streams(&mut self) -> Result<(Input, Output, Option<Output>)> {
        #[cfg(windows)]
        {
            let input = self.child.stdin.take().ok_or("team_native_input")?;
            let output = self.child.stdout.take().ok_or("team_native_output")?;
            let errors = self.child.stderr.take().map(|stream| Box::new(stream) as Output);
            Ok((Box::new(input), Box::new(output), errors))
        }
        #[cfg(target_os = "macos")]
        {
            let (input, output) = self.child.take_io()?;
            self.input_shutdown = Some(input.try_clone().map_err(|e| e.to_string())?);
            Ok((Box::new(input), Box::new(output), None))
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        Err("team_native_platform_not_certified".into())
    }

    pub(super) fn close_input(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(input) = self.input_shutdown.take() {
            let _ = input.shutdown(std::net::Shutdown::Write);
        }
    }

    pub(super) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        #[cfg(any(windows, target_os = "macos"))]
        return self.child.try_wait();
        #[cfg(not(any(windows, target_os = "macos")))]
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }

    pub(super) fn stop(&mut self) -> Result<()> {
        #[cfg(windows)]
        {
            self.job.terminate()?;
            let _ = self.child.wait();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while self.job.active()? != 0 {
                if std::time::Instant::now() >= deadline {
                    return Err("team_native_job_not_drained".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            self.job.complete()?;
        }
        #[cfg(target_os = "macos")]
        {
            self.close_input();
            if !self.child.stop_and_confirm() {
                return Err("team_native_job_not_drained".into());
            }
            if let Some(registration) = self.registration.take() {
                registration.complete()?;
            }
        }
        Ok(())
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
