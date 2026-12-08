//! Explicit, review-bound Git operations. Never invoked by model completion.
use super::{check_process::OwnedProcess, repository::fingerprint, Repository, Resource, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitAction {
    pub operation_id: String,
    pub expected_fingerprint: String,
    pub kind: String,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub base: String,
}
struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}
fn run(root: &Path, logs: &Path, program: &str, args: &[String]) -> Result<Output> {
    fs::create_dir_all(logs).map_err(|e| e.to_string())?;
    let unique = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos()
    );
    let out = logs.join(format!("{unique}.out"));
    let err = logs.join(format!("{unique}.err"));
    let proof = logs.join(format!("{unique}.process"));
    let mut cmd = crate::commands::no_window_command(program);
    cmd.current_dir(root)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_CONFIG_COUNT")
        .stdout(Stdio::from(
            fs::File::create(&out).map_err(|e| e.to_string())?,
        ))
        .stderr(Stdio::from(
            fs::File::create(&err).map_err(|e| e.to_string())?,
        ));
    let mut process = OwnedProcess::spawn(&mut cmd, &proof, &out, &err)?;
    let until = Instant::now() + Duration::from_secs(if program == "gh" { 90 } else { 30 });
    let status = loop {
        match process.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                return Err(if process.stop_and_confirm() {
                    error.to_string()
                } else {
                    "git_writers_unsettled".into()
                });
            }
        }
        if Instant::now() >= until {
            let drained = process.stop_and_confirm();
            return Err(if drained {
                "git_operation_timeout"
            } else {
                "git_writers_unsettled"
            }
            .into());
        }
        if fs::metadata(&out)
            .map(|m| m.len() > 16 * 1024 * 1024)
            .unwrap_or(false)
            || fs::metadata(&err)
                .map(|m| m.len() > 1024 * 1024)
                .unwrap_or(false)
        {
            return Err(if process.stop_and_confirm() {
                "git_output_limit"
            } else {
                "git_writers_unsettled"
            }
            .into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !process.stop_and_confirm() {
        return Err("git_writers_unsettled".into());
    }
    let stdout = fs::read(&out).map_err(|e| e.to_string())?;
    let stderr = fs::read(&err).map_err(|e| e.to_string())?;
    if stdout.len() > 16 * 1024 * 1024 || stderr.len() > 1024 * 1024 {
        return Err("git_output_limit".into());
    }
    Ok(Output {
        ok: status.success(),
        stdout: String::from_utf8(stdout).map_err(|_| "git_non_utf8_output")?,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}
fn git(root: &Path, logs: &Path, args: &[&str]) -> Result<String> {
    let result = run(
        root,
        logs,
        "git",
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    )?;
    if !result.ok {
        return Err(format!(
            "git_failed: {}",
            result.stderr.chars().take(2000).collect::<String>()
        ));
    }
    Ok(result.stdout)
}
fn hash(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}
pub fn host_process_exited(pid: u32) -> Result<bool> {
    if pid == 0 || pid == std::process::id() {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        use windows::Win32::{Foundation::*, System::Threading::*};
        match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            Ok(handle) => {
                let mut code = 259;
                let result = unsafe { GetExitCodeProcess(handle, &mut code) };
                unsafe {
                    let _ = CloseHandle(handle);
                }
                result.map_err(|_| "host_process_exit_unproven".to_owned())?;
                return Ok(code != 259);
            }
            Err(error)
                if error.code()
                    == windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0) =>
            {
                return Ok(true)
            }
            Err(_) => return Err("host_process_exit_unproven".into()),
        }
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}
fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() < 8192
        && !path.contains(['\0', '\\', ':'])
        && !Path::new(path).is_absolute()
        && path
            .split('/')
            .all(|p| !p.is_empty() && p != ".." && p != "." && !p.eq_ignore_ascii_case(".git"))
}
pub fn git_snapshot(workspace: &Path, logs: &Path) -> Result<Value> {
    let root = git(workspace, logs, &["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(root.trim())
        .canonicalize()
        .map_err(|e| e.to_string())?;
    // Parent repository operations must be reviewed from that repository, not
    // from a nested project which silently includes somebody else's files.
    if root != workspace.canonicalize().map_err(|e| e.to_string())? {
        return Err("git_workspace_is_not_repository_root".into());
    }
    let head = git(&root, logs, &["rev-parse", "--verify", "HEAD"])?;
    let head = head.trim();
    if !hash(head) {
        return Err("git_head_unavailable".into());
    }
    let branch =
        git(&root, logs, &["symbolic-ref", "--quiet", "--short", "HEAD"]).unwrap_or_default();
    let status = git(
        &root,
        logs,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let diff = git(
        &root,
        logs,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--binary",
            "HEAD",
            "--",
        ],
    )?;
    let names = git(&root, logs, &["diff", "--name-only", "-z", "HEAD", "--"])?;
    let untracked = git(
        &root,
        logs,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    let mut files = names
        .split('\0')
        .chain(untracked.split('\0'))
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    files.sort();
    files.dedup();
    if files.len() > 256 {
        return Err("git_review_file_limit".into());
    }
    let mut extra = vec![];
    let mut bytes = 0u64;
    for name in untracked.split('\0').filter(|p| !p.is_empty()) {
        if !safe_path(name) {
            return Err("git_unsafe_path".into());
        }
        let path = root.join(name);
        if !path.canonicalize().map_err(|e|e.to_string())?.starts_with(&root) {
            return Err("git_untracked_path_outside_workspace".into());
        }
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("git_untracked_special_file".into());
        }
        bytes = bytes.saturating_add(meta.len());
        if bytes > 32 * 1024 * 1024 {
            return Err("git_review_size_limit".into());
        }
        let content = fs::read(path).map_err(|e| e.to_string())?;
        use sha2::{Digest, Sha256};
        extra.push(json!({"path":name,"sha256":format!("{:x}",Sha256::digest(&content)),"size":content.len(),"preview":std::str::from_utf8(&content).ok().map(|s|s.chars().take(16000).collect::<String>())}));
    }
    let head_after = git(&root, logs, &["rev-parse", "--verify", "HEAD"])?;
    let status_after = git(
        &root,
        logs,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let diff_after = git(
        &root,
        logs,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--binary",
            "HEAD",
            "--",
        ],
    )?;
    let branch_after = git(&root, logs, &["symbolic-ref", "--quiet", "--short", "HEAD"]).unwrap_or_default();
    if head_after.trim() != head || status_after != status || diff_after != diff || branch_after != branch {
        return Err("git_workspace_changed_during_review".into());
    }
    let identity = json!([head, branch.trim(), status, diff, extra]);
    let snapshot = json!({"head":head,"branch":branch.trim(),"status":status.replace('\0',"\n"),"fingerprint":fingerprint(&identity.to_string()),"files":files,"diff":diff.chars().take(200000).collect::<String>(),"diffTruncated":diff.len()>200000,"untracked":extra,"clean":status.is_empty()});
    if snapshot.to_string().len() > 512 * 1024 {
        return Err("git_review_payload_limit".into());
    }
    Ok(snapshot)
}
pub fn git_action(
    repo: &mut Repository,
    workspace: &Path,
    logs: &Path,
    action: &GitAction,
) -> Result<Value> {
    if action.operation_id.is_empty()
        || action.operation_id.len() > 200
        || !action
            .operation_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err("git_invalid_operation_id".into());
    }
    let scoped_logs = logs.join(&action.operation_id);
    let logs = scoped_logs.as_path();
    let workspace_key = workspace
        .canonicalize()
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned();
    let key = format!("git-operation/{}", action.operation_id);
    let signature = fingerprint(&json!([workspace_key, action]).to_string());
    if let Some(prior) = repo.global(&key)? {
        if prior["signature"] != signature {
            return Err("git_operation_conflict".into());
        }
        return prior
            .get("result")
            .cloned()
            .ok_or("git_operation_result_unknown_review_required".into());
    }
    let owner = format!("git:{}", action.operation_id);
    let token = fingerprint(&owner);
    repo.acquire(&owner, &token, 1, &[Resource::directory(workspace)?])?;
    let result = (|| {
        let current = git_snapshot(workspace, logs)?;
        if current["fingerprint"] != action.expected_fingerprint {
            return Err("git_review_stale_refresh_required".into());
        }
        let files = current["files"].as_array().ok_or("git_invalid_snapshot")?;
        let args;
        let mut program = "git";
        let mut temporary = None;
        let mut add_paths = vec![];
        match action.kind.as_str() {
            "commit" => {
                if action.message.trim().is_empty()
                    || action.message.len() > 4000
                    || action.message.contains('\0')
                    || action.paths.is_empty()
                    || action.paths.len() > 256
                {
                    return Err("git_invalid_commit".into());
                }
                if action
                    .paths
                    .iter()
                    .any(|p| !safe_path(p) || !files.iter().any(|v| v.as_str() == Some(p.as_str())))
                {
                    return Err("git_invalid_selected_path".into());
                }
                // --only never commits unrelated staged files. Intent-to-add
                // makes explicitly selected new files eligible for --only.
                for path in &action.paths {
                    if current["untracked"]
                        .as_array()
                        .is_some_and(|list| list.iter().any(|v| v["path"] == *path))
                    {
                        add_paths.push(path.clone());
                    }
                }
                let mut commit_args = vec![
                    "commit".into(),
                    "--only".into(),
                    "-m".into(),
                    action.message.clone(),
                    "--".into(),
                ];
                commit_args.extend(action.paths.clone());
                args = commit_args;
            }
            "merge" | "revert" => {
                if current["clean"] != true {
                    return Err("git_clean_workspace_required".into());
                }
                if !hash(&action.revision) {
                    return Err("git_exact_commit_required".into());
                }
                git(
                    workspace,
                    logs,
                    &["cat-file", "-e", &format!("{}^{{commit}}", action.revision)],
                )?;
                args = if action.kind == "merge" {
                    vec![
                        "merge".into(),
                        "--no-ff".into(),
                        "--no-edit".into(),
                        action.revision.clone(),
                    ]
                } else {
                    let parents=git(workspace,logs,&["rev-list","--parents","-n","1",&action.revision])?;
                    let mut revert=vec!["revert".into(),"--no-edit".into()];
                    if parents.split_whitespace().count()>2{revert.extend(["--mainline".into(),"1".into()]);}
                    revert.push(action.revision.clone());revert
                };
            }
            "draft_pr" => {
                if current["clean"] != true {
                    return Err("git_clean_workspace_required".into());
                }
                if current["branch"].as_str().unwrap_or("").is_empty()
                    || action.message.trim().is_empty()
                    || action.message.len() > 4000
                {
                    return Err("git_invalid_pull_request".into());
                }
                if action.base.is_empty()
                    || action.base.starts_with('-')
                    || action.base.len() > 200
                    || action.base.chars().any(char::is_control)
                {
                    return Err("git_invalid_base_branch".into());
                }
                let path = logs.join(format!("{}-pr-body.txt", action.operation_id));
                fs::write(&path, &action.message).map_err(|e| e.to_string())?;
                program = "gh";
                args = vec![
                    "pr".into(),
                    "create".into(),
                    "--draft".into(),
                    "--base".into(),
                    action.base.clone(),
                    "--head".into(),
                    current["branch"].as_str().unwrap().into(),
                    "--title".into(),
                    action.message.lines().next().unwrap().into(),
                    "--body-file".into(),
                    path.to_string_lossy().into_owned(),
                ];
                temporary = Some(path);
            }
            _ => return Err("git_unknown_action".into()),
        }
        repo.set_global(&key,&json!({"signature":signature,"state":"executing","workspace":workspace_key,"hostPid":std::process::id(),"before":current,"action":action}))?;
        for path in add_paths {
            git(workspace, logs, &["add", "--intent-to-add", "--", &path])?;
        }
        let output = run(workspace, logs, program, &args);
        if let Some(path) = temporary {
            let _ = fs::remove_file(path);
        }
        let output = output?;
        let value = json!({"ok":output.ok,"stdout":output.stdout.chars().take(16000).collect::<String>(),"stderr":output.stderr.chars().take(16000).collect::<String>(),"snapshot":git_snapshot(workspace,logs)?});
        repo.set_global(&key,&json!({"signature":signature,"workspace":workspace_key,"state":"finished","result":value}))?;
        Ok(value)
    })();
    // A process that could not be proved stopped keeps its durable fence.
    if result
        .as_ref()
        .err()
        .is_some_and(|e| e == "git_writers_unsettled")
    {
        return result;
    }
    repo.release(&owner, &token, true)?;
    result
}
pub fn git_reconcile(
    repo: &mut Repository,
    workspace: &Path,
    logs: &Path,
    operation: &str,
) -> Result<Value> {
    if operation.is_empty()
        || operation.len() > 200
        || !operation
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err("git_invalid_operation_id".into());
    }
    let key = format!("git-operation/{operation}");
    let prior = repo.global(&key)?.ok_or("git_operation_not_found")?;
    if prior["workspace"].as_str()
        != Some(
            workspace
                .canonicalize()
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .as_ref(),
        )
    {
        return Err("git_operation_workspace_mismatch".into());
    }
    if let Some(result) = prior.get("result") {
        return Ok(result.clone());
    }
    let owner = format!("git:{operation}");
    let held = repo.claim_token(&owner)?;
    if held.is_some() {
        let pid = prior["hostPid"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or("git_owner_proof_missing")?;
        #[cfg(windows)]
        {
            use windows::Win32::{Foundation::*, System::Threading::*};
            if pid == std::process::id() {
                return Err("git_original_host_still_running".into());
            }
            match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
                Ok(handle) => {
                    let mut code = 259;
                    let result = unsafe { GetExitCodeProcess(handle, &mut code) };
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                    if result.is_err() || code == 259 {
                        return Err("git_original_host_still_running".into());
                    }
                }
                Err(error)
                    if error.code()
                        == windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0) => {}
                Err(_) => return Err("git_owner_exit_unproven".into()),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            return Err("git_owner_recovery_not_certified_on_this_platform".into());
        }
    }
    let folder = logs.join(operation);
    if folder.exists() {
        let entries = fs::read_dir(&folder)
            .map_err(|e| e.to_string())?
            .take(513)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        if entries.len() > 512 {
            return Err("git_process_proof_limit".into());
        }
        for entry in entries {
            if entry.path().extension().and_then(|v| v.to_str()) == Some("process") {
                let proof: Value =
                    serde_json::from_slice(&fs::read(entry.path()).map_err(|e| e.to_string())?)
                        .map_err(|_| "git_process_proof_invalid")?;
                let job = proof["jobName"]
                    .as_str()
                    .ok_or("git_process_proof_missing")?;
                if !super::named_job_drained(job)? {
                    return Err("git_writers_unsettled".into());
                }
            }
        }
    }
    let result = json!({"ok":false,"uncertain":true,"stdout":"原操作结果未知。已核对写入停止；请检查提交历史或远端 PR，再决定下一步。不会重放原写入。","stderr":"","snapshot":git_snapshot(workspace,&logs.join("reconciliation"))?});
    repo.set_global(&key,&json!({"signature":prior["signature"],"workspace":prior["workspace"],"state":"reconciled_unknown","result":result}))?;
    if let Some((token, _)) = held {
        repo.release(&owner, &token, true)?;
    }
    Ok(result)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn git_review_commit_replay_and_revert_are_bound_to_exact_workspace_state() {
        let base = std::env::temp_dir().join(format!(
            "linger-git-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = base.join("project");
        let logs = base.join("logs");
        fs::create_dir_all(&root).unwrap();
        let hooks=base.join("empty-hooks");fs::create_dir_all(&hooks).unwrap();
        git(&root, &logs, &["init", "-b", "task"]).unwrap();
        git(&root,&logs,&["config","core.hooksPath",hooks.to_str().unwrap()]).unwrap();
        git(&root, &logs, &["config", "core.autocrlf", "false"]).unwrap();
        git(&root, &logs, &["config", "commit.gpgsign", "false"]).unwrap();
        git(&root, &logs, &["config", "user.name", "Linger Fixture"]).unwrap();
        git(
            &root,
            &logs,
            &["config", "user.email", "fixture@example.invalid"],
        )
        .unwrap();
        fs::write(root.join("owned.txt"), "before\n").unwrap();
        fs::write(root.join("other.txt"), "before\n").unwrap();
        git(&root, &logs, &["add", "--", "owned.txt", "other.txt"]).unwrap();
        git(&root, &logs, &["commit", "-m", "initial"]).unwrap();
        fs::write(root.join("owned.txt"), "after\n").unwrap();
        fs::write(root.join("other.txt"), "staged by user\n").unwrap();
        git(&root, &logs, &["add", "--", "other.txt"]).unwrap();
        let snapshot = git_snapshot(&root, &logs).unwrap();
        let mut repo = Repository::open(&base.join("session_autonomy.db")).unwrap();
        let mut action = GitAction {
            operation_id: "commit-fixture".into(),
            expected_fingerprint: snapshot["fingerprint"].as_str().unwrap().into(),
            kind: "commit".into(),
            paths: vec!["owned.txt".into()],
            message: "fix owned behavior".into(),
            revision: String::new(),
            base: String::new(),
        };
        git(&root, &logs, &["checkout", "-b", "same-head-other-branch"]).unwrap();
        assert!(git_action(&mut repo, &root, &logs, &action).unwrap_err().contains("stale"));
        git(&root, &logs, &["checkout", "task"]).unwrap();
        fs::write(root.join("owned.txt"), "changed after review\n").unwrap();
        assert!(git_action(&mut repo, &root, &logs, &action)
            .unwrap_err()
            .contains("stale"));
        fs::write(root.join("owned.txt"), "after\n").unwrap();
        let result = git_action(&mut repo, &root, &logs, &action).unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(
            git(&root, &logs, &["show", "HEAD:other.txt"]).unwrap(),
            "before\n"
        );
        assert_eq!(
            git(&root, &logs, &["diff", "--cached", "--name-only"])
                .unwrap()
                .trim(),
            "other.txt"
        );
        assert_eq!(
            git_action(&mut repo, &root, &logs, &action).unwrap(),
            result
        );
        action.message = "different payload".into();
        assert!(git_action(&mut repo, &root, &logs, &action)
            .unwrap_err()
            .contains("conflict"));
        git(
            &root,
            &logs,
            &["restore", "--staged", "--worktree", "--", "other.txt"],
        )
        .unwrap();
        let snapshot = git_snapshot(&root, &logs).unwrap();
        let head = snapshot["head"].as_str().unwrap().to_owned();
        let revert = GitAction {
            operation_id: "revert-fixture".into(),
            expected_fingerprint: snapshot["fingerprint"].as_str().unwrap().into(),
            kind: "revert".into(),
            paths: vec![],
            message: String::new(),
            revision: head.clone(),
            base: String::new(),
        };
        let result = git_action(&mut repo, &root, &logs, &revert).unwrap();
        assert_eq!(result["ok"], true);
        assert_ne!(result["snapshot"]["head"], head);
        assert_eq!(
            fs::read_to_string(root.join("owned.txt")).unwrap(),
            "before\n"
        );
        git(&root,&logs,&["checkout","-b","feature"]).unwrap();fs::write(root.join("feature.txt"),"integrated change\n").unwrap();git(&root,&logs,&["add","--","feature.txt"]).unwrap();git(&root,&logs,&["commit","-m","feature change"]).unwrap();let feature=git(&root,&logs,&["rev-parse","HEAD"]).unwrap().trim().to_owned();git(&root,&logs,&["checkout","task"]).unwrap();
        let snapshot=git_snapshot(&root,&logs).unwrap();let merge=GitAction{operation_id:"merge-fixture".into(),expected_fingerprint:snapshot["fingerprint"].as_str().unwrap().into(),kind:"merge".into(),revision:feature,..revert.clone()};let result=git_action(&mut repo,&root,&logs,&merge).unwrap();assert_eq!(result["ok"],true);assert!(root.join("feature.txt").exists());assert_eq!(git(&root,&logs,&["rev-list","--parents","-n","1","HEAD"]).unwrap().split_whitespace().count(),3);
        let undo=GitAction{operation_id:"revert-merge-fixture".into(),expected_fingerprint:result["snapshot"]["fingerprint"].as_str().unwrap().into(),revision:result["snapshot"]["head"].as_str().unwrap().into(),..revert.clone()};assert_eq!(git_action(&mut repo,&root,&logs,&undo).unwrap()["ok"],true);assert!(!root.join("feature.txt").exists());
        let pending="unknown-fixture";let owner=format!("git:{pending}");let token=fingerprint(&owner);repo.acquire(&owner,&token,1,&[Resource::directory(&root).unwrap()]).unwrap();repo.set_global(&format!("git-operation/{pending}"),&json!({"signature":"fixture-signature","workspace":root.canonicalize().unwrap().to_string_lossy(),"hostPid":std::process::id(),"state":"executing"})).unwrap();
        assert!(git_reconcile(&mut repo,&root,&logs,pending).unwrap_err().contains("still_running"));let other=base.join("other");fs::create_dir_all(&other).unwrap();assert!(git_reconcile(&mut repo,&other,&logs,pending).unwrap_err().contains("workspace_mismatch"));assert!(repo.claim_token(&owner).unwrap().is_some());repo.release(&owner,&token,true).unwrap();
        let before=git(&root,&logs,&["rev-parse","HEAD"]).unwrap();let reconciled=git_reconcile(&mut repo,&root,&logs,pending).unwrap();assert_eq!(reconciled["uncertain"],true);assert_eq!(reconciled["ok"],false);assert_eq!(git(&root,&logs,&["rev-parse","HEAD"]).unwrap(),before);
        #[cfg(windows)]
        {
            let outside=base.join("private-outside-project");fs::create_dir_all(&outside).unwrap();fs::write(outside.join("private.txt"),"must never enter Git review").unwrap();let link=root.join("external-link");
            let status=crate::commands::no_window_command("cmd.exe").args(["/d","/c","mklink","/J"]).arg(&link).arg(&outside).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();assert!(status.success(),"owned directory-junction fixture must be created");
            let result=git_snapshot(&root,&logs);fs::remove_dir(&link).unwrap();
            assert!(matches!(result,Err(ref error) if error=="git_untracked_path_outside_workspace"||error=="git_untracked_special_file"),"Git review must reject a link which exposes files outside the project: {result:?}");
            assert_eq!(fs::read_to_string(outside.join("private.txt")).unwrap(),"must never enter Git review");
        }
        drop(repo);
        fs::remove_dir_all(base).unwrap();
    }
}
