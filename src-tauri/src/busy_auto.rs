//! 自动回复按会话存：每一场自己的开关、这句话、时长和发送前等待。
//!
//! 定时器在桌面进程里。桌面和手机改的是同一场的同一份记录。
//! 不写 `autoReplySessions`，避免和桌面固定句托管各发一次。
//! 旧文件里的全局 `enabled` / `note` 仍能读出来，但不再决定要不要代回。

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tauri::{AppHandle, Emitter, Manager};

use crate::store::{now_ms, Settings, Store};
use crate::wait::WaitState;

pub const DEFAULT_NOTE: &str = "我这会儿不在。顺着你现在的做法做下去；要删数据、发版、提交推送、花钱，或有两个方案要选的时候，停下来等我。";
const DEFAULT_MAX_COUNT: u32 = 3;
const MAX_COUNT_LIMIT: u32 = 99;
const PUSH_LINE: usize = 80;
const NOTICE_LINE: usize = 160;
/// 重启后队列还在内存里，过点的 pending 先等桥把等待送回来，超过这段再叫人。
const RESTORE_GRACE_MS: i64 = 30_000;

thread_local! {
    static STAMP: Cell<bool> = const { Cell::new(false) };
}

pub struct StampGuard;

impl Drop for StampGuard {
    fn drop(&mut self) {
        STAMP.with(|cell| cell.set(false));
    }
}

/// 下一次 `resolve_and_append` 成功落盘的用户消息打上 `busyAuto`。
pub fn stamp_next_reply() -> StampGuard {
    STAMP.with(|cell| cell.set(true));
    StampGuard
}

pub fn stamp_wanted() -> bool {
    STAMP.with(|cell| cell.get())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BusyPending {
    pub session_id: String,
    pub request_id: String,
    pub assistant_id: String,
    pub fire_at: i64,
}

impl Default for BusyPending {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            request_id: String::new(),
            assistant_id: String::new(),
            fire_at: 0,
        }
    }
}

/// 一场会话自己的自动回复。缺 `delayMs` 时是 2 秒，不是 0。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionBusy {
    pub enabled: bool,
    /// 0 = 直到手动关。其余是绝对时间戳（毫秒）。
    pub until_ms: i64,
    /// 打开时选的档：0 直到关掉，30 / 60 / 120。到点或关掉后归零。
    pub minutes: i64,
    pub note: String,
    #[serde(default = "default_session_delay_ms")]
    pub delay_ms: f64,
    /// 这一场最多代回几次。缺字段时是 3。0 是不限，1 到 99 是有限次数。
    #[serde(default = "default_session_max_count")]
    pub max_count: u32,
}

impl Default for SessionBusy {
    fn default() -> Self {
        Self {
            enabled: false,
            until_ms: 0,
            minutes: 0,
            note: String::new(),
            delay_ms: 2000.0,
            max_count: DEFAULT_MAX_COUNT,
        }
    }
}

fn default_session_delay_ms() -> f64 {
    2000.0
}

fn default_session_max_count() -> u32 {
    DEFAULT_MAX_COUNT
}

/// 0 是不限。大于 99 的旧值收成 99。缺字段由 serde 填 3，不会进到这里。
fn stored_max(raw: u32) -> u32 {
    if raw > MAX_COUNT_LIMIT {
        MAX_COUNT_LIMIT
    } else {
        raw
    }
}

fn clamp_max_count(raw: i64) -> u32 {
    if raw <= 0 {
        0
    } else if raw > MAX_COUNT_LIMIT as i64 {
        MAX_COUNT_LIMIT
    } else {
        raw as u32
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BusyAuto {
    /// 旧的全局开关。新逻辑不读它。留下是为了旧 settings.json 还能读。
    pub enabled: bool,
    /// 旧的全局到点时间。新逻辑不读它。
    pub until_ms: i64,
    /// 旧的全局时长档。新逻辑不读它。
    pub minutes: i64,
    /// 旧的全局那句话。新逻辑不读它。界面可以把空场次的输入框预填成它。
    pub note: String,
    /// 旧的「这场别代回」。新逻辑不读它。
    pub skip_session_ids: Vec<String>,
    pub draft_session_ids: Vec<String>,
    /// `sessionId -> { used, lastAssistantId }`
    pub sent: Map<String, Value>,
    pub pending: Vec<BusyPending>,
    /// `sessionId -> SessionBusy`
    pub sessions: BTreeMap<String, SessionBusy>,
}

impl Default for BusyAuto {
    fn default() -> Self {
        Self {
            enabled: false,
            until_ms: 0,
            minutes: 0,
            note: String::new(),
            skip_session_ids: Vec::new(),
            draft_session_ids: Vec::new(),
            sent: Map::new(),
            pending: Vec::new(),
            sessions: BTreeMap::new(),
        }
    }
}

impl BusyAuto {
    pub fn forget(&mut self, session_id: &str) {
        self.skip_session_ids.retain(|id| id != session_id);
        self.draft_session_ids.retain(|id| id != session_id);
        self.sent.remove(session_id);
        self.pending.retain(|item| item.session_id != session_id);
        self.sessions.remove(session_id);
    }

    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    /// 到点的场次关掉，并拿走这些场次还没发出的 pending。别的场次不动。
    fn take_if_expired(&mut self, now: i64) -> Vec<BusyPending> {
        let mut ids = Vec::new();
        for (id, session) in self.sessions.iter_mut() {
            if session.enabled && expired(session.until_ms, now) {
                session.enabled = false;
                session.minutes = 0;
                ids.push(id.clone());
            }
        }
        take_pending_ids(&mut self.pending, &ids)
    }
}

/// 这一场开着，并且还没到点。`until_ms == 0` 是直到手动关。
pub fn session_live(auto: &BusyAuto, session_id: &str, now: i64) -> bool {
    auto.sessions
        .get(session_id)
        .map(|session| session.enabled && !expired(session.until_ms, now))
        .unwrap_or(false)
}

pub fn session_delay_ms(auto: &BusyAuto, session_id: &str) -> i64 {
    delay_ms(
        auto.sessions
            .get(session_id)
            .map(|session| session.delay_ms)
            .unwrap_or(2000.0),
    )
}

fn take_pending_ids(pending: &mut Vec<BusyPending>, ids: &[String]) -> Vec<BusyPending> {
    let mut taken = Vec::new();
    if ids.is_empty() {
        return taken;
    }
    pending.retain(|item| {
        if ids.iter().any(|id| id == &item.session_id) {
            taken.push(item.clone());
            false
        } else {
            true
        }
    });
    taken
}

impl Settings {
    /// 旧桌面整份保存不认识这个字段，缺省会把它关掉。已经在用的留下。
    /// 只带着旧全局开关、没有 `sessions` 的保存，也不能把各场的记录抹掉。
    pub fn keep_busy_auto(&mut self, current: &Settings) {
        if self.busy_auto.is_default() && !current.busy_auto.is_default() {
            self.busy_auto = current.busy_auto.clone();
            return;
        }
        if self.busy_auto.sessions.is_empty() && !current.busy_auto.sessions.is_empty() {
            self.busy_auto.sessions = current.busy_auto.sessions.clone();
        }
    }
}

/// 和桌面 `lingerAutoReplyDelayMs` 同一套。存储缺省 2000 保持 2000。
pub fn delay_ms(raw: f64) -> i64 {
    if !raw.is_finite() {
        return 3000;
    }
    let mut ms = raw.floor() as i64;
    if ms < 0 {
        ms = 0;
    }
    if ms > 60_000 {
        ms = 60_000;
    }
    if ms == 600 {
        return 3000;
    }
    ms
}

pub fn effective_note(note: &str) -> String {
    let trimmed = note.trim();
    let source = if trimmed.is_empty() { DEFAULT_NOTE } else { trimmed };
    source.chars().take(80).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    pub enabled: bool,
    pub until_ms: i64,
    pub now_ms: i64,
    pub skipped: bool,
    pub draft: bool,
    pub fixed_auto: bool,
    pub outbox: usize,
    pub flushed_outbox: bool,
    pub enqueued: bool,
    pub grok_bot: bool,
    pub images: usize,
    pub assistant_id: String,
    pub last_assistant_id: String,
    pub used: u32,
    pub max_count: u32,
    pub wait_message: String,
    pub bubble: String,
    pub note: String,
}

impl Gate {
    fn open(message: &str) -> Self {
        Self {
            enabled: true,
            until_ms: 0,
            now_ms: 1,
            skipped: false,
            draft: false,
            fixed_auto: false,
            outbox: 0,
            flushed_outbox: false,
            enqueued: true,
            grok_bot: false,
            images: 0,
            assistant_id: "a1".into(),
            last_assistant_id: String::new(),
            used: 0,
            max_count: DEFAULT_MAX_COUNT,
            wait_message: message.into(),
            bubble: String::new(),
            note: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Reply { note: String },
    Hold,
}

pub fn decide(gate: &Gate) -> Verdict {
    if !gate.enqueued || gate.grok_bot || !gate.enabled || expired(gate.until_ms, gate.now_ms) {
        return Verdict::Hold;
    }
    if gate.skipped || gate.draft || gate.fixed_auto || gate.outbox > 0 || gate.flushed_outbox {
        return Verdict::Hold;
    }
    if gate.wait_message.trim().is_empty() {
        return Verdict::Hold;
    }
    if stuck(&gate.assistant_id, &gate.last_assistant_id) {
        return Verdict::Hold;
    }
    let cap = stored_max(gate.max_count);
    if cap > 0 && gate.used >= cap {
        return Verdict::Hold;
    }
    if gate.images > 0 {
        return Verdict::Hold;
    }
    Verdict::Reply {
        note: effective_note(&gate.note),
    }
}

fn expired(until_ms: i64, now_ms: i64) -> bool {
    until_ms > 0 && now_ms >= until_ms
}

fn stuck(assistant_id: &str, last_assistant_id: &str) -> bool {
    if assistant_id.is_empty() && last_assistant_id.is_empty() {
        return true;
    }
    !assistant_id.is_empty() && assistant_id == last_assistant_id
}

pub fn you_decide_line(message: &str) -> String {
    let line = message.lines().next().unwrap_or("").trim();
    let line: String = line.chars().take(PUSH_LINE).collect();
    format!("要你定：{line}")
}

fn used_of(sent: &Map<String, Value>, session_id: &str) -> (u32, String) {
    let Some(entry) = sent.get(session_id) else {
        return (0, String::new());
    };
    let used = entry.get("used").and_then(Value::as_u64).unwrap_or(0) as u32;
    let id = entry
        .get("lastAssistantId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    (used, id)
}

fn fixed_auto(settings: &Settings, session_id: &str) -> bool {
    if !crate::session_autonomy_runtime::automatic_allowed(session_id){return true;}
    settings
        .auto_reply_sessions
        .get(session_id)
        .and_then(|entry| entry.get("enabled"))
        .and_then(Value::as_bool)
        == Some(true)
}

pub(crate) fn disable_for_closed_chat(store: &Store, session_id: &str) -> Result<(), String> {
    let needs_update = store.read(|data| {
        data.settings.busy_auto.sessions.get(session_id).is_some_and(|entry| entry.enabled)
            || data.settings.auto_reply_sessions.get(session_id).is_some_and(|entry| entry["enabled"] == true)
            || data.settings.busy_auto.pending.iter().any(|item| item.session_id == session_id)
    });
    if !needs_update { return Ok(()); }
    store.mutate_settings(|settings| {
        if let Some(entry) = settings.busy_auto.sessions.get_mut(session_id) { entry.enabled = false; }
        if let Some(entry) = settings.auto_reply_sessions.get_mut(session_id) { entry["enabled"] = json!(false); }
        settings.busy_auto.pending.retain(|item| item.session_id != session_id);
    })
}

fn platform_of(store: &Store, session_id: &str) -> String {
    store
        .read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == session_id)
                .and_then(|session| session.extra.get("platform"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })
}

fn bubble_of(store: &Store, session_id: &str, assistant_id: &str) -> (String, String) {
    store.read(|data| {
        let Some(session) = data.sessions.sessions.iter().find(|session| session.id == session_id) else {
            return (String::new(), String::new());
        };
        if !assistant_id.is_empty() {
            if let Some(message) = session.messages.iter().find(|message| message.id == assistant_id) {
                return (message.id.clone(), message.body.clone());
            }
        }
        session
            .messages
            .iter()
            .rev()
            .find(|message| message.role == "assistant")
            .map(|message| (message.id.clone(), message.body.clone()))
            .unwrap_or_default()
    })
}

fn resolve_assistant_id(explicit: Option<&str>, fallback_id: &str) -> String {
    explicit
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(fallback_id)
        .to_string()
}

struct Prepared {
    gate: Gate,
    note: String,
}

fn prepare(
    store: &Store,
    session_id: &str,
    request_id: &str,
    message: &str,
    images: usize,
    assistant_hint: Option<&str>,
    flushed_outbox: bool,
    outbox: usize,
    enqueued: bool,
) -> Prepared {
    let (auto, fixed) = store.read(|data| {
        (
            data.settings.busy_auto.clone(),
            fixed_auto(&data.settings, session_id),
        )
    });
    let _ = request_id;
    let session = auto
        .sessions
        .get(session_id)
        .cloned()
        .unwrap_or_default();
    let (fallback_id, bubble) = bubble_of(store, session_id, assistant_hint.unwrap_or(""));
    let assistant_id = resolve_assistant_id(assistant_hint, &fallback_id);
    let (used, last_id) = used_of(&auto.sent, session_id);
    let gate = Gate {
        enabled: session.enabled,
        until_ms: session.until_ms,
        now_ms: now_ms(),
        skipped: false,
        draft: auto.draft_session_ids.iter().any(|id| id == session_id),
        fixed_auto: fixed,
        outbox,
        flushed_outbox,
        enqueued,
        grok_bot: platform_of(store, session_id) == "grok-bot",
        images,
        assistant_id,
        last_assistant_id: last_id,
        used,
        max_count: stored_max(session.max_count),
        wait_message: message.to_string(),
        bubble,
        note: session.note.clone(),
    };
    let note = effective_note(&session.note);
    Prepared { gate, note }
}

/// 入队之后调用。返回 true 表示这一轮代回，调用方不要推送、不要响、不要弹。
/// pending 在返回之前落盘。同一场只留这一条，旧的不补推。
pub fn on_wait_enqueued(
    app: &AppHandle,
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    request_id: &str,
    message: &str,
    images: usize,
    assistant_id: Option<&str>,
    flushed_outbox: bool,
) -> bool {
    if crate::platforms::chatgpt_lifecycle::guard_cached(store, session_id).is_err() {
        return false;
    }
    match install_reply(
        Some(app),
        store,
        wait,
        session_id,
        request_id,
        message,
        images,
        assistant_id,
        flushed_outbox,
    ) {
        Ok(InstallReply::Fresh(fire_at)) => {
            schedule(app.clone(), fire_at);
            true
        }
        // 同一条等待已经在倒计时。再排一次会把 fire_at 推后，也会再响一次。
        Ok(InstallReply::Kept) => true,
        Ok(InstallReply::No) | Err(_) => false,
    }
}

enum InstallReply {
    Fresh(i64),
    Kept,
    No,
}

/// 锁外的 `decide` 可能已经被另一次改次数盖过。落盘前用当前设置再看一次。
fn cap_still_allows(settings: &Settings, session_id: &str, assistant_id: &str) -> bool {
    let auto = &settings.busy_auto;
    if !session_live(auto, session_id, now_ms()) {
        return false;
    }
    if auto.draft_session_ids.iter().any(|id| id == session_id) || fixed_auto(settings, session_id) {
        return false;
    }
    let (used, last_id) = used_of(&auto.sent, session_id);
    if stuck(assistant_id, &last_id) {
        return false;
    }
    let cap = auto
        .sessions
        .get(session_id)
        .map(|session| stored_max(session.max_count))
        .unwrap_or(DEFAULT_MAX_COUNT);
    cap == 0 || used < cap
}

/// 决定代回就把 pending 落盘。同一条等待已经在倒计时时保持原来的 `fire_at`。
/// 写失败把错误交回去，不当成「没装上」再返回成功。
fn install_reply(
    app: Option<&AppHandle>,
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    request_id: &str,
    message: &str,
    images: usize,
    assistant_id: Option<&str>,
    flushed_outbox: bool,
) -> Result<InstallReply, String> {
    if !wait.pending_request_ids(session_id).iter().any(|id| id == request_id) {
        return Ok(InstallReply::No);
    }
    let outbox = app
        .and_then(|handle| handle.try_state::<crate::mobile::MobileState>())
        .map(|mobile| mobile.outbox_len(session_id))
        .unwrap_or(0);
    let prepared = prepare(
        store,
        session_id,
        request_id,
        message,
        images,
        assistant_id,
        flushed_outbox,
        outbox,
        true,
    );
    let Verdict::Reply { note: _ } = decide(&prepared.gate) else {
        return Ok(InstallReply::No);
    };
    let assistant = prepared.gate.assistant_id.clone();
    store.mutate_settings(|settings| {
        if let Some(_existing) = settings.busy_auto.pending.iter().find(|item| {
            item.session_id == session_id && item.request_id == request_id
        }) {
            return InstallReply::Kept;
        }
        if !cap_still_allows(settings, session_id, &assistant) {
            return InstallReply::No;
        }
        let fire_at = now_ms() + session_delay_ms(&settings.busy_auto, session_id);
        install_pending(
            &mut settings.busy_auto.pending,
            BusyPending {
                session_id: session_id.to_string(),
                request_id: request_id.to_string(),
                assistant_id: assistant,
                fire_at,
            },
        );
        InstallReply::Fresh(fire_at)
    })
}

pub fn resume(app: AppHandle) {
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    let taken = store
        .mutate_settings(|settings| take_shutdown(&mut settings.busy_auto, now_ms()))
        .unwrap_or_default();
    for item in taken {
        let message = notice_message(&wait, &store, &item.session_id);
        call_person(&app, &store, &item.session_id, &message, false);
    }
    let pending = store.read(|data| data.settings.busy_auto.pending.clone());
    let now = now_ms();
    let (due, later) = partition_pending(&pending, now);
    for item in &later {
        schedule(app.clone(), item.fire_at);
    }
    if !due.is_empty() {
        fire(&app);
    }
    // 开关开着时，已经排着的等待也补上倒计时。正文不再过滤，旧的「没问要不要继续」不会自己再来一次。
    arm_fronts(&store, &wait, Some(&app), true);
    let untils = store.read(|data| {
        let mut untils = Vec::new();
        for session in data.settings.busy_auto.sessions.values() {
            if session.enabled && session.until_ms > now && !untils.contains(&session.until_ms) {
                untils.push(session.until_ms);
            }
        }
        untils
    });
    for until in untils {
        schedule_expiry(app.clone(), until);
    }
}

pub fn skip(store: &Store, session_id: &str, request_id: &str) -> bool {
    store
        .mutate_settings(|settings| {
            let before = settings.busy_auto.pending.len();
            settings.busy_auto.pending.retain(|item| {
                !(item.session_id == session_id && item.request_id == request_id)
            });
            settings.busy_auto.pending.len() != before
        })
        .unwrap_or(false)
}

pub fn apply_phone(store: &Store, wait: &WaitState, app: Option<&AppHandle>, body: &Value) -> Result<Value, String> {
    let _activity = body["sessionId"].as_str().filter(|id| !id.is_empty())
        .map(|id| {
            crate::session_list::guard_visible(store, id)?;
            store.reserve_reply(id, None)
        }).transpose()?;
    if body.get("enabled").and_then(Value::as_bool) == Some(true) {
        if let Some(session) = body.get("sessionId").and_then(Value::as_str) {
            if !crate::session_autonomy_runtime::automatic_allowed(session) {
                return Err("autonomy_auto_reply_not_ready".into());
            }
        }
    }
    if let (Some(session_id), Some(request_id)) = (
        body.get("sessionId").and_then(Value::as_str).filter(|id| !id.is_empty()),
        body.get("skipRequestId").and_then(Value::as_str).filter(|id| !id.is_empty()),
    ) {
        let _ = skip(store, session_id, request_id);
    }
    let now = now_ms();
    let (turned_on, next_fire, until, arm_after) = store.mutate_settings(|settings| {
        let auto = &mut settings.busy_auto;
        // 草稿是「这会儿正在打字」，不是开关。带了名单就整份换上。
        if let Some(ids) = body.get("draftSessionIds").and_then(Value::as_array) {
            auto.draft_session_ids.clear();
            for id in ids {
                let Some(id) = id.as_str().filter(|id| !id.is_empty()) else {
                    continue;
                };
                if !auto.draft_session_ids.iter().any(|item| item == id) {
                    auto.draft_session_ids.push(id.to_string());
                }
            }
        }
        if let Some(id) = body.get("draftSessionId").and_then(Value::as_str).filter(|id| !id.is_empty()) {
            let seq = body.get("draftSeq").and_then(Value::as_u64).unwrap_or(0);
            if accept_draft_seq(id, seq) {
                let on = body.get("draft").and_then(Value::as_bool).unwrap_or(false);
                if on {
                    if !auto.draft_session_ids.iter().any(|item| item == id) {
                        auto.draft_session_ids.push(id.to_string());
                    }
                } else {
                    auto.draft_session_ids.retain(|item| item != id);
                }
            }
        }
        let Some(session_id) = body.get("sessionId").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
            return (false, None, 0, false);
        };
        let touches = body.get("enabled").is_some()
            || body.get("note").is_some()
            || body.get("minutes").is_some()
            || body.get("untilManual").is_some()
            || body_delay_ms(body).is_some()
            || body_max_count(body).is_some();
        if !touches {
            return (false, None, 0, false);
        }
        let session_id = session_id.to_string();
        let was = auto
            .sessions
            .get(&session_id)
            .map(|session| session.enabled)
            .unwrap_or(false);
        let (turned_on, next_fire, until, disable, max_changed, raised) = {
            let session = auto.sessions.entry(session_id.clone()).or_default();
            if let Some(enabled) = body.get("enabled").and_then(Value::as_bool) {
                session.enabled = enabled;
                if !enabled {
                    session.minutes = 0;
                    session.until_ms = 0;
                }
            }
            if let Some(minutes) = body.get("minutes").and_then(Value::as_i64) {
                if session.enabled {
                    session.minutes = if minutes <= 0 { 0 } else { minutes };
                    session.until_ms = if minutes <= 0 { 0 } else { now + minutes * 60_000 };
                }
            }
            if body.get("untilManual").and_then(Value::as_bool) == Some(true) && session.enabled {
                session.until_ms = 0;
                session.minutes = 0;
            }
            if let Some(note) = body.get("note").and_then(Value::as_str) {
                session.note = note.trim().chars().take(80).collect();
            }
            let mut next_fire = None;
            if let Some(raw) = body_delay_ms(body) {
                let next = delay_ms(raw);
                if delay_ms(session.delay_ms) != next {
                    session.delay_ms = next as f64;
                    next_fire = Some(now.saturating_add(next));
                }
            }
            let mut max_changed = false;
            let mut raised = false;
            if let Some(next) = body_max_count(body) {
                if session.max_count != next {
                    let old_cap = stored_max(session.max_count);
                    let new_cap = stored_max(next);
                    // 只有放宽才补上还没倒计时的那条。从「不限」收成有限次数不算放宽。
                    raised = new_cap == 0 || (old_cap != 0 && new_cap > old_cap);
                    session.max_count = next;
                    max_changed = true;
                }
            }
            let turned_on = session.enabled && !was;
            let until = if session.enabled { session.until_ms } else { 0 };
            let disable = !session.enabled && was;
            (turned_on, next_fire, until, disable, max_changed, raised)
        };
        if turned_on {
            auto.sent.remove(&session_id);
            auto.pending.retain(|item| item.session_id != session_id);
        } else if disable {
            auto.pending.retain(|item| item.session_id != session_id);
        }
        let live = session_live(auto, &session_id, now);
        let under_cap = auto
            .sessions
            .get(&session_id)
            .map(|session| {
                let cap = stored_max(session.max_count);
                cap == 0 || used_of(&auto.sent, &session_id).0 < cap
            })
            .unwrap_or(false);
        if max_changed && live && !turned_on && !disable && !under_cap {
            auto.pending.retain(|item| item.session_id != session_id);
        }
        if let Some(at) = next_fire {
            for item in &mut auto.pending {
                if item.session_id == session_id {
                    item.fire_at = at;
                }
            }
        }
        let arm_after = raised && live && !turned_on && !disable && under_cap;
        (turned_on, next_fire, until, arm_after)
    })?;
    if turned_on {
        arm_existing(store, wait, app);
    }
    if arm_after || (!turned_on && body.get("enabled").and_then(Value::as_bool) == Some(true)) {
        arm_session_front(
            store,
            wait,
            app,
            body.get("sessionId").and_then(Value::as_str).unwrap_or(""),
        )?;
    }
    if let (Some(app), Some(fire_at)) = (app, next_fire) {
        schedule(app.clone(), fire_at);
    }
    if let Some(app) = app {
        if until > now_ms() {
            schedule_expiry(app.clone(), until);
        }
    }
    crate::bridge::request_state_push();
    Ok(busy_auto_value(store))
}

/// `delaySeconds` 是 0–60 的整数秒。`delayMs` 走和桌面同一套夹取。缺字段时不改。
fn body_delay_ms(body: &Value) -> Option<f64> {
    if let Some(seconds) = body.get("delaySeconds").and_then(Value::as_f64) {
        let mut n = seconds.floor() as i64;
        if n < 0 {
            n = 0;
        }
        if n > 60 {
            n = 60;
        }
        return Some((n * 1000) as f64);
    }
    body.get("delayMs").and_then(Value::as_f64)
}

/// `maxCount` 收成 0 到 99。0 是不限。缺字段或不是数字时不改。
fn body_max_count(body: &Value) -> Option<u32> {
    let raw = body.get("maxCount")?.as_f64()?;
    if !raw.is_finite() {
        return None;
    }
    Some(clamp_max_count(raw.floor() as i64))
}

fn busy_auto_value(store: &Store) -> Value {
    store.read(|data| serde_json::to_value(&data.settings.busy_auto).unwrap_or(Value::Null))
}

fn arm_existing(store: &Store, wait: &WaitState, app: Option<&AppHandle>) {
    let Some(app) = app else {
        return;
    };
    arm_fronts(store, wait, Some(app), false);
}

/// 这场队首还没有倒计时时排上。已经在倒计时的不动。
fn arm_session_front(
    store: &Store,
    wait: &WaitState,
    app: Option<&AppHandle>,
    session_id: &str,
) -> Result<(), String> {
    let Some(front) = wait.busy_auto_front(session_id) else {
        return Ok(());
    };
    let already = store.read(|data| {
        data.settings.busy_auto.pending.iter().any(|item| {
            item.session_id == session_id && item.request_id == front.request_id
        })
    });
    if already {
        return Ok(());
    }
    if let InstallReply::Fresh(fire_at) = install_reply(
        app,
        store,
        wait,
        session_id,
        &front.request_id,
        &front.message,
        front.images,
        None,
        false,
    )? {
        if let Some(app) = app {
            schedule(app.clone(), fire_at);
        }
    }
    Ok(())
}

/// 给队列里还没有倒计时的等待排上。挂起的也排：通道回来之前先等着，不在挂起时发。
fn arm_fronts(store: &Store, wait: &WaitState, app: Option<&AppHandle>, skip_pending: bool) {
    let pending = if skip_pending {
        store.read(|data| data.settings.busy_auto.pending.clone())
    } else {
        Vec::new()
    };
    let fronts: Vec<_> = wait
        .queued_waits()
        .into_iter()
        .map(|item| (item.session_id, item.request_id))
        .collect();
    for (session_id, request_id) in fronts {
        if pending
            .iter()
            .any(|item| item.session_id == session_id && item.request_id == request_id)
        {
            continue;
        }
        let Some(front) = wait.busy_auto_front(&session_id) else {
            continue;
        };
        if front.request_id != request_id {
            continue;
        }
        let Ok(InstallReply::Fresh(fire_at)) = install_reply(
            app,
            store,
            wait,
            &session_id,
            &front.request_id,
            &front.message,
            front.images,
            None,
            false,
        ) else {
            continue;
        };
        if let Some(app) = app {
            schedule(app.clone(), fire_at);
        }
    }
}

fn schedule(app: AppHandle, fire_at: i64) {
    let _ = thread::Builder::new().name("linger-busy-auto".into()).spawn(move || {
        let delay = fire_at.saturating_sub(now_ms());
        if delay > 0 {
            thread::sleep(Duration::from_millis(delay as u64));
        }
        fire(&app);
    });
}

fn schedule_expiry(app: AppHandle, until_ms: i64) {
    if until_ms <= 0 {
        return;
    }
    let _ = thread::Builder::new().name("linger-busy-auto-until".into()).spawn(move || {
        let delay = until_ms.saturating_sub(now_ms());
        if delay > 0 {
            thread::sleep(Duration::from_millis(delay as u64));
        }
        expire_if_due(&app, until_ms);
    });
}

fn fire_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

fn fire(app: &AppHandle) {
    let _guard = fire_lock();
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    let due = store.read(|data| {
        let now = now_ms();
        data.settings
            .busy_auto
            .pending
            .iter()
            .filter(|item| item.fire_at <= now)
            .cloned()
            .collect::<Vec<_>>()
    });
    let mut retry = false;
    for item in due {
        if fire_one(app, &store, &wait, &item) == FireStep::Retry {
            retry = true;
        }
    }
    if retry {
        schedule(app.clone(), now_ms() + 2_000);
    }
}

fn expire_if_due(app: &AppHandle, until: i64) {
    let _guard = fire_lock();
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    let taken = store
        .mutate_settings(|settings| {
            let now = now_ms();
            let matched = settings.busy_auto.sessions.values().any(|session| {
                session.enabled && session.until_ms == until && expired(session.until_ms, now)
            });
            if !matched {
                return Vec::new();
            }
            settings.busy_auto.take_if_expired(now)
        })
        .unwrap_or_default();
    if taken.is_empty() {
        return;
    }
    for item in taken {
        let message = notice_message(&wait, &store, &item.session_id);
        call_person(app, &store, &item.session_id, &message, false);
    }
    crate::bridge::request_state_push();
}

fn fire_one(app: &AppHandle, store: &Store, wait: &WaitState, item: &BusyPending) -> FireStep {
    let lifecycle_revision = crate::platforms::chatgpt_lifecycle::revision(store, &item.session_id);
    if !store.read(|data| session_live(&data.settings.busy_auto, &item.session_id, now_ms())) {
        let taken = store
            .mutate_settings(|settings| take_shutdown(&mut settings.busy_auto, now_ms()))
            .unwrap_or_default();
        if taken.is_empty() {
            return FireStep::Done;
        }
        for row in &taken {
            let message = notice_message(wait, store, &row.session_id);
            call_person(app, store, &row.session_id, &message, false);
        }
        crate::bridge::request_state_push();
        return FireStep::Done;
    }
    let queued = wait
        .pending_request_ids(&item.session_id)
        .iter()
        .any(|id| id == &item.request_id);
    if !queued {
        return give_up_or_retry(app, store, wait, item);
    }
    let Some(front) = wait.busy_auto_front(&item.session_id) else {
        return give_up_or_retry(app, store, wait, item);
    };
    if front.request_id != item.request_id {
        let _ = drop_row(store, &item.session_id, &item.request_id);
        return FireStep::Done;
    }
    if front.parked {
        return FireStep::Retry;
    }
    let outbox = app
        .try_state::<crate::mobile::MobileState>()
        .map(|mobile| mobile.outbox_len(&item.session_id))
        .unwrap_or(0);
    let prepared = prepare(
        store,
        &item.session_id,
        &item.request_id,
        &front.message,
        front.images,
        Some(&item.assistant_id),
        false,
        outbox,
        true,
    );
    if !matches!(decide(&prepared.gate), Verdict::Reply { .. }) {
        let _ = drop_row(store, &item.session_id, &item.request_id);
        call_person(app, store, &item.session_id, &front.message, true);
        crate::bridge::request_state_push();
        return FireStep::Done;
    }
    let wait_message = front.message.clone();
    let note = prepared.note;
    let mut send_err = false;
    let outcome = dispatch_claimed(store, item, || {
        let _lifecycle = crate::platforms::chatgpt_lifecycle::SendRevision::enter(lifecycle_revision);
        let _guard = stamp_next_reply();
        match crate::commands::resolve_and_append(
            store,
            wait,
            &item.session_id,
            note.clone(),
            Vec::new(),
        ) {
            Ok(Value::Bool(true)) => true,
            Ok(_) => false,
            Err(_) => {
                send_err = true;
                false
            }
        }
    });
    if claimed_send_announces(outcome, send_err) {
        call_person(app, store, &item.session_id, &wait_message, true);
    }
    crate::bridge::request_state_push();
    FireStep::Done
}

fn call_person(app: &AppHandle, store: &Store, session_id: &str, message: &str, hold_prefix: bool) {
    let title = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .map(|session| session.title.clone())
            .unwrap_or_else(|| session_id.to_string())
    });
    let body = if hold_prefix {
        if message.trim().is_empty() {
            "要你定".to_string()
        } else {
            you_decide_line(message)
        }
    } else {
        plain_notice(message)
    };
    let notice = json!({
        "sessionId": session_id,
        "title": title,
        "body": body,
        "ts": now_ms(),
    });
    if let Some(mobile) = app.try_state::<crate::mobile::MobileState>() {
        mobile.push_turn(&notice);
    }
    if let Err(error) = app.emit("linger:reply", &notice) {
        eprintln!("[busy-auto] emit linger:reply failed: {error}");
    }
    let settings = store.read(|data| data.settings.clone());
    crate::reply_sound::ring(&settings, session_id);
    crate::reply_toast::notify(Some(app), Some(&notice));
    crate::bridge::request_state_push();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FireStep {
    Done,
    Retry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaimedSend {
    Sent,
    Missed,
    Failed,
}

fn partition_pending(pending: &[BusyPending], now: i64) -> (Vec<BusyPending>, Vec<BusyPending>) {
    let mut due = Vec::new();
    let mut later = Vec::new();
    for item in pending {
        if item.fire_at <= now {
            due.push(item.clone());
        } else {
            later.push(item.clone());
        }
    }
    (due, later)
}

/// 已经关掉或到点的场次，把还挂着的 pending 拿走。开着且没到点的留下。
fn take_shutdown(auto: &mut BusyAuto, now: i64) -> Vec<BusyPending> {
    let mut taken = auto.take_if_expired(now);
    let pending = std::mem::take(&mut auto.pending);
    let mut keep = Vec::new();
    for item in pending {
        if session_live(auto, &item.session_id, now) {
            keep.push(item);
        } else {
            taken.push(item);
        }
    }
    auto.pending = keep;
    taken
}

fn missing_wait_keeps(now: i64, fire_at: i64) -> bool {
    now <= fire_at.saturating_add(RESTORE_GRACE_MS)
}

fn give_up_or_retry(app: &AppHandle, store: &Store, wait: &WaitState, item: &BusyPending) -> FireStep {
    if missing_wait_keeps(now_ms(), item.fire_at) {
        return FireStep::Retry;
    }
    let _ = drop_row(store, &item.session_id, &item.request_id);
    let message = notice_message(wait, store, &item.session_id);
    call_person(app, store, &item.session_id, &message, false);
    crate::bridge::request_state_push();
    FireStep::Done
}

fn drop_row(store: &Store, session_id: &str, request_id: &str) -> bool {
    claim_pending(store, session_id, request_id)
}

fn claim_pending(store: &Store, session_id: &str, request_id: &str) -> bool {
    store
        .mutate_settings(|settings| take_pending(&mut settings.busy_auto.pending, session_id, request_id))
        .unwrap_or(false)
}

fn take_pending(pending: &mut Vec<BusyPending>, session_id: &str, request_id: &str) -> bool {
    let before = pending.len();
    pending.retain(|item| !(item.session_id == session_id && item.request_id == request_id));
    pending.len() != before
}

fn policy_for_claim(claimed: bool, sent_ok: bool) -> FirePolicy {
    if !claimed {
        return policy_request_gone();
    }
    policy_after_send(sent_ok)
}

fn install_pending(pending: &mut Vec<BusyPending>, item: BusyPending) {
    pending.retain(|row| row.session_id != item.session_id);
    pending.push(item);
}

/// `Ok(false)` 是等待已经不在（这次不发、中断）。失败才叫人，错过认领的那次保持安静。
fn claimed_send_announces(outcome: ClaimedSend, send_err: bool) -> bool {
    matches!(outcome, ClaimedSend::Failed) && send_err
}

fn dispatch_claimed(store: &Store, item: &BusyPending, send: impl FnOnce() -> bool) -> ClaimedSend {
    let Ok(_activity) = store.reserve_reply(&item.session_id, None) else { return ClaimedSend::Missed };
    if !claim_pending(store, &item.session_id, &item.request_id) {
        return ClaimedSend::Missed;
    }
    if !send() {
        return ClaimedSend::Failed;
    }
    if let Err(error) = store.remember_fixed_reply(&item.session_id) {
        eprintln!("[busy-auto] could not record automatic reply history: {error}");
    }
    let _ = store.mutate_settings(|settings| {
        let (used, _) = used_of(&settings.busy_auto.sent, &item.session_id);
        settings.busy_auto.sent.insert(
            item.session_id.clone(),
            json!({
                "used": used + 1,
                "lastAssistantId": item.assistant_id,
            }),
        );
    });
    ClaimedSend::Sent
}

fn accept_draft_seq(session_id: &str, seq: u64) -> bool {
    // 0 是旧手机，不带代际，仍按到达顺序覆盖。带了代际的，更早一代丢掉。
    if seq == 0 {
        return true;
    }
    static SEQS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    let seqs = SEQS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut seqs = seqs.lock().unwrap_or_else(|err| err.into_inner());
    let seen = seqs.entry(session_id.to_string()).or_insert(0);
    if seq < *seen {
        return false;
    }
    *seen = seq;
    true
}

pub fn rekey_session(store: &Store, from_id: &str, to_id: &str) {
    if from_id == to_id || from_id.is_empty() || to_id.is_empty() {
        return;
    }
    let _ = store.mutate_settings(|settings| {
        let auto = &mut settings.busy_auto;
        let mut moved = Vec::new();
        auto.pending.retain(|item| {
            if item.session_id == from_id {
                moved.push(item.clone());
                false
            } else {
                true
            }
        });
        if !moved.is_empty() {
            auto.pending.retain(|item| item.session_id != to_id);
            for mut item in moved {
                item.session_id = to_id.to_string();
                auto.pending.push(item);
            }
        }
        if let Some(entry) = auto.sent.remove(from_id) {
            auto.sent.entry(to_id.to_string()).or_insert(entry);
        }
        if let Some(entry) = auto.sessions.remove(from_id) {
            auto.sessions.entry(to_id.to_string()).or_insert(entry);
        }
        rename_id(&mut auto.skip_session_ids, from_id, to_id);
        rename_id(&mut auto.draft_session_ids, from_id, to_id);
    });
}

fn rename_id(ids: &mut Vec<String>, from_id: &str, to_id: &str) {
    if !ids.iter().any(|id| id == from_id) {
        return;
    }
    ids.retain(|id| id != from_id && id != to_id);
    ids.push(to_id.to_string());
}

fn notice_message(wait: &WaitState, store: &Store, session_id: &str) -> String {
    if let Some(front) = wait.busy_auto_front(session_id) {
        if !front.message.trim().is_empty() {
            return front.message;
        }
    }
    bubble_of(store, session_id, "").1
}

fn plain_notice(message: &str) -> String {
    let plain = crate::markdown_plain::markdown_to_plain(message);
    let line = plain.lines().next().unwrap_or("").trim();
    let mut out: String = line.chars().take(NOTICE_LINE).collect();
    if line.chars().count() > NOTICE_LINE {
        out.push('…');
    }
    if out.is_empty() {
        "要你定".to_string()
    } else {
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirePolicy {
    pub count: bool,
    pub announce: bool,
    pub retry: bool,
}

pub fn policy_after_send(sent_ok: bool) -> FirePolicy {
    if sent_ok {
        FirePolicy { count: true, announce: false, retry: false }
    } else {
        FirePolicy { count: false, announce: true, retry: false }
    }
}

pub fn policy_request_gone() -> FirePolicy {
    FirePolicy { count: false, announce: false, retry: false }
}

#[tauri::command]
pub fn linger_busy_auto_snapshot(app: AppHandle) -> Value {
    let store = app.state::<Store>();
    store.read(|data| {
        let active = data.sessions.active_session_id.clone().unwrap_or_default();
        let marks: Vec<String> = data
            .sessions
            .sessions
            .iter()
            .find(|session| session.id == active)
            .map(|session| {
                session
                    .messages
                    .iter()
                    .filter(|message| message.extra.get("busyAuto").and_then(Value::as_bool) == Some(true))
                    .map(|message| message.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "busyAutoPending": data.settings.busy_auto.pending,
            "busyAuto": data.settings.busy_auto,
            "busyAutoDelayMs": session_delay_ms(&data.settings.busy_auto, &active),
            "activeSessionId": active,
            "marks": marks,
        })
    })
}

/// 桌面和手机改的是同一场会话的自动回复。请求体和 `POST /api/busy-auto` 一样，要带 `sessionId`。
#[tauri::command]
pub fn linger_busy_auto_apply(app: AppHandle, body: Value) -> Result<Value, String> {
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    apply_phone(&store, &wait, Some(&app), &body)
}

#[tauri::command]
pub fn linger_busy_auto_skip(app: AppHandle, session_id: String, request_id: String) -> Result<bool, String> {
    let store = app.state::<Store>();
    let removed = skip(&store, &session_id, &request_id);
    crate::bridge::request_state_push();
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(message: &str) -> bool {
        matches!(decide(&Gate::open(message)), Verdict::Reply { .. })
    }

    #[test]
    fn wait_text_does_not_decide() {
        assert!(reply("这一步改完了。"));
        assert!(reply("这样可以吗"));
        assert!(reply("要删旧表。要我继续吗"));
        assert!(reply("要我继续 commit 吗"));
        assert!(reply("要我继续用 A 还是 B"));
        assert!(reply("下一步计划是重写登录"));
        assert!(reply("模型已经往下做了，侧栏仍是回复中。"));
        let mut gate = Gate::open("审查完成。要删数据、发版、二选一都写在正文里。");
        gate.note = DEFAULT_NOTE.into();
        gate.bubble = "说明\n```\ndelete from users\n```\n要删旧表".into();
        assert!(matches!(decide(&gate), Verdict::Reply { .. }));
        assert!(!reply("   "));
    }

    #[test]
    fn same_bubble_holds_and_a_new_id_counts_until_the_cap() {
        let mut again = Gate::open("要我继续吗");
        again.last_assistant_id = "a1".into();
        assert!(matches!(decide(&again), Verdict::Hold));

        let mut fresh = Gate::open("要我继续吗");
        fresh.assistant_id = "a2".into();
        fresh.last_assistant_id = "a1".into();
        fresh.used = 1;
        assert!(matches!(decide(&fresh), Verdict::Reply { .. }));

        fresh.used = 3;
        assert!(matches!(decide(&fresh), Verdict::Hold));
        fresh.max_count = 10;
        assert!(matches!(decide(&fresh), Verdict::Reply { .. }));
        fresh.max_count = 0;
        fresh.used = 99;
        assert!(matches!(decide(&fresh), Verdict::Reply { .. }));
        fresh.last_assistant_id = fresh.assistant_id.clone();
        assert!(matches!(decide(&fresh), Verdict::Hold));
    }

    #[test]
    fn a_saved_session_without_max_count_stays_at_three() {
        let session: SessionBusy = serde_json::from_value(json!({"enabled": true, "note": "留下"})).unwrap();
        assert_eq!(session.max_count, 3);
    }

    fn queued_wait(id: &str, session_id: &str) -> crate::wait::WaitRequest {
        crate::wait::WaitRequest {
            execution_report: None,
            decision: None,
            request_id: id.into(),
            session_id: session_id.into(),
            composer_id: None,
            message: "这一轮改完了。".into(),
            prompt: "这一轮改完了。".into(),
            title: None,
            followups: Vec::new(),
            images: Vec::new(),
            deadline_ms: 0,
            progress_total_ms: 0,
            mcp_client: None,
            grok_session_id: None,
            tool_call_id: None,
        }
    }

    #[test]
    fn raising_the_cap_arms_the_open_wait_and_lowering_it_drops_the_countdown() {
        let store = scratch_store("max-count");
        store
            .mutate_settings(|settings| {
                settings.busy_auto.sessions.insert(
                    "s".into(),
                    SessionBusy {
                        enabled: true,
                        note: "继续".into(),
                        ..SessionBusy::default()
                    },
                );
                settings
                    .busy_auto
                    .sent
                    .insert("s".into(), json!({"used": 3, "lastAssistantId": "old"}));
            })
            .unwrap();
        let wait = WaitState::default();
        wait.enqueue(queued_wait("r", "s"), None, None);
        let value = apply_phone(
            &store,
            &wait,
            None,
            &json!({"sessionId": "s", "maxCount": 10}),
        )
        .unwrap();
        assert_eq!(value["sessions"]["s"]["maxCount"], 10);
        let pending = value["pending"].as_array().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["requestId"], "r");
        let fire = pending[0]["fireAt"].as_i64().unwrap();
        apply_phone(
            &store,
            &wait,
            None,
            &json!({"sessionId": "s", "maxCount": 10}),
        )
        .unwrap();
        assert_eq!(store.read(|data| data.settings.busy_auto.pending[0].fire_at), fire);

        let dropped = apply_phone(
            &store,
            &wait,
            None,
            &json!({"sessionId": "s", "maxCount": 3}),
        )
        .unwrap();
        assert!(dropped["pending"].as_array().unwrap().is_empty());
        assert_eq!(dropped["sent"]["s"]["used"], 3);

        let low = apply_phone(&store, &wait, None, &json!({"sessionId": "s", "maxCount": 0})).unwrap();
        assert_eq!(low["sessions"]["s"]["maxCount"], 0);
        assert_eq!(low["pending"].as_array().unwrap().len(), 1);
        assert_eq!(low["sent"]["s"]["used"], 3);
        let unlimited_fire = low["pending"][0]["fireAt"].as_i64().unwrap();

        let high = apply_phone(&store, &wait, None, &json!({"sessionId": "s", "maxCount": 200})).unwrap();
        assert_eq!(high["sessions"]["s"]["maxCount"], 99);
        assert_eq!(high["pending"].as_array().unwrap().len(), 1);
        assert_eq!(high["pending"][0]["fireAt"].as_i64().unwrap(), unlimited_fire);

        let kept = apply_phone(&store, &wait, None, &json!({"sessionId": "s", "note": "留下"})).unwrap();
        assert_eq!(kept["sessions"]["s"]["maxCount"], 99);

        let neg = apply_phone(&store, &wait, None, &json!({"sessionId": "s", "maxCount": -2})).unwrap();
        assert_eq!(neg["sessions"]["s"]["maxCount"], 0);
    }

    #[test]
    fn explicit_enable_rearms_a_held_front_without_resetting_counts_or_deadline() {
        let store = scratch_store("mode-handoff-rearm");
        store.mutate_settings(|settings| {
            settings.busy_auto.sessions.insert("s".into(), SessionBusy {
                enabled: true, note: "继续".into(), ..SessionBusy::default()
            });
            settings.busy_auto.sent.insert("s".into(), json!({"used":1,"lastAssistantId":"old"}));
        }).unwrap();
        let wait = WaitState::default();
        wait.enqueue(queued_wait("handoff-front", "s"), None, None);
        let request = json!({"sessionId":"s","enabled":true});
        let first = apply_phone(&store, &wait, None, &request).unwrap();
        assert_eq!(first["sent"]["s"]["used"], 1);
        assert_eq!(first["pending"].as_array().unwrap().len(), 1);
        let repeated = apply_phone(&store, &wait, None, &request).unwrap();
        assert_eq!(repeated["sent"]["s"]["used"], 1);
        assert_eq!(repeated["pending"], first["pending"], "do not restart an existing countdown");
    }

    #[test]
    fn lowering_the_cap_while_still_above_used_does_not_rearm() {
        let store = scratch_store("lower-cap");
        store
            .mutate_settings(|settings| {
                settings.busy_auto.sessions.insert(
                    "s".into(),
                    SessionBusy {
                        enabled: true,
                        max_count: 10,
                        ..SessionBusy::default()
                    },
                );
                settings
                    .busy_auto
                    .sent
                    .insert("s".into(), json!({"used": 0, "lastAssistantId": "old"}));
            })
            .unwrap();
        let wait = WaitState::default();
        wait.enqueue(queued_wait("r", "s"), None, None);
        let armed = apply_phone(&store, &wait, None, &json!({"sessionId": "s", "maxCount": 10})).unwrap();
        assert!(armed["pending"].as_array().unwrap().is_empty(), "same cap does not arm");

        let narrowed = apply_phone(&store, &wait, None, &json!({"sessionId": "s", "maxCount": 9})).unwrap();
        assert!(narrowed["pending"].as_array().unwrap().is_empty());
        assert_eq!(narrowed["sessions"]["s"]["maxCount"], 9);

        let opened = apply_phone(&store, &wait, None, &json!({"sessionId": "s", "maxCount": 12})).unwrap();
        assert_eq!(opened["pending"].as_array().unwrap().len(), 1);
        let fire = opened["pending"][0]["fireAt"].as_i64().unwrap();
        let still = apply_phone(&store, &wait, None, &json!({"sessionId": "s", "maxCount": 11})).unwrap();
        assert_eq!(still["pending"][0]["fireAt"].as_i64().unwrap(), fire);
    }

    #[test]
    fn cap_still_allows_unlimited_but_not_the_same_bubble() {
        let store = scratch_store("cap-allows");
        store
            .mutate_settings(|settings| {
                settings.busy_auto.sessions.insert(
                    "s".into(),
                    SessionBusy {
                        enabled: true,
                        max_count: 0,
                        ..SessionBusy::default()
                    },
                );
                settings
                    .busy_auto
                    .sent
                    .insert("s".into(), json!({"used": 99, "lastAssistantId": "old"}));
                assert!(cap_still_allows(settings, "s", "new"));
                assert!(!cap_still_allows(settings, "s", "old"));
                settings.busy_auto.sessions.get_mut("s").unwrap().max_count = 3;
                assert!(!cap_still_allows(settings, "s", "new"));
            })
            .unwrap();
    }

    #[test]
    fn missing_ids_hold() {
        let mut gate = Gate::open("要我继续吗");
        gate.assistant_id.clear();
        assert!(matches!(decide(&gate), Verdict::Hold));
    }

    #[test]
    fn images_hold_and_a_picture_mark_in_the_text_still_replies() {
        let mut gate = Gate::open("看完这张图再继续");
        gate.images = 1;
        assert!(matches!(decide(&gate), Verdict::Hold));
        gate.images = 0;
        gate.bubble = "看这张 ![图](x.png)".into();
        assert!(matches!(decide(&gate), Verdict::Reply { .. }));
    }

    #[test]
    fn fixed_auto_draft_skip_outbox_and_bot_hold() {
        let mut gate = Gate::open("要我继续吗");
        gate.fixed_auto = true;
        assert!(matches!(decide(&gate), Verdict::Hold));
        gate.fixed_auto = false;
        gate.draft = true;
        assert!(matches!(decide(&gate), Verdict::Hold));
        gate.draft = false;
        gate.flushed_outbox = true;
        assert!(matches!(decide(&gate), Verdict::Hold));
        gate.flushed_outbox = false;
        gate.grok_bot = true;
        assert!(matches!(decide(&gate), Verdict::Hold));
        gate.grok_bot = false;
        gate.enqueued = false;
        assert!(matches!(decide(&gate), Verdict::Hold));
    }

    #[test]
    fn until_zero_does_not_expire_and_a_past_until_holds() {
        let mut gate = Gate::open("要我继续吗");
        gate.until_ms = 0;
        gate.now_ms = 50_000;
        assert!(matches!(decide(&gate), Verdict::Reply { .. }));
        gate.until_ms = 40_000;
        assert!(matches!(decide(&gate), Verdict::Hold));
    }

    #[test]
    fn delay_follows_the_desktop_rules() {
        assert_eq!(delay_ms(2000.0), 2000);
        assert_eq!(delay_ms(f64::NAN), 3000);
        assert_eq!(delay_ms(600.0), 3000);
        assert_eq!(delay_ms(60_000.0), 60_000);
        assert_eq!(delay_ms(60_001.0), 60_000);
        assert_eq!(delay_ms(-5.0), 0);
    }

    #[test]
    fn send_failure_announces_without_retry_or_count_and_a_gone_request_stays_quiet() {
        assert_eq!(
            policy_after_send(false),
            FirePolicy { count: false, announce: true, retry: false }
        );
        assert_eq!(
            policy_after_send(true),
            FirePolicy { count: true, announce: false, retry: false }
        );
        assert!(!policy_request_gone().announce);
        assert!(!policy_request_gone().retry);
    }

    #[test]
    fn one_pending_row_is_claimed_once_and_the_loser_stays_quiet() {
        let pending = std::sync::Mutex::new(vec![BusyPending {
            session_id: "s".into(),
            request_id: "r".into(),
            assistant_id: "a".into(),
            fire_at: 1,
        }]);
        let claims = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    let mut guard = pending.lock().expect("pending");
                    if take_pending(&mut guard, "s", "r") {
                        claims.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                });
            }
        });
        assert_eq!(claims.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(pending.lock().expect("pending").is_empty());
        assert!(!policy_for_claim(false, false).announce);
        assert!(!policy_for_claim(true, true).announce);
        assert!(policy_for_claim(true, false).announce);
        assert!(policy_for_claim(true, true).count);
        assert!(!policy_for_claim(true, false).count);
    }

    #[test]
    fn resume_keeps_a_future_item_that_sits_behind_an_overdue_one() {
        let pending = vec![
            BusyPending {
                session_id: "overdue".into(),
                request_id: "r1".into(),
                assistant_id: "a".into(),
                fire_at: 10,
            },
            BusyPending {
                session_id: "later".into(),
                request_id: "r2".into(),
                assistant_id: "a".into(),
                fire_at: 80,
            },
        ];
        let (due, later) = partition_pending(&pending, 50);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].session_id, "overdue");
        assert_eq!(later.len(), 1);
        assert_eq!(later[0].fire_at, 80);
        let (none, only_later) = partition_pending(&pending[1..], 50);
        assert!(none.is_empty());
        assert_eq!(only_later.len(), 1);

        let now = 1_000;
        let mixed = vec![
            BusyPending {
                session_id: "future".into(),
                request_id: "future".into(),
                assistant_id: "a".into(),
                fire_at: now + 5_000,
            },
            BusyPending {
                session_id: "due".into(),
                request_id: "due".into(),
                assistant_id: "a".into(),
                fire_at: now,
            },
            BusyPending {
                session_id: "later".into(),
                request_id: "later".into(),
                assistant_id: "a".into(),
                fire_at: now + 9_000,
            },
        ];
        let (due_mixed, later_mixed) = partition_pending(&mixed, now);
        assert_eq!(due_mixed.len(), 1);
        assert_eq!(due_mixed[0].request_id, "due");
        assert_eq!(
            later_mixed.iter().map(|item| item.fire_at).collect::<Vec<_>>(),
            vec![now + 5_000, now + 9_000]
        );
    }

    #[test]
    fn you_decide_line_caps_at_eighty_chars() {
        let line = you_decide_line(&format!("甲{}", "乙".repeat(200)));
        assert!(line.starts_with("要你定："));
        assert!(line.chars().count() <= "要你定：".chars().count() + 80);
    }

    #[test]
    fn old_settings_leave_busy_auto_off_and_a_full_save_keeps_it() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(!settings.busy_auto.enabled);
        let mut incoming = Settings::default();
        let mut current = Settings::default();
        current.busy_auto.enabled = true;
        current.busy_auto.note = "留下".into();
        incoming.keep_busy_auto(&current);
        assert!(incoming.busy_auto.enabled);
        assert_eq!(incoming.busy_auto.note, "留下");
        let mut explicit = Settings::default();
        explicit.busy_auto.enabled = false;
        explicit.busy_auto.note = "改过".into();
        explicit.keep_busy_auto(&current);
        assert_eq!(explicit.busy_auto.note, "改过");

        let mut current_sessions = Settings::default();
        current_sessions.busy_auto.sessions.insert(
            "s".into(),
            SessionBusy {
                enabled: true,
                note: "这场".into(),
                ..SessionBusy::default()
            },
        );
        let mut legacy = Settings::default();
        legacy.busy_auto.enabled = true;
        legacy.busy_auto.note = "旧全局".into();
        legacy.keep_busy_auto(&current_sessions);
        assert_eq!(legacy.busy_auto.note, "旧全局");
        assert!(legacy.busy_auto.sessions["s"].enabled);
        assert_eq!(legacy.busy_auto.sessions["s"].note, "这场");
    }

    #[test]
    fn a_legacy_global_switch_does_not_arm_a_session() {
        let auto: BusyAuto = serde_json::from_value(json!({
            "enabled": true,
            "note": "旧",
            "minutes": 30
        }))
        .unwrap();
        assert!(auto.enabled);
        assert!(auto.sessions.is_empty());
        assert!(!session_live(&auto, "s", 1));
    }

    #[test]
    fn turning_busy_on_clears_sent_pending_and_restores_the_live_draft() {
        let store = scratch_store("apply-on");
        store
            .mutate_settings(|settings| {
                settings.busy_auto.sent.insert("s".into(), json!({"used": 2, "lastAssistantId": "a"}));
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "s".into(),
                    request_id: "r".into(),
                    assistant_id: "a".into(),
                    fire_at: 1,
                });
                settings.busy_auto.draft_session_ids.push("old".into());
                settings.busy_auto.sent.insert("other".into(), json!({"used": 1, "lastAssistantId": "b"}));
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "other".into(),
                    request_id: "keep".into(),
                    assistant_id: "b".into(),
                    fire_at: 9,
                });
                settings.busy_auto.sessions.insert(
                    "other".into(),
                    SessionBusy {
                        enabled: true,
                        note: "别场".into(),
                        ..SessionBusy::default()
                    },
                );
            })
            .unwrap();
        let wait = WaitState::default();
        let before = now_ms();
        let value = apply_phone(
            &store,
            &wait,
            None,
            &json!({
                "sessionId": "s",
                "enabled": true,
                "minutes": 30,
                "draftSessionIds": ["live"],
            }),
        )
        .unwrap();
        assert_eq!(value["sessions"]["s"]["enabled"], true);
        assert_eq!(value["sessions"]["s"]["minutes"], 30);
        assert!(value["sent"].get("s").is_none());
        assert_eq!(value["sent"]["other"]["used"], 1);
        let pending = value["pending"].as_array().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["sessionId"], "other");
        assert_eq!(value["draftSessionIds"], json!(["live"]));
        assert_eq!(value["sessions"]["other"]["note"], "别场");
        let until = value["sessions"]["s"]["untilMs"].as_i64().unwrap();
        assert!(until >= before + 30 * 60_000);
        let off = apply_phone(
            &store,
            &wait,
            None,
            &json!({"sessionId": "s", "enabled": false}),
        )
        .unwrap();
        assert_eq!(off["sessions"]["s"]["enabled"], false);
        assert_eq!(off["sessions"]["s"]["minutes"], 0);
        assert_eq!(off["sessions"]["other"]["enabled"], true);
        assert_eq!(off["draftSessionIds"], json!(["live"]));
        assert_eq!(off["pending"][0]["sessionId"], "other");
    }

    #[test]
    fn turning_busy_on_without_drafts_keeps_phone_drafts() {
        let store = scratch_store("apply-on-keep-draft");
        store
            .mutate_settings(|settings| {
                settings.busy_auto.draft_session_ids.push("phone-draft".into());
            })
            .unwrap();
        let wait = WaitState::default();
        let value = apply_phone(
            &store,
            &wait,
            None,
            &json!({
                "sessionId": "s",
                "enabled": true,
                "minutes": 0,
                "untilManual": true,
                "note": "桌面",
            }),
        )
        .unwrap();
        assert_eq!(value["draftSessionIds"], json!(["phone-draft"]));
        assert_eq!(value["sessions"]["s"]["note"], "桌面");
        assert_eq!(value["sessions"]["s"]["minutes"], 0);
        assert_eq!(value["sessions"]["s"]["untilMs"], 0);
        assert_eq!(value["sessions"]["s"]["enabled"], true);
    }

    #[test]
    fn turning_busy_on_with_an_empty_draft_list_clears_old_ones() {
        let store = scratch_store("apply-on-empty-draft");
        store
            .mutate_settings(|settings| {
                settings.busy_auto.draft_session_ids.push("old".into());
            })
            .unwrap();
        let wait = WaitState::default();
        let value = apply_phone(
            &store,
            &wait,
            None,
            &json!({"sessionId": "s", "enabled": true, "draftSessionIds": []}),
        )
        .unwrap();
        assert!(value["draftSessionIds"].as_array().unwrap().is_empty());
    }

    #[test]
    fn same_session_pending_is_replaced() {
        let mut pending = vec![BusyPending {
            session_id: "s".into(),
            request_id: "old".into(),
            assistant_id: "a".into(),
            fire_at: 1,
        }];
        install_pending(
            &mut pending,
            BusyPending {
                session_id: "s".into(),
                request_id: "new".into(),
                assistant_id: "b".into(),
                fire_at: 2,
            },
        );
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].request_id, "new");
    }

    fn scratch_store(name: &str) -> Store {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "linger-busy-{name}-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Store::load(path)
    }

    #[test]
    fn phone_skip_request_drops_only_that_pending() {
        let store = scratch_store("skip-phone");
        store
            .mutate_settings(|settings| {
                settings.busy_auto.enabled = true;
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "s".into(),
                    request_id: "r".into(),
                    assistant_id: "a".into(),
                    fire_at: 1,
                });
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "other".into(),
                    request_id: "keep".into(),
                    assistant_id: "b".into(),
                    fire_at: 2,
                });
            })
            .unwrap();
        let wait = WaitState::default();
        let value = apply_phone(
            &store,
            &wait,
            None,
            &json!({ "sessionId": "s", "skipRequestId": "r" }),
        )
        .unwrap();
        let pending = value["pending"].as_array().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["sessionId"], "other");
    }

    #[test]
    fn delay_seconds_change_one_session_and_leave_the_global_wait() {
        let store = scratch_store("delay");
        store
            .mutate_settings(|settings| {
                settings.auto_reply_delay_ms = 2000.0;
                settings.busy_auto.sessions.insert(
                    "s".into(),
                    SessionBusy {
                        enabled: true,
                        ..SessionBusy::default()
                    },
                );
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "s".into(),
                    request_id: "r".into(),
                    assistant_id: "a".into(),
                    fire_at: 1,
                });
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "other".into(),
                    request_id: "keep".into(),
                    assistant_id: "b".into(),
                    fire_at: 77,
                });
            })
            .unwrap();
        let before = now_ms();
        let value = apply_phone(
            &store,
            &WaitState::default(),
            None,
            &json!({ "sessionId": "s", "delaySeconds": 5 }),
        )
        .unwrap();
        assert_eq!(store.read(|data| data.settings.auto_reply_delay_ms), 2000.0);
        let (fire, other) = store.read(|data| {
            let pending = &data.settings.busy_auto.pending;
            let fire = pending.iter().find(|item| item.session_id == "s").unwrap().fire_at;
            let other = pending.iter().find(|item| item.session_id == "other").unwrap().fire_at;
            (fire, other)
        });
        assert!(fire >= before + 5000);
        assert!(fire <= now_ms() + 5000);
        assert_eq!(other, 77);
        assert_eq!(value["sessions"]["s"]["delayMs"].as_f64(), Some(5000.0));
        assert_eq!(
            value["pending"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["sessionId"] == "s")
                .unwrap()["fireAt"],
            fire
        );
    }

    #[test]
    fn delay_seconds_clamps_and_the_same_value_does_not_restart() {
        let store = scratch_store("delay-same");
        store
            .mutate_settings(|settings| {
                settings.auto_reply_delay_ms = 2000.0;
                settings.busy_auto.sessions.insert("s".into(), SessionBusy::default());
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "s".into(),
                    request_id: "r".into(),
                    assistant_id: "a".into(),
                    fire_at: 123,
                });
            })
            .unwrap();
        apply_phone(
            &store,
            &WaitState::default(),
            None,
            &json!({ "sessionId": "s", "delaySeconds": 2 }),
        )
        .unwrap();
        assert_eq!(store.read(|data| data.settings.busy_auto.pending[0].fire_at), 123);
        let value = apply_phone(
            &store,
            &WaitState::default(),
            None,
            &json!({ "sessionId": "s", "delaySeconds": 90 }),
        )
        .unwrap();
        assert_eq!(value["sessions"]["s"]["delayMs"].as_f64(), Some(60_000.0));
        apply_phone(
            &store,
            &WaitState::default(),
            None,
            &json!({ "sessionId": "s", "note": "留下" }),
        )
        .unwrap();
        assert_eq!(store.read(|data| data.settings.auto_reply_delay_ms), 2000.0);
        assert_eq!(
            store.read(|data| data.settings.busy_auto.sessions["s"].delay_ms),
            60_000.0
        );
        apply_phone(
            &store,
            &WaitState::default(),
            None,
            &json!({ "sessionId": "s", "delaySeconds": 0 }),
        )
        .unwrap();
        assert_eq!(store.read(|data| data.settings.auto_reply_delay_ms), 2000.0);
        assert_eq!(store.read(|data| data.settings.busy_auto.sessions["s"].delay_ms), 0.0);
    }

    #[test]
    fn a_setting_without_a_session_does_not_turn_anything_on() {
        let store = scratch_store("no-session");
        let value = apply_phone(
            &store,
            &WaitState::default(),
            None,
            &json!({"enabled": true, "note": "不该写上", "minutes": 30}),
        )
        .unwrap();
        assert!(value["sessions"].as_object().unwrap().is_empty());
        assert_eq!(value["enabled"], false);
    }

    #[test]
    fn skip_before_the_send_does_not_send_or_count() {
        let store = scratch_store("skip");
        store
            .mutate_settings(|settings| {
                settings.busy_auto.sent.insert(
                    "s".into(),
                    json!({ "used": 2, "lastAssistantId": "a" }),
                );
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "s".into(),
                    request_id: "r".into(),
                    assistant_id: "a".into(),
                    fire_at: 1,
                });
            })
            .unwrap();
        assert!(skip(&store, "s", "r"));
        let mut sends = 0;
        if claim_pending(&store, "s", "r") {
            sends += 1;
            let _ = store.mutate_settings(|settings| {
                let (used, _) = used_of(&settings.busy_auto.sent, "s");
                settings.busy_auto.sent.insert(
                    "s".into(),
                    json!({ "used": used + 1, "lastAssistantId": "a" }),
                );
            });
        }
        assert_eq!(sends, 0);
        let policy = policy_for_claim(false, true);
        assert!(!policy.count);
        assert!(!policy.announce);
        let used = store.read(|data| used_of(&data.settings.busy_auto.sent, "s").0);
        assert_eq!(used, 2);
        assert!(store.read(|data| data.settings.busy_auto.pending.is_empty()));
    }

    #[test]
    fn one_claim_counts_once_and_the_next_claim_misses() {
        let store = scratch_store("claim");
        store
            .mutate_settings(|settings| {
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "s".into(),
                    request_id: "r".into(),
                    assistant_id: "a".into(),
                    fire_at: 1,
                });
            })
            .unwrap();
        assert!(claim_pending(&store, "s", "r"));
        let _ = store.mutate_settings(|settings| {
            let (used, _) = used_of(&settings.busy_auto.sent, "s");
            settings.busy_auto.sent.insert(
                "s".into(),
                json!({ "used": used + 1, "lastAssistantId": "a" }),
            );
        });
        assert!(!claim_pending(&store, "s", "r"));
        let used = store.read(|data| used_of(&data.settings.busy_auto.sent, "s").0);
        assert_eq!(used, 1);
        assert!(policy_for_claim(true, true).count);
        assert!(!policy_for_claim(false, true).count);
    }

    #[test]
    fn arming_leaves_fixed_reply_alone() {
        let mut settings = Settings::default();
        settings.auto_reply_sessions.insert(
            "s".into(),
            json!({"enabled": false, "text": "固定"}),
        );
        let before = settings.auto_reply_sessions.clone();
        settings.busy_auto.enabled = true;
        assert_eq!(settings.auto_reply_sessions, before);
        assert!(!fixed_auto(&settings, "s"));
    }

    #[test]
    fn a_stale_draft_seq_does_not_stick_and_a_newer_one_does() {
        let store = scratch_store("draft-seq");
        let wait = WaitState::default();
        let id = "draft-seq-session";
        apply_phone(
            &store,
            &wait,
            None,
            &json!({"draftSessionId": id, "draft": true, "draftSeq": 2}),
        )
        .unwrap();
        assert!(store.read(|data| data.settings.busy_auto.draft_session_ids.iter().any(|item| item == id)));
        apply_phone(
            &store,
            &wait,
            None,
            &json!({"draftSessionId": id, "draft": false, "draftSeq": 1}),
        )
        .unwrap();
        assert!(store.read(|data| data.settings.busy_auto.draft_session_ids.iter().any(|item| item == id)));
        apply_phone(
            &store,
            &wait,
            None,
            &json!({"draftSessionId": id, "draft": false, "draftSeq": 3}),
        )
        .unwrap();
        assert!(store.read(|data| !data.settings.busy_auto.draft_session_ids.iter().any(|item| item == id)));
    }

    #[test]
    fn rekey_moves_pending_onto_the_target_and_keeps_an_existing_sent_count() {
        let store = scratch_store("rekey");
        store
            .mutate_settings(|settings| {
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "mcp-1".into(),
                    request_id: "from-req".into(),
                    assistant_id: "a".into(),
                    fire_at: 1,
                });
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "composer".into(),
                    request_id: "old-target".into(),
                    assistant_id: "b".into(),
                    fire_at: 2,
                });
                settings.busy_auto.pending.push(BusyPending {
                    session_id: "mcp-2".into(),
                    request_id: "other".into(),
                    assistant_id: "c".into(),
                    fire_at: 3,
                });
                settings.busy_auto.sent.insert("mcp-1".into(), json!({"used": 1, "lastAssistantId": "a"}));
                settings.busy_auto.sent.insert("composer".into(), json!({"used": 9, "lastAssistantId": "keep"}));
                settings.busy_auto.sent.insert("mcp-2".into(), json!({"used": 4, "lastAssistantId": "c"}));
                settings.busy_auto.skip_session_ids.push("mcp-1".into());
                settings.busy_auto.draft_session_ids.push("mcp-1".into());
                settings.busy_auto.sessions.insert(
                    "mcp-1".into(),
                    SessionBusy {
                        enabled: true,
                        note: "来源".into(),
                        ..SessionBusy::default()
                    },
                );
                settings.busy_auto.sessions.insert(
                    "composer".into(),
                    SessionBusy {
                        enabled: true,
                        note: "留下".into(),
                        ..SessionBusy::default()
                    },
                );
                settings.busy_auto.sessions.insert(
                    "mcp-2".into(),
                    SessionBusy {
                        enabled: false,
                        note: "新场".into(),
                        ..SessionBusy::default()
                    },
                );
            })
            .unwrap();
        rekey_session(&store, "mcp-1", "composer");
        rekey_session(&store, "mcp-2", "fresh");
        rekey_session(&store, "composer", "composer");
        store.read(|data| {
            let auto = &data.settings.busy_auto;
            let composer: Vec<_> = auto
                .pending
                .iter()
                .filter(|item| item.session_id == "composer")
                .map(|item| item.request_id.as_str())
                .collect();
            assert_eq!(composer, vec!["from-req"]);
            assert!(auto.pending.iter().any(|item| item.session_id == "fresh" && item.request_id == "other"));
            assert_eq!(auto.sent["composer"]["used"], 9);
            assert!(auto.sent.get("mcp-1").is_none());
            assert_eq!(auto.sent["fresh"]["used"], 4);
            assert!(auto.skip_session_ids.iter().any(|id| id == "composer"));
            assert!(!auto.skip_session_ids.iter().any(|id| id == "mcp-1"));
            assert!(auto.draft_session_ids.iter().any(|id| id == "composer"));
            assert!(!auto.draft_session_ids.iter().any(|id| id == "mcp-1"));
            assert_eq!(auto.sessions["composer"].note, "留下");
            assert!(auto.sessions.get("mcp-1").is_none());
            assert_eq!(auto.sessions["fresh"].note, "新场");
        });
    }

    #[test]
    fn take_if_expired_turns_that_session_off_and_a_manual_until_stays() {
        let mut auto = BusyAuto::default();
        auto.sessions.insert(
            "s".into(),
            SessionBusy {
                enabled: true,
                minutes: 30,
                until_ms: 1_000,
                ..SessionBusy::default()
            },
        );
        auto.sessions.insert(
            "other".into(),
            SessionBusy {
                enabled: true,
                until_ms: 0,
                ..SessionBusy::default()
            },
        );
        auto.pending.push(BusyPending {
            session_id: "s".into(),
            request_id: "r".into(),
            assistant_id: "a".into(),
            fire_at: 1,
        });
        auto.pending.push(BusyPending {
            session_id: "other".into(),
            request_id: "keep".into(),
            assistant_id: "b".into(),
            fire_at: 2,
        });
        let taken = auto.take_if_expired(1_000);
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].session_id, "s");
        assert!(!auto.sessions["s"].enabled);
        assert_eq!(auto.sessions["s"].minutes, 0);
        assert!(auto.sessions["other"].enabled);
        assert_eq!(auto.pending.len(), 1);
        assert_eq!(auto.pending[0].session_id, "other");
        assert!(auto.take_if_expired(2_000).is_empty());

        auto.sessions.get_mut("s").unwrap().enabled = true;
        auto.sessions.get_mut("s").unwrap().minutes = 60;
        auto.sessions.get_mut("s").unwrap().until_ms = 5_000;
        auto.pending.push(BusyPending {
            session_id: "s".into(),
            request_id: "later".into(),
            assistant_id: "a".into(),
            fire_at: 1,
        });
        assert!(auto.take_if_expired(1_000).is_empty());
        assert!(auto.sessions["s"].enabled);
        auto.sessions.get_mut("s").unwrap().until_ms = 0;
        assert!(auto.take_if_expired(9_000).is_empty());
        assert!(auto.sessions["s"].enabled);
        assert_eq!(auto.pending.len(), 2);
    }

    #[test]
    fn shutdown_drops_pending_when_that_session_is_off_or_expired() {
        let mut expired_auto = BusyAuto::default();
        expired_auto.sessions.insert(
            "s".into(),
            SessionBusy {
                enabled: true,
                minutes: 30,
                until_ms: 10,
                ..SessionBusy::default()
            },
        );
        expired_auto.sessions.insert(
            "live".into(),
            SessionBusy {
                enabled: true,
                until_ms: 0,
                ..SessionBusy::default()
            },
        );
        expired_auto.pending.push(BusyPending {
            session_id: "s".into(),
            request_id: "r".into(),
            assistant_id: "a".into(),
            fire_at: 1,
        });
        expired_auto.pending.push(BusyPending {
            session_id: "live".into(),
            request_id: "stay".into(),
            assistant_id: "b".into(),
            fire_at: 2,
        });
        let taken = take_shutdown(&mut expired_auto, 10);
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].session_id, "s");
        assert!(!expired_auto.sessions["s"].enabled);
        assert_eq!(expired_auto.sessions["s"].minutes, 0);
        assert_eq!(expired_auto.pending.len(), 1);
        assert_eq!(expired_auto.pending[0].session_id, "live");

        let mut off = BusyAuto::default();
        off.pending.push(BusyPending {
            session_id: "s".into(),
            request_id: "r".into(),
            assistant_id: "a".into(),
            fire_at: 1,
        });
        let dropped = take_shutdown(&mut off, 99);
        assert_eq!(dropped.len(), 1);
        assert!(off.pending.is_empty());
    }

    #[test]
    fn missing_wait_stays_inside_the_restore_grace() {
        assert!(missing_wait_keeps(1_000, 1_000));
        assert!(missing_wait_keeps(1_000 + RESTORE_GRACE_MS, 1_000));
        assert!(!missing_wait_keeps(1_000 + RESTORE_GRACE_MS + 1, 1_000));
    }

    #[test]
    fn a_gone_wait_stays_quiet_and_a_send_error_announces() {
        assert!(!claimed_send_announces(ClaimedSend::Failed, false));
        assert!(claimed_send_announces(ClaimedSend::Failed, true));
        assert!(!claimed_send_announces(ClaimedSend::Missed, true));
        assert!(!claimed_send_announces(ClaimedSend::Sent, false));
    }
}
