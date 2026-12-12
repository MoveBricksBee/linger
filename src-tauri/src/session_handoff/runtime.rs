use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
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
                let _ = store.op_rename(&record.target_id, base.to_string());
            }
            let marked = format!("{base}（已转移）");
            if trimmed != marked {
                let _ = store.op_rename(&record.source_id, marked);
            }
        }
    }

    // 2. 决策 2：像现在一样关掉源会话挂起的等待（若存在），不强杀正在运行的原生回合。
    if !wait.pending_request_ids(&record.source_id).is_empty() {
        wait.clear_session(&record.source_id, true);
    }

    // 3. 记录转移标记，并停用源会话的旧固定自动回复，避免后续继续往源会话自动投递。
    let now = crate::store::now_ms();
    let _ = store.mutate_sessions(|sessions| {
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
        }
    });
    let _ = store.mutate_settings(|settings| {
        if let Some(busy_auto) = settings.extra.get_mut("busyAuto").and_then(Value::as_object_mut) {
            if let Some(sessions) = busy_auto.get_mut("sessions").and_then(Value::as_object_mut) {
                if let Some(entry) = sessions.get_mut(&record.source_id).and_then(Value::as_object_mut) {
                    entry.insert("enabled".into(), Value::Bool(false));
                }
            }
        }
    });
    crate::bridge::request_state_push();
    Ok(())
}

fn check_local_message_sent(store: &Store, session_id: &str, delivery_id: &str, expected: &str) -> bool {
    let needle = expected.trim();
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .is_some_and(|session| {
                session.messages.iter().rev().take(12).any(|msg| {
                    if msg.role != "user" {
                        return false;
                    }
                    let id_hit = msg
                        .extra
                        .get("deliveryId")
                        .or_else(|| msg.extra.get("chatgptNativeDeliveryId"))
                        .and_then(Value::as_str)
                        == Some(delivery_id);
                    id_hit || (!needle.is_empty() && msg.body.trim() == needle)
                })
            })
    })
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
        expected_text: &str,
    ) -> ReconcileCheck {
        let raw = crate::commands::read_reply_delivery_status(store, wait, session_id, delivery_id);
        if let Some(ref receipt) = raw {
            let status = receipt
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("");
            let delivered = receipt.get("delivered").and_then(Value::as_bool);
            let unknown = receipt.get("deliveryUnknown").and_then(Value::as_bool) == Some(true);
            if delivered == Some(true)
                || matches!(status, "accepted" | "delivered" | "sent" | "completed")
            {
                return ReconcileCheck::ConfirmedSent {
                    detail: "已通过客户端回执确认投递成功".into(),
                    raw,
                };
            }
            if !unknown
                && (delivered == Some(false)
                    || receipt.get("notSent").and_then(Value::as_bool) == Some(true)
                    || matches!(status, "not_sent" | "rejected" | "failed" | "cancelled"))
            {
                return ReconcileCheck::ConfirmedNotSent {
                    detail: receipt
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("客户端回执确认该消息未发出")
                        .to_string(),
                    raw,
                };
            }
        }
        if check_local_message_sent(store, session_id, delivery_id, expected_text) {
            return ReconcileCheck::ConfirmedSent {
                detail: "本地会话记录已确认包含本次交接消息".into(),
                raw,
            };
        }
        ReconcileCheck::StillUnknown {
            detail: raw
                .as_ref()
                .and_then(|v| v.get("error").and_then(Value::as_str))
                .unwrap_or("暂无法从客户端回执确认是否送达，请查看目标会话后手动确认")
                .to_string(),
            raw,
        }
    }

    fn close_source(&self, store: &Store, wait: &WaitState, record: &HandoffRecord) -> Result<()> {
        close_source_default(store, wait, record)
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

pub struct Runtime {
    repo: Mutex<Result<Repository>>,
    directory: PathBuf,
    wake_lock: Mutex<bool>,
    wake: Condvar,
    signals: Mutex<VecDeque<(String, Option<String>)>>,
    dispatch_lock: Mutex<()>,
    backend: Mutex<Option<Arc<dyn DeliveryBackend>>>,
    summary_timeout_ms: Mutex<i64>,
}

impl Runtime {
    pub fn open(directory: &Path) -> Self {
        let repo = Repository::open(&directory.join("session_handoff.db"));
        Self {
            repo: Mutex::new(repo),
            directory: directory.to_owned(),
            wake_lock: Mutex::new(false),
            wake: Condvar::new(),
            signals: Mutex::new(VecDeque::new()),
            dispatch_lock: Mutex::new(()),
            backend: Mutex::new(None),
            summary_timeout_ms: Mutex::new(SUMMARY_TIMEOUT_MS),
        }
    }

    pub fn push_signal(&self, session_id: String, body: Option<String>) {
        if let Ok(mut queue) = self.signals.lock() {
            if queue.len() >= 256 {
                queue.pop_front();
            }
            queue.push_back((session_id, body));
        }
        self.notify_worker();
    }

    pub fn drain_signals_with(&self, store: &Store, wait: &WaitState) {
        let batch: Vec<(String, Option<String>)> = {
            let mut queue = self.signals.lock().unwrap_or_else(|e| e.into_inner());
            queue.drain(..).collect()
        };
        for (session_id, body) in batch {
            self.on_turn_signal_with(store, wait, &session_id, body.as_deref());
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
        let selected_mode = mode
            .filter(|m| modes.iter().any(|item| item.mode == *m))
            .unwrap_or_else(|| {
                modes
                    .iter()
                    .find(|m| m.available && m.recommended)
                    .or_else(|| modes.iter().find(|m| m.available))
                    .map(|m| m.mode)
                    .unwrap_or(HandoffMode::NativeArchive)
            });

        let groups = build_target_groups(&ctx, &sessions, source_id);
        let selected_target = target_id
            .filter(|id| !id.trim().is_empty())
            .and_then(|id| {
                groups
                    .iter()
                    .flat_map(|g| g.sessions.iter())
                    .find(|t| t.id == id)
                    .cloned()
            });

        let mut preview_prompt = String::new();
        let mut summary_prompt_preview = None;
        let mut delivery_format = None;
        let mut delivery_badge = None;
        let mut inline_char_count = None;
        let mut inline_chunk_count = 0usize;
        let mut inline_recommend_summary = false;
        let mut rules_path = None;

        if selected_mode == HandoffMode::ContextFileSummarize {
            summary_prompt_preview = Some(build_summary_prompt(
                &source_caps,
                source_caps.summary_via_file.then_some("（确认后替换为固定目录下 Linger-摘要-….md 的绝对路径）"),
            ));
        }

        if let Some(ref target) = selected_target {
            delivery_format = Some(target.delivery_format);
            rules_path = target.rules_path.clone();

            // 预估内联正文大小（快速基于本地消息估算，不扫大库）
            let estimated_inline = if target.delivery_format == DeliveryFormat::Inline {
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
                target_caps: &target.capabilities,
                rules_path: target.rules_path.as_deref(),
                delivery_format: target.delivery_format,
                context_path: Some(placeholder_path),
                inline_content: estimated_inline.as_deref(),
            });

            inline_char_count = built.total_inline_chars;
            inline_chunk_count = built.chunks.len();
            inline_recommend_summary = built.recommend_summary;
            delivery_badge = Some(match target.delivery_format {
                DeliveryFormat::FileRef => "文件引用".into(),
                DeliveryFormat::Inline if built.chunks.len() > 1 => {
                    format!("已内联（约分 {} 段，建议改用「先摘要」）", built.chunks.len())
                }
                DeliveryFormat::Inline => "已内联".into(),
            });
            preview_prompt = built.chunks.into_iter().next().unwrap_or_default();
        }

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
        let operation_id = operation_id.trim();
        if operation_id.is_empty() {
            return Err("缺少稳定的 operationId".into());
        }
        // 幂等回放直接返回已有记录，不重复校验/写文件/发消息。
        if let Some(existing) = self.with_repo(|repo| repo.get_by_operation(operation_id))? {
            return Ok((existing, false));
        }

        if source_id.trim().is_empty() || target_id.trim().is_empty() {
            return Err("缺少源会话或目标会话".into());
        }
        if source_id == target_id {
            return Err("源会话和目标会话不能相同".into());
        }

        let sessions = store.read(|d| d.sessions.sessions.clone());
        let source = sessions
            .iter()
            .find(|s| s.id == source_id)
            .ok_or_else(|| format!("源会话不存在：{source_id}"))?;
        let target = sessions
            .iter()
            .find(|s| s.id == target_id)
            .ok_or_else(|| format!("目标会话不存在：{target_id}"))?;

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
        let target_info = evaluate_target(&ctx, target);
        if !target_info.available {
            return Err(format!(
                "目标会话不可用：{}",
                target_info
                    .unavailable_reason
                    .unwrap_or_else(|| "未知原因".into())
            ));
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

        // 决策 3：始终写入固定导出目录（若桌面未设且未选，需要一个有效目录；手机端自动回退 app_data/handoff-exports）。
        let dir_str = export_dir.ok_or_else(|| {
            "请先选择或配置上下文导出目录后再开始转移".to_string()
        })?;
        let dir_path = PathBuf::from(&dir_str);

        let handoff_id = crate::store::gen_id("handoff");
        let now = crate::store::now_ms();
        let mut record = HandoffRecord {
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
            target_id: target.id.clone(),
            target_title: target_info.title.clone(),
            target_engine: target_info.engine.clone(),
            target_workspace: target_info.workspace.clone(),
            mode,
            phase: HandoffPhase::Prepared,
            delivery_format: target_info.delivery_format,
            delivery_id: format!("handoff:{handoff_id}"),
            summary_delivery_id: (mode == HandoffMode::ContextFileSummarize)
                .then(|| format!("handoff-summary:{handoff_id}")),
            export_dir: Some(dir_str.clone()),
            archive_path: None,
            archive_sha256: None,
            summary_path: None,
            summary_placeholder_sha256: None,
            summary_via_file: source_caps.summary_via_file,
            transcript_source: None,
            transcript_segment_count: 0,
            rules_path: target_info.rules_path.clone(),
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
                record.summary_path = Some(summary_path.clone());
                record.summary_placeholder_sha256 = Some(placeholder_sha);
                let prompt = build_summary_prompt(
                    &source_caps,
                    source_caps.summary_via_file.then_some(summary_path.as_str()),
                );
                let summary_delivery_id = record
                    .summary_delivery_id
                    .clone()
                    .unwrap_or_else(|| format!("handoff-summary:{}", record.id));
                let send_result = self.backend().map(|b| {
                    b.send_message(store, wait, &record.source_id, &prompt, &summary_delivery_id)
                });
                match send_result {
                    Some(DeliveryOutcome::Accepted) => {
                        let rev = record.revision;
                        record.phase = HandoffPhase::SummaryRequested;
                        record.summary_requested_at = Some(crate::store::now_ms());
                        record.status_message = if source_caps.summary_via_file {
                            "已发送摘要指令，等待源会话写入摘要文件并完成本轮".into()
                        } else {
                            "已发送摘要指令，等待源会话回复总结报告".into()
                        };
                        record = self.with_repo(|repo| {
                            repo.update(rev, &mut record, Some("summary_requested"), "")
                        })?;
                    }
                    Some(DeliveryOutcome::TargetBusyOrOffline(note)) => {
                        let rev = record.revision;
                        record.phase = HandoffPhase::SummaryRequested;
                        record.summary_requested_at = Some(crate::store::now_ms());
                        // 记录尚未真正发出，由 worker 在源会话空闲后补发摘要提示。
                        record.error = Some(format!("pending_summary_send:{note}"));
                        record.status_message = format!("等待源会话就绪后发送摘要指令：{note}");
                        record = self.with_repo(|repo| {
                            repo.update(rev, &mut record, Some("summary_queued"), "")
                        })?;
                    }
                    Some(DeliveryOutcome::Unknown(err)) => {
                        let rev = record.revision;
                        record.phase = HandoffPhase::SummaryNeedsConfirm;
                        record.summary_requested_at = Some(crate::store::now_ms());
                        record.error = Some(err.clone());
                        record.status_message = format!("摘要指令发送结果待核对：{err}");
                        record = self.with_repo(|repo| {
                            repo.update(rev, &mut record, Some("summary_unknown"), &err)
                        })?;
                    }
                    Some(DeliveryOutcome::Rejected(err)) => {
                        let failed = self.mark_failed(&mut record, format!("发送摘要指令失败：{err}"))?;
                        return Err(failed.error.unwrap_or(err));
                    }
                    None => {
                        let rev = record.revision;
                        record.phase = HandoffPhase::SummaryRequested;
                        record.summary_requested_at = Some(crate::store::now_ms());
                        record.status_message = "已准备摘要任务，等待后台执行".into();
                        record = self.with_repo(|repo| {
                            repo.update(rev, &mut record, Some("summary_requested"), "")
                        })?;
                    }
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
                let built = build_target_prompts(TargetPromptInput {
                    mode,
                    source_label: &source_caps.label,
                    source_title: &record.source_title,
                    source_workspace: record.source_workspace.as_deref(),
                    target_caps: &target_info.capabilities,
                    rules_path: record.rules_path.as_deref(),
                    delivery_format: record.delivery_format,
                    context_path: Some(&archive_path),
                    inline_content: (record.delivery_format == DeliveryFormat::Inline)
                        .then_some(exported.markdown.as_str()),
                });
                let rev = record.revision;
                record.archive_path = Some(archive_path);
                record.archive_sha256 = Some(file_sha);
                record.transcript_source = Some(exported.source_kind.clone());
                record.transcript_segment_count = exported.segment_count;
                record.chunks = built.chunks;
                record.chunk_index = 0;
                record.phase = HandoffPhase::WaitingTarget;
                record.status_message = format!(
                    "已导出 {}（{} 段），正在投递至目标会话",
                    exported.source_kind, exported.segment_count
                );
                record = self.with_repo(|repo| {
                    repo.update(rev, &mut record, Some("exported"), "")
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
        mut record: HandoffRecord,
    ) -> Result<HandoffRecord> {
        let _guard = self.dispatch_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(backend) = self.backend() else {
            return Ok(record);
        };
        // 重新从数据库读最新版本，避免并发触发导致重复投递。
        let Some(latest) = self.with_repo(|repo| repo.get(&record.id))? else {
            return Ok(record);
        };
        record = latest;
        if !matches!(
            record.phase,
            HandoffPhase::WaitingTarget | HandoffPhase::SummaryReady | HandoffPhase::Delivering
        ) {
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
                    record.chunk_index += 1;
                    record.phase = HandoffPhase::WaitingTarget;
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
                record.status_message = note.clone();
                record = self.with_repo(|repo| {
                    repo.update(rev, &mut record, Some("waiting_target"), &note)
                })?;
                backend.emit_changed(&record);
                Ok(record)
            }
            DeliveryOutcome::Unknown(err) => {
                let rev = record.revision;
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

        if let Some(backend) = self.backend() {
            if let Err(err) = backend.close_source(store, wait, &record) {
                eprintln!("[handoff] close_source warning id={}: {err}", record.id);
            }
        }
        let rev = record.revision;
        record.source_closed = true;
        record.phase = HandoffPhase::Completed;
        record.status_message = format!("已完成转移至「{}」", record.target_title);
        record = self.with_repo(|repo| {
            repo.update(rev, &mut record, Some("completed"), "")
        })?;
        if let Some(backend) = self.backend() {
            backend.emit_changed(&record);
        }
        Ok(record)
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

        // 如果摘要指令当初因为源会话忙碌尚未发出，先尝试补发。
        if record
            .error
            .as_deref()
            .is_some_and(|e| e.starts_with("pending_summary_send:"))
        {
            if !wait.is_replying(&record.source_id)
                || !wait.pending_request_ids(&record.source_id).is_empty()
            {
                let source = store.read(|d| {
                    d.sessions
                        .sessions
                        .iter()
                        .find(|s| s.id == record.source_id)
                        .cloned()
                });
                if let (Some(source), Some(backend)) = (source, self.backend()) {
                    let source_caps = capabilities_for_session(&source);
                    let prompt = build_summary_prompt(
                        &source_caps,
                        source_caps
                            .summary_via_file
                            .then(|| record.summary_path.as_deref())
                            .flatten(),
                    );
                    let summary_delivery_id = record
                        .summary_delivery_id
                        .clone()
                        .unwrap_or_else(|| format!("handoff-summary:{}", record.id));
                    match backend.send_message(
                        store,
                        wait,
                        &record.source_id,
                        &prompt,
                        &summary_delivery_id,
                    ) {
                        DeliveryOutcome::Accepted => {
                            let rev = record.revision;
                            record.error = None;
                            record.summary_requested_at = Some(crate::store::now_ms());
                            record.status_message = "已发送摘要指令，等待源会话撰写摘要".into();
                            record = self.with_repo(|repo| {
                                repo.update(rev, &mut record, Some("summary_sent"), "")
                            })?;
                            backend.emit_changed(&record);
                            return Ok(record);
                        }
                        DeliveryOutcome::Unknown(err) => {
                            let rev = record.revision;
                            record.phase = HandoffPhase::SummaryNeedsConfirm;
                            record.error = Some(err.clone());
                            record.status_message = format!("摘要指令结果未知，请确认：{err}");
                            record = self.with_repo(|repo| {
                                repo.update(rev, &mut record, Some("summary_unknown"), &err)
                            })?;
                            backend.emit_changed(&record);
                            return Ok(record);
                        }
                        DeliveryOutcome::Rejected(err) => {
                            return self.mark_failed(&mut record, format!("补发摘要指令失败：{err}"));
                        }
                        DeliveryOutcome::TargetBusyOrOffline(_) => return Ok(record),
                    }
                }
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
                    if let Some(ref path) = record.summary_path {
                        let _ = fs::write(path, &sanitized);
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
        record.archive_path = record.summary_path.clone();
        record.archive_sha256 = Some(summary_sha);
        record.transcript_source = Some("源会话结构化摘要".into());
        record.transcript_segment_count = 1;
        record.chunks = built.chunks;
        record.chunk_index = 0;
        record.phase = HandoffPhase::SummaryReady;
        record.error = None;
        record.status_message = "摘要文件已校验通过，准备投递至目标会话".into();
        record = self.with_repo(|repo| {
            repo.update(rev, &mut record, Some("summary_ready"), "")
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
            if let Some(op) = operation_id.map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(existing) = self.with_repo(|repo| repo.get_by_operation(op))? {
                    return Ok(ReconcileOutcome {
                        handoff: existing,
                        status: "replayed".into(),
                        detail: "操作已处理（幂等回放）".into(),
                        raw_receipt: None,
                    });
                }
            }
            match action {
                "confirm_summary_ready" => {
                    if !matches!(
                        record.phase,
                        HandoffPhase::SummaryRequested | HandoffPhase::SummaryNeedsConfirm
                    ) {
                        return Err("当前阶段无需确认摘要".into());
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
                    let content = fs::read_to_string(&summary_path)
                        .ok()
                        .filter(|s| {
                            let sha = sha256_hex(s.as_bytes());
                            !s.trim().is_empty()
                                && record.summary_placeholder_sha256.as_deref() != Some(sha.as_str())
                        })
                        .or_else(|| {
                            // 兜底：若源会话直接回复了摘要但未改写文件，抓取最近一条助手回复
                            store.read(|d| {
                                let src = d.sessions.sessions.iter().find(|s| s.id == record.source_id)?;
                                src.messages
                                    .iter()
                                    .rev()
                                    .find(|m| m.role == "assistant" && !m.body.trim().is_empty())
                                    .map(|m| sanitize_text(&m.body))
                            })
                        })
                        .ok_or_else(|| "尚未检测到有效摘要内容（文件仍为占位且未收到助手回复）".to_string())?;
                    let _ = fs::write(&summary_path, &content);
                    let sha = sha256_hex(content.as_bytes());
                    let (mut next, changed) = self.with_repo(|repo| {
                        repo.apply_idempotent_action(
                            operation_id,
                            handoff_id,
                            "confirm_summary_ready",
                            expected_revision,
                            |rec| {
                                rec.phase = HandoffPhase::SummaryReady;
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
                "mark_delivered" => {
                    if record.phase != HandoffPhase::DeliveryUnknown {
                        return Err("只有投递结果未知的任务可以手动标记已送达".into());
                    }
                    let (next, changed) = self.with_repo(|repo| {
                        repo.apply_idempotent_action(
                            operation_id,
                            handoff_id,
                            "manual_mark_delivered",
                            expected_revision,
                            |rec| {
                                rec.error = None;
                                rec.status_message = "用户已核对确认目标会话已收到".into();
                                Ok("用户核对确认已送达".into())
                            },
                        )
                    })?;
                    let final_rec = if changed {
                        if next.chunk_index + 1 < next.chunks.len() {
                            let mut adv = next;
                            let rev = adv.revision;
                            adv.chunk_index += 1;
                            adv.phase = HandoffPhase::WaitingTarget;
                            adv = self.with_repo(|repo| {
                                repo.update(rev, &mut adv, Some("chunk_confirmed"), "继续发送下一段")
                            })?;
                            self.attempt_deliver(store, wait, adv)?
                        } else {
                            self.finalize_delivered(store, wait, next)?
                        }
                    } else {
                        next
                    };
                    return Ok(ReconcileOutcome {
                        handoff: final_rec,
                        status: "confirmed_sent".into(),
                        detail: "已按人工核对结果完成收尾".into(),
                        raw_receipt: None,
                    });
                }
                "retry_send" => {
                    if record.phase != HandoffPhase::DeliveryUnknown {
                        return Err("只有核对后的未知投递允许显式重试".into());
                    }
                    let (next, changed) = self.with_repo(|repo| {
                        repo.apply_idempotent_action(
                            operation_id,
                            handoff_id,
                            "manual_retry_send",
                            expected_revision,
                            |rec| {
                                rec.phase = HandoffPhase::WaitingTarget;
                                rec.error = None;
                                rec.status_message = "用户确认未送达，重新投递中".into();
                                Ok("用户确认目标未收到，发起重试".into())
                            },
                        )
                    })?;
                    let final_rec = if changed {
                        self.attempt_deliver(store, wait, next)?
                    } else {
                        next
                    };
                    return Ok(ReconcileOutcome {
                        handoff: final_rec,
                        status: "retried".into(),
                        detail: "已重新发起投递".into(),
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
                    adv.chunk_index += 1;
                    adv.phase = HandoffPhase::WaitingTarget;
                    adv.error = None;
                    adv.status_message = format!("{detail}，继续发送下一段");
                    adv = self.with_repo(|repo| {
                        repo.update(rev, &mut adv, Some("reconcile_sent"), &detail)
                    })?;
                    self.attempt_deliver(store, wait, adv)?
                } else {
                    self.finalize_delivered(store, wait, record)?
                };
                Ok(ReconcileOutcome {
                    handoff: final_rec,
                    status: "confirmed_sent".into(),
                    detail,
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
                    handoff: delivered,
                    status: "confirmed_not_sent".into(),
                    detail,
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
                    if rec.phase.is_terminal() {
                        return Ok("任务已结束".into());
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
        for item in items {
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
                summary_delivery_id: None,
                export_dir: None,
                archive_path: None,
                archive_sha256: None,
                summary_path: None,
                summary_placeholder_sha256: None,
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
            migrated.push(saved);
        }
        self.notify_worker();
        Ok(json!({
            "ok": true,
            "migrated": migrated,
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
                    // 目标空闲或有等待时再尝试投递
                    let has_wait = !wait.pending_request_ids(&record.target_id).is_empty()
                        && !wait.only_parked_waits(&record.target_id);
                    if has_wait || !wait.is_replying(&record.target_id) {
                        let _ = self.attempt_deliver(store, wait, record);
                    }
                }
                HandoffPhase::Delivering => {
                    // 若进程在 Delivering 中途崩溃/重启，结果不可知：转为 DeliveryUnknown 等待核对，绝不自动重发！
                    let mut rec = record;
                    let rev = rec.revision;
                    rec.phase = HandoffPhase::DeliveryUnknown;
                    rec.status_message = "应用重启前投递尚未落定，请核对目标会话后继续".into();
                    let _ = self.with_repo(|repo| {
                        repo.update(rev, &mut rec, Some("restart_delivery_unknown"), "")
                    });
                }
                HandoffPhase::Delivered => {
                    let _ = self.finalize_delivered(store, wait, record);
                }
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

    pub fn on_turn_signal_with(
        &self,
        store: &Store,
        wait: &WaitState,
        session_id: &str,
        reply_body: Option<&str>,
    ) {
        let active = match self.with_repo(|repo| repo.list_active()) {
            Ok(list) => list,
            Err(err) => {
                eprintln!("[handoff] on_turn_signal list_active failed: {err}");
                return;
            }
        };
        for record in active {
            if record.source_id == session_id && record.phase == HandoffPhase::SummaryRequested {
                let _ = self.check_summary_progress(store, wait, record, reply_body, true);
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
    // 启动恢复：先将崩溃前停留在 Delivering 的任务收敛为 DeliveryUnknown，绝不自动重发。
    let _ = runtime.with_repo(|repo| {
        for mut record in repo.list_active()? {
            if record.phase == HandoffPhase::Delivering {
                let rev = record.revision;
                record.phase = HandoffPhase::DeliveryUnknown;
                record.status_message = "重启后发现未确认的投递，请先核对目标会话".into();
                let _ = repo.update(
                    rev,
                    &mut record,
                    Some("restart_delivery_unknown"),
                    "",
                );
            }
        }
        Ok(())
    });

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

    match op {
        "preview" => {
            let source_id = body
                .get("sourceId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少 sourceId".to_string())?;
            let target_id = body.get("targetId").and_then(Value::as_str);
            let mode = body
                .get("mode")
                .and_then(Value::as_str)
                .map(HandoffMode::parse)
                .transpose()?;
            let export_dir = body.get("exportDir").and_then(Value::as_str);
            let preview = runtime.preview_with(
                &store,
                &wait,
                source_id,
                target_id,
                mode,
                export_dir,
                from_mobile,
                fallback_ws.as_deref(),
                chatgpt_is_signed_out(),
                grok_account.as_deref(),
                true,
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
            let target_id = body
                .get("targetId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少 targetId".to_string())?;
            let mode_raw = body
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("native_archive");
            let mode = HandoffMode::parse(mode_raw)?;
            let export_dir = body.get("exportDir").and_then(Value::as_str);
            let (handoff, created) = runtime.start_with(
                &store,
                &wait,
                &operation_id,
                source_id,
                target_id,
                mode,
                export_dir,
                from_mobile,
                fallback_ws.as_deref(),
                chatgpt_is_signed_out(),
                grok_account.as_deref(),
                true,
            )?;
            Ok(json!({
                "ok": true,
                "created": created,
                "handoff": handoff,
            }))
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
