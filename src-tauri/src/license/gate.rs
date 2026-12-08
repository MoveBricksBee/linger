//! 把 KeyForge 的许可映射成访问门已经在读的对象。
//! `activated` 决定放行，`recoverable` 决定是否显示「点击恢复激活」，`message` 是门上的文案。
//! 失败也要回这个对象：返回 null 时前端读 `.activated` 会直接抛错。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::client::{LicenseClient, LicenseError, LicenseTransport, SignedReply};
use super::device::{self, Device};
use super::policy::ActivationPolicy;
use super::store::{LicenseStore, Record};
use super::PRODUCT_ID;

const WIPE_CODES: [&str; 4] = [
    "bad_device_token",
    "device_not_found",
    "license_revoked",
    "license_banned",
];
const REFRESH_FLOOR: Duration = Duration::from_secs(6);
const REDEEM_TIMEOUT: Duration = Duration::from_secs(15);
const ATTEMPT_GAP: i64 = 30;

struct Inner {
    loaded: bool,
    record: Option<Record>,
    device: Option<Device>,
    recollected: bool,
    sid: String,
    device_ok: Option<bool>,
    device_matched: bool,
    last_attempt: i64,
}

struct Plan {
    lid: String,
    did: String,
    parts: BTreeMap<String, String>,
    sid: String,
    token: String,
    now: i64,
}

pub struct LicenseGate {
    inner: Mutex<Inner>,
    flight: Mutex<()>,
    store: LicenseStore,
    client: LicenseClient,
    dir: PathBuf,
    live_device: bool,
    fixed_device: Option<Device>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    skip: bool,
    policy: Option<ActivationPolicy>,
    heartbeat_started: AtomicBool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessBlock {
    ActivationRequired,
    PolicyUnavailable,
}

impl AccessBlock {
    pub fn code(self) -> &'static str {
        match self {
            Self::ActivationRequired => "activation_required",
            Self::PolicyUnavailable => "activation_policy_unavailable",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::ActivationRequired => "请先在电脑端激活 Linger",
            Self::PolicyUnavailable => "暂时无法获取激活设置，请在电脑端联网后重试",
        }
    }
}

fn same_saved(record: &Record, snapshot: &Record) -> bool {
    record.token == snapshot.token
        && record.sid == snapshot.sid
        && record.seen_wall == snapshot.seen_wall
        && record.session_replaced == snapshot.session_replaced
        && record.last_ok_at == snapshot.last_ok_at
}

impl LicenseGate {
    pub fn open(dir: PathBuf) -> Self {
        let keys = super::verify::keys_from_env();
        let base = license_base();
        let policy = if cfg!(feature = "standalone") {
            ActivationPolicy::standalone()
        } else {
            ActivationPolicy::open(&dir)
        };
        let mut gate = Self::build(
            dir,
            Arc::new(super::client::ReqwestTransport),
            keys,
            base,
            true,
            None,
            Arc::new(unix_now),
            skip_from_env(),
        );
        gate.policy = Some(policy);
        gate
    }

    pub fn status(&self) -> Value {
        self.status_after_policy_refresh(false)
    }

    pub fn retry_policy(&self) -> Value {
        self.status_after_policy_refresh(true)
    }

    fn status_after_policy_refresh(&self, force: bool) -> Value {
        if self.skip {
            return dev_view();
        }
        if let Some(view) = self.policy_view(force) {
            return view;
        }
        self.ensure_loaded();
        self.refresh(false);
        self.render()
    }

    fn policy_view(&self, force: bool) -> Option<Value> {
        match self.policy.as_ref()?.refresh(force) {
            Some(true) => None,
            Some(false) => {
                let mut view = denied("", false, "not_required", None);
                // The embedded launcher uses this compatibility field to open
                // the main view. Free access has no license, tier or identity.
                view["activated"] = Value::Bool(true);
                Some(view)
            }
            None => {
                let blocked = AccessBlock::PolicyUnavailable;
                Some(denied(blocked.message(), false, blocked.code(), None))
            }
        }
    }

    pub fn access_block(&self) -> Option<AccessBlock> {
        if self.skip {
            return None;
        }
        match self.policy.as_ref().map_or(Some(true), ActivationPolicy::current) {
            Some(false) => None,
            None => Some(AccessBlock::PolicyUnavailable),
            Some(true) => {
                let guard = self.lock();
                let now = wall_or_seen(
                    (self.clock)(),
                    guard.record.as_ref().map_or(0, |record| record.seen_wall),
                );
                let active = decision_view(guard.record.as_ref(), now, guard.device_ok == Some(true));
                (active["activated"] != true).then_some(AccessBlock::ActivationRequired)
            }
        }
    }

    pub fn redeem(&self, code: &str) -> Value {
        if self.skip {
            return dev_view();
        }
        if let Some(view) = self.policy_view(false) {
            return view;
        }
        let code = code.trim();
        if code.is_empty() {
            return denied("请输入激活码", false, "inactive", None);
        }
        let _flight = self.lock_flight();
        self.ensure_loaded();
        let device = self.current_device();
        let sid = self.sid();
        match self
            .client
            .activate(code, &device, &sid, REDEEM_TIMEOUT)
        {
            Ok(reply) => {
                let token = reply
                    .payload
                    .get("device_token")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string();
                match self.accept(reply, token) {
                    Ok(()) => {
                        let mut guard = self.lock();
                        guard.device_ok = Some(true);
                        guard.device_matched = true;
                        drop(guard);
                        self.render()
                    }
                    Err(error) => denied(&error.message, false, "inactive", None),
                }
            }
            Err(error) => denied(&error.message, false, "inactive", None),
        }
    }

    pub fn recover(&self) -> Value {
        if self.skip {
            return dev_view();
        }
        if let Some(view) = self.policy_view(false) {
            return view;
        }
        self.ensure_loaded();
        if !self.has_token() {
            return denied("请输入激活码", false, "inactive", None);
        }
        self.refresh(true);
        self.render()
    }

    pub fn identity(&self) -> Value {
        if self.skip {
            return json!({
                "identity": { "id": "dev", "email": "dev@local", "displayName": "Dev" },
                "accessType": "local",
                "email": "dev@local"
            });
        }
        let status = self.status();
        let identity = status
            .get("identity")
            .cloned()
            .unwrap_or_else(|| json!({ "id": "", "email": "", "displayName": "" }));
        let email = identity
            .get("email")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string();
        let access = match status["status"].as_str() {
            Some("active") => "license",
            Some("not_required") => "local",
            _ => "none",
        };
        json!({
            "identity": identity,
            "accessType": access,
            "email": email
        })
    }

    pub fn revoke_local(&self) {
        let _flight = self.lock_flight();
        self.clear_local();
    }

    fn clear_local(&self) {
        self.store.clear();
        let mut guard = self.lock();
        guard.record = None;
        guard.loaded = true;
        guard.device_ok = None;
        guard.device_matched = false;
    }

    pub fn spawn_heartbeat(self: &Arc<Self>, on_access_change: impl Fn() + Send + 'static) {
        if self.skip
            || self.policy.as_ref().is_some_and(ActivationPolicy::is_standalone)
            || self.heartbeat_started.swap(true, Ordering::SeqCst)
        {
            return;
        }
        let gate = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("license-heartbeat".to_string())
            .spawn(move || {
                let mut previous = Value::Null;
                loop {
                    let status = gate.status();
                    if status != previous {
                        previous = status;
                        on_access_change();
                    }
                    let mut wait = Duration::from_secs(gate.heartbeat_wait());
                    if let Some(policy) = &gate.policy {
                        wait = wait.min(policy.until_refresh());
                    }
                    std::thread::sleep(wait.max(Duration::from_secs(1)));
                }
            });
    }

    fn heartbeat_wait(&self) -> u64 {
        let guard = self.lock();
        let seconds = guard
            .record
            .as_ref()
            .map(|record| record.hb_interval())
            .unwrap_or(60)
            .clamp(15, 24 * 3600);
        seconds as u64
    }

    fn refresh(&self, takeover: bool) {
        let _flight = self.lock_flight();
        self.ensure_loaded();
        let Some(plan) = self.plan(takeover) else {
            return;
        };
        let result = self.client.heartbeat(
            &plan.lid,
            &plan.did,
            &plan.parts,
            &plan.sid,
            &plan.token,
            takeover,
            plan.now,
            REFRESH_FLOOR,
        );
        self.apply(plan, result);
    }

    fn plan(&self, takeover: bool) -> Option<Plan> {
        if !self.has_token() {
            return None;
        }
        self.ensure_device_checked();
        let device = self.current_device();
        let guard = self.lock();
        let record = guard.record.clone()?;
        if record.token.is_empty() || record.lid().is_empty() {
            return None;
        }
        if guard.device_ok == Some(false) {
            return None;
        }
        let now = wall_or_seen((self.clock)(), record.seen_wall);
        if !takeover {
            if record.session_replaced {
                return None;
            }
            if record.last_ok_at > 0 && now - record.last_ok_at < record.hb_interval() {
                return None;
            }
            if guard.last_attempt > 0 && now - guard.last_attempt < ATTEMPT_GAP {
                return None;
            }
        }
        let did = if (guard.device_matched || device.parts.len() < 2) && !record.did().is_empty() {
            record.did()
        } else {
            device.id.clone()
        };
        Some(Plan {
            lid: record.lid(),
            did,
            parts: device.parts,
            sid: guard.sid.clone(),
            token: record.token,
            now,
        })
    }

    fn ensure_device_checked(&self) {
        let pending = {
            let guard = self.lock();
            guard.loaded && guard.record.is_some() && guard.device_ok.is_none()
        };
        if !pending {
            return;
        }
        let mut device = self.current_device();
        let record = self.lock().record.clone().unwrap();
        let recollected = self.lock().recollected;
        if self.live_device && device.id != record.did() && !recollected {
            device = device::collect(&self.dir);
            self.lock().device = Some(device.clone());
            self.lock().recollected = true;
        }
        let (ok, matched) = compare_device(&device, &record);
        let mut guard = self.lock();
        guard.device_ok = Some(ok);
        guard.device_matched = matched;
    }

    fn apply(&self, plan: Plan, result: Result<SignedReply, LicenseError>) {
        match result {
            Ok(reply) => {
                if let Err(error) = self.accept(reply, plan.token) {
                    self.note_attempt(plan.now);
                    let _ = error;
                }
            }
            Err(error) if WIPE_CODES.contains(&error.code.as_str()) => {
                eprintln!("[license] local license cleared ({})", error.code);
                self.clear_local();
            }
            Err(error) if error.code == "session_replaced" => {
                self.mark_replaced(plan.now);
            }
            Err(_) => self.note_attempt(plan.now),
        }
    }

    fn accept(&self, reply: SignedReply, fallback_token: String) -> Result<(), LicenseError> {
        let product = reply
            .payload
            .get("product")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if product != PRODUCT_ID {
            return Err(LicenseError::new("product_mismatch", "该许可不属于 Linger"));
        }
        let token = reply
            .payload
            .get("device_token")
            .and_then(|value| value.as_str())
            .filter(|text| !text.is_empty())
            .unwrap_or(fallback_token.as_str())
            .to_string();
        if token.is_empty() {
            return Err(LicenseError::new(
                "bad_device_token",
                "授权服务器没有返回设备令牌",
            ));
        }
        let now = reply
            .payload
            .get("iat")
            .and_then(|value| value.as_i64())
            .filter(|value| *value > 0)
            .unwrap_or_else(|| (self.clock)());
        let device = self.current_device();
        let mut guard = self.lock();
        let previous_parts = guard
            .record
            .as_ref()
            .map(|record| record.local_parts.clone())
            .unwrap_or_default();
        let server_did = reply
            .payload
            .get("did")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if !guard.device_matched && server_did == device.id {
            guard.device_matched = true;
        }
        let mut local_parts = previous_parts;
        if guard.device_matched && device.parts.len() >= local_parts.len() {
            local_parts = device.parts.clone();
        }
        let sid = guard.sid.clone();
        let record = Record {
            payload: reply.payload,
            body: reply.body,
            signature: reply.signature,
            key_id: reply.key_id,
            token,
            last_ok_at: now,
            seen_wall: now,
            session_replaced: false,
            local_parts,
            sid,
        };
        self.store.save(&record).map_err(|_| {
            LicenseError::new(
                "save_failed",
                "激活已在服务器上完成，但本机没能保存许可，请再试一次",
            )
        })?;
        guard.record = Some(record);
        guard.loaded = true;
        guard.device_ok = Some(true);
        guard.last_attempt = now;
        Ok(())
    }

    fn mark_replaced(&self, now: i64) {
        let saved = {
            let mut guard = self.lock();
            guard.last_attempt = now;
            let Some(record) = guard.record.as_mut() else {
                return;
            };
            let previous = record.clone();
            record.session_replaced = true;
            (previous, record.clone())
        };
        let (previous, snapshot) = saved;
        if self.store.save(&snapshot).is_err() {
            let mut guard = self.lock();
            if guard.record.as_ref().is_some_and(|record| same_saved(record, &snapshot)) {
                guard.record = Some(previous);
            }
        }
    }

    fn note_attempt(&self, now: i64) {
        self.lock().last_attempt = now;
    }

    fn render(&self) -> Value {
        let now = self.trusted_now();
        let guard = self.lock();
        let device_ok = guard.device_ok.unwrap_or(true);
        decision_view(guard.record.as_ref(), now, device_ok)
    }

    fn trusted_now(&self) -> i64 {
        let wall = (self.clock)();
        let (trusted, pending) = {
            let mut guard = self.lock();
            let seen = guard.record.as_ref().map(|record| record.seen_wall).unwrap_or(0);
            let trusted = wall_or_seen(wall, seen);
            let pending = if let Some(record) = guard.record.as_mut() {
                if trusted > record.seen_wall && trusted - record.seen_wall >= 60 {
                    let previous = record.seen_wall;
                    record.seen_wall = trusted;
                    Some((previous, record.clone()))
                } else {
                    None
                }
            } else {
                None
            };
            (trusted, pending)
        };
        if let Some((previous, snapshot)) = pending {
            if self.store.save(&snapshot).is_err() {
                let mut guard = self.lock();
                if let Some(record) = guard.record.as_mut() {
                    if record.seen_wall == snapshot.seen_wall {
                        record.seen_wall = previous;
                    }
                }
            }
        }
        trusted
    }

    fn ensure_loaded(&self) {
        let mut guard = self.lock();
        if guard.loaded {
            return;
        }
        guard.record = self.store.load();
        if let Some(record) = guard.record.as_ref() {
            if !record.sid.is_empty() {
                guard.sid = record.sid.clone();
            }
        }
        guard.loaded = true;
        guard.device_ok = None;
    }

    fn current_device(&self) -> Device {
        if let Some(device) = self.lock().device.clone() {
            return device;
        }
        let device = if let Some(device) = self.fixed_device.clone() {
            device
        } else {
            device::collect(&self.dir)
        };
        self.lock().device = Some(device.clone());
        device
    }

    fn sid(&self) -> String {
        self.lock().sid.clone()
    }

    fn has_token(&self) -> bool {
        self.lock()
            .record
            .as_ref()
            .is_some_and(|record| !record.token.is_empty())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn lock_flight(&self) -> std::sync::MutexGuard<'_, ()> {
        self.flight.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn build(
        dir: PathBuf,
        transport: Arc<dyn LicenseTransport>,
        keys: BTreeMap<String, [u8; 32]>,
        base: String,
        live_device: bool,
        fixed_device: Option<Device>,
        clock: Arc<dyn Fn() -> i64 + Send + Sync>,
        skip: bool,
    ) -> Self {
        let store = LicenseStore::new(dir.clone(), keys.clone());
        Self {
            inner: Mutex::new(Inner {
                loaded: false,
                record: None,
                device: None,
                recollected: false,
                sid: device::new_sid(),
                device_ok: None,
                device_matched: false,
                last_attempt: 0,
            }),
            flight: Mutex::new(()),
            store,
            client: LicenseClient {
                transport,
                base,
                keys,
                app_version: env!("CARGO_PKG_VERSION").to_string(),
            },
            dir,
            live_device,
            fixed_device,
            clock,
            skip,
            policy: None,
            heartbeat_started: AtomicBool::new(false),
        }
    }
}

fn wall_or_seen(wall: i64, seen: i64) -> i64 {
    wall.max(seen)
}

fn compare_device(device: &Device, record: &Record) -> (bool, bool) {
    if device.id == record.did() {
        return (true, true);
    }
    // 旧许可没存过指纹，采集不到两项时仍放行。已经存了指纹、但本机对得上的项不足两个，
    // 不能当成同一台机器：拷走的许可落到一台 SMBIOS / MachineGuid 都读失败的电脑上时，
    // 只剩一个新的安装号，不能继续保持激活。
    if record.local_parts.is_empty() {
        return (true, false);
    }
    let comparable = record
        .local_parts
        .keys()
        .filter(|key| device.parts.contains_key(*key))
        .count();
    if comparable < 2 {
        return (false, false);
    }
    let hits = record
        .local_parts
        .iter()
        .filter(|(key, value)| device.parts.get(*key) == Some(*value))
        .count();
    let matched = hits >= 2;
    (matched, matched)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn license_base() -> String {
    if cfg!(debug_assertions) {
        if let Ok(value) = std::env::var("LINGER_LICENSE_BASE") {
            let value = value.trim().trim_end_matches('/').to_string();
            if value.starts_with("https://") || value.starts_with("http://") {
                return value;
            }
        }
    }
    super::LICENSE_BASE.to_string()
}

fn skip_from_env() -> bool {
    cfg!(debug_assertions) && std::env::var("LINGER_LICENSE_SKIP").ok().as_deref() == Some("1")
}

fn dev_view() -> Value {
    json!({
        "activated": true,
        "recoverable": false,
        "message": "",
        "status": "active",
        "tier": "pro",
        "trialActive": false,
        "expiresAt": Value::Null,
        "identity": { "id": "dev", "email": "dev@local", "displayName": "Dev" }
    })
}

fn denied(message: &str, recoverable: bool, status: &str, expires_at: Option<i64>) -> Value {
    json!({
        "activated": false,
        "recoverable": recoverable,
        "message": message,
        "status": status,
        "tier": "",
        "trialActive": false,
        "expiresAt": expires_at.map(|exp| json!(exp)).unwrap_or(Value::Null),
        "identity": { "id": "", "email": "", "displayName": "" }
    })
}

fn decision_view(record: Option<&Record>, now: i64, device_ok: bool) -> Value {
    let Some(record) = record else {
        return denied("请输入激活码", false, "inactive", None);
    };
    let expires_at = record.exp().map(|exp| exp.saturating_mul(1000));
    if record.product() != PRODUCT_ID {
        return denied("本机保存的许可不属于 Linger", false, "inactive", expires_at);
    }
    if !device_ok {
        return denied(
            "本机保存的许可来自另一台电脑，请重新输入激活码",
            false,
            "inactive",
            expires_at,
        );
    }
    if record.session_replaced {
        return with_identity(
            record,
            false,
            true,
            "该许可已在另一处运行。点击恢复激活后可在本机继续",
            "inactive",
            expires_at,
        );
    }
    let status = record.license_status();
    if status == "revoked" || status == "banned" {
        return with_identity(record, false, false, "许可已失效，请联系卖家", &status, expires_at);
    }
    if record.exp().is_some_and(|exp| now >= exp) {
        return with_identity(record, false, false, "许可已到期", "expired", expires_at);
    }
    if now >= record.rby() {
        return with_identity(
            record,
            false,
            true,
            "离线时间已用完，请联网后点击恢复激活",
            "inactive",
            expires_at,
        );
    }
    if !status.is_empty() && status != "active" {
        return with_identity(record, false, false, "许可已失效，请联系卖家", &status, expires_at);
    }
    json!({
        "activated": true,
        "recoverable": false,
        "message": "",
        "status": "active",
        "tier": "pro",
        "trialActive": false,
        "expiresAt": expires_at.map(|exp| json!(exp)).unwrap_or(Value::Null),
        "identity": identity_of(record)
    })
}

fn with_identity(
    record: &Record,
    activated: bool,
    recoverable: bool,
    message: &str,
    status: &str,
    expires_at: Option<i64>,
) -> Value {
    json!({
        "activated": activated,
        "recoverable": recoverable,
        "message": message,
        "status": status,
        "tier": if activated { "pro" } else { "" },
        "trialActive": false,
        "expiresAt": expires_at.map(|exp| json!(exp)).unwrap_or(Value::Null),
        "identity": identity_of(record)
    })
}

fn identity_of(record: &Record) -> Value {
    let name = {
        let nickname = record.nickname();
        if nickname.is_empty() {
            "Linger".to_string()
        } else {
            nickname
        }
    };
    json!({
        "id": record.lid(),
        "email": "",
        "displayName": name
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer;
    use ed25519_dalek::SigningKey;

    use super::super::client::RawReply;
    use super::super::codec::{b64url_encode, canonical_json, hex_encode};
    use super::super::device::fingerprint;
    use super::super::verify::kid_of;

    struct Script {
        handler: Mutex<Box<dyn FnMut(&str, &[u8], Option<&str>) -> Result<RawReply, String> + Send>>,
    }

    impl LicenseTransport for Script {
        fn post(
            &self,
            url: &str,
            body: &[u8],
            token: Option<&str>,
            _timeout: Duration,
        ) -> Result<RawReply, String> {
            let mut handler = self.handler.lock().unwrap();
            handler(url, body, token)
        }
    }

    struct TestSigner {
        key: SigningKey,
        kid: String,
    }

    impl TestSigner {
        fn new() -> Self {
            let key = SigningKey::from_bytes(&[7u8; 32]);
            let kid = kid_of(&key.verifying_key().to_bytes());
            Self { key, kid }
        }

        fn keys(&self) -> BTreeMap<String, [u8; 32]> {
            let mut keys = BTreeMap::new();
            keys.insert(self.kid.clone(), self.key.verifying_key().to_bytes());
            keys
        }

        fn reply(&self, status: u16, payload: Value) -> RawReply {
            let body = canonical_json(&payload);
            let signature = self.key.sign(&body);
            RawReply {
                status,
                body,
                signature: b64url_encode(&signature.to_bytes()),
                key_id: self.kid.clone(),
            }
        }
    }

    fn temp_dir() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "linger-license-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn device_with(tag: &str) -> Device {
        let mut raw = BTreeMap::new();
        for key in ["smb", "bb", "mg", "vol", "iid"] {
            raw.insert(key.to_string(), format!("{key}-{tag}"));
        }
        fingerprint(&raw)
    }

    fn gate(
        dir: PathBuf,
        handler: impl FnMut(&str, &[u8], Option<&str>) -> Result<RawReply, String> + Send + 'static,
        device: Device,
        signer: &TestSigner,
    ) -> LicenseGate {
        LicenseGate::build(
            dir,
            Arc::new(Script {
                handler: Mutex::new(Box::new(handler)),
            }),
            signer.keys(),
            "https://keyforge.test".to_string(),
            false,
            Some(device),
            Arc::new(|| 1_700_000_000),
            false,
        )
    }

    fn cn_of(body: &[u8]) -> String {
        serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|value| value.get("cn").and_then(|item| item.as_str()).map(str::to_string))
            .unwrap_or_default()
    }

    fn license_payload(device: &Device, extra: Value) -> Value {
        let mut payload = json!({
            "ok": true,
            "lid": "lic-1",
            "product": PRODUCT_ID,
            "did": device.id,
            "nickname": "desk",
            "exp": null,
            "rby": 1_700_000_000 + 3 * 86400,
            "net_grace": 86400,
            "hb_interval": 600,
            "license_status": "active",
            "device_token": "tok-1",
            "kid": "test",
            "iat": 1_700_000_000,
        });
        if let (Some(map), Some(extra)) = (payload.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                map.insert(key.clone(), value.clone());
            }
        }
        payload
    }

    #[test]
    fn an_empty_code_stays_on_the_gate_without_calling_keyforge() {
        let signer = TestSigner::new();
        let gate = gate(
            temp_dir(),
            |_url, _body, _token| panic!("empty code must not hit the network"),
            device_with("a"),
            &signer,
        );
        let status = gate.redeem("  ");
        assert_eq!(status["activated"], false);
        assert_eq!(status["message"], "请输入激活码");
        assert!(status.get("device_token").is_none());
    }

    #[test]
    fn redeem_stores_a_signed_license_and_opens_the_gate() {
        let signer = TestSigner::new();
        let device = device_with("a");
        let device_for_reply = device.clone();
        let signer_for_reply = TestSigner {
            key: signer.key.clone(),
            kid: signer.kid.clone(),
        };
        let dir = temp_dir();
        let gate = gate(
            dir.clone(),
            move |_url, body, token| {
                assert!(token.is_none());
                let mut payload = license_payload(&device_for_reply, json!({}));
                payload["cn"] = json!(cn_of(body));
                payload["kid"] = json!(signer_for_reply.kid);
                Ok(signer_for_reply.reply(200, payload))
            },
            device,
            &signer,
        );
        let status = gate.redeem("LINGER-AAAAA-BBBBB-CCCCC-DDDDD");
        assert_eq!(status["activated"], true);
        assert_eq!(status["recoverable"], false);
        assert_eq!(status["status"], "active");
        assert_eq!(status["tier"], "pro");
        assert_eq!(status["identity"]["id"], "lic-1");
        assert_eq!(status["identity"]["displayName"], "desk");
        assert!(status.get("device_token").is_none());
        let public = std::fs::read_to_string(dir.join("license.json")).unwrap();
        assert!(!public.contains("tok-1"));
        let again = gate.status();
        assert_eq!(again["activated"], true);
    }

    #[test]
    fn a_bad_signature_is_rejected_and_nothing_is_stored() {
        let signer = TestSigner::new();
        let dir = temp_dir();
        let gate = gate(
            dir.clone(),
            |_url, _body, _token| {
                Ok(RawReply {
                    status: 200,
                    body: br#"{"ok":true,"product":"linger"}"#.to_vec(),
                    signature: "aaaa".to_string(),
                    key_id: "c6da4b24".to_string(),
                })
            },
            device_with("a"),
            &signer,
        );
        let status = gate.redeem("LINGER-AAAAA-BBBBB-CCCCC-DDDDD");
        assert_eq!(status["activated"], false);
        assert_eq!(status["message"], "授权服务器响应无法核验，已拒绝");
        assert!(!dir.join("license.secret.json").exists());
    }

    #[test]
    fn activation_policy_switches_access_and_preserves_an_existing_license() {
        let signer = TestSigner::new();
        let device = device_with("policy");
        let reply_device = device.clone();
        let dir = temp_dir();
        let mut gate = gate(
            dir.clone(),
            move |url, body, _| {
                assert!(url.ends_with("/api/v1/activate"));
                let request: Value = serde_json::from_slice(body).unwrap();
                let nonce = request["cn"].clone();
                if request["code"] != "valid" {
                    return Ok(TestSigner::new().reply(400, json!({
                        "ok": false, "error": "invalid_code", "message": "激活码无效", "cn": nonce,
                    })));
                }
                Ok(TestSigner::new().reply(200, license_payload(&reply_device, json!({ "cn": nonce }))))
            },
            device,
            &signer,
        );
        gate.policy = Some(ActivationPolicy::open(&dir));
        let policy = gate.policy.as_ref().unwrap();
        policy.refresh_with(true, || None);
        assert_eq!(gate.status()["status"], "activation_policy_unavailable");
        assert_eq!(gate.access_block(), Some(AccessBlock::PolicyUnavailable));

        policy.refresh_with(true, || Some(false));
        let free = gate.status();
        assert_eq!(free["activated"], true);
        assert_eq!(free["status"], "not_required");
        assert_eq!(free["tier"], "");
        assert_eq!(gate.identity()["accessType"], "local");
        assert_eq!(gate.access_block(), None);
        assert!(!dir.join("license.secret.json").exists());

        policy.refresh_with(true, || Some(true));
        assert_eq!(gate.status()["activated"], false);
        assert_eq!(gate.access_block(), Some(AccessBlock::ActivationRequired));
        assert_eq!(gate.redeem("invalid")["message"], "激活码无效");
        assert_eq!(gate.access_block(), Some(AccessBlock::ActivationRequired));
        assert_eq!(gate.redeem("valid")["activated"], true);
        assert_eq!(gate.access_block(), None);

        policy.refresh_with(true, || Some(false));
        assert_eq!(gate.status()["status"], "not_required");
        assert!(dir.join("license.secret.json").exists());
        policy.refresh_with(true, || Some(true));
        assert_eq!(gate.status()["status"], "active");
        assert_eq!(gate.identity()["accessType"], "license");
        assert_eq!(gate.access_block(), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_license_for_another_product_does_not_open_linger() {
        let signer = TestSigner::new();
        let device = device_with("a");
        let device_for_reply = device.clone();
        let signer_for_reply = TestSigner {
            key: signer.key.clone(),
            kid: signer.kid.clone(),
        };
        let gate = gate(
            temp_dir(),
            move |_url, body, _token| {
                let mut payload = license_payload(&device_for_reply, json!({"product": "cursor-grok-sand"}));
                payload["cn"] = json!(cn_of(body));
                Ok(signer_for_reply.reply(200, payload))
            },
            device,
            &signer,
        );
        let status = gate.redeem("SAND-AAAAA-BBBBB-CCCCC-DDDDD");
        assert_eq!(status["activated"], false);
        assert_eq!(status["message"], "该许可不属于 Linger");
    }

    #[test]
    fn offline_grace_keeps_the_gate_open_when_the_heartbeat_cannot_connect() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let signer = TestSigner::new();
        let device = device_with("a");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_handler = Arc::clone(&calls);
        let device_for_reply = device.clone();
        let signer_for_reply = TestSigner {
            key: SigningKey::from_bytes(&[7u8; 32]),
            kid: signer.kid.clone(),
        };
        let opened = gate(
            temp_dir(),
            move |_url, body, _token| {
                if calls_for_handler.fetch_add(1, Ordering::SeqCst) > 0 {
                    return Err("down".to_string());
                }
                let mut payload = license_payload(&device_for_reply, json!({}));
                payload["cn"] = json!(cn_of(body));
                Ok(signer_for_reply.reply(200, payload))
            },
            device,
            &signer,
        );
        assert_eq!(opened.redeem("LINGER-AAAAA-BBBBB-CCCCC-DDDDD")["activated"], true);
        {
            let mut guard = opened.lock();
            guard.record.as_mut().unwrap().last_ok_at = 1;
            guard.last_attempt = 0;
        }
        let status = opened.status();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(status["activated"], true);
        assert_eq!(status["message"], "");
    }

    #[test]
    fn a_stale_offline_license_asks_for_recovery() {
        let signer = TestSigner::new();
        let opened = activate_once(&signer, device_with("a"));
        {
            let mut guard = opened.lock();
            if let Some(map) = guard.record.as_mut().unwrap().payload.as_object_mut() {
                map.insert("rby".to_string(), json!(1_700_000_000 - 10));
            }
        }
        let status = opened.status();
        assert_eq!(status["activated"], false);
        assert_eq!(status["recoverable"], true);
    }

    #[test]
    fn recover_takes_the_session_back() {
        let signer = TestSigner::new();
        let device = device_with("a");
        let opened = activate_once(&signer, device.clone());
        {
            let mut guard = opened.lock();
            guard.record.as_mut().unwrap().session_replaced = true;
        }
        let blocked = opened.status();
        assert_eq!(blocked["activated"], false);
        assert_eq!(blocked["recoverable"], true);

        let signer_for_reply = TestSigner {
            key: signer.key.clone(),
            kid: signer.kid.clone(),
        };
        let device_for_reply = device;
        let replacement = LicenseGate::build(
            opened.dir.clone(),
            Arc::new(Script {
                handler: Mutex::new(Box::new(move |_url, body, token| {
                    assert_eq!(token, Some("tok-1"));
                    let parsed: Value = serde_json::from_slice(body).unwrap();
                    assert_eq!(parsed["takeover"], true);
                    let mut payload = license_payload(&device_for_reply, json!({}));
                    payload["cn"] = json!(cn_of(body));
                    Ok(signer_for_reply.reply(200, payload))
                })),
            }),
            signer.keys(),
            "https://keyforge.test".to_string(),
            false,
            opened.fixed_device.clone(),
            Arc::new(|| 1_700_000_000),
            false,
        );
        // 用已经落盘、并标着「另一处运行」的许可。
        {
            let mut guard = opened.lock();
            let record = guard.record.as_mut().unwrap();
            record.session_replaced = true;
            opened.store.save(record).unwrap();
        }
        let status = replacement.recover();
        assert_eq!(status["activated"], true, "{status}");
    }

    #[test]
    fn a_revoked_token_clears_the_local_license() {
        let signer = TestSigner::new();
        let opened = activate_once(&signer, device_with("a"));
        {
            let mut guard = opened.lock();
            let record = guard.record.as_mut().unwrap();
            record.last_ok_at = 1;
            opened.store.save(record).unwrap();
        }
        let signer_for_reply = TestSigner {
            key: signer.key.clone(),
            kid: signer.kid.clone(),
        };
        let checked = LicenseGate::build(
            opened.dir.clone(),
            Arc::new(Script {
                handler: Mutex::new(Box::new(move |_url, body, _token| {
                    let mut payload = json!({
                        "ok": false,
                        "error": "bad_device_token",
                        "message": "设备令牌无效，请重新激活",
                    });
                    payload["cn"] = json!(cn_of(body));
                    payload["kid"] = json!(signer_for_reply.kid);
                    payload["iat"] = json!(1_700_000_000);
                    Ok(signer_for_reply.reply(401, payload))
                })),
            }),
            signer.keys(),
            "https://keyforge.test".to_string(),
            false,
            opened.fixed_device.clone(),
            Arc::new(|| 1_700_000_000),
            false,
        );
        let status = checked.status();
        assert_eq!(status["activated"], false);
        assert_eq!(status["message"], "请输入激活码");
        assert!(checked.lock().record.is_none());
    }

    #[test]
    fn a_copied_license_does_not_open_on_another_machine() {
        let signer = TestSigner::new();
        let opened = activate_once(&signer, device_with("a"));
        let other = LicenseGate::build(
            opened.dir.clone(),
            Arc::new(Script {
                handler: Mutex::new(Box::new(|_url, _body, _token| {
                    panic!("a mismatched machine must not heartbeat");
                })),
            }),
            signer.keys(),
            "https://keyforge.test".to_string(),
            false,
            Some(device_with("b")),
            Arc::new(|| 1_700_000_000),
            false,
        );
        let status = other.status();
        assert_eq!(status["activated"], false);
        assert_eq!(
            status["message"],
            "本机保存的许可来自另一台电脑，请重新输入激活码"
        );
    }

    fn activate_once(signer: &TestSigner, device: Device) -> LicenseGate {
        let device_for_reply = device.clone();
        let signer_for_reply = TestSigner {
            key: signer.key.clone(),
            kid: signer.kid.clone(),
        };
        let gate = gate(
            temp_dir(),
            move |_url, body, _token| {
                let mut payload = license_payload(&device_for_reply, json!({}));
                payload["cn"] = json!(cn_of(body));
                Ok(signer_for_reply.reply(200, payload))
            },
            device,
            signer,
        );
        let status = gate.redeem("LINGER-AAAAA-BBBBB-CCCCC-DDDDD");
        assert_eq!(status["activated"], true, "{status}");
        gate
    }

    #[test]
    fn public_key_helper_is_stable() {
        assert_eq!(hex_encode(&[0, 15, 255]), "000fff");
    }

    #[test]
    fn a_failed_save_leaves_the_previous_license_loadable() {
        let signer = TestSigner::new();
        let opened = activate_once(&signer, device_with("a"));
        let secret = opened.dir.join("license.secret.json");
        let before = std::fs::read(&secret).unwrap();
        let mut record = opened.lock().record.clone().unwrap();
        record.seen_wall += 120;
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                super::super::store::testing_fail_replace(false);
            }
        }
        let _reset = Reset;
        super::super::store::testing_fail_replace(true);
        let error = opened.store.save(&record);
        assert!(error.is_err(), "{error:?}");
        assert_eq!(std::fs::read(&secret).unwrap(), before);
        let reloaded = LicenseGate::build(
            opened.dir.clone(),
            Arc::new(Script {
                handler: Mutex::new(Box::new(|_url, _body, _token| {
                    panic!("loading the kept license must not heartbeat");
                })),
            }),
            signer.keys(),
            "https://keyforge.test".to_string(),
            false,
            opened.fixed_device.clone(),
            Arc::new(|| 1_700_000_000),
            false,
        );
        assert_eq!(reloaded.status()["activated"], true);
    }

    #[test]
    fn a_crash_between_renames_still_loads_the_backup() {
        let signer = TestSigner::new();
        let opened = activate_once(&signer, device_with("a"));
        let secret = opened.dir.join("license.secret.json");
        let bak = secret.with_extension("bak");
        std::fs::rename(&secret, &bak).unwrap();
        assert!(!secret.exists());
        let reloaded = LicenseGate::build(
            opened.dir.clone(),
            Arc::new(Script {
                handler: Mutex::new(Box::new(|_url, _body, _token| {
                    panic!("the backup license must not heartbeat");
                })),
            }),
            signer.keys(),
            "https://keyforge.test".to_string(),
            false,
            opened.fixed_device.clone(),
            Arc::new(|| 1_700_000_000),
            false,
        );
        assert_eq!(reloaded.status()["activated"], true, "{}", reloaded.status());
    }

    #[test]
    fn a_copied_license_with_too_few_comparable_parts_is_not_activated() {
        let signer = TestSigner::new();
        let opened = activate_once(&signer, device_with("old"));
        {
            let mut guard = opened.lock();
            let record = guard.record.as_mut().unwrap();
            record.local_parts.retain(|key, _| key == "smb" || key == "mg");
            assert!(
                record.local_parts.len() >= 2,
                "the stored license still has two fingerprint fields"
            );
            opened.store.save(record).unwrap();
        }
        let mut raw = BTreeMap::new();
        raw.insert("iid".to_string(), "brand-new-install".to_string());
        let sparse = fingerprint(&raw);
        assert_ne!(sparse.id, device_with("old").id);
        assert!(sparse.parts.len() < 2);
        let copied = LicenseGate::build(
            opened.dir.clone(),
            Arc::new(Script {
                handler: Mutex::new(Box::new(|_url, _body, _token| {
                    panic!("a machine that cannot match the stored fingerprint must not heartbeat");
                })),
            }),
            signer.keys(),
            "https://keyforge.test".to_string(),
            false,
            Some(sparse),
            Arc::new(|| 1_700_000_000),
            false,
        );
        let status = copied.status();
        assert_eq!(status["activated"], false);
        assert_eq!(
            status["message"],
            "本机保存的许可来自另一台电脑，请重新输入激活码"
        );
    }

    #[test]
    fn a_license_without_stored_parts_still_opens() {
        let signer = TestSigner::new();
        let opened = activate_once(&signer, device_with("old"));
        {
            let mut guard = opened.lock();
            let record = guard.record.as_mut().unwrap();
            record.local_parts.clear();
            opened.store.save(record).unwrap();
        }
        let mut raw = BTreeMap::new();
        raw.insert("iid".to_string(), "brand-new-install".to_string());
        let sparse = fingerprint(&raw);
        let other = LicenseGate::build(
            opened.dir.clone(),
            Arc::new(Script {
                handler: Mutex::new(Box::new(|_url, _body, _token| {
                    panic!("an old license with no fingerprint must not need a heartbeat to stay open");
                })),
            }),
            signer.keys(),
            "https://keyforge.test".to_string(),
            false,
            Some(sparse),
            Arc::new(|| 1_700_000_000),
            false,
        );
        assert_eq!(other.status()["activated"], true);
    }
}
