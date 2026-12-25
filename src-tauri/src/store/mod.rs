//! Phase 1 本地持久化层：会话族 + 设置，JSON 落盘。
//! 契约来源：`.linger-reference/command-contracts.md` §7（静态解码坐实）。
//! 落盘布局：`<app_data_dir>/sessions.json` + `<app_data_dir>/settings.json`。

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

mod persistence;
mod session_recycle;
pub(crate) use session_recycle::SessionActivity;
mod workflow_transcript;
#[cfg(test)]
mod performance_tests;

pub const SESSIONS_FILE: &str = "sessions.json";
pub const SETTINGS_FILE: &str = "settings.json";
/// 当前打开的是哪条会话。和整库分开写：点侧栏不应重写全部消息。
const ACTIVE_SESSION_FILE: &str = "active-session.txt";

// ---------------------------------------------------------------------------
// 数据结构（字段名与前端契约逐字对齐；`extra` 透传未捕获字段防丢失）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionPayload {
    pub enabled: bool,
    pub position: String,
    pub text: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for SessionPayload {
    fn default() -> Self {
        Self {
            enabled: false,
            position: "suffix".into(),
            text: String::new(),
            extra: Map::new(),
        }
    }
}

/// 同一轮助手答复怎么落进会话。
///
/// 一轮 = 最后一条用户消息之后的那些助手气泡。新正文替换这一条，
/// 已经出现过的正文不再在用户刚发出的那句下面再抄一遍。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnAssistantWrite {
    Unchanged,
    Updated(String),
    Appended(String),
}

#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub role: String,
    pub ts: i64,
    pub body: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn split_leading_embedded_images(body: &str) -> (&str, &str) {
    let mut offset = 0usize;
    let mut saw_image = false;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim();
        let is_image = trimmed
            .strip_prefix("![")
            .and_then(|rest| rest.split_once("](data:"))
            .and_then(|(name, rest)| {
                let (mime, tail) = rest.split_once(";base64,")?;
                let data = tail.strip_suffix(')')?.trim();
                (!name.contains('\n') && !data.is_empty() && mime.starts_with("image/")).then_some(())
            })
            .is_some();
        if is_image {
            saw_image = true;
            offset += line.len();
        } else if saw_image && trimmed.is_empty() {
            offset += line.len();
        } else {
            break;
        }
    }
    if !saw_image {
        return ("", body);
    }
    (body[..offset].trim_end_matches('\n'), &body[offset..])
}

impl Message {
    /// Present host deliveries while retaining their exact receipts for recovery.
    pub(crate) fn display(&self, dispatch: Option<&str>, autonomy: bool) -> std::borrow::Cow<'_, Self> {
        use std::borrow::Cow;
        if let Some(body) = self.workflow_display_body(dispatch) {
            return Cow::Owned(Self {
                id: self.id.clone(), role: self.role.clone(), ts: self.ts,
                body: body.into_owned(), extra: self.extra.clone(),
            });
        }
        if !autonomy { return Cow::Borrowed(self); }
        let (images, text) = split_leading_embedded_images(&self.body);
        let Some((_, task)) = text.split_once("\n需求：") else { return Cow::Borrowed(self); };
        let Some((requirement, report)) = task.rsplit_once("\n逻辑goalId=") else { return Cow::Borrowed(self); };
        let stage = if text.lines().any(|line| line.starts_with("当前为验收准备阶段")) { "自动执行 · 准备验收" } else { "自动执行 · 继续任务" };
        let mut display = self.clone();
        display.body = if images.is_empty() {
            format!("{stage}\n{}", requirement.trim())
        } else {
            format!("{images}\n\n{stage}\n{}", requirement.trim())
        };
        display.extra.insert("autonomyControl".into(), Value::Bool(true));
        if let Some((identity, _)) = report.split_once('。') {
            display.extra.insert("autonomyIdentity".into(), Value::String(identity.to_owned()));
        }
        Cow::Owned(display)
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static LEGACY_AUTONOMY_ENTRIES_VISITED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Session {
    pub(crate) fn autonomy_delivery_check(&self) -> impl FnMut(&Message) -> bool + '_ {
        let mut legacy = None;
        move |message| {
            let (_, text) = split_leading_embedded_images(&message.body);
            if message.role != "user" || !text.starts_with("[Linger 主机托管初始化 protocol v1]\n") {
                return false;
            }
            let stamped = message.extra.get("autonomyControl") == Some(&Value::Bool(true)) ||
                message.extra.get("chatgptNativeDeliveryId").and_then(Value::as_str).is_some_and(|id| id.starts_with("autonomy:"));
            stamped || legacy.get_or_insert_with(|| self.legacy_autonomy_message_ids()).contains(message.id.as_str())
        }
    }

    fn legacy_autonomy_message_ids(&self) -> HashSet<&str> {
        // Older SDK starts recorded the delivery on the session instead of the message.
        self.extra.get("chatgptNativeDeliveries").and_then(Value::as_object)
            .into_iter().flatten()
            .filter(|(id, _)| {
                #[cfg(test)]
                LEGACY_AUTONOMY_ENTRIES_VISITED.with(|visits| visits.set(visits.get() + 1));
                id.starts_with("autonomy:")
            })
            .flat_map(|(_, entry)| [entry["messageId"].as_str(), entry["clientUserMessageId"].as_str()].into_iter().flatten())
            .collect()
    }

    pub(crate) fn display_messages(&self, start: usize) -> impl Iterator<Item = std::borrow::Cow<'_, Message>> {
        let mut autonomy_delivery = self.autonomy_delivery_check();
        self.messages_with_dispatch(start).map(move |(message, dispatch)| {
            message.display(dispatch, autonomy_delivery(message))
        })
    }
}

/// trim、丢空串、最多 4 条；过滤旧版自动补入的固定三条，空列表保持空。
pub fn normalize_followups(items: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.push(trimmed.to_string());
        if out.len() == 4 {
            break;
        }
    }
    if out == ["继续", "换个做法", "先这样"] {
        out.clear();
    }
    out
}

/// 这一轮的推荐。优先模型传入的具体推荐，续等可保留已有推荐；都没有则保持空。
pub fn resolve_turn_followups(incoming: &[String], already: &[String]) -> Vec<String> {
    let incoming = normalize_followups(incoming);
    if !incoming.is_empty() {
        return incoming;
    }
    normalize_followups(already)
}

fn is_followup_progress_body(body: &str) -> bool {
    body.trim_start().starts_with('⏳')
}

/// 本轮推荐落在最后一条非进度助手上。它自己是空的时，沿用后面进度行上已经记下的。
fn turn_followup_host(messages: &[Message], start: usize) -> Option<(usize, Vec<String>)> {
    let rel = messages[start..].iter().rposition(|message| {
        message.role == "assistant" && !is_followup_progress_body(&message.body)
    })?;
    let index = start + rel;
    let mut chips = followups_of(&messages[index]);
    if chips.is_empty() {
        if let Some(row) = messages[index + 1..].iter().rev().find(|message| {
            message.role == "assistant"
                && is_followup_progress_body(&message.body)
                && !followups_of(message).is_empty()
        }) {
            chips = followups_of(row);
        }
    }
    Some((index, chips))
}

pub fn followups_of(message: &Message) -> Vec<String> {
    message
        .extra
        .get("followups")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .map(|items| normalize_followups(&items))
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub pinned: bool,
    // 契约键为 snake_case（前端深比较函数 N 确认）
    #[serde(default)]
    pub pin_origin: Option<String>,
    /// 这条会话属于哪个工作区（`normalize_path` 的输出）。首次盖章即定终身。
    ///
    /// 会话 id 是机器级、会被回收的（`mcp-<pid>-<序号>`），光看 id 分不出「同一个对话
    /// 又来了」与「另一个项目捡走了空出来的号」。这个字段就是那把分辨的钥匙。
    #[serde(default)]
    pub workspace: Option<String>,
    /// 章的来源。`reported` = 桥接进程级 `WORKSPACE_FOLDER_PATHS`；`authoritative` =
    /// Cursor 按对话记的 `composerHeaders.workspaceId`。缺省按 id 形状推断：
    /// `mcp-<数字>-<数字>` 当 reported，其余当 authoritative。
    ///
    /// 分组只认 authoritative。reported 仍用来挡「号被另一个项目捡走」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_source: Option<String>,
    #[serde(default)]
    pub payload: Option<SessionPayload>,
    #[serde(default)]
    pub messages: Vec<Message>,
    /// 标题只是预建时从用户首句里截的占位，agent 第一条等待带来的 `title` 可以顶掉它。
    ///
    /// 会话可以在 agent 第一次回来之前就被建出来（手机新建对话、Cursor 对话流预建），
    /// 那时唯一能当名字的只有用户那句话。可 `apply_wait_title` 把「标题 ≠ id」一律当成
    /// 用户改过名、不再动——占位标题就这样把 agent 起的名字永远挡在门外。
    /// 用户或 agent 一旦定稿（`op_rename`），此位清零。
    #[serde(default, skip_serializing_if = "is_false")]
    pub title_provisional: bool,
    /// 从 Cursor 对话流预建、还没等到 agent 任何一条 `wait_for_user_input` 的会话，
    /// 记下预建时刻；等待落盘 / 临时标签并入 / 用户改名即清。
    ///
    /// 只服务于「对面停了、空闲满 N 分钟就自动进回收站」的清扫（`bridge::recycle_idle_seeds`）：
    /// 没有这个标，清扫就分不出「agent 从没来过的预建会话」和「用户正常用着、只是暂时
    /// 没有等待」的会话。手机新建的会话是用户主动动作，不打这个标。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_pending_since: Option<i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

pub const WORKSPACE_SOURCE_REPORTED: &str = "reported";
pub const WORKSPACE_SOURCE_AUTHORITATIVE: &str = "authoritative";

fn minted_messages_covered_by(minted: &Session, target: &Session) -> bool {
    minted.messages.iter().all(|message| {
        target
            .messages
            .iter()
            .any(|other| other.role == message.role && other.body == message.body)
    })
}

impl Session {
    /// Navigation stays within the client being closed, including legacy MCP
    /// sessions whose client is recorded in metadata rather than the id.
    pub(crate) fn client_engine(&self) -> &'static str {
        let platform = self.extra.get("platform").and_then(Value::as_str)
            .or_else(|| self.extra.get("extra").and_then(|extra| {
                extra.get("platform").or_else(|| extra.get("Platform"))
            }).and_then(Value::as_str))
            .or_else(|| self.payload.as_ref().and_then(|payload| {
                payload.extra.get("platform").or_else(|| payload.extra.get("Platform"))
            }).and_then(Value::as_str));
        let id = self.id.to_ascii_lowercase();
        for (prefix, engine) in [
            ("grokbot-", "grok-bot"), ("grok-", "grok"),
            ("chatgpt-", "chatgpt"), ("claude-", "claude"),
            ("kiro-", "kiro"), ("antigravity-", "antigravity"),
        ] {
            if id.starts_with(prefix) || platform == Some(engine) {
                return engine;
            }
        }
        "cursor"
    }

    /// 分组用的「这枚章能不能当项目归属」。缺字段时只把临时号当成上报。
    pub fn workspace_is_authoritative(&self) -> bool {
        match self.workspace_source.as_deref() {
            Some(WORKSPACE_SOURCE_AUTHORITATIVE) => true,
            Some(WORKSPACE_SOURCE_REPORTED) => false,
            _ => !crate::cursor_identity::looks_minted(&self.id),
        }
    }
}

/// 回收站条目。RestoreSessionModal 直接消费平铺的 `{id,title,...}`，
/// 故 Session 字段 flatten 到顶层，`deletedAt` 为附加元数据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeletedSession {
    #[serde(flatten)]
    pub session: Session,
    #[serde(rename = "deletedAt")]
    pub deleted_at: i64,
}

/// Settings 全 34 键（契约 §7.3）。数值一律 f64（前端为 JS number，可能带小数）。
/// `autoReplySessions` 值形状为 `{ enabled, text, maxCount, usedCount }`，以 Value 透传。
/// `usedCount` 缺省当作 0。只有用户重新打开这一场时前端把它写回 0。
/// 默认值为暂定，运行时对照原版 UI 后校正。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub auto_renew: bool,
    pub agent_timeout_min: f64,
    pub renew_before_min: f64,
    pub backend_timeout_min: f64,
    pub force_renew_min: f64,
    /// 一条等待从入队起算能活多久；0 = 不设上限。
    ///
    /// 与 `agentTimeoutMin` 是两条不同的线：那条会被 `autoRenew` 无限推后，这条不会。
    /// 给足 2 小时是因为它拦的不是「用户回话慢」，而是「Cursor 悄悄放弃了这一轮」——
    /// 后者永远等不到人，前者两小时内总会有动静。
    pub wait_max_lifetime_min: f64,
    pub max_messages: f64,
    pub deleted_sessions_limit: f64,
    pub composer_model_poll_ms: f64,
    pub auto_collapse_long_messages: bool,
    pub disable_subagents: bool,
    pub disable_plan: bool,
    pub show_ad: bool,
    pub cursor_data_dir: String,
    pub send_shortcut: String,
    pub avatar: String,
    pub chat_nickname: String,
    pub chat_ws_url: String,
    pub font_family: String,
    pub font_custom_family: String,
    pub font_smoothing: String,
    pub font_size: f64,
    pub color_theme: String,
    pub message_background_preset: String,
    pub message_background_custom: String,
    pub message_background_opacity: f64,
    pub transfer_context_export_dir: String,
    pub auto_reply_enabled: bool,
    pub auto_reply_text: String,
    pub auto_reply_delay_ms: f64,
    pub auto_reply_max_count: f64,
    pub auto_reply_session_id: Option<String>,
    pub followup_enabled: bool,
    pub followup_insert_mode: String,
    pub auto_reply_sessions: Map<String, Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) session_automation_versions: BTreeMap<String, u64>,
    pub global_payload: SessionPayload,
    /// 手机同步（`docs/plans/2026-09-04-mobile-companion-on-main-with-project-groups.md`）。
    /// 三个键都走 serde default，旧 settings.json 读进来就是「关」，不迁移。
    pub mobile_sync_enabled: bool,
    pub mobile_e2ee_required: bool,
    /// 语义上是 u16，但契约里数值一律 f64（前端是 JS number）。消费方自己 clamp。
    pub mobile_sync_port: f64,
    /// 首次开启时生成（OS CSPRNG，64 位十六进制），空 = 还没生成过。
    pub mobile_sync_token: String,
    /// 远程中继（§4.5）：`https://relay.example.invalid` 这样的根地址，空 = 不出站。
    /// 只在 `mobile_sync_enabled` 为真、地址非空、且账号会话非空时桌面才主动连中继。
    pub mobile_relay_url: String,
    /// 旧的中继共享密钥。仍从旧文件读出来，避免一次保存把它抹掉；pull 不再使用。
    pub mobile_relay_secret: String,
    /// 这个桌面登录的中继账号邮箱。密码不落盘。
    pub mobile_account_email: String,
    /// 中继发给这个桌面的会话。pull 的 Bearer 用它。
    pub mobile_account_session: String,
    /// PC 端「回复到了」提示音（`docs/plans/2026-09-07-pc-reply-sound.md`）。
    /// 默认开；旧 settings.json 没有这两键，读进来就是「开、内置音」。
    pub reply_sound_enabled: bool,
    /// 自定义 WAV 路径，空 = 内置提示音。只认 WAV 是 winmm `PlaySoundW` 的边界。
    pub reply_sound_path: String,
    /// 手机「我在忙」。旧 settings.json 没有这键时是关。
    /// 桌面整份保存不认识它，由 `keep_busy_auto` 把已经打开的留下。
    pub busy_auto: crate::busy_auto::BusyAuto,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            auto_renew: true,
            agent_timeout_min: 10.0,
            renew_before_min: 1.0,
            backend_timeout_min: 15.0,
            force_renew_min: 0.0,
            wait_max_lifetime_min: 120.0,
            max_messages: 200.0,
            deleted_sessions_limit: 50.0,
            composer_model_poll_ms: 5000.0,
            auto_collapse_long_messages: true,
            disable_subagents: false,
            disable_plan: false,
            // Retain the serialized field for old settings, with promotion disabled.
            show_ad: false,
            cursor_data_dir: String::new(),
            send_shortcut: "enter".into(),
            avatar: String::new(),
            chat_nickname: String::new(),
            chat_ws_url: "wss://mcp.sukeyun.com/wss".into(),
            font_family: "system".into(),
            font_custom_family: String::new(),
            font_smoothing: "auto".into(),
            font_size: 14.0,
            color_theme: "dark".into(),
            message_background_preset: "none".into(),
            message_background_custom: String::new(),
            message_background_opacity: 1.0,
            transfer_context_export_dir: String::new(),
            auto_reply_enabled: false,
            auto_reply_text: String::new(),
            auto_reply_delay_ms: 2000.0,
            auto_reply_max_count: 3.0,
            auto_reply_session_id: None,
            followup_enabled: true,
            followup_insert_mode: "append".into(),
            auto_reply_sessions: Map::new(),
            session_automation_versions: BTreeMap::new(),
            global_payload: SessionPayload::default(),
            mobile_sync_enabled: false,
            mobile_e2ee_required: false,
            mobile_sync_port: crate::mobile::DEFAULT_MOBILE_PORT as f64,
            mobile_sync_token: String::new(),
            mobile_relay_url: String::new(),
            mobile_relay_secret: String::new(),
            mobile_account_email: String::new(),
            mobile_account_session: String::new(),
            reply_sound_enabled: true,
            reply_sound_path: String::new(),
            busy_auto: crate::busy_auto::BusyAuto::default(),
            extra: Map::new(),
        }
    }
}

impl Settings {
    /// 设置页整份保存时，前端内存里的账号可能还是登录前的空值。
    /// 空的 incoming 不能把已经登录的邮箱和会话抹掉。退出登录不走这里。
    pub fn keep_signed_in_account(&mut self, current: &Settings) {
        if self.mobile_account_session.is_empty() && !current.mobile_account_session.is_empty() {
            self.mobile_account_session = current.mobile_account_session.clone();
            self.mobile_account_email = current.mobile_account_email.clone();
        }
    }
}

/// sessions.json 的持久化形状
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionsFile {
    pub sessions: Vec<Session>,
    pub active_session_id: Option<String>,
    /// Ordering shared with the small selection file, including across restarts.
    pub(crate) active_revision: u64,
    pub deleted_sessions: Vec<DeletedSession>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) recycle_versions: BTreeMap<String, session_recycle::RecycleVersion>,
}

#[derive(Debug, Clone, Default)]
pub struct StoreData {
    pub sessions: SessionsFile,
    pub settings: Settings,
}

const TURN_SEEN_KEY: &str = "lingerTurnSeen";
const TURN_SEEN_CAP: usize = 8;

/// 已经展示过的正文是不是盖住了新来的这段。
///
/// 新段落被旧正文包含，算盖住。同一段话被原样粘了两遍或更多遍，也算盖住，
/// 不能再写成一条新气泡，也不能把气泡里的字换成粘了两遍的那份。
fn shown_text_covers(existing: &str, incoming: &str) -> bool {
    let existing = existing.trim();
    let incoming = incoming.trim();
    if existing.is_empty() || incoming.is_empty() {
        return false;
    }
    if existing == incoming || existing.contains(incoming) {
        return true;
    }
    let mut rest = incoming;
    let mut copies = 0;
    while let Some(stripped) = rest.strip_prefix(existing) {
        copies += 1;
        rest = stripped.trim_start();
    }
    copies > 1 && rest.is_empty()
}

/// 两段气泡正文是不是同一句答复。图片行先去掉再比。
pub(crate) fn bodies_are_same_answer(existing_body: &str, incoming_body: &str) -> bool {
    shown_text_same_answer(
        &crate::wait::plain_user_text(existing_body),
        &crate::wait::plain_user_text(incoming_body),
    )
}

/// 跨过用户消息之后，只有同一句答复才算已经展示过。
///
/// 短一句如果只是上一轮长答复里的一段，那是新问题的新回答，得另起一条。
/// 原样再贴一遍，或把同一句粘了两遍以上，仍然算同一句。
fn shown_text_same_answer(existing: &str, incoming: &str) -> bool {
    let existing = existing.trim();
    let incoming = incoming.trim();
    if existing.is_empty() || incoming.is_empty() {
        return false;
    }
    if existing == incoming {
        return true;
    }
    let mut rest = incoming;
    let mut copies = 0;
    while let Some(stripped) = rest.strip_prefix(existing) {
        copies += 1;
        rest = stripped.trim_start();
    }
    copies > 1 && rest.is_empty()
}

/// 这条助手气泡是不是已经展示过 `incoming_plain`（正文本身，或同一轮替换前记住的旧稿）。
pub(crate) fn message_already_shows(message: &Message, incoming_plain: &str) -> bool {
    let incoming_plain = incoming_plain.trim();
    if incoming_plain.is_empty() {
        return true;
    }
    let body = crate::wait::plain_user_text(&message.body);
    if shown_text_covers(&body, incoming_plain) {
        return true;
    }
    message
        .extra
        .get(TURN_SEEN_KEY)
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .any(|seen| shown_text_covers(seen, incoming_plain))
        })
}

/// 上一轮的那条答复是不是就是这句。短一截不算同一句。
pub(crate) fn message_shows_same_answer(message: &Message, incoming_plain: &str) -> bool {
    let incoming_plain = incoming_plain.trim();
    if incoming_plain.is_empty() {
        return true;
    }
    let body = crate::wait::plain_user_text(&message.body);
    if shown_text_same_answer(&body, incoming_plain) {
        return true;
    }
    message
        .extra
        .get(TURN_SEEN_KEY)
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .any(|seen| shown_text_same_answer(seen, incoming_plain))
        })
}

fn collect_shown_plain(message: &Message, out: &mut Vec<String>) {
    let body = crate::wait::plain_user_text(&message.body);
    push_shown_plain(out, &body);
    if let Some(items) = message.extra.get(TURN_SEEN_KEY).and_then(Value::as_array) {
        for item in items {
            if let Some(text) = item.as_str() {
                push_shown_plain(out, text);
            }
        }
    }
}

fn push_shown_plain(out: &mut Vec<String>, text: &str) {
    let text = text.trim();
    if text.is_empty() || out.iter().any(|item| item == text) {
        return;
    }
    out.push(text.to_string());
    if out.len() > TURN_SEEN_CAP {
        let drop = out.len() - TURN_SEEN_CAP;
        out.drain(..drop);
    }
}

fn store_shown_plain(message: &mut Message, texts: &[String]) {
    let mut seen = Vec::new();
    for text in texts {
        push_shown_plain(&mut seen, text);
    }
    if seen.is_empty() {
        message.extra.remove(TURN_SEEN_KEY);
        return;
    }
    message.extra.insert(
        TURN_SEEN_KEY.into(),
        Value::Array(seen.into_iter().map(Value::String).collect()),
    );
}

// ---------------------------------------------------------------------------
// Store：Mutex<StoreData> + JSON 原子落盘
// ---------------------------------------------------------------------------

pub struct Store {
    dir: PathBuf,
    pub(crate) workflow_groups: parking_lot::RwLock<crate::workflows::project_groups::ProjectGroups>,
    account_managed: AtomicBool,
    account_transition: AtomicBool,
    // All full-history/settings writers take this before data. Readers and
    // active-selection sidecars can proceed while a snapshot is encoded/written.
    persistence: Mutex<persistence::Persistence>,
    session_activity: Mutex<BTreeMap<String, session_recycle::Activity>>,
    pub data: Mutex<StoreData>,
}

#[allow(dead_code)]
impl Store {
    /// 从磁盘加载；文件缺失用默认值，解析失败备份 `.corrupt` 后用默认值（不崩启动）。
    pub fn load(dir: PathBuf) -> Self {
        let mut sessions: SessionsFile = read_json_or_default(&dir.join(SESSIONS_FILE));
        overlay_active_sidecar(&dir, &mut sessions);
        let persistence = persistence::Persistence::new(&dir, &sessions);
        sessions.backfill_recycle_versions();
        let mut settings: Settings = read_json_or_default(&dir.join(SETTINGS_FILE));
        for session in &mut sessions.sessions {
            if crate::session_list::auto_reply(&settings, &session.id, now_ms()).1
                || session.messages.iter().any(|message| message.extra.get("busyAuto") == Some(&Value::Bool(true)))
            {
                session.extra.insert("sessionFixedReplyUsed".into(), Value::Bool(true));
            }
        }
        session_recycle::apply_recycle_versions(&mut settings, &sessions);
        Self {
            persistence: Mutex::new(persistence),
            session_activity: Mutex::new(BTreeMap::new()),
            workflow_groups: parking_lot::RwLock::new(crate::workflows::project_groups::ProjectGroups::new(&dir)),
            dir,
            account_managed: AtomicBool::new(false),
            account_transition: AtomicBool::new(false),
            data: Mutex::new(StoreData {
                sessions,
                settings,
            }),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 读快照（get_local_settings / 回收站列举等需要拥有所有权处用）
    pub fn snapshot(&self) -> StoreData {
        self.data.lock().expect("store lock poisoned").clone()
    }

    /// 单锁内只读访问数据。热路径（app_state_json）用它直接序列化，
    /// 避免 snapshot() 对整库（全部会话 + 全部消息）的深拷贝。
    pub fn read<R>(&self, f: impl FnOnce(&StoreData) -> R) -> R {
        let d = self.data.lock().expect("store lock poisoned");
        f(&d)
    }

    /// Serialize writers, but release the data lock before JSON encoding/I/O.
    fn with_mut<R>(
        &self,
        save_sessions: bool,
        save_settings: bool,
        f: impl FnOnce(&mut StoreData) -> R,
    ) -> Result<R, String> {
        let mut persistence = self.persistence.lock().map_err(|e| e.to_string())?;
        let mut d = self.data.lock().map_err(|e| e.to_string())?;
        if save_settings && self.account_transition.load(Ordering::SeqCst) {
            return Err("account_transition: 账号状态正在更新，请稍后保存设置".into());
        }
        let old_settings = save_settings.then(|| d.settings.clone());
        let before_active = d.sessions.active_session_id.clone();
        let r = f(&mut d);
        if save_sessions { crate::platforms::chatgpt_lifecycle::redact_deleted(&mut d.sessions); }
        if save_settings && self.account_managed.load(Ordering::SeqCst) {
            let old_settings = old_settings.as_ref().expect("settings snapshot");
            d.settings.mobile_account_email = old_settings.mobile_account_email.clone();
            d.settings.mobile_account_session = old_settings.mobile_account_session.clone();
            d.settings.mobile_sync_token = old_settings.mobile_sync_token.clone();
            if let Some(marker)=old_settings.extra.get("accountVaultSchema"){d.settings.extra.insert("accountVaultSchema".into(),marker.clone());}
        }
        bump_active_revision(&mut d.sessions, before_active.as_deref());
        let sessions = save_sessions.then(|| persistence.prepare(&d.sessions)).flatten();
        if save_sessions && sessions.is_none() && before_active != d.sessions.active_session_id {
            write_active_sidecar(&self.dir, d.sessions.active_session_id.as_deref(), d.sessions.active_revision)?;
        }
        let settings = save_settings.then(|| d.settings.clone());
        drop(d);
        if let Some(sessions) = sessions {
            self.save_sessions_snapshot(&mut persistence, sessions)?;
        }
        if let Some(settings) = settings {
            if let Err(error) = write_json_atomic(&self.dir.join(SETTINGS_FILE), &settings) {
                self.data.lock().map_err(|e| e.to_string())?.settings = old_settings.expect("settings snapshot");
                return Err(error);
            }
        }
        Ok(r)
    }

    /// 和 [`Self::with_mut`] 一样持锁改数据。闭包给出的 `dirty` 为假时不写 `sessions.json`。
    fn with_sessions_if_dirty<R>(
        &self,
        f: impl FnOnce(&mut StoreData) -> (R, bool),
    ) -> Result<R, String> {
        let mut persistence = self.persistence.lock().map_err(|e| e.to_string())?;
        let mut d = self.data.lock().map_err(|e| e.to_string())?;
        let before_active = d.sessions.active_session_id.clone();
        let (result, dirty) = f(&mut d);
        if dirty { crate::platforms::chatgpt_lifecycle::redact_deleted(&mut d.sessions); }
        bump_active_revision(&mut d.sessions, before_active.as_deref());
        let snapshot = dirty.then(|| persistence.prepare(&d.sessions)).flatten();
        if dirty && snapshot.is_none() && before_active != d.sessions.active_session_id {
            write_active_sidecar(&self.dir, d.sessions.active_session_id.as_deref(), d.sessions.active_revision)?;
        }
        drop(d);
        if let Some(snapshot) = snapshot {
            self.save_sessions_snapshot(&mut persistence, snapshot)?;
        }
        Ok(result)
    }

    fn save_sessions_snapshot(
        &self,
        persistence: &mut persistence::Persistence,
        snapshot: std::sync::Arc<SessionsFile>,
    ) -> Result<(), String> {
        let saved_revision = snapshot.active_revision;
        persistence.save(&self.dir, snapshot)?;
        // Selection may have changed during the write. Refresh the sidecar
        // under the data lock using the latest id, never the older snapshot id.
        let data = self.data.lock().map_err(|e| e.to_string())?;
        self.refresh_active_sidecar(persistence, &data, saved_revision)
    }

    fn refresh_active_sidecar(
        &self,
        persistence: &mut persistence::Persistence,
        data: &StoreData,
        saved_revision: u64,
    ) -> Result<(), String> {
        if let Err(error) = write_active_sidecar(&self.dir, data.sessions.active_session_id.as_deref(), data.sessions.active_revision) {
            if data.sessions.active_revision != saved_revision {
                persistence.active_sidecar_needs_refresh = true;
                persistence.invalidate();
                return Err(error);
            }
            eprintln!("[store] active sidecar: {error}");
        }
        persistence.active_sidecar_needs_refresh = false;
        Ok(())
    }

    /// 修改会话族并落盘
    pub fn mutate_sessions<R>(&self, f: impl FnOnce(&mut SessionsFile) -> R) -> Result<R, String> {
        self.with_mut(true, false, |d| f(&mut d.sessions))
    }

    /// Reconciliation scans must not rewrite the full history when unchanged.
    pub(crate) fn mutate_sessions_if_dirty<R>(
        &self, f: impl FnOnce(&mut SessionsFile) -> (R, bool),
    ) -> Result<R, String> {
        self.with_sessions_if_dirty(|d| f(&mut d.sessions))
    }

    /// Lifecycle observations fence queued delivery across restarts. Publish a
    /// marker only after its snapshot is durable, even if the disk is full.
    pub(crate) fn commit_session_metadata<T>(
        &self,
        plan: impl FnOnce(&SessionsFile) -> Option<T>,
        apply: impl Fn(&mut SessionsFile, &T),
    ) -> Result<Option<T>, String> {
        let mut persistence = self.persistence.lock().map_err(|e| e.to_string())?;
        let data = self.data.lock().map_err(|e| e.to_string())?;
        let Some(changes) = plan(&data.sessions) else {
            if persistence.active_sidecar_needs_refresh {
                write_active_sidecar(&self.dir, data.sessions.active_session_id.as_deref(), data.sessions.active_revision)?;
                persistence.active_sidecar_needs_refresh = false;
            }
            return Ok(None);
        };
        let mut staged = data.sessions.clone();
        drop(data);
        apply(&mut staged, &changes);
        let saved_revision = staged.active_revision;
        persistence.save(&self.dir, Arc::new(staged))?;
        let mut data = self.data.lock().map_err(|e| e.to_string())?;
        apply(&mut data.sessions, &changes);
        // Metadata is already durable. A recoverable selection write failure
        // must not hide the committed lifecycle transition from its caller.
        if let Err(error) = self.refresh_active_sidecar(&mut persistence, &data, saved_revision) {
            eprintln!("[store] active sidecar pending refresh: {error}");
        }
        Ok(Some(changes))
    }

    /// 修改设置并落盘
    pub fn mutate_settings<R>(&self, f: impl FnOnce(&mut Settings) -> R) -> Result<R, String> {
        self.with_mut(false, true, |d| f(&mut d.settings))
    }

    // -- 会话族操作（返回 bool = 是否命中目标）--------------------------------

    /// 只改内存里的活动会话，并记下 `active-session.txt`。
    ///
    /// 不在这里重写 `sessions.json`。那份文件装着全部消息，点一次侧栏就整份
    /// 漂亮打印再落盘的话，会话一多，聊天要等写完才出现。下一次真正改到消息
    /// 的保存会把活动 id 写回大文件。重启时哪边更新用哪边。
    pub fn op_set_active(&self, id: Option<String>) -> Result<u64, String> {
        let mut data = self.data.lock().map_err(|e| e.to_string())?;
        self.set_active_locked(&mut data, id)
    }

    /// 中断完成后只关闭发起时仍打开的会话；期间的手动切换优先。
    /// 候选必须仍在会话库中且属于原客户端；没有候选则清空选择。
    /// 已中断的历史记录原样保留。
    pub(crate) fn op_close_stopped_sessions(
        &self,
        stopped_ids: &[&str],
        busy_ids: &[String],
        expected_revision: u64,
    ) -> Result<bool, String> {
        let mut data = self.data.lock().map_err(|e| e.to_string())?;
        if data.sessions.active_revision != expected_revision
            || !data.sessions.active_session_id.as_deref()
                .is_some_and(|id| stopped_ids.contains(&id))
        {
            return Ok(false);
        }
        let client = data.sessions.sessions.iter()
            .find(|session| Some(&session.id) == data.sessions.active_session_id.as_ref())
            .map(Session::client_engine);
        let next = busy_ids
            .iter()
            .find(|id| {
                !stopped_ids.contains(&id.as_str())
                    && data.sessions.sessions.iter().any(|session| {
                        session.id == **id && Some(session.client_engine()) == client
                    })
            })
            .cloned();
        self.set_active_locked(&mut data, next)?;
        Ok(true)
    }

    fn set_active_locked(&self, data: &mut StoreData, id: Option<String>) -> Result<u64, String> {
        if data.sessions.active_session_id == id {
            return Ok(data.sessions.active_revision);
        }
        let revision = data.sessions.active_revision.saturating_add(1);
        write_active_sidecar(&self.dir, id.as_deref(), revision)?;
        data.sessions.active_session_id = id;
        data.sessions.active_revision = revision;
        Ok(revision)
    }

    /// 把已有会话改成新 id（Grok 收编：UUID → `grok-<acp>`）。消息、章、标题一起搬走。
    pub fn op_rekey_session(&self, old_id: &str, new_id: &str) -> Result<bool, String> {
        let _identity = self.reserve_identity_change(old_id, new_id)?;
        if old_id == new_id {
            return Ok(true);
        }
        if self.knows_session(new_id) {
            return Err(format!("session already exists: {new_id}"));
        }
        self.mutate_sessions(|s| {
            let Some(sess) = s.sessions.iter_mut().find(|x| x.id == old_id) else {
                return false;
            };
            crate::session_list::record_alias(sess, old_id);
            sess.id = new_id.to_string();
            if s.active_session_id.as_deref() == Some(old_id) {
                s.active_session_id = Some(new_id.to_string());
            }
            true
        })
    }

    /// 定稿改名：用户在界面上改、或 agent 的等待带来标题。占位标题的临时性随之结束，
    /// 「预建后没等到 agent」的标也一并摘掉——用户动过手的会话不该被自动回收。
    pub fn op_rename(&self, id: &str, title: String) -> Result<bool, String> {
        self.mutate_sessions(|s| {
            if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == id) {
                sess.title = title;
                sess.title_provisional = false;
                sess.seed_pending_since = None;
                true
            } else {
                false
            }
        })
    }

    /// 占位标题：预建会话时从用户首句截出来的名字，等 agent 第一条等待带 `title` 来顶掉。
    pub fn op_set_provisional_title(&self, id: &str, title: String) -> Result<bool, String> {
        self.mutate_sessions(|s| {
            if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == id) {
                sess.title = title;
                sess.title_provisional = true;
                true
            } else {
                false
            }
        })
    }

    /// 用户刚发出第一句时，把占位标题换成这句的摘要。
    ///
    /// 新建会话先叫目录名或「新会话」，原先要等回复结束、agent 的等待带来 `title`
    /// 才改。提问一落盘就改，侧栏不用干等。仍保持 `title_provisional`，回复结束时
    /// agent 的标题还能再定稿。已经定稿、已经有别的用户消息、或正文是空的：不动。
    pub fn op_title_opening_from_send(&self, id: &str, text: &str) -> Result<bool, String> {
        self.with_sessions_if_dirty(|d| {
            let Some(sess) = d.sessions.sessions.iter_mut().find(|x| x.id == id) else {
                return (false, false);
            };
            let changed = apply_opening_title_from_send(sess, text);
            (changed, changed)
        })
    }

    /// 活动列表**或回收站**里有没有这个 id。
    ///
    /// 预建要靠它判「该不该建」：回收站也算，是因为用户刚删掉的会话不该因为 Cursor
    /// 那边还在滚就被下一帧重新造出来——等下一条等待再说，那是今天的行为。
    pub fn knows_session(&self, id: &str) -> bool {
        self.read(|d| {
            d.sessions.sessions.iter().any(|s| s.id == id)
                || d.sessions
                    .deleted_sessions
                    .iter()
                    .any(|e| e.session.id == id)
        })
    }

    /// 建一条没有消息的会话。活动列表或回收站已有这个 id → `false`，不插空气泡。
    pub fn op_upsert_empty_session(&self, id: &str) -> Result<bool, String> {
        self.op_seed_empty_session(id, |_| {})
    }

    /// Persist the initial owner and workspace together with a new row.
    pub(crate) fn op_seed_empty_session(
        &self, id: &str, seed: impl FnOnce(&mut Session),
    ) -> Result<bool, String> {
        if self.knows_session(id) {
            return Ok(false);
        }
        self.mutate_sessions_if_dirty(|s| {
            if s.sessions.iter().any(|x| x.id == id)
                || s.deleted_sessions.iter().any(|x| x.session.id == id)
            {
                return (false, false);
            }
            let mut session = Session {
                id: id.to_string(),
                title: id.to_string(),
                pinned: false,
                pin_origin: None,
                workspace: None,
                workspace_source: None,
                payload: None,
                messages: Vec::new(),
                title_provisional: false,
                seed_pending_since: None,
                extra: Map::new(),
            };
            seed(&mut session);
            let workflow_step = crate::workflows::runtime::creating_step_session();
            if workflow_step {
                session.extra.insert("workflowStepSeed".into(), Value::Bool(true));
            }
            s.sessions.push(session);
            if !workflow_step {
                s.active_session_id = Some(id.to_string());
            }
            (true, true)
        })
    }

    pub fn op_mark_seed_pending(&self, id: &str, now: i64) -> Result<bool, String> {
        self.mutate_sessions(|s| {
            if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == id) {
                sess.seed_pending_since = Some(now);
                true
            } else {
                false
            }
        })
    }

    /// 摘掉「预建后没等到 agent」的标。返回 true = 真的摘了（本来就没标就不落盘）。
    pub fn op_clear_seed_pending(&self, id: &str) -> Result<bool, String> {
        let marked = self.read(|d| {
            d.sessions
                .sessions
                .iter()
                .any(|s| s.id == id && s.seed_pending_since.is_some())
        });
        if !marked {
            return Ok(false);
        }
        self.mutate_sessions(|s| {
            if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == id) {
                sess.seed_pending_since = None;
                true
            } else {
                false
            }
        })
    }

    /// 还挂着「预建后没等到 agent」标的会话。置顶的不算——用户钉住的东西不自动回收。
    pub fn seed_pending_sessions(&self) -> Vec<String> {
        self.read(|d| {
            d.sessions
                .sessions
                .iter()
                .filter(|s| s.seed_pending_since.is_some() && !s.pinned)
                .map(|s| s.id.clone())
                .collect()
        })
    }

    /// 恰好一条还挂着预建标的会话，可供第一条等待贴回去。
    ///
    /// `workspace` 有值：只收同一工作区的。`None`：全库预建里数。0 条或 ≥2 条都不猜。
    /// 路径比较与 `same_workspace` 相同（大小写不敏感），避免 store 去依赖 commands。
    pub fn unique_seed_pending_for_workspace(&self, workspace: Option<&str>) -> Option<String> {
        self.read(|d| {
            let mut found = None;
            for session in &d.sessions.sessions {
                if session.seed_pending_since.is_none() || session.pinned {
                    continue;
                }
                if let Some(hint) = workspace {
                    let Some(path) = session.workspace.as_deref() else {
                        continue;
                    };
                    if !crate::commands::same_workspace(path, hint) {
                        continue;
                    }
                }
                if found.is_some() {
                    return None;
                }
                found = Some(session.id.clone());
            }
            found
        })
    }

    pub fn op_clear_messages(&self, id: &str) -> Result<bool, String> {
        crate::workflows::runtime::guard_send(id)?;
        self.mutate_sessions(|s| {
            if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == id) {
                sess.messages.clear();
                true
            } else {
                false
            }
        })
    }

    pub fn op_delete_message(&self, session_id: &str, message_id: &str) -> Result<bool, String> {
        self.mutate_sessions(|s| {
            let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
                return false;
            };
            let before = sess.messages.len();
            if let Some(item) = sess.messages.iter().find(|m| m.id == message_id)
                .and_then(|m| m.extra.get("chatgptUserItemId")).and_then(Value::as_str).map(str::to_owned) {
                let deleted = sess.extra.entry("chatgptDeletedUserItemIds").or_insert_with(|| serde_json::json!([]));
                if let Some(ids) = deleted.as_array_mut() {
                    if !ids.iter().any(|id| id.as_str() == Some(&item)) { ids.push(Value::String(item)); }
                }
            }
            sess.messages.retain(|m| m.id != message_id);
            sess.messages.len() != before
        })
    }

    /// 给已经落盘的一条消息写附加字段。代回成功时用它盖 `busyAuto`。
    pub fn op_stamp_message(
        &self,
        session_id: &str,
        message_id: &str,
        key: &str,
        value: Value,
    ) -> Result<bool, String> {
        self.mutate_sessions(|sessions| {
            let Some(session) = sessions.sessions.iter_mut().find(|item| item.id == session_id) else {
                return false;
            };
            let Some(message) = session.messages.iter_mut().find(|item| item.id == message_id) else {
                return false;
            };
            message.extra.insert(key.to_string(), value);
            true
        })
    }

    /// 删除 = 移入回收站（前端文案：删除后可通过会话 ID 恢复）
    pub fn op_delete_session(&self, id: &str) -> Result<bool, String> {
        self.op_recycle_sessions(&[id.to_owned()]).map(|deleted| !deleted.is_empty())
    }

    /// Soft-delete many sessions into the recycle bin in **one** persist.
    ///
    /// Same recycling semantics as op_delete_session, with one final selection
    /// in the original client and no N× full sessions.json rewrites.
    pub fn op_delete_sessions(&self, ids: &[String]) -> Result<usize, String> {
        Ok(self.op_recycle_sessions(ids)?.len())
    }

    pub(crate) fn op_recycle_sessions(&self, ids: &[String]) -> Result<Vec<String>, String> {
        for id in ids { crate::workflows::runtime::guard_send(id)?; }
        if ids.is_empty() {
            return Ok(vec![]);
        }
        self.commit_recycle(ids)
    }

    pub(crate) fn remember_fixed_reply(&self, id: &str) -> Result<(), String> {
        self.with_sessions_if_dirty(|data| {
            let Some(row) = data.sessions.sessions.iter_mut().find(|row| row.id == id) else {
                return ((), false);
            };
            if row.extra.get("sessionFixedReplyUsed") == Some(&Value::Bool(true)) {
                return ((), false);
            }
            row.extra.insert("sessionFixedReplyUsed".into(), Value::Bool(true));
            ((), true)
        })
    }

    /// 活动列表里是否只有一条 composer UUID，标题与 `title` 逐字相同。
    ///
    /// `workspace` 有值：只收同一工作区。`None`：不跨库猜。0 条或 ≥2 条都不猜。空标题不算。
    pub fn unique_composer_id_with_title(
        &self,
        title: &str,
        workspace: Option<&str>,
    ) -> Option<String> {
        let title = title.trim();
        if title.is_empty() {
            return None;
        }
        let hint = workspace?;
        self.read(|d| {
            let mut found = None;
            for session in &d.sessions.sessions {
                if !crate::cursor_identity::looks_like_composer_id(&session.id) {
                    continue;
                }
                if session.title.trim() != title {
                    continue;
                }
                let Some(path) = session.workspace.as_deref() else {
                    continue;
                };
                if !crate::commands::same_workspace(path, hint) {
                    continue;
                }
                if found.is_some() {
                    return None;
                }
                found = Some(session.id.clone());
            }
            found
        })
    }

    /// 活动列表里是否只有一条已盖权威章的 composer UUID，标题与 `title` 逐字相同。
    ///
    /// 不看进程 cwd。0 条、≥2 条、只有 reported / 无章，都不猜。空标题不算。
    pub fn unique_authoritative_composer_id_with_title(&self, title: &str) -> Option<String> {
        let title = title.trim();
        if title.is_empty() {
            return None;
        }
        self.read(|d| {
            let mut found = None;
            for session in &d.sessions.sessions {
                if !crate::cursor_identity::looks_like_composer_id(&session.id) {
                    continue;
                }
                if !session.workspace_is_authoritative() {
                    continue;
                }
                if session.title.trim() != title {
                    continue;
                }
                if found.is_some() {
                    return None;
                }
                found = Some(session.id.clone());
            }
            found
        })
    }

    /// 活动列表里是否只有一条 composer UUID，其最后一条消息是同文 assistant。
    ///
    /// `workspace` 有值：只收同一工作区。`None`：不跨库猜。0 条或 ≥2 条都不猜。
    pub fn unique_composer_id_with_last_assistant(
        &self,
        body: &str,
        workspace: Option<&str>,
    ) -> Option<String> {
        if body.is_empty() {
            return None;
        }
        let hint = workspace?;
        self.read(|d| {
            let mut found = None;
            for session in &d.sessions.sessions {
                if !crate::cursor_identity::looks_like_composer_id(&session.id) {
                    continue;
                }
                let Some(path) = session.workspace.as_deref() else {
                    continue;
                };
                if !crate::commands::same_workspace(path, hint) {
                    continue;
                }
                let Some(last) = session.messages.last() else {
                    continue;
                };
                if last.role != "assistant" || last.body != body {
                    continue;
                }
                if found.is_some() {
                    return None;
                }
                found = Some(session.id.clone());
            }
            found
        })
    }

    /// 临时号上的每条消息（同 role + 同正文）都已经出现在恰好一条 UUID 真身上 → 进回收站。
    ///
    /// 不 merge：影子与真身同文不同消息 id，merge 会落双份气泡。
    pub fn discard_redundant_minted_sessions(&self) -> usize {
        let ghosts: Vec<(String, String)> = self.read(|d| {
            let sessions = &d.sessions.sessions;
            sessions
                .iter()
                .filter(|session| {
                    crate::cursor_identity::looks_minted(&session.id)
                        && !session.messages.is_empty()
                })
                .filter_map(|minted| {
                    let mut target = None;
                    for candidate in sessions {
                        if !crate::cursor_identity::looks_like_composer_id(&candidate.id) {
                            continue;
                        }
                        if !minted_messages_covered_by(minted, candidate) {
                            continue;
                        }
                        if target.is_some() {
                            return None;
                        }
                        target = Some(candidate.id.clone());
                    }
                    target.map(|uuid| (minted.id.clone(), uuid))
                })
                .collect()
        });
        let mut changed = 0;
        for (minted_id, uuid) in ghosts {
            let Some(_boundary) = crate::session_list::try_removal_boundary() else { continue };
            let ids = [minted_id.clone()];
            if crate::session_list::guard_removal(self, &ids).is_err() { continue; }
            let Ok(_reservation) = crate::session_list::reserve_removal(self, &ids) else { continue };
            match self.op_delete_session(&minted_id) {
                Ok(true) => {
                    eprintln!("[reconcile] discard minted ghost {minted_id} -> {uuid}");
                    changed += 1;
                }
                Ok(false) => {}
                Err(e) => eprintln!("[reconcile] discard minted ghost {minted_id} failed: {e}"),
            }
        }
        changed
    }

    /// 临时号与活动列表里恰好一条 UUID 标题逐字相同 → 并进真身。
    ///
    /// 不要求消息子集（重启后新铸的影子往往只有一句新 assistant）。两条 UUID 同标题、
    /// 或两边都有 workspace 且不是同一库，不猜。标题空或还等于自己的 id 也不收。
    pub fn adopt_minted_by_unique_title(&self) -> usize {
        let pairs: Vec<(String, String)> = self.read(|d| {
            let sessions = &d.sessions.sessions;
            sessions
                .iter()
                .filter(|session| crate::cursor_identity::looks_minted(&session.id))
                .filter_map(|minted| {
                    let title = minted.title.trim();
                    if title.is_empty() || title == minted.id {
                        return None;
                    }
                    let mut target = None;
                    for candidate in sessions {
                        if !crate::cursor_identity::looks_like_composer_id(&candidate.id) {
                            continue;
                        }
                        if candidate.title.trim() != title {
                            continue;
                        }
                        if target.is_some() {
                            return None;
                        }
                        target = Some(candidate);
                    }
                    let uuid = target?;
                    if !minted.workspace_is_authoritative() || !uuid.workspace_is_authoritative() {
                        return None;
                    }
                    match (minted.workspace.as_deref(), uuid.workspace.as_deref()) {
                        (Some(minted_ws), Some(uuid_ws))
                            if crate::commands::same_workspace(minted_ws, uuid_ws) =>
                        {
                            Some((minted.id.clone(), uuid.id.clone()))
                        }
                        _ => None,
                    }
                })
                .collect()
        });
        let mut changed = 0;
        for (minted_id, uuid) in pairs {
            match self.op_merge_session(&minted_id, &uuid) {
                Ok(true) => {
                    eprintln!("[reconcile] adopt minted {minted_id} -> {uuid} reason=unique-title");
                    changed += 1;
                }
                Ok(false) => {}
                Err(e) => eprintln!("[reconcile] adopt minted {minted_id} -> {uuid} failed: {e}"),
            }
        }
        changed
    }

    pub fn op_clear_all_sessions(&self) -> Result<(), String> {
        let ids = self.read(|data| data.sessions.sessions.iter().rev().map(|row| row.id.clone()).collect::<Vec<_>>());
        self.op_recycle_sessions(&ids)?;
        Ok(())
    }

    pub fn op_toggle_pin(&self, id: &str) -> Result<bool, String> {
        self.mutate_sessions(|s| {
            if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == id) {
                sess.pinned = !sess.pinned;
                sess.pin_origin = if sess.pinned {
                    Some("user".into())
                } else {
                    None
                };
                true
            } else {
                false
            }
        })
    }

    /// 按 ids 顺序稳定重排；不在 ids 中的会话保持相对顺序缀尾
    pub fn op_reorder(&self, ids: &[String]) -> Result<(), String> {
        self.mutate_sessions(|s| {
            let mut ordered = Vec::with_capacity(s.sessions.len());
            for id in ids {
                if let Some(pos) = s.sessions.iter().position(|x| &x.id == id) {
                    ordered.push(s.sessions.remove(pos));
                }
            }
            ordered.append(&mut s.sessions);
            s.sessions = ordered;
        })
    }

    /// 追加消息。`upsert=true` 时会话不存在则自动创建（Phase 1 无 bridge 的注入口）。
    /// 返回 false = 会话不存在且未允许创建。
    pub fn op_append_message(
        &self,
        session_id: &str,
        role: String,
        body: String,
        upsert: bool,
    ) -> Result<bool, String> {
        Ok(self
            .op_append_message_returning_id(session_id, role, body, upsert)?
            .is_some())
    }

    /// 同 [`Self::op_append_message`]，但把刚追加的那条消息 id 交出来。
    ///
    /// 等待落盘用它：身份晚到时要把**这一条**从临时号搬到真正的 composer 会话，得认得它是哪条。
    /// 返回 `None` = 会话不存在且未允许创建。
    pub fn op_append_message_returning_id(
        &self,
        session_id: &str,
        role: String,
        body: String,
        upsert: bool,
    ) -> Result<Option<String>, String> {
        self.op_append_message_with(session_id, role, body, upsert, |_| {})
    }

    /// Normalize public assistant outputs before taking the write lock.
    pub(crate) fn assistant_output(&self, session_id: &str, body: &str) -> String {
        if !body.contains("](") { return body.to_owned(); }
        let workspace = self.read(|data| data.sessions.sessions.iter()
            .find(|session| session.id == session_id).and_then(|session| session.workspace.clone()));
        crate::artifacts::enrich_with_workspace(body, workspace.as_deref().map(std::path::Path::new))
    }

    /// Append the bubble and its accepted-send metadata in one durable write.
    pub(crate) fn op_append_message_with(
        &self, session_id: &str, role: String, body: String, upsert: bool,
        configure: impl FnOnce(&mut Session),
    ) -> Result<Option<String>, String> {
        let body = if role == "assistant" { self.assistant_output(session_id, &body) } else { body };
        self.with_mut(true, false, |d| {
            let cap = d.settings.max_messages as usize;
            let s = &mut d.sessions;
            let sess = match s.sessions.iter_mut().find(|x| x.id == session_id) {
                Some(x) => x,
                None if upsert => {
                    s.sessions.push(Session {
                        id: session_id.to_string(),
                        title: session_id.to_string(),
                        pinned: false,
                        pin_origin: None,
                        workspace: None,
                        workspace_source: None,
                        payload: None,
                        messages: Vec::new(),
                        title_provisional: false,
                        seed_pending_since: None,
                        extra: Map::new(),
                    });
                    if s.active_session_id.is_none() {
                        s.active_session_id = Some(session_id.to_string());
                    }
                    s.sessions.last_mut().expect("just pushed")
                }
                None => return None,
            };
            let id = gen_id("m");
            let mut message_extra = Map::new();
            if role == "user" && crate::session_autonomy_runtime::InternalGuard::active() && body.starts_with("[Linger 主机托管初始化 protocol v1]\n") {
                message_extra.insert("autonomyControl".into(), Value::Bool(true));
            }
            if role == "user" {
                if let Some(dispatch) = crate::workflows::runtime::outgoing_dispatch() {
                    dispatch.stamp(&mut message_extra);
                }
            }
            sess.messages.push(Message {
                id: id.clone(),
                role,
                ts: now_ms(),
                body,
                extra: message_extra,
            });
            if cap > 0 && sess.messages.len() > cap {
                let overflow = sess.messages.len() - cap;
                sess.messages.drain(..overflow);
            }
            configure(sess);
            Some(id)
        })
    }

    /// 同 [`Self::op_append_message_returning_id`]，但 `skip` 与追加在同一把锁里。
    ///
    /// 会话已经在、且 `skip(messages, body)` 为真：不追加，也不重写 `sessions.json`。
    /// 会话不在时不调用 `skip`；`upsert` 为真才建会话并追加。
    pub fn op_append_message_unless<F>(
        &self,
        session_id: &str,
        role: String,
        body: String,
        upsert: bool,
        skip: F,
    ) -> Result<Option<String>, String>
    where
        F: FnOnce(&[Message], &str) -> bool,
    {
        let body = if role == "assistant" { self.assistant_output(session_id, &body) } else { body };
        self.with_sessions_if_dirty(|d| {
            let cap = d.settings.max_messages as usize;
            let sessions = &mut d.sessions;
            let idx = match sessions
                .sessions
                .iter()
                .position(|item| item.id == session_id)
            {
                Some(idx) => {
                    if skip(&sessions.sessions[idx].messages, &body) {
                        return (None, false);
                    }
                    idx
                }
                None if upsert => {
                    sessions.sessions.push(Session {
                        id: session_id.to_string(),
                        title: session_id.to_string(),
                        pinned: false,
                        pin_origin: None,
                        workspace: None,
                        workspace_source: None,
                        payload: None,
                        messages: Vec::new(),
                        title_provisional: false,
                        seed_pending_since: None,
                        extra: Map::new(),
                    });
                    if sessions.active_session_id.is_none() {
                        sessions.active_session_id = Some(session_id.to_string());
                    }
                    sessions.sessions.len() - 1
                }
                None => return (None, false),
            };
            let session = &mut sessions.sessions[idx];
            let id = gen_id("m");
            session.messages.push(Message {
                id: id.clone(),
                role,
                ts: now_ms(),
                body,
                extra: Map::new(),
            });
            if cap > 0 && session.messages.len() > cap {
                let overflow = session.messages.len() - cap;
                session.messages.drain(..overflow);
            }
            (Some(id), true)
        })
    }

    /// 一轮只留最后一条助手答复。
    ///
    /// 最后一条用户消息之后已经有助手气泡：新正文写进最后那条，更早的同轮气泡删掉。
    /// 正文已经在这一轮里，或者就是用户消息上方那条答复：不追加。
    /// 换了一句用户消息之后的新答复才另起一条。
    pub fn op_settle_turn_assistant(
        &self,
        session_id: &str,
        body: String,
    ) -> Result<TurnAssistantWrite, String> {
        self.op_settle_turn_assistant_while(session_id, body, || true)
    }

    /// Validate a native reader's ownership under the same lock as its write.
    /// An alias merge can retire that reader while its desktop poll is in flight.
    pub(crate) fn op_settle_turn_assistant_while(
        &self,
        session_id: &str,
        body: String,
        still_owned: impl FnOnce() -> bool,
    ) -> Result<TurnAssistantWrite, String> {
        self.op_settle_turn_assistant_if(session_id, body, false, |_| still_owned())
    }

    /// Check the observed reply's source against the current history under the
    /// same lock as its write. A newer user may arrive after the DOM was read.
    /// Only a verified new native source may repeat a previous answer verbatim.
    pub(crate) fn op_settle_turn_assistant_if(
        &self,
        session_id: &str,
        body: String,
        allow_repeated_answer: bool,
        belongs_to_turn: impl FnOnce(&[Message]) -> bool,
    ) -> Result<TurnAssistantWrite, String> {
        let body = self.assistant_output(session_id, &body);
        let plain = crate::wait::plain_user_text(&body);
        if plain.is_empty() {
            return Ok(TurnAssistantWrite::Unchanged);
        }
        self.with_sessions_if_dirty(|d| {
            let current = d.sessions.sessions.iter().find(|session| session.id == session_id)
                .map(|session| session.messages.as_slice()).unwrap_or(&[]);
            if !belongs_to_turn(current) {
                return (TurnAssistantWrite::Unchanged, false);
            }
            let cap = d.settings.max_messages as usize;
            let sessions = &mut d.sessions;
            let idx = match sessions
                .sessions
                .iter()
                .position(|item| item.id == session_id)
            {
                Some(idx) => idx,
                None => {
                    sessions.sessions.push(Session {
                        id: session_id.to_string(),
                        title: session_id.to_string(),
                        pinned: false,
                        pin_origin: None,
                        workspace: None,
                        workspace_source: None,
                        payload: None,
                        messages: Vec::new(),
                        title_provisional: false,
                        seed_pending_since: None,
                        extra: Map::new(),
                    });
                    if sessions.active_session_id.is_none() {
                        sessions.active_session_id = Some(session_id.to_string());
                    }
                    sessions.sessions.len() - 1
                }
            };
            let messages = &mut sessions.sessions[idx].messages;
            let last_user = messages.iter().rposition(|message| message.role == "user");
            let turn_start = last_user.map(|index| index + 1).unwrap_or(0);
            let turn_assistants: Vec<usize> = (turn_start..messages.len())
                .filter(|index| messages[*index].role == "assistant")
                .collect();
            if turn_assistants
                .iter()
                .any(|index| message_already_shows(&messages[*index], &plain))
            {
                if turn_assistants.len() <= 1 {
                    return (TurnAssistantWrite::Unchanged, false);
                }
                let keep_at = *turn_assistants.last().expect("len > 1");
                let keep_id = messages[keep_at].id.clone();
                let mut remembered = Vec::new();
                for index in &turn_assistants {
                    collect_shown_plain(&messages[*index], &mut remembered);
                }
                for index in turn_assistants.iter().rev() {
                    if *index != keep_at {
                        messages.remove(*index);
                    }
                }
                if let Some(message) = messages.iter_mut().find(|message| message.id == keep_id) {
                    store_shown_plain(message, &remembered);
                }
                return (TurnAssistantWrite::Updated(keep_id), true);
            }
            if !turn_assistants.is_empty() {
                let keep_at = *turn_assistants.last().expect("nonempty");
                let keep_id = messages[keep_at].id.clone();
                let mut remembered = Vec::new();
                for index in &turn_assistants {
                    collect_shown_plain(&messages[*index], &mut remembered);
                }
                remembered.push(plain.clone());
                for index in turn_assistants.iter().rev() {
                    if *index != keep_at {
                        messages.remove(*index);
                    }
                }
                if let Some(message) = messages.iter_mut().find(|message| message.id == keep_id) {
                    message.body = body;
                    message.ts = now_ms();
                    store_shown_plain(message, &remembered);
                }
                return (TurnAssistantWrite::Updated(keep_id), true);
            }
            if let Some(user_at) = last_user.filter(|_| !allow_repeated_answer) {
                if let Some(previous) = messages[..user_at]
                    .iter()
                    .rev()
                    .find(|message| message.role == "assistant")
                {
                    if message_shows_same_answer(previous, &plain) {
                        return (TurnAssistantWrite::Unchanged, false);
                    }
                }
            }
            let id = gen_id("m");
            let mut message = Message {
                id: id.clone(),
                role: "assistant".into(),
                ts: now_ms(),
                body,
                extra: Map::new(),
            };
            store_shown_plain(&mut message, &[plain]);
            messages.push(message);
            if cap > 0 && messages.len() > cap {
                let overflow = messages.len() - cap;
                messages.drain(..overflow);
            }
            (TurnAssistantWrite::Appended(id), true)
        })
    }

    /// 把推荐候选写进消息 `extra["followups"]`（flatten 后前端读 `message.followups`）。
    ///
    /// trim、丢空串、最多 4 条。空列表会清掉该键。会话或消息不在 → `false`。
    pub fn op_set_message_followups(
        &self,
        session_id: &str,
        message_id: &str,
        items: &[String],
    ) -> Result<bool, String> {
        let followups: Vec<Value> = normalize_followups(items)
            .into_iter()
            .map(Value::String)
            .collect();
        self.with_mut(true, false, |d| {
            let Some(sess) = d.sessions.sessions.iter_mut().find(|x| x.id == session_id) else {
                return false;
            };
            let Some(msg) = sess.messages.iter_mut().find(|m| m.id == message_id) else {
                return false;
            };
            if followups.is_empty() {
                msg.extra.remove("followups");
            } else {
                msg.extra
                    .insert("followups".into(), Value::Array(followups));
            }
            true
        })
    }

    /// Refresh the commands only while the same answer is still in the current turn.
    pub(crate) fn op_refresh_turn_followups(
        &self,
        session_id: &str,
        answer: &str,
        wait_since: Option<i64>,
        items: &[String],
    ) -> Result<bool, String> {
        let items = normalize_followups(items);
        if items.is_empty() {
            return Ok(false);
        }
        let followups = Value::Array(items.into_iter().map(Value::String).collect());
        self.mutate_sessions_if_dirty(|data| {
            let Some(session) = data.sessions.iter_mut().find(|s| s.id == session_id) else {
                return (false, false);
            };
            let last_user = session.messages.iter().rposition(|m| m.role == "user");
            if last_user
                .zip(wait_since)
                .is_some_and(|(index, since)| session.messages[index].ts > since)
            {
                return (false, false);
            }
            let start = last_user.map_or(0, |index| index + 1);
            let Some((index, _)) = turn_followup_host(&session.messages, start) else {
                return (false, false);
            };
            let message = &mut session.messages[index];
            if !bodies_are_same_answer(&message.body, answer)
                || message.extra.get("followups") == Some(&followups)
            {
                return (false, false);
            }
            message.extra.insert("followups".into(), followups);
            (true, true)
        })
    }

    /// 最后一条用户消息之后、最后一条非进度助手气泡上的推荐。
    ///
    /// `Some` 表示这一轮已经有正文（列表可以是空的）。进度行（⏳）不算正文。
    /// 正文自己是空的、后面的进度行上已经记下推荐时，把那份算进来。
    /// `None` 表示还没有正文，调用方不要拿上一轮的推荐来填。
    pub fn current_turn_assistant_followups(&self, session_id: &str) -> Option<Vec<String>> {
        self.read(|data| {
            let session = data.sessions.sessions.iter().find(|item| item.id == session_id)?;
            let last_user = session.messages.iter().rposition(|message| message.role == "user");
            let start = last_user.map(|index| index + 1).unwrap_or(0);
            Some(turn_followup_host(&session.messages, start)?.1)
        })
    }

    /// 推荐该写到哪条气泡上。
    ///
    /// `preferred` 有值就用那条；没有就用本轮最后一条非进度助手气泡。
    /// 返回 `(消息 id, 是否在本轮, 这条上已有的推荐, 正文, 最后一条用户消息的时间)`。
    /// 本轮 = 最后一条用户消息之后。没有用户消息时，时间为 `None`。
    /// 没指定气泡、正文上又是空的时，已有推荐可以来自它后面的进度行。
    pub fn followup_anchor(
        &self,
        session_id: &str,
        preferred: Option<&str>,
    ) -> Option<(String, bool, Vec<String>, String, Option<i64>)> {
        self.read(|data| {
            let session = data.sessions.sessions.iter().find(|item| item.id == session_id)?;
            let last_user = session
                .messages
                .iter()
                .rposition(|message| message.role == "user");
            let (index, existing) = if let Some(id) = preferred {
                let index = session.messages.iter().position(|message| message.id == id)?;
                (index, followups_of(&session.messages[index]))
            } else {
                let start = last_user.map(|index| index + 1).unwrap_or(0);
                turn_followup_host(&session.messages, start)?
            };
            let in_turn = last_user.map(|user| index > user).unwrap_or(true);
            let last_user_ts = last_user.map(|user| session.messages[user].ts);
            let message = &session.messages[index];
            Some((
                message.id.clone(),
                in_turn,
                existing,
                message.body.clone(),
                last_user_ts,
            ))
        })
    }

    /// 把推荐写到本轮最后一条助手气泡上。用户消息已经排在它后面就不动。
    pub fn op_set_followups_on_last_turn_assistant(
        &self,
        session_id: &str,
        items: &[String],
    ) -> Result<bool, String> {
        let Some((id, in_turn, _, _, _)) = self.followup_anchor(session_id, None) else {
            return Ok(false);
        };
        if !in_turn {
            return Ok(false);
        }
        self.op_set_message_followups(session_id, &id, items)
    }

    /// 会话里除了 `message_id` 这一条还有没有别的消息。
    ///
    /// 身份收编前的判据：临时号上只有这条等待自己的消息 → 整条并入；还有别的消息 → 那是
    /// 另一条对话的历史（桥接把空闲号复用给了新对话），只能搬这一条。会话不存在按「没有」算。
    pub fn session_has_messages_other_than(&self, session_id: &str, message_id: &str) -> bool {
        self.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|x| x.id == session_id)
                .is_some_and(|sess| sess.messages.iter().any(|m| m.id != message_id))
        })
    }

    /// 只把一条消息从 `from_id` 搬到 `to_id`，其余一律不动。
    ///
    /// 与 [`Self::op_merge_session`] 相对：那是「临时号整条并入真身」，这条是给「临时号里
    /// 混着别的对话历史」的情形——2026-09-07 真机：桥接把 A 对话空闲下来的号发给了 B 对话的
    /// 首条等待，整条并入就把 A 的十条历史与标题一起搬进了 B 的 composer。这里只搬 B 自己
    /// 的那一条；`from` 留在原地（它是 A 正在用的号，A 的下一条等待还会落到它上面），哪怕搬空
    /// 也不删。目标不存在就以 `to_id` 新建一条只含这条消息的会话（标题缺省等于 id，由等待
    /// 带来的 title 去顶）。
    ///
    /// 返回 false = 源会话或那条消息不存在、或源就是目标。
    pub fn op_move_message(
        &self,
        from_id: &str,
        to_id: &str,
        message_id: &str,
    ) -> Result<bool, String> {
        if from_id == to_id || from_id.is_empty() || to_id.is_empty() || message_id.is_empty() {
            return Ok(false);
        }
        self.with_mut(true, false, |d| {
            let cap = d.settings.max_messages as usize;
            let s = &mut d.sessions;
            let Some(source) = s.sessions.iter_mut().find(|x| x.id == from_id) else {
                return false;
            };
            let Some(pos) = source.messages.iter().position(|m| m.id == message_id) else {
                return false;
            };
            let message = source.messages.remove(pos);
            match s.sessions.iter_mut().find(|x| x.id == to_id) {
                Some(target) => {
                    if !target.messages.iter().any(|m| m.id == message.id) {
                        target.messages.push(message);
                        target.messages.sort_by_key(|m| m.ts);
                    }
                    if cap > 0 && target.messages.len() > cap {
                        let overflow = target.messages.len() - cap;
                        target.messages.drain(..overflow);
                    }
                    // 等待到过了：预建标可以摘了（与 op_merge_session 同一条规则）。
                    target.seed_pending_since = None;
                }
                None => s.sessions.push(Session {
                    id: to_id.to_string(),
                    title: to_id.to_string(),
                    pinned: false,
                    pin_origin: None,
                    workspace: None,
                    workspace_source: None,
                    payload: None,
                    messages: vec![message],
                    title_provisional: false,
                    seed_pending_since: None,
                    extra: Map::new(),
                }),
            }
            true
        })
    }

    /// 给会话盖上工作区的章。**只在现值为空时写**——首次绑定即定终身。
    ///
    /// 不覆盖是这套身份模型的地基：一旦允许后来者改写，另一个项目捡到被回收的会话号后
    /// 就能把章改成自己的，跨项目断言随之失效，回到「标题写着 A 项目、内容是 B 项目的
    /// 回答」那一幕。返回 true = 这一次真的写进去了。
    pub fn op_stamp_workspace(&self, session_id: &str, workspace: &str) -> Result<bool, String> {
        let workspace = workspace.trim();
        if workspace.is_empty() {
            return Ok(false);
        }
        self.mutate_sessions(|s| {
            let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
                return false;
            };
            if sess.workspace.is_some() {
                return false;
            }
            sess.workspace = Some(workspace.to_string());
            sess.workspace_source = Some(WORKSPACE_SOURCE_REPORTED.to_string());
            true
        })
    }

    /// 用权威来源改写工作区的章，**不管现值是什么**。
    ///
    /// 单向门（`op_stamp_workspace`）防的是「捡到回收号的另一个项目把章改成自己的」，
    /// 判据是桥接上报的 cwd——那是进程级的，整个 Cursor 应用共用一个 MCP 进程，压根
    /// 分不开同进程里属于不同仓库的对话。本函数的入参只来自 Cursor 全局库里按对话记的
    /// `composerHeaders.workspaceId`：agent 碰不到、桥接也碰不到，没有被冒名的路径，
    /// 所以它有资格纠正一个盖错的章。返回 true = 路径或来源真的变了。
    pub fn op_restamp_workspace(&self, session_id: &str, workspace: &str) -> Result<bool, String> {
        let workspace = workspace.trim();
        if workspace.is_empty() {
            return Ok(false);
        }
        self.mutate_sessions(|s| {
            let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
                return false;
            };
            let same_path = sess.workspace.as_deref() == Some(workspace);
            let already = same_path
                && sess.workspace_source.as_deref() == Some(WORKSPACE_SOURCE_AUTHORITATIVE);
            if already {
                return false;
            }
            sess.workspace = Some(workspace.to_string());
            sess.workspace_source = Some(WORKSPACE_SOURCE_AUTHORITATIVE.to_string());
            true
        })
    }

    /// 摘掉盖错的工作区章。家目录和编译产物不能当项目，留空后侧栏才进未归类。
    /// 返回 true = 路径或来源原先有值。
    pub fn op_clear_workspace(&self, session_id: &str) -> Result<bool, String> {
        self.mutate_sessions(|s| {
            let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) else {
                return false;
            };
            if sess.workspace.is_none() && sess.workspace_source.is_none() {
                return false;
            }
            sess.workspace = None;
            sess.workspace_source = None;
            true
        })
    }

    /// Grok CLI 的等待按进程 cwd 盖章，来源只能是 reported，侧栏因此不给它画项目组。
    /// 路径已经在、平台是 grok 的，把来源升成 authoritative。不改路径。
    pub fn promote_grok_reported_workspaces(&self) -> Result<usize, String> {
        self.mutate_sessions(|sessions| {
            let mut changed = 0;
            for session in &mut sessions.sessions {
                if session.extra.get("platform").and_then(Value::as_str) != Some("grok") {
                    continue;
                }
                let Some(workspace) = session.workspace.as_deref() else {
                    continue;
                };
                if workspace.trim().is_empty() {
                    continue;
                }
                if session.workspace_source.as_deref() == Some(WORKSPACE_SOURCE_AUTHORITATIVE) {
                    continue;
                }
                session.workspace_source = Some(WORKSPACE_SOURCE_AUTHORITATIVE.to_string());
                changed += 1;
            }
            changed
        })
    }

    /// 删掉被盖进 Linger 自己 `src-tauri` 目录的 Grok 临时号。
    /// 那是内嵌 agent 的进程目录，不是用户项目。
    pub fn discard_toolchain_grok_sessions(&self) -> Result<usize, String> {
        self.mutate_sessions(|sessions| {
            let before = sessions.sessions.len();
            sessions.sessions.retain(|session| {
                let platform = session.extra.get("platform").and_then(Value::as_str);
                if platform != Some("grok") || !crate::cursor_identity::looks_minted(&session.id) {
                    return true;
                }
                let Some(workspace) = session.workspace.as_deref() else {
                    return true;
                };
                !workspace
                    .replace('\\', "/")
                    .to_ascii_lowercase()
                    .ends_with("/linger/src-tauri")
            });
            if sessions
                .active_session_id
                .as_deref()
                .is_some_and(|id| !sessions.sessions.iter().any(|session| session.id == id))
            {
                sessions.active_session_id = None;
            }
            before - sessions.sessions.len()
        })
    }

    /// 把临时会话并进它真正的归属。
    ///
    /// Cursor 攥着 composerId 不给 MCP，等待到达时只能先落在桥接自动发的号上；
    /// 身份要等 6~9 秒后它把工具气泡刷进库才查得出来（`cursor_identity`）。
    /// 认出来之后就靠这个把那条临时标签收编掉，用户看到的是「闪了一下，回到正确的窗口」，
    /// 而不是又多一个孤儿。
    ///
    /// 目标会话不存在就直接改名（连消息带盖章整条搬过去），存在则按消息 id 去重后
    /// 并进去再按时间排——与 `op_restore_session` 同一套并法。
    ///
    /// 返回 false = 没什么可搬的（源不存在、或源就是目标）。
    pub fn op_merge_session(&self, from_id: &str, to_id: &str) -> Result<bool, String> {
        if from_id == to_id || from_id.is_empty() || to_id.is_empty() {
            return Ok(false);
        }
        let _identity = self.reserve_identity_change(from_id, to_id)?;
        let merged = self.with_mut(true, false, |d| {
            let cap = d.settings.max_messages as usize;
            let s = &mut d.sessions;
            let Some(pos) = s.sessions.iter().position(|x| x.id == from_id) else {
                return false;
            };
            let mut source = s.sessions.remove(pos);
            if crate::session_list::auto_reply(&d.settings, from_id, now_ms()).1 {
                source.extra.insert("sessionFixedReplyUsed".into(), Value::Bool(true));
            }
            let followed = s.active_session_id.as_deref() == Some(from_id);

            match s.sessions.iter_mut().find(|x| x.id == to_id) {
                None => {
                    // 目标还不存在：整条改名搬过去，位置保持原样（列表顺序是用户排的）。
                    crate::session_list::record_alias(&mut source, from_id);
                    source.id = to_id.to_string();
                    // 标题缺省等于那串旧 id，搬过去就成了「一个叫 mcp-123-1 的 UUID 会话」。
                    if source.title == from_id {
                        source.title = to_id.to_string();
                    }
                    s.sessions.insert(pos, source);
                }
                Some(target) => {
                    crate::session_list::merge_metadata(target, &source);
                    let known: BTreeSet<String> =
                        target.messages.iter().map(|m| m.id.clone()).collect();
                    target.messages.extend(
                        source
                            .messages
                            .into_iter()
                            .filter(|m| !known.contains(&m.id)),
                    );
                    target.messages.sort_by_key(|m| m.ts);
                    if cap > 0 && target.messages.len() > cap {
                        let overflow = target.messages.len() - cap;
                        target.messages.drain(..overflow);
                    }
                    // 用户没给目标起过名（标题还等于 id，或只是预建时截的占位）时，把临时
                    // 标签上那个由 wait 带来的标题接过去——否则界面上会从一个有名字的标签
                    // 跳回一串 UUID / 停在用户首句上。
                    if (target.title == to_id || target.title_provisional)
                        && source.title != from_id
                    {
                        target.title = source.title;
                        target.title_provisional = source.title_provisional;
                    }
                    // 并进来的那条是等待建出来的：agent 到过了，预建标可以摘了。
                    target.seed_pending_since = None;
                    if target.workspace.is_none() {
                        target.workspace = source.workspace;
                        target.workspace_source = source.workspace_source;
                    }
                    if target.payload.is_none() {
                        target.payload = source.payload;
                    }
                }
            }

            if followed {
                s.active_session_id = Some(to_id.to_string());
            }
            true
        })?;
        if merged {
            crate::busy_auto::rekey_session(self, from_id, to_id);
        }
        Ok(merged)
    }

    /// 可以拿去问 Cursor 死活的会话，按最近一条消息倒序。
    ///
    /// 侧栏要显示「这个对话此刻在不在动」，判据只能是 Cursor 自己的库，而查库要
    /// composerId——会话 id 就是它（身份认出来之后）。`mcp-<pid>-<n>` 那些老会话
    /// 对不上任何对话，查了也是白查，这里直接不收。
    ///
    /// `limit` 封住成本：探针每个候选每拍一次前缀查询，候选无上限就等于把整条侧栏
    /// 变成每秒一遍的全量扫。
    pub fn composer_session_ids(&self, limit: usize) -> Vec<String> {
        self.read(|d| {
            let mut rows: Vec<(i64, &str)> = d
                .sessions
                .sessions
                .iter()
                .filter(|s| crate::cursor_identity::looks_like_composer_id(&s.id))
                .map(|s| {
                    let last = s.messages.last().map(|m| m.ts).unwrap_or(0);
                    (last, s.id.as_str())
                })
                .collect();
            rows.sort_by_key(|(last, _)| std::cmp::Reverse(*last));
            rows.into_iter()
                .take(limit)
                .map(|(_, id)| id.to_string())
                .collect()
        })
    }

    pub fn session_workspace(&self, session_id: &str) -> Option<String> {
        self.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|x| x.id == session_id)
                .and_then(|sess| sess.workspace.clone())
        })
    }

    pub fn session_workspace_source(&self, session_id: &str) -> Option<String> {
        self.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|x| x.id == session_id)
                .and_then(|sess| sess.workspace_source.clone())
        })
    }

    pub fn session_workspace_is_authoritative(&self, session_id: &str) -> bool {
        self.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|x| x.id == session_id)
                .is_some_and(|sess| sess.workspace_is_authoritative())
        })
    }

    pub fn op_update_session_payload(
        &self,
        session_id: &str,
        payload: Option<SessionPayload>,
    ) -> Result<bool, String> {
        self.mutate_sessions(|s| {
            if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == session_id) {
                sess.payload = payload;
                true
            } else {
                false
            }
        })
    }

    /// 恢复会话：精确匹配优先，其次包含匹配（前端文案「找不到包含该 ID 的有效会话」）。
    /// 返回 true = 已恢复（前端以真值判断成功）。
    /// 从回收站恢复。同 id 的会话已经复活时**合并**而不是并排插入。
    ///
    /// 删掉一个会话后，同一个 Cursor 对话再调一次 `wait_for_user_input` 就会按
    /// composerId upsert 出一个新的活动会话，id 与回收站里那条一模一样（自从 sessionId
    /// 改用 composerId 之后这是常态而非巧合）。此时直接 `insert` 会得到两个同 id 会话：
    /// 列表键重复，而所有 `find(|x| x.id == id)` 只命中第一个——另一个既改不了名也删不掉，
    /// 只能靠清空全部会话收场。
    pub fn op_restore_session(&self, id: &str) -> Result<bool, String> {
        self.restore_session_record(id, true)
    }

    pub fn op_restore_session_exact(&self, id: &str) -> Result<bool, String> {
        self.restore_session_record(id, false)
    }

    fn restore_session_record(&self, id: &str, allow_partial: bool) -> Result<bool, String> {
        let account = crate::platforms::grok_bot::read_current_account_id();
        let resolved = self.read(|data| {
            let entries = &data.sessions.deleted_sessions;
            let visible = |entry: &&DeletedSession| crate::session_list::visible(&entry.session, account.as_deref());
            let exact = entries.iter().filter(visible).find(|entry| entry.session.id == id);
            let needle = id.trim();
            exact.or_else(|| {
                if !allow_partial || needle.is_empty() { return None; }
                entries.iter().filter(visible).find(|entry| entry.session.id.contains(needle))
            }).map(|entry| entry.session.id.clone())
        });
        let Some(resolved) = resolved else { return Ok(false) };
        self.guard_recycling(&resolved)?;
        self.with_mut(true, false, |d| {
            let cap = d.settings.max_messages as usize;
            let s = &mut d.sessions;
            let pos = s.deleted_sessions.iter().position(|entry| entry.session.id == resolved
                && crate::session_list::visible(&entry.session, account.as_deref()));
            let Some(pos) = pos else { return false };
            let entry = s.deleted_sessions.remove(pos);
            let Some(live) = s.sessions.iter_mut().find(|x| x.id == entry.session.id) else {
                s.sessions.insert(0, entry.session);
                return true;
            };
            crate::session_list::merge_metadata(live, &entry.session);
            // 归档的是旧消息，活动会话里是删除之后新收的。按 id 去重后并进去再按时间排，
            // 用户要回来的那段历史就接在当前这条会话的前面。
            let known: BTreeSet<String> = live.messages.iter().map(|m| m.id.clone()).collect();
            live.messages.extend(
                entry
                    .session
                    .messages
                    .into_iter()
                    .filter(|m| !known.contains(&m.id)),
            );
            live.messages.sort_by_key(|m| m.ts);
            if cap > 0 && live.messages.len() > cap {
                let overflow = live.messages.len() - cap;
                live.messages.drain(..overflow);
            }
            true
        })
    }

    /// 把一条「预建后从没等到 agent」的会话从回收站原样搬回来。返回 true = 真的搬了。
    ///
    /// 预建会话（用户在 Cursor 里敲的那句）可能在 agent 的第一条等待到来之前就进了回收站：
    /// 空闲清扫误判对面停了（2026-09-07 真机：谓词恒 false 的那两小时收掉了 4 条），或用户
    /// 手动删了。等待一到，`op_append_message(upsert)` 会按同一个 id 建出一条**只有 assistant**
    /// 的新会话，用户那句就永远留在回收站里。这里给等待落盘前一个回头看的机会。
    ///
    /// 只认还挂着 `seed_pending_since` 的条目：它证明这条会话里除了用户那句什么都没有、
    /// agent 从没来过。用户删掉的普通会话（标早被等待落盘摘掉）不在此列——那条对话再来时
    /// 照旧另起一条，是今天的行为。活动列表里已有同 id 时什么都不做，交给 `op_restore_session`
    /// 那套合并逻辑（它是用户手动恢复的路径）。
    pub fn op_revive_recycled_seed(&self, id: &str) -> Result<bool, String> {
        self.with_mut(true, false, |d| {
            let s = &mut d.sessions;
            if s.sessions.iter().any(|x| x.id == id) {
                return false;
            }
            let Some(pos) = s
                .deleted_sessions
                .iter()
                .position(|e| e.session.id == id && e.session.seed_pending_since.is_some())
            else {
                return false;
            };
            let entry = s.deleted_sessions.remove(pos);
            s.sessions.insert(0, entry.session);
            true
        })
    }

    /// 把用户的开场提问补到会话最前面。返回 true = 真的补了。
    ///
    /// 会话是等待 upsert 出来的（以 assistant 消息开头）而用户那句没进来——补丁没加载
    /// （Cursor 3 glass 界面）、对话流首帧晚于等待、预建被收且回收站已被挤掉、或干脆是
    /// 这套机制上线之前的存量会话——这时从 Cursor 自己的库里读回来的那句从这里落进去。
    /// **只在第一条不是用户消息时**才补：第一条已经是用户的话，开场就在，不缺；后面有没有
    /// 面板回复的用户消息无所谓——存量会话都有，它们同样缺开场。空会话没有可以「先于」的
    /// 回答，不补。
    ///
    /// 位置永远是第 0 位（提问先于第一条回答），时间戳保证严格小于首条消息：`ts` 是气泡
    /// 的 `createdAt`（Cursor 刷盘时刻），正常早于等待到达；万一不早（时钟漂移、刷盘极晚），
    /// 退到「首条 ts − 1」，列表顺序与前端按 ts 切的镜像间隙才都对得上。
    /// 标题仍等于 id 时给一个与预建同形的占位标题，留给 agent 的 title 顶掉。不做
    /// `max_messages` 裁剪：裁剪从最旧的开始，会把刚补的这句原地裁掉。
    pub fn op_backfill_user_question(
        &self,
        id: &str,
        body: String,
        ts: Option<i64>,
    ) -> Result<bool, String> {
        let body = crate::mobile::strip_compose_wait_hint(&body);
        self.with_mut(true, false, |d| {
            let Some(sess) = d.sessions.sessions.iter_mut().find(|x| x.id == id) else {
                return false;
            };
            let Some(first) = sess.messages.first() else {
                return false;
            };
            if first.role == "user" {
                return false;
            }
            let first_ts = first.ts;
            let ts = match ts {
                Some(ts) if ts < first_ts => ts,
                _ => first_ts - 1,
            };
            sess.messages.insert(
                0,
                Message {
                    id: gen_id("m"),
                    role: "user".into(),
                    ts,
                    body: body.clone(),
                    extra: Map::new(),
                },
            );
            if sess.title == sess.id {
                sess.title = crate::mobile::compose_title(&body);
                sess.title_provisional = true;
            }
            true
        })
    }

    /// 把这一轮的用户提问接到结果前面。返回 true = 真的写了。
    ///
    /// 离线续聊 / Cursor 里直接敲的字进 Linger 只有对话流预建（只认不认识的会话）和开场
    /// 回填（只补第一条）。后续轮次 wait 落盘只追 assistant，提问就停在镜像折叠的「过程」里。
    /// 这里补那一句：跟会话里**最后一条** user 同文 → 不写（同文无图、库里带图则就地补图）；
    /// **更早的** user 已是这句纯文字 → 也不写（热窗 dump / 库里最新仍是开场，不能再插一遍）；
    /// 末条是 assistant → 插到它前面（ts 严格更小）；末条是另一句 user → 追加。
    /// 会话不存在不建。不做 `max_messages` 裁剪：裁最旧的会把刚插的这句干掉。
    pub fn op_insert_turn_user(
        &self,
        id: &str,
        body: String,
        ts: Option<i64>,
    ) -> Result<bool, String> {
        if id.is_empty() {
            return Ok(false);
        }
        let body = crate::mobile::strip_compose_wait_hint(&body);
        self.with_mut(true, false, |d| {
            let Some(sess) = d.sessions.sessions.iter_mut().find(|x| x.id == id) else {
                return false;
            };
            let incoming_plain = crate::wait::plain_user_text(&body);
            if incoming_plain.is_empty() && !crate::wait::has_embedded_images(&body) {
                return false;
            }
            if let Some(last) = sess.messages.iter_mut().rev().find(|m| m.role == "user") {
                if crate::wait::plain_user_text(&last.body) == incoming_plain {
                    if !crate::wait::has_embedded_images(&last.body)
                        && crate::wait::has_embedded_images(&body)
                    {
                        last.body = body;
                        return true;
                    }
                    return false;
                }
            }
            if sess.messages.iter().any(|m| {
                m.role == "user" && crate::wait::plain_user_text(&m.body) == incoming_plain
            }) {
                return false;
            }
            let last_is_assistant = sess
                .messages
                .last()
                .is_some_and(|last| last.role == "assistant");
            if last_is_assistant {
                let last_ts = sess.messages.last().expect("just checked").ts;
                let ts = match ts {
                    Some(ts) if ts < last_ts => ts,
                    _ => last_ts - 1,
                };
                let at = sess.messages.len() - 1;
                sess.messages.insert(
                    at,
                    Message {
                        id: gen_id("m"),
                        role: "user".into(),
                        ts,
                        body,
                        extra: Map::new(),
                    },
                );
            } else {
                sess.messages.push(Message {
                    id: gen_id("m"),
                    role: "user".into(),
                    ts: ts.unwrap_or_else(now_ms),
                    body,
                    extra: Map::new(),
                });
            }
            true
        })
    }

    pub(crate) fn op_clear_deleted_exact(
        &self,
        expected: &std::collections::BTreeMap<String, u64>,
        account: Option<&str>,
    ) -> Result<Vec<String>, String> {
        if expected.is_empty() {
            return Err("缺少已确认的回收站条目".into());
        }
        let cleared = self.commit_session_metadata(
            |sessions| expected.iter().all(|(id, generation)|
                sessions.recycle_generation(id) == *generation
                    && sessions.deleted_sessions.iter().any(|row| {
                        row.session.id == *id
                            && crate::session_list::visible(&row.session, account)
                    })
            ).then(|| expected.keys().cloned().collect::<std::collections::BTreeSet<_>>()),
            |sessions, ids| sessions.deleted_sessions.retain(|row| !ids.contains(&row.session.id)),
        )?.ok_or("回收站已变化或账号已切换，请刷新后重新确认")?;
        Ok(cleared.into_iter().collect())
    }

    #[cfg(test)]
    pub fn op_clear_deleted(&self) -> Result<(), String> {
        let account = crate::platforms::grok_bot::read_current_account_id();
        self.mutate_sessions(|s| s.deleted_sessions.retain(|row| {
            !crate::session_list::visible(&row.session, account.as_deref())
        }))
    }

    pub(crate) fn manage_account_projection(&self) {
        self.account_managed.store(true, Ordering::SeqCst);
    }

    pub(crate) fn account_transition(&self, changing: bool) {
        self.account_transition.store(changing, Ordering::SeqCst);
    }

    pub(crate) fn stage_account_projection(&self, email: &str, session: &str, token: &str) -> Result<(), String> {
        let _persistence = self.persistence.lock().map_err(|_| "store_write_lock")?;
        let d = self.data.lock().map_err(|_| "store_lock".to_string())?;
        let mut settings = d.settings.clone();
        settings.mobile_account_email = email.into();
        settings.mobile_account_session = session.into();
        settings.mobile_sync_token = token.into();
        settings.extra.insert("accountVaultSchema".into(),serde_json::json!(1));
        drop(d);
        crate::account_vault::durable_write(&self.dir.join(SETTINGS_FILE), &serde_json::to_vec_pretty(&settings).map_err(|_| "settings_encode")?)
    }

    pub(crate) fn publish_account_projection(&self, email: &str, session: &str, token: &str) -> Result<(), String> {
        let _persistence = self.persistence.lock().map_err(|_| "store_write_lock")?;
        let mut d = self.data.lock().map_err(|_| "store_lock".to_string())?;
        d.settings.mobile_account_email = email.into();
        d.settings.mobile_account_session = session.into();
        d.settings.mobile_sync_token = token.into();
        d.settings.extra.insert("accountVaultSchema".into(),serde_json::json!(1));
        Ok(())
    }

    pub fn op_update_settings(&self, settings: Settings) -> Result<(), String> {
        self.with_mut(false, true, |data| {
            let mut settings = settings;
            session_recycle::preserve_current_automation(&mut settings, &data.settings, &data.sessions);
            crate::client_catalog::preserve_defaults(&mut settings, &data.settings);
            data.settings = settings;
        })
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 进程内唯一 id：`<prefix><毫秒>-<计数>`
pub fn gen_id(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "{prefix}{}-{}",
        now_ms(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

pub(crate) fn read_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> T {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return T::default(),
    };
    match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            eprintln!(
                "[store] parse {} failed: {e}; backing up as .corrupt and using defaults",
                path.display()
            );
            let _ = fs::copy(path, path.with_extension("json.corrupt"));
            T::default()
        }
    }
}

fn bump_active_revision(sessions: &mut SessionsFile, before: Option<&str>) {
    if sessions.active_session_id.as_deref() != before {
        sessions.active_revision = sessions.active_revision.saturating_add(1);
    }
}

/// Update the opening title while the caller already holds the store lock.
pub(crate) fn apply_opening_title_from_send(session: &mut Session, text: &str) -> bool {
    if !session.title_provisional { return false; }
    let mut users = session.messages.iter().filter(|m| m.role == "user");
    let Some(first) = users.next() else { return false; };
    if users.next().is_some() { return false; }
    let source = first.workflow_title_source();
    let plain = crate::mobile::strip_compose_wait_hint(&crate::wait::plain_user_text(source.as_deref().unwrap_or(text)));
    if plain.trim().is_empty() { return false; }
    let title = crate::mobile::compose_title(&plain);
    if session.title == title { return false; }
    session.title = title;
    true
}

#[derive(Serialize, Deserialize)]
struct ActiveSelection {
    id: Option<String>,
    revision: u64,
}

fn write_active_sidecar(dir: &Path, id: Option<&str>, revision: u64) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    let path = dir.join(ACTIVE_SESSION_FILE);
    let tmp = dir.join("active-session.txt.tmp");
    let selection = ActiveSelection { id: id.map(str::to_owned), revision };
    let bytes = serde_json::to_vec(&selection).map_err(|e| e.to_string())?;
    fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    if let Err(err) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("rename to {}: {err}", path.display()));
    }
    Ok(())
}

/// Selection order takes precedence over the time spent serializing a snapshot.
/// Plain-text sidecars from older versions still use their original fallback.
fn overlay_active_sidecar(dir: &Path, sessions: &mut SessionsFile) {
    let side_path = dir.join(ACTIVE_SESSION_FILE);
    let side_text = match fs::read_to_string(&side_path) {
        Ok(text) => text,
        Err(_) => return,
    };
    if let Ok(selection) = serde_json::from_str::<ActiveSelection>(&side_text) {
        if selection.revision >= sessions.active_revision
            && selection.id.as_deref().is_none_or(|id| sessions.sessions.iter().any(|row| row.id == id))
        {
            sessions.active_session_id = selection.id;
            sessions.active_revision = selection.revision;
        }
        return;
    }
    let sess_path = dir.join(SESSIONS_FILE);
    match (
        fs::metadata(&side_path)
            .and_then(|meta| meta.modified())
            .ok(),
        fs::metadata(&sess_path)
            .and_then(|meta| meta.modified())
            .ok(),
    ) {
        (Some(side_modified), Some(sessions_modified)) if side_modified < sessions_modified => {
            return;
        }
        _ => {}
    }
    let id = side_text.trim();
    if id.is_empty() {
        sessions.active_session_id = None;
        return;
    }
    if sessions.sessions.iter().any(|session| session.id == id) {
        sessions.active_session_id = Some(id.to_string());
    }
}

/// 先写临时文件再重命名，避免写一半崩溃留下损坏 JSON。
pub(crate) fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    use std::io::{BufWriter, Write};
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let result = (|| {
        let file = fs::File::create(&tmp).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        serde_json::to_writer_pretty(&mut writer, value)
            .map_err(|e| format!("serialize {}: {e}", path.display()))?;
        writer.flush().map_err(|e| format!("write {}: {e}", tmp.display()))?;
        drop(writer);
        fs::rename(&tmp, path).map_err(|e| format!("rename to {}: {e}", path.display()))
    })();
    if result.is_err() { let _ = fs::remove_file(&tmp); }
    result
}

// ---------------------------------------------------------------------------
// 单元测试：读写往返 + 契约键名 + 未知字段透传
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("linger-store-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn sample_session() -> Session {
        Session {
            id: "s1".into(),
            title: "测试会话".into(),
            pinned: true,
            pin_origin: Some("user".into()),
            workspace: Some("C:/lcc/workspace/empty/linger".into()),
            workspace_source: None,
            payload: Some(SessionPayload {
                enabled: true,
                position: "suffix".into(),
                text: "附加内容".into(),
                extra: Map::new(),
            }),
            messages: vec![Message {
                id: "m1".into(),
                role: "user".into(),
                ts: 1_720_000_000_000,
                body: "你好".into(),
                extra: Map::new(),
            }],
            title_provisional: false,
            seed_pending_since: None,
            extra: Map::new(),
        }
    }

    fn session_of(store: &Store, id: &str) -> Session {
        store
            .read(|d| d.sessions.sessions.iter().find(|s| s.id == id).cloned())
            .unwrap_or_else(|| panic!("session {id} should exist"))
    }

    /// 占位标题是给 agent 顶掉的；定稿改名之后临时性结束。
    #[test]
    fn a_provisional_title_is_replaced_by_rename_and_the_flag_clears() {
        let dir = temp_dir("provisional-title");
        let store = Store::load(dir.clone());
        store
            .op_append_message("cmp-1", "user".into(), "帮我改登录页".into(), true)
            .unwrap();
        assert!(store
            .op_set_provisional_title("cmp-1", "帮我改登录页".into())
            .unwrap());
        let seeded = session_of(&store, "cmp-1");
        assert_eq!(seeded.title, "帮我改登录页");
        assert!(seeded.title_provisional);

        assert!(store.op_rename("cmp-1", "登录页深色主题".into()).unwrap());
        let renamed = session_of(&store, "cmp-1");
        assert_eq!(renamed.title, "登录页深色主题");
        assert!(!renamed.title_provisional, "定稿之后不再是占位");

        // 不存在的会话两个 op 都回 false，不凭空建。
        assert!(!store.op_set_provisional_title("ghost", "x".into()).unwrap());
        assert!(!store.op_rename("ghost", "x".into()).unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    /// 占位标题在第一句落盘后立刻换成这句，不必等回复结束。
    #[test]
    fn opening_send_renames_a_provisional_title_before_the_reply() {
        let dir = temp_dir("opening-send-title");
        let store = Store::load(dir.clone());
        store.op_upsert_empty_session("grok-1").unwrap();
        store
            .op_set_provisional_title("grok-1", "linger".into())
            .unwrap();
        let long = "改".repeat(50);
        store
            .op_append_message("grok-1", "user".into(), long.clone(), true)
            .unwrap();
        assert!(store.op_title_opening_from_send("grok-1", &long).unwrap());
        let named = session_of(&store, "grok-1");
        assert_eq!(named.title.chars().count(), 41, "40 个字 + 省略号");
        assert!(named.title_provisional, "agent 的标题之后还能再定稿");

        store
            .op_append_message("grok-1", "user".into(), "第二句不该改名".into(), true)
            .unwrap();
        assert!(!store
            .op_title_opening_from_send("grok-1", "第二句不该改名")
            .unwrap());
        assert_eq!(session_of(&store, "grok-1").title, named.title);

        store.op_upsert_empty_session("kept").unwrap();
        store.op_rename("kept", "我的名字".into()).unwrap();
        store
            .op_append_message("kept", "user".into(), "别覆盖".into(), true)
            .unwrap();
        assert!(!store
            .op_title_opening_from_send("kept", "别覆盖")
            .unwrap());
        assert_eq!(session_of(&store, "kept").title, "我的名字");

        store.op_upsert_empty_session("pic").unwrap();
        store.op_set_provisional_title("pic", "linger".into()).unwrap();
        let image = "![a](data:image/png;base64,aaaa)";
        store
            .op_append_message("pic", "user".into(), image.into(), true)
            .unwrap();
        assert!(!store.op_title_opening_from_send("pic", image).unwrap());
        assert_eq!(session_of(&store, "pic").title, "linger");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_unless_skips_a_duplicate_without_rewriting_sessions() {
        let dir = temp_dir("unless");
        let store = Store::load(dir.clone());
        let created = store
            .op_append_message_unless(
                "s-unless",
                "assistant".into(),
                "第一句".into(),
                true,
                |_, _| false,
            )
            .unwrap();
        assert!(created.is_some());
        assert_eq!(session_of(&store, "s-unless").messages.len(), 1);

        let path = dir.join(SESSIONS_FILE);
        let before = fs::read(&path).unwrap();
        let stamp = fs::metadata(&path).unwrap().modified().unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&path, perms.clone()).unwrap();

        let skipped = store.op_append_message_unless(
            "s-unless",
            "assistant".into(),
            "第二句".into(),
            true,
            |messages, incoming| {
                assert_eq!(messages.len(), 1);
                assert_eq!(messages[0].body, "第一句");
                assert_eq!(incoming, "第二句");
                true
            },
        );
        perms.set_readonly(false);
        fs::set_permissions(&path, perms).unwrap();
        assert!(skipped.unwrap().is_none(), "谓词为真时不追加");
        assert_eq!(session_of(&store, "s-unless").messages.len(), 1);
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "跳过时不重写 sessions.json"
        );
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), stamp);

        let added = store
            .op_append_message_unless(
                "s-unless",
                "assistant".into(),
                "第二句".into(),
                true,
                |_, _| false,
            )
            .unwrap();
        assert!(added.is_some());
        assert_eq!(session_of(&store, "s-unless").messages.len(), 2);

        let missing = store
            .op_append_message_unless(
                "ghost",
                "assistant".into(),
                "不会出现".into(),
                false,
                |_, _| false,
            )
            .unwrap();
        assert!(missing.is_none());
        assert!(store.read(|data| data
            .sessions
            .sessions
            .iter()
            .all(|session| session.id != "ghost")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_empty_session_has_no_messages_and_does_not_rebuild_known_ids() {
        let dir = temp_dir("upsert-empty");
        let store = Store::load(dir.clone());
        assert!(store.op_upsert_empty_session("draft-1").unwrap());
        let draft = session_of(&store, "draft-1");
        assert!(draft.messages.is_empty());
        assert_eq!(
            store.snapshot().sessions.active_session_id.as_deref(),
            Some("draft-1")
        );
        assert!(!store.op_upsert_empty_session("draft-1").unwrap());
        store.op_delete_session("draft-1").unwrap();
        assert!(
            !store.op_upsert_empty_session("draft-1").unwrap(),
            "回收站里的 id 不重建"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn client_navigation_classifies_legacy_metadata_and_all_clients() {
        for (engine, prefix) in [("cursor", "cursor-"), ("grok", "grok-"),
            ("grok-bot", "grokbot-"), ("chatgpt", "chatgpt-"),
            ("claude", "claude-"), ("kiro", "kiro-"), ("antigravity", "antigravity-")] {
            let mut session = sample_session();
            session.id = format!("{prefix}a");
            assert_eq!(session.client_engine(), engine);
            session.id = "mcp-123-1".into();
            session.extra.insert("platform".into(), engine.into());
            assert_eq!(session.client_engine(), engine);
            session.extra.clear();
            session.extra.insert("extra".into(), serde_json::json!({"Platform": engine}));
            assert_eq!(session.client_engine(), engine);
            session.extra.clear();
            session.payload = Some(SessionPayload { extra: serde_json::from_value(
                serde_json::json!({"platform": engine})).unwrap(), ..Default::default() });
            assert_eq!(session.client_engine(), engine);
        }
    }

    #[test]
    fn client_navigation_stop_skips_foreign_clients_and_preserves_history() {
        for (engine, prefix) in [("cursor", "cursor-"), ("grok", "grok-"),
            ("grok-bot", "grokbot-"), ("chatgpt", "chatgpt-"),
            ("claude", "claude-"), ("kiro", "kiro-"), ("antigravity", "antigravity-")] {
            let dir = temp_dir(&format!("client-navigation-stop-{engine}"));
            let store = Store::load(dir.clone());
            let active = format!("{prefix}active");
            let foreign = if engine == "chatgpt" { "grok-foreign" } else { "chatgpt-foreign" };
            for id in [&active, foreign, "mcp-123-1"] {
                store.op_upsert_empty_session(id).unwrap();
            }
            store.mutate_sessions(|s| {
                s.sessions.iter_mut().find(|s| s.id == "mcp-123-1").unwrap()
                    .extra.insert("platform".into(), engine.into());
            }).unwrap();
            store.op_set_active(Some(active.clone())).unwrap();
            let revision = store.read(|data| data.sessions.active_revision);
            assert!(store.op_close_stopped_sessions(&[&active],
                &[foreign.into(), "ghost".into(), active.clone(), "mcp-123-1".into()], revision).unwrap());
            assert_eq!(store.snapshot().sessions.active_session_id.as_deref(), Some("mcp-123-1"));
            store.op_set_active(Some(active.clone())).unwrap();
            let revision = store.read(|data| data.sessions.active_revision);
            assert!(store.op_close_stopped_sessions(&[&active, "mcp-123-1"],
                &[foreign.into(), "mcp-123-1".into()], revision).unwrap());
            assert!(store.snapshot().sessions.active_session_id.is_none());
            assert_eq!(store.snapshot().sessions.sessions.len(), 3);
            assert!(Store::load(dir.clone()).snapshot().sessions.active_session_id.is_none());
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn client_navigation_delete_single_and_batch_stay_in_original_client() {
        for engine in ["cursor", "grok", "grok-bot", "chatgpt", "claude", "kiro", "antigravity"] {
            for batch in [false, true] {
                let dir = temp_dir(&format!("client-navigation-delete-{engine}-{batch}"));
                let store = Store::load(dir.clone());
                for id in ["foreign", "active", "next", "also-delete"] {
                    store.op_upsert_empty_session(id).unwrap();
                }
                store.mutate_sessions(|s| {
                    for session in &mut s.sessions {
                        let platform = if session.id == "foreign" {
                            if engine == "chatgpt" { "grok" } else { "chatgpt" }
                        } else { engine };
                        session.extra.insert("platform".into(), platform.into());
                    }
                    // A foreign row comes before every eligible replacement.
                    s.sessions.sort_by_key(|s| if s.id == "foreign" { 0 } else { 1 });
                }).unwrap();
                store.op_set_active(Some("active".into())).unwrap();
                if batch {
                    store.op_delete_sessions(&["active".into(), "also-delete".into()]).unwrap();
                } else {
                    store.op_delete_session("active").unwrap();
                    store.op_delete_session("also-delete").unwrap();
                }
                assert_eq!(store.snapshot().sessions.active_session_id.as_deref(), Some("next"));
                let restored = Store::load(dir.clone());
                assert_eq!(restored.snapshot().sessions.active_session_id.as_deref(), Some("next"));
                if batch { store.op_delete_sessions(&["next".into()]).unwrap(); }
                else { store.op_delete_session("next").unwrap(); }
                assert!(store.snapshot().sessions.active_session_id.is_none());
                assert_eq!(store.snapshot().sessions.sessions.len(), 1);
                assert!(Store::load(dir.clone()).snapshot().sessions.active_session_id.is_none());
                let _ = fs::remove_dir_all(dir);
            }
        }
    }

    #[test]
    fn client_navigation_browser_fixtures() {
        let mut fixtures = Vec::new();
        for operation in ["stop", "delete", "batch-delete"] {
            for has_next in [true, false] {
                let dir = temp_dir(&format!("client-navigation-browser-{operation}-{has_next}"));
                let store = Store::load(dir.clone());
                for id in ["chatgpt-foreign", "cursor-active", "cursor-next"] {
                    store.op_append_message(id, "assistant".into(),
                        if id == "chatgpt-foreign" { "FOREIGN_CLIENT_HISTORY" } else { "LOCAL_CLIENT_HISTORY" }.into(), true).unwrap();
                }
                if !has_next { store.op_delete_session("cursor-next").unwrap(); }
                store.op_set_active(Some("cursor-active".into())).unwrap();
                let frame = |store: &Store| store.read(|data| serde_json::json!({
                    "sessions": data.sessions.sessions,
                    "activeSessionId": data.sessions.active_session_id,
                    "activeRevision": data.sessions.active_revision,
                }));
                let before = frame(&store);
                match operation {
                    "stop" => {
                        let revision = store.read(|data| data.sessions.active_revision);
                        assert!(store.op_close_stopped_sessions(&["cursor-active"],
                            &["chatgpt-foreign".into(), "cursor-next".into()], revision).unwrap());
                    }
                    "delete" => { assert!(store.op_delete_session("cursor-active").unwrap()); }
                    _ => { assert_eq!(store.op_delete_sessions(&["cursor-active".into()]).unwrap(), 1); }
                }
                assert_eq!(store.snapshot().sessions.active_session_id.as_deref(),
                    if has_next { Some("cursor-next") } else { None });
                fixtures.push(serde_json::json!({"operation": operation, "hasNext": has_next,
                    "before": before, "after": frame(&store)}));
                let _ = fs::remove_dir_all(dir);
            }
        }
        if let Some(path) = std::env::var_os("LINGER_TEST_CLIENT_NAVIGATION_OUTPUT") {
            fs::write(path, serde_json::to_vec_pretty(&fixtures).unwrap()).unwrap();
        }
    }

    #[test]
    fn client_navigation_mixed_batch_does_not_adopt_an_intermediate_foreign_client() {
        for ids in [vec!["cursor-a", "chatgpt-a"], vec!["chatgpt-a", "cursor-a"]] {
            let dir = temp_dir("client-navigation-mixed");
            let store = Store::load(dir.clone());
            for id in ["cursor-a", "chatgpt-a", "chatgpt-b"] {
                store.op_upsert_empty_session(id).unwrap();
            }
            store.op_set_active(Some("cursor-a".into())).unwrap();
            store.op_delete_sessions(&ids.into_iter().map(str::to_string).collect::<Vec<_>>()).unwrap();
            assert!(store.snapshot().sessions.active_session_id.is_none());
            let _ = fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn stop_close_does_not_override_a_newer_manual_selection() {
        let dir = temp_dir("stop-close-selection");
        let store = Store::load(dir.clone());
        for id in ["a", "b"] {
            store.op_upsert_empty_session(id).unwrap();
        }
        store.op_set_active(Some("a".into())).unwrap();
        let revision = store.read(|data| data.sessions.active_revision);
        store.op_set_active(Some("b".into())).unwrap();
        assert!(!store.op_close_stopped_sessions(&["a"], &[], revision).unwrap());
        assert_eq!(store.snapshot().sessions.active_session_id.as_deref(), Some("b"));
        store.op_set_active(Some("a".into())).unwrap();
        assert!(!store.op_close_stopped_sessions(&["a"], &[], revision).unwrap());
        assert_eq!(store.snapshot().sessions.active_session_id.as_deref(), Some("a"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_close_skips_stopped_and_missing_candidates() {
        let dir = temp_dir("stop-close-candidates");
        let store = Store::load(dir.clone());
        for id in ["a", "b"] {
            store.op_upsert_empty_session(id).unwrap();
        }
        let revision = store.read(|data| data.sessions.active_revision);
        assert!(store.op_close_stopped_sessions(
            &["a", "b"], &["ghost".into(), "a".into(), "b".into()], revision,
        ).unwrap());
        assert!(store.snapshot().sessions.active_session_id.is_none());
        assert_eq!(store.snapshot().sessions.sessions.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rekey_session_moves_messages_and_active_and_is_not_a_composer_id() {
        let dir = temp_dir("rekey");
        let store = Store::load(dir.clone());
        store
            .op_append_message("old", "user".into(), "hi".into(), true)
            .unwrap();
        store.op_set_active(Some("old".into())).unwrap();
        let grok_id = "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        assert!(store.op_rekey_session("old", grok_id).unwrap());
        assert!(!store.knows_session("old"));
        let sess = session_of(&store, grok_id);
        assert_eq!(sess.messages.len(), 1);
        assert_eq!(
            store.snapshot().sessions.active_session_id.as_deref(),
            Some(grok_id)
        );
        assert!(!crate::cursor_identity::looks_like_composer_id(grok_id));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn switching_the_active_session_keeps_the_transcript_file_and_reloads() {
        let dir = temp_dir("active-fast");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "user".into(), "one".into(), true)
            .unwrap();
        store
            .op_append_message("s2", "user".into(), "two".into(), true)
            .unwrap();
        let path = dir.join(SESSIONS_FILE);
        let before = fs::read(&path).unwrap();
        store.op_set_active(Some("s2".into())).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "切换会话不能重写整份消息文件"
        );
        assert_eq!(
            store.snapshot().sessions.active_session_id.as_deref(),
            Some("s2")
        );
        let reloaded = Store::load(dir.clone());
        assert_eq!(
            reloaded.snapshot().sessions.active_session_id.as_deref(),
            Some("s2")
        );
        store.op_set_active(Some("s2".into())).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before, "再点同一条也不写大文件");
        store.op_rename("s2", "renamed".into()).unwrap();
        fs::remove_file(dir.join(ACTIVE_SESSION_FILE)).unwrap();
        let from_transcript = Store::load(dir.clone());
        assert_eq!(
            from_transcript
                .snapshot()
                .sessions
                .active_session_id
                .as_deref(),
            Some("s2"),
            "下一次消息保存会把活动会话写回大文件"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn active_selection_reads_legacy_text_and_retains_newer_snapshot_revision() {
        let dir = temp_dir("legacy-active-revision");
        let store = Store::load(dir.clone());
        store.op_upsert_empty_session("old").unwrap();
        store.op_upsert_empty_session("latest").unwrap();
        fs::write(dir.join(ACTIVE_SESSION_FILE), "latest").unwrap();
        let loaded = Store::load(dir.clone());
        assert_eq!(loaded.snapshot().sessions.active_session_id.as_deref(), Some("latest"));
        let revision = loaded.op_set_active(None).unwrap();
        loaded.op_rename("old", "modified".into()).unwrap();
        write_active_sidecar(&dir, Some("latest"), revision - 1).unwrap();
        let loaded = Store::load(dir.clone()).snapshot();
        assert_eq!(loaded.sessions.active_session_id, None);
        assert_eq!(loaded.sessions.active_revision, revision);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 两个新字段缺省时不进 JSON（旧版 Linger 读新文件零差异），旧 JSON 缺键读成缺省。
    #[test]
    fn provisional_and_seed_marks_stay_out_of_json_when_unset() {
        let plain = serde_json::to_value(sample_session()).unwrap();
        assert!(plain.get("title_provisional").is_none());
        assert!(plain.get("seed_pending_since").is_none());

        let mut marked = sample_session();
        marked.title_provisional = true;
        marked.seed_pending_since = Some(42);
        let json = serde_json::to_value(&marked).unwrap();
        assert_eq!(json["title_provisional"], true);
        assert_eq!(json["seed_pending_since"], 42);

        let legacy: Session = serde_json::from_value(serde_json::json!({
            "id": "old", "title": "old", "messages": []
        }))
        .unwrap();
        assert!(!legacy.title_provisional);
        assert_eq!(legacy.seed_pending_since, None);
        // 新文件被旧结构读到时这两个键会落进 extra——这里反过来确认它们**不会**被当成 extra 留下。
        let back: Session = serde_json::from_value(json).unwrap();
        assert!(back.extra.is_empty());
        assert_eq!(back, marked);
    }

    /// 预建判「该不该建」要连回收站一起看：刚被用户删掉的会话不能因为对面还在滚就被造回来。
    #[test]
    fn scoped_trash_clear_never_removes_new_generation_or_new_entry() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().to_path_buf());
        store.op_upsert_empty_session("first").unwrap();
        store.op_recycle_sessions(&["first".into()]).unwrap();
        let original = store.read(|d| d.sessions.recycle_generation("first"));
        let first = std::collections::BTreeMap::from([("first".to_owned(), original)]);
        store.op_upsert_empty_session("new").unwrap();
        store.op_recycle_sessions(&["new".into()]).unwrap();
        assert_eq!(store.op_clear_deleted_exact(&first, None).unwrap(), vec!["first".to_owned()]);
        assert!(store.read(|d| d.sessions.deleted_sessions.iter().any(|row| row.session.id == "new")));

        let stale = store.read(|d| d.sessions.recycle_generation("new"));
        store.op_restore_session_exact("new").unwrap();
        store.op_recycle_sessions(&["new".into()]).unwrap();
        let stale = std::collections::BTreeMap::from([("new".to_owned(), stale)]);
        assert!(store.op_clear_deleted_exact(&stale, None).is_err());
        assert!(store.read(|d| d.sessions.deleted_sessions.iter().any(|row| row.session.id == "new")));
    }

    #[test]
    fn scoped_trash_clear_rechecks_current_bot_account_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().to_path_buf());
        let bot = "grokbot-review-fixture";
        store.op_upsert_empty_session(bot).unwrap();
        store.mutate_sessions(|sessions| {
            sessions.sessions.iter_mut().find(|row| row.id == bot).unwrap().extra
                .insert("botAccountId".into(), serde_json::json!("fixture-a"));
        }).unwrap();
        store.op_recycle_sessions(&[bot.into()]).unwrap();
        let generation = store.read(|d| d.sessions.recycle_generation(bot));
        let expected = std::collections::BTreeMap::from([(bot.to_owned(), generation)]);
        assert!(store.op_clear_deleted_exact(&expected, Some("fixture-b")).is_err());
        assert!(store.read(|d| d.sessions.deleted_sessions.iter().any(|row| row.session.id == bot)));
        assert_eq!(store.op_clear_deleted_exact(&expected, Some("fixture-a")).unwrap(), vec![bot.to_owned()]);
    }

    #[test]
    fn knows_session_sees_live_and_recycled_sessions() {
        let dir = temp_dir("knows-session");
        let store = Store::load(dir.clone());
        assert!(!store.knows_session("cmp-1"));
        store
            .op_append_message("cmp-1", "user".into(), "hi".into(), true)
            .unwrap();
        assert!(store.knows_session("cmp-1"));
        assert!(store.op_delete_session("cmp-1").unwrap());
        assert!(store.knows_session("cmp-1"), "进了回收站仍然算认识");
        store.op_clear_deleted().unwrap();
        assert!(!store.knows_session("cmp-1"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn promote_grok_reported_workspace_becomes_authoritative() {
        let dir = temp_dir("promote-grok");
        let store = Store::load(dir.clone());
        store.op_upsert_empty_session("mcp-1-1").unwrap();
        store
            .op_stamp_workspace("mcp-1-1", "C:/lcc/workspace/empty/linger")
            .unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
            })
            .unwrap();
        store.op_upsert_empty_session("mcp-2-1").unwrap();
        store.op_stamp_workspace("mcp-2-1", "C:/ws/cursor").unwrap();
        assert_eq!(store.promote_grok_reported_workspaces().unwrap(), 1);
        store.read(|data| {
            let grok = data
                .sessions
                .sessions
                .iter()
                .find(|session| session.id == "mcp-1-1")
                .unwrap();
            assert_eq!(
                grok.workspace_source.as_deref(),
                Some(WORKSPACE_SOURCE_AUTHORITATIVE)
            );
            assert_eq!(
                grok.workspace.as_deref(),
                Some("C:/lcc/workspace/empty/linger")
            );
            let cursor = data
                .sessions
                .sessions
                .iter()
                .find(|session| session.id == "mcp-2-1")
                .unwrap();
            assert_eq!(
                cursor.workspace_source.as_deref(),
                Some(WORKSPACE_SOURCE_REPORTED)
            );
        });
        assert_eq!(store.promote_grok_reported_workspaces().unwrap(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn op_clear_workspace_after_bad_cli_cwd() {
        let dir = temp_dir("clear-cli-cwd");
        let store = Store::load(dir.clone());
        store.op_upsert_empty_session("mcp-32752-1").unwrap();
        assert!(
            !store.op_clear_workspace("mcp-32752-1").unwrap(),
            "本来就没章"
        );
        store
            .op_restamp_workspace(
                "mcp-32752-1",
                "C:/lcc/workspace/empty/linger/src-tauri/target/release",
            )
            .unwrap();
        assert!(store.op_clear_workspace("mcp-32752-1").unwrap());
        store.read(|data| {
            let session = data
                .sessions
                .sessions
                .iter()
                .find(|session| session.id == "mcp-32752-1")
                .unwrap();
            assert_eq!(session.workspace, None);
            assert_eq!(session.workspace_source, None);
        });
        assert!(!store.op_clear_workspace("mcp-32752-1").unwrap());
        assert!(!store.op_clear_workspace("missing").unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discard_toolchain_grok_sessions_drops_src_tauri_only() {
        let dir = temp_dir("drop-toolchain");
        let store = Store::load(dir.clone());
        store.op_upsert_empty_session("mcp-14824-1").unwrap();
        store
            .op_restamp_workspace("mcp-14824-1", "C:/lcc/workspace/empty/linger/src-tauri")
            .unwrap();
        store
            .mutate_sessions(|sessions| {
                sessions.sessions[0]
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
                sessions.active_session_id = Some("mcp-14824-1".into());
            })
            .unwrap();
        store.op_upsert_empty_session("mcp-42784-2").unwrap();
        store
            .op_restamp_workspace("mcp-42784-2", "C:/lcc/workspace/hellome")
            .unwrap();
        store
            .mutate_sessions(|sessions| {
                let session = sessions
                    .sessions
                    .iter_mut()
                    .find(|item| item.id == "mcp-42784-2")
                    .unwrap();
                session
                    .extra
                    .insert("platform".into(), Value::String("grok".into()));
            })
            .unwrap();
        assert_eq!(store.discard_toolchain_grok_sessions().unwrap(), 1);
        store.read(|data| {
            assert!(data
                .sessions
                .sessions
                .iter()
                .all(|session| session.id != "mcp-14824-1"));
            assert!(data
                .sessions
                .sessions
                .iter()
                .any(|session| session.id == "mcp-42784-2"));
            assert_eq!(
                data.sessions.active_session_id.as_deref(),
                Some("mcp-42784-2")
            );
        });
        let _ = fs::remove_dir_all(&dir);
    }

    /// 临时号重发只认「恰好一条」UUID 末条 assistant；两条同文不猜。
    #[test]
    fn unique_composer_last_assistant_is_exact_or_absent() {
        let dir = temp_dir("unique-last-assistant");
        let store = Store::load(dir.clone());
        let a = "c07259fd-1629-480c-a189-ba3e9ae070de";
        let b = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(a, "user".into(), "问".into(), true)
            .unwrap();
        store
            .op_append_message(a, "assistant".into(), "同一句回答".into(), true)
            .unwrap();
        assert!(store.op_restamp_workspace(a, "C:/ws/linger").unwrap());
        assert_eq!(
            store
                .unique_composer_id_with_last_assistant("同一句回答", Some("C:/ws/linger"))
                .as_deref(),
            Some(a)
        );
        assert_eq!(
            store.unique_composer_id_with_last_assistant("同一句回答", None),
            None,
            "没有工作区 hint 不跨库猜"
        );
        assert_eq!(
            store.unique_composer_id_with_last_assistant("别的", Some("C:/ws/linger")),
            None
        );
        assert_eq!(
            store.unique_composer_id_with_last_assistant("", Some("C:/ws/linger")),
            None
        );

        store
            .op_append_message(b, "assistant".into(), "同一句回答".into(), true)
            .unwrap();
        assert!(store.op_restamp_workspace(b, "C:/ws/linger").unwrap());
        assert_eq!(
            store.unique_composer_id_with_last_assistant("同一句回答", Some("C:/ws/linger")),
            None,
            "同组两条 UUID 同文不猜"
        );
        store
            .op_append_message(
                "mcp-45824-13",
                "assistant".into(),
                "同一句回答".into(),
                true,
            )
            .unwrap();
        assert_eq!(
            store.unique_composer_id_with_last_assistant("同一句回答", Some("C:/ws/linger")),
            None,
            "临时号不算候选人"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_composer_title_is_exact_or_absent() {
        let dir = temp_dir("unique-title");
        let store = Store::load(dir.clone());
        let a = "c07259fd-1629-480c-a189-ba3e9ae070de";
        let b = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(a, "user".into(), "问".into(), true)
            .unwrap();
        store.op_rename(a, "对话分组问题".into()).unwrap();
        assert!(store.op_restamp_workspace(a, "C:/ws/linger").unwrap());
        assert_eq!(
            store
                .unique_composer_id_with_title("对话分组问题", Some("C:/ws/linger"))
                .as_deref(),
            Some(a)
        );
        assert_eq!(
            store.unique_composer_id_with_title(" 对话分组问题 ", Some("C:/ws/linger")),
            Some(a.to_string())
        );
        assert_eq!(
            store.unique_composer_id_with_title("对话分组问题", None),
            None,
            "没有工作区 hint 不跨库猜"
        );
        assert_eq!(
            store.unique_composer_id_with_title("别的", Some("C:/ws/linger")),
            None
        );
        assert_eq!(
            store.unique_composer_id_with_title("", Some("C:/ws/linger")),
            None
        );
        store
            .op_append_message("mcp-1-1", "assistant".into(), "x".into(), true)
            .unwrap();
        store.op_rename("mcp-1-1", "对话分组问题".into()).unwrap();
        assert_eq!(
            store
                .unique_composer_id_with_title("对话分组问题", Some("C:/ws/linger"))
                .as_deref(),
            Some(a),
            "临时号不算候选人"
        );
        store
            .op_append_message(b, "user".into(), "另一问".into(), true)
            .unwrap();
        store.op_rename(b, "对话分组问题".into()).unwrap();
        assert!(store.op_restamp_workspace(b, "C:/ws/linger").unwrap());
        assert_eq!(
            store.unique_composer_id_with_title("对话分组问题", Some("C:/ws/linger")),
            None,
            "同组两条 UUID 同标题不猜"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_authoritative_title_ignores_reported_and_collisions() {
        let dir = temp_dir("unique-auth-title");
        let store = Store::load(dir.clone());
        let real = "5b35a4f5-53e0-4879-bcf5-9f9b2b273615";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_rename(real, "为什么创建了新会话".into()).unwrap();
        assert!(store.op_restamp_workspace(real, "C:/ws/linger").unwrap());
        assert_eq!(
            store
                .unique_authoritative_composer_id_with_title("为什么创建了新会话")
                .as_deref(),
            Some(real)
        );
        assert_eq!(
            store.unique_authoritative_composer_id_with_title(" 为什么创建了新会话 "),
            Some(real.to_string())
        );
        assert_eq!(store.unique_authoritative_composer_id_with_title(""), None);

        let reported = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(reported, "user".into(), "问".into(), true)
            .unwrap();
        store.op_rename(reported, "只有上报".into()).unwrap();
        store.op_stamp_workspace(reported, "C:/ws/linger").unwrap();
        assert_eq!(
            store.unique_authoritative_composer_id_with_title("只有上报"),
            None,
            "只有 reported 章不命中"
        );

        store
            .op_append_message("mcp-49820-7", "assistant".into(), "影子".into(), true)
            .unwrap();
        store
            .op_rename("mcp-49820-7", "为什么创建了新会话".into())
            .unwrap();
        assert_eq!(
            store
                .unique_authoritative_composer_id_with_title("为什么创建了新会话")
                .as_deref(),
            Some(real),
            "临时号不算候选人"
        );

        let other = "7ec40e55-632d-4007-9739-79f3c578b266";
        store
            .op_append_message(other, "user".into(), "另一问".into(), true)
            .unwrap();
        store.op_rename(other, "为什么创建了新会话".into()).unwrap();
        assert!(store.op_restamp_workspace(other, "C:/ws/hellome").unwrap());
        assert_eq!(
            store.unique_authoritative_composer_id_with_title("为什么创建了新会话"),
            None,
            "两条权威 UUID 同标题不猜"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 影子消息全是某条 UUID 的子集才进回收站；不是子集、或两条 UUID 都能盖住，都不动。
    #[test]
    fn discard_redundant_minted_sessions_only_removes_covered_ghosts() {
        let dir = temp_dir("discard-minted");
        let store = Store::load(dir.clone());
        let real = "c07259fd-1629-480c-a189-ba3e9ae070de";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store
            .op_append_message(real, "assistant".into(), "答".into(), true)
            .unwrap();
        store
            .op_append_message("mcp-45824-13", "assistant".into(), "答".into(), true)
            .unwrap();
        store
            .op_rename("mcp-45824-13", "本地后端 sit 启动规则".into())
            .unwrap();

        store
            .op_append_message(
                "mcp-25856-2",
                "assistant".into(),
                "只有影子有的话".into(),
                true,
            )
            .unwrap();
        let other = "11111111-2222-3333-4444-555555555555";
        let third = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(other, "assistant".into(), "两边都有".into(), true)
            .unwrap();
        store
            .op_append_message(third, "assistant".into(), "两边都有".into(), true)
            .unwrap();
        store
            .op_append_message("mcp-1-1", "assistant".into(), "两边都有".into(), true)
            .unwrap();

        assert_eq!(store.discard_redundant_minted_sessions(), 1);
        assert!(!store.read(|d| d.sessions.sessions.iter().any(|s| s.id == "mcp-45824-13")));
        assert!(store.knows_session("mcp-45824-13"), "进了回收站仍然算认识");
        assert!(
            store.read(|d| d.sessions.sessions.iter().any(|s| s.id == "mcp-25856-2")),
            "不是子集，留下"
        );
        assert!(
            store.read(|d| d.sessions.sessions.iter().any(|s| s.id == "mcp-1-1")),
            "两条 UUID 都能盖住，不猜"
        );
        assert_eq!(store.discard_redundant_minted_sessions(), 0, "幂等");

        let _ = fs::remove_dir_all(&dir);
    }

    /// 重启后新铸的影子往往不是真身的消息子集：只靠唯一同标题并进去。
    #[test]
    fn adopt_minted_by_unique_title_merges_same_title_ghosts() {
        let dir = temp_dir("adopt-minted-title");
        let store = Store::load(dir.clone());
        let real = "6771e5e8-68a3-444a-b7bc-ac565bb8c549";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_rename(real, "模板多店共享".into()).unwrap();
        store.op_restamp_workspace(real, "C:/ws/xianyu").unwrap();
        store
            .op_append_message(
                "mcp-49820-2",
                "assistant".into(),
                "只有影子有的新句".into(),
                true,
            )
            .unwrap();
        store
            .op_rename("mcp-49820-2", "模板多店共享".into())
            .unwrap();
        store
            .op_append_message("mcp-49820-3", "assistant".into(), "另一条影子".into(), true)
            .unwrap();
        store
            .op_rename("mcp-49820-3", "模板多店共享".into())
            .unwrap();

        assert_eq!(
            store.adopt_minted_by_unique_title(),
            0,
            "minted 无权威章不得并"
        );
        store
            .op_restamp_workspace("mcp-49820-2", "C:/ws/xianyu")
            .unwrap();
        store
            .op_restamp_workspace("mcp-49820-3", "C:/ws/xianyu")
            .unwrap();
        assert_eq!(store.adopt_minted_by_unique_title(), 2);
        assert!(!store.read(|d| d.sessions.sessions.iter().any(|s| s.id == "mcp-49820-2")));
        assert!(!store.read(|d| d.sessions.sessions.iter().any(|s| s.id == "mcp-49820-3")));
        assert!(store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == real)
                .is_some_and(|s| {
                    s.messages.iter().any(|m| m.body == "只有影子有的新句")
                        && s.messages.iter().any(|m| m.body == "另一条影子")
                })
        }));
        assert_eq!(store.adopt_minted_by_unique_title(), 0, "幂等");

        let linger = "be0bcd8a-f823-4a40-aef0-7cfd5a532a12";
        let other = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(linger, "user".into(), "折叠".into(), true)
            .unwrap();
        store.op_rename(linger, "会话列表一键折叠".into()).unwrap();
        store.op_restamp_workspace(linger, "C:/ws/linger").unwrap();
        store
            .op_append_message(other, "user".into(), "另一窗".into(), true)
            .unwrap();
        store.op_rename(other, "会话列表一键折叠".into()).unwrap();
        store.op_restamp_workspace(other, "C:/ws/hellome").unwrap();
        store
            .op_append_message("mcp-1-1", "assistant".into(), "撞标题".into(), true)
            .unwrap();
        store
            .op_rename("mcp-1-1", "会话列表一键折叠".into())
            .unwrap();
        assert_eq!(
            store.adopt_minted_by_unique_title(),
            0,
            "两条 UUID 同标题不收"
        );

        store
            .op_append_message("mcp-2-2", "assistant".into(), "跨库".into(), true)
            .unwrap();
        store.op_rename("mcp-2-2", "模板多店共享".into()).unwrap();
        store.op_stamp_workspace("mcp-2-2", "C:/ws/linger").unwrap();
        assert_eq!(
            store.adopt_minted_by_unique_title(),
            0,
            "上报章或工作区对不上不收"
        );
        store
            .op_append_message("mcp-2-4", "assistant".into(), "同库上报".into(), true)
            .unwrap();
        store.op_rename("mcp-2-4", "模板多店共享".into()).unwrap();
        store.op_stamp_workspace("mcp-2-4", "C:/ws/xianyu").unwrap();
        assert_eq!(
            store.adopt_minted_by_unique_title(),
            0,
            "minted 只有上报章不并"
        );
        assert!(store.read(|d| d.sessions.sessions.iter().any(|s| s.id == "mcp-2-2")));

        store
            .op_append_message("mcp-3-3", "assistant".into(), "无名".into(), true)
            .unwrap();
        assert_eq!(
            store.adopt_minted_by_unique_title(),
            0,
            "标题还等于自己的 id 不收"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 清扫名单只收还挂着标、且没被置顶的；改名与显式清标都能摘掉；本来没标时清标不落盘。
    #[test]
    fn seed_pending_marks_are_listed_without_pinned_and_cleared_by_rename() {
        let dir = temp_dir("seed-pending");
        let store = Store::load(dir.clone());
        for id in ["a", "b", "c", "plain"] {
            store
                .op_append_message(id, "user".into(), "hi".into(), true)
                .unwrap();
        }
        for id in ["a", "b", "c"] {
            assert!(store.op_mark_seed_pending(id, 1_000).unwrap());
        }
        assert!(!store.op_mark_seed_pending("ghost", 1_000).unwrap());
        assert_eq!(store.seed_pending_sessions(), vec!["a", "b", "c"]);
        assert_eq!(session_of(&store, "a").seed_pending_since, Some(1_000));

        assert!(store.op_toggle_pin("b").unwrap());
        assert_eq!(
            store.seed_pending_sessions(),
            vec!["a", "c"],
            "置顶的不进清扫名单"
        );

        assert!(store.op_rename("a", "我要留着".into()).unwrap());
        assert_eq!(
            session_of(&store, "a").seed_pending_since,
            None,
            "改名 = 用户动过手"
        );

        assert!(store.op_clear_seed_pending("c").unwrap());
        assert!(
            !store.op_clear_seed_pending("c").unwrap(),
            "已经没标了，第二次是空操作"
        );
        assert!(!store.op_clear_seed_pending("plain").unwrap());
        assert!(!store.op_clear_seed_pending("ghost").unwrap());
        assert!(store.seed_pending_sessions().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 第一条等待贴回预建：同组恰好一条才认；两条同组、或工作区对不上，都不猜。
    #[test]
    fn unique_seed_pending_for_workspace_only_answers_when_exactly_one_matches() {
        let dir = temp_dir("unique-seed");
        let store = Store::load(dir.clone());
        let linger = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let other = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(linger, "user".into(), "在 linger 问".into(), true)
            .unwrap();
        store
            .op_append_message(other, "user".into(), "在别的项目问".into(), true)
            .unwrap();
        assert!(store.op_mark_seed_pending(linger, 1_000).unwrap());
        assert!(store.op_mark_seed_pending(other, 1_000).unwrap());
        assert!(store.op_restamp_workspace(linger, "C:/ws/linger").unwrap());
        assert!(store.op_restamp_workspace(other, "C:/ws/alpha").unwrap());

        assert_eq!(
            store
                .unique_seed_pending_for_workspace(Some("C:/ws/linger"))
                .as_deref(),
            Some(linger)
        );
        assert_eq!(
            store
                .unique_seed_pending_for_workspace(Some("C:/ws/alpha"))
                .as_deref(),
            Some(other)
        );
        assert_eq!(
            store.unique_seed_pending_for_workspace(Some("C:/ws/missing")),
            None,
            "对不上的工作区不猜"
        );
        assert_eq!(
            store.unique_seed_pending_for_workspace(None),
            None,
            "全库两条预建不猜"
        );

        assert!(store.op_clear_seed_pending(other).unwrap());
        assert_eq!(
            store.unique_seed_pending_for_workspace(None).as_deref(),
            Some(linger),
            "全库只剩一条预建才认"
        );

        let twin = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
        store
            .op_append_message(twin, "user".into(), "同组第二条".into(), true)
            .unwrap();
        assert!(store.op_mark_seed_pending(twin, 2_000).unwrap());
        assert!(store.op_restamp_workspace(twin, "C:/ws/linger").unwrap());
        assert_eq!(
            store.unique_seed_pending_for_workspace(Some("C:/ws/linger")),
            None,
            "同组两条不猜"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 补丁身份晚到时，`mcp-*` 临时标签并进预建会话：占位标题让位给等待带来的标题，预建标摘掉。
    #[test]
    fn merging_into_a_provisionally_titled_target_takes_the_sources_title() {
        let dir = temp_dir("merge-provisional");
        let store = Store::load(dir.clone());
        store
            .op_append_message("composer-uuid", "user".into(), "帮我改登录页".into(), true)
            .unwrap();
        store
            .op_set_provisional_title("composer-uuid", "帮我改登录页".into())
            .unwrap();
        store.op_mark_seed_pending("composer-uuid", 1_000).unwrap();
        store
            .op_append_message("mcp-42-1", "assistant".into(), "改好了".into(), true)
            .unwrap();
        store
            .op_rename("mcp-42-1", "登录页深色主题".into())
            .unwrap();

        assert!(store.op_merge_session("mcp-42-1", "composer-uuid").unwrap());
        let merged = session_of(&store, "composer-uuid");
        assert_eq!(
            merged.title, "登录页深色主题",
            "占位标题让位给等待带来的标题"
        );
        assert!(!merged.title_provisional);
        assert_eq!(merged.seed_pending_since, None, "agent 到过了，预建标摘掉");
        assert_eq!(merged.messages.len(), 2);
        assert_eq!(merged.messages[0].role, "user");
        assert_eq!(merged.messages[1].role, "assistant");

        // 用户定稿过的目标标题不让位（沿用既有语义）。
        store
            .op_append_message("kept", "user".into(), "x".into(), true)
            .unwrap();
        store.op_rename("kept", "我的名字".into()).unwrap();
        store
            .op_append_message("mcp-42-2", "assistant".into(), "y".into(), true)
            .unwrap();
        store.op_rename("mcp-42-2", "别的名字".into()).unwrap();
        assert!(store.op_merge_session("mcp-42-2", "kept").unwrap());
        assert_eq!(session_of(&store, "kept").title, "我的名字");

        let _ = fs::remove_dir_all(&dir);
    }

    /// 预建会话被空闲清扫收进回收站后，等待落盘前把它原样搬回来：用户那句、占位标题都在。
    #[test]
    fn a_recycled_seed_is_revived_with_the_users_line_when_asked() {
        let dir = temp_dir("revive-seed");
        let store = Store::load(dir.clone());
        store
            .op_append_message("composer-uuid", "user".into(), "帮我改登录页".into(), true)
            .unwrap();
        store
            .op_set_provisional_title("composer-uuid", "帮我改登录页".into())
            .unwrap();
        store.op_mark_seed_pending("composer-uuid", 1_000).unwrap();
        assert!(
            store.op_delete_session("composer-uuid").unwrap(),
            "= 清扫收进回收站"
        );
        assert!(store.read(|d| d.sessions.sessions.is_empty()));

        assert!(store.op_revive_recycled_seed("composer-uuid").unwrap());
        let revived = session_of(&store, "composer-uuid");
        assert_eq!(revived.messages.len(), 1);
        assert_eq!(revived.messages[0].role, "user");
        assert_eq!(revived.messages[0].body, "帮我改登录页");
        assert!(
            revived.title_provisional,
            "占位标题原样带回，仍等 agent 的 title 顶掉"
        );
        assert_eq!(
            revived.seed_pending_since,
            Some(1_000),
            "标由等待落盘去摘，这里不动"
        );
        assert!(
            store.read(|d| d.sessions.deleted_sessions.is_empty()),
            "回收站里没了"
        );
        assert!(
            !store.op_revive_recycled_seed("composer-uuid").unwrap(),
            "已经活着，第二次是空操作"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 只复活「预建后从没等到 agent」的条目：用户删掉的普通会话留在回收站，同 id 已活着时不碰。
    #[test]
    fn revive_leaves_ordinary_deleted_sessions_in_the_bin() {
        let dir = temp_dir("revive-ordinary");
        let store = Store::load(dir.clone());
        store
            .op_append_message("plain", "assistant".into(), "答".into(), true)
            .unwrap();
        assert!(store.op_delete_session("plain").unwrap());
        assert!(
            !store.op_revive_recycled_seed("plain").unwrap(),
            "没有预建标 = 用户删的普通会话"
        );
        assert_eq!(
            store.read(|d| d.sessions.deleted_sessions.len()),
            1,
            "仍在回收站"
        );

        // 回收站里有带标的同 id，但活动列表里也有一条同 id：不并、不插，交给 op_restore_session。
        store
            .op_append_message("seeded", "user".into(), "问".into(), true)
            .unwrap();
        store.op_mark_seed_pending("seeded", 1_000).unwrap();
        assert!(store.op_delete_session("seeded").unwrap());
        store
            .op_append_message("seeded", "assistant".into(), "答".into(), true)
            .unwrap();
        assert!(!store.op_revive_recycled_seed("seeded").unwrap());
        assert_eq!(session_of(&store, "seeded").messages.len(), 1);
        assert_eq!(store.read(|d| d.sessions.deleted_sessions.len()), 2);
        assert!(!store.op_revive_recycled_seed("ghost").unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 从 Cursor 库补回的提问落在第一条回答之前，时间戳严格更早；只补一次，有用户消息就不补。
    #[test]
    fn backfill_puts_the_question_ahead_of_the_first_reply_exactly_once() {
        let dir = temp_dir("backfill-once");
        let store = Store::load(dir.clone());
        store
            .op_append_message("composer-uuid", "assistant".into(), "改好了".into(), true)
            .unwrap();
        let reply_ts = session_of(&store, "composer-uuid").messages[0].ts;

        // 气泡 createdAt 早于回答：原样用它。
        assert!(store
            .op_backfill_user_question(
                "composer-uuid",
                "帮我改登录页".into(),
                Some(reply_ts - 5_000)
            )
            .unwrap());
        let filled = session_of(&store, "composer-uuid");
        assert_eq!(
            filled
                .messages
                .iter()
                .map(|m| m.role.as_str())
                .collect::<Vec<_>>(),
            ["user", "assistant"]
        );
        assert_eq!(filled.messages[0].body, "帮我改登录页");
        assert_eq!(filled.messages[0].ts, reply_ts - 5_000);
        assert_eq!(filled.title, "帮我改登录页", "标题还是 id 时给占位标题");
        assert!(filled.title_provisional);

        assert!(
            !store
                .op_backfill_user_question("composer-uuid", "又一句".into(), None)
                .unwrap(),
            "第一条已经是用户的话，开场在，不再补"
        );
        assert_eq!(session_of(&store, "composer-uuid").messages.len(), 2);

        // 存量会话：以 assistant 开头、后面已有面板回复的用户消息——同样缺开场，照补到最前。
        store
            .op_append_message("legacy", "assistant".into(), "计划已写好".into(), true)
            .unwrap();
        store
            .op_append_message("legacy", "user".into(), "可行".into(), true)
            .unwrap();
        store.op_rename("legacy", "首句提问补全".into()).unwrap();
        let legacy_first = session_of(&store, "legacy").messages[0].ts;
        assert!(store
            .op_backfill_user_question(
                "legacy",
                "我希望看到第一句".into(),
                Some(legacy_first - 60_000)
            )
            .unwrap());
        let legacy = session_of(&store, "legacy");
        assert_eq!(
            legacy
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["我希望看到第一句", "计划已写好", "可行"]
        );
        assert_eq!(legacy.title, "首句提问补全", "agent 定过的标题不动");
        assert!(!store
            .op_backfill_user_question("legacy", "再来".into(), None)
            .unwrap());

        // 空会话没有可以「先于」的回答，不补。
        store
            .op_append_message("empty", "assistant".into(), "x".into(), true)
            .unwrap();
        store.op_clear_messages("empty").unwrap();
        assert!(!store
            .op_backfill_user_question("empty", "问".into(), None)
            .unwrap());

        // createdAt 不早于回答（时钟漂移 / 刷盘极晚）：退到首条 ts − 1，位置照样在前。
        store
            .op_append_message("late", "assistant".into(), "答".into(), true)
            .unwrap();
        let late_reply = session_of(&store, "late").messages[0].ts;
        assert!(store
            .op_backfill_user_question("late", "问".into(), Some(late_reply + 10))
            .unwrap());
        let late = session_of(&store, "late");
        assert_eq!(late.messages[0].role, "user");
        assert_eq!(late.messages[0].ts, late_reply - 1);
        // 没给 createdAt 也一样。
        store
            .op_append_message("none", "assistant".into(), "答".into(), true)
            .unwrap();
        assert!(store
            .op_backfill_user_question("none", "问".into(), None)
            .unwrap());
        let none = session_of(&store, "none");
        assert_eq!(none.messages[0].ts, none.messages[1].ts - 1);

        assert!(!store
            .op_backfill_user_question("ghost", "问".into(), None)
            .unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    /// agent 或用户已经定过的标题不因回填而改动。
    #[test]
    fn backfill_keeps_a_title_the_agent_or_user_already_set() {
        let dir = temp_dir("backfill-title");
        let store = Store::load(dir.clone());
        store
            .op_append_message("composer-uuid", "assistant".into(), "改好了".into(), true)
            .unwrap();
        store
            .op_rename("composer-uuid", "登录页深色主题".into())
            .unwrap();
        assert!(store
            .op_backfill_user_question("composer-uuid", "帮我改登录页".into(), None)
            .unwrap());
        let filled = session_of(&store, "composer-uuid");
        assert_eq!(filled.title, "登录页深色主题");
        assert!(!filled.title_provisional);
        assert_eq!(filled.messages[0].role, "user");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_turn_user_goes_before_the_trailing_assistant() {
        let dir = temp_dir("turn-user-before");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "user".into(), "继续".into(), true)
            .unwrap();
        store
            .op_append_message("s1", "assistant".into(), "A".into(), true)
            .unwrap();
        store
            .op_append_message("s1", "assistant".into(), "B".into(), true)
            .unwrap();
        let last_ts = session_of(&store, "s1").messages.last().unwrap().ts;

        assert!(store
            .op_insert_turn_user("s1", "再次启动前后端".into(), Some(last_ts - 5_000))
            .unwrap());
        let filled = session_of(&store, "s1");
        assert_eq!(
            filled
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["继续", "A", "再次启动前后端", "B"]
        );
        assert_eq!(filled.messages[2].role, "user");
        assert!(filled.messages[2].ts < filled.messages[3].ts);

        assert!(
            !store
                .op_insert_turn_user("s1", "  再次启动前后端  ".into(), None)
                .unwrap(),
            "最后一条 user 相同（含 trim）不写第二份"
        );
        assert_eq!(session_of(&store, "s1").messages.len(), 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_turn_user_appends_when_last_is_already_user() {
        let dir = temp_dir("turn-user-append");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "user".into(), "旧的".into(), true)
            .unwrap();
        store
            .op_append_message("s1", "assistant".into(), "答".into(), true)
            .unwrap();
        store
            .op_append_message("s1", "user".into(), "刚在 Cursor 敲的".into(), true)
            .unwrap();
        assert!(store
            .op_insert_turn_user("s1", "又一句".into(), None)
            .unwrap());
        let filled = session_of(&store, "s1");
        assert_eq!(
            filled
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["旧的", "答", "刚在 Cursor 敲的", "又一句"]
        );
        assert_eq!(filled.messages.last().unwrap().role, "user");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_turn_user_skips_same_last_user() {
        let dir = temp_dir("turn-user-skip");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "user".into(), "继续".into(), true)
            .unwrap();
        store
            .op_append_message("s1", "assistant".into(), "答".into(), true)
            .unwrap();
        assert!(!store
            .op_insert_turn_user("s1", "继续".into(), None)
            .unwrap());
        assert_eq!(session_of(&store, "s1").messages.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 手机预建是原话，对话流回的是原话+首轮指令：算同一句，不追第二条。
    #[test]
    fn insert_turn_user_skips_the_compose_wait_hint_echo() {
        let dir = temp_dir("turn-user-hint");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "user".into(), "你好".into(), true)
            .unwrap();
        assert!(
            !store
                .op_insert_turn_user("s1", crate::mobile::compose_cursor_text("你好"), None)
                .unwrap(),
            "带指令的回灌不得再写一条"
        );
        let filled = session_of(&store, "s1");
        assert_eq!(filled.messages.len(), 1);
        assert_eq!(filled.messages[0].body, "你好");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 缺开场时库里那句带着首轮指令：补上的仍是用户原话。
    #[test]
    fn backfill_strips_the_compose_wait_hint() {
        let dir = temp_dir("backfill-hint");
        let store = Store::load(dir.clone());
        store
            .op_append_message("composer-uuid", "assistant".into(), "改好了".into(), true)
            .unwrap();
        assert!(store
            .op_backfill_user_question(
                "composer-uuid",
                crate::mobile::compose_cursor_text("开场"),
                None
            )
            .unwrap());
        let filled = session_of(&store, "composer-uuid");
        assert_eq!(filled.messages[0].role, "user");
        assert_eq!(filled.messages[0].body, "开场");
        assert!(!filled.messages[0].body.contains("wait_for_user_input"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Linger 已回了第二句之后，对话流 / 库里最新仍是开场：不能再插一遍。
    #[test]
    fn insert_turn_user_does_not_replay_an_earlier_question() {
        let dir = temp_dir("turn-user-replay");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "user".into(), "开场".into(), true)
            .unwrap();
        store
            .op_append_message("s1", "assistant".into(), "答".into(), true)
            .unwrap();
        store
            .op_append_message("s1", "user".into(), "第二句".into(), true)
            .unwrap();
        assert!(!store
            .op_insert_turn_user("s1", "开场".into(), None)
            .unwrap());
        assert_eq!(
            session_of(&store, "s1")
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["开场", "答", "第二句"]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_turn_user_missing_session_is_false() {
        let dir = temp_dir("turn-user-miss");
        let store = Store::load(dir.clone());
        assert!(!store
            .op_insert_turn_user("ghost", "问".into(), None)
            .unwrap());
        assert!(!store.op_insert_turn_user("", "问".into(), None).unwrap());
        assert!(store.snapshot().sessions.sessions.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_turn_user_enriches_the_same_plain_line_with_images() {
        let dir = temp_dir("turn-user-images");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "user".into(), "看这张".into(), true)
            .unwrap();
        let with_image = crate::wait::markdown_body_with_images(
            "看这张",
            &[serde_json::json!({
                "name": "shot.png",
                "mimeType": "image/png",
                "data": "QUJD"
            })],
        );
        assert!(store
            .op_insert_turn_user("s1", with_image.clone(), None)
            .unwrap());
        let filled = session_of(&store, "s1");
        assert_eq!(filled.messages.len(), 1, "同文就地补图，不追加");
        assert_eq!(filled.messages[0].body, with_image);
        assert!(
            !store.op_insert_turn_user("s1", with_image, None).unwrap(),
            "已经有图就不再写"
        );
        assert_eq!(session_of(&store, "s1").messages.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 桥接把 A 对话空闲下来的号复用给 B 对话的首条等待（2026-09-07 真机）：临时号上除了 B 这条
    /// 还有 A 的历史，收编只能搬 B 自己那一条——A 的历史、标题、号本身全部原地不动。
    #[test]
    fn moving_one_message_leaves_the_other_conversation_untouched() {
        let dir = temp_dir("move-one");
        let store = Store::load(dir.clone());
        for body in ["A 的第一轮", "A 的第二轮"] {
            store
                .op_append_message("mcp-42-1", "assistant".into(), body.into(), true)
                .unwrap();
        }
        store.op_rename("mcp-42-1", "A 对话".into()).unwrap();
        let b_message = store
            .op_append_message_returning_id(
                "mcp-42-1",
                "assistant".into(),
                "B 的第一条".into(),
                true,
            )
            .unwrap()
            .expect("appended");
        assert!(
            store.session_has_messages_other_than("mcp-42-1", &b_message),
            "号上混着 A 的历史"
        );

        // 目标还不存在：以 composerId 新建，只含 B 这一条，标题缺省是 id（由等待的 title 去顶）。
        assert!(store
            .op_move_message("mcp-42-1", "composer-b", &b_message)
            .unwrap());
        let target = session_of(&store, "composer-b");
        assert_eq!(target.messages.len(), 1);
        assert_eq!(target.messages[0].body, "B 的第一条");
        assert_eq!(target.title, "composer-b");
        let source = session_of(&store, "mcp-42-1");
        assert_eq!(source.title, "A 对话", "A 的标题不动");
        assert_eq!(
            source
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["A 的第一轮", "A 的第二轮"],
            "A 的历史一条不少地留在原号上"
        );
        assert!(
            !store.session_has_messages_other_than("ghost", &b_message),
            "会话不存在按没有算"
        );

        // 目标已存在（对话流预建过）：并进去按时间排、去重、摘预建标。
        store
            .op_append_message("composer-c", "user".into(), "你好".into(), true)
            .unwrap();
        store.op_mark_seed_pending("composer-c", 1_000).unwrap();
        let c_message = store
            .op_append_message_returning_id("mcp-42-1", "assistant".into(), "C 的回复".into(), true)
            .unwrap()
            .expect("appended");
        assert!(store
            .op_move_message("mcp-42-1", "composer-c", &c_message)
            .unwrap());
        let target = session_of(&store, "composer-c");
        assert_eq!(
            target
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["你好", "C 的回复"]
        );
        assert_eq!(target.seed_pending_since, None, "等待到过了，预建标摘掉");
        assert_eq!(
            session_of(&store, "mcp-42-1").messages.len(),
            2,
            "A 的历史仍在"
        );

        // 搬不动的情形都回 false：源就是目标、消息不在源上、源不存在。
        assert!(!store
            .op_move_message("mcp-42-1", "mcp-42-1", &c_message)
            .unwrap());
        assert!(!store
            .op_move_message("mcp-42-1", "composer-c", "m-nobody")
            .unwrap());
        assert!(!store
            .op_move_message("nobody", "composer-c", &c_message)
            .unwrap());

        // 号上只有这条等待自己的消息：判据为「没有别的」，走整条并入那条路。
        let lone = store
            .op_append_message_returning_id("mcp-42-9", "assistant".into(), "只有我".into(), true)
            .unwrap()
            .expect("appended");
        assert!(!store.session_has_messages_other_than("mcp-42-9", &lone));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn followups_stay_empty_without_model_suggestions_and_ignore_legacy_defaults() {
        let legacy = vec!["继续".into(), "换个做法".into(), "先这样".into()];
        let specific = vec![
            "检查本轮 followups 参数".into(),
            "修复推荐生成链路".into(),
        ];
        assert!(resolve_turn_followups(&[], &[]).is_empty());
        assert!(resolve_turn_followups(&[], &legacy).is_empty());
        assert!(normalize_followups(&legacy).is_empty());
        assert_eq!(resolve_turn_followups(&specific, &legacy), specific);
        assert_eq!(resolve_turn_followups(&[], &specific), specific);
        assert_eq!(
            resolve_turn_followups(&["运行回归测试".into()], &specific),
            vec!["运行回归测试"]
        );
        assert_eq!(normalize_followups(&["继续".into()]), vec!["继续"]);
    }

    #[test]
    fn set_message_followups_trims_drops_empty_and_caps_at_four() {
        let dir = temp_dir("followups");
        let store = Store::load(dir.clone());
        let id = store
            .op_append_message_returning_id("s1", "assistant".into(), "hi".into(), true)
            .unwrap()
            .expect("appended");
        assert!(store
            .op_set_message_followups(
                "s1",
                &id,
                &[
                    "继续".into(),
                    " 先跑测试 ".into(),
                    "".into(),
                    "a".into(),
                    "b".into(),
                    "c".into(),
                ]
            )
            .unwrap());
        let extra = &session_of(&store, "s1").messages[0].extra;
        assert_eq!(
            extra.get("followups"),
            Some(&serde_json::json!(["继续", "先跑测试", "a", "b"]))
        );
        assert!(!store
            .op_set_message_followups("nobody", &id, &["x".into()])
            .unwrap());
        assert!(!store
            .op_set_message_followups("s1", "m-nobody", &["x".into()])
            .unwrap());
        assert!(store.op_set_message_followups("s1", &id, &[]).unwrap());
        assert!(session_of(&store, "s1").messages[0]
            .extra
            .get("followups")
            .is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn roundtrip_persists_sessions_and_settings() {
        let dir = temp_dir("roundtrip");

        let store = Store::load(dir.clone());
        store
            .mutate_sessions(|s| {
                s.sessions.push(sample_session());
                s.active_session_id = Some("s1".into());
                s.deleted_sessions.push(DeletedSession {
                    session: sample_session(),
                    deleted_at: 1_720_000_111_000,
                });
            })
            .unwrap();
        store
            .mutate_settings(|st| {
                st.font_size = 16.0;
                st.chat_nickname = "linger".into();
            })
            .unwrap();

        // 重新加载模拟重启
        let store2 = Store::load(dir.clone());
        let d = store2.snapshot();
        assert_eq!(d.sessions.sessions.len(), 1);
        assert_eq!(d.sessions.sessions[0], sample_session());
        assert_eq!(d.sessions.active_session_id.as_deref(), Some("s1"));
        assert_eq!(d.sessions.deleted_sessions.len(), 1);
        assert_eq!(d.settings.font_size, 16.0);
        assert_eq!(d.settings.chat_nickname, "linger");
        // 未改的键保持默认
        assert!(d.settings.auto_renew);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_files_yield_defaults() {
        let dir = temp_dir("missing");
        let store = Store::load(dir.clone());
        let d = store.snapshot();
        assert!(d.sessions.sessions.is_empty());
        assert_eq!(d.settings, Settings::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_backed_up_and_defaults_used() {
        let dir = temp_dir("corrupt");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(SESSIONS_FILE), "{ not valid json").unwrap();

        let store = Store::load(dir.clone());
        assert!(store.snapshot().sessions.sessions.is_empty());
        assert!(dir.join("sessions.json.corrupt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_serializes_all_34_contract_keys_camel_case() {
        let v = serde_json::to_value(Settings::default()).unwrap();
        let keys = [
            "autoRenew",
            "agentTimeoutMin",
            "renewBeforeMin",
            "backendTimeoutMin",
            "forceRenewMin",
            "maxMessages",
            "deletedSessionsLimit",
            "composerModelPollMs",
            "autoCollapseLongMessages",
            "disableSubagents",
            "disablePlan",
            "showAd",
            "cursorDataDir",
            "sendShortcut",
            "avatar",
            "chatNickname",
            "chatWsUrl",
            "fontFamily",
            "fontCustomFamily",
            "fontSmoothing",
            "fontSize",
            "colorTheme",
            "messageBackgroundPreset",
            "messageBackgroundCustom",
            "messageBackgroundOpacity",
            "transferContextExportDir",
            "autoReplyEnabled",
            "autoReplyText",
            "autoReplyDelayMs",
            "autoReplyMaxCount",
            "autoReplySessionId",
            "followupEnabled",
            "followupInsertMode",
            "autoReplySessions",
            "globalPayload",
        ];
        for k in keys {
            assert!(v.get(k).is_some(), "missing contract key: {k}");
        }
        // 会话契约键：pin_origin 必须保持 snake_case
        let s = serde_json::to_value(sample_session()).unwrap();
        for k in ["id", "title", "pinned", "pin_origin", "payload", "messages"] {
            assert!(s.get(k).is_some(), "missing session key: {k}");
        }
    }

    #[test]
    fn a_repeated_paste_of_the_same_answer_is_already_shown() {
        let message = Message {
            id: "m".into(),
            role: "assistant".into(),
            ts: 1,
            body: "会显示。".into(),
            extra: Map::new(),
        };
        assert!(message_already_shows(&message, "会显示。"));
        assert!(message_already_shows(&message, "会显示。会显示。"));
        assert!(message_already_shows(&message, "会显示。\n\n会显示。"));
        assert!(!message_already_shows(&message, "会显示。另外补了一句。"));
        assert!(message_shows_same_answer(&message, "会显示。"));
        assert!(message_shows_same_answer(&message, "会显示。会显示。"));
        assert!(!message_shows_same_answer(&message, "会显示"));
        assert!(message_already_shows(&message, "会显示"));
    }

    #[test]
    fn a_shorter_new_answer_after_a_user_message_is_appended() {
        let dir = temp_dir("short-answer");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s", "assistant".into(), "端口是 63077。".into(), true)
            .unwrap();
        store
            .op_append_message("s", "user".into(), "只要数字".into(), true)
            .unwrap();
        let same = store
            .op_settle_turn_assistant("s", "端口是 63077。".into())
            .unwrap();
        assert_eq!(same, TurnAssistantWrite::Unchanged);
        let wrote = store.op_settle_turn_assistant("s", "63077".into()).unwrap();
        assert!(
            matches!(wrote, TurnAssistantWrite::Appended(_)),
            "短答复不能被上一轮长答复吞掉: {wrote:?}"
        );
        let again = store.op_settle_turn_assistant("s", "63077".into()).unwrap();
        assert_eq!(again, TurnAssistantWrite::Unchanged);
        let messages = session_of(&store, "s").messages;
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[2].body, "63077");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn active_revision_bumps_only_when_the_session_changes() {
        let dir = temp_dir("active-rev");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "user".into(), "one".into(), true)
            .unwrap();
        store
            .op_append_message("s2", "user".into(), "two".into(), true)
            .unwrap();
        let current = store.read(|data| data.sessions.active_revision);
        let same = store.op_set_active(Some("s1".into())).unwrap();
        assert_eq!(same, current);
        let next = store.op_set_active(Some("s2".into())).unwrap();
        assert!(next > current);
        assert_eq!(store.op_set_active(Some("s2".into())).unwrap(), next);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_sidecar_write_keeps_the_previous_active_session() {
        let dir = temp_dir("active-fail");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "user".into(), "one".into(), true)
            .unwrap();
        store
            .op_append_message("s2", "user".into(), "two".into(), true)
            .unwrap();
        store.op_set_active(Some("s1".into())).unwrap();
        let revision = store.read(|data| data.sessions.active_revision);
        let side = dir.join(ACTIVE_SESSION_FILE);
        fs::remove_file(&side).unwrap();
        fs::create_dir(&side).unwrap();
        let err = store.op_set_active(Some("s2".into())).unwrap_err();
        assert!(
            err.contains("active-session"),
            "sidecar failure should say which file: {err}"
        );
        assert_eq!(
            store
                .read(|data| data.sessions.active_session_id.clone())
                .as_deref(),
            Some("s1")
        );
        assert_eq!(store.read(|data| data.sessions.active_revision), revision);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_sessions_batch_matches_single_and_persists_once() {
        let dir = temp_dir("batch-del");
        let store = Store::load(dir.clone());
        for i in 1..=5 {
            store.op_upsert_empty_session(&format!("s{i}")).unwrap();
        }
        let n = store
            .op_delete_sessions(&["s1".into(), "s3".into(), "s5".into(), "nope".into()])
            .unwrap();
        assert_eq!(n, 3);
        let d = store.snapshot();
        assert_eq!(d.sessions.sessions.len(), 2);
        assert_eq!(d.sessions.deleted_sessions.len(), 3);
        assert_eq!(d.sessions.deleted_sessions[0].session.id, "s5");
        assert_eq!(d.sessions.deleted_sessions[1].session.id, "s3");
        assert_eq!(d.sessions.deleted_sessions[2].session.id, "s1");
        drop(store);
        let store2 = Store::load(dir);
        assert_eq!(store2.snapshot().sessions.deleted_sessions.len(), 3);
    }

    fn delete_moves_to_recycle_bin_and_restore_brings_back() {
        let dir = temp_dir("recycle");
        let store = Store::load(dir.clone());
        store
            .mutate_sessions(|s| {
                s.sessions.push(sample_session());
                s.active_session_id = Some("s1".into());
            })
            .unwrap();

        assert!(store.op_delete_session("s1").unwrap());
        {
            let d = store.snapshot();
            assert!(d.sessions.sessions.is_empty());
            assert_eq!(d.sessions.deleted_sessions.len(), 1);
            assert_eq!(d.sessions.active_session_id, None);
        }
        // 不存在的 id 返回 false
        assert!(!store.op_delete_session("nope").unwrap());
        // 包含匹配恢复（输入 id 片段）
        assert!(store.op_restore_session("s1").unwrap());
        let d = store.snapshot();
        assert_eq!(d.sessions.sessions.len(), 1);
        assert!(d.sessions.deleted_sessions.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 删掉会话后，同一个 Cursor 对话再来一条等待就会按 composerId upsert 出同 id 的新
    /// 会话。这时恢复必须**并进去**——插成两条同 id 的话，列表键重复，而所有
    /// `find(|x| x.id == id)` 只命中第一条，另一条改不了名也删不掉。
    #[test]
    fn restoring_an_id_that_came_back_merges_instead_of_duplicating() {
        let dir = temp_dir("restore-merge");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "assistant".into(), "旧消息".into(), true)
            .unwrap();
        assert!(store.op_delete_session("s1").unwrap());

        // MCP 又把同一个 composer 的会话建了回来。
        store
            .op_append_message("s1", "assistant".into(), "新消息".into(), true)
            .unwrap();
        assert_eq!(store.snapshot().sessions.sessions.len(), 1);

        assert!(store.op_restore_session("s1").unwrap());
        let d = store.snapshot();
        assert_eq!(
            d.sessions.sessions.len(),
            1,
            "同 id 不能并排放两份: {:?}",
            d.sessions
                .sessions
                .iter()
                .map(|s| &s.id)
                .collect::<Vec<_>>()
        );
        assert!(d.sessions.deleted_sessions.is_empty());
        let bodies: Vec<&str> = d.sessions.sessions[0]
            .messages
            .iter()
            .map(|m| m.body.as_str())
            .collect();
        assert_eq!(bodies, vec!["旧消息", "新消息"], "归档历史应按时间接在前面");
    }

    /// 恢复框留空点确认时，包含匹配的 `"任意 id".contains("")` 恒真，会把回收站里的第一条
    /// 随机复活——用户什么都没输入，却凭空多出一个会话。
    #[test]
    fn restoring_with_a_blank_id_matches_nothing() {
        let dir = temp_dir("restore-blank");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "assistant".into(), "hi".into(), true)
            .unwrap();
        assert!(store.op_delete_session("s1").unwrap());

        for blank in ["", "   ", "\t"] {
            assert!(
                !store.op_restore_session(blank).unwrap(),
                "空关键词不能命中任何回收站记录: {blank:?}"
            );
        }
        assert_eq!(store.snapshot().sessions.deleted_sessions.len(), 1);
        // 正常关键词照常工作。
        assert!(store.op_restore_session("s1").unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    /// 身份晚到 6~9 秒才查得出来，所以等待先落在临时号上、认出来再收编。
    /// 收编之后**不能**留下两个标签，也不能把用户已经在看的那个丢掉。
    #[test]
    fn a_temporary_session_is_absorbed_by_the_conversation_it_belongs_to() {
        let dir = temp_dir("merge");
        let store = Store::load(dir.clone());
        // 这个对话之前已经有窗口了。
        store
            .op_append_message("composer-uuid", "assistant".into(), "上一轮".into(), true)
            .unwrap();
        // 这一轮身份没到，先落在桥接发的号上。
        store
            .op_append_message("mcp-42-1", "assistant".into(), "这一轮".into(), true)
            .unwrap();
        store.op_rename("mcp-42-1", "带标题的等待".into()).unwrap();
        store.op_set_active(Some("mcp-42-1".into())).unwrap();

        assert!(store.op_merge_session("mcp-42-1", "composer-uuid").unwrap());

        let d = store.snapshot();
        assert_eq!(d.sessions.sessions.len(), 1, "临时标签必须消失");
        let sess = &d.sessions.sessions[0];
        assert_eq!(sess.id, "composer-uuid");
        assert_eq!(
            sess.messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            vec!["上一轮", "这一轮"],
            "消息要按时间接上，不是另起一段"
        );
        assert_eq!(sess.title, "带标题的等待", "别从有名字跳回一串 UUID");
        assert_eq!(
            d.sessions.active_session_id.as_deref(),
            Some("composer-uuid"),
            "用户正看着临时标签，收编后视图要跟过去"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 这个对话还没有窗口：整条改名搬过去，别凭空造一个空的再并。
    #[test]
    fn merging_into_a_conversation_with_no_window_yet_just_renames_it() {
        let dir = temp_dir("merge-rename");
        let store = Store::load(dir.clone());
        store
            .op_append_message("mcp-42-1", "assistant".into(), "第一条".into(), true)
            .unwrap();

        assert!(store.op_merge_session("mcp-42-1", "composer-uuid").unwrap());
        let d = store.snapshot();
        assert_eq!(d.sessions.sessions.len(), 1);
        assert_eq!(d.sessions.sessions[0].id, "composer-uuid");
        assert_eq!(
            d.sessions.sessions[0].title, "composer-uuid",
            "标题缺省是那串 id，搬完不能还叫旧号"
        );
        assert_eq!(d.sessions.sessions[0].messages.len(), 1);

        // 源不存在 / 自己并自己：什么都不该发生。
        assert!(!store.op_merge_session("nobody", "composer-uuid").unwrap());
        assert!(!store
            .op_merge_session("composer-uuid", "composer-uuid")
            .unwrap());
        assert_eq!(store.snapshot().sessions.sessions.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    /// 侧栏要问 Cursor「这个对话在不在动」，只有 composer 形状的会话问得动；
    /// 拿 `mcp-<pid>-<n>` 去查是白查一遍。名单还要有上限，否则每秒一遍全量扫。
    #[test]
    fn only_composer_shaped_sessions_are_worth_probing() {
        let dir = temp_dir("probe-candidates");
        let store = Store::load(dir.clone());
        for (id, ts) in [
            ("f4d46e2f-d9b6-4277-8a89-9e33e26d11d4", 300),
            ("1f8772df-9b07-4475-b233-fbf017ff0004", 100),
            ("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", 200),
            ("mcp-42-1", 999),
        ] {
            store
                .op_append_message(id, "assistant".into(), "x".into(), true)
                .unwrap();
            store
                .mutate_sessions(|s| {
                    if let Some(sess) = s.sessions.iter_mut().find(|x| x.id == id) {
                        if let Some(m) = sess.messages.last_mut() {
                            m.ts = ts;
                        }
                    }
                })
                .unwrap();
        }

        let ids = store.composer_session_ids(10);
        assert_eq!(
            ids,
            vec![
                "f4d46e2f-d9b6-4277-8a89-9e33e26d11d4".to_string(),
                "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string(),
                "1f8772df-9b07-4475-b233-fbf017ff0004".to_string(),
            ],
            "只收 composer 形状，且最近说过话的排前面"
        );
        assert_eq!(store.composer_session_ids(2).len(), 2, "上限要管用");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recycle_bin_respects_limit() {
        let dir = temp_dir("limit");
        let store = Store::load(dir.clone());
        store
            .mutate_settings(|st| st.deleted_sessions_limit = 2.0)
            .unwrap();
        store
            .mutate_sessions(|s| {
                for i in 0..3 {
                    let mut sess = sample_session();
                    sess.id = format!("s{i}");
                    s.sessions.push(sess);
                }
            })
            .unwrap();
        for i in 0..3 {
            store.op_delete_session(&format!("s{i}")).unwrap();
        }
        let d = store.snapshot();
        assert_eq!(d.sessions.deleted_sessions.len(), 2);
        // 最新删除的在最前
        assert_eq!(d.sessions.deleted_sessions[0].session.id, "s2");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_message_upserts_and_caps() {
        let dir = temp_dir("append");
        let store = Store::load(dir.clone());
        store.mutate_settings(|st| st.max_messages = 3.0).unwrap();

        // upsert=false 且会话不存在 → false
        assert!(!store
            .op_append_message("ghost", "user".into(), "x".into(), false)
            .unwrap());
        // upsert=true 自动建会话并置 active
        assert!(store
            .op_append_message("auto", "user".into(), "hello".into(), true)
            .unwrap());
        for i in 0..4 {
            store
                .op_append_message("auto", "assistant".into(), format!("r{i}"), false)
                .unwrap();
        }
        let d = store.snapshot();
        let sess = &d.sessions.sessions[0];
        assert_eq!(sess.id, "auto");
        assert_eq!(d.sessions.active_session_id.as_deref(), Some("auto"));
        assert_eq!(sess.messages.len(), 3); // cap=3
        assert_eq!(sess.messages.last().unwrap().body, "r3");
        // 消息 id 唯一
        let ids: std::collections::HashSet<_> =
            sess.messages.iter().map(|m| m.id.clone()).collect();
        assert_eq!(ids.len(), sess.messages.len());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reorder_pin_rename_ops() {
        let dir = temp_dir("ops");
        let store = Store::load(dir.clone());
        store
            .mutate_sessions(|s| {
                for i in 0..3 {
                    let mut sess = sample_session();
                    sess.id = format!("s{i}");
                    sess.pinned = false;
                    sess.pin_origin = None;
                    s.sessions.push(sess);
                }
            })
            .unwrap();

        store
            .op_reorder(&["s2".into(), "s0".into(), "s1".into()])
            .unwrap();
        let ids: Vec<String> = store
            .snapshot()
            .sessions
            .sessions
            .iter()
            .map(|s| s.id.clone())
            .collect();
        assert_eq!(ids, ["s2", "s0", "s1"]);

        assert!(store.op_toggle_pin("s0").unwrap());
        let d = store.snapshot();
        let s0 = d.sessions.sessions.iter().find(|s| s.id == "s0").unwrap();
        assert!(s0.pinned);
        assert_eq!(s0.pin_origin.as_deref(), Some("user"));

        assert!(store.op_rename("s1", "新标题".into()).unwrap());
        assert!(!store.op_rename("missing", "x".into()).unwrap());

        assert!(store.op_clear_messages("s2").unwrap());
        assert!(store
            .snapshot()
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == "s2")
            .unwrap()
            .messages
            .is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleted_session_serializes_flattened() {
        let e = DeletedSession {
            session: sample_session(),
            deleted_at: 123,
        };
        let v = serde_json::to_value(&e).unwrap();
        // RestoreSessionModal 直接读 item.id / item.title
        assert_eq!(v["id"], "s1");
        assert_eq!(v["title"], "测试会话");
        assert_eq!(v["deletedAt"], 123);
        // workspace 也得跟着 flatten 上来：回收站里恢复出来的会话不能丢掉归属，
        // 否则它一复活就变成「未归类」，还会被下一条别的项目的等待重新盖章。
        assert_eq!(v["workspace"], "C:/lcc/workspace/empty/linger");
        let back: DeletedSession = serde_json::from_value(v).unwrap();
        assert_eq!(back, e);
    }

    /// 首次盖章即定终身：另一个项目捡到被回收的会话号时改不动这个字段。
    #[test]
    fn stamping_a_workspace_is_a_one_way_door() {
        let dir = temp_dir("stamp");
        let store = Store::load(dir.clone());
        store
            .op_append_message("s1", "assistant".into(), "hi".into(), true)
            .unwrap();
        assert_eq!(store.session_workspace("s1"), None);

        assert!(store.op_stamp_workspace("s1", "C:/ws/alpha").unwrap());
        assert_eq!(
            store.session_workspace("s1").as_deref(),
            Some("C:/ws/alpha")
        );

        // 第二次不覆盖，哪怕来的是另一个项目。
        assert!(!store.op_stamp_workspace("s1", "C:/ws/beta").unwrap());
        assert_eq!(
            store.session_workspace("s1").as_deref(),
            Some("C:/ws/alpha")
        );
        // 同一个值再盖一次也照样报「没写」，调用方据此判断是不是首次绑定。
        assert!(!store.op_stamp_workspace("s1", "C:/ws/alpha").unwrap());

        // 空串不算工作区，别拿它把字段占掉。
        store
            .op_append_message("s2", "assistant".into(), "hi".into(), true)
            .unwrap();
        assert!(!store.op_stamp_workspace("s2", "   ").unwrap());
        assert_eq!(store.session_workspace("s2"), None);

        // 不存在的会话不报错，只是没盖上。
        assert!(!store.op_stamp_workspace("ghost", "C:/ws/alpha").unwrap());

        // 盖章要落盘：重启之后分组不能没。
        let reloaded = Store::load(dir.clone());
        assert_eq!(
            reloaded.session_workspace("s1").as_deref(),
            Some("C:/ws/alpha")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 上报盖章标 reported；权威 restamp 改路径并改成 authoritative。
    #[test]
    fn stamp_source_is_reported_until_an_authoritative_restamp() {
        let dir = temp_dir("stamp-source");
        let store = Store::load(dir.clone());
        store
            .op_append_message("mcp-1-1", "assistant".into(), "hi".into(), true)
            .unwrap();
        assert!(store.op_stamp_workspace("mcp-1-1", "C:/ws/xianyu").unwrap());
        assert_eq!(
            store.session_workspace_source("mcp-1-1").as_deref(),
            Some(WORKSPACE_SOURCE_REPORTED)
        );
        assert!(!store.session_workspace_is_authoritative("mcp-1-1"));

        assert!(store
            .op_restamp_workspace("mcp-1-1", "C:/ws/linger")
            .unwrap());
        assert_eq!(
            store.session_workspace("mcp-1-1").as_deref(),
            Some("C:/ws/linger")
        );
        assert_eq!(
            store.session_workspace_source("mcp-1-1").as_deref(),
            Some(WORKSPACE_SOURCE_AUTHORITATIVE)
        );
        assert!(store.session_workspace_is_authoritative("mcp-1-1"));
        // 同路径再 restamp 一次只是把 source 钉死，已经是权威就不再写。
        assert!(!store
            .op_restamp_workspace("mcp-1-1", "C:/ws/linger")
            .unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    /// 老 settings.json 里没有 `waitMaxLifetimeMin`。缺省必须回落到 2 小时而不是 0，
    /// 否则等待硬上限对每一个存量用户都是静默关闭的——而它正是本轮要止的那个血。
    #[test]
    fn an_older_settings_file_still_gets_the_wait_hard_cap() {
        let raw = serde_json::json!({ "agentTimeoutMin": 10, "autoRenew": true });
        let settings: Settings = serde_json::from_value(raw).unwrap();
        assert_eq!(settings.wait_max_lifetime_min, 120.0);
        let back = serde_json::to_value(&settings).unwrap();
        assert_eq!(back["waitMaxLifetimeMin"], 120.0);
    }

    /// 老 settings.json 里没有手机同步的三个键：读进来必须是「关、默认端口、无 token」。
    /// 关是安全默认——不开就不 bind 端口，也不会一升级就弹防火墙。
    #[test]
    fn an_older_settings_file_keeps_mobile_sync_off() {
        let raw = serde_json::json!({ "agentTimeoutMin": 10 });
        let settings: Settings = serde_json::from_value(raw).unwrap();
        assert!(!settings.mobile_sync_enabled);
        assert_eq!(settings.mobile_sync_port, 7802.0);
        assert_eq!(settings.mobile_sync_token, "");
        // 中继两键同款：缺失 = 不出站。
        assert_eq!(settings.mobile_relay_url, "");
        assert_eq!(settings.mobile_relay_secret, "");
        assert_eq!(settings.mobile_account_email, "");
        assert_eq!(settings.mobile_account_session, "");
        assert!(!settings.busy_auto.enabled);
        let back = serde_json::to_value(&settings).unwrap();
        assert_eq!(back["mobileSyncEnabled"], false);
        assert_eq!(back["mobileSyncPort"], 7802.0);
        assert_eq!(back["mobileSyncToken"], "");
        assert_eq!(back["mobileRelayUrl"], "");
        assert_eq!(back["mobileRelaySecret"], "");
        assert_eq!(back["mobileAccountEmail"], "");
        assert_eq!(back["mobileAccountSession"], "");
    }

    #[test]
    fn an_empty_settings_save_keeps_the_signed_in_account() {
        let mut incoming = Settings::default();
        incoming.mobile_sync_enabled = true;
        let mut current = Settings::default();
        current.mobile_account_email = "owner@example.com".into();
        current.mobile_account_session = "desktop-token".into();
        incoming.keep_signed_in_account(&current);
        assert_eq!(incoming.mobile_account_email, "owner@example.com");
        assert_eq!(incoming.mobile_account_session, "desktop-token");
        assert!(incoming.mobile_sync_enabled);

        let mut replacing = Settings::default();
        replacing.mobile_account_email = "next@example.com".into();
        replacing.mobile_account_session = "next-token".into();
        replacing.keep_signed_in_account(&current);
        assert_eq!(replacing.mobile_account_email, "next@example.com");
        assert_eq!(replacing.mobile_account_session, "next-token");
    }

    #[test]
    fn unknown_fields_survive_roundtrip() {
        let raw = serde_json::json!({
            "id": "a",
            "title": "t",
            "pinned": false,
            "pin_origin": null,
            "payload": null,
            "messages": [
                { "id": "m", "role": "assistant", "ts": 1, "body": "b", "futureField": [1, 2] }
            ],
            "mystery": { "nested": true }
        });
        let s: Session = serde_json::from_value(raw).unwrap();
        let back = serde_json::to_value(&s).unwrap();
        // 旧 sessions.json 里没有 workspace：读进来是「未归类」，不是解析失败。
        assert_eq!(s.workspace, None);
        assert_eq!(back["mystery"]["nested"], serde_json::json!(true));
        assert_eq!(
            back["messages"][0]["futureField"],
            serde_json::json!([1, 2])
        );

        let raw_settings = serde_json::json!({ "fontSize": 18, "unknownSetting": "keep" });
        let st: Settings = serde_json::from_value(raw_settings).unwrap();
        assert_eq!(st.font_size, 18.0);
        let back = serde_json::to_value(&st).unwrap();
        assert_eq!(back["unknownSetting"], "keep");
    }
}
