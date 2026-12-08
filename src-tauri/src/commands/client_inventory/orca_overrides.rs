//! Read Orca's host-local settings. Profile selection and storage follow
//! stablyai/orca at client_catalog.json's revision (profile-index-store and
//! profile-state-storage-paths). Only executable tokens leave this module.

use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env, fs,
    io::Read,
    path::{Component, Path, PathBuf},
    time::Duration,
};

const MAX_PROFILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_INDEX_BYTES: u64 = 1024 * 1024;
const MAX_OVERRIDES: usize = 256;

pub(super) fn read_host_overrides() -> HashMap<String, PathBuf> {
    let configured = env::var_os("ORCA_USER_DATA_PATH").map(PathBuf::from);
    let root = profile_root(configured, dirs::config_dir());
    root.and_then(|root| read_profile(&root))
        .unwrap_or_default()
}

// dirs::config_dir follows Application Support, APPDATA, or XDG_CONFIG_HOME.
fn profile_root(configured: Option<PathBuf>, settings_root: Option<PathBuf>) -> Option<PathBuf> {
    let root = match configured.filter(|path| !path.as_os_str().is_empty()) {
        Some(path) => path,
        None => settings_root?.join("orca"),
    };
    local_absolute(&root).then_some(root)
}

fn local_absolute(path: &Path) -> bool {
    path.is_absolute()
        && !path.to_string_lossy().starts_with("//")
        && !path.to_string_lossy().starts_with("\\\\")
        && path.components().all(|part| part != Component::ParentDir)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Index {
    active_profile_id: String,
    profiles: Vec<ProfileId>,
}

#[derive(Deserialize)]
struct ProfileId {
    id: String,
}

#[derive(Deserialize)]
struct Profile {
    settings: Settings,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    #[serde(default)]
    agent_cmd_overrides: HashMap<String, Value>,
}

fn read_profile(root: &Path) -> Option<HashMap<String, PathBuf>> {
    let index_file = root.join("orca-profile-index.json");
    let directory = match fs::symlink_metadata(&index_file) {
        Ok(_) => {
            let index: Index =
                serde_json::from_slice(&read_bounded(&index_file, MAX_INDEX_BYTES)?).ok()?;
            let id = &index.active_profile_id;
            if !valid_id(id) || !index.profiles.iter().any(|p| &p.id == id) {
                return None;
            }
            root.join("profiles").join(id)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => root.to_owned(),
        Err(_) => return None,
    };
    let db = directory.join("profile-state.db");
    let settings = match fs::symlink_metadata(&db) {
        Ok(metadata) if metadata.is_file() => read_database_settings(&db)?,
        Ok(_) => return None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // A missing DB from a migrated profile leaves the legacy file stale.
            for suffix in [".authority", "-wal", "-shm", "-journal"] {
                let name = format!("profile-state.db{suffix}");
                if !matches!(fs::symlink_metadata(directory.join(name)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                {
                    return None;
                }
            }
            let json = read_bounded(&directory.join("orca-data.json"), MAX_PROFILE_BYTES)?;
            serde_json::from_slice::<Profile>(&json).ok()?.settings
        }
        Err(_) => return None,
    };
    if settings.agent_cmd_overrides.len() > MAX_OVERRIDES {
        return None;
    }
    Some(
        settings
            .agent_cmd_overrides
            .into_iter()
            .filter_map(|(id, command)| {
                if !valid_id(&id) {
                    return None;
                }
                let program = executable_token(command.as_str()?)?;
                Some((id, program))
            })
            .collect(),
    )
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    #[cfg(unix)]
    let file = {
        use rustix::fs::{open, Mode, OFlags};
        fs::File::from(
            open(
                path,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .ok()?,
        )
    };
    #[cfg(not(unix))]
    let file = fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn sidecar_size(db: &Path, name: &str) -> Option<u64> {
    match fs::symlink_metadata(db.with_file_name(name)) {
        Ok(meta) if meta.is_file() => Some(meta.len()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(0),
        _ => None,
    }
}

fn read_database_settings(db: &Path) -> Option<Settings> {
    if fs::metadata(db).ok()?.len() > 512 * 1024 * 1024
        || sidecar_size(db, "profile-state.db-journal")? > 0
    {
        return None;
    }
    let live_wal = sidecar_size(db, "profile-state.db-wal")? > 0;
    if live_wal && sidecar_size(db, "profile-state.db-shm")? == 0 {
        return None;
    }
    // Existing WAL readers need SQLite's locking/WAL machinery to see new settings.
    // For a closed profile immutable mode avoids creating new WAL/SHM files.
    let mut uri = tauri::Url::from_file_path(db).ok()?;
    uri.set_query(Some(if live_wal {
        "mode=ro"
    } else {
        "mode=ro&immutable=1"
    }));
    let conn = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .ok()?;
    conn.busy_timeout(Duration::from_millis(50)).ok()?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; BEGIN")
        .ok()?;
    let table: String = conn
        .query_row(
            "SELECT type FROM sqlite_schema WHERE name='profile_state_documents'",
            [],
            |row| row.get(0),
        )
        .ok()?;
    if table != "table" {
        return None;
    }
    let (payload, hash): (String, String) = conn
        .query_row(
            "SELECT payload,content_hash FROM profile_state_documents WHERE domain='settings'
         AND domain_version=1 AND length(CAST(payload AS BLOB))<=?1 AND length(content_hash)=64",
            [MAX_PROFILE_BYTES as i64],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok()?;
    if !live_wal
        && (sidecar_size(db, "profile-state.db-wal")? > 0
            || sidecar_size(db, "profile-state.db-journal")? > 0)
    {
        return None;
    }
    if format!("{:x}", Sha256::digest(payload.as_bytes())) != hash {
        return None;
    }
    serde_json::from_str(&payload).ok()
}

fn executable_token(command: &str) -> Option<PathBuf> {
    let input = command.trim();
    #[cfg(windows)]
    let input = input.strip_prefix("& ").unwrap_or(input).trim_start();
    if input.is_empty() || input.len() > 4096 || input.chars().any(char::is_control) {
        return None;
    }
    // An Orca command field can also hold just a file path, with literal spaces.
    if !input.contains(['|', '&', ';', '<', '>', '$', '`', '"', '\'']) {
        let direct = Path::new(input);
        if local_absolute(direct) && program_supported(direct) && super::executable_file(direct) {
            return Some(direct.to_owned());
        }
    }

    let mut program = String::new();
    let mut first_word = true;
    let mut quote = None;
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        if quote == Some(c) {
            quote = None;
        } else if quote.is_none() && matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if (quote.is_none() && matches!(c, '|' | '&' | ';' | '<' | '>' | '(' | ')' | '#'))
            || (quote != Some('\'') && matches!(c, '$' | '`'))
            || (cfg!(windows) && matches!(c, '%' | '!'))
        {
            return None;
        } else if c == '\\' && cfg!(unix) && quote != Some('\'') {
            let escaped = chars.next()?;
            if first_word {
                program.push(escaped);
            }
        } else if quote.is_none() && c.is_whitespace() {
            first_word = false;
        } else if first_word {
            program.push(c);
        }
    }
    if quote.is_some() || program.is_empty() {
        return None;
    }

    let path = if let Some(relative) = program.strip_prefix("~/") {
        dirs::home_dir()?.join(relative)
    } else {
        PathBuf::from(&program)
    };
    if !program_supported(&path) {
        return None;
    }
    if local_absolute(&path) {
        return super::executable_file(&path).then_some(path);
    }
    let bare = program != "."
        && program != ".."
        && program
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'+' | b'-'));
    bare.then_some(path)
}

fn program_supported(path: &Path) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    !matches!(
        stem.to_ascii_lowercase().as_str(),
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "env"
            | "node"
            | "npx"
            | "python"
            | "python3"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = env::temp_dir().join(format!(
                "linger-orca-overrides-{}-{name}-{}",
                std::process::id(),
                crate::store::now_ms()
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn cli(&self) -> PathBuf {
            let directory = self.0.join("Program Files (test)");
            fs::create_dir(&directory).unwrap();
            let exe = directory.join("alternate-cli.exe");
            fs::write(&exe, "fixture").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
            }
            exe
        }
        fn json(&self, file: &str, value: Value) {
            let path = self.0.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, value.to_string()).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn quoted_program_paths_can_have_spaces_parentheses_and_arguments() {
        let fixture = Fixture::new("quoted");
        let exe = fixture.cli();
        let command = format!("\"{}\" --label \"Agent (test)\"", exe.display());
        assert_eq!(executable_token(&command).as_deref(), Some(exe.as_path()));
        assert_eq!(
            executable_token(exe.to_str().unwrap()).as_deref(),
            Some(exe.as_path())
        );
        assert_eq!(
            executable_token("my-cli --mode review"),
            Some(PathBuf::from("my-cli"))
        );
        for bad in [
            "my-cli; false",
            "my-cli | false",
            "my-cli && false",
            "my-cli $(other)",
            "./my-cli",
            "sub/my-cli",
            "sh -c 'my-cli'",
            "my-cli 'unterminated",
        ] {
            assert!(executable_token(bad).is_none(), "{bad}");
        }
        fs::remove_file(&exe).unwrap();
        assert!(executable_token(&command).is_none());
    }

    #[test]
    fn explicit_root_uses_only_the_active_profiles_settings() {
        let fixture = Fixture::new("profile");
        let root = profile_root(Some(fixture.0.clone()), Some(fixture.0.join("other"))).unwrap();
        assert_eq!(root, fixture.0);
        assert!(profile_root(Some(PathBuf::from("relative")), None).is_none());
        fixture.json(
            "orca-data.json",
            json!({"settings":{"agentCmdOverrides":{"codex":"legacy-cli"}}}),
        );
        assert_eq!(
            read_profile(&root).unwrap()["codex"],
            PathBuf::from("legacy-cli")
        );
        fixture.json(
            "orca-profile-index.json",
            json!({"activeProfileId":"p-1","profiles":[{"id":"p-1"},{"id":"p-2"}]}),
        );
        fixture.json(
            "profiles/p-2/orca-data.json",
            json!({"settings":{"agentCmdOverrides":{"codex":"other-cli"}}}),
        );
        assert!(read_profile(&root).is_none());
        fixture.json("profiles/p-1/orca-data.json", json!({"settings":{"agentCmdOverrides":{"codex":"current-cli","bad":[],"invalid":"x || y"}}}));
        assert_eq!(
            read_profile(&root).unwrap(),
            HashMap::from([("codex".into(), PathBuf::from("current-cli"))])
        );
        fs::write(root.join("profiles/p-1/orca-data.json"), b"{broken").unwrap();
        assert!(read_profile(&root).is_none());
        fixture.json(
            "orca-profile-index.json",
            json!({"activeProfileId":"../p-2","profiles":[{"id":"../p-2"}]}),
        );
        assert!(read_profile(&root).is_none());
    }

    #[test]
    fn database_uses_checked_settings_and_never_falls_back_to_stale_json() {
        let fixture = Fixture::new("database");
        fixture.json(
            "orca-data.json",
            json!({"settings":{"agentCmdOverrides":{"codex":"stale-cli"}}}),
        );
        let db = fixture.0.join("profile-state.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE profile_state_documents(domain TEXT PRIMARY KEY,payload TEXT NOT NULL,domain_version INTEGER NOT NULL,content_hash TEXT NOT NULL)").unwrap();
        let payload = r#"{"agentCmdOverrides":{"codex":"db-cli"}}"#;
        let hash = format!("{:x}", Sha256::digest(payload.as_bytes()));
        conn.execute(
            "INSERT INTO profile_state_documents VALUES('settings',?1,1,?2)",
            [payload, &hash],
        )
        .unwrap();
        drop(conn);
        assert_eq!(
            read_profile(&fixture.0).unwrap()["codex"],
            PathBuf::from("db-cli")
        );
        assert!(!fixture.0.join("profile-state.db-shm").exists());
        fs::write(fixture.0.join("profile-state.db-wal"), b"uncheckpointed").unwrap();
        assert!(read_profile(&fixture.0).is_none());
        fs::remove_file(fixture.0.join("profile-state.db-wal")).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0")
            .unwrap();
        let wal_only = r#"{"agentCmdOverrides":{"codex":"wal-cli"}}"#;
        let wal_hash = format!("{:x}", Sha256::digest(wal_only.as_bytes()));
        conn.execute(
            "UPDATE profile_state_documents SET payload=?1, content_hash=?2",
            [wal_only, &wal_hash],
        )
        .unwrap();
        assert!(sidecar_size(&db, "profile-state.db-wal").unwrap() > 0);
        assert_eq!(
            read_profile(&fixture.0).unwrap()["codex"],
            PathBuf::from("wal-cli")
        );
        conn.execute(
            "UPDATE profile_state_documents SET content_hash=?1",
            ["0".repeat(64)],
        )
        .unwrap();
        drop(conn);
        assert!(read_profile(&fixture.0).is_none());
        fs::remove_file(db).unwrap();
        fs::write(fixture.0.join("profile-state.db.authority"), b"").unwrap();
        assert!(read_profile(&fixture.0).is_none());
    }
}
