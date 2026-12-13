//! Account metadata and compare-and-swap writes shared by the native clients.
use super::{
    current,
    has_bound_session, read_registry, reorder_backups, repository_lock, write_registry, Client,
    INVALID_ORDER, MAX_ACCOUNTS, STALE,
};
use crate::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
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
            let identity = super::cursor::current_identity()?;
            (None, identity, Value::Null)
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
                super::grok::current_identity()?
            } else {
                super::kiro::current_identity()?
            };
            let source = serde_json::to_value(&directory).map_err(|_| "配置目录无法保存")?;
            (Some(directory), identity, source)
        }
        _ => return Err("此客户端暂不支持账号检测".into()),
    };
    let profile = new_profile(directory, identity)?;
    if let Some(existing) = state.accounts.iter().find(|p| p.identity.key == profile.identity.key) {
        return Ok(current::Observed::Registered {
            id: existing.id.clone(), label: existing.identity.label.clone(),
        });
    }
    if profile.directory.is_some() && state.accounts.iter().any(|p| p.directory == profile.directory) {
        return Err(current::DIRECTORY_CHANGED.into());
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
            .map(|profile| json!({"id":profile.id,"label":profile.identity.label}))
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
                Client::Cursor => Some("登记已登录的 Cursor 窗口"),
                Client::Antigravity => Some("登记已登录的 Antigravity 实例"),
                Client::GrokBot => Some("登记 Grok Bot 当前登录账号"),
                _ => None,
            },
            "registrationInput":client != Client::GrokBot,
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

pub(super) fn handle<G>(
    store: &Store,
    client: Client,
    request: &Value,
    desktop: bool,
    check: &impl Fn() -> Result<G, String>,
) -> Result<Value, String> {
    handle_with(store, client, request, desktop, check, adapter(client))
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
    adapter: Option<&Adapter>,
) -> Result<Value, String> {
    let root = store.dir();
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
        let _authorization = check()?;
        return Ok(state.view(client, adapter));
    }
    if request["revision"].as_u64() != Some(state.revision) {
        return Err(STALE.into());
    }
    let id = request["id"].as_str().unwrap_or_default();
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
            Ok(current.view(client, Some(adapter)))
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
        "remove" if desktop => {
            let digest = current::identity_digest(client, &state.profile(id)?.identity.key);
            if state.active_id.as_deref() == Some(id) {
                return Err("请先选用其他默认账号".into());
            }
            state.accounts.retain(|profile| profile.id != id);
            state.ignored_current.insert(digest);
            state.note = "已移除客户端账号登记".into();
            if state.automatic && state.accounts.len() < 2 {
                state.automatic = false;
                state.retry_at = None;
                state.note = "已移除账号，仅剩一个客户端账号，自动切换已关闭".into();
            }
            true
        }
        _ => return Err("此设备或客户端不支持该账号操作".into()),
    };
    let _authorization = check()?;
    let _lock = repository_lock(root, client)?;
    if read_registry::<Registry>(root, client)?.revision != state.revision {
        return Err(STALE.into());
    }
    if action == "remove"
        && has_bound_session(store, |session| {
            session.extra.get(SESSION_ACCOUNT).and_then(Value::as_str) == Some(id)
        })
    {
        return Err("已有会话绑定此账号，无法移除".into());
    }
    if changed {
        state.save(root, client)?;
    }
    Ok(state.view(client, adapter))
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
        handle(&store, client, &removed, true, &|| Ok(())).unwrap();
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
        assert_eq!(view["accounts"][0], json!({"id":chosen,"label":"A"}));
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
}
