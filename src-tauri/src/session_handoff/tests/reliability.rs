
use super::*;
const SRC: &str = "chatgpt-noworkspace";
const DST: &str = "kiro-tgt";
fn init(outcomes: Vec<DeliveryOutcome>) -> (TestEnv, Arc<Runtime>, Arc<FakeBackend>) {
    let env = TestEnv::new();
    env.add_session(
        SRC,
        "原始任务",
        Some("chatgpt"),
        None,
        json!({}),
        &[("user", "前一问"), ("assistant", "之前的答复")],
    );
    env.add_session(
        DST,
        "Kiro 目标",
        Some("kiro"),
        Some(&env.workspace_a),
        json!({}),
        &[],
    );
    let backend = FakeBackend::new(outcomes);
    let rt = Arc::new(Runtime::open(&env.root.join("review-db")));
    rt.set_backend(backend.clone());
    (env, rt, backend)
}
fn start(env: &TestEnv, rt: &Runtime, op: &str, mode: HandoffMode) -> HandoffRecord {
    rt.start_with(
        &env.store, &env.wait, op, SRC, DST, mode, None, false, None, false, None, false,
    )
    .unwrap()
    .0
}
fn create(env: &TestEnv, rt: &Runtime, op: &str) -> Result<(HandoffRecord, bool)> {
    let spec = TargetCreateSpec {
        engine: "antigravity".into(),
        workspace: Some(normalize_path_str(&env.workspace_a.to_string_lossy())),
        ..Default::default()
    };
    rt.start_with_create(
        &env.store,
        &env.wait,
        op,
        SRC,
        HandoffTargetMode::CreateNew,
        None,
        Some(spec),
        HandoffMode::ContextFile,
        None,
        false,
        None,
        false,
        None,
        false,
        &CreateEnvironment::default(),
    )
}
fn get(rt: &Runtime, r: &HandoffRecord) -> HandoffRecord {
    rt.with_repo(|repo| repo.get(&r.id)).unwrap().unwrap()
}
#[test]
fn missing_summary_file() {
    let (env, rt, b) = init(vec![]);
    let record = start(&env, &rt, "missing", HandoffMode::ContextFileSummarize);
    let path = record.summary_path.clone().unwrap();
    assert!(!record.summary_via_file);
    assert_eq!(record.delivery_format, DeliveryFormat::FileRef);
    assert!(Path::new(&path).is_file());
    fs::rename(env.root.join("exports"), env.root.join("moved-exports")).unwrap();
    rt.on_turn_signal_with(&env.store, &env.wait, SRC, Some("完整摘要：测试正文"));
    let updated = get(&rt, &record);
    assert_eq!(updated.phase, HandoffPhase::SummaryNeedsConfirm);
    assert!(!updated.source_closed);
    assert_eq!(b.sends().len(), 1);
    let confirm = || {
        rt.reconcile_with(
            &env.store,
            &env.wait,
            &updated.id,
            Some("retry-save"),
            Some(updated.revision),
            Some("confirm_summary_ready"),
        )
    };
    assert!(confirm().is_err());
    fs::rename(env.root.join("moved-exports"), env.root.join("exports")).unwrap();
    assert_eq!(confirm().unwrap().handoff.phase, HandoffPhase::Completed);
    assert_eq!(fs::read_to_string(&path).unwrap(), "完整摘要：测试正文");
    assert_eq!(b.sends().len(), 2);
}
#[test]
fn failed_retry_with_other_active() {
    let busy = || DeliveryOutcome::TargetBusyOrOffline("busy".into());
    let (env, rt, b) = init(vec![busy(), busy()]);
    b.push_create_outcome(Err("建会话失败".into()));
    assert!(create(&env, &rt, "first").is_err());
    let failed = rt
        .with_repo(|repo| repo.get_by_operation("first"))
        .unwrap()
        .unwrap();
    assert!(failed.target_create_failed);
    let current = start(&env, &rt, "second", HandoffMode::ContextFile);
    assert_eq!(current.phase, HandoffPhase::WaitingTarget);
    let result = rt.reconcile_with(
        &env.store,
        &env.wait,
        &failed.id,
        Some("first-retry"),
        Some(failed.revision),
        Some("retry_create_target"),
    );
    let active = rt.with_repo(|repo| repo.list_active()).unwrap();
    assert!(result.unwrap_err().contains("已有进行中"));
    assert_eq!(b.created_specs().len(), 1);
    assert_eq!(
        active.len(),
        1,
        "one source should not have two active transfers"
    );
}
#[test]
fn waiting_summary_timeout() {
    let busy = || DeliveryOutcome::TargetBusyOrOffline("busy".into());
    let (env, rt, b) = init(vec![busy(), busy(), busy()]);
    rt.set_summary_timeout_ms(0);
    let r = start(&env, &rt, "busy", HandoffMode::ContextFileSummarize);
    assert!(r
        .error
        .as_deref()
        .unwrap()
        .starts_with("pending_summary_send:"));
    rt.tick_with(&env.store, &env.wait);
    rt.tick_with(&env.store, &env.wait);
    let latest = get(&rt, &r);
    assert_eq!(latest.phase, HandoffPhase::Failed);
    assert_eq!(b.sends().len(), 1);
    assert!(!latest.source_closed);
}
#[test]
fn queued_summary_excludes_prior_turn() {
    let (env, rt, b) = init(vec![
        DeliveryOutcome::TargetBusyOrOffline("busy".into()),
        DeliveryOutcome::Accepted,
        DeliveryOutcome::Accepted,
    ]);
    let r = start(&env, &rt, "queue", HandoffMode::ContextFileSummarize);
    assert!(r
        .error
        .as_deref()
        .unwrap()
        .starts_with("pending_summary_send:"));
    env.store
        .op_append_message(
            SRC,
            "assistant".into(),
            "普通答复，还未请求摘要".into(),
            true,
        )
        .unwrap();
    rt.on_turn_signal_with(&env.store, &env.wait, SRC, Some("普通答复，还未请求摘要"));
    let sent = get(&rt, &r);
    assert!(sent.error.is_none());
    assert_eq!(sent.phase, HandoffPhase::SummaryRequested);
    rt.on_turn_signal_with(&env.store, &env.wait, SRC, None);
    let latest = get(&rt, &r);
    let content = fs::read_to_string(latest.summary_path.as_ref().unwrap()).unwrap();
    assert_eq!(b.sends().len(), 2);
    assert_eq!(latest.phase, HandoffPhase::SummaryRequested);
    assert!(
        !content.contains("普通答复"),
        "pre-summary answer must not be exported as a summary"
    );
}
#[test]
fn interrupted_manual_summary() {
    let (env, rt, b) = init(vec![]);
    let r = start(&env, &rt, "manual", HandoffMode::ContextFileSummarize);
    fs::write(r.summary_path.as_ref().unwrap(), "已确认的摘要").unwrap();
    let (saved, _) = rt
        .with_repo(|repo| {
            repo.apply_idempotent_action(
                Some("ok"),
                &r.id,
                "confirm_summary_ready",
                Some(r.revision),
                |n| {
                    n.phase = HandoffPhase::SummaryReady;
                    Ok("manual".into())
                },
            )
        })
        .unwrap();
    assert!(saved.chunks.is_empty());
    drop(rt);
    let reopened = Runtime::open(&env.root.join("review-db"));
    reopened.set_backend(b.clone());
    for _ in 0..3 {
        reopened.tick_with(&env.store, &env.wait);
    }
    let after = get(&reopened, &r);
    assert_eq!(after.phase, HandoffPhase::SummaryNeedsConfirm);
    assert_eq!(b.sends().len(), 1);
    let result = reopened
        .reconcile_with(
            &env.store,
            &env.wait,
            &after.id,
            Some("confirm-again"),
            Some(after.revision),
            Some("confirm_summary_ready"),
        )
        .unwrap();
    assert_eq!(result.handoff.phase, HandoffPhase::Completed);
    assert_eq!(b.sends().len(), 2);
}
struct CancelAtCreate {
    before: bool,
    rt: std::sync::Weak<Runtime>,
    inner: Arc<FakeBackend>,
}
impl DeliveryBackend for CancelAtCreate {
    fn send_message(
        &self,
        s: &Store,
        w: &WaitState,
        id: &str,
        text: &str,
        del: &str,
    ) -> DeliveryOutcome {
        self.inner.send_message(s, w, id, text, del)
    }
    fn reconcile_delivery(
        &self,
        s: &Store,
        w: &WaitState,
        id: &str,
        del: &str,
        text: &str,
    ) -> ReconcileCheck {
        self.inner.reconcile_delivery(s, w, id, del, text)
    }
    fn close_source(&self, s: &Store, w: &WaitState, r: &HandoffRecord) -> Result<()> {
        self.inner.close_source(s, w, r)
    }
    fn create_target_session(
        &self,
        s: &Store,
        w: &WaitState,
        spec: &TargetCreateSpec,
    ) -> Result<CreatedTarget> {
        let created = self.inner.create_target_session(s, w, spec)?;
        let rt = self.rt.upgrade().unwrap();
        let r = rt
            .with_repo(|repo| repo.get_by_operation("cancel-create"))
            .unwrap()
            .unwrap();
        rt.cancel_with(&r.id, Some("cancel-click"), Some(r.revision), false)
            .unwrap();
        Ok(created)
    }
    fn emit_changed(&self, r: &HandoffRecord) {
        if self.before && r.phase == HandoffPhase::CreatingTarget {
            self.rt
                .upgrade()
                .unwrap()
                .cancel_with(&r.id, Some("cancel-click"), Some(r.revision), false)
                .unwrap();
        }
    }
}
#[test]
fn cancel_during_create() {
    for before in [true, false] {
        let (env, rt, b) = init(vec![]);
        rt.set_backend(Arc::new(CancelAtCreate {
            before,
            rt: Arc::downgrade(&rt),
            inner: b.clone(),
        }));
        assert!(create(&env, &rt, "cancel-create").is_err());
        let record = rt
            .with_repo(|repo| repo.get_by_operation("cancel-create"))
            .unwrap()
            .unwrap();
        assert_eq!(record.phase, HandoffPhase::Cancelled);
        assert!(b.sends().is_empty());
        assert_eq!(record.target_created, !before);
        assert_eq!(record.target_id.is_empty(), before);
        assert_eq!(b.created_specs().is_empty(), before);
    }
}

#[test]
fn modified_file_blocks_delayed_delivery() {
    let (env, rt, b) = init(vec![DeliveryOutcome::TargetBusyOrOffline("busy".into())]);
    let r = start(&env, &rt, "modified", HandoffMode::ContextFile);
    fs::write(r.archive_path.as_ref().unwrap(), "different content").unwrap();
    rt.tick_with(&env.store, &env.wait);
    assert_eq!(get(&rt, &r).phase, HandoffPhase::Failed);
    assert_eq!(b.sends().len(), 1);
}

#[test]
fn long_titles_keep_unique_paths_and_extension() {
    let dir = tempfile::tempdir().unwrap();
    for mode in [
        HandoffMode::NativeArchive,
        HandoffMode::ContextFile,
        HandoffMode::ContextFileSummarize,
    ] {
        let prefix = "话".repeat(70);
        let a = archive_file_name(mode, &format!("{prefix}A"), "handoff11111111");
        let b = archive_file_name(mode, &format!("{prefix}B"), "handoff22222222");
        assert!(a.ends_with("-11111111.md"));
        assert!(b.ends_with("-22222222.md"));
        let (first, _) = write_markdown_file(dir.path(), &a, "A").unwrap();
        let (second, _) = write_markdown_file(dir.path(), &b, "B").unwrap();
        let (third, _) = write_markdown_file(dir.path(), &a, "C").unwrap();
        for (path, expected) in [(first, "A"), (second, "B"), (third, "C")] {
            assert!(path.ends_with(".md"));
            assert_eq!(fs::read_to_string(path).unwrap(), expected);
        }
    }
}

#[test]
fn receipt_api_result_compatibility() {
    let e = TestEnv::new();
    let id = "chatgpt-review";
    e.add_session(id,"review",Some("chatgpt"),None,json!({"chatgptDesktopDeliveries":{
        "a":{"status":"accepted"},"b":{"status":"rejected","error":"busy"},"c":{"status":"unknown"}
    }}),&[("user","other prompt")]);
    let receipt = |key| check_delivery_receipt(&e.store, &e.wait, id, key);
    assert!(matches!(receipt("a"), ReconcileCheck::ConfirmedSent { .. }));
    assert!(matches!(
        receipt("b"),
        ReconcileCheck::ConfirmedNotSent { .. }
    ));
    assert!(matches!(receipt("c"), ReconcileCheck::StillUnknown { .. }));
}

mod continuity;
