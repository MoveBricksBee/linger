//! Client account routing. Registries contain identifiers and directories;
//! the official clients own authentication.
use crate::store::Store;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

const MAX_ACCOUNTS: usize = 32;
const STALE: &str = "账号列表已改变，请刷新后重试";
const UNKNOWN: &str = "无法确认该配置的 ChatGPT 登录身份";
const ALL_EXHAUSTED: &str = "没有已确认可用的备用工作区，请稍后重试或手动选择账号";
const INVALID_ORDER: &str = "请提交全部备用账号的新顺序";

pub(crate) mod antigravity;
pub(crate) mod claude;
pub(crate) mod codex_home;
mod current;
pub(crate) mod cursor;
pub(crate) mod grok;
pub(crate) mod grok_bot;
pub(crate) mod kiro;
pub(crate) mod managed;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Client {
    Codex,
    Claude,
    Grok,
    Kiro,
    Cursor,
    Antigravity,
    GrokBot,
}

impl Client {
    pub(crate) fn from_request(request: &Value) -> Result<Self, String> {
        match request.get("clientId") {
            None => Ok(Self::Codex),
            Some(value) if value == "chatgpt" => Ok(Self::Codex),
            Some(value) if value == "claude" => Ok(Self::Claude),
            Some(value) if value == "grok" => Ok(Self::Grok),
            Some(value) if value == "kiro" => Ok(Self::Kiro),
            Some(value) if value == "cursor" => Ok(Self::Cursor),
            Some(value) if value == "antigravity" => Ok(Self::Antigravity),
            Some(value) if value == "grok-bot" => Ok(Self::GrokBot),
            _ => Err("此客户端尚未接入账号管理".into()),
        }
    }

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Codex => "chatgpt",
            Self::Claude => "claude",
            Self::Grok => "grok",
            Self::Kiro => "kiro",
            Self::Cursor => "cursor",
            Self::Antigravity => "antigravity",
            Self::GrokBot => "grok-bot",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::Grok => "Grok CLI",
            Self::Kiro => "Kiro CLI",
            Self::Cursor => "Cursor",
            Self::Antigravity => "Antigravity",
            Self::GrokBot => "Grok Bot",
        }
    }

    pub(crate) fn profile_root(self) -> String {
        match self {
            Self::Codex => "codex-login-profiles".into(),
            _ => format!("{}-login-profiles", self.id()),
        }
    }

    fn registry(self, root: &Path) -> PathBuf {
        if self == Self::Codex {
            root.join("codex-client-accounts.json")
        } else {
            root.join(format!("{}-client-accounts.json", self.id()))
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    id: String,
    directory: PathBuf,
    user_id: String,
    account_id: String,
    label: String,
}

struct DesktopLogin {
    user_id: String,
    account_id: String,
    email: Option<String>,
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_DESKTOP_USAGE: std::cell::RefCell<Value> = const { std::cell::RefCell::new(Value::Null) };
}

impl DesktopLogin {
    fn from_usage(usage: &Value) -> Option<Self> {
        let field = |key: &str| usage[key].as_str().filter(|value| !value.trim().is_empty());
        Some(Self {
            user_id: field("user_id")?.to_owned(),
            account_id: field("account_id")?.to_owned(),
            email: field("email").map(str::to_owned),
        })
    }

    fn current() -> Option<Self> {
        Self::observe().ok()
    }

    fn observe() -> Result<Self, String> {
        let missing = || "ChatGPT 主窗口没有返回可核验的账号和工作区，请检查登录后重新检测".to_owned();
        #[cfg(test)]
        {
            TEST_DESKTOP_USAGE.with_borrow(Self::from_usage).ok_or_else(missing)
        }
        #[cfg(not(test))]
        {
            use crate::platforms::chatgpt_desktop as desktop;
            let usage = desktop::read_account_quota().map_err(|error| {
                if error == "ChatGPT 主窗口调试连接未就绪" {
                    "Linger 未连接 ChatGPT 主窗口；仅登录 Codex CLI 不会自动登记，请连接桌面端或手动导入 Codex 配置"
                } else if error.contains("登录已失效") {
                    "ChatGPT 桌面端登录已失效，请重新登录后检测"
                } else if error.contains("适配器需要更新") {
                    "当前 ChatGPT 窗口版本无法读取账号，请更新 Linger 或手动导入 Codex 配置"
                } else {
                    "暂时无法读取 ChatGPT 主窗口账号，请检查桌面连接后重新检测"
                }
            })?;
            Self::from_usage(&usage).ok_or_else(missing)
        }
    }

    fn matches(&self, profile: &Profile) -> bool {
        self.user_id == profile.user_id && self.account_id == profile.account_id
    }

    fn same_account(&self, other: &Self) -> bool {
        self.user_id == other.user_id && self.account_id == other.account_id
    }

    fn profile<'a>(&self, profiles: &'a [Profile]) -> Option<&'a Profile> {
        profiles.iter().find(|profile| self.matches(profile))
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registry {
    #[serde(default)]
    selection_version: u8,
    revision: u64,
    generation: u64,
    active_id: Option<String>,
    automatic: bool,
    accounts: Vec<Profile>,
    note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exhausted_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
        self.selection_version = 1;
        self.ignored_current.remove(digest);
        let id = profile.id.clone();
        self.accounts.push(profile);
        Ok(id)
    }
}

impl Registry {
    fn active(&self, desktop: Option<&DesktopLogin>) -> Option<&Profile> {
        match &self.active_id {
            Some(id) => self.accounts.iter().find(|p| &p.id == id),
            None => desktop?.profile(&self.accounts),
        }
    }

    fn desktop_for_routing(&self) -> Option<DesktopLogin> {
        if self.active_id.is_none() && !self.accounts.is_empty() {
            DesktopLogin::current()
        } else {
            None
        }
    }

    fn view(&self, desktop: Option<&DesktopLogin>) -> Value {
        let rows: Vec<_> = self
            .accounts
            .iter()
            .map(|p| json!({"id":p.id,"label":p.label}))
            .collect();
        let desktop_account = desktop.map(|login| {
            let profile = login.profile(&self.accounts);
            json!({"id":profile.map(|p| &p.id), "label":profile.map(|p| &p.label).or(login.email.as_ref())})
        });
        let active_id = self.active(desktop).map(|p| &p.id);
        let exhausted = self.exhausted_for(active_id);
        let note = if self.note == ALL_EXHAUSTED && !exhausted {
            String::new()
        } else {
            self.display_note()
        };
        json!({"accounts":rows,"activeId":active_id,
            "silentDefaultId":self.active_id,"desktopAccount":desktop_account,"revision":self.revision,
            "automatic":self.automatic,"note":note,"retryAt":if exhausted { self.retry_at } else { None },
            "exhausted":exhausted})
    }

    fn exhausted_for(&self, id: Option<&String>) -> bool {
        self.note == ALL_EXHAUSTED
            && id.is_some()
            && id == self.exhausted_id.as_ref().or(self.active_id.as_ref())
    }

    fn display_note(&self) -> String {
        let Some(reset) = self.retry_at else {
            return self.note.clone();
        };
        let seconds = reset.saturating_sub(crate::store::now_ms() / 1000);
        if seconds > 0 {
            let minutes = seconds.saturating_add(59) / 60;
            format!(
                "{}。当前账号的配额窗口预计在 {minutes} 分钟后恢复",
                self.note
            )
        } else {
            format!("{}。当前账号的预计恢复时间已到，可以重试", self.note)
        }
    }

    fn activate(&mut self, id: &str) {
        self.generation += 1;
        self.active_id = Some(id.into());
    }

    fn reorder_backups(
        &mut self,
        ids: &[Value],
        desktop: Option<&DesktopLogin>,
    ) -> Result<(), String> {
        let active_id = self.active(desktop).map(|p| p.id.clone());
        reorder_backups(&mut self.accounts, active_id.as_deref(), ids, |profile| &profile.id)?;
        if !self.exhausted_for(active_id.as_ref()) {
            self.note = "已保存备用账号顺序".into();
        }
        Ok(())
    }

    fn bound(&self, model: &str, desktop: Option<&DesktopLogin>) -> Result<Option<Value>, String> {
        let Some(profile) = self.active(desktop) else {
            if self.active_id.is_some() {
                return Err("默认账号记录缺失".into());
            }
            return Ok(None);
        };
        Ok(Some(
            json!({"id":profile.id,"revision":self.revision,"generation":self.generation,
            "userId":profile.user_id,"accountId":profile.account_id,"model":model}),
        ))
    }
}

fn reorder_backups<T: Clone>(
    accounts: &mut [T], active_id: Option<&str>, ids: &[Value], id: impl Fn(&T) -> &str,
) -> Result<(), String> {
    let inactive = |profile: &T| Some(id(profile)) != active_id;
    let mut backups: HashMap<_, _> = accounts.iter().filter(|profile| inactive(profile))
        .map(|profile| (id(profile), profile)).collect();
    if ids.len() < 2 || ids.len() != backups.len() {
        return Err(INVALID_ORDER.into());
    }
    let order = ids.iter().map(|value| {
        backups.remove(value.as_str().ok_or(INVALID_ORDER)?).cloned().ok_or(INVALID_ORDER)
    }).collect::<Result<Vec<_>, _>>()?;
    // Keep the current account in its original position in the priority list.
    for (slot, profile) in accounts.iter_mut().filter(|profile| inactive(profile)).zip(order) {
        *slot = profile;
    }
    Ok(())
}

fn has_bound_session(store: &Store, owns: impl Fn(&crate::store::Session) -> bool) -> bool {
    store.read(|data| data.sessions.sessions.iter().chain(data.sessions.deleted_sessions.iter().map(|row| &row.session)).any(owns))
}

fn load(root: &Path) -> Result<Registry, String> {
    let mut state: Registry = read_registry(root, Client::Codex)?;
    // The old registry spent generation 1 on the first registration.
    // Every later manual or quota-driven selection incremented it.
    if state.selection_version == 0 && state.generation == 1 {
        state.active_id = None;
        state.generation += 1;
        state.note.clear();
        state.retry_at = None;
    }
    Ok(state)
}

fn read_registry<T: Default + DeserializeOwned>(root: &Path, client: Client) -> Result<T, String> {
    match fs::read(client.registry(root)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "客户端账号记录已损坏".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(_) => Err("无法读取客户端账号记录".into()),
    }
}

fn repository_lock(root: &Path, client: Client) -> Result<File, String> {
    fs::create_dir_all(root).map_err(|_| "无法创建客户端账号目录")?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(client.registry(root).with_extension("lock"))
        .map_err(|_| "无法打开客户端账号锁")?;
    lock.lock().map_err(|_| "无法锁定客户端账号记录")?;
    Ok(lock)
}

fn write_registry(root: &Path, client: Client, state: &impl Serialize) -> Result<(), String> {
    let data = serde_json::to_vec(state).map_err(|_| "无法保存客户端账号记录")?;
    crate::account_vault::durable_write(&client.registry(root), &data)
}

fn commit<G>(
    root: &Path,
    state: Registry,
    check: &impl Fn() -> Result<G, String>,
) -> Result<Registry, String> {
    commit_with(root, state, check, || Ok(()))
}

fn commit_with<G>(
    root: &Path,
    mut state: Registry,
    check: &impl Fn() -> Result<G, String>,
    before_write: impl FnOnce() -> Result<(), String>,
) -> Result<Registry, String> {
    let _authorization = check()?;
    let _guard = repository_lock(root, Client::Codex)?;
    if load(root)?.revision != state.revision {
        return Err(STALE.into());
    }
    before_write()?;
    if state.note != ALL_EXHAUSTED {
        state.exhausted_id = None;
        state.retry_at = None;
    }
    state.revision += 1;
    state.selection_version = 1;
    write_registry(root, Client::Codex, &state)?;
    crate::bridge::request_state_push();
    Ok(state)
}

fn home(path: Option<&str>) -> Result<PathBuf, String> {
    let directory = match path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|d| d.join(".codex")))
            .ok_or("找不到默认 Codex 配置目录")?,
    };
    if !directory.is_absolute() || !directory.is_dir() {
        return Err("请选择已登录的 Codex 配置目录".into());
    }
    dunce::canonicalize(directory).map_err(|_| "无法打开 Codex 配置目录".into())
}

fn identity(usage: &Value) -> Result<(&str, &str), String> {
    let nonempty = |field: &str| usage[field].as_str().filter(|v| !v.trim().is_empty());
    if usage["auth_mode"] != "chatgpt" {
        return Err(UNKNOWN.into());
    }
    Ok((
        nonempty("user_id").ok_or(UNKNOWN)?,
        nonempty("account_id").ok_or(UNKNOWN)?,
    ))
}

fn validate(profile: &Profile, usage: &Value) -> Result<(), String> {
    let (user, account) = identity(usage)?;
    if user != profile.user_id || account != profile.account_id {
        return Err("该配置的登录身份已变化，请在电脑上重新添加".into());
    }
    Ok(())
}

#[derive(PartialEq, Eq, Debug)]
enum Availability {
    Available,
    Exhausted(Option<i64>),
    Unknown,
}

fn capacity(usage: &Value, model: &str) -> Availability {
    // Workspace spending caps, depleted organization credits and unknown
    // restrictions are not an ordinary subscription quota window.
    let ordinary = |reason: &Value| reason.is_null() || reason == "rateLimitReached";
    if !ordinary(&usage["limit_reason"]) {
        return Availability::Unknown;
    }
    let now = crate::store::now_ms() / 1000;
    let mut any = false;
    let mut incomplete = false;
    let mut exhausted = false;
    let mut latest_reset = None;
    let mut missing_reset = false;
    let mut windows = vec![
        (
            &usage["rate_limit"]["primary_window"],
            "used_percent",
            "reset_at",
        ),
        (
            &usage["rate_limit"]["secondary_window"],
            "used_percent",
            "reset_at",
        ),
    ];
    if !model.is_empty() {
        if let Some(limit) = usage["raw_limits"].get(model) {
            if !ordinary(&limit["rateLimitReachedType"]) {
                return Availability::Unknown;
            }
            windows.push((&limit["primary"], "usedPercent", "resetsAt"));
            windows.push((&limit["secondary"], "usedPercent", "resetsAt"));
        }
    }
    for (window, used_key, reset_key) in windows {
        if window.is_null() {
            continue;
        }
        let Some(used) = window[used_key]
            .as_f64()
            .filter(|used| (0.0..=100.0).contains(used))
        else {
            incomplete = true;
            continue;
        };
        let reset = window[reset_key].as_i64();
        if reset.is_some_and(|value| value <= now)
            || (!window[reset_key].is_null() && reset.is_none())
        {
            incomplete = true;
            continue;
        }
        if used >= 100.0 {
            exhausted = true;
            missing_reset |= reset.is_none();
            latest_reset = latest_reset.max(reset);
        }
        any = true;
    }
    if exhausted {
        return Availability::Exhausted(if incomplete || missing_reset {
            None
        } else {
            latest_reset
        });
    }
    if any
        && !incomplete
        && usage["limit_reason"].is_null()
        && (model.is_empty() || usage["raw_limits"][model]["rateLimitReachedType"].is_null())
    {
        Availability::Available
    } else {
        Availability::Unknown
    }
}

fn registration_profile(directory: PathBuf, usage: &Value) -> Result<Profile, String> {
    let (user, account) = identity(usage)?;
    let email = usage["email"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(user);
    let name = usage["workspace_name"]
        .as_str()
        .filter(|s| !s.trim().is_empty());
    let label = name.map_or_else(|| email.to_owned(), |name| format!("{email} · {name}"));
    Ok(Profile {
        id: crate::store::gen_id("codex-profile-"),
        directory,
        user_id: user.into(),
        account_id: account.into(),
        label,
    })
}

fn codex_digest(profile: &Profile) -> String {
    current::identity_digest(Client::Codex, (&profile.user_id, &profile.account_id))
}

fn register(state: &mut Registry, directory: PathBuf, usage: &Value) -> Result<(), String> {
    let candidate = registration_profile(directory, usage)?;
    if let Some(existing) = state.accounts.iter().find(|profile| {
        profile.directory == candidate.directory
            || (profile.user_id == candidate.user_id && profile.account_id == candidate.account_id)
    }) {
        if existing.directory == candidate.directory
            && existing.user_id == candidate.user_id
            && existing.account_id == candidate.account_id
        {
            state.ignored_current.remove(&codex_digest(&candidate));
            return Ok(());
        }
        return Err("目录或账号已登记，请选择另一份已登录配置".into());
    }
    if state.accounts.len() >= MAX_ACCOUNTS {
        return Err("已达到账号数量上限".into());
    }
    state.ignored_current.remove(&codex_digest(&candidate));
    state.accounts.push(candidate);
    state.note = "已添加客户端账号".into();
    Ok(())
}

fn observe_codex_current(state: &Registry) -> Result<current::Observed<Profile>, String> {
    observe_codex_with(
        state,
        DesktopLogin::observe,
        || home(None),
        |directory| crate::quota::registered_profile_usage(
            directory, "", Instant::now() + Duration::from_secs(12),
        ),
    )
}

fn observe_codex_with(
    state: &Registry,
    desktop: impl Fn() -> Result<DesktopLogin, String>,
    directory: impl FnOnce() -> Result<PathBuf, String>,
    usage: impl FnOnce(&Path) -> Result<Value, String>,
) -> Result<current::Observed<Profile>, String> {
    let login = desktop()?;
    if let Some(profile) = login.profile(&state.accounts) {
        return Ok(current::Observed::Registered { id: profile.id.clone(), label: profile.label.clone() });
    }
    let directory = directory()?;
    let profile = registration_profile(directory.clone(), &usage(&directory)?)?;
    if !desktop().is_ok_and(|after| login.same_account(&after)) {
        return Err("ChatGPT 桌面端登录已变化，请重新检测".into());
    }
    if !login.matches(&profile) {
        return Err("默认 Codex 配置与 ChatGPT 桌面端账号或工作区不一致，请导入对应配置".into());
    }
    if state.accounts.iter().any(|other| {
        other.directory == directory || same_file::is_same_file(&other.directory, &directory).unwrap_or(false)
    }) {
        return Err(current::DIRECTORY_CHANGED.into());
    }
    Ok(current::Observed::Candidate {
        digest: codex_digest(&profile),
        source: serde_json::to_value(directory).map_err(|_| "Codex 配置目录无法保存")?,
        label: profile.label.clone(),
        profile,
    })
}

pub(crate) fn handle(store: &Store, request: Value, desktop: bool) -> Result<Value, String> {
    handle_checked(store, request, desktop, || Ok(()))
}

pub(crate) fn handle_checked<G>(
    store: &Store,
    request: Value,
    desktop: bool,
    check: impl Fn() -> Result<G, String>,
) -> Result<Value, String> {
    match Client::from_request(&request)? {
        Client::Codex => handle_codex(store, &request, desktop, &check),
        Client::Claude => claude::handle(store, &request, desktop, &check),
        client => managed::handle(store, client, &request, desktop, &check),
    }
}

fn handle_codex<G>(
    store: &Store, request: &Value, desktop: bool, check: &impl Fn() -> Result<G, String>,
) -> Result<Value, String> {
    let root = store.dir();
    if current::is_action(request) {
        return current::handle(root, Client::Codex, request, desktop, check, || load(root), observe_codex_current);
    }
    check()?;
    let action = request["action"].as_str().ok_or("缺少账号操作")?;
    let observed = std::cell::OnceCell::new();
    let desktop_login = || observed.get_or_init(DesktopLogin::current).as_ref();
    if action == "list" {
        let login = desktop_login();
        let view = load(root)?.view(login);
        let _authorization = check()?;
        return Ok(view);
    }
    let mut state = load(root)?;
    if Some(state.revision) != request["revision"].as_u64() {
        return Err(STALE.into());
    }
    let id = request["id"].as_str().unwrap_or("");
    let deadline = Instant::now() + Duration::from_secs(45);
    match action {
        "register" if desktop => {
            let directory = home(request["path"].as_str())?;
            let usage = crate::quota::registered_profile_usage(&directory, "", deadline)?;
            register(&mut state, directory, &usage)?;
        }
        "select" => {
            let profile = state
                .accounts
                .iter()
                .find(|p| p.id == id)
                .ok_or("找不到目标账号")?;
            let usage = crate::quota::registered_profile_usage(&profile.directory, "", deadline)?;
            validate(profile, &usage)?;
            state.note = format!("后续新静默会话默认使用 {}", profile.label);
            state.activate(id);
        }
        "reorder" => state.reorder_backups(
            request["ids"].as_array().ok_or(INVALID_ORDER)?,
            desktop_login(),
        )?,
        "auto" => {
            state.automatic = request["enabled"].as_bool().ok_or("缺少自动切换设置")?;
            if state.automatic && state.accounts.len() < 2 {
                return Err("请先在电脑上添加至少两个客户端账号".into());
            }
            state.note = if state.automatic {
                "已开启额度耗尽自动切换"
            } else {
                "已关闭自动切换"
            }
            .into();
        }
        "remove" if desktop => {
            if state.active(desktop_login()).is_some_and(|p| p.id == id) {
                return Err("请先选用其他默认账号".into());
            }
            let index = state.accounts.iter().position(|p| p.id == id).ok_or("找不到目标账号")?;
            state.ignored_current.insert(codex_digest(&state.accounts.remove(index)));
            state.note = "已从 Linger 移除此账号配置".into();
            if state.automatic && state.accounts.len() < 2 {
                state.automatic = false;
                state.note = "已移除账号，仅剩一个客户端账号，自动切换已关闭".into();
            }
        }
        _ => return Err("此设备不支持该账号操作".into()),
    }
    let login = desktop_login();
    let state = commit_with(root, state, check, || {
        if action == "remove" && has_bound_session(store, |session| {
            session.extra.get("chatgptClientAccountBinding")
                .and_then(|value| value["id"].as_str()) == Some(id)
        }) {
            return Err("已有静默会话绑定此账号，无法移除".into());
        }
        Ok(())
    })?;
    Ok(state.view(login))
}

/// Serialize publishing a new bound draft with account removal. Native probes
/// must finish before acquiring this guard; the callback only persists the row.
pub(crate) fn with_chatgpt_binding<T>(
    store: &Store, bound: &Value, persist: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _guard = repository_lock(store.dir(), Client::Codex)?;
    chatgpt_profile_directory(store, bound)?;
    persist()
}

fn matches_binding(p: &Profile, bound: &Value) -> bool {
    bound["id"].as_str() == Some(p.id.as_str())
        && bound["userId"].as_str() == Some(p.user_id.as_str())
        && bound["accountId"].as_str() == Some(p.account_id.as_str())
}

pub(crate) fn configure_command(
    store: &Store,
    bound: &Value,
    command: &mut Command,
) -> Result<(), String> {
    let directory = chatgpt_profile_directory(store, bound)?;
    codex_home::remember_desktop(command, &directory);
    crate::quota::configure_registered_profile(command, &directory);
    Ok(())
}

pub(crate) fn chatgpt_profile_directory(store: &Store, bound: &Value) -> Result<PathBuf, String> {
    let state = load(store.dir())?;
    let profile = state
        .accounts
        .iter()
        .find(|p| matches_binding(p, bound))
        .ok_or("会话绑定的账号不可用")?;
    if !profile.directory.is_dir() {
        return Err("会话绑定的 Codex 配置目录不可用".into());
    }
    Ok(profile.directory.clone())
}

fn choose_backup<'a>(
    state: &'a Registry,
    source: &Profile,
    model: &str,
    deadline: Instant,
    probe: &impl Fn(&Path, &str, Instant) -> Result<Value, String>,
) -> Option<&'a Profile> {
    for candidate in &state.accounts {
        if Instant::now() >= deadline {
            break;
        }
        // Two different seats in one workspace may report the same pooled
        // quota. A second login alone is not evidence of another entitlement.
        if candidate.account_id == source.account_id {
            continue;
        }
        let attempt = deadline.min(Instant::now() + Duration::from_secs(8));
        let Ok(usage) = probe(&candidate.directory, model, attempt) else {
            continue;
        };
        if validate(candidate, &usage).is_ok()
            && (model.is_empty() || usage["modelAvailable"] == true)
            && capacity(&usage, model) == Availability::Available
        {
            return Some(candidate);
        }
    }
    None
}

fn route(
    root: &Path,
    mut state: Registry,
    bound: &Value,
    desktop: Option<&DesktopLogin>,
    deadline: Instant,
    probe: &impl Fn(&Path, &str, Instant) -> Result<Value, String>,
) -> Result<Registry, String> {
    let Some(active) = state.active(desktop) else {
        return Ok(state);
    };
    if !state.automatic
        || !matches_binding(active, bound)
        || bound["generation"].as_u64() != Some(state.generation)
    {
        return Ok(state);
    }
    let model = bound["model"].as_str().unwrap_or("");
    // A temporary quota outage must neither change identity nor prevent
    // creating a draft for the already-selected account. The actual owner
    // checks the bound identity before sending a turn.
    let Ok(source) = probe(&active.directory, model, deadline) else {
        return Ok(state);
    };
    validate(active, &source)?;
    let reset = match capacity(&source, model) {
        Availability::Exhausted(reset) => reset,
        Availability::Available if state.exhausted_for(Some(&active.id)) => {
            state.note = format!("{} 的配额已恢复", active.label);
            return commit(root, state, &|| Ok(()));
        }
        _ => return Ok(state),
    };
    if let Some(next) = choose_backup(&state, active, model, deadline, probe) {
        // The user may have changed the desktop login during the backup probes.
        if state.active_id.is_none()
            && !DesktopLogin::current().is_some_and(|login| login.matches(active))
        {
            return Err("无法确认 ChatGPT 桌面端仍在使用原账号，请重试".into());
        }
        let id = next.id.clone();
        state.note = format!("额度已用完，后续新静默会话将使用 {}", next.label);
        state.activate(&id);
        return commit(root, state, &|| Ok(()));
    }
    // Keep the active profile and publish a stable, visible result. Avoid
    // advancing the revision repeatedly while all windows remain exhausted.
    if !state.exhausted_for(Some(&active.id)) || state.retry_at != reset {
        state.exhausted_id = Some(active.id.clone());
        state.note = ALL_EXHAUSTED.into();
        state.retry_at = reset;
        state = commit(root, state, &|| Ok(()))?;
    }
    Err(state.display_note())
}

pub(crate) fn exhausted(store: &Store, bound: &Value) -> Result<(), String> {
    let state = load(store.dir())?;
    if !state.automatic {
        return Ok(());
    }
    let desktop = state.desktop_for_routing();
    route(
        store.dir(),
        state,
        bound,
        desktop.as_ref(),
        Instant::now() + Duration::from_secs(45),
        &crate::quota::registered_profile_usage,
    )
    .map(|_| ())
}

pub(crate) fn binding_for_model(store: &Store, model: &str) -> Result<Option<Value>, String> {
    let mut state = load(store.dir())?;
    let desktop = state.desktop_for_routing();
    if state.automatic {
        if let Some(bound) = state.bound(model, desktop.as_ref())? {
            state = route(
                store.dir(),
                state,
                &bound,
                desktop.as_ref(),
                Instant::now() + Duration::from_secs(45),
                &crate::quota::registered_profile_usage,
            )?;
        }
    }
    state.bound(model, desktop.as_ref())
}

pub(crate) fn binding(store: &Store) -> Result<Option<Value>, String> {
    let state = load(store.dir())?;
    state.bound("", state.desktop_for_routing().as_ref())
}

pub(crate) fn binding_from_cached_quota(store: &Store, quota: &Value) -> Result<Option<Value>, String> {
    let desktop = quota["userId"].as_str().zip(quota["accountId"].as_str())
        .map(|(user_id, account_id)| DesktopLogin {
            user_id: user_id.to_owned(),
            account_id: account_id.to_owned(),
            email: None,
        });
    load(store.dir())?.bound("", desktop.as_ref())
}

#[cfg(test)]
pub(crate) fn seed_phone_route_registry(store: &Store) {
    let mut state = Registry::default();
    for label in ["A", "B", "C"] {
        register(&mut state, store.dir().join(label), &json!({
            "auth_mode":"chatgpt","user_id":format!("fixture-user-{label}"),
            "account_id":format!("fixture-workspace-{label}"),"email":format!("{label}@example.invalid")
        })).unwrap();
    }
    state.activate(&state.accounts[0].id.clone());
    commit(store.dir(), state, &|| Ok(())).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(user: &str, workspace: &str, used: u8) -> Value {
        json!({"auth_mode":"chatgpt","user_id":user,"account_id":workspace,
            "email":"same@example.invalid","modelAvailable":true,
            "rate_limit":{"primary_window":{"used_percent":used}}})
    }

    fn sample_state() -> Registry {
        let mut state = Registry {
            automatic: true,
            ..Default::default()
        };
        for (name, workspace) in [
            ("source", "w1"),
            ("same_pool", "w1"),
            ("candidate", "w2"),
            ("backup", "w3"),
        ] {
            register(&mut state, PathBuf::from(name), &usage(name, workspace, 0)).unwrap();
        }
        state.activate(&state.accounts[0].id.clone());
        state
    }

    #[test]
    fn registration_and_refresh_follow_the_desktop_user_and_workspace() {
        let mut state = Registry::default();
        let a = usage("person", "work", 0);
        let b = usage("other", "work", 0);
        let personal = usage("person", "personal", 0);
        let desktop = DesktopLogin::from_usage(&a).unwrap();
        register(&mut state, "B".into(), &b).unwrap();
        register(&mut state, "personal".into(), &personal).unwrap();
        let unmatched = state.view(Some(&desktop));
        assert_eq!(
            unmatched["desktopAccount"],
            json!({"id":null,"label":"same@example.invalid"})
        );
        assert_eq!(unmatched["activeId"], Value::Null);
        assert!(state.bound("", Some(&desktop)).unwrap().is_none());

        register(&mut state, "A".into(), &a).unwrap();
        register(&mut state, "A".into(), &a).unwrap();
        let a_id = state.accounts[2].id.clone();
        let b_id = state.accounts[0].id.clone();
        assert_eq!(state.generation, 0);
        assert!(state.active_id.is_none());
        assert_eq!(state.view(Some(&desktop))["desktopAccount"]["id"], a_id);
        assert_eq!(
            state.bound("", Some(&desktop)).unwrap().unwrap()["id"],
            a_id
        );
        let next = DesktopLogin::from_usage(&b).unwrap();
        assert_eq!(state.view(Some(&next))["activeId"], b_id);
        assert!(DesktopLogin::from_usage(
            &json!({"account_id":"work","email":"same@example.invalid"})
        )
        .is_none());
        assert_eq!(state.view(None)["desktopAccount"], Value::Null);
        assert!(state.bound("", None).unwrap().is_none());

        state.activate(&b_id);
        let explicit = state.view(Some(&desktop));
        assert_eq!(explicit["silentDefaultId"], b_id);
        assert_eq!(explicit["activeId"], b_id);
        assert_eq!(explicit["desktopAccount"]["id"], a_id);
        assert_eq!(
            state.bound("", Some(&desktop)).unwrap().unwrap()["id"],
            b_id
        );
    }

    #[test]
    fn codex_account_removal_and_draft_publication_are_serialized() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().into());
        let mut state = Registry::default();
        register(&mut state, dir.path().into(), &usage("user-a", "workspace-a", 0)).unwrap();
        let same = state.accounts[0].clone();
        let bound = json!({"id":same.id,"userId":same.user_id,"accountId":same.account_id});
        let state = commit(store.dir(), state, &|| Ok(())).unwrap();
        let remove = || json!({"action":"remove","revision":state.revision,"id":same.id});

        // Publish while the remover is past its initial read but before its
        // locked transaction. Removal must recheck the live binding.
        let calls = std::cell::Cell::new(0);
        let result = handle_codex(&store, &remove(), true, &|| {
            let attempt = calls.replace(calls.get() + 1);
            if attempt == 1 {
                with_chatgpt_binding(&store, &bound, || {
                    store.op_seed_empty_session("bound-draft", |row| {
                        row.extra.insert("chatgptClientAccountBinding".into(), bound.clone());
                    })
                })?;
            }
            Ok(())
        });
        assert!(result.unwrap_err().contains("已有静默会话"));
        assert!(chatgpt_profile_directory(&store, &bound).is_ok());

        // Once removal wins first, a previously selected profile cannot
        // seed an orphan draft and its save callback must not run.
        let other = tempfile::tempdir().unwrap();
        let store = Store::load(other.path().into());
        let mut state = Registry::default();
        register(&mut state, other.path().into(), &usage("user-b", "workspace-b", 0)).unwrap();
        let target = state.accounts[0].clone();
        let bound = json!({"id":target.id,"userId":target.user_id,"accountId":target.account_id});
        let state = commit(store.dir(), state, &|| Ok(())).unwrap();
        handle_codex(&store, &json!({"action":"remove","revision":state.revision,"id":target.id}), true, &|| Ok(())).unwrap();
        assert!(with_chatgpt_binding(&store, &bound, || -> Result<(), String> {
            panic!("removed account must not publish a draft")
        }).is_err());
    }

    #[test]
    fn client_account_current_codex_checks_workspace_and_rereads_desktop() {
        let state = Registry::default();
        let observed = usage("person", "work", 0);
        let desktop = || DesktopLogin::from_usage(&observed).ok_or_else(|| "no identity".into());
        let directory = || Ok(PathBuf::from("default"));
        let offline = observe_codex_with(&state, || Err("未连接主窗口".into()),
            || panic!("offline desktop must not inspect the CLI login"),
            |_| panic!("offline desktop must not inspect the CLI account"));
        assert_eq!(offline.err().as_deref(), Some("未连接主窗口"));
        let wrong_workspace = observe_codex_with(&state, desktop, directory, |_| {
            Ok(usage("person", "personal", 0))
        });
        assert!(wrong_workspace.err().unwrap().contains("工作区不一致"));

        let reads = std::cell::Cell::new(0);
        let switching_desktop = || {
            let attempt = reads.replace(reads.get() + 1);
            DesktopLogin::from_usage(&usage("person", if attempt == 0 { "work" } else { "personal" }, 0))
                .ok_or_else(|| "no identity".into())
        };
        assert!(observe_codex_with(&state, switching_desktop, directory, |_| Ok(observed.clone()))
            .err().unwrap().contains("登录已变化"));
        assert!(matches!(
            observe_codex_with(&state, desktop, directory, |_| Ok(observed.clone())),
            Ok(current::Observed::Candidate { .. })
        ));
    }

    #[test]
    fn changing_desktop_login_invalidates_automatic_selection_and_quota_status() {
        let mut state = sample_state();
        state.active_id = None;
        let login = DesktopLogin::from_usage(&usage("source", "w1", 0)).unwrap();
        let other = DesktopLogin::from_usage(&usage("backup", "w3", 0)).unwrap();
        state.note = ALL_EXHAUSTED.into();
        state.retry_at = Some(crate::store::now_ms() / 1000 + 3600);
        state.exhausted_id = Some(state.accounts[0].id.clone());
        assert_eq!(state.view(Some(&login))["exhausted"], true);
        let switched = state.view(Some(&other));
        assert_eq!(switched["exhausted"], false);
        assert_eq!(switched["note"], "");
        assert!(switched["retryAt"].is_null());

        let root = std::env::temp_dir().join(crate::store::gen_id("linger-desktop-change-"));
        let bound = state.bound("", Some(&login)).unwrap().unwrap();
        let result = route(
            &root,
            state,
            &bound,
            Some(&login),
            Instant::now() + Duration::from_secs(5),
            &|path, _, _| match path.to_str().unwrap() {
                "source" => Ok(usage("source", "w1", 100)),
                "candidate" => {
                    TEST_DESKTOP_USAGE.set(usage("backup", "w3", 0));
                    Ok(usage("candidate", "w2", 0))
                }
                _ => panic!("unexpected profile probe"),
            },
        );
        TEST_DESKTOP_USAGE.set(Value::Null);
        assert!(result.err().unwrap().contains("桌面端"));
        assert!(!root.exists());
    }

    #[test]
    fn preexisting_implicit_defaults_expire_and_deliberate_selections_survive_reload() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-legacy-default-"));
        fs::create_dir(&root).unwrap();
        let old = sample_state();
        let mut legacy = serde_json::to_value(&old).unwrap();
        legacy.as_object_mut().unwrap().remove("selectionVersion");
        legacy["note"] = json!("已设为新静默会话的默认账号");
        fs::write(Client::Codex.registry(&root), legacy.to_string()).unwrap();
        let migrated = load(&root).unwrap();
        assert!(migrated.bound("", None).unwrap().is_none());
        assert!(migrated.note.is_empty());
        assert!(matches_binding(
            &migrated.accounts[0],
            &old.bound("", None).unwrap().unwrap()
        ));
        commit(&root, migrated, &|| Ok(())).unwrap();
        assert!(load(&root).unwrap().active_id.is_none());

        legacy["generation"] = json!(2);
        fs::write(Client::Codex.registry(&root), legacy.to_string()).unwrap();
        assert_eq!(load(&root).unwrap().active_id, old.active_id);
        // In the new format even the first deliberate selection has generation 1.
        commit(&root, old.clone(), &|| Ok(())).unwrap();
        assert_eq!(load(&root).unwrap().active_id, old.active_id);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn capacities_distinguish_exhaustion_from_missing_and_unrelated_limits() {
        let mut value = usage("a", "w1", 16);
        assert_eq!(capacity(&value, "example-model"), Availability::Available);
        value["raw_limits"] = json!({"example-model":{"primary":{"usedPercent":100}}});
        assert_eq!(
            capacity(&value, "example-model"),
            Availability::Exhausted(None)
        );
        assert_eq!(capacity(&value, "other-model"), Availability::Available);
        value["rate_limit"]["primary_window"] = json!({"used_percent":100,"reset_at":1});
        assert_eq!(capacity(&value, "other-model"), Availability::Unknown);
        value["rate_limit"]["primary_window"] = json!({"used_percent":100});
        value["limit_reason"] = json!("workspaceMemberUsageLimitReached");
        assert_eq!(capacity(&value, "example-model"), Availability::Unknown);
        value["limit_reason"] = json!(null);
        value["rate_limit"]["primary_window"] = json!({});
        assert_eq!(capacity(&value, "other-model"), Availability::Unknown);
    }

    #[test]
    fn exhausted_windows_report_the_latest_reliable_reset_and_clear_after_recovery() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-account-reset-"));
        let state = sample_state();
        let bound = state.bound("example", None).unwrap().unwrap();
        let earlier = crate::store::now_ms() / 1000 + 3600;
        let later = earlier + 86400;
        let mut value = usage("source", "w1", 100);
        value["rate_limit"]["primary_window"]["reset_at"] = json!(earlier);
        value["raw_limits"] = json!({"example":{"secondary":{"usedPercent":100,"resetsAt":later}}});
        assert_eq!(
            capacity(&value, "example"),
            Availability::Exhausted(Some(later))
        );
        assert_eq!(
            capacity(&value, "other-model"),
            Availability::Exhausted(Some(earlier))
        );
        let mut unknown_reset = value.clone();
        unknown_reset["raw_limits"]["example"]["secondary"]["resetsAt"] = Value::Null;
        assert_eq!(
            capacity(&unknown_reset, "example"),
            Availability::Exhausted(None)
        );
        let result = route(&root, state, &bound, None, Instant::now(), &|_, _, _| {
            Ok(value.clone())
        });
        assert!(result.err().unwrap().contains("分钟后恢复"));
        let before = load(&root).unwrap();
        assert_eq!(before.view(None)["retryAt"], later);
        let rev = before.revision;
        let result = route(&root, before, &bound, None, Instant::now(), &|_, _, _| {
            Ok(value.clone())
        });
        assert!(result.is_err());
        let stable = load(&root).unwrap();
        assert_eq!(stable.revision, rev);
        let recovered = route(&root, stable, &bound, None, Instant::now(), &|_, _, _| {
            Ok(usage("source", "w1", 10))
        })
        .unwrap();
        assert_eq!(recovered.view(None)["retryAt"], Value::Null);
        assert_ne!(recovered.note, ALL_EXHAUSTED);
        fs::remove_file(Client::Codex.registry(&root)).unwrap();
        fs::remove_file(root.join("codex-client-accounts.lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn automatic_requires_two_registrations_and_stops_when_only_one_remains() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-account-toggle-"));
        let store = Store::load(root.clone());
        let mut state = sample_state();
        state.accounts.truncate(2);
        state.automatic = false;
        let inactive = state.accounts[1].id.clone();
        let preset = commit(&root, state, &|| Ok(())).unwrap();
        let set = |revision| json!({"action":"auto","revision":revision,"enabled":true});
        let enabled = handle(&store, set(preset.revision), false).unwrap();
        assert_eq!(enabled["automatic"], true);
        let removed = handle(
            &store,
            json!({"action":"remove","revision":enabled["revision"],"id":inactive}),
            true,
        )
        .unwrap();
        assert_eq!(removed["automatic"], false);
        assert!(handle(&store, set(removed["revision"].as_u64().unwrap()), false).is_err());
        assert!(!load(&root).unwrap().automatic);
        fs::remove_file(Client::Codex.registry(&root)).unwrap();
        fs::remove_file(root.join("codex-client-accounts.lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn chooses_an_independently_verified_candidate_with_eligible_model() {
        let state = sample_state();
        let probe = |directory: &Path, _: &str, _: Instant| match directory.to_str().unwrap() {
            "candidate" => {
                let mut value = usage("candidate", "w2", 0);
                value["modelAvailable"] = json!(false);
                Ok(value)
            }
            "backup" => Ok(usage("backup", "w3", 20)),
            other => panic!("shared or current quota must not be probed: {other}"),
        };
        let active = state.active(None).unwrap();
        let picked = choose_backup(
            &state,
            active,
            "example",
            Instant::now() + Duration::from_secs(1),
            &probe,
        )
        .unwrap();
        assert_eq!(picked.directory, Path::new("backup"));
        let mismatched = |_: &Path, _: &str, _: Instant| Ok(usage("unregistered", "w3", 0));
        assert!(choose_backup(
            &state,
            active,
            "",
            Instant::now() + Duration::from_secs(1),
            &mismatched
        )
        .is_none());
    }

    #[test]
    fn stale_quota_receipt_cannot_overwrite_manual_selection() {
        let mut state = sample_state();
        let old = state.bound("", None).unwrap().unwrap();
        let b = state.accounts[2].id.clone();
        let a = state.accounts[0].id.clone();
        state.activate(&b);
        state.activate(&a);
        let guard = route(
            Path::new("."),
            state,
            &old,
            None,
            Instant::now(),
            &|_, _, _| panic!("stale A-B-A receipt probed an account"),
        )
        .unwrap();
        assert_eq!(guard.active_id.as_deref(), Some(a.as_str()));
    }

    #[test]
    fn quota_outage_keeps_the_selected_account_and_revision() {
        let state = sample_state();
        let selected = state.bound("", None).unwrap().unwrap();
        let result = route(
            Path::new("."),
            state,
            &selected,
            None,
            Instant::now(),
            &|_, _, _| Err("network".into()),
        )
        .unwrap();
        assert_eq!(result.bound("", None).unwrap(), Some(selected));
    }

    #[test]
    fn only_safe_metadata_leaves_host() {
        let state = sample_state();
        let row = state.view(None)["accounts"][0].clone();
        assert!(row["id"].is_string() && row["label"].is_string());
        assert_eq!(row.as_object().unwrap().len(), 2);
        let bound = state.bound("", None).unwrap().unwrap();
        assert!(bound.get("directory").is_none());
        assert!(matches_binding(&state.accounts[0], &bound));
    }

    #[test]
    fn client_account_order_validates_membership_and_revision_before_saving() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-account-order-"));
        let store = Store::load(root.clone());
        let state = commit(&root, sample_state(), &|| Ok(())).unwrap();
        let ids: Vec<_> = state.accounts.iter().map(|row| row.id.as_str()).collect();
        let reorder = |revision, ids| {
            handle(
                &store,
                json!({"action":"reorder","revision":revision,"ids":ids}),
                false,
            )
        };
        for invalid in [
            vec![ids[2], ids[3]],
            vec![ids[2], ids[3], ids[3]],
            vec![ids[2], ids[3], ids[0]],
            vec![ids[2], ids[3], "unregistered"],
        ] {
            assert_eq!(reorder(state.revision, invalid).unwrap_err(), INVALID_ORDER);
        }
        assert_eq!(load(&root).unwrap().revision, state.revision);
        let updated = reorder(state.revision, vec![ids[3], ids[1], ids[2]]).unwrap();
        assert_eq!(updated["activeId"], ids[0]);
        assert_eq!(updated["accounts"][1]["id"], ids[3]);
        assert_eq!(
            reorder(state.revision, vec![ids[1], ids[2], ids[3]]).unwrap_err(),
            STALE
        );
        let saved = load(&root).unwrap();
        assert_eq!(saved.view(None), updated);
        assert_eq!(saved.generation, state.generation);
        fs::remove_file(Client::Codex.registry(&root)).unwrap();
        fs::remove_file(root.join("codex-client-accounts.lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn durable_cas_rejects_concurrent_edits_and_revoked_phone() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-account-cas-"));
        let original = sample_state();
        let saved = commit(&root, original.clone(), &|| Ok(())).unwrap();
        assert_eq!(saved.revision, 1);
        assert_eq!(
            commit(&root, original, &|| Ok(())).err().as_deref(),
            Some(STALE)
        );
        assert!(commit(&root, saved, &|| Err::<(), _>("pairing_changed".into())).is_err());
        assert_eq!(load(&root).unwrap().revision, 1);
        fs::remove_file(Client::Codex.registry(&root)).unwrap();
        fs::remove_file(root.join("codex-client-accounts.lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
