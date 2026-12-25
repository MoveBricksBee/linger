//! Development uses the selected checkout. Review uses a run-owned detached snapshot.
use super::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub root: PathBuf,
    pub source: PathBuf,
    pub source_head: String,
    pub baseline: String,
    pub excluded: Vec<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub runtime_files: Vec<String>,
    /// Reconstructed from the run binding, never written into the original owner record.
    #[serde(skip)]
    pub(super) isolated_repair: bool,
    /// True when this concurrent run executes inside its own worktree under `root/execute`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub isolated_execute: bool,
}

fn command(path: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C")
        .arg(display_path(path))
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x08000000);
    }
    c
}
fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = command(path)
        .args(args.iter().map(|arg| display_path(Path::new(arg))))
        .output()
        .map_err(|e| format!("git_unavailable:{e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git_failed:{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(out.stdout)
}
pub fn display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(unc) = raw.strip_prefix("\\\\?\\UNC\\") {
        return format!("//{}", unc.replace('\\', "/"));
    }
    raw.strip_prefix("\\\\?\\").unwrap_or(&raw).to_string()
}
fn text(path: &Path, args: &[&str]) -> Result<String> {
    String::from_utf8(git(path, args)?)
        .map(|s| s.trim().to_string())
        .map_err(|_| "non_utf8_git_result".into())
}
fn relative(s: &str, configured: bool) -> Result<PathBuf> {
    let p = Path::new(s);
    // A configured runtime file can come from a template saved on another OS.
    // Git-enumerated names keep the native filesystem's path semantics.
    let invalid_portable_path = configured && (s.starts_with('\\')
        || matches!(s.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
        || s.split(['/', '\\']).any(|part| part == ".." || part.eq_ignore_ascii_case(".git")));
    if p.as_os_str().is_empty()
        || invalid_portable_path
        || p.components().any(|c| !matches!(c, Component::Normal(_)))
        || p.components()
            .any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case(".git"))
    {
        return Err("invalid_workspace_relative_path".into());
    }
    Ok(p.to_path_buf())
}
fn paths(raw: &[u8]) -> Result<Vec<String>> {
    raw.split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8(p.to_vec()).map_err(|_| "non_utf8_project_path".into()))
        .collect()
}
fn sensitive(path: &str) -> bool {
    let name = Path::new(path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    name == ".env"
        || name.starts_with(".env.")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || matches!(name.as_str(), "id_rsa" | "id_ed25519" | "credentials.json")
}
pub fn project_root(source: &Path) -> Result<PathBuf> {
    let source = source
        .canonicalize()
        .map_err(|e| format!("workspace_missing:{e}"))?;
    let top = PathBuf::from(text(&source, &["rev-parse", "--show-toplevel"])?)
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if source != top {
        return Err("select_git_repository_root".into());
    }
    Ok(source)
}

fn optional_ref(path: &Path, args: &[&str]) -> Result<Option<String>> {
    let out = command(path)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.code() == Some(1) {
        return Ok(None);
    }
    if !out.status.success() {
        return Err(format!(
            "git_failed:{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    String::from_utf8(out.stdout)
        .map(|s| Some(s.trim_end().to_owned()))
        .map_err(|_| "non_utf8_git_result".into())
}

pub(super) fn current_branch(source: &Path) -> Result<Option<String>> {
    Ok(optional_ref(source, &["symbolic-ref", "--quiet", "HEAD"])?
        .and_then(|s| s.strip_prefix("refs/heads/").map(str::to_owned)))
}

pub fn local_branches(source: &Path) -> Result<(Option<String>, Vec<String>)> {
    let current = current_branch(source)?;
    let mut branches: Vec<String> = text(
        source,
        &[
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname:lstrip=2)",
            "refs/heads/",
        ],
    )?
    .lines()
    .map(str::to_owned)
    .collect();
    if let Some(branch) = &current {
        if !branches.contains(branch) {
            branches.insert(0, branch.clone());
        } // Unborn branch.
    }
    Ok((current, branches))
}

pub fn on_branch<T>(
    source: &Path,
    requested: Option<&str>,
    start: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    let (original, available) = local_branches(source)?;
    let target = requested.map(str::trim).filter(|s| !s.is_empty())
        .or(original.as_deref())
        .ok_or("workflow_branch_detached")?;
    if !available.iter().any(|b| b == target) {
        return Err(format!("workflow_branch_missing:{target}"));
    }
    if original.as_deref() == Some(target) {
        return start(target);
    }
    let head = optional_ref(source, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
    git(
        source,
        &[
            "switch",
            "--no-guess",
            "--no-overwrite-ignore",
            "--",
            target,
        ],
    )
    .map_err(|e| format!("workflow_branch_switch_failed:{e}"))?;
    let result = start(target);
    if let Err(error) = &result {
        if current_branch(source)?.as_deref() == Some(target) {
            let rollback = match (&original, &head) {
                (Some(branch), Some(_)) => git(
                    source,
                    &[
                        "switch",
                        "--no-guess",
                        "--no-overwrite-ignore",
                        "--",
                        branch,
                    ],
                ),
                (None, Some(commit)) => git(
                    source,
                    &["switch", "--detach", "--no-overwrite-ignore", "--", commit],
                ),
                _ => return Err(format!("{error}; workflow_branch_remains:{target}")),
            };
            if let Err(reason) = rollback {
                return Err(format!("{error}; workflow_branch_restore_failed:{reason}"));
            }
        }
    }
    result
}

impl Workspace {
    pub fn prepare(
        source: &Path,
        data_dir: &Path,
        runtime_files: &[String],
        branch: &str,
    ) -> Result<Self> {
        let source = project_root(source)?;
        let parent = data_dir.join("workflow-runs");
        if data_dir
            .canonicalize()
            .is_ok_and(|p| p.starts_with(&source))
        {
            return Err("workflow_data_directory_inside_project".into());
        }
        fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
        let parent = parent.canonicalize().map_err(|e| e.to_string())?;
        if parent.starts_with(&source) {
            return Err("workflow_data_directory_inside_project".into());
        }
        let root = parent.join(crate::store::gen_id("workspace-"));
        fs::create_dir(&root).map_err(|e| e.to_string())?;
        let mut ws = Self {
            root,
            source_head: optional_ref(&source, &["rev-parse", "--verify", "--quiet", "HEAD"])?
                .unwrap_or_default(),
            source,
            branch: Some(branch.into()),
            runtime_files: runtime_files.to_vec(),
            isolated_repair: false,
            isolated_execute: false,
            baseline: String::new(),
            excluded: vec![],
        };
        ws.save()?;
        let prepared = (|| {
            ws.baseline = ws.checkpoint("Linger workflow baseline")?;
            ws.save()?;
            ws.review_checkout(&ws.baseline)
        })();
        if let Err(error) = prepared {
            ws.discard_unstarted();
            return Err(error);
        }
        Ok(ws)
    }

    /// Prepare an isolated execution worktree without switching or editing `source`.
    pub fn prepare_isolated(
        source: &Path,
        data_dir: &Path,
        runtime_files: &[String],
        requested_branch: Option<&str>,
    ) -> Result<Self> {
        let source = project_root(source)?;
        let (original, available) = local_branches(&source)?;
        let target = requested_branch
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(original.as_deref())
            .ok_or("workflow_branch_detached")?;
        if !available.iter().any(|b| b == target) {
            return Err(format!("workflow_branch_missing:{target}"));
        }
        let parent = data_dir.join("workflow-runs");
        if data_dir.canonicalize().is_ok_and(|p| p.starts_with(&source)) {
            return Err("workflow_data_directory_inside_project".into());
        }
        fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
        let parent = parent.canonicalize().map_err(|e| e.to_string())?;
        if parent.starts_with(&source) {
            return Err("workflow_data_directory_inside_project".into());
        }
        let root = parent.join(crate::store::gen_id("workspace-"));
        let owner = root
            .file_name()
            .and_then(|v| v.to_str())
            .ok_or("workspace_owner_mismatch")?
            .to_owned();
        fs::create_dir(&root).map_err(|e| e.to_string())?;
        let mut ws = Self {
            root,
            source_head: optional_ref(&source, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{target}")])?
                .unwrap_or_default(),
            source: source.clone(),
            branch: Some(target.into()),
            runtime_files: runtime_files.to_vec(),
            isolated_repair: false,
            isolated_execute: false,
            baseline: String::new(),
            excluded: vec![],
        };
        ws.save()?;
        let prepared = (|| {
            if original.as_deref() == Some(target) {
                ws.baseline = ws.checkpoint("Linger workflow baseline")?;
            } else {
                ws.baseline = optional_ref(&source, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{target}")])?
                    .ok_or_else(|| format!("workflow_branch_missing:{target}"))?;
            }
            let run_branch = format!("linger/wf-{owner}");
            let exec_dir = ws.root.join("execute");
            git(
                &source,
                &[
                    "worktree",
                    "add",
                    "-b",
                    &run_branch,
                    "--",
                    &display_path(&exec_dir),
                    &ws.baseline,
                ],
            )?;
            ws.isolated_execute = true;
            ws.branch = Some(run_branch);
            ws.save()?;
            ws.review_checkout(&ws.baseline)
        })();
        if let Err(error) = prepared {
            ws.discard_unstarted();
            return Err(error);
        }
        Ok(ws)
    }
    fn save(&self) -> Result<()> {
        fs::write(
            self.root.join("owner.json"),
            serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())
    }
    pub fn load(root: &Path) -> Result<Self> {
        let canonical = root.canonicalize().map_err(|e| e.to_string())?;
        let ws: Self = serde_json::from_slice(
            &fs::read(canonical.join("owner.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        if ws.root != canonical
            || !canonical
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .starts_with("workspace-")
        {
            return Err("workspace_owner_mismatch".into());
        }
        Ok(ws)
    }
    pub fn execution(&self) -> PathBuf {
        if self.isolated_repair {
            self.root.join("repair")
        } else if self.isolated_execute {
            self.root.join("execute")
        } else if self.branch.is_some() {
            self.source.clone()
        } else {
            self.root.join("execute")
        }
    }
    pub fn ensure_branch(&self) -> Result<()> {
        if let Some(expected) = &self.branch {
            if current_branch(&self.execution())?.as_ref() != Some(expected) {
                return Err(format!("workflow_checkout_changed:{expected}"));
            }
        }
        Ok(())
    }

    fn repair_branch(&self) -> Result<String> {
        let owner = self.root.file_name().and_then(|v| v.to_str()).ok_or("workspace_owner_mismatch")?;
        Ok(format!("linger/repair-{owner}"))
    }

    /// Restore bindings written by runs that already moved to an isolated repair.
    pub fn bind_run_checkout(mut self, run_path: Option<&str>, branch: Option<&str>) -> Result<Self> {
        let repair = self.root.join("repair");
        let repair_branch = self.repair_branch()?;
        if run_path != Some(display_path(&repair).as_str()) {
            if branch == Some(&repair_branch) { return Err("repair_workspace_binding_mismatch".into()); }
            return Ok(self);
        }
        if branch != Some(&repair_branch) { return Err("repair_workspace_binding_mismatch".into()); }
        self.owned(&repair)?;
        let top = project_root(&repair)?;
        let common = |path| text(path, &["rev-parse", "--path-format=absolute", "--git-common-dir"]);
        if !same_file::is_same_file(&top, &repair).unwrap_or(false)
            || !same_file::is_same_file(common(&self.source)?, common(&repair)?).unwrap_or(false) {
            return Err("repair_workspace_binding_mismatch".into());
        }
        self.branch = Some(repair_branch);
        self.isolated_repair = true;
        self.ensure_branch()?;
        Ok(self)
    }

    pub(super) fn repair_source_tree(&self, snapshot: &str) -> Result<Option<String>> {
        let reviewed = self.commit_tree_id(snapshot)?;
        let current = self.working_tree()?;
        if current == reviewed {
            return Ok(None);
        }
        // Keep even unstaged and untracked source blobs readable during a
        // long repair. This ref belongs to the run's detached review worktree.
        let review = self.review();
        self.owned(&review)?;
        git(&review, &["update-ref", &format!("refs/worktree/linger-repair/{current}"), &current])?;
        Ok(Some(current))
    }
    pub fn review(&self) -> PathBuf {
        self.root.join("review")
    }
    pub fn discard_unstarted(&self) {
        if self.branch.is_none()
            || self.owned(&self.root).is_err()
            || self.root.starts_with(&self.source)
            || self.root.parent().and_then(Path::file_name)
                != Some(std::ffi::OsStr::new("workflow-runs"))
        {
            return;
        }
        if self.review().exists()
            && (self.owned(&self.review()).is_err()
                || git(
                    &self.source,
                    &[
                        "worktree",
                        "remove",
                        "--force",
                        "--",
                        &display_path(&self.review()),
                    ],
                )
                .is_err())
        {
            return;
        }
        if self.isolated_execute {
            let exec_dir = self.root.join("execute");
            if exec_dir.exists()
                && (self.owned(&exec_dir).is_err()
                    || git(
                        &self.source,
                        &[
                            "worktree",
                            "remove",
                            "--force",
                            "--",
                            &display_path(&exec_dir),
                        ],
                    )
                    .is_err())
            {
                return;
            }
            if let Some(branch) = self.branch.as_deref().filter(|b| b.starts_with("linger/wf-")) {
                let _ = git(&self.source, &["branch", "-D", "--", branch]);
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
    fn owned(&self, path: &Path) -> Result<()> {
        let saved = Self::load(&self.root)?;
        if saved.source != self.source
            || !path
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(&self.root)
        {
            return Err("workspace_ownership_failed".into());
        }
        Ok(())
    }
    fn working_tree(&self) -> Result<String> {
        if self.branch.is_none() && !self.isolated_repair && !self.isolated_execute {
            // In-progress runs created before direct branch development keep their own index.
            self.owned(&self.execution())?;
            git(&self.execution(), &["add", "-A", "--", "."])?;
            return text(&self.execution(), &["write-tree"]);
        }
        self.ensure_branch()?;
        self.owned(&self.root)?;
        let checkout = self.execution();
        let files = paths(&git(
            &checkout,
            &[
                "ls-files",
                "--cached",
                "--others",
                "--exclude-standard",
                "-z",
            ],
        )?)?;
        let mut names = BTreeSet::new();
        for name in files.iter().chain(&self.runtime_files) {
            let explicit = self.runtime_files.contains(name);
            if !explicit && sensitive(name) {
                continue;
            }
            let path = checkout.join(relative(name, explicit)?);
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(e)
                    if !explicit
                        && matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) =>
                {
                    continue
                }
                Err(e) => return Err(format!("snapshot_file:{name}:{e}")),
            };
            // A directory can replace a tracked file. Git enumerates the new files individually.
            if metadata.is_dir() && !explicit && !path.join(".git").exists() {
                continue;
            }
            if !path
                .canonicalize()
                .map_err(|e| e.to_string())?
                .starts_with(&checkout)
                || !(metadata.is_file() || metadata.is_dir() && !explicit)
            {
                return Err(format!("unsafe_runtime_file:{name}"));
            }
            names.insert(name.as_str());
        }
        // A separate index also preserves staged changes, partial staging and intent-to-add entries.
        let index = self.root.join(crate::store::gen_id("snapshot-index-"));
        let pathspec = index.with_extension("paths");
        let indexed = |args: &[&str]| -> Result<Vec<u8>> {
            let out = command(&checkout)
                .env("GIT_INDEX_FILE", display_path(&index))
                .env("GIT_LITERAL_PATHSPECS", "1")
                .args(args)
                .output()
                .map_err(|e| e.to_string())?;
            if !out.status.success() {
                return Err(format!(
                    "git_failed:{}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            Ok(out.stdout)
        };
        let capture = || -> Result<String> {
            indexed(&["read-tree", "--empty"])?;
            if !names.is_empty() {
                let mut bytes = Vec::new();
                for name in names {
                    bytes.extend_from_slice(name.as_bytes());
                    bytes.push(0);
                }
                fs::write(&pathspec, bytes).map_err(|e| e.to_string())?;
                indexed(&[
                    "add",
                    "--force",
                    "--pathspec-file-nul",
                    &format!("--pathspec-from-file={}", display_path(&pathspec)),
                ])?;
            }
            let tree = String::from_utf8(indexed(&["write-tree"])?).map_err(|e| e.to_string())?;
            self.ensure_branch()?;
            Ok(tree.trim().to_owned())
        };
        let result = capture();
        let _ = fs::remove_file(&index);
        let _ = fs::remove_file(&pathspec);
        result
    }
    pub fn checkpoint(&self, message: &str) -> Result<String> {
        let tree = self.working_tree()?;
        let mut args = vec![
            "-c",
            "user.name=Linger",
            "-c",
            "user.email=linger@localhost",
            "commit-tree",
            &tree,
        ];
        if !self.source_head.is_empty() {
            args.extend(["-p", &self.source_head]);
        }
        args.extend(["-m", message]);
        text(&self.execution(), &args)
    }
    pub fn review_checkout(&self, snapshot: &str) -> Result<()> {
        if !matches!(snapshot.len(), 40 | 64) || !snapshot.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid_snapshot_id".into());
        }
        if !self.review().exists() {
            git(
                &self.source,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    self.review().to_str().ok_or("invalid_review_path")?,
                    snapshot,
                ],
            )?;
        } else {
            self.owned(&self.review())?;
            // This is exclusively the owner-marked generated review tree.
            git(&self.review(), &["reset", "--hard", snapshot])?;
            git(&self.review(), &["clean", "-fdx"])?;
        }
        Ok(())
    }
    pub fn diff(&self, snapshot: &str) -> Result<String> {
        let bytes = git(
            &self.execution(),
            &["diff", "--binary", "--no-color", "--no-ext-diff", "--no-textconv", &self.baseline, snapshot, "--"],
        )?;
        if bytes.len() > 8 * 1024 * 1024 {
            return Err("diff_requires_file_attachment".into());
        }
        String::from_utf8(bytes).map_err(|_| "diff_not_utf8".into())
    }
    pub fn review_hash(&self) -> Result<String> {
        self.owned(&self.review())?;
        tree_hash(&self.review())
    }
    /// Resolve an exact commit object without consulting mutable replace refs or the worktree.
    pub(super) fn commit_tree_id(&self, commit: &str) -> Result<String> {
        if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid_snapshot_id".into());
        }
        let resolved = text(&self.source, &[
            "--no-replace-objects", "rev-parse", &format!("{commit}^{{commit}}"), &format!("{commit}^{{tree}}"),
        ])?;
        let (object, tree) = resolved.split_once('\n').ok_or("invalid_snapshot_id")?;
        if !object.trim_end().eq_ignore_ascii_case(commit) {
            return Err("invalid_snapshot_id".into());
        }
        Ok(tree.to_owned())
    }
    pub fn snapshot_is_current(&self, snapshot: &str) -> Result<bool> {
        Ok(self.working_tree()?
            == text(
                &self.execution(),
                &["rev-parse", &format!("{snapshot}^{{tree}}")],
            )?)
    }
}

fn tree_hash(root: &Path) -> Result<String> {
    fn walk(root: &Path, path: &Path, files: &mut BTreeSet<PathBuf>) -> Result<()> {
        for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_name() == ".git" {
                continue;
            }
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_symlink() {
                return Err("review_symlink_detected".into());
            }
            if kind.is_dir() {
                walk(root, &entry.path(), files)?;
            } else if kind.is_file() {
                files.insert(
                    entry
                        .path()
                        .strip_prefix(root)
                        .map_err(|e| e.to_string())?
                        .to_path_buf(),
                );
            }
        }
        Ok(())
    }
    let mut files = BTreeSet::new();
    walk(root, root, &mut files)?;
    let mut hash = Sha256::new();
    for path in files {
        let absolute = root.join(&path);
        if fs::symlink_metadata(&absolute).map_err(|e| e.to_string())?.is_symlink() {
            return Err("review_symlink_detected".into());
        }
        let mut file = fs::File::open(absolute).map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        let name = path.to_string_lossy();
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update(len.to_le_bytes());
        // Keep the original serialized hash while bounding each read even if
        // another process appends to the file during the check.
        let copied = io::copy(&mut (&mut file).take(len), &mut hash).map_err(|e| e.to_string())?;
        if copied != len || file.metadata().map_err(|e| e.to_string())?.len() != len {
            return Err("review_modified_snapshot".into());
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamed_review_tree_hash_matches_persisted_format() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-review-hash-"));
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("z"), [0u8, 255]).unwrap();
        fs::write(root.join("sub").join("empty"), []).unwrap();
        fs::write(root.join("a"), "abc").unwrap();
        fs::write(root.join(".git"), "ignored").unwrap();
        let mut expected = Sha256::new();
        for (path, bytes) in [
            (PathBuf::from("a"), &b"abc"[..]),
            (PathBuf::from("sub").join("empty"), &b""[..]),
            (PathBuf::from("z"), &[0, 255][..]),
        ] {
            let path = path.to_string_lossy();
            expected.update((path.len() as u64).to_le_bytes());
            expected.update(path.as_bytes());
            expected.update((bytes.len() as u64).to_le_bytes());
            expected.update(bytes);
        }
        assert_eq!(tree_hash(&root).unwrap(), format!("{:x}", expected.finalize()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn streamed_review_tree_hash_accepts_large_snapshots() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-large-review-"));
        fs::create_dir(&root).unwrap();
        fs::File::create(root.join("large")).unwrap().set_len(201 * 1024 * 1024).unwrap();
        assert_eq!(tree_hash(&root).unwrap().len(), 64);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repair_captures_intervening_edits_on_the_bound_branch_and_loads_existing_bindings() {
        let base = std::env::temp_dir().join(crate::store::gen_id("linger-repair-"));
        let source = base.join("project");
        fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "-b", "main"]).unwrap();
        fs::write(source.join("code"), "baseline").unwrap();
        git(&source, &["add", "code"]).unwrap();
        git(&source, &["-c","user.name=Test","-c","user.email=test@localhost","commit","-m","baseline"]).unwrap();
        let ws = Workspace::prepare(&source, &base.join("data"), &[], "main").unwrap();
        fs::write(source.join("code"), "in review").unwrap();
        let snapshot = ws.checkpoint("reviewed").unwrap();
        ws.review_checkout(&snapshot).unwrap();
        fs::write(source.join("code"), "staged edits").unwrap();
        git(&source, &["add", "code"]).unwrap();
        fs::write(source.join("code"), "later user edits").unwrap();
        fs::write(source.join("new.txt"), "concurrent work").unwrap();
        fs::write(source.join(".env"), "excluded").unwrap();
        let index = fs::read(source.join(".git/index")).unwrap();
        let tree = ws.repair_source_tree(&snapshot).unwrap().unwrap();
        assert_eq!(text(&source, &["diff", "--name-only", &snapshot, &tree, "--"]).unwrap(), "code\nnew.txt");
        assert_eq!(text(&ws.review(), &["rev-parse", &format!("refs/worktree/linger-repair/{tree}")]).unwrap(), tree);
        assert_eq!(text(&source, &["show", &format!("{tree}:code")]).unwrap(), "later user edits");
        assert_eq!(fs::read_to_string(source.join("code")).unwrap(), "later user edits");
        assert_eq!(fs::read(source.join(".git/index")).unwrap(), index);
        assert_eq!(text(&source, &["show", ":code"]).unwrap(), "staged edits");

        git(&source, &["switch", "-c", "other"]).unwrap();
        assert_eq!(ws.repair_source_tree(&snapshot).unwrap_err(), "workflow_checkout_changed:main");
        let repair = ws.root.join("repair");
        assert!(!repair.exists());
        let branch = ws.repair_branch().unwrap();
        assert_eq!(current_branch(&source).unwrap().as_deref(), Some("other"));
        git(&source, &["switch", "main"]).unwrap();
        fs::write(source.join("code"), "in review").unwrap();
        fs::remove_file(source.join("new.txt")).unwrap();
        assert_eq!(ws.repair_source_tree(&snapshot).unwrap(), None);
        assert_eq!(fs::read_to_string(ws.review().join("code")).unwrap(), "in review");

        // A saved run from an older host can still use its original binding.
        let path = display_path(&repair);
        git(&source, &["worktree", "add", "-b", &branch, "--", &path, &snapshot]).unwrap();
        assert!(ws.clone().bind_run_checkout(Some(&path), Some("different")).is_err());
        let loaded = Workspace::load(&ws.root).unwrap().bind_run_checkout(Some(&path), Some(&branch)).unwrap();
        assert_eq!(current_branch(&loaded.execution()).unwrap().as_deref(), Some(branch.as_str()));
        assert_eq!(loaded.repair_source_tree(&snapshot).unwrap(), None);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn development_updates_the_project_and_review_preserves_the_users_index() {
        let base = std::env::temp_dir().join(crate::store::gen_id("linger-ws-test-"));
        let source = base.join("source");
        fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "-b", "main"]).unwrap();
        fs::write(source.join("a.txt"), "initial").unwrap();
        git(&source, &["add", "."]).unwrap();
        git(
            &source,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "commit",
                "-m",
                "initial",
            ],
        )
        .unwrap();
        fs::write(source.join("a.txt"), "user staged").unwrap();
        git(&source, &["add", "a.txt"]).unwrap();
        fs::write(source.join("a.txt"), "user dirty").unwrap();
        fs::write(source.join("new.bin"), [0, 1, 255]).unwrap();
        fs::write(source.join(".env"), "secret").unwrap();
        let index = fs::read(source.join(".git/index")).unwrap();
        let initial = text(&source, &["rev-parse", "HEAD"]).unwrap();
        let ws = on_branch(&source, None, |branch| {
            Workspace::prepare(&source, &base.join("data"), &[], branch)
        })
        .unwrap();
        assert_eq!(ws.execution(), source.canonicalize().unwrap());
        assert_eq!(ws.branch.as_deref(), Some("main"));
        assert_eq!(
            fs::read_to_string(ws.execution().join("a.txt")).unwrap(),
            "user dirty"
        );
        assert!(!ws.review().join(".env").exists());
        assert_eq!(
            fs::read_to_string(ws.review().join("a.txt")).unwrap(),
            "user dirty"
        );
        fs::write(ws.execution().join("a.txt"), "implemented").unwrap();
        fs::write(ws.execution().join("new.bin"), [1, 0, 254]).unwrap();
        let snapshot = ws.checkpoint("test snapshot").unwrap();
        ws.review_checkout(&snapshot).unwrap();
        assert!(ws.diff(&snapshot).unwrap().contains("GIT binary patch"));
        let hash = ws.review_hash().unwrap();
        fs::write(ws.review().join("untracked"), "side effect").unwrap();
        assert_ne!(ws.review_hash().unwrap(), hash);
        assert!(ws.snapshot_is_current(&snapshot).unwrap());
        assert_eq!(fs::read(source.join(".git/index")).unwrap(), index);
        assert_eq!(text(&source, &["rev-parse", "HEAD"]).unwrap(), initial);
        assert_eq!(text(&source, &["show", ":a.txt"]).unwrap(), "user staged");
        assert_eq!(
            fs::read_to_string(source.join("a.txt")).unwrap(),
            "implemented"
        );
        git(
            &source,
            &[
                "worktree",
                "remove",
                "--force",
                ws.review().to_str().unwrap(),
            ],
        )
        .unwrap();
        let canonical = base.canonicalize().unwrap();
        assert!(canonical.starts_with(std::env::temp_dir().canonicalize().unwrap()));
        fs::remove_dir_all(canonical).unwrap();
    }
    #[test]
    fn branch_selection_checks_conflicts_and_restores_the_checkout_on_preparation_failure() {
        let base = std::env::temp_dir().join(crate::store::gen_id("linger-branch-test-"));
        fs::create_dir(&base).unwrap();
        git(&base, &["init", "-b", "main"]).unwrap();
        assert_eq!(
            local_branches(&base).unwrap(),
            (Some("main".into()), vec!["main".into()])
        );
        let data = std::env::temp_dir().join(crate::store::gen_id("linger-branch-data-"));
        let unborn = on_branch(&base, None, |branch| {
            Workspace::prepare(&base, &data, &[], branch)
        })
        .unwrap();
        assert!(unborn.source_head.is_empty());
        unborn.discard_unstarted();
        fs::write(base.join("code"), "base").unwrap();
        git(&base, &["add", "code"]).unwrap();
        git(
            &base,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=t@localhost",
                "commit",
                "-m",
                "base",
            ],
        )
        .unwrap();
        git(&base, &["switch", "-c", "feature/other"]).unwrap();
        fs::write(base.join("code"), "other").unwrap();
        git(
            &base,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=t@localhost",
                "commit",
                "-am",
                "other",
            ],
        )
        .unwrap();
        git(&base, &["switch", "main"]).unwrap();
        assert!(on_branch(&base, Some("missing"), |_| Ok(())).is_err());
        fs::write(base.join("code"), "unsaved").unwrap();
        assert!(on_branch(&base, Some("feature/other"), |_| Ok(())).is_err());
        assert_eq!(fs::read_to_string(base.join("code")).unwrap(), "unsaved");
        assert_eq!(current_branch(&base).unwrap().as_deref(), Some("main"));
        fs::write(base.join("code"), "base").unwrap();
        let err = on_branch(&base, Some("feature/other"), |_| {
            Err::<(), _>("binding_failed".into())
        })
        .unwrap_err();
        assert_eq!(err, "binding_failed");
        assert_eq!(current_branch(&base).unwrap().as_deref(), Some("main"));
        let ws = on_branch(&base, Some("feature/other"), |branch| {
            Workspace::prepare(&base, &data, &[], branch)
        })
        .unwrap();
        assert_eq!(
            current_branch(&base).unwrap().as_deref(),
            Some("feature/other")
        );
        assert_eq!(
            fs::read_to_string(ws.review().join("code")).unwrap(),
            "other"
        );
        git(&base, &["switch", "main"]).unwrap();
        assert!(ws.ensure_branch().is_err());
        ws.discard_unstarted();
        for owned in [&base, &data] {
            let path = owned.canonicalize().unwrap();
            assert!(path.starts_with(std::env::temp_dir().canonicalize().unwrap()));
            fs::remove_dir_all(path).unwrap();
        }
    }
    #[test]
    fn runtime_file_paths_cannot_escape_the_project() {
        for p in ["../secret", "C:/secret", r"C:\secret", r"\\server\share", r"..\secret", ".git/config", "/etc/passwd", ""] {
            assert!(relative(p, true).is_err(), "{p}");
        }
        assert!(relative("src/lib.rs", true).is_ok());
        #[cfg(unix)]
        assert!(relative("C:/native-name", false).is_ok());
    }

    #[test]
    fn prepare_isolated_uses_own_worktree_without_switching_source_branch() {
        let base = std::env::temp_dir().join(crate::store::gen_id("linger-ws-iso-"));
        let source = base.join("source");
        fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "-b", "main"]).unwrap();
        fs::write(source.join("file.txt"), "main-base").unwrap();
        git(&source, &["add", "."]).unwrap();
        git(&source, &["-c","user.name=Test","-c","user.email=test@localhost","commit","-m","main"]).unwrap();
        git(&source, &["switch", "-c", "feature"]).unwrap();
        fs::write(source.join("file.txt"), "feature-code").unwrap();
        git(&source, &["add", "."]).unwrap();
        git(&source, &["-c","user.name=Test","-c","user.email=test@localhost","commit","-m","feature"]).unwrap();
        git(&source, &["switch", "main"]).unwrap();
        fs::write(source.join("file.txt"), "main-dirty").unwrap();
        let source_index = fs::read(source.join(".git/index")).unwrap();

        let ws_feature = Workspace::prepare_isolated(&source, &base.join("data"), &[], Some("feature")).unwrap();
        assert!(ws_feature.isolated_execute);
        assert_eq!(ws_feature.execution(), ws_feature.root.join("execute"));
        assert_eq!(current_branch(&source).unwrap().as_deref(), Some("main"));
        assert_eq!(fs::read_to_string(source.join("file.txt")).unwrap(), "main-dirty");
        assert_eq!(fs::read(source.join(".git/index")).unwrap(), source_index);
        assert_eq!(fs::read_to_string(ws_feature.execution().join("file.txt")).unwrap(), "feature-code");
        let branch_name = ws_feature.branch.clone().unwrap();
        assert!(branch_name.starts_with("linger/wf-"));
        ws_feature.discard_unstarted();
        assert!(!ws_feature.root.exists());
        assert_eq!(optional_ref(&source, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch_name}")]).unwrap(), None);

        let ws_main = Workspace::prepare_isolated(&source, &base.join("data"), &[], None).unwrap();
        assert_eq!(fs::read_to_string(ws_main.execution().join("file.txt")).unwrap(), "main-dirty");
        assert_eq!(fs::read(source.join(".git/index")).unwrap(), source_index);
        ws_main.discard_unstarted();
        fs::remove_dir_all(base).unwrap();
    }
}
