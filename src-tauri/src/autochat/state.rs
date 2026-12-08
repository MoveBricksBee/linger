//! Auto-chat orchestration state: client registry, task/batch state machine,
//! command dispatch and progress aggregation. No Cursor runtime here — this is
//! the HTTP-orchestrator half (M-B). The retry loop itself lives in the injected
//! hook (M-C) and talks to this over HTTP (see `server.rs`).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::decide::RetryCfg;
use super::driver::{DriveTask, ModelParam};
use crate::modes::{BatchSummary, CompletionHook, TaskSummary, MODE_NORMAL, MODE_RETRY};
use crate::store::{gen_id, now_ms};

const BATCH_IDLE: &str = "idle";
const BATCH_RUNNING: &str = "running";
const BATCH_PAUSED: &str = "paused";
const BATCH_STOPPED: &str = "stopped";
const BATCH_DONE: &str = "done";

/// Cursor 侧的 `unifiedMode`。面板上叫 Agent / Ask。
pub const SESSION_MODE_AGENT: &str = "agent";
pub const SESSION_MODE_CHAT: &str = "chat";
pub const SESSION_MODE_PLAN: &str = "plan";

/// 只认 `chat`，其余一律回落 `agent`——未知取值不该悄悄改变一整批会话的性质。
pub fn normalize_session_mode(raw: Option<&str>) -> String {
    match raw {
        Some(SESSION_MODE_CHAT) => SESSION_MODE_CHAT.to_string(),
        _ => SESSION_MODE_AGENT.to_string(),
    }
}

/// 输入栏 / setMode / createAndSubmit 的模式白名单。批量面板不要走这里。
pub fn normalize_composer_mode(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some(SESSION_MODE_CHAT) => SESSION_MODE_CHAT.to_string(),
        Some(SESSION_MODE_PLAN) => SESSION_MODE_PLAN.to_string(),
        Some(SESSION_MODE_AGENT) => SESSION_MODE_AGENT.to_string(),
        _ => SESSION_MODE_AGENT.to_string(),
    }
}

const TASK_PENDING: &str = "pending";
const TASK_IN_PROGRESS: &str = "in_progress";
const TASK_DONE: &str = "done";
const TASK_FAILED: &str = "failed";
const TASK_PAUSED: &str = "paused";

/// SSE 断开之后，心跳还能把窗口撑在线多久。
///
/// 心跳节奏由 `linger_bridge::DEFAULT_POLL_MS`（2s）下发，15s ≈ 连丢七拍。
const CLIENT_ONLINE_TTL_MS: i64 = 15_000;

#[derive(Debug, Clone)]
struct ClientInfo {
    title: String,
    location: String,
    workspace_paths: Vec<String>,
    network_type: Option<String>,
    focused: bool,
    composer_statuses: Value,
    /// 命令通道（linger-bridge SSE）是否连着。
    ///
    /// 这是「窗口在线」的**权威信号**：命令就是从这条通道推过去的。心跳只是渲染进程里的
    /// `setTimeout`，窗口最小化时会被 Chromium 降频到分钟级，光看心跳会把好端端的窗口判死。
    sse_connected: bool,
    /// glass（Cursor Agents）窗口本体报的项目数。大于 0 表示这个窗口在面板上由它的
    /// 项目条目（`<clientId>::<workspaceId>`）代表，本体不列——它没有工作区，选了也不知道
    /// 会开到哪个项目里。经典窗口与项目条目都是 0。
    workspace_count: usize,
    first_seen_ms: i64,
    last_seen_ms: i64,
}

impl ClientInfo {
    fn new(now_ms: i64) -> Self {
        Self {
            title: String::new(),
            location: String::new(),
            workspace_paths: Vec::new(),
            network_type: None,
            focused: false,
            composer_statuses: json!([]),
            sse_connected: false,
            workspace_count: 0,
            first_seen_ms: now_ms,
            last_seen_ms: now_ms,
        }
    }

    fn online(&self, now_ms: i64) -> bool {
        self.sse_connected || now_ms.saturating_sub(self.last_seen_ms) <= CLIENT_ONLINE_TTL_MS
    }

    /// 面板上是否列出这一条：在线，且不是「由项目条目代表」的 glass 窗口本体。
    fn listed(&self, now_ms: i64) -> bool {
        self.online(now_ms) && self.workspace_count == 0
    }

    fn to_panel_json(&self, client_id: &str) -> Value {
        json!({
            "clientId": client_id,
            "title": self.title,
            "location": self.location,
            "workspacePaths": self.workspace_paths,
            "networkType": self.network_type,
            "focused": self.focused,
            "composerStatuses": self.composer_statuses,
            "lastSeenMs": self.last_seen_ms,
        })
    }
}

#[derive(Debug, Clone)]
struct TaskInfo {
    id: String,
    title: String,
    text: String,
    batch_id: String,
    client_id: String,
    origin: String,
    /// "send" | "send_with_retry" | "delete_composer"
    action: String,
    status: String,
    step: String,
    error: String,
    retry_count: i64,
    composer_id: String,
    reuse_existing_chat: bool,
    linger_assistant_baseline: Option<u32>,
    /// ms after the batch started, at the moment this task was handed to a driver thread
    dispatched_at_ms: Option<i64>,
    /// ms after the batch started, first time the composer was actually observed
    mounted_at_ms: Option<i64>,
    /// false = 只建会话、不提交提示词（面板上的「只创建，不发送」）
    submit: bool,
    /// 会话类型：`agent` 或 `chat`（面板上的 Agent / Ask）
    session_mode: String,
    /// 会话用哪个模型。空 = 不指定，沿用 Cursor 模型选择器上当前的那一个。
    model: String,
    /// 开不开 Max。
    max_mode: bool,
    /// 模型自己那几个旋钮（effort / fast / reasoning …）。空 = 走该模型的默认档。
    model_params: Vec<ModelParam>,
}

impl TaskInfo {
    fn is_terminal(&self) -> bool {
        self.status == TASK_DONE || self.status == TASK_FAILED
    }

    fn is_active(&self) -> bool {
        self.status == TASK_PENDING || self.status == TASK_IN_PROGRESS
    }

    fn to_command_item(&self) -> Value {
        json!({
            "action": self.action,
            "id": self.id,
            "title": self.title,
            "text": self.text,
            "batchId": self.batch_id,
            "composerId": self.composer_id,
            "origin": self.origin,
            "reuseExistingChat": self.reuse_existing_chat,
            "lingerAssistantBaseline": self.linger_assistant_baseline,
            "submit": self.submit,
            "sessionMode": self.session_mode,
            "model": self.model,
            "maxMode": self.max_mode,
        })
    }

    fn to_progress(&self) -> Value {
        json!({
            "id": self.id,
            "title": self.title,
            "text": self.text,
            "status": self.status,
            "step": self.step,
            "error": self.error,
            "retryCount": self.retry_count,
            "composerId": self.composer_id,
            "batchId": self.batch_id,
            "origin": self.origin,
            "clientId": self.client_id,
            "dispatchedAtMs": self.dispatched_at_ms,
            "mountedAtMs": self.mounted_at_ms,
        })
    }
}

#[derive(Debug, Default)]
struct Inner {
    /// bound HTTP port once the server thread is listening
    server_port: Option<u16>,
    batch_id: Option<String>,
    batch_status: Option<String>,
    selected_client_ids: Vec<String>,
    clients: HashMap<String, ClientInfo>,
    /// task id -> task (insertion order tracked separately for stable progress)
    tasks: HashMap<String, TaskInfo>,
    task_order: Vec<String>,
    /// per-client one-shot commands (switch_network, etc.) delivered once
    oneshot: HashMap<String, VecDeque<Value>>,
    /// clients already told to stop for the current stopped batch
    stop_sent: Vec<String>,
    /// dispatch rhythm for the current run, set by `start_batch` and read by the orchestrator
    pacing: BatchPacing,
    /// wall clock at `start_batch`; task timings are recorded relative to it
    batch_started_ms: Option<i64>,
    /// 本批次跑的是哪个玩法模式，批次转 done 时据此选终态动作
    mode_id: Option<String>,
    /// 本批次的重试参数。与 pacing 同理存在状态里：`auto_chat_resume` 不带 `StartArgs`
    retry_cfg: RetryCfg,
    /// 预热草稿用哪个模型、开不开 Max、几个参数。它不属于任何一条任务，所以只能存批次上——派发线程要用。
    warmup_model: String,
    warmup_max_mode: bool,
    warmup_model_params: Vec<ModelParam>,
    /// 批次终态钩子，默认走 `modes::on_batch_complete`
    completion_hook: CompletionHook,
}

#[derive(Debug, Clone, Default)]
pub struct AutoChatState {
    inner: Arc<Mutex<Inner>>,
    /// Bumped on every start/resume/pause/stop. Driver threads capture the value
    /// at spawn; a mismatch means "your run was superseded — stop". Race-free
    /// cancellation without a per-thread flag (avoids resume respawning duplicates).
    generation: Arc<AtomicU64>,
}

/// How fast a batch is handed to Cursor. The bottleneck is Cursor's renderer main
/// thread: every `composer.create` lands there, so firing N of them at once makes the
/// tail of the batch arrive late (or not at all, once Max Tab Count kicks in).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchPacing {
    /// Gap between consecutive tasks.
    pub launch_delay_ms: u64,
    /// 派发真任务之前，先用一个**不提交的空会话**把渲染链路撑起来并保持这么久。0 = 关闭。
    ///
    /// 草稿不产生模型调用，所以这段等待是白送的；见 `orchestrator::warm_path`。
    pub warmup_ms: u64,
    /// Fire everything at once, ignoring both delays. The pre-pacing behaviour.
    pub burst: bool,
}

impl Default for BatchPacing {
    fn default() -> Self {
        // 800 ms mirrors the value the multi-session extension settled on. Warmup stays
        // off until the dispatch/mount timings say it earns its ten seconds.
        Self {
            launch_delay_ms: 800,
            warmup_ms: 0,
            burst: false,
        }
    }
}

pub struct StartArgs {
    pub count: u32,
    pub selected_client_ids: Vec<String>,
    pub command_template: Option<String>,
    pub text: Option<String>,
    pub with_retry: bool,
    pub pacing: BatchPacing,
    /// 玩法模式 id（`modes::registry`）。缺省时按 `with_retry` 落到两个内置模式之一。
    pub mode_id: Option<String>,
    pub retry_cfg: RetryCfg,
    /// false = 只建会话、不提交提示词。会话建出来停在草稿态，等人自己按发送。
    pub submit: bool,
    /// 会话类型 `agent` / `chat`，经 [`normalize_session_mode`] 归一化后写入。
    pub session_mode: String,
    /// 会话名称模板。为空则沿用「从提示词里抽 `ZhiMoAll-N`」的老做法。
    pub title_template: Option<String>,
    /// 正式会话用哪个模型。空 = 不指定，沿用 Cursor 模型选择器上当前的那一个。
    pub model: String,
    /// 开不开 Max。`model` 为空时只翻这一位，模型仍是 Cursor 当前那个（hook 负责带上）。
    ///
    /// 预热草稿没有自己的 Max 旋钮：它跟随正式，理由与「预热该热同一条链路」是同一条。
    pub max_mode: bool,
    /// 模型自己那几个旋钮（effort / fast / reasoning …），空 = 走该模型的默认档。
    ///
    /// 与 Max 同理没有自己的预热旋钮：预热要撑的就是待会真要走的那条链路。
    pub model_params: Vec<ModelParam>,
    /// 预热草稿用哪个模型。`None` = 跟随正式会话。
    ///
    /// 分成两个旋钮不是为了省钱——草稿不提交，一次模型调用都不产生，选谁都是零。
    /// 分开是为了「热的是待会真要走的那条链路」这件事可以被单独按住：
    /// 想让预热与正式一致就别动它，想拿别的模型撑渲染就填。
    pub warmup_model: Option<String>,
}

impl Default for StartArgs {
    fn default() -> Self {
        Self {
            count: 1,
            selected_client_ids: Vec::new(),
            command_template: None,
            text: None,
            with_retry: false,
            pacing: BatchPacing::default(),
            mode_id: None,
            retry_cfg: RetryCfg::default(),
            submit: true,
            session_mode: SESSION_MODE_AGENT.to_string(),
            title_template: None,
            model: String::new(),
            max_mode: false,
            model_params: Vec::new(),
            warmup_model: None,
        }
    }
}

impl AutoChatState {
    pub fn set_server_port(&self, port: u16) {
        self.inner.lock().unwrap().server_port = Some(port);
    }

    // ---- driver run lifecycle (generation-based cancellation) -----------

    /// Invalidate all in-flight driver threads and open a new run generation.
    pub fn bump_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn pacing(&self) -> BatchPacing {
        self.inner.lock().unwrap().pacing
    }

    /// 本批次生效的重试参数。没起过批次就是 default，与改造前的行为一致。
    pub fn retry_cfg(&self) -> RetryCfg {
        self.inner.lock().unwrap().retry_cfg
    }

    /// 本批次预热草稿要用的模型、Max 档与参数。模型空 = 不指定。
    pub fn warmup_model(&self) -> (String, bool, Vec<ModelParam>) {
        let inner = self.inner.lock().unwrap();
        (
            inner.warmup_model.clone(),
            inner.warmup_max_mode,
            inner.warmup_model_params.clone(),
        )
    }

    /// 替换批次终态钩子。
    ///
    /// 线上在 `main.rs` 的 setup 里挂批后链（退款 → 用量甄别）；测试注入自己的
    /// 实现来断言它在什么时候被调了几次。
    ///
    /// 这个方法原先是 `#[cfg(test)]`。放出来是因为退款的触发点从「派发后 N 秒」
    /// 挪到了「全部停靠后 N 秒」——见 `docs/plans/2026-08-04-usage-screening.md` §二，
    /// 那里写了它推翻的是退款链哪一条决策、以及为什么原决策当时是对的。
    pub fn set_completion_hook(&self, hook: CompletionHook) {
        self.inner.lock().unwrap().completion_hook = hook;
    }

    pub fn is_task_active(&self, task_id: &str) -> bool {
        self.inner
            .lock()
            .unwrap()
            .tasks
            .get(task_id)
            .map(TaskInfo::is_active)
            .unwrap_or(false)
    }

    /// Active (pending/in_progress) tasks as driver inputs.
    pub fn drive_tasks(&self) -> Vec<DriveTask> {
        let inner = self.inner.lock().unwrap();
        inner
            .task_order
            .iter()
            .filter_map(|id| inner.tasks.get(id))
            .filter(|t| t.is_active())
            .map(|t| DriveTask {
                id: t.id.clone(),
                client_id: t.client_id.clone(),
                title: t.title.clone(),
                text: t.text.clone(),
                reuse_composer_id: if t.reuse_existing_chat && !t.composer_id.is_empty() {
                    Some(t.composer_id.clone())
                } else {
                    None
                },
                linger_assistant_baseline: t.linger_assistant_baseline,
                background: t.origin != "sidebar",
                submit: t.submit,
                session_mode: t.session_mode.clone(),
                model: t.model.clone(),
                max_mode: t.max_mode,
                model_params: t.model_params.clone(),
            })
            .collect()
    }

    /// Record a driver's terminal outcome onto the task (composer id + status/error).
    /// Stamp the moment a task left the dispatcher. Together with `mark_mounted` this is
    /// what tells "the batch was handed over slowly" apart from "Cursor was slow to react".
    pub fn mark_dispatched(&self, task_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        let elapsed = elapsed_since_batch_start(&inner);
        if let Some(task) = inner.tasks.get_mut(task_id) {
            task.dispatched_at_ms = Some(elapsed);
        }
    }

    /// First sighting of the composer for this task. Later sightings are ignored.
    pub fn mark_mounted(&self, task_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        let elapsed = elapsed_since_batch_start(&inner);
        if let Some(task) = inner.tasks.get_mut(task_id) {
            if task.mounted_at_ms.is_none() {
                task.mounted_at_ms = Some(elapsed);
            }
        }
    }

    pub fn set_task_result(
        &self,
        task_id: &str,
        status: &str,
        composer_id: Option<&str>,
        error: Option<&str>,
    ) -> Value {
        let finished = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(task) = inner.tasks.get_mut(task_id) {
                task.status = status.to_string();
                if let Some(cid) = composer_id.filter(|c| !c.is_empty()) {
                    task.composer_id = cid.to_string();
                }
                if let Some(err) = error {
                    task.error = err.to_string();
                }
            }
            maybe_complete_batch(&mut inner)
        };
        fire_completion(finished);
        self.progress()
    }

    // ---- command layer (called by Tauri commands) ----------------------

    pub fn start_batch(&self, args: StartArgs) -> Value {
        self.bump_generation();
        let mut inner = self.inner.lock().unwrap();
        let batch_id = gen_id("batch");
        inner.batch_id = Some(batch_id.clone());
        inner.batch_status = Some(BATCH_RUNNING.into());
        inner.selected_client_ids = args.selected_client_ids.clone();
        inner.pacing = args.pacing;
        inner.retry_cfg = args.retry_cfg;
        // 预热没自己的旋钮时跟随正式：不指定预热模型的人要的是「和待会跑的那批一样」，
        // 而不是「随便拿个模型撑一下」。
        inner.warmup_model = args
            .warmup_model
            .clone()
            .unwrap_or_else(|| args.model.clone());
        inner.warmup_max_mode = args.max_mode;
        inner.warmup_model_params = args.model_params.clone();
        // 前端不给 modeId 时按 with_retry 落到内置两模式之一，终态钩子才有表可查。
        inner.mode_id = Some(match args.mode_id.clone() {
            Some(id) => id,
            None if args.with_retry => MODE_RETRY.to_string(),
            None => MODE_NORMAL.to_string(),
        });
        inner.batch_started_ms = Some(now_ms());
        inner.tasks.clear();
        inner.task_order.clear();
        inner.stop_sent.clear();

        let action = if args.with_retry {
            "send_with_retry"
        } else {
            "send"
        };
        let clients = if args.selected_client_ids.is_empty() {
            vec![String::new()]
        } else {
            args.selected_client_ids.clone()
        };
        let per_client = args.count.max(1);
        for client_id in &clients {
            for index in 0..per_client {
                let id = gen_id("task");
                let text = render_command(&args, index, per_client);
                let title = render_title(&args, &text, index, per_client);
                let task = TaskInfo {
                    id: id.clone(),
                    title,
                    text,
                    batch_id: batch_id.clone(),
                    client_id: client_id.clone(),
                    origin: "batch".into(),
                    action: action.into(),
                    status: TASK_PENDING.into(),
                    step: String::new(),
                    error: String::new(),
                    retry_count: 0,
                    composer_id: String::new(),
                    reuse_existing_chat: false,
                    linger_assistant_baseline: None,
                    dispatched_at_ms: None,
                    mounted_at_ms: None,
                    submit: args.submit,
                    session_mode: args.session_mode.clone(),
                    model: args.model.clone(),
                    max_mode: args.max_mode,
                    model_params: args.model_params.clone(),
                };
                inner.tasks.insert(id.clone(), task);
                inner.task_order.push(id);
            }
        }
        eprintln!(
            "[autochat] start batch={} tasks={} clients={:?}",
            batch_id,
            inner.task_order.len(),
            clients
        );
        progress_json(&inner)
    }

    pub fn start_sidebar_retry(
        &self,
        session_id: &str,
        target_client_id: &str,
        retry_text: &str,
    ) -> Value {
        let mut inner = self.inner.lock().unwrap();
        if inner.batch_id.is_none() {
            inner.batch_id = Some(gen_id("sidebar"));
            inner.batch_status = Some(BATCH_RUNNING.into());
        }
        let batch_id = inner.batch_id.clone().unwrap();
        let id = format!("sidebar:{session_id}");
        let task = TaskInfo {
            id: id.clone(),
            title: format!("Sidebar {session_id}"),
            text: retry_text.to_string(),
            batch_id,
            client_id: target_client_id.to_string(),
            origin: "sidebar".into(),
            action: "send_with_retry".into(),
            status: TASK_PENDING.into(),
            step: String::new(),
            error: String::new(),
            retry_count: 0,
            composer_id: String::new(),
            reuse_existing_chat: true,
            linger_assistant_baseline: None,
            dispatched_at_ms: None,
            mounted_at_ms: None,
            submit: true,
            session_mode: SESSION_MODE_AGENT.to_string(),
            // 侧栏重试复用的是已有会话，模型、Max 与参数由那个会话自己带着，这里不该覆盖。
            model: String::new(),
            max_mode: false,
            model_params: Vec::new(),
        };
        if !inner.tasks.contains_key(&id) {
            inner.task_order.push(id.clone());
        }
        inner.tasks.insert(id, task);
        progress_json(&inner)
    }

    pub fn stop_sidebar_retry(&self, session_id: &str) -> Value {
        let mut inner = self.inner.lock().unwrap();
        let id = format!("sidebar:{session_id}");
        if let Some(task) = inner.tasks.get_mut(&id) {
            task.status = TASK_DONE.into();
            task.step = "sidebar_stopped".into();
        }
        progress_json(&inner)
    }

    pub fn set_batch_status(&self, status: &str) -> Value {
        let mut inner = self.inner.lock().unwrap();
        if inner.batch_id.is_some() {
            if status == BATCH_STOPPED {
                inner.stop_sent.clear();
            }
            inner.batch_status = Some(status.to_string());
        }
        progress_json(&inner)
    }

    pub fn set_task_status(&self, task_id: &str, status: &str) -> Value {
        let (finished, progress) = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(task) = inner.tasks.get_mut(task_id) {
                task.status = status.to_string();
            }
            let finished = maybe_complete_batch(&mut inner);
            (finished, progress_json(&inner))
        };
        fire_completion(finished);
        progress
    }

    pub fn retry_task(&self, task_id: &str) -> Value {
        let mut inner = self.inner.lock().unwrap();
        if let Some(task) = inner.tasks.get_mut(task_id) {
            task.status = TASK_PENDING.into();
            task.error = String::new();
            task.retry_count += 1;
        }
        if inner.batch_status.as_deref() == Some(BATCH_DONE) {
            inner.batch_status = Some(BATCH_RUNNING.into());
        }
        progress_json(&inner)
    }

    pub fn delete_task(&self, task_id: &str) -> Value {
        let mut inner = self.inner.lock().unwrap();
        if inner.tasks.remove(task_id).is_some() {
            inner.task_order.retain(|id| id != task_id);
        }
        progress_json(&inner)
    }

    /// 切档之后立刻把新档位盖到每个在线窗口上。
    ///
    /// 盖**所有**窗口而不只是发起的那个：`cursor.general.disableHttp2` 是用户级设置，
    /// 一改就是整个 Cursor 的事，只改一个窗口的显示等于骗人。
    /// 不这么盖也行——下一拍心跳会带上新值——但那要等 2 秒，用户会以为没点动。
    pub fn set_network_type(&self, network_type: &str) -> Value {
        let mut inner = self.inner.lock().unwrap();
        for client in inner.clients.values_mut() {
            client.network_type = Some(network_type.to_string());
        }
        progress_json(&inner)
    }

    /// 面板网络栏那行「调试：…」的数据源，只管「有哪些窗口、各自什么时候还活着」。
    ///
    /// 档位本身由 `commands::auto_chat_network_debug` 补齐（`networkType` /
    /// `disableHttp2` / `disableHttp1Sse` / `profileId`）——那是 Cursor 的用户级设置，
    /// 不是窗口属性，注册表没有资格代答。
    ///
    /// **必须是数组**：面板拿到之后直接 `find(c => c.clientId === 选中窗口)`，
    /// 回对象的话，一旦用户选中某个窗口，那条 computed 就 `find is not a function`，
    /// 整个批量面板白屏。
    pub fn network_debug(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        let entries: Vec<Value> = online_clients(&inner)
            .into_iter()
            .map(|(id, c)| {
                json!({
                    "clientId": id,
                    "networkType": c.network_type,
                    "lastSeenMs": c.last_seen_ms,
                })
            })
            .collect();
        Value::Array(entries)
    }

    pub fn progress(&self) -> Value {
        let inner = self.inner.lock().unwrap();
        progress_json(&inner)
    }

    // ---- HTTP layer (called by server.rs) -------------------------------

    /// 一个 Cursor 窗口报了个到。
    ///
    /// 调用方是 `linger_bridge` 的心跳（见那边的 `heartbeat_client_payload`）；载荷形状
    /// 沿用 linger `POST /auto-chat/register` 那一套，因为**面板认的就是这套字段**。
    ///
    /// 每次只覆盖载荷里真的带了的键：心跳不报 `networkType` / `composerStatuses`，
    /// 无条件写就会把别处已经填好的值抹成空。
    pub fn register_client(&self, payload: &Value) {
        let client_id = payload
            .get("clientId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if client_id.is_empty() {
            return;
        }
        let now = now_ms();
        let mut inner = self.inner.lock().unwrap();
        {
            let entry = inner
                .clients
                .entry(client_id)
                .or_insert_with(|| ClientInfo::new(now));
            if payload.get("title").is_some() {
                entry.title = string_field(payload, "title");
            }
            if payload.get("location").is_some() {
                entry.location = string_field(payload, "location");
            }
            if let Some(paths) = payload.get("workspacePaths").and_then(Value::as_array) {
                entry.workspace_paths = paths
                    .iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect();
            }
            if let Some(network) = payload.get("networkType").and_then(Value::as_str) {
                entry.network_type = Some(network.to_string());
            }
            if let Some(focused) = payload.get("focused").and_then(Value::as_bool) {
                entry.focused = focused;
            }
            if let Some(statuses) = payload.get("composerStatuses") {
                entry.composer_statuses = statuses.clone();
            }
            if let Some(count) = payload.get("workspaceCount").and_then(Value::as_u64) {
                entry.workspace_count = count as usize;
            }
            entry.last_seen_ms = now;
        }
        prune_offline_clients(&mut inner, now);
    }

    /// 命令通道的连断。`linger_bridge` 在 SSE 建立/断开时调它。
    ///
    /// 连上就先把窗口登记下来——SSE 比第一拍心跳早两秒到，那两秒里窗口确实已经能收命令了，
    /// 只是还不知道它叫什么。
    pub fn set_client_sse(&self, client_id: &str, connected: bool) {
        if client_id.is_empty() {
            return;
        }
        let now = now_ms();
        let mut inner = self.inner.lock().unwrap();
        if connected {
            let entry = inner
                .clients
                .entry(client_id.to_string())
                .or_insert_with(|| ClientInfo::new(now));
            entry.sse_connected = true;
            entry.last_seen_ms = now;
        } else if let Some(entry) = inner.clients.get_mut(client_id) {
            entry.sse_connected = false;
        }
        prune_offline_clients(&mut inner, now);
    }

    /// 把某个窗口的心跳时间往回拨，用来在测试里制造「心跳停了」。
    #[cfg(test)]
    fn backdate_client(&self, client_id: &str, ms: i64) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(entry) = inner.clients.get_mut(client_id) {
            entry.first_seen_ms -= ms;
            entry.last_seen_ms -= ms;
        }
    }

    /// Command handed to the polling hook for `client_id`.
    pub fn next_command(&self, client_id: &str) -> Value {
        let mut inner = self.inner.lock().unwrap();

        if let Some(queue) = inner.oneshot.get_mut(client_id) {
            if let Some(cmd) = queue.pop_front() {
                return cmd;
            }
        }

        let status = inner
            .batch_status
            .clone()
            .unwrap_or_else(|| BATCH_IDLE.into());
        match status.as_str() {
            BATCH_STOPPED => {
                if !inner.stop_sent.iter().any(|c| c == client_id) {
                    inner.stop_sent.push(client_id.to_string());
                    json!({ "action": "stop" })
                } else {
                    json!({})
                }
            }
            BATCH_PAUSED => json!({ "action": "wait" }),
            BATCH_RUNNING => {
                let items: Vec<Value> = inner
                    .task_order
                    .iter()
                    .filter_map(|id| inner.tasks.get(id))
                    .filter(|t| {
                        t.is_active() && (t.client_id == client_id || t.client_id.is_empty())
                    })
                    .map(TaskInfo::to_command_item)
                    .collect();
                if items.is_empty() {
                    json!({})
                } else {
                    json!({ "action": "batch", "tasks": items })
                }
            }
            _ => json!({}),
        }
    }

    /// Apply a `/auto-chat/status` report from the hook.
    pub fn apply_status(&self, payload: &Value) {
        let task_id = payload.get("id").and_then(Value::as_str).unwrap_or("");
        if task_id.is_empty() {
            return;
        }
        let finished = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(task) = inner.tasks.get_mut(task_id) {
                let hook_status = payload.get("status").and_then(Value::as_str).unwrap_or("");
                task.status = map_hook_status(hook_status);
                task.step = string_field(payload, "step");
                task.error = string_field(payload, "error");
                if let Some(rc) = payload.get("retryCount").and_then(Value::as_i64) {
                    task.retry_count = rc;
                }
                let composer = string_field(payload, "composerId");
                if !composer.is_empty() {
                    task.composer_id = composer;
                }
            }
            maybe_complete_batch(&mut inner)
        };
        fire_completion(finished);
    }

    pub fn task_control(&self, _client_id: &str, task_id: &str) -> Value {
        let inner = self.inner.lock().unwrap();
        let stopped_batch = inner.batch_status.as_deref() == Some(BATCH_STOPPED);
        let task_gone = !inner.tasks.contains_key(task_id);
        let task_paused = inner
            .tasks
            .get(task_id)
            .map(|t| t.status == TASK_PAUSED)
            .unwrap_or(false);
        if stopped_batch || task_gone || task_paused {
            json!({ "action": "stop" })
        } else {
            Value::Null
        }
    }
}

/// 批量预览：用与真实发起**完全同一套**渲染算出要发的前几条。
///
/// 走同一条 `render_command` / `render_title`，预览与实发就不会各说各话——
/// `ZhiMoAll-N` 那套兜底改一次，两边同时跟着变。
///
/// 条数超过 `limit` 时给「头 limit-1 条 + 最后一条」，因为看首尾就够确认编号对不对。
pub fn preview_batch(args: &StartArgs, limit: u32) -> Value {
    let total = args.count.max(1);
    let limit = limit.max(1);
    let indices: Vec<u32> = if total <= limit {
        (0..total).collect()
    } else {
        (0..limit - 1).chain(std::iter::once(total - 1)).collect()
    };
    let items: Vec<Value> = indices
        .into_iter()
        .map(|index| {
            let text = render_command(args, index, total);
            let title = render_title(args, &text, index, total);
            json!({ "index": index + 1, "title": title, "text": text })
        })
        .collect();
    json!({
        "total": total,
        "truncated": total > limit,
        "items": items,
    })
}

/// Marker used by the batch launcher to number sessions when the template carries
/// no explicit placeholder. Matched case-insensitively.
const SESSION_MARKER: &str = "zhimoall-";
/// Preferred context for the marker: a prompt saying "标题设为 ZhiMoAll-3" should have
/// *that* occurrence renumbered rather than some incidental mention further down.
const SESSION_MARKER_TITLE_PREFIX: &str = "标题设为";

/// Locate the marker to renumber: `(start, digits_start, digits_end)` byte offsets.
/// Prefers an occurrence introduced by [`SESSION_MARKER_TITLE_PREFIX`], else the first one.
fn find_session_marker(text: &str) -> Option<(usize, usize, usize)> {
    // ASCII-only lowering keeps byte offsets aligned with the original string.
    let hay = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut first = None;
    let mut from = 0;
    while let Some(offset) = hay[from..].find(SESSION_MARKER) {
        let start = from + offset;
        let digits_start = start + SESSION_MARKER.len();
        let digits_end = digits_start
            + bytes[digits_start..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
        from = digits_start;
        if digits_end == digits_start {
            continue;
        }
        let head = text[..start].trim_end_matches([' ', '\t']);
        if head.ends_with(SESSION_MARKER_TITLE_PREFIX) {
            return Some((start, digits_start, digits_end));
        }
        first.get_or_insert((start, digits_start, digits_end));
    }
    first
}

/// Replace the digits after the marker with `number`. `None` when the text has no marker.
fn renumber_session_marker(text: &str, number: u32) -> Option<String> {
    let (_, digits_start, digits_end) = find_session_marker(text)?;
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..digits_start]);
    out.push_str(&number.to_string());
    out.push_str(&text[digits_end..]);
    Some(out)
}

/// The marker verbatim (original casing), e.g. `ZhiMoAll-3` — used as the composer name
/// so the tab title matches the number the prompt asked for.
fn session_marker_label(text: &str) -> Option<String> {
    let (start, _, digits_end) = find_session_marker(text)?;
    Some(text[start..digits_end].to_string())
}

/// `index` is 0-based within one client; `total` is the per-client session count, so
/// `${index}` and `${total}` stay in the same unit even when several clients are selected.
/// 编号占位符替换。`${index}` 必须先于 `{index}`，否则后一轮会吃掉花括号只剩一个 `$`。
/// 返回 `(渲染结果, 模板里是否出现过显式占位符)`。
fn substitute_placeholders(template: &str, index: u32, total: u32) -> (String, bool) {
    let number = (index + 1).to_string();
    let numbered =
        template.contains("${index}") || template.contains("{index}") || template.contains("{n}");
    let rendered = template
        .replace("${index}", &number)
        .replace("${total}", &total.to_string())
        .replace("{index}", &number)
        .replace("{n}", &number);
    (rendered, numbered)
}

fn render_command(args: &StartArgs, index: u32, total: u32) -> String {
    let template = args
        .command_template
        .clone()
        .or_else(|| args.text.clone())
        .unwrap_or_default();
    let (rendered, numbered) = substitute_placeholders(&template, index, total);
    if numbered {
        return rendered;
    }
    renumber_session_marker(&rendered, index + 1).unwrap_or(rendered)
}

/// 会话名称。给了 `title_template` 就按它渲染（与提示词同一套占位符）；
/// 没给才退回原来的做法——从渲染后的提示词里抽 `ZhiMoAll-N`，抽不到用 `AutoChat #N`。
///
/// 分成两条是因为这两件事本来就可以无关：用户可能想要一个和提示词内容毫无关系的会话名。
fn render_title(args: &StartArgs, rendered_text: &str, index: u32, total: u32) -> String {
    if let Some(template) = args.title_template.as_deref() {
        if !template.trim().is_empty() {
            let (rendered, numbered) = substitute_placeholders(template, index, total);
            let named = if numbered {
                rendered
            } else {
                renumber_session_marker(&rendered, index + 1).unwrap_or(rendered)
            };
            if !named.trim().is_empty() {
                return named;
            }
        }
    }
    session_marker_label(rendered_text).unwrap_or_else(|| format!("AutoChat #{}", index + 1))
}

fn map_hook_status(hook_status: &str) -> String {
    match hook_status {
        "done" => TASK_DONE.into(),
        "failed" => TASK_FAILED.into(),
        "paused" => TASK_PAUSED.into(),
        "pending" => TASK_PENDING.into(),
        // "working" and any other transient state
        _ => TASK_IN_PROGRESS.into(),
    }
}

fn elapsed_since_batch_start(inner: &Inner) -> i64 {
    inner
        .batch_started_ms
        .map(|start| now_ms().saturating_sub(start))
        .unwrap_or(0)
}

/// Per-task dispatch and mount timings for the current batch, one line each.
/// Unlike the extension's poll-based tracer there is nothing to wait for here — every
/// driver reports its own sighting — so tasks that never mounted simply read "未观测到".
fn mount_report(inner: &Inner) -> String {
    let mut out = String::from("[autochat] 本批派发/挂载计时（相对批次起点）：");
    for (i, task) in inner
        .task_order
        .iter()
        .filter_map(|id| inner.tasks.get(id))
        .enumerate()
    {
        let dispatch = match task.dispatched_at_ms {
            Some(ms) => format!("+{ms}ms"),
            None => "未派发".to_string(),
        };
        let mount = match task.mounted_at_ms {
            Some(ms) => format!("+{ms}ms"),
            None => "未观测到".to_string(),
        };
        out.push_str(&format!(
            "\n  #{} {} · 派发 {} · 挂载 {}",
            i + 1,
            task.title,
            dispatch,
            mount
        ));
    }
    out
}

/// 批次刚刚转入 `done` 这一瞬间要做的事。钩子是可扩展的外部实现体，**不能在持锁时调用**，
/// 所以这里只把材料带出来，由调用方在锁外 [`fire_completion`]。
struct CompletedBatch {
    hook: CompletionHook,
    mode_id: String,
    summary: BatchSummary,
}

fn fire_completion(finished: Option<CompletedBatch>) {
    if let Some(done) = finished {
        done.hook.call(&done.mode_id, &done.summary);
    }
}

/// 全部任务进终态时把批次置 `done`。返回 `Some` 当且仅当**本次调用**完成了这个转换——
/// 批次已经是 `done` 时首个守卫就返回了，所以重复调用不会重复触发终态钩子。
#[must_use]
fn maybe_complete_batch(inner: &mut Inner) -> Option<CompletedBatch> {
    if inner.batch_status.as_deref() != Some(BATCH_RUNNING) {
        return None;
    }
    if inner.task_order.is_empty() {
        return None;
    }
    let all_terminal = inner
        .task_order
        .iter()
        .filter_map(|id| inner.tasks.get(id))
        .all(TaskInfo::is_terminal);
    if !all_terminal {
        return None;
    }
    inner.batch_status = Some(BATCH_DONE.into());
    eprintln!("{}", mount_report(inner));
    Some(CompletedBatch {
        hook: inner.completion_hook.clone(),
        mode_id: inner.mode_id.clone().unwrap_or_else(|| MODE_NORMAL.into()),
        summary: batch_summary(inner),
    })
}

fn batch_summary(inner: &Inner) -> BatchSummary {
    let tasks: Vec<&TaskInfo> = inner
        .task_order
        .iter()
        .filter_map(|id| inner.tasks.get(id))
        .collect();
    BatchSummary {
        batch_id: inner.batch_id.clone().unwrap_or_default(),
        total: tasks.len(),
        completed: tasks.iter().filter(|t| t.status == TASK_DONE).count(),
        failed: tasks.iter().filter(|t| t.status == TASK_FAILED).count(),
        tasks: tasks
            .iter()
            .map(|t| TaskSummary {
                id: t.id.clone(),
                title: t.title.clone(),
                status: t.status.clone(),
                composer_id: t.composer_id.clone(),
                client_id: t.client_id.clone(),
                submit: t.submit,
                dispatched_at_ms: t.dispatched_at_ms,
                mounted_at_ms: t.mounted_at_ms,
            })
            .collect(),
    }
}

/// 掉线且心跳也停了的窗口从注册表里删掉。
///
/// 不删的话注册表只增不减：clientId 是每个窗口一枚（hook 存在 sessionStorage 里），
/// 开关几轮 Cursor 就攒出一串早已关闭的窗口，而它们在面板上照样能被选中——
/// 选中即整批 `client not connected via SSE`。
fn prune_offline_clients(inner: &mut Inner, now_ms: i64) {
    inner.clients.retain(|_, client| client.online(now_ms));
}

/// 当前在线、且该列在面板上的目标（经典窗口 + glass 窗口的项目条目；glass 窗口本体不列，
/// 见 [`ClientInfo::listed`]），按「首次登记时间 → clientId」排定序。
///
/// 排序不是洁癖：`HashMap` 的迭代顺序每次都可能不同，而面板每 2 秒重画一次窗口列表，
/// 不排的话那排按钮会自己跳来跳去，用户点的和选中的对不上。
fn online_clients(inner: &Inner) -> Vec<(&String, &ClientInfo)> {
    let now = now_ms();
    let mut clients: Vec<(&String, &ClientInfo)> = inner
        .clients
        .iter()
        .filter(|(_, client)| client.listed(now))
        .collect();
    clients.sort_by(|(left_id, left), (right_id, right)| {
        left.first_seen_ms
            .cmp(&right.first_seen_ms)
            .then_with(|| left_id.cmp(right_id))
    });
    clients
}

fn progress_json(inner: &Inner) -> Value {
    let tasks: Vec<Value> = inner
        .task_order
        .iter()
        .filter_map(|id| inner.tasks.get(id))
        .map(TaskInfo::to_progress)
        .collect();
    let total = tasks.len();
    let completed = inner
        .task_order
        .iter()
        .filter_map(|id| inner.tasks.get(id))
        .filter(|t| t.status == TASK_DONE)
        .count();
    let failed = inner
        .task_order
        .iter()
        .filter_map(|id| inner.tasks.get(id))
        .filter(|t| t.status == TASK_FAILED)
        .count();
    let clients: Vec<Value> = online_clients(inner)
        .into_iter()
        .map(|(id, c)| c.to_panel_json(id))
        .collect();

    json!({
        "status": inner.batch_status.clone().unwrap_or_else(|| BATCH_IDLE.into()),
        "total": total,
        "completed": completed,
        "failed": failed,
        "tasks": tasks,
        "clients": clients,
        "selectedClientIds": inner.selected_client_ids,
        "batchId": inner.batch_id,
    })
}

fn string_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(state: &AutoChatState, count: u32, clients: &[&str], retry: bool) -> Value {
        state.start_batch(StartArgs {
            count,
            selected_client_ids: clients.iter().map(|s| s.to_string()).collect(),
            command_template: Some("go {index}".into()),
            text: None,
            with_retry: retry,
            ..Default::default()
        })
    }

    fn first_task_id(progress: &Value) -> String {
        progress["tasks"][0]["id"].as_str().unwrap().to_string()
    }

    #[test]
    fn batch_creates_tasks_per_client_and_renders_index() {
        let state = AutoChatState::default();
        let p = start(&state, 2, &["c1", "c2"], false);
        assert_eq!(p["status"], "running");
        assert_eq!(p["total"], 4);
        assert_eq!(p["tasks"][0]["text"], "go 1");
        assert_eq!(p["tasks"][1]["text"], "go 2");
        assert_eq!(p["tasks"][0]["origin"], "batch");
    }

    #[test]
    fn completion_hook_fires_exactly_once_when_the_batch_turns_done() {
        let state = AutoChatState::default();
        let calls: Arc<Mutex<Vec<(String, BatchSummary)>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = calls.clone();
        state.set_completion_hook(CompletionHook::new(
            move |mode_id: &str, summary: &BatchSummary| {
                sink.lock()
                    .unwrap()
                    .push((mode_id.to_string(), summary.clone()));
            },
        ));

        let progress = start(&state, 2, &[], true);
        let ids: Vec<String> = progress["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_string())
            .collect();

        state.set_task_result(&ids[0], TASK_DONE, Some("cmp-1"), None);
        assert!(
            calls.lock().unwrap().is_empty(),
            "还有任务没进终态，批次不该收尾"
        );

        state.set_task_result(&ids[1], TASK_FAILED, None, Some("boom"));
        assert_eq!(calls.lock().unwrap().len(), 1);

        // 批次已是 done，后续任何一条路径再走一遍都不该重复触发。
        state.set_task_status(&ids[0], TASK_DONE);
        state.apply_status(&json!({ "id": ids[1], "status": "failed" }));
        assert_eq!(calls.lock().unwrap().len(), 1);

        let (mode_id, summary) = calls.lock().unwrap()[0].clone();
        // 没给 modeId，按 with_retry 落到内置的 retry 模式。
        assert_eq!(mode_id, MODE_RETRY);
        assert_eq!(summary.total, 2);
        assert_eq!(summary.completed, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.tasks[0].composer_id, "cmp-1");
        assert_eq!(summary.tasks[1].status, TASK_FAILED);
        assert!(!summary.batch_id.is_empty());
    }

    #[test]
    fn preview_uses_the_same_render_as_a_real_batch_and_keeps_the_last_one() {
        let args = StartArgs {
            count: 5,
            command_template: Some("标题设为 ZhiMoAll-1，共 ${total} 条".into()),
            ..Default::default()
        };

        let all = preview_batch(&args, 5);
        assert_eq!(all["total"], 5);
        assert_eq!(all["truncated"], false);
        assert_eq!(all["items"].as_array().unwrap().len(), 5);
        // 编号兜底与标题抽取走的是实发那一套，所以预览里就能看出会话会叫什么。
        assert_eq!(all["items"][0]["title"], "ZhiMoAll-1");
        assert_eq!(all["items"][0]["text"], "标题设为 ZhiMoAll-1，共 5 条");
        assert_eq!(all["items"][4]["title"], "ZhiMoAll-5");

        // 超出上限时给「头几条 + 最后一条」：看首尾就够确认编号对不对。
        let clipped = preview_batch(&args, 3);
        assert_eq!(clipped["truncated"], true);
        let items = clipped["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["index"], 1);
        assert_eq!(items[1]["index"], 2);
        assert_eq!(items[2]["index"], 5);
        assert_eq!(items[2]["title"], "ZhiMoAll-5");
    }

    #[test]
    fn title_template_overrides_the_marker_extraction_and_falls_back_when_absent() {
        let with_template = StartArgs {
            count: 3,
            command_template: Some("随便写点什么，标题设为 ZhiMoAll-1".into()),
            title_template: Some("评审-${index}/${total}".into()),
            ..Default::default()
        };
        // 给了模板就按模板来，哪怕提示词里明明有 ZhiMoAll-N 可抽。
        let preview = preview_batch(&with_template, 3);
        assert_eq!(preview["items"][0]["title"], "评审-1/3");
        assert_eq!(preview["items"][2]["title"], "评审-3/3");
        // 提示词自己的编号兜底不受影响。
        assert_eq!(
            preview["items"][2]["text"],
            "随便写点什么，标题设为 ZhiMoAll-3"
        );

        // 不给模板：仍从提示词里抽 ZhiMoAll-N。
        let without = StartArgs {
            count: 2,
            command_template: Some("标题设为 ZhiMoAll-1".into()),
            ..Default::default()
        };
        assert_eq!(
            preview_batch(&without, 2)["items"][1]["title"],
            "ZhiMoAll-2"
        );

        // 全空白的模板等于没给，不能让会话叫一个空名字。
        let blank = StartArgs {
            count: 1,
            command_template: Some("没有标记".into()),
            title_template: Some("   ".into()),
            ..Default::default()
        };
        assert_eq!(preview_batch(&blank, 1)["items"][0]["title"], "AutoChat #1");
    }

    #[test]
    fn session_mode_only_accepts_chat_everything_else_stays_agent() {
        assert_eq!(normalize_session_mode(Some("chat")), SESSION_MODE_CHAT);
        assert_eq!(normalize_session_mode(Some("agent")), SESSION_MODE_AGENT);
        assert_eq!(normalize_session_mode(None), SESSION_MODE_AGENT);
        // 未知取值不该悄悄改变一整批会话的性质。
        assert_eq!(normalize_session_mode(Some("Chat")), SESSION_MODE_AGENT);
        assert_eq!(normalize_session_mode(Some("ask")), SESSION_MODE_AGENT);
        assert_eq!(normalize_session_mode(Some("plan")), SESSION_MODE_AGENT);

        let state = AutoChatState::default();
        state.start_batch(StartArgs {
            count: 2,
            command_template: Some("go".into()),
            session_mode: SESSION_MODE_CHAT.to_string(),
            ..Default::default()
        });
        assert!(state
            .drive_tasks()
            .iter()
            .all(|t| t.session_mode == SESSION_MODE_CHAT));
    }

    #[test]
    fn composer_mode_keeps_plan_and_chat_unknown_falls_back_to_agent() {
        assert_eq!(normalize_composer_mode(Some("chat")), SESSION_MODE_CHAT);
        assert_eq!(normalize_composer_mode(Some("plan")), SESSION_MODE_PLAN);
        assert_eq!(normalize_composer_mode(Some("agent")), SESSION_MODE_AGENT);
        assert_eq!(normalize_composer_mode(Some("ask")), SESSION_MODE_AGENT);
        assert_eq!(normalize_composer_mode(Some("debug")), SESSION_MODE_AGENT);
        assert_eq!(normalize_composer_mode(None), SESSION_MODE_AGENT);
    }

    #[test]
    fn warmup_model_follows_the_real_one_unless_it_is_given_its_own() {
        // 不给预热模型 = 跟随正式：预热要撑的就是待会真要走的那条链路。
        let state = AutoChatState::default();
        state.start_batch(StartArgs {
            count: 2,
            command_template: Some("go".into()),
            model: "claude-opus-5".into(),
            max_mode: true,
            model_params: vec![ModelParam {
                id: "effort".into(),
                value: "high".into(),
            }],
            ..Default::default()
        });
        assert!(state
            .drive_tasks()
            .iter()
            .all(|t| t.model == "claude-opus-5" && t.max_mode));
        assert!(state.drive_tasks().iter().all(|t| t.model_params
            == vec![ModelParam {
                id: "effort".into(),
                value: "high".into()
            }]));
        // Max 与模型参数都没有自己的预热旋钮：预热跟随正式，理由与模型同一条。
        assert_eq!(
            state.warmup_model(),
            (
                "claude-opus-5".to_string(),
                true,
                vec![ModelParam {
                    id: "effort".into(),
                    value: "high".into()
                }]
            )
        );

        // 给了就按给的来，正式那一批不受影响。
        let state = AutoChatState::default();
        state.start_batch(StartArgs {
            count: 1,
            command_template: Some("go".into()),
            model: "claude-opus-5".into(),
            warmup_model: Some("composer-2.5".into()),
            ..Default::default()
        });
        assert_eq!(state.drive_tasks()[0].model, "claude-opus-5");
        assert_eq!(
            state.warmup_model(),
            ("composer-2.5".to_string(), false, vec![])
        );

        // 两个都不给：一路空串，也就是「沿用 Cursor 当前模型」，老调用点行为不变。
        let state = AutoChatState::default();
        start(&state, 1, &[], false);
        assert_eq!(state.drive_tasks()[0].model, "");
        assert!(!state.drive_tasks()[0].max_mode);
        assert!(state.drive_tasks()[0].model_params.is_empty());
        assert_eq!(state.warmup_model(), (String::new(), false, vec![]));
    }

    #[test]
    fn create_only_batches_carry_the_flag_into_drive_tasks() {
        let state = AutoChatState::default();
        state.start_batch(StartArgs {
            count: 2,
            command_template: Some("go {index}".into()),
            submit: false,
            ..Default::default()
        });
        assert!(state.drive_tasks().iter().all(|t| !t.submit));

        // 缺省仍是「建完就发」，老调用点行为不变。
        let state = AutoChatState::default();
        start(&state, 2, &[], false);
        assert!(state.drive_tasks().iter().all(|t| t.submit));
    }

    fn render(template: &str, index: u32, total: u32) -> String {
        render_command(
            &StartArgs {
                count: total,
                command_template: Some(template.into()),
                ..Default::default()
            },
            index,
            total,
        )
    }

    /// 不给 `title_template` 的老路径：走标记抽取，`total` 在这条分支上用不到。
    fn titled(rendered_text: &str, index: u32) -> String {
        render_title(&StartArgs::default(), rendered_text, index, 1)
    }

    #[test]
    fn dispatch_and_mount_timings_land_in_progress() {
        let state = AutoChatState::default();
        let p = start(&state, 2, &["c1"], false);
        let (a, b) = (
            first_task_id(&p),
            p["tasks"][1]["id"].as_str().unwrap().to_string(),
        );

        state.mark_dispatched(&a);
        state.mark_mounted(&a);
        state.mark_dispatched(&b);

        let p = state.progress();
        assert!(p["tasks"][0]["dispatchedAtMs"].is_i64());
        assert!(p["tasks"][0]["mountedAtMs"].is_i64());
        // Dispatched but never seen: the mount slot stays empty rather than guessing.
        assert!(p["tasks"][1]["dispatchedAtMs"].is_i64());
        assert!(p["tasks"][1]["mountedAtMs"].is_null());
    }

    #[test]
    fn first_sighting_wins_for_mount_timing() {
        let state = AutoChatState::default();
        let p = start(&state, 1, &["c1"], false);
        let id = first_task_id(&p);
        state.mark_mounted(&id);
        let first = state.progress()["tasks"][0]["mountedAtMs"].clone();
        std::thread::sleep(std::time::Duration::from_millis(5));
        state.mark_mounted(&id);
        assert_eq!(state.progress()["tasks"][0]["mountedAtMs"], first);
    }

    #[test]
    fn renders_dollar_index_and_total() {
        assert_eq!(
            render("第 ${index} 个，共 ${total} 个", 2, 5),
            "第 3 个，共 5 个"
        );
    }

    #[test]
    fn renders_legacy_index_and_n_placeholders() {
        assert_eq!(render("go {index}", 0, 3), "go 1");
        assert_eq!(render("go {n}", 1, 3), "go 2");
    }

    #[test]
    fn session_marker_is_renumbered_when_template_has_no_placeholder() {
        assert_eq!(
            render("使用cursor-exten会话标题设为ZhiMoAll-1", 3, 4),
            "使用cursor-exten会话标题设为ZhiMoAll-4"
        );
    }

    #[test]
    fn session_marker_prefers_the_title_occurrence() {
        // The incidental mention comes first; the "标题设为" one is what gets renumbered.
        assert_eq!(
            render("参考 ZhiMoAll-9 的做法，标题设为 ZhiMoAll-1", 1, 4),
            "参考 ZhiMoAll-9 的做法，标题设为 ZhiMoAll-2"
        );
    }

    #[test]
    fn explicit_placeholder_disables_the_marker_fallback() {
        // Author already said where the number goes; don't also rewrite the marker.
        assert_eq!(
            render("第 {index} 个 · ZhiMoAll-1", 2, 4),
            "第 3 个 · ZhiMoAll-1"
        );
    }

    #[test]
    fn title_uses_the_marker_then_falls_back() {
        assert_eq!(titled("标题设为 ZhiMoAll-4", 3), "ZhiMoAll-4");
        assert_eq!(titled("没有标记的提示词", 3), "AutoChat #4");
        // A bare marker with no digits is not a label.
        assert_eq!(titled("ZhiMoAll-", 0), "AutoChat #1");
    }

    #[test]
    fn cmd_returns_batch_then_idle_when_done() {
        let state = AutoChatState::default();
        let p = start(&state, 1, &["c1"], true);
        let cmd = state.next_command("c1");
        assert_eq!(cmd["action"], "batch");
        assert_eq!(cmd["tasks"][0]["action"], "send_with_retry");

        let task_id = first_task_id(&p);
        state.apply_status(&json!({ "id": task_id, "status": "done", "step": "retry_success" }));

        let cmd2 = state.next_command("c1");
        assert!(cmd2.get("action").is_none(), "expected idle, got {cmd2}");
        assert_eq!(state.progress()["status"], "done");
        assert_eq!(state.progress()["completed"], 1);
    }

    #[test]
    fn pause_resume_stop_transitions() {
        let state = AutoChatState::default();
        start(&state, 1, &["c1"], false);
        state.set_batch_status("paused");
        assert_eq!(state.next_command("c1")["action"], "wait");
        state.set_batch_status("running");
        assert_eq!(state.next_command("c1")["action"], "batch");

        state.set_batch_status("stopped");
        assert_eq!(state.next_command("c1")["action"], "stop");
        // stop delivered once, then idle
        assert!(state.next_command("c1").get("action").is_none());
    }

    #[test]
    fn status_maps_working_to_in_progress_and_tracks_composer() {
        let state = AutoChatState::default();
        let p = start(&state, 1, &["c1"], true);
        let task_id = first_task_id(&p);
        state.apply_status(&json!({
            "id": task_id,
            "status": "working",
            "step": "retry_waiting",
            "composerId": "cmp-1",
            "retryCount": 3
        }));
        let prog = state.progress();
        assert_eq!(prog["tasks"][0]["status"], "in_progress");
        assert_eq!(prog["tasks"][0]["composerId"], "cmp-1");
        assert_eq!(prog["tasks"][0]["retryCount"], 3);
        assert_eq!(prog["status"], "running");
    }

    #[test]
    fn task_control_signals_stop_when_batch_stopped_or_task_gone() {
        let state = AutoChatState::default();
        let p = start(&state, 1, &["c1"], false);
        let task_id = first_task_id(&p);
        assert_eq!(state.task_control("c1", &task_id), Value::Null);
        assert_eq!(state.task_control("c1", "missing")["action"], "stop");
        state.set_batch_status("stopped");
        assert_eq!(state.task_control("c1", &task_id)["action"], "stop");
    }

    /// 档位是 Cursor 的用户级设置，一改就是整个 Cursor 的事，
    /// 所以每个在线窗口都要跟着显示新值，而不是只有发起切换的那个。
    #[test]
    fn switching_the_rung_restamps_every_online_window() {
        let state = AutoChatState::default();
        state.register_client(&json!({ "clientId": "c1", "networkType": "HTTP/2" }));
        state.register_client(&json!({ "clientId": "c2", "networkType": "HTTP/2" }));

        let progress = state.set_network_type("HTTP/1.1");
        assert_eq!(progress["clients"][0]["networkType"], "HTTP/1.1");
        assert_eq!(progress["clients"][1]["networkType"], "HTTP/1.1");
    }

    #[test]
    fn register_client_surfaces_in_progress_clients() {
        let state = AutoChatState::default();
        start(&state, 1, &["c1"], false);
        state.register_client(&json!({
            "clientId": "c1",
            "title": "win",
            "location": "vscode://",
            "workspacePaths": ["C:/proj"],
            "networkType": "HTTP/2",
            "focused": true,
            "composerStatuses": []
        }));
        let prog = state.progress();
        assert_eq!(prog["clients"][0]["clientId"], "c1");
        assert_eq!(prog["clients"][0]["networkType"], "HTTP/2");

        // 心跳只带一部分字段，别把别处填好的抹掉——它不报 networkType，
        // 无条件覆盖的话面板的网络栏会在两个值之间来回抖。
        state.register_client(&json!({ "clientId": "c1", "title": "win2", "focused": false }));
        let prog = state.progress();
        assert_eq!(prog["clients"][0]["title"], "win2");
        assert_eq!(prog["clients"][0]["networkType"], "HTTP/2");
        assert_eq!(prog["clients"][0]["workspacePaths"][0], "C:/proj");
    }

    /// 窗口关掉之后必须从面板上消失。留着的话它照样能被选中，
    /// 而选中一个已经没有 SSE 的窗口 = 整批任务开局即失败。
    #[test]
    fn a_window_that_stops_reporting_drops_off_the_panel() {
        let state = AutoChatState::default();
        state.register_client(&json!({ "clientId": "c1", "title": "win" }));
        assert_eq!(state.progress()["clients"].as_array().unwrap().len(), 1);

        state.backdate_client("c1", CLIENT_ONLINE_TTL_MS + 1);
        assert!(state.progress()["clients"].as_array().unwrap().is_empty());
        assert!(state.network_debug().as_array().unwrap().is_empty());
    }

    /// 最小化的窗口会被 Chromium 把心跳定时器降频到分钟级，但命令通道还连着、
    /// 命令也照收。只看心跳就会把这种窗口判死，用户眼睁睁看着它从列表里消失。
    #[test]
    fn the_command_channel_keeps_a_throttled_window_online() {
        let state = AutoChatState::default();
        state.set_client_sse("c1", true);
        state.register_client(&json!({ "clientId": "c1", "title": "win" }));
        state.backdate_client("c1", CLIENT_ONLINE_TTL_MS * 10);
        assert_eq!(state.progress()["clients"][0]["clientId"], "c1");

        // 通道断了、心跳也早停了，这才是真掉线。
        state.set_client_sse("c1", false);
        assert!(state.progress()["clients"].as_array().unwrap().is_empty());
    }

    /// SSE 比第一拍心跳早两秒到：那两秒里窗口已经能收命令了，就该出现在列表里。
    #[test]
    fn the_window_shows_up_before_its_first_heartbeat() {
        let state = AutoChatState::default();
        state.set_client_sse("c1", true);
        assert_eq!(state.progress()["clients"][0]["clientId"], "c1");
        assert_eq!(state.progress()["clients"][0]["title"], "");
    }

    /// glass（Cursor Agents）窗口在面板上由它的项目条目代表：窗口本体带 `workspaceCount`，
    /// 不列——它没有工作区，一排按钮里多一个「未识别工作区」只会让人点错；项目条目照常列出、
    /// 照常排序，被选中后就是派发目标。
    #[test]
    fn a_glass_window_is_listed_as_its_projects_not_itself() {
        let state = AutoChatState::default();
        // SSE 先到，窗口本体先以空条目登记（那一刻还不知道它是 glass）。
        state.set_client_sse("g1", true);
        assert_eq!(state.progress()["clients"][0]["clientId"], "g1");

        state.register_client(&json!({ "clientId": "g1", "title": "Cursor Agents", "focused": true, "workspaceCount": 2 }));
        state.register_client(&json!({
            "clientId": "g1::ws-a", "title": "linger", "focused": true,
            "location": "linger://window?folder=file%3A%2F%2F%2FC%3A%2Flinger",
            "workspacePaths": ["C:\\linger"], "workspaceCount": 0
        }));
        state.register_client(&json!({
            "clientId": "g1::ws-b", "title": "xianyu", "focused": false,
            "workspacePaths": ["C:\\xianyu"], "workspaceCount": 0
        }));

        let clients = state.progress()["clients"].clone();
        let ids: Vec<&str> = clients
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["clientId"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec!["g1::ws-a", "g1::ws-b"],
            "窗口本体不列，项目按登记顺序"
        );
        assert_eq!(clients[0]["title"], "linger");
        assert_eq!(clients[0]["workspacePaths"][0], "C:\\linger");
        assert_eq!(clients[0]["focused"], true);
        assert_eq!(clients[1]["focused"], false);
        assert_eq!(
            state.network_debug().as_array().unwrap().len(),
            2,
            "调试栏同样只看项目条目"
        );

        // 项目从侧栏移走：它的条目不再被心跳刷新，过了在线窗口就掉下去；窗口本体照旧隐藏。
        state.backdate_client("g1::ws-b", CLIENT_ONLINE_TTL_MS + 1);
        let ids: Vec<String> = state.progress()["clients"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["clientId"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, vec!["g1::ws-a".to_string()]);

        // 同一个 clientId 后来又报成经典窗口（workspaceCount 0）就重新列出来。
        state.register_client(
            &json!({ "clientId": "g1", "title": "hellome - Cursor", "workspaceCount": 0 }),
        );
        assert!(state.progress()["clients"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["clientId"] == "g1"));
    }

    /// 面板每 2 秒重画一次窗口列表，顺序必须稳定，否则那排按钮会自己跳。
    #[test]
    fn windows_keep_a_stable_order_across_refreshes() {
        let state = AutoChatState::default();
        for id in ["c-z", "c-a", "c-m"] {
            state.register_client(&json!({ "clientId": id }));
        }
        // 先来的排前面：把 c-m 的首见时间往前拨，它就该跑到最前。
        state.backdate_client("c-m", 5_000);
        let ids = |value: &Value| -> Vec<String> {
            value["clients"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["clientId"].as_str().unwrap().to_string())
                .collect()
        };
        let first = ids(&state.progress());
        assert_eq!(first[0], "c-m");
        assert_eq!(first, ids(&state.progress()));
    }

    /// 面板拿到网络调试数据后直接 `find(...)`：回对象的话，用户一选中窗口
    /// 那条 computed 就炸，整个批量面板白屏。
    #[test]
    fn network_debug_is_an_array_the_panel_can_search() {
        let state = AutoChatState::default();
        state.register_client(&json!({ "clientId": "c1" }));
        let debug = state.network_debug();
        let entries = debug.as_array().expect("面板要的是数组");
        assert_eq!(entries[0]["clientId"], "c1");
        // 还没读到档位就如实回 null，别编一个 networkType 出来。
        assert!(entries[0]["networkType"].is_null());

        state.register_client(&json!({ "clientId": "c1", "networkType": "HTTP/2" }));
        let debug = state.network_debug();
        assert_eq!(debug[0]["networkType"], "HTTP/2");
    }

    #[test]
    fn retry_task_reactivates_after_done() {
        let state = AutoChatState::default();
        let p = start(&state, 1, &["c1"], false);
        let task_id = first_task_id(&p);
        state.apply_status(&json!({ "id": task_id, "status": "failed", "error": "boom" }));
        assert_eq!(state.progress()["failed"], 1);
        state.retry_task(&task_id);
        let prog = state.progress();
        assert_eq!(prog["tasks"][0]["status"], "pending");
        assert_eq!(prog["tasks"][0]["retryCount"], 1);
        assert_eq!(prog["status"], "running");
    }
}
