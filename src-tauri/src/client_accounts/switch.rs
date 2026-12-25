//! Native built-in Codex / ChatGPT client account switching orchestrator.
//!
//! Switches the default Codex home (`$CODEX_HOME` or `~/.codex`) credentials
//! directly using Linger's registered isolated login profiles — with NO external
//! `cockpit-cli` dependency — coordinates safe ChatGPT Desktop shutdown/relaunch,
//! independently verifies desktop + CLI + silent identities, and commits Linger's
//! silent default via CAS (`commit_with`).
//!
//! State machine:
//!   preview -> waiting_idle -> switching -> verifying -> saving_default -> completed
//! Recoverable / terminal outcomes:
//!   completed | desktop_unchanged | partial | unknown | cancelled | failed

use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    capacity, commit_with, desktop_login_matches, load, validate, Availability, DesktopLogin,
    Profile, Registry, STALE,
};
use crate::store::Store;

const SWITCH_STATE_FILE: &str = "codex-account-switch.json";
const SWITCH_LOCK_FILE: &str = "codex-account-switch.lock";
const SWITCH_BACKUP_DIR: &str = "codex-switch-backups";
const PREVIEW_TTL_MS: i64 = 5 * 60 * 1000;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BusySummary {
    pub blocked: bool,
    pub active_windows: usize,
    pub active_tasks: usize,
    pub pending_approvals: usize,
    pub unresolved_sends: usize,
    #[serde(default)]
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DefaultHomeRisk {
    pub risky: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affected_profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affected_profile_label: Option<String>,
    pub affected_live_sessions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SwitchOperation {
    pub operation_id: String,
    pub target_profile_id: String,
    pub target_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_silent_default_id: Option<String>,
    pub expected_revision: u64,
    pub phase: String,
    pub channel: String,
    pub scope: String,
    #[serde(default)]
    pub sync_default_cli: bool,
    #[serde(default)]
    pub allow_restart: bool,
    #[serde(default)]
    pub wait_for_idle: bool,
    #[serde(default)]
    pub cancel_requested: bool,
    #[serde(default)]
    pub external_started: bool,
    #[serde(default)]
    pub desktop_restarted: bool,
    #[serde(default)]
    pub desktop_verified: bool,
    #[serde(default)]
    pub silent_verified: bool,
    #[serde(default)]
    pub default_cli_verified: bool,
    #[serde(default)]
    pub cli_desktop_mismatch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_actual_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_actual_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_actual_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_actual_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_actual_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub busy: BusySummary,
    #[serde(default)]
    pub default_home_risk: DefaultHomeRisk,
    #[serde(default)]
    pub target_exhausted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub expires_at: i64,
}

impl SwitchOperation {
    fn is_terminal(&self) -> bool {
        matches!(
            self.phase.as_str(),
            "completed" | "desktop_unchanged" | "partial" | "cancelled" | "failed"
        )
    }

    fn blocks_new_defaults(&self) -> bool {
        matches!(
            self.phase.as_str(),
            "switching" | "verifying" | "saving_default"
        )
    }

    fn blocks_other_switch(&self) -> bool {
        matches!(
            self.phase.as_str(),
            "waiting_idle" | "switching" | "verifying" | "saving_default" | "unknown"
        )
    }
}

/// Abstracts desktop observation, profile reads, credential swap, and desktop
/// quit/relaunch so production and deterministic unit tests exercise the exact
/// same state machine, locking, backup, verification, and crash-recovery logic.
pub(crate) trait SwitchDriver {
    fn observe_desktop(&self) -> Result<DesktopLogin, String>;
    fn read_profile_usage(&self, directory: &Path, deadline: Instant) -> Result<Value, String>;
    fn default_codex_home(&self) -> Option<PathBuf>;
    fn desktop_capabilities(&self) -> Value;
    fn acquire_relaunch(&self) -> Result<(), String>;
    fn stop_desktop_for_switch(&self) -> Result<bool, String>;
    fn relaunch_desktop_for_switch(&self) -> Result<bool, String>;
    fn apply_native_auth(
        &self,
        store_dir: &Path,
        operation_id: &str,
        target_dir: &Path,
        default_home: &Path,
    ) -> Result<Option<PathBuf>, String>;
    fn desktop_readback_attempts(&self) -> usize {
        1
    }
    fn after_switch_commit(&self, user_id: &str, account_id: &str);
}

struct LiveDriver;

impl SwitchDriver for LiveDriver {
    fn observe_desktop(&self) -> Result<DesktopLogin, String> {
        DesktopLogin::observe()
    }

    fn read_profile_usage(&self, directory: &Path, deadline: Instant) -> Result<Value, String> {
        crate::quota::registered_profile_usage(directory, "", deadline)
    }

    fn default_codex_home(&self) -> Option<PathBuf> {
        super::home(None).ok()
    }

    fn desktop_capabilities(&self) -> Value {
        crate::platforms::chatgpt_desktop::account_switch_capabilities()
    }

    fn acquire_relaunch(&self) -> Result<(), String> {
        let _guard = crate::platforms::chatgpt_desktop::acquire_relaunch_guard()
            .ok_or_else(|| "ChatGPT 桌面端正在重启或修复中，请稍候".to_string())?;
        Ok(())
    }

    fn stop_desktop_for_switch(&self) -> Result<bool, String> {
        crate::platforms::chatgpt_desktop::quit_for_account_switch()
    }

    fn relaunch_desktop_for_switch(&self) -> Result<bool, String> {
        crate::platforms::chatgpt_desktop::relaunch_for_account_switch()
    }

    fn apply_native_auth(
        &self,
        store_dir: &Path,
        operation_id: &str,
        target_dir: &Path,
        default_home: &Path,
    ) -> Result<Option<PathBuf>, String> {
        swap_codex_home_auth(store_dir, operation_id, target_dir, default_home)
    }

    fn desktop_readback_attempts(&self) -> usize {
        // After relaunching ChatGPT Desktop, give Electron a few seconds to hydrate its session.
        12
    }

    fn after_switch_commit(&self, user_id: &str, account_id: &str) {
        crate::quota::refresh_chatgpt_after_account_switch(Some(user_id), Some(account_id));
        crate::bridge::request_state_push();
    }
}

pub(crate) fn is_switch_action(request: &Value) -> bool {
    matches!(
        request["action"].as_str(),
        Some("switchPreview" | "switchAccount" | "switchStatus" | "cancelSwitch")
    )
}

/// Returns true while an active switch operation is executing/verifying/committing
/// and default-account-dependent creations or automatic default mutations should pause.
pub(crate) fn blocks_default_changes(root: &Path) -> bool {
    read_operation(root)
        .ok()
        .flatten()
        .is_some_and(|op| op.blocks_new_defaults())
}

pub(crate) fn active_operation_summary(root: &Path) -> Option<Value> {
    let op = read_operation(root).ok().flatten()?;
    if op.phase == "preview" && crate::store::now_ms() > op.expires_at {
        return None;
    }
    serde_json::to_value(op).ok()
}

fn switch_lock(root: &Path) -> Result<File, String> {
    fs::create_dir_all(root).map_err(|_| "无法创建切换状态目录")?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(SWITCH_LOCK_FILE))
        .map_err(|_| "无法打开切换状态锁")?;
    lock.lock().map_err(|_| "无法锁定切换状态")?;
    Ok(lock)
}

fn read_operation(root: &Path) -> Result<Option<SwitchOperation>, String> {
    match fs::read(root.join(SWITCH_STATE_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| "账号切换状态文件已损坏".into()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err("无法读取账号切换状态".into()),
    }
}

fn write_operation(root: &Path, op: &SwitchOperation) -> Result<(), String> {
    let bytes = serde_json::to_vec(op).map_err(|_| "无法编码账号切换状态")?;
    crate::account_vault::durable_write(&root.join(SWITCH_STATE_FILE), &bytes)?;
    crate::bridge::request_state_push();
    Ok(())
}

fn same_directory(a: &Path, b: &Path) -> bool {
    a == b || same_file::is_same_file(a, b).unwrap_or(false)
}

fn has_valid_auth_json(dir: &Path) -> bool {
    let path = dir.join("auth.json");
    let Ok(bytes) = fs::read(&path) else {
        return false;
    };
    serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| v.is_object())
}

fn write_private_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target.parent().ok_or("无效的目标文件路径")?;
    fs::create_dir_all(parent).map_err(|e| format!("无法创建目录：{e}"))?;
    let tmp = parent.join(format!(
        ".{}.linger-tmp-{}",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("auth"),
        crate::store::gen_id("")
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_res = (|| -> Result<(), String> {
        let mut file = options
            .open(&tmp)
            .map_err(|e| format!("无法创建临时凭证文件：{e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("无法写入凭证内容：{e}"))?;
        file.sync_all()
            .map_err(|e| format!("无法刷新凭证文件：{e}"))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("无法原子替换凭证文件：{err}"));
    }
    Ok(())
}

/// Acquires Codex's own `auth.lock` and `auth.json.lock` (matching `chatgpt_native::AuthLease`),
/// backs up the existing `default_home/auth.json` under `<store_dir>/codex-switch-backups/`,
/// and atomically replaces `default_home/auth.json` with `target_dir/auth.json` without
/// touching `config.toml`, threads, or sqlite state.
pub(crate) fn swap_codex_home_auth(
    store_dir: &Path,
    operation_id: &str,
    target_dir: &Path,
    default_home: &Path,
) -> Result<Option<PathBuf>, String> {
    if same_directory(target_dir, default_home) {
        return Ok(None);
    }
    let target_auth = target_dir.join("auth.json");
    let target_bytes =
        fs::read(&target_auth).map_err(|_| "目标账号目录缺少文件凭证（auth.json），无法直接切换")?;
    let parsed: Value = serde_json::from_slice(&target_bytes)
        .map_err(|_| "目标账号凭证文件（auth.json）格式无效")?;
    if !parsed.is_object() {
        return Err("目标账号凭证文件（auth.json）内容无效".into());
    }

    fs::create_dir_all(default_home).map_err(|e| format!("无法访问默认 Codex 目录：{e}"))?;

    // Respect Codex's file locks (`auth.lock` + `auth.json.lock`) so we never race with
    // an active official CLI login or reset-credit redemption lease.
    let lock_file = |name: &str| -> Result<File, String> {
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts
            .open(default_home.join(name))
            .map_err(|e| format!("无法打开 {name} 锁文件：{e}"))?;
        file.try_lock()
            .map_err(|_| "默认 Codex 凭证当前正被占用，请稍候重试".to_string())?;
        Ok(file)
    };
    let _auth_lock = lock_file("auth.lock")?;
    let _commit_lock = lock_file("auth.json.lock")?;

    let dest_auth = default_home.join("auth.json");
    let backup_path = if dest_auth.is_file() {
        let prev_bytes =
            fs::read(&dest_auth).map_err(|e| format!("无法读取当前默认凭证以创建备份：{e}"))?;
        let backup_dir = store_dir.join(SWITCH_BACKUP_DIR);
        fs::create_dir_all(&backup_dir).map_err(|e| format!("无法创建凭证备份目录：{e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&backup_dir, fs::Permissions::from_mode(0o700));
        }
        let backup = backup_dir.join(format!("{operation_id}-prev-auth.json"));
        write_private_atomic(&backup, &prev_bytes)?;
        Some(backup)
    } else {
        None
    };

    if let Err(err) = write_private_atomic(&dest_auth, &target_bytes) {
        if let Some(ref backup) = backup_path {
            if let Ok(prev) = fs::read(backup) {
                let _ = write_private_atomic(&dest_auth, &prev);
            }
        }
        return Err(err);
    }

    Ok(backup_path)
}

fn collect_busy_summary(store: &Store, is_running: &impl Fn(&str) -> bool) -> BusySummary {
    let active_windows = crate::platforms::chatgpt_desktop::active_window_claim_count();
    let mut active_tasks = 0usize;
    let mut pending_approvals = 0usize;
    let mut unresolved_sends = 0usize;
    let mut reasons = Vec::new();
    if crate::platforms::chatgpt_desktop::window_busy_for_switch() {
        reasons.push("ChatGPT 桌面窗口正在发送、生成或重启中".into());
    }
    store.read(|data| {
        for session in &data.sessions.sessions {
            if session.extra.get("platform").and_then(Value::as_str) != Some("chatgpt") {
                continue;
            }
            let running = is_running(&session.id)
                || crate::platforms::chatgpt_native::is_generating(&session.id)
                || crate::platforms::chatgpt_desktop::is_generating(&session.id);
            if running {
                active_tasks += 1;
            }
            if crate::platforms::chatgpt_decisions::has_pending(&session.id) {
                pending_approvals += 1;
            }
            let unresolved_receipt = session
                .extra
                .get("chatgptNativeReceipt")
                .is_some_and(|r| {
                    r["localStopped"] != true
                        && matches!(r["status"].as_str(), Some("sending" | "unknown" | "accepted"))
                });
            let unresolved_delivery = session
                .extra
                .get("chatgptNativeDeliveries")
                .and_then(Value::as_object)
                .is_some_and(|map| {
                    map.values()
                        .any(|entry| matches!(entry["status"].as_str(), Some("sending" | "unknown")))
                });
            if unresolved_receipt || unresolved_delivery || store.session_change_busy(&session.id) {
                unresolved_sends += 1;
            }
        }
    });
    if active_tasks > 0 {
        reasons.push(format!("有 {active_tasks} 个 ChatGPT 任务正在执行"));
    }
    if pending_approvals > 0 {
        reasons.push(format!("有 {pending_approvals} 项待审批或待确认操作"));
    }
    if unresolved_sends > 0 {
        reasons.push(format!("有 {unresolved_sends} 条未决发送或待核对投递"));
    }
    let blocked = crate::platforms::chatgpt_desktop::window_busy_for_switch()
        || active_windows > 0
        || active_tasks > 0
        || pending_approvals > 0
        || unresolved_sends > 0;
    BusySummary {
        blocked,
        active_windows,
        active_tasks,
        pending_approvals,
        unresolved_sends,
        reasons,
    }
}

fn check_default_home_risk(
    store: &Store,
    state: &Registry,
    target_id: &str,
    default_home: Option<&Path>,
) -> DefaultHomeRisk {
    let Some(default_dir) = default_home else {
        return DefaultHomeRisk::default();
    };
    let Some(other) = state
        .accounts
        .iter()
        .find(|p| p.id != target_id && same_directory(&p.directory, default_dir))
    else {
        return DefaultHomeRisk::default();
    };
    let live_sessions = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|s| {
                s.extra
                    .get("chatgptClientAccountBinding")
                    .and_then(|b| b["id"].as_str())
                    == Some(other.id.as_str())
            })
            .count()
    });
    if live_sessions == 0 {
        return DefaultHomeRisk::default();
    }
    DefaultHomeRisk {
        risky: true,
        affected_profile_id: Some(other.id.clone()),
        affected_profile_label: Some(other.label.clone()),
        affected_live_sessions: live_sessions,
        message: Some(format!(
            "原账号「{}」直接登记了默认 Codex 目录，且仍有 {} 个活跃静默会话绑定到它。直接替换默认目录凭证可能使旧会话失效，请先为原账号使用独立登录配置重新添加。",
            other.label, live_sessions
        )),
    }
}

fn profile_label(state: &Registry, id: Option<&str>) -> Option<String> {
    let id = id?;
    state
        .accounts
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.label.clone())
}

fn desktop_summary(
    state: &Registry,
    desktop: Option<&DesktopLogin>,
) -> (Option<String>, Option<String>) {
    match desktop {
        Some(login) => {
            let matched = state.accounts.iter().find(|p| desktop_login_matches(login, p));
            (
                matched.map(|p| p.id.clone()),
                matched
                    .map(|p| p.label.clone())
                    .or_else(|| login.email.clone()),
            )
        }
        None => (None, None),
    }
}

fn default_cli_identity(
    driver: &impl SwitchDriver,
    state: &Registry,
) -> Option<(Option<String>, String, String, String)> {
    let dir = driver.default_codex_home()?;
    let usage = driver
        .read_profile_usage(&dir, Instant::now() + Duration::from_secs(12))
        .ok()?;
    let (user_id, account_id) = super::identity(&usage).ok()?;
    let matched = state
        .accounts
        .iter()
        .find(|p| p.user_id == user_id && p.account_id == account_id);
    let label = matched
        .map(|p| p.label.clone())
        .or_else(|| usage["email"].as_str().map(str::to_owned))
        .unwrap_or_else(|| user_id.to_owned());
    Some((
        matched.map(|p| p.id.clone()),
        user_id.to_owned(),
        account_id.to_owned(),
        label,
    ))
}

fn target_is_exhausted(usage: &Value) -> bool {
    matches!(capacity(usage, ""), Availability::Exhausted(_))
}

fn observe_desktop_with_retry(
    driver: &impl SwitchDriver,
    target: &Profile,
) -> Result<DesktopLogin, String> {
    let attempts = driver.desktop_readback_attempts().max(1);
    let mut last_err = None;
    let mut last_login = None;
    for idx in 0..attempts {
        match driver.observe_desktop() {
            Ok(login) => {
                if desktop_login_matches(&login, target) {
                    return Ok(login);
                }
                last_login = Some(login);
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
        if idx + 1 < attempts {
            std::thread::sleep(Duration::from_millis(800));
        }
    }
    if let Some(login) = last_login {
        return Ok(login);
    }
    Err(last_err.unwrap_or_else(|| "暂时无法读取 ChatGPT 主窗口身份".into()))
}

pub(crate) fn handle<G>(
    store: &Store,
    request: &Value,
    desktop: bool,
    check: &impl Fn() -> Result<G, String>,
    is_running: &impl Fn(&str) -> bool,
) -> Result<Value, String> {
    handle_with(store, request, desktop, check, is_running, &LiveDriver)
}

pub(crate) fn handle_with<G>(
    store: &Store,
    request: &Value,
    _desktop: bool,
    check: &impl Fn() -> Result<G, String>,
    is_running: &impl Fn(&str) -> bool,
    driver: &impl SwitchDriver,
) -> Result<Value, String> {
    check()?;
    match request["action"].as_str() {
        Some("switchPreview") => preview(store, request, check, is_running, driver),
        Some("switchAccount") => execute(store, request, check, is_running, driver),
        Some("switchStatus") => status(store, request, check, is_running, driver),
        Some("cancelSwitch") => cancel(store, request, check, driver),
        _ => Err("不支持的切换操作".into()),
    }
}

fn preview<G>(
    store: &Store,
    request: &Value,
    check: &impl Fn() -> Result<G, String>,
    is_running: &impl Fn(&str) -> bool,
    driver: &impl SwitchDriver,
) -> Result<Value, String> {
    let root = store.dir();
    let state = load(root)?;
    if let Some(rev) = request["revision"].as_u64() {
        if rev != state.revision {
            return Err(STALE.into());
        }
    }
    let target_id = request["id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("缺少目标账号")?;
    let target = state
        .accounts
        .iter()
        .find(|p| p.id == target_id)
        .ok_or("找不到目标账号")?;

    let now = crate::store::now_ms();
    if let Some(existing) = read_operation(root)? {
        if existing.blocks_other_switch() && existing.target_profile_id != target.id {
            return Err(format!(
                "已有切换至「{}」的操作正在进行，请先等待完成、核对状态或取消后再切换",
                existing.target_label
            ));
        }
    }

    let desktop_login = driver.observe_desktop().ok();
    let (desktop_id, desktop_label) = desktop_summary(&state, desktop_login.as_ref());
    let desktop_matches = desktop_login
        .as_ref()
        .is_some_and(|login| desktop_login_matches(login, target));

    let cli_identity = default_cli_identity(driver, &state);
    let cli_matches = cli_identity
        .as_ref()
        .is_some_and(|(_, uid, aid, _)| uid == &target.user_id && aid == &target.account_id);

    let target_usage = driver
        .read_profile_usage(&target.directory, Instant::now() + Duration::from_secs(15))
        .ok();
    if let Some(ref usage) = target_usage {
        validate(target, usage)?;
    }
    let target_exhausted = target_usage.as_ref().is_some_and(target_is_exhausted);

    let default_home = driver.default_codex_home();
    let default_home_risk =
        check_default_home_risk(store, &state, &target.id, default_home.as_deref());
    let busy = collect_busy_summary(store, is_running);
    let desktop_caps = driver.desktop_capabilities();
    let desktop_running = desktop_caps["running"] == true;
    let desktop_installed = desktop_caps["installed"] == true;
    let relaunch_disabled = desktop_caps["relaunchDisabled"] == true;
    let target_has_file_auth = has_valid_auth_json(&target.directory);

    let already_aligned = desktop_matches && (cli_matches || default_home.is_none());
    let can_native_switch = default_home.is_some()
        && target_has_file_auth
        && !default_home_risk.risky
        && (!desktop_running || !relaunch_disabled);

    let (channel, auto_switch_supported, requires_external, requires_restart) = if already_aligned {
        ("already_matched".to_owned(), true, false, false)
    } else if can_native_switch {
        (
            "native".to_owned(),
            true,
            true,
            desktop_running && desktop_installed,
        )
    } else {
        ("assisted".to_owned(), false, true, false)
    };

    let mut warnings = Vec::new();
    if target_exhausted {
        warnings.push("目标账号当前额度已耗尽，后续自动路由可能选用其他账号。".into());
    }
    if default_home_risk.risky {
        if let Some(ref msg) = default_home_risk.message {
            warnings.push(msg.clone());
        }
    }
    if !already_aligned && !target_has_file_auth {
        warnings.push("目标账号配置目录未包含可切换的文件凭证（auth.json），已回退为辅助切换。".into());
    }
    if channel == "native" && requires_restart {
        warnings.push("切换默认实例将自动重启 ChatGPT 桌面端，切换前会备份原默认凭证。".into());
    }
    if already_aligned && state.active_id.as_deref() != Some(target.id.as_str()) {
        warnings.push("桌面端与默认 Codex 已使用此账号，只需补齐新静默默认，无需重启。".into());
    }

    let op = SwitchOperation {
        operation_id: crate::store::gen_id("switch-"),
        target_profile_id: target.id.clone(),
        target_label: target.label.clone(),
        source_profile_id: desktop_id.clone(),
        source_label: desktop_label.clone(),
        source_silent_default_id: state.active_id.clone(),
        expected_revision: state.revision,
        phase: "preview".into(),
        channel: channel.clone(),
        scope: "desktopAndSilent".into(),
        sync_default_cli: true,
        allow_restart: false,
        wait_for_idle: false,
        cancel_requested: false,
        external_started: false,
        desktop_restarted: false,
        desktop_verified: desktop_matches,
        silent_verified: target_usage.is_some(),
        default_cli_verified: cli_matches,
        cli_desktop_mismatch: false,
        desktop_actual_id: desktop_id,
        desktop_actual_label: desktop_label,
        silent_actual_id: state.active_id.clone(),
        silent_actual_label: profile_label(&state, state.active_id.as_deref()),
        cli_actual_label: cli_identity.map(|(_, _, _, label)| label),
        backup_path: None,
        warnings: warnings.clone(),
        busy: busy.clone(),
        default_home_risk: default_home_risk.clone(),
        target_exhausted,
        message: Some(if already_aligned {
            format!("桌面端和默认 Codex 已登录「{}」，可直接补齐新静默默认。", target.label)
        } else if channel == "native" {
            if requires_restart {
                format!(
                    "将直接切换默认 Codex 凭证至「{}」并重启 ChatGPT 桌面端，完成后独立回读核验。",
                    target.label
                )
            } else {
                format!(
                    "将直接切换默认 Codex 凭证至「{}」并独立回读核验（无需关闭运行中窗口）。",
                    target.label
                )
            }
        } else {
            format!(
                "当前无法自动替换默认凭证：请在 ChatGPT 中手动切换至「{}」，再返回 Linger 重新核对。",
                target.label
            )
        }),
        error: None,
        created_at: now,
        updated_at: now,
        expires_at: now + PREVIEW_TTL_MS,
    };

    let _auth = check()?;
    {
        let _lock = switch_lock(root)?;
        if let Some(existing) = read_operation(root)? {
            if existing.blocks_other_switch() && existing.target_profile_id != target.id {
                return Err(format!(
                    "已有切换至「{}」的操作正在进行，请刷新核对状态",
                    existing.target_label
                ));
            }
        }
        write_operation(root, &op)?;
    }

    Ok(json!({
        "ok": true,
        "operationId": op.operation_id,
        "revision": state.revision,
        "target": {
            "id": target.id,
            "label": target.label,
            "exhausted": target_exhausted,
        },
        "current": {
            "desktopId": op.desktop_actual_id,
            "desktopLabel": op.desktop_actual_label,
            "silentDefaultId": state.active_id,
            "silentDefaultLabel": op.silent_actual_label,
            "cliLabel": op.cli_actual_label,
            "desktopMatchesTarget": desktop_matches,
            "cliMatchesTarget": cli_matches,
        },
        "capabilities": {
            "channel": channel,
            "autoSwitchSupported": auto_switch_supported,
            "requiresExternalSwitch": requires_external,
            "requiresRestart": requires_restart,
            "desktop": desktop_caps,
        },
        "busy": busy,
        "defaultHomeRisk": default_home_risk,
        "warnings": warnings,
        "operation": op,
    }))
}

fn execute<G>(
    store: &Store,
    request: &Value,
    check: &impl Fn() -> Result<G, String>,
    is_running: &impl Fn(&str) -> bool,
    driver: &impl SwitchDriver,
) -> Result<Value, String> {
    let root = store.dir();
    let now = crate::store::now_ms();
    let target_id = request["id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("缺少目标账号")?;
    let revision = request["revision"]
        .as_u64()
        .ok_or("缺少账号列表修订号")?;
    let operation_id = request["operationId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("请先预检再切换账号")?;
    let scope = request["scope"].as_str().unwrap_or("desktopAndSilent");
    if !matches!(scope, "desktopAndSilent" | "silentOnly" | "completeSilentDefault") {
        return Err("无效的切换确认范围".into());
    }
    let wait_for_idle = request["waitForIdle"].as_bool().unwrap_or(false);
    let allow_restart = request["allowRestart"].as_bool().unwrap_or(false);
    let sync_default_cli = request["syncDefaultCli"].as_bool().unwrap_or(true);

    let state = load(root)?;
    let target = state
        .accounts
        .iter()
        .find(|p| p.id == target_id)
        .ok_or("找不到目标账号")?
        .clone();

    // Claim / serialize under switch lock (never holding account registry lock).
    // Check an already-started/completed operation with the same `operationId` BEFORE
    // rejecting on `revision`, because completing the switch itself advances `revision`.
    let mut op = {
        let _lock = switch_lock(root)?;
        let Some(existing) = read_operation(root)? else {
            return Err("预检已过期，请重新发起切换".into());
        };
        if existing.operation_id == operation_id {
            if existing.target_profile_id != target.id {
                return Err("目标账号与预检不一致，请刷新重试".into());
            }
            if existing.phase != "preview" && existing.phase != "waiting_idle" {
                return build_status_response(store, &state, &existing, driver);
            }
            if state.revision != revision {
                return Err(STALE.into());
            }
            if existing.phase == "preview" && now > existing.expires_at {
                return Err("切换预检已过期，请重新预检".into());
            }
            existing
        } else if existing.blocks_other_switch() {
            return Err(format!(
                "已有切换至「{}」的操作正在进行，请刷新核对当前状态",
                existing.target_label
            ));
        } else {
            return Err("预检标识已失效，请重新预检".into());
        }
    };

    op.scope = scope.to_owned();
    op.wait_for_idle = wait_for_idle;
    op.allow_restart = allow_restart;
    op.sync_default_cli = sync_default_cli;

    // Fast path: silent-only or completeSilentDefault.
    if scope == "silentOnly" || scope == "completeSilentDefault" {
        let deadline = Instant::now() + Duration::from_secs(20);
        let usage = driver.read_profile_usage(&target.directory, deadline)?;
        validate(&target, &usage)?;
        if scope == "completeSilentDefault" {
            let live_desktop = driver.observe_desktop().ok();
            let desktop_matches = live_desktop
                .as_ref()
                .is_some_and(|login| desktop_login_matches(login, &target));
            let cli_matches = default_cli_identity(driver, &state)
                .is_some_and(|(_, uid, aid, _)| uid == target.user_id && aid == target.account_id);
            if !desktop_matches && !cli_matches {
                op.phase = "desktop_unchanged".into();
                op.message = Some("桌面端与默认 Codex 当前不是目标账号，未修改静默默认。".into());
                op.updated_at = crate::store::now_ms();
                let _lock = switch_lock(root)?;
                write_operation(root, &op)?;
                return build_status_response(store, &state, &op, driver);
            }
            op.desktop_verified = desktop_matches;
            op.default_cli_verified = cli_matches;
        }
        op.silent_verified = true;
        return commit_silent_default(store, root, &target, &mut op, check, driver);
    }

    // Re-check default CODEX_HOME risk before touching default credentials.
    let default_home = driver.default_codex_home();
    let risk = check_default_home_risk(store, &state, &target.id, default_home.as_deref());
    op.default_home_risk = risk.clone();
    if risk.risky && op.channel == "native" {
        op.phase = "failed".into();
        op.error = risk.message.clone();
        op.message = risk.message;
        op.updated_at = crate::store::now_ms();
        let _lock = switch_lock(root)?;
        write_operation(root, &op)?;
        return build_status_response(store, &state, &op, driver);
    }

    let live_desktop = driver.observe_desktop().ok();
    let desktop_already = live_desktop
        .as_ref()
        .is_some_and(|login| desktop_login_matches(login, &target));
    let cli_already = default_cli_identity(driver, &state)
        .is_some_and(|(_, uid, aid, _)| uid == target.user_id && aid == target.account_id);
    let already_matched = desktop_already && (!sync_default_cli || cli_already || default_home.is_none());

    let desktop_caps = driver.desktop_capabilities();
    let desktop_running = desktop_caps["running"] == true;
    let desktop_installed = desktop_caps["installed"] == true;
    let mut should_check_desktop = desktop_running || live_desktop.is_some();

    if !already_matched {
        // Busy protection check before any external switch or restart.
        let busy = collect_busy_summary(store, is_running);
        op.busy = busy.clone();
        if busy.blocked {
            op.phase = "waiting_idle".into();
            op.message = Some(if wait_for_idle {
                "正在等待当前活跃窗口和任务空闲后再继续切换…".into()
            } else {
                "当前有活跃窗口或任务正在执行，请选择「等待空闲」或「取消」。".into()
            });
            op.updated_at = crate::store::now_ms();
            let _lock = switch_lock(root)?;
            write_operation(root, &op)?;
            return build_status_response(store, &state, &op, driver);
        }

        // Re-check authorization BEFORE any external action.
        check()?;

        if op.channel == "native" {
            let Some(ref home_dir) = default_home else {
                return Err("找不到默认 Codex 配置目录，无法直接切换".into());
            };
            if desktop_running && !allow_restart {
                return Err("ChatGPT 桌面端正在运行，切换默认账号需要重启窗口，请先确认允许重启".into());
            }
            // Acquire relaunch mutex before quitting or modifying default credentials.
            driver.acquire_relaunch()?;

            // Persist `switching` BEFORE stopping desktop or touching default `auth.json`.
            op.phase = "switching".into();
            op.external_started = true;
            op.message = Some(format!("正在切换默认 Codex 凭证至「{}」…", target.label));
            op.updated_at = crate::store::now_ms();
            {
                let _lock = switch_lock(root)?;
                write_operation(root, &op)?;
            }

            // Step 1: Stop ChatGPT Desktop cleanly if running so it releases auth state cleanly.
            let was_running = if desktop_running {
                match driver.stop_desktop_for_switch() {
                    Ok(stopped) => stopped,
                    Err(err) => {
                        op.phase = "unknown".into();
                        op.error = Some(err);
                        op.message = Some("正在核对桌面账号：停止桌面窗口未确认完成，请重新核对状态。".into());
                        op.updated_at = crate::store::now_ms();
                        let _lock = switch_lock(root)?;
                        write_operation(root, &op)?;
                        return reconcile_and_respond(store, root, &mut op, driver);
                    }
                }
            } else {
                false
            };

            // Step 2: Atomically backup & replace default `CODEX_HOME/auth.json`.
            match driver.apply_native_auth(root, &op.operation_id, &target.directory, home_dir) {
                Ok(backup) => {
                    op.backup_path = backup.map(|p| p.to_string_lossy().into_owned());
                }
                Err(err) => {
                    // Credential swap failed (backup restored if needed); relaunch desktop if we stopped it.
                    if was_running {
                        let _ = driver.relaunch_desktop_for_switch();
                    }
                    op.phase = "failed".into();
                    op.error = Some(err.clone());
                    op.message = Some(format!("替换默认凭证失败，已保留原账号：{err}"));
                    op.updated_at = crate::store::now_ms();
                    let _lock = switch_lock(root)?;
                    write_operation(root, &op)?;
                    return build_status_response(store, &load(root)?, &op, driver);
                }
            }

            // Step 3: Relaunch ChatGPT Desktop if it was running (or if installed and restart allowed).
            if was_running || (desktop_installed && allow_restart) {
                should_check_desktop = true;
                op.desktop_restarted = true;
                match driver.relaunch_desktop_for_switch() {
                    Ok(connected) => {
                        if !connected {
                            op.warnings.push("ChatGPT 桌面端已启动但调试连接尚未就绪，正在核对账号。".into());
                        }
                    }
                    Err(err) => {
                        op.phase = "unknown".into();
                        op.error = Some(err);
                        op.message = Some("默认凭证已更新，但重启 ChatGPT 桌面端未确认就绪，请重新核对桌面账号。".into());
                        op.updated_at = crate::store::now_ms();
                        let _lock = switch_lock(root)?;
                        write_operation(root, &op)?;
                        return reconcile_and_respond(store, root, &mut op, driver);
                    }
                }
            }
        } else {
            // Assisted fallback: verify desktop directly without touching files.
            op.phase = "verifying".into();
            op.updated_at = crate::store::now_ms();
            let _lock = switch_lock(root)?;
            write_operation(root, &op)?;
        }
    }

    // Independent verification stage: NEVER trust exit codes or file copy success alone!
    op.phase = "verifying".into();
    op.message = Some(format!("正在独立核对「{}」的桌面、默认 CLI 与静默身份…", target.label));
    op.updated_at = crate::store::now_ms();
    {
        let _lock = switch_lock(root)?;
        if let Some(latest) = read_operation(root)? {
            if latest.operation_id == op.operation_id && latest.cancel_requested {
                op.cancel_requested = true;
            }
        }
        write_operation(root, &op)?;
    }

    // 1. Verify target silent profile via independent usage probe.
    let deadline = Instant::now() + Duration::from_secs(20);
    let silent_usage = driver.read_profile_usage(&target.directory, deadline)?;
    validate(&target, &silent_usage)?;
    op.silent_verified = true;

    // 2. Verify default CLI (`$CODEX_HOME`) identity independently.
    let cli_info = default_cli_identity(driver, &state);
    if let Some((_, ref cli_uid, ref cli_aid, ref cli_label)) = cli_info {
        op.cli_actual_label = Some(cli_label.clone());
        op.default_cli_verified = cli_uid == &target.user_id && cli_aid == &target.account_id;
    }

    // 3. Verify live ChatGPT desktop window identity when desktop is connected/launched or in assisted mode.
    let observed_desktop = if should_check_desktop || op.channel == "assisted" {
        match observe_desktop_with_retry(driver, &target) {
            Ok(login) => Some(login),
            Err(err) => {
                // If desktop wasn't running at all and native CLI succeeded, allow completing CLI + silent with clear note.
                if op.channel == "native" && !op.desktop_restarted && op.default_cli_verified {
                    op.warnings.push("ChatGPT 桌面端当前未运行，已完成默认 Codex CLI 与静默默认切换；下次打开桌面端将使用新账号。".into());
                    None
                } else {
                    op.phase = "unknown".into();
                    op.error = Some(err);
                    op.message = Some("正在核对桌面账号：暂时无法读取 ChatGPT 主窗口身份，请稍后重新核对。".into());
                    op.updated_at = crate::store::now_ms();
                    let _lock = switch_lock(root)?;
                    write_operation(root, &op)?;
                    return build_status_response(store, &load(root)?, &op, driver);
                }
            }
        }
    } else {
        driver.observe_desktop().ok()
    };

    let (actual_desktop_id, actual_desktop_label) = desktop_summary(&state, observed_desktop.as_ref());
    op.desktop_actual_id = actual_desktop_id;
    op.desktop_actual_label = actual_desktop_label.clone();

    let desktop_matches = observed_desktop
        .as_ref()
        .is_some_and(|login| desktop_login_matches(login, &target));
    op.desktop_verified = desktop_matches;

    if let (Some(ref desktop_login), Some((_, ref cli_uid, ref cli_aid, _))) =
        (&observed_desktop, &cli_info)
    {
        op.cli_desktop_mismatch =
            desktop_login.user_id != *cli_uid || desktop_login.account_id != *cli_aid;
        if op.cli_desktop_mismatch {
            op.warnings.push(format!(
                "默认 Codex CLI（{}）与 ChatGPT 桌面端（{}）账号不一致，请注意数据来源。",
                op.cli_actual_label.as_deref().unwrap_or("未知"),
                actual_desktop_label.as_deref().unwrap_or("未知")
            ));
        }
    }

    let primary_verified = if observed_desktop.is_some() {
        desktop_matches && (!sync_default_cli || op.channel != "native" || op.default_cli_verified)
    } else {
        op.channel == "native" && op.default_cli_verified
    };

    if !primary_verified {
        op.phase = "desktop_unchanged".into();
        let shown = actual_desktop_label
            .as_deref()
            .or(op.cli_actual_label.as_deref())
            .unwrap_or("原账号");
        op.message = Some(format!(
            "桌面仍使用「{shown}」，未修改静默默认。可重试切换或另选「仅设为静默默认」。"
        ));
        op.updated_at = crate::store::now_ms();
        let _lock = switch_lock(root)?;
        write_operation(root, &op)?;
        return build_status_response(store, &load(root)?, &op, driver);
    }

    if op.cancel_requested {
        op.phase = "partial".into();
        op.message = Some(format!(
            "已停止后续步骤：客户端默认账号已切至「{}」，静默默认保持不变。",
            target.label
        ));
        op.updated_at = crate::store::now_ms();
        let _lock = switch_lock(root)?;
        write_operation(root, &op)?;
        return build_status_response(store, &load(root)?, &op, driver);
    }

    commit_silent_default(store, root, &target, &mut op, check, driver)
}

fn commit_silent_default<G>(
    store: &Store,
    root: &Path,
    target: &Profile,
    op: &mut SwitchOperation,
    check: &impl Fn() -> Result<G, String>,
    driver: &impl SwitchDriver,
) -> Result<Value, String> {
    op.phase = "saving_default".into();
    op.updated_at = crate::store::now_ms();
    {
        let _lock = switch_lock(root)?;
        write_operation(root, op)?;
    }

    let current_state = load(root)?;
    if current_state.revision != op.expected_revision {
        let actual_silent_id = current_state.active_id.clone();
        let actual_silent_label = profile_label(&current_state, actual_silent_id.as_deref());
        op.silent_actual_id = actual_silent_id.clone();
        op.silent_actual_label = actual_silent_label.clone();
        if actual_silent_id.as_deref() == Some(target.id.as_str()) {
            op.phase = "completed".into();
            op.message = Some(format!("已切换至「{}」。", target.label));
            op.updated_at = crate::store::now_ms();
            let _lock = switch_lock(root)?;
            write_operation(root, op)?;
            driver.after_switch_commit(&target.user_id, &target.account_id);
            return build_status_response(store, &current_state, op, driver);
        }
        // Never silently overwrite a concurrent user choice C!
        op.phase = "partial".into();
        let silent_desc = actual_silent_label.as_deref().unwrap_or("原默认");
        op.message = Some(format!(
            "桌面已切至「{}」，静默默认仍为「{}」。可选择「仅补齐静默默认」或「切回原账号」。",
            target.label, silent_desc
        ));
        op.error = Some(STALE.into());
        op.updated_at = crate::store::now_ms();
        let _lock = switch_lock(root)?;
        write_operation(root, op)?;
        return build_status_response(store, &current_state, op, driver);
    }

    let mut next_state = current_state.clone();
    next_state.note = if op.scope == "silentOnly" {
        format!("后续新静默会话默认使用 {}", target.label)
    } else {
        format!("已切换至 {}", target.label)
    };
    next_state.activate(&target.id);

    match commit_with(root, next_state, check, |_| Ok(Default::default())) {
        Ok(saved) => {
            op.silent_actual_id = saved.active_id.clone();
            op.silent_actual_label = Some(target.label.clone());
            op.phase = "completed".into();
            op.error = None;
            op.message = Some(if op.scope == "silentOnly" {
                format!("已将新静默默认设为「{}」，桌面登录不变。", target.label)
            } else {
                format!("已切换至「{}」。", target.label)
            });
            op.updated_at = crate::store::now_ms();
            {
                let _lock = switch_lock(root)?;
                write_operation(root, op)?;
            }
            driver.after_switch_commit(&target.user_id, &target.account_id);
            build_status_response(store, &saved, op, driver)
        }
        Err(err) => {
            let latest = load(root)?;
            op.silent_actual_id = latest.active_id.clone();
            op.silent_actual_label = profile_label(&latest, latest.active_id.as_deref());
            op.phase = if op.desktop_verified || op.default_cli_verified {
                "partial".into()
            } else {
                "failed".into()
            };
            op.error = Some(err.clone());
            op.message = Some(if op.desktop_verified || op.default_cli_verified {
                format!(
                    "桌面已切至「{}」，静默默认保存失败（仍为「{}」）：{err}",
                    target.label,
                    op.silent_actual_label.as_deref().unwrap_or("原默认")
                )
            } else {
                err
            });
            op.updated_at = crate::store::now_ms();
            let _lock = switch_lock(root)?;
            write_operation(root, op)?;
            build_status_response(store, &latest, op, driver)
        }
    }
}

fn status<G>(
    store: &Store,
    request: &Value,
    check: &impl Fn() -> Result<G, String>,
    is_running: &impl Fn(&str) -> bool,
    driver: &impl SwitchDriver,
) -> Result<Value, String> {
    let root = store.dir();
    let _auth = check()?;
    let state = load(root)?;
    let requested_id = request["operationId"].as_str();
    let Some(mut op) = read_operation(root)? else {
        return Ok(json!({
            "ok": true,
            "operation": Value::Null,
            "revision": state.revision,
        }));
    };
    if let Some(id) = requested_id {
        if op.operation_id != id {
            return Ok(json!({
                "ok": true,
                "operation": op,
                "staleOperation": true,
                "revision": state.revision,
            }));
        }
    }
    if op.phase == "waiting_idle" {
        let busy = collect_busy_summary(store, is_running);
        op.busy = busy;
        op.updated_at = crate::store::now_ms();
        let _lock = switch_lock(root)?;
        write_operation(root, &op)?;
        return build_status_response(store, &state, &op, driver);
    }
    if matches!(
        op.phase.as_str(),
        "switching" | "verifying" | "saving_default" | "unknown"
    ) {
        // Read-only reconciliation after timeout, disconnect, or host restart:
        // NEVER auto-re-switch or repeat restarts.
        return reconcile_and_respond(store, root, &mut op, driver);
    }
    build_status_response(store, &state, &op, driver)
}

fn reconcile_and_respond(
    store: &Store,
    root: &Path,
    op: &mut SwitchOperation,
    driver: &impl SwitchDriver,
) -> Result<Value, String> {
    let state = load(root)?;
    op.silent_actual_id = state.active_id.clone();
    op.silent_actual_label = profile_label(&state, state.active_id.as_deref());
    let target = state.accounts.iter().find(|p| p.id == op.target_profile_id);

    let observed_desktop = driver.observe_desktop().ok();
    let (desktop_id, desktop_label) = desktop_summary(&state, observed_desktop.as_ref());
    op.desktop_actual_id = desktop_id;
    op.desktop_actual_label = desktop_label.clone();

    let cli_info = default_cli_identity(driver, &state);
    if let Some((_, ref uid, ref aid, ref label)) = cli_info {
        op.cli_actual_label = Some(label.clone());
        op.default_cli_verified = target
            .is_some_and(|t| uid == &t.user_id && aid == &t.account_id);
    }

    match (observed_desktop, target) {
        (Some(login), Some(target_profile)) => {
            let desktop_is_target = desktop_login_matches(&login, target_profile);
            let silent_is_target = state.active_id.as_deref() == Some(target_profile.id.as_str());
            op.desktop_verified = desktop_is_target;
            if desktop_is_target && silent_is_target {
                op.phase = "completed".into();
                op.message = Some(format!("已切换至「{}」。", target_profile.label));
            } else if desktop_is_target {
                op.phase = "partial".into();
                let silent_desc = op.silent_actual_label.as_deref().unwrap_or("未设置");
                op.message = Some(format!(
                    "桌面已切至「{}」，静默默认仍为「{}」。可选择「仅补齐静默默认」或「切回原账号」。",
                    target_profile.label, silent_desc
                ));
            } else {
                op.phase = "desktop_unchanged".into();
                let shown = desktop_label.as_deref().unwrap_or("原账号");
                op.message = Some(format!(
                    "桌面仍使用「{shown}」，保留原静默默认。可重试切换或另选「仅设为静默默认」。"
                ));
            }
        }
        (None, _) => {
            op.phase = "unknown".into();
            op.message = Some("正在核对桌面账号：暂时无法读取 ChatGPT 主窗口，请重新核对状态。".into());
        }
        (_, None) => {
            op.phase = "failed".into();
            op.message = Some("目标账号登记已不存在，请刷新账号列表。".into());
        }
    }

    op.updated_at = crate::store::now_ms();
    {
        let _lock = switch_lock(root)?;
        write_operation(root, op)?;
    }
    build_status_response(store, &state, op, driver)
}

fn cancel<G>(
    store: &Store,
    request: &Value,
    check: &impl Fn() -> Result<G, String>,
    driver: &impl SwitchDriver,
) -> Result<Value, String> {
    let root = store.dir();
    let _auth = check()?;
    let operation_id = request["operationId"].as_str();
    let state = load(root)?;
    let mut op = {
        let _lock = switch_lock(root)?;
        let Some(mut existing) = read_operation(root)? else {
            return Ok(json!({"ok": true, "cancelled": true, "operation": Value::Null}));
        };
        if let Some(id) = operation_id {
            if existing.operation_id != id {
                return Err("操作标识已更新，请刷新核对状态".into());
            }
        }
        if existing.is_terminal() {
            return build_status_response(store, &state, &existing, driver);
        }
        existing.cancel_requested = true;
        if matches!(existing.phase.as_str(), "preview" | "waiting_idle") {
            existing.phase = "cancelled".into();
            existing.message = Some("已取消本次账号切换，原账号和静默默认保持不变。".into());
        } else {
            existing.message = Some("已请求取消后续步骤，正在核对当前桌面与静默默认状态。".into());
        }
        existing.updated_at = crate::store::now_ms();
        write_operation(root, &existing)?;
        existing
    };
    if op.phase != "cancelled" {
        return reconcile_and_respond(store, root, &mut op, driver);
    }
    build_status_response(store, &state, &op, driver)
}

fn build_status_response(
    store: &Store,
    state: &Registry,
    op: &SwitchOperation,
    driver: &impl SwitchDriver,
) -> Result<Value, String> {
    let observed = driver.observe_desktop().ok();
    let mut account_view = state.view(observed.as_ref());
    super::attach_account_quotas(store.dir(), state, &mut account_view);
    super::attach_bound_counts(&mut account_view, store, super::codex_bound_id);

    let actions = match op.phase.as_str() {
        "waiting_idle" => json!(["waitForIdle", "cancel"]),
        "desktop_unchanged" => json!(["retry", "silentOnly"]),
        "partial" => json!(["completeSilentDefault", "switchBack"]),
        "unknown" => json!(["recheck"]),
        _ => json!([]),
    };

    Ok(json!({
        "ok": !matches!(op.phase.as_str(), "failed"),
        "operation": op,
        "availableActions": actions,
        "accountsState": account_view,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    struct MockDriver {
        desktop: RefCell<Result<DesktopLogin, String>>,
        usages: RefCell<HashMap<PathBuf, Result<Value, String>>>,
        default_home: RefCell<Option<PathBuf>>,
        desktop_running: Cell<bool>,
        desktop_installed: Cell<bool>,
        stop_calls: Cell<usize>,
        relaunch_calls: Cell<usize>,
        swap_calls: Cell<usize>,
        on_relaunch: RefCell<Option<Box<dyn Fn()>>>,
        commits_notified: Cell<usize>,
    }

    impl MockDriver {
        fn new(desktop: Result<DesktopLogin, String>, default_home: Option<PathBuf>) -> Self {
            Self {
                desktop: RefCell::new(desktop),
                usages: RefCell::new(HashMap::new()),
                default_home: RefCell::new(default_home),
                desktop_running: Cell::new(true),
                desktop_installed: Cell::new(true),
                stop_calls: Cell::new(0),
                relaunch_calls: Cell::new(0),
                swap_calls: Cell::new(0),
                on_relaunch: RefCell::new(None),
                commits_notified: Cell::new(0),
            }
        }
    }

    impl SwitchDriver for MockDriver {
        fn observe_desktop(&self) -> Result<DesktopLogin, String> {
            self.desktop.borrow().clone()
        }
        fn read_profile_usage(&self, directory: &Path, _deadline: Instant) -> Result<Value, String> {
            if let Some(usage) = self.usages.borrow().get(directory) {
                return usage.clone();
            }
            // Dynamically read auth.json from default_home to simulate real Codex CLI readback!
            let auth_path = directory.join("auth.json");
            if let Ok(bytes) = fs::read(auth_path) {
                if let Ok(val) = serde_json::from_slice::<Value>(&bytes) {
                    if let (Some(u), Some(a)) = (val["user_id"].as_str(), val["account_id"].as_str()) {
                        return Ok(usage_for(u, a, 10));
                    }
                }
            }
            Err("no fixture usage".into())
        }
        fn default_codex_home(&self) -> Option<PathBuf> {
            self.default_home.borrow().clone()
        }
        fn desktop_capabilities(&self) -> Value {
            json!({
                "platform": "test",
                "installed": self.desktop_installed.get(),
                "running": self.desktop_running.get(),
                "connected": self.desktop.borrow().is_ok(),
                "relaunchDisabled": false,
                "nativeDirectSwitch": true,
                "assistedSupported": true,
            })
        }
        fn acquire_relaunch(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop_desktop_for_switch(&self) -> Result<bool, String> {
            self.stop_calls.set(self.stop_calls.get() + 1);
            Ok(self.desktop_running.get())
        }
        fn relaunch_desktop_for_switch(&self) -> Result<bool, String> {
            self.relaunch_calls.set(self.relaunch_calls.get() + 1);
            if let Some(ref hook) = *self.on_relaunch.borrow() {
                hook();
            }
            Ok(true)
        }
        fn apply_native_auth(
            &self,
            store_dir: &Path,
            operation_id: &str,
            target_dir: &Path,
            default_home: &Path,
        ) -> Result<Option<PathBuf>, String> {
            self.swap_calls.set(self.swap_calls.get() + 1);
            swap_codex_home_auth(store_dir, operation_id, target_dir, default_home)
        }
        fn after_switch_commit(&self, _user_id: &str, _account_id: &str) {
            self.commits_notified.set(self.commits_notified.get() + 1);
        }
    }

    fn usage_for(user: &str, workspace: &str, used: u8) -> Value {
        json!({
            "auth_mode": "chatgpt",
            "user_id": user,
            "account_id": workspace,
            "email": format!("{user}@example.invalid"),
            "modelAvailable": true,
            "rate_limit": { "primary_window": { "used_percent": used } }
        })
    }

    fn login_for(user: &str, workspace: &str) -> DesktopLogin {
        DesktopLogin {
            user_id: user.into(),
            account_id: workspace.into(),
            email: Some(format!("{user}@example.invalid")),
        }
    }

    fn write_auth(dir: &Path, user: &str, workspace: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("auth.json"),
            json!({"auth_mode":"chatgpt","user_id":user,"account_id":workspace,"tokens":{"access_token":"fixture"}}).to_string(),
        )
        .unwrap();
    }

    fn setup_store() -> (
        tempfile::TempDir,
        Store,
        String,
        String,
        String,
        PathBuf,
        PathBuf,
        PathBuf,
        PathBuf,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().to_owned());
        let default_home = dir.path().join("default-codex");
        let dir_a = dir.path().join("A");
        let dir_b = dir.path().join("B");
        let dir_c = dir.path().join("C");
        write_auth(&default_home, "user-a", "w-a");
        fs::write(default_home.join("config.toml"), "model = \"gpt-5\"\n").unwrap();
        write_auth(&dir_a, "user-a", "w-a");
        write_auth(&dir_b, "user-b", "w-b");
        write_auth(&dir_c, "user-c", "w-c");
        let mut reg = Registry::default();
        super::super::register(&mut reg, dir_a.clone(), &usage_for("user-a", "w-a", 10)).unwrap();
        super::super::register(&mut reg, dir_b.clone(), &usage_for("user-b", "w-b", 20)).unwrap();
        super::super::register(&mut reg, dir_c.clone(), &usage_for("user-c", "w-c", 30)).unwrap();
        let a_id = reg.accounts[0].id.clone();
        let b_id = reg.accounts[1].id.clone();
        let c_id = reg.accounts[2].id.clone();
        reg.activate(&a_id);
        super::super::commit(store.dir(), reg, &|| Ok(())).unwrap();
        (dir, store, a_id, b_id, c_id, default_home, dir_a, dir_b, dir_c)
    }

    #[test]
    fn native_switch_swaps_auth_atomically_preserves_config_restarts_and_verifies() {
        let (_dir, store, _a_id, b_id, _c_id, default_home, dir_a, dir_b, _dir_c) = setup_store();
        let driver = MockDriver::new(Ok(login_for("user-a", "w-a")), Some(default_home.clone()));
        driver.usages.borrow_mut().insert(dir_a, Ok(usage_for("user-a", "w-a", 10)));
        driver.usages.borrow_mut().insert(dir_b, Ok(usage_for("user-b", "w-b", 20)));
        let desktop_ptr: *const RefCell<Result<DesktopLogin, String>> = &driver.desktop;
        *driver.on_relaunch.borrow_mut() = Some(Box::new(move || {
            unsafe { *(*desktop_ptr).borrow_mut() = Ok(login_for("user-b", "w-b")); }
        }));

        let rev = load(store.dir()).unwrap().revision;
        let prev = handle_with(
            &store,
            &json!({"action":"switchPreview","id":b_id,"revision":rev}),
            true,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        assert_eq!(prev["capabilities"]["channel"], "native");
        assert_eq!(prev["capabilities"]["autoSwitchSupported"], true);
        assert_eq!(prev["capabilities"]["requiresRestart"], true);
        let op_id = prev["operationId"].as_str().unwrap();

        // Without allowRestart when desktop is running, refuses cleanly.
        let denied = handle_with(
            &store,
            &json!({"action":"switchAccount","id":b_id,"revision":rev,"operationId":op_id,"allowRestart":false}),
            true,
            &|| Ok(()),
            &|_| false,
            &driver,
        );
        assert!(denied.is_err());
        assert_eq!(driver.swap_calls.get(), 0);

        // With allowRestart=true: quits desktop, backs up & swaps auth.json, relaunches, verifies, commits!
        let res = handle_with(
            &store,
            &json!({"action":"switchAccount","id":b_id,"revision":rev,"operationId":op_id,"allowRestart":true}),
            true,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        assert_eq!(res["operation"]["phase"], "completed");
        assert_eq!(res["operation"]["desktopVerified"], true);
        assert_eq!(res["operation"]["defaultCliVerified"], true);
        assert_eq!(res["operation"]["silentVerified"], true);
        assert_eq!(driver.stop_calls.get(), 1);
        assert_eq!(driver.swap_calls.get(), 1);
        assert_eq!(driver.relaunch_calls.get(), 1);
        assert_eq!(driver.commits_notified.get(), 1);
        assert_eq!(load(store.dir()).unwrap().active_id.as_deref(), Some(b_id.as_str()));

        // Verify default_home/auth.json now has user-b, backup has user-a, config.toml preserved!
        let swapped: Value = serde_json::from_slice(&fs::read(default_home.join("auth.json")).unwrap()).unwrap();
        assert_eq!(swapped["user_id"], "user-b");
        assert_eq!(fs::read_to_string(default_home.join("config.toml")).unwrap(), "model = \"gpt-5\"\n");
        let backup_path = res["operation"]["backupPath"].as_str().unwrap();
        let backed: Value = serde_json::from_slice(&fs::read(backup_path).unwrap()).unwrap();
        assert_eq!(backed["user_id"], "user-a");

        // Duplicate same operationId is idempotent and never swaps again!
        let dup = handle_with(
            &store,
            &json!({"action":"switchAccount","id":b_id,"revision":rev,"operationId":op_id,"allowRestart":true}),
            false,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        assert_eq!(dup["operation"]["phase"], "completed");
        assert_eq!(driver.swap_calls.get(), 1);
    }

    #[test]
    fn native_switch_readback_mismatch_keeps_previous_silent_default() {
        let (_dir, store, a_id, b_id, _c_id, default_home, dir_a, dir_b, _dir_c) = setup_store();
        let driver = MockDriver::new(Ok(login_for("user-a", "w-a")), Some(default_home));
        driver.usages.borrow_mut().insert(dir_a, Ok(usage_for("user-a", "w-a", 10)));
        driver.usages.borrow_mut().insert(dir_b, Ok(usage_for("user-b", "w-b", 20)));
        // Relaunch happens, but desktop still reports user-a!
        let rev = load(store.dir()).unwrap().revision;
        let prev = handle_with(
            &store,
            &json!({"action":"switchPreview","id":b_id,"revision":rev}),
            true,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        let op_id = prev["operationId"].as_str().unwrap();
        let res = handle_with(
            &store,
            &json!({"action":"switchAccount","id":b_id,"revision":rev,"operationId":op_id,"allowRestart":true}),
            false,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        assert_eq!(res["operation"]["phase"], "desktop_unchanged");
        assert_eq!(load(store.dir()).unwrap().active_id.as_deref(), Some(a_id.as_str()));
        assert_eq!(driver.commits_notified.get(), 0);
    }

    #[test]
    fn native_switch_partial_conflict_preserves_concurrent_user_c() {
        let (_dir, store, _a_id, b_id, c_id, default_home, dir_a, dir_b, _dir_c) = setup_store();
        let driver = MockDriver::new(Ok(login_for("user-a", "w-a")), Some(default_home));
        driver.usages.borrow_mut().insert(dir_a, Ok(usage_for("user-a", "w-a", 10)));
        driver.usages.borrow_mut().insert(dir_b, Ok(usage_for("user-b", "w-b", 20)));
        let store_dir = store.dir().to_path_buf();
        let c_clone = c_id.clone();
        let desktop_ptr: *const RefCell<Result<DesktopLogin, String>> = &driver.desktop;
        *driver.on_relaunch.borrow_mut() = Some(Box::new(move || {
            unsafe { *(*desktop_ptr).borrow_mut() = Ok(login_for("user-b", "w-b")); }
            let mut reg = load(&store_dir).unwrap();
            reg.activate(&c_clone);
            super::super::commit(&store_dir, reg, &|| Ok(())).unwrap();
        }));

        let rev = load(store.dir()).unwrap().revision;
        let prev = handle_with(
            &store,
            &json!({"action":"switchPreview","id":b_id,"revision":rev}),
            true,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        let op_id = prev["operationId"].as_str().unwrap();
        let res = handle_with(
            &store,
            &json!({"action":"switchAccount","id":b_id,"revision":rev,"operationId":op_id,"allowRestart":true}),
            false,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        assert_eq!(res["operation"]["phase"], "partial");
        assert_eq!(res["operation"]["silentActualId"], c_id);
        assert_eq!(load(store.dir()).unwrap().active_id.as_deref(), Some(c_id.as_str()));
        assert!(res["availableActions"].as_array().unwrap().contains(&json!("completeSilentDefault")));
    }

    #[test]
    fn switch_already_matched_completes_silent_without_swap_or_restart() {
        let (_dir, store, _a_id, b_id, _c_id, default_home, dir_a, dir_b, _dir_c) = setup_store();
        write_auth(&default_home, "user-b", "w-b");
        let driver = MockDriver::new(Ok(login_for("user-b", "w-b")), Some(default_home));
        driver.usages.borrow_mut().insert(dir_a, Ok(usage_for("user-a", "w-a", 10)));
        driver.usages.borrow_mut().insert(dir_b, Ok(usage_for("user-b", "w-b", 100)));
        let rev = load(store.dir()).unwrap().revision;
        let prev = handle_with(
            &store,
            &json!({"action":"switchPreview","id":b_id,"revision":rev}),
            true,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        assert_eq!(prev["capabilities"]["channel"], "already_matched");
        assert_eq!(prev["capabilities"]["requiresRestart"], false);
        assert_eq!(prev["target"]["exhausted"], true);
        let op_id = prev["operationId"].as_str().unwrap();
        let res = handle_with(
            &store,
            &json!({"action":"switchAccount","id":b_id,"revision":rev,"operationId":op_id}),
            false,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        assert_eq!(res["operation"]["phase"], "completed");
        assert_eq!(driver.swap_calls.get(), 0);
        assert_eq!(driver.relaunch_calls.get(), 0);
        assert_eq!(driver.commits_notified.get(), 1);
        assert_eq!(load(store.dir()).unwrap().active_id.as_deref(), Some(b_id.as_str()));
    }

    #[test]
    fn switch_restart_recovery_reconciles_readonly_without_reswapping() {
        let (_dir, store, _a_id, b_id, c_id, default_home, dir_a, dir_b, _dir_c) = setup_store();
        let driver = MockDriver::new(Err("disconnected".into()), Some(default_home));
        driver.usages.borrow_mut().insert(dir_a, Ok(usage_for("user-a", "w-a", 10)));
        driver.usages.borrow_mut().insert(dir_b, Ok(usage_for("user-b", "w-b", 10)));
        let now = crate::store::now_ms();
        let crashed = SwitchOperation {
            operation_id: "switch-crash-1".into(),
            target_profile_id: b_id.clone(),
            target_label: "user-b@example.invalid".into(),
            expected_revision: 1,
            phase: "switching".into(),
            channel: "native".into(),
            scope: "desktopAndSilent".into(),
            external_started: true,
            created_at: now,
            updated_at: now,
            expires_at: now + PREVIEW_TTL_MS,
            ..Default::default()
        };
        write_operation(store.dir(), &crashed).unwrap();

        assert!(handle_with(
            &store,
            &json!({"action":"switchPreview","id":c_id,"revision":1}),
            false,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .is_err());

        let unknown = handle_with(
            &store,
            &json!({"action":"switchStatus","operationId":"switch-crash-1"}),
            false,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        assert_eq!(unknown["operation"]["phase"], "unknown");
        assert_eq!(driver.swap_calls.get(), 0);

        *driver.desktop.borrow_mut() = Ok(login_for("user-b", "w-b"));
        let partial = handle_with(
            &store,
            &json!({"action":"switchStatus","operationId":"switch-crash-1"}),
            false,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        assert_eq!(partial["operation"]["phase"], "partial");
        assert_eq!(driver.swap_calls.get(), 0);
    }

    #[test]
    fn switch_busy_wait_cancel_and_shared_default_home_protection() {
        let (_dir, store, a_id, b_id, _c_id, _default_home, dir_a, dir_b, _dir_c) = setup_store();
        store
            .op_seed_empty_session("chatgpt-busy-1", |row| {
                row.extra.insert("platform".into(), json!("chatgpt"));
                row.extra
                    .insert("chatgptClientAccountBinding".into(), json!({"id": a_id}));
            })
            .unwrap();
        // Point default_home directly at dir_a (which has a bound session) -> must protect A!
        let driver = MockDriver::new(Ok(login_for("user-a", "w-a")), Some(dir_a.clone()));
        driver.usages.borrow_mut().insert(dir_a, Ok(usage_for("user-a", "w-a", 10)));
        driver.usages.borrow_mut().insert(dir_b, Ok(usage_for("user-b", "w-b", 10)));
        let rev = load(store.dir()).unwrap().revision;
        let prev = handle_with(
            &store,
            &json!({"action":"switchPreview","id":b_id,"revision":rev}),
            true,
            &|| Ok(()),
            &|id| id == "chatgpt-busy-1",
            &driver,
        )
        .unwrap();
        assert_eq!(prev["defaultHomeRisk"]["risky"], true);
        assert_eq!(prev["capabilities"]["channel"], "assisted", "unsafe shared default home must not overwrite auth.json");
        assert_eq!(prev["busy"]["blocked"], true);
        assert_eq!(prev["busy"]["activeTasks"], 1);
        let op_id = prev["operationId"].as_str().unwrap();

        let waiting = handle_with(
            &store,
            &json!({"action":"switchAccount","id":b_id,"revision":rev,"operationId":op_id,"waitForIdle":true}),
            false,
            &|| Ok(()),
            &|id| id == "chatgpt-busy-1",
            &driver,
        )
        .unwrap();
        assert_eq!(waiting["operation"]["phase"], "waiting_idle");

        let cancelled = handle_with(
            &store,
            &json!({"action":"cancelSwitch","operationId":op_id}),
            false,
            &|| Ok(()),
            &|_| false,
            &driver,
        )
        .unwrap();
        assert_eq!(cancelled["operation"]["phase"], "cancelled");
    }
}
