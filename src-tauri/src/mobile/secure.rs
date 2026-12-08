//! Paired AES-256-GCM envelopes. Pairing material never travels through relay.
use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Envelope {
    pub version: u8,
    pub workspace_id: String,
    pub challenge: String,
    pub request_id: String,
    pub issued_at: i64,
    pub iv: String,
    pub ciphertext: String,
}
#[derive(Clone)]
pub struct Channel {
    key: [u8; 32],
    pub workspace: String,
    pub challenge: String,
    pub request: String,
    pub issued: i64,
}
impl Channel {
    pub fn new(
        secret: &str,
        workspace: &str,
        challenge: &str,
        request: &str,
        issued: i64,
    ) -> Result<Self, String> {
        if secret.len() != 64
            || !secret.bytes().all(|b| b.is_ascii_hexdigit())
            || workspace.is_empty()
            || challenge.len() != 64
            || request.is_empty()
            || request.len() > 128
            || request.chars().any(char::is_control)
        {
            return Err("secure_invalid_context".into());
        }
        let key = Sha256::digest(format!("linger-e2ee-v1\0{secret}"));
        Ok(Self {
            key: key.into(),
            workspace: workspace.into(),
            challenge: challenge.into(),
            request: request.into(),
            issued,
        })
    }
    fn aad(&self, purpose: &str) -> Vec<u8> {
        json!([
            1,
            purpose,
            self.workspace,
            self.challenge,
            self.request,
            self.issued
        ])
        .to_string()
        .into_bytes()
    }
    pub fn seal(&self, purpose: &str, value: &Value) -> Result<Envelope, String> {
        let random = super::generate_token()?;
        let mut iv = [0u8; 12];
        for (i, byte) in iv.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&random[i * 2..i * 2 + 2], 16)
                .map_err(|_| "secure_random_invalid")?;
        }
        let plain = serde_json::to_vec(value).map_err(|_| "secure_json_invalid")?;
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|_| "secure_key_invalid")?;
        let bytes = cipher
            .encrypt(
                Nonce::from_slice(&iv),
                Payload {
                    msg: &plain,
                    aad: &self.aad(purpose),
                },
            )
            .map_err(|_| "secure_encrypt_failed")?;
        Ok(Envelope {
            version: 1,
            workspace_id: self.workspace.clone(),
            challenge: self.challenge.clone(),
            request_id: self.request.clone(),
            issued_at: self.issued,
            iv: STANDARD.encode(iv),
            ciphertext: STANDARD.encode(bytes),
        })
    }
    pub fn open(&self, purpose: &str, envelope: &Envelope) -> Result<Value, String> {
        if envelope.version != 1
            || envelope.workspace_id != self.workspace
            || envelope.challenge != self.challenge
            || envelope.request_id != self.request
            || envelope.issued_at != self.issued
            || envelope.ciphertext.len() > 48 * 1024 * 1024
        {
            return Err("secure_context_mismatch".into());
        }
        let iv = STANDARD.decode(&envelope.iv).map_err(|_| "secure_bad_iv")?;
        if iv.len() != 12 {
            return Err("secure_bad_iv".into());
        }
        let bytes = STANDARD
            .decode(&envelope.ciphertext)
            .map_err(|_| "secure_bad_ciphertext")?;
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|_| "secure_key_invalid")?;
        let plain = cipher
            .decrypt(
                Nonce::from_slice(&iv),
                Payload {
                    msg: &bytes,
                    aad: &self.aad(purpose),
                },
            )
            .map_err(|_| "secure_authentication_failed")?;
        serde_json::from_slice(&plain).map_err(|_| "secure_json_invalid".into())
    }
}
#[derive(Default)]
pub struct Security {
    pub required: bool,
    pub challenge: String,
    pub seen: HashMap<String, i64>,
}
impl super::MobileState {
    pub(crate) fn configure_security(&self, required: bool) -> Result<(), String> {
        let mut inner = self.inner.lock().map_err(|_| "mobile_lock")?;
        if inner.security.challenge.is_empty() {
            inner.security.challenge = super::generate_token()?;
        }
        inner.security.required = required;
        Ok(())
    }
    pub(crate) fn open_secure(&self, value: &Value) -> Result<(Channel, super::Request), String> {
        let envelope: Envelope =
            serde_json::from_value(value.clone()).map_err(|_| "secure_invalid_envelope")?;
        let now = crate::store::now_ms();
        if envelope.issued_at.abs_diff(now) > 120_000 {
            return Err("secure_request_expired".into());
        }
        let mut inner = self.inner.lock().map_err(|_| "mobile_lock")?;
        if inner.auth_paused || !inner.enabled {
            return Err("account_transition".into());
        }
        let channel = Channel::new(
            &inner.token,
            &inner.workspace_id,
            &inner.security.challenge,
            &envelope.request_id,
            envelope.issued_at,
        )?;
        let value = channel.open("request", &envelope)?;
        inner
            .security
            .seen
            .retain(|_, at| now.saturating_sub(*at) <= 180_000);
        if inner.security.seen.contains_key(&envelope.request_id) {
            return Err("secure_request_replayed".into());
        }
        if inner.security.seen.len() >= 8192 {
            return Err("secure_request_limit".into());
        }
        inner.security.seen.insert(envelope.request_id, now);
        let method = value["method"]
            .as_str()
            .ok_or("secure_invalid_method")?
            .to_owned();
        let path = value["path"]
            .as_str()
            .ok_or("secure_invalid_path")?
            .to_owned();
        if !matches!(method.as_str(), "GET" | "POST" | "HEAD")
            || !path.starts_with("/api/")
            || path.starts_with("/api/secure")
            || path.contains(['?', '#', '\0'])
        {
            return Err("secure_invalid_request".into());
        }
        let query = value["query"].as_str().unwrap_or("");
        // Authentication is the verified account transport, never a decrypted
        // phone-supplied flag or direct desktop bearer.
        let mut url =
            reqwest::Url::parse("https://local.invalid/").map_err(|_| "secure_invalid_query")?;
        url.set_query(Some(query));
        let pairs = url
            .query_pairs()
            .filter(|(key, _)| key != "relayAuth" && key != "s" && key != "k")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect::<Vec<_>>();
        url.set_query(None);
        {
            let mut p = url.query_pairs_mut();
            for (k, v) in pairs {
                p.append_pair(&k, &v);
            }
            p.append_pair("relayAuth", "1");
        }
        Ok((
            channel,
            super::Request {
                method,
                path,
                query: url.query().unwrap_or("").into(),
                body: value["body"].as_str().unwrap_or("").into(),
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn p0_p2_authenticated_envelopes_reject_tampering_reflection_and_cross_device_context() {
        let channel = Channel::new(
            &"a".repeat(64),
            "workspace-a",
            &"c".repeat(64),
            "request-one",
            123,
        )
        .unwrap();
        let value = json!({"body":"private goal text"});
        let sealed = channel.seal("request", &value).unwrap();
        assert_eq!(channel.open("request", &sealed).unwrap(), value);
        assert!(channel.open("response", &sealed).is_err());
        let mut changed = sealed.clone();
        changed.request_id = "other".into();
        assert!(channel.open("request", &changed).is_err());
        changed = sealed.clone();
        let mut bytes = STANDARD.decode(&changed.ciphertext).unwrap();
        bytes[0] ^= 1;
        changed.ciphertext = STANDARD.encode(bytes);
        assert!(channel.open("request", &changed).is_err());
        let other = Channel::new(
            &"a".repeat(64),
            "workspace-b",
            &"c".repeat(64),
            "request-one",
            123,
        )
        .unwrap();
        assert!(other.open("request", &sealed).is_err());
        let other = Channel::new(
            &"b".repeat(64),
            "workspace-a",
            &"c".repeat(64),
            "request-one",
            123,
        )
        .unwrap();
        assert!(other.open("request", &sealed).is_err());
        assert_ne!(channel.seal("request", &value).unwrap().iv, sealed.iv);
    }
    #[test]
    fn p0_p2_webcrypto_vector_and_replay_window_are_enforced() {
        let vector: Value = serde_json::from_str(include_str!(
            "../../../tools/fixtures/mobile-secure-envelope.json"
        ))
        .unwrap();
        let envelope: Envelope = serde_json::from_value(vector["envelope"].clone()).unwrap();
        let channel = Channel::new(
            vector["secret"].as_str().unwrap(),
            &envelope.workspace_id,
            &envelope.challenge,
            &envelope.request_id,
            envelope.issued_at,
        )
        .unwrap();
        assert_eq!(
            channel.open("request", &envelope).unwrap()["body"],
            "private fixture"
        );
        let state = super::super::MobileState::default();
        state.configure(true, "a".repeat(64));
        state.configure_security(true).unwrap();
        let challenge = {
            let mut inner = state.inner.lock().unwrap();
            inner.workspace_id = "workspace-fixture".into();
            inner.security.challenge.clone()
        };
        let now = crate::store::now_ms();
        let channel = Channel::new(
            &"a".repeat(64),
            "workspace-fixture",
            &challenge,
            "fresh-request",
            now,
        )
        .unwrap();
        let packet=channel.seal("request",&json!({"method":"POST","path":"/api/reply","query":"relayAuth=bad&s=phone-secret&client=fixture","body":"{}"})).unwrap();
        let value = serde_json::to_value(packet).unwrap();
        let (_, request) = state.open_secure(&value).unwrap();
        assert!(!request.query.contains("phone-secret"));
        assert!(request.query.contains("relayAuth=1"));
        assert_eq!(
            state.open_secure(&value).err().unwrap(),
            "secure_request_replayed"
        );
        let expired = Channel::new(
            &"a".repeat(64),
            "workspace-fixture",
            &challenge,
            "expired-request",
            now - 180_000,
        )
        .unwrap()
        .seal("request", &json!({}))
        .unwrap();
        assert_eq!(
            state
                .open_secure(&serde_json::to_value(expired).unwrap())
                .err()
                .unwrap(),
            "secure_request_expired"
        );
        state.configure(true, "b".repeat(64));
        assert!(state.open_secure(&value).is_err());
    }
}
