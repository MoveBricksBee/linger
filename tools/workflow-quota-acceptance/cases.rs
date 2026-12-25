use std::cell::{Cell, RefCell};

use super::{adapter::*, context, engine, repository::Repository, result::*, runtime, types::*};

const NOW: i64 = 1_000;
struct Fake {
    sent: RefCell<Vec<String>>,
    receipt: RefCell<Option<DeliveryReceipt>>,
    observation: RefCell<DeliveryObservation>,
    cancelled: Cell<bool>,
}
impl Default for Fake {
    fn default() -> Self {
        Self {
            sent: RefCell::default(),
            receipt: RefCell::default(),
            observation: RefCell::new(DeliveryObservation::Unknown),
            cancelled: Cell::new(false),
        }
    }
}
impl WorkflowAdapter for Fake {
    fn send(&self, a: &StepAttempt) -> DeliveryReceipt {
        self.sent.borrow_mut().push(a.dispatch_id.clone());
        self.receipt
            .borrow()
            .clone()
            .unwrap_or_else(|| DeliveryReceipt::Accepted {
                turn_id: format!("turn-{}", a.dispatch_id),
            })
    }
    fn reconcile(&self, _: &StepAttempt) -> DeliveryObservation {
        self.observation.borrow().clone()
    }
    fn cancel(&self, _: &StepAttempt) -> bool {
        self.cancelled.get()
    }
}

fn definition(code: bool) -> WorkflowDefinition {
    let mut d = default_template();
    d.workspace = Some("C:/project".into());
    if !code {
        d.steps.truncate(2);
        d.steps[1].role = Role::Text;
        d.steps[1].target.engine = "claude".into();
    }
    d
}
fn start(repo: &Repository, code: bool) -> WorkflowRun {
    start_with_limits(repo, code, Limits::default())
}
fn start_with_limits(repo: &Repository, code: bool, limits: Limits) -> WorkflowRun {
    let mut d = definition(code);
    d.limits = limits;
    start_definition(repo, d)
}
fn start_definition(repo: &Repository, d: WorkflowDefinition) -> WorkflowRun {
    let workspace = d
        .steps
        .iter()
        .any(|step| step.role == Role::Execute)
        .then(|| "C:/isolated/run1".into());
    let sessions = d
        .steps
        .iter()
        .map(|s| {
            (
                s.id.clone(),
                if s.target.engine == "cursor" {
                    "d1c07a4e-9e7f-45b4-8231-907adbbbbbbb".into()
                } else {
                    format!("{}-session-{}", s.target.engine, s.id)
                },
            )
        })
        .collect();
    engine::start(
        repo,
        d,
        "Implement a feature".into(),
        None,
        sessions,
        workspace,
        None,
        NOW,
    )
    .unwrap()
}
fn send(repo: &Repository, r: &WorkflowRun, f: &Fake) -> WorkflowRun {
    engine::dispatch(repo, &r.id, r.revision, f, r.updated_at + 1).unwrap()
}
fn event(r: &WorkflowRun, verdict: Option<Verdict>, snapshot: Option<&str>) -> ClientEvent {
    let a = r.active_attempt().unwrap();
    let result = WorkflowResult {
        version: 1,
        dispatch_id: a.dispatch_id.clone(),
        status: OutputStatus::Completed,
        summary: "complete".into(),
        review: verdict.map(|verdict| Review {
            verdict,
            findings: vec![],
        }),
    };
    ClientEvent {
        dispatch_id: a.dispatch_id.clone(),
        session_id: a.session_id.clone(),
        turn_id: a
            .turn_id
            .clone()
            .unwrap_or_else(|| format!("turn-{}", a.dispatch_id)),
        kind: EvidenceKind::WaitSettled,
        body: format!(
            "Deliverable\n```linger-workflow-result\n{}\n```",
            serde_json::to_string(&result).unwrap()
        ),
        code_snapshot_id: snapshot.map(str::to_string),
        code_diff: None,
        verification: None,
        review_page_interrupted: false,
        failure: None,
    }
}
fn finish(
    repo: &Repository,
    r: &WorkflowRun,
    verdict: Option<Verdict>,
    snapshot: Option<&str>,
) -> WorkflowRun {
    engine::observe(repo, &r.id, &event(r, verdict, snapshot), r.updated_at + 1).unwrap()
}

const RESET: i64 = 3_600_000;
fn reject() -> DeliveryReceipt {
    DeliveryReceipt::QuotaRejected {
        reason: "rate_limit_exceeded".into(),
        reset_at_ms: Some(RESET),
    }
}
fn rejected(repo: &Repository, r: &WorkflowRun) -> WorkflowRun {
    send(
        repo,
        r,
        &Fake {
            receipt: RefCell::new(Some(reject())),
            ..Default::default()
        },
    )
}
fn failure(r: &WorkflowRun) -> ClientEvent {
    let mut e = event(r, None, None);
    e.kind = EvidenceKind::TransportFailed;
    e.body = "quota".into();
    e.failure = Some(
        serde_json::from_value(serde_json::json!({
            "kind":"quota_exhausted","reason":"rate_limit_exceeded","reset_at_ms":RESET
        }))
        .unwrap(),
    );
    e
}
fn fail(repo: &Repository, r: &WorkflowRun, at: i64) -> WorkflowRun {
    engine::observe(repo, &r.id, &failure(r), at).unwrap()
}
fn resume(repo: &Repository, r: &WorkflowRun, at: i64, backup: Option<&str>) -> WorkflowRun {
    engine::resume_from_quota(
        repo,
        &r.id,
        r.revision,
        at,
        backup.map(|s| (s.into(), "Backup".into(), Some("A".into()))),
    )
    .unwrap()
}

#[test]
fn paused_turn() {
    let repo = Repository::memory();
    let r = send(&repo, &start(&repo, false), &Fake::default());
    let r = engine::pause(&repo, &r.id, r.revision, NOW + 2).unwrap();
    check_paused(&repo, fail(&repo, &r, NOW + 3));
}

#[test]
fn paused_send() {
    struct Pause<'a>(&'a Repository, String);
    impl WorkflowAdapter for Pause<'_> {
        fn send(&self, _: &StepAttempt) -> DeliveryReceipt {
            let r = self.0.run(&self.1).unwrap();
            engine::pause(self.0, &r.id, r.revision, NOW + 2).unwrap();
            reject()
        }
        fn reconcile(&self, _: &StepAttempt) -> DeliveryObservation {
            unreachable!()
        }
        fn cancel(&self, _: &StepAttempt) -> bool {
            unreachable!()
        }
    }
    let repo = Repository::memory();
    let r = start(&repo, false);
    let r = engine::dispatch(
        &repo,
        &r.id,
        r.revision,
        &Pause(&repo, r.id.clone()),
        NOW + 1,
    )
    .unwrap();
    check_paused(&repo, r);
}

fn check_paused(repo: &Repository, r: WorkflowRun) {
    assert_eq!(r.status, RunStatus::Paused);
    assert!(engine::resume_from_quota(
        repo,
        &r.id,
        r.revision,
        RESET,
        Some(("chatgpt-B".into(), "B".into(), None))
    )
    .is_err());
    let client = Fake::default();
    send(repo, &r, &client);
    assert!(client.sent.borrow().is_empty());
    let r = engine::resume(repo, &r.id, r.revision, NOW + 10).unwrap();
    assert_eq!(r.status, RunStatus::WaitingQuota);
    assert_eq!(r.quota_wait.unwrap().reset_at_ms, Some(RESET));
}

#[test]
fn correction_retries() {
    let repo = Repository::memory();
    let client = Fake::default();
    let plan = send(&repo, &start(&repo, true), &client);
    let r = send(&repo, &finish(&repo, &plan, None, None), &client);
    let mut e = event(&r, None, Some("snapshot-1"));
    e.body = "original implementation 273".into();
    let key = format!("snapshot:{}", r.active_attempt().unwrap().dispatch_id);
    let record = serde_json::json!({"snapshot":"snapshot-1","checks":{"status":"passed","snapshotId":"snapshot-1"}});
    repo.put_meta(&key, &record).unwrap();
    e.verification = Some(serde_json::json!({"commands":[{"status":"passed"}]}));
    let mut r = engine::observe(&repo, &r.id, &e, r.updated_at + 1).unwrap();
    assert_eq!(r.active_attempt().unwrap().format_corrections, 1);
    for mode in 0..3 {
        let prev = r.active_attempt().unwrap().dispatch_id.clone();
        let wait = if mode == 1 {
            rejected(&repo, &r)
        } else {
            let r = send(&repo, &r, &client);
            fail(&repo, &r, r.updated_at + 1)
        };
        r = if mode == 2 {
            engine::retry_quota_now(&repo, &wait.id, wait.revision, wait.updated_at + 1000).unwrap()
        } else {
            resume(
                &repo,
                &wait,
                wait.updated_at + 1000,
                (mode == 1).then_some("grok-backup"),
            )
        };
        let a = r.active_attempt().unwrap();
        assert_ne!(a.dispatch_id, prev);
        assert_eq!(a.format_corrections, 1);
        assert_eq!(a.correction_snapshot_id.as_deref(), Some("snapshot-1"));
        assert!(a.prompt.contains(context::FORMAT_CORRECTION) && a.prompt.contains(&e.body));
        assert!(
            a.prompt.contains("Do not execute commands or modify files")
                && a.prompt.contains(&a.dispatch_id)
        );
        assert!(!a.prompt.contains("complete the remaining work"));
        assert_eq!(context::hash(&a.prompt), a.prompt_hash);
        assert_eq!(
            runtime::correction_execution_bundle(&repo, &r, a, "snapshot-1").unwrap(),
            record
        );
    }
    let next = finish(&repo, &send(&repo, &r, &client), None, None);
    assert_eq!(next.code_snapshot_id.as_deref(), Some("snapshot-1"));
    assert_eq!(next.current_step, 2);
}

#[test]
fn wait_metadata() {
    let repo = Repository::memory();
    let r = finish(
        &repo,
        &send(&repo, &start(&repo, false), &Fake::default()),
        None,
        None,
    );
    let r = rejected(&repo, &r);
    let r = engine::update_quota_wait(&repo, &r.id, r.revision, NOW + 5, |_, w| {
        w.account_id = Some("A".into());
        w.switched_accounts.push("B".into());
        Ok(true)
    })
    .unwrap();
    let old = r.quota_wait.as_ref().unwrap();
    assert_eq!(old.engine, "claude");
    let p = engine::pause(&repo, &r.id, r.revision, NOW + 100).unwrap();
    let back = engine::resume(&repo, &p.id, p.revision, NOW + 200).unwrap();
    let w = back.quota_wait.as_ref().unwrap();
    assert_eq!(w.reset_at_ms, old.reset_at_ms);
    assert_eq!(w.account_id, old.account_id);
    assert_eq!(w.switched_accounts, old.switched_accounts);
    assert_eq!(w.source, old.source);
    assert_eq!(w.reason, old.reason);
}

#[test]
fn step_budget() {
    for backup in [None, Some("chatgpt-B")] {
        let repo = Repository::memory();
        let mut d = definition(false);
        d.limits.step_timeout_ms = Some(60_000);
        let r = send(&repo, &start_definition(&repo, d), &Fake::default());
        let w = fail(&repo, &r, r.updated_at + 59_000);
        let r = send(&repo, &resume(&repo, &w, RESET, backup), &Fake::default());
        let r = engine::check_timeout(&repo, &r.id, r.revision, RESET + 500).unwrap();
        assert_eq!(r.status, RunStatus::Running);
        let r = engine::check_timeout(&repo, &r.id, r.revision, RESET + 2001).unwrap();
        assert_eq!(r.status, RunStatus::Stopping);
        assert_eq!(r.reason.as_deref(), Some("workflow_timeout"));
    }
}

fn manual(repo: &Repository) -> WorkflowRun {
    let client = Fake::default();
    let mut d = definition(true);
    d.limits.run_timeout_ms = Some(600_000);
    d.steps[2].max_reworks = Some(0);
    let w = rejected(repo, &start_definition(repo, d));
    let r = resume(repo, &w, w.updated_at + RESET, None);
    let r = finish(repo, &send(repo, &r, &client), None, None);
    let r = finish(repo, &send(repo, &r, &client), None, Some("s1"));
    let r = finish(
        repo,
        &send(repo, &r, &client),
        Some(Verdict::ChangesRequested),
        Some("s1"),
    );
    let r = engine::stop(repo, &r.id, r.revision, r.updated_at + 1).unwrap();
    let r = repo
        .update_with_writer_check(
            &r.id,
            r.revision,
            "writers_settled",
            r.updated_at + 1,
            true,
            |_| Ok(false),
        )
        .unwrap();
    let action = ManualReviewAction::Snapshot;
    let sessions = engine::manual_review_sessions(&r, action, |s| Ok(s.to_owned())).unwrap();
    engine::submit_manual_review(repo, &r.id, r.revision, r.updated_at + 1, action, sessions)
        .unwrap()
}
#[test]
fn review_budget() {
    let repo = Repository::memory();
    let r = manual(&repo);
    let start = r.manual_review.as_ref().unwrap().submitted_at;
    assert_eq!(r.total_quota_wait_ms, RESET);
    assert_eq!(r.remaining_ms(None, start + 600_001), Some(0));
    assert_eq!(r.remaining_ms(None, start + 599_999), Some(1));
}

#[test]
fn switched_review() {
    let repo = Repository::memory();
    let r = manual(&repo);
    let r = repo
        .update(&r.id, r.revision, "snapshot_ready", r.updated_at + 1, |r| {
            r.manual_review.as_mut().unwrap().snapshot_pending = false;
            let a = r.attempts.last_mut().unwrap();
            a.prompt = "review s2".into();
            a.prompt_hash = context::hash(&a.prompt);
            Ok(true)
        })
        .unwrap();
    let w = rejected(&repo, &r);
    let r = resume(&repo, &w, w.updated_at + 1, Some("claude-B"));
    let r = engine::stop(&repo, &r.id, r.revision, r.updated_at + 1).unwrap();
    assert_eq!(r.status, RunStatus::Stopped);
    let r = repo
        .update_with_writer_check(
            &r.id,
            r.revision,
            "writers_settled",
            r.updated_at + 1,
            true,
            |_| Ok(false),
        )
        .unwrap();
    let sessions = |r: &WorkflowRun| {
        engine::manual_review_sessions(r, ManualReviewAction::Snapshot, |s| Ok(s.to_owned()))
    };
    let mut tampered = r.clone();
    tampered
        .sessions
        .insert("review".into(), "claude-unknown".into());
    assert!(sessions(&tampered).is_err());
    let checked = sessions(&r).unwrap();
    let next = engine::submit_manual_review(
        &repo,
        &r.id,
        r.revision,
        r.updated_at + 1,
        ManualReviewAction::Snapshot,
        checked,
    )
    .unwrap();
    assert_eq!(next.active_attempt().unwrap().session_id, "claude-B");
}

#[test]
fn stale_probe() {
    for action in 0..3 {
        let repo = Repository::memory();
        let w = rejected(&repo, &start(&repo, false));
        let change = match action {
            0 => engine::pause,
            1 => engine::stop,
            _ => engine::retry_quota_now,
        };
        let r = change(&repo, &w.id, w.revision, NOW + 10).unwrap();
        assert!(engine::resume_from_quota(
            &repo,
            &w.id,
            w.revision,
            NOW + 11,
            Some(("chatgpt-old".into(), "old".into(), None))
        )
        .is_err());
        assert_eq!(repo.run(&r.id).unwrap(), r);
        assert_eq!(repo.lease_owner("chatgpt-old").unwrap(), None);
    }
}

#[test]
fn stopped_reason() {
    let repo = Repository::memory();
    let w = rejected(&repo, &start(&repo, false));
    let r = engine::stop(&repo, &w.id, w.revision, NOW + 10).unwrap();
    assert_eq!(r.status, RunStatus::Stopped);
    assert!(r.quota_wait.is_none());
    assert!(
        !r.reason
            .as_deref()
            .unwrap_or("")
            .starts_with("waiting_quota:"),
        "{:?}",
        r.reason
    );
    assert!(repo.events(&r.id, 0).unwrap().len() >= 3);
}

#[test]
fn correlated_failure() {
    let repo = Repository::memory();
    let r = send(&repo, &start(&repo, false), &Fake::default());
    for field in 0..3 {
        let mut e = failure(&r);
        match field {
            0 => e.dispatch_id.push('x'),
            1 => e.session_id.push('x'),
            _ => e.turn_id.push('x'),
        }
        assert_eq!(engine::observe(&repo, &r.id, &e, NOW + 10).unwrap(), r);
    }
    let w = fail(&repo, &r, NOW + 20);
    assert_eq!(w.status, RunStatus::WaitingQuota);
    assert_eq!(fail(&repo, &r, NOW + 30), w);
    let r = send(&repo, &resume(&repo, &w, RESET, None), &Fake::default());
    let mut e = failure(&r);
    e.failure = None;
    e.body = "429 quota exceeded".into();
    assert_eq!(
        engine::observe(&repo, &r.id, &e, RESET + 10)
            .unwrap()
            .status,
        RunStatus::NeedsInput
    );
}
#[test]
fn cursor_precision() {
    let usage = |p: f64, billing: Option<bool>| {
        crate::quota::parse::parse_usage_summary(&serde_json::json!({
            "individualUsage":{"plan":{"totalPercentUsed":p},"onDemand":{"enabled":billing}}
        }))
        .unwrap()
    };
    assert!(usage(100.0, Some(false)).is_exhausted());
    assert!(!usage(100.0, None).is_exhausted());
    assert!(
        !usage(99.6, Some(false)).is_exhausted(),
        "99.6% is below the subscription limit"
    );
}

#[test]
fn verification_budget() {
    let repo = Repository::memory();
    let mut d = definition(true);
    d.limits.run_timeout_ms = Some(600000);
    d.verification_commands = vec![vec!["git".into(), "--version".into()]];
    let r = finish(
        &repo,
        &send(&repo, &start_definition(&repo, d), &Fake::default()),
        None,
        None,
    );
    let w = rejected(&repo, &r);
    let now = crate::store::now_ms();
    let r = send(
        &repo,
        &resume(&repo, &w, now - 2000, None),
        &Fake::default(),
    );
    let tmp = tempfile::tempdir().unwrap();
    let ws:super::workspace::Workspace=serde_json::from_value(serde_json::json!({
        "root":tmp.path(),"source":tmp.path(),"sourceHead":"head","baseline":"base","excluded":[], "branch":"main"
    })).unwrap();
    let check = |r: &WorkflowRun| {
        runtime::execution_checks(&ws, r, r.active_attempt().unwrap(), "s1", || false).unwrap()
    };
    let mut expired = r.clone();
    expired.total_quota_wait_ms = 0;
    assert_eq!(check(&expired)["commands"][0]["error"], "workflow_timeout");
    assert!(r.remaining_ms(None, now).unwrap() > 500000);
    let result = check(&r);
    assert_eq!(result["commands"][0]["exitCode"], 0, "{result}");
    assert!(result["commands"][0]["stdout"]
        .as_str()
        .unwrap()
        .contains("git version"));
}

fn probe_wait(app: &crate::AppHandle, provider: &str, reset: Option<i64>) -> WorkflowRun {
    let mut d = definition(false);
    let t = &mut d.steps[0].target;
    t.engine = provider.into();
    t.transport = (provider == "chatgpt").then(|| "silent".into());
    if provider == "antigravity" {
        t.model = Some("gemini-3-pro".into());
    }
    let r = start_definition(&app.repo, d);
    app.current.replace(r.id.clone());
    let w = send(
        &app.repo,
        &r,
        &Fake {
            receipt: RefCell::new(Some(DeliveryReceipt::QuotaRejected {
                reason: "rate_limit_exceeded".into(),
                reset_at_ms: reset,
            })),
            ..Default::default()
        },
    );
    assert_eq!(w.status, RunStatus::WaitingQuota);
    w
}
#[test]
fn stale_creation() {
    for action in [0, 1, 2] {
        let app = crate::AppHandle::new();
        let w = probe_wait(&app, "chatgpt", None);
        app.race.set(Some(match action {
            0 => |repo, id| {
                engine::pause(repo, id, repo.run(id).unwrap().revision, NOW + 20).unwrap();
            },
            1 => |repo, id| {
                engine::stop(repo, id, repo.run(id).unwrap().revision, NOW + 20).unwrap();
            },
            _ => |repo, id| {
                engine::retry_quota_now(repo, id, repo.run(id).unwrap().revision, NOW + 20)
                    .unwrap();
            },
        }));
        let _ = runtime::run_quota_probe(&app, &w.id);
        assert!(app.race.get().is_none());
        assert_eq!(
            app.created.get(),
            0,
            "stale probe must not create a session"
        );
        assert_eq!(app.repo.lease_owner("chatgpt-backup").unwrap(), None);
    }
}
#[test]
fn account_window() {
    for expired in [false, true] {
        let app = crate::AppHandle::new();
        let now = crate::store::now_ms();
        let w = probe_wait(
            &app,
            "chatgpt",
            Some(if expired { now - 1000 } else { now + 60000 }),
        );
        let r = resume(&app.repo, &w, now - 10000, Some("chatgpt-B"));
        let w = rejected(&app.repo, &r);
        app.second.set(true);
        runtime::run_quota_probe(&app, &w.id).unwrap();
        let after = app.repo.run(&w.id).unwrap();
        assert_eq!(
            after.status == RunStatus::Running,
            expired,
            "A must be eligible again only after its original window"
        );
    }
}
#[test]
fn binding_error() {
    for provider in ["grok", "kiro", "antigravity"] {
        let app = crate::AppHandle::new();
        let w = probe_wait(&app, provider, None);
        app.invalid_binding.set(true);
        let _ = runtime::run_quota_probe(&app, &w.id);
        let after = app.repo.run(&w.id).unwrap();
        assert_ne!(
            after.status,
            RunStatus::Running,
            "{provider} used the global account"
        );
        assert_eq!(after.attempts.len(), 1);
    }
}
#[test]
fn model_window() {
    let app = crate::AppHandle::new();
    let w = probe_wait(&app, "antigravity", None);
    let reset = crate::store::now_ms() / 1000 + 600;
    let _=crate::SNAPSHOT.with(|s|s.replace(Ok(serde_json::json!({
        "model":"gemini-3-pro","models":[{"id":"gemini-3-pro","label":"Gemini 3 Pro"}],
        "usageGroups":[
            {"label":"Gemini","buckets":[{"id":"gemini-weekly","usedPercent":100,"resetsAt":reset}]},
            {"label":"Other","buckets":[{"id":"3p-5h","usedPercent":100,"resetsAt":reset+5000}]}
        ]
    }))));
    runtime::run_quota_probe(&app, &w.id).unwrap();
    let r = app.repo.run(&w.id).unwrap();
    assert_eq!(r.status, RunStatus::WaitingQuota);
    assert_eq!(r.quota_wait.unwrap().reset_at_ms, Some(reset * 1000));
}
#[test]
fn probe_outage() {
    let app = crate::AppHandle::new();
    let w = probe_wait(&app, "antigravity", None);
    let _ = crate::SNAPSHOT.with(|s| s.replace(Err("timeout".to_string())));
    runtime::run_quota_probe(&app, &w.id).unwrap();
    let r = app.repo.run(&w.id).unwrap();
    assert_eq!(r.status, RunStatus::WaitingQuota);
    assert!(r.quota_wait.unwrap().next_check_at_ms > crate::store::now_ms());
}
#[test]
fn cursor_unknown() {
    for (usage, available) in [
        (
            serde_json::json!({"plan":{"totalPercentUsed":50},"onDemand":{"enabled":false}}),
            true,
        ),
        (serde_json::json!({"plan":{"totalPercentUsed":100}}), false),
        (
            serde_json::json!({"plan":{},"onDemand":{"enabled":false}}),
            false,
        ),
    ] {
        let app = crate::AppHandle::new();
        let w = probe_wait(&app, "cursor", None);
        engine::update_quota_wait(&app.repo, &w.id, w.revision, w.updated_at + 1, |_, q| {
            q.account_id = Some("A".into());
            Ok(true)
        })
        .unwrap();
        let _ =
            crate::SNAPSHOT.with(|s| s.replace(Ok(serde_json::json!({"individualUsage":usage}))));
        runtime::run_quota_probe(&app, &w.id).unwrap();
        let r = app.repo.run(&w.id).unwrap();
        assert_eq!(r.status == RunStatus::Running, available, "{usage}");
    }
}
#[test]
fn inherited_wait() {
    let signal = || {
        Some(
            serde_json::from_value(serde_json::json!({
                "kind":"quota_exhausted","reason":"rate_limit"
            }))
            .unwrap(),
        )
    };
    let deliver = |captured| {
        runtime::native_turn_with_failure(
            "grok-run",
            captured,
            EvidenceKind::TransportFailed,
            "",
            signal(),
        )
    };
    runtime::DELIVERED.with(|v| v.borrow_mut().clear());
    runtime::CURRENT.with(|s| s.replace(None));
    deliver(None);
    runtime::DELIVERED.with(|v| assert!(v.borrow().is_empty()));
    runtime::CURRENT.with(|s| s.replace(Some("new-dispatch".into())));
    deliver(None);
    runtime::DELIVERED.with(|v| assert_eq!(v.borrow().as_slice(), ["new-dispatch"]));
}

pub(super) fn cursor_run(repo: &Repository) -> WorkflowRun {
    let mut d = definition(false);
    let t = &mut d.steps[0].target;
    t.engine = "cursor".into();
    t.transport = None;
    start_definition(repo, d)
}

#[test]
fn fresh_switch() {
    let app = crate::AppHandle::new();
    let w = probe_wait(&app, "chatgpt", None);
    runtime::run_quota_probe(&app, &w.id).unwrap();
    let r = app.repo.run(&w.id).unwrap();
    assert_eq!(r.status, RunStatus::Running);
    assert_eq!(r.sessions["plan"], "chatgpt-backup");
    assert_eq!(app.created.get(), 1);
    assert_eq!(
        app.repo.lease_owner("chatgpt-backup").unwrap(),
        Some(r.id.clone())
    );
    runtime::run_quota_probe(&app, &r.id).unwrap();
    assert_eq!(app.created.get(), 1);
}

#[test]
fn early_and_late_exhaustion() {
    for index in [0, 1] {
        let repo = Repository::memory();
        let mut r = start(&repo, false);
        if index == 1 {
            r = finish(&repo, &send(&repo, &r, &Fake::default()), None, None);
        }
        let w = rejected(&repo, &r);
        assert_eq!(repo.run(&w.id).unwrap().status, RunStatus::WaitingQuota);
        assert_eq!(w.current_step, index);
        let r = resume(&repo, &w, RESET, None);
        let client = Fake::default();
        let r = send(&repo, &r, &client);
        send(&repo, &r, &client);
        assert_eq!(client.sent.borrow().len(), 1);
    }
}

#[test]
fn cursor_account_changed() {
    let app = crate::AppHandle::new();
    let w = probe_wait(&app, "cursor", Some(RESET));
    engine::update_quota_wait(&app.repo, &w.id, w.revision, w.updated_at + 1, |_, q| {
        q.account_id = Some("Original".into());
        Ok(true)
    })
    .unwrap();
    let _ = crate::SNAPSHOT.with(|s| {
        s.replace(Ok(serde_json::json!({
            "individualUsage":{"plan":{"totalPercentUsed":5},"onDemand":{"enabled":false}}
        })))
    });
    runtime::run_quota_probe(&app, &w.id).unwrap();
    let r = app.repo.run(&w.id).unwrap();
    assert_eq!(r.status, RunStatus::NeedsInput);
    assert!(r
        .reason
        .as_deref()
        .unwrap_or_default()
        .starts_with("quota_account_changed"));
    assert_eq!(r.attempts.len(), 1);
}

// Real engine/repository with deterministic transport; no native app or paid model call.
#[test]
fn legacy_review_recovery_requeues_only_a_proven_unsent_dispatch() {
    for expired in [false, true] {
        let repo = Repository::memory();
        let f = Fake::default();
        let mut d = definition(true);
        d.steps[2].target.engine = "chatgpt".into();
        d.steps[2].target.transport = Some("silent".into());
        if expired { d.limits.run_timeout_ms = Some(1_000); }
        let plan = send(&repo, &start_definition(&repo, d), &f);
        let execute = send(&repo, &finish(&repo, &plan, None, None), &f);
        let review = finish(&repo, &execute, None, Some("original-snapshot"));
        *f.receipt.borrow_mut() = Some(DeliveryReceipt::Unknown {
            reason: "failed to load configuration: invalid transport in `mcp_servers.linger`".into(),
        });
        let blocked = send(&repo, &review, &f);
        assert_eq!(blocked.status, RunStatus::NeedsReconcile);
        let a = blocked.active_attempt().unwrap();
        let now = if expired { NOW + 2_000 } else { NOW + 20 };
        assert_eq!(engine::reconcile(&repo, &blocked.id, blocked.revision, &f, now).unwrap(), blocked);
        *f.observation.borrow_mut() = DeliveryObservation::LegacyReviewConfigNotSent { dispatch_id: "other".into() };
        assert_eq!(engine::reconcile(&repo, &blocked.id, blocked.revision, &f, now).unwrap(), blocked);
        *f.observation.borrow_mut() = DeliveryObservation::LegacyReviewConfigNotSent { dispatch_id: a.dispatch_id.clone() };
        let recovered = engine::reconcile(&repo, &blocked.id, blocked.revision, &f, now).unwrap();
        let expected = if expired { RunStatus::NeedsInput } else { RunStatus::Running };
        assert_eq!(recovered.status, expected);
        assert_eq!(recovered.attempts[..2], blocked.attempts[..2]);
        assert_eq!(recovered.artifacts, blocked.artifacts);
        assert_eq!(recovered.code_snapshot_id, blocked.code_snapshot_id);
        let pending = recovered.active_attempt().unwrap();
        assert_eq!(pending.dispatch_id, a.dispatch_id);
        assert_eq!(pending.prompt_hash, a.prompt_hash);
        assert_eq!(pending.review_evidence, a.review_evidence);
        assert_eq!(pending.outbox, OutboxStatus::Pending);
        assert_eq!(f.sent.borrow().len(), 3);
        if expired {
            assert_eq!(recovered.reason.as_deref(), Some("run_timeout"));
            assert_eq!(send(&repo, &recovered, &f), recovered);
            continue;
        }
        assert!(recovered.reason.is_none());
        *f.receipt.borrow_mut() = Some(DeliveryReceipt::Rejected { reason: "review_config_not_sent: invalid configuration".into() });
        let failed = send(&repo, &recovered, &f);
        assert_eq!(failed.status, RunStatus::NeedsInput, "permanent config error must not loop");
        assert_eq!(send(&repo, &failed, &f), failed);
        assert_eq!(f.sent.borrow().len(), 4);
    }
}
