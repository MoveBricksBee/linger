use super::*;
use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum VerificationOutcome {
    Passed {
        artifact_hash: String,
        logs: Vec<String>,
    },
    Failed {
        logs: Vec<String>,
    },
    NeedsInput {
        reason: String,
    },
    Stale {
        reason: String,
    },
}
pub fn verify_checks(
    binding: &Binding,
    log_root: &Path,
    current_permissions: &serde_json::Value,
) -> Result<VerificationOutcome> {
    verify_checks_with_hooks(binding, log_root, current_permissions, || Ok(()), || Ok(()))
}
pub fn verify_checks_with_hooks<G>(
    binding: &Binding,
    log_root: &Path,
    current_permissions: &serde_json::Value,
    mut before_spawn: impl FnMut() -> Result<G>,
    mut observe: impl FnMut() -> Result<()>,
) -> Result<VerificationOutcome> {
    binding.validate()?;
    if binding.checks.is_empty() {
        return Ok(VerificationOutcome::NeedsInput {
            reason: "manual_acceptance_required".into(),
        });
    }
    // The host runner must never exceed the original native permissions.
    if current_permissions != &binding.permissions
        || binding.permissions["sandbox"]["type"] != "dangerFullAccess"
        || binding.permissions["approvalPolicy"] != "never"
    {
        return Ok(VerificationOutcome::NeedsInput {
            reason: "native_permission_runner_required".into(),
        });
    }
    let root = Path::new(&binding.workspace);
    // Keep the canonical path for identity checks. Windows command interpreters
    // need its ordinary drive spelling both as cwd and as the test's __dirname.
    let process_root = dunce::simplified(root);
    for check in &binding.checks {
        for input in &check.protected_inputs {
            if hash_workspace_file(root, &input.relative_path)? != input.sha256 {
                return Ok(VerificationOutcome::NeedsInput {
                    reason: "verifier_changed".into(),
                });
            }
        }
    }
    let before = snapshot_artifacts(root, &binding.outputs)?;
    fs::create_dir_all(log_root).map_err(|e| e.to_string())?;
    let mut logs = vec![];
    let mut failed = false;
    for check in &binding.checks {
        if !Path::new(&check.argv[0]).is_absolute()
            || check.executable_sha256.as_deref()
                != Some(executable_hash(Path::new(&check.argv[0]))?.as_str())
        {
            return Ok(VerificationOutcome::NeedsInput {
                reason: "check_executable_unpinned_or_changed".into(),
            });
        }
    }
    for (n, check) in binding.checks.iter().enumerate() {
        let output = log_root.join(format!("check-{n}.out"));
        let errors = log_root.join(format!("check-{n}.err"));
        let mut command = Command::new(&check.argv[0]);
        if let Some(guard)=&check.node_guard {
            if file_hash(Path::new(&guard.runner_path))?!=guard.runner_sha256 {return Ok(VerificationOutcome::NeedsInput{reason:"node_guard_changed".into()});}
            command.arg(dunce::simplified(Path::new(&guard.runner_path)))
                .arg(process_root.join(&guard.test_file))
                .arg(check.timeout_ms.clamp(1000,120000).to_string());
        } else {command.args(&check.argv[1..]);}
        command
            .current_dir(process_root)
            .stdin(Stdio::null())
            .stdout(fs::File::create(&output).map_err(|e| e.to_string())?)
            .stderr(fs::File::create(&errors).map_err(|e| e.to_string())?);
        #[cfg(test)]
        command.env("LINGER_AUTONOMY_CHECK_CHILD", "1");
        let permit = before_spawn()?;
        let mut process = match super::check_process::OwnedProcess::spawn(
            &mut command,
            &log_root.join(format!("job-{n}.json")),
            &output,
            &errors,
        ) {
            Ok(process) => process,
            Err(error) => return Ok(VerificationOutcome::NeedsInput { reason: error }),
        };
        drop(permit);
        let deadline = Instant::now() + Duration::from_millis(check.timeout_ms);
        let status = loop {
            if let Err(reason) = observe() {
                if !process.stop_and_confirm() {
                    return Ok(VerificationOutcome::NeedsInput {
                        reason: "check_writers_unsettled".into(),
                    });
                }
                return Err(reason);
            }
            if fs::metadata(&output).map(|m| m.len()).unwrap_or(0) > 1_048_576
                || fs::metadata(&errors).map(|m| m.len()).unwrap_or(0) > 1_048_576
            {
                process.stop();
                return Ok(VerificationOutcome::NeedsInput {
                    reason: "check_output_limit".into(),
                });
            }
            match process.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {}
                Err(error) => {
                    process.stop();
                    return Ok(VerificationOutcome::NeedsInput {
                        reason: error.to_string(),
                    });
                }
            }
            if Instant::now() >= deadline {
                process.stop();
                break None;
            }
            thread::sleep(Duration::from_millis(25));
        };
        // Check subprocesses cannot outlive the check boundary.
        if !process.stop_and_confirm() {
            return Ok(VerificationOutcome::NeedsInput {
                reason: "check_writers_unsettled".into(),
            });
        }
        failed |= status.is_none_or(|s| !s.success());
        let mut native_result=serde_json::Value::Null;
        if let Some(guard)=&check.node_guard {
            if file_hash(Path::new(&guard.runner_path))?!=guard.runner_sha256 {return Ok(VerificationOutcome::NeedsInput{reason:"node_guard_changed".into()});}
            native_result=fs::read_to_string(&output).ok().and_then(|s|serde_json::from_str(&s).ok()).unwrap_or_default();
            let executed=native_result["executed"].as_u64().unwrap_or(0);
            let passed=native_result["passed"].as_u64().unwrap_or(0);
            let failures=native_result["failed"].as_u64().unwrap_or(0);
            if native_result["environmentFailures"].as_u64().unwrap_or(0) > 0 {
                let detail = native_result["firstEnvironmentError"].as_str().unwrap_or("检查进程未能运行");
                return Ok(VerificationOutcome::NeedsInput { reason: format!("验收环境失败（{}）：{}。日志 {}", check.name, detail, output.display()) });
            }
            // Node also emits failure events for enclosing suites/process
            // wrappers. Those failures must reach repair, rather than being
            // mistaken for an invalid checker and asking the user to intervene.
            if native_result["version"]!=1 || executed==0 || native_result["skipped"].as_u64()!=Some(0) || passed>executed || failures<executed-passed {
                return Ok(VerificationOutcome::NeedsInput{reason:"node_guard_invalid_or_empty_checks".into()});
            }
            failed|=failures>0||passed!=executed;
        }
        let log = serde_json::json!({"check":check.name,"exitCode":status.and_then(|s|s.code()),
            "timedOut":status.is_none(),"stdout":output,"stderr":errors,"nativeResult":native_result});
        logs.push(serde_json::to_string(&log).map_err(|e| e.to_string())?);
    }
    let after = snapshot_artifacts(root, &binding.outputs)?;
    if before.hash != after.hash {
        return Ok(VerificationOutcome::Stale {
            reason: "workspace_changed_during_verification".into(),
        });
    }
    for check in &binding.checks {
        for input in &check.protected_inputs {
            if hash_workspace_file(root, &input.relative_path)? != input.sha256 {
                return Ok(VerificationOutcome::NeedsInput {
                    reason: "verifier_changed".into(),
                });
            }
        }
    }
    if let Err(reason) = verify_outputs_present(root, &binding.outputs) {
        failed = true;
        logs.push(reason);
    }
    Ok(if failed {
        VerificationOutcome::Failed { logs }
    } else {
        VerificationOutcome::Passed {
            artifact_hash: after.hash,
            logs,
        }
    })
}
