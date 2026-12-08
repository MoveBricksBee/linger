//! 实时镜像 Cursor 会话的思考与执行过程。
//!
//! 计划见 `docs/plans/2026-08-04-cursor-process-mirror.md`。
//!
//! linger 做这件事比别人省一大截：**它不需要猜是哪个对话**。批量派发时每个任务本来就
//! 带着 `composerId`（`TaskInfo.composer_id`，已经经 `to_progress` 给到前端），
//! 键在手里。
//!
//! 订阅制：只轮询前端正在看的那个对话，不订阅就一次查询都不发。
//! 一次查询 1.5 ms 很便宜，但乘以 50 个任务再乘以每秒一次就不便宜了，
//! 而用户同一时刻只看得过来一个。

pub mod liveness;
pub mod model;
pub mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use model::{digest, iso_utc_to_ms, Step, StepKind};
use store::BubbleSource;

fn mirror_skips_cursor_db(composer_id: &str) -> bool {
    crate::platforms::grok::mirror_is_memory(composer_id)
        || crate::platforms::is_chatgpt_id(composer_id)
        || crate::platforms::acp_cli::spec_for_id(composer_id).is_some()
        || crate::platforms::is_antigravity_id(composer_id)
}

/// 轮询间隔随「最近动过没」定档。热路径是「只取 key」的范围查询，实测 144 行 0.28 ms、
/// 1573 行 1.5 ms，而且每拍前面还挡着一道微秒级的 `data_version` 闸（见 [`MirrorRuntime::sweep`]）
/// ——库没变这一拍连 key 都不查。所以跟到 100 ms 几乎不花钱；而 Cursor 一刷盘，
/// ≤100 ms 就上屏。
///
/// 原先是 250 ms、**一轮没动就退到 1 s**、八轮退 2 s。2026-09-07 实测 Cursor 3.18.9
/// 成批刷盘、间隔 2.6–19.4 s，于是几乎每次刷盘都撞在 1–2 s 的拍上——在 Cursor 自己的
/// 批处理延迟之上再白叠 0.5–1 s。
const TICK_HOT: Duration = Duration::from_millis(100);
const TICK_WARM: Duration = Duration::from_millis(500);
const TICK_ASLEEP: Duration = Duration::from_millis(2000);
/// 最后一次变化之后保持 [`TICK_HOT`] 多久。30 s 盖得住一轮里工具之间的全部空档
/// （刷盘间隔最长实测 19.4 s）。
const HOT_FOR_MS: i64 = 30_000;
/// 再之后退到 [`TICK_WARM`]，直到这么久没动才睡到 [`TICK_ASLEEP`]。
const WARM_FOR_MS: i64 = 300_000;
/// 空壳气泡（认得出形状、正文还没填）最多等多久才放弃。实测 5.7 s 就填上了，但真库里
/// 也确有永远空着的收尾占位气泡，不能无限等；3 分钟之后仍空的就当它本来就是空的。
const PENDING_GRACE_MS: i64 = 180_000;
/// 思考等 `thinkingDurationMs` 落定最多等多久：没时长前端画成「正在思考」一直转，
/// 而一段长思考真能想两三分钟。与空壳同一档。
const THINK_GRACE_MS: i64 = PENDING_GRACE_MS;
/// 正文改写之后再跟读多久。实测 0→69 字一次填满，但长回答会不会流式半截落库没有样本，
/// 留 20 s 兜住——半截定格在界面上就是「回复被吃了一半」。
const TEXT_REREAD_MS: i64 = 20_000;
/// 一轮最多重读多少个空壳。
const MAX_PENDING_REREADS: usize = 16;

/// 一次最多回多少步。历史很长的对话没必要整份推给前端——它只看得见最后一屏。
const MAX_STEPS: usize = 200;
/// 后端自己留多少步。只留一屏的话，`MAX_STEPS` 那条边界上的步骤会因为
/// 新气泡乱序落库而反复进出；留两屏给排序一点余量，同时**把内存钉死**——
/// 原先是订阅多久就攒多久，一个跑了几千步的会话能攒出几 MB 且再也不释放。
const RETAIN_STEPS: usize = MAX_STEPS * 2;
/// 取正文时一批多少个。首次订阅一个长对话是唯一会一次性要上千个气泡的场合，
/// 实测 1573 个气泡的正文是 13 MB 原文，解析成 `Value` 还要再翻几倍——
/// 分批之后峰值内存与对话长度无关。
const FETCH_CHUNK: usize = 256;
/// 一个「列得出键、取不到正文」的气泡最多重试几轮。
///
/// 上界是必须的：正文永远读不出来的气泡（不是 JSON、已被删）不该每秒都去捞一次。
const MAX_FETCH_MISSES: u32 = 3;
/// 一轮最多重读多少个「还没落定」的工具气泡。
///
/// 同一时刻正常只有一两个工具在跑，这个数是给残骸留的余量：实测每个对话都攒得下
/// 一两个永远停在 `loading` 的气泡（跑到一半被打断的），它们会一直待在重读名单上。
const MAX_UNSETTLED_REREADS: usize = 16;

/// 这一轮要不要把快照拼出来。
///
/// 拼一份就是把最多 [`MAX_STEPS`] 步连同各自的正文重新组成一棵 JSON——而没变化的那一轮
/// 根本没人要它：轮询线程拿到 `changed == false` 就直接丢。面板开着、对话闲着是常态，
/// 白拼再扔的那一份于是每轮都发生一次。
#[derive(Clone, Copy, PartialEq)]
enum Want {
    /// 调用方一定要，而且要整份带正文（订阅、以及前端发现自己漏了一帧时的重取）。
    Full,
    /// 只有真变了才要，且只带前端还没有的那几步。
    DeltaIfChanged,
}

pub trait MirrorEmitter: Send + Sync {
    fn emit(&self, snapshot: &Value);
}

pub struct SilentEmitter;

impl MirrorEmitter for SilentEmitter {
    fn emit(&self, _snapshot: &Value) {}
}

#[derive(Default)]
struct Watched {
    /// 已经解析过的气泡 id。增量的依据。
    seen: BTreeSet<String>,
    /// 列得出键、正文却没取回来的气泡 → 试过几次。到 [`MAX_FETCH_MISSES`] 就收进
    /// `seen` 认栽，免得一个永远读不出来的气泡每秒都被捞一次。
    misses: BTreeMap<String, u32>,
    steps: Vec<Step>,
    /// 因为超过 [`RETAIN_STEPS`] 而丢掉的老步骤数。只为把 `totalSteps` 报准——
    /// 前端拿它减出「更早的 N 步已省略」。
    dropped: usize,
    /// 前端手上已经有正文的那些气泡。增量推送只带不在这里面的。
    ///
    /// 一步被**改写**（工具从 `loading` 变 `completed`）就要从这里划掉，
    /// 否则前端会一直显示旧的那份。
    sent: BTreeSet<String>,
    unknown: BTreeMap<String, usize>,
    /// 上一次成功读到的气泡总数。
    total: usize,
    error: Option<String>,
    /// 空壳气泡（`model::Digest::pending`）→ 从几点起空着（它自己的 `createdAt`，
    /// 解析不出就按首次见到的时刻）。不在 `seen` 里，每拍重读；空过 [`PENDING_GRACE_MS`]
    /// 就放弃、记进 `seen`。
    pending: BTreeMap<String, i64>,
    /// Grok 内存流的帧序号。缺省 `None` = Cursor 补丁那路，不按序号丢帧。
    stream_seq: Option<u64>,
    /// 非工具步「还要跟读到几点」：思考等时长、正文防半截（见 [`reread_window`]）。
    /// 到点即删；工具不在这里——它们按 `status` 判落定。
    reread_until: BTreeMap<String, i64>,
}

/// 一个非工具步落地 / 改写之后，还要盯多久。`None` = 不用盯。
///
/// - 思考没时长：Cursor 想完才补 `thinkingDurationMs`，之前前端画成「正在思考」；
/// - 正文：实测先落空壳再填字（那段归 `pending`），填上之后是否还会流式续写没有样本，
///   给 [`TEXT_REREAD_MS`] 兜住；
/// - 用户消息、已有时长的思考：一次写定。
fn reread_window(step: &Step) -> Option<i64> {
    match step.kind {
        StepKind::Think if step.duration_ms.is_none() => Some(THINK_GRACE_MS),
        StepKind::Text => Some(TEXT_REREAD_MS),
        _ => None,
    }
}

/// 一步的 `createdAt` 换成毫秒；换不出来就用「现在」——宁可多盯一会儿，不要按 0 算成早已过期。
fn created_ms_or(step: &Step, now: i64) -> i64 {
    iso_utc_to_ms(&step.created_at).unwrap_or(now)
}

/// 库展开体和内存稿都是思考时，留更长的那份；库是空 / missing / none 则用内存。
fn prefer_longer_think_body(from_db: Value, from_mem: Value) -> Value {
    let db_text = (from_db.get("kind").and_then(Value::as_str) == Some("think"))
        .then(|| from_db.get("text").and_then(Value::as_str).unwrap_or(""))
        .unwrap_or("");
    let mem_text = from_mem.get("text").and_then(Value::as_str).unwrap_or("");
    if mem_text.chars().count() > db_text.chars().count() {
        from_mem
    } else {
        from_db
    }
}

impl Watched {
    /// 版本漂移判定。
    ///
    /// **有气泡却一步都认不出来** = `capabilityType` 那套内部值变了。
    /// 这时候必须明确报出来：显示一个空面板的话，用户会把它读成
    /// 「这个任务没干活」，然后去查一个根本不存在的问题。
    fn drift(&self) -> Option<String> {
        if self.total > 0 && self.steps.is_empty() {
            return Some(format!(
                "读到 {} 个气泡但一步都解析不出来，Cursor 可能升级过、内部字段变了（未识别：{}）",
                self.total,
                if self.unknown.is_empty() {
                    "无".to_string()
                } else {
                    self.unknown
                        .iter()
                        .map(|(k, n)| format!("{k} x{n}"))
                        .collect::<Vec<_>>()
                        .join("；")
                }
            ));
        }
        None
    }

    /// 记下这一轮读库失败，并回答「这条错是不是刚变的」。
    ///
    /// 同一条错误一直报下去不算变化：Cursor 一边写、我们一边撞锁是常态，
    /// 每秒推一次同样的红字只是刷屏。
    fn fail(&mut self, err: String) -> bool {
        let changed = self.error.as_deref() != Some(err.as_str());
        self.error = Some(err);
        changed
    }

    /// 收到新步骤之后把窗口收回 [`RETAIN_STEPS`]，丢掉的记进 `dropped`。
    ///
    /// **只在一轮的全部分批都并进来之后调**：`list_bubble_ids` 给的是键序（UUID，
    /// 与时间无关），分批之间的步骤在时间上是交错的，边收边裁会裁掉不该裁的。
    fn trim(&mut self) {
        if self.steps.len() <= RETAIN_STEPS {
            return;
        }
        let cut = self.steps.len() - RETAIN_STEPS;
        self.steps.drain(..cut);
        self.dropped += cut;
    }

    /// 拼一份推给前端的载荷。
    ///
    /// `order` 是窗口内的 bubbleId，**顺序由后端说了算**——前端照着它排，
    /// 不必也照抄一份「按 createdAt 再按 id」的比较规则，那种两处各写一遍的排序
    /// 迟早会在某个并列时刻分叉。
    ///
    /// `steps` 只带**前端还没有的那几步**的正文。哪几步没有由 `sent` 记着：
    /// 整屏 163 KB 里逐轮真变的通常就一步，而活跃时是每 250 ms 推一次。
    /// `full = true` 时无视 `sent` 全给，用于订阅与重新取快照。
    ///
    /// 拼完就把这一屏记成已发——所以这是个会改状态的方法，不叫 `to_json`。
    fn payload(&mut self, composer_id: &str, full: bool) -> Value {
        let skipped = self.steps.len().saturating_sub(MAX_STEPS);
        let window = &self.steps[skipped..];
        let bodies: Vec<Value> = window
            .iter()
            .filter(|step| full || !self.sent.contains(&step.bubble_id))
            .map(Step::to_json)
            .collect();
        let order: Vec<&str> = window.iter().map(|step| step.bubble_id.as_str()).collect();
        let payload = json!({
            "composerId": composer_id,
            "order": order,
            "steps": bodies,
            "totalSteps": self.dropped + self.steps.len(),
            "totalBubbles": self.total,
            "unknown": self.unknown.iter().map(|(k, n)| json!({ "kind": k, "count": n })).collect::<Vec<_>>(),
            "drift": self.drift(),
            "error": self.error,
            "seq": self.stream_seq,
        });
        // 发完就认为前端有了。发岔了两个方向都不致命：多记一个 → 前端发现少正文，
        // 自己去要一次整屏；少记一个 → 白发一条正文。
        self.sent = window.iter().map(|step| step.bubble_id.clone()).collect();
        payload
    }
}

/// 每个对话一把自己的锁。
///
/// 外层那把只圈着「哪些对话在被看」这张表，进出都是纳秒级；读库这件慢事
/// 攥的是内层的锁。原先内外是同一把，于是**前端点一下收起面板，要排在轮询线程
/// 那次读库后面**——撞上 `busy_timeout` 就是整整三秒的界面僵住。
type Cell = Arc<Mutex<Watched>>;

/// 一个被订阅的对话：谁在看 + 它的状态。
///
/// 订阅者是**集合而不是计数**：聊天视图常开订阅之后，同一个 composer 可能同时被
/// 聊天与批量面板看着，`unsubscribe` 无条件拆 watch 会把另一方踢成「停在旧快照
/// 且无任何报错」。而集合的插入幂等——窗口 reload 后同一个订阅者重订一次，
/// 不像计数那样攒下一张永远还不掉的票（轮询线程会陪着死掉的 webview 查到进程结束）。
#[derive(Default)]
struct WatchEntry {
    subscribers: BTreeSet<String>,
    cell: Cell,
}

pub struct MirrorRuntime {
    source: Arc<dyn BubbleSource>,
    watched: Mutex<BTreeMap<String, WatchEntry>>,
    external_sources: Mutex<BTreeSet<String>>,
    emitter: Mutex<Arc<dyn MirrorEmitter>>,
    ticking: AtomicBool,
    /// 墙钟。生产用 `now_ms`；测试注入可拨的时钟，才能把「等 3 分钟放弃」这类事拨到跟前验。
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
    /// 最后一次有变化的时刻（任意被订阅的对话）。轮询线程按它定档，见 [`Self::tick`]。
    last_change_ms: AtomicI64,
    /// 上一拍看到的库版本。`None` = 还没问过。见 [`Self::db_moved`]。
    last_version: Mutex<Option<i64>>,
}

impl MirrorRuntime {
    pub fn new(source: Arc<dyn BubbleSource>) -> Self {
        Self::with_clock(source, Box::new(crate::store::now_ms))
    }

    pub fn with_clock(
        source: Arc<dyn BubbleSource>,
        clock: Box<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        Self {
            source,
            watched: Mutex::new(BTreeMap::new()),
            external_sources: Mutex::new(BTreeSet::new()),
            emitter: Mutex::new(Arc::new(SilentEmitter)),
            ticking: AtomicBool::new(false),
            clock,
            last_change_ms: AtomicI64::new(i64::MIN / 2),
            last_version: Mutex::new(None),
        }
    }

    pub fn set_emitter(&self, emitter: Arc<dyn MirrorEmitter>) {
        *self.emitter.lock().unwrap() = emitter;
    }

    pub fn register_external_source(&self, composer_id: &str) {
        self.external_sources.lock().unwrap().insert(composer_id.to_owned());
    }

    fn skips_cursor_db(&self, composer_id: &str) -> bool {
        mirror_skips_cursor_db(composer_id) || self.external_sources.lock().unwrap().contains(composer_id)
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    /// 这一拍之后睡多久：最近动过就跟紧，越久没动越松。
    fn tick(&self) -> Duration {
        let idle = self
            .now()
            .saturating_sub(self.last_change_ms.load(Ordering::Relaxed));
        if idle < HOT_FOR_MS {
            TICK_HOT
        } else if idle < WARM_FOR_MS {
            TICK_WARM
        } else {
            TICK_ASLEEP
        }
    }

    /// 库自上一拍以来被别人写过没。答不上来（来源不支持 / 读失败）一律当「写过」——
    /// 闸只能省事，不能挡事。
    fn db_moved(&self) -> bool {
        let current = match self.source.data_version() {
            Ok(Some(version)) => version,
            _ => return true,
        };
        let mut last = self.last_version.lock().unwrap();
        let moved = *last != Some(current);
        *last = Some(current);
        moved
    }

    /// 订阅一个对话。立刻拉一次全量，之后由轮询线程增量跟进。
    ///
    /// `subscriber` 标识是谁在看（约定 `<窗口 label>:<来源>`），同一订阅者重复
    /// 订阅是幂等的。
    pub fn subscribe(&self, composer_id: &str, subscriber: &str) -> Value {
        let cell = {
            let mut watched = self.watched.lock().unwrap();
            let entry = watched.entry(composer_id.to_string()).or_default();
            entry.subscribers.insert(subscriber.to_string());
            entry.cell.clone()
        };
        // 刚打开的那几十秒按最紧的拍跟：用户点开面板多半是因为对面正在干活。
        self.last_change_ms.store(self.now(), Ordering::Relaxed);
        self.poll_cell(composer_id, &cell, Want::Full)
            .0
            .expect("Want::Full 必给快照")
    }

    /// 单步的展开体：用户点开那一刻按 key 直取**一个**气泡（毫秒级），
    /// 不进快照、不用订阅。形态见 [`model::expanded_body`]。
    ///
    /// 取不到不静默：`error` / `missing` / `none` 三种都明说，前端各给一句话——
    /// 展开出一块空白会被读成「这一步坏了」。
    pub fn step_body(&self, composer_id: &str, bubble_id: &str) -> Value {
        let composer_id = composer_id.trim();
        let bubble_id = bubble_id.trim();
        if composer_id.is_empty() || bubble_id.is_empty() {
            return json!({ "kind": "error", "message": "缺少 composerId / bubbleId" });
        }
        if self.skips_cursor_db(composer_id) {
            if let Some(preview) = self.memory_preview_body(composer_id, bubble_id) {
                return preview;
            }
            return self
                .memory_think_body(composer_id, bubble_id)
                .unwrap_or_else(|| json!({ "kind": "none" }));
        }
        let from_db = match self
            .source
            .fetch_bubbles(composer_id, &[bubble_id.to_string()])
        {
            Err(err) => return json!({ "kind": "error", "message": err }),
            Ok(rows) => match rows.into_iter().next() {
                None => json!({ "kind": "missing" }),
                Some((_, bubble)) => {
                    model::expanded_body(&bubble).unwrap_or_else(|| json!({ "kind": "none" }))
                }
            },
        };
        match self.memory_think_body(composer_id, bubble_id) {
            Some(from_mem) => prefer_longer_think_body(from_db, from_mem),
            None => from_db,
        }
    }

    /// Grok 工具气泡上的逐行差异。不在快照里，点开和悬停才取。
    fn memory_preview_body(&self, composer_id: &str, bubble_id: &str) -> Option<Value> {
        let cell = self.cell(composer_id)?;
        let guard = cell.lock().ok()?;
        let step = guard
            .steps
            .iter()
            .find(|step| step.bubble_id == bubble_id)?;
        let preview = step.preview.as_ref()?;
        matches!(
            preview.get("kind").and_then(Value::as_str),
            Some("diff") | Some("markdown") | Some("term")
        )
        .then(|| preview.clone())
    }

    /// 订阅里留下的思考全文（含内存流比库更长的那份）。短于行内上限就不给——
    /// 跟 [`model::expanded_body`] 同一道门：行内已经完整显示的没有第二份。
    fn memory_think_body(&self, composer_id: &str, bubble_id: &str) -> Option<Value> {
        let cell = self.cell(composer_id)?;
        let guard = cell.lock().ok()?;
        let step = guard
            .steps
            .iter()
            .find(|step| step.bubble_id == bubble_id)?;
        model::expanded_think_from_step(step)
    }

    /// 只退掉这一个订阅者，**最后一个走了才拆 watch**。
    pub fn unsubscribe(&self, composer_id: &str, subscriber: &str) {
        let mut watched = self.watched.lock().unwrap();
        if let Some(entry) = watched.get_mut(composer_id) {
            entry.subscribers.remove(subscriber);
            if entry.subscribers.is_empty() {
                watched.remove(composer_id);
                self.external_sources.lock().unwrap().remove(composer_id);
            }
        }
    }

    pub(crate) fn forget(&self, composer_id: &str) {
        let mut watched = self.watched.lock().unwrap();
        watched.remove(composer_id);
        self.external_sources.lock().unwrap().remove(composer_id);
    }

    pub fn subscribed(&self) -> Vec<String> {
        self.watched.lock().unwrap().keys().cloned().collect()
    }

    fn cell(&self, composer_id: &str) -> Option<Cell> {
        self.watched
            .lock()
            .unwrap()
            .get(composer_id)
            .map(|entry| entry.cell.clone())
    }

    /// 整份带正文的快照。前端发现自己漏了一帧（`order` 里有它没正文的 id）时走这条重取。
    pub fn snapshot(&self, composer_id: &str) -> Value {
        match self.cell(composer_id) {
            Some(cell) => cell.lock().unwrap().payload(composer_id, true),
            None => {
                json!({ "composerId": composer_id, "order": [], "steps": [], "subscribed": false })
            }
        }
    }

    /// 补丁 Route B 的一帧内存流。只处理**正在被看**的对话；没人订直接返回。
    ///
    /// `done: true` / 坏帧 / 全空气泡都不改状态。库里已经落定的同 id 忽略——
    /// 内存流是先到的，库版本才是定稿。
    pub fn ingest_stream(&self, frame: &Value) {
        if frame.get("done").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let composer_id = frame
            .get("composerId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if composer_id.is_empty() {
            return;
        }
        let Some(cell) = self.cell(composer_id) else {
            return;
        };
        let Some(bubbles) = frame.get("bubbles").and_then(Value::as_array) else {
            return;
        };
        if bubbles.is_empty() {
            return;
        }
        let created_at = model::ms_to_iso_utc(
            frame
                .get("ts")
                .and_then(Value::as_i64)
                .unwrap_or_else(|| self.now()),
        );
        let mut guard = cell.lock().unwrap();
        let state: &mut Watched = &mut guard;
        if let Some(seq) = frame.get("seq").and_then(Value::as_u64) {
            if state.stream_seq.is_some_and(|prev| seq < prev) {
                return;
            }
            state.stream_seq = Some(seq);
        }
        let mut appended = false;
        let mut touched = false;
        // An external rollout is the final source itself. Completed tool records
        // can still receive a late output/error; there is no database poll to fix it.
        let authoritative = frame["authoritative"] == true
            && self.external_sources.lock().unwrap().contains(composer_id);
        for bubble in bubbles {
            let Some(step) = model::step_from_stream(bubble, &created_at) else {
                continue;
            };
            match state
                .steps
                .iter_mut()
                .find(|kept| kept.bubble_id == step.bubble_id)
            {
                Some(kept) if !authoritative && !kept.live && kept.is_settled() => {
                    // 库版本已落定后，内存流若带上更长的思考正文，只续字，不把整步打回 live。
                    if kept.keep_longer_think(&step) {
                        state.sent.remove(&kept.bubble_id);
                        touched = true;
                    }
                }
                Some(kept) if kept.same_content(&step) && (!authoritative || kept.live == step.live) => {}
                Some(kept) => {
                    let first_seen = kept.created_at.clone();
                    let id = kept.bubble_id.clone();
                    *kept = step;
                    kept.created_at = first_seen;
                    state.sent.remove(&id);
                    touched = true;
                }
                None => {
                    state.steps.push(step);
                    appended = true;
                    touched = true;
                }
            }
        }
        if appended {
            state.steps.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then(a.bubble_id.cmp(&b.bubble_id))
            });
            state.trim();
            let kept: BTreeSet<&str> = state.steps.iter().map(|s| s.bubble_id.as_str()).collect();
            state
                .reread_until
                .retain(|id, _| kept.contains(id.as_str()));
        }
        if !touched {
            return;
        }
        self.last_change_ms.store(self.now(), Ordering::Relaxed);
        let snapshot = state.payload(composer_id, false);
        drop(guard);
        if self.cell(composer_id).is_some() {
            let emitter = self.emitter.lock().unwrap().clone();
            emitter.emit(&snapshot);
        }
    }

    /// 拉一次增量，并回答「这一轮到底有没有变化」。
    ///
    /// **先只查 key**，差集之后才去取正文。这个顺序是性能的全部：实测「只取 key」
    /// 1573 行 1.5 ms、「取 key+value」同样行数要 13 MB / 141 ms。
    /// 稳态下每轮就是前者加上零到几个新气泡。
    ///
    /// 第二个返回值决定推不推事件。一个闲着的对话如果照样每轮推一份两百步的快照，
    /// 那就是白白几十 KB 过一遍 IPC、前端再重排两百个节点。
    ///
    /// 没变化时第一个返回值是 `None`——**连拼都不拼**，见 [`Want`]。
    fn poll(&self, composer_id: &str) -> (Option<Value>, bool) {
        let Some(cell) = self.cell(composer_id) else {
            return (None, false);
        };
        self.poll_cell(composer_id, &cell, Want::DeltaIfChanged)
    }

    /// 整轮攥着这个对话自己的那把锁。
    ///
    /// 命令线程（订阅）与轮询线程会同时进来，各自读到同一份 `seen`、算出同一批新气泡——
    /// 谁都没错，但 `seen` 的插入是幂等的、`steps` 的追加不是，不串起来同一步会进去两遍，
    /// 前端那边就是重复的 key 和凭空多出来的步骤。
    ///
    /// 攥的是**这个对话**的锁而不是全局那把，所以读库慢的时候挡住的只有它自己：
    /// 另一个对话的订阅、退订、取快照都照走。
    fn poll_cell(&self, composer_id: &str, cell: &Cell, want: Want) -> (Option<Value>, bool) {
        // 先问、再拿这把锁。反过来会和 `push_mirror`（先 grok 锁、再 cell）对撞。
        let memory_only = self.skips_cursor_db(composer_id);
        let mut guard = cell.lock().unwrap();
        // 先从 guard 里重借出一个 `&mut Watched`：下面要同时借 `steps`（只读）与
        // `reread_until`（可变），经 guard 的 Deref 走是整块借用、拆不开，字段级才能分开。
        let state: &mut Watched = &mut guard;
        // 快照只在有人要的时候才拼。`Want::DeltaIfChanged` + 没变 = 这一轮除了那次
        // 「只取 key」的查询之外一个字节都不分配。
        let answer = |state: &mut Watched, changed: bool| -> (Option<Value>, bool) {
            let snapshot = (changed || want == Want::Full)
                .then(|| state.payload(composer_id, want == Want::Full));
            (snapshot, changed)
        };

        // Grok 会话的过程只来自 `ingest_stream`（ACP 或 CLI 的 updates.jsonl），
        // 没有 Cursor 气泡。去查库会拿 `grok-` / `mcp-` 当 composerId 做范围查询，
        // 白白撞 SQLite，还可能把一次读失败写成这块面板的 error。
        if memory_only {
            return answer(state, want == Want::Full);
        }

        let ids = match self.source.list_bubble_ids(composer_id) {
            Ok(ids) => ids,
            Err(err) => {
                let changed = state.fail(err);
                return answer(state, changed);
            }
        };
        let total = ids.len();
        let now = self.now();
        // 空壳等太久就放弃：记进 `seen`，之后与别的已读气泡无异。放在差集之前，
        // 放弃的那些这一拍就不再算 fresh。
        let given_up: Vec<String> = state
            .pending
            .iter()
            .filter(|(_, since)| now.saturating_sub(**since) > PENDING_GRACE_MS)
            .map(|(id, _)| id.clone())
            .collect();
        for id in given_up {
            state.pending.remove(&id);
            state.seen.insert(id);
        }
        // 空壳不在 `seen` 里，所以天然在 fresh 里——但它们走的是重读那条路，这里剔掉，
        // 免得同一拍读两遍、又被当成「头一回见到」重新记一次起点。
        let fresh: Vec<String> = ids
            .into_iter()
            .filter(|id| !state.seen.contains(id) && !state.pending.contains_key(id))
            .collect();

        // 还没落定的工具气泡要重读。Cursor 起手就把它按 `loading` 落库，跑完
        // **原地改写同一个气泡**补上 `completed`/`error` 与 result——
        // 只按 id 差集读一次的话，界面上那一步永远转不完
        //（实测盯 30 秒抓到 4 次 `loading → completed`，回写清一色发生在工具上）。
        //
        // 2026-09-07 重测（Cursor 3.18.9）又添了两类要回头看的：
        // - **空壳**（`pending`）：正文 / 思考气泡先以空文本落库、下一次刷盘才填字；
        // - **窗口内的非工具步**（`reread_until`）：思考等时长落定、正文防流式半截。
        // 三张名单各自封顶，都从最新的往前取——正在跑的永远在尾巴上。
        state.reread_until.retain(|_, until| *until > now);
        let mut stale: Vec<String> = state
            .steps
            .iter()
            .rev()
            .filter(|step| !step.is_settled())
            .take(MAX_UNSETTLED_REREADS)
            .map(|step| step.bubble_id.clone())
            .collect();
        stale.extend(
            state
                .steps
                .iter()
                .rev()
                .filter(|step| {
                    step.is_settled() && state.reread_until.contains_key(&step.bubble_id)
                })
                .take(MAX_UNSETTLED_REREADS)
                .map(|step| step.bubble_id.clone()),
        );
        let mut waiting: Vec<(&String, &i64)> = state.pending.iter().collect();
        waiting.sort_by_key(|(_, since)| std::cmp::Reverse(**since));
        stale.extend(
            waiting
                .into_iter()
                .take(MAX_PENDING_REREADS)
                .map(|(id, _)| id.clone()),
        );

        // 分批取正文。首次订阅一个长对话是唯一会一次要上千个气泡的场合，
        // 整份拿回来光原文就是 13 MB，解析成 `Value` 还要再翻几倍。
        let mut landed: Vec<(String, Value)> = Vec::new();
        for chunk in fresh.chunks(FETCH_CHUNK) {
            match self.source.fetch_bubbles(composer_id, chunk) {
                Ok(rows) => landed.extend(rows),
                Err(err) => {
                    let changed = state.fail(err);
                    return answer(state, changed);
                }
            }
        }
        let first_seen_rows = landed.len();
        for chunk in stale.chunks(FETCH_CHUNK) {
            match self.source.fetch_bubbles(composer_id, chunk) {
                Ok(rows) => landed.extend(rows),
                Err(err) => {
                    let changed = state.fail(err);
                    return answer(state, changed);
                }
            }
        }

        // 分两段解析，为的是让 `unknown` 只记**头一回见到**的气泡。总解析量一点没多。
        // 重读的那些本来就是认得出的工具步骤；万一 Cursor 把它改写成了不认识的形状，
        // 混在一起就是每轮往 `unknown` 里再加一笔——计数无界涨，且每轮都判成「变了」，
        // 于是每拍白推一帧。
        let (first_rows, again_rows) = landed.split_at(first_seen_rows);
        let first_seen = digest(first_rows);
        let again = digest(again_rows);
        let returned: BTreeSet<&str> = first_rows.iter().map(|(id, _)| id.as_str()).collect();
        // 头一回见到就是空壳的：从它自己的 `createdAt` 起算空了多久（解析不出按现在）。
        // 订阅一个老对话时，历史上永远空着的占位气泡因此当拍就过期，不会白盯 3 分钟。
        let shells: BTreeMap<&str, i64> = first_seen
            .pending
            .iter()
            .map(|id| {
                let since = first_rows
                    .iter()
                    .find(|(row_id, _)| row_id == id)
                    .and_then(|(_, bubble)| bubble.get("createdAt"))
                    .and_then(Value::as_str)
                    .and_then(iso_utc_to_ms)
                    .unwrap_or(now);
                (id.as_str(), since)
            })
            .collect();

        let had_error = state.error.is_some();
        let unknown_before: usize = state.unknown.values().sum();
        let total_moved = state.total != total;
        state.error = None;
        state.total = total;

        // 这一轮根本没再出现的重试项（气泡被删了）跟着清掉，别在名单上躺着。
        state.misses.retain(|id, _| fresh.iter().any(|f| f == id));

        // 只有**真取回来了**的才算见过。取不到的留着下一轮再试：
        // `fetch_bubbles` 撞上写锁时是静默跳过的，一并记进 `seen` 就等于把那一步永久丢了。
        for id in fresh {
            if let Some(since) = shells.get(id.as_str()) {
                // 空壳**不进 `seen`**：进了就永远不会再读，正文填上也看不见。
                state.misses.remove(&id);
                state.pending.insert(id, *since);
                continue;
            }
            if returned.contains(id.as_str()) {
                state.misses.remove(&id);
                state.seen.insert(id);
                continue;
            }
            let tries = state.misses.entry(id.clone()).or_insert(0);
            *tries += 1;
            if *tries >= MAX_FETCH_MISSES {
                state.misses.remove(&id);
                state.seen.insert(id);
            }
        }

        for (key, count) in first_seen.unknown {
            *state.unknown.entry(key).or_insert(0) += count;
        }

        // 重读回来的要**替换**原来那一条而不是再追加一遍：同一个 bubbleId 进去两次，
        // 前端那边就是重复的 key 和凭空多出来的步骤。
        //
        // 顺带记下「到底有没有真的变」。一个跑五分钟的工具会被重读上千次，
        // 每次都当成变化就是每轮把整屏白推一遍——「没变就不推」那条优化会当场作废。
        let mut appended = false;
        let mut touched = false;
        for step in first_seen.steps.into_iter().chain(again.steps) {
            match state
                .steps
                .iter_mut()
                .find(|kept| kept.bubble_id == step.bubble_id)
            {
                Some(kept) if *kept == step => {}
                Some(kept) => {
                    let id = kept.bubble_id.clone();
                    // 内存流先见到的那一刻比库里的 `createdAt`（刷盘时刻）早。
                    // 定稿时留住它，这一行才不会往后跳。
                    let created_at = kept.created_at.clone();
                    let longer_think = kept.clone();
                    let window = reread_window(&step);
                    *kept = step;
                    kept.created_at = created_at;
                    kept.keep_longer_think(&longer_think);
                    // 改写过的要重新发一遍正文，不然前端手上那份永远停在 `loading`。
                    state.sent.remove(&id);
                    // 改写了就再盯一个窗口（思考补上时长 → `None` → 不再盯）。
                    match window {
                        Some(window) => {
                            state.reread_until.insert(id, now + window);
                        }
                        None => {
                            state.reread_until.remove(&id);
                        }
                    }
                    touched = true;
                }
                None => {
                    // 空壳填上字了：从待填名单里出来，正式成为一步。
                    state.pending.remove(&step.bubble_id);
                    // 窗口从它自己的 `createdAt` 起算：订阅时读进来的历史步骤当拍就过期，
                    // 不会为一屏旧正文白读 20 s；刚落库的那一条则实打实盯满一个窗口。
                    if let Some(window) = reread_window(&step) {
                        let until = created_ms_or(&step, now) + window;
                        if until > now {
                            state.reread_until.insert(step.bubble_id.clone(), until);
                        }
                    }
                    state.steps.push(step);
                    appended = true;
                    touched = true;
                }
            }
        }
        if appended {
            // 新气泡的 createdAt 未必都晚于已有的最后一条（同一毫秒、乱序落库都可能），
            // 所以整体重排一次而不是直接追加。窗口有上限，这一次排序不值得优化。
            state.steps.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then(a.bubble_id.cmp(&b.bubble_id))
            });
            state.trim();
            // 被裁掉的老步骤不该还挂在跟读名单上。
            let kept: BTreeSet<&str> = state.steps.iter().map(|s| s.bubble_id.as_str()).collect();
            state
                .reread_until
                .retain(|id, _| kept.contains(id.as_str()));
        }

        // 从报错里恢复也算变化：不推那一下，界面上的红字就撤不掉。
        let changed = touched
            || had_error
            || total_moved
            || state.unknown.values().sum::<usize>() != unknown_before;
        if changed {
            self.last_change_ms.store(now, Ordering::Relaxed);
        }
        answer(state, changed)
    }

    /// 轮询线程的一拍：先问库变没变，变了才遍历订阅、推有变化的快照。
    ///
    /// 返回这一拍有没有推出去东西。抽成方法是为了让「闸关着就一次 key 查询都不发」
    /// 这件事能在单测里数出来，而不是只活在线程里。
    fn sweep(&self) -> bool {
        // 没人看就什么都不查——批量跑 50 个任务时，这一条就是开销的全部区别。
        let watching = self.subscribed();
        if watching.is_empty() {
            return false;
        }
        // 库一个字节都没变，那 key 查询的答案与上一拍必然相同，连查都省了。
        // 空闲期（Cursor 什么都不写）这一拍的全部开销就是一条微秒级的 PRAGMA。
        if !self.db_moved() {
            return false;
        }

        let mut moved = false;
        for composer_id in watching {
            let (snapshot, changed) = self.poll(&composer_id);
            // 没变化就不推，也没拼。面板开着但对话闲着时，这一轮的全部开销
            // 就是那 0.3–1.5 ms 的 key 查询：不过 IPC，也不分配那一屏 JSON。
            let Some(snapshot) = snapshot.filter(|_| changed) else {
                continue;
            };
            moved = true;
            // 读库这段时间里前端可能已经退订了。推一份它不再关心的快照是白花的
            // IPC，而这一轮跟得越紧、撞上这个窗口的机会越多。
            if self.cell(&composer_id).is_some() {
                let emitter = self.emitter.lock().unwrap().clone();
                emitter.emit(&snapshot);
            }
        }
        moved
    }

    /// 起轮询线程。只跑一个，遍历所有订阅——每个订阅一个线程在批量场景下会失控。
    pub fn start(self: &Arc<Self>) {
        if self.ticking.swap(true, Ordering::SeqCst) {
            return;
        }
        let runtime = Arc::clone(self);
        std::thread::Builder::new()
            .name("linger-mirror".into())
            .spawn(move || loop {
                runtime.sweep();
                // 节奏按「最近动过没」定，不按「这一拍推没推」：Cursor 成批刷盘、
                // 间隔可达 20 s，按拍退档等于每次刷盘都撞在慢拍上。
                std::thread::sleep(if runtime.subscribed().is_empty() {
                    TICK_ASLEEP
                } else {
                    runtime.tick()
                });
            })
            .ok();
    }
}

#[cfg(test)]
mod tests {
    use super::store::testing::FakeBubbles;
    use super::*;

    fn think(text: &str, at: &str) -> Value {
        json!({
            "type": 2, "capabilityType": 30, "createdAt": at,
            "thinking": { "text": text, "signature": "s" },
            "thinkingDurationMs": 100,
        })
    }

    /// `status: None` = 气泡里根本没这个字段；`Some("loading")` = Cursor 起手落库的样子。
    fn tool(name: &str, status: Option<&str>, at: &str) -> Value {
        let mut data = json!({ "name": name, "params": { "path": "a.rs" } });
        if let Some(status) = status {
            data["status"] = json!(status);
        }
        json!({ "type": 2, "capabilityType": 15, "createdAt": at, "toolFormerData": data })
    }

    fn runtime() -> (Arc<MirrorRuntime>, Arc<FakeBubbles>) {
        let source = Arc::new(FakeBubbles::default());
        (Arc::new(MirrorRuntime::new(source.clone())), source)
    }

    /// 点开一步取展开体：找得到给形态、找不到说 missing、没内容说 none、读库失败说 error。
    /// 四种都要**明说**——展开出一块空白会被读成「这一步坏了」。
    #[test]
    fn step_body_answers_all_four_ways() {
        let (runtime, source) = runtime();
        let mut bubble = tool(
            "run_terminal_command_v2",
            Some("completed"),
            "2026-08-13T00:00:00.000Z",
        );
        bubble["toolFormerData"]["params"] = json!(json!({ "command": "cargo test" }).to_string());
        bubble["toolFormerData"]["result"] =
            json!(json!({ "output": "一\n二", "exitCode": 0 }).to_string());
        source.insert("c1", "b1", bubble);
        source.insert("c1", "b2", think("短", "2026-08-13T00:00:01.000Z"));

        assert_eq!(runtime.step_body("c1", "b1")["kind"], json!("term"));
        assert_eq!(runtime.step_body("c1", "nobody")["kind"], json!("missing"));
        // 短思考行内已完整显示：认得出这一步，但没有第二份可看。
        assert_eq!(runtime.step_body("c1", "b2")["kind"], json!("none"));
        assert_eq!(runtime.step_body("", "b1")["kind"], json!("error"));

        *source.fail.lock().unwrap() = Some("database is locked".into());
        assert_eq!(runtime.step_body("c1", "b1")["kind"], json!("error"));
    }

    /// 拉一轮，并要求这一轮**确实变了**。变了与「拿得到快照」是同一件事：
    /// 没变的那一轮压根不拼快照。
    fn moved(runtime: &MirrorRuntime, composer_id: &str) -> Value {
        let (snapshot, changed) = runtime.poll(composer_id);
        assert!(changed, "这一轮应当有变化");
        snapshot.expect("变了就必须给得出快照")
    }

    /// 测试里的「前端」：按 `order` 摆，正文从收到过的那些里取。
    ///
    /// 增量推送只带前端还没有的那几步，所以「这一步的内容对不对」这类断言不能直接读
    /// 载荷里的 `steps`——那是**这一轮新给的**，不是整屏。走一遍合并再断言，
    /// 顺带把「后端发的增量到底拼不拼得回整屏」也一起验了。
    ///
    /// 与前端 `lingerMirrorMerge` 是同一套规则（那边由 `tools/panel-smoke.cjs` 守着）。
    #[derive(Default)]
    struct Panel {
        bodies: BTreeMap<String, Value>,
    }

    impl Panel {
        /// 收一份推送，还原成整屏。`None` = 这份里有它拿不到正文的 id（漏了一帧）。
        fn merge(&mut self, payload: &Value) -> Option<Value> {
            for step in payload["steps"].as_array().into_iter().flatten() {
                let id = step["bubbleId"].as_str().expect("每一步都得有 bubbleId");
                self.bodies.insert(id.to_string(), step.clone());
            }
            let order: Vec<String> = payload["order"]
                .as_array()
                .expect("每一份推送都得带 order")
                .iter()
                .map(|id| id.as_str().expect("order 里都是字符串").to_string())
                .collect();
            let steps: Vec<Value> = order
                .iter()
                .map(|id| self.bodies.get(id).cloned())
                .collect::<Option<Vec<_>>>()?;
            // 掉出窗口的不再留着，免得订着一个长会话时这张表无界地涨。
            self.bodies.retain(|id, _| order.contains(id));
            let mut view = payload.clone();
            view["steps"] = json!(steps);
            Some(view)
        }

        fn open(&mut self, runtime: &MirrorRuntime, composer_id: &str) -> Value {
            let payload = runtime.subscribe(composer_id, "t");
            self.merge(&payload)
                .expect("订阅那一份是整屏，必然合得起来")
        }

        fn moved(&mut self, runtime: &MirrorRuntime, composer_id: &str) -> Value {
            let payload = moved(runtime, composer_id);
            self.merge(&payload).expect("增量必须拼得回整屏")
        }
    }

    #[test]
    fn nothing_is_queried_until_someone_subscribes() {
        let (runtime, source) = runtime();
        source.insert("c1", "b1", think("先看看", "2026-08-04T00:00:00.000Z"));

        // 没订阅：一次查询都不该发。批量跑 50 个任务时，这一条就是开销的全部区别。
        runtime.poll("c1");
        assert_eq!(*source.list_calls.lock().unwrap(), 0);

        runtime.subscribe("c1", "t");
        assert!(*source.list_calls.lock().unwrap() > 0);
    }

    #[test]
    fn grok_session_ids_skip_cursor_db_and_take_stream() {
        let (runtime, source) = runtime();
        let grok = "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        runtime.subscribe(grok, "t");
        assert_eq!(
            *source.list_calls.lock().unwrap(),
            0,
            "grok- 不得拿去查 Cursor 库"
        );
        runtime.ingest_stream(&stream_think(grok, "gthink-1", "先看", 1_788_689_118_000));
        let snap = runtime.snapshot(grok);
        assert_eq!(snap["steps"][0]["kind"], json!("think"));
        assert_eq!(snap["steps"][0]["detail"], json!("先看"));
        assert_eq!(*source.list_calls.lock().unwrap(), 0);
        runtime.poll(grok);
        assert_eq!(*source.list_calls.lock().unwrap(), 0);
        assert_eq!(*source.fetch_calls.lock().unwrap(), 0);
        let body = runtime.step_body(grok, "gthink-1");
        assert_eq!(
            *source.fetch_calls.lock().unwrap(),
            0,
            "grok- 不得 fetch Cursor 气泡"
        );
        assert_ne!(body["kind"], json!("error"));
    }

    #[test]
    fn a_stale_stream_seq_does_not_replace_a_newer_tool() {
        let (runtime, _) = runtime();
        let grok = "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        runtime.subscribe(grok, "t");
        runtime.ingest_stream(&json!({
            "composerId": grok,
            "ts": 2,
            "seq": 2,
            "bubbles": [{
                "bubbleId": "gtool-1",
                "type": 2,
                "text": "",
                "thinking": "",
                "tool": { "name": "read_file", "status": "completed", "arg": "" },
            }],
        }));
        runtime.ingest_stream(&json!({
            "composerId": grok,
            "ts": 1,
            "seq": 1,
            "bubbles": [{
                "bubbleId": "gtool-1",
                "type": 2,
                "text": "",
                "thinking": "",
                "tool": { "name": "tool", "status": "loading", "arg": "" },
            }],
        }));
        let snap = runtime.snapshot(grok);
        assert_eq!(snap["steps"][0]["status"], json!("completed"));
        assert_eq!(snap["steps"][0]["label"], json!("read_file"));
        assert_eq!(snap["seq"], json!(2));
    }

    fn stream_think(composer: &str, bubble: &str, text: &str, ts: i64) -> Value {
        json!({
            "composerId": composer,
            "ts": ts,
            "bubbles": [{ "bubbleId": bubble, "type": 2, "text": "", "thinking": text }],
        })
    }

    #[test]
    fn a_stream_frame_becomes_a_live_think_step() {
        let (runtime, _) = runtime();
        runtime.subscribe("c1", "t");
        runtime.ingest_stream(&stream_think("c1", "t1", "先", 1_788_689_118_000));
        runtime.ingest_stream(&stream_think(
            "c1",
            "t1",
            "先看看现有实现",
            1_788_689_118_100,
        ));
        let snap = runtime.snapshot("c1");
        let step = &snap["steps"][0];
        assert_eq!(step["kind"], json!("think"));
        assert_eq!(step["detail"], json!("先看看现有实现"));
        assert_eq!(step["live"], json!(true));
        assert_eq!(
            step["createdAt"],
            json!(model::ms_to_iso_utc(1_788_689_118_000))
        );
        assert_eq!(snap["steps"].as_array().map(|a| a.len()), Some(1));
    }

    #[test]
    fn db_replace_keeps_the_live_step_created_at() {
        let (runtime, source) = runtime();
        runtime.subscribe("c1", "t");
        runtime.ingest_stream(&stream_think("c1", "t1", "先看看", 1_788_689_118_000));
        let first = runtime.snapshot("c1")["steps"][0]["createdAt"]
            .as_str()
            .unwrap()
            .to_string();
        source.insert(
            "c1",
            "t1",
            json!({
                "type": 2, "capabilityType": 30,
                "createdAt": "2026-09-08T10:00:00.000Z",
                "thinking": { "text": "先看看现有实现", "signature": "s" },
                "thinkingDurationMs": 1200,
            }),
        );
        let snap = moved(&runtime, "c1");
        let step = snap["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["bubbleId"] == json!("t1"))
            .expect("同 id");
        assert_eq!(step["createdAt"], json!(first), "定稿不往后跳");
        assert_eq!(step["live"], json!(false));
        assert_eq!(step["durationMs"], json!(1200));
        assert_eq!(step["detail"], json!("先看看现有实现"));
    }

    #[test]
    fn stream_is_a_no_op_when_nobody_is_watching_or_the_frame_is_done() {
        let (runtime, source) = runtime();
        runtime.ingest_stream(&stream_think("c1", "t1", "没人看", 1));
        assert_eq!(*source.list_calls.lock().unwrap(), 0);
        assert_eq!(runtime.snapshot("c1")["subscribed"], json!(false));

        runtime.subscribe("c1", "t");
        runtime.ingest_stream(&json!({
            "composerId": "c1",
            "done": true,
            "bubbles": [{ "bubbleId": "t1", "type": 2, "thinking": "不该进去" }],
        }));
        runtime.ingest_stream(&json!({ "composerId": "c1", "bubbles": "坏的" }));
        runtime.ingest_stream(&json!({ "not": "a frame" }));
        assert!(runtime.snapshot("c1")["steps"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn stream_keeps_growing_think_after_db_lands_without_duration() {
        let (runtime, source) = runtime();
        runtime.subscribe("c1", "t");
        runtime.ingest_stream(&stream_think("c1", "t1", "先看", 1_788_689_118_000));
        source.insert(
            "c1",
            "t1",
            json!({
                "type": 2, "capabilityType": 30,
                "createdAt": "2026-09-08T10:00:00.000Z",
                "thinking": { "text": "先", "signature": "s" },
            }),
        );
        let _ = moved(&runtime, "c1");
        runtime.ingest_stream(&stream_think(
            "c1",
            "t1",
            "先看看现有实现",
            1_788_689_118_200,
        ));
        let snap = runtime.snapshot("c1");
        let step = snap["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["bubbleId"] == json!("t1"))
            .expect("同 id");
        assert_eq!(
            step["detail"],
            json!("先看看现有实现"),
            "没时长的思考不能被库里那一截冻住"
        );
        assert!(step["durationMs"].is_null());
    }

    #[test]
    fn db_duration_keeps_the_longer_stream_think() {
        let (runtime, source) = runtime();
        runtime.subscribe("c1", "t");
        runtime.ingest_stream(&stream_think(
            "c1",
            "t1",
            "先看看现有实现",
            1_788_689_118_000,
        ));
        source.insert(
            "c1",
            "t1",
            json!({
                "type": 2, "capabilityType": 30,
                "createdAt": "2026-09-08T10:00:00.000Z",
                "thinking": { "text": "先", "signature": "s" },
                "thinkingDurationMs": 1200,
            }),
        );
        let snap = moved(&runtime, "c1");
        let step = snap["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["bubbleId"] == json!("t1"))
            .expect("同 id");
        assert_eq!(
            step["detail"],
            json!("先看看现有实现"),
            "补上时长不该盖掉更长的流稿"
        );
        assert_eq!(step["durationMs"], json!(1200));
        assert_eq!(step["live"], json!(false));
    }

    #[test]
    fn settled_think_can_still_grow_from_a_later_stream_frame() {
        let (runtime, source) = runtime();
        runtime.subscribe("c1", "t");
        source.insert(
            "c1",
            "t1",
            json!({
                "type": 2, "capabilityType": 30,
                "createdAt": "2026-09-08T10:00:00.000Z",
                "thinking": { "text": "先", "signature": "s" },
                "thinkingDurationMs": 800,
            }),
        );
        let _ = runtime.subscribe("c1", "t");
        runtime.ingest_stream(&stream_think(
            "c1",
            "t1",
            "先看看现有实现",
            1_788_689_118_200,
        ));
        let snap = runtime.snapshot("c1");
        let step = snap["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["bubbleId"] == json!("t1"))
            .expect("同 id");
        assert_eq!(step["detail"], json!("先看看现有实现"));
        assert_eq!(step["durationMs"], json!(800), "续字不把落定态打回去");
        assert_eq!(step["live"], json!(false));
    }

    #[test]
    fn longer_db_think_still_wins() {
        let (runtime, source) = runtime();
        runtime.subscribe("c1", "t");
        runtime.ingest_stream(&stream_think("c1", "t1", "先", 1_788_689_118_000));
        source.insert(
            "c1",
            "t1",
            json!({
                "type": 2, "capabilityType": 30,
                "createdAt": "2026-09-08T10:00:00.000Z",
                "thinking": { "text": "先看看现有实现", "signature": "s" },
                "thinkingDurationMs": 500,
            }),
        );
        let snap = moved(&runtime, "c1");
        let step = snap["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["bubbleId"] == json!("t1"))
            .expect("同 id");
        assert_eq!(step["detail"], json!("先看看现有实现"));
        assert_eq!(step["durationMs"], json!(500));
    }

    #[test]
    fn step_body_returns_a_grok_file_diff_without_the_cursor_db() {
        let (runtime, _source) = runtime();
        runtime.subscribe("grok-s", "t");
        runtime.ingest_stream(&json!({
            "composerId": "grok-s",
            "ts": 1,
            "seq": 1,
            "bubbles": [{
                "bubbleId": "gtool-1",
                "type": 2,
                "createdAt": "2026-09-08T10:00:00.000Z",
                "tool": {
                    "name": "edit_file",
                    "status": "completed",
                    "arg": "src/a.rs",
                    "preview": {
                        "kind": "diff",
                        "lines": [
                            { "t": "-", "n": 1, "s": "old" },
                            { "t": "+", "n": 1, "s": "new" }
                        ],
                        "total": 2,
                        "truncated": false
                    }
                }
            }]
        }));
        let snap = runtime.snapshot("grok-s");
        assert!(snap["steps"][0].get("preview").is_none());
        assert_eq!(snap["steps"][0]["facet"]["bodyKind"], json!("diff"));
        let body = runtime.step_body("grok-s", "gtool-1");
        assert_eq!(body["kind"], json!("diff"));
        assert_eq!(body["lines"][1]["s"], json!("new"));
    }

    #[test]
    fn step_body_falls_back_to_the_stream_think_when_the_db_is_empty() {
        let (runtime, source) = runtime();
        runtime.subscribe("c1", "t");
        let long = "想".repeat(400 + 80);
        runtime.ingest_stream(&stream_think("c1", "t1", &long, 1_788_689_118_000));
        source.insert(
            "c1",
            "t1",
            json!({
                "type": 2, "capabilityType": 30,
                "createdAt": "2026-09-08T10:00:00.000Z",
                "thinking": { "text": "", "signature": "s" },
                "thinkingDurationMs": 900,
            }),
        );
        let body = runtime.step_body("c1", "t1");
        assert_eq!(body["kind"], json!("think"));
        assert_eq!(body["text"].as_str().unwrap().chars().count(), 480);
    }

    #[test]
    fn a_second_poll_only_fetches_the_bubbles_that_are_new() {
        let (runtime, source) = runtime();
        let mut panel = Panel::default();
        source.insert("c1", "b1", think("第一步", "2026-08-04T00:00:00.000Z"));
        panel.open(&runtime, "c1");
        let after_first = *source.fetch_calls.lock().unwrap();

        // 没有新气泡：只查 key，不该再去取正文。
        runtime.poll("c1");
        assert_eq!(*source.fetch_calls.lock().unwrap(), after_first);

        source.insert("c1", "b2", think("第二步", "2026-08-04T00:00:01.000Z"));
        let snapshot = panel.moved(&runtime, "c1");
        assert_eq!(*source.fetch_calls.lock().unwrap(), after_first + 1);
        assert_eq!(snapshot["totalSteps"], json!(2));
        assert_eq!(snapshot["steps"][1]["detail"], json!("第二步"));
    }

    #[test]
    fn a_tool_that_finishes_stops_showing_as_still_running() {
        // Cursor 起手把工具气泡按 `loading` 落库，跑完**原地改写同一个 bubbleId**。
        // 只按 id 差集读一次的话，界面上那一步永远转不完，结果摘要也永远出不来。
        let (runtime, source) = runtime();
        source.insert(
            "c1",
            "b1",
            tool(
                "run_terminal_command_v2",
                Some("loading"),
                "2026-08-04T00:00:00.000Z",
            ),
        );

        let mut panel = Panel::default();
        let snapshot = panel.open(&runtime, "c1");
        assert_eq!(snapshot["steps"][0]["status"], json!("loading"));

        let mut done = tool(
            "run_terminal_command_v2",
            Some("completed"),
            "2026-08-04T00:00:00.000Z",
        );
        // 参数与结果都按真库的形状给：跑命令的命令在 `command`、输出在 `output`。
        // 给个裸字符串的话，认得出的工具走不到「结果摘要」那条路，
        // 这条断言就退化成在验「没见过的工具」的 JSON 兜底。
        done["toolFormerData"]["params"] = json!({ "command": "cargo test" });
        done["toolFormerData"]["result"] = json!({ "output": "跑完了" });
        source.insert("c1", "b1", done);

        let snapshot = panel.moved(&runtime, "c1");
        assert_eq!(
            snapshot["steps"].as_array().unwrap().len(),
            1,
            "重读不该把同一步塞两遍"
        );
        assert_eq!(snapshot["steps"][0]["status"], json!("completed"));
        assert!(
            snapshot["steps"][0]["detail"]
                .as_str()
                .unwrap_or_default()
                .contains("跑完了"),
            "{}",
            snapshot["steps"][0]["detail"]
        );
        assert_eq!(snapshot["steps"][0]["facet"]["output"], json!("跑完了"));
    }

    #[test]
    fn re_reading_a_tool_that_hasnt_moved_is_not_a_change() {
        // 一个跑五分钟的工具会被重读上千次。每次都当成变化，
        // 「没变就不推」那条优化就当场作废，变成每轮把整屏白推一遍。
        let (runtime, source) = runtime();
        source.insert(
            "c1",
            "b1",
            tool(
                "run_terminal_command_v2",
                Some("loading"),
                "2026-08-04T00:00:00.000Z",
            ),
        );
        runtime.subscribe("c1", "t");

        assert!(!runtime.poll("c1").1);
        assert!(!runtime.poll("c1").1);
    }

    #[test]
    fn a_re_read_that_turns_unrecognizable_doesnt_pile_up_unknowns_every_tick() {
        // `unknown` 只该记「头一回见到就认不出」的气泡——它唯一的用处是判
        // 「Cursor 是不是升级了」。要是重读的也往里记，一个被改写成陌生形状的工具
        // 会每轮加一笔：计数无界涨，且每轮都判成「变了」，于是每 250 ms 白推一帧。
        let (runtime, source) = runtime();
        source.insert(
            "c1",
            "b1",
            tool(
                "run_terminal_command_v2",
                Some("loading"),
                "2026-08-04T00:00:00.000Z",
            ),
        );
        source.insert(
            "c1",
            "b2",
            think("撑住，别让漂移判定误报", "2026-08-04T00:00:01.000Z"),
        );
        runtime.subscribe("c1", "t");

        // Cursor 把这个气泡改写成了我们不认识的形状。
        source.insert(
            "c1",
            "b1",
            json!({ "type": 2, "capabilityType": 4242, "createdAt": "2026-08-04T00:00:00.000Z" }),
        );

        runtime.poll("c1");
        let first = runtime.snapshot("c1");
        let (_, changed_again) = runtime.poll("c1");
        let again = runtime.snapshot("c1");
        let (_, changed_third) = runtime.poll("c1");
        let third = runtime.snapshot("c1");

        let unknowns = |snapshot: &Value| -> i64 {
            snapshot["unknown"]
                .as_array()
                .map(|rows| rows.iter().filter_map(|r| r["count"].as_i64()).sum())
                .unwrap_or(0)
        };
        assert_eq!(unknowns(&first), 0, "重读认不出来，不该记成漂移证据");
        assert_eq!(unknowns(&again), 0);
        assert_eq!(unknowns(&third), 0);
        assert!(!changed_again, "内容没动就不该推");
        assert!(!changed_third, "更不该每轮都推");
    }

    #[test]
    fn steps_that_have_settled_are_never_read_again() {
        // 落定之后就别再碰：一屏两百步全都每轮重读，等于把增量退化成全量。
        let (runtime, source) = runtime();
        source.insert(
            "c1",
            "b1",
            tool(
                "read_file_v2",
                Some("completed"),
                "2026-08-04T00:00:00.000Z",
            ),
        );
        source.insert("c1", "b2", think("想想", "2026-08-04T00:00:01.000Z"));
        runtime.subscribe("c1", "t");
        let settled = *source.fetch_calls.lock().unwrap();

        runtime.poll("c1");
        runtime.poll("c1");
        assert_eq!(
            *source.fetch_calls.lock().unwrap(),
            settled,
            "全都落定了，一次正文都不该再取"
        );
    }

    #[test]
    fn the_re_read_list_is_capped_so_a_pile_of_stuck_tools_cant_blow_up_the_cost() {
        // 跑到一半被打断的工具会永远停在 `loading`，一个对话攒得下好几个。
        // 不封顶的话，重读名单会一直长，最后每轮都是一次全量。
        let (runtime, source) = runtime();
        for i in 0..(MAX_UNSETTLED_REREADS * 3) {
            source.insert(
                "c1",
                &format!("b{i:03}"),
                tool(
                    "卡住的",
                    Some("loading"),
                    &format!("2026-08-04T00:00:{i:02}.000Z"),
                ),
            );
        }
        runtime.subscribe("c1", "t");
        source.fetch_sizes.lock().unwrap().clear();

        runtime.poll("c1");
        let sizes = source.fetch_sizes.lock().unwrap().clone();
        assert_eq!(
            sizes.iter().sum::<usize>(),
            MAX_UNSETTLED_REREADS,
            "重读名单必须封顶：{sizes:?}"
        );
    }

    #[test]
    fn steps_stay_in_time_order_even_when_bubbles_land_out_of_order() {
        let (runtime, source) = runtime();
        let mut panel = Panel::default();
        source.insert("c1", "b2", think("后发生的", "2026-08-04T00:00:05.000Z"));
        panel.open(&runtime, "c1");
        // 一个更早的气泡后落库——直接追加会让它排在后面，读起来就是乱的。
        source.insert("c1", "b1", think("先发生的", "2026-08-04T00:00:01.000Z"));
        let snapshot = panel.moved(&runtime, "c1");

        assert_eq!(snapshot["steps"][0]["detail"], json!("先发生的"));
        assert_eq!(snapshot["steps"][1]["detail"], json!("后发生的"));
    }

    #[test]
    fn an_all_unknown_composer_reports_drift_instead_of_an_empty_panel() {
        let (runtime, source) = runtime();
        for i in 0..3 {
            source.insert(
                "c1",
                &format!("b{i}"),
                json!({ "type": 2, "capabilityType": 99, "createdAt": "2026-08-04T00:00:00.000Z" }),
            );
        }
        let snapshot = runtime.subscribe("c1", "t");

        assert_eq!(snapshot["totalBubbles"], json!(3));
        assert_eq!(snapshot["totalSteps"], json!(0));
        let drift = snapshot["drift"].as_str().unwrap_or_default();
        assert!(drift.contains("Cursor 可能升级过"), "{drift}");
        assert!(drift.contains("capabilityType=99"), "{drift}");
    }

    #[test]
    fn a_healthy_composer_reports_no_drift_even_with_a_few_unknown_bubbles() {
        // 认得出一部分就不算漂移：Cursor 本来就有我们不关心的气泡类型，
        // 每见到一个就报「升级了」等于狼来了。
        let (runtime, source) = runtime();
        source.insert("c1", "b1", think("正常", "2026-08-04T00:00:00.000Z"));
        source.insert(
            "c1",
            "b2",
            json!({ "type": 2, "capabilityType": 77, "createdAt": "2026-08-04T00:00:01.000Z" }),
        );
        let snapshot = runtime.subscribe("c1", "t");

        assert!(snapshot["drift"].is_null());
        assert_eq!(snapshot["totalSteps"], json!(1));
        assert_eq!(snapshot["unknown"][0]["count"], json!(1));
    }

    #[test]
    fn unsubscribing_drops_the_state_so_the_next_poll_costs_nothing() {
        let (runtime, source) = runtime();
        source.insert("c1", "b1", think("x", "2026-08-04T00:00:00.000Z"));
        runtime.subscribe("c1", "t");
        assert_eq!(runtime.subscribed(), vec!["c1".to_string()]);

        runtime.unsubscribe("c1", "t");
        assert!(runtime.subscribed().is_empty());
        let calls = *source.list_calls.lock().unwrap();
        runtime.poll("c1");
        assert_eq!(*source.list_calls.lock().unwrap(), calls);

        let snapshot = runtime.snapshot("c1");
        assert_eq!(snapshot["subscribed"], json!(false));
    }

    #[test]
    fn two_subscribers_on_one_composer_keep_it_alive_until_both_leave() {
        // 聊天视图常开订阅之后，同一个 composer 会同时被聊天与批量面板看着。
        // 「unsubscribe 无条件拆 watch」会把另一方踢成停在旧快照且无任何报错——
        // 批量任务的会话本来就按 composerId 建，这不是臆想场景。
        let (runtime, source) = runtime();
        source.insert("c1", "b1", think("x", "2026-08-04T00:00:00.000Z"));
        runtime.subscribe("c1", "main:chat");
        runtime.subscribe("c1", "main:panel");

        runtime.unsubscribe("c1", "main:panel");
        assert_eq!(
            runtime.subscribed(),
            vec!["c1".to_string()],
            "聊天那份还订着，watch 不能拆"
        );
        source.insert("c1", "b2", think("y", "2026-08-04T00:00:01.000Z"));
        assert!(runtime.poll("c1").1, "还有人订着就得继续跟");

        runtime.unsubscribe("c1", "main:chat");
        assert!(runtime.subscribed().is_empty());
    }

    #[test]
    fn a_reconnecting_subscriber_is_counted_once_so_reloads_dont_leak() {
        // 窗口 reload 后同一个订阅者会再订一次而没有对应的退订。按计数做的话，
        // 这张票永远还不掉，轮询线程会陪着一个死掉的 webview 查库查到进程结束。
        let (runtime, source) = runtime();
        source.insert("c1", "b1", think("x", "2026-08-04T00:00:00.000Z"));
        runtime.subscribe("c1", "main:chat");
        runtime.subscribe("c1", "main:chat");

        runtime.unsubscribe("c1", "main:chat");
        assert!(runtime.subscribed().is_empty(), "同一订阅者重订不该攒票");
    }

    #[test]
    fn concurrent_refreshes_never_put_the_same_bubble_in_twice() {
        // 命令线程（订阅）与轮询线程会同时进来，各自读到同一份 seen、算出同一批新气泡。
        // seen 的插入是幂等的，steps 的追加不是——不串起来同一步会进去两遍，
        // 界面上表现成重复的 key 与凭空多出来的步骤。
        let (runtime, source) = runtime();
        for i in 0..40 {
            source.insert(
                "c1",
                &format!("b{i:03}"),
                think(
                    &format!("第 {i} 步"),
                    &format!("2026-08-04T00:00:{i:02}.000Z"),
                ),
            );
        }
        // 直接建状态而不走 subscribe：要的就是让这 8 个线程去抢第一次全量。
        runtime
            .watched
            .lock()
            .unwrap()
            .entry("c1".into())
            .or_default();

        let racers: Vec<_> = (0..8)
            .map(|_| {
                let runtime = Arc::clone(&runtime);
                std::thread::spawn(move || runtime.poll("c1"))
            })
            .collect();
        for racer in racers {
            racer.join().expect("轮询线程不该炸");
        }

        assert_eq!(runtime.snapshot("c1")["totalSteps"], json!(40));
    }

    #[test]
    fn a_tick_with_nothing_new_reports_no_change_so_no_event_goes_out() {
        let (runtime, source) = runtime();
        source.insert("c1", "b1", think("第一步", "2026-08-04T00:00:00.000Z"));
        runtime.subscribe("c1", "t");

        // 对话闲着的时候，这一轮的开销就该只是那次 key 查询——
        // 照推一份两百步的快照等于每秒让前端白重排一次。
        assert!(!runtime.poll("c1").1);

        source.insert("c1", "b2", think("第二步", "2026-08-04T00:00:01.000Z"));
        assert!(runtime.poll("c1").1);
    }

    #[test]
    fn an_unchanged_tick_doesnt_even_build_the_snapshot() {
        // 「没变就不推」原先只省下了 IPC：快照照样每轮拼一份，然后被调用方丢掉。
        // 面板开着、对话闲着是常态，于是最多两百步连同各自的正文每轮白拼一次。
        let (runtime, source) = runtime();
        for i in 0..40 {
            source.insert(
                "c1",
                &format!("b{i:03}"),
                think(
                    &format!("第 {i} 步"),
                    &format!("2026-08-04T00:00:{i:02}.000Z"),
                ),
            );
        }
        runtime.subscribe("c1", "t");

        let (snapshot, changed) = runtime.poll("c1");
        assert!(!changed);
        assert!(snapshot.is_none(), "没变化的那一轮不该拼快照");

        // 变了当然照给——不然界面就更新不了了。
        source.insert("c1", "b900", think("新的一步", "2026-08-04T00:01:00.000Z"));
        assert_eq!(moved(&runtime, "c1")["totalSteps"], json!(41));
    }

    #[test]
    fn a_read_error_is_pushed_once_and_so_is_recovering_from_it() {
        let (runtime, source) = runtime();
        source.insert("c1", "b1", think("正常", "2026-08-04T00:00:00.000Z"));
        runtime.subscribe("c1", "t");

        *source.fail.lock().unwrap() = Some("database is locked".into());
        let snapshot = moved(&runtime, "c1");
        assert_eq!(snapshot["error"], json!("database is locked"));

        // Cursor 一边写、我们一边撞锁是常态，同一条错每秒推一次只是刷屏。
        assert!(!runtime.poll("c1").1);

        // 恢复那一下必须推，否则界面上那行红字撤不掉。
        *source.fail.lock().unwrap() = None;
        let snapshot = moved(&runtime, "c1");
        assert!(snapshot["error"].is_null());
    }

    #[test]
    fn a_bubble_whose_body_didnt_come_back_is_retried_instead_of_being_lost() {
        // `fetch_bubbles` 撞上写锁 / 正文正写到一半时是**静默跳过**的。
        // 跳过的那个要是照样记进 `seen`，就永远没有下一轮了——那一步从面板上凭空消失，
        // 而它跟「这一步还没发生」看起来一模一样。
        let (runtime, source) = runtime();
        let mut panel = Panel::default();
        source.insert("c1", "b1", think("看得见的", "2026-08-04T00:00:00.000Z"));
        source.insert("c1", "b2", think("差点丢掉的", "2026-08-04T00:00:01.000Z"));
        source.swallow("b2");

        let snapshot = panel.open(&runtime, "c1");
        assert_eq!(snapshot["totalSteps"], json!(1), "取不回来的这一步先不算数");
        assert_eq!(snapshot["totalBubbles"], json!(2), "但键是列到了的");

        source.stop_swallowing();
        let snapshot = panel.moved(&runtime, "c1");
        assert_eq!(snapshot["totalSteps"], json!(2));
        assert_eq!(snapshot["steps"][1]["detail"], json!("差点丢掉的"));
    }

    #[test]
    fn a_bubble_that_never_reads_is_given_up_on_rather_than_fetched_forever() {
        // 重试要有上界：正文永远读不出来的气泡（不是 JSON、已被删）
        // 不该每秒都去捞一次。
        let (runtime, source) = runtime();
        source.insert("c1", "b1", think("正常", "2026-08-04T00:00:00.000Z"));
        source.insert("c1", "b2", think("读不出来", "2026-08-04T00:00:01.000Z"));
        source.swallow("b2");

        runtime.subscribe("c1", "t");
        for _ in 0..MAX_FETCH_MISSES {
            runtime.poll("c1");
        }
        let settled = *source.fetch_calls.lock().unwrap();

        runtime.poll("c1");
        runtime.poll("c1");
        assert_eq!(
            *source.fetch_calls.lock().unwrap(),
            settled,
            "试够 {MAX_FETCH_MISSES} 次就该认栽，别每轮都去捞"
        );
    }

    #[test]
    fn the_step_window_is_bounded_but_the_total_still_counts_everything() {
        // 后端原先是订阅多久就攒多久：一个跑了几千步的会话能攒出几 MB 且再也不释放，
        // 而前端永远只看得见最后一屏。
        let (runtime, source) = runtime();
        let n = RETAIN_STEPS + 150;
        for i in 0..n {
            source.insert(
                "c1",
                &format!("b{i:05}"),
                think(
                    &format!("第 {i} 步"),
                    &format!("2026-08-04T00:{:02}:{:02}.000Z", i / 60, i % 60),
                ),
            );
        }
        let snapshot = runtime.subscribe("c1", "t");

        assert_eq!(
            snapshot["totalSteps"],
            json!(n),
            "总数得报全，前端拿它算「省略了几步」"
        );
        assert_eq!(snapshot["steps"].as_array().unwrap().len(), MAX_STEPS);
        assert_eq!(
            runtime.cell("c1").unwrap().lock().unwrap().steps.len(),
            RETAIN_STEPS,
            "留在内存里的步数必须封顶"
        );
        // 留下的得是最后那一段，不是最前面那一段。
        let last = snapshot["steps"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .clone();
        assert_eq!(last["detail"], json!(format!("第 {} 步", n - 1)));
    }

    #[test]
    fn the_first_pull_of_a_long_conversation_is_fetched_in_chunks() {
        // 一次把上千个气泡的正文全要回来，光原文就是十几 MB，解析成 Value 还要再翻几倍。
        // 分批之后峰值内存与对话长度无关。
        let (runtime, source) = runtime();
        let n = FETCH_CHUNK * 2 + 40;
        for i in 0..n {
            source.insert(
                "c1",
                &format!("b{i:05}"),
                think(
                    "x",
                    &format!("2026-08-04T00:{:02}:{:02}.000Z", i / 60, i % 60),
                ),
            );
        }
        runtime.subscribe("c1", "t");

        let sizes = source.fetch_sizes.lock().unwrap().clone();
        assert!(
            sizes.iter().all(|n| *n <= FETCH_CHUNK),
            "每批都不该超过上限：{sizes:?}"
        );
        assert_eq!(sizes.iter().sum::<usize>(), n, "分批不能漏掉谁");
    }

    #[test]
    fn a_slow_read_on_one_composer_doesnt_freeze_the_others() {
        // 读库慢的时候（撞上 busy_timeout 就是三秒）只该挡住它自己。
        // 内外一把锁的时候，前端点一下收起面板要排在轮询线程那次读库后面——
        // 那就是三秒的界面僵住。
        let inner = Arc::new(FakeBubbles::default());
        inner.insert("slow", "b1", think("卡住的", "2026-08-04T00:00:00.000Z"));
        inner.insert("fast", "b1", think("等不起的", "2026-08-04T00:00:00.000Z"));
        let gate = Arc::new(Gate::default());
        let runtime = Arc::new(MirrorRuntime::new(Arc::new(GatedBubbles {
            inner,
            slow: "slow".into(),
            gate: Arc::clone(&gate),
        })));

        let stuck = {
            let runtime = Arc::clone(&runtime);
            std::thread::spawn(move || runtime.subscribe("slow", "t"))
        };
        gate.wait_until_someone_is_stuck();

        let (tx, rx) = std::sync::mpsc::channel();
        {
            let runtime = Arc::clone(&runtime);
            std::thread::spawn(move || tx.send(runtime.subscribe("fast", "t")));
        }
        let landed = rx.recv_timeout(Duration::from_secs(2));
        // 「慢的那个确实还卡着」这一句不能省：门要是根本没关上，
        // 这个测试就退化成一句永远成立的废话。
        let still_stuck = !stuck.is_finished();

        gate.open();
        stuck.join().expect("卡住的那个线程不该炸");
        assert!(still_stuck, "门没关上，这一轮什么都没验到");
        assert!(landed.is_ok(), "另一个对话读库读到一半，不该把这一个也挡住");
    }

    /// 一扇能从外面打开的门，外加「有人卡在门口了没」。
    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        changed: std::sync::Condvar,
        stuck: Mutex<usize>,
        arrived: std::sync::Condvar,
    }

    impl Gate {
        fn enter(&self) {
            *self.stuck.lock().unwrap() += 1;
            self.arrived.notify_all();
            let mut open = self.open.lock().unwrap();
            while !*open {
                open = self.changed.wait(open).unwrap();
            }
        }

        fn wait_until_someone_is_stuck(&self) {
            let mut stuck = self.stuck.lock().unwrap();
            while *stuck == 0 {
                stuck = self.arrived.wait(stuck).unwrap();
            }
        }

        fn open(&self) {
            *self.open.lock().unwrap() = true;
            self.changed.notify_all();
        }
    }

    /// 只对某一个对话卡在读库里的气泡源。
    struct GatedBubbles {
        inner: Arc<FakeBubbles>,
        slow: String,
        gate: Arc<Gate>,
    }

    impl BubbleSource for GatedBubbles {
        fn list_bubble_ids(&self, composer_id: &str) -> Result<Vec<String>, String> {
            if composer_id == self.slow {
                self.gate.enter();
            }
            self.inner.list_bubble_ids(composer_id)
        }

        fn fetch_bubbles(
            &self,
            composer_id: &str,
            ids: &[String],
        ) -> Result<Vec<(String, Value)>, String> {
            self.inner.fetch_bubbles(composer_id, ids)
        }
    }

    #[test]
    fn only_the_last_screenful_of_steps_is_sent_but_the_total_is_still_reported() {
        let (runtime, source) = runtime();
        for i in 0..(MAX_STEPS + 30) {
            source.insert(
                "c1",
                &format!("b{i:04}"),
                think(
                    &format!("第 {i} 步"),
                    &format!("2026-08-04T00:00:{:02}.000Z", i % 60),
                ),
            );
        }
        let snapshot = runtime.subscribe("c1", "t");
        assert_eq!(snapshot["totalSteps"], json!(MAX_STEPS + 30));
        assert_eq!(snapshot["steps"].as_array().unwrap().len(), MAX_STEPS);
    }

    #[test]
    fn a_delta_carries_the_order_but_only_the_bodies_the_panel_lacks() {
        // 整屏是 200 步 153 KB，而活跃时每 250 ms 推一次、逐轮真变的通常就一步。
        // 每次都把整屏推过去就是 600 KB/s 的 IPC 去送 3 KB/s 的变化。
        let (runtime, source) = runtime();
        for i in 0..5 {
            source.insert(
                "c1",
                &format!("b{i}"),
                think("已经在面板上的", &format!("2026-08-04T00:00:0{i}.000Z")),
            );
        }
        runtime.subscribe("c1", "t");

        source.insert("c1", "b9", think("刚发生的", "2026-08-04T00:00:09.000Z"));
        let delta = moved(&runtime, "c1");

        assert_eq!(
            delta["order"].as_array().unwrap().len(),
            6,
            "顺序得整份给：前端照着它摆，不该自己再写一份排序规则"
        );
        let bodies = delta["steps"].as_array().unwrap();
        assert_eq!(bodies.len(), 1, "前端已经有的那五步不该再发一遍正文");
        assert_eq!(bodies[0]["detail"], json!("刚发生的"));
    }

    #[test]
    fn a_rewritten_step_is_pushed_again_even_though_the_panel_already_had_it() {
        // 工具从 `loading` 原地改写成 `completed`。这一步前端手上是有正文的，
        // 但那份是旧的——不重发，界面上那一步就永远转不完。
        let (runtime, source) = runtime();
        source.insert(
            "c1",
            "b1",
            tool(
                "run_terminal_command_v2",
                Some("loading"),
                "2026-08-04T00:00:00.000Z",
            ),
        );
        source.insert("c1", "b2", think("别的", "2026-08-04T00:00:01.000Z"));
        runtime.subscribe("c1", "t");

        let mut done = tool(
            "run_terminal_command_v2",
            Some("completed"),
            "2026-08-04T00:00:00.000Z",
        );
        done["toolFormerData"]["result"] = json!("跑完了");
        source.insert("c1", "b1", done);

        let bodies = moved(&runtime, "c1");
        let bodies = bodies["steps"].as_array().unwrap();
        assert_eq!(bodies.len(), 1, "只有被改写的那一步要重发");
        assert_eq!(bodies[0]["bubbleId"], json!("b1"));
        assert_eq!(bodies[0]["status"], json!("completed"));
    }

    #[test]
    fn re_fetching_a_snapshot_always_carries_every_body() {
        // 前端漏了一帧就会发现 `order` 里有它没正文的 id，于是走这条重取。
        // 这一份要是也只带增量，那前端永远补不齐，会一直重取下去。
        let (runtime, source) = runtime();
        for i in 0..4 {
            source.insert(
                "c1",
                &format!("b{i}"),
                think("步", &format!("2026-08-04T00:00:0{i}.000Z")),
            );
        }
        runtime.subscribe("c1", "t");
        assert!(moved_is_none(&runtime, "c1"), "没变化的一轮本来就不该推");

        let full = runtime.snapshot("c1");
        assert_eq!(full["order"].as_array().unwrap().len(), 4);
        assert_eq!(
            full["steps"].as_array().unwrap().len(),
            4,
            "重取必须带齐正文，否则前端补不上、会一直重取"
        );
    }

    fn moved_is_none(runtime: &MirrorRuntime, composer_id: &str) -> bool {
        let (snapshot, changed) = runtime.poll(composer_id);
        !changed && snapshot.is_none()
    }

    #[test]
    fn steps_that_leave_the_window_stop_occupying_the_sent_list() {
        // `sent` 要是只进不出，订着一个跑几千步的会话就是一张无界增长的表。
        let (runtime, source) = runtime();
        for i in 0..(MAX_STEPS + 40) {
            source.insert(
                "c1",
                &format!("b{i:04}"),
                think(
                    "步",
                    &format!("2026-08-04T00:{:02}:{:02}.000Z", i / 60, i % 60),
                ),
            );
        }
        runtime.subscribe("c1", "t");

        let cell = runtime.cell("c1").expect("订过就该有");
        let sent = cell.lock().unwrap().sent.len();
        assert_eq!(sent, MAX_STEPS, "已发名单只该盯着窗口内那一屏，实际 {sent}");
    }

    // ── 空壳 / 跟读窗口 / 闸 / 定档（2026-09-07 实测推翻「思考与正文一次写定」之后补的）──

    /// 2026-09-07 实测本对话里那条正文空壳落库的时刻，测试里的时间都围着它拨。
    const AT: &str = "2026-09-07T00:34:01.320Z";

    fn at_ms() -> i64 {
        iso_utc_to_ms(AT).expect("夹具时间得能解析")
    }

    /// 可拨的时钟：`PENDING_GRACE_MS` 是 3 分钟、`TEXT_REREAD_MS` 是 20 秒，
    /// 真等是不可能的，拨过去才验得到「到点放弃 / 到点不再读」。
    fn runtime_at(now: i64) -> (Arc<MirrorRuntime>, Arc<FakeBubbles>, Arc<AtomicI64>) {
        let source = Arc::new(FakeBubbles::default());
        let clock = Arc::new(AtomicI64::new(now));
        let handle = Arc::clone(&clock);
        let runtime = Arc::new(MirrorRuntime::with_clock(
            source.clone(),
            Box::new(move || handle.load(Ordering::Relaxed)),
        ));
        (runtime, source, clock)
    }

    fn reply(text: &str, at: &str) -> Value {
        json!({ "type": 2, "createdAt": at, "text": text })
    }

    fn fetches(source: &FakeBubbles) -> usize {
        *source.fetch_calls.lock().unwrap()
    }

    #[test]
    fn a_reply_that_lands_empty_shows_up_once_cursor_fills_it_in() {
        // 实测（Cursor 3.18.9）：正文气泡创建那一刻以 `text: ""` 落库，5.7 s 后的下一次
        // 刷盘才填上字。原先空壳被当「本来就没内容」丢掉并记进 `seen`，之后永远不读——
        // live 视图里回合中间的助手正文整段缺失，重开会话才出现。
        let (runtime, source, _clock) = runtime_at(at_ms() + 100);
        let mut panel = Panel::default();
        source.insert("c1", "b0", think("先想想", "2026-09-07T00:34:00.000Z"));
        source.insert("c1", "b1", reply("", AT));

        let snap = panel.open(&runtime, "c1");
        assert_eq!(snap["totalSteps"], json!(1), "空壳还不是一步");
        assert_eq!(snap["totalBubbles"], json!(2), "但键是列到了的");
        // 仍是空壳：重读了、没变、不推。
        assert!(!runtime.poll("c1").1);

        source.insert("c1", "b1", reply("第三个探针在录了", AT));
        let snap = panel.moved(&runtime, "c1");
        assert_eq!(snap["totalSteps"], json!(2), "填上字就该成为一步");
        assert_eq!(snap["steps"][1]["kind"], json!("text"));
        assert_eq!(snap["steps"][1]["detail"], json!("第三个探针在录了"));
    }

    #[test]
    fn a_placeholder_that_never_fills_is_given_up_after_the_grace_period() {
        // 真库里确有永远空着的收尾占位气泡。不封顶的话它每拍都被捞一次，直到退订。
        let (runtime, source, clock) = runtime_at(at_ms());
        source.insert("c1", "b0", think("正常", "2026-09-07T00:34:00.000Z"));
        source.insert("c1", "b1", reply("", AT));
        runtime.subscribe("c1", "t");

        let before = fetches(&source);
        runtime.poll("c1");
        assert_eq!(fetches(&source), before + 1, "宽限期内空壳每拍都要回头看");

        clock.store(at_ms() + PENDING_GRACE_MS + 1, Ordering::Relaxed);
        runtime.poll("c1");
        let settled = fetches(&source);
        runtime.poll("c1");
        runtime.poll("c1");
        assert_eq!(
            fetches(&source),
            settled,
            "过了 {PENDING_GRACE_MS} ms 就该放弃，不再捞"
        );
    }

    #[test]
    fn historical_placeholders_expire_on_the_spot_instead_of_being_watched_for_minutes() {
        // 订阅一个老对话时，历史上永远空着的占位气泡的 `createdAt` 早在几周前——
        // 空了多久按它自己的时间算，当拍就过期，不会为一条旧壳白盯 3 分钟。
        let (runtime, source, _clock) = runtime_at(at_ms());
        source.insert("c1", "b1", think("旧的", "2026-08-04T00:00:00.000Z"));
        source.insert("c1", "b2", reply("", "2026-08-04T00:00:01.000Z"));
        runtime.subscribe("c1", "t");

        let settled = fetches(&source);
        runtime.poll("c1");
        runtime.poll("c1");
        assert_eq!(fetches(&source), settled, "历史空壳不该被盯着重读");
    }

    #[test]
    fn a_thought_that_gets_its_duration_later_stops_spinning() {
        // 前端把「没时长」画成「正在思考」一直转；Cursor 想完才补 `thinkingDurationMs`。
        // 思考原先一读定终身，那一行就永远转。
        let (runtime, source, _clock) = runtime_at(at_ms() + 100);
        let mut panel = Panel::default();
        source.insert(
            "c1",
            "b1",
            json!({ "type": 2, "capabilityType": 30, "createdAt": AT, "thinking": { "text": "先看看", "signature": "s" } }),
        );
        let snap = panel.open(&runtime, "c1");
        assert!(snap["steps"][0]["durationMs"].is_null());

        let before = fetches(&source);
        assert!(!runtime.poll("c1").1, "内容没变就不推");
        assert_eq!(fetches(&source), before + 1, "没时长的思考该被重读");

        source.insert("c1", "b1", think("先看看", AT));
        let snap = panel.moved(&runtime, "c1");
        assert_eq!(
            snap["steps"][0]["durationMs"],
            json!(100),
            "补上的时长要推到前端"
        );

        let settled = fetches(&source);
        runtime.poll("c1");
        assert_eq!(fetches(&source), settled, "落定之后不再读");
    }

    #[test]
    fn a_streaming_reply_keeps_being_re_read_for_a_while_after_it_changes() {
        // 长回答会不会流式半截落库没有样本，留一个窗口兜住：每次改写都再跟 20 s，
        // 最后一次改写之后过了窗口才撒手。
        let (runtime, source, clock) = runtime_at(at_ms() + 100);
        let mut panel = Panel::default();
        source.insert("c1", "b1", reply("第一", AT));
        panel.open(&runtime, "c1");

        source.insert("c1", "b1", reply("第一段写完了", AT));
        let snap = panel.moved(&runtime, "c1");
        assert_eq!(snap["steps"][0]["detail"], json!("第一段写完了"));

        clock.store(at_ms() + 100 + 15_000, Ordering::Relaxed);
        source.insert("c1", "b1", reply("第一段写完了，第二段也写完了", AT));
        let snap = panel.moved(&runtime, "c1");
        assert!(
            snap["steps"][0]["detail"]
                .as_str()
                .unwrap()
                .contains("第二段"),
            "窗口内的改写要跟到"
        );

        clock.store(
            at_ms() + 100 + 15_000 + TEXT_REREAD_MS + 1,
            Ordering::Relaxed,
        );
        runtime.poll("c1");
        let settled = fetches(&source);
        runtime.poll("c1");
        assert_eq!(
            fetches(&source),
            settled,
            "最后一次改写之后过了 {TEXT_REREAD_MS} ms 就不该再读"
        );
    }

    #[test]
    fn the_pending_re_read_list_is_capped() {
        // 与工具重读名单同一个道理：不封顶，一堆空壳会让每拍退化成一次全量。
        let (runtime, source, _clock) = runtime_at(at_ms() + 100);
        for i in 0..(MAX_PENDING_REREADS * 3) {
            source.insert("c1", &format!("b{i:03}"), reply("", AT));
        }
        runtime.subscribe("c1", "t");
        source.fetch_sizes.lock().unwrap().clear();

        runtime.poll("c1");
        let sizes = source.fetch_sizes.lock().unwrap().clone();
        assert_eq!(
            sizes.iter().sum::<usize>(),
            MAX_PENDING_REREADS,
            "空壳重读名单必须封顶：{sizes:?}"
        );
    }

    #[test]
    fn an_unchanged_data_version_skips_the_key_query_entirely() {
        // 闸的意义：库一个字节没变，这一拍连 key 都不查。空闲期每拍只剩一条 PRAGMA。
        let (runtime, source) = runtime();
        source.insert("c1", "b1", think("第一步", "2026-08-04T00:00:00.000Z"));
        runtime.subscribe("c1", "t");

        let calls = *source.list_calls.lock().unwrap();
        assert!(!runtime.sweep(), "没变化就没东西推");
        assert_eq!(
            *source.list_calls.lock().unwrap(),
            calls + 1,
            "头一拍还没有基线，得查一次"
        );
        runtime.sweep();
        runtime.sweep();
        assert_eq!(
            *source.list_calls.lock().unwrap(),
            calls + 1,
            "版本没变，一次 key 查询都不该发"
        );

        source.insert("c1", "b2", think("第二步", "2026-08-04T00:00:01.000Z"));
        assert!(runtime.sweep(), "库变了就该查、该推");
        assert_eq!(*source.list_calls.lock().unwrap(), calls + 2);
    }

    #[test]
    fn a_source_that_cannot_answer_data_version_is_polled_every_sweep() {
        // 闸只能省事、不能挡事：来源答不上来就当每拍都变了。
        let (runtime, source) = runtime();
        *source.version.lock().unwrap() = None;
        source.insert("c1", "b1", think("x", "2026-08-04T00:00:00.000Z"));
        runtime.subscribe("c1", "t");

        let calls = *source.list_calls.lock().unwrap();
        runtime.sweep();
        runtime.sweep();
        runtime.sweep();
        assert_eq!(*source.list_calls.lock().unwrap(), calls + 3);
    }

    #[test]
    fn nobody_subscribed_means_the_sweep_does_not_even_ask_the_db_version() {
        let (runtime, source) = runtime();
        runtime.sweep();
        assert_eq!(
            *source.version_calls.lock().unwrap(),
            0,
            "没人看就一个查询都不发"
        );
    }

    #[test]
    fn the_tick_tightens_after_a_change_and_relaxes_when_quiet() {
        // 原先按「这一拍推没推」退档：一轮没动就 1 s、八轮 2 s。Cursor 成批刷盘、间隔
        // 最长实测 19.4 s，于是几乎每次刷盘都撞在慢拍上。改成按「最近动过没」定档。
        let (runtime, source, clock) = runtime_at(at_ms());
        assert_eq!(runtime.tick(), TICK_ASLEEP, "从没动过就按最松的");

        source.insert("c1", "b1", think("x", AT));
        runtime.subscribe("c1", "t");
        assert_eq!(runtime.tick(), TICK_HOT, "刚订阅那几十秒按最紧的跟");

        clock.store(at_ms() + HOT_FOR_MS, Ordering::Relaxed);
        assert_eq!(runtime.tick(), TICK_WARM);
        clock.store(at_ms() + WARM_FOR_MS, Ordering::Relaxed);
        assert_eq!(runtime.tick(), TICK_ASLEEP);

        // 一步落地又拉回最紧。
        source.insert("c1", "b2", think("y", "2026-09-07T00:39:01.320Z"));
        assert!(runtime.poll("c1").1);
        assert_eq!(runtime.tick(), TICK_HOT);
    }

    /// 量一下增量到底省了多少。**这是测量不是断言**——守住行为的是上面那几条。
    ///
    /// 跑法（`--exact` 比的是完整模块路径，只写半截会被判成不匹配、跑出「0 passed」）：
    ///
    /// ```text
    /// cargo test --release -p linger --bin linger \
    ///   mirror::tests::measure_push_cost -- --ignored --exact --nocapture
    /// ```
    ///
    /// 本机 200 步窗口（思考截 400 字、工具参数与结果各截 200 字，36 位 UUID 作 bubbleId）实测：
    /// 整屏 **560 µs / 163 KB**，新增一步的增量 **33 µs / 8.5 KB**——**19 倍**。
    /// 增量这 8.5 KB 几乎全是那 200 个顺序 id；正文只有变了的那一条。
    /// 活跃时每 250 ms 推一次，也就是 650 KB/s 降到 34 KB/s。
    #[test]
    #[ignore = "一次性测量，不是断言"]
    fn measure_push_cost() {
        let (runtime, source) = runtime();
        let fat = |i: usize| {
            let at = format!("2026-08-04T00:{:02}:{:02}.000Z", i / 60, i % 60);
            if i % 3 == 0 {
                think(&"一段大致相当于真实思考长度的正文。".repeat(12), &at)
            } else {
                let mut t = tool("read_file_v2", Some("completed"), &at);
                t["toolFormerData"]["result"] =
                    json!("一段大致相当于真实工具结果长度的正文。".repeat(12));
                t
            }
        };
        // 真实 bubbleId 是 36 位 UUID。用短 id 量会把 `order` 那一段算便宜了，
        // 而增量的载荷几乎全是它。
        for i in 0..(MAX_STEPS + 50) {
            source.insert(
                "c1",
                &format!("1f8772df-9b07-4475-b233-fbf017ff{i:04}"),
                fat(i),
            );
        }

        runtime.subscribe("c1", "t");
        let cell = runtime.cell("c1").expect("订过就该有");
        let rounds = 200;
        // 稳态一轮的样子：前端已经有整屏，这一轮只多出/改了一步。
        let forget_one = |state: &mut Watched| {
            let last = state.steps.last().expect("有步骤").bubble_id.clone();
            state.sent.remove(&last);
        };
        let time = |label: &str, full: bool| {
            let bytes = {
                let mut state = cell.lock().unwrap();
                forget_one(&mut state);
                serde_json::to_string(&state.payload("c1", full))
                    .unwrap()
                    .len()
            };
            let started = std::time::Instant::now();
            for _ in 0..rounds {
                let mut state = cell.lock().unwrap();
                forget_one(&mut state);
                std::hint::black_box(state.payload("c1", full));
            }
            eprintln!(
                "{label}: {:?}/次, 载荷 {bytes} 字节",
                started.elapsed() / rounds
            );
        };
        time("整屏（订阅那一下）", true);
        time("增量（新增一步）", false);
    }
}
