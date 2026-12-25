//! Grok ACP 客户端。懒启动，崩了只影响 `grok-` 会话。

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use base64::Engine;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::grok_file::{self, FileCursor};
use super::grok_map::{self, Mapped};
use super::grok_process::SessionProcess;
use super::{is_grok_id, GROK_SESSION_PREFIX};
use crate::client_accounts::{grok as accounts, managed, Client};
use crate::mirror::MirrorRuntime;
use crate::store::Store;
use crate::wait::WaitState;

/// `initialize` / `session/new` 的上限。`session/prompt` 等整轮结束才返回，
/// 不能共用这个值——真跑一轮编码会远超 45 秒。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(45);
/// prompt 等待期间把已到的正文刷进会话，避免 UI 一直空着。
const PROMPT_FLUSH: Duration = Duration::from_secs(2);
static VERSION_MAINTENANCE: parking_lot::RwLock<()> = parking_lot::RwLock::new(());

pub(crate) fn with_idle_cli<T>(
    store: &Store,
    wait: &WaitState,
    update: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let upgrade = VERSION_MAINTENANCE.try_write();
    let runtimes = initialized_runtimes();
    let mut busy: HashSet<_> = runtimes.iter().flat_map(|runtime| runtime.generating_ids()).collect();
    let active_waits = wait.busy_session_ids();
    let titles = store.read(|data| data.sessions.sessions.iter().filter_map(|session| {
        let grok = is_grok_id(&session.id) || session.extra.get("platform").and_then(Value::as_str) == Some("grok");
        if grok && (busy.contains(&session.id) || active_waits.contains(&session.id)) {
            busy.insert(session.id.clone());
            Some(session.display_title().into_owned())
        } else {
            None
        }
    }).collect::<Vec<_>>());
    if !busy.is_empty() {
        let details = if titles.is_empty() { String::new() } else { format!("（{}）", titles.join("、")) };
        return Err(format!("Grok CLI 还有活跃会话{details}，请在会话结束后更新"));
    }
    let _upgrade = upgrade.ok_or("Grok CLI 正在处理请求，请在操作结束后更新")?;
    for runtime in runtimes {
        runtime.on_agent_exit();
    }
    update()
}

/// 这段助手正文已经在会话里：别再追加一条。
///
/// 一轮 = 最后一条用户消息之后。这一轮里已经有的助手正文（含替换前记住的旧稿）
/// 不再另起一条。用户刚发出去的那句上方如果已经是这句答复，也不抄到下面。
/// 换了一句新答复才另起一条，由 `op_settle_turn_assistant` 落成唯一的一条。
///
/// `replay` 为真（整份 `updates.jsonl` 再灌）：更早轮次里已经落过的全文，
/// 以及被某条助手正文包住的半句，都不再追加。
fn assistant_history_covers(messages: &[crate::store::Message], text: &str, replay: bool) -> bool {
    let plain = crate::wait::plain_user_text(text.trim());
    if plain.is_empty() {
        return true;
    }
    let last_user = messages.iter().rposition(|message| message.role == "user");
    let turn_start = last_user.map(|index| index + 1).unwrap_or(0);
    if messages[turn_start..].iter().any(|message| {
        message.role == "assistant" && crate::store::message_already_shows(message, &plain)
    }) {
        return true;
    }
    if let Some(user_at) = last_user {
        if let Some(previous) = messages[..user_at]
            .iter()
            .rev()
            .find(|message| message.role == "assistant")
        {
            if crate::store::message_shows_same_answer(previous, &plain) {
                return true;
            }
        }
    }
    if !replay {
        return false;
    }
    messages.iter().any(|message| {
        message.role == "assistant" && crate::store::message_already_shows(message, &plain)
    })
}

#[cfg(test)]
fn assistant_text_already_shown(store: &Store, session_id: &str, text: &str, replay: bool) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return true;
    }
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .is_some_and(|session| assistant_history_covers(&session.messages, text, replay))
    })
}

#[cfg(test)]
fn assistant_body_covers(existing: &str, incoming: &str) -> bool {
    let existing = crate::wait::plain_user_text(existing);
    let incoming = crate::wait::plain_user_text(incoming);
    !incoming.is_empty() && (existing == incoming || existing.contains(&incoming))
}

/// `summary.json` 顶层的当前模型和推理档位。缺了就是空串。
pub(crate) fn summary_model_fields(raw: &Value) -> (String, String) {
    let model = raw
        .get("current_model_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let effort = raw
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    (model, effort)
}

/// `~/.grok/models_cache.json` 里能拿来切换的模型。隐藏项跳过。
pub(crate) fn model_catalog_from_cache(raw: &Value) -> Vec<Value> {
    let Some(models) = raw.get("models").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, row) in models {
        let info = row.get("info").unwrap_or(row);
        if info.get("hidden").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let id = info
            .get("id")
            .or_else(|| info.get("model"))
            .and_then(Value::as_str)
            .unwrap_or(key)
            .trim()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let label = info
            .get("name")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .unwrap_or(&id)
            .to_string();
        let supports = info
            .get("supports_reasoning_effort")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let efforts = info
            .get("reasoning_efforts")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let id = item
                            .get("id")
                            .or_else(|| item.get("value"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if id.is_empty() {
                            return None;
                        }
                        let label = item
                            .get("label")
                            .and_then(Value::as_str)
                            .filter(|text| !text.trim().is_empty())
                            .unwrap_or(&id)
                            .to_string();
                        Some(json!({
                            "id": id,
                            "label": label,
                            "default": item.get("default").and_then(Value::as_bool).unwrap_or(false),
                        }))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        out.push(json!({
            "id": id,
            "name": id,
            "label": label,
            "supportsReasoningEffort": supports,
            "efforts": efforts,
        }));
    }
    out
}

/// `session/set_config_option` 的回包。清单或 `{configOptions}` 都认，当前值认 `currentValue` / `value`。
pub(crate) fn config_option_value(raw: &Value, config_id: &str) -> Option<String> {
    let options = raw
        .as_array()
        .cloned()
        .or_else(|| raw.get("configOptions").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let option = options.into_iter().find(|item| {
        item.get("id").and_then(Value::as_str) == Some(config_id)
            || item.get("configId").and_then(Value::as_str) == Some(config_id)
    })?;
    let current = option.get("currentValue").or_else(|| option.get("value"))?;
    current
        .get("value")
        .and_then(Value::as_str)
        .or_else(|| current.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// 已经写进聊天的等待：工具 id → 当时的正文。
/// 一轮里可能连着两次等待。只记最后一次的话，前一次的工具更新对不上号，
/// 会把旧正文再写成一条气泡。

static GLOBAL: OnceLock<Arc<GrokRuntime>> = OnceLock::new();

pub fn global() -> Arc<GrokRuntime> {
    GLOBAL.get_or_init(|| Arc::new(GrokRuntime::new())).clone()
}

fn managed_runtimes() -> &'static Mutex<HashMap<String, Arc<GrokRuntime>>> {
    static RUNTIMES: OnceLock<Mutex<HashMap<String, Arc<GrokRuntime>>>> = OnceLock::new();
    RUNTIMES.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn review_runtime_for_profile(profile: Option<managed::Profile>) -> Result<Arc<GrokRuntime>, String> {
    let runtime = match profile {
        Some(profile) => {
            let directory = accounts::directory(&profile)?.to_owned();
            Arc::new(GrokRuntime::with_home(directory, Some(profile)))
        }
        None => Arc::new(GrokRuntime::new()),
    };
    runtime.set_workflow_readonly();
    Ok(runtime)
}

pub(crate) fn account_runtime(profile: managed::Profile) -> Result<Arc<GrokRuntime>, String> {
    let directory = accounts::directory(&profile)?.to_owned();
    let mut runtimes = managed_runtimes().lock().expect("grok account runtimes");
    if let Some(runtime) = runtimes.get(&profile.id) {
        return Ok(runtime.clone());
    }
    let id = profile.id.clone();
    let runtime = Arc::new(GrokRuntime::with_home(directory, Some(profile)));
    let base = global();
    let inner = base.inner.lock().expect("grok lock");
    if let (Some(app), Some(wait)) = (&inner.app, &inner.wait) {
        runtime.attach(app.clone(), wait.clone());
    }
    runtimes.insert(id, runtime.clone());
    Ok(runtime)
}

pub(crate) fn runtime_for_new(store: &Store) -> Result<Arc<GrokRuntime>, String> {
    managed::active_profile(store, Client::Grok)?.map(account_runtime).transpose()
        .map(|runtime| runtime.unwrap_or_else(global))
}

pub(crate) fn runtime_for_creation(store: &Store, workspace: &str, model: &str) -> Result<Arc<GrokRuntime>, String> {
    managed::profile_for_creation(store, Client::Grok, workspace, model)?.map(account_runtime).transpose()
        .map(|runtime| runtime.unwrap_or_else(global))
}

pub(crate) fn runtime_for_session(store: &Store, id: &str) -> Result<Arc<GrokRuntime>, String> {
    managed::session_profile(store, Client::Grok, id)?.map(account_runtime).transpose()
        .map(|runtime| runtime.unwrap_or_else(global))
}

fn initialized_runtimes() -> Vec<Arc<GrokRuntime>> {
    let runtimes = managed_runtimes().lock().expect("grok account runtimes");
    GLOBAL.get().into_iter().chain(runtimes.values()).cloned().collect()
}

pub(crate) fn runtime_for_id(id: &str) -> Arc<GrokRuntime> {
    initialized_runtimes().into_iter().find(|runtime| {
        runtime.bound_acp(id).is_some() || runtime.is_generating(id) || runtime.tracks_mirror(id)
    }).unwrap_or_else(global)
}

fn merged_runtime_map(read: impl Fn(&GrokRuntime) -> Value) -> Value {
    let mut all = serde_json::Map::new();
    for runtime in initialized_runtimes() {
        if let Value::Object(map) = read(&runtime) { all.extend(map); }
    }
    Value::Object(all)
}

pub(crate) fn live() -> Value { merged_runtime_map(GrokRuntime::live) }
pub fn decision_live_if_initialized() -> Value { merged_runtime_map(GrokRuntime::decision_live) }
pub(crate) fn generating_ids() -> Vec<String> {
    initialized_runtimes().iter().flat_map(|runtime| runtime.generating_ids()).collect()
}

// Handoff probes use an isolated process and never run a prompt or open a login.
pub(crate) fn probe_handoff_account(store: &Store, fresh: bool) -> Result<(), String> {
    type Key = (PathBuf, Option<(String, PathBuf)>);
    type Entry = (Key, std::time::Instant, Result<(), String>);
    static LAST: OnceLock<Mutex<Option<Entry>>> = OnceLock::new();
    let profile = managed::active_profile(store, Client::Grok)?;
    let home = profile.as_ref().map(accounts::directory).transpose()?.map(Path::to_path_buf);
    let key = (
        store.dir().to_path_buf(),
        profile.as_ref().zip(home.as_ref()).map(|(p, dir)| (p.id.clone(), dir.clone())),
    );
    let mut last = LAST.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner());
    if !fresh {
        if let Some((previous, checked, result)) = last.as_ref() {
            if previous == &key && checked.elapsed() < Duration::from_secs(8) {
                return result.clone();
            }
        }
    }
    let runtime = Arc::new(match home {
        Some(dir) => GrokRuntime::with_home(dir, profile),
        None => GrokRuntime::new(),
    });
    let result = runtime.verify_handoff_account();
    runtime.on_agent_exit();
    *last = Some((key, std::time::Instant::now(), result.clone()));
    result
}

pub(crate) fn probe_account(directory: &Path) -> Result<managed::Identity, String> {
    let runtime = Arc::new(GrokRuntime::with_home(directory.to_owned(), None));
    let identity = runtime.read_identity();
    runtime.on_agent_exit();
    identity
}

pub(crate) fn probe_current_account(directory: &Path) -> Result<managed::Identity, String> {
    let runtime = Arc::new(GrokRuntime::with_home(directory.to_owned(), None));
    let identity = (|| {
        runtime.ensure_initialized_for(Duration::from_secs(7))
            .map_err(|_| "无法读取 Grok CLI 登录，请检查安装后重新检测")?;
        let reading = runtime.rpc_wait("_x.ai/auth/info", json!({}), Some(Duration::from_secs(4)), None, None)
            .map_err(|_| "Grok CLI 未返回登录身份，请检查版本或登录后重试")?;
        accounts::identity(&reading)
    })();
    runtime.on_agent_exit();
    identity
}

fn native_status_output(program: &Path, directory: &Path, args: &[&str], deadline: std::time::Instant) -> Result<String, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut output = tempfile::tempfile().map_err(|_| "Grok CLI 状态读取暂不可用")?;
    let mut command = crate::commands::no_window_command(program);
    command.args(args).current_dir(directory).stdin(Stdio::null())
        .stdout(output.try_clone().map_err(|_| "Grok CLI 状态读取暂不可用")?)
        .stderr(Stdio::null()).env("NO_COLOR", "1");
    accounts::configure(&mut command, directory);
    #[cfg(target_os = "macos")]
    prepend_macos_bins(&mut command);
    let mut child = crate::client_account_commands::AccountChild::spawn(&mut command)
        .map_err(|_| "无法启动 Grok CLI，请检查安装")?;
    let status = child.wait_until(deadline, "Grok CLI 登录状态读取超时");
    if status.is_err() {
        crate::host::stop_owned_child(&mut child.0);
        let _ = child.0.wait();
    }
    if !status?.success() { return Err("Grok CLI 未返回登录状态，请检查安装或网络".into()); }
    output.seek(SeekFrom::Start(0)).map_err(|_| "Grok CLI 状态读取暂不可用")?;
    let mut bytes = Vec::new();
    output.take(64 * 1024 + 1).read_to_end(&mut bytes).map_err(|_| "Grok CLI 状态读取暂不可用")?;
    if bytes.len() > 64 * 1024 { return Err("Grok CLI 登录状态格式无法识别".into()); }
    String::from_utf8(bytes).map_err(|_| "Grok CLI 登录状态格式无法识别".into())
}

fn build_help_matches(help: &str) -> bool {
    help.lines().find(|line| !line.trim().is_empty()).is_some_and(|line| line.trim() == "Grok Build TUI")
}

fn native_authenticated(value: &Value) -> bool {
    value["status"] == "authenticated" && value["isAuthenticated"] == true
}

fn clean_email(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim)
        .filter(|email| email.len() <= 254 && email.contains('@') &&
            !email.chars().any(|c| c.is_whitespace() || c.is_control()))
}

fn native_account_email(about: &Value) -> Option<&str> {
    clean_email(about["userEmail"].as_str())
}

fn native_account_email_from_whoami(whoami: &Value) -> Option<&str> {
    clean_email(
        whoami["userInfo"]["email"].as_str()
            .or_else(|| whoami["userEmail"].as_str())
            .or_else(|| whoami["email"].as_str())
    )
}

fn native_account_label(status: &Value, about: &Value, after: &Value) -> Result<String, String> {
    if !native_authenticated(status) || !native_authenticated(after) {
        return Err("Grok CLI 尚未确认浏览器登录状态，请在原生客户端检查".into());
    }
    Ok(native_account_email_from_whoami(status)
        .or_else(|| native_account_email(about))
        .unwrap_or("已登录（邮箱暂不可核验）").to_owned())
}

pub(crate) struct NativeLoginObservation {
    pub(crate) label: String,
    pub(crate) quota: Value,
}

pub(crate) struct NativeDisplayBilling {
    pub(crate) plan: Option<String>,
    pub(crate) percent: Option<i64>,
    pub(crate) cycle_end: Option<String>,
    pub(crate) email: Option<String>,
}

// The unified official CLI returns one weekly included-usage pool. Legacy
// plans have multiple monthly pools; never interpret a single monthly/other
// result as a separate Build, five-hour, or paid-credit percentage.
fn native_usage_snapshot(usage: &Value, now: i64) -> Result<Value, String> {
    if usage["status"] != "ok" || !usage.get("partialFailure").is_some_and(Value::is_null) {
        return Err("原生 Usage 未完整返回额度，请稍后重试或查看官方 Usage".into());
    }
    let plan = usage["plan"].as_str().unwrap_or("").to_ascii_lowercase();
    if usage["period"] != "weekly" || !matches!(plan.as_str(), "plus" | "premium" | "super" | "ultra" | "teams") {
        return Err("当前套餐未提供可核验的统一周额度，请在官方 Usage 或旧套餐 Billing 查看".into());
    }
    let reset = usage["resetsAt"].as_str().and_then(crate::quota::parse_rfc3339_ms)
        .filter(|reset| *reset > now && *reset <= now.saturating_add(8 * 86_400_000))
        .ok_or("原生 Usage 未返回有效的周额度重置时间")?;
    let window = managed::quota_window("共享周额度", &usage["usedPercent"], Some(reset / 1000), Some(604800))
        .ok_or("原生 Usage 未返回有效的使用百分比")?;
    let mut result = managed::observed_quota(vec![window])?;
    result["note"] = json!("Grok Build 与 Grok CLI 共用首方模型周额度；只读展示，不参与账号切换。");
    Ok(result)
}

fn native_display_billing_from_usage(usage: &Value, quota: &Value, email: &str) -> Option<NativeDisplayBilling> {
    if quota["status"] != "observed" { return None; }
    let used = usage["usedPercent"].as_f64()
        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))?;
    let plan = usage["plan"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let cycle_end = usage["resetsAt"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    Some(NativeDisplayBilling {
        plan,
        percent: Some((used.round() as i64).clamp(0, 100)),
        cycle_end,
        email: clean_email(Some(email)).map(str::to_owned),
    })
}

fn native_usage_unavailable(reason: String) -> Value {
    json!({"status":"unavailable","checkedAt":crate::store::now_ms(),"reason":reason})
}

#[cfg(test)]
fn native_same_email(before: &Value, after: &Value) -> bool {
    native_account_email(before).zip(native_account_email(after))
        .is_some_and(|(before, after)| before.eq_ignore_ascii_case(after))
}

fn auth_fingerprint(directory: &Path) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let path = directory.join("auth.json");
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 256 * 1024 { return None; }
    let bytes = std::fs::read(&path).ok()?;
    Some(Sha256::digest(&bytes).into())
}

type BinaryKey = (PathBuf, u64, std::time::SystemTime);

fn binary_key(program: &Path) -> Result<BinaryKey, String> {
    let executable = dunce::canonicalize(program).map_err(|_| "Grok CLI 程序无法核验")?;
    let metadata = std::fs::metadata(&executable).map_err(|_| "Grok CLI 程序无法核验")?;
    Ok((executable, metadata.len(), metadata.modified().map_err(|_| "Grok CLI 程序无法核验")?))
}

fn is_unified_build(program: &Path, bin_key: &BinaryKey, directory: &Path, deadline: std::time::Instant) -> bool {
    static HELP_CACHE: parking_lot::Mutex<Option<(BinaryKey, bool)>> = parking_lot::Mutex::new(None);
    if let Some((cached_key, unified)) = HELP_CACHE.lock().as_ref() {
        if cached_key == bin_key { return *unified; }
    }
    let now = std::time::Instant::now();
    if deadline <= now { return false; }
    let unified = native_status_output(program, directory, &["--help"], deadline.min(now + Duration::from_secs(3)))
        .is_ok_and(|help| build_help_matches(&help));
    *HELP_CACHE.lock() = Some((bin_key.clone(), unified));
    unified
}

pub(crate) fn is_unified_build_installed(directory: &Path) -> bool {
    #[cfg(test)]
    {
        let _ = directory;
        false
    }
    #[cfg(not(test))]
    {
        let Some(program) = installed_program() else { return false; };
        let Ok(bin_key) = binary_key(&program) else { return false; };
        is_unified_build(&program, &bin_key, directory, std::time::Instant::now() + Duration::from_secs(3))
    }
}

// A tiny, display-only cache for the one current native login. Never persist
// the email, mix it with a route, or reuse an observation across identities.
// Serializing these native commands coalesces simultaneous CLI/Build checks;
// auth.json's SHA-256 digest guarantees any login switch invalidates the cache.
type NativeUsageKey = (PathBuf, BinaryKey, Option<[u8; 32]>);
struct NativeUsageCache {
    key: NativeUsageKey,
    unified: bool,
    read_at: std::time::Instant,
    verified_at: std::time::Instant,
    label: String,
    quota: Value,
    display_billing: Option<NativeDisplayBilling>,
}
impl NativeUsageCache {
    fn reusable(&self, key: &NativeUsageKey, unified: bool, now: i64, max_age: Duration) -> bool {
        if max_age.is_zero() || key.2.is_none() || &self.key != key || self.unified != unified {
            return false;
        }
        if self.quota["status"] == "observed" {
            self.read_at.elapsed() < max_age &&
                self.quota["windows"][0]["resetsAt"].as_i64().is_some_and(|reset| reset > now / 1000)
        } else {
            self.read_at.elapsed() < Duration::from_secs(15)
        }
    }
}

const NATIVE_USAGE_TTL: Duration = Duration::from_secs(180);

pub(crate) fn native_login_observation(directory: &Path, build: bool, budget: Duration) -> Result<NativeLoginObservation, String> {
    native_login_observation_inner(directory, build, budget, NATIVE_USAGE_TTL).map(|(obs, _)| obs)
}

pub(crate) fn read_native_display_quota(directory: &Path, force: bool) -> Result<NativeDisplayBilling, String> {
    let max_age = if force { Duration::ZERO } else { Duration::from_secs(150) };
    let (obs, billing) = native_login_observation_inner(directory, false, Duration::from_secs(28), max_age)?;
    if let Some(billing) = billing {
        return Ok(billing);
    }
    let reason = obs.quota["reason"].as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("Grok CLI 未返回可核验的套餐额度，请在官方 /usage 中查看");
    Err(reason.to_owned())
}

fn native_login_observation_inner(
    directory: &Path,
    build: bool,
    budget: Duration,
    max_age: Duration,
) -> Result<(NativeLoginObservation, Option<NativeDisplayBilling>), String> {
    static CACHE: parking_lot::Mutex<Option<NativeUsageCache>> = parking_lot::Mutex::new(None);
    let started = std::time::Instant::now();
    let deadline = started + budget;
    let mut cache = CACHE.try_lock_for(budget)
        .ok_or("正在读取 Grok 原生额度，请稍后重试")?;
    let result = (|| {
        let program = installed_program().ok_or("未找到已安装的 Grok CLI")?;
        if std::time::Instant::now() >= deadline { return Err("Grok CLI 登录状态读取超时".into()); }
        let bin_key = binary_key(&program)?;
        let auth_before = auth_fingerprint(directory);
        let unified = is_unified_build(&program, &bin_key, directory, deadline);
        if build && !unified {
            return Err("已安装的 Grok CLI 未确认是 Grok Build，不能将旧 Cursor 或其他账号作为 Build 登录".into());
        }
        let key: NativeUsageKey = (directory.to_owned(), bin_key.clone(), auth_before);
        // Fast path: when local auth.json and the CLI binary are unchanged and
        // the cached observation is fresh, return immediately without spawning
        // slow network subprocesses.
        if let Some(entry) = cache.as_ref() {
            let allow_coalesce = entry.verified_at >= started && entry.key.0 == key.0 && entry.key.1 == key.1 && entry.unified == unified;
            if entry.reusable(&key, unified, crate::store::now_ms(), max_age) || (allow_coalesce && entry.reusable(&entry.key, unified, crate::store::now_ms(), NATIVE_USAGE_TTL)) {
                let billing = entry.display_billing.as_ref().map(|b| NativeDisplayBilling {
                    plan: b.plan.clone(), percent: b.percent, cycle_end: b.cycle_end.clone(), email: b.email.clone(),
                });
                return Ok((NativeLoginObservation { label: entry.label.clone(), quota: entry.quota.clone() }, billing));
            }
        }
        let run = |args: &[&str], max: Duration| {
            let now = std::time::Instant::now();
            if deadline <= now { return Err("Grok CLI 登录状态读取超时".to_owned()); }
            native_status_output(&program, directory, args, deadline.min(now + max))
        };
        let read = |args: &[&str], max: Duration| serde_json::from_str::<Value>(&run(args, max)?)
            .map_err(|_| "Grok CLI 状态格式无法识别".to_owned());
        let short = Duration::from_secs(8);
        // Run whoami and usage concurrently in a single phase so cold refresh
        // latency equals max(whoami, usage) instead of whoami + usage + whoami.
        let (whoami, usage_raw) = if unified {
            std::thread::scope(|scope| {
                let usage_job = scope.spawn(|| read(&["usage", "--json"], Duration::from_secs(19)));
                let whoami = read(&["whoami", "--format", "json"], short);
                let usage_raw = usage_job.join().map_err(|_| "原生 Usage 读取失败，请稍后重试".to_owned());
                (whoami, Some(usage_raw))
            })
        } else {
            (read(&["whoami", "--format", "json"], short), None)
        };
        let whoami = whoami?;
        if !native_authenticated(&whoami) {
            return Err("Grok CLI 尚未确认浏览器登录状态，请在原生客户端检查".into());
        }
        let mut about = Value::Null;
        let email = match native_account_email_from_whoami(&whoami) {
            Some(email) => Some(email.to_owned()),
            None => {
                about = read(&["about", "--format", "json"], short).unwrap_or(Value::Null);
                native_account_email(&about).map(str::to_owned)
            }
        };
        // Post-call verification: when auth.json is present, checking its
        // SHA-256 digest and binary metadata proves identity stability in <1ms.
        // Without auth.json, fall back to a second whoami read.
        let bin_after = binary_key(&program)?;
        if auth_before.is_some() {
            if auth_fingerprint(directory) != auth_before || bin_after != bin_key {
                return Err("Grok CLI 当前登录或程序已变化，请重新检测".into());
            }
        } else {
            let after = read(&["whoami", "--format", "json"], short)?;
            if !native_authenticated(&after) || bin_after != bin_key {
                return Err("Grok CLI 当前登录或程序已变化，请重新检测".into());
            }
            if let Some(ref before_email) = email {
                if let Some(after_email) = native_account_email_from_whoami(&after) {
                    if !before_email.eq_ignore_ascii_case(after_email) {
                        return Err("Grok CLI 当前登录已变化，请重新检测".into());
                    }
                }
            }
        }
        let Some(email) = email else {
            *cache = None;
            let label = native_account_label(&whoami, &about, &whoami)?;
            return Ok((NativeLoginObservation {
                label,
                quota: native_usage_unavailable("账号邮箱暂不可核验，不读取或匹配额度".into()),
            }, None));
        };
        if !unified {
            *cache = None;
            return Ok((NativeLoginObservation {
                label: email,
                quota: native_usage_unavailable("当前 Grok CLI 版本未确认统一周额度，请在原生客户端查看".into()),
            }, None));
        }
        let now = crate::store::now_ms();
        let (quota, display_billing) = match usage_raw {
            Some(Ok(Ok(usage))) => match native_usage_snapshot(&usage, now) {
                Ok(snapshot) => {
                    let billing = native_display_billing_from_usage(&usage, &snapshot, &email);
                    (snapshot, billing)
                }
                Err(reason) => (native_usage_unavailable(reason), None),
            },
            _ => (native_usage_unavailable("原生 Usage 读取失败或超时，请稍后重试".into()), None),
        };
        let verified_at = std::time::Instant::now();
        // A reset may occur while the status commands are running. Never show
        // a previous-cycle value as a fresh observation.
        let (quota, display_billing) = if quota["status"] == "observed" &&
            !quota["windows"][0]["resetsAt"].as_i64().is_some_and(|reset| reset > crate::store::now_ms() / 1000) {
            *cache = None;
            (native_usage_unavailable("周额度已到重置时间，请重新读取".into()), None)
        } else {
            let cached_billing = display_billing.as_ref().map(|b| NativeDisplayBilling {
                plan: b.plan.clone(), percent: b.percent, cycle_end: b.cycle_end.clone(), email: b.email.clone(),
            });
            *cache = Some(NativeUsageCache {
                key,
                unified,
                read_at: verified_at,
                verified_at,
                label: email.clone(),
                quota: quota.clone(),
                display_billing: cached_billing,
            });
            (quota, display_billing)
        };
        Ok((NativeLoginObservation { label: email, quota }, display_billing))
    })();
    if result.is_err() { *cache = None; }
    result
}

#[cfg(test)]
mod native_login_tests {
    use super::*;

    #[test]
    fn official_build_help_is_not_legacy_cursor() {
        assert!(build_help_matches("Grok Build TUI\n\nUsage: grok [OPTIONS]"));
        assert!(!build_help_matches("Cursor CLI\nUsage: cursor"));
        assert!(!build_help_matches("Grok CLI\nGrok Build TUI"));
    }

    #[test]
    fn native_login_is_display_only_and_omits_unverified_email() {
        let status = json!({"status":"authenticated","isAuthenticated":true});
        let status_with_email = json!({"status":"authenticated","isAuthenticated":true,"userInfo":{"email":" whoami@example.invalid ","userId":123}});
        let signed_out = json!({"status":"unauthenticated","isAuthenticated":false});
        let about = json!({"userEmail":" Test@example.invalid "});
        assert_eq!(native_account_label(&status_with_email, &Value::Null, &status_with_email).unwrap(), "whoami@example.invalid");
        assert_eq!(native_account_label(&status, &about, &status).unwrap(), "Test@example.invalid");
        assert_eq!(native_account_label(&status, &Value::Null, &status).unwrap(), "已登录（邮箱暂不可核验）");
        assert!(native_account_label(&signed_out, &about, &status).is_err());
        assert!(native_account_label(&status, &about, &signed_out).is_err());
        assert!(native_account_label(&json!({"isAuthenticated":true}), &about, &status).is_err());
    }

    fn weekly_usage() -> Value {
        json!({"status":"ok","plan":"Premium","period":"weekly","usedPercent":28.5,
            "resetsAt":"2026-12-26T18:40:16Z","partialFailure":null,
            "payAsYouGo":{"mode":"unlimited","usedCents":987654}})
    }

    #[test]
    fn current_native_weekly_usage_only_projects_verified_percentage_and_reset() {
        let now = crate::quota::parse_rfc3339_ms("2026-12-24T18:00:00Z").unwrap();
        let quota = native_usage_snapshot(&weekly_usage(), now).unwrap();
        assert_eq!(quota["status"], "observed");
        assert_eq!(quota["windows"].as_array().unwrap().len(), 1);
        assert_eq!(quota["windows"][0]["label"], "共享周额度");
        assert_eq!(quota["windows"][0]["remainingPercent"], 71.5);
        assert_eq!(quota["windows"][0]["durationSeconds"], 604800);
        assert_eq!(quota["windows"][0]["resetsAt"],
            crate::quota::parse_rfc3339_ms("2026-12-26T18:40:16Z").unwrap()/1000);
        assert!(quota.get("payAsYouGo").is_none());
        assert!(quota["note"].as_str().unwrap().contains("不参与账号切换"));
        let billing = native_display_billing_from_usage(&weekly_usage(), &quota, "native@example.invalid").unwrap();
        assert_eq!(billing.plan.as_deref(), Some("Premium"));
        assert_eq!(billing.percent, Some(29));
        assert_eq!(billing.cycle_end.as_deref(), Some("2026-12-26T18:40:16Z"));
        assert_eq!(billing.email.as_deref(), Some("native@example.invalid"));
        let mut empty = weekly_usage();
        empty["usedPercent"] = json!(0);
        assert_eq!(native_usage_snapshot(&empty, now).unwrap()["windows"][0]["remainingPercent"], 100.0);
    }

    #[test]
    fn current_native_usage_rejects_partial_invalid_or_unverified_pools() {
        let now = crate::quota::parse_rfc3339_ms("2026-12-24T18:00:00Z").unwrap();
        for (key, invalid) in [
            ("status", json!("unavailable")), ("partialFailure", json!({"billing":"failed"})),
            ("usedPercent", json!(-1)), ("usedPercent", json!(101)),
            ("usedPercent", json!("28.5")), ("usedPercent", Value::Null),
            ("period", json!("monthly")), ("plan", json!("Pro")),
            ("resetsAt", json!("invalid")), ("resetsAt", json!("2026-12-23T18:00:00Z")),
            ("resetsAt", json!("2027-01-20T18:00:00Z")),
        ] {
            let mut data = weekly_usage();
            data[key] = invalid;
            assert!(native_usage_snapshot(&data, now).is_err(), "must reject {key}");
        }
        let mut missing = weekly_usage();
        missing.as_object_mut().unwrap().remove("partialFailure");
        assert!(native_usage_snapshot(&missing, now).is_err());
    }

    #[test]
    fn native_usage_identity_and_cache_never_cross_accounts_or_reset() {
        let email = json!({"userEmail":"native@example.invalid"});
        assert!(native_same_email(&email, &json!({"userEmail":"NATIVE@example.invalid"})));
        assert!(!native_same_email(&email, &json!({"userEmail":"other@example.invalid"})));
        assert!(!native_same_email(&email, &json!({"userEmail":null})));
        assert!(!native_same_email(&Value::Null, &Value::Null));
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(auth_fingerprint(dir.path()), None);
        std::fs::write(dir.path().join("auth.json"), b"{\"a\":1}").unwrap();
        let fp1 = auth_fingerprint(dir.path()).unwrap();
        std::fs::write(dir.path().join("auth.json"), b"{\"a\":2}").unwrap();
        let fp2 = auth_fingerprint(dir.path()).unwrap();
        assert_ne!(fp1, fp2);

        let now = crate::quota::parse_rfc3339_ms("2026-12-24T18:00:00Z").unwrap();
        let bin: BinaryKey = (PathBuf::from("/fixture/grok"), 123, std::time::UNIX_EPOCH);
        let key: NativeUsageKey = (dir.path().to_owned(), bin.clone(), Some(fp1));
        let mut cache = NativeUsageCache {
            key: key.clone(),
            unified: true,
            read_at: std::time::Instant::now(),
            verified_at: std::time::Instant::now(),
            label: "native@example.invalid".into(),
            quota: native_usage_snapshot(&weekly_usage(), now).unwrap(),
            display_billing: None,
        };
        assert!(cache.reusable(&key, true, now, NATIVE_USAGE_TTL));
        assert!(!cache.reusable(&key, true, now, Duration::ZERO), "forced refresh bypasses cache");
        assert!(!cache.reusable(&key, false, now, NATIVE_USAGE_TTL));
        let other_auth: NativeUsageKey = (dir.path().to_owned(), bin.clone(), Some(fp2));
        assert!(!cache.reusable(&other_auth, true, now, NATIVE_USAGE_TTL), "changed auth.json invalidates cache immediately");
        let missing_auth: NativeUsageKey = (dir.path().to_owned(), bin, None);
        assert!(!cache.reusable(&missing_auth, true, now, NATIVE_USAGE_TTL), "missing auth.json never uses fast cache");
        assert!(!cache.reusable(&key, true, crate::quota::parse_rfc3339_ms("2026-12-26T18:40:16Z").unwrap(), NATIVE_USAGE_TTL));
        cache.read_at = std::time::Instant::now() - Duration::from_secs(181);
        assert!(!cache.reusable(&key, true, now, NATIVE_USAGE_TTL));
    }

    #[cfg(unix)]
    #[test]
    fn native_status_probe_is_bounded() {
        let directory = tempfile::tempdir().unwrap();
        let result = native_status_output(
            Path::new("/bin/sh"), directory.path(), &["-c", "sleep 30"],
            std::time::Instant::now() + Duration::from_millis(150),
        );
        assert!(result.unwrap_err().contains("超时"));
    }
}

pub(crate) fn read_billing_display(directory: &Path, expected: Option<&managed::Profile>) -> Result<(Value, managed::Identity), String> {
    let runtime = Arc::new(GrokRuntime::with_home(directory.to_owned(), None));
    let result = (|| {
        let deadline = std::time::Instant::now() + Duration::from_secs(16);
        let budget = || deadline.checked_duration_since(std::time::Instant::now()).ok_or("Grok CLI 额度读取超时".to_owned());
        runtime.ensure_initialized_for(budget()?).map_err(|_| "Grok CLI 未连接，请确认已安装且登录".to_owned())?;
        let rpc = |method| runtime.rpc_wait(method, json!({}), Some(budget()?), None, None)
            .map_err(|_| "Grok CLI 未返回只读账单数据，请检查客户端版本和登录状态".to_owned());
        let before = accounts::identity(&rpc("_x.ai/auth/info")?)?;
        if let Some(profile) = expected { managed::verify_identity(Client::Grok, profile, before.clone())?; }
        let billing = rpc("_x.ai/billing")?;
        let after = accounts::identity(&rpc("_x.ai/auth/info")?)?;
        if before.key != after.key { return Err("Grok CLI 登录身份已变化，请重新检测".to_owned()); }
        Ok((billing, after))
    })();
    runtime.on_agent_exit();
    result
}

pub(crate) fn probe_account_quota(profile: &managed::Profile, query: managed::QuotaQuery<'_>) -> Option<managed::QuotaWindow> {
    let directory = accounts::directory(profile).ok()?;
    let runtime = Arc::new(GrokRuntime::with_home(directory.to_owned(), None));
    let reading = (|| {
        let budget = || query.deadline.checked_duration_since(std::time::Instant::now())
            .map(|time| time.min(Duration::from_secs(16)));
        runtime.ensure_initialized_for(budget()?).ok()?;
        let rpc = |method| runtime.rpc_wait(method, json!({}), Some(budget()?), None, None).ok();
        let verify = || managed::verify_identity(Client::Grok, profile, accounts::identity(&rpc("_x.ai/auth/info")?).ok()?).ok();
        verify()?;
        let billing = rpc("_x.ai/billing")?;
        let catalog = rpc("_x.ai/models/list")?;
        if !accounts::included_model(&catalog, query.model) { return None; }
        let window = accounts::credit_window(&billing, None).or_else(|| {
            accounts::credit_window(&billing, rpc("_x.ai/auto-topup-rule").as_ref())
        })?;
        verify()?;
        Some(window)
    })();
    runtime.on_agent_exit();
    reading
}

/// `grok-` 前缀，或已经接上外部 CLI 文件镜像的侧栏 id。这两种都不要查 Cursor 库。
pub fn mirror_is_memory(id: &str) -> bool {
    is_grok_id(id) || global().tracks_mirror(id)
}

/// 订阅前把 `platform=grok` 的 `mcp-` 会话接到它的 `updates.jsonl`。
pub fn prepare_external_mirror(app: &AppHandle, composer_id: &str) {
    if composer_id.is_empty() || is_grok_id(composer_id) {
        return;
    }
    let store = app.state::<Store>();
    let info = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == composer_id)
            .map(|session| {
                let platform = session
                    .extra
                    .get("platform")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let sid = session
                    .extra
                    .get("grokSessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let hint = session
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == "assistant")
                    .map(|message| grok_file::hint_slice(&message.body))
                    .unwrap_or_default();
                (platform, sid, session.workspace.clone(), hint)
            })
    });
    let Some((platform, sid, workspace, hint)) = info else {
        return;
    };
    if platform != "grok" && sid.is_empty() {
        return;
    }
    let resolved = if !sid.is_empty() {
        sid
    } else {
        match grok_file::resolve(workspace.as_deref(), &hint) {
            Some(found) => {
                let _ = store.mutate_sessions(|sessions| {
                    if let Some(session) = sessions
                        .sessions
                        .iter_mut()
                        .find(|session| session.id == composer_id)
                    {
                        session
                            .extra
                            .insert("grokSessionId".into(), json!(found.clone()));
                    }
                });
                found
            }
            None => {
                global().mark_memory(composer_id);
                return;
            }
        }
    };
    global().bind_file_mirror(composer_id, &resolved);
}

pub fn install(runtime: Arc<GrokRuntime>) {
    let _ = GLOBAL.set(runtime);
}

pub struct GrokRuntime {
    home: Option<PathBuf>,
    account: Option<managed::Profile>,
    workflow_readonly: std::sync::atomic::AtomicBool,
    decisions: super::decisions::PermissionQueue,
    inner: Mutex<Inner>,
    /// 文件尾跟读串行。跟 `inner` 分开，避免跟过程锁套在一起。
    file_pump: Mutex<()>,
}

struct Inner {
    child: Option<Child>,
    generation: u64,
    stdin: Option<ChildStdin>,
    next_id: u64,
    pending: HashMap<u64, mpsc::Sender<Value>>,
    /// ACP sessionId -> linger id (`grok-…`)
    linger_of: HashMap<String, String>,
    generating: HashSet<String>,
    prompt_owners: HashMap<String, String>,
    text_buf: HashMap<String, String>,
    /// linger id → 已写进过程的子任务事件签名，避免每 2 秒重复刷同一行。
    pulse_sig: HashMap<String, String>,
    /// linger id → 这一路的思考 / 工具气泡。退订之后还留着，重订时回放。
    process: HashMap<String, SessionProcess>,
    /// 外部 Grok CLI 的 `updates.jsonl`。键是侧栏会话 id（常常是 `mcp-…`）。
    file_mirrors: HashMap<String, FileCursor>,
    /// linger id → 已经写进聊天的等待（工具 id → 正文）。
    shown_waits: HashMap<String, HashMap<String, String>>,
    /// linger id → 工具 id → 这只工具是不是等待。`tool_name` 一定下来，后面的展示标题改不了。
    tool_wait: HashMap<String, HashMap<String, bool>>,
    /// linger id → 记下的模型与推理档位。界面和发送都先看 summary.json；
    /// 文件里没有模型时才用这里补上。
    model_choice: HashMap<String, (String, String)>,
    file_thread: bool,
    initialized: bool,
    app: Option<AppHandle>,
    wait: Option<WaitState>,
    mirror: Option<Arc<MirrorRuntime>>,
    /// 单测没有 Tauri `AppHandle`，追加助手正文时走这里。
    #[cfg(test)]
    test_store: Option<Arc<Store>>,
}

impl Default for GrokRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl GrokRuntime {
    pub fn decision_live(&self) -> Value { self.decisions.live("grok") }
    pub fn resolve_decision(&self, session:&str, bubble:&str, kind:&str, action:&str, answers:Option<&Value>) -> Result<Value,String> {
        self.decisions.dispatch_response(session,bubble,kind,action,answers,|response|self.write_json(response))?;
        Ok(json!({"ok":true,"status":"written","receiptLevel":"pipe"}))
    }
    pub fn new() -> Self {
        Self {
            home: None,
            account: None,
            workflow_readonly: std::sync::atomic::AtomicBool::new(false),
            decisions: super::decisions::PermissionQueue::default(),
            inner: Mutex::new(Inner {
                child: None,
                generation: 0,
                stdin: None,
                next_id: 1,
                pending: HashMap::new(),
                linger_of: HashMap::new(),
                generating: HashSet::new(),
                prompt_owners: HashMap::new(),
                text_buf: HashMap::new(),
                pulse_sig: HashMap::new(),
                process: HashMap::new(),
                file_mirrors: HashMap::new(),
                shown_waits: HashMap::new(),
                tool_wait: HashMap::new(),
                model_choice: HashMap::new(),
                file_thread: false,
                #[cfg(test)]
                test_store: None,
                initialized: false,
                app: None,
                wait: None,
                mirror: None,
            }),
            file_pump: Mutex::new(()),
        }
    }

    fn with_home(home: PathBuf, account: Option<managed::Profile>) -> Self {
        let mut runtime = Self::new();
        runtime.home = Some(home);
        runtime.account = account;
        runtime
    }

    pub(crate) fn account(&self) -> Option<&managed::Profile> { self.account.as_ref() }

    pub(crate) fn account_catalog(self: &Arc<Self>) -> Result<Option<(Vec<Value>, String)>, String> {
        let Some(directory) = self.home.as_ref().filter(|_| self.account.is_some()) else { return Ok(None); };
        self.verify_account()?;
        let cached = std::fs::read(directory.join("models_cache.json")).ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
            .map(|raw| model_catalog_from_cache(&raw)).unwrap_or_default();
        let response = self.rpc_wait("_x.ai/models/list", json!({}), Some(Duration::from_secs(6)), None, None).ok();
        self.verify_account()?;
        if let Some(response) = &response {
            let catalog = response.get("result").unwrap_or(response);
            if let Some(available) = catalog["availableModels"].as_array() {
                let rows = available.iter().filter_map(|row| {
                    let id = row["modelId"].as_str().filter(|id| !id.is_empty())?;
                    if row["disabled"] == true || row["_meta"]["disabled"] == true { return None; }
                    if let Some(model) = cached.iter().find(|model| model["id"] == id) { return Some(model.clone()); }
                    let label = row["name"].as_str().unwrap_or(id);
                    Some(json!({"id":id,"name":id,"label":label,"efforts":[]}))
                }).collect();
                return Ok(Some((rows, catalog["currentModelId"].as_str().unwrap_or("").to_owned())));
            }
        }
        Ok(Some((cached, String::new())))
    }

    pub(crate) fn sessions_root(&self) -> Option<PathBuf> {
        match &self.home {
            Some(home) => Some(home.join("sessions")),
            None => grok_file::sessions_root(),
        }
    }

    fn find_updates(&self, id: &str) -> Option<PathBuf> {
        grok_file::find_updates_in(&self.sessions_root()?, id)
    }

    fn session_cwd(&self, id: &str) -> Option<String> {
        grok_file::session_cwd_in(&self.sessions_root()?, id)
    }

    pub(crate) fn verify_handoff_account(self: &Arc<Self>) -> Result<(), String> {
        self.ensure_initialized_for(Duration::from_secs(7))
            .map_err(|_| "无法确认 Grok CLI 登录状态，请检查安装或登录后重试")?;
        let value = self.rpc_wait("_x.ai/auth/info", json!({}), Some(Duration::from_secs(4)), None, None)
            .map_err(|_| "无法确认 Grok CLI 登录状态，请升级或登录后重试")?;
        let identity = accounts::identity(&value)
            .map_err(|_| "Grok CLI 未确认浏览器账号登录，请先在电脑上登录")?;
        if let Some(profile) = &self.account {
            managed::verify_identity(Client::Grok, profile, identity)?;
        }
        Ok(())
    }

    fn read_identity(self: &Arc<Self>) -> Result<managed::Identity, String> {
        self.ensure_initialized().map_err(|_| "Grok CLI 登录配置无法启动")?;
        let value = self.rpc("_x.ai/auth/info", json!({}))
            .map_err(|_| "当前 Grok CLI 版本无法读回账号，请升级或重新登录")?;
        accounts::identity(&value)
    }

    fn verify_account(self: &Arc<Self>) -> Result<(), String> {
        if let Some(profile) = &self.account {
            managed::verify_identity(Client::Grok, profile, self.read_identity()?)?;
        }
        Ok(())
    }

    pub fn attach(&self, app: AppHandle, wait: WaitState) {
        let mirror = app
            .try_state::<Arc<MirrorRuntime>>()
            .map(|s| Arc::clone(&*s));
        let mut inner = self.inner.lock().expect("grok lock");
        inner.app = Some(app);
        inner.wait = Some(wait);
        inner.mirror = mirror;
    }

    #[cfg(test)]
    fn attach_mirror(&self, mirror: Arc<MirrorRuntime>) {
        self.inner.lock().expect("grok lock").mirror = Some(mirror);
    }

    #[cfg(test)]
    fn attach_test_store(&self, store: Arc<Store>) {
        self.inner.lock().expect("grok lock").test_store = Some(store);
    }

    /// 读会话库。单测走 `attach_test_store`，运行时走 Tauri 状态。
    fn with_store<R>(&self, f: impl FnOnce(&Store) -> R) -> Option<R> {
        #[cfg(test)]
        {
            let store = self.inner.lock().expect("grok lock").test_store.clone();
            if let Some(store) = store {
                return Some(f(&store));
            }
        }
        let app = self.inner.lock().expect("grok lock").app.clone();
        let app = app.as_ref()?;
        let state = app.try_state::<Store>()?;
        Some(f(&state))
    }

    pub(crate) fn attach_wait(&self, wait: &WaitState) {
        let mut inner = self.inner.lock().expect("grok lock");
        if inner.wait.is_none() {
            inner.wait = Some(wait.clone());
        }
    }

    pub fn live(&self) -> Value {
        let inner = self.inner.lock().expect("grok lock");
        let mut map = serde_json::Map::new();
        for id in &inner.generating {
            map.insert(id.clone(), json!({ "generating": true }));
        }
        Value::Object(map)
    }

    fn ensure_agent(self: &Arc<Self>) -> Result<(), String> {
        let (stdout, generation) = {
            let mut inner = self.inner.lock().expect("grok lock");
            if inner.stdin.is_some() {
                return Ok(());
            }
            let managed_home = self.home.is_some();
            let mut cmd = spawn_command(self.home.as_deref())?;
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x08000000);
            }
            let mut child = cmd.spawn().map_err(|e| {
                #[cfg(target_os = "macos")]
                {
                    crate::host::explain_exec_error("grok", &e)
                }
                #[cfg(not(target_os = "macos"))]
                {
                    format!("启动 grok agent 失败: {e}")
                }
            })?;
            let stderr = child.stderr.take().ok_or("grok stderr")?;
            let stdin = child.stdin.take().ok_or("grok stdin")?;
            let stdout = child.stdout.take();
            inner.child = Some(child);
            inner.generation = inner.generation.wrapping_add(1);
            inner.stdin = Some(stdin);
            inner.initialized = false;
            thread::Builder::new()
                .name("linger-grok-stderr".into())
                .spawn(move || {
                    let mut r = BufReader::new(stderr);
                    let mut buf = String::new();
                    loop {
                        buf.clear();
                        match r.read_line(&mut buf) {
                            Ok(0) => break,
                            Ok(_) if !managed_home => eprint!("[grok-agent] {buf}"),
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            (stdout, inner.generation)
        };
        let Some(stdout) = stdout else {
            return Ok(());
        };
        let rt = Arc::clone(self);
        thread::Builder::new()
            .name("linger-grok-stdout".into())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    let line = line.trim();
                    if line.is_empty() || !line.starts_with('{') {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    rt.on_rpc(msg);
                }
                eprintln!("[grok] agent stdout closed");
                rt.on_agent_exit_generation(Some(generation));
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn on_agent_exit(&self) {
        self.on_agent_exit_generation(None);
    }

    fn on_agent_exit_generation(&self, generation: Option<u64>) {
        let mut inner = self.inner.lock().expect("grok lock");
        if generation.is_some_and(|expected| inner.generation != expected || inner.child.is_none()) {
            return;
        }
        self.decisions.clear();
        inner.initialized = false;
        let generating: Vec<String> = inner.generating.drain().collect();
        let pending = std::mem::take(&mut inner.pending);
        let now = crate::store::now_ms();
        // 只收 ACP 自己的过程。外部 CLI 的 `mcp-` 镜像跟的是磁盘文件，
        // agent 子进程退出不能把那边还在转的工具改成 cancelled。
        let owned: HashSet<String> = inner
            .linger_of
            .values()
            .cloned()
            .chain(inner.process.keys().filter(|id| is_grok_id(id)).cloned())
            .collect();
        let settled: Vec<(String, Vec<Value>, u64)> = inner
            .process
            .iter_mut()
            .filter(|(id, _)| owned.contains(*id))
            .map(|(id, proc)| {
                let bubbles = proc.settle_open(now);
                let seq = proc.seq();
                (id.clone(), bubbles, seq)
            })
            .filter(|(_, bubbles, _)| !bubbles.is_empty())
            .collect();
        // 只刷 ACP 自己攒下的正文。外部 CLI 的半句还在文件里，等下一个工具再落。
        let drained: Vec<(String, String)> = inner.text_buf.drain().collect();
        let mut flush = Vec::new();
        for (id, text) in drained {
            if owned.contains(&id) {
                flush.push((id, text));
            } else if !text.is_empty() {
                inner.text_buf.insert(id, text);
            }
        }
        inner.linger_of.clear();
        inner.pulse_sig.clear();
        inner.stdin = None;
        if let Some(mut child) = inner.child.take() {
            crate::host::stop_owned_child(&mut child);
            let _ = child.wait();
        }
        let wait = inner.wait.clone();
        drop(inner);
        for (linger_id, bubbles, seq) in settled {
            self.push_mirror(&linger_id, &bubbles, now, seq);
        }
        for (linger_id, text) in flush {
            if !text.is_empty() {
                self.append_assistant(&linger_id, &text, false);
            }
        }
        if let Some(wait) = wait {
            for id in generating {
                wait.note_prompt_closed(&id);
                wait.end_replying(&id);
            }
        }
        let dead = json!({
            "jsonrpc": "2.0",
            "error": { "code": -32000, "message": "grok agent 已退出" }
        });
        for (_, tx) in pending {
            let _ = tx.send(dead.clone());
        }
        crate::bridge::request_state_push();
    }

    fn on_rpc(&self, msg: Value) {
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            if method == "session/update" || method == "x.ai/session_notification" {
                if let Some(params) = msg.get("params") {
                    self.on_update(params);
                }
                return;
            }
            if msg.get("id").is_some() {
                self.on_client_request(&msg);
                return;
            }
            return;
        }
        let Some(id) = msg
            .get("id")
            .and_then(Value::as_u64)
            .or_else(|| msg.get("id").and_then(Value::as_i64).map(|n| n as u64))
        else {
            return;
        };
        let tx = {
            let mut inner = self.inner.lock().expect("grok lock");
            inner.pending.remove(&id)
        };
        if let Some(tx) = tx {
            let _ = tx.send(msg);
        }
    }

    fn on_client_request(&self, msg: &Value) {
        let Some(id) = msg.get("id") else { return };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let wf_session={let inner=self.inner.lock().expect("grok lock");grok_map::acp_session_id(&msg["params"]).and_then(|id|inner.linger_of.get(id).cloned()).or_else(||(inner.linger_of.len()==1).then(||inner.linger_of.values().next().cloned()).flatten())};
        if method=="session/request_permission"{if let Some(response)=wf_session.as_deref().and_then(|s|crate::workflows::runtime::permission(s,msg)){let _=self.write_json(&json!({"jsonrpc":"2.0","id":id,"result":response}));return;}}
        let result = if method == "fs/read_text_file" || method == "fs/readTextFile" {
            let path = msg
                .pointer("/params/path")
                .and_then(Value::as_str)
                .unwrap_or("");
            if let Some(session)=wf_session.as_deref(){if let Err(error)=crate::workflows::runtime::guard_read(session,path){self.reply_err(id,&error);return;}}
            match std::fs::read_to_string(path) {
                Ok(content) => {
                    json!({ "content": content.chars().take(80_000).collect::<String>() })
                }
                Err(e) => {
                    self.reply_err(id, &format!("read {path}: {e}"));
                    return;
                }
            }
        } else if method == "session/request_permission" || super::native_interactions::supported(method) {
            let acp=grok_map::acp_session_id(&msg["params"]).unwrap_or("");
            let session=self.inner.lock().expect("grok lock").linger_of.get(acp).cloned();
            if let Some(session)=session { self.decisions.enqueue("grok",&session,msg); }
            else { self.reply_err(id,"Exact native session is not bound"); }
            return;
        } else {
            json!({})
        };
        let _ = self.write_json(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn reply_err(&self, id: &Value, message: &str) {
        let _ = self.write_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32000, "message": message }
        }));
    }

    fn on_update(&self, params: &Value) {
        let acp = grok_map::acp_session_id(params).unwrap_or("");
        let linger_id = {
            let inner = self.inner.lock().expect("grok lock");
            inner
                .linger_of
                .get(acp)
                .cloned()
                .unwrap_or_else(|| format!("{GROK_SESSION_PREFIX}{acp}"))
        };
        let mapped = grok_map::map_update(params);
        self.decisions.observe_resolution(&linger_id,params);
        let output = grok_map::output_links(params);
        // 用事件时间，不用收到这一行的时刻。回复先落盘时，后到的步骤若记成「现在」，
        // 时间会晚于回复，整段过程就排到回复下面。
        let now = grok_file::params_event_ms(params).unwrap_or_else(crate::store::now_ms);
        let (changed, seq) = {
            let mut inner = self.inner.lock().expect("grok lock");
            if let Mapped::Text(chunk) = &mapped {
                inner
                    .text_buf
                    .entry(linger_id.clone())
                    .or_default()
                    .push_str(chunk);
            }
            if !output.is_empty() { crate::artifacts::append_unique_links(inner.text_buf.entry(linger_id.clone()).or_default(), &output); }
            let proc = inner.process.entry(linger_id.clone()).or_default();
            let changed = proc.apply_with_output(&mapped, &output, now);
            let seq = proc.seq();
            (changed, seq)
        };
        self.push_mirror(&linger_id, &changed, now, seq);
    }

    fn mirror(&self) -> Option<Arc<MirrorRuntime>> {
        let mut inner = self.inner.lock().expect("grok lock");
        if inner.mirror.is_none() {
            if let Some(app) = inner.app.as_ref() {
                inner.mirror = app
                    .try_state::<Arc<MirrorRuntime>>()
                    .map(|s| Arc::clone(&*s));
            }
        }
        inner.mirror.clone()
    }

    fn push_mirror(&self, linger_id: &str, bubbles: &[Value], now_ms: i64, seq: u64) {
        if bubbles.is_empty() {
            return;
        }
        let Some(mirror) = self.mirror() else {
            return;
        };
        mirror.ingest_stream(&json!({
            "composerId": linger_id,
            "ts": now_ms,
            "seq": seq,
            "bubbles": bubbles,
        }));
    }

    fn settle_process(&self, linger_id: &str) {
        let now = crate::store::now_ms();
        let (changed, seq) = {
            let mut inner = self.inner.lock().expect("grok lock");
            match inner.process.get_mut(linger_id) {
                Some(proc) => {
                    let changed = proc.settle_open(now);
                    let seq = proc.seq();
                    (changed, seq)
                }
                None => (Vec::new(), 0),
            }
        };
        self.push_mirror(linger_id, &changed, now, seq);
    }

    /// 侧栏这条是不是只该画内存里的过程（Grok），不要拿去查 Cursor 库。
    pub fn tracks_mirror(&self, linger_id: &str) -> bool {
        let inner = self.inner.lock().expect("grok lock");
        inner.file_mirrors.contains_key(linger_id) || inner.process.contains_key(linger_id)
    }

    /// 还没对上 `updates.jsonl` 也先占个位，订阅时跳过 Cursor 库。
    pub fn mark_memory(&self, linger_id: &str) {
        if linger_id.is_empty() || is_grok_id(linger_id) {
            return;
        }
        let mut inner = self.inner.lock().expect("grok lock");
        inner
            .file_mirrors
            .entry(linger_id.to_string())
            .or_insert_with(FileCursor::empty);
    }

    /// 把外部 CLI 的会话文件接到这条侧栏会话上，并立刻把已经写下的过程灌进内存。
    ///
    /// 同一份 `updates.jsonl` 只跟一条侧栏。消息更多的那条优先；一样多时，
    /// 已经接上的那条留下。稀疏的副本再打开，不会把整份记录再灌一遍。
    pub fn bind_file_mirror(self: &Arc<Self>, linger_id: &str, grok_session_id: &str) {
        let grok_session_id = grok_session_id.trim();
        if linger_id.is_empty() || grok_session_id.is_empty() {
            return;
        }
        let shares = self.sessions_sharing_file(grok_session_id);
        let mine = shares
            .iter()
            .find(|(id, _)| id == linger_id)
            .map(|(_, count)| *count)
            .unwrap_or(0);
        let best_other = shares
            .iter()
            .filter(|(id, _)| id != linger_id)
            .map(|(_, count)| *count)
            .max()
            .unwrap_or(0);
        if best_other > mine {
            return;
        }
        let path = self.find_updates(grok_session_id);
        {
            let mut inner = self.inner.lock().expect("grok lock");
            if let Some(cursor) = inner.file_mirrors.get(linger_id) {
                if !cursor.grok_session_id.is_empty() && cursor.grok_session_id != grok_session_id {
                    // 这条已经在跟另一份文件，不能为了抢当前这份把别人的绑定拆掉。
                    return;
                }
            }
            let others: Vec<String> = inner
                .file_mirrors
                .iter()
                .filter(|(id, cursor)| {
                    id.as_str() != linger_id && cursor.grok_session_id == grok_session_id
                })
                .map(|(id, _)| id.clone())
                .collect();
            if !others.is_empty() && mine <= best_other {
                return;
            }
            if mine > best_other {
                inner.file_mirrors.retain(|id, cursor| {
                    id == linger_id || cursor.grok_session_id != grok_session_id
                });
            }
            match inner.file_mirrors.get_mut(linger_id) {
                Some(cursor) if cursor.grok_session_id == grok_session_id => {}
                Some(cursor) if cursor.grok_session_id.is_empty() => {
                    cursor.grok_session_id = grok_session_id.to_string();
                    cursor.path = path;
                }
                Some(_) => return,
                None => {
                    inner.file_mirrors.insert(
                        linger_id.to_string(),
                        FileCursor {
                            grok_session_id: grok_session_id.to_string(),
                            path,
                            offset: 0,
                            partial: Vec::new(),
                        },
                    );
                }
            }
        }
        self.pump_file_mirrors();
        self.ensure_file_thread();
    }

    /// 库里挂着同一个 `grokSessionId` 的侧栏行，以及各自的消息条数。
    fn sessions_sharing_file(&self, grok_session_id: &str) -> Vec<(String, usize)> {
        self.with_store(|store| {
            store.read(|data| {
                data.sessions
                    .sessions
                    .iter()
                    .filter(|session| {
                        session.extra.get("grokSessionId").and_then(Value::as_str)
                            == Some(grok_session_id)
                    })
                    .map(|session| (session.id.clone(), session.messages.len()))
                    .collect()
            })
        })
        .unwrap_or_default()
    }

    fn ensure_file_thread(self: &Arc<Self>) {
        if !self.is_installed_global() {
            return;
        }
        {
            let mut inner = self.inner.lock().expect("grok lock");
            if inner.file_thread {
                return;
            }
            inner.file_thread = true;
        }
        let runtime = Arc::clone(self);
        let _ = thread::Builder::new()
            .name("linger-grok-file-mirror".into())
            .spawn(move || loop {
                thread::sleep(Duration::from_millis(300));
                runtime.pump_file_mirrors();
            });
    }

    fn is_installed_global(&self) -> bool {
        self.account.is_some() || GLOBAL
            .get()
            .is_some_and(|runtime| std::ptr::eq(runtime.as_ref(), self))
    }

    /// 把新写进 `updates.jsonl` 的思考 / 工具收进过程。第一次把历史一次回放。
    pub fn pump_file_mirrors(&self) {
        let _pump = self.file_pump.lock().expect("file pump");
        let ids: Vec<String> = {
            let inner = self.inner.lock().expect("grok lock");
            inner.file_mirrors.keys().cloned().collect()
        };
        for linger_id in ids {
            let mut cursor = {
                let inner = self.inner.lock().expect("grok lock");
                match inner.file_mirrors.get(&linger_id) {
                    Some(cursor) => cursor.clone(),
                    None => continue,
                }
            };
            if cursor.path.is_none() && !cursor.grok_session_id.is_empty() {
                cursor.path = self.find_updates(&cursor.grok_session_id);
            }
            let catchup = cursor.offset == 0 && cursor.partial.is_empty() && cursor.path.is_some();
            let lines = cursor.pull();
            {
                let mut inner = self.inner.lock().expect("grok lock");
                if let Some(slot) = inner.file_mirrors.get_mut(&linger_id) {
                    // 这次克隆时游标还是空的，读文件期间 `bind_file_mirror` 可能已经填上路径。
                    // 把空克隆写回去会把刚接上的文件清掉。
                    let stale_empty =
                        cursor.grok_session_id.is_empty() && !slot.grok_session_id.is_empty();
                    if !stale_empty {
                        *slot = cursor;
                    }
                }
            }
            if lines.is_empty() {
                continue;
            }
            let trailing_wait = if catchup {
                grok_map::trailing_open_wait(&lines)
            } else {
                None
            };
            for (ts, params) in &lines {
                self.ingest_file_update(&linger_id, params, *ts, !catchup);
            }
            // 绑上文件时整份历史的 emit 是 false。最后还开着的等待，正文在
            // tool_input.message 里，不补上的话聊天区看不到这句回复。
            // 用文件里的等待时间戳记 model_wait：过期的离线会话不会突然亮「回复中」。
            if let Some((wait_ts, text)) = trailing_wait {
                self.append_assistant(&linger_id, &text, true);
                // 历史停在还开着的等待上：下一句先排队，等 MCP 把等待挂上来再发。
                // 重连窗口过了还没挂上，WaitState 不再把这条画成「回复中」。
                self.note_model_wait_at(&linger_id, true, Some(wait_ts));
            }
            if catchup {
                // 关机前恢复出来的「回复中」，文件里这一轮已经结束就收掉。
                // 还在跑的 prompt（启动续跑刚提交）不能被旧文件收掉。
                if !grok_map::trailing_execution_open(&lines) && !self.is_generating(&linger_id) {
                    let wait = {
                        let inner = self.inner.lock().expect("grok lock");
                        inner.wait.clone()
                    };
                    if let Some(wait) = wait {
                        if wait.is_replying(&linger_id) && wait.end_replying_quietly(&linger_id) {
                            crate::bridge::request_state_push();
                        }
                    }
                }
                if let Some(mirror) = self.mirror() {
                    self.replay_into(&mirror, &linger_id);
                }
            }
        }
    }

    fn ingest_file_update(&self, linger_id: &str, params: &Value, now_ms: i64, emit: bool) {
        let mapped = grok_map::map_update(params);
        let output = grok_map::output_links(params);
        // 工具前面的正文是进度：收进过程，不进聊天。
        // 缓冲里一直留到 `turn_completed` 的，才是这一轮给用户的那一条答复。
        let remembered = {
            let mut inner = self.inner.lock().expect("grok lock");
            let known = inner.tool_wait.entry(linger_id.to_string()).or_default();
            grok_map::remember_tool_wait(params, known)
        };
        let wait_text = if matches!(remembered, Some((false, _))) {
            None
        } else {
            grok_map::open_wait_text(params)
        };
        let fold_progress = matches!(mapped, Mapped::Tool { .. });
        let flush_reply = matches!(mapped, Mapped::TurnEnd);
        let pending_text = {
            let mut inner = self.inner.lock().expect("grok lock");
            if let Mapped::Text(chunk) = &mapped {
                inner
                    .text_buf
                    .entry(linger_id.to_string())
                    .or_default()
                    .push_str(chunk);
            }
            let pending_text = if fold_progress || flush_reply {
                inner
                    .text_buf
                    .remove(linger_id)
                    .filter(|text| !text.trim().is_empty())
            } else {
                None
            };
            if !output.is_empty() { crate::artifacts::append_unique_links(inner.text_buf.entry(linger_id.to_string()).or_default(), &output); }
            let proc = inner.process.entry(linger_id.to_string()).or_default();
            let reply_text = if fold_progress {
                if let Some(text) = pending_text.as_deref() {
                    let inside_wait = wait_text.as_deref().is_some_and(|wait| {
                        let text = text.trim();
                        !text.is_empty() && wait.contains(text)
                    });
                    if !inside_wait {
                        proc.note_progress(text, now_ms);
                    }
                }
                None
            } else {
                pending_text
            };
            let changed = proc.apply_with_output(&mapped, &output, now_ms);
            let seq = proc.seq();
            (reply_text, changed, seq)
        };
        let (pending_text, changed, seq) = pending_text;
        let wait_id = match &mapped {
            Mapped::Tool { id, .. } if wait_text.is_some() => id.clone(),
            _ => String::new(),
        };
        let replay = !emit;
        if let Some(wait_text) = wait_text.as_deref() {
            // 等待参数里的 message 就是这一轮给用户的答复。前面的进度已经收进过程。
            // 没有工具 id 时分不清「还是这一条等待」和「新一轮」，已落库的全文不再追加。
            let replay_wait = replay || wait_id.is_empty();
            if !self.same_open_wait(linger_id, &wait_id, wait_text) {
                self.append_assistant(linger_id, wait_text, replay_wait);
                self.note_open_wait(linger_id, &wait_id, wait_text);
            }
        } else if let Some(text) = pending_text.as_deref() {
            self.append_assistant(linger_id, text, replay);
        }
        if emit {
            self.push_mirror(linger_id, &changed, now_ms, seq);
        }
        // 历史回放不点亮：绑上文件时会把整份 updates 灌一遍，那不是「这一轮正在跑」。
        let external = match remembered {
            Some((true, _)) => false,
            Some((false, _)) => match &mapped {
                Mapped::Tool { title, .. } => title.as_deref().is_some_and(|name| {
                    let name = name.trim();
                    !name.is_empty() && !name.eq_ignore_ascii_case("use_tool")
                }),
                _ => false,
            },
            None => grok_map::update_counts_as_external_work(params, &mapped),
        };
        if emit && external {
            self.note_external_turn(linger_id);
        }
        // 等待工具本身不算「还在写文件」，但它没挂进 Linger 队列之前，这一轮没完。
        // 同一只工具先出现过真名时，后面只剩标题的完成行不能把别的等待关掉。
        let closed = match remembered {
            Some((false, _)) => false,
            Some((true, terminal)) => terminal,
            None => grok_map::is_closed_wait(params),
        };
        if emit {
            if wait_text.is_some() {
                self.note_model_wait(linger_id, true);
            } else if closed {
                self.note_model_wait(linger_id, false);
            }
        }
    }

    /// 文件里的等待工具开着或关上。没接上 WaitState 时什么都不做。
    fn note_model_wait(&self, linger_id: &str, open: bool) {
        self.note_model_wait_at(linger_id, open, None);
    }

    /// `at` 有值时按那个时刻记打开（catchup 用文件时间戳）；没有就用当前时刻。
    fn note_model_wait_at(&self, linger_id: &str, open: bool, at: Option<i64>) {
        let wait = {
            let inner = self.inner.lock().expect("grok lock");
            inner.wait.clone()
        };
        let Some(wait) = wait else {
            return;
        };
        let changed = if open {
            match at {
                Some(ts) => wait.note_model_wait_open_at(linger_id, ts),
                None => wait.note_model_wait_open(linger_id),
            }
        } else {
            wait.note_model_wait_closed(linger_id)
        };
        if changed {
            crate::bridge::request_state_push();
        }
    }

    /// 外部 CLI 正在写文件。队列里已经有等待时让位，不把「等待回复」盖成「回复中」。
    fn note_external_turn(&self, linger_id: &str) {
        let wait = {
            let inner = self.inner.lock().expect("grok lock");
            inner.wait.clone()
        };
        let Some(wait) = wait else {
            return;
        };
        if wait.note_external_activity(linger_id, crate::store::now_ms()) {
            crate::bridge::request_state_push();
        }
    }

    /// 订阅之后把已经攒下的思考 / 工具回放进过程面板。没人订时 ingest 是空转。
    pub fn replay_into(&self, mirror: &MirrorRuntime, linger_id: &str) {
        let (bubbles, seq) = {
            let inner = self.inner.lock().expect("grok lock");
            match inner.process.get(linger_id) {
                Some(proc) => (proc.bubbles().to_vec(), proc.seq()),
                None => (Vec::new(), 0),
            }
        };
        if bubbles.is_empty() {
            return;
        }
        mirror.ingest_stream(&json!({
            "composerId": linger_id,
            "ts": crate::store::now_ms(),
            "seq": seq,
            "bubbles": bubbles,
        }));
    }

    fn same_open_wait(&self, linger_id: &str, tool_id: &str, text: &str) -> bool {
        if tool_id.is_empty() {
            return false;
        }
        let plain = crate::wait::plain_user_text(text);
        let inner = self.inner.lock().expect("grok lock");
        inner
            .shown_waits
            .get(linger_id)
            .and_then(|shown| shown.get(tool_id))
            .is_some_and(|seen| seen == &plain)
    }

    fn note_open_wait(&self, linger_id: &str, tool_id: &str, text: &str) {
        if tool_id.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().expect("grok lock");
        inner
            .shown_waits
            .entry(linger_id.to_string())
            .or_default()
            .insert(tool_id.to_string(), crate::wait::plain_user_text(text));
    }

    /// 失败提示要另起一条。走普通答复的去重时，和上一轮相同的 `Invalid params`
    /// 会被当成「上面已经有这句」丢掉，重发看起来就像没反应。
    fn append_notice(&self, linger_id: &str, body: &str) {
        let body = body.trim();
        if body.is_empty() {
            return;
        }
        let changed = self.with_store(|store| {
            store
                .op_append_message(linger_id, "assistant".into(), body.to_string(), true)
                .unwrap_or(false)
        });
        if changed == Some(true) {
            crate::bridge::request_state_push();
        }
    }

    fn append_assistant(&self, linger_id: &str, body: &str, replay: bool) {
        let body = body.trim();
        if body.is_empty() {
            return;
        }
        if replay {
            let covered = self.with_store(|store| {
                store.read(|data| {
                    data.sessions
                        .sessions
                        .iter()
                        .find(|session| session.id == linger_id)
                        .is_some_and(|session| {
                            assistant_history_covers(&session.messages, body, true)
                        })
                })
            });
            if covered == Some(true) {
                return;
            }
        }
        let changed = self.with_store(|store| {
            matches!(
                store
                    .op_settle_turn_assistant(linger_id, body.to_string())
                    .ok(),
                Some(crate::store::TurnAssistantWrite::Appended(_))
                    | Some(crate::store::TurnAssistantWrite::Updated(_))
            )
        });
        if changed == Some(true) {
            crate::bridge::request_state_push();
        }
    }

    fn note_tool(&self, linger_id: &str, id: &str, title: &str, status: &str) {
        let mapped = Mapped::Tool {
            id: id.to_string(),
            title: Some(title.to_string()),
            status: Some(status.to_string()),
            file: None,
        };
        let now = crate::store::now_ms();
        let (changed, seq) = {
            let mut inner = self.inner.lock().expect("grok lock");
            let proc = inner.process.entry(linger_id.to_string()).or_default();
            let changed = proc.apply(&mapped, now);
            let seq = proc.seq();
            (changed, seq)
        };
        self.push_mirror(linger_id, &changed, now, seq);
    }

    /// 父会话卡在 `spawn_subagent` 时，ACP 不再推步骤，过程气泡是空的。
    /// 从同一工作区里最新的 subagent 会话读最后一条工具事件，写进父会话的过程。
    fn pulse_subagents(&self, linger_id: &str) {
        let Some(acp) = self.mapped_acp(linger_id) else {
            return;
        };
        let Some((tool, status, sig)) = latest_subagent_tool(&acp) else {
            return;
        };
        let fresh = {
            let mut inner = self.inner.lock().expect("grok lock");
            let slot = inner.pulse_sig.entry(linger_id.to_string()).or_default();
            if slot == &sig {
                false
            } else {
                *slot = sig;
                true
            }
        };
        if !fresh {
            return;
        }
        let title = format!("审查子任务 · {tool}");
        self.note_tool(linger_id, "subagent-current", &title, &status);
    }

    fn flush_text(&self, linger_id: &str) {
        let text = {
            let mut inner = self.inner.lock().expect("grok lock");
            inner.text_buf.remove(linger_id).unwrap_or_default()
        };
        if !text.is_empty() {
            self.append_assistant(linger_id, &text, false);
        }
    }

    fn write_json(&self, value: &Value) -> Result<(), String> {
        let mut inner = self.inner.lock().expect("grok lock");
        let stdin = inner.stdin.as_mut().ok_or("grok agent 未启动")?;
        stdin
            .write_all(value.to_string().as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("写 grok stdin: {e}"))
    }

    fn rpc(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, String> {
        self.rpc_wait(method, params, Some(HANDSHAKE_TIMEOUT), None, None)
    }

    fn wait_prompt(
        self: &Arc<Self>,
        acp: &str,
        blocks: Vec<Value>,
        linger_id: &str,
    ) -> Result<Value, String> {
        let mut quota_rejected = false;
        self.wait_prompt_observing(acp, blocks, linger_id, &mut quota_rejected)
    }

    fn wait_prompt_observing(
        self: &Arc<Self>,
        acp: &str,
        blocks: Vec<Value>,
        linger_id: &str,
        quota_rejected: &mut bool,
    ) -> Result<Value, String> {
        self.verify_account()?;
        let result = self.rpc_wait(
            "session/prompt",
            json!({
                "sessionId": acp,
                "prompt": blocks
            }),
            None,
            Some(linger_id),
            Some(quota_rejected),
        );
        if let Some(profile) = self.account.as_ref().filter(|_| *quota_rejected) {
            self.with_store(|store| {
                let workspace = store.session_workspace(linger_id).unwrap_or_default();
                let model = model_choice_for_send(store, self, linger_id).map(|(model, _)| model).unwrap_or_default();
                if crate::workflows::runtime::user_dispatch(store, linger_id).is_none() {
                    let _ = managed::after_quota_rejection(store, Client::Grok, profile, &workspace, &model);
                }
            });
        }
        result
    }

    fn rpc_wait(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
        flush_linger: Option<&str>,
        quota_rejected: Option<&mut bool>,
    ) -> Result<Value, String> {
        let _running = VERSION_MAINTENANCE.try_read_recursive().ok_or("Grok CLI 正在更新")?;
        self.ensure_agent()?;
        let (id, rx) = {
            let mut inner = self.inner.lock().expect("grok lock");
            let id = inner.next_id;
            inner.next_id += 1;
            let (tx, rx) = mpsc::channel();
            inner.pending.insert(id, tx);
            (id, rx)
        };
        self.write_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))?;
        loop {
            let wait = timeout.unwrap_or(PROMPT_FLUSH);
            match rx.recv_timeout(wait) {
                Ok(msg) => {
                    if let Some(err) = msg.get("error") {
                        if let Some(flag) = quota_rejected { *flag = accounts::exhausted_error(err); }
                        return Err(err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("grok rpc error")
                            .to_string());
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if timeout.is_some() {
                        self.inner.lock().expect("grok lock").pending.remove(&id);
                        return Err(format!("grok {method} 超时"));
                    }
                    // 回合没结束前不把半句写进聊天气泡。半句一落盘，过程区就被裁空，
                    // 界面只剩「正在回复」和三个点。子任务的进度改写到过程里。
                    if let Some(linger_id) = flush_linger {
                        self.pulse_subagents(linger_id);
                    }
                }
                Err(_) => {
                    self.inner.lock().expect("grok lock").pending.remove(&id);
                    return Err(format!("grok {method} 通道关闭"));
                }
            }
        }
    }

    fn open_acp_session(self: &Arc<Self>, cwd: &str) -> Result<String, String> {
        self.ensure_initialized()?;
        self.verify_account()?;
        let result = self.rpc(
            "session/new",
            json!({ "cwd": cwd, "mcpServers": [], "_meta": { "yoloMode": !self.workflow_readonly.load(std::sync::atomic::Ordering::Relaxed) } }),
        )?;
        self.verify_account()?;
        result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "session/new 没有 sessionId".into())
    }

    pub fn set_workflow_readonly(&self){self.workflow_readonly.store(true,std::sync::atomic::Ordering::Relaxed);}
    pub fn configure_workflow(
        self: &Arc<Self>, acp: &str, model: Option<&str>, effort: &str, mode: Option<&str>,
    ) -> Result<(), String> {
        for (id, value) in [("model", model.unwrap_or("")), ("reasoning_effort", effort)] {
            if value.is_empty() {
                continue;
            }
            let response = self.set_config_option(acp, id, value)?;
            if config_option_value(&response, id).is_some_and(|current| current != value) {
                return Err(format!("Grok CLI 未确认所选模型设置 {id}={value}"));
            }
        }
        if let Some(mode) = mode {
            if mode != "plan" || !crate::platforms::grok_file::plan_mode_engaged(acp) {
                self.set_session_mode(acp, mode)?;
            }
        }
        Ok(())
    }
    pub fn create_session(self: &Arc<Self>, cwd: &str) -> Result<String, String> {
        let acp = self.open_acp_session(cwd)?;
        let linger_id = format!("{GROK_SESSION_PREFIX}{acp}");
        {
            let mut inner = self.inner.lock().expect("grok lock");
            inner.linger_of.insert(acp, linger_id.clone());
        }
        Ok(linger_id)
    }

    /// 把新的 ACP 会话绑到已有的 Linger 会话上，不改侧栏 id。
    pub fn bind_linger(self: &Arc<Self>, linger_id: &str, cwd: &str) -> Result<String, String> {
        if let Some(acp) = self.mapped_acp(linger_id) {
            return Ok(acp);
        }
        let acp = self.open_acp_session(cwd)?;
        let mut inner = self.inner.lock().expect("grok lock");
        inner.linger_of.insert(acp.clone(), linger_id.to_string());
        Ok(acp)
    }

    /// 离线续跑回到侧栏已经绑定的那条 Grok 会话。
    ///
    /// 内存里如果还留着另一次 `session/new` 的号，不能拿它来跑：项目列表认的是
    /// 磁盘上原来的 sessionId，换一条的话用户在项目里看不到这次对话。
    pub fn bind_existing(
        self: &Arc<Self>,
        linger_id: &str,
        cwd: &str,
        acp: &str,
    ) -> Result<String, String> {
        let acp = acp.trim();
        if acp.is_empty() {
            return Err("缺少 Grok 会话号".into());
        }
        if self.mapped_acp(linger_id).as_deref() == Some(acp) {
            return Ok(acp.to_string());
        }
        self.ensure_initialized()?;
        self.rpc(
            "session/load",
            json!({ "sessionId": acp, "cwd": cwd, "mcpServers": [] }),
        )
        .map_err(|err| format!("加载 Grok 会话 {acp} 失败: {err}"))?;
        self.verify_account()?;
        let mut inner = self.inner.lock().expect("grok lock");
        inner
            .linger_of
            .retain(|id, linger| id == acp || linger != linger_id);
        inner
            .linger_of
            .insert(acp.to_string(), linger_id.to_string());
        Ok(acp.to_string())
    }

    pub fn bound_acp(&self, linger_id: &str) -> Option<String> {
        self.mapped_acp(linger_id)
    }

    pub fn remembered_model(&self, linger_id: &str) -> Option<(String, String)> {
        self.inner
            .lock()
            .expect("grok lock")
            .model_choice
            .get(linger_id)
            .cloned()
    }

    pub fn remember_model(&self, linger_id: &str, model: &str, effort: &str) {
        self.inner.lock().expect("grok lock").model_choice.insert(
            linger_id.to_string(),
            (model.to_string(), effort.to_string()),
        );
    }

    /// ACP `session/set_mode`。Grok 1.0.45 认 `modeId`：`plan` 进入计划模式，
    /// `default` 退出计划模式，`auto` / `bypassPermissions` 改权限档。
    /// 回包是空对象，不能靠它判断有没有写上。
    pub fn set_session_mode(self: &Arc<Self>, acp: &str, mode_id: &str) -> Result<Value, String> {
        self.ensure_initialized()?;
        self.verify_account()?;
        self.rpc(
            "session/set_mode",
            json!({
                "sessionId": acp,
                "modeId": mode_id
            }),
        )
    }

    /// ACP `session/set_config_option`。`configId` 是 `model` 或 `reasoning_effort`。
    /// Grok 1.0.45 只收字符串 `value`。`{ "value": id }` 会被拒成 Invalid params。
    pub fn set_config_option(
        self: &Arc<Self>,
        acp: &str,
        config_id: &str,
        value: &str,
    ) -> Result<Value, String> {
        self.ensure_initialized()?;
        self.verify_account()?;
        self.rpc(
            "session/set_config_option",
            json!({
                "sessionId": acp,
                "configId": config_id,
                "value": value
            }),
        )
    }

    pub fn generating_ids(&self) -> Vec<String> {
        let inner = self.inner.lock().expect("grok lock");
        inner.generating.iter().cloned().collect()
    }

    /// 这条会话的 `session/prompt` 还没返回。没有可投递的等待时，再发一句要进待发队列，不能并开一轮。
    /// 已经挂着没挂起的等待时，那一句要投进等待，这个标记不挡。
    pub fn is_generating(&self, session_id: &str) -> bool {
        let inner = self.inner.lock().expect("grok lock");
        inner.generating.contains(session_id)
    }

    /// 单测把会话标成 `session/prompt` 还没返回。生产路径只在真正开跑 prompt 时写入。
    #[cfg(test)]
    pub fn test_set_generating(&self, session_id: &str, on: bool) {
        if on {
            self.begin_prompt(session_id);
        } else {
            self.end_prompt(session_id);
        }
    }

    /// `session/prompt` 开跑。天花板在它返回前不能把侧栏收成离线。
    fn begin_prompt(&self, session_id: &str) -> String {
        let owner = crate::store::gen_id("grok-prompt-");
        let wait = {
            let mut inner = self.inner.lock().expect("grok lock");
            inner.prompt_owners.insert(session_id.to_owned(), owner.clone());
            inner.generating.insert(session_id.to_string());
            inner.wait.clone()
        };
        if let Some(wait) = wait {
            wait.note_prompt_open(session_id);
        }
        owner
    }

    /// prompt 返回、进程退出或用户取消。之后天花板恢复。
    fn end_prompt(&self, session_id: &str) {
        self.decisions.clear_session(session_id);
        let wait = {
            let mut inner = self.inner.lock().expect("grok lock");
            inner.generating.remove(session_id);
            inner.prompt_owners.remove(session_id);
            inner.wait.clone()
        };
        if let Some(wait) = wait {
            wait.note_prompt_closed(session_id);
        }
    }

    fn mapped_acp(&self, linger_id: &str) -> Option<String> {
        let inner = self.inner.lock().expect("grok lock");
        inner
            .linger_of
            .iter()
            .find(|(_, linger)| linger.as_str() == linger_id)
            .map(|(acp, _)| acp.clone())
    }

    fn ensure_initialized(self: &Arc<Self>) -> Result<(), String> {
        self.ensure_initialized_for(HANDSHAKE_TIMEOUT)
    }

    fn ensure_initialized_for(self: &Arc<Self>, timeout: Duration) -> Result<(), String> {
        let already = {
            let inner = self.inner.lock().expect("grok lock");
            inner.initialized
        };
        if already {
            return Ok(());
        }
        match self.rpc_wait(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientInfo": { "name": "linger", "version": env!("CARGO_PKG_VERSION") },
                "clientCapabilities": {
                    "fs": { "readTextFile": true, "writeTextFile": false },
                    "terminal": false
                }
            }),
            Some(timeout),
            None,
            None,
        ) {
            Ok(_) => {
                self.inner.lock().expect("grok lock").initialized = true;
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    /// CLI 进程已经退出。自己拉起的回合发 `session/cancel`；外部 CLI 只把过程里
    /// 还转着的工具收成取消，不再往一个已经死掉的进程写。
    pub fn halt_for_cli_exit(&self, linger_id: &str) {
        if self.mapped_acp(linger_id).is_some() || is_grok_id(linger_id) {
            let _ = self.cancel(linger_id);
            return;
        }
        self.end_prompt(linger_id);
        self.settle_process(linger_id);
    }

    pub fn cancel(&self, linger_id: &str) -> Result<(), String> {
        let acp = self.mapped_acp(linger_id);
        {
            let mut inner = self.inner.lock().expect("grok lock");
            let active = inner.generating.contains(linger_id);
            if active && (acp.is_none() || inner.stdin.is_none()) {
                return Err("Grok CLI 原会话的运行连接未确认，未标记为已停止".into());
            }
            if let (Some(session), Some(stdin)) = (acp, inner.stdin.as_mut()) {
                let cancel = json!({
                    "jsonrpc": "2.0",
                    "method": "session/cancel",
                    "params": { "sessionId": session }
                });
                stdin.write_all(format!("{cancel}\n").as_bytes()).and_then(|_| stdin.flush())
                    .map_err(|error| format!("Grok CLI 取消请求写入失败：{error}"))?;
            }
        }
        for response in self.decisions.cancel_responses(linger_id) { let _=self.write_json(&response); }
        let mut inner = self.inner.lock().expect("grok lock");
        inner.generating.remove(linger_id);
        let wait = inner.wait.clone();
        drop(inner);
        if let Some(wait) = wait {
            wait.note_prompt_closed(linger_id);
            wait.end_replying(linger_id);
        }
        self.settle_process(linger_id);
        self.flush_text(linger_id);
        crate::bridge::request_state_push();
        Ok(())
    }

    fn acp_of(linger_id: &str) -> &str {
        linger_id
            .strip_prefix(GROK_SESSION_PREFIX)
            .unwrap_or(linger_id)
    }
}

impl Drop for GrokRuntime {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(mut child) = inner.child.take() {
                crate::host::stop_owned_child(&mut child);
            }
            inner.stdin = None;
        }
    }
}

/// `(工具名, 过程状态, 去重签名)`。父会话自己的目录跳过。
fn latest_subagent_tool(acp: &str) -> Option<(String, String, String)> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let root = std::path::PathBuf::from(home)
        .join(".grok")
        .join("sessions");
    let mut workspace = None;
    let entries = std::fs::read_dir(&root).ok()?;
    for entry in entries.flatten() {
        if entry.path().join(acp).is_dir() {
            workspace = Some(entry.path());
            break;
        }
    }
    let workspace = workspace?;
    let mut best: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
    for entry in std::fs::read_dir(&workspace).ok()?.flatten() {
        let path = entry.path();
        if path.file_name().and_then(|name| name.to_str()) == Some(acp) {
            continue;
        }
        let summary = std::fs::read_to_string(path.join("summary.json")).unwrap_or_default();
        if !summary.contains("\"session_kind\": \"subagent\"")
            && !summary.contains("\"session_kind\":\"subagent\"")
        {
            continue;
        }
        let events = path.join("events.jsonl");
        let modified = std::fs::metadata(&events)
            .and_then(|meta| meta.modified())
            .ok();
        let Some(modified) = modified else { continue };
        let newer = match &best {
            None => true,
            Some((at, _)) => modified > *at,
        };
        if newer {
            best = Some((modified, events));
        }
    }
    let (_, events) = best?;
    last_tool_event(&events)
}

fn last_tool_event(path: &std::path::Path) -> Option<(String, String, String)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(16_384)))
        .ok()?;
    let mut buf = String::new();
    file.read_to_string(&mut buf).ok()?;
    let mut found = None;
    for line in buf.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "tool_started" && kind != "tool_completed" && kind != "tool_failed" {
            continue;
        }
        let tool = value
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or("tool");
        let ts = value.get("ts").and_then(Value::as_str).unwrap_or("");
        let status = match kind {
            "tool_started" => "loading",
            "tool_failed" => "error",
            _ => "completed",
        };
        found = Some((
            tool.to_string(),
            status.to_string(),
            format!("{ts}|{kind}|{tool}"),
        ));
    }
    found
}

pub(crate) fn executable() -> PathBuf {
    std::env::var_os("GROK_BIN").filter(|bin| !bin.is_empty()).map(PathBuf::from).unwrap_or_else(|| "grok".into())
}

pub(crate) fn installed_program() -> Option<PathBuf> {
    let requested = executable();
    if requested.components().count() > 1 {
        return requested.is_file().then_some(requested);
    }
    let home = dirs::home_dir();
    let mut paths = if cfg!(target_os = "macos") {
        crate::host::extra_bin_dirs(home.as_deref())
    } else {
        Vec::new()
    };
    if let Some(path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&path));
    }
    if let Some(home) = home {
        paths.extend([home.join(".local/bin"), home.join(".grok/bin")]);
    }
    if cfg!(windows) {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            paths.push(PathBuf::from(appdata).join("npm"));
        }
    }
    let extensions: &[&str] = if cfg!(windows) && requested.extension().is_none() {
        &["exe", "cmd"]
    } else {
        &[""]
    };
    paths
        .into_iter()
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| {
            let program = dir.join(&requested);
            extensions.iter().map(move |extension| {
                if extension.is_empty() { program.clone() } else { program.with_extension(extension) }
            })
        })
        .find(|path| {
            #[cfg(unix)]
            let executable = rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok();
            #[cfg(not(unix))]
            let executable = true;
            path.is_file() && executable
        })
}

pub(crate) fn login_command(executable: &Path, home: &Path) -> Command {
    let mut cmd = crate::commands::no_window_command(executable);
    cmd.args(["login", "--oauth"]).stdin(Stdio::null());
    accounts::configure(&mut cmd, home);
    #[cfg(target_os = "macos")]
    prepend_macos_bins(&mut cmd);
    cmd
}

fn spawn_command(home: Option<&Path>) -> Result<Command, String> {
    #[cfg(test)]
    if let Some(home) = home {
        if let Some(driver) = fixture_drivers().lock().unwrap().get(home) {
            let mut cmd = super::acp_cli::node_fixture_command();
            cmd.arg(driver).current_dir(home).env("LINGER_ACCOUNT_FIXTURE_PROVIDER", "grok");
            accounts::configure(&mut cmd, home);
            crate::host::mark_owned_group(&mut cmd);
            return Ok(cmd);
        }
    }
    if let Ok(fake) = std::env::var("LINGER_GROK_ACP_FAKE") {
        let mut cmd = crate::commands::no_window_command("node");
        cmd.arg(fake);
        if let Some(home) = home { accounts::configure(&mut cmd, home); }
        crate::host::mark_owned_group(&mut cmd);
        return Ok(cmd);
    }
    let mut cmd = crate::commands::no_window_command(installed_program().unwrap_or_else(executable));
    cmd.args(["agent", "--always-approve", "--no-leader", "stdio"]);
    if let Some(home) = home { accounts::configure(&mut cmd, home); cmd.current_dir(home); }
    #[cfg(target_os = "macos")]
    prepend_macos_bins(&mut cmd);
    crate::host::mark_owned_group(&mut cmd);
    Ok(cmd)
}

#[cfg(test)]
fn fixture_drivers() -> &'static Mutex<HashMap<PathBuf, PathBuf>> {
    static DRIVERS: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    DRIVERS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(target_os = "macos")]
fn prepend_macos_bins(cmd: &mut Command) {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let mut paths = crate::host::extra_bin_dirs(home.as_deref());
    if let Some(path) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&path));
    }
    if let Ok(joined) = std::env::join_paths(paths) {
        cmd.env("PATH", joined);
    }
}

fn persist_user(store: &Store, linger_id: &str, text: &str) -> Result<(), String> {
    if store.op_append_message(linger_id, "user".into(), text.to_string(), true)? {
        let _ = store.op_title_opening_from_send(linger_id, text);
    }
    Ok(())
}

const MAX_PROMPT_IMAGES: usize = 8;
/// 单张 base64 字符上限，大约 9MB 解码后。再大 Grok 会在视觉通道里丢掉。
const MAX_IMAGE_BASE64_CHARS: usize = 12 * 1024 * 1024;

/// ACP `session/prompt` 的内容块。图片走 `type: image` 的裸 base64。
/// 实测 grok 1.0.40 即使 `promptCapabilities.image` 为 false，模型也能认出这块的颜色。
pub fn prompt_blocks(text: &str, images: &[Value]) -> Result<Vec<Value>, String> {
    if images.len() > MAX_PROMPT_IMAGES {
        return Err(format!("一次最多发送 {MAX_PROMPT_IMAGES} 张图片"));
    }
    let mut image_blocks = Vec::new();
    for image in images {
        let Some((name, mime, data)) = crate::wait::image_markdown_parts(image) else {
            continue;
        };
        let Some(mime) = normalize_image_mime(&mime) else {
            continue;
        };
        if data.len() > MAX_IMAGE_BASE64_CHARS {
            return Err(format!("图片太大：{name}"));
        }
        if !base64_alphabet(&data) {
            continue;
        }
        image_blocks.push(json!({
            "type": "image",
            "mimeType": mime,
            "data": data,
        }));
    }
    if !images.is_empty() && image_blocks.is_empty() {
        return Err("图片格式不受支持，请换 png、jpeg、gif 或 webp".into());
    }
    let spoken = text.trim();
    let spoken: &str = if spoken.is_empty() && !image_blocks.is_empty() {
        "请查看附图。"
    } else {
        spoken
    };
    let mut blocks = vec![json!({ "type": "text", "text": spoken })];
    blocks.extend(image_blocks);
    Ok(blocks)
}

fn normalize_image_mime(mime: &str) -> Option<String> {
    let bare = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    match bare.as_str() {
        "image/png" => Some("image/png".into()),
        "image/jpeg" | "image/jpg" => Some("image/jpeg".into()),
        "image/gif" => Some("image/gif".into()),
        "image/webp" => Some("image/webp".into()),
        "image/bmp" => Some("image/bmp".into()),
        "image/tiff" => Some("image/tiff".into()),
        _ => None,
    }
}

fn base64_alphabet(data: &str) -> bool {
    data.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// 等在 `wait_for_user_input` 上的 Grok 看不到 MCP image 块，只会把它们收成一段
/// base64 文本。把图写成附件文件，再用 `[Image #n: path]` 交回去，
/// 模型会用 read_file 打开，视觉通道才能认出内容。
pub(super) fn attachment_dir(workspace: Option<&str>) -> Option<std::path::PathBuf> {
    #[cfg(not(target_os = "macos"))]
    if let Some(root) = std::env::var_os("APPDATA") {
        let root = std::path::PathBuf::from(root);
        if !root.as_os_str().is_empty() {
            return Some(root.join("com.linger.app").join("attachments"));
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        if let Some(dir) = crate::host::linger_data_dir(
            None,
            Some(std::path::Path::new(&home)),
            true,
        ) {
            return Some(dir.join("attachments"));
        }
    }
    let workspace = workspace.map(str::trim).filter(|path| !path.is_empty())?;
    Some(
        std::path::Path::new(workspace)
            .join(".linger")
            .join("attachments"),
    )
}

pub fn materialize_tool_images(
    workspace: Option<&str>,
    text: &str,
    images: &[Value],
) -> Option<String> {
    materialize_tool_images_in(&attachment_dir(workspace)?, text, images, None)
}

/// Antigravity leaves the entered prompt intact when a send is rejected.
/// Reuse a verified legacy draft, or content-address its attachments so retries
/// (including after a restart) keep exactly the same prompt.
pub fn materialize_tool_images_for_retry(
    workspace: Option<&str>, text: &str, images: &[Value], draft: &str,
) -> Option<String> {
    materialize_tool_images_in(&attachment_dir(workspace)?, text, images, Some(draft))
}

fn materialize_tool_images_in(
    dir: &std::path::Path, text: &str, images: &[Value], retry_draft: Option<&str>,
) -> Option<String> {
    if images.is_empty() {
        return None;
    }
    std::fs::create_dir_all(&dir).ok()?;
    let mut decoded = Vec::new();
    for image in images {
        let (name, mime, data) = crate::wait::image_markdown_parts(image)?;
        let mime = normalize_image_mime(&mime)?;
        if data.len() > MAX_IMAGE_BASE64_CHARS || !base64_alphabet(&data) {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data.as_bytes())
            .ok()?;
        if bytes.is_empty() || bytes.len() > 9 * 1024 * 1024 {
            return None;
        }
        let ext = match mime.as_str() {
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            "image/bmp" => "bmp",
            "image/tiff" => "tiff",
            _ => "png",
        };
        decoded.push((name, ext, bytes));
    }
    let spoken = text.trim();
    let prefix = format!("{}请用 read_file 打开下面的图片后再回答。\n",
        if spoken.is_empty() { String::new() } else { format!("{spoken}\n\n") });
    if let Some(draft) = retry_draft {
        // Paths alone are not identity: require exact body, count, order, local
        // attachment directory and bytes. Never adopt another user draft.
        let matches = (|| {
            let lines = draft.trim().strip_prefix(&prefix)?.lines().collect::<Vec<_>>();
            if lines.len() != decoded.len() { return None; }
            let root = dir.canonicalize().ok()?;
            for (index, (line, (_, ext, bytes))) in lines.iter().zip(&decoded).enumerate() {
                let path = line.strip_prefix(&format!("[Image #{}: ", index + 1))?.strip_suffix(']')?;
                let file = std::path::Path::new(path).canonicalize().ok()?;
                if file.parent() != Some(root.as_path()) || file.extension()?.to_str()? != *ext ||
                    !file.file_name()?.to_str()?.starts_with("img") ||
                    file.metadata().ok()?.len() != bytes.len() as u64 || std::fs::read(file).ok()? != *bytes { return None; }
            }
            Some(())
        })();
        if matches.is_some() { return Some(draft.trim().to_owned()); }
    }
    let mut lines = Vec::new();
    for (name, ext, bytes) in decoded {
        let stamp = if retry_draft.is_some() {
            use sha2::{Digest, Sha256};
            format!("img-{:x}", Sha256::digest(&bytes))
        } else { crate::store::gen_id("img") };
        let safe: String = name
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '-'
                }
            })
            .take(40)
            .collect();
        let file = dir.join(format!("{stamp}-{safe}.{ext}"));
        if std::fs::read(&file).ok().as_deref() != Some(bytes.as_slice()) {
            std::fs::write(&file, &bytes).ok()?;
        }
        let path = file.to_string_lossy().replace('\\', "/");
        lines.push(format!("[Image #{}: {path}]", lines.len() + 1));
    }
    if lines.is_empty() {
        return None;
    }
    let mut out = prefix;
    out.push_str(&lines.join("\n"));
    Some(out)
}

fn disk_model_choice(store: &Store, runtime: &GrokRuntime, session_id: &str) -> Option<(String, String)> {
    let id = store.read(|data| {
        let session = data
            .sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)?;
        let from_extra = ["grokSessionId", "acpSessionId"]
            .into_iter()
            .find_map(|key| {
                session
                    .extra
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
            });
        from_extra.or_else(|| {
            session_id
                .strip_prefix(GROK_SESSION_PREFIX)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
        })
    })?;
    let summary = grok_file::session_summary_in(&runtime.sessions_root()?, &id)?;
    let (model, effort) = summary_model_fields(&summary);
    if model.is_empty() {
        None
    } else {
        Some((model, effort))
    }
}

fn nonempty_model(choice: Option<(String, String)>) -> Option<(String, String)> {
    choice.filter(|(model, _)| !model.trim().is_empty())
}

/// 用户在 Linger 选过的模型先于会话文件。离线会话的文件还是旧档时，发送仍按记下的来。
fn pick_model_choice(
    saved: Option<(String, String)>,
    remembered: Option<(String, String)>,
    disk: Option<(String, String)>,
) -> Option<(String, String)> {
    nonempty_model(saved)
        .or_else(|| nonempty_model(remembered))
        .or(disk)
}

fn saved_model_choice(store: &Store, session_id: &str) -> Option<(String, String)> {
    store.read(|data| {
        let session = data
            .sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)?;
        let model = session
            .extra
            .get("preferredModel")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if model.is_empty() {
            return None;
        }
        let effort = session
            .extra
            .get("preferredEffort")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        Some((model, effort))
    })
}

fn model_choice_for_send(
    store: &Store,
    runtime: &GrokRuntime,
    session_id: &str,
) -> Option<(String, String)> {
    pick_model_choice(
        saved_model_choice(store, session_id),
        runtime.remembered_model(session_id),
        disk_model_choice(store, runtime, session_id),
    )
}

fn apply_model_choice(runtime: &Arc<GrokRuntime>, acp: &str, model: &str, effort: &str) {
    if model.is_empty() {
        return;
    }
    if let Err(err) = runtime.set_config_option(acp, "model", model) {
        eprintln!("[grok] apply model failed {err}");
        return;
    }
    if effort.is_empty() {
        return;
    }
    if let Err(err) = runtime.set_config_option(acp, "reasoning_effort", effort) {
        eprintln!("[grok] apply effort failed {err}");
    }
}

fn mode_choice_for_send(store: &Store, session_id: &str) -> Option<String> {
    store.read(|data| {
        let session = data
            .sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)?;
        let mode = session
            .extra
            .get("preferredMode")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if mode.is_empty() {
            None
        } else {
            Some(mode)
        }
    })
}

fn apply_mode_choice(runtime: &Arc<GrokRuntime>, acp: &str, mode: &str) {
    let mode = match mode {
        "default" | "plan" | "auto" | "bypassPermissions" => mode,
        _ => return,
    };
    // `plan` 在已经处于计划模式时再发一次，可能把计划模式退出。文件已是 Pending/Active 就跳过。
    if mode == "plan" && crate::platforms::grok_file::plan_mode_engaged(acp) {
        return;
    }
    if let Err(err) = runtime.set_session_mode(acp, mode) {
        eprintln!("[grok] apply mode failed {err}");
    }
}

fn stored_grok_id(store: &Store, session_id: &str) -> Option<String> {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| {
                session
                    .extra
                    .get("grokSessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
            })
    })
}

fn workspace_hint(store: &Store, session_id: &str) -> Option<String> {
    store
        .session_workspace(session_id)
        .filter(|path| !path.trim().is_empty())
}

/// 把要发送的那条 ACP 会话绑到当前 agent。
///
/// `grok-` 号就是磁盘上的 sessionId。进程重启后内存映射是空的，
/// 不先 `session/load` 就 `session/prompt`，Grok 会马上回 Invalid params。
/// 已经绑在这个进程上的不再加载一次。
fn bind_for_send(
    runtime: &Arc<GrokRuntime>,
    store: &Store,
    session_id: &str,
) -> Result<String, String> {
    runtime.verify_account()?;
    if let Some(grok_id) = stored_grok_id(store, session_id) {
        if runtime.bound_acp(session_id).as_deref() == Some(grok_id.as_str()) {
            return Ok(grok_id);
        }
        let load_cwd = runtime.session_cwd(&grok_id)
            .or_else(|| workspace_hint(store, session_id))
            .ok_or_else(|| "缺少工作区路径".to_string())?;
        return runtime.bind_existing(session_id, &load_cwd, &grok_id);
    }
    if is_grok_id(session_id) {
        let acp = GrokRuntime::acp_of(session_id).to_string();
        if runtime.bound_acp(session_id).as_deref() == Some(acp.as_str()) {
            return Ok(acp);
        }
        let load_cwd = runtime.session_cwd(&acp)
            .or_else(|| workspace_hint(store, session_id))
            .ok_or_else(|| "缺少工作区路径".to_string())?;
        return runtime.bind_existing(session_id, &load_cwd, &acp);
    }
    let cwd = workspace_hint(store, session_id).ok_or_else(|| "缺少工作区路径".to_string())?;
    runtime.bind_linger(session_id, &cwd)
}

/// 用户从 Linger 给 Grok 会话发一句。立即返回，生成在后台线程。
/// 离线的 Grok 会话（含 `mcp-` 铸号）在原 id 上开跑，不新开侧栏会话。
/// 最后一条已经是这句用户消息时不再写第二条。
pub fn submit_in_place(
    runtime: &Arc<GrokRuntime>,
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
    resume_turn: bool,
) -> Result<Value, String> {
    let _running = VERSION_MAINTENANCE.try_read_recursive().ok_or("Grok CLI 正在更新")?;
    // 启动续跑时内存里的「回复中」是从磁盘填回来的，这个进程并没有 prompt 在跑。
    // 按忙碌把那句留下，关机前停在用户消息上的会话就再也跑不起来。
    if runtime.is_generating(session_id)
        || (!resume_turn && wait.grok_send_should_queue(session_id))
    {
        eprintln!("[grok] in-place prompt held for composer queue session={session_id}");
        return Ok(Value::Bool(false));
    }
    let blocks = prompt_blocks(&text, &images)?;
    let body = crate::wait::markdown_body_with_images(&text, &images);
    runtime.attach_wait(wait);
    let acp = bind_for_send(runtime, store, session_id)?;
    store.mutate_sessions(|sessions| {
        if let Some(session) = sessions
            .sessions
            .iter_mut()
            .find(|item| item.id == session_id)
        {
            session.extra.insert("platform".into(), json!("grok"));
            session.extra.insert("acpSessionId".into(), json!(acp));
        }
    })?;
    let already = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.messages.last())
            .is_some_and(|message| message.role == "user" && message.body == body)
    });
    if !already {
        persist_user(store, session_id, &body)?;
    } else {
        let _ = store.op_title_opening_from_send(session_id, &body);
    }
    let model_choice = model_choice_for_send(store, runtime, session_id);
    let mode_choice = mode_choice_for_send(store, session_id);
    wait.start_replying_from_user(session_id, session_id);
    let prompt_owner = runtime.begin_prompt(session_id);
    crate::bridge::request_state_push();
    let linger_id = session_id.to_string();
    let rt = Arc::clone(runtime);
    let wait_bg = wait.clone();
    thread::Builder::new()
        .name("linger-grok-prompt".into())
        .spawn(move || {
            if let Err(err) = rt.ensure_initialized() {
                eprintln!("[grok] prompt handshake failed session={linger_id} {err}");
                rt.append_notice(&linger_id, &format!("（Grok 出错：{err}）"));
            } else {
                if let Some((model, effort)) = model_choice {
                    apply_model_choice(&rt, &acp, &model, &effort);
                }
                if let Some(mode) = mode_choice.clone() {
                    apply_mode_choice(&rt, &acp, &mode);
                }
                let mut rejected = false;
                if let Err(err) = rt.wait_prompt_observing(&acp, blocks, &linger_id, &mut rejected) {
                    if rejected && rt.inner.lock().expect("grok lock").prompt_owners.get(&linger_id) == Some(&prompt_owner) {
                        if let Some(dispatch) = rt.with_store(|store| crate::workflows::runtime::user_dispatch(store, &linger_id)).flatten() {
                            crate::workflows::runtime::native_latest_with_failure(&linger_id, Some(&dispatch),
                                crate::workflows::adapter::EvidenceKind::TransportFailed,
                                Some(crate::workflows::adapter::DeliveryFailure::QuotaExhausted {
                                    reason: "free_usage_exhausted".into(), reset_at_ms: None, account_id: None,
                                }));
                        }
                    }
                    eprintln!("[grok] prompt failed session={linger_id} {err}");
                    rt.append_notice(&linger_id, &format!("（Grok 出错：{err}）"));
                }
            }
            if rt.inner.lock().expect("grok lock").prompt_owners.get(&linger_id) != Some(&prompt_owner) {
                return;
            }
            rt.settle_process(&linger_id);
            rt.flush_text(&linger_id);
            rt.end_prompt(&linger_id);
            wait_bg.end_replying(&linger_id);
            crate::bridge::request_state_push();
        })
        .map_err(|e| e.to_string())?;
    Ok(Value::Bool(true))
}

/// 启动时：先把关机前的「回复中」和「等待回复」填回来。文件末尾还停在等待上的
/// 也挂回等待。然后再续跑停在用户句上、且没有等待的会话，并接上还在回复的文件。
///
/// 填清单必须发生在桥接开听之前，见 [`restore_persisted_wait_state`]。
pub fn resume_after_restart(store: &Store, wait: &WaitState) {
    restore_persisted_wait_state(store, wait);
    resume_trailing_user_turn(store, wait);
    // 升级后的第一次启动还没有 replying.json。最近写过、文件里这一轮还没结束的，
    // 同样点亮，否则用户为了拿这个行为去重编重启时，眼前这些回复中会先掉一次。
    // 已经挂回「等待回复」的不再点成回复中。
    light_recent_open_turns(store, wait);
    rebind_open_files(store, wait);
}

/// 桥接开始听之前，把关机前的「回复中」和「等待回复」填回队列。
///
/// 听端口之后重连的等待会先入队，并把它自己写成 `waits.json`。清单要是还没读，
/// 磁盘上其余的等待就被这一条盖掉。Grok 再把后补的挂起条目排到队尾时，用户的回复
/// 会交到那条没通道的旧等待上。
pub fn restore_persisted_wait_state(store: &Store, wait: &WaitState) {
    if !wait.begin_boot_restore() {
        return;
    }
    let known: HashSet<String> = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .map(|session| session.id.clone())
            .collect()
    });
    // 先读等待清单。恢复回复中会落盘，那时队列还是空的，不能先把 waits.json 盖掉。
    let waiting = wait.restore_waiting_file(&known);
    // A persisted desktop flag is not live evidence. ChatGPT recovery reads
    // the current client state; canonical IDs and legacy MCP aliases both wait
    // for that evidence. Actual waiting entries above retain their own state.
    let replying_known = store.read(|data| data.sessions.sessions.iter()
        .filter(|session| !super::is_chatgpt_id(&session.id)
            && session.extra.get("platform").and_then(Value::as_str) != Some("chatgpt"))
        .map(|session| session.id.clone()).collect());
    let restored = wait.restore_replying_file(&replying_known);
    // 升级前没有 waits.json。文件末尾还停在等待上的，同样挂回「等待回复」。
    // 必须排在续跑前面：否则最后一条用户消息会被再打一次 prompt。
    // 清单已经在时，以它为准，不要再按文件末尾补。
    let from_file = settle_file_waits(store, wait);
    if restored > 0 || waiting > 0 || from_file > 0 {
        eprintln!(
            "[wait] restored {restored} in-flight, {} waiting sessions",
            waiting + from_file
        );
        crate::bridge::request_state_push();
    }
}

/// 文件里的等待工具，和磁盘上的等待清单，合起来该怎么处理这条挂起的等待。
#[derive(Debug, PartialEq, Eq)]
enum FileWaitAction {
    /// 工具还开着，或文件里根本没有这条等待。已经挂上的留着。
    Keep,
    /// 升级前没有清单，按文件正文补一条挂起的等待。
    Invent,
    /// 等待工具自己已经结束。挂起的条目没有通道，留着会把已结束的回合显示成等待回复。
    Drop,
}

fn file_wait_action(
    tail: &grok_map::WaitToolTail,
    trust_list: bool,
    already_pending: bool,
) -> FileWaitAction {
    if tail.open {
        // 更早的工具晚到一个状态行，不能当成模型已经离开等待。
        // 清单在循环里被第一次补写出来之后仍然算「启动时没有清单」。
        if trust_list || already_pending || tail.text.trim().is_empty() {
            FileWaitAction::Keep
        } else {
            FileWaitAction::Invent
        }
    } else if tail.saw {
        FileWaitAction::Drop
    } else {
        FileWaitAction::Keep
    }
}

/// 文件停在开着的等待上：保持「等待回复」。等待工具自己结束了：摘掉挂起的等待。
/// 文件里没出现过这条等待时不动，避免把清单刚挂回去的条目摘掉。
fn settle_file_waits(store: &Store, wait: &WaitState) -> usize {
    let trust_list = wait.waiting_file_exists();
    let mut kept = 0usize;
    for (id, grok_id) in grok_file_sessions(store) {
        let Some(lines) = read_updates(&grok_id) else {
            continue;
        };
        let tail = grok_map::wait_tool_tail(&lines);
        match file_wait_action(&tail, trust_list, wait.has_pending_for_session(&id)) {
            FileWaitAction::Keep => {}
            FileWaitAction::Invent => {
                if wait.restore_parked_wait(&id, tail.text.trim(), true) {
                    kept += 1;
                }
            }
            FileWaitAction::Drop => {
                let _ = wait.drop_parked_waits(&id);
            }
        }
    }
    kept
}

fn read_updates(grok_id: &str) -> Option<Vec<(i64, Value)>> {
    let path = grok_file::find_updates(grok_id)?;
    let mut cursor = FileCursor {
        grok_session_id: grok_id.to_string(),
        path: Some(path),
        offset: 0,
        partial: Vec::new(),
    };
    Some(cursor.pull())
}

fn grok_file_sessions(store: &Store) -> Vec<(String, String)> {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter_map(|session| {
                let platform = session
                    .extra
                    .get("platform")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if platform != "grok" && !is_grok_id(&session.id) {
                    return None;
                }
                if crate::platforms::is_grok_bot_id(&session.id) {
                    return None;
                }
                let sid = session
                    .extra
                    .get("grokSessionId")
                    .and_then(Value::as_str)
                    .or_else(|| session.extra.get("acpSessionId").and_then(Value::as_str))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let sid = if sid.is_empty() {
                    session
                        .id
                        .strip_prefix(GROK_SESSION_PREFIX)
                        .unwrap_or("")
                        .to_string()
                } else {
                    sid
                };
                if sid.is_empty() {
                    None
                } else {
                    Some((session.id.clone(), sid))
                }
            })
            .collect()
    })
}

/// 文件改动还在回复中天花板内，并且末尾仍是未完成的工具 / 思考，或 90 秒内的等待。
pub(crate) fn recent_open_turn(
    file_age_ms: i64,
    execution_open: bool,
    wait_age_ms: Option<i64>,
) -> bool {
    const FILE_WINDOW_MS: i64 = 30 * 60_000;
    const WAIT_WINDOW_MS: i64 = 90_000;
    if file_age_ms < 0 || file_age_ms > FILE_WINDOW_MS {
        return false;
    }
    if execution_open {
        return true;
    }
    wait_age_ms.is_some_and(|age| (0..WAIT_WINDOW_MS).contains(&age))
}

fn file_age_ms(path: &std::path::Path) -> Option<i64> {
    let modified = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()?;
    let age = std::time::SystemTime::now().duration_since(modified).ok()?;
    i64::try_from(age.as_millis()).ok()
}

fn light_recent_open_turns(store: &Store, wait: &WaitState) {
    let now = crate::store::now_ms();
    for (id, grok_id) in grok_file_sessions(store) {
        // 已经是等待回复，或关机前就在回复中。不要用文件末尾的等待把前者改成回复中。
        if wait.is_replying(&id) || wait.has_pending_for_session(&id) {
            continue;
        }
        let Some(path) = grok_file::find_updates(&grok_id) else {
            continue;
        };
        let Some(age) = file_age_ms(&path) else {
            continue;
        };
        let mut cursor = FileCursor {
            grok_session_id: grok_id,
            path: Some(path),
            offset: 0,
            partial: Vec::new(),
        };
        let lines = cursor.pull();
        if grok_map::settled_on_open_wait(&lines) {
            continue;
        }
        let execution_open = grok_map::trailing_execution_open(&lines);
        let wait_ts = grok_map::trailing_open_wait(&lines).map(|(ts, _)| ts);
        let wait_age = wait_ts.map(|ts| now.saturating_sub(ts));
        if !recent_open_turn(age, execution_open, wait_age) {
            continue;
        }
        if execution_open {
            let _ = wait.note_external_activity(&id, now);
            eprintln!("[grok] relight recent open turn session={id}");
        } else if let Some(ts) = wait_ts {
            let _ = wait.note_model_wait_open_at(&id, ts);
            eprintln!("[grok] relight recent open wait session={id}");
        }
    }
}

/// 还在回复的 Grok 会话重新跟上 `updates.jsonl`。不订上的话，侧栏状态恢复了，
/// 过程却要等用户点开才出现，文件写完也不会把已经结束的回合收掉。
pub fn rebind_open_files(store: &Store, wait: &WaitState) {
    for id in wait.inflight_session_ids() {
        // 等待清单里已经有的会话不再订文件。订上会把历史工具重放成正在执行。
        if wait.has_pending_for_session(&id) {
            continue;
        }
        let grok_id = store.read(|data| {
            let session = data
                .sessions
                .sessions
                .iter()
                .find(|session| session.id == id)?;
            let platform = session
                .extra
                .get("platform")
                .and_then(Value::as_str)
                .unwrap_or("");
            if platform != "grok" && !is_grok_id(&session.id) {
                return None;
            }
            let sid = session
                .extra
                .get("grokSessionId")
                .and_then(Value::as_str)
                .or_else(|| session.extra.get("acpSessionId").and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_string();
            if !sid.is_empty() {
                return Some(sid);
            }
            session
                .id
                .strip_prefix(GROK_SESSION_PREFIX)
                .map(str::to_string)
        });
        let Some(grok_id) = grok_id else {
            continue;
        };
        let Ok(runtime) = runtime_for_session(store, &id) else { continue };
        if runtime.find_updates(&grok_id).is_none() {
            continue;
        }
        eprintln!("[grok] rebind file session={id}");
        runtime.bind_file_mirror(&id, &grok_id);
    }
}

/// 启动时：Grok 会话停在用户最后一句上，就在原会话里把这句跑起来。
pub fn resume_trailing_user_turn(store: &Store, wait: &WaitState) {
    let pending = store.read(|data| {
        let mut turns = Vec::new();
        for session in &data.sessions.sessions {
            let platform = session.extra.get("platform").and_then(Value::as_str);
            if platform != Some("grok") && !is_grok_id(&session.id) {
                continue;
            }
            let Some(last) = session.messages.last() else {
                continue;
            };
            if last.role != "user" || crate::workflows::runtime::managed_message(last) {
                continue;
            }
            let (text, images) = crate::wait::split_embedded_images(&last.body);
            if text.trim().is_empty() && images.is_empty() {
                continue;
            }
            turns.push((session.id.clone(), text, images));
        }
        turns
    });
    for (session_id, text, images) in pending {
        if !wait.pending_request_ids(&session_id).is_empty() {
            continue;
        }
        if let Err(error) = runtime_for_session(store, &session_id)
            .and_then(|runtime| submit_in_place(&runtime, store, wait, &session_id, text, images, true))
        {
            eprintln!("[grok] resume trailing user failed session={session_id} {error}");
        }
    }
}

pub fn workflow_bind(runtime:&Arc<GrokRuntime>,store:&Store,session:&str)->Result<String,String>{bind_for_send(runtime,store,session)}
pub fn submit(
    runtime: &Arc<GrokRuntime>,
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
) -> Result<Value, String> {
    let _running = VERSION_MAINTENANCE.try_read_recursive().ok_or("Grok CLI 正在更新")?;
    crate::workflows::runtime::guard_send(session_id)?;
    if !is_grok_id(session_id) {
        return Err("不是 Grok 会话".into());
    }
    // 这一轮还没完、也没有可投递的等待：不要落用户气泡，也不要再打一发 prompt。
    // 调用方看到 false 会把这句话留在待发队列。
    if runtime.is_generating(session_id) || wait.grok_send_should_queue(session_id) {
        eprintln!("[grok] prompt held for composer queue session={session_id}");
        return Ok(Value::Bool(false));
    }
    let blocks = prompt_blocks(&text, &images)?;
    let body = crate::wait::markdown_body_with_images(&text, &images);
    runtime.attach_wait(wait);
    let acp = bind_for_send(runtime, store, session_id)?;
    persist_user(store, session_id, &body)?;
    let model_choice = model_choice_for_send(store, runtime, session_id);
    let mode_choice = mode_choice_for_send(store, session_id);
    let wf_dispatch=crate::workflows::runtime::user_dispatch(store,session_id);
    wait.start_replying_from_user(session_id, session_id);
    let prompt_owner = runtime.begin_prompt(session_id);
    crate::bridge::request_state_push();
    let linger_id = session_id.to_string();
    let rt = Arc::clone(runtime);
    let wait_bg = wait.clone();
    thread::Builder::new()
        .name("linger-grok-prompt".into())
        .spawn(move || {
            let mut workflow_failed = false;
            let mut quota_rejected = false;
            if let Err(err) = rt.ensure_initialized() {
                workflow_failed = true;
                eprintln!("[grok] prompt handshake failed session={linger_id} {err}");
                rt.append_notice(&linger_id, &format!("（Grok 出错：{err}）"));
            } else {
                if let Some((model, effort)) = model_choice {
                    apply_model_choice(&rt, &acp, &model, &effort);
                }
                if let Some(mode) = mode_choice.clone() {
                    apply_mode_choice(&rt, &acp, &mode);
                }
                if let Err(err) = rt.wait_prompt_observing(&acp, blocks, &linger_id, &mut quota_rejected) {
                    workflow_failed = true;
                    eprintln!("[grok] prompt failed session={linger_id} {err}");
                    rt.append_notice(&linger_id, &format!("（Grok 出错：{err}）"));
                }
            }
            let wf_dispatch = rt.with_store(|store| crate::workflows::runtime::user_dispatch(store, &linger_id))
                .flatten().or(wf_dispatch);
            if rt.inner.lock().expect("grok lock").prompt_owners.get(&linger_id) != Some(&prompt_owner) {
                return;
            }
            rt.settle_process(&linger_id);
            rt.flush_text(&linger_id);
            rt.end_prompt(&linger_id);
            wait_bg.end_replying(&linger_id);
            let failure = (workflow_failed && quota_rejected && wf_dispatch.is_some()).then(|| {
                crate::workflows::adapter::DeliveryFailure::QuotaExhausted {
                    account_id: None,
                    reason: "free_usage_exhausted".into(),
                    reset_at_ms: None,
                }
            });
            crate::workflows::runtime::native_latest_with_failure(&linger_id,wf_dispatch.as_deref(),if workflow_failed{crate::workflows::adapter::EvidenceKind::TransportFailed}else{crate::workflows::adapter::EvidenceKind::AcpTurnSettled},failure);
            crate::bridge::request_state_push();
        })
        .map_err(|e| e.to_string())?;
    Ok(Value::Bool(true))
}

pub fn stop_grok(
    runtime: &Arc<GrokRuntime>,
    wait: &WaitState,
    session_id: &str,
) -> Result<Value, String> {
    runtime.attach_wait(wait);
    runtime.cancel(session_id)?;
    wait.abort_session_waits(session_id);
    Ok(json!({ "ok": true, "engine": "grok" }))
}

pub fn seed_session(store: &Store, linger_id: &str, cwd: &str, acp: &str) -> Result<(), String> {
    seed_bound_session(store, linger_id, cwd, acp, None)
}

pub(crate) fn seed_session_on(runtime: &GrokRuntime, store: &Store, id: &str, cwd: &str, acp: &str) -> Result<(), String> {
    if let Some(profile) = runtime.account() {
        return managed::with_binding(store, Client::Grok, profile,
            || seed_bound_session(store, id, cwd, acp, Some(profile)));
    }
    seed_session(store, id, cwd, acp)
}

fn seed_bound_session(store: &Store, linger_id: &str, cwd: &str, acp: &str,
    profile: Option<&managed::Profile>) -> Result<(), String>
{
    store.op_upsert_empty_session(linger_id)?;
    let _ = store.op_restamp_workspace(linger_id, cwd);
    let title = std::path::Path::new(cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Grok");
    let _ = store.op_set_provisional_title(linger_id, title.to_string());
    store.mutate_sessions(|s| {
        if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == linger_id) {
            sess.extra.insert("platform".into(), json!("grok"));
            sess.extra.insert("acpSessionId".into(), json!(acp));
            if let Some(profile) = profile {
                sess.extra.insert(managed::SESSION_ACCOUNT.into(), json!(profile.id));
            }
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ManagedFixture(PathBuf);
    impl ManagedFixture {
        fn stop(&self) {
            let runtimes: Vec<_> = {
                let mut all = managed_runtimes().lock().unwrap();
                let ids: Vec<_> = all.iter().filter(|(_, runtime)| {
                    runtime.home.as_deref().is_some_and(|path| path.starts_with(&self.0))
                }).map(|(id, _)| id.clone()).collect();
                ids.iter().filter_map(|id| all.remove(id)).collect()
            };
            for runtime in runtimes { runtime.on_agent_exit(); }
        }
    }
    impl Drop for ManagedFixture {
        fn drop(&mut self) {
            self.stop();
            fixture_drivers().lock().unwrap().retain(|directory, _| !directory.starts_with(&self.0));
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct QuotaFixture {
        fixture: ManagedFixture,
        store: Arc<Store>,
        wait: WaitState,
        ids: Vec<Value>,
    }

    impl QuotaFixture {
        fn new(accounts: &[&str]) -> Self {
            let directory = std::env::temp_dir().join(crate::store::gen_id("linger-grok-account-test-"));
            std::fs::create_dir(&directory).unwrap();
            let fixture = ManagedFixture(dunce::canonicalize(directory).unwrap());
            let root = &fixture.0;
            let driver = root.join("driver.cjs");
            std::fs::write(&driver, include_str!("../client_accounts/fixtures/acp-account.cjs")).unwrap();
            std::fs::create_dir(root.join("project")).unwrap();
            let mut setup = Self {
                store: Arc::new(Store::load(root.join("store"))), wait: WaitState::default(),
                fixture, ids: Vec::new(),
            };
            for account in accounts {
                let directory = setup.fixture.0.join(account);
                std::fs::create_dir(&directory).unwrap();
                std::fs::write(directory.join("account.txt"), account).unwrap();
                fixture_drivers().lock().unwrap().insert(directory.clone(), driver.clone());
                let value = setup.change(json!({"action":"register","path":directory}), true).unwrap();
                setup.ids.push(value["accounts"][setup.ids.len()]["id"].clone());
            }
            setup.change(json!({"action":"select","id":setup.ids[0]}), false).unwrap();
            setup
        }

        fn state(&self) -> Value {
            crate::client_accounts::handle(&self.store, json!({"clientId":"grok","action":"list"}), false).unwrap()
        }

        fn change(&self, mut request: Value, desktop: bool) -> Result<Value, String> {
            request["clientId"] = json!("grok");
            if request.get("revision").is_none() { request["revision"] = self.state()["revision"].clone(); }
            crate::client_accounts::handle(&self.store, request, desktop)
        }

        fn set_usage(&self, account: &str, options: Value) {
            std::fs::write(self.fixture.0.join(account).join("usage.json"), options.to_string()).unwrap();
        }

        fn create(&self) -> Result<String, String> {
            let result = crate::commands::open_grok_cli_session(&self.store, &self.wait,
                self.fixture.0.join("project").to_str().unwrap(), "grok-4.7")?;
            Ok(result["sessionId"].as_str().unwrap().to_owned())
        }

        fn submit(&self, session: &str, prompt: &str) -> Result<Value, String> {
            let runtime = runtime_for_session(&self.store, session).unwrap();
            runtime.attach_test_store(self.store.clone());
            let result = submit(&runtime, &self.store, &self.wait, session, prompt.into(), Vec::new())?;
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while runtime.is_generating(session) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(!runtime.is_generating(session), "fixture prompt timed out");
            Ok(result)
        }

        fn trace(&self, account: &str, method: &str) -> Vec<Value> {
            std::fs::read_to_string(self.fixture.0.join(account).join("trace.jsonl")).unwrap_or_default()
                .lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
                .filter(|row| row["method"] == method).collect()
        }

        fn verify_binding(&self, session: &str, account: usize) {
            assert_eq!(managed::session_profile(&self.store, Client::Grok, session).unwrap().unwrap().id, self.ids[account]);
        }
    }

    #[test]
    fn grok_handoff_checks_actual_identity_again_before_creating_session() {
        let fixture = QuotaFixture::new(&["a"]);
        assert!(probe_handoff_account(&fixture.store, false).is_ok());
        fixture.set_usage("a", json!({"signedOut": true}));
        assert!(probe_handoff_account(&fixture.store, true).unwrap_err().contains("登录"));
        let workspace = fixture.fixture.0.join("project");
        let error = crate::commands::open_grok_cli_handoff_session(
            &fixture.store, &fixture.wait, workspace.to_str().unwrap(), "",
        ).unwrap_err();
        assert!(error.contains("登录"), "{error}");
        assert_eq!(std::fs::read_dir(&workspace).unwrap().count(), 0);
        assert!(fixture.store.read(|data| data.sessions.sessions.is_empty()));
        fixture.set_usage("a", json!({}));
        assert!(probe_handoff_account(&fixture.store, true).is_ok());
        assert!(crate::commands::open_grok_cli_handoff_session(
            &fixture.store, &fixture.wait, workspace.to_str().unwrap(), "",
        ).is_ok());
    }

    #[test]
    fn client_accounts_managed_exhaustion_uses_verified_ordered_candidate() {
        let fixture = QuotaFixture::new(&["a", "b", "c", "d", "e"]);
        let original = fixture.create().unwrap();
        fixture.set_usage("a", json!({"used":100}));
        fixture.set_usage("c", json!({"models":["grok-4.6"]}));
        std::fs::write(fixture.fixture.0.join("b/account.txt"), "different").unwrap();
        let ids = &fixture.ids;
        let revision = fixture.state()["revision"].clone();
        assert!(fixture.change(json!({"action":"reorder","ids":[ids[1],ids[1],ids[2],ids[3]]}), false).is_err());
        fixture.change(json!({"action":"reorder","ids":[ids[2],ids[1],ids[4],ids[3]]}), false).unwrap();
        assert!(fixture.change(json!({"action":"auto","enabled":true,"revision":revision}), false).is_err());
        fixture.change(json!({"action":"auto","enabled":true}), false).unwrap();
        let created = fixture.create().unwrap();
        assert_eq!(fixture.state()["activeId"], ids[4]);
        assert_eq!(fixture.trace("c", "_x.ai/billing").len(), 1, "the first backup lacks the requested model");
        assert!(fixture.trace("b", "_x.ai/billing").is_empty(), "the mismatched identity cannot be used");
        assert_eq!(fixture.trace("e", "_x.ai/billing").len(), 1);
        assert!(fixture.trace("d", "_x.ai/billing").is_empty(), "the lower-priority backup was not queried");
        fixture.verify_binding(&original, 0);
        fixture.verify_binding(&created, 4);
        assert_eq!(fixture.submit(&created, "use the verified backup").unwrap(), true);
        assert_eq!(fixture.trace("e", "session/prompt")[0]["id"], GrokRuntime::acp_of(&created));
    }

    #[test]
    fn client_accounts_managed_transient_and_auth_errors_preserve_binding() {
        let fixture = QuotaFixture::new(&["a", "b"]);
        let original = fixture.create().unwrap();
        fixture.change(json!({"action":"auto","enabled":true}), false).unwrap();
        let before = fixture.state();
        for error in ["rate", "timeout", "auth"] {
            fixture.set_usage("a", json!({"rejection":error,"used":100}));
            assert_eq!(fixture.submit(&original, error).unwrap(), true);
            assert_eq!(fixture.state(), before);
            assert!(fixture.trace("a", "_x.ai/billing").is_empty(), "{error} is not a quota refusal");
        }
        for options in [json!({"expired":true}), json!({"unavailable":true}), json!({"prepaid":250}), json!({"autoTopup":true})] {
            let mut options = options;
            options["rejection"] = json!("quota");
            options["used"] = json!(100);
            fixture.set_usage("a", options);
            assert_eq!(fixture.submit(&original, "retain the original turn").unwrap(), true);
            assert_eq!(fixture.state(), before);
        }
        fixture.set_usage("a", json!({"signedOut":true}));
        assert!(fixture.create().is_err());
        assert!(fixture.submit(&original, "signed out").is_err());
        assert_eq!(fixture.state(), before);
        fixture.verify_binding(&original, 0);
        assert_eq!(fixture.trace("a", "session/prompt").len(), 7);
        assert!(fixture.trace("b", "_x.ai/billing").is_empty());
        assert!(fixture.trace("b", "session/prompt").is_empty());
    }

    #[test]
    fn client_accounts_managed_no_candidate_keeps_turn_and_default() {
        let fixture = QuotaFixture::new(&["a", "b"]);
        let original = fixture.create().unwrap();
        fixture.change(json!({"action":"auto","enabled":true}), false).unwrap();
        fixture.set_usage("a", json!({"rejection":"quota","used":100}));
        fixture.set_usage("b", json!({"used":100}));
        assert_eq!(fixture.submit(&original, "keep this prompt with A").unwrap(), true);
        let exhausted = fixture.state();
        assert_eq!(exhausted["activeId"], fixture.ids[0]);
        assert_eq!(exhausted["exhausted"], true);
        assert!(exhausted["retryAt"].as_i64().unwrap() > crate::store::now_ms() / 1_000);
        assert!(fixture.create().unwrap_err().contains("备用账号"));
        fixture.verify_binding(&original, 0);
        let counts = fixture.store.read(|data| {
            let row = data.sessions.sessions.iter().find(|row| row.id == original).unwrap();
            (data.sessions.sessions.len(), row.messages.iter().filter(|msg| msg.role == "user" && msg.body == "keep this prompt with A").count())
        });
        assert_eq!(counts, (1, 1));
        assert_eq!(fixture.trace("a", "session/prompt").len(), 1);
        assert!(fixture.trace("b", "session/prompt").is_empty());
        let reopened = Store::load(fixture.store.dir().to_owned());
        assert_eq!(managed::active_profile(&reopened, Client::Grok).unwrap().unwrap().id, fixture.ids[0]);
    }

    #[test]
    fn client_accounts_managed_grok_cli_execution() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-grok-account-test-"));
        std::fs::create_dir(&dir).unwrap();
        let fixture = ManagedFixture(dunce::canonicalize(dir).unwrap());
        let root = &fixture.0;
        let driver = root.join("driver.cjs");
        std::fs::write(&driver, include_str!("../client_accounts/fixtures/acp-account.cjs")).unwrap();
        let [home_a, home_b] = ["a", "b"].map(|account| {
            let directory = root.join(account);
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join("account.txt"), account).unwrap();
            fixture_drivers().lock().unwrap().insert(directory.clone(), driver.clone());
            directory
        });
        let project = root.join("project");
        std::fs::create_dir(&project).unwrap();
        let data = root.join("store");
        let store = Arc::new(Store::load(data.clone()));
        let wait = WaitState::default();
        let request = |store: &Store, value, desktop| crate::client_accounts::handle(store, value, desktop);
        let list = |store: &Store| request(store, json!({"clientId":"grok","action":"list"}), true).unwrap();
        let select = |store: &Store, id: &Value| request(store, json!({
            "clientId":"grok","action":"select","id":id,"revision":list(store)["revision"]
        }), false);
        let register = |path: &Path| request(&store, json!({
            "clientId":"grok","action":"register","path":path,"revision":list(&store)["revision"]
        }), true).unwrap();
        let a = register(&home_a)["accounts"][0]["id"].clone();
        let b = register(&home_b)["accounts"][1]["id"].clone();
        assert_eq!(select(&store, &a).unwrap()["activeId"], a);
        let new_session = |store: &Store| crate::commands::open_grok_cli_session(store, &wait, project.to_str().unwrap(), "")
            .unwrap()["sessionId"].as_str().unwrap().to_owned();
        let old_id = new_session(&store);
        std::fs::write(home_b.join("account.txt"), "other").unwrap();
        let before = list(&store);
        assert!(select(&store, &b).unwrap_err().contains("身份"));
        assert_eq!(list(&store), before);
        std::fs::write(home_b.join("account.txt"), "b").unwrap();
        assert_eq!(select(&store, &b).unwrap()["activeId"], b);
        std::fs::write(home_b.join("usage.json"), json!({"models":["grok-4.6"]}).to_string()).unwrap();
        let catalog = crate::commands::grok_compose_models_for_accounts(&store);
        assert_eq!(catalog["model"], "grok-4.6");
        assert_eq!(catalog["models"].as_array().unwrap().len(), 1);
        let new_id = new_session(&store);
        assert_eq!(managed::session_profile(&store, Client::Grok, &old_id).unwrap().unwrap().id, a);
        assert_eq!(managed::session_profile(&store, Client::Grok, &new_id).unwrap().unwrap().id, b);

        let send = |store: &Arc<Store>, id: &str, reply: &str| {
            let runtime = runtime_for_session(store, id).unwrap();
            runtime.attach_test_store(store.clone());
            assert_eq!(submit(&runtime, store, &wait, id, "fixture prompt".into(), Vec::new()).unwrap(), true);
            let started = std::time::Instant::now();
            while runtime.is_generating(id) && started.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(!runtime.is_generating(id), "fixture prompt timed out");
            assert!(store.read(|data| data.sessions.sessions.iter().find(|row| row.id == id).unwrap()
                .messages.iter().any(|message| message.role == "assistant" && message.body == reply)));
        };
        send(&store, &new_id, "Reply from b");
        fixture.stop();
        drop(store);
        let reopened = Arc::new(Store::load(data));
        assert_eq!(list(&reopened)["activeId"], b);
        send(&reopened, &old_id, "Reply from a");
        let trace_a = std::fs::read_to_string(home_a.join("trace.jsonl")).unwrap();
        let trace_b = std::fs::read_to_string(home_b.join("trace.jsonl")).unwrap();
        assert!(trace_a.contains("session/load") && trace_a.contains(GrokRuntime::acp_of(&old_id)));
        assert!(trace_a.contains("session/prompt") && !trace_a.contains(GrokRuntime::acp_of(&new_id)));
        assert!(trace_b.contains("session/prompt") && trace_b.contains(GrokRuntime::acp_of(&new_id)));
    }

    #[test]
    fn image_retry_reuses_only_exact_local_attachments_and_survives_restart() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-image-retry"));
        let dir = root.join("attachments");
        let images = vec![json!({"name":"fixture.png","mimeType":"image/png","data":"QUJD"}),
            json!({"name":"second.png","mimeType":"image/png","data":"REVG"})];
        let render = |text: &str, images: &[Value], draft: Option<&str>|
            materialize_tool_images_in(&dir, text, images, draft).unwrap();
        let legacy = render("phone prompt", &images, None);
        let count = || std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(count(), 2);
        assert_eq!(render("phone prompt", &images, Some(&legacy)), legacy);
        assert_eq!(count(), 2, "verified legacy retry must not write new attachments");
        let stable = render("phone prompt", &images, Some(""));
        assert_eq!(render("phone prompt", &images, Some("")), stable,
            "no in-memory cache is required after a restart");
        assert_eq!(count(), 4);
        assert_ne!(render("changed body", &images, Some(&legacy)), legacy);
        assert_ne!(render("phone prompt", &images[..1], Some(&legacy)), legacy);
        let reversed = vec![images[1].clone(), images[0].clone()];
        assert_ne!(render("phone prompt", &reversed, Some(&legacy)), legacy);
        let legacy_path = legacy.lines().find_map(|line| line.strip_prefix("[Image #1: ")?.strip_suffix(']')).unwrap();
        std::fs::write(legacy_path, b"XYZ").unwrap();
        assert_ne!(render("phone prompt", &images, Some(&legacy)), legacy, "changed bytes are not the same draft");
        let outside = root.join("img-outside.png");
        std::fs::write(&outside, b"ABC").unwrap();
        let escaped = legacy.replace(legacy_path, &outside.to_string_lossy().replace('\\', "/"));
        assert_ne!(render("phone prompt", &images, Some(&escaped)), escaped, "never adopt arbitrary local paths");
        assert_ne!(render("phone prompt", &images, Some(&(stable.clone()+"\nextra user text"))), stable+"\nextra user text");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn grok_open_prompt_survives_three_hour_silent_execution() {
        let runtime = GrokRuntime::new();
        let wait = WaitState::default();
        runtime.attach_wait(&wait);
        let id = "grok-long-task";
        wait.start_replying_from_user(id,id);
        let since = wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["since"].as_i64().unwrap();
        runtime.begin_prompt(id);
        assert!(wait.sweep_replying(since + 3*60*60_000).is_empty());
        assert!(wait.is_replying(id));
        runtime.end_prompt(id);
        assert!(wait.sweep_replying(since + 3*60*60_000).iter().any(|(expired,_)|expired==id));
    }
    use crate::cursor_identity::looks_like_composer_id;
    use crate::mirror::store::testing::FakeBubbles;
    use crate::mirror::MirrorRuntime;
    use std::path::PathBuf;

    #[test]
    fn permission_decisions_wait_for_grok_and_expire_on_exit() {
        let runtime=GrokRuntime::new();
        runtime.inner.lock().unwrap().linger_of.insert("native-session".into(),"grok-fixture".into());
        runtime.on_client_request(&json!({"jsonrpc":"2.0","id":"permission-rpc","method":"session/request_permission","params":{"sessionId":"native-session","toolCall":{"title":"Execute fixture"},"options":[{"optionId":"once","name":"Once","kind":"allow_once"}]}}));
        assert_eq!(runtime.decision_live()["grok-fixture"]["pendingDecision"]["source"],"grok");
        runtime.on_agent_exit();assert!(runtime.decision_live().as_object().unwrap().is_empty());
    }

    fn fake_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tools/grok-acp-fake.cjs")
    }

    #[test]
    fn file_wait_action_keeps_an_open_wait_and_drops_only_a_finished_one() {
        let open = grok_map::WaitToolTail {
            saw: true,
            open: true,
            ts: 1,
            text: "方案已经写好".into(),
        };
        assert_eq!(
            file_wait_action(&open, false, false),
            FileWaitAction::Invent
        );
        assert_eq!(file_wait_action(&open, true, false), FileWaitAction::Keep);
        assert_eq!(file_wait_action(&open, false, true), FileWaitAction::Keep);
        let mute = grok_map::WaitToolTail {
            text: "  ".into(),
            ..open.clone()
        };
        assert_eq!(
            file_wait_action(&mute, false, false),
            FileWaitAction::Keep,
            "抽不出正文也不能把还开着的等待摘掉"
        );
        let done = grok_map::WaitToolTail {
            open: false,
            text: String::new(),
            ..open
        };
        assert_eq!(file_wait_action(&done, true, true), FileWaitAction::Drop);
        let absent = grok_map::WaitToolTail {
            saw: false,
            open: false,
            ts: 0,
            text: String::new(),
        };
        assert_eq!(
            file_wait_action(&absent, true, true),
            FileWaitAction::Keep,
            "文件里没出现过等待时，不要摘掉清单刚挂回去的条目"
        );
    }

    #[test]
    fn grok_model_choice_prefers_the_saved_model_over_the_file() {
        let saved = Some(("grok-4.5".into(), "low".into()));
        let remembered = Some(("grok-4.6".into(), "medium".into()));
        let disk = Some(("grok-4.7".into(), "xhigh".into()));
        assert_eq!(
            pick_model_choice(saved.clone(), remembered.clone(), disk.clone()),
            saved
        );
        assert_eq!(
            pick_model_choice(None, remembered.clone(), disk.clone()),
            remembered
        );
        assert_eq!(pick_model_choice(None, None, disk.clone()), disk);
        assert_eq!(
            pick_model_choice(Some(("".into(), "low".into())), None, disk.clone()),
            disk
        );
    }

    #[test]
    fn summary_model_fields_reads_top_level() {
        let raw = json!({
            "current_model_id": "grok-4.7-build-fast",
            "reasoning_effort": "xhigh"
        });
        assert_eq!(
            summary_model_fields(&raw),
            ("grok-4.7-build-fast".into(), "xhigh".into())
        );
    }

    #[test]
    fn model_catalog_lists_efforts_and_skips_hidden() {
        let raw = json!({
            "models": {
                "grok-4.7": {
                    "info": {
                        "id": "grok-4.7",
                        "name": "Grok 4.7",
                        "supports_reasoning_effort": true,
                        "reasoning_efforts": [
                            { "id": "high", "label": "High", "default": true }
                        ]
                    }
                },
                "secret": { "info": { "id": "secret", "hidden": true } }
            }
        });
        let models = model_catalog_from_cache(&raw);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "grok-4.7");
        assert_eq!(models[0]["efforts"][0]["label"], "High");
    }

    #[test]
    fn config_option_value_accepts_wrapped_and_bare() {
        let wrapped = json!({
            "configOptions": [
                { "id": "model", "currentValue": { "value": "grok-4.6" } }
            ]
        });
        assert_eq!(
            config_option_value(&wrapped, "model").as_deref(),
            Some("grok-4.6")
        );
        let bare = json!([{ "configId": "reasoning_effort", "value": "low" }]);
        assert_eq!(
            config_option_value(&bare, "reasoning_effort").as_deref(),
            Some("low")
        );
    }

    #[test]
    fn bind_existing_loads_the_stored_session_and_drops_a_different_one() {
        std::env::set_var("LINGER_GROK_ACP_FAKE", fake_path());
        let rt = Arc::new(GrokRuntime::new());
        let minted = rt.bind_linger("mcp-9-1", ".").expect("new");
        assert_eq!(minted, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        let loaded = rt
            .bind_existing(
                "mcp-9-1",
                r"C:\lcc\workspace\activation-code-admin",
                "01a0c7e7-d588-7731-a124-752d99769e84",
            )
            .expect("load");
        assert_eq!(loaded, "01a0c7e7-d588-7731-a124-752d99769e84");
        let inner = rt.inner.lock().expect("lock");
        assert_eq!(
            inner.linger_of.get(&loaded).map(String::as_str),
            Some("mcp-9-1")
        );
        assert!(inner.linger_of.get(&minted).is_none());
        drop(inner);
        let again = rt
            .bind_existing(
                "mcp-9-1",
                r"C:\lcc\workspace\activation-code-admin",
                "01a0c7e7-d588-7731-a124-752d99769e84",
            )
            .expect("already loaded");
        assert_eq!(again, loaded);
        rt.cancel("mcp-9-1").expect("cancel");
    }

    #[test]
    fn stop_disconnected_active_grok_preserves_turn() {
        let runtime = GrokRuntime::new();
        let id = "grok-test-stop-disconnected";
        runtime.begin_prompt(id);
        runtime.inner.lock().unwrap().linger_of.insert("native-session".into(),id.into());
        assert!(runtime.cancel(id).is_err());
        assert!(runtime.is_generating(id));
    }

    #[test]
    fn bind_linger_keeps_the_mcp_session_id() {
        std::env::set_var("LINGER_GROK_ACP_FAKE", fake_path());
        let rt = Arc::new(GrokRuntime::new());
        let acp = rt.bind_linger("mcp-9-1", ".").expect("bind");
        let mapped = rt.inner.lock().expect("lock").linger_of.get(&acp).cloned();
        assert_eq!(mapped.as_deref(), Some("mcp-9-1"));
        assert!(!is_grok_id("mcp-9-1"));
        rt.cancel("mcp-9-1").expect("cancel");
    }

    #[test]
    fn fake_agent_create_and_prompt_does_not_look_like_cursor() {
        std::env::set_var("LINGER_GROK_ACP_FAKE", fake_path());
        let rt = Arc::new(GrokRuntime::new());
        let linger_id = rt.create_session(".").expect("session/new");
        assert!(is_grok_id(&linger_id), "{linger_id}");
        assert!(
            !looks_like_composer_id(&linger_id),
            "grok- 前缀必须把 Cursor 判定挡掉: {linger_id}"
        );
        let acp = linger_id.strip_prefix("grok-").unwrap();
        let blocks = prompt_blocks("hi README", &[]).expect("blocks");
        let result = rt.wait_prompt(acp, blocks, &linger_id).expect("prompt");
        assert_eq!(result["stopReason"], "end_turn");
        rt.cancel(&linger_id).expect("cancel");
    }

    fn wait_assistant_count(store: &Store, id: &str, want: usize) -> usize {
        let mut count = 0;
        for _ in 0..40 {
            count = assistant_count(store, id);
            if count >= want {
                return count;
            }
            thread::sleep(Duration::from_millis(50));
        }
        count
    }

    #[test]
    fn submit_loads_the_existing_grok_session_instead_of_prompting_cold() {
        std::env::set_var("LINGER_GROK_ACP_FAKE", fake_path());
        let (rt, store, dir) = temp_store("load-before-prompt");
        let acp = "01a0ffff-0000-7000-8000-000000000001";
        let id = format!("grok-{acp}");
        store.op_upsert_empty_session(&id).unwrap();
        store
            .op_restamp_workspace(&id, r"C:/lcc/workspace/xianyu-automatic-delivery")
            .unwrap();
        let wait = WaitState::default();
        submit(&rt, &store, &wait, &id, "hi".into(), Vec::new()).expect("submit");
        assert_eq!(
            rt.bound_acp(&id).as_deref(),
            Some(acp),
            "重启后的 grok- 会话必须先 session/load，不能拿未加载的号去 prompt"
        );
        assert_eq!(
            wait_assistant_count(&store, &id, 1),
            1,
            "加载之后这一句要得到回复"
        );
        rt.cancel(&id).expect("cancel");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_repeated_invalid_params_stays_visible_after_resend() {
        std::env::set_var("LINGER_GROK_ACP_FAKE", fake_path());
        let (rt, store, dir) = temp_store("repeat-invalid");
        let id = "grok-01a0ffff-0000-7000-8000-000000000002";
        store.op_upsert_empty_session(id).unwrap();
        store.op_restamp_workspace(id, r"C:/proj").unwrap();
        let wait = WaitState::default();
        submit(&rt, &store, &wait, id, "FORCE_INVALID".into(), Vec::new()).expect("first");
        assert_eq!(wait_assistant_count(&store, id, 1), 1);
        for _ in 0..40 {
            if !wait.is_replying(id) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(!wait.is_replying(id), "第一句的失败要先结束，重发才进得去");
        submit(&rt, &store, &wait, id, "FORCE_INVALID".into(), Vec::new()).expect("resend");
        assert_eq!(
            wait_assistant_count(&store, id, 2),
            2,
            "同样的 Invalid params 再发一次也要留下，不能像没反应"
        );
        let bodies = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == id)
                .map(|session| {
                    session
                        .messages
                        .iter()
                        .filter(|message| message.role == "assistant")
                        .map(|message| message.body.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
        assert!(bodies.iter().all(|body| body.contains("Invalid params")));
        rt.cancel(id).expect("cancel");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompt_blocks_put_a_png_after_the_text_and_reject_junk() {
        let blocks = prompt_blocks(
            "看这张",
            &[json!({
                "name": "shot.png",
                "mimeType": "image/jpg",
                "data": "QUJD"
            })],
        )
        .expect("blocks");
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[0]["text"], "看这张");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/jpeg");
        assert_eq!(blocks[1]["data"], "QUJD");

        let only = prompt_blocks("", &[json!({"mimeType": "image/png", "data": "QUJD"})]).unwrap();
        assert_eq!(only[0]["text"], "请查看附图。");
        assert_eq!(only[1]["mimeType"], "image/png");

        let err = prompt_blocks("x", &[json!({"mimeType": "image/svg+xml", "data": "QUJD"})]);
        assert!(err.is_err(), "{err:?}");
    }

    #[test]
    fn agent_exit_clears_initialized_and_wakes_pending() {
        let rt = GrokRuntime::new();
        let (tx, rx) = mpsc::channel();
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.initialized = true;
            inner.pending.insert(99, tx);
            inner.linger_of.insert("acp".into(), "grok-acp".into());
            inner.generating.insert("grok-acp".into());
            inner.text_buf.insert("grok-acp".into(), String::new());
        }
        rt.on_agent_exit();
        {
            let inner = rt.inner.lock().expect("grok lock");
            assert!(!inner.initialized);
            assert!(inner.pending.is_empty());
            assert!(inner.linger_of.is_empty());
            assert!(inner.generating.is_empty());
            assert!(inner.text_buf.is_empty());
            assert!(inner.stdin.is_none());
            assert!(inner.child.is_none());
        }
        let msg = rx.recv_timeout(Duration::from_secs(1)).expect("woken");
        assert_eq!(msg["error"]["message"].as_str(), Some("grok agent 已退出"));
    }

    #[test]
    fn thought_chunks_land_on_the_process_mirror_not_as_chat() {
        let source = Arc::new(FakeBubbles::default());
        let mirror = Arc::new(MirrorRuntime::new(source));
        let rt = GrokRuntime::new();
        rt.attach_mirror(mirror.clone());
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.linger_of.insert("s".into(), "grok-s".into());
        }
        mirror.subscribe("grok-s", "t:chat");
        rt.on_update(&json!({
            "sessionId": "s",
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "先看" }
        }));
        rt.on_update(&json!({
            "sessionId": "s",
            "sessionUpdate": "agent_thought_chunk",
            "content": { "text": "看实现" }
        }));
        let snap = mirror.snapshot("grok-s");
        assert_eq!(snap["steps"].as_array().map(|a| a.len()), Some(1));
        assert_eq!(snap["steps"][0]["kind"], json!("think"));
        assert_eq!(snap["steps"][0]["detail"], json!("先看看实现"));
        assert_eq!(snap["steps"][0]["live"], json!(true));
        assert!(snap["steps"][0]["durationMs"].is_null());

        rt.on_update(&json!({
            "sessionId": "s",
            "sessionUpdate": "tool_call",
            "toolCallId": "c1",
            "title": "read_file README.md",
            "status": "pending"
        }));
        let snap = mirror.snapshot("grok-s");
        assert_eq!(snap["steps"].as_array().map(|a| a.len()), Some(2));
        assert_eq!(snap["steps"][0]["kind"], json!("think"));
        assert!(snap["steps"][0]["durationMs"].as_i64().unwrap_or(0) >= 1);
        assert_eq!(snap["steps"][0]["live"], json!(false));
        assert_eq!(snap["steps"][1]["kind"], json!("tool"));
        assert_eq!(snap["steps"][1]["label"], json!("read_file"));
        assert_eq!(snap["steps"][1]["detail"], json!("README.md"));
        assert_eq!(snap["steps"][1]["status"], json!("loading"));
    }

    #[test]
    fn replay_restores_steps_after_unsubscribe() {
        let source = Arc::new(FakeBubbles::default());
        let mirror = Arc::new(MirrorRuntime::new(source));
        let rt = GrokRuntime::new();
        rt.attach_mirror(mirror.clone());
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.linger_of.insert("s".into(), "grok-s".into());
        }
        rt.on_update(&json!({
            "sessionId": "s",
            "sessionUpdate": "agent_thought_chunk",
            "content": { "text": "先看" }
        }));
        // 没人订：ingest 空转。订上再回放才看得见。
        assert!(mirror.snapshot("grok-s")["steps"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(true));
        mirror.subscribe("grok-s", "t:chat");
        rt.replay_into(&mirror, "grok-s");
        let snap = mirror.snapshot("grok-s");
        assert_eq!(snap["steps"][0]["detail"], json!("先看"));
    }

    #[test]
    fn a_titleless_tool_update_keeps_the_name_and_cancel_stops_the_spinner() {
        let source = Arc::new(FakeBubbles::default());
        let mirror = Arc::new(MirrorRuntime::new(source));
        let rt = GrokRuntime::new();
        rt.attach_mirror(mirror.clone());
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.linger_of.insert("s".into(), "grok-s".into());
        }
        mirror.subscribe("grok-s", "t:chat");
        rt.on_update(&json!({
            "sessionId": "s",
            "sessionUpdate": "tool_call",
            "toolCallId": "c1",
            "title": "read_file README.md",
            "status": "pending"
        }));
        rt.on_update(&json!({
            "sessionId": "s",
            "sessionUpdate": "tool_call_update",
            "toolCallId": "c1",
            "status": "completed"
        }));
        let snap = mirror.snapshot("grok-s");
        assert_eq!(snap["steps"][0]["label"], json!("read_file"));
        assert_eq!(snap["steps"][0]["detail"], json!("README.md"));
        assert_eq!(snap["steps"][0]["status"], json!("completed"));
        assert_eq!(snap["steps"][0]["live"], json!(false));

        rt.on_update(&json!({
            "sessionId": "s",
            "sessionUpdate": "tool_call",
            "toolCallId": "c2",
            "title": "write_file",
            "status": "pending"
        }));
        rt.cancel("grok-s").expect("cancel");
        let snap = mirror.snapshot("grok-s");
        let write = snap["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["label"] == json!("write_file"))
            .expect("write_file 行");
        assert_eq!(write["status"], json!("cancelled"));
        assert_eq!(write["live"], json!(false));
    }

    #[test]
    fn replay_with_an_old_seq_does_not_uncomplete_a_tool() {
        let source = Arc::new(FakeBubbles::default());
        let mirror = Arc::new(MirrorRuntime::new(source));
        let rt = GrokRuntime::new();
        rt.attach_mirror(mirror.clone());
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.linger_of.insert("s".into(), "grok-s".into());
        }
        mirror.subscribe("grok-s", "t:chat");
        rt.on_update(&json!({
            "sessionId": "s",
            "sessionUpdate": "tool_call",
            "toolCallId": "c1",
            "title": "read_file",
            "status": "pending"
        }));
        rt.on_update(&json!({
            "sessionId": "s",
            "sessionUpdate": "tool_call_update",
            "toolCallId": "c1",
            "status": "completed"
        }));
        mirror.ingest_stream(&json!({
            "composerId": "grok-s",
            "ts": 1,
            "seq": 1,
            "bubbles": [{
                "bubbleId": "gtool-1",
                "type": 2,
                "text": "",
                "thinking": "",
                "tool": { "name": "tool", "status": "loading", "arg": "" },
            }],
        }));
        let snap = mirror.snapshot("grok-s");
        assert_eq!(snap["steps"][0]["status"], json!("completed"));
        assert_eq!(snap["steps"][0]["label"], json!("read_file"));
    }

    #[test]
    fn an_external_updates_file_replays_into_the_mcp_session_mirror() {
        let dir = std::env::temp_dir().join(format!("linger-grok-mirror-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("updates.jsonl");
        std::fs::write(
            &path,
            "{\"method\":\"session/update\",\"timestamp\":20,\"params\":{\"update\":{\"sessionUpdate\":\"agent_thought_chunk\",\"content\":{\"text\":\"先看仓库\"}}}}\n{\"method\":\"session/update\",\"timestamp\":21,\"params\":{\"update\":{\"sessionUpdate\":\"tool_call\",\"toolCallId\":\"c1\",\"title\":\"read_file\",\"status\":\"pending\"}}}\n",
        )
        .unwrap();
        let source = Arc::new(FakeBubbles::default());
        let mirror = Arc::new(MirrorRuntime::new(source));
        let rt = Arc::new(GrokRuntime::new());
        rt.attach_mirror(mirror.clone());
        mirror.subscribe("mcp-9-1", "t:chat");
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.file_mirrors.insert(
                "mcp-9-1".into(),
                crate::platforms::grok_file::FileCursor {
                    grok_session_id: "sess".into(),
                    path: Some(path),
                    offset: 0,
                    partial: Vec::new(),
                },
            );
        }
        rt.pump_file_mirrors();
        let snap = mirror.snapshot("mcp-9-1");
        let steps = snap["steps"].as_array().expect("steps");
        assert!(
            steps
                .iter()
                .any(|step| step["kind"] == "think" && step["detail"] == "先看仓库"),
            "{snap}"
        );
        assert!(
            steps
                .iter()
                .any(|step| step["kind"] == "tool" && step["label"] == "read_file"),
            "{snap}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_mirror_keeps_message_text_until_the_next_tool() {
        let rt = GrokRuntime::new();
        rt.ingest_file_update(
            "mcp-1-1",
            &json!({
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "text": "这次改动需要再审一遍。" }
                }
            }),
            10,
            false,
        );
        {
            let inner = rt.inner.lock().expect("grok lock");
            assert_eq!(
                inner.text_buf.get("mcp-1-1").map(String::as_str),
                Some("这次改动需要再审一遍。")
            );
        }
        rt.ingest_file_update(
            "mcp-1-1",
            &json!({
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "text": "先看 diff" }
                }
            }),
            11,
            false,
        );
        {
            let inner = rt.inner.lock().expect("grok lock");
            assert_eq!(
                inner.text_buf.get("mcp-1-1").map(String::as_str),
                Some("这次改动需要再审一遍。"),
                "思考不该把还没说完的正文冲掉"
            );
        }
        rt.ingest_file_update(
            "mcp-1-1",
            &json!({
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "c1",
                    "title": "read_file",
                    "status": "pending"
                }
            }),
            12,
            false,
        );
        let inner = rt.inner.lock().expect("grok lock");
        assert!(inner.text_buf.get("mcp-1-1").is_none());
    }

    /// 绑上文件时末尾还开着很久以前的等待：补回助手正文，但侧栏不能突然亮「回复中」。
    #[test]
    fn catchup_of_a_stale_open_wait_does_not_light_replying() {
        let dir =
            std::env::temp_dir().join(format!("linger-grok-stale-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("updates.jsonl");
        // 时间戳远早于现在，超过 GROK_PARK_MS（90s）。
        let stale_ts = 1_000_i64;
        let line = serde_json::json!({
            "method": "session/update",
            "timestamp": stale_ts,
            "params": {
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "w1",
                    "title": "use_tool",
                    "status": "pending",
                    "rawInput": {
                        "tool_name": "linger__wait_for_user_input",
                        "tool_input": { "message": "离线会话的旧回复" }
                    }
                }
            }
        });
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let rt = Arc::new(GrokRuntime::new());
        let wait = WaitState::default();
        rt.attach_wait(&wait);
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.file_mirrors.insert(
                "mcp-stale-1".into(),
                crate::platforms::grok_file::FileCursor {
                    grok_session_id: "sess".into(),
                    path: Some(path),
                    offset: 0,
                    partial: Vec::new(),
                },
            );
        }
        rt.pump_file_mirrors();
        assert!(
            wait.snapshot(Some("mcp-stale-1"))["sessionRuntimeStatuses"]["mcp-stale-1"].is_null(),
            "过期 catchup 不能把离线会话点成回复中: {}",
            wait.snapshot(Some("mcp-stale-1"))
        );
        assert!(
            !wait.model_wait_pending("mcp-stale-1"),
            "过期的文件等待不能占着发送队列"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 末尾等待还在重连窗口内：catchup 仍应亮「回复中」，等 MCP 挂上或窗口过完。
    #[test]
    fn catchup_of_a_fresh_open_wait_still_lights_replying() {
        let dir =
            std::env::temp_dir().join(format!("linger-grok-fresh-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("updates.jsonl");
        let fresh_ts = crate::store::now_ms() - 5_000;
        let line = serde_json::json!({
            "method": "session/update",
            "timestamp": fresh_ts,
            "params": {
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "w2",
                    "title": "use_tool",
                    "status": "pending",
                    "rawInput": {
                        "tool_name": "linger__wait_for_user_input",
                        "tool_input": { "message": "刚开的等待" }
                    }
                }
            }
        });
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let rt = Arc::new(GrokRuntime::new());
        let wait = WaitState::default();
        rt.attach_wait(&wait);
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.file_mirrors.insert(
                "mcp-fresh-1".into(),
                crate::platforms::grok_file::FileCursor {
                    grok_session_id: "sess".into(),
                    path: Some(path),
                    offset: 0,
                    partial: Vec::new(),
                },
            );
        }
        rt.pump_file_mirrors();
        assert_eq!(
            wait.snapshot(Some("mcp-fresh-1"))["sessionRuntimeStatuses"]["mcp-fresh-1"]["status"],
            "replying",
            "窗口内的 catchup 等待仍应保持回复中"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn catchup_of_a_finished_turn_clears_a_restored_replying() {
        let dir =
            std::env::temp_dir().join(format!("linger-grok-finished-turn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("updates.jsonl");
        let line = serde_json::json!({
            "method": "session/update",
            "timestamp": 5,
            "params": { "update": { "sessionUpdate": "turn_completed" } }
        });
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let rt = Arc::new(GrokRuntime::new());
        let wait = WaitState::default();
        rt.attach_wait(&wait);
        wait.start_replying_from_user("mcp-done", "mcp-done");
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.file_mirrors.insert(
                "mcp-done".into(),
                crate::platforms::grok_file::FileCursor {
                    grok_session_id: "sess".into(),
                    path: Some(path.clone()),
                    offset: 0,
                    partial: Vec::new(),
                },
            );
        }
        rt.pump_file_mirrors();
        assert!(
            !wait.is_replying("mcp-done"),
            "已经结束的回合不能在重启后继续挂着回复中"
        );

        wait.start_replying_from_user("mcp-live", "mcp-live");
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.generating.insert("mcp-live".into());
            inner.file_mirrors.insert(
                "mcp-live".into(),
                crate::platforms::grok_file::FileCursor {
                    grok_session_id: "sess-live".into(),
                    path: Some(path),
                    offset: 0,
                    partial: Vec::new(),
                },
            );
        }
        rt.pump_file_mirrors();
        assert!(
            wait.is_replying("mcp-live"),
            "刚续跑的 prompt 不能被旧文件收掉"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn catchup_of_an_open_tool_keeps_a_restored_replying() {
        let dir =
            std::env::temp_dir().join(format!("linger-grok-open-tool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("updates.jsonl");
        let line = serde_json::json!({
            "method": "session/update",
            "timestamp": 5,
            "params": {
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "t1",
                    "title": "read_file",
                    "status": "pending"
                }
            }
        });
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let rt = Arc::new(GrokRuntime::new());
        let wait = WaitState::default();
        rt.attach_wait(&wait);
        wait.start_replying_from_user("mcp-open", "mcp-open");
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.file_mirrors.insert(
                "mcp-open".into(),
                crate::platforms::grok_file::FileCursor {
                    grok_session_id: "sess".into(),
                    path: Some(path),
                    offset: 0,
                    partial: Vec::new(),
                },
            );
        }
        rt.pump_file_mirrors();
        assert!(
            wait.is_replying("mcp-open"),
            "文件里还开着的工具要保持回复中"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_open_turn_accepts_a_fresh_file_and_rejects_a_stale_one() {
        assert!(recent_open_turn(1_000, true, None));
        assert!(!recent_open_turn(31 * 60_000, true, None));
        assert!(recent_open_turn(1_000, false, Some(5_000)));
        assert!(!recent_open_turn(1_000, false, Some(120_000)));
        assert!(!recent_open_turn(1_000, false, None));
    }

    #[test]
    fn live_file_tools_light_replying_and_a_wait_tool_does_not() {
        let rt = GrokRuntime::new();
        let wait = WaitState::default();
        rt.attach_wait(&wait);
        rt.ingest_file_update(
            "mcp-9-1",
            &json!({
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "w",
                    "title": "use_tool",
                    "status": "pending",
                    "rawInput": { "tool_name": "linger__wait_for_user_input" }
                }
            }),
            1,
            true,
        );
        assert!(
            wait.snapshot(Some("mcp-9-1"))["sessionRuntimeStatuses"]["mcp-9-1"].is_null(),
            "挂起的 wait 不能把侧栏点成回复中"
        );
        rt.ingest_file_update(
            "mcp-9-1",
            &json!({
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "c1",
                    "title": "read_file",
                    "status": "pending"
                }
            }),
            2,
            false,
        );
        assert!(
            wait.snapshot(Some("mcp-9-1"))["sessionRuntimeStatuses"]["mcp-9-1"].is_null(),
            "回放历史不能点亮"
        );
        rt.ingest_file_update(
            "mcp-9-1",
            &json!({
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "c2",
                    "title": "grep",
                    "status": "pending"
                }
            }),
            3,
            true,
        );
        assert_eq!(
            wait.snapshot(Some("mcp-9-1"))["sessionRuntimeStatuses"]["mcp-9-1"]["status"],
            "replying"
        );
    }

    #[test]
    fn assistant_body_covers_a_chunk_already_inside_the_wait_message() {
        assert!(assistant_body_covers(
            "5 个 bug 已经改完。这次改动需要再审一遍。",
            "这次改动需要再审一遍。"
        ));
        assert!(assistant_body_covers("同一句", "同一句"));
        assert!(!assistant_body_covers("短的", "短的，后面还有新结论"));
        assert!(!assistant_body_covers("上一轮", ""));
        assert!(assistant_body_covers(
            "![a.png](data:image/png;base64,aaaa)\n\n上一句",
            "上一句"
        ));
    }

    #[test]
    fn a_wait_update_after_the_user_sends_does_not_repeat_the_previous_answer() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grok-shown-{}-{}",
            std::process::id(),
            "reply"
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        let id = "mcp-echo-1";
        let previous = "又对了一遍安装上报。测试：Hermes 上报 24 项通过。";
        store
            .op_append_message(id, "assistant".into(), previous.into(), true)
            .unwrap();
        assert!(
            assistant_text_already_shown(&store, id, previous, false),
            "同一句还在最后一条时，正文块不再落一条"
        );
        store
            .op_append_message(id, "user".into(), "是不是没有代码需要修改了？".into(), true)
            .unwrap();
        assert!(
            assistant_text_already_shown(&store, id, previous, false),
            "用户发过之后，上面那条答复不再抄到下面"
        );
        assert!(
            assistant_text_already_shown(&store, id, previous, true),
            "回放再碰到已经落过的全文，不再追加"
        );
        assert!(
            !assistant_text_already_shown(&store, id, "客户端这边的统计代码不用再改了。", false),
            "新的回答要留下"
        );
        store
            .op_append_message(id, "assistant".into(), "更早的一句".into(), true)
            .unwrap();
        store
            .op_append_message(id, "assistant".into(), "后来的一句".into(), true)
            .unwrap();
        assert!(
            assistant_text_already_shown(&store, id, "更早的一句", true),
            "重启回放碰到已经落过的正文，不再追加"
        );
        assert!(
            assistant_text_already_shown(&store, id, "更早的一句", false),
            "同一轮里已经出现过的正文不再另起一条"
        );
        assert!(!assistant_text_already_shown(
            &store,
            id,
            "后来的一句里的一小段",
            true
        ));
        assert!(
            assistant_text_already_shown(&store, id, "后来", true),
            "回放时已经被某条助手正文包住的半句不再追加"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_store(tag: &str) -> (Arc<GrokRuntime>, Arc<Store>, std::path::PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("linger-grok-{tag}-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::load(dir.clone()));
        let rt = Arc::new(GrokRuntime::new());
        rt.attach_test_store(Arc::clone(&store));
        (rt, store, dir)
    }

    fn assistant_count(store: &Store, id: &str) -> usize {
        store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == id)
                .map(|session| {
                    session
                        .messages
                        .iter()
                        .filter(|message| message.role == "assistant")
                        .count()
                })
                .unwrap_or(0)
        })
    }

    fn open_wait(id: &str, message: &str) -> Value {
        json!({
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "title": "use_tool",
                "rawInput": {
                    "tool_name": "linger__wait_for_user_input",
                    "tool_input": { "message": message }
                }
            }
        })
    }

    #[test]
    fn same_wait_echo_after_the_user_sends_is_not_appended_again() {
        let (rt, store, dir) = temp_store("echo");
        let id = "mcp-echo-2";
        let previous = "上一句回答";
        rt.ingest_file_update(id, &open_wait("w1", previous), 1, true);
        assert_eq!(assistant_count(&store, id), 1);
        store
            .op_append_message(id, "user".into(), "新的问题".into(), true)
            .unwrap();
        rt.ingest_file_update(id, &open_wait("w1", previous), 2, true);
        assert_eq!(assistant_count(&store, id), 1, "同一条等待不再贴一次");
        rt.ingest_file_update(id, &open_wait("w2", previous), 3, true);
        assert_eq!(
            assistant_count(&store, id),
            1,
            "换了工具 id 也不把上面那句抄下来"
        );
        rt.ingest_file_update(id, &open_wait("w3", "这句是新的答复"), 4, true);
        assert_eq!(assistant_count(&store, id), 2, "用户发过之后的新答复要留下");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_older_wait_update_does_not_append_after_a_newer_wait() {
        let (rt, store, dir) = temp_store("two-waits");
        let id = "mcp-echo-5";
        rt.ingest_file_update(id, &open_wait("w1", "第一稿"), 1, true);
        rt.ingest_file_update(id, &open_wait("w2", "第二稿"), 2, true);
        rt.ingest_file_update(id, &open_wait("w1", "第一稿"), 3, true);
        assert_eq!(assistant_count(&store, id), 1, "同一轮只留最后一稿");
        let body = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == id)
                .and_then(|session| session.messages.last().map(|message| message.body.clone()))
                .unwrap_or_default()
        });
        assert_eq!(body, "第二稿");
        store
            .op_append_message(id, "user".into(), "为什么有三条".into(), true)
            .unwrap();
        rt.ingest_file_update(id, &open_wait("w2", "第二稿"), 4, true);
        assert_eq!(
            assistant_count(&store, id),
            1,
            "用户发过之后，旧答复不再抄到下面"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn image_wait_echo_matches_the_stored_bubble_without_the_prefix() {
        let (rt, store, dir) = temp_store("image");
        let id = "mcp-echo-3";
        let stored = "![a.png](data:image/png;base64,aaaa)\n\n上一句";
        store
            .op_append_message(id, "assistant".into(), stored.into(), true)
            .unwrap();
        rt.ingest_file_update(id, &open_wait("w1", "上一句"), 1, false);
        assert_eq!(assistant_count(&store, id), 1, "回放时图片前缀对得上纯文本");
        store
            .op_append_message(id, "user".into(), "再问一次".into(), true)
            .unwrap();
        rt.ingest_file_update(id, &open_wait("w1", "上一句"), 2, true);
        assert_eq!(
            assistant_count(&store, id),
            1,
            "用户发出去之后同一条等待不再贴"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn catchup_does_not_append_a_substring_of_a_stored_answer() {
        let (rt, store, dir) = temp_store("chunk");
        let id = "mcp-echo-4";
        store
            .op_append_message(
                id,
                "assistant".into(),
                "完整回答，里面有半句。".into(),
                true,
            )
            .unwrap();
        store
            .op_append_message(id, "user".into(), "新问题".into(), true)
            .unwrap();
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "半句" }
                }
            }),
            1,
            false,
        );
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "grep-1",
                    "title": "grep",
                    "status": "pending"
                }
            }),
            2,
            false,
        );
        assert_eq!(assistant_count(&store, id), 1);
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "另一句结论" }
                }
            }),
            3,
            false,
        );
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "grep-2",
                    "title": "grep",
                    "status": "pending"
                }
            }),
            4,
            false,
        );
        assert_eq!(assistant_count(&store, id), 1, "工具前面的进度不进聊天");
        {
            let inner = rt.inner.lock().expect("grok lock");
            let proc = inner.process.get(id).expect("process");
            assert!(
                proc.bubbles().iter().any(|bubble| {
                    bubble
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .contains("另一句结论")
                }),
                "进度留在过程里"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_before_a_tool_goes_to_the_process_not_the_chat() {
        let (rt, store, dir) = temp_store("progress");
        let id = "mcp-echo-progress";
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "单测过了。" }
                }
            }),
            10,
            true,
        );
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "c1",
                    "title": "read_file",
                    "status": "pending"
                }
            }),
            20,
            true,
        );
        assert_eq!(assistant_count(&store, id), 0, "进度不进聊天");
        {
            let inner = rt.inner.lock().expect("grok lock");
            let proc = inner.process.get(id).expect("process");
            assert!(proc.bubbles().iter().any(|bubble| {
                bubble.get("thinking").and_then(Value::as_str) == Some("单测过了。")
                    && bubble.get("thinkingDurationMs").is_some()
            }));
        }
        rt.ingest_file_update(id, &open_wait("w-progress", "单测过了。"), 30, true);
        assert_eq!(
            assistant_count(&store, id),
            1,
            "和等待正文相同的进度不另起一条"
        );
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "先改这两处。" }
                }
            }),
            40,
            true,
        );
        rt.ingest_file_update(id, &open_wait("w-progress-2", "修好了。"), 50, true);
        assert_eq!(assistant_count(&store, id), 1, "同一轮后一次等待替换前一次");
        let bodies = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == id)
                .map(|session| {
                    session
                        .messages
                        .iter()
                        .map(|message| message.body.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
        assert_eq!(bodies, vec!["修好了。".to_string()]);
        {
            let inner = rt.inner.lock().expect("grok lock");
            let proc = inner.process.get(id).expect("process");
            assert!(proc.bubbles().iter().any(|bubble| {
                bubble
                    .get("thinking")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .contains("先改这两处。")
            }));
        }
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "这是回合结束才给用户的那句。" }
                }
            }),
            60,
            true,
        );
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "turn_completed",
                    "stop_reason": "end_turn"
                }
            }),
            70,
            true,
        );
        assert_eq!(assistant_count(&store, id), 1, "回合结束时只留最后一条答复");
        let end_body = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == id)
                .and_then(|session| session.messages.last().map(|message| message.body.clone()))
                .unwrap_or_default()
        });
        assert_eq!(end_body, "这是回合结束才给用户的那句。");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn turn_completed_flushes_the_buffered_answer_and_settles_think() {
        let (rt, store, dir) = temp_store("turn-end");
        let id = "mcp-echo-turn";
        let wait = WaitState::default();
        rt.attach_wait(&wait);
        rt.ingest_file_update(id, &open_wait("w-end", "等待里的这句"), 900, false);
        assert_eq!(assistant_count(&store, id), 1);
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "回合结束才落下来的这句。" }
                }
            }),
            1_000,
            false,
        );
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": "收尾" }
                }
            }),
            1_100,
            false,
        );
        assert_eq!(assistant_count(&store, id), 1, "回合没结束前正文还在缓冲里");
        {
            let inner = rt.inner.lock().expect("grok lock");
            assert_eq!(
                inner.text_buf.get(id).map(String::as_str),
                Some("回合结束才落下来的这句。")
            );
            let proc = inner.process.get(id).expect("process");
            assert!(proc.bubbles().iter().any(|bubble| {
                bubble.get("thinking").and_then(Value::as_str) == Some("收尾")
                    && bubble.get("thinkingDurationMs").is_none()
            }));
        }
        rt.ingest_file_update(
            id,
            &json!({
                "update": {
                    "sessionUpdate": "turn_completed",
                    "stop_reason": "end_turn"
                }
            }),
            1_400,
            true,
        );
        assert_eq!(
            assistant_count(&store, id),
            1,
            "回合结束的那句替换等待里的那句"
        );
        let bodies = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == id)
                .map(|session| {
                    session
                        .messages
                        .iter()
                        .map(|message| message.body.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
        assert_eq!(bodies, vec!["回合结束才落下来的这句。".to_string()]);
        {
            let inner = rt.inner.lock().expect("grok lock");
            assert!(inner.text_buf.get(id).is_none());
            let proc = inner.process.get(id).expect("process");
            assert!(proc.bubbles().iter().any(|bubble| {
                bubble.get("thinking").and_then(Value::as_str) == Some("收尾")
                    && bubble.get("thinkingDurationMs") == Some(&json!(300))
            }));
            let tool = proc
                .bubbles()
                .iter()
                .find(|bubble| bubble.get("tool").is_some())
                .expect("wait tool");
            assert_eq!(tool["tool"]["status"], json!("loading"));
        }
        assert!(
            wait.snapshot(Some(id))["sessionRuntimeStatuses"][id].is_null(),
            "turn_completed 不能把侧栏点成回复中"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_file_follows_the_sidebar_row_with_more_messages() {
        let (rt, store, dir) = temp_store("bind");
        let gid = "grok-file-not-on-disk";
        store
            .op_append_message("mcp-sparse", "assistant".into(), "一条".into(), true)
            .unwrap();
        store
            .op_append_message("mcp-rich", "assistant".into(), "一".into(), true)
            .unwrap();
        store
            .op_append_message("mcp-rich", "assistant".into(), "二".into(), true)
            .unwrap();
        store
            .op_append_message("mcp-rich", "user".into(), "三".into(), true)
            .unwrap();
        store
            .mutate_sessions(|sessions| {
                for session in sessions.sessions.iter_mut() {
                    session.extra.insert("grokSessionId".into(), json!(gid));
                }
            })
            .unwrap();
        rt.bind_file_mirror("mcp-sparse", gid);
        rt.bind_file_mirror("mcp-rich", gid);
        let inner = rt.inner.lock().expect("grok lock");
        let ids: Vec<_> = inner.file_mirrors.keys().cloned().collect();
        assert_eq!(ids, vec!["mcp-rich".to_string()]);
        drop(inner);
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            if let Some(cursor) = inner.file_mirrors.get_mut("mcp-rich") {
                cursor.grok_session_id = "grok-other-file".into();
                cursor.path = None;
            }
            inner.file_mirrors.insert(
                "mcp-sparse".into(),
                FileCursor {
                    grok_session_id: gid.into(),
                    path: None,
                    offset: 0,
                    partial: Vec::new(),
                },
            );
        }
        rt.bind_file_mirror("mcp-rich", gid);
        let inner = rt.inner.lock().expect("grok lock");
        assert_eq!(
            inner
                .file_mirrors
                .get("mcp-rich")
                .map(|cursor| cursor.grok_session_id.as_str()),
            Some("grok-other-file"),
            "已经在跟另一份文件时，不拆掉稀疏行再把自己挂空"
        );
        assert!(inner.file_mirrors.contains_key("mcp-sparse"));
        drop(inner);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agent_exit_keeps_external_text_buf_and_flushes_its_own() {
        let (rt, store, dir) = temp_store("exit");
        {
            let mut inner = rt.inner.lock().expect("grok lock");
            inner.linger_of.insert("acp-1".into(), "grok-exit-1".into());
            inner
                .text_buf
                .insert("grok-exit-1".into(), "ACP 里还没落的一句".into());
            inner
                .text_buf
                .insert("mcp-exit-1".into(), "外部文件里的半句".into());
        }
        rt.on_agent_exit();
        assert_eq!(assistant_count(&store, "grok-exit-1"), 1);
        assert_eq!(assistant_count(&store, "mcp-exit-1"), 0);
        let inner = rt.inner.lock().expect("grok lock");
        assert_eq!(
            inner.text_buf.get("mcp-exit-1").map(String::as_str),
            Some("外部文件里的半句")
        );
        drop(inner);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
