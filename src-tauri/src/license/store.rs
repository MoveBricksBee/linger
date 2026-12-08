//! 本地许可。签过名的响应体和 device_token 放在 `license.secret.json`。
//! 旁边的 `license.json` 只有许可号和到期时间，不含令牌。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{json, Value};

use super::codec::{b64url_decode, b64url_encode};
use super::verify::verify_body;

#[derive(Clone, Debug)]
pub struct Record {
    pub payload: Value,
    pub body: Vec<u8>,
    pub signature: String,
    pub key_id: String,
    pub token: String,
    pub last_ok_at: i64,
    pub seen_wall: i64,
    pub session_replaced: bool,
    pub local_parts: BTreeMap<String, String>,
    pub sid: String,
}

impl Record {
    pub fn lid(&self) -> String {
        text(&self.payload, "lid")
    }

    pub fn did(&self) -> String {
        text(&self.payload, "did")
    }

    pub fn product(&self) -> String {
        text(&self.payload, "product")
    }

    pub fn nickname(&self) -> String {
        text(&self.payload, "nickname")
    }

    pub fn license_status(&self) -> String {
        text(&self.payload, "license_status")
    }

    pub fn exp(&self) -> Option<i64> {
        match self.payload.get("exp") {
            Some(Value::Number(number)) => number.as_i64(),
            _ => None,
        }
    }

    pub fn rby(&self) -> i64 {
        self.payload
            .get("rby")
            .and_then(|value| value.as_i64())
            .unwrap_or(0)
    }

    pub fn hb_interval(&self) -> i64 {
        self.payload
            .get("hb_interval")
            .and_then(|value| value.as_i64())
            .filter(|value| *value > 0)
            .unwrap_or(600)
    }
}

fn text(payload: &Value, key: &str) -> String {
    payload
        .get(key)
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string()
}

pub struct LicenseStore {
    dir: PathBuf,
    keys: BTreeMap<String, [u8; 32]>,
    write: Mutex<()>,
}

impl LicenseStore {
    pub fn new(dir: PathBuf, keys: BTreeMap<String, [u8; 32]>) -> Self {
        Self {
            dir,
            keys,
            write: Mutex::new(()),
        }
    }

    pub fn load(&self) -> Option<Record> {
        let _guard = self.write_lock();
        self.read_secret(&self.secret_path())
            .or_else(|| self.read_secret(&self.secret_path().with_extension("bak")))
    }

    fn read_secret(&self, path: &Path) -> Option<Record> {
        let raw = fs::read(path).ok()?;
        let blob: Value = serde_json::from_slice(&raw).ok()?;
        let body = b64url_decode(blob.get("body_b64")?.as_str()?)?;
        let signature = blob.get("signature")?.as_str()?.to_string();
        let key_id = blob.get("key_id")?.as_str()?.to_string();
        let payload = verify_body(&self.keys, &body, &signature, &key_id).ok()?;
        let local_parts = blob
            .get("local_parts")
            .and_then(|value| value.as_object())
            .map(|map| {
                map.iter()
                    .filter_map(|(key, value)| value.as_str().map(|text| (key.clone(), text.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        Some(Record {
            payload,
            body,
            signature,
            key_id,
            token: blob.get("token").and_then(|value| value.as_str()).unwrap_or("").to_string(),
            last_ok_at: blob.get("last_ok_at").and_then(|value| value.as_i64()).unwrap_or(0),
            seen_wall: blob.get("seen_wall").and_then(|value| value.as_i64()).unwrap_or(0),
            session_replaced: blob
                .get("session_replaced")
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
            local_parts,
            sid: blob.get("sid").and_then(|value| value.as_str()).unwrap_or("").to_string(),
        })
    }

    pub fn save(&self, record: &Record) -> Result<(), String> {
        let _guard = self.write_lock();
        fs::create_dir_all(&self.dir).map_err(|error| error.to_string())?;
        let secret = json!({
            "token": record.token,
            "body_b64": b64url_encode(&record.body),
            "signature": record.signature,
            "key_id": record.key_id,
            "last_ok_at": record.last_ok_at,
            "seen_wall": record.seen_wall,
            "session_replaced": record.session_replaced,
            "local_parts": record.local_parts,
            "sid": record.sid,
        });
        atomic_write(
            &self.secret_path(),
            &serde_json::to_vec(&secret).map_err(|error| error.to_string())?,
        )?;
        let public = json!({
            "lid": record.lid(),
            "did": record.did(),
            "product": record.product(),
            "exp": record.exp(),
            "rby": record.rby(),
            "license_status": record.license_status(),
            "last_ok_at": record.last_ok_at,
        });
        atomic_write(
            &self.public_path(),
            &serde_json::to_vec_pretty(&public).map_err(|error| error.to_string())?,
        )?;
        Ok(())
    }

    pub fn clear(&self) {
        let _guard = self.write_lock();
        for path in [self.secret_path(), self.public_path()] {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(path.with_extension("bak"));
            let _ = fs::remove_file(path.with_extension("tmp"));
        }
    }

    fn write_lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.write.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn secret_path(&self) -> PathBuf {
        self.dir.join("license.secret.json")
    }

    fn public_path(&self) -> PathBuf {
        self.dir.join("license.json")
    }
}

/// 先把旧文件挪到旁边，新文件就位后再删。换名失败就把旧文件搬回去。
/// Windows 的 `rename` 不能覆盖已有文件，所以中间会有一个只有备份、没有正本的窗口；
/// `load` 在正本缺失时读这份备份。
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let bak = path.with_extension("bak");
    fs::write(&tmp, bytes).map_err(|error| error.to_string())?;
    if path.exists() {
        if bak.exists() {
            fs::remove_file(&bak).map_err(|error| error.to_string())?;
        }
        if let Err(error) = fs::rename(path, &bak) {
            let _ = fs::remove_file(&tmp);
            return Err(error.to_string());
        }
    }
    if replace_should_fail() {
        restore_backup(path, &bak);
        let _ = fs::remove_file(&tmp);
        return Err("rename failed".to_string());
    }
    match fs::rename(&tmp, path) {
        Ok(()) => {
            let _ = fs::remove_file(&bak);
            Ok(())
        }
        Err(error) => {
            restore_backup(path, &bak);
            Err(error.to_string())
        }
    }
}

fn restore_backup(path: &Path, bak: &Path) {
    if !path.exists() && bak.exists() {
        let _ = fs::rename(bak, path);
    }
}

fn replace_should_fail() -> bool {
    #[cfg(test)]
    {
        FAIL_REPLACE.with(|cell| cell.get())
    }
    #[cfg(not(test))]
    {
        false
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_REPLACE: std::cell::Cell<bool> = std::cell::Cell::new(false);
}

#[cfg(test)]
pub(crate) fn testing_fail_replace(fail: bool) {
    FAIL_REPLACE.with(|cell| cell.set(fail));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch() -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "linger-license-write-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    struct ResetFail;
    impl Drop for ResetFail {
        fn drop(&mut self) {
            testing_fail_replace(false);
        }
    }

    #[test]
    fn a_failed_rename_leaves_the_previous_license_file() {
        let _reset = ResetFail;
        let path = scratch().join("license.secret.json");
        atomic_write(&path, b"original").unwrap();
        testing_fail_replace(true);
        let error = atomic_write(&path, b"replacement");
        assert!(error.is_err(), "{error:?}");
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert!(!path.with_extension("tmp").exists());
        assert!(!path.with_extension("bak").exists());
    }
}
