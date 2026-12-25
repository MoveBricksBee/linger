//! Account metadata for Claude Code subscription profiles. Claude owns the
//! credentials and transcripts in each CLAUDE_CONFIG_DIR.
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    append_unbind_note, attach_bound_counts, read_registry, registry_save_error_after_unbind,
    repository_lock, unbind_bound_sessions_for_remove, write_registry, BoundCounts, Client,
    MAX_ACCOUNTS, STALE,
};
use crate::client_account_commands::AccountChild;
use crate::platforms::acp_cli;
use crate::store::Store;
use super::current;

pub(crate) const SESSION_ACCOUNT: &str = "claudeClientAccountId";
pub(crate) const SESSION_CWD: &str = "claudeSessionCwd";
const CLIENT: Client = Client::Claude;
const INVALID_IDENTITY: &str = "无法确认 Claude Code 的订阅账号，请在此配置目录登录后重试";
const CHANGED_IDENTITY: &str = "Claude Code 配置的登录身份已变化，请在此目录中用原账号重新登录";
// Older versions could share credentials across CLAUDE_CONFIG_DIR profiles.
const MIN_VERSION: (u32, u32, u32) = (2, 1, 326);
const UPDATE_REQUIRED: &str = "请升级到 Claude Code 2.1.326 或更新版本后使用多账号";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    email: String,
    org_id: Option<String>,
    organization: Option<String>,
}

impl Identity {
    fn matches(&self, other: &Self) -> bool {
        self.email.eq_ignore_ascii_case(&other.email)
            && self.org_id == other.org_id
            && (self.org_id.is_some() || self.organization == other.organization)
    }

    fn digest(&self) -> String {
        current::identity_digest(CLIENT, (
            self.email.to_ascii_lowercase(),
            &self.org_id,
            self.org_id.is_none().then_some(self.organization.as_deref()).flatten(),
        ))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Profile {
    pub(crate) id: String,
    #[serde(flatten)]
    location: Location,
    identity: Identity,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Location {
    directory: PathBuf,
    #[serde(default)]
    builtin_default: bool,
}

impl Location {
    fn configure(&self, command: &mut Command) {
        // On macOS an explicit .claude path and the built-in default can
        // select different Keychain entries. Reuse how the login was made.
        configure(
            command,
            (!self.builtin_default).then_some(self.directory.as_path()),
        );
    }
}

impl Profile {
    pub(crate) fn directory(&self) -> &Path {
        &self.location.directory
    }

    pub(crate) fn configure(&self, command: &mut Command) {
        self.location.configure(command);
    }

    fn label(&self) -> String {
        match &self.identity.organization {
            Some(org) => format!("{} · {org}", self.identity.email),
            None => self.identity.email.clone(),
        }
    }

    pub(crate) fn verify_cli(&self, executable: &Path, cwd: &Path) -> Result<CliIdentity, String> {
        let identity = observe(executable, &self.location, cwd)?;
        if !self.identity.matches(&identity) {
            return Err(CHANGED_IDENTITY.into());
        }
        Ok(CliIdentity(identity))
    }
}

pub(crate) struct CliIdentity(Identity);

impl CliIdentity {
    pub(crate) fn verify_agent(&self, value: &Value) -> Result<(), String> {
        let account = value["accounts"].as_array().and_then(|accounts| {
            let mut active = accounts.iter().filter(|account| account["active"] == true);
            let account = active.next()?;
            active.next().is_none().then_some(account)
        });
        if value["state"] == "authenticated"
            && account.is_some_and(|account| {
                account
                    .pointer("/_meta/claudeCode/kind")
                    .and_then(Value::as_str)
                    == Some("account")
                    && field(account, "email")
                        .is_some_and(|email| self.0.email.eq_ignore_ascii_case(email))
                    && self
                        .0
                        .organization
                        .as_deref()
                        .is_none_or(|expected| field(account, "organization") == Some(expected))
            })
        {
            return Ok(());
        }
        Err("Claude Code 执行进程未确认所选账号，请检查此配置的登录与工作区设置".into())
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registry {
    revision: u64,
    active_id: Option<String>,
    accounts: Vec<Profile>,
    note: String,
    #[serde(default, skip_serializing_if = "current::Ignored::is_empty")]
    ignored_current: current::Ignored,
}

impl current::Registry for Registry {
    type Profile = Profile;

    fn revision(&self) -> u64 { self.revision }
    fn automatic(&self) -> bool { false }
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

fn observed_profile(path: Option<&str>) -> Result<Profile, String> {
    let executable = executable()?;
    let location = profile_location(path)?;
    let identity = observe(&executable, &location, &location.directory)?;
    Ok(Profile { id: crate::store::gen_id("claude-profile-"), location, identity })
}

fn observe_current(state: &Registry) -> Result<current::Observed<Profile>, String> {
    let profile = observed_profile(None)?;
    if let Some(existing) = state.accounts.iter().find(|p| p.identity.matches(&profile.identity)) {
        return Ok(current::Observed::Registered { id: existing.id.clone(), label: existing.label() });
    }
    if state.accounts.iter().any(|p| {
        same_file::is_same_file(p.directory(), profile.directory()).unwrap_or(false)
    }) {
        return Ok(current::Observed::Visible { label: profile.label(), message: current::DIRECTORY_CHANGED.into() });
    }
    let canonical = dunce::canonicalize(profile.directory()).map_err(|_| "无法打开 Claude Code 配置目录")?;
    Ok(current::Observed::Candidate {
        digest: profile.identity.digest(),
        source: serde_json::to_value((&profile.location, canonical))
            .map_err(|_| "Claude Code 配置目录无法保存")?,
        label: profile.label(),
        profile,
    })
}

impl Registry {
    fn profile(&self, id: &str) -> Result<&Profile, String> {
        self.accounts
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| "找不到 Claude Code 账号配置".into())
    }

    fn view(&self) -> Value {
        let accounts = self
            .accounts
            .iter()
            .map(|p| json!({"id":p.id,"label":p.label()}))
            .collect::<Vec<_>>();
        json!({"clientId":CLIENT.id(),"accounts":accounts,"activeId":self.active_id,
            "revision":self.revision,"note":self.note,
            "capabilities":{"manual":true,"register":true,"login":true,"remove":true,"automatic":false,"reorder":false}})
    }
}

pub(crate) fn active_profile(store: &Store) -> Result<Option<Profile>, String> {
    let state: Registry = read_registry(store.dir(), CLIENT)?;
    state
        .active_id
        .as_deref()
        .map(|id| state.profile(id).cloned())
        .transpose()
}

pub(crate) fn session_profile(store: &Store, id: &str) -> Result<Profile, String> {
    read_registry::<Registry>(store.dir(), CLIENT)?
        .profile(id)
        .cloned()
}

pub(crate) fn with_binding<T>(
    store: &Store,
    profile: &Profile,
    seed: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _lock = repository_lock(store.dir(), CLIENT)?;
    let current = session_profile(store, &profile.id)?;
    if !current.identity.matches(&profile.identity)
        || current.directory() != profile.directory()
        || current.location.builtin_default != profile.location.builtin_default
    {
        return Err("Claude Code 会话账号配置已变化，请重新选择".into());
    }
    seed()
}

pub(super) fn handle<G>(
    store: &Store,
    request: &Value,
    desktop: bool,
    check: &impl Fn() -> Result<G, String>,
    is_running: &impl Fn(&str) -> bool,
) -> Result<Value, String> {
    let root = store.dir();
    if current::is_action(request) {
        return current::handle(root, CLIENT, request, desktop, check, || read_registry(root, CLIENT), observe_current);
    }
    check()?;
    if !desktop && request.get("path").is_some() {
        return Err("请在电脑上登记登录配置".into());
    }
    let mut state: Registry = read_registry(root, CLIENT)?;
    let action = request["action"].as_str().ok_or("缺少账号操作")?;
    if action == "list" {
        let mut view = state.view();
        attach_bound_counts(&mut view, store, |session| {
            session.extra.get(SESSION_ACCOUNT).and_then(Value::as_str)
        });
        let _authorization = check()?;
        return Ok(view);
    }
    if !matches!(action, "select" | "remove") && !(desktop && action == "register") {
        return Err("Claude Code 当前支持手动切换账号，请在电脑上添加配置".into());
    }
    if request["revision"].as_u64() != Some(state.revision) {
        return Err(STALE.into());
    }
    let id = request["id"].as_str().unwrap_or_default();
    match action {
        "register" => {
            let profile = observed_profile(request["path"].as_str())?;
            let same_directory = |p: &Profile| {
                same_file::is_same_file(p.directory(), profile.directory()).unwrap_or(false)
            };
            if let Some(existing) = state
                .accounts
                .iter()
                .find(|p| same_directory(p) || p.identity.matches(&profile.identity))
            {
                if same_directory(existing) && existing.identity.matches(&profile.identity) {
                    check()?;
                    let mut view = state.view();
                    view["note"] = json!("此 Claude Code 账号已登记");
                    return Ok(view);
                }
                return Err("目录或账号已登记，请使用另一份独立登录配置".into());
            }
            if state.accounts.len() >= MAX_ACCOUNTS {
                return Err("已达到账号数量上限".into());
            }
            state.ignored_current.remove(&profile.identity.digest());
            state.accounts.push(profile);
            state.note = "已添加 Claude Code 账号".into();
        }
        "select" => {
            let profile = state.profile(id)?;
            acp_cli::verify_claude_profile(profile.clone(), executable()?)?;
            state.note = format!("新建 Claude Code 会话将使用 {}", profile.label());
            state.active_id = Some(id.to_owned());
        }
        "remove" => {
            let digest = state.profile(id)?.identity.digest();
            let was_active = state.active_id.as_deref() == Some(id);
            if was_active {
                state.active_id = None;
            }
            state.accounts.retain(|profile| profile.id != id);
            state.ignored_current.insert(digest);
            state.note = if was_active {
                "已移除 Claude Code 默认账号登记，请按需重新选择"
            } else {
                "已移除 Claude Code 账号登记"
            }
            .into();
        }
        _ => unreachable!(),
    }
    let _authorization = check()?;
    let _lock = repository_lock(root, CLIENT)?;
    if read_registry::<Registry>(root, CLIENT)?.revision != state.revision {
        return Err(STALE.into());
    }
    let unbound = if action == "remove" {
        let counts = unbind_bound_sessions_for_remove(
            store,
            request,
            "会话",
            is_running,
            |session| session.extra.get(SESSION_ACCOUNT).and_then(Value::as_str) == Some(id),
            |session| {
                session.extra.remove(SESSION_ACCOUNT);
            },
        )?;
        append_unbind_note(&mut state.note, counts);
        counts
    } else {
        BoundCounts::default()
    };
    state.revision = state
        .revision
        .checked_add(1)
        .ok_or("账号列表版本超出上限")?;
    write_registry(root, CLIENT, &state)
        .map_err(|error| registry_save_error_after_unbind(unbound, error))?;
    crate::bridge::request_state_push();
    let mut view = state.view();
    attach_bound_counts(&mut view, store, |session| {
        session.extra.get(SESSION_ACCOUNT).and_then(Value::as_str)
    });
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_accounts_claude_removal_preserves_archived_binding() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-claude-removal-"));
        let store = Store::load(dir.clone());
        let profile = |id: &str| Profile {
            id: id.into(),
            location: Location {
                directory: dir.join(id),
                builtin_default: false,
            },
            identity: Identity {
                email: format!("{id}@example.invalid"),
                org_id: None,
                organization: None,
            },
        };
        let state = Registry {
            revision: 1,
            active_id: Some("active".into()),
            accounts: ["active", "history", "unused"].map(profile).to_vec(),
            note: String::new(),
            ..Default::default()
        };
        write_registry(&dir, CLIENT, &state).unwrap();
        let archived = "claude-archived-registry-test";
        store
            .op_seed_empty_session(archived, |row| {
                row.extra.insert(SESSION_ACCOUNT.into(), json!("history"));
            })
            .unwrap();
        assert!(store.op_delete_session(archived).unwrap());
        let remove = |id, revision, desktop| {
            handle(
                &store,
                &json!({"action":"remove","id":id,"revision":revision}),
                desktop,
                &|| Ok(()),
                &|_| false,
            )
        };
        assert!(remove("history", 1, true).unwrap_err().contains("绑定"));
        assert!(handle(
            &store,
            &json!({"action":"remove","id":"unused","revision":1,"path":"/tmp/x"}),
            false,
            &|| Ok(()),
            &|_| false,
        )
        .is_err());
        let listed = handle(&store, &json!({"action":"list"}), true, &|| Ok(()), &|_| false).unwrap();
        let history_row = listed["accounts"].as_array().unwrap().iter().find(|row| row["id"] == "history").unwrap();
        assert_eq!(history_row["boundSessions"], json!({"live":0,"deleted":1}));
        let view = remove("unused", 1, false).unwrap();
        assert_eq!(view["revision"], 2);
        assert_eq!(view["activeId"], "active");
        assert_eq!(view["accounts"].as_array().unwrap().len(), 2);
        let cleared = remove("active", 2, true).unwrap();
        assert_eq!(cleared["revision"], 3);
        assert_eq!(cleared["activeId"], Value::Null);
        assert_eq!(cleared["accounts"].as_array().unwrap().len(), 1);
        assert!(store.op_restore_session_exact(archived).unwrap());
        assert_eq!(session_profile(&store, "history").unwrap().id, "history");
        store
            .mutate_sessions(|sessions| {
                sessions
                    .sessions
                    .iter_mut()
                    .find(|row| row.id == archived)
                    .unwrap()
                    .extra
                    .insert(SESSION_CWD.into(), json!("/tmp/claude-cwd"));
            })
            .unwrap();
        let running = handle(
            &store,
            &json!({"action":"remove","id":"history","revision":3,"confirmUnbind":true,"expectedLive":1,"expectedDeleted":0}),
            true,
            &|| Ok(()),
            &|id| id == archived,
        );
        assert!(running.unwrap_err().contains("正在执行"));
        let unbound = handle(
            &store,
            &json!({"action":"remove","id":"history","revision":3,"confirmUnbind":true,"expectedLive":1,"expectedDeleted":0}),
            true,
            &|| Ok(()),
            &|_| false,
        )
        .unwrap();
        assert!(unbound["accounts"].as_array().unwrap().is_empty());
        store.read(|data| {
            let row = data.sessions.sessions.iter().find(|row| row.id == archived).unwrap();
            assert!(!row.extra.contains_key(SESSION_ACCOUNT));
            assert_eq!(row.extra.get(SESSION_CWD), Some(&json!("/tmp/claude-cwd")));
        });
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn profile_location(path: Option<&str>) -> Result<Location, String> {
    let explicit = path
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        });
    let builtin_default = explicit.is_none();
    let directory = explicit
        .or_else(|| std::env::home_dir().map(|home| home.join(".claude")))
        .ok_or("找不到默认 Claude Code 配置目录")?;
    if !directory.is_absolute() || !directory.is_dir() {
        return Err("请选择已登录的 Claude Code 配置目录".into());
    }
    Ok(Location {
        directory,
        builtin_default,
    })
}

fn configure(command: &mut Command, directory: Option<&Path>) {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("ANTHROPIC_")
            || upper.starts_with("CLAUDE_CODE_OAUTH_")
            || upper.starts_with("CLAUDE_CODE_USE_")
            || matches!(
                upper.as_str(),
                "CLAUDE_SECURESTORAGE_CONFIG_DIR"
                    | "CLAUDE_CODE_SESSION_ACCESS_TOKEN"
                    | "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR"
                    | "CLAUDE_CODE_REMOTE"
                    | "CLAUDE_CODE_ENTRYPOINT"
            )
        {
            command.env_remove(name);
        }
    }
    match directory {
        Some(directory) => command.env("CLAUDE_CONFIG_DIR", directory),
        None => command.env_remove("CLAUDE_CONFIG_DIR"),
    }
    .env("DISABLE_AUTOUPDATER", "1");
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value[key]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn parse_identity(value: &Value) -> Result<Identity, String> {
    if value["loggedIn"] != true
        || value["authMethod"] != "claude.ai"
        || value["apiProvider"] != "firstParty"
    {
        return Err(INVALID_IDENTITY.into());
    }
    if field(value, "apiKeySource").is_some() {
        return Err(INVALID_IDENTITY.into());
    }
    Ok(Identity {
        email: field(value, "email").ok_or(INVALID_IDENTITY)?.to_owned(),
        org_id: field(value, "orgId").map(str::to_owned),
        organization: field(value, "orgName").map(str::to_owned),
    })
}

pub(crate) fn login_command(executable: &Path, directory: &Path) -> Result<Command, String> {
    let location = Location {
        directory: directory.to_owned(),
        builtin_default: false,
    };
    let status = auth_status(executable, &location, directory)?;
    if status["loggedIn"] != false
        || status["authMethod"] != "none"
        || status["apiProvider"] != "firstParty"
    {
        return Err("新目录未获得独立的 Claude Code 登录环境，请检查 CLI 设置".into());
    }
    let mut command = cli_command(executable);
    location.configure(&mut command);
    command
        .args(["auth", "login", "--claudeai"])
        .stdin(Stdio::piped());
    Ok(command)
}

fn observe(executable: &Path, location: &Location, cwd: &Path) -> Result<Identity, String> {
    parse_identity(&auth_status(executable, location, cwd)?)
}

fn cli_command(executable: &Path) -> Command {
    let mut command = crate::commands::no_window_command(executable);
    #[cfg(test)]
    if let Some(script) = std::env::var_os("LINGER_CLAUDE_ACCOUNT_CLI_FIXTURE") {
        command.arg(script);
    }
    command
}

pub(crate) fn executable() -> Result<PathBuf, String> {
    let executable = acp_cli::claude_executable()?;
    let (status, output) = cli_output(cli_command(&executable).arg("--version"))?;
    let version = String::from_utf8_lossy(&output);
    let parse = || {
        let mut parts = version.split_whitespace().next()?.split('.');
        let result = (
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        );
        parts.next().is_none().then_some(result)
    };
    if !status.success() || !parse().is_some_and(|version| version >= MIN_VERSION) {
        return Err(UPDATE_REQUIRED.into());
    }
    Ok(executable)
}

fn auth_status(executable: &Path, location: &Location, cwd: &Path) -> Result<Value, String> {
    if !location.directory.is_dir() {
        return Err("Claude Code 配置目录不可用".into());
    }
    let mut command = cli_command(executable);
    location.configure(&mut command);
    let (status, output) = cli_output(command.args(["auth", "status", "--json"]).current_dir(cwd))?;
    // auth status returns 1 when signed out, with valid JSON.
    if !matches!(status.code(), Some(0 | 1)) {
        return Err(INVALID_IDENTITY.into());
    }
    let value: Value = serde_json::from_slice(&output).map_err(|_| INVALID_IDENTITY)?;
    let reported = field(&value, "configDirectory").ok_or(UPDATE_REQUIRED)?;
    if !same_file::is_same_file(reported, &location.directory).unwrap_or(false) {
        return Err("Claude Code 实际使用了其他配置目录，请检查 CLI 设置".into());
    }
    if value["loggedIn"].as_bool() != Some(status.success()) {
        return Err(INVALID_IDENTITY.into());
    }
    Ok(value)
}

fn cli_output(command: &mut Command) -> Result<(ExitStatus, Vec<u8>), String> {
    const NO_OUTPUT: &str = "无法读取 Claude Code CLI 状态";
    let mut child = AccountChild::spawn(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .map_err(|_| "无法启动 Claude Code CLI")?;
    let stdout = child.0.stdout.take().ok_or(NO_OUTPUT)?;
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("claude-auth-status".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            let output = stdout.take(65_537).read_to_end(&mut bytes).map(|_| bytes);
            let _ = tx.send(output);
        })
        .map_err(|_| NO_OUTPUT)?;
    let deadline = Instant::now() + Duration::from_secs(12);
    let status = child.wait_until(deadline, "读取 Claude Code CLI 状态超时")?;
    let output = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| NO_OUTPUT)?
        .map_err(|_| NO_OUTPUT)?;
    if output.len() > 65_536 {
        return Err(NO_OUTPUT.into());
    }
    Ok((status, output))
}

fn normalize_reset_ms(value: &Value) -> Option<i64> {
    let raw = value.as_i64().or_else(|| value.as_str()?.parse().ok()).filter(|n| *n > 0)?;
    if raw < 10_000_000_000 {
        raw.checked_mul(1000)
    } else {
        Some(raw)
    }
}

fn sanitize_reason_token(raw: Option<&str>) -> String {
    match raw.map(str::trim).filter(|s| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    }) {
        Some(token) => token.to_owned(),
        None => "rate_limit".into(),
    }
}

/// Inspect only the documented ACP `usage_update` vendor metadata from `claude-agent-acp`.
/// Never match free-form assistant or error prose.
pub(crate) fn rate_limit_from_update(params: &Value) -> Option<(String, Option<i64>)> {
    let update = params.get("update")?;
    if update["sessionUpdate"] != "usage_update" {
        return None;
    }
    let info = update.get("_meta")?.get("_claude/rateLimit")?;
    if info["status"] != "rejected" {
        return None;
    }
    let reason = sanitize_reason_token(info["rateLimitType"].as_str());
    let reset_at_ms = info.get("resetsAt").and_then(normalize_reset_ms);
    Some((reason, reset_at_ms))
}

/// Only structured JSON-RPC error discriminants are trusted for quota classification.
pub(crate) fn exhausted_error(error: &Value) -> Option<(String, Option<i64>)> {
    let data = &error["data"];
    let matched = error["code"].as_i64() == Some(429)
        || ["type", "kind", "code"].iter().any(|field| {
            matches!(
                data[*field].as_str(),
                Some(
                    "rate_limit_error"
                        | "RateLimitExceeded"
                        | "UsageLimitExceeded"
                        | "usage_limit_reached"
                        | "rate_limit_exceeded"
                        | "provider_quota"
                )
            )
        });
    if !matched {
        return None;
    }
    let reason = ["type", "kind", "code"]
        .iter()
        .find_map(|field| data[*field].as_str())
        .map(|s| sanitize_reason_token(Some(s)))
        .unwrap_or_else(|| "rate_limit_exceeded".into());
    let reset_at_ms = data
        .get("resetsAt")
        .or_else(|| data.get("resetAt"))
        .and_then(normalize_reset_ms);
    Some((reason, reset_at_ms))
}

#[cfg(test)]
mod quota_signal_tests {
    use super::*;

    #[test]
    fn claude_quota_signals_require_structured_fields_and_normalize_reset_time() {
        let allowed = json!({
            "update": {
                "sessionUpdate": "usage_update",
                "_meta": { "_claude/rateLimit": { "status": "allowed", "resetsAt": 1800000000 } }
            }
        });
        assert_eq!(rate_limit_from_update(&allowed), None);
        assert_eq!(normalize_reset_ms(&json!("2000000000")), Some(2_000_000_000_000));
        assert_eq!(normalize_reset_ms(&json!("unknown")), None);

        let rejected = json!({
            "update": {
                "sessionUpdate": "usage_update",
                "_meta": { "_claude/rateLimit": { "status": "rejected", "rateLimitType": "five_hour", "resetsAt": 1800000000 } }
            }
        });
        assert_eq!(
            rate_limit_from_update(&rejected),
            Some(("five_hour".into(), Some(1_800_000_000_000)))
        );

        let prose_only = json!({ "code": -32603, "message": "429 rate limit exceeded resetsAt 1800000000" });
        assert_eq!(exhausted_error(&prose_only), None);

        let structured = json!({
            "code": -32003,
            "message": "limit",
            "data": { "type": "rate_limit_error", "resetsAt": 1800001234000_i64 }
        });
        assert_eq!(
            exhausted_error(&structured),
            Some(("rate_limit_error".into(), Some(1_800_001_234_000)))
        );
        assert_eq!(
            exhausted_error(&json!({ "code": 429, "message": "too many requests" })),
            Some(("rate_limit_exceeded".into(), None))
        );
    }
}
