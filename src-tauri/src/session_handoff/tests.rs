use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde_json::{json, Value};

use super::capabilities::*;
use super::runtime::*;
use super::transcript::*;
use super::types::*;
use crate::store::{Message, Session, Store};
use crate::wait::{WaitRequest, WaitState};

mod reliability;

struct TestEnv {
    _dir: tempfile::TempDir,
    root: PathBuf,
    workspace_a: PathBuf,
    workspace_b: PathBuf,
    store: Store,
    wait: WaitState,
}

impl TestEnv {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let export_dir = root.join("exports");
        let workspace_a = root.join("proj-a");
        let workspace_b = root.join("proj-b");
        fs::create_dir_all(&export_dir).unwrap();
        fs::create_dir_all(&workspace_a).unwrap();
        fs::create_dir_all(&workspace_b).unwrap();
        let store = Store::load(root.join("data"));
        let _ = store.mutate_settings(|settings| {
            settings.extra.insert(
                "transferContextExportDir".into(),
                json!(normalize_path_str(&export_dir.to_string_lossy())),
            );
        });
        let wait = WaitState::default();
        Self {
            _dir: dir,
            root,
            workspace_a,
            workspace_b,
            store,
            wait,
        }
    }

    fn install_cursor_rules(&self, ws: &Path) -> PathBuf {
        crate::commands::workspace::write_rules_for_workspace(&ws.to_string_lossy()).unwrap()
    }

    fn add_session(&self, id: &str, title: &str, platform: Option<&str>, workspace: Option<&Path>, extra: Value, msgs: &[(&str, &str)]) {
        let mut extra_map = extra.as_object().cloned().unwrap_or_default();
        if let Some(p) = platform {
            extra_map.insert("platform".into(), json!(p));
        }
        let session = Session {
            id: id.into(),
            title: title.into(),
            pinned: false,
            pin_origin: None,
            workspace: workspace.map(|p| normalize_path_str(&p.to_string_lossy())),
            workspace_source: workspace.map(|_| "authoritative".into()),
            payload: None,
            messages: msgs
                .iter()
                .enumerate()
                .map(|(i, (role, body))| Message {
                    id: format!("m-{id}-{i}"),
                    role: (*role).into(),
                    ts: 1_700_000_000_000 + i as i64,
                    body: (*body).into(),
                    extra: Default::default(),
                })
                .collect(),
            title_provisional: false,
            seed_pending_since: None,
            extra: extra_map,
        };
        self.store
            .mutate_sessions(|data| {
                data.sessions.retain(|s| s.id != id);
                data.sessions.push(session);
            })
            .unwrap();
    }

    fn enqueue_wait(&self, session_id: &str) {
        let req = WaitRequest {
            execution_report: None,
            decision: None,
            request_id: format!("req-{session_id}"),
            session_id: session_id.into(),
            composer_id: None,
            message: "ready".into(),
            prompt: "ready".into(),
            title: None,
            followups: vec![],
            images: vec![],
            deadline_ms: crate::store::now_ms() + 60_000,
            progress_total_ms: 60_000,
            mcp_client: None,
            grok_session_id: None,
            tool_call_id: None,
        };
        self.wait.enqueue_in_workspace(req, None, None, None);
    }
}

#[derive(Default)]
struct FakeBackend {
    sends: Mutex<Vec<(String, String, String)>>,
    outcomes: Mutex<VecDeque<DeliveryOutcome>>,
    reconciles: Mutex<VecDeque<ReconcileCheck>>,
    closed: Mutex<Vec<String>>,
    close_error: Mutex<Option<String>>,
    created_specs: Mutex<Vec<TargetCreateSpec>>,
    create_outcomes: Mutex<VecDeque<Result<CreatedTarget>>>,
    next_created_seq: Mutex<usize>,
}

impl FakeBackend {
    fn new(outcomes: Vec<DeliveryOutcome>) -> Arc<Self> {
        Arc::new(Self {
            sends: Mutex::new(Vec::new()),
            outcomes: Mutex::new(outcomes.into()),
            reconciles: Mutex::new(VecDeque::new()),
            closed: Mutex::new(Vec::new()),
            close_error: Mutex::new(None),
            created_specs: Mutex::new(Vec::new()),
            create_outcomes: Mutex::new(VecDeque::new()),
            next_created_seq: Mutex::new(1),
        })
    }

    fn push_create_outcome(&self, outcome: Result<CreatedTarget>) {
        self.create_outcomes.lock().unwrap().push_back(outcome);
    }

    fn created_specs(&self) -> Vec<TargetCreateSpec> {
        self.created_specs.lock().unwrap().clone()
    }

    fn push_reconcile(&self, check: ReconcileCheck) {
        self.reconciles.lock().unwrap().push_back(check);
    }

    fn sends(&self) -> Vec<(String, String, String)> {
        self.sends.lock().unwrap().clone()
    }
}

impl DeliveryBackend for FakeBackend {
    fn send_message(
        &self,
        store: &Store,
        _wait: &WaitState,
        session_id: &str,
        text: &str,
        delivery_id: &str,
    ) -> DeliveryOutcome {
        self.sends.lock().unwrap().push((
            session_id.to_string(),
            delivery_id.to_string(),
            text.to_string(),
        ));
        let outcome = self
            .outcomes
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(DeliveryOutcome::Accepted);
        if outcome == DeliveryOutcome::Accepted {
            let _ = store.op_append_message(session_id, "user".into(), text.to_string(), true);
        }
        outcome
    }

    fn reconcile_delivery(
        &self,
        _store: &Store,
        _wait: &WaitState,
        _session_id: &str,
        _delivery_id: &str,
        _expected_text: &str,
    ) -> ReconcileCheck {
        self.reconciles
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(ReconcileCheck::StillUnknown {
                detail: "unknown".into(),
                raw: None,
            })
    }

    fn close_source(&self, store: &Store, wait: &WaitState, record: &HandoffRecord) -> Result<()> {
        self.closed.lock().unwrap().push(record.source_id.clone());
        if let Some(err) = self.close_error.lock().unwrap().clone() {
            return Err(err);
        }
        // 复用真实改名与关闭等待语义
        let titles = store.read(|d| {
            (
                d.sessions.sessions.iter().find(|s| s.id == record.source_id).map(|s| s.title.clone()),
                d.sessions.sessions.iter().find(|s| s.id == record.target_id).map(|s| s.title.clone()),
            )
        });
        if let (Some(src), Some(tgt)) = titles {
            let base = src.trim().trim_end_matches("（已转移）");
            if !base.is_empty() && base != record.source_id {
                if tgt != base {
                    let _ = store.op_rename(&record.target_id, base.into());
                }
                let _ = store.op_rename(&record.source_id, format!("{base}（已转移）"));
            }
        }
        if !wait.pending_request_ids(&record.source_id).is_empty() {
            wait.clear_session(&record.source_id, true);
        }
        Ok(())
    }

    fn create_target_session(
        &self,
        store: &Store,
        _wait: &WaitState,
        spec: &TargetCreateSpec,
    ) -> Result<CreatedTarget> {
        self.created_specs.lock().unwrap().push(spec.clone());
        let outcome = self.create_outcomes.lock().unwrap().pop_front().unwrap_or_else(|| {
            let mut seq = self.next_created_seq.lock().unwrap();
            let id_num = *seq;
            *seq += 1;
            let sid = match spec.engine.as_str() {
                "cursor" => format!("00000000-0000-4000-8000-{id_num:012}"),
                "grok-bot" => format!("grokbot-created-{id_num}"),
                other => format!("{other}-created-{id_num}"),
            };
            Ok(CreatedTarget {
                session_id: sid,
                title: format!("{} 新建草稿", engine_label(&spec.engine, spec.is_silent_chatgpt())),
                engine: spec.engine.clone(),
                workspace: spec.workspace.clone(),
            })
        })?;

        let mut extra = serde_json::Map::new();
        extra.insert("platform".into(), json!(outcome.engine));
        if spec.is_silent_chatgpt() {
            extra.insert("chatgptTransport".into(), json!("silent"));
        }
        if let Some(ref aid) = spec.agent_id {
            extra.insert(crate::platforms::grok_bot::EXTRA_BOT_AGENT_ID.into(), json!(aid));
        }
        let session = Session {
            id: outcome.session_id.clone(),
            title: outcome.title.clone(),
            pinned: false,
            pin_origin: None,
            workspace: outcome.workspace.clone(),
            workspace_source: outcome.workspace.as_ref().map(|_| "authoritative".into()),
            payload: None,
            messages: Vec::new(),
            title_provisional: true,
            seed_pending_since: None,
            extra,
        };
        store
            .mutate_sessions(|data| {
                data.sessions.retain(|s| s.id != session.id);
                data.sessions.push(session);
            })
            .map_err(|e| e.to_string())?;
        Ok(outcome)
    }
}

#[test]
fn p0_capabilities_and_rules_cover_all_seven_clients() {
    let env = TestEnv::new();
    let ws_a = env.workspace_a.clone();
    let ws_b = env.workspace_b.clone();
    env.install_cursor_rules(&ws_a);
    // ws_b 故意不写 Cursor 规则

    env.add_session("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", "Cursor 源", None, Some(&ws_a), json!({}), &[("user", "hi")]);
    env.add_session("11111111-2222-3333-4444-555555555555", "Cursor 缺规则", None, Some(&ws_b), json!({}), &[]);
    env.add_session("chatgpt-desktop-1", "ChatGPT 桌面", Some("chatgpt"), Some(&ws_a), json!({"pageThreadId": "t1"}), &[]);
    env.add_session("chatgpt-silent-1", "ChatGPT 静默", Some("chatgpt"), None, json!({"chatgptTransport": "silent"}), &[]);
    env.add_session("antigravity-conv-1", "Antigravity 会话", Some("antigravity"), Some(&ws_b), json!({}), &[]);
    env.add_session("claude-sess-1", "Claude 会话", Some("claude"), Some(&ws_b), json!({}), &[]);
    env.add_session("grok-sess-1", "Grok CLI 会话", Some("grok"), Some(&ws_b), json!({}), &[]);
    env.add_session("grokbot-bound-1", "Grok Bot 已绑定", Some("grok-bot"), Some(&ws_a), json!({"botAgentId": "agent-1"}), &[]);
    env.add_session("grokbot-unbound-1", "Grok Bot 未绑定", Some("grok-bot"), None, json!({}), &[]);
    env.add_session("kiro-cli-1", "Kiro CLI", Some("kiro"), Some(&ws_b), json!({}), &[]);
    env.add_session("kiro-ide-sess-1", "Kiro IDE", Some("kiro-ide"), Some(&ws_b), json!({}), &[]);

    let runtime = Runtime::open(&env.root.join("handoff"));
    let preview = runtime
        .preview_with(
            &env.store,
            &env.wait,
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            Some("chatgpt-desktop-1"),
            Some(HandoffMode::NativeArchive),
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();

    // 7 个客户端分组都应出现
    let group_ids: Vec<&str> = preview.groups.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(
        group_ids,
        vec!["chatgpt", "cursor", "grok", "grok-bot", "claude", "antigravity", "kiro"]
    );

    let find_target = |id: &str| {
        preview
            .groups
            .iter()
            .flat_map(|g| g.sessions.iter())
            .find(|s| s.id == id)
            .cloned()
            .unwrap()
    };

    // Cursor 缺规则目标应被置灰且提供一键写入规则
    let cursor_missing = find_target("11111111-2222-3333-4444-555555555555");
    assert!(!cursor_missing.available);
    assert!(cursor_missing.can_write_rules);
    assert!(cursor_missing.unavailable_reason.unwrap().contains("规则"));

    // ChatGPT / Antigravity / Claude / Grok / Grok Bot(已绑定) / Kiro CLI / Kiro IDE 均不被 Cursor 规则拦截
    for ok_id in [
        "chatgpt-desktop-1",
        "chatgpt-silent-1",
        "antigravity-conv-1",
        "claude-sess-1",
        "grok-sess-1",
        "grokbot-bound-1",
        "kiro-cli-1",
        "kiro-ide-sess-1",
    ] {
        let row = find_target(ok_id);
        assert!(row.available, "{ok_id} should be available: {:?}", row.unavailable_reason);
    }

    // 未绑定 Agent 的 Grok Bot 应置灰
    let bot_unbound = find_target("grokbot-unbound-1");
    assert!(!bot_unbound.available);
    assert!(bot_unbound.unavailable_reason.unwrap().contains("未绑定"));

    // 决策 3：固定导出目录在 proj-a 之外，ChatGPT(FileAccess::Workspace) 应自动切换为 Inline，
    // 而 Antigravity/Claude/Grok/Kiro(FileAccess::AnyLocal) 保持 FileRef。
    assert_eq!(find_target("chatgpt-desktop-1").delivery_format, DeliveryFormat::Inline);
    assert_eq!(find_target("chatgpt-silent-1").delivery_format, DeliveryFormat::Inline);
    assert_eq!(find_target("antigravity-conv-1").delivery_format, DeliveryFormat::FileRef);
    assert_eq!(find_target("claude-sess-1").delivery_format, DeliveryFormat::FileRef);
    assert_eq!(find_target("kiro-cli-1").delivery_format, DeliveryFormat::FileRef);
    assert_eq!(find_target("kiro-ide-sess-1").engine, "kiro-ide");

    // 选中的 ChatGPT 预览提示词：不得要求 wait_for_user_input，且标注内联
    assert!(!preview.preview_prompt.contains("wait_for_user_input"));
    assert!(preview.preview_prompt.contains("INLINE CONTEXT"));
    assert_eq!(preview.delivery_format, Some(DeliveryFormat::Inline));

    // 若固定导出目录位于 ChatGPT 项目目录内，应转为 FileRef
    let inside_export = ws_a.join(".handoff-exports");
    let preview_inside = runtime
        .preview_with(
            &env.store,
            &env.wait,
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            Some("chatgpt-desktop-1"),
            Some(HandoffMode::ContextFile),
            Some(&inside_export.to_string_lossy()),
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();
    assert_eq!(preview_inside.delivery_format, Some(DeliveryFormat::FileRef));
}

#[test]
fn p1_cross_client_transfer_idempotency_source_wait_close_and_rename() {
    let env = TestEnv::new();
    env.install_cursor_rules(&env.workspace_a);
    env.add_session(
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "重构支付链路",
        None,
        Some(&env.workspace_a),
        json!({}),
        &[("user", "请梳理支付重试逻辑"), ("assistant", "已完成初版分析")],
    );
    env.add_session(
        "chatgpt-target-1",
        "新对话",
        Some("chatgpt"),
        Some(&env.workspace_b),
        json!({"pageThreadId": "t-1"}),
        &[],
    );
    // 源会话有挂起的 MCP wait，决策 2 要求转移完成后关闭该等待。
    env.enqueue_wait("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
    assert_eq!(env.wait.pending_request_ids("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").len(), 1);

    let backend = FakeBackend::new(vec![DeliveryOutcome::Accepted]);
    let runtime = Runtime::open(&env.root.join("handoff"));
    runtime.set_backend(backend.clone());

    let (rec, created) = runtime
        .start_with(
            &env.store,
            &env.wait,
            "op-unique-1",
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "chatgpt-target-1",
            HandoffMode::ContextFile,
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();
    assert!(created);
    assert_eq!(rec.phase, HandoffPhase::Completed);
    assert!(rec.source_closed);
    assert_eq!(rec.delivery_format, DeliveryFormat::Inline);
    assert!(rec.archive_path.as_deref().is_some_and(|p| Path::new(p).is_file()));

    // 验证发送只有一次且带稳定 deliveryId，且提示词无 wait_for_user_input
    let sends = backend.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].0, "chatgpt-target-1");
    assert_eq!(sends[0].1, format!("handoff:{}", rec.id));
    assert!(!sends[0].2.contains("wait_for_user_input"));
    assert!(sends[0].2.contains("请梳理支付重试逻辑"));

    // 源等待已被关闭，标题正确交接
    assert!(env.wait.pending_request_ids("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").is_empty());
    let (src_title, tgt_title) = env.store.read(|d| {
        (
            d.sessions.sessions.iter().find(|s| s.id == "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap().title.clone(),
            d.sessions.sessions.iter().find(|s| s.id == "chatgpt-target-1").unwrap().title.clone(),
        )
    });
    assert_eq!(src_title, "重构支付链路（已转移）");
    assert_eq!(tgt_title, "重构支付链路");

    // 幂等回放：同一个 operationId 不得再次发送
    let (replay, created_again) = runtime
        .start_with(
            &env.store,
            &env.wait,
            "op-unique-1",
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "chatgpt-target-1",
            HandoffMode::ContextFile,
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();
    assert!(!created_again);
    assert_eq!(replay.id, rec.id);
    assert_eq!(backend.sends().len(), 1);
}

#[test]
fn p1_source_close_failure_persists_warning_without_resending_or_retrying() {
    let env = TestEnv::new();
    let source = "chatgpt-src";
    let target = "antigravity-tgt";
    env.add_session(source, "源任务", Some("chatgpt"), None, json!({}), &[("user", "hello")]);
    env.add_session(target, "目标", Some("antigravity"), Some(&env.workspace_a), json!({}), &[]);
    let db = env.root.join("handoff-close-failure");
    let runtime = Runtime::open(&db);
    let backend = FakeBackend::new(vec![DeliveryOutcome::Accepted]);
    *backend.close_error.lock().unwrap() = Some("fixture store write failure".into());
    runtime.set_backend(backend.clone());

    let (record, _) = runtime.start_with(
        &env.store, &env.wait, "op-close-failure", source, target,
        HandoffMode::ContextFile, None, false, None, false, None, false,
    ).unwrap();
    assert_eq!(record.phase, HandoffPhase::Completed);
    assert!(!record.source_closed);
    assert!(record.status_message.contains("无需重发"));
    assert!(record.error.is_some());
    runtime.tick_with(&env.store, &env.wait);
    drop(runtime);
    let reopened = Runtime::open(&db);
    reopened.set_backend(backend.clone());
    reopened.tick_with(&env.store, &env.wait);
    let saved = reopened.with_repo(|repo| repo.get(&record.id)).unwrap().unwrap();
    assert!(!saved.source_closed);
    assert_eq!(saved.error, record.error);
    assert_eq!(backend.sends().len(), 1);
    assert_eq!(backend.closed.lock().unwrap().len(), 1);
}

#[test]
fn audit_handoff_reserves_endpoints_and_scopes_operation_replay() {
    let env = TestEnv::new();
    let db = env.root.join("audit-reserve");
    let runtime = Runtime::open(&db);
    let source = "chatgpt-src";
    let target = "antigravity-tgt";
    env.add_session(source, "源", Some("chatgpt"), None, json!({}), &[("user", "context")]);
    env.add_session(target, "目标", Some("antigravity"), Some(&env.workspace_a), json!({}), &[]);
    let backend = FakeBackend::new(vec![DeliveryOutcome::TargetBusyOrOffline("wait".into())]);
    runtime.set_backend(backend.clone());
    let (record, _) = runtime.start_with(&env.store, &env.wait, "audit-start", source, target,
        HandoffMode::ContextFile, None, false, None, false, None, false).unwrap();

    // Exercise the true persistence boundary (a concurrent caller has already
    // passed the UI/runtime preflight). Separate DB handles model each caller.
    let mut other = record.clone();
    other.id = "other".into();
    other.operation_id = "audit-other".into();
    other.source_id = "unrelated-source".into();
    let mut peer = super::repository::Repository::open(&db.join("session_handoff.db")).unwrap();
    assert!(peer.create_idempotent(&other, "same target").is_err());
    other.source_id = record.source_id.clone();
    other.target_id = "unrelated-target".into();
    assert!(peer.create_idempotent(&other, "same source").is_err());
    other.source_id = "unrelated-source".into();
    assert!(peer.create_idempotent(&other, "distinct endpoints").unwrap().1);
    let closed = runtime.cancel_with(&record.id, Some("audit-cancel"), Some(record.revision), false).unwrap();
    assert_eq!(closed.phase, HandoffPhase::Cancelled);
    assert_eq!(runtime.cancel_with(&record.id, Some("audit-cancel"), None, false).unwrap().id, record.id);
    assert_eq!(runtime.cancel_with(&other.id, Some("audit-cancel"), None, false).unwrap_err(),
        "handoff_operation_conflict");
    assert_eq!(runtime.reconcile_with(&env.store, &env.wait, &record.id,
        Some("audit-cancel"), None, Some("mark_delivered")).unwrap_err(), "handoff_operation_conflict");
    assert_eq!(backend.sends().len(), 1);
}

#[test]
fn audit_handoff_restart_recovers_prepared_and_uncertain_summary_without_replay() {
    let env = TestEnv::new();
    let db = env.root.join("audit-restart");
    let runtime = Runtime::open(&db);
    let source = "chatgpt-src";
    let target = "antigravity-tgt";
    env.add_session(source, "源", Some("chatgpt"), None, json!({}), &[("user", "context")]);
    env.add_session(target, "目标", Some("antigravity"), Some(&env.workspace_a), json!({}), &[]);
    let backend = FakeBackend::new(vec![DeliveryOutcome::Accepted]);
    runtime.set_backend(backend.clone());
    let (mut summary, _) = runtime.start_with(&env.store, &env.wait, "audit-summary", source, target,
        HandoffMode::ContextFileSummarize, None, false, None, false, None, false).unwrap();
    assert!(summary.summary_path.is_some());
    let revision = summary.revision;
    summary.phase = HandoffPhase::Exporting;
    runtime.with_repo(|repo| repo.update(revision, &mut summary, Some("fixture_crash"), "")).unwrap();
    let mut prepared = summary.clone();
    prepared.id = "prepared".into();
    prepared.operation_id = "audit-prepared".into();
    prepared.source_id = "unrelated-source".into();
    prepared.target_id = "unrelated-target".into();
    prepared.phase = HandoffPhase::Prepared;
    runtime.with_repo(|repo| repo.create_idempotent(&prepared, "fixture prepared")).unwrap();
    drop(runtime);
    let reopened = Runtime::open(&db);
    reopened.set_backend(backend.clone());
    reopened.tick_with(&env.store, &env.wait);
    let summary = reopened.with_repo(|repo| repo.get(&summary.id)).unwrap().unwrap();
    let prepared = reopened.with_repo(|repo| repo.get(&prepared.id)).unwrap().unwrap();
    assert_eq!(summary.phase, HandoffPhase::SummaryNeedsConfirm);
    assert!(summary.summary_path.is_some());
    assert_eq!(prepared.phase, HandoffPhase::Failed);
    assert_eq!(backend.sends().len(), 1, "startup never replays the uncertain summary");
}

#[test]
fn p1_delivery_unknown_never_auto_resends_across_restart_and_reconciles_safely() {
    let env = TestEnv::new();
    env.add_session("chatgpt-src", "源任务", Some("chatgpt"), None, json!({}), &[("user", "hello")]);
    env.add_session("antigravity-tgt", "目标", Some("antigravity"), Some(&env.workspace_a), json!({}), &[]);

    let db_dir = env.root.join("handoff-restart");
    let backend = FakeBackend::new(vec![DeliveryOutcome::Unknown("network_timeout".into())]);
    let runtime = Runtime::open(&db_dir);
    runtime.set_backend(backend.clone());

    let (rec, _) = runtime
        .start_with(
            &env.store,
            &env.wait,
            "op-unknown-1",
            "chatgpt-src",
            "antigravity-tgt",
            HandoffMode::ContextFile,
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();
    assert_eq!(rec.phase, HandoffPhase::DeliveryUnknown);
    assert_eq!(backend.sends().len(), 1);

    // A live tick must not overwrite the revision of an in-flight delivery.
    let mut in_flight = rec.clone();
    in_flight.phase = HandoffPhase::Delivering;
    let in_flight = runtime.with_repo(|repo|
        repo.update(rec.revision, &mut in_flight, Some("fixture_in_flight"), "")
    ).unwrap();
    runtime.tick_with(&env.store, &env.wait);
    let live = runtime.with_repo(|repo| repo.get(&rec.id)).unwrap().unwrap();
    assert_eq!(live.phase, HandoffPhase::Delivering);
    assert_eq!(live.revision, in_flight.revision);
    assert_eq!(backend.sends().len(), 1);

    // Reopening really is a restart: convert the abandoned call to unknown
    // without sending any data to the target again.
    drop(runtime);
    let reopened = Runtime::open(&db_dir);
    let backend2 = FakeBackend::new(vec![]);
    reopened.set_backend(backend2.clone());
    reopened.tick_with(&env.store, &env.wait);
    reopened.tick_with(&env.store, &env.wait);
    assert_eq!(backend2.sends().len(), 0);
    assert_eq!(
        reopened.with_repo(|r| r.get(&rec.id)).unwrap().unwrap().phase,
        HandoffPhase::DeliveryUnknown
    );

    // 核对回执确认已送达 → 直接收敛为 Completed，不重发！
    backend2.push_reconcile(ReconcileCheck::ConfirmedSent {
        detail: "receipt ok".into(),
        raw: Some(json!({"delivered": true})),
    });
    let outcome = reopened
        .reconcile_with(&env.store, &env.wait, &rec.id, None, None, None)
        .unwrap();
    assert_eq!(outcome.status, "confirmed_sent");
    assert_eq!(outcome.handoff.phase, HandoffPhase::Completed);
    assert_eq!(backend2.sends().len(), 0);
}

#[test]
fn p1_offline_mcp_target_queues_in_backend_and_delivers_on_wait_arrival() {
    let env = TestEnv::new();
    env.install_cursor_rules(&env.workspace_a);
    env.add_session("claude-src", "Claude 源", Some("claude"), Some(&env.workspace_a), json!({}), &[("user", "分析架构")]);
    env.add_session("mcp-10-1", "Cursor 目标", None, Some(&env.workspace_a), json!({}), &[]);

    let backend = FakeBackend::new(vec![
        DeliveryOutcome::TargetBusyOrOffline("目标暂无等待".into()),
        DeliveryOutcome::Accepted,
    ]);
    let runtime = Runtime::open(&env.root.join("handoff-mcp-queue"));
    runtime.set_backend(backend.clone());

    let (rec, _) = runtime
        .start_with(
            &env.store,
            &env.wait,
            "op-mcp-queue-1",
            "claude-src",
            "mcp-10-1",
            HandoffMode::ContextFile,
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();
    assert_eq!(rec.phase, HandoffPhase::WaitingTarget);

    // 当目标 Cursor 会话发起下一次 wait_for_user_input 时，自动补投并完成！
    env.enqueue_wait("mcp-10-1");
    runtime.on_turn_signal_with(&env.store, &env.wait, "mcp-10-1", Some("waiting"));
    let updated = runtime.with_repo(|r| r.get(&rec.id)).unwrap().unwrap();
    assert_eq!(updated.phase, HandoffPhase::Completed);
    assert_eq!(backend.sends().len(), 2);
    // 目标为 Cursor 时，提示词包含验证后的规则路径与 wait_for_user_input 指令
    assert!(backend.sends()[1].2.contains(".cursor/rules/linger.mdc"));
    assert!(backend.sends()[1].2.contains("wait_for_user_input"));
}

#[test]
fn p1_oversized_inline_payload_splits_into_sequential_chunks() {
    let env = TestEnv::new();
    let big_body = "line of technical analysis and code diff\n".repeat(2_600); // > 100k chars
    env.add_session("grok-src", "超长对话", Some("grok"), Some(&env.workspace_a), json!({}), &[("user", "开始"), ("assistant", &big_body)]);
    env.add_session("chatgpt-tgt", "目标", Some("chatgpt"), None, json!({}), &[]);

    let backend = FakeBackend::new(vec![DeliveryOutcome::Accepted, DeliveryOutcome::Accepted]);
    let runtime = Runtime::open(&env.root.join("handoff-chunks"));
    runtime.set_backend(backend.clone());

    let (rec, _) = runtime
        .start_with(
            &env.store,
            &env.wait,
            "op-chunk-1",
            "grok-src",
            "chatgpt-tgt",
            HandoffMode::ContextFile,
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();
    assert!(rec.chunks.len() >= 2);
    for chunk in &rec.chunks {
        assert!(chunk.chars().count() <= MAX_INLINE_CHARS);
    }
    // 第一段送达后进入 WaitingTarget 等下一轮再发第二段
    assert_eq!(rec.phase, HandoffPhase::WaitingTarget);
    assert_eq!(rec.chunk_index, 1);
    assert!(backend.sends()[0].2.contains("INLINE PART 1/"));

    runtime.on_turn_signal_with(&env.store, &env.wait, "chatgpt-tgt", Some("received part 1"));
    let done = runtime.with_repo(|r| r.get(&rec.id)).unwrap().unwrap();
    assert_eq!(done.phase, HandoffPhase::Completed);
    assert_eq!(backend.sends().len(), 2);
    assert_eq!(backend.sends()[1].1, format!("handoff:{}:part:2", rec.id));
    assert!(backend.sends()[1].2.contains("(FINAL)"));
}

#[test]
fn p2_native_transcript_readers_and_redaction_fixtures() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Cursor SQLite fixture
    let cursor_db = dir.path().join("state.vscdb");
    let conn = Connection::open(&cursor_db).unwrap();
    conn.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT);").unwrap();
    let cid = "12345678-1234-1234-1234-123456789abc";
    conn.execute(
        "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
        [
            format!("bubbleId:{cid}:1"),
            json!({"type": 1, "createdAt": "2026-12-01T00:00:01Z", "text": "<user_info>secret</user_info>修复登录 bug"}).to_string(),
        ],
    ).unwrap();
    conn.execute(
        "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
        [
            format!("bubbleId:{cid}:2"),
            json!({"type": 2, "createdAt": "2026-12-01T00:00:02Z", "toolFormerData": {"name": "edit_file", "status": "completed"}}).to_string(),
        ],
    ).unwrap();
    conn.execute(
        "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
        [
            format!("bubbleId:{cid}:3"),
            json!({"type": 2, "createdAt": "2026-12-01T00:00:03Z", "text": "已修复，注意不要泄露 sk-proj-1234567890abcdefghij"}).to_string(),
        ],
    ).unwrap();
    let cursor_entries = read_cursor_sqlite_from(&cursor_db, cid).unwrap();
    assert_eq!(cursor_entries.len(), 2);
    assert_eq!(cursor_entries[0].body, "修复登录 bug");
    assert!(cursor_entries[1].activities[0].contains("edit_file"));
    assert!(!cursor_entries[1].body.contains("sk-proj-1234567890abcdefghij"));
    assert!(cursor_entries[1].body.contains("[REDACTED]"));

    // 2. ChatGPT rollout JSONL fixture
    let rollout = dir.path().join("rollout.jsonl");
    fs::write(
        &rollout,
        [
            json!({"type":"event_msg","payload":{"type":"user_message","message":"查看日志 Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc"}}).to_string(),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution","command":"cargo test"}}}).to_string(),
            json!({"type":"event_msg","payload":{"type":"agent_message","message":"测试已通过 ![pic](data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==)"}}).to_string(),
        ].join("\n"),
    ).unwrap();
    let chatgpt_entries = read_chatgpt_rollout_from(&rollout).unwrap();
    assert_eq!(chatgpt_entries.len(), 2);
    assert!(chatgpt_entries[0].body.contains("Bearer [REDACTED]"));
    assert!(chatgpt_entries[1].activities[0].contains("cargo test"));
    assert!(chatgpt_entries[1].body.contains("[图片附件已省略]"));

    // 3. Antigravity JSONL fixture
    let ag_log = dir.path().join("transcript.jsonl");
    fs::write(
        &ag_log,
        [
            json!({"type":"USER_INPUT","content":"重构转移模块"}).to_string(),
            json!({"type":"PLANNER_RESPONSE","content":"已完成设计","tool_calls":[{"name":"read_file"}]}).to_string(),
        ].join("\n"),
    ).unwrap();
    let ag_entries = read_antigravity_jsonl_from(&ag_log).unwrap();
    assert_eq!(ag_entries.len(), 2);
    assert!(ag_entries[1].activities[0].contains("read_file"));

    // 4. Grok updates.jsonl fixture
    let grok_log = dir.path().join("updates.jsonl");
    fs::write(
        &grok_log,
        [
            json!({"method":"session/update","params":{"update":{"sessionUpdate":"user_message_chunk","content":{"text":"你好"}}}}).to_string(),
            json!({"method":"session/update","params":{"update":{"sessionUpdate":"tool_call","title":"grep src"}}}).to_string(),
            json!({"method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"查到了"}}}}).to_string(),
        ].join("\n"),
    ).unwrap();
    let grok_entries = read_grok_updates_from(&grok_log).unwrap();
    assert_eq!(grok_entries.len(), 2);
    assert_eq!(grok_entries[1].body, "查到了");

    // 5. Claude JSONL fixture
    let claude_log = dir.path().join("claude.jsonl");
    fs::write(
        &claude_log,
        [
            json!({"type":"user","isMeta":true,"message":{"content":"meta ignored"}}).to_string(),
            json!({"type":"user","message":{"content":"检查权限"}}).to_string(),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"},{"type":"text","text":"权限正常"}]}}).to_string(),
        ].join("\n"),
    ).unwrap();
    let claude_entries = read_claude_jsonl_from(&claude_log).unwrap();
    assert_eq!(claude_entries.len(), 2);
    assert_eq!(claude_entries[0].body, "检查权限");
    assert!(claude_entries[1].activities[0].contains("Bash"));
}

#[test]
fn p3_cross_client_summary_mode_file_verification_and_timeout_manual_confirm() {
    let env = TestEnv::new();
    env.install_cursor_rules(&env.workspace_a);
    env.add_session(
        "chatgpt-src-ws",
        "ChatGPT 有工作区",
        Some("chatgpt"),
        Some(&env.workspace_a),
        json!({}),
        &[("user", "开发跨端转移"), ("assistant", "正在进行中")],
    );
    env.add_session(
        "cursor-tgt-1",
        "Cursor 接手",
        None,
        Some(&env.workspace_a),
        json!({}),
        &[],
    );

    let backend = FakeBackend::new(vec![DeliveryOutcome::Accepted, DeliveryOutcome::Accepted]);
    let runtime = Runtime::open(&env.root.join("handoff-summary"));
    runtime.set_backend(backend.clone());

    let (rec, _) = runtime
        .start_with(
            &env.store,
            &env.wait,
            "op-sum-1",
            "chatgpt-src-ws",
            "cursor-tgt-1",
            HandoffMode::ContextFileSummarize,
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();
    assert_eq!(rec.phase, HandoffPhase::SummaryRequested);
    let summary_path = rec.summary_path.clone().unwrap();
    assert!(Path::new(&summary_path).is_file());

    // 文件仍是占位内容时，收到信号也不得提前投递
    runtime.on_turn_signal_with(&env.store, &env.wait, "chatgpt-src-ws", Some("还在写"));
    assert_eq!(
        runtime.with_repo(|r| r.get(&rec.id)).unwrap().unwrap().phase,
        HandoffPhase::SummaryRequested
    );
    assert_eq!(backend.sends().len(), 1);

    // 模拟 ChatGPT 覆盖写入了完整摘要文件并完成本轮
    fs::write(&summary_path, "# 交接摘要\n\n- 已完成核心设计\n- 下一步实现前端弹窗\n").unwrap();
    runtime.on_turn_signal_with(&env.store, &env.wait, "chatgpt-src-ws", Some("已写入摘要"));

    let done = runtime.with_repo(|r| r.get(&rec.id)).unwrap().unwrap();
    assert_eq!(done.phase, HandoffPhase::Completed);
    assert_eq!(backend.sends().len(), 2);
    assert_eq!(backend.sends()[1].0, "cursor-tgt-1");
    assert!(backend.sends()[1].2.contains(&summary_path));
    assert!(backend.sends()[1].2.contains(".cursor/rules/linger.mdc"));
}

#[test]
fn p3_summary_mode_without_file_access_and_timeout_manual_confirm() {
    let env = TestEnv::new();
    // 无工作区的 ChatGPT 源 → summary_via_file == false，改由助手在回复正文输出摘要
    env.add_session(
        "chatgpt-noworkspace",
        "纯对话源",
        Some("chatgpt"),
        None,
        json!({}),
        &[("user", "讨论方案"), ("assistant", "方案 A 更好")],
    );
    env.add_session(
        "kiro-tgt",
        "Kiro 目标",
        Some("kiro"),
        Some(&env.workspace_a),
        json!({}),
        &[],
    );

    let backend = FakeBackend::new(vec![DeliveryOutcome::Accepted, DeliveryOutcome::Accepted]);
    let runtime = Runtime::open(&env.root.join("handoff-summary-nofile"));
    runtime.set_backend(backend.clone());
    runtime.set_summary_timeout_ms(0); // 立即触发超时以测试人工确认出口

    let (rec, _) = runtime
        .start_with(
            &env.store,
            &env.wait,
            "op-sum-nofile",
            "chatgpt-noworkspace",
            "kiro-tgt",
            HandoffMode::ContextFileSummarize,
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();
    assert!(!rec.summary_via_file);
    assert_eq!(rec.phase, HandoffPhase::SummaryRequested);

    // 未收到新助手回复 + 超时 → 进入 SummaryNeedsConfirm
    runtime.tick_with(&env.store, &env.wait);
    let waiting_confirm = runtime.with_repo(|r| r.get(&rec.id)).unwrap().unwrap();
    assert_eq!(waiting_confirm.phase, HandoffPhase::SummaryNeedsConfirm);

    // An old assistant exchange is not the summary the user is confirming.
    let err = runtime.reconcile_with(
        &env.store,
        &env.wait,
        &rec.id,
        Some("op-confirm-sum"),
        Some(waiting_confirm.revision),
        Some("confirm_summary_ready"),
    ).unwrap_err();
    assert!(err.contains("尚未检测到有效摘要"), "{err}");
    assert_eq!(backend.sends().len(), 1);
    assert_eq!(runtime.with_repo(|r| r.get(&rec.id)).unwrap().unwrap().revision, waiting_confirm.revision);

    // 助手返回摘要后，用户点「我已确认写完」
    let _ = env.store.op_append_message(
        "chatgpt-noworkspace",
        "assistant".into(),
        "# 结构化摘要\n\n选择方案 A，继续实现。".into(),
        true,
    );
    let outcome = runtime
        .reconcile_with(
            &env.store,
            &env.wait,
            &rec.id,
            Some("op-confirm-sum"),
            Some(waiting_confirm.revision),
            Some("confirm_summary_ready"),
        )
        .unwrap();
    assert_eq!(outcome.handoff.phase, HandoffPhase::Completed);
    assert_eq!(backend.sends().len(), 2);
    assert!(fs::read_to_string(rec.summary_path.unwrap()).unwrap().contains("选择方案 A"));
}

#[test]
fn p4_legacy_outbox_restore_migration_is_idempotent() {
    let env = TestEnv::new();
    env.add_session("mcp-9-2", "旧源", None, Some(&env.workspace_a), json!({}), &[("user", "hi")]);
    env.add_session("mcp-9-1", "旧目标", None, Some(&env.workspace_a), json!({}), &[]);

    let backend = FakeBackend::new(vec![DeliveryOutcome::Accepted]);
    let runtime = Runtime::open(&env.root.join("handoff-migrate"));
    runtime.set_backend(backend.clone());

    let item = LegacyRestoreItem {
        key: Some("ob8".into()),
        source_id: "mcp-9-2".into(),
        target_id: "mcp-9-1".into(),
        system_prompt_for_target: "[LINGER HANDOFF] legacy body".into(),
        requires_source_wait: false,
        delete_source_after_handoff: false,
        skip_source_linger_close: true,
        allow_empty_source_messages: true,
    };

    let mut missing = item.clone();
    missing.target_id = "missing".into();
    let first = runtime
        .migrate_legacy_with(&env.store, &env.wait, vec![missing, item.clone()])
        .unwrap();
    assert_eq!(first["migratedIndices"], json!([1]));
    assert_eq!(first["migrated"].as_array().unwrap().len(), 1);
    assert_eq!(backend.sends().len(), 1);

    // 重复迁移相同项不得再次发送
    let second = runtime
        .migrate_legacy_with(&env.store, &env.wait, vec![item])
        .unwrap();
    assert_eq!(second["migratedIndices"], json!([0]));
    assert_eq!(second["migrated"].as_array().unwrap().len(), 1);
    assert_eq!(backend.sends().len(), 1);
}

#[test]
fn p1_reconcile_not_sent_and_cancel_guard_on_delivery_unknown() {
    let env = TestEnv::new();
    env.add_session("kiro-src", "Kiro 源", Some("kiro"), Some(&env.workspace_a), json!({}), &[("user", "task")]);
    env.add_session("grokbot-tgt", "Bot 目标", Some("grok-bot"), Some(&env.workspace_a), json!({"botAgentId": "ag-1"}), &[]);

    let backend = FakeBackend::new(vec![
        DeliveryOutcome::Unknown("bridge_timeout".into()),
        DeliveryOutcome::Accepted,
    ]);
    let runtime = Runtime::open(&env.root.join("handoff-rec-notsent"));
    runtime.set_backend(backend.clone());

    let (rec, _) = runtime
        .start_with(
            &env.store,
            &env.wait,
            "op-rec-ns-1",
            "kiro-src",
            "grokbot-tgt",
            HandoffMode::ContextFile,
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();
    assert_eq!(rec.phase, HandoffPhase::DeliveryUnknown);

    // 未强制取消时不得直接取消 DeliveryUnknown
    assert!(runtime.cancel_with(&rec.id, Some("op-cancel-no-force"), Some(rec.revision), false).is_err());

    // 核对回执确认未送达 → 自动重新投递一次并完成
    backend.push_reconcile(ReconcileCheck::ConfirmedNotSent {
        detail: "not sent".into(),
        raw: Some(json!({"delivered": false, "notSent": true})),
    });
    let outcome = runtime
        .reconcile_with(&env.store, &env.wait, &rec.id, None, None, None)
        .unwrap();
    assert_eq!(outcome.status, "confirmed_not_sent");
    assert_eq!(outcome.handoff.phase, HandoffPhase::Completed);
    assert_eq!(backend.sends().len(), 2);

    // 发起转移和人工确认不是同一个操作，即使关联同一个转移任务。
    let error = runtime
        .reconcile_with(&env.store, &env.wait, &rec.id, Some("op-rec-ns-1"), None, Some("mark_delivered"))
        .unwrap_err();
    assert_eq!(error, "handoff_operation_conflict");
    assert_eq!(backend.sends().len(), 2);
}

#[test]
fn p1_manual_delivery_confirmation_replays_its_own_operation_after_completion() {
    let env = TestEnv::new();
    env.add_session("kiro-src", "Kiro 源", Some("kiro"), Some(&env.workspace_a), json!({}), &[("user", "task")]);
    env.add_session("grokbot-tgt", "Bot 目标", Some("grok-bot"), Some(&env.workspace_a), json!({"botAgentId": "ag-1"}), &[]);
    let backend = FakeBackend::new(vec![DeliveryOutcome::Unknown("bridge_timeout".into())]);
    let runtime = Runtime::open(&env.root.join("handoff-rec-manual-replay"));
    runtime.set_backend(backend.clone());
    let (record, _) = runtime.start_with(
        &env.store, &env.wait, "op-manual-start", "kiro-src", "grokbot-tgt",
        HandoffMode::ContextFile, None, false, None, false, None, false,
    ).unwrap();
    assert_eq!(record.phase, HandoffPhase::DeliveryUnknown);
    let confirm = || runtime.reconcile_with(
        &env.store, &env.wait, &record.id, Some("op-manual-confirm"),
        Some(record.revision), Some("mark_delivered"),
    );
    let first = confirm().unwrap();
    assert_eq!(first.status, "confirmed_sent");
    assert_eq!(first.handoff.phase, HandoffPhase::Completed);
    let replay = confirm().unwrap();
    assert_eq!(replay.status, "replayed");
    assert_eq!(replay.handoff.revision, first.handoff.revision);
    assert_eq!(backend.sends().len(), 1, "receipt replay must not resend");
}

#[test]
fn p0_preview_new_clients_and_workspace_validation() {
    let env = TestEnv::new();
    let ws_a = env.workspace_a.clone();
    let ws_b = env.workspace_b.clone();
    env.add_session(
        "chatgpt-only-src",
        "唯一源会话",
        Some("chatgpt"),
        Some(&ws_a),
        json!({"pageThreadId": "t-only"}),
        &[("user", "分析需求"), ("assistant", "已完成方案")],
    );

    let mut create_env = CreateEnvironment::default();
    create_env.cursor_online_workspaces = vec![normalize_path_str(&ws_b.to_string_lossy())];
    create_env.grok_bot_agents = vec![("ag-free".into(), "研发助手".into())];
    create_env.installations.insert(
        "kiro".into(),
        ClientInstallStatus {
            installed: false,
            detail: Some("未安装 kiro-cli".into()),
        },
    );
    create_env.installations.insert(
        "kiro-ide".into(),
        ClientInstallStatus {
            installed: true,
            detail: None,
        },
    );

    let runtime = Runtime::open(&env.root.join("handoff-new-preview"));
    // 无任何其他已有会话时，默认自动切到 CreateNew 模式，并列出全部 7 个客户端
    let preview = runtime
        .preview_with_env(
            &env.store,
            &env.wait,
            "chatgpt-only-src",
            None,
            None,
            None,
            Some(HandoffMode::NativeArchive),
            None,
            false,
            None,
            false,
            None,
            false,
            &create_env,
        )
        .unwrap();

    assert_eq!(preview.target_mode, HandoffTargetMode::CreateNew);
    let ids: Vec<&str> = preview.new_clients.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["chatgpt", "cursor", "grok", "grok-bot", "claude", "antigravity", "kiro"]
    );
    assert!(preview.selected_create_available);
    assert!(!preview.preview_prompt.is_empty());

    // Cursor 在 ws_a（未打开 Cursor 窗口）上不可用，但切换到 ws_b（已打开窗口）即可用
    let cursor_on_a = preview.new_clients.iter().find(|c| c.id == "cursor").unwrap();
    assert!(!cursor_on_a.available);
    assert!(cursor_on_a.unavailable_reason.as_deref().unwrap().contains("Cursor 窗口"));

    let cursor_preview_b = runtime
        .preview_with_env(
            &env.store,
            &env.wait,
            "chatgpt-only-src",
            None,
            Some(HandoffTargetMode::CreateNew),
            Some(TargetCreateSpec {
                engine: "cursor".into(),
                workspace: Some(normalize_path_str(&ws_b.to_string_lossy())),
                ..Default::default()
            }),
            Some(HandoffMode::NativeArchive),
            None,
            false,
            None,
            false,
            None,
            false,
            &create_env,
        )
        .unwrap();
    assert!(cursor_preview_b.selected_create_available);
    assert!(cursor_preview_b.preview_prompt.contains("wait_for_user_input"));

    // Kiro CLI 未安装时自动回退默认形态到 Kiro IDE
    let kiro = preview.new_clients.iter().find(|c| c.id == "kiro").unwrap();
    assert!(kiro.available);
    assert_eq!(kiro.default_engine, "kiro-ide");

    // Grok Bot 有未建会话的 Agent 时可用
    let bot = preview.new_clients.iter().find(|c| c.id == "grok-bot").unwrap();
    assert!(bot.available);
    assert_eq!(bot.agents.len(), 1);
    assert!(!bot.agents[0].has_existing_session);
}

#[test]
fn grok_handoff_rejects_signed_out_targets_and_only_defaults_to_eligible_clients() {
    let env = TestEnv::new();
    env.add_session(
        "chatgpt-grok-gate", "需要转移", Some("chatgpt"), Some(&env.workspace_a),
        json!({"pageThreadId": "fixture-thread"}),
        &[("user", "规划任务"), ("assistant", "计划已整理")],
    );
    let mut create_env = CreateEnvironment::default();
    for engine in ["cursor", "grok-bot", "claude", "antigravity", "kiro", "kiro-ide"] {
        create_env.installations.insert(engine.into(), ClientInstallStatus { installed: false, detail: None });
    }
    create_env.installations.insert("grok".into(), ClientInstallStatus::default());
    let backend = FakeBackend::new(vec![DeliveryOutcome::Accepted]);
    let runtime = Runtime::open(&env.root.join("grok-login-gate"));
    runtime.set_backend(backend.clone());
    let spec = TargetCreateSpec { engine: "grok".into(), ..Default::default() };
    let preview = |ctx: &CreateEnvironment, target, signed_out| runtime.preview_with_env(
        &env.store, &env.wait, "chatgpt-grok-gate", None, Some(HandoffTargetMode::CreateNew),
        target, Some(HandoffMode::NativeArchive), None, false, None, signed_out, None, false, ctx,
    ).unwrap();

    let default = preview(&create_env, None, false);
    assert_eq!(default.selected_create_spec.unwrap().engine, "chatgpt");
    let blocked = default.new_clients.iter().find(|item| item.id == "grok").unwrap();
    assert!(!blocked.available && blocked.account_blocked);
    assert!(blocked.unavailable_reason.as_deref().unwrap().contains("登录"));
    let explicit = preview(&create_env, Some(spec.clone()), false);
    assert!(!explicit.selected_create_available);
    assert_eq!(explicit.selected_create_spec.unwrap().engine, "grok");
    let none = preview(&create_env, None, true);
    assert!(!none.selected_create_available && none.selected_create_spec.is_none());
    let error = runtime.start_with_create(
        &env.store, &env.wait, "op-grok-signed-out", "chatgpt-grok-gate",
        HandoffTargetMode::CreateNew, None, Some(spec), HandoffMode::NativeArchive,
        None, false, None, false, None, false, &create_env,
    ).unwrap_err();
    assert!(error.contains("登录"), "{error}");
    assert!(backend.created_specs().is_empty() && backend.sends().is_empty());

    // A verified browser login keeps Grok available for genuine cross-client transfers.
    create_env.grok_login_blocker = None;
    let invalid = preview(&create_env, Some(TargetCreateSpec {
        engine: "grok".into(), effort: Some("high".into()), ..Default::default()
    }), false);
    assert!(!invalid.selected_create_available);
    let allowed = preview(&create_env, None, false);
    assert_eq!(allowed.selected_create_spec.unwrap().engine, "grok");
    assert!(allowed.selected_create_available);
}

#[test]
fn p0_start_create_new_offline_idempotent_and_inherits_title() {
    let env = TestEnv::new();
    let ws_a = env.workspace_a.clone();
    env.add_session(
        "chatgpt-src-create",
        "支付重构任务",
        Some("chatgpt"),
        Some(&ws_a),
        json!({"pageThreadId": "t-pay"}),
        &[("user", "梳理支付状态机"), ("assistant", "已完成状态机整理")],
    );

    let backend = FakeBackend::new(vec![DeliveryOutcome::Accepted]);
    let runtime = Runtime::open(&env.root.join("handoff-create-offline"));
    runtime.set_backend(backend.clone());
    let create_env = CreateEnvironment::default();

    let spec = TargetCreateSpec {
        engine: "claude".into(),
        workspace: Some(normalize_path_str(&ws_a.to_string_lossy())),
        model: Some("claude-sonnet".into()),
        mode: Some("default".into()),
        ..Default::default()
    };

    let (rec, created) = runtime
        .start_with_create(
            &env.store,
            &env.wait,
            "op-create-offline-1",
            "chatgpt-src-create",
            HandoffTargetMode::CreateNew,
            None,
            Some(spec.clone()),
            HandoffMode::NativeArchive,
            None,
            false,
            None,
            false,
            None,
            false,
            &create_env,
        )
        .unwrap();

    assert!(created);
    assert_eq!(rec.phase, HandoffPhase::Completed);
    assert_eq!(rec.target_mode, HandoffTargetMode::CreateNew);
    assert!(rec.target_created);
    assert_eq!(rec.target_engine, "claude");
    assert_eq!(rec.target_id, "claude-created-1");
    assert_eq!(backend.created_specs().len(), 1);
    assert_eq!(backend.created_specs()[0].model.as_deref(), Some("claude-sonnet"));
    assert_eq!(backend.sends().len(), 1);
    assert_eq!(backend.sends()[0].0, "claude-created-1");

    // 标题交接：新会话继承源标题，源会话追加「（已转移）」
    let (src_title, tgt_title) = env.store.read(|d| {
        (
            d.sessions.sessions.iter().find(|s| s.id == "chatgpt-src-create").unwrap().title.clone(),
            d.sessions.sessions.iter().find(|s| s.id == "claude-created-1").unwrap().title.clone(),
        )
    });
    assert_eq!(tgt_title, "支付重构任务");
    assert_eq!(src_title, "支付重构任务（已转移）");

    // 相同 operationId 重放：绝不重复建会话，也不重复投递
    let (replay, replay_created) = runtime
        .start_with_create(
            &env.store,
            &env.wait,
            "op-create-offline-1",
            "chatgpt-src-create",
            HandoffTargetMode::CreateNew,
            None,
            Some(spec),
            HandoffMode::NativeArchive,
            None,
            false,
            None,
            false,
            None,
            false,
            &create_env,
        )
        .unwrap();
    assert!(!replay_created);
    assert_eq!(replay.id, rec.id);
    assert_eq!(backend.created_specs().len(), 1);
    assert_eq!(backend.sends().len(), 1);
}

#[test]
fn p0_summarize_lazy_create_target_and_retry_after_failure() {
    let env = TestEnv::new();
    let ws_a = env.workspace_a.clone();
    env.add_session(
        "claude-src-sum",
        "架构评审",
        Some("claude"),
        Some(&ws_a),
        json!({}),
        &[("user", "请评审设计"), ("assistant", "给出三条建议")],
    );

    // 第一次投递给源会话写摘要成功；新建目标第一次失败、第二次成功；投递给新目标成功。
    let backend = FakeBackend::new(vec![DeliveryOutcome::Accepted, DeliveryOutcome::Accepted]);
    backend.push_create_outcome(Err("目标客户端暂时未响应".into()));
    let runtime = Runtime::open(&env.root.join("handoff-create-summary"));
    runtime.set_backend(backend.clone());
    let create_env = CreateEnvironment::default();

    let (rec, _) = runtime
        .start_with_create(
            &env.store,
            &env.wait,
            "op-create-sum-1",
            "claude-src-sum",
            HandoffTargetMode::CreateNew,
            None,
            Some(TargetCreateSpec {
                engine: "antigravity".into(),
                workspace: Some(normalize_path_str(&ws_a.to_string_lossy())),
                ..Default::default()
            }),
            HandoffMode::ContextFileSummarize,
            None,
            false,
            None,
            false,
            None,
            false,
            &create_env,
        )
        .unwrap();

    // 摘要进行中时，不应提前创建空白目标会话
    assert_eq!(rec.phase, HandoffPhase::SummaryRequested);
    assert!(rec.target_id.is_empty());
    assert_eq!(backend.created_specs().len(), 0);

    // 模拟源助手写完摘要文件并结束本轮 → 触发延迟创建目标会话，但本次创建失败
    let summary_path = rec.summary_path.clone().unwrap();
    fs::write(&summary_path, "# 架构评审摘要\n\n- 已确认三项核心结论\n").unwrap();
    runtime.on_turn_signal_with(&env.store, &env.wait, "claude-src-sum", None);

    let after_fail = runtime.with_repo(|repo| repo.get(&rec.id)).unwrap().unwrap();
    assert_eq!(after_fail.phase, HandoffPhase::Failed);
    assert!(after_fail.target_create_failed);
    assert!(after_fail.target_id.is_empty());
    assert_eq!(backend.created_specs().len(), 1);
    // 源会话尚未关闭
    assert!(!after_fail.source_closed);

    // 用户排查后点击「重试创建目标会话」→ 无需重写摘要，直接新建并完成投递
    let retry = runtime
        .reconcile_with(
            &env.store,
            &env.wait,
            &rec.id,
            Some("op-retry-create-1"),
            Some(after_fail.revision),
            Some("retry_create_target"),
        )
        .unwrap();
    assert_eq!(retry.status, "target_created");
    assert_eq!(retry.handoff.phase, HandoffPhase::Completed);
    assert!(retry.handoff.target_created);
    assert_eq!(retry.handoff.target_id, "antigravity-created-1");
    assert_eq!(backend.created_specs().len(), 2);
    assert_eq!(backend.sends().len(), 2);
    assert_eq!(backend.sends()[1].0, "antigravity-created-1");
}

#[test]
fn p0_create_target_failure_preserves_source_and_recovers_crash() {
    let env = TestEnv::new();
    let ws_a = env.workspace_a.clone();
    env.add_session(
        "grok-src-fail",
        "原任务标题",
        Some("grok"),
        Some(&ws_a),
        json!({}),
        &[("user", "开始排查")],
    );

    let backend = FakeBackend::new(vec![]);
    backend.push_create_outcome(Err("目标进程启动失败".into()));
    let runtime = Runtime::open(&env.root.join("handoff-create-fail"));
    runtime.set_backend(backend.clone());
    let create_env = CreateEnvironment::default();

    let err = runtime
        .start_with_create(
            &env.store,
            &env.wait,
            "op-create-fail-1",
            "grok-src-fail",
            HandoffTargetMode::CreateNew,
            None,
            Some(TargetCreateSpec {
                engine: "chatgpt".into(),
                workspace: Some(normalize_path_str(&ws_a.to_string_lossy())),
                transport: Some("silent".into()),
                ..Default::default()
            }),
            HandoffMode::ContextFile,
            None,
            false,
            None,
            false,
            None,
            false,
            &create_env,
        )
        .unwrap_err();
    assert!(err.contains("目标进程启动失败"));

    // 源会话标题不受影响，也未被关闭
    let src_title = env
        .store
        .read(|d| d.sessions.sessions.iter().find(|s| s.id == "grok-src-fail").unwrap().title.clone());
    assert_eq!(src_title, "原任务标题");
    assert_eq!(backend.sends().len(), 0);

    // 普通轮询不能更改活动创建。只有实际重新打开数据库才进行崩溃恢复。
    let mut stuck = runtime
        .with_repo(|repo| repo.get_by_operation("op-create-fail-1"))
        .unwrap()
        .unwrap();
    let rev = stuck.revision;
    stuck.phase = HandoffPhase::CreatingTarget;
    stuck.target_create_failed = false;
    let stuck = runtime
        .with_repo(|repo| repo.update(rev, &mut stuck, Some("sim_crash"), ""))
        .unwrap();
    runtime.tick_with(&env.store, &env.wait);
    let live = runtime.with_repo(|repo| repo.get(&stuck.id)).unwrap().unwrap();
    assert_eq!(live.phase, HandoffPhase::CreatingTarget);
    assert_eq!(live.revision, stuck.revision);
    drop(runtime);
    let reopened = Runtime::open(&env.root.join("handoff-create-fail"));
    reopened.set_backend(backend.clone());
    let recovered = reopened.with_repo(|repo| repo.get(&stuck.id)).unwrap().unwrap();
    assert_eq!(recovered.phase, HandoffPhase::Failed);
    assert!(recovered.target_create_failed);
    assert_eq!(backend.created_specs().len(), 1);
}
