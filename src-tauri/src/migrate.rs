//! Bundle identifier 改名后的数据目录搬迁。
//!
//! Tauri 的 `app_data_dir()` 直接由 `tauri.conf.json` 的 `identifier` 拼出来，
//! 因此旧版 identifier 迁至 `com.linger.app` 时，必须接续原有数据目录：
//! `sessions.json` / `settings.json` / `refund.json` 全都还躺在旧目录里，界面上
//! 表现为「会话和设置一夜之间全没了」。这里在 `Store::load` 之前把旧目录搬过来。
//!
//! **拷贝而不是移动**：旧目录留在原地，装回旧版本仍能读到自己的数据；新目录一旦
//! 有内容就不再搬第二次，所以搬迁之后在新版里做的改动不会被旧数据盖回去。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// 改名前的 identifier。这是历史值，不会再变，写死即可。
const LEGACY_IDENTIFIER: &str = crate::legacy_compat::APP_IDENTIFIER;

/// 把旧 identifier 的数据目录拷进 `data_dir`，返回搬迁来源。
///
/// 三种情况都直接返回 `None`：旧目录不存在、旧目录就是新目录（identifier 没改）、
/// 新目录已经有内容（搬过了，或者本来就是新装）。
pub fn adopt_legacy_data_dir(data_dir: &Path) -> io::Result<Option<PathBuf>> {
    let Some(parent) = data_dir.parent() else {
        return Ok(None);
    };
    let legacy = parent.join(LEGACY_IDENTIFIER);
    if legacy == data_dir || !legacy.is_dir() || has_entries(data_dir)? {
        return Ok(None);
    }
    let stage = tempfile::Builder::new()
        .prefix(".linger-profile-migration-")
        .tempdir_in(parent)?;
    let staged_profile = stage.path().join("profile");
    let count = copy_dir(&legacy, &staged_profile)?;
    // Publishing may race an installer or another launch. Only remove an
    // empty directory, and let rename refuse a newly populated destination.
    if has_entries(data_dir)? {
        return Ok(None);
    }
    match fs::remove_dir(data_dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => return Ok(None),
        Err(e) => return Err(e),
    }
    fs::rename(&staged_profile, data_dir)?;
    eprintln!(
        "[migrate] 从 {} 搬入 {} 个文件到 {}",
        legacy.display(),
        count,
        data_dir.display()
    );
    Ok(Some(legacy))
}

fn has_entries(dir: &Path) -> io::Result<bool> {
    match fs::read_dir(dir) {
        Ok(mut entries) => Ok(entries.next().transpose()?.is_some()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<usize> {
    fs::create_dir_all(to)?;
    let mut count = 0;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            count += copy_dir(&src, &dst)?;
        } else {
            fs::copy(&src, &dst)?;
            count += 1;
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "linger-migrate-test-{}-{}-{}",
            std::process::id(),
            crate::store::now_ms(),
            name
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn legacy_files_land_in_the_new_data_dir() {
        let root = temp_root("adopt");
        let legacy = root.join(LEGACY_IDENTIFIER);
        fs::create_dir_all(legacy.join("nested")).unwrap();
        fs::write(legacy.join("settings.json"), "{\"a\":1}").unwrap();
        fs::write(legacy.join("nested").join("refund.json"), "{}").unwrap();

        let data_dir = root.join("com.linger.app");
        assert_eq!(adopt_legacy_data_dir(&data_dir).unwrap(), Some(legacy.clone()));

        assert_eq!(
            fs::read_to_string(data_dir.join("settings.json")).unwrap(),
            "{\"a\":1}"
        );
        assert!(data_dir.join("nested").join("refund.json").is_file());
        // 拷贝而非移动：旧版本装回去还得能读到自己的数据。
        assert!(legacy.join("settings.json").is_file());
    }

    #[test]
    fn a_data_dir_that_already_has_content_is_left_alone() {
        let root = temp_root("occupied");
        let legacy = root.join(LEGACY_IDENTIFIER);
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("settings.json"), "old").unwrap();

        let data_dir = root.join("com.linger.app");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("settings.json"), "new").unwrap();

        assert_eq!(adopt_legacy_data_dir(&data_dir).unwrap(), None);
        assert_eq!(
            fs::read_to_string(data_dir.join("settings.json")).unwrap(),
            "new"
        );
    }

    #[test]
    fn a_fresh_install_without_a_legacy_dir_is_a_no_op() {
        let root = temp_root("fresh");
        let data_dir = root.join("com.linger.app");
        assert_eq!(adopt_legacy_data_dir(&data_dir).unwrap(), None);
        assert!(!data_dir.exists());
    }
    #[cfg(unix)]
    #[test]
    fn failed_migration_keeps_destination_empty_and_retries_after_repair() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join(LEGACY_IDENTIFIER);
        let data_dir = root.path().join("com.linger.app");
        fs::create_dir_all(legacy.join("nested")).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        let unusable = legacy.join("nested/unavailable");
        std::os::unix::fs::symlink("missing", &unusable).unwrap();
        fs::write(legacy.join("sessions.json"), "fixture chat").unwrap();

        assert!(adopt_legacy_data_dir(&data_dir).is_err());
        assert!(!has_entries(&data_dir).unwrap());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
        fs::remove_file(unusable).unwrap();
        assert_eq!(adopt_legacy_data_dir(&data_dir).unwrap(), Some(legacy));
        assert_eq!(fs::read_to_string(data_dir.join("sessions.json")).unwrap(), "fixture chat");
    }

}
