//! Lifetime ownership only. Permissions remain those of the installed native engine.
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
};

pub(super) struct OwnedProcess {
    child: Option<Child>,
    #[cfg(windows)]
    job: windows::Win32::Foundation::HANDLE,
    #[cfg(any(windows, target_os = "macos"))]
    job_name: String,
    #[cfg(any(windows, target_os = "macos"))]
    remote: Option<(std::net::TcpStream, std::io::BufReader<std::net::TcpStream>)>,
}

unsafe impl Send for OwnedProcess {}

impl OwnedProcess {
    #[cfg(windows)]
    pub fn from_owner(job_name: &str, writer: std::net::TcpStream, reader: std::io::BufReader<std::net::TcpStream>) -> Result<Self, String> {
        use windows::{core::PCWSTR, Win32::System::JobObjects::OpenJobObjectW};
        if !job_name.starts_with("Local\\LingerSession-") || job_name.len() > 240 { return Err("invalid_native_job_proof".into()); }
        let wide: Vec<_> = job_name.encode_utf16().chain(Some(0)).collect();
        // JOB_OBJECT_QUERY | JOB_OBJECT_TERMINATE. The independent guardian
        // owns the lifetime handle; this handle preserves explicit stop/proof.
        let job = unsafe { OpenJobObjectW(0x0004 | 0x0008, false, PCWSTR(wide.as_ptr())) }.map_err(|e| e.to_string())?;
        Ok(Self { child: None, job, job_name: job_name.into(), remote: Some((writer,reader)) })
    }
    #[cfg(target_os = "macos")]
    pub fn from_owner(
        scope: &str,
        writer: std::net::TcpStream,
        reader: std::io::BufReader<std::net::TcpStream>,
    ) -> Result<Self, String> {
        if !crate::session_autonomy::macos_writer::is_scope(scope) {
            return Err("invalid_native_job_proof".into());
        }
        Ok(Self {
            child: None,
            job_name: scope.into(),
            remote: Some((writer, reader)),
        })
    }
    #[cfg(target_os = "macos")]
    pub fn has_scope(&self) -> bool {
        !self.job_name.is_empty()
    }
    pub fn streams(&mut self) -> Result<(Box<dyn Write + Send>, Box<dyn Read + Send>), String> {
        #[cfg(any(windows, target_os = "macos"))]
        if let Some((writer, reader)) = self.remote.take() {
            return Ok((Box::new(writer), Box::new(reader)));
        }
        let child = self.child.as_mut().ok_or("静默引擎未启动")?;
        let input = child.stdin.take().ok_or("静默引擎输入不可用")?;
        let output = child.stdout.take().ok_or("静默引擎输出不可用")?;
        Ok((Box::new(input), Box::new(output)))
    }
    pub fn spawn(command: &mut Command) -> Result<Self, String> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::{io::AsRawHandle, process::CommandExt};
            use windows::Win32::{Foundation::*, System::{JobObjects::*, Threading::*, Diagnostics::ToolHelp::*}};
            command.creation_flags(0x08000000 | 0x00000004);
            let mut child = command.spawn().map_err(|e| format!("启动静默引擎失败：{e}"))?;
            let job_name=format!("Local\\LingerSession-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e|e.to_string())?.as_nanos());
            let job_wide:Vec<u16>=job_name.encode_utf16().chain(Some(0)).collect();
            let result = (|| unsafe {
                let job = CreateJobObjectW(None, windows::core::PCWSTR(job_wide.as_ptr())).map_err(|e| e.to_string())?;
                let attached = (|| {
                    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                    SetInformationJobObject(job, JobObjectExtendedLimitInformation,
                        (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(), std::mem::size_of_val(&limits) as u32)
                        .map_err(|e| e.to_string())?;
                    AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())).map_err(|e| e.to_string())?;
                    let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).map_err(|e| e.to_string())?;
                    let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
                    let mut next = Thread32First(snapshot, &mut entry);
                    let mut thread = None;
                    while next.is_ok() {
                        if entry.th32OwnerProcessID == child.id() {
                            thread = Some(OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID).map_err(|e| e.to_string()));
                            break;
                        }
                        next = Thread32Next(snapshot, &mut entry);
                    }
                    let _ = CloseHandle(snapshot);
                    let thread = thread.ok_or("找不到静默引擎主线程")??;
                    let resumed = ResumeThread(thread);
                    let _ = CloseHandle(thread);
                    if resumed == u32::MAX { return Err("恢复静默引擎主线程失败".to_string()); }
                    Ok(())
                })();
                if let Err(error) = attached { let _ = CloseHandle(job); return Err(error); }
                Ok(job)
            })();
            match result {
                Ok(job) => Ok(Self { child: Some(child), job, job_name, remote: None }),
                Err(error) => { let _ = child.kill(); let _ = child.wait(); Err(error) }
            }
        }
        #[cfg(not(windows))]
        {
            Ok(Self {
                child: Some(command.spawn().map_err(|e| e.to_string())?),
                #[cfg(target_os = "macos")]
                job_name: String::new(),
                #[cfg(target_os = "macos")]
                remote: None,
            })
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn job_name(&self) -> Option<&str> {
        (!self.job_name.is_empty()).then_some(self.job_name.as_str())
    }
    pub fn stop_and_confirm(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        if self.has_scope() {
            let stopped = crate::session_autonomy::macos_writer::stop_background(&self.job_name)
                .unwrap_or(false);
            if stopped {
                self.job_name.clear();
            }
            return stopped;
        }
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
        #[cfg(not(windows))]
        {
            false
        } // No process-tree proof on unimplemented platforms.
    }

    pub fn stop(&mut self) {
        #[cfg(target_os = "macos")]
        if self.has_scope() {
            self.stop_and_confirm();
            return;
        }
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::System::JobObjects::TerminateJobObject(self.job, 1);
        }
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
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

pub fn named_job_drained(name:&str)->Result<bool,String>{
    #[cfg(target_os = "macos")]
    if crate::session_autonomy::macos_writer::is_scope(name) {
        return crate::session_autonomy::macos_writer::drained(name);
    }
    if !name.starts_with("Local\\LingerSession-") || name.len()>240{return Err("invalid_native_job_proof".into());}
    #[cfg(windows)]
    {
        use windows::{core::PCWSTR,Win32::{Foundation::*,System::JobObjects::*}};
        let wide:Vec<u16>=name.encode_utf16().chain(Some(0)).collect();
        let handle=match unsafe{OpenJobObjectW(0x0004,false,PCWSTR(wide.as_ptr()))}{
            Ok(handle)=>handle,
            Err(error) if error.code()==windows::core::HRESULT::from_win32(ERROR_FILE_NOT_FOUND.0)=>return Ok(true),
            Err(error)=>return Err(error.to_string()),
        };
        let mut info=JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let result=unsafe{QueryInformationJobObject(Some(handle),JobObjectBasicAccountingInformation,
            (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),std::mem::size_of_val(&info) as u32,None)};
        unsafe{let _=CloseHandle(handle);}
        result.map_err(|e|e.to_string())?;Ok(info.ActiveProcesses==0)
    }
    #[cfg(not(windows))]
    {Err("native_job_proof_unavailable".into())}
}
