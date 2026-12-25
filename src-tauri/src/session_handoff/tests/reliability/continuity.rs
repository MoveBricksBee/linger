// Exercise the production state machine and SQLite journal with disposable sessions.
use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Weak,
};

#[test]
fn source_without_content_has_no_valid_transfer() {
    let (env, rt, backend) = init(vec![]);
    env.add_session("empty", "空会话", Some("chatgpt"), None, json!({}), &[]);
    let preview = rt
        .preview_with(
            &env.store,
            &env.wait,
            "empty",
            Some(DST),
            Some(HandoffMode::ContextFile),
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap();
    assert!(preview.modes.iter().all(|mode| !mode.available));
    assert!(!preview.source_available && preview.source_unavailable_reason.is_some());
    assert!(rt
        .start_with(
            &env.store,
            &env.wait,
            "empty-attempt",
            "empty",
            DST,
            HandoffMode::ContextFile,
            None,
            false,
            None,
            false,
            None,
            false
        )
        .is_err());
    assert!(backend.sends().is_empty());
}

#[test]
fn old_signal_cannot_finish_a_new_summary() {
    let (env, rt, backend) = init(vec![]);
    rt.push_signal(SRC.into(), Some("上一轮的普通答复".into()));
    let record = start(&env, &rt, "stale-signal", HandoffMode::ContextFileSummarize);
    rt.drain_signals_with(&env.store, &env.wait);
    let pending = get(&rt, &record);
    assert_eq!(pending.phase, HandoffPhase::SummaryRequested);
    assert!(!pending.source_closed);
    assert_eq!(backend.sends().len(), 1);
    rt.push_signal(SRC.into(), Some("本轮的新摘要".into()));
    rt.drain_signals_with(&env.store, &env.wait);
    assert_eq!(get(&rt, &record).phase, HandoffPhase::Completed);
    assert_eq!(
        fs::read_to_string(record.summary_path.unwrap()).unwrap(),
        "本轮的新摘要"
    );
    assert_eq!(backend.sends().len(), 2);
}

#[test]
fn saving_again_never_delivers_a_foreign_file() {
    let (env, rt, backend) = init(vec![]);
    let record = start(&env, &rt, "pending", HandoffMode::ContextFileSummarize);
    let exports = env.root.join("exports");
    fs::rename(&exports, env.root.join("moved")).unwrap();
    rt.on_turn_signal_with(&env.store, &env.wait, SRC, Some("本次已核对的摘要"));
    let pending = get(&rt, &record);
    assert_eq!(pending.pending_summary.as_deref(), Some("本次已核对的摘要"));
    fs::create_dir_all(&exports).unwrap();
    let path = record.summary_path.as_ref().unwrap();
    fs::write(path, "另一份不相关的文件").unwrap();
    let action = |op| {
        rt.reconcile_with(
            &env.store,
            &env.wait,
            &record.id,
            Some(op),
            Some(pending.revision),
            Some("confirm_summary_ready"),
        )
    };
    assert!(action("conflict").is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "另一份不相关的文件");
    let held = get(&rt, &record);
    assert!(!held.source_closed);
    assert_eq!(held.pending_summary, pending.pending_summary);
    assert_eq!(backend.sends().len(), 1);
    fs::remove_file(path).unwrap();
    assert_eq!(
        action("retry").unwrap().handoff.phase,
        HandoffPhase::Completed
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "本次已核对的摘要");
    assert_eq!(backend.sends().len(), 2);
}

#[test]
fn waiting_task_can_be_cancelled_after_idle_poll() {
    let busy = || DeliveryOutcome::TargetBusyOrOffline("busy".into());
    let (env, rt, backend) = init(vec![busy(), busy(), busy()]);
    let record = start(&env, &rt, "cancel-wait", HandoffMode::ContextFile);
    rt.tick_with(&env.store, &env.wait);
    assert_eq!(get(&rt, &record).phase, HandoffPhase::WaitingTarget);
    let cancelled = rt
        .cancel_with(&record.id, Some("cancel"), Some(record.revision), false)
        .unwrap();
    assert_eq!(cancelled.phase, HandoffPhase::Cancelled);
    let count = backend.sends().len();
    env.enqueue_wait(DST);
    rt.tick_with(&env.store, &env.wait);
    assert_eq!(backend.sends().len(), count);
    assert!(!get(&rt, &record).source_closed);
}

#[test]
fn active_tasks_outlive_the_history_page() {
    let (env, rt, _) = init(vec![DeliveryOutcome::Unknown("unknown".into())]);
    let record = start(&env, &rt, "long-pending", HandoffMode::ContextFile);
    for i in 1..=35 {
        let mut task = record.clone();
        task.phase = HandoffPhase::Completed;
        task.id = format!("handoff-{i}");
        task.operation_id = format!("op-{i}");
        task.source_id = format!("src-{i}");
        task.target_id = format!("dst-{i}");
        task.updated_at += i;
        rt.with_repo(|repo| repo.create_idempotent(&task, "later"))
            .unwrap();
    }
    let page = rt.with_repo(|repo| repo.list(None, 30)).unwrap();
    assert_eq!(page.iter().filter(|h| h.id == record.id).count(), 1);
    assert!(page.iter().any(|h| h.id == "handoff-35"));
    assert!(!page.iter().any(|h| h.id == "handoff-1"));
    assert_eq!(rt.with_repo(|repo| repo.list_active()).unwrap().len(), 1);
}

#[test]
fn confirming_one_part_does_not_claim_completion() {
    let (env, rt, _) = init(vec![DeliveryOutcome::Unknown("unknown".into())]);
    let mut record = start(&env, &rt, "parts", HandoffMode::ContextFile);
    let revision = record.revision;
    record.chunks.push("第二段".into());
    let record = rt
        .with_repo(|repo| repo.update(revision, &mut record, Some("split"), ""))
        .unwrap();
    rt.set_backend(FakeBackend::new(vec![
        DeliveryOutcome::TargetBusyOrOffline("第二段尚未发出".into()),
    ]));
    let result = rt
        .reconcile_with(
            &env.store,
            &env.wait,
            &record.id,
            Some("first"),
            Some(record.revision),
            Some("mark_delivered"),
        )
        .unwrap();
    assert_eq!(result.handoff.phase, HandoffPhase::WaitingTarget);
    assert_eq!(result.handoff.chunk_index, 1);
    assert!(!result.handoff.source_closed);
    assert!(!result.detail.contains("完成收尾"));
    assert!(
        result.detail.contains("等待")
            || result.detail.contains("第二段")
            || result.detail.contains("下一段")
    );
}

// Exercise the real delivery ledger or synchronously simulate a user cancelling
// while a platform call is running. A lock spanning the callback would deadlock.
struct DispatchProbe {
    runtime: Weak<Runtime>,
    backend: Arc<FakeBackend>,
    ledger: bool,
    submits: AtomicUsize,
}
impl DeliveryBackend for DispatchProbe {
    fn send_message(
        &self,
        store: &Store,
        wait: &WaitState,
        id: &str,
        text: &str,
        receipt: &str,
    ) -> DeliveryOutcome {
        if self.ledger {
            return match crate::platforms::chatgpt_delivery::once(
                store,
                id,
                Some(receipt),
                text,
                &[],
                || {
                    if self.submits.fetch_add(1, Ordering::SeqCst) == 0 {
                        Err("[delivery_unknown] 客户端未确认".into())
                    } else {
                        Ok(Value::Bool(true))
                    }
                },
            ) {
                Ok(_) => DeliveryOutcome::Accepted,
                Err(err) => DeliveryOutcome::Unknown(err),
            };
        }
        let rt = self.runtime.upgrade().unwrap();
        let active = rt.with_repo(|repo| repo.list_active()).unwrap();
        let current = &active[0];
        let cancellation = rt.cancel_with(
            &current.id,
            Some("cancel-in-flight"),
            Some(current.revision),
            false,
        );
        assert!(
            cancellation.is_err(),
            "外部发送已经开始，不能把结果记成已取消"
        );
        self.backend.send_message(store, wait, id, text, receipt)
    }
    fn reconcile_delivery(
        &self,
        store: &Store,
        wait: &WaitState,
        id: &str,
        receipt: &str,
        _: &str,
    ) -> ReconcileCheck {
        check_delivery_receipt(store, wait, id, receipt)
    }
    fn close_source(&self, store: &Store, wait: &WaitState, record: &HandoffRecord) -> Result<()> {
        self.backend.close_source(store, wait, record)
    }
}

#[test]
fn in_flight_target_and_summary_are_not_cancellable() {
    for mode in [HandoffMode::ContextFile, HandoffMode::ContextFileSummarize] {
        let (env, rt, backend) = init(vec![]);
        rt.set_backend(Arc::new(DispatchProbe {
            runtime: Arc::downgrade(&rt),
            backend: backend.clone(),
            ledger: false,
            submits: Default::default(),
        }));
        let record = start(&env, &rt, "in-flight", mode);
        assert_eq!(backend.sends().len(), 1);
        if mode == HandoffMode::ContextFileSummarize {
            assert_eq!(record.phase, HandoffPhase::SummaryRequested);
            let result = rt
                .cancel_with(&record.id, Some("now-safe"), Some(record.revision), false)
                .unwrap();
            assert_eq!(result.phase, HandoffPhase::Cancelled);
            assert!(!result.source_closed);
        } else {
            assert_eq!(record.phase, HandoffPhase::Completed);
            assert!(record.source_closed);
        }
    }
}

#[test]
fn explicit_retry_reaches_the_ledger_exactly_once() {
    let (env, rt, backend) = init(vec![]);
    let target = "chatgpt-target";
    env.add_session(target, "ChatGPT", Some("chatgpt"), None, json!({}), &[]);
    let probe = Arc::new(DispatchProbe {
        runtime: Arc::downgrade(&rt),
        backend,
        ledger: true,
        submits: Default::default(),
    });
    rt.set_backend(probe.clone());
    let record = rt
        .start_with(
            &env.store,
            &env.wait,
            "ledger",
            SRC,
            target,
            HandoffMode::ContextFile,
            None,
            false,
            None,
            false,
            None,
            false,
        )
        .unwrap()
        .0;
    assert_eq!(record.phase, HandoffPhase::DeliveryUnknown);
    rt.tick_with(&env.store, &env.wait);
    assert_eq!(probe.submits.load(Ordering::SeqCst), 1);
    let retry = || {
        rt.reconcile_with(
            &env.store,
            &env.wait,
            &record.id,
            Some("retry"),
            Some(record.revision),
            Some("retry_send"),
        )
        .unwrap()
    };
    let result = retry();
    assert_eq!(result.handoff.phase, HandoffPhase::Completed);
    assert_eq!(probe.submits.load(Ordering::SeqCst), 2);
    assert_eq!(retry().status, "replayed");
    assert_eq!(probe.submits.load(Ordering::SeqCst), 2);
}
