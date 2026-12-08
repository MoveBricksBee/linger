//! 对话退款链。
//!
//! 计划见 `docs/plans/2026-08-04-refund-chain.md`，包括它为什么推翻了先前三处
//! 「明确不做」的记录，以及随之而来的三条实现约束。
//!
//! 分层：[`http`] 传输（可注入）→ [`auth`] 凭证 → [`endpoint`] 用户填的那个地址 →
//! [`creds`] 落盘 → 本模块的 [`RefundRuntime`] 负责调度、状态与日志。
//!
//! **触发点就是终态钩子**，零点是「批次全部停靠」那一刻，由调用方给。
//!
//! 这一条在 2026-08-04 被推翻过一次，两个方向都值得记下来：本模块最初刻意**不**用
//! 终态钩子，理由是扩展从「点创建并发送」那一刻起算延迟，照钩子接会把 4 秒变成几分钟。
//! 在「只做退款」这个目标下那是对的。后来退款成了「撤干净之后再验证用量」这条更长的
//! 链里的一步（见 `docs/plans/2026-08-04-usage-screening.md`），而派发后 4 秒撤的是
//! 那一刻之前的扣费——这一批的绝大部分消耗都发生在那之后。于是「4 秒变成几分钟」
//! 从缺陷变成了要的东西。接线点现在在 `main.rs` 挂的批后链里。

pub mod auth;
pub mod creds;
pub mod endpoint;
pub mod http;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use auth::{check_cursor_token, parse_manual_auth, CursorAuth, Verdict};
use creds::{RefundConfig, RefundStore, MAX_DELAY_SECONDS};
use endpoint::{
    validate_url, Clock, EndpointClient, ProcessOptions, ProcessResult, SystemClock,
    DEFAULT_REQUEST_BODY,
};
use http::{HttpTransport, ReqwestTransport};

#[cfg(test)]
use auth::mask_secret;

/// 面板日志最多留这么多条，与扩展一致。
const LOG_LIMIT: usize = 60;
/// 单条日志超长就截断——原始响应动辄几 KB，整段塞进面板会把它撑爆。
const LOG_TEXT_LIMIT: usize = 400;
/// 倒计时分段睡眠的粒度，取消能在这个时间内被感知。与 `sleep_until_superseded` 同理。
const TICK: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Pending,
    Running,
    Ok,
    Fail,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Pending => "pending",
            Phase::Running => "running",
            Phase::Ok => "ok",
            Phase::Fail => "fail",
        }
    }

    fn tone(self) -> &'static str {
        match self {
            Phase::Idle => "info",
            Phase::Pending => "info",
            Phase::Running => "progress",
            Phase::Ok => "ok",
            Phase::Fail => "error",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Status {
    pub phase: Phase,
    pub message: String,
    /// 倒计时到点时刻，只有 `Pending` 有。
    pub due_at_ms: Option<i64>,
    /// 这条状态对应的日志行号。倒计时要往回改那一行，靠它认人——
    /// 倒计时期间点一下「刷新余额」，新日志会插在后面，认「最后一行」就写错地方了。
    pub log_seq: Option<i64>,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            message: String::new(),
            due_at_ms: None,
            log_seq: None,
        }
    }
}

impl Status {
    fn to_json(&self) -> Value {
        json!({
            "phase": self.phase.as_str(),
            "message": self.message,
            "dueAtMs": self.due_at_ms,
            "logSeq": self.log_seq,
        })
    }
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub seq: i64,
    pub at_ms: i64,
    pub tone: String,
    pub text: String,
}

impl LogEntry {
    fn to_json(&self) -> Value {
        json!({
            "seq": self.seq,
            "atMs": self.at_ms,
            "tone": self.tone,
            "text": self.text,
        })
    }
}

/// 状态推给前端的通道。抽成 trait 是为了让运行时不依赖 Tauri，单测能直接收事件。
pub trait RefundEmitter: Send + Sync {
    fn emit(&self, snapshot: &Value);
}

/// 什么都不做的实现。app 还没起来时（比如单测）用它。
pub struct SilentEmitter;

impl RefundEmitter for SilentEmitter {
    fn emit(&self, _snapshot: &Value) {}
}

/// 算出到点时刻、还要等多久、以及零点到现在被前面的活儿吃掉了多少。
///
/// 零点由调用方给（**批次全部停靠**那一刻），不是本函数被调到的时刻。
/// 两者之间通常只隔着一次线程切换，所以第三个返回值现在基本恒为 0——
/// 保留它是因为「零点由调用方给」这件事没变，而调用方总有可能在中间插进别的活儿。
pub fn plan_delay(anchor_ms: i64, delay_seconds: u32, now_ms: i64) -> (i64, i64, i64) {
    let total_ms = i64::from(delay_seconds) * 1000;
    let due_at = anchor_ms + total_ms;
    let remaining = (due_at - now_ms).max(0);
    (due_at, remaining, total_ms - remaining)
}

/// 倒计时那句话。被前面的活儿吃掉半秒以上就把账摊开说，免得用户以为设定值没生效。
///
/// 零点从「点创建并发送」挪到「全部停靠」之后，`eaten_ms` 实际上恒为 0，
/// 那个分支只在单测里走得到。留着而不是删掉，是因为它描述的是 `plan_delay` 的
/// 一般行为；措辞已经改掉——原文说的「前面的预检和建会话」在新零点下是**错的**，
/// 那些事早在停靠之前就做完了。
pub fn pending_message(delay_seconds: u32, remaining_ms: i64, eaten_ms: i64) -> String {
    if eaten_ms >= 500 {
        format!(
            "将在 {:.1} 秒后请求主线处理（设定 {delay_seconds} 秒，零点到现在已经过去 {:.1} 秒）。",
            remaining_ms as f64 / 1000.0,
            eaten_ms as f64 / 1000.0
        )
    } else {
        format!("将在 {delay_seconds} 秒后请求主线处理。")
    }
}

pub struct RefundRuntime {
    dir: PathBuf,
    store: Mutex<RefundStore>,
    log: Mutex<VecDeque<LogEntry>>,
    seq: AtomicI64,
    status: Mutex<Status>,
    balance: Mutex<Value>,
    token_check: Mutex<Value>,
    /// 每次调度/取消都 +1。倒计时线程醒来发现代次变了就悄悄退出。
    generation: AtomicU64,
    /// 同一时刻只允许一次提交在跑。
    running: AtomicBool,
    client: EndpointClient,
    clock: Arc<dyn Clock>,
    emitter: Mutex<Arc<dyn RefundEmitter>>,
}

impl RefundRuntime {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_parts(dir, Arc::new(ReqwestTransport), Arc::new(SystemClock))
    }

    pub fn with_parts(
        dir: impl Into<PathBuf>,
        transport: Arc<dyn HttpTransport>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let dir = dir.into();
        let store = RefundStore::load(&dir);
        Self {
            dir,
            store: Mutex::new(store),
            log: Mutex::new(VecDeque::new()),
            seq: AtomicI64::new(0),
            status: Mutex::new(Status::default()),
            balance: Mutex::new(json!({ "phase": "unknown" })),
            token_check: Mutex::new(Value::Null),
            generation: AtomicU64::new(0),
            running: AtomicBool::new(false),
            client: EndpointClient::new(transport.clone(), clock.clone()),
            clock,
            emitter: Mutex::new(Arc::new(SilentEmitter)),
        }
    }

    pub fn set_emitter(&self, emitter: Arc<dyn RefundEmitter>) {
        *self.emitter.lock().unwrap() = emitter;
    }

    // -- 配置与凭证 --------------------------------------------------------

    pub fn config(&self) -> RefundConfig {
        self.store.lock().unwrap().config.clone()
    }

    /// 只改传了的键，没传的保持原样——前端那三个控件是各自独立提交的。
    pub fn update_config(&self, payload: &Value) -> RefundConfig {
        let mut store = self.store.lock().unwrap();
        if let Some(enabled) = payload.get("enabled").and_then(Value::as_bool) {
            store.config.enabled = enabled;
        }
        if let Some(seconds) = payload.get("delaySeconds").and_then(Value::as_i64) {
            store.config.delay_seconds = seconds.clamp(0, i64::from(MAX_DELAY_SECONDS)) as u32;
        }
        if let Some(url) = payload.get("serviceUrl").and_then(Value::as_str) {
            store.config.service_url = url.trim().to_string();
        }
        if let Some(body) = payload.get("requestBody").and_then(Value::as_str) {
            // 空串**不落空**：发一份空 body 出去只会换回一句看不懂的 400，
            // 而用户清空那一格的意思多半是「恢复默认」。
            store.config.request_body = if body.trim().is_empty() {
                DEFAULT_REQUEST_BODY.to_string()
            } else {
                body.to_string()
            };
        }
        if let Some(enabled) = payload.get("screenEnabled").and_then(Value::as_bool) {
            store.config.screen_enabled = enabled;
        }
        if let Some(text) = payload.get("screenProbeText").and_then(Value::as_str) {
            store.config.screen_probe_text = text.to_string();
        }
        if let Some(seconds) = payload
            .get("screenReplyTimeoutSeconds")
            .and_then(Value::as_i64)
        {
            store.config.screen_reply_timeout_seconds = seconds.clamp(
                i64::from(creds::MIN_REPLY_TIMEOUT_SECONDS),
                i64::from(creds::MAX_REPLY_TIMEOUT_SECONDS),
            ) as u32;
        }
        if let Some(seconds) = payload.get("screenSettleSeconds").and_then(Value::as_i64) {
            store.config.screen_settle_seconds = seconds.clamp(
                i64::from(creds::MIN_SETTLE_SECONDS),
                i64::from(creds::MAX_SETTLE_SECONDS),
            ) as u32;
        }
        let _ = store.save(&self.dir);
        store.config.clone()
    }

    /// 写凭证。空串 = 清空，这是用户唯一能删掉它的入口。
    pub fn set_manual_token(&self, raw: &str) {
        {
            let mut store = self.store.lock().unwrap();
            store.secrets.manual_token = raw.trim().to_string();
            let _ = store.save(&self.dir);
        }
        // 换了凭证就得重新体检，否则面板还挂着上一份的结论。
        *self.token_check.lock().unwrap() = Value::Null;
        self.emit();
    }

    pub fn set_card(&self, code: &str) {
        {
            let mut store = self.store.lock().unwrap();
            store.secrets.set_card(code);
            let _ = store.save(&self.dir);
        }
        self.emit();
    }

    fn auth(&self) -> Option<CursorAuth> {
        parse_manual_auth(&self.store.lock().unwrap().secrets.manual_token)
    }

    /// 凭证原文。**只给要真发出去的调用方**——用量甄别拿它去问 cursor.com。
    /// 别拿它打日志、别放进任何快照，那两处只出掩码。
    ///
    /// 唯一的调用方是已停用的甄别段（`screen::ScreenRuntime::chain`），所以眼下没人用。
    #[allow(dead_code)]
    pub fn manual_token(&self) -> String {
        self.store.lock().unwrap().secrets.manual_token.clone()
    }

    fn card_code(&self) -> String {
        self.store.lock().unwrap().secrets.card_code.clone()
    }

    // -- 日志与状态 --------------------------------------------------------

    fn log(&self, tone: &str, text: &str) -> i64 {
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        let trimmed: String = if text.chars().count() > LOG_TEXT_LIMIT {
            format!(
                "{}…（截断）",
                text.chars().take(LOG_TEXT_LIMIT).collect::<String>()
            )
        } else {
            text.to_string()
        };
        let mut log = self.log.lock().unwrap();
        log.push_back(LogEntry {
            seq,
            at_ms: self.clock.now_ms(),
            tone: tone.to_string(),
            text: trimmed,
        });
        while log.len() > LOG_LIMIT {
            log.pop_front();
        }
        seq
    }

    pub fn clear_log(&self) {
        self.log.lock().unwrap().clear();
        self.emit();
    }

    fn set_status(&self, phase: Phase, message: impl Into<String>, due_at_ms: Option<i64>) {
        let message = message.into();
        let log_seq = (!message.is_empty()).then(|| self.log(phase.tone(), &message));
        *self.status.lock().unwrap() = Status {
            phase,
            message,
            due_at_ms,
            log_seq,
        };
        self.emit();
    }

    /// 当前阶段。批后链靠它判断这一次退款算不算成过——`Ok` 才继续查用量，
    /// `Fail` 就停在那儿，`Idle` 说明用户把倒计时取消了。
    pub fn phase(&self) -> Phase {
        self.status.lock().unwrap().phase
    }

    /// 状态行原文，给批后链拼「退款未成功」那句话用。
    pub fn status_message(&self) -> String {
        self.status.lock().unwrap().message.clone()
    }

    pub fn snapshot(&self) -> Value {
        let store = self.store.lock().unwrap();
        json!({
            "config": store.config.to_json(),
            "secrets": store.secrets.to_masked_json(),
            "status": self.status.lock().unwrap().to_json(),
            "balance": self.balance.lock().unwrap().clone(),
            "tokenCheck": self.token_check.lock().unwrap().clone(),
            "log": self.log.lock().unwrap().iter().map(LogEntry::to_json).collect::<Vec<_>>(),
        })
    }

    fn emit(&self) {
        let snapshot = self.snapshot();
        let emitter = self.emitter.lock().unwrap().clone();
        emitter.emit(&snapshot);
    }

    // -- 凭证体检 ----------------------------------------------------------

    pub fn check_token(&self, local_only: bool) -> Value {
        let auth = self.auth();
        let check = check_cursor_token(
            self.client_transport(),
            auth.as_ref(),
            None,
            local_only,
            Duration::from_secs(15),
            self.clock.now_ms(),
        );
        let payload = check.to_json();
        *self.token_check.lock().unwrap() = payload.clone();
        self.log("info", &format!("凭证检测：{}", check.message));
        self.emit();
        payload
    }

    /// 探针与提交共用同一个传输。
    fn client_transport(&self) -> &dyn HttpTransport {
        self.client.transport()
    }

    // 这里原先有 `refresh_balance` / `record_balance`：拿卡密去线路自己的余额接口
    // 查剩余次数。地址改成自由填之后那两个函数没了立足点——「余额接口在哪、长什么样」
    // 是每一家各写各的，通用不了。剩余次数改成**只从提交的响应里捎带**
    // （见 `finish`），查得到就显示，查不到那一行就是「剩余 —」。

    // -- 调度 --------------------------------------------------------------

    /// 倒计时到点再提交，**阻塞到出结论**。
    ///
    /// `anchor_ms` 是零点，现在取「批次全部停靠」那一刻（为什么从「点创建并发送」
    /// 挪过来，见模块头）。`submit=false`（只创建，不发送）压根不该调到这儿：
    /// 那一步没真正开跑，不能白扣一次卡密。
    ///
    /// 批后链走这一条而不是 [`schedule`](Self::schedule)：它本来就在自己的线程上，
    /// 再起一条倒计时线程只会多出「怎么知道它结束了」这个问题。倒计时期间照样
    /// 把 `Pending` + `dueAtMs` 推出去，面板上那个秒表不受影响。
    ///
    /// `superseded` 由调用方给——批后链用它自己的代次，于是「取消整条链」和
    /// 「取消这次退款」是同一个动作。返回 `false` = 没提交（关着、没卡密、或被取消）。
    pub fn wait_then_run(&self, anchor_ms: i64, superseded: &dyn Fn() -> bool) -> bool {
        let config = self.config();
        if !config.enabled {
            return false;
        }
        // 地址与卡密**在倒计时之前就查**：等 4 秒再报「没填地址」，用户已经以为这一批
        // 退过款了。两条都只看填没填，真假由提交那一刻的服务端说了算。
        if let Err(message) = validate_url(&config.service_url) {
            self.set_status(
                Phase::Fail,
                format!("主线处理已开启，但{message}本次跳过。"),
                None,
            );
            return false;
        }
        if self.card_code().is_empty() {
            self.set_status(
                Phase::Fail,
                "主线处理已开启，但卡密是空的，本次跳过。",
                None,
            );
            return false;
        }

        let (due_at, remaining, elapsed) =
            plan_delay(anchor_ms, config.delay_seconds, self.clock.now_ms());
        self.set_status(
            Phase::Pending,
            pending_message(config.delay_seconds, remaining, elapsed),
            Some(due_at),
        );

        // 分段睡，取消能在 200 ms 内被感知。
        while self.clock.now_ms() < due_at {
            if superseded() {
                return false;
            }
            self.clock.sleep(TICK);
        }
        if superseded() {
            return false;
        }
        self.run_now();
        true
    }

    // 这里原先有个 `schedule`：起后台线程跑倒计时，供「派发之后就上倒计时」那个
    // 触发点用。触发点挪到停靠之后（见模块头）以后，批后链本来就在自己的线程上，
    // 用 `wait_then_run` 就够了，`schedule` 一个调用方都不剩。
    //
    // 留着它不算「以后可能用得上」，算死代码——`55907d6` 删 `FieldKind::Text`/`Secret`
    // 时给的就是这个理由。真需要后台版时再加回来，那时也才知道它该长什么样。

    /// 取消倒计时。只有真取消掉了才改状态——没有倒计时在跑时点它不该把成功结论抹成 idle。
    pub fn cancel(&self, message: &str) -> bool {
        let had_pending = self.status.lock().unwrap().phase == Phase::Pending;
        self.generation.fetch_add(1, Ordering::SeqCst);
        if had_pending {
            self.set_status(Phase::Idle, message, None);
        }
        had_pending
    }

    /// 真正提交一次。倒计时到点、以及用户点「立即请求一次」都走这里。
    pub fn run_now(&self) {
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            self.log("info", "上一次主线处理还在跑，这次跳过。");
            self.emit();
            return;
        }
        self.submit();
        self.running.store(false, Ordering::SeqCst);
    }

    fn submit(&self) {
        let config = self.config();
        let card_code = self.card_code();
        if let Err(message) = validate_url(&config.service_url) {
            self.set_status(Phase::Fail, message, None);
            return;
        }
        if card_code.is_empty() {
            self.set_status(Phase::Fail, "没有填卡密，无法请求主线处理。", None);
            return;
        }

        // 提交前再核一次：从点「创建」到这里隔了一整批会话加上延迟，中间凭证可能已经作废。
        self.set_status(Phase::Running, "正在核对登录凭证…", None);
        let auth = self.auth();
        let check = check_cursor_token(
            self.client_transport(),
            auth.as_ref(),
            None,
            false,
            Duration::from_secs(15),
            self.clock.now_ms(),
        );
        *self.token_check.lock().unwrap() = check.to_json();
        let Some(auth) = auth else {
            self.set_status(Phase::Fail, check.message, None);
            return;
        };
        if check.verdict.is_bad() {
            self.set_status(
                Phase::Fail,
                format!("{} 本次没有提交主线处理，卡密次数没动。", check.message),
                None,
            );
            return;
        }
        debug_assert_ne!(check.verdict, Verdict::Missing);

        let service_url = config.service_url.clone();
        self.set_status(
            Phase::Running,
            format!(
                "正在请求主线处理{}，最长等 2 分钟…",
                auth.email
                    .as_deref()
                    .map(|e| format!("（{e}）"))
                    .unwrap_or_default()
            ),
            None,
        );
        // 只打地址，**不打请求体**：那份里已经换进了 Cursor 完整登录态。
        self.log("info", &format!("请求 {service_url}"));

        let result = self.client.process(&ProcessOptions {
            service_url,
            request_body: config.request_body.clone(),
            card_code,
            session_token: auth.session_token.clone(),
            idempotency_key: self.idempotency_key(),
            on_progress: &|text| {
                self.log("progress", text);
            },
        });
        self.finish(&result);
    }

    fn finish(&self, result: &ProcessResult) {
        self.log(
            "info",
            &format!(
                "返回 HTTP {}：{}",
                result.http_status,
                result.raw.as_deref().unwrap_or("(空)")
            ),
        );
        // 处理响应自带剩余次数，直接拿来更新面板——比再登录查一次省事，也不会顶掉网页会话。
        if let Some(remaining) = result.remaining_uses {
            let mut balance = self.balance.lock().unwrap();
            balance["phase"] = json!("ok");
            balance["remainingUses"] = json!(remaining);
            balance["checkedAtMs"] = json!(self.clock.now_ms());
            balance["message"] = Value::Null;
        }
        let remaining = result
            .remaining_uses
            .map(|n| format!("，剩余 {n} 次"))
            .unwrap_or_default();

        // status 只有 succeeded 才算成过；uncertain 得让用户自己去查，不能报喜。
        let succeeded = result.ok
            && result
                .status
                .as_deref()
                .map_or(true, |status| status == "succeeded");
        if succeeded {
            let text = format!(
                "{}{remaining}",
                result.user_message.as_deref().unwrap_or("主线处理完成。")
            );
            self.set_status(Phase::Ok, text, None);
            return;
        }
        let detail = result
            .user_message
            .clone()
            .or_else(|| result.error_message.clone())
            .unwrap_or_else(|| {
                if result.http_status != 0 {
                    format!("接口返回 HTTP {}", result.http_status)
                } else {
                    "请求没有完成".into()
                }
            });
        let code = result
            .error_code
            .as_deref()
            .map(|c| format!("[{c}] "))
            .unwrap_or_default();
        self.set_status(Phase::Fail, format!("{code}{detail}{remaining}"), None);
    }

    /// 幂等键。随请求头发出去，供服务端拿它挡住同一次提交被重复计费。
    fn idempotency_key(&self) -> String {
        format!(
            "linger-{}-{}",
            self.clock.now_ms(),
            self.seq.load(Ordering::SeqCst)
        )
    }

    /// 首次开启时那句告知：说清楚这一步会把什么发给谁。
    /// 不是勾选式免责声明——计划文档 §6 第 3 条。
    ///
    /// 地址改成自由填之后这句话**更要说全**：从前只可能发给出厂那两家，现在发给
    /// 用户自己填的任意地址，而地址填错没有撤回。所以原文照抄那个地址，别概括。
    pub fn disclosure(service_url: &str) -> String {
        format!(
            "开启后，等这一批全部停靠再过设定的秒数，linger 会按你填的参数把 Cursor 账号\
             登录态（WorkosCursorSessionToken，即 USER_ID::JWT 完整串）发送到\n{service_url}\n\
             由它撤销这批会话产生的用量扣费。这串凭证等同于你的 Cursor 登录身份，\
             地址填错没有撤回，请先核对。"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::endpoint::testing::FakeClock;
    use super::http::testing::FakeTransport;
    use super::http::HttpResponse;
    use super::*;

    const URL: &str = "https://example.test/api/v1/process";

    const JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJnb29nbGUtb2F1dGgyfHVzZXJfMDFBQkMiLCJlbWFpbCI6ImFAYi5jb20iLCJleHAiOjIwMDAwMDAwMDB9.sig";

    fn make_runtime(
        responses: Vec<HttpResponse>,
    ) -> (Arc<RefundRuntime>, Arc<FakeTransport>, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "linger-refund-rt-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let transport = Arc::new(FakeTransport::new(responses));
        let runtime = Arc::new(RefundRuntime::with_parts(
            dir.clone(),
            transport.clone(),
            // 起点早于 JWT 的 exp（2000000000 秒），否则本地体检就判过期了。
            Arc::new(FakeClock::new(1_700_000_000_000)),
        ));
        (runtime, transport, dir)
    }

    fn arm(runtime: &RefundRuntime) {
        runtime.update_config(&json!({
            "enabled": true,
            "delaySeconds": 4,
            "serviceUrl": URL,
        }));
        runtime.set_manual_token(JWT);
        runtime.set_card("CARD-1");
    }

    /// 提交那一次的响应。探针那一次单独排在它前面。
    fn processed(body: &str) -> HttpResponse {
        HttpResponse::ok(200, body)
    }

    #[test]
    fn the_delay_is_measured_from_the_anchor_the_caller_gives_not_from_now() {
        // 零点由调用方给，现在是「批次全部停靠」那一刻。这个测试原先叫
        // `..._from_the_click_...`，名字本身编码了 2026-08-04 被推翻的那个决策
        // （见模块头）。数学没变，变的是零点的含义。
        let (due, remaining, elapsed) = plan_delay(1_000_000, 4, 1_005_000);
        assert_eq!(due, 1_004_000);
        assert_eq!(remaining, 0, "已经超过设定值就立刻发，不再等");
        assert_eq!(elapsed, 4_000);

        let (due, remaining, elapsed) = plan_delay(1_000_000, 10, 1_003_000);
        assert_eq!(due, 1_010_000);
        assert_eq!(remaining, 7_000);
        assert_eq!(elapsed, 3_000);

        // 新零点下 elapsed 实际恒为 0，这一支只在这里走得到；措辞不能再提
        // 「预检和建会话」——那些事早在停靠之前就做完了。
        let spelled_out = pending_message(10, 7_000, 3_000);
        assert!(spelled_out.contains("已经过去 3.0 秒"));
        assert!(!spelled_out.contains("建会话"));
        assert_eq!(pending_message(4, 4_000, 0), "将在 4 秒后请求主线处理。");
    }

    fn never_superseded() -> impl Fn() -> bool {
        || false
    }

    #[test]
    fn scheduling_is_a_no_op_while_the_feature_is_off() {
        let (runtime, transport, dir) = make_runtime(vec![]);
        assert!(!runtime.wait_then_run(runtime.clock.now_ms(), &never_superseded()));
        assert!(
            transport.requests().is_empty(),
            "关着的时候一行网络代码都不该跑"
        );
        assert_eq!(runtime.status.lock().unwrap().phase, Phase::Idle);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_empty_card_is_reported_up_front_instead_of_failing_at_submit_time() {
        let (runtime, transport, dir) = make_runtime(vec![]);
        runtime.update_config(&json!({ "enabled": true, "serviceUrl": URL }));
        runtime.set_manual_token(JWT);
        assert!(!runtime.wait_then_run(runtime.clock.now_ms(), &never_superseded()));

        let status = runtime.status.lock().unwrap().clone();
        assert_eq!(status.phase, Phase::Fail);
        assert!(status.message.contains("卡密是空的"));
        assert!(transport.requests().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 地址也得在倒计时**之前**查。等 4 秒再报「没填地址」，用户已经以为退过款了。
    #[test]
    fn a_missing_or_malformed_url_is_reported_before_the_countdown_starts() {
        for (url, hint) in [("", "空的"), ("example.test/api", "https://")] {
            let (runtime, transport, dir) = make_runtime(vec![]);
            runtime.update_config(&json!({ "enabled": true, "serviceUrl": url }));
            runtime.set_manual_token(JWT);
            runtime.set_card("CARD-1");
            assert!(!runtime.wait_then_run(runtime.clock.now_ms(), &never_superseded()));

            let status = runtime.status.lock().unwrap().clone();
            assert_eq!(status.phase, Phase::Fail, "「{url}」不该被放行");
            assert!(status.message.contains(hint), "{}", status.message);
            assert!(transport.requests().is_empty());
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// 参数那一格清空 = 恢复出厂那份，不是「发一份空 body」。
    #[test]
    fn clearing_the_request_body_restores_the_factory_one() {
        let (runtime, _transport, dir) = make_runtime(vec![]);
        runtime.update_config(&json!({ "requestBody": r#"{"a":1}"# }));
        assert_eq!(runtime.config().request_body, r#"{"a":1}"#);
        runtime.update_config(&json!({ "requestBody": "   " }));
        assert_eq!(runtime.config().request_body, DEFAULT_REQUEST_BODY);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_countdown_still_publishes_pending_with_a_due_time_and_honours_cancellation() {
        // 倒计时从「起后台线程」改成「调用方线程上阻塞」之后，面板那个秒表
        // 靠的仍然是 Pending + dueAtMs 这一帧——换了触发点不该让它不动。
        let (runtime, transport, dir) = make_runtime(vec![]);
        arm(&runtime);
        let anchor = runtime.clock.now_ms();
        // 一进倒计时就被顶替：不提交，一次网络都不发。
        assert!(!runtime.wait_then_run(anchor + 60_000, &|| true));
        let status = runtime.status.lock().unwrap().clone();
        assert_eq!(status.phase, Phase::Pending);
        assert_eq!(status.due_at_ms, Some(anchor + 60_000 + 4_000));
        assert!(transport.requests().is_empty(), "取消了就一个请求都不该发");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_full_run_probes_the_credential_then_submits_and_lands_on_ok() {
        let (runtime, transport, dir) = make_runtime(vec![
            HttpResponse::ok(200, r#"{"usage":1}"#),
            processed(
                r#"{"ok":true,"operation":{"status":"succeeded","userMessage":"处理完成"},"card":{"remainingUses":6}}"#,
            ),
        ]);
        arm(&runtime);
        runtime.run_now();

        let status = runtime.status.lock().unwrap().clone();
        assert_eq!(status.phase, Phase::Ok, "{}", status.message);
        assert!(status.message.contains("剩余 6 次"));
        // 探针必须排在提交前面：从点「创建」到这里隔了一整批会话，凭证可能已经作废。
        assert!(transport.requests()[0].url.contains("cursor.com/api/usage"));
        // 提交打到用户填的那个地址，不是任何出厂地址。
        assert_eq!(transport.requests()[1].url, URL);
        assert_eq!(runtime.snapshot()["balance"]["remainingUses"], json!(6));

        // 日志里只有地址，**没有请求体**——那份里换进了完整登录态。
        let log = runtime.snapshot()["log"].to_string();
        assert!(log.contains(URL));
        assert!(!log.contains(JWT), "日志漏了凭证：{log}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dead_credential_stops_before_spending_a_use() {
        let (runtime, transport, dir) = make_runtime(vec![HttpResponse::ok(
            401,
            r#"{"error":"not_authenticated"}"#,
        )]);
        arm(&runtime);
        runtime.run_now();

        let status = runtime.status.lock().unwrap().clone();
        assert_eq!(status.phase, Phase::Fail);
        assert!(status.message.contains("卡密次数没动"));
        // 只发了探针那一次，提交那一次压根没发出去。
        assert_eq!(transport.requests().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_flaky_probe_does_not_block_the_submission() {
        // 探针问不通只是「没问出来」，不是「凭证坏了」。拦下来会让网络抖一下的用户
        // 白跑一整批会话——这正是 http 层把网络错误包成返回值而不是抛出来的理由。
        let (runtime, _transport, dir) = make_runtime(vec![
            HttpResponse::failed("连接超时"),
            processed(
                r#"{"ok":true,"operation":{"status":"succeeded"},"card":{"remainingUses":2}}"#,
            ),
        ]);
        arm(&runtime);
        runtime.run_now();
        assert_eq!(runtime.status.lock().unwrap().phase, Phase::Ok);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_uncertain_outcome_is_never_reported_as_success() {
        let (runtime, _transport, dir) = make_runtime(vec![
            HttpResponse::ok(200, r#"{"usage":1}"#),
            // HTTP 200 且 ok:true，但服务端说不准——这一格不能算成过，
            // 「不确定」是可能已经扣了次数，得让用户自己去查。
            processed(
                r#"{"ok":true,"operation":{"status":"uncertain","userMessage":"任务 op-7 仍在处理"}}"#,
            ),
        ]);
        arm(&runtime);
        runtime.run_now();

        let status = runtime.status.lock().unwrap().clone();
        assert_eq!(status.phase, Phase::Fail, "uncertain 不能报喜");
        assert!(status.message.contains("op-7"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cancelling_without_a_countdown_leaves_the_previous_verdict_alone() {
        let (runtime, _transport, dir) = make_runtime(vec![]);
        runtime.set_status(Phase::Ok, "上一次成了", None);
        assert!(!runtime.cancel("已取消本次倒计时。"));
        // 没有倒计时在跑时点「取消」，不该把上一次的成功结论抹成 idle。
        assert_eq!(runtime.status.lock().unwrap().phase, Phase::Ok);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_log_ring_stays_bounded_and_truncates_giant_payloads() {
        let (runtime, _transport, dir) = make_runtime(vec![]);
        for i in 0..(LOG_LIMIT + 20) {
            runtime.log("info", &format!("第 {i} 条"));
        }
        let log = runtime.log.lock().unwrap();
        assert_eq!(log.len(), LOG_LIMIT);
        // 淘汰的是最老的那批，序号连续不重置。
        assert_eq!(log.front().unwrap().text, "第 20 条");
        drop(log);

        runtime.log("info", &"x".repeat(LOG_TEXT_LIMIT + 50));
        let text = runtime.log.lock().unwrap().back().unwrap().text.clone();
        assert!(text.ends_with("…（截断）"));
        assert!(text.chars().count() < LOG_TEXT_LIMIT + 20);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_snapshot_sent_to_the_frontend_carries_no_plaintext_secret() {
        let (runtime, _transport, dir) = make_runtime(vec![]);
        arm(&runtime);
        let payload = runtime.snapshot().to_string();
        assert!(!payload.contains(JWT), "快照漏了凭证");
        assert!(!payload.contains("CARD-1"), "快照漏了卡密");
        assert!(payload.contains(&mask_secret("CARD-1")) || payload.contains("present"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_disclosure_names_both_what_is_sent_and_where_it_goes() {
        // 计划文档 §6 第 3 条：不是勾选式免责声明，是一句话讲明白发的是什么、发给谁。
        // 地址改成自由填之后「发给谁」更要原文照抄：从前只可能是出厂那两家，
        // 现在是用户自己填的任意地址，而填错没有撤回。
        let text = RefundRuntime::disclosure("https://example.test/api/v1/process");
        assert!(text.contains("WorkosCursorSessionToken"));
        assert!(text.contains("https://example.test/api/v1/process"));
    }
}
