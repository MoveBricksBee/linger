//! 官方 ChatGPT 桌面窗口。发送/应用设置走调试端口 9334；模型能力可用原生只读接口。
//!
//! 单测不连真窗口。普通发送只冷启动未运行的应用；仅用户确认的环境修复允许重启。
//! `LINGER_CHATGPT_NO_RELAUNCH=1` 同时禁止冷启动。

use std::path::{Path, PathBuf};
use std::io::{Read, Seek, SeekFrom};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use base64::Engine;
use tauri::Manager;

use crate::store::Store;
use crate::wait::WaitState;

pub const CHATGPT_SESSION_PREFIX: &str = "chatgpt-";
pub const CHATGPT_PLATFORM: &str = "chatgpt";
pub const DEFAULT_CDP_PORT: u16 = 9334;

const NO_STOP: &str = "ChatGPT 这一轮没有找到停止按钮，没有把会话标成已停止";
const WINDOW_BUSY: &str = "ChatGPT 窗口正在回复，没有重启官方窗口";
const IMAGE_MISS: &str = "图片没有写成附件，这一轮没有发出";
const WATCH_LIMIT: Duration = Duration::from_secs(30 * 60);
const PHONE_NO_API: &str = "手机发送缺少可确认的目标线程，没有去点桌面输入框";

static TEST_BLOCK_TRANSPORT: AtomicBool = AtomicBool::new(false);
static WINDOW_TOKEN_NEXT: AtomicU64 = AtomicU64::new(1);
static DRAFT_ID_NEXT: AtomicU64 = AtomicU64::new(1);
static WINDOW_CLAIM: OnceLock<Mutex<Option<WindowClaim>>> = OnceLock::new();
static RELAUNCHING: AtomicBool = AtomicBool::new(false);
static LAST_SPAWN: Mutex<Option<Instant>> = Mutex::new(None);
static MODEL_CATALOG: Mutex<Option<(Instant, Value)>> = Mutex::new(None);
// A reply watcher belongs to one turn. The shared window lock only serializes
// navigation/submission; a background reply (including an MCP wait) must not
// prevent another conversation from sending.
static GENERATING: OnceLock<Mutex<std::collections::HashMap<String, ReplyWatch>>> = OnceLock::new();
static OUTBOX_DISPATCHING: AtomicBool = AtomicBool::new(false);
static OUTBOX_DISPATCH_REQUESTED: AtomicBool = AtomicBool::new(false);
std::thread_local! {
    // A failed queued send releases its own claim. Do not immediately retry
    // that same failed send; external window releases still wake this worker.
    static IN_OUTBOX_DISPATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct WindowClaim {
    token: u64,
    session_id: String,
}

struct ReplyWatch {
    token: u64,
    generating: bool,
    since: i64,
}
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

pub fn is_chatgpt_id(id: &str) -> bool {
    id.starts_with(CHATGPT_SESSION_PREFIX)
}

pub fn attach(app: tauri::AppHandle) {
    let _ = APP.set(app);
}

pub(crate) fn has_queued_phone_replies(session_id: &str) -> bool {
    let Some(app) = APP.get() else { return false; };
    let Some(mobile) = app.try_state::<crate::mobile::MobileState>() else { return false; };
    mobile.has_outbox_for_session(session_id)
}

pub(crate) fn dispatch_queued_phone_replies() {
    if IN_OUTBOX_DISPATCH.with(|active| active.get()) { return; }
    let Some(app) = APP.get() else { return; };
    let Some(mobile) = app.try_state::<crate::mobile::MobileState>() else { return; };
    if !mobile.has_outbox() { return; }
    OUTBOX_DISPATCH_REQUESTED.store(true, Ordering::SeqCst);
    if OUTBOX_DISPATCHING.swap(true, Ordering::SeqCst) { return; }
    let app = app.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("linger-chatgpt-outbox".into())
        .spawn(move || {
            IN_OUTBOX_DISPATCH.with(|active| active.set(true));
            loop {
                OUTBOX_DISPATCH_REQUESTED.store(false, Ordering::SeqCst);
                if let (Some(mobile), Some(store)) = (
                    app.try_state::<crate::mobile::MobileState>(), app.try_state::<Store>()
                ) {
                    let host = crate::mobile::TauriHost(app.clone());
                    if mobile.flush_chatgpt_outboxes(&store, &host) {
                        crate::bridge::request_state_push();
                    }
                }
                if OUTBOX_DISPATCH_REQUESTED.load(Ordering::SeqCst) { continue; }
                OUTBOX_DISPATCHING.store(false, Ordering::SeqCst);
                // Close the race with a release between the pending check and
                // relinquishing the worker. A new worker may already own it.
                if !OUTBOX_DISPATCH_REQUESTED.load(Ordering::SeqCst)
                    || OUTBOX_DISPATCHING.swap(true, Ordering::SeqCst) { break; }
            }
        })
    {
        OUTBOX_DISPATCHING.store(false, Ordering::SeqCst);
        eprintln!("[chatgpt] could not dispatch phone outbox: {error}");
    }
}

/// 侧栏属性是 `local:client-new-thread:<uuid>`。会话 id 只留 uuid，避免冒号。
pub fn thread_uuid(full: &str) -> Option<String> {
    let bytes = full.as_bytes();
    if bytes.len() < 36 {
        return None;
    }
    let mut index = 0;
    while index + 36 <= bytes.len() {
        if is_uuid_at(bytes, index) {
            return Some(full[index..index + 36].to_string());
        }
        index += 1;
    }
    None
}

pub fn draft_linger_id(process_id: u32, now_ms: i64) -> String {
    let serial = DRAFT_ID_NEXT.fetch_add(1, Ordering::SeqCst);
    format!("{CHATGPT_SESSION_PREFIX}draft-{process_id}-{now_ms}-{serial}")
}

fn is_uuid_at(bytes: &[u8], start: usize) -> bool {
    let groups = [8usize, 4, 4, 4, 12];
    let mut at = start;
    for (index, len) in groups.iter().enumerate() {
        if index > 0 {
            if bytes.get(at) != Some(&b'-') {
                return false;
            }
            at += 1;
        }
        for _ in 0..*len {
            if !bytes.get(at).is_some_and(|byte| byte.is_ascii_hexdigit()) {
                return false;
            }
            at += 1;
        }
    }
    true
}

fn window_claim() -> &'static Mutex<Option<WindowClaim>> {
    WINDOW_CLAIM.get_or_init(|| Mutex::new(None))
}

// Discovery must retry after the first send commits its user bubble/binding.
// Do not publish a second row while the desktop is accepting that same send.
pub(super) fn first_send_in_progress(data: &crate::store::SessionsFile, cwd: &str) -> bool {
    let cwd = crate::commands::workspace::normalize_path(Path::new(cwd.trim()));
    let owner = window_claim().lock().expect("chatgpt window")
        .as_ref().map(|claim| claim.session_id.clone());
    data.sessions.iter().any(|session| owner.as_deref() == Some(session.id.as_str())
        && session.extra.get("draft").and_then(Value::as_bool) == Some(true)
        && session.workspace.as_deref().is_some_and(|path| crate::commands::same_workspace(path, &cwd)))
}

pub(super) fn first_send_awaiting_identity(data: &crate::store::SessionsFile, cwd: &str) -> bool {
    let cwd = crate::commands::workspace::normalize_path(Path::new(cwd.trim()));
    first_send_in_progress(data, &cwd) || data.sessions.iter().any(|session| {
        session.id.starts_with("chatgpt-draft-")
            && stored_thread(session).map_or(true, super::chatgpt_identity::is_provisional_thread_id)
            && session.workspace.as_deref().is_some_and(|path| crate::commands::same_workspace(path, &cwd))
            && session.extra.get("chatgptFirstSend").and_then(|v| v["at"].as_i64())
                .is_some_and(|at| crate::store::now_ms().abs_diff(at) <= 60_000)
    })
}

fn try_claim_window(session_id: &str) -> Option<u64> {
    let mut slot = window_claim().lock().expect("chatgpt window");
    if slot.is_some() {
        return None;
    }
    let token = WINDOW_TOKEN_NEXT.fetch_add(1, Ordering::SeqCst);
    *slot = Some(WindowClaim {
        token,
        session_id: session_id.to_string(),
    });
    Some(token)
}

fn release_window_token(token: u64) {
    if token == 0 {
        return;
    }
    let mut slot = window_claim().lock().expect("chatgpt window");
    if slot.as_ref().map(|claim| claim.token) == Some(token) {
        *slot = None;
        drop(slot);
        dispatch_queued_phone_replies();
    }
}

fn window_claim_blocks_relaunch() -> bool {
    let sending = window_claim()
        .lock()
        .expect("chatgpt window")
        .is_some();
    sending || generating_set().lock().expect("chatgpt generating").values().any(|watch| watch.generating)
}

pub(crate) fn window_busy_for_switch() -> bool {
    RELAUNCHING.load(Ordering::SeqCst) || window_claim_blocks_relaunch()
}

pub(crate) fn active_window_claim_count() -> usize {
    let sending = usize::from(window_claim().lock().expect("chatgpt window").is_some());
    let generating = generating_set()
        .lock()
        .expect("chatgpt generating")
        .values()
        .filter(|watch| watch.generating)
        .count();
    sending + generating
}

pub(crate) struct DesktopRelaunchGuard(RelaunchGuard);

pub(crate) fn acquire_relaunch_guard() -> Option<DesktopRelaunchGuard> {
    try_acquire_relaunch().map(DesktopRelaunchGuard)
}

fn release_owned_window(session_id: &str) {
    let mut slot = window_claim().lock().expect("chatgpt window");
    if slot.as_ref().map(|claim| claim.session_id.as_str()) == Some(session_id) {
        *slot = None;
    }
}

#[cfg(test)]
fn claim_token_is(token: u64) -> bool {
    if token == 0 {
        return false;
    }
    window_claim()
        .lock()
        .expect("chatgpt window")
        .as_ref()
        .map(|claim| claim.token)
        == Some(token)
}

#[cfg(test)]
pub(super) fn test_with_window_claim<R>(session_id: &str, action: impl FnOnce() -> R) -> R {
    struct Release(u64);
    impl Drop for Release { fn drop(&mut self) { release_window_token(self.0); } }
    let _release = Release(try_claim_window(session_id).expect("test window claim"));
    action()
}

struct RelaunchGuard;

impl Drop for RelaunchGuard {
    fn drop(&mut self) {
        RELAUNCHING.store(false, Ordering::SeqCst);
    }
}

fn try_acquire_relaunch() -> Option<RelaunchGuard> {
    RELAUNCHING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .ok()
        .map(|_| RelaunchGuard)
}

fn note_spawn() {
    *LAST_SPAWN.lock().expect("chatgpt spawn") = Some(Instant::now());
}

fn spawn_still_starting() -> bool {
    LAST_SPAWN
        .lock()
        .expect("chatgpt spawn")
        .is_some_and(|at| at.elapsed() < Duration::from_secs(20))
}

fn wait_for_port(port: u16, deadline: Instant) -> bool {
    while Instant::now() < deadline {
        if port_open(port) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    port_open(port)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOrigin {
    Desktop,
    Phone,
}

fn generating_set() -> &'static Mutex<std::collections::HashMap<String, ReplyWatch>> {
    GENERATING.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

pub fn is_generating(session_id: &str) -> bool {
    if super::chatgpt_native::is_generating(session_id) { return true; }
    generating_set()
        .lock()
        .expect("chatgpt generating")
        .get(session_id).is_some_and(|watch| watch.generating)
}

#[cfg(test)]
pub fn test_set_generating(session_id: &str, on: bool) {
    mark_generating(session_id, on);
}

#[cfg(test)]
pub fn test_block_transport(on: bool) {
    TEST_BLOCK_TRANSPORT.store(on, Ordering::SeqCst);
}

fn transport_blocked() -> bool {
    TEST_BLOCK_TRANSPORT.load(Ordering::SeqCst)
}

fn mark_generating(session_id: &str, on: bool) {
    let mut set = generating_set().lock().expect("chatgpt generating");
    if on {
        set.insert(session_id.to_string(), ReplyWatch {
            token: WINDOW_TOKEN_NEXT.fetch_add(1, Ordering::SeqCst), generating: true,
            since: crate::store::now_ms(),
        });
    } else {
        set.remove(session_id);
    }
}

fn begin_reply_watch(session_id: &str, token: u64) {
    generating_set().lock().expect("chatgpt generating").insert(session_id.to_owned(), ReplyWatch { token, generating: true, since: crate::store::now_ms() });
}

// An exact terminal record can settle a reader whose page was evicted. A
// reader started for a later send must retain ownership until its own end.
pub(super) fn retire_completed_reply_watch(session_id: &str, ended_at: i64) -> Option<bool> {
    let mut set = generating_set().lock().expect("chatgpt generating");
    if set.get(session_id).is_some_and(|watch| watch.since > ended_at) { return None; }
    Some(set.remove(session_id).is_some())
}

fn cancel_reply_watch(session_id: &str) {
    if let Some(watch) = generating_set().lock().expect("chatgpt generating").get_mut(session_id) {
        // Keep ownership until the watcher performs its stopped-turn cleanup.
        // A newer turn can replace the token before that happens.
        watch.generating = false;
    }
}

/// An MCP wait proves this turn has handed control back to the user. Retire
/// the native reader without cancelling the MCP call or sending a desktop stop.
pub(super) fn retire_waiting_reply_watch(session_id: &str) {
    generating_set().lock().expect("chatgpt generating").remove(session_id);
}

pub(crate) fn on_verified_linger_wait(session_id: &str) {
    if retire_completed_reply_watch(session_id, crate::store::now_ms()) == Some(true) {
        settle_waiting_reply_steps(session_id);
    }
}

pub(super) fn settle_waiting_reply_steps(session_id: &str) {
    finish_open_steps(session_id, false);
}

/// A terminal event from this exact desktop turn is authoritative. Clear both
/// reply and wait state now; do not wait for the DOM reader's quiet grace period
/// or issue another stop/navigation command to the desktop client.
pub(super) fn observe_aborted_turn(wait: &WaitState, session_id: &str) {
    cancel_reply_watch(session_id);
    wait.abort_session_waits(session_id);
    wait.end_replying(session_id);
    finish_open_steps(session_id, true);
}

fn watch_token_is(session_id: &str, token: u64) -> bool {
    generating_set().lock().expect("chatgpt generating").get(session_id).is_some_and(|watch| watch.token == token)
}

fn finish_reply_watch(session_id: &str, token: u64) -> bool {
    let mut set = generating_set().lock().expect("chatgpt generating");
    if !set.get(session_id).is_some_and(|watch| watch.token == token) { return false; }
    set.remove(session_id);
    true
}

fn retire_idle_reply_watch(wait: &WaitState, session_id: &str, token: u64) -> bool {
    if !finish_reply_watch(session_id, token) { return false; }
    // A paused native turn must not relight from stale sidebar/log activity.
    // The next real user send explicitly releases this suppression.
    wait.abort_session_waits(session_id);
    wait.end_replying(session_id);
    true
}

pub fn cdp_port() -> u16 {
    std::env::var("LINGER_CHATGPT_CDP_PORT")
        .ok()
        .and_then(|raw| raw.trim().parse().ok())
        .filter(|port| *port > 0)
        .unwrap_or(DEFAULT_CDP_PORT)
}

pub fn relaunch_disabled() -> bool {
    std::env::var("LINGER_CHATGPT_NO_RELAUNCH")
        .ok()
        .is_some_and(|value| value.trim() == "1")
}

pub fn hold_send(generating: bool, should_queue: bool) -> bool {
    generating || should_queue
}

/// Validate native attachments without converting them into textual paths.
pub fn attach_image_note(text: &str, images: &[Value]) -> Result<String, String> {
    native_images(images)?;
    Ok(text.to_owned())
}

fn native_images(images: &[Value]) -> Result<Vec<Value>, String> {
    if images.len() > 8 { return Err(IMAGE_MISS.into()); }
    images.iter().map(|image| {
        let (name, mime, data) = crate::wait::image_markdown_parts(image).ok_or(IMAGE_MISS)?;
        let mime = mime.to_ascii_lowercase();
        let mime = if mime == "image/jpg" { "image/jpeg" } else { &mime };
        if !matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp" | "image/tiff") || data.len() > 12 * 1024 * 1024 {
            return Err(IMAGE_MISS.into());
        }
        let bytes = base64::engine::general_purpose::STANDARD.decode(&data).map_err(|_| IMAGE_MISS)?;
        if bytes.is_empty() { return Err(IMAGE_MISS.into()); }
        Ok(json!({ "name":name, "mimeType":mime, "data":data }))
    }).collect()
}

/// 手机帧上的调试口。单测不探端口。没探过是 `None`，芯片保持隐藏。
pub fn cached_port_up() -> Option<bool> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        cached_port_up_live()
    }
}

#[cfg(not(test))]
fn cached_port_up_live() -> Option<bool> {
    use std::sync::Mutex;
    static CACHE: OnceLock<Mutex<Option<(i64, bool)>>> = OnceLock::new();
    let slot = CACHE.get_or_init(|| Mutex::new(None));
    let now = crate::store::now_ms();
    let mut guard = slot.lock().expect("chatgpt port cache");
    if let Some((at, up)) = *guard {
        if now.saturating_sub(at) < 5_000 {
            return Some(up);
        }
    }
    let up = port_open(cdp_port());
    *guard = Some((now, up));
    Some(up)
}

/// `Get-AppxPackage` 文本里的 InstallLocation。不认写死的版本目录。
pub fn install_location_from_appx(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let (key, rest) = trimmed.split_once(':')?;
        if key.trim().eq_ignore_ascii_case("InstallLocation") {
            let path = rest.trim();
            if !path.is_empty() {
                return Some(path.to_string());
            }
        }
    }
    let only = text.trim();
    if only.is_empty() || only.contains('\n') {
        return None;
    }
    if only.to_ascii_lowercase().contains("windowsapps") || only.to_ascii_lowercase().contains("openai.codex") {
        return Some(only.to_string());
    }
    None
}

pub fn exe_from_install_location(dir: &str) -> PathBuf {
    PathBuf::from(dir.trim()).join("app").join("ChatGPT.exe")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopThread {
    pub id: String,
    pub title: String,
    pub cwd: String,
}

pub fn threads_from_page(value: &Value) -> Vec<DesktopThread> {
    let rows = value
        .get("threads")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    let Some(rows) = rows else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let id = row
                .get("id")
                .or_else(|| row.get("threadId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())?;
            Some(DesktopThread {
                id: id.to_string(),
                title: row
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                cwd: row
                    .get("cwd")
                    .or_else(|| row.get("workspace"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
            })
        })
        .collect()
}

pub fn interpret_send_result(value: &Value, origin: SendOrigin) -> Result<String, String> {
    if value.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(value
            .get("how")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string());
    }
    let reason = value
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if reason == "no-by-id" || (origin == SendOrigin::Phone && reason.is_empty()) {
        return Err(PHONE_NO_API.into());
    }
    if reason == "no-thread" {
        return Err("ChatGPT 侧栏里没有这条线程，没有往别的聊天里打字".into());
    }
    if reason == "new-chat-not-ready" {
        return Err("ChatGPT 新聊天页面尚未就绪，请稍后重试；本次内容未发送".into());
    }
    if reason == "native-dialog-open" {
        let title = value["dialogTitle"].as_str().map(str::trim).filter(|s| !s.is_empty())
            .map(|s| format!("“{s}”")).unwrap_or_default();
        return Err(format!("ChatGPT 桌面有待处理的确认框{title}。请在电脑上处理后重试，本次内容未发送，草稿已保留"));
    }
    if matches!(reason, "no-model-picker" | "model-picker-not-ready" | "model-controls-unavailable") {
        return Err("ChatGPT 模型选择器尚未就绪，请稍后重试；本次内容未发送，草稿已保留".into());
    }
    if matches!(reason, "unknown-service-tier" | "service-tier-not-applied") {
        return Err("ChatGPT 当前模型的速度档位不可用或尚未就绪，请在模型设置中重新选择速度后重试；本次内容未发送，草稿已保留".into());
    }
    if matches!(reason, "project-not-found" | "project-ambiguous" | "project-create-unavailable" | "project-not-selected") {
        return Err("ChatGPT 桌面未能精确匹配并选中该会话的项目目录，请确认对应项目已添加且目录一致；本次内容未发送，草稿已保留".into());
    }
    if reason == "composer-not-empty" {
        return Err("ChatGPT 输入框已有未发送的草稿，请先处理该草稿后重试".into());
    }
    if reason == "composer-has-attachments" {
        return Err("ChatGPT 电脑输入框有未发送的附件，请先发送或移除附件后重试；本次提问未发送".into());
    }
    if reason == "image-attachment-unavailable" || reason == "image-not-accepted" {
        return Err("ChatGPT 未能接收图片附件，本次图文未发送，请重试".into());
    }
    if reason == "input-changed" || reason == "thread-not-active" {
        return Err("ChatGPT 输入框或当前聊天在发送期间发生变化，请重试；已保留输入内容".into());
    }
    if reason == "send-expired" {
        return Err("ChatGPT 页面响应较慢，本次提问未发送；输入内容已保留，可以重试".into());
    }
    if reason == "delivery-unknown" {
        return Err("[delivery_unknown] ChatGPT 原消息的发送结果尚未确认，已暂停重发；请先核对原会话".into());
    }
    if reason == "send-interrupted" {
        return Err("ChatGPT 页面在发送前中断，本次提问未发送；输入内容已保留".into());
    }
    if reason == "thread-busy" {
        return Err("ChatGPT 原线程仍在运行，消息保留在待发队列中".into());
    }
    if reason == "thread-lifecycle-changed" {
        return Err("chatgpt_lifecycle_changed: 原会话在发送前被归档或删除，内容已保留".into());
    }
    if reason == "send-not-ready" {
        return Err("ChatGPT 发送按钮尚未就绪，本次内容未发送，草稿已保留；请稍后重试".into());
    }
    if reason.is_empty() {
        return Err("ChatGPT 桌面没有可发送的输入框".into());
    }
    Err(format!("ChatGPT 桌面没有可发送的输入框（{reason}）"))
}

pub fn interpret_stop_result(value: &Value) -> Result<(), String> {
    if value.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(())
    } else {
        Err(NO_STOP.into())
    }
}

fn port_open(port: u16) -> bool {
    super::grok_bot_cdp::connect_loopback(port).is_ok()
}

/// Resolve the native engine from the same installed client as the desktop.
/// macOS bundles the CLI inside Resources rather than next to a Windows exe.
pub(crate) fn native_engine_exe() -> Result<PathBuf, String> {
    installed_native_engine(&install_exe()?)
}

fn installed_native_engine(desktop: &Path) -> Result<PathBuf, String> {
    let path = native_engine_path(desktop)
        .ok_or("ChatGPT 安装位置无效")?;
    if path.is_file() { Ok(path) } else { Err("找不到已安装的 ChatGPT 原生引擎".into()) }
}

pub(crate) fn native_node_exe() -> Result<PathBuf, String> {
    native_node_path(&install_exe()?)
}

pub(super) fn native_connection_paths() -> Result<(PathBuf, PathBuf), String> {
    let desktop = install_exe()?;
    Ok((installed_native_engine(&desktop)?, native_node_path(&desktop)?))
}

fn native_node_path(desktop: &Path) -> Result<PathBuf, String> {
    let parent = desktop.parent().ok_or("ChatGPT 安装位置无效")?;
    #[cfg(target_os = "macos")]
    let bundled = parent.parent().ok_or("ChatGPT 安装位置无效")?.join("Resources/cua_node/bin/node");
    #[cfg(not(target_os = "macos"))]
    let bundled = parent.join("resources/cua_node/bin/node.exe");
    if bundled.is_file() { Ok(bundled) } else { Ok(PathBuf::from("node")) }
}

pub(crate) fn native_engine_path(desktop: &Path) -> Option<PathBuf> {
    let parent = desktop.parent()?;
    #[cfg(target_os = "macos")]
    { Some(parent.parent()?.join("Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex")) }
    #[cfg(not(target_os = "macos"))]
    { Some(parent.join("resources/codex.exe")) }
}

#[cfg(windows)]
fn registered_chatgpt_exe() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
    use windows::Win32::Storage::Packaging::Appx::{
        GetPackagePathByFullName, GetPackagesByPackageFamily, PACKAGE_FULL_NAME_MAX_LENGTH,
    };

    // A single registered version is the common case. Let the existing Appx
    // lookup handle multiple registrations, other publishers and all-user installs.
    let mut names = [0u16; PACKAGE_FULL_NAME_MAX_LENGTH as usize + 1];
    let mut name_len = names.len() as u32;
    let mut count = 1;
    let mut name = PWSTR::null();
    // The API writes one pointer into our name buffer. Both outlive the subsequent path lookup.
    let result = unsafe { GetPackagesByPackageFamily(w!("OpenAI.Codex_2p2nqsd0c76g0"),
        &mut count, Some(&mut name), &mut name_len, Some(PWSTR(names.as_mut_ptr()))) };
    if result != ERROR_SUCCESS || count != 1 || name.is_null() { return None; }
    let full_name = PCWSTR(name.as_ptr());
    let mut path_len = 0;
    if unsafe { GetPackagePathByFullName(full_name, &mut path_len, None) } != ERROR_INSUFFICIENT_BUFFER {
        return None;
    }
    let mut path = vec![0u16; path_len as usize];
    if unsafe { GetPackagePathByFullName(full_name, &mut path_len, Some(PWSTR(path.as_mut_ptr()))) } != ERROR_SUCCESS {
        return None;
    }
    let end = path.iter().position(|unit| *unit == 0)?;
    let exe = PathBuf::from(OsString::from_wide(&path[..end])).join("app").join("ChatGPT.exe");
    exe.is_file().then_some(exe)
}

pub fn install_exe() -> Result<PathBuf, String> {
    if let Ok(raw) = std::env::var("LINGER_CHATGPT_EXE") {
        let path = PathBuf::from(raw.trim());
        if path.is_file() {
            if crate::host::is_app_translocation(&path) {
                return Err(
                    "这个应用还在磁盘映像的临时目录里。请先把它拖进「应用程序」再打开。".into(),
                );
            }
            return Ok(path);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let candidates = crate::host::macos_bundle_candidates(home.as_deref(), "ChatGPT.app");
        return crate::host::find_macos_app_exe(&candidates);
    }
    #[cfg(not(target_os = "macos"))]
    {
        #[cfg(windows)]
        if let Some(exe) = registered_chatgpt_exe() { return Ok(exe); }
        powershell_install_exe()
    }
}

#[cfg(not(target_os = "macos"))]
fn powershell_install_exe() -> Result<PathBuf, String> {
    let script = r#"
$pkg = Get-AppxPackage -Name OpenAI.Codex -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $pkg) {
  $pkg = Get-AppxPackage -AllUsers -Name OpenAI.Codex -ErrorAction SilentlyContinue | Select-Object -First 1
}
if ($pkg) { $pkg.InstallLocation }
"#;
    let output = crate::commands::no_window_command("powershell").args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|e| format!("查询 ChatGPT 安装位置失败: {e}"))?;
    if !output.status.success() {
        return Err("没有查到官方 ChatGPT 桌面（OpenAI.Codex）".into());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let dir = install_location_from_appx(&text).ok_or("没有查到官方 ChatGPT 桌面（OpenAI.Codex）")?;
    let exe = exe_from_install_location(&dir);
    if !exe.is_file() {
        return Err(format!("ChatGPT.exe 不在 {}", exe.display()));
    }
    Ok(exe)
}

#[cfg(target_os = "macos")]
fn macos_chatgpt_ps() -> Result<String, String> {
    let output = std::process::Command::new("ps")
        .args(["-axww", "-o", "pid=,comm="])
        .output()
        .map_err(|e| format!("查询 ChatGPT 运行状态失败: {e}"))?;
    if !output.status.success() {
        return Err(format!("查询 ChatGPT 运行状态失败: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

// Helpers and the bundled app-server may outlive the window. Only the main
// executable owns Electron's single-instance lock and must stop before restart.
fn macos_main_pids(text: &str) -> Vec<u32> {
    text.lines().filter_map(|line| {
        let (pid, command) = line.trim().split_once(char::is_whitespace)?;
        let command = command.trim();
        // ps comm supplies the executable path only; arguments cannot impersonate it.
        if !command.starts_with('/') || !command.ends_with("/ChatGPT.app/Contents/MacOS/ChatGPT") {
            return None;
        }
        pid.parse::<u32>().ok().filter(|pid| *pid > 0)
    }).collect()
}

fn official_window_running() -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        let text = macos_chatgpt_ps()?;
        return Ok(!macos_main_pids(&text).is_empty());
    }
    #[cfg(not(target_os = "macos"))]
    {
    let script = r#"
$ErrorActionPreference = 'Stop'
$running = @(Get-CimInstance Win32_Process -Filter "Name = 'ChatGPT.exe'" |
    Where-Object { $_.CommandLine -and $_.CommandLine -notmatch '(?:^|\s)--type(?:=|\s)' })
if ($running.Count -gt 0) { 'running' } else { 'stopped' }
"#;
    let output = crate::commands::no_window_command("powershell")
        .args(["-NoProfile", "-Command", script])
        .output()
        .map_err(|e| format!("查询 ChatGPT 运行状态失败: {e}"))?;
    if !output.status.success() {
        return Err(format!("查询 ChatGPT 运行状态失败: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    match String::from_utf8_lossy(&output.stdout).trim() {
        "running" => Ok(true),
        "stopped" => Ok(false),
        _ => Err("无法确认 ChatGPT 运行状态，未启动新进程".into()),
    }
    }
}

fn start_official_window_if_absent(
    port: u16,
    is_running: impl FnOnce() -> Result<bool, String>,
    launch: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if is_running()? {
        return Err(format!("ChatGPT 已在运行，但本机调试端口 {port} 暂不可用；已保留现有窗口，请稍后重试。如未启用调试连接，请自行退出后用 --remote-debugging-port={port} 启动"));
    }
    launch()
}

/// Read-only: a listening socket alone does not prove it is the ChatGPT window.
pub(crate) fn debug_window_connected(port: u16) -> bool {
    super::grok_bot_cdp::list_page_targets(port)
        .is_ok_and(|targets| pick_chatgpt_page(&targets).is_some())
}

pub fn environment_status() -> Result<Value, String> {
    let connected = debug_window_connected(cdp_port());
    let running = connected || official_window_running()?;
    let installed = install_exe().is_ok();
    let busy = RELAUNCHING.load(Ordering::SeqCst) || window_claim_blocks_relaunch();
    Ok(json!({
        "connected": connected, "running": running, "installed": installed, "busy": busy,
        "restartRequired": running && !connected,
        "canRepair": installed && !connected && !busy && !relaunch_disabled(),
        "message": if connected { "ChatGPT 已连接" } else if !installed {
            "未找到 ChatGPT，请先安装桌面客户端"
        } else if relaunch_disabled() { "当前配置禁止自动启动 ChatGPT" }
        else if busy { "ChatGPT 正在处理任务，请完成后再修复" }
        else { "当前环境未连接" }
    }))
}

pub(crate) fn account_switch_capabilities() -> Value {
    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        std::env::consts::OS
    };
    #[cfg(test)]
    let (installed, connected, running) = (false, false, false);
    #[cfg(not(test))]
    let (installed, connected, running) = {
        let connected = debug_window_connected(cdp_port());
        let running = connected || official_window_running().unwrap_or(false);
        (install_exe().is_ok(), connected, running)
    };
    let busy = window_busy_for_switch();
    let native_direct = !relaunch_disabled();
    json!({
        "platform": platform,
        "installed": installed,
        "connected": connected,
        "running": running,
        "busy": busy,
        "relaunchDisabled": relaunch_disabled(),
        "nativeDirectSwitch": native_direct,
        "assistedSupported": true,
        "reason": if native_direct {
            "支持由 Linger 直接切换默认 Codex 登录凭证并重启 ChatGPT 桌面端，切换后独立回读核验。"
        } else {
            "当前配置禁止自动重启 ChatGPT，将使用辅助切换。"
        }
    })
}

/// Safely stops the ChatGPT desktop main process for an account switch when running.
/// Returns `Ok(true)` if a running desktop instance was stopped, `Ok(false)` if it was not running.
pub(crate) fn quit_for_account_switch() -> Result<bool, String> {
    if relaunch_disabled() {
        return Err("当前配置禁止自动重启 ChatGPT".into());
    }
    if window_claim_blocks_relaunch() {
        return Err(WINDOW_BUSY.into());
    }
    let running = official_window_running()?;
    if !running {
        return Ok(false);
    }
    let exe = install_exe()?;
    request_chatgpt_quit(&exe)?;
    Ok(true)
}

/// Launches ChatGPT desktop with the debug port after switching credentials and
/// waits until the window connects (up to 25s). Returns `Ok(true)` once connected.
pub(crate) fn relaunch_for_account_switch() -> Result<bool, String> {
    if relaunch_disabled() {
        return Err("当前配置禁止自动启动 ChatGPT".into());
    }
    let exe = install_exe()?;
    let port = cdp_port();
    start_official_window_if_absent(port, official_window_running, || launch_debug_window(&exe, port))?;
    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        if debug_window_connected(port) {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok(false)
}

fn launch_debug_window(exe: &Path, port: u16) -> Result<(), String> {
    Command::new(exe).arg(format!("--remote-debugging-port={port}"))
        .arg("--remote-debugging-address=127.0.0.1")
        .spawn().map_err(|e| format!("启动 ChatGPT 失败: {e}"))?;
    eprintln!("[chatgpt-environment] launched {} with debug port {port}", exe.display());
    note_spawn();
    Ok(())
}

/// Only a deliberate repair may close an existing app; ordinary sends never do.
pub fn repair_environment(confirm_restart: bool) -> Result<Value, String> {
    let status = environment_status()?;
    if status["connected"] == true { return Ok(status); }
    let exe = install_exe()?;
    let _guard = try_acquire_relaunch().ok_or("正在修复，请稍候")?;
    if debug_window_connected(cdp_port()) {
        drop(_guard);
        return environment_status();
    }
    let running = official_window_running()?;
    require_environment_repair(running, window_claim_blocks_relaunch(), relaunch_disabled(), confirm_restart)?;
    if running {
        eprintln!("[chatgpt-environment] stopping main process");
        request_chatgpt_quit(&exe)?;
        eprintln!("[chatgpt-environment] main process stopped");
    }
    let port = cdp_port();
    start_official_window_if_absent(port, official_window_running, || launch_debug_window(&exe, port))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if debug_window_connected(port) {
            // Do not report the guard's own repairing state after success.
            drop(_guard);
            return environment_status();
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err("ChatGPT 已启动，连接尚未就绪，请稍后重新检查".into())
}

fn require_environment_repair(running: bool, busy: bool, disabled: bool, confirmed: bool) -> Result<(), String> {
    if disabled { return Err("当前配置禁止自动启动 ChatGPT".into()); }
    if busy { return Err(WINDOW_BUSY.into()); }
    if running && !confirmed { return Err("修复需要重启 ChatGPT，请先确认".into()); }
    Ok(())
}

// CloseMainWindow only closes/hides Electron's visible window and can leave its
// single-instance owner alive. Request normal termination of the exact main
// process instead, then terminate that same main process if it hides/refuses.
// Only the explicitly confirmed repair calls this; never terminate child agents.
#[cfg(windows)]
const WINDOWS_CHATGPT_QUIT_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$running = @(Get-CimInstance Win32_Process -Filter "Name = 'ChatGPT.exe'" |
    Where-Object { $_.CommandLine -and $_.CommandLine -notmatch '(?:^|\s)--type(?:=|\s)' -and
        $_.ExecutablePath -ieq $env:LINGER_CHATGPT_QUIT_EXE })
foreach ($client in $running) {
    $process = Get-Process -Id $client.ProcessId -ErrorAction SilentlyContinue
    if (-not $process) { continue }
    if ($process.Path -ine $env:LINGER_CHATGPT_QUIT_EXE) { throw 'ChatGPT process identity changed' }
    # Retain a handle before requesting exit, avoiding PID reuse at fallback.
    $null = $process.Handle
    & "$env:SystemRoot\System32\taskkill.exe" /PID $client.ProcessId
    if (-not $process.WaitForExit(4000)) {
        $process.Kill()
        if (-not $process.WaitForExit(4000)) { throw 'ChatGPT main process did not exit' }
    }
}
"#;

fn request_chatgpt_quit(exe: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let _ = exe;
        let pids = macos_main_pids(&macos_chatgpt_ps()?);
        if pids.is_empty() { return Ok(()); }
        let mut cmd = Command::new("/bin/kill");
        cmd.arg("-TERM").args(pids.iter().map(u32::to_string));
        cmd
    };
    #[cfg(not(target_os = "macos"))]
    let mut cmd = {
        let mut cmd = Command::new("powershell");
        #[cfg(windows)]
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", WINDOWS_CHATGPT_QUIT_SCRIPT])
            .env("LINGER_CHATGPT_QUIT_EXE", exe);
        #[cfg(not(windows))]
        cmd.args(["-NoProfile", "-NonInteractive", "-Command",
            "throw 'ChatGPT restart is unsupported on this platform'"]);
        #[cfg(windows)] {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd
    };
    struct QuitHelper(std::process::Child);
    impl Drop for QuitHelper {
        fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
    }
    let mut helper = QuitHelper(cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
        .spawn().map_err(|e| format!("无法请求 ChatGPT 退出: {e}"))?);
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        if let Some(status) = helper.0.try_wait().map_err(|e| e.to_string())? {
            if !status.success() && official_window_running()? {
                return Err(format!("ChatGPT 退出请求失败（{status}），请检查系统权限后重试"));
            }
        }
        if !official_window_running()? { return Ok(()); }
        std::thread::sleep(Duration::from_millis(300));
    }
    Err("ChatGPT 主进程尚未退出，请处理客户端提示后重试".into())
}

pub fn ensure_debug_port() -> Result<u16, String> {
    let port = cdp_port();
    if port_open(port) && !RELAUNCHING.load(Ordering::SeqCst) {
        return Ok(port);
    }
    if relaunch_disabled() {
        return Err(format!("ChatGPT 本机调试端口 {port}（IPv4/IPv6）没开"));
    }
    let down = format!("ChatGPT 本机调试端口 {port}（IPv4/IPv6）没有起来，没有往输入框里打字");
    // 安装位置查询可能很慢，后面还有 20 秒等端口。别人正在拉起时不要提前报失败。
    let give_up = Instant::now() + Duration::from_secs(90);
    let stuck = Instant::now() + Duration::from_secs(120);
    loop {
        if port_open(port) && !RELAUNCHING.load(Ordering::SeqCst) {
            return Ok(port);
        }
        if window_claim_blocks_relaunch() && !RELAUNCHING.load(Ordering::SeqCst) {
            return Err(WINDOW_BUSY.into());
        }
        if let Some(_guard) = try_acquire_relaunch() {
            if port_open(port) {
                return Ok(port);
            }
            if window_claim_blocks_relaunch() {
                return Err(WINDOW_BUSY.into());
            }
            if spawn_still_starting() {
                let ready = Instant::now() + Duration::from_secs(20);
                if wait_for_port(port, ready) {
                    return Ok(port);
                }
                if window_claim_blocks_relaunch() {
                    return Err(WINDOW_BUSY.into());
                }
            }
            let exe = install_exe()?;
            // 查安装位置期间别人可能已经占窗或把端口拉起来，启动前再检查。
            if port_open(port) {
                return Ok(port);
            }
            if window_claim_blocks_relaunch() {
                return Err(WINDOW_BUSY.into());
            }
            start_official_window_if_absent(port, official_window_running, || {
                let mut cmd = Command::new(&exe);
                cmd.arg(format!("--remote-debugging-port={port}"));
                cmd.spawn().map_err(|e| {
                    #[cfg(target_os = "macos")]
                    {
                        return crate::host::explain_exec_error("ChatGPT", &e);
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        format!("启动 ChatGPT 失败: {e}")
                    }
                })?;
                Ok(())
            })?;
            note_spawn();
            let ready = Instant::now() + Duration::from_secs(20);
            if wait_for_port(port, ready) {
                return Ok(port);
            }
            return Err(down);
        }
        if Instant::now() >= stuck
            || (Instant::now() >= give_up && !RELAUNCHING.load(Ordering::SeqCst))
        {
            return Err(down);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn pick_chatgpt_page(targets: &[super::grok_bot_cdp::CdpTarget]) -> Option<&super::grok_bot_cdp::CdpTarget> {
    // Avatar/utility windows have the same title as the main window. Never let
    // CDP enumeration order choose the window we create or send a chat in.
    targets.iter().find(|target| {
        let url = target.url.to_ascii_lowercase();
        url.split(['?', '#']).next() == Some("app://-/index.html")
            && !url.contains("initialroute=")
    })
}

fn connect_main_page(port: u16) -> Result<super::grok_bot_cdp::CdpSession, String> {
    let targets = super::grok_bot_cdp::list_page_targets(port)?;
    let page = pick_chatgpt_page(&targets)
        .ok_or_else(|| "ChatGPT 调试端口上没有主窗口，请先打开主窗口".to_string())?;
    super::grok_bot_cdp::CdpSession::connect(&page.ws_url)
}

pub(super) fn app_server_page_endpoint() -> Result<String, String> {
    let unavailable = "ChatGPT 桌面客户端的本机连接不可用";
    if transport_blocked() { return Err(unavailable.into()); }
    let targets = super::grok_bot_cdp::list_page_targets(cdp_port()).map_err(|_| unavailable)?;
    pick_chatgpt_page(&targets).map(|page| page.ws_url.clone()).ok_or_else(|| unavailable.into())
}

pub(super) fn eval_page(port: u16, expression: &str) -> Result<Value, String> {
    connect_main_page(port)?.eval(expression)
}

pub(super) fn lifecycle_events(cursor: &Value) -> Result<Value, String> {
    let port = cdp_port();
    if transport_blocked() || !port_open(port) { return Ok(Value::Null); }
    let ui = include_str!("chatgpt_lifecycle_ui.js");
    eval_page(port, &format!("({ui})({})", json!({"cursor":cursor})))
}

pub(super) fn restore_archived_thread(thread: &str) -> Result<bool, String> {
    let port = cdp_port();
    if transport_blocked() || !port_open(port) { return Ok(false); }
    let ui = include_str!("chatgpt_lifecycle_ui.js");
    let reply = eval_page(port, &format!("({ui})({})", json!({"restore":thread})))
        .map_err(|_| "ChatGPT 恢复结果待确认，请重新检查")?;
    if reply["supported"] == false { return Ok(false); }
    if reply["restored"] == true { return Ok(true); }
    Err(if reply["unknown"] == true {
        "ChatGPT 恢复结果待确认，请重新检查"
    } else {
        "ChatGPT 未能恢复原会话，请在客户端设置的已归档列表核对"
    }.into())
}

struct SendTransport {
    port: u16,
    session: Option<super::grok_bot_cdp::CdpSession>,
}

impl SendTransport {
    fn evaluate(&mut self, expression: &str) -> Result<Value, String> {
        if self.session.is_none() {
            let targets = super::grok_bot_cdp::list_page_targets(self.port)?;
            let page = pick_chatgpt_page(&targets)
                .ok_or_else(|| "ChatGPT 主窗口连接中断".to_string())?;
            let mut session = super::grok_bot_cdp::CdpSession::connect(&page.ws_url)?;
            session.set_io_timeout(Duration::from_secs(3));
            // Keep this CDP agent alive for the whole operation. Focus emulation
            // activates native editor commits without raising the OS window.
            // Commands on one socket are ordered. The following evaluation
            // consumes this response too, without a separate blocking wait.
            session.send_command("Emulation.setFocusEmulationEnabled", json!({ "enabled": true }))?;
            self.session = Some(session);
        }
        let result = self.session.as_mut().expect("send transport").eval(expression);
        if result.is_err() { self.session = None; }
        result
    }
}

impl Drop for SendTransport {
    fn drop(&mut self) {
        if let Some(session) = self.session.as_mut() {
            let _ = session.send_command("Emulation.setFocusEmulationEnabled", json!({ "enabled": false }));
        }
    }
}

fn run_page_send(port: u16, key: &str, expression: &str) -> Result<Value, String> {
    let _team_window = crate::dev_teams::window_lease::ordinary(port)?;
    let mut transport = SendTransport { port, session: None };
    send_with_receipt(key, expression, |expression| transport.evaluate(expression), Duration::from_secs(40))
}

const DESKTOP_UI: &str = include_str!("chatgpt_desktop_ui.js");
const SEND_RECEIPT: &str = include_str!("chatgpt_send_receipt.js");

/// Read only through the already-open window. Quota polling must never relaunch it.
pub fn read_account_quota() -> Result<Value, String> {
    let port = cdp_port();
    if transport_blocked() || !port_open(port) {
        return Err("ChatGPT 主窗口调试连接未就绪".into());
    }
    eval_page(port, include_str!("chatgpt_desktop_quota.js")).map_err(|error| {
        let details = error.strip_prefix("Runtime.evaluate exception: ")
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        let message = details.as_ref().and_then(|v| v["exception"]["description"].as_str())
            .and_then(|text| text.lines().next()).and_then(|line| line.strip_prefix("Error: "));
        match message {
            Some(message) if message.starts_with("ChatGPT ") => message.to_owned(),
            _ => "ChatGPT 额度连接中断，请确认主窗口已打开".into(),
        }
    })
}

fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

fn send_expression(thread_id: &str, text: &str, images: &[Value], origin: SendOrigin, focus: &str, model: &str, effort: &str, service_tier: &str, cwd: &str) -> String {
    format!(
        "(async (control) => {{ const ui = {DESKTOP_UI}; ui.setScheduler(control); return await ui.send({{ ...control, threadId: {}, text: {}, images: {}, phone: {}, focus: {}, model: {}, effort: {}, serviceTier: {}, cwd: {} }}); }})",
        js_string(thread_id),
        js_string(text),
        serde_json::to_string(images).expect("native image JSON"),
        origin == SendOrigin::Phone,
        js_string(focus),
        js_string(model),
        js_string(effort),
        js_string(service_tier),
        js_string(cwd),
    )
}

fn send_with_receipt(
    key: &str,
    send: &str,
    mut evaluate: impl FnMut(&str) -> Result<Value, String>,
    budget: Duration,
) -> Result<Value, String> {
    let start = format!("{SEND_RECEIPT}({{ key: {}, action: 'start', run: {send} }})", js_string(key));
    let poll = format!("{SEND_RECEIPT}({{ key: {} }})", js_string(key));
    let cancel = format!("{SEND_RECEIPT}({{ key: {}, action: 'cancel' }})", js_string(key));
    let deadline = Instant::now() + budget;
    // Start exactly once. Even if its response is lost, the task may already
    // have clicked Send. Every later request only reads that task's receipt.
    let mut snapshot = evaluate(&start);
    loop {
        match snapshot {
            Ok(ref value) if value["state"] == "done" => return Ok(value["result"].clone()),
            // A missing receipt after a reload is ambiguous; never recreate it.
            Ok(ref value) if value["state"] == "missing" => break,
            _ => {}
        }
        if Instant::now() >= deadline { break; }
        std::thread::sleep(Duration::from_millis(50));
        snapshot = evaluate(&poll);
    }
    if let Ok(value) = evaluate(&cancel) {
        if value["state"] == "done" { return Ok(value["result"].clone()); }
    }
    Err("[delivery_unknown] ChatGPT 连接暂时中断，尚未确认发送结果；请恢复电脑客户端连接后核对消息".into())
}

fn reply_expression(thread_id: &str, text: &str, alias: &str) -> String {
    format!(
        "(async () => {{ const ui = {DESKTOP_UI}; return await ui.read({{ threadId: {}, text: {}, aliasThreadId: {} }}); }})()",
        js_string(thread_id), js_string(text), js_string(alias),
    )
}

fn recover_expression(thread_id: &str, text: &str) -> String {
    format!(
        "(async () => {{ const ui = {DESKTOP_UI}; return await ui.recover({{ threadId: {}, text: {}, navigate: false }}); }})()",
        js_string(thread_id), js_string(text),
    )
}

pub(crate) fn resume_snapshot(store: &Store, session_id: &str) -> Result<Value, String> {
    let thread = page_thread_of(store, session_id);
    let text = store.read(|data| data.sessions.sessions.iter().find(|s| s.id == session_id)
        .and_then(|s| s.messages.iter().rev().find(|m| m.role == "user")).map(|m| m.body.clone())).ok_or("原会话没有可继续的任务")?;
    eval_page(cdp_port(), &reply_expression(&thread, &text, ""))
}

fn assistant_text_from_snapshot(value: &Value) -> Option<&str> {
    if value.get("matched").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    value.get("assistantText").and_then(Value::as_str).map(str::trim)
}

fn workflow_quota_failure(snapshot: &Value, thread: &str) -> Option<crate::workflows::adapter::DeliveryFailure> {
    let error = &snapshot["quotaFailure"];
    let user = snapshot["userItemId"].as_str().filter(|id| !id.is_empty())?;
    if thread.is_empty() || snapshot["threadId"] != thread || snapshot["matched"] != true
        || snapshot["stop"] != false || snapshot["stopped"] == true || snapshot["reconnecting"] == true
        || assistant_text_from_snapshot(snapshot) != Some("") || error["userItemId"] != user
        || !matches!(error["codexErrorInfo"].as_str(), Some("usageLimitExceeded" | "UsageLimitExceeded"))
    { return None; }
    Some(crate::workflows::adapter::DeliveryFailure::QuotaExhausted {
        reason: "usage_limit_exceeded".into(), reset_at_ms: None, account_id: None,
    })
}

fn reply_snapshot_replays_history(messages: &[crate::store::Message], snapshot: &Value) -> bool {
    if snapshot["matched"] != true { return false; }
    let Some(last_user) = messages.iter().rposition(|message| message.role == "user") else { return false; };
    let user_id = snapshot["userItemId"].as_str().filter(|id| !id.is_empty());
    let answer_id = snapshot["assistantItemId"].as_str().filter(|id| !id.is_empty());
    if let (Some(expected), Some(observed)) = (messages[last_user].extra.get("chatgptUserItemId")
        .and_then(Value::as_str).filter(|id| !id.is_empty()), user_id) {
        if expected != observed { return true; }
    }
    // DOM innerText drops Markdown markers, so text comparison cannot identify
    // a replay reliably. Native item IDs also survive a renderer/page remount.
    messages[..last_user].iter().any(|message| {
        let (key, observed) = if message.role == "user" { ("chatgptUserItemId", user_id) }
            else if message.role == "assistant" { ("chatgptAssistantItemId", answer_id) }
            else { return false; };
        observed.is_some_and(|id| message.extra.get(key).and_then(Value::as_str) == Some(id))
    })
}

fn settle_reply_snapshot(
    store: &Store,
    session_id: &str,
    body: String,
    snapshot: &Value,
    still_owned: impl FnOnce() -> bool,
) -> Result<bool, String> {
    let identified = snapshot["matched"] == true && ["userItemId", "assistantItemId"].iter()
        .all(|key| snapshot[*key].as_str().is_some_and(|id| !id.is_empty()));
    let mut accepted = false;
    store.op_settle_turn_assistant_if(session_id, body, identified, |messages| {
        accepted = still_owned() && !reply_snapshot_replays_history(messages, snapshot);
        accepted
    })?;
    // A rejected guard is not a settled reply. Keep watching the newer turn.
    Ok(accepted)
}

fn refresh_reply_watch_deadline(deadline: Instant, snapshot: &Value, now: Instant) -> Instant {
    if snapshot["matched"] == true && snapshot["stop"] == true
        && snapshot["reconnecting"] != true && snapshot["stopped"] != true {
        now + WATCH_LIMIT
    } else {
        deadline
    }
}

#[derive(Default)]
struct ReplyIdleEvidence {
    ticks: u8,
}

impl ReplyIdleEvidence {
    fn observe(&mut self, snapshot: &Value, waiting: bool) -> bool {
        let stopped = snapshot["matched"] == true && snapshot["stopped"] == true;
        let has_answer = assistant_text_from_snapshot(snapshot).is_some_and(|text| !text.is_empty());
        let idle = stopped || (!has_answer && matches!(snapshot["threadState"].as_str(),
            Some("idle" | "error" | "paused" | "interrupted")));
        // Sidebar idle may briefly precede the start button's state update.
        // A real stop control, MCP wait or decision still owns this turn.
        if !idle || waiting || snapshot["stop"] == true || snapshot["reconnecting"] == true {
            self.ticks = 0;
        } else {
            self.ticks = self.ticks.saturating_add(1);
        }
        self.ticks >= 5
    }
}

fn stop_expression(session_id: &str) -> String {
    format!(
        "(async () => {{ const ui = {DESKTOP_UI}; return await ui.stop({{ threadId: {} }}); }})()",
        js_string(&transport_thread_of(session_id)),
    )
}

fn list_expression() -> &'static str {
    r#"(async () => {
  const api = window.__lingerChatgpt;
  if (api && typeof api.threads === "function") {
    const threads = await api.threads();
    return { threads: Array.isArray(threads) ? threads : [] };
  }
  const threads = Array.from(document.querySelectorAll("[data-app-action-sidebar-thread-id]")).map((node) => ({
    id: node.getAttribute("data-app-action-sidebar-thread-id") || "",
    title: node.getAttribute("data-app-action-sidebar-thread-title") || ""
  }));
  return { href: location.href, title: document.title, threads };
})()"#
}

pub(super) fn live_model_catalog() -> Result<Value, String> {
    if transport_blocked() {
        return Err("ChatGPT 传输已关闭".into());
    }
    // Current settings and speed are live picker state, not five-minute account
    // metadata. Serialize reads, but only use a cache when that picker is absent.
    // Keep the read-only CDP connection warm. Reconnecting (including target
    // discovery and IPv4/IPv6 fallback) for every chip/menu read is expensive.
    static READ_CATALOG: Mutex<Option<(u16, super::grok_bot_cdp::CdpSession)>> = Mutex::new(None);
    let mut connection = READ_CATALOG.lock().unwrap();
    let port = cdp_port();
    // Merely opening mobile settings must not restart the official window,
    // navigate a thread, or open the picker's menu during a reply.
    let warm = connection.is_some();
    let mut result = read_model_catalog(&mut connection, port);
    if result.is_err() {
        *connection = None;
        // A retained socket can outlive its renderer. Rediscover once in this
        // request, so Retry recovers immediately after a desktop restart.
        if warm { result = read_model_catalog(&mut connection, port); }
        if result.is_err() { *connection = None; }
    }
    // Serialize fallback reads too: simultaneous desktop/phone requests must
    // not spawn a burst of native hosts. No thread or picker is changed.
    drop(connection);
    result
}

pub fn catalog_models() -> Result<Value, String> {
    // Offline transport fixtures must not fall through to the real signed-in account.
    #[cfg(test)]
    if transport_blocked() { return Err("ChatGPT 传输已关闭".into()); }
    let result = model_catalog_from_sources(live_model_catalog(), super::chatgpt_models::read);
    match result {
        Ok(value) => {
            *MODEL_CATALOG.lock().unwrap() = Some((Instant::now(), value.clone()));
            Ok(value)
        }
        Err(error) => {
            if model_catalog_account_error(&error) {
                // Never show another signed-in account's cached capabilities.
                *MODEL_CATALOG.lock().unwrap() = None;
                return Err(error);
            }
            if let Some(mut value) = cached_catalog(MODEL_CATALOG.lock().unwrap().as_ref(), Duration::from_secs(10 * 60)) {
                value["catalogError"] = json!(error);
                return Ok(value);
            }
            Err(error)
        }
    }
}

fn read_model_catalog(connection: &mut Option<(u16, super::grok_bot_cdp::CdpSession)>, port: u16) -> Result<Value, String> {
    if connection.as_ref().map(|entry| entry.0) != Some(port) {
        let targets = super::grok_bot_cdp::list_page_targets(port)?;
        let page = pick_chatgpt_page(&targets).ok_or("ChatGPT 主窗口未打开")?;
        let session = super::grok_bot_cdp::CdpSession::connect(&page.ws_url)?;
        session.set_io_timeout(Duration::from_secs(3));
        *connection = Some((port, session));
    }
    connection.as_mut().expect("catalog connection").1.eval(&format!(
        "(async () => {{ const ui = {DESKTOP_UI}; return await ui.models({{ readOnly: true }}); }})()"
    ))
}

fn model_catalog_account_error(error: &str) -> bool {
    error == super::chatgpt_models::SIGNED_OUT || error == super::chatgpt_models::ACCOUNT_CHANGED
}

fn model_catalog_from_sources(result: Result<Value, String>, native: impl FnOnce() -> Result<Value, String>) -> Result<Value, String> {
    if let Ok(value) = &result {
        if value["ok"] == true && value["models"].as_array().is_some_and(|rows| !rows.is_empty()) {
            let mut value = value.clone();
            describe_live_options(&mut value);
            return Ok(value);
        }
    }
    // The model catalog is account metadata. It must remain usable when the
    // desktop was opened normally without CDP, or is on a non-composer page.
    let native_error = match native() {
        Ok(value) if value["ok"] == true && value["models"].as_array().is_some_and(|rows| !rows.is_empty()) => return Ok(value),
        Ok(_) => "ChatGPT 原生模型目录未返回可用模型".to_owned(),
        Err(error) if model_catalog_account_error(&error) => return Err(error),
        Err(error) => error,
    };
    let error = match &result {
        Err(error) => {
            eprintln!("[chatgpt] model catalog transport: {error}");
            "ChatGPT 桌面连接暂不可用".to_owned()
        }
        Ok(value) => format!("ChatGPT 模型读取失败（{}），请在客户端返回聊天后重试", value["reason"].as_str().unwrap_or("unknown")),
    };
    Err(format!("{error}；{native_error}"))
}

fn cached_catalog(cache: Option<&(Instant, Value)>, ttl: Duration) -> Option<Value> {
    let (at, value) = cache?;
    if at.elapsed() >= ttl || value["ok"] != true || !value["models"].as_array().is_some_and(|rows| !rows.is_empty()) {
        return None;
    }
    let mut cached = value.clone();
    cached["cached"] = json!(true);
    cached["source"] = json!("cached");
    cached["applied"] = json!(false);
    cached["note"] = json!("显示上次读取的客户端设置，请在客户端返回聊天后刷新确认");
    Some(cached)
}

fn validate_model(catalog: &Value, model: &str) -> Result<(), String> {
    if !model.is_empty() && !catalog["models"].as_array().is_some_and(|rows| {
        rows.iter().any(|row| row["id"].as_str() == Some(model) || row["label"].as_str() == Some(model)
            || row["label"].as_str().is_some_and(|label| label.replace(['-', ' '], "").eq_ignore_ascii_case(&model.replace(['-', ' '], ""))))
    }) {
        return Err("ChatGPT 当前账户没有这个模型，请刷新模型列表".into());
    }
    Ok(())
}

fn with_preferred_model(mut catalog: Value, model: &str) -> Value {
    catalog["model"] = json!(model);
    let label = catalog["models"].as_array().and_then(|rows| rows.iter().find(|row| row["id"].as_str() == Some(model)))
        .and_then(|row| row["label"].as_str()).unwrap_or(model).to_owned();
    catalog["modelLabel"] = json!(label);
    catalog["effort"] = json!("");
    catalog["effortLabel"] = json!("");
    catalog["note"] = json!("所选模型在下一次发送时应用到对应线程");
    catalog
}

pub fn model_snapshot(store: &Store, session_id: &str) -> Result<Value, String> {
    let (model, effort, tier) = preferred_settings(store, session_id);
    let pending = has_unapplied_model_options(store, session_id);
    let catalog = match catalog_models() {
        Ok(catalog) => catalog,
        Err(error) if !model.is_empty() => {
            // A saved preference is independent of whether the official window
            // currently has a composer. Keep it visible even after restarting.
            let mut saved = with_preferred_model(json!({"ok":true,"engine":"chatgpt","models":[]}), &model);
            apply_option_snapshot(&mut saved, &effort, &tier);
            store.read(|data| {
                if let Some(session) = data.sessions.sessions.iter().find(|session| session.id == session_id) {
                    // A historical tier label may contain the same stale 2x
                    // claim as the old catalog. Only live controls confirm speed.
                    for (target, source) in [("modelLabel", "preferredModelLabel"), ("effortLabel", "preferredEffortLabel")] {
                        if let Some(label) = session.extra.get(source) { saved[target] = label.clone(); }
                    }
                }
            });
            saved["note"] = json!(format!("已显示保存的设置。{error}"));
            saved["catalogError"] = json!(error);
            saved["source"] = json!("saved");
            saved["sourceRevision"] = json!(2);
            saved["applied"] = json!(false);
            saved["pending"] = json!(pending);
            return Ok(saved);
        }
        Err(error) => return recorded_model_snapshot(store, session_id,
            json!({"ok":true,"engine":"chatgpt","models":[],"catalogError":error})).ok_or(error),
    };
    Ok(session_model_snapshot(store, session_id, catalog))
}

fn session_model_snapshot(store: &Store, session_id: &str, mut catalog: Value) -> Value {
    let (model, effort, tier) = preferred_settings(store, session_id);
    let pending = has_unapplied_model_options(store, session_id);
    let draft = store.read(|data| data.sessions.sessions.iter().find(|session| session.id == session_id)
        .is_some_and(|session| session.extra.get("draft").and_then(Value::as_bool) == Some(true)));
    if draft && !pending && model.is_empty() && effort.is_empty() && tier.is_empty() {
        // New chats use the client's current picker. Keep its real model and
        // options visible without saving a preference or claiming thread apply.
        catalog["applied"] = json!(false);
        catalog["pending"] = json!(false);
        if catalog["source"] == "desktop" && catalog["cached"] != true {
            catalog["note"] = json!("已读取客户端当前模型、推理强度和速度；首次发送时确认");
        }
        return catalog;
    }
    let actual = if catalog["source"] == "desktop" && catalog_matches_thread(&catalog, &page_thread_of(store, session_id)) {
        Some(catalog.clone())
    } else { None };
    if !pending {
        if let Some(mut actual) = actual.clone() {
            actual["applied"] = json!(true);
            actual["pending"] = json!(false);
            return actual;
        }
        if model.is_empty() {
            if let Some(recorded) = recorded_model_snapshot(store, session_id, catalog.clone()) {
                return recorded;
            }
            if catalog["source"] == "native" {
                return catalog;
            }
        }
    }
    // Migrate old display-label preferences to the client's stable model slug.
    let id = catalog["models"].as_array().and_then(|rows| rows.iter().find(|row|
        row["id"].as_str() == Some(&model) || row["label"].as_str() == Some(&model)
        || row["label"].as_str().is_some_and(|label| label.replace(['-', ' '], "").eq_ignore_ascii_case(&model.replace(['-', ' '], "")))))
        .and_then(|row| row["id"].as_str()).unwrap_or(&model).to_owned();
    catalog = with_preferred_model(catalog, &id);
    apply_option_snapshot(&mut catalog, &effort, &tier);
    catalog["source"] = json!("saved");
    catalog["applied"] = json!(false);
    catalog["pending"] = json!(pending);
    catalog["note"] = json!(if pending { "设置已保存，尚未应用到客户端；将在下一次发送时应用到对应线程" }
        else { "显示此线程保存的设置；在客户端打开对应聊天后可读取当前设置" });
    if let Some(actual) = actual { catalog["actual"] = actual; }
    catalog
}

// An MCP-created chat may never have saved a picker preference in Linger.
// Its exact bound rollout records the settings used by its latest turn even
// when another chat owns the desktop composer. Never borrow that composer's
// model, effort or speed, and never persist display evidence as a preference.
fn recorded_model_snapshot(store: &Store, session_id: &str, catalog: Value) -> Option<Value> {
    let path = super::chatgpt_workspaces::rollout_path(store, session_id)?;
    let settings = read_recorded_model_options(&path, &page_thread_of(store, session_id))?;
    Some(with_recorded_model_options(catalog, &settings))
}

fn read_recorded_model_options(path: &Path, thread: &str) -> Option<Value> {
    struct Cached {
        len: u64,
        modified: Option<std::time::SystemTime>,
        used: Instant,
        settings: Option<Value>,
    }
    type Key = (PathBuf, String);
    static CACHE: OnceLock<Mutex<std::collections::HashMap<Key, Cached>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let mut file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    let len = metadata.len();
    let modified = metadata.modified().ok();
    let key = (path.to_owned(), thread.to_owned());
    if let Ok(mut entries) = cache.lock() {
        if let Some(entry) = entries.get_mut(&key) {
            if modified.is_some() && entry.len == len && entry.modified == modified {
                entry.used = Instant::now();
                return entry.settings.clone();
            }
        }
    }
    let settings = scan_recorded_model_options(&mut file, len, thread).ok()?;
    if let Ok(mut entries) = cache.lock() {
        if entries.len() >= 32 && !entries.contains_key(&key) {
            if let Some(oldest) = entries.iter().min_by_key(|(_, entry)| entry.used).map(|(key, _)| key.clone()) {
                entries.remove(&oldest);
            }
        }
        entries.insert(key, Cached { len, modified, used: Instant::now(), settings: settings.clone() });
    }
    settings
}

fn scan_recorded_model_options(file: &mut std::fs::File, mut end: u64, thread: &str) -> std::io::Result<Option<Value>> {
    // Long replies/images can put the only turn_context more than 4 MiB back.
    // Walk the whole log in 64 KiB blocks, keeping at most one 4 MiB record.
    // Oversized tool/image records are skipped without accumulating their body.
    const MAX_RECORD: usize = 4 * 1024 * 1024;
    let mut block = [0u8; 64 * 1024];
    let mut reversed = Vec::new();
    let mut complete = false;
    let mut oversized = false;
    let mut latest: Option<Value> = None;
    while end > 0 {
        let start = end.saturating_sub(block.len() as u64);
        let size = (end - start) as usize;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut block[..size])?;
        for byte in block[..size].iter().rev() {
            if *byte == b'\n' {
                if complete && !oversized {
                    reversed.reverse();
                    if let std::ops::ControlFlow::Break(value) = scan_recorded_model_line(&reversed, thread, &mut latest) {
                        return Ok(value);
                    }
                }
                // The first newline discards any incomplete trailing record.
                complete = true;
                oversized = false;
                reversed.clear();
            } else if complete && !oversized {
                if reversed.len() < MAX_RECORD { reversed.push(*byte); }
                else { reversed.clear(); oversized = true; }
            }
        }
        end = start;
    }
    if complete && !oversized {
        reversed.reverse();
        if let std::ops::ControlFlow::Break(value) = scan_recorded_model_line(&reversed, thread, &mut latest) {
            return Ok(value);
        }
    }
    Ok(latest)
}

fn scan_recorded_model_line(line: &[u8], thread: &str, latest: &mut Option<Value>) -> std::ops::ControlFlow<Option<Value>> {
    use std::ops::ControlFlow::{Break, Continue};
    let Ok(record) = serde_json::from_slice::<Value>(line) else { return Continue(()); };
    let payload = &record["payload"];
    let applied = record["type"] == "event_msg" && payload["type"] == "thread_settings_applied"
        && !thread.is_empty() && payload["thread_id"].as_str() == Some(thread);
    let payload = if applied { &payload["thread_settings"] }
        else if record["type"] == "turn_context" { payload }
        else { return Continue(()); };
    let Some(model) = payload["model"].as_str().filter(|model| !model.trim().is_empty()) else { return Break(None); };
    let tier = match payload.get("service_tier") {
        Some(Value::Null) => "standard",
        Some(value) => match value.as_str().unwrap_or("") { "default" => "standard", tier => tier },
        None => "",
    };
    let settings = json!({"model":model,
        "effort":payload["effort"].as_str().or_else(|| payload["reasoning_effort"].as_str()).unwrap_or(""),
        "serviceTier":tier});
    if let Some(mut current) = latest.take() {
        // Only an applied setting for this exact thread can fill a missing
        // speed. A model change or older explicit turn speed is a barrier.
        if applied || settings["model"] != current["model"] || payload.get("service_tier").is_some() {
            if applied && settings["model"] == current["model"] {
                current["serviceTier"] = settings["serviceTier"].clone();
            }
            return Break(Some(current));
        }
        *latest = Some(current);
    } else if applied || payload.get("service_tier").is_some() {
        return Break(Some(settings));
    } else {
        *latest = Some(settings);
    }
    Continue(())
}

fn with_recorded_model_options(catalog: Value, settings: &Value) -> Value {
    let mut shown = with_preferred_model(catalog, settings["model"].as_str().unwrap_or(""));
    apply_option_snapshot(&mut shown, settings["effort"].as_str().unwrap_or(""),
        settings["serviceTier"].as_str().unwrap_or(""));
    // Capabilities may come from another live picker or from its cache. They
    // supply labels only; neither its identity nor disabled flags apply here.
    for key in ["threadId", "localThreadId", "cached", "modelSelectionDisabled", "actual"] {
        shown.as_object_mut().unwrap().remove(key);
    }
    shown["source"] = json!("recorded");
    shown["sourceRevision"] = json!(3);
    shown["applied"] = json!(false);
    shown["pending"] = json!(false);
    shown["note"] = json!("显示此线程最近记录的模型设置；打开对应客户端聊天后可确认当前设置");
    shown
}

fn catalog_matches_thread(catalog: &Value, thread: &str) -> bool {
    let normalize = |id: &str| id.strip_prefix("local:client-new-thread:")
        .or_else(|| id.strip_prefix("local:")).unwrap_or(id).to_owned();
    !thread.is_empty() && ["threadId", "localThreadId"].iter().any(|key|
        catalog[*key].as_str().is_some_and(|id| !id.is_empty() && normalize(id) == normalize(thread)))
}

fn describe_live_options(catalog: &mut Value) {
    let model = catalog["model"].as_str().unwrap_or("").to_owned();
    let effort = catalog["effort"].as_str().unwrap_or("").to_owned();
    let tier = catalog["serviceTier"].as_str().unwrap_or("").to_owned();
    *catalog = with_preferred_model(catalog.take(), &model);
    apply_option_snapshot(catalog, &effort, &tier);
    catalog["applied"] = json!(true);
    catalog["pending"] = json!(false);
    catalog["note"] = json!("已读取客户端当前模型、推理强度和速度");
}

fn preferred_settings(store: &Store, session_id: &str) -> (String, String, String) {
    store.read(|data| {
        let session = data.sessions.sessions.iter().find(|session| session.id == session_id);
        let read = |key| session.and_then(|session| session.extra.get(key))
            .and_then(Value::as_str).unwrap_or("").to_owned();
        (read("preferredModel"), read("preferredEffort"), read("preferredServiceTier"))
    })
}

fn save_pending_model_options(session: &mut crate::store::Session, model: &str, effort: &str, tier: &str) {
    if [("preferredModel", model), ("preferredEffort", effort), ("preferredServiceTier", tier)].iter()
        .any(|(key, value)| session.extra.get(*key).and_then(Value::as_str).unwrap_or("") != *value)
    {
        session.extra.insert("chatgptPendingModelOptions".into(), json!(true));
        session.extra.remove("chatgptPendingModelTurnRestart");
    }
}

pub(crate) fn has_pending_model_options(store: &Store, session_id: &str) -> bool {
    store.read(|data| data.sessions.sessions.iter().find(|session| session.id == session_id)
        .is_some_and(|session| ["chatgptPendingModelOptions", "chatgptPendingModelTurnRestart"].iter()
            .any(|key| session.extra.get(*key).and_then(Value::as_bool) == Some(true))))
}

fn has_unapplied_model_options(store: &Store, session_id: &str) -> bool {
    store.read(|data| data.sessions.sessions.iter().find(|session| session.id == session_id)
        .is_some_and(|session| session.extra.get("chatgptPendingModelOptions").and_then(Value::as_bool) == Some(true)))
}

fn acknowledge_model_options(session: &mut crate::store::Session, model: &str, effort: &str, tier: &str) {
    if [("preferredModel", model), ("preferredEffort", effort), ("preferredServiceTier", tier)].iter()
        .all(|(key, value)| session.extra.get(*key).and_then(Value::as_str).unwrap_or("") == *value)
    {
        session.extra.remove("chatgptPendingModelOptions");
        session.extra.remove("chatgptPendingModelTurnRestart");
    }
}

fn model_options_for_send(store: &Store, session_id: &str, draft: bool) -> (bool, (String, String, String)) {
    store.read(|data| {
        let session = data.sessions.sessions.iter().find(|session| session.id == session_id);
        let read = |key| session.and_then(|session| session.extra.get(key))
            .and_then(Value::as_str).unwrap_or("").to_owned();
        let reapply = draft || session.is_some_and(|session| has_option_flag(session, "chatgptPendingModelOptions"));
        (reapply, (read("preferredModel"), read("preferredEffort"), read("preferredServiceTier")))
    })
}

fn acknowledge_model_turn_restart(session: &mut crate::store::Session, model: &str, effort: &str, tier: &str) {
    // A settings request may have been saved while the send owned the window.
    // Retire only the restart we captured, never a newer unapplied selection.
    if !has_option_flag(session, "chatgptPendingModelOptions")
        && [("preferredModel", model), ("preferredEffort", effort), ("preferredServiceTier", tier)].iter()
            .all(|(key, value)| session.extra.get(*key).and_then(Value::as_str).unwrap_or("") == *value)
    {
        session.extra.remove("chatgptPendingModelTurnRestart");
    }
}

fn apply_option_snapshot(catalog: &mut Value, effort: &str, tier: &str) {
    let row = catalog["models"].as_array().and_then(|rows| rows.iter().find(|row| row["id"] == catalog["model"])).cloned().unwrap_or(Value::Null);
    let label = row["efforts"].as_array().and_then(|rows| rows.iter().find(|row| row["id"].as_str() == Some(effort)))
        .and_then(|row| row["label"].as_str()).unwrap_or(effort);
    catalog["effort"] = json!(effort);
    catalog["effortLabel"] = json!(label);
    catalog["serviceTier"] = json!(tier);
    catalog["serviceTierLabel"] = row["params"].as_array().and_then(|defs| defs.iter().find(|def| def["id"] == "serviceTier"))
        .and_then(|def| def["values"].as_array()).and_then(|values| values.iter().find(|value| value["value"] == tier))
        .and_then(|value| value["label"].as_str()).map(|label| json!(label)).unwrap_or_else(|| json!(match tier {
            "standard" | "default" => "标准速度",
            "priority" => "Fast",
            "" if catalog["model"].as_str().is_some_and(|model| !model.is_empty() && model != "default") => "速度未确认",
            tier => tier,
        }));
    catalog["params"] = if tier.is_empty() { json!([]) } else { json!([{ "id": "serviceTier", "value": tier }]) };
    catalog["note"] = json!("模型、推理强度和速度在下一次发送时应用到对应线程；快速模式会增加用量");
}

fn validate_options(catalog: &Value, model: &str, effort: &str, tier: &str) -> Result<(), String> {
    validate_model(catalog, model)?;
    let row = catalog["models"].as_array().and_then(|rows| rows.iter().find(|row| row["id"].as_str() == Some(model)));
    if !effort.is_empty() && !row.and_then(|row| row["efforts"].as_array()).is_some_and(|rows| rows.iter().any(|row| row["id"].as_str() == Some(effort))) {
        return Err("此 ChatGPT 模型不支持所选推理强度，请刷新模型列表".into());
    }
    if !tier.is_empty() && !row.and_then(|row| row["params"].as_array()).is_some_and(|defs| defs.iter().any(|def|
        def["id"] == "serviceTier" && def["values"].as_array().is_some_and(|rows| rows.iter().any(|row| row["value"].as_str() == Some(tier))))) {
        return Err("此 ChatGPT 模型不支持所选速度，请刷新模型列表".into());
    }
    Ok(())
}

fn resolved_options(catalog: &Value, model: &str, effort: &str, tier: &str) -> (String, String, String) {
    let row = catalog["models"].as_array().and_then(|rows| rows.iter().find(|row|
        row["id"].as_str() == Some(model) || row["label"].as_str() == Some(model)
        || row["label"].as_str().is_some_and(|label| label.replace(['-', ' '], "").eq_ignore_ascii_case(&model.replace(['-', ' '], "")))));
    let id = row.and_then(|row| row["id"].as_str()).unwrap_or(model);
    let default_effort = row.and_then(|row| row["efforts"].as_array())
        .and_then(|rows| rows.iter().find(|row| row["default"] == true).or_else(|| rows.first()))
        .and_then(|row| row["id"].as_str()).unwrap_or("");
    let default_tier = row.and_then(|row| row["params"].as_array())
        .and_then(|defs| defs.iter().find(|def| def["id"] == "serviceTier"))
        .and_then(|def| def["values"].as_array()).and_then(|rows| rows.first())
        .and_then(|row| row["value"].as_str()).unwrap_or("");
    (id.to_owned(), if effort.is_empty() { default_effort } else { effort }.to_owned(),
        if tier.is_empty() { default_tier } else { tier }.to_owned())
}

pub fn set_model_options(store: &Store, session_id: &str, model: &str, effort: &str, params: Option<&Value>) -> Result<Value, String> {
    set_model_options_using(store, session_id, model, effort, params, catalog_models, apply_model_options_to_thread)
}

pub fn save_model_options(store: &Store, session_id: &str, model: &str, effort: &str, params: Option<&Value>) -> Result<Value, String> {
    // An offline session has no live composer to confirm. Persist intent now;
    // submit() applies and verifies it before sending the next user message.
    let cached = cached_catalog(MODEL_CATALOG.lock().unwrap().as_ref(), Duration::from_secs(10 * 60));
    set_model_options_using(store, session_id, model, effort, params,
        || match cached { Some(value) => Ok(value), None => catalog_models() },
        |_, _, _, _, _| Err("session-offline".into()))
}

fn set_model_options_using(
    store: &Store, session_id: &str, model: &str, effort: &str, params: Option<&Value>,
    read_catalog: impl FnOnce() -> Result<Value, String>,
    apply: impl FnOnce(&str, &str, &str, &str, &str) -> Result<Value, String>,
) -> Result<Value, String> {
    if !store.read(|data| data.sessions.sessions.iter().any(|session| session.id == session_id)) {
        return Err(format!("session not found: {session_id}"));
    }
    let catalog = read_catalog()?;
    let tier = params.and_then(Value::as_array).and_then(|rows| rows.iter().find(|row| row["id"] == "serviceTier"))
        .and_then(|row| row["value"].as_str()).unwrap_or("");
    let (model, effort, tier) = resolved_options(&catalog, model, effort, tier);
    validate_options(&catalog, &model, &effort, &tier)?;
    let actual_matches = catalog["source"] == "desktop" && catalog_matches_thread(&catalog, &page_thread_of(store, session_id))
        && (model.is_empty() || catalog["model"] == model)
        && (effort.is_empty() || catalog["effort"] == effort)
        && (tier.is_empty() || catalog["serviceTier"] == tier);
    let mut result = with_preferred_model(catalog.clone(), &model);
    apply_option_snapshot(&mut result, &effort, &tier);
    let tier_label = result["models"].as_array().and_then(|rows| rows.iter().find(|row| row["id"] == model))
        .and_then(|row| row["params"].as_array()).and_then(|defs| defs.iter().find(|def| def["id"] == "serviceTier"))
        .and_then(|def| def["values"].as_array()).and_then(|values| values.iter().find(|value| value["value"] == tier))
        .and_then(|value| value["label"].as_str()).unwrap_or(&tier).to_owned();
    store.mutate_sessions(|sessions| {
        if let Some(session) = sessions.sessions.iter_mut().find(|session| session.id == session_id) {
            save_pending_model_options(session, &model, &effort, &tier);
            if !actual_matches {
                // A desktop edit may have changed a formerly applied saved
                // choice. Re-selecting it still needs verified application.
                session.extra.insert("chatgptPendingModelOptions".into(), json!(true));
            }
            session.extra.insert("preferredModel".into(), json!(model));
            session.extra.insert("preferredEffort".into(), json!(effort));
            session.extra.insert("preferredServiceTier".into(), json!(tier));
            session.extra.insert("preferredModelLabel".into(), result["modelLabel"].clone());
            session.extra.insert("preferredEffortLabel".into(), result["effortLabel"].clone());
            session.extra.insert("preferredServiceTierLabel".into(), json!(tier_label));
        }
    })?;
    let thread = page_thread_of(store, session_id);
    // Even an apparent no-op must be reread under the same window claim as
    // writes; another settings request may have changed the initial catalog.
    let applied = apply(session_id, &thread, &model, &effort, &tier);
    match applied {
        Ok(mut actual) => {
            describe_live_options(&mut actual);
            let confirmed = store.mutate_sessions(|sessions| {
                let Some(session) = sessions.sessions.iter_mut().find(|session| session.id == session_id) else { return false; };
                if [("preferredModel", &model), ("preferredEffort", &effort), ("preferredServiceTier", &tier)].iter()
                    .any(|(key, value)| session.extra.get(*key).and_then(Value::as_str).unwrap_or("") != value.as_str())
                { return false; }
                // The composer is applied, but resuming an old MCP tool wait
                // would still use that old turn's model. Keep a separate marker.
                if has_option_flag(session, "chatgptPendingModelOptions") {
                    session.extra.insert("chatgptPendingModelTurnRestart".into(), json!(true));
                }
                session.extra.remove("chatgptPendingModelOptions");
                session.extra.insert("preferredModelLabel".into(), actual["modelLabel"].clone());
                session.extra.insert("preferredEffortLabel".into(), actual["effortLabel"].clone());
                session.extra.insert("preferredServiceTierLabel".into(), actual["serviceTierLabel"].clone());
                true
            })?;
            if confirmed {
                actual["note"] = json!("已应用到客户端并确认当前模型、推理强度和速度");
                result = actual;
            } else {
                result["applied"] = json!(false);
                result["pending"] = json!(true);
                result["source"] = json!("saved");
                result["actual"] = actual;
                result["note"] = json!("已有更新的设置请求，当前请求未标记为已应用");
            }
        }
        Err(reason) => {
            store.mutate_sessions(|sessions| {
                if let Some(session) = sessions.sessions.iter_mut().find(|session| session.id == session_id) {
                    if [("preferredModel", &model), ("preferredEffort", &effort), ("preferredServiceTier", &tier)].iter()
                        .all(|(key, value)| session.extra.get(*key).and_then(Value::as_str).unwrap_or("") == value.as_str())
                    { session.extra.insert("chatgptPendingModelOptions".into(), json!(true)); }
                }
            })?;
            result["applied"] = json!(false);
            result["pending"] = json!(true);
            result["source"] = json!("saved");
            result["pendingReason"] = json!(reason);
            result["note"] = json!(match reason.as_str() {
                "thread-busy" | "window-busy" => "设置已保存；客户端正在处理回复，下一次发送时应用到对应线程",
                "composer-not-empty" => "设置已保存；客户端有未发送草稿，下一次发送时应用到对应线程",
                "no-thread" => "设置已保存；此聊天尚未绑定可确认的客户端线程，首次发送时应用",
                "session-offline" => "设置已保存；会话当前离线，下次发送时应用并验证",
                _ => "设置已保存，尚未得到客户端确认；下一次发送时会重新应用并验证",
            });
        }
    }
    crate::bridge::request_state_push();
    Ok(result)
}

fn has_option_flag(session: &crate::store::Session, key: &str) -> bool {
    session.extra.get(key).and_then(Value::as_bool) == Some(true)
}

fn apply_model_options_to_thread(session_id: &str, thread: &str, model: &str, effort: &str, tier: &str) -> Result<Value, String> {
    if thread.is_empty() { return Err("no-thread".into()); }
    let port = cdp_port();
    if transport_blocked() { return Err("desktop-unavailable".into()); }
    // Saving a preference only changes Linger's session. Claim the shared
    // desktop only when applying it to a bound thread; a busy desktop must
    // leave the saved choice pending instead of rejecting a project draft.
    let _team_window = crate::dev_teams::window_lease::ordinary(port)?;
    let token = try_claim_window(session_id).ok_or("window-busy")?;
    let result = (|| {
        let mut transport = SendTransport { port, session: None };
        let current = transport.evaluate(&format!(
            "(async () => {{ const ui = {DESKTOP_UI}; return await ui.models({{ readOnly: true }}); }})()"
        ))?;
        // Confirming an unchanged setting is read-only even when the client is
        // busy or contains a draft. All actual mutations must wait until idle.
        // Ultra must run the native selection even when the effort matches:
        // the client may still need to confirm the Full access combination.
        if effort != "ultra" && model_options_match(&current, thread, model, effort, tier) { return Ok(current); }
        if is_generating(session_id) {
            return Err("thread-busy".to_string());
        }
        // Advance picker waits from CDP polls even when Chromium throttles the
        // background window. Reuse this operation's connection for all stages.
        let expression = format!(
            "(async (control) => {{ const ui = {DESKTOP_UI}; ui.setScheduler(control); return await ui.applyModelOptions({{ threadId: {}, model: {}, effort: {}, serviceTier: {} }}); }})",
            js_string(thread), js_string(model), js_string(effort), js_string(tier),
        );
        static MODEL_REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let key = format!("model-{}-{}", std::process::id(), MODEL_REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let value = send_with_receipt(&key, &expression, |expression| transport.evaluate(expression), Duration::from_secs(15))?;
        if value["reason"] == "send-expired" { return Err("model-change-expired".into()); }
        Ok(value)
    })();
    release_window_token(token);
    let value = result?;
    if value["ok"] != true { return Err(value["reason"].as_str().unwrap_or("model-options-not-applied").to_owned()); }
    if !model_options_match(&value, thread, model, effort, tier) {
        return Err("model-options-not-applied".into());
    }
    Ok(value)
}

fn model_options_match(value: &Value, thread: &str, model: &str, effort: &str, tier: &str) -> bool {
    value["ok"] == true && catalog_matches_thread(value, thread)
        && (model.is_empty() || value["model"] == model)
        && (effort.is_empty() || value["effort"] == effort)
        && (tier.is_empty() || value["serviceTier"] == tier)
}

pub fn create_session_with_options(store: &Store, cwd: &str, model: &str, effort: &str, params: Option<&Value>) -> Result<Value, String> {
    if cwd.trim().is_empty() { return Err("缺少工作区路径".into()); }
    let tier = params.and_then(Value::as_array).and_then(|rows| rows.iter().find(|row| row["id"] == "serviceTier"))
        .and_then(|row| row["value"].as_str()).unwrap_or("");
    // Reject an unavailable selection before creating a draft.
    let (model, effort, tier) = if !model.is_empty() || !effort.is_empty() || !tier.is_empty() {
        // Validate recent capabilities without another live picker read.
        // Sending still confirms/applies these options in the real UI.
        let cached = cached_catalog(MODEL_CATALOG.lock().unwrap().as_ref(), Duration::from_secs(10 * 60));
        let catalog = match cached { Some(value) => value, None => catalog_models()? };
        let choice = resolved_options(&catalog, model, effort, tier);
        validate_options(&catalog, &choice.0, &choice.1, &choice.2)?;
        choice
    } else { (String::new(), String::new(), String::new()) };
    let mut created = create_session_configured(store, cwd, (&model, &effort, &tier))?;
    created["model"] = json!(model);
    created["effort"] = json!(effort);
    created["serviceTier"] = json!(tier);
    Ok(created)
}

pub fn list_threads() -> Result<Vec<DesktopThread>, String> {
    if transport_blocked() {
        return Err("ChatGPT 传输已关闭".into());
    }
    let port = ensure_debug_port()?;
    let value = eval_page(port, list_expression())?;
    Ok(threads_from_page(&value))
}

#[cfg(test)]
fn seed_session(
    store: &Store,
    linger_id: &str,
    cwd: &str,
    title: &str,
    page_thread: &str,
    draft: bool,
) -> Result<(), String> {
    seed_session_configured(store, linger_id, cwd, title, page_thread, draft, ("", "", ""), DraftTransport::Desktop)
}

pub(super) enum DraftTransport {
    Desktop,
    Silent(Option<Value>),
    SilentWorkflowReview(Option<Value>),
}

pub(super) fn seed_session_configured(
    store: &Store, linger_id: &str, cwd: &str, title: &str, page_thread: &str,
    draft: bool, options: (&str, &str, &str), transport: DraftTransport,
) -> Result<(), String> {
    let workspace = crate::commands::workspace::claim_from_grok_cli_cwd(cwd);
    let title = if title.trim().is_empty() {
        Path::new(cwd)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("ChatGPT")
    } else {
        title.trim()
    };
    store.mutate_sessions(|sessions| {
        // Publish a fully grouped/configured draft and rewrite history once.
        if !sessions.sessions.iter().any(|s| s.id == linger_id)
            && !sessions.deleted_sessions.iter().any(|s| s.session.id == linger_id) {
            let mut row: crate::store::Session = serde_json::from_value(json!({
                "id": linger_id, "title": title, "messages": []
            })).expect("ChatGPT draft");
            if let DraftTransport::Silent(Some(binding)) | DraftTransport::SilentWorkflowReview(Some(binding)) = &transport {
                row.extra.insert(super::chatgpt_native::ACCOUNT_BINDING.into(), binding.clone());
            }
            if crate::workflows::runtime::creating_step_session() {
                row.extra.insert("workflowStepSeed".into(), Value::Bool(true));
            } else {
                sessions.active_session_id = Some(linger_id.to_owned());
            }
            sessions.sessions.push(row);
        }
        if let Some(session) = sessions.sessions.iter_mut().find(|item| item.id == linger_id) {
            if let crate::commands::workspace::WorkspaceClaim::Authoritative(path) = workspace {
                session.workspace = Some(path);
                session.workspace_source = Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into());
            }
            if session.title_provisional || session.title == linger_id || session.messages.is_empty() {
                session.title = title.to_owned();
                session.title_provisional = true;
            }
            session.extra.insert("platform".into(), json!(CHATGPT_PLATFORM));
            session.extra.insert("pageThreadId".into(), json!(page_thread));
            session.extra.insert("draft".into(), json!(draft));
            session.extra.insert("preferredMode".into(), json!(""));
            session.extra.insert("preferredModel".into(), json!(options.0));
            session.extra.insert("preferredEffort".into(), json!(options.1));
            session.extra.insert("preferredServiceTier".into(), json!(options.2));
            if matches!(transport, DraftTransport::Silent(_) | DraftTransport::SilentWorkflowReview(_)) {
                session.extra.insert("chatgptTransport".into(), json!("silent"));
                session.extra.insert("chatgptNativeState".into(), json!("idle"));
                if matches!(transport, DraftTransport::SilentWorkflowReview(_)) {
                    session.extra.insert("chatgptWorkflowReview".into(), json!(true));
                }
            } else if !options.0.is_empty() {
                session.extra.insert("chatgptPendingModelOptions".into(), json!(true));
            }
        }
    })?;
    Ok(())
}

pub fn create_session(store: &Store, cwd: &str) -> Result<Value, String> {
    create_session_configured(store, cwd, ("", "", ""))
}

fn create_session_configured(store: &Store, cwd: &str, options: (&str, &str, &str)) -> Result<Value, String> {
    let cwd = cwd.trim();
    if cwd.is_empty() {
        return Err("缺少工作区路径".into());
    }
    // A project draft belongs to Linger until its first accepted send. Creating
    // it must not navigate the shared desktop window, claim a running reply's
    // composer, or require a debug port. submit() already creates and binds the
    // real thread with focus="new" once the window is available.
    let linger_id = draft_linger_id(std::process::id(), crate::store::now_ms());
    seed_session_configured(store, &linger_id, cwd, "", "", true, options, DraftTransport::Desktop)?;
    crate::bridge::request_state_push();
    Ok(json!({
        "ok": true,
        "sessionId": linger_id,
        "engine": "chatgpt",
        "threadId": "",
        "draft": true
    }))
}

pub fn submit(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
    origin: SendOrigin,
) -> Result<Value, String> {
    crate::session_autonomy_runtime::guard_send(session_id,crate::busy_auto::stamp_wanted())?;
    let started = Instant::now();
    crate::workflows::runtime::guard_send(session_id)?;
    if !crate::commands::session_is_chatgpt(store, session_id) {
        return Err("这条会话没有 ChatGPT 桌面线程，没有往窗口里打字".into());
    }
    super::chatgpt_lifecycle::guard_send(store, wait, session_id)?;
    let spoken = text;
    if super::chatgpt_decisions::has_pending(session_id) {
        return Err("请先处理当前决策".into());
    }
    let restart_wait = (!images.is_empty() || has_pending_model_options(store, session_id)) && !wait.pending_request_ids(session_id).is_empty();
    if !restart_wait && hold_send(is_generating(session_id), wait.grok_send_should_queue(session_id)) {
        eprintln!("[chatgpt] reply held for composer queue session={session_id}");
        return Ok(Value::Bool(false));
    }
    if transport_blocked() {
        return Err("ChatGPT 传输已关闭".into());
    }
    // 先连调试端口，再占窗；已有窗口不会被连接恢复结束，忙时文字留在待发队列。
    let port = match ensure_debug_port() {
        Ok(port) => port,
        Err(error) if error == WINDOW_BUSY => {
            eprintln!("[chatgpt] reply held for composer queue session={session_id} reason=window");
            return Ok(Value::Bool(false));
        }
        Err(error) => return Err(error),
    };
    let Some(token) = try_claim_window(session_id) else {
        eprintln!("[chatgpt] reply held for composer queue session={session_id} reason=window");
        return Ok(Value::Bool(false));
    };
    let outgoing_images = match native_images(&images) {
        Ok(images) => images,
        Err(error) => {
            release_window_token(token);
            return Err(error);
        }
    };
    let model_text = spoken.clone();
    let page_thread = page_thread_of(store, session_id);
    let draft = store.read(|data| data.sessions.sessions.iter().find(|session| session.id == session_id)
        .is_some_and(|session| session.extra.get("draft").and_then(Value::as_bool) == Some(true)));
    if page_thread.is_empty() && !draft {
        release_window_token(token);
        return Err("这条 ChatGPT 会话尚未绑定真实线程，请先在电脑打开对应聊天后重试".into());
    }
    let focus = if page_thread.is_empty() { "new" } else { "thread" };
    let cwd = if focus == "new" {
        let cwd = store.read(|data| data.sessions.sessions.iter().find(|session| session.id == session_id)
            .filter(|session| session.workspace_is_authoritative())
            .and_then(|session| session.workspace.clone()).unwrap_or_default());
        if cwd.trim().is_empty() {
            release_window_token(token);
            return Err("ChatGPT 新会话缺少明确的项目目录，本次内容未发送，草稿已保留".into());
        }
        cwd
    } else { String::new() };
    let thread_key = if page_thread.is_empty() {
        session_id
            .strip_prefix(CHATGPT_SESSION_PREFIX)
            .unwrap_or(session_id)
            .to_string()
    } else {
        page_thread
    };
    begin_reply_watch(session_id, token);
    // Carry the explicitly selected effort through preparation too, so an
    // existing Ultra permission dialog can be resolved before thread navigation.
    let (reapply_options, saved_options) = model_options_for_send(store, session_id, draft);
    if restart_wait {
        // A tool result continues the old model's turn. Confirm that the exact
        // desktop thread has stopped before retiring its wait and sending anew.
        let expression = format!(
            "(async (control) => {{ const ui = {DESKTOP_UI}; ui.setScheduler(control); return await ui.prepareModelChange({{ ...control, threadId: {}, effort: {} }}); }})",
            js_string(&thread_key), js_string(&saved_options.1),
        );
        let prepared = run_page_send(port, &format!("{}-{token}-prepare", std::process::id()), &expression)
            .and_then(|value| interpret_send_result(&value, origin));
        if let Err(error) = prepared {
            mark_generating(session_id, false);
            release_window_token(token);
            return Err(error);
        }
        wait.abort_session_waits(session_id);
    }
    // Once confirmed, the desktop picker is authoritative. A later desktop
    // edit must not be silently overwritten by an old saved preference.
    let (model, effort, tier) = if reapply_options { saved_options.clone() }
        else { (String::new(), String::new(), String::new()) };
    let first_send_at = crate::store::now_ms();
    let send_key = format!("{}-{token}-{first_send_at}", std::process::id());
    let expression = send_expression(&thread_key, &model_text, &outgoing_images, origin, focus, &model, &effort, &tier, &cwd);
    if let Err(error) = super::chatgpt_lifecycle::guard_send(store, wait, session_id) {
        mark_generating(session_id, false);
        release_window_token(token);
        return Err(error);
    }
    let value = match run_page_send(port, &send_key, &expression) {
        Ok(value) => value,
        Err(error) => {
            mark_generating(session_id, false);
            release_window_token(token);
            return Err(error);
        }
    };
    if value["ok"]==false && value["reason"]=="thread-busy" {
        // The desktop can start running after the local watch check. Do not
        // mark the outbox head as failed or append a phantom accepted bubble.
        mark_generating(session_id, false);
        release_window_token(token);
        return Ok(Value::Bool(false));
    }
    if let Err(error) = interpret_send_result(&value, origin) {
        mark_generating(session_id, false);
        release_window_token(token);
        return Err(error);
    }
    let accepted_at = Instant::now();
    let body = crate::wait::markdown_body_with_images(&spoken, &images);
    // Publish the bubble, first-send identity, picker acknowledgement, title and
    // exact thread binding together. This used to rewrite the entire history
    // up to five times per send while holding the store lock each time.
    let appended = store.op_append_message_with(session_id, "user".into(), body, true, |session| {
        if draft {
            session.extra.insert("chatgptFirstSend".into(), json!({
                "body": model_text, "at": first_send_at, "receiptKey": send_key
            }));
        }
        crate::store::apply_opening_title_from_send(session, &spoken);
        if reapply_options {
            acknowledge_model_options(session, &model, &effort, &tier);
        } else {
            acknowledge_model_turn_restart(session, &saved_options.0, &saved_options.1, &saved_options.2);
        }
        if let Some(bound) = value.get("threadId").and_then(Value::as_str) {
            stamp_page_thread(session, bound);
        }
    });
    if !matches!(appended, Ok(Some(_))) {
        stop_accepted_send(port, session_id, token);
        return match appended {
            Ok(_) => Err(format!("[delivery_unknown] 提问已发出，但本地会话已不存在：{session_id}")),
            Err(error) => Err(format!("[delivery_unknown] 提问已发出，但本地消息保存失败：{error}")),
        };
    }
    let _ = super::chatgpt_identity::reconcile(store, wait);
    wait.start_replying_from_user(session_id, session_id);
    crate::bridge::request_state_push();
    let wait_bg = wait.clone();
    let session_bg = session_id.to_string();
    let user_bg = model_text;
    if let Err(error) = std::thread::Builder::new()
        .name("linger-chatgpt-mirror".into())
        .spawn(move || watch_reply(wait_bg, session_bg, user_bg, token))
    {
        stop_accepted_send(port, session_id, token);
        wait.end_replying(session_id);
        return Err(format!("[delivery_unknown] 提问已发出，但回复监视器未能启动：{error}"));
    }
    // The page binding and user message are committed before another send can
    // navigate. watch_reply reads only its captured page and its own turn token.
    eprintln!("[chatgpt] send timing session={session_id} desktop_ms={} commit_ms={} total_ms={}",
        accepted_at.duration_since(started).as_millis(), accepted_at.elapsed().as_millis(), started.elapsed().as_millis());
    release_window_token(token);
    Ok(Value::Bool(true))
}

fn stop_accepted_send(port: u16, session_id: &str, token: u64) {
    let _ = eval_page(port, &stop_expression(session_id));
    mark_generating(session_id, false);
    release_window_token(token);
}

fn stored_thread(session: &crate::store::Session) -> Option<&str> {
    ["chatgptThreadId", "pageThreadId"].into_iter().find_map(|key| {
        session.extra.get(key).and_then(Value::as_str)
            .map(str::trim).filter(|id| !id.is_empty())
    })
}

fn page_thread_of(store: &Store, session_id: &str) -> String {
    let stored = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(stored_thread)
            .unwrap_or("")
            .trim()
            .to_string()
    });
    if !stored.is_empty() { return stored; }
    session_id.strip_prefix(CHATGPT_SESSION_PREFIX)
        .filter(|id| id.len() == 36 && is_uuid_at(id.as_bytes(), 0)).unwrap_or("").to_owned()
}

fn remember_page_thread(store: &Store, session_id: &str, page_thread: &str) {
    let page_thread = page_thread.trim();
    if page_thread.is_empty() {
        return;
    }
    let _ = store.mutate_sessions_if_dirty(|sessions| {
        if let Some(session) = sessions.sessions.iter_mut().find(|item| item.id == session_id) {
            return ((), stamp_page_thread(session, page_thread));
        }
        ((), false)
    });
}

fn stamp_page_thread(session: &mut crate::store::Session, page_thread: &str) -> bool {
    let page_thread = page_thread.trim();
    if page_thread.is_empty() { return false; }
    let confirmed = page_thread.strip_prefix("local:").unwrap_or(page_thread);
    if confirmed.len() == 36 && is_uuid_at(confirmed.as_bytes(), 0) {
        return super::chatgpt_identity::bind_confirmed_thread(session, confirmed).unwrap_or(false);
    }
    if session.extra.get("chatgptThreadId").and_then(Value::as_str).is_some_and(|id| !id.is_empty()) {
        return false;
    }
    let dirty = session.extra.get("pageThreadId").and_then(Value::as_str) != Some(page_thread)
        || session.extra.get("draft").and_then(Value::as_bool) != Some(false);
    session.extra.insert("pageThreadId".into(), json!(page_thread));
    session.extra.insert("draft".into(), json!(false));
    dirty
}

/// Resolve the client's local row key to its backend conversation without
/// switching chats. This also lets pre-existing phone-created drafts mirror.
pub(crate) fn resolve_thread_binding(store: &Store, session_id: &str) {
    if transport_blocked() || !port_open(cdp_port()) { return; }
    let thread = page_thread_of(store, session_id);
    let bound = store.read(|data| data.sessions.sessions.iter().find(|session| session.id == session_id)
        .is_some_and(|session| session.extra.get("chatgptThreadId").and_then(Value::as_str).is_some_and(|id| !id.is_empty())));
    if thread.is_empty() || bound { return; }
    let expression = format!("(() => {{ const ui = {DESKTOP_UI}; return ui.resolveThread({{threadId: {}}}); }})()", js_string(&thread));
    if let Ok(value) = eval_page(cdp_port(), &expression) {
        if value["ok"] == true {
            if let Some(id) = value["threadId"].as_str().filter(|id| id.len() == 36 && is_uuid_at(id.as_bytes(), 0)) {
                remember_page_thread(store, session_id, id);
            }
        }
    }
}

fn with_app_store<R>(f: impl FnOnce(&Store) -> R) -> Option<R> {
    let app = APP.get()?;
    let state = app.try_state::<Store>()?;
    Some(f(&state))
}

fn transport_thread_of(session_id: &str) -> String {
    with_app_store(|store| page_thread_of(store, session_id))
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| session_id.strip_prefix(CHATGPT_SESSION_PREFIX).unwrap_or(session_id).to_string())
}

fn watch_reply(wait: WaitState, session_id: String, user_text: String, token: u64) {
    let wf_dispatch=with_app_store(|store|crate::workflows::runtime::user_dispatch(store,&session_id)).flatten();
    let port = cdp_port();
    let mut thread_id = transport_thread_of(&session_id);
    let original_thread_id = thread_id.clone();
    let mut expression = reply_expression(&thread_id, &user_text, &original_thread_id);
    let mut deadline = Instant::now() + WATCH_LIMIT;
    let mut saw_stop = false;
    let mut quiet_ticks = 0;
    let mut reconnect_ticks = 0;
    let mut port_down_ticks = 0;
    let mut settled = String::new();
    let mut idle_candidate = String::new();
    let mut stopped_by_user = false;
    let mut workflow_unmatched_ticks = 0u32;
    let mut quota_failure = None;
    let mut idle_evidence = ReplyIdleEvidence::default();
    let mut repaired_idle = false;
    let mut explicit_pause = false;
    loop {
        if super::chatgpt_decisions::has_pending(&session_id) {
            deadline = Instant::now() + WATCH_LIMIT;
        }
        if !watch_token_is(&session_id, token) {
            return;
        }
        if !is_generating(&session_id) {
            stopped_by_user = true;
            break;
        }
        if Instant::now() >= deadline {
            // A suspended Linger process can resume after its old lease. Read
            // the exact thread once before treating elapsed time as lost work.
            if let Ok(snapshot) = eval_page(port, &expression) {
                if !watch_token_is(&session_id, token) { return; }
                if !is_generating(&session_id) {
                    stopped_by_user = true;
                    break;
                }
                deadline = refresh_reply_watch_deadline(deadline, &snapshot, Instant::now());
                if Instant::now() < deadline {
                    wait.note_running(&session_id, true, crate::store::now_ms());
                }
            }
            if Instant::now() >= deadline {
                if settled.is_empty() {
                    notice_from_app(&session_id, "这一轮没有读到 ChatGPT 的回复");
                }
                stopped_by_user = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(1000));
        if !watch_token_is(&session_id, token) {
            return;
        }
        if !is_generating(&session_id) {
            stopped_by_user = true;
            break;
        }
        // The first click may return before the sidebar has an identity. The
        // ingress echo can bind it later; follow that exact persisted binding.
        let bound = transport_thread_of(&session_id);
        if bound != thread_id {
            thread_id = bound;
            expression = reply_expression(&thread_id, &user_text, &original_thread_id);
        }
        let Ok(value) = eval_page(port, &expression) else {
            idle_evidence.observe(&Value::Null, false);
            if !watch_token_is(&session_id, token) {
                return;
            }
            if !port_open(port) {
                port_down_ticks += 1;
                if port_down_ticks >= 3 {
                    if !watch_token_is(&session_id, token) {
                        return;
                    }
                    notice_from_app(&session_id, "ChatGPT 调试端口已关闭，这一轮没有读到回复");
                    stopped_by_user = true;
                    break;
                }
            } else {
                port_down_ticks = 0;
            }
            continue;
        };
        port_down_ticks = 0;
        if !watch_token_is(&session_id, token) {
            return;
        }
        if !is_generating(&session_id) {
            stopped_by_user = true;
            break;
        }
        // Do not let old DOM text or chrome settle or end the newer user turn.
        if with_app_store(|store| store.read(|data| data.sessions.sessions.iter()
            .find(|session| session.id == session_id)
            .is_some_and(|session| reply_snapshot_replays_history(&session.messages, &value)))) == Some(true) {
            idle_evidence.observe(&Value::Null, false);
            idle_candidate.clear();
            quiet_ticks = 0;
            continue;
        }
        if wf_dispatch.is_some() && settled.is_empty() {
            quota_failure = workflow_quota_failure(&value, &thread_id);
            if quota_failure.is_some() { break; }
        }
        // Repair/reload discards captured DOM pages and the old Stop button.
        // Exact, sustained idle evidence must also settle a watcher that never
        // saw Stop, including when its background page is no longer mounted.
        if idle_evidence.observe(&value, wait.has_pending_for_session(&session_id)
            || super::chatgpt_decisions::has_pending(&session_id)) {
            repaired_idle = true;
            explicit_pause = value["stopped"] == true || matches!(value["threadState"].as_str(), Some("paused" | "interrupted"));
            stopped_by_user = true;
            break;
        }
        let Some(reply) = assistant_text_from_snapshot(&value) else {
            // A workflow cannot keep owning an unobservable desktop turn or
            // infer another visible chat's answer. Do not navigate away from
            // the user's selected conversation to repair this automatically.
            if wf_dispatch.is_some() && matches!(value["reason"].as_str(),Some("thread-not-active"|"turn-not-ready")) {
                workflow_unmatched_ticks += 1;
                if workflow_unmatched_ticks >= if value["reason"]=="thread-not-active"{5}else{20} {
                    notice_from_app(&session_id, "工作流无法继续定位原 ChatGPT 回合；请核对原客户端，未重新发送任务");
                    stopped_by_user = true;
                    break;
                }
            }
            continue;
        };
        workflow_unmatched_ticks = 0;
        if let Some(steps) = value.get("steps").and_then(Value::as_array) {
            ingest_page_steps(&session_id, steps);
        }
        let stop = value.get("stop").and_then(Value::as_bool).unwrap_or(false);
        let reconnecting = value
            .get("reconnecting")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let refreshed = refresh_reply_watch_deadline(deadline, &value, Instant::now());
        if refreshed > deadline {
            deadline = refreshed;
            wait.note_running(&session_id, true, crate::store::now_ms());
        }
        if stop || wait.has_pending_for_session(&session_id) || super::chatgpt_decisions::has_pending(&session_id) {
            saw_stop = true;
            quiet_ticks = 0;
            idle_candidate.clear();
            continue;
        }
        if reconnecting {
            idle_candidate.clear();
            quiet_ticks = 0;
            reconnect_ticks += 1;
            if reconnect_ticks >= 20 {
                notice_from_app(&session_id, "ChatGPT 桌面正在重连，这一轮没有读到回复");
                stopped_by_user = true;
                break;
            }
            continue;
        }
        if !reply.is_empty() && value["stopped"] != true {
            // The desktop can emit final-phase messages while it is still
            // working. Keep the DOM fallback in progress until it settles.
            quiet_ticks = if reply == idle_candidate { quiet_ticks + 1 } else { 1 };
            if reply != idle_candidate {
                idle_candidate = reply.to_owned();
            }
            if quiet_ticks >= 3 {
                let saved = with_app_store(|store| {
                    settle_reply_snapshot(store, &session_id, idle_candidate.clone(), &value, ||
                        watch_token_is(&session_id, token) && !wait.has_pending_for_session(&session_id))
                });
                if matches!(saved, Some(Ok(true))) {
                    settled = idle_candidate;
                    break;
                }
            }
            continue;
        }
        if !idle_candidate.is_empty() {
            idle_candidate.clear();
            quiet_ticks = 0;
        }
        if saw_stop {
            quiet_ticks += 1;
            if quiet_ticks >= 3 {
                if value.get("stopped").and_then(Value::as_bool) == Some(true) {
                    explicit_pause = true;
                    notice_from_app(&session_id, "这一轮已在 ChatGPT 窗口停止");
                }
                stopped_by_user = true;
                break;
            }
        }
    }
    if repaired_idle {
        if !retire_idle_reply_watch(&wait, &session_id, token) { return; }
        let _ = with_app_store(|store| super::chatgpt_resume::mark_paused(store, &session_id, "interrupted", explicit_pause));
        notice_from_app(&session_id, "ChatGPT 这一轮已暂停或结束，可以发送新消息继续");
    } else if !finish_reply_watch(&session_id, token) {
        return;
    }
    if !repaired_idle && stopped_by_user && explicit_pause {
        let _ = with_app_store(|store| super::chatgpt_resume::mark_paused(store, &session_id, "interrupted", true));
    }
    finish_open_steps(&session_id, stopped_by_user);
    wait.end_replying(&session_id);
    dispatch_queued_phone_replies();
    let kind = if stopped_by_user {
        crate::workflows::adapter::EvidenceKind::Disconnected
    } else if quota_failure.is_some() {
        crate::workflows::adapter::EvidenceKind::TransportFailed
    } else {
        crate::workflows::adapter::EvidenceKind::DesktopTurnSettled
    };
    crate::workflows::runtime::native_turn_with_failure(
        &session_id, wf_dispatch.as_deref(), kind, &settled, quota_failure,
    );
    crate::bridge::request_state_push();
}

fn steps_to_bubbles(steps: &[Value]) -> Vec<Value> {
    let created = crate::mirror::model::ms_to_iso_utc(crate::store::now_ms());
    let mut out = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let kind = step
            .get("kind")
            .or_else(|| step.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let title = step
            .get("title")
            .or_else(|| step.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if title.is_empty() && kind.is_empty() {
            continue;
        }
        let id = step.get("id").and_then(Value::as_str).unwrap_or("").trim();
        let bubble_id = if id.is_empty() {
            format!("chatgpt-step-{index}")
        } else {
            id.to_string()
        };
        if kind == "think" || kind == "thinking" {
            let mut bubble = json!({
                "bubbleId": bubble_id,
                "type": 2,
                "text": "",
                "thinking": title,
                "createdAt": created,
            });
            if let Some(ms) = positive_step_duration(step) {
                bubble["thinkingDurationMs"] = json!(ms);
            }
            out.push(bubble);
            continue;
        }
        let raw = step.get("status").and_then(Value::as_str).unwrap_or("");
        let status = match raw {
            "completed" | "done" | "ok" => "completed",
            "error" | "failed" => "error",
            "cancelled" | "canceled" => "cancelled",
            _ => "loading",
        };
        let name = if title.is_empty() { kind } else { title };
        out.push(json!({
            "bubbleId": bubble_id,
            "type": 2,
            "text": "",
            "thinking": "",
            "createdAt": created,
            "tool": { "name": name, "status": status, "arg": "", "preview": Value::Null },
        }));
    }
    out
}

fn positive_step_duration(step: &Value) -> Option<i64> {
    for key in ["thinkingDurationMs", "durationMs"] {
        if let Some(ms) = step.get(key).and_then(Value::as_i64) {
            if ms > 0 {
                return Some(ms);
            }
        }
    }
    None
}

fn finish_open_steps(session_id: &str, cancelled: bool) {
    let snapshot = {
        let mut guard = page_steps().lock().expect("chatgpt steps");
        let Some(bubbles) = guard.get_mut(session_id) else {
            return;
        };
        let mut changed = false;
        for bubble in bubbles.iter_mut() {
            let thinking = bubble.get("thinking").and_then(Value::as_str).unwrap_or("");
            if !thinking.is_empty() {
                let ms = bubble
                    .get("thinkingDurationMs")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if ms <= 0 {
                    bubble["thinkingDurationMs"] = json!(1);
                    changed = true;
                }
            }
            if let Some(tool) = bubble.get_mut("tool") {
                let status = tool.get("status").and_then(Value::as_str).unwrap_or("");
                if status == "loading" {
                    tool["status"] = json!(if cancelled { "cancelled" } else { "completed" });
                    changed = true;
                }
            }
        }
        if !changed {
            return;
        }
        bubbles.clone()
    };
    let Some(app) = APP.get() else {
        return;
    };
    let Some(mirror) = app.try_state::<std::sync::Arc<crate::mirror::MirrorRuntime>>() else {
        return;
    };
    mirror.ingest_stream(&json!({
        "composerId": session_id,
        "ts": crate::store::now_ms(),
        "bubbles": snapshot,
    }));
}

fn page_steps() -> &'static Mutex<std::collections::HashMap<String, Vec<Value>>> {
    static SLOT: OnceLock<Mutex<std::collections::HashMap<String, Vec<Value>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

pub(super) fn forget_page_steps(session_id: &str) {
    page_steps().lock().expect("chatgpt steps").remove(session_id);
}

fn ingest_page_steps(session_id: &str, steps: &[Value]) {
    let bubbles = steps_to_bubbles(steps);
    if bubbles.is_empty() {
        return;
    }
    let app = APP.get();
    {
        let mut cache = page_steps().lock().expect("chatgpt steps");
        if app.and_then(|app| app.try_state::<Store>())
            .is_some_and(|store| super::chatgpt_lifecycle::is_deleted(&store, session_id))
        {
            return;
        }
        cache.insert(session_id.to_string(), bubbles.clone());
    }
    let Some(app) = app else {
        return;
    };
    let Some(mirror) = app.try_state::<std::sync::Arc<crate::mirror::MirrorRuntime>>() else {
        return;
    };
    mirror.ingest_stream(&json!({
        "composerId": session_id,
        "ts": crate::store::now_ms(),
        "bubbles": bubbles,
    }));
}

pub fn replay_into(mirror: &crate::mirror::MirrorRuntime, session_id: &str) {
    let bubbles = page_steps()
        .lock()
        .expect("chatgpt steps")
        .get(session_id)
        .cloned()
        .unwrap_or_default();
    if bubbles.is_empty() {
        return;
    }
    mirror.ingest_stream(&json!({
        "composerId": session_id,
        "ts": crate::store::now_ms(),
        "bubbles": bubbles,
    }));
}

fn notice_from_app(session_id: &str, body: &str) {
    let _ = with_app_store(|store| {
        store.op_append_message(session_id, "assistant".into(), body.to_string(), true)
    });
}

fn session_wait_busy(wait: &WaitState, session_id: &str) -> bool {
    !wait.pending_request_ids(session_id).is_empty() || wait.is_replying(session_id)
        || wait.model_wait_pending(session_id) || wait.confirming_reply(session_id)
}

/// Newer desktop clients can serve the thread through the main renderer even
/// when the standalone owner socket is absent. Use the existing local host.
pub(super) fn stop_via_app_server(thread: &str) -> Result<Value, String> {
    const UNAVAILABLE: &str = "暂时连不上 ChatGPT 桌面客户端，请打开客户端后重试中断";
    const UNCONFIRMED: &str = "ChatGPT 尚未确认当前回合已停止，请稍后重试";
    let mut page = connect_main_page(cdp_port()).map_err(|_| UNAVAILABLE)?;
    page.set_io_timeout(Duration::from_secs(4));
    let mut invoke = |turn: Option<&str>| -> Result<Value, String> {
        let ui = include_str!("chatgpt_lifecycle_ui.js");
        let args = json!({ "stopThread": thread, "turnId": turn });
        let reply = page.eval(&format!("({ui})({args})")).map_err(|_| UNCONFIRMED)?;
        if reply["supported"] != true { return Err(UNAVAILABLE.into()); }
        Ok(reply)
    };
    let before = invoke(None)?;
    if before["state"] == "idle" {
        return Ok(json!({ "ok": true, "remoteConfirmed": true, "skipped": true }));
    }
    let turn = before["turnId"].as_str()
        .filter(|id| !id.is_empty() && before["state"] == "active").ok_or(UNCONFIRMED)?;
    if invoke(Some(turn))?["accepted"] != true { return Err(UNCONFIRMED.into()); }

    // Keep the same renderer and pinned turn. Only reads are retried, with a
    // host-side clock so a minimized window cannot delay the confirmation poll.
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let after = invoke(None)?;
        if let Some(latest) = after["turnId"].as_str() {
            if latest != turn { return Err("ChatGPT 已开始新的回合，已保留当前会话".into()); }
            if after["state"] == "idle" {
                return Ok(json!({ "ok": true, "remoteConfirmed": true, "turnId": turn }));
            }
        }
        if Instant::now() >= deadline { return Err(UNCONFIRMED.into()); }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn stop(wait: &WaitState, session_id: &str) -> Result<Value, String> {
    if let Some(result) = super::chatgpt_native::stop_if_owned(wait, session_id) { return result; }
    let result = stop_with_controls(wait, session_id,
        || {
            if transport_blocked() { return Err("ChatGPT 停止连接不可用，尚未确认停止".into()); }
            let app = APP.get().ok_or("ChatGPT 停止连接尚未初始化")?;
            let thread = page_thread_of(&app.state::<Store>(), session_id);
            super::chatgpt_native::stop_desktop_thread(&thread)
        })?;
    if result["skipped"] != true {
        let _ = with_app_store(|store| super::chatgpt_resume::mark_paused(store, session_id, "stopped", true));
    }
    Ok(result)
}

fn stop_with_controls(
    wait: &WaitState,
    session_id: &str,
    desktop_stop: impl FnOnce() -> Result<Value, String>,
) -> Result<Value, String> {
    let generating = is_generating(session_id);
    if !generating && !session_wait_busy(wait, session_id) {
        return Ok(json!({ "ok": true, "engine": "chatgpt", "skipped": true }));
    }
    // MCP waits are still active desktop turns. Interrupt the owner before
    // resolving the tool call; otherwise its cancellation wakes the model up.
    // Ingress-only turns also need stopping even when no DOM watcher exists.
    let value = desktop_stop()?;
    interpret_stop_result(&value)?;
    if value["remoteConfirmed"] != true {
        return Err("ChatGPT 尚未确认停止，保留当前会话状态".into());
    }
    observe_aborted_turn(wait, session_id);
    release_owned_window(session_id);
    crate::bridge::request_state_push();
    let mut result = json!({ "ok": true, "engine": "chatgpt", "remoteConfirmed": true });
    if value["skipped"] == true {
        result["skipped"] = json!(true);
        result["stopOutcome"] = json!("ended");
    }
    Ok(result)
}

/// 调试口已经开着时，接回原线程最后一条用户消息的回复，禁止重复发送。
/// 端口没开就返回，不去重启官方窗口。
pub fn resume_trailing_user_turn(store: &Store, wait: &WaitState) {
    if transport_blocked() || !port_open(cdp_port()) {
        return;
    }
    let pending = store.read(|data| {
        let mut turns = Vec::new();
        for session in &data.sessions.sessions {
            if !is_chatgpt_id(&session.id) && session.extra.get("platform").and_then(Value::as_str) != Some("chatgpt") {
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
            let Ok(text) = attach_image_note(&text, &images) else { continue; };
            let thread = stored_thread(session).unwrap_or("");
            if !thread.is_empty() {
                turns.push((session.id.clone(), thread.to_string(), text));
            }
        }
        turns
    });
    for (session_id, thread_id, text) in pending {
        if !wait.pending_request_ids(&session_id).is_empty() || is_generating(&session_id) {
            continue;
        }
        let Some(token) = try_claim_window(&session_id) else { break; };
        let ready = eval_page(cdp_port(), &recover_expression(&thread_id, &text));
        if !matches!(ready, Ok(ref value) if value.get("ok").and_then(Value::as_bool) == Some(true)) {
            release_window_token(token);
            eprintln!("[chatgpt] could not attach existing turn session={session_id}: {ready:?}");
            continue;
        }
        begin_reply_watch(&session_id, token);
        wait.start_replying_from_user(&session_id, &session_id);
        let wait_bg = wait.clone();
        let session_bg = session_id.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("linger-chatgpt-recover".into())
            .spawn(move || watch_reply(wait_bg, session_bg, text, token))
        {
            mark_generating(&session_id, false);
            release_window_token(token);
            wait.end_replying(&session_id);
            eprintln!("[chatgpt] resume watcher failed session={session_id} {error}");
        }
        release_window_token(token);
    }
}

/// 进程退出只清本引擎。ChatGPT 没有 Linger 拉起的 ACP 子进程。
pub fn note_window_exit(session_ids: &[String]) {
    let mut set = generating_set().lock().expect("chatgpt generating");
    for id in session_ids {
        if is_chatgpt_id(id) {
            if let Some(watch) = set.get_mut(id) { watch.generating = false; }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_quota_desktop_requires_same_user_and_typed_error() {
        let mut s = json!({"threadId":"thread","matched":true,"stop":false,"assistantText":"",
            "userItemId":"u","quotaFailure":{"userItemId":"u","codexErrorInfo":"usageLimitExceeded"}});
        assert!(workflow_quota_failure(&s,"thread").is_some());
        assert!(workflow_quota_failure(&s,"other").is_none());
        s["quotaFailure"]["userItemId"] = json!("old");
        assert!(workflow_quota_failure(&s,"thread").is_none());
        s["quotaFailure"] = json!({"userItemId":"u","message":"usageLimitExceeded 429"});
        assert!(workflow_quota_failure(&s,"thread").is_none());
    }

    fn native_reply_history() -> Vec<crate::store::Message> {
        serde_json::from_value(json!([
            {"id":"q1","role":"user","body":"相同提问","ts":1,"chatgptUserItemId":"native-q1"},
            {"id":"a1","role":"assistant","body":"- 已完成","ts":2,"chatgptAssistantItemId":"native-a1"},
            {"id":"q2","role":"user","body":"相同提问","ts":3,"chatgptUserItemId":"native-q2"}
        ])).unwrap()
    }

    #[test]
    fn dom_reply_rejects_prior_native_items_without_text_matching() {
        let history = native_reply_history();
        for snapshot in [
            json!({"matched":true,"userItemId":"native-q1","assistantItemId":"native-a1","assistantText":"已完成"}),
            json!({"matched":true,"assistantItemId":"native-a1","assistantText":"different DOM formatting"}),
            json!({"matched":true,"userItemId":"native-q1","assistantText":"","threadState":"idle"}),
            json!({"matched":true,"userItemId":"another-thread-user","assistantItemId":"another-thread-answer"}),
        ] {
            assert!(reply_snapshot_replays_history(&history, &snapshot), "{snapshot}");
        }
        for snapshot in [
            json!({"matched":true,"userItemId":"native-q2","assistantItemId":"native-a2","assistantText":"- 已完成"}),
            json!({"matched":true,"userItemId":"native-q2","assistantText":""}),
            json!({"matched":false,"threadState":"paused"}),
        ] {
            assert!(!reply_snapshot_replays_history(&history, &snapshot), "{snapshot}");
        }
        let mut pending_echo = history.clone();
        pending_echo.last_mut().unwrap().extra.clear();
        assert!(reply_snapshot_replays_history(&pending_echo,
            &json!({"matched":true,"userItemId":"native-q1","assistantItemId":"native-a1"})),
            "The optimistic new question need not have its native identity yet");
    }

    #[test]
    fn dom_reply_guard_rechecks_at_write_and_allows_new_identical_answers() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-dom-reply-"));
        let store = Store::load(dir.clone());
        let sid = "chatgpt-dom-reply-fixture";
        store.op_upsert_empty_session(sid).unwrap();
        store.mutate_sessions_if_dirty(|sessions| {
            sessions.sessions[0].messages = native_reply_history();
            ((), true)
        }).unwrap();
        let prior = json!({"matched":true,"userItemId":"native-q1","assistantItemId":"native-a1"});
        assert!(!settle_reply_snapshot(&store, sid, "已完成".into(), &prior, || true).unwrap());
        assert_eq!(store.read(|data| data.sessions.sessions[0].messages.len()), 3);
        let current = json!({"matched":true,"userItemId":"native-q2","assistantItemId":"native-a2"});
        assert!(!settle_reply_snapshot(&store, sid, "- 已完成".into(), &current, || false).unwrap());
        assert!(settle_reply_snapshot(&store, sid, "- 已完成".into(), &current, || true).unwrap());
        let messages = store.read(|data| data.sessions.sessions[0].messages.clone());
        assert_eq!(messages.len(), 4, "New native identities may repeat the exact previous answer");
        assert_eq!(messages.last().unwrap().body, "- 已完成");
        // The DOM snapshot was valid when selected; another user commits
        // before persistence. The locked guard must reject that older source.
        store.op_append_message_with(sid, "user".into(), "第三轮提问".into(), false, |session| {
            session.messages.last_mut().unwrap().extra.insert("chatgptUserItemId".into(), json!("native-q3"));
        }).unwrap();
        assert!(!settle_reply_snapshot(&store, sid, "late second answer".into(), &current, || true).unwrap());
        assert_eq!(store.read(|data| data.sessions.sessions[0].messages.len()), 5);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repaired_idle_turn_releases_send_queue_and_cannot_relight_or_stop_a_new_watch() {
        let _lock = test_transport_lock();
        let id = "chatgpt-repaired-idle-watch";
        let wait = WaitState::default();
        wait.start_replying_from_user(id, id);
        wait.note_external_activity(id, crate::store::now_ms());
        begin_reply_watch(id, 101);
        assert!(wait.grok_send_should_queue(id));
        assert!(retire_idle_reply_watch(&wait, id, 101));
        assert!(!is_generating(id));
        assert!(!wait.is_replying(id));
        assert!(!wait.grok_send_should_queue(id));
        assert!(wait.snapshot(None)["sessionRuntimeStatuses"][id].is_null());
        assert!(!wait.note_external_activity(id, crate::store::now_ms() + 60_000),
            "late sidebar/log activity must not revive the paused turn");

        wait.start_replying_from_user(id, id);
        begin_reply_watch(id, 102);
        assert!(!retire_idle_reply_watch(&wait, id, 101));
        assert!(is_generating(id) && wait.is_replying(id));
        assert!(!wait.blocks_new_wait(id), "a new user turn remains usable");
        assert!(retire_idle_reply_watch(&wait, id, 102));
    }

    #[test]
    fn repaired_paused_reply_watch_settles_without_ever_observing_stop() {
        for snapshot in [
            json!({"matched":false,"reason":"thread-not-active","threadState":"idle"}),
            json!({"matched":false,"reason":"turn-not-ready","threadState":"error"}),
            json!({"matched":true,"assistantText":"","stop":false,"stopped":true}),
            json!({"matched":true,"threadState":"paused"}),
            json!({"matched":true,"threadState":"interrupted"}),
        ] {
            let mut idle = ReplyIdleEvidence::default();
            for _ in 0..4 { assert!(!idle.observe(&snapshot, false)); }
            assert!(idle.observe(&snapshot, false), "sustained exact idle must end the old watcher: {snapshot}");
        }
    }

    #[test]
    fn repaired_reply_watch_preserves_running_waiting_unknown_and_new_turns() {
        let stopped = json!({"matched":false,"threadState":"idle"});
        for (snapshot, waiting) in [
            (json!({"matched":true,"threadState":"idle","stop":true}), false),
            (json!({"matched":true,"threadState":"idle","reconnecting":true}), false),
            (json!({"matched":true,"threadState":"idle","assistantText":"final answer still arriving"}), false),
            (json!({"matched":false,"threadState":"loading"}), false),
            (json!({"matched":false,"reason":"thread-not-active"}), false),
            (json!({"matched":false,"stopped":true}), false),
            (json!({"threadState":"unknown"}), false),
            (Value::Null, false),
            (stopped.clone(), true), // MCP wait or native decision owns this turn.
        ] {
            let mut idle = ReplyIdleEvidence::default();
            for _ in 0..4 { assert!(!idle.observe(&stopped, false)); }
            for _ in 0..10 { assert!(!idle.observe(&snapshot, waiting), "{snapshot}"); }
            for _ in 0..4 { assert!(!idle.observe(&stopped, false), "idle must be consecutive"); }
            assert!(idle.observe(&stopped, false));
        }
    }

    #[test]
    fn chatgpt_long_reply_watch_renews_only_from_the_matching_live_turn() {
        let start = Instant::now();
        let mut deadline = start + WATCH_LIMIT;
        let running = json!({"matched":true,"assistantText":"","stop":true});
        for minute in 1..=180 {
            let now = start + Duration::from_secs(minute * 60);
            deadline = refresh_reply_watch_deadline(deadline, &running, now);
            assert!(now < deadline, "a three-hour active task must retain its reply watcher");
        }
        let later = start + Duration::from_secs(4 * 60 * 60);
        for snapshot in [
            json!({"matched":false,"stop":true}),
            json!({"matched":true,"stop":true,"reconnecting":true}),
            json!({"matched":true,"stop":true,"stopped":true}),
            json!({"matched":true,"stop":false}), json!({}),
        ] {
            assert_eq!(refresh_reply_watch_deadline(deadline, &snapshot, later), deadline,
                "unmatched, unknown, stopped or disconnected snapshots cannot renew liveness");
        }
        assert!(refresh_reply_watch_deadline(deadline, &running, later) > later,
            "resume after a long process pause rechecks the live turn before expiring");
    }

    #[test]
    fn ambiguous_api_receipt_never_claims_the_message_was_not_sent() {
        for origin in [SendOrigin::Phone, SendOrigin::Desktop] {
            let error = interpret_send_result(&json!({"ok":false,"reason":"delivery-unknown"}), origin).unwrap_err();
            assert!(error.contains("delivery_unknown"));
            assert!(error.contains("尚未确认") && !error.contains("未发送"));
        }
    }

    #[test]
    fn chatgpt_native_confirmation_error_identifies_the_blocker_and_retains_the_draft() {
        for origin in [SendOrigin::Phone, SendOrigin::Desktop] {
            let error = interpret_send_result(&json!({"ok":false,"reason":"native-dialog-open"}), origin).unwrap_err();
            assert!(error.contains("确认框") && !error.contains("Ultra"));
            assert!(error.contains("未发送") && error.contains("草稿已保留"));
            let named = interpret_send_result(&json!({"ok":false,"reason":"native-dialog-open","dialogTitle":"允许访问工作区？"}), origin).unwrap_err();
            assert!(named.contains("确认框“允许访问工作区？”"));
        }
    }

    #[test]
    fn accepted_bubble_and_thread_metadata_survive_one_store_commit() {
        let dir = std::env::temp_dir().join(format!("linger-send-commit-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let sid = "chatgpt-draft-commit-test";
        let thread = "12345678-1234-1234-1234-123456789abc";
        seed_session_configured(&store, sid, "C:/project", "", "", true, ("model-a", "high", "standard"), DraftTransport::Desktop).unwrap();
        store.op_append_message_with(sid, "user".into(), "first accepted prompt".into(), false, |session| {
            crate::store::apply_opening_title_from_send(session, "first accepted prompt");
            acknowledge_model_options(session, "model-a", "high", "standard");
            stamp_page_thread(session, thread);
        }).unwrap().expect("accepted user bubble");
        drop(store);
        let restored = Store::load(dir.clone());
        restored.read(|data| {
            let session = data.sessions.sessions.iter().find(|s| s.id == sid).unwrap();
            assert_eq!(session.messages.len(), 1);
            assert_eq!(session.messages[0].body, "first accepted prompt");
            assert_eq!(session.title, "first accepted prompt");
            assert_eq!(session.extra["chatgptThreadId"], thread);
            assert_eq!(session.extra["draft"], false);
            assert!(!has_option_flag(session, "chatgptPendingModelOptions"));
        });
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lost_send_responses_poll_the_receipt_without_replaying_submission() {
        let mut starts = 0;
        let mut polls = 0;
        let value = send_with_receipt("lost-cdp", "(() => {})", |expression| {
            if expression.contains("action: 'start'") {
                starts += 1;
                return Err("ws read: os error 10060".into());
            }
            assert!(!expression.contains("action: 'cancel'"));
            polls += 1;
            if polls == 1 { return Err("ws read: eof".into()); }
            Ok(json!({ "state": "done", "result": { "ok": true, "threadId": "exact-thread" } }))
        }, Duration::from_secs(3)).unwrap();
        assert_eq!(starts, 1);
        assert_eq!(polls, 2);
        assert_eq!(value["threadId"], "exact-thread");
    }

    #[test]
    fn timed_out_send_recovers_a_click_receipt_before_releasing_the_window() {
        let mut calls = 0;
        let value = send_with_receipt("delayed-cleanup", "(() => {})", |expression| {
            calls += 1;
            if expression.contains("action: 'start'") { return Ok(json!({ "state": "pending" })); }
            assert!(expression.contains("action: 'cancel'"));
            Ok(json!({ "state": "done", "result": { "ok": true, "threadId": "accepted" } }))
        }, Duration::ZERO).unwrap();
        assert_eq!(calls, 2);
        assert_eq!(value["ok"], true);
    }

    #[test]
    fn a_reloaded_renderer_never_replays_an_ambiguous_send() {
        let mut calls = 0;
        let error = send_with_receipt("reloaded", "(() => {})", |expression| {
            calls += 1;
            assert_eq!(expression.contains("action: 'start'"), calls == 1);
            Ok(json!({ "state": "missing" }))
        }, Duration::from_secs(3)).unwrap_err();
        assert_eq!(calls, 2);
        assert!(error.contains("尚未确认发送结果"));
    }

    #[test]
    fn project_drafts_can_be_created_during_a_reply_without_desktop_transport() {
        let _lock = test_transport_lock();
        test_block_transport(true);
        let dir = std::env::temp_dir().join(format!(
            "linger-chatgpt-project-drafts-{}-{}", std::process::id(), crate::store::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let project = dir.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let cwd = crate::commands::workspace::normalize_path(&project);
        let store = Store::load(dir.clone());
        let token = try_claim_window("chatgpt-existing-reply").expect("reply owns the window");
        test_set_generating("chatgpt-existing-reply", true);
        let mut ids = std::collections::HashSet::new();
        for _ in 0..8 {
            let created = create_session(&store, &format!(" {cwd} ")).unwrap();
            let id = created["sessionId"].as_str().unwrap().to_owned();
            assert!(ids.insert(id.clone()), "each click creates its own draft");
            assert_eq!(created["draft"], true);
            assert_eq!(created["threadId"], "");
            assert!(claim_token_is(token));
            assert!(is_generating("chatgpt-existing-reply"));
            assert_eq!(page_thread_of(&store, &id), "");
        }
        assert!(create_session(&store, "  ").is_err());
        drop(store);
        let restored = Store::load(dir.clone());
        restored.read(|data| {
            assert_eq!(data.sessions.sessions.len(), ids.len());
            for row in &data.sessions.sessions {
                assert!(ids.contains(&row.id));
                assert_eq!(row.extra["platform"], "chatgpt");
                assert_eq!(row.extra["draft"], true);
                assert_eq!(row.extra["pageThreadId"], "");
                assert_eq!(row.workspace.as_deref(), Some(cwd.as_str()));
                assert_eq!(row.workspace_source.as_deref(), Some("authoritative"));
            }
        });
        drop(restored);
        test_set_generating("chatgpt-existing-reply", false);
        release_window_token(token);
        test_block_transport(false);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn chatgpt_configured_create_uses_capabilities_without_desktop_transport() {
        let _lock = test_transport_lock();
        test_block_transport(true);
        let prior = MODEL_CATALOG.lock().unwrap().replace((Instant::now(), json!({
            "ok":true,"model":"test-model","models":[{"id":"test-model","efforts":[],"params":[]}]
        })));
        let dir = std::env::temp_dir().join(format!("linger-create-cached-{}-{}",std::process::id(),crate::store::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::load(dir.clone());
        let created = test_with_window_claim("chatgpt-other", ||
            create_session_with_options(&store, &dir.to_string_lossy(), "test-model", "", None).unwrap());
        assert!(create_session_with_options(&store, &dir.to_string_lossy(), "unavailable", "", None).is_err());
        let restored = Store::load(dir.clone());
        restored.read(|data| {
            assert_eq!(data.sessions.sessions.len(), 1);
            let s = &data.sessions.sessions[0];
            assert_eq!(s.id, created["sessionId"]);
            assert!(s.workspace_is_authoritative());
            assert_eq!(s.extra["preferredModel"], "test-model");
            assert_eq!(s.extra["chatgptPendingModelOptions"], true);
            assert_eq!(s.extra["draft"], true);
        });
        *MODEL_CATALOG.lock().unwrap() = prior;
        test_block_transport(false);
        drop(restored);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn chatgpt_first_send_late_weak_ack_cannot_overwrite_a_confirmed_identity() {
        let thread = "88e16ede-c5c6-4bed-bc6e-00c5aa9ad338";
        let mut row: crate::store::Session = serde_json::from_value(json!({
            "id":"chatgpt-draft-ack","title":"Question","platform":"chatgpt","messages":[],
            "chatgptThreadId":thread,"pageThreadId":thread,"draft":false
        })).unwrap();
        assert!(!stamp_page_thread(&mut row, "local:client-new-thread:late-key"));
        assert_eq!(row.extra["pageThreadId"], thread);
        assert!(!stamp_page_thread(&mut row, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert_eq!(row.extra["chatgptThreadId"], thread);
        let mut local: crate::store::Session = serde_json::from_value(json!({
            "id":"chatgpt-draft-local-ack","title":"Question","platform":"chatgpt","messages":[],
            "pageThreadId":format!("local:{thread}"),"draft":true
        })).unwrap();
        assert!(stamp_page_thread(&mut local, &format!("local:{thread}")));
        assert_eq!(local.extra["chatgptThreadId"], thread);
        assert_eq!(local.extra["pageThreadId"], thread);
    }

    #[test]
    fn chatgpt_created_draft_reclaims_discovery_and_mcp_rows_after_binding() {
        let dir = std::env::temp_dir().join(format!("linger-create-alias-{}-{}",std::process::id(),crate::store::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::load(dir.clone());
        let wait = WaitState::default();
        let thread = "88e16ede-c5c6-4bed-bc6e-00c5aa9ad338";
        let created = create_session(&store, &dir.to_string_lossy()).unwrap();
        let draft = created["sessionId"].as_str().unwrap();
        assert_eq!(created["draft"], true);
        let canonical = format!("chatgpt-{thread}");
        // Desktop discovery can observe the first turn before send() returns.
        for id in [canonical.as_str(), "mcp-126-1"] {
            store.op_upsert_empty_session(id).unwrap();
            store.mutate_sessions(|data| {
                let row = data.sessions.iter_mut().find(|s| s.id == id).unwrap();
                row.extra.insert("platform".into(), json!("chatgpt"));
                row.extra.insert("chatgptThreadId".into(), json!(thread));
            }).unwrap();
        }
        remember_page_thread(&store, draft, thread);
        assert_eq!(super::super::chatgpt_identity::reconcile(&store, &wait).unwrap(), 2);
        store.read(|data| {
            assert_eq!(data.sessions.sessions.len(), 1);
            let row = &data.sessions.sessions[0];
            assert_eq!(row.id, draft);
            assert_eq!(row.extra["draft"], false);
            assert_eq!(row.extra["chatgptThreadId"], thread);
            assert!(row.workspace_is_authoritative());
        });
        assert_eq!(super::super::chatgpt_identity::resolve_alias(&store, "mcp-126-1").as_deref(), Some(draft));
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn picks_main_window_before_same_titled_overlay_or_browser() {
        use super::super::grok_bot_cdp::CdpTarget;
        let targets: Vec<_> = [
            "app://-/index.html?initialRoute=%2Favatar-overlay",
            "https://chatgpt.com/",
            "app://-/detached-window.html?initialRoute=%2Fdetached-window",
            "app://-/index.html",
        ].into_iter().enumerate().map(|(i, url)| CdpTarget {
            id: i.to_string(), title: "ChatGPT".into(), url: url.into(), ws_url: "ws://test".into(),
        }).collect();
        assert_eq!(pick_chatgpt_page(&targets).unwrap().id, "3");
        assert!(pick_chatgpt_page(&targets[..3]).is_none());
        assert!(pick_chatgpt_page(&[]).is_none());
    }

    #[test]
    fn parses_install_location_without_a_hardcoded_version() {
        let text = "\
Name              : OpenAI.Codex
InstallLocation   : C:\\Program Files\\WindowsApps\\OpenAI.Codex_26.1013.4894.0_x64__2p2nqsd0c76g0
";
        let dir = install_location_from_appx(text).unwrap();
        let exe = exe_from_install_location(&dir);
        let rendered = exe.to_string_lossy().replace('\\', "/");
        assert!(rendered.ends_with("OpenAI.Codex_26.1013.4894.0_x64__2p2nqsd0c76g0/app/ChatGPT.exe"));
        assert!(!rendered.contains("26.527"));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "compares both resolvers against a locally registered official ChatGPT package"]
    fn registered_install_matches_appx_lookup() {
        for _ in 0..5 {
            let start = Instant::now();
            let native = registered_chatgpt_exe().expect("expected one registered ChatGPT package");
            let native_time = start.elapsed();
            let start = Instant::now();
            let appx = powershell_install_exe().unwrap();
            eprintln!("registered={native_time:?} powershell={:?}", start.elapsed());
            assert_eq!(native, appx);
        }
    }

    #[test]
    fn threads_from_page_reads_the_live_payload() {
        let value = json!({
            "threads": [
                { "id": "abc", "title": "Hello", "cwd": "C:/proj" },
                { "threadId": "", "title": "skip" },
                { "id": "def", "title": "Second" }
            ]
        });
        let threads = threads_from_page(&value);
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].id, "abc");
        assert_eq!(threads[0].cwd, "C:/proj");
        assert_eq!(threads[1].title, "Second");
    }

    #[test]
    fn thread_uuid_and_reply_text_come_from_the_live_page() {
        let full = "local:client-new-thread:58e16ede-c5c6-4bed-bc6e-00c5aa9ad338";
        assert_eq!(
            thread_uuid(full).as_deref(),
            Some("58e16ede-c5c6-4bed-bc6e-00c5aa9ad338")
        );
        let draft = draft_linger_id(7, 42);
        assert!(draft.starts_with("chatgpt-draft-"));
        assert!(is_chatgpt_id(&draft));
        assert_ne!(draft, draft_linger_id(7, 42), "same-millisecond creates must not overwrite each other");
        assert_eq!(assistant_text_from_snapshot(&json!({"matched": true, "assistantText": " 行 "})), Some("行"));
        for value in [json!({"matched": false, "assistantText": "旧会话"}), json!({"text": "任意整页内容"}), Value::Null] {
            assert_eq!(assistant_text_from_snapshot(&value), None);
        }
        let long = "完整访问权限\n7:08\n".repeat(1000);
        assert_eq!(assistant_text_from_snapshot(&json!({"matched": true, "assistantText": long})), Some(long.trim()));
        let missing = interpret_send_result(&json!({ "ok": false, "reason": "no-thread" }), SendOrigin::Desktop);
        assert!(missing.unwrap_err().contains("没有往别的聊天里打字"));
        for origin in [SendOrigin::Desktop, SendOrigin::Phone] {
            let pending = interpret_send_result(&json!({"ok": false, "reason": "new-chat-not-ready"}), origin).unwrap_err();
            assert!(pending.contains("新聊天页面尚未就绪"));
            assert!(!pending.contains("没有可发送的输入框"));
            for reason in ["no-model-picker", "model-picker-not-ready", "model-controls-unavailable"] {
                let picker = interpret_send_result(&json!({"ok": false, "reason": reason}), origin).unwrap_err();
                assert!(picker.contains("模型选择器尚未就绪"));
                assert!(picker.contains("草稿已保留"));
                assert!(!picker.contains("没有可发送的输入框"));
            }
            let occupied = interpret_send_result(&json!({"ok": false, "reason": "composer-not-empty"}), origin).unwrap_err();
            assert!(occupied.contains("未发送的草稿"));
        }
    }

    #[test]
    fn images_are_rejected_and_a_busy_send_queues() {
        let junk = attach_image_note("hi", &[json!({"mimeType": "image/png", "data": "!!!"})]);
        assert!(junk.unwrap_err().contains("图片没有写成附件"));
        assert_eq!(attach_image_note("hi", &[]).unwrap(), "hi");
        let images = native_images(&[json!({"name":"图片.png","data":"data:image/png;base64,QUJD"})]).unwrap();
        assert_eq!(images[0]["data"], "QUJD");
        assert_eq!(images[0]["mimeType"], "image/png");
        assert_eq!(attach_image_note("原文", &images).unwrap(), "原文");
        let expression = send_expression("thread", "原文", &images, SendOrigin::Phone, "thread", "", "", "", "");
        assert!(expression.contains("images: [{"));
        assert!(!expression.contains("请用 read_file"));
        assert!(hold_send(true, false));
        assert!(hold_send(false, true));
        assert!(!hold_send(false, false));
    }

    #[test]
    fn phone_requires_a_confirmed_target_and_accepts_scoped_composer_sends() {
        let missing = json!({ "ok": false, "reason": "no-by-id" });
        let err = interpret_send_result(&missing, SendOrigin::Phone).unwrap_err();
        assert!(err.contains("没有去点桌面输入框"), "{err}");
        assert_eq!(interpret_send_result(&json!({"ok": true, "how": "composer"}), SendOrigin::Phone).unwrap(), "composer");
        let wrong_thread = interpret_send_result(
            &json!({ "ok": false, "reason": "no-thread" }),
            SendOrigin::Phone,
        )
        .unwrap_err();
        assert!(
            wrong_thread.contains("没有往别的聊天里打字"),
            "{wrong_thread}"
        );
        let desktop = interpret_send_result(&json!({ "ok": false, "reason": "no-control" }), SendOrigin::Desktop);
        assert!(desktop.is_err());
        assert!(interpret_stop_result(&json!({ "ok": false, "reason": "no-stop" })).is_err());
        assert!(interpret_stop_result(&json!({ "ok": true })).is_ok());
    }

    static TEST_TRANSPORT_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn model_directory_survives_missing_cdp_without_fabricating_applied_settings() {
        let native = json!({"ok":true,"source":"native","model":"","effort":"","serviceTier":"",
            "models":[{"id":"a","label":"Model A","efforts":[],"params":[]}],"applied":false,"pending":false});
        for desktop in [Err("port closed".into()), Ok(json!({"ok":false,"reason":"no-model-picker"})),
            Ok(json!({"ok":true,"models":[]}))] {
            let value = model_catalog_from_sources(desktop, || Ok(native.clone())).unwrap();
            assert_eq!(value, native);
            assert!(value.get("catalogError").is_none());
        }
        let live = model_catalog_from_sources(Ok(json!({"ok":true,"source":"desktop","model":"a",
            "models":[{"id":"a"}]})), || panic!("live picker must win")).unwrap();
        assert_eq!(live["source"], "desktop");
        assert_eq!(live["applied"], true);
        for error in [super::super::chatgpt_models::SIGNED_OUT, super::super::chatgpt_models::ACCOUNT_CHANGED] {
            assert_eq!(model_catalog_from_sources(Err("port closed".into()), || Err(error.into())).unwrap_err(), error);
            assert!(model_catalog_account_error(error));
        }
        assert!(model_catalog_from_sources(Err("port closed".into()), || Ok(json!({"ok":true,"models":[]}))).is_err());
    }

    #[test]
    fn native_capabilities_preserve_only_the_requested_sessions_choices() {
        let dir = std::env::temp_dir().join(format!("linger-native-models-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let sid = "chatgpt-native-models";
        store.op_upsert_empty_session(sid).unwrap();
        let native = json!({"ok":true,"engine":"chatgpt","source":"native","model":"","effort":"","serviceTier":"",
            "models":[{"id":"a","label":"Model A","efforts":[{"id":"high","label":"High"}],"params":[]}],
            "applied":false,"pending":false,"note":"Account capabilities, no observed picker"});
        for draft in [false, true] {
            store.mutate_sessions(|data| { data.sessions[0].extra.insert("draft".into(), json!(draft)); }).unwrap();
            let value = session_model_snapshot(&store, sid, native.clone());
            assert_eq!(value["model"], "");
            assert_eq!(value["source"], "native");
            assert_eq!(value["note"], native["note"]);
            assert_eq!(value["applied"], false);
        }
        store.mutate_sessions(|data| {
            data.sessions[0].extra.insert("preferredModel".into(), json!("a"));
            data.sessions[0].extra.insert("preferredEffort".into(), json!("high"));
            data.sessions[0].extra.insert("chatgptPendingModelOptions".into(), json!(true));
        }).unwrap();
        let value = session_model_snapshot(&store, sid, native);
        assert_eq!(value["model"], "a");
        assert_eq!(value["effort"], "high");
        assert_eq!(value["source"], "saved");
        assert_eq!(value["pending"], true);
        assert_eq!(value["applied"], false);
        assert_eq!(value["models"].as_array().unwrap().len(), 1);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn model_catalog_cache_expires_and_does_not_cache_failures_or_empty_lists() {
        let value = json!({"ok":true,"models":[{"id":"a"}]});
        let fresh = (Instant::now(), value.clone());
        assert_eq!(cached_catalog(Some(&fresh), Duration::from_secs(300)).unwrap()["cached"], true);
        assert!(value.get("cached").is_none());
        let stale = (Instant::now() - Duration::from_secs(301), value);
        assert!(cached_catalog(Some(&stale), Duration::from_secs(300)).is_none());
        assert!(cached_catalog(Some(&stale), Duration::from_secs(600)).is_some());
        for value in [json!({"ok":false,"models":[{"id":"a"}]}), json!({"ok":true,"models":[]})] {
            assert!(cached_catalog(Some(&(Instant::now(), value)), Duration::from_secs(300)).is_none());
        }
    }

    #[test]
    fn image_followup_uses_confirmed_mcp_without_a_desktop_connection() {
        let _lock = test_transport_lock();
        super::test_block_transport(true);
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-image-mcp"));
        let store = Store::load(dir.clone());
        let sid = "chatgpt-image-mcp";
        store.op_upsert_empty_session(sid).unwrap();
        let wait = WaitState::default();
        wait.register_connection("image-mcp".into(), None, None);
        wait.set_reply_receipts("image-mcp", true);
        let (tx, rx) = std::sync::mpsc::channel();
        let request = |id: &str| crate::wait::WaitRequest::from_frame(&json!({
            "requestId":id,"sessionId":sid,"message":"ready","mcpClient":"chatgpt"
        }));
        wait.enqueue(request("image-wait"), Some("image-mcp".into()), Some(tx.clone()));
        let receiver = wait.clone();
        let responder = std::thread::spawn(move || {
            let frame = rx.recv_timeout(Duration::from_secs(3)).unwrap().to_frame();
            assert_eq!(frame["type"], "resolveChecked");
            let text = frame["payload"]["text"].as_str().unwrap();
            assert!(text.starts_with("inspect this image"));
            let file = text.split("[Image #1: ").nth(1).unwrap().trim_end_matches(']');
            assert_eq!(std::fs::read(file).unwrap(), b"ABC", "exact attachment bytes survive");
            let mut receipt = frame["payload"].clone(); receipt["accepted"] = json!(true);
            assert!(receiver.acknowledge_reply("image-mcp", &receipt));
            std::fs::remove_file(file).unwrap();
        });
        let images = vec![json!({"name":"image.png","mimeType":"image/png","data":"QUJD"})];
        let send = || crate::commands::resolve_chatgpt_reply_with_delivery(&store, &wait, sid,
            "inspect this image".into(), images.clone(), SendOrigin::Phone, Some("image-intent"));
        assert_eq!(send().unwrap(), json!(true));
        responder.join().unwrap();
        wait.enqueue(request("next-wait"), Some("image-mcp".into()), Some(tx));
        assert_eq!(send().unwrap(), json!(true));
        assert_eq!(wait.pending_request_ids(sid), vec!["next-wait"], "accepted image ID cannot answer a newer wait");
        store.read(|data| {
            let session = data.sessions.sessions.iter().find(|s|s.id==sid).unwrap();
            assert_eq!(session.messages.iter().filter(|m|m.role=="user").count(), 1);
            assert!(session.messages.iter().any(|m|m.body.contains("data:image/png;base64,QUJD")));
        });
        super::test_block_transport(false);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn changed_model_settings_bypass_the_old_wait_and_remain_pending_on_failure() {
        let _lock = test_transport_lock();
        super::test_block_transport(true);
        let dir = std::env::temp_dir().join(format!("linger-model-followup-{}", crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let sid = "chatgpt-model-followup";
        store.op_upsert_empty_session(sid).unwrap();
        store.mutate_sessions(|sessions| {
            let session = sessions.sessions.iter_mut().find(|s| s.id == sid).unwrap();
            save_pending_model_options(session, "a", "high", "priority");
            for (key, value) in [("preferredModel", "a"), ("preferredEffort", "high"), ("preferredServiceTier", "priority")] {
                session.extra.insert(key.into(), json!(value));
            }
            acknowledge_model_options(session, "b", "high", "priority");
            assert_eq!(session.extra["chatgptPendingModelOptions"], true, "a newer selection must survive an earlier send");
        }).unwrap();
        let wait = WaitState::default();
        wait.register_connection("model-followup".into(), None, None);
        wait.set_reply_receipts("model-followup", true);
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        wait.enqueue(crate::wait::WaitRequest {
            execution_report: None,
            decision: None,
            request_id: "old-wait".into(), session_id: sid.into(), composer_id: None,
            message: "finished".into(), prompt: String::new(), title: None,
            followups: vec![], images: vec![], deadline_ms: 0, progress_total_ms: 0,
            mcp_client: None, grok_session_id: None, tool_call_id: None,
        }, Some("model-followup".into()), Some(reply_tx));
        let bridge = crate::autochat::LingerBridge::default();
        assert!(has_pending_model_options(&store, sid));
        let error = crate::commands::resolve_phone_reply(&store, &wait, &bridge, sid, "next".into(), vec![]).unwrap_err();
        assert!(error.contains("传输已关闭"));
        assert_eq!(wait.pending_request_ids(sid), vec!["old-wait"], "failed native sends must not resume the old model");
        assert!(has_pending_model_options(&store, sid));
        store.mutate_sessions(|sessions| {
            let session = sessions.sessions.iter_mut().find(|s| s.id == sid).unwrap();
            acknowledge_model_options(session, "a", "high", "priority");
            save_pending_model_options(session, "a", "high", "priority");
        }).unwrap();
        assert!(!has_pending_model_options(&store, sid), "reselecting the applied options is a no-op");
        let receiver = wait.clone();
        let receipt_thread = std::thread::spawn(move || {
            let frame = reply_rx.recv_timeout(Duration::from_secs(2)).unwrap().to_frame();
            assert_eq!(frame["type"], "resolveChecked");
            let mut receipt = frame["payload"].clone(); receipt["accepted"] = json!(true);
            assert!(receiver.acknowledge_reply("model-followup", &receipt));
        });
        assert_eq!(crate::commands::resolve_phone_reply(&store, &wait, &bridge, sid, "next".into(), vec![]).unwrap(), json!(true));
        receipt_thread.join().unwrap();
        assert!(wait.pending_request_ids(sid).is_empty(), "unchanged options preserve normal MCP replies");
        super::test_block_transport(false);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn detached_receipt_uses_desktop_and_phone_fallback_without_a_phantom_bubble() {
        let _lock = test_transport_lock();
        super::test_block_transport(true);
        for origin in [SendOrigin::Desktop, SendOrigin::Phone] {
            let dir = std::env::temp_dir().join(crate::store::gen_id("linger-detached-fallback"));
            let store = Store::load(dir);
            let sid = "chatgpt-detached-receipt";
            store.op_upsert_empty_session(sid).unwrap();
            let wait = WaitState::default();
            wait.register_connection("detached".into(), None, None);
            wait.set_reply_receipts("detached", true);
            let (tx, rx) = std::sync::mpsc::channel();
            wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({
                "requestId":"detached-wait", "sessionId":sid,
                "mcpClient":"chatgpt", "message":"finished answer"})),
                Some("detached".into()), Some(tx));
            let receiver = wait.clone();
            let response = std::thread::spawn(move || {
                let frame = rx.recv_timeout(Duration::from_secs(2)).unwrap().to_frame();
                assert_eq!(frame["type"], "resolveChecked");
                let mut payload = frame["payload"].clone(); payload["accepted"] = json!(false);
                assert!(receiver.acknowledge_reply("detached", &payload));
            });
            let error = crate::commands::resolve_chatgpt_reply_with_delivery(&store, &wait,
                sid, "original request".into(), vec![], origin, Some("same-intent")).unwrap_err();
            response.join().unwrap();
            assert!(error.contains("传输已关闭"), "native fallback must run after definitive rejection: {error}");
            assert!(!wait.has_pending_for_session(sid));
            assert!(!wait.is_replying(sid));
            store.read(|data| {
                let session = data.sessions.sessions.iter().find(|s|s.id == sid).unwrap();
                assert!(session.messages.is_empty());
                assert_eq!(session.extra["chatgptDesktopDeliveries"]["same-intent"]["status"], "rejected");
            });
        }
        super::test_block_transport(false);
    }

    #[test]
    fn rejected_mcp_reply_uses_native_fallback_without_persisting_a_phantom_bubble() {
        let _lock = test_transport_lock();
        super::test_block_transport(true);
        let dir = std::env::temp_dir().join(format!("linger-rejected-reply-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let sid = "chatgpt-rejected-reply";
        store.op_upsert_empty_session(sid).unwrap();
        let wait = WaitState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        drop(rx);
        wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "sessionId":sid,"requestId":"dead-channel","mcpClient":"chatgpt","message":"answer"}})), None, Some(tx));
        let bridge = crate::autochat::LingerBridge::default();
        let error = crate::commands::resolve_phone_reply(&store, &wait, &bridge, sid, "question".into(), vec![]).unwrap_err();
        assert!(error.contains("ChatGPT 传输已关闭"), "The same submission must reach the native send path: {error}");
        assert!(wait.pending_request_ids(sid).is_empty());
        assert!(!wait.is_replying(sid));
        assert!(store.read(|d| d.sessions.sessions[0].messages.is_empty()), "Unaccepted input stays in the caller's draft");
        super::test_block_transport(false);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn new_draft_shows_current_model_and_options_without_saving_preferences() {
        let dir = std::env::temp_dir().join(format!("linger-draft-model-display-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let sid = "chatgpt-draft-model-display";
        seed_session(&store, sid, "C:/work", "", "", true).unwrap();
        let mut catalog = json!({"ok":true,"engine":"chatgpt","source":"desktop",
            "threadId":"other-thread","model":"model-a","modelLabel":"Model A",
            "effort":"high","effortLabel":"高","serviceTier":"priority",
            "models":[{"id":"model-a","label":"Model A",
                "efforts":[{"id":"high","label":"高"}],
                "params":[{"id":"serviceTier","values":[{"value":"priority","label":"Fast"}]}]}]});
        describe_live_options(&mut catalog);
        let shown = session_model_snapshot(&store, sid, catalog.clone());
        for key in ["model", "modelLabel", "effort", "effortLabel", "serviceTier", "params"] {
            assert_eq!(shown[key], catalog[key], "{key}");
        }
        assert_eq!(shown["applied"], false, "No client thread is bound yet");
        assert_eq!(shown["pending"], false);
        assert_eq!(preferred_settings(&store, sid), ("".into(), "".into(), "".into()));
        assert!(!model_options_match(&shown, "", "model-a", "high", "priority"));
        let cached = cached_catalog(Some(&(Instant::now(), catalog.clone())), Duration::from_secs(60)).unwrap();
        let cached_shown = session_model_snapshot(&store, sid, cached.clone());
        assert_eq!(cached_shown["modelLabel"], "Model A");
        assert_eq!(cached_shown["source"], "cached");
        assert_eq!(cached_shown["note"], cached["note"], "Cached settings must remain identifiable");
        store.mutate_sessions(|sessions| {
            let row = sessions.sessions.iter_mut().find(|row| row.id == sid).unwrap();
            row.extra.insert("preferredModel".into(), json!("model-b"));
            row.extra.insert("chatgptPendingModelOptions".into(), json!(true));
        }).unwrap();
        let selected = session_model_snapshot(&store, sid, catalog.clone());
        assert_eq!(selected["model"], "model-b", "Explicit selection takes precedence over the live picker");
        assert_eq!(selected["pending"], true);
        store.mutate_sessions(|sessions| {
            let row = sessions.sessions.iter_mut().find(|row| row.id == sid).unwrap();
            row.extra.remove("preferredModel");
            row.extra.remove("chatgptPendingModelOptions");
            row.extra.insert("draft".into(), json!(false));
        }).unwrap();
        let historical = session_model_snapshot(&store, sid, catalog);
        assert_eq!(historical["model"], "", "Existing threads must not borrow another thread's settings");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn recorded_model_options_use_latest_complete_turn_context_only() {
        let path = std::env::temp_dir().join(format!("linger-recorded-model-{}-{}.jsonl", std::process::id(), crate::store::now_ms()));
        std::fs::write(&path, concat!(
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"old\",\"effort\":\"low\",\"service_tier\":\"priority\"}}\n",
            "{\"type\":\"response_item\",\"payload\":{\"model\":\"unrelated\"}}\n",
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"model-a\",\"effort\":\"high\"}}\n",
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"unfinished\"}}"
        )).unwrap();
        assert_eq!(read_recorded_model_options(&path, "thread-a").unwrap(),
            json!({"model":"model-a","effort":"high","serviceTier":""}));
        // A large log remains bounded and ignores its truncated leading line.
        let mut bytes = vec![b'x'; 4 * 1024 * 1024 + 100];
        bytes.extend_from_slice(b"\n{\"type\":\"turn_context\",\"payload\":{\"model\":\"model-b\",\"reasoning_effort\":\"max\",\"service_tier\":\"priority\"}}\n");
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(read_recorded_model_options(&path, "thread-a").unwrap(),
            json!({"model":"model-b","effort":"max","serviceTier":"priority"}));
        std::fs::write(&path, "{\"type\":\"event_msg\",\"payload\":{\"model\":\"wrong\"}}\n").unwrap();
        assert!(read_recorded_model_options(&path, "thread-a").is_none());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn recorded_model_options_survive_a_reply_larger_than_the_old_tail_limit() {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!("linger-long-model-{}-{}.jsonl", std::process::id(), crate::store::now_ms()));
        let applied = json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"thread-a",
            "thread_settings":{"model":"model-a","reasoning_effort":"max","service_tier":"priority"}}});
        let turn = json!({"type":"turn_context","payload":{"model":"model-a","effort":"max"}});
        let mut bytes = format!("{applied}\n{turn}\n{{\"type\":\"response_item\",\"payload\":{{\"output\":\"").into_bytes();
        bytes.extend(std::iter::repeat(b'x').take(5 * 1024 * 1024));
        bytes.extend_from_slice(b"\"}}\n");
        // Multiple small records also push a context outside the old tail.
        for _ in 0..70_000 { bytes.extend_from_slice(b"{\"type\":\"response_item\",\"payload\":{\"type\":\"tool_output\"}}\n"); }
        std::fs::write(&path, &bytes).unwrap();
        let expected = json!({"model":"model-a","effort":"max","serviceTier":"priority"});
        assert_eq!(read_recorded_model_options(&path, "thread-a"), Some(expected.clone()));
        assert_eq!(read_recorded_model_options(&path, "thread-a"), Some(expected), "Unchanged logs reuse their own cached evidence");
        assert_eq!(read_recorded_model_options(&path, "thread-b").unwrap()["serviceTier"], "", "The cache must include thread identity");
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        write!(file, "{}", json!({"type":"turn_context","payload":{"model":"unfinished"}})).unwrap();
        drop(file);
        assert_eq!(read_recorded_model_options(&path, "thread-a").unwrap()["model"], "model-a", "Partial appended records stay invisible");
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"\n").unwrap();
        drop(file);
        assert_eq!(read_recorded_model_options(&path, "thread-a").unwrap(),
            json!({"model":"unfinished","effort":"","serviceTier":""}), "A completed newer context invalidates old cache and speed");
        std::fs::write(&path, format!("{turn}\n")).unwrap();
        assert_eq!(read_recorded_model_options(&path, "thread-a").unwrap()["serviceTier"], "", "Truncation cannot keep an obsolete priority setting");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn recorded_model_options_handle_chunk_edges_and_same_size_rewrites() {
        let path = std::env::temp_dir().join(format!("linger-model-chunks-{}-{}.jsonl", std::process::id(), crate::store::now_ms()));
        for padding in [64 * 1024 - 3, 64 * 1024, 64 * 1024 + 7] {
            let mut bytes = b"{\"type\":\"turn_context\",\"payload\":{\"model\":\"model-a\",\"effort\":\"high\",\"service_tier\":\"standard\"}}\n".to_vec();
            bytes.extend(std::iter::repeat(b'x').take(padding));
            bytes.push(b'\n');
            std::fs::write(&path, &bytes).unwrap();
            assert_eq!(read_recorded_model_options(&path, "thread-a").unwrap()["model"], "model-a");
            std::thread::sleep(Duration::from_millis(2));
            let bytes = String::from_utf8(bytes).unwrap().replace("model-a", "model-b");
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(read_recorded_model_options(&path, "thread-a").unwrap()["model"], "model-b", "A same-length rewrite invalidates cached evidence");
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn recorded_speed_uses_exact_thread_settings_before_or_after_turn_context() {
        let path = std::env::temp_dir().join(format!("linger-recorded-speed-{}-{}.jsonl", std::process::id(), crate::store::now_ms()));
        let turn = json!({"type":"turn_context","payload":{"model":"model-a","effort":"max"}});
        let applied = |thread: &str, tier: Value| json!({"type":"event_msg","payload":{
            "type":"thread_settings_applied","thread_id":thread,
            "thread_settings":{"model":"model-a","reasoning_effort":"max","service_tier":tier}}});
        let read = |records: Vec<Value>| {
            let bytes = records.iter().map(|record| format!("{record}\n")).collect::<String>();
            std::fs::write(&path, bytes).unwrap();
            read_recorded_model_options(&path, "thread-a").unwrap()
        };
        for records in [vec![turn.clone(), applied("thread-a", json!("priority"))],
            vec![applied("thread-a", json!("priority")), turn.clone(), turn.clone()]] {
            assert_eq!(read(records), json!({"model":"model-a","effort":"max","serviceTier":"priority"}));
        }
        for tier in [json!("default"), Value::Null, json!("standard")] {
            assert_eq!(read(vec![turn.clone(), applied("thread-a", tier)])["serviceTier"], "standard");
        }
        assert_eq!(read(vec![applied("thread-a", json!("priority")),
            applied("thread-a", json!("default")), turn.clone()])["serviceTier"], "standard",
            "Switching back to standard cannot revive the previous priority setting");
        assert_eq!(read(vec![applied("parent-thread", json!("priority")), turn.clone()])["serviceTier"], "",
            "Forked logs must not borrow the parent's applied settings");
        assert_eq!(read(vec![applied("thread-a", json!("priority")),
            json!({"type":"turn_context","payload":{"model":"model-b","effort":"low"}}), turn.clone()])["serviceTier"], "",
            "A model change is a barrier to old speed evidence");
        assert_eq!(read(vec![applied("thread-a", json!("priority")),
            json!({"type":"turn_context","payload":{"model":"model-a","service_tier":"standard"}}), turn.clone()])["serviceTier"], "",
            "An older explicit turn speed is not a current selection");
        let mut missing = applied("thread-a", json!("priority"));
        missing["payload"]["thread_settings"].as_object_mut().unwrap().remove("service_tier");
        assert_eq!(read(vec![applied("thread-a", json!("priority")), missing, turn.clone()])["serviceTier"], "",
            "An absent field stays unknown, distinct from an explicit null default");
        std::fs::write(&path, format!("{turn}\n{}", applied("thread-a", json!("priority")))).unwrap();
        assert_eq!(read_recorded_model_options(&path, "thread-a").unwrap()["serviceTier"], "",
            "An incomplete settings record is ignored");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn recorded_model_display_uses_own_settings_and_catalog_labels_only() {
        let catalog = json!({"ok":true,"engine":"chatgpt","threadId":"another-thread",
            "localThreadId":"another-local","model":"other","effort":"low",
            "serviceTier":"priority","cached":true,"modelSelectionDisabled":true,
            "models":[{"id":"model-a","label":"Model A","efforts":[{"id":"high","label":"高"}],
                "params":[{"id":"serviceTier","values":[{"value":"priority","label":"Fast"}]}]}]});
        let shown = with_recorded_model_options(catalog.clone(), &json!({"model":"model-a","effort":"high"}));
        assert_eq!(shown["modelLabel"], "Model A");
        assert_eq!(shown["effortLabel"], "高");
        assert_eq!(shown["serviceTier"], "", "Unknown speed must not inherit another thread's tier");
        assert_eq!(shown["serviceTierLabel"], "速度未确认", "Missing evidence stays visible without guessing a speed");
        assert_eq!(shown["params"], json!([]));
        assert_eq!(shown["source"], "recorded");
        assert_eq!(shown["applied"], false);
        assert_eq!(shown["pending"], false);
        for key in ["threadId", "localThreadId", "cached", "modelSelectionDisabled"] {
            assert!(shown.get(key).is_none(), "{key}");
        }
        let offline = with_recorded_model_options(json!({"ok":true,"engine":"chatgpt","models":[],
            "catalogError":"ChatGPT 调试连接不可用（本机端口 9334）"}),
            &json!({"model":"model-offline","effort":"max","serviceTier":"priority"}));
        assert_eq!(offline["modelLabel"], "model-offline");
        assert_eq!(offline["effortLabel"], "max");
        assert_eq!(offline["serviceTierLabel"], "Fast");
        assert_eq!(offline["catalogError"], "ChatGPT 调试连接不可用（本机端口 9334）",
            "Historical settings must not hide the catalog connection failure");
    }

    #[test]
    fn model_preferences_require_an_available_model_and_do_not_borrow_another_threads_selection() {
        let catalog = json!({"ok": true, "model": "active-other-thread", "models": [{"id": "A"}, {"id": "B"}]});
        assert!(validate_model(&catalog, "A").is_ok());
        assert!(validate_model(&catalog, "").is_ok());
        assert!(validate_model(&catalog, "missing").is_err());
        assert_eq!(with_preferred_model(catalog.clone(), "B")["model"], "B");
        let unknown = with_preferred_model(catalog, "");
        assert_eq!(unknown["model"], "");
        assert_eq!(unknown["modelLabel"], "", "Missing evidence must not produce an inheritance placeholder");
        let expression = send_expression("thread", "hi", &[], SendOrigin::Phone, "thread", "A\"\\\n", "high", "priority", "");
        assert!(expression.contains("model: \"A\\\"\\\\\\n\""));
        assert!(expression.contains("effort: \"high\", serviceTier: \"priority\""));
    }

    #[test]
    fn first_send_carries_exact_project_directory_and_project_failures_are_actionable() {
        for origin in [SendOrigin::Desktop, SendOrigin::Phone] {
            let cwd = "C:\\work\\同名项目\\quote\"folder";
            let expression = send_expression("draft-project", "first prompt", &[], origin, "new", "", "", "", cwd);
            assert!(expression.contains(&format!("cwd: {}", js_string(cwd))));
            assert!(expression.contains("focus: \"new\""));
            for reason in ["project-not-found", "project-ambiguous", "project-create-unavailable", "project-not-selected"] {
                let error = interpret_send_result(&json!({"ok": false, "reason": reason}), origin).unwrap_err();
                assert!(error.contains("项目目录"));
                assert!(error.contains("本次内容未发送，草稿已保留"));
            }
        }
    }

    #[test]
    fn model_options_validate_capabilities_and_round_trip_preferences() {
        let catalog = json!({ "models": [{ "id": "model-a", "label": "Model A",
            "efforts": [{"id": "high", "label": "高"}],
            "params": [{"id": "serviceTier", "values": [{"value": "standard"}, {"value": "priority"}]}]
        }, {"id": "model-b", "efforts": [], "params": []}] });
        assert!(validate_options(&catalog, "model-a", "high", "priority").is_ok());
        assert!(validate_options(&catalog, "model-a", "ultra", "priority").is_err());
        assert!(validate_options(&catalog, "model-b", "high", "").is_err());
        assert!(validate_options(&catalog, "model-b", "", "priority").is_err());
        assert!(validate_options(&catalog, "model-a", "", "unknown").is_err());
        assert_eq!(resolved_options(&catalog, "Model A", "", ""),
            ("model-a".into(), "high".into(), "standard".into()));
        let mut shown = with_preferred_model(catalog, "model-a");
        apply_option_snapshot(&mut shown, "high", "priority");
        assert_eq!(shown["effortLabel"], "高");
        assert_eq!(shown["params"], json!([{"id": "serviceTier", "value": "priority"}]));
    }

    #[test]
    fn chatgpt_project_model_preferences_survive_an_occupied_desktop() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-project-model-"));
        let store = Store::load(dir.clone());
        let catalog = json!({"ok":true,"source":"desktop","threadId":"other-thread",
            "model":"other-model","effort":"low","serviceTier":"standard",
            "models":[{"id":"model-a","label":"Model A",
                "efforts":[{"id":"high","label":"高"}],
                "params":[{"id":"serviceTier","values":[{"value":"priority","label":"Fast"}]}]}]});
        let params = json!([{"id":"serviceTier","value":"priority"}]);
        for (sid, thread, draft) in [("chatgpt-project-draft", "", true), ("chatgpt-bound-settings", "bound-thread", false)] {
            seed_session(&store, sid, "C:/project", "", thread, draft).unwrap();
            let applied = std::cell::Cell::new(false);
            let result = set_model_options_using(&store, sid, "model-a", "high", Some(&params),
                || Ok(catalog.clone()), |id, target, model, effort, tier| {
                    applied.set(true);
                    assert_eq!(id, sid);
                    assert_eq!(target, thread);
                    assert_eq!(preferred_settings(&store, id), (model.into(), effort.into(), tier.into()),
                        "Preferences must be persisted before attempting any desktop claim");
                    if target.is_empty() {
                        // Uses the real draft application path without touching a desktop.
                        apply_model_options_to_thread(id, target, model, effort, tier)
                    } else {
                        Err("ChatGPT 窗口正在被开发小组独占，请先在开发小组中暂停或停止并等待释放".into())
                    }
                }).unwrap();
            assert!(applied.get());
            assert_eq!(result["ok"], true);
            assert_eq!(result["model"], "model-a");
            assert_eq!(result["effort"], "high");
            assert_eq!(result["params"], params);
            assert_eq!(result["source"], "saved");
            assert_eq!(result["applied"], false);
            assert_eq!(result["pending"], true);
            if draft { assert_eq!(result["pendingReason"], "no-thread"); }
            assert!(has_unapplied_model_options(&store, sid));
        }
        drop(store);
        let restored = Store::load(dir.clone());
        for sid in ["chatgpt-project-draft", "chatgpt-bound-settings"] {
            assert_eq!(preferred_settings(&restored, sid), ("model-a".into(), "high".into(), "priority".into()));
            assert!(has_unapplied_model_options(&restored, sid));
            assert!(set_model_options_using(&restored, sid, "unavailable", "high", Some(&params),
                || Ok(catalog.clone()), |_, _, _, _, _| panic!("Invalid settings must not reach the desktop")).is_err());
            assert_eq!(preferred_settings(&restored, sid), ("model-a".into(), "high".into(), "priority".into()));
        }
        drop(restored);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn live_model_verification_requires_exact_thread_and_complete_requested_options() {
        let catalog = json!({"ok":true,"threadId":"backend-thread",
            "localThreadId":"local:client-new-thread:local-key", "model":"model-a",
            "effort":"high", "serviceTier":"priority"});
        for thread in ["backend-thread", "local-key", "local:local-key", "local:client-new-thread:local-key"] {
            assert!(catalog_matches_thread(&catalog, thread), "{thread}");
            assert!(model_options_match(&catalog, thread, "model-a", "high", "priority"));
        }
        for thread in ["", "unrelated-thread", "backend-thread-suffix"] {
            assert!(!catalog_matches_thread(&catalog, thread), "{thread}");
            assert!(!model_options_match(&catalog, thread, "model-a", "high", "priority"));
        }
        assert!(!model_options_match(&catalog, "backend-thread", "model-b", "high", "priority"));
        assert!(!model_options_match(&catalog, "backend-thread", "model-a", "low", "priority"));
        assert!(!model_options_match(&catalog, "backend-thread", "model-a", "high", "standard"));
        assert!(!model_options_match(&json!({"ok":false,"threadId":"backend-thread"}), "backend-thread", "", "", ""));
        assert!(!catalog_matches_thread(&json!({"threadId":"","localThreadId":""}), "backend-thread"));
    }

    #[test]
    fn offline_model_save_persists_intent_without_connecting_and_next_send_reapplies_it() {
        let _lock = test_transport_lock();
        let dir = std::env::temp_dir().join(format!("linger-offline-model-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let sid = "chatgpt-offline-model";
        seed_session(&store, sid, "C:/work", "thread-offline", "", false).unwrap();
        let prior = MODEL_CATALOG.lock().unwrap().replace((Instant::now(), json!({
            "ok":true,"engine":"chatgpt","source":"desktop","models":[{
                "id":"model-a","label":"Model A","efforts":[{"id":"high","label":"高"}],
                "params":[{"id":"serviceTier","values":[{"value":"priority","label":"Fast"}]}]
            }]
        })));
        // No desktop exists for this thread. A successful return must come
        // solely from durable persistence, not a live apply acknowledgement.
        let result = save_model_options(&store, sid, "model-a", "high",
            Some(&json!([{"id":"serviceTier","value":"priority"}])));
        *MODEL_CATALOG.lock().unwrap() = prior;
        let result = result.unwrap();
        assert_eq!(result["pendingReason"], "session-offline");
        assert_eq!(result["pending"], true);
        assert_eq!(result["applied"], false);
        drop(store);
        let restored = Store::load(dir.clone());
        assert_eq!(model_options_for_send(&restored, sid, false),
            (true, ("model-a".into(), "high".into(), "priority".into())));
        drop(restored);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_applied_picker_restart_keeps_later_desktop_edits_and_does_not_clear_new_settings() {
        let dir = std::env::temp_dir().join(format!("linger-desktop-edit-after-picker-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let sid = "chatgpt-picker-restart";
        seed_session(&store, sid, "C:/work", "", "", false).unwrap();
        store.mutate_sessions(|sessions| {
            let session = sessions.sessions.iter_mut().find(|session| session.id == sid).unwrap();
            session.extra.insert("preferredModel".into(), json!("model-a"));
            session.extra.insert("preferredEffort".into(), json!("high"));
            session.extra.insert("preferredServiceTier".into(), json!("priority"));
            session.extra.insert("chatgptPendingModelTurnRestart".into(), json!(true));
        }).unwrap();
        // A was applied earlier; the desktop now owns B. A restart is still
        // needed for the old MCP turn, but no saved picker values should be sent.
        let (reapply, captured) = model_options_for_send(&store, sid, false);
        assert!(!reapply, "Restarting a turn must preserve the actual desktop picker");
        let expression = send_expression("thread", "next", &[], SendOrigin::Phone, "thread", "", "", "", "");
        assert!(expression.contains("model: \"\", effort: \"\", serviceTier: \"\""));
        assert_eq!(captured, ("model-a".into(), "high".into(), "priority".into()));
        store.mutate_sessions(|sessions| {
            let session = sessions.sessions.iter_mut().find(|session| session.id == sid).unwrap();
            acknowledge_model_turn_restart(session, &captured.0, &captured.1, &captured.2);
        }).unwrap();
        assert!(!has_pending_model_options(&store, sid), "An accepted new turn retires the restart");
        store.mutate_sessions(|sessions| {
            let session = sessions.sessions.iter_mut().find(|session| session.id == sid).unwrap();
            session.extra.insert("chatgptPendingModelTurnRestart".into(), json!(true));
            session.extra.insert("chatgptPendingModelOptions".into(), json!(true));
            acknowledge_model_turn_restart(session, &captured.0, &captured.1, &captured.2);
            assert!(has_option_flag(session, "chatgptPendingModelOptions"));
            assert!(has_option_flag(session, "chatgptPendingModelTurnRestart"));
        }).unwrap();
        assert_eq!(model_options_for_send(&store, sid, false), (true, captured.clone()),
            "A newer unapplied request still applies its saved values");
        store.mutate_sessions(|sessions| {
            let session = sessions.sessions.iter_mut().find(|session| session.id == sid).unwrap();
            session.extra.remove("chatgptPendingModelOptions");
            session.extra.insert("preferredModel".into(), json!("model-c"));
            acknowledge_model_turn_restart(session, &captured.0, &captured.1, &captured.2);
            assert!(has_option_flag(session, "chatgptPendingModelTurnRestart"), "Do not acknowledge a newer selection");
        }).unwrap();
        assert!(model_options_for_send(&store, sid, true).0, "New drafts still use their explicit preferences");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn verified_live_snapshot_preserves_desktop_speed_and_reports_applied_truth() {
        let mut catalog = json!({"ok":true,"source":"desktop","sourceRevision":2,
            "threadId":"backend-thread","model":"model-a","effort":"high","serviceTier":"priority",
            "applied":false,"pending":true,"models":[{"id":"model-a","label":"Model A",
            "efforts":[{"id":"high","label":"高"}], "params":[{"id":"serviceTier","values":[
                {"value":"standard","label":"标准速度"},
                {"value":"priority","label":"Fast · 1.5x speed","speedMultiplier":1.5}
            ]}]}]});
        describe_live_options(&mut catalog);
        assert_eq!(catalog["source"], "desktop");
        assert_eq!(catalog["sourceRevision"], 2);
        assert_eq!(catalog["threadId"], "backend-thread");
        assert_eq!(catalog["modelLabel"], "Model A");
        assert_eq!(catalog["effortLabel"], "高");
        assert_eq!(catalog["serviceTierLabel"], "Fast · 1.5x speed");
        assert_eq!(catalog["params"], json!([{"id":"serviceTier","value":"priority"}]));
        assert_eq!(catalog["applied"], true);
        assert_eq!(catalog["pending"], false);
        assert!(catalog["note"].as_str().unwrap().contains("客户端当前"));
    }

    #[test]
    fn applied_composer_options_preserve_turn_restart_without_claiming_unapplied_settings() {
        let dir = std::env::temp_dir().join(format!("linger-options-restart-{}-{}", std::process::id(), crate::store::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        let sid = "chatgpt-options-restart";
        store.op_upsert_empty_session(sid).unwrap();
        store.mutate_sessions(|sessions| {
            let session = sessions.sessions.iter_mut().find(|row| row.id == sid).unwrap();
            session.extra.insert("preferredModel".into(), json!("model-a"));
            session.extra.insert("preferredEffort".into(), json!("high"));
            session.extra.insert("preferredServiceTier".into(), json!("priority"));
            session.extra.insert("chatgptPendingModelTurnRestart".into(), json!(true));
        }).unwrap();
        assert!(has_pending_model_options(&store, sid), "An old MCP turn must restart under the applied model");
        assert!(!has_unapplied_model_options(&store, sid), "Desktop settings already verified must read as applied");
        store.mutate_sessions(|sessions| {
            let session = sessions.sessions.iter_mut().find(|row| row.id == sid).unwrap();
            acknowledge_model_options(session, "model-a", "low", "priority");
        }).unwrap();
        assert!(has_pending_model_options(&store, sid), "A coerced or stale combination cannot acknowledge the restart");
        store.mutate_sessions(|sessions| {
            let session = sessions.sessions.iter_mut().find(|row| row.id == sid).unwrap();
            acknowledge_model_options(session, "model-a", "high", "priority");
        }).unwrap();
        assert!(!has_pending_model_options(&store, sid));
        assert!(!has_unapplied_model_options(&store, sid));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn test_transport_lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_TRANSPORT_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn cold_send_does_not_fall_through_to_cursor_false() {
        let _lock = test_transport_lock();
        super::test_block_transport(true);
        crate::platforms::acp_cli::test_block_transport(true);
        let dir = std::env::temp_dir().join(format!(
            "linger-route-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        let wait = WaitState::default();
        let bridge = crate::autochat::LingerBridge::default();
        for id in [
            "chatgpt-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        ] {
            store.op_upsert_empty_session(id).unwrap();
            let result = crate::commands::resolve_or_resume_and_append(
                &store,
                &wait,
                &bridge,
                id,
                "hi".into(),
                Vec::new(),
            );
            assert!(
                result.is_err(),
                "{id} 不应落到 Cursor 的 false: {result:?}"
            );
        }
        let sid = "mcp-777-1";
        store.op_upsert_empty_session(sid).unwrap();
        store.mutate_sessions(|sessions| {
            let row = sessions.sessions.iter_mut().find(|row| row.id == sid).unwrap();
            row.extra.insert("platform".into(), json!("chatgpt"));
            row.extra.insert("chatgptThreadId".into(), json!("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        }).unwrap();
        assert_eq!(page_thread_of(&store, sid), "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        let model_error = crate::commands::session_model_json(&store, &bridge, sid).unwrap_err();
        assert!(model_error.contains("ChatGPT 传输已关闭"), "{model_error}");
        let set_error = crate::commands::set_session_model_json(&store, &bridge, sid, "", "", false, None).unwrap_err();
        assert!(set_error.contains("ChatGPT 传输已关闭"), "{set_error}");
        let send_error = crate::commands::resolve_phone_reply(&store, &wait, &bridge, sid, "hi".into(), vec![]).unwrap_err();
        assert!(super::super::chatgpt_lifecycle::blocked(&send_error), "{send_error}");
        assert!(crate::commands::set_owned_session_mode(&store, sid, "plan").unwrap_err().contains("没有接入会话模式"));
        store.mutate_sessions(|sessions| {
            let row = sessions.sessions.iter_mut().find(|row| row.id == sid).unwrap();
            for (key, value) in [("preferredModel", "model-a"), ("preferredModelLabel", "Model A"),
                ("preferredEffort", "high"), ("preferredEffortLabel", "高"),
                ("preferredServiceTier", "priority"), ("preferredServiceTierLabel", "Fast · 2x")] {
                row.extra.insert(key.into(), json!(value));
            }
        }).unwrap();
        let saved = model_snapshot(&store, sid).unwrap();
        assert_eq!(saved["modelLabel"], "Model A");
        assert_eq!(saved["effortLabel"], "高");
        assert_eq!(saved["serviceTierLabel"], "Fast", "Saved fallback cannot revive a stale 2x label");
        assert_eq!(saved["source"], "saved");
        assert_eq!(saved["applied"], false);
        assert_eq!(saved["params"][0]["value"], "priority");
        remember_page_thread(&store, sid, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        assert_eq!(page_thread_of(&store, sid), "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        remember_page_thread(&store, sid, "11111111-2222-3333-4444-555555555555");
        assert_eq!(page_thread_of(&store, sid), "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "A late acknowledgement cannot move this conversation to another confirmed owner");
        for missing in [Value::Null, json!(""), json!("   ")] {
            store.mutate_sessions(|sessions| {
                let row = sessions.sessions.iter_mut().find(|row| row.id == sid).unwrap();
                row.extra.insert("chatgptThreadId".into(), missing.clone());
            }).unwrap();
            assert_eq!(page_thread_of(&store, sid), "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
        }
        super::test_block_transport(false);
        crate::platforms::acp_cli::test_block_transport(false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prefix_is_not_a_cursor_or_grok_id() {
        let id = "chatgpt-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        assert!(is_chatgpt_id(id));
        assert!(!crate::platforms::is_grok_id(id));
        assert!(!crate::platforms::is_grok_bot_id(id));
        assert!(!crate::cursor_identity::looks_like_composer_id(id));
    }

    fn stop_wait_request(request_id: &str, session_id: &str) -> crate::wait::WaitRequest {
        crate::wait::WaitRequest::from_frame(&json!({"payload": {
            "requestId": request_id, "sessionId": session_id, "message": "waiting"
        }}))
    }

    #[test]
    fn waiting_stop_interrupts_the_owner_before_cancelling_only_its_session() {
        let _lock = test_transport_lock();
        for stale_reader in [false, true] {
            let wait = WaitState::default();
            let id = "chatgpt-stop-waiting-local";
            let other = "chatgpt-stop-waiting-other";
            wait.enqueue(stop_wait_request("local-wait", id), None, None);
            wait.enqueue(stop_wait_request("other-wait", other), None, None);
            if stale_reader { test_set_generating(id, true); }
            let out = stop_with_controls(&wait, id,
                || {
                    assert_eq!(wait.pending_request_ids(id), vec!["local-wait"], "interrupt before returning the MCP cancellation");
                    Ok(json!({"ok":true,"remoteConfirmed":true}))
                }).unwrap();
            assert_eq!(out["remoteConfirmed"], true);
            assert!(wait.pending_request_ids(id).is_empty());
            assert_eq!(wait.pending_request_ids(other), vec!["other-wait"]);
            assert!(!wait.is_replying(id));
            assert!(!is_generating(id));
            wait.enqueue(stop_wait_request("unwanted-renewal", id), None, None);
            assert!(wait.pending_request_ids(id).is_empty(), "a stopped wait cannot renew itself");
            mark_generating(id, false);
        }
    }

    #[test]
    fn model_wait_without_an_mcp_connection_still_interrupts_the_owner() {
        let _lock = test_transport_lock();
        let wait = WaitState::default();
        let id = "chatgpt-stop-model-wait";
        assert!(wait.note_model_wait_open(id));
        let out = stop_with_controls(&wait, id,
            || Ok(json!({"ok":true,"remoteConfirmed":true}))).unwrap();
        assert_eq!(out["remoteConfirmed"], true);
        assert!(!wait.model_wait_pending(id));
        assert!(!wait.note_model_wait_open(id), "explicit stop suppresses a new wait");
    }

    #[test]
    fn idle_stop_does_not_need_a_desktop_connection_or_lock() {
        let _lock = test_transport_lock();
        let out = stop_with_controls(&WaitState::default(), "chatgpt-stop-idle-local",
            || panic!("an idle stop must not claim the desktop")).unwrap();
        assert_eq!(out["skipped"], true);
    }

    #[test]
    fn active_stop_preserves_state_until_the_desktop_acknowledges() {
        let _lock = test_transport_lock();
        let wait = WaitState::default();
        let id = "chatgpt-stop-active-ack";
        test_set_generating(id, true);
        wait.start_replying_from_user(id, id);
        let err = stop_with_controls(&wait, id, || Err("desktop-busy".into())).unwrap_err();
        assert_eq!(err, "desktop-busy");
        assert!(is_generating(id));
        assert!(wait.is_replying(id));
        assert!(!wait.should_suppress_background_resume(id, crate::store::now_ms()));
        assert!(stop_with_controls(&wait, id, || Ok(json!({"ok":false}))).is_err());
        assert!(is_generating(id));
        assert!(wait.is_replying(id));
        assert!(stop_with_controls(&wait, id, || Ok(json!({"ok":true,"remoteConfirmed":false}))).is_err());
        assert!(wait.is_replying(id));
        let out = stop_with_controls(&wait, id, || Ok(json!({"ok":true,"remoteConfirmed":true}))).unwrap();
        assert_eq!(out["ok"], true);
        assert!(!is_generating(id));
        assert!(!wait.is_replying(id));
        assert!(wait.should_suppress_background_resume(id, crate::store::now_ms()));
        mark_generating(id, false);
    }

    #[test]
    fn ingress_only_reply_and_wait_failure_do_not_report_a_false_stop() {
        let _lock = test_transport_lock();
        let wait = WaitState::default();
        let id = "chatgpt-stop-ingress-only";
        wait.start_replying_from_user(id, id);
        assert!(!is_generating(id));
        assert!(stop_with_controls(&wait, id, || Err("owner-offline".into())).is_err());
        assert!(wait.is_replying(id));
        wait.enqueue(stop_wait_request("still-waiting", id), None, None);
        assert!(stop_with_controls(&wait, id, || Err("owner-offline".into())).is_err());
        assert_eq!(wait.pending_request_ids(id), vec!["still-waiting"]);
        assert!(!wait.blocks_new_wait(id));
        stop_with_controls(&wait, id, || Ok(json!({"ok":true,"remoteConfirmed":true}))).unwrap();
        assert!(wait.pending_request_ids(id).is_empty());
    }

    #[test]
    fn disconnected_stop_preserves_a_generating_session_until_confirmed() {
        let _lock = test_transport_lock();
        test_block_transport(true);
        let wait = WaitState::default();
        let id = "chatgpt-stop-port";
        test_set_generating(id, true);
        let error = stop(&wait, id).unwrap_err();
        assert!(error.contains("尚未确认停止"));
        assert!(is_generating(id));
        mark_generating(id, false);
        let idle = stop(&wait, "chatgpt-stop-idle").expect("空闲");
        assert_eq!(idle["skipped"], true);
        test_block_transport(false);
    }

    #[test]
    fn background_reply_watchers_do_not_hold_the_shared_send_window() {
        let _lock = test_transport_lock();
        let first = try_claim_window("chatgpt-background-a").expect("first submission");
        begin_reply_watch("chatgpt-background-a", first);
        release_window_token(first);
        assert!(watch_token_is("chatgpt-background-a", first));
        assert!(window_claim_blocks_relaunch(), "active replies still protect the client from relaunch");

        let second = try_claim_window("chatgpt-background-b").expect("another conversation can submit during the first reply");
        begin_reply_watch("chatgpt-background-b", second);
        assert!(try_claim_window("chatgpt-background-c").is_none(), "submissions themselves remain serialized");
        release_window_token(second);
        assert!(watch_token_is("chatgpt-background-a", first));
        assert!(watch_token_is("chatgpt-background-b", second));
        assert!(finish_reply_watch("chatgpt-background-a", first));
        assert!(is_generating("chatgpt-background-b"), "finishing one reply must not finish another");
        assert!(finish_reply_watch("chatgpt-background-b", second));
        assert!(!window_claim_blocks_relaunch());
    }

    #[test]
    fn an_earlier_completion_cannot_retire_a_new_reply_watch() {
        let _lock = test_transport_lock();
        let id = "chatgpt-completion-cutoff";
        mark_generating(id, true);
        let since = generating_set().lock().unwrap().get(id).unwrap().since;
        assert_eq!(retire_completed_reply_watch(id, since - 1), None);
        assert!(is_generating(id));
        assert_eq!(retire_completed_reply_watch(id, since), Some(true));
        assert!(!is_generating(id));
        assert_eq!(retire_completed_reply_watch(id, since), Some(false));
    }

    #[test]
    fn a_cancelled_reply_watcher_cannot_finish_a_newer_turn() {
        let _lock = test_transport_lock();
        let first = try_claim_window("chatgpt-reused-watch").unwrap();
        begin_reply_watch("chatgpt-reused-watch", first);
        release_window_token(first);
        cancel_reply_watch("chatgpt-reused-watch");
        assert!(!is_generating("chatgpt-reused-watch"));
        assert!(watch_token_is("chatgpt-reused-watch", first), "cancellation still allows its owner to clean up");
        assert!(!window_claim_blocks_relaunch());
        let next = try_claim_window("chatgpt-reused-watch").unwrap();
        begin_reply_watch("chatgpt-reused-watch", next);
        release_window_token(next);
        assert!(!watch_token_is("chatgpt-reused-watch", first));
        assert!(!finish_reply_watch("chatgpt-reused-watch", first));
        assert!(watch_token_is("chatgpt-reused-watch", next));
        assert!(is_generating("chatgpt-reused-watch"));
        assert!(finish_reply_watch("chatgpt-reused-watch", next));
    }

    #[test]
    fn a_stale_watch_does_not_clear_a_later_window_claim() {
        let _lock = test_transport_lock();
        assert!(!window_claim_blocks_relaunch());
        let first = try_claim_window("chatgpt-claim-a").expect("claim a");
        assert!(window_claim_blocks_relaunch());
        assert!(claim_token_is(first));
        assert!(try_claim_window("chatgpt-claim-b").is_none());
        release_owned_window("chatgpt-claim-a");
        assert!(!claim_token_is(first));
        let second = try_claim_window("chatgpt-claim-b").expect("claim b");
        assert!(claim_token_is(second));
        assert!(!claim_token_is(first));
        release_window_token(first);
        assert!(try_claim_window("chatgpt-claim-c").is_none());
        release_window_token(second);
        let third = try_claim_window("chatgpt-claim-c").expect("claim c");
        release_window_token(third);
        assert!(try_claim_window("chatgpt-claim-d").is_some());
        release_owned_window("chatgpt-claim-d");
        assert!(!window_claim_blocks_relaunch());
    }

    #[test]
    fn a_fresh_spawn_is_still_starting_until_the_port_window_ends() {
        note_spawn();
        assert!(spawn_still_starting());
        *LAST_SPAWN.lock().expect("spawn") = Instant::now().checked_sub(Duration::from_secs(21));
        assert!(!spawn_still_starting());
        *LAST_SPAWN.lock().expect("spawn") = None;
    }

    #[test]
    fn an_ipv6_only_debug_port_is_already_running() {
        let listener = std::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, 0)).unwrap();
        assert!(port_open(listener.local_addr().unwrap().port()));
    }

    #[test]
    fn an_existing_or_unknown_window_is_never_started_again() {
        for running in [Ok(true), Err("process lookup failed".to_string())] {
            let result = start_official_window_if_absent(9334, || running, || {
                panic!("must preserve an existing or unconfirmed ChatGPT process");
            });
            assert!(result.is_err());
        }
        let mut launched = false;
        start_official_window_if_absent(9334, || Ok(false), || {
            launched = true;
            Ok(())
        }).unwrap();
        assert!(launched, "cold start remains available when no process exists");
    }

    #[test]
    #[ignore = "Read-only verification against an already-running local ChatGPT debug endpoint"]
    fn live_chatgpt_debug_connection_without_relaunch() {
        let port = cdp_port();
        assert!(port_open(port), "ChatGPT must already expose its debug endpoint");
        let targets = super::super::grok_bot_cdp::list_page_targets(port).unwrap();
        let page = pick_chatgpt_page(&targets).expect("main ChatGPT page");
        let value = super::super::grok_bot_cdp::eval_ws(&page.ws_url,
            "({ok: true, title: document.title, url: location.href})").unwrap();
        assert_eq!(value["ok"], true);
        println!("ChatGPT CDP HTTP + WebSocket read-only verification passed on port {port}");
    }

    #[test]
    fn settled_thinking_has_a_positive_duration_and_open_tools_close() {
        let steps = vec![
            json!({"kind": "thinking", "title": "想一下", "thinkingDurationMs": 40}),
            json!({"kind": "thinking", "title": "还在想"}),
            json!({"kind": "tool", "title": "read_file", "status": "loading"}),
            json!({"kind": "tool", "title": "done_tool", "status": "completed"}),
        ];
        let bubbles = steps_to_bubbles(&steps);
        assert_eq!(bubbles[0]["thinkingDurationMs"], 40);
        assert!(bubbles[1].get("thinkingDurationMs").is_none());
        assert_eq!(bubbles[2]["tool"]["status"], "loading");
        let session_id = format!("chatgpt-steps-{}", crate::store::now_ms());
        page_steps()
            .lock()
            .expect("steps")
            .insert(session_id.clone(), bubbles);
        finish_open_steps(&session_id, true);
        let saved = page_steps()
            .lock()
            .expect("steps")
            .get(&session_id)
            .cloned()
            .expect("saved");
        assert_eq!(saved[1]["thinkingDurationMs"], 1);
        assert_eq!(saved[0]["thinkingDurationMs"], 40);
        assert_eq!(saved[2]["tool"]["status"], "cancelled");
        assert_eq!(saved[3]["tool"]["status"], "completed");
        forget_page_steps(&session_id);
        assert!(!page_steps().lock().expect("steps").contains_key(&session_id));
    }
}

#[cfg(test)]
mod environment_repair_tests {
    use super::{require_environment_repair, macos_main_pids};
    #[test]
    fn helpers_and_cli_do_not_prevent_restart_after_main_exits() {
        let helpers = "12 /Applications/ChatGPT.app/Contents/Frameworks/Codex (Renderer).app/Contents/MacOS/Codex (Renderer)\n13 /Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex\n14 /Applications/ChatGPT.app/Contents/Resources/cua_node/bin/node\n";
        assert!(macos_main_pids(helpers).is_empty());
        let running = format!("10 /Applications/ChatGPT.app/Contents/MacOS/ChatGPT\n{helpers}11 /Users/a/Applications/ChatGPT.app/Contents/MacOS/ChatGPT\n");
        assert_eq!(macos_main_pids(&running), vec![10, 11]);
        assert!(macos_main_pids("15 /Applications/Other.app/Contents/MacOS/ChatGPT\n0 /Applications/ChatGPT.app/Contents/MacOS/ChatGPT").is_empty());
    }
    #[test]
    fn running_client_requires_explicit_confirmation() {
        assert!(require_environment_repair(true, false, false, false).is_err());
        assert!(require_environment_repair(true, false, false, true).is_ok());
        assert!(require_environment_repair(false, false, false, false).is_ok());
    }
    #[test]
    fn active_work_and_disabled_relaunch_always_block_repair() {
        for running in [false, true] {
            for confirmed in [false, true] {
                assert!(require_environment_repair(running, true, false, confirmed).is_err());
                assert!(require_environment_repair(running, false, true, confirmed).is_err());
            }
        }
    }
}
