//! 只读本机 Cursor 登录态，用来问官方用量接口。
//!
//! token 只留在这个进程里，放进发往 cursor.com 的 Cookie。不写日志、不进手机帧。

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

#[derive(Clone, Debug)]
pub struct LocalAuth {
    pub user_id: String,
    pub access_token: String,
    pub email: Option<String>,
}

/// One row from Cursor `globalStorage/account.json` (multi-account manager).
#[derive(Clone, Debug)]
pub struct AccountFileEntry {
    pub email: Option<String>,
    pub user_id: String,
    pub access_token: String,
    pub is_current: bool,
}

impl AccountFileEntry {
    pub fn to_auth(&self) -> LocalAuth {
        LocalAuth {
            user_id: self.user_id.clone(),
            access_token: self.access_token.clone(),
            email: self.email.clone(),
        }
    }

    pub fn key(&self) -> String {
        account_key(&self.user_id, self.email.as_deref())
    }
}

const KEYS: &[&str] = &[
    "cursorAuth/accessToken",
    "cursorAuth/userId",
    "cursorAuth/cachedEmail",
    "cursorAuth/email",
];

pub fn global_db_path() -> Result<PathBuf, String> {
    let path = cursor_global_storage()
        .map(|base| base.join("state.vscdb"))
        .ok_or_else(|| "未登录 Cursor".to_string())?;
    if !path.is_file() {
        return Err("未登录 Cursor".into());
    }
    Ok(path)
}

pub fn read_local_auth(path: &Path) -> Result<LocalAuth, String> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("打开 Cursor 登录库失败: {e}"))?;
    let mut found = std::collections::BTreeMap::new();
    for key in KEYS {
        let value: Option<String> = conn
            .query_row(
                "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = ?1",
                [key],
                |row| row.get(0),
            )
            .ok();
        if let Some(value) = value {
            found.insert(*key, unquote(value));
        }
    }
    let access_token = found
        .get("cursorAuth/accessToken")
        .cloned()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "未登录 Cursor".to_string())?;
    let user_id = found
        .get("cursorAuth/userId")
        .cloned()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "未登录 Cursor".to_string())?;
    let email = found
        .get("cursorAuth/cachedEmail")
        .cloned()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            found
                .get("cursorAuth/email")
                .cloned()
                .filter(|s| !s.is_empty())
        });
    Ok(LocalAuth {
        user_id,
        access_token,
        email,
    })
}

fn unquote(raw: String) -> String {
    let trimmed = raw.trim();
    serde_json::from_str::<String>(trimmed).unwrap_or_else(|_| trimmed.to_string())
}

/// Stable map key for an account: prefer user_id, else email.
pub fn account_key(user_id: &str, email: Option<&str>) -> String {
    let uid = user_id.trim();
    if !uid.is_empty() {
        return uid.to_string();
    }
    email.unwrap_or("").trim().to_lowercase()
}

pub fn accounts_json_path() -> Option<PathBuf> {
    cursor_global_storage().map(|base| base.join("account.json"))
}

fn cursor_global_storage() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        return std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("User")
                .join("globalStorage")
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::env::var_os("APPDATA").map(|base| {
            PathBuf::from(base)
                .join("Cursor")
                .join("User")
                .join("globalStorage")
        })
    }
}

/// Parse `user_01…::jwt` (or percent-encoded separator) into LocalAuth pieces.
pub fn auth_from_session_token(session_token: &str, email: Option<String>) -> Option<LocalAuth> {
    let raw = session_token.trim();
    if raw.is_empty() {
        return None;
    }
    let decoded = {
        // Minimal percent-decode for %3A%3A style separators.
        let mut out = String::with_capacity(raw.len());
        let bytes = raw.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let h = |c: u8| -> Option<u8> {
                    match c {
                        b'0'..=b'9' => Some(c - b'0'),
                        b'a'..=b'f' => Some(c - b'a' + 10),
                        b'A'..=b'F' => Some(c - b'A' + 10),
                        _ => None,
                    }
                };
                if let (Some(a), Some(b)) = (h(bytes[i + 1]), h(bytes[i + 2])) {
                    out.push((a << 4 | b) as char);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i] as char);
            i += 1;
        }
        out
    };
    let (user_id, access_token) = decoded
        .split_once("::")
        .map(|(u, t)| (u.trim(), t.trim()))
        .filter(|(u, t)| !u.is_empty() && !t.is_empty())?;
    Some(LocalAuth {
        user_id: user_id.to_string(),
        access_token: access_token.to_string(),
        email,
    })
}

fn entry_from_account_json(value: &serde_json::Value) -> Option<AccountFileEntry> {
    let email = value
        .get("email")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let is_current = value
        .get("is_current")
        .and_then(|v| v.as_bool())
        .or_else(|| value.get("isCurrent").and_then(|v| v.as_bool()))
        .unwrap_or(false);
    if let Some(session) = value
        .get("workos_cursor_session_token")
        .or_else(|| value.get("workosCursorSessionToken"))
        .and_then(|v| v.as_str())
    {
        if let Some(auth) = auth_from_session_token(session, email.clone()) {
            return Some(AccountFileEntry {
                email: auth.email.clone().or(email),
                user_id: auth.user_id,
                access_token: auth.access_token,
                is_current,
            });
        }
    }
    // Fallback: bare JWT in `token` + user id from JWT sub is not always present;
    // skip rows we cannot turn into a session cookie.
    let _ = value.get("token");
    None
}

pub fn read_account_file_entries() -> Vec<AccountFileEntry> {
    let Some(path) = accounts_json_path() else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let Some(arr) = parsed.as_array() else {
        return Vec::new();
    };
    arr.iter().filter_map(entry_from_account_json).collect()
}

/// Selected account credentials: prefer `account.json` `is_current`, else Cursor `state.vscdb`.
pub fn resolve_selected_auth() -> Result<(String, LocalAuth), String> {
    let entries = read_account_file_entries();
    if let Some(current) = entries.iter().find(|e| e.is_current) {
        return Ok((current.key(), current.to_auth()));
    }
    let path = global_db_path()?;
    let local = read_local_auth(&path)?;
    let key = account_key(&local.user_id, local.email.as_deref());
    // If the live Cursor login matches a saved row, prefer that row's token
    // (usually identical, but keeps account.json as source of truth when present).
    if let Some(matched) = entries.iter().find(|e| {
        e.user_id == local.user_id
            || (local.email.is_some()
                && e.email
                    .as_ref()
                    .map(|m| m.eq_ignore_ascii_case(local.email.as_deref().unwrap_or("")))
                    .unwrap_or(false))
    }) {
        return Ok((matched.key(), matched.to_auth()));
    }
    Ok((key, local))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_token_email_and_strips_json_quotes() {
        let dir = std::env::temp_dir().join(format!("linger-quota-auth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.vscdb");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);")
            .unwrap();
        for (key, value) in [
            ("cursorAuth/accessToken", "abc.def.ghi"),
            ("cursorAuth/userId", "user_01"),
            ("cursorAuth/cachedEmail", "\"a@b.c\""),
        ] {
            conn.execute(
                "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
                (key, value),
            )
            .unwrap();
        }
        let auth = read_local_auth(&path).unwrap();
        assert_eq!(auth.user_id, "user_01");
        assert_eq!(auth.access_token, "abc.def.ghi");
        assert_eq!(auth.email.as_deref(), Some("a@b.c"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_token_is_not_logged_in() {
        let dir =
            std::env::temp_dir().join(format!("linger-quota-auth-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.vscdb");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);")
            .unwrap();
        let err = match read_local_auth(&path) {
            Err(err) => err,
            Ok(_) => panic!("expected missing token"),
        };
        assert_eq!(err, "未登录 Cursor");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_token_splits_user_and_jwt() {
        let auth =
            auth_from_session_token("user_01ABC::eyJhbGciOi.payload.sig", Some("a@b.c".into()))
                .expect("parse");
        assert_eq!(auth.user_id, "user_01ABC");
        assert_eq!(auth.access_token, "eyJhbGciOi.payload.sig");
        assert_eq!(auth.email.as_deref(), Some("a@b.c"));
    }

    #[test]
    fn account_key_prefers_user_id() {
        assert_eq!(account_key("user_01", Some("a@b.c")), "user_01");
        assert_eq!(account_key("", Some("A@B.C")), "a@b.c");
    }
}
