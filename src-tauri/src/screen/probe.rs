//! 甄别循环本身：纯控制流。
//!
//! 会话侧的四个动作被抽成 [`ProbeIo`]，时钟与用量读取也注入，于是整条循环
//! **一次网络都不发**就能断言：基线短路、涨了则杀、基线两个方向都跟进、
//! 没挂上则跳过、回复超时、中途取消、退避序列。
//!
//! 这一层不认识 Tauri，也不认识 `WaitState`——生产实现在 `screen::io`。

use std::sync::Arc;
use std::time::Duration;

use crate::refund::auth::CursorAuth;
use crate::refund::endpoint::Clock;

use super::usage::{UsageReader, UsageSample};

/// 取消能在这个时间内被感知。与 `refund` 的倒计时、`sleep_until_superseded` 同一粒度。
pub const TICK: Duration = Duration::from_millis(200);

/// 稳定窗口内的轮询间隔（毫秒）。
///
/// **退避而不是等距。** 一轮甄别 25 个会话，等距 `1s × 5` 是 125 次请求挤在几分钟内；
/// 撞上限流拿到 429 之后，宽松取值会把它退化成「读不出来」，表现成随机失败。
/// 这条曲线 4 次请求覆盖 7 秒，请求少两成、窗口反而更长。
pub const SETTLE_BACKOFF_MS: [u64; 4] = [1_000, 1_000, 2_000, 3_000];

/// 一个会话的甄别结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// 用量没涨，留下。
    Kept,
    /// 用量涨了，已经停掉并删除。
    Killed,
    /// 没挂在 MCP 上，本轮不该甄别它。**不是失败。**
    Skipped,
}

/// 要甄别的一个会话。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub session_id: String,
    pub composer_id: String,
    pub client_id: String,
    pub title: String,
}

/// 会话侧的四个动作。
///
/// `pending_ids` 而不是一个 `is_parked() -> bool`：抽象层留个 bool 在这儿，
/// 将来总有人照着它把「等新 id 出现」写回「等 bool 翻回 true」，而后者在会话
/// 排着多条等待时会瞬间成立。理由见 `WaitState::pending_request_ids` 的文档。
pub trait ProbeIo: Send + Sync {
    fn pending_ids(&self, session_id: &str) -> Vec<String>;
    /// 把探针文本交给卡在 MCP 上的那一端。返回被 resolve 掉那条等待的 id；
    /// `None` = 该会话此刻没卡住。
    fn send_probe(&self, session_id: &str, text: &str) -> Option<String>;
    /// 停掉并删除 Cursor 侧的对话，再清掉 linger 侧的等待与会话。
    /// 顺序在实现里定死，见 `screen::io`。
    fn drop_target(&self, target: &Target) -> Result<(), String>;
}

/// 甄别的旋钮。
#[derive(Debug, Clone)]
pub struct ScreenCfg {
    pub probe_text: String,
    pub reply_timeout_ms: u64,
    /// 稳定窗口总时长。退避曲线走完还没到就重复最后一档。
    pub settle_ms: u64,
}

impl Default for ScreenCfg {
    fn default() -> Self {
        Self {
            probe_text: crate::modes::DEFAULT_PROBE_TEXT.to_string(),
            reply_timeout_ms: 180_000,
            settle_ms: 7_000,
        }
    }
}

/// 一轮甄别的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub verdicts: Vec<(String, Verdict)>,
    /// 中止原因。`None` = 走完了全部会话。
    pub aborted: Option<Abort>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Abort {
    /// 读不到用量、凭证失效、等回复超时——**保守中止，剩下的一个都不动**。
    Failed(String),
    /// 代次变了：用户取消，或者被新的一轮顶替。
    Cancelled,
}

impl Outcome {
    pub fn count(&self, verdict: Verdict) -> usize {
        self.verdicts.iter().filter(|(_, v)| *v == verdict).count()
    }

    /// 走完了但一个都没真甄别。
    ///
    /// 终态上它和「全部通过」长得一样，而实际含义是「什么都没检查」。
    /// 不单独报的话，用户会把它读成通过。
    pub fn screened_nothing(&self) -> bool {
        self.aborted.is_none()
            && !self.verdicts.is_empty()
            && self.verdicts.iter().all(|(_, v)| *v == Verdict::Skipped)
    }
}

/// 循环跑到哪一步了，供上层推状态与进度。
pub trait ScreenObserver: Send + Sync {
    fn on_probe_start(&self, index: usize, total: usize, target: &Target);
    fn on_verdict(
        &self,
        target: &Target,
        verdict: Verdict,
        before: &UsageSample,
        now: &UsageSample,
    );
    fn on_note(&self, tone: &str, text: &str);
    /// 代次变了就该收手。
    fn cancelled(&self) -> bool;
}

/// 逐个甄别。**严格串行**——并发探针无法归因涨幅，这是这条链慢的根本原因，
/// 不是实现偷懒。
///
/// `baseline` 是进来时的基线（调用方已经确认它非 0）。
#[allow(clippy::too_many_arguments)]
pub fn screen_all(
    targets: &[Target],
    baseline: UsageSample,
    cfg: &ScreenCfg,
    auth: &CursorAuth,
    usage: &dyn UsageReader,
    io: &dyn ProbeIo,
    clock: &Arc<dyn Clock>,
    observer: &dyn ScreenObserver,
) -> Outcome {
    let mut outcome = Outcome::default();
    let mut baseline = baseline;
    let total = targets.len();

    for (index, target) in targets.iter().enumerate() {
        if observer.cancelled() {
            outcome.aborted = Some(Abort::Cancelled);
            return outcome;
        }

        // 没挂在 MCP 上就不该甄别它——`submit=false` 建出来的草稿会话就是这样。
        // 这是跳过，不是失败。
        let before_ids = io.pending_ids(&target.session_id);
        if before_ids.is_empty() {
            observer.on_note("info", &format!("{} 未挂载到 MCP，跳过。", target.title));
            outcome
                .verdicts
                .push((target.session_id.clone(), Verdict::Skipped));
            continue;
        }

        observer.on_probe_start(index, total, target);
        let before = baseline.clone();

        if io.send_probe(&target.session_id, &cfg.probe_text).is_none() {
            observer.on_note(
                "info",
                &format!("{} 在发探针的瞬间已经不在等待了，跳过。", target.title),
            );
            outcome
                .verdicts
                .push((target.session_id.clone(), Verdict::Skipped));
            continue;
        }

        match await_reply(&target.session_id, &before_ids, cfg, io, clock, observer) {
            Wait::Replied => {}
            Wait::Cancelled => {
                outcome.aborted = Some(Abort::Cancelled);
                return outcome;
            }
            Wait::TimedOut => {
                outcome.aborted = Some(Abort::Failed(format!(
                    "{} 等了 {} 秒还没回复，为免误判，剩下的会话一个都不动。",
                    target.title,
                    cfg.reply_timeout_ms / 1000
                )));
                return outcome;
            }
        }

        let now = match settle_usage(&before, cfg, auth, usage, clock, observer) {
            Ok(sample) => sample,
            Err(Abort::Cancelled) => {
                outcome.aborted = Some(Abort::Cancelled);
                return outcome;
            }
            Err(other) => {
                outcome.aborted = Some(other);
                return outcome;
            }
        };

        let verdict = if now.total > before.total {
            match io.drop_target(target) {
                Ok(()) => {}
                // 删不干净仍然算 killed：用量确实涨了，把它当成留下来的更糟。
                // 但要说出来，不然用户会以为 Cursor 那边也清掉了。
                Err(err) => observer.on_note(
                    "error",
                    &format!("{} 判定计费，但清理没做完：{err}", target.title),
                ),
            }
            Verdict::Killed
        } else {
            Verdict::Kept
        };

        observer.on_verdict(target, verdict, &before, &now);
        outcome.verdicts.push((target.session_id.clone(), verdict));

        // ★ 无条件跟进，两个方向都要。
        //
        // 涨的方向：杀掉之后用量不会退回去，不跟进的话下一个照样判「涨了」，
        //   从第一个计费对话开始后面全部误杀。
        // 降的方向：用量中途下降（月度重置、服务端修正、退款延迟生效）时，
        //   基线留在高位不动，后面每一个都判「没涨」→ 全部放行。
        //   跟「全部误杀」对称，而且更隐蔽——它看起来像一切正常。
        baseline = now;
    }

    outcome
}

enum Wait {
    Replied,
    TimedOut,
    Cancelled,
}

/// 等到该会话出现 `before_ids` 之外的新等待。
///
/// 那一刻的含义是「agent 答完了**并且**重新挂上了 MCP」。选这个终态而不是读消息表：
/// 不用管 assistant 气泡数的基线，也不用处理「答了但没挂上」的中间态。
fn await_reply(
    session_id: &str,
    before_ids: &[String],
    cfg: &ScreenCfg,
    io: &dyn ProbeIo,
    clock: &Arc<dyn Clock>,
    observer: &dyn ScreenObserver,
) -> Wait {
    let deadline = clock.now_ms() + cfg.reply_timeout_ms as i64;
    loop {
        if observer.cancelled() {
            return Wait::Cancelled;
        }
        if io
            .pending_ids(session_id)
            .iter()
            .any(|id| !before_ids.contains(id))
        {
            return Wait::Replied;
        }
        if clock.now_ms() >= deadline {
            return Wait::TimedOut;
        }
        clock.sleep(TICK);
    }
}

/// 回复到达之后把用量读稳。
///
/// Cursor 的用量是最终一致的，回复到达那一刻查到的可能还是旧值，涨幅会被算到
/// **下一个**会话头上——那个会话是无辜的，而真正计费的那个已经被放行了。
/// 一次错位会污染后面所有轮次。
///
/// 所以查到涨了就立刻返回；没涨则按退避曲线再看几次，直到稳定窗口走完。
fn settle_usage(
    before: &UsageSample,
    cfg: &ScreenCfg,
    auth: &CursorAuth,
    usage: &dyn UsageReader,
    clock: &Arc<dyn Clock>,
    observer: &dyn ScreenObserver,
) -> Result<UsageSample, Abort> {
    let deadline = clock.now_ms() + cfg.settle_ms as i64;
    let mut step = 0usize;
    let mut latest: Option<UsageSample>;

    loop {
        if observer.cancelled() {
            return Err(Abort::Cancelled);
        }
        match usage.read(auth) {
            Ok(sample) => {
                if sample.total > before.total {
                    return Ok(sample);
                }
                latest = Some(sample);
            }
            // 读不出来就保守中止：这条链的两类错误代价不对称——漏筛一个计费对话
            // 只是多花点钱，误杀一个正常对话是用户的活儿没了。
            Err(err) => return Err(Abort::Failed(format!("查用量失败：{err}"))),
        }
        if clock.now_ms() >= deadline {
            return latest.ok_or_else(|| Abort::Failed("查用量失败：一次都没读到".into()));
        }
        // 曲线走完就重复最后一档，别退化成忙等。
        let wait = SETTLE_BACKOFF_MS[step.min(SETTLE_BACKOFF_MS.len() - 1)];
        step += 1;
        sleep_chunked(clock, wait, observer);
    }
}

/// 分段睡，取消能在一个 `TICK` 内被感知。
fn sleep_chunked(clock: &Arc<dyn Clock>, ms: u64, observer: &dyn ScreenObserver) {
    let mut left = ms;
    while left > 0 && !observer.cancelled() {
        let step = left.min(TICK.as_millis() as u64);
        clock.sleep(Duration::from_millis(step));
        left -= step;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;
    use crate::refund::auth::parse_manual_auth;
    use crate::refund::endpoint::testing::FakeClock;
    use crate::screen::usage::testing::{sample, ScriptedUsage};

    const JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJnb29nbGUtb2F1dGgyfHVzZXJfMDFBQkMiLCJlbWFpbCI6ImFAYi5jb20iLCJleHAiOjIwMDAwMDAwMDB9.sig";

    fn auth() -> CursorAuth {
        parse_manual_auth(JWT).unwrap()
    }

    fn target(n: usize) -> Target {
        Target {
            session_id: format!("win:cmp-{n}"),
            composer_id: format!("cmp-{n}"),
            client_id: "c1".into(),
            title: format!("ZhiMoAll-{n}"),
        }
    }

    /// 会话侧假件。每个会话有一个「队列里的 id 列表」，`send_probe` 摘队首、
    /// 并按脚本决定要不要补一条新 id（= agent 回复了）。
    struct FakeIo {
        pending: Mutex<HashMap<String, Vec<String>>>,
        /// 发完探针之后自动补新 id 的会话。不在表里的就是「一直不回复」。
        replies: Mutex<HashMap<String, bool>>,
        pub dropped: Mutex<Vec<String>>,
        drop_err: Option<String>,
        seq: Mutex<usize>,
    }

    impl FakeIo {
        fn new(sessions: &[(&str, usize, bool)]) -> Self {
            let mut pending = HashMap::new();
            let mut replies = HashMap::new();
            for (idx, (id, queued, will_reply)) in sessions.iter().enumerate() {
                pending.insert(
                    id.to_string(),
                    (0..*queued).map(|q| format!("r{idx}-{q}")).collect(),
                );
                replies.insert(id.to_string(), *will_reply);
            }
            Self {
                pending: Mutex::new(pending),
                replies: Mutex::new(replies),
                dropped: Mutex::new(Vec::new()),
                drop_err: None,
                seq: Mutex::new(1000),
            }
        }

        fn with_drop_error(mut self, err: &str) -> Self {
            self.drop_err = Some(err.to_string());
            self
        }
    }

    impl ProbeIo for FakeIo {
        fn pending_ids(&self, session_id: &str) -> Vec<String> {
            self.pending
                .lock()
                .unwrap()
                .get(session_id)
                .cloned()
                .unwrap_or_default()
        }

        fn send_probe(&self, session_id: &str, _text: &str) -> Option<String> {
            let mut pending = self.pending.lock().unwrap();
            let queue = pending.get_mut(session_id)?;
            if queue.is_empty() {
                return None;
            }
            let resolved = queue.remove(0);
            if *self
                .replies
                .lock()
                .unwrap()
                .get(session_id)
                .unwrap_or(&false)
            {
                let mut seq = self.seq.lock().unwrap();
                *seq += 1;
                queue.push(format!("fresh-{seq}"));
            }
            Some(resolved)
        }

        fn drop_target(&self, target: &Target) -> Result<(), String> {
            self.dropped.lock().unwrap().push(target.session_id.clone());
            match &self.drop_err {
                Some(err) => Err(err.clone()),
                None => Ok(()),
            }
        }
    }

    #[derive(Default)]
    struct Recorder {
        notes: Mutex<Vec<String>>,
        probes: Mutex<Vec<String>>,
        cancel_after: Option<usize>,
    }

    impl ScreenObserver for Recorder {
        fn on_probe_start(&self, _i: usize, _n: usize, target: &Target) {
            self.probes.lock().unwrap().push(target.session_id.clone());
        }
        fn on_verdict(&self, _t: &Target, _v: Verdict, _b: &UsageSample, _n: &UsageSample) {}
        fn on_note(&self, tone: &str, text: &str) {
            self.notes.lock().unwrap().push(format!("[{tone}] {text}"));
        }
        fn cancelled(&self) -> bool {
            match self.cancel_after {
                Some(n) => self.probes.lock().unwrap().len() > n,
                None => false,
            }
        }
    }

    fn cfg() -> ScreenCfg {
        ScreenCfg {
            probe_text: "探针".into(),
            reply_timeout_ms: 5_000,
            settle_ms: 3_000,
        }
    }

    fn run(
        targets: &[Target],
        baseline: i64,
        usage: &ScriptedUsage,
        io: &FakeIo,
        observer: &Recorder,
    ) -> Outcome {
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(0));
        screen_all(
            targets,
            sample(baseline),
            &cfg(),
            &auth(),
            usage,
            io,
            &clock,
            observer,
        )
    }

    #[test]
    fn a_session_whose_usage_grew_is_dropped_and_the_baseline_moves_up() {
        // 三个会话：第一个让用量涨到 11，后两个不动。基线不跟进的话，
        // 后两个拿 11 > 10 一比也会被误杀——一路杀到空。
        let io = FakeIo::new(&[
            ("win:cmp-0", 1, true),
            ("win:cmp-1", 1, true),
            ("win:cmp-2", 1, true),
        ]);
        let usage = ScriptedUsage::new(vec![
            Ok(sample(11)), // 第一个：涨了，立刻返回
            Ok(sample(11)), // 第二个：稳定窗口内不动
            Ok(sample(11)),
            Ok(sample(11)),
            Ok(sample(11)),
            Ok(sample(11)),
            Ok(sample(11)),
            Ok(sample(11)),
        ]);
        let observer = Recorder::default();
        let targets = [target(0), target(1), target(2)];
        let outcome = run(&targets, 10, &usage, &io, &observer);

        assert!(outcome.aborted.is_none());
        assert_eq!(outcome.count(Verdict::Killed), 1);
        assert_eq!(outcome.count(Verdict::Kept), 2);
        assert_eq!(*io.dropped.lock().unwrap(), vec!["win:cmp-0".to_string()]);
    }

    #[test]
    fn a_falling_usage_also_moves_the_baseline_down() {
        // 用量中途下降（月度重置 / 退款延迟生效）。只在 killed 分支更新基线的话，
        // 基线会留在 100 不动，后面所有会话都判「没涨」→ 全部放行。
        // 这里第二个会话把用量从 50 顶到 60，必须被抓出来。
        let io = FakeIo::new(&[("win:cmp-0", 1, true), ("win:cmp-1", 1, true)]);
        let usage = ScriptedUsage::new(vec![
            Ok(sample(50)), // 第一个：从 100 掉到 50，判「没涨」保留，基线跟着降到 50
            Ok(sample(50)),
            Ok(sample(50)),
            Ok(sample(50)),
            Ok(sample(60)), // 第二个：50 → 60，涨了
        ]);
        let observer = Recorder::default();
        let targets = [target(0), target(1)];
        let outcome = run(&targets, 100, &usage, &io, &observer);

        assert_eq!(outcome.verdicts[0].1, Verdict::Kept);
        assert_eq!(
            outcome.verdicts[1].1,
            Verdict::Killed,
            "基线没往下跟的话这一个会被漏掉"
        );
    }

    #[test]
    fn a_session_that_is_not_parked_is_skipped_not_failed() {
        let io = FakeIo::new(&[("win:cmp-0", 0, false), ("win:cmp-1", 1, true)]);
        let usage = ScriptedUsage::totals(vec![10]);
        let observer = Recorder::default();
        let targets = [target(0), target(1)];
        let outcome = run(&targets, 10, &usage, &io, &observer);

        assert!(outcome.aborted.is_none(), "没挂上不是失败");
        assert_eq!(outcome.verdicts[0].1, Verdict::Skipped);
        assert_eq!(outcome.verdicts[1].1, Verdict::Kept);
        assert!(observer.notes.lock().unwrap()[0].contains("未挂载到 MCP"));
        assert!(io.dropped.lock().unwrap().is_empty());
    }

    #[test]
    fn a_leftover_wait_is_never_mistaken_for_a_fresh_reply() {
        // 这一条是整个模块最重要的回归。会话排着两条等待，探针摘掉队首，
        // 队列里还剩一条——谁要是拿「队列非空」判回复到达，这里会瞬间判定已到达，
        // 而对面一个字都没回。把它写成「永不回复」，正确的实现必须超时。
        let io = FakeIo::new(&[("win:cmp-0", 2, false)]);
        let usage = ScriptedUsage::totals(vec![10]);
        let observer = Recorder::default();
        let outcome = run(&[target(0)], 10, &usage, &io, &observer);

        match outcome.aborted {
            Some(Abort::Failed(msg)) => assert!(msg.contains("还没回复"), "{msg}"),
            other => panic!("残留的等待被当成了新回复：{other:?}"),
        }
        assert_eq!(usage.call_count(), 0, "回复都没到，不该去查用量");
    }

    #[test]
    fn a_usage_read_failure_aborts_and_leaves_every_remaining_session_alone() {
        let io = FakeIo::new(&[("win:cmp-0", 1, true), ("win:cmp-1", 1, true)]);
        let usage = ScriptedUsage::new(vec![Err("凭证已失效".into())]);
        let observer = Recorder::default();
        let targets = [target(0), target(1)];
        let outcome = run(&targets, 10, &usage, &io, &observer);

        match outcome.aborted {
            Some(Abort::Failed(msg)) => assert!(msg.contains("凭证已失效")),
            other => panic!("读不到用量必须保守中止：{other:?}"),
        }
        assert!(io.dropped.lock().unwrap().is_empty(), "中止时一个都不许删");
        assert!(outcome.verdicts.is_empty());
    }

    #[test]
    fn cancelling_mid_run_stops_without_touching_the_rest() {
        let io = FakeIo::new(&[
            ("win:cmp-0", 1, true),
            ("win:cmp-1", 1, true),
            ("win:cmp-2", 1, true),
        ]);
        let usage = ScriptedUsage::totals(vec![10]);
        let observer = Recorder {
            cancel_after: Some(1),
            ..Default::default()
        };
        let targets = [target(0), target(1), target(2)];
        let outcome = run(&targets, 10, &usage, &io, &observer);

        assert_eq!(outcome.aborted, Some(Abort::Cancelled));
        assert!(outcome.verdicts.len() < 3, "取消之后不该继续探");
    }

    #[test]
    fn screening_nothing_at_all_is_not_the_same_as_passing() {
        // Done{kept:0, killed:0, skipped:N} 在终态上和「全部通过」长得一样。
        let io = FakeIo::new(&[("win:cmp-0", 0, false), ("win:cmp-1", 0, false)]);
        let usage = ScriptedUsage::totals(vec![10]);
        let observer = Recorder::default();
        let targets = [target(0), target(1)];
        let outcome = run(&targets, 10, &usage, &io, &observer);

        assert!(outcome.aborted.is_none());
        assert!(outcome.screened_nothing());

        // 有一个真甄别过就不算。
        let io = FakeIo::new(&[("win:cmp-0", 0, false), ("win:cmp-1", 1, true)]);
        let usage = ScriptedUsage::totals(vec![10]);
        let outcome = run(&targets, 10, &usage, &io, &Recorder::default());
        assert!(!outcome.screened_nothing());
    }

    #[test]
    fn a_cleanup_failure_still_counts_as_killed_but_says_so() {
        // 用量确实涨了，把它当成留下来的更糟。但得说出来，
        // 不然用户会以为 Cursor 那边也清掉了。
        let io = FakeIo::new(&[("win:cmp-0", 1, true)]).with_drop_error("客户端已断开");
        let usage = ScriptedUsage::totals(vec![11]);
        let observer = Recorder::default();
        let outcome = run(&[target(0)], 10, &usage, &io, &observer);

        assert_eq!(outcome.verdicts[0].1, Verdict::Killed);
        assert!(observer.notes.lock().unwrap()[0].contains("清理没做完"));
    }

    #[test]
    fn the_settle_window_backs_off_instead_of_polling_at_a_fixed_rate() {
        // 等距 1s×5 是 5 次请求；这条曲线 4 次覆盖 7 秒。差的那两成
        // 乘以 25 个会话就是几十次，正好是撞限流与不撞的分界。
        assert_eq!(SETTLE_BACKOFF_MS, [1_000, 1_000, 2_000, 3_000]);
        assert_eq!(SETTLE_BACKOFF_MS.iter().sum::<u64>(), 7_000);
    }
}
