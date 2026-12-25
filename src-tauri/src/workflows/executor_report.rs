//! Attach executor-supplied evidence to a host snapshot without treating it as host verification.
use super::{workspace::Workspace, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

const MAX_FILE: usize = 1024 * 1024;
const MAX_COMMANDS: usize = 32;
const MAX_LOG_BYTES: usize = 2048;
const MAX_JSON_BYTES: usize = 64 * 1024;
const INVALID: &str = "executor_report_invalid";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: u32,
    dispatch_id: String,
    snapshot_id: String,
    tree_id: String,
    status: String,
    commands: Vec<Check>,
    manual_acceptance: Option<Manual>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Check {
    name: Option<String>,
    snapshot_id: String,
    tree_id: String,
    snapshot_still_current: bool,
    argv: Vec<String>,
    exit_code: Value,
    status: String,
    stdout: String,
    stderr: String,
    duration_ms: Option<u64>,
    #[serde(default)]
    interrupted: bool,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Manual {
    status: String,
    scope: Option<String>,
}

// Only the dispatch-specific directory and a fixed filename are used for input.
// Never follow paths named by the producer (including stdoutPath and stderrPath).
struct Directory {
    handle: File,
    #[cfg(windows)]
    path: std::path::PathBuf,
}

impl Directory {
    #[cfg(windows)]
    fn open(path: &Path, for_archive: bool) -> io::Result<Self> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        // Deny renames for both directories. Also deny writers for the submitted directory;
        // publishing a hard link in our own archive requires directory write sharing on NTFS.
        let share = if for_archive {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        } else {
            FILE_SHARE_READ
        };
        let handle = File::options()
            .read(true)
            .share_mode(share.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        let meta = handle.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            handle,
            path: path.to_owned(),
        })
    }

    #[cfg(windows)]
    fn file(&self, name: &str, create: bool) -> io::Result<File> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        let file = File::options()
            .read(!create)
            .write(create)
            .create_new(create)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(self.path.join(name))?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(file)
    }

    #[cfg(unix)]
    fn open(path: &Path, _for_archive: bool) -> io::Result<Self> {
        use rustix::fs::{open, Mode, OFlags};
        let fd = open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        Ok(Self {
            handle: File::from(fd),
        })
    }

    #[cfg(unix)]
    fn file(&self, name: &str, create: bool) -> io::Result<File> {
        use rustix::fs::{openat, Mode, OFlags};
        let access = if create {
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY
        } else {
            OFlags::RDONLY
        };
        let fd = openat(
            &self.handle,
            name,
            access | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::RUSR | Mode::WUSR,
        )?;
        let file = File::from(fd);
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(file)
    }

    fn link(&self, staging: &str, name: &str) -> io::Result<()> {
        #[cfg(unix)]
        {
            Ok(rustix::fs::linkat(
                &self.handle,
                staging,
                &self.handle,
                name,
                rustix::fs::AtFlags::empty(),
            )?)
        }
        #[cfg(windows)]
        {
            std::fs::hard_link(self.path.join(staging), self.path.join(name))
        }
    }

    fn remove_staging(&self, staging: &str) -> io::Result<()> {
        #[cfg(unix)]
        {
            Ok(rustix::fs::unlinkat(
                &self.handle,
                staging,
                rustix::fs::AtFlags::empty(),
            )?)
        }
        #[cfg(windows)]
        {
            std::fs::remove_file(self.path.join(staging))
        }
    }
}

fn read_limited(file: File) -> io::Result<Vec<u8>> {
    if file.metadata()?.len() > MAX_FILE as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "executor_report_too_large",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "executor_report_too_large",
        ));
    }
    Ok(bytes)
}

fn archive(root: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let dir = Directory::open(root, true)?;
    let verify_existing = || -> io::Result<()> {
        if read_limited(dir.file(name, false)?)? != bytes {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    };
    match verify_existing() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        other => return other,
    }
    let staging = crate::store::gen_id(".executor-report-writing-");
    let mut file = dir.file(&staging, true)?;
    let publish = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let publish = publish.and_then(|()| match dir.link(&staging, name) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => verify_existing(),
        other => other,
    });
    let cleanup = dir.remove_staging(&staging);
    publish.and(cleanup)?;
    #[cfg(unix)]
    dir.handle.sync_all()?;
    Ok(())
}

// Keep the final output lines (for example, a test runner's failure or pass summary).
fn tail(text: &str, limit: usize) -> (&str, bool) {
    let mut start = text.len().saturating_sub(limit);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (&text[start..], start > 0)
}

fn short(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.len() <= max && !text.contains('\0')
}

fn compact_logs(commands: &mut [Value]) {
    let limit = MAX_LOG_BYTES.min(16 * 1024 / (2 * commands.len()));
    for command in commands {
        for (stream, flag) in [("stdout", "stdoutTruncated"), ("stderr", "stderrTruncated")] {
            let (text, truncated) = tail(command[stream].as_str().unwrap(), limit);
            if truncated {
                command[stream] = json!(text);
                command[flag] = json!(true);
            }
        }
    }
}

fn normalize(workspace: &Workspace, dispatch: &str, snapshot: &str, bytes: &[u8]) -> Result<Value> {
    // Windows PowerShell 5.1's UTF8 file encoding includes a BOM. Hash and archive the original bytes.
    let json_bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let manifest: Manifest = serde_json::from_slice(json_bytes).map_err(|_| INVALID)?;
    if manifest.version != 1
        || manifest.commands.is_empty()
        || manifest.commands.len() > MAX_COMMANDS
    {
        return Err(INVALID.into());
    }
    if manifest.dispatch_id != dispatch {
        return Err("executor_report_dispatch_mismatch".into());
    }
    let mismatch = "executor_report_tree_mismatch";
    let tree = workspace.commit_tree_id(snapshot).map_err(|_| mismatch)?;
    if tree != manifest.tree_id
        || workspace
            .commit_tree_id(&manifest.snapshot_id)
            .map_err(|_| mismatch)?
            != tree
    {
        return Err(mismatch.into());
    }
    let mut commands = Vec::new();
    let mut passed = true;
    for check in manifest.commands {
        if check.snapshot_id != manifest.snapshot_id
            || check.tree_id != tree
            || !check.snapshot_still_current
        {
            return Err(mismatch.into());
        }
        if check.name.as_deref().is_some_and(|s| !short(s, 128))
            || check.argv.is_empty()
            || check.argv.len() > 64
            || !short(&check.argv[0], 2048)
            || check.argv.iter().any(|s| s.contains('\0'))
            || check.argv.iter().map(String::len).sum::<usize>() > 4096
        {
            return Err(INVALID.into());
        }
        let code = check.exit_code.as_i64();
        let has_error = check.error.as_deref().is_some_and(|e| !e.trim().is_empty());
        if check.exit_code.is_null() {
            if !check.interrupted && !has_error {
                return Err(INVALID.into());
            }
        } else if !code.is_some_and(|n| (i32::MIN as i64..=u32::MAX as i64).contains(&n)) {
            return Err(INVALID.into());
        }
        let check_passed = code == Some(0) && !check.interrupted && !has_error;
        if check.status != if check_passed { "passed" } else { "failed" } {
            return Err(INVALID.into());
        }
        passed &= check_passed;
        let mut command = json!({
            "argv":check.argv,"exitCode":check.exit_code,"status":check.status,
            "stdout":check.stdout,"stderr":check.stderr,"stdoutTruncated":false,"stderrTruncated":false,
        });
        if let Some(name) = check.name {
            command["name"] = json!(name);
        }
        if let Some(ms) = check.duration_ms {
            command["durationMs"] = json!(ms);
        }
        if check.interrupted {
            command["interrupted"] = json!(true);
        }
        if let Some(error) = check.error {
            command["error"] = json!(tail(&error, 512).0);
        }
        commands.push(command);
    }
    if manifest.status != if passed { "passed" } else { "failed" } {
        return Err(INVALID.into());
    }
    let sha256 = format!("{:x}", Sha256::digest(bytes));
    let mut report = json!({
        "version":1,"source":"executor","dispatchId":dispatch,"snapshotId":snapshot,
        "executorCommitId":manifest.snapshot_id,"treeId":tree,"status":manifest.status,
        "sha256":sha256,"archiveFile":format!("executor-verification-{sha256}.json"),"commands":commands,
    });
    if let Some(manual) = manifest.manual_acceptance {
        if !matches!(
            manual.status.as_str(),
            "not_run" | "passed" | "failed" | "partial" | "pending"
        ) || manual.scope.as_deref().is_some_and(|s| !short(s, 1024))
        {
            return Err(INVALID.into());
        }
        report["manualAcceptance"] = json!({"status":manual.status});
        if let Some(scope) = manual.scope {
            report["manualAcceptance"]["scope"] = json!(scope);
        }
    }
    if report.to_string().len() > MAX_JSON_BYTES {
        compact_logs(report["commands"].as_array_mut().unwrap());
        if report.to_string().len() > MAX_JSON_BYTES {
            return Err("executor_report_too_large".into());
        }
    }
    Ok(report)
}

fn submitted_bytes(dispatch: &str) -> Result<Option<Vec<u8>>> {
    if !short(dispatch, 128)
        || !dispatch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("executor_report_dispatch_mismatch".into());
    }
    let dir = std::env::temp_dir().join(format!("linger-repair-{dispatch}"));
    let file = match Directory::open(&dir, false)
        .and_then(|directory| directory.file("verification.json", false))
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("executor_report_unsafe_path".into()),
    };
    read_limited(file).map(Some).map_err(|e| e.to_string())
}

pub(super) fn read(workspace: &Workspace, dispatch: &str, snapshot: &str) -> Result<Option<Value>> {
    let Some(bytes) = submitted_bytes(dispatch)? else {
        return Ok(None);
    };
    let report = normalize(workspace, dispatch, snapshot, &bytes)?;
    archive(
        &workspace.root,
        report["archiveFile"].as_str().unwrap(),
        &bytes,
    )
    .map_err(|_| "executor_report_archive_failed")?;
    Ok(Some(report))
}

/// Verify the frozen receipt, repairing a missing archive only from the identical original.
pub(super) fn ensure_archive(
    workspace: &Workspace,
    dispatch: &str,
    snapshot: &str,
    existing: &Value,
) -> Result<()> {
    let invalid = "executor_report_archive_failed";
    let expected = existing["sha256"].as_str().ok_or(invalid)?;
    if expected.len() != 64
        || !expected
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid.into());
    }
    let name = format!("executor-verification-{expected}.json");
    if existing["archiveFile"].as_str() != Some(name.as_str()) {
        return Err(invalid.into());
    }
    let dir = Directory::open(&workspace.root, true).map_err(|_| invalid)?;
    let (bytes, missing) = match dir.file(&name, false) {
        Ok(file) => (read_limited(file).map_err(|_| invalid)?, false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (
            submitted_bytes(dispatch)?.ok_or("executor_report_archive_missing")?,
            true,
        ),
        Err(_) => return Err(invalid.into()),
    };
    let mut report = normalize(workspace, dispatch, snapshot, &bytes)?;
    if report["sha256"] != expected {
        return Err(invalid.into());
    }
    if &report != existing {
        // Older frozen reports kept only log tails even when the complete logs fit the budget.
        compact_logs(report["commands"].as_array_mut().unwrap());
        if &report != existing {
            return Err(invalid.into());
        }
    }
    if missing {
        archive(&workspace.root, &name, &bytes).map_err(|_| invalid)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    struct Fixture {
        base: PathBuf,
        dropbox: PathBuf,
        workspace: Workspace,
        dispatch: String,
        snapshot: String,
        body: Value,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = std::env::temp_dir();
            let base = temp.join(crate::store::gen_id("linger-executor-report-test-"));
            let source = base.join("repo");
            let root = base.join("owned");
            fs::create_dir_all(&source).unwrap();
            fs::create_dir(&root).unwrap();
            let git = |args: &[&str]| {
                let output = crate::commands::no_window_command("git")
                    .arg("-C")
                    .arg(&source)
                    .args([
                        "-c",
                        "user.name=Test",
                        "-c",
                        "user.email=test@localhost",
                        "-c",
                        "commit.gpgSign=false",
                    ])
                    .args(args)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                String::from_utf8(output.stdout).unwrap().trim().to_owned()
            };
            git(&["init"]);
            git(&["commit", "--allow-empty", "-m", "executor"]);
            let commit = git(&["rev-parse", "HEAD"]);
            let tree = git(&["rev-parse", "HEAD^{tree}"]);
            git(&["commit", "--allow-empty", "-m", "frozen"]);
            let snapshot = git(&["rev-parse", "HEAD"]);
            assert_ne!(commit, snapshot);
            let dispatch = crate::store::gen_id("dispatch-");
            let dropbox = temp.join(format!("linger-repair-{dispatch}"));
            fs::create_dir(&dropbox).unwrap();
            let body = json!({
                "version":1,"dispatchId":dispatch,"snapshotId":commit,"treeId":tree,"status":"passed",
                "commands":[{"name":"fixture","argv":["dummy","an argument"],"exitCode":0,"status":"passed",
                    "snapshotId":commit,"treeId":tree,"snapshotStillCurrent":true,
                    "stdout":"演".repeat(12_000),"stderr":"","stdoutPath":"/untrusted/file"}],
                "manualAcceptance":{"status":"not_run","scope":"device"}
            });
            Self {
                base,
                dispatch,
                dropbox,
                snapshot,
                body,
                workspace: Workspace {
                    source,
                    root,
                    branch: None,
                    source_head: String::new(),
                    baseline: String::new(),
                    runtime_files: vec![],
                    excluded: vec![],
                    isolated_repair: false,
                    isolated_execute: false,
                },
            }
        }
        fn read(&self, body: &Value) -> Result<Value> {
            fs::write(self.dropbox.join("verification.json"), body.to_string()).unwrap();
            super::read(&self.workspace, &self.dispatch, &self.snapshot)?.ok_or("missing".into())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dropbox);
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn associates_equal_trees_and_archives_exact_bytes_once() {
        let fixture = Fixture::new();
        let report = fixture.read(&fixture.body).unwrap();
        assert_eq!(report["source"], "executor");
        assert_eq!(report["snapshotId"], fixture.snapshot);
        assert_eq!(report["executorCommitId"], fixture.body["snapshotId"]);
        assert_eq!(report["manualAcceptance"]["status"], "not_run");
        let check = &report["commands"][0];
        assert_eq!(check["stdoutTruncated"], false);
        assert_eq!(check["stdout"], fixture.body["commands"][0]["stdout"]);
        assert!(check.get("stdoutPath").is_none());
        let archived = fixture
            .workspace
            .root
            .join(report["archiveFile"].as_str().unwrap());
        let bytes = fs::read(&archived).unwrap();
        assert_eq!(fixture.body.to_string().as_bytes(), bytes);
        assert_eq!(report["sha256"], format!("{:x}", Sha256::digest(&bytes)));
        assert_eq!(fixture.read(&fixture.body).unwrap(), report);
        assert_eq!(fs::read_dir(&fixture.workspace.root).unwrap().count(), 1);
        fs::write(&archived, b"corrupt").unwrap();
        assert_eq!(
            fixture.read(&fixture.body).unwrap_err(),
            "executor_report_archive_failed"
        );
        assert_eq!(fs::read(archived).unwrap(), b"corrupt");
    }

    #[test]
    fn archives_bom_verbatim_and_compacts_only_oversized_log_payloads() {
        let fixture = Fixture::new();
        let mut body = fixture.body.clone();
        body["commands"][0]["stdout"] = json!("演".repeat(MAX_JSON_BYTES / 2));
        let mut bytes = b"\xef\xbb\xbf".to_vec();
        bytes.extend(serde_json::to_vec(&body).unwrap());
        fs::write(fixture.dropbox.join("verification.json"), &bytes).unwrap();
        let report = read(&fixture.workspace, &fixture.dispatch, &fixture.snapshot)
            .unwrap()
            .unwrap();
        assert_eq!(report["sha256"], format!("{:x}", Sha256::digest(&bytes)));
        let name = report["archiveFile"].as_str().unwrap();
        assert_eq!(fs::read(fixture.workspace.root.join(name)).unwrap(), bytes);
        assert!(report.to_string().len() <= MAX_JSON_BYTES);
        let check = &report["commands"][0];
        assert_eq!(check["stdoutTruncated"], true);
        assert!(check["stdout"].as_str().unwrap().len() <= MAX_LOG_BYTES);
        assert!(body["commands"][0]["stdout"]
            .as_str()
            .unwrap()
            .ends_with(check["stdout"].as_str().unwrap()));
        assert_eq!(check["stderrTruncated"], false);
    }

    #[test]
    fn verifies_frozen_archive_and_recovers_only_identical_missing_bytes() {
        let fixture = Fixture::new();
        let report = fixture.read(&fixture.body).unwrap();
        let archived = fixture
            .workspace
            .root
            .join(report["archiveFile"].as_str().unwrap());
        let submitted = fixture.dropbox.join("verification.json");
        let original = fs::read(&submitted).unwrap();
        let ensure = |existing: &Value| {
            ensure_archive(
                &fixture.workspace,
                &fixture.dispatch,
                &fixture.snapshot,
                existing,
            )
        };
        fs::remove_file(&submitted).unwrap();
        ensure(&report).unwrap();
        let mut legacy = report.clone();
        compact_logs(legacy["commands"].as_array_mut().unwrap());
        ensure(&legacy).unwrap();
        let mut bad = report.clone();
        bad["archiveFile"] = json!("../other");
        assert!(ensure(&bad).is_err());
        for key in ["treeId", "dispatchId", "executorCommitId"] {
            bad = report.clone();
            bad[key] = json!("bad");
            assert!(ensure(&bad).is_err());
        }
        fs::remove_file(&archived).unwrap();
        assert!(ensure(&report).is_err());
        let mut different = original.clone();
        different.push(b' ');
        fs::write(&submitted, &different).unwrap();
        assert!(ensure(&report).is_err());
        assert!(!archived.exists());
        fs::write(&submitted, &original).unwrap();
        ensure(&report).unwrap();
        assert_eq!(fs::read(&archived).unwrap(), original);
        fs::write(&archived, &different).unwrap();
        assert!(ensure(&report).is_err());
        assert_eq!(fs::read(&archived).unwrap(), different);
    }

    #[test]
    fn refuses_stale_or_inconsistent_reports_and_preserves_failed_checks() {
        let fixture = Fixture::new();
        for (path, bad) in [
            ("/dispatchId", json!("other")),
            ("/snapshotId", json!("HEAD")),
            ("/treeId", json!("different")),
            ("/commands/0/treeId", json!("bad")),
            ("/commands/0/snapshotId", json!(fixture.snapshot)),
            ("/commands/0/snapshotStillCurrent", json!(false)),
            ("/commands/0/argv", json!([])),
            ("/commands/0/exitCode", json!(1)),
            ("/commands/0/exitCode", Value::Null),
            ("/commands/0/status", json!("failed")),
            ("/status", json!("failed")),
        ] {
            let mut modified = fixture.body.clone();
            *modified.pointer_mut(path).unwrap() = bad;
            assert!(fixture.read(&modified).is_err(), "{path}");
        }
        assert_eq!(fs::read_dir(&fixture.workspace.root).unwrap().count(), 0);
        let mut failed = fixture.body.clone();
        failed["status"] = json!("failed");
        failed["commands"][0]["status"] = json!("failed");
        failed["commands"][0]
            .as_object_mut()
            .unwrap()
            .remove("name");
        failed["commands"][0]["exitCode"] = json!(7);
        assert_eq!(fixture.read(&failed).unwrap()["commands"][0]["exitCode"], 7);
        failed["commands"][0]["exitCode"] = Value::Null;
        failed["commands"][0]["interrupted"] = json!(true);
        assert_eq!(
            fixture.read(&failed).unwrap()["commands"][0]["interrupted"],
            true
        );
    }

    #[test]
    fn limits_input_and_reads_only_the_fixed_dispatch_path() {
        let fixture = Fixture::new();
        assert!(
            read(&fixture.workspace, &fixture.dispatch, &fixture.snapshot)
                .unwrap()
                .is_none()
        );
        assert!(read(&fixture.workspace, "../elsewhere", &fixture.snapshot).is_err());
        fs::write(
            fixture.dropbox.join("verification.json"),
            vec![0; MAX_FILE + 1],
        )
        .unwrap();
        assert_eq!(
            read(&fixture.workspace, &fixture.dispatch, &fixture.snapshot).unwrap_err(),
            "executor_report_too_large"
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_for_report_and_directory() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new();
        let other = fixture.base.join("external");
        fs::create_dir(&other).unwrap();
        let external = other.join("verification.json");
        fs::write(&external, fixture.body.to_string()).unwrap();
        let submitted = fixture.dropbox.join("verification.json");
        symlink(&external, &submitted).unwrap();
        assert!(read(&fixture.workspace, &fixture.dispatch, &fixture.snapshot).is_err());
        fs::remove_file(submitted).unwrap();
        fs::remove_dir(&fixture.dropbox).unwrap();
        symlink(other, &fixture.dropbox).unwrap();
        assert!(read(&fixture.workspace, &fixture.dispatch, &fixture.snapshot).is_err());
    }
}
