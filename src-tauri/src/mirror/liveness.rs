//! 「这个 composer 此刻还在动吗」——回答一个 bool，不是一份过程。
//!
//! 侧栏那颗点要在 agent 干活期间显示「回复中」，而 MCP 是请求/响应、
//! **没有「这一轮结束了」这种事件**。唯一的外部证据是 Cursor 自己的库。
//!
//! ## 为什么不复用 [`MirrorRuntime`](super::MirrorRuntime)
//!
//! 它是订阅制、会把快照 `emit` 成 `mirror:steps` 给前端的过程面板、还为每个对话
//! 留 400 步正文。为了一个 bool 挂上这些，代价与串味都比抄一段增量逻辑大——
//! 一个侧栏会话的活性探测会顺带往过程面板推它根本没订阅的对话。
//!
//! 代价是这里与 [`MirrorRuntime::poll_cell`](super::MirrorRuntime) 有一段同形的
//! 增量逻辑（id 差集 + 未落定工具重读）。这段重复是明知故犯的，两边的目标不同：
//! 那边要把每一步画出来，这边只要知道死活。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use super::model::digest;
use super::store::BubbleSource;
use crate::wait::Pulse;

/// 一轮最多取多少个新气泡的正文。
///
/// 基线之后新增的气泡本来就不会多（每秒一探），这个上限只在「探针错过一大段」时才咬到，
/// 而无上限会让那一轮退化成一次全量（1573 个气泡 = 13 MB）。
///
/// 代价说清楚：超出的那些照样记进 `seen` 却没解析过，**万一其中有正在跑的工具，
/// 这一轮就丢了它的续命证据**，那个会话可能提前落回离线。不是「漏读几步无所谓」。
/// 之所以还是接受：真要一秒冒出 64 个气泡，对面显然在猛干活，新气泡本身就一直在报
/// `Moved`，轮不到靠未落定工具兜底。
const MAX_FRESH_BODIES: usize = 64;

/// 一轮最多重读多少个还没落定的工具。同一时刻正常只有一两个在跑。
const MAX_UNSETTLED_REREADS: usize = 8;

#[derive(Default)]
struct Cell {
    /// 基线，加上之后每一轮见过的气泡 id。
    seen: BTreeSet<String>,
    /// **进入本轮之后**才出现、且还没落定的工具气泡。
    ///
    /// 只收基线之外的，所以上一轮遗留的 `loading` 残骸不在里面——否则每个对话都
    /// 攒得下一两个永远转不完的工具，会把之后每一次回复都钉死在「回复中」。
    unsettled: BTreeSet<String>,
    /// 记基线的时刻（本机墙钟毫秒）。「中止发生在本轮之内」的下界。
    baseline_at: i64,
    /// 基线之后见到的最新一条气泡的 `createdAt`（毫秒）。`None` = 基线之后还没见过新气泡。
    ///
    /// 与 `baseline_at` 合起来是「本轮最后一次活动」：对话头上的中止时刻晚于它，
    /// 才说明这一轮是**在我们看着的时候**被掐掉的，而不是很久以前的旧账。
    last_fresh_at: Option<i64>,
}

impl Cell {
    /// 本轮最后一次已知活动的时刻。
    fn last_activity_at(&self) -> i64 {
        self.baseline_at.max(self.last_fresh_at.unwrap_or(i64::MIN))
    }
}

pub struct LivenessProbe {
    source: Arc<dyn BubbleSource>,
    cells: Mutex<BTreeMap<String, Cell>>,
    /// 墙钟。生产用 `now_ms`；测试注入固定时刻，才能拿今天实测的头部时间戳当夹具。
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl LivenessProbe {
    pub fn new(source: Arc<dyn BubbleSource>) -> Self {
        Self::with_clock(source, Box::new(crate::store::now_ms))
    }

    pub fn with_clock(
        source: Arc<dyn BubbleSource>,
        clock: Box<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        Self {
            source,
            cells: Mutex::new(BTreeMap::new()),
            clock,
        }
    }

    /// 探一拍。**首次见到当它在动**——调用这条的时刻正是「用户刚发出去」那一拍，
    /// 对面必然在启动。
    ///
    /// 这是「回复中」会话的**续命**路径：没有新气泡时，本轮起的、还没落定的工具
    /// 也算它活着（长终端命令期间库里一个新气泡都不会出现）。
    pub fn pulse(&self, composer_id: &str) -> Pulse {
        self.pulse_with(composer_id, Pulse::Moved, true)
    }

    /// 探一拍，但**首次见到只建基线、报 `Quiet`**，并且**只认新气泡**。
    ///
    /// 「这个会话是不是自己动起来了」这条发现路径必须用它：
    /// - 那一刻没有任何证据表明对面在干活，照 [`pulse`](Self::pulse) 的乐观口径会把
    ///   侧栏上每一个 composer 会话第一次探到时都点亮成「回复中」——一个凭空的假阳性；
    /// - 一条还挂在 `loading` 的工具是「这轮还没完」的**续命**证据，不是「这轮开始了」
    ///   的**点亮**证据。把它当点亮证据，就是 2026-09-06 那个循环：对话被中止时留下一条
    ///   永远 `loading` 的工具，天花板把「回复中」清掉，下一拍发现路径又从同一条残骸把它
    ///   点亮，如此每 30 分钟一轮、永不停止。
    pub fn pulse_since_baseline(&self, composer_id: &str) -> Pulse {
        self.pulse_with(composer_id, Pulse::Quiet, false)
    }

    /// 这一轮结束了：忘掉「本轮起的、还没落定的工具」，**保留**基线。
    ///
    /// 调用方在会话离开「回复中」时调（不论走的是新等待、谓词说停、工具中止、手机停止
    /// 还是天花板）。一轮结束之后，它留下的 `loading` 工具不再是任何证据；不清的话，
    /// 下一轮点亮后 [`pulse`](Self::pulse) 会拿这条残骸把会话续命到天花板。
    /// 基线要留：忘了基线，下一拍就是「首次见到」，之后每条历史气泡都算新的。
    pub fn settle(&self, composer_id: &str) {
        if let Some(cell) = self
            .cells
            .lock()
            .expect("liveness lock poisoned")
            .get_mut(composer_id.trim())
        {
            cell.unsettled.clear();
        }
    }

    /// 探一拍。
    ///
    /// **第一次见到这个 composer 只记基线、不取正文。** 一个 1573 气泡的长对话整份
    /// 取回来是 13 MB / 141 ms（`docs/plans/2026-08-04-cursor-process-mirror.md` §1.3），
    /// 而那些历史气泡与本轮死活毫无关系。首次那一下报什么由调用方给：
    /// 「用户刚发送」当它在动，「主动发现」当它安静。
    ///
    /// `sustain` = 没有新气泡时要不要拿「本轮起的未落定工具」续命。回复中路径要，
    /// 发现路径不要（理由见 [`pulse_since_baseline`](Self::pulse_since_baseline)）。
    fn pulse_with(&self, composer_id: &str, first_sight: Pulse, sustain: bool) -> Pulse {
        let composer_id = composer_id.trim();
        if composer_id.is_empty() {
            return Pulse::Unavailable;
        }
        // 只查 key 的前缀范围查询，实测 1573 行 1.5 ms——每秒一次付得起的就是它。
        let Ok(ids) = self.source.list_bubble_ids(composer_id) else {
            return Pulse::Unavailable;
        };

        let mut cells = self.cells.lock().expect("liveness lock poisoned");
        let Some(cell) = cells.get_mut(composer_id) else {
            // 基线为空 = Cursor 库里根本没有这个对话，多半这条会话的 id 不是
            // Composer 会话格式。报 `Unavailable` 让状态机别把「探不到」当成停。
            if ids.is_empty() {
                return Pulse::Unavailable;
            }
            cells.insert(
                composer_id.to_string(),
                Cell {
                    seen: ids.into_iter().collect(),
                    unsettled: BTreeSet::new(),
                    baseline_at: (self.clock)(),
                    last_fresh_at: None,
                },
            );
            return first_sight;
        };

        let fresh: Vec<String> = ids
            .iter()
            .filter(|id| !cell.seen.contains(*id))
            .take(MAX_FRESH_BODIES)
            .cloned()
            .collect();

        if !fresh.is_empty() {
            // 新气泡本身就是「在动」的证据。取正文只为把其中还没落定的工具记下来，
            // 好在接下来那段「一个新气泡都不出现」的长工具里继续算它活着。
            let steps = self
                .source
                .fetch_bubbles(composer_id, &fresh)
                .ok()
                .map(|rows| digest(&rows).steps)
                .unwrap_or_default();
            if !steps.is_empty() {
                cell.note(&steps);
                if let Some(newest) = steps
                    .iter()
                    .filter_map(|step| super::model::iso_utc_to_ms(&step.created_at))
                    .max()
                {
                    cell.last_fresh_at =
                        Some(cell.last_fresh_at.map_or(newest, |old| old.max(newest)));
                }
            }
            // 取不回正文也算见过：这里判的是死活，丢一步不影响结论，而留着重试
            // 会让同一批 id 每轮都被捞一次。
            cell.seen.extend(ids);
            // 第二轮点停止时，工具气泡常直接以 error 落库（从没被我们扫到 loading）。
            // 当成普通 Moved 的话下一拍就是 Quiet，侧栏要卡几秒。
            if cell.unsettled.is_empty() && steps.iter().any(super::model::Step::is_aborted) {
                return Pulse::Aborted;
            }
            return Pulse::Moved;
        }

        // 发现路径到此为止：没有新气泡就是安静，未落定的工具不归它管。
        if !sustain {
            return Pulse::Quiet;
        }

        if cell.unsettled.is_empty() {
            // 没有新气泡、也没有工具在跑：思考期就是这样，本身不是停止证据。
            // 但「模型正在思考/写正文时点停止」也是这样——Cursor 不落半截气泡（实测
            // `db54938b`：最后一个工具完成 6 秒后中止，库里只多了头上的 aborted）。
            // 两者唯一的区别在对话头：中止时刻晚于本轮最后一次活动，就是这一轮被掐了。
            return if self.aborted_after(cell, composer_id) {
                Pulse::Aborted
            } else {
                Pulse::Quiet
            };
        }

        // 没有新气泡，但本轮起的工具还挂着。
        //
        // Cursor 起手就把工具气泡按 `status:"loading"` 落库，跑完**原地改写同一个
        // bubbleId** 补上 `completed`/`error`。只按 id 差集看的话，一个五分钟的终端
        // 命令期间我们一个字都读不到，然后把正在干活的会话误判成收工。
        let stale: Vec<String> = cell
            .unsettled
            .iter()
            .take(MAX_UNSETTLED_REREADS)
            .cloned()
            .collect();
        let Ok(rows) = self.source.fetch_bubbles(composer_id, &stale) else {
            return Pulse::Unavailable;
        };
        let steps = digest(&rows).steps;
        cell.note(&steps);
        if cell.unsettled.is_empty() {
            // 本轮工具全落定：正常 completed 这一拍算动过；error/cancelled 是点停止。
            if steps.iter().any(super::model::Step::is_aborted) {
                return Pulse::Aborted;
            }
            return Pulse::Moved;
        }

        // 还有工具没落定。它们真的还在跑，还是这一轮已经被掐掉、Cursor 没回头改写它们？
        // 后者是实测常态：点停止时正在跑的工具会永远停在 `loading`。库里唯一能分辨的
        // 是对话头上的中止时刻——早于它的 `loading` 工具就是死的。
        let killed = match self.source.fetch_header_facts(composer_id) {
            Ok(Some(facts)) => abort_moment(&facts)
                .map(|aborted_at| cell.bury(&steps, aborted_at))
                .unwrap_or(false),
            // 读不到头 = 不知道，维持原判。
            Ok(None) | Err(_) => false,
        };
        if killed && cell.unsettled.is_empty() {
            return Pulse::Aborted;
        }
        Pulse::Moved
    }

    /// 对话头说这一轮在**我们看着的时候**被中止了：中止时刻晚于本轮最后一次活动
    /// （基线时刻与最新一条新气泡二者取大）。旧账（中止早于基线）与「中止后又跑起来」
    /// （新气泡晚于中止，或检查点已越过中止——见 [`abort_moment`]）都不算。
    /// 读不到头 = 不知道 = 不算。
    fn aborted_after(&self, cell: &Cell, composer_id: &str) -> bool {
        let Ok(Some(facts)) = self.source.fetch_header_facts(composer_id) else {
            return false;
        };
        abort_moment(&facts).is_some_and(|aborted_at| aborted_at > cell.last_activity_at())
    }

    /// 丢掉不再需要的基线。调用方每拍传一次当前还在回复中的目标。
    ///
    /// 不自己按时间过期是因为「谁还在回复中」只有状态机知道，两边各记一份迟早分叉。
    pub fn retain(&self, keep: &BTreeSet<String>) {
        self.cells
            .lock()
            .expect("liveness lock poisoned")
            .retain(|composer_id, _| keep.contains(composer_id));
    }
}

impl Cell {
    /// 按解析结果更新未落定名单。
    fn note(&mut self, steps: &[super::model::Step]) {
        for step in steps {
            if step.is_settled() {
                self.unsettled.remove(&step.bubble_id);
            } else {
                self.unsettled.insert(step.bubble_id.clone());
            }
        }
    }

    /// 把「死在中止之前」的工具从未落定名单里埋掉。返回是否埋了至少一条。
    ///
    /// 只看这一拍重读过的 `steps`（有 `createdAt` 才比得了）；`createdAt` 解析不出、
    /// 或等于/晚于中止时刻的都留着——中止与工具同批落盘时二者可能几乎相等，用严格小于，
    /// 宁可多亮到天花板也不误停。
    fn bury(&mut self, steps: &[super::model::Step], aborted_at: i64) -> bool {
        let mut buried = false;
        for step in steps {
            if step.is_settled() || !self.unsettled.contains(&step.bubble_id) {
                continue;
            }
            let Some(created_at) = super::model::iso_utc_to_ms(&step.created_at) else {
                continue;
            };
            if created_at < aborted_at {
                self.unsettled.remove(&step.bubble_id);
                buried = true;
            }
        }
        buried
    }
}

/// 对话头里的「中止时刻」：这一轮已被掐掉，并且掐在最后一次检查点之后。
///
/// 依据（2026-09-06 本机 44 个对话头实测）：
/// - `status:"aborted"` 会**残留**——中止过一次、之后重新发问并正常跑着的对话头上仍是它，
///   所以它单独不能当「此刻已停」；
/// - 但 `lastUpdatedAt` 只在元数据变更时动，中止是其中一种；运行中的对话
///   `conversationCheckpointLastUpdatedAt` 持续推进、会超过残留的 `lastUpdatedAt`。
///   两条合起来：`aborted` 且 `lastUpdatedAt > convCkpt` = 最后一次检查点之后被中止，
///   此后没再动过；`lastUpdatedAt` 就是中止时刻。
///
/// 三个字段任一缺失 / 不是数字 → `None`（不知道）。`generatingBubbleIds` 恒空、
/// 不能用，早有实测（`docs/plans/2026-08-04-cursor-process-mirror.md`）。
pub(crate) fn abort_moment(header: &serde_json::Value) -> Option<i64> {
    if header.get("status").and_then(serde_json::Value::as_str) != Some("aborted") {
        return None;
    }
    // 补丁侧实测 JS 偶有浮点，别让 as_i64 把它整成缺失。
    let ms = |key: &str| {
        let v = header.get(key)?;
        v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))
    };
    let last_updated = ms("lastUpdatedAt")?;
    let checkpoint = ms("conversationCheckpointLastUpdatedAt")?;
    (last_updated > checkpoint).then_some(last_updated)
}

#[cfg(test)]
mod tests {
    use super::super::store::testing::FakeBubbles;
    use super::*;
    use serde_json::{json, Value};

    fn tool(status: Option<&str>, at: &str) -> Value {
        let mut data = json!({ "name": "run_terminal_command_v2", "params": {} });
        if let Some(status) = status {
            data["status"] = json!(status);
        }
        json!({ "type": 2, "capabilityType": 15, "createdAt": at, "toolFormerData": data })
    }

    fn text(body: &str, at: &str) -> Value {
        json!({ "type": 2, "createdAt": at, "text": body })
    }

    /// 造一个只有 `c1` 一个对话的探针，外加那份气泡源好在测试里继续往里塞。
    fn probe_over(rows: &[(&str, Value)]) -> (LivenessProbe, Arc<FakeBubbles>) {
        let source = Arc::new(FakeBubbles::default());
        for (id, value) in rows {
            source.insert("c1", id, value.clone());
        }
        (LivenessProbe::new(source.clone()), source)
    }

    fn fetches(source: &FakeBubbles) -> usize {
        *source.fetch_calls.lock().unwrap()
    }

    /// 主动发现那条路径的第一拍**必须报安静**。
    ///
    /// 侧栏上每个 composer 会话都会被轮着探一遍；照 `pulse` 那种「刚开始看先当它在动」
    /// 的乐观口径，第一次探到就会把它们统统点亮成「回复中」——一个凭空的假阳性，
    /// 而且比原来的「离线」更糟：它是**错的**，不只是缺信息。
    #[test]
    fn discovery_treats_a_first_sight_as_quiet() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-08-12T10:00:00Z"))]);

        assert_eq!(
            probe.pulse_since_baseline("c1"),
            Pulse::Quiet,
            "第一次见到不算证据"
        );
        assert_eq!(fetches(&source), 0, "基线不该取任何正文");

        // 真的冒出新气泡才算动。
        source.insert("c1", "b2", text("新的一句", "2026-08-12T10:00:05Z"));
        assert_eq!(probe.pulse_since_baseline("c1"), Pulse::Moved);
        // 之后安静下来就是安静。
        assert_eq!(probe.pulse_since_baseline("c1"), Pulse::Quiet);
    }

    /// 第一拍只记基线，**一条正文都不取**。
    ///
    /// 首次探一个上千气泡的长对话是唯一会一次要 13 MB 的场合，而那些历史气泡
    /// 与本轮死活无关。撑回「首拍就取正文」这条会红。
    #[test]
    fn the_first_pulse_only_takes_a_baseline() {
        let (probe, source) = probe_over(&[
            ("b1", text("老对话", "2026-08-12T10:00:00Z")),
            ("b2", tool(Some("completed"), "2026-08-12T10:00:01Z")),
        ]);

        assert_eq!(probe.pulse("c1"), Pulse::Moved, "刚开始看先当它在动");
        assert_eq!(fetches(&source), 0, "基线不该取任何正文");

        // 基线之后没有新气泡，也没有本轮起的工具 -> 静了。
        assert_eq!(probe.pulse("c1"), Pulse::Quiet);
        assert_eq!(fetches(&source), 0, "没有新气泡时连正文都不该碰");
    }

    /// 新气泡 = 在动。
    #[test]
    fn a_new_bubble_counts_as_movement() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-08-12T10:00:00Z"))]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        assert_eq!(probe.pulse("c1"), Pulse::Quiet);

        source.insert("c1", "b2", text("新回复", "2026-08-12T10:01:00Z"));
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        // 同一条不会被数第二次。
        assert_eq!(probe.pulse("c1"), Pulse::Quiet);
    }

    /// 一个跑很久的工具期间**一个新气泡都不出现**，但它显然还在干活。
    ///
    /// 这一条是整个探针存在的理由：只看「多久没有新气泡」会把长工具误判成收工。
    #[test]
    fn a_long_running_tool_keeps_the_session_alive() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-08-12T10:00:00Z"))]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);

        source.insert("c1", "b2", tool(Some("loading"), "2026-08-12T10:01:00Z"));
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "工具刚起");

        // 之后好几拍都没有新气泡，工具还挂着——必须继续算活着。
        for _ in 0..5 {
            assert_eq!(probe.pulse("c1"), Pulse::Moved, "长工具期间不能判成静默");
        }

        // 工具原地改写成落定态：这一拍是变化，再下一拍才安静。
        source.insert("c1", "b2", tool(Some("completed"), "2026-08-12T10:01:00Z"));
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        assert_eq!(probe.pulse("c1"), Pulse::Quiet);
    }

    #[test]
    fn a_tool_aborted_in_cursor_is_not_just_quiet() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-08-12T10:00:00Z"))]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);

        source.insert("c1", "b2", tool(Some("loading"), "2026-08-12T10:01:00Z"));
        assert_eq!(probe.pulse("c1"), Pulse::Moved);

        source.insert("c1", "b2", tool(Some("error"), "2026-08-12T10:01:00Z"));
        assert_eq!(
            probe.pulse("c1"),
            Pulse::Aborted,
            "点停止把本轮工具写成 error，不是普通落定"
        );
        assert_eq!(probe.pulse("c1"), Pulse::Quiet);
    }

    #[test]
    fn a_fresh_error_bubble_is_an_abort_not_a_move() {
        // 第二轮点停止：工具从没以 loading 进过探针，直接以 error 出现。
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-08-12T10:00:00Z"))]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        assert_eq!(probe.pulse("c1"), Pulse::Quiet);

        source.insert("c1", "b2", tool(Some("error"), "2026-08-12T10:02:00Z"));
        assert_eq!(
            probe.pulse("c1"),
            Pulse::Aborted,
            "直接落成 error 的新工具就是点停止，不能先报 Moved 再卡 Quiet"
        );
    }

    /// 基线之前就停在 `loading` 的残骸不算本轮的证据。
    ///
    /// 实测每个对话都攒得下一两个跑到一半被打断的工具。把它们算进来的话，
    /// 之后每一次回复都会被钉死在「回复中」直到撞天花板。
    #[test]
    fn a_stale_loading_tool_from_before_the_baseline_is_not_evidence() {
        let (probe, _) = probe_over(&[
            ("b1", text("老对话", "2026-08-12T10:00:00Z")),
            ("b2", tool(Some("loading"), "2026-08-12T09:00:00Z")),
        ]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "首拍记基线");
        assert_eq!(probe.pulse("c1"), Pulse::Quiet, "残骸落在基线里，不该续命");
    }

    /// 读不了库、或这个 id 在库里根本没有对话，都要报 `Unavailable`。
    ///
    /// 状态机把 `Unavailable` 当空操作：探不到 ≠ 停了。报成 `Quiet` 也一样不收，
    /// 但调用方仍要分清「没这个对话」和「这个对话这拍没动静」。
    #[test]
    fn nothing_to_read_degrades_to_unavailable() {
        let (probe, source) = probe_over(&[("b1", text("在的", "2026-08-12T10:00:00Z"))]);
        assert_eq!(
            probe.pulse("nobody"),
            Pulse::Unavailable,
            "库里没有这个对话"
        );
        assert_eq!(probe.pulse("   "), Pulse::Unavailable, "空 composerId");

        *source.fail.lock().unwrap() = Some("database is locked".into());
        assert_eq!(probe.pulse("c1"), Pulse::Unavailable, "读库失败");
    }

    /// 一轮结束（任何出口）→ `settle`：本轮遗留的 `loading` 工具不再续命，但基线要留着。
    ///
    /// 这是 2026-09-06 那个「每 30 分钟重亮一次」的直接修复：天花板只清状态机里的
    /// 标记，探针里那条残骸不清，下一轮就又拿它续命到天花板。
    #[test]
    fn settle_forgets_open_tools_but_keeps_the_baseline() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-08-12T10:00:00Z"))]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "首拍记基线");

        source.insert("c1", "b2", tool(Some("loading"), "2026-08-12T10:01:00Z"));
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "工具刚起");
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "长工具期间靠它续命");

        probe.settle("c1");
        assert_eq!(
            probe.pulse("c1"),
            Pulse::Quiet,
            "这一轮已经结束，同一条 loading 残骸不能再续命"
        );
        assert_eq!(probe.pulse("c1"), Pulse::Quiet);

        // 基线没丢：b1/b2 都不算新的，只有真的新气泡才算动。
        source.insert("c1", "b3", text("新的一句", "2026-08-12T10:05:00Z"));
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "新气泡照常算动");
        assert_eq!(
            probe.pulse("c1"),
            Pulse::Quiet,
            "b3 已经在 seen 里，b2 也仍不算证据"
        );

        // 对不认识的 composer 调 settle 不该炸。
        probe.settle("nobody");
    }

    /// 发现路径只认新气泡：一条还挂着的 `loading` 工具是续命证据，不是点亮证据。
    ///
    /// 同一个 cell 上，`pulse`（回复中路径）照旧靠它续命——两条路径读同一份账，
    /// 只是各自认的证据不同。
    #[test]
    fn discovery_does_not_light_from_a_tool_that_is_still_loading() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-08-12T10:00:00Z"))]);
        assert_eq!(
            probe.pulse_since_baseline("c1"),
            Pulse::Quiet,
            "首拍只建基线"
        );

        source.insert("c1", "b2", tool(Some("loading"), "2026-08-12T10:01:00Z"));
        assert_eq!(
            probe.pulse_since_baseline("c1"),
            Pulse::Moved,
            "新气泡本身算动"
        );
        for _ in 0..5 {
            assert_eq!(
                probe.pulse_since_baseline("c1"),
                Pulse::Quiet,
                "发现路径不拿未落定工具当点亮证据"
            );
        }
        assert_eq!(
            probe.pulse("c1"),
            Pulse::Moved,
            "回复中路径仍然靠这条工具续命"
        );
        assert_eq!(probe.pulse_since_baseline("c1"), Pulse::Quiet);
    }

    fn aborted_header(last_updated_at: i64, checkpoint_at: i64) -> Value {
        json!({
            "status": "aborted",
            "lastUpdatedAt": last_updated_at,
            "conversationCheckpointLastUpdatedAt": checkpoint_at,
            "generatingBubbleIds": [],
        })
    }

    /// 2026-09-06 `d156b2d9` 原样：工具 10:05:18Z 起、永远 loading；对话头 18:05:53 本地
    /// 被中止、最后检查点停在 10:05:18Z。库里能分辨「死残骸」与「长工具」的只有这个。
    #[test]
    fn an_aborted_header_kills_tools_started_before_the_abort() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-09-06T09:41:01Z"))]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);

        source.insert(
            "c1",
            "b2",
            tool(Some("loading"), "2026-09-06T10:05:18.348Z"),
        );
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "工具刚起");
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "头还没说中止，当它在跑");

        // 18:05:53.826 本地 = 1788689153826；检查点 10:05:18.699Z = 1788689118699。
        source.set_header("c1", aborted_header(1_788_689_153_826, 1_788_689_118_699));
        assert_eq!(
            probe.pulse("c1"),
            Pulse::Aborted,
            "中止时刻之前起的 loading 工具是死的，这一轮该当场收掉"
        );
        assert_eq!(probe.pulse("c1"), Pulse::Quiet, "埋掉之后不再续命");
    }

    /// `be76a1a9` 原样：头上残留着上一次中止，但之后又起了新工具、且检查点在推进——
    /// 它在跑。中止时刻**之后**起的工具不能埋。
    #[test]
    fn a_tool_started_after_the_abort_is_still_alive() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-09-06T11:00:00Z"))]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        // 上一次中止：11:34:27Z；此时检查点更早，头部形状与 d156b2d9 一样。
        source.set_header("c1", aborted_header(1_788_694_467_705, 1_788_694_400_000));

        // 中止之后起的新工具。
        source.insert(
            "c1",
            "b2",
            tool(Some("loading"), "2026-09-06T11:42:41.532Z"),
        );
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "新气泡");
        for _ in 0..3 {
            assert_eq!(
                probe.pulse("c1"),
                Pulse::Moved,
                "起于中止时刻之后的工具是活的，得续命"
            );
        }
    }

    /// 运行中的对话头上常残留着 `aborted`；只要检查点比 `lastUpdatedAt` 新，就说明
    /// 中止之后又跑起来了，这时不能拿残留的 `aborted` 去埋任何工具。
    #[test]
    fn a_running_conversation_with_a_stale_aborted_status_is_not_killed() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-09-06T11:00:00Z"))]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        source.insert("c1", "b2", tool(Some("loading"), "2026-09-06T11:10:00Z"));
        assert_eq!(probe.pulse("c1"), Pulse::Moved);

        // status=aborted，lastUpdatedAt 晚于工具，但检查点更晚 → 守卫拦住。
        source.set_header("c1", aborted_header(1_788_694_467_705, 1_788_694_500_000));
        for _ in 0..3 {
            assert_eq!(
                probe.pulse("c1"),
                Pulse::Moved,
                "检查点在 lastUpdatedAt 之后推进过 = 中止后又跑起来了，不能埋"
            );
        }

        // 头上根本不是 aborted 也一样不埋。
        source.set_header(
            "c1",
            json!({ "status": "completed", "lastUpdatedAt": 1_788_694_600_000_i64,
                    "conversationCheckpointLastUpdatedAt": 1_788_694_500_000_i64 }),
        );
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
    }

    /// 读不到头（老版本气泡源、键不存在、值是 NULL）时行为一字不变：靠工具续命到天花板。
    #[test]
    fn no_header_keeps_the_old_behaviour() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-09-06T11:00:00Z"))]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        source.insert("c1", "b2", tool(Some("loading"), "2026-09-06T11:10:00Z"));
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        for _ in 0..3 {
            assert_eq!(probe.pulse("c1"), Pulse::Moved);
        }
        assert!(
            *source.header_calls.lock().unwrap() > 0,
            "有未落定工具的续命拍才会去问头"
        );
        // 头字段残缺（缺检查点）同样不知道 → 不埋。
        source.set_header(
            "c1",
            json!({ "status": "aborted", "lastUpdatedAt": 1_788_694_600_000_i64 }),
        );
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        // 中止与工具落盘时刻相等：严格小于才埋，相等不埋。11:10:00Z = 1788693000000。
        source.set_header("c1", aborted_header(1_788_693_000_000, 1_788_692_000_000));
        assert_eq!(
            probe.pulse("c1"),
            Pulse::Moved,
            "11:10:00Z 恰等于中止时刻，不埋"
        );
    }

    /// 时钟可拨的探针：`now` 是共享的原子毫秒，测试随时拨动。
    fn probe_over_at(
        rows: &[(&str, Value)],
        now: &Arc<std::sync::atomic::AtomicI64>,
    ) -> (LivenessProbe, Arc<FakeBubbles>) {
        let source = Arc::new(FakeBubbles::default());
        for (id, value) in rows {
            source.insert("c1", id, value.clone());
        }
        let clock = Arc::clone(now);
        let probe = LivenessProbe::with_clock(
            source.clone(),
            Box::new(move || clock.load(std::sync::atomic::Ordering::Relaxed)),
        );
        (probe, source)
    }

    /// 3b · `db54938b` 原样：最后一个工具 18:22:41 完成，用户 18:22:47 在模型思考时点停止，
    /// Cursor 没落任何半截气泡，库里只多了头上的 aborted。没有工具在跑的 Quiet 拍也要问头。
    #[test]
    fn a_stop_during_thinking_ends_replying_from_the_header_alone() {
        // 基线记在 18:22:00 本地（1788690120000）。
        let now = Arc::new(std::sync::atomic::AtomicI64::new(1_788_690_120_000));
        let (probe, source) =
            probe_over_at(&[("b1", text("老对话", "2026-09-06T10:00:00Z"))], &now);
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "首拍记基线");

        // 一条工具跑完落定：新气泡 → Moved；之后安静。
        source.insert(
            "c1",
            "b2",
            tool(Some("completed"), "2026-09-06T10:22:41.729Z"),
        );
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        assert_eq!(
            probe.pulse("c1"),
            Pulse::Quiet,
            "头还没说中止：思考期就是安静"
        );

        // 18:22:47.486 中止，检查点停在 18:22:42.362。
        source.set_header("c1", aborted_header(1_788_690_167_486, 1_788_690_162_362));
        assert_eq!(
            probe.pulse("c1"),
            Pulse::Aborted,
            "中止晚于本轮最后一次活动（18:22:41 那条工具）= 这一轮被掐了"
        );
    }

    /// 3b · 基线之后一条新气泡都没见过（用户经 Linger 回复、模型纯思考、然后点停止）：
    /// 拿基线时刻当本轮起点，中止晚于它就算。
    #[test]
    fn a_stop_before_any_new_bubble_is_judged_against_the_baseline() {
        let now = Arc::new(std::sync::atomic::AtomicI64::new(1_788_690_120_000));
        let (probe, source) =
            probe_over_at(&[("b1", text("老对话", "2026-09-06T10:00:00Z"))], &now);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        assert_eq!(probe.pulse("c1"), Pulse::Quiet);

        source.set_header("c1", aborted_header(1_788_690_167_486, 1_788_690_100_000));
        assert_eq!(
            probe.pulse("c1"),
            Pulse::Aborted,
            "中止在基线之后，本轮被掐"
        );
    }

    /// 3b · 旧账不算：头上的中止早于本轮基线（很久以前停过、之后由 Linger 回复重新推进），
    /// 这一轮安静就只是安静。
    #[test]
    fn an_abort_older_than_this_round_is_not_evidence() {
        let now = Arc::new(std::sync::atomic::AtomicI64::new(1_788_690_120_000));
        let (probe, source) =
            probe_over_at(&[("b1", text("老对话", "2026-09-06T10:00:00Z"))], &now);
        // 中止 18:05:53、检查点 18:05:18——都早于 18:22:00 的基线。
        source.set_header("c1", aborted_header(1_788_689_153_826, 1_788_689_118_699));
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "首拍");
        for _ in 0..3 {
            assert_eq!(probe.pulse("c1"), Pulse::Quiet, "中止早于基线，是旧账");
        }
    }

    /// 3b · 中止之后又冒出新气泡 = 用户重新发问了；即便检查点还没来得及越过中止时刻，
    /// 新气泡本身就把「最后一次活动」推到了中止之后，不能再判停。
    #[test]
    fn a_fresh_bubble_after_the_abort_means_the_conversation_resumed() {
        let now = Arc::new(std::sync::atomic::AtomicI64::new(1_788_690_120_000));
        let (probe, source) =
            probe_over_at(&[("b1", text("老对话", "2026-09-06T10:00:00Z"))], &now);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        // 18:22:47 中止（检查点更早）→ 这一拍会判停。
        source.set_header("c1", aborted_header(1_788_690_167_486, 1_788_690_100_000));
        assert_eq!(probe.pulse("c1"), Pulse::Aborted);

        // 18:23:10 用户在 Cursor 里重新发问：新气泡到了，头还是那份旧的 aborted。
        source.insert(
            "c1",
            "b2",
            json!({ "type": 1, "createdAt": "2026-09-06T10:23:10.000Z", "text": "再来" }),
        );
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "新气泡");
        for _ in 0..3 {
            assert_eq!(
                probe.pulse("c1"),
                Pulse::Quiet,
                "最后一次活动已在中止之后，旧的 aborted 不再是证据"
            );
        }
    }

    #[test]
    fn abort_moment_reads_the_three_header_fields_together() {
        assert_eq!(abort_moment(&aborted_header(200, 100)), Some(200));
        assert_eq!(
            abort_moment(&aborted_header(100, 200)),
            None,
            "检查点更新 = 中止后又跑了"
        );
        assert_eq!(abort_moment(&aborted_header(100, 100)), None);
        assert_eq!(
            abort_moment(
                &json!({ "status": "completed", "lastUpdatedAt": 200, "conversationCheckpointLastUpdatedAt": 100 })
            ),
            None
        );
        assert_eq!(
            abort_moment(&json!({ "status": "aborted", "lastUpdatedAt": 200 })),
            None,
            "缺检查点"
        );
        assert_eq!(
            abort_moment(
                &json!({ "status": "aborted", "conversationCheckpointLastUpdatedAt": 100 })
            ),
            None
        );
        assert_eq!(
            abort_moment(
                &json!({ "status": "aborted", "lastUpdatedAt": 200.0, "conversationCheckpointLastUpdatedAt": 100.0 })
            ),
            Some(200),
            "JS 侧浮点也认"
        );
        assert_eq!(abort_moment(&json!(null)), None);
    }

    /// `retain` 之后基线要真的没了——下一拍会重新记一份。
    #[test]
    fn retain_drops_the_baseline_of_sessions_that_stopped_replying() {
        let (probe, source) = probe_over(&[("b1", text("老对话", "2026-08-12T10:00:00Z"))]);
        assert_eq!(probe.pulse("c1"), Pulse::Moved);
        assert_eq!(probe.pulse("c1"), Pulse::Quiet);

        probe.retain(&BTreeSet::new());
        source.insert("c1", "b2", text("这条落在新基线里", "2026-08-12T10:01:00Z"));
        assert_eq!(probe.pulse("c1"), Pulse::Moved, "重新记基线");
        assert_eq!(probe.pulse("c1"), Pulse::Quiet, "b2 已经在新基线里了");
    }
}
