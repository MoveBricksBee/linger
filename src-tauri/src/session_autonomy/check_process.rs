//! Lifetime ownership only. Permissions remain those of the installed native engine.
#[cfg(not(target_os = "macos"))]
use std::process::Child;
use std::process::{Command, Stdio};

pub struct OwnedProcess {
    #[cfg(not(target_os = "macos"))]
    child: Child,
    #[cfg(target_os = "macos")]
    tracked: super::macos_writer::Process,
    #[cfg(windows)]
    job: windows::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    job_name: String,
}

unsafe impl Send for OwnedProcess {}

impl OwnedProcess {
    pub fn spawn(
        command: &mut Command,
        record: &std::path::Path,
        output: &std::path::Path,
        errors: &std::path::Path,
    ) -> Result<Self, String> {
        command.stdin(Stdio::null());
        #[cfg(not(target_os = "macos"))]
        let _ = (output, errors);
        #[cfg(windows)]
        {
            use std::os::windows::{io::AsRawHandle, process::CommandExt};
            use windows::Win32::{
                Foundation::*,
                System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
            };
            command.creation_flags(0x08000000 | 0x00000004);
            let mut child = command
                .spawn()
                .map_err(|e| format!("启动静默引擎失败：{e}"))?;
            let job_name = format!(
                "Local\\LingerSession-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos()
            );
            let job_wide: Vec<u16> = job_name.encode_utf16().chain(Some(0)).collect();
            let result = (|| unsafe {
                let job = CreateJobObjectW(None, windows::core::PCWSTR(job_wide.as_ptr()))
                    .map_err(|e| e.to_string())?;
                let attached = (|| {
                    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                    SetInformationJobObject(
                        job,
                        JobObjectExtendedLimitInformation,
                        (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                        std::mem::size_of_val(&limits) as u32,
                    )
                    .map_err(|e| e.to_string())?;
                    AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()))
                        .map_err(|e| e.to_string())?;
                    {
                        use std::io::Write;
                        let mut proof = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(record)
                            .map_err(|e| e.to_string())?;
                        let bytes = serde_json::to_vec(
                            &serde_json::json!({"jobName":job_name,"ownerPid":std::process::id()}),
                        )
                        .map_err(|e| e.to_string())?;
                        proof
                            .write_all(&bytes)
                            .and_then(|_| proof.sync_all())
                            .map_err(|e| e.to_string())?;
                    }
                    let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)
                        .map_err(|e| e.to_string())?;
                    let mut entry = THREADENTRY32 {
                        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
                        ..Default::default()
                    };
                    let mut next = Thread32First(snapshot, &mut entry);
                    let mut thread = None;
                    while next.is_ok() {
                        if entry.th32OwnerProcessID == child.id() {
                            thread = Some(
                                OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)
                                    .map_err(|e| e.to_string()),
                            );
                            break;
                        }
                        next = Thread32Next(snapshot, &mut entry);
                    }
                    let _ = CloseHandle(snapshot);
                    let thread = thread.ok_or("找不到静默引擎主线程")??;
                    let resumed = ResumeThread(thread);
                    let _ = CloseHandle(thread);
                    if resumed == u32::MAX {
                        return Err("恢复静默引擎主线程失败".to_string());
                    }
                    Ok(())
                })();
                if let Err(error) = attached {
                    let _ = CloseHandle(job);
                    return Err(error);
                }
                Ok(job)
            })();
            match result {
                Ok(job) => Ok(Self {
                    child,
                    job,
                    job_name,
                }),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    Err(error)
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            use std::io::Write;
            let tracked = super::macos_writer::Process::spawn(
                command,
                super::macos_writer::Io::Check {
                    output: output.to_owned(),
                    errors: errors.to_owned(),
                },
                |name| {
                    let mut file = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(record)
                        .map_err(|e| e.to_string())?;
                    let bytes = serde_json::to_vec(
                        &serde_json::json!({"jobName":name,"ownerPid":std::process::id()}),
                    )
                    .map_err(|e| e.to_string())?;
                    file.write_all(&bytes)
                        .and_then(|_| file.sync_all())
                        .map_err(|e| e.to_string())?;
                    // Persist the directory entry as well as the scope before
                    // the verification command can start.
                    std::fs::File::open(
                        record
                            .parent()
                            .ok_or("macos_writer_record_parent_missing")?,
                    )
                    .and_then(|directory| directory.sync_all())
                    .map_err(|e| e.to_string())
                },
            )?;
            Ok(Self { tracked })
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            Ok(Self {
                child: command.spawn().map_err(|e| e.to_string())?,
            })
        }
    }
    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        #[cfg(target_os = "macos")]
        {
            self.tracked.try_wait()
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.child.try_wait()
        }
    }

    #[allow(dead_code)]
    pub fn job_name(&self) -> Option<&str> {
        #[cfg(windows)]
        {
            Some(&self.job_name)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
    pub fn stop_and_confirm(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        return self.tracked.stop_and_confirm();
        #[cfg(not(target_os = "macos"))]
        self.stop();
        #[cfg(windows)]
        {
            use windows::Win32::System::JobObjects::*;
            let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
                let result = unsafe {
                    QueryInformationJobObject(
                        Some(self.job),
                        JobObjectBasicAccountingInformation,
                        (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                        std::mem::size_of_val(&info) as u32,
                        None,
                    )
                };
                if result.is_err() {
                    return false;
                }
                if info.ActiveProcesses == 0 {
                    return true;
                }
                if std::time::Instant::now() >= until {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            false
        } // No process-tree proof on unimplemented platforms.
    }

    pub fn stop(&mut self) {
        #[cfg(target_os = "macos")]
        self.tracked.stop_and_confirm();
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::System::JobObjects::TerminateJobObject(self.job, 1);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Drop for OwnedProcess {
    fn drop(&mut self) {
        self.stop();
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.job);
        }
    }
}

pub fn named_job_drained(name: &str) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    if super::macos_writer::is_scope(name) {
        return super::macos_writer::drained(name);
    }
    if !name.starts_with("Local\\LingerSession-") || name.len() > 240 {
        return Err("invalid_native_job_proof".into());
    }
    #[cfg(windows)]
    {
        use windows::{
            core::PCWSTR,
            Win32::{Foundation::*, System::JobObjects::*},
        };
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let handle = match unsafe { OpenJobObjectW(0x0004, false, PCWSTR(wide.as_ptr())) } {
            Ok(handle) => handle,
            Err(error)
                if error.code() == windows::core::HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0) =>
            {
                return Ok(true)
            }
            Err(error) => return Err(error.to_string()),
        };
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let result = unsafe {
            QueryInformationJobObject(
                Some(handle),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of_val(&info) as u32,
                None,
            )
        };
        unsafe {
            let _ = CloseHandle(handle);
        }
        result.map_err(|e| e.to_string())?;
        Ok(info.ActiveProcesses == 0)
    }
    #[cfg(not(windows))]
    {
        Err("native_job_proof_unavailable".into())
    }
}
