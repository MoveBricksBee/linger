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
pub(crate) mod switch;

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
            Self::Cursor => "Grok Build",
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
pub(super) struct Profile {
    pub(super) id: String,
    pub(super) directory: PathBuf,
    pub(super) user_id: String,
    pub(super) account_id: String,
    pub(super) label: String,
}

#[derive(Clone)]
pub(super) struct DesktopLogin {
    pub(super) user_id: String,
    pub(super) account_id: String,
    pub(super) email: Option<String>,
}

pub(super) fn desktop_login_matches(login: &DesktopLogin, profile: &Profile) -> bool {
    login.matches(profile)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskResumePolicy {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub allowed_account_ids: Vec<String>,
    #[serde(default)]
    pub allowed_workspaces: Vec<String>,
    #[serde(default)]
    pub policy_revision: u64,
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
    #[serde(default)]
    task_resume: TaskResumePolicy,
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

    fn verify_desktop_alignment(&self, id: &str, desktop: Option<&DesktopLogin>) -> Result<(), String> {
        let profile = self.accounts.iter().find(|profile| profile.id == id).ok_or("找不到目标账号")?;
        let login = desktop.ok_or("无法核验 ChatGPT 桌面端登录，请在官方客户端切换后重新核对。未修改静默默认。")?;
        if !login.matches(profile) {
            return Err("桌面端登录尚未切换到目标账号，请在 ChatGPT 官方客户端切换后重新核对。未修改静默默认。".into());
        }
        Ok(())
    }

    fn alignment_view(&self, id: &str, desktop: Option<&DesktopLogin>) -> Value {
        let mut view = self.view(desktop);
        let aligned = view["desktopAccount"]["id"].as_str() == Some(id)
            && view["silentDefaultId"].as_str() == Some(id);
        view["alignmentVerified"] = json!(aligned);
        view["note"] = if aligned {
            json!("已核对桌面登录和新静默默认。已有会话不变。")
        } else {
            json!("桌面端登录或静默默认已变化，无法确认两者一致，请重新检查。已有会话不变。")
        };
        view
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
            "assistedAlignment":true,
            "switchSupported":true,
            "automatic":self.automatic,"note":note,"retryAt":if exhausted { self.retry_at } else { None },
            "exhausted":exhausted,
            "taskResumePolicy":self.task_resume})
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BoundCounts {
    live: usize,
    deleted: usize,
}

impl BoundCounts {
    fn is_empty(self) -> bool {
        self.live == 0 && self.deleted == 0
    }

    fn summary(self) -> String {
        match (self.live, self.deleted) {
            (live, 0) => format!("{live} 个活跃会话"),
            (0, deleted) => format!("{deleted} 个回收站会话"),
            (live, deleted) => format!("{live} 个活跃会话、{deleted} 个回收站会话"),
        }
    }
}

fn codex_bound_id(session: &crate::store::Session) -> Option<&str> {
    session
        .extra
        .get("chatgptClientAccountBinding")
        .and_then(|value| value["id"].as_str())
}

fn attach_bound_counts(
    view: &mut Value,
    store: &Store,
    id_of: impl Fn(&crate::store::Session) -> Option<&str>,
) {
    let counts = store.read(|data| {
        let mut map: HashMap<String, BoundCounts> = HashMap::new();
        for session in &data.sessions.sessions {
            if let Some(id) = id_of(session) {
                map.entry(id.to_owned()).or_default().live += 1;
            }
        }
        for row in &data.sessions.deleted_sessions {
            if let Some(id) = id_of(&row.session) {
                map.entry(id.to_owned()).or_default().deleted += 1;
            }
        }
        map
    });
    if let Some(rows) = view.get_mut("accounts").and_then(Value::as_array_mut) {
        for row in rows {
            let entry = row["id"]
                .as_str()
                .and_then(|id| counts.get(id))
                .copied()
                .unwrap_or_default();
            row["boundSessions"] = json!({"live": entry.live, "deleted": entry.deleted});
        }
    }
}

fn check_expected_bound(request: &Value, key: &str, actual: usize) -> Result<(), String> {
    if let Some(expected) = request.get(key) {
        if !expected.as_u64().is_some_and(|limit| (actual as u64) <= limit) {
            return Err("关联会话数量已变化，请刷新并重新确认后再删除".into());
        }
    }
    Ok(())
}

fn unbind_bound_sessions_for_remove(
    store: &Store,
    request: &Value,
    session_label: &str,
    is_running: &impl Fn(&str) -> bool,
    owns: impl Fn(&crate::store::Session) -> bool,
    unbind: impl Fn(&mut crate::store::Session),
) -> Result<BoundCounts, String> {
    use std::collections::HashSet;
    let (live_ids, deleted_ids) = store.read(|data| {
        let live = data
            .sessions
            .sessions
            .iter()
            .filter(|session| owns(session))
            .map(|session| session.id.clone())
            .collect::<Vec<_>>();
        let deleted = data
            .sessions
            .deleted_sessions
            .iter()
            .filter(|row| owns(&row.session))
            .map(|row| row.session.id.clone())
            .collect::<Vec<_>>();
        (live, deleted)
    });
    let counts = BoundCounts {
        live: live_ids.len(),
        deleted: deleted_ids.len(),
    };
    if counts.is_empty() {
        return Ok(counts);
    }
    let running = live_ids
        .iter()
        .filter(|id| store.session_change_busy(id) || is_running(id))
        .count();
    if running > 0 {
        return Err(format!(
            "仍有 {running} 个关联会话正在执行或投递中，请先停止或等待完成后再删除此账号"
        ));
    }
    if request["confirmUnbind"] != true {
        return Err(format!(
            "已有{session_label}绑定此账号（{}），确认后可解绑并删除",
            counts.summary()
        ));
    }
    check_expected_bound(request, "expectedLive", counts.live)?;
    check_expected_bound(request, "expectedDeleted", counts.deleted)?;
    let checked_live: HashSet<&str> = live_ids.iter().map(String::as_str).collect();
    let mut plan_error: Option<String> = None;
    let committed = store.commit_session_metadata(
        |sessions| {
            let mut planned_live = 0usize;
            let mut planned_deleted = 0usize;
            let mut ids = HashSet::new();
            for session in &sessions.sessions {
                if owns(session) {
                    if !checked_live.contains(session.id.as_str()) {
                        plan_error = Some("关联会话列表已变化，请刷新并重新确认后再删除".into());
                        return None;
                    }
                    planned_live += 1;
                    ids.insert(session.id.clone());
                }
            }
            for row in &sessions.deleted_sessions {
                if owns(&row.session) {
                    planned_deleted += 1;
                    ids.insert(row.session.id.clone());
                }
            }
            if planned_live == 0 && planned_deleted == 0 {
                return None;
            }
            if let Err(err) = check_expected_bound(request, "expectedLive", planned_live)
                .and_then(|()| check_expected_bound(request, "expectedDeleted", planned_deleted))
            {
                plan_error = Some(err);
                return None;
            }
            Some((
                ids,
                BoundCounts {
                    live: planned_live,
                    deleted: planned_deleted,
                },
            ))
        },
        |sessions, (ids, _)| {
            for session in &mut sessions.sessions {
                if ids.contains(&session.id) && owns(session) {
                    unbind(session);
                }
            }
            for row in &mut sessions.deleted_sessions {
                if ids.contains(&row.session.id) && owns(&row.session) {
                    unbind(&mut row.session);
                }
            }
        },
    )?;
    if let Some(err) = plan_error {
        return Err(err);
    }
    Ok(committed.map(|(_, counts)| counts).unwrap_or_default())
}

fn registry_save_error_after_unbind(unbound: BoundCounts, error: String) -> String {
    if unbound.is_empty() {
        error
    } else {
        format!(
            "已解除 {} 绑定，但账号登记保存失败，请刷新后重试删除：{error}",
            unbound.summary()
        )
    }
}

fn append_unbind_note(note: &mut String, unbound: BoundCounts) {
    if !unbound.is_empty() {
        note.push_str(&format!("（已解除 {} 绑定）", unbound.summary()));
    }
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
    commit_with(root, state, check, |_| Ok(BoundCounts::default()))
}

fn commit_with<G>(
    root: &Path,
    mut state: Registry,
    check: &impl Fn() -> Result<G, String>,
    before_write: impl FnOnce(&mut Registry) -> Result<BoundCounts, String>,
) -> Result<Registry, String> {
    let _authorization = check()?;
    let _guard = repository_lock(root, Client::Codex)?;
    if load(root)?.revision != state.revision {
        return Err(STALE.into());
    }
    let unbound = before_write(&mut state)?;
    if state.note != ALL_EXHAUSTED {
        state.exhausted_id = None;
        state.retry_at = None;
    }
    state.revision += 1;
    state.selection_version = 1;
    write_registry(root, Client::Codex, &state)
        .map_err(|error| registry_save_error_after_unbind(unbound, error))?;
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

// Display-only snapshots. Never feed these historical observations into
// account selection, task delivery or quota recovery decisions.
type QuotaKey = (PathBuf, String, PathBuf, String, String);
fn quota_key(root: &Path, profile: &Profile) -> QuotaKey {
    (root.to_owned(), profile.id.clone(), profile.directory.clone(),
        profile.user_id.clone(), profile.account_id.clone())
}
fn account_quota_cache() -> &'static std::sync::Mutex<HashMap<QuotaKey, Value>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<QuotaKey, Value>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}
fn display_quota(usage: &Value, now: i64) -> Value {
    let window = |value: &Value| -> Value {
        if !value.is_object() { return Value::Null; }
        let remaining = value["used_percent"].as_f64()
            .filter(|n| n.is_finite() && (0.0..=100.0).contains(n))
            .map(|n| 100.0 - n);
        json!({"remainingPercent":remaining,
            "durationSeconds":value["limit_window_seconds"].as_i64().filter(|n| *n > 0),
            "resetsAt":value["reset_at"].as_i64().filter(|n| *n > 0)})
    };
    let limits = &usage["rate_limit"];
    json!({"checkedAt":now,"status":"observed",
        "primary":window(&limits["primary_window"]),
        "secondary":window(&limits["secondary_window"]),
        "restricted":!usage["limit_reason"].is_null()})
}
fn cached_current_display(profile: &Profile, snapshot: &Value) -> Option<Value> {
    if snapshot["authMode"] != "chatgpt" || !snapshot["error"].is_null()
        || snapshot["userId"] != profile.user_id || snapshot["accountId"] != profile.account_id {
        return None;
    }
    let checked = snapshot["updatedAt"].as_i64().filter(|n| *n > 0)?;
    let window = |value: &Value| {
        if !value.is_object() { return Value::Null; }
        json!({"used_percent":value["usedPercent"],"reset_at":value["resetsAt"],
            "limit_window_seconds":value["windowDurationMins"].as_i64().and_then(|n|n.checked_mul(60))})
    };
    Some(display_quota(&json!({"limit_reason":snapshot["limitReason"],"rate_limit":{
        "primary_window":window(&snapshot["primary"]),
        "secondary_window":window(&snapshot["secondary"])}}), checked))
}
fn attach_account_quotas(root: &Path, registry: &Registry, view: &mut Value) {
    let current = crate::quota::chatgpt_cached();
    view["accountQuotaSupported"] = json!(true);
    let cache = account_quota_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(rows) = view["accounts"].as_array_mut() {
        for row in rows {
            if let Some(profile) = registry.accounts.iter().find(|p| row["id"] == p.id) {
                let explicit = cache.get(&quota_key(root, profile));
                let current = cached_current_display(profile, &current);
                let newest = current.filter(|q| q["checkedAt"].as_i64() > explicit.and_then(|v|v["checkedAt"].as_i64()));
                row["quota"] = newest.or_else(|| explicit.cloned())
                    .unwrap_or_else(|| json!({"status":"unknown"}));
            }
        }
    }
}
fn refresh_account_quota<G>(
    root: &Path, request: &Value, check: &impl Fn() -> Result<G, String>,
) -> Result<Registry, String> {
    // One explicit user-requested read at a time, no background polling of
    // registered logins and no model requests. Do not hold the pairing lock
    // across a slow native read.
    static PROBE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _probe = PROBE.try_lock().map_err(|_| "已有账号额度查询正在进行，请稍后再试")?;
    let state = load(root)?;
    if Some(state.revision) != request["revision"].as_u64() { return Err(STALE.into()); }
    let id = request["id"].as_str().ok_or("缺少账号")?;
    let profile = state.accounts.iter().find(|p| p.id == id).ok_or("找不到目标账号")?;
    let key = quota_key(root, profile);
    // Authorization is checked again before returning or caching any result.
    check()?;
    let receipt = crate::quota::registered_profile_usage(&profile.directory, "",
        Instant::now() + Duration::from_secs(12));
    let now = crate::store::now_ms();
    let quota = match receipt {
        Ok(usage) if validate(profile, &usage).is_ok() => display_quota(&usage, now),
        _ => json!({"checkedAt":now,"status":"unavailable"}),
    };
    let _authorization = check()?;
    let latest = load(root)?;
    if latest.revision != state.revision || !latest.accounts.iter().any(|p| quota_key(root,p) == key) {
        return Err(STALE.into());
    }
    let mut cache = account_quota_cache().lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|k,_| k.0.as_path() != root || latest.accounts.iter().any(|p| &quota_key(root,p) == k));
    if cache.len() >= 128 && !cache.contains_key(&key) { cache.clear(); }
    cache.insert(key, quota);
    Ok(latest)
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
    let result = directory().and_then(|directory| {
        let profile = registration_profile(directory.clone(), &usage(&directory)?)?;
        Ok((directory, profile))
    });
    if !desktop().is_ok_and(|after| login.same_account(&after)) {
        return Err("ChatGPT 桌面端登录已变化，请重新检测".into());
    }
    let visible = |message: &str| current::Observed::Visible {
        label: login.email.clone().unwrap_or_else(|| "ChatGPT 桌面当前账号".into()),
        message: message.into(),
    };
    let (directory, profile) = match result {
        Ok(result) => result,
        Err(_) => return Ok(visible("当前桌面登录已核验，默认 Codex 配置无法核验，仅显示当前账号"))
    };
    if !login.matches(&profile) {
        return Ok(visible("默认 Codex 配置与 ChatGPT 桌面端账号或工作区不一致，仅显示桌面登录"));
    }
    if state.accounts.iter().any(|other| {
        other.directory == directory || same_file::is_same_file(&other.directory, &directory).unwrap_or(false)
    }) {
        return Ok(visible(current::DIRECTORY_CHANGED));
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
    handle_checked_with_running(store, request, desktop, check, &|_| false)
}

pub(crate) fn handle_checked_with_running<G>(
    store: &Store,
    request: Value,
    desktop: bool,
    check: impl Fn() -> Result<G, String>,
    is_running: &impl Fn(&str) -> bool,
) -> Result<Value, String> {
    match Client::from_request(&request)? {
        Client::Codex => handle_codex(store, &request, desktop, &check, is_running),
        Client::Claude => claude::handle(store, &request, desktop, &check, is_running),
        client => managed::handle(store, client, &request, desktop, &check, is_running),
    }
}

fn handle_codex<G>(
    store: &Store,
    request: &Value,
    desktop: bool,
    check: &impl Fn() -> Result<G, String>,
    is_running: &impl Fn(&str) -> bool,
) -> Result<Value, String> {
    let root = store.dir();
    if current::is_action(request) {
        return current::handle(root, Client::Codex, request, desktop, check, || load(root), observe_codex_current);
    }
    if switch::is_switch_action(request) {
        return switch::handle(store, request, desktop, check, is_running);
    }
    check()?;
    let action = request["action"].as_str().ok_or("缺少账号操作")?;
    let observed = std::cell::OnceCell::new();
    let desktop_login = || observed.get_or_init(DesktopLogin::current).as_ref();
    if action == "list" {
        let login = desktop_login();
        let state = load(root)?;
        let mut view = state.view(login);
        attach_account_quotas(root, &state, &mut view);
        attach_bound_counts(&mut view, store, codex_bound_id);
        if let Some(op) = switch::active_operation_summary(root) {
            view["switchOperation"] = op;
        }
        let _authorization = check()?;
        return Ok(view);
    }
    if action == "refreshQuota" {
        let state = refresh_account_quota(root, request, check)?;
        let mut view = state.view(desktop_login());
        attach_account_quotas(root, &state, &mut view);
        attach_bound_counts(&mut view, store, codex_bound_id);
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
        "select" | "alignDesktop" => {
            let profile = state
                .accounts
                .iter()
                .find(|p| p.id == id)
                .ok_or("找不到目标账号")?;
            let usage = crate::quota::registered_profile_usage(&profile.directory, "", deadline)?;
            validate(profile, &usage)?;
            if action == "alignDesktop" {
                state.verify_desktop_alignment(id, desktop_login())?;
            }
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
        "taskResumePolicy" => {
            let enabled = request["enabled"]
                .as_bool()
                .unwrap_or(state.task_resume.enabled);
            let allowed_accounts = if let Some(ids) = request["allowedAccountIds"].as_array() {
                let mut valid = Vec::new();
                for value in ids {
                    let id = value.as_str().ok_or("无效的授权账号 ID")?;
                    if !state.accounts.iter().any(|p| p.id == id) {
                        return Err("授权列表包含未登记的账号，请刷新后重试".into());
                    }
                    if !valid.iter().any(|existing: &String| existing == id) {
                        valid.push(id.to_owned());
                    }
                }
                valid
            } else {
                state.task_resume.allowed_account_ids.clone()
            };
            let allowed_workspaces = if let Some(list) = request["allowedWorkspaces"].as_array() {
                let mut workspaces = Vec::new();
                for value in list {
                    let ws = value
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or("无效的项目路径")?;
                    if !workspaces.iter().any(|existing: &String| existing == ws) {
                        workspaces.push(ws.to_owned());
                    }
                }
                workspaces
            } else {
                state.task_resume.allowed_workspaces.clone()
            };
            if enabled && allowed_accounts.len() < 2 {
                return Err("请先选择至少两个允许参与任务续跑的已授权账号".into());
            }
            state.task_resume.enabled = enabled;
            state.task_resume.allowed_account_ids = allowed_accounts;
            state.task_resume.allowed_workspaces = allowed_workspaces;
            state.task_resume.policy_revision = state
                .task_resume
                .policy_revision
                .checked_add(1)
                .ok_or("策略版本超出上限")?;
            state.note = if enabled {
                "已开启额度用完后自动换号继续当前任务（仅作用于已授权账号和项目）"
            } else {
                "已关闭额度用完后自动换号继续当前任务"
            }
            .into();
        }
        "remove" => {
            let index = state.accounts.iter().position(|p| p.id == id).ok_or("找不到目标账号")?;
            let removed = state.accounts.remove(index);
            state
                .task_resume
                .allowed_account_ids
                .retain(|allowed| allowed != id);
            if state.task_resume.enabled && state.task_resume.allowed_account_ids.len() < 2 {
                state.task_resume.enabled = false;
                state.task_resume.policy_revision =
                    state.task_resume.policy_revision.saturating_add(1);
            }
            let was_explicit_default = state.active_id.as_deref() == Some(id);
            if was_explicit_default {
                state.active_id = None;
                state.generation = state
                    .generation
                    .checked_add(1)
                    .ok_or("账号列表版本超出上限")?;
            }
            state.ignored_current.insert(codex_digest(&removed));
            state.note = if state.automatic && state.accounts.len() < 2 {
                state.automatic = false;
                if state.accounts.is_empty() {
                    "已移除账号，自动切换已关闭"
                } else {
                    "已移除账号，仅剩一个客户端账号，自动切换已关闭"
                }
            } else if was_explicit_default {
                "已移除默认账号登记，未另选时将跟随桌面端"
            } else {
                "已从 Linger 移除此账号配置"
            }
            .into();
        }
        _ => return Err("此设备不支持该账号操作".into()),
    }
    let login = desktop_login();
    let state = commit_with(root, state, check, |state| {
        if action != "remove" {
            return Ok(BoundCounts::default());
        }
        let unbound = unbind_bound_sessions_for_remove(
            store,
            request,
            "静默会话",
            is_running,
            |session| codex_bound_id(session) == Some(id),
            |session| {
                session.extra.remove("chatgptClientAccountBinding");
                session.extra.remove("chatgptNativeRolloutPath");
            },
        )?;
        append_unbind_note(&mut state.note, unbound);
        Ok(unbound)
    })?;
    let refreshed_login = if action == "alignDesktop" { DesktopLogin::current() } else { None };
    // The registry may have changed while the post-save identity check was in
    // flight. Return the freshest revision instead of reporting stale success.
    let state = if action == "alignDesktop" {
        let _authorization = check()?;
        load(root)?
    } else {
        state
    };
    let mut view = if action == "alignDesktop" {
        state.alignment_view(id, refreshed_login.as_ref())
    } else {
        state.view(login)
    };
    attach_account_quotas(root, &state, &mut view);
    attach_bound_counts(&mut view, store, codex_bound_id);
    Ok(view)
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

pub(crate) enum WorkflowChatGptQuota {
    Recovered,
    SwitchTo {
        profile_id: String,
        label: String,
        binding: Value,
        exhausted_id: String,
    },
    AllExhausted {
        reset_at_ms: Option<i64>,
        exhausted_id: Option<String>,
    },
    Unavailable {
        reason: String,
    },
    AccountMismatch {
        reason: String,
    },
}

fn min_reset(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

pub(crate) fn probe_workflow_chatgpt(
    store: &Store,
    current_binding: Option<&Value>,
    model: &str,
    candidates: &mut crate::workflows::types::QuotaCandidates,
    deadline: Instant,
) -> WorkflowChatGptQuota {
    probe_workflow_chatgpt_with(
        store,
        current_binding,
        model,
        &candidates.excluded,
        deadline,
        &mut candidates.source_reset_ms,
        &crate::quota::registered_profile_usage,
    )
}

#[derive(Clone, Debug)]
pub(crate) enum CandidateQueryOutcome {
    SourceRecovered,
    SwitchTo {
        profile_id: String,
        label: String,
        binding: Value,
        exhausted_id: String,
        source_reset_ms: Option<i64>,
    },
    AllExhausted {
        reset_at_ms: Option<i64>,
        exhausted_id: Option<String>,
        source_reset_ms: Option<i64>,
        per_account_resets: HashMap<String, i64>,
    },
    ModelUnavailable {
        reason: String,
    },
    QuotaUnknown {
        reason: String,
    },
    AuthOrIdentityFailed {
        reason: String,
    },
    NoAuthorizedBackup,
}

pub(crate) struct CandidateQueryInput<'a> {
    pub current_binding: Option<&'a Value>,
    pub model: &'a str,
    pub effort: &'a str,
    pub service_tier: &'a str,
    pub allowed_ids: Option<&'a [String]>,
    pub exclude_ids: &'a [String],
    pub exhausted_until: &'a HashMap<String, i64>,
    pub deadline: Instant,
}

fn options_supported_by_usage(usage: &Value, model: &str, effort: &str, service_tier: &str) -> bool {
    if !model.is_empty() && usage["modelAvailable"] != true {
        return false;
    }
    if effort.is_empty() && service_tier.is_empty() {
        return true;
    }
    let Some(models) = usage["models"].as_array() else {
        // When a usage fixture/probe does not return full model option metadata,
        // callers enforce strict catalog validation in `validate_options` before draft creation.
        return true;
    };
    let Some(item) = models.iter().find(|entry| entry["id"] == model) else {
        return model.is_empty();
    };
    if !effort.is_empty()
        && !item["efforts"]
            .as_array()
            .is_some_and(|list| list.iter().any(|e| e["id"] == effort))
    {
        return false;
    }
    if !service_tier.is_empty()
        && !item["params"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["id"] == "serviceTier")
            .any(|p| {
                p["values"]
                    .as_array()
                    .is_some_and(|vals| vals.iter().any(|v| v["value"] == service_tier))
            })
    {
        return false;
    }
    true
}

pub(crate) fn query_chatgpt_candidates(
    store: &Store,
    input: &CandidateQueryInput<'_>,
) -> CandidateQueryOutcome {
    query_chatgpt_candidates_with(store, input, &crate::quota::registered_profile_usage)
}

pub(crate) fn query_chatgpt_candidates_with(
    store: &Store,
    input: &CandidateQueryInput<'_>,
    probe: &impl Fn(&Path, &str, Instant) -> Result<Value, String>,
) -> CandidateQueryOutcome {
    let state = match load(store.dir()) {
        Ok(state) => state,
        Err(reason) => return CandidateQueryOutcome::QuotaUnknown { reason },
    };
    let active = match input.current_binding {
        Some(bound) if bound["unregistered"] == true => {
            return match fallback_single_chatgpt_quota(bound) {
                WorkflowChatGptQuota::Recovered => CandidateQueryOutcome::SourceRecovered,
                WorkflowChatGptQuota::AllExhausted {
                    reset_at_ms,
                    exhausted_id,
                } => CandidateQueryOutcome::AllExhausted {
                    reset_at_ms,
                    exhausted_id,
                    source_reset_ms: reset_at_ms,
                    per_account_resets: HashMap::new(),
                },
                WorkflowChatGptQuota::Unavailable { reason } => {
                    CandidateQueryOutcome::QuotaUnknown { reason }
                }
                WorkflowChatGptQuota::AccountMismatch { reason } => {
                    CandidateQueryOutcome::AuthOrIdentityFailed { reason }
                }
                WorkflowChatGptQuota::SwitchTo { .. } => CandidateQueryOutcome::NoAuthorizedBackup,
            };
        }
        Some(bound) => match bound["id"]
            .as_str()
            .and_then(|id| state.accounts.iter().find(|p| p.id == id))
        {
            Some(profile) if matches_binding(profile, bound) => Some(profile),
            _ => {
                return CandidateQueryOutcome::AuthOrIdentityFailed {
                    reason: "bound_account_unavailable".into(),
                };
            }
        },
        None => None,
    };
    let Some(active) = active else {
        return CandidateQueryOutcome::AuthOrIdentityFailed {
            reason: "original_identity_missing".into(),
        };
    };
    let source = match probe(&active.directory, input.model, input.deadline) {
        Ok(usage) => usage,
        Err(reason) => return CandidateQueryOutcome::QuotaUnknown { reason },
    };
    if let Err(reason) = validate(active, &source) {
        return CandidateQueryOutcome::AuthOrIdentityFailed { reason };
    }
    let now_ms = crate::store::now_ms();
    match capacity(&source, input.model) {
        Availability::Available => CandidateQueryOutcome::SourceRecovered,
        Availability::Unknown => CandidateQueryOutcome::QuotaUnknown {
            reason: "quota_unknown".into(),
        },
        Availability::Exhausted(reset_sec) => {
            let source_reset_ms = reset_sec.map(|s| s.saturating_mul(1000));
            let mut earliest_reset = source_reset_ms;
            let mut per_account_resets = HashMap::new();
            if let Some(ms) = source_reset_ms {
                per_account_resets.insert(active.id.clone(), ms);
            }
            let mut eligible_candidates = 0usize;
            let mut model_incompatible = 0usize;
            let mut unknown_candidates = 0usize;
            let mut exhausted_candidates = 0usize;
            let mut auth_failed_candidates = 0usize;

            for candidate in &state.accounts {
                if Instant::now() >= input.deadline {
                    break;
                }
                if candidate.id == active.id || candidate.account_id == active.account_id {
                    continue;
                }
                if let Some(allowed) = input.allowed_ids {
                    if !allowed.iter().any(|id| id == &candidate.id) {
                        continue;
                    }
                }
                eligible_candidates += 1;
                if let Some(&until) = input.exhausted_until.get(&candidate.id) {
                    if until > now_ms {
                        exhausted_candidates += 1;
                        earliest_reset = min_reset(earliest_reset, Some(until));
                        per_account_resets.insert(candidate.id.clone(), until);
                        continue;
                    }
                }
                let attempt = input.deadline.min(Instant::now() + Duration::from_secs(8));
                let Ok(usage) = probe(&candidate.directory, input.model, attempt) else {
                    unknown_candidates += 1;
                    continue;
                };
                if validate(candidate, &usage).is_err() {
                    auth_failed_candidates += 1;
                    continue;
                }
                match capacity(&usage, input.model) {
                    Availability::Available => {
                        if input.exclude_ids.iter().any(|id| id == &candidate.id) {
                            continue;
                        }
                        if !options_supported_by_usage(
                            &usage,
                            input.model,
                            input.effort,
                            input.service_tier,
                        ) {
                            model_incompatible += 1;
                            continue;
                        }
                        return CandidateQueryOutcome::SwitchTo {
                            profile_id: candidate.id.clone(),
                            label: candidate.label.clone(),
                            binding: json!({
                                "id": candidate.id,
                                "revision": state.revision,
                                "generation": state.generation,
                                "userId": candidate.user_id,
                                "accountId": candidate.account_id,
                                "model": input.model,
                            }),
                            exhausted_id: active.id.clone(),
                            source_reset_ms,
                        };
                    }
                    Availability::Exhausted(cand_reset) => {
                        exhausted_candidates += 1;
                        let ms = cand_reset.map(|s| s.saturating_mul(1000));
                        earliest_reset = min_reset(earliest_reset, ms);
                        if let Some(ms) = ms {
                            per_account_resets.insert(candidate.id.clone(), ms);
                        }
                    }
                    Availability::Unknown => {
                        unknown_candidates += 1;
                    }
                }
            }

            if eligible_candidates == 0 && input.allowed_ids.is_some() {
                return CandidateQueryOutcome::NoAuthorizedBackup;
            }
            if exhausted_candidates == 0 && model_incompatible > 0 && unknown_candidates == 0 {
                return CandidateQueryOutcome::ModelUnavailable {
                    reason: "候选账号均不支持当前模型或推理档位".into(),
                };
            }
            if exhausted_candidates == 0 && auth_failed_candidates > 0 && unknown_candidates == 0 {
                return CandidateQueryOutcome::AuthOrIdentityFailed {
                    reason: "候选账号登录身份已变化或授权失效".into(),
                };
            }
            if exhausted_candidates == 0 && unknown_candidates > 0 && source_reset_ms.is_none() {
                return CandidateQueryOutcome::QuotaUnknown {
                    reason: "备用账号额度暂时无法确认".into(),
                };
            }
            CandidateQueryOutcome::AllExhausted {
                reset_at_ms: earliest_reset,
                exhausted_id: Some(active.id.clone()),
                source_reset_ms,
                per_account_resets,
            }
        }
    }
}

fn probe_workflow_chatgpt_with(
    store: &Store,
    current_binding: Option<&Value>,
    model: &str,
    exclude_ids: &[String],
    deadline: Instant,
    source_reset_ms: &mut Option<i64>,
    probe: &impl Fn(&Path, &str, Instant) -> Result<Value, String>,
) -> WorkflowChatGptQuota {
    let empty_exhausted = HashMap::new();
    let input = CandidateQueryInput {
        current_binding,
        model,
        effort: "",
        service_tier: "",
        allowed_ids: None,
        exclude_ids,
        exhausted_until: &empty_exhausted,
        deadline,
    };
    match query_chatgpt_candidates_with(store, &input, probe) {
        CandidateQueryOutcome::SourceRecovered => WorkflowChatGptQuota::Recovered,
        CandidateQueryOutcome::SwitchTo {
            profile_id,
            label,
            binding,
            exhausted_id,
            source_reset_ms: src_reset,
        } => {
            *source_reset_ms = src_reset;
            WorkflowChatGptQuota::SwitchTo {
                profile_id,
                label,
                binding,
                exhausted_id,
            }
        }
        CandidateQueryOutcome::AllExhausted {
            reset_at_ms,
            exhausted_id,
            source_reset_ms: src_reset,
            ..
        } => {
            *source_reset_ms = src_reset;
            WorkflowChatGptQuota::AllExhausted {
                reset_at_ms,
                exhausted_id,
            }
        }
        CandidateQueryOutcome::ModelUnavailable { .. } | CandidateQueryOutcome::NoAuthorizedBackup => {
            WorkflowChatGptQuota::AllExhausted {
                reset_at_ms: *source_reset_ms,
                exhausted_id: current_binding
                    .and_then(|b| b["id"].as_str())
                    .map(str::to_owned),
            }
        }
        CandidateQueryOutcome::QuotaUnknown { reason } => {
            WorkflowChatGptQuota::Unavailable { reason }
        }
        CandidateQueryOutcome::AuthOrIdentityFailed { reason } => {
            WorkflowChatGptQuota::AccountMismatch { reason }
        }
    }
}

pub(crate) fn task_resume_policy(store: &Store) -> Result<TaskResumePolicy, String> {
    load_task_resume_policy_from_dir(store.dir())
}

pub(crate) fn load_task_resume_policy_from_dir(dir: &Path) -> Result<TaskResumePolicy, String> {
    Ok(load(dir)?.task_resume)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ChatgptAccountOverview {
    pub labels_by_id: HashMap<String, String>,
    pub active_id: Option<String>,
    pub active_label: Option<String>,
}

impl ChatgptAccountOverview {
    pub(crate) fn active_json(&self) -> Value {
        match (&self.active_id, &self.active_label) {
            (Some(id), Some(label)) if !id.is_empty() && !label.is_empty() => {
                json!({ "id": id, "label": label })
            }
            _ => Value::Null,
        }
    }

    pub(crate) fn stamp_session(&self, row: &mut Value) {
        let Some(obj) = row.as_object_mut() else {
            return;
        };
        let is_chatgpt = obj.get("platform").and_then(Value::as_str) == Some("chatgpt")
            || obj.get("id").and_then(Value::as_str).is_some_and(|id| id.starts_with("chatgpt-"));
        if !is_chatgpt {
            return;
        }
        if let Some(bound_id) = obj
            .get(crate::platforms::chatgpt_native::ACCOUNT_BINDING)
            .and_then(|v| v["id"].as_str())
        {
            if let Some(label) = self.labels_by_id.get(bound_id).filter(|s| !s.trim().is_empty()) {
                obj.insert("chatgptBoundAccountLabel".into(), json!(label));
            }
        }
        let active = self.active_json();
        if !active.is_null() {
            obj.insert("chatgptActiveAccount".into(), active);
        }
    }
}

pub(crate) fn chatgpt_account_overview(store: &Store) -> ChatgptAccountOverview {
    use std::sync::{Mutex, OnceLock};
    use std::time::SystemTime;
    type CacheKey = (Option<SystemTime>, u64);
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (CacheKey, ChatgptAccountOverview)>>> = OnceLock::new();

    let path = Client::Codex.registry(store.dir());
    let key: CacheKey = match fs::metadata(&path) {
        Ok(meta) => (meta.modified().ok(), meta.len()),
        Err(_) => return ChatgptAccountOverview::default(),
    };
    let map = CACHE.get_or_init(Default::default);
    if let Ok(guard) = map.lock() {
        if let Some((cached_key, overview)) = guard.get(&path) {
            if *cached_key == key {
                return overview.clone();
            }
        }
    }
    let overview = match load(store.dir()) {
        Ok(state) => {
            let labels_by_id: HashMap<String, String> = state
                .accounts
                .iter()
                .filter(|p| !p.label.trim().is_empty())
                .map(|p| (p.id.clone(), p.label.clone()))
                .collect();
            let active = state
                .active_id
                .as_deref()
                .and_then(|id| state.accounts.iter().find(|p| p.id == id))
                .or_else(|| (state.accounts.len() == 1).then(|| &state.accounts[0]));
            ChatgptAccountOverview {
                labels_by_id,
                active_id: active.map(|p| p.id.clone()),
                active_label: active.map(|p| p.label.clone()),
            }
        }
        Err(_) => ChatgptAccountOverview::default(),
    };
    if let Ok(mut guard) = map.lock() {
        guard.insert(path, (key, overview.clone()));
    }
    overview
}

pub(crate) fn current_chatgpt_profile(store: &Store) -> Result<Option<(String, String, Value)>, String> {
    if switch::blocks_default_changes(store.dir()) {
        return Err("正在切换默认账号，请稍候再操作".into());
    }
    let state = load(store.dir())?;
    let desktop = state.desktop_for_routing();
    let Some(profile) = state.active(desktop.as_ref()) else {
        if state.active_id.is_some() {
            return Err("默认账号记录缺失".into());
        }
        return Ok(None);
    };
    let binding = json!({
        "id": profile.id,
        "revision": state.revision,
        "generation": state.generation,
        "userId": profile.user_id,
        "accountId": profile.account_id,
        "model": "",
    });
    Ok(Some((profile.id.clone(), profile.label.clone(), binding)))
}

pub(crate) fn profile_label_by_id(store: &Store, id: &str) -> Option<String> {
    profile_label_from_dir(store.dir(), id)
}

pub(crate) fn profile_label_from_dir(dir: &Path, id: &str) -> Option<String> {
    load(dir)
        .ok()?
        .accounts
        .into_iter()
        .find(|p| p.id == id)
        .map(|p| p.label)
}

/// Coordinates the new-session default update when BOTH `automatic` and
/// `taskResumePolicy.enabled` are active, avoiding a second redundant probe.
/// Never overwrites a newer manual selection (checks active profile + generation).
pub(crate) fn maybe_update_default_from_recovery(
    store: &Store,
    source_binding: &Value,
    chosen_profile_id: &str,
) -> Result<bool, String> {
    let root = store.dir();
    if switch::blocks_default_changes(root) {
        return Ok(false);
    }
    let mut state = load(root)?;
    if !state.automatic {
        return Ok(false);
    }
    let desktop = state.desktop_for_routing();
    let Some(active) = state.active(desktop.as_ref()) else {
        return Ok(false);
    };
    if !matches_binding(active, source_binding)
        || source_binding["generation"].as_u64() != Some(state.generation)
    {
        return Ok(false);
    }
    let Some(chosen) = state
        .accounts
        .iter()
        .find(|p| p.id == chosen_profile_id && p.account_id != active.account_id)
        .cloned()
    else {
        return Ok(false);
    };
    state.note = format!("额度已用完，后续新静默会话将使用 {}", chosen.label);
    state.activate(&chosen.id);
    commit(root, state, &|| Ok(()))?;
    Ok(true)
}

fn fallback_single_chatgpt_quota(expected: &Value) -> WorkflowChatGptQuota {
    use crate::session_autonomy::{evaluate_account_quota, QuotaDecision};
    let snapshot = match crate::quota::chatgpt_fresh() {
        Ok(value) => value,
        Err(reason) => {
            if reason.contains("未登录") || reason.contains("登录已失效") {
                return WorkflowChatGptQuota::AccountMismatch { reason };
            }
            return WorkflowChatGptQuota::Unavailable { reason };
        }
    };
    if !expected["userId"].as_str().is_some_and(|user| !user.is_empty() && snapshot["userId"] == user) {
        return WorkflowChatGptQuota::AccountMismatch { reason: "account_identity_changed".into() };
    }
    let account = match expected["accountId"].as_str() {
        Some(id) if !id.is_empty() => id,
        _ => return WorkflowChatGptQuota::Unavailable { reason: "quota_account_missing".into() },
    };
    match evaluate_account_quota(&snapshot, account, crate::store::now_ms()) {
        QuotaDecision::Allowed => WorkflowChatGptQuota::Recovered,
        QuotaDecision::Wait { next_at_ms, .. } => WorkflowChatGptQuota::AllExhausted {
            reset_at_ms: Some(next_at_ms),
            exhausted_id: None,
        },
        QuotaDecision::Unknown(reason) => WorkflowChatGptQuota::Unavailable { reason },
        QuotaDecision::AccountMismatch => WorkflowChatGptQuota::AccountMismatch {
            reason: "account_identity_changed".into(),
        },
    }
}

pub(crate) fn exhausted(store: &Store, bound: &Value) -> Result<(), String> {
    if switch::blocks_default_changes(store.dir()) {
        return Ok(());
    }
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
    if switch::blocks_default_changes(store.dir()) {
        return Err("正在切换默认账号，请稍候再创建新会话".into());
    }
    let mut state = load(store.dir())?;
    let desktop = state.desktop_for_routing();
    if state.automatic && !crate::workflows::runtime::creating_step_session() {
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
    #[test]
    fn account_quota_display_does_not_copy_identity_or_raw_limits() {
        let usage = json!({"user_id":"private","account_id":"workspace","raw_limits":{"secret":"not shown"},
            "rate_limit":{"primary_window":{"used_percent":0,"limit_window_seconds":18000,"reset_at":3000},
                "secondary_window":{"used_percent":100,"limit_window_seconds":604800,"reset_at":4000}}});
        let view = display_quota(&usage, 1000);
        assert_eq!(view["primary"]["remainingPercent"], 100.0);
        assert_eq!(view["secondary"]["remainingPercent"], 0.0);
        assert_eq!(view["secondary"]["resetsAt"], 4000);
        assert_eq!(view["checkedAt"], 1000);
        assert!(view.get("raw_limits").is_none() && view.get("user_id").is_none() && view.get("account_id").is_none());
        let invalid = display_quota(&json!({"rate_limit":{"primary_window":{"used_percent":101}}}), 1);
        assert!(invalid["primary"]["remainingPercent"].is_null());
    }

    #[test]
    fn account_quota_current_cache_requires_exact_user_and_workspace() {
        let profile = Profile { id: "test".into(), directory: PathBuf::from("/test"),
            user_id:"u".into(), account_id:"w".into(), label:"label".into() };
        let mut value = json!({"authMode":"chatgpt","userId":"u","accountId":"w","updatedAt":123,
            "primary":{"usedPercent":25,"windowDurationMins":300,"resetsAt":1234}});
        assert_eq!(cached_current_display(&profile,&value).unwrap()["primary"]["remainingPercent"],75.0);
        value["accountId"] = json!("different workspace");
        assert!(cached_current_display(&profile,&value).is_none());
        value["accountId"] = json!("w"); value["userId"] = json!("another user");
        assert!(cached_current_display(&profile,&value).is_none());
        value["userId"] = json!("u"); value["error"] = json!("stale error");
        assert!(cached_current_display(&profile,&value).is_none());
    }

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
    fn manual_alignment_checks_exact_identity_and_reports_changed_login_without_claiming_success() {
        let mut state = Registry::default();
        let a = usage("person", "work", 0);
        let b = usage("other", "work", 0);
        let other_workspace = usage("person", "personal", 0);
        register(&mut state, "A".into(), &a).unwrap();
        register(&mut state, "B".into(), &b).unwrap();
        let a_id = state.accounts[0].id.clone();
        let b_id = state.accounts[1].id.clone();
        state.activate(&a_id);
        let desktop_a = DesktopLogin::from_usage(&a).unwrap();
        let desktop_b = DesktopLogin::from_usage(&b).unwrap();
        let desktop_other = DesktopLogin::from_usage(&other_workspace).unwrap();
        assert!(state.verify_desktop_alignment(&b_id, Some(&desktop_a)).is_err());
        assert!(state.verify_desktop_alignment(&a_id, Some(&desktop_other)).is_err());
        assert!(state.verify_desktop_alignment(&b_id, None).is_err());
        assert_eq!(state.active_id.as_deref(), Some(a_id.as_str()));
        state.verify_desktop_alignment(&b_id, Some(&desktop_b)).unwrap();
        assert_eq!(state.alignment_view(&b_id, Some(&desktop_b))["alignmentVerified"], false);
        state.activate(&b_id);
        assert_eq!(state.alignment_view(&b_id, Some(&desktop_b))["alignmentVerified"], true);
        assert_eq!(state.alignment_view(&b_id, Some(&desktop_a))["alignmentVerified"], false);
        assert_eq!(state.alignment_view(&b_id, None)["alignmentVerified"], false);
        assert_eq!(state.active_id.as_deref(), Some(b_id.as_str()));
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
        }, &|_| false);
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
        handle_codex(&store, &json!({"action":"remove","revision":state.revision,"id":target.id}), true, &|| Ok(()), &|_| false).unwrap();
        assert!(with_chatgpt_binding(&store, &bound, || -> Result<(), String> {
            panic!("removed account must not publish a draft")
        }).is_err());
    }

    #[test]
    fn codex_remove_unbinds_idle_and_deleted_sessions_when_confirmed_and_blocks_running() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().into());
        let mut state = Registry::default();
        register(&mut state, dir.path().into(), &usage("user-u", "workspace-u", 0)).unwrap();
        let target = state.accounts[0].clone();
        let bound = json!({"id":target.id,"userId":target.user_id,"accountId":target.account_id});
        let state = commit(store.dir(), state, &|| Ok(())).unwrap();
        store
            .op_seed_empty_session("chatgpt-live-bound", |row| {
                row.extra.insert("chatgptClientAccountBinding".into(), bound.clone());
                row.extra.insert("chatgptNativeRolloutPath".into(), json!("/private/live/rollout"));
            })
            .unwrap();
        store
            .op_seed_empty_session("chatgpt-deleted-bound", |row| {
                row.extra.insert("chatgptClientAccountBinding".into(), bound.clone());
                row.extra.insert("chatgptNativeRolloutPath".into(), json!("/private/deleted/rollout"));
            })
            .unwrap();
        assert!(store.op_delete_session("chatgpt-deleted-bound").unwrap());

        let listed = handle(&store, json!({"action":"list"}), true).unwrap();
        assert_eq!(listed["accounts"][0]["boundSessions"], json!({"live":1,"deleted":1}));

        // Unconfirmed removal keeps both live and deleted bindings intact.
        let unconfirmed = handle_codex(
            &store,
            &json!({"action":"remove","revision":state.revision,"id":target.id}),
            true,
            &|| Ok(()),
            &|_| false,
        );
        assert!(unconfirmed.unwrap_err().contains("已有静默会话"));
        assert!(chatgpt_profile_directory(&store, &bound).is_ok());

        // Running session blocks even confirmed unbind.
        let running = handle_codex(
            &store,
            &json!({"action":"remove","revision":state.revision,"id":target.id,"confirmUnbind":true,"expectedLive":1,"expectedDeleted":1}),
            true,
            &|| Ok(()),
            &|id| id == "chatgpt-live-bound",
        );
        assert!(running.unwrap_err().contains("正在执行"));
        assert!(chatgpt_profile_directory(&store, &bound).is_ok());

        // Stale upper bound refuses to unbind newly added sessions.
        let stale_expected = handle_codex(
            &store,
            &json!({"action":"remove","revision":state.revision,"id":target.id,"confirmUnbind":true,"expectedLive":0,"expectedDeleted":1}),
            true,
            &|| Ok(()),
            &|_| false,
        );
        assert!(stale_expected.unwrap_err().contains("数量已变化"));

        // Confirmed removal unbinds live + deleted sessions and clears rollout path.
        let removed = handle_codex(
            &store,
            &json!({"action":"remove","revision":state.revision,"id":target.id,"confirmUnbind":true,"expectedLive":1,"expectedDeleted":1}),
            true,
            &|| Ok(()),
            &|_| false,
        )
        .unwrap();
        assert!(removed["accounts"].as_array().unwrap().is_empty());
        assert!(removed["note"].as_str().unwrap().contains("1 个活跃会话、1 个回收站会话"));
        store.read(|data| {
            let live = data.sessions.sessions.iter().find(|s| s.id == "chatgpt-live-bound").unwrap();
            assert!(!live.extra.contains_key("chatgptClientAccountBinding"));
            assert!(!live.extra.contains_key("chatgptNativeRolloutPath"));
            let trashed = data.sessions.deleted_sessions.iter().find(|r| r.session.id == "chatgpt-deleted-bound").unwrap();
            assert!(!trashed.session.extra.contains_key("chatgptClientAccountBinding"));
            assert!(!trashed.session.extra.contains_key("chatgptNativeRolloutPath"));
        });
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
        assert!(matches!(wrong_workspace, Ok(current::Observed::Visible { message, .. }) if message.contains("工作区不一致")));
        assert!(matches!(observe_codex_with(&state, desktop, directory, |_| Err("offline".into())),
            Ok(current::Observed::Visible { message, .. }) if message.contains("无法核验")));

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
        let active = removed["activeId"].as_str().unwrap().to_owned();
        let last = handle(
            &store,
            json!({"action":"remove","revision":removed["revision"],"id":active}),
            false,
        )
        .unwrap();
        assert_eq!(last["activeId"], Value::Null);
        assert_eq!(last["silentDefaultId"], Value::Null);
        assert!(last["accounts"].as_array().unwrap().is_empty());
        assert_eq!(last["automatic"], false);
        fs::remove_file(Client::Codex.registry(&root)).unwrap();
        fs::remove_file(root.join("codex-client-accounts.lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn codex_phone_can_remove_explicit_default_and_clears_quota_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().into());
        let mut state = sample_state();
        let active = state.active_id.clone().unwrap();
        let old_generation = state.generation;
        state.exhausted_id = Some(active.clone());
        state.retry_at = Some(crate::store::now_ms() / 1000 + 3600);
        state.note = ALL_EXHAUSTED.into();
        let saved = commit(store.dir(), state, &|| Ok(())).unwrap();
        let result = handle(
            &store,
            json!({"action":"remove","revision":saved.revision,"id":active}),
            false,
        )
        .unwrap();
        assert_eq!(result["silentDefaultId"], Value::Null);
        assert_eq!(result["exhausted"], false);
        assert_eq!(result["retryAt"], Value::Null);
        assert_eq!(result["automatic"], true);
        let persisted = load(store.dir()).unwrap();
        assert_eq!(persisted.active_id, None);
        assert_eq!(persisted.generation, old_generation + 1);
        assert_eq!(persisted.accounts.len(), 3);
        assert_eq!(persisted.ignored_current.len(), 1);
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
        let mut expected = saved.view(None);
        attach_bound_counts(&mut expected, &store, codex_bound_id);
        assert_eq!(expected, updated);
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

    #[test]
    fn workflow_chatgpt_probe_skips_same_pool_respects_excludes_and_picks_earliest_reset() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-wf-acct-probe-"));
        let store = Store::load(root.clone());
        let state = commit(&root, sample_state(), &|| Ok(())).unwrap();
        let src = &state.accounts[0];
        let cand = &state.accounts[2];
        let backup = &state.accounts[3];
        let now_sec = crate::store::now_ms() / 1000;
        let bound = json!({
            "id": src.id, "revision": state.revision, "generation": state.generation,
            "userId": src.user_id, "accountId": src.account_id, "model": "gpt-5"
        });
        let exhausted = |user: &str, workspace: &str, reset: i64| json!({
            "auth_mode":"chatgpt","user_id":user,"account_id":workspace,
            "email":"same@example.invalid","modelAvailable":true,
            "rate_limit":{"primary_window":{"used_percent":100,"reset_at":reset}}
        });
        let deadline = Instant::now() + Duration::from_secs(10);

        // Switches to candidate (w2), skipping same_pool (w1).
        let mut source_reset = None;
        let switched = probe_workflow_chatgpt_with(&store, Some(&bound), "gpt-5", &[], deadline, &mut source_reset, &|dir, _, _| {
            let name = dir.to_string_lossy();
            Ok(match name.as_ref() {
                "source" => exhausted("source", "w1", now_sec + 7200),
                "same_pool" => usage("same_pool", "w1", 0),
                "candidate" => usage("candidate", "w2", 10),
                _ => usage("backup", "w3", 0),
            })
        });
        assert_eq!(source_reset, Some((now_sec + 7200) * 1000));
        match switched {
            WorkflowChatGptQuota::SwitchTo { profile_id, exhausted_id, .. } => {
                assert_eq!(profile_id, cand.id);
                assert_eq!(exhausted_id, src.id);
            }
            _ => panic!("expected switch to candidate"),
        }

        // Excluding candidate picks backup (w3).
        let switched2 = probe_workflow_chatgpt_with(
            &store, Some(&bound), "gpt-5", std::slice::from_ref(&cand.id), deadline, &mut source_reset,
            &|dir, _, _| {
                Ok(match dir.to_string_lossy().as_ref() {
                    "source" => exhausted("source", "w1", now_sec + 7200),
                    "candidate" => usage("candidate", "w2", 10),
                    "backup" => usage("backup", "w3", 5),
                    _ => usage("same_pool", "w1", 0),
                })
            },
        );
        match switched2 {
            WorkflowChatGptQuota::SwitchTo { profile_id, .. } => assert_eq!(profile_id, backup.id),
            _ => panic!("expected switch to backup"),
        }

        // All exhausted returns earliest reset across accounts.
        let earliest = probe_workflow_chatgpt_with(&store, Some(&bound), "gpt-5", &[], deadline, &mut source_reset, &|dir, _, _| {
            Ok(match dir.to_string_lossy().as_ref() {
                "source" => exhausted("source", "w1", now_sec + 7200),
                "candidate" => exhausted("candidate", "w2", now_sec + 900),
                "backup" => exhausted("backup", "w3", now_sec + 3600),
                _ => exhausted("same_pool", "w1", now_sec + 7200),
            })
        });
        match earliest {
            WorkflowChatGptQuota::AllExhausted { reset_at_ms, exhausted_id } => {
                assert_eq!(reset_at_ms, Some((now_sec + 900) * 1000));
                assert_eq!(exhausted_id.as_deref(), Some(src.id.as_str()));
            }
            _ => panic!("expected all exhausted"),
        }

        fs::remove_file(Client::Codex.registry(&root)).unwrap();
        fs::remove_file(root.join("codex-client-accounts.lock")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
