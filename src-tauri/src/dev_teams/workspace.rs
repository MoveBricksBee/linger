//! Deterministic, bounded copies. No source mutation, command execution or recursive cleanup.
use super::{quality, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
const MAX_FILES: usize = 10_000;
const MAX_FILE: u64 = 16 * 1024 * 1024;
const MAX_TREE: u64 = 128 * 1024 * 1024;
const MARKER: &str = ".linger-manifest.json";
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Entry {
    pub path: String,
    pub bytes: u64,
    pub hash: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Manifest {
    pub version: u32,
    pub files: Vec<Entry>,
    pub directories: Vec<String>,
    pub tree_hash: String,
    pub excluded: Vec<String>,
}
fn io(error: std::io::Error) -> String {
    format!("team_workspace_io: {error}")
}
fn entry_path(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for component in relative.split('/') {
        path.push(component);
    }
    path
}
fn reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}
fn directory(path: &Path) -> Result<PathBuf> {
    let meta = fs::symlink_metadata(path).map_err(io)?;
    if reparse(&meta) || !meta.is_dir() {
        return Err("team_workspace_link_or_type".into());
    }
    fs::canonicalize(path).map_err(io)
}
fn excluded(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        ".git"
            | "node_modules"
            | "target"
            | "release"
            | "__pycache__"
            | ".ssh"
            | ".aws"
            | ".codex"
            | ".credentials"
    ) || name == ".env"
        || name.starts_with(".env.")
}
pub(super) fn digest(path: &Path) -> Result<(String, u64)> {
    use sha2::{Digest, Sha256};
    let meta = fs::symlink_metadata(path).map_err(io)?;
    if reparse(&meta) || !meta.is_file() || meta.len() > MAX_FILE {
        return Err("team_workspace_link_or_size".into());
    }
    let mut file = File::open(path).map_err(io)?;
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(io)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_FILE {
            return Err("team_workspace_file_too_large".into());
        }
        hash.update(&buffer[..n]);
    }
    if total != meta.len() {
        return Err("team_workspace_changed".into());
    }
    Ok((format!("{:x}", hash.finalize()), total))
}
fn walk(
    root: &Path,
    relative: &Path,
    files: &mut Vec<Entry>,
    directories: &mut Vec<String>,
    skipped: &mut Vec<String>,
    total: &mut u64,
) -> Result<()> {
    let here = root.join(relative);
    if !directory(&here)?.starts_with(root) {
        return Err("team_workspace_escape".into());
    }
    let mut entries = fs::read_dir(&here)
        .map_err(io)?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(io)?;
    entries.sort_by_key(|e| e.file_name());
    for item in entries {
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| "team_workspace_filename")?;
        let rel = relative.join(&name);
        let normalized = rel
            .to_str()
            .ok_or("team_workspace_filename")?
            .replace('\\', "/");
        if name == MARKER {
            continue;
        }
        if excluded(&name) {
            skipped.push(normalized);
            continue;
        }
        if name.is_empty()
            || name.contains(['\\', ':', '\0'])
            || name.ends_with(['.', ' '])
            || normalized.len() > 240
        {
            return Err("team_workspace_filename".into());
        }
        let path = root.join(&rel);
        let meta = fs::symlink_metadata(&path).map_err(io)?;
        if reparse(&meta) {
            return Err("team_workspace_link_or_type".into());
        }
        if files.len() + directories.len() >= MAX_FILES {
            return Err("team_workspace_tree_too_large".into());
        }
        if meta.is_dir() {
            directories.push(normalized);
            walk(root, &rel, files, directories, skipped, total)?;
        } else if meta.is_file() {
            let (hash, bytes) = digest(&path)?;
            *total = total
                .checked_add(bytes)
                .ok_or("team_workspace_tree_too_large")?;
            if *total > MAX_TREE {
                return Err("team_workspace_tree_too_large".into());
            }
            files.push(Entry {
                path: normalized,
                bytes,
                hash,
            });
        } else {
            return Err("team_workspace_link_or_type".into());
        }
    }
    Ok(())
}
pub(super) fn scan(source: &Path) -> Result<Manifest> {
    let root = directory(source)?;
    let mut files = Vec::new();
    let mut directories = Vec::new();
    let mut skipped = Vec::new();
    walk(
        &root,
        Path::new(""),
        &mut files,
        &mut directories,
        &mut skipped,
        &mut 0,
    )?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    directories.sort();
    skipped.sort();
    let mut names = std::collections::BTreeSet::new();
    if files.iter().any(|e| !names.insert(e.path.to_lowercase())) {
        return Err("team_workspace_case_collision".into());
    }
    let tree_hash =
        quality::fingerprint(&serde_json::json!({"files":files,"directories":directories}))?;
    let manifest = Manifest {
        version: 1,
        files,
        directories,
        tree_hash,
        excluded: skipped,
    };
    if serde_json::to_vec(&manifest)
        .map_err(|e| e.to_string())?
        .len()
        > 3 * 1024 * 1024
    {
        return Err("team_workspace_manifest_too_large".into());
    }
    Ok(manifest)
}
pub(super) fn verify_published(path: &Path) -> Result<Manifest> {
    directory(path)?;
    let marker = path.join(MARKER);
    let meta = fs::symlink_metadata(&marker).map_err(io)?;
    if reparse(&meta) || meta.len() > 4 * 1024 * 1024 {
        return Err("team_workspace_manifest".into());
    }
    let saved: Manifest = serde_json::from_reader(File::open(marker).map_err(io)?)
        .map_err(|_| "team_workspace_manifest")?;
    let actual = scan(path)?;
    if saved.version != 1
        || !actual.excluded.is_empty()
        || saved.files != actual.files
        || saved.directories != actual.directories
        || saved.tree_hash != actual.tree_hash
    {
        return Err("team_workspace_changed".into());
    }
    Ok(saved)
}
pub(super) fn publish_copy(
    source: &Path,
    owned_root: &Path,
    name: &str,
) -> Result<(PathBuf, Manifest)> {
    super::types::id(name)?;
    let source = directory(source)?;
    if !owned_root.is_absolute()
        || owned_root.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
    {
        return Err("team_workspace_escape".into());
    }
    let mut ancestor = owned_root;
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        suffix.push(
            ancestor
                .file_name()
                .ok_or("team_workspace_escape")?
                .to_owned(),
        );
        ancestor = ancestor.parent().ok_or("team_workspace_escape")?;
    }
    let mut expected = directory(ancestor)?;
    for component in suffix.iter().rev() {
        expected.push(component);
    }
    if source.parent().is_none() || expected.starts_with(&source) {
        return Err("team_workspace_overlapping_roots".into());
    }
    fs::create_dir_all(owned_root).map_err(io)?;
    let root = directory(owned_root)?;
    if root != expected {
        return Err("team_workspace_escape".into());
    }
    let destination = root.join(name);
    if destination.exists() {
        return Err("team_workspace_destination_exists".into());
    }
    let pending = root.join(format!(".preparing-{name}"));
    fs::create_dir(&pending).map_err(io)?;
    let manifest = scan(&source)?;
    for directory in &manifest.directories {
        fs::create_dir_all(entry_path(&pending, directory)).map_err(io)?;
    }
    for entry in &manifest.files {
        let target = entry_path(&pending, &entry.path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        let mut input = File::open(entry_path(&source, &entry.path)).map_err(io)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(io)?;
        std::io::copy(
            &mut Read::by_ref(&mut input).take(MAX_FILE + 1),
            &mut output,
        )
        .map_err(io)?;
        output.sync_all().map_err(io)?;
        let (hash, bytes) = digest(&target)?;
        if hash != entry.hash || bytes != entry.bytes {
            return Err("team_workspace_changed".into());
        }
    }
    if scan(&source)? != manifest {
        return Err("team_workspace_changed".into());
    }
    let mut marker = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(pending.join(MARKER))
        .map_err(io)?;
    marker
        .write_all(&serde_json::to_vec(&manifest).map_err(|e| e.to_string())?)
        .map_err(io)?;
    marker.sync_all().map_err(io)?;
    drop(marker);
    verify_published(&pending)?;
    // Both resolved parents must remain inside the exact owned root before the directory move.
    if directory(&root)? != root
        || directory(pending.parent().unwrap())? != root
        || destination.parent() != Some(root.as_path())
    {
        return Err("team_workspace_escape".into());
    }
    fs::rename(&pending, &destination).map_err(|e| format!("team_workspace_publish: {e}"))?;
    Ok((destination, manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (PathBuf, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("linger-team-tree-{}", crate::store::gen_id("")));
        fs::create_dir(&root).unwrap();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::create_dir(source.join("src")).unwrap();
        fs::write(source.join("src/main.txt"), b"dirty input\0binary").unwrap();
        (source, root.join("owned"))
    }
    #[test]
    fn copied_input_preserves_dirty_binary_files_and_verifies_actual_contents() {
        let (source, owned) = fixture();
        let before = scan(&source).unwrap();
        let (path, m) = publish_copy(&source, &owned, "project").unwrap();
        assert_eq!(before, m);
        assert_eq!(verify_published(&path).unwrap(), m);
        assert_eq!(
            fs::read(source.join("src/main.txt")).unwrap(),
            b"dirty input\0binary"
        );
        fs::write(path.join("src/main.txt"), b"tampered").unwrap();
        assert!(verify_published(&path).is_err());
    }
    #[test]
    fn cache_and_local_credentials_are_excluded() {
        let (source, owned) = fixture();
        fs::write(source.join(".env"), b"known fixture credential").unwrap();
        fs::create_dir(source.join("node_modules")).unwrap();
        fs::write(source.join("node_modules/cache"), b"cache").unwrap();
        let (path, m) = publish_copy(&source, &owned, "project").unwrap();
        assert_eq!(m.excluded, vec![".env", "node_modules"]);
        assert!(!path.join(".env").exists());
        assert!(!path.join("node_modules").exists());
    }
    #[test]
    fn destination_is_never_overwritten_and_overlap_is_rejected() {
        let (source, owned) = fixture();
        publish_copy(&source, &owned, "project").unwrap();
        assert!(publish_copy(&source, &owned, "project").is_err());
        assert!(publish_copy(&source, &source.join("nested"), "project").is_err());
        assert!(!source.join("nested").exists());
        assert!(publish_copy(&source, &owned, "../escape").is_err());
    }
    #[test]
    fn added_files_invalidate_published_manifest() {
        let (source, owned) = fixture();
        let (path, _) = publish_copy(&source, &owned, "project").unwrap();
        fs::write(path.join("extra.txt"), b"extra").unwrap();
        assert!(verify_published(&path).is_err());
    }
    #[test]
    fn empty_directories_are_part_of_the_snapshot() {
        let (source, owned) = fixture();
        fs::create_dir(source.join("empty")).unwrap();
        let (path, m) = publish_copy(&source, &owned, "project").unwrap();
        assert!(m.directories.contains(&"empty".into()));
        assert!(path.join("empty").is_dir());
        fs::remove_dir(path.join("empty")).unwrap();
        assert!(verify_published(&path).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn junctions_cannot_import_files_outside_the_selected_input() {
        use std::os::windows::process::CommandExt;
        let (source, owned) = fixture();
        let outside = owned.with_file_name("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("canary.txt"), b"known outside canary").unwrap();
        let status = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(source.join("junction"))
            .arg(&outside)
            .creation_flags(0x08000000)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            publish_copy(&source, &owned, "project").unwrap_err(),
            "team_workspace_link_or_type"
        );
        assert!(!owned.join("project").exists());
        assert_eq!(
            fs::read(outside.join("canary.txt")).unwrap(),
            b"known outside canary"
        );
    }
}
