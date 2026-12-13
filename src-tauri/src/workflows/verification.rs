use super::Result;
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Read},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const LOG_LIMIT: usize = 1024 * 1024;
const LOG_DRAIN_GRACE: Duration = Duration::from_secs(1);
const POLL_DELAY: Duration = Duration::from_millis(20);

trait LogPipe: Read {
    fn prepare(&self) -> io::Result<()> { Ok(()) }
    fn read_ready(&mut self, buffer: &mut [u8]) -> io::Result<usize>;
}

#[cfg(unix)]
impl<T: Read + std::os::fd::AsFd> LogPipe for T {
    fn prepare(&self) -> io::Result<()> {
        let flags = rustix::fs::fcntl_getfl(self)?;
        rustix::fs::fcntl_setfl(self, flags | rustix::fs::OFlags::NONBLOCK)?;
        Ok(())
    }
    fn read_ready(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.read(buffer)
    }
}

#[cfg(windows)]
impl<T: Read + std::os::windows::io::AsRawHandle> LogPipe for T {
    fn read_ready(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        extern "system" {
            fn PeekNamedPipe(
                pipe: *mut c_void, buffer: *mut c_void, size: u32, read: *mut u32,
                available: *mut u32, left: *mut u32,
            ) -> i32;
        }
        let mut available = 0;
        // Only this reader owns the read end. With bytes already available,
        // its synchronous read cannot wait for a descendant to write more.
        let available_ok = unsafe {
            PeekNamedPipe(self.as_raw_handle(), std::ptr::null_mut(), 0,
                std::ptr::null_mut(), &mut available, std::ptr::null_mut())
        };
        if available_ok == 0 {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(109 | 232) => Ok(0), // ERROR_BROKEN_PIPE / ERROR_NO_DATA
                _ => Err(error),
            };
        }
        if available == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let ready = buffer.len().min(available as usize);
        self.read(&mut buffer[..ready])
    }
}

#[derive(Default)]
struct LogCapture {
    bytes: Vec<u8>,
    eof: bool,
}

impl LogCapture {
    fn drain(&mut self, pipe: &mut impl LogPipe) -> io::Result<()> {
        if self.eof { return Ok(()); }
        let mut chunk = [0; 8192];
        // Bound each pass so a constantly-writing verifier cannot starve the
        // other pipe, the stop hook or the deadline.
        for _ in 0..16 {
            match pipe.read_ready(&mut chunk) {
                Ok(0) => { self.eof = true; break; }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
                Ok(n) => {
                    let keep = n.min(LOG_LIMIT - self.bytes.len());
                    self.bytes.extend_from_slice(&chunk[..keep]);
                }
            }
        }
        Ok(())
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn command_exited(child: &Child) -> io::Result<bool> {
    use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};
    let pid = Pid::from_raw(child.id() as i32).ok_or(io::ErrorKind::InvalidInput)?;
    // Leave the leader unreaped. This reserves its PID/PGID even if only a
    // grandchild still owns a write end, so cleanup cannot signal a reused ID.
    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    match waitid(WaitId::Pid(pid), options) {
        Ok(status) => Ok(status.is_some()),
        Err(rustix::io::Errno::INTR) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn stop_owned_verifier(child: &mut Child, exited: bool) {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    #[cfg(windows)]
    if !exited {
        use std::os::windows::process::CommandExt;
        let mut kill = Command::new("taskkill.exe");
        kill.args(["/PID", &child.id().to_string(), "/T", "/F"]);
        kill.creation_flags(0x08000000);
        let _ = kill.output();
    }
    if !exited {
        let _ = child.kill();
    }
    let _ = child.wait();
}

pub fn detect(workspace: &Path) -> Vec<Vec<String>> {
    if workspace.join("Cargo.toml").is_file() {
        return vec![vec!["cargo".into(), "test".into()]];
    }
    if let Ok(raw) = fs::read(workspace.join("package.json")) {
        if serde_json::from_slice::<Value>(&raw)
            .ok()
            .and_then(|v| v.pointer("/scripts/test").cloned())
            .and_then(|v| v.as_str().map(str::to_string))
            .is_some()
        {
            return vec![vec!["npm".into(), "test".into()]];
        }
    }
    if workspace.join("pytest.ini").is_file()
        || workspace.join("tests").is_dir() && workspace.join("pyproject.toml").is_file()
    {
        return vec![vec!["python".into(), "-m".into(), "pytest".into()]];
    }
    vec![]
}
pub fn run(
    workspace: &Path,
    snapshot: &str,
    commands: &[Vec<String>],
    timeout: Option<Duration>,
    stop: impl Fn() -> bool,
) -> Result<Value> {
    let selected = if commands.is_empty() {
        detect(workspace)
    } else {
        commands.to_vec()
    };
    let mut evidence = Vec::new();
    let started = Instant::now();
    for argv in &selected {
        if argv.is_empty() || argv[0].trim().is_empty() {
            return Err("invalid_verification_command".into());
        }
        if stop() {
            return Err("verification_stopped".into());
        }
        if timeout.is_some_and(|limit| started.elapsed() >= limit) {
            evidence.push(json!({"argv":argv,"status":"failed","exitCode":null,"interrupted":true,"error":"workflow_timeout"}));
            break;
        }
        let mut cmd = if cfg!(windows) && matches!(argv[0].as_str(), "npm" | "pnpm" | "yarn") {
            let mut c = Command::new("cmd.exe");
            c.arg("/d").arg("/c").arg(format!("{}.cmd", argv[0]));
            // Only fixed package-manager test commands use cmd. Arbitrary shell
            // fragments must be explicitly configured as PowerShell arguments.
            if argv
                .iter()
                .skip(1)
                .any(|s| s.contains(['&', '|', '>', '<', '^', '%', '\n', '\r', '"']))
            {
                return Err("unsafe_package_test_arguments".into());
            }
            c
        } else {
            Command::new(&argv[0])
        };
        cmd.args(&argv[1..])
            .current_dir(workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        // Verifiers commonly run shell/package-manager subprocesses that
        // inherit the pipes. Killing only their parent leaves the readers hung.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let begin = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(error) => {
                evidence.push(json!({"argv":argv,"status":"failed","exitCode":null,"error":error.to_string()}));
                break;
            }
        };
        let mut stdout_pipe = child.stdout.take().expect("verifier stdout must be piped");
        let mut stderr_pipe = child.stderr.take().expect("verifier stderr must be piped");
        let mut stdout = LogCapture::default();
        let mut stderr = LogCapture::default();
        let mut exited_at = None;
        let prepared = stdout_pipe.prepare().and_then(|()| stderr_pipe.prepare());
        let pipes_ready = prepared.is_ok();
        let mut problem = prepared.err().map(|error| format!("verification_log_pipes: {error}"));
        let mut code = None;
        let mut interrupted = false;
        let mut exited = false;
        loop {
            let observation = {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                { command_exited(&child) }
                #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                { child.try_wait().map(|status| status.is_some()) }
            };
            match observation {
                Ok(seen) => exited = seen,
                // No verified child scope remains if waitid fails (e.g. ECHILD).
                Err(error) => {
                    problem = Some(format!("verification_child_status: {error}"));
                    break;
                }
            }
            if pipes_ready {
                if let Err(error) = stdout.drain(&mut stdout_pipe).and_then(|()| stderr.drain(&mut stderr_pipe)) {
                    problem = Some(format!("verification_log_pipes: {error}"));
                }
            }
            if exited && stdout.eof && stderr.eof && problem.is_none() {
                code = child.wait().map_err(|error| error.to_string())?.code();
                break;
            }
            if stop() {
                problem = Some("verification_stopped".into());
            } else if timeout.is_some_and(|limit| started.elapsed() >= limit) {
                problem = Some("workflow_timeout".into());
            } else if exited && exited_at.get_or_insert_with(Instant::now).elapsed() >= LOG_DRAIN_GRACE {
                problem = Some("verification_log_drain_timeout".into());
            }
            if problem.is_some() {
                interrupted = true;
                stop_owned_verifier(&mut child, exited);
                if pipes_ready {
                    let _ = stdout.drain(&mut stdout_pipe);
                    let _ = stderr.drain(&mut stderr_pipe);
                }
                break;
            }
            thread::sleep(POLL_DELAY);
        }
        let passed = code == Some(0) && !interrupted && problem.is_none();
        let mut result = json!({"argv":argv,"status":if passed {"passed"} else {"failed"},
            "exitCode":code,"interrupted":interrupted,"durationMs":begin.elapsed().as_millis() as u64,
            "stdout":stdout.text(),"stderr":stderr.text(),"logLimitBytes":LOG_LIMIT});
        if let Some(error) = problem { result["error"] = json!(error); }
        evidence.push(result);
        if !passed { break; }
    }
    Ok(
        json!({"snapshotId":snapshot,"status":if evidence.is_empty(){"not_run"}else if evidence.iter().all(|e|e["status"]=="passed"){"passed"}else{"failed"},"commands":evidence}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn verification_timeout_reaps_owned_descendants_before_joining_logs() {
        let workspace = tempfile::tempdir().unwrap();
        let argv = vec!["/bin/sh".into(), "-c".into(), "/bin/sleep 5 & wait".into()];
        let started = Instant::now();
        let result = run(workspace.path(), "snap", &[argv], Some(Duration::from_millis(500)), || false)
            .unwrap();
        assert_eq!(result["commands"][0]["interrupted"], true);
        assert!(started.elapsed() < Duration::from_secs(4), "descendant held the logs open");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn verification_drains_logs_within_deadline_after_leader_exits() {
        let workspace = tempfile::tempdir().unwrap();
        let argv = vec!["/bin/sh".into(), "-c".into(), "printf ready; /bin/sleep 5 & exit 0".into()];
        for (limit, expected) in [
            (Some(Duration::from_millis(350)), "workflow_timeout"),
            (None, "verification_log_drain_timeout"),
        ] {
            let started = Instant::now();
            let result = run(workspace.path(), "snap", &[argv.clone()], limit, || false).unwrap();
            let command = &result["commands"][0];
            assert_eq!(command["status"], "failed");
            assert_eq!(command["interrupted"], true);
            assert_eq!(command["error"], expected);
            assert_eq!(command["stdout"], "ready");
            assert!(started.elapsed() < Duration::from_secs(4), "open pipes stalled verification");
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn verification_honors_manual_stop_while_draining_inherited_logs() {
        let workspace = tempfile::tempdir().unwrap();
        let argv = vec!["/bin/sh".into(), "-c".into(), "printf ready; /bin/sleep 5 & exit 0".into()];
        let started = Instant::now();
        let result = run(workspace.path(), "snap", &[argv], None,
            || started.elapsed() >= Duration::from_millis(350)).unwrap();
        assert_eq!(result["commands"][0]["error"], "verification_stopped");
        assert_eq!(result["commands"][0]["stdout"], "ready");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn records_real_exit_codes_and_does_not_call_missing_tests_passed() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-check-test-"));
        fs::create_dir(&dir).unwrap();
        assert_eq!(
            run(&dir, "snap", &[], None, || false).unwrap()["status"],
            "not_run"
        );
        let command = vec![vec!["git".into(), "--version".into()]];
        assert_eq!(run(&dir, "snap", &command, None, || false).unwrap()["status"], "passed");
        let expired = run(&dir, "snap", &command, Some(Duration::ZERO), || false).unwrap();
        assert_eq!(expired["commands"][0]["error"], "workflow_timeout");
        assert_eq!(run(&dir, "snap", &command, None, || true).unwrap_err(), "verification_stopped");
        let result = run(
            &dir,
            "snap",
            &[vec!["git".into(), "--definitely-not-valid".into()]],
            Some(Duration::from_secs(5)),
            || false,
        )
        .unwrap();
        assert_eq!(result["status"], "failed");
        assert_ne!(result["commands"][0]["exitCode"], 0);
        fs::remove_dir(dir).unwrap();
    }
}
