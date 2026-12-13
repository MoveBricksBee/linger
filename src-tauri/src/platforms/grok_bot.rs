//! Grok Bot **桌面端**旁路（Cursor / xAI 的 Electron 产品，非 `grok` CLI）。
//!
//! 桌面发送：CDP 聚焦 TipTap，`Input.insertText`，点击发送，会切到该 Agent。
//! 手机发送：页内 `sendJournal.sendPrompt({agentId, prompt, attachments})`，不深链、不点侧栏。
//! 图片在页内用 `desktop.stageAttachmentFile` 暂存；旧版才回退 `stageAttachmentPath`。
//! 不走会抢焦点的文件框。
//! 桌面回复镜像：窗口已经停在该 Agent 时读焦点 DOM，否则读
//! `transcript.snapshotsFor`，回复过程中不再深链把窗口拉回去。
//! 手机镜像始终看 `transcript.snapshotsFor`，不抢焦点。
//! **不是**官方本地 API / TCP bridge。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};

use crate::client_accounts::{managed::{self, Identity, Profile}, Client};
use crate::store::Store;

use super::grok_bot_cdp::{
    account_menu_action, activity_texts_after_user, assistant_texts_after_user, cdp_focus_agent, cdp_focused_agent_id,
    cdp_agent_running, cdp_http_up, cdp_interrupt_agent_run, cdp_list_agents, cdp_port, cdp_send_to_agent, cdp_silent_send,
    cdp_silent_transcript, cdp_transcript_snapshot, cdp_unreachable_message,
    cdp_capture_stop_run, cdp_desktop_journal_accepted, cdp_desktop_journal_send, cdp_forget_page_send,
    cdp_reloaded_journal_accepted, cdp_revoke_page_send, cdp_stop_pending_run, mirror_turn_finished_with_settle,
    validate_account_agent, BotAgentInfo, DesktopJournalReceipt, DesktopJournalSend, FallbackSendError, OutboundImage,
    NativeStopRun, TranscriptSnapshot, JOURNAL_UNKNOWN,
};
pub use super::grok_bot_cdp::CONTROL_CHANNEL;
#[cfg(test)]
pub use super::grok_bot_cdp::DEFAULT_CDP_PORT;

pub const GROK_BOT_SESSION_PREFIX: &str = "grokbot-";
pub const GROK_BOT_PLATFORM: &str = "grok-bot";
pub const GROK_BOT_CURSOR_ROUTE_ERROR: &str = "Grok Bot 会话必须走独立客户端适配，不能调用 Cursor 接口";
const STATUS_FILE_NAME: &str = "desktop-status.json";
const AGENTS_CACHE_FILE: &str = "linger-agents-cache.json";
pub const EXTRA_BOT_AGENT_ID: &str = "botAgentId";
pub const EXTRA_BOT_AGENT_NAME: &str = "botAgentName";
/// Sessions Linger created from the Bot roster. Replica import runs only on these,
/// so a pre-existing mixed session (no flag) is left untouched.
const EXTRA_REPLICA_SYNC: &str = "replicaSync";
/// Bot account that owns this session (`grok|user_…` / `auth0|user_…`).
/// Kept on disk across switches; state/sidebar only expose the current account.
const EXTRA_BOT_ACCOUNT_ID: &str = "botAccountId";
const JOURNAL_PENDING: &str = "grokBotJournalPending";
const JOURNAL_RECEIPTS: &str = "grokBotJournalReceipts";
const SEND_QUEUE: &str = "grokBotSendQueue";
/// 消息来源标记（Message.extra，flatten 进 sessions.json）。
/// `"dom"` = 从 Bot 窗口 CDP innerText 抓到的纯文本，只算「正在回复」的临时预览；
/// 本地记录（replica，markdown）里同一条到达后就地换正文并删掉这个键。
/// 只在 replicaSync 会话里打；旧数据没有这个键照常加载，前端不认识就忽略。
const EXTRA_MSG_SOURCE: &str = "botSource";
const MSG_SOURCE_DOM: &str = "dom";
/// 自愈时「前一条是后一条的前缀」最少要这么长（字符）才合并，
/// 防止把「好的」和「好的，我来看」这种两条不同的回复并掉。
const SELF_HEAL_MIN_PREFIX_CHARS: usize = 24;
const EXE_NAME: &str = "Grok Bot.exe";

static APP: OnceLock<AppHandle> = OnceLock::new();
/// Last account-slot seen by [`sync_account_scoped_sessions`]. Used to detect switches.
static LAST_SEEN_ACCOUNT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
/// Per-session generation so a newer Linger send cancels an older mirror loop.
static MIRROR_GEN: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
/// One desktop owner at a time. Same-session sends queue behind the in-flight
/// mirror. A different session parks until that mirror finishes, so two sends
/// cannot deep-link `grokbot://app/v1/agent?id=` over each other. Reply mirrors
/// do not deep-link.
static SEND_GATE: OnceLock<Mutex<SendGate>> = OnceLock::new();
// Admission, native delivery, and explicit stop share one lock. A send already
// admitted before Stop must finish before the interrupt RPC; a parked send is
// removed before any drainer can deliver it after Stop.
fn send_operation_lock() -> &'static Mutex<()> {
    static LOCK: Mutex<()> = Mutex::new(());
    &LOCK
}

const MIRROR_POLL_MS: u64 = 800;
/// Keep overlay 「回复中」 after CDP `working` blips false between tool rounds.
const OVERLAY_REPLYING_HOLD_MS: i64 = 12_000;

const MIRROR_IDLE_DONE_MS: i64 = 4500;
/// After「已回复」+ not working, still wait this long in case「正在工作」returns.
const MIRROR_ANNOUNCE_SETTLE_MS: i64 = 2500;
const MIRROR_TIMEOUT_MS: u64 = 15 * 60 * 1000;
const MIRROR_MARKER_WAIT_MS: u64 = 20_000;

/// Latest Bot activity text per Linger session (for live「回复中 · …」labels).
static SESSION_ACTIVITY: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn session_activity_map() -> &'static Mutex<HashMap<String, String>> {
    SESSION_ACTIVITY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn set_session_activity(session_id: &str, text: &str) {
    let mut map = session_activity_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let t = text.trim();
    if t.is_empty() {
        map.remove(session_id);
    } else {
        map.insert(session_id.to_string(), t.to_string());
    }
}

fn take_session_activity(session_id: &str) -> Option<String> {
    session_activity_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session_id)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OverlayHoldKind {
    /// CDP working blip sticky — only valid while that session is focused.
    CdpBlip,
    /// Phone/silent submit — survives focus elsewhere until mirror/WaitState ends.
    SilentSubmit,
}

fn overlay_replying_hold_map() -> &'static Mutex<HashMap<String, (i64, OverlayHoldKind)>> {
    static HOLD: OnceLock<Mutex<HashMap<String, (i64, OverlayHoldKind)>>> = OnceLock::new();
    HOLD.get_or_init(|| Mutex::new(HashMap::new()))
}

fn touch_overlay_replying_hold(session_id: &str, now: i64, kind: OverlayHoldKind) {
    let until = now.saturating_add(OVERLAY_REPLYING_HOLD_MS);
    let mut map = overlay_replying_hold_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((_, existing)) = map.get(session_id) {
        // Never downgrade a silent-send hold to a CDP blip.
        if *existing == OverlayHoldKind::SilentSubmit && kind == OverlayHoldKind::CdpBlip {
            map.insert(
                session_id.to_string(),
                (until, OverlayHoldKind::SilentSubmit),
            );
            return;
        }
    }
    map.insert(session_id.to_string(), (until, kind));
}

fn clear_overlay_replying_hold(session_id: &str) {
    overlay_replying_hold_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(session_id);
}

/// Drop CDP-blip holds (optionally keep one focused session). Silent-submit holds stay.
fn clear_overlay_cdp_blip_holds(except: Option<&str>) {
    let mut map = overlay_replying_hold_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|id, (_, kind)| {
        if *kind == OverlayHoldKind::SilentSubmit {
            return true;
        }
        if let Some(keep) = except {
            return id == keep;
        }
        false
    });
}

fn overlay_hold_of(session_id: &str, now: i64, want: Option<OverlayHoldKind>) -> bool {
    let mut map = overlay_replying_hold_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match map.get(session_id).copied() {
        Some((until, kind)) if until > now => want.map(|w| kind == w).unwrap_or(true),
        Some(_) => {
            map.remove(session_id);
            false
        }
        None => false,
    }
}

fn overlay_replying_hold_active(session_id: &str, now: i64) -> bool {
    overlay_hold_of(session_id, now, None)
}

fn overlay_cdp_hold_active(session_id: &str, now: i64) -> bool {
    overlay_hold_of(session_id, now, Some(OverlayHoldKind::CdpBlip))
}

fn overlay_silent_hold_active(session_id: &str, now: i64) -> bool {
    overlay_hold_of(session_id, now, Some(OverlayHoldKind::SilentSubmit))
}

fn peek_session_activity(session_id: &str) -> Option<String> {
    session_activity_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(session_id)
        .cloned()
}

fn format_progress_body(activity: &str) -> String {
    format!("⏳ {activity}")
}

fn is_progress_body(body: &str) -> bool {
    body.trim_start().starts_with('⏳')
}

/// Called once from `main` so background mirror threads can reach `Store`.
pub fn attach(app: AppHandle) {
    let _ = APP.set(app.clone());
    restore_journal_sends(&app.state::<Store>(), send_gate());
    spawn_status_poller();
}

/// Push state when Bot running / CDP / working flips so sidebar filters stay live
/// even when the user is chatting inside Grok Bot (no Linger send).
///
/// Does not cold-start Bot. `taskkill` to attach CDP drops the local-exec
/// bridge, and the computer then looks offline while the window is still open.
/// A real send and an explicit open still cold-start when the port is down.
fn spawn_status_poller() {
    if let Err(error) = thread::Builder::new()
        .name("linger-grokbot-status-poller".into())
        .spawn(move || {
            let mut last_running = false;
            let mut last_cdp = false;
            let mut last_working = false;
            let mut first = true;
            loop {
                thread::sleep(Duration::from_secs(if first { 1 } else { 2 }));
                first = false;
                let desktop = read_desktop_status();
                let transcript = if desktop.running && desktop.cdp_up { cdp_transcript_snapshot().ok() } else { None };
                let working = transcript.as_ref().is_some_and(|s| s.working);
                let overlay_changed = overlay_snapshot_cache().update(transcript, Instant::now());
                let account_changed = APP.get().is_some_and(|app| {
                    let store = app.state::<Store>();
                    if desktop.cdp_up {
                        reconcile_pending_stops(&store, &app.state::<crate::wait::WaitState>());
                        reconcile_journal_sends(&store);
                    }
                    maybe_reconcile_active_session(&store);
                    sync_account_scoped_sessions(&store)
                });
                if desktop.running == last_running
                    && desktop.cdp_up == last_cdp
                    && working == last_working
                    && !account_changed
                    && !overlay_changed
                {
                    continue;
                }
                last_running = desktop.running;
                last_cdp = desktop.cdp_up;
                last_working = working;
                crate::bridge::request_state_push();
            }
        })
    {
        eprintln!("[grok-bot] spawn status poller failed: {error}");
    }
}

fn mirror_gen_map() -> &'static Mutex<HashMap<String, u64>> {
    MIRROR_GEN.get_or_init(|| Mutex::new(HashMap::new()))
}

fn bump_mirror_gen(session_id: &str) -> u64 {
    let mut map = mirror_gen_map().lock().expect("grok-bot mirror gen");
    let slot = map.entry(session_id.to_string()).or_insert(0);
    *slot += 1;
    *slot
}

fn current_mirror_gen(session_id: &str) -> u64 {
    mirror_gen_map()
        .lock()
        .expect("grok-bot mirror gen")
        .get(session_id)
        .copied()
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct DesktopStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub app_version: Option<String>,
    pub signed_in: Option<bool>,
    pub started_at_ms: Option<i64>,
    pub status_path: PathBuf,
    pub exe_path: Option<String>,
    pub process_alive: bool,
    pub control_channel: &'static str,
    pub note: String,
    pub cdp_port: u16,
    pub cdp_up: bool,
}

fn status_cache() -> &'static Mutex<Option<DesktopStatus>> {
    static CACHE: OnceLock<Mutex<Option<DesktopStatus>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

#[derive(Default)]
struct OverlaySnapshotCache(Mutex<Option<(Instant, TranscriptSnapshot)>>);
impl OverlaySnapshotCache {
    fn update(&self, snapshot: Option<TranscriptSnapshot>, now: Instant) -> bool {
        let snapshot = snapshot.map(|value| TranscriptSnapshot { messages: vec![], ..value });
        let mut cache = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let changed = cache.as_ref().map(|(_, value)| value) != snapshot.as_ref();
        *cache = snapshot.map(|value| (now, value));
        changed
    }
    fn read(&self, now: Instant) -> TranscriptSnapshot {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).as_ref()
            .filter(|(at, _)| now.saturating_duration_since(*at) <= Duration::from_secs(10))
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| TranscriptSnapshot::from_json(&json!({})))
    }
}
fn overlay_snapshot_cache() -> &'static OverlaySnapshotCache {
    static CACHE: OnceLock<OverlaySnapshotCache> = OnceLock::new();
    CACHE.get_or_init(OverlaySnapshotCache::default)
}

/// Desktop refreshes must never probe a different application's CDP or process
/// tree inline. The existing status poller maintains this lightweight snapshot.
pub(crate) fn overlay_cached_runtime_statuses(store: &Store, wait_snapshot: &mut Value) {
    let desktop = cached_desktop_status();
    let live = overlay_snapshot_cache().read(Instant::now());
    overlay_runtime_statuses_into_wait_snapshot_with_live(store, wait_snapshot, &desktop, Some(&live));
}

/// State/SSE assembly must not run OS process discovery or CDP probes inline.
pub fn cached_desktop_status() -> DesktopStatus {
    status_cache().lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| DesktopStatus {
        running: false, pid: None, app_version: None, signed_in: None, started_at_ms: None,
        status_path: PathBuf::new(), exe_path: None, process_alive: false,
        control_channel: CONTROL_CHANNEL, note: "正在读取 Grok Bot 状态".into(), cdp_port: cdp_port(), cdp_up: false,
    })
}

impl DesktopStatus {
    pub fn to_json(&self) -> Value {
        json!({
            "running": self.running,
            "pid": self.pid,
            "appVersion": self.app_version,
            "signedIn": self.signed_in,
            "startedAtMs": self.started_at_ms,
            "statusPath": path_string(&self.status_path),
            "exePath": self.exe_path,
            "processAlive": self.process_alive,
            "controlChannel": self.control_channel,
            "note": self.note,
            "cdpPort": self.cdp_port,
            "cdpUp": self.cdp_up,
            "cdpEnsuring": cdp_ensure_in_progress(),
            "engine": "grok-bot",
        })
    }
}

pub fn is_grok_bot_id(id: &str) -> bool {
    id.starts_with(GROK_BOT_SESSION_PREFIX)
}

pub fn user_data_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = TEST_ACCOUNT_DATA.with_borrow(Clone::clone) {
        return dir;
    }
    if let Some(explicit) = std::env::var_os("LINGER_GROK_BOT_USER_DATA") {
        let path = PathBuf::from(explicit);
        if !path.as_os_str().is_empty() {
            return path;
        }
    }
    dirs_user_data()
        .map(|base| base.join("Grok Bot"))
        .unwrap_or_else(|| PathBuf::from("Grok Bot"))
}

#[cfg(test)]
thread_local! {
    static TEST_ACCOUNT_DATA: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static TEST_DESKTOP_JOURNAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn status_file_path() -> PathBuf {
    user_data_dir().join(STATUS_FILE_NAME)
}

/// 常见安装根：`%LOCALAPPDATA%\Programs\Grok Bot\Grok Bot.exe`
pub fn locate_exe() -> Option<String> {
    if let Some(explicit) = std::env::var_os("LINGER_GROK_BOT_EXE") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path_string(&path));
        }
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let candidates = crate::host::macos_bundle_candidates(home.as_deref(), "Grok Bot.app");
        return crate::host::find_macos_app_exe(&candidates)
            .ok()
            .map(|path| path_string(&path));
    }
    #[cfg(not(target_os = "macos"))]
    {
        let local = dirs_local_app_data()?;
        let candidate = local.join("Programs").join("Grok Bot").join(EXE_NAME);
        if candidate.is_file() {
            return Some(path_string(&candidate));
        }
        None
    }
}

pub fn read_desktop_status() -> DesktopStatus {
    let status_path = status_file_path();
    let exe_path = locate_exe();
    let raw = fs::read_to_string(&status_path).ok();
    let parsed: Option<Value> = raw.as_deref().and_then(|s| serde_json::from_str(s).ok());

    let pid = parsed
        .as_ref()
        .and_then(|v| v.get("pid"))
        .and_then(Value::as_u64)
        .map(|n| n as u32);
    let app_version = parsed
        .as_ref()
        .and_then(|v| v.get("appVersion"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let signed_in = parsed
        .as_ref()
        .and_then(|v| v.get("signedIn"))
        .and_then(Value::as_bool);
    let started_at_ms = parsed
        .as_ref()
        .and_then(|v| v.get("startedAtMs"))
        .and_then(Value::as_i64);

    let process_alive = match pid {
        Some(p) if p > 0 => process_alive(p),
        _ => false,
    };
    // 状态文件里的 pid 活着，或本机找得到同名进程，都算「在跑」。
    let running = process_alive || grok_bot_process_running();

    let port = cdp_port();
    let up = cdp_http_up(port);
    let note = if up {
        format!("控制通道为 CDP UI 自动化（{CONTROL_CHANNEL}），端口 {port} 可达。assistant reply mirroring via CDP DOM poll (focus-only)")
    } else {
        cdp_unreachable_message(port)
    };

    let status = DesktopStatus {
        running,
        pid,
        app_version,
        signed_in,
        started_at_ms,
        status_path,
        exe_path,
        process_alive,
        control_channel: CONTROL_CHANNEL,
        note,
        cdp_port: port,
        cdp_up: up,
    };
    *status_cache().lock().unwrap_or_else(|e| e.into_inner()) = Some(status.clone());
    status
}

/// Grok Bot has no ACP/MCP wait queue, but the sidebar only treats a session as
/// online when `sessionRuntimeStatuses` has waitingUser/replying. When Bot+CDP
/// are up, mark grokbot sessions waitingUser so UI shows online and send works.
/// Do not overwrite an existing wait status (e.g. replying while mirroring).
pub fn overlay_runtime_statuses_into_wait_snapshot(store: &Store, wait_snapshot: &mut Value) {
    // Best-effort: pull Bot transcript into the active grokbot session when they drift.
    maybe_reconcile_active_session(store);
    overlay_runtime_statuses_into_wait_snapshot_with(store, wait_snapshot, &read_desktop_status());
}

/// Testable core of [`overlay_runtime_statuses_into_wait_snapshot`].
pub fn overlay_runtime_statuses_into_wait_snapshot_with(
    store: &Store,
    wait_snapshot: &mut Value,
    desktop: &DesktopStatus,
) {
    overlay_runtime_statuses_into_wait_snapshot_with_live(store, wait_snapshot, desktop, None);
}

/// Optional `live` overrides the CDP transcript probe (unit tests / isolation checks).
pub fn overlay_runtime_statuses_into_wait_snapshot_with_live(
    store: &Store,
    wait_snapshot: &mut Value,
    desktop: &DesktopStatus,
    live_override: Option<&TranscriptSnapshot>,
) {
    let Some(statuses) = wait_snapshot.as_object_mut().and_then(|obj| {
        obj.entry("sessionRuntimeStatuses")
            .or_insert_with(|| Value::Object(serde_json::Map::new()))
            .as_object_mut()
    }) else {
        return;
    };

    // (session_id, botAgentId) for every grok-bot row — do not hide by accountId.
    let bot_rows: Vec<(String, Option<String>)> = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|session| session_is_grok_bot(session))
            .map(|session| {
                let agent = session
                    .extra
                    .get(EXTRA_BOT_AGENT_ID)
                    .and_then(Value::as_str)
                    .map(str::to_string);
                (session.id.clone(), agent)
            })
            .collect()
    });
    if bot_rows.is_empty() {
        return;
    }

    let pending_journal = pending_journal_sessions();
    for (id, _) in &bot_rows {
        if pending_journal.contains(id) {
            statuses.insert(id.clone(), json!({
                "status": "replying", "label": "发送结果待核对", "activityText": "发送结果待核对",
                "controlChannel": CONTROL_CHANNEL, "cdpUp": desktop.cdp_up, "idleOnline": false,
            }));
        }
    }

    // Bot process down → leave statuses alone (sidebar stays 离线).
    if !desktop.running {
        return;
    }

    // Live CDP working signal (best-effort). When CDP is down we still stamp
    // idle-online below so filters are not stuck empty while Bot is clearly up.
    let live_owned;
    let live = if let Some(over) = live_override {
        Some(over)
    } else if desktop.cdp_up {
        live_owned = cdp_transcript_snapshot().ok();
        live_owned.as_ref()
    } else {
        None
    };
    let working = live.map(|s| s.working).unwrap_or(false);
    let focused = live
        .and_then(|s| s.focused_agent_id.clone())
        .unwrap_or_default();
    let live_activity = live.map(|s| s.activity_text.clone()).unwrap_or_default();

    // Which grokbot session should show 回复中 when CDP reports working.
    // HARD ISOLATION: bind ONLY to the session whose botAgentId matches the
    // focused Bot agent. Never fall back to active_session / first grokbot row.
    // STICKY HOLD: CDP `working` blips false between tool rounds; keep the
    // focused session in 回复中 for OVERLAY_REPLYING_HOLD_MS so the chat pane
    // does not flap 回复中 ↔ 等待回复 mid-turn.
    let now = crate::store::now_ms();
    let focused_session_id: Option<String> = if !focused.is_empty() {
        bot_rows
            .iter()
            .find_map(|(id, agent)| match agent.as_deref() {
                Some(a) if a == focused.as_str() => Some(id.clone()),
                _ => None,
            })
    } else {
        None
    };
    // HARD ISOLATION + sticky hold:
    // - CDP blip holds only bind to the *focused* session.
    // - When focus is empty (or moves away), drop leftover CDP blips so they
    //   cannot keep a prior session in replying / surface foreign live_activity.
    // - Silent-submit holds are independent and survive focus elsewhere.
    if working && focused_session_id.is_none() {
        clear_overlay_cdp_blip_holds(None);
    } else {
        clear_overlay_cdp_blip_holds(focused_session_id.as_deref());
    }
    if working {
        if let Some(ref sid) = focused_session_id {
            touch_overlay_replying_hold(sid, now, OverlayHoldKind::CdpBlip);
        }
    } else if live.map(|s| s.replied_announce).unwrap_or(false) {
        if let Some(ref sid) = focused_session_id {
            clear_overlay_replying_hold(sid);
        }
    }
    let mut replying_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(ref sid) = focused_session_id {
        if working || overlay_cdp_hold_active(sid, now) || overlay_silent_hold_active(sid, now) {
            replying_ids.insert(sid.clone());
        }
    }
    for (id, _) in &bot_rows {
        if overlay_silent_hold_active(id, now) {
            replying_ids.insert(id.clone());
        }
    }
    let cdp_up = desktop.cdp_up;
    let online_label = if cdp_up {
        "在线".to_string()
    } else {
        "在线·无CDP".to_string()
    };

    for (id, _agent) in &bot_rows {
        if pending_journal.contains(id) {
            continue;
        }
        let want_replying = replying_ids.contains(id);

        if let Some(existing) = statuses.get_mut(id) {
            if let Some(status) = existing.get("status").and_then(Value::as_str) {
                if status == "replying" || want_replying {
                    // HARD ISOLATION: CDP live_activity + session peek activity that
                    // originated from a DOM poll may name the *focused* Bot. Only the
                    // focused session (want_replying) may surface that text. A WaitState
                    // "replying" row for another session keeps a plain 「回复中」 chip so
                    // goofish/project-console never show "回复中 · Linger/coachmind …".
                    let is_focused = focused_session_id.as_deref() == Some(id.as_str());
                    let act = if want_replying {
                        peek_session_activity(id)
                            .filter(|a| !a.is_empty())
                            .or_else(|| {
                                if is_focused && !live_activity.is_empty() {
                                    Some(live_activity.clone())
                                } else {
                                    None
                                }
                            })
                            .unwrap_or_else(|| {
                                if is_focused && working {
                                    "正在工作".to_string()
                                } else {
                                    String::new()
                                }
                            })
                    } else {
                        String::new()
                    };
                    let label = replying_chip_label(id, &act);
                    if let Some(obj) = existing.as_object_mut() {
                        obj.insert("status".into(), json!("replying"));
                        obj.insert("label".into(), json!(label));
                        if !act.is_empty() {
                            obj.insert("activityText".into(), json!(act));
                        } else {
                            obj.remove("activityText");
                        }
                        obj.insert("controlChannel".into(), json!(CONTROL_CHANNEL));
                        obj.insert("cdpUp".into(), json!(cdp_up));
                        obj.insert("idleOnline".into(), json!(false));
                    }
                    continue;
                }
                if status == "waitingUser" {
                    if let Some(obj) = existing.as_object_mut() {
                        let label = obj
                            .get("label")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        // Stamp idle-online so UI can distinguish from Cursor waits.
                        if label == "在线"
                            || label == "在线·无CDP"
                            || label.is_empty()
                            || obj.get("cdpUp") == Some(&json!(true))
                            || obj.get("idleOnline") == Some(&json!(true))
                        {
                            obj.insert("idleOnline".into(), json!(true));
                            if label.is_empty() || label == "在线" || label == "在线·无CDP" {
                                obj.insert("label".into(), json!(online_label.clone()));
                            }
                            obj.insert("controlChannel".into(), json!(CONTROL_CHANNEL));
                            obj.insert("cdpUp".into(), json!(cdp_up));
                        }
                    }
                    continue;
                }
            }
        }

        if want_replying {
            let is_focused = focused_session_id.as_deref() == Some(id.as_str());
            let act = if is_focused {
                if !live_activity.is_empty() {
                    live_activity.clone()
                } else if working {
                    "正在工作".to_string()
                } else {
                    peek_session_activity(id).unwrap_or_default()
                }
            } else {
                peek_session_activity(id).unwrap_or_default()
            };
            let label = replying_chip_label(id, &act);
            let mut row = serde_json::Map::new();
            row.insert("status".into(), json!("replying"));
            row.insert("label".into(), json!(label));
            row.insert("since".into(), json!(now));
            if !act.is_empty() {
                row.insert("activityText".into(), json!(act));
            }
            row.insert("controlChannel".into(), json!(CONTROL_CHANNEL));
            row.insert("cdpUp".into(), json!(cdp_up));
            row.insert("idleOnline".into(), json!(false));
            statuses.insert(id.clone(), Value::Object(row));
        } else {
            statuses.insert(
                id.clone(),
                json!({
                    "status": "waitingUser",
                    "label": online_label,
                    "since": now,
                    "controlChannel": CONTROL_CHANNEL,
                    "cdpUp": cdp_up,
                    // Idle online (Bot up). NOT Cursor-style "awaiting user reply".
                    "idleOnline": true,
                }),
            );
        }
    }
}

fn replying_chip_label(session_id: &str, act: &str) -> String {
    let queued = queued_send_count(session_id);
    let act = act.trim();
    let act = if act.is_empty() {
        String::new()
    } else {
        trunc_label(act, 24)
    };
    match (queued, act.is_empty()) {
        (0, true) => "回复中".to_string(),
        (0, false) => format!("回复中 · {act}"),
        (n, true) => format!("回复中 · 队列{n}"),
        (n, false) => format!("回复中 · 队列{n} · {act}"),
    }
}

fn trunc_label(s: &str, max_chars: usize) -> String {
    let t = s.trim();
    let count = t.chars().count();
    if count <= max_chars {
        return t.to_string();
    }
    t.chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>()
        + "…"
}

#[derive(Debug, Clone)]
pub struct BotAgent {
    pub id: String,
    pub name: String,
    pub selected: bool,
    pub source: String,
}

impl BotAgent {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "selected": self.selected,
            "source": self.source,
        })
    }
}

fn agents_cache_path() -> PathBuf {
    user_data_dir().join(AGENTS_CACHE_FILE)
}

fn read_agents_cache() -> Vec<BotAgent> {
    let raw = match fs::read_to_string(agents_cache_path()) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    // Refuse a cache written under a different Bot account (account switch).
    if let Some(current) = read_current_account_id() {
        let cached_acct = parsed
            .get("accountId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !cached_acct.is_empty() && cached_acct != current {
            return Vec::new();
        }
        // Legacy cache without accountId: drop when a current account is known,
        // so we never keep serving the previous account's agents.
        if cached_acct.is_empty() {
            return Vec::new();
        }
    }
    let Some(arr) = parsed.get("agents").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Agent")
            .trim()
            .to_string();
        out.push(BotAgent {
            id,
            name: if name.is_empty() {
                "Agent".into()
            } else {
                name
            },
            selected: false,
            source: "cache".into(),
        });
    }
    out
}

fn write_agents_cache(agents: &[BotAgent]) {
    let list: Vec<Value> = agents
        .iter()
        .map(|a| json!({ "id": a.id, "name": a.name }))
        .collect();
    let mut body = json!({
        "updatedAtMs": crate::store::now_ms(),
        "agents": list,
    });
    if let Some(account_id) = read_current_account_id() {
        body.as_object_mut()
            .expect("cache body object")
            .insert("accountId".into(), json!(account_id));
    }
    let path = agents_cache_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, body.to_string());
}

/// Crockford/RFC4648 base32 (lowercase) used by Grok Bot persistence filenames.
fn b32_decode_key(s: &str) -> Option<String> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut bits: u32 = 0;
    let mut value: u32 = 0;
    let mut out = Vec::new();
    for b in s.bytes() {
        let c = if (b'A'..=b'Z').contains(&b) {
            b + 32
        } else {
            b
        };
        let idx = ALPHABET.iter().position(|&x| x == c)?;
        value = (value << 5) | (idx as u32);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((value >> bits) & 0xff) as u8);
        }
    }
    String::from_utf8(out).ok()
}

/// Current Bot account id from sand-client-persistence `client-meta.account-slot`
/// (e.g. `grok|user_01…` or `auth0|user_01…`). None when Bot has never signed in.
pub(crate) fn read_current_account_id() -> Option<String> {
    let root = user_data_dir().join("sand-client-persistence");
    let entries = match fs::read_dir(&root) {
        Ok(e) => e,
        Err(_) => return None,
    };
    for ent in entries.flatten() {
        let path = ent.path();
        if path.extension().and_then(|s| s.to_str()) != Some("blob") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let Some(decoded) = b32_decode_key(stem) else {
            continue;
        };
        if !decoded.contains("client-meta.account-slot") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let id = parsed
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !id.is_empty() {
            return Some(id);
        }
    }
    None
}

pub(crate) fn with_account_control<T>(run: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _operation = send_operation_lock().lock().map_err(|_| "Grok Bot 账号操作暂不可用")?;
    run()
}

pub(crate) fn observe_managed_account() -> Result<Identity, String> {
    read_managed_account("read")
}

pub(crate) fn observe_current_account_silently() -> Result<Identity, String> {
    let _operation = send_operation_lock().try_lock()
        .map_err(|_| "Grok Bot 正在处理其他操作，请稍后重新检测")?;
    read_managed_account("readSilent")
}

fn read_managed_account(action: &str) -> Result<Identity, String> {
    let key = read_current_account_id().ok_or("请先在 Grok Bot 桌面端登录")?;
    let view = account_menu_action(action, &Value::Null)?;
    let label = view["label"].as_str().filter(|label| label.contains('@'))
        .ok_or("无法直接读取 Grok Bot 当前邮箱，请打开其账号菜单后重试，或手动登记当前账号")?;
    if read_current_account_id().as_deref() != Some(key.as_str()) {
        return Err("Grok Bot 登录状态正在变化，请重试".into());
    }
    Ok(Identity { key, label: label.to_owned() })
}

/// Caller holds the account/send lock and has checked the requested registry revision.
pub(crate) fn activate_managed_account(profile: &Profile) -> Result<Identity, String> {
    let previous = observe_managed_account()?;
    if previous.key == profile.identity.key {
        return Ok(previous);
    }
    if !send_gate().lock().map_err(|_| "Grok Bot 发送状态暂不可用")?.busy.is_empty() {
        return Err("请等 Grok Bot 当前回合结束后再切换账号".into());
    }
    let switch_to = |identity: &Identity| account_menu_action("switch", &json!(identity));
    let changed = switch_to(&profile.identity)?;
    if changed["ok"] != true {
        return Err(if changed["reason"] == "busy" {
            "请等 Grok Bot 当前回合结束后再切换账号"
        } else {
            "Grok Bot 未在原生菜单中确认目标账号，请在 Grok Bot 的「切换账号」中确认已添加"
        }.into());
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if read_current_account_id().as_deref() == Some(profile.identity.key.as_str()) {
            if let Ok(observed) = observe_managed_account() {
                if observed.key == profile.identity.key && observed.label == profile.identity.label {
                    invalidate_account_cache();
                    return Ok(observed);
                }
            }
        }
        if Instant::now() >= deadline { break; }
        thread::sleep(Duration::from_millis(100));
    }
    if read_current_account_id().is_some_and(|key| key != previous.key) {
        let _ = switch_to(&previous);
        invalidate_account_cache();
    }
    Err("Grok Bot 未读回所选账号，已保留最近确认的默认账号".into())
}

fn account_cache() -> &'static Mutex<Option<(Instant, Option<String>)>> {
    static CACHE: OnceLock<Mutex<Option<(Instant, Option<String>)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn invalidate_account_cache() {
    if let Ok(mut guard) = account_cache().lock() {
        *guard = None;
    }
}

/// Signed-in Bot account, reused for a couple of seconds so state frames
/// do not rescan persistence on every click.
pub fn cached_signed_in_account() -> Option<String> {
    let slot = account_cache();
    let mut guard = slot.lock().expect("grok-bot account cache");
    if let Some((at, id)) = guard.as_ref() {
        if at.elapsed() < Duration::from_secs(2) {
            return id.clone();
        }
    }
    let id = read_current_account_id();
    *guard = Some((Instant::now(), id.clone()));
    id
}

/// `selection.last-agent` blob: `{"schemaVersion":1,"value":{"agentId":"…"}}`.
pub fn parse_selection_agent_id(raw: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    parsed
        .pointer("/value/agentId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Agent the desktop client had open, from `selection.last-agent`.
///
/// Prefer the blob whose account matches the signed-in slot. Another account's
/// selection is ignored once the slot is known, so a cold start does not land
/// in that account's chat.
fn read_selection_last_agent() -> Option<String> {
    let root = user_data_dir().join("sand-client-persistence");
    let entries = fs::read_dir(&root).ok()?;
    let current = read_current_account_id();
    let mut fallback: Option<String> = None;
    for ent in entries.flatten() {
        let path = ent.path();
        if path.extension().and_then(|s| s.to_str()) != Some("blob") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let Some(decoded) = b32_decode_key(stem) else {
            continue;
        };
        if !decoded.contains("selection.last-agent") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Some(agent_id) = parse_selection_agent_id(&raw) else {
            continue;
        };
        let matches = current.as_deref().is_some_and(|acct| {
            account_from_persistence_key(&decoded).as_deref() == Some(acct)
                || account_key_matches(&decoded, acct)
        });
        if matches {
            return Some(agent_id);
        }
        if fallback.is_none() {
            fallback = Some(agent_id);
        }
    }
    if current.is_some() {
        return None;
    }
    fallback
}

/// Persistence keys URL-encode `|` as `%7C` inside the account segment.
fn account_key_matches(decoded_key: &str, account_id: &str) -> bool {
    if account_id.is_empty() {
        return false;
    }
    if decoded_key.contains(account_id) {
        return true;
    }
    let encoded = account_id.replace('|', "%7C");
    decoded_key.contains(&encoded)
}

/// Public read of Bot `client-meta.account-slot` (e.g. `grok|user_01…`).
pub fn current_account_id() -> Option<String> {
    read_current_account_id()
}

/// Decode `…account.<id>.roster…` from a persistence key into a raw account id.
fn account_from_persistence_key(decoded: &str) -> Option<String> {
    const MARKER: &str = "account.";
    let start = decoded.find(MARKER)? + MARKER.len();
    let rest = &decoded[start..];
    let end = rest.find(".roster").or_else(|| rest.find('.'))?;
    let raw = &rest[..end];
    if raw.is_empty() {
        return None;
    }
    Some(raw.replace("%7C", "|").replace("%7c", "|"))
}

/// Map each Bot agent id to the account whose roster blob listed it.
fn agent_id_to_account_map() -> HashMap<String, String> {
    let root = user_data_dir().join("sand-client-persistence");
    let entries = match fs::read_dir(&root) {
        Ok(e) => e,
        Err(_) => return HashMap::new(),
    };
    let mut map = HashMap::new();
    for ent in entries.flatten() {
        let path = ent.path();
        if path.extension().and_then(|s| s.to_str()) != Some("blob") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let Some(decoded) = b32_decode_key(stem) else {
            continue;
        };
        if !decoded.contains("roster.last-roster") {
            continue;
        }
        let Some(account_id) = account_from_persistence_key(&decoded) else {
            continue;
        };
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        for agent in parse_roster_blob(&raw) {
            map.entry(agent.id).or_insert_with(|| account_id.clone());
        }
    }
    map
}

fn current_account_agent_ids() -> HashSet<String> {
    let mut agents = read_roster_agents();
    if agents.is_empty() {
        agents = read_agents_cache();
    }
    agents.into_iter().map(|a| a.id).collect()
}

fn session_is_grok_bot(session: &crate::store::Session) -> bool {
    is_grok_bot_id(&session.id)
        || session.extra.get("platform").and_then(Value::as_str) == Some(GROK_BOT_PLATFORM)
}

pub(crate) fn session_bot_account_id(session: &crate::store::Session) -> Option<&str> {
    session
        .extra
        .get(EXTRA_BOT_ACCOUNT_ID)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Whether a session should appear in get_state / sidebar for the signed-in Bot account.
///
/// Non-grok-bot sessions always pass. Grok-bot sessions pass when:
/// - `botAccountId` matches the current account-slot, or
/// - `botAccountId` is unset and `botAgentId` is in the current account's roster/cache
///   (legacy rows before stamping; agents not in the current roster stay hidden).
pub fn session_visible_for_current_account(
    session: &crate::store::Session,
    current_account: Option<&str>,
    current_agent_ids: &HashSet<String>,
) -> bool {
    if !session_is_grok_bot(session) {
        return true;
    }
    let Some(current) = current_account.map(str::trim).filter(|s| !s.is_empty()) else {
        // No signed-in Bot account: keep legacy behaviour (show all).
        return true;
    };
    if let Some(acct) = session_bot_account_id(session) {
        return acct == current;
    }
    let agent_id = session
        .extra
        .get(EXTRA_BOT_AGENT_ID)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if agent_id.is_empty() {
        // Unbound grokbot row: hide under a known account to avoid orphans.
        return false;
    }
    current_agent_ids.contains(agent_id)
}

/// Stamp `botAccountId` on grok-bot sessions that lack it, using roster membership.
/// Returns how many sessions were updated. Does not delete transcripts.
pub fn backfill_session_account_ids(store: &Store) -> Result<usize, String> {
    let map = agent_id_to_account_map();
    if map.is_empty() {
        return Ok(0);
    }
    let mut updated = 0usize;
    store.mutate_sessions(|s| {
        for sess in s.sessions.iter_mut() {
            if !session_is_grok_bot(sess) {
                continue;
            }
            if session_bot_account_id(sess).is_some() {
                continue;
            }
            let agent_id = sess
                .extra
                .get(EXTRA_BOT_AGENT_ID)
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if agent_id.is_empty() {
                continue;
            }
            if let Some(acct) = map.get(agent_id) {
                sess.extra.insert(EXTRA_BOT_ACCOUNT_ID.into(), json!(acct));
                updated += 1;
            }
        }
    })?;
    if updated > 0 {
        eprintln!("[grok-bot] backfill botAccountId on {updated} sessions");
    }
    Ok(updated)
}

fn clear_active_if_not_visible(store: &Store) {
    let current = read_current_account_id();
    let _ = store.mutate_sessions(|s| {
        let Some(active) = s.active_session_id.clone() else {
            return;
        };
        let visible = s
            .sessions
            .iter()
            .find(|sess| sess.id == active)
            .map(|sess| session_listed_for_account(sess, current.as_deref()))
            .unwrap_or(false);
        if !visible {
            eprintln!("[grok-bot] clear activeSessionId={active} (other Bot account)");
            s.active_session_id = None;
        }
    });
}

/// Detect Bot account-slot changes: backfill stamps, ensure current agents,
/// and drop a hidden session from `activeSessionId`.
///
/// Returns `true` when the account changed (caller should push state). Other
/// accounts' transcripts stay on disk; state frames omit them. No-ops when
/// the slot is unchanged.
pub fn sync_account_scoped_sessions(store: &Store) -> bool {
    let current = read_current_account_id();
    let cell = LAST_SEEN_ACCOUNT.get_or_init(|| Mutex::new(None));
    let mut last = cell.lock().expect("grok-bot last account");
    let changed = last.as_ref() != current.as_ref();
    if !changed {
        return false;
    }
    eprintln!(
        "[grok-bot] account-slot change {:?} -> {:?}",
        last.as_deref(),
        current.as_deref()
    );
    *last = current.clone();
    drop(last);
    invalidate_account_cache();

    let _ = backfill_session_account_ids(store);
    if current.is_some() {
        let (agents, _) = resolve_agents();
        if let Err(error) = ensure_missing_agent_sessions(store, &agents) {
            eprintln!("[grok-bot] ensure after account switch: {error}");
        }
    }
    clear_active_if_not_visible(store);
    true
}

/// Filter sessions for state frames: keep non-bot rows; only current-account grok-bot rows.
pub fn filter_sessions_for_state<'a>(
    sessions: impl IntoIterator<Item = &'a crate::store::Session>,
) -> Vec<&'a crate::store::Session> {
    let current = read_current_account_id();
    let agent_ids = current_account_agent_ids();
    sessions
        .into_iter()
        .filter(|sess| session_visible_for_current_account(sess, current.as_deref(), &agent_ids))
        .collect()
}

fn parse_roster_blob(raw: &str) -> Vec<BotAgent> {
    let Ok(parsed) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let Some(rows) = parsed
        .pointer("/value/rows")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| {
            parsed
                .get("value")
                .and_then(|v| v.get("rows"))
                .and_then(Value::as_array)
                .cloned()
        })
    else {
        return Vec::new();
    };
    let mut agents = Vec::new();
    for row in rows {
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let hidden = row
            .get("isHiddenFromSidebar")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if hidden {
            continue;
        }
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        agents.push(BotAgent {
            id,
            name: if name.is_empty() {
                "Agent".into()
            } else {
                name
            },
            selected: false,
            source: "roster".into(),
        });
    }
    agents
}

fn read_roster_agents() -> Vec<BotAgent> {
    let root = user_data_dir().join("sand-client-persistence");
    let entries = match fs::read_dir(&root) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    let current_account = read_current_account_id();
    // Prefer the roster for the signed-in account. Previously we picked the
    // largest blob by byte length, which kept serving an old account's agents
    // after switch (old roster can be a few bytes larger than the new one).
    let mut best_for_account: Option<(std::time::SystemTime, Vec<BotAgent>)> = None;
    let mut best_any: Option<(std::time::SystemTime, Vec<BotAgent>)> = None;
    for ent in entries.flatten() {
        let path = ent.path();
        if path.extension().and_then(|s| s.to_str()) != Some("blob") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let Some(decoded) = b32_decode_key(stem) else {
            continue;
        };
        if !decoded.contains("roster.last-roster") {
            continue;
        }
        let Ok(meta) = ent.metadata() else { continue };
        let mtime = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let agents = parse_roster_blob(&raw);
        if agents.is_empty() {
            continue;
        }
        let matches_account = current_account
            .as_deref()
            .map(|acct| account_key_matches(&decoded, acct))
            .unwrap_or(false);
        if matches_account {
            match &best_for_account {
                Some((best_t, _)) if *best_t >= mtime => {}
                _ => best_for_account = Some((mtime, agents.clone())),
            }
        }
        match &best_any {
            Some((best_t, _)) if *best_t >= mtime => {}
            _ => best_any = Some((mtime, agents)),
        }
    }
    if let Some((_, agents)) = best_for_account {
        return agents;
    }
    // Only fall back across accounts when we do not know who is signed in.
    // If account-slot is set but no matching roster exists yet, return empty
    // so we do not resurrect the previous account's agents.
    if current_account.is_some() {
        return Vec::new();
    }
    best_any.map(|(_, a)| a).unwrap_or_default()
}

fn from_cdp_agents(list: Vec<BotAgentInfo>) -> Vec<BotAgent> {
    list.into_iter()
        .map(|a| BotAgent {
            id: a.id,
            name: a.name,
            selected: a.selected,
            source: "cdp".into(),
        })
        .collect()
}

/// Discover Bot agents: CDP sidebar (live) → persistence roster → Linger cache.
/// Always refreshes cache when a non-cache source succeeds.
pub fn resolve_agents() -> (Vec<BotAgent>, &'static str) {
    let mut source = "none";
    let mut agents: Vec<BotAgent> = Vec::new();

    if cdp_http_up(cdp_port()) {
        if let Ok(live) = cdp_list_agents() {
            if !live.is_empty() {
                agents = from_cdp_agents(live);
                source = "cdp";
            }
        }
    }
    if agents.is_empty() {
        let roster = read_roster_agents();
        if !roster.is_empty() {
            agents = roster;
            source = "roster";
        }
    }
    if agents.is_empty() {
        agents = read_agents_cache();
        if !agents.is_empty() {
            source = "cache";
        }
    } else if source != "cache" {
        write_agents_cache(&agents);
    }

    (agents, source)
}

pub(crate) fn agents_list_json(agents: &[BotAgent], source: &str) -> Value {
    let desktop = read_desktop_status();
    json!({
        "ok": true,
        "source": source,
        "agents": agents.iter().map(BotAgent::to_json).collect::<Vec<_>>(),
        "cached": source == "cache",
        "cdpUp": desktop.cdp_up,
        "running": desktop.running,
        "note": if agents.is_empty() {
            if desktop.running && desktop.cdp_up {
                "未发现 Bot Agent。请在 Grok Bot 侧栏确认已有 Agent。".to_string()
            } else if desktop.running {
                "Bot 在线，调试端口未开。在会话里发送，或手动打开 Grok Bot，才会带调试端口启动。".to_string()
            } else {
                "Grok Bot 未运行，且无缓存 Agent。请启动 Bot 后重试。".to_string()
            }
        } else {
            format!("已同步 {} 个 Agent（来源 {source}）", agents.len())
        },
    })
}

pub fn list_agents() -> Value {
    let (agents, source) = resolve_agents();
    agents_list_json(&agents, source)
}

pub const OPEN_AGENT_DEEP_LINK_PREFIX: &str = "grokbot://app/v1/agent?id=";

/// Focus a Bot agent: deep link first, then CDP click when available.
pub fn focus_agent(agent_id: &str) -> Result<Value, String> {
    let id = agent_id.trim();
    if id.is_empty() {
        return Err("agentId 为空".into());
    }
    // Validate deep-link charset (docs: 1..128 [A-Za-z0-9_-])
    if id.len() > 128
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!("非法 agentId: {id}"));
    }

    let url = format!("{OPEN_AGENT_DEEP_LINK_PREFIX}{id}");
    let mut deep_ok = false;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        match std::process::Command::new("cmd")
            .args(["/c", "start", "", &url])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
        {
            Ok(status) if status.success() => deep_ok = true,
            Ok(status) => {
                eprintln!(
                    "[grok-bot] deep link agent focus exited {:?}",
                    status.code()
                );
            }
            Err(e) => eprintln!("[grok-bot] deep link agent focus failed: {e}"),
        }
        if deep_ok {
            thread::sleep(Duration::from_millis(500));
        }
    }
    #[cfg(target_os = "macos")]
    {
        match std::process::Command::new("open").arg(&url).status() {
            Ok(status) if status.success() => deep_ok = true,
            Ok(status) => {
                eprintln!(
                    "[grok-bot] deep link agent focus exited {:?}",
                    status.code()
                );
            }
            Err(e) => eprintln!("[grok-bot] deep link agent focus failed: {e}"),
        }
        if deep_ok {
            thread::sleep(Duration::from_millis(500));
        }
    }

    let mut cdp_result = Value::Null;
    if cdp_http_up(cdp_port()) {
        match cdp_focus_agent(id) {
            Ok(v) => cdp_result = v,
            Err(e) => {
                eprintln!("[grok-bot] cdp focus agent failed: {e}");
                if !deep_ok {
                    return Err(e);
                }
            }
        }
    } else if !deep_ok {
        return Err(cdp_unreachable_message(cdp_port()));
    }

    Ok(json!({
        "ok": true,
        "agentId": id,
        "deepLink": url,
        "deepLinkOk": deep_ok,
        "cdp": cdp_result,
    }))
}

fn session_bot_agent_id(store: &Store, session_id: &str) -> Option<String> {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| {
                s.extra
                    .get(EXTRA_BOT_AGENT_ID)
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
            })
    })
}

pub(crate) fn workflow_agent<'a>(
    sessions: &[crate::store::Session], session: &'a crate::store::Session, account: Option<&str>,
) -> Option<&'a str> {
    if !session_is_grok_bot(session) || session_bot_account_id(session).is_some_and(|owner| Some(owner) != account) {
        return None;
    }
    let agent = session.extra.get(EXTRA_BOT_AGENT_ID)?.as_str()?.trim();
    let canonical = agent_session(sessions, agent, account)?;
    (!agent.is_empty() && canonical.id == session.id).then_some(agent)
}

pub(crate) fn bound_workflow_agent(store: &Store, session: &str) -> Result<String, String> {
    let account = cached_signed_in_account();
    store.read(|d| d.sessions.sessions.iter().find(|s| s.id == session)
        .and_then(|s| workflow_agent(&d.sessions.sessions, s, account.as_deref())).map(str::to_owned))
        .ok_or_else(|| "请为这一步选择当前 Grok Bot 账号已绑定的 Agent 会话".into())
}

pub(crate) fn submit_workflow(store: &Store, session: &str, prompt: &str) -> Result<Value, String> {
    let _operation = send_operation_lock().lock().map_err(|_| "grok-bot send lock")?;
    let agent = match bound_workflow_agent(store, session) {
        Ok(agent) => agent,
        Err(reason) => return Ok(json!({"rejected":true,"reason":reason})),
    };
    if send_gate().lock().map_err(|_| "grok-bot queue lock")?.busy.contains(session) {
        return Ok(json!({"busy": true}));
    }
    if !cdp_http_up(cdp_port()) {
        return Ok(json!({"rejected":true,"reason":"请先连接 Grok Bot 桌面客户端，再运行此步骤"}));
    }
    super::grok_bot_cdp::workflow_send(&agent, prompt)
}

/// Passive reconcile may import the live DOM only when Bot is already on this agent.
///
/// A missing or different focus is a skip. Callers leave the desktop chat alone
/// (no deep link, no sidebar click). Send and explicit focus still switch agents.
fn passive_focus_allows_import(expected: &str, actual: Option<&str>) -> bool {
    !expected.is_empty() && actual == Some(expected)
}

/// True when a CDP transcript snapshot is safe to import into this session.
///
/// Unknown focus is not a match. A mismatch is not a reason to deep-link; the
/// desktop mirror reads that agent's journal instead of the chat on screen.
fn snapshot_matches_agent(snapshot_agent: &Option<String>, expected: &str) -> bool {
    match snapshot_agent.as_deref() {
        Some(actual) => actual == expected,
        None => false,
    }
}

/// Where a desktop reply mirror reads while a turn is in flight.
///
/// The visible DOM is used only when Grok Bot is already on this agent.
/// Any other focus, including an unknown one, is the off-screen journal.
/// The mirror must not deep-link or click the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopMirrorSource {
    VisibleDom,
    OffscreenJournal,
}

fn desktop_mirror_source(focused: Option<&str>, expected: &str) -> DesktopMirrorSource {
    let focused = focused.map(str::to_string);
    if snapshot_matches_agent(&focused, expected) {
        DesktopMirrorSource::VisibleDom
    } else {
        DesktopMirrorSource::OffscreenJournal
    }
}

/// Sidebar payload keeps non-bot rows and grok-bot rows for the signed-in account.
///
/// Unstamped rows stay visible until backfill writes `botAccountId`.
/// A stamped row requires its account, including during sign-out.
pub fn session_listed_for_account(
    session: &crate::store::Session,
    current_account: Option<&str>,
) -> bool {
    if !session_is_grok_bot(session) {
        return true;
    }
    match session_bot_account_id(session) {
        Some(acct) => Some(acct) == current_account.map(str::trim),
        None => true,
    }
}

pub fn mint_session_id() -> String {
    let ms = crate::store::now_ms() as u64;
    let pid = std::process::id() as u64;
    format!("{GROK_BOT_SESSION_PREFIX}{ms:x}-{pid:x}")
}

pub fn seed_session(
    store: &Store,
    linger_id: &str,
    cwd: &str,
    agent_id: Option<&str>,
    agent_name: Option<&str>,
) -> Result<(), String> {
    seed_session_with_profile(store, linger_id, cwd, agent_id, agent_name, None)
}

fn seed_session_with_profile(
    store: &Store,
    linger_id: &str,
    cwd: &str,
    agent_id: Option<&str>,
    agent_name: Option<&str>,
    profile: Option<&Profile>,
) -> Result<(), String> {
    let account = profile.map(|profile| profile.identity.key.clone()).or_else(read_current_account_id);
    store.op_upsert_empty_session(linger_id)?;
    if !cwd.trim().is_empty() {
        let _ = store.op_restamp_workspace(linger_id, cwd);
    }
    let agent_id = agent_id.map(str::trim).filter(|s| !s.is_empty());
    let agent_name = agent_name.map(str::trim).filter(|s| !s.is_empty());
    let title = agent_name
        .map(|s| s.to_string())
        .or_else(|| {
            Path::new(cwd)
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "Grok Bot".into());
    let _ = store.op_set_provisional_title(linger_id, title);
    store.mutate_sessions(|s| {
        if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == linger_id) {
            sess.extra
                .insert("platform".into(), json!(GROK_BOT_PLATFORM));
            sess.extra
                .insert("controlChannel".into(), json!(CONTROL_CHANNEL));
            if let Some(id) = agent_id {
                sess.extra.insert(EXTRA_BOT_AGENT_ID.into(), json!(id));
            }
            if let Some(name) = agent_name {
                sess.extra.insert(EXTRA_BOT_AGENT_NAME.into(), json!(name));
            }
            if let Some(acct) = account {
                sess.extra.insert(EXTRA_BOT_ACCOUNT_ID.into(), json!(acct));
            }
            if let Some(profile) = profile {
                sess.extra.insert(managed::SESSION_ACCOUNT.into(), json!(profile.id));
            }
        }
    })?;
    Ok(())
}

fn session_id_for_agent(store: &Store, agent_id: &str) -> Option<String> {
    session_id_for_account_agent(store, agent_id, read_current_account_id().as_deref())
}

fn session_id_for_account_agent(store: &Store, agent_id: &str, current: Option<&str>) -> Option<String> {
    let agent_id = agent_id.trim();
    if agent_id.is_empty() {
        return None;
    }
    store.read(|data| agent_session(&data.sessions.sessions, agent_id, current).map(|s| s.id.clone()))
}

fn agent_session<'a>(
    sessions: &'a [crate::store::Session],
    agent_id: &str,
    current: Option<&str>,
) -> Option<&'a crate::store::Session> {
    let mut legacy = None;
    for sess in sessions {
        if !session_is_grok_bot(sess)
            || sess.extra.get(EXTRA_BOT_AGENT_ID).and_then(Value::as_str) != Some(agent_id)
        {
            continue;
        }
        match (current, session_bot_account_id(sess)) {
            (Some(cur), Some(acct)) if acct == cur => return Some(sess),
            (Some(_), Some(_)) => {}
            (Some(_), None) if legacy.is_none() => legacy = Some(sess),
            (Some(_), None) => {}
            (None, _) => return Some(sess),
        }
    }
    legacy
}

/// Discover available agents when the workflow picker opens, without selecting
/// a desktop chat or importing history into an already-bound workflow session.
pub(crate) fn discover_workflow_sessions(store: &Store) -> Result<(), String> {
    let (agents, source) = resolve_agents();
    if source == "cdp" {
        let account = cached_signed_in_account();
        let missing = store.read(|d| agents.into_iter().filter(|agent|
            agent_session(&d.sessions.sessions, &agent.id, account.as_deref()).is_none()).collect::<Vec<_>>());
        ensure_missing_agent_sessions(store, &missing)?;
    }
    Ok(())
}

fn session_replica_sync(store: &Store, session_id: &str) -> bool {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|sess| sess.id == session_id)
            .and_then(|sess| sess.extra.get(EXTRA_REPLICA_SYNC))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    })
}

fn mint_bound_session_id(agent_id: &str) -> String {
    let ms = crate::store::now_ms() as u64;
    let pid = std::process::id();
    let slug: String = agent_id
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(8)
        .collect();
    format!("{GROK_BOT_SESSION_PREFIX}{ms:x}-{pid:x}-{slug}")
}

/// User lines are `kind: message`. Assistant lines live in `kind: send-message`.
fn turns_from_replica_value(parsed: &Value) -> Vec<(String, String)> {
    let entries = parsed
        .pointer("/value/entries")
        .and_then(Value::as_array)
        .or_else(|| parsed.get("entries").and_then(Value::as_array));
    let Some(entries) = entries else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries {
        let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("");
        let turn = match kind {
            "message" => {
                let role = entry.get("role").and_then(Value::as_str).unwrap_or("");
                if role != "user" && role != "assistant" {
                    None
                } else {
                    entry
                        .get("content")
                        .and_then(Value::as_str)
                        .map(|text| (role.to_string(), text.trim().to_string()))
                }
            }
            "send-message" => entry
                .pointer("/message/content")
                .and_then(Value::as_str)
                .map(|text| ("assistant".to_string(), text.trim().to_string())),
            _ => None,
        };
        if let Some((role, text)) = turn {
            if !text.is_empty() {
                out.push((role, text));
            }
        }
    }
    out
}

fn replica_turns_for_agent(agent_id: &str) -> Vec<(String, String)> {
    let agent_id = agent_id.trim();
    if agent_id.is_empty() {
        return Vec::new();
    }
    let needle = format!("transcript.replicas.{agent_id}");
    let root = user_data_dir().join("sand-client-persistence");
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    for ent in entries.flatten() {
        let path = ent.path();
        if path.extension().and_then(|s| s.to_str()) != Some("blob") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let Some(decoded) = b32_decode_key(stem) else {
            continue;
        };
        if !decoded.contains(&needle) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        return turns_from_replica_value(&parsed);
    }
    Vec::new()
}

fn mark_replica_sync(store: &Store, session_id: &str) -> Result<(), String> {
    store.mutate_sessions(|s| {
        if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) {
            sess.extra.insert(EXTRA_REPLICA_SYNC.into(), json!(true));
        }
    })
}

/// Markdown-insensitive text used to match one reply across sources.
///
/// The Bot window (CDP innerText) shows rendered text: links keep only their
/// label, list markers / `**` / backticks are gone. The replica keeps raw
/// markdown. 两份去掉格式后再比，才认得出是同一条回复。
fn normalize_for_match(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    for raw_line in body.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() || line.starts_with("```") || line.starts_with("~~~") {
            continue;
        }
        // Horizontal rule / table separator rows render as nothing.
        if line.chars().count() >= 3 && line.chars().all(|c| matches!(c, '-' | '*' | '_' | ' ')) {
            continue;
        }
        if line.starts_with('|') && line.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) {
            continue;
        }
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
            line = line[hashes..].trim_start();
        }
        while let Some(rest) = line.strip_prefix('>') {
            line = rest.trim_start();
        }
        line = strip_list_marker(line);
        out.push_str(&strip_inline_markdown(line).replace('|', " "));
        out.push(' ');
    }
    // 全部去掉空白：窗口 innerText 会在行内链接前后插换行，中文又没有空格分词。
    out.split_whitespace().collect::<String>()
}

fn strip_list_marker(line: &str) -> &str {
    for marker in ["- [ ] ", "- [x] ", "- ", "* ", "+ ", "• "] {
        if let Some(rest) = line.strip_prefix(marker) {
            return rest.trim_start();
        }
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=3).contains(&digits) {
        let rest = &line[digits..];
        if let Some(rest) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return rest.trim_start();
        }
    }
    line
}

/// Stable identity for a `data:image` payload. Alt text alone is shared by
/// unrelated replies, and dropping the payload lets a later plain bubble
/// overwrite the stored image.
fn image_match_token(url: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in url.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("image:{hash:x}")
}

fn data_image_urls(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(rel) = rest.find("data:image/") {
        let start = rel;
        let tail = &rest[start..];
        let end = tail
            .find(|c: char| c == ')' || c.is_whitespace())
            .unwrap_or(tail.len());
        out.push(tail[..end].to_string());
        rest = &tail[end..];
    }
    out
}

/// A row that already stores an image keeps it unless `incoming` still has
/// that same payload.
fn incoming_keeps_images(current: &str, incoming: &str) -> bool {
    data_image_urls(current)
        .into_iter()
        .all(|url| incoming.contains(&url))
        && current.split(crate::artifacts::PREFIX).skip(1).all(|tail| {
            let reference = tail.split(|c: char| c == ')' || c.is_whitespace()).next().unwrap_or("");
            incoming.contains(&format!("{}{reference}", crate::artifacts::PREFIX))
        })
}

/// `[text](url)` / `![alt](url)` -> text, then drop `**` `__` `~~` and backticks.
/// `data:image` payloads keep a hash so the alt is not the whole identity.
fn strip_inline_markdown(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let open = if c == '[' {
            Some(i)
        } else if c == '!' && chars.get(i + 1) == Some(&'[') {
            Some(i + 1)
        } else {
            None
        };
        if let Some(open) = open {
            if let Some((close, url_end)) = md_link_span(&chars, open) {
                let url: String = chars[close + 2..url_end].iter().collect();
                if url.starts_with(crate::artifacts::PREFIX) { out.push_str(&image_match_token(&url)); }
                if c == '!' {
                    if url.starts_with("data:image/") {
                        out.push_str(&image_match_token(&url));
                    }
                }
                out.extend(&chars[open + 1..close]);
                i = url_end + 1;
                continue;
            }
        }
        if c == '<' {
            // Autolink `<https://…>` renders as the bare URL.
            if let Some(len) = chars[i + 1..].iter().position(|&ch| ch == '>') {
                let inner: String = chars[i + 1..i + 1 + len].iter().collect();
                if inner.starts_with("http://") || inner.starts_with("https://") {
                    out.push_str(&inner);
                    i += len + 2;
                    continue;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out.replace("**", "")
        .replace("__", "")
        .replace("~~", "")
        .replace('`', "")
}

/// `chars[open] == '['`. Returns (index of `]`, index of the closing `)`).
fn md_link_span(chars: &[char], open: usize) -> Option<(usize, usize)> {
    let mut depth = 0i32;
    let mut close = None;
    for (j, &ch) in chars.iter().enumerate().skip(open) {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(j);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let mut paren = 0i32;
    for (k, &ch) in chars.iter().enumerate().skip(close + 1) {
        match ch {
            '(' => paren += 1,
            ')' => {
                paren -= 1;
                if paren == 0 {
                    return Some((close, k));
                }
            }
            _ => {}
        }
    }
    None
}

/// Identity used to decide a journal line is already in the session.
///
/// Phone sends store `![name](data:image/…)` plus the caption. The Bot journal
/// stores that caption alone. Those are one user turn. Both roles are then
/// markdown-normalized so the window's plain text and the replica's markdown
/// of one reply share an identity.
fn turn_identity(role: &str, body: &str) -> (String, String) {
    let text = if role == "user" {
        crate::wait::plain_user_text(body)
    } else {
        body.to_string()
    };
    (role.to_string(), normalize_for_match(&text))
}

fn turns_share_anchor(role_a: &str, body_a: &str, role_b: &str, body_b: &str) -> bool {
    if role_a != role_b {
        return false;
    }
    let (_, left) = turn_identity(role_a, body_a);
    let (_, right) = turn_identity(role_b, body_b);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    bodies_share_anchor(&left, &right)
}

fn normalized_output_turns(store: &Store, session_id: &str, turns: &[(String, String)]) -> Vec<(String, String)> {
    turns.iter().map(|(role, text)| (role.clone(), if role == "assistant" {
        store.assistant_output(session_id, text)
    } else { text.clone() })).collect()
}

fn append_missing_turns(
    store: &Store,
    session_id: &str,
    turns: &[(String, String)],
) -> Result<u32, String> {
    if turns.is_empty() {
        return Ok(0);
    }
    let turns = normalized_output_turns(store, session_id, turns);
    let mut appended = 0u32;
    store.mutate_sessions(|s| {
        let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
            return;
        };
        let mut seen: HashSet<(String, String)> = sess
            .messages
            .iter()
            .map(|m| turn_identity(&m.role, &m.body))
            .filter(|(_, text)| !text.is_empty())
            .collect();
        for (role, text) in &turns {
            let key = turn_identity(role, text);
            if key.1.is_empty() || !seen.insert(key) {
                continue;
            }
            sess.messages.push(crate::store::Message {
                id: crate::store::gen_id("m"),
                role: role.clone(),
                ts: crate::store::now_ms(),
                body: text.clone(),
                extra: Default::default(),
            });
            appended += 1;
        }
    })?;
    Ok(appended)
}

/// Exact match, or a prefix long enough to be one reply growing.
/// Callers pass [`normalize_for_match`] output. A short prefix such as
/// 「好的」against 「好的，我来看」is a different reply.
fn bodies_share_anchor(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (short, long) = if a.chars().count() <= b.chars().count() {
        (a, b)
    } else {
        (b, a)
    };
    long.starts_with(short) && short.chars().count() >= SELF_HEAL_MIN_PREFIX_CHARS
}

/// `incoming` is `stored` grown. Both are [`normalize_for_match`] output.
fn normalized_key_extends(stored: &str, incoming: &str) -> bool {
    incoming.chars().count() > stored.chars().count() && incoming.starts_with(stored)
}

/// `have` already contains `want` (equal, or a longer string that starts with it).
fn normalized_covers(have: &str, want: &str) -> bool {
    have == want || (have.chars().count() > want.chars().count() && have.starts_with(want))
}

/// The live assistant row is still a long-enough prefix of `incoming`.
///
/// A user row, an equal body, or a live body that already extends `incoming`
/// is not waiting on this replica. Callers use this after a refresh that wrote
/// nothing, so a stale snapshot cannot append a second copy.
fn live_replica_still_short(
    store: &Store,
    session_id: &str,
    row: &TailRow,
    incoming: &str,
) -> bool {
    if row.role != "assistant" {
        return false;
    }
    store.read(|data| {
        let Some(msg) = data
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| s.messages.iter().find(|m| m.id == row.id))
        else {
            return false;
        };
        if msg.role != "assistant" || is_progress_body(&msg.body) {
            return false;
        }
        let n_row = normalize_for_match(msg.body.trim());
        let n_in = normalize_for_match(incoming.trim());
        n_row.chars().count() >= SELF_HEAL_MIN_PREFIX_CHARS && normalized_key_extends(&n_row, &n_in)
    })
}

/// The stored row already holds `text`, or a longer body that starts with it.
fn live_body_covers(store: &Store, session_id: &str, message_id: &str, text: &str) -> bool {
    store.read(|data| {
        let Some(msg) = data
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| s.messages.iter().find(|m| m.id == message_id))
        else {
            return false;
        };
        if is_progress_body(&msg.body) {
            return false;
        }
        let n_row = normalize_for_match(msg.body.trim());
        let n_in = normalize_for_match(text.trim());
        !n_row.is_empty() && !n_in.is_empty() && normalized_covers(&n_row, &n_in)
    })
}

fn message_is_dom_preview(msg: &crate::store::Message) -> bool {
    msg.extra.get(EXTRA_MSG_SOURCE).and_then(Value::as_str) == Some(MSG_SOURCE_DOM)
}

/// Where an imported turn list came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnSource {
    /// On-disk transcript replica: markdown, the truth for finished replies.
    Replica,
    /// Bot window via CDP innerText: plain text, a provisional preview only.
    Dom,
}

/// One Linger message as seen by the tail importer.
#[derive(Debug, Clone)]
struct TailRow {
    id: String,
    role: String,
    body: String,
    dom: bool,
}

/// Write `body` onto one message. `dom: Some(false)` clears the preview tag,
/// `Some(true)` sets it, `None` leaves it.
fn replace_message_body(
    store: &Store,
    session_id: &str,
    message_id: &str,
    body: &str,
    dom: Option<bool>,
) -> Result<bool, String> {
    let output = store.assistant_output(session_id, body);
    let body = output.as_str();
    store.mutate_sessions(|s| {
        let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
            return false;
        };
        let Some(msg) = sess.messages.iter_mut().find(|m| m.id == message_id) else {
            return false;
        };
        msg.body = body.to_string();
        match dom {
            Some(true) => {
                msg.extra
                    .insert(EXTRA_MSG_SOURCE.into(), json!(MSG_SOURCE_DOM));
            }
            Some(false) => {
                msg.extra.remove(EXTRA_MSG_SOURCE);
            }
            None => {}
        }
        true
    })
}

/// Bring one aligned Linger assistant row up to date with `incoming`.
///
/// Compared on the live row, under the store lock. Replica upgrades a row when
/// both normalize to the same reply, or when the row is already a prefix of at
/// least [`SELF_HEAL_MIN_PREFIX_CHARS`] and `incoming` is that reply grown.
/// A shorter replica waits. An image payload already on the row is kept unless
/// `incoming` has it too. Dom: only grows a row that is itself a preview;
/// never touches a replica row.
fn refresh_aligned_row(
    store: &Store,
    session_id: &str,
    row: &TailRow,
    incoming: &str,
    source: TurnSource,
) -> Result<u32, String> {
    if row.role != "assistant" || is_progress_body(&row.body) || is_progress_body(incoming) {
        return Ok(0);
    }
    let incoming = incoming.trim();
    if incoming.is_empty() {
        return Ok(0);
    }
    // Decide against the live row. A snapshot taken before this lock can be a
    // shorter preview that the mirror has already grown.
    store.mutate_sessions(|s| {
        let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
            return 0;
        };
        let Some(msg) = sess.messages.iter_mut().find(|m| m.id == row.id) else {
            return 0;
        };
        if msg.role != "assistant" || is_progress_body(&msg.body) {
            return 0;
        }
        let current_owned = msg.body.clone();
        let current = current_owned.trim();
        let n_row = normalize_for_match(current);
        let n_in = normalize_for_match(incoming);
        if n_row.is_empty() || n_in.is_empty() || !incoming_keeps_images(current, incoming) {
            return 0;
        }
        let dom = message_is_dom_preview(msg);
        let same = n_row == n_in;
        let longer_prefix =
            n_in.chars().count() > n_row.chars().count() && n_in.starts_with(&n_row);
        match source {
            TurnSource::Replica => {
                // The same reply growing, tagged or not. A short prefix such as 「好的」is not.
                let grown = longer_prefix
                    && n_row.chars().count() >= SELF_HEAL_MIN_PREFIX_CHARS;
                if !same && !grown {
                    return 0;
                }
                if current == incoming && !dom {
                    return 0;
                }
                msg.body = incoming.to_string();
                msg.extra.remove(EXTRA_MSG_SOURCE);
                u32::from(current != incoming)
            }
            TurnSource::Dom => {
                if dom && longer_prefix {
                    msg.body = incoming.to_string();
                    return 1;
                }
                0
            }
        }
    })
}

/// Append the ordered suffix of `incoming` the session does not already have.
/// `incoming` is a replica (markdown) list; see [`append_unshared_tail_from`].
fn append_unshared_tail(
    store: &Store,
    session_id: &str,
    incoming: &[(String, String)],
) -> Result<u32, String> {
    append_unshared_tail_from(store, session_id, incoming, TurnSource::Replica)
}

/// Append the ordered suffix of `incoming` that the session does not already have.
///
/// The anchor is the last shared role+body (normalized exact or prefix). A
/// non-empty session with no shared anchor is left unchanged, so a mixed
/// history is not reordered. An empty session adopts `incoming` from the start.
///
/// Rows after the anchor are merged in order instead of blindly appended:
/// in a replicaSync session a replica reply replaces the window preview of the
/// same turn in place (same id/ts, so the UI does not jump), and a window
/// reply never lands on top of a replica row. Returns appended + updated rows.
fn append_unshared_tail_from(
    store: &Store,
    session_id: &str,
    incoming: &[(String, String)],
    source: TurnSource,
) -> Result<u32, String> {
    if incoming.is_empty() {
        return Ok(0);
    }
    let output_turns = normalized_output_turns(store, session_id, incoming);
    let incoming = output_turns.as_slice();
    let (linger, replica_sync): (Vec<TailRow>, bool) = store.read(|data| {
        let Some(sess) = data.sessions.sessions.iter().find(|s| s.id == session_id) else {
            return (Vec::new(), false);
        };
        let rows = sess
            .messages
            .iter()
            .filter(|m| m.role == "user" || m.role == "assistant")
            .filter(|m| !is_progress_body(&m.body))
            .filter(|m| !m.body.trim().is_empty())
            .map(|m| TailRow {
                id: m.id.clone(),
                role: m.role.clone(),
                body: m.body.trim().to_string(),
                dom: message_is_dom_preview(m),
            })
            .collect();
        let synced = sess
            .extra
            .get(EXTRA_REPLICA_SYNC)
            .and_then(Value::as_bool)
            .unwrap_or(false);
        (rows, synced)
    });
    // replicaSync 关着就保持旧行为：窗口文本不打预览标记，也不跳过 replica 行。
    let tag_dom = source == TurnSource::Dom && replica_sync;
    // Normalize once; this runs every 2s on the active session.
    let inc_keys: Vec<(String, String)> = incoming
        .iter()
        .map(|(role, body)| turn_identity(role, body))
        .collect();
    let row_keys: Vec<(String, String)> = linger
        .iter()
        .map(|row| turn_identity(&row.role, &row.body))
        .collect();
    let share = |a: &(String, String), b: &(String, String)| {
        a.0 == b.0 && !a.1.is_empty() && !b.1.is_empty() && bodies_share_anchor(&a.1, &b.1)
    };

    let mut changed = 0u32;
    let (start, mut cursor) = if linger.is_empty() {
        (0, 0)
    } else {
        let last = linger.len() - 1;
        let mut anchor = None;
        for (i, key) in inc_keys.iter().enumerate().rev() {
            if share(key, &row_keys[last]) {
                anchor = Some((last, i));
                break;
            }
        }
        if anchor.is_none() {
            'outer: for (k, row_key) in row_keys.iter().enumerate().rev() {
                for (i, key) in inc_keys.iter().enumerate().rev() {
                    if share(key, row_key) {
                        anchor = Some((k, i));
                        break 'outer;
                    }
                }
            }
        }
        let Some((k, i)) = anchor else {
            return Ok(0);
        };
        // Refresh the anchor and the assistant rows of the same turn before it.
        // A longer replica that did not land stays in the forward pass.
        let mut anchor_unapplied = false;
        let (mut k2, mut i2) = (k, i);
        loop {
            let row = &linger[k2];
            let (br, bb) = &incoming[i2];
            if row.role != *br {
                break;
            }
            let same = share(&inc_keys[i2], &row_keys[k2]);
            if !same {
                break;
            }
            let wrote = refresh_aligned_row(store, session_id, row, bb, source)?;
            changed += wrote;
            // Only a live assistant row that is still the shorter prefix stays
            // in the forward pass. User rows and a preview that already grew
            // past this replica are consumed.
            if k2 == k
                && wrote == 0
                && source == TurnSource::Replica
                && live_replica_still_short(store, session_id, row, bb)
            {
                anchor_unapplied = true;
            }
            if row.role != "assistant" || k2 == 0 || i2 == 0 {
                break;
            }
            k2 -= 1;
            i2 -= 1;
        }
        (if anchor_unapplied { i } else { i + 1 }, k + 1)
    };

    for (idx, (role, text)) in incoming.iter().enumerate().skip(start) {
        if is_progress_body(text) {
            continue;
        }
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if let Some(row) = linger.get(cursor) {
            if row.role == *role {
                let same = share(&inc_keys[idx], &row_keys[cursor]);
                // 同一条回复的窗口预览才就地换成 replica。短前缀对不上就追加，不盖掉。
                let replace_preview = source == TurnSource::Replica
                    && row.dom
                    && role == "assistant"
                    && same;
                // 窗口文本对上同一条 replica 才跳过。对不上的下一句要追加。
                let replica_has_it = source == TurnSource::Dom
                    && replica_sync
                    && !row.dom
                    && role == "assistant"
                    && same;
                if same || replace_preview || replica_has_it {
                    let wrote = refresh_aligned_row(store, session_id, row, text, source)?;
                    changed += wrote;
                    // 活正文仍是更短前缀、而且这次没写上，才留到追加。
                    let refused_growth = source == TurnSource::Replica
                        && wrote == 0
                        && live_replica_still_short(store, session_id, row, text);
                    if !refused_growth {
                        cursor += 1;
                        continue;
                    }
                }
            }
        }
        let last = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|s| s.id == session_id)
                .and_then(|s| s.messages.last())
                .map(|m| TailRow {
                    id: m.id.clone(),
                    role: m.role.clone(),
                    body: m.body.trim().to_string(),
                    dom: message_is_dom_preview(m),
                })
        });
        if let Some(last) = last {
            let (left_role, left) = turn_identity(&last.role, &last.body);
            let right = &inc_keys[idx].1;
            if left_role == *role && !left.is_empty() && left == *right {
                changed += refresh_aligned_row(store, session_id, &last, text, source)?;
                continue;
            }
        }
        match store.op_append_message_returning_id(session_id, role.clone(), text.to_string(), true)
        {
            Ok(Some(id)) => {
                if tag_dom && role == "assistant" {
                    replace_message_body(store, session_id, &id, text, Some(true))?;
                }
                changed += 1;
            }
            Ok(None) => break,
            Err(e) => {
                eprintln!("[grok-bot] tail append err: {e}");
                break;
            }
        }
    }
    Ok(changed)
}

/// Earlier message of the first adjacent assistant pair that is one reply
/// stored twice (window plain text + replica markdown), scanning from `from`.
fn find_adjacent_dup(messages: &[crate::store::Message], from: usize) -> Option<usize> {
    let from = from.min(messages.len());
    messages[from..]
        .windows(2)
        .position(|w| is_adjacent_dup(&w[0], &w[1]))
        .map(|p| p + from)
}

fn is_adjacent_dup(a: &crate::store::Message, b: &crate::store::Message) -> bool {
    if a.role != "assistant" || b.role != "assistant" {
        return false;
    }
    if is_progress_body(&a.body) || is_progress_body(&b.body) {
        return false;
    }
    let na = normalize_for_match(&a.body);
    let nb = normalize_for_match(&b.body);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb {
        return true;
    }
    // DOM 预览也不免除长度下限。「好的」开头的另一条回复不是这一条的后文。
    nb.len() > na.len() && nb.starts_with(&na) && na.chars().count() >= SELF_HEAL_MIN_PREFIX_CHARS
}

/// 自愈：相邻两条 assistant 去格式后相同（或前一条是后一条的截断），删掉前一条。
///
/// Only adjacent assistant pairs, so a reply repeated after a user turn stays.
/// The later row keeps its id/ts; it takes the earlier body only when that one
/// is the replica copy and the later is still a window preview. `full = false`
/// scans just the tail. Returns the number of rows removed.
fn collapse_adjacent_assistant_dups(
    store: &Store,
    session_id: &str,
    full: bool,
) -> Result<u32, String> {
    const TAIL: usize = 8;
    let from_for = |len: usize| if full { 0 } else { len.saturating_sub(TAIL) };
    let needs = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .is_some_and(|s| find_adjacent_dup(&s.messages, from_for(s.messages.len())).is_some())
    });
    if !needs {
        return Ok(0);
    }
    store.mutate_sessions(|s| {
        let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
            return 0;
        };
        let mut removed = 0u32;
        let mut from = from_for(sess.messages.len());
        while let Some(i) = find_adjacent_dup(&sess.messages, from) {
            let earlier = sess.messages.remove(i);
            let later = &mut sess.messages[i];
            let earlier_dom = message_is_dom_preview(&earlier);
            let later_dom = message_is_dom_preview(later);
            let n_earlier = normalize_for_match(&earlier.body);
            let n_later = normalize_for_match(&later.body);
            let same = n_earlier == n_later;
            // Replica markdown wins only when it is not a shorter prefix of the
            // preview the window already showed, and it still carries every image.
            let later_extends = n_later.chars().count() > n_earlier.chars().count()
                && n_later.starts_with(&n_earlier);
            let take_earlier = !later_extends
                && incoming_keeps_images(&later.body, &earlier.body)
                && ((later_dom && !earlier_dom)
                    || (same
                        && earlier_dom == later_dom
                        && earlier.body.len() > later.body.len()));
            if take_earlier {
                later.body = earlier.body.clone();
                if earlier_dom {
                    later
                        .extra
                        .insert(EXTRA_MSG_SOURCE.into(), json!(MSG_SOURCE_DOM));
                } else {
                    later.extra.remove(EXTRA_MSG_SOURCE);
                }
            }
            eprintln!(
                "[grok-bot] self-heal session={session_id} drop dup {} keep {}",
                earlier.id, later.id
            );
            removed += 1;
            from = i.saturating_sub(1);
        }
        removed
    })
}

/// Bind `agent_id` to one grokbot session and append `turns` when that session
/// is replica-synced. An older session without the flag is left unchanged.
/// Returns `(created, appended)`.
fn sync_agent_session(
    store: &Store,
    agent_id: &str,
    agent_name: &str,
    turns: &[(String, String)],
) -> Result<(bool, u32), String> {
    let id = agent_id.trim();
    if id.is_empty() {
        return Ok((false, 0));
    }
    let (sid, created) = if let Some(existing) = session_id_for_agent(store, id) {
        if !session_replica_sync(store, &existing) {
            return Ok((false, 0));
        }
        (existing, false)
    } else {
        let previous_active = store.read(|d| d.sessions.active_session_id.clone());
        let sid = mint_bound_session_id(id);
        seed_session(store, &sid, "", Some(id), Some(agent_name))?;
        // op_upsert_empty_session selects the new row. Put the previous
        // selection back so listing agents does not retarget Grok Bot.
        if previous_active.as_deref() != Some(sid.as_str()) {
            store.op_set_active(previous_active)?;
        }
        mark_replica_sync(store, &sid)?;
        eprintln!("[grok-bot] ensure session agent={id} created={sid}");
        (sid, true)
    };
    // Ensure existing rows also carry the current account stamp.
    if let Some(acct) = read_current_account_id() {
        let _ = store.mutate_sessions(|s| {
            if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == sid) {
                if session_bot_account_id(sess).is_none() {
                    sess.extra.insert(EXTRA_BOT_ACCOUNT_ID.into(), json!(acct));
                }
            }
        });
    }
    let n = append_missing_turns(store, &sid, turns)?;
    if n > 0 {
        eprintln!("[grok-bot] replica import session={sid} agent={id} appended={n}");
    }
    Ok((created, n))
}

/// Explicit create: reuse the Linger row already bound to this agent.
///
/// An empty row that has never imported its replica gets that transcript once.
/// A row that already has messages stays as it is, so a historical mixed
/// session is not split. The returned session becomes active. Auto-ensure does
/// not use this path and still restores the previous active id.
pub fn bind_agent_session(
    store: &Store,
    cwd: &str,
    agent_id: &str,
    agent_name: Option<&str>,
) -> Result<String, String> {
    with_account_control(|| {
        let profile = managed::active_profile(store, Client::GrokBot)?;
        let adopt = || {
            if let Some(profile) = &profile {
                validate_account_agent(agent_id.trim(), &profile.identity.key)?;
            }
            let turns = replica_turns_for_agent(agent_id);
            adopt_agent_session(store, cwd, agent_id, agent_name.unwrap_or(""), &turns, profile.as_ref())
        };
        if let Some(profile) = &profile {
            managed::with_binding(store, Client::GrokBot, profile, adopt)
        } else {
            adopt()
        }
    })
}

pub(crate) fn seed_unbound_session(store: &Store, id: &str, cwd: &str, name: Option<&str>) -> Result<(), String> {
    with_account_control(|| {
        let profile = managed::active_profile(store, Client::GrokBot)?;
        if let Some(profile) = &profile {
            return managed::with_binding(store, Client::GrokBot, profile, || {
                managed::verify_identity(Client::GrokBot, profile, observe_managed_account()?)?;
                seed_session_with_profile(store, id, cwd, None, name, Some(profile))
            });
        }
        seed_session(store, id, cwd, None, name)
    })
}

fn adopt_agent_session(
    store: &Store,
    cwd: &str,
    agent_id: &str,
    agent_name: &str,
    turns: &[(String, String)],
    profile: Option<&Profile>,
) -> Result<String, String> {
    let id = agent_id.trim();
    if id.is_empty() {
        return Err("agentId 为空".into());
    }
    let account = profile.map(|profile| profile.identity.key.clone()).or_else(read_current_account_id);
    if let Some(existing) = session_id_for_account_agent(store, id, account.as_deref()) {
        if let Some(profile) = profile {
            store.mutate_sessions(|data| {
                let row = data.sessions.iter_mut().find(|row| row.id == existing).ok_or("Grok Bot 会话不存在")?;
                let binding = row.extra.entry(managed::SESSION_ACCOUNT).or_insert_with(|| json!(profile.id));
                if *binding != profile.id { return Err("Grok Bot 会话已绑定其他账号"); }
                row.extra.entry(EXTRA_BOT_ACCOUNT_ID).or_insert_with(|| json!(profile.identity.key));
                Ok(())
            })?.map_err(str::to_owned)?;
        }
        store.op_set_active(Some(existing.clone()))?;
        let cwd = cwd.trim();
        if !cwd.is_empty() {
            let has_workspace = store.read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == existing)
                    .and_then(|s| s.workspace.as_deref())
                    .map(|w| !w.trim().is_empty())
                    .unwrap_or(false)
            });
            if !has_workspace {
                let _ = store.op_restamp_workspace(&existing, cwd);
            }
        }
        let (empty, synced) = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == existing)
                .map(|s| {
                    let synced = s
                        .extra
                        .get(EXTRA_REPLICA_SYNC)
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    (s.messages.is_empty(), synced)
                })
                .unwrap_or((false, false))
        });
        if empty && !synced {
            let n = append_unshared_tail(store, &existing, turns)?;
            mark_replica_sync(store, &existing)?;
            eprintln!("[grok-bot] bind reuse session={existing} agent={id} imported={n}");
        }
        if let Some(acct) = account {
            let _ = store.mutate_sessions(|s| {
                if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == existing) {
                    if session_bot_account_id(sess).is_none() {
                        sess.extra.insert(EXTRA_BOT_ACCOUNT_ID.into(), json!(acct));
                    }
                }
            });
        }
        return Ok(existing);
    }

    let name = agent_name.trim();
    let sid = mint_bound_session_id(id);
    seed_session_with_profile(
        store,
        &sid,
        cwd,
        Some(id),
        if name.is_empty() { None } else { Some(name) },
        profile,
    )?;
    let n = append_unshared_tail(store, &sid, turns)?;
    mark_replica_sync(store, &sid)?;
    eprintln!("[grok-bot] bind create session={sid} agent={id} imported={n}");
    Ok(sid)
}

/// One Linger session per Bot agent that does not already have one.
///
/// Existing sessions without `replicaSync` (the historical linger row) are not
/// rewritten. Newly created rows import that agent's local transcript replica.
/// Ensure one Linger session per agent in `agents`.
///
/// Callers must pass the slice already returned by this refresh's `resolve_agents`
/// / `list_agents` path — do not re-scan roster-first here, or a fresh CDP/cache
/// list can be ignored and new agents missed.

/// Soft-delete (move to trash) all grok-bot sessions in a sidebar agent group.
///
/// - `agent_id` non-empty: sessions whose `extra.botAgentId` matches (case-sensitive id).
/// - `unbound == true` (and empty agent_id): sessions with platform=grok-bot and no botAgentId.
///
/// Uses the same trash path as `delete_session` so users can restore via session ID.
pub fn delete_agent_group_sessions(
    store: &Store,
    wait: &crate::wait::WaitState,
    agent_id: &str,
    unbound: bool,
    mobile: Option<&crate::mobile::MobileState>,
    skip_protected: bool,
) -> Result<Value, String> {
    let agent_id = agent_id.trim();
    if agent_id.is_empty() && !unbound {
        return Err("agentId 为空".into());
    }
    let account = read_current_account_id();
    let ids: Vec<String> = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|sess| session_is_grok_bot(sess))
            .filter(|sess| session_listed_for_account(sess, account.as_deref()))
            .filter(|sess| {
                let bound = sess
                    .extra
                    .get(EXTRA_BOT_AGENT_ID)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if unbound {
                    bound.is_empty()
                } else {
                    bound == agent_id
                }
            })
            .map(|sess| sess.id.clone())
            .collect()
    });
    let result = crate::commands::recycle_sessions(store, wait, Some(&ids), mobile, skip_protected)?;
    Ok(json!({
        "ok": true,
        "deleted": result.deleted_ids.len(),
        "deletedIds": result.deleted_ids,
        "recycleVersions": result.recycle_versions,
        "cleanupWarning": result.cleanup_warning,
        "droppedWaits": result.dropped_waits,
        "blocked": result.blocked,
        "agentId": agent_id,
        "unbound": unbound,
    }))
}

pub fn ensure_missing_agent_sessions(store: &Store, agents: &[BotAgent]) -> Result<usize, String> {
    let mut created = 0usize;
    let mut appended = 0u32;
    for agent in agents {
        let id = agent.id.trim();
        if id.is_empty() {
            continue;
        }
        let turns = replica_turns_for_agent(id);
        let (is_new, n) = sync_agent_session(store, id, agent.name.as_str(), &turns)?;
        if is_new {
            created += 1;
        }
        appended += n;
    }
    if created > 0 || appended > 0 {
        crate::bridge::request_state_push();
    }
    Ok(created)
}

const OBSERVE_NOTE: &str =
    "assistant mirroring: CDP poll .sand-message[data-role=assistant] after Linger send; session may bind botAgentId and focus via deep-link/CDP before type";
const SILENT_OBSERVE_NOTE: &str =
    "phone send uses in-page sendPrompt and snapshotsFor; it does not focus the Bot chat";

/// Base64 payload cap for one image attached through the Bot file input.
const OUTBOUND_IMAGE_MAX_B64_CHARS: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize, Serialize)]
struct PendingSend {
    text: String,
    images: Vec<Value>,
    delivery_id: Option<String>,
    /// Phone send. Must not take or focus the Grok Bot window.
    silent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<QueueOwner>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct QueueOwner {
    agent: String,
    expected: Option<String>,
    account: Option<String>,
}

impl QueueOwner {
    fn receipt(&self, token: String) -> DesktopJournalReceipt {
        DesktopJournalReceipt {
            token, agent: self.agent.clone(), expected: self.expected.clone(),
            account: self.account.clone(), nonce: None, renderer: None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct PendingJournalSend {
    receipt: DesktopJournalReceipt,
    id: String,
    fingerprint: String,
    message: crate::store::Message,
    marker: String,
    accepted: bool,
    #[serde(default)]
    from_queue: bool,
    #[serde(default)]
    fallback: bool,
    #[serde(default)]
    silent: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    confirmed_unsent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stop: Option<PendingSendStop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stop_attempt: Option<PendingStopAttempt>,
}

#[derive(Clone, Deserialize, Serialize)]
struct PendingStopAttempt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<NativeStopRun>,
    scope: crate::wait::StopScope,
    interrupted: bool,
}

impl PendingJournalSend {
    fn uses_dom(&self) -> bool { self.fallback && !self.silent }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum PendingSendStop {
    Requested,
    Revoked,
    AcceptedWithoutTarget,
}

#[derive(Deserialize, Serialize)]
struct SettledJournalSend {
    receipt: DesktopJournalReceipt,
    fingerprint: String,
    accepted: bool,
    #[serde(default)]
    cancelled_before_submit: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rejected_before_submit: bool,
}

fn send_fingerprint(text: &str, images: &[Value]) -> String {
    let bytes = serde_json::to_vec(&json!([text, images])).expect("Grok Bot message JSON");
    format!("{:x}", Sha256::digest(bytes))
}

fn journal_unknown(id: &str) -> String {
    format!("{JOURNAL_UNKNOWN} [requestId={id}]")
}

struct SendGate {
    busy: HashSet<String>,
    queue: HashMap<String, VecDeque<PendingSend>>,
    journal_pending: HashMap<String, PendingJournalSend>,
    restored_queues: HashMap<String, u8>,
    /// Linger session that currently owns the Grok Bot window.
    desktop: Option<String>,
    /// Other sessions waiting for that window, in arrival order.
    parked: VecDeque<String>,
}

#[derive(Debug)]
enum SendAdmit {
    Now(PendingSend),
    /// `parked_for_desktop` means another session owns the window, so this
    /// session is not already replying and the caller should mark it.
    Queued {
        parked_for_desktop: bool,
    },
}

#[derive(Debug)]
enum SendStep {
    Next(PendingSend),
    /// This session went idle and `desktop` now belongs to the parked session.
    Handoff(String, PendingSend),
    /// Next desktop send needs the window, and another session still owns it.
    /// The item stays queued. Do not end 「回复中」.
    Yielded,
    PendingReceipt,
    Idle,
}

impl SendGate {
    fn new() -> Self {
        Self {
            busy: HashSet::new(),
            queue: HashMap::new(),
            journal_pending: HashMap::new(),
            restored_queues: HashMap::new(),
            desktop: None,
            parked: VecDeque::new(),
        }
    }

    /// An unrelated running desktop chat must not block an exact-agent send.
    /// Reuse the phone's by-ID path and mirror rather than stealing its window.
    /// Choose while holding the gate so admission and window ownership agree.
    fn admit_independent(&mut self, session_id: &str, mut pending: PendingSend) -> SendAdmit {
        if self.desktop.as_deref().is_some_and(|owner| owner != session_id) {
            pending.silent = true;
        }
        self.try_queue(session_id, pending)
    }

    /// Same-session sends queue behind the one already in flight.
    /// A different desktop session parks until `desktop` is free.
    /// A silent phone send never takes the window and never parks, so it can
    /// run while another session is focused.
    fn try_queue(&mut self, session_id: &str, pending: PendingSend) -> SendAdmit {
        if self.busy.contains(session_id) {
            self.queue
                .entry(session_id.to_string())
                .or_default()
                .push_back(pending);
            return SendAdmit::Queued {
                parked_for_desktop: false,
            };
        }
        if pending.silent {
            self.busy.insert(session_id.to_string());
            return SendAdmit::Now(pending);
        }
        if self
            .desktop
            .as_deref()
            .is_some_and(|owner| owner != session_id)
        {
            self.busy.insert(session_id.to_string());
            self.queue
                .entry(session_id.to_string())
                .or_default()
                .push_back(pending);
            if !self.parked.iter().any(|id| id == session_id) {
                self.parked.push_back(session_id.to_string());
            }
            return SendAdmit::Queued {
                parked_for_desktop: true,
            };
        }
        self.busy.insert(session_id.to_string());
        self.desktop = Some(session_id.to_string());
        SendAdmit::Now(pending)
    }

    fn pop_one_queued(&mut self, session_id: &str) -> Option<PendingSend> {
        let next = {
            let queue = self.queue.get_mut(session_id)?;
            queue.pop_front()
        };
        if self
            .queue
            .get(session_id)
            .is_some_and(|queue| queue.is_empty())
        {
            self.queue.remove(session_id);
        }
        next
    }

    /// Next keeps `desktop`. Idle does not clear it: the caller releases the
    /// window and takes the next parked send under the same lock.
    fn pop_or_idle(&mut self, session_id: &str) -> SendStep {
        if let Some(pending) = self.pop_one_queued(session_id) {
            self.busy.insert(session_id.to_string());
            return SendStep::Next(pending);
        }
        self.busy.remove(session_id);
        self.queue.remove(session_id);
        SendStep::Idle
    }

    fn release_desktop(&mut self, session_id: &str) {
        if self.desktop.as_deref() == Some(session_id) {
            self.desktop = None;
        }
    }

    /// Pop the next parked send only while nobody owns the window.
    fn take_parked(&mut self) -> Option<(String, PendingSend)> {
        if self.desktop.is_some() {
            return None;
        }
        while let Some(session_id) = self.parked.pop_front() {
            if let Some(pending) = self.pop_one_queued(&session_id) {
                self.busy.insert(session_id.clone());
                self.desktop = Some(session_id.clone());
                return Some((session_id, pending));
            }
            self.busy.remove(&session_id);
        }
        None
    }

    /// Same-session queue first. A silent item does not claim the window.
    /// A desktop item claims it when free, or yields when another session owns
    /// it. On idle, release this session's desktop and hand the window to the
    /// next parked session before the lock is dropped.
    fn pop_or_finish(&mut self, session_id: &str) -> SendStep {
        if self.journal_pending.contains_key(session_id) || self.restored_queues.contains_key(session_id) {
            return SendStep::PendingReceipt;
        }
        if let Some(pending) = self.pop_one_queued(session_id) {
            self.busy.insert(session_id.to_string());
            if pending.silent {
                // Nobody parked: drop the window so another session can focus
                // during this phone reply. Someone parked: keep it so a new
                // send cannot cut that queue.
                if self.desktop.as_deref() == Some(session_id) && self.parked.is_empty() {
                    self.desktop = None;
                }
                return SendStep::Next(pending);
            }
            if self
                .desktop
                .as_deref()
                .is_some_and(|owner| owner != session_id)
            {
                self.queue
                    .entry(session_id.to_string())
                    .or_default()
                    .push_front(pending);
                if !self.parked.iter().any(|id| id == session_id) {
                    self.parked.push_back(session_id.to_string());
                }
                return SendStep::Yielded;
            }
            if self.desktop.is_none() {
                self.desktop = Some(session_id.to_string());
            }
            return SendStep::Next(pending);
        }
        self.busy.remove(session_id);
        self.queue.remove(session_id);
        self.release_desktop(session_id);
        match self.take_parked() {
            Some((id, pending)) => SendStep::Handoff(id, pending),
            None => SendStep::Idle,
        }
    }

    fn end_idle(&mut self, session_id: &str) {
        self.busy.remove(session_id);
        self.queue.remove(session_id);
        self.journal_pending.remove(session_id);
        self.restored_queues.remove(session_id);
        self.parked.retain(|id| id != session_id);
        self.release_desktop(session_id);
    }

    fn queued_len(&self, session_id: &str) -> usize {
        self.queue.get(session_id).map(|q| q.len()).unwrap_or(0)
            + usize::from(self.journal_pending.contains_key(session_id))
    }
}

fn send_gate() -> &'static Mutex<SendGate> {
    SEND_GATE.get_or_init(|| Mutex::new(SendGate::new()))
}

pub fn queued_send_count(session_id: &str) -> usize {
    send_gate()
        .lock()
        .map(|gate| gate.queued_len(session_id))
        .unwrap_or(0)
}

pub(crate) fn pending_journal_sessions() -> HashSet<String> {
    send_gate()
        .lock()
        .map(|gate| gate.journal_pending.keys().cloned().collect())
        .unwrap_or_default()
}

/// Drop one session. When it owned the window, the next parked send is taken
/// under the same lock so a newcomer cannot jump the queue.
fn drop_send_gate(session_id: &str) -> Option<(String, PendingSend)> {
    let Ok(mut gate) = send_gate().lock() else {
        return None;
    };
    let owned = gate.desktop.as_deref() == Some(session_id);
    gate.end_idle(session_id);
    if owned {
        gate.take_parked()
    } else {
        None
    }
}

fn collect_outbound_images(images: &[Value]) -> Result<Vec<OutboundImage>, String> {
    let mut out = Vec::new();
    for image in images {
        let Some((name, mime, data)) = crate::wait::image_markdown_parts(image) else {
            return Err("Grok Bot 图片附件缺少数据，未发送".into());
        };
        if !mime.starts_with("image/") {
            return Err(format!("Grok Bot 只接受图片附件（{mime}），未发送"));
        }
        if data.len() > OUTBOUND_IMAGE_MAX_B64_CHARS {
            return Err(format!("图片「{name}」超过 8MB，未发送"));
        }
        out.push(OutboundImage {
            name,
            mime,
            data_base64: data,
        });
    }
    Ok(out)
}

/// None when the target may be sent. Cache-only and empty lists do not reject,
/// because a cold Bot has no live sidebar yet.
fn agent_absent_reason(agents: &[BotAgent], source: &str, agent_id: &str) -> Option<String> {
    if agents.is_empty() || source == "cache" || source == "none" {
        return None;
    }
    if agents.iter().any(|agent| agent.id == agent_id) {
        return None;
    }
    Some(format!(
        "当前登录的 Grok Bot 账号里没有这个 Agent（{agent_id}），已停止发送，桌面端不会被重启。"
    ))
}

fn reject_send_target(agent_id: &str) -> Option<String> {
    let (agents, source) = resolve_agents();
    agent_absent_reason(&agents, source, agent_id)
}

fn pending_snippet(pending: &PendingSend) -> String {
    let text = pending.text.trim();
    let raw = if !text.is_empty() {
        text.to_string()
    } else {
        pending
            .images
            .first()
            .and_then(|image| image.get("name").and_then(Value::as_str))
            .unwrap_or("图片")
            .to_string()
    };
    let count = raw.chars().count();
    if count <= 24 {
        raw
    } else {
        let mut clipped: String = raw.chars().take(24).collect();
        clipped.push('…');
        clipped
    }
}

fn send_marker(text: &str, images: &[OutboundImage]) -> String {
    let trimmed = text.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    images
        .first()
        .map(|image| image.name.clone())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "image".into())
}

/// Journal entries have no「已回复」mark. Finish only after assistant prose has
/// stayed still and the roster is not running, long enough to cover a tool gap.
const SILENT_MIRROR_SETTLE_MS: i64 = 12_000;

fn silent_mirror_finished(
    working: bool,
    prose_count: usize,
    marker_seen: bool,
    idle_after_progress_ms: i64,
) -> bool {
    if working || !marker_seen || prose_count == 0 {
        return false;
    }
    idle_after_progress_ms >= SILENT_MIRROR_SETTLE_MS
}

fn transcript_from_journal_entries(
    agent_id: &str,
    entries: &[Value],
    roster_working: bool,
) -> TranscriptSnapshot {
    let streaming = entries.iter().any(|entry| {
        entry
            .get("isStreaming")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || entry
                .pointer("/message/isStreaming")
                .and_then(Value::as_bool)
                .unwrap_or(false)
    });
    let working = roster_working || streaming;
    let messages: Vec<Value> = turns_from_replica_value(&json!({ "entries": entries }))
        .into_iter()
        .map(|(role, text)| json!({ "role": role, "text": text, "isActivity": false }))
        .collect();
    TranscriptSnapshot::from_json(&json!({
        "messages": messages,
        "working": working,
        "repliedAnnounce": false,
        "activityText": if working { "正在工作" } else { "" },
        "focusedAgentId": agent_id,
    }))
}

/// The normal mirror tolerates a temporarily missing roster. Workflows need
/// a known native running flag before treating a response as final.
pub(crate) fn workflow_transcript(store: &Store, session: &str) -> Result<TranscriptSnapshot, String> {
    let agent = bound_workflow_agent(store, session)?;
    let value = cdp_silent_transcript(&agent)?;
    if value["loadState"].as_str().is_some_and(|state| state != "ready") {
        return Err("Grok Bot 会话记录正在加载".into());
    }
    let working = value["working"].as_bool().ok_or("无法确认 Grok Bot Agent 的运行状态")?;
    let entries = value["entries"].as_array().ok_or("缺少 Grok Bot 会话记录")?;
    Ok(transcript_from_journal_entries(&agent, entries, working))
}

fn silent_transcript_snapshot(agent_id: &str) -> Result<TranscriptSnapshot, String> {
    let value = cdp_silent_transcript(agent_id)?;
    let entries = value
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let working = value
        .get("working")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(state) = value.get("loadState").and_then(Value::as_str) {
        if state != "ready" {
            eprintln!("[grok-bot] silent transcript agent={agent_id} loadState={state}");
        }
    }
    Ok(transcript_from_journal_entries(agent_id, &entries, working))
}

struct DesktopMirrorPoll {
    snapshot: TranscriptSnapshot,
    offscreen: bool,
    focused: Option<String>,
}

/// Read the bound agent's turn without moving Grok Bot's selection.
///
/// A DOM snapshot is used only when that window is already on `expected`.
/// Otherwise, and when the DOM read fails, the journal for `expected` is used.
/// This never calls [`focus_agent`].
fn poll_desktop_mirror(expected: Option<&str>) -> Result<DesktopMirrorPoll, String> {
    let expected = expected.map(str::trim).filter(|id| !id.is_empty());
    let Some(expected) = expected else {
        return Ok(DesktopMirrorPoll {
            snapshot: cdp_transcript_snapshot()?,
            offscreen: false,
            focused: None,
        });
    };
    match cdp_transcript_snapshot() {
        Ok(dom) => {
            let focused = dom.focused_agent_id.clone();
            if desktop_mirror_source(focused.as_deref(), expected) == DesktopMirrorSource::VisibleDom
            {
                return Ok(DesktopMirrorPoll {
                    snapshot: dom,
                    offscreen: false,
                    focused,
                });
            }
            let snapshot = silent_transcript_snapshot(expected)?;
            Ok(DesktopMirrorPoll {
                snapshot,
                offscreen: true,
                focused,
            })
        }
        Err(dom_err) => match silent_transcript_snapshot(expected) {
            Ok(snapshot) => Ok(DesktopMirrorPoll {
                snapshot,
                offscreen: true,
                focused: None,
            }),
            Err(journal_err) => Err(format!("{dom_err}; journal: {journal_err}")),
        },
    }
}

fn start_outbound_mirror(
    store: &Store,
    session_id: &str,
    body: &str,
    marker: String,
    silent: bool,
) -> bool {
    let _ = store.op_title_opening_from_send(session_id, body);
    let note = if silent {
        SILENT_OBSERVE_NOTE
    } else {
        OBSERVE_NOTE
    };
    let _ = store.mutate_sessions(|s| {
        if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) {
            sess.extra
                .insert("controlChannel".into(), json!(CONTROL_CHANNEL));
            sess.extra.insert("observeNote".into(), json!(note));
        }
    });
    if let Some(app) = APP.get() {
        let wait = app.state::<crate::wait::WaitState>();
        wait.start_replying_from_user(session_id, session_id);
    }
    // Sticky overlay hold so mobile 「回复中」 keeps this session even when the
    // Bot window focus is elsewhere (silent phone send) or CDP working blips.
    touch_overlay_replying_hold(
        session_id,
        crate::store::now_ms(),
        OverlayHoldKind::SilentSubmit,
    );
    crate::bridge::request_state_push();
    spawn_assistant_mirror(session_id.to_string(), marker, silent)
}

fn restore_journal_sends(store: &Store, gate: &Mutex<SendGate>) {
    let Ok(mut gate) = gate.lock() else { return; };
    store.read(|data| {
        for row in &data.sessions.sessions {
            if let Some(queue) = row.extra.get(SEND_QUEUE)
                .and_then(|value| serde_json::from_value::<VecDeque<PendingSend>>(value.clone()).ok())
                .filter(|queue| !queue.is_empty())
            {
                gate.busy.insert(row.id.clone());
                gate.queue.insert(row.id.clone(), queue);
                gate.restored_queues.insert(row.id.clone(), 0);
            }
            if let Some(send) = row.extra.get(JOURNAL_PENDING)
                .and_then(|value| serde_json::from_value::<PendingJournalSend>(value.clone()).ok())
            {
                gate.busy.insert(row.id.clone());
                if !send.silent {
                    gate.desktop.get_or_insert_with(|| row.id.clone());
                }
                gate.restored_queues.remove(&row.id);
                gate.journal_pending.insert(row.id.clone(), send);
            }
        }
    });
}

fn persist_queued_send(store: &Store, session: &str, send: &PendingSend) -> Result<(), String> {
    let value = serde_json::to_value(send).map_err(|error| error.to_string())?;
    let agent = &send.owner.as_ref().expect("queued send owner").agent;
    store.commit_session_metadata(
        |data| data.sessions.iter().any(|row| {
            row.id == session && row.extra.get(EXTRA_BOT_AGENT_ID).and_then(Value::as_str) == Some(agent)
                && row.extra.get(SEND_QUEUE).is_none_or(Value::is_array)
        }).then_some(()),
        |data, _| {
            let row = data.sessions.iter_mut().find(|row| row.id == session).expect("queued send owner");
            row.extra.entry(SEND_QUEUE).or_insert_with(|| json!([])).as_array_mut()
                .expect("persisted queue").push(value.clone());
        },
    )?.ok_or("Grok Bot 原队列的会话绑定已变化".into())
}

fn remove_queue_head(row: &mut crate::store::Session) {
    if let Some(queue) = row.extra.get_mut(SEND_QUEUE).and_then(Value::as_array_mut) {
        queue.remove(0);
        if queue.is_empty() {
            row.extra.remove(SEND_QUEUE);
        }
    }
}

fn forget_undelivered_head(store: &Store, session: &str, id: &str) -> Result<(), String> {
    store.commit_session_metadata(
        |data| data.sessions.iter().any(|row| row.id == session
            && row.extra.get(SEND_QUEUE).is_some_and(|queue| queue[0]["delivery_id"] == id)).then_some(()),
        |data, _| {
            if let Some(row) = data.sessions.iter_mut().find(|row| row.id == session) {
                remove_queue_head(row);
            }
        },
    ).map(|_| ())
}

fn cancel_saved_queue(row: &mut crate::store::Session) {
    let Some(queue) = row.extra.remove(SEND_QUEUE)
        .and_then(|queue| serde_json::from_value::<Vec<PendingSend>>(queue).ok()) else { return; };
    for item in queue {
        if let (Some(id), Some(owner)) = (item.delivery_id.as_ref(), item.owner.as_ref()) {
            let receipt = SettledJournalSend {
                receipt: owner.receipt(id.clone()),
                fingerprint: send_fingerprint(&item.text, &item.images),
                accepted: false,
                cancelled_before_submit: true,
                rejected_before_submit: false,
            };
            row.extra.entry(JOURNAL_RECEIPTS).or_insert_with(|| json!({}))[id] = json!(receipt);
        }
    }
}

fn persist_journal_send(
    store: &Store,
    session: &str,
    send: &PendingJournalSend,
) -> Result<(), String> {
    let value = serde_json::to_value(send).map_err(|e| e.to_string())?;
    store.commit_session_metadata(
        |data| {
            let row = data.sessions.iter().find(|row| row.id == session
                && row.extra.get(EXTRA_BOT_AGENT_ID).and_then(Value::as_str) == Some(send.receipt.agent.as_str()))?;
            if let Some(old) = row.extra.get(JOURNAL_PENDING) {
                return (old["receipt"]["token"] == send.receipt.token).then_some(false);
            }
            (!send.from_queue || row.extra.get(SEND_QUEUE)
                .is_some_and(|queue| queue[0]["delivery_id"] == send.id)).then_some(send.from_queue)
        },
        |data, from_queue| {
            let row = data.sessions.iter_mut().find(|row| row.id == session).expect("journal owner");
            if *from_queue {
                remove_queue_head(row);
            }
            row.extra.insert(JOURNAL_PENDING.into(), value.clone());
        },
    )?.map(|_| ()).ok_or("Grok Bot 原投递的会话绑定已变化".into())
}

enum JournalOutcome {
    Accepted,
    RejectedBeforeSend,
    Stopped { accepted: bool, cancel_queue: bool },
}

fn settle_journal_send(
    store: &Store, session: &str, send: &PendingJournalSend, outcome: JournalOutcome,
) -> Result<(), String> {
    let accepted = matches!(outcome, JournalOutcome::Accepted | JournalOutcome::Stopped { accepted: true, .. });
    let cancelled = matches!(outcome, JournalOutcome::Stopped { accepted: false, .. }) && send.confirmed_unsent;
    let cancel_queue = matches!(outcome, JournalOutcome::Stopped { cancel_queue: true, .. });
    let rejected = matches!(outcome, JournalOutcome::RejectedBeforeSend);
    let receipt = serde_json::to_value(SettledJournalSend {
        receipt: send.receipt.clone(), fingerprint: send.fingerprint.clone(), accepted,
        cancelled_before_submit: cancelled, rejected_before_submit: rejected,
    }).map_err(|e| e.to_string())?;
    let cap = store.read(|data| data.settings.max_messages as usize);
    store.commit_session_metadata(
        |data| data.sessions.iter().any(|row| {
            row.id == session
                && row.extra.get(EXTRA_BOT_AGENT_ID).and_then(Value::as_str) == Some(send.receipt.agent.as_str())
                && row.extra.get(JOURNAL_PENDING).map_or(rejected && !send.from_queue, |current|
                    current["receipt"]["token"] == send.receipt.token)
        }).then_some(()),
        |data, _| {
            let row = data.sessions.iter_mut().find(|row| row.id == session).expect("journal owner");
            row.extra.remove(JOURNAL_PENDING);
            row.extra.entry(JOURNAL_RECEIPTS).or_insert_with(|| json!({}))[&send.id] = receipt.clone();
            if cancel_queue {
                cancel_saved_queue(row);
            }
            if accepted && !row.messages.iter().any(|old| old.id == send.message.id) {
                row.messages.push(send.message.clone());
                crate::store::apply_opening_title_from_send(row, &send.message.body);
                if cap > 0 && row.messages.len() > cap {
                    row.messages.drain(..row.messages.len() - cap);
                }
            }
        },
    )?.ok_or("Grok Bot 原投递的会话绑定已变化".into())
}

fn original_journal_receipt(
    store: &Store, session: &str, id: &str, fingerprint: Option<&str>,
) -> Option<Result<Value, String>> {
    let queued = store.read(|data| {
        let row = data.sessions.sessions.iter().find(|row| row.id == session)?;
        let queued = row.extra.get(SEND_QUEUE)?.as_array()?.iter()
            .find(|item| item["delivery_id"] == id)?;
        serde_json::from_value::<PendingSend>(queued.clone()).ok()
    });
    if let Some(queued) = queued {
        return Some(if fingerprint.is_some_and(|hash| hash != send_fingerprint(&queued.text, &queued.images)) {
            Err("投递标识已用于另一条消息".into())
        } else if queued.owner.as_ref().is_some_and(|owner| queue_owner_matches(store, session, owner)) {
            Ok(json!({"ok":true,"queued":true,"pending":true,"requestId":id}))
        } else {
            Err(journal_unknown(id))
        });
    }
    let (settled, confirmed_unsent) = store.read(|data| {
        let row = data.sessions.sessions.iter().find(|row| row.id == session)?;
        if let Some(pending) = row.extra.get(JOURNAL_PENDING)
            .and_then(|value| serde_json::from_value::<PendingJournalSend>(value.clone()).ok())
        {
            if id == pending.id {
                let retryable = pending.confirmed_unsent && pending.stop.is_none();
                return Some((SettledJournalSend {
                    receipt: pending.receipt, fingerprint: pending.fingerprint, accepted: false,
                    cancelled_before_submit: false, rejected_before_submit: retryable,
                }, retryable));
            }
        }
        let value = row.extra.get(JOURNAL_RECEIPTS)?.get(id)?;
        serde_json::from_value::<SettledJournalSend>(value.clone()).ok().map(|receipt| (receipt, false))
    })?;
    if fingerprint.is_some_and(|hash| hash != settled.fingerprint) {
        return Some(Err("投递标识已用于另一条消息".into()));
    }
    if !journal_owner_matches(store, session, &settled.receipt) || settled.receipt.account != read_current_account_id() {
        return Some(Err(journal_unknown(id)));
    }
    Some(if settled.accepted {
        Ok(json!({"ok":true,"accepted":true,"requestId":id}))
    } else if settled.cancelled_before_submit {
        Ok(cancelled_receipt(id))
    } else if settled.rejected_before_submit {
        Ok(json!({"ok":false,"deliveryRejected":true,"retryable":true,"requestId":id,
            "confirmedUnsent":confirmed_unsent,
            "error":"原消息尚未提交，内容已保留，可重试发送"}))
    } else {
        Err(journal_unknown(id))
    })
}

fn cancelled_receipt(id: &str) -> Value {
    json!({"ok":false,"deliveryCancelled":true,"requestId":id,
        "error":"原消息已在发送前取消，请重新发送"})
}

pub(crate) fn cancelled_delivery(store: &Store, session: &str, id: &str) -> Option<Value> {
    let is_cancelled = store.read(|data| data.sessions.sessions.iter().find(|row| row.id == session)
        .and_then(|row| row.extra.get(JOURNAL_RECEIPTS)?.get(id))
        .is_some_and(|receipt| receipt["cancelled_before_submit"] == true));
    is_cancelled.then(|| delivery_status(store, session, id)).flatten()
        .filter(|receipt| receipt["deliveryCancelled"] == true)
}

pub(crate) fn delivery_status(store: &Store, session: &str, id: &str) -> Option<Value> {
    let mut result = original_journal_receipt(store, session, id, None)?;
    if result.is_err() {
        if let Ok(_operation) = send_operation_lock().try_lock() {
            if confirmed_unsubmitted_send(store, session, id, None).is_some() {
                result = original_journal_receipt(store, session, id, None)?;
            }
        }
    }
    Some(result.unwrap_or_else(|error| json!({"ok":false,"deliveryUnknown":true,"requestId":id,"error":error})))
}

fn queue_owner_matches(store: &Store, session: &str, owner: &QueueOwner) -> bool {
    verify_session_owner(store, session).is_ok_and(|profile| {
        profile.as_ref().map(|p| p.identity.key.as_str()) == owner.expected.as_deref()
    }) && session_bot_agent_id(store, session).as_deref() == Some(&owner.agent)
        && owner.account == read_current_account_id()
}

fn journal_owner_matches(store: &Store, session: &str, receipt: &DesktopJournalReceipt) -> bool {
    verify_session_owner(store, session).is_ok_and(|profile| {
        profile.as_ref().map(|p| p.identity.key.as_str()) == receipt.expected.as_deref()
    }) && session_bot_agent_id(store, session).as_deref() == Some(receipt.agent.as_str())
}

// The send-operation lock serializes this readback with admission and queue drain.
fn confirmed_unsubmitted_send(
    store: &Store, session: &str, id: &str, fingerprint: Option<&str>,
) -> Option<PendingJournalSend> {
    let mut send: PendingJournalSend = store.read(|data| {
        let row = data.sessions.sessions.iter().find(|row| row.id == session)?;
        serde_json::from_value(row.extra.get(JOURNAL_PENDING)?.clone()).ok()
    })?;
    if send.id != id || send.accepted || send.stop.is_some() || send.receipt.nonce.is_some()
        || fingerprint.is_some_and(|hash| hash != send.fingerprint)
        || !journal_owner_matches(store, session, &send.receipt) || send.receipt.account != read_current_account_id()
    {
        return None;
    }
    if !send.confirmed_unsent {
        let revoked = cdp_revoke_page_send(&send.receipt, id, send.uses_dom(), true).ok()??;
        if revoked.started { return None; }
        send.confirmed_unsent = true;
        save_pending_journal_send(store, session, &send).ok()?;
        cdp_forget_page_send(&send.receipt, id, send.uses_dom());
        crate::bridge::request_state_push();
    }
    Some(send)
}

fn save_pending_journal_send(store: &Store, session: &str, send: &PendingJournalSend) -> Result<(), String> {
    persist_journal_send(store, session, send)?;
    let mut gate = send_gate().lock().map_err(|_| "Grok Bot 发送队列不可用")?;
    if let Some(original) = gate.journal_pending.get_mut(session).filter(|original| original.receipt.token == send.receipt.token) {
        *original = send.clone();
    }
    Ok(())
}

fn hold_journal_send(session: &str, send: PendingJournalSend) -> String {
    let error = journal_unknown(&send.id);
    send_gate()
        .lock()
        .expect("Grok Bot send gate")
        .journal_pending
        .insert(session.to_owned(), send);
    crate::bridge::request_state_push();
    error
}

fn finish_journal_receipt(
    store: &Store,
    gate: &Mutex<SendGate>,
    session: &str,
    receipt: &DesktopJournalReceipt,
) -> Result<Option<PendingJournalSend>, String> {
    let mut locked = gate.lock().map_err(|e| e.to_string())?;
    if !locked
        .journal_pending
        .get(session)
        .is_some_and(|send| send.receipt == *receipt && send.stop.is_none())
    {
        return Ok(None);
    }
    let mut pending = locked
        .journal_pending
        .remove(session)
        .expect("journal receipt checked");
    drop(locked);
    pending.accepted = true;
    if let Err(error) = settle_journal_send(store, session, &pending, JournalOutcome::Accepted) {
        gate.lock()
            .map_err(|e| e.to_string())?
            .journal_pending
            .insert(session.to_owned(), pending);
        return Err(error);
    }
    Ok(Some(pending))
}

fn reconcile_journal_sends(store: &Store) {
    let candidates = send_gate()
        .lock()
        .map(|gate| {
            gate.journal_pending
                .iter()
                .filter(|(_, send)| !send.confirmed_unsent && send.stop.is_none())
                .map(|(session, send)| (session.clone(), send.receipt.clone(), send.accepted, send.uses_dom()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for (session, receipt, accepted, dom) in candidates {
        if !accepted && (dom || !cdp_desktop_journal_accepted(&receipt)) {
            continue;
        }
        let Ok(_operation) = send_operation_lock().try_lock() else {
            return;
        };
        if !journal_owner_matches(store, &session, &receipt) || receipt.account != read_current_account_id() {
            continue;
        }
        let Ok(Some(pending)) = finish_journal_receipt(store, send_gate(), &session, &receipt)
        else {
            continue;
        };
        cdp_forget_page_send(&pending.receipt, &pending.id, pending.uses_dom());
        if !start_outbound_mirror(store, &session, &pending.message.body, pending.marker, pending.silent) {
            drain_send_queue_inner(store, &session);
        }
    }
    reconcile_restored_queues(store);
}

fn reconcile_restored_queues(store: &Store) {
    let queues = send_gate().lock().map(|gate| {
        gate.restored_queues.keys().filter_map(|id| {
            let owner = gate.queue.get(id)?.front()?.owner.clone()?;
            Some((id.clone(), owner))
        }).collect::<Vec<_>>()
    }).unwrap_or_default();
    for (session, owner) in queues {
        if !queue_owner_matches(store, &session, &owner) {
            continue;
        }
        let idle = cdp_agent_running(&owner.agent, owner.expected.as_deref()).is_ok_and(|running| !running);
        let Ok(_operation) = send_operation_lock().try_lock() else { return; };
        if !queue_owner_matches(store, &session, &owner) {
            continue;
        }
        let ready = send_gate().lock().is_ok_and(|mut gate| {
            let Some(samples) = gate.restored_queues.get_mut(&session) else { return false; };
            *samples = if idle { *samples + 1 } else { 0 };
            if *samples < 3 {
                return false;
            }
            gate.restored_queues.remove(&session);
            true
        });
        if ready {
            drain_send_queue_inner(store, &session);
        }
    }
}

fn pending_journal_send(
    pending: &PendingSend, receipt: DesktopJournalReceipt, body: String, marker: String, fallback: bool,
) -> PendingJournalSend {
    let mut message = crate::store::Message {
        id: format!("m-{}", receipt.token),
        role: "user".into(),
        ts: crate::store::now_ms(),
        body,
        extra: Default::default(),
    };
    if let Some(dispatch) = crate::workflows::runtime::outgoing_dispatch() {
        dispatch.stamp(&mut message.extra);
    }
    PendingJournalSend {
        id: pending.delivery_id.clone().unwrap_or_else(|| receipt.token.clone()),
        fingerprint: send_fingerprint(&pending.text, &pending.images),
        receipt,
        message,
        marker,
        accepted: false,
        from_queue: pending.owner.is_some(),
        fallback,
        silent: pending.silent,
        confirmed_unsent: false,
        stop: None,
        stop_attempt: None,
    }
}

fn finish_accepted_send(store: &Store, session: &str, mut send: PendingJournalSend) -> Result<bool, String> {
    send.accepted = true;
    if settle_journal_send(store, session, &send, JournalOutcome::Accepted).is_err() {
        let _ = persist_journal_send(store, session, &send);
        return Err(hold_journal_send(session, send));
    }
    cdp_forget_page_send(&send.receipt, &send.id, send.uses_dom());
    Ok(start_outbound_mirror(store, session, &send.message.body, send.marker, send.silent))
}

fn restore_unsubmitted_queue_head(
    store: &Store, session: &str, pending: &PendingSend, attempt: &PendingJournalSend,
) -> Result<(), String> {
    let value = serde_json::to_value(pending).map_err(|e| e.to_string())?;
    store.commit_session_metadata(
        |data| data.sessions.iter().find(|row| row.id == session
            && row.extra.get(EXTRA_BOT_AGENT_ID).and_then(Value::as_str) == Some(&attempt.receipt.agent)
            && row.extra.get(SEND_QUEUE).is_none_or(Value::is_array)
            && row.extra.get(JOURNAL_PENDING).is_some_and(|saved| saved["receipt"]["token"] == attempt.receipt.token
                && (!attempt.confirmed_unsent || saved["confirmed_unsent"] == true)))
            .map(|_| ()),
        |data, _| {
            let row = data.sessions.iter_mut().find(|row| row.id == session).expect("fallback send owner");
            row.extra.remove(JOURNAL_PENDING);
            row.extra.entry(SEND_QUEUE).or_insert_with(|| json!([])).as_array_mut()
                .expect("persisted queue").insert(0, value.clone());
        },
    )?.ok_or("Grok Bot 原队列的投递标识已变化".into())
}

fn retry_unsubmitted_journal(
    store: &Store, session: &str, original: PendingJournalSend, text: String, images: Vec<Value>,
) -> Result<Value, String> {
    let pending = PendingSend {
        text, images, delivery_id: Some(original.id.clone()), silent: original.silent,
        owner: Some(QueueOwner {
            agent: original.receipt.agent.clone(), expected: original.receipt.expected.clone(),
            account: original.receipt.account.clone(),
        }),
    };
    {
        let mut gate = send_gate().lock().map_err(|_| "Grok Bot 发送队列不可用")?;
        // Only an explicit retry moves the verified unsent item ahead of the
        // messages that were already waiting behind it.
        restore_unsubmitted_queue_head(store, session, &pending, &original)?;
        gate.journal_pending.remove(session);
        gate.restored_queues.remove(session);
        gate.busy.insert(session.to_owned());
        gate.queue.entry(session.to_owned()).or_default().push_front(pending);
    }
    drain_send_queue_inner(store, session);
    match original_journal_receipt(store, session, &original.id, None) {
        Some(Err(error)) => Err(error),
        _ => Ok(Value::Bool(true)),
    }
}

fn defer_unsubmitted_send(session: &str, pending: &PendingSend, error: String) -> Result<bool, String> {
    if pending.owner.is_none() {
        return Err(error);
    }
    eprintln!("[grok-bot] queued send waiting for preflight: {error}");
    park_saved_send(session, pending.clone());
    Ok(true)
}

fn send_by_fallback(
    store: &Store, session: &str, pending: &PendingSend, owner: &QueueOwner, body: String, marker: String,
    transmit: impl FnOnce(&str, &DesktopJournalReceipt, &mut dyn FnMut() -> Result<(), String>) -> Result<Value, FallbackSendError>,
) -> Result<bool, String> {
    let receipt = owner.receipt(crate::store::gen_id("grok-bot-fallback-"));
    let mut send = pending_journal_send(pending, receipt, body, marker, true);
    let mut armed = false;
    match transmit(&send.id, &send.receipt, &mut || {
        if send.receipt.account != read_current_account_id() {
            return Err("Grok Bot 登录账号已变化，消息尚未发送".into());
        }
        persist_journal_send(store, session, &send)?;
        armed = true;
        Ok(())
    }) {
        Ok(result) => {
            send.receipt.nonce = result["nonce"].as_str().filter(|nonce| !nonce.is_empty()).map(str::to_owned);
            finish_accepted_send(store, session, send)
        }
        Err(FallbackSendError::BeforeSubmit(error)) => {
            let released = if send.from_queue {
                if armed { restore_unsubmitted_queue_head(store, session, pending, &send) } else { Ok(()) }
            } else {
                settle_journal_send(store, session, &send, JournalOutcome::RejectedBeforeSend)
            };
            if released.is_err() && armed {
                return Err(hold_journal_send(session, send));
            }
            defer_unsubmitted_send(session, pending, error)
        }
        Err(FallbackSendError::AfterSubmit(error)) => {
            eprintln!("[grok-bot] fallback send requires native confirmation: {error}");
            Err(hold_journal_send(session, send))
        }
    }
}

/// Send one item. Returns whether a mirror thread now owns the busy flag.
fn perform_send(store: &Store, session_id: &str, pending: &PendingSend) -> Result<bool, String> {
    let profile = verify_session_owner(store, session_id)?;
    let expected = profile.as_ref().map(|profile| profile.identity.key.as_str());
    let Some(agent_id) = session_bot_agent_id(store, session_id) else {
        return Err(format!(
            "session {session_id} has no botAgentId; refuse send into focused Bot chat"
        ));
    };
    let owner = pending.owner.clone().unwrap_or_else(|| QueueOwner {
        agent: agent_id.clone(), expected: expected.map(str::to_owned), account: read_current_account_id(),
    });
    if let Some(reason) = reject_send_target(&agent_id) {
        return defer_unsubmitted_send(session_id, pending, reason);
    }
    let outbound = collect_outbound_images(&pending.images)?;
    let trimmed = pending.text.trim();
    if trimmed.is_empty() && outbound.is_empty() {
        return Err("空消息".into());
    }

    if pending.silent {
        // Do not focus the phone target. A cold start still restores the
        // previous selection.last-agent, not this send.
        //
        // Screen lock parks the computer inside Grok Bot's coordinator main
        // process. The page script cannot call `setGatewayPaused` on that
        // port, and restarting the coordinator reapplies the lock. Deliver
        // the message anyway. A locked screen is not a reason to refuse.
        if expected.is_none() && !cdp_http_up(cdp_port()) {
            let _ = ensure_cdp_up(/*force*/ true);
        }
        if !cdp_http_up(cdp_port()) {
            return defer_unsubmitted_send(session_id, pending, cdp_unreachable_message(cdp_port()));
        }
        let body = crate::wait::markdown_body_with_images(&pending.text, &pending.images);
        return send_by_fallback(store, session_id, pending, &owner, body, trimmed.to_owned(), |id, receipt, before| {
            cdp_silent_send(receipt, id, trimmed, &outbound, before)
        });
    }

    // Deep-link only when CDP is already up. A running Bot without the debug
    // port is about to be restarted; focusing first would save the send target
    // as selection.last-agent and the relaunch would skip the user's chat.
    if pending.owner.is_none() && expected.is_none() && cdp_http_up(cdp_port()) {
        match focus_agent(&agent_id) {
            Ok(v) => eprintln!(
                "[grok-bot] focus agent before send session={session_id} agent={agent_id} ok={}",
                v.get("ok").map(|x| x.to_string()).unwrap_or_default()
            ),
            Err(e) => eprintln!(
                "[grok-bot] focus agent before send (preflight) session={session_id} agent={agent_id}: {e}"
            ),
        }
    }
    if expected.is_none() && !cdp_http_up(cdp_port()) {
        let _ = ensure_cdp_up(/*force*/ true);
    }
    if !cdp_http_up(cdp_port()) {
        return defer_unsubmitted_send(session_id, pending, cdp_unreachable_message(cdp_port()));
    }

    let body = crate::wait::markdown_body_with_images(&pending.text, &pending.images);
    let marker = send_marker(trimmed, &outbound);
    if desktop_journal_enabled() {
        let mut original = None;
        let send = cdp_desktop_journal_send(&agent_id, pending.delivery_id.as_deref(), trimmed, &outbound, expected, pending.owner.is_none(), |receipt| {
            let send = pending_journal_send(pending, receipt.clone(), body.clone(), marker.clone(), false);
            persist_journal_send(store, session_id, &send)?;
            original = Some(send);
            Ok(())
        });
        let send = match send {
            Ok(send) => send,
            Err(error) => {
                return match original {
                    Some(send) => Err(hold_journal_send(session_id, send)),
                    None => defer_unsubmitted_send(session_id, pending, error),
                };
            }
        };
        match send {
            DesktopJournalSend::Unsupported => {}
            DesktopJournalSend::Rejected(error) => {
                let send = original.expect("journal dispatch is reserved");
                let released = if pending.owner.is_some() {
                    restore_unsubmitted_queue_head(store, session_id, pending, &send)
                } else {
                    settle_journal_send(store, session_id, &send, JournalOutcome::RejectedBeforeSend)
                };
                if released.is_err() {
                    return Err(hold_journal_send(session_id, send));
                }
                return defer_unsubmitted_send(session_id, pending, error);
            }
            DesktopJournalSend::Pending(receipt) => {
                let mut send = original.expect("journal dispatch is reserved");
                if send.receipt != receipt {
                    send.receipt = receipt;
                    if let Err(error) = persist_journal_send(store, session_id, &send) {
                        eprintln!("[grok-bot] could not save native journal nonce: {error}");
                    }
                }
                return Err(hold_journal_send(session_id, send));
            }
            DesktopJournalSend::Accepted(receipt) => {
                let mut send = original.expect("journal dispatch is reserved");
                send.receipt = receipt;
                return finish_accepted_send(store, session_id, send);
            }
        }
    }
    send_by_fallback(store, session_id, pending, &owner, body, marker, |delivery_id, receipt, before| {
        cdp_send_to_agent(receipt, trimmed, &outbound, delivery_id, pending.owner.is_some(), before)
    })
}

fn desktop_journal_enabled() -> bool {
    #[cfg(test)]
    if TEST_DESKTOP_JOURNAL.get() {
        return true;
    }
    std::env::var_os("LINGER_GROK_BOT_DESKTOP_JOURNAL").is_some_and(|value| value == "1")
}

/// Send one queued item outside the gate lock. True keeps the queue owned by
/// the mirror or by its original unconfirmed journal receipt.
fn deliver_send(store: &Store, session_id: &str, pending: PendingSend) -> bool {
    if pending.owner.as_ref().is_some_and(|owner| !queue_owner_matches(store, session_id, owner)) {
        park_saved_send(session_id, pending);
        return true;
    }
    match perform_send(store, session_id, &pending) {
        Ok(true) => {
            crate::bridge::request_state_push();
            true
        }
        Ok(false) => {
            eprintln!("[grok-bot] queued send had no mirror session={session_id}");
            false
        }
        Err(error) => {
            if error.starts_with(JOURNAL_UNKNOWN) {
                return true;
            }
            if let Some(id) = pending.delivery_id.as_deref().filter(|_| pending.owner.is_some()) {
                if forget_undelivered_head(store, session_id, id).is_err() {
                    park_saved_send(session_id, pending);
                    return true;
                }
            }
            let note = format!("未能发送「{}」：{error}", pending_snippet(&pending));
            eprintln!("[grok-bot] queued send failed session={session_id}: {error}");
            let _ = store.op_append_message(session_id, "assistant".into(), note, true);
            crate::bridge::request_state_push();
            false
        }
    }
}

fn park_saved_send(session: &str, send: PendingSend) {
    let mut gate = send_gate().lock().expect("Grok Bot send gate");
    gate.queue.entry(session.into()).or_default().push_front(send);
    gate.restored_queues.insert(session.into(), 0);
}

/// Pop queued sends. A successful send returns and leaves the mirror to drain
/// the rest. A failed queued item is noted in the transcript, then the next
/// item is tried. When this session goes idle, the next parked session gets
/// the desktop. `perform_send` runs without the gate lock.
/// A completed mirror may drain only the turn it observed. Checking under the
/// same lock as Stop/admission prevents late completion from taking a new send.
fn drain_send_queue_for_generation(store: &Store, session_id: &str, expected_gen: Option<u64>) -> bool {
    let Ok(_operation) = send_operation_lock().lock() else { return false; };
    if expected_gen.is_some_and(|gen| current_mirror_gen(session_id) != gen) {
        return false;
    }
    drain_send_queue_inner(store, session_id);
    true
}

/// Caller owns send_operation_lock for the entire drain and any handoff.
fn drain_send_queue_inner(store: &Store, session_id: &str) {
    let mut current = session_id.to_string();
    loop {
        let step = match send_gate().lock() {
            Ok(mut gate) => gate.pop_or_finish(&current),
            Err(_) => return,
        };
        match step {
            SendStep::Next(pending) => {
                if deliver_send(store, &current, pending) {
                    return;
                }
            }
            SendStep::Yielded => {
                eprintln!(
                    "[grok-bot] queued desktop send yielded session={current}: another session owns the window"
                );
                return;
            }
            SendStep::PendingReceipt => return,
            SendStep::Handoff(next_id, pending) => {
                if let Some(app) = APP.get() {
                    end_bot_replying(app, &current);
                }
                crate::bridge::request_state_push();
                current = next_id;
                if deliver_send(store, &current, pending) {
                    return;
                }
            }
            SendStep::Idle => {
                if let Some(app) = APP.get() {
                    end_bot_replying(app, &current);
                }
                crate::bridge::request_state_push();
                return;
            }
        }
    }
}

/// Send via CDP. A second send while the mirror is still running is queued
/// and is not written into the transcript until that mirror finishes.
pub(crate) fn submit_with_delivery(
    store: &Store, session_id: &str, text: String, images: Vec<Value>, delivery: Option<&str>,
) -> Result<Value, String> {
    submit_with(store, session_id, text, images, false, delivery)
}

/// Phone send. Shares the desktop queue without focusing the Bot chat.
pub fn submit_silent(
    store: &Store,
    session_id: &str,
    text: String,
    images: Vec<Value>,
    delivery: Option<&str>,
) -> Result<Value, String> {
    submit_with(store, session_id, text, images, true, delivery)
}

fn submit_with(
    store: &Store,
    session_id: &str,
    text: String,
    images: Vec<Value>,
    silent: bool,
    delivery: Option<&str>,
) -> Result<Value, String> {
    let _operation = send_operation_lock().lock()
        .map_err(|_| "grok-bot send operation lock poisoned".to_string())?;
    let profile = verify_session_owner(store, session_id)?;
    crate::workflows::runtime::guard_send(session_id)?;
    let outbound = collect_outbound_images(&images)?;
    let trimmed = text.trim();
    if trimmed.is_empty() && outbound.is_empty() {
        return Err("空消息".into());
    }
    let Some(agent_id) = session_bot_agent_id(store, session_id) else {
        return Err(format!(
            "session {session_id} has no botAgentId; refuse send into focused Bot chat"
        ));
    };
    if delivery.is_some_and(|id| id.is_empty() || id.len() > 256 || id.chars().any(char::is_control)) {
        return Err("无效的投递标识".into());
    }
    if let Some(id) = delivery {
        let fingerprint = send_fingerprint(&text, &images);
        if let Some(result) = original_journal_receipt(store, session_id, id, Some(&fingerprint)) {
            let was_unsubmitted = result.as_ref().is_ok_and(|receipt| receipt["confirmedUnsent"] == true);
            if was_unsubmitted || result.as_ref().is_err_and(|error| error.starts_with(JOURNAL_UNKNOWN)) {
                if let Some(send) = confirmed_unsubmitted_send(store, session_id, id, Some(&fingerprint)) {
                    return retry_unsubmitted_journal(store, session_id, send, text, images);
                }
                return Err(journal_unknown(id));
            }
            let receipt = result?;
            if receipt["deliveryRejected"] != true {
                return Ok(if receipt["deliveryCancelled"] == true { receipt } else { Value::Bool(true) });
            }
        }
    }
    if let Some(reason) = reject_send_target(&agent_id) {
        return Err(reason);
    }

    let mut pending = PendingSend {
        text,
        images,
        silent,
        delivery_id: Some(delivery.map(str::to_owned).unwrap_or_else(|| crate::store::gen_id("grok-bot-send-"))),
        owner: None,
    };
    let admit = {
        let mut gate = send_gate()
            .lock()
            .map_err(|_| "grok-bot send gate poisoned".to_string())?;
        if gate.journal_pending.get(session_id).is_some_and(|send| send.stop.is_some()) {
            return Err("Grok Bot 停止结果待核对，消息尚未发送".into());
        }
        if let Some(queued) = gate.queue.get(session_id).into_iter().flatten().find(|item| {
            pending.delivery_id.is_some() && item.delivery_id == pending.delivery_id
        }) {
            return if queued.text == pending.text && queued.images == pending.images {
                Ok(Value::Bool(true))
            } else {
                Err("投递标识已用于另一条消息".into())
            };
        }
        pending.silent |= gate.desktop.as_deref().is_some_and(|owner| owner != session_id);
        if gate.busy.contains(session_id) && (desktop_journal_enabled()
            || gate.journal_pending.contains_key(session_id)
            || gate.queue.get(session_id).is_some_and(|queue| queue.iter().any(|item| item.owner.is_some())))
        {
            pending.owner = Some(QueueOwner {
                agent: agent_id, expected: profile.as_ref().map(|p| p.identity.key.clone()),
                account: read_current_account_id(),
            });
            persist_queued_send(store, session_id, &pending)?;
        }
        gate.try_queue(session_id, pending)
    };
    let pending = match admit {
        SendAdmit::Now(pending) => pending,
        SendAdmit::Queued { parked_for_desktop } => {
            eprintln!(
                "[grok-bot] queued send session={session_id} depth={}",
                queued_send_count(session_id)
            );
            if parked_for_desktop {
                if let Some(app) = APP.get() {
                    app.state::<crate::wait::WaitState>()
                        .start_replying_from_user(session_id, session_id);
                }
                touch_overlay_replying_hold(
                    session_id,
                    crate::store::now_ms(),
                    OverlayHoldKind::SilentSubmit,
                );
            }
            crate::bridge::request_state_push();
            return Ok(Value::Bool(true));
        }
    };
    let sent = perform_send(store, session_id, &pending);
    match sent {
        Ok(true) => Ok(Value::Bool(true)),
        Ok(false) => {
            drain_send_queue_inner(store, session_id);
            Ok(Value::Bool(true))
        }
        Err(error) => {
            if !error.starts_with(JOURNAL_UNKNOWN) {
                drain_send_queue_inner(store, session_id);
            }
            Err(error)
        }
    }
}

fn verify_session_owner(store: &Store, session_id: &str) -> Result<Option<Profile>, String> {
    let profile = managed::session_profile(store, Client::GrokBot, session_id)?;
    let session_key = store.read(|data| data.sessions.sessions.iter().find(|row| row.id == session_id)
        .and_then(session_bot_account_id).map(str::to_owned));
    if profile.as_ref().is_some_and(|profile| session_key.as_deref() != Some(profile.identity.key.as_str())) {
        return Err("Grok Bot 会话账号绑定不一致".into());
    }
    if session_key.is_some() && session_key != read_current_account_id() {
        return Err("Grok Bot 当前登录账号与此会话绑定不同，请切回该账号".into());
    }
    Ok(profile)
}

fn end_bot_replying(app: &AppHandle, session_id: &str) {
    let store = app.state::<Store>();
    stamp_bot_reply_followups(&store, session_id);
    let wait = app.state::<crate::wait::WaitState>();
    let _ = wait.end_replying(session_id);
    let _ = take_session_activity(session_id);
    clear_overlay_replying_hold(session_id);
}

/// Grok Bot 不走 `wait_for_user_input`。答复落地后整理最后一条非进度气泡，保留已有推荐，不造默认值。
/// 进度气泡（⏳）不写。用户消息已经排在这条答复后面，或这一轮还没有正文时，不新造气泡。
/// 正文后面如果只剩进度行，先删掉。手机和 PC 都只在最后一条助手气泡上画推荐。
fn stamp_bot_reply_followups(store: &Store, session_id: &str) -> bool {
    let target = store.read(|data| {
        let session = data
            .sessions
            .sessions
            .iter()
            .find(|item| item.id == session_id)?;
        let index = session.messages.iter().rposition(|message| {
            message.role == "assistant" && !is_progress_body(&message.body)
        })?;
        if session.messages[index + 1..]
            .iter()
            .any(|message| message.role == "user")
        {
            return None;
        }
        Some((
            session.messages[index].id.clone(),
            crate::store::followups_of(&session.messages[index]),
        ))
    });
    let Some((id, existing)) = target else {
        return false;
    };
    drop_trailing_progress(store, session_id, &id);
    let resolved = crate::store::resolve_turn_followups(&[], &existing);
    store
        .op_set_message_followups(session_id, &id, &resolved)
        .unwrap_or(false)
}

fn spawn_assistant_mirror(session_id: String, user_marker: String, silent: bool) -> bool {
    let Some(app) = APP.get().cloned() else {
        eprintln!("[grok-bot] assistant mirror skipped: AppHandle not attached");
        return false;
    };
    let gen = bump_mirror_gen(&session_id);
    match thread::Builder::new()
        .name("linger-grokbot-mirror".into())
        .spawn(move || mirror_assistant_loop(app, session_id, user_marker, gen, silent))
    {
        Ok(_) => true,
        Err(error) => {
            eprintln!("[grok-bot] spawn assistant mirror failed: {error}");
            false
        }
    }
}

fn mirror_watch_open(last_progress: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_progress) < Duration::from_millis(MIRROR_TIMEOUT_MS)
}

fn confirm_mirror_progress(wait: &crate::wait::WaitState, session: &str,
    expected: Option<&str>, snapshot: &TranscriptSnapshot, now_ms: i64) -> bool {
    if !expected.is_some_and(|id| snapshot_matches_agent(&snapshot.focused_agent_id, id)) {
        return false;
    }
    wait.note_running(session, true, now_ms);
    true
}

fn confirm_mirror_running(
    wait: &crate::wait::WaitState, session: &str, expected: Option<&str>,
    snapshot: &TranscriptSnapshot, last_progress: &mut Instant, now: Instant, now_ms: i64,
) -> bool {
    if !snapshot.working || !confirm_mirror_progress(wait, session, expected, snapshot, now_ms) {
        return false;
    }
    *last_progress = now;
    true
}

fn mirror_assistant_loop(
    app: AppHandle,
    session_id: String,
    user_marker: String,
    gen: u64,
    silent: bool,
) {
    // Neither phone nor desktop mirrors call focus_agent. A manual switch
    // stays where the user put it; the running agent is read from its journal.
    let store = app.state::<Store>();
    let expected_agent = session_bot_agent_id(&store, &session_id);
    let started = Instant::now();
    let mut mirrored: Vec<String> = Vec::new();
    // Open streaming bubble in Linger (updated in place while Bot prose grows).
    let mut open_msg_id: Option<String> = None;
    let mut open_text = String::new();
    let mut last_progress = Instant::now();
    let mut saw_working = false;
    let mut marker_seen = false;
    let mut announced_offscreen = false;
    // Visible-window text is a preview the replica can replace. Journal text
    // (phone, or desktop after the user switches away) is not.
    let dom_preview = !silent && session_replica_sync(&store, &session_id);

    eprintln!(
        "[grok-bot] mirror start session={session_id} gen={gen} silent={silent} marker_len={}",
        user_marker.len()
    );

    loop {
        if current_mirror_gen(&session_id) != gen {
            eprintln!("[grok-bot] mirror cancelled session={session_id} gen={gen}");
            return;
        }

        let (snapshot, offscreen) = if silent {
            let Some(ref expected) = expected_agent else {
                eprintln!("[grok-bot] silent mirror missing botAgentId session={session_id}");
                if !mirror_watch_open(last_progress, Instant::now()) { break; }
                thread::sleep(Duration::from_millis(MIRROR_POLL_MS));
                continue;
            };
            match silent_transcript_snapshot(expected) {
                Ok(s) => (s, false),
                Err(e) => {
                    eprintln!("[grok-bot] silent mirror snapshot err: {e}");
                    if !mirror_watch_open(last_progress, Instant::now()) { break; }
                    thread::sleep(Duration::from_millis(MIRROR_POLL_MS));
                    continue;
                }
            }
        } else {
            match poll_desktop_mirror(expected_agent.as_deref()) {
                Ok(poll) => {
                    if poll.offscreen && !announced_offscreen {
                        eprintln!(
                            "[grok-bot] mirror offscreen session={session_id}: focused {:?} != bound {:?}; reading journal, not focusing",
                            poll.focused, expected_agent
                        );
                        announced_offscreen = true;
                    }
                    if !poll.offscreen {
                        announced_offscreen = false;
                    }
                    (poll.snapshot, poll.offscreen)
                }
                Err(e) => {
                    eprintln!("[grok-bot] mirror snapshot err: {e}");
                    if !mirror_watch_open(last_progress, Instant::now()) { break; }
                    thread::sleep(Duration::from_millis(MIRROR_POLL_MS));
                    continue;
                }
            }
        };

        // Polling performs CDP I/O without blocking Stop. Once a result arrives,
        // fence every local write against the generation that requested it.
        let Ok(operation) = send_operation_lock().lock() else { return; };
        if current_mirror_gen(&session_id) != gen {
            return;
        }

        // Do not mirror another Agent's transcript into this session.
        // Journal snapshots name the bound agent. A mismatch is a skip, never a deep link.
        if let Some(ref expected) = expected_agent {
            if !snapshot_matches_agent(&snapshot.focused_agent_id, expected) {
                eprintln!(
                    "[grok-bot] mirror skip session={session_id}: snapshot {:?} != bound {expected}",
                    snapshot.focused_agent_id
                );
                drop(operation);
                if !mirror_watch_open(last_progress, Instant::now()) { break; }
                thread::sleep(Duration::from_millis(MIRROR_POLL_MS));
                continue;
            }
        }

        let progress_before_poll = last_progress;
        if snapshot.working {
            saw_working = true;
            // While Bot shows「正在工作」, do not let idle debounce elapse.
            confirm_mirror_running(&app.state::<crate::wait::WaitState>(), &session_id,
                expected_agent.as_deref(), &snapshot, &mut last_progress,
                Instant::now(), crate::store::now_ms());
        }
        // Only stamp live CDP activity onto this session when focus is known
        // and matches the bound agent. An unknown focus must not copy activity
        // text such as "goofish 已回复" onto another session's chip.
        let focus_bound = match (&expected_agent, &snapshot.focused_agent_id) {
            (Some(expected), Some(actual)) => actual == expected,
            _ => false,
        };
        let activity_for_label = if focus_bound {
            if !snapshot.activity_text.is_empty() {
                snapshot.activity_text.clone()
            } else if snapshot.working {
                "正在工作".to_string()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        if !activity_for_label.is_empty() {
            let prev = peek_session_activity(&session_id).unwrap_or_default();
            if prev != activity_for_label {
                set_session_activity(&session_id, &activity_for_label);
                crate::bridge::request_state_push();
            }
        }

        // Surface activity marks (thinking / tool progress) into the Linger session.
        let activities = activity_texts_after_user(&snapshot, &user_marker);
        for act in activities {
            if mirrored
                .iter()
                .any(|t| t == &act || t == &format_progress_body(&act))
            {
                continue;
            }
            let body = format_progress_body(&act);
            // Grow / replace the open progress bubble in place when still progress.
            if open_msg_id.is_some() && is_progress_body(&open_text) {
                if let Some(id) = open_msg_id.as_deref() {
                    let _ = set_message_body(&store, &session_id, id, &body);
                    if let Some(last) = mirrored.last_mut() {
                        *last = body.clone();
                    } else {
                        mirrored.push(body.clone());
                    }
                    open_text = body;
                    last_progress = Instant::now();
                    crate::bridge::request_state_push();
                    continue;
                }
            }
            match store.op_append_message_returning_id(
                &session_id,
                "assistant".into(),
                body.clone(),
                true,
            ) {
                Ok(Some(id)) => {
                    eprintln!(
                        "[grok-bot] mirror activity session={session_id} text={}",
                        act.chars().take(40).collect::<String>()
                    );
                    open_msg_id = Some(id);
                    open_text = body.clone();
                    mirrored.push(body);
                    last_progress = Instant::now();
                    crate::bridge::request_state_push();
                }
                Ok(None) => {
                    drop(operation);
                    mirror_session_gone(&app, &session_id, gen);
                    return;
                }
                Err(e) => eprintln!("[grok-bot] mirror activity err: {e}"),
            }
        }

        let after = assistant_texts_after_user(&snapshot, &user_marker);
        if !marker_seen {
            // Wait until Bot DOM shows our user bubble (or timeout).
            let has_user = snapshot.messages.iter().any(|m| {
                m.role == "user"
                    && !m.is_activity
                    && (m.text.trim() == user_marker.trim()
                        || m.text.contains(user_marker.trim())
                        || user_marker.contains(m.text.trim()) && !m.text.trim().is_empty())
            });
            if has_user {
                marker_seen = true;
            } else if started.elapsed() < Duration::from_millis(MIRROR_MARKER_WAIT_MS) {
                drop(operation);
                thread::sleep(Duration::from_millis(MIRROR_POLL_MS));
                continue;
            } else {
                eprintln!(
                    "[grok-bot] mirror: user marker not found in Bot DOM within {}ms; continuing best-effort",
                    MIRROR_MARKER_WAIT_MS
                );
                marker_seen = true;
            }
        }

        for text in after {
            if mirrored.iter().any(|t| t == &text) {
                // The reply is already stored. A progress row appended above it
                // this tick would otherwise stay after the bubble.
                if is_progress_body(&open_text)
                    && settle_skipped_reply(
                        &store,
                        &session_id,
                        &text,
                        &mut open_msg_id,
                        &mut open_text,
                    )
                {
                    crate::bridge::request_state_push();
                }
                continue;
            }
            match ingest_mirror_assistant_text(
                &store,
                &session_id,
                &text,
                dom_preview && !offscreen,
                &mut open_msg_id,
                &mut open_text,
                &mut mirrored,
            ) {
                MirrorIngest::Stored => last_progress = Instant::now(),
                MirrorIngest::AppendFailed => {}
                MirrorIngest::SessionGone => {
                    drop(operation);
                    mirror_session_gone(&app, &session_id, gen);
                    return;
                }
            }
        }

        if !snapshot.working && last_progress > progress_before_poll {
            // A real newly stored chunk also proves work when the client's
            // working badge is absent. Replayed unchanged text does not.
            confirm_mirror_progress(&app.state::<crate::wait::WaitState>(), &session_id,
                expected_agent.as_deref(), &snapshot, crate::store::now_ms());
        }
        let idle_ms = last_progress.elapsed().as_millis() as i64;
        // Count only non-progress prose toward "got a real reply"; progress-only
        // turns still need announce/idle/timeout (mirrored.len includes progress).
        let prose_count = mirrored.iter().filter(|t| !is_progress_body(t)).count();
        let settle_count = if prose_count > 0 {
            mirrored.len()
        } else {
            mirrored.len() // activity alone can settle after announce+idle
        };
        let finished = if silent || offscreen {
            silent_mirror_finished(snapshot.working, prose_count, marker_seen, idle_ms)
        } else {
            mirror_turn_finished_with_settle(
                snapshot.working,
                snapshot.replied_announce,
                settle_count,
                idle_ms,
                MIRROR_IDLE_DONE_MS,
                MIRROR_ANNOUNCE_SETTLE_MS,
            )
        };
        if finished {
            eprintln!(
                "[grok-bot] mirror done session={session_id} bubbles={} prose={} working={} replied={} idle_ms={idle_ms} saw_working={saw_working}",
                mirrored.len(),
                prose_count,
                snapshot.working,
                snapshot.replied_announce
            );
            drop(operation);
            drain_send_queue_for_generation(&store, &session_id, Some(gen));
            return;
        }

        drop(operation);
        if !mirror_watch_open(last_progress, Instant::now()) { break; }
        thread::sleep(Duration::from_millis(MIRROR_POLL_MS));
    }

    eprintln!(
        "[grok-bot] mirror timeout session={session_id} bubbles={}",
        mirrored.len()
    );
    drain_send_queue_for_generation(&store, &session_id, Some(gen));
}

fn mirror_session_gone(app: &AppHandle, session_id: &str, gen: u64) {
    let Ok(_operation) = send_operation_lock().lock() else { return; };
    if current_mirror_gen(session_id) != gen { return; }
    eprintln!("[grok-bot] mirror stop session={session_id}: session gone");
    end_bot_replying(app, session_id);
    if let Some((next_id, pending)) = drop_send_gate(session_id) {
        let store = app.state::<Store>();
        if !deliver_send(&store, &next_id, pending) {
            drain_send_queue_inner(&store, &next_id);
            crate::bridge::request_state_push();
            return;
        }
    }
    crate::bridge::request_state_push();
}

enum MirrorIngest {
    Stored,
    AppendFailed,
    SessionGone,
}

/// One assistant bubble from a mirror poll.
///
/// A window preview grows in place. A write that does not land (the row was
/// finalized by the replica) is not recorded in `open_text` / `mirrored`; the
/// text falls through and can be adopted or appended. A journal mirror
/// (`dom_preview == false`) still overwrites the open row.
fn ingest_mirror_assistant_text(
    store: &Store,
    session_id: &str,
    text: &str,
    dom_preview: bool,
    open_msg_id: &mut Option<String>,
    open_text: &mut String,
    mirrored: &mut Vec<String>,
) -> MirrorIngest {
    let output = store.assistant_output(session_id, text);
    let text = output.as_str();
    if !open_text.is_empty() && text != open_text.as_str() && mirror_text_extends(open_text, text) {
        if let Some(id) = open_msg_id.clone() {
            if dom_preview {
                match grow_dom_preview(store, session_id, &id, text).unwrap_or(PreviewGrow::NotPreview)
                {
                    PreviewGrow::Wrote => {
                        *open_text = text.to_string();
                        note_mirrored_growth(mirrored, text);
                        crate::bridge::request_state_push();
                        return MirrorIngest::Stored;
                    }
                    // Live preview already has this text or more. Remember the
                    // shorter snapshot so it is not appended, and do not rewind
                    // the stored body.
                    PreviewGrow::Kept => {
                        if mirrored.iter().all(|t| t != text) {
                            mirrored.push(text.to_string());
                        }
                        if let Some(live) = message_body(store, session_id, &id) {
                            let n_live = normalize_for_match(&live);
                            let n_open = normalize_for_match(open_text);
                            if n_live.len() > n_open.len() && n_live.starts_with(&n_open) {
                                *open_text = live;
                            }
                        }
                        crate::bridge::request_state_push();
                        return MirrorIngest::Stored;
                    }
                    PreviewGrow::NotPreview => {}
                }
            } else if set_message_body(store, session_id, &id, text).unwrap_or(false) {
                *open_text = text.to_string();
                note_mirrored_growth(mirrored, text);
                crate::bridge::request_state_push();
                return MirrorIngest::Stored;
            }
        }
    }

    // Reconcile may already have imported this reply (replica or window) as
    // the session's last row: adopt it instead of appending.
    if let Some((last_id, last_dom)) = last_assistant_matching(store, session_id, text) {
        let grew = if last_dom {
            set_dom_preview_body_if_longer(store, session_id, &last_id, text).unwrap_or(false)
        } else {
            false
        };
        // A failed lengthening write must not mark the longer text stored
        // unless the live row already contains it.
        if grew || live_body_covers(store, session_id, &last_id, text) {
            drop_trailing_progress(store, session_id, &last_id);
            *open_msg_id = Some(last_id);
            *open_text = text.to_string();
            mirrored.push(text.to_string());
            crate::bridge::request_state_push();
            return MirrorIngest::Stored;
        }
    }

    match store.op_append_message_returning_id(
        session_id,
        "assistant".into(),
        text.to_string(),
        true,
    ) {
        Ok(Some(id)) => {
            if dom_preview {
                let _ = replace_message_body(store, session_id, &id, text, Some(true));
            }
            eprintln!("[grok-bot] mirror append session={session_id} chars={}", text.len());
            *open_msg_id = Some(id);
            *open_text = text.to_string();
            mirrored.push(text.to_string());
            crate::bridge::request_state_push();
            MirrorIngest::Stored
        }
        Ok(None) => MirrorIngest::SessionGone,
        Err(e) => {
            eprintln!("[grok-bot] mirror append err: {e}");
            MirrorIngest::AppendFailed
        }
    }
}

fn note_mirrored_growth(mirrored: &mut Vec<String>, text: &str) {
    if mirrored.last().map(String::as_str) != Some(text) {
        if let Some(last) = mirrored.last_mut() {
            *last = text.to_string();
        } else {
            mirrored.push(text.to_string());
        }
    }
}

fn message_body(store: &Store, session_id: &str, message_id: &str) -> Option<String> {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| s.messages.iter().find(|m| m.id == message_id))
            .map(|m| m.body.clone())
    })
}

enum PreviewGrow {
    Wrote,
    /// Still a preview, and the live body is not a shorter prefix of `body`.
    Kept,
    /// Missing, or no longer a window preview.
    NotPreview,
}

/// Grow a window preview in one lock. A shorter snapshot does not write.
fn grow_dom_preview(
    store: &Store,
    session_id: &str,
    message_id: &str,
    body: &str,
) -> Result<PreviewGrow, String> {
    let output = store.assistant_output(session_id, body);
    let body = output.as_str();
    store.mutate_sessions(|s| {
        let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
            return PreviewGrow::NotPreview;
        };
        let Some(msg) = sess.messages.iter_mut().find(|m| m.id == message_id) else {
            return PreviewGrow::NotPreview;
        };
        if !message_is_dom_preview(msg) {
            return PreviewGrow::NotPreview;
        }
        let n_old = normalize_for_match(&msg.body);
        let n_new = normalize_for_match(body);
        if n_new.len() > n_old.len() && n_new.starts_with(&n_old) && !n_new.is_empty() {
            msg.body = body.to_string();
            return PreviewGrow::Wrote;
        }
        PreviewGrow::Kept
    })
}

/// Drop a trailing progress row once `text` is already the stored reply.
/// Returns whether the open cursor moved back onto that reply.
fn settle_skipped_reply(
    store: &Store,
    session_id: &str,
    text: &str,
    open_msg_id: &mut Option<String>,
    open_text: &mut String,
) -> bool {
    if !is_progress_body(open_text) {
        return false;
    }
    let Some((keep, _)) = last_assistant_matching(store, session_id, text) else {
        return false;
    };
    drop_trailing_progress(store, session_id, &keep);
    *open_msg_id = Some(keep);
    *open_text = text.to_string();
    true
}

fn set_message_body(
    store: &Store,
    session_id: &str,
    message_id: &str,
    body: &str,
) -> Result<bool, String> {
    let output = store.assistant_output(session_id, body);
    let body = output.as_str();
    store.mutate_sessions(|s| {
        let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
            return false;
        };
        let Some(msg) = sess.messages.iter_mut().find(|m| m.id == message_id) else {
            return false;
        };
        msg.body = body.to_string();
        true
    })
}

/// `new` is `old` grown (raw prefix), or the same text re-rendered / grown
/// once markdown is normalized away.
fn mirror_text_extends(old: &str, new: &str) -> bool {
    if new.starts_with(old) && new.len() > old.len() {
        return true;
    }
    let n_old = normalize_for_match(old);
    let n_new = normalize_for_match(new);
    !n_old.is_empty() && n_new.starts_with(&n_old)
}

fn set_dom_preview_body_if_longer(
    store: &Store,
    session_id: &str,
    message_id: &str,
    body: &str,
) -> Result<bool, String> {
    let output = store.assistant_output(session_id, body);
    let body = output.as_str();
    // Length is judged on the live row, in the same lock as the write. A
    // snapshot taken before this lock can already be shorter than a preview
    // another mirror tick or reconcile has grown.
    store.mutate_sessions(|s| {
        let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
            return false;
        };
        let Some(msg) = sess.messages.iter_mut().find(|m| m.id == message_id) else {
            return false;
        };
        if !message_is_dom_preview(msg) {
            return false;
        }
        let n_old = normalize_for_match(&msg.body);
        let n_new = normalize_for_match(body);
        if !(n_new.len() > n_old.len() && n_new.starts_with(&n_old)) {
            return false;
        }
        msg.body = body.to_string();
        true
    })
}

/// Last non-progress row when it is an assistant reply matching `text`.
/// A trailing `⏳` progress line is not the reply. Final rows match only when
/// the normalized text is the same; a window preview may still be a prefix of
/// the text that just grew. Returns `(id, is_dom_preview)`.
fn last_assistant_matching(store: &Store, session_id: &str, text: &str) -> Option<(String, bool)> {
    store.read(|data| {
        let last = data
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)?
            .messages
            .iter()
            .rev()
            .find(|m| !is_progress_body(&m.body))?;
        if last.role != "assistant" {
            return None;
        }
        let n_row = normalize_for_match(&last.body);
        let n_in = normalize_for_match(text);
        if n_row.is_empty() || n_in.is_empty() || !incoming_keeps_images(&last.body, text) {
            return None;
        }
        let dom = message_is_dom_preview(last);
        let matches = if dom {
            n_row == n_in || (n_in.starts_with(&n_row) && n_in.chars().count() > n_row.chars().count())
        } else {
            n_row == n_in
        };
        if !matches {
            return None;
        }
        Some((last.id.clone(), dom))
    })
}

/// Remove progress bubbles that sit after `keep_id` with nothing else behind
/// them. A mirror tick appends `⏳` before it adopts the reply, which leaves
/// the progress line beside the finished assistant.
fn drop_trailing_progress(store: &Store, session_id: &str, keep_id: &str) {
    let ids: Vec<String> = store.read(|data| {
        let Some(sess) = data.sessions.sessions.iter().find(|s| s.id == session_id) else {
            return Vec::new();
        };
        let Some(pos) = sess.messages.iter().position(|m| m.id == keep_id) else {
            return Vec::new();
        };
        let tail = &sess.messages[pos + 1..];
        if tail.is_empty() || tail.iter().any(|m| !is_progress_body(&m.body)) {
            return Vec::new();
        }
        tail.iter().map(|m| m.id.clone()).collect()
    });
    for id in ids {
        let _ = store.op_delete_message(session_id, &id);
    }
}

pub fn submit_not_wired(_session_id: &str) -> Result<Value, String> {
    Err(cdp_unreachable_message(cdp_port()))
}

/// Pull a grokbot session forward without switching the desktop chat.
///
/// The disk replica is imported first (ordered suffix after the last shared
/// message). The live DOM is imported only when Bot is already focused on this
/// agent. Neither path deep-links or clicks. Window rows are previews that the
/// replica replaces in place; adjacent duplicates left by older builds are
/// collapsed. Returns appended + updated + removed rows.
pub fn reconcile_session_from_cdp(store: &Store, session_id: &str) -> Result<u32, String> {
    static HEALED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    if !is_grok_bot_id(session_id) {
        return Ok(0);
    }
    if verify_session_owner(store, session_id).is_err() {
        return Ok(0);
    }
    let Some(expected_agent) = session_bot_agent_id(store, session_id) else {
        eprintln!("[grok-bot] reconcile skip session={session_id}: no botAgentId");
        return Ok(0);
    };

    let mut changed = reconcile_imports(store, session_id, &expected_agent)?;
    // 第一次整段扫，之后只扫尾部。
    let full = HEALED
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .map(|mut set| set.insert(session_id.to_string()))
        .unwrap_or(false);
    changed += collapse_adjacent_assistant_dups(store, session_id, full)?;
    if changed > 0 {
        eprintln!("[grok-bot] reconcile session={session_id} changed={changed}");
        crate::bridge::request_state_push();
    }
    Ok(changed)
}

fn reconcile_imports(store: &Store, session_id: &str, expected_agent: &str) -> Result<u32, String> {
    let replica = replica_turns_for_agent(expected_agent);
    let appended = append_passive_tail(store, session_id, &replica, TurnSource::Replica)?;

    if !cdp_http_up(cdp_port()) {
        return Ok(appended);
    }

    let focused = match cdp_focused_agent_id() {
        Ok(id) => id,
        Err(e) => {
            eprintln!("[grok-bot] reconcile live skip session={session_id}: focus probe {e}");
            return Ok(appended);
        }
    };
    if !passive_focus_allows_import(expected_agent, focused.as_deref()) {
        eprintln!(
            "[grok-bot] reconcile live skip session={session_id}: Bot shows {:?}, bound {expected_agent}",
            focused
        );
        return Ok(appended);
    }
    let snap = match cdp_transcript_snapshot() {
        Ok(snap) => snap,
        Err(e) => {
            eprintln!("[grok-bot] reconcile live skip session={session_id}: {e}");
            return Ok(appended);
        }
    };
    if !snapshot_matches_agent(&snap.focused_agent_id, expected_agent) {
        eprintln!(
            "[grok-bot] reconcile live skip session={session_id}: snapshot agent {:?} != bound {}",
            snap.focused_agent_id, expected_agent
        );
        return Ok(appended);
    }
    let bot: Vec<(String, String)> = snap
        .messages
        .into_iter()
        .filter(|m| !m.is_activity)
        .filter(|m| m.role == "user" || m.role == "assistant")
        .map(|m| (m.role, m.text.trim().to_string()))
        .filter(|(_, t)| !t.is_empty())
        .collect();
    Ok(appended + append_passive_tail(store, session_id, &bot, TurnSource::Dom)?)
}

fn append_passive_tail(
    store: &Store,
    session: &str,
    incoming: &[(String, String)],
    source: TurnSource,
) -> Result<u32, String> {
    if !desktop_journal_enabled() && !pending_journal_sessions().contains(session) {
        return append_unshared_tail_from(store, session, incoming, source);
    }
    // Leave the original user row to the journal receipt. Importing an echo
    // while that row is uncommitted could add a second copy of the send.
    let Ok(_operation) = send_operation_lock().try_lock() else {
        return Ok(0);
    };
    if pending_journal_sessions().contains(session) {
        return Ok(0);
    }
    append_unshared_tail_from(store, session, incoming, source)
}

/// Rate-limited reconcile for the active grokbot session.
///
/// Disk-replica import runs even when CDP is down. Live DOM import runs only
/// when Bot is already on that agent. Does not deep-link, click, or cold-start.
pub fn maybe_reconcile_active_session(store: &Store) {
    static LAST: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let active = store.read(|d| d.sessions.active_session_id.clone());
    let Some(sid) = active else { return };
    if !is_grok_bot_id(&sid) {
        return;
    }
    let map = LAST.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let mut g = map.lock().expect("reconcile rate");
        let now = Instant::now();
        if let Some(prev) = g.get(&sid) {
            if now.duration_since(*prev) < Duration::from_secs(2) {
                return;
            }
        }
        g.insert(sid.clone(), now);
    }
    match reconcile_session_from_cdp(store, &sid) {
        Ok(n) if n > 0 => {}
        Ok(_) => {}
        Err(e) => eprintln!("[grok-bot] reconcile active err: {e}"),
    }
}

pub fn stop(wait: &crate::wait::WaitState, session_id: &str) -> Result<Value, String> {
    let app = APP.get().ok_or_else(|| "Grok Bot 运行时尚未初始化，未停止任何会话".to_string())?;
    stop_with_store(&app.state::<Store>(), wait, session_id)
}

/// Bot's global computer-use model is not a chat model catalog. Keep its
/// capability response separate so neither client falls through to Cursor.
pub fn model_snapshot() -> Value {
    json!({
        "ok": true, "engine": "grok-bot", "supported": false,
        "model": "", "modelLabel": "Grok Bot", "effort": "", "effortLabel": "",
        "models": [], "modes": [], "params": [], "maxMode": false,
        "capabilities": {"model": false, "mode": false, "stop": true},
        "note": "Grok Bot 未提供会话模型、档位和模式目录，请在 Bot 中设置"
    })
}

pub fn stop_with_store(store: &Store, wait: &crate::wait::WaitState, session_id: &str) -> Result<Value, String> {
    let _operation = send_operation_lock().lock()
        .map_err(|_| "grok-bot send operation lock poisoned".to_string())?;
    stop_locked(store, wait, session_id)
}

pub(crate) const STOP_UNKNOWN: &str = "Grok Bot 停止结果待核对";

fn reconcile_pending_stops(store: &Store, wait: &crate::wait::WaitState) {
    let sessions = send_gate().lock().map(|gate| gate.journal_pending.iter()
        .filter(|(_, pending)| pending.stop.is_some()).map(|(id, _)| id.clone()).collect::<Vec<_>>())
        .unwrap_or_default();
    for session in sessions {
        let Ok(_operation) = send_operation_lock().try_lock() else { return; };
        let pending = send_gate().lock().is_ok_and(|gate| {
            gate.journal_pending.get(&session).is_some_and(|send| send.stop.is_some())
        });
        if pending { let _ = stop_locked(store, wait, &session); }
    }
}

// The queue stays owned by this stop across read failures and host restarts.
fn revoke_stopping_send(store: &Store, session: &str, send: &mut PendingJournalSend) -> Result<PendingSendStop, String> {
    let pending_error = || format!("{STOP_UNKNOWN} [requestId={}]", send.id);
    if !journal_owner_matches(store, session, &send.receipt) || send.receipt.account != read_current_account_id() {
        return Err(pending_error());
    }
    if let Some(stop @ (PendingSendStop::Revoked | PendingSendStop::AcceptedWithoutTarget)) = send.stop {
        return Ok(stop);
    }
    if !send.confirmed_unsent && !send.accepted {
        let revoke = || cdp_revoke_page_send(&send.receipt, &send.id, send.uses_dom(), false);
        match revoke().or_else(|_| revoke()).map_err(|_| pending_error())? {
            Some(proof) => {
                send.confirmed_unsent = !proof.started;
                send.accepted = proof.accepted;
                if let Some(nonce) = proof.nonce {
                    if send.receipt.nonce.as_ref().is_some_and(|original| original != &nonce) {
                        return Err(pending_error());
                    }
                    send.receipt.nonce = Some(nonce);
                }
            }
            None if !send.uses_dom() && cdp_reloaded_journal_accepted(&send.receipt) => {
                // Record acceptance before reading the active run. A transport
                // error must leave the stop and wait scope available for retry.
                send.accepted = true;
                save_pending_journal_send(store, session, send).map_err(|_| pending_error())?;
                if let Some(attempt) = &mut send.stop_attempt {
                    if attempt.target.is_none() {
                        attempt.target = Some(cdp_capture_stop_run(&send.receipt).map_err(|_| pending_error())?);
                    }
                }
                let identified = send.stop_attempt.as_ref().and_then(|attempt| attempt.target.as_ref()).is_some_and(|target| {
                    (target.running == Some(false) && !target.has_identity()) || target.nonce.is_some()
                });
                if !identified {
                    send.stop = Some(PendingSendStop::AcceptedWithoutTarget);
                    save_pending_journal_send(store, session, send).map_err(|_| pending_error())?;
                    return Ok(PendingSendStop::AcceptedWithoutTarget);
                }
            }
            None => return Err(pending_error()),
        }
    }
    send.stop = Some(PendingSendStop::Revoked);
    save_pending_journal_send(store, session, send).map_err(|_| pending_error())?;
    Ok(PendingSendStop::Revoked)
}

fn stop_pending_send(store: &Store, session: &str, send: &mut PendingJournalSend) -> Result<Value, String> {
    let mut target = NativeStopRun::default();
    if let Some(attempt) = &mut send.stop_attempt {
        target = attempt.target.clone().unwrap_or_default();
        if let Some(nonce) = &send.receipt.nonce {
            match target.nonce.as_ref() {
                Some(observed) if observed != nonce => return Ok(json!({"ok":true,"stopOutcome":"replaced"})),
                None => {
                    // A run ID first seen without the original nonce may belong to a successor.
                    target.turn = None;
                    target.nonce = Some(nonce.clone());
                }
                _ => {}
            }
        }
        if !attempt.interrupted && target.has_identity() {
            attempt.target = Some(target.clone());
            attempt.interrupted = true;
            save_pending_journal_send(store, session, send).map_err(|_| STOP_UNKNOWN)?;
        }
    }
    cdp_stop_pending_run(&send.receipt, &target).map_err(|error| format!("{STOP_UNKNOWN}，{error}"))
}

fn release_stop_head(session: &str) -> Result<(), String> {
    let mut gate = send_gate().lock().map_err(|_| STOP_UNKNOWN)?;
    if gate.queue.get(session).is_some_and(|queue| !queue.is_empty()) {
        gate.journal_pending.remove(session);
        gate.restored_queues.insert(session.to_owned(), 0);
    } else {
        gate.end_idle(session);
    }
    drop(gate);
    crate::bridge::request_state_push();
    Ok(())
}

fn stop_locked(store: &Store, wait: &crate::wait::WaitState, session_id: &str) -> Result<Value, String> {
    let profile = verify_session_owner(store, session_id)?;
    let agent_id = session_bot_agent_id(store, session_id)
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| "此会话未绑定 Grok Bot Agent，未停止任何会话".to_string())?;
    let mut original = send_gate().lock().map_err(|_| "Grok Bot 发送队列不可用")?
        .journal_pending.get(session_id).cloned();
    let scope = wait.stop_scope(session_id);
    if let Some(send) = &mut original {
        if send.stop.is_none() {
            if !journal_owner_matches(store, session_id, &send.receipt) || send.receipt.account != read_current_account_id() {
                return Err(STOP_UNKNOWN.into());
            }
            send.stop = Some(PendingSendStop::Requested);
            send.stop_attempt = Some(PendingStopAttempt { target: None, scope: scope.clone(), interrupted: false });
            save_pending_journal_send(store, session_id, send).map_err(|_| STOP_UNKNOWN)?;
            let target = cdp_capture_stop_run(&send.receipt).map_err(|_| STOP_UNKNOWN)?;
            send.stop_attempt.as_mut().expect("saved stop attempt").target = Some(target);
            save_pending_journal_send(store, session_id, send).map_err(|_| STOP_UNKNOWN)?;
        }
        if revoke_stopping_send(store, session_id, send)? == PendingSendStop::AcceptedWithoutTarget {
            // Readback proves acceptance, but this page cannot bind the stop
            // to the accepted run. Let the existing queue resume after idle.
            settle_journal_send(store, session_id, send, JournalOutcome::Accepted).map_err(|_| STOP_UNKNOWN)?;
            release_stop_head(session_id)?;
            return Err(format!("{STOP_UNKNOWN}，原投递已受理"));
        }
    }
    let accepted = original.as_ref().is_some_and(|send| {
        send.accepted || !send.confirmed_unsent && !send.uses_dom() && cdp_desktop_journal_accepted(&send.receipt)
    });
    if original.as_ref().is_some_and(|send| send.receipt.account != read_current_account_id()) {
        return Err(STOP_UNKNOWN.into());
    }
    let result = if let Some(send) = &mut original {
        stop_pending_send(store, session_id, send)?
    } else {
        if let Some(profile) = profile {
            validate_account_agent(&agent_id, &profile.identity.key)?;
        }
        // This transcript's exact native session ID is the empty string.
        cdp_interrupt_agent_run(&agent_id, "")?
    };
    if let Some(send) = &original {
        let replaced = result["stopOutcome"] == "replaced";
        let outcome = JournalOutcome::Stopped { accepted, cancel_queue: !replaced };
        settle_journal_send(store, session_id, send, outcome)
            .map_err(|_| format!("{STOP_UNKNOWN} [requestId={}]", send.id))?;
        cdp_forget_page_send(&send.receipt, &send.id, send.uses_dom());
        if replaced {
            release_stop_head(session_id)?;
            return Err("Grok Bot 原回合已结束，当前会话状态已更新".into());
        }
    } else {
        store.commit_session_metadata(
            |data| data.sessions.iter().any(|row| row.id == session_id && row.extra.contains_key(SEND_QUEUE)).then_some(()),
            |data, _| {
                if let Some(row) = data.sessions.iter_mut().find(|row| row.id == session_id) {
                    cancel_saved_queue(row);
                }
            },
        )?;
    }
    let original_scope = match &original {
        Some(send) => send.stop_attempt.as_ref().map(|attempt| &attempt.scope),
        None => Some(&scope),
    };
    let aborted = original_scope.and_then(|scope| wait.abort_scoped_waits(session_id, scope));
    if aborted.is_some() {
        bump_mirror_gen(session_id);
        take_session_activity(session_id);
        clear_overlay_replying_hold(session_id);
    }
    let next = drop_send_gate(session_id);
    if let Some((next_id, pending)) = next {
        if !deliver_send(store, &next_id, pending) { drain_send_queue_inner(store, &next_id); }
    }
    crate::bridge::request_state_push();
    let aborted = aborted.ok_or("Grok Bot 原回合已结束，当前会话状态已更新")?;
    Ok(json!({"ok":true,"engine":"grok-bot","agentId":agent_id,"sessionId":session_id,"aborted":aborted,"result":result}))
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn dirs_user_data() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        return std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }
}

fn dirs_local_app_data() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("tasklist");
    cmd.args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .creation_flags(CREATE_NO_WINDOW);
    let Ok(output) = cmd.output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // CSV: "Image Name","PID",...
    text.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains(&format!(",\"{pid}\"")) || lower.contains(&format!(",{pid},"))
    })
}

#[cfg(target_os = "macos")]
fn process_alive(pid: u32) -> bool {
    crate::host::process_exists(i64::from(pid))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn process_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(windows)]
fn grok_bot_process_running() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("tasklist");
    cmd.args(["/FI", "IMAGENAME eq Grok Bot.exe", "/NH", "/FO", "CSV"])
        .creation_flags(CREATE_NO_WINDOW);
    let Ok(output) = cmd.output() else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    let text = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    text.contains("grok bot.exe")
}

#[cfg(target_os = "macos")]
fn grok_bot_process_running() -> bool {
    macos_bundle_running("Grok Bot.app")
}

#[cfg(not(any(windows, target_os = "macos")))]
fn grok_bot_process_running() -> bool {
    false
}

#[cfg(target_os = "macos")]
fn macos_bundle_running(bundle_file_name: &str) -> bool {
    !macos_bundle_pids(bundle_file_name).is_empty()
}

#[cfg(target_os = "macos")]
fn macos_bundle_pids(bundle_file_name: &str) -> Vec<u32> {
    let Ok(output) = std::process::Command::new("ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    crate::host::pids_in_bundle(&text, bundle_file_name)
}

#[cfg(target_os = "macos")]
fn wait_bundle_exit(bundle_file_name: &str) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if macos_bundle_pids(bundle_file_name).is_empty() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[cfg(target_os = "macos")]
fn kill_macos_bundle(bundle_file_name: &str) -> Result<(), String> {
    signal_bundle_pids(bundle_file_name, "-TERM");
    if wait_bundle_exit(bundle_file_name) {
        return Ok(());
    }
    signal_bundle_pids(bundle_file_name, "-KILL");
    if wait_bundle_exit(bundle_file_name) {
        Ok(())
    } else {
        Err(format!("{bundle_file_name} 还在运行，没法带上调试端口重新打开"))
    }
}

#[cfg(target_os = "macos")]
fn signal_bundle_pids(bundle_file_name: &str, signal: &str) {
    for pid in macos_bundle_pids(bundle_file_name) {
        let _ = std::process::Command::new("kill")
            .args([signal, &pid.to_string()])
            .status();
    }
}

/// Min gap between automatic cold-starts (avoid thrashing if Bot refuses to bind CDP).
const CDP_ENSURE_COOLDOWN: Duration = Duration::from_secs(20);
/// How long to wait for /json/version after a cold-start launch.
const CDP_ENSURE_WAIT: Duration = Duration::from_secs(45);

static LAST_CDP_ENSURE_AT: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();
/// Serializes kill+launch so two sends do not interleave cold-starts.
static CDP_ENSURE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
/// True while a cold-start is in flight (mobile/desktop can show 「正在连接…」).
static CDP_ENSURE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

fn last_cdp_ensure_slot() -> &'static Mutex<Option<Instant>> {
    LAST_CDP_ENSURE_AT.get_or_init(|| Mutex::new(None))
}

fn cdp_ensure_lock() -> &'static Mutex<()> {
    CDP_ENSURE_LOCK.get_or_init(|| Mutex::new(()))
}

pub fn cdp_ensure_in_progress() -> bool {
    CDP_ENSURE_IN_PROGRESS.load(Ordering::Relaxed)
}

/// Status JSON for mobile and desktop. Read-only.
///
/// `cdpEnsuring` is true only while a send or an explicit open is already
/// cold-starting. A down port must not start that kill from a status poll.
pub fn status_json() -> Value {
    read_desktop_status().to_json()
}

/// Cold-start Grok Bot with `--remote-debugging-port` when CDP is down.
///
/// Bot is single-instance: an already-running process without the flag cannot
/// gain CDP, so this quits Bot and relaunches it. Called from an actual send
/// and from explicit open-app. Status polling must not call this: killing a
/// running Bot drops local-exec, and the computer then looks offline.
///
/// `force` bypasses the cooldown (used on the send path).
pub fn ensure_cdp_up(force: bool) -> bool {
    let port = cdp_port();
    if cdp_http_up(port) {
        return true;
    }

    let _guard = cdp_ensure_lock().lock().expect("grok-bot cdp ensure lock");
    // Re-check under lock: another thread may have finished recovery.
    if cdp_http_up(port) {
        return true;
    }

    {
        let mut slot = last_cdp_ensure_slot()
            .lock()
            .expect("grok-bot cdp ensure cooldown");
        if !force {
            if let Some(prev) = *slot {
                if prev.elapsed() < CDP_ENSURE_COOLDOWN {
                    return false;
                }
            }
        }
        *slot = Some(Instant::now());
    }

    CDP_ENSURE_IN_PROGRESS.store(true, Ordering::Relaxed);
    let result = (|| {
        #[cfg(windows)]
        {
            match ensure_cdp_up_windows(port) {
                Ok(()) => {
                    let up = cdp_http_up(port);
                    eprintln!("[grok-bot] ensure_cdp_up done port={port} cdp_up={up}");
                    up
                }
                Err(e) => {
                    eprintln!("[grok-bot] ensure_cdp_up failed: {e}");
                    false
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            match ensure_cdp_up_macos(port) {
                Ok(()) => cdp_http_up(port),
                Err(e) => {
                    eprintln!("[grok-bot] ensure_cdp_up failed: {e}");
                    false
                }
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = port;
            false
        }
    })();
    CDP_ENSURE_IN_PROGRESS.store(false, Ordering::Relaxed);
    result
}

fn restore_agent_after_cold_start(agent_id: Option<&str>) {
    let Some(agent_id) = agent_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return;
    };
    thread::sleep(Duration::from_millis(600));
    for attempt in 1..=5 {
        if let Err(error) = focus_agent(agent_id) {
            eprintln!("[grok-bot] restore last-agent attempt {attempt}: {error}");
        }
        match cdp_focused_agent_id() {
            Ok(Some(focused)) if focused == agent_id => {
                eprintln!("[grok-bot] restored selection.last-agent {agent_id}");
                return;
            }
            Ok(other) => {
                eprintln!("[grok-bot] restore last-agent attempt {attempt} focused {other:?}");
            }
            Err(error) => eprintln!("[grok-bot] restore last-agent probe: {error}"),
        }
        thread::sleep(Duration::from_millis(400));
    }
    eprintln!("[grok-bot] CDP is up; could not confirm selection.last-agent {agent_id}");
}

#[cfg(windows)]
fn ensure_cdp_up_windows(port: u16) -> Result<(), String> {
    if cdp_http_up(port) {
        return Ok(());
    }

    // Read before taskkill. The relaunch opens whatever selection.last-agent
    // Bot saved; capturing it here lets us put that chat back after CDP is up.
    let restore_agent = read_selection_last_agent();
    eprintln!(
        "[grok-bot] cold start will restore last-agent {:?}",
        restore_agent
    );

    let was_running = grok_bot_process_running();
    if was_running {
        eprintln!(
            "[grok-bot] Bot running without CDP; cold-starting with --remote-debugging-port={port}"
        );
        kill_grok_bot_processes()?;
        // Wait until the single-instance lock is released.
        for _ in 0..30 {
            if !grok_bot_process_running() {
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
        if grok_bot_process_running() {
            // Second force pass.
            let _ = kill_grok_bot_processes();
            thread::sleep(Duration::from_secs(1));
        }
        if grok_bot_process_running() {
            return Err("Grok Bot still running after taskkill; cannot cold-start CDP".into());
        }
    } else {
        eprintln!("[grok-bot] Bot not running; launching with --remote-debugging-port={port}");
    }

    launch_grok_bot_with_cdp(port)?;

    let deadline = Instant::now() + CDP_ENSURE_WAIT;
    while Instant::now() < deadline {
        if cdp_http_up(port) {
            restore_agent_after_cold_start(restore_agent.as_deref());
            return Ok(());
        }
        // Relaunch once if the process vanished without binding CDP.
        if !grok_bot_process_running() {
            eprintln!("[grok-bot] Bot exited before CDP bound; relaunching once");
            launch_grok_bot_with_cdp(port)?;
        }
        thread::sleep(Duration::from_millis(500));
    }
    if cdp_http_up(port) {
        restore_agent_after_cold_start(restore_agent.as_deref());
        Ok(())
    } else {
        Err(format!(
            "CDP still unreachable on 127.0.0.1:{port} after cold-start"
        ))
    }
}

#[cfg(windows)]
fn kill_grok_bot_processes() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // /T kills child processes of the Electron tree.
    let output = std::process::Command::new("taskkill")
        .args(["/F", "/IM", "Grok Bot.exe", "/T"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("taskkill Grok Bot failed: {e}"))?;
    let code = output.status.code().unwrap_or(-1);
    // 0 = killed, 128 = not found — both fine for our purpose.
    if code != 0 && code != 128 {
        let stderr = String::from_utf8_lossy(&output.stderr);
        eprintln!("[grok-bot] taskkill exit={code} stderr={}", stderr.trim());
    }
    Ok(())
}

#[cfg(windows)]
fn launch_grok_bot_with_cdp(port: u16) -> Result<(), String> {
    // Do NOT set CREATE_NO_WINDOW — Bot is a GUI Electron app.
    let exe = locate_exe().ok_or_else(|| {
        "Grok Bot.exe not found under %LOCALAPPDATA%\\Programs\\Grok Bot (set LINGER_GROK_BOT_EXE)"
            .to_string()
    })?;
    let arg = format!("--remote-debugging-port={port}");
    // Direct spawn so the flag is on the main process (deep link cannot add it).
    std::process::Command::new(&exe)
        .arg(&arg)
        .spawn()
        .map_err(|e| format!("failed to launch Grok Bot with CDP: {e}"))?;
    eprintln!("[grok-bot] launched {exe} {arg}");
    Ok(())
}

#[cfg(target_os = "macos")]
fn ensure_cdp_up_macos(port: u16) -> Result<(), String> {
    if cdp_http_up(port) {
        return Ok(());
    }
    let restore_agent = read_selection_last_agent();
    if grok_bot_process_running() {
        kill_macos_bundle("Grok Bot.app")?;
        for _ in 0..30 {
            if !grok_bot_process_running() {
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
        if grok_bot_process_running() {
            return Err("Grok Bot 还在运行，没法带上调试端口重新打开".into());
        }
    }
    launch_grok_bot_with_cdp_macos(port)?;
    let mut relaunched = false;
    let mut saw_running = false;
    let deadline = Instant::now() + CDP_ENSURE_WAIT;
    while Instant::now() < deadline {
        if cdp_http_up(port) {
            restore_agent_after_cold_start(restore_agent.as_deref());
            return Ok(());
        }
        if grok_bot_process_running() {
            saw_running = true;
        } else if saw_running && !relaunched {
            relaunched = true;
            launch_grok_bot_with_cdp_macos(port)?;
        }
        thread::sleep(Duration::from_millis(500));
    }
    if cdp_http_up(port) {
        restore_agent_after_cold_start(restore_agent.as_deref());
        Ok(())
    } else {
        Err(format!(
            "CDP still unreachable on 127.0.0.1:{port} after cold-start"
        ))
    }
}

#[cfg(target_os = "macos")]
fn macos_launch_exe() -> Result<String, String> {
    if let Some(explicit) = std::env::var_os("LINGER_GROK_BOT_EXE") {
        let path = PathBuf::from(&explicit);
        if path.is_file() {
            if crate::host::is_app_translocation(&path) {
                return Err(
                    "这个应用还在磁盘映像的临时目录里。请先把它拖进「应用程序」再打开。".into(),
                );
            }
            return Ok(path_string(&path));
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let candidates = crate::host::macos_bundle_candidates(home.as_deref(), "Grok Bot.app");
    crate::host::find_macos_app_exe(&candidates).map(|path| path_string(&path))
}

#[cfg(target_os = "macos")]
fn launch_grok_bot_with_cdp_macos(port: u16) -> Result<(), String> {
    let exe = macos_launch_exe()?;
    let arg = format!("--remote-debugging-port={port}");
    std::process::Command::new(&exe)
        .arg(&arg)
        .spawn()
        .map_err(|e| crate::host::explain_exec_error("Grok Bot", &e))?;
    eprintln!("[grok-bot] launched {exe} {arg}");
    Ok(())
}

pub const OPEN_DEEP_LINK: &str = "grokbot://app/v1/open";

/// Focus or launch Grok Bot.
///
/// When CDP is down, cold-starts Bot with `--remote-debugging-port` (Linger's
/// only send path). When CDP is already up, deep-link focuses the existing app.
/// Does not create a chat or send a message.
pub fn open_app_via_deep_link() -> Result<Value, String> {
    #[cfg(windows)]
    {
        let port = cdp_port();
        if !cdp_http_up(port) {
            let ok = ensure_cdp_up(/*force*/ true);
            return Ok(json!({
                "ok": ok,
                "url": OPEN_DEEP_LINK,
                "cdpUp": ok,
                "cdpPort": port,
                "note": if ok {
                    "Grok Bot cold-started with --remote-debugging-port; CDP is up."
                } else {
                    "Tried to cold-start Grok Bot with CDP but port is still down."
                },
            }));
        }
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let status = std::process::Command::new("cmd")
            .args(["/c", "start", "", OPEN_DEEP_LINK])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| format!("failed to open deep link: {e}"))?;
        if !status.success() {
            return Err(format!(
                "deep link launcher exited with {:?}",
                status.code()
            ));
        }
        Ok(json!({
            "ok": true,
            "url": OPEN_DEEP_LINK,
            "cdpUp": true,
            "cdpPort": port,
            "note": "Deep link focuses Grok Bot (CDP already up); it is not a send API.",
        }))
    }
    #[cfg(target_os = "macos")]
    {
        let port = cdp_port();
        if !cdp_http_up(port) {
            let ok = ensure_cdp_up(true);
            return Ok(json!({
                "ok": ok,
                "url": OPEN_DEEP_LINK,
                "cdpUp": ok,
                "cdpPort": port,
                "note": if ok {
                    "Grok Bot cold-started with --remote-debugging-port; CDP is up."
                } else {
                    "Tried to cold-start Grok Bot with CDP but port is still down."
                },
            }));
        }
        let status = std::process::Command::new("open")
            .arg(OPEN_DEEP_LINK)
            .status()
            .map_err(|e| format!("failed to open deep link: {e}"))?;
        if !status.success() {
            return Err(format!(
                "deep link launcher exited with {:?}",
                status.code()
            ));
        }
        Ok(json!({
            "ok": true,
            "url": OPEN_DEEP_LINK,
            "cdpUp": true,
            "cdpPort": port,
            "note": "Deep link focuses Grok Bot (CDP already up); it is not a send API.",
        }))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err("Grok Bot deep link open is only implemented on Windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_accounts_managed_grok_bot_execution() {
        use super::super::grok_bot_cdp::TEST_ACCOUNT_PORT;

        struct FixtureDir(PathBuf);
        impl Drop for FixtureDir {
            fn drop(&mut self) {
                TEST_ACCOUNT_PORT.set(None);
                TEST_ACCOUNT_DATA.set(None);
                TEST_DESKTOP_JOURNAL.set(false);
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let dir = FixtureDir(std::env::temp_dir().join(crate::store::gen_id("linger-bot-account-test-")));
        let persistence = dir.0.join("sand-client-persistence");
        fs::create_dir_all(&persistence).unwrap();
        let encoded_key = "mnwgszlooqww2zlumexgcy3dn52w45bnonwg65a";
        assert_eq!(b32_decode_key(encoded_key).as_deref(), Some("client-meta.account-slot"));
        let meta = persistence.join(format!("{encoded_key}.blob"));
        let set_slot = |slot| fs::write(&meta, json!({"value":format!("grok|user_fixture_{slot}")}).to_string()).unwrap();
        let set_control = |busy, wrong_switch| fs::write(dir.0.join("fixtures.json"),
            json!({"busy":busy,"wrongSwitch":wrong_switch}).to_string()).unwrap();
        set_slot("a");
        set_control(false, false);
        let script = dir.0.join("grok-bot.cjs");
        fs::write(&script, include_str!("../client_accounts/fixtures/grok-bot-account.cjs")).unwrap();
        let ws = std::env::var_os("LINGER_FIXTURE_WEBSOCKET").map(PathBuf::from).unwrap_or_else(|| {
            let common = PathBuf::from("/tmp/linger-mobile-probe/node_modules/ws");
            if common.is_dir() { common } else { "ws".into() }
        });
        let mut command = crate::platforms::acp_cli::node_fixture_command();
        command.arg(script).arg(&dir.0).arg(ws).arg(&meta)
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
        let mut child = crate::client_account_commands::AccountChild::spawn(&mut command).unwrap();
        let start = Instant::now();
        let port = loop {
            if let Some(port) = fs::read_to_string(dir.0.join("port")).ok().and_then(|port| port.parse::<u16>().ok()) {
                break port;
            }
            assert!(child.0.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(4),
                "Bot account fixture did not start");
            thread::sleep(Duration::from_millis(20));
        };
        TEST_ACCOUNT_PORT.set(Some(port));
        TEST_ACCOUNT_DATA.set(Some(dir.0.clone()));

        let store_dir = dir.0.join("store");
        let store = Store::load(store_dir.clone());
        let request = |store: &Store, body, desktop| crate::client_accounts::handle(store, body, desktop);
        let list = |store: &Store| request(store, json!({"action":"list","clientId":"grok-bot"}), false).unwrap();
        let register = || request(&store, json!({"action":"register","clientId":"grok-bot",
            "revision":list(&store)["revision"]}), true).unwrap();
        let select = |store: &Store, id: &Value, revision: &Value| request(store,
            json!({"action":"select","clientId":"grok-bot","id":id,"revision":revision}), false);

        let detect = || request(&store, json!({"action":"detectCurrent","clientId":"grok-bot",
            "revision":list(&store)["revision"]}), true).unwrap();
        assert_eq!(detect()["status"], "unavailable");
        fs::write(dir.0.join("fixtures.json"),
            json!({"busy":false,"wrongSwitch":false,"visibleAccountEmail":true}).to_string()).unwrap();
        let first = detect();
        assert_eq!(first["status"], "available");
        let added = request(&store, json!({"action":"registerCurrent","clientId":"grok-bot",
            "revision":first["revision"],"candidateId":first["candidateId"]}), true).unwrap();
        let a = added["currentId"].clone();
        assert!(!fs::read_to_string(dir.0.join("calls.jsonl")).unwrap_or_default().contains("toggle-account-menu"));
        set_control(false, false);
        set_slot("b");
        let b = register()["accounts"][1]["id"].clone();
        assert_eq!(select(&store, &a, &list(&store)["revision"]).unwrap()["activeId"], a);
        let old = bind_agent_session(&store, "", "agent-a", None).unwrap();
        store.op_append_message(&old, "assistant".into(), "saved A history".into(), false).unwrap();
        let before = list(&store);
        assert!(select(&store, &b, &json!(0)).is_err());
        assert_eq!(read_current_account_id().as_deref(), Some("grok|user_fixture_a"));
        set_control(true, false);
        assert!(select(&store, &b, &before["revision"]).unwrap_err().contains("回合"));
        set_control(false, true);
        assert!(select(&store, &b, &before["revision"]).unwrap_err().contains("读回"));
        assert_eq!(list(&store), before);
        assert_eq!(read_current_account_id().as_deref(), Some("grok|user_fixture_a"));
        set_control(false, false);
        assert_eq!(select(&store, &b, &before["revision"]).unwrap()["activeId"], b);
        assert!(bind_agent_session(&store, "", "agent-a", None).is_err());
        let new = bind_agent_session(&store, "", "agent-b", None).unwrap();
        drop(store);

        let reopened = Store::load(store_dir.clone());
        assert_eq!(list(&reopened)["activeId"], b);
        assert_eq!(managed::session_profile(&reopened, Client::GrokBot, &old).unwrap().unwrap().id, a);
        assert_eq!(managed::session_profile(&reopened, Client::GrokBot, &new).unwrap().unwrap().id, b);
        let wait = crate::wait::WaitState::default();
        let bridge = crate::autochat::LingerBridge::default();
        let reply = |id: &str, prompt: &str| crate::commands::resolve_phone_reply(&reopened, &wait, &bridge,
            id, prompt.into(), Vec::new());
        assert!(reply(&old, "must not send as B").unwrap_err().contains("绑定"));
        assert_eq!(reply(&new, "new account prompt").unwrap(), true);
        assert_eq!(select(&reopened, &a, &list(&reopened)["revision"]).unwrap()["activeId"], a);
        assert_eq!(reply(&old, "original account prompt").unwrap(), true);
        assert_eq!(reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old).unwrap()
            .messages.iter().map(|message| message.body.clone()).collect::<Vec<_>>()),
            ["saved A history", "original account prompt"]);
        let calls = fs::read_to_string(dir.0.join("calls.jsonl")).unwrap();
        let sends = calls.lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|call| call["kind"] == "send").collect::<Vec<_>>();
        assert_eq!(sends, [
            json!({"kind":"send","slot":"b","agentId":"agent-b","prompt":"new account prompt"}),
            json!({"kind":"send","slot":"a","agentId":"agent-a","prompt":"original account prompt"}),
        ]);

        TEST_DESKTOP_JOURNAL.set(true);
        fs::write(dir.0.join("fixtures.json"), r#"{"journal":"late"}"#).unwrap();
        let image = json!({"name":"fixture.png","mimeType":"image/png","data":"QUJD"});
        let send = |store: &Store, id: Option<&str>| {
            crate::commands::submit_desktop_reply(
                store, &wait, &bridge, &old, "same message".into(), vec![image.clone()], id, None, None,
            )
        };
        let error = send(&reopened, None).unwrap_err();
        let original = reopened.read(|data| {
            let row = data.sessions.sessions.iter().find(|row| row.id == old).unwrap();
            let pending = &row.extra[JOURNAL_PENDING];
            assert_eq!(pending["receipt"]["nonce"], "fixture-native-nonce");
            pending["id"].as_str().unwrap().to_owned()
        });
        assert_eq!(error, journal_unknown(&original));
        assert_eq!(send(&reopened, None).unwrap(), true);
        assert_eq!(send(&reopened, Some(&original)).unwrap_err(), journal_unknown(&original));
        let queued = reopened.read(|data| {
            let row = data.sessions.sessions.iter().find(|row| row.id == old).unwrap();
            let queue = row.extra[SEND_QUEUE].as_array().unwrap();
            assert_eq!(queue.len(), 1);
            assert_eq!(queue[0]["images"], json!([image]));
            assert_eq!(queue[0]["silent"], false);
            queue[0]["delivery_id"].as_str().unwrap().to_owned()
        });
        assert_ne!(queued, original);
        drop(reopened);
        // Keep the journal while replacing the renderer and restoring the host queue.
        fs::write(dir.0.join("fixtures.json"), r#"{"journal":"late","reloadDocument":1}"#).unwrap();
        send_gate().lock().unwrap().end_idle(&old);
        let reopened = Store::load(store_dir.clone());
        restore_journal_sends(&reopened, send_gate());
        assert_eq!(send(&reopened, Some(&original)).unwrap_err(), journal_unknown(&original));
        assert_eq!(delivery_status(&reopened, &old, &queued).unwrap()["queued"], true);
        reconcile_journal_sends(&reopened);
        assert_eq!(delivery_status(&reopened, &old, &original).unwrap()["deliveryUnknown"], true);
        fs::write(dir.0.join("fixtures.json"), r#"{"journal":"accepted"}"#).unwrap();
        reconcile_journal_sends(&reopened);
        assert_eq!(delivery_status(&reopened, &old, &original).unwrap()["accepted"], true);
        assert_eq!(delivery_status(&reopened, &old, &queued).unwrap()["accepted"], true);
        assert_eq!(send(&reopened, Some(&original)).unwrap(), true);
        assert_eq!(send(&reopened, Some(&queued)).unwrap(), true);
        let calls = fs::read_to_string(dir.0.join("calls.jsonl")).unwrap();
        let sends = calls.lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|call| call["kind"] == "send").collect::<Vec<_>>();
        assert_eq!(sends, [
            json!({"kind":"send","slot":"b","agentId":"agent-b","prompt":"new account prompt"}),
            json!({"kind":"send","slot":"a","agentId":"agent-a","prompt":"original account prompt"}),
            json!({"kind":"send","slot":"a","agentId":"agent-a","prompt":"same message","attachments":[{"name":"fixture.png","path":"/native/fixture.png"}]}),
            json!({"kind":"send","slot":"a","agentId":"agent-a","prompt":"same message","attachments":[{"name":"fixture.png","path":"/native/fixture.png"}]}),
        ]);

        let configure = |value: Value| fs::write(dir.0.join("fixtures.json"), value.to_string()).unwrap();
        let send_text = |store: &Store, id: &str| {
            crate::commands::submit_desktop_reply(
                store, &wait, &bridge, &old, id.into(), Vec::new(), Some(id), None, None,
            )
        };
        let native_calls = || {
            fs::read_to_string(dir.0.join("calls.jsonl")).unwrap().lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap()).collect::<Vec<_>>()
        };
        let assert_queued = |store: &Store| {
            assert_eq!(delivery_status(store, &old, "fallback-head").unwrap()["queued"], true);
            assert_eq!(delivery_status(store, &old, "fallback-next").unwrap()["queued"], true);
            store.read(|data| {
                let row = data.sessions.sessions.iter().find(|row| row.id == old).unwrap();
                assert!(!row.extra.contains_key(JOURNAL_PENDING));
                let order: Vec<_> = row.extra[SEND_QUEUE].as_array().unwrap().iter()
                    .map(|value| value["delivery_id"].as_str().unwrap()).collect();
                assert_eq!(order, ["fallback-head", "fallback-next"]);
            });
            assert!(!native_calls().iter().any(|call| call["route"] == "fallback"));
        };
        configure(json!({"journal":"late","receiptNonce":"fallback-root-nonce","busy":false}));
        assert_eq!(send_text(&reopened, "fallback-root").unwrap_err(), journal_unknown("fallback-root"));
        assert_eq!(send_text(&reopened, "fallback-head").unwrap(), true);
        assert_eq!(send_text(&reopened, "fallback-next").unwrap(), true);
        TEST_DESKTOP_JOURNAL.set(false);
        configure(json!({"journal":"accepted","hideAgent":true,"busy":false}));
        reconcile_journal_sends(&reopened);
        assert!(native_calls().iter().any(|call| call["kind"] == "agent-hidden"));
        assert_queued(&reopened);
        configure(json!({"journal":"accepted","disableSubmit":true,"busy":false}));
        for _ in 0..6 { reconcile_journal_sends(&reopened); }
        assert_queued(&reopened);
        assert_eq!(native_calls().iter().filter(|call| call["kind"] == "type-composer").count(), 1);
        let page = super::super::grok_bot_cdp::list_page_targets(port).unwrap().remove(0);
        let native_draft = || super::super::grok_bot_cdp::eval_ws(&page.ws_url, r#"(() => ({
            text: document.querySelector('.sand-prompt-field').innerText,
            files: Array.from(document.querySelector('input.sand-prompt-file-input[type=file]').files, f => f.name),
            selected: [...document.querySelectorAll('.sand-agent-item[data-agent-id]')]
                .find(row => row.getAttribute('aria-selected') === 'true').getAttribute('data-agent-id'),
        }))()"#).unwrap();
        let send_image = |store: &Store, id: &str| {
            crate::commands::submit_desktop_reply(
                store, &wait, &bridge, &old, id.into(), vec![image.clone()], Some(id), None, None,
            )
        };
        let composer_calls = || native_calls().iter().filter(|call| matches!(
            call["kind"].as_str(), Some("focus-agent" | "focus-composer" | "clear-composer" | "type-composer")
        )).count();
        let before_manual = composer_calls();
        configure(json!({"journal":"accepted","busy":false,"manualEdit":1,"manualDraft":"keep my draft",
            "manualFile":"keep.png","selectedAgent":"agent-other"}));
        for _ in 0..3 { reconcile_journal_sends(&reopened); }
        assert_eq!(native_draft(), json!({"text":"keep my draft","files":["keep.png"],"selected":"agent-other"}));
        assert_queued(&reopened);
        configure(json!({"journal":"accepted","busy":false,"manualEdit":2,"manualFile":"keep.png"}));
        for _ in 0..3 { reconcile_journal_sends(&reopened); }
        assert_eq!(native_draft(), json!({"text":"","files":["keep.png"],"selected":"agent-a"}));
        assert_eq!(composer_calls(), before_manual);
        assert_queued(&reopened);
        configure(json!({"journal":"accepted","busy":false,"manualEdit":3}));
        for _ in 0..3 { reconcile_journal_sends(&reopened); }
        let sends = native_calls().into_iter().filter(|call| call["route"] == "fallback")
            .map(|call| call["prompt"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(sends, ["fallback-head", "fallback-next"]);
        for id in ["fallback-head", "fallback-next"] {
            assert_eq!(delivery_status(&reopened, &old, id).unwrap()["accepted"], true);
        }

        for (index, edit) in ["replace", "remove"].into_iter().enumerate() {
            let original = format!("image-queue-root-{edit}");
            let intent = format!("queued-image-{edit}");
            TEST_DESKTOP_JOURNAL.set(true);
            configure(json!({"journal":"late","receiptNonce":format!("image-nonce-{edit}"),"busy":false}));
            assert_eq!(send_text(&reopened, &original).unwrap_err(), journal_unknown(&original));
            assert_eq!(send_image(&reopened, &intent).unwrap(), true);
            TEST_DESKTOP_JOURNAL.set(false);
            configure(json!({"journal":"accepted","editStagedFiles":edit,"busy":false}));
            for _ in 0..4 { reconcile_journal_sends(&reopened); }
            let calls = native_calls();
            assert!(calls.iter().any(|call| call["kind"]=="edit-staged-files" && call["edit"]==edit && call["draft"]==intent));
            assert!(!calls.iter().any(|call| call["kind"]=="send" && call["prompt"]==intent));
            assert_eq!(delivery_status(&reopened, &old, &intent).unwrap()["queued"], true);
            let files = if edit=="replace" { json!(["fixture.png"]) } else { json!([]) };
            assert_eq!(native_draft(), json!({"text":intent,"files":files,"selected":"agent-a"}));
            configure(json!({"journal":"accepted","busy":false,"manualEdit":10+index}));
            for _ in 0..3 { reconcile_journal_sends(&reopened); }
            let sends = native_calls().into_iter().filter(|call| call["kind"]=="send" && call["prompt"]==intent)
                .collect::<Vec<_>>();
            assert_eq!(sends.len(), 1);
            assert_eq!(sends[0]["files"], json!(["fixture.png"]));
            assert_eq!(delivery_status(&reopened, &old, &intent).unwrap()["accepted"], true);
        }

        TEST_DESKTOP_JOURNAL.set(true);
        configure(json!({"journal":"late","receiptNonce":"image-focus-nonce","busy":false}));
        assert_eq!(send_text(&reopened, "image-focus-root").unwrap_err(), journal_unknown("image-focus-root"));
        assert_eq!(send_image(&reopened, "queued-image-focus-change").unwrap(), true);
        TEST_DESKTOP_JOURNAL.set(false);
        configure(json!({"journal":"accepted","switchDuringAttachment":"keep the other draft","busy":false}));
        for _ in 0..4 { reconcile_journal_sends(&reopened); }
        let calls = native_calls();
        assert!(calls.iter().any(|call| call["kind"] == "switch-during-attachment"));
        assert!(!calls.iter().any(|call| call["kind"] == "type-foreign-composer" ||
            call["kind"] == "send" && call["prompt"] == "queued-image-focus-change"));
        let draft = native_draft();
        assert_eq!(draft["text"], "keep the other draft");
        assert_eq!(draft["selected"], "agent-other");
        assert_eq!(super::super::grok_bot_cdp::eval_ws(&page.ws_url,
            "document.activeElement === document.querySelector('.sand-prompt-field')").unwrap(), true);
        assert_eq!(delivery_status(&reopened, &old, "queued-image-focus-change").unwrap()["queued"], true);
        configure(json!({"journal":"accepted","busy":false,"manualEdit":20}));
        for _ in 0..3 { reconcile_journal_sends(&reopened); }
        assert_eq!(delivery_status(&reopened, &old, "queued-image-focus-change").unwrap()["accepted"], true);
        assert_eq!(native_calls().iter().filter(|call| call["kind"] == "send" &&
            call["prompt"] == "queued-image-focus-change").count(), 1);

        for (phase, flag) in [("attachments", "blurDuringAttachment"), ("text", "blurAfterTyping")] {
            let original = format!("focus-root-{phase}");
            let head = format!("image-head-{phase}");
            let next = format!("next-after-{phase}");
            TEST_DESKTOP_JOURNAL.set(true);
            configure(json!({"journal":"late","receiptNonce":original,"busy":false}));
            assert_eq!(send_text(&reopened, &original).unwrap_err(), journal_unknown(&original));
            assert_eq!(send_image(&reopened, &head).unwrap(), true);
            assert_eq!(send_text(&reopened, &next).unwrap(), true);
            TEST_DESKTOP_JOURNAL.set(false);
            let before = native_calls().len();
            let mut paused = json!({"journal":"accepted","busy":false});
            paused[flag] = json!(true);
            configure(paused);
            for _ in 0..4 { reconcile_journal_sends(&reopened); }
            let calls = native_calls();
            assert!(calls[before..].iter().any(|call| call["kind"] == "blur-composer" && call["phase"] == phase));
            assert!(!calls[before..].iter().any(|call| call["kind"] == "send"));
            assert_eq!(delivery_status(&reopened, &old, &head).unwrap()["queued"], true);
            assert_eq!(delivery_status(&reopened, &old, &next).unwrap()["queued"], true);
            let expected_body = if phase == "text" { head.as_str() } else { "" };
            assert_eq!(native_draft(), json!({"text":expected_body,"files":["fixture.png"],"selected":"agent-a"}));

            configure(json!({"journal":"accepted","busy":false}));
            super::super::grok_bot_cdp::eval_ws(&page.ws_url, "document.querySelector('.sand-prompt-field').focus()").unwrap();
            for _ in 0..4 { reconcile_journal_sends(&reopened); }
            let calls = native_calls();
            assert_eq!(calls[before..].iter().filter(|call| call["kind"] == "stage-attachments").count(), 1);
            let sends: Vec<_> = calls[before..].iter().filter(|call| call["kind"] == "send").collect();
            assert_eq!(sends.len(), 2);
            assert_eq!(sends[0]["prompt"], head);
            assert_eq!(sends[0]["files"], json!(["fixture.png"]));
            assert_eq!(sends[1]["prompt"], next);
            assert_eq!(delivery_status(&reopened, &old, &head).unwrap()["accepted"], true);
            assert_eq!(delivery_status(&reopened, &old, &next).unwrap()["accepted"], true);
        }

        TEST_DESKTOP_JOURNAL.set(true);
        configure(json!({"journal":"late","receiptNonce":"cancel-root-nonce",
            "nativeTurn":{"id":"cancel-root-native","sessionId":"","nonce":"cancel-root-nonce"}}));
        assert_eq!(send_text(&reopened, "cancel-root").unwrap_err(), journal_unknown("cancel-root"));
        assert_eq!(send_text(&reopened, "cancelled-queued").unwrap(), true);
        assert_eq!(delivery_status(&reopened, &old, "cancelled-queued").unwrap()["queued"], true);
        assert_eq!(stop_with_store(&reopened, &wait, &old).unwrap()["ok"], true);
        drop(reopened);
        let reopened = Store::load(store_dir.clone());
        restore_journal_sends(&reopened, send_gate());
        assert_eq!(delivery_status(&reopened, &old, "cancel-root").unwrap()["deliveryUnknown"], true);
        let cancelled = delivery_status(&reopened, &old, "cancelled-queued").unwrap();
        assert_eq!(cancelled["deliveryCancelled"], true);
        assert_ne!(cancelled["deliveryUnknown"], true);
        assert_eq!(cancelled_delivery(&reopened, &old, "cancelled-queued"), Some(cancelled.clone()));
        assert_eq!(send_text(&reopened, "cancelled-queued").unwrap(), cancelled);
        let calls = native_calls();
        assert_eq!(calls.iter().filter(|call| call["kind"] == "interrupt").count(), 1);
        assert!(!calls.iter().any(|call| call["prompt"] == "cancelled-queued"));

        configure(json!({"journal":"unsupported","busy":false,"switchBeforeTyping":"keep this manual draft","manualEdit":22}));
        let before = native_calls().len();
        assert!(send_text(&reopened, "first-fallback-text-focus-change").unwrap_err().contains("agent-changed"));
        assert_eq!(delivery_status(&reopened, &old, "first-fallback-text-focus-change").unwrap()["deliveryRejected"], true);
        let calls = native_calls();
        assert!(calls[before..].iter().any(|call| call["kind"] == "switch-before-typing"));
        assert!(!calls[before..].iter().any(|call| matches!(call["kind"].as_str(), Some("send" | "type-foreign-composer"))));
        let retained= native_draft();
        assert_eq!(retained["text"], "keep this manual draft");
        assert_eq!(retained["selected"], "agent-other");
        assert_eq!(super::super::grok_bot_cdp::eval_ws(&page.ws_url,
            "document.activeElement === document.querySelector('.sand-prompt-field')").unwrap(), true);

        configure(json!({"journal":"unsupported","busy":false,"driftBeforeFallbackClick":"agent-other","manualEdit":23}));
        assert!(send_text(&reopened, "first-fallback-drift").unwrap_err().contains("agent-changed"));
        assert_eq!(delivery_status(&reopened, &old, "first-fallback-drift").unwrap()["deliveryRejected"], true);
        assert!(!native_calls().iter().any(|call| call["prompt"] == "first-fallback-drift"));

        configure(json!({"journal":"unsupported","disableSubmit":true,"busy":false,"manualEdit":24}));
        assert!(send_text(&reopened, "first-fallback-rejected").unwrap_err().contains("submit-disabled"));
        assert_eq!(delivery_status(&reopened, &old, "first-fallback-rejected").unwrap()["deliveryRejected"], true);
        assert!(submit_with_delivery(&reopened, &old, "changed body".into(), vec![], Some("first-fallback-rejected"))
            .unwrap_err().contains("另一条消息"));
        configure(json!({"journal":"unsupported","busy":false}));
        assert_eq!(send_text(&reopened, "first-fallback-rejected").unwrap(), true);
        assert_eq!(delivery_status(&reopened, &old, "first-fallback-rejected").unwrap()["accepted"], true);
        assert_eq!(send_text(&reopened, "first-fallback-rejected").unwrap(), true);
        assert_eq!(native_calls().iter().filter(|call| call["prompt"] == "first-fallback-rejected").count(), 1);

        for (index, source) in ["picker", "preview"].into_iter().enumerate() {
            let intent = format!("first-fallback-text-late-{source}");
            configure(json!({"journal":"unsupported","busy":false,
                "addBeforeFallbackClick":source,"manualEdit":25+index}));
            assert!(send_text(&reopened, &intent).unwrap_err().contains("draft-changed"));
            assert_eq!(delivery_status(&reopened, &old, &intent).unwrap()["deliveryRejected"], true);
            let calls = native_calls();
            assert!(calls.iter().any(|call| call["kind"] == "add-before-fallback-click" &&
                call["draft"] == intent && call["source"] == source));
            assert!(!calls.iter().any(|call| call["kind"] == "send" && call["prompt"] == intent));
            let files = if source == "picker" { json!(["late.png"]) } else { json!([]) };
            assert_eq!(native_draft(), json!({"text":intent,"files":files,"selected":"agent-a"}));
            if source == "preview" {
                let previews = super::super::grok_bot_cdp::eval_ws(&page.ws_url, r#"Array.from(
                    document.querySelector('form.sand-prompt-form').querySelectorAll('[data-testid="attachment-preview"]'),
                    node => node.getAttribute('data-attachment-id'))"#).unwrap();
                assert_eq!(previews, json!(["late.png"]));
            }
        }

        for (index, edit) in ["replace", "remove"].into_iter().enumerate() {
            let intent = format!("first-fallback-image-{edit}");
            configure(json!({"journal":"unsupported","busy":false,"editStagedFiles":edit,"manualEdit":30+index}));
            assert!(send_image(&reopened, &intent).unwrap_err().contains("draft-changed"));
            assert_eq!(delivery_status(&reopened, &old, &intent).unwrap()["deliveryRejected"], true);
            let calls = native_calls();
            assert!(calls.iter().any(|call| call["kind"] == "edit-staged-files" && call["draft"] == intent));
            assert!(!calls.iter().any(|call| call["kind"] == "send" && call["prompt"] == intent));
            let files = if edit == "replace" { json!(["fixture.png"]) } else { json!([]) };
            assert_eq!(native_draft(), json!({"text":intent,"files":files,"selected":"agent-a"}));
        }
        configure(json!({"journal":"unsupported","busy":false,"manualEdit":32}));
        for _ in 0..2 {
            assert_eq!(send_image(&reopened, "first-fallback-image-confirmed").unwrap(), true);
        }
        let calls = native_calls();
        let sent: Vec<_> = calls.iter().filter(|call| call["kind"] == "send" &&
            call["prompt"] == "first-fallback-image-confirmed").collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["files"], json!(["fixture.png"]));

        TEST_DESKTOP_JOURNAL.set(true);
        let root = "journal-before-submit-root";
        let head = "journal-before-submit-head";
        let next = "journal-before-submit-next";
        configure(json!({"journal":"late","receiptNonce":"before-submit-root-nonce","busy":false}));
        assert_eq!(send_text(&reopened, root).unwrap_err(), journal_unknown(root));
        assert_eq!(send_image(&reopened, head).unwrap(), true);
        assert_eq!(send_text(&reopened, next).unwrap(), true);
        configure(json!({"journal":"accepted","pauseJournalBeforeSubmit":head,"busy":false}));
        reconcile_journal_sends(&reopened);
        let pending = reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
            .unwrap().extra[JOURNAL_PENDING].clone());
        assert_eq!(pending["id"], head);
        assert_eq!(pending["from_queue"], true);
        assert_eq!(pending["receipt"]["nonce"], Value::Null);
        assert!(native_calls().iter().any(|call| call["kind"] == "journal-evaluation-paused"
            && call["token"] == pending["receipt"]["token"]));
        let head_and_next = || native_calls().into_iter().filter(|call| call["kind"] == "send"
            && (call["prompt"] == head || call["prompt"] == next)).collect::<Vec<_>>();
        assert!(head_and_next().is_empty());

        drop(reopened);
        send_gate().lock().unwrap().end_idle(&old);
        let reopened = Store::load(store_dir.clone());
        restore_journal_sends(&reopened, send_gate());
        let proof = delivery_status(&reopened, &old, head).unwrap();
        assert_eq!(proof["confirmedUnsent"], true);
        assert_eq!(proof["requestId"], head);
        assert_eq!(delivery_status(&reopened, &old, next).unwrap()["queued"], true);
        assert!(native_calls().iter().any(|call| call["kind"] == "late-journal-evaluation-blocked"));
        reconcile_journal_sends(&reopened);
        assert!(head_and_next().is_empty());

        drop(reopened);
        send_gate().lock().unwrap().end_idle(&old);
        let reopened = Store::load(store_dir.clone());
        restore_journal_sends(&reopened, send_gate());
        assert_eq!(delivery_status(&reopened, &old, head).unwrap(), proof);
        assert!(send_text(&reopened, head).unwrap_err().contains("另一条消息"));
        assert!(head_and_next().is_empty());
        configure(json!({"journal":"accepted","busy":false,"reloadDocument":2}));
        assert_eq!(send_image(&reopened, head).unwrap(), true);
        for intent in [head, next] {
            assert_eq!(delivery_status(&reopened, &old, intent).unwrap()["accepted"], true);
        }
        assert_eq!(send_image(&reopened, head).unwrap(), true);
        assert_eq!(send_text(&reopened, next).unwrap(), true);
        let calls = head_and_next();
        assert_eq!(calls.iter().map(|call| call["prompt"].as_str().unwrap()).collect::<Vec<_>>(), [head, next]);
        assert_eq!(calls[0]["attachments"], json!([{"name":"fixture.png","path":"/native/fixture.png"}]));
        eprintln!("Grok journal pre-submit recovery: zero native sends during readback and one per message after ordered retry");

        let mut reopened = reopened;
        for route in ["journal", "journal-reconnect", "fallback"] {
            let head = format!("{route}-interrupted-head");
            let next = format!("{route}-interrupted-next");
            let journal = route != "fallback";
            let before = native_calls().len();
            let sends = || native_calls().into_iter().skip(before).filter(|call| call["kind"] == "send").collect::<Vec<_>>();
            // The preceding turn owns the gate until these two durable items are queued.
            send_gate().lock().unwrap().busy.insert(old.clone());
            assert_eq!(send_image(&reopened, &head).unwrap(), true);
            assert_eq!(send_text(&reopened, &next).unwrap(), true);
            if journal {
                configure(json!({"journal":"accepted","pauseJournalBeforeSubmit":head,"holdDelayedSend":true,
                    "failRevocations":if route == "journal-reconnect" { 2 } else { 1 },
                    "nativeTurn":{"id":format!("running-{route}"),"sessionId":""}}));
            } else {
                configure(json!({"journal":"unsupported","pauseFallbackBeforeClick":head}));
            }
            assert!(drain_send_queue_for_generation(&reopened, &old, None));
            let original = reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
                .unwrap().extra[JOURNAL_PENDING].clone());
            assert_eq!(original["id"], head);
            assert_eq!(original["from_queue"], true);
            assert_eq!(original["fallback"], !journal);
            assert!(original["confirmed_unsent"].is_null());
            let phase = if journal { "journal-evaluation-paused" } else { "fallback-evaluation-paused" };
            assert!(native_calls().iter().skip(before).any(|call| call["kind"] == phase
                && call["token"] == original["receipt"]["token"]));
            assert!(sends().is_empty());

            drop(reopened);
            send_gate().lock().unwrap().end_idle(&old);
            reopened = Store::load(store_dir.clone());
            restore_journal_sends(&reopened, send_gate());
            if journal {
                // Stop before checking status, then let the old page request run.
                let stop = stop_with_store(&reopened, &wait, &old);
                if route == "journal-reconnect" {
                    assert!(stop.unwrap_err().starts_with(STOP_UNKNOWN));
                    assert!(native_calls().iter().skip(before).all(|call| call["kind"] != "interrupt"));
                    assert_eq!(reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
                        .unwrap().extra[JOURNAL_PENDING]["stop"].clone()), "requested");
                    assert_eq!(delivery_status(&reopened, &old, &next).unwrap()["queued"], true);
                    assert_eq!(send_image(&reopened, &head).unwrap_err(), journal_unknown(&head));
                    drop(reopened);
                    send_gate().lock().unwrap().end_idle(&old);
                    reopened = Store::load(store_dir.clone());
                    restore_journal_sends(&reopened, send_gate());
                    reconcile_pending_stops(&reopened, &wait);
                } else {
                    assert_eq!(stop.unwrap()["ok"], true);
                }
                let calls = native_calls();
                let interrupts: Vec<_> = calls.iter().skip(before).enumerate().filter(|(_, call)| call["kind"] == "interrupt").collect();
                assert_eq!(interrupts.len(), 1);
                assert_eq!(calls.iter().skip(before).take(interrupts[0].0).filter(|call| call["kind"] == "revoke-disconnected").count(),
                    if route == "journal-reconnect" { 2 } else { 1 });
                assert!(!native_calls().iter().skip(before).any(|call| call["kind"] == "late-journal-evaluation-blocked"));
                configure(json!({"journal":"accepted","releaseDelayedSend":true}));
                assert_eq!(super::super::grok_bot_cdp::eval_ws(&page.ws_url, "true").unwrap(), true);
                assert!(native_calls().iter().skip(before).any(|call| call["kind"] == "late-journal-evaluation-blocked"));
                assert!(sends().is_empty());
                drop(reopened);
                reopened = Store::load(store_dir.clone());
                restore_journal_sends(&reopened, send_gate());
                for intent in [&head, &next] {
                    assert_eq!(delivery_status(&reopened, &old, intent).unwrap()["deliveryCancelled"], true);
                }
                assert_eq!(send_image(&reopened, &head).unwrap()["deliveryCancelled"], true);
                assert!(sends().is_empty());
                eprintln!("Grok {route} stop survives a transient revocation failure and blocks the delayed submission");
            } else {
                assert_eq!(delivery_status(&reopened, &old, &head).unwrap()["confirmedUnsent"], true);
                assert_eq!(delivery_status(&reopened, &old, &next).unwrap()["queued"], true);
                assert!(native_calls().iter().skip(before).any(|call| call["kind"] == "late-fallback-evaluation-blocked"));
                assert_eq!(native_draft()["files"], json!(["fixture.png"]));
                reconcile_journal_sends(&reopened);
                assert!(sends().is_empty());
                configure(json!({"journal":"unsupported"}));
                assert_eq!(send_image(&reopened, &head).unwrap(), true);
                for intent in [&head, &next] {
                    assert_eq!(delivery_status(&reopened, &old, intent).unwrap()["accepted"], true);
                }
                assert_eq!(send_image(&reopened, &head).unwrap(), true);
                assert_eq!(send_text(&reopened, &next).unwrap(), true);
                let calls = sends();
                assert_eq!(calls.iter().map(|call| call["prompt"].as_str().unwrap()).collect::<Vec<_>>(),
                    [head.as_str(), next.as_str()]);
                assert!(calls.iter().all(|call| call["route"] == "fallback"));
                assert_eq!(calls[0]["files"], json!(["fixture.png"]));
                eprintln!("Grok DOM pre-click recovery: zero submissions during readback, then one per queued item in order");
            }
        }

        for route in ["phone", "desktop"] {
            let id = format!("{route}-silent-attachment-stop");
            let before = native_calls().len();
            let other_window = "grokbot-another-window";
            if route == "desktop" {
                send_gate().lock().unwrap().desktop = Some(other_window.into());
            }
            configure(json!({"journal":"accepted","pauseSilentAttachment":id,"selectedAgent":"agent-other","busy":false}));
            let result = if route == "phone" {
                crate::commands::resolve_phone_reply_with_delivery(&reopened, &wait, &bridge,
                    &old, id.clone(), vec![image.clone()], Some(&id))
            } else {
                send_image(&reopened, &id)
            };
            assert_eq!(result.unwrap_err(), journal_unknown(&id));
            let send = reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
                .unwrap().extra[JOURNAL_PENDING].clone());
            assert_eq!(send["id"], id);
            assert_eq!(send["silent"], true);
            assert!(native_calls().iter().skip(before).any(|call| call["kind"] == "silent-attachment-suspended"
                && call["token"] == send["receipt"]["token"]));
            drop(reopened);
            send_gate().lock().unwrap().end_idle(&old);
            reopened = Store::load(store_dir.clone());
            restore_journal_sends(&reopened, send_gate());
            assert_eq!(stop_with_store(&reopened, &wait, &old).unwrap()["ok"], true);
            configure(json!({"journal":"accepted","releaseSuspendedSend":true,"selectedAgent":"agent-other"}));
            assert_eq!(super::super::grok_bot_cdp::eval_ws(&page.ws_url, "true").unwrap(), true);
            let calls = native_calls();
            let segment = &calls[before..];
            assert!(!segment.iter().any(|call| matches!(call["kind"].as_str(), Some("send" | "focus-agent"))));
            assert!(segment.iter().any(|call| call["kind"] == "silent-attachment-released"
                && call["result"]["reason"] == "journal-token-revoked"));
            assert_eq!(native_draft()["selected"], "agent-other");
            assert_eq!(delivery_status(&reopened, &old, &id).unwrap()["deliveryCancelled"], true);
            send_gate().lock().unwrap().end_idle(other_window);
            eprintln!("Grok {route} silent stop revokes the staged image before native submit without changing focus");
        }

        let retry = "journal-stop-before-resend";
        let nonce = "fixture-failed-before-stopping";
        let before = native_calls().len();
        configure(json!({"journal":"retryable","receiptNonce":nonce,"pauseJournalRetry":retry,"busy":false}));
        assert_eq!(send_text(&reopened, retry).unwrap_err(), journal_unknown(retry));
        assert!(native_calls().iter().skip(before).any(|call| call["kind"] == "journal-retry-suspended"));
        drop(reopened);
        send_gate().lock().unwrap().end_idle(&old);
        reopened = Store::load(store_dir.clone());
        restore_journal_sends(&reopened, send_gate());
        assert_eq!(stop_with_store(&reopened, &wait, &old).unwrap()["ok"], true);
        configure(json!({"journal":"retryable","releaseSuspendedSend":true}));
        assert_eq!(super::super::grok_bot_cdp::eval_ws(&page.ws_url, "true").unwrap(), true);
        let calls = native_calls();
        let segment = &calls[before..];
        assert_eq!(segment.iter().filter(|call| call["kind"] == "send" && call["prompt"] == retry).count(), 1);
        assert!(!segment.iter().any(|call| call["kind"] == "resend"));
        assert!(segment.iter().any(|call| call["kind"] == "journal-retry-released"
            && call["result"]["error"] == "journal-submission-revoked" && call["result"]["nonce"] == nonce));
        let settled = reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
            .unwrap().extra[JOURNAL_RECEIPTS][retry].clone());
        assert_eq!(settled["receipt"]["nonce"], nonce);
        assert_eq!(settled["accepted"], false);
        assert_eq!(settled["cancelled_before_submit"], false);
        eprintln!("Grok stop blocks journal resend and retains the first native nonce");

        let identityless = "stop-first-without-turn-identity";
        let before = native_calls().len();
        configure(json!({"journal":"accepted","pauseJournalBeforeSubmit":identityless,"holdDelayedSend":true,
            "nativeTurn":{"id":"first-stop-a","sessionId":""},"hideStopIdentity":true,
            "replaceBeforeStop":{"id":"first-stop-b","sessionId":""}}));
        assert_eq!(send_text(&reopened, identityless).unwrap_err(), journal_unknown(identityless));
        assert!(stop_with_store(&reopened, &wait, &old).unwrap_err().starts_with(STOP_UNKNOWN));
        let pending = reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
            .unwrap().extra[JOURNAL_PENDING].clone());
        assert_eq!(pending["stop"], "revoked");
        assert_eq!(pending["stop_attempt"]["target"]["running"], true);
        assert!(pending["stop_attempt"]["target"]["turn"].is_null());
        assert_eq!(pending["stop_attempt"]["interrupted"], false);
        configure(json!({"journal":"accepted","releaseDelayedSend":true,"busy":false}));
        assert_eq!(super::super::grok_bot_cdp::eval_ws(&page.ws_url, "true").unwrap(), true);
        reconcile_pending_stops(&reopened, &wait);
        assert_eq!(delivery_status(&reopened, &old, identityless).unwrap()["deliveryCancelled"], true);
        let calls = native_calls();
        let segment = &calls[before..];
        assert!(segment.iter().any(|call| call["kind"]=="stop-captured" && call["turnId"]=="first-stop-a"));
        assert!(segment.iter().any(|call| call["kind"]=="stop-rechecked" && call["turnId"]=="first-stop-b"));
        assert!(!segment.iter().any(|call| matches!(call["kind"].as_str(), Some("interrupt" | "send"))));
        eprintln!("Grok first stop declines an unidentified replacement while the agent stays busy");

        let disconnected = "stop-capture-disconnect";
        let nonce = "stop-capture-original-nonce";
        let native = json!({"id":"stop-capture-original-turn","sessionId":"","nonce":nonce});
        let before = native_calls().len();
        configure(json!({"journal":"late","receiptNonce":nonce,"nativeTurn":native,"failStopCapture":true}));
        assert_eq!(send_text(&reopened, disconnected).unwrap_err(), journal_unknown(disconnected));
        let requested_wait = crate::wait::WaitState::default();
        requested_wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({
            "requestId":"stop-capture-original-wait","sessionId":old,"message":"original turn waiting",
        })), None, None);
        assert!(stop_with_store(&reopened, &requested_wait, &old).unwrap_err().starts_with(STOP_UNKNOWN));
        let pending = reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
            .unwrap().extra[JOURNAL_PENDING].clone());
        assert_eq!(pending["id"], disconnected);
        assert_eq!(pending["stop"], "requested");
        assert!(pending["stop_attempt"]["target"].is_null());
        assert_eq!(pending["stop_attempt"]["scope"]["requests"], json!(["stop-capture-original-wait"]));
        drop(reopened);
        send_gate().lock().unwrap().end_idle(&old);
        reopened = Store::load(store_dir.clone());
        restore_journal_sends(&reopened, send_gate());
        configure(json!({"journal":"accepted","nativeTurn":native,"hideStopTurnId":true}));
        reconcile_pending_stops(&reopened, &requested_wait);
        assert!(requested_wait.pending_request_ids(&old).is_empty());
        assert_eq!(delivery_status(&reopened, &old, disconnected).unwrap()["accepted"], true);
        let calls = native_calls();
        let segment = &calls[before..];
        assert_eq!(segment.iter().filter(|call| call["kind"]=="stop-capture-disconnected").count(), 1);
        let interrupted_turns: Vec<_> = segment.iter().filter(|call| call["kind"]=="interrupt")
            .map(|call| call["turnId"].as_str().unwrap()).collect();
        assert_eq!(interrupted_turns, ["stop-capture-original-turn"]);
        assert_eq!(segment.iter().filter(|call| call["kind"]=="send").count(), 1);
        eprintln!("Grok resumes a saved stop after the first capture disconnects and stops the original nonce once");

        let head = "stop-replaced-before-first-capture";
        let next = "queued-after-replacement";
        let nonce = "first-capture-original-nonce";
        let replacement = json!({"id":"first-capture-b","sessionId":"","nonce":"first-capture-replacement-nonce"});
        let before = native_calls().len();
        configure(json!({"journal":"late","receiptNonce":nonce,
            "nativeTurn":{"id":"first-capture-a","sessionId":"","nonce":nonce}}));
        assert_eq!(send_text(&reopened, head).unwrap_err(), journal_unknown(head));
        assert_eq!(send_text(&reopened, next).unwrap(), true);
        let replacement_wait = crate::wait::WaitState::default();
        replacement_wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({
            "requestId":"first-capture-b-wait","sessionId":old,"message":"replacement turn waiting",
        })), None, None);
        configure(json!({"journal":"accepted","replaceBeforeStopCapture":replacement}));
        assert!(stop_with_store(&reopened, &replacement_wait, &old).unwrap_err().contains("原回合已结束"));
        assert_eq!(delivery_status(&reopened, &old, head).unwrap()["accepted"], true);
        assert_eq!(delivery_status(&reopened, &old, next).unwrap()["queued"], true);
        assert_eq!(replacement_wait.pending_request_ids(&old), ["first-capture-b-wait"]);
        let calls = native_calls();
        assert!(calls[before..].iter().any(|call| call["kind"]=="stop-captured" && call["turnId"]=="first-capture-b"));
        assert!(calls[before..].iter().all(|call| call["kind"]!="interrupt"));
        configure(json!({"journal":"accepted","nativeTurn":replacement}));
        for _ in 0..3 { reconcile_journal_sends(&reopened); }
        assert_eq!(delivery_status(&reopened, &old, next).unwrap()["queued"], true);
        configure(json!({"journal":"accepted","busy":false}));
        for _ in 0..3 { reconcile_journal_sends(&reopened); }
        assert_eq!(delivery_status(&reopened, &old, next).unwrap()["accepted"], true);
        eprintln!("Grok keeps the replacement run, wait and queue when the first capture disagrees with the delivery nonce");

        let head = "stop-capture-disconnect-after-reload";
        let nonce = "stop-reloaded-original-nonce";
        let native = json!({"id":"stop-reloaded-original-turn","sessionId":"","nonce":nonce});
        let before = native_calls().len();
        configure(json!({"journal":"late","receiptNonce":nonce,"nativeTurn":native,"failStopCapture":true}));
        assert_eq!(send_text(&reopened, head).unwrap_err(), journal_unknown(head));
        let requested_wait = crate::wait::WaitState::default();
        requested_wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({
            "requestId":"reloaded-original-wait","sessionId":old,"message":"original turn waiting",
        })), None, None);
        assert!(stop_with_store(&reopened, &requested_wait, &old).unwrap_err().starts_with(STOP_UNKNOWN));
        configure(json!({"journal":"accepted","reloadDocument":5,"nativeTurn":native,"failStopCapture":true}));
        reconcile_pending_stops(&reopened, &requested_wait);
        let pending = reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
            .unwrap().extra[JOURNAL_PENDING].clone());
        assert_eq!(pending["id"], head);
        assert_eq!(pending["accepted"], true);
        assert_eq!(pending["stop"], "requested");
        assert_eq!(pending["stop_attempt"]["scope"]["requests"], json!(["reloaded-original-wait"]));
        assert_eq!(requested_wait.pending_request_ids(&old), ["reloaded-original-wait"]);
        drop(reopened);
        send_gate().lock().unwrap().end_idle(&old);
        reopened = Store::load(store_dir.clone());
        restore_journal_sends(&reopened, send_gate());
        configure(json!({"journal":"accepted","reloadDocument":5,"nativeTurn":native}));
        reconcile_pending_stops(&reopened, &requested_wait);
        assert!(requested_wait.pending_request_ids(&old).is_empty());
        assert_eq!(delivery_status(&reopened, &old, head).unwrap()["accepted"], true);
        let calls = native_calls();
        let segment = &calls[before..];
        assert_eq!(segment.iter().filter(|call| call["kind"]=="stop-capture-disconnected").count(), 2);
        let interrupted_turns: Vec<_> = segment.iter().filter(|call| call["kind"]=="interrupt")
            .map(|call| call["turnId"].as_str().unwrap()).collect();
        assert_eq!(interrupted_turns, ["stop-reloaded-original-turn"]);
        assert_eq!(segment.iter().filter(|call| call["kind"]=="send").count(), 1);
        eprintln!("Grok keeps a pending stop after a reload proves acceptance but its turn read disconnects");

        let interrupted = "stop-ack-lost";
        let before = native_calls().len();
        configure(json!({"journal":"late","receiptNonce":"first-stop-nonce",
            "nativeTurn":{"id":"stop-original-turn","sessionId":"","nonce":"first-stop-nonce"},"loseInterruptAck":true}));
        assert_eq!(send_text(&reopened, interrupted).unwrap_err(), journal_unknown(interrupted));
        assert!(stop_with_store(&reopened, &wait, &old).unwrap_err().starts_with(STOP_UNKNOWN));
        let attempt = reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
            .unwrap().extra[JOURNAL_PENDING]["stop_attempt"].clone());
        assert_eq!(attempt["target"]["turn"], "stop-original-turn");
        assert_eq!(attempt["interrupted"], true);
        drop(reopened);
        send_gate().lock().unwrap().end_idle(&old);
        reopened = Store::load(store_dir.clone());
        restore_journal_sends(&reopened, send_gate());
        let replacement_wait = crate::wait::WaitState::default();
        replacement_wait.enqueue(crate::wait::WaitRequest {
            execution_report: None, decision: None, request_id: "replacement-wait".into(),
            session_id: old.clone(), composer_id: Some(old.clone()), message: "replacement turn".into(),
            prompt: "replacement turn".into(), title: None, followups: vec![], images: vec![],
            deadline_ms: 0, progress_total_ms: 0, mcp_client: None, grok_session_id: None, tool_call_id: None,
        }, None, None);
        configure(json!({"journal":"accepted","busy":true}));
        reconcile_pending_stops(&reopened, &replacement_wait);
        assert_eq!(delivery_status(&reopened, &old, interrupted).unwrap()["deliveryUnknown"], true);
        configure(json!({"journal":"accepted","nativeTurn":{"id":"stop-replacement-turn","sessionId":""}}));
        reconcile_pending_stops(&reopened, &replacement_wait);
        assert_eq!(delivery_status(&reopened, &old, interrupted).unwrap()["accepted"], true);
        assert_eq!(replacement_wait.pending_request_ids(&old), ["replacement-wait"]);
        let calls = native_calls();
        let interrupted_turns: Vec<_> = calls[before..].iter().filter(|call| call["kind"] == "interrupt")
            .map(|call| call["turnId"].as_str().unwrap()).collect();
        assert_eq!(interrupted_turns, ["stop-original-turn"]);
        eprintln!("Grok stop ACK loss never interrupts the replacement turn or clears its wait");

        for (revision, scoped) in [(3, true), (4, false)] {
            let head = format!("reload-journal-head-{revision}");
            let next = format!("reload-journal-next-{revision}");
            let nonce = format!("reload-journal-nonce-{revision}");
            let before = native_calls().len();
            configure(json!({"journal":"late","receiptNonce":nonce,"busy":true}));
            assert_eq!(send_text(&reopened, &head).unwrap_err(), journal_unknown(&head));
            assert_eq!(send_text(&reopened, &next).unwrap(), true);
            let receipt = reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
                .unwrap().extra[JOURNAL_PENDING]["receipt"].clone());
            assert_eq!(receipt["nonce"], nonce);
            assert_eq!(receipt["renderer"]["frame"], "fixture-frame");
            let turn = scoped.then(|| json!({"id":format!("reload-turn-{revision}"),"sessionId":"","nonce":nonce}));
            configure(json!({"journal":"accepted","reloadDocument":revision,"nativeTurn":turn,"busy":true}));
            let stop = stop_with_store(&reopened, &wait, &old);
            let subsequent = if scoped {
                assert_eq!(stop.unwrap()["ok"], true);
                assert_eq!(delivery_status(&reopened, &old, &next).unwrap()["deliveryCancelled"], true);
                let fresh = format!("fresh-send-after-reloaded-stop-{revision}");
                assert_eq!(send_text(&reopened, &fresh).unwrap(), true);
                fresh
            } else {
                assert!(stop.unwrap_err().contains("原投递已受理"));
                assert_eq!(delivery_status(&reopened, &old, &next).unwrap()["queued"], true);
                configure(json!({"journal":"accepted","busy":false}));
                for _ in 0..3 { reconcile_journal_sends(&reopened); }
                next
            };
            assert_eq!(delivery_status(&reopened, &old, &head).unwrap()["accepted"], true);
            assert_eq!(delivery_status(&reopened, &old, &subsequent).unwrap()["accepted"], true);
            let calls = native_calls();
            let segment = &calls[before..];
            assert_eq!(segment.iter().filter(|call| call["kind"] == "interrupt").count(), usize::from(scoped));
            let sent: Vec<_> = segment.iter().filter(|call| call["kind"] == "send")
                .map(|call| call["prompt"].as_str().unwrap()).collect();
            assert_eq!(sent, [head.as_str(), subsequent.as_str()]);
        }
        eprintln!("Grok reload settles the original nonce and releases the queue without resending the accepted message");

        configure(json!({"journal":"unsupported","loseFallbackAck":true,"busy":false}));
        let original = "first-fallback-lost-ack";
        assert_eq!(send_text(&reopened, original).unwrap_err(), journal_unknown(original));
        let attempt = reopened.read(|data| data.sessions.sessions.iter().find(|row| row.id == old)
            .unwrap().extra[JOURNAL_PENDING].clone());
        assert_eq!(attempt["id"], original);
        assert_eq!(attempt["receipt"]["agent"], "agent-a");
        assert_eq!(attempt["receipt"]["account"], "grok|user_fixture_a");
        assert_eq!(attempt["from_queue"], false);
        assert_eq!(send_text(&reopened, original).unwrap_err(), journal_unknown(original));
        let store_dir = reopened.dir().to_owned();
        drop(reopened);
        send_gate().lock().unwrap().end_idle(&old);
        let reopened = Store::load(store_dir);
        restore_journal_sends(&reopened, send_gate());
        assert_eq!(delivery_status(&reopened, &old, original).unwrap()["deliveryUnknown"], true);
        assert_eq!(send_text(&reopened, original).unwrap_err(), journal_unknown(original));
        assert_eq!(native_calls().iter().filter(|call| call["prompt"] == original && call["route"] == "fallback").count(), 1);
        send_gate().lock().unwrap().end_idle(&old);
    }

    #[test]
    fn grok_bot_long_mirror_keeps_the_original_turn_until_real_completion() {
        let wait = crate::wait::WaitState::default();
        let id = "grokbot-long-mirror";
        wait.start_replying_from_user(id, id);
        let since = wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["since"].as_i64().unwrap();
        let start = Instant::now();
        let mut progress = start;
        let snapshot = TranscriptSnapshot::from_json(&json!({"working":true,"focusedAgentId":"agent-a"}));
        for minute in 1..=180 {
            let now = start + Duration::from_secs(minute * 60);
            assert!(confirm_mirror_running(&wait,id,Some("agent-a"),&snapshot,&mut progress,now,since + minute as i64 * 60_000));
            assert!(mirror_watch_open(progress,now), "live Bot work must outlast the old fifteen-minute limit");
            assert!(wait.sweep_replying(since + minute as i64 * 60_000).is_empty());
        }
        assert_eq!(wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["since"], since);
        let last = progress;
        let foreign = TranscriptSnapshot::from_json(&json!({"working":true,"focusedAgentId":"agent-b"}));
        assert!(!confirm_mirror_running(&wait,id,Some("agent-a"),&foreign,&mut progress,start + Duration::from_secs(190*60),since + 190*60_000));
        assert_eq!(progress,last);
        assert!(!mirror_watch_open(progress,start + Duration::from_secs(195*60)), "unobservable work still has a bounded recovery window");
        assert!(!silent_mirror_finished(true,1,true,60_000));
        assert!(silent_mirror_finished(false,1,true,SILENT_MIRROR_SETTLE_MS));
        wait.end_replying(id);
        confirm_mirror_running(&wait,id,Some("agent-a"),&snapshot,&mut progress,start + Duration::from_secs(196*60),since + 196*60_000);
        assert!(!wait.is_replying(id));
    }

    #[test]
    fn grok_bot_fresh_progress_keeps_a_long_turn_without_the_working_badge() {
        let wait = crate::wait::WaitState::default();
        let id = "grokbot-progress-without-badge";
        wait.start_replying_from_user(id,id);
        let since = wait.snapshot(Some(id))["sessionRuntimeStatuses"][id]["since"].as_i64().unwrap();
        let snapshot = TranscriptSnapshot::from_json(&json!({"working":false,"focusedAgentId":"agent-a"}));
        for minute in 1..=180 {
            assert!(confirm_mirror_progress(&wait,id,Some("agent-a"),&snapshot,since + minute*60_000));
            assert!(wait.sweep_replying(since + minute*60_000).is_empty());
        }
        assert!(!confirm_mirror_progress(&wait,id,Some("agent-b"),&snapshot,since + 209*60_000));
        assert_eq!(wait.sweep_replying(since + 210*60_000).len(),1,
            "foreign or absent fresh progress must not hold the original turn forever");
    }
    #[test]
    fn common_artifacts_survive_replica_replay_and_caption_only_previews() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-bot-output-"));
        crate::artifacts::with_test_root(&dir.join("cache"), || {
            let store = Store::load(dir.join("store"));
            store.op_upsert_empty_session("grokbot-output").unwrap();
            let body = "已生成\n\n![预览](data:image/png;base64,aGVsbG8=)";
            let turns = vec![("user".into(), "生成图片".into()), ("assistant".into(), body.into())];
            assert_eq!(append_missing_turns(&store, "grokbot-output", &turns).unwrap(), 2);
            assert_eq!(append_missing_turns(&store, "grokbot-output", &turns).unwrap(), 0);
            assert_eq!(append_unshared_tail(&store, "grokbot-output", &turns).unwrap(), 0);
            let message = store.read(|data| data.sessions.sessions[0].messages[1].clone());
            assert!(message.body.contains(crate::artifacts::PREFIX));
            assert!(!incoming_keeps_images(&message.body, "已生成 预览"));
            assert!(incoming_keeps_images(&message.body, &store.assistant_output("grokbot-output", body)));
            replace_message_body(&store, "grokbot-output", &message.id, body, Some(false)).unwrap();
            assert_eq!(store.read(|data| data.sessions.sessions[0].messages[1].body.clone()), message.body);
        });
        std::fs::remove_dir_all(dir).unwrap();
    }
    use std::collections::HashSet;

    #[test]
    fn overlay_snapshot_cache_keeps_metadata_without_history_and_expires() {
        let cache = OverlaySnapshotCache::default();
        let now = Instant::now();
        let mut snapshot = TranscriptSnapshot::from_json(&json!({
            "working": true, "focusedAgentId": "agent-a", "activityText": "running",
            "messages": [{"role": "assistant", "text": "large history"}]
        }));
        assert!(cache.update(Some(snapshot.clone()), now));
        let cached = cache.read(now);
        assert!(cached.working);
        assert_eq!(cached.focused_agent_id.as_deref(), Some("agent-a"));
        assert_eq!(cached.activity_text, "running");
        assert!(cached.messages.is_empty());
        snapshot.messages[0].text = "different history".into();
        assert!(!cache.update(Some(snapshot), now + Duration::from_secs(5)));
        assert!(cache.read(now + Duration::from_secs(14)).working);
        assert!(!cache.read(now + Duration::from_secs(16)).working);
        assert!(cache.update(None, now + Duration::from_secs(17)));
        assert!(!cache.update(None, now + Duration::from_secs(18)));
        assert!(cache.read(now + Duration::from_secs(18)).focused_agent_id.is_none());
    }

    #[test]
    fn prefix_is_distinct_from_cli_grok_and_cursor_uuid() {
        assert!(is_grok_bot_id("grokbot-abc"));
        assert!(is_grok_bot_id("grokbot-"));
        assert!(!is_grok_bot_id("grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_grok_bot_id("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"));
        assert!(!is_grok_bot_id("mcp-1-1"));
        assert!(!is_grok_bot_id(""));
        // 关键：CLI 前缀是 `grok-`（带连字符），不会误吃 `grokbot-`
        assert!(!crate::platforms::is_grok_id("grokbot-abc"));
        assert!(!crate::cursor_identity::looks_like_composer_id(
            "grokbot-abc"
        ));
    }

    #[test]
    fn mint_session_id_uses_prefix() {
        let id = mint_session_id();
        assert!(is_grok_bot_id(&id), "{id}");
    }

    #[test]
    fn control_channel_is_cdp_ui() {
        assert_eq!(CONTROL_CHANNEL, "cdp-ui");
        assert_eq!(DEFAULT_CDP_PORT, 9333);
    }

    #[test]
    fn failed_bot_interrupt_preserves_replying_waits_and_other_sessions() {
        use std::io::{Read, Write};
        for replying in [false, true] {
            let dir = std::env::temp_dir().join(format!("linger-bot-stop-failure-{}-{replying}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let store = Store::load(dir.clone());
            let sid = "grokbot-stop-failure-fixture";
            store.op_upsert_empty_session(sid).unwrap();
            store.mutate_sessions(|sessions| {
                sessions.sessions.iter_mut().find(|session| session.id == sid).unwrap()
                    .extra.insert(EXTRA_BOT_AGENT_ID.into(), json!("agent-stop-failure-fixture"));
            }).unwrap();
            let wait = crate::wait::WaitState::default();
            let request = |id: &str, session: &str| crate::wait::WaitRequest {
                execution_report: None,
            decision: None,
                request_id: id.into(), session_id: session.into(), composer_id: Some(session.into()),
                message: "fixture".into(), prompt: "fixture".into(), title: None, followups: Vec::new(), images: Vec::new(),
                deadline_ms: 0, progress_total_ms: 0, mcp_client: None, grok_session_id: None, tool_call_id: None,
            };
            wait.enqueue(request("other-wait", "grokbot-other-session"), None, None);
            if replying { wait.start_replying_from_user(sid, sid); }
            else { wait.enqueue(request("target-wait", sid), None, None); }

            // A local fake discovery server deliberately provides no Bot page.
            // This must surface the transport error without clearing local work.
            let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0]; stream.read_exact(&mut byte).unwrap(); request.push(byte[0]);
                    assert!(request.len() < 8192);
                }
                assert!(String::from_utf8(request).unwrap().starts_with("GET /json/list HTTP/1.1"));
                stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]").unwrap();
            });
            let previous_port = std::env::var_os("LINGER_GROK_BOT_CDP_PORT");
            std::env::set_var("LINGER_GROK_BOT_CDP_PORT", port.to_string());

            let result = stop_with_store(&store, &wait, sid);

            if let Some(port) = previous_port { std::env::set_var("LINGER_GROK_BOT_CDP_PORT", port); }
            else { std::env::remove_var("LINGER_GROK_BOT_CDP_PORT"); }
            server.join().unwrap();
            assert!(result.unwrap_err().contains("没有 page target"));
            assert_eq!(wait.is_replying(sid), replying, "failed RPC must preserve the current reply");
            if !replying { assert_eq!(wait.pending_request_ids(sid), vec!["target-wait".to_string()]); }
            assert_eq!(wait.pending_request_ids("grokbot-other-session"), vec!["other-wait".to_string()]);
            assert!(!wait.should_suppress_background_resume(sid, crate::store::now_ms()), "failed stop must not install a success cooldown");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn snapshot_matches_agent_requires_equal_id() {
        assert!(snapshot_matches_agent(&Some("a".into()), "a"));
        assert!(!snapshot_matches_agent(&Some("b".into()), "a"));
        assert!(!snapshot_matches_agent(&None, "a"));
    }

    #[test]
    fn passive_reconcile_imports_only_when_bot_already_shows_bound_agent() {
        assert!(passive_focus_allows_import("agent-a", Some("agent-a")));
        assert!(!passive_focus_allows_import("agent-a", Some("agent-b")));
        assert!(!passive_focus_allows_import("agent-a", None));
        assert!(!passive_focus_allows_import("", Some("agent-a")));
    }

    #[test]
    fn observe_note_mentions_agent_bind() {
        assert!(OBSERVE_NOTE.contains("botAgentId") || OBSERVE_NOTE.contains("assistant"));
        assert!(OBSERVE_NOTE.contains("assistant"));
    }

    #[test]
    fn replica_turns_keep_user_and_assistant_text() {
        let parsed = json!({
            "value": {
                "entries": [
                    {"kind": "message", "role": "user", "content": "  hello  "},
                    {"kind": "send-message", "message": {"type": "text", "content": "world"}},
                    {"kind": "send-message", "message": {"type": "text", "content": "  "}},
                    {"kind": "event", "name": "tick"},
                    {"kind": "user-attachment", "name": "a.png"}
                ]
            }
        });
        assert_eq!(
            turns_from_replica_value(&parsed),
            vec![
                ("user".into(), "hello".into()),
                ("assistant".into(), "world".into()),
            ]
        );
    }

    #[test]
    fn sync_creates_missing_agents_and_skips_unflagged_session() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-sync-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(
            &store,
            "grokbot-existing",
            "",
            Some("agent-linger"),
            Some("linger"),
        )
        .unwrap();
        store
            .op_append_message("grokbot-existing", "user".into(), "already".into(), false)
            .unwrap();

        let (created, n) = sync_agent_session(
            &store,
            "agent-linger",
            "linger",
            &[("user".into(), "should-not-land".into())],
        )
        .unwrap();
        assert!(!created);
        assert_eq!(n, 0);

        let (created, n) = sync_agent_session(
            &store,
            "agent-xianyu",
            "咸鱼",
            &[
                ("user".into(), "hi".into()),
                ("assistant".into(), "yo".into()),
                ("user".into(), "hi".into()),
            ],
        )
        .unwrap();
        assert!(created);
        assert_eq!(n, 2);

        let (created, n) = sync_agent_session(
            &store,
            "agent-xianyu",
            "咸鱼",
            &[
                ("user".into(), "hi".into()),
                ("assistant".into(), "later".into()),
            ],
        )
        .unwrap();
        assert!(!created);
        assert_eq!(n, 1);

        let linger_bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-existing")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(linger_bodies, vec!["already".to_string()]);

        let xianyu: Vec<(String, String)> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| {
                    s.extra.get(EXTRA_BOT_AGENT_ID).and_then(Value::as_str) == Some("agent-xianyu")
                })
                .unwrap()
                .messages
                .iter()
                .map(|m| (m.role.clone(), m.body.clone()))
                .collect()
        });
        assert_eq!(
            xianyu,
            vec![
                ("user".into(), "hi".into()),
                ("assistant".into(), "yo".into()),
                ("assistant".into(), "later".into()),
            ]
        );
        let active = store.read(|d| d.sessions.active_session_id.clone());
        assert_eq!(
            active.as_deref(),
            Some("grokbot-existing"),
            "auto-created agent session must keep the previous active id"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_missing_agents_keeps_previous_active_session() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-active-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-keep", "", Some("agent-keep"), Some("keep")).unwrap();

        let created = ensure_missing_agent_sessions(
            &store,
            &[
                BotAgent {
                    id: "agent-keep".into(),
                    name: "keep".into(),
                    selected: true,
                    source: "test".into(),
                },
                BotAgent {
                    id: "agent-other".into(),
                    name: "other".into(),
                    selected: false,
                    source: "test".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(created, 1);
        let active = store.read(|d| d.sessions.active_session_id.clone());
        assert_eq!(active.as_deref(), Some("grokbot-keep"));

        let fresh = std::env::temp_dir().join(format!(
            "linger-grokbot-active-none-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&fresh);
        std::fs::create_dir_all(&fresh).unwrap();
        let empty = crate::store::Store::load(fresh.clone());
        let (made, _) = sync_agent_session(&empty, "agent-brand-new", "brand", &[]).unwrap();
        assert!(made);
        let active = empty.read(|d| d.sessions.active_session_id.clone());
        assert!(active.is_none());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&fresh);
    }

    #[test]
    fn account_from_roster_key_decodes_url_encoded_pipe() {
        let key = "sand.client.slice.account.grok%7Cuser_01ABC.roster.last-roster";
        assert_eq!(
            account_from_persistence_key(key).as_deref(),
            Some("grok|user_01ABC")
        );
        let key2 = "sand.client.slice.account.auth0%7Cuser_01XYZ.roster.last-roster";
        assert_eq!(
            account_from_persistence_key(key2).as_deref(),
            Some("auth0|user_01XYZ")
        );
    }

    #[test]
    fn visibility_hides_other_account_and_legacy_foreign_agents() {
        use crate::store::Session;
        let mut current = Session {
            id: "grokbot-cur".into(),
            title: "Linger".into(),
            pinned: false,
            pin_origin: None,
            workspace: None,
            workspace_source: None,
            payload: None,
            messages: vec![],
            title_provisional: false,
            seed_pending_since: None,
            extra: Default::default(),
        };
        current
            .extra
            .insert("platform".into(), json!(GROK_BOT_PLATFORM));
        current
            .extra
            .insert(EXTRA_BOT_AGENT_ID.into(), json!("agent-cur"));
        current
            .extra
            .insert(EXTRA_BOT_ACCOUNT_ID.into(), json!("grok|me"));

        let mut other = current.clone();
        other.id = "grokbot-other".into();
        other
            .extra
            .insert(EXTRA_BOT_ACCOUNT_ID.into(), json!("auth0|them"));
        other
            .extra
            .insert(EXTRA_BOT_AGENT_ID.into(), json!("agent-old"));

        let mut legacy_foreign = current.clone();
        legacy_foreign.id = "grokbot-legacy".into();
        legacy_foreign.extra.remove(EXTRA_BOT_ACCOUNT_ID);
        legacy_foreign
            .extra
            .insert(EXTRA_BOT_AGENT_ID.into(), json!("agent-old"));

        let mut legacy_current = current.clone();
        legacy_current.id = "grokbot-legacy-cur".into();
        legacy_current.extra.remove(EXTRA_BOT_ACCOUNT_ID);
        legacy_current
            .extra
            .insert(EXTRA_BOT_AGENT_ID.into(), json!("agent-cur"));

        let cursor = Session {
            id: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".into(),
            title: "cursor".into(),
            pinned: false,
            pin_origin: None,
            workspace: None,
            workspace_source: None,
            payload: None,
            messages: vec![],
            title_provisional: false,
            seed_pending_since: None,
            extra: Default::default(),
        };

        let agents: HashSet<String> = ["agent-cur".into()].into_iter().collect();
        assert!(session_visible_for_current_account(
            &current,
            Some("grok|me"),
            &agents
        ));
        assert!(!session_visible_for_current_account(
            &other,
            Some("grok|me"),
            &agents
        ));
        assert!(!session_visible_for_current_account(
            &legacy_foreign,
            Some("grok|me"),
            &agents
        ));
        assert!(session_visible_for_current_account(
            &legacy_current,
            Some("grok|me"),
            &agents
        ));
        assert!(session_visible_for_current_account(
            &cursor,
            Some("grok|me"),
            &agents
        ));
        // No signed-in account → show all (including other-account rows).
        assert!(session_visible_for_current_account(&other, None, &agents));
    }

    #[test]
    fn seed_stamps_bot_account_when_slot_readable() {
        // Without sand-client-persistence, stamp may be absent; just ensure seed still works.
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-acct-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-a1", "", Some("agent-1"), Some("A")).unwrap();
        let platform = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-a1")
                .and_then(|s| {
                    s.extra
                        .get("platform")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
        });
        assert_eq!(platform.as_deref(), Some(GROK_BOT_PLATFORM));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bot_reply_end_keeps_missing_followups_empty_and_drops_trailing_progress() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-followups-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        store
            .op_append_message("grokbot-1", "user".into(), "问".into(), true)
            .unwrap();
        store
            .op_append_message("grokbot-1", "assistant".into(), "⏳ 正在看".into(), true)
            .unwrap();
        assert!(
            !stamp_bot_reply_followups(&store, "grokbot-1"),
            "只有进度气泡时不补推荐，也不新造一条"
        );
        store
            .op_append_message("grokbot-1", "assistant".into(), "做好了".into(), true)
            .unwrap();
        assert!(stamp_bot_reply_followups(&store, "grokbot-1"));
        assert!(stamp_bot_reply_followups(&store, "grokbot-1"));
        let followups = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == "grokbot-1")
                .unwrap()
                .messages
                .iter()
                .filter(|message| message.role == "assistant")
                .map(|message| crate::store::followups_of(message))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            followups,
            vec![Vec::<String>::new(), Vec::<String>::new()]
        );
        store
            .op_append_message("grokbot-1", "user".into(), "再来".into(), true)
            .unwrap();
        assert!(
            !stamp_bot_reply_followups(&store, "grokbot-1"),
            "用户已经发出下一句时，不改上一轮的气泡"
        );
        store
            .op_append_message("grokbot-1", "assistant".into(), "第二句".into(), true)
            .unwrap();
        store
            .op_append_message("grokbot-1", "assistant".into(), "⏳ 还在".into(), true)
            .unwrap();
        assert!(stamp_bot_reply_followups(&store, "grokbot-1"));
        let tail = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == "grokbot-1")
                .unwrap()
                .messages
                .iter()
                .map(|message| (message.body.clone(), crate::store::followups_of(message)))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            tail.last().map(|(body, _)| body.as_str()),
            Some("第二句"),
            "收尾后的进度行不能挡在正文后面"
        );
        assert_eq!(
            tail.last().map(|(_, items)| items.clone()),
            Some(Vec::<String>::new()),
            "没有具体推荐时正文保持空列表"
        );
        assert_eq!(
            tail.iter()
                .filter(|(body, _)| is_progress_body(body))
                .map(|(body, _)| body.as_str())
                .collect::<Vec<_>>(),
            vec!["⏳ 正在看"],
            "上一轮的进度行留下，这一轮正文后面的进度行要去掉"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_desktop(running: bool, cdp_up: bool) -> DesktopStatus {
        DesktopStatus {
            running,
            pid: if running { Some(1) } else { None },
            app_version: None,
            signed_in: Some(true),
            started_at_ms: None,
            status_path: PathBuf::from("/tmp/desktop-status.json"),
            exe_path: None,
            process_alive: running,
            control_channel: CONTROL_CHANNEL,
            note: String::new(),
            cdp_port: DEFAULT_CDP_PORT,
            cdp_up,
        }
    }

    #[test]
    fn overlay_stamps_idle_online_when_bot_running_without_cdp() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-overlay-nocdp-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-nocdp", "", Some("agent-1"), Some("A")).unwrap();

        let mut snap = json!({ "sessionRuntimeStatuses": {} });
        overlay_runtime_statuses_into_wait_snapshot_with(
            &store,
            &mut snap,
            &test_desktop(true, false),
        );
        let st = &snap["sessionRuntimeStatuses"]["grokbot-nocdp"];
        assert_eq!(st["status"], "waitingUser");
        assert_eq!(st["idleOnline"], true);
        assert_eq!(st["cdpUp"], false);
        assert!(
            st["label"].as_str().unwrap_or("").contains("在线"),
            "label={}",
            st["label"]
        );

        // Bot down → no stamp (stays offline in UI).
        let mut snap2 = json!({ "sessionRuntimeStatuses": {} });
        overlay_runtime_statuses_into_wait_snapshot_with(
            &store,
            &mut snap2,
            &test_desktop(false, false),
        );
        assert!(snap2["sessionRuntimeStatuses"]
            .as_object()
            .unwrap()
            .is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_keeps_existing_replying_and_stamps_idle_when_cdp_up() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-overlay-cdp-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-busy", "", Some("agent-1"), Some("A")).unwrap();
        seed_session(&store, "grokbot-idle", "", Some("agent-2"), Some("B")).unwrap();

        let mut snap = json!({
            "sessionRuntimeStatuses": {
                "grokbot-busy": { "status": "replying", "label": "回复中" }
            }
        });
        overlay_runtime_statuses_into_wait_snapshot_with(
            &store,
            &mut snap,
            &test_desktop(true, true),
        );
        assert_eq!(
            snap["sessionRuntimeStatuses"]["grokbot-busy"]["status"],
            "replying"
        );
        assert_eq!(
            snap["sessionRuntimeStatuses"]["grokbot-idle"]["status"],
            "waitingUser"
        );
        assert_eq!(
            snap["sessionRuntimeStatuses"]["grokbot-idle"]["idleOnline"],
            true
        );
        assert_eq!(
            snap["sessionRuntimeStatuses"]["grokbot-idle"]["cdpUp"],
            true
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_binds_cdp_working_only_to_focused_agent_session() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-overlay-focus-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(
            &store,
            "grokbot-linger",
            "",
            Some("3406cdda-003b-4d0e-88f1-3f32aaad72ac"),
            Some("Linger"),
        )
        .unwrap();
        seed_session(
            &store,
            "grokbot-goofish",
            "",
            Some("0098dac6-2a05-480c-b93a-380c2c312a3f"),
            Some("goofish"),
        )
        .unwrap();

        let live = TranscriptSnapshot {
            messages: vec![],
            working: true,
            replied_announce: false,
            activity_text: "goofish 正在工作".into(),
            focused_agent_id: Some("0098dac6-2a05-480c-b93a-380c2c312a3f".into()),
        };
        let mut snap = json!({
            "sessionRuntimeStatuses": {
                "grokbot-linger": { "status": "replying", "label": "回复中" }
            }
        });
        overlay_runtime_statuses_into_wait_snapshot_with_live(
            &store,
            &mut snap,
            &test_desktop(true, true),
            Some(&live),
        );
        assert_eq!(
            snap["sessionRuntimeStatuses"]["grokbot-goofish"]["status"], "replying",
            "focused working agent must be replying"
        );
        let goofish_label = snap["sessionRuntimeStatuses"]["grokbot-goofish"]["label"]
            .as_str()
            .unwrap_or("");
        assert!(
            goofish_label.contains("goofish"),
            "goofish chat label={goofish_label}"
        );
        assert!(
            !goofish_label.contains("Linger"),
            "goofish chat must not show Linger: {goofish_label}"
        );
        let linger_label = snap["sessionRuntimeStatuses"]["grokbot-linger"]["label"]
            .as_str()
            .unwrap_or("");
        assert!(
            !linger_label.contains("goofish"),
            "linger label leaked goofish activity: {linger_label}"
        );
        // WaitState-only row (not focused): plain 回复中, no CDP activityText.
        assert!(
            linger_label == "回复中" || !linger_label.contains("正在工作"),
            "non-focused linger must not surface CDP activity: {linger_label}"
        );
        assert!(
            snap["sessionRuntimeStatuses"]["grokbot-linger"]
                .get("activityText")
                .is_none()
                || snap["sessionRuntimeStatuses"]["grokbot-linger"]["activityText"]
                    .as_str()
                    .unwrap_or("")
                    .is_empty(),
            "non-focused linger must clear activityText"
        );

        // Focused empty while working: do not stamp any session via active/first fallback.
        let live_nofocus = TranscriptSnapshot {
            messages: vec![],
            working: true,
            replied_announce: false,
            activity_text: "Linger 正在工作".into(),
            focused_agent_id: None,
        };
        let mut snap2 = json!({ "sessionRuntimeStatuses": {} });
        overlay_runtime_statuses_into_wait_snapshot_with_live(
            &store,
            &mut snap2,
            &test_desktop(true, true),
            Some(&live_nofocus),
        );
        for sid in ["grokbot-linger", "grokbot-goofish"] {
            assert_eq!(
                snap2["sessionRuntimeStatuses"][sid]["status"], "waitingUser",
                "{sid} should stay idle-online when working has no focused agent"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_hold_keeps_replying_across_working_blip() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-overlay-hold-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(
            &store,
            "grokbot-linger",
            "",
            Some("3406cdda-003b-4d0e-88f1-3f32aaad72ac"),
            Some("Linger"),
        )
        .unwrap();

        let live_on = TranscriptSnapshot {
            messages: vec![],
            working: true,
            replied_announce: false,
            activity_text: "Linger 正在工作".into(),
            focused_agent_id: Some("3406cdda-003b-4d0e-88f1-3f32aaad72ac".into()),
        };
        let mut snap = json!({ "sessionRuntimeStatuses": {} });
        overlay_runtime_statuses_into_wait_snapshot_with_live(
            &store,
            &mut snap,
            &test_desktop(true, true),
            Some(&live_on),
        );
        assert_eq!(
            snap["sessionRuntimeStatuses"]["grokbot-linger"]["status"],
            "replying"
        );

        let live_blip = TranscriptSnapshot {
            messages: vec![],
            working: false,
            replied_announce: false,
            activity_text: String::new(),
            focused_agent_id: Some("3406cdda-003b-4d0e-88f1-3f32aaad72ac".into()),
        };
        let mut snap2 = json!({ "sessionRuntimeStatuses": {} });
        overlay_runtime_statuses_into_wait_snapshot_with_live(
            &store,
            &mut snap2,
            &test_desktop(true, true),
            Some(&live_blip),
        );
        assert_eq!(
            snap2["sessionRuntimeStatuses"]["grokbot-linger"]["status"], "replying",
            "working blip must not drop to 等待回复 mid-turn"
        );

        let live_done = TranscriptSnapshot {
            messages: vec![],
            working: false,
            replied_announce: true,
            activity_text: "已回复".into(),
            focused_agent_id: Some("3406cdda-003b-4d0e-88f1-3f32aaad72ac".into()),
        };
        let mut snap3 = json!({ "sessionRuntimeStatuses": {} });
        overlay_runtime_statuses_into_wait_snapshot_with_live(
            &store,
            &mut snap3,
            &test_desktop(true, true),
            Some(&live_done),
        );
        assert_eq!(
            snap3["sessionRuntimeStatuses"]["grokbot-linger"]["status"],
            "waitingUser"
        );
        assert_eq!(
            snap3["sessionRuntimeStatuses"]["grokbot-linger"]["idleOnline"],
            true
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn selection_last_agent_reads_value_agent_id() {
        let raw =
            r#"{"schemaVersion":1,"value":{"agentId":"8dfbf1b0-5c3c-4f62-94ab-aeb4c3327c70"}}"#;
        assert_eq!(
            parse_selection_agent_id(raw).as_deref(),
            Some("8dfbf1b0-5c3c-4f62-94ab-aeb4c3327c70")
        );
        assert!(parse_selection_agent_id(r#"{"schemaVersion":1,"value":{}}"#).is_none());
        assert!(parse_selection_agent_id("not-json").is_none());
        let _ = read_selection_last_agent();
    }

    #[test]
    fn listed_for_account_hides_only_mismatched_stamp() {
        use crate::store::Session;
        let mut current = Session {
            id: "grokbot-cur".into(),
            title: "Linger".into(),
            pinned: false,
            pin_origin: None,
            workspace: None,
            workspace_source: None,
            payload: None,
            messages: vec![],
            title_provisional: false,
            seed_pending_since: None,
            extra: Default::default(),
        };
        current
            .extra
            .insert("platform".into(), json!(GROK_BOT_PLATFORM));
        current
            .extra
            .insert(EXTRA_BOT_ACCOUNT_ID.into(), json!("grok|me"));
        let mut other = current.clone();
        other.id = "grokbot-other".into();
        other
            .extra
            .insert(EXTRA_BOT_ACCOUNT_ID.into(), json!("auth0|them"));
        let mut unstamped = current.clone();
        unstamped.id = "grokbot-legacy".into();
        unstamped.extra.remove(EXTRA_BOT_ACCOUNT_ID);
        let cursor = Session {
            id: "s1".into(),
            title: "cursor".into(),
            pinned: false,
            pin_origin: None,
            workspace: None,
            workspace_source: None,
            payload: None,
            messages: vec![],
            title_provisional: false,
            seed_pending_since: None,
            extra: Default::default(),
        };
        assert!(session_listed_for_account(&current, Some("grok|me")));
        assert!(!session_listed_for_account(&other, Some("grok|me")));
        assert!(session_listed_for_account(&unstamped, Some("grok|me")));
        assert!(session_listed_for_account(&cursor, Some("grok|me")));
        assert!(!session_listed_for_account(&other, None));
    }

    #[test]
    fn absent_agent_rejects_live_list_only() {
        let live = vec![BotAgent {
            id: "agent-a".into(),
            name: "A".into(),
            selected: true,
            source: "cdp".into(),
        }];
        assert!(agent_absent_reason(&live, "cdp", "agent-a").is_none());
        assert!(agent_absent_reason(&live, "roster", "agent-missing").is_some());
        assert!(agent_absent_reason(&live, "cache", "agent-missing").is_none());
        assert!(agent_absent_reason(&[], "roster", "agent-missing").is_none());
        assert!(agent_absent_reason(&live, "none", "agent-missing").is_none());
    }

    #[test]
    fn outbound_images_accept_png_and_reject_other_kinds() {
        let ok = json!({"name": "shot.png", "mimeType": "image/png", "data": "aaaa"});
        let images = collect_outbound_images(&[ok]).unwrap();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].name, "shot.png");
        assert_eq!(images[0].mime, "image/png");
        assert_eq!(images[0].data_base64, "aaaa");
        let text = json!({"name": "note.txt", "mimeType": "text/plain", "data": "aaaa"});
        assert!(collect_outbound_images(&[text]).is_err());
        let missing = json!({"name": "shot.png", "mimeType": "image/png"});
        assert!(collect_outbound_images(&[missing]).is_err());
        assert_eq!(OUTBOUND_IMAGE_MAX_B64_CHARS, 8 * 1024 * 1024);
        assert_eq!(send_marker("", &images), "shot.png");
        assert_eq!(send_marker("  hello  ", &images), "hello");
    }

    fn pending(text: &str) -> PendingSend {
        PendingSend {
            text: text.into(),
            images: vec![],
            delivery_id: None,
            silent: false,
            owner: None,
        }
    }

    fn pending_silent(text: &str) -> PendingSend {
        PendingSend {
            text: text.into(),
            images: vec![],
            delivery_id: None,
            silent: true,
            owner: None,
        }
    }

    #[test]
    fn late_stopped_mirror_cannot_drain_or_clear_a_new_turn_and_its_queue() {
        struct RestoreGate(Option<SendGate>);
        impl Drop for RestoreGate {
            fn drop(&mut self) {
                *send_gate().lock().unwrap() = self.0.take().unwrap();
            }
        }
        let _restore = RestoreGate(Some(std::mem::replace(&mut *send_gate().lock().unwrap(), SendGate::new())));
        let dir = std::env::temp_dir().join(format!("linger-bot-late-mirror-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::load(dir.clone());
        let sid = "grokbot-late-mirror-fixture";
        store.op_upsert_empty_session(sid).unwrap();
        let old_gen = bump_mirror_gen(sid);
        {
            let mut gate = send_gate().lock().unwrap();
            assert!(matches!(gate.try_queue(sid, pending("old turn")), SendAdmit::Now(_)));
            // Stop invalidates the old observer and releases its turn.
            bump_mirror_gen(sid);
            gate.end_idle(sid);
        }
        let new_gen = bump_mirror_gen(sid);
        {
            let mut gate = send_gate().lock().unwrap();
            assert!(matches!(gate.try_queue(sid, pending("new turn")), SendAdmit::Now(_)));
            assert!(matches!(gate.try_queue(sid, pending("next queued turn")), SendAdmit::Queued { .. }));
        }
        set_session_activity(sid, "new turn is working");
        let now = crate::store::now_ms();
        touch_overlay_replying_hold(sid, now, OverlayHoldKind::SilentSubmit);

        // The old poll completes after Stop and a fresh send have both won.
        let drained = drain_send_queue_for_generation(&store, sid, Some(old_gen));

        assert!(!drained, "stale mirror completion must be rejected");
        assert_eq!(current_mirror_gen(sid), new_gen);
        {
            let gate = send_gate().lock().unwrap();
            assert!(gate.busy.contains(sid), "new in-flight send must keep its gate");
            assert_eq!(gate.desktop.as_deref(), Some(sid));
            assert_eq!(gate.queued_len(sid), 1);
            assert_eq!(gate.queue[sid].front().unwrap().text, "next queued turn");
        }
        assert_eq!(peek_session_activity(sid).as_deref(), Some("new turn is working"));
        assert!(overlay_silent_hold_active(sid, now), "new replying hold must remain active");
        assert!(store.read(|data| data.sessions.sessions.iter().find(|session| session.id == sid).unwrap().messages.is_empty()),
            "late completion must not deliver or append the next queued send");
        take_session_activity(sid);
        clear_overlay_replying_hold(sid);
        mirror_gen_map().lock().unwrap().remove(sid);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn independent_send_uses_by_id_while_another_desktop_chat_runs_and_keeps_fifo() {
        let mut gate = SendGate::new();
        assert!(matches!(gate.admit_independent("source", pending("source-1")), SendAdmit::Now(_)));
        match gate.admit_independent("target", pending("target-1")) {
            SendAdmit::Now(item) => { assert!(item.silent); assert_eq!(item.text, "target-1"); }
            _ => panic!("another chat's desktop claim cannot park an exact-agent send"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("source"));
        assert!(gate.parked.is_empty());
        assert!(matches!(gate.admit_independent("target", pending("target-2")), SendAdmit::Queued { parked_for_desktop:false }));
        assert!(matches!(gate.admit_independent("source", pending("source-2")), SendAdmit::Queued { parked_for_desktop:false }));
        match gate.pop_or_finish("target") {
            SendStep::Next(item) => { assert!(item.silent); assert_eq!(item.text, "target-2"); }
            _ => panic!("the second target message must remain behind its own first message"),
        }
        assert!(matches!(gate.pop_or_finish("target"), SendStep::Idle));
        assert_eq!(gate.desktop.as_deref(), Some("source"));
        assert!(gate.busy.contains("source"));
        match gate.pop_or_finish("source") {
            SendStep::Next(item) => { assert!(!item.silent); assert_eq!(item.text, "source-2"); }
            _ => panic!("finishing the target must not consume the source's queue"),
        }
    }

    #[test]
    fn send_gate_queues_while_busy_then_drains_in_order() {
        let mut gate = SendGate::new();
        match gate.try_queue("s", pending("a")) {
            SendAdmit::Now(item) => assert_eq!(item.text, "a"),
            SendAdmit::Queued { .. } => panic!("first send should take the desktop"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("s"));
        assert!(matches!(
            gate.try_queue("s", pending("b")),
            SendAdmit::Queued {
                parked_for_desktop: false
            }
        ));
        assert_eq!(gate.queued_len("s"), 1);
        match gate.pop_or_idle("s") {
            SendStep::Next(item) => assert_eq!(item.text, "b"),
            SendStep::Idle => panic!("expected queued send"),
            SendStep::Handoff(_, _) => panic!("same-session pop must not hand off"),
            SendStep::Yielded | SendStep::PendingReceipt => panic!("pop_or_idle does not yield"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("s"));
        assert!(matches!(gate.pop_or_idle("s"), SendStep::Idle));
        assert_eq!(gate.queued_len("s"), 0);
        assert_eq!(
            gate.desktop.as_deref(),
            Some("s"),
            "idle leaves the desktop for the caller"
        );
        gate.release_desktop("s");
        assert!(gate.take_parked().is_none());
        match gate.try_queue("s", pending("c")) {
            SendAdmit::Now(item) => assert_eq!(item.text, "c"),
            SendAdmit::Queued { .. } => panic!("desktop was free"),
        }
    }

    #[test]
    fn late_journal_receipt_recovers_one_original_item_and_releases_its_queue_after_reload() {
        struct ResetFixture;
        impl Drop for ResetFixture {
            fn drop(&mut self) {
                TEST_ACCOUNT_DATA.set(None);
            }
        }
        let _reset = ResetFixture;
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-grokbot-late-journal-"));
        std::fs::create_dir_all(&dir).unwrap();
        TEST_ACCOUNT_DATA.set(Some(dir.clone()));
        let store = Store::load(dir.clone());
        let session = "grokbot-original";
        seed_session(&store, session, "", Some("agent-a"), Some("Fixture")).unwrap();
        let receipt = DesktopJournalReceipt {
            token: "original-delivery".into(), agent: "agent-a".into(),
            nonce: Some("native-nonce".into()), expected: None, account: None, renderer: None,
        };
        let intent = "desktop-intent";
        persist_journal_send(&store, session, &PendingJournalSend {
            receipt: receipt.clone(), id: intent.into(), fingerprint: send_fingerprint("first", &[]),
            message: crate::store::Message {
                id: "m-original-delivery".into(), role: "user".into(), body: "first".into(),
                ts: 100, extra: Default::default(),
            },
            marker: "first".into(), accepted: false, from_queue: false, fallback: false, silent: false,
            confirmed_unsent: false,
            stop: None,
            stop_attempt: None,
        }).unwrap();
        let mut second = pending("second");
        second.delivery_id = Some("queued-second".into());
        second.owner = Some(QueueOwner { agent: "agent-a".into(), expected: None, account: None });
        persist_queued_send(&store, session, &second).unwrap();
        drop(store);
        let store = Store::load(dir.clone());
        let gate = Mutex::new(SendGate::new());
        restore_journal_sends(&store, &gate);
        assert_eq!(gate.lock().unwrap().desktop.as_deref(), Some(session));
        let retry = submit_with_delivery(&store, session, "first".into(), vec![], Some(intent));
        assert_eq!(retry.unwrap_err(), journal_unknown(intent));
        assert_eq!(delivery_status(&store, session, intent).unwrap()["deliveryUnknown"], true);
        {
            assert!(matches!(gate.lock().unwrap().pop_or_finish(session), SendStep::PendingReceipt));
        }
        let mut unrelated = receipt.clone();
        unrelated.token = "other-delivery".into();
        assert!(finish_journal_receipt(&store, &gate, session, &unrelated).unwrap().is_none());
        assert_eq!(finish_journal_receipt(&store, &gate, session, &receipt).unwrap().unwrap().marker, "first");
        assert!(finish_journal_receipt(&store, &gate, session, &receipt).unwrap().is_none());
        assert_eq!(store.read(|data| data.sessions.sessions[0].messages.len()), 1);
        assert!(matches!(gate.lock().unwrap().pop_or_finish(session), SendStep::Next(item) if item.text == "second"));
        drop(store);
        let store = Store::load(dir.clone());
        assert_eq!(delivery_status(&store, session, intent).unwrap()["accepted"], true);
        assert_eq!(submit_with_delivery(&store, session, "first".into(), vec![], Some(intent)).unwrap(), true);
        assert_eq!(store.read(|data| data.sessions.sessions[0].messages.len()), 1);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn send_gate_parks_other_session_until_desktop_frees() {
        let mut gate = SendGate::new();
        assert!(matches!(
            gate.try_queue("goofish", pending("g1")),
            SendAdmit::Now(_)
        ));
        assert!(matches!(
            gate.try_queue("goofish", pending("g2")),
            SendAdmit::Queued {
                parked_for_desktop: false
            }
        ));
        assert!(matches!(
            gate.try_queue("nexora", pending("n1")),
            SendAdmit::Queued {
                parked_for_desktop: true
            }
        ));
        assert!(matches!(
            gate.try_queue("nexora", pending("n2")),
            SendAdmit::Queued {
                parked_for_desktop: false
            }
        ));
        assert_eq!(gate.parked.len(), 1);
        assert_eq!(gate.queued_len("nexora"), 2);

        match gate.pop_or_finish("goofish") {
            SendStep::Next(item) => assert_eq!(item.text, "g2"),
            _ => panic!("queued same-session send runs before handoff"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("goofish"));

        assert!(matches!(gate.pop_or_idle("goofish"), SendStep::Idle));
        assert_eq!(gate.desktop.as_deref(), Some("goofish"));
        gate.release_desktop("goofish");
        match gate.take_parked() {
            Some((id, item)) => {
                assert_eq!(id, "nexora");
                assert_eq!(item.text, "n1");
            }
            None => panic!("nexora should own the desktop"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("nexora"));
        assert_eq!(gate.queued_len("nexora"), 1);

        match gate.pop_or_finish("nexora") {
            SendStep::Next(item) => assert_eq!(item.text, "n2"),
            _ => panic!("nexora queue continues"),
        }
        match gate.pop_or_finish("nexora") {
            SendStep::Idle => {}
            _ => panic!("no further parked session"),
        }
        assert!(gate.desktop.is_none());
        assert!(gate.parked.is_empty());

        assert!(matches!(
            gate.try_queue("goofish", pending("g")),
            SendAdmit::Now(_)
        ));
        assert!(matches!(
            gate.try_queue("nexora", pending("n")),
            SendAdmit::Queued {
                parked_for_desktop: true
            }
        ));
        gate.end_idle("goofish");
        assert!(gate.desktop.is_none());
        assert!(!gate.parked.iter().any(|id| id == "goofish"));
        match gate.take_parked() {
            Some((id, item)) => {
                assert_eq!(id, "nexora");
                assert_eq!(item.text, "n");
            }
            None => panic!("parked send starts after the owner is cleared"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("nexora"));
    }

    #[test]
    fn silent_send_does_not_take_or_park_the_desktop() {
        let mut gate = SendGate::new();
        assert!(matches!(
            gate.try_queue("goofish", pending("g1")),
            SendAdmit::Now(_)
        ));
        assert_eq!(gate.desktop.as_deref(), Some("goofish"));

        match gate.try_queue("nexora", pending_silent("n1")) {
            SendAdmit::Now(item) => {
                assert!(item.silent);
                assert_eq!(item.text, "n1");
            }
            SendAdmit::Queued { .. } => {
                panic!("silent send must not park behind the desktop owner")
            }
        }
        assert_eq!(gate.desktop.as_deref(), Some("goofish"));
        assert!(gate.parked.is_empty());
        assert!(gate.busy.contains("nexora"));

        assert!(matches!(
            gate.try_queue("nexora", pending_silent("n2")),
            SendAdmit::Queued {
                parked_for_desktop: false
            }
        ));
        match gate.pop_or_finish("nexora") {
            SendStep::Next(item) => {
                assert!(item.silent);
                assert_eq!(item.text, "n2");
            }
            _ => panic!("expected the queued silent send"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("goofish"));
        match gate.pop_or_finish("nexora") {
            SendStep::Idle => {}
            _ => panic!("silent session must not take the desktop"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("goofish"));
        assert!(gate.parked.is_empty());
    }

    #[test]
    fn desktop_send_after_silent_claims_a_free_window() {
        let mut gate = SendGate::new();
        assert!(matches!(
            gate.try_queue("nexora", pending_silent("n1")),
            SendAdmit::Now(_)
        ));
        assert!(gate.desktop.is_none());
        assert!(matches!(
            gate.try_queue("nexora", pending("desk")),
            SendAdmit::Queued {
                parked_for_desktop: false
            }
        ));
        match gate.pop_or_finish("nexora") {
            SendStep::Next(item) => {
                assert!(!item.silent);
                assert_eq!(item.text, "desk");
            }
            _ => panic!("desktop send should run once the silent send finishes"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("nexora"));
    }

    #[test]
    fn desktop_send_after_silent_yields_while_another_session_owns_the_window() {
        let mut gate = SendGate::new();
        assert!(matches!(
            gate.try_queue("nexora", pending_silent("n1")),
            SendAdmit::Now(_)
        ));
        assert!(matches!(
            gate.try_queue("goofish", pending("g1")),
            SendAdmit::Now(_)
        ));
        assert_eq!(gate.desktop.as_deref(), Some("goofish"));
        assert!(matches!(
            gate.try_queue("nexora", pending("desk")),
            SendAdmit::Queued {
                parked_for_desktop: false
            }
        ));
        assert!(matches!(gate.pop_or_finish("nexora"), SendStep::Yielded));
        assert_eq!(gate.desktop.as_deref(), Some("goofish"));
        assert_eq!(gate.queued_len("nexora"), 1);
        assert!(gate.parked.iter().any(|id| id == "nexora"));

        match gate.pop_or_finish("goofish") {
            SendStep::Handoff(id, item) => {
                assert_eq!(id, "nexora");
                assert!(!item.silent);
                assert_eq!(item.text, "desk");
            }
            _ => panic!("parked desktop send starts when the window frees"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("nexora"));
        assert!(gate.parked.is_empty());
    }

    #[test]
    fn silent_followup_releases_desktop_when_nobody_is_parked() {
        let mut gate = SendGate::new();
        assert!(matches!(
            gate.try_queue("goofish", pending("g1")),
            SendAdmit::Now(_)
        ));
        assert!(matches!(
            gate.try_queue("goofish", pending_silent("phone")),
            SendAdmit::Queued {
                parked_for_desktop: false
            }
        ));
        match gate.pop_or_finish("goofish") {
            SendStep::Next(item) => {
                assert!(item.silent);
                assert_eq!(item.text, "phone");
            }
            _ => panic!("silent follow-up should run"),
        }
        assert!(gate.desktop.is_none());
    }

    #[test]
    fn silent_followup_keeps_desktop_while_another_session_is_parked() {
        let mut gate = SendGate::new();
        assert!(matches!(
            gate.try_queue("goofish", pending("g1")),
            SendAdmit::Now(_)
        ));
        assert!(matches!(
            gate.try_queue("nexora", pending("n1")),
            SendAdmit::Queued {
                parked_for_desktop: true
            }
        ));
        assert!(matches!(
            gate.try_queue("goofish", pending_silent("phone")),
            SendAdmit::Queued {
                parked_for_desktop: false
            }
        ));
        match gate.pop_or_finish("goofish") {
            SendStep::Next(item) => assert!(item.silent),
            _ => panic!("phone follow-up runs before handoff"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("goofish"));
        match gate.pop_or_finish("goofish") {
            SendStep::Handoff(id, item) => {
                assert_eq!(id, "nexora");
                assert_eq!(item.text, "n1");
            }
            _ => panic!("parked session gets the window"),
        }
        assert_eq!(gate.desktop.as_deref(), Some("nexora"));
    }

    #[test]
    fn journal_entries_become_silent_snapshot_for_the_bound_agent() {
        let entries = vec![
            json!({"kind": "message", "role": "user", "content": "  hello  "}),
            json!({"kind": "send-message", "message": {"type": "text", "content": "world"}}),
            json!({"kind": "send-message", "message": {"type": "text", "content": "  ", "isStreaming": true}}),
            json!({"kind": "event", "name": "tick"}),
            json!({"kind": "user-attachment", "name": "a.png"}),
        ];
        let streaming = transcript_from_journal_entries("agent-1", &entries, false);
        assert_eq!(streaming.focused_agent_id.as_deref(), Some("agent-1"));
        assert!(streaming.working);
        assert!(!streaming.replied_announce);
        assert_eq!(streaming.activity_text, "正在工作");
        assert_eq!(streaming.messages.len(), 2);
        assert_eq!(streaming.messages[0].role, "user");
        assert_eq!(streaming.messages[0].text, "hello");
        assert!(!streaming.messages[0].is_activity);
        assert_eq!(streaming.messages[1].role, "assistant");
        assert_eq!(streaming.messages[1].text, "world");

        let idle = transcript_from_journal_entries("agent-1", &entries[..2], false);
        assert!(!idle.working);
        assert!(idle.activity_text.is_empty());
        let running = transcript_from_journal_entries("agent-1", &entries[..2], true);
        assert!(running.working);
        assert_eq!(running.activity_text, "正在工作");
    }

    #[test]
    fn silent_mirror_waits_out_a_tool_gap_after_prose() {
        assert!(!silent_mirror_finished(true, 1, true, 20_000));
        assert!(!silent_mirror_finished(false, 0, true, 20_000));
        assert!(!silent_mirror_finished(false, 1, false, 20_000));
        assert!(!silent_mirror_finished(
            false,
            1,
            true,
            SILENT_MIRROR_SETTLE_MS - 1
        ));
        assert!(silent_mirror_finished(
            false,
            1,
            true,
            SILENT_MIRROR_SETTLE_MS
        ));
    }

    #[test]
    fn desktop_mirror_does_not_follow_a_manual_switch() {
        assert_eq!(
            desktop_mirror_source(Some("agent-a"), "agent-a"),
            DesktopMirrorSource::VisibleDom
        );
        assert_eq!(
            desktop_mirror_source(Some("agent-b"), "agent-a"),
            DesktopMirrorSource::OffscreenJournal
        );
        assert_eq!(
            desktop_mirror_source(None, "agent-a"),
            DesktopMirrorSource::OffscreenJournal
        );
    }

    #[test]
    fn queue_depth_shows_on_replying_chip() {
        let sid = format!(
            "grokbot-chip-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        );
        {
            let mut gate = send_gate().lock().expect("gate");
            gate.busy.insert(sid.clone());
            gate.queue
                .entry(sid.clone())
                .or_default()
                .push_back(PendingSend {
                    text: "later".into(),
                    images: vec![],
                    delivery_id: None,
                    silent: false,
                    owner: None,
                });
        }
        assert_eq!(replying_chip_label(&sid, ""), "回复中 · 队列1");
        assert_eq!(
            replying_chip_label(&sid, "正在工作"),
            "回复中 · 队列1 · 正在工作"
        );
        assert_eq!(replying_chip_label("grokbot-chip-idle-none", ""), "回复中");
        assert_eq!(
            replying_chip_label("grokbot-chip-idle-none", "正在工作"),
            "回复中 · 正在工作"
        );
        drop_send_gate(&sid);
    }

    #[test]
    fn image_caption_is_not_imported_again_as_a_plain_question() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-caption-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-caption", "", Some("agent-c"), Some("c")).unwrap();
        let caption = "进去会话详情为什么两处loading";
        let stored = format!("![shot.png](data:image/png;base64,aaaa)\n\n{caption}");
        store
            .op_append_message("grokbot-caption", "user".into(), stored, false)
            .unwrap();
        store
            .op_append_message(
                "grokbot-caption",
                "assistant".into(),
                "不合理".into(),
                false,
            )
            .unwrap();
        store
            .op_append_message(
                "grokbot-caption",
                "assistant".into(),
                "改完会重启".into(),
                false,
            )
            .unwrap();
        let journal = vec![
            ("user".into(), caption.into()),
            ("assistant".into(), "不合理".into()),
            ("assistant".into(), "改完会重启".into()),
        ];
        let n = append_missing_turns(&store, "grokbot-caption", &journal).unwrap();
        assert_eq!(n, 0);
        let tailed = append_unshared_tail(&store, "grokbot-caption", &journal).unwrap();
        assert_eq!(tailed, 0);

        let with_reply = vec![
            ("user".into(), "old".into()),
            ("assistant".into(), "ack".into()),
            ("user".into(), caption.into()),
            ("assistant".into(), "新的回复".into()),
        ];
        seed_session(
            &store,
            "grokbot-caption-tail",
            "",
            Some("agent-ct"),
            Some("ct"),
        )
        .unwrap();
        store
            .op_append_message("grokbot-caption-tail", "user".into(), "old".into(), false)
            .unwrap();
        store
            .op_append_message(
                "grokbot-caption-tail",
                "assistant".into(),
                "ack".into(),
                false,
            )
            .unwrap();
        store
            .op_append_message(
                "grokbot-caption-tail",
                "user".into(),
                format!("![shot.png](data:image/png;base64,aaaa)\n\n{caption}"),
                false,
            )
            .unwrap();
        let n = append_unshared_tail(&store, "grokbot-caption-tail", &with_reply).unwrap();
        assert_eq!(n, 1);
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-caption-tail")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(bodies.len(), 4);
        assert_eq!(bodies[3], "新的回复");
        assert!(bodies.iter().filter(|b| *b == caption).count() == 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_unshared_tail_keeps_order_and_skips_unanchored_history() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-tail-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-tail", "", Some("agent-t"), Some("t")).unwrap();
        store
            .op_append_message("grokbot-tail", "user".into(), "hello".into(), false)
            .unwrap();
        store
            .op_append_message("grokbot-tail", "assistant".into(), "world".into(), false)
            .unwrap();
        let n = append_unshared_tail(
            &store,
            "grokbot-tail",
            &[
                ("user".into(), "hello".into()),
                ("assistant".into(), "world".into()),
                ("user".into(), "more".into()),
            ],
        )
        .unwrap();
        assert_eq!(n, 1);
        let skipped = append_unshared_tail(
            &store,
            "grokbot-tail",
            &[
                ("user".into(), "other".into()),
                ("assistant".into(), "nope".into()),
            ],
        )
        .unwrap();
        assert_eq!(skipped, 0);
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-tail")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(
            bodies,
            vec!["hello".to_string(), "world".to_string(), "more".to_string()]
        );

        seed_session(&store, "grokbot-empty", "", Some("agent-e"), Some("e")).unwrap();
        let adopted = append_unshared_tail(
            &store,
            "grokbot-empty",
            &[
                ("user".into(), "one".into()),
                ("assistant".into(), "two".into()),
            ],
        )
        .unwrap();
        assert_eq!(adopted, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Live shape from grokbot-1a0ff172bbb-b3fc-e844a20c: m1791445573807-125
    /// (window innerText) and m1791445583970-126 (replica markdown).
    const LIVE_PLAIN: &str = "你现在用的 0.68.1 是最新版，10 月 7 日发布。下面是近两周\n官方更新日志里的主要改进：\n\n0.68.1（10-07）：Bot 可以一起做幻灯片，最后给出 PowerPoint 或 Google Slides。草稿卡片能直接发带格式的邮件，云电脑屏幕变成 1920×1200，截图和操作也更快。卡住时点停止大约 30 秒内会结束。应用窗口崩溃后会自动重新加载，不再白屏。\n0.68.0（10-05）：新增几种界面语言。可以在设置里移除你的其他电脑。邮件可以用 Gmail 别名发出，并自动带上签名。打开大图片、大 JSON 不再卡死。\n0.67.0（10-02）：Marketplace 改名为 Connect Apps。Windows 默认开启硬件加速。登录端口被占用时也能完成连接。\n0.66.0（10-02）：主 Bot 会主动发现能帮你做的事。电脑睡眠后能接着下载更新。卡在没反应的命令时，Bot 会自己停下并留言。\n0.65.0（09-30）：自动更新默认开启，你不在电脑前时会自动重启应用来装更新。\n0.64.0 和 0.63.0（09-29 到 09-30）：草稿卡片可以设成直接发送。网站操作更快。用量用完时会给出明确提示。\n\n另外，我刚才想顺便读你电脑上的版本记录，但 wozuishuai 又显示离线。0.65.0 起的自动更新会在你不在时重启应用，可能是部分掉线的原因。你不想让它自己重启的话，可以在 \n自动更新\n 关掉。";
    const LIVE_MARKDOWN: &str = "你现在用的 0.68.1 是最新版，10 月 7 日发布。下面是近两周[官方更新日志](https://x.ai/changelog/bot)里的主要改进：\n\n- **0.68.1（10-07）**：Bot 可以一起做幻灯片，最后给出 PowerPoint 或 Google Slides。草稿卡片能直接发带格式的邮件，云电脑屏幕变成 1920×1200，截图和操作也更快。卡住时点停止大约 30 秒内会结束。应用窗口崩溃后会自动重新加载，不再白屏。\n- **0.68.0（10-05）**：新增几种界面语言。可以在设置里移除你的其他电脑。邮件可以用 Gmail 别名发出，并自动带上签名。打开大图片、大 JSON 不再卡死。\n- **0.67.0（10-02）**：Marketplace 改名为 Connect Apps。Windows 默认开启硬件加速。登录端口被占用时也能完成连接。\n- **0.66.0（10-02）**：主 Bot 会主动发现能帮你做的事。电脑睡眠后能接着下载更新。卡在没反应的命令时，Bot 会自己停下并留言。\n- **0.65.0（09-30）**：自动更新默认开启，你不在电脑前时会自动重启应用来装更新。\n- **0.64.0 和 0.63.0（09-29 到 09-30）**：草稿卡片可以设成直接发送。网站操作更快。用量用完时会给出明确提示。\n\n另外，我刚才想顺便读你电脑上的版本记录，但 `wozuishuai` 又显示离线。0.65.0 起的自动更新会在你不在时重启应用，可能是部分掉线的原因。你不想让它自己重启的话，可以在 [自动更新](grokbot://app/v1/settings?id=automatic-updates) 关掉。";

    #[test]
    fn live_plain_and_markdown_share_identity() {
        assert_eq!(
            turn_identity("assistant", LIVE_PLAIN),
            turn_identity("assistant", LIVE_MARKDOWN)
        );
        assert!(turns_share_anchor(
            "assistant",
            LIVE_PLAIN,
            "assistant",
            LIVE_MARKDOWN
        ));
    }

    #[test]
    fn untagged_live_plain_is_upgraded_by_replica_not_duplicated() {
        // Rows written by older builds carry no preview tag.
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-live-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-live", "", Some("agent-l"), Some("l")).unwrap();
        mark_replica_sync(&store, "grokbot-live").unwrap();
        store
            .op_append_message(
                "grokbot-live",
                "user".into(),
                "最近更新了什么".into(),
                false,
            )
            .unwrap();
        store
            .op_append_message("grokbot-live", "assistant".into(), LIVE_PLAIN.into(), false)
            .unwrap();
        let n = append_unshared_tail(
            &store,
            "grokbot-live",
            &[
                ("user".into(), "最近更新了什么".into()),
                ("assistant".into(), LIVE_MARKDOWN.into()),
            ],
        )
        .unwrap();
        assert_eq!(n, 1);
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-live")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(bodies.len(), 2);
        assert_eq!(bodies[1], LIVE_MARKDOWN);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_for_match_strips_markdown_and_whitespace() {
        assert_eq!(
            normalize_for_match("见 [文档](https://example.com/a) 与 **粗体** 和 `code`"),
            "见文档与粗体和code"
        );
        assert_eq!(
            normalize_for_match("- 一\n* 二\n1. 三\n## 标题\n\n尾"),
            "一二三标题尾"
        );
        let image = normalize_for_match("![截图](data:image/png;base64,aa)\n\n说明");
        assert!(image.starts_with("image:"), "{image}");
        assert!(image.ends_with("截图说明"), "{image}");
        assert_ne!(image, "截图说明");
        assert_ne!(
            image,
            normalize_for_match("![截图](data:image/png;base64,bb)\n\n说明")
        );
        assert_eq!(
            image,
            normalize_for_match("![截图](data:image/png;base64,aa)说明")
        );
        assert_eq!(normalize_for_match("  a   b\n\tc  "), "abc");
        // innerText breaks lines around inline links.
        assert_eq!(
            normalize_for_match("近两周\n官方更新日志\n里的改进"),
            normalize_for_match("近两周[官方更新日志](https://x.ai/changelog)里的改进")
        );
        assert_ne!(normalize_for_match("好的"), normalize_for_match("不好"));
        assert_eq!(
            normalize_for_match("plain text same"),
            normalize_for_match("plain **text** same")
        );
    }

    #[test]
    fn mirror_text_extends_across_markdown_render() {
        assert!(mirror_text_extends("见 文档", "见 文档 和更多"));
        assert!(mirror_text_extends(
            "见 文档",
            "见 [文档](https://example.com) 和更多"
        ));
        assert!(mirror_text_extends("hello", "hello world"));
        // Mid-stream markdown render of the same text stays one bubble.
        assert!(mirror_text_extends(
            "**粗**体 [链接](https://a.b)",
            "粗体 链接"
        ));
        assert!(!mirror_text_extends("alpha", "beta"));
    }

    #[test]
    fn dom_then_replica_upgrades_in_place() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-dom-rep-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-dup", "", Some("agent-dup"), Some("dup")).unwrap();
        mark_replica_sync(&store, "grokbot-dup").unwrap();
        store
            .op_append_message("grokbot-dup", "user".into(), "问一下".into(), false)
            .unwrap();

        let plain = "见 文档 里的说明";
        let markdown = "见 [文档](https://example.com/doc) 里的说明";
        let n = append_unshared_tail_from(
            &store,
            "grokbot-dup",
            &[
                ("user".into(), "问一下".into()),
                ("assistant".into(), plain.into()),
            ],
            TurnSource::Dom,
        )
        .unwrap();
        assert_eq!(n, 1);
        let (id_before, is_dom, body_before) = store.read(|d| {
            let m = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-dup")
                .unwrap()
                .messages
                .last()
                .unwrap();
            (m.id.clone(), message_is_dom_preview(m), m.body.clone())
        });
        assert!(is_dom);
        assert_eq!(body_before, plain);

        let n = append_unshared_tail_from(
            &store,
            "grokbot-dup",
            &[
                ("user".into(), "问一下".into()),
                ("assistant".into(), markdown.into()),
            ],
            TurnSource::Replica,
        )
        .unwrap();
        assert_eq!(n, 1);
        let (id_after, is_dom, body_after, count) = store.read(|d| {
            let sess = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-dup")
                .unwrap();
            let m = sess.messages.last().unwrap();
            (
                m.id.clone(),
                message_is_dom_preview(m),
                m.body.clone(),
                sess.messages.len(),
            )
        });
        assert_eq!(count, 2);
        assert_eq!(id_after, id_before);
        assert!(!is_dom);
        assert_eq!(body_after, markdown);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replica_then_dom_keeps_markdown() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-rep-dom-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-rd", "", Some("agent-rd"), Some("rd")).unwrap();
        mark_replica_sync(&store, "grokbot-rd").unwrap();
        store
            .op_append_message("grokbot-rd", "user".into(), "问一下".into(), false)
            .unwrap();
        let markdown = "见 [文档](https://example.com/doc) 里的说明";
        let plain = "见 文档 里的说明";
        let n = append_unshared_tail_from(
            &store,
            "grokbot-rd",
            &[
                ("user".into(), "问一下".into()),
                ("assistant".into(), markdown.into()),
            ],
            TurnSource::Replica,
        )
        .unwrap();
        assert_eq!(n, 1);
        let id_before = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-rd")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        let n = append_unshared_tail_from(
            &store,
            "grokbot-rd",
            &[
                ("user".into(), "问一下".into()),
                ("assistant".into(), plain.into()),
            ],
            TurnSource::Dom,
        )
        .unwrap();
        assert_eq!(n, 0);
        let (id_after, is_dom, body, count) = store.read(|d| {
            let sess = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-rd")
                .unwrap();
            let m = sess.messages.last().unwrap();
            (
                m.id.clone(),
                message_is_dom_preview(m),
                m.body.clone(),
                sess.messages.len(),
            )
        });
        assert_eq!(count, 2);
        assert_eq!(id_after, id_before);
        assert!(!is_dom);
        assert_eq!(body, markdown);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn self_heal_collapses_adjacent_plain_and_markdown() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-heal-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-heal", "", Some("agent-h"), Some("h")).unwrap();
        store
            .op_append_message(
                "grokbot-heal",
                "user".into(),
                "有没有最优的方案？".into(),
                false,
            )
            .unwrap();
        // Live shape: plain CDP text then markdown replica of the same reply.
        let plain = LIVE_PLAIN;
        let markdown = LIVE_MARKDOWN;
        store
            .op_append_message("grokbot-heal", "assistant".into(), plain.into(), false)
            .unwrap();
        // Tag the first as a window preview (as current builds do).
        let first_id = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-heal")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        replace_message_body(&store, "grokbot-heal", &first_id, plain, Some(true)).unwrap();
        store
            .op_append_message("grokbot-heal", "assistant".into(), markdown.into(), false)
            .unwrap();
        let removed = collapse_adjacent_assistant_dups(&store, "grokbot-heal", true).unwrap();
        assert_eq!(removed, 1);
        let (count, body, is_dom) = store.read(|d| {
            let sess = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-heal")
                .unwrap();
            let m = sess.messages.last().unwrap();
            (
                sess.messages.len(),
                m.body.clone(),
                message_is_dom_preview(m),
            )
        });
        assert_eq!(count, 2);
        assert_eq!(body, markdown);
        assert!(!is_dom);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn self_heal_keeps_distinct_adjacent_replies() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-keep-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-keep", "", Some("agent-k"), Some("k")).unwrap();
        store
            .op_append_message("grokbot-keep", "user".into(), "hi".into(), false)
            .unwrap();
        store
            .op_append_message(
                "grokbot-keep",
                "assistant".into(),
                "不合理，会闪一下".into(),
                false,
            )
            .unwrap();
        store
            .op_append_message(
                "grokbot-keep",
                "assistant".into(),
                "改完会重启 Linger".into(),
                false,
            )
            .unwrap();
        let removed = collapse_adjacent_assistant_dups(&store, "grokbot-keep", true).unwrap();
        assert_eq!(removed, 0);
        let count = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-keep")
                .unwrap()
                .messages
                .len()
        });
        assert_eq!(count, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_prefix_does_not_rewrite_a_different_reply() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-short-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-short", "", Some("agent-s"), Some("s")).unwrap();
        mark_replica_sync(&store, "grokbot-short").unwrap();
        store
            .op_append_message("grokbot-short", "user".into(), "问".into(), false)
            .unwrap();
        store
            .op_append_message("grokbot-short", "assistant".into(), "好的".into(), false)
            .unwrap();
        let longer = "好的，我来看后面这段完全不同的回复内容。";
        assert!(
            last_assistant_matching(&store, "grokbot-short", longer).is_none(),
            "a finished short reply is not the longer one"
        );
        let n = append_unshared_tail(
            &store,
            "grokbot-short",
            &[
                ("user".into(), "问".into()),
                ("assistant".into(), longer.into()),
            ],
        )
        .unwrap();
        assert_eq!(n, 1);
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-short")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(
            bodies,
            vec!["问".to_string(), "好的".to_string(), longer.to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn assistant_image_is_not_replaced_by_its_alt() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-img-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-img", "", Some("agent-i"), Some("i")).unwrap();
        let stored = "![截图](data:image/png;base64,aa)\n\n说明";
        store
            .op_append_message("grokbot-img", "user".into(), "问".into(), false)
            .unwrap();
        store
            .op_append_message("grokbot-img", "assistant".into(), stored.into(), false)
            .unwrap();
        let row = store.read(|d| {
            let m = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-img")
                .unwrap()
                .messages
                .last()
                .unwrap();
            TailRow {
                id: m.id.clone(),
                role: m.role.clone(),
                body: m.body.clone(),
                dom: false,
            }
        });
        let n = refresh_aligned_row(&store, "grokbot-img", &row, "截图说明", TurnSource::Replica)
            .unwrap();
        assert_eq!(n, 0);
        let body = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-img")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .body
                .clone()
        });
        assert_eq!(body, stored);
        assert!(last_assistant_matching(&store, "grokbot-img", "截图说明").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collapse_keeps_longer_preview_when_replica_is_a_prefix() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-longer-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-longer", "", Some("agent-l"), Some("l")).unwrap();
        let replica = "这是一条已经超过二十四个字的窗口回复前缀，用来确认不会被截短。";
        let preview = format!("{replica}，后面还有窗口才看得到的句子。");
        assert!(normalize_for_match(replica).chars().count() >= SELF_HEAL_MIN_PREFIX_CHARS);
        store
            .op_append_message("grokbot-longer", "assistant".into(), replica.into(), false)
            .unwrap();
        store
            .op_append_message("grokbot-longer", "assistant".into(), preview.clone(), false)
            .unwrap();
        let preview_id = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-longer")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        replace_message_body(&store, "grokbot-longer", &preview_id, &preview, Some(true)).unwrap();
        let removed = collapse_adjacent_assistant_dups(&store, "grokbot-longer", true).unwrap();
        assert_eq!(removed, 1);
        let (count, body, is_dom) = store.read(|d| {
            let sess = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-longer")
                .unwrap();
            let m = sess.messages.last().unwrap();
            (sess.messages.len(), m.body.clone(), message_is_dom_preview(m))
        });
        assert_eq!(count, 1);
        assert_eq!(body, preview);
        assert!(is_dom);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn last_assistant_matching_skips_trailing_progress() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-prog-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-prog", "", Some("agent-p"), Some("p")).unwrap();
        let reply = "见 文档 里的说明已经写完了这一整句";
        store
            .op_append_message("grokbot-prog", "assistant".into(), reply.into(), false)
            .unwrap();
        let reply_id = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-prog")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        store
            .op_append_message(
                "grokbot-prog",
                "assistant".into(),
                "⏳ 正在工作".into(),
                false,
            )
            .unwrap();
        let hit = last_assistant_matching(&store, "grokbot-prog", reply).unwrap();
        assert_eq!(hit.0, reply_id);
        assert!(!hit.1);
        assert!(last_assistant_matching(&store, "grokbot-prog", "好的，我来看").is_none());
        drop_trailing_progress(&store, "grokbot-prog", &reply_id);
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-prog")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(bodies, vec![reply.to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_prefix_grows_untagged_replica_in_place() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-grow-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-grow", "", Some("agent-g"), Some("g")).unwrap();
        mark_replica_sync(&store, "grokbot-grow").unwrap();
        let prefix = "这是一条已经超过二十四个字的窗口回复前缀，用来确认会跟着变长。";
        let full = format!("{prefix}后面补上的这句也要写进同一条。");
        assert!(normalize_for_match(prefix).chars().count() >= SELF_HEAL_MIN_PREFIX_CHARS);
        store
            .op_append_message("grokbot-grow", "user".into(), "问".into(), false)
            .unwrap();
        store
            .op_append_message("grokbot-grow", "assistant".into(), prefix.into(), false)
            .unwrap();
        let id_before = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-grow")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        let n = append_unshared_tail(
            &store,
            "grokbot-grow",
            &[
                ("user".into(), "问".into()),
                ("assistant".into(), full.clone()),
            ],
        )
        .unwrap();
        assert_eq!(n, 1);
        let (id_after, body, count) = store.read(|d| {
            let sess = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-grow")
                .unwrap();
            let m = sess.messages.last().unwrap();
            (m.id.clone(), m.body.clone(), sess.messages.len())
        });
        assert_eq!(count, 2);
        assert_eq!(id_after, id_before);
        assert_eq!(body, full);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dom_appends_a_different_assistant_and_skips_the_same_reply() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-domtail-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-domtail", "", Some("agent-dt"), Some("dt")).unwrap();
        mark_replica_sync(&store, "grokbot-domtail").unwrap();
        let first = "这是第一句已经写完的回复，内容和下一句对不上。";
        let other = "窗口里这句是另外一条回复，不该被终稿行吃掉。";
        store
            .op_append_message("grokbot-domtail", "user".into(), "问".into(), false)
            .unwrap();
        store
            .op_append_message("grokbot-domtail", "assistant".into(), first.into(), false)
            .unwrap();
        let n = append_unshared_tail_from(
            &store,
            "grokbot-domtail",
            &[
                ("user".into(), "问".into()),
                ("assistant".into(), other.into()),
            ],
            TurnSource::Dom,
        )
        .unwrap();
        assert_eq!(n, 1);
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-domtail")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(
            bodies,
            vec!["问".to_string(), first.to_string(), other.to_string()]
        );

        let prefix = "这是一条已经超过二十四个字的窗口回复前缀，用来确认不会被截短。";
        let window = format!("{prefix}窗口里又多了一截。");
        store
            .op_append_message("grokbot-domtail", "user".into(), "再问".into(), false)
            .unwrap();
        store
            .op_append_message("grokbot-domtail", "assistant".into(), prefix.into(), false)
            .unwrap();
        let n = append_unshared_tail_from(
            &store,
            "grokbot-domtail",
            &[
                ("user".into(), "问".into()),
                ("assistant".into(), other.into()),
                ("user".into(), "再问".into()),
                ("assistant".into(), window),
            ],
            TurnSource::Dom,
        )
        .unwrap();
        assert_eq!(n, 0);
        let body = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-domtail")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .body
                .clone()
        });
        assert_eq!(body, prefix);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dom_appends_image_alt_without_replacing_the_image() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-domimg-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-domimg", "", Some("agent-di"), Some("di")).unwrap();
        mark_replica_sync(&store, "grokbot-domimg").unwrap();
        let stored = "![截图](data:image/png;base64,aa)\n\n说明";
        store
            .op_append_message("grokbot-domimg", "user".into(), "问".into(), false)
            .unwrap();
        store
            .op_append_message("grokbot-domimg", "assistant".into(), stored.into(), false)
            .unwrap();
        let n = append_unshared_tail_from(
            &store,
            "grokbot-domimg",
            &[
                ("user".into(), "问".into()),
                ("assistant".into(), "截图说明".into()),
            ],
            TurnSource::Dom,
        )
        .unwrap();
        assert_eq!(n, 1);
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-domimg")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(
            bodies,
            vec!["问".to_string(), stored.to_string(), "截图说明".to_string()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_length_is_compared_on_the_live_row() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-live-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-live", "", Some("agent-lv"), Some("lv")).unwrap();
        let short = "这是一条已经超过二十四个字的预览前缀，用来确认不会被截短。";
        let long = format!("{short}后面还有更长的一句。");
        store
            .op_append_message("grokbot-live", "assistant".into(), short.into(), false)
            .unwrap();
        let id = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-live")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        replace_message_body(&store, "grokbot-live", &id, short, Some(true)).unwrap();
        assert!(set_dom_preview_body_if_longer(&store, "grokbot-live", &id, &long).unwrap());
        assert!(!set_dom_preview_body_if_longer(&store, "grokbot-live", &id, short).unwrap());
        let body = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-live")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .body
                .clone()
        });
        assert_eq!(body, long);
        replace_message_body(&store, "grokbot-live", &id, &long, Some(false)).unwrap();
        assert!(!set_dom_preview_body_if_longer(&store, "grokbot-live", &id, &long).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mirror_appends_when_a_final_row_refuses_the_preview_write() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-mswallow-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-mswallow", "", Some("agent-ms"), Some("ms")).unwrap();
        store
            .op_append_message("grokbot-mswallow", "assistant".into(), "好的".into(), false)
            .unwrap();
        let id = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-mswallow")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        let longer = "好的，我来看后面这段完全不同的回复内容。";
        let mut open_msg_id = Some(id.clone());
        let mut open_text = "好的".to_string();
        let mut mirrored = vec!["好的".to_string()];
        let step = ingest_mirror_assistant_text(
            &store,
            "grokbot-mswallow",
            longer,
            true,
            &mut open_msg_id,
            &mut open_text,
            &mut mirrored,
        );
        assert!(matches!(step, MirrorIngest::Stored));
        assert_eq!(open_text, longer);
        assert_ne!(open_msg_id.as_deref(), Some(id.as_str()));
        assert_eq!(mirrored, vec!["好的".to_string(), longer.to_string()]);
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-mswallow")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(bodies, vec!["好的".to_string(), longer.to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mirror_grows_a_preview_and_journal_overwrites() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-mgrow-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-mgrow", "", Some("agent-mg"), Some("mg")).unwrap();
        let prefix = "见 文档 里的说明";
        let grown = "见 文档 里的说明，后面又长出来一句。";
        store
            .op_append_message("grokbot-mgrow", "assistant".into(), prefix.into(), false)
            .unwrap();
        let id = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-mgrow")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        replace_message_body(&store, "grokbot-mgrow", &id, prefix, Some(true)).unwrap();
        let mut open_msg_id = Some(id.clone());
        let mut open_text = prefix.to_string();
        let mut mirrored = vec![prefix.to_string()];
        let step = ingest_mirror_assistant_text(
            &store,
            "grokbot-mgrow",
            grown,
            true,
            &mut open_msg_id,
            &mut open_text,
            &mut mirrored,
        );
        assert!(matches!(step, MirrorIngest::Stored));
        assert_eq!(open_msg_id.as_deref(), Some(id.as_str()));
        assert_eq!(open_text, grown);
        let (count, body, is_dom) = store.read(|d| {
            let sess = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-mgrow")
                .unwrap();
            let m = sess.messages.last().unwrap();
            (sess.messages.len(), m.body.clone(), message_is_dom_preview(m))
        });
        assert_eq!(count, 1);
        assert_eq!(body, grown);
        assert!(is_dom);

        let mut open_msg_id = Some(id.clone());
        let mut open_text = grown.to_string();
        let mut mirrored = vec![grown.to_string()];
        let journal = format!("{grown}期刊又补了一句。");
        let step = ingest_mirror_assistant_text(
            &store,
            "grokbot-mgrow",
            &journal,
            false,
            &mut open_msg_id,
            &mut open_text,
            &mut mirrored,
        );
        assert!(matches!(step, MirrorIngest::Stored));
        let (count, body, is_dom) = store.read(|d| {
            let sess = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-mgrow")
                .unwrap();
            let m = sess.messages.last().unwrap();
            (sess.messages.len(), m.body.clone(), message_is_dom_preview(m))
        });
        assert_eq!(count, 1);
        assert_eq!(body, journal);
        assert!(is_dom);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_user_prefix_is_not_appended_again() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-userpre-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-userpre", "", Some("agent-up"), Some("up")).unwrap();
        let q = "这是一条已经超过二十四个字的用户提问，用来确认不会再追加一条。";
        let longer = format!("{q}后面又补了一小段。");
        assert!(normalize_for_match(q).chars().count() >= SELF_HEAL_MIN_PREFIX_CHARS);
        store
            .op_append_message("grokbot-userpre", "user".into(), q.into(), false)
            .unwrap();
        let n = append_unshared_tail(
            &store,
            "grokbot-userpre",
            &[("user".into(), longer)],
        )
        .unwrap();
        assert_eq!(n, 0);
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-userpre")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(bodies, vec![q.to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_row_decides_whether_a_shorter_replica_is_missing() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-livemiss-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-livemiss", "", Some("agent-lm"), Some("lm")).unwrap();
        let prefix = "这是一条已经超过二十四个字的窗口回复前缀，用来确认不会被截短。";
        let full = format!("{prefix}后面还有更长的一句。");
        store
            .op_append_message("grokbot-livemiss", "assistant".into(), full.clone(), false)
            .unwrap();
        let row = store.read(|d| {
            let m = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-livemiss")
                .unwrap()
                .messages
                .last()
                .unwrap();
            TailRow {
                id: m.id.clone(),
                role: m.role.clone(),
                body: m.body.clone(),
                dom: false,
            }
        });
        assert!(!live_replica_still_short(
            &store, "grokbot-livemiss", &row, prefix
        ));
        assert!(live_body_covers(&store, "grokbot-livemiss", &row.id, prefix));
        replace_message_body(&store, "grokbot-livemiss", &row.id, prefix, None).unwrap();
        assert!(live_replica_still_short(
            &store, "grokbot-livemiss", &row, &full
        ));
        assert!(!live_body_covers(
            &store, "grokbot-livemiss", &row.id, &full
        ));
        store
            .op_append_message("grokbot-livemiss", "user".into(), prefix.into(), false)
            .unwrap();
        let user = store.read(|d| {
            let m = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-livemiss")
                .unwrap()
                .messages
                .last()
                .unwrap();
            TailRow {
                id: m.id.clone(),
                role: m.role.clone(),
                body: m.body.clone(),
                dom: false,
            }
        });
        assert!(!live_replica_still_short(
            &store, "grokbot-livemiss", &user, &full
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_preview_snapshot_does_not_shorten_the_live_body() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-stale-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-stale", "", Some("agent-st"), Some("st")).unwrap();
        let prefix = "这是一条已经超过二十四个字的预览前缀，用来确认不会被截短。";
        let mid = format!("{prefix}中间又长出一截。");
        let full = format!("{mid}最后又补上了一句。");
        store
            .op_append_message("grokbot-stale", "assistant".into(), full.clone(), false)
            .unwrap();
        let id = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-stale")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        replace_message_body(&store, "grokbot-stale", &id, &full, Some(true)).unwrap();
        let mut open_msg_id = Some(id.clone());
        let mut open_text = prefix.to_string();
        let mut mirrored = vec![prefix.to_string()];
        let step = ingest_mirror_assistant_text(
            &store,
            "grokbot-stale",
            &mid,
            true,
            &mut open_msg_id,
            &mut open_text,
            &mut mirrored,
        );
        assert!(matches!(step, MirrorIngest::Stored));
        assert_eq!(open_text, full);
        let (count, body) = store.read(|d| {
            let sess = d
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-stale")
                .unwrap();
            (sess.messages.len(), sess.messages.last().unwrap().body.clone())
        });
        assert_eq!(count, 1);
        assert_eq!(body, full);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn skipped_reply_drops_trailing_progress() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-skipprog-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-skipprog", "", Some("agent-sp"), Some("sp")).unwrap();
        let reply = "见 文档 里的说明已经写完了这一整句";
        store
            .op_append_message("grokbot-skipprog", "assistant".into(), reply.into(), false)
            .unwrap();
        let reply_id = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-skipprog")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        let progress = format_progress_body("正在工作");
        store
            .op_append_message("grokbot-skipprog", "assistant".into(), progress.clone(), false)
            .unwrap();
        let progress_id = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-skipprog")
                .unwrap()
                .messages
                .last()
                .unwrap()
                .id
                .clone()
        });
        let mut open_msg_id = Some(progress_id);
        let mut open_text = progress;
        assert!(settle_skipped_reply(
            &store,
            "grokbot-skipprog",
            reply,
            &mut open_msg_id,
            &mut open_text,
        ));
        assert_eq!(open_text, reply);
        assert_eq!(open_msg_id.as_deref(), Some(reply_id.as_str()));
        let bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-skipprog")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(bodies, vec![reply.to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn adopt_reuses_row_and_imports_only_when_empty() {
        let dir = std::env::temp_dir().join(format!(
            "linger-grokbot-adopt-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = crate::store::Store::load(dir.clone());
        seed_session(&store, "grokbot-hist", "", Some("agent-hist"), Some("hist")).unwrap();
        store
            .op_append_message("grokbot-hist", "user".into(), "already".into(), false)
            .unwrap();
        let reused = adopt_agent_session(
            &store,
            "",
            "agent-hist",
            "hist",
            &[("user".into(), "should-not".into())],
            None,
        )
        .unwrap();
        assert_eq!(reused, "grokbot-hist");
        let again = adopt_agent_session(
            &store,
            "C:/tmp/ws",
            "agent-hist",
            "hist",
            &[("user".into(), "should-not".into())],
            None,
        )
        .unwrap();
        assert_eq!(again, "grokbot-hist");
        let hist_bodies: Vec<String> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-hist")
                .unwrap()
                .messages
                .iter()
                .map(|m| m.body.clone())
                .collect()
        });
        assert_eq!(hist_bodies, vec!["already".to_string()]);
        let synced = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-hist")
                .unwrap()
                .extra
                .get(EXTRA_REPLICA_SYNC)
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });
        assert!(!synced);
        let workspace = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-hist")
                .unwrap()
                .workspace
                .clone()
        });
        assert_eq!(workspace.as_deref(), Some("C:/tmp/ws"));

        seed_session(
            &store,
            "grokbot-blank",
            "",
            Some("agent-blank"),
            Some("blank"),
        )
        .unwrap();
        let blank = adopt_agent_session(
            &store,
            "",
            "agent-blank",
            "blank",
            &[
                ("user".into(), "hello".into()),
                ("assistant".into(), "world".into()),
            ],
            None,
        )
        .unwrap();
        assert_eq!(blank, "grokbot-blank");
        let blank_turns: Vec<(String, String)> = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-blank")
                .unwrap()
                .messages
                .iter()
                .map(|m| (m.role.clone(), m.body.clone()))
                .collect()
        });
        assert_eq!(
            blank_turns,
            vec![
                ("user".into(), "hello".into()),
                ("assistant".into(), "world".into()),
            ]
        );
        let blank_synced = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == "grokbot-blank")
                .unwrap()
                .extra
                .get(EXTRA_REPLICA_SYNC)
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });
        assert!(blank_synced);

        let created = adopt_agent_session(
            &store,
            "",
            "agent-new",
            "new",
            &[("assistant".into(), "hi".into())],
            None,
        )
        .unwrap();
        assert_ne!(created, "grokbot-blank");
        assert!(is_grok_bot_id(&created));
        let active = store.read(|d| d.sessions.active_session_id.clone());
        assert_eq!(active.as_deref(), Some(created.as_str()));
        let rows = store.read(|d| d.sessions.sessions.len());
        assert_eq!(rows, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
