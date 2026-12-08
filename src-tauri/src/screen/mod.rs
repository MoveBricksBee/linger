//! 用量甄别：退款之后，验证并补救。
//!
//! 计划见 `docs/plans/2026-08-04-usage-screening.md`。
//!
//! 退款链只管把请求发出去，**没有任何办法确认撤干净了没有**。这条链补上那一步：
//!
//! ```text
//! 批次全部卡上 MCP
//!   → 发退款请求，等它出结论
//!   → 查用量
//!       == 0  → 撤干净了，全部会话可用          ← 快乐路径
//!       != 0  → 还有东西在计费。挨个探针找出还在
//!               计费的对话杀掉，剩下的才交给用户
//! ```
//!
//! 所以它不是独立的质量闸门，是退款的验证与补救——基线为 0 的短路是**主路径**，
//! 甄别循环是退款失手时才跑的那一支。
//!
//! 分层：[`usage`] 读数 → [`probe`] 纯控制流 → [`io`] 接到真实会话 →
//! 本模块的 [`ScreenRuntime`] 负责调度、闸门、状态与日志。
//!
//! **甄别段自 2026-08-05 起停用**，见 [`ScreenRuntime::chain`] 里那一大段块注释。
//! 退款仍走这条链的 ①②③。

// 停用之后，[`probe`] / [`usage`] / [`io`] 整棵子树都没有调用方了，但代码与单测
// 原样留着以便随时拾回，所以这里统一压掉「没人用」这一类告警——它们无一例外来自
// 那段被注释掉的代码。恢复甄别时删掉这一行，编译器会立刻指出还有哪里没接回去。
#![allow(dead_code, unused_imports)]

pub mod io;
pub mod probe;
pub mod usage;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::modes::BatchSummary;
use crate::refund::auth::parse_manual_auth;
use crate::refund::endpoint::{Clock, SystemClock};
use crate::refund::{Phase as RefundPhase, RefundRuntime};

use probe::{Abort, ProbeIo, ScreenCfg, ScreenObserver, Target, Verdict};
use usage::{UsageReader, UsageSample};

/// 日志下限。一轮甄别 25 个会话 ×（探针 + 稳定轮询 + 结果）轻松过 75 行，
/// 死守 60 会把**基线那一行**挤掉——而那是事后查证最关键的一行。
/// 所以上限按会话数动态给，见 [`log_limit_for`]。
const LOG_FLOOR: usize = 60;
const LOG_TEXT_LIMIT: usize = 400;

/// 每个会话大约留这么多行的余量。
const LOG_PER_TARGET: usize = 6;

fn log_limit_for(targets: usize) -> usize {
    LOG_FLOOR.max(targets * LOG_PER_TARGET)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// 等停靠后那段延时。
    Waiting,
    /// 退款请求在跑。
    Refunding,
    /// 在查基线。
    Baseline,
    Probing,
    Done,
    Fail,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Waiting => "waiting",
            Phase::Refunding => "refunding",
            Phase::Baseline => "baseline",
            Phase::Probing => "probing",
            Phase::Done => "done",
            Phase::Fail => "fail",
        }
    }

    fn tone(self) -> &'static str {
        match self {
            Phase::Done => "ok",
            Phase::Fail => "error",
            Phase::Idle => "info",
            _ => "progress",
        }
    }
}

/// 一个会话在界面上的甄别态。
///
/// 比 [`probe::Verdict`] 多两个：`Preparing` / `Probing` 是过程态，
/// `Unscreened` 是取消留下的——**它绝不能被默认成 `Ready`**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Preparing,
    Probing,
    Ready,
    Killed,
    Skipped,
    Unscreened,
}

impl SessionState {
    fn as_str(self) -> &'static str {
        match self {
            SessionState::Preparing => "preparing",
            SessionState::Probing => "probing",
            SessionState::Ready => "ready",
            SessionState::Killed => "killed",
            SessionState::Skipped => "skipped",
            SessionState::Unscreened => "unscreened",
        }
    }
}

#[derive(Debug, Clone)]
struct LogEntry {
    seq: i64,
    at_ms: i64,
    tone: String,
    text: String,
}

impl LogEntry {
    fn to_json(&self) -> Value {
        json!({ "seq": self.seq, "atMs": self.at_ms, "tone": self.tone, "text": self.text })
    }
}

#[derive(Debug, Clone, Default)]
struct Progress {
    index: usize,
    total: usize,
    title: String,
}

/// 结论。
///
/// **单独存在快照里，不依赖日志。** 日志是个会被覆盖的环，而这几个数字是这条链
/// 唯一的产出——结论不能活在一个会被冲掉的地方。
#[derive(Debug, Clone, Default)]
struct Verdicts {
    /// 会话 id -> 甄别态，按处理顺序。
    entries: Vec<(String, String, SessionState)>,
    baseline: Option<i64>,
    final_total: Option<i64>,
    /// 采样时刻。界面上要显示「N 分钟前甄别通过」而不是光一个「正常可用」——
    /// 探针只证明了「这个对话对那一条消息没计费」，不证明它以后不会。
    sampled_at_ms: Option<i64>,
}

impl Verdicts {
    fn set(&mut self, session_id: &str, title: &str, state: SessionState) {
        match self.entries.iter_mut().find(|(id, _, _)| id == session_id) {
            Some(slot) => slot.2 = state,
            None => self
                .entries
                .push((session_id.to_string(), title.to_string(), state)),
        }
    }

    fn count(&self, state: SessionState) -> usize {
        self.entries.iter().filter(|(_, _, s)| *s == state).count()
    }

    fn to_json(&self) -> Value {
        json!({
            "sessions": self.entries.iter().map(|(id, title, state)| json!({
                "sessionId": id,
                "title": title,
                "state": state.as_str(),
            })).collect::<Vec<_>>(),
            "ready": self.count(SessionState::Ready),
            "killed": self.count(SessionState::Killed),
            "skipped": self.count(SessionState::Skipped),
            "unscreened": self.count(SessionState::Unscreened),
            "baseline": self.baseline,
            "finalTotal": self.final_total,
            "sampledAtMs": self.sampled_at_ms,
        })
    }
}

/// 状态推给前端的通道。抽成 trait 是为了让运行时不依赖 Tauri。
pub trait ScreenEmitter: Send + Sync {
    fn emit(&self, snapshot: &Value);
}

pub struct SilentEmitter;

impl ScreenEmitter for SilentEmitter {
    fn emit(&self, _snapshot: &Value) {}
}

pub struct ScreenRuntime {
    phase: Mutex<Phase>,
    message: Mutex<String>,
    progress: Mutex<Progress>,
    verdicts: Mutex<Verdicts>,
    log: Mutex<VecDeque<LogEntry>>,
    log_limit: AtomicI64,
    seq: AtomicI64,
    /// 每次开跑/取消都 +1。在跑的那条线程醒来发现代次变了就悄悄退出。
    generation: AtomicU64,
    /// 同一时刻只允许一条链在跑。
    ///
    /// **这道闸对甄别比对退款重要得多。** 退款重入只是多扣一次卡密；甄别重入是
    /// 两条探针循环交错跑，**双方看到的涨幅里都掺着对方的探针**，两边的判定同时
    /// 作废，两批会话一起被乱杀——而且不报任何错。用户在甄别期间再起一批就会触发。
    running: AtomicBool,
    clock: Arc<dyn Clock>,
    emitter: Mutex<Arc<dyn ScreenEmitter>>,
}

impl Default for ScreenRuntime {
    fn default() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }
}

impl ScreenRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            phase: Mutex::new(Phase::Idle),
            message: Mutex::new(String::new()),
            progress: Mutex::new(Progress::default()),
            verdicts: Mutex::new(Verdicts::default()),
            log: Mutex::new(VecDeque::new()),
            log_limit: AtomicI64::new(LOG_FLOOR as i64),
            seq: AtomicI64::new(0),
            generation: AtomicU64::new(0),
            running: AtomicBool::new(false),
            clock,
            emitter: Mutex::new(Arc::new(SilentEmitter)),
        }
    }

    pub fn set_emitter(&self, emitter: Arc<dyn ScreenEmitter>) {
        *self.emitter.lock().unwrap() = emitter;
    }

    // -- 状态与日志 --------------------------------------------------------

    fn log(&self, tone: &str, text: &str) {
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
        let limit = self.log_limit.load(Ordering::SeqCst).max(1) as usize;
        while log.len() > limit {
            log.pop_front();
        }
    }

    fn set_phase(&self, phase: Phase, message: impl Into<String>) {
        let message = message.into();
        if !message.is_empty() {
            self.log(phase.tone(), &message);
        }
        *self.phase.lock().unwrap() = phase;
        *self.message.lock().unwrap() = message;
        self.emit();
    }

    pub fn snapshot(&self) -> Value {
        let progress = self.progress.lock().unwrap().clone();
        json!({
            "phase": self.phase.lock().unwrap().as_str(),
            "message": self.message.lock().unwrap().clone(),
            "progress": {
                "index": progress.index,
                "total": progress.total,
                "title": progress.title,
            },
            "verdicts": self.verdicts.lock().unwrap().to_json(),
            "log": self.log.lock().unwrap().iter().map(LogEntry::to_json).collect::<Vec<_>>(),
        })
    }

    fn emit(&self) {
        let snapshot = self.snapshot();
        let emitter = self.emitter.lock().unwrap().clone();
        emitter.emit(&snapshot);
    }

    /// 取消在跑的那一轮。未探的会话转 `unscreened`——**绝不默认放行**。
    pub fn cancel(&self) -> bool {
        if !self.running.load(Ordering::SeqCst) {
            return false;
        }
        self.generation.fetch_add(1, Ordering::SeqCst);
        true
    }

    // -- 批后链 ------------------------------------------------------------

    /// 批次全部停靠之后跑的那条链。**阻塞**，调用方负责给它一条自己的线程。
    ///
    /// 顺序执行的五段，不是五个并发的东西——退款触发点挪到停靠之后带来的最大好处
    /// 就是这个：原本要在两个运行时之间做 join，现在是一条直线。
    #[allow(clippy::too_many_arguments)]
    pub fn run_chain(
        &self,
        summary: &BatchSummary,
        refund: &RefundRuntime,
        usage: &dyn UsageReader,
        io: &dyn ProbeIo,
    ) {
        if self
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            // 静默丢弃会让用户完全看不出第二批为什么没走退款。
            self.log("error", "上一轮批后处理还在跑，这一批跳过（没发退款）。");
            self.emit();
            return;
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        // 零点 = 进这个函数那一刻，也就是批次全部停靠那一刻。
        let anchor_ms = self.clock.now_ms();
        self.reset(summary);
        self.chain(summary, refund, usage, io, generation, anchor_ms);
        self.running.store(false, Ordering::SeqCst);
    }

    fn reset(&self, summary: &BatchSummary) {
        let targets = targets_of(summary);
        self.log_limit
            .store(log_limit_for(targets.len()) as i64, Ordering::SeqCst);
        *self.progress.lock().unwrap() = Progress::default();
        let mut verdicts = self.verdicts.lock().unwrap();
        *verdicts = Verdicts::default();
        // 预登记「准备中」跟着甄别段一起停用：没有探针会来改写它们，留着就是让每个
        // 任务行永远挂着一个等不到结果的「准备中」。恢复甄别时这几行要一起解开。
        /*
        for target in &targets {
            verdicts.set(&target.session_id, &target.title, SessionState::Preparing);
        }
        */
    }

    #[allow(clippy::too_many_arguments)]
    fn chain(
        &self,
        summary: &BatchSummary,
        refund: &RefundRuntime,
        usage: &dyn UsageReader,
        io: &dyn ProbeIo,
        generation: u64,
        anchor_ms: i64,
    ) {
        let config = refund.config();
        let targets = targets_of(summary);

        if !config.enabled {
            self.set_phase(Phase::Idle, "未开启自动请求，本批不做主线处理。");
            return;
        }

        // ①② 倒计时 + 退款。零点是停靠这一刻，倒计时走 `RefundRuntime` 自己那一套，
        // 面板上那个秒表才不会因为换了触发点就不动了。阻塞，奥仔线路最长 120 秒。
        self.set_phase(
            Phase::Waiting,
            format!(
                "批次已全部停靠，{} 秒后请求主线处理。",
                config.delay_seconds
            ),
        );
        let submitted = refund.wait_then_run(anchor_ms, &|| self.superseded(generation));
        if self.superseded(generation) {
            return self.finish_cancelled(&targets);
        }
        if !submitted {
            return self.fail(
                &targets,
                format!("没有请求主线处理：{}", refund.status_message()),
            );
        }

        // ③ 看退款的结论。
        self.set_phase(Phase::Refunding, String::new());
        if refund.phase() != RefundPhase::Ok {
            // 恢复甄别时这道早退不能省：退款没成，基线必然很大，探针一轮下来可能一个
            // 不剩。宁可不筛，也别把整批干净会话误杀。
            return self.fail(
                &targets,
                format!("请求主线处理未成功：{}", refund.status_message()),
            );
        }

        // ④⑤ 已停用（2026-08-05）：「查基线用量 → 逐个发探针 → 等回复 → 再查用量 →
        // 涨了就停掉那个对话」整套不再跑。链子到退款出结论为止。
        //
        // 停的只是这一段，①②③ 的倒计时与退款照跑——两者挂在同一个终态钩子上，
        // 从 `install_post_batch_chain` 那一层砍会把退款一起停掉。
        //
        // 代码留在下面的块注释里而不是删：`probe` / `usage` / `io` 三个子模块连同
        // 它们的单测都还在，要拾回来就把注释解开、并恢复 `reset()` 里那句预登记。
        //
        // 两个入参一并留着，签名不改动——改了下面那段就接不回去了。
        let _ = (usage, io);
        self.set_phase(Phase::Done, "主线处理完成。");

        /* ---- 以下为已停用的甄别段 ----
        if !config.screen_enabled {
            self.set_phase(Phase::Done, "主线处理完成。未开启用量核对。");
            return;
        }

        // ④ 基线。
        self.set_phase(Phase::Baseline, "正在核对用量…");
        let Some(auth) = parse_manual_auth(&refund.manual_token()) else {
            return self.fail(&targets, "没有登录凭证，无法核对用量。".to_string());
        };
        let baseline = match usage.read(&auth) {
            Ok(sample) => sample,
            Err(err) => return self.fail(&targets, format!("查用量失败：{err}")),
        };
        self.verdicts.lock().unwrap().baseline = Some(baseline.total);

        if baseline.total == 0 {
            // 快乐路径：退款把账面撤干净了，一个探针都不用发。
            self.mark_all_ready(&targets, &baseline);
            self.set_phase(
                Phase::Done,
                format!("退款后用量为 0，{} 个会话可用。", targets.len()),
            );
            return;
        }

        if targets.is_empty() {
            return self.fail(
                &targets,
                format!("退款后用量仍为 {}，但这一批没有挂上 MCP 的会话可查。", baseline.total),
            );
        }

        // ⑤ 甄别。
        self.set_phase(
            Phase::Probing,
            format!(
                "退款后用量仍为 {}，开始逐个核对 {} 个会话。",
                baseline.total,
                targets.len()
            ),
        );
        let cfg = ScreenCfg {
            probe_text: config.effective_probe_text(),
            reply_timeout_ms: u64::from(config.screen_reply_timeout_seconds) * 1000,
            settle_ms: u64::from(config.screen_settle_seconds) * 1000,
        };
        let observer = RuntimeObserver {
            runtime: self,
            generation,
        };
        let outcome = probe::screen_all(
            &targets,
            baseline,
            &cfg,
            &auth,
            usage,
            io,
            &self.clock,
            &observer,
        );

        match outcome.aborted {
            Some(Abort::Cancelled) => self.finish_cancelled(&targets),
            Some(Abort::Failed(reason)) => self.fail(&targets, reason),
            None if outcome.screened_nothing() => {
                // Done{kept:0, killed:0, skipped:N} 在终态上和「全部通过」长得一样，
                // 实际含义是「一个都没检查」。不单独报的话用户会读成通过。
                self.mark_leftovers(&targets, SessionState::Skipped);
                self.set_phase(
                    Phase::Fail,
                    "这一批没有一个会话挂在 MCP 上，用量核对什么都没做。".to_string(),
                );
            }
            None => {
                self.verdicts.lock().unwrap().sampled_at_ms = Some(self.clock.now_ms());
                let kept = outcome.count(Verdict::Kept);
                let killed = outcome.count(Verdict::Killed);
                let skipped = outcome.count(Verdict::Skipped);
                self.set_phase(
                    Phase::Done,
                    format!(
                        "核对完成：{kept} 个可用，剔除 {killed} 个，跳过 {skipped} 个。\
                         结论只反映刚才那一次探测。"
                    ),
                );
            }
        }
        ---- 停用段结束 ---- */
    }

    // -- 收尾 --------------------------------------------------------------

    fn mark_all_ready(&self, targets: &[Target], baseline: &UsageSample) {
        let mut verdicts = self.verdicts.lock().unwrap();
        for target in targets {
            verdicts.set(&target.session_id, &target.title, SessionState::Ready);
        }
        verdicts.final_total = Some(baseline.total);
        verdicts.sampled_at_ms = Some(self.clock.now_ms());
    }

    /// 还停在过程态（`preparing` / `probing`）的会话统一改判。
    ///
    /// **绝不改成 `Ready`。** 那等于把「没检查」说成「检查过了」，
    /// 而这条链存在的全部意义就是这句话的可信度。
    fn mark_leftovers(&self, targets: &[Target], state: SessionState) {
        debug_assert_ne!(state, SessionState::Ready, "未探的会话不许默认放行");
        let mut verdicts = self.verdicts.lock().unwrap();
        for target in targets {
            let current = verdicts
                .entries
                .iter()
                .find(|(id, _, _)| *id == target.session_id)
                .map(|(_, _, s)| *s);
            if matches!(
                current,
                None | Some(SessionState::Preparing) | Some(SessionState::Probing)
            ) {
                verdicts.set(&target.session_id, &target.title, state);
            }
        }
    }

    fn fail(&self, targets: &[Target], reason: String) {
        self.mark_leftovers(targets, SessionState::Unscreened);
        self.set_phase(Phase::Fail, reason);
    }

    fn finish_cancelled(&self, targets: &[Target]) {
        // 甄别停用后这里只可能在退款倒计时/请求中途被按停。改判仍照做：恢复甄别时
        // 「未探的绝不默认放行」这条不变，由本文件的
        // `cancelled_and_failed_runs_never_promote_an_unprobed_session_to_ready` 钉着。
        self.mark_leftovers(targets, SessionState::Unscreened);
        self.set_phase(Phase::Fail, "批后处理已取消。".to_string());
    }

    // -- 小工具 ------------------------------------------------------------

    fn superseded(&self, generation: u64) -> bool {
        self.generation.load(Ordering::SeqCst) != generation
    }
}

/// 甄别集合：`done` 且有 composerId 且真提交过的那些任务。
///
/// 三个条件都不能省：
/// - **终态 ≠ 停靠**，`failed` 也是终态，`maybe_complete_batch` 照样放行；
/// - `submit=false` 建出来的草稿会话直接返回 `Done { evidence: "create_only" }`，
///   它没提交过任何东西，也就没挂上 MCP；
/// - 没有 composerId 就发不出 composer 命令。
///
/// 不在集合里的会话**不会被染成「准备中」**——它们保持原来的运行态徽标。
pub fn targets_of(summary: &BatchSummary) -> Vec<Target> {
    summary
        .tasks
        .iter()
        .filter(|t| t.status == "done" && t.submit && !t.composer_id.is_empty())
        .map(|t| Target {
            // 会话 id 的形状与 `decide::session_belongs_to_composer` 的判据一致：
            // `win:<composerId>`，按最后一个 `:` 之后的段比对。
            session_id: format!("win:{}", t.composer_id),
            composer_id: t.composer_id.clone(),
            client_id: t.client_id.clone(),
            title: t.title.clone(),
        })
        .collect()
}

struct RuntimeObserver<'a> {
    runtime: &'a ScreenRuntime,
    generation: u64,
}

impl ScreenObserver for RuntimeObserver<'_> {
    fn on_probe_start(&self, index: usize, total: usize, target: &Target) {
        *self.runtime.progress.lock().unwrap() = Progress {
            index: index + 1,
            total,
            title: target.title.clone(),
        };
        self.runtime.verdicts.lock().unwrap().set(
            &target.session_id,
            &target.title,
            SessionState::Probing,
        );
        self.runtime.log(
            "progress",
            &format!("[{}/{total}] 探测 {}", index + 1, target.title),
        );
        self.runtime.emit();
    }

    fn on_verdict(
        &self,
        target: &Target,
        verdict: Verdict,
        before: &UsageSample,
        now: &UsageSample,
    ) {
        let state = match verdict {
            Verdict::Kept => SessionState::Ready,
            Verdict::Killed => SessionState::Killed,
            Verdict::Skipped => SessionState::Skipped,
        };
        {
            let mut verdicts = self.runtime.verdicts.lock().unwrap();
            verdicts.set(&target.session_id, &target.title, state);
            verdicts.final_total = Some(now.total);
        }
        let verb = match verdict {
            Verdict::Killed => "计费，已剔除",
            _ => "未计费，保留",
        };
        // 只列变化的分项：整份明细十几个模型，每轮都打一遍会把日志环冲垮，
        // 而这一行正是「到底哪个模型动的」唯一查得到的地方。
        self.runtime.log(
            if verdict == Verdict::Killed {
                "error"
            } else {
                "ok"
            },
            &format!(
                "{} {verb}（{} → {}；{}）",
                target.title,
                before.total,
                now.total,
                now.diff_line(before)
            ),
        );
        self.runtime.emit();
    }

    fn on_note(&self, tone: &str, text: &str) {
        self.runtime.log(tone, text);
        self.runtime.emit();
    }

    fn cancelled(&self) -> bool {
        self.runtime.superseded(self.generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modes::TaskSummary;
    use crate::refund::endpoint::testing::FakeClock;

    fn task(n: usize, status: &str, submit: bool, composer: &str) -> TaskSummary {
        TaskSummary {
            id: format!("t{n}"),
            title: format!("ZhiMoAll-{n}"),
            status: status.into(),
            composer_id: composer.into(),
            client_id: "c1".into(),
            submit,
            dispatched_at_ms: None,
            mounted_at_ms: None,
        }
    }

    #[test]
    fn the_screening_set_excludes_failed_create_only_and_composerless_tasks() {
        let summary = BatchSummary {
            batch_id: "b".into(),
            total: 4,
            completed: 3,
            failed: 1,
            tasks: vec![
                task(0, "done", true, "cmp-0"),
                // 终态 ≠ 停靠：failed 也是终态，maybe_complete_batch 照样放行。
                task(1, "failed", true, "cmp-1"),
                // 只建不发：driver 直接回 Done{evidence:"create_only"}，它没挂上 MCP。
                task(2, "done", false, "cmp-2"),
                // 没有 composerId 就发不出 composer 命令。
                task(3, "done", true, ""),
            ],
        };
        let targets = targets_of(&summary);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].composer_id, "cmp-0");
        // 会话 id 的形状要与 decide::session_belongs_to_composer 的判据一致。
        assert_eq!(targets[0].session_id, "win:cmp-0");
        assert_eq!(targets[0].client_id, "c1");
    }

    #[test]
    fn the_log_ring_grows_with_the_batch_so_the_baseline_line_survives() {
        // 25 个会话 ×（探针 + 稳定轮询 + 结果）轻松过 75 行。死守 60 会把
        // 基线那一行挤掉，而那是事后查证最关键的一行。
        assert_eq!(log_limit_for(0), LOG_FLOOR);
        assert_eq!(log_limit_for(5), LOG_FLOOR);
        assert!(log_limit_for(25) > 75, "25 个会话装不下就白留了");
    }

    #[test]
    fn cancelled_and_failed_runs_never_promote_an_unprobed_session_to_ready() {
        let runtime = ScreenRuntime::with_clock(Arc::new(FakeClock::new(0)));
        let targets = vec![
            Target {
                session_id: "win:a".into(),
                composer_id: "a".into(),
                client_id: "c1".into(),
                title: "A".into(),
            },
            Target {
                session_id: "win:b".into(),
                composer_id: "b".into(),
                client_id: "c1".into(),
                title: "B".into(),
            },
        ];
        {
            let mut verdicts = runtime.verdicts.lock().unwrap();
            for t in &targets {
                verdicts.set(&t.session_id, &t.title, SessionState::Preparing);
            }
            // 第一个已经判过了，改判不该动它。
            verdicts.set("win:a", "A", SessionState::Ready);
        }

        runtime.finish_cancelled(&targets);
        let snapshot = runtime.snapshot();
        let sessions = snapshot["verdicts"]["sessions"].as_array().unwrap();
        assert_eq!(sessions[0]["state"], "ready", "已判定的不该被改回去");
        assert_eq!(
            sessions[1]["state"], "unscreened",
            "未探的绝不能默认放行——那等于把「没检查」说成「检查过了」"
        );
        assert_eq!(snapshot["phase"], "fail");
        assert_eq!(snapshot["verdicts"]["unscreened"], 1);
    }

    #[test]
    fn the_snapshot_carries_the_verdicts_independently_of_the_log() {
        // 结论不能只活在日志里——那是个会被覆盖的环。
        let runtime = ScreenRuntime::with_clock(Arc::new(FakeClock::new(1_700_000_000_000)));
        let targets = vec![Target {
            session_id: "win:a".into(),
            composer_id: "a".into(),
            client_id: "c1".into(),
            title: "A".into(),
        }];
        runtime.mark_all_ready(&targets, &usage::testing::sample(0));
        for i in 0..500 {
            runtime.log("info", &format!("噪音 {i}"));
        }

        let snapshot = runtime.snapshot();
        assert_eq!(snapshot["verdicts"]["ready"], 1);
        assert_eq!(snapshot["verdicts"]["baseline"], Value::Null);
        // 采样时刻要有：界面上得说「N 分钟前甄别通过」，而不是光一个「正常可用」。
        assert_eq!(
            snapshot["verdicts"]["sampledAtMs"],
            json!(1_700_000_000_000i64)
        );
        assert!(
            snapshot["log"].as_array().unwrap().len() < 500,
            "日志是有上限的环，正因为如此结论不能只放在里面"
        );
    }

    #[test]
    fn a_second_chain_is_refused_with_a_visible_reason_not_silently() {
        // 两条链交错跑，双方看到的涨幅里都掺着对方的探针，两边判定同时作废。
        // 静默丢弃会让用户完全看不出第二批为什么没走退款。
        let runtime = ScreenRuntime::with_clock(Arc::new(FakeClock::new(0)));
        runtime.running.store(true, Ordering::SeqCst);

        let summary = BatchSummary::default();
        let usage = usage::testing::ScriptedUsage::totals(vec![0]);
        // refund 那个参数在闸门拦下时根本不会被碰到，所以这里构造一个空目录的即可。
        let dir = std::env::temp_dir().join(format!("linger-screen-gate-{}", std::process::id()));
        let refund = RefundRuntime::new(dir.clone());
        struct NoIo;
        impl ProbeIo for NoIo {
            fn pending_ids(&self, _: &str) -> Vec<String> {
                panic!("闸门没拦住")
            }
            fn send_probe(&self, _: &str, _: &str) -> Option<String> {
                panic!("闸门没拦住")
            }
            fn drop_target(&self, _: &Target) -> Result<(), String> {
                panic!("闸门没拦住")
            }
        }

        runtime.run_chain(&summary, &refund, &usage, &NoIo);
        let snapshot = runtime.snapshot();
        let log = snapshot["log"].as_array().unwrap();
        assert_eq!(log.len(), 1);
        assert!(log[0]["text"].as_str().unwrap().contains("这一批跳过"));
        assert_eq!(usage.call_count(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
