use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceSnapshot {
    pub files: BTreeMap<String, String>,
    pub hash: String,
}
const MAX_INPUT_BYTES: u64 = 128 * 1024 * 1024;
const MAX_EXECUTABLE_BYTES: u64 = 512 * 1024 * 1024;

pub fn file_hash(path: &Path) -> Result<String> {
    bounded_file_hash(path, MAX_INPUT_BYTES, "autonomy_input_too_large")
}

/// Tool binaries (including distribution builds of Node) can be much larger
/// than a workspace input. Keep a separate limit without relaxing artifact caps.
pub fn executable_hash(path: &Path) -> Result<String> {
    bounded_file_hash(path, MAX_EXECUTABLE_BYTES, "autonomy_executable_too_large")
}

fn bounded_file_hash(path: &Path, limit: u64, oversized: &str) -> Result<String> {
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if metadata.len() > limit {
        return Err(oversized.into());
    }
    if !metadata.is_file() {
        return Err("autonomy_hash_not_regular_file".into());
    }
    let mut digest = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > limit {
            return Err(oversized.into());
        }
        digest.update(&buf[..n]);
    }
    Ok(format!("{:x}", digest.finalize()))
}
fn walk(root: &Path, dir: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if matches!(
            name.to_str(),
            Some(
                ".linger-inputs"
                    | ".git"
                    | "node_modules"
                    | "target"
                    | ".linger-recon"
                    | ".linger-reference"
                    | ".tmp"
                    | ".venv"
                    | "__pycache__"
            )
        ) {
            continue;
        }
        if paths.len() > 20_000 {
            return Err("autonomy_workspace_too_large".into());
        }
        let ty = entry.file_type().map_err(|e| e.to_string())?;
        if ty.is_dir() {
            walk(root, &entry.path(), paths)?;
        } else {
            paths.push(
                entry
                    .path()
                    .strip_prefix(root)
                    .map_err(|_| "autonomy_input_escape")?
                    .into(),
            );
        }
    }
    Ok(())
}
pub fn snapshot_workspace(root: &Path) -> Result<WorkspaceSnapshot> {
    let root = root
        .canonicalize()
        .map_err(|_| "autonomy_workspace_missing")?;
    let mut git = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        git.creation_flags(0x08000000);
    }
    let output = git
        .args(["-c", "core.fsmonitor=false", "-C"])
        .arg(&root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output();
    let mut paths = match output {
        Ok(out) if out.status.success() => out
            .stdout
            .split(|v| *v == 0)
            .filter(|p| !p.is_empty())
            .map(|p| {
                String::from_utf8(p.to_vec())
                    .map(PathBuf::from)
                    .map_err(|_| "autonomy_non_utf8_path".into())
            })
            .collect::<Result<Vec<_>>>()?,
        _ => {
            let mut paths = vec![];
            walk(&root, &root, &mut paths)?;
            paths
        }
    };
    if paths.is_empty() {
        walk(&root, &root, &mut paths)?;
    }
    hash_paths(&root, paths)
}
fn hash_paths(root: &Path, mut paths: Vec<PathBuf>) -> Result<WorkspaceSnapshot> {
    paths.sort();
    paths.dedup();
    if paths.len() > 20_000 {
        return Err("autonomy_workspace_too_large".into());
    }
    let mut files = BTreeMap::new();
    for relative in paths {
        if relative.is_absolute()
            || relative
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err("autonomy_input_escape".into());
        }
        let path = root.join(&relative);
        if !path.exists() {
            continue;
        }
        let actual = path.canonicalize().map_err(|_| "autonomy_input_missing")?;
        if !actual.starts_with(root) {
            return Err("autonomy_linked_input_requires_resource".into());
        }
        if !actual.is_file() {
            continue;
        }
        files.insert(
            relative.to_string_lossy().replace('\\', "/"),
            file_hash(&actual)?,
        );
    }
    let hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&files).map_err(|e| e.to_string())?)
    );
    Ok(WorkspaceSnapshot { files, hash })
}
pub fn capture_artifact(root: &Path, source: &Path, label: &str) -> Result<ArtifactRef> {
    if label.len() > 2000 {
        return Err("autonomy_invalid_artifact_label".into());
    }
    let digest = file_hash(source)?;
    let relative = format!("artifacts/{digest}");
    let target = root.join(&relative);
    fs::create_dir_all(target.parent().ok_or("autonomy_artifact_path")?)
        .map_err(|e| e.to_string())?;
    if !target.exists() {
        let tmp = target.with_extension(format!("{}-{}.tmp", std::process::id(), crate_sequence()));
        fs::copy(source, &tmp).map_err(|e| e.to_string())?;
        if file_hash(&tmp)? != digest {
            let _ = fs::remove_file(&tmp);
            return Err("autonomy_input_changed".into());
        }
        if let Err(e) = fs::rename(&tmp, &target) {
            let _ = fs::remove_file(&tmp);
            if !target.is_file() {
                return Err(e.to_string());
            }
        }
    }
    if file_hash(&target)? != digest {
        return Err("autonomy_artifact_corrupt".into());
    }
    Ok(ArtifactRef {
        label: label.into(),
        sha256: digest,
        relative_path: relative,
    })
}
fn crate_sequence() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
pub fn verify_artifacts(root: &Path, artifacts: &[ArtifactRef]) -> Result<()> {
    let canonical = root
        .canonicalize()
        .map_err(|_| "autonomy_artifact_root_missing")?;
    for a in artifacts {
        let relative = Path::new(&a.relative_path);
        if relative.is_absolute()
            || relative
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err("autonomy_input_escape".into());
        }
        let actual = root
            .join(relative)
            .canonicalize()
            .map_err(|_| "autonomy_artifact_missing")?;
        if !actual.starts_with(&canonical) || file_hash(&actual)? != a.sha256 {
            return Err("autonomy_artifact_changed".into());
        }
    }
    Ok(())
}
pub fn hash_workspace_file(root: &Path, relative: &str) -> Result<String> {
    let root = root
        .canonicalize()
        .map_err(|_| "autonomy_workspace_missing")?;
    let rel = Path::new(relative);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err("autonomy_input_escape".into());
    }
    let path = root
        .join(rel)
        .canonicalize()
        .map_err(|_| "autonomy_check_input_missing")?;
    if !path.starts_with(root) {
        return Err("autonomy_input_escape".into());
    }
    file_hash(&path)
}

/// Compare actual project identities, including Windows extended paths and links.
pub fn same_project(a: &str, b: &str) -> bool {
    match (
        super::Resource::directory(Path::new(a)),
        super::Resource::directory(Path::new(b)),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Durable inputs are staged inside the original workspace so a restricted
/// model can read them without widening its original permission profile.
pub fn stage_artifacts(
    workspace: &Path,
    goal: &str,
    archive: &Path,
    artifacts: &[ArtifactRef],
) -> Result<Vec<PathBuf>> {
    if std::path::Path::new(goal).components().count() != 1
        || !matches!(
            std::path::Path::new(goal).components().next(),
            Some(std::path::Component::Normal(_))
        )
    {
        return Err("autonomy_invalid_input_scope".into());
    }
    verify_artifacts(archive, artifacts)?;
    let workspace = workspace
        .canonicalize()
        .map_err(|_| "autonomy_workspace_missing")?;
    let input_root = workspace.join(".linger-inputs");
    if !input_root.exists() {
        fs::create_dir(&input_root).map_err(|e| e.to_string())?;
    }
    let input_root = input_root.canonicalize().map_err(|e| e.to_string())?;
    if !input_root.starts_with(&workspace) {
        return Err("autonomy_input_escape".into());
    }
    // Restored chat history is local context, not a project deliverable. Keep
    // ordinary git add from publishing it without changing the user's ignore file.
    let ignore = input_root.join(".gitignore");
    const LOCAL_INPUTS: &[u8] = b"# Local Linger context; do not publish.\n*\n";
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ignore)
    {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(LOCAL_INPUTS)
                .and_then(|_| file.sync_all())
                .map_err(|e| e.to_string())?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.to_string()),
    }
    if !ignore
        .canonicalize()
        .map_err(|e| e.to_string())?
        .starts_with(&input_root)
        || fs::read(&ignore).map_err(|e| e.to_string())? != LOCAL_INPUTS
    {
        return Err("autonomy_staged_ignore_changed".into());
    }
    let directory = input_root.join(goal);
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    if !directory
        .canonicalize()
        .map_err(|e| e.to_string())?
        .starts_with(&workspace)
    {
        return Err("autonomy_input_escape".into());
    }
    let mut staged = vec![];
    for artifact in artifacts {
        let ext = Path::new(&artifact.label)
            .extension()
            .and_then(|v| v.to_str())
            .filter(|v| {
                !v.is_empty() && v.len() <= 16 && v.chars().all(|c| c.is_ascii_alphanumeric())
            })
            .unwrap_or("bin");
        let target = directory.join(format!("{}.{}", artifact.sha256, ext));
        if target.exists() {
            if !target
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(&workspace)
                || file_hash(&target)? != artifact.sha256
            {
                return Err("autonomy_staged_input_changed".into());
            }
        } else {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_nanos();
            let temp = directory.join(format!(
                "{}.{}-{}-{}.preparing",
                artifact.sha256,
                std::process::id(),
                stamp,
                crate_sequence()
            ));
            let copy = (|| -> Result<()> {
                let mut output = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temp)
                    .map_err(|e| e.to_string())?;
                let mut source = fs::File::open(archive.join(&artifact.relative_path))
                    .map_err(|e| e.to_string())?;
                std::io::copy(&mut source, &mut output).map_err(|e| e.to_string())?;
                output.sync_all().map_err(|e| e.to_string())?;
                drop(output);
                if file_hash(&temp)? != artifact.sha256 {
                    return Err("autonomy_artifact_changed".into());
                }
                #[cfg(windows)]
                {
                    use std::os::windows::ffi::OsStrExt;
                    #[link(name = "kernel32")]
                    extern "system" {
                        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
                    }
                    let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
                    let to: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
                    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
                        return Err(std::io::Error::last_os_error().to_string());
                    }
                }
                #[cfg(not(windows))]
                {
                    fs::hard_link(&temp, &target).map_err(|e| e.to_string())?;
                    fs::remove_file(&temp).map_err(|e| e.to_string())?;
                }
                Ok(())
            })();
            if copy.is_err() {
                let _ = fs::remove_file(&temp);
            }
            copy?;
        }
        staged.push(target);
    }
    Ok(staged)
}

/// Deliverables must not inherit Git's ignore policy. Dependencies and context
/// archives remain excluded by default; explicit outputs can select build trees.
pub fn validate_output_paths(outputs: &[String]) -> Result<()> {
    if outputs.len() > 128 {
        return Err("autonomy_too_many_outputs".into());
    }
    for output in outputs {
        let path = Path::new(output);
        if output.is_empty()
            || output.len() > 2000
            || path.is_absolute()
            || path
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
            || path
                .components()
                .any(|c| matches!(c.as_os_str().to_str(), Some(".git" | ".linger-inputs")))
        {
            return Err("autonomy_invalid_output_path".into());
        }
    }
    Ok(())
}
fn walk_deliverables(
    root: &Path,
    dir: &Path,
    paths: &mut Vec<PathBuf>,
    explicit: bool,
) -> Result<()> {
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if matches!(name.to_str(), Some(".git" | ".linger-inputs"))
            || (!explicit
                && matches!(
                    name.to_str(),
                    Some(
                        "node_modules"
                            | "target"
                            | ".linger-recon"
                            | ".linger-reference"
                            | ".tmp"
                            | ".venv"
                            | "__pycache__"
                            | ".pytest_cache"
                            | ".cache"
                            | ".coverage"
                            | "coverage"
                            | "test-results"
                            | "playwright-report"
                    )
                ))
        {
            continue;
        }
        if paths.len() >= 20_000 {
            return Err("autonomy_workspace_too_large".into());
        }
        let ty = entry.file_type().map_err(|e| e.to_string())?;
        if ty.is_dir() {
            walk_deliverables(root, &entry.path(), paths, explicit)?;
        } else {
            paths.push(
                entry
                    .path()
                    .strip_prefix(root)
                    .map_err(|_| "autonomy_input_escape")?
                    .into(),
            );
        }
    }
    Ok(())
}
pub fn snapshot_artifacts(root: &Path, outputs: &[String]) -> Result<WorkspaceSnapshot> {
    validate_output_paths(outputs)?;
    let root = root
        .canonicalize()
        .map_err(|_| "autonomy_workspace_missing")?;
    let mut files = snapshot_workspace(&root)?.files;
    let mut paths = vec![];
    if outputs.is_empty() {
        walk_deliverables(&root, &root, &mut paths, false)?;
    }
    for output in outputs {
        let path = root.join(output);
        if !path.exists() {
            files.insert(format!("@missing:{output}"), String::new());
            continue;
        }
        let actual = path.canonicalize().map_err(|_| "autonomy_output_missing")?;
        if !actual.starts_with(&root) {
            return Err("autonomy_output_escape".into());
        }
        if actual.is_dir() {
            walk_deliverables(&root, &path, &mut paths, true)?;
        } else {
            paths.push(PathBuf::from(output));
        }
    }
    files.extend(hash_paths(&root, paths)?.files);
    let hash = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(
                &serde_json::json!({"schema":"deliverables-v2","outputs":outputs,"files":files})
            )
            .map_err(|e| e.to_string())?
        )
    );
    Ok(WorkspaceSnapshot { files, hash })
}
pub fn verify_outputs_present(root: &Path, outputs: &[String]) -> Result<()> {
    validate_output_paths(outputs)?;
    let root = root
        .canonicalize()
        .map_err(|_| "autonomy_workspace_missing")?;
    for output in outputs {
        let path = root
            .join(output)
            .canonicalize()
            .map_err(|_| format!("autonomy_output_missing:{output}"))?;
        if !path.starts_with(&root) {
            return Err("autonomy_output_escape".into());
        }
    }
    Ok(())
}
