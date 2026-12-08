//! M2 version transitions use real SQLite/files and the existing host fixtures.
use super::*;
use crate::dev_teams::{amendments as a, candidates, native_service as ns, operator};

#[test]
fn simultaneous_stop_and_revision_never_requeues_and_preflight_cannot_hide_the_stop() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    let mut job = running_job(&mut f);
    super::super::super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut worker,
        now,
    )
    .unwrap();
    super::super::super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut worker,
        now,
    )
    .unwrap();
    f.repo.execute(running_amend()).unwrap();
    f.repo
        .execute(Request::ControlAutonomousGoal {
            operation_id: "stop-with-revision".into(),
            session_id: "conversation-one".into(),
            goal_id: "goal-loop".into(),
            control: RunControl::Stop,
        })
        .unwrap();
    ns::update(&mut f.repo, &mut job, "preflight", "stale progress").unwrap();
    assert_eq!(
        f.tx(|tx| ns::get(tx, "goal-loop")).unwrap()["status"],
        "stopping"
    );
    assert_eq!(
        a::checkpoint(&mut f.repo, &mut job, Some(&host)).unwrap_err(),
        "team_execution_stopped"
    );
    let actual = super::super::super::workspace::scan(&path).unwrap();
    f.tx(|tx| c::stop_after_drain(tx, &host, "run-one", &actual.tree_hash, now))
        .unwrap();
    let run = f.get();
    assert_eq!(run.status, RunStatus::Cancelled);
    assert!(!run.delivered());
    assert!(run
        .tasks
        .iter()
        .all(|t| matches!(t.status, TaskStatus::Passed | TaskStatus::Cancelled)));
    assert!(run
        .tasks
        .iter()
        .flat_map(|t| &t.attempts)
        .all(|a| a.native_terminal && a.write_settled));
    assert_eq!(
        f.tx(|tx| operator::get_goal(tx, "goal-loop"))
            .unwrap()
            .revision,
        2
    );
    assert_eq!(job.goal.revision, 1);
}

#[test]
fn in_flight_writer_is_superseded_only_after_drain_and_its_late_terminal_cannot_pass() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    let mut job = running_job(&mut f);
    super::super::super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut worker,
        now,
    )
    .unwrap();
    super::super::super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut worker,
        now,
    )
    .unwrap();
    let active = f.get();
    assert_eq!(active.tasks[0].status, TaskStatus::Running);
    let attempt = active.tasks[0].attempts.last().unwrap().clone();
    std::fs::write(path.join("main.txt"), b"drained partial work").unwrap();
    f.repo.execute(running_amend()).unwrap();
    a::checkpoint(&mut f.repo, &mut job, Some(&host)).unwrap();
    let old = f.get();
    assert_eq!(old.tasks[0].status, TaskStatus::Cancelled);
    assert_eq!(old.status, RunStatus::Cancelled);
    let terminal = c::Terminal {
        session: attempt.native_session_id.unwrap(),
        turn: attempt.native_turn_id.unwrap(),
        input_hash: attempt.input_hash,
        outcome: c::NativeOutcome::Completed,
        write_settled: true,
        candidate_hash: Some(old.candidate_hash),
        summary: Some("late".into()),
    };
    assert_eq!(
        f.tx(|tx| c::terminal(
            tx,
            &host,
            "run-one",
            &attempt.dispatch_id,
            "late-completion",
            terminal,
            now
        ))
        .unwrap_err(),
        "team_terminal_mismatch"
    );
    let seed = a::seed(&mut f.repo, &job.goal).unwrap().unwrap();
    assert_eq!(
        std::fs::read(PathBuf::from(seed.path).join("main.txt")).unwrap(),
        b"drained partial work"
    );
}

#[test]
fn global_regression_reopens_all_autonomous_module_scopes_including_independent_branches() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    running_job(&mut f);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    let mut run = f.get();
    let mut second = run.tasks[0].clone();
    second.definition.id = "independent-module".into();
    second.definition.depends_on.clear();
    run.plan.tasks.push(second.definition.clone());
    run.tasks.push(second);
    f.tx(|tx| c::save(tx, &mut run, "multi_module_fixture", json!({})))
        .unwrap();
    f.tx(|tx| {
        c::final_repair(
            tx,
            &host,
            "run-one",
            Some("independent-module"),
            json!({"feedback":"cross-module regression"}),
            now,
        )
    })
    .unwrap();
    let run = f.get();
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(run.tasks[1].status, TaskStatus::Pending);
    assert!(run.tasks.iter().all(|t| t.output_hash.is_none()));
    assert!(run.pending_delivery.is_none());
}

fn amend(goal: &str, op: &str, revision: u64, text: &str) -> Request {
    Request::AmendAutonomousGoal {
        operation_id: op.into(),
        session_id: "chat-one".into(),
        goal_id: goal.into(),
        expected_requirement_revision: revision,
        supplement: text.into(),
    }
}
fn queued(f: &mut Fixture) -> String {
    let request = auto_request(f, "intake", "chat-one");
    f.repo.execute(request).unwrap()["goalId"]
        .as_str()
        .unwrap()
        .into()
}
fn running_job(f: &mut Fixture) -> ns::Job {
    bind_auto(f);
    let run = f.get();
    let goal = f.tx(|tx| operator::get_goal(tx, "goal-loop")).unwrap();
    let job = ns::Job {
        question: None,
        goal,
        team: run.team_snapshot,
        status: "running".into(),
        phase: "development".into(),
        model_calls: 1,
        run_id: Some("run-one".into()),
        message: "running".into(),
        started_at_ms: run.started_at_ms.unwrap(),
    };
    f.tx(|tx| ns::save(tx, &job)).unwrap();
    job
}
fn running_amend() -> Request {
    let mut r = amend(
        "goal-loop",
        "amend-running",
        1,
        "Also preserve zero values.",
    );
    if let Request::AmendAutonomousGoal { session_id, .. } = &mut r {
        *session_id = "conversation-one".into()
    }
    r
}

#[test]
fn queued_versions_are_append_only_owned_replayed_and_coalesced_without_resetting_budget() {
    let mut f = Fixture::new();
    let id = queued(&mut f);
    let mut job: ns::Job = serde_json::from_value(f.tx(|tx| ns::get(tx, &id)).unwrap()).unwrap();
    job.model_calls = 3;
    job.question = Some("ambiguous".into());
    f.tx(|tx| ns::save(tx, &job)).unwrap();
    let request = amend(&id, "amend-two", 1, "新增乘法模块，拒绝非有限数值。");
    let first = f.repo.execute(request.clone()).unwrap();
    assert_eq!(first["requirementRevision"], 2);
    assert_eq!(first["activeRequirementRevision"], 1);
    assert_eq!(first["pendingRevision"], true);
    assert_eq!(f.repo.execute(request).unwrap(), first);
    assert_eq!(
        f.repo.execute(amend(&id, "stale", 1, "stale")).unwrap_err(),
        "team_requirement_revision_conflict"
    );
    let mut other = amend(&id, "wrong-owner", 2, "wrong");
    if let Request::AmendAutonomousGoal { session_id, .. } = &mut other {
        *session_id = "chat-two".into()
    }
    assert_eq!(
        f.repo.execute(other).unwrap_err(),
        "team_autonomous_session_mismatch"
    );
    f.repo
        .execute(amend(&id, "amend-three", 2, "保持 add 行为。"))
        .unwrap();
    a::checkpoint(&mut f.repo, &mut job, None).unwrap();
    assert_eq!(job.goal.revision, 3);
    assert_eq!(job.model_calls, 3);
    assert_eq!(
        job.started_at_ms,
        first["execution"]["startedAtMs"].as_u64().unwrap()
    );
    assert!(job.question.is_none());
    assert_eq!(job.status, "queued");
    let history = a::history(&mut f.repo, &id).unwrap();
    assert_eq!(history.as_array().unwrap().len(), 3);
    assert_eq!(history[1]["operationId"], "amend-two");
    assert!(job.goal.requirement.contains("新增乘法"));
    assert!(job.goal.requirement.contains("保持 add"));
    assert_eq!(
        f.tx(|tx| operator::get_goal_revision(tx, &id, 1))
            .unwrap()
            .revision,
        1
    );
}

#[test]
fn active_revision_waits_for_drain_preserves_code_and_cumulative_cost_and_rejects_old_dispatch() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    let mut job = running_job(&mut f);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    let before = f.get();
    let used = before.attempts_used.max(job.model_calls);
    let original = before.plan.baseline_hash.clone();
    f.repo.execute(running_amend()).unwrap();
    assert_eq!(
        f.tx(|tx| c::claim(tx, &host, "run-one", now)).unwrap_err(),
        a::PENDING
    );
    assert_eq!(
        a::checkpoint(&mut f.repo, &mut job, None).unwrap_err(),
        "team_replan_drain_required"
    );
    a::checkpoint(&mut f.repo, &mut job, Some(&host)).unwrap();
    assert_eq!(f.get().status, RunStatus::Cancelled);
    assert_eq!(f.get().delivery_status, "superseded");
    assert!(!f.get().delivered());
    assert_eq!(job.goal.revision, 2);
    assert!(job.run_id.is_none());
    assert!(job.model_calls >= used);
    let seed = a::seed(&mut f.repo, &job.goal).unwrap().unwrap();
    assert_eq!(
        std::fs::read(PathBuf::from(&seed.path).join("main.txt")).unwrap(),
        b"native-fixture-round-1"
    );
    let mut plan = before.plan;
    plan.run_id = "run-revision-two".into();
    plan.original_requirement = job.goal.requirement.clone();
    let request = Request::PrepareGoalRun {
        operation_id: "prepare-second".into(),
        goal_id: job.goal.goal_id.clone(),
        expected_goal_revision: 2,
        plan,
    };
    let next = candidates::prepare_goal_seeded(&mut f.repo, &request, Some(&seed)).unwrap();
    assert_eq!(next["plan"]["baselineHash"], original);
    assert_eq!(next["candidateHash"], seed.tree_hash);
    // Starting the replacement retains the original absolute deadline and model spend.
    let started = next["createdAtMs"].as_u64().unwrap() + 1;
    super::super::super::native_engine::bind_started_run(
        &mut f.repo,
        &mut job,
        &host,
        "run-revision-two",
        started,
    )
    .unwrap();
    let next = f.tx(|tx| c::get(tx, "run-revision-two")).unwrap();
    assert_eq!(next.attempts_used, job.model_calls);
    assert_eq!(next.started_at_ms, Some(job.started_at_ms));
    assert!(next.evidence.is_empty());
    assert!(
        f.tx(|tx| autonomous::for_run(tx, "run-one"))
            .unwrap()
            .is_some(),
        "historical evidence stays readable"
    );
}

#[test]
fn amendment_rolls_back_applied_source_before_replanning_and_old_evidence_cannot_finalize() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    let mut job = running_job(&mut f);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    super::super::super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut worker,
        now,
    )
    .unwrap();
    let run = f.get();
    let p = run.pending_delivery.as_ref().unwrap();
    let package =
        super::super::super::delivery::get_verified(&mut f.repo, "run-one", &p.package_hash)
            .unwrap();
    integration::apply(&mut f.repo, &run, &package, host.profile_hash()).unwrap();
    assert_eq!(
        std::fs::read(source(&f).join("main.txt")).unwrap(),
        b"native-fixture-round-1"
    );
    f.repo.execute(running_amend()).unwrap();
    assert_eq!(
        integration::apply(&mut f.repo, &run, &package, host.profile_hash()).unwrap_err(),
        a::PENDING
    );
    a::checkpoint(&mut f.repo, &mut job, Some(&host)).unwrap();
    assert_eq!(
        std::fs::read(source(&f).join("main.txt")).unwrap(),
        b"uncommitted input"
    );
    assert!(f.get().pending_delivery.is_none());
    assert_eq!(f.get().delivery_status, "superseded");
}

#[test]
fn revision_rollback_preserves_conflicting_user_edits_and_never_queues_success() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    let mut job = running_job(&mut f);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    super::super::super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut worker,
        now,
    )
    .unwrap();
    let run = f.get();
    let package = super::super::super::delivery::get_verified(
        &mut f.repo,
        "run-one",
        &run.pending_delivery.as_ref().unwrap().package_hash,
    )
    .unwrap();
    integration::apply(&mut f.repo, &run, &package, host.profile_hash()).unwrap();
    std::fs::write(source(&f).join("main.txt"), b"user work").unwrap();
    f.repo.execute(running_amend()).unwrap();
    assert_eq!(
        a::checkpoint(&mut f.repo, &mut job, Some(&host)).unwrap_err(),
        "team_integration_conflict"
    );
    assert_eq!(
        std::fs::read(source(&f).join("main.txt")).unwrap(),
        b"user work"
    );
    assert_eq!(job.goal.revision, 1);
    assert!(!f.get().delivered());
}

#[test]
fn stop_intent_cannot_be_overwritten_by_a_stale_worker_or_pending_revision() {
    let mut f = Fixture::new();
    let id = queued(&mut f);
    let mut job: ns::Job = serde_json::from_value(f.tx(|tx| ns::get(tx, &id)).unwrap()).unwrap();
    f.repo
        .execute(amend(&id, "supplement", 1, "add tests"))
        .unwrap();
    f.repo
        .execute(Request::ControlAutonomousGoal {
            operation_id: "stop".into(),
            session_id: "chat-one".into(),
            goal_id: id.clone(),
            control: RunControl::Stop,
        })
        .unwrap();
    assert_eq!(
        a::checkpoint(&mut f.repo, &mut job, None).unwrap_err(),
        "team_execution_stopped"
    );
    job.status = "running".into();
    assert_eq!(
        f.tx(|tx| ns::save(tx, &job)).unwrap_err(),
        "team_execution_stopped"
    );
    assert_eq!(
        f.repo.execute(amend(&id, "late", 2, "late")).unwrap_err(),
        "team_amendment_not_active"
    );
}
