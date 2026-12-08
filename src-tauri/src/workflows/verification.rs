use super::Result;
use serde_json::{json, Value};
use std::{
    fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn capture(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut all = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let keep = n.min(1024 * 1024usize - all.len());
                    all.extend_from_slice(&chunk[..keep]);
                }
            }
        }
        String::from_utf8_lossy(&all).into_owned()
    })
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
        let begin = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(error) => {
                evidence.push(json!({"argv":argv,"status":"failed","exitCode":null,"error":error.to_string()}));
                break;
            }
        };
        let stdout = capture(child.stdout.take().ok_or("verification_stdout_missing")?);
        let stderr = capture(child.stderr.take().ok_or("verification_stderr_missing")?);
        let mut interrupted = false;
        let code = loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                break status.code();
            }
            if timeout.is_some_and(|limit| started.elapsed() >= limit) || stop() {
                interrupted = true;
                #[cfg(windows)]
                {
                    let mut kill = Command::new("taskkill.exe");
                    kill.args(["/PID", &child.id().to_string(), "/T", "/F"]);
                    use std::os::windows::process::CommandExt;
                    kill.creation_flags(0x08000000);
                    let _ = kill.output();
                }
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            thread::sleep(Duration::from_millis(100));
        };
        evidence.push(json!({"argv":argv,"status":if code==Some(0)&&!interrupted{"passed"}else{"failed"},"exitCode":code,"interrupted":interrupted,
            "durationMs":begin.elapsed().as_millis() as u64,"stdout":stdout.join().unwrap_or_default(),"stderr":stderr.join().unwrap_or_default(),"logLimitBytes":1024*1024}));
        if code != Some(0) || interrupted {
            break;
        }
    }
    Ok(
        json!({"snapshotId":snapshot,"status":if evidence.is_empty(){"not_run"}else if evidence.iter().all(|e|e["status"]=="passed"){"passed"}else{"failed"},"commands":evidence}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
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
