//! Account metadata and compare-and-swap writes shared by the native clients.
use super::{
    append_unbind_note, attach_bound_counts, current, read_registry,
    registry_save_error_after_unbind, reorder_backups, repository_lock,
    unbind_bound_sessions_for_remove, write_registry, BoundCounts, Client, INVALID_ORDER,
    MAX_ACCOUNTS, STALE,
};
use crate::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) const SESSION_ACCOUNT: &str = "managedClientAccountId";
pub(crate) const SESSION_CWD: &str = "managedClientAccountWorkspace";
const NO_BACKUP: &str = "额度已用完，暂无已确认可用的备用账号";

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Identity {
    pub(crate) key: String,
    pub(crate) label: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Profile {
    pub(crate) id: String,
    pub(crate) directory: Option<PathBuf>,
    pub(crate) identity: Identity,
}

pub(crate) struct Adapter {
    pub(crate) register: fn(&Store, Option<&str>) -> Result<(Option<PathBuf>, Identity), String>,
    pub(crate) observe: fn(&Store, &Profile) -> Result<Identity, String>,
    pub(crate) registration_label: &'static str,
    pub(crate) login: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct QuotaQuery<'a> {
    pub(crate) workspace: &'a str,
    pub(crate) model: &'a str,
    pub(crate) deadline: Instant,
    pub(crate) rejected: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct QuotaWindow {
    pub(crate) available: bool,
    pub(crate) resets_at: i64,
}

impl QuotaWindow {
    fn is_current(self) -> bool {
        self.resets_at > crate::store::now_ms() / 1000
    }
}

type QuotaProbe = fn(&Profile, QuotaQuery<'_>) -> Option<QuotaWindow>;

fn quota_probe(client: Client) -> Option<QuotaProbe> {
    match client {
        Client::Grok => Some(super::grok::quota),
        Client::Kiro => Some(super::kiro::quota),
        Client::Antigravity => Some(super::antigravity::quota),
        _ => None,
    }
}

type DisplayQuotaKey = (PathBuf, &'static str, String, String, Option<PathBuf>);

fn display_quota_key(root: &Path, client: Client, profile: &Profile) -> DisplayQuotaKey {
    (root.to_owned(), client.id(), profile.id.clone(), profile.identity.key.clone(), profile.directory.clone())
}

fn display_quota_cache() -> &'static std::sync::Mutex<std::collections::HashMap<DisplayQuotaKey, Value>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<DisplayQuotaKey, Value>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn display_quota_supported(client: Client) -> bool {
    matches!(client, Client::Antigravity | Client::Grok | Client::Cursor)
}

fn display_quota(root: &Path, client: Client, state: &Registry, view: &mut Value) {
    if !display_quota_supported(client) { return; }
    view["accountQuotaSupported"] = json!(true);
    let cache = display_quota_cache().lock().unwrap_or_else(|error| error.into_inner());
    if let Some(rows) = view["accounts"].as_array_mut() {
        for row in rows {
            if let Some(profile) = state.accounts.iter().find(|profile| row["id"] == profile.id) {
                row["quota"] = cache.get(&display_quota_key(root, client, profile)).cloned()
                    .unwrap_or_else(|| json!({"status":"unknown"}));
            }
        }
    }
}

fn refresh_display_quota<G>(root: &Path, client: Client, state: &Registry, id: &str,
    check: &impl Fn() -> Result<G, String>) -> Result<(), String> {
    static PROBE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _probe = PROBE.try_lock().map_err(|_| "已有账号额度查询正在进行，请稍后再试")?;
    let profile = state.profile(id)?;
    let key = display_quota_key(root, client, profile);
    check()?;
    let quota = match client {
        Client::Grok => super::grok::display_quota(profile),
        Client::Antigravity => super::antigravity::display_quota(profile),
        Client::Cursor => super::cursor::display_quota(profile),
        _ => return Err("当前客户端未接入逐账号额度查询".into()),
    };
    let result = quota.unwrap_or_else(|reason| json!({"checkedAt":crate::store::now_ms(),"status":"unavailable","reason":reason}));
    let _authorization = check()?;
    let latest: Registry = read_registry(root, client)?;
    if latest.revision != state.revision || !latest.accounts.iter().any(|profile| display_quota_key(root, client, profile) == key) {
        return Err(STALE.into());
    }
    let mut cache = display_quota_cache().lock().unwrap_or_else(|error| error.into_inner());
    cache.retain(|entry, _| entry.0 != root || entry.1 != client.id() || latest.accounts.iter().any(|profile| display_quota_key(root, client, profile) == *entry));
    cache.insert(key, result);
    Ok(())
}

pub(crate) fn observed_quota(windows: Vec<Value>) -> Result<Value, String> {
    if windows.is_empty() { return Err("客户端未返回可核验的额度余量，请在官方 Usage 页面查看".into()); }
    Ok(json!({"status":"observed","checkedAt":crate::store::now_ms(),"windows":windows}))
}

pub(crate) fn quota_window(label: &str, used: &Value, reset: Option<i64>, duration: Option<i64>) -> Option<Value> {
    let percent = used.as_f64().filter(|value| value.is_finite() && (0.0..=100.0).contains(value))?;
    Some(json!({"label":label,"remainingPercent":100.0-percent,
        "resetsAt":reset.filter(|value| *value > 0),"durationSeconds":duration.filter(|value| *value > 0)}))
}

fn adapter(client: Client) -> Option<&'static Adapter> {
    match client {
        Client::Grok => Some(&super::grok::ADAPTER),
        Client::Kiro => Some(&super::kiro::ADAPTER),
        Client::Cursor => Some(&super::cursor::ADAPTER),
        Client::Antigravity => Some(&super::antigravity::ADAPTER),
        Client::GrokBot => Some(&super::grok_bot::ADAPTER),
        _ => None,
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registry {
    revision: u64,
    active_id: Option<String>,
    accounts: Vec<Profile>,
    note: String,
    #[serde(default)]
    automatic: bool,
    #[serde(default)]
    retry_at: Option<i64>,
    #[serde(default, skip_serializing_if = "current::Ignored::is_empty")]
    ignored_current: current::Ignored,
}

impl current::Registry for Registry {
    type Profile = Profile;

    fn revision(&self) -> u64 { self.revision }
    fn automatic(&self) -> bool { self.automatic }
    fn ignored(&self) -> &current::Ignored { &self.ignored_current }
    fn len(&self) -> usize { self.accounts.len() }

    fn insert_current(&mut self, profile: Profile, digest: &str) -> Result<String, String> {
        self.revision = current::next_revision(self.revision)?;
        self.ignored_current.remove(digest);
        let id = profile.id.clone();
        self.accounts.push(profile);
        Ok(id)
    }
}

fn new_profile(directory: Option<PathBuf>, identity: Identity) -> Result<Profile, String> {
    if identity.key.trim().is_empty() || identity.label.trim().is_empty() {
        return Err("客户端未返回可核验的登录身份".into());
    }
    Ok(Profile { id: crate::store::gen_id("managed-profile-"), directory, identity })
}

fn observe_current(state: &Registry, client: Client) -> Result<current::Observed<Profile>, String> {
    let (directory, identity, source) = match client {
        Client::Cursor => {
            // Grok Build TUI is the native Grok CLI in unified installations.
            // Its status is not an old Cursor bridge account or a saved route.
            return grok_visible_current(true, super::grok::current_login_observation);
        }
        Client::Antigravity => {
            let (port, identity) = super::antigravity::current_identity()?;
            (None, identity, json!(port))
        }
        Client::GrokBot => {
            let identity = crate::platforms::grok_bot::observe_current_account_silently()?;
            (None, identity, Value::Null)
        }
        Client::Grok | Client::Kiro => {
            let (directory, identity) = if client == Client::Grok {
                if super::grok::prefer_native_observation() {
                    return grok_visible_current(false, super::grok::current_login_observation);
                }
                match super::grok::current_identity() {
                    Ok(identity) => identity,
                    Err(_) => return grok_visible_current(false, super::grok::current_login_observation),
                }
            } else {
                super::kiro::current_identity()?
            };
            let source = serde_json::to_value(&directory).map_err(|_| "配置目录无法保存")?;
            (Some(directory), identity, source)
        }
        _ => return Err("此客户端暂不支持账号检测".into()),
    };
    observed_profile(state, client, directory, identity, source)
}

// Read-only native current-login usage, distinct from desktop discovery and
// registration. The caller cannot choose a profile, account, or configuration.
// The paired authorization must be valid both before and after the slow probe.
fn read_current_grok_quota<G>(
    root: &Path,
    client: Client,
    request: &Value,
    check: &impl Fn() -> Result<G, String>,
    observe: impl FnOnce(bool) -> Result<crate::platforms::grok::NativeLoginObservation, String>,
) -> Result<Value, String> {
    if !matches!(client, Client::Grok | Client::Cursor) || request["action"] != "readCurrentQuota"
        || request["clientId"] != client.id() || request.as_object().is_none_or(|fields|
        fields.keys().any(|key| !matches!(key.as_str(), "action" | "clientId" | "revision"))) {
        return Err("无效的当前登录额度请求".into());
    }
    check()?;
    let state: Registry = read_registry(root, client)?;
    let revision = state.revision;
    if request["revision"].as_u64() != Some(revision) { return Err(STALE.into()); }
    let result = observe(client == Client::Cursor);
    let _authorization = check()?;
    if read_registry::<Registry>(root, client)?.revision != revision { return Err(STALE.into()); }
    match result {
        Ok(observation) => Ok(json!({"clientId":client.id(),"status":"observedOnly","label":observation.label,
            "message":"已核验电脑原生登录；Grok CLI 与 Grok Build 共享周额度，只读展示",
            "currentQuota":observation.quota,"revision":revision})),
        Err(message) => Ok(json!({"clientId":client.id(),"status":"unavailable","message":message,"revision":revision})),
    }
}

fn grok_visible_current(build: bool, observe: impl FnOnce(bool) -> Result<crate::platforms::grok::NativeLoginObservation, String>) -> Result<current::Observed<Profile>, String> {
    let observation = observe(build)?;
    let message = if build {
        "已核验本机 Grok Build TUI 登录，与 Grok CLI 共用原生登录；当前额度仅展示，不是独立 Build 额度"
    } else {
        "已核验 Grok CLI 原生登录；ACP 未返回完整账号身份，当前额度仅展示，不登记为可切换账号"
    };
    Ok(current::Observed::VisibleQuota { label: observation.label, message: message.into(), quota: observation.quota })
}

fn observed_profile(state: &Registry, client: Client, directory: Option<PathBuf>, identity: Identity, source: Value) -> Result<current::Observed<Profile>, String> {
    let profile = new_profile(directory, identity)?;
    if let Some(existing) = state.accounts.iter().find(|p| p.identity.key == profile.identity.key) {
        return Ok(current::Observed::Registered {
            id: existing.id.clone(), label: profile.identity.label.clone(),
        });
    }
    // Antigravity without an explicit directory refers to the same default
    // instance; switching its login must not silently repurpose a saved route.
    let same_location = profile.directory.is_some() || client == Client::Antigravity;
    if same_location && state.accounts.iter().any(|p| p.directory == profile.directory) {
        return Ok(current::Observed::Visible {
            label: profile.identity.label, message: current::DIRECTORY_CHANGED.into(),
        });
    }
    Ok(current::Observed::Candidate {
        digest: current::identity_digest(client, &profile.identity.key),
        source,
        label: profile.identity.label.clone(),
        profile,
    })
}

impl Registry {
    fn view(&self, client: Client, adapter: Option<&Adapter>) -> Value {
        let accounts = self
            .accounts
            .iter()
            .map(|profile| {
                let label = if client == Client::Cursor {
                    format!("{} · 旧 Cursor", profile.identity.label)
                } else { profile.identity.label.clone() };
                json!({"id":profile.id,"label":label})
            })
            .collect::<Vec<_>>();
        let supports_quota = quota_probe(client).is_some();
        let retry_at = self
            .retry_at
            .filter(|reset| *reset > crate::store::now_ms() / 1000);
        let exhausted = retry_at.is_some();
        json!({
            "clientId":client.id(),"revision":self.revision,"activeId":self.active_id,
            "accounts":accounts,"note":self.display_note(retry_at),
            "automatic": supports_quota && self.automatic, "retryAt":retry_at,"exhausted":exhausted,
            "registrationLabel":adapter.map(|adapter| adapter.registration_label),
            "registrationAction":match client {
                Client::Cursor => Some("登记已登录的旧 Cursor 兼容窗口（不代表 Grok Build 登录）"),
                Client::Antigravity => Some("登记已登录的 Antigravity 实例"),
                Client::GrokBot => Some("登记 Grok Bot 当前登录账号"),
                _ => None,
            },
            "registrationInput":client != Client::GrokBot,
            "currentQuotaSupported": matches!(client, Client::Grok | Client::Cursor),
            "capabilities":{
                "manual":adapter.is_some(),"register":adapter.is_some(),
                "login":adapter.is_some_and(|adapter| adapter.login),"remove":adapter.is_some(),
                "automatic":supports_quota,"reorder":supports_quota,
            },
        })
    }

    fn display_note(&self, retry_at: Option<i64>) -> String {
        if let Some(reset) = retry_at {
            let minutes = (reset.saturating_sub(crate::store::now_ms() / 1000) + 59) / 60;
            return format!("{NO_BACKUP}。预计 {minutes} 分钟后恢复");
        }
        if self.note == NO_BACKUP {
            return String::new();
        }
        self.note.clone()
    }

    fn profile(&self, id: &str) -> Result<&Profile, String> {
        self.accounts
            .iter()
            .find(|profile| profile.id == id)
            .ok_or_else(|| "找不到目标账号".into())
    }

    fn select(&mut self, client: Client, id: &str) -> Result<(), String> {
        self.note = format!(
            "新建 {} 会话将使用 {}",
            client.label(),
            self.profile(id)?.identity.label
        );
        self.active_id = Some(id.to_owned());
        self.retry_at = None;
        Ok(())
    }

    fn save(&mut self, root: &std::path::Path, client: Client) -> Result<(), String> {
        self.revision = self.revision.checked_add(1).ok_or("账号列表版本超出上限")?;
        write_registry(root, client, self)?;
        crate::bridge::request_state_push();
        Ok(())
    }

    fn register(&mut self, client: Client, directory: Option<PathBuf>, identity: Identity) -> Result<bool, String> {
        let candidate = new_profile(directory, identity)?;
        let digest = current::identity_digest(client, &candidate.identity.key);
        if let Some(existing) = self.accounts.iter().find(|profile| {
            profile.identity.key == candidate.identity.key
                || (candidate.directory.is_some() && profile.directory == candidate.directory)
        }) {
            if existing.directory == candidate.directory && existing.identity.key == candidate.identity.key {
                self.note = "此客户端账号已登记".into();
                return Ok(self.ignored_current.remove(&digest));
            }
            return Err("此账号或配置目录已登记，请重新核对登录身份".into());
        }
        if self.accounts.len() >= MAX_ACCOUNTS {
            return Err("已达到账号数量上限".into());
        }
        self.ignored_current.remove(&digest);
        self.accounts.push(candidate);
        self.note = "已登记客户端账号".into();
        Ok(true)
    }
}

pub(crate) fn active_profile(store: &Store, client: Client) -> Result<Option<Profile>, String> {
    let state: Registry = read_registry(store.dir(), client)?;
    state
        .active_id
        .as_deref()
        .map(|id| state.profile(id).cloned())
        .transpose()
}

pub(crate) fn profile_for_creation(
    store: &Store,
    client: Client,
    workspace: &str,
    model: &str,
) -> Result<Option<Profile>, String> {
    // A workflow reserves all steps before creating the run. Do not probe
    // or change the global route for a future step during that reservation.
    if crate::workflows::runtime::creating_step_session() {
        return active_profile(store, client);
    }
    route_quota(store, client, workspace, model, None)
}

/// A rejected turn remains owned by its original runtime and history. A
/// verified quota change only selects the default for later creations.
pub(crate) fn after_quota_rejection(
    store: &Store,
    client: Client,
    profile: &Profile,
    workspace: &str,
    model: &str,
) -> Result<(), String> {
    route_quota(store, client, workspace, model, Some(profile.id.as_str())).map(|_| ())
}

fn route_quota(
    store: &Store,
    client: Client,
    workspace: &str,
    model: &str,
    rejected_id: Option<&str>,
) -> Result<Option<Profile>, String> {
    let root = store.dir();
    let mut state: Registry = read_registry(root, client)?;
    let Some(id) = state.active_id.as_deref() else {
        return Ok(None);
    };
    let active = state.profile(id)?.clone();
    let Some(probe) = quota_probe(client).filter(|_| state.automatic) else {
        return Ok(Some(active));
    };
    if rejected_id.is_some_and(|id| id != active.id) {
        return Ok(Some(active));
    }
    let query = QuotaQuery {
        workspace,
        model,
        deadline: Instant::now() + Duration::from_secs(35),
        rejected: rejected_id.is_some(),
    };
    let Some(reading) = probe(&active, query).filter(|window| window.is_current()) else {
        return Ok(Some(active));
    };
    if reading.available && state.retry_at.is_none() {
        return Ok(Some(active));
    }
    let backup = if reading.available {
        None
    } else {
        state
            .accounts
            .iter()
            .filter(|profile| profile.id != active.id)
            .take_while(|_| Instant::now() < query.deadline && reading.is_current())
            .find_map(|profile| {
                let window = probe(
                    profile,
                    QuotaQuery {
                        rejected: false,
                        ..query
                    },
                )?;
                (window.available && window.is_current()).then(|| (profile.clone(), window))
            })
    };
    let _lock = repository_lock(root, client)?;
    if read_registry::<Registry>(root, client)?.revision != state.revision {
        return Err(STALE.into());
    }
    if !reading.is_current() {
        return Ok(Some(active));
    }
    if let Some((profile, _)) = backup.filter(|(_, window)| window.is_current()) {
        state.select(client, &profile.id)?;
        state.note = format!("额度已用完，后续新会话将使用 {}", profile.identity.label);
        state.save(root, client)?;
        return Ok(Some(profile));
    }
    if reading.available {
        state.note = "当前账号额度已恢复".into();
        state.retry_at = None;
        state.save(root, client)?;
        return Ok(Some(active));
    }
    if state.retry_at != Some(reading.resets_at) {
        state.retry_at = Some(reading.resets_at);
        state.note = NO_BACKUP.into();
        state.save(root, client)?;
    }
    Err(state.display_note(state.retry_at))
}

pub(crate) enum WorkflowQuotaCheck {
    Recovered,
    SwitchTo {
        profile: Profile,
        exhausted_id: String,
    },
    AllExhausted {
        reset_at_ms: Option<i64>,
        exhausted_id: Option<String>,
    },
    Unavailable {
        reason: String,
    },
    NoManagedAccounts,
    AccountMissing,
}

pub(crate) fn probe_workflow_quota(
    store: &Store,
    client: Client,
    current_profile_id: Option<&str>,
    workspace: &str,
    model: &str,
    candidates: &mut crate::workflows::types::QuotaCandidates,
    deadline: Instant,
) -> WorkflowQuotaCheck {
    let state: Registry = match read_registry(store.dir(), client) {
        Ok(state) => state,
        Err(reason) => return WorkflowQuotaCheck::Unavailable { reason },
    };
    let active = match current_profile_id {
        Some(id) => match state.accounts.iter().find(|p| p.id == id) {
            Some(profile) => profile,
            None => return WorkflowQuotaCheck::AccountMissing,
        },
        None => return WorkflowQuotaCheck::NoManagedAccounts,
    };
    let Some(probe) = quota_probe(client) else {
        return WorkflowQuotaCheck::Unavailable {
            reason: "quota_probe_unsupported".into(),
        };
    };
    let query = QuotaQuery {
        workspace,
        model,
        deadline: deadline.min(Instant::now() + Duration::from_secs(12)),
        rejected: true,
    };
    let active_reading = probe(active, query).filter(|window| window.is_current());
    if let Some(window) = &active_reading {
        if window.available {
            return WorkflowQuotaCheck::Recovered;
        }
    }
    candidates.source_reset_ms = active_reading
        .as_ref()
        .filter(|w| !w.available)
        .map(|w| w.resets_at.saturating_mul(1000));
    let mut earliest_reset = candidates.source_reset_ms;
    for candidate in &state.accounts {
        if Instant::now() >= deadline {
            break;
        }
        if candidate.id == active.id {
            continue;
        }
        let cand_query = QuotaQuery {
            workspace,
            model,
            deadline: deadline.min(Instant::now() + Duration::from_secs(12)),
            rejected: false,
        };
        let Some(window) = probe(candidate, cand_query).filter(|window| window.is_current()) else {
            continue;
        };
        if window.available && !candidates.excluded.iter().any(|id| id == &candidate.id) {
            return WorkflowQuotaCheck::SwitchTo {
                profile: candidate.clone(),
                exhausted_id: active.id.clone(),
            };
        }
        if !window.available {
            let ms = window.resets_at.saturating_mul(1000);
            earliest_reset = Some(earliest_reset.map_or(ms, |old| old.min(ms)));
        }
    }
    if active_reading.is_some() || earliest_reset.is_some() {
        WorkflowQuotaCheck::AllExhausted {
            reset_at_ms: earliest_reset,
            exhausted_id: Some(active.id.clone()),
        }
    } else {
        WorkflowQuotaCheck::Unavailable {
            reason: "quota_probe_unavailable".into(),
        }
    }
}

pub(crate) fn session_profile(
    store: &Store,
    client: Client,
    session: &str,
) -> Result<Option<Profile>, String> {
    let id = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|row| row.id == session)
            .and_then(|row| row.extra.get(SESSION_ACCOUNT))
            .cloned()
    });
    id.as_ref()
        .map(|id| {
            let id = id
                .as_str()
                .filter(|value| !value.is_empty())
                .ok_or("会话账号绑定损坏")?;
            read_registry::<Registry>(store.dir(), client)?
                .profile(id)
                .cloned()
        })
        .transpose()
}

pub(crate) fn verify_identity(
    client: Client,
    profile: &Profile,
    observed: Identity,
) -> Result<(), String> {
    if observed.key == profile.identity.key {
        return Ok(());
    }
    Err(format!("{} 执行进程身份与目标账号不一致", client.label()))
}

pub(crate) fn profile_directory(
    path: Option<&str>,
    variable: &str,
    default: &str,
) -> Result<PathBuf, String> {
    let path = path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os(variable)
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| std::env::home_dir().map(|home| home.join(default)))
        .ok_or("找不到配置目录")?;
    if !path.is_absolute() || !path.is_dir() {
        return Err("请选择已登录的配置目录".into());
    }
    dunce::canonicalize(path).map_err(|_| "无法打开配置目录".into())
}

pub(crate) fn with_binding<T>(
    store: &Store,
    client: Client,
    profile: &Profile,
    bind: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _lock = repository_lock(store.dir(), client)?;
    let state: Registry = read_registry(store.dir(), client)?;
    let current = state.profile(&profile.id)?;
    if current.identity.key != profile.identity.key || current.directory != profile.directory {
        return Err("会话账号配置已变化，请重新选择".into());
    }
    bind()
}

pub(crate) fn bind_session<T>(
    store: &Store,
    client: Client,
    profile: &Profile,
    id: &str,
    seed: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    with_binding(store, client, profile, || {
        let result = seed()?;
        store
            .mutate_sessions(|data| {
                let row = data
                    .sessions
                    .iter_mut()
                    .find(|row| row.id == id)
                    .ok_or("会话记录缺失")?;
                let binding = row
                    .extra
                    .entry(SESSION_ACCOUNT)
                    .or_insert_with(|| json!(profile.id));
                if *binding != profile.id {
                    return Err("会话已绑定其他账号");
                }
                Ok(())
            })?
            .map_err(str::to_owned)?;
        Ok(result)
    })
}

fn session_client_hint(session: &crate::store::Session) -> Option<Client> {
    if crate::platforms::is_grok_bot_id(&session.id) {
        return Some(Client::GrokBot);
    }
    if crate::platforms::is_grok_id(&session.id) {
        return Some(Client::Grok);
    }
    if crate::platforms::is_kiro_id(&session.id) {
        return Some(Client::Kiro);
    }
    if crate::platforms::is_antigravity_id(&session.id) {
        return Some(Client::Antigravity);
    }
    if crate::platforms::is_chatgpt_id(&session.id) {
        return Some(Client::Codex);
    }
    if crate::platforms::is_claude_id(&session.id) {
        return Some(Client::Claude);
    }
    if crate::cursor_identity::looks_like_composer_id(&session.id) {
        return Some(Client::Cursor);
    }
    match session.extra.get("platform").and_then(Value::as_str) {
        Some("grok-bot") => Some(Client::GrokBot),
        Some("grok") => Some(Client::Grok),
        Some("kiro") => Some(Client::Kiro),
        Some("antigravity") => Some(Client::Antigravity),
        Some("cursor") => Some(Client::Cursor),
        Some("chatgpt") => Some(Client::Codex),
        Some("claude") => Some(Client::Claude),
        _ => None,
    }
}

fn managed_bound_id(session: &crate::store::Session, client: Client) -> Option<&str> {
    let id = session.extra.get(SESSION_ACCOUNT).and_then(Value::as_str)?;
    session_client_hint(session)
        .is_none_or(|hint| hint == client)
        .then_some(id)
}

pub(super) fn handle<G>(
    store: &Store,
    client: Client,
    request: &Value,
    desktop: bool,
    check: &impl Fn() -> Result<G, String>,
    is_running: &impl Fn(&str) -> bool,
) -> Result<Value, String> {
    handle_with(store, client, request, desktop, check, is_running, adapter(client))
}

// A verified native switch and a durable registry write are separate effects.
fn select_grok_bot_with(
    state: &mut Registry,
    id: &str,
    observe: impl FnOnce(&Profile) -> Result<Identity, String>,
    save: impl FnOnce(&mut Registry) -> Result<(), String>,
    read_back: impl FnOnce() -> Result<Registry, String>,
) -> Result<(), String> {
    let profile = state.profile(id)?.clone();
    let next_revision = current::next_revision(state.revision)?;
    state.select(Client::GrokBot, id)?;
    verify_identity(Client::GrokBot, &profile, observe(&profile)?)?;
    // Do not switch back blindly: the write can fail after replacing the file,
    // and the native app could already be using the verified target account.
    save(state).map_err(|error| {
        let recorded = match read_back() {
            Ok(latest) if latest.revision == next_revision && latest.active_id.as_deref() == Some(id) =>
                "已读回新的默认账号，但写入持久性未确认",
            Ok(latest) if latest.revision < next_revision && latest.active_id.as_deref() != Some(id) =>
                "已登记的默认账号仍未更新",
            _ => "无法确认已登记的默认账号",
        };
        format!("Grok Bot 原生端已确认切换，但账号记录保存失败：{recorded}。请刷新并重新检测后再操作。{error}")
    })
}

fn handle_with<G>(
    store: &Store,
    client: Client,
    request: &Value,
    desktop: bool,
    check: &impl Fn() -> Result<G, String>,
    is_running: &impl Fn(&str) -> bool,
    adapter: Option<&Adapter>,
) -> Result<Value, String> {
    let root = store.dir();
    if request["action"] == "readCurrentQuota" {
        return read_current_grok_quota(root, client, request, check, super::grok::current_quota_observation);
    }
    if current::is_action(request) {
        return current::handle(root, client, request, desktop, check, || read_registry(root, client), |state| {
            observe_current(state, client)
        });
    }
    check()?;
    if !desktop && request.get("path").is_some() {
        return Err("请在电脑上登记登录配置".into());
    }
    let mut state: Registry = read_registry(root, client)?;
    let action = request["action"].as_str().ok_or("缺少账号操作")?;
    if action == "list" {
        let mut view = state.view(client, adapter);
        display_quota(root, client, &state, &mut view);
        attach_bound_counts(&mut view, store, |session| managed_bound_id(session, client));
        let _authorization = check()?;
        return Ok(view);
    }
    if request["revision"].as_u64() != Some(state.revision) {
        return Err(STALE.into());
    }
    let id = request["id"].as_str().unwrap_or_default();
    if action == "refreshQuota" && display_quota_supported(client) {
        refresh_display_quota(root, client, &state, id, check)?;
        let latest: Registry = read_registry(root, client)?;
        if latest.revision != state.revision { return Err(STALE.into()); }
        let mut view = latest.view(client, adapter);
        display_quota(root, client, &latest, &mut view);
        attach_bound_counts(&mut view, store, |session| managed_bound_id(session, client));
        let _authorization = check()?;
        return Ok(view);
    }
    let unavailable = || format!("{} 尚无可核验的账号操作", client.label());
    if client == Client::GrokBot && action == "select" {
        let adapter = adapter.ok_or_else(unavailable)?;
        // Selecting a Bot account changes the running app. Check pairing and
        // revision under the send lock before asking the native menu to switch.
        return crate::platforms::grok_bot::with_account_control(|| {
            let _authorization = check()?;
            let _lock = repository_lock(root, client)?;
            let mut current: Registry = read_registry(root, client)?;
            if current.revision != state.revision {
                return Err(STALE.into());
            }
            select_grok_bot_with(
                &mut current,
                id,
                |profile| (adapter.observe)(store, profile),
                |state| state.save(root, client),
                || read_registry(root, client),
            )?;
            let mut view = current.view(client, Some(adapter));
            attach_bound_counts(&mut view, store, |session| managed_bound_id(session, client));
            Ok(view)
        });
    }
    let changed = match action {
        "register" if desktop => {
            let register = adapter.ok_or_else(unavailable)?.register;
            let (directory, identity) = register(store, request["path"].as_str())?;
            state.register(client, directory, identity)?
        }
        "select" => {
            let profile = state.profile(id)?;
            let observed = (adapter.ok_or_else(unavailable)?.observe)(store, profile)?;
            verify_identity(client, profile, observed)?;
            state.select(client, id)?;
            true
        }
        "auto" if quota_probe(client).is_some() => {
            let enabled = request["enabled"].as_bool().ok_or("缺少自动切换设置")?;
            if enabled && state.accounts.len() < 2 {
                return Err("请先在电脑上添加至少两个客户端账号".into());
            }
            state.automatic = enabled;
            state.retry_at = None;
            state.note = if enabled {
                "已开启额度耗尽自动切换"
            } else {
                "已关闭自动切换"
            }
            .into();
            true
        }
        "reorder" if quota_probe(client).is_some() => {
            let ids = request["ids"].as_array().ok_or(INVALID_ORDER)?;
            reorder_backups(
                &mut state.accounts,
                state.active_id.as_deref(),
                ids,
                |profile| &profile.id,
            )?;
            if state.retry_at.is_none() {
                state.note = "已保存备用账号顺序".into();
            }
            true
        }
        "remove" => {
            let digest = current::identity_digest(client, &state.profile(id)?.identity.key);
            let was_active = state.active_id.as_deref() == Some(id);
            if was_active {
                state.active_id = None;
                state.retry_at = None;
            }
            state.accounts.retain(|profile| profile.id != id);
            state.ignored_current.insert(digest);
            state.note = if state.automatic && state.accounts.len() < 2 {
                state.automatic = false;
                state.retry_at = None;
                if state.accounts.is_empty() {
                    "已移除账号，自动切换已关闭"
                } else {
                    "已移除账号，仅剩一个客户端账号，自动切换已关闭"
                }
            } else if was_active {
                "已移除默认账号登记，请按需重新选择"
            } else {
                "已移除客户端账号登记"
            }
            .into();
            true
        }
        _ => return Err("此设备或客户端不支持该账号操作".into()),
    };
    let _authorization = check()?;
    let _lock = repository_lock(root, client)?;
    if read_registry::<Registry>(root, client)?.revision != state.revision {
        return Err(STALE.into());
    }
    let unbound = if action == "remove" {
        let counts = unbind_bound_sessions_for_remove(
            store,
            request,
            "会话",
            is_running,
            |session| managed_bound_id(session, client) == Some(id),
            |session| {
                session.extra.remove(SESSION_ACCOUNT);
            },
        )?;
        append_unbind_note(&mut state.note, counts);
        counts
    } else {
        BoundCounts::default()
    };
    if changed {
        state
            .save(root, client)
            .map_err(|error| registry_save_error_after_unbind(unbound, error))?;
    }
    let mut view = state.view(client, adapter);
    display_quota(root, client, &state, &mut view);
    attach_bound_counts(&mut view, store, |session| managed_bound_id(session, client));
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grok_bot_native_switch_reports_registry_write_split_after_readback() {
        let fixture = |active: &str, revision| Registry {
            revision, active_id: Some(active.into()),
            accounts: ["a", "b"].map(|id| Profile {
                id: id.into(), directory: None,
                identity: Identity { key: id.into(), label: id.into() },
            }).to_vec(),
            ..Registry::default()
        };
        for (observed_disk, text) in [
            (Ok(fixture("a", 7)), "默认账号仍未更新"),
            (Ok(fixture("b", 8)), "写入持久性未确认"),
            (Err("read failure".into()), "无法确认已登记的默认账号"),
        ] {
            let mut registry = fixture("a", 7);
            let observed = std::cell::Cell::new(0);
            let error = select_grok_bot_with(
                &mut registry, "b",
                |profile| {
                    observed.set(observed.get() + 1);
                    assert_eq!(profile.id, "b");
                    Ok(profile.identity.clone())
                },
                |_| Err("fixture write failure".into()),
                || observed_disk,
            ).unwrap_err();
            assert_eq!(observed.get(), 1, "no unsafe retry or native rollback");
            assert!(error.contains("原生端已确认切换"));
            assert!(error.contains(text), "{error}");
        }
        let mut overflow = fixture("a", u64::MAX);
        assert!(select_grok_bot_with(
            &mut overflow, "b",
            |_| panic!("invalid revision must not change the native account"),
            |_| unreachable!(), || unreachable!(),
        ).is_err());
    }

    #[test]
    fn client_account_current_identity_conflict_remains_visible_without_route_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().into());
        let client = Client::Grok;
        let location = dir.path().join("shared");
        let identity = |name: &str| Identity { key: name.into(), label: format!("{name}@example.invalid") };
        let original = new_profile(Some(location.clone()), identity("original")).unwrap();
        let mut state = Registry::default();
        state.active_id = Some(original.id.clone());
        state.accounts.push(original.clone());
        state.automatic = true;
        state.save(store.dir(), client).unwrap();
        let call = |client, name: &str| current::handle(
            store.dir(), client, &json!({"action":"detectCurrent","revision":if client == Client::Grok {1} else {0}}),
            true, &|| Ok(()), || read_registry::<Registry>(store.dir(), client),
            |state| observed_profile(state, client, Some(location.clone()), identity(name), json!("fixture")),
        ).unwrap();
        let current = call(Client::Grok, "new");
        assert_eq!(current["status"], "observedOnly");
        assert_eq!(current["label"], "new@example.invalid");
        assert!(!current.get("candidateId").is_some());
        let saved: Registry = read_registry(store.dir(), client).unwrap();
        assert_eq!(saved.revision, 1);
        assert_eq!(saved.active_id.as_deref(), Some(original.id.as_str()));
        assert_eq!(saved.accounts.len(), 1);
        assert_eq!(saved.accounts[0].identity.key, "original");
        assert_eq!(call(Client::Grok, "original")["currentId"], original.id);
        assert_eq!(call(Client::Kiro, "new")["status"], "available", "independent provider");

        let mut state = Registry::default();
        state.accounts.push(new_profile(None, identity("original")).unwrap());
        assert!(matches!(observed_profile(&state, Client::Antigravity, None, identity("new"), json!(1234)),
            Ok(current::Observed::Visible { label, .. }) if label == "new@example.invalid"));
        assert!(matches!(observed_profile(&state, Client::GrokBot, None, identity("new"), Value::Null),
            Ok(current::Observed::Candidate { .. })), "native saved accounts are distinct for Grok Bot");
        assert!(grok_visible_current(true, |_| Err("未安装 Grok Build".into())).is_err(), "legacy Cursor is not a Grok Build account observation");
        for build in [true, false] {
            assert!(matches!(grok_visible_current(build, |requested| {
                assert_eq!(requested, build);
                Ok(crate::platforms::grok::NativeLoginObservation {
                    label: "native@example.invalid".into(), quota: json!({"status":"unavailable"})
                })
            }), Ok(current::Observed::VisibleQuota { label, quota, .. }) if label == "native@example.invalid" && quota["status"] == "unavailable"));
        }
    }

    #[test]
    fn client_account_phone_native_quota_rechecks_pairing_revision_and_never_registers() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().into());
        let calls = std::cell::Cell::new(0);
        let observation = |_build: bool| {
            calls.set(calls.get() + 1);
            Ok(crate::platforms::grok::NativeLoginObservation {
                label: "native@example.invalid".into(),
                quota: json!({"status":"observed","windows":[{"label":"共享周额度","remainingPercent":42.0}]}),
            })
        };
        for client in [Client::Grok, Client::Cursor] {
            let request = json!({"action":"readCurrentQuota","clientId":client.id(),"revision":0});
            let result = read_current_grok_quota(store.dir(), client, &request, &|| Ok(()), observation).unwrap();
            assert_eq!(result["clientId"], client.id());
            assert_eq!(result["status"], "observedOnly");
            assert_eq!(result["currentQuota"]["windows"][0]["remainingPercent"], 42.0);
            assert!(result.get("candidateId").is_none());
            let state: Registry = read_registry(store.dir(), client).unwrap();
            assert!(state.accounts.is_empty());
            assert!(state.active_id.is_none());
            assert_eq!(state.revision, 0);
            // Revocation before probe must not invoke it; revocation after
            // it must never return the account label or quota to old pairing.
            let before_calls = calls.get();
            assert!(read_current_grok_quota(store.dir(), client, &request, &|| Err::<(), _>("revoked".into()), observation).is_err());
            assert_eq!(calls.get(), before_calls);
            let auth = std::cell::Cell::new(true);
            assert!(read_current_grok_quota(store.dir(), client, &request,
                &|| if auth.get() { Ok(()) } else { Err("revoked".into()) }, |build| {auth.set(false);observation(build)}).is_err());
            assert_eq!(calls.get(), before_calls + 1);
            let stale = json!({"action":"readCurrentQuota","clientId":client.id(),"revision":1});
            assert!(read_current_grok_quota(store.dir(), client, &stale, &|| Ok(()), |_| panic!("stale request cannot probe")).is_err());
            let malicious = json!({"action":"readCurrentQuota","clientId":client.id(),"revision":0,"path":"/fixture"});
            assert!(read_current_grok_quota(store.dir(), client, &malicious, &|| Ok(()), |_| panic!("invalid request cannot probe")).is_err());
            let unavailable = read_current_grok_quota(store.dir(), client, &request, &|| Ok(()),
                |_| Err("logged out".into())).unwrap();
            assert_eq!(unavailable["status"], "unavailable");
            assert!(unavailable.get("currentQuota").is_none());
            assert!(unavailable.get("label").is_none());
            let wrong_client = json!({"action":"readCurrentQuota","clientId":"claude","revision":0});
            assert!(read_current_grok_quota(store.dir(), client, &wrong_client, &|| Ok(()),
                |_| panic!("mismatched provider cannot probe")).is_err());
            // A concurrent registry write invalidates the in-flight display.
            assert!(read_current_grok_quota(store.dir(), client, &request, &|| Ok(()), |build| {
                let mut state: Registry = read_registry(store.dir(), client)?;
                state.revision = 1;
                write_registry(store.dir(), client, &state)?;
                observation(build)
            }).is_err());
        }
        assert!(read_current_grok_quota(store.dir(), Client::Kiro, &json!({"action":"readCurrentQuota","clientId":"kiro","revision":0}),
            &|| Ok(()), |_| panic!("unsupported client cannot probe")).is_err());
    }

    #[test]
    fn client_account_native_grok_quota_is_visible_without_registration_ticket() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().into());
        for client in [Client::Grok, Client::Cursor] {
            let build = client == Client::Cursor;
            let call = |action: &str| current::handle(
                store.dir(), client, &json!({"action":action,"revision":0,"candidateId":"invented"}),
                true, &|| Ok(()), || read_registry::<Registry>(store.dir(), client),
                |_| grok_visible_current(build, |_| Ok(crate::platforms::grok::NativeLoginObservation {
                    label: "native@example.invalid".into(),
                    quota: json!({"status":"observed","windows":[{"label":"共享周额度","remainingPercent":42.0}]}),
                })),
            );
            let result = call("detectCurrent").unwrap();
            assert_eq!(result["status"], "observedOnly");
            assert_eq!(result["label"], "native@example.invalid");
            assert_eq!(result["currentQuota"]["windows"][0]["remainingPercent"], 42.0);
            assert!(result.get("candidateId").is_none());
            assert!(call("registerCurrent").is_err());
            let state: Registry = read_registry(store.dir(), client).unwrap();
            assert!(state.accounts.is_empty());
            assert!(state.active_id.is_none());
            assert_eq!(state.revision, 0);
        }
    }

    #[test]
    fn client_account_current_registry_requires_fresh_identity_and_honors_removal() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().into());
        let client = Client::Grok;
        let probe = std::cell::Cell::new("B");
        let call = |request: Value, desktop| {
            current::handle(
                store.dir(), client, &request, desktop, &|| Ok(()),
                || read_registry::<Registry>(store.dir(), client),
                |state| {
                    let name = probe.get();
                    if let Some(row) = state.accounts.iter().find(|row| row.identity.key == name) {
                        return Ok(current::Observed::Registered {
                            id: row.id.clone(), label: row.identity.label.clone(),
                        });
                    }
                    Ok(current::Observed::Candidate {
                        profile: new_profile(None, Identity { key: name.into(), label: name.into() })?,
                        digest: current::identity_digest(client, name),
                        label: name.into(),
                        source: Value::Null,
                    })
                },
            )
        };
        let list = || read_registry::<Registry>(store.dir(), client).unwrap();
        let detect = || json!({"action":"detectCurrent","revision":list().revision});
        let add = |ticket: &Value, confirmed| json!({
            "action":"registerCurrent","revision":ticket["revision"],
            "candidateId":ticket["candidateId"],"confirmed":confirmed
        });
        assert!(call(detect(), false).is_err());
        let ticket = call(detect(), true).unwrap();
        assert_eq!(ticket["status"], "available");
        assert_eq!(list().revision, 0);
        assert!(call(add(&ticket, false), false).is_err());
        probe.set("C");
        assert!(call(add(&ticket, false), true).is_err());
        probe.set("B");
        assert!(call(add(&ticket, false), true).is_err());
        let ticket = call(detect(), true).unwrap();
        let added = call(add(&ticket, false), true).unwrap();
        assert_eq!(added["revision"], 1);
        assert_eq!(call(detect(), true).unwrap()["currentId"], added["currentId"]);
        assert!(call(add(&ticket, false), true).is_err());
        assert_eq!(list().accounts.len(), 1);

        let removed = json!({"action":"remove","id":added["currentId"],"revision":1});
        handle(&store, client, &removed, true, &|| Ok(()), &|_| false).unwrap();
        let ticket = call(detect(), true).unwrap();
        assert_eq!(ticket["status"], "ignored");
        assert!(call(add(&ticket, false), true).is_err());
        assert_eq!(call(add(&ticket, true), true).unwrap()["status"], "added");
        assert!(list().ignored_current.is_empty());

        let mut state = list();
        state.automatic = true;
        state.active_id = Some(state.accounts[0].id.clone());
        state.note = NO_BACKUP.into();
        state.retry_at = Some(i64::MAX);
        let active = state.active_id.clone();
        state.save(store.dir(), client).unwrap();
        probe.set("C");
        let ticket = call(detect(), true).unwrap();
        assert_eq!(ticket["status"], "confirmBackup");
        assert!(call(add(&ticket, false), true).is_err());
        assert_eq!(call(add(&ticket, true), true).unwrap()["status"], "added");
        let saved = list();
        assert_eq!(saved.active_id, active);
        assert_eq!(saved.retry_at, Some(i64::MAX));
        assert_eq!(saved.note, NO_BACKUP);
        assert_eq!(saved.accounts[1].identity.key, "C");

        // Removing the active account from a paired phone clears the default,
        // disables automatic switching when fewer than two accounts remain,
        // and clears the stale exhaustion retry timer.
        let cleared = handle(
            &store,
            client,
            &json!({"action":"remove","id":active.unwrap(),"revision":saved.revision}),
            false,
            &|| Ok(()),
            &|_| false,
        )
        .unwrap();
        assert_eq!(cleared["activeId"], Value::Null);
        assert_eq!(cleared["automatic"], false);
        assert_eq!(cleared["retryAt"], Value::Null);
        assert_eq!(cleared["accounts"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn shared_registry_requires_readback_and_current_revision() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("managed-registry-"));
        let store = Store::load(dir.clone());
        let identity = |name: &str| Identity {
            key: name.into(),
            label: name.into(),
        };
        let test_adapter = Adapter {
            register: |_, path| {
                let account = path.ok_or("missing profile")?;
                Ok((
                    Some(PathBuf::from(account)),
                    Identity {
                        key: account.into(),
                        label: account.into(),
                    },
                ))
            },
            observe: |_, profile| {
                Ok(Identity {
                    key: if profile.identity.key == "wrong" {
                        "other".into()
                    } else {
                        profile.identity.key.clone()
                    },
                    label: profile.identity.label.clone(),
                })
            },
            registration_label: "测试配置",
            login: false,
        };
        let handle = |client, request, desktop| {
            handle_with(
                &store,
                client,
                &request,
                desktop,
                &|| Ok(()),
                &|_| false,
                Some(&test_adapter),
            )
        };
        let list = || handle(Client::Grok, json!({"action":"list"}), false).unwrap();
        let register =
            |name, revision| json!({"action":"register","path":name,"revision":revision});
        assert!(handle(Client::Grok, register("A", 0), false).is_err());
        let view = handle(Client::Grok, register("A", 0), true).unwrap();
        let chosen = view["accounts"][0]["id"].clone();
        assert_eq!(view["activeId"], Value::Null);
        assert_eq!(view["accounts"][0], json!({"id":chosen,"label":"A","boundSessions":{"live":0,"deleted":0}}));
        let view = handle(Client::Grok, register("wrong", 1), true).unwrap();
        let select = |id: &Value, revision| json!({"action":"select","id":id,"revision":revision});
        assert!(handle(Client::Grok, select(&view["accounts"][1]["id"], 2), false).is_err());
        assert_eq!(list(), view);
        assert_eq!(
            handle(Client::Grok, select(&chosen, 1), false).unwrap_err(),
            STALE
        );
        let view = handle(Client::Grok, select(&chosen, 2), false).unwrap();
        assert_eq!(view["activeId"], chosen);
        assert_eq!(list(), view);
        assert_eq!(
            handle(Client::Kiro, json!({"action":"list"}), true).unwrap()["revision"],
            0
        );
        assert_eq!(
            read_registry::<Registry>(store.dir(), Client::Grok)
                .unwrap()
                .profile(chosen.as_str().unwrap())
                .unwrap()
                .identity
                .key,
            identity("A").key
        );
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn managed_remove_unbinds_only_matching_client_sessions_and_blocks_running() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().into());
        let shared_id = "shared-profile-id";
        for client in [Client::Antigravity, Client::Grok] {
            let mut state = Registry {
                revision: 1,
                active_id: Some(shared_id.into()),
                accounts: vec![Profile {
                    id: shared_id.into(),
                    directory: None,
                    identity: Identity {
                        key: format!("{}-key", client.id()),
                        label: client.label().into(),
                    },
                }],
                ..Registry::default()
            };
            state.save(store.dir(), client).unwrap();
        }
        store
            .op_seed_empty_session("antigravity-live", |row| {
                row.extra.insert(SESSION_ACCOUNT.into(), json!(shared_id));
                row.extra.insert(SESSION_CWD.into(), json!("/tmp/ag"));
            })
            .unwrap();
        store
            .op_seed_empty_session("antigravity-trash", |row| {
                row.extra.insert(SESSION_ACCOUNT.into(), json!(shared_id));
            })
            .unwrap();
        assert!(store.op_delete_session("antigravity-trash").unwrap());
        store
            .op_seed_empty_session("grok-other-client", |row| {
                row.extra.insert(SESSION_ACCOUNT.into(), json!(shared_id));
            })
            .unwrap();

        let ag_list = handle(&store, Client::Antigravity, &json!({"action":"list"}), true, &|| Ok(()), &|_| false).unwrap();
        assert_eq!(ag_list["accounts"][0]["boundSessions"], json!({"live":1,"deleted":1}));
        let rev = ag_list["revision"].as_u64().unwrap();

        let unconfirmed = handle(
            &store,
            Client::Antigravity,
            &json!({"action":"remove","id":shared_id,"revision":rev}),
            true,
            &|| Ok(()),
            &|_| false,
        );
        assert!(unconfirmed.unwrap_err().contains("绑定"));

        let running = handle(
            &store,
            Client::Antigravity,
            &json!({"action":"remove","id":shared_id,"revision":rev,"confirmUnbind":true,"expectedLive":1,"expectedDeleted":1}),
            true,
            &|| Ok(()),
            &|id| id == "antigravity-live",
        );
        assert!(running.unwrap_err().contains("正在执行"));

        let removed = handle(
            &store,
            Client::Antigravity,
            &json!({"action":"remove","id":shared_id,"revision":rev,"confirmUnbind":true,"expectedLive":1,"expectedDeleted":1}),
            true,
            &|| Ok(()),
            &|_| false,
        )
        .unwrap();
        assert!(removed["accounts"].as_array().unwrap().is_empty());
        assert_eq!(removed["activeId"], Value::Null);
        store.read(|data| {
            let ag = data.sessions.sessions.iter().find(|r| r.id == "antigravity-live").unwrap();
            assert!(!ag.extra.contains_key(SESSION_ACCOUNT));
            assert_eq!(ag.extra.get(SESSION_CWD), Some(&json!("/tmp/ag")));
            let trashed = data.sessions.deleted_sessions.iter().find(|r| r.session.id == "antigravity-trash").unwrap();
            assert!(!trashed.session.extra.contains_key(SESSION_ACCOUNT));
            let grok = data.sessions.sessions.iter().find(|r| r.id == "grok-other-client").unwrap();
            assert_eq!(grok.extra.get(SESSION_ACCOUNT), Some(&json!(shared_id)));
        });
    }
}
