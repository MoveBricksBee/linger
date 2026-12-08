//! 先验响应体原始字节，通过之后才解析 JSON。签不上的正文一律当没看见。

use std::collections::BTreeMap;

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde_json::Value;

use super::codec::{b64url_decode, hex_decode_32, sha256_hex};

pub const PUBLIC_KEY_ID: &str = "c6da4b24";
pub const PUBLIC_KEY_HEX: &str = "f881df4f9bde1face14db9af851a99baee882349f1fb31a98b1e86304270b40f";

#[derive(Debug)]
pub struct VerifyError;

pub fn builtin_keys() -> BTreeMap<String, [u8; 32]> {
    let mut keys = BTreeMap::new();
    if let Some(raw) = hex_decode_32(PUBLIC_KEY_HEX) {
        keys.insert(PUBLIC_KEY_ID.to_string(), raw);
    }
    keys
}

/// `LINGER_LICENSE_PUBKEYS=kid:hex,kid:hex`。只在调试构建里生效，发行包不认。
pub fn keys_from_env() -> BTreeMap<String, [u8; 32]> {
    let mut keys = builtin_keys();
    if !cfg!(debug_assertions) {
        return keys;
    }
    let raw = std::env::var("LINGER_LICENSE_PUBKEYS").unwrap_or_default();
    for item in raw.split(',') {
        let Some((kid, hex_key)) = item.split_once(':') else {
            continue;
        };
        let kid = kid.trim().to_ascii_lowercase();
        let hex_key = hex_key.trim().to_ascii_lowercase();
        if kid.is_empty() {
            continue;
        }
        if let Some(raw) = hex_decode_32(&hex_key) {
            keys.insert(kid, raw);
        }
    }
    keys
}

pub fn verify_body(
    keys: &BTreeMap<String, [u8; 32]>,
    body: &[u8],
    signature: &str,
    key_id: &str,
) -> Result<Value, VerifyError> {
    let key = keys
        .get(key_id.trim().to_ascii_lowercase().as_str())
        .ok_or(VerifyError)?;
    let verifying = VerifyingKey::from_bytes(key).map_err(|_| VerifyError)?;
    let sig_bytes = b64url_decode(signature).ok_or(VerifyError)?;
    let signature = Signature::from_slice(&sig_bytes).map_err(|_| VerifyError)?;
    verifying
        .verify(body, &signature)
        .map_err(|_| VerifyError)?;
    let payload: Value = serde_json::from_slice(body).map_err(|_| VerifyError)?;
    if !payload.is_object() {
        return Err(VerifyError);
    }
    Ok(payload)
}

pub fn kid_of(public_key: &[u8; 32]) -> String {
    sha256_hex(public_key)[..8].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_key_id_matches_the_public_key() {
        let raw = hex_decode_32(PUBLIC_KEY_HEX).unwrap();
        assert_eq!(kid_of(&raw), PUBLIC_KEY_ID);
    }
}
