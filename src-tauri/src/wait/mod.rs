use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use serde_json::{json, Value};

use crate::cursor_identity::WaitToolFate;
use crate::store::{gen_id, now_ms};

mod confirmed;
pub(crate) mod decision;

static CONNECTION_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Grok 的 TCP 断了但进程还在：等待先留在队列里这么久，等桥接把同一条再发来。
/// 跟 MCP 侧 `RECONNECT_GIVE_UP_MS` 对齐。过了点还没接上，就不再亮「等待回复」。
const GROK_PARK_MS: i64 = 90_000;

/// 「回复中」的两个阈值。
///
/// 放在一起声明是因为它们各有各的**唯一**职责，改一个不该顺手动别的：
///
/// | 常量 | 唯一职责 |
/// |---|---|
/// | `REPLYING_MAX_MS` | 无新鲜运行证据的兜底上限：防陈旧 loading 永远钉在回复中 |
/// | `REPLYING_RELIGHT_COOLDOWN_MS` | 明确停止之后，发现路径多久内不许把同一会话再点亮 |
/// | `BACKGROUND_RESUME_SUPPRESS_MS` | 明确停止之后，对话流里的 Cursor 后台收尾模板要再掐一轮 |
///
/// 正常路径用不上——agent 答完就 `enqueue`，当场回到 `waitingUser`。
///
/// **这里没有「静默超时」**，是刻意的：DB 探针的静默分不清「在思考（还在跑）」与
/// 「答完了（没挂新等待）」——思考/正文气泡都是跑完才落库，纯思考的几分钟里库里
/// 一个字都不变。旧的 20s 静默线/90s 盲等线正是「思考期掉离线、结论出来又点亮」
/// 这个抖动的根源（2026-08-13 用户实测），已删除。收束只认**明确**信号：
/// 新等待到达 / 谓词说停 / 本轮工具被掐成 error / 用户清空 / 天花板。
/// 谓词 false 与工具中止都是立刻离线，不再走 6 秒宽限（用户要「点停止立马掉」）。
const REPLYING_MAX_MS: i64 = 30 * 60_000;

/// 谓词说停之后，Cursor 那边收尾的气泡（最后一段正文、改写成 error 的工具）还会
/// 晚几秒才落库。它们是新 id，发现路径会把刚离线的会话再点亮，2 秒后谓词再说停——
/// 侧栏闪一下。这个窗口内发现路径不许重亮；用户经 Linger 回复（`resolve_front`）
/// 不受它管。
///
/// 只有**权威**停止信号启动它。库里推出来的中止（探针 `Aborted`）不算：一条 `error`
/// 工具可能只是模型的一次失败调用、对话还在跑，下一条气泡得能一拍内点回来。
/// 天花板收束也不算：跑了 30 分钟还在冒新气泡的对话该立刻重新点亮。
/// 10 秒只有推理支撑，真机若见闪烁或点亮偏晚，改这一处。
///
/// 用户在聊天框点的中断不走这扇窗。那一次拉上 [`SessionMeta::block_new_waits`]，
/// 发现路径一直不许再点亮，直到用户自己再发一句。冷却过了就复活，正是「点了中断、
/// 几秒后又自己起来」。
const REPLYING_RELIGHT_COOLDOWN_MS: i64 = 10_000;

/// 外部 Grok 的文件还在写、但「回复中」被静默收掉之后，发送仍进待发队列的窗口。
///
/// 比一次文件轮询长，盖住工具之间的空档。明确停止会把这个时间戳清掉，
/// 下一句可以开新一轮；停后冷却里的收尾气泡不会再把发送关进队列。
const GROK_TURN_HOLD_MS: i64 = 45_000;

/// 探针把「回复中」清掉之后，临时号回贴还认多久。
///
/// wait 常在气泡落库前就到桥接，`replying_composer_ids` 已经空了。15 秒够盖住
/// 这一跳，又短过用户再开一条新对话的常见间隔。标题门 / 空 claim 门仍在。
pub(crate) const RECENTLY_REPLYING_MS: i64 = 15_000;

/// Linger 点停止之后，Cursor 还可能把后台 `agent.request` 收尾当成新一轮
/// （`Briefly inform the user about the task result`）。现场空档约 9 分钟。
/// 这个窗口内对话流见到收尾脚手架就再发一次 `composer.stop`。
pub(crate) const BACKGROUND_RESUME_SUPPRESS_MS: i64 = 30 * 60_000;
pub(crate) const BACKGROUND_RESUME_STOP_INTERVAL_MS: i64 = 10_000;

/// 一次活性探测的结论。
///
/// 定义在这里而不是探针那一侧：它是**状态机的输入词汇**，而 `wait` 是核心模块、
/// `mirror` 是可缺席的（定位不到 Cursor 库时探针根本不存在）。反过来依赖会把
/// 核心链路挂在一个可选模块上。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pulse {
    /// 有新气泡，或本轮起的工具还没落定——对面还在动。
    Moved,
    /// 本轮起的工具被掐成 `error` / `cancelled`，没有还在 loading 的。点停止。
    Aborted,
    /// 既没有新气泡，也没有未落定的工具。思考期也会是这个结论，**不是**停止证据。
    Quiet,
    /// 探不了：没有 composerId、读库失败，或基线为空（多半根本不是 Composer 会话）。
    Unavailable,
}

#[derive(Debug, Clone)]
pub struct WaitRequest {
    pub execution_report: Option<Value>,
    pub decision: Option<Value>,
    pub request_id: String,
    pub session_id: String,
    pub composer_id: Option<String>,
    pub message: String,
    pub prompt: String,
    pub title: Option<String>,
    pub followups: Vec<String>,
    pub images: Vec<Value>,
    pub deadline_ms: i64,
    pub progress_total_ms: i64,
    /// MCP `initialize` 的 clientInfo.name。Grok CLI 会带 grok，用来和 Cursor 的 mcp 铸号分开。
    pub mcp_client: Option<String>,
    /// Grok CLI 进程环境里的 `GROK_SESSION_ID`。用来对上 `updates.jsonl`。
    pub grok_session_id: Option<String>,
    /// Cursor 这次工具调用的 id。身份反查用它点气泡，不靠标题。
    pub tool_call_id: Option<String>,
}

/// 忙碌代回看的队首。正文用等待原文，空正文不拿 prompt 顶上。
#[derive(Debug, Clone)]
pub struct BusyAutoFront {
    pub request_id: String,
    pub message: String,
    pub images: usize,
    pub parked: bool,
}

/// ticker 扫 Cursor 库用的排队摘要。不含 reply channel，可以在锁外拿着走。
#[derive(Debug, Clone)]
pub struct QueuedWait {
    pub request_id: String,
    pub session_id: String,
    pub composer_id: Option<String>,
    pub message: String,
    pub title: Option<String>,
    /// Grok CLI 的等待。Cursor 库里没有它的工具气泡，不能拿来做中止探测。
    pub grok: bool,
}

pub(crate) struct BridgeRenewal {
    pub session_id: String,
    pub read_since: i64,
    pub updated_followups: Vec<String>,
}

pub(crate) fn followups_from_payload(payload: &Value) -> Vec<String> {
    payload
        .get("followups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

impl WaitRequest {
    pub fn from_frame(frame: &Value) -> Self {
        let payload = frame.get("payload").unwrap_or(frame);
        let message = string_field(payload, "message").unwrap_or_default();
        let prompt = string_field(payload, "prompt").unwrap_or_else(|| message.clone());

        Self {
            execution_report: payload.get("executionReport").filter(|v|v.is_object()).cloned(),
            decision: payload.get("decision").filter(|v| !v.is_null()).cloned(),
            request_id: string_field(payload, "requestId")
                .or_else(|| string_field(payload, "request_id"))
                .unwrap_or_else(|| gen_id("wait")),
            session_id: string_field(payload, "sessionId")
                .or_else(|| string_field(payload, "session_id"))
                .unwrap_or_else(|| "default".into()),
            composer_id: string_field(payload, "composerId")
                .or_else(|| string_field(payload, "composer_id")),
            message,
            prompt,
            title: string_field(payload, "title"),
            followups: followups_from_payload(payload),
            images: payload
                .get("images")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            deadline_ms: payload
                .get("deadlineMs")
                .or_else(|| payload.get("deadline_ms"))
                .and_then(Value::as_i64)
                .unwrap_or(0),
            mcp_client: string_field(payload, "mcpClient")
                .or_else(|| string_field(payload, "mcp_client")),
            grok_session_id: string_field(payload, "grokSessionId")
                .or_else(|| string_field(payload, "grok_session_id")),
            tool_call_id: string_field(payload, "toolCallId")
                .or_else(|| string_field(payload, "tool_call_id"))
                .or_else(|| string_field(payload, "lingerToolCallId")),
            progress_total_ms: payload
                .get("progressTotalMs")
                .or_else(|| payload.get("progress_total_ms"))
                .and_then(Value::as_i64)
                .unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone)]
pub enum BridgeReply {
    Frame(Value),
    Resolve {
        request_id: String,
        session_id: String,
        text: String,
        images: Vec<Value>,
    },
    Cancel {
        request_id: String,
        session_id: String,
        /// true = Cursor 已经掐掉这一轮，MCP 不该再回 isError，否则模型会把
        /// 「工具失败」当成续跑信号，马上再调一次 wait。
        silent: bool,
        /// 为什么撤。桥接会把它原样放进回给模型的 isError 文本里（现有 `waitCancel` 处理
        /// 已经认 `payload.reason`），所以这句话是写给模型看的：说清「接下来该怎么做」，
        /// 只说「被取消了」它会原地重试到死。`None` = 沿用桥接的缺省文案。
        reason: Option<String>,
    },
}

impl BridgeReply {
    pub fn to_frame(&self) -> Value {
        match self {
            Self::Frame(value) => value.clone(),
            Self::Resolve {
                request_id,
                session_id,
                text,
                images,
            } => json!({
                "type": "resolve",
                "requestId": request_id,
                "sessionId": session_id,
                "text": text,
                "images": images,
                "payload": {
                    "requestId": request_id,
                    "sessionId": session_id,
                    "text": text,
                    "images": images,
                }
            }),
            Self::Cancel {
                request_id,
                session_id,
                silent,
                reason,
            } => {
                let mut payload = json!({
                    "requestId": request_id,
                    "sessionId": session_id,
                    "silent": silent,
                });
                if let Some(reason) = reason {
                    payload["reason"] = json!(reason);
                }
                json!({
                    "type": "waitCancel",
                    "requestId": request_id,
                    "sessionId": session_id,
                    "silent": silent,
                    "payload": payload,
                })
            }
        }
    }
}

/// 等待的超时/续期策略，由 `Settings` 的分钟值换算而来。
///
/// 语义取自前端：composer 状态条第二个计时器的 tooltip 是「强制续期时间：」+
/// `front.progressTotalMs`，所以 `progressTotalMs` 就是强制续期间隔；
/// 「会话时长」读 `waitSnapshot.sessionMeta.createdAt`，「续期次数」读
/// `sessionMeta.renewCount`。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WaitPolicy {
    /// 单次等待的存活窗口；0 = 永不超时。
    pub agent_timeout_ms: i64,
    pub auto_renew: bool,
    /// 距到期还剩这么多时就续期。
    pub renew_before_ms: i64,
    /// 无论离到期多远，每隔这么久强制续期一次；0 = 关闭。
    pub force_renew_ms: i64,
    /// 从入队起算的累计存活硬上限；0 = 关闭。
    ///
    /// 它是**唯一**不受 `auto_renew` 摆布的那条线，防的正是「续期永不停」：Cursor 中止
    /// 一轮时不发 `notifications/cancelled`，那条等待再没有别的出口，桥接器手里的会话号
    /// 也就永远回不到池子里，只能铸新号——用户看到的是凭空多出来的标签。
    pub max_lifetime_ms: i64,
}

impl WaitPolicy {
    pub fn from_settings(
        agent_timeout_min: f64,
        auto_renew: bool,
        renew_before_min: f64,
        force_renew_min: f64,
        max_lifetime_min: f64,
    ) -> Self {
        let ms = |min: f64| {
            if min.is_finite() && min > 0.0 {
                (min * 60_000.0) as i64
            } else {
                0
            }
        };
        Self {
            agent_timeout_ms: ms(agent_timeout_min),
            auto_renew,
            renew_before_ms: ms(renew_before_min),
            force_renew_ms: ms(force_renew_min),
            max_lifetime_ms: ms(max_lifetime_min),
        }
    }
}

/// 一条 MCP 会话的等待链元数据。
///
/// `created_at` 跨越整条链存活：agent 干活期间队列里没有该会话的等待，随后又发来
/// 新的等待，`created_at` 保持不变，所以「会话时长」统计的是整个 MCP 会话已经持续
/// 多久，而 composer 上的 `wait_elapsed` 只统计当前这一条等待。
#[derive(Debug, Clone)]
struct SessionMeta {
    created_at: i64,
    renew_count: u32,
    /// 用户回复之后、agent 下一条等待到达之前的那一段。`None` = 不在回复中。
    replying: Option<Replying>,
    /// 上一轮被 Cursor 掐掉的 wait 工具 id。新等待刚入队时库里还是这条 error，
    /// 认它会把第二轮秒撤掉；id 变了才是这一轮新的停止。
    last_aborted_tool_id: Option<String>,
    /// 最近一次**权威**停止（谓词 false / Linger 或手机点停止 / Cursor 掐掉 wait 工具）的时刻。
    /// 发现路径在 [`REPLYING_RELIGHT_COOLDOWN_MS`] 内不许把它再点亮；
    /// 探针推出来的中止与天花板收束都不记。
    ///
    /// 这个时刻**不能**拿来拒新的 `wait_for_user_input`：正常回合结束也会写它
    /// （状态轮询说停了、Grok 这一轮 prompt 返回）。30 分钟内一律拒等，会把
    /// 用户没点停止的下一轮等待也挡掉。拒等只用 [`SessionMeta::block_new_waits`]。
    last_explicit_stop_at: Option<i64>,
    /// 用户在 Linger（桌面或手机）点了停止。为 true 时新的等待不入队、不点亮
    /// 「等待回复」，直到 [`WaitState::start_replying_from_user`] 把用户自己的
    /// 下一句发出去。没有超时：停住就停住，不靠 30 分钟窗口自己放行。
    block_new_waits: bool,
    /// 最近一次因后台收尾脚手架再发 `composer.stop` 的时刻，用来限频。
    last_bg_resume_suppress_at: Option<i64>,
    /// 外部 Grok CLI 最近一次写文件的时刻。`None` = 没见过，或被明确停止清掉。
    /// 「回复中」被静默收掉之后，[`GROK_TURN_HOLD_MS`] 内发送仍进待发队列。
    last_external_at: Option<i64>,
    /// 文件里还开着 `wait_for_user_input`，Linger 这边还没挂上可投递的等待。
    ///
    /// 答复正文会先从工具参数里落进聊天，MCP 那一拍可能晚很多。这段时间侧栏不能
    /// 掉成空闲，否则下一句会直接开新一轮，输入框上方的待发队列就不会出现。
    /// 从 [`SessionMeta::model_wait_at`] 起超过 [`GROK_PARK_MS`] 还没进队列，就当成
    /// 桥接没接回来：不再画「回复中」，下一句可以开新一轮。
    model_wait_open: bool,
    /// [`model_wait_open`](Self::model_wait_open) 这次记下的时刻。`None` = 没开着。
    model_wait_at: Option<i64>,
    /// Linger 自己拉起的 `session/prompt` 还没返回。
    ///
    /// 连接重试时 `updates.jsonl` 会停写。天花板若照旧在 30 分钟后收掉「回复中」，
    /// 侧栏就变成离线，回复却还没落地。这个标记只挡住天花板，点停止和 prompt
    /// 返回照样结束「回复中」。
    prompt_open: bool,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(crate) struct StopScope {
    requests: Vec<String>,
    replying_since: Option<i64>,
    model_wait_at: Option<i64>,
}

impl StopScope {
    pub(crate) fn has_only_local_waits(&self) -> bool {
        !self.requests.is_empty() && self.replying_since.is_none() && self.model_wait_at.is_none()
    }
}

pub(crate) struct ReplyTarget {
    pub(crate) request_id: String,
    pub(crate) confirms: bool,
    pub(crate) workspace: Option<String>,
    client: Option<String>,
}

enum ReplyExpectation<'a> {
    Request(&'a str),
    Live(&'a ReplyTarget),
}

impl SessionMeta {
    fn new(created_at: i64) -> Self {
        Self {
            created_at,
            renew_count: 0,
            replying: None,
            last_aborted_tool_id: None,
            last_explicit_stop_at: None,
            block_new_waits: false,
            last_bg_resume_suppress_at: None,
            last_external_at: None,
            model_wait_open: false,
            model_wait_at: None,
            prompt_open: false,
        }
    }

    /// 文件里的等待还在重连窗口内，侧栏要保持「回复中」，发送留在待发队列。
    fn model_wait_pending(&self, now: i64) -> bool {
        self.model_wait_open
            && self
                .model_wait_at
                .is_some_and(|at| now.saturating_sub(at) < GROK_PARK_MS)
    }
}

/// 「agent 正在干活」这一段。
///
/// 它必须挂在 [`SessionMeta`] 上而不是队列里：这一段的定义就是「队列里没有这个会话」。
#[derive(Debug, Clone)]
struct Replying {
    /// 进入这一段的时刻。前端计时保持这个起点，活性确认不会重置它。
    since: i64,
    /// 探针与执行谓词的目标。`None` = 这条等待没带 composerId，只能靠天花板兜底。
    composer_id: Option<String>,
    /// 补丁执行谓词曾经用来记「首次说停」的时刻。点停止改为立刻清掉整段
    /// `replying` 之后，这个字段只还会被「在动」证据清成 None，不再单独触发收束。
    stopped_at: Option<i64>,
    /// Fresh live-client confirmation, never a repeated loading bubble. This
    /// lease is not restored from disk without new live proof.
    confirmed_running_at: Option<i64>,
}

impl Replying {
    /// Long tasks keep their original start while fresh live evidence extends
    /// the fallback deadline. Stale DB loading alone cannot extend it.
    fn deadline(&self) -> i64 {
        self.since.max(self.confirmed_running_at.unwrap_or(self.since))
            .saturating_add(REPLYING_MAX_MS)
    }

    fn confirm_running(&mut self, now: i64) {
        self.stopped_at = None;
        self.confirmed_running_at = Some(self.confirmed_running_at.unwrap_or(self.since).max(now));
    }
}

#[derive(Debug, Clone)]
struct WaitEntry {
    decision: Option<Value>,
    execution_report: Option<Value>,
    request_id: String,
    session_id: String,
    composer_id: Option<String>,
    message: String,
    prompt: String,
    title: Option<String>,
    followups: Vec<String>,
    images: Vec<Value>,
    enqueued_at: i64,
    /// 回复轮次的起始时间，跨进程保持不变。超时计时 enqueued_at 可在恢复时重置。
    read_since: i64,
    deadline_ms: i64,
    progress_total_ms: i64,
    /// 当前存活窗口的起算时刻；每次续期推到 now。到期判定基于它而不是
    /// `enqueued_at`，这样续期不会篡改前端显示的等待起始时间。
    window_started_at: i64,
    renew_count: u32,
    source_client_id: Option<String>,
    /// 扫到这条等待对应的 Cursor 工具气泡还在 `loading` 时记下它的 toolCallId。
    /// 之后同一条变成 error / cancelled 才撤队——上一轮同文案的 error 气泡 id 对不上。
    cursor_tool_call_id: Option<String>,
    /// 服务端解析出的工作区归属（`WorkspaceClaim` 的取值）。
    ///
    /// 刻意不放进 `WaitRequest`：它不在 MCP 载荷里，是桥接按 composerId 反查、
    /// 或按连接上报的 cwd 定出来的。存在这里而不是每次现从连接上取，是为了让 resolve
    /// 时的断言与落盘时的盖章比**同一个值**——两者取不同源的话，权威盖章一落地就会
    /// 把真实回复判成跨项目投递。
    workspace: Option<String>,
    reply_tx: Option<mpsc::Sender<BridgeReply>>,
    /// 桥接那一侧此刻认的 requestId。
    ///
    /// 缺省就是 `request_id`。只有被「续接」过的条目（`adopt_renewal`：模型把同一条回答又发了
    /// 一遍、新的 MCP 调用顶替了旧通道）才不同：条目在 app 侧保持原 id（前端按 `front.requestId`
    /// 判「新回复到了」，不能变），而 `resolve` / `waitCancel` 帧必须写桥接当前那次调用的 id，
    /// 否则它按 id 过滤直接丢掉。
    wire_request_id: Option<String>,
    /// Grok CLI 的等待。进程退出时只停这些会话。不要拿它给 Claude / ChatGPT 记账。
    grok: bool,
    /// 同一会话里后到的一条顶掉先到的。Grok、Claude、ChatGPT 都是这样。
    /// Cursor 仍是先来后答。旧的 `waits.json` 没有这个字段时，Grok 仍靠 `grok`。
    latest: bool,
    /// TCP 断了、Grok 进程还在。通道先摘掉，重连后的同一句再接上。
    /// `None` = 通道还在，或这条等待本来就没有桥。
    parked_at: Option<i64>,
}

impl WaitEntry {
    fn from_request(
        request: WaitRequest,
        source_client_id: Option<String>,
        reply_tx: Option<mpsc::Sender<BridgeReply>>,
        workspace: Option<String>,
    ) -> Self {
        let now = now_ms();
        let grok = request_is_grok(&request);
        let latest = request_uses_latest_wait(&request);
        Self {
            request_id: request.request_id,
            session_id: request.session_id,
            composer_id: request.composer_id,
            message: request.message,
            prompt: request.prompt,
            title: request.title,
            execution_report: request.execution_report,
            decision: request.decision.map(|raw| {let mut c=decision::card(&raw).expect("validated before enqueue"); c["_input"]=raw;c}),
            followups: request.followups,
            images: request.images,
            enqueued_at: now,
            read_since: now,
            deadline_ms: request.deadline_ms,
            progress_total_ms: request.progress_total_ms,
            window_started_at: now,
            renew_count: 0,
            source_client_id,
            cursor_tool_call_id: None,
            workspace,
            reply_tx,
            wire_request_id: None,
            grok,
            latest,
            parked_at: None,
        }
    }

    /// 写进 `resolve` / `waitCancel` 帧的 requestId：桥接当前那次调用认的那个。
    fn wire_id(&self) -> String {
        self.wire_request_id
            .clone()
            .unwrap_or_else(|| self.request_id.clone())
    }

    /// 两个 id 都认：app 侧的 `request_id`（界面、`queued_waits` 用），
    /// 与桥接后续帧（`waitCancel`）里带的那个。
    fn has_request_id(&self, id: &str) -> bool {
        self.request_id == id || self.wire_request_id.as_deref() == Some(id)
    }

    /// 去 Cursor 库里认这条等待的工具气泡、以及判「同一句话又发了一遍」用的文本。
    fn probe_text(&self) -> &str {
        if self.message.is_empty() {
            &self.prompt
        } else {
            &self.message
        }
    }

    /// 本条等待的存活窗口：调用方显式给了 deadline 就用它，否则用设置里的
    /// agent 超时。返回 0 表示不超时。
    fn window_ms(&self, policy: &WaitPolicy) -> i64 {
        if self.deadline_ms > 0 {
            self.deadline_ms
        } else {
            policy.agent_timeout_ms
        }
    }

    fn expires_at(&self, policy: &WaitPolicy) -> Option<i64> {
        let window = self.window_ms(policy);
        (window > 0).then(|| self.window_started_at + window)
    }

    /// 硬上限从 `enqueued_at` 起算，不是 `window_started_at`——后者每次续期都推到 now，
    /// 正是这条线要拦的东西。
    fn hard_expires_at(&self, policy: &WaitPolicy) -> Option<i64> {
        (policy.max_lifetime_ms > 0).then(|| self.enqueued_at + policy.max_lifetime_ms)
    }

    /// 强制续期间隔缺省时回落到设置值，前端那个 tooltip 才有意义
    /// （MCP 调用方几乎从不显式传 progressTotalMs）。
    fn progress_total(&self, policy: &WaitPolicy) -> i64 {
        if self.progress_total_ms > 0 {
            self.progress_total_ms
        } else {
            policy.force_renew_ms
        }
    }

    fn snapshot(&self, index: usize, policy: &WaitPolicy) -> Value {
        json!({
            "requestId": self.request_id,
            "sessionId": self.session_id,
            "composerId": self.composer_id,
            "message": self.message,
            "prompt": self.prompt,
            "title": self.title,
            "enqueuedAt": self.enqueued_at,
            "deadlineMs": self.window_ms(policy),
            "progressTotalMs": self.progress_total(policy),
            "expiresAt": self.expires_at(policy),
            "renewCount": self.renew_count,
            "executionReport": self.execution_report,
            "followups": self.followups,
            "images": self.images,
            "index": index,
            // TCP 断了、回复通道已经摘掉。这时答进去模型收不到，桌面应留在待发队列。
            "parked": self.parked_at.is_some(),
        })
    }

    /// 列表帧上每条会话的队首。手机还没把这一会话设成活动视角时，`front` 是空的，
    /// 但侧栏已经标着「等待回复」。点进去不能等整段历史到了才亮等待条。
    ///
    /// 不带 `message` / `prompt` / `images`：那是回复正文，列表每次推送都带上会把长回复再传一遍。
    fn list_front(&self, policy: &WaitPolicy) -> Value {
        json!({
            "requestId": self.request_id,
            "sessionId": self.session_id,
            "expiresAt": self.expires_at(policy),
            "executionReport": self.execution_report,
            "followups": self.followups,
            "parked": self.parked_at.is_some(),
            "index": 0,
        })
    }
}

/// 写给被顶掉的那次 Grok `wait_for_user_input`。成功结果，不是工具失败：
/// 失败会让模型再调一次。这不是用户的话，规则里认这个前缀。
pub const GROK_WAIT_SUPERSEDED: &str = "\
__WAIT_SUPERSEDED__
This wait_for_user_input was replaced by a newer call in the same turn. This is not the user. Do not answer it. Do not call wait_for_user_input again until the newer call returns.";

/// 点停止之后再来的 `wait_for_user_input` 回给模型的那句。
///
/// 桥接会把它放进 isError 文本（`silent` 挡不住这句，见 MCP 安装测试）。
/// 写成「不要再调」而不是「被取消了」：只说取消，模型会当成工具失败再挂一次。
pub const EXPLICIT_STOP_WAIT_REASON: &str = "\
The user stopped this session in Linger. Do not call wait_for_user_input again. \
End this turn now. Another call is refused until the user sends a new message.";

fn mcp_client_is_grok(name: Option<&str>) -> bool {
    name.is_some_and(|name| name.to_ascii_lowercase().contains("grok"))
}

/// Grok 导入 Claude 的 MCP 配置时，`mcpClient` 会是 `claude`，同时仍带 `GROK_SESSION_ID`。
fn request_is_grok(request: &WaitRequest) -> bool {
    mcp_client_is_grok(request.mcp_client.as_deref())
        || request
            .grok_session_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
}

/// 外部客户端后到的等待顶掉先到的。Cursor 不在这里。
/// 有 Grok 会话号时仍算 Grok，即使 `mcpClient` 写成了 `claude`。
fn request_uses_latest_wait(request: &WaitRequest) -> bool {
    if request.decision.is_some() { return false; }
    if request_is_grok(request) {
        return true;
    }
    if crate::platforms::is_chatgpt_id(&request.session_id)
        || crate::platforms::acp_cli::spec_for_id(&request.session_id).is_some()
        || crate::platforms::is_antigravity_id(&request.session_id)
    {
        return true;
    }
    matches!(
        request.mcp_client.as_deref().map(str::trim),
        Some("claude" | "chatgpt" | "kiro" | "kiro-ide" | "antigravity")
    )
}

fn entry_uses_latest(entry: &WaitEntry) -> bool {
    entry.decision.is_none() && (entry.grok || entry.latest)
}

fn refuse_wait_after_explicit_stop(
    request_id: &str,
    session_id: &str,
    reply_tx: Option<mpsc::Sender<BridgeReply>>,
) {
    if let Some(tx) = reply_tx {
        let _ = tx.send(BridgeReply::Cancel {
            request_id: request_id.to_string(),
            session_id: session_id.to_string(),
            silent: true,
            reason: Some(EXPLICIT_STOP_WAIT_REASON.to_string()),
        });
    }
    eprintln!("[wait] refuse wait after explicit stop req={request_id} session={session_id}");
}

fn reply_superseded(entry: WaitEntry) {
    let request_id = entry.wire_id();
    let session_id = entry.session_id.clone();
    eprintln!(
        "[wait] supersede req={} session={session_id} wire={request_id}",
        entry.request_id
    );
    if let Some(tx) = entry.reply_tx {
        let _ = tx.send(BridgeReply::Resolve {
            request_id,
            session_id,
            text: GROK_WAIT_SUPERSEDED.to_string(),
            images: Vec::new(),
        });
    }
}

/// 把这个会话里已经排着的「后到顶替」等待摘出来。Cursor 的等待留在队列里，仍按先来后答。
fn drain_grok_waits(queue: &mut VecDeque<WaitEntry>, session_id: &str) -> Vec<WaitEntry> {
    let mut kept = VecDeque::with_capacity(queue.len());
    let mut retired = Vec::new();
    while let Some(entry) = queue.pop_front() {
        if entry.session_id == session_id && entry_uses_latest(&entry) {
            retired.push(entry);
        } else {
            kept.push_back(entry);
        }
    }
    *queue = kept;
    retired
}

/// 一次 `tick` 的结果；非空即说明 waitSnapshot 变了，需要向前端推一帧。
#[derive(Debug, Default, PartialEq)]
pub struct WaitTick {
    /// (session_id, request_id, 续期后的累计次数)
    pub renewed: Vec<(String, String, u32)>,
    /// 已超时被摘掉并通知 bridge 取消的等待
    pub expired: Vec<(String, String)>,
    /// 文件里的等待过了重连窗口还没进队列，不再画「回复中」。
    pub released: Vec<String>,
}

impl WaitTick {
    pub fn changed(&self) -> bool {
        !self.renewed.is_empty() || !self.expired.is_empty() || !self.released.is_empty()
    }
}

#[derive(Debug, Clone)]
struct BridgeConnection {
    cwd: Option<String>,
    pid: Option<i64>,
    /// 校验并归一之后的工作区路径；`None` = 这条连接报不出可信的工作区。
    ///
    /// 与 `cwd` 分开存是因为两者用途不同：`cwd` 只管标题栏显示，错了顶多难看；
    /// 这个字段要拿去给会话盖章、拿去做跨项目断言，错了会把回复投进别的项目。
    /// 校验（摸文件系统）在 bridge 侧做完再传进来，不压在这把锁下面。
    workspace: Option<String>,
    /// 这条连接上出现过 Grok CLI 的等待。进程退出时只停这些会话。
    grok: bool,
    /// Claude / ChatGPT 的等待。进程还在时断线只摘通道。进程退出不走 Grok 的 halt。
    owned: bool,
    /// The bridge can confirm that a reply reached an attached MCP call.
    reply_receipts: bool,
    autonomy_protocol: u32,
    decision_protocol: u32,
    /// 这条连接服务过的侧栏会话。等待被用户接走后队列里已经没有它，
    /// 进程退出时还要靠这份名单把「回复中」收掉。
    sessions: HashSet<String>,
}

/// 一条桥接连接断开时能带走的事实。
/// `park_client` 不摘 Grok 等待；`disconnect_client` 会摘。
pub struct ClientGone {
    pub removed_waits: usize,
    pub pid: Option<i64>,
    pub grok: bool,
    pub sessions: Vec<String>,
}

/// 本进程没有写入端口文件时，文件上的那个主人。`alive == false` 表示主人已经不在。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgePortBlock {
    pub port: u16,
    pub pid: Option<i64>,
    pub profile: Option<String>,
    pub alive: bool,
}

#[derive(Debug, Default)]
struct WaitInner {
    queue: VecDeque<WaitEntry>,
    // Short-lived structured replies for a renewed MCP invocation. Never persisted.
    decision_results: HashMap<String, Value>,
    bridge_port: Option<u16>,
    bridge_cwd: Option<String>,
    /// 没抢到端口文件时才有值。`None` 表示没有这条故障（含还没启动 bridge）。
    port_block: Option<BridgePortBlock>,
    port_file: Option<std::path::PathBuf>,
    connections: HashMap<String, BridgeConnection>,
    policy: WaitPolicy,
    /// 按 session_id 保留的等待链元数据；只在用户显式清空该会话的等待时丢弃，
    /// bridge 断线这种瞬时事件不动它。
    session_meta: HashMap<String, SessionMeta>,
    /// 刚离开「回复中」的 composer UUID → 离开时刻。给临时号回贴用。
    recently_replying: HashMap<String, i64>,
    /// 离线续聊时对面还在跑：先收住正文，对面一停再 `composer.submit`。
    pending_resume: HashMap<String, ResumeStash>,
    /// 用户在 Grok 通道重连前发出的回复。键是 session_id。
    detached_reply: HashMap<String, DetachedReply>,
    reply_receipts: HashMap<String, confirmed::PendingReceipt>,
}

/// Grok 等待的 TCP 已经断了、用户先回了话。重连把同一句 wait 再送来时投出去。
#[derive(Debug, Clone)]
struct DetachedReply {
    request_id: String,
    wait_text: String,
    user_text: String,
    images: Vec<Value>,
    held_at: i64,
}

/// 离线续聊被 `getStatus` 挡住时收住的那一句。不落盘。
#[derive(Debug, Clone)]
pub struct ResumeStash {
    pub composer_id: String,
    pub text: String,
    pub images: Vec<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct WaitState {
    inner: Arc<Mutex<WaitInner>>,
    /// `replying.json`。空 = 不落盘（单测）。和 `inner` 一样按 Arc 共享，
    /// `clone` 出去的等待状态写的是同一份文件。
    persist_path: Arc<Mutex<Option<std::path::PathBuf>>>,
    persist_sig: Arc<Mutex<String>>,
    /// `waits.json`。队列里的「等待回复」重启后还要在，不能只活在内存里。
    waits_path: Arc<Mutex<Option<std::path::PathBuf>>>,
    waits_sig: Arc<Mutex<String>>,
    /// 这次进程已经把关机前的等待填回队列。桥接开听之后再填会和重连的等待打架。
    boot_restored: Arc<AtomicBool>,
    /// `restore_waiting_file` 已经把磁盘上的清单读进内存。在这之前，空队列不能
    /// 覆写还在的 `waits.json`：恢复「回复中」会先落盘。
    waits_loaded: Arc<AtomicBool>,
}

/// 关机前还在「回复中」的会话。重启后侧栏要还能看见，不能只活在内存里。
#[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
struct InflightFile {
    #[serde(default)]
    sessions: Vec<InflightRow>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct InflightRow {
    id: String,
    /// 进入「回复中」的时刻。`replying == false` 时忽略，只恢复文件等待。
    #[serde(default)]
    since: i64,
    #[serde(default)]
    replying: bool,
    #[serde(
        default,
        rename = "composerId",
        skip_serializing_if = "Option::is_none"
    )]
    composer_id: Option<String>,
    #[serde(
        default,
        rename = "modelWaitAt",
        skip_serializing_if = "Option::is_none"
    )]
    model_wait_at: Option<i64>,
}

impl WaitState {
    /// 把还在回复的会话写到 `replying.json`，把队列里的等待写到旁边的 `waits.json`。
    /// 单测不调，内存状态照旧。
    pub fn enable_replying_persist(&self, path: std::path::PathBuf) {
        let waits = path.with_file_name("waits.json");
        *self.persist_path.lock().expect("persist path") = Some(path);
        *self.waits_path.lock().expect("waits path") = Some(waits);
    }

    /// 这次启动该不该把清单填回队列。
    ///
    /// 路径还没接上时返回 false，也不占名额，稍后接上还能再来。
    /// 已经填过一次就返回 false：桥接开听之后再填，会把没通道的旧等待排到活等待后面。
    pub(crate) fn begin_boot_restore(&self) -> bool {
        if self.waits_path.lock().expect("waits path").is_none() {
            return false;
        }
        !self.boot_restored.swap(true, Ordering::SeqCst)
    }

    /// 启动时把关机前的「回复中」填回来。会话已经删掉、或超过 30 分钟天花板的不要。
    ///
    /// 文件等待只恢复还在 90 秒重连窗口里的。过期的再亮起来，会把离线会话钉在回复中。
    /// 返回真正填回去的条数。
    pub fn restore_replying_file(&self, live_ids: &HashSet<String>) -> usize {
        let path = self.persist_path.lock().expect("persist path").clone();
        let Some(path) = path else {
            return 0;
        };
        let file: InflightFile = crate::store::read_json_or_default(&path);
        let now = now_ms();
        let mut restored = 0usize;
        {
            let mut inner = self.inner.lock().expect("wait lock poisoned");
            for row in file.sessions {
                if row.id.is_empty() || !live_ids.contains(&row.id) {
                    continue;
                }
                // Grok Bot 的「回复中」以 CDP 是否还在工作为准，不靠这份文件钉住。
                if crate::platforms::is_grok_bot_id(&row.id) {
                    continue;
                }
                let mut kept = false;
                let meta = inner
                    .session_meta
                    .entry(row.id.clone())
                    .or_insert_with(|| SessionMeta::new(now));
                if row.replying
                    && row.since > 0
                    && now < row.since.saturating_add(REPLYING_MAX_MS)
                    && meta.replying.is_none()
                {
                    let composer_id = row.composer_id.as_deref().and_then(|id| {
                        crate::cursor_identity::looks_like_composer_id(id).then(|| id.to_string())
                    });
                    meta.replying = Some(Replying {
                        since: row.since,
                        composer_id,
                        stopped_at: None,
                        confirmed_running_at: None,
                    });
                    kept = true;
                }
                if let Some(at) = row.model_wait_at {
                    if !meta.model_wait_open && now.saturating_sub(at) < GROK_PARK_MS {
                        meta.model_wait_open = true;
                        meta.model_wait_at = Some(at);
                        kept = true;
                    }
                }
                if kept {
                    restored += 1;
                    eprintln!("[wait] restore replying session={}", row.id);
                }
            }
        }
        self.persist_inflight();
        restored
    }

    /// `waits.json` 已经在。存在就以它为准，不要再按 Grok 文件末尾补等待。
    ///
    /// 文件末尾的 `wait_for_user_input` 在回复、停止、取消之后还会留着。
    /// 有这份清单时，没写进去的会话就是关机前已经不在等了。
    pub fn waiting_file_exists(&self) -> bool {
        let path = self.waits_path.lock().expect("waits path").clone();
        let Some(path) = path else {
            return false;
        };
        if !path.is_file() {
            return false;
        }
        // 解析失败不能当成「清单在、里面是空的」。那样会跳过文件末尾的等待，
        // 重启后又变成回复中。空清单 `{"waits":[]}` 仍然算在。
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return false;
        };
        serde_json::from_str::<WaitingFile>(&raw).is_ok()
    }

    /// 启动时把关机前的「等待回复」挂回去。没有桥通道，先标成挂起，侧栏仍是等待回复。
    ///
    /// 桥接重连后按同一句正文接上。会话已经删掉的不要。同一条 `requestId` 不插第二次。
    /// 桥接已经用同一句挂上活通道的，不再补一条没通道的副本，避免 Cursor 先答到挂起的那条。
    /// 同一会话里的其他句子仍按入队顺序补在后面。
    /// 硬上限从这次启动重新算：Linger 关着的时候不把 120 分钟用完。
    /// 同一批的 `enqueued_at` 各错开 1 毫秒，下次启动才不会被 `requestId` 排乱。
    pub fn restore_waiting_file(&self, live_ids: &HashSet<String>) -> usize {
        let path = self.waits_path.lock().expect("waits path").clone();
        let Some(path) = path else {
            return 0;
        };
        let file = read_waiting_file(&path);
        // 读进内存之后才允许空队列落盘。再早一步，恢复回复中会把这份清单盖成空的。
        self.waits_loaded.store(true, Ordering::SeqCst);
        let now = now_ms();
        let mut rows = file.waits;
        rows.sort_by(|left, right| {
            left.enqueued_at
                .cmp(&right.enqueued_at)
                .then(left.request_id.cmp(&right.request_id))
        });
        let mut restored = 0usize;
        {
            let mut inner = self.inner.lock().expect("wait lock poisoned");
            for row in rows {
                let text = if row.message.trim().is_empty() {
                    row.prompt.trim()
                } else {
                    row.message.trim()
                };
                if row.session_id.is_empty() || text.is_empty() || !live_ids.contains(&row.session_id)
                {
                    continue;
                }
                let probe = if row.message.is_empty() {
                    row.prompt.clone()
                } else {
                    row.message.clone()
                };
                if inner
                    .queue
                    .iter()
                    .any(|entry| entry.request_id == row.request_id)
                {
                    continue;
                }
                if inner.queue.iter().any(|entry| {
                    entry.session_id == row.session_id
                        && entry.reply_tx.is_some()
                        && entry.probe_text() == probe
                }) {
                    continue;
                }
                let enqueued_at = now.saturating_add(restored as i64);
                eprintln!("[wait] restore waiting session={}", row.session_id);
                inner
                    .queue
                    .push_back(parked_wait_from_saved(row, now, enqueued_at));
                restored += 1;
            }
        }
        if restored > 0 {
            self.persist_waits();
        }
        restored
    }

    /// 文件末尾还停在 `wait_for_user_input` 上，磁盘上又没有这条等待。
    /// 补一条挂起的等待，重启后侧栏保持「等待回复」，不要改去回复中。
    pub fn restore_parked_wait(&self, session_id: &str, message: &str, grok: bool) -> bool {
        let message = message.trim();
        if session_id.is_empty() || message.is_empty() {
            return false;
        }
        let now = now_ms();
        {
            let mut inner = self.inner.lock().expect("wait lock poisoned");
            if inner
                .queue
                .iter()
                .any(|entry| entry.session_id == session_id)
            {
                return false;
            }
            inner.queue.push_back(WaitEntry {
                execution_report: None,
            decision: None,
                request_id: format!("restored-{session_id}"),
                session_id: session_id.to_string(),
                composer_id: None,
                message: message.to_string(),
                prompt: message.to_string(),
                title: None,
                followups: Vec::new(),
                images: Vec::new(),
                enqueued_at: now,
                read_since: now,
                deadline_ms: 0,
                progress_total_ms: 0,
                window_started_at: now,
                renew_count: 0,
                source_client_id: None,
                cursor_tool_call_id: None,
                workspace: None,
                reply_tx: None,
                wire_request_id: None,
                grok,
                latest: grok,
                parked_at: Some(now),
            });
        }
        eprintln!("[wait] restore waiting from file session={session_id}");
        self.persist_waits();
        true
    }

    /// 文件显示模型已经往下做了。摘掉重启时挂回去、还没接上通道的等待。
    /// 通道已经接上的留着，用户的回复还要投给它。
    pub fn drop_parked_waits(&self, session_id: &str) -> bool {
        if session_id.is_empty() {
            return false;
        }
        let removed = {
            let mut inner = self.inner.lock().expect("wait lock poisoned");
            let before = inner.queue.len();
            inner.queue.retain(|entry| {
                !(entry.session_id == session_id
                    && entry.parked_at.is_some()
                    && entry.reply_tx.is_none())
            });
            before != inner.queue.len()
        };
        if removed {
            eprintln!("[wait] drop parked wait session={session_id} reason=file-moved-on");
            self.persist_waits();
        }
        removed
    }

    /// 侧栏还标着回复中、或文件等待还在重连窗口里的会话。
    pub fn inflight_session_ids(&self) -> Vec<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        let now = now_ms();
        let mut ids: Vec<String> = inner
            .session_meta
            .iter()
            .filter(|(_, meta)| meta.replying.is_some() || meta.model_wait_pending(now))
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// 文件对账发现这一轮已经结束。不记停止冷却，后面的新写入还能再点亮。
    pub fn end_replying_quietly(&self, session_id: &str) -> bool {
        self.end_replying_with(session_id, None)
    }

    fn persist_inflight(&self) {
        // 只亮着等待、没有回复中时，下面会提前返回。等待文件仍要写。
        self.persist_waits();
        let path = self.persist_path.lock().expect("persist path").clone();
        let Some(path) = path else {
            return;
        };
        let mut last = self.persist_sig.lock().expect("persist sig");
        let file = {
            let inner = self.inner.lock().expect("wait lock poisoned");
            inflight_file_from(&inner)
        };
        let sig = serde_json::to_string(&file).unwrap_or_default();
        if *last == sig {
            return;
        }
        if file.sessions.is_empty() && !path.exists() {
            *last = sig;
            return;
        }
        if let Err(err) = crate::store::write_json_atomic(&path, &file) {
            eprintln!("[wait] persist replying: {err}");
            last.clear();
        } else {
            *last = sig;
        }
    }

    fn persist_waits(&self) {
        let path = self.waits_path.lock().expect("waits path").clone();
        let Some(path) = path else {
            return;
        };
        // Serialize snapshot collection and commit. Reconnecting clients can
        // enqueue together and otherwise race on the same temporary file.
        let mut last = self.waits_sig.lock().expect("waits sig");
        let file = {
            let inner = self.inner.lock().expect("wait lock poisoned");
            waiting_file_from(&inner)
        };
        let sig = serde_json::to_string(&file).unwrap_or_default();
        if *last == sig {
            return;
        }
        if file.waits.is_empty() && !path.exists() {
            *last = sig;
            return;
        }
        // 恢复回复中也会落盘。清单还没读进内存时，空队列不能把 waits.json 盖掉。
        if file.waits.is_empty()
            && self.boot_restored.load(Ordering::SeqCst)
            && !self.waits_loaded.load(Ordering::SeqCst)
        {
            return;
        }
        if let Err(err) = crate::store::write_json_atomic(&path, &file) {
            eprintln!("[wait] persist waiting: {err}");
            last.clear();
        } else {
            *last = sig;
        }
    }
}

fn inflight_file_from(inner: &WaitInner) -> InflightFile {
    let mut sessions = Vec::new();
    for (id, meta) in &inner.session_meta {
        if crate::platforms::is_grok_bot_id(id) {
            continue;
        }
        let replying = meta.replying.as_ref();
        let model_wait_at = meta.model_wait_at.filter(|_| meta.model_wait_open);
        if replying.is_none() && model_wait_at.is_none() {
            continue;
        }
        sessions.push(InflightRow {
            id: id.clone(),
            since: replying.map(|row| row.since).unwrap_or(0),
            replying: replying.is_some(),
            composer_id: replying.and_then(|row| row.composer_id.clone()),
            model_wait_at,
        });
    }
    sessions.sort_by(|left, right| left.id.cmp(&right.id));
    InflightFile { sessions }
}

/// 关机前还在「等待回复」的队列。重启后侧栏要还是等待，不能改成回复中再跑一轮。
#[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
struct WaitingFile {
    #[serde(default)]
    waits: Vec<PersistedWait>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
struct PersistedWait {
    #[serde(default)]
    decision: Option<Value>,
    #[serde(default)]
    execution_report: Option<Value>,
    #[serde(rename = "sessionId")]
    session_id: String,
    #[serde(rename = "requestId")]
    request_id: String,
    message: String,
    #[serde(default)]
    prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    followups: Vec<String>,
    #[serde(default, rename = "composerId", skip_serializing_if = "Option::is_none")]
    composer_id: Option<String>,
    #[serde(default)]
    grok: bool,
    /// 旧文件没有这个字段。Grok 行仍靠 `grok` 顶替，不能把缺省 false 当成 Cursor。
    #[serde(default)]
    latest: bool,
    #[serde(default, rename = "enqueuedAt")]
    enqueued_at: i64,
    #[serde(default, rename = "readSince")]
    read_since: i64,
    #[serde(default, rename = "deadlineMs")]
    deadline_ms: i64,
    #[serde(default, rename = "progressTotalMs")]
    progress_total_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
}

fn parked_wait_from_saved(row: PersistedWait, now: i64, enqueued_at: i64) -> WaitEntry {
    // 旧版本可能已经多次重置 enqueuedAt。原 MCP requestId 仍带着这轮最初的时间，
    // 可还原旧手机 seenTurns 认识的轮次，避免升级后仍须把所有会话重读一遍。
    let minted_at = row.request_id.strip_prefix("mcp-wait-")
        .and_then(|tail| tail.split_once('-'))
        .filter(|(_, suffix)| !suffix.is_empty())
        .and_then(|(stamp, _)| stamp.parse::<i64>().ok())
        .filter(|stamp| *stamp >= 1_000_000_000_000 && *stamp <= now
            && (row.enqueued_at <= 0 || *stamp <= row.enqueued_at));
    let read_since = if row.read_since > 0 {
        row.read_since
    } else {
        minted_at.unwrap_or(if row.enqueued_at > 0 { row.enqueued_at } else { now })
    };
    let prompt = if row.prompt.is_empty() {
        row.message.clone()
    } else {
        row.prompt
    };
    WaitEntry {
        request_id: row.request_id,
        session_id: row.session_id,
        composer_id: row.composer_id,
        message: row.message,
        prompt,
        title: row.title,
        execution_report: row.execution_report,
        decision: row.decision.map(|raw|{let mut c=decision::card(&raw).unwrap_or_else(|_|json!({"bubbleId":format!("mcp-decision:{}",decision::nonce().unwrap_or_default()),"kind":"ask_question","title":"决策协议已变更，请在原客户端重新发起","allowAccept":false,"allowReject":false,"questions":[]}));c["_input"]=raw;c}),
        followups: row.followups,
        images: Vec::new(),
        // 硬上限从 `enqueued_at` 起算。沿用关机前的时刻，会让停了超过 120 分钟的
        // 等待一启动就被掐掉，模型还堵在原来的工具里。软窗口和重连窗口从 `now` 起。
        enqueued_at,
        read_since,
        deadline_ms: row.deadline_ms,
        progress_total_ms: row.progress_total_ms,
        window_started_at: now,
        renew_count: 0,
        source_client_id: None,
        cursor_tool_call_id: None,
        workspace: row.workspace,
        reply_tx: None,
        wire_request_id: None,
        grok: row.grok,
        latest: row.latest || row.grok,
        parked_at: Some(now),
    }
}

/// 读 `waits.json`。解析不了就挪到旁边，不要留在原地：后面的空队列落盘会把它
/// 写成 `{"waits":[]}`，文件末尾还开着的等待就补不回来。
fn read_waiting_file(path: &std::path::Path) -> WaitingFile {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(_) => return WaitingFile::default(),
    };
    match serde_json::from_str::<WaitingFile>(&raw) {
        Ok(file) => file,
        Err(err) => {
            eprintln!(
                "[wait] parse {} failed: {err}; moving aside so an empty queue cannot replace it",
                path.display()
            );
            let backup = path.with_extension("json.corrupt");
            if std::fs::rename(path, &backup).is_err() {
                let _ = std::fs::copy(path, &backup);
                let _ = std::fs::remove_file(path);
            }
            WaitingFile::default()
        }
    }
}

fn waiting_file_from(inner: &WaitInner) -> WaitingFile {
    let mut waits = Vec::new();
    for entry in &inner.queue {
        if entry.session_id.is_empty() || entry.probe_text().trim().is_empty() {
            continue;
        }
        waits.push(PersistedWait {
            session_id: entry.session_id.clone(),
            request_id: entry.request_id.clone(),
            message: entry.message.clone(),
            prompt: entry.prompt.clone(),
            title: entry.title.clone(),
            execution_report: entry.execution_report.clone(),
            decision: entry.decision.as_ref().and_then(|c|c.get("_input")).cloned(),
            followups: entry.followups.clone(),
            composer_id: entry.composer_id.clone(),
            grok: entry.grok,
            latest: entry.latest,
            enqueued_at: entry.enqueued_at,
            read_since: entry.read_since,
            deadline_ms: entry.deadline_ms,
            progress_total_ms: entry.progress_total_ms,
            workspace: entry.workspace.clone(),
        });
    }
    waits.sort_by(|left, right| {
        left.session_id
            .cmp(&right.session_id)
            .then(left.request_id.cmp(&right.request_id))
    });
    WaitingFile { waits }
}

/// 等待落到临时号时，把「刚结束的那一轮」还挂着的 UUID `replying` 摘掉。
///
/// 本条 session 已在调用方清过。这里只动别人：composerId 对得上的那条，或
/// `pick_replying_composer` 在剩余名单里能唯一确定的那条。两条以上且没有
/// 活动会话破平，不猜。
fn end_stale_replying_after_wait_locked(
    inner: &mut WaitInner,
    landed_session_id: &str,
    composer_id: Option<&str>,
    minted: bool,
) -> Vec<String> {
    let mut ended = Vec::new();
    if let Some(composer_id) = composer_id {
        if composer_id != landed_session_id
            && crate::cursor_identity::looks_like_composer_id(composer_id)
        {
            if let Some(meta) = inner.session_meta.get_mut(composer_id) {
                if meta.replying.take().is_some() {
                    ended.push(composer_id.to_string());
                    inner.pending_resume.remove(composer_id);
                }
            }
        }
    }
    if !minted {
        return ended;
    }
    let remaining: Vec<String> = inner
        .session_meta
        .iter()
        .filter(|(id, meta)| {
            meta.replying.is_some()
                && crate::cursor_identity::looks_like_composer_id(id)
                && *id != landed_session_id
        })
        .map(|(id, _)| id.clone())
        .collect();
    let Some(real) = WaitState::pick_replying_composer(&remaining, None) else {
        return ended;
    };
    if ended.iter().any(|id| id == &real) {
        return ended;
    }
    if let Some(meta) = inner.session_meta.get_mut(&real) {
        if meta.replying.take().is_some() {
            ended.push(real.clone());
            inner.pending_resume.remove(&real);
        }
    }
    ended
}

fn remember_recently_replying_locked(
    inner: &mut WaitInner,
    session_id: &str,
    composer_id: Option<&str>,
    now: i64,
) {
    for id in [composer_id, Some(session_id)].into_iter().flatten() {
        if crate::cursor_identity::looks_like_composer_id(id) {
            inner.recently_replying.insert(id.to_string(), now);
        }
    }
    inner.recently_replying.retain(|id, at| {
        crate::cursor_identity::looks_like_composer_id(id)
            && now.saturating_sub(*at) < RECENTLY_REPLYING_MS
    });
}

/// 用户刚把回复交出去，这一轮要标成「回复中」。
///
/// Grok 的会话号是 UUID，和 Cursor composerId 长得一样。写进探针目标的话，
/// 状态轮询会拿它去问 `composer.getStatus`，得到「没在跑」就把刚点亮的回复中收掉。
/// 文件镜像那条路本来就把探针目标留空，这里跟它对齐。
fn replying_composer_after_resolve(entry: &WaitEntry) -> Option<String> {
    if entry.grok
        || entry.latest
        || crate::platforms::is_chatgpt_id(&entry.session_id)
        || crate::platforms::acp_cli::spec_for_id(&entry.session_id).is_some()
        || crate::platforms::is_antigravity_id(&entry.session_id)
    {
        return None;
    }
    entry.composer_id.clone()
}

impl WaitState {
    pub fn next_connection_id() -> String {
        format!(
            "bridge-{}-{}",
            std::process::id(),
            CONNECTION_COUNTER.fetch_add(1, Ordering::Relaxed)
        )
    }

    pub fn set_bridge_port(&self, port: u16) {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        inner.bridge_port = Some(port);
    }

    pub fn set_port_claim(
        &self,
        owned: bool,
        block: Option<BridgePortBlock>,
        port_file: std::path::PathBuf,
    ) {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        inner.port_file = Some(port_file);
        inner.port_block = if owned { None } else { block };
    }

    pub fn port_owned(&self) -> bool {
        self.inner.lock().expect("wait lock poisoned").port_block.is_none()
    }

    pub fn port_block(&self) -> Option<BridgePortBlock> {
        self.inner.lock().expect("wait lock poisoned").port_block.clone()
    }

    pub fn port_file(&self) -> Option<std::path::PathBuf> {
        self.inner.lock().expect("wait lock poisoned").port_file.clone()
    }

    /// 只更新说明。返回 true 表示和上一笔不同，调用方可以推一帧。
    pub fn replace_port_block(&self, block: BridgePortBlock) -> bool {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        if inner.port_block.as_ref() == Some(&block) {
            return false;
        }
        inner.port_block = Some(block);
        true
    }

    /// 由 ticker 每拍从 Settings 刷新。返回值表示策略是否真的变了（变了就值得
    /// 立刻推一帧，因为 snapshot 里的 deadlineMs / progressTotalMs 都随它变）。
    pub fn set_policy(&self, policy: WaitPolicy) -> bool {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let changed = inner.policy != policy;
        inner.policy = policy;
        changed
    }

    /// 推进超时与自动续期。调用方负责按结果决定是否广播状态。
    pub fn tick(&self, now: i64) -> WaitTick {
        let mut outcome = WaitTick::default();
        let mut cancelled = Vec::new();
        let policy;
        let mut inflight_dirty = false;

        {
            let mut inner = self.inner.lock().expect("wait lock poisoned");
            policy = inner.policy;
            let mut renewed_sessions: Vec<String> = Vec::new();
            let mut expired_idx: Vec<(usize, bool)> = Vec::new();

            for (index, entry) in inner.queue.iter_mut().enumerate() {
                // 重连窗口过了还没把通道接回来：不再亮「等待回复」。通道已经没了，
                // 发不出 waitCancel，模型那边靠自己的重连上限收尾。
                if entry
                    .parked_at
                    .is_some_and(|at| now.saturating_sub(at) >= GROK_PARK_MS)
                {
                    expired_idx.push((index, false));
                    continue;
                }
                // 硬上限必须排在续期判定前面，也必须排在「不设超时就 continue」前面：
                // 那两条路各自都能让一条被放弃的等待永远留在队列里。
                if entry
                    .hard_expires_at(&policy)
                    .is_some_and(|deadline| now >= deadline)
                {
                    expired_idx.push((index, true));
                    continue;
                }
                let Some(expires_at) = entry.expires_at(&policy) else {
                    continue; // 不设超时的等待既不会过期也不需要续期
                };
                let window = entry.window_ms(&policy);
                // renew_before 若配得比窗口还长，就会每拍都触发续期把计数刷爆，
                // 夹到窗口一半。
                let renew_before = policy.renew_before_ms.min(window / 2);
                let near_expiry = expires_at - now <= renew_before;
                let force_due = policy.force_renew_ms > 0
                    && now - entry.window_started_at >= policy.force_renew_ms;

                if policy.auto_renew && (near_expiry || force_due) {
                    entry.window_started_at = now;
                    entry.renew_count += 1;
                    renewed_sessions.push(entry.session_id.clone());
                    outcome.renewed.push((
                        entry.session_id.clone(),
                        entry.request_id.clone(),
                        entry.renew_count,
                    ));
                    continue;
                }
                if now >= expires_at {
                    expired_idx.push((index, false));
                }
            }

            for session_id in renewed_sessions {
                if let Some(meta) = inner.session_meta.get_mut(&session_id) {
                    meta.renew_count += 1;
                }
            }
            // 从后往前删，前面的下标才不会被移动。
            for (index, hard_capped) in expired_idx.into_iter().rev() {
                if let Some(entry) = inner.queue.remove(index) {
                    outcome
                        .expired
                        .push((entry.session_id.clone(), entry.request_id.clone()));
                    cancelled.push((entry, hard_capped));
                }
            }
            let stale: Vec<(String, String)> = inner
                .detached_reply
                .iter()
                .filter(|(_, held)| now.saturating_sub(held.held_at) >= GROK_PARK_MS)
                .map(|(session_id, held)| (session_id.clone(), held.request_id.clone()))
                .collect();
            for (session_id, request_id) in stale {
                inner.detached_reply.remove(&session_id);
                if let Some(meta) = inner.session_meta.get_mut(&session_id) {
                    meta.replying = None;
                }
                outcome
                    .expired
                    .push((session_id.clone(), request_id.clone()));
                eprintln!(
                    "[wait] drop held reply req={request_id} session={session_id} reason=reconnect"
                );
                inflight_dirty = true;
            }
            // 重启后文件末尾还开着等待，但 MCP 没再把这条送进队列。跟挂起等待同一个
            // 重连窗口：过了就不再画「回复中」，下一句可以开新一轮。
            let stale_model: Vec<String> = inner
                .session_meta
                .iter()
                .filter(|(_, meta)| {
                    meta.model_wait_open
                        && meta
                            .model_wait_at
                            .is_some_and(|at| now.saturating_sub(at) >= GROK_PARK_MS)
                })
                .map(|(id, _)| id.clone())
                .collect();
            for session_id in stale_model {
                if let Some(meta) = inner.session_meta.get_mut(&session_id) {
                    meta.model_wait_open = false;
                    meta.model_wait_at = None;
                }
                outcome.released.push(session_id.clone());
                eprintln!("[wait] model wait expired session={session_id} reason=reconnect");
                inflight_dirty = true;
            }
        }

        let expired_waits = !cancelled.is_empty();
        for (entry, hard_capped) in cancelled {
            // 收束原因要写进日志：`maxLifetime` 意味着这条等待是被 Cursor 放弃的，
            // 与「用户真的没在规定时间内回话」是两码事，排障时得分得开。
            eprintln!(
                "[wait] expire req={} session={} reason={}",
                entry.request_id,
                entry.session_id,
                if entry.parked_at.is_some() {
                    "reconnect"
                } else if hard_capped {
                    "maxLifetime"
                } else {
                    "timeout"
                }
            );
            // 这句话会原样出现在模型收到的 isError 里。到期不是「工具坏了」，模型若把它当
            // 失败重试，就会把同一条回答再发一遍（正是用户反感的那一幕）；所以要把
            // 「接下来别再调」说满。
            let reason = if hard_capped {
                format!(
                    "linger: this wait was closed after {} min without a user reply (Settings: wait hard cap). \
                     Do not call wait_for_user_input again in this turn; the user will start a new turn when they come back.",
                    policy.max_lifetime_ms / 60_000
                )
            } else {
                format!(
                    "linger: this wait timed out after {} min without a user reply (Settings: agent timeout, auto-renew off). \
                     Do not call wait_for_user_input again in this turn; the user will start a new turn when they come back.",
                    entry.window_ms(&policy) / 60_000
                )
            };
            let wire_id = entry.wire_id();
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(BridgeReply::Cancel {
                    request_id: wire_id,
                    session_id: entry.session_id,
                    silent: false,
                    reason: Some(reason),
                });
            }
        }
        for (session_id, request_id, count) in &outcome.renewed {
            eprintln!("[wait] renew req={request_id} session={session_id} count={count}");
        }
        if inflight_dirty {
            self.persist_inflight();
        } else if expired_waits {
            self.persist_waits();
        }

        outcome
    }

    pub fn register_connection(&self, id: String, cwd: Option<String>, pid: Option<i64>) {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        if inner.bridge_cwd.is_none() {
            inner.bridge_cwd = cwd.clone();
        }
        inner.connections.insert(
            id,
            BridgeConnection {
                cwd,
                pid,
                workspace: None,
                grok: false,
                owned: false,
                reply_receipts: false,
                autonomy_protocol: 0,
                decision_protocol: 0,
                sessions: HashSet::new(),
            },
        );
    }

    /// `bridge_cwd` 只在还什么都不知道时由 hello 填一次，**不做后来者覆盖**。
    ///
    /// 每个 Cursor 窗口都有自己的 MCP server 进程，而且进程一起来就挂保活连接。若这里
    /// 后来者覆盖，桌面显示的「当前工作区」就会随最近一次（重）连在几个窗口之间乱跳，
    /// 跟用户正在哪个窗口说话毫无关系。真正的判据是「谁刚发来等待」——见 `enqueue`。
    pub fn update_connection(
        &self,
        id: &str,
        cwd: Option<String>,
        pid: Option<i64>,
        workspace: Option<String>,
    ) {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        if inner.bridge_cwd.is_none() {
            inner.bridge_cwd = cwd.clone();
        }
        if let Some(conn) = inner.connections.get_mut(id) {
            if cwd.is_some() {
                conn.cwd = cwd;
            }
            if pid.is_some() {
                conn.pid = pid;
            }
            if workspace.is_some() {
                conn.workspace = workspace;
            }
        }
    }
    pub fn set_decision_protocol(&self,id:&str,version:u32){if let Some(c)=self.inner.lock().unwrap().connections.get_mut(id){c.decision_protocol=if version==1{1}else{0};}}

    /// 这条连接所属的工作区。会话就是靠它盖章的。
    pub fn connection_workspace(&self, id: &str) -> Option<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner.connections.get(id)?.workspace.clone()
    }

    /// hello 里的 cwd，含 Grok 的 `processCwd`。分组不直接信它，调用方自己验。
    pub fn connection_cwd(&self, id: &str) -> Option<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner.connections.get(id)?.cwd.clone()
    }

    /// 该会话队首那条等待属于哪个工作区。
    ///
    /// resolve 之前拿它跟会话已盖的章对一下。返回的是**入队时服务端定下的那个值**，
    /// 与落盘盖章用的是同一个——判据同源是这条断言不误伤的前提：权威归属按对话反查，
    /// 而连接上的 cwd 是进程级的，若这里仍从连接取，权威盖章一落地每条回复都会被判成
    /// 跨项目投递。两者都不是 agent 能伪造的字段。
    pub fn front_workspace(&self, session_id: &str) -> Option<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .queue
            .iter()
            .find(|entry| entry.session_id == session_id)?
            .workspace
            .clone()
    }

    pub fn unregister_connection(&self, id: &str) -> usize {
        self.disconnect_client(id).removed_waits
    }

    /// 连接断开。队列里属于它的等待当场摘掉，并交出它服务过的会话，
    /// 调用方再决定进程是不是已经退出、要不要把侧栏打成离线。
    pub fn disconnect_client(&self, id: &str) -> ClientGone {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let conn = inner.connections.remove(id);
        let (pid, grok, mut sessions) = match conn {
            Some(conn) => (conn.pid, conn.grok, conn.sessions),
            None => (None, false, HashSet::new()),
        };
        let before = inner.queue.len();
        inner.queue.retain(|entry| {
            if entry.source_client_id.as_deref() == Some(id) {
                sessions.insert(entry.session_id.clone());
                false
            } else {
                true
            }
        });
        let removed = before - inner.queue.len();
        drop(inner);
        if removed > 0 {
            self.persist_waits();
        }
        ClientGone {
            removed_waits: removed,
            pid,
            grok,
            sessions: sessions.into_iter().collect(),
        }
    }

    /// hello 时记在连接上的进程号，以及这条连接有没有投过 Grok 等待。
    pub fn connection_grok_pid(&self, id: &str) -> (bool, Option<i64>) {
        let inner = self.inner.lock().expect("wait lock poisoned");
        match inner.connections.get(id) {
            Some(conn) => (conn.grok, conn.pid),
            None => (false, None),
        }
    }

    /// 进程还在时，断线只摘通道、队列留着。Grok 和 Claude / ChatGPT 都算。
    pub fn connection_should_park(&self, id: &str) -> bool {
        let inner = self.inner.lock().expect("wait lock poisoned");
        match inner.connections.get(id) {
            Some(conn) => conn.grok || conn.owned,
            None => false,
        }
    }

    /// Grok 进程还活着，只是 TCP 断了。等待留在队列里，侧栏继续「等待回复」。
    /// 回复通道先摘掉，同一句再送来时由 `adopt_renewal` 接上。
    pub fn park_client(&self, id: &str) -> ClientGone {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let conn = inner.connections.remove(id);
        let (pid, grok, mut sessions) = match conn {
            Some(conn) => (conn.pid, conn.grok, conn.sessions),
            None => (None, false, HashSet::new()),
        };
        let now = now_ms();
        let mut removed = Vec::new();
        let mut kept = VecDeque::with_capacity(inner.queue.len());
        while let Some(mut entry) = inner.queue.pop_front() {
            if entry.source_client_id.as_deref() != Some(id) {
                kept.push_back(entry);
                continue;
            }
            sessions.insert(entry.session_id.clone());
            if entry_uses_latest(&entry) {
                entry.source_client_id = None;
                entry.reply_tx = None;
                entry.parked_at = Some(now);
                kept.push_back(entry);
            } else {
                removed.push(entry);
            }
        }
        inner.queue = kept;
        let parked = sessions.len();
        let dropped = removed.len();
        drop(inner);
        if dropped > 0 {
            self.persist_waits();
        }
        eprintln!(
            "[wait] park client={id} sessions={parked} dropped={dropped}"
        );
        ClientGone {
            removed_waits: dropped,
            pid,
            grok,
            sessions: sessions.into_iter().collect(),
        }
    }

    /// 入队一条归属未知的等待。
    ///
    /// 测试专用：生产路径一律走 `enqueue_in_workspace`，让「这条等待属于哪个工作区」
    /// 在调用点上写明白，免得哪天有人在真链路上少传一个参数就把归属悄悄丢了。
    #[cfg(test)]
    pub fn enqueue(
        &self,
        request: WaitRequest,
        source_client_id: Option<String>,
        reply_tx: Option<mpsc::Sender<BridgeReply>>,
    ) -> Value {
        self.enqueue_in_workspace(request, source_client_id, reply_tx, None)
    }

    /// 入队并记下服务端解析出的工作区归属（`WorkspaceClaim` 的取值）。
    ///
    /// 归属存在等待条目上而不是每次现从连接取：resolve 时的跨项目断言必须与落盘盖章
    /// 比同一个值，否则权威归属（按对话反查）一落地，就会被连接上的进程级 cwd 判成
    /// 跨项目投递，把真实回复全拒掉。
    pub fn enqueue_in_workspace(
        &self,
        request: WaitRequest,
        source_client_id: Option<String>,
        reply_tx: Option<mpsc::Sender<BridgeReply>>,
        workspace: Option<String>,
    ) -> Value {
        if let Some(raw)=&request.decision {
            if let Err(error)=decision::card(raw){
                if let Some(tx)=reply_tx {let _=tx.send(BridgeReply::Cancel{request_id:request.request_id,session_id:request.session_id,silent:false,reason:Some(error)});}
                return Value::Null;
            }
            decision::observe(self.clone());
        }
        let grok_client = request_is_grok(&request);
        let latest_client = request_uses_latest_wait(&request);
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        // 与 `abort_session_waits` 同一把锁：点停止和这条入队不会交错。
        // 返回 null 是「没入队」的信号，成功路径的快照永远是对象。
        if inner
            .session_meta
            .get(&request.session_id)
            .is_some_and(|meta| meta.block_new_waits)
        {
            let request_id = request.request_id.clone();
            let session_id = request.session_id.clone();
            drop(inner);
            refuse_wait_after_explicit_stop(&request_id, &session_id, reply_tx);
            return Value::Null;
        }
        if let Some(raw)=&request.decision {
            if let Some(result)=inner.decision_results.get(&decision::reply_key(&request.session_id,workspace.as_deref(),raw)).cloned(){
                if let Some(tx)=reply_tx{let text=result.to_string();let _=tx.send(BridgeReply::Frame(json!({"type":"resolve","payload":{"requestId":request.request_id,"sessionId":request.session_id,"text":text,"images":[],"decisionResponse":result}})));}
                return Value::Null;
            }
        }
        let entry = WaitEntry::from_request(request, source_client_id, reply_tx, workspace);
        // A source may revise an existing question. The prior version's callback
        // must never remain actionable alongside the replacement.
        let mut decision_retired=Vec::new();
        if let Some(card)=&entry.decision {
            let matching=inner.queue.iter().find(|e|e.session_id==entry.session_id&&e.workspace==entry.workspace&&e.decision.as_ref().is_some_and(|old|old["decisionId"]==card["decisionId"]&&old["ownerId"]==card["ownerId"]));
            if matching.is_some_and(|e|{let old=e.decision.as_ref().unwrap();old["revision"].as_u64().unwrap_or(1)>card["revision"].as_u64().unwrap_or(1)||(old["revision"]==card["revision"]&&old["_input"]!=card["_input"])}){
                drop(inner);if let Some(tx)=entry.reply_tx {let _=tx.send(BridgeReply::Cancel{request_id:entry.request_id,session_id:entry.session_id,silent:false,reason:Some("决策版本已失效或发生冲突".into())});}return Value::Null;
            }
            let mut i=0;while i<inner.queue.len(){if inner.queue[i].session_id==entry.session_id&&inner.queue[i].workspace==entry.workspace&&inner.queue[i].decision.as_ref().is_some_and(|old|old["decisionId"]==card["decisionId"]&&old["ownerId"]==card["ownerId"]){decision_retired.push(inner.queue.remove(i).unwrap());}else{i+=1;}}
        }
        let request_id = entry.request_id.clone();
        let session_id = entry.session_id.clone();
        let enqueued_at = entry.enqueued_at;
        // 「当前工作区」= 刚刚发来等待的那个窗口的工作区。多窗口时这是唯一说得通的判据：
        // 用户正在回的就是这条等待，桌面的工作区显示与规则状态都该跟着它走。
        if let Some(cwd) = entry
            .source_client_id
            .as_deref()
            .and_then(|id| inner.connections.get(id))
            .and_then(|conn| conn.cwd.clone())
        {
            inner.bridge_cwd = Some(cwd);
        }
        // 新等待到达 = agent 那一轮干完了，回到「等用户」。这条是「回复中」最主要的
        // 出口，正常路径根本走不到 `sweep_replying` 的那几条超时线。
        //
        // 等待若落在临时号上，原 UUID 的 `replying` 不会被上面这一行碰到——侧栏会
        // 一边弹出「完成」、一边还在原组画镜像思考。minted 时再摘「刚结束的那一轮」
        // 对应 UUID：恰好一条就摘；两条以上不猜（与回贴同一套 pick）。
        if let Some(client_id) = entry.source_client_id.as_deref() {
            if let Some(conn) = inner.connections.get_mut(client_id) {
                conn.sessions.insert(session_id.clone());
                if grok_client {
                    conn.grok = true;
                } else if latest_client {
                    conn.owned = true;
                }
            }
        }
        let composer_id = entry.composer_id.clone();
        let minted = crate::cursor_identity::looks_minted(&session_id);
        let supersede = entry_uses_latest(&entry);
        {
            let meta = inner
                .session_meta
                .entry(session_id.clone())
                .or_insert_with(|| SessionMeta::new(enqueued_at));
            meta.replying = None;
            // 等待已经挂上，之后的发送进这条等待，不再因为工具还开着而改去排队。
            meta.model_wait_open = false;
            meta.model_wait_at = None;
        }
        let stale = end_stale_replying_after_wait_locked(
            &mut inner,
            &session_id,
            composer_id.as_deref(),
            minted,
        );
        // 先摘再入队：被顶掉的旧调用要在锁外回结果，不能跟新条目挤在同一条队列里。
        let retired = if supersede {
            drain_grok_waits(&mut inner.queue, &session_id)
        } else {
            Vec::new()
        };
        // 新的一轮已经进来：重连前暂存的那句不再投给这条新等待。
        inner.detached_reply.remove(&session_id);
        inner.queue.push_back(entry);
        eprintln!("[wait] enqueue req={request_id} session={session_id}");
        for stale_id in stale {
            eprintln!("[wait] replying end session={stale_id} (wait-landed on {session_id})");
        }
        let policy = inner.policy;
        let index = inner.queue.len() - 1;
        let snapshot = inner
            .queue
            .back()
            .expect("just pushed")
            .snapshot(index, &policy);
        drop(inner);
        self.persist_inflight();
        for old in retired {
            reply_superseded(old);
        }
        for old in decision_retired {let request_id=old.wire_id();if let Some(tx)=old.reply_tx {let _=tx.send(BridgeReply::Cancel{request_id,session_id:old.session_id,silent:true,reason:Some("决策已由新版本替代".into())});}}
        snapshot
    }

    pub fn resolve_front(
        &self,
        session_id: &str,
        text: String,
        images: Vec<Value>,
    ) -> Option<String> {
        self.resolve_front_for_request(session_id, None, text, images)
    }

    pub(crate) fn resolve_front_for_request(
        &self, session_id: &str, expected: Option<&ReplyTarget>, text: String, images: Vec<Value>,
    ) -> Option<String> {
        if self.has_structured_decision(session_id) { return None; }
        let (entry, retired) = self.take_resolve_target(session_id, expected.map(ReplyExpectation::Live)).ok().flatten()?;
        let request_id = entry.request_id.clone();
        // 通道正在重连。先把用户的话留住，桥接把同一句再送来时投出去。
        // 侧栏这时是「回复中」：话已经发出，只是还没交到模型手里。
        if entry_uses_latest(&entry) && entry.reply_tx.is_none() {
            let session_id = entry.session_id.clone();
            let wait_text = entry.probe_text().to_string();
            {
                let now = now_ms();
                let mut inner = self.inner.lock().expect("wait lock poisoned");
                inner.detached_reply.insert(
                    session_id.clone(),
                    DetachedReply {
                        request_id: request_id.clone(),
                        wait_text,
                        user_text: text,
                        images,
                        held_at: now,
                    },
                );
                inner
                    .session_meta
                    .entry(session_id)
                    .or_insert_with(|| SessionMeta::new(now))
                    .replying = Some(Replying {
                    since: now,
                    composer_id: replying_composer_after_resolve(&entry),
                    stopped_at: None,
                    confirmed_running_at: None,
                });
            }
            for old in retired {
                reply_superseded(old);
            }
            eprintln!("[wait] hold reply req={request_id} until the client reconnects");
            self.persist_inflight();
            return Some(request_id);
        }
        // 摘掉等待之后队列里就没有这个会话了，不补一个 `replying` 的话侧栏立刻掉成
        // 「离线」——而对面其实刚拿到回复正要开工。这正是本轮要修的那件事。
        //
        // 只有 `resolve` 走这条：`cancel` 是等待被撤掉，没有人在干活。
        {
            let now = now_ms();
            let mut inner = self.inner.lock().expect("wait lock poisoned");
            inner
                .session_meta
                .entry(entry.session_id.clone())
                .or_insert_with(|| SessionMeta::new(now))
                .replying = Some(Replying {
                since: now,
                composer_id: replying_composer_after_resolve(&entry),
                stopped_at: None,
                confirmed_running_at: None,
            });
        }
        let wire_id = entry.wire_id();
        let rejected = if let Some(tx) = entry.reply_tx {
            tx.send(BridgeReply::Resolve {
                request_id: wire_id,
                session_id: entry.session_id.clone(),
                text,
                images,
            }).is_err()
        } else { false };
        // 同一会话里还挂着更早的 Grok 等待（入队顶替没赶上）：回复只给最新一条。
        for old in retired {
            reply_superseded(old);
        }
        if rejected {
            self.end_replying(&entry.session_id);
            self.persist_inflight();
            eprintln!("[wait] resolve rejected req={request_id} session={} reason=closed-channel", entry.session_id);
            return None;
        }
        eprintln!(
            "[wait] resolve req={} session={}",
            entry.request_id, entry.session_id
        );
        self.persist_inflight();
        Some(request_id)
    }

    /// Cursor 仍答队列里的第一条。Grok 答最新一条，更早的几条当成被顶替。
    fn resolve_target(queue: &VecDeque<WaitEntry>, session: &str) -> Option<usize> {
        let entries = queue.iter().enumerate().filter(|(_, entry)| entry.session_id == session);
        if entries.clone().any(|(_, entry)| entry.decision.is_some()) { return None; }
        entries.clone().rev().find(|(_, entry)| entry_uses_latest(entry))
            .or_else(|| entries.into_iter().next()).map(|(index, _)| index)
    }

    pub(crate) fn front_reply_target(&self, session: &str) -> Option<ReplyTarget> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        let entry = &inner.queue[Self::resolve_target(&inner.queue, session)?];
        if entry.parked_at.is_some() || entry.reply_tx.is_none() { return None; }
        let confirms = entry.source_client_id.as_ref().and_then(|id| inner.connections.get(id))
            .is_some_and(|connection| connection.reply_receipts);
        Some(ReplyTarget {
            request_id: entry.request_id.clone(),
            confirms,
            workspace: entry.workspace.clone(),
            client: entry.source_client_id.clone(),
        })
    }

    fn take_resolve_target(&self, session_id: &str, expected: Option<ReplyExpectation<'_>>) -> Result<Option<(WaitEntry, Vec<WaitEntry>)>, ()> {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let Some(pos) = Self::resolve_target(&inner.queue, session_id) else { return Ok(None); };
        let entry = &inner.queue[pos];
        match expected {
            Some(ReplyExpectation::Request(request)) if !entry.has_request_id(request) => return Err(()),
            Some(ReplyExpectation::Live(target)) if entry.request_id != target.request_id ||
                entry.source_client_id != target.client || entry.workspace != target.workspace ||
                entry.parked_at.is_some() || entry.reply_tx.is_none() => return Ok(None),
            _ => {}
        }
        if !entry_uses_latest(entry) {
            return Ok(Some((inner.queue.remove(pos).expect("position just found"), Vec::new())));
        }
        let mut retired = drain_grok_waits(&mut inner.queue, session_id);
        let target = retired.pop().expect("resolve target was checked");
        Ok(Some((target, retired)))
    }

    /// 撤掉一条等待。
    ///
    /// 会话对不上时**按 requestId 再兜一次**：应用会把没有身份的等待改绑到反查出来的
    /// composerId 上（见 `bridge::adopt_composer_identity`），而桥接后续发来的取消帧里
    /// 仍是它自己那个兜底号。只按会话查就查空了，那条等待再也撤不掉——队列里躺着一条
    /// 幽灵等待，桌面上却看不出任何异常。requestId 由桥接生成、全局唯一，拿它兜是安全的。
    pub fn cancel(&self, session_id: &str, request_id: &str, notify_bridge: bool) -> bool {
        let Some(entry) = self
            .remove_matching(session_id, Some(request_id))
            .or_else(|| self.remove_by_request(request_id))
        else {
            return false;
        };
        self.finish_cancel(entry, notify_bridge, false)
    }

    /// 与 [`cancel`](Self::cancel) 相同，但告诉 MCP **不要**把这次取消回成 isError。
    ///
    /// Cursor 点停止走这条：气泡已经是 error 了，再给模型一份「工具失败」它就会
    /// 接着跑、再挂一条 wait，侧栏刚离线又亮「等待回复」。
    pub fn cancel_silent(&self, session_id: &str, request_id: &str) -> bool {
        let Some(entry) = self
            .remove_matching(session_id, Some(request_id))
            .or_else(|| self.remove_by_request(request_id))
        else {
            return false;
        };
        self.finish_cancel(entry, true, true)
    }

    pub(crate) fn retire_consumed_wait(&self, session_id: &str, request_id: &str) {
        if let Some(entry) = self.remove_matching(session_id, Some(request_id)) {
            self.finish_cancel(entry, false, true);
        }
    }

    fn finish_cancel(&self, entry: WaitEntry, notify_bridge: bool, silent: bool) -> bool {
        if notify_bridge {
            let wire_id = entry.wire_id();
            if let Some(tx) = entry.reply_tx {
                let _ = tx.send(BridgeReply::Cancel {
                    request_id: wire_id,
                    session_id: entry.session_id.clone(),
                    silent,
                    reason: None,
                });
            }
        }
        eprintln!(
            "[wait] cancel req={} session={} silent={silent}",
            entry.request_id, entry.session_id
        );
        self.persist_waits();
        true
    }

    /// 停这一轮要用的 Cursor 对话 id。
    ///
    /// 顺序：队列里这条 wait 自带的 → 回复中记着的 → 会话 id 本身长得像 composerId。
    /// 老 `mcp-<pid>-<n>` 对不上这三条就没有，调用方该拒绝而不是猜。
    pub fn composer_id_for_session(&self, session_id: &str) -> Option<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        if let Some(id) = inner
            .queue
            .iter()
            .find(|entry| entry.session_id == session_id)
            .and_then(|entry| entry.composer_id.clone())
        {
            return Some(id);
        }
        if let Some(id) = inner
            .session_meta
            .get(session_id)
            .and_then(|meta| meta.replying.as_ref())
            .and_then(|replying| replying.composer_id.clone())
        {
            return Some(id);
        }
        drop(inner);
        crate::cursor_identity::looks_like_composer_id(session_id).then(|| session_id.to_string())
    }

    pub fn is_replying(&self, session_id: &str) -> bool {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .session_meta
            .get(session_id)
            .and_then(|meta| meta.replying.as_ref())
            .is_some()
    }

    /// 有等待没结束，或有会话还在回复。Mac 用它挡住 App Nap。
    pub fn keeps_host_awake(&self) -> bool {
        let inner = self.inner.lock().expect("wait lock poisoned");
        if !inner.queue.is_empty() {
            return true;
        }
        inner
            .session_meta
            .values()
            .any(|meta| meta.replying.is_some())
    }

    /// 用户从 Linger 离线续聊：无条件点亮「回复中」。
    ///
    /// 不走 [`note_composer_activity`](Self::note_composer_activity)——那边有停后
    /// 10s 冷却，会挡住「刚停止又想续」。`resolve_front` 也是直接写 `replying`。
    ///
    /// `composer_id` 只有长得像 Cursor composer UUID 才留下。`mcp-*` / `grok-*`
    /// 塞进去的话，活性探针会拿它去问 `composer.getStatus`，对不上就报停，
    /// 把还在跑的这一轮收成离线，发送就绕过待发队列写进聊天。
    pub fn start_replying_from_user(&self, session_id: &str, composer_id: &str) {
        self.mark_replying_from_user(session_id, composer_id, false);
    }

    pub(crate) fn resume_replying_from_confirmed_send(&self, session_id: &str) -> bool {
        self.mark_replying_from_user(session_id, session_id, true)
    }

    fn mark_replying_from_user(&self, session_id: &str, composer_id: &str, only_if_idle: bool) -> bool {
        let now = now_ms();
        let probe = crate::cursor_identity::looks_like_composer_id(composer_id)
            .then(|| composer_id.to_string());
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        if only_if_idle && (inner.queue.iter().any(|entry| entry.session_id == session_id)
            || inner.session_meta.get(session_id).is_some_and(|meta| meta.replying.is_some()))
        {
            return false;
        }
        let meta = inner
            .session_meta
            .entry(session_id.to_string())
            .or_insert_with(|| SessionMeta::new(now));
        // 用户自己发了下一句：停止之后的拒等到此为止，这一轮可以再挂等待。
        // 上一轮没接上的等待工具到此也作废，否则这轮结束后下一句还会被关进队列。
        meta.block_new_waits = false;
        meta.model_wait_open = false;
        meta.model_wait_at = None;
        meta.replying = Some(Replying {
            since: now,
            composer_id: probe,
            stopped_at: None,
            confirmed_running_at: None,
        });
        drop(inner);
        self.persist_inflight();
        true
    }

    /// 这个会话是不是还停在「点过停止、用户还没再发」上。
    pub fn blocks_new_wait(&self, session_id: &str) -> bool {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .session_meta
            .get(session_id)
            .is_some_and(|meta| meta.block_new_waits)
    }

    /// 这条会话名下的等待是不是全都停在重连窗口里（通道已摘、模型还收不到回复）。
    ///
    /// 没有等待时返回 false。混着一条还能投递的等待也返回 false，调用方照旧投递。
    pub fn only_parked_waits(&self, session_id: &str) -> bool {
        let inner = self.inner.lock().expect("wait lock poisoned");
        let mut any = false;
        for entry in inner
            .queue
            .iter()
            .filter(|entry| entry.session_id == session_id)
        {
            any = true;
            if entry.parked_at.is_none() {
                return false;
            }
        }
        any
    }

    /// Grok 这一轮还没结束，新的发送要留在待发队列，不能写进聊天。
    ///
    /// 已经有一条能投递的等待时，侧栏就是「等待回复」。这一句要进这条等待，
    /// 不能因为等待挂上之后文件还在动就改去排队。挂起的重连窗口由
    /// [`only_parked_waits`](Self::only_parked_waits) 另判，这里不当成可投递。
    /// 没有可投递的等待时，侧栏还标着回复中，或者外部 CLI 刚刚还在写文件，都算这一轮没完。
    pub fn grok_send_should_queue(&self, session_id: &str) -> bool {
        self.grok_send_should_queue_at(session_id, now_ms())
    }

    fn grok_send_should_queue_at(&self, session_id: &str, now: i64) -> bool {
        let inner = self.inner.lock().expect("wait lock poisoned");
        if inner.reply_receipts.values().any(|pending| pending.session == session_id) {
            return true;
        }
        let live_wait = inner
            .queue
            .iter()
            .any(|entry| entry.session_id == session_id && entry.parked_at.is_none());
        if live_wait {
            return false;
        }
        let Some(meta) = inner.session_meta.get(session_id) else {
            return false;
        };
        if meta.model_wait_pending(now) || meta.replying.is_some() {
            return true;
        }
        meta.last_external_at
            .is_some_and(|at| now.saturating_sub(at) < GROK_TURN_HOLD_MS)
    }

    /// 文件里出现还开着的 `wait_for_user_input`，而队列里还没有这条会话的等待。
    ///
    /// 已经在队列里（含挂起）、或用户刚点过停止时不记。窗口内重复出现不重置计时。
    /// 上一笔记下的已经过了 [`GROK_PARK_MS`] 时，这一次重新计时。
    /// 返回 true 表示这一下新记下了，或把过期的那次重新打开。
    pub fn note_model_wait_open(&self, session_id: &str) -> bool {
        self.note_model_wait_open_at(session_id, now_ms())
    }

    /// 用文件里的等待时间戳记一次打开。catchup 必须走这条：把 `now` 写成当前时刻
    /// 会让离线会话突然亮起「回复中」，直到 [`GROK_PARK_MS`] 过完。
    pub fn note_model_wait_open_at(&self, session_id: &str, now: i64) -> bool {
        if session_id.is_empty() {
            return false;
        }
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        // 挂起的也算。只放过能投递的话，断线之后文件回放会再记一笔「回复中」。
        // 重启时这条会话既在等待清单里，又会被当成还在回复，过程重放成正在执行。
        if inner
            .queue
            .iter()
            .any(|entry| entry.session_id == session_id)
        {
            return false;
        }
        let meta = inner
            .session_meta
            .entry(session_id.to_string())
            .or_insert_with(|| SessionMeta::new(now));
        if meta.block_new_waits {
            return false;
        }
        if meta.model_wait_open {
            if meta.model_wait_pending(now) {
                return false;
            }
            meta.model_wait_at = Some(now);
            drop(inner);
            self.persist_inflight();
            return true;
        }
        meta.model_wait_open = true;
        meta.model_wait_at = Some(now);
        drop(inner);
        self.persist_inflight();
        true
    }

    /// 那只等待工具已经结束（完成、失败或取消）。发送不再为它留在队列里。
    pub fn note_model_wait_closed(&self, session_id: &str) -> bool {
        if session_id.is_empty() {
            return false;
        }
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let Some(meta) = inner.session_meta.get_mut(session_id) else {
            return false;
        };
        if !meta.model_wait_open {
            return false;
        }
        meta.model_wait_open = false;
        meta.model_wait_at = None;
        drop(inner);
        self.persist_inflight();
        true
    }

    /// 离线续聊：对面还在跑时先收住这一句。后到的覆盖前一条。
    pub fn stash_resume(
        &self,
        session_id: &str,
        composer_id: &str,
        text: impl Into<String>,
        images: Vec<Value>,
    ) {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        inner.pending_resume.insert(
            session_id.to_string(),
            ResumeStash {
                composer_id: composer_id.to_string(),
                text: text.into(),
                images,
            },
        );
    }

    pub fn take_resume(&self, session_id: &str) -> Option<ResumeStash> {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        inner.pending_resume.remove(session_id)
    }

    pub fn has_resume(&self, session_id: &str) -> bool {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner.pending_resume.contains_key(session_id)
    }

    pub fn clear_resume(&self, session_id: &str) {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        inner.pending_resume.remove(session_id);
    }

    /// 用户从 Linger 点停止：静默撤掉该会话全部 wait，收掉回复中，记冷却。
    ///
    /// 同时拉上 [`SessionMeta::block_new_waits`]：这一轮被撤掉的调用，模型还会
    /// 再调一次 `wait_for_user_input`。那一次不得入队，否则侧栏刚停又亮「等待回复」。
    /// 用户自己再发一句（[`start_replying_from_user`](Self::start_replying_from_user)）才放开。
    pub fn abort_session_waits(&self, session_id: &str) -> usize {
        self.retire_session_waits(session_id, true, None).unwrap_or_default()
    }

    pub(crate) fn retire_chatgpt_waits(&self, session_id: &str) -> usize {
        self.retire_session_waits(session_id, false, None).unwrap_or_default()
    }

    pub(crate) fn stop_scope(&self, session: &str) -> StopScope {
        let inner = self.inner.lock().expect("wait lock poisoned");
        let meta = inner.session_meta.get(session);
        StopScope {
            requests: inner.queue.iter().filter(|entry| entry.session_id == session)
                .map(|entry| entry.request_id.clone()).collect(),
            replying_since: meta.and_then(|meta| meta.replying.as_ref().map(|reply| reply.since)),
            model_wait_at: meta.and_then(|meta| meta.model_wait_at),
        }
    }

    pub(crate) fn abort_scoped_waits(&self, session: &str, scope: &StopScope) -> Option<usize> {
        self.retire_session_waits(session, true, Some(scope))
    }

    fn retire_session_waits(&self, session_id: &str, stop_turn: bool, scope: Option<&StopScope>) -> Option<usize> {
        let now = now_ms();
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        if let Some(scope) = scope {
            let meta = inner.session_meta.get(session_id);
            let new_reply = meta.and_then(|meta| meta.replying.as_ref())
                .is_some_and(|reply| Some(reply.since) != scope.replying_since);
            let new_model_wait = meta.and_then(|meta| meta.model_wait_at)
                .is_some_and(|at| Some(at) != scope.model_wait_at);
            if new_reply || new_model_wait || inner.queue.iter().any(|entry| {
                entry.session_id == session_id && !scope.requests.contains(&entry.request_id)
            }) {
                return None;
            }
        }
        let mut removed = Vec::new();
        let mut kept = VecDeque::with_capacity(inner.queue.len());
        while let Some(entry) = inner.queue.pop_front() {
            if entry.session_id == session_id {
                removed.push(entry);
            } else {
                kept.push_back(entry);
            }
        }
        inner.queue = kept;
        let meta = inner
            .session_meta
            .entry(session_id.to_string())
            .or_insert_with(|| SessionMeta::new(now));
        if stop_turn { meta.replying = None; }
        meta.model_wait_open = false;
        meta.model_wait_at = None;
        meta.last_explicit_stop_at = Some(now);
        meta.block_new_waits = true;
        inner.pending_resume.remove(session_id);
        inner.detached_reply.remove(session_id);
        drop(inner);
        self.persist_inflight();

        let count = removed.len();
        for entry in removed {
            self.finish_cancel(entry, true, true);
        }
        if count > 0 {
            eprintln!("[wait] abort session={session_id} waits={count} silent=true");
        }
        Some(count)
    }

    /// Linger 刚明确停过：对话流里的 Cursor 后台收尾模板要再掐一轮。
    pub fn should_suppress_background_resume(&self, session_id: &str, now: i64) -> bool {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .session_meta
            .get(session_id)
            .and_then(|meta| meta.last_explicit_stop_at)
            .is_some_and(|stopped| now - stopped < BACKGROUND_RESUME_SUPPRESS_MS)
    }

    /// 抑制窗内，且距上次再发 `composer.stop` 已超过限频间隔。
    pub fn can_fire_background_resume_stop(&self, session_id: &str, now: i64) -> bool {
        if !self.should_suppress_background_resume(session_id, now) {
            return false;
        }
        let inner = self.inner.lock().expect("wait lock poisoned");
        !inner
            .session_meta
            .get(session_id)
            .and_then(|meta| meta.last_bg_resume_suppress_at)
            .is_some_and(|fired| now - fired < BACKGROUND_RESUME_STOP_INTERVAL_MS)
    }

    pub fn mark_background_resume_stop(&self, session_id: &str, now: i64) {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .session_meta
            .entry(session_id.to_string())
            .or_insert_with(|| SessionMeta::new(now))
            .last_bg_resume_suppress_at = Some(now);
    }

    /// 队列里还挂着的等待，给 ticker 去对 Cursor 库，**不含锁内读库**。
    pub fn queued_waits(&self) -> Vec<QueuedWait> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .queue
            .iter()
            .map(|entry| QueuedWait {
                request_id: entry.request_id.clone(),
                session_id: entry.session_id.clone(),
                composer_id: entry.composer_id.clone(),
                message: entry.probe_text().to_string(),
                title: entry.title.clone(),
                // 名字还是 grok：调用方用它跳过 Cursor 库探测。Claude / ChatGPT 同样不在那张库里。
                grok: entry_uses_latest(entry),
            })
            .collect()
    }

    /// 这场队列里的第一条。挂起的也返回，调用方自己决定不代回。
    pub fn busy_auto_front(&self, session_id: &str) -> Option<BusyAutoFront> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        let entry = inner
            .queue
            .iter()
            .find(|entry| entry.session_id == session_id)?;
        Some(BusyAutoFront {
            request_id: entry.request_id.clone(),
            message: entry.message.clone(),
            images: entry.images.len(),
            parked: entry.parked_at.is_some(),
        })
    }

    /// 这条会话队首上的推荐。没有等待就是空列表。
    pub fn session_front_followups(&self, session_id: &str) -> Vec<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .queue
            .iter()
            .find(|entry| entry.session_id == session_id)
            .map(|entry| entry.followups.clone())
            .unwrap_or_default()
    }

    /// 队首等待和这条气泡是同一轮的同一句时，才返回它的推荐。
    ///
    /// 文件镜像可能先写下新一轮的答复，上一轮的等待还排在队首。正文对不上，
    /// 或这条等待排在最后一条用户消息之前，就返回空，不抄上一轮的推荐。
    /// `last_user_ts` 为空表示会话里还没有用户消息，只比正文。
    pub fn session_front_followups_for_same_answer(
        &self,
        session_id: &str,
        bubble_body: &str,
        last_user_ts: Option<i64>,
    ) -> Vec<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        let Some(entry) = inner
            .queue
            .iter()
            .find(|entry| entry.session_id == session_id)
        else {
            return Vec::new();
        };
        if last_user_ts.is_some_and(|user_ts| entry.enqueued_at < user_ts) {
            return Vec::new();
        }
        if !crate::store::bodies_are_same_answer(entry.probe_text(), bubble_body) {
            return Vec::new();
        }
        entry.followups.clone()
    }

    /// 兜底层：一条新等待与队列里**同会话、同文**的等待撞上 = 模型把上一条回答又发了一遍。
    ///
    /// 什么时候会这样：Cursor 尚未重载新桥接脚本（老脚本仍撞它的 60 分钟上限、被就地 reject）、
    /// 硬上限到期后模型重发、或未来 Cursor 把上限压到桥接 lease 以下。那次旧调用在 Cursor 侧
    /// 早已死掉，可旧等待还排在队首——用户下一条回复会投给它、被静默吞掉。
    ///
    /// 处理：**接回原条目**而不是再排一条。换掉 reply 通道与来源连接，记下桥接新认的
    /// requestId（`wire_request_id`），♻ +1，忘掉上一轮的 Cursor 工具 id；条目自己的
    /// `request_id` / `enqueued_at` 不动（前端按 `front.requestId` 判「新回复到了」，变了会再响
    /// 一次）。旧通道收一帧静默 `waitCancel`，让那边把 socket 收掉。
    ///
    /// 只认 `session_id` 与文本都逐字相同的：换了措辞就是模型真有新话要说，走正常路径。
    ///
    /// 返回 `Some` = 已接回，调用方**不得**再落盘 / 入队。里面的列表是这条等待现在的推荐，
    /// 调用方把它写回本轮最后一条助手气泡。空列表表示这次只是把暂存的用户回复送回去，
    /// 没有队列条目可改。`None` = 不是同文续接。
    pub fn adopt_renewal(
        &self,
        request: &WaitRequest,
        source_client_id: &str,
        reply_tx: mpsc::Sender<BridgeReply>,
    ) -> Option<Vec<String>> {
        let text = if request.message.is_empty() {
            request.prompt.as_str()
        } else {
            request.message.as_str()
        };
        if text.trim().is_empty() {
            return None;
        }
        {
            let mut inner = self.inner.lock().expect("wait lock poisoned");
            let matches = inner
                .detached_reply
                .get(&request.session_id)
                .is_some_and(|held| held.wait_text == text && request.execution_report.is_none() && request.decision.is_none());
            if matches {
                let held = inner
                    .detached_reply
                    .remove(&request.session_id)
                    .expect("detached reply matched");
                drop(inner);
                let _ = reply_tx.send(BridgeReply::Resolve {
                    request_id: request.request_id.clone(),
                    session_id: request.session_id.clone(),
                    text: held.user_text,
                    images: held.images,
                });
                eprintln!(
                    "[wait] deliver parked reply session={} req={}",
                    request.session_id, request.request_id
                );
                return Some(Vec::new());
            }
        }
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let Some(entry) = inner
            .queue
            .iter_mut()
            .find(|entry| entry.session_id == request.session_id && entry.probe_text() == text && entry.execution_report == request.execution_report && entry.decision.as_ref().and_then(|c|c.get("_input")) == request.decision.as_ref())
        else {
            return None;
        };
        let old_wire_id = entry.wire_id();
        let old_tx = entry.reply_tx.replace(reply_tx);
        // 先换来源连接再撤旧通道：旧 socket 关掉时 `unregister_connection` 按来源连接清队列，
        // 顺序反了这条等待会跟着旧连接一起被删。
        entry.source_client_id = Some(source_client_id.to_string());
        entry.parked_at = None;
        entry.wire_request_id = Some(request.request_id.clone());
        entry.renew_count += 1;
        entry.cursor_tool_call_id = None;
        entry.followups =
            crate::store::resolve_turn_followups(&request.followups, &entry.followups);
        let stamped = entry.followups.clone();
        let session_id = entry.session_id.clone();
        let request_id = entry.request_id.clone();
        let count = entry.renew_count;
        let grok_entry = entry.grok;
        let owned_entry = entry.latest && !entry.grok;
        if let Some(meta) = inner.session_meta.get_mut(&session_id) {
            meta.renew_count += 1;
        }
        // 接回走的不是 enqueue，新连接上不记这一笔的话，下次闪断会把它当成普通断线摘掉。
        if let Some(conn) = inner.connections.get_mut(source_client_id) {
            conn.sessions.insert(session_id.clone());
            if grok_entry {
                conn.grok = true;
            } else if owned_entry {
                conn.owned = true;
            }
        }
        drop(inner);
        if let Some(tx) = old_tx {
            let _ = tx.send(BridgeReply::Cancel {
                request_id: old_wire_id,
                session_id: session_id.clone(),
                silent: true,
                reason: Some(
                    "superseded: the agent re-issued this same wait; the newer call carries it now"
                        .into(),
                ),
            });
        }
        eprintln!(
            "[wait] renew req={request_id} session={session_id} count={count} reason=resend wire={}",
            request.request_id
        );
        Some(stamped)
    }

    /// 根据 Cursor 库里这条 wait 工具的结局，决定要不要撤队。
    ///
    /// 返回 true = 撤掉了一条，调用方该 `emit_state`。读库必须在锁外做完再把
    /// [`WaitToolFate`] 传进来。
    pub fn observe_cursor_tool(&self, request_id: &str, fate: WaitToolFate, now: i64) -> bool {
        match &fate {
            WaitToolFate::Loading { tool_call_id } => {
                let mut inner = self.inner.lock().expect("wait lock poisoned");
                if let Some(entry) = inner
                    .queue
                    .iter_mut()
                    .find(|entry| entry.request_id == request_id)
                {
                    if !tool_call_id.is_empty() {
                        entry.cursor_tool_call_id = Some(tool_call_id.clone());
                    }
                }
                false
            }
            WaitToolFate::Aborted { tool_call_id } => {
                let should_cancel = {
                    let inner = self.inner.lock().expect("wait lock poisoned");
                    let Some(entry) = inner
                        .queue
                        .iter()
                        .find(|entry| entry.request_id == request_id)
                    else {
                        return false;
                    };
                    if tool_call_id.is_empty() {
                        return false;
                    }
                    let last_aborted = inner
                        .session_meta
                        .get(&entry.session_id)
                        .and_then(|meta| meta.last_aborted_tool_id.as_deref());
                    let should_cancel = match entry.cursor_tool_call_id.as_deref() {
                        Some(seen) if !seen.is_empty() => seen == tool_call_id,
                        _ => last_aborted != Some(tool_call_id.as_str()),
                    };
                    should_cancel
                };
                if !should_cancel {
                    return false;
                }
                let session_id = {
                    let inner = self.inner.lock().expect("wait lock poisoned");
                    inner
                        .queue
                        .iter()
                        .find(|entry| entry.request_id == request_id)
                        .map(|entry| entry.session_id.clone())
                };
                let Some(session_id) = session_id else {
                    return false;
                };
                eprintln!(
                    "[wait] cursor aborted req={request_id} session={session_id} tool={tool_call_id}"
                );
                let cancelled = self.cancel_silent(&session_id, request_id);
                {
                    let mut inner = self.inner.lock().expect("wait lock poisoned");
                    inner
                        .session_meta
                        .entry(session_id.clone())
                        .or_insert_with(|| SessionMeta::new(now))
                        .last_aborted_tool_id = Some(tool_call_id.clone());
                }
                self.end_replying_at(&session_id, now);
                cancelled
            }
            WaitToolFate::Settled | WaitToolFate::Unknown => false,
        }
    }

    /// 把一条还在排队的等待改挂到另一个会话名下。
    ///
    /// 身份是晚到的（Cursor 6~9 秒后才把工具气泡刷进库），等待到达时只能先挂在桥接
    /// 自动发的号上。认出真身之后队列里这条也得跟着改键，否则用户在正确的窗口里
    /// 按发送，`resolve_front(activeSessionId)` 找不到它——界面上就是
    /// 「发送失败：当前没有可匹配的等待」。
    ///
    /// 会话元数据（会话时长、续期次数、回复中）一并搬过去：那是这条对话的账，
    /// 不是那个临时号的。
    ///
    /// 返回 false = 这条等待已经不在队列里了（用户已回复或已撤销）。
    ///
    /// `workspace` 有值时一并改等待上的归属。认出 composer 之后会话会被 restamp，
    /// 条目上还留着入队时的进程 cwd 的话，投递闸会把真回复判成跨项目。
    pub fn rebind_session(
        &self,
        request_id: &str,
        new_session_id: &str,
        workspace: Option<String>,
    ) -> bool {
        if new_session_id.is_empty() {
            return false;
        }
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let Some(entry) = inner
            .queue
            .iter_mut()
            .find(|entry| entry.request_id == request_id)
        else {
            return false;
        };
        let old_session_id = std::mem::replace(&mut entry.session_id, new_session_id.to_string());
        entry.composer_id = Some(new_session_id.to_string());
        if let Some(workspace) = workspace.filter(|value| !value.is_empty()) {
            entry.workspace = Some(workspace);
        }
        if old_session_id == new_session_id {
            drop(inner);
            self.persist_waits();
            return true;
        }
        // 旧号名下没有别的等待了才收走它的账本，免得同一个临时号上并排两条等待时
        // 把还没改键的那条的账一起搬走。
        let orphaned = !inner
            .queue
            .iter()
            .any(|entry| entry.session_id == old_session_id);
        if orphaned {
            if let Some(meta) = inner.session_meta.remove(&old_session_id) {
                inner
                    .session_meta
                    .entry(new_session_id.to_string())
                    .or_insert(meta);
            }
        }
        eprintln!("[wait] rebind req={request_id} {old_session_id} -> {new_session_id}");
        drop(inner);
        self.persist_waits();
        true
    }

    pub fn rekey_session(&self, old_id: &str, new_id: &str) {
        if old_id == new_id || old_id.is_empty() || new_id.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        for entry in inner.queue.iter_mut() {
            if entry.session_id == old_id {
                entry.session_id = new_id.to_string();
                if entry.composer_id.as_deref() == Some(old_id) {
                    entry.composer_id = Some(new_id.to_string());
                }
            }
        }
        if let Some(meta) = inner.session_meta.remove(old_id) {
            inner.session_meta.insert(new_id.to_string(), meta);
        }
        if let Some(resume) = inner.pending_resume.remove(old_id) {
            inner.pending_resume.insert(new_id.to_string(), resume);
        }
        if let Some(held) = inner.detached_reply.remove(old_id) {
            inner.detached_reply.insert(new_id.to_string(), held);
        }
        drop(inner);
        self.persist_waits();
    }

    /// A pending MCP wait owns the turn. Clear stale reader state only while
    /// that wait still exists, so a concurrent user reply keeps its new turn.
    pub(crate) fn end_replying_if_waiting(&self, session_id: &str) -> bool {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        if !inner.queue.iter().any(|entry| entry.session_id == session_id) {
            return false;
        }
        let Some(meta) = inner.session_meta.get_mut(session_id) else { return false; };
        let changed = meta.replying.take().is_some() || meta.model_wait_open;
        meta.model_wait_open = false;
        meta.model_wait_at = None;
        drop(inner);
        if changed { self.persist_inflight(); }
        changed
    }

    /// Merge proven aliases without dropping live MCP channels or overwriting
    /// the survivor's current state with stale discovery metadata.
    pub(crate) fn merge_session_alias(&self, old_id: &str, new_id: &str) {
        if old_id == new_id { return; }
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        for entry in inner.queue.iter_mut().filter(|e| e.session_id == old_id) {
            entry.session_id = new_id.to_owned();
            if entry.composer_id.as_deref() == Some(old_id) {
                entry.composer_id = Some(new_id.to_owned());
            }
        }
        let pending = inner.queue.iter().any(|e| e.session_id == new_id);
        if let Some(source) = inner.session_meta.remove(old_id) {
            let target = inner.session_meta.entry(new_id.to_owned())
                .or_insert_with(|| SessionMeta::new(source.created_at));
            target.created_at = target.created_at.min(source.created_at);
            target.renew_count = target.renew_count.max(source.renew_count);
            target.block_new_waits |= source.block_new_waits;
            target.last_explicit_stop_at = target.last_explicit_stop_at.max(source.last_explicit_stop_at);
            target.last_bg_resume_suppress_at = target.last_bg_resume_suppress_at.max(source.last_bg_resume_suppress_at);
            target.last_external_at = target.last_external_at.max(source.last_external_at);
            target.last_aborted_tool_id = target.last_aborted_tool_id.take().or(source.last_aborted_tool_id);
            target.model_wait_open |= source.model_wait_open;
            target.model_wait_at = target.model_wait_at.max(source.model_wait_at);
            target.prompt_open |= source.prompt_open;
            if target.replying.is_none() {
                target.replying = source.replying;
            }
            if pending || target.block_new_waits || target.replying.as_ref().is_some_and(|r|
                target.last_explicit_stop_at.is_some_and(|stop| stop >= r.since)) {
                target.replying = None;
            }
            if let Some(replying) = &mut target.replying {
                if replying.composer_id.as_deref() == Some(old_id) {
                    replying.composer_id = Some(new_id.to_owned());
                }
            }
            if pending {
                target.model_wait_open = false;
                target.model_wait_at = None;
            }
        }
        for connection in inner.connections.values_mut() {
            if connection.sessions.remove(old_id) {
                connection.sessions.insert(new_id.to_owned());
            }
        }
        if let Some(resume) = inner.pending_resume.remove(old_id) {
            inner.pending_resume.entry(new_id.to_owned()).or_insert(resume);
        }
        if let Some(reply) = inner.detached_reply.remove(old_id) {
            inner.detached_reply.entry(new_id.to_owned()).or_insert(reply);
        }
        drop(inner);
        self.persist_inflight();
    }

    pub fn clear_session(&self, session_id: &str, notify_bridge: bool) -> usize {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let mut removed = Vec::new();
        let mut kept = VecDeque::with_capacity(inner.queue.len());
        while let Some(entry) = inner.queue.pop_front() {
            if entry.session_id == session_id {
                removed.push(entry);
            } else {
                kept.push_back(entry);
            }
        }
        inner.queue = kept;
        // 用户显式清空该会话的等待即视为这条等待链结束，下次来的等待重新起算
        // 「会话时长」与续期次数。
        inner.session_meta.remove(session_id);
        inner.pending_resume.remove(session_id);
        inner.detached_reply.remove(session_id);
        drop(inner);

        let count = removed.len();
        if notify_bridge {
            for entry in removed {
                let wire_id = entry.wire_id();
                if let Some(tx) = entry.reply_tx {
                    let _ = tx.send(BridgeReply::Cancel {
                        request_id: wire_id,
                        session_id: entry.session_id,
                        silent: false,
                        reason: None,
                    });
                }
            }
        }
        if count > 0 {
            eprintln!("[wait] clear session={session_id} count={count}");
            self.persist_inflight();
        }
        count
    }

    pub(crate) fn tracked_session_ids(&self) -> std::collections::BTreeSet<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner.queue.iter().map(|entry| &entry.session_id)
            .chain(inner.session_meta.keys())
            .chain(inner.pending_resume.keys())
            .chain(inner.detached_reply.keys())
            .cloned().collect()
    }

    /// 清空**整条**队列（会话全清时用）。
    ///
    /// 逐会话调 `clear_session` 漏得掉那些「会话已经被删、等待还挂在队列里」的
    /// 孤儿条目：它们会一直占着队首、把别的会话的 `index` 顶下去，对应的 MCP
    /// 调用也永远收不到 resolve/cancel。
    pub fn clear_all(&self, notify_bridge: bool) -> usize {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let removed: Vec<WaitEntry> = inner.queue.drain(..).collect();
        inner.session_meta.clear();
        inner.pending_resume.clear();
        inner.detached_reply.clear();
        drop(inner);

        let count = removed.len();
        if notify_bridge {
            for entry in removed {
                let wire_id = entry.wire_id();
                if let Some(tx) = entry.reply_tx {
                    let _ = tx.send(BridgeReply::Cancel {
                        request_id: wire_id,
                        session_id: entry.session_id,
                        silent: false,
                        reason: None,
                    });
                }
            }
        }
        if count > 0 {
            eprintln!("[wait] clear all count={count}");
            self.persist_inflight();
        }
        count
    }

    /// 该会话名下**每一条**待处理等待的 `request_id`，按队列顺序。
    ///
    /// 用量甄别靠它判断「探针的回复到了没有」：发探针前记下这个集合，
    /// 等到出现集合之外的新 id，才说明 agent 答完并且重新挂上了 MCP。
    ///
    /// **不能用 [`has_pending_for_session`](Self::has_pending_for_session) 代替。**
    /// `resolve_front` 只摘队首一条，而一个会话完全可能同时排着多条等待
    /// （见本文件 `snapshot_reports_queue_and_session_views` 那条断言 `sessionQueueCounts` 为 2 的用例）。
    /// 队列里还剩一条时那个 bool 从来不会翻成 `false`，于是「等它变回 true」瞬间成立——
    /// 判定回复已到达而对面一个字都没回，接着读到的用量还是探针发出前的值。
    ///
    /// 比 id 而不是比数量：数量可能凑巧回到同一个值，id 集合不会。
    ///
    /// 唯一的调用方是已停用的甄别探针（`screen::io::LiveProbeIo`），所以眼下没人用。
    #[allow(dead_code)]
    pub fn pending_request_ids(&self, session_id: &str) -> Vec<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .queue
            .iter()
            .filter(|entry| entry.session_id == session_id)
            .map(|entry| entry.request_id.clone())
            .collect()
    }

    /// 该会话名下是否还有待用户处理的等待。
    ///
    /// 用于判断「用户此刻是否正被某个会话占用」，决定新来的等待该不该抢走活动会话。
    pub fn has_pending_for_session(&self, session_id: &str) -> bool {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .queue
            .iter()
            .any(|entry| entry.session_id == session_id)
    }

    /// 桥接把一次 `tools/call` 在 Cursor 的 60 分钟上限之前归还、模型再调、桥接原地接回——
    /// 这一帧 `waitRenew` 就是「接回了」。等待本身没变：同一条 socket、同一条队列条目、
    /// 同一个 requestId，沿用气泡和 `enqueued_at`。同文时可接收模型补交的推荐。
    ///
    /// 两件必须做的事：
    /// - `renew_count += 1`：侧栏 ♻「已保活 N 次」跟着走，用户看得见等待在续命。
    /// - `cursor_tool_call_id = None`：新一次调用在 Cursor 库里是**新的**工具气泡（新 toolCallId），
    ///   留着旧 id 的话 `observe_cursor_tool` 的 `seen == tool_call_id` 永远对不上——用户点停止
    ///   撤不掉这条等待。
    ///
    /// `message` 是模型再调时实际发来的文本。照做的模型逐字相同；没照做（改了措辞）的话，
    /// 停止检测按原文去库里认这一轮的气泡（`queued_waits()`），得换成新文本；前端不渲染
    /// front.message。只有当前连接能修改这条等待。
    pub(crate) fn note_bridge_renew(
        &self,
        request_id: &str,
        source_client_id: &str,
        message: Option<&str>,
        followups: &[String],
    ) -> Option<BridgeRenewal> {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let entry = inner.queue.iter_mut().find(|entry| {
            entry.has_request_id(request_id)
                && entry.source_client_id.as_deref() == Some(source_client_id)
        })?;
        entry.renew_count += 1;
        entry.cursor_tool_call_id = None;
        let message = message.map(str::trim).filter(|m| !m.is_empty());
        let mut updated_followups = Vec::new();
        if message == Some(entry.probe_text().trim()) {
            let incoming = crate::store::normalize_followups(followups);
            if !incoming.is_empty() && incoming != entry.followups {
                entry.followups.clone_from(&incoming);
                updated_followups = incoming;
            }
        }
        if let Some(message) = message {
            if entry.message != message {
                entry.message = message.to_string();
                entry.prompt = message.to_string();
            }
        }
        let session_id = entry.session_id.clone();
        let read_since = entry.read_since;
        let count = entry.renew_count;
        if let Some(meta) = inner.session_meta.get_mut(&session_id) {
            meta.renew_count += 1;
        }
        drop(inner);
        eprintln!(
            "[wait] renew req={request_id} session={session_id} count={count} reason=clientCeiling"
        );
        if !updated_followups.is_empty() {
            self.persist_waits();
        }
        Some(BridgeRenewal {
            session_id,
            read_since,
            updated_followups,
        })
    }

    pub fn update_message(&self, session_id: &str, request_id: &str, new_msg: String) -> bool {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let Some(entry) = inner
            .queue
            .iter_mut()
            .find(|entry| entry.session_id == session_id && entry.request_id == request_id)
        else {
            return false;
        };
        entry.message = new_msg.clone();
        entry.prompt = new_msg;
        eprintln!("[wait] update req={request_id} session={session_id}");
        true
    }

    pub fn snapshot(&self, active_session_id: Option<&str>) -> Value {
        self.snapshot_at(active_session_id, now_ms())
    }

    fn snapshot_at(&self, active_session_id: Option<&str>, now: i64) -> Value {
        let inner = self.inner.lock().expect("wait lock poisoned");
        let policy = inner.policy;
        let mut session_counts: HashMap<String, usize> = HashMap::new();
        let mut session_runtime_statuses = serde_json::Map::new();
        let mut cursor_composer_statuses = serde_json::Map::new();

        // 这三张表按 session_id 索引、覆盖**全部**会话：侧边栏的每会话状态、
        // outbox「轮到时自动发出」的触发条件都靠它们，所以要走整条全局队列。
        for entry in inner.queue.iter() {
            // 挂起的等待通道已经摘掉，提交会失败，桌面冲刷又不会把条目放回。
            // 不算进这个计数，待发内容就留在输入框上方，等通道接回来再发。
            if entry.parked_at.is_none() {
                *session_counts.entry(entry.session_id.clone()).or_insert(0) += 1;
            }
            session_runtime_statuses
                .entry(entry.session_id.clone())
                .or_insert_with(|| {
                    json!({
                        "status": "waitingUser",
                        // 这个 label 是侧栏那行**可见文案**（`AppShell` 6941，挨着插头图标），
                        // 不是内部标识——`sessionStatus.c()` 直接把它渲染出来。
                        // 三档要么全中文要么全英文，混排是 `replying` 补上之后才暴露的。
                        "label": "等待回复",
                        "since": entry.read_since,
                    })
                });
            if let Some(composer_id) = &entry.composer_id {
                cursor_composer_statuses
                    .entry(entry.session_id.clone())
                    .or_insert_with(|| {
                        json!({
                            "composerId": composer_id,
                            "found": false,
                            "status": "waitingUser",
                            "lastUpdatedAt": now,
                            "lastSeenMs": Value::Null,
                            "sourceClientId": entry.source_client_id,
                        })
                    });
            }
        }

        // 队列扫完之后，把「正在回复」的会话补进同一张表。
        //
        // 顺序不能反：同一个会话完全可能既在回复中、又已经排上了下一条等待
        //（`enqueue` 会清 `replying`，但清的是那一刻——这里防的是并发窗口）。
        // 真有等待时以 `waitingUser` 为准，那才是用户能动手的状态。
        for (session_id, meta) in inner.session_meta.iter() {
            let Some(replying) = &meta.replying else {
                continue;
            };
            if session_runtime_statuses.contains_key(session_id) {
                continue;
            }
            // composerId 一并带出：手机端只在有等待时才从 cursorComposerStatuses 学到它，
            // 而镜像最有用的时刻恰是回复中——没这个键，第一次进会话就订不到过程。
            // 兜底：调用方显式钉了 sessionId 的等待不带 composerId（`adopt_composer_identity`
            // 提前返回），但那个 id 本身就是早前收编来的 composerId——长得像就当它是。
            let composer_id = replying.composer_id.clone().or_else(|| {
                crate::cursor_identity::looks_like_composer_id(session_id)
                    .then(|| session_id.clone())
            });
            session_runtime_statuses.insert(
                session_id.clone(),
                json!({
                    "status": "replying",
                    "label": "回复中",
                    "since": replying.since,
                    "composerId": composer_id,
                }),
            );
        }

        // 答复已经写进聊天、等待工具还开着，但 MCP 还没把等待送进队列。
        // 侧栏保持「回复中」，手机才会把下一句放进待发队列，而不是开新一轮。
        // 重连窗口过了还没挂上的，不当成还在回复。
        for (session_id, meta) in inner.session_meta.iter() {
            if !meta.model_wait_pending(now) || session_runtime_statuses.contains_key(session_id) {
                continue;
            }
            session_runtime_statuses.insert(
                session_id.clone(),
                json!({
                    "status": "replying",
                    "label": "回复中",
                    "since": meta.last_external_at.unwrap_or(meta.created_at),
                    "composerId": Value::Null,
                }),
            );
        }

        // pendingWaits 是「**当前活动会话**的等待链」，`index` 必须是**会话内**序号。
        // 前端按 `pending_tail = pendingWaits.filter(w => w.index > 0)` 取排队尾巴、
        // 按 `#{index + 1}` 编号，编辑/移除又固定用 activeSessionId 调
        // update_queued_wait / cancel_wait。若这里回退成全局队列 + 全局下标：
        // 1. 队列里只要有别的会话的等待排在前面，本会话的 front 就拿到 index > 0，
        //    于是同一条等待既画在「等待用户回复」状态条上、又作为「等待排队中 #N」
        //    出现一次（用户看到的就是「我什么都没做，怎么会有等待排队中」）；
        // 2. 别的会话的等待会漏进这个列表，而它们的编辑/移除按钮永远点不动——
        //    remove_matching 要求 session_id 与 request_id 同时命中。
        let pending: Vec<Value> = active_session_id
            .map(|id| {
                inner
                    .queue
                    .iter()
                    .filter(|entry| entry.session_id == id)
                    .enumerate()
                    .map(|(index, entry)| entry.snapshot(index, &policy))
                    .collect()
            })
            .unwrap_or_default();

        // front 必须严格属于当前活动会话，即本会话链的第 0 条。前端拿它同时决定
        // 「能不能发送」和发送目标：`canSend` 要求 front 非空，而 submit_reply 传的是
        // activeSessionId。一旦回退到全局队首（别的会话的 wait），composer 会被
        // 点亮但 resolve_front(activeSessionId) 永远匹配不到，用户看到的就是
        // 「发送失败：当前没有可匹配的等待」。活动会话没有等待时必须留 null，
        // 前端才会走 outbox 入队 / 「当前会话没有等待请求」的正确分支。
        let front_entry = pending.first().cloned();

        // 人在列表上时活动会话是空的，上面的 front 就是 null。每条会话仍收一个队首摘要，
        // 手机点进「等待回复」时先用它画等待条、倒计时和推荐，不必等全量历史。
        let mut session_pending: HashMap<String, usize> = HashMap::new();
        let mut session_fronts = serde_json::Map::new();
        for entry in inner.queue.iter() {
            *session_pending.entry(entry.session_id.clone()).or_insert(0) += 1;
            session_fronts
                .entry(entry.session_id.clone())
                .or_insert_with(|| entry.list_front(&policy));
        }
        for (id, count) in &session_pending {
            if let Some(front) = session_fronts.get_mut(id).and_then(Value::as_object_mut) {
                front.insert("pendingCount".into(), json!(*count));
            }
        }

        // sessionMeta 是「当前活动会话」这一条的元数据（前端按单个对象消费：
        // 会话时长 = now - sessionMeta.createdAt，续期次数 = sessionMeta.renewCount）。
        let session_meta = active_session_id
            .and_then(|id| inner.session_meta.get(id).map(|meta| (id, meta)))
            .map(|(id, meta)| {
                json!({
                    "sessionId": id,
                    "createdAt": meta.created_at,
                    "renewCount": meta.renew_count,
                    "autoRenew": policy.auto_renew,
                    "agentTimeoutMs": policy.agent_timeout_ms,
                    "forceRenewMs": policy.force_renew_ms,
                })
            });

        json!({
            "queueLength": inner.queue.len(),
            "decisionUpgradeSessionIds":inner.queue.iter().filter(|e|e.source_client_id.as_ref().and_then(|id|inner.connections.get(id)).is_some_and(|c|c.decision_protocol!=1)).map(|e|e.session_id.clone()).collect::<HashSet<_>>(),
            "activeSessionId": active_session_id,
            "front": front_entry,
            "sessionMeta": session_meta,
            "pendingWaits": pending,
            "sessionQueueCounts": session_counts,
            "sessionRuntimeStatuses": session_runtime_statuses,
            "cursorComposerStatuses": cursor_composer_statuses,
            "sessionFronts": session_fronts,
        })
    }

    /// 侧栏「进行中」：队列里在等的，加上只在回复中或文件等待还开着、还没挂下一条等待的。
    pub fn busy_session_ids(&self) -> Vec<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for entry in inner.queue.iter() {
            if seen.insert(entry.session_id.clone()) {
                out.push(entry.session_id.clone());
            }
        }
        let now = now_ms();
        for (id, meta) in inner.session_meta.iter() {
            let open_model_wait = meta.model_wait_pending(now);
            if (meta.replying.is_some() || open_model_wait) && seen.insert(id.clone()) {
                out.push(id.clone());
            }
        }
        out
    }

    /// 文件里的等待还在重连窗口内。侧栏画成「回复中」，停止要能撤掉这一轮。
    pub fn model_wait_pending(&self, session_id: &str) -> bool {
        let now = now_ms();
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .session_meta
            .get(session_id)
            .is_some_and(|meta| meta.model_wait_pending(now))
    }

    /// 当前处于「回复中」的会话，以及各自的探针目标。
    ///
    /// 单独开一个方法而不是让调用方拿着锁遍历，是为了**逼出正确的顺序**：
    /// 取名单持锁（纳秒级）→ 放锁 → 读库（`busy_timeout` 是 3 秒）→ 再持锁记结果。
    /// 把读库压在这把锁上，撞一次 Cursor 的写锁就是整个界面僵三秒。
    pub fn replying_targets(&self) -> Vec<(String, Option<String>)> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner
            .session_meta
            .iter()
            .filter_map(|(id, meta)| {
                meta.replying
                    .as_ref()
                    .map(|r| (id.clone(), r.composer_id.clone()))
            })
            .collect()
    }

    /// 「回复中」且 id 是 composer UUID 的会话。临时号不算——那正是要贴走的影子。
    pub fn replying_composer_ids(&self) -> Vec<String> {
        self.replying_targets()
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| crate::cursor_identity::looks_like_composer_id(id))
            .collect()
    }

    /// 刚离开「回复中」、还在 [`RECENTLY_REPLYING_MS`] 窗里的 composer UUID。
    pub fn recently_replying_composer_ids(&self, now: i64) -> Vec<String> {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        inner.recently_replying.retain(|id, at| {
            crate::cursor_identity::looks_like_composer_id(id)
                && now.saturating_sub(*at) < RECENTLY_REPLYING_MS
        });
        inner.recently_replying.keys().cloned().collect()
    }

    /// 临时号回贴用的候选：当前回复中 ∪ 刚离开回复中。
    pub fn attach_replying_composer_ids(&self, now: i64) -> Vec<String> {
        let mut ids = self.replying_composer_ids();
        for id in self.recently_replying_composer_ids(now) {
            if !ids.iter().any(|seen| seen == &id) {
                ids.push(id);
            }
        }
        ids
    }

    /// 0 条不猜；1 条用它；多条只在活动会话也在名单里时用活动会话。
    pub fn pick_replying_composer(
        ids: &[String],
        active_session_id: Option<&str>,
    ) -> Option<String> {
        match ids {
            [] => None,
            [id] => Some(id.clone()),
            many => active_session_id
                .filter(|active| many.iter().any(|id| id == *active))
                .map(str::to_string),
        }
    }

    /// 「这个对话自己动起来了」——不经 linger 回复也照样点亮「回复中」。
    ///
    /// `replying` 原本只有 `resolve_front` 一个入口，也就是**用户经 linger 面板回复过**。
    /// 可对话完全可以在 Cursor 里直接推进（用户在那边打字、或等待超时后 agent 继续干活），
    /// 那时队列空、`replying` 也空 → 侧栏显示「离线」，而过程镜像正一行行往外滚。
    /// 两个模块看的是两份事实，用户看到的是自相矛盾。
    ///
    /// 点亮之后的续命与收束全走既有的 [`note_pulse`](Self::note_pulse) /
    /// [`sweep_replying`](Self::sweep_replying)，这里不另起状态机。
    ///
    /// 返回 true = 这一下真的点亮了（调用方据此决定要不要推一帧）。
    pub fn note_composer_activity(&self, session_id: &str, composer_id: &str, now: i64) -> bool {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        // 有排队等待时以 `waitingUser` 为准：那才是用户能动手的状态，优先级更高。
        if inner
            .queue
            .iter()
            .any(|entry| entry.session_id == session_id)
        {
            return false;
        }
        let meta = inner
            .session_meta
            .entry(session_id.to_string())
            .or_insert_with(|| SessionMeta::new(now));
        // 用户点过中断：晚到的气泡、文件还在写，都不是新一轮。没有超时，
        // 直到 [`start_replying_from_user`](Self::start_replying_from_user)。
        if meta.block_new_waits {
            return false;
        }
        // 已经在回复中：新气泡说明对面还在动，清掉停止判定，但**不能重置 `since`**——
        // 它是 `REPLYING_MAX_MS` 天花板的起点，每拍推一次等于天花板永不到期。
        if let Some(replying) = meta.replying.as_mut() {
            replying.stopped_at = None;
            return false;
        }
        // 刚被明确叫停：这几秒里冒出来的新气泡是上一轮的收尾，不是新一轮的开始。
        if meta
            .last_explicit_stop_at
            .is_some_and(|stopped| now - stopped < REPLYING_RELIGHT_COOLDOWN_MS)
        {
            return false;
        }
        meta.replying = Some(Replying {
            since: now,
            composer_id: Some(composer_id.to_string()),
            stopped_at: None,
            confirmed_running_at: None,
        });
        drop(inner);
        self.persist_inflight();
        eprintln!("[wait] replying start session={session_id} (composer moved)");
        true
    }

    /// 外部 Grok CLI 的 `updates.jsonl` 还在往前写，侧栏点亮「回复中」。
    ///
    /// 这条会话没有 Cursor composerId。把 mcp 号塞进 `composer_id` 的话，活性探针
    /// 会拿它去查 Cursor 库，查空或误判中止都会把刚点亮的状态清掉。留空，续命只靠
    /// 天花板；队列里一旦有这条会话的等待，这里直接让位，避免盖住「等待回复」。
    pub fn note_external_activity(&self, session_id: &str, now: i64) -> bool {
        if session_id.is_empty() {
            return false;
        }
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        // 与发现路径同一条：点过中断就停住，文件继续写也不把「回复中」点回来，
        // 也不延长待发保护。用户自己再发一句才放开。
        if inner
            .session_meta
            .get(session_id)
            .is_some_and(|meta| meta.block_new_waits)
        {
            return false;
        }
        if inner
            .queue
            .iter()
            .any(|entry| entry.session_id == session_id)
        {
            // 等待已经把侧栏让成「等待回复」。文件时间戳仍记下，但这条等待能投递，
            // 发送进的是这条等待，不再因为文件还在动而改去排队。
            inner
                .session_meta
                .entry(session_id.to_string())
                .or_insert_with(|| SessionMeta::new(now))
                .last_external_at = Some(now);
            return false;
        }
        let meta = inner
            .session_meta
            .entry(session_id.to_string())
            .or_insert_with(|| SessionMeta::new(now));
        if meta.replying.is_some() {
            meta.replying.as_mut().expect("just checked").confirm_running(now);
            // 文件还在写。之后若「回复中」被静默收掉，发送仍靠这个时间戳留在队列。
            meta.last_external_at = Some(now);
            return false;
        }
        if meta
            .last_explicit_stop_at
            .is_some_and(|stopped| now - stopped < REPLYING_RELIGHT_COOLDOWN_MS)
        {
            // 明确停止后的收尾不算新一轮，也不延长待发保护。
            return false;
        }
        meta.last_external_at = Some(now);
        meta.replying = Some(Replying {
            since: now,
            composer_id: None,
            stopped_at: None,
            confirmed_running_at: None,
        });
        drop(inner);
        self.persist_inflight();
        eprintln!("[wait] replying start session={session_id} (grok file)");
        true
    }

    /// 补丁侧送来的「这个 composer 此刻在动」——取消停止判定，不点亮。
    ///
    /// 内存会话流的增量帧走这里。只碰已经在回复中的：点亮要过「linger 已知会话」
    /// 的筛，那个判断在调用方（见 `linger_bridge::feed_stream_pulse`）；已收束
    /// （`replying = None`）的会话也不在这里复活。
    ///
    /// 返回 true = 至少命中了一个（调用方据此决定要不要再走点亮路径）。
    #[allow(dead_code)]
    pub fn note_stream_activity(&self, composer_id: &str, now: i64) -> bool {
        let composer_id = composer_id.trim();
        if composer_id.is_empty() {
            return false;
        }
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let mut refreshed = false;
        for meta in inner.session_meta.values_mut() {
            let Some(replying) = meta.replying.as_mut() else {
                continue;
            };
            if replying.composer_id.as_deref() != Some(composer_id) {
                continue;
            }
            replying.confirm_running(now);
            refreshed = true;
        }
        refreshed
    }

    /// 补丁执行谓词的入口：`true` = 对面还在跑，`false` = Cursor 明确说这轮完了。
    ///
    /// `false` **当场**清掉「回复中」。已经离线的不在这里复活。
    /// 返回 true = 这一下把回复中收掉了，调用方该立刻推状态。
    pub fn note_running(&self, session_id: &str, running: bool, now: i64) -> bool {
        if running {
            let mut inner = self.inner.lock().expect("wait lock poisoned");
            if let Some(replying) = inner
                .session_meta
                .get_mut(session_id)
                .and_then(|meta| meta.replying.as_mut())
            {
                replying.confirm_running(now);
            }
            return false;
        }
        self.end_replying_at(session_id, now)
    }

    /// 把一次 DB 探测结论记回去。
    ///
    /// `Moved` = 对面还在动。`Aborted` = 本轮工具被掐掉，当场离线。
    /// `Quiet` / `Unavailable` **什么都不做**：思考期库里必然静默。
    ///
    /// 返回 true = 这一下把回复中收掉了。
    pub fn note_pulse(&self, session_id: &str, pulse: Pulse, now: i64) -> bool {
        match pulse {
            // 库里推出来的中止**不记冷却**：一条 `error` 工具也可能只是模型的一次失败调用、
            // 对话还在跑（本机实测有），这时下一条气泡必须能在一拍内把它点回来。
            // 冷却只给权威的停止信号（谓词 false / 手机点停止）。
            Pulse::Aborted => {
                let _ = now;
                self.end_replying_with(session_id, None)
            }
            Pulse::Moved => {
                let mut inner = self.inner.lock().expect("wait lock poisoned");
                if let Some(replying) = inner
                    .session_meta
                    .get_mut(session_id)
                    .and_then(|meta| meta.replying.as_mut())
                {
                    replying.stopped_at = None;
                }
                false
            }
            Pulse::Quiet | Pulse::Unavailable => false,
        }
    }

    /// 立刻结束「回复中」：手机点停止走这里，是一次**明确**停止，记冷却。
    pub fn end_replying(&self, session_id: &str) -> bool {
        self.end_replying_at(session_id, now_ms())
    }

    /// [`end_replying`](Self::end_replying) 带时刻的版本：谓词说停 / Cursor 掐掉 wait 工具
    /// 走这里。记下时刻让发现路径在 [`REPLYING_RELIGHT_COOLDOWN_MS`] 内别把它再点亮。
    pub fn end_replying_at(&self, session_id: &str, now: i64) -> bool {
        self.end_replying_with(session_id, Some(now))
    }

    /// 结束「回复中」。`stop_at` 有值 = 权威停止信号，记进冷却；`None` = 库里推出来的中止，
    /// 只收状态、不记冷却。已经离线的两者都不记（那不是「又停了一次」，记了会把冷却窗口
    /// 无限续下去——谓词每 2 秒说一次 false）。
    fn end_replying_with(&self, session_id: &str, stop_at: Option<i64>) -> bool {
        self.end_replying_with_cutoff(session_id, stop_at, None)
    }

    /// A delayed terminal log cannot stop a newer locally accepted turn.
    pub(crate) fn end_replying_before(&self, session_id: &str, ended_at: i64) -> bool {
        self.end_replying_with_cutoff(session_id, Some(ended_at), Some(ended_at))
    }

    fn end_replying_with_cutoff(&self, session_id: &str, stop_at: Option<i64>, cutoff: Option<i64>) -> bool {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        if let Some(cutoff) = cutoff {
            if inner.session_meta.get(session_id).is_some_and(|meta|
                meta.replying.as_ref().is_some_and(|reply| reply.since > cutoff)
                    || meta.last_external_at.is_some_and(|at| at > cutoff)
                    || meta.model_wait_at.is_some_and(|at| at > cutoff)) {
                return false;
            }
            if let Some(meta) = inner.session_meta.get_mut(session_id) {
                meta.model_wait_open = false;
                meta.model_wait_at = None;
            }
        }
        // 权威停止（谓词 false / 点停止）连「文件还在写」的待发保护一起清掉，
        // 否则用户刚停完，下一句还会被关进队列，等一个不会再来的等待。
        // 探针中止（`stop_at == None`）不清：那一拍可能只是工具失败，文件还在往后写。
        if stop_at.is_some() {
            if let Some(meta) = inner.session_meta.get_mut(session_id) {
                meta.last_external_at = None;
            }
        }
        let Some(replying) = inner
            .session_meta
            .get_mut(session_id)
            .and_then(|meta| meta.replying.take())
        else {
            inner.pending_resume.remove(session_id);
            inner.detached_reply.remove(session_id);
            return false;
        };
        if let Some(now) = stop_at {
            if let Some(meta) = inner.session_meta.get_mut(session_id) {
                meta.last_explicit_stop_at = Some(now);
            }
        }
        inner.pending_resume.remove(session_id);
        inner.detached_reply.remove(session_id);
        let composer_id = replying.composer_id;
        let now = stop_at.unwrap_or_else(now_ms);
        remember_recently_replying_locked(&mut inner, session_id, composer_id.as_deref(), now);
        drop(inner);
        self.persist_inflight();
        eprintln!("[wait] replying end session={session_id} (stop)");
        true
    }

    /// `session/prompt` 还在跑。天花板先别把这条收成离线。
    pub fn note_prompt_open(&self, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let meta = inner
            .session_meta
            .entry(session_id.to_string())
            .or_insert_with(|| SessionMeta::new(now_ms()));
        meta.prompt_open = true;
    }

    /// prompt 已经返回，或用户取消了这一轮。之后天花板恢复原样。
    pub fn note_prompt_closed(&self, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        if let Some(meta) = inner.session_meta.get_mut(session_id) {
            meta.prompt_open = false;
        }
    }

    /// 收束到期的「回复中」，返回被摘掉的会话及其 composerId。
    ///
    /// composerId 一并给出来是让调用方顺手释放探针那边的缓存——不然一个只在
    /// 界面上活了半分钟的会话，会在探针里留下一份上千个 id 的基线。
    ///
    /// `prompt_open` 的会话跳过：那一轮 Grok 还没从 `session/prompt` 回来，
    /// 文件停写只是连接在重试，不是答完了没挂等待。
    pub fn sweep_replying(&self, now: i64) -> Vec<(String, Option<String>)> {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let expired: Vec<(String, Option<String>)> = inner
            .session_meta
            .iter()
            .filter_map(|(id, meta)| {
                if meta.prompt_open {
                    return None;
                }
                let replying = meta.replying.as_ref()?;
                (now >= replying.deadline()).then(|| (id.clone(), replying.composer_id.clone()))
            })
            .collect();
        for (session_id, composer_id) in &expired {
            if let Some(meta) = inner.session_meta.get_mut(session_id) {
                meta.replying = None;
            }
            inner.pending_resume.remove(session_id);
            inner.detached_reply.remove(session_id);
            remember_recently_replying_locked(&mut inner, session_id, composer_id.as_deref(), now);
        }
        drop(inner);
        if !expired.is_empty() {
            self.persist_inflight();
        }
        for (session_id, _) in &expired {
            eprintln!("[wait] replying end session={session_id}");
        }
        expired
    }

    pub fn bridge_connected(&self) -> bool {
        let inner = self.inner.lock().expect("wait lock poisoned");
        !inner.connections.is_empty()
    }

    pub fn bridge_cwd(&self) -> Option<String> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner.bridge_cwd.clone()
    }

    pub fn bridge_port(&self) -> Option<u16> {
        let inner = self.inner.lock().expect("wait lock poisoned");
        inner.bridge_port
    }

    fn remove_matching(&self, session_id: &str, request_id: Option<&str>) -> Option<WaitEntry> {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let pos = inner.queue.iter().position(|entry| {
            entry.session_id == session_id && request_id.map_or(true, |id| entry.has_request_id(id))
        })?;
        inner.queue.remove(pos)
    }

    /// 只按 requestId 摘。会话被改绑之后这是唯一还对得上的键。
    /// 被续接过的条目桥接认的是新 id（`wire_request_id`），两个都认。
    fn remove_by_request(&self, request_id: &str) -> Option<WaitEntry> {
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let pos = inner
            .queue
            .iter()
            .position(|entry| entry.has_request_id(request_id))?;
        inner.queue.remove(pos)
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// 把附件编进 `Message.body`，格式与前端 `getSubmitBody` 对齐：
/// `![name](data:mime;base64,<裸base64>)\n\n` + 原文。
///
/// 用户气泡 `tl()`、助手气泡 `dl()` 已经认这条 markdown。缺 data 的条目跳过，
/// 不让整条发送失败。base64 里的空白剥掉——用户渲染正则在空白处截断。
pub fn markdown_body_with_images(text: &str, images: &[Value]) -> String {
    let mut prefix = String::new();
    for image in images {
        if let Some((name, mime, data)) = image_markdown_parts(image) {
            prefix.push_str("![");
            prefix.push_str(&name);
            prefix.push_str("](data:");
            prefix.push_str(&mime);
            prefix.push_str(";base64,");
            prefix.push_str(&data);
            prefix.push_str(")\n\n");
        }
    }
    if prefix.is_empty() {
        text.to_string()
    } else {
        prefix.push_str(text);
        prefix
    }
}

/// 用户气泡里去掉 `![…](data:image/…)` 行之后剩下的字，用来判「是不是同一句」。
pub fn plain_user_text(body: &str) -> String {
    body.lines()
        .filter(|line| !(line.starts_with("![") && line.contains("](data:image/")))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// 把 `markdown_body_with_images` 写进气泡的正文拆回「纯文字 + 图片」。
/// 重启后续跑最后一条用户消息时，Grok 要拿到图片块，不能只看见 base64 文本。
pub fn split_embedded_images(body: &str) -> (String, Vec<Value>) {
    let mut images = Vec::new();
    let mut lines = Vec::new();
    for line in body.lines() {
        if let Some(image) = embedded_image_line(line) {
            images.push(image);
        } else {
            lines.push(line);
        }
    }
    (lines.join("\n").trim().to_string(), images)
}

fn embedded_image_line(line: &str) -> Option<Value> {
    let rest = line.trim().strip_prefix("![")?;
    let (name, rest) = rest.split_once("](data:")?;
    let (mime, rest) = rest.split_once(";base64,")?;
    let data = rest.strip_suffix(')')?.trim();
    if name.contains('\n') || data.is_empty() || !mime.starts_with("image/") {
        return None;
    }
    Some(json!({
        "name": name,
        "mimeType": mime,
        "data": data,
    }))
}

pub fn has_embedded_images(body: &str) -> bool {
    body.contains("](data:image/")
}

const CURSOR_IMAGE_MAX_BYTES: u64 = 10 * 1024 * 1024;

fn cursor_image_mime(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn cursor_image_base64(bytes: &[u8]) -> String {
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64[(n >> 18 & 63) as usize] as char);
        out.push(B64[(n >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6 & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// 把 Cursor `selectedImages[].path` 读成 `{name, mimeType, data}`。缺文件 / 超限 / 非图 → None。
pub fn load_cursor_image(path: &str) -> Option<Value> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let target = std::path::Path::new(trimmed);
    let meta = std::fs::metadata(target).ok()?;
    if !meta.is_file() || meta.len() > CURSOR_IMAGE_MAX_BYTES {
        return None;
    }
    let ext = target.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mime = cursor_image_mime(ext)?;
    let bytes = std::fs::read(target).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "image".into());
    Some(json!({
        "name": name,
        "mimeType": mime,
        "data": cursor_image_base64(&bytes),
    }))
}

pub fn load_images_from_refs(refs: &[Value]) -> Vec<Value> {
    refs.iter()
        .filter_map(|image| {
            image
                .get("path")
                .and_then(Value::as_str)
                .and_then(load_cursor_image)
        })
        .collect()
}

pub(crate) fn image_markdown_parts(image: &Value) -> Option<(String, String, String)> {
    if let Some(path) = image.as_str().or_else(|| image.get("path").and_then(Value::as_str)
        .filter(|_| !["data", "dataUrl", "url"].iter().any(|key| image.get(*key).and_then(Value::as_str).is_some()))) {
        return load_cursor_image(path).as_ref().and_then(image_markdown_parts);
    }
    let raw = image
        .get("data")
        .or_else(|| image.get("dataUrl"))
        .or_else(|| image.get("url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;

    let (mime_from_url, payload) = if let Some(rest) = raw.strip_prefix("data:") {
        let (meta, payload) = rest.split_once(";base64,")?;
        let mime = meta
            .split(',')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("image/png");
        (Some(mime.to_string()), payload)
    } else {
        (None, raw)
    };

    let data: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    if data.is_empty() {
        return None;
    }

    let mime = image
        .get("mimeType")
        .or_else(|| image.get("mime"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(mime_from_url)
        .unwrap_or_else(|| "image/png".into());

    let name = image
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("image")
        .to_string();

    Some((name, mime, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn request(id: &str, session_id: &str, message: &str) -> WaitRequest {
        WaitRequest {
            execution_report: None,
            decision: None,
            request_id: id.into(),
            session_id: session_id.into(),
            composer_id: Some(format!("composer-{id}")),
            message: message.into(),
            prompt: message.into(),
            title: None,
            followups: vec!["next".into()],
            images: Vec::new(),
            deadline_ms: 0,
            progress_total_ms: 0,
            mcp_client: None,
            grok_session_id: None,
            tool_call_id: None,
        }
    }

    #[test]
    fn grok_cli_disconnect_still_names_the_session_after_it_started_replying() {
        let state = WaitState::default();
        state.register_connection("c1".into(), Some("C:/proj".into()), Some(42));
        let mut req = request("r1", "mcp-7-1", "方案已定");
        req.mcp_client = Some("grok".into());
        state.enqueue_in_workspace(req, Some("c1".into()), None, None);
        state.start_replying_from_user("mcp-7-1", "mcp-7-1");
        let gone = state.disconnect_client("c1");
        assert!(gone.grok);
        assert_eq!(gone.pid, Some(42));
        assert!(gone.sessions.iter().any(|id| id == "mcp-7-1"));
        assert!(state.is_replying("mcp-7-1"));
        state.abort_session_waits("mcp-7-1");
        assert!(!state.is_replying("mcp-7-1"));
    }

    #[test]
    fn parking_a_live_grok_connection_keeps_waiting_user_until_the_same_wait_returns() {
        let state = WaitState::default();
        state.register_connection("c1".into(), Some("C:/proj".into()), Some(42));
        let mut req = request("r1", "mcp-7-1", "方案已定");
        req.mcp_client = Some("grok".into());
        let (tx, _rx) = mpsc::channel();
        state.enqueue_in_workspace(req, Some("c1".into()), Some(tx), None);
        let gone = state.park_client("c1");
        assert!(gone.grok);
        assert_eq!(gone.removed_waits, 0);
        let snap = state.snapshot(Some("mcp-7-1"));
        assert_eq!(snap["queueLength"], 1);
        assert_eq!(
            snap["sessionRuntimeStatuses"]["mcp-7-1"]["label"],
            "等待回复"
        );

        state.register_connection("c2".into(), Some("C:/proj".into()), Some(42));
        let mut again = request("r2", "mcp-7-1", "方案已定");
        again.mcp_client = Some("grok".into());
        let (tx2, rx2) = mpsc::channel();
        assert!(state.adopt_renewal(&again, "c2", tx2).is_some());
        assert_eq!(state.snapshot(Some("mcp-7-1"))["queueLength"], 1);
        assert!(state.connection_grok_pid("c2").0, "接回的连接也要算 Grok");
        assert!(state
            .resolve_front("mcp-7-1", "下一句".into(), Vec::new())
            .is_some());
        match rx2.recv_timeout(Duration::from_secs(1)) {
            Ok(BridgeReply::Resolve { text, .. }) => assert_eq!(text, "下一句"),
            other => panic!("reply did not reach the new channel: {other:?}"),
        }
    }

    #[test]
    fn claude_mcp_env_with_a_grok_session_id_is_still_grok() {
        let state = WaitState::default();
        state.register_connection("c1".into(), Some("C:/proj".into()), Some(7));
        let mut req = request("r1", "mcp-9-1", "方案已定");
        req.mcp_client = Some("claude".into());
        req.grok_session_id = Some("01a14c97-cd7f-7493-9ab4-69d21221d676".into());
        state.enqueue_in_workspace(req, Some("c1".into()), None, None);
        let gone = state.disconnect_client("c1");
        assert!(gone.grok, "带 Grok 会话号的等待不能按 Claude 连接记账");
    }

    #[test]
    fn a_newer_claude_wait_replaces_the_pending_one() {
        let state = WaitState::default();
        let (old_tx, old_rx) = mpsc::channel();
        let (newer_tx, newer_rx) = mpsc::channel();
        let mut first = request("r1", "claude-1", "旧回答");
        first.mcp_client = Some("claude".into());
        state.enqueue(first, None, Some(old_tx));
        state.enqueue(request("r-cursor", "s-cursor", "还在"), None, None);
        let mut chatgpt = request("r2", "chatgpt-1", "ChatGPT 的回答");
        chatgpt.mcp_client = Some("chatgpt".into());
        state.enqueue(chatgpt, None, None);
        let mut newer = request("r3", "claude-1", "更新的回答");
        newer.mcp_client = Some("claude".into());
        state.enqueue(newer, None, Some(newer_tx));
        let claude = state.snapshot(Some("claude-1"));
        assert_eq!(claude["queueLength"], 3, "别的会话的等待还在全局队列里");
        assert_eq!(claude["sessionQueueCounts"]["claude-1"], 1);
        assert_eq!(claude["sessionQueueCounts"]["s-cursor"], 1);
        assert_eq!(claude["sessionQueueCounts"]["chatgpt-1"], 1);
        assert_eq!(claude["pendingWaits"].as_array().map(|rows| rows.len()), Some(1));
        assert_eq!(claude["front"]["requestId"], "r3");
        match old_rx.try_recv() {
            Ok(BridgeReply::Resolve { text, .. }) => {
                assert!(text.starts_with("__WAIT_SUPERSEDED__"), "{text}");
            }
            other => panic!("旧的 Claude 等待应被顶替: {other:?}"),
        }
        assert_eq!(
            state.resolve_front("claude-1", "用户的话".into(), Vec::new()),
            Some("r3".into())
        );
        match newer_rx.try_recv() {
            Ok(BridgeReply::Resolve { text, .. }) => assert_eq!(text, "用户的话"),
            other => panic!("最新一条应收到用户回复: {other:?}"),
        }
        let after = state.snapshot(None);
        assert_eq!(after["queueLength"], 2, "回掉 Claude 之后，Cursor 和 ChatGPT 还各留一条");
        assert_eq!(after["sessionQueueCounts"]["s-cursor"], 1);
        assert_eq!(after["sessionQueueCounts"]["chatgpt-1"], 1);
        assert!(after["sessionQueueCounts"].get("claude-1").is_none());
    }

    #[test]
    fn kiro_and_antigravity_waits_keep_only_the_latest_answer_and_skip_cursor_probes() {
        for engine in ["kiro", "antigravity"] {
            let state = WaitState::default();
            let id = format!("{engine}-one");
            let mut first = request("r-old", &id, "旧回答");
            first.mcp_client = Some(engine.into());
            state.enqueue(first, None, None);
            let mut next = request("r-new", &id, "新回答");
            next.mcp_client = Some(engine.into());
            state.enqueue(next, None, None);
            let snapshot = state.snapshot(Some(&id));
            assert_eq!(snapshot["sessionQueueCounts"][&id], 1);
            assert_eq!(snapshot["front"]["requestId"], "r-new");
            assert!(state.queued_waits()[0].grok, "external wait must skip Cursor's bubble probe");
        }
    }

    #[test]
    fn a_claude_connection_parks_without_counting_as_grok() {
        let state = WaitState::default();
        state.register_connection("c1".into(), Some("C:/proj".into()), Some(42));
        let mut req = request("r1", "mcp-8-1", "方案已定");
        req.mcp_client = Some("claude".into());
        req.composer_id = None;
        state.enqueue_in_workspace(req, Some("c1".into()), None, None);
        assert!(
            !state.connection_grok_pid("c1").0,
            "Claude 连接不能记成 Grok，否则进程退出会去停 Grok"
        );
        assert!(state.connection_should_park("c1"));
        let gone = state.park_client("c1");
        assert!(!gone.grok);
        assert_eq!(gone.removed_waits, 0);
        assert_eq!(state.snapshot(Some("mcp-8-1"))["queueLength"], 1);
    }

    #[test]
    fn renewal_replaces_followups_and_an_empty_resend_keeps_or_stays_empty() {
        let state = WaitState::default();
        let (tx, _rx) = mpsc::channel();
        let mut first = request("r1", "s1", "同一条");
        first.followups = vec!["继续".into()];
        state.enqueue(first, Some("c1".into()), Some(tx));

        let mut again = request("r2", "s1", "同一条");
        again.followups = vec!["换个做法".into()];
        let (tx2, _rx2) = mpsc::channel();
        let stamped = state.adopt_renewal(&again, "c2", tx2).expect("renew");
        assert_eq!(stamped, vec!["换个做法".to_string()]);
        assert_eq!(
            state.session_front_followups("s1"),
            vec!["换个做法".to_string()]
        );

        let mut blank = request("r3", "s1", "同一条");
        blank.followups.clear();
        let (tx3, _rx3) = mpsc::channel();
        let kept = state.adopt_renewal(&blank, "c3", tx3).expect("empty renew");
        assert_eq!(kept, vec!["换个做法".to_string()]);

        let (tx4, _rx4) = mpsc::channel();
        let mut bare = request("r4", "s2", "新的");
        bare.followups.clear();
        state.enqueue(bare, Some("c1".into()), Some(tx4));
        let mut renew = request("r5", "s2", "新的");
        renew.followups.clear();
        let (tx5, _rx5) = mpsc::channel();
        let empty = state.adopt_renewal(&renew, "c4", tx5).expect("empty renew");
        assert_eq!(empty, Vec::<String>::new());
        assert_eq!(state.session_front_followups("s2"), Vec::<String>::new());
    }

    #[test]
    fn a_reply_sent_while_the_grok_channel_is_down_is_delivered_on_reconnect() {
        let state = WaitState::default();
        state.register_connection("c1".into(), None, Some(42));
        let mut req = request("r1", "mcp-7-1", "方案已定");
        req.mcp_client = Some("grok".into());
        let (tx, _rx) = mpsc::channel();
        state.enqueue_in_workspace(req, Some("c1".into()), Some(tx), None);
        state.park_client("c1");
        assert!(state
            .resolve_front("mcp-7-1", "用户的话".into(), Vec::new())
            .is_some());
        assert_eq!(
            state.snapshot(Some("mcp-7-1"))["sessionRuntimeStatuses"]["mcp-7-1"]["status"],
            "replying"
        );
        assert_eq!(state.snapshot(Some("mcp-7-1"))["queueLength"], 0);

        let mut again = request("r2", "mcp-7-1", "方案已定");
        again.mcp_client = Some("grok".into());
        let (tx2, rx2) = mpsc::channel();
        assert!(state.adopt_renewal(&again, "c2", tx2).is_some());
        match rx2.recv_timeout(Duration::from_secs(1)) {
            Ok(BridgeReply::Resolve { text, .. }) => assert_eq!(text, "用户的话"),
            other => panic!("held reply was not delivered: {other:?}"),
        }
        assert_eq!(state.snapshot(Some("mcp-7-1"))["queueLength"], 0);
    }

    #[test]
    fn a_parked_grok_wait_leaves_the_queue_after_the_reconnect_window() {
        let state = WaitState::default();
        state.register_connection("c1".into(), None, Some(42));
        let mut req = request("r1", "mcp-7-1", "方案已定");
        req.mcp_client = Some("grok".into());
        state.enqueue_in_workspace(req, Some("c1".into()), None, None);
        state.park_client("c1");
        let tick = state.tick(now_ms() + GROK_PARK_MS + 1);
        assert!(
            tick.expired.iter().any(|(session, _)| session == "mcp-7-1"),
            "{:?}",
            tick.expired
        );
        assert_eq!(state.snapshot(Some("mcp-7-1"))["queueLength"], 0);
        assert!(state.snapshot(Some("mcp-7-1"))["sessionRuntimeStatuses"]["mcp-7-1"].is_null());
    }

    #[test]
    fn markdown_body_embeds_bare_base64_like_the_composer() {
        let images = vec![json!({
            "name": "shot.png",
            "mimeType": "image/png",
            "data": "QUJD"
        })];
        assert_eq!(
            markdown_body_with_images("看这张", &images),
            "![shot.png](data:image/png;base64,QUJD)\n\n看这张"
        );
    }

    #[test]
    fn markdown_body_accepts_mcp_image_paths_and_path_objects() {
        let path = std::env::temp_dir().join(format!("{}.png",crate::store::gen_id("linger-output-image-")));
        std::fs::write(&path,b"image-bytes").unwrap();
        let image = load_cursor_image(path.to_str().unwrap()).unwrap();
        let expected = markdown_body_with_images("正文",&[image]);
        for entry in [json!(path),json!({"path":path})] {
            assert_eq!(markdown_body_with_images("正文",&[entry]),expected);
        }
        assert_eq!(markdown_body_with_images("",&[json!({"path":"missing.png","data":"QUJD","name":"stored.png"})]),
            "![stored.png](data:image/png;base64,QUJD)\n\n");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn markdown_body_unwraps_a_data_url_instead_of_nesting_it() {
        let images = vec![json!({
            "name": "a.jpg",
            "data": "data:image/jpeg;base64,REVG"
        })];
        assert_eq!(
            markdown_body_with_images("", &images),
            "![a.jpg](data:image/jpeg;base64,REVG)\n\n"
        );
    }

    #[test]
    fn markdown_body_skips_entries_without_data_and_leaves_plain_text_alone() {
        let mixed = vec![
            json!({ "mimeType": "image/gif" }),
            json!({ "data": "  " }),
            json!({ "name": "ok", "mimeType": "image/png", "data": "QUJD" }),
        ];
        assert_eq!(
            markdown_body_with_images("正文", &mixed),
            "![ok](data:image/png;base64,QUJD)\n\n正文"
        );
        assert_eq!(markdown_body_with_images("纯文字", &[]), "纯文字");
    }

    #[test]
    fn markdown_body_strips_whitespace_inside_base64() {
        let images = vec![json!({
            "data": "data:image/png;base64,QUJ\nD"
        })];
        assert_eq!(
            markdown_body_with_images("x", &images),
            "![image](data:image/png;base64,QUJD)\n\nx"
        );
    }

    #[test]
    fn split_embedded_images_roundtrips_the_composer_markdown() {
        let images = vec![json!({
            "name": "shot.png",
            "mimeType": "image/png",
            "data": "QUJD"
        })];
        let body = markdown_body_with_images("看这张", &images);
        let (text, back) = split_embedded_images(&body);
        assert_eq!(text, "看这张");
        assert_eq!(back[0]["data"], "QUJD");
        assert_eq!(back[0]["mimeType"], "image/png");
        assert_eq!(back[0]["name"], "shot.png");
        assert_eq!(markdown_body_with_images(&text, &back), body);
        let (only_text, none) = split_embedded_images("纯文字");
        assert_eq!(only_text, "纯文字");
        assert!(none.is_empty());
    }

    #[test]
    fn plain_user_text_drops_embedded_image_lines() {
        assert_eq!(plain_user_text("看这张"), "看这张");
        assert_eq!(
            plain_user_text("![shot.png](data:image/png;base64,QUJD)\n\n看这张"),
            "看这张"
        );
        assert_eq!(plain_user_text("![a](data:image/png;base64,QUJD)\n\n"), "");
        assert!(has_embedded_images(
            "![shot.png](data:image/png;base64,QUJD)\n\n看这张"
        ));
        assert!(!has_embedded_images("看这张"));
    }

    #[test]
    fn load_cursor_image_reads_a_raster_file_and_skips_bad_ones() {
        let dir = std::env::temp_dir().join(format!(
            "linger-cursor-image-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.png");
        std::fs::write(&png, b"foobar").unwrap();
        let loaded = load_cursor_image(&png.to_string_lossy()).expect("png");
        assert_eq!(loaded["name"], "shot.png");
        assert_eq!(loaded["mimeType"], "image/png");
        assert_eq!(loaded["data"], "Zm9vYmFy");

        let txt = dir.join("note.txt");
        std::fs::write(&txt, b"hello").unwrap();
        assert!(load_cursor_image(&txt.to_string_lossy()).is_none());
        assert!(load_cursor_image("").is_none());
        assert!(load_cursor_image(&dir.join("missing.png").to_string_lossy()).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 桌面的「当前工作区」跟着**刚发来等待**的那个窗口走。
    ///
    /// 每个 Cursor 窗口一个 MCP 进程，且进程一起来就挂保活连接。靠 hello 后来者覆盖的话，
    /// 工作区显示会随最近一次（重）连在几个窗口之间乱跳，跟用户正在哪个窗口说话无关。
    #[test]
    fn bridge_cwd_follows_the_window_that_just_asked() {
        let state = WaitState::default();

        // bridge 先 register（此时还不知道 cwd），收到 bridgeHello 才 update。
        state.register_connection("c-alpha".into(), None, None);
        state.update_connection("c-alpha", Some("C:/ws/alpha".into()), Some(1), None);
        assert_eq!(
            state.bridge_cwd().as_deref(),
            Some("C:/ws/alpha"),
            "第一个 hello 应当把工作区填上，等待还没来时也有得显示"
        );

        state.register_connection("c-beta".into(), None, None);
        state.update_connection("c-beta", Some("C:/ws/beta".into()), Some(2), None);
        assert_eq!(
            state.bridge_cwd().as_deref(),
            Some("C:/ws/alpha"),
            "另一个窗口的保活连接不该把工作区抢走"
        );

        state.enqueue(
            request("r-1", "s-beta", "问题"),
            Some("c-beta".into()),
            None,
        );
        assert_eq!(
            state.bridge_cwd().as_deref(),
            Some("C:/ws/beta"),
            "beta 窗口发来等待，工作区就该跟过去"
        );

        state.enqueue(
            request("r-2", "s-alpha", "问题"),
            Some("c-alpha".into()),
            None,
        );
        assert_eq!(state.bridge_cwd().as_deref(), Some("C:/ws/alpha"));
    }

    /// 两条连接各报各的工作区，互不串味——这是「给会话盖对章」的前提。
    #[test]
    fn each_connection_carries_its_own_workspace() {
        let state = WaitState::default();
        state.register_connection("c-alpha".into(), None, None);
        state.register_connection("c-beta".into(), None, None);
        assert_eq!(
            state.connection_workspace("c-alpha"),
            None,
            "hello 之前不知道"
        );

        state.update_connection(
            "c-alpha",
            Some("C:/ws/alpha".into()),
            Some(1),
            Some("C:/ws/alpha".into()),
        );
        // beta 报得出 cwd，但校验没通过（比如 MCP 回落到了 Cursor 自己的目录）。
        state.update_connection(
            "c-beta",
            Some("C:/program files/cursor".into()),
            Some(2),
            None,
        );

        assert_eq!(
            state.connection_workspace("c-alpha").as_deref(),
            Some("C:/ws/alpha")
        );
        assert_eq!(
            state.connection_workspace("c-beta"),
            None,
            "校验不过的 cwd 必须留空，不能拿它盖章"
        );
        assert_eq!(state.connection_workspace("nobody"), None);

        // front_workspace 报的是**入队时定下的**归属，不是现从连接上取的。
        state.enqueue_in_workspace(
            request("r1", "s-alpha", "one"),
            Some("c-alpha".into()),
            None,
            Some("C:/ws/alpha".into()),
        );
        state.enqueue_in_workspace(
            request("r2", "s-beta", "two"),
            Some("c-beta".into()),
            None,
            None,
        );
        assert_eq!(
            state.front_workspace("s-alpha").as_deref(),
            Some("C:/ws/alpha")
        );
        assert_eq!(state.front_workspace("s-beta"), None);
        assert_eq!(state.front_workspace("nobody"), None);

        // 权威归属按对话反查，与连接报的进程级 cwd 完全可以不同。这时必须以入队时
        // 定下的那个为准——跟着连接走的话，落盘盖的是 A、resolve 比的是 B，
        // 每一条真回复都会被判成跨项目投递。
        state.enqueue_in_workspace(
            request("r3", "s-authoritative", "three"),
            Some("c-beta".into()),
            None,
            Some("C:/ws/digest".into()),
        );
        assert_eq!(
            state.front_workspace("s-authoritative").as_deref(),
            Some("C:/ws/digest")
        );

        // 连接断掉之后不该再冒出一个工作区来。
        state.unregister_connection("c-alpha");
        assert_eq!(state.connection_workspace("c-alpha"), None);
    }

    #[test]
    fn queue_snapshot_update_cancel_and_resolve() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.enqueue(request("r2", "s1", "two"), None, None);

        let snap = state.snapshot(Some("s1"));
        assert_eq!(snap["queueLength"], 2);
        assert_eq!(snap["front"]["requestId"], "r1");
        assert_eq!(snap["pendingWaits"][1]["index"], 1);
        assert_eq!(snap["sessionQueueCounts"]["s1"], 2);
        assert_eq!(
            snap["sessionRuntimeStatuses"]["s1"]["status"],
            "waitingUser"
        );
        assert_eq!(
            snap["cursorComposerStatuses"]["s1"]["composerId"],
            "composer-r1"
        );

        assert!(state.update_message("s1", "r2", "edited".into()));
        let snap = state.snapshot(Some("s1"));
        assert_eq!(snap["pendingWaits"][1]["message"], "edited");

        assert!(state.cancel("s1", "r2", false));
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);

        assert_eq!(
            state.resolve_front("s1", "reply".into(), Vec::new()),
            Some("r1".into())
        );
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 0);
    }

    #[test]
    fn closed_reply_channel_rejects_input_instead_of_reporting_delivery() {
        let state = WaitState::default();
        let (tx, rx) = mpsc::channel();
        drop(rx);
        state.enqueue(request("closed-reply", "s1", "answer"), None, Some(tx));
        assert!(state.resolve_front("s1", "must remain unsent".into(), Vec::new()).is_none());
        assert!(!state.is_replying("s1"));
        assert!(!state.has_pending_for_session("s1"));
    }

    #[test]
    fn pending_request_ids_distinguishes_a_leftover_wait_from_a_fresh_reply() {
        // 用量甄别的正确性全压在这一条上。`resolve_front` 只摘队首，
        // 排着两条时 `has_pending_for_session` 从来不会翻成 false——
        // 谁要是拿那个 bool 判「回复到了没有」，就会在对面一个字都没回时判定已到达。
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.enqueue(request("r2", "s1", "two"), None, None);

        let before = state.pending_request_ids("s1");
        assert_eq!(before, vec!["r1".to_string(), "r2".to_string()]);

        state.resolve_front("s1", "探针".into(), Vec::new());
        let after_probe = state.pending_request_ids("s1");
        assert!(
            state.has_pending_for_session("s1"),
            "对照：那个 bool 此刻仍是 true，所以它判不出回复到没到"
        );
        assert!(
            after_probe.iter().all(|id| before.contains(id)),
            "剩下的都是探针之前就在的，不能算新回复"
        );

        // agent 真答完并重新挂上，才会出现集合之外的 id。
        state.enqueue(request("r3", "s1", "three"), None, None);
        assert!(state
            .pending_request_ids("s1")
            .iter()
            .any(|id| !before.contains(id)));

        // 别的会话一条都不带。r1 已经被 resolve 摘走，s1 名下是 r2 + r3。
        state.enqueue(request("r9", "other", "x"), None, None);
        assert_eq!(
            state.pending_request_ids("s1"),
            vec!["r2".to_string(), "r3".to_string()]
        );
        assert_eq!(state.pending_request_ids("other"), vec!["r9".to_string()]);
        assert!(state.pending_request_ids("nobody").is_empty());
    }

    #[test]
    fn front_never_leaks_another_sessions_wait() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);

        // 活动会话没有等待 -> front 必须为 null，否则 composer 会被点亮但
        // resolve_front("s2") 永远匹配不到。
        let snap = state.snapshot(Some("s2"));
        assert!(snap["front"].is_null());
        assert_eq!(snap["queueLength"], 1);
        assert!(state
            .resolve_front("s2", "reply".into(), Vec::new())
            .is_none());

        // 没有活动会话时同理。
        assert!(state.snapshot(None)["front"].is_null());

        // 活动会话自己的等待照常暴露。
        assert_eq!(state.snapshot(Some("s1"))["front"]["requestId"], "r1");
    }

    /// 列表帧没有活动会话，`front` 是 null。手机从「等待回复」点进来仍要立刻画出
    /// 等待条和推荐，所以每条会话的队首摘要得跟着每一帧走，而且不能带回复正文。
    #[test]
    fn session_fronts_travel_with_the_list_and_omit_the_reply_body() {
        let state = WaitState::default();
        let mut first = request("r1", "s1", "很长的回复正文不该进列表");
        first.deadline_ms = 60_000;
        first.followups = vec!["这样就可以".into(), "再核对一下".into()];
        state.enqueue(first, None, None);
        state.enqueue(request("r2", "s1", "第二条"), None, None);
        state.enqueue(request("r-other", "other", "别人的回复"), None, None);

        let listed = state.snapshot(None);
        assert!(
            listed["front"].is_null(),
            "列表上没有活动会话，front 仍是 null"
        );
        assert!(listed["pendingWaits"]
            .as_array()
            .expect("pendingWaits")
            .is_empty());
        let s1 = &listed["sessionFronts"]["s1"];
        assert_eq!(s1["requestId"], "r1", "摘要是队首，不是后一条");
        assert_eq!(s1["followups"][0], "这样就可以");
        assert_eq!(s1["pendingCount"], 2);
        assert!(s1["expiresAt"].as_i64().is_some());
        assert!(s1.get("message").is_none(), "列表摘要不带回复正文");
        assert!(s1.get("prompt").is_none());
        assert!(s1.get("images").is_none());
        assert_eq!(listed["sessionFronts"]["other"]["requestId"], "r-other");

        // 正在看另一条没有等待的会话时，front 仍不能串台，摘要表照旧全量。
        let elsewhere = state.snapshot(Some("s2"));
        assert!(elsewhere["front"].is_null());
        assert_eq!(elsewhere["sessionFronts"]["s1"]["requestId"], "r1");
        assert_eq!(state.snapshot(Some("s1"))["front"]["requestId"], "r1");
    }

    /// pendingWaits 是「当前活动会话的等待链」，index 是会话内序号。
    ///
    /// 用全局队列 + 全局下标时，只要别的会话的等待排在前面，本会话的 front 就拿到
    /// index > 0，于是同时满足前端的「front」和「pending_tail = index > 0」两个条件，
    /// 同一条等待会既画在状态条上、又作为「等待排队中 #N」出现一次。
    #[test]
    fn pending_waits_are_scoped_to_active_session_with_per_session_index() {
        let state = WaitState::default();
        // 别的会话的等待占着全局队首。
        state.enqueue(request("r-other", "other", "other"), None, None);
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.enqueue(request("r2", "s1", "two"), None, None);

        let snap = state.snapshot(Some("s1"));
        let pending = snap["pendingWaits"].as_array().expect("pendingWaits");
        assert_eq!(pending.len(), 2, "别的会话的等待不能漏进来");
        assert_eq!(pending[0]["requestId"], "r1");
        assert_eq!(pending[0]["index"], 0);
        assert_eq!(pending[1]["requestId"], "r2");
        assert_eq!(pending[1]["index"], 1);

        // front = 本会话链首，index 必须是 0，否则会被 pending_tail 重复渲染。
        assert_eq!(snap["front"]["requestId"], "r1");
        assert_eq!(snap["front"]["index"], 0);

        // queueLength 与三张按会话索引的表仍是全局视角。
        assert_eq!(snap["queueLength"], 3);
        assert_eq!(snap["sessionQueueCounts"]["s1"], 2);
        assert_eq!(snap["sessionQueueCounts"]["other"], 1);
        assert_eq!(
            snap["sessionRuntimeStatuses"]["other"]["status"],
            "waitingUser"
        );

        // 没有活动会话时 pendingWaits 必须为空（否则 composer 会画出别人的队列）。
        assert!(state.snapshot(None)["pendingWaits"]
            .as_array()
            .expect("pendingWaits")
            .is_empty());
    }

    /// 本轮要修的那件事：用户一发送，侧栏立刻显示「离线」。
    ///
    /// 「在线」的定义是 `sessionRuntimeStatuses` 里有这条会话，而 `resolve_front`
    /// 把等待摘掉之后表里就没它了。补上 `replying` 这一档，那段时间才有话可说。
    #[test]
    fn resolving_puts_the_session_into_replying_instead_of_dropping_it_offline() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        let snap = state.snapshot(Some("s1"));
        assert_eq!(
            snap["sessionRuntimeStatuses"]["s1"]["status"],
            "waitingUser"
        );
        // `label` 是侧栏的可见文案，三档得是同一种语言。
        assert_eq!(snap["sessionRuntimeStatuses"]["s1"]["label"], "等待回复");

        state.resolve_front("s1", "回复".into(), Vec::new());
        let snap = state.snapshot(Some("s1"));
        assert!(snap["front"].is_null(), "等待确实被摘走了");
        assert_eq!(snap["queueLength"], 0);
        assert_eq!(
            snap["sessionRuntimeStatuses"]["s1"]["status"], "replying",
            "agent 正拿着回复干活，这时候说「离线」是错的"
        );
        assert_eq!(snap["sessionRuntimeStatuses"]["s1"]["label"], "回复中");
        // 回复中的条目要带 composerId：手机端靠它在回复中订镜像。
        assert_eq!(
            snap["sessionRuntimeStatuses"]["s1"]["composerId"], "composer-r1",
            "replying 条目应带出 WaitEntry 上的 composerId"
        );

        // 别的会话不受影响。
        assert!(snap["sessionRuntimeStatuses"]["s2"].is_null());

        // 钉号会话：等待不带 composerId，但会话 id 本身就是 composerId（UUID）→ 兜底带出。
        // 必须在临时号入队之前取快照：minted 等待会摘掉全库仅剩的那条回复中 UUID。
        let uuid = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let mut pinned = request("r2", uuid, "two");
        pinned.composer_id = None;
        state.enqueue(pinned, None, None);
        state.resolve_front(uuid, "回复".into(), Vec::new());
        let snap = state.snapshot(None);
        assert_eq!(
            snap["sessionRuntimeStatuses"][uuid]["composerId"], uuid,
            "钉号会话：等待不带 composerId，会话 id 本身是 UUID → 兜底带出"
        );

        // 老式 `mcp-…` 会话什么都不像，保持 null。
        let mut legacy = request("r3", "mcp-42-1", "three");
        legacy.composer_id = None;
        state.enqueue(legacy, None, None);
        assert!(
            !state.is_replying(uuid),
            "临时号入队后，全库仅剩的回复中 UUID 应被摘掉"
        );
        state.resolve_front("mcp-42-1", "回复".into(), Vec::new());
        let snap = state.snapshot(None);
        assert!(snap["sessionRuntimeStatuses"]["mcp-42-1"]["composerId"].is_null());
    }

    /// Grok 会话号是 UUID。resolve 若把它当成 Cursor composerId 留下，
    /// 状态轮询问 `composer.getStatus` 会得到 false，回复中一两秒就被收掉。
    #[test]
    fn resolving_a_grok_wait_does_not_keep_the_session_uuid_as_a_cursor_probe() {
        let state = WaitState::default();
        let mut req = request("r1", "mcp-7-1", "ask");
        req.mcp_client = Some("grok".into());
        req.composer_id = Some("01a1074f-a688-7103-9568-62d1a42b5cc0".into());
        req.grok_session_id = Some("01a1074f-a688-7103-9568-62d1a42b5cc0".into());
        let (tx, _rx) = mpsc::channel();
        state.enqueue(req, None, Some(tx));
        assert!(state
            .resolve_front("mcp-7-1", "修复".into(), Vec::new())
            .is_some());
        assert!(state.is_replying("mcp-7-1"));
        let snap = state.snapshot(Some("mcp-7-1"));
        assert_eq!(
            snap["sessionRuntimeStatuses"]["mcp-7-1"]["status"],
            "replying"
        );
        assert!(
            snap["sessionRuntimeStatuses"]["mcp-7-1"]["composerId"].is_null(),
            "Grok 会话号不能进 Cursor 探针，否则回复中会被立刻收掉"
        );
        assert_eq!(state.replying_targets(), vec![("mcp-7-1".into(), None)],);
    }

    /// agent 答完再挂一条等待 = 回到「等用户」。这是「回复中」最主要的出口，
    /// 正常路径根本走不到那几条超时线。
    #[test]
    fn a_new_wait_ends_replying() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        assert_eq!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["status"],
            "replying"
        );

        state.enqueue(request("r2", "s1", "two"), None, None);
        let snap = state.snapshot(Some("s1"));
        assert_eq!(
            snap["sessionRuntimeStatuses"]["s1"]["status"], "waitingUser",
            "有等待时必须以 waitingUser 为准，那才是用户能动手的状态"
        );
        assert_eq!(snap["front"]["requestId"], "r2");
        // 光看快照钉不住这条：队列优先级会把没清干净的 `replying` 盖住。
        // 真正的证据是标记本身没了——不然探针会继续白探，而这条等待一旦被撤掉，
        // 侧栏就会露出一个早该消失的「回复中」。
        assert!(
            state.replying_targets().is_empty(),
            "新等待到达就该把回复中标记清掉，而不是让快照把它盖住"
        );
        state.cancel("s1", "r2", false);
        assert!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null(),
            "等待被撤掉后不该露出残留的回复中"
        );
    }

    /// 用户在 Cursor 里直接推进对话时，linger 这边既没有等待也没有 replying，
    /// 侧栏于是说「离线」——而过程镜像正一行行往外滚。探针看到对话在动就该点亮。
    #[test]
    fn a_conversation_that_moves_on_its_own_stops_showing_as_offline() {
        let state = WaitState::default();
        assert!(
            state.snapshot(Some("composer-uuid"))["sessionRuntimeStatuses"]["composer-uuid"]
                .is_null(),
            "还没有任何动静，本来就该是离线"
        );

        assert!(state.note_composer_activity("composer-uuid", "composer-uuid", 1_000));
        let snap = state.snapshot(Some("composer-uuid"));
        assert_eq!(
            snap["sessionRuntimeStatuses"]["composer-uuid"]["status"],
            "replying"
        );
        assert_eq!(
            snap["sessionRuntimeStatuses"]["composer-uuid"]["label"],
            "回复中"
        );
        // 点亮之后交给既有的探针那条路续命，别重复点。
        assert!(!state.note_composer_activity("composer-uuid", "composer-uuid", 2_000));
    }

    /// 队列里有等待时以「等待回复」为准——那才是用户能动手的状态。
    #[test]
    fn a_queued_wait_outranks_a_moving_composer() {
        let state = WaitState::default();
        state.enqueue(request("r1", "composer-uuid", "one"), None, None);

        assert!(!state.note_composer_activity("composer-uuid", "composer-uuid", 1_000));
        assert_eq!(
            state.snapshot(Some("composer-uuid"))["sessionRuntimeStatuses"]["composer-uuid"]
                ["status"],
            "waitingUser"
        );
        assert!(
            state.replying_targets().is_empty(),
            "别在有等待的会话上留一个迟早要冒头的回复中标记"
        );
    }

    #[test]
    fn completed_turn_cutoff_preserves_newer_reply_and_activity() {
        let state = WaitState::default();
        let id = "chatgpt-terminal-cutoff";
        state.start_replying_from_user(id, id);
        let since = state.snapshot(Some(id))["sessionRuntimeStatuses"][id]["since"].as_i64().unwrap();
        assert!(!state.end_replying_before(id, since - 1));
        assert!(state.is_replying(id));
        assert!(state.grok_send_should_queue(id));
        assert!(state.end_replying_before(id, since));
        assert!(!state.is_replying(id));
        assert!(!state.grok_send_should_queue(id));
        assert!(state.note_external_activity(id, since + 60_000));
        assert!(!state.end_replying_before(id, since));
        assert!(state.is_replying(id));
    }

    /// Grok CLI 在终端里接着干活时，侧栏不能停在离线。没有 composerId 可探。
    #[test]
    fn grok_file_activity_lights_replying_without_a_composer_id() {
        let state = WaitState::default();
        assert!(state.note_external_activity("mcp-9-1", 1_000));
        let snap = state.snapshot(Some("mcp-9-1"));
        assert_eq!(
            snap["sessionRuntimeStatuses"]["mcp-9-1"]["status"],
            "replying"
        );
        assert_eq!(snap["sessionRuntimeStatuses"]["mcp-9-1"]["label"], "回复中");
        assert!(snap["sessionRuntimeStatuses"]["mcp-9-1"]["composerId"].is_null());
        assert!(!state.note_external_activity("mcp-9-1", 2_000));
        assert_eq!(
            state.snapshot(Some("mcp-9-1"))["sessionRuntimeStatuses"]["mcp-9-1"]["since"],
            json!(1_000),
            "续写不能把天花板的起点往后推"
        );

        state.enqueue(request("r1", "mcp-9-1", "在等你"), None, None);
        assert!(!state.note_external_activity("mcp-9-1", 3_000));
        assert_eq!(
            state.snapshot(Some("mcp-9-1"))["sessionRuntimeStatuses"]["mcp-9-1"]["status"],
            "waitingUser"
        );
    }

    /// 文件还在写时，「回复中」被静默收掉也不能把下一句写进聊天。
    /// 明确停止则清掉这份保护，下一句可以开新一轮。
    #[test]
    fn grok_file_activity_keeps_the_send_queued_after_a_silent_clear() {
        let state = WaitState::default();
        let now = now_ms();
        assert!(state.note_external_activity("mcp-9-2", now));
        assert!(state.grok_send_should_queue("mcp-9-2"));
        assert!(state.note_pulse("mcp-9-2", Pulse::Aborted, now));
        assert!(!state.is_replying("mcp-9-2"));
        assert!(
            state.grok_send_should_queue("mcp-9-2"),
            "静默收掉回复中之后，刚写过的文件仍要把发送留在队列"
        );
        assert!(state.note_external_activity("mcp-9-2", now));
        assert!(state.end_replying_at("mcp-9-2", now));
        assert!(
            !state.grok_send_should_queue("mcp-9-2"),
            "明确停止后要能开新一轮"
        );
        assert!(
            !state.note_external_activity("mcp-9-2", now),
            "冷却内的收尾不能重亮"
        );
        assert!(
            !state.grok_send_should_queue("mcp-9-2"),
            "明确停止后的收尾不能把发送关进队列"
        );
    }

    /// 答复已经出现在聊天里，等待工具还开着，但 MCP 还没把等待送进队列。
    /// 过了文件活动窗口、prompt 也返回了，下一句仍然要进待发队列。
    #[test]
    fn open_model_wait_keeps_the_send_queued_until_it_lands_or_closes() {
        let state = WaitState::default();
        assert!(state.note_model_wait_open("mcp-9-3"));
        assert!(!state.note_model_wait_open("mcp-9-3"));
        assert!(state.grok_send_should_queue("mcp-9-3"));
        assert!(!state.end_replying("mcp-9-3"));
        assert!(
            state.grok_send_should_queue("mcp-9-3"),
            "prompt 返回但等待工具还开着，发送仍进队列"
        );
        assert_eq!(
            state.snapshot(Some("mcp-9-3"))["sessionRuntimeStatuses"]["mcp-9-3"]["status"],
            "replying"
        );

        state.enqueue(request("r-open", "mcp-9-3", "在等你"), None, None);
        assert!(
            !state.grok_send_should_queue("mcp-9-3"),
            "等待挂上之后，这一句要进这条等待"
        );
        assert!(state
            .resolve_front("mcp-9-3", "好".into(), Vec::new())
            .is_some());
        assert!(state.end_replying("mcp-9-3"));
        assert!(
            !state.grok_send_should_queue("mcp-9-3"),
            "等待接上过之后，空闲发送可以开新一轮"
        );

        assert!(state.note_model_wait_open("mcp-9-5"));
        assert!(state.note_model_wait_closed("mcp-9-5"));
        assert!(!state.grok_send_should_queue("mcp-9-5"));

        assert!(state.note_model_wait_open("mcp-9-6"));
        state.abort_session_waits("mcp-9-6");
        assert!(
            !state.grok_send_should_queue("mcp-9-6"),
            "点停止之后不能再把发送关进一个不会来的队列"
        );
    }

    /// 重启后文件末尾还开着等待，MCP 没再送进队列。重连窗口内仍是「回复中」；
    /// 过了窗口不再画，下一句可以开新一轮。窗口内的重复记录不把计时往后推。
    #[test]
    fn a_model_wait_that_never_reaches_the_queue_stops_showing_replying() {
        let state = WaitState::default();
        let opened = 1_000_i64;
        assert!(state.note_model_wait_open_at("mcp-9-7", opened));
        assert!(
            !state.note_model_wait_open_at("mcp-9-7", opened + 5_000),
            "窗口内再见到同一次等待，不能把 90 秒重新算起"
        );
        assert!(state.grok_send_should_queue_at("mcp-9-7", opened + 1_000));
        assert_eq!(
            state.snapshot_at(Some("mcp-9-7"), opened + 1_000)["sessionRuntimeStatuses"]["mcp-9-7"]
                ["status"],
            "replying"
        );

        let later = opened + GROK_PARK_MS;
        assert!(
            state.snapshot_at(Some("mcp-9-7"), later)["sessionRuntimeStatuses"]["mcp-9-7"]
                .is_null(),
            "重连窗口过了还没挂上，不再画回复中"
        );
        assert!(
            !state.grok_send_should_queue_at("mcp-9-7", later),
            "接不上的等待不能把下一句关进队列"
        );
        let tick = state.tick(later);
        assert!(
            tick.released.iter().any(|id| id == "mcp-9-7"),
            "{:?}",
            tick.released
        );
        assert!(tick.changed());
        assert!(state.snapshot(Some("mcp-9-7"))["sessionRuntimeStatuses"]["mcp-9-7"].is_null());

        assert!(state.note_model_wait_open_at("mcp-9-7", later));
        assert_eq!(
            state.snapshot_at(Some("mcp-9-7"), later + 1)["sessionRuntimeStatuses"]["mcp-9-7"]
                ["status"],
            "replying",
            "过期之后文件里又出现一次等待，重新计时"
        );
    }

    #[test]
    fn start_replying_from_user_does_not_store_a_minted_probe_target() {
        let state = WaitState::default();
        state.start_replying_from_user("mcp-1-1", "mcp-1-1");
        state.start_replying_from_user(
            "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        );
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        state.start_replying_from_user(uuid, uuid);
        let targets = state.replying_targets();
        assert!(targets.contains(&("mcp-1-1".to_string(), None)));
        assert!(targets.contains(&(
            "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string(),
            None
        )));
        assert!(targets.contains(&(uuid.to_string(), Some(uuid.to_string()))));
    }

    #[test]
    fn replying_file_comes_back_on_a_fresh_wait_state() {
        let dir = std::env::temp_dir().join(format!(
            "linger-replying-file-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("replying.json");
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let first = WaitState::default();
        first.enable_replying_persist(path.clone());
        first.start_replying_from_user(uuid, uuid);
        first.note_model_wait_open_at("mcp-park", now_ms() - 1_000);
        let live = HashSet::from([uuid.to_string(), "mcp-park".to_string(), "gone".to_string()]);
        let second = WaitState::default();
        second.enable_replying_persist(path);
        assert_eq!(second.restore_replying_file(&live), 2);
        assert_eq!(
            second.snapshot(Some(uuid))["sessionRuntimeStatuses"][uuid]["status"],
            "replying"
        );
        assert_eq!(
            second.snapshot(Some("mcp-park"))["sessionRuntimeStatuses"]["mcp-park"]["status"],
            "replying"
        );
        assert!(second.is_replying(uuid));
        assert!(!second.is_replying("mcp-park"));
        second.end_replying(uuid);
        second.note_model_wait_closed("mcp-park");
        let third = WaitState::default();
        third.enable_replying_persist(dir.join("replying.json"));
        assert_eq!(third.restore_replying_file(&live), 0);
        assert!(third.snapshot(Some(uuid))["sessionRuntimeStatuses"][uuid].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_expired_replying_file_row_is_not_restored() {
        let dir = std::env::temp_dir().join(format!(
            "linger-replying-expired-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("replying.json");
        let stale = serde_json::json!({
            "sessions": [{
                "id": "mcp-old",
                "since": 1,
                "replying": true
            }]
        });
        std::fs::write(&path, stale.to_string()).unwrap();
        let state = WaitState::default();
        state.enable_replying_persist(path);
        let live = HashSet::from(["mcp-old".to_string()]);
        assert_eq!(state.restore_replying_file(&live), 0);
        assert!(!state.is_replying("mcp-old"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_waiting_session_comes_back_as_waiting_not_replying() {
        let dir = std::env::temp_dir().join(format!(
            "linger-waiting-file-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("replying.json");
        let first = WaitState::default();
        first.enable_replying_persist(path.clone());
        let mut req = request("r-wait", "mcp-wait-1", "方案已经写好");
        req.mcp_client = Some("grok".into());
        first.enqueue_in_workspace(req, None, None, None);
        let live = HashSet::from(["mcp-wait-1".to_string()]);
        let second = WaitState::default();
        second.enable_replying_persist(path);
        assert_eq!(second.restore_waiting_file(&live), 1);
        let snap = second.snapshot(Some("mcp-wait-1"));
        assert_eq!(
            snap["sessionRuntimeStatuses"]["mcp-wait-1"]["status"], "waitingUser",
            "重启后应保持等待回复: {snap}"
        );
        assert_eq!(snap["front"]["parked"], json!(true));
        assert!(!second.is_replying("mcp-wait-1"));
        assert!(!second.pending_request_ids("mcp-wait-1").is_empty());
        assert!(second.resolve_front("mcp-wait-1", "好".into(), Vec::new()).is_some());
        let third = WaitState::default();
        third.enable_replying_persist(dir.join("replying.json"));
        assert_eq!(third.restore_waiting_file(&live), 0);
        assert!(third.restore_parked_wait("mcp-wait-1", "方案已经写好", true));
        assert!(!third.restore_parked_wait("mcp-wait-1", "另一句", true));
        assert_eq!(
            third.snapshot(Some("mcp-wait-1"))["sessionRuntimeStatuses"]["mcp-wait-1"]["status"],
            "waitingUser"
        );
        assert!(third.drop_parked_waits("mcp-wait-1"));
        assert!(third.snapshot(Some("mcp-wait-1"))["sessionRuntimeStatuses"]["mcp-wait-1"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restored_waits_keep_order_and_a_fresh_hard_cap() {
        let dir = std::env::temp_dir().join(format!(
            "linger-waiting-order-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("replying.json");
        let waits = dir.join("waits.json");
        let file = serde_json::json!({
            "waits": [
                {
                    "sessionId": "s-cursor",
                    "requestId": "a-second",
                    "message": "第二句",
                    "enqueuedAt": 200
                },
                {
                    "sessionId": "s-cursor",
                    "requestId": "z-first",
                    "message": "第一句",
                    "enqueuedAt": 1
                }
            ]
        });
        std::fs::write(&waits, file.to_string()).unwrap();
        let live = HashSet::from(["s-cursor".to_string()]);
        let state = WaitState::default();
        state.enable_replying_persist(path.clone());
        assert!(state.waiting_file_exists());
        assert_eq!(state.restore_waiting_file(&live), 2);
        assert_eq!(
            state.pending_request_ids("s-cursor"),
            vec!["z-first".to_string(), "a-second".to_string()]
        );
        assert_eq!(
            state.snapshot(Some("s-cursor"))["front"]["requestId"],
            "z-first"
        );
        let enqueued = state.snapshot(Some("s-cursor"))["front"]["enqueuedAt"]
            .as_i64()
            .expect("enqueuedAt");
        assert!(
            enqueued > 1_000_000_000_000,
            "硬上限不能沿用关机前的入队时间"
        );
        state.set_policy(WaitPolicy::from_settings(10.0, true, 1.0, 0.0, 120.0));
        let tick = state.tick(now_ms());
        assert!(
            tick.expired.is_empty(),
            "刚恢复的等待不能在第一拍被 120 分钟硬上限掐掉: {tick:?}"
        );
        assert!(state.has_pending_for_session("s-cursor"));
        let again = WaitState::default();
        again.enable_replying_persist(path);
        assert_eq!(again.restore_waiting_file(&live), 2);
        assert_eq!(
            again.pending_request_ids("s-cursor"),
            vec!["z-first".to_string(), "a-second".to_string()],
            "第二次启动仍要按原来的队列顺序，不能按 requestId 重排"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn waiting_read_identity_survives_process_restarts() {
        const CHILD_DIR: &str = "LINGER_TEST_WAIT_RESTART_DIR";
        if let Ok(dir) = std::env::var(CHILD_DIR) {
            let dir = std::path::PathBuf::from(dir);
            let state = WaitState::default();
            state.enable_replying_persist(dir.join("replying.json"));
            assert_eq!(state.restore_waiting_file(&HashSet::from(["s-restart".into()])), 1);
            state.set_policy(WaitPolicy::from_settings(10.0, true, 1.0, 0.0, 120.0));
            assert!(state.tick(now_ms()).expired.is_empty(), "恢复后超时窗口必须重新计时");
            std::fs::write(dir.join("snapshot.json"), state.snapshot(Some("s-restart")).to_string()).unwrap();
            return;
        }
        let dir = std::env::temp_dir().join(format!("linger-read-restart-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        // 旧版磁盘格式：轮次足够旧，可同时验证恢复时不能沿用它算硬超时。
        let original_since = now_ms() - 3 * 60 * 60 * 1000;
        let request_id = format!("mcp-wait-{original_since}-fixture");
        std::fs::write(dir.join("waits.json"), json!({"waits":[{
            "sessionId":"s-restart", "requestId":request_id, "message":"answer",
            "enqueuedAt":original_since + 2 * 60 * 60 * 1000
        }]}).to_string()).unwrap();
        let mut snapshots = Vec::new();
        for _ in 0..3 {
            let output = crate::commands::no_window_command(std::env::current_exe().unwrap())
                .args(["--exact", "wait::tests::waiting_read_identity_survives_process_restarts", "--nocapture"])
                .env(CHILD_DIR, &dir).output().unwrap();
            assert!(output.status.success(), "child restart failed: {} {}",
                String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            let snap: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("snapshot.json")).unwrap()).unwrap();
            assert_eq!(snap["sessionRuntimeStatuses"]["s-restart"]["since"], original_since,
                "同一回复每次重启后必须仍匹配手机已读台账");
            assert!(snap["front"]["enqueuedAt"].as_i64().unwrap() > original_since,
                "超时窗口仍要从本次进程恢复时重新开始");
            assert_eq!(snap["front"]["requestId"], request_id);
            snapshots.push(snap);
        }
        let fresh = WaitState::default();
        fresh.enqueue(request("r-new", "s-restart", "answer"), None, None);
        let fresh_snapshot = fresh.snapshot(Some("s-restart"));
        assert!(fresh_snapshot["sessionRuntimeStatuses"]["s-restart"]["since"].as_i64().unwrap() > original_since);
        if let Ok(output) = std::env::var("LINGER_TEST_WAIT_RESTART_OUTPUT") {
            std::fs::write(output, json!({"seen":{"s-restart":original_since},"restarts":snapshots,"fresh":fresh_snapshot}).to_string()).unwrap();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_wait_read_clock_fallback_does_not_guess_other_request_formats() {
        let now = now_ms();
        for request_id in ["r-custom", "mcp-wait-42", "mcp-wait-42-fixture", "mcp-wait-not-a-time-fixture"] {
            let row: PersistedWait = serde_json::from_value(json!({
                "sessionId":"s1", "requestId":request_id, "message":"answer", "enqueuedAt":123,
            })).unwrap();
            assert_eq!(parked_wait_from_saved(row, now, now).read_since, 123);
        }
        let row: PersistedWait = serde_json::from_value(json!({
            "sessionId":"s1", "requestId":format!("mcp-wait-{}-fixture", now - 1000),
            "message":"answer", "enqueuedAt":now, "readSince":456,
        })).unwrap();
        assert_eq!(parked_wait_from_saved(row, now, now).read_since, 456,
            "新格式已保存的轮次优先，不随下一次恢复改变");
    }

    #[test]
    fn a_live_wait_does_not_hide_the_rest_of_its_queue() {
        let dir = std::env::temp_dir().join(format!(
            "linger-waiting-live-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("replying.json");
        let waits = dir.join("waits.json");
        let file = serde_json::json!({
            "waits": [
                {
                    "sessionId": "s-cursor",
                    "requestId": "z-disk",
                    "message": "第一句",
                    "enqueuedAt": 100
                },
                {
                    "sessionId": "s-cursor",
                    "requestId": "a-second",
                    "message": "第二句",
                    "enqueuedAt": 200
                }
            ]
        });
        let live = HashSet::from(["s-cursor".to_string()]);
        let state = WaitState::default();
        state.enable_replying_persist(path);
        let (tx, rx) = mpsc::channel();
        state.enqueue(request("z-live", "s-cursor", "第一句"), None, Some(tx));
        // 入队会先把队列写进清单。桥先到、清单后读的情况，要在那之后再放上磁盘上的两条。
        std::fs::write(&waits, file.to_string()).unwrap();
        assert_eq!(state.restore_waiting_file(&live), 1);
        assert_eq!(
            state.pending_request_ids("s-cursor"),
            vec!["z-live".to_string(), "a-second".to_string()]
        );
        assert!(state
            .resolve_front("s-cursor", "好".into(), Vec::new())
            .is_some());
        assert!(
            rx.recv_timeout(Duration::from_millis(200)).is_ok(),
            "回复要落到已经接上的那条，而不是补回来的挂起条目"
        );
        assert_eq!(
            state.snapshot(Some("s-cursor"))["front"]["requestId"],
            "a-second"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn boot_restore_runs_once_and_a_broken_list_does_not_count() {
        let state = WaitState::default();
        assert!(
            !state.begin_boot_restore(),
            "还没接上清单路径时不能把名额占掉"
        );
        let dir = std::env::temp_dir().join(format!(
            "linger-boot-restore-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        state.enable_replying_persist(dir.join("replying.json"));
        let waits = dir.join("waits.json");
        std::fs::write(&waits, "{").unwrap();
        assert!(
            !state.waiting_file_exists(),
            "坏掉的清单不能挡住文件末尾的等待"
        );
        std::fs::write(&waits, r#"{"waits":[]}"#).unwrap();
        assert!(state.waiting_file_exists());
        assert!(state.begin_boot_restore());
        assert!(!state.begin_boot_restore());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restoring_replying_does_not_wipe_saved_waits() {
        let dir = std::env::temp_dir().join(format!(
            "linger-waiting-wipe-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("replying.json");
        let waits = dir.join("waits.json");
        std::fs::write(
            &waits,
            r#"{"waits":[{"sessionId":"mcp-wait-1","requestId":"r-wait","message":"方案已经写好","enqueuedAt":1}]}"#,
        )
        .unwrap();
        let live = HashSet::from(["mcp-wait-1".to_string()]);
        let state = WaitState::default();
        state.enable_replying_persist(path);
        assert!(state.begin_boot_restore());
        // 生产路径以前先恢复回复中。那次落盘队列还是空的，会把清单盖掉。
        assert_eq!(state.restore_replying_file(&live), 0);
        assert!(
            state.waiting_file_exists(),
            "空队列不能把还没读的 waits.json 写成空清单"
        );
        assert_eq!(state.restore_waiting_file(&live), 1);
        assert_eq!(
            state.snapshot(Some("mcp-wait-1"))["sessionRuntimeStatuses"]["mcp-wait-1"]["status"],
            "waitingUser"
        );
        assert!(state.resolve_front("mcp-wait-1", "好".into(), Vec::new()).is_some());
        let again = WaitState::default();
        again.enable_replying_persist(dir.join("replying.json"));
        assert_eq!(
            again.restore_waiting_file(&live),
            0,
            "用户已经回复之后，下一次启动不能把这条等待再挂回来"
        );
        let _ = std::fs::remove_dir_all(&dir);

        let broken_dir = std::env::temp_dir().join(format!(
            "linger-waiting-corrupt-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&broken_dir);
        std::fs::create_dir_all(&broken_dir).unwrap();
        let broken_waits = broken_dir.join("waits.json");
        std::fs::write(&broken_waits, "{").unwrap();
        let broken = WaitState::default();
        broken.enable_replying_persist(broken_dir.join("replying.json"));
        assert!(broken.begin_boot_restore());
        assert_eq!(broken.restore_replying_file(&live), 0);
        assert!(
            !broken.waiting_file_exists(),
            "解析不了的清单不能被空队列改写成空列表"
        );
        assert_eq!(broken.restore_waiting_file(&live), 0);
        assert!(!broken.waiting_file_exists());
        let _ = std::fs::remove_dir_all(&broken_dir);
    }

    #[test]
    fn a_parked_wait_is_marked_on_the_snapshot() {
        let state = WaitState::default();
        state.register_connection("c1".into(), None, Some(42));
        let mut req = request("r1", "mcp-7-4", "方案已定");
        req.mcp_client = Some("grok".into());
        state.enqueue_in_workspace(req, Some("c1".into()), None, None);
        assert_eq!(
            state.snapshot(Some("mcp-7-4"))["front"]["parked"],
            json!(false)
        );
        state.park_client("c1");
        assert_eq!(
            state.snapshot(Some("mcp-7-4"))["front"]["parked"],
            json!(true)
        );
        assert!(state.only_parked_waits("mcp-7-4"));
        assert!(!state.only_parked_waits("nobody"));
        assert!(
            !state.note_model_wait_open("mcp-7-4"),
            "挂起的等待不能再记成文件里的回复中"
        );
        assert!(
            !state.inflight_session_ids().iter().any(|id| id == "mcp-7-4"),
            "重启不该把这条挂起的等待当成还在回复而去订文件"
        );
        assert!(
            state.snapshot(Some("mcp-7-4"))["sessionQueueCounts"]
                .get("mcp-7-4")
                .is_none(),
            "挂起的等待不能触发待发队列冲刷"
        );
    }

    /// 谓词说停之后，Cursor 收尾的气泡还会晚几秒落库；它们是新 id，发现路径会拿来
    /// 重亮，2 秒后谓词再说停——侧栏闪一下。明确停止后的冷却窗口内发现路径不许重亮。
    #[test]
    fn an_explicit_stop_blocks_rediscovery_for_a_cooldown() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        let stopped = 1_000_000;
        assert!(state.note_running("s1", false, stopped));
        assert!(state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null());

        assert!(
            !state.note_composer_activity("s1", "composer-r1", stopped + 3_000),
            "刚叫停 3 秒，晚到的收尾气泡不能把它点回来"
        );
        assert!(state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null());
        assert!(
            !state.note_composer_activity(
                "s1",
                "composer-r1",
                stopped + REPLYING_RELIGHT_COOLDOWN_MS - 1
            ),
            "窗口最后一毫秒仍在冷却"
        );
        assert!(
            state.note_composer_activity(
                "s1",
                "composer-r1",
                stopped + REPLYING_RELIGHT_COOLDOWN_MS
            ),
            "冷却过了，真的又动起来就该亮"
        );
        assert_eq!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["status"],
            "replying"
        );

        // 库里推出来的中止（Aborted）**不**启动冷却：一条 error 工具可能只是模型的一次
        // 失败调用、对话还在跑，下一条气泡必须能在一拍内把它点回来。
        assert!(state.note_pulse("s1", Pulse::Aborted, stopped + 20_000));
        assert!(state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null());
        assert!(
            state.note_composer_activity("s1", "composer-r1", stopped + 21_000),
            "探针报的中止不是权威停止，新气泡当场重亮"
        );

        // 对已经离线的会话再说一次停，不该把冷却窗口续下去。
        assert!(state.note_running("s1", false, stopped + 30_000));
        assert!(!state.note_running("s1", false, stopped + 35_000));
        assert!(!state.note_composer_activity("s1", "composer-r1", stopped + 39_999));
        assert!(
            state.note_composer_activity("s1", "composer-r1", stopped + 40_000),
            "冷却从真正那次停止起算，重复的 false 不续窗口"
        );

        // 用户经 Linger 回复不受冷却管：那是明确的新一轮。
        assert!(state.note_running("s1", false, stopped + 50_000));
        state.enqueue(request("r2", "s1", "two"), None, None);
        assert!(state
            .resolve_front("s1", "再来".into(), Vec::new())
            .is_some());
        assert_eq!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["status"],
            "replying",
            "resolve 直接进回复中，冷却只管发现路径"
        );
    }

    /// 天花板收束不是明确停止：跑了 30 分钟还在冒新气泡的对话该立刻重新点亮，
    /// 不能被冷却窗口压住。
    #[test]
    fn the_ceiling_does_not_block_rediscovery() {
        let state = WaitState::default();
        assert!(state.note_composer_activity("composer-uuid", "composer-uuid", 0));
        assert_eq!(state.sweep_replying(REPLYING_MAX_MS).len(), 1);
        assert!(
            state.note_composer_activity("composer-uuid", "composer-uuid", REPLYING_MAX_MS + 1),
            "天花板之后一有新动静就该亮，没有冷却"
        );
    }

    /// 天花板是从 `since` 起算的。每拍都重置 `since` 的话，一个卡死的工具能把会话
    /// 永远钉在「回复中」——那正是天花板要拦的东西。
    #[test]
    fn re_noticing_activity_does_not_push_the_ceiling_away() {
        let state = WaitState::default();
        assert!(state.note_composer_activity("composer-uuid", "composer-uuid", 0));

        // 探针一路说「在动」，一直说到天花板之后。
        let mut now = 0;
        while now < REPLYING_MAX_MS {
            state.note_composer_activity("composer-uuid", "composer-uuid", now);
            state.note_pulse("composer-uuid", Pulse::Moved, now);
            assert!(state.sweep_replying(now).is_empty());
            now += 60_000;
        }
        state.note_pulse("composer-uuid", Pulse::Moved, now);
        assert_eq!(
            state.sweep_replying(now).len(),
            1,
            "撞到天花板就得放手，重新发现活动不能把它推走"
        );
    }

    /// 连接重试会让文件停写。prompt 还没返回时，天花板不能把侧栏收成离线。
    /// prompt 一返回，这条豁免就没了，原来的天花板照旧生效。点停止也不受它挡。
    #[test]
    fn an_open_prompt_is_not_swept_while_the_model_is_still_retrying() {
        let state = WaitState::default();
        state.start_replying_from_user("grok-retry", "grok-retry");
        state.note_prompt_open("grok-retry");
        assert!(
            state.sweep_replying(now_ms() + REPLYING_MAX_MS).is_empty(),
            "prompt 还开着，不能收成离线"
        );
        assert!(state.end_replying("grok-retry"), "点停止仍然立刻结束回复中");
        assert!(
            state.snapshot(Some("grok-retry"))["sessionRuntimeStatuses"]["grok-retry"].is_null()
        );

        state.note_prompt_closed("grok-retry");
        state.start_replying_from_user("grok-retry", "grok-retry");
        assert_eq!(
            state.sweep_replying(now_ms() + REPLYING_MAX_MS).len(),
            1,
            "prompt 返回之后，天花板照旧把没挂等待的回合收掉"
        );
    }

    /// 身份晚到时等待先挂在临时号上，认出真身后要能改键——不然用户在正确的窗口里
    /// 按发送会得到「当前没有可匹配的等待」。
    #[test]
    fn a_wait_can_be_rebound_to_the_conversation_it_turned_out_to_belong_to() {
        let state = WaitState::default();
        state.enqueue(request("r1", "mcp-42-1", "hi"), None, None);

        assert!(state.rebind_session("r1", "composer-uuid", None));
        assert_eq!(
            state.snapshot(Some("mcp-42-1"))["queueLength"],
            1,
            "队列总数不变，只是换了归属"
        );
        assert!(
            state.snapshot(Some("mcp-42-1"))["front"].is_null(),
            "旧号名下不该还看得到它"
        );
        assert_eq!(
            state.snapshot(Some("composer-uuid"))["front"]["requestId"],
            "r1"
        );
        // 改键之后用户在正确的窗口里回复，必须找得到这条等待。
        assert_eq!(
            state.resolve_front("composer-uuid", "answer".into(), Vec::new()),
            Some("r1".into())
        );

        // 已经不在队列里的（回复过 / 撤销过）改不动，也不该炸。
        assert!(!state.rebind_session("r1", "composer-uuid", None));
        assert!(!state.rebind_session("r-nobody", "composer-uuid", None));
    }

    /// 同一个临时号上并排两条等待时，只改了一条键就把账本整个搬走的话，
    /// 剩下那条的会话时长与续期次数会凭空清零。
    #[test]
    fn rebinding_one_of_two_waits_leaves_the_others_ledger_alone() {
        let state = WaitState::default();
        state.enqueue(request("r1", "mcp-42-1", "one"), None, None);
        state.enqueue(request("r2", "mcp-42-1", "two"), None, None);

        assert!(state.rebind_session("r1", "composer-uuid", None));
        assert!(
            !state.snapshot(Some("mcp-42-1"))["sessionMeta"].is_null(),
            "旧号名下还有一条等待，账本不能被搬走"
        );

        assert!(state.rebind_session("r2", "composer-uuid", None));
        assert!(
            state.snapshot(Some("mcp-42-1"))["sessionMeta"].is_null(),
            "最后一条也走了，旧号的账本才该收掉"
        );
    }

    #[test]
    fn rebinding_can_overwrite_the_wait_workspace() {
        let state = WaitState::default();
        state.enqueue_in_workspace(
            request("r1", "mcp-42-1", "hi"),
            None,
            None,
            Some("C:/ws/linger".into()),
        );
        assert_eq!(
            state.front_workspace("mcp-42-1").as_deref(),
            Some("C:/ws/linger")
        );

        assert!(state.rebind_session(
            "r1",
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            Some("E:/ws/real".into()),
        ));
        assert_eq!(
            state
                .front_workspace("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
                .as_deref(),
            Some("E:/ws/real")
        );
    }

    /// 会话被改绑之后，桥接发来的取消帧里还是它自己那个兜底号。只按会话查会查空，
    /// 于是那条等待再也撤不掉——队列里躺着一条幽灵等待，界面上却看不出任何异常。
    #[test]
    fn a_cancel_still_lands_after_the_session_got_rebound() {
        let state = WaitState::default();
        // 应用把它改绑到了反查出来的 composerId 上。
        state.enqueue(request("r1", "composer-uuid", "one"), None, None);

        // 桥接并不知道改绑这回事，用的还是自己发的号。
        assert!(
            state.cancel("mcp-29256-1", "r1", false),
            "认得出 requestId 就该撤掉，别让它变成幽灵等待"
        );
        assert_eq!(state.snapshot(Some("composer-uuid"))["queueLength"], 0);

        // 但不认识的 requestId 仍然不该撤掉任何东西。
        state.enqueue(request("r2", "composer-uuid", "two"), None, None);
        assert!(!state.cancel("mcp-29256-1", "r-nobody", false));
        assert_eq!(state.snapshot(Some("composer-uuid"))["queueLength"], 1);
    }

    /// 撤掉一条等待不等于有人在干活——`cancel` 不该点亮「回复中」。
    #[test]
    fn cancelling_a_wait_does_not_start_replying() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.cancel("s1", "r1", false);
        assert!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null(),
            "等待被撤掉了，没有人在回复"
        );
    }

    #[test]
    fn composer_id_comes_from_the_queued_wait() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        assert_eq!(
            state.composer_id_for_session("s1").as_deref(),
            Some("composer-r1")
        );
        assert!(state.composer_id_for_session("s2").is_none());
    }

    #[test]
    fn composer_id_comes_from_replying_after_resolve() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        assert_eq!(
            state.composer_id_for_session("s1").as_deref(),
            Some("composer-r1")
        );
    }

    #[test]
    fn composer_id_falls_back_to_a_session_id_that_looks_like_one() {
        let state = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        assert_eq!(state.composer_id_for_session(sid).as_deref(), Some(sid));
        assert!(
            state.composer_id_for_session("mcp-1234-1").is_none(),
            "老桥接号不是 composerId，不能拿去停别的对话"
        );
    }

    #[test]
    fn pick_replying_composer_needs_one_hit_or_the_active_session() {
        let a = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string();
        let b = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff".to_string();
        assert_eq!(WaitState::pick_replying_composer(&[], None), None);
        assert_eq!(
            WaitState::pick_replying_composer(std::slice::from_ref(&a), None).as_deref(),
            Some(a.as_str())
        );
        assert_eq!(
            WaitState::pick_replying_composer(&[a.clone(), b.clone()], None),
            None
        );
        assert_eq!(
            WaitState::pick_replying_composer(&[a.clone(), b.clone()], Some(&b)).as_deref(),
            Some(b.as_str())
        );
        assert_eq!(
            WaitState::pick_replying_composer(
                &[a, b],
                Some("cccccccc-dddd-eeee-ffff-000011112222")
            ),
            None
        );
    }

    #[test]
    fn replying_composer_ids_skip_minted_slots() {
        let state = WaitState::default();
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        state.start_replying_from_user(uuid, uuid);
        state.start_replying_from_user("mcp-1-1", "mcp-1-1");
        assert_eq!(state.replying_composer_ids(), vec![uuid.to_string()]);
    }

    #[test]
    fn recently_replying_is_remembered_for_fifteen_seconds() {
        let state = WaitState::default();
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        state.start_replying_from_user(uuid, uuid);
        let now = 1_000_000;
        assert!(state.end_replying_at(uuid, now));
        assert!(state.replying_composer_ids().is_empty());
        assert_eq!(
            state.recently_replying_composer_ids(now),
            vec![uuid.to_string()]
        );
        assert_eq!(
            state.attach_replying_composer_ids(now),
            vec![uuid.to_string()]
        );
        assert!(
            state
                .recently_replying_composer_ids(now + RECENTLY_REPLYING_MS)
                .is_empty(),
            "满 15 秒不再回贴"
        );
    }

    #[test]
    fn enqueueing_a_minted_wait_ends_the_only_remaining_replying_uuid() {
        let state = WaitState::default();
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        state.start_replying_from_user(uuid, uuid);
        assert!(state.is_replying(uuid));
        state.enqueue(request("r-landed", "mcp-9-5", "答完了"), None, None);
        assert!(
            !state.is_replying(uuid),
            "临时号入队后，全库仅剩的那条回复中 UUID 要摘掉"
        );
    }

    #[test]
    fn enqueueing_a_minted_wait_does_not_end_two_replying_uuids() {
        let state = WaitState::default();
        let a = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let b = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
        state.start_replying_from_user(a, a);
        state.start_replying_from_user(b, b);
        state.enqueue(request("r-amb", "mcp-9-6", "答完了"), None, None);
        assert!(state.is_replying(a), "两条回复中不猜，不摘");
        assert!(state.is_replying(b), "两条回复中不猜，不摘");
    }

    #[test]
    fn enqueueing_on_the_uuid_only_clears_that_session() {
        let state = WaitState::default();
        let uuid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let other = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
        state.start_replying_from_user(uuid, uuid);
        state.start_replying_from_user(other, other);
        state.enqueue(request("r-real", uuid, "答完了"), None, None);
        assert!(!state.is_replying(uuid));
        assert!(
            state.is_replying(other),
            "等待已经贴在 UUID 上入队，只清这一条"
        );
    }

    #[test]
    fn start_replying_from_user_ignores_the_stop_cooldown() {
        let state = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        state.enqueue(request("r1", sid, "hi"), None, None);
        state.resolve_front(sid, "回复".into(), Vec::new());
        assert!(state.is_replying(sid));
        state.end_replying(sid);
        assert!(!state.is_replying(sid));
        assert!(
            !state.note_composer_activity(sid, sid, now_ms()),
            "刚停的发现路径必须还在冷却里，否则本测验不到绕过"
        );
        state.start_replying_from_user(sid, sid);
        assert!(
            state.is_replying(sid),
            "用户续聊必须绕过停后冷却，立刻点亮回复中"
        );
        assert_eq!(
            state.snapshot(Some(sid))["sessionRuntimeStatuses"][sid]["status"],
            "replying"
        );
    }

    #[test]
    fn resume_stash_overwrites_and_end_replying_clears() {
        let state = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        state.stash_resume(sid, sid, "第一句", vec![]);
        state.stash_resume(sid, sid, "第二句", vec![]);
        assert!(state.has_resume(sid));
        let stash = state.take_resume(sid).expect("stash");
        assert_eq!(stash.text, "第二句");
        assert!(!state.has_resume(sid));
        state.stash_resume(sid, sid, "先清", vec![]);
        state.clear_resume(sid);
        assert!(!state.has_resume(sid));
        state.stash_resume(sid, sid, "还在", vec![]);
        state.start_replying_from_user(sid, sid);
        assert!(state.has_resume(sid), "点亮不该丢掉 stash");
        state.end_replying(sid);
        assert!(!state.has_resume(sid), "停掉回复中必须清 stash");
        state.stash_resume(sid, sid, "停后再收", vec![]);
        state.abort_session_waits(sid);
        assert!(!state.has_resume(sid), "点停止必须清 stash");
    }

    #[test]
    fn busy_session_ids_are_waiting_or_replying() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.start_replying_from_user("s2", "composer-s2");
        let mut ids = state.busy_session_ids();
        ids.sort();
        assert_eq!(ids, vec!["s1".to_string(), "s2".to_string()]);
        state.abort_session_waits("s1");
        assert_eq!(state.busy_session_ids(), vec!["s2".to_string()]);
        assert!(state.note_model_wait_open("mcp-9-8"));
        assert!(
            state.busy_session_ids().iter().any(|id| id == "mcp-9-8"),
            "文件里还开着的等待也算进行中，停全部才覆盖得到"
        );
    }

    #[test]
    fn abort_session_waits_silently_clears_waiting_user() {
        let state = WaitState::default();
        let (tx, rx) = mpsc::channel();
        state.enqueue(request("r1", "s1", "one"), None, Some(tx));
        state.enqueue(request("r2", "s2", "other"), None, None);
        assert_eq!(state.abort_session_waits("s1"), 1);
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);
        assert!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null(),
            "停止之后侧栏不该还写着等待回复"
        );
        assert_eq!(
            state.snapshot(Some("s2"))["sessionRuntimeStatuses"]["s2"]["status"],
            "waitingUser"
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(BridgeReply::Cancel {
                request_id,
                session_id,
                silent,
                ..
            }) if request_id == "r1" && session_id == "s1" && silent
        ));
    }

    #[test]
    fn explicit_stop_refuses_a_later_wait_until_the_user_sends() {
        let state = WaitState::default();
        state.enqueue(request("r-other", "s2", "other"), None, None);
        state.enqueue(request("r1", "mcp-9-1", "one"), None, None);
        assert_eq!(state.abort_session_waits("mcp-9-1"), 1);
        assert!(state.blocks_new_wait("mcp-9-1"));

        let (tx, rx) = mpsc::channel();
        assert!(
            state
                .enqueue(request("r2", "mcp-9-1", "again"), None, Some(tx))
                .is_null(),
            "停止之后再来的等待不得入队"
        );
        assert!(
            state
                .enqueue(request("r3", "mcp-9-1", "again-2"), None, None)
                .is_null(),
            "模型再试一次也不得入队"
        );
        assert!(
            !state.has_pending_for_session("mcp-9-1"),
            "侧栏不该再亮等待回复"
        );
        assert!(state.has_pending_for_session("s2"), "别的会话的等待要留着");
        assert!(state.snapshot(Some("mcp-9-1"))["sessionRuntimeStatuses"]["mcp-9-1"].is_null());
        match rx.try_recv() {
            Ok(BridgeReply::Cancel {
                request_id,
                session_id,
                silent,
                reason,
            }) => {
                assert_eq!(request_id, "r2");
                assert_eq!(session_id, "mcp-9-1");
                assert!(silent);
                assert_eq!(reason.as_deref(), Some(EXPLICIT_STOP_WAIT_REASON));
            }
            other => panic!("停止后再等应回带原因的取消: {other:?}"),
        }

        state.start_replying_from_user("mcp-9-1", "mcp-9-1");
        assert!(
            !state.blocks_new_wait("mcp-9-1"),
            "用户自己再发一句之后要放行"
        );
        assert!(state
            .enqueue(request("r4", "mcp-9-1", "after send"), None, None)
            .is_object());
        assert_eq!(
            state.snapshot(Some("mcp-9-1"))["sessionRuntimeStatuses"]["mcp-9-1"]["status"],
            "waitingUser"
        );
    }

    #[test]
    fn ending_a_turn_does_not_block_the_next_wait() {
        let state = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        state.start_replying_from_user(sid, sid);
        assert!(state.end_replying(sid));
        assert!(
            !state.blocks_new_wait(sid),
            "回合自然结束不是点停止，下一轮等待要能进来"
        );
        assert!(state
            .enqueue(request("r-done", sid, "done"), None, None)
            .is_object());
        assert!(state.has_pending_for_session(sid));
    }

    #[test]
    fn abort_session_waits_blocks_relight_during_cooldown() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.abort_session_waits("s1");
        assert!(
            !state.note_composer_activity("s1", "composer-r1", now_ms()),
            "刚停的这一轮收尾气泡不该把会话再点成回复中"
        );
    }

    /// 聊天框点中断之后，冷却过了也不许自己复活。文件还在写、Cursor 又冒出气泡，
    /// 都停在离线，直到用户自己再发一句。自然结束的回合不受这扇门管。
    #[test]
    fn an_explicit_user_stop_never_relights_after_the_cooldown() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        state.abort_session_waits("s1");
        assert!(state.blocks_new_wait("s1"));

        let later = now_ms() + REPLYING_RELIGHT_COOLDOWN_MS + 5_000;
        assert!(
            !state.note_composer_activity("s1", "composer-r1", later),
            "冷却过了，点过中断的会话也不能被气泡点回来"
        );
        assert!(
            !state.note_external_activity("s1", later),
            "冷却过了，文件继续写也不能点回来"
        );
        assert!(!state.note_model_wait_open("s1"));
        assert!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null(),
            "中断之后侧栏保持离线"
        );
        assert!(
            !state.grok_send_should_queue("s1"),
            "中断之后的收尾不能把下一句关进队列"
        );

        state.start_replying_from_user("s1", "composer-r1");
        assert!(!state.blocks_new_wait("s1"));
        assert!(state.end_replying("s1"));
        let after_natural = now_ms() + REPLYING_RELIGHT_COOLDOWN_MS + 1;
        assert!(
            state.note_composer_activity("s1", "composer-r1", after_natural),
            "用户再发过、回合又自然结束后，真的又动起来仍该亮"
        );
    }

    #[test]
    fn abort_opens_a_thirty_minute_background_resume_window() {
        let state = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        state.abort_session_waits(sid);
        let now = now_ms();
        assert!(
            state.should_suppress_background_resume(sid, now),
            "刚停过的会话要挡住后台收尾"
        );
        assert!(
            !state.should_suppress_background_resume(sid, now + BACKGROUND_RESUME_SUPPRESS_MS),
            "30 分钟之后不再挡"
        );
        assert!(state.can_fire_background_resume_stop(sid, now));
        state.mark_background_resume_stop(sid, now);
        assert!(
            !state.can_fire_background_resume_stop(sid, now),
            "刚再掐过一次，同一拍不连发"
        );
        assert!(!state
            .can_fire_background_resume_stop(sid, now + BACKGROUND_RESUME_STOP_INTERVAL_MS - 1));
        assert!(
            state.can_fire_background_resume_stop(sid, now + BACKGROUND_RESUME_STOP_INTERVAL_MS)
        );
    }

    #[test]
    fn abort_without_composer_id_leaves_resolution_empty_for_legacy_ids() {
        let state = WaitState::default();
        let mut blind = request("r1", "mcp-9-1", "one");
        blind.composer_id = None;
        state.enqueue(blind, None, None);
        assert!(
            state.composer_id_for_session("mcp-9-1").is_none(),
            "没收编 composerId 的老会话停不了"
        );
    }

    #[test]
    fn cursor_stop_clears_wait_after_we_saw_the_tool_loading() {
        let state = WaitState::default();
        let (tx, rx) = mpsc::channel();
        state.enqueue(request("r1", "s1", "在等这句"), None, Some(tx));
        assert!(!state.observe_cursor_tool(
            "r1",
            WaitToolFate::Loading {
                tool_call_id: "toolu_1".into()
            },
            1,
        ));
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);
        assert!(state.observe_cursor_tool(
            "r1",
            WaitToolFate::Aborted {
                tool_call_id: "toolu_1".into()
            },
            2,
        ));
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 0);
        assert!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null(),
            "Cursor 掐掉之后侧栏不该还写着等待回复"
        );
        assert!(matches!(
            rx.try_recv(),
            Ok(BridgeReply::Cancel {
                request_id,
                session_id,
                silent,
                ..
            }) if request_id == "r1" && session_id == "s1" && silent
        ));
    }

    #[test]
    fn a_still_loading_wait_is_not_cleared() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "在等这句"), None, None);
        assert!(!state.observe_cursor_tool(
            "r1",
            WaitToolFate::Loading {
                tool_call_id: "toolu_1".into()
            },
            1,
        ));
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);
        assert_eq!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["status"],
            "waitingUser"
        );
    }

    #[test]
    fn an_old_error_bubble_does_not_kill_a_fresh_wait() {
        let state = WaitState::default();
        let (tx, _rx) = mpsc::channel();
        state.enqueue(request("r1", "s1", "同一句话"), None, Some(tx));
        assert!(state.observe_cursor_tool(
            "r1",
            WaitToolFate::Aborted {
                tool_call_id: "toolu_old".into()
            },
            1,
        ));
        state.enqueue(request("r2", "s1", "同一句话"), None, None);
        assert!(
            !state.observe_cursor_tool(
                "r2",
                WaitToolFate::Aborted {
                    tool_call_id: "toolu_old".into()
                },
                2,
            ),
            "上一轮掐掉的同一条 error 气泡还在库里，不该把第二轮秒撤掉"
        );
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);
    }

    #[test]
    fn a_new_error_clears_wait_even_if_we_never_saw_it_loading() {
        let state = WaitState::default();
        let (tx, rx) = mpsc::channel();
        state.enqueue(request("r1", "s1", "在等这句"), None, Some(tx));
        assert!(
            state.observe_cursor_tool(
                "r1",
                WaitToolFate::Aborted {
                    tool_call_id: "toolu_1".into()
                },
                1,
            ),
            "第二次点停止时气泡常直接落成 error，不能再卡 12 秒"
        );
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 0);
        let frame = match rx.try_recv() {
            Ok(reply) => reply.to_frame(),
            other => panic!("应发出 waitCancel: {other:?}"),
        };
        assert_eq!(frame["type"], "waitCancel");
        assert_eq!(
            frame["payload"]["silent"], true,
            "Cursor 掐掉时 MCP 必须静默取消，不能回 isError 把模型叫醒"
        );
    }

    #[test]
    fn a_completed_wait_is_left_for_the_normal_reply_path() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "在等这句"), None, None);
        state.observe_cursor_tool(
            "r1",
            WaitToolFate::Loading {
                tool_call_id: "toolu_1".into(),
            },
            1,
        );
        assert!(!state.observe_cursor_tool("r1", WaitToolFate::Settled, 2));
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);
    }

    #[test]
    fn aborting_a_different_tool_call_does_not_clear_this_wait() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "同一句话"), None, None);
        state.observe_cursor_tool(
            "r1",
            WaitToolFate::Loading {
                tool_call_id: "toolu_new".into(),
            },
            1,
        );
        assert!(!state.observe_cursor_tool(
            "r1",
            WaitToolFate::Aborted {
                tool_call_id: "toolu_old".into()
            },
            2,
        ));
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);
    }

    /// 用户显式清空该会话的等待 = 这条链结束，「回复中」也要跟着没。
    #[test]
    fn clearing_a_session_clears_replying() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        state.clear_session("s1", false);
        assert!(state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null());

        state.enqueue(request("r2", "s2", "two"), None, None);
        state.resolve_front("s2", "回复".into(), Vec::new());
        state.clear_all(false);
        assert!(state.snapshot(Some("s2"))["sessionRuntimeStatuses"]["s2"].is_null());
    }

    /// 探针静默 / 探不到都不能收束——思考期库里必然静默。没有谓词说停就只走天花板。
    #[test]
    fn quiet_or_unavailable_never_ends_replying_before_the_ceiling() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        let since = state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["since"]
            .as_i64()
            .expect("since");

        state.note_pulse("s1", Pulse::Quiet, since + 1_000);
        assert!(
            state.sweep_replying(since + 5 * 60_000).is_empty(),
            "探针静默五分钟也不该收人"
        );
        state.note_pulse("s1", Pulse::Unavailable, since + 6 * 60_000);
        assert!(
            state.sweep_replying(since + 10 * 60_000).is_empty(),
            "探不到也不该收人"
        );
        assert_eq!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["status"],
            "replying"
        );

        let swept = state.sweep_replying(since + REPLYING_MAX_MS);
        assert_eq!(swept.len(), 1);
        assert_eq!(swept[0].0, "s1");
        assert!(state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null());
    }

    /// 谓词一直说在跑，就一直算在回复。明确说停当场离线，不再等宽限。
    #[test]
    fn a_false_predicate_ends_replying_immediately() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        let since = state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["since"]
            .as_i64()
            .expect("since");

        for minute in 1..=5 {
            let now = since + minute * 60_000;
            state.note_running("s1", true, now);
            assert!(
                state.sweep_replying(now).is_empty(),
                "第 {minute} 分钟还在跑，不能收"
            );
        }

        let stopped = since + 5 * 60_000;
        assert!(state.note_running("s1", false, stopped));
        assert!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null(),
            "谓词说停当场就该离线"
        );
        assert!(
            state.sweep_replying(stopped).is_empty(),
            "已经清过了，sweep 不该再摘一次"
        );
    }

    #[test]
    fn confirmed_long_running_turn_does_not_expire_at_thirty_minutes() {
        let state = WaitState::default();
        state.start_replying_from_user("long-running", "long-running");
        let since = state.snapshot(Some("long-running"))["sessionRuntimeStatuses"]["long-running"]["since"].as_i64().unwrap();
        for minute in 1..=180 {
            let now = since + minute * 60_000;
            state.note_running("long-running", true, now);
            assert!(state.sweep_replying(now).is_empty(), "fresh running confirmation at minute {minute} must keep the turn online");
            assert_eq!(state.snapshot(Some("long-running"))["sessionRuntimeStatuses"]["long-running"]["since"], since,
                "renewing liveness must preserve the original task start");
        }
        assert!(state.note_running("long-running", false, since + 181 * 60_000));
        assert!(!state.is_replying("long-running"), "an explicit completion still ends a long turn immediately");
    }

    #[test]
    fn live_running_lease_expires_without_new_proof_and_yields_to_waits() {
        let state = WaitState::default();
        state.start_replying_from_user("live-lease", "live-lease");
        let since = state.snapshot(Some("live-lease"))["sessionRuntimeStatuses"]["live-lease"]["since"].as_i64().unwrap();
        state.note_running("live-lease", true, since + 29 * 60_000);
        assert!(state.sweep_replying(since + 31 * 60_000).is_empty());
        // A stuck loading record is not another live confirmation.
        state.note_pulse("live-lease", Pulse::Moved, since + 58 * 60_000);
        assert_eq!(state.sweep_replying(since + 59 * 60_000).len(), 1);
        assert!(!state.note_running("live-lease", true, since + 60 * 60_000), "a late confirmation cannot revive a settled turn");
        assert!(!state.is_replying("live-lease"));

        state.start_replying_from_user("external-long", "external-long");
        let since = state.snapshot(Some("external-long"))["sessionRuntimeStatuses"]["external-long"]["since"].as_i64().unwrap();
        for minute in 1..=120 {
            state.note_external_activity("external-long", since + minute * 60_000);
            assert!(state.sweep_replying(since + minute * 60_000).is_empty());
        }
        assert_eq!(state.snapshot(Some("external-long"))["sessionRuntimeStatuses"]["external-long"]["since"], since);
        state.enqueue(request("long-task-result", "external-long", "Completed"), None, None);
        assert!(!state.is_replying("external-long"));
        state.note_external_activity("external-long", since + 121 * 60_000);
        assert_eq!(state.snapshot(Some("external-long"))["sessionRuntimeStatuses"]["external-long"]["status"], "waitingUser");
    }

    /// 第二次 false 是空操作：已经离线就离线。
    #[test]
    fn a_repeated_false_stays_offline() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        let since = state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["since"]
            .as_i64()
            .expect("since");

        assert!(state.note_running("s1", false, since + 1_000));
        assert!(!state.note_running("s1", false, since + 6_000));
        assert!(state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null());
    }

    /// 本轮工具被掐成 error，当场离线。Quiet 仍然不是停止证据。
    #[test]
    fn an_aborted_pulse_ends_replying_immediately() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        assert!(state.note_pulse("s1", Pulse::Aborted, 1));
        assert!(state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null());
    }

    /// 谓词说停已经离线之后，流帧 / 新气泡不把「回复中」带回来。
    /// 复活只走 resolve 与 note_composer_activity。
    #[test]
    fn motion_does_not_resurrect_after_an_explicit_stop() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        let since = state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["since"]
            .as_i64()
            .expect("since");

        assert!(state.note_running("s1", false, since + 1_000));
        assert!(!state.note_pulse("s1", Pulse::Moved, since + 2_000));
        assert!(!state.note_stream_activity("composer-r1", since + 3_000));
        assert!(!state.note_running("s1", true, since + 4_000));
        assert!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null(),
            "明确停止之后只有 resolve / 发现路径能再点亮"
        );
    }

    /// 纯思考期：探针一路 Quiet、也没有任何流帧，仍然不该掉成离线。
    #[test]
    fn a_silent_probe_never_ends_replying_on_its_own() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        let since = state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["since"]
            .as_i64()
            .expect("since");

        let mut now = since;
        while now < since + 5 * 60_000 {
            assert!(
                !state.note_pulse("s1", Pulse::Quiet, now),
                "探针静默不是停止证据"
            );
            assert!(state.sweep_replying(now).is_empty(), "探针静默不是停止证据");
            now += 10_000;
        }
        assert_eq!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["status"],
            "replying"
        );
    }

    /// 别的 composer 的流帧不能把已经停止的会话钉回去，空 id 同理。
    #[test]
    fn a_stream_pulse_for_another_composer_does_not_cancel_stop() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        let since = state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["since"]
            .as_i64()
            .expect("since");
        let stopped = since + 1_000;
        assert!(state.note_running("s1", false, stopped));

        assert!(!state.note_stream_activity("composer-nobody", stopped + 1_000));
        assert!(
            !state.note_stream_activity("   ", stopped + 1_000),
            "空 id 不算证据"
        );
        assert!(state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null());
    }

    /// 已收束的会话不复活：热窗尾巴上的流帧对着一个已经离线的会话什么都不做，
    /// 「回复中」的入口只有 resolve 与 note_composer_activity 两个。
    #[test]
    fn a_stream_pulse_does_not_resurrect_a_swept_session() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        let since = state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["since"]
            .as_i64()
            .expect("since");
        assert!(state.note_running("s1", false, since));
        assert!(state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null());

        assert!(!state.note_stream_activity("composer-r1", since + 1));
        assert!(
            state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"].is_null(),
            "收束之后流帧不该把回复中带回来"
        );
        assert!(state.replying_targets().is_empty());
    }

    /// 天花板：跑到一半被打断的工具会永远停在 `loading`，探针于是永远报 `Moved`。
    /// 没有这条线的话，那个会话会一直挂在「回复中」。
    #[test]
    fn the_ceiling_stops_a_stuck_tool_from_pinning_a_session_forever() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        let since = state.snapshot(Some("s1"))["sessionRuntimeStatuses"]["s1"]["since"]
            .as_i64()
            .expect("since");

        // 探针每拍都说在动，一直说到天花板之后。
        let mut now = since;
        while now < since + REPLYING_MAX_MS {
            state.note_pulse("s1", Pulse::Moved, now);
            assert!(state.sweep_replying(now).is_empty());
            now += 60_000;
        }
        state.note_pulse("s1", Pulse::Moved, now);
        assert_eq!(
            state.sweep_replying(now).len(),
            1,
            "撞到天花板就得放手，不然这个会话永远显示回复中"
        );
    }

    /// ticker 拿名单是为了「持锁取名单 → 放锁 → 读库 → 再持锁记结果」这个顺序。
    #[test]
    fn replying_targets_carries_the_probe_target() {
        let state = WaitState::default();
        assert!(state.replying_targets().is_empty());

        state.enqueue(request("r1", "s1", "one"), None, None);
        state.resolve_front("s1", "回复".into(), Vec::new());
        // `request()` 造的 composerId 是 `composer-<requestId>`。
        assert_eq!(
            state.replying_targets(),
            vec![("s1".to_string(), Some("composer-r1".to_string()))]
        );

        // 没带 composerId 的等待照样进回复中，只是探不了。
        let mut blind = request("r2", "s2", "two");
        blind.composer_id = None;
        state.enqueue(blind, None, None);
        state.resolve_front("s2", "回复".into(), Vec::new());
        assert!(state.replying_targets().contains(&("s2".to_string(), None)));
    }

    #[test]
    fn has_pending_for_session_follows_the_queue() {
        let state = WaitState::default();
        assert!(!state.has_pending_for_session("s1"));
        state.enqueue(request("r1", "s1", "one"), None, None);
        assert!(state.has_pending_for_session("s1"));
        assert!(!state.has_pending_for_session("s2"));
        state.resolve_front("s1", "reply".into(), Vec::new());
        assert!(!state.has_pending_for_session("s1"));
    }

    /// 会话全清要连带撤掉整条队列，包括「会话已删、等待还挂着」的孤儿条目，
    /// 并给 bridge 发 waitCancel，否则对面的 MCP 调用会一直挂着。
    #[test]
    fn clear_all_drops_every_wait_and_cancels_bridge() {
        let state = WaitState::default();
        let (tx1, rx1) = mpsc::channel();
        let (tx2, rx2) = mpsc::channel();
        state.enqueue(request("r1", "s1", "one"), None, Some(tx1));
        state.enqueue(request("r2", "s2", "two"), None, Some(tx2));

        assert_eq!(state.clear_all(true), 2);
        let snap = state.snapshot(Some("s1"));
        assert_eq!(snap["queueLength"], 0);
        assert!(snap["front"].is_null());
        assert!(snap["sessionMeta"].is_null());

        for rx in [rx1, rx2] {
            assert_eq!(rx.recv().unwrap().to_frame()["type"], "waitCancel");
        }
    }

    #[test]
    fn session_meta_survives_gaps_between_waits_and_resets_on_clear() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "one"), None, None);
        let created_at = state.snapshot(Some("s1"))["sessionMeta"]["createdAt"]
            .as_i64()
            .expect("sessionMeta.createdAt");

        // agent 回去干活 -> 队列空，但会话时长要继续累计，所以 meta 不能丢。
        state.resolve_front("s1", "answer".into(), Vec::new());
        assert!(state.snapshot(Some("s1"))["front"].is_null());
        assert_eq!(
            state.snapshot(Some("s1"))["sessionMeta"]["createdAt"],
            created_at
        );

        // 下一条等待复用同一条链。
        state.enqueue(request("r2", "s1", "two"), None, None);
        assert_eq!(
            state.snapshot(Some("s1"))["sessionMeta"]["createdAt"],
            created_at
        );

        // 用户显式清空该会话的等待 = 链结束。
        state.clear_session("s1", false);
        assert!(state.snapshot(Some("s1"))["sessionMeta"].is_null());
    }

    #[test]
    fn tick_renews_before_expiry_and_counts_it() {
        let state = WaitState::default();
        // 10 分钟窗口，剩 1 分钟时续期。
        state.set_policy(WaitPolicy::from_settings(10.0, true, 1.0, 0.0, 0.0));
        state.enqueue(request("r1", "s1", "one"), None, None);

        let base = state.snapshot(Some("s1"))["front"]["enqueuedAt"]
            .as_i64()
            .unwrap();
        assert_eq!(state.snapshot(Some("s1"))["front"]["deadlineMs"], 600_000);

        // 才过 1 分钟，离到期还远 -> 不动。
        assert!(!state.tick(base + 60_000).changed());
        assert_eq!(state.snapshot(Some("s1"))["sessionMeta"]["renewCount"], 0);

        // 走到剩 30 秒 -> 续期一次，窗口从 now 重新起算。
        let tick = state.tick(base + 9 * 60_000 + 30_000);
        assert_eq!(tick.renewed.len(), 1);
        assert!(tick.expired.is_empty());
        let snap = state.snapshot(Some("s1"));
        assert_eq!(snap["sessionMeta"]["renewCount"], 1);
        assert_eq!(snap["front"]["renewCount"], 1);
        // enqueuedAt 不能被续期改写，否则前端的等待计时会莫名归零。
        assert_eq!(snap["front"]["enqueuedAt"], base);
        assert_eq!(snap["queueLength"], 1);
    }

    #[test]
    fn tick_expires_and_cancels_when_auto_renew_is_off() {
        let state = WaitState::default();
        state.set_policy(WaitPolicy::from_settings(10.0, false, 1.0, 0.0, 0.0));
        let (tx, rx) = mpsc::channel();
        state.enqueue(request("r1", "s1", "one"), Some("client".into()), Some(tx));
        let base = state.snapshot(Some("s1"))["front"]["enqueuedAt"]
            .as_i64()
            .unwrap();

        assert!(!state.tick(base + 9 * 60_000).changed());
        let tick = state.tick(base + 10 * 60_000);
        assert_eq!(tick.expired, vec![("s1".to_string(), "r1".to_string())]);
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 0);

        // bridge 必须收到 waitCancel，否则 MCP 那边会一直挂着。
        // 超时不是 Cursor 点停止：必须回 isError，不能 silent。
        let frame = rx.recv().unwrap().to_frame();
        assert_eq!(frame["type"], "waitCancel");
        assert_eq!(frame["requestId"], "r1");
        assert_eq!(frame["payload"]["silent"], false);
        // 原因会原样进模型眼里的 isError：得说清「别再调」，否则它把同一条回答再发一遍。
        let reason = frame["payload"]["reason"].as_str().unwrap_or_default();
        assert!(reason.contains("timed out after 10 min"), "{reason}");
        assert!(
            reason.contains("Do not call wait_for_user_input again"),
            "{reason}"
        );
    }

    /// 本轮的主因：Cursor 中止一轮时不发 `notifications/cancelled`，那条等待就再没有
    /// 别的出口——`auto_renew` 一开，`tick` 每拍都走续期分支 `continue`，永远到不了过期。
    /// 号回不了池，桥接器只能铸新号，于是同一个对话每被放弃一次就多一个标签。
    #[test]
    fn the_hard_cap_expires_a_wait_that_auto_renew_would_keep_alive_forever() {
        let state = WaitState::default();
        // 10 分钟窗口 + 续期开着 + 30 分钟硬上限。
        state.set_policy(WaitPolicy::from_settings(10.0, true, 1.0, 0.0, 30.0));
        let (tx, rx) = mpsc::channel();
        state.enqueue(request("r1", "s1", "one"), Some("client".into()), Some(tx));
        let base = state.snapshot(Some("s1"))["front"]["enqueuedAt"]
            .as_i64()
            .unwrap();

        // 前 29 分钟一路续期：这正是没有硬上限时的既有行为，不能被改坏。
        let mut renewals = 0;
        for minute in 1..30 {
            renewals += state.tick(base + minute * 60_000).renewed.len();
        }
        assert!(renewals > 0, "续期照常发生，硬上限不该把续期本身停掉");
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);

        // 撞上硬上限：续期开着也得放手。
        let tick = state.tick(base + 30 * 60_000);
        assert_eq!(tick.expired, vec![("s1".to_string(), "r1".to_string())]);
        assert!(tick.renewed.is_empty(), "该收束的这一拍不该再续一次期");
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 0);

        // 桥接器必须收到 waitCancel，它才会 releaseSession 把号还回池子。
        let frame = rx.recv().unwrap().to_frame();
        assert_eq!(frame["type"], "waitCancel");
        assert_eq!(frame["requestId"], "r1");
        let reason = frame["payload"]["reason"].as_str().unwrap_or_default();
        assert!(reason.contains("closed after 30 min"), "{reason}");
        assert!(
            reason.contains("Do not call wait_for_user_input again"),
            "{reason}"
        );
    }

    /// 硬上限也得管住「不设 agent 超时」那条路：`expires_at` 返回 None 时旧代码直接
    /// `continue`，那条等待连过期判定都进不去。
    #[test]
    fn the_hard_cap_also_covers_waits_that_never_expire_on_their_own() {
        let state = WaitState::default();
        // agentTimeoutMin = 0 -> 单条等待永不超时；只剩硬上限这一条线。
        state.set_policy(WaitPolicy::from_settings(0.0, true, 1.0, 0.0, 45.0));
        let (tx, rx) = mpsc::channel();
        state.enqueue(request("r1", "s1", "one"), Some("client".into()), Some(tx));
        let base = state.snapshot(Some("s1"))["front"]["enqueuedAt"]
            .as_i64()
            .unwrap();

        assert!(!state.tick(base + 44 * 60_000).changed());
        assert_eq!(
            state.tick(base + 45 * 60_000).expired,
            vec![("s1".to_string(), "r1".to_string())]
        );
        assert_eq!(rx.recv().unwrap().to_frame()["type"], "waitCancel");
    }

    /// 上限关掉（0）时行为必须与改动前逐字一致，否则老用户的设置一升级就变了语义。
    #[test]
    fn a_zero_hard_cap_leaves_the_wait_alone() {
        let state = WaitState::default();
        state.set_policy(WaitPolicy::from_settings(10.0, true, 1.0, 0.0, 0.0));
        state.enqueue(request("r1", "s1", "one"), None, None);
        let base = state.snapshot(Some("s1"))["front"]["enqueuedAt"]
            .as_i64()
            .unwrap();

        // 跑满一整天都不该被收走。
        for hour in 1..=24 {
            state.tick(base + hour * 60 * 60_000);
        }
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);
    }

    /// 续期把 `window_started_at` 一路推到 now，所以硬上限只能从 `enqueued_at` 起算。
    /// 挂在 `window_started_at` 上的话，这条线会跟着续期一起被无限推后 = 等于没有。
    #[test]
    fn renewing_does_not_push_the_hard_cap_back() {
        let state = WaitState::default();
        // 强制每 1 分钟续期一次，20 分钟硬上限。
        state.set_policy(WaitPolicy::from_settings(10.0, true, 1.0, 1.0, 20.0));
        state.enqueue(request("r1", "s1", "one"), None, None);
        let base = state.snapshot(Some("s1"))["front"]["enqueuedAt"]
            .as_i64()
            .unwrap();

        for minute in 1..20 {
            state.tick(base + minute * 60_000);
        }
        let renew_count = state.snapshot(Some("s1"))["front"]["renewCount"]
            .as_i64()
            .unwrap();
        assert!(renew_count >= 15, "这一段该续了十几次，实际 {renew_count}");

        assert_eq!(
            state.tick(base + 20 * 60_000).expired.len(),
            1,
            "续了这么多次，硬上限仍按入队时刻起算"
        );
    }

    #[test]
    fn zero_timeout_never_expires_and_force_renew_drives_progress_total() {
        let state = WaitState::default();
        // agentTimeoutMin = 0 -> 不超时；强制续期 5 分钟。
        state.set_policy(WaitPolicy::from_settings(0.0, true, 1.0, 5.0, 0.0));
        state.enqueue(request("r1", "s1", "one"), None, None);
        let base = state.snapshot(Some("s1"))["front"]["enqueuedAt"]
            .as_i64()
            .unwrap();

        // 没有窗口 -> tick 不该做任何事（既不过期也不续期）。
        assert!(!state.tick(base + 60 * 60_000).changed());
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);

        // progressTotalMs 是前端「强制续期时间」那一栏，缺省时回落到设置值。
        let snap = state.snapshot(Some("s1"));
        assert_eq!(snap["front"]["progressTotalMs"], 300_000);
        assert!(snap["front"]["expiresAt"].is_null());
    }

    #[test]
    fn renew_before_longer_than_window_does_not_spin_the_counter() {
        let state = WaitState::default();
        // renewBeforeMin(10) > agentTimeoutMin(2)：夹到窗口一半，避免每拍都续期。
        state.set_policy(WaitPolicy::from_settings(2.0, true, 10.0, 0.0, 0.0));
        state.enqueue(request("r1", "s1", "one"), None, None);
        let base = state.snapshot(Some("s1"))["front"]["enqueuedAt"]
            .as_i64()
            .unwrap();

        assert!(!state.tick(base + 30_000).changed());
        assert_eq!(state.tick(base + 61_000).renewed.len(), 1);
        assert_eq!(state.snapshot(Some("s1"))["sessionMeta"]["renewCount"], 1);
    }

    /// 桥接在 Cursor 的 60 分钟上限之前归还调用、模型再调、桥接原地接回，app 只收到一帧
    /// `waitRenew`。这里只能记账：♻ +1、忘掉上一轮的 Cursor 工具 id；等待本身（requestId、
    /// 入队时刻、队列长度）一个字都不能动——动了就是「又一条等待」，前端会再响一次。
    #[test]
    fn a_bridge_renewal_bumps_the_counter_and_forgets_the_old_tool_id() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "上一条回答"), Some("c1".into()), None);
        let before = state.snapshot(Some("s1"));
        let enqueued_at = before["front"]["enqueuedAt"].as_i64().expect("enqueuedAt");

        // 上一轮的工具气泡已经被看见了。
        assert!(!state.observe_cursor_tool(
            "r1",
            WaitToolFate::Loading {
                tool_call_id: "toolu_old".into()
            },
            1,
        ));

        assert!(state.note_bridge_renew("r1", "c1", Some("上一条回答"), &[]).is_some());
        let snap = state.snapshot(Some("s1"));
        assert_eq!(snap["queueLength"], 1, "接回不是新等待");
        assert_eq!(
            snap["front"]["requestId"], "r1",
            "requestId 不能变，前端按它判「新回复到了」"
        );
        assert_eq!(snap["front"]["enqueuedAt"], enqueued_at, "等待计时不能归零");
        assert_eq!(snap["front"]["renewCount"], 1);
        assert_eq!(snap["sessionMeta"]["renewCount"], 1);
        assert_eq!(
            snap["sessionRuntimeStatuses"]["s1"]["status"],
            "waitingUser"
        );

        // 新一轮在 Cursor 库里是一条新气泡（新 toolCallId）。用户点停止把它打成 error 时，
        // 旧 id 若还留着，`seen == tool_call_id` 永远对不上，等待撤不掉。
        assert!(
            state.observe_cursor_tool(
                "r1",
                WaitToolFate::Aborted {
                    tool_call_id: "toolu_new".into()
                },
                2,
            ),
            "接回之后点停止必须还能撤掉等待"
        );
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 0);

        // 不在队列里的 requestId：没账可记。
        assert!(state.note_bridge_renew("r1", "c1", None, &[]).is_none());
        assert!(state.note_bridge_renew("r-nobody", "c1", Some("x"), &[]).is_none());
    }

    /// 兜底层：老桥接脚本仍会撞 Cursor 的 60 分钟上限，模型把上一条回答原样再发一遍。
    /// 同会话同文的新等待必须**接回**排队中的那条：队列不多一条、`front.requestId` 不变
    /// （前端按它判「新回复到了」）、♻ +1；旧通道被静默撤掉，用户下一条回复走新通道——
    /// 而不是投给一条 Cursor 早已丢弃的调用被吞掉。
    #[test]
    fn a_resend_of_the_same_message_adopts_the_pending_wait_instead_of_queueing_twice() {
        let state = WaitState::default();
        let (old_tx, old_rx) = mpsc::channel();
        let (new_tx, new_rx) = mpsc::channel();
        state.register_connection("c-old".into(), None, None);
        state.register_connection("c-new".into(), None, None);
        state.enqueue(
            request("r1", "s1", "同一条回答"),
            Some("c-old".into()),
            Some(old_tx),
        );
        let enqueued_at = state.snapshot(Some("s1"))["front"]["enqueuedAt"]
            .as_i64()
            .expect("enqueuedAt");
        assert!(!state.observe_cursor_tool(
            "r1",
            WaitToolFate::Loading {
                tool_call_id: "toolu_old".into()
            },
            1,
        ));

        let resend = request("r2", "s1", "同一条回答");
        assert!(state.adopt_renewal(&resend, "c-new", new_tx).is_some());

        let snap = state.snapshot(Some("s1"));
        assert_eq!(snap["queueLength"], 1, "重发不是新等待");
        assert_eq!(snap["front"]["requestId"], "r1", "app 侧 id 不变");
        assert_eq!(snap["front"]["enqueuedAt"], enqueued_at);
        assert_eq!(snap["front"]["renewCount"], 1);
        assert_eq!(snap["sessionMeta"]["renewCount"], 1);

        // 旧通道：静默撤掉，并说明原因。
        match old_rx.try_recv() {
            Ok(BridgeReply::Cancel {
                request_id,
                silent,
                reason,
                ..
            }) => {
                assert_eq!(request_id, "r1");
                assert!(
                    silent,
                    "旧调用在 Cursor 侧早已死掉，不该再喊 isError 叫醒模型"
                );
                assert!(
                    reason.is_some_and(|r| r.contains("superseded")),
                    "要写明是被顶替的"
                );
            }
            other => panic!("旧通道应收到 waitCancel: {other:?}"),
        }
        // 旧连接随后关掉，不能把已经换了主人的等待带走。
        assert_eq!(state.unregister_connection("c-old"), 0);
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);

        // 新一轮的 Cursor 工具气泡是新 id：先看见它 loading（不撤），随后 error 才撤。
        assert!(!state.observe_cursor_tool(
            "r1",
            WaitToolFate::Loading {
                tool_call_id: "toolu_new".into()
            },
            2,
        ));
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 1);

        // 用户回复：走新通道，帧上写桥接认的新 id。
        assert_eq!(
            state.resolve_front("s1", "答复".into(), Vec::new()),
            Some("r1".into())
        );
        match new_rx.try_recv() {
            Ok(BridgeReply::Resolve {
                request_id, text, ..
            }) => {
                assert_eq!(
                    request_id, "r2",
                    "resolve 帧必须写桥接当前那次调用的 id，否则被它按 id 过滤丢掉"
                );
                assert_eq!(text, "答复");
            }
            other => panic!("新通道应收到 resolve: {other:?}"),
        }
        assert!(old_rx.try_recv().is_err(), "旧通道不该再收到任何东西");
    }

    /// 换了措辞就是模型真有新话要说：不接回，照常排第二条。空文本也不接。
    #[test]
    fn a_resend_with_a_different_message_is_a_new_wait() {
        let state = WaitState::default();
        let (tx, _rx) = mpsc::channel();
        state.enqueue(request("r1", "s1", "第一句"), None, None);

        assert!(state
            .adopt_renewal(&request("r2", "s1", "第二句"), "c-2", tx.clone())
            .is_none());
        assert!(
            state
                .adopt_renewal(&request("r3", "s2", "第一句"), "c-3", tx.clone())
                .is_none(),
            "别的会话不认"
        );
        let mut blank = request("r4", "s1", "");
        blank.prompt = String::new();
        assert!(state.adopt_renewal(&blank, "c-4", tx).is_none());

        state.enqueue(request("r2", "s1", "第二句"), None, None);
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 2);
    }

    /// Grok 调完 wait 回合不停，过一会儿用新正文再调一次。两条都留着的话，用户的回复
    /// 进了旧的那次，新的那次就一直挂着：侧栏「等待回复」，聊天却在跑下一轮。
    #[test]
    fn a_newer_grok_wait_replaces_the_pending_one_and_the_reply_goes_to_it() {
        let state = WaitState::default();
        let (old_tx, old_rx) = mpsc::channel();
        let (new_tx, new_rx) = mpsc::channel();
        let mut first = request("r1", "mcp-1-1", "五个 bug 都改完了");
        first.mcp_client = Some("grok-cli".into());
        let mut second = request("r2", "mcp-1-1", "5 个 bug 已经改完，测试也过了");
        second.mcp_client = Some("Grok CLI".into());

        state.enqueue(first, None, Some(old_tx));
        state.enqueue(second, None, Some(new_tx));

        let snap = state.snapshot(Some("mcp-1-1"));
        assert_eq!(snap["queueLength"], 1, "旧的 Grok 等待不该还排在队里");
        assert_eq!(snap["front"]["requestId"], "r2");
        assert_eq!(snap["front"]["message"], "5 个 bug 已经改完，测试也过了");
        assert_eq!(
            snap["sessionRuntimeStatuses"]["mcp-1-1"]["status"],
            "waitingUser"
        );

        match old_rx.try_recv() {
            Ok(BridgeReply::Resolve {
                request_id, text, ..
            }) => {
                assert_eq!(request_id, "r1");
                assert!(text.starts_with("__WAIT_SUPERSEDED__"), "{text}");
                assert!(!text.contains("五个 bug"), "顶替结果不能是用户的话");
            }
            other => panic!("旧调用应收到顶替结果: {other:?}"),
        }

        assert_eq!(
            state.resolve_front("mcp-1-1", "再次review".into(), Vec::new()),
            Some("r2".into())
        );
        match new_rx.try_recv() {
            Ok(BridgeReply::Resolve {
                request_id, text, ..
            }) => {
                assert_eq!(request_id, "r2");
                assert_eq!(text, "再次review");
            }
            other => panic!("新调用应收到用户回复: {other:?}"),
        }
        assert!(old_rx.try_recv().is_err(), "旧调用不该再收到用户回复");
        assert_eq!(state.snapshot(Some("mcp-1-1"))["queueLength"], 0);
        assert_eq!(
            state.snapshot(Some("mcp-1-1"))["sessionRuntimeStatuses"]["mcp-1-1"]["status"],
            "replying"
        );
    }

    /// 两条 Grok 等待都还在队列里时（入队顶替没赶上），回复进最新一条，旧的收到顶替结果。
    #[test]
    fn resolving_two_grok_waits_answers_the_newest() {
        let state = WaitState::default();
        let (old_tx, old_rx) = mpsc::channel();
        let (new_tx, new_rx) = mpsc::channel();
        let mut first = request("r1", "s1", "旧回答");
        first.mcp_client = Some("grok".into());
        state.enqueue(first, None, Some(old_tx));
        let mut second = request("r2", "s1", "新回答");
        second.mcp_client = Some("grok".into());
        {
            let mut inner = state.inner.lock().expect("wait lock");
            inner
                .queue
                .push_back(WaitEntry::from_request(second, None, Some(new_tx), None));
        }
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 2);

        assert_eq!(
            state.resolve_front("s1", "用户的话".into(), Vec::new()),
            Some("r2".into())
        );
        match new_rx.try_recv() {
            Ok(BridgeReply::Resolve {
                request_id, text, ..
            }) => {
                assert_eq!(request_id, "r2");
                assert_eq!(text, "用户的话");
            }
            other => panic!("最新一条应收到用户回复: {other:?}"),
        }
        match old_rx.try_recv() {
            Ok(BridgeReply::Resolve {
                request_id, text, ..
            }) => {
                assert_eq!(request_id, "r1");
                assert!(text.starts_with("__WAIT_SUPERSEDED__"), "{text}");
            }
            other => panic!("更早的一条应被顶替: {other:?}"),
        }
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 0);
    }

    /// 桥接后续的 `waitCancel` 帧带的是它自己那次调用的 id（续接后的新 id），按它也得撤得掉。
    #[test]
    fn a_cancel_by_the_wire_request_id_still_lands() {
        let state = WaitState::default();
        let (tx, rx) = mpsc::channel();
        state.enqueue(request("r1", "s1", "同一条回答"), None, None);
        assert!(state
            .adopt_renewal(&request("r2", "s1", "同一条回答"), "c-2", tx)
            .is_some());

        assert!(state.cancel("s1", "r2", true), "按桥接认的新 id 撤");
        assert_eq!(state.snapshot(Some("s1"))["queueLength"], 0);
        let frame = rx.recv().unwrap().to_frame();
        assert_eq!(frame["type"], "waitCancel");
        assert_eq!(frame["requestId"], "r2", "撤销帧也要写桥接认的 id");
        assert!(
            frame["payload"].get("reason").is_none(),
            "没有原因就不带 reason 键"
        );

        // 没续接过的条目，帧形状与以前逐字一致。
        let (tx2, rx2) = mpsc::channel();
        state.enqueue(request("r9", "s9", "x"), None, Some(tx2));
        assert!(state.cancel("s9", "r9", true));
        let frame = rx2.recv().unwrap().to_frame();
        assert_eq!(frame["requestId"], "r9");
        assert_eq!(
            frame["payload"],
            json!({ "requestId": "r9", "sessionId": "s9", "silent": false })
        );
    }

    /// 模型没照做、接回时改了措辞：停止检测按 `queued_waits().message` 去库里认气泡，
    /// 得跟着新文本走；空白 / 空串不算改。
    #[test]
    fn a_bridge_renewal_with_new_text_updates_the_probe_text_only() {
        let state = WaitState::default();
        state.enqueue(request("r1", "s1", "原话"), Some("c1".into()), None);
        let proposed = ["运行推荐回归".into()];
        assert!(state.note_bridge_renew("r1", "other", Some("原话"), &proposed).is_none());

        assert!(state.note_bridge_renew("r1", "c1", Some("  "), &[]).is_some());
        assert_eq!(state.queued_waits()[0].message, "原话", "空白不算改");

        assert!(state.note_bridge_renew("r1", "c1", Some("（等待中）"), &proposed).is_some());
        assert_eq!(state.queued_waits()[0].message, "（等待中）");
        assert_eq!(state.snapshot(Some("s1"))["front"]["renewCount"], 2);
        assert_eq!(state.session_front_followups("s1"), vec!["next"]);
    }

    #[test]
    fn reply_channel_gets_resolve_frame() {
        let state = WaitState::default();
        let (tx, rx) = mpsc::channel();
        state.enqueue(request("r1", "s1", "one"), Some("client".into()), Some(tx));
        assert_eq!(
            state.resolve_front("s1", "hello".into(), Vec::new()),
            Some("r1".into())
        );
        let frame = rx.recv().unwrap().to_frame();
        assert_eq!(frame["type"], "resolve");
        assert_eq!(frame["payload"]["text"], "hello");
    }
}

#[cfg(test)]
mod autonomy_protocol_tests {
    use super::*;
    #[test]
    fn v2_reports_require_an_explicit_v2_bridge_capability() {
        let state=WaitState::default();state.register_connection("bridge".into(),None,None);state.set_reply_receipts("bridge",true);state.set_autonomy_protocol("bridge",1);
        let (tx,_rx)=mpsc::channel();
        state.enqueue(WaitRequest::from_frame(&json!({"requestId":"v2-report","sessionId":"chatgpt-v2","mcpClient":"chatgpt","message":"prepared","executionReport":{"protocolVersion":2,"reportId":"p"}})),Some("bridge".into()),Some(tx));
        assert!(!state.autonomy_front("chatgpt-v2").unwrap().2);
        state.set_autonomy_protocol("bridge",2);assert!(state.autonomy_front("chatgpt-v2").unwrap().2);assert_eq!(state.autonomy_report_version("chatgpt-v2"),2);
        state.set_autonomy_protocol("bridge",0);assert!(!state.autonomy_front("chatgpt-v2").unwrap().2);
    }
    #[test]
    fn different_checkpoint_with_same_message_is_not_a_renewal() {
        let state=WaitState::default();
        let a=WaitRequest::from_frame(&json!({"requestId":"one","sessionId":"chatgpt-s",
            "message":"checkpoint","executionReport":{"reportId":"r1"}}));
        state.enqueue(a, None, None);
        let b=WaitRequest::from_frame(&json!({"requestId":"two","sessionId":"chatgpt-s",
            "message":"checkpoint","executionReport":{"reportId":"r2"}}));
        let (tx,_rx)=mpsc::channel();
        assert!(state.adopt_renewal(&b,"bridge",tx).is_none());
    }
    #[test]
    fn old_saved_waits_default_to_no_execution_report() {
        let saved:PersistedWait=serde_json::from_value(json!({"sessionId":"s","requestId":"r","message":"old"})).unwrap();
        assert!(saved.execution_report.is_none());
    }
    #[test]
    fn controller_response_requires_protocol_capability_and_exact_request() {
        let state=WaitState::default();
        state.register_connection("bridge".into(),None,None);
        state.set_reply_receipts("bridge",true);state.set_autonomy_protocol("bridge",1);
        let (tx,rx)=mpsc::channel();
        state.enqueue(WaitRequest::from_frame(&json!({"requestId":"r","sessionId":"chatgpt-s",
            "mcpClient":"chatgpt","message":"checkpoint","executionReport":{"reportId":"rep"}})),Some("bridge".into()),Some(tx));
        let response=json!({"protocolVersion":1,"kind":"controller","directive":"continue"});
        assert!(state.resolve_control_confirmed("chatgpt-s","stale",response.clone()).is_err());
        assert!(state.has_pending_for_session("chatgpt-s"));
        let worker=state.clone();
        let task=std::thread::spawn(move||worker.resolve_control_confirmed("chatgpt-s","r",response));
        let frame=rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap().to_frame();
        assert_eq!(frame["payload"]["controller"]["kind"],"controller");
        assert_eq!(frame["payload"]["text"],"");
        let mut receipt=frame["payload"].clone();receipt["accepted"]=json!(true);
        assert!(state.acknowledge_reply("bridge",&receipt));
        assert_eq!(task.join().unwrap().unwrap(),Some("r".into()));
    }
}
