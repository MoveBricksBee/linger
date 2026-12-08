//! 只接受验过签的 KeyForge `/api/v1` 响应。不调用 `/api/public/redeem`，也不取规则包。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::codec::canonical_json;
use super::device::{new_nonce, Device};
use super::verify::{verify_body, VerifyError};
use super::PRODUCT_ID;

#[derive(Debug, Clone)]
pub struct LicenseError {
    pub code: String,
    pub message: String,
}

impl LicenseError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

pub struct SignedReply {
    pub payload: Value,
    pub body: Vec<u8>,
    pub signature: String,
    pub key_id: String,
}

pub struct RawReply {
    pub status: u16,
    pub body: Vec<u8>,
    pub signature: String,
    pub key_id: String,
}

pub trait LicenseTransport: Send + Sync {
    fn post(
        &self,
        url: &str,
        body: &[u8],
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<RawReply, String>;
}

pub struct LicenseClient {
    pub transport: Arc<dyn LicenseTransport>,
    pub base: String,
    pub keys: BTreeMap<String, [u8; 32]>,
    pub app_version: String,
}

impl LicenseClient {
    pub fn activate(
        &self,
        code: &str,
        device: &Device,
        sid: &str,
        timeout: Duration,
    ) -> Result<SignedReply, LicenseError> {
        let body = json!({
            "code": code,
            "product": PRODUCT_ID,
            "device": {
                "id": device.id,
                "parts": device.parts,
                "os": device.os,
            },
            "app_version": self.app_version,
            "cn": new_nonce(),
            "sid": sid,
        });
        self.post("/api/v1/activate", &body, None, timeout)
    }

    pub fn heartbeat(
        &self,
        lid: &str,
        did: &str,
        parts: &BTreeMap<String, String>,
        sid: &str,
        token: &str,
        takeover: bool,
        local_time: i64,
        timeout: Duration,
    ) -> Result<SignedReply, LicenseError> {
        let body = json!({
            "lid": lid,
            "did": did,
            "parts": parts,
            "sid": sid,
            "takeover": takeover,
            "cn": new_nonce(),
            "app_version": self.app_version,
            "local_time": local_time,
        });
        self.post("/api/v1/heartbeat", &body, Some(token), timeout)
    }

    fn post(
        &self,
        path: &str,
        body: &Value,
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<SignedReply, LicenseError> {
        let sent_cn = body
            .get("cn")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string();
        let raw = canonical_json(body);
        let url = format!("{}{path}", self.base.trim_end_matches('/'));
        let reply = self.transport.post(&url, &raw, token, timeout).map_err(|_| {
            LicenseError::new("license_unreachable", "连不上授权服务器，请检查网络后再试")
        })?;
        if reply.body.len() > 256 * 1024 {
            return Err(LicenseError::new(
                "bad_signature",
                "授权服务器响应无法核验，已拒绝",
            ));
        }
        let payload = verify_body(&self.keys, &reply.body, &reply.signature, &reply.key_id)
            .map_err(|VerifyError| {
                LicenseError::new("bad_signature", "授权服务器响应无法核验，已拒绝")
            })?;
        let failed = payload.get("ok") == Some(&Value::Bool(false)) || reply.status >= 400;
        let echoed = payload.get("cn").and_then(|value| value.as_str()).unwrap_or("");
        if (!failed || !echoed.is_empty()) && echoed != sent_cn.chars().take(64).collect::<String>()
        {
            return Err(LicenseError::new(
                "bad_nonce",
                "授权服务器的响应与本次请求不匹配，请重试",
            ));
        }
        if failed {
            return Err(LicenseError::new(
                payload
                    .get("error")
                    .and_then(|value| value.as_str())
                    .unwrap_or("license_rejected"),
                payload
                    .get("message")
                    .and_then(|value| value.as_str())
                    .filter(|text| !text.is_empty())
                    .unwrap_or("授权服务器拒绝了这次请求"),
            ));
        }
        Ok(SignedReply {
            payload,
            body: reply.body,
            signature: reply.signature,
            key_id: reply.key_id,
        })
    }
}

pub struct ReqwestTransport;

impl LicenseTransport for ReqwestTransport {
    fn post(
        &self,
        url: &str,
        body: &[u8],
        token: Option<&str>,
        timeout: Duration,
    ) -> Result<RawReply, String> {
        let client = shared_client();
        let mut request = client
            .post(url)
            .timeout(timeout)
            .header("content-type", "application/json")
            .header(
                "user-agent",
                format!("Linger/{}", env!("CARGO_PKG_VERSION")),
            )
            .body(body.to_vec());
        if let Some(token) = token {
            request = request.header("x-device-token", token);
        }
        let response = request.send().map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let signature = response
            .headers()
            .get("x-signature")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        let key_id = response
            .headers()
            .get("x-key-id")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body = response.bytes().map_err(|error| error.to_string())?;
        Ok(RawReply {
            status,
            body: body.to_vec(),
            signature,
            key_id,
        })
    }
}

fn shared_client() -> reqwest::blocking::Client {
    use std::sync::OnceLock;
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .min_tls_version(reqwest::tls::Version::TLS_1_2)
                .http1_only()
                .connect_timeout(Duration::from_secs(5))
                .pool_idle_timeout(Duration::from_secs(90))
                .build()
                .expect("license http client")
        })
        .clone()
}
