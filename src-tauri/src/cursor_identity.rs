//! Cursor 不肯交出 composerId 时，从它自己的库里把身份认回来。
//!
//! ## 为什么需要这一层
//!
//! 正常路径是会话补丁把 `lingerComposerId` 注进 MCP 出参（`auto_chat_hook`），
//! 于是会话 id 就是 composerId，一个对话一个窗口。但那条路依赖 Cursor 内部的
//! 调用点形状：2026-08-13 实测新版里**四级取值全空**（形参、linger 自己的活跃探针、
//! cursor-exten 的同款探针、按 toolCallId 反查），连同机另一套补丁的探针也不产值。
//! 继续在渲染层猜取值来源，每猜一次要用户重启一次 Cursor，收敛不了。
//!
//! 而答案本来就写在盘上：每次工具调用 Cursor 都会立刻落一个气泡，**键里就是
//! composerId**，值里带着我们发过去的原文。所以改由应用侧认。
//!
//! ## 判据为什么是「在飞」而不是「最近」
//!
//! 用时间窗要解析 ISO 字符串，还得回答「多近才算近」；而 `status == "loading"`
//! 是个**天然精确**的判据：Cursor 起手就把工具气泡按 loading 落库，跑完才原地改写
//! （这一条过程镜像那一轮已经实测钉死）。我们查的时候那次调用正卡在自己身上，
//! 必然是 loading，历史上同样文本的调用早就落定了，不会混进来。
//!
//! ## 实测数据（本机真库，2026-08-13）
//!
//! | 观测 | 值 |
//! |---|---|
//! | 按 `rowid DESC` 扫最新气泡，命中目标 | 第 5 行、0.6 ms |
//! | 轮询器起来第一拍就见到该气泡 | `status=loading`，与调用同一瞬间 |
//!
//! `rowid` 递增、`REPLACE` 重插，所以「最近有动静的」天然排在尾部——不需要任何索引。

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

/// 等 Cursor 放锁。与 `mirror::store` 同一个理由：缺省 0 会被随手一次写入撞成
/// `database is locked`。
const BUSY_TIMEOUT: Duration = Duration::from_secs(3);

/// 取样多少条最新气泡。
///
/// 实测目标就在最新几行里，200 是给「同时有别的对话在刷屏」留的余量。给大了没有
/// 正确性收益，只是每次多读几 MB 正文——这条路每收到一条等待才走一次，不是热路径，
/// 但也没必要浪费。
const TAIL_LIMIT: usize = 200;

/// 后台守到什么时候、每隔多久看一眼。
///
/// **身份是晚到的**：实测 Cursor 攒批刷盘，等待送到 linger 时那次调用的气泡还没落库，
/// 6~9 秒后才出现（三次测量：+6.0s / +9.3s，不稳定）。所以不能在等待到达那一刻同步等——
/// 那会让消息在桌面上迟迟不出现。改成先落临时号、后台守着，认出来再收编。
///
/// 30 秒的上界是给「这次压根查不出来」留的止损：守下去也不会有结果，而每个等待
/// 都挂一条线程。
const WATCH_TIMEOUT: Duration = Duration::from_secs(30);
const WATCH_INTERVAL: Duration = Duration::from_millis(700);

/// 进行中的工具调用。
const STATUS_LOADING: &str = "loading";
/// Cursor 点停止后，本机真库里 `wait_for_user_input` 落成这个，不是 `cancelled`。
const STATUS_ERROR: &str = "error";
/// MCP `notifications/cancelled` 若真写进气泡，也会是这个。
const STATUS_CANCELLED: &str = "cancelled";
const STATUS_COMPLETED: &str = "completed";

/// 工具名在库里带着服务器前缀（实测见过 `mcp-linger-…` 与 `mcp-user-linger-…`
/// 两种形态），所以按包含匹配而不是相等。
const TOOL_NEEDLE: &str = "wait_for_user_input";

/// 队列里这条 `wait_for_user_input` 在 Cursor 库里此刻是什么结局。
///
/// `Loading` / `Aborted` 带着 `toolCallId`：同一句话重试时，上一轮的 error 气泡
/// 还在库里，必须靠 id 认「是不是这一次」，不能只看 status。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitToolFate {
    Loading { tool_call_id: String },
    Aborted { tool_call_id: String },
    Settled,
    Unknown,
}

/// 桥接自动发的号：`mcp-<pid>-<seq>`（`linger_mcp_bridge.js` 的 `claimSessionSlot`）。
const MINTED_PREFIX: &str = "mcp-";

/// 最新那批气泡的来源。抽成 trait 是为了让判据离线可测——
/// 单测不该依赖本机真有一个 1.5 GB 的 Cursor 库。
pub trait TailSource: Send + Sync {
    /// 最近插入的若干条气泡，返回 `(composerId, 气泡 JSON)`，**新的在前**。
    fn recent_bubbles(&self, limit: usize) -> Result<Vec<(String, Value)>, String>;

    /// 一条对话自己的气泡，**新的在前**。只应留下 wait 工具，避免把整段对话正文搬进来。
    fn composer_bubbles(&self, composer_id: &str) -> Result<Vec<(String, Value)>, String>;
}

/// 这条等待的会话号能不能被反查结果顶掉。
///
/// `mcp-<数字>-<数字>` 永远可收编：那是桥接自动发的临时号。agent 按 `[linger]`
/// 提示把这个号回传成 `sessionId` 之后，`sessionAuto` 会变成 false——那只是
/// 「上次自动绑到这个号」，不是用户自己起的标签，挡住收编就会先闪「未归类」。
///
/// 用户自己起的名（`mcp-main`、UUID）才算钉死：`session_auto == Some(false)`
/// 且号不是临时号时不改。老脚本没有 `session_auto` 时，退回认号的形状。
pub fn adoptable(session_id: &str, session_auto: Option<bool>) -> bool {
    if looks_minted(session_id) {
        return true;
    }
    session_auto.unwrap_or_default()
}

/// `mcp-<数字>-<数字>`。认得严一点：用户完全可以给自己的标签起名叫 `mcp-main`，
/// 那是显式钉的号，不能顶。
pub fn looks_minted(session_id: &str) -> bool {
    let Some(rest) = session_id.strip_prefix(MINTED_PREFIX) else {
        return false;
    };
    let Some((pid, seq)) = rest.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && !seq.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && seq.bytes().all(|b| b.is_ascii_digit())
}

/// 这串 id 是不是一个 composerId（UUID 8-4-4-4-12）。
///
/// 会话 id 现在就是 composerId（身份认出来之后），所以侧栏里哪些会话「可以拿去问
/// Cursor 死活」全靠它判。判得严一点：`mcp-<pid>-<n>` 与用户自己起的名字都对不上，
/// 拿它们去查库只会白查一遍再报「查无此对话」。
pub fn looks_like_composer_id(id: &str) -> bool {
    let mut segments = id.split('-');
    let widths = [8, 4, 4, 4, 12];
    for width in widths {
        let Some(segment) = segments.next() else {
            return false;
        };
        if segment.len() != width || !segment.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
    }
    segments.next().is_none()
}

fn composer_of_key(key: &str) -> Option<&str> {
    let mut parts = key.splitn(3, ':');
    let ns = parts.next()?;
    if ns != "bubbleId" {
        return None;
    }
    parts.next().filter(|id| !id.is_empty())
}

fn is_wait_tool(tool: &Value) -> bool {
    tool.get("name")
        .and_then(Value::as_str)
        .is_some_and(|name| name.contains(TOOL_NEEDLE))
}

fn keep_wait_bubble(bubble: &Value) -> bool {
    bubble.get("toolFormerData").is_some_and(is_wait_tool)
}

fn is_in_flight(tool: &Value) -> bool {
    tool.get("status").and_then(Value::as_str) == Some(STATUS_LOADING)
}

fn is_aborted(tool: &Value) -> bool {
    matches!(
        tool.get("status").and_then(Value::as_str),
        Some(STATUS_ERROR) | Some(STATUS_CANCELLED)
    )
}

fn tool_call_id(tool: &Value) -> String {
    if let Some(id) = tool
        .get("toolCallId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        return id.to_string();
    }
    tool.get("rawArgs")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|parsed| {
            parsed
                .get("toolCallId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// 从一条工具气泡里取出它发出去的 `message`。
///
/// 实测 `rawArgs` 是一段 **JSON 文本**（`{name, args:{…}, toolCallId, …}`），
/// 而 `params` 在别的形态里出现过；两种都认，形状对不上就当没有。
fn sent_message(tool: &Value) -> Option<String> {
    if let Some(raw) = tool.get("rawArgs").and_then(Value::as_str) {
        if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
            if let Some(message) = pick_message(&parsed) {
                return Some(message);
            }
        }
    }
    let params = tool.get("params")?;
    if let Some(message) = pick_message(params) {
        return Some(message);
    }
    let parsed = serde_json::from_str::<Value>(params.as_str()?).ok()?;
    pick_message(&parsed)
}

fn pick_message(value: &Value) -> Option<String> {
    value
        .get("args")
        .and_then(|args| args.get("message"))
        .or_else(|| value.get("message"))
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty())
        .map(str::to_string)
}

/// 在这批气泡里找「此刻正卡着、发的正是这句话」的那次调用，返回它所属的 composerId。
///
/// 命中必须**唯一**：两个对话同时等同一句逐字相同的话时宁可放弃（退回桥接的兜底号），
/// 也不能把 A 的等待绑到 B 名下——绑错的表现是消息进错窗口，比多一个窗口难查得多。
pub fn composer_of_pending_wait(bubbles: &[(String, Value)], message: &str) -> Option<String> {
    if message.is_empty() {
        return None;
    }
    let mut hit: Option<&str> = None;
    for (composer_id, bubble) in bubbles {
        let Some(tool) = bubble.get("toolFormerData") else {
            continue;
        };
        if !is_wait_tool(tool) || !is_in_flight(tool) {
            continue;
        }
        if sent_message(tool).as_deref() != Some(message) {
            continue;
        }
        match hit {
            None => hit = Some(composer_id),
            Some(seen) if seen == composer_id => {}
            Some(_) => return None,
        }
    }
    hit.map(str::to_string)
}

/// 收编用的正文前缀长度。短于这个长度的回答仍走整段逐字匹配。
pub const RECONCILE_TEXT_PREFIX_CHARS: usize = 180;

/// 取正文前 `RECONCILE_TEXT_PREFIX_CHARS` 个字符。不够长就返回 `None`。
pub fn reconcile_text_prefix(message: &str) -> Option<&str> {
    let message = message.trim();
    let mut count = 0usize;
    for (idx, ch) in message.char_indices() {
        count += 1;
        if count == RECONCILE_TEXT_PREFIX_CHARS {
            return Some(&message[..idx + ch.len_utf8()]);
        }
    }
    None
}

/// 启动收编用：这段前缀在气泡里只属于一个 composer 就返回它。
///
/// 只看 wait 工具的 `message`。别的气泡里引用同一段话不算。同一个对话出现多次不算冲突。
/// 两个对话的等待都含这段前缀就放弃。
pub fn composer_of_unique_text_prefix(bubbles: &[(String, Value)], prefix: &str) -> Option<String> {
    if prefix.chars().count() < RECONCILE_TEXT_PREFIX_CHARS {
        return None;
    }
    let mut hit: Option<&str> = None;
    for (composer_id, bubble) in bubbles {
        if !bubble_has_text_prefix(bubble, prefix) {
            continue;
        }
        match hit {
            None => hit = Some(composer_id.as_str()),
            Some(seen) if seen == composer_id => {}
            Some(_) => return None,
        }
    }
    hit.map(str::to_string)
}

fn bubble_has_text_prefix(bubble: &Value, prefix: &str) -> bool {
    let Some(tool) = bubble.get("toolFormerData") else {
        return false;
    };
    if !is_wait_tool(tool) {
        return false;
    }
    sent_message(tool).is_some_and(|message| message.contains(prefix))
}

/// 启动收编用：这句话在 wait 气泡里只属于一个 composer 就返回它。
/// 不要求还在 loading——调用已经结束、临时号还留在侧栏时也能收回。
pub fn composer_of_unique_wait_message(
    bubbles: &[(String, Value)],
    message: &str,
) -> Option<String> {
    if message.is_empty() {
        return None;
    }
    let mut hit: Option<&str> = None;
    for (composer_id, bubble) in bubbles {
        let Some(tool) = bubble.get("toolFormerData") else {
            continue;
        };
        if !is_wait_tool(tool) {
            continue;
        }
        if sent_message(tool).as_deref() != Some(message) {
            continue;
        }
        match hit {
            None => hit = Some(composer_id),
            Some(seen) if seen == composer_id => {}
            Some(_) => return None,
        }
    }
    hit.map(str::to_string)
}

/// 用这次调用的 `toolCallId` 点出所属 composer。0 条或落到两个对话上就放弃。
/// 不看 loading：id 本身唯一，调用已经落定也还能把临时号收回真身。
pub fn composer_of_tool_call(bubbles: &[(String, Value)], wanted_id: &str) -> Option<String> {
    let wanted = wanted_id.trim();
    if wanted.is_empty() {
        return None;
    }
    let mut hit: Option<&str> = None;
    for (composer_id, bubble) in bubbles {
        let Some(tool) = bubble.get("toolFormerData") else {
            continue;
        };
        if !is_wait_tool(tool) {
            continue;
        }
        if tool_call_id(tool) != wanted {
            continue;
        }
        match hit {
            None => hit = Some(composer_id),
            Some(seen) if seen == composer_id => {}
            Some(_) => return None,
        }
    }
    hit.map(str::to_string)
}

/// 全局窗口里，同文 loading wait 属于几个不同的 composer。
pub fn count_pending_composers(bubbles: &[(String, Value)], message: &str) -> usize {
    if message.is_empty() {
        return 0;
    }
    let mut ids = BTreeSet::new();
    for (composer_id, bubble) in bubbles {
        let Some(tool) = bubble.get("toolFormerData") else {
            continue;
        };
        if !is_wait_tool(tool) || !is_in_flight(tool) {
            continue;
        }
        if sent_message(tool).as_deref() != Some(message) {
            continue;
        }
        ids.insert(composer_id.as_str());
    }
    ids.len()
}

/// 帧上带着 claimed UUID 时，能不能落地、落到谁。
///
/// `global` 是窗口内唯一命中；`tail_same_text_count` 把「窗口里没有」和「窗口里撞车」
/// 分开——现网 `resolve_now` 的 `None` 分不清这两种。
pub fn decide_claimed_identity(
    claimed: Option<&str>,
    on_claimed: bool,
    global: Option<&str>,
    tail_same_text_count: usize,
) -> Option<String> {
    if tail_same_text_count >= 2 {
        return None;
    }
    if let Some(other) = global.filter(|id| claimed != Some(*id)) {
        return Some(other.to_string());
    }
    if on_claimed {
        if let Some(claimed) = claimed.filter(|id| !id.is_empty()) {
            return Some(claimed.to_string());
        }
    }
    global.map(str::to_string)
}

/// 这条等待对应的工具气泡现在是什么结局。
///
/// 只看**最新一条**匹配 `message` 的 wait 工具（`recent_bubbles` 新的在前）。
/// 上一轮同文案已经 error 时，新一轮若已落成 loading，loading 排在前面，不会误判中止。
///
/// `composer_id` 有值就锁在那个对话；没有则必须唯一，两个对话同文案就退回 Unknown。
pub fn fate_of_wait(
    bubbles: &[(String, Value)],
    composer_id: Option<&str>,
    message: &str,
) -> WaitToolFate {
    if message.is_empty() {
        return WaitToolFate::Unknown;
    }
    let mut matches: Vec<(&str, &Value)> = Vec::new();
    for (cid, bubble) in bubbles {
        if let Some(want) = composer_id {
            if cid != want {
                continue;
            }
        }
        let Some(tool) = bubble.get("toolFormerData") else {
            continue;
        };
        if !is_wait_tool(tool) {
            continue;
        }
        if sent_message(tool).as_deref() != Some(message) {
            continue;
        }
        matches.push((cid, tool));
    }
    if matches.is_empty() {
        return WaitToolFate::Unknown;
    }
    if composer_id.is_none() {
        let first = matches[0].0;
        if matches.iter().any(|(cid, _)| *cid != first) {
            return WaitToolFate::Unknown;
        }
    }
    fate_from_tool(matches[0].1)
}

fn fate_from_tool(tool: &Value) -> WaitToolFate {
    let id = tool_call_id(tool);
    if is_in_flight(tool) {
        WaitToolFate::Loading { tool_call_id: id }
    } else if is_aborted(tool) {
        WaitToolFate::Aborted { tool_call_id: id }
    } else if tool.get("status").and_then(Value::as_str) == Some(STATUS_COMPLETED) {
        WaitToolFate::Settled
    } else {
        WaitToolFate::Unknown
    }
}

pub struct IdentityResolver {
    source: Arc<dyn TailSource>,
}

impl IdentityResolver {
    pub fn new(source: Arc<dyn TailSource>) -> Self {
        Self { source }
    }

    /// 扫一遍就走。压在等待落盘前面，**不能等**——实测一次 13 ms。
    ///
    /// 多数情况下这一下是空的（气泡还没刷盘），偶尔会中：同一句话重试时，上一次
    /// 那个还停在 `loading` 的气泡就在库里，而它属于同一个对话，认它是对的。
    pub fn resolve_now(&self, message: &str) -> Option<String> {
        self.resolve_now_with(message, None)
    }

    /// 启动收编：最近 2000 条气泡里，这句话只属于一个 composer 就返回它。
    pub fn composer_for_past_wait(&self, message: &str) -> Option<String> {
        match self.source.recent_bubbles(2_000) {
            Ok(bubbles) => composer_of_unique_wait_message(&bubbles, message),
            Err(e) => {
                eprintln!("[identity] 读 Cursor 库失败: {e}");
                None
            }
        }
    }

    /// 启动收编：最近 2000 条气泡里，这段前缀只属于一个 composer 就返回它。
    pub fn composer_for_text_prefix(&self, prefix: &str) -> Option<String> {
        match self.source.recent_bubbles(2_000) {
            Ok(bubbles) => composer_of_unique_text_prefix(&bubbles, prefix),
            Err(e) => {
                eprintln!("[identity] 读 Cursor 库失败: {e}");
                None
            }
        }
    }

    /// 有 `toolCallId` 时先点查；点不中再按正文认 loading wait。
    pub fn resolve_now_with(&self, message: &str, tool_call_id: Option<&str>) -> Option<String> {
        match self.source.recent_bubbles(TAIL_LIMIT) {
            Ok(bubbles) => {
                if let Some(id) = tool_call_id.and_then(|id| composer_of_tool_call(&bubbles, id)) {
                    return Some(id);
                }
                composer_of_pending_wait(&bubbles, message)
            }
            Err(e) => {
                eprintln!("[identity] 读 Cursor 库失败: {e}");
                None
            }
        }
    }

    /// 这条对话自己的前缀里，有没有同文 loading wait。
    pub fn pending_wait_on_composer(&self, composer_id: &str, message: &str) -> bool {
        if composer_id.is_empty() || message.is_empty() {
            return false;
        }
        match self.source.composer_bubbles(composer_id) {
            Ok(bubbles) => composer_of_pending_wait(&bubbles, message).is_some(),
            Err(e) => {
                eprintln!("[identity] 读 Cursor 库失败: {e}");
                false
            }
        }
    }

    pub fn count_pending_in_tail(&self, message: &str) -> usize {
        match self.source.recent_bubbles(TAIL_LIMIT) {
            Ok(bubbles) => count_pending_composers(&bubbles, message),
            Err(e) => {
                eprintln!("[identity] 读 Cursor 库失败: {e}");
                0
            }
        }
    }

    /// 帧上有 claimed UUID 时的落地号。点查 + 窗口碰撞，见 [`decide_claimed_identity`]。
    pub fn resolve_claimed(&self, claimed: &str, message: &str) -> Option<String> {
        let on_claimed = self.pending_wait_on_composer(claimed, message);
        let global = self.resolve_now(message);
        let tail_count = self.count_pending_in_tail(message);
        decide_claimed_identity(Some(claimed), on_claimed, global.as_deref(), tail_count)
    }

    /// 排队等待被 Cursor 掐掉之后，用同一条取样认结局。读失败当 Unknown，不撤队。
    /// 有 composerId 时点查该对话前缀，避免旧 wait 被刷出全局 200 窗口后撤不掉。
    pub fn fate_of_wait_call(&self, composer_id: Option<&str>, message: &str) -> WaitToolFate {
        let bubbles = match composer_id {
            Some(id) if !id.is_empty() => self.source.composer_bubbles(id),
            _ => self.source.recent_bubbles(TAIL_LIMIT),
        };
        match bubbles {
            Ok(bubbles) => fate_of_wait(&bubbles, composer_id, message),
            Err(e) => {
                eprintln!("[identity] 读 Cursor 库失败: {e}");
                WaitToolFate::Unknown
            }
        }
    }

    /// 守到身份出现为止（或超时放弃）。调用方应当把它放进后台线程。
    pub fn watch(&self, message: &str) -> Option<String> {
        self.watch_with(message, None, WATCH_TIMEOUT, WATCH_INTERVAL)
    }

    pub fn watch_call(&self, message: &str, tool_call_id: Option<&str>) -> Option<String> {
        self.watch_with(message, tool_call_id, WATCH_TIMEOUT, WATCH_INTERVAL)
    }

    pub fn watch_with(
        &self,
        message: &str,
        tool_call_id: Option<&str>,
        timeout: Duration,
        interval: Duration,
    ) -> Option<String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(composer_id) = self.resolve_now_with(message, tool_call_id) {
                return Some(composer_id);
            }
            if let Some(prefix) = reconcile_text_prefix(message) {
                if let Some(composer_id) = self.composer_for_text_prefix(prefix) {
                    return Some(composer_id);
                }
            }
            if std::time::Instant::now() + interval >= deadline {
                return None;
            }
            std::thread::sleep(interval);
        }
    }

    pub fn watch_claimed(&self, claimed: &str, message: &str) -> Option<String> {
        self.watch_claimed_with(claimed, message, WATCH_TIMEOUT, WATCH_INTERVAL)
    }

    pub fn watch_claimed_with(
        &self,
        claimed: &str,
        message: &str,
        timeout: Duration,
        interval: Duration,
    ) -> Option<String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(composer_id) = self.resolve_claimed(claimed, message) {
                return Some(composer_id);
            }
            if std::time::Instant::now() + interval >= deadline {
                return None;
            }
            std::thread::sleep(interval);
        }
    }
}

/// 只读扫最新那批气泡。与 `mirror::store::SqliteBubbles` 同样的开法与同样的禁忌
/// （**绝不能 `immutable=1`**，那会跳过 WAL、只看得到上一次 checkpoint 之前的旧数据）。
pub struct SqliteTail {
    db: PathBuf,
    conn: Mutex<Option<Connection>>,
}

impl SqliteTail {
    pub fn new(db: impl Into<PathBuf>) -> Self {
        Self {
            db: db.into(),
            conn: Mutex::new(None),
        }
    }

    fn open(&self) -> Result<Connection, String> {
        let conn = Connection::open_with_flags(
            &self.db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(|e| format!("打不开 Cursor 库 {}: {e}", self.db.display()))?;
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(|e| format!("设置 busy_timeout 失败: {e}"))?;
        Ok(conn)
    }

    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
        let mut slot = self.conn.lock().unwrap();
        if slot.is_none() {
            *slot = Some(self.open()?);
        }
        let result = f(slot.as_ref().expect("上一行刚放进去"));
        if result.is_err() {
            *slot = None;
        }
        result
    }
}

impl TailSource for SqliteTail {
    fn recent_bubbles(&self, limit: usize) -> Result<Vec<(String, Value)>, String> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT key, value FROM cursorDiskKV WHERE key LIKE 'bubbleId:%' \
                     ORDER BY rowid DESC LIMIT ?1",
                )
                .map_err(|e| format!("准备查询失败: {e}"))?;
            let rows = stmt
                .query_map([limit as i64], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|e| format!("查最新气泡失败: {e}"))?;
            let mut out = Vec::new();
            for row in rows {
                // 单行读坏（不是 UTF-8、不是 JSON）不该让整次反查失败：
                // 我们要的那一条很可能就在下一行。
                let Ok((key, raw)) = row else { continue };
                let Some(composer_id) = composer_of_key(&key) else {
                    continue;
                };
                let Ok(bubble) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                out.push((composer_id.to_string(), bubble));
            }
            Ok(out)
        })
    }

    fn composer_bubbles(&self, composer_id: &str) -> Result<Vec<(String, Value)>, String> {
        if composer_id.is_empty() {
            return Ok(Vec::new());
        }
        let lo = format!("bubbleId:{composer_id}:");
        let hi = format!("bubbleId:{composer_id};");
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT key, value FROM cursorDiskKV WHERE key >= ?1 AND key < ?2 \
                     ORDER BY rowid DESC",
                )
                .map_err(|e| format!("准备点查失败: {e}"))?;
            let rows = stmt
                .query_map([&lo, &hi], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|e| format!("点查气泡失败: {e}"))?;
            let mut out = Vec::new();
            for row in rows {
                let Ok((key, raw)) = row else { continue };
                let Some(id) = composer_of_key(&key) else {
                    continue;
                };
                let Ok(bubble) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                if !keep_wait_bubble(&bubble) {
                    continue;
                }
                out.push((id.to_string(), bubble));
            }
            Ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 造一条工具气泡，形状照抄真库（`rawArgs` 是 JSON **文本**）。
    fn call(name: &str, status: &str, message: &str) -> Value {
        call_id(name, status, message, "toolu_x")
    }

    fn call_id(name: &str, status: &str, message: &str, tool_call_id: &str) -> Value {
        json!({
            "type": 2,
            "capabilityType": 15,
            "createdAt": "2026-08-13T06:02:22.807Z",
            "toolFormerData": {
                "name": name,
                "status": status,
                "toolCallId": tool_call_id,
                "rawArgs": json!({
                    "name": "user-linger-wait_for_user_input",
                    "args": { "message": message, "title": "t" },
                    "toolCallId": tool_call_id,
                    "serverIdentifier": "user-linger",
                })
                .to_string(),
            },
        })
    }

    struct Fake {
        rounds: Mutex<Vec<Vec<(String, Value)>>>,
        calls: Mutex<usize>,
    }

    impl Fake {
        fn once(bubbles: Vec<(String, Value)>) -> Arc<Self> {
            Arc::new(Self {
                rounds: Mutex::new(vec![bubbles]),
                calls: Mutex::new(0),
            })
        }
    }

    impl TailSource for Fake {
        fn recent_bubbles(&self, _limit: usize) -> Result<Vec<(String, Value)>, String> {
            let mut calls = self.calls.lock().unwrap();
            let rounds = self.rounds.lock().unwrap();
            let index = (*calls).min(rounds.len().saturating_sub(1));
            *calls += 1;
            Ok(rounds.get(index).cloned().unwrap_or_default())
        }

        fn composer_bubbles(&self, composer_id: &str) -> Result<Vec<(String, Value)>, String> {
            let rounds = self.rounds.lock().unwrap();
            let calls = *self.calls.lock().unwrap();
            let index = calls.saturating_sub(1).min(rounds.len().saturating_sub(1));
            Ok(rounds
                .get(index)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|(id, _)| id == composer_id)
                .collect())
        }
    }

    #[test]
    fn a_call_thats_still_waiting_reveals_which_conversation_it_came_from() {
        let bubbles = vec![
            (
                "c-other".into(),
                call("mcp-linger-wait_for_user_input", "completed", "旧的"),
            ),
            (
                "c-mine".into(),
                call("mcp-user-linger-wait_for_user_input", "loading", "在等这句"),
            ),
        ];
        assert_eq!(
            composer_of_pending_wait(&bubbles, "在等这句").as_deref(),
            Some("c-mine")
        );
    }

    #[test]
    fn a_finished_call_is_not_evidence() {
        // 历史上发过同样一句话的调用早就落定了。只认「此刻正卡着」的那一条，
        // 否则同一句话说第二遍就会绑回上一个对话。
        let bubbles = vec![(
            "c-old".into(),
            call("mcp-linger-wait_for_user_input", "completed", "同一句话"),
        )];
        assert!(composer_of_pending_wait(&bubbles, "同一句话").is_none());
    }

    #[test]
    fn another_tool_waiting_at_the_same_time_is_not_evidence() {
        // 同机还装着别的 MCP，名字里没有 wait_for_user_input 的一律不算。
        let bubbles = vec![
            (
                "c-x".into(),
                call(
                    "mcp-mobile-relay-relay_wait_mobile_reply",
                    "loading",
                    "在等这句",
                ),
            ),
            (
                "c-y".into(),
                call("mcp-linger-wait_for_user_input", "loading", "别的话"),
            ),
        ];
        assert!(composer_of_pending_wait(&bubbles, "在等这句").is_none());
    }

    #[test]
    fn two_conversations_waiting_on_the_very_same_text_are_a_standoff() {
        // 绑错窗口比多一个窗口难查得多：分不清就退回兜底。
        let bubbles = vec![
            (
                "c-a".into(),
                call("mcp-linger-wait_for_user_input", "loading", "继续"),
            ),
            (
                "c-b".into(),
                call("mcp-linger-wait_for_user_input", "loading", "继续"),
            ),
        ];
        assert!(composer_of_pending_wait(&bubbles, "继续").is_none());

        // 同一个对话的两条（重发/改写）不算冲突。
        let same = vec![
            (
                "c-a".into(),
                call("mcp-linger-wait_for_user_input", "loading", "继续"),
            ),
            (
                "c-a".into(),
                call("mcp-linger-wait_for_user_input", "loading", "继续"),
            ),
        ];
        assert_eq!(
            composer_of_pending_wait(&same, "继续").as_deref(),
            Some("c-a")
        );
    }

    #[test]
    fn tool_call_id_names_the_composer_even_after_the_call_finished() {
        let bubbles = vec![
            (
                "c-old".into(),
                call_id(
                    "mcp-linger-wait_for_user_input",
                    "completed",
                    "旧",
                    "call-old",
                ),
            ),
            (
                "c-mine".into(),
                call_id(
                    "mcp-linger-wait_for_user_input",
                    "completed",
                    "别的正文",
                    "call-mine",
                ),
            ),
        ];
        assert_eq!(
            composer_of_tool_call(&bubbles, "call-mine").as_deref(),
            Some("c-mine")
        );
        assert!(composer_of_tool_call(&bubbles, "missing").is_none());
    }

    #[test]
    fn the_same_finished_message_on_two_composers_is_not_adopted() {
        let bubbles = vec![
            (
                "c-a".into(),
                call("mcp-linger-wait_for_user_input", "completed", "同一句"),
            ),
            (
                "c-b".into(),
                call("mcp-linger-wait_for_user_input", "completed", "同一句"),
            ),
        ];
        assert!(composer_of_unique_wait_message(&bubbles, "同一句").is_none());
        let one = vec![(
            "c-a".into(),
            call("mcp-linger-wait_for_user_input", "completed", "同一句"),
        )];
        assert_eq!(
            composer_of_unique_wait_message(&one, "同一句").as_deref(),
            Some("c-a")
        );
    }

    fn long_prefix() -> String {
        "甲".repeat(RECONCILE_TEXT_PREFIX_CHARS)
    }

    #[test]
    fn a_long_prefix_that_belongs_to_one_composer_is_adopted() {
        let prefix = long_prefix();
        let bubbles = vec![(
            "c-a".into(),
            call(
                "mcp-linger-wait_for_user_input",
                "completed",
                &format!("{prefix}后面还有别的字"),
            ),
        )];
        assert_eq!(
            composer_of_unique_text_prefix(&bubbles, &prefix).as_deref(),
            Some("c-a")
        );
        let text_only = vec![("c-b".into(), json!({ "text": format!("{prefix}正文") }))];
        assert!(
            composer_of_unique_text_prefix(&text_only, &prefix).is_none(),
            "普通正文里的引用不能当归属"
        );
        assert!(reconcile_text_prefix(&format!("{prefix}尾")).is_some());
        assert!(reconcile_text_prefix("太短").is_none());
    }

    #[test]
    fn the_same_long_prefix_on_two_composers_is_not_adopted() {
        let prefix = long_prefix();
        let bubbles = vec![
            (
                "c-a".into(),
                call(
                    "mcp-linger-wait_for_user_input",
                    "completed",
                    &format!("{prefix}甲"),
                ),
            ),
            (
                "c-b".into(),
                call(
                    "mcp-linger-wait_for_user_input",
                    "completed",
                    &format!("{prefix}乙"),
                ),
            ),
        ];
        assert!(composer_of_unique_text_prefix(&bubbles, &prefix).is_none());
        assert!(composer_of_unique_text_prefix(&bubbles, "甲").is_none());
    }

    #[test]
    fn junk_rows_dont_derail_the_scan() {
        let mut broken = call("mcp-linger-wait_for_user_input", "loading", "x");
        broken["toolFormerData"]["rawArgs"] = json!("{不是 JSON");
        let bubbles = vec![
            ("c-junk".into(), json!({ "type": 2 })),
            (
                "c-junk2".into(),
                json!({ "toolFormerData": { "name": 42 } }),
            ),
            ("c-broken".into(), broken),
            (
                "c-good".into(),
                call("mcp-linger-wait_for_user_input", "loading", "要找的"),
            ),
        ];
        assert_eq!(
            composer_of_pending_wait(&bubbles, "要找的").as_deref(),
            Some("c-good")
        );
    }

    #[test]
    fn an_empty_message_matches_nothing() {
        // 空消息会跟一堆东西「相等」。宁可不认。
        let bubbles = vec![(
            "c-a".into(),
            call("mcp-linger-wait_for_user_input", "loading", ""),
        )];
        assert!(composer_of_pending_wait(&bubbles, "").is_none());
        assert_eq!(
            fate_of_wait(&bubbles, Some("c-a"), ""),
            WaitToolFate::Unknown
        );
    }

    #[test]
    fn a_loading_wait_is_not_an_abort() {
        let bubbles = vec![(
            "c-mine".into(),
            call("mcp-linger-wait_for_user_input", "loading", "在等这句"),
        )];
        assert_eq!(
            fate_of_wait(&bubbles, Some("c-mine"), "在等这句"),
            WaitToolFate::Loading {
                tool_call_id: "toolu_x".into()
            }
        );
    }

    #[test]
    fn stopping_in_cursor_writes_error_not_cancelled() {
        // 2026-08-14 真库：点停止后 toolFormerData.status = "error"。
        // 只认 cancelled 会漏掉这条，侧栏一直「等待回复」。
        let bubbles = vec![(
            "c-mine".into(),
            call("mcp-linger-wait_for_user_input", "error", "在等这句"),
        )];
        assert_eq!(
            fate_of_wait(&bubbles, Some("c-mine"), "在等这句"),
            WaitToolFate::Aborted {
                tool_call_id: "toolu_x".into()
            }
        );
    }

    #[test]
    fn a_cancelled_wait_is_also_an_abort() {
        let bubbles = vec![(
            "c-mine".into(),
            call("mcp-linger-wait_for_user_input", "cancelled", "在等这句"),
        )];
        assert_eq!(
            fate_of_wait(&bubbles, Some("c-mine"), "在等这句"),
            WaitToolFate::Aborted {
                tool_call_id: "toolu_x".into()
            }
        );
    }

    #[test]
    fn a_completed_wait_is_settled_not_aborted() {
        let bubbles = vec![(
            "c-mine".into(),
            call("mcp-linger-wait_for_user_input", "completed", "在等这句"),
        )];
        assert_eq!(
            fate_of_wait(&bubbles, Some("c-mine"), "在等这句"),
            WaitToolFate::Settled
        );
    }

    #[test]
    fn the_newest_loading_outranks_an_older_error_with_the_same_text() {
        let bubbles = vec![
            (
                "c-mine".into(),
                call_id(
                    "mcp-linger-wait_for_user_input",
                    "loading",
                    "同一句话",
                    "toolu_new",
                ),
            ),
            (
                "c-mine".into(),
                call_id(
                    "mcp-linger-wait_for_user_input",
                    "error",
                    "同一句话",
                    "toolu_old",
                ),
            ),
        ];
        assert_eq!(
            fate_of_wait(&bubbles, Some("c-mine"), "同一句话"),
            WaitToolFate::Loading {
                tool_call_id: "toolu_new".into()
            }
        );
    }

    #[test]
    fn another_composers_error_does_not_abort_this_wait() {
        let bubbles = vec![(
            "c-other".into(),
            call("mcp-linger-wait_for_user_input", "error", "在等这句"),
        )];
        assert_eq!(
            fate_of_wait(&bubbles, Some("c-mine"), "在等这句"),
            WaitToolFate::Unknown
        );
    }

    #[test]
    fn two_composers_with_the_same_aborted_text_are_a_standoff() {
        let bubbles = vec![
            (
                "c-a".into(),
                call("mcp-linger-wait_for_user_input", "error", "继续"),
            ),
            (
                "c-b".into(),
                call("mcp-linger-wait_for_user_input", "error", "继续"),
            ),
        ];
        assert_eq!(fate_of_wait(&bubbles, None, "继续"), WaitToolFate::Unknown);
    }

    #[test]
    fn the_instant_look_never_waits() {
        // 这一下压在等待落盘前面：只许扫一遍，扫空就走。
        let source = Fake::once(Vec::new());
        let resolver = IdentityResolver::new(source.clone());
        assert!(resolver.resolve_now("没人在等").is_none());
        assert_eq!(*source.calls.lock().unwrap(), 1, "同步这一下只许查一次");
    }

    #[test]
    fn the_watcher_keeps_looking_until_the_bubble_shows_up() {
        // 实测气泡比等待晚 6~9 秒，所以守着的那条必须扛得住连着几拍都是空的。
        let hit = vec![(
            "c-late".into(),
            call("mcp-linger-wait_for_user_input", "loading", "慢半拍"),
        )];
        let source = Arc::new(Fake {
            rounds: Mutex::new(vec![Vec::new(), Vec::new(), hit]),
            calls: Mutex::new(0),
        });
        let resolver = IdentityResolver::new(source.clone());
        assert_eq!(
            resolver
                .watch_with(
                    "慢半拍",
                    None,
                    Duration::from_secs(5),
                    Duration::from_millis(1)
                )
                .as_deref(),
            Some("c-late")
        );
        assert_eq!(*source.calls.lock().unwrap(), 3);
    }

    #[test]
    fn the_watcher_gives_up_instead_of_running_forever() {
        let source = Fake::once(Vec::new());
        let resolver = IdentityResolver::new(source.clone());
        let started = std::time::Instant::now();
        assert!(resolver
            .watch_with(
                "没人在等",
                None,
                Duration::from_millis(30),
                Duration::from_millis(5)
            )
            .is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "超时就得撒手，不能守到进程结束"
        );
    }

    #[test]
    fn minted_session_numbers_stay_adoptable_even_when_echoed_back() {
        assert!(adoptable("mcp-29256-1", Some(true)));
        assert!(adoptable("mcp-29256-1", None));
        assert!(
            adoptable("mcp-29256-1", Some(false)),
            "agent 回传临时号仍要收编，否则每一轮答完都闪未归类"
        );
        assert!(!adoptable("mcp-main", None));
        assert!(!adoptable("mcp-main", Some(false)));
        assert!(!adoptable("1f8772df-9b07-4475-b233-fbf017ff0004", None));
        assert!(!adoptable(
            "1f8772df-9b07-4475-b233-fbf017ff0004",
            Some(false)
        ));
        assert!(adoptable(
            "1f8772df-9b07-4475-b233-fbf017ff0004",
            Some(true)
        ));
        assert!(!adoptable("", None));
    }

    #[test]
    fn composer_ids_are_told_apart_from_everything_else() {
        assert!(looks_like_composer_id(
            "f4d46e2f-d9b6-4277-8a89-9e33e26d11d4"
        ));
        assert!(looks_like_composer_id(
            "F4D46E2F-D9B6-4277-8A89-9E33E26D11D4"
        ));
        // 拿这些去查 Cursor 库只会白查一遍。
        assert!(looks_minted("mcp-45824-13"));
        assert!(looks_minted("mcp-29256-1"));
        assert!(!looks_minted("mcp-main"));
        assert!(!looks_like_composer_id("mcp-29256-1"));
        assert!(!looks_like_composer_id("main"));
        assert!(!looks_like_composer_id(""));
        assert!(!looks_like_composer_id(
            "f4d46e2f-d9b6-4277-8a89-9e33e26d11d4-extra"
        ));
        assert!(!looks_like_composer_id(
            "f4d46e2g-d9b6-4277-8a89-9e33e26d11d4"
        ));
        assert!(!looks_like_composer_id("f4d46e2f-d9b6-4277-8a89"));
        // Grok 旁路 id。函数体不准为它改语义：前缀让现网 47 处自动忽略。
        assert!(!looks_like_composer_id(
            "grok-f4d46e2f-d9b6-4277-8a89-9e33e26d11d4"
        ));
    }

    #[test]
    fn keys_outside_the_bubble_namespace_are_ignored() {
        assert_eq!(composer_of_key("bubbleId:c-1:b-1"), Some("c-1"));
        assert_eq!(composer_of_key("composerData:c-1"), None);
        assert_eq!(composer_of_key("bubbleId::b-1"), None);
        assert_eq!(composer_of_key("nonsense"), None);
    }

    /// 对着**本机真实的 Cursor 库**跑一遍：别的单测喂的都是我们自己造的 JSON，
    /// Cursor 改了字段它们照样全绿，只有这一条能回答「还认不认得出来」。
    ///
    /// 它不断言「一定找得到」——跑的时候未必正好有等待卡着。它断言的是：
    /// 扫得动、解析得出、认得出工具名。
    ///
    /// ```text
    /// cargo test -p linger --bin linger \
    ///   cursor_identity::tests::real_cursor_tail_still_parses -- --ignored --exact --nocapture
    /// ```
    #[test]
    #[ignore = "要本机真有 Cursor 库"]
    fn real_cursor_tail_still_parses() {
        let Some(path) = crate::mirror::store::SqliteBubbles::default_path() else {
            eprintln!("跳过：定位不到 Cursor 库");
            return;
        };
        let started = std::time::Instant::now();
        let bubbles = SqliteTail::new(path)
            .recent_bubbles(TAIL_LIMIT)
            .expect("最新那批气泡该读得出来");
        let elapsed = started.elapsed();
        let waits = bubbles
            .iter()
            .filter(|(_, b)| b.get("toolFormerData").is_some_and(is_wait_tool))
            .count();
        let in_flight = bubbles
            .iter()
            .filter(|(_, b)| {
                b.get("toolFormerData")
                    .is_some_and(|t| is_wait_tool(t) && is_in_flight(t))
            })
            .count();
        eprintln!(
            "取样 {} 条 / {:?}；其中 wait 工具 {waits} 条，正卡着的 {in_flight} 条",
            bubbles.len(),
            elapsed
        );
        // 逐条打出来：认不出身份时，第一件要看的就是「Rust 侧到底看见了什么」。
        for (composer_id, bubble) in &bubbles {
            let Some(tool) = bubble.get("toolFormerData") else {
                continue;
            };
            if !is_wait_tool(tool) {
                continue;
            }
            let message = sent_message(tool).unwrap_or_else(|| "<取不出 message>".into());
            eprintln!(
                "  {composer_id} status={:?} msg={:?}",
                tool.get("status").and_then(Value::as_str),
                message.chars().take(28).collect::<String>()
            );
        }
        assert!(!bubbles.is_empty(), "真库里不该一条气泡都取不到");
    }

    #[test]
    fn claimed_wait_outside_the_tail_still_lands_on_that_composer() {
        let a = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        assert_eq!(
            decide_claimed_identity(Some(a), true, None, 0).as_deref(),
            Some(a),
            "点查命中且窗口里没有同文 = 旧 wait 被刷出 200，落 claimed"
        );
    }

    #[test]
    fn a_stale_claimed_id_loses_to_the_unique_tail_hit() {
        let a = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let b = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        assert_eq!(
            decide_claimed_identity(Some(a), false, Some(b), 1).as_deref(),
            Some(b)
        );
    }

    #[test]
    fn two_loading_waits_in_the_tail_do_not_guess() {
        let a = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let b = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        assert!(
            decide_claimed_identity(Some(a), true, Some(b), 2).is_none(),
            "窗口内两对话同文不猜"
        );
    }

    #[test]
    fn a_different_text_loading_wait_on_claimed_does_not_land() {
        let a = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        assert!(
            decide_claimed_identity(Some(a), false, None, 0).is_none(),
            "claimed 上只有不同文的 loading，不落 A"
        );
    }

    #[test]
    fn a_same_text_wait_not_in_the_tail_still_prefers_claimed() {
        let a = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        assert_eq!(
            decide_claimed_identity(Some(a), true, None, 0).as_deref(),
            Some(a),
            "B 也有同文但不在窗口里 → 与现网只看见 200 一样，落 claimed"
        );
    }

    #[test]
    fn count_pending_composers_dedups_the_same_conversation() {
        let bubbles = vec![
            (
                "c-a".into(),
                call("mcp-linger-wait_for_user_input", "loading", "继续"),
            ),
            (
                "c-a".into(),
                call("mcp-linger-wait_for_user_input", "loading", "继续"),
            ),
            (
                "c-b".into(),
                call("mcp-linger-wait_for_user_input", "loading", "继续"),
            ),
        ];
        assert_eq!(count_pending_composers(&bubbles, "继续"), 2);
        assert_eq!(count_pending_composers(&bubbles, "别的"), 0);
    }
}
