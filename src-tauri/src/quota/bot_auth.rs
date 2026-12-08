//! Grok Bot 侧 Cursor 登录态：只读解密本机 sand-secrets，用来问 Bot 周额度。
//!
//! Electron safeStorage（Local State os_crypt + v10 AES-GCM）。token 只留在本进程，
//! 放进发往 cursor.com 的 Cookie。不写日志、不进手机帧。
//!
//! Bot account-slot（如 `grok|user_01…`）与 Cursor `is_current` 经常不是同一个号；
//! sand 必须走 Bot 槽位对应账号，否则 Grok Bot 客户端额度会对不上。

use std::path::PathBuf;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::Value;

use super::auth::{account_key, read_account_file_entries, LocalAuth};

#[cfg(windows)]
fn dpapi_unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    use std::mem::MaybeUninit;
    use std::ptr;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptUnprotectData(
            p_data_in: *mut DataBlob,
            p_psz_data_descr: *mut *mut u16,
            p_optional_entropy: *mut DataBlob,
            pv_reserved: *mut core::ffi::c_void,
            p_prompt_struct: *mut core::ffi::c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }

    if data.is_empty() {
        return Err("DPAPI 输入为空".into());
    }
    let mut input = data.to_vec();
    let mut blob_in = DataBlob {
        cb_data: input.len() as u32,
        pb_data: input.as_mut_ptr(),
    };
    let mut blob_out = MaybeUninit::<DataBlob>::uninit();
    let ok = unsafe {
        CryptUnprotectData(
            &mut blob_in,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            blob_out.as_mut_ptr(),
        )
    };
    if ok == 0 {
        return Err("解密 Grok Bot 登录态失败（DPAPI）".into());
    }
    let out = unsafe { blob_out.assume_init() };
    if out.pb_data.is_null() || out.cb_data == 0 {
        return Err("解密 Grok Bot 登录态失败（空结果）".into());
    }
    let bytes = unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize).to_vec() };
    unsafe {
        LocalFree(out.pb_data as *mut core::ffi::c_void);
    }
    Ok(bytes)
}

#[cfg(not(windows))]
fn dpapi_unprotect(_data: &[u8]) -> Result<Vec<u8>, String> {
    Err("仅 Windows 可解密 Grok Bot sand-secrets".into())
}

fn grok_bot_data_dir() -> Option<PathBuf> {
    if let Some(over) = std::env::var_os("LINGER_GROK_BOT_USER_DATA") {
        let path = PathBuf::from(&over);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    #[cfg(target_os = "macos")]
    {
        return std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Grok Bot")
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join("Grok Bot"))
    }
}

fn electron_aes_key(bot_dir: &std::path::Path) -> Result<Vec<u8>, String> {
    #[cfg(target_os = "macos")]
    {
        return mac_electron_aes_key(bot_dir);
    }
    #[cfg(not(target_os = "macos"))]
    {
    let path = bot_dir.join("Local State");
    let raw =
        std::fs::read_to_string(&path).map_err(|_| "未找到 Grok Bot Local State".to_string())?;
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|_| "Grok Bot Local State 不是 JSON".to_string())?;
    let ek_b64 = parsed
        .pointer("/os_crypt/encrypted_key")
        .and_then(Value::as_str)
        .ok_or_else(|| "Grok Bot Local State 缺少 os_crypt.encrypted_key".to_string())?;
    let ek = B64
        .decode(ek_b64.trim())
        .map_err(|_| "encrypted_key base64 无效".to_string())?;
    const PREFIX: &[u8] = b"DPAPI";
    if ek.len() <= PREFIX.len() || &ek[..PREFIX.len()] != PREFIX {
        return Err("encrypted_key 不是 DPAPI 前缀".into());
    }
    dpapi_unprotect(&ek[PREFIX.len()..])
    }
}

#[cfg(target_os = "macos")]
fn mac_electron_aes_key(bot_dir: &std::path::Path) -> Result<Vec<u8>, String> {
    let path = bot_dir.join("Local State");
    let raw = std::fs::read_to_string(&path).map_err(|_| "未找到 Grok Bot Local State".to_string())?;
    let services = crate::host::keychain_services(&raw, "Grok Bot");
    let mut tried = Vec::new();
    let mut rejected: Option<String> = None;
    for service in &services {
        tried.push(service.clone());
        let output = std::process::Command::new("security")
            .args(crate::host::keychain_find_args(service))
            .output()
            .map_err(|e| format!("读取钥匙串失败: {e}"))?;
        if !output.status.success() {
            continue;
        }
        if output.stdout.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }
        match crate::host::aes_key_from_keychain_bytes(&output.stdout) {
            Ok(key) => return Ok(key),
            Err(err) => {
                if rejected.is_none() {
                    rejected = Some(err);
                }
            }
        }
    }
    if let Some(err) = rejected {
        return Err(err);
    }
    Err(format!(
        "钥匙串里没有 Grok Bot 的 Safe Storage 钥匙（试过：{}）",
        tried.join("、")
    ))
}

fn decrypt_v10(aes_key: &[u8], b64: &str) -> Result<Vec<u8>, String> {
    let raw = B64
        .decode(b64.trim())
        .map_err(|_| "sand-secrets 字段 base64 无效".to_string())?;
    if raw.len() < 3 + 12 + 16 || &raw[..3] != b"v10" {
        return Err("sand-secrets 不是 v10 密文".into());
    }
    let key: [u8; 32] = aes_key
        .try_into()
        .map_err(|_| "AES key 长度不是 32".to_string())?;
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| format!("AES init: {e}"))?;
    let nonce = Nonce::from_slice(&raw[3..15]);
    cipher
        .decrypt(nonce, &raw[15..])
        .map_err(|_| "解密 sand-secrets 失败（AES-GCM）".to_string())
}

fn jwt_payload(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let mut s = payload.replace('-', "+").replace('_', "/");
    while s.len() % 4 != 0 {
        s.push('=');
    }
    let bytes = B64.decode(s).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn user_id_from_sub(sub: &str) -> String {
    let t = sub.trim();
    if let Some((_, rest)) = t.split_once('|') {
        rest.trim().to_string()
    } else {
        t.to_string()
    }
}

/// Normalize Bot account-slot (`grok|user_01…` / `auth0|user_01…`) to bare `user_01…`.
pub fn slot_user_id(slot: &str) -> String {
    user_id_from_sub(slot)
}

fn auth_from_access_jwt(access_token: &str, email: Option<String>) -> Option<LocalAuth> {
    let token = access_token.trim();
    if token.is_empty() {
        return None;
    }
    let sub = jwt_payload(token)?
        .get("sub")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let user_id = user_id_from_sub(&sub);
    if user_id.is_empty() {
        return None;
    }
    Some(LocalAuth {
        user_id,
        access_token: token.to_string(),
        email,
    })
}

fn read_sand_secrets_accounts(bot_dir: &std::path::Path) -> Result<(String, Value), String> {
    let path = bot_dir.join("sand-secrets.json");
    let raw = std::fs::read_to_string(&path)
        .map_err(|_| "未找到 Grok Bot sand-secrets.json".to_string())?;
    let outer: Value =
        serde_json::from_str(&raw).map_err(|_| "sand-secrets.json 不是 JSON".to_string())?;
    let cursor_accounts = outer
        .get("cursor-accounts")
        .and_then(Value::as_str)
        .ok_or_else(|| "sand-secrets 缺少 cursor-accounts".to_string())?;
    let inner: Value = serde_json::from_str(cursor_accounts)
        .map_err(|_| "cursor-accounts 内层不是 JSON".to_string())?;
    let active = inner
        .get("active")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok((active, inner))
}

fn decrypt_sand_account(
    aes_key: &[u8],
    acct: &Value,
) -> Result<(LocalAuth, Option<String>), String> {
    let tok_b64 = acct
        .get("cursor-access-token")
        .and_then(Value::as_str)
        .ok_or_else(|| "缺少 cursor-access-token".to_string())?;
    let tok = String::from_utf8(decrypt_v10(aes_key, tok_b64)?)
        .map_err(|_| "access token 不是 UTF-8".to_string())?;
    let email = acct
        .get("cursor-account-profile")
        .and_then(Value::as_str)
        .and_then(|b64| decrypt_v10(aes_key, b64).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|prof| {
            prof.get("email")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let auth = auth_from_access_jwt(&tok, email.clone())
        .ok_or_else(|| "无法从 Bot access token 解析 user id".to_string())?;
    Ok((auth, email))
}

/// Resolve credentials for the signed-in Grok Bot account-slot.
///
/// Order: account.json row matching slot user_id → sand-secrets account whose
/// JWT `sub` matches the slot → sand-secrets `active` account (best effort).
pub fn resolve_bot_auth(slot: Option<&str>) -> Result<(String, LocalAuth), String> {
    let slot = slot.map(str::trim).filter(|s| !s.is_empty());
    let want_uid = slot.map(slot_user_id).filter(|s| !s.is_empty());

    if let Some(uid) = want_uid.as_deref() {
        for entry in read_account_file_entries() {
            if entry.user_id == uid || entry.user_id.ends_with(uid) || uid.ends_with(&entry.user_id)
            {
                return Ok((entry.key(), entry.to_auth()));
            }
        }
    }

    let bot_dir = grok_bot_data_dir().ok_or_else(|| "未找到 Grok Bot 数据目录".to_string())?;
    let aes_key = electron_aes_key(&bot_dir)?;
    let (active_id, inner) = read_sand_secrets_accounts(&bot_dir)?;
    let accounts = inner
        .get("accounts")
        .and_then(Value::as_object)
        .ok_or_else(|| "sand-secrets 没有 accounts".to_string())?;

    let mut active_auth: Option<(String, LocalAuth)> = None;
    let mut matched: Option<(String, LocalAuth)> = None;

    for (id, acct) in accounts {
        let Ok((auth, _)) = decrypt_sand_account(&aes_key, acct) else {
            continue;
        };
        let key = account_key(&auth.user_id, auth.email.as_deref());
        if Some(id.as_str()) == Some(active_id.as_str()) {
            active_auth = Some((key.clone(), auth.clone()));
        }
        if let Some(uid) = want_uid.as_deref() {
            if auth.user_id == uid {
                matched = Some((key, auth));
                break;
            }
        }
    }

    if let Some(pair) = matched {
        return Ok(pair);
    }
    if let Some(pair) = active_auth {
        // Slot unknown or unmatched: active sand-secrets is the Bot client's current Cursor login.
        return Ok(pair);
    }
    Err(match want_uid {
        Some(uid) => {
            format!("Grok Bot 槽位 {uid} 无法匹配 account.json / sand-secrets（需本机可解密）")
        }
        None => "Grok Bot 未登录或 sand-secrets 无可用账号".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_user_id_strips_provider_prefix() {
        assert_eq!(slot_user_id("grok|user_01ABC"), "user_01ABC");
        assert_eq!(slot_user_id("user_01ABC"), "user_01ABC");
    }

    #[test]
    fn access_jwt_yields_user_and_keeps_token() {
        // header.payload.sig with payload {"sub":"grok|user_01TEST"}
        let payload = B64.encode(br#"{"sub":"grok|user_01TEST"}"#);
        let jwt = format!("eyJhbGciOiJub25lIn0.{payload}.x");
        let auth = auth_from_access_jwt(&jwt, Some("a@b.c".into())).expect("parse");
        assert_eq!(auth.user_id, "user_01TEST");
        assert_eq!(auth.email.as_deref(), Some("a@b.c"));
        assert_eq!(auth.access_token, jwt);
    }
}
