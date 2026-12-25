use std::{cell::{Cell, RefCell}, collections::{BTreeMap, HashMap, HashSet}};

use super::{adapter::*, context, engine, repository::Repository, result::*, runtime, types::*, MAX_CONTEXT_CHARS};

const NOW: i64 = 1_000;

#[test]
fn workflow_project_groups_restore_review_and_repair_without_changing_client_workspaces() {
    let dir = std::env::temp_dir().join(crate::store::gen_id("linger-workflow-groups-"));
    let db = dir.join("workflows.db");
    let root = dir.join("workflow-runs/workspace-1");
    let legacy_root = dir.join("workflow-runs/workspace-old");
    let project = dir.join("projects/repair").to_str().unwrap().to_owned();
    let git_dir = std::path::Path::new(&project).join(".git");
    std::fs::create_dir_all(&git_dir).unwrap();
    std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    {
        let repo = Repository::open(&db).unwrap();
        for (generation, execution, review) in [
            ("current", project.clone(), Some(root.join("review").to_str().unwrap().into())),
            ("legacy", legacy_root.join("execute").to_str().unwrap().into(), None),
        ] {
            let mut definition = default_template();
            definition.workspace = Some(project.clone());
            let sessions = definition.steps.iter().map(|step| {
                (step.id.clone(), format!("{}-{generation}-{}", step.target.engine, step.id))
            }).collect();
            engine::start(&repo, definition, "Run review".into(), None, sessions, Some(execution), review, NOW).unwrap();
        }
    }
    let store = crate::store::Store::load(dir.clone());
    Repository::open(&db).unwrap().load_project_groups(&mut store.workflow_groups.write()).unwrap();
    let review = root.join("evidence/step-review");
    let private = review.to_str().unwrap();
    store.op_upsert_empty_session("chatgpt-review").unwrap();
    store.op_restamp_workspace("chatgpt-review", private).unwrap();
    {
        let groups = store.workflow_groups.read();
        for child in ["review", "evidence/step-review", "repair", "execute"] {
            assert_eq!(groups.project_for(root.join(child).to_str().unwrap()), Some(project.as_str()));
        }
        assert_eq!(groups.project_for(legacy_root.join("review").to_str().unwrap()), Some(project.as_str()));
        assert_eq!(groups.project_for(&project), None);
        assert_eq!(groups.project_for(dir.join("workflow-text").to_str().unwrap()), Some(""));
        assert_eq!(groups.project_for(dir.join("other/workflow-runs/workspace-1/review").to_str().unwrap()), None);
        assert_eq!(groups.project_for(dir.join("workflow-runs/workspace-10/review").to_str().unwrap()), Some(""));
    }
    let phone = crate::mobile::mobile_state_json(&store, &crate::wait::WaitState::default(), Some("chatgpt-review"));
    for row in [&phone["sessions"][0], &phone["activeSession"]] {
        assert_eq!(row["workspace"], private);
        assert_eq!(row["projectWorkspace"], project.as_str());
        assert!(row["gitBranch"].is_null(), "the evidence directory has no checked-out branch");
    }
    let desktop = crate::commands::app_state_json(&store, None, None);
    assert_eq!(desktop["workflowProjectGroups"]["projects"]["workspace-1"], project.as_str());
    assert!(desktop["workflowProjectGroups"]["dataDirs"].is_array());
    assert_eq!(desktop["sessions"][0]["workspace"], private);
    assert_eq!(store.session_workspace("chatgpt-review").as_deref(), Some(private));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn chatgpt_transport_defaults_for_legacy_targets_and_accepts_explicit_silent_plan() {
    let legacy: Target = serde_json::from_value(serde_json::json!({"engine":"chatgpt"})).unwrap();
    assert_eq!(legacy.transport, None);
    let mut definition = default_template();
    definition.workspace = Some("C:/fixture/project".into());
    definition.steps[0].target.transport = Some("silent".into());
    assert!(definition.validate().is_ok());
}

#[test]
fn workflow_rejects_unknown_transport_and_transport_on_other_engines() {
    let mut definition = default_template();
    definition.workspace = Some("C:/fixture/project".into());
    definition.steps[0].target.transport = Some("auto".into());
    assert!(definition.validate().unwrap_err().starts_with("invalid_workflow_transport:"));
    definition.steps[0].target.transport = None;
    definition.steps[1].target.transport = Some("silent".into());
    assert!(definition.validate().unwrap_err().starts_with("invalid_workflow_transport:"));
}

#[test]
fn chatgpt_execution_requires_silent_while_review_supports_both_transports() {
    let mut definition = default_template();
    definition.workspace = Some("C:/fixture/project".into());
    definition.steps[1].target.engine = "chatgpt".into();
    assert!(definition.validate().unwrap_err().starts_with("chatgpt_execution_requires_silent:"));
    definition.steps[1].target.transport = Some("silent".into());
    assert!(definition.validate().is_ok());
    definition.steps[2].target.engine = "chatgpt".into();
    for transport in ["desktop", "silent"] {
        definition.steps[2].target.transport = Some(transport.into());
        definition.validate().unwrap();
    }
}

#[test]
fn failed_native_stop_can_retry_without_releasing_the_lease_before_ack() {
    struct RetryingStop {
        gate: super::stop_retry::StopRequests,
        now: Cell<i64>,
        requests: Cell<usize>,
    }
    impl WorkflowAdapter for RetryingStop {
        fn send(&self, _: &StepAttempt) -> DeliveryReceipt {
            unreachable!()
        }
        fn reconcile(&self, _: &StepAttempt) -> DeliveryObservation {
            DeliveryObservation::Unknown
        }
        fn cancel(&self, a: &StepAttempt) -> bool {
            if let Some(claim) = self.gate.claim(&a.dispatch_id, self.now.get()) {
                self.requests.set(self.requests.get() + 1);
                // Inject one off-screen/transport error, then a successful click.
                claim.complete(self.requests.get() > 1, self.now.get());
            }
            false // clicking successfully is still not native acknowledgement
        }
    }
    let repo = Repository::memory();
    let r = send(&repo, &start(&repo, false), &Fake::default());
    let session = r.active_attempt().unwrap().session_id.clone();
    let r = engine::stop(&repo, &r.id, r.revision, NOW + 2).unwrap();
    let adapter = RetryingStop {
        gate: Default::default(),
        now: Cell::new(NOW + 3),
        requests: Cell::new(0),
    };
    engine::cancel(&repo, &r.id, &adapter, NOW + 3).unwrap();
    adapter.now.set(NOW + 2002);
    engine::cancel(&repo, &r.id, &adapter, NOW + 2002).unwrap();
    assert_eq!(adapter.requests.get(), 1);
    adapter.now.set(NOW + 2003);
    let r = engine::cancel(&repo, &r.id, &adapter, NOW + 2003).unwrap();
    assert_eq!(adapter.requests.get(), 2);
    assert_eq!(r.status, RunStatus::Stopping);
    assert_eq!(
        repo.lease_owner(&session).unwrap().as_deref(),
        Some(r.id.as_str())
    );
    adapter.now.set(NOW + 20000);
    engine::cancel(&repo, &r.id, &adapter, NOW + 20000).unwrap();
    assert_eq!(adapter.requests.get(), 2);
    let r = engine::observe(&repo, &r.id, &event(&r, None, None), NOW + 20001).unwrap();
    assert_eq!(r.status, RunStatus::Stopped);
    assert_eq!(repo.lease_owner(&session).unwrap(), None);
}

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
    let workspace = d.steps.iter().any(|step| step.role == Role::Execute)
        .then(|| "C:/isolated/run1".into());
    let sessions = d
        .steps
        .iter()
        .map(|s| {
            (
                s.id.clone(),
                format!("{}-session-{}", s.target.engine, s.id),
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
#[test]
fn workflow_task_title_is_per_run_and_rename_does_not_interrupt_execution() {
    let repo = Repository::memory();
    let template = definition(false);
    let start_task = |suffix: &str, requirement: &str, title: Option<&str>| {
        let sessions = template.steps.iter().map(|step| {
            (step.id.clone(), format!("{}-{}-{suffix}", step.target.engine, step.id))
        }).collect();
        engine::start(&repo, template.clone(), requirement.into(), title.map(str::to_owned),
            sessions, None, None, NOW).unwrap()
    };
    let first = start_task("one", "# 需求\n- 目标：请修复桌面账号切换。请验证同步恢复。", None);
    let second = start_task("two", "修复手机端滚动", Some(" 恢复   手机滚动 "));
    assert_eq!(first.display_task_title(), "修复桌面账号切换");
    assert_eq!(second.display_task_title(), "恢复 手机滚动");
    assert_eq!(first.definition.name, second.definition.name);
    let mut legacy = serde_json::to_value(&first).unwrap();
    legacy.as_object_mut().unwrap().remove("taskTitle");
    let legacy: WorkflowRun = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.display_task_title(), first.display_task_title());
    assert_eq!(serde_json::to_value(repo.run_view(legacy).unwrap()).unwrap()["taskTitle"], "修复桌面账号切换");
    let before = repo.sidebar_runs().unwrap();
    assert_eq!(before.len(), 2);

    let renamed = repo.rename_run(&first.id, &first.display_task_title(), "账号切换修复").unwrap();
    assert!(!std::sync::Arc::ptr_eq(&before, &repo.sidebar_runs().unwrap()));
    assert_eq!(renamed.revision, first.revision);
    assert_eq!(renamed.attempts, first.attempts);
    assert_eq!(renamed.requirement, first.requirement);
    assert_eq!(repo.events(&first.id, 0).unwrap().len(), 1);
    assert_eq!(repo.rename_run(&first.id, &first.display_task_title(), "旧端改名").unwrap_err(),
        "workflow_task_title_conflict");
    assert_eq!(repo.rename_run(&first.id, &renamed.display_task_title(), &"长".repeat(61)).unwrap_err(),
        "workflow_task_title_invalid");
    let paused = engine::pause(&repo, &first.id, first.revision, NOW + 1).unwrap();
    assert_eq!(paused.display_task_title(), "账号切换修复");
    assert_eq!(repo.run(&second.id).unwrap().display_task_title(), "恢复 手机滚动");
}

fn send(repo: &Repository, r: &WorkflowRun, f: &Fake) -> WorkflowRun {
    engine::dispatch(repo, &r.id, r.revision, f, r.updated_at + 1).unwrap()
}

#[test]
fn mixed_session_list_workflow_index_tracks_commits_and_session_leases() {
    let repo = Repository::memory();
    assert!(repo.sidebar_runs().unwrap().is_empty());
    let run = start(&repo, false);
    let summary = repo.sidebar_runs().unwrap();
    assert_eq!(summary.len(), 1);
    assert!(std::sync::Arc::ptr_eq(&summary, &repo.sidebar_runs().unwrap()));
    let ids = run.sessions.values().map(String::as_str).collect();
    assert_eq!(repo.removal_blockers(&ids).unwrap().len(), run.sessions.len());
    let stopped = engine::stop(&repo, &run.id, run.revision, NOW + 10).unwrap();
    assert_eq!(stopped.status, RunStatus::Stopped);
    assert!(repo.removal_blockers(&ids).unwrap().is_empty());
    let current = repo.sidebar_runs().unwrap();
    assert!(!std::sync::Arc::ptr_eq(&summary,&current));
    assert_eq!(current.len(), 1, "finishing a run retains its list history");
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

#[test]
fn template_requires_workspace_for_execution_and_keeps_models_dynamic() {
    let repo = Repository::memory();
    for (template, error) in [
        (default_template(), "execution_requires_workspace"),
        (antigravity_text_template(), "antigravity_requires_open_native_project"),
    ] {
        let saved = repo.save_definition(template).unwrap();
        assert!(saved.workspace.is_none());
        assert_eq!(saved.validate().unwrap_err(), error);
    }
    let d = definition(true);
    d.validate().unwrap();
    assert!(d.steps.iter().all(|s| s.target.model.is_none()));
    assert!(d.steps.iter().all(|s| !s.confirm_after));
    assert_eq!(d.limits.max_reworks, 2);
}

#[test]
fn model_options_round_trip_without_requiring_changes_to_saved_templates() {
    let repo = Repository::memory();
    let d = definition(true);
    let mut stored = serde_json::to_value(&d).unwrap();
    let old = stored["steps"][0]["target"].clone();
    let mut configured = old.clone();
    configured["model"] = serde_json::json!("fixture-model");
    configured["effort"] = serde_json::json!("high");
    configured["modelParams"] = serde_json::json!([{"id": "serviceTier", "value": "priority"}]);
    stored["steps"][0]["target"] = configured.clone();
    let saved = repo.save_definition(serde_json::from_value(stored.clone()).unwrap()).unwrap();
    let read = repo.definitions().unwrap().remove(0);
    assert_eq!(read, saved);
    assert_eq!(serde_json::to_value(&read).unwrap()["steps"][0]["target"], configured);

    let target = &mut stored["steps"][0]["target"];
    target["engine"] = serde_json::json!("antigravity");
    target["transport"] = serde_json::Value::Null;
    let unsupported: WorkflowDefinition = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(unsupported.validate_template().unwrap_err(), "invalid_workflow_model_options:plan");
    stored["steps"][0]["target"] = old;
    let legacy: WorkflowDefinition = serde_json::from_value(stored).unwrap();
    assert_eq!(legacy, d);
}

#[test]
fn definitions_reject_forward_refs_duplicates_wrong_engines_and_repair_edges() {
    for kind in 0..7 {
        let mut d = definition(true);
        match kind {
            0 => d.steps[0].inputs.push("execute".into()),
            1 => d.steps[1].id = "plan".into(),
            2 => d.steps[1].target.engine = "chatgpt".into(),
            3 => d.steps[2].repair_target = Some("plan".into()),
            4 => d.steps[0].target.session_id = Some("claude-wrong".into()),
            5 => d.steps[0].inputs.push("../path".into()),
            _ => d.limits.step_timeout_ms = Some(0),
        }
        assert!(d.validate().is_err(), "case {kind}");
    }
}

#[test]
fn review_rework_limit_round_trips_and_validates_only_on_review_steps() {
    let d = definition(true);
    let mut stored = serde_json::to_value(&d).unwrap();
    assert!(stored["steps"][2].get("maxReworks").is_none());
    assert_eq!(serde_json::from_value::<WorkflowDefinition>(stored.clone()).unwrap(), d);

    for limit in [0, 10] {
        stored["steps"][2]["maxReworks"] = serde_json::json!(limit);
        let configured: WorkflowDefinition = serde_json::from_value(stored.clone()).unwrap();
        configured.validate_template().unwrap();
        assert_eq!(configured.steps[2].max_reworks, Some(limit));
        assert_eq!(serde_json::to_value(&configured).unwrap(), stored);
    }

    let mut invalid = d;
    invalid.steps[2].max_reworks = Some(11);
    assert_eq!(invalid.validate_template().unwrap_err(), "invalid_review_rework_limit:review");
    invalid.steps[2].max_reworks = None;
    invalid.steps[1].max_reworks = Some(1);
    assert_eq!(invalid.validate_template().unwrap_err(), "invalid_review_rework_limit:execute");
}

#[test]
fn definition_save_is_revisioned_and_runs_freeze_a_copy() {
    let repo = Repository::memory();
    let d = definition(true);
    let saved = repo.save_definition(d.clone()).unwrap();
    assert_eq!(saved.revision, 1);
    assert!(repo.save_definition(d).is_err());
    let r = start(&repo, true);
    let mut changed = saved;
    changed.name = "new name".into();
    repo.save_definition(changed).unwrap();
    assert_ne!(repo.run(&r.id).unwrap().definition.name, "new name");
}

#[test]
fn code_review_requires_an_earlier_execution_snapshot() {
    let mut definition = definition(true);
    definition.steps[2].repair_target = None;
    definition.steps[2].inputs.clear();
    definition.steps.swap(0, 2);
    assert_eq!(
        definition.validate().unwrap_err(),
        "review_requires_prior_execution:review"
    );
    definition.steps = vec![definition.steps[0].clone()];
    assert_eq!(
        definition.validate().unwrap_err(),
        "review_requires_prior_execution:review"
    );
}

fn review_without_repair_target(repo: &Repository) -> WorkflowRun {
    let mut definition = definition(true);
    definition.branch = Some("feature/workflow".into());
    definition.steps[2].repair_target = None;
    let sessions = definition.steps.iter().map(|step| {
        (step.id.clone(), format!("{}-{}", step.target.engine, step.id))
    }).collect();
    let start = engine::start(repo, definition, "Fix the UI".into(), None, sessions, Some("C:/source".into()), None, NOW).unwrap();
    let fake = Fake::default();
    let execute = finish(repo, &send(repo, &start, &fake), None, None);
    let review = finish(repo, &send(repo, &execute, &fake), None, Some("reviewed-snapshot"));
    let stopped = finish(repo, &send(repo, &review, &fake), Some(Verdict::ChangesRequested), Some("reviewed-snapshot"));
    assert_eq!(stopped.reason.as_deref(), Some("review_has_no_repair_target"));
    stopped
}

#[test]
fn assign_repair_target_preserves_frozen_review_and_dispatches_one_repair() {
    let repo = Repository::memory();
    let stopped = review_without_repair_target(&repo);
    let now = stopped.updated_at + 1;
    assert_eq!(
        engine::assign_repair_target(&repo, &stopped.id, stopped.revision - 1, "execute", now).unwrap_err(),
        "workflow_revision_conflict"
    );
    assert_eq!(repo.run(&stopped.id).unwrap(), stopped);
    let repaired = engine::assign_repair_target(&repo, &stopped.id, stopped.revision, "execute", now).unwrap();
    let events = repo.events(&stopped.id, stopped.revision).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "repair_target_assigned");
    let details = events[0].details.as_ref().unwrap();
    assert_eq!(details.dispatch_id.as_deref(), Some(stopped.active_attempt().unwrap().dispatch_id.as_str()));
    assert_eq!(details.queued_dispatch_id.as_deref(), Some(repaired.active_attempt().unwrap().dispatch_id.as_str()));
    assert!(details.artifact_id.is_none());
    let budget = details.rework.as_ref().unwrap();
    assert_eq!((budget.used, budget.limit), (1, 2));
    assert_eq!(repaired.status, RunStatus::Running);
    assert_eq!(repaired.current_step, 1);
    assert_eq!(repaired.reworks["review"], 1);
    assert_eq!(repaired.outputs.len(), 1);
    assert_eq!(repaired.outputs["plan"], stopped.outputs["plan"]);
    assert_eq!(repaired.last_review, stopped.last_review);
    assert_eq!(repaired.artifacts, stopped.artifacts);
    assert_eq!(repaired.code_snapshot_id, stopped.code_snapshot_id);
    assert_eq!(repaired.definition_history.last().unwrap(), &stopped.definition);
    assert_eq!(repaired.definition.steps[2].repair_target.as_deref(), Some("execute"));
    assert_eq!(repaired.definition.branch, stopped.definition.branch);
    assert_eq!(repaired.run_workspace, stopped.run_workspace);
    assert_eq!(repaired.sessions, stopped.sessions);
    assert_eq!(repaired.attempts.len(), stopped.attempts.len() + 1);
    assert_eq!(&repaired.attempts[..stopped.attempts.len()], stopped.attempts.as_slice());
    let attempt = repaired.active_attempt().unwrap();
    assert_eq!(attempt.status, AttemptStatus::Queued);
    assert_eq!(attempt.session_id, stopped.sessions["execute"]);
    assert!(attempt.prompt.contains("changes_requested"));
    assert!(attempt.prompt.contains("feature/workflow") && attempt.prompt.contains("C:/source"));
    assert!(attempt.prompt.contains("All code changes and commits in this run must stay on this branch."));
    assert_eq!(
        engine::assign_repair_target(&repo, &stopped.id, repaired.revision, "execute", now).unwrap_err(),
        "workflow_not_awaiting_repair_target"
    );
    let fake = Fake::default();
    let review = finish(&repo, &send(&repo, &repaired, &fake), None, Some("new-snapshot"));
    let success = finish(&repo, &send(&repo, &review, &fake), Some(Verdict::Passed), Some("new-snapshot"));
    assert_eq!(success.status, RunStatus::Succeeded);
    assert_eq!(success.reworks["review"], 1);
    assert_eq!(success.definition.branch, stopped.definition.branch);
}

#[test]
fn assign_repair_target_rejects_stale_evidence_invalid_targets_and_exhausted_budget() {
    let repo = Repository::memory();
    let stopped = review_without_repair_target(&repo);
    let now = stopped.updated_at + 1;
    for target in ["plan", "review", "missing"] {
        assert_eq!(engine::assign_repair_target(&repo, &stopped.id, stopped.revision, target, now).unwrap_err(), "invalid_repair_target");
    }
    assert_eq!(repo.run(&stopped.id).unwrap(), stopped, "no rejected operation may change the definition, bindings or audit trail");
    let mut invalid = stopped.clone();
    invalid.definition.limits.max_reworks = 0;
    assert_eq!(engine::validate_repair_target(&invalid, "execute", now).unwrap_err(), "rework_limit_reached");
    invalid.definition.steps[2].max_reworks = Some(1);
    assert_eq!(engine::validate_repair_target(&invalid, "execute", now).unwrap(), 1);
    invalid.definition.limits.max_reworks = 2;
    invalid.definition.steps[2].max_reworks = Some(0);
    assert_eq!(engine::validate_repair_target(&invalid, "execute", now).unwrap_err(), "rework_limit_reached");
    let mut invalid = stopped.clone();
    invalid.attempts.last_mut().unwrap().outbox = OutboxStatus::Unknown;
    assert_eq!(engine::validate_repair_target(&invalid, "execute", now).unwrap_err(), "settled_review_receipt_mismatch");
    let mut invalid = stopped.clone();
    invalid.code_snapshot_id = Some("different".into());
    assert_eq!(engine::validate_repair_target(&invalid, "execute", now).unwrap_err(), "review_snapshot_stale");
    let mut invalid = stopped;
    let artifact = invalid.artifacts.last_mut().unwrap();
    artifact.body = artifact.body.replace("changes_requested", "passed");
    assert_eq!(engine::validate_repair_target(&invalid, "execute", now).unwrap_err(), "review_artifact_hash_mismatch");
    let artifact = invalid.artifacts.last_mut().unwrap();
    artifact.sha256 = context::hash(&artifact.body);
    assert_eq!(engine::validate_repair_target(&invalid, "execute", now).unwrap_err(), "review_did_not_request_changes");
}

#[test]
fn result_contract_rejects_old_dispatch_multiple_blocks_and_trailing_text() {
    let repo = Repository::memory();
    let r = start(&repo, false);
    let e = event(&r, None, None);
    assert!(parse(&e.body, &e.dispatch_id, Role::Plan).is_ok());
    assert!(parse(&e.body, "old-dispatch", Role::Plan).is_err());
    assert!(parse(&(e.body.clone() + &e.body), &e.dispatch_id, Role::Plan).is_err());
    assert!(parse(&(e.body.clone() + "trailing"), &e.dispatch_id, Role::Plan).is_err());
    assert!(parse(&e.body, &e.dispatch_id, Role::Review).is_err());
}

#[test]
fn high_severity_findings_override_a_claimed_pass() {
    let review = Review {
        verdict: Verdict::Passed,
        findings: vec![Finding {
            severity: Severity::P2,
            file: "app.rs".into(),
            line: Some(1),
            description: "bug".into(),
            impact: "broken".into(),
            suggestion: "fix it".into(),
        }],
    };
    assert_eq!(review.effective_verdict(), Verdict::ChangesRequested);
}

#[test]
fn text_pipeline_hands_off_exact_artifacts_and_releases_leases() {
    let repo = Repository::memory();
    let f = Fake::default();
    let r = start(&repo, false);
    let session = r.sessions["plan"].clone();
    assert_eq!(repo.lease_owner(&session).unwrap(), Some(r.id.clone()));
    let r = send(&repo, &r, &f);
    let r = finish(&repo, &r, None, None);
    assert_eq!(r.current_step, 1);
    assert_eq!(r.active_attempt().unwrap().input_artifacts.len(), 1);
    assert!(r.active_attempt().unwrap().prompt.contains("Deliverable"));
    let r = send(&repo, &r, &f);
    let r = finish(&repo, &r, None, None);
    assert_eq!(r.status, RunStatus::Succeeded);
    assert_eq!(repo.lease_owner(&session).unwrap(), None);
    assert_eq!(f.sent.borrow().len(), 2);
}

#[test]
fn progress_keepalive_and_superseded_never_advance() {
    let repo = Repository::memory();
    let r = send(&repo, &start(&repo, false), &Fake::default());
    for kind in [
        EvidenceKind::Progress,
        EvidenceKind::KeepAlive,
        EvidenceKind::Superseded,
    ] {
        let mut e = event(&r, None, None);
        e.kind = kind;
        let after = engine::observe(&repo, &r.id, &e, NOW + 2).unwrap();
        assert_eq!(after, r);
    }
}

#[test]
fn wrong_session_turn_and_dispatch_are_ignored() {
    let repo = Repository::memory();
    let r = send(&repo, &start(&repo, false), &Fake::default());
    for which in 0..3 {
        let mut e = event(&r, None, None);
        match which {
            0 => e.session_id.push('x'),
            1 => e.turn_id.push('x'),
            _ => e.dispatch_id.push('x'),
        }
        assert_eq!(engine::observe(&repo, &r.id, &e, NOW + 2).unwrap(), r);
    }
}

#[test]
fn completion_before_receipt_and_replayed_completion_are_idempotent() {
    let repo = Repository::memory();
    let r = start(&repo, false);
    let claimed = repo
        .update(&r.id, r.revision, "claim", NOW, |r| {
            let a = r.attempts.last_mut().unwrap();
            a.status = AttemptStatus::Dispatching;
            a.outbox = OutboxStatus::Dispatching;
            Ok(true)
        })
        .unwrap();
    let e = event(&claimed, None, None);
    let done = engine::observe(&repo, &r.id, &e, NOW + 2).unwrap();
    let duplicate = engine::observe(&repo, &r.id, &e, NOW + 3).unwrap();
    assert_eq!(duplicate, done);
    let late_receipt = engine::record_receipt(
        &repo,
        &r.id,
        &e.dispatch_id,
        DeliveryReceipt::Accepted { turn_id: e.turn_id },
        NOW + 4,
    )
    .unwrap();
    assert_eq!(late_receipt, done);
}

#[test]
fn stale_cas_and_duplicate_ticks_cannot_send_twice() {
    let repo = Repository::memory();
    let f = Fake::default();
    let before = start(&repo, false);
    let r = send(&repo, &before, &f);
    assert!(engine::dispatch(&repo, &r.id, before.revision, &f, NOW + 5).is_err());
    assert_eq!(
        engine::dispatch(&repo, &r.id, r.revision, &f, NOW + 6).unwrap(),
        r
    );
    assert_eq!(f.sent.borrow().len(), 1);
}

#[test]
fn busy_retries_are_unsent_and_back_off() {
    let repo = Repository::memory();
    let f = Fake::default();
    *f.receipt.borrow_mut() = Some(DeliveryReceipt::Busy);
    let r = send(&repo, &start(&repo, false), &f);
    assert_eq!(r.active_attempt().unwrap().outbox, OutboxStatus::Pending);
    assert_eq!(r.active_attempt().unwrap().not_before, NOW + 2001);
    let before = r.revision;
    let r = engine::dispatch(&repo, &r.id, r.revision, &f, NOW + 1000).unwrap();
    assert_eq!(r.revision, before);
    let r = engine::dispatch(&repo, &r.id, r.revision, &f, NOW + 2001).unwrap();
    assert_eq!(r.active_attempt().unwrap().not_before, NOW + 6001);
    let r = engine::dispatch(&repo, &r.id, r.revision, &f, NOW + 62_001).unwrap();
    assert_eq!(r.status, RunStatus::NeedsInput);
    let events = repo.events(&r.id, 0).unwrap();
    let receipts: Vec<_> = events.iter().filter(|event| event.kind == "delivery_recorded")
        .map(|event| event.details.as_ref().unwrap()).collect();
    assert_eq!(receipts.len(), 3);
    assert!(receipts.iter().all(|details| {
        details.dispatch_id.as_deref() == Some(r.attempts[0].dispatch_id.as_str())
            && details.outbox == Some(OutboxStatus::Pending)
            && details.queued_dispatch_id.is_none()
    }));
    assert_eq!(receipts[2].reason.as_deref(), Some("client_busy_timeout"));
}

#[test]
fn unknown_delivery_is_never_blindly_retried() {
    let repo = Repository::memory();
    let f = Fake::default();
    *f.receipt.borrow_mut() = Some(DeliveryReceipt::Unknown {
        reason: "socket dropped after write".into(),
    });
    let r = send(&repo, &start(&repo, false), &f);
    assert_eq!(r.status, RunStatus::NeedsReconcile);
    assert_eq!(repo.recover(NOW + 9).unwrap(), 0);
    assert_eq!(repo.run(&r.id).unwrap(), r, "restart must preserve the exact delivery error");
    assert_eq!(
        engine::dispatch(&repo, &r.id, r.revision, &f, NOW + 10).unwrap(),
        r
    );
    assert!(engine::resume(&repo, &r.id, r.revision, NOW + 11).is_err());
    let r = engine::reconcile(&repo, &r.id, r.revision, &f, NOW + 12).unwrap();
    assert_eq!(r.status, RunStatus::NeedsReconcile);
    assert_eq!(f.sent.borrow().len(), 1);
}

#[test]
fn positively_unsent_reconciliation_pauses_before_resending() {
    let repo = Repository::memory();
    let f = Fake::default();
    *f.receipt.borrow_mut() = Some(DeliveryReceipt::Unknown {
        reason: "timeout".into(),
    });
    let r = send(&repo, &start(&repo, false), &f);
    *f.observation.borrow_mut() = DeliveryObservation::NotSent;
    let r = engine::reconcile(&repo, &r.id, r.revision, &f, NOW + 5).unwrap();
    assert_eq!(r.status, RunStatus::Paused);
    assert_eq!(r.active_attempt().unwrap().outbox, OutboxStatus::Pending);
}

#[test]
fn legacy_review_config_failure_reconciles_only_an_unsent_draft_and_preserves_the_snapshot() {
    use serde_json::json;

    let profile = tempfile::tempdir().unwrap();
    let store = crate::store::Store::load(profile.path().to_path_buf());
    let repo = Repository::memory();
    let f = Fake::default();
    let mut d = definition(true);
    d.steps[2].target.engine = "chatgpt".into();
    d.steps[2].target.transport = Some("silent".into());
    let plan = send(&repo, &start_definition(&repo, d), &f);
    let execution = send(&repo, &finish(&repo, &plan, None, None), &f);
    let mut result = event(&execution, None, Some("original-snapshot"));
    result.code_diff = Some(format!("diff --git a/file b/file\n{}", "+line\n".repeat(15_000)));
    let review = engine::observe(&repo, &execution.id, &result, execution.updated_at + 1).unwrap();
    let reason = "failed to load configuration: invalid transport\nin `mcp_servers.linger`\n";
    *f.receipt.borrow_mut() = Some(DeliveryReceipt::Unknown { reason: reason.into() });
    let run = send(&repo, &review, &f);
    assert_eq!(repo.recover(NOW + 12).unwrap(), 0);
    let a = run.active_attempt().unwrap();
    assert!(a.review_evidence.is_some());
    let draft = json!({
        "id":a.session_id,"title":"Review","platform":"chatgpt","pageThreadId":"","draft":true,
        "workflowStepSeed":true,"chatgptWorkflowReview":true,"chatgptTransport":"silent",
        "chatgptNativeState":"idle","chatgptNativeOwnedJobName":"old-process","messages":[]
    });
    let install = |value| store.mutate_sessions(|data| {
        data.sessions = vec![serde_json::from_value(value).unwrap()];
    }).unwrap();
    let confirmed = |r: &WorkflowRun| runtime::legacy_review_config_not_sent(&repo, &store, r, r.active_attempt().unwrap());
    assert!(!confirmed(&run));
    for (key, value) in [
        ("chatgptNativeReceipt", json!({"status":"sending"})),
        ("chatgptNativeDeliveries", json!({"other":{"status":"accepted"}})),
        ("chatgptNativeDeliveries", json!(null)), ("chatgptThreadId", json!("thread")),
        ("pageThreadId", json!("existing")), ("chatgptReviewEvidenceThreadId", json!("old")),
        ("chatgptNativeTurnId", json!("turn")), ("chatgptNativeState", json!("running")),
        ("chatgptTransport", json!("desktop")), ("chatgptNativeConnection", json!("sharedOwner")),
        ("draft", json!(false)), ("workflowStepSeed", json!(false)), ("chatgptWorkflowReview", json!(false)),
    ] {
        let mut changed = draft.clone();
        changed[key] = value;
        install(changed);
        assert!(!confirmed(&run), "{key}");
    }
    install(draft.clone());
    store.op_append_message(&a.session_id, "user".into(), "previous".into(), true).unwrap();
    assert!(!confirmed(&run));
    install(draft);
    for other in ["socket closed", "failed to load configuration: invalid transport in `mcp_servers.other`",
        "[delivery_unknown] failed to load configuration: invalid transport in `mcp_servers.linger`"] {
        let mut changed = run.clone();
        changed.reason = Some(other.into());
        assert!(!confirmed(&changed));
    }
    let mut changed = run.clone();
    changed.attempts.last_mut().unwrap().dispatch_id = "different".into();
    assert!(!confirmed(&changed));
    let mut changed = run.clone();
    changed.sessions.clear();
    assert!(!confirmed(&changed));
    let mut changed = run.clone();
    changed.attempts.last_mut().unwrap().turn_id = Some("already-sent".into());
    assert!(!confirmed(&changed));
    let mut evidence = event(&run, None, None);
    evidence.kind = EvidenceKind::Progress;
    repo.enqueue_native(&run.id, &evidence).unwrap();
    assert!(!confirmed(&run));
    repo.ack_native(&repo.native_events().unwrap()[0].0).unwrap();
    assert!(confirmed(&run));

    // The exact legacy proof, unlike generic NotSent, resumes automatically.
    *f.observation.borrow_mut() = DeliveryObservation::LegacyReviewConfigNotSent { dispatch_id: "other".into() };
    assert_eq!(engine::reconcile(&repo, &run.id, run.revision, &f, NOW + 19).unwrap(), run);
    *f.observation.borrow_mut() = DeliveryObservation::LegacyReviewConfigNotSent { dispatch_id: a.dispatch_id.clone() };
    let resumed = engine::reconcile(&repo, &run.id, run.revision, &f, NOW + 20).unwrap();
    assert_eq!(resumed.status, RunStatus::Running);
    assert_eq!(resumed.active_attempt().unwrap().outbox, OutboxStatus::Pending);
    assert_eq!(f.sent.borrow().len(), 3, "reconciling must not send");
    assert!(engine::reconcile(&repo, &run.id, run.revision, &f, NOW + 21).is_err());
    assert!(resumed.reason.is_none());
    *f.receipt.borrow_mut() = None;
    let sent = send(&repo, &resumed, &f);
    assert_eq!(sent.status, RunStatus::Running);
    assert_eq!(sent.attempts[..2], run.attempts[..2]);
    assert_eq!(sent.attempts.len(), 3);
    assert_eq!(sent.artifacts, run.artifacts);
    assert_eq!(sent.code_snapshot_id, run.code_snapshot_id);
    let active = sent.active_attempt().unwrap();
    assert_eq!(active.dispatch_id, a.dispatch_id);
    assert_eq!(active.prompt_hash, a.prompt_hash);
    assert_eq!(active.review_evidence, a.review_evidence);
    assert_eq!(send(&repo, &sent, &f), sent);
    assert_eq!(f.sent.borrow().len(), 4);
}

#[test]
fn accepted_review_with_proven_terminal_failure_retries_only_the_review() {
    let repo = Repository::memory();
    let fake = Fake::default();
    let plan = send(&repo, &start(&repo, true), &fake);
    let execution = send(&repo, &finish(&repo, &plan, None, None), &fake);
    let review = finish(&repo, &execution, None, Some("snapshot"));
    let dispatch = review.active_attempt().unwrap().dispatch_id.clone();
    *fake.receipt.borrow_mut() = Some(DeliveryReceipt::Accepted { turn_id: dispatch.clone() });
    let review = send(&repo, &review, &fake);
    let mut event = event(&review, None, None);
    event.kind = EvidenceKind::Disconnected;
    let review = engine::observe(&repo, &review.id, &event, NOW + 10).unwrap();
    assert_eq!(review.status, RunStatus::NeedsReconcile);
    *fake.observation.borrow_mut() = DeliveryObservation::ReviewEnded { dispatch_id: "other".into(), outcome: "interrupted" };
    assert_eq!(engine::reconcile(&repo, &review.id, review.revision, &fake, NOW + 11).unwrap(), review);
    *fake.observation.borrow_mut() = DeliveryObservation::ReviewEnded { dispatch_id: dispatch.clone(), outcome: "interrupted" };
    let failed = engine::reconcile(&repo, &review.id, review.revision, &fake, NOW + 12).unwrap();
    assert_eq!(failed.status, RunStatus::NeedsInput);
    assert_eq!(failed.reason.as_deref(), Some("client_turn_failed:review_interrupted"));
    assert_eq!(failed.active_attempt().unwrap().outbox, OutboxStatus::Accepted);
    let retry = engine::answer(&repo, &failed.id, failed.revision, "retry review".into(), NOW + 13).unwrap();
    assert_eq!(&retry.attempts[..review.current_step], &review.attempts[..review.current_step]);
    assert_eq!(retry.code_snapshot_id, review.code_snapshot_id);
    assert_eq!(retry.current_step, review.current_step);
    assert_ne!(retry.active_attempt().unwrap().dispatch_id, dispatch);
}

#[test]
fn pause_allows_completion_but_prevents_next_dispatch() {
    let repo = Repository::memory();
    let f = Fake::default();
    let r = send(&repo, &start(&repo, false), &f);
    let r = engine::pause(&repo, &r.id, r.revision, NOW + 2).unwrap();
    let r = finish(&repo, &r, None, None);
    assert_eq!(r.status, RunStatus::Paused);
    let r = engine::dispatch(&repo, &r.id, r.revision, &f, NOW + 4).unwrap();
    assert_eq!(f.sent.borrow().len(), 1);
    let r = engine::resume(&repo, &r.id, r.revision, NOW + 5).unwrap();
    assert_eq!(
        send(&repo, &r, &f).active_attempt().unwrap().status,
        AttemptStatus::Running
    );
}

#[test]
fn rebinding_a_confirmed_failed_silent_review_preserves_the_receipt_and_execution() {
    let repo = Repository::memory();
    let fake = Fake::default();
    let mut definition = definition(true);
    definition.steps[2].target.engine = "chatgpt".into();
    definition.steps[2].target.transport = Some("silent".into());
    let sessions = definition.steps.iter().map(|s| (s.id.clone(), format!("{}-{}", s.target.engine, s.id))).collect();
    let run = engine::start(&repo, definition, "Review".into(), None, sessions, Some("C:/project".into()), None, NOW).unwrap();
    let execute = finish(&repo, &send(&repo, &run, &fake), None, None);
    let review = finish(&repo, &send(&repo, &execute, &fake), None, Some("original-snapshot"));
    let dispatch = review.active_attempt().unwrap().dispatch_id.clone();
    *fake.receipt.borrow_mut() = Some(DeliveryReceipt::Accepted { turn_id: dispatch.clone() });
    let running = send(&repo, &review, &fake);
    let mut disconnected = event(&running, None, None);
    disconnected.kind = EvidenceKind::Disconnected;
    let unknown = engine::observe(&repo, &running.id, &disconnected, NOW + 10).unwrap();
    assert!(super::runtime::interrupted_dedicated_review(&unknown).is_none());
    *fake.observation.borrow_mut() = DeliveryObservation::ReviewEnded { dispatch_id: dispatch, outcome: "interrupted" };
    let failed = engine::reconcile(&repo, &unknown.id, unknown.revision, &fake, NOW + 11).unwrap();
    assert!(super::runtime::interrupted_dedicated_review(&failed).is_some());
    let mut selected = failed.clone();
    selected.definition.steps[2].target.session_id = Some(selected.sessions["review"].clone());
    assert!(super::runtime::interrupted_dedicated_review(&selected).is_none());
    let rebound = repo.update(&failed.id, failed.revision, "pending_step_changed", NOW + 12, |r| {
        let definition = r.definition.clone();
        let current_step = r.current_step;
        super::runtime::set_step_binding(r, definition, current_step, "chatgpt-fresh-review".into())?;
        Ok(true)
    }).unwrap();
    assert!(super::runtime::interrupted_dedicated_review(&rebound).is_none());
    assert_eq!(rebound.status, RunStatus::NeedsInput);
    assert_eq!(rebound.attempts, failed.attempts);
    let retry = engine::answer(&repo, &rebound.id, rebound.revision, "retry".into(), NOW + 13).unwrap();
    assert_eq!(&retry.attempts[..rebound.attempts.len()], rebound.attempts.as_slice());
    assert_eq!(retry.active_attempt().unwrap().session_id, "chatgpt-fresh-review");
    assert_eq!(retry.sessions["execute"], failed.sessions["execute"]);
    assert_eq!(retry.code_snapshot_id, failed.code_snapshot_id);
}

#[test]
fn stopping_retains_lease_until_client_confirms() {
    let repo = Repository::memory();
    let f = Fake::default();
    let r = send(&repo, &start(&repo, false), &f);
    let session = r.sessions["plan"].clone();
    let r = engine::stop(&repo, &r.id, r.revision, NOW + 2).unwrap();
    assert_eq!(r.status, RunStatus::Stopping);
    assert!(repo.lease_owner(&session).unwrap().is_some());
    assert_eq!(engine::cancel(&repo, &r.id, &f, NOW + 3).unwrap(), r);
    f.cancelled.set(true);
    let r = engine::cancel(&repo, &r.id, &f, NOW + 4).unwrap();
    assert_eq!(r.status, RunStatus::Stopped);
    assert!(repo.lease_owner(&session).unwrap().is_none());
    assert_eq!(finish(&repo, &r, None, None), r);
}

#[test]
fn stop_queued_run_cancels_outbox_without_calling_transport() {
    let repo = Repository::memory();
    let r = start(&repo, false);
    let r = engine::stop(&repo, &r.id, r.revision, NOW + 1).unwrap();
    assert_eq!(r.status, RunStatus::Stopped);
    assert_eq!(r.active_attempt().unwrap().outbox, OutboxStatus::Cancelled);
}

#[test]
fn pause_racing_send_preserves_the_acceptance_receipt() {
    struct Pausing<'a> {
        repo: &'a Repository,
        id: String,
    }
    impl WorkflowAdapter for Pausing<'_> {
        fn send(&self, _: &StepAttempt) -> DeliveryReceipt {
            let r = self.repo.run(&self.id).unwrap();
            engine::pause(self.repo, &self.id, r.revision, NOW + 2).unwrap();
            DeliveryReceipt::Accepted {
                turn_id: "native-turn".into(),
            }
        }
        fn reconcile(&self, _: &StepAttempt) -> DeliveryObservation {
            DeliveryObservation::Unknown
        }
        fn cancel(&self, _: &StepAttempt) -> bool {
            false
        }
    }
    let repo = Repository::memory();
    let r = start(&repo, false);
    let adapter = Pausing {
        repo: &repo,
        id: r.id.clone(),
    };
    let r = engine::dispatch(&repo, &r.id, r.revision, &adapter, NOW + 1).unwrap();
    assert_eq!(r.status, RunStatus::Paused);
    assert_eq!(
        r.active_attempt().unwrap().turn_id.as_deref(),
        Some("native-turn")
    );
    assert_eq!(r.active_attempt().unwrap().outbox, OutboxStatus::Accepted);
    assert_eq!(r.updated_at, NOW + 2);
}

#[test]
fn evidence_reviewers_receive_frozen_changes_and_can_request_and_approve_rework() {
    for (reviewer, reviewer_session) in [
        ("chatgpt", "chatgpt-review"),
        ("antigravity", "antigravity-review"),
        ("kiro", "kiro-review"),
        ("cursor", "aa11bb22-aaaa-bbbb-cccc-112233445566"),
        ("grok-bot", "grokbot-review"),
    ] {
        let repo = Repository::memory();
        let client = Fake::default();
        let mut definition = definition(true);
        let target = &mut definition.steps[2].target;
        target.engine = reviewer.into();
        target.session_id = Some(reviewer_session.into());
        let sessions = [
            ("plan", "chatgpt-plan"),
            ("execute", "grok-execute"),
            ("review", reviewer_session),
        ].into_iter().map(|(step, session)| (step.into(), session.into())).collect();
        let run = engine::start(&repo, definition, "Fix the title".into(), None, sessions,
            Some("C:/project".into()), Some("C:/private-snapshot".into()), NOW).unwrap();
        let mut run = finish(&repo, &send(&repo, &run, &client), None, None);
        for (snapshot, diff, verdict) in [
            ("snapshot-1", "+wrong title", Verdict::ChangesRequested),
            ("snapshot-2", "+corrected title", Verdict::Passed),
        ] {
            assert_eq!(run.current_step, 1, "{reviewer}");
            run = send(&repo, &run, &client);
            let mut output = event(&run, None, Some(snapshot));
            output.code_diff = Some(diff.into());
            output.verification = Some(serde_json::json!({"status":"passed","snapshot":snapshot}));
            run = engine::observe(&repo, &run.id, &output, run.updated_at + 1).unwrap();
            let review = run.active_attempt().unwrap();
            assert_eq!(review.session_id, reviewer_session);
            let input = review.prompt.split_once("Input data (quoted JSON):\n").unwrap().1;
            let data: serde_json::Value = serde_json::Deserializer::from_str(input)
                .into_iter().next().unwrap().unwrap();
            assert!(data.get("runWorkspace").unwrap().is_null());
            assert_eq!(data["codeSnapshotId"], snapshot);
            assert_eq!(data["codeDiff"], diff);
            assert_eq!(data["verificationEvidence"]["snapshot"], snapshot);
            run = finish(&repo, &send(&repo, &run, &client), Some(verdict), Some(snapshot));
        }
        assert_eq!(run.status, RunStatus::Succeeded, "{reviewer}");
        assert_eq!(run.reworks["review"], 1);
    }
}

#[test]
fn workflow_repair_loop_invalidates_stale_outputs_and_keeps_review_feedback() {
    let repo = Repository::memory();
    let f = Fake::default();
    let r = send(&repo, &start(&repo, true), &f);
    let r = finish(&repo, &r, None, None);
    let r = send(&repo, &r, &f);
    let r = finish(&repo, &r, None, Some("snapshot-1"));
    let r = send(&repo, &r, &f);
    let r = finish(
        &repo,
        &r,
        Some(Verdict::ChangesRequested),
        Some("snapshot-1"),
    );
    assert_eq!(r.current_step, 1);
    assert!(!r.outputs.contains_key("execute"));
    assert!(!r.outputs.contains_key("review"));
    assert!(r.outputs.contains_key("plan"));
    assert!(r
        .active_attempt()
        .unwrap()
        .prompt
        .contains("changes_requested"));
    let r = send(&repo, &r, &f);
    let r = finish(&repo, &r, None, Some("snapshot-2"));
    let r = send(&repo, &r, &f);
    let r = finish(&repo, &r, Some(Verdict::Passed), Some("snapshot-2"));
    assert_eq!(r.status, RunStatus::Succeeded);
    assert_eq!(r.artifacts.len(), 5);
    assert_eq!(r.reworks["review"], 1);
}

#[test]
fn executor_report_backfill_is_atomic_and_only_changes_future_handoffs() {
    use serde_json::json;
    let repo = Repository::memory();
    let client = Fake::default();
    let plan = send(&repo, &start(&repo, true), &client);
    let execute = send(&repo, &finish(&repo, &plan, None, None), &client);
    let dispatch = execute.active_attempt().unwrap().dispatch_id.clone();
    let checks = json!({"snapshotId":"frozen","status":"not_run","commands":[]});
    let bundle = json!({"snapshot":"frozen","diff":"+data","checks":checks});
    let key = format!("snapshot:{dispatch}");
    repo.put_meta(&key, &bundle).unwrap();
    let mut completion = event(&execute, None, Some("frozen"));
    completion.verification = Some(checks.clone());
    let reviewing = engine::observe(&repo, &execute.id, &completion, execute.updated_at + 1).unwrap();
    assert!(super::runtime::attach_saved_verification(&repo, &execute.id).is_err());
    let settled = finish(&repo, &send(&repo, &reviewing, &client), Some(Verdict::Blocked), Some("frozen"));
    let report = json!({"source":"executor","snapshotId":"frozen","dispatchId":dispatch,
        "commands":[{"argv":["git","--version"],"status":"passed","exitCode":0}]});
    let at = settled.updated_at + 1;
    let wrong = json!({"snapshotId":"different"});
    assert!(repo.attach_snapshot_report(&settled, &dispatch, wrong, at).is_err());
    assert_eq!(repo.meta(&key).unwrap().unwrap(), bundle);
    assert_eq!(repo.run(&settled.id).unwrap(), settled);
    let linked = repo.attach_snapshot_report(&settled, &dispatch, report.clone(), at).unwrap();
    assert_eq!(linked.verification["executorReport"], report);
    assert_eq!(linked.verification["commands"], checks["commands"]);
    assert_eq!(linked.verification["status"], "not_run");
    assert_eq!(repo.meta(&key).unwrap().unwrap()["checks"], linked.verification);
    assert_eq!(linked.attempts, settled.attempts);
    assert_eq!(linked.artifacts, settled.artifacts);
    assert_eq!(linked.reason, settled.reason);
    assert_eq!(linked.status, RunStatus::NeedsInput);
    assert!(repo.attach_snapshot_report(&settled, &dispatch, report, at).is_err());
    let retried = engine::answer(&repo, &linked.id, linked.revision, "Check the attached log".into(), at + 1).unwrap();
    assert!(retried.active_attempt().unwrap().prompt.contains("\"executorReport\""));
}

#[test]
fn rework_limit_cannot_be_bypassed_by_automatic_retries() {
    let repo = Repository::memory();
    let f = Fake::default();
    let r = finish(&repo, &send(&repo, &start(&repo, true), &f), None, None);
    let mut r = r;
    for n in 0..3 {
        r = send(&repo, &r, &f);
        r = finish(&repo, &r, None, Some(&format!("snapshot-{n}")));
        r = send(&repo, &r, &f);
        r = finish(
            &repo,
            &r,
            Some(Verdict::ChangesRequested),
            Some(&format!("snapshot-{n}")),
        );
    }
    assert_eq!(r.status, RunStatus::NeedsInput);
    assert_eq!(r.reason.as_deref(), Some("rework_limit_reached"));
    assert_eq!(r.reworks["review"], 2);
}

#[test]
fn chat_repair_reviews_only_its_completed_turn_and_stops_at_the_original_review() {
    let repo = Repository::memory();
    let client = Fake::default();
    let mut d = definition(true);
    let mut intermediate = d.steps[0].clone();
    intermediate.id = "handoff".into();
    intermediate.role = Role::Text;
    intermediate.inputs = vec![d.steps[1].id.clone()];
    d.steps[2].inputs = vec![intermediate.id.clone()];
    d.steps[2].max_reworks = Some(0);
    d.steps.insert(2, intermediate);
    let mut later = d.steps[2].clone();
    later.id = "publish".into();
    d.steps.push(later);
    let initial = start_definition(&repo, d);
    let execute = finish(&repo, &send(&repo, &initial, &client), None, None);
    let handoff = finish(&repo, &send(&repo, &execute, &client), None, Some("reviewed-tree"));
    let review = finish(&repo, &send(&repo, &handoff, &client), None, None);
    let reviewer = review.active_attempt().unwrap().session_id.clone();
    let exhausted = finish(&repo, &send(&repo, &review, &client), Some(Verdict::ChangesRequested), Some("reviewed-tree"));
    let sidebar = repo.sidebar_runs().unwrap();
    assert_eq!(sidebar[0].chat_repair().unwrap().stage, "awaiting_takeover");
    let stopped = engine::stop(&repo, &exhausted.id, exhausted.revision, NOW + 30).unwrap();
    let ready = repo.update_with_writer_check(&stopped.id, stopped.revision, "writers_settled", NOW + 31, true, |_| Ok(false)).unwrap();
    let sidebar = repo.sidebar_runs().unwrap();
    let chat = sidebar[0].chat_repair().unwrap();
    assert_eq!(chat.session_id, Some(execute.active_attempt().unwrap().session_id.as_str()));
    assert_eq!(chat.review_session_id, Some(reviewer.as_str()));
    assert_eq!(chat.stage, "ready");
    assert_eq!(chat.writer_check, Some(true));
    let mut request = ChatRepairRequest { review_id: ready.last_review.clone().unwrap(), session_id: reviewer.clone(),
        instruction: "先修复重试，再验证".into(), target_step: None };
    let start_repair = |req: &ChatRepairRequest| {
        let action = ManualReviewAction::Repair(req);
        let sessions = engine::manual_review_sessions(&ready, action, |id| Ok(id.to_owned()))?;
        engine::submit_manual_review(&repo, &ready.id, ready.revision, NOW + 32, action, sessions)
    };
    assert!(start_repair(&request).is_err());
    request.session_id = execute.active_attempt().unwrap().session_id.clone();
    let repair = start_repair(&request).unwrap();
    assert!(start_repair(&request).is_err());
    assert_eq!(repair.current_step, 1);
    assert!(repair.active_attempt().unwrap().prompt.contains(&request.instruction));
    assert_eq!(repair.reworks, ready.reworks);
    let sidebar = repo.sidebar_runs().unwrap();
    let chat = sidebar[0].chat_repair().unwrap();
    assert_eq!(chat.stage, "repairing");
    assert_eq!(chat.review_session_id, Some(reviewer.as_str()));
    let sent = send(&repo, &repair, &client);
    let mut question = event(&sent, None, Some("partial-tree"));
    question.body = question.body.replace("\"completed\"", "\"needs_input\"");
    let waiting = engine::observe(&repo, &sent.id, &question, NOW + 34).unwrap();
    assert_eq!(waiting.status, RunStatus::NeedsInput);
    assert_eq!(waiting.current_step, 1);
    assert_eq!(repo.sidebar_runs().unwrap()[0].chat_repair().unwrap().stage, "needs_input");
    let answered = engine::answer(&repo, &waiting.id, waiting.revision, "继续验证重试".into(), NOW + 35).unwrap();
    let fixed = send(&repo, &answered, &client);
    let fresh = finish(&repo, &fixed, None, Some("repaired-tree"));
    assert_eq!(fresh.current_step, 3);
    assert_eq!(repo.sidebar_runs().unwrap()[0].chat_repair().unwrap().stage, "reviewing");
    assert_eq!(fresh.active_attempt().unwrap().session_id, reviewer);
    assert!(fresh.active_attempt().unwrap().prompt.contains("repaired-tree"));
    assert_eq!(fresh.active_attempt().unwrap().input_artifacts, vec![fresh.outputs["execute"].clone()]);
    assert!(!fresh.outputs.contains_key("handoff"));
    assert_eq!(finish(&repo, &fixed, None, Some("repaired-tree")).revision, fresh.revision);
    let done = finish(&repo, &send(&repo, &fresh, &client), Some(Verdict::ChangesRequested), Some("repaired-tree"));
    assert_eq!(done.reason.as_deref(), Some("manual_review_changes_requested"));
    assert_eq!(done.status, RunStatus::Stopped);
    assert_ne!(done.last_review, ready.last_review);
    assert_eq!(done.current_step, 3);
    assert!(repo.pending_dispatches(NOW + 100).unwrap().is_empty());
    assert_eq!(repo.sidebar_runs().unwrap()[0].chat_repair().unwrap().stage, "changes_requested");
}

#[test]
fn first_review_can_resume_with_evidence_once_after_the_answer_receipt_is_lost() {
    let repo = Repository::memory();
    let client = Fake::default();
    let initial = start(&repo, true);
    let execute = finish(&repo, &send(&repo, &initial, &client), None, None);
    let review = finish(&repo, &send(&repo, &execute, &client), None, Some("frozen-tree"));
    let blocked = finish(&repo, &send(&repo, &review, &client), Some(Verdict::Blocked), Some("frozen-tree"));
    let sidebar = repo.sidebar_runs().unwrap();
    assert_eq!(sidebar[0].chat_repair().unwrap().stage, "review_evidence");
    let answer = |text: &str| engine::answer_review_question(
        &repo, &blocked.id, blocked.revision, blocked.revision, text.into(), NOW + 20, None,
    );
    let resumed = answer("Verification output is available.").unwrap();
    assert_eq!(answer("Verification output is available.").unwrap(), resumed);
    assert!(answer("A different answer").is_err());
    assert_eq!(resumed.user_answers.len(), 1);
    assert_eq!(resumed.current_step, blocked.current_step);
    assert_eq!(resumed.code_snapshot_id, blocked.code_snapshot_id);
    assert_eq!(resumed.active_attempt().unwrap().step_index, review.current_step);
}

#[test]
fn earlier_chat_repair_receipt_survives_new_snapshot_and_restart() {
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }
    let root = Fixture(std::env::temp_dir().join(crate::store::gen_id("linger-repair-receipt")));
    std::fs::create_dir_all(&root.0).unwrap();
    let db = root.0.join("workflows.db");
    let repo = Repository::open(&db).unwrap();
    let client = Fake::default();
    let waiting = review_without_repair_target(&repo);
    let stopped = engine::stop(&repo, &waiting.id, waiting.revision, NOW + 20).unwrap();
    let ready = repo.update_with_writer_check(&stopped.id, stopped.revision, "writers_settled", NOW + 21, true, |_| Ok(false)).unwrap();
    let mut request = ChatRepairRequest {
        review_id: ready.last_review.clone().unwrap(),
        session_id: ready.sessions["execute"].clone(),
        instruction: "  Fix this review.  ".into(),
        target_step: Some("execute".into()),
    };
    let repair = ManualReviewAction::Repair(&request);
    let resolve = |id: &str| Ok(id.to_owned());
    let sessions = engine::manual_review_sessions(&ready, repair, resolve).unwrap();
    let repairing = engine::submit_manual_review(&repo, &ready.id, ready.revision, NOW + 22, repair, sessions).unwrap();
    let review = finish(&repo, &send(&repo, &repairing, &client), None, Some("repaired-tree"));
    let reviewed = finish(&repo, &send(&repo, &review, &client), Some(Verdict::ChangesRequested), Some("repaired-tree"));
    let reviewed = repo.update_with_writer_check(&reviewed.id, reviewed.revision, "writers_settled", NOW + 30, true, |_| Ok(false)).unwrap();
    let snapshot = ManualReviewAction::Snapshot;
    let sessions = engine::manual_review_sessions(&reviewed, snapshot, resolve).unwrap();
    let pending = engine::submit_manual_review(&repo, &reviewed.id, reviewed.revision, NOW + 31, snapshot, sessions).unwrap();
    drop(repo);
    let repo = Repository::open(&db).unwrap();
    let stored = repo.run(&pending.id).unwrap();
    assert!(stored.manual_review.as_ref().unwrap().repair.is_none());
    assert!(stored.received_repair(ready.revision, &request));
    assert!(!stored.received_repair(reviewed.revision, &request));
    request.instruction = "Fix a different issue.".into();
    assert!(!stored.received_repair(ready.revision, &request));
    request.instruction = "Fix this review.".into();
    request.target_step = None;
    assert!(!stored.received_repair(ready.revision, &request));
    request.target_step = Some("execute".into());
    request.session_id = "another-executor".into();
    assert!(!stored.received_repair(ready.revision, &request));
    assert_eq!(stored.attempts, pending.attempts);
}

#[test]
fn review_followup_rebinds_rekeyed_sessions_and_protects_them_until_closed() {
    let repo = Repository::memory();
    let dir = std::env::temp_dir().join(crate::store::gen_id("linger-review-bindings"));
    let store = crate::store::Store::load(dir.clone());
    let client = Fake::default();
    let pending = review_without_repair_target(&repo);
    let stopped = engine::stop(&repo, &pending.id, pending.revision, NOW + 20).unwrap();
    let stopped = repo.update_with_writer_check(&stopped.id, stopped.revision, "writers_settled", NOW + 21, true, |_| Ok(false)).unwrap();
    let original_reviewer = &stopped.sessions["review"];
    let original_executor = &stopped.sessions["execute"];
    for id in [original_reviewer, original_executor] { store.op_upsert_empty_session(id).unwrap(); }
    let reviewer = format!("{original_reviewer}-current");
    let executor = format!("{original_executor}-current");
    store.op_rekey_session(original_reviewer, &reviewer).unwrap();
    store.op_rekey_session(original_executor, &executor).unwrap();
    let original_ids = [original_executor.as_str(), original_reviewer.as_str()].into_iter().collect();
    assert_eq!(repo.removal_blockers(&original_ids).unwrap().len(), 2);
    let resolve = |id: &str| crate::session_list::resolve_workflow_session(&store, id, None);
    let request = ChatRepairRequest { review_id: stopped.last_review.clone().unwrap(),
        session_id: executor.clone(), instruction: "Fix the review findings.".into(), target_step: Some("execute".into()) };
    let action = ManualReviewAction::Repair(&request);
    let sessions = engine::manual_review_sessions(&stopped, action, resolve).unwrap();
    let repairing = engine::submit_manual_review(&repo, &stopped.id, stopped.revision, NOW + 22, action, sessions).unwrap();
    assert_eq!(repairing.active_attempt().unwrap().session_id, executor);
    assert_eq!(repairing.definition.steps[2].repair_target.as_deref(), Some("execute"));
    assert_eq!(&repairing.attempts[..stopped.attempts.len()], stopped.attempts.as_slice());
    let review = finish(&repo, &send(&repo, &repairing, &client), None, Some("repaired-snapshot"));
    assert_eq!(review.active_attempt().unwrap().session_id, reviewer);
    let blocked = finish(&repo, &send(&repo, &review, &client), Some(Verdict::Blocked), Some("repaired-snapshot"));
    let blocked = repo.update_with_writer_check(&blocked.id, blocked.revision, "writers_settled", NOW + 30, true, |_| Ok(false)).unwrap();
    assert!(engine::manual_review_sessions(&blocked, action, resolve).is_err());
    let evidence = ManualReviewAction::Evidence("The output shows the original failure is covered.");
    let sessions = engine::manual_review_sessions(&blocked, evidence, resolve).unwrap();
    let reviewing = engine::submit_manual_review(&repo, &blocked.id, blocked.revision, NOW + 31, evidence, sessions).unwrap();
    assert!(reviewing.received_answer(blocked.revision, "The output shows the original failure is covered."));
    assert_eq!(reviewing.current_step, review.current_step);
    assert_eq!(reviewing.code_snapshot_id, blocked.code_snapshot_id);
    assert!(!reviewing.manual_review_snapshot_pending());
    let done = finish(&repo, &send(&repo, &reviewing, &client), Some(Verdict::ChangesRequested), Some("repaired-snapshot"));
    let current_ids = [executor.as_str(), reviewer.as_str()].into_iter().collect();
    assert_eq!(repo.removal_blockers(&current_ids).unwrap().len(), 2);
    let closed = engine::finish_review_followup(&repo, &done.id, done.revision, NOW + 40).unwrap();
    assert_eq!(closed.last_review, done.last_review);
    assert_eq!(closed.artifacts, done.artifacts);
    assert!(repo.removal_blockers(&current_ids).unwrap().is_empty());
    assert!(engine::manual_review_sessions(&closed, ManualReviewAction::Snapshot, resolve).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn manual_review_freezes_repaired_code_and_never_resumes_automatic_steps() {
    use std::{fs, path::PathBuf};
    use super::workspace::{display_path, Workspace};

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }
    let root = Fixture(std::env::temp_dir().join(crate::store::gen_id("linger-manual-review-")));
    let source = root.0.join("project");
    fs::create_dir_all(&source).unwrap();
    let git = |args: &[&str]| {
        let output = crate::commands::no_window_command("git").current_dir(&source).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "-b", "main"]);
    fs::write(source.join("app.txt"), "baseline\n").unwrap();
    git(&["add", "app.txt"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@localhost", "commit", "-m", "baseline"]);
    let workspace = Workspace::prepare(&source, &root.0.join("data"), &[], "main").unwrap();
    let db = root.0.join("workflows.db");
    let repo = Repository::open(&db).unwrap();
    let client = Fake::default();
    let mut def = definition(true);
    def.workspace = Some(display_path(&source));
    def.branch = Some("main".into());
    def.steps[2].max_reworks = Some(0);
    let mut later = def.steps[0].clone();
    later.id = "later".into();
    later.role = Role::Text;
    later.inputs = vec![def.steps[2].id.clone()];
    def.steps.push(later);
    def.verification_commands = vec![vec!["git".into(), "diff".into(), "--cached".into(), "--name-only".into()]];
    def.limits.run_timeout_ms = Some(60_000);
    let sessions = def.steps.iter().map(|s| (s.id.clone(), format!("{}-session-{}", s.target.engine, s.id))).collect();
    let initial = engine::start(&repo, def, "Fix the feature".into(), None, sessions,
        Some(display_path(&source)), Some(display_path(&workspace.review())), NOW).unwrap();
    let execute = finish(&repo, &send(&repo, &initial, &client), None, None);
    fs::write(source.join("app.txt"), "reviewed but incomplete\n").unwrap();
    let old_snapshot = workspace.checkpoint("original Review").unwrap();
    let review = finish(&repo, &send(&repo, &execute, &client), None, Some(&old_snapshot));
    let reviewer = review.active_attempt().unwrap().session_id.clone();
    let reviewed = finish(&repo, &send(&repo, &review, &client), Some(Verdict::ChangesRequested), Some(&old_snapshot));
    let stopped = engine::stop(&repo, &reviewed.id, reviewed.revision, NOW + 20).unwrap();
    let store = crate::store::Store::load(root.0.join("session-store"));
    let original_writer = &stopped.sessions["execute"];
    let current_writer = format!("{original_writer}-current");
    for id in stopped.sessions.values() { store.op_upsert_empty_session(id).unwrap(); }
    store.op_rekey_session(original_writer, &current_writer).unwrap();
    let resolve = |id: &str| crate::session_list::resolve_workflow_session(&store, id, None);
    let at = crate::store::now_ms();
    let submit = |repo: &Repository, run: &WorkflowRun, revision, now| {
        let action = ManualReviewAction::Snapshot;
        let sessions = engine::manual_review_sessions(run, action, resolve)?;
        engine::submit_manual_review(repo, &run.id, revision, now, action, sessions)
    };
    assert_eq!(submit(&repo, &stopped, stopped.revision, at).unwrap_err(), "workflow_writers_not_confirmed");
    let attested = repo.update_with_writer_check(&stopped.id, stopped.revision, "writers_settled", at, true, |_| Ok(false)).unwrap();
    let pending = submit(&repo, &attested, attested.revision, at).unwrap();
    assert!(!repo.writers_attested(&pending.id).unwrap());
    assert_eq!(repo.lease_owner(&current_writer).unwrap().as_deref(), Some(pending.id.as_str()));
    assert!(pending.writer_sessions_with_aliases(resolve).contains(&current_writer));
    assert_eq!(pending.active_attempt().unwrap().session_id, reviewer);
    assert!(!pending.outputs.contains_key("review"));
    assert!(pending.active_attempt().unwrap().prompt.is_empty());
    assert_eq!(engine::dispatch(&repo, &pending.id, pending.revision, &client, at).unwrap_err(), "workflow_manual_review_snapshot_pending");
    assert!(submit(&repo, &attested, attested.revision, at).is_err());
    let stopping = engine::stop(&repo, &pending.id, pending.revision, at + 1).unwrap();
    assert_eq!(stopping.status, RunStatus::Stopping);
    assert_eq!(repo.lease_owner(&reviewer).unwrap().as_deref(), Some(stopping.id.as_str()));
    assert_eq!(engine::confirm_stopped(&repo, &stopping.id, stopping.revision, at + 1).unwrap_err(), "workflow_manual_review_preparation_stopping");
    let cancelled = engine::cancel(&repo, &stopping.id, &client, at + 2).unwrap();
    assert_eq!(cancelled.status, RunStatus::Stopped);
    assert_eq!(repo.lease_owner(&reviewer).unwrap(), None);
    assert!(runtime::guard_session_send(&repo, &store, &current_writer).is_ok());

    fs::write(source.join("app.txt"), "repaired implementation\n").unwrap();
    git(&["add", "app.txt"]);
    let index_before = git(&["write-tree"]);
    let attested = repo.update_with_writer_check(&cancelled.id, cancelled.revision, "writers_settled", at + 3, true, |_| Ok(false)).unwrap();
    let pending = submit(&repo, &attested, attested.revision, at + 3).unwrap();
    drop(repo);
    let repo = Repository::open(&db).unwrap();
    assert_eq!(repo.recover(at + 4).unwrap(), 0);
    let merged_writer = format!("{original_writer}-merged");
    store.op_upsert_empty_session(&merged_writer).unwrap();
    store.op_merge_session(&current_writer, &merged_writer).unwrap();
    assert!(pending.writer_sessions_with_aliases(resolve).contains(&merged_writer));
    assert!(runtime::guard_session_send(&repo, &store, &merged_writer).is_err());
    git(&["switch", "-c", "other"]);
    assert_eq!(runtime::prepare_manual_review_snapshot(&repo, &pending).unwrap_err(), "workflow_checkout_changed:main");
    git(&["switch", "main"]);
    let prepared = runtime::prepare_manual_review_snapshot(&repo, &pending).unwrap();
    let snapshot = prepared.code_snapshot_id.as_deref().unwrap();
    let attempt = prepared.active_attempt().unwrap();
    assert_ne!(snapshot, old_snapshot);
    assert!(prepared.code_diff.contains("+repaired implementation"));
    assert_eq!(prepared.verification["snapshotId"], snapshot);
    assert_eq!(prepared.verification["status"], "passed");
    assert_eq!(git(&["write-tree"]), index_before);
    assert_eq!(attempt.dispatch_id, pending.active_attempt().unwrap().dispatch_id);
    assert_eq!(attempt.session_id, reviewer);
    assert!(attempt.prompt.contains("user-submitted re-review") && attempt.prompt.contains(snapshot));
    assert_eq!(prepared.artifacts, stopped.artifacts);
    let completed = finish(&repo, &send(&repo, &prepared, &client), Some(Verdict::Passed), Some(snapshot));
    assert_eq!(completed.status, RunStatus::Stopped);
    assert_eq!(completed.reason.as_deref(), Some("manual_review_passed"));
    assert_eq!(completed.current_step, review.current_step);
    assert_eq!(completed.reworks, stopped.reworks);
    assert_eq!(completed.artifacts.len(), stopped.artifacts.len() + 1);
    assert_ne!(completed.last_review, stopped.last_review);
    assert_eq!(completed.attempts.len(), prepared.attempts.len());
    assert!(runtime::guard_session_send(&repo, &store, &merged_writer).is_ok());
    assert!(repo.pending_dispatches(crate::store::now_ms()).unwrap().is_empty());
}

#[test]
fn review_rework_limits_allow_final_review_and_apply_independently() {
    let repo = Repository::memory();
    let client = Fake::default();
    let mut d = definition(true);
    d.steps[2].max_reworks = Some(1);
    let mut second_review = d.steps[2].clone();
    second_review.id = "second-review".into();
    second_review.max_reworks = Some(0);
    d.steps.push(second_review);

    let run = start_definition(&repo, d);
    let execute = finish(&repo, &send(&repo, &run, &client), None, None);
    let review = finish(&repo, &send(&repo, &execute, &client), None, Some("first"));
    let repair = finish(&repo, &send(&repo, &review, &client), Some(Verdict::ChangesRequested), Some("first"));
    assert_eq!(repair.current_step, 1);
    assert_eq!(repair.reworks["review"], 1);
    let events = repo.events(&repair.id, repair.revision - 1).unwrap();
    let details = events[0].details.as_ref().unwrap();
    assert_eq!(details.dispatch_id.as_deref(), Some(review.active_attempt().unwrap().dispatch_id.as_str()));
    assert_eq!(details.artifact_id.as_ref(), repair.last_review.as_ref());
    assert_eq!(details.queued_dispatch_id.as_deref(), Some(repair.active_attempt().unwrap().dispatch_id.as_str()));
    assert_eq!(details.rework.as_ref().map(|b| (b.used, b.limit)), Some((1, 1)));

    let final_review = finish(&repo, &send(&repo, &repair, &client), None, Some("fixed"));
    assert_eq!(final_review.current_step, 2);
    let second_review = finish(&repo, &send(&repo, &final_review, &client), Some(Verdict::Passed), Some("fixed"));
    assert_eq!(second_review.current_step, 3);
    let stopped = finish(&repo, &send(&repo, &second_review, &client), Some(Verdict::ChangesRequested), Some("fixed"));
    assert_eq!(stopped.current_step, 3);
    assert_eq!(stopped.status, RunStatus::NeedsInput);
    assert_eq!(stopped.reason.as_deref(), Some("rework_limit_reached"));
    assert_eq!(stopped.reworks, [("review".to_owned(), 1)].into());
    let events = repo.events(&stopped.id, stopped.revision - 1).unwrap();
    let details = events[0].details.as_ref().unwrap();
    assert_eq!(details.reason.as_deref(), Some("rework_limit_reached"));
    assert!(details.queued_dispatch_id.is_none());
    assert_eq!(details.rework.as_ref().map(|b| (b.used, b.limit)), Some((0, 0)));
}

#[test]
fn repair_retries_keep_the_reviewed_snapshot_until_a_writer_is_accepted() {
    let repo = Repository::memory();
    let client = Fake::default();
    let initial = start(&repo, true);
    let execute = finish(&repo, &send(&repo, &initial, &client), None, None);
    let guard = |run: &WorkflowRun| run.pending_repair_review().and_then(|artifact| artifact.code_snapshot_id.clone());
    assert_eq!(guard(&execute), None);
    let review = finish(&repo, &send(&repo, &execute, &client), None, Some("frozen"));
    let repair = finish(&repo, &send(&repo, &review, &client), Some(Verdict::ChangesRequested), Some("frozen"));
    assert_eq!(guard(&repair).as_deref(), Some("frozen"));
    let blocked = repo.update(&repair.id, repair.revision, "client_result", repair.updated_at + 1, |r| {
        r.status = RunStatus::NeedsInput;
        r.reason = Some("repair_source_changed".into());
        Ok(true)
    }).unwrap();
    assert_eq!(repo.recover(blocked.updated_at + 1).unwrap(), 0, "an operator decision cannot be resumed by matching its text");
    let retried = engine::answer(&repo, &repair.id, blocked.revision, "retry".into(), blocked.updated_at + 1).unwrap();
    assert_eq!(guard(&retried).as_deref(), Some("frozen"));
    assert_eq!(guard(&send(&repo, &retried, &client)), None);
}

#[test]
fn repair_source_drift_recovers_the_unsent_attempt_and_reviews_the_resulting_code() {
    use std::fs;
    use super::workspace::{display_path, Workspace};

    let root = std::env::temp_dir().join(crate::store::gen_id("linger-repair-resume-"));
    let source = root.join("project");
    fs::create_dir_all(&source).unwrap();
    let git = crate::commands::no_window_command("git").current_dir(&source)
        .args(["init", "-b", "main"]).output().unwrap();
    assert!(git.status.success(), "{}", String::from_utf8_lossy(&git.stderr));
    let ws = Workspace::prepare(&source, &root.join("data"), &[], "main").unwrap();
    let db = root.join("workflows.db");
    let repo = Repository::open(&db).unwrap();
    let client = Fake::default();
    let mut definition = definition(true);
    definition.branch = Some("main".into());
    definition.workspace = Some(display_path(&source));
    let sessions = definition.steps.iter().map(|step| (step.id.clone(), format!("{}-{}", step.target.engine, step.id))).collect();
    let initial = engine::start(&repo, definition, "Fix the title".into(), None, sessions,
        Some(display_path(&source)), Some(display_path(&ws.review())), NOW).unwrap();
    let execute = finish(&repo, &send(&repo, &initial, &client), None, None);
    fs::write(source.join("title.txt"), "in review").unwrap();
    let snapshot = ws.checkpoint("reviewed").unwrap();
    let review = finish(&repo, &send(&repo, &execute, &client), None, Some(&snapshot));
    let repair = finish(&repo, &send(&repo, &review, &client), Some(Verdict::ChangesRequested), Some(&snapshot));
    let original = repair.active_attempt().unwrap();
    let now = repair.updated_at + 1;
    assert_eq!(runtime::prepare_execution_dispatch(&repo, &repair, &ws, now).unwrap(), repair.revision);
    fs::write(source.join("notes.txt"), "another edit").unwrap();
    repo.update(&repair.id, repair.revision, "repair_source_changed", now, |r| {
        r.status = RunStatus::NeedsInput;
        r.reason = Some("repair_source_changed".into());
        Ok(true)
    }).unwrap();
    drop(repo);

    let repo = Repository::open(&db).unwrap();
    assert_eq!(repo.recover(now + 1).unwrap(), 1);
    assert_eq!(repo.recover(now + 2).unwrap(), 0);
    let resumed = repo.run(&repair.id).unwrap();
    assert_eq!(resumed.status, RunStatus::Running);
    assert_eq!(resumed.active_attempt(), Some(original));
    assert!(resumed.user_answers.is_empty());
    let revision = runtime::prepare_execution_dispatch(&repo, &resumed, &ws, now + 3).unwrap();
    let ready = repo.run(&repair.id).unwrap();
    assert_eq!(runtime::prepare_execution_dispatch(&repo, &ready, &ws, now + 4).unwrap(), revision);
    assert_eq!(ready.attempts.len(), repair.attempts.len());
    assert_eq!(ready.reworks, repair.reworks);
    assert_eq!(ready.artifacts, repair.artifacts);
    assert_eq!(ready.code_snapshot_id, repair.code_snapshot_id);
    let attempt = ready.active_attempt().unwrap();
    let tree = ws.repair_source_tree(&snapshot).unwrap().unwrap();
    assert_eq!(attempt.repair_source_tree.as_ref(), Some(&tree));
    assert!(attempt.prompt.contains(&tree) && attempt.prompt.contains(&snapshot));
    assert!(attempt.prompt.contains("preserve unrelated edits") && attempt.prompt.contains("changes_requested"));
    assert_eq!(attempt.prompt_hash, context::hash(&attempt.prompt));
    assert_eq!(attempt.dispatch_id, original.dispatch_id);
    assert_ne!(attempt.prompt_hash, original.prompt_hash);

    // A client that was busy never accepted the intent. Refresh it if the
    // worktree changes again, including when it returns to the reviewed tree.
    *client.receipt.borrow_mut() = Some(DeliveryReceipt::Busy);
    let busy = send(&repo, &ready, &client);
    fs::remove_file(source.join("notes.txt")).unwrap();
    runtime::prepare_execution_dispatch(&repo, &busy, &ws, busy.updated_at + 1).unwrap();
    let reverted = repo.run(&repair.id).unwrap();
    assert_eq!(reverted.active_attempt().unwrap().prompt_hash, original.prompt_hash);
    fs::write(source.join("notes.txt"), "keep this version").unwrap();
    let at = reverted.active_attempt().unwrap().not_before;
    let revision = runtime::prepare_execution_dispatch(&repo, &reverted, &ws, at).unwrap();
    *client.receipt.borrow_mut() = None;
    let writing = engine::dispatch(&repo, &repair.id, revision, &client, at).unwrap();
    assert!(writing.pending_repair_review().is_none());
    fs::write(source.join("title.txt"), "fixed").unwrap();
    let fixed = ws.checkpoint("fixed").unwrap();
    let reviewing = finish(&repo, &writing, None, Some(&fixed));
    assert_eq!(reviewing.code_snapshot_id.as_ref(), Some(&fixed));
    assert!(reviewing.active_attempt().unwrap().prompt.contains(&fixed));
    let done = finish(&repo, &send(&repo, &reviewing, &client), Some(Verdict::Passed), Some(&fixed));
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.reworks, repair.reworks);
    assert_eq!(fs::read_to_string(source.join("notes.txt")).unwrap(), "keep this version");
    drop(repo);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn stale_review_and_missing_execution_snapshot_cannot_pass() {
    for stale_review in [true, false] {
        let repo = Repository::memory();
        let f = Fake::default();
        let r = finish(&repo, &send(&repo, &start(&repo, true), &f), None, None);
        let r = send(&repo, &r, &f);
        let r = finish(&repo, &r, None, stale_review.then_some("snapshot-1"));
        let r = if stale_review {
            let r = send(&repo, &r, &f);
            finish(&repo, &r, Some(Verdict::Passed), Some("different-snapshot"))
        } else {
            r
        };
        assert_eq!(r.status, RunStatus::NeedsInput);
    }
}

#[test]
fn invalid_output_has_one_format_only_correction_then_needs_input() {
    let repo = Repository::memory();
    let f = Fake::default();
    let r = send(&repo, &start(&repo, false), &f);
    let mut e = event(&r, None, None);
    e.body = "missing block".into();
    let r = engine::observe(&repo, &r.id, &e, NOW + 2).unwrap();
    assert_eq!(r.current_step, 0);
    assert_eq!(r.active_attempt().unwrap().format_corrections, 1);
    let events = repo.events(&r.id, r.revision - 1).unwrap();
    let details = events[0].details.as_ref().unwrap();
    assert_eq!(details.dispatch_id.as_deref(), Some(e.dispatch_id.as_str()));
    assert_eq!(details.artifact_id.as_ref(), r.attempts[0].artifact_id.as_ref());
    assert_eq!(details.queued_dispatch_id.as_deref(), Some(r.attempts[1].dispatch_id.as_str()));
    assert_eq!(details.reason.as_deref(), Some("correcting_result_format"));
    assert!(details.rework.is_none());
    assert!(r
        .active_attempt()
        .unwrap()
        .prompt
        .starts_with("Formatting correction ONLY"));
    let r = send(&repo, &r, &f);
    let mut e = event(&r, None, None);
    e.body = "still invalid".into();
    let r = engine::observe(&repo, &r.id, &e, NOW + 3).unwrap();
    assert_eq!(r.status, RunStatus::NeedsInput);
    assert_eq!(r.attempts.len(), 2);
    assert_eq!(r.artifacts.len(), 2);
}

#[test]
fn legacy_timeline_events_have_no_dispatch_details() {
    let event = serde_json::json!({
        "runId": "old-run", "seq": 2, "kind": "client_result", "at": NOW, "revision": 2,
    });
    let legacy: WorkflowEvent = serde_json::from_value(event.clone()).unwrap();
    assert!(legacy.details.is_none());
    assert_eq!(serde_json::to_value(legacy).unwrap(), event);
}

#[test]
fn user_question_stops_dispatch_until_an_explicit_answer() {
    let repo = Repository::memory();
    let f = Fake::default();
    let r = send(&repo, &start(&repo, false), &f);
    let mut e = event(&r, None, None);
    e.body = e.body.replace("\"completed\"", "\"needs_input\"");
    let r = engine::observe(&repo, &r.id, &e, NOW + 2).unwrap();
    assert_eq!(r.status, RunStatus::NeedsInput);
    let r = engine::answer(
        &repo,
        &r.id,
        r.revision,
        "Use the existing endpoint".into(),
        NOW + 14 * 24 * 60 * 60_000,
    )
    .unwrap();
    assert!(r
        .active_attempt()
        .unwrap()
        .prompt
        .contains("Use the existing endpoint"));
    assert_eq!(r.current_step, 0);
    assert_eq!(r.status, RunStatus::Running);
}

#[test]
fn long_context_and_artifact_corruption_fail_without_truncation() {
    assert!(context::ensure_size(&"中".repeat(80_000)).is_ok());
    assert!(context::ensure_size(&"中".repeat(80_001)).is_err());
    let repo = Repository::memory();
    let f = Fake::default();
    let mut r = finish(&repo, &send(&repo, &start(&repo, false), &f), None, None);
    r.artifacts[0].body.push_str("tampered");
    assert_eq!(
        context::build(&r, "dispatch-preview").unwrap_err(),
        "input_artifact_hash_mismatch"
    );
}

#[test]
fn oversized_review_retries_only_review_and_requires_complete_frozen_evidence() {
    let repo = Repository::memory();
    let client = Fake::default();
    let run = start(&repo, true);
    let run = finish(&repo, &send(&repo, &run, &client), None, None);
    let run = send(&repo, &run, &client);
    let diff = "+修改🙂\n\t\0".repeat(25_000);
    let mut output = event(&run, None, Some("snap"));
    output.code_diff = Some(diff.clone());
    // Reproduce the legacy state: Execute succeeded, Review could not queue.
    let blocked = engine::observe(&repo, &run.id, &output, NOW + 5).unwrap();
    assert_eq!(blocked.status, RunStatus::NeedsInput);
    assert_eq!(blocked.current_step, 2);
    assert_eq!(blocked.attempts.len(), 2);
    let blocked = repo.update(&blocked.id, blocked.revision, "fixture", NOW + 6, |run| {
        let target = &mut run.definition.steps[2].target;
        target.engine = "chatgpt".into();
        target.transport = Some("silent".into());
        Ok(true)
    }).unwrap();
    let retry = |r: &WorkflowRun| {
        let queued = engine::answer(&repo, &r.id, r.revision, "Review frozen evidence".into(), r.updated_at + 1).unwrap();
        send(&repo, &queued, &client)
    };
    let review = retry(&blocked);
    let attempt = review.active_attempt().unwrap();
    assert!(attempt.prompt.chars().count() < MAX_CONTEXT_CHARS);
    assert_eq!(attempt.review_evidence.as_ref().unwrap().sha256, context::hash(&diff));
    let incomplete = finish(&repo, &review, Some(Verdict::Passed), Some("snap"));
    assert_eq!(incomplete.status, RunStatus::NeedsInput);
    let review = retry(&incomplete);
    let active = review.active_attempt().unwrap();
    let page = |offset, length| runtime::read_evidence_page(&repo, &active.session_id, &active.dispatch_id, offset, length);
    assert!(runtime::read_evidence_page(&repo, &active.session_id, &attempt.dispatch_id, 0, 64).is_err());
    assert!(runtime::read_evidence_page(&repo, "unknown", &active.dispatch_id, 0, 64).is_err());
    assert!(page(diff.len(), 1).is_err());
    assert!(page(2, 1).is_err());
    let mut received = String::new();
    loop {
        let part = page(received.len(), usize::MAX).unwrap();
        let text = part["text"].as_str().unwrap();
        assert!(part.to_string().len() <= 28_000);
        assert!(text.len() <= context::REVIEW_EVIDENCE_PAGE_BYTES);
        received.push_str(text);
        assert_eq!(part["nextOffset"], received.len());
        if part["eof"] == true { break; }
    }
    assert_eq!(received, diff);
    let finished = finish(&repo, &review, Some(Verdict::Passed), Some("snap"));
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert_eq!(finished.attempts.iter().filter(|a| a.step_index == 1).count(), 1);
    assert!(page(0, 64).is_err());
}

#[test]
fn oversized_review_metadata_pages_the_complete_quoted_input() {
    let repo = Repository::memory();
    let mut run = start(&repo, true);
    let client = Fake::default();
    run = finish(&repo, &send(&repo, &run, &client), None, None);
    run = finish(&repo, &send(&repo, &run, &client), None, Some("snap"));
    run.definition.steps[2].target.engine = "chatgpt".into();
    run.definition.steps[2].target.transport = Some("silent".into());
    run.verification = serde_json::json!({"log":"证".repeat(90_000)});
    let (prompt, _, evidence) = context::build(&run, "preview").unwrap();
    assert!(prompt.contains("inputAttachment"));
    let evidence = evidence.unwrap();
    assert_eq!(evidence.kind, ReviewEvidenceKind::InputJson);
    let body = context::evidence_text(&run, evidence.kind).unwrap();
    assert_eq!(context::hash(&body), evidence.sha256);
    let data: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(data["verificationEvidence"], run.verification);
    assert_eq!(data["requirement"], run.requirement);
}

fn start_checkpointed_review(repo: &Repository, client: &Fake) -> WorkflowRun {
    let mut definition = definition(true);
    definition.steps[2].target.engine = "chatgpt".into();
    definition.steps[2].target.transport = Some("silent".into());
    let sessions = definition.steps.iter()
        .map(|step| (step.id.clone(), format!("{}-session-{}", step.target.engine, step.id)))
        .collect();
    let run = engine::start(repo, definition, "Review the frozen change".into(), None, sessions,
        Some("C:/isolated/run1".into()), None, NOW).unwrap();
    let run = finish(repo, &send(repo, &run, client), None, None);
    let run = send(repo, &run, client);
    let mut execute = event(&run, None, Some("reviewed-snapshot"));
    execute.code_diff = Some(format!("diff --git a/a b/a\n{}", "+line\n".repeat(15_000)));
    let queued = engine::observe(repo, &run.id, &execute, run.updated_at + 1).unwrap();
    send(repo, &queued, client)
}

fn paged_review_result(run: &WorkflowRun, status: OutputStatus) -> ClientEvent {
    let verdict = (status == OutputStatus::Completed).then_some(Verdict::Passed);
    let mut completion = event(run, verdict, run.code_snapshot_id.as_deref());
    completion.kind = EvidenceKind::NativeTurnSettled;
    if status != OutputStatus::Completed {
        let result = WorkflowResult {
            version: 1,
            dispatch_id: completion.dispatch_id.clone(),
            status,
            summary: "Evidence page output was interrupted".into(),
            review: None,
        };
        completion.body = format!("Partial review findings\n```linger-workflow-result\n{}\n```",
            serde_json::to_string(&result).unwrap());
    }
    completion
}

#[test]
fn paging_interruption_automatically_resumes_the_same_checkpoint_with_a_retry_limit() {
    let repo = Repository::memory();
    let client = Fake::default();
    let run = start_checkpointed_review(&repo, &client);
    let attempt = run.active_attempt().unwrap();
    let read = |r: &WorkflowRun, offset| {
        let active = r.active_attempt().unwrap();
        runtime::read_evidence_page(&repo, &active.session_id, &active.dispatch_id, offset, 16_000).unwrap()
    };
    let first = read(&run, 0);
    let confirmed = first["nextOffset"].as_u64().unwrap() as usize;
    read(&run, confirmed);
    let completion = paged_review_result(&run, OutputStatus::RetryEvidence);
    let at = run.updated_at + 1;
    let queued = engine::observe(&repo, &run.id, &completion, at).unwrap();
    let next = queued.active_attempt().unwrap();
    assert!(next.prompt.contains("Partial review findings"));
    assert!(next.auto_review_resume);
    assert_ne!(next.dispatch_id, attempt.dispatch_id);
    assert_eq!(next.not_before, at + 2_000);
    assert_eq!(next.session_id, attempt.session_id);
    assert_eq!(next.review_evidence, attempt.review_evidence);
    assert_eq!(queued.code_snapshot_id, run.code_snapshot_id);
    assert_eq!(queued.current_step, run.current_step);
    assert_eq!(queued.user_answers, run.user_answers);
    assert_eq!(queued.status, RunStatus::Running);
    assert_eq!(queued.attempts[queued.attempts.len() - 2].outbox, OutboxStatus::Accepted);
    assert_eq!(engine::observe(&repo, &run.id, &completion, at + 1).unwrap().revision, queued.revision);
    assert_eq!(send(&repo, &queued, &client).revision, queued.revision, "backoff is persisted");
    assert_eq!(repo.recover(at + 3).unwrap(), 0, "an unsent retry is safe to recover");
    let resumed = engine::dispatch(&repo, &queued.id, queued.revision, &client, next.not_before).unwrap();
    let checkpoint = read(&resumed, 0);
    assert_eq!(checkpoint["resumed"], true);
    assert_eq!(checkpoint["nextOffset"], confirmed);
    let page = read(&resumed, confirmed);
    assert_eq!(page["offset"], confirmed);
    assert_eq!(page["text"].as_str().unwrap().len(), 8_000);

    let mut interrupted = paged_review_result(&resumed, OutputStatus::Failed);
    interrupted.kind = EvidenceKind::TransportFailed;
    interrupted.review_page_interrupted = true;
    let at = resumed.updated_at + 1;
    let queued = engine::observe(&repo, &resumed.id, &interrupted, at).unwrap();
    let next = queued.active_attempt().unwrap();
    assert!(next.auto_review_resume);
    assert_eq!(next.not_before, at + 4_000);
    let run = engine::dispatch(&repo, &queued.id, queued.revision, &client, next.not_before).unwrap();
    let early_pass = paged_review_result(&run, OutputStatus::Completed);
    let stopped = engine::observe(&repo, &run.id, &early_pass, run.updated_at + 1).unwrap();
    assert_eq!(stopped.status, RunStatus::NeedsInput);
    assert!(stopped.reason.as_deref().unwrap().contains("已用完 2 次自动续审"));
    assert_eq!(stopped.attempts.iter().filter(|a| a.auto_review_resume).count(), 2);
    assert_eq!(stopped.attempts.iter().filter(|a| a.step_index == 1).count(), 1);
    assert!(stopped.reworks.is_empty());
    assert!(repo.lease_owner(&attempt.session_id).unwrap().is_some());
}

#[test]
fn automatic_review_accepts_a_verdict_after_the_resumed_reader_confirms_eof() {
    let repo = Repository::memory();
    let client = Fake::default();
    let run = start_checkpointed_review(&repo, &client);
    let early_pass = paged_review_result(&run, OutputStatus::Completed);
    let queued = engine::observe(&repo, &run.id, &early_pass, run.updated_at + 1).unwrap();
    let next = queued.active_attempt().unwrap();
    assert!(next.auto_review_resume);
    let run = engine::dispatch(&repo, &queued.id, queued.revision, &client, next.not_before).unwrap();
    let attempt = run.active_attempt().unwrap();
    let mut offset = 0;
    loop {
        let page = runtime::read_evidence_page(&repo, &attempt.session_id, &attempt.dispatch_id, offset, 16_000).unwrap();
        if page["eof"] == true { break; }
        let next = page["nextOffset"].as_u64().unwrap() as usize;
        assert!(next > offset);
        offset = next;
    }
    assert_eq!(offset, run.code_diff.len());
    let passed = paged_review_result(&run, OutputStatus::Completed);
    let finished = engine::observe(&repo, &run.id, &passed, run.updated_at + 1).unwrap();
    assert_eq!(finished.status, RunStatus::Succeeded);
}

#[test]
fn automatic_review_leaves_input_failures_and_unconfirmed_delivery_for_the_operator() {
    let cases = [
        ("explicit input", RunStatus::NeedsInput),
        ("ordinary failure", RunStatus::NeedsInput),
        ("unknown turn", RunStatus::NeedsReconcile),
        ("stale snapshot", RunStatus::NeedsInput),
        ("failed verification", RunStatus::NeedsInput),
        ("expired step", RunStatus::NeedsInput),
        ("paused run", RunStatus::NeedsInput),
        ("stopped run", RunStatus::Stopped),
    ];
    for (case, expected) in cases {
        let repo = Repository::memory();
        let client = Fake::default();
        let run = start_checkpointed_review(&repo, &client);
        let at = run.updated_at + 1;
        let mut completion = paged_review_result(&run, OutputStatus::RetryEvidence);
        let run = match case {
            "explicit input" => {
                completion = paged_review_result(&run, OutputStatus::NeedsInput);
                run
            }
            "ordinary failure" => {
                completion.kind = EvidenceKind::TransportFailed;
                run
            }
            "unknown turn" => {
                completion.kind = EvidenceKind::Disconnected;
                completion.review_page_interrupted = true;
                run
            }
            "stale snapshot" => {
                completion.code_snapshot_id = Some("different-snapshot".into());
                run
            }
            "failed verification" => repo.update(&run.id, run.revision, "fixture", at, |r| {
                r.verification = serde_json::json!({"status":"failed"});
                Ok(true)
            }).unwrap(),
            "expired step" => repo.update(&run.id, run.revision, "fixture", at, |r| {
                r.definition.limits.step_timeout_ms = Some(1);
                Ok(true)
            }).unwrap(),
            "paused run" => engine::pause(&repo, &run.id, run.revision, at).unwrap(),
            "stopped run" => engine::stop(&repo, &run.id, run.revision, at).unwrap(),
            _ => unreachable!(),
        };
        let afterward = engine::observe(&repo, &run.id, &completion, at + 1).unwrap();
        assert_eq!(afterward.status, expected, "{case}");
        assert_eq!(afterward.attempts.len(), run.attempts.len(), "{case}");
    }
}

#[test]
fn frozen_review_reference_resumes_only_confirmed_file_pages_after_restart() {
    use std::{fs, path::PathBuf};
    use super::{review_evidence, workspace::{display_path, Workspace}};

    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }
    let root = Fixture(std::env::temp_dir().join(crate::store::gen_id("linger-review-resume-")));
    let source = root.0.join("project");
    fs::create_dir_all(&source).unwrap();
    let git = |args: &[&str]| {
        let out = crate::commands::no_window_command("git").current_dir(&source).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-b", "main"]);
    fs::write(source.join("a.txt"), "start\n").unwrap();
    fs::write(source.join("b.txt"), "start\n").unwrap();
    git(&["add", "."]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@localhost", "commit", "-m", "baseline"]);
    let workspace = Workspace::prepare(&source, &root.0.join("data"), &[], "main").unwrap();
    let db = root.0.join("workflows.db");
    let repo = Repository::open(&db).unwrap();
    let client = Fake::default();
    let mut definition = definition(true);
    definition.workspace = Some(display_path(&source));
    definition.branch = Some("main".into());
    definition.steps[2].target.engine = "chatgpt".into();
    definition.steps[2].target.transport = Some("silent".into());
    let sessions = definition.steps.iter()
        .map(|step| (step.id.clone(), format!("{}-session-{}", step.target.engine, step.id)))
        .collect();
    let run = engine::start(&repo, definition, "Review pending changes".into(), None, sessions,
        Some(display_path(&source)), Some(display_path(&workspace.review())), NOW).unwrap();
    let run = finish(&repo, &send(&repo, &run, &client), None, None);
    let run = send(&repo, &run, &client);
    fs::write(source.join("a.txt"), "Unrelated source word: truncated\n").unwrap();
    fs::write(source.join("b.txt"), "冻结差异🙂\n".repeat(12_000)).unwrap();
    let snapshot = workspace.checkpoint("candidate").unwrap();
    let diff = workspace.diff(&snapshot).unwrap();
    let mut output = event(&run, None, Some(&snapshot));
    output.code_diff = Some(diff.clone());
    output.verification = Some(serde_json::json!({"status":"not_run", "snapshotId":snapshot}));
    let run = engine::observe(&repo, &run.id, &output, NOW + 5).unwrap();
    let run = send(&repo, &run, &client);
    let attempt = run.active_attempt().unwrap();
    let evidence = attempt.review_evidence.as_ref().unwrap();
    assert_eq!(evidence.mode, ReviewEvidenceMode::Checkpointed);
    let legacy: ReviewEvidence = serde_json::from_value(serde_json::json!({
        "kind":"codeDiff", "bytes":evidence.bytes, "sha256":evidence.sha256, "readId":attempt.dispatch_id,
    })).unwrap();
    assert_eq!(legacy.mode, ReviewEvidenceMode::Legacy);
    assert!(attempt.prompt.contains(&workspace.baseline));
    assert!(attempt.prompt.contains(&snapshot));
    assert!(attempt.prompt.contains("\"fileCount\": 2"));
    assert!(!attempt.prompt.contains("Unrelated source word"));

    let read = |repo: &Repository, run: &WorkflowRun, offset, length| {
        let attempt = run.active_attempt().unwrap();
        runtime::read_evidence_page(repo, &attempt.session_id, &attempt.dispatch_id, offset, length)
    };
    let first = read(&repo, &run, 0, 16_000).unwrap();
    let confirmed = first["nextOffset"].as_u64().unwrap() as usize;
    assert_eq!(first["file"]["endOffset"], confirmed);
    assert!(first["text"].as_str().unwrap().contains("truncated"));
    assert!(diff[confirmed..].starts_with("diff --git a/b.txt"));
    assert_eq!(repo.confirmed_review_offset(evidence).unwrap(), 0);
    let unconfirmed = read(&repo, &run, confirmed, 16_000).unwrap();
    assert_eq!(repo.confirmed_review_offset(evidence).unwrap(), confirmed);
    let unconfirmed_end = unconfirmed["nextOffset"].as_u64().unwrap() as usize;
    let stopped = finish(&repo, &run, Some(Verdict::Passed), Some(&snapshot));
    assert_eq!(stopped.status, RunStatus::NeedsInput);
    assert!(stopped.reason.as_deref().unwrap().contains(&format!("已确认读取 {confirmed}")));
    drop(repo);

    let repo = Repository::open(&db).unwrap();
    let retry = |run: &WorkflowRun| {
        let queued = engine::answer(&repo, &run.id, run.revision, "Continue the same review".into(), run.updated_at + 1).unwrap();
        send(&repo, &queued, &client)
    };
    let resumed = retry(&repo.run(&run.id).unwrap());
    let resumed_attempt = resumed.active_attempt().unwrap();
    assert_ne!(resumed_attempt.dispatch_id, attempt.dispatch_id);
    assert_eq!(resumed_attempt.review_evidence.as_ref().unwrap().read_id, evidence.read_id);
    assert!(resumed_attempt.prompt.contains("previousReviewAttempt"));
    assert!(read(&repo, &resumed, unconfirmed_end, 16_000).is_err());
    for _ in 0..2 {
        let resume = read(&repo, &resumed, 0, 16_000).unwrap();
        assert_eq!(resume["resumed"], true);
        assert_eq!(resume["nextOffset"], confirmed);
        assert_eq!(resume["text"], "");
    }
    let mut reconstructed = diff[..confirmed].to_owned();
    let mut last_start = confirmed;
    while reconstructed.len() < diff.len() {
        last_start = reconstructed.len();
        let page = read(&repo, &resumed, last_start, usize::MAX).unwrap();
        assert_eq!(page["eof"], false);
        reconstructed.push_str(page["text"].as_str().unwrap());
    }
    assert_eq!(reconstructed, diff);
    let stopped = finish(&repo, &resumed, Some(Verdict::Passed), Some(&snapshot));
    assert_eq!(stopped.status, RunStatus::NeedsInput);
    let resumed = retry(&stopped);
    assert_eq!(read(&repo, &resumed, 0, 16_000).unwrap()["nextOffset"], last_start);
    let page = read(&repo, &resumed, last_start, usize::MAX).unwrap();
    assert_eq!(page["nextOffset"], diff.len());
    assert_eq!(read(&repo, &resumed, diff.len(), 1).unwrap()["eof"], true);
    let completed = finish(&repo, &resumed, Some(Verdict::Passed), Some(&snapshot));
    assert_eq!(completed.status, RunStatus::Succeeded);
    assert_eq!(completed.attempts.iter().filter(|attempt| attempt.step_index == 1).count(), 1);

    let mut different = resumed.clone();
    different.sessions.insert("review".into(), "chatgpt-different-review".into());
    let (_, _, other) = context::build(&different, "different-review").unwrap();
    assert_ne!(other.unwrap().read_id, evidence.read_id);
    different.sessions = resumed.sessions.clone();
    different.code_snapshot_id = Some(workspace.baseline.clone());
    let (_, _, other) = context::build(&different, "different-snapshot").unwrap();
    assert_ne!(other.unwrap().read_id, evidence.read_id);

    let mut local = resumed;
    local.definition.steps[2].target.engine = "claude".into();
    local.definition.steps[2].target.transport = None;
    let (prompt, _, local_evidence) = context::build(&local, "local-review").unwrap();
    assert!(prompt.contains(&workspace.baseline) && prompt.contains("manifestPath"));
    assert!(!prompt.contains("Unrelated source word"));
    let local_evidence = local_evidence.unwrap();
    assert_eq!(local_evidence.mode, ReviewEvidenceMode::SnapshotFiles);
    workspace.review_checkout(&snapshot).unwrap();
    review_evidence::write_snapshot_files(&workspace, &local, "local-review", &local_evidence).unwrap();
    let path = review_evidence::manifest_path(&workspace.review(), "local-review").unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(manifest["snapshot"], snapshot);
    assert_eq!(manifest["fileCount"], 2);
    assert_eq!(manifest["sha256"], context::hash(&diff));
    let directory = path.parent().unwrap();
    let joined: String = (1..=manifest["partCount"].as_u64().unwrap())
        .map(|part| fs::read_to_string(directory.join(format!("part-{part:06}.patch"))).unwrap())
        .collect();
    assert_eq!(joined, diff);
    assert!(!source.join(directory.file_name().unwrap()).exists());
}

#[test]
fn resource_conflicts_rollback_the_entire_new_run() {
    let repo = Repository::memory();
    let first = start(&repo, false);
    let d = definition(false);
    let mut sessions = first.sessions.clone();
    sessions.insert("execute".into(), "claude-aaa-new-session".into());
    assert!(engine::start(&repo, d, "other".into(), None, sessions, None, None, NOW).is_err());
    assert_eq!(repo.runs().unwrap().len(), 1);
    assert_eq!(repo.events(&first.id, 0).unwrap().len(), 1);
    assert_eq!(repo.lease_owner("claude-aaa-new-session").unwrap(), None);
}

#[test]
fn failed_transition_does_not_mutate_state_events_or_outbox() {
    let repo = Repository::memory();
    let r = start(&repo, false);
    let error = repo
        .update(&r.id, r.revision, "bad", NOW + 1, |r| {
            r.requirement = "bad".into();
            r.attempts.clear();
            Err("deliberate".into())
        })
        .unwrap_err();
    assert_eq!(error, "deliberate");
    assert_eq!(repo.run(&r.id).unwrap(), r);
    assert_eq!(repo.events(&r.id, 0).unwrap().len(), 1);
}

#[test]
fn events_are_ordered_and_resumable_by_cursor() {
    let repo = Repository::memory();
    let r = start(&repo, false);
    let r = engine::pause(&repo, &r.id, r.revision, NOW + 1).unwrap();
    let r = engine::resume(&repo, &r.id, r.revision, NOW + 2).unwrap();
    let events = repo.events(&r.id, 1).unwrap();
    assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![2, 3]);
    assert!(repo.events(&r.id, r.revision).unwrap().is_empty());
}

#[test]
fn unrestricted_workflow_survives_long_queue_execution_and_pause() {
    let repo = Repository::memory();
    let queued = start(&repo, false);
    let week = 7 * 24 * 60 * 60_000;
    let running = engine::dispatch(&repo, &queued.id, queued.revision, &Fake::default(), NOW + week).unwrap();
    assert_eq!(running.status, RunStatus::Running);
    assert_eq!(running.active_attempt().unwrap().status, AttemptStatus::Running);
    assert_eq!(engine::check_timeout(&repo, &running.id, running.revision, NOW + 2 * week).unwrap(), running);
    let paused = engine::pause(&repo, &running.id, running.revision, NOW + 2 * week).unwrap();
    let resumed = engine::resume(&repo, &paused.id, paused.revision, NOW + 4 * week).unwrap();
    assert_eq!(resumed.status, RunStatus::Running);
    assert!(repo.lease_owner(&resumed.sessions["plan"]).unwrap().is_some());
}

#[test]
fn legacy_default_deadlines_become_unlimited_but_explicit_limits_round_trip() {
    let old = serde_json::json!({"maxReworks":3,"stepTimeoutMs":1_800_000,"runTimeoutMs":7_200_000});
    let upgraded: Limits = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(upgraded, Limits { max_reworks: 3, ..Limits::default() });
    assert_eq!(serde_json::to_value(upgraded).unwrap(), serde_json::json!({"maxReworks":3}));
    let mut explicit=old;
    explicit["customTimeouts"]=serde_json::json!(true);
    let kept: Limits=serde_json::from_value(explicit.clone()).unwrap();
    assert_eq!(serde_json::to_value(kept).unwrap(), explicit);
    let mut d=definition(false);
    d.limits=serde_json::from_value(serde_json::json!({"maxReworks":2,"stepTimeoutMs":3600000,"runTimeoutMs":172800000})).unwrap();
    assert!(d.validate().is_ok());
    assert_eq!(d.limits.remaining_ms(NOW,Some(NOW),NOW+3_599_999),Some(1));
    assert_eq!(d.limits.remaining_ms(NOW,None,NOW+172_800_000),Some(0));
}

#[test]
fn timeout_requires_confirmed_cancellation_before_releasing_resources() {
    let repo = Repository::memory();
    let limits = Limits { step_timeout_ms: Some(30 * 60_000), ..Limits::default() };
    let r = send(&repo, &start_with_limits(&repo, false, limits), &Fake::default());
    let r = engine::check_timeout(&repo, &r.id, r.revision, NOW + 30 * 60_000 + 1).unwrap();
    assert_eq!(r.status, RunStatus::Stopping);
    assert!(repo.lease_owner(&r.sessions["plan"]).unwrap().is_some());
}

#[test]
fn writer_confirmation_visibility_uses_existing_receipts_and_new_events() {
    let repo = Repository::memory();
    let run = start(&repo, false);
    let list = || serde_json::to_value(repo.run_views().unwrap()).unwrap();
    let detail = |run| serde_json::to_value(repo.run_view(run).unwrap()).unwrap();

    assert!(list()[0].get("writerCheck").is_none());
    let confirm = |run: &WorkflowRun| {
        repo.update_with_writer_check(
            &run.id, run.revision, "writers_settled", NOW + 2, true, |_| Ok(false),
        )
    };
    assert_eq!(confirm(&run).unwrap_err(), "workflow_not_terminal");
    assert!(!repo.writers_attested(&run.id).unwrap());

    let run = engine::stop(&repo, &run.id, run.revision, NOW + 1).unwrap();
    assert_eq!(list()[0]["writerCheck"], "checking");
    assert_eq!(detail(run.clone())["writerCheck"], "checking");
    let confirmed = confirm(&run).unwrap();
    assert_eq!(list()[0]["id"], run.id);
    assert_eq!(list()[0]["writerCheck"], "confirmed");
    assert_eq!(detail(confirmed.clone())["writerCheck"], "confirmed");
    let events = repo.events(&run.id, run.revision).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "writers_settled");
    assert_eq!(confirm(&confirmed).unwrap().revision, confirmed.revision);

    let legacy = start(&repo, false);
    let legacy = engine::stop(&repo, &legacy.id, legacy.revision, NOW + 1).unwrap();
    repo.put_meta(&format!("writers-attested:{}", legacy.id), &serde_json::json!(true)).unwrap();
    assert_eq!(list()[0]["id"], legacy.id);
    assert_eq!(list()[0]["writerCheck"], "confirmed");
    assert_eq!(detail(legacy)["writerCheck"], "confirmed");
}

fn start_writer_check_run(repo: &Repository, plan: &str, text: &str) -> WorkflowRun {
    engine::start(
        repo,
        definition(false),
        "Writer check".into(),
        None,
        BTreeMap::from([("plan".into(), plan.into()), ("execute".into(), text.into())]),
        None, None, NOW,
    ).unwrap()
}

fn stop_delivered_run(repo: &Repository, run: &WorkflowRun) -> WorkflowRun {
    let client = Fake::default();
    client.cancelled.set(true);
    let run = send(repo, run, &client);
    let run = engine::stop(repo, &run.id, run.revision, NOW + 2).unwrap();
    engine::cancel(repo, &run.id, &client, NOW + 3).unwrap()
}

#[test]
fn writer_confirmation_checks_delivered_sessions_without_blocking_other_runs() {
    let repo = Repository::memory();
    let auto = start_writer_check_run(&repo, "chatgpt-retired", "claude-unreached");
    let auto = stop_delivered_run(&repo, &auto);
    let auto = repo.update(&auto.id, auto.revision, "rebound", NOW + 4, |run| {
        run.sessions.insert("plan".into(), "chatgpt-replacement".into());
        Ok(true)
    }).unwrap();
    let unsupported = start_writer_check_run(&repo, "chatgpt-desktop", "claude-unreached");
    let unsupported = stop_delivered_run(&repo, &unsupported);
    let never_sent = start_writer_check_run(&repo, "chatgpt-untouched", "claude-unused");
    let never_sent = engine::stop(&repo, &never_sent.id, never_sent.revision, NOW + 1).unwrap();
    let reused = start_writer_check_run(&repo, "chatgpt-reused", "claude-after");
    let reused = stop_delivered_run(&repo, &reused);
    let active = start_writer_check_run(&repo, "chatgpt-reused", "claude-current");

    let mut retries = HashMap::new();
    let mut checked = Vec::new();
    let eligible = runtime::reconcile_finished_writers(
        &repo, &repo.runs().unwrap(), &HashSet::new(), &mut retries, NOW + 10,
        |session| {
            checked.push(session.to_owned());
            if session == "chatgpt-desktop" { WriterCheck::NeedsConfirmation }
            else { WriterCheck::Confirmed }
        },
    ).unwrap();
    assert!(!eligible, "active and unverified runs keep the common claim");
    assert_eq!(checked, ["chatgpt-desktop", "chatgpt-retired"]);
    assert!(repo.writers_attested(&never_sent.id).unwrap());
    assert!(repo.writers_attested(&auto.id).unwrap());
    assert_eq!(repo.writer_check(&unsupported.id).unwrap(), WriterCheck::NeedsConfirmation);
    assert_eq!(repo.writer_check(&reused.id).unwrap(), WriterCheck::Checking);
    assert_eq!(repo.lease_owner("chatgpt-reused").unwrap(), Some(active.id.clone()));

    let active = engine::stop(&repo, &active.id, active.revision, NOW + 11).unwrap();
    let unsupported = repo.run(&unsupported.id).unwrap();
    repo.update_with_writer_check(
        &unsupported.id, unsupported.revision, "user_confirmed_writers_settled", NOW + 12, true, |_| Ok(false),
    ).unwrap();
    let workers = HashSet::from([active.id.clone()]);
    assert!(!runtime::reconcile_finished_writers(
        &repo, &repo.runs().unwrap(), &workers, &mut retries, NOW + 13,
        |session| panic!("host worker still owns {session}"),
    ).unwrap());
    assert_eq!(repo.writer_check(&reused.id).unwrap(), WriterCheck::Checking);
    assert!(runtime::reconcile_finished_writers(
        &repo, &repo.runs().unwrap(), &HashSet::new(), &mut retries, NOW + 14,
        |session| {
            assert_eq!(session, "chatgpt-reused");
            WriterCheck::Confirmed
        },
    ).unwrap());
    assert!(repo.writers_attested(&active.id).unwrap());
}

#[test]
fn writer_confirmation_waits_for_transient_proof_and_can_recover_after_prompting() {
    let repo = Repository::memory();
    let run = start_writer_check_run(&repo, "chatgpt-retry", "claude-unused");
    let run = stop_delivered_run(&repo, &run);
    let mut retries = HashMap::new();
    let checks = Cell::new(0);
    let mut tick = |now, proof| runtime::reconcile_finished_writers(
        &repo, &repo.runs().unwrap(), &HashSet::new(), &mut retries, now,
        |_| { checks.set(checks.get() + 1); proof },
    ).unwrap();

    assert!(!tick(NOW + 10, WriterCheck::Checking));
    assert_eq!(repo.writer_check(&run.id).unwrap(), WriterCheck::Checking);
    assert!(!tick(NOW + 1_000, WriterCheck::Confirmed));
    assert_eq!(checks.get(), 1);
    assert!(!tick(NOW + 2_010, WriterCheck::Checking));
    assert_eq!(repo.writer_check(&run.id).unwrap(), WriterCheck::Checking);
    assert!(!tick(NOW + 6_010, WriterCheck::Checking));
    assert_eq!(checks.get(), 3);
    assert_eq!(repo.writer_check(&run.id).unwrap(), WriterCheck::NeedsConfirmation);
    let view = serde_json::to_value(repo.run_views().unwrap()).unwrap();
    assert_eq!(view[0]["writerCheck"], "needs_confirmation");
    assert!(tick(NOW + 21_010, WriterCheck::Confirmed));
    let events = repo.events(&run.id, run.revision).unwrap();
    assert_eq!(events.iter().map(|event| event.kind.as_str()).collect::<Vec<_>>(),
        ["writers_confirmation_required", "writers_settled"]);
    assert!(repo.writers_attested(&run.id).unwrap());
}

#[test]
fn manual_stop_confirmation_cannot_overtake_delivery() {
    struct Confirming<'a> {
        repo: &'a Repository,
        id: String,
    }
    impl WorkflowAdapter for Confirming<'_> {
        fn send(&self, _: &StepAttempt) -> DeliveryReceipt {
            let run = self.repo.run(&self.id).unwrap();
            let stopped = engine::stop(self.repo, &self.id, run.revision, NOW + 2).unwrap();
            assert_eq!(
                engine::confirm_stopped(self.repo, &self.id, stopped.revision, NOW + 3)
                    .unwrap_err(),
                "delivery_still_in_progress"
            );
            assert_eq!(self.repo.run(&self.id).unwrap(), stopped);
            assert!(!self.repo.writers_attested(&self.id).unwrap());
            assert_eq!(
                self.repo.lease_owner(&stopped.sessions["plan"]).unwrap(),
                Some(self.id.clone())
            );
            DeliveryReceipt::Accepted {
                turn_id: "late-accepted-turn".into(),
            }
        }
        fn reconcile(&self, _: &StepAttempt) -> DeliveryObservation {
            DeliveryObservation::Unknown
        }
        fn cancel(&self, _: &StepAttempt) -> bool {
            false
        }
    }
    let repo = Repository::memory();
    let run = start(&repo, false);
    let adapter = Confirming {
        repo: &repo,
        id: run.id.clone(),
    };
    let run = engine::dispatch(&repo, &run.id, run.revision, &adapter, NOW + 1).unwrap();
    assert_eq!(run.status, RunStatus::Stopping);
    assert_eq!(
        run.active_attempt().unwrap().turn_id.as_deref(),
        Some("late-accepted-turn")
    );
    let stopped = engine::confirm_stopped(&repo, &run.id, run.revision, NOW + 4).unwrap();
    assert_eq!(stopped.status, RunStatus::Stopped);
    assert!(repo.writers_attested(&run.id).unwrap());
    assert_eq!(repo.lease_owner(&run.sessions["plan"]).unwrap(), None);
    assert_eq!(finish(&repo, &stopped, None, None), stopped);
}

#[test]
fn expired_idle_run_does_not_churn_revisions_or_requeue_after_answer() {
    let repo = Repository::memory();
    let duration = 120 * 60_000;
    let run = start_with_limits(&repo, false, Limits { run_timeout_ms: Some(duration), ..Limits::default() });
    let now = NOW + duration;
    let expired = engine::check_timeout(&repo, &run.id, run.revision, now).unwrap();
    assert_eq!(expired.status, RunStatus::NeedsInput);
    let events = repo.events(&run.id, 0).unwrap().len();
    for tick in 1..5 {
        assert_eq!(
            engine::check_timeout(&repo, &run.id, expired.revision, now + tick).unwrap(),
            expired
        );
    }
    assert_eq!(repo.events(&run.id, 0).unwrap().len(), events);
    assert_eq!(
        engine::answer(&repo, &run.id, expired.revision, "retry".into(), now + 5).unwrap_err(),
        "run_timeout"
    );
    assert_eq!(repo.run(&run.id).unwrap(), expired);
}

#[test]
fn restart_marks_inflight_unknown_and_does_not_replay_a_send() {
    let dir = std::env::temp_dir().join(crate::store::gen_id("linger-workflow-test-"));
    let path = dir.join("workflows.db");
    let f = Fake::default();
    let (id, revision) = {
        let repo = Repository::open(&path).unwrap();
        let r = send(&repo, &start(&repo, false), &f);
        (r.id, r.revision)
    };
    {
        let repo = Repository::open(&path).unwrap();
        assert_eq!(repo.recover(NOW + 10).unwrap(), 1);
        let r = repo.run(&id).unwrap();
        assert!(r.revision > revision);
        assert_eq!(r.status, RunStatus::NeedsReconcile);
        assert_eq!(
            engine::dispatch(&repo, &id, r.revision, &f, NOW + 11).unwrap(),
            r
        );
        assert_eq!(engine::reconcile(&repo, &id, r.revision, &f, NOW + 11).unwrap(), r);
        assert_eq!(f.sent.borrow().len(), 1);
        *f.observation.borrow_mut() = DeliveryObservation::Accepted {
            turn_id: r.active_attempt().unwrap().turn_id.clone().unwrap(),
        };
        let r = engine::reconcile(&repo, &id, r.revision, &f, NOW + 12).unwrap();
        assert_eq!(r.status, RunStatus::Running);
        assert_eq!(send(&repo, &r, &f), r);
        let r = finish(&repo, &r, None, None);
        assert_eq!(r.status, RunStatus::Running);
        assert_eq!(r.current_step, 1);
        let r = send(&repo, &r, &f);
        assert_eq!(finish(&repo, &r, None, None).status, RunStatus::Succeeded);
        assert_eq!(f.sent.borrow().len(), 2);
    }
    let canonical = dir.canonicalize().unwrap();
    assert!(canonical.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    std::fs::remove_dir_all(canonical).unwrap();
}

#[test]
fn restart_during_review_dispatches_requested_repair_once() {
    let repo = Repository::memory();
    let client = Fake::default();
    let plan = send(&repo, &start(&repo, true), &client);
    let execute = send(&repo, &finish(&repo, &plan, None, None), &client);
    let review = send(&repo, &finish(&repo, &execute, None, Some("snapshot")), &client);
    let completion = event(&review, Some(Verdict::ChangesRequested), Some("snapshot"));
    assert_eq!(repo.recover(NOW + 10).unwrap(), 1);

    let repair = engine::observe(&repo, &review.id, &completion, NOW + 11).unwrap();
    assert_eq!(repair.status, RunStatus::Running);
    assert_eq!(repair.current_step, 1);
    assert_eq!(repair.reworks["review"], 1);
    assert_eq!(repair.active_attempt().unwrap().session_id, execute.sessions["execute"]);
    assert_eq!(engine::observe(&repo, &review.id, &completion, NOW + 12).unwrap(), repair);

    let sent = send(&repo, &repair, &client);
    assert_eq!(sent.active_attempt().unwrap().outbox, OutboxStatus::Accepted);
    assert_eq!(send(&repo, &sent, &client), sent);
    assert_eq!(client.sent.borrow().len(), 4);
}

#[test]
fn scheduler_native_inbox_skips_parked_receipts_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workflows.db");
    let repo = Repository::open(&path).unwrap();
    let parked = start(&repo, false);
    let healthy = {
        let definition = definition(false);
        let sessions = definition.steps.iter().map(|step| (
            step.id.clone(), format!("{}-healthy-{}", step.target.engine, step.id),
        )).collect();
        engine::start(&repo, definition, "Healthy task".into(), None, sessions, None, None, NOW).unwrap()
    };
    let parked = repo.update(&parked.id, parked.revision, "runtime_error", NOW + 1, |run| {
        run.status = RunStatus::NeedsReconcile;
        run.reason = Some("runtime_error:review_baseline_hash_missing".into());
        Ok(true)
    }).unwrap();
    let mut blocked_event = event(&parked, None, None);
    for index in 0..100 {
        blocked_event.body = format!("parked completion {index}");
        repo.enqueue_native(&parked.id, &blocked_event).unwrap();
    }
    let healthy_event = event(&healthy, None, None);
    repo.enqueue_native(&healthy.id, &healthy_event).unwrap();
    drop(repo);

    let repo = Repository::open(&path).unwrap();
    let scheduled = repo.scheduler_native_events().unwrap();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].1, healthy.id);
    let reconciliation = repo.native_events().unwrap();
    assert_eq!(reconciliation.len(), 100);
    assert!(reconciliation.iter().all(|(_, id, _)| id == &parked.id));
    let healthy_evidence = repo.native_events_for_attempt(&healthy_event.dispatch_id, &healthy_event.session_id).unwrap();
    assert_eq!(healthy_evidence.len(), 1);
    assert_eq!(healthy_evidence[0].1, healthy.id);
    assert!(repo.native_events_for_attempt(&healthy_event.dispatch_id, &blocked_event.session_id).unwrap().is_empty());
    assert_eq!(repo.native_events_for_attempt(&blocked_event.dispatch_id, &blocked_event.session_id).unwrap().len(), 100);

    repo.update(&parked.id, parked.revision, "stop_requested", NOW + 2, |run| {
        run.status = RunStatus::Stopping;
        Ok(true)
    }).unwrap();
    assert_eq!(repo.scheduler_native_events().unwrap()[0].1, parked.id,
        "stopping still receives native evidence despite a prior runtime error");
}

#[test]
fn restart_requires_resume_when_a_claimed_send_is_confirmed_unsent() {
    let repo = Repository::memory();
    let client = Fake::default();
    let run = start(&repo, false);
    repo.update(&run.id, run.revision, "dispatch_claimed", NOW + 1, |r| {
        let a = r.attempts.last_mut().unwrap();
        a.status = AttemptStatus::Dispatching;
        a.outbox = OutboxStatus::Dispatching;
        a.started_at = Some(NOW + 1);
        Ok(true)
    }).unwrap();
    repo.recover(NOW + 2).unwrap();
    let uncertain = repo.run(&run.id).unwrap();
    assert_eq!(uncertain.active_attempt().unwrap().outbox, OutboxStatus::Unknown);
    *client.observation.borrow_mut() = DeliveryObservation::NotSent;
    let confirmed = engine::reconcile(&repo, &run.id, uncertain.revision, &client, NOW + 3).unwrap();
    assert_eq!(confirmed.status, RunStatus::Paused);
    assert_eq!(send(&repo, &confirmed, &client), confirmed);
    assert!(client.sent.borrow().is_empty());
}

#[test]
fn restart_keeps_the_user_pause_after_matching_completion() {
    for reconcile_first in [false, true] {
        let repo = Repository::memory();
        let client = Fake::default();
        let plan = send(&repo, &start(&repo, false), &client);
        let completion = event(&plan, None, None);
        engine::pause(&repo, &plan.id, plan.revision, NOW + 2).unwrap();
        repo.recover(NOW + 3).unwrap();
        repo.recover(NOW + 4).unwrap();
        if reconcile_first {
            let recovering = repo.run(&plan.id).unwrap();
            *client.observation.borrow_mut() = DeliveryObservation::Accepted {
                turn_id: completion.turn_id.clone(),
            };
            let observed = engine::reconcile(&repo, &plan.id, recovering.revision, &client, NOW + 5).unwrap();
            assert_eq!(observed.status, RunStatus::Paused);
            repo.recover(NOW + 6).unwrap();
        }
        let paused = engine::observe(&repo, &plan.id, &completion, NOW + 7).unwrap();
        assert_eq!(paused.current_step, 1);
        assert_eq!(paused.status, RunStatus::Paused);
        assert_eq!(send(&repo, &paused, &client), paused);
        assert_eq!(client.sent.borrow().len(), 1);
        let resumed = engine::resume(&repo, &plan.id, paused.revision, NOW + 9).unwrap();
        assert_eq!(send(&repo, &resumed, &client).active_attempt().unwrap().status, AttemptStatus::Running);
    }
}

#[test]
fn restart_during_last_step_honors_completion_confirmation() {
    for confirm in [false, true] {
        let repo = Repository::memory();
        let client = Fake::default();
        let mut d = definition(false);
        d.steps[1].confirm_after = confirm;
        let sessions = d.steps.iter().map(|s| (s.id.clone(), format!("{}-session-{}", s.target.engine, s.id))).collect();
        let run = engine::start(&repo, d, "Process text".into(), None, sessions, None, None, NOW).unwrap();
        let plan = send(&repo, &run, &client);
        let last = send(&repo, &finish(&repo, &plan, None, None), &client);
        let completion = event(&last, None, None);
        repo.recover(NOW + 10).unwrap();
        let done = engine::observe(&repo, &run.id, &completion, NOW + 11).unwrap();
        assert_eq!(done.current_step, done.definition.steps.len());
        assert_eq!(done.status, if confirm { RunStatus::Paused } else { RunStatus::Succeeded });
        if confirm {
            assert_eq!(engine::resume(&repo, &run.id, done.revision, NOW + 12).unwrap().status, RunStatus::Succeeded);
        }
        assert_eq!(client.sent.borrow().len(), 2);
    }
}

#[test]
fn queued_intent_survives_restart_without_becoming_unknown() {
    let repo = Repository::memory();
    let r = start(&repo, false);
    assert_eq!(repo.recover(NOW + 5).unwrap(), 0);
    assert_eq!(repo.run(&r.id).unwrap(), r);
}

#[test]
fn workflow_catalog_matches_validation_for_every_role_and_client() {
    let catalog = super::commands::workflow_capabilities();
    let clients = catalog["capabilities"].as_array().unwrap();
    assert_eq!(
        clients.iter().filter_map(|client| client["engine"].as_str()).collect::<Vec<_>>(),
        super::adapter::ENGINES,
    );
    for client in clients {
        let engine = client["engine"].as_str().unwrap();
        let review_access = if matches!(engine, "claude" | "grok") { "snapshot" } else { "evidence" };
        assert_eq!(client["reviewAccess"], review_access, "{engine}");
        for role in [Role::Plan, Role::Text, Role::Execute, Role::Review] {
            let mut d = default_template();
            d.workspace = Some("C:/fixture/project".into());
            let index = if role == Role::Review { 2 } else { 1 };
            d.steps.truncate(index + 1);
            d.steps[index].role = role;
            let target = &mut d.steps[index].target;
            target.engine = engine.into();
            if engine == "grok-bot" { target.session_id = Some("grokbot-agent".into()); }
            target.mode = None;
            target.transport = if role == Role::Execute {client["executionTransport"].as_str().map(str::to_owned)} else {None};
            assert!(client["supportedRoles"].as_array().unwrap().contains(&serde_json::json!(role)), "{engine} {role:?}");
            d.validate().unwrap_or_else(|err| panic!("{engine} {role:?}: {err}"));
            if matches!(engine, "kiro" | "kiro-ide") && role == Role::Execute {
                d.steps[index].target.mode = Some("plan".into());
                assert!(d.validate().unwrap_err().starts_with("engine_has_no_session_modes"));
            }
        }
    }
}

#[test]
fn capability_candidates_do_not_claim_real_client_certification() {
    for &engine in super::adapter::ENGINES {
        assert!(capabilities(engine).unwrap().workflow_ready);
        assert!(!capabilities(engine).unwrap().live_validated);
        assert!(!owns_session(engine, &format!("{engine}-")));
        assert_eq!(owns_session(engine, "grokbot-session"), engine == "grok-bot");
        assert_eq!(owns_session(engine, "aa11bb22-aaaa-bbbb-cccc-112233445566"), engine == "cursor");
    }
    assert!(capabilities("unknown").is_none());
}

#[test]
fn antigravity_accepts_review_after_execution_in_a_native_project() {
    let mut d = antigravity_text_template();
    assert!(d
        .validate()
        .unwrap_err()
        .starts_with("antigravity_requires_open_native_project"));
    d.workspace = Some("C:/native-project".into());
    assert!(d.validate().is_ok());
    d.steps[1].role = Role::Execute;
    d.steps[2].role = Role::Review;
    d.steps[2].repair_target = Some(d.steps[1].id.clone());
    assert!(d.validate().is_ok());
    d.steps[1].role = Role::Text;
    assert!(d
        .validate()
        .unwrap_err()
        .starts_with("review_requires_prior_execution"));
    d.steps[1].role = Role::Execute;
    d.steps[2].target.mode = Some("unverified-mode".into());
    assert!(d
        .validate()
        .unwrap_err()
        .starts_with("engine_has_no_session_modes"));
}

#[test]
fn stop_racing_send_waits_for_its_receipt_then_cancels_that_turn() {
    struct Stopping<'a> {
        repo: &'a Repository,
        id: String,
    }
    impl WorkflowAdapter for Stopping<'_> {
        fn send(&self, _: &StepAttempt) -> DeliveryReceipt {
            let r = self.repo.run(&self.id).unwrap();
            let r = engine::stop(self.repo, &self.id, r.revision, NOW + 2).unwrap();
            assert_eq!(r.status, RunStatus::Stopping);
            let fake = Fake::default();
            fake.cancelled.set(true);
            // A transport's premature cancellation response cannot release the
            // resource while the send call is still on the stack.
            assert_eq!(
                engine::cancel(self.repo, &self.id, &fake, NOW + 3).unwrap(),
                r
            );
            DeliveryReceipt::Accepted {
                turn_id: "native-turn".into(),
            }
        }
        fn reconcile(&self, _: &StepAttempt) -> DeliveryObservation {
            DeliveryObservation::Unknown
        }
        fn cancel(&self, _: &StepAttempt) -> bool {
            true
        }
    }
    let repo = Repository::memory();
    let r = start(&repo, false);
    let adapter = Stopping {
        repo: &repo,
        id: r.id.clone(),
    };
    let r = engine::dispatch(&repo, &r.id, r.revision, &adapter, NOW + 1).unwrap();
    assert_eq!(r.status, RunStatus::Stopping);
    assert_eq!(
        r.active_attempt().unwrap().status,
        AttemptStatus::CancelRequested
    );
    assert!(repo.lease_owner(&r.sessions["plan"]).unwrap().is_some());
    assert_eq!(
        engine::cancel(&repo, &r.id, &adapter, NOW + 4)
            .unwrap()
            .status,
        RunStatus::Stopped
    );
}

#[test]
fn failed_execution_cannot_replace_evidence_for_an_accepted_snapshot() {
    let repo = Repository::memory();
    let fake = Fake::default();
    let plan = send(&repo, &start(&repo, true), &fake);
    let execute = send(&repo, &finish(&repo, &plan, None, None), &fake);
    let mut accepted = event(&execute, None, Some("snapshot-a"));
    accepted.code_diff = Some("+accepted A".into());
    accepted.verification = Some(serde_json::json!({"snapshotId":"snapshot-a","status":"passed"}));
    let review = engine::observe(&repo, &execute.id, &accepted, NOW + 4).unwrap();
    let review = send(&repo, &review, &fake);
    let repair = send(&repo, &finish(&repo, &review, Some(Verdict::ChangesRequested), Some("snapshot-a")), &fake);

    let mut malformed = event(&repair, None, Some("snapshot-b"));
    malformed.body = "repaired but missing result block".into();
    malformed.code_diff = Some("+attempted B".into());
    malformed.verification = Some(serde_json::json!({"snapshotId":"snapshot-b","status":"not_run"}));
    let bundle = serde_json::json!({"snapshot":"snapshot-b","diff":malformed.code_diff,"checks":malformed.verification});
    let key = format!("snapshot:{}", malformed.dispatch_id);
    repo.put_meta(&key, &bundle).unwrap();
    let correcting = engine::observe(&repo, &repair.id, &malformed, NOW + 8).unwrap();
    let correcting = send(&repo, &correcting, &fake);
    let correction = correcting.active_attempt().unwrap();
    assert_eq!(correction.correction_snapshot_id.as_deref(), Some("snapshot-b"));
    assert_eq!(super::runtime::correction_execution_bundle(&repo, &correcting, correction, "snapshot-b").unwrap(), bundle);

    let mut failed = event(&correcting, None, Some("snapshot-b"));
    failed.code_diff = malformed.code_diff.clone();
    failed.verification = malformed.verification.clone();
    failed.body = format!("```linger-workflow-result\n{}\n```", serde_json::json!({
        "version":1,"dispatchId":failed.dispatch_id,"status":"failed","summary":"repair could not complete"
    }));
    let settled = engine::observe(&repo, &repair.id, &failed, NOW + 9).unwrap();
    assert_eq!(settled.status, RunStatus::NeedsInput);
    assert_eq!(settled.code_snapshot_id.as_deref(), Some("snapshot-a"));
    assert_eq!(settled.code_diff, "+accepted A");
    assert_eq!(settled.verification, accepted.verification.unwrap());
    assert_eq!(settled.artifacts.last().unwrap().code_snapshot_id.as_deref(), Some("snapshot-b"));
    assert_eq!(repo.meta(&key).unwrap(), Some(bundle));
}

#[test]
fn format_correction_retains_execution_snapshot_without_rerunning_code() {
    let repo = Repository::memory();
    let fake = Fake::default();
    let r = finish(&repo, &send(&repo, &start(&repo, true), &fake), None, None);
    let r = send(&repo, &r, &fake);
    let mut e = event(&r, None, Some("snapshot-1"));
    e.body = "implemented but format invalid".into();
    let r = engine::observe(&repo, &r.id, &e, NOW + 2).unwrap();
    assert_eq!(
        r.active_attempt()
            .unwrap()
            .correction_snapshot_id
            .as_deref(),
        Some("snapshot-1")
    );
    let r = send(&repo, &r, &fake);
    let r = finish(&repo, &r, None, None);
    assert_eq!(r.current_step, 2);
    assert_eq!(r.code_snapshot_id.as_deref(), Some("snapshot-1"));
}

#[test]
fn recovery_is_idempotent_and_does_not_grow_events_on_repeated_checks() {
    let repo = Repository::memory();
    let r = send(&repo, &start(&repo, false), &Fake::default());
    assert_eq!(repo.recover(NOW + 5).unwrap(), 1);
    let before = repo.run(&r.id).unwrap();
    assert_eq!(repo.recover(NOW + 6).unwrap(), 0);
    assert_eq!(repo.run(&r.id).unwrap(), before);
}

#[test]
fn newer_database_versions_are_rejected_without_downgrade() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA user_version=3").unwrap();
    assert!(Repository::from_connection(db).is_err());
}

#[test]
fn sqlite_write_failure_rolls_back_run_attempt_outbox_and_event_together() {
    let repo = Repository::memory();
    let fake = Fake::default();
    let r = finish(&repo, &send(&repo, &start(&repo, false), &fake), None, None);
    let before_events = repo.events(&r.id, 0).unwrap().len();
    let error = repo
        .update(&r.id, r.revision, "corrupt", NOW + 10, |run| {
            run.artifacts[0].body.push_str("illegal mutation");
            run.attempts.last_mut().unwrap().outbox = OutboxStatus::Cancelled;
            Ok(true)
        })
        .unwrap_err();
    assert_eq!(error, "workflow_artifact_is_immutable");
    assert_eq!(repo.run(&r.id).unwrap(), r);
    assert_eq!(repo.events(&r.id, 0).unwrap().len(), before_events);
}

#[test]
fn concurrent_dispatch_claims_contact_the_adapter_only_once() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Barrier,
    };
    #[derive(Default)]
    struct Counter(AtomicUsize);
    impl WorkflowAdapter for Counter {
        fn send(&self, _: &StepAttempt) -> DeliveryReceipt {
            self.0.fetch_add(1, Ordering::SeqCst);
            DeliveryReceipt::Accepted {
                turn_id: "one-turn".into(),
            }
        }
        fn reconcile(&self, _: &StepAttempt) -> DeliveryObservation {
            DeliveryObservation::Unknown
        }
        fn cancel(&self, _: &StepAttempt) -> bool {
            false
        }
    }
    let repo = Arc::new(Repository::memory());
    let counter = Arc::new(Counter::default());
    let barrier = Arc::new(Barrier::new(2));
    let run = start(&repo, false);
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let repo = repo.clone();
            let counter = counter.clone();
            let barrier = barrier.clone();
            let run = run.clone();
            std::thread::spawn(move || {
                barrier.wait();
                engine::dispatch(&repo, &run.id, run.revision, &*counter, NOW + 1)
            })
        })
        .collect();
    let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
}

#[test]
fn stopping_an_unknown_delivery_requires_reconciliation_before_release() {
    let repo = Repository::memory();
    let fake = Fake::default();
    *fake.receipt.borrow_mut() = Some(DeliveryReceipt::Unknown {
        reason: "lost receipt".into(),
    });
    let r = send(&repo, &start(&repo, false), &fake);
    let r = engine::stop(&repo, &r.id, r.revision, NOW + 2).unwrap();
    fake.cancelled.set(true);
    assert_eq!(engine::cancel(&repo, &r.id, &fake, NOW + 3).unwrap(), r);
    assert!(repo.lease_owner(&r.sessions["plan"]).unwrap().is_some());
    *fake.observation.borrow_mut() = DeliveryObservation::NotSent;
    let r = engine::reconcile(&repo, &r.id, r.revision, &fake, NOW + 4).unwrap();
    assert_eq!(r.status, RunStatus::Stopped);
    assert!(r.possible_writer_sessions().is_empty());
    assert_eq!(repo.lease_owner(&r.sessions["plan"]).unwrap(), None);
}

#[test]
fn native_client_failure_does_not_request_format_correction_or_advance() {
    let repo = Repository::memory();
    let r = send(&repo, &start(&repo, false), &Fake::default());
    let mut e = event(&r, None, None);
    e.kind = EvidenceKind::TransportFailed;
    e.body = "provider unavailable".into();
    let r = engine::observe(&repo, &r.id, &e, NOW + 2).unwrap();
    assert_eq!(r.status, RunStatus::NeedsInput);
    assert_eq!(r.attempts.len(), 1);
    assert_eq!(r.current_step, 0);
    assert!(r.artifacts.is_empty());
}

#[test]
fn disconnect_keeps_inflight_lease_and_requires_reconciliation() {
    let repo = Repository::memory();
    let r = send(&repo, &start(&repo, false), &Fake::default());
    let mut e = event(&r, None, None);
    e.kind = EvidenceKind::Disconnected;
    let r = engine::observe(&repo, &r.id, &e, NOW + 2).unwrap();
    assert_eq!(r.status, RunStatus::NeedsReconcile);
    assert!(r.has_in_flight());
    assert!(repo.lease_owner(&r.sessions["plan"]).unwrap().is_some());
}

#[test]
fn different_sessions_can_share_one_writable_run_directory() {
    let repo = Repository::memory();
    let r = start(&repo, true);
    let sessions: BTreeMap<String, String> = r
        .sessions
        .iter()
        .map(|(step, session)| (step.clone(), format!("{session}-other")))
        .collect();
    let second = engine::start(
        &repo,
        definition(true),
        "other task".into(),
        None,
        sessions.clone(),
        Some("C:\\isolated\\run1\\".into()),
        None,
        NOW + 1,
    )
    .unwrap();
    assert_eq!(repo.runs().unwrap().len(), 2);
    assert_eq!(
        repo.lease_owner("chatgpt-session-plan").unwrap().as_deref(),
        Some(r.id.as_str())
    );
    assert_eq!(
        repo.lease_owner("chatgpt-session-plan-other").unwrap().as_deref(),
        Some(second.id.as_str())
    );
    // Reusing an active session is still rejected.
    let error = engine::start(
        &repo,
        definition(true),
        "overlapping session".into(),
        None,
        sessions,
        Some("C:\\isolated\\run1\\".into()),
        None,
        NOW + 2,
    )
    .unwrap_err();
    assert!(error.starts_with("workflow_resource_busy:session:"));
    assert_eq!(repo.runs().unwrap().len(), 2);
}

#[test]
fn durable_dispatcher_query_respects_run_status_and_backoff() {
    let repo = Repository::memory();
    let r = start(&repo, false);
    assert_eq!(
        repo.pending_dispatches(NOW).unwrap(),
        vec![(
            r.id.clone(),
            r.active_attempt().unwrap().dispatch_id.clone()
        )]
    );
    let r = engine::pause(&repo, &r.id, r.revision, NOW + 1).unwrap();
    assert!(repo.pending_dispatches(NOW + 1).unwrap().is_empty());
    let r = engine::resume(&repo, &r.id, r.revision, NOW + 2).unwrap();
    let fake = Fake::default();
    *fake.receipt.borrow_mut() = Some(DeliveryReceipt::Busy);
    let r = send(&repo, &r, &fake);
    assert!(repo
        .pending_dispatches(r.updated_at + 1)
        .unwrap()
        .is_empty());
    assert_eq!(
        repo.pending_dispatches(r.active_attempt().unwrap().not_before)
            .unwrap()
            .len(),
        1
    );
    let r = engine::stop(&repo, &r.id, r.revision, NOW + 4).unwrap();
    assert!(repo.pending_dispatches(NOW + 100_000).unwrap().is_empty());
    assert_eq!(r.status, RunStatus::Stopped);
}

#[test]
fn native_inbox_deduplicates_completion_and_keeps_distinct_lifecycle_evidence() {
    let repo = Repository::memory();
    let r = send(&repo, &start(&repo, false), &Fake::default());
    let mut e = event(&r, None, None);
    repo.enqueue_native(&r.id, &e).unwrap();
    repo.enqueue_native(&r.id, &e).unwrap();
    assert_eq!(repo.native_events().unwrap().len(), 1);
    e.kind = EvidenceKind::Disconnected;
    repo.enqueue_native(&r.id, &e).unwrap();
    let rows = repo.native_events().unwrap();
    assert_eq!(rows.len(), 2);
    repo.ack_native(&rows[0].0).unwrap();
    assert_eq!(repo.native_events().unwrap().len(), 1);
    repo.put_meta(
        "snapshot:test",
        &serde_json::json!({"sha":"immutable-snapshot"}),
    )
    .unwrap();
    assert_eq!(
        repo.meta("snapshot:test").unwrap().unwrap()["sha"],
        "immutable-snapshot"
    );
    let r = engine::stop(&repo, &r.id, r.revision, NOW + 4).unwrap();
    let f = Fake::default();
    f.cancelled.set(true);
    engine::cancel(&repo, &r.id, &f, NOW + 5).unwrap();
    assert!(repo.native_events().unwrap().is_empty());
    repo.enqueue_native(&r.id, &e).unwrap();
    assert!(
        repo.native_events().unwrap().is_empty(),
        "late terminal evidence cannot starve live runs"
    );
}

#[test]
fn pending_session_replacement_acquires_new_lease_transactionally() {
    let repo = Repository::memory();
    let r = start(&repo, false);
    let r = engine::pause(&repo, &r.id, r.revision, NOW + 1).unwrap();
    let original = r.definition.clone();
    let changed = repo
        .update(&r.id, r.revision, "pending_step_changed", NOW + 2, |r| {
            r.definition_history.push(r.definition.clone());
            r.sessions
                .insert("execute".into(), "claude-replacement".into());
            Ok(true)
        })
        .unwrap();
    assert_eq!(
        repo.lease_owner("claude-replacement").unwrap(),
        Some(r.id.clone())
    );
    assert_eq!(changed.definition_history, vec![original]);
    assert!(repo
        .update(&r.id, r.revision, "stale_edit", NOW + 3, |r| {
            r.sessions.insert("execute".into(), "claude-orphan".into());
            Ok(true)
        })
        .is_err());
    assert_eq!(repo.lease_owner("claude-orphan").unwrap(), None);
}

#[test]
fn review_validation_accepts_evidence_defaults_and_only_plan_mode_for_snapshot_clients() {
    let mut d = definition(true);
    d.steps[2].target.engine = "chatgpt".into();
    d.validate().unwrap();
    d.steps[2].target.engine = "claude".into();
    d.steps[2].target.mode = Some("bypassPermissions".into());
    assert!(d
        .validate()
        .unwrap_err()
        .starts_with("review_requires_readonly_plan_mode"));
    d.steps[2].target.mode = Some("plan".into());
    d.validate().unwrap();
    d.steps[0].target.mode = Some("plan".into());
    assert!(d
        .validate()
        .unwrap_err()
        .starts_with("engine_has_no_session_modes"));
}

#[test]
fn quota_rejected_and_turn_failed_enter_waiting_quota_and_ignore_prose_errors() {
    let stub = |receipt: DeliveryReceipt| Fake {
        receipt: RefCell::new(Some(receipt)),
        ..Default::default()
    };

    // Pre-send quota rejection enters WaitingQuota immediately with next_check_at_ms == NOW + 10.
    let repo = Repository::memory();
    let run = start(&repo, false);
    assert_eq!(run.definition.limits.quota_policy, QuotaPolicy::WaitAndResume);
    let waiting = engine::dispatch(
        &repo,
        &run.id,
        run.revision,
        &stub(DeliveryReceipt::QuotaRejected {
            reason: "insufficient_ai_credits".into(),
            reset_at_ms: Some(NOW + 300_000),
        }),
        NOW + 10,
    )
    .unwrap();
    assert_eq!(waiting.status, RunStatus::WaitingQuota);
    let qw = waiting.quota_wait.as_ref().unwrap();
    assert_eq!(qw.source, QuotaWaitSource::PreSendRejected);
    assert_eq!(qw.reason, "insufficient_ai_credits");
    assert_eq!(qw.reset_at_ms, Some(NOW + 300_000));
    assert_eq!(qw.next_check_at_ms, NOW + 10);

    // Prose mentioning quota/429 without structured failure stays NeedsInput.
    let repo = Repository::memory();
    let prose_run = start(&repo, false);
    let prose_run = send(&repo, &prose_run, &stub(DeliveryReceipt::Accepted { turn_id: "t1".into() }));
    let mut prose_event = event(&prose_run, None, None);
    prose_event.kind = EvidenceKind::TransportFailed;
    prose_event.body = "429 quota exceeded usageLimitExceeded".into();
    prose_event.failure = None;
    let prose_after = engine::observe(&repo, &prose_run.id, &prose_event, NOW + 20).unwrap();
    assert_eq!(prose_after.status, RunStatus::NeedsInput);
    assert!(prose_after.quota_wait.is_none());

    // Structured mid-turn QuotaExhausted enters WaitingQuota and adds continuation notice on resume.
    let repo = Repository::memory();
    let turn_run = start(&repo, false);
    let turn_run = send(&repo, &turn_run, &stub(DeliveryReceipt::Accepted { turn_id: "t2".into() }));
    let mut q_event = event(&turn_run, None, None);
    q_event.kind = EvidenceKind::TransportFailed;
    q_event.body = "limit hit".into();
    q_event.failure = Some(DeliveryFailure::QuotaExhausted {
        account_id: None,
        reason: "usage_limit_exceeded".into(),
        reset_at_ms: Some(NOW + 600_000),
    });
    let turn_waiting = engine::observe(&repo, &turn_run.id, &q_event, NOW + 30).unwrap();
    assert_eq!(turn_waiting.status, RunStatus::WaitingQuota);
    assert_eq!(turn_waiting.quota_wait.as_ref().unwrap().source, QuotaWaitSource::TurnFailed);

    let resumed = engine::resume_from_quota(&repo, &turn_waiting.id, turn_waiting.revision, NOW + 60, None).unwrap();
    assert_eq!(resumed.status, RunStatus::Running);
    assert!(resumed.quota_wait.is_none());
    assert_eq!(resumed.total_quota_wait_ms, 30);
    assert_eq!(resumed.quota_auto_resumes, 1);
    let new_attempt = resumed.active_attempt().unwrap();
    assert!(new_attempt.prompt.contains("[Quota Recovery Notice]"));
    assert_ne!(new_attempt.dispatch_id, turn_waiting.active_attempt().unwrap().dispatch_id);
    assert_eq!(new_attempt.prompt_hash, context::hash(&new_attempt.prompt));

    // NeedsInput policy opts out of auto waiting.
    let repo = Repository::memory();
    let mut opt_out = definition(false);
    opt_out.limits.quota_policy = QuotaPolicy::NeedsInput;
    let opt_run = start_definition(&repo, opt_out);
    let opt_after = engine::dispatch(
        &repo,
        &opt_run.id,
        opt_run.revision,
        &stub(DeliveryReceipt::QuotaRejected { reason: "usage_limit_exceeded".into(), reset_at_ms: None }),
        NOW + 10,
    )
    .unwrap();
    assert_eq!(opt_after.status, RunStatus::NeedsInput);
    assert!(opt_after.quota_wait.is_none());
}

#[test]
fn quota_wait_pauses_timeout_switches_backup_session_and_caps_resumes() {
    let stub = |receipt: DeliveryReceipt| Fake {
        receipt: RefCell::new(Some(receipt)),
        ..Default::default()
    };
    let repo = Repository::memory();
    let mut d = definition(true);
    d.limits.run_timeout_ms = Some(100);
    let r = start_definition(&repo, d);
    let r = engine::dispatch(
        &repo,
        &r.id,
        r.revision,
        &stub(DeliveryReceipt::QuotaRejected {
            reason: "free_usage_exhausted".into(),
            reset_at_ms: Some(NOW + 500_000),
        }),
        NOW + 20,
    )
    .unwrap();
    assert_eq!(r.status, RunStatus::WaitingQuota);

    // Timeout check skips WaitingQuota even well past run_timeout_ms.
    let still_waiting = engine::check_timeout(&repo, &r.id, r.revision, NOW + 10_000).unwrap();
    assert_eq!(still_waiting.status, RunStatus::WaitingQuota);

    // Pause -> Resume re-enters WaitingQuota cleanly while preserving frozen wait time.
    let paused = engine::pause(&repo, &still_waiting.id, still_waiting.revision, NOW + 1_020).unwrap();
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.reason.as_deref(), Some("quota_wait_paused"));
    assert_eq!(paused.total_quota_wait_ms, 1_000);
    let back = engine::resume(&repo, &paused.id, paused.revision, NOW + 1_030).unwrap();
    assert_eq!(back.status, RunStatus::WaitingQuota);

    // Switching to a backup account acquires the new session lease and prevents review/execute collision.
    let repo2 = Repository::memory();
    let r2 = start(&repo2, true);
    let r2 = send(&repo2, &r2, &stub(DeliveryReceipt::Accepted { turn_id: "plan-t".into() }));
    let r2 = engine::observe(&repo2, &r2.id, &event(&r2, None, None), NOW + 10).unwrap();
    assert_eq!(r2.current_step, 1);
    let r2 = engine::dispatch(
        &repo2,
        &r2.id,
        r2.revision,
        &stub(DeliveryReceipt::QuotaRejected {
            reason: "free_usage_exhausted".into(),
            reset_at_ms: None,
        }),
        NOW + 15,
    )
    .unwrap();
    let err = engine::resume_from_quota(
        &repo2,
        &r2.id,
        r2.revision,
        NOW + 20,
        Some((r2.sessions["review"].clone(), "backup".into(), Some("acct-1".into()))),
    );
    assert!(err.is_err());

    let switched = engine::resume_from_quota(
        &repo2,
        &r2.id,
        r2.revision,
        NOW + 25,
        Some(("grok-backup".into(), "backup@example.test".into(), Some("acct-a".into()))),
    )
    .unwrap();
    assert_eq!(switched.status, RunStatus::Running);
    assert_eq!(switched.sessions.get("execute").map(String::as_str), Some("grok-backup"));
    assert_eq!(switched.quota_exhausted_accounts, vec!["acct-a".to_string()]);
    assert_eq!(repo2.lease_owner("grok-backup").unwrap(), Some(switched.id.clone()));
    assert!(switched.active_attempt().unwrap().prompt.contains("backup account"));

    // Cap auto resumes at MAX_QUOTA_RESUMES.
    let repo3 = Repository::memory();
    let mut capped = start(&repo3, false);
    for i in 0..engine::MAX_QUOTA_RESUMES {
        let w = engine::dispatch(
            &repo3,
            &capped.id,
            capped.revision,
            &stub(DeliveryReceipt::QuotaRejected { reason: "usage_limit_exceeded".into(), reset_at_ms: None }),
            NOW + 10 + i as i64 * 10,
        )
        .unwrap();
        assert_eq!(w.status, RunStatus::WaitingQuota);
        capped = engine::resume_from_quota(&repo3, &w.id, w.revision, NOW + 15 + i as i64 * 10, None).unwrap();
    }
    let blocked = engine::dispatch(
        &repo3,
        &capped.id,
        capped.revision,
        &stub(DeliveryReceipt::QuotaRejected { reason: "usage_limit_exceeded".into(), reset_at_ms: None }),
        NOW + 200,
    )
    .unwrap();
    assert_eq!(blocked.status, RunStatus::NeedsInput);
    assert_eq!(blocked.reason.as_deref(), Some("quota_resume_limit_reached:usage_limit_exceeded"));
}

#[test]
fn quota_pause_cursor_keeps_account_and_does_not_bill_the_same_wait_twice() {
    let repo = Repository::memory();
    let r = send(&repo, &start(&repo, false), &Fake::default());
    let mut failure = event(&r, None, None);
    failure.kind = EvidenceKind::TransportFailed;
    failure.failure = Some(DeliveryFailure::QuotaExhausted {
        reason: "cursor_out_of_usage".into(), reset_at_ms: Some(NOW + 500_000),
        account_id: Some("original".into()),
    });
    let r = engine::observe(&repo, &r.id, &failure, NOW + 10).unwrap();
    let r = engine::pause(&repo, &r.id, r.revision, NOW + 20).unwrap();
    let r = engine::resume(&repo, &r.id, r.revision, NOW + 100).unwrap();
    assert_eq!(r.quota_wait.as_ref().unwrap().account_id.as_deref(), Some("original"));
    let r = engine::pause(&repo, &r.id, r.revision, NOW + 130).unwrap();
    let r = engine::stop(&repo, &r.id, r.revision, NOW + 180).unwrap();
    assert_eq!(r.total_quota_wait_ms, 40);
    assert!(r.reason.is_none() && r.quota_wait.is_none());
}

#[test]
fn quota_step_elapsed_survives_immediate_retry_but_not_the_next_step() {
    let repo = Repository::memory();
    let mut d = definition(false);
    d.limits.step_timeout_ms = Some(60_000);
    let mut failure = Fake::default();
    failure.receipt = RefCell::new(Some(DeliveryReceipt::QuotaRejected {
        reason: "limit".into(), reset_at_ms: None,
    }));
    let r = send(&repo, &start_definition(&repo, d), &Fake::default());
    let mut e = event(&r, None, None);
    e.kind = EvidenceKind::TransportFailed;
    e.failure = Some(DeliveryFailure::QuotaExhausted {
        reason: "limit".into(), reset_at_ms: None, account_id: None,
    });
    let r = engine::observe(&repo, &r.id, &e, r.updated_at + 50_000).unwrap();
    let r = engine::retry_quota_now(&repo, &r.id, r.revision, r.updated_at + 90_000).unwrap();
    let r = send(&repo, &r, &failure);
    let r = engine::resume_from_quota(&repo, &r.id, r.revision, r.updated_at + 10_000, None).unwrap();
    assert_eq!(r.remaining_ms(Some(r.updated_at), r.updated_at), Some(10_000));
    let next = finish(&repo, &send(&repo, &r, &Fake::default()), None, None);
    assert_eq!(next.current_step, 1);
    assert_eq!(next.remaining_ms(Some(next.updated_at), next.updated_at), Some(60_000));
}

#[test]
fn quota_retarget_paused_correction_preserves_read_only_delivery() {
    let repo = Repository::memory();
    let fake = Fake::default();
    let r = finish(&repo, &send(&repo, &start(&repo, true), &fake), None, None);
    let r = send(&repo, &r, &fake);
    let mut e = event(&r, None, Some("snapshot-1"));
    e.body = "implemented but format invalid".into();
    let r = engine::observe(&repo, &r.id, &e, r.updated_at + 1).unwrap();
    fake.receipt.replace(Some(DeliveryReceipt::QuotaRejected {
        reason: "limit".into(), reset_at_ms: None,
    }));
    let r = send(&repo, &r, &fake);
    let r = engine::retry_quota_now(&repo, &r.id, r.revision, r.updated_at + 1).unwrap();
    let mut r = engine::pause(&repo, &r.id, r.revision, r.updated_at + 1).unwrap();
    let mut expected = r.active_attempt().unwrap().clone();
    assert!(expected.prompt.contains("Do not execute commands or modify files"));
    assert!(expected.prompt.contains(&e.body));
    expected.session_id = "replacement".into();
    let definition = r.definition.clone();
    let index = r.current_step;
    super::runtime::set_step_binding(&mut r, definition, index, expected.session_id.clone()).unwrap();
    assert_eq!(r.active_attempt(), Some(&expected));
}
