use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use super::capabilities::*;
use super::prompt::*;
use super::repository::Repository;
use super::transcript::*;
use super::types::*;
use crate::autochat::LingerBridge;
use crate::store::Store;
use crate::wait::WaitState;

static APP: OnceLock<AppHandle> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryOutcome {
    Accepted,
    TargetBusyOrOffline(String),
    Unknown(String),
    Rejected(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileCheck {
    ConfirmedSent { detail: String, raw: Option<Value> },
    ConfirmedNotSent { detail: String, raw: Option<Value> },
    StillUnknown { detail: String, raw: Option<Value> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedTarget {
    pub session_id: String,
    pub title: String,
    pub engine: String,
    pub workspace: Option<String>,
}

/// 抽象投递与收尾后端，生产环境走 Tauri 状态，单测可注入假后端。
pub trait DeliveryBackend: Send + Sync {
    fn send_message(
        &self,
        store: &Store,
        wait: &WaitState,
        session_id: &str,
        text: &str,
        delivery_id: &str,
    ) -> DeliveryOutcome;

    fn reconcile_delivery(
        &self,
        store: &Store,
        wait: &WaitState,
        session_id: &str,
        delivery_id: &str,
        expected_text: &str,
    ) -> ReconcileCheck;

    fn close_source(
        &self,
        store: &Store,
        wait: &WaitState,
        record: &HandoffRecord,
    ) -> Result<()>;

    fn create_target_session(
        &self,
        _store: &Store,
        _wait: &WaitState,
        _spec: &TargetCreateSpec,
    ) -> Result<CreatedTarget> {
        Err("当前后端不支持自动创建目标会话".into())
    }

    fn emit_changed(&self, _handoff: &HandoffRecord) {}
}

pub struct LiveDeliveryBackend {
    app: AppHandle,
}

impl LiveDeliveryBackend {
    pub fn new(app: AppHandle) -> Self {
        Self { app }
    }
}

pub fn is_delivery_unknown_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("delivery_unknown")
        || lower.contains("deliveryunknown")
        || lower.contains("timeout")
        || lower.contains("timed out")
        || err.contains("结果未知")
        || err.contains("待核对")
        || err.contains("超时")
        || err.contains("已交付")
}

fn close_source_default(store: &Store, wait: &WaitState, record: &HandoffRecord) -> Result<()> {
    // 1. 沿用既有标题交接规则：目标继承源标题，源标题加「（已转移）」。
    let titles = store.read(|data| {
        let src = data
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == record.source_id)
            .map(|s| s.title.clone());
        let tgt = data
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == record.target_id)
            .map(|s| s.title.clone());
        (src, tgt)
    });
    if let (Some(src_title), Some(tgt_title)) = titles {
        let trimmed = src_title.trim();
        let mut base = trimmed;
        while let Some(stripped) = base.strip_suffix("（已转移）") {
            base = stripped;
        }
        if !base.is_empty() && base != record.source_id {
            if tgt_title != base {
                store.op_rename(&record.target_id, base.to_string())?;
            }
            let marked = format!("{base}（已转移）");
            if trimmed != marked {
                store.op_rename(&record.source_id, marked)?;
            }
        }
    }

    // 2. 记录转移标记，并停用源会话的旧固定自动回复，避免后续继续往源会话自动投递。
    let now = crate::store::now_ms();
    store.mutate_sessions(|sessions| {
        if let Some(src) = sessions
            .sessions
            .iter_mut()
            .find(|s| s.id == record.source_id)
        {
            src.extra
                .insert("handoffTransferredTo".into(), json!(record.target_id));
            src.extra
                .insert("handoffTransferredAt".into(), json!(now));
            src.extra
                .insert("handoffId".into(), json!(record.id));
        }
        if let Some(tgt) = sessions
            .sessions
            .iter_mut()
            .find(|s| s.id == record.target_id)
        {
            tgt.extra
                .insert("handoffReceivedFrom".into(), json!(record.source_id));
            tgt.extra
                .insert("handoffReceivedAt".into(), json!(now));
            tgt.extra
                .insert("handoffId".into(), json!(record.id));
            if record.target_created {
                tgt.extra
                    .insert("handoffCreatedByHandoff".into(), json!(true));
            }
        }
    })?;
    store.mutate_settings(|settings| {
        if let Some(busy_auto) = settings.extra.get_mut("busyAuto").and_then(Value::as_object_mut) {
            if let Some(sessions) = busy_auto.get_mut("sessions").and_then(Value::as_object_mut) {
                if let Some(entry) = sessions.get_mut(&record.source_id).and_then(Value::as_object_mut) {
                    entry.insert("enabled".into(), Value::Bool(false));
                }
            }
        }
    })?;
    // 3. 持久化成功后才清理源等待，不强杀正在运行的原生回合。
    if !wait.pending_request_ids(&record.source_id).is_empty() {
        wait.clear_session(&record.source_id, true);
    }
    crate::bridge::request_state_push();
    Ok(())
}

pub(super) fn check_delivery_receipt(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    delivery_id: &str,
) -> ReconcileCheck {
    let raw = crate::commands::read_reply_delivery_status(store, wait, session_id, delivery_id);
    if let Some(ref receipt) = raw {
        let flag = |key: &str| receipt.get(key).and_then(Value::as_bool) == Some(true);
        let status = receipt.get("status").and_then(Value::as_str).unwrap_or("");
        if !flag("deliveryUnknown") {
            if flag("deliveryRejected") || flag("deliveryCancelled") || flag("notSent")
                || receipt.get("delivered").and_then(Value::as_bool) == Some(false)
                || matches!(status, "not_sent" | "rejected" | "failed" | "cancelled")
            {
                return ReconcileCheck::ConfirmedNotSent {
                    detail: receipt.get("error").and_then(Value::as_str)
                        .unwrap_or("客户端回执确认该消息未发出").to_string(),
                    raw,
                };
            }
            if flag("accepted") || flag("delivered")
                || matches!(status, "accepted" | "delivered" | "sent" | "completed")
            {
                return ReconcileCheck::ConfirmedSent {
                    detail: "已通过客户端回执确认投递成功".into(),
                    raw,
                };
            }
        }
    }
    // Identical text can belong to an earlier transfer. Only a matching ID is evidence.
    let found = store.read(|data| {
        data.sessions.sessions.iter().find(|s| s.id == session_id).is_some_and(|session| {
            session.messages.iter().rev().any(|msg| {
                msg.role == "user" && ["deliveryId", "chatgptNativeDeliveryId"].iter()
                    .any(|key| msg.extra.get(*key).and_then(Value::as_str) == Some(delivery_id))
            })
        })
    });
    if found {
        return ReconcileCheck::ConfirmedSent {
            detail: "本地会话记录已确认包含本次交接消息".into(),
            raw,
        };
    }
    ReconcileCheck::StillUnknown {
        detail: raw.as_ref().and_then(|v| v.get("error")).and_then(Value::as_str)
            .unwrap_or("暂无法从客户端回执确认是否送达，请查看目标会话后手动确认").to_string(),
        raw,
    }
}

impl DeliveryBackend for LiveDeliveryBackend {
    fn send_message(
        &self,
        store: &Store,
        wait: &WaitState,
        session_id: &str,
        text: &str,
        delivery_id: &str,
    ) -> DeliveryOutcome {
        let bridge = self.app.state::<LingerBridge>();
        let session_row = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == session_id)
                .cloned()
        });
        let Some(session_row) = session_row else {
            return DeliveryOutcome::Rejected(format!("目标会话不存在：{session_id}"));
        };
        let caps = capabilities_for_session(&session_row);

        // Cursor MCP 会话离线且当前无等待时，挂在后端 WaitingTarget，等下次 waitRequest 自动投出。
        if caps.delivery == DeliveryTransport::McpWait {
            let has_wait = !wait.pending_request_ids(session_id).is_empty()
                && !wait.only_parked_waits(session_id);
            if !has_wait {
                let can_resume_composer =
                    crate::cursor_identity::looks_like_composer_id(session_id)
                        && !bridge.client_summaries().is_empty();
                if !can_resume_composer {
                    return DeliveryOutcome::TargetBusyOrOffline(
                        "目标 Cursor 会话当前无待回复等待，已挂起等待下次 wait_for_user_input 自动投递"
                            .into(),
                    );
                }
            }
        }

        // 若目标正在回复且没有可投递的等待，先挂起排队，等当前轮次结束。
        let has_wait = !wait.pending_request_ids(session_id).is_empty()
            && !wait.only_parked_waits(session_id);
        if !has_wait && wait.is_replying(session_id) {
            return DeliveryOutcome::TargetBusyOrOffline("目标会话正在回复中，等待本轮结束后投递".into());
        }

        match crate::commands::submit_desktop_reply(
            store,
            wait,
            &bridge,
            session_id,
            text.to_string(),
            Vec::new(),
            Some(delivery_id),
            None,
            None,
        ) {
            Ok(Value::Bool(true)) => DeliveryOutcome::Accepted,
            Ok(Value::Bool(false)) => DeliveryOutcome::TargetBusyOrOffline(
                "目标会话当前暂不可接收，已挂起等待就绪后自动投递".into(),
            ),
            Ok(v) if v.get("ok") == Some(&Value::Bool(true))
                || v.get("accepted") == Some(&Value::Bool(true)) =>
            {
                DeliveryOutcome::Accepted
            }
            Ok(v) if v.get("busy") == Some(&Value::Bool(true)) => {
                DeliveryOutcome::TargetBusyOrOffline("目标会话忙碌中，等待本轮结束后投递".into())
            }
            Ok(other) => DeliveryOutcome::Unknown(format!("投递回执不明确：{other}")),
            Err(err) => {
                if is_delivery_unknown_error(&err) {
                    DeliveryOutcome::Unknown(err)
                } else if caps.delivery == DeliveryTransport::McpWait
                    && (err.contains("打开") || err.contains("未连接") || err.contains("离线"))
                {
                    DeliveryOutcome::TargetBusyOrOffline(format!(
                        "目标暂未在线，已挂起等待下次 wait 自动投递（{err}）"
                    ))
                } else {
                    DeliveryOutcome::Rejected(err)
                }
            }
        }
    }

    fn reconcile_delivery(
        &self,
        store: &Store,
        wait: &WaitState,
        session_id: &str,
        delivery_id: &str,
        _expected_text: &str,
    ) -> ReconcileCheck {
        check_delivery_receipt(store, wait, session_id, delivery_id)
    }

    fn close_source(&self, store: &Store, wait: &WaitState, record: &HandoffRecord) -> Result<()> {
        close_source_default(store, wait, record)
    }

    fn create_target_session(
        &self,
        store: &Store,
        wait: &WaitState,
        spec: &TargetCreateSpec,
    ) -> Result<CreatedTarget> {
        let spec = spec.clone().normalized();
        let model = spec.model.as_deref().unwrap_or("");
        let effort = spec.effort.as_deref().unwrap_or("");

        let created_id: String = match spec.engine.as_str() {
            "chatgpt" => {
                let cwd = spec
                    .workspace
                    .as_deref()
                    .ok_or_else(|| "创建 ChatGPT 新会话缺少项目目录".to_string())?;
                let created = match crate::platforms::chatgpt_native::transport(spec.transport.as_deref())? {
                    "silent" => crate::platforms::chatgpt_native::create_session(
                        store,
                        cwd,
                        model,
                        effort,
                        spec.model_params.as_ref(),
                    )?,
                    _ => crate::platforms::chatgpt_desktop::create_session_with_options(
                        store,
                        cwd,
                        model,
                        effort,
                        spec.model_params.as_ref(),
                    )?,
                };
                created
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "ChatGPT 未返回新会话编号".to_string())?
                    .to_string()
            }
            "cursor" => {
                let cwd = spec
                    .workspace
                    .as_deref()
                    .ok_or_else(|| "创建 Cursor 新会话缺少项目目录".to_string())?;
                let bridge = self.app.state::<LingerBridge>();
                let created = crate::commands::create_cursor_draft_session(
                    store,
                    &bridge,
                    cwd,
                    spec.mode.as_deref(),
                    model,
                    spec.max_mode,
                    spec.model_params.as_ref(),
                    None,
                )?;
                created
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Cursor 未返回新会话编号".to_string())?
                    .to_string()
            }
            "antigravity" => {
                let cwd = spec
                    .workspace
                    .as_deref()
                    .ok_or_else(|| "创建 Antigravity 新会话缺少项目目录".to_string())?;
                let created = crate::platforms::antigravity_desktop::create_session(
                    store,
                    cwd,
                    spec.model.as_deref(),
                )?;
                created
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Antigravity 未返回新会话编号".to_string())?
                    .to_string()
            }
            "grok" => {
                let cwd = spec
                    .workspace
                    .as_deref()
                    .ok_or_else(|| "创建 Grok CLI 新会话缺少项目目录".to_string())?;
                let mut created = crate::commands::open_grok_cli_handoff_session(store, wait, cwd, model)?;
                crate::commands::apply_grok_create_prefs(
                    store,
                    &mut created,
                    spec.mode.as_deref(),
                    model,
                    effort,
                );
                created
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "Grok CLI 未返回新会话编号".to_string())?
                    .to_string()
            }
            "claude" | "kiro" | "kiro-ide" => {
                let cwd = spec
                    .workspace
                    .as_deref()
                    .ok_or_else(|| format!("创建 {} 新会话缺少项目目录", spec.engine))?;
                let acp_spec = crate::platforms::acp_cli::spec_for_engine(&spec.engine)
                    .ok_or_else(|| format!("不支持的 ACP 客户端：{}", spec.engine))?;
                let mut created = crate::commands::open_acp_session(
                    acp_spec,
                    store,
                    wait,
                    cwd,
                    spec.mode.as_deref(),
                    spec.model.as_deref(),
                    spec.effort.as_deref(),
                )?;
                let session_id = created
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("{} 未返回新会话编号", acp_spec.label))?
                    .to_string();
                if let Some(params) = spec
                    .model_params
                    .as_ref()
                    .filter(|v| v.as_array().is_some_and(|rows| !rows.is_empty()))
                {
                    if created.get("modelError").is_none() {
                        if let Err(err) =
                            crate::commands::apply_owned_session_params(store, &session_id, params)
                        {
                            created["modelError"] = json!(err);
                        }
                    }
                }
                session_id
            }
            "grok-bot" => {
                let agent_id = spec
                    .agent_id
                    .as_deref()
                    .ok_or_else(|| "请选择可用的 Grok Bot Agent".to_string())?;
                let cwd = spec.workspace.as_deref().unwrap_or("");
                if !cwd.is_empty() {
                    let _ = crate::commands::ensure_workspace_rule(cwd);
                }
                let linger_id = crate::platforms::grok_bot::bind_agent_session(
                    store,
                    cwd,
                    agent_id,
                    spec.agent_name.as_deref(),
                )?;
                let _ = crate::platforms::grok_bot::focus_agent(agent_id);
                crate::bridge::request_state_push();
                linger_id
            }
            other => return Err(format!("不支持自动新建目标客户端：{other}")),
        };

        let created_row = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == created_id)
                .cloned()
        });
        let (title, engine, workspace) = if let Some(row) = created_row {
            let eng = detect_engine(&row).to_string();
            let title = if row.title.trim().is_empty() {
                format!("{}（新会话）", engine_label(&eng, session_is_silent_chatgpt(&row)))
            } else {
                row.title.clone()
            };
            (title, eng, session_workspace(&row).or(spec.workspace))
        } else {
            let title = format!("{}（新会话）", engine_label(&spec.engine, spec.is_silent_chatgpt()));
            (title, spec.engine, spec.workspace)
        };
        crate::bridge::request_state_push();
        Ok(CreatedTarget {
            session_id: created_id,
            title,
            engine,
            workspace,
        })
    }

    fn emit_changed(&self, handoff: &HandoffRecord) {
        let payload = json!({
            "handoff": handoff,
            "sourceId": handoff.source_id,
            "targetId": handoff.target_id,
            "targetEngine": handoff.target_engine,
            "phase": handoff.phase,
        });
        let _ = self.app.emit("session-handoff:changed", &payload);
        crate::bridge::request_state_push();
    }
}

fn save_summary(path: &str, content: &str, placeholder: Option<&str>) -> Result<()> {
    use std::io::{ErrorKind, Write};
    let dest = Path::new(path);
    let parent = dest.parent().ok_or("摘要路径无效")?;
    let write = || -> std::io::Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(content.as_bytes())?;
        tmp.as_file().sync_all()?;
        match fs::symlink_metadata(dest) {
            Ok(meta) if meta.is_file() => {
                let existing = fs::read(dest)?;
                if existing == content.as_bytes() {
                    return Ok(());
                }
                if placeholder != Some(sha256_hex(&existing).as_str()) {
                    return Err(std::io::Error::new(ErrorKind::AlreadyExists, "文件已被更改，请移走同名文件后重试"));
                }
                tmp.persist(dest)?;
            }
            Ok(_) => return Err(std::io::Error::new(ErrorKind::AlreadyExists, "摘要路径不是普通文件")),
            Err(e) if e.kind() == ErrorKind::NotFound => { tmp.persist_noclobber(dest)?; }
            Err(e) => return Err(e),
        }
        Ok(())
    };
    write().map_err(|e| format!("无法保存摘要 {path}：{e}"))
}

struct TurnSignal {
    sequence: u64,
    session_id: String,
    body: Option<String>,
}

fn idle_retry_due(record: &HandoffRecord) -> bool {
    // A real wait/turn event bypasses this polling interval.
    !(0..5_000).contains(&crate::store::now_ms().saturating_sub(record.updated_at))
}

pub struct Runtime {
    repo: Mutex<Result<Repository>>,
    directory: PathBuf,
    wake_lock: Mutex<bool>,
    wake: Condvar,
    signals: Mutex<VecDeque<TurnSignal>>,
    next_signal: AtomicU64,
    dispatch_lock: Mutex<()>,
    backend: Mutex<Option<Arc<dyn DeliveryBackend>>>,
    summary_timeout_ms: Mutex<i64>,
}

impl Runtime {
    pub fn open(directory: &Path) -> Self {
        let mut next_signal = 1;
        let repo = Repository::open(&directory.join("session_handoff.db")).and_then(|mut repo| {
            // These phases are uncertain only when reopening persisted work.
            // A normal tick can see them while this process still owns the call.
            for mut record in repo.list_active()? {
                next_signal = next_signal.max(record.summary_min_signal);
                let revision = record.revision;
                let event = match record.phase {
                    HandoffPhase::Prepared | HandoffPhase::Exporting => {
                        if record.phase == HandoffPhase::Exporting
                            && record.mode == HandoffMode::ContextFileSummarize
                        {
                            record.error = Some("重启前可能已发送摘要请求，请核对源会话，不会自动重发".into());
                            record.status_message = record.error.clone().unwrap_or_default();
                            if record.summary_path.is_some() {
                                record.phase = HandoffPhase::SummaryNeedsConfirm;
                            } else {
                                record.phase = HandoffPhase::Failed;
                            }
                            "restart_summary_unknown"
                        } else {
                            record.phase = HandoffPhase::Failed;
                            record.error = Some("重启前未完成转移准备，请重新发起".into());
                            record.status_message = record.error.clone().unwrap_or_default();
                            "restart_prepare_interrupted"
                        }
                    }
                    // Confirmation and prompt construction are separate commits. Never
                    // replay a send or create a second client on an ambiguous restart.
                    HandoffPhase::SummaryReady if record.chunks.is_empty() => {
                        if record.summary_path.is_some() {
                            record.phase = HandoffPhase::SummaryNeedsConfirm;
                            record.status_message = "重启前摘要投递准备中断，请核对摘要后再次确认".into();
                        } else {
                            record.phase = HandoffPhase::Failed;
                            record.target_create_failed = record.target_id.is_empty();
                            record.status_message = "重启前创建准备中断，请重试".into();
                        }
                        "restart_summary_interrupted"
                    }
                    HandoffPhase::Delivering => {
                        record.phase = HandoffPhase::DeliveryUnknown;
                        record.status_message = "重启后发现未确认的投递，请先核对目标会话".into();
                        "restart_delivery_unknown"
                    }
                    HandoffPhase::CreatingTarget => {
                        record.phase = HandoffPhase::Failed;
                        record.target_create_failed = record.target_id.trim().is_empty();
                        record.error = Some("重启前正在创建目标会话，请核对目标客户端".into());
                        record.status_message = "重启后发现未完成的目标会话创建，请先核对".into();
                        "restart_creating_target"
                    }
                    _ => continue,
                };
                repo.update(revision, &mut record, Some(event), "")?;
            }
            Ok(repo)
        });
        Self {
            repo: Mutex::new(repo),
            directory: directory.to_owned(),
            wake_lock: Mutex::new(false),
            wake: Condvar::new(),
            signals: Mutex::new(VecDeque::new()),
            next_signal: AtomicU64::new(next_signal),
            dispatch_lock: Mutex::new(()),
            backend: Mutex::new(None),
            summary_timeout_ms: Mutex::new(SUMMARY_TIMEOUT_MS),
        }
    }

    pub fn push_signal(&self, session_id: String, body: Option<String>) {
        let sequence = self.next_signal.fetch_add(1, Ordering::SeqCst);
        self.enqueue_signal(TurnSignal { sequence, session_id, body });
        self.notify_worker();
    }

    fn enqueue_signal(&self, signal: TurnSignal) {
        let mut queue = self.signals.lock().unwrap_or_else(|e| e.into_inner());
        if queue.len() >= 256 {
            queue.pop_front();
        }
        queue.push_back(signal);
    }

    pub fn drain_signals_with(&self, store: &Store, wait: &WaitState) {
        let batch: Vec<_> = {
            let mut queue = self.signals.lock().unwrap_or_else(|e| e.into_inner());
            queue.drain(..).collect()
        };
        for signal in batch {
            self.process_turn_signal(store, wait, signal);
        }
    }

    pub fn set_backend(&self, backend: Arc<dyn DeliveryBackend>) {
        *self.backend.lock().unwrap_or_else(|e| e.into_inner()) = Some(backend);
    }

    #[cfg(test)]
    pub fn set_summary_timeout_ms(&self, timeout_ms: i64) {
        *self
            .summary_timeout_ms
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = timeout_ms;
    }

    fn summary_timeout(&self) -> i64 {
        *self
            .summary_timeout_ms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn backend(&self) -> Option<Arc<dyn DeliveryBackend>> {
        self.backend
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn notify_worker(&self) {
        let mut flag = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        *flag = true;
        self.wake.notify_all();
    }

    fn wait_tick(&self, timeout: Duration) {
        let mut flag = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !*flag {
            let (guard, _) = self
                .wake
                .wait_timeout(flag, timeout)
                .unwrap_or_else(|e| e.into_inner());
            flag = guard;
        }
        *flag = false;
    }

    pub(crate) fn with_repo<T>(&self, f: impl FnOnce(&mut Repository) -> Result<T>) -> Result<T> {
        let mut lock = self.repo.lock().map_err(|_| "handoff_repository_lock")?;
        match &mut *lock {
            Ok(repo) => f(repo),
            Err(err) => Err(err.clone()),
        }
    }

    pub fn active_sessions(&self) -> HashSet<String> {
        self.with_repo(|repo| repo.active_session_ids())
            .unwrap_or_default()
    }

    pub fn default_export_dir(&self) -> PathBuf {
        self.directory.join("handoff-exports")
    }

    fn resolve_export_dir(
        &self,
        store: &Store,
        explicit: Option<&str>,
        allow_fallback: bool,
    ) -> (Option<String>, bool) {
        if let Some(dir) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            return (Some(normalize_path_str(dir)), false);
        }
        let configured = store.read(|data| {
            data.settings
                .extra
                .get("transferContextExportDir")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(normalize_path_str)
        });
        if configured.is_some() {
            return (configured, false);
        }
        if allow_fallback {
            let fallback = normalize_path_str(&self.default_export_dir().to_string_lossy());
            return (Some(fallback), true);
        }
        (None, false)
    }

    pub fn preview_with(
        &self,
        store: &Store,
        wait: &WaitState,
        source_id: &str,
        target_id: Option<&str>,
        mode: Option<HandoffMode>,
        explicit_export_dir: Option<&str>,
        allow_fallback_dir: bool,
        fallback_workspace: Option<&str>,
        chatgpt_signed_out: bool,
        grok_bot_account: Option<&str>,
        check_default_mcp_peers: bool,
    ) -> Result<HandoffPreview> {
        let env = CreateEnvironment::default();
        self.preview_with_env(
            store,
            wait,
            source_id,
            target_id,
            None,
            None,
            mode,
            explicit_export_dir,
            allow_fallback_dir,
            fallback_workspace,
            chatgpt_signed_out,
            grok_bot_account,
            check_default_mcp_peers,
            &env,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn preview_with_env(
        &self,
        store: &Store,
        wait: &WaitState,
        source_id: &str,
        target_id: Option<&str>,
        requested_target_mode: Option<HandoffTargetMode>,
        requested_create_spec: Option<TargetCreateSpec>,
        mode: Option<HandoffMode>,
        explicit_export_dir: Option<&str>,
        allow_fallback_dir: bool,
        fallback_workspace: Option<&str>,
        chatgpt_signed_out: bool,
        grok_bot_account: Option<&str>,
        check_default_mcp_peers: bool,
        create_env: &CreateEnvironment,
    ) -> Result<HandoffPreview> {
        let sessions = store.read(|d| d.sessions.sessions.clone());
        let source = sessions
            .iter()
            .find(|s| s.id == source_id)
            .ok_or_else(|| format!("源会话不存在：{source_id}"))?;
        let active_sessions = self.active_sessions();
        let (export_dir, export_dir_is_fallback) =
            self.resolve_export_dir(store, explicit_export_dir, allow_fallback_dir);

        let ctx = AvailabilityContext {
            wait,
            active_handoff_sessions: &active_sessions,
            fallback_workspace,
            export_dir: export_dir.as_deref(),
            chatgpt_signed_out,
            grok_bot_account,
            check_default_mcp_peers,
        };

        let source_caps = capabilities_for_session(source);
        let source_ws = session_workspace(source);
        let source_blocker = check_session_blockers(&ctx, source, false);
        let has_native = has_native_transcript_hint(store, source);
        let modes = evaluate_source_modes(source, &source_caps, source_blocker.as_deref(), has_native);
        let source_blocker = source_blocker.or_else(|| {
            (!modes.iter().any(|item| item.available)).then(|| {
                modes.iter().find_map(|item| item.reason.clone())
                    .unwrap_or_else(|| "当前会话没有可转移的内容".into())
            })
        });
        let selected_mode = mode
            .filter(|m| modes.iter().any(|item| item.mode == *m && item.available))
            .unwrap_or_else(|| {
                modes
                    .iter()
                    .find(|m| m.available && m.recommended)
                    .or_else(|| modes.iter().find(|m| m.available))
                    .map(|m| m.mode)
                    .unwrap_or(HandoffMode::NativeArchive)
            });

        let groups = build_target_groups(&ctx, &sessions, source_id);
        let has_any_available_existing = groups
            .iter()
            .flat_map(|g| g.sessions.iter())
            .any(|s| s.available);

        let workspace_choices = collect_workspace_choices(
            &sessions,
            source_ws.as_deref(),
            fallback_workspace,
            grok_bot_account,
            create_env,
        );
        let default_workspace = source_ws
            .clone()
            .or_else(|| {
                fallback_workspace
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(normalize_path_str)
            })
            .or_else(|| workspace_choices.first().map(|w| w.path.clone()));

        let target_mode = requested_target_mode.unwrap_or_else(|| {
            if target_id.is_some_and(|id| !id.trim().is_empty()) {
                HandoffTargetMode::Existing
            } else if requested_create_spec.is_some() || !has_any_available_existing {
                HandoffTargetMode::CreateNew
            } else {
                HandoffTargetMode::Existing
            }
        });

        let selected_ws_for_eval = requested_create_spec
            .as_ref()
            .and_then(|s| s.workspace.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_path_str)
            .or_else(|| default_workspace.clone());

        let new_clients = evaluate_new_clients(
            &ctx,
            &sessions,
            create_env,
            selected_ws_for_eval.as_deref(),
        );

        let selected_target = if target_mode == HandoffTargetMode::Existing {
            target_id
                .filter(|id| !id.trim().is_empty())
                .and_then(|id| {
                    groups
                        .iter()
                        .flat_map(|g| g.sessions.iter())
                        .find(|t| t.id == id)
                        .cloned()
                })
        } else {
            None
        };

        let validated_create = if target_mode == HandoffTargetMode::CreateNew {
            let raw_spec = requested_create_spec.or_else(|| {
                let picked = new_clients
                    .iter()
                    .find(|c| c.available && c.id != source_caps.group_id)
                    .or_else(|| new_clients.iter().find(|c| c.available));
                picked.map(|c| TargetCreateSpec {
                    engine: c.default_engine.clone(),
                    workspace: default_workspace.clone(),
                    transport: c.default_transport.clone(),
                    agent_id: c
                        .agents
                        .iter()
                        .find(|a| !a.has_existing_session)
                        .map(|a| a.agent_id.clone()),
                    agent_name: c
                        .agents
                        .iter()
                        .find(|a| !a.has_existing_session)
                        .map(|a| a.name.clone()),
                    ..Default::default()
                })
            });
            raw_spec.map(|spec| {
                validate_create_spec(&ctx, &sessions, create_env, spec, default_workspace.as_deref())
            })
        } else {
            None
        };

        let mut preview_prompt = String::new();
        let mut summary_prompt_preview = None;
        let mut delivery_format = None;
        let mut delivery_badge = None;
        let mut inline_char_count = None;
        let mut inline_chunk_count = 0usize;
        let mut inline_recommend_summary = false;
        let mut rules_path = None;

        if source_blocker.is_none() && selected_mode == HandoffMode::ContextFileSummarize {
            summary_prompt_preview = Some(build_summary_prompt(
                &source_caps,
                source_caps.summary_via_file.then_some("（确认后替换为固定目录下 Linger-摘要-….md 的绝对路径）"),
            ));
        }

        let prompt_target: Option<(ClientCapabilities, DeliveryFormat, Option<String>)> =
            if let Some(ref target) = selected_target {
                Some((
                    target.capabilities.clone(),
                    target.delivery_format,
                    target.rules_path.clone(),
                ))
            } else if let Some(ref vc) = validated_create {
                let effective_rules = vc.rules.path.clone().or_else(|| {
                    (vc.spec.engine == "cursor")
                        .then(|| {
                            vc.spec
                                .workspace
                                .as_deref()
                                .map(|w| format!("{w}/.cursor/rules/linger.mdc"))
                        })
                        .flatten()
                });
                Some((vc.capabilities.clone(), vc.delivery_format, effective_rules))
            } else {
                None
            };

        if let Some((target_caps, target_delivery_format, target_rules_path)) =
            prompt_target.filter(|_| source_blocker.is_none())
        {
            delivery_format = Some(target_delivery_format);
            rules_path = target_rules_path.clone();

            // 预估内联正文大小（快速基于本地消息估算，不扫大库）
            let estimated_inline = if target_delivery_format == DeliveryFormat::Inline {
                if selected_mode == HandoffMode::ContextFileSummarize {
                    Some("（确认转移后将在此内联源会话生成的结构化摘要正文）".to_string())
                } else {
                    let local_entries = read_local_messages(source);
                    if local_entries.is_empty() {
                        Some("（确认转移后将在此内联整理后的上下文存档正文）".to_string())
                    } else {
                        let sample = format_markdown(source, &local_entries, "预览估算", false);
                        Some(sample.markdown)
                    }
                }
            } else {
                None
            };

            let placeholder_path = match selected_mode {
                HandoffMode::ContextFileSummarize => {
                    "（确认后替换为固定目录下 Linger-摘要-….md 的绝对路径）"
                }
                HandoffMode::NativeArchive => {
                    "（确认后替换为固定目录下 Linger-归档-….md 的绝对路径）"
                }
                HandoffMode::ContextFile => {
                    "（确认后替换为固定目录下 Linger-导出-….md 的绝对路径）"
                }
            };

            let built = build_target_prompts(TargetPromptInput {
                mode: selected_mode,
                source_label: &source_caps.label,
                source_title: &source.title,
                source_workspace: source_ws.as_deref(),
                target_caps: &target_caps,
                rules_path: target_rules_path.as_deref(),
                delivery_format: target_delivery_format,
                context_path: Some(placeholder_path),
                inline_content: estimated_inline.as_deref(),
            });

            inline_char_count = built.total_inline_chars;
            inline_chunk_count = built.chunks.len();
            inline_recommend_summary = built.recommend_summary;
            delivery_badge = Some(match target_delivery_format {
                DeliveryFormat::FileRef => "文件引用".into(),
                DeliveryFormat::Inline if built.chunks.len() > 1 => {
                    format!("已内联（约分 {} 段，建议改用「先摘要」）", built.chunks.len())
                }
                DeliveryFormat::Inline => "已内联".into(),
            });
            preview_prompt = built.chunks.into_iter().next().unwrap_or_default();
        }

        let (selected_create_spec, selected_create_available, selected_create_reason) =
            match validated_create {
                Some(vc) => (Some(vc.spec), vc.available, vc.unavailable_reason),
                None => (None, false, None),
            };

        Ok(HandoffPreview {
            source_id: source.id.clone(),
            source_title: if source.title.trim().is_empty() {
                source.id.clone()
            } else {
                source.title.clone()
            },
            source_engine: source_caps.engine.clone(),
            source_engine_label: source_caps.label.clone(),
            source_workspace: source_ws,
            source_available: source_blocker.is_none(),
            source_unavailable_reason: source_blocker,
            source_capabilities: source_caps,
            export_dir,
            export_dir_is_fallback,
            modes,
            groups,
            selected_target_id: selected_target.map(|t| t.id.clone()),
            target_mode,
            selected_create_spec,
            selected_create_available,
            selected_create_reason,
            new_clients,
            workspace_choices,
            default_workspace,
            selected_mode,
            delivery_format,
            delivery_badge,
            inline_char_count,
            inline_chunk_count,
            inline_recommend_summary,
            rules_path,
            preview_prompt,
            summary_prompt_preview,
        })
    }

    pub fn start_with(
        &self,
        store: &Store,
        wait: &WaitState,
        operation_id: &str,
        source_id: &str,
        target_id: &str,
        mode: HandoffMode,
        explicit_export_dir: Option<&str>,
        allow_fallback_dir: bool,
        fallback_workspace: Option<&str>,
        chatgpt_signed_out: bool,
        grok_bot_account: Option<&str>,
        check_default_mcp_peers: bool,
    ) -> Result<(HandoffRecord, bool)> {
        let env = CreateEnvironment::default();
        self.start_with_create(
            store,
            wait,
            operation_id,
            source_id,
            HandoffTargetMode::Existing,
            Some(target_id),
            None,
            mode,
            explicit_export_dir,
            allow_fallback_dir,
            fallback_workspace,
            chatgpt_signed_out,
            grok_bot_account,
            check_default_mcp_peers,
            &env,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_create(
        &self,
        store: &Store,
        wait: &WaitState,
        operation_id: &str,
        source_id: &str,
        target_mode: HandoffTargetMode,
        target_id: Option<&str>,
        target_create: Option<TargetCreateSpec>,
        mode: HandoffMode,
        explicit_export_dir: Option<&str>,
        allow_fallback_dir: bool,
        fallback_workspace: Option<&str>,
        chatgpt_signed_out: bool,
        grok_bot_account: Option<&str>,
        check_default_mcp_peers: bool,
        create_env: &CreateEnvironment,
    ) -> Result<(HandoffRecord, bool)> {
        let operation_id = operation_id.trim();
        if operation_id.is_empty() {
            return Err("缺少稳定的 operationId".into());
        }
        // 幂等回放直接返回已有记录，不重复校验/建会话/写文件/发消息。
        if let Some(existing) = self.with_repo(|repo| repo.get_by_operation(operation_id))? {
            if existing.operation_id != operation_id
                || existing.source_id != source_id || existing.mode != mode
                || existing.target_mode != target_mode
                || (target_mode == HandoffTargetMode::Existing
                    && target_id.map(str::trim) != Some(existing.target_id.as_str()))
            {
                return Err("handoff_operation_conflict".into());
            }
            return Ok((existing, false));
        }

        if source_id.trim().is_empty() {
            return Err("缺少源会话".into());
        }

        let sessions = store.read(|d| d.sessions.sessions.clone());
        let source = sessions
            .iter()
            .find(|s| s.id == source_id)
            .ok_or_else(|| format!("源会话不存在：{source_id}"))?;

        let active_sessions = self.active_sessions();
        let (export_dir, _) = self.resolve_export_dir(store, explicit_export_dir, allow_fallback_dir);

        let ctx = AvailabilityContext {
            wait,
            active_handoff_sessions: &active_sessions,
            fallback_workspace,
            export_dir: export_dir.as_deref(),
            chatgpt_signed_out,
            grok_bot_account,
            check_default_mcp_peers,
        };

        if let Some(reason) = check_session_blockers(&ctx, source, false) {
            return Err(format!("源会话不可转移：{reason}"));
        }

        let source_caps = capabilities_for_session(source);
        let source_ws = session_workspace(source);
        let has_native = has_native_transcript_hint(store, source);
        let modes = evaluate_source_modes(source, &source_caps, None, has_native);
        if let Some(m) = modes.iter().find(|m| m.mode == mode) {
            if !m.available {
                return Err(m
                    .reason
                    .clone()
                    .unwrap_or_else(|| "当前模式不可用".into()));
            }
        }

        let (
            resolved_target_id,
            resolved_target_title,
            resolved_target_engine,
            resolved_target_workspace,
            resolved_target_caps,
            resolved_delivery_format,
            resolved_rules_path,
            resolved_create_spec,
        ) = match target_mode {
            HandoffTargetMode::Existing => {
                let tid = target_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "缺少目标会话".to_string())?;
                if source_id == tid {
                    return Err("源会话和目标会话不能相同".into());
                }
                let target = sessions
                    .iter()
                    .find(|s| s.id == tid)
                    .ok_or_else(|| format!("目标会话不存在：{tid}"))?;
                let target_info = evaluate_target(&ctx, target);
                if !target_info.available {
                    return Err(format!(
                        "目标会话不可用：{}",
                        target_info
                            .unavailable_reason
                            .unwrap_or_else(|| "未知原因".into())
                    ));
                }
                (
                    target.id.clone(),
                    target_info.title,
                    target_info.engine,
                    target_info.workspace,
                    target_info.capabilities,
                    target_info.delivery_format,
                    target_info.rules_path,
                    None,
                )
            }
            HandoffTargetMode::CreateNew => {
                let spec = target_create.ok_or_else(|| "缺少自动新建目标会话的配置".to_string())?;
                let default_ws = source_ws.as_deref().or(fallback_workspace);
                let validated = validate_create_spec(&ctx, &sessions, create_env, spec, default_ws);
                if !validated.available {
                    return Err(format!(
                        "无法自动新建目标会话：{}",
                        validated
                            .unavailable_reason
                            .unwrap_or_else(|| "目标客户端当前不可用".into())
                    ));
                }
                (
                    String::new(),
                    validated.provisional_title,
                    validated.capabilities.engine.clone(),
                    validated.spec.workspace.clone(),
                    validated.capabilities,
                    validated.delivery_format,
                    validated.rules.path,
                    Some(validated.spec),
                )
            }
        };

        // 决策 3：始终写入固定导出目录（若桌面未设且未选，需要一个有效目录；手机端自动回退 app_data/handoff-exports）。
        let dir_str = export_dir.ok_or_else(|| {
            "请先选择或配置上下文导出目录后再开始转移".to_string()
        })?;
        let dir_path = PathBuf::from(&dir_str);

        let handoff_id = crate::store::gen_id("handoff");
        let now = crate::store::now_ms();
        let record = HandoffRecord {
            id: handoff_id.clone(),
            operation_id: operation_id.to_string(),
            revision: 1,
            source_id: source.id.clone(),
            source_title: if source.title.trim().is_empty() {
                source.id.clone()
            } else {
                source.title.clone()
            },
            source_engine: source_caps.engine.clone(),
            source_workspace: source_ws.clone(),
            target_id: resolved_target_id,
            target_title: resolved_target_title,
            target_engine: resolved_target_engine,
            target_workspace: resolved_target_workspace,
            target_mode,
            target_create: resolved_create_spec,
            target_created: false,
            target_create_failed: false,
            mode,
            phase: HandoffPhase::Prepared,
            delivery_format: resolved_delivery_format,
            delivery_id: format!("handoff:{handoff_id}"),
            chunk_retry: 0,
            waiting_since_revision: None,
            summary_min_signal: 0,
            summary_delivery_id: (mode == HandoffMode::ContextFileSummarize)
                .then(|| format!("handoff-summary:{handoff_id}")),
            export_dir: Some(dir_str.clone()),
            archive_path: None,
            archive_sha256: None,
            summary_path: None,
            summary_placeholder_sha256: None,
            pending_summary: None,
            summary_via_file: source_caps.summary_via_file,
            transcript_source: None,
            transcript_segment_count: 0,
            rules_path: resolved_rules_path,
            chunks: Vec::new(),
            chunk_index: 0,
            source_baseline_messages: source.messages.len(),
            summary_requested_at: None,
            source_closed: false,
            error: None,
            status_message: "已准备转移任务".into(),
            created_at: now,
            updated_at: now,
            completed_at: None,
        };

        let (mut record, created) = self.with_repo(|repo| {
            repo.create_idempotent(
                &record,
                &format!(
                    "{} ({}) -> {} ({}) [{}]",
                    record.source_engine,
                    record.source_id,
                    record.target_engine,
                    record.target_id,
                    record.mode.as_str()
                ),
            )
        })?;
        if !created {
            return Ok((record, false));
        }

        // 进入 Exporting 阶段
        let rev = record.revision;
        record.phase = HandoffPhase::Exporting;
        record.status_message = match mode {
            HandoffMode::ContextFileSummarize => "正在准备摘要文件并请求源会话撰写摘要".into(),
            HandoffMode::NativeArchive => "正在整理源会话上下文存档".into(),
            HandoffMode::ContextFile => "正在导出 Linger 对话记录".into(),
        };
        record = self.with_repo(|repo| repo.update(rev, &mut record, Some("exporting"), ""))?;

        match mode {
            HandoffMode::ContextFileSummarize => {
                let file_name = archive_file_name(mode, &record.source_title, &record.id);
                let (summary_path, placeholder_sha) =
                    match write_markdown_file(&dir_path, &file_name, SUMMARY_PLACEHOLDER) {
                        Ok(pair) => pair,
                        Err(err) => {
                            let _ = self.mark_failed(&mut record, err.clone());
                            return Err(err);
                        }
                    };
                record.summary_path = Some(summary_path);
                record.summary_placeholder_sha256 = Some(placeholder_sha);
                record = self.request_summary(store, wait, record)?;
                if record.phase == HandoffPhase::Failed {
                    return Err(record.error.unwrap_or(record.status_message));
                }
            }
            HandoffMode::NativeArchive | HandoffMode::ContextFile => {
                let exported = match export_session_markdown(store, source, mode) {
                    Ok(exp) => exp,
                    Err(err) => {
                        let _ = self.mark_failed(&mut record, err.clone());
                        return Err(err);
                    }
                };
                let file_name = archive_file_name(mode, &record.source_title, &record.id);
                let (archive_path, file_sha) =
                    match write_markdown_file(&dir_path, &file_name, &exported.markdown) {
                        Ok(pair) => pair,
                        Err(err) => {
                            let _ = self.mark_failed(&mut record, err.clone());
                            return Err(err);
                        }
                    };
                let rev = record.revision;
                record.archive_path = Some(archive_path.clone());
                record.archive_sha256 = Some(file_sha);
                record.transcript_source = Some(exported.source_kind.clone());
                record.transcript_segment_count = exported.segment_count;
                record.status_message = format!(
                    "已导出 {}（{} 段）",
                    exported.source_kind, exported.segment_count
                );
                record = self.with_repo(|repo| {
                    repo.update(rev, &mut record, Some("exported"), "")
                })?;

                let mut effective_target_caps = resolved_target_caps;
                if record.target_mode == HandoffTargetMode::CreateNew
                    && record.target_id.trim().is_empty()
                {
                    record = self.ensure_target_session_created(
                        store,
                        wait,
                        record,
                        fallback_workspace,
                        check_default_mcp_peers,
                    )?;
                    if let Some(created_row) = store.read(|d| {
                        d.sessions
                            .sessions
                            .iter()
                            .find(|s| s.id == record.target_id)
                            .cloned()
                    }) {
                        effective_target_caps = capabilities_for_session(&created_row);
                    }
                }

                let built = build_target_prompts(TargetPromptInput {
                    mode,
                    source_label: &source_caps.label,
                    source_title: &record.source_title,
                    source_workspace: record.source_workspace.as_deref(),
                    target_caps: &effective_target_caps,
                    rules_path: record.rules_path.as_deref(),
                    delivery_format: record.delivery_format,
                    context_path: Some(&archive_path),
                    inline_content: (record.delivery_format == DeliveryFormat::Inline)
                        .then_some(exported.markdown.as_str()),
                });
                let rev = record.revision;
                record.chunks = built.chunks;
                record.chunk_index = 0;
                record.phase = HandoffPhase::WaitingTarget;
                record.status_message = format!(
                    "已导出 {}（{} 段），正在投递至目标会话「{}」",
                    exported.source_kind, exported.segment_count, record.target_title
                );
                record = self.with_repo(|repo| {
                    repo.update(rev, &mut record, Some("ready_to_deliver"), "")
                })?;

                // 立即尝试一次投递；若目标忙碌或 MCP 离线则保留在 WaitingTarget 由后台续投。
                record = self.attempt_deliver(store, wait, record)?;
            }
        }

        if let Some(backend) = self.backend() {
            backend.emit_changed(&record);
        }
        self.notify_worker();
        Ok((record, true))
    }

    fn ensure_target_session_created(
        &self,
        store: &Store,
        wait: &WaitState,
        mut record: HandoffRecord,
        fallback_workspace: Option<&str>,
        check_default_mcp_peers: bool,
    ) -> Result<HandoffRecord> {
        let _guard = self.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(latest) = self.with_repo(|repo| repo.get(&record.id))? {
            record = latest;
        }
        if record.phase.is_terminal() {
            return Err(record.status_message);
        }
        if !record.target_id.trim().is_empty() {
            return Ok(record);
        }
        let Some(spec) = record.target_create.clone() else {
            return self.mark_target_create_failed(&mut record, "缺少自动新建目标会话的配置".into());
        };
        let Some(backend) = self.backend() else {
            return self.mark_target_create_failed(&mut record, "投递后端尚未初始化，无法新建目标会话".into());
        };

        let target_label = engine_label(&spec.engine, spec.is_silent_chatgpt());
        let rev = record.revision;
        record.phase = HandoffPhase::CreatingTarget;
        record.error = None;
        record.target_create_failed = false;
        record.status_message = format!("正在为「{target_label}」自动创建新会话");
        record = self.with_repo(|repo| {
            repo.update(rev, &mut record, Some("creating_target"), "")
        })?;
        backend.emit_changed(&record);

        // A client can cancel from the CreatingTarget notification itself.
        if self.with_repo(|repo| repo.get(&record.id))?.is_some_and(|r| r.phase == HandoffPhase::Cancelled) {
            return Err("已取消转移".into());
        }
        match backend.create_target_session(store, wait, &spec) {
            Ok(created) => {
                if created.session_id.trim().is_empty() {
                    return self.mark_target_create_failed(
                        &mut record,
                        format!("{target_label} 未返回有效的新会话编号"),
                    );
                }
                if created.session_id == record.source_id {
                    return self.mark_target_create_failed(
                        &mut record,
                        "新建目标会话与源会话相同，已中止转移".into(),
                    );
                }
                let created_row = store.read(|d| {
                    d.sessions
                        .sessions
                        .iter()
                        .find(|s| s.id == created.session_id)
                        .cloned()
                });
                let real_ws = created
                    .workspace
                    .clone()
                    .or_else(|| created_row.as_ref().and_then(session_workspace))
                    .or_else(|| spec.workspace.clone());
                let real_caps = created_row
                    .as_ref()
                    .map(capabilities_for_session)
                    .unwrap_or_else(|| {
                        capabilities_for_engine(
                            &created.engine,
                            real_ws.is_some(),
                            spec.is_silent_chatgpt(),
                        )
                    });
                let real_rules = resolve_rules_for_target(
                    &real_caps.engine,
                    real_ws.as_deref(),
                    fallback_workspace,
                    check_default_mcp_peers,
                );
                let (real_delivery_format, _) = resolve_delivery_format(
                    &real_caps,
                    real_ws.as_deref(),
                    record.export_dir.as_deref(),
                );

                let rev = record.revision;
                record.target_id = created.session_id.clone();
                record.target_title = created.title.clone();
                record.target_engine = created.engine.clone();
                record.target_workspace = real_ws;
                record.target_created = true;
                record.target_create_failed = false;
                record.rules_path = real_rules.path.or(record.rules_path);
                record.delivery_format = real_delivery_format;
                record.error = None;
                record.status_message = format!("已新建目标会话「{}」，准备投递上下文", record.target_title);
                let created_detail = format!("{} ({})", record.target_engine, record.target_id);
                record = self.with_repo(|repo| {
                    // The external client may have completed creation after cancellation.
                    // Keep its ID for inspection, without reactivating delivery.
                    if let Some(cancelled) = repo.get(&record.id)?.filter(|r| r.phase == HandoffPhase::Cancelled) {
                        record.phase = HandoffPhase::Cancelled;
                        record.completed_at = cancelled.completed_at;
                        record.status_message = format!("已取消转移，目标会话「{}」已创建，未投递", record.target_title);
                        return repo.update(cancelled.revision, &mut record, Some("created_after_cancel"), &created_detail);
                    }
                    repo.update(rev, &mut record, Some("target_created"), &created_detail)
                })?;
                backend.emit_changed(&record);
                if record.phase == HandoffPhase::Cancelled {
                    return Err(record.status_message);
                }
                Ok(record)
            }
            Err(err) => {
                let msg = if record.mode == HandoffMode::ContextFileSummarize
                    && record.summary_path.is_some()
                {
                    format!("摘要已保存，但自动创建 {target_label} 新会话失败：{err}；排查后可点击「重试创建目标会话」")
                } else {
                    format!("自动创建 {target_label} 新会话失败：{err}")
                };
                self.mark_target_create_failed(&mut record, msg)
            }
        }
    }

    fn mark_target_create_failed(
        &self,
        record: &mut HandoffRecord,
        reason: String,
    ) -> Result<HandoffRecord> {
        let rev = record.revision;
        record.phase = HandoffPhase::Failed;
        record.target_create_failed = true;
        record.error = Some(reason.clone());
        record.status_message = reason.clone();
        let saved = self.with_repo(|repo| {
            repo.update(rev, record, Some("target_create_failed"), &reason)
        })?;
        if let Some(backend) = self.backend() {
            backend.emit_changed(&saved);
        }
        // Every caller proceeds to build and send a prompt on Ok. A failed
        // create, including an invalid ID, must never re-enter that path.
        Err(reason)
    }

    fn mark_failed(&self, record: &mut HandoffRecord, reason: String) -> Result<HandoffRecord> {
        let rev = record.revision;
        record.phase = HandoffPhase::Failed;
        record.error = Some(reason.clone());
        record.status_message = reason.clone();
        let saved = self.with_repo(|repo| repo.update(rev, record, Some("failed"), &reason))?;
        if let Some(backend) = self.backend() {
            backend.emit_changed(&saved);
        }
        Ok(saved)
    }

    pub fn attempt_deliver(
        &self,
        store: &Store,
        wait: &WaitState,
        record: HandoffRecord,
    ) -> Result<HandoffRecord> {
        self.deliver_when_ready(store, wait, record, false)
    }

    fn deliver_when_ready(
        &self,
        store: &Store,
        wait: &WaitState,
        mut record: HandoffRecord,
        idle_poll: bool,
    ) -> Result<HandoffRecord> {
        let _guard = self.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(backend) = self.backend() else {
            return Ok(record);
        };
        // 重新从数据库读最新版本，避免并发触发导致重复投递。
        let Some(latest) = self.with_repo(|repo| repo.get(&record.id))? else {
            return Ok(record);
        };
        // A concurrent callback may already have advanced to another part.
        // The stale wake-up does not prove that the new part can be sent.
        if record.revision != latest.revision {
            return Ok(latest);
        }
        record = latest;
        if !matches!(
            record.phase,
            HandoffPhase::WaitingTarget | HandoffPhase::SummaryReady
        ) {
            return Ok(record);
        }
        // Summary metadata may be committed before prompt construction.
        if record.phase == HandoffPhase::SummaryReady && record.chunks.is_empty() {
            return Ok(record);
        }
        if record.delivery_format == DeliveryFormat::FileRef {
            if let (Some(path), Some(expected)) = (&record.archive_path, &record.archive_sha256) {
                if !fs::read(path).is_ok_and(|data| sha256_hex(&data) == *expected) {
                    return self.mark_failed(&mut record, "交接文件无法读取或内容已变更，已停止投递，请重新发起转移".into());
                }
            }
        }
        if idle_poll && record.waiting_since_revision.is_some() && !idle_retry_due(&record) {
            return Ok(record);
        }
        let Some(prompt) = record.current_chunk().map(str::to_string) else {
            return self.mark_failed(&mut record, "交接内容为空，无法投递".into());
        };
        let delivery_id = record.current_delivery_id();

        let rev = record.revision;
        record.phase = HandoffPhase::Delivering;
        record.error = None;
        record.status_message = if record.chunks.len() > 1 {
            format!(
                "正在投递分段 {}/{} 至目标会话「{}」",
                record.chunk_index + 1,
                record.chunks.len(),
                record.target_title
            )
        } else {
            format!("正在投递上下文至目标会话「{}」", record.target_title)
        };
        record = self.with_repo(|repo| {
            repo.update(rev, &mut record, Some("delivering"), "")
        })?;

        match backend.send_message(store, wait, &record.target_id, &prompt, &delivery_id) {
            DeliveryOutcome::Accepted => {
                if record.chunk_index + 1 < record.chunks.len() {
                    let rev = record.revision;
                    record.advance_chunk();
                    record.status_message = format!(
                        "已送达第 {}/{} 段，等待目标会话就绪后发送下一段",
                        record.chunk_index,
                        record.chunks.len()
                    );
                    record = self.with_repo(|repo| {
                        repo.update(rev, &mut record, Some("chunk_delivered"), "")
                    })?;
                    backend.emit_changed(&record);
                    Ok(record)
                } else {
                    self.finalize_delivered(store, wait, record)
                }
            }
            DeliveryOutcome::TargetBusyOrOffline(note) => {
                let rev = record.revision;
                record.phase = HandoffPhase::WaitingTarget;
                record.waiting_since_revision.get_or_insert(rev + 1);
                record.status_message = note.clone();
                record = self.with_repo(|repo| {
                    repo.update(rev, &mut record, Some("waiting_target"), &note)
                })?;
                backend.emit_changed(&record);
                Ok(record)
            }
            DeliveryOutcome::Unknown(err) => {
                let rev = record.revision;
                record.waiting_since_revision = None;
                record.phase = HandoffPhase::DeliveryUnknown;
                record.error = Some(err.clone());
                record.status_message = format!("投递结果未知，不会自动重发，请先核对：{err}");
                record = self.with_repo(|repo| {
                    repo.update(rev, &mut record, Some("delivery_unknown"), &err)
                })?;
                backend.emit_changed(&record);
                Ok(record)
            }
            DeliveryOutcome::Rejected(err) => self.mark_failed(&mut record, format!("投递被拒绝：{err}")),
        }
    }

    fn finalize_delivered(
        &self,
        store: &Store,
        wait: &WaitState,
        mut record: HandoffRecord,
    ) -> Result<HandoffRecord> {
        let rev = record.revision;
        record.phase = HandoffPhase::Delivered;
        record.error = None;
        record.status_message = format!("已投递至「{}」，正在收尾源会话", record.target_title);
        record = self.with_repo(|repo| {
            repo.update(rev, &mut record, Some("delivered"), "")
        })?;

        let close_result = self
            .backend()
            .ok_or_else(|| "投递后端尚未初始化".to_string())
            .and_then(|backend| backend.close_source(store, wait, &record));
        let rev = record.revision;
        record.phase = HandoffPhase::Completed;
        // The destination already received its data. Never replay delivery or
        // repeatedly close the source merely because local cleanup failed.
        let event = match close_result {
            Ok(()) => {
                record.source_closed = true;
                record.status_message = format!("已完成转移至「{}」", record.target_title);
                "completed"
            }
            Err(err) => {
                eprintln!("[handoff] close_source warning id={}: {err}", record.id);
                record.source_closed = false;
                record.error = Some("源会话收尾未确认，请检查源会话的等待与自动回复状态".into());
                record.status_message = format!(
                    "已投递至「{}」，但源会话未完成收尾，请检查旧会话设置；无需重发",
                    record.target_title
                );
                "completed_source_close_failed"
            }
        };
        record = self.with_repo(|repo| repo.update(rev, &mut record, Some(event), ""))?;
        if let Some(backend) = self.backend() {
            backend.emit_changed(&record);
        }
        Ok(record)
    }

    // Persist the exact file and claim this revision before either an initial
    // request or a queued send. A concurrent cancel must win before the claim
    // or observe the non-cancellable dispatch. Restart never repeats the call.
    fn request_summary(
        &self,
        store: &Store,
        wait: &WaitState,
        mut record: HandoffRecord,
    ) -> Result<HandoffRecord> {
        let source = store.read(|data| {
            data.sessions.sessions.iter().find(|s| s.id == record.source_id)
                .map(|s| (capabilities_for_session(s), s.messages.len()))
        });
        let Some((caps, baseline)) = source else {
            return self.mark_failed(&mut record, "源会话已不存在，无法请求摘要".into());
        };
        let prompt = build_summary_prompt(
            &caps,
            record.summary_path.as_deref().filter(|_| record.summary_via_file),
        );
        let delivery_id = record.summary_delivery_id.clone()
            .unwrap_or_else(|| format!("handoff-summary:{}", record.id));
        let revision = record.revision;
        record.source_baseline_messages = baseline;
        record.phase = HandoffPhase::Exporting;
        record.error = None;
        record.status_message = "正在向源会话发送摘要指令".into();
        record = self.with_repo(|repo| {
            repo.update(revision, &mut record, Some("summary_prepared"), "")
        })?;

        // Sequence at enqueue time distinguishes replies in the same millisecond,
        // including a batch the worker has already drained but not yet processed.
        record.summary_min_signal = self.next_signal.load(Ordering::SeqCst);
        let outcome = match self.backend() {
            Some(backend) => backend.send_message(store, wait, &record.source_id, &prompt, &delivery_id),
            None => DeliveryOutcome::TargetBusyOrOffline("投递服务尚未就绪".into()),
        };
        let revision = record.revision;
        let now = crate::store::now_ms();
        let event = match outcome {
            DeliveryOutcome::Accepted => {
                record.phase = HandoffPhase::SummaryRequested;
                record.waiting_since_revision = None;
                record.summary_requested_at = Some(now);
                record.status_message = if record.summary_via_file {
                    "已发送摘要指令，等待源会话写入摘要文件并完成本轮".into()
                } else {
                    "已发送摘要指令，等待源会话回复总结报告".into()
                };
                "summary_requested"
            }
            DeliveryOutcome::TargetBusyOrOffline(note) => {
                record.phase = HandoffPhase::SummaryRequested;
                record.waiting_since_revision.get_or_insert(revision + 1);
                record.summary_requested_at.get_or_insert(now);
                record.error = Some(format!("pending_summary_send:{note}"));
                record.status_message = format!("等待源会话就绪后发送摘要指令：{note}");
                "summary_queued"
            }
            DeliveryOutcome::Unknown(err) => {
                record.phase = HandoffPhase::SummaryNeedsConfirm;
                record.waiting_since_revision = None;
                record.summary_requested_at = Some(now);
                record.status_message = format!("摘要指令发送结果待核对：{err}");
                record.error = Some(err);
                "summary_unknown"
            }
            DeliveryOutcome::Rejected(err) => {
                return self.mark_failed(&mut record, format!("发送摘要指令失败：{err}"));
            }
        };
        self.with_repo(|repo| repo.update(revision, &mut record, Some(event), ""))
    }

    /// 检查 `SummaryRequested` 任务的摘要文件/回复是否就绪。
    fn check_summary_progress(
        &self,
        store: &Store,
        wait: &WaitState,
        mut record: HandoffRecord,
        explicit_reply_body: Option<&str>,
        turn_settled: bool,
    ) -> Result<HandoffRecord> {
        if record.phase != HandoffPhase::SummaryRequested {
            return Ok(record);
        }

        if record.is_queued() {
            let started = record.summary_requested_at.unwrap_or(record.created_at);
            if crate::store::now_ms().saturating_sub(started) >= self.summary_timeout() {
                return self.mark_failed(&mut record, "等待源会话就绪超时，摘要指令未发出，请在源会话恢复后重新转移".into());
            }
            let has_wait = !wait.pending_request_ids(&record.source_id).is_empty()
                && !wait.only_parked_waits(&record.source_id);
            if turn_settled || has_wait || (!wait.is_replying(&record.source_id) && idle_retry_due(&record)) {
                let updated = self.request_summary(store, wait, record)?;
                if let Some(backend) = self.backend() {
                    backend.emit_changed(&updated);
                }
                return Ok(updated);
            }
            return Ok(record);
        }

        // 1. 若通过文件写摘要，检查文件哈希是否与占位不同且非空。
        if record.summary_via_file {
            if let Some(ref path) = record.summary_path {
                if let Ok(content) = fs::read_to_string(path) {
                    let trimmed = content.trim();
                    let sha = sha256_hex(content.as_bytes());
                    let changed = !trimmed.is_empty()
                        && record.summary_placeholder_sha256.as_deref() != Some(sha.as_str());
                    if changed && (turn_settled || !wait.is_replying(&record.source_id)) {
                        return self.promote_summary_ready(store, wait, record, content, sha);
                    }
                }
            }
        } else {
            // 2. 源会话无本地写权限（例如未绑定项目的 ChatGPT / Grok Bot）：
            // 等本轮结束后抓取最新 assistant 正文并写入固定目录的摘要文件。
            let candidate = explicit_reply_body
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    if !turn_settled && wait.is_replying(&record.source_id) {
                        return None;
                    }
                    store.read(|d| {
                        let session = d.sessions.sessions.iter().find(|s| s.id == record.source_id)?;
                        if session.messages.len() <= record.source_baseline_messages {
                            return None;
                        }
                        session.messages[record.source_baseline_messages..]
                            .iter()
                            .rev()
                            .find(|m| m.role == "assistant" && !m.body.trim().is_empty())
                            .map(|m| m.body.clone())
                    })
                });
            if let Some(reply_body) = candidate {
                let sanitized = sanitize_text(&reply_body);
                if !sanitized.is_empty() {
                    let path = record.summary_path.as_deref().ok_or("缺少摘要文件路径")?;
                    if let Err(err) = save_summary(path, &sanitized, record.summary_placeholder_sha256.as_deref()) {
                        let rev = record.revision;
                        record.pending_summary = Some(sanitized);
                        record.error = Some(err.clone());
                        record.phase = HandoffPhase::SummaryNeedsConfirm;
                        record.status_message = format!("{err}。修复目录后可重试保存摘要");
                        let saved = self.with_repo(|repo| {
                            repo.update(rev, &mut record, Some("summary_write_failed"), &err)
                        })?;
                        if let Some(backend) = self.backend() {
                            backend.emit_changed(&saved);
                        }
                        return Ok(saved);
                    }
                    let sha = sha256_hex(sanitized.as_bytes());
                    return self.promote_summary_ready(store, wait, record, sanitized, sha);
                }
            }
        }

        // 3. 超时出口：转为 SummaryNeedsConfirm，提供人工「我已确认写完」按钮。
        let now = crate::store::now_ms();
        let started = record.summary_requested_at.unwrap_or(record.created_at);
        if now.saturating_sub(started) >= self.summary_timeout() {
            let rev = record.revision;
            record.phase = HandoffPhase::SummaryNeedsConfirm;
            record.status_message =
                "等待源会话写入摘要超时；若助手已完成总结，请点击「我已确认写完」继续投递".into();
            record = self.with_repo(|repo| {
                repo.update(rev, &mut record, Some("summary_timeout"), "")
            })?;
            if let Some(backend) = self.backend() {
                backend.emit_changed(&record);
            }
        }
        Ok(record)
    }

    fn promote_summary_ready(
        &self,
        store: &Store,
        wait: &WaitState,
        mut record: HandoffRecord,
        summary_content: String,
        summary_sha: String,
    ) -> Result<HandoffRecord> {
        let rev = record.revision;
        record.phase = HandoffPhase::SummaryReady;
        record.archive_path = record.summary_path.clone();
        record.archive_sha256 = Some(summary_sha);
        record.transcript_source = Some("源会话结构化摘要".into());
        record.transcript_segment_count = 1;
        record.error = None;
        record.status_message = if record.target_mode == HandoffTargetMode::CreateNew
            && record.target_id.trim().is_empty()
        {
            "摘要已校验通过，准备自动创建目标会话".into()
        } else {
            "摘要文件已校验通过，准备投递至目标会话".into()
        };
        record = self.with_repo(|repo| {
            repo.update(rev, &mut record, Some("summary_ready"), "")
        })?;

        if record.target_mode == HandoffTargetMode::CreateNew
            && record.target_id.trim().is_empty()
        {
            let record_id = record.id.clone();
            let fallback_ws = crate::commands::workspace::active_workspace_path();
            record = match self.ensure_target_session_created(
                store,
                wait,
                record,
                fallback_ws.as_deref(),
                false,
            ) {
                Ok(created) => created,
                Err(_) => {
                    return self
                        .with_repo(|repo| repo.get(&record_id))?
                        .ok_or_else(|| "找不到对应的会话转移记录".to_string());
                }
            };
        }

        let target = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == record.target_id)
                .cloned()
        });
        let Some(target) = target else {
            let tid = record.target_id.clone();
            return self.mark_failed(&mut record, format!("目标会话已不存在：{tid}"));
        };
        let target_caps = capabilities_for_session(&target);
        let source_label = engine_label(&record.source_engine, false);
        let built = build_target_prompts(TargetPromptInput {
            mode: HandoffMode::ContextFileSummarize,
            source_label,
            source_title: &record.source_title,
            source_workspace: record.source_workspace.as_deref(),
            target_caps: &target_caps,
            rules_path: record.rules_path.as_deref(),
            delivery_format: record.delivery_format,
            context_path: record.summary_path.as_deref(),
            inline_content: (record.delivery_format == DeliveryFormat::Inline)
                .then_some(summary_content.as_str()),
        });
        let rev = record.revision;
        record.chunks = built.chunks;
        record.chunk_index = 0;
        record.phase = HandoffPhase::SummaryReady;
        record.error = None;
        record.status_message = format!("摘要已就绪，正在投递至目标会话「{}」", record.target_title);
        record = self.with_repo(|repo| {
            repo.update(rev, &mut record, Some("summary_prompts_built"), "")
        })?;
        self.attempt_deliver(store, wait, record)
    }

    /// 核对 `delivery_unknown` 或执行用户手动确认动作。
    pub fn reconcile_with(
        &self,
        store: &Store,
        wait: &WaitState,
        handoff_id: &str,
        operation_id: Option<&str>,
        expected_revision: Option<u64>,
        confirm_action: Option<&str>,
    ) -> Result<ReconcileOutcome> {
        let record = self
            .with_repo(|repo| repo.get(handoff_id))?
            .ok_or_else(|| "找不到对应的会话转移记录".to_string())?;

        // 显式人工确认操作
        if let Some(action) = confirm_action.map(str::trim).filter(|s| !s.is_empty()) {
            // 幂等回放先于阶段校验，确保已完成的重复操作直接返回原结果。
            let operation_kind = match action {
                "confirm_summary_ready" => "confirm_summary_ready",
                "mark_delivered" => "manual_mark_delivered",
                "retry_send" => "manual_retry_send",
                "retry_create_target" => "retry_create_target",
                other => return Err(format!("不支持的核对操作：{other}")),
            };
            if let Some(op) = operation_id.map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(existing) = self.with_repo(|repo| repo.replay_action(op, handoff_id, operation_kind))? {
                    return Ok(ReconcileOutcome {
                        handoff: existing,
                        status: "replayed".into(),
                        detail: "操作已处理（幂等回放）".into(),
                        raw_receipt: None,
                    });
                }
            }
            if expected_revision.is_some_and(|rev| rev != record.revision) {
                return Err("handoff_revision_conflict".into());
            }
            // Even legacy callers without a revision must not apply a stale
            // decision to another chunk while we read the file or receipt.
            let expected_revision = Some(record.revision);
            match action {
                "confirm_summary_ready" => {
                    if !matches!(
                        record.phase,
                        HandoffPhase::SummaryRequested | HandoffPhase::SummaryNeedsConfirm
                    ) {
                        return Err("当前阶段无需确认摘要".into());
                    }
                    if record.error.as_deref().is_some_and(|e| e.starts_with("pending_summary_send:")) {
                        return Err("摘要指令尚未发出，请等待源会话就绪".into());
                    }
                    // 兼容从旧版队列迁移过来的 `requires_source_wait` 任务（已有目标提示词，无摘要路径）。
                    if record.summary_path.is_none() && !record.chunks.is_empty() {
                        let (mut next, changed) = self.with_repo(|repo| {
                            repo.apply_idempotent_action(
                                operation_id,
                                handoff_id,
                                "confirm_summary_ready",
                                expected_revision,
                                |rec| {
                                    rec.phase = HandoffPhase::SummaryReady;
                                    rec.status_message = "用户已确认摘要写完，准备投递".into();
                                    Ok("用户手动确认旧队列摘要完成".into())
                                },
                            )
                        })?;
                        if changed {
                            next = self.attempt_deliver(store, wait, next)?;
                        }
                        return Ok(ReconcileOutcome {
                            handoff: next,
                            status: "summary_confirmed".into(),
                            detail: "已确认摘要并进入投递".into(),
                            raw_receipt: None,
                        });
                    }
                    let summary_path = record
                        .summary_path
                        .clone()
                        .ok_or_else(|| "缺少摘要文件路径".to_string())?;
                    let from_file = fs::read_to_string(&summary_path)
                        .ok()
                        .filter(|s| {
                            let sha = sha256_hex(s.as_bytes());
                            !s.trim().is_empty()
                                && record.summary_placeholder_sha256.as_deref() != Some(sha.as_str())
                        });
                    // A save retry refers to the already captured reply. Never
                    // silently substitute a different document at the same path.
                    let content = record.pending_summary.clone()
                        .or_else(|| from_file.clone())
                        .or_else(|| {
                            // 兜底：若源会话直接回复了摘要但未改写文件，抓取最近一条助手回复
                            store.read(|d| {
                                let src = d.sessions.sessions.iter().find(|s| s.id == record.source_id)?;
                                src.messages
                                    .get(record.source_baseline_messages..)?
                                    .iter()
                                    .rev()
                                    .find(|m| m.role == "assistant" && !m.body.trim().is_empty())
                                    .map(|m| sanitize_text(&m.body))
                            })
                        })
                        .ok_or_else(|| "尚未检测到有效摘要内容（文件仍为占位且未收到助手回复）".to_string())?;
                    let sha = sha256_hex(content.as_bytes());
                    if record.archive_sha256.as_ref().is_some_and(|saved| saved != &sha) {
                        return Err("已确认的摘要文件发生变化，请先恢复原文件".into());
                    }
                    if record.pending_summary.is_some() || from_file.is_none() {
                        save_summary(&summary_path, &content, record.summary_placeholder_sha256.as_deref())?;
                    }
                    let (mut next, changed) = self.with_repo(|repo| {
                        repo.apply_idempotent_action(
                            operation_id,
                            handoff_id,
                            "confirm_summary_ready",
                            expected_revision,
                            |rec| {
                                rec.phase = HandoffPhase::SummaryReady;
                                rec.archive_sha256 = Some(sha.clone());
                                rec.pending_summary = None;
                                rec.status_message = "用户已确认摘要写完，准备投递".into();
                                Ok("用户手动确认摘要完成".into())
                            },
                        )
                    })?;
                    if changed {
                        next = self.promote_summary_ready(store, wait, next, content, sha)?;
                    }
                    return Ok(ReconcileOutcome {
                        handoff: next,
                        status: "summary_confirmed".into(),
                        detail: "已确认摘要并进入投递".into(),
                        raw_receipt: None,
                    });
                }
                "mark_delivered" | "retry_send" => {
                    if record.phase != HandoffPhase::DeliveryUnknown {
                        return Err("只有投递结果未知的任务可以手动核对".into());
                    }
                    // An acknowledgement can arrive between viewing the task
                    // and confirming a retry. In that case never send it again.
                    let retry = if action == "retry_send" {
                        let backend = self.backend().ok_or("投递后端尚未初始化")?;
                        !matches!(
                            backend.reconcile_delivery(
                                store, wait, &record.target_id, &record.current_delivery_id(),
                                record.current_chunk().unwrap_or(""),
                            ),
                            ReconcileCheck::ConfirmedSent { .. }
                        )
                    } else {
                        false
                    };
                    let (next, changed) = self.with_repo(|repo| {
                        repo.apply_idempotent_action(
                            operation_id,
                            handoff_id,
                            operation_kind,
                            expected_revision,
                            |rec| {
                                rec.error = None;
                                rec.waiting_since_revision = None;
                                if retry {
                                    let previous = rec.current_delivery_id();
                                    rec.chunk_retry = rec.chunk_retry.checked_add(1).ok_or("重试次数已达上限")?;
                                    rec.phase = HandoffPhase::WaitingTarget;
                                    rec.status_message = "用户确认未送达，重新投递中".into();
                                    return Ok(format!("用户已核对未送达，重试 {previous}"));
                                }
                                // Record acknowledgement and progress atomically.
                                // A crash after confirmation may only resume the
                                // following part or source cleanup.
                                if rec.chunk_index + 1 < rec.chunks.len() {
                                    rec.advance_chunk();
                                    rec.status_message = format!(
                                        "已确认第 {}/{} 段，等待发送下一段",
                                        rec.chunk_index, rec.chunks.len()
                                    );
                                } else {
                                    rec.phase = HandoffPhase::Delivered;
                                    rec.status_message = "已确认送达，正在收尾源会话".into();
                                }
                                Ok(rec.status_message.clone())
                            },
                        )
                    })?;
                    let final_rec = if !changed {
                        next
                    } else if next.phase == HandoffPhase::Delivered {
                        let _guard = self.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
                        let current = self.with_repo(|repo| repo.get(handoff_id))?.ok_or("转移记录已不存在")?;
                        if current.phase == HandoffPhase::Delivered {
                            self.finalize_delivered(store, wait, current)?
                        } else {
                            current
                        }
                    } else {
                        self.attempt_deliver(store, wait, next)?
                    };
                    return Ok(ReconcileOutcome {
                        detail: final_rec.status_message.clone(),
                        handoff: final_rec,
                        status: if retry { "retried" } else { "confirmed_sent" }.into(),
                        raw_receipt: None,
                    });
                }
                "retry_create_target" => {
                    if record.target_mode != HandoffTargetMode::CreateNew
                        || !record.target_id.trim().is_empty()
                        || !record.target_create_failed
                        || record.phase != HandoffPhase::Failed
                    {
                        return Err("当前任务无需重试创建目标会话".into());
                    }
                    let saved_path = record
                        .archive_path
                        .clone()
                        .or_else(|| record.summary_path.clone())
                        .ok_or_else(|| "缺少已归档的上下文或摘要文件，请重新发起转移".to_string())?;
                    let saved_content = fs::read_to_string(&saved_path)
                        .map_err(|e| format!("无法读取已保存的交接文件：{e}"))?;
                    if record.archive_sha256.as_ref().is_some_and(|hash| sha256_hex(saved_content.as_bytes()) != *hash) {
                        return Err("交接文件内容已变更，请重新发起转移".into());
                    }
                    if saved_content.trim().is_empty() {
                        return Err("已保存的交接文件为空，请重新发起转移".into());
                    }
                    let (next, changed) = self.with_repo(|repo| {
                        repo.apply_idempotent_action(
                            operation_id,
                            handoff_id,
                            "retry_create_target",
                            expected_revision,
                            |rec| {
                                if rec.phase != HandoffPhase::Failed || !rec.target_create_failed || !rec.target_id.is_empty() {
                                    return Err("当前任务无需重试创建目标会话".into());
                                }
                                rec.phase = HandoffPhase::SummaryReady;
                                rec.target_create_failed = false;
                                rec.error = None;
                                rec.status_message = "正在重试自动创建目标会话".into();
                                Ok("用户触发重试创建目标会话".into())
                            },
                        )
                    })?;
                    let final_rec = if changed {
                        let fallback_ws = crate::commands::workspace::active_workspace_path();
                        let created = self.ensure_target_session_created(
                            store,
                            wait,
                            next,
                            fallback_ws.as_deref(),
                            false,
                        )?;
                        let target = store.read(|d| {
                            d.sessions
                                .sessions
                                .iter()
                                .find(|s| s.id == created.target_id)
                                .cloned()
                        });
                        let target_caps = target
                            .as_ref()
                            .map(capabilities_for_session)
                            .unwrap_or_else(|| {
                                capabilities_for_engine(
                                    &created.target_engine,
                                    created.target_workspace.is_some(),
                                    created
                                        .target_create
                                        .as_ref()
                                        .is_some_and(TargetCreateSpec::is_silent_chatgpt),
                                )
                            });
                        let source_label = engine_label(&created.source_engine, false);
                        let built = build_target_prompts(TargetPromptInput {
                            mode: created.mode,
                            source_label,
                            source_title: &created.source_title,
                            source_workspace: created.source_workspace.as_deref(),
                            target_caps: &target_caps,
                            rules_path: created.rules_path.as_deref(),
                            delivery_format: created.delivery_format,
                            context_path: Some(&saved_path),
                            inline_content: (created.delivery_format == DeliveryFormat::Inline)
                                .then_some(saved_content.as_str()),
                        });
                        let mut ready = created;
                        let rev = ready.revision;
                        ready.chunks = built.chunks;
                        ready.chunk_index = 0;
                        ready.phase = HandoffPhase::WaitingTarget;
                        ready.status_message =
                            format!("目标会话「{}」已创建，正在投递上下文", ready.target_title);
                        ready = self.with_repo(|repo| {
                            repo.update(rev, &mut ready, Some("retry_create_ready"), "")
                        })?;
                        self.attempt_deliver(store, wait, ready)?
                    } else {
                        next
                    };
                    return Ok(ReconcileOutcome {
                        handoff: final_rec,
                        status: "target_created".into(),
                        detail: "已重新创建目标会话并继续投递".into(),
                        raw_receipt: None,
                    });
                }
                other => return Err(format!("不支持的核对操作：{other}")),
            }
        }

        // 自动回执核对（绝不自动重发！）
        if record.phase != HandoffPhase::DeliveryUnknown {
            return Ok(ReconcileOutcome {
                handoff: record.clone(),
                status: record.phase.as_str().into(),
                detail: record.status_message.clone(),
                raw_receipt: None,
            });
        }
        let Some(backend) = self.backend() else {
            return Err("投递后端尚未初始化".into());
        };
        let delivery_id = record.current_delivery_id();
        let expected_text = record.current_chunk().unwrap_or("");
        match backend.reconcile_delivery(store, wait, &record.target_id, &delivery_id, expected_text) {
            ReconcileCheck::ConfirmedSent { detail, raw } => {
                let final_rec = if record.chunk_index + 1 < record.chunks.len() {
                    let mut adv = record;
                    let rev = adv.revision;
                    adv.advance_chunk();
                    adv.status_message = format!("{detail}，继续发送下一段");
                    adv = self.with_repo(|repo| {
                        repo.update(rev, &mut adv, Some("reconcile_sent"), &detail)
                    })?;
                    self.attempt_deliver(store, wait, adv)?
                } else {
                    let _guard = self.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
                    self.finalize_delivered(store, wait, record)?
                };
                Ok(ReconcileOutcome {
                    detail: final_rec.status_message.clone(),
                    handoff: final_rec,
                    status: "confirmed_sent".into(),
                    raw_receipt: raw,
                })
            }
            ReconcileCheck::ConfirmedNotSent { detail, raw } => {
                let mut next = record;
                let rev = next.revision;
                next.phase = HandoffPhase::WaitingTarget;
                next.error = None;
                next.status_message = format!("已确认未送达（{detail}），正在重新投递");
                next = self.with_repo(|repo| {
                    repo.update(rev, &mut next, Some("reconcile_not_sent"), &detail)
                })?;
                let delivered = self.attempt_deliver(store, wait, next)?;
                Ok(ReconcileOutcome {
                    detail: delivered.status_message.clone(),
                    handoff: delivered,
                    status: "confirmed_not_sent".into(),
                    raw_receipt: raw,
                })
            }
            ReconcileCheck::StillUnknown { detail, raw } => {
                let mut next = record;
                let rev = next.revision;
                next.status_message = format!("核对仍无法确认：{detail}");
                next = self.with_repo(|repo| {
                    repo.update(rev, &mut next, Some("reconcile_unknown"), &detail)
                })?;
                Ok(ReconcileOutcome {
                    handoff: next,
                    status: "still_unknown".into(),
                    detail,
                    raw_receipt: raw,
                })
            }
        }
    }

    pub fn cancel_with(
        &self,
        handoff_id: &str,
        operation_id: Option<&str>,
        expected_revision: Option<u64>,
        force: bool,
    ) -> Result<HandoffRecord> {
        let (record, _) = self.with_repo(|repo| {
            repo.apply_idempotent_action(
                operation_id,
                handoff_id,
                "cancel",
                expected_revision,
                |rec| {
                    if rec.phase == HandoffPhase::Cancelled {
                        return Ok("已取消转移".into());
                    }
                    if rec.phase.is_terminal() {
                        return Err("任务已结束，无法取消".into());
                    }
                    if matches!(rec.phase, HandoffPhase::Delivering | HandoffPhase::Delivered)
                        || (rec.phase == HandoffPhase::Exporting && rec.summary_path.is_some())
                    {
                        return Err("已开始投递，无法撤回。请等待回执后核对结果".into());
                    }
                    if rec.phase == HandoffPhase::DeliveryUnknown && !force {
                        return Err("投递结果未知，请先核对目标会话或强制取消".into());
                    }
                    rec.phase = HandoffPhase::Cancelled;
                    rec.status_message = "已取消转移".into();
                    Ok("用户取消转移任务".into())
                },
            )
        })?;
        if let Some(backend) = self.backend() {
            backend.emit_changed(&record);
        }
        Ok(record)
    }

    /// 迁移旧版前端 localStorage outbox 里残留的 `restore` 项到后端数据库（幂等）。
    pub fn migrate_legacy_with(
        &self,
        store: &Store,
        wait: &WaitState,
        items: Vec<LegacyRestoreItem>,
    ) -> Result<Value> {
        let mut migrated = Vec::new();
        let mut skipped = Vec::new();
        let mut migrated_indices = Vec::new();
        for (index, item) in items.into_iter().enumerate() {
            let fingerprint = sha256_hex(
                format!(
                    "{}|{}|{}|{}",
                    item.source_id,
                    item.target_id,
                    item.key.as_deref().unwrap_or(""),
                    item.system_prompt_for_target
                )
                .as_bytes(),
            );
            let op_id = format!("legacy-restore:{}", &fingerprint[..24]);
            if let Some(existing) = self.with_repo(|repo| repo.get_by_operation(&op_id))? {
                migrated_indices.push(index);
                migrated.push(existing);
                continue;
            }
            if item.source_id.trim().is_empty()
                || item.target_id.trim().is_empty()
                || item.system_prompt_for_target.trim().is_empty()
            {
                skipped.push(json!({"sourceId": item.source_id, "targetId": item.target_id, "reason": "incomplete"}));
                continue;
            }
            let (source_row, target_row) = store.read(|d| {
                (
                    d.sessions.sessions.iter().find(|s| s.id == item.source_id).cloned(),
                    d.sessions.sessions.iter().find(|s| s.id == item.target_id).cloned(),
                )
            });
            let (Some(source_row), Some(target_row)) = (source_row, target_row) else {
                skipped.push(json!({"sourceId": item.source_id, "targetId": item.target_id, "reason": "session_missing"}));
                continue;
            };
            let source_caps = capabilities_for_session(&source_row);
            let target_caps = capabilities_for_session(&target_row);
            let now = crate::store::now_ms();
            let id = crate::store::gen_id("handoff");
            let record = HandoffRecord {
                id: id.clone(),
                operation_id: op_id,
                revision: 1,
                source_id: source_row.id.clone(),
                source_title: source_row.title.clone(),
                source_engine: source_caps.engine,
                source_workspace: session_workspace(&source_row),
                target_id: target_row.id.clone(),
                target_title: target_row.title.clone(),
                target_engine: target_caps.engine,
                target_workspace: session_workspace(&target_row),
                target_mode: HandoffTargetMode::Existing,
                target_create: None,
                target_created: false,
                target_create_failed: false,
                mode: if item.requires_source_wait {
                    HandoffMode::ContextFileSummarize
                } else {
                    HandoffMode::ContextFile
                },
                phase: if item.requires_source_wait {
                    HandoffPhase::SummaryNeedsConfirm
                } else {
                    HandoffPhase::WaitingTarget
                },
                delivery_format: DeliveryFormat::FileRef,
                delivery_id: format!("handoff:{id}"),
                chunk_retry: 0,
                waiting_since_revision: None,
                summary_min_signal: 0,
                summary_delivery_id: None,
                export_dir: None,
                archive_path: None,
                archive_sha256: None,
                summary_path: None,
                summary_placeholder_sha256: None,
                pending_summary: None,
                summary_via_file: source_caps.summary_via_file,
                transcript_source: Some("旧版待发队列迁移".into()),
                transcript_segment_count: 1,
                rules_path: None,
                chunks: vec![item.system_prompt_for_target],
                chunk_index: 0,
                source_baseline_messages: source_row.messages.len(),
                summary_requested_at: Some(now),
                source_closed: false,
                error: None,
                status_message: if item.requires_source_wait {
                    "已从旧版队列迁移，请确认摘要已完成或取消".into()
                } else {
                    "已从旧版队列迁移，等待目标会话就绪后投递".into()
                },
                created_at: now,
                updated_at: now,
                completed_at: None,
            };
            let (saved, _) = self.with_repo(|repo| {
                repo.create_idempotent(&record, "从旧版桌面 localStorage restore 队列迁移")
            })?;
            let saved = if saved.phase == HandoffPhase::WaitingTarget {
                self.attempt_deliver(store, wait, saved).unwrap_or(record)
            } else {
                saved
            };
            migrated_indices.push(index);
            migrated.push(saved);
        }
        self.notify_worker();
        Ok(json!({
            "ok": true,
            "migrated": migrated,
            "migratedIndices": migrated_indices,
            "skipped": skipped,
        }))
    }

    /// 后台轮询与事件驱动推进（重启后自动恢复 `WaitingTarget` / `SummaryRequested`，但绝不自动重发 `DeliveryUnknown`）。
    pub fn tick_with(&self, store: &Store, wait: &WaitState) {
        let active = match self.with_repo(|repo| repo.list_active()) {
            Ok(list) => list,
            Err(err) => {
                eprintln!("[handoff] tick list_active failed: {err}");
                return;
            }
        };
        for record in active {
            match record.phase {
                HandoffPhase::SummaryRequested => {
                    let _ = self.check_summary_progress(store, wait, record, None, false);
                }
                HandoffPhase::SummaryReady | HandoffPhase::WaitingTarget => {
                    if record.target_id.trim().is_empty() {
                        continue;
                    }
                    // 目标空闲或有等待时再尝试投递
                    let has_wait = !wait.pending_request_ids(&record.target_id).is_empty()
                        && !wait.only_parked_waits(&record.target_id);
                    if has_wait || !wait.is_replying(&record.target_id) {
                        let _ = self.deliver_when_ready(store, wait, record, !has_wait);
                    }
                }
                HandoffPhase::Delivered => {
                    // The foreground dispatcher may still be closing the source.
                    // A stale snapshot may also predate the Completed commit.
                    if let Ok(_guard) = self.dispatch_lock.try_lock() {
                        if let Ok(Some(latest)) = self.with_repo(|repo| repo.get(&record.id)) {
                            if latest.phase == HandoffPhase::Delivered {
                                let _ = self.finalize_delivered(store, wait, latest);
                            }
                        }
                    }
                }
                HandoffPhase::CreatingTarget | HandoffPhase::Delivering => {}
                HandoffPhase::DeliveryUnknown
                | HandoffPhase::SummaryNeedsConfirm
                | HandoffPhase::Prepared
                | HandoffPhase::Exporting
                | HandoffPhase::Completed
                | HandoffPhase::Failed
                | HandoffPhase::Cancelled => {}
            }
        }
    }

    #[cfg(test)]
    pub fn on_turn_signal_with(
        &self,
        store: &Store,
        wait: &WaitState,
        session_id: &str,
        reply_body: Option<&str>,
    ) {
        self.process_turn_signal(store, wait, TurnSignal {
            sequence: self.next_signal.fetch_add(1, Ordering::SeqCst),
            session_id: session_id.to_owned(),
            body: reply_body.map(str::to_owned),
        });
    }

    fn process_turn_signal(&self, store: &Store, wait: &WaitState, signal: TurnSignal) {
        let session_id = signal.session_id.as_str();
        let active = match self.with_repo(|repo| repo.list_active()) {
            Ok(list) => list,
            Err(err) => {
                eprintln!("[handoff] on_turn_signal list_active failed: {err}");
                return;
            }
        };
        for record in active {
            if record.source_id == session_id && record.phase == HandoffPhase::Exporting
                && record.summary_path.is_some()
            {
                // A fast reply can arrive before the platform call returns.
                self.enqueue_signal(signal);
                return;
            }
            if record.source_id == session_id && record.phase == HandoffPhase::SummaryRequested {
                if signal.sequence >= record.summary_min_signal {
                    let _ = self.check_summary_progress(store, wait, record, signal.body.as_deref(), true);
                }
            } else if record.target_id == session_id
                && matches!(record.phase, HandoffPhase::WaitingTarget | HandoffPhase::SummaryReady)
            {
                let _ = self.attempt_deliver(store, wait, record);
            }
        }
    }
}

pub fn attach(app: AppHandle) {
    let runtime = app.state::<Arc<Runtime>>().inner().clone();
    runtime.set_backend(Arc::new(LiveDeliveryBackend::new(app.clone())));
    if APP.set(app.clone()).is_err() {
        return;
    }
    let worker_runtime = runtime.clone();
    let _ = std::thread::Builder::new()
        .name("session-handoff".into())
        .spawn(move || loop {
            worker_runtime.wait_tick(Duration::from_secs(1));
            let store = app.state::<Store>();
            let wait = app.state::<WaitState>();
            worker_runtime.drain_signals_with(&store, &wait);
            worker_runtime.tick_with(&store, &wait);
        });
}

/// 当 MCP `waitRequest` 到达并落盘入队后调用（用于唤醒 `WaitingTarget` 和 `SummaryRequested`）。
pub fn on_wait_arrived(session_id: &str, body: &str) {
    let Some(app) = APP.get() else { return };
    let runtime = app.state::<Arc<Runtime>>();
    runtime.push_signal(session_id.to_string(), Some(body.to_string()));
}

/// 当原生客户端或 CLI 回合结束时调用（ChatGPT / Antigravity / Grok / Claude / Kiro / Grok Bot）。
pub fn on_native_turn_settled(session_id: &str, body: Option<&str>) {
    let Some(app) = APP.get() else { return };
    let runtime = app.state::<Arc<Runtime>>();
    runtime.push_signal(session_id.to_string(), body.map(str::to_string));
}

fn chatgpt_is_signed_out() -> bool {
    let quota = crate::quota::chatgpt_execution_identity();
    quota["accountId"].is_null()
        && quota["error"]
            .as_str()
            .is_some_and(|e| e.contains("未登录") || e.contains("登录已失效"))
}

pub fn handle_request(app: &AppHandle, body: Value, from_mobile: bool) -> Result<Value> {
    let runtime = app.state::<Arc<Runtime>>();
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    let op = body
        .get("op")
        .or_else(|| body.get("action"))
        .and_then(Value::as_str)
        .unwrap_or("status")
        .trim();

    let fallback_ws = crate::commands::workspace::active_workspace_path();
    let grok_account = crate::platforms::grok_bot::cached_signed_in_account();
    let bridge = app.state::<LingerBridge>();

    match op {
        "preview" => {
            let source_id = body
                .get("sourceId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少 sourceId".to_string())?;
            let target_id = body.get("targetId").and_then(Value::as_str);
            let target_mode = body
                .get("targetMode")
                .and_then(Value::as_str)
                .map(HandoffTargetMode::parse)
                .transpose()?;
            let target_create: Option<TargetCreateSpec> = match body.get("targetCreate") {
                Some(v) if !v.is_null() => {
                    Some(serde_json::from_value(v.clone()).map_err(|e| format!("新建目标参数无效：{e}"))?)
                }
                _ => None,
            };
            let mode = body
                .get("mode")
                .and_then(Value::as_str)
                .map(HandoffMode::parse)
                .transpose()?;
            let export_dir = body.get("exportDir").and_then(Value::as_str);
            let mut create_env = CreateEnvironment::from_live(&store, &bridge);
            create_env.probe_grok_login(&store, false);
            let preview = runtime.preview_with_env(
                &store,
                &wait,
                source_id,
                target_id,
                target_mode,
                target_create,
                mode,
                export_dir,
                from_mobile,
                fallback_ws.as_deref(),
                chatgpt_is_signed_out(),
                grok_account.as_deref(),
                true,
                &create_env,
            )?;
            serde_json::to_value(preview).map_err(|e| e.to_string())
        }
        "start" => {
            let operation_id = body
                .get("operationId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| crate::store::gen_id("handoff-op"));
            let source_id = body
                .get("sourceId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少 sourceId".to_string())?;
            let target_create: Option<TargetCreateSpec> = match body.get("targetCreate") {
                Some(v) if !v.is_null() => {
                    Some(serde_json::from_value(v.clone()).map_err(|e| format!("新建目标参数无效：{e}"))?)
                }
                _ => None,
            };
            let target_mode = match body.get("targetMode").and_then(Value::as_str) {
                Some(raw) => HandoffTargetMode::parse(raw)?,
                None if target_create.is_some() => HandoffTargetMode::CreateNew,
                None => HandoffTargetMode::Existing,
            };
            let target_id = body
                .get("targetId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if target_mode == HandoffTargetMode::Existing && target_id.is_none() {
                return Err("缺少 targetId".to_string());
            }
            let mode_raw = body
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("native_archive");
            let mode = HandoffMode::parse(mode_raw)?;
            let export_dir = body.get("exportDir").and_then(Value::as_str);
            let mut create_env = CreateEnvironment::from_live(&store, &bridge);
            if target_mode == HandoffTargetMode::CreateNew && target_create.as_ref()
                .is_some_and(|spec| spec.engine.trim().eq_ignore_ascii_case("grok"))
            {
                create_env.probe_grok_login(&store, true);
            }
            let (handoff, created) = runtime.start_with_create(
                &store,
                &wait,
                &operation_id,
                source_id,
                target_mode,
                target_id,
                target_create,
                mode,
                export_dir,
                from_mobile,
                fallback_ws.as_deref(),
                chatgpt_is_signed_out(),
                grok_account.as_deref(),
                true,
                &create_env,
            )?;
            Ok(json!({
                "ok": true,
                "created": created,
                "handoff": handoff,
            }))
        }
        "compose_models" => {
            let engine = body
                .get("engine")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let transport = body.get("transport").and_then(Value::as_str);
            let workspace = body
                .get("workspace")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            match engine.as_str() {
                "chatgpt" => {
                    let tr = crate::platforms::chatgpt_native::transport(transport)?;
                    crate::platforms::chatgpt_native::compose_models_for_transport(&store, tr)
                }
                "cursor" => Ok(crate::commands::cursor_compose_models_for_workspace(
                    &store, &bridge, workspace,
                )),
                "claude" | "kiro" | "kiro-ide" => {
                    let spec = crate::platforms::acp_cli::spec_for_engine(&engine)
                        .ok_or_else(|| "不支持此客户端".to_string())?;
                    Ok(crate::platforms::acp_cli::compose_models(spec, &store))
                }
                "antigravity" => crate::platforms::antigravity_desktop::models_for_account(&store, None),
                "grok" => Ok(crate::commands::grok_compose_models_for_accounts(&store)),
                "grok-bot" => Ok(json!({ "ok": true, "models": [], "modes": [] })),
                other => Err(format!("不支持查询此客户端的创建模型清单：{other}")),
            }
        }
        "status" => {
            let session_id = body.get("sessionId").and_then(Value::as_str);
            let handoff_id = body.get("handoffId").and_then(Value::as_str);
            let limit = body
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(30);
            let handoffs = runtime.with_repo(|repo| {
                if let Some(id) = handoff_id.filter(|s| !s.trim().is_empty()) {
                    Ok(repo.get(id)?.into_iter().collect())
                } else {
                    repo.list(session_id, limit)
                }
            })?;
            let events = if let Some(id) = handoff_id.filter(|s| !s.trim().is_empty()) {
                Some(runtime.with_repo(|repo| repo.events(id, 50))?)
            } else {
                None
            };
            let active_count = handoffs.iter().filter(|h| h.phase.is_active()).count();
            Ok(json!({
                "ok": true,
                "available": true,
                "handoffs": handoffs,
                "activeCount": active_count,
                "events": events,
            }))
        }
        "reconcile" => {
            let handoff_id = body
                .get("handoffId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少 handoffId".to_string())?;
            let operation_id = body.get("operationId").and_then(Value::as_str);
            let expected_revision = body.get("expectedRevision").and_then(Value::as_u64);
            let confirm_action = body.get("confirmAction").and_then(Value::as_str);
            let outcome = runtime.reconcile_with(
                &store,
                &wait,
                handoff_id,
                operation_id,
                expected_revision,
                confirm_action,
            )?;
            serde_json::to_value(outcome).map_err(|e| e.to_string())
        }
        "cancel" => {
            let handoff_id = body
                .get("handoffId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少 handoffId".to_string())?;
            let operation_id = body.get("operationId").and_then(Value::as_str);
            let expected_revision = body.get("expectedRevision").and_then(Value::as_u64);
            let force = body.get("force").and_then(Value::as_bool).unwrap_or(false);
            let handoff = runtime.cancel_with(handoff_id, operation_id, expected_revision, force)?;
            Ok(json!({ "ok": true, "handoff": handoff }))
        }
        "write_rules" => {
            let workspace = body
                .get("workspace")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少 workspace".to_string())?;
            let written = crate::commands::workspace::write_rules_for_workspace(workspace)?;
            crate::bridge::request_state_push();
            Ok(json!({
                "ok": true,
                "path": normalize_path_str(&written.to_string_lossy()),
            }))
        }
        "migrate_legacy" => {
            let raw_items = body
                .get("items")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            let items: Vec<LegacyRestoreItem> = serde_json::from_value(raw_items)
                .map_err(|e| format!("旧转移队列格式无效：{e}"))?;
            runtime.migrate_legacy_with(&store, &wait, items)
        }
        other => Err(format!("不支持的转移操作：{other}")),
    }
}

#[cfg(test)]
mod dispatch_safety {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    // This backend never inserts or mutates a real target. A bad create result
    // and a late receipt must both stop a further platform submission.
    struct Probe {
        created_id: &'static str,
        sends: AtomicUsize,
        closes: AtomicUsize,
    }

    impl DeliveryBackend for Probe {
        fn create_target_session(
            &self,
            _: &Store,
            _: &WaitState,
            spec: &TargetCreateSpec,
        ) -> Result<CreatedTarget> {
            Ok(CreatedTarget {
                session_id: self.created_id.into(),
                title: "目标".into(),
                engine: spec.engine.clone(),
                workspace: spec.workspace.clone(),
            })
        }

        fn send_message(&self, _: &Store, _: &WaitState, _: &str, _: &str, _: &str) -> DeliveryOutcome {
            self.sends.fetch_add(1, Ordering::SeqCst);
            DeliveryOutcome::Unknown("未确认".into())
        }

        fn reconcile_delivery(&self, _: &Store, _: &WaitState, _: &str, _: &str, _: &str) -> ReconcileCheck {
            ReconcileCheck::ConfirmedSent {
                detail: "迟到的回执".into(),
                raw: None,
            }
        }

        fn close_source(&self, _: &Store, _: &WaitState, _: &HandoffRecord) -> Result<()> {
            self.closes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn fixture(dir: &Path, created_id: &'static str) -> (Store, Runtime, Arc<Probe>) {
        let store = Store::load(dir.join("data"));
        store
            .mutate_sessions(|data| {
                for id in ["chatgpt-source", "chatgpt-target"] {
                    data.sessions.push(
                        serde_json::from_value(json!({
                            "id": id, "title": id, "platform": "chatgpt"
                        }))
                        .unwrap(),
                    );
                }
            })
            .unwrap();
        store
            .op_append_message("chatgpt-source", "user".into(), "测试消息".into(), true)
            .unwrap();
        let runtime = Runtime::open(dir);
        let probe = Arc::new(Probe {
            created_id,
            sends: 0.into(),
            closes: 0.into(),
        });
        runtime.set_backend(probe.clone());
        (store, runtime, probe)
    }

    #[test]
    fn invalid_new_target_does_not_resume_dispatch() {
        for id in ["", "chatgpt-source"] {
            let dir = tempfile::tempdir().unwrap();
            let (store, runtime, probe) = fixture(dir.path(), id);
            let workspace = normalize_path_str(&dir.path().to_string_lossy());
            let spec = TargetCreateSpec {
                engine: "antigravity".into(),
                workspace: Some(workspace.clone()),
                ..Default::default()
            };
            let result = runtime.start_with_create(
                &store,
                &WaitState::default(),
                "bad-create",
                "chatgpt-source",
                HandoffTargetMode::CreateNew,
                None,
                Some(spec),
                HandoffMode::ContextFile,
                Some(&workspace),
                false,
                None,
                false,
                None,
                false,
                &CreateEnvironment::default(),
            );
            assert!(result.is_err());
            let saved = runtime
                .with_repo(|repo| repo.get_by_operation("bad-create"))
                .unwrap()
                .unwrap();
            assert_eq!(saved.phase, HandoffPhase::Failed);
            assert!(saved.target_create_failed && !saved.source_closed && saved.target_id.is_empty());
            assert_eq!(probe.sends.load(Ordering::SeqCst), 0);
            assert_eq!(probe.closes.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn late_receipt_wins_over_an_explicit_retry() {
        let dir = tempfile::tempdir().unwrap();
        let (store, runtime, probe) = fixture(dir.path(), "");
        let wait = WaitState::default();
        let (record, _) = runtime
            .start_with(
                &store,
                &wait,
                "late",
                "chatgpt-source",
                "chatgpt-target",
                HandoffMode::ContextFile,
                Some(&dir.path().to_string_lossy()),
                false,
                None,
                false,
                None,
                false,
            )
            .unwrap();
        assert_eq!(record.phase, HandoffPhase::DeliveryUnknown);
        for _ in 0..2 {
            let result = runtime
                .reconcile_with(
                    &store,
                    &wait,
                    &record.id,
                    Some("checked"),
                    Some(record.revision),
                    Some("retry_send"),
                )
                .unwrap();
            assert_eq!(result.handoff.phase, HandoffPhase::Completed);
            assert_eq!(result.handoff.current_delivery_id(), record.current_delivery_id());
        }
        assert_eq!(probe.sends.load(Ordering::SeqCst), 1);
        assert_eq!(probe.closes.load(Ordering::SeqCst), 1);
    }
}
