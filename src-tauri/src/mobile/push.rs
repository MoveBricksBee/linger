//! 手机端 Web Push：RFC 8291（`aes128gcm` 消息加密）+ RFC 8292（VAPID）+ RFC 8030（投递）。
//!
//! 计划见 `docs/plans/2026-09-06-mobile-web-push-ios.md`。桌面直接向手机订阅时拿到的推送服务
//! 端点（iOS 是 `web.push.apple.com`）发加密推送，中继不参与。iOS 上锁屏提醒只有这一条路：
//! 页面切后台即冻结、`navigator.vibrate` 不存在，声音与振动只能来自系统通知。
//!
//! 本文件全是纯函数与账本：加密/签名的随机量（应用服务器临时密钥、salt）由调用方传入，
//! 生产用 `os_random`，测试用 RFC 附录 A 的固定值逐字节对照。

use std::path::Path;
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hkdf::Hkdf;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// 填满一段随机字节。生产是 `os_random`（OS CSPRNG），测试可给确定性实现。
pub type RandomFn = fn(&mut [u8]) -> Result<(), String>;

/// 账本文件名（与 `mobile-outbox.json` 同目录、同写法）。
pub const PUSH_FILE: &str = "mobile-push.json";
/// 一台桌面最多记几台手机的订阅：再多多半是同一台手机反复重装留下的僵尸。
pub const MAX_SUBSCRIPTIONS: usize = 8;
/// 推送在推送服务上最多存多久（秒）：手机离线半小时后再送到，那条「回来了」大概率已经过时。
pub const PUSH_TTL_SECS: u32 = 1800;
/// VAPID `sub` 的兜底值。规范要 `mailto:` 或 `https:` 联系地址，而 Apple 还要求域名像真的：
/// 真机上 `mailto:linger@localhost` 被回 `403 BadJwtToken`，同一把钥换成中继地址就 201。
/// 所以配了中继时用中继的 origin（见 [`vapid_subject_for`]）；没配中继 iOS 本来也推不到。
pub const VAPID_SUBJECT_FALLBACK: &str = "mailto:linger@localhost";

/// 这台桌面对推送服务报的联系地址：中继 origin（如 `https://relay.example.invalid`），没配就兜底。
pub fn vapid_subject_for(relay_url: Option<&str>) -> String {
    relay_url
        .and_then(|url| endpoint_origin(url).ok())
        .unwrap_or_else(|| VAPID_SUBJECT_FALLBACK.to_string())
}
/// JWT 有效期。规范上限 24h；取一半，时钟偏一点也不至于被拒。
const VAPID_JWT_TTL_SECS: i64 = 12 * 3600;
/// RFC 8188 记录大小。推送只有一条记录且 Apple 限 4 KB 载荷，4096 是各实现的惯用值。
const RECORD_SIZE: u32 = 4096;

pub fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// 订阅里的 `p256dh` / `auth` 按规范是 base64url 无填充，但个别浏览器/中间层会带 `=`，
/// 甚至给标准 base64（`+` `/`）——都收。
pub fn b64url_decode(text: &str) -> Result<Vec<u8>, String> {
    let normalized: String = text
        .trim()
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            other => other,
        })
        .collect();
    URL_SAFE_NO_PAD
        .decode(normalized)
        .map_err(|e| format!("base64url 解码失败: {e}"))
}

// ---------------------------------------------------------------------------
// VAPID 密钥对
// ---------------------------------------------------------------------------

/// 应用服务器身份密钥（P-256）。公钥以未压缩点（65 字节，`0x04 ‖ x ‖ y`）交给手机做
/// `applicationServerKey`，也放进 `Authorization` 头的 `k=`。
#[derive(Clone, PartialEq, Eq)]
pub struct VapidKeys {
    private: [u8; 32],
    public: [u8; 65],
}

impl std::fmt::Debug for VapidKeys {
    // 私钥不进日志。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VapidKeys(public={})", self.public_b64())
    }
}

impl VapidKeys {
    /// 随机 32 字节几乎必然是合法标量（不合法的概率约 2^-128），保险起见重抽几次。
    pub fn generate(random: RandomFn) -> Result<Self, String> {
        let secret = random_secret(random)?;
        Ok(Self::from_secret(&secret))
    }

    fn from_secret(secret: &SecretKey) -> Self {
        let point = secret.public_key().to_encoded_point(false);
        let mut public = [0u8; 65];
        public.copy_from_slice(point.as_bytes());
        let mut private = [0u8; 32];
        private.copy_from_slice(secret.to_bytes().as_slice());
        Self { private, public }
    }

    pub fn from_private_b64(text: &str) -> Result<Self, String> {
        let bytes = b64url_decode(text)?;
        let secret = SecretKey::from_slice(&bytes).map_err(|e| format!("VAPID 私钥无效: {e}"))?;
        Ok(Self::from_secret(&secret))
    }

    pub fn private_b64(&self) -> String {
        b64url(&self.private)
    }

    pub fn public_b64(&self) -> String {
        b64url(&self.public)
    }

    #[cfg(test)]
    pub fn public_bytes(&self) -> &[u8; 65] {
        &self.public
    }
}

fn random_secret(random: RandomFn) -> Result<SecretKey, String> {
    for _ in 0..8 {
        let mut buf = [0u8; 32];
        random(&mut buf)?;
        if let Ok(secret) = SecretKey::from_slice(&buf) {
            return Ok(secret);
        }
    }
    Err("P-256 私钥抽样连续失败".into())
}

// ---------------------------------------------------------------------------
// 加密（RFC 8291 §3 + RFC 8188 单记录）
// ---------------------------------------------------------------------------

/// 把明文加密成 `aes128gcm` 内容编码体：`salt(16) ‖ rs(4) ‖ idlen(1)=65 ‖ as_public(65) ‖ 密文`。
///
/// `ua_public` 是订阅的 `p256dh`（未压缩点），`auth_secret` 是订阅的 `auth`（16 字节）。
/// `as_secret` 与 `salt` 由调用方提供——每条推送都该是新鲜随机的；测试用 RFC 8291 附录 A
/// 的固定值对照输出。
pub fn encrypt_aes128gcm(
    ua_public: &[u8],
    auth_secret: &[u8],
    plaintext: &[u8],
    as_secret: &SecretKey,
    salt: &[u8; 16],
) -> Result<Vec<u8>, String> {
    if auth_secret.len() != 16 {
        return Err(format!("auth 应为 16 字节，实际 {}", auth_secret.len()));
    }
    let ua_key = PublicKey::from_sec1_bytes(ua_public).map_err(|e| format!("p256dh 无效: {e}"))?;
    let ua_point = ua_key.to_encoded_point(false);
    let as_point = as_secret.public_key().to_encoded_point(false);
    let shared = p256::ecdh::diffie_hellman(as_secret.to_nonzero_scalar(), ua_key.as_affine());

    // IKM = HKDF(salt=auth, ikm=ecdh, info="WebPush: info\0" ‖ ua_public ‖ as_public, 32)
    let mut key_info = Vec::with_capacity(14 + 65 + 65);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_point.as_bytes());
    key_info.extend_from_slice(as_point.as_bytes());
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth_secret), shared.raw_secret_bytes())
        .expand(&key_info, &mut ikm)
        .map_err(|e| format!("HKDF(ikm): {e}"))?;

    // CEK / NONCE = HKDF(salt, ikm, "Content-Encoding: aes128gcm\0" / "Content-Encoding: nonce\0")
    let hk = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut cek = [0u8; 16];
    hk.expand(b"Content-Encoding: aes128gcm\0", &mut cek)
        .map_err(|e| format!("HKDF(cek): {e}"))?;
    let mut nonce = [0u8; 12];
    hk.expand(b"Content-Encoding: nonce\0", &mut nonce)
        .map_err(|e| format!("HKDF(nonce): {e}"))?;

    // 单条也是最后一条记录：明文后接填充分隔符 0x02，不再补零。
    let mut record = Vec::with_capacity(plaintext.len() + 1);
    record.extend_from_slice(plaintext);
    record.push(0x02);
    if record.len() + 16 > RECORD_SIZE as usize {
        return Err(format!("推送载荷过大：{} 字节", plaintext.len()));
    }
    let cipher = Aes128Gcm::new_from_slice(&cek).map_err(|e| format!("AES 密钥: {e}"))?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), record.as_slice())
        .map_err(|_| "AES-128-GCM 加密失败".to_string())?;

    let mut out = Vec::with_capacity(86 + ciphertext.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    out.push(65);
    out.extend_from_slice(as_point.as_bytes());
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

// ---------------------------------------------------------------------------
// VAPID（RFC 8292）
// ---------------------------------------------------------------------------

/// 端点的 origin（`scheme://host[:port]`），VAPID 的 `aud` 只认这个，多一个 `/` 都不行。
pub fn endpoint_origin(endpoint: &str) -> Result<String, String> {
    let (scheme, rest) = endpoint
        .split_once("://")
        .ok_or_else(|| format!("endpoint 不是 URL: {endpoint}"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.is_empty() || scheme.is_empty() {
        return Err(format!("endpoint 没有主机名: {endpoint}"));
    }
    Ok(format!("{scheme}://{host}"))
}

/// `Authorization: vapid t=<ES256 JWT>, k=<公钥 base64url>`。
/// 签名是裸 `r ‖ s`（64 字节）而非 DER——JWS 的 ES256 就是这么定的。
pub fn vapid_authorization(
    keys: &VapidKeys,
    endpoint: &str,
    subject: &str,
    now_secs: i64,
) -> Result<String, String> {
    let aud = endpoint_origin(endpoint)?;
    let header = b64url(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = b64url(
        json!({ "aud": aud, "exp": now_secs + VAPID_JWT_TTL_SECS, "sub": subject })
            .to_string()
            .as_bytes(),
    );
    let signing_input = format!("{header}.{claims}");
    let key = SigningKey::from_slice(&keys.private).map_err(|e| format!("VAPID 私钥无效: {e}"))?;
    let signature: Signature = key.sign(signing_input.as_bytes());
    let jwt = format!(
        "{signing_input}.{}",
        b64url(signature.to_bytes().as_slice())
    );
    Ok(format!("vapid t={jwt}, k={}", keys.public_b64()))
}

// ---------------------------------------------------------------------------
// 订阅与账本
// ---------------------------------------------------------------------------

/// 一台手机的一份推送订阅。`client` 是手机页面的 `linger.mobile.client`——与 SSE 的
/// `client` 参数同一个 id，前台抑制靠它对上号。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subscription {
    pub owner: String,
    pub user_id: String,
    pub workspace_id: String,
    pub binding_generation: String,
    pub client: String,
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub created_at: i64,
    /// 这台手机开了免打扰：`push_targets_for_turn` 跳过它。手机（localStorage）是权威，这里只是
    /// 推送门禁用的缓存——手机每次上报订阅都带着它，切换时再单独 `/api/push/mute`。
    pub muted: bool,
}

impl Subscription {
    /// 从 `PushSubscription.toJSON()` 的形状（`{endpoint, keys:{p256dh, auth}}`）解出来。
    pub fn from_json(client: &str, body: &Value, now_ms: i64) -> Result<Self, String> {
        let endpoint = body
            .get("endpoint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.starts_with("https://"))
            .ok_or("missing endpoint")?;
        let keys = body.get("keys").ok_or("missing keys")?;
        let p256dh = keys
            .get("p256dh")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let auth = keys
            .get("auth")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if p256dh.is_empty() || auth.is_empty() {
            return Err("missing keys.p256dh / keys.auth".into());
        }
        // 现在就验：坏钥进了账本，每条推送都白算一遍加密才发现。
        let ua_public = b64url_decode(p256dh)?;
        PublicKey::from_sec1_bytes(&ua_public).map_err(|e| format!("p256dh 无效: {e}"))?;
        if b64url_decode(auth)?.len() != 16 {
            return Err("auth 应为 16 字节".into());
        }
        if client.trim().is_empty() {
            return Err("missing client".into());
        }
        // `muted` 不是浏览器形状的一部分，是页面附在同一份体里的免打扰状态；不带就是没静音。
        let muted = body.get("muted").and_then(Value::as_bool).unwrap_or(false);
        Ok(Self {
            owner: String::new(),
            user_id: body["userId"].as_str().unwrap_or_default().into(),
            workspace_id: body["workspaceId"].as_str().unwrap_or_default().into(),
            binding_generation: body["bindingGeneration"].as_str().unwrap_or_default().into(),
            client: client.trim().to_string(),
            endpoint: endpoint.to_string(),
            p256dh: p256dh.to_string(),
            auth: auth.to_string(),
            created_at: now_ms,
            muted,
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "owner": self.owner,"userId":self.user_id,"workspaceId":self.workspace_id,"bindingGeneration":self.binding_generation,
            "client": self.client,
            "endpoint": self.endpoint,
            "p256dh": self.p256dh,
            "auth": self.auth,
            "createdAt": self.created_at,
            "muted": self.muted,
        })
    }
}

/// VAPID 密钥对 + 订阅表，整份落 [`PUSH_FILE`]。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushBook {
    vapid: Option<VapidKeys>,
    subscriptions: Vec<Subscription>,
}

impl PushBook {
    /// 文件缺失 = 空账本；解析不了也当空并记日志（别为一份坏文件把手机同步拖死）。
    /// 坏文件会在下次落盘时被覆盖——订阅丢了手机重开一次即可，密钥丢了同理。
    pub fn load(path: &Path) -> PushBook {
        let raw = match std::fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(_) => return PushBook::default(),
        };
        let doc: Value = match serde_json::from_str(&raw) {
            Ok(doc) => doc,
            Err(e) => {
                eprintln!("[push] {} unreadable: {e}; starting empty", path.display());
                return PushBook::default();
            }
        };
        let vapid = doc
            .get("vapid")
            .and_then(|v| v.get("privateKey"))
            .and_then(Value::as_str)
            .and_then(|s| match VapidKeys::from_private_b64(s) {
                Ok(keys) => Some(keys),
                Err(e) => {
                    eprintln!("[push] stored VAPID key unusable: {e}; will generate a new one");
                    None
                }
            });
        let subscriptions = doc
            .get("subscriptions")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|item| {
                        Some(Subscription {
                            owner:item["owner"].as_str().unwrap_or_default().into(),
                            user_id:item["userId"].as_str().unwrap_or_default().into(),
                            workspace_id:item["workspaceId"].as_str().unwrap_or_default().into(),
                            binding_generation:item["bindingGeneration"].as_str().unwrap_or_default().into(),
                            client: item.get("client")?.as_str()?.to_string(),
                            endpoint: item.get("endpoint")?.as_str()?.to_string(),
                            p256dh: item.get("p256dh")?.as_str()?.to_string(),
                            auth: item.get("auth")?.as_str()?.to_string(),
                            created_at: item.get("createdAt").and_then(Value::as_i64).unwrap_or(0),
                            // 旧账本没有这个字段：读出来就是没静音，不是读坏。
                            muted: item.get("muted").and_then(Value::as_bool).unwrap_or(false),
                        })
                    })
                    .take(MAX_SUBSCRIPTIONS)
                    .collect()
            })
            .unwrap_or_default();
        PushBook {
            vapid,
            subscriptions,
        }
    }

    /// 先写 `.tmp` 再改名，崩在半路不留半个 JSON。
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let doc = json!({
            "vapid": self.vapid.as_ref().map(|k| json!({
                "privateKey": k.private_b64(),
                "publicKey": k.public_b64(),
            })),
            "subscriptions": self.subscriptions.iter().map(Subscription::to_json).collect::<Vec<_>>(),
        });
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, doc.to_string())
            .and_then(|_| std::fs::rename(&tmp, path))
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("persist {}: {e}", path.display())
            })
    }

    /// 没钥就生成一对。返回是否新生成（新生成 = 该落盘）。
    pub fn ensure_vapid(&mut self, random: RandomFn) -> Result<bool, String> {
        if self.vapid.is_some() {
            return Ok(false);
        }
        self.vapid = Some(VapidKeys::generate(random)?);
        Ok(true)
    }

    pub fn vapid(&self) -> Option<&VapidKeys> {
        self.vapid.as_ref()
    }

    pub fn public_key_b64(&self) -> Option<String> {
        self.vapid.as_ref().map(VapidKeys::public_b64)
    }

    pub fn subscriptions(&self) -> &[Subscription] {
        &self.subscriptions
    }

    pub fn for_client(&self, client: &str) -> Vec<Subscription> {
        self.subscriptions
            .iter()
            .filter(|s| s.client == client)
            .cloned()
            .collect()
    }

    /// 同 endpoint 覆盖；同一台手机（client）只留最新一条；超上限挤掉最老的。返回当前条数。
    pub fn upsert(&mut self, sub: Subscription) -> usize {
        self.subscriptions
            .retain(|s| s.endpoint != sub.endpoint && s.client != sub.client);
        self.subscriptions.push(sub);
        while self.subscriptions.len() > MAX_SUBSCRIPTIONS {
            let oldest = self
                .subscriptions
                .iter()
                .enumerate()
                .min_by_key(|(_, s)| s.created_at)
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.subscriptions.remove(oldest);
        }
        self.subscriptions.len()
    }

    pub fn remove(&mut self, endpoint: &str) -> bool {
        let before = self.subscriptions.len();
        self.subscriptions.retain(|s| s.endpoint != endpoint);
        self.subscriptions.len() != before
    }

    /// 给这台手机（client）的所有订阅置免打扰位。返回**实际改动**的条数——已经是该值的不算，
    /// 调用方据此决定要不要落盘。
    pub fn set_muted(&mut self, client: &str, muted: bool) -> usize {
        let mut changed = 0;
        for sub in self
            .subscriptions
            .iter_mut()
            .filter(|s| s.client == client && s.muted != muted)
        {
            sub.muted = muted;
            changed += 1;
        }
        changed
    }
}

// ---------------------------------------------------------------------------
// 投递（RFC 8030）
// ---------------------------------------------------------------------------

/// 一条待发的推送请求：目标端点、头、加密后的体。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRequest {
    pub endpoint: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

/// 同会话的推送共用一个 Topic（≤32 个 base64url 字符）：手机离线期间攒下的旧推送被
/// 新推送覆盖，回到网络只收最后一条。
pub fn topic_for(session_id: &str) -> String {
    let digest = Sha256::digest(session_id.as_bytes());
    b64url(&digest)[..32].to_string()
}

/// 发推送要用到的「这台桌面」的身份与环境：VAPID 钥、联系地址、随机源、时钟。
/// 组请求与投递都挂在它上面，免得每个函数拖七八个参数。
pub struct Sender<'a> {
    pub keys: &'a VapidKeys,
    pub subject: &'a str,
    pub random: RandomFn,
    pub now_secs: i64,
}

impl Sender<'_> {
    /// 组一条推送请求：新鲜的应用服务器临时密钥与 salt、加密体、Web Push 各头、VAPID 授权。
    pub fn build_request(
        &self,
        sub: &Subscription,
        payload: &[u8],
        topic: Option<&str>,
    ) -> Result<PushRequest, String> {
        let ua_public = b64url_decode(&sub.p256dh)?;
        let auth = b64url_decode(&sub.auth)?;
        let as_secret = random_secret(self.random)?;
        let mut salt = [0u8; 16];
        (self.random)(&mut salt)?;
        let body = encrypt_aes128gcm(&ua_public, &auth, payload, &as_secret, &salt)?;
        let mut headers = vec![
            ("Content-Encoding", "aes128gcm".to_string()),
            ("Content-Type", "application/octet-stream".to_string()),
            ("TTL", PUSH_TTL_SECS.to_string()),
            ("Urgency", "high".to_string()),
            (
                "Authorization",
                vapid_authorization(self.keys, &sub.endpoint, self.subject, self.now_secs)?,
            ),
        ];
        if let Some(topic) = topic {
            headers.push(("Topic", topic.to_string()));
        }
        Ok(PushRequest {
            endpoint: sub.endpoint.clone(),
            headers,
            body,
        })
    }

    /// 逐条投递。不重试：一条「回来了」晚几分钟送到不如不送，下一条等待会再推。
    pub fn deliver(
        &self,
        targets: &[Subscription],
        payload: &[u8],
        topic: Option<&str>,
        transport: &dyn PushTransport,
    ) -> DeliveryReport {
        let mut report = DeliveryReport::default();
        for sub in targets {
            let request = match self.build_request(sub, payload, topic) {
                Ok(request) => request,
                Err(e) => {
                    eprintln!(
                        "[push] drop subscription of {} (cannot build request: {e})",
                        sub.client
                    );
                    report.pruned.push(sub.endpoint.clone());
                    continue;
                }
            };
            match transport.send(&request) {
                Ok(status) if (200..300).contains(&status) => report.sent += 1,
                Ok(404) | Ok(410) => {
                    eprintln!("[push] subscription of {} is gone, pruning", sub.client);
                    report.pruned.push(sub.endpoint.clone());
                }
                Ok(status) => {
                    eprintln!(
                        "[push] {} -> HTTP {status}",
                        endpoint_origin(&sub.endpoint).unwrap_or_default()
                    );
                    report.failed += 1;
                }
                Err(e) => {
                    eprintln!("[push] {e}");
                    report.failed += 1;
                }
            }
        }
        report
    }
}

/// 把请求真正发出去，返回 HTTP 状态码。抽成 trait 是为了测试不碰网络。
pub trait PushTransport: Send + Sync {
    fn send(&self, request: &PushRequest) -> Result<u16, String>;
}

/// 生产传输：`reqwest` blocking（Windows 走 schannel 系统证书库）。
pub struct ReqwestTransport;

impl PushTransport for ReqwestTransport {
    fn send(&self, request: &PushRequest) -> Result<u16, String> {
        let client = reqwest::blocking::Client::builder()
            .min_tls_version(reqwest::tls::Version::TLS_1_2)
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        let mut req = client.post(&request.endpoint).body(request.body.clone());
        for (name, value) in &request.headers {
            req = req.header(*name, value);
        }
        let response = req
            .send()
            .map_err(|e| format!("post {}: {e}", request.endpoint))?;
        Ok(response.status().as_u16())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeliveryReport {
    /// 推送服务收下了（2xx；Apple 回 201）。
    pub sent: usize,
    /// 订阅已失效（404 / 410，或本地就组不出请求）的端点——调用方从账本删掉。
    pub pruned: Vec<String>,
    /// 其它失败（网络、5xx、429…）：只记日志，订阅保留，下次再试。
    pub failed: usize,
}

/// 给 `mobile::tests` 复用的 RFC 8291 用户代理密钥：能过 `Subscription::from_json` 的校验。
#[cfg(test)]
pub(crate) mod fixtures {
    use serde_json::{json, Value};

    pub const UA_PUBLIC: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    pub const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";

    /// 浏览器 `PushSubscription.toJSON()` 的形状，端点尾巴用 `tail` 区分。
    pub fn subscription_body(tail: &str) -> Value {
        json!({
            "endpoint": format!("https://web.push.apple.com/QAbc/{tail}"),
            "keys": { "p256dh": UA_PUBLIC, "auth": AUTH }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::signature::Verifier;
    use p256::ecdsa::VerifyingKey;
    use std::sync::Mutex;

    // ---- RFC 8291 附录 A ----
    const RFC_PLAINTEXT: &str = "When I grow up, I want to be a watermelon";
    const RFC_AS_PRIVATE: &str = "yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw";
    const RFC_AS_PUBLIC: &str =
        "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8";
    const RFC_UA_PUBLIC: &str = super::fixtures::UA_PUBLIC;
    const RFC_AUTH: &str = super::fixtures::AUTH;
    const RFC_SALT: &str = "DGv6ra1nlYgDCS1FRnbzlw";
    const RFC_OUTPUT: &str = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml\
mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT\
pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN";

    /// 确定性「随机」：填固定字节。0x42… 小于曲线阶，是合法标量。
    fn fixed_random(buf: &mut [u8]) -> Result<(), String> {
        for (i, b) in buf.iter_mut().enumerate() {
            *b = 0x42 ^ (i as u8);
        }
        Ok(())
    }

    fn rfc_subscription(client: &str) -> Subscription {
        Subscription {
            owner:String::new(),user_id:String::new(),workspace_id:String::new(),binding_generation:String::new(),
            client: client.into(),
            endpoint: format!("https://web.push.apple.com/QAbc/{client}"),
            p256dh: RFC_UA_PUBLIC.into(),
            auth: RFC_AUTH.into(),
            created_at: 1,
            muted: false,
        }
    }

    #[test]
    fn rfc8291_vector_encrypts_to_the_published_body() {
        let as_secret = SecretKey::from_slice(&b64url_decode(RFC_AS_PRIVATE).unwrap()).unwrap();
        assert_eq!(
            b64url(as_secret.public_key().to_encoded_point(false).as_bytes()),
            RFC_AS_PUBLIC,
            "私钥推出的公钥要与 RFC 一致"
        );
        let mut salt = [0u8; 16];
        salt.copy_from_slice(&b64url_decode(RFC_SALT).unwrap());
        let body = encrypt_aes128gcm(
            &b64url_decode(RFC_UA_PUBLIC).unwrap(),
            &b64url_decode(RFC_AUTH).unwrap(),
            RFC_PLAINTEXT.as_bytes(),
            &as_secret,
            &salt,
        )
        .unwrap();
        // RFC 正文写 `Content-Length: 145` 是勘误：附录给的 base64url 输出 192 字符 = 144 字节
        // （86 头 + 41 明文 + 1 分隔符 + 16 标签）。以逐字节对照为准。
        assert_eq!(body.len(), 144);
        assert_eq!(b64url(&body), RFC_OUTPUT);
    }

    #[test]
    fn encryption_rejects_a_bad_auth_or_key() {
        let as_secret = SecretKey::from_slice(&b64url_decode(RFC_AS_PRIVATE).unwrap()).unwrap();
        let salt = [7u8; 16];
        let ua = b64url_decode(RFC_UA_PUBLIC).unwrap();
        assert!(
            encrypt_aes128gcm(&ua, &[1u8; 15], b"x", &as_secret, &salt).is_err(),
            "auth 长度不对"
        );
        assert!(
            encrypt_aes128gcm(&ua[..40], &[1u8; 16], b"x", &as_secret, &salt).is_err(),
            "公钥截断"
        );
        let too_big = vec![b'a'; RECORD_SIZE as usize];
        assert!(
            encrypt_aes128gcm(&ua, &[1u8; 16], &too_big, &as_secret, &salt).is_err(),
            "超过一条记录"
        );
    }

    #[test]
    fn generated_keys_round_trip_and_look_like_p256() {
        let keys = VapidKeys::generate(fixed_random).unwrap();
        assert_eq!(keys.public_bytes()[0], 0x04, "未压缩点前缀");
        assert_eq!(keys.public_b64().len(), 87, "65 字节 base64url 无填充");
        let again = VapidKeys::from_private_b64(&keys.private_b64()).unwrap();
        assert_eq!(again, keys);
        assert!(
            !format!("{keys:?}").contains(&keys.private_b64()),
            "Debug 不带私钥"
        );
    }

    #[test]
    fn endpoint_origin_keeps_scheme_and_host_only() {
        assert_eq!(
            endpoint_origin("https://web.push.apple.com/QGxyz/abc?x=1#f").unwrap(),
            "https://web.push.apple.com"
        );
        assert_eq!(
            endpoint_origin("https://h.example:8443/p").unwrap(),
            "https://h.example:8443"
        );
        assert!(endpoint_origin("web.push.apple.com/x").is_err());
        assert!(endpoint_origin("https:///x").is_err());
    }

    fn sender(keys: &VapidKeys) -> Sender<'_> {
        Sender {
            keys,
            subject: "https://linger.example",
            random: fixed_random,
            now_secs: 1_700_000_000,
        }
    }

    #[test]
    fn the_vapid_subject_is_the_relay_origin_when_a_relay_is_configured() {
        // Apple 对 sub 里的域名较真：`mailto:linger@localhost` 真机回 403 BadJwtToken，中继地址就 201。
        assert_eq!(
            vapid_subject_for(Some("https://relay.example.invalid")),
            "https://relay.example.invalid"
        );
        assert_eq!(
            vapid_subject_for(Some("https://relay.example.invalid/")),
            "https://relay.example.invalid",
            "去掉路径"
        );
        assert_eq!(
            vapid_subject_for(Some("not a url")),
            VAPID_SUBJECT_FALLBACK,
            "解析不了退兜底"
        );
        assert_eq!(vapid_subject_for(None), VAPID_SUBJECT_FALLBACK);
    }

    #[test]
    fn vapid_header_is_an_es256_jwt_verifiable_with_the_public_key() {
        let keys = VapidKeys::generate(fixed_random).unwrap();
        let header = vapid_authorization(
            &keys,
            "https://web.push.apple.com/QAbc/1",
            "https://linger.example",
            1_700_000_000,
        )
        .unwrap();
        let (t, k) = header
            .strip_prefix("vapid t=")
            .and_then(|rest| rest.split_once(", k="))
            .expect("vapid t=…, k=…");
        assert_eq!(k, keys.public_b64());
        let parts: Vec<&str> = t.split('.').collect();
        assert_eq!(parts.len(), 3);
        let head: Value = serde_json::from_slice(&b64url_decode(parts[0]).unwrap()).unwrap();
        assert_eq!(head, json!({ "typ": "JWT", "alg": "ES256" }));
        let claims: Value = serde_json::from_slice(&b64url_decode(parts[1]).unwrap()).unwrap();
        assert_eq!(claims["aud"], "https://web.push.apple.com");
        assert_eq!(claims["exp"], 1_700_000_000 + VAPID_JWT_TTL_SECS);
        assert_eq!(claims["sub"], "https://linger.example");
        let sig_bytes = b64url_decode(parts[2]).unwrap();
        assert_eq!(sig_bytes.len(), 64, "裸 r‖s，不是 DER");
        let signature = Signature::from_slice(&sig_bytes).unwrap();
        let verifier = VerifyingKey::from_sec1_bytes(keys.public_bytes()).unwrap();
        verifier
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .expect("签名要能用 k= 里的公钥验过");
    }

    #[test]
    fn build_request_carries_the_web_push_headers_and_an_encrypted_body() {
        let keys = VapidKeys::generate(fixed_random).unwrap();
        let sub = rfc_subscription("phone-a");
        let payload = br#"{"title":"Linger","body":"hi"}"#;
        let request = sender(&keys)
            .build_request(&sub, payload, Some("topic-1"))
            .unwrap();
        assert_eq!(request.endpoint, sub.endpoint);
        let header = |name: &str| {
            request
                .headers
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(header("Content-Encoding"), Some("aes128gcm"));
        assert_eq!(header("Content-Type"), Some("application/octet-stream"));
        assert_eq!(header("TTL"), Some("1800"));
        assert_eq!(header("Urgency"), Some("high"));
        assert_eq!(header("Topic"), Some("topic-1"));
        assert!(header("Authorization").unwrap().starts_with("vapid t="));
        assert_eq!(request.body.len(), 86 + payload.len() + 1 + 16);
        assert_eq!(&request.body[16..20], &RECORD_SIZE.to_be_bytes());
        assert_eq!(request.body[20], 65);
        // 没给 topic 就没有 Topic 头。
        let plain = sender(&keys).build_request(&sub, payload, None).unwrap();
        assert!(plain.headers.iter().all(|(n, _)| *n != "Topic"));
    }

    #[test]
    fn topic_is_32_url_safe_chars_and_stable_per_session() {
        let a = topic_for("session-a");
        assert_eq!(a.len(), 32);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_eq!(a, topic_for("session-a"));
        assert_ne!(a, topic_for("session-b"));
    }

    #[test]
    fn subscription_from_json_validates_the_browser_shape() {
        let good = json!({
            "endpoint": "https://web.push.apple.com/QAbc/1",
            "keys": { "p256dh": RFC_UA_PUBLIC, "auth": RFC_AUTH }
        });
        let sub = Subscription::from_json("phone-1", &good, 42).unwrap();
        assert_eq!(sub.client, "phone-1");
        assert_eq!(sub.created_at, 42);
        assert!(!sub.muted, "不带 muted 就是没静音");
        // 页面把免打扰状态附在同一份体里：跟着订阅进账本。
        let quiet = json!({
            "endpoint": "https://web.push.apple.com/QAbc/1",
            "keys": { "p256dh": RFC_UA_PUBLIC, "auth": RFC_AUTH },
            "muted": true
        });
        assert!(
            Subscription::from_json("phone-1", &quiet, 42)
                .unwrap()
                .muted
        );
        // 带填充的 base64 也收。
        let padded = json!({
            "endpoint": "https://web.push.apple.com/QAbc/1",
            "keys": { "p256dh": format!("{RFC_UA_PUBLIC}="), "auth": format!("{RFC_AUTH}==") }
        });
        assert!(Subscription::from_json("phone-1", &padded, 42).is_ok());
        for (label, bad) in [
            (
                "http endpoint",
                json!({ "endpoint": "http://x/1", "keys": { "p256dh": RFC_UA_PUBLIC, "auth": RFC_AUTH } }),
            ),
            ("no keys", json!({ "endpoint": "https://x/1" })),
            (
                "bad p256dh",
                json!({ "endpoint": "https://x/1", "keys": { "p256dh": "AAAA", "auth": RFC_AUTH } }),
            ),
            (
                "short auth",
                json!({ "endpoint": "https://x/1", "keys": { "p256dh": RFC_UA_PUBLIC, "auth": "AAAA" } }),
            ),
        ] {
            assert!(
                Subscription::from_json("phone-1", &bad, 42).is_err(),
                "{label}"
            );
        }
        assert!(
            Subscription::from_json("  ", &good, 42).is_err(),
            "client 不能空"
        );
    }

    #[test]
    fn book_upserts_by_endpoint_and_client_and_caps_at_max() {
        let mut book = PushBook::default();
        let mut a = rfc_subscription("phone-a");
        assert_eq!(book.upsert(a.clone()), 1);
        // 同 endpoint 覆盖。
        a.auth = "AAAAAAAAAAAAAAAAAAAAAA".into();
        assert_eq!(book.upsert(a.clone()), 1);
        assert_eq!(book.subscriptions()[0].auth, a.auth);
        // 同一台手机换了端点：旧的走人。
        let mut a2 = rfc_subscription("phone-a");
        a2.endpoint = "https://web.push.apple.com/QAbc/new".into();
        assert_eq!(book.upsert(a2.clone()), 1);
        assert_eq!(book.subscriptions()[0].endpoint, a2.endpoint);
        // 上限：最老的被挤掉。
        for i in 0..MAX_SUBSCRIPTIONS + 2 {
            let mut s = rfc_subscription(&format!("phone-{i}"));
            s.created_at = 100 + i as i64;
            book.upsert(s);
        }
        assert_eq!(book.subscriptions().len(), MAX_SUBSCRIPTIONS);
        assert!(
            book.for_client("phone-a").is_empty(),
            "created_at=1 的 phone-a 最老，先被挤"
        );
        assert!(book.for_client("phone-0").is_empty());
        assert_eq!(book.for_client("phone-9").len(), 1);
        assert!(book.remove(&book.subscriptions()[0].endpoint.clone()));
        assert!(!book.remove("https://nope"));
    }

    #[test]
    fn set_muted_flips_only_that_clients_subscriptions() {
        let mut book = PushBook::default();
        book.upsert(rfc_subscription("phone-a"));
        book.upsert(rfc_subscription("phone-b"));
        assert_eq!(book.set_muted("phone-a", true), 1);
        assert!(book.for_client("phone-a")[0].muted);
        assert!(!book.for_client("phone-b")[0].muted, "别的手机不受影响");
        assert_eq!(book.set_muted("phone-a", true), 0, "已是该值不算改动");
        assert_eq!(
            book.set_muted("phone-nobody", true),
            0,
            "没订阅的手机没得改"
        );
        assert_eq!(book.set_muted("phone-a", false), 1);
        assert!(!book.for_client("phone-a")[0].muted);
        // 手机重新上报订阅时以上报的为准（手机是权威）：带 muted:true 的新订阅盖掉旧的 false。
        let body = json!({
            "endpoint": "https://web.push.apple.com/QAbc/phone-a",
            "keys": { "p256dh": RFC_UA_PUBLIC, "auth": RFC_AUTH },
            "muted": true
        });
        book.upsert(Subscription::from_json("phone-a", &body, 9).unwrap());
        assert_eq!(
            book.for_client("phone-a").len(),
            1,
            "同 endpoint 覆盖，不是多一条"
        );
        assert!(book.for_client("phone-a")[0].muted);
    }

    #[test]
    fn book_round_trips_through_disk_and_keeps_the_key() {
        let dir = std::env::temp_dir().join(format!(
            "linger-push-book-{}-{}",
            std::process::id(),
            now_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(PUSH_FILE);

        let mut book = PushBook::load(&path);
        assert!(book.vapid().is_none(), "空文件 = 空账本");
        assert!(book.ensure_vapid(fixed_random).unwrap(), "第一次要生成");
        assert!(!book.ensure_vapid(fixed_random).unwrap(), "有了就不再生成");
        book.upsert(rfc_subscription("phone-a"));
        let mut quiet = rfc_subscription("phone-quiet");
        quiet.muted = true;
        book.upsert(quiet);
        book.save(&path).unwrap();
        assert!(
            !dir.join("mobile-push.json.tmp").exists(),
            "临时文件改名后不留下"
        );

        let again = PushBook::load(&path);
        assert_eq!(again, book);
        assert_eq!(again.public_key_b64(), book.public_key_b64());
        assert!(
            again.for_client("phone-quiet")[0].muted,
            "免打扰位跟着落盘、回读"
        );
        assert!(!again.for_client("phone-a")[0].muted);

        // 免打扰之前写下的旧账本没有 muted 字段：读出来是没静音，不是读坏。
        std::fs::write(
            &path,
            json!({
                "vapid": { "privateKey": book.vapid().unwrap().private_b64(), "publicKey": book.public_key_b64() },
                "subscriptions": [{
                    "client": "phone-old",
                    "endpoint": "https://web.push.apple.com/QAbc/old",
                    "p256dh": RFC_UA_PUBLIC,
                    "auth": RFC_AUTH,
                    "createdAt": 5
                }]
            })
            .to_string(),
        )
        .unwrap();
        let legacy = PushBook::load(&path);
        assert_eq!(legacy.public_key_b64(), book.public_key_b64());
        assert_eq!(legacy.for_client("phone-old").len(), 1);
        assert!(
            !legacy.for_client("phone-old")[0].muted,
            "旧格式缺 muted 视为 false"
        );

        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(PushBook::load(&path), PushBook::default(), "坏文件当空");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn now_nanos() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }

    /// 按端点尾巴回不同状态码，并记下发出去的请求。
    struct ScriptedTransport {
        statuses: Vec<(&'static str, Result<u16, String>)>,
        seen: Mutex<Vec<PushRequest>>,
    }

    impl PushTransport for ScriptedTransport {
        fn send(&self, request: &PushRequest) -> Result<u16, String> {
            self.seen.lock().unwrap().push(request.clone());
            self.statuses
                .iter()
                .find(|(suffix, _)| request.endpoint.ends_with(suffix))
                .map(|(_, status)| status.clone())
                .unwrap_or(Ok(201))
        }
    }

    /// 真机排障：拿真实账本给每个订阅发一条，打印推送服务的状态码与响应体（Apple 会在体里写
    /// `reason`，如 BadJwtToken / VapidPkHashMismatch）。默认忽略，需要时：
    /// `LINGER_PUSH_BOOK=<mobile-push.json> cargo test -p linger -- --ignored --nocapture send_a_real_push`
    #[test]
    #[ignore]
    fn send_a_real_push_to_the_stored_subscriptions() {
        let Ok(path) = std::env::var("LINGER_PUSH_BOOK") else {
            eprintln!("LINGER_PUSH_BOOK 未设置，跳过");
            return;
        };
        let book = PushBook::load(Path::new(&path));
        let keys = book.vapid().expect("账本里要有 VAPID 钥");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let payload =
            json!({ "title": "Linger", "body": "排障测试推送", "tag": "linger-diag" }).to_string();
        let payload = payload.as_bytes();
        // `LINGER_PUSH_SUBJECTS`：逗号分隔的候选 sub，逐个试；不设就用兜底值。
        let subjects = std::env::var("LINGER_PUSH_SUBJECTS")
            .unwrap_or_else(|_| VAPID_SUBJECT_FALLBACK.to_string());
        eprintln!("subscriptions: {}", book.subscriptions().len());
        for subject in subjects.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let sender = Sender {
                keys,
                subject,
                random: super::super::os_random,
                now_secs: now,
            };
            for sub in book.subscriptions() {
                let request = sender.build_request(sub, payload, None).expect("build");
                let client = reqwest::blocking::Client::builder()
                    .min_tls_version(reqwest::tls::Version::TLS_1_2)
                    .timeout(Duration::from_secs(15))
                    .build()
                    .unwrap();
                let mut req = client.post(&request.endpoint).body(request.body.clone());
                for (name, value) in &request.headers {
                    req = req.header(*name, value);
                }
                match req.send() {
                    Ok(response) => {
                        let status = response.status();
                        let body = response.text().unwrap_or_default();
                        eprintln!(
                            "sub={subject} client={} -> HTTP {status} body: {body}",
                            sub.client
                        );
                    }
                    Err(e) => eprintln!(
                        "sub={subject} client={} -> transport error: {e}",
                        sub.client
                    ),
                }
            }
        }
    }

    #[test]
    fn deliver_counts_sent_prunes_gone_and_keeps_transient_failures() {
        let keys = VapidKeys::generate(fixed_random).unwrap();
        let mut broken = rfc_subscription("phone-broken");
        broken.p256dh = "AAAA".into();
        let targets = vec![
            rfc_subscription("phone-ok"),
            rfc_subscription("phone-gone"),
            rfc_subscription("phone-expired"),
            rfc_subscription("phone-busy"),
            rfc_subscription("phone-offline"),
            broken.clone(),
        ];
        let transport = ScriptedTransport {
            statuses: vec![
                ("phone-gone", Ok(410)),
                ("phone-expired", Ok(404)),
                ("phone-busy", Ok(429)),
                ("phone-offline", Err("connect timeout".into())),
            ],
            seen: Mutex::new(Vec::new()),
        };
        let report = sender(&keys).deliver(&targets, b"{}", Some("t"), &transport);
        assert_eq!(report.sent, 1);
        assert_eq!(report.failed, 2, "429 与网络错误都只算失败，不删订阅");
        assert_eq!(
            report.pruned,
            vec![
                targets[1].endpoint.clone(),
                targets[2].endpoint.clone(),
                broken.endpoint.clone(),
            ],
            "410 / 404 / 组不出请求的都要删"
        );
        let seen = transport.seen.lock().unwrap();
        assert_eq!(seen.len(), 5, "坏钥那条根本没发出去");
        assert!(seen
            .iter()
            .all(|r| r.headers.iter().any(|(n, v)| *n == "Topic" && v == "t")));
    }
}
