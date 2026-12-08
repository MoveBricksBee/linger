use super::{
    controller as c, quality as q, repository::Repository, run_types::*, types::*, Result,
};
use rusqlite::{Transaction, TransactionBehavior};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
static NEXT: AtomicUsize = AtomicUsize::new(1);
#[path="autonomous_pipeline_tests.rs"]
mod autonomous_pipeline_tests;
const NOW: u64 = 1000;
#[test]
fn quality_stage_progress_is_display_only_and_preserves_user_stop() {
    use super::{
        native_quality::{publish_progress, QualityStage},
        native_service,
    };
    let mut f = Fixture::new();
    let _host = f.started();
    let before = f.get();
    let mut job = native_service::Job {
        question: None,
        goal: super::operator::Goal {
            goal_id: "progress-goal".into(),
            revision: 1,
            title: "Progress fixture".into(),
            requirement: "Keep quality gates".into(),
            project_id: "project-one".into(),
            team_id: before.plan.team_id.clone(),
            team_revision: before.plan.team_revision,
            max_attempts: 4,
            max_reworks: 1,
            max_duration_ms: 60000,
        },
        team: before.team_snapshot.clone(),
        status: "running".into(),
        phase: "development".into(),
        model_calls: 1,
        run_id: Some(before.run_id.clone()),
        message: "original".into(),
        started_at_ms: NOW,
    };
    f.tx(|tx| native_service::save(tx, &job)).unwrap();
    f.tx(|tx| publish_progress(tx, "run-one", QualityStage::CandidateChecks))
        .unwrap();
    let progress = f.tx(|tx| native_service::get(tx, "progress-goal")).unwrap();
    assert_eq!(progress["phase"], "candidate_checks");
    assert_eq!(progress["modelCalls"], 1);
    assert_eq!(
        serde_json::to_value(f.get()).unwrap(),
        serde_json::to_value(&before).unwrap()
    );
    f.tx(|tx| publish_progress(tx, "unknown-run", QualityStage::TaskChecks))
        .unwrap();
    let revision = f.get().revision;
    f.tx(|tx| c::control(tx, "run-one", revision, &RunControl::Pause))
        .unwrap();
    let paused_job = f.tx(|tx| native_service::get(tx, "progress-goal")).unwrap();
    f.tx(|tx| publish_progress(tx, "run-one", QualityStage::CandidateReview))
        .unwrap();
    assert_eq!(
        f.tx(|tx| native_service::get(tx, "progress-goal")).unwrap(),
        paused_job
    );
    job.status = "stopping".into();
    job.phase = "stopping".into();
    job.message = "User requested stop".into();
    f.tx(|tx| native_service::save(tx, &job)).unwrap();
    f.tx(|tx| publish_progress(tx, "run-one", QualityStage::CleanChecks))
        .unwrap();
    assert_eq!(
        f.tx(|tx| native_service::get(tx, "progress-goal")).unwrap(),
        serde_json::to_value(job).unwrap()
    );
}
#[test]
fn exhausted_attempts_become_visible_blocking_state_without_another_dispatch() {
    let mut f = Fixture::new();
    let mut p = plan();
    p.max_attempts = 1;
    f.prepared(&p);
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    let claimed = f.claim(&host);
    let a = claimed.tasks[0].attempts[0].clone();
    f.tx(|tx| c::begin_send(tx, &host, "run-one", &a.dispatch_id, NOW))
        .unwrap();
    f.tx(|tx| {
        c::receipt(
            tx,
            &host,
            "run-one",
            &a.dispatch_id,
            "not-sent",
            c::Receipt::NotSent,
            NOW,
        )
    })
    .unwrap();
    let mut native = FakeNative::new(&f);
    assert_eq!(
        super::scheduler::tick(&mut f.repo, &host, "run-one", &mut native, NOW).unwrap(),
        super::scheduler::Tick::Blocked
    );
    assert_eq!(f.get().status, RunStatus::Blocked);
    assert_eq!(
        f.get().blocked_reason.as_deref(),
        Some("attempt_budget_exhausted")
    );
    assert_eq!(native.sent, 0);
}
#[test]
fn positively_drained_uncertain_launch_can_repair_but_cannot_pass_or_rewrite_an_accepted_turn() {
    let mut f = Fixture::new();
    let host = f.started();
    let run = f.claim(&host);
    let a = run.tasks[0].attempts[0].clone();
    f.tx(|tx| c::begin_send(tx, &host, "run-one", &a.dispatch_id, NOW))
        .unwrap();
    f.tx(|tx| {
        c::receipt(
            tx,
            &host,
            "run-one",
            &a.dispatch_id,
            "uncertain",
            c::Receipt::Unknown,
            NOW,
        )
    })
    .unwrap();
    let failed = f
        .tx(|tx| {
            c::aborted_send(
                tx,
                &host,
                "run-one",
                &a.dispatch_id,
                &a.input_hash,
                &"c".repeat(64),
                "Owned processes positively drained after a lost start acknowledgement",
                NOW,
            )
        })
        .unwrap();
    assert_eq!(failed.status, RunStatus::Blocked);
    assert_eq!(failed.tasks[0].status, TaskStatus::Failed);
    assert!(failed.tasks[0].attempts[0].write_settled);
    assert_eq!(failed.delivery_status, "unverified");
    f.tx(|tx| c::retry_failed(tx, &host, "run-one", "implement", NOW))
        .unwrap();
    let next = f.claim(&host);
    assert_eq!(next.reworks_used, 1);
    assert_ne!(
        next.tasks[0].attempts.last().unwrap().input_hash,
        a.input_hash
    );
    let mut accepted = Fixture::new();
    let host = accepted.started();
    let (dispatch, input) = accepted.sent(&host);
    assert_eq!(
        accepted
            .tx(|tx| c::aborted_send(
                tx,
                &host,
                "run-one",
                &dispatch,
                &input,
                &"c".repeat(64),
                "must not rewrite accepted identity",
                NOW
            ))
            .unwrap_err(),
        "team_terminal_mismatch"
    );
}
#[test]
fn rejecting_an_actual_proposal_queues_bounded_repair_and_preserves_the_user_note() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now).unwrap();
    let run = f.get();
    let p = run.pending_delivery.unwrap();
    f.repo
        .execute(Request::RecordAcceptance {
            operation_id: "reject-proposal-loop".into(),
            run_id: "run-one".into(),
            expected_revision: run.revision,
            requirement_id: "AC-01".into(),
            candidate_hash: p.candidate_hash,
            package_hash: p.package_hash,
            accepted: false,
            note: "保留业务筛选条件后再交付".into(),
        })
        .unwrap();
    assert_eq!(
        super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
            .unwrap(),
        super::pipeline::Progress::RepairQueued
    );
    assert_eq!(f.get().tasks[0].status, TaskStatus::Failed);
    assert!(f.get().pending_delivery.is_none());
    super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now).unwrap();
    super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now).unwrap();
    super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now).unwrap();
    assert!(
        serde_json::to_string(&native.0.handoff.as_ref().unwrap().feedback)
            .unwrap()
            .contains("保留业务筛选条件")
    );
    assert_eq!(f.get().reworks_used, 1);
    assert_ne!(f.get().delivery_status, "accepted");
}
#[test]
fn needs_input_answers_are_authenticated_bound_and_carried_into_the_next_handoff() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, input) = f.sent(&host);
    let mut end = terminal(&input, c::NativeOutcome::NeedsInput, true);
    end.summary = Some("保留历史数据还是迁移？".into());
    let waiting = f
        .tx(|tx| c::terminal(tx, &host, "run-one", &dispatch, "question", end, NOW))
        .unwrap();
    let request = Request::AnswerRunTask {
        operation_id: "answer-one".into(),
        run_id: "run-one".into(),
        expected_control_revision: waiting.control_revision,
        task_id: "implement".into(),
        dispatch_id: dispatch.clone(),
        answer: "保留历史数据。".into(),
    };
    let answered = f.repo.execute(request.clone()).unwrap();
    assert_eq!(f.repo.execute(request).unwrap(), answered);
    assert_eq!(answered["taskAnswers"][0]["actor"], "desktop-user");
    assert_eq!(answered["tasks"][0]["status"], "pending");
    let next = f.claim(&host);
    assert_ne!(next.tasks[0].attempts.last().unwrap().input_hash, input);
    let mut native = LoopNative(FakeNative::new(&f));
    super::scheduler::tick(&mut f.repo, &host, "run-one", &mut native, NOW).unwrap();
    let h = native.0.handoff.unwrap();
    assert_eq!(h.answers[0].answer, "保留历史数据。");
    assert_eq!(h.feedback[0]["summary"], "保留历史数据还是迁移？");
    assert!(serde_json::from_value::<Request>(json!({"action":"answerRunTask","operationId":"forged","runId":"run-one","expectedControlRevision":1,"taskId":"implement","dispatchId":dispatch,"answer":"x","actor":"model"})).is_err());
}
#[test]
fn phone_answers_keep_actor_and_dispatch_without_granting_desktop_identity() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, input) = f.sent(&host);
    let mut end = terminal(&input, c::NativeOutcome::NeedsInput, true);
    end.summary = Some("保留历史数据还是迁移？".into());
    let waiting = f
        .tx(|tx| c::terminal(tx, &host, "run-one", &dispatch, "question", end, NOW))
        .unwrap();
    let request = Request::AnswerRunTaskFromPhone {
        operation_id: "answer-one".into(),
        run_id: "run-one".into(),
        expected_control_revision: waiting.control_revision,
        task_id: "implement".into(),
        dispatch_id: dispatch.clone(),
        answer: "保留历史数据。".into(),
    };
    let store_dir=std::env::temp_dir().join(format!("linger-team-inbox-{}",crate::store::gen_id("test")));
    let store=crate::store::Store::load(store_dir.clone());
    super::decisions::publish(&mut f.repo,&store).unwrap();
    let projected=super::decisions::merge_live(json!({}));
    assert_eq!(projected["chatgpt-team-run-one"]["decisions"][0]["dispatchId"],dispatch);
    assert!(store.knows_session("chatgpt-team-run-one"));
    let answered = f.repo.execute(request.clone()).unwrap();
    assert_eq!(f.repo.execute(request).unwrap(), answered);
    assert_eq!(answered["taskAnswers"][0]["actor"], "phone-user");
    assert_eq!(answered["tasks"][0]["status"], "pending");
    super::decisions::publish(&mut f.repo,&store).unwrap();
    assert!(super::decisions::merge_live(json!({})).get("chatgpt-team-run-one").is_none());
    drop(store);let _=std::fs::remove_dir_all(store_dir);
    let next = f.claim(&host);
    assert_ne!(next.tasks[0].attempts.last().unwrap().input_hash, input);
    let mut native = LoopNative(FakeNative::new(&f));
    super::scheduler::tick(&mut f.repo, &host, "run-one", &mut native, NOW).unwrap();
    let h = native.0.handoff.unwrap();
    assert_eq!(h.answers[0].answer, "保留历史数据。");
    assert_eq!(h.feedback[0]["summary"], "保留历史数据还是迁移？");
    assert!(serde_json::from_value::<Request>(json!({"action":"answerRunTask","operationId":"forged","runId":"run-one","expectedControlRevision":1,"taskId":"implement","dispatchId":dispatch,"answer":"x","actor":"model"})).is_err());
}
#[test]
fn answer_requires_a_real_settled_question_and_does_not_resume_a_paused_run() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, input) = f.sent(&host);
    let r = f.get();
    f.tx(|tx| c::control(tx, "run-one", r.revision, &RunControl::Pause))
        .unwrap();
    let mut end = terminal(&input, c::NativeOutcome::NeedsInput, false);
    end.summary = Some("问题".into());
    f.tx(|tx| {
        c::terminal(
            tx,
            &host,
            "run-one",
            &dispatch,
            "unsettled-question",
            end,
            NOW,
        )
    })
    .unwrap();
    let request = |revision| Request::AnswerRunTask {
        operation_id: "answer".into(),
        run_id: "run-one".into(),
        expected_control_revision: revision,
        task_id: "implement".into(),
        dispatch_id: dispatch.clone(),
        answer: "决定".into(),
    };
    let control = f.get().control_revision;
    assert_eq!(
        f.repo.execute(request(control)).unwrap_err(),
        "team_answer_not_ready"
    );
    let mut end = terminal(&input, c::NativeOutcome::NeedsInput, true);
    end.summary = Some("问题".into());
    f.tx(|tx| {
        c::terminal(
            tx,
            &host,
            "run-one",
            &dispatch,
            "settled-question",
            end,
            NOW,
        )
    })
    .unwrap();
    let answered = f.repo.execute(request(control)).unwrap();
    assert_eq!(answered["status"], "paused");
    assert_eq!(answered["pauseRequested"], true);
}
#[test]
fn replacement_reassigns_pinned_pending_work_but_preserves_old_authorship_and_team_version() {
    let mut f = Fixture::new();
    let mut p = plan();
    p.tasks[0].member_id = Some("writer".into());
    f.prepared(&p);
    let original = f.get();
    let mut new = original.members[0].member.clone();
    new.member_id = "successor".into();
    new.name = "接手开发".into();
    let replaced = f
        .repo
        .execute(Request::ReplaceRunMember {
            operation_id: "handover".into(),
            run_id: "run-one".into(),
            expected_control_revision: original.control_revision,
            previous_member_id: "writer".into(),
            member: new,
        })
        .unwrap();
    assert_eq!(replaced["teamSnapshot"]["members"][0]["memberId"], "writer");
    assert_eq!(replaced["assignmentOverrides"]["implement"], "successor");
    assert_eq!(
        f.repo
            .execute(Request::SetRunMemberAdmission {
                operation_id: "restore-retired".into(),
                run_id: "run-one".into(),
                expected_control_revision: replaced["controlRevision"].as_u64().unwrap(),
                member_id: "writer".into(),
                accepting_tasks: true
            })
            .unwrap_err(),
        "team_member_retired"
    );
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    assert_eq!(f.claim(&host).tasks[0].attempts[0].member_id, "successor");
}
#[test]
fn handover_refuses_live_ownership_or_missing_quality_and_scope() {
    let mut f = Fixture::new();
    let host = f.started();
    f.sent(&host);
    let r = f.get();
    let mut member = r.members[0].member.clone();
    member.member_id = "replacement".into();
    assert_eq!(
        f.repo
            .execute(Request::ReplaceRunMember {
                operation_id: "live-replace".into(),
                run_id: "run-one".into(),
                expected_control_revision: r.control_revision,
                previous_member_id: "writer".into(),
                member
            })
            .unwrap_err(),
        "team_handover_not_settled"
    );
    let mut f = Fixture::new();
    f.prepared(&plan());
    let r = f.get();
    let mut reviewer = r.members[2].member.clone();
    reviewer.member_id = "bad-replacement".into();
    assert_eq!(
        f.repo
            .execute(Request::ReplaceRunMember {
                operation_id: "bad-replace".into(),
                run_id: "run-one".into(),
                expected_control_revision: r.control_revision,
                previous_member_id: "writer".into(),
                member: reviewer
            })
            .unwrap_err(),
        "team_role_unavailable"
    );
}

struct LoopNative(FakeNative);
impl super::scheduler::NativeClient for LoopNative {
    fn dispatch(&mut self, h: &super::scheduler::Handoff) -> c::Receipt {
        match self.0.dispatch(h) {
            c::Receipt::Accepted { session, .. } => c::Receipt::Accepted {
                session,
                turn: format!("service-turn-{}", self.0.sent),
            },
            r => r,
        }
    }
    fn poll(&mut self, a: &Attempt) -> super::scheduler::Observation {
        self.0.poll(a)
    }
    fn cancel(&mut self, t: &c::CancelTicket) -> Result<()> {
        self.0.cancel(t)
    }
}
struct LoopQuality {
    integrated_calls:u32,
    fail_integrated:bool,
    fail_clean: bool,
    malformed_clean: bool,
    path: PathBuf,
    task_calls: u32,
    final_calls: u32,
    package_calls: u32,
    fail_task: bool,
    fail_final: bool,
    pause_on_task: bool,
}
impl LoopQuality {
    fn new(f: &Fixture) -> Self {
        Self {
            integrated_calls:0,
            fail_integrated:false,
            fail_clean: false,
            malformed_clean: false,
            path: f.path.clone(),
            task_calls: 0,
            final_calls: 0,
            package_calls: 0,
            fail_task: false,
            fail_final: false,
            pause_on_task: false,
        }
    }
    fn unlocked(&self) {
        let db = rusqlite::Connection::open(&self.path).unwrap();
        db.busy_timeout(std::time::Duration::ZERO).unwrap();
        db.execute_batch("BEGIN IMMEDIATE;ROLLBACK;")
            .expect("quality work must not hold a transaction");
    }
}
impl super::pipeline::QualityWorker for LoopQuality {
    fn integrated_project(&mut self,run:&TeamRun,package:&super::delivery::Package,path:&std::path::Path)->Result<super::pipeline::Poll<Vec<q::CheckEvidence>>> {
        self.unlocked();self.integrated_calls+=1;
        assert_eq!(super::workspace::scan(path)?.tree_hash,run.candidate_hash);
        let mut e=check(&run.plan);e.candidate_hash=run.candidate_hash.clone();e.scope=q::VerificationScope::Integrated{package_hash:package.package_hash.clone()};
        if self.fail_integrated{self.fail_integrated=false;e.exit_code=1;e.failed=1;}
        Ok(super::pipeline::Poll::Ready(vec![e]))
    }
    fn task(
        &mut self,
        run: &TeamRun,
        task: &RunTask,
        path: &std::path::Path,
    ) -> Result<super::pipeline::Poll<Vec<q::CheckEvidence>>> {
        self.unlocked();
        self.task_calls += 1;
        if self.pause_on_task {
            self.pause_on_task = false;
            let mut other = Repository::open(&self.path)?;
            let current = other.execute(Request::GetRun {
                run_id: run.run_id.clone(),
            })?;
            other.execute(Request::ControlRunIntent {
                operation_id: "pause-during-quality".into(),
                run_id: run.run_id.clone(),
                expected_control_revision: current["controlRevision"].as_u64().unwrap(),
                control: RunControl::Pause,
            })?;
        }
        assert_eq!(
            super::workspace::verify_published(path)?.tree_hash,
            run.candidate_hash
        );
        let mut e = task_check(run, &task.definition.id);
        if self.fail_task {
            self.fail_task = false;
            e.exit_code = 1;
            e.passed = 1;
            e.failed = 1;
        }
        Ok(super::pipeline::Poll::Ready(vec![e]))
    }
    fn final_candidate(
        &mut self,
        run: &TeamRun,
        _: &std::path::Path,
    ) -> Result<super::pipeline::Poll<super::pipeline::Assessment>> {
        self.unlocked();
        self.final_calls += 1;
        let mut e = check(&run.plan);
        e.candidate_hash = run.candidate_hash.clone();
        let mut r = review(&run.plan);
        r.candidate_hash = run.candidate_hash.clone();
        let repair = if self.fail_final {
            self.fail_final = false;
            r.passed = false;
            r.blocking_findings = 1;
            Some("implement".into())
        } else {
            None
        };
        Ok(super::pipeline::Poll::Ready(super::pipeline::Assessment {
            feedback: String::new(),
            checks: vec![e],
            review: Some(r),
            instructions: "Read source/main.txt. This is a synthetic native/quality fixture."
                .into(),
            repair_task_id: repair,
        }))
    }
    fn clean_package(
        &mut self,
        run: &TeamRun,
        package: &super::delivery::Package,
    ) -> Result<super::pipeline::Poll<q::DeliveryEvidence>> {
        self.unlocked();
        self.package_calls += 1;
        let mut d = delivery(&run.plan);
        d.candidate_hash = run.candidate_hash.clone();
        d.package_hash = package.package_hash.clone();
        d.clean_checks[0].candidate_hash = run.candidate_hash.clone();
        d.clean_checks[0].scope = q::VerificationScope::Delivery {
            package_hash: package.package_hash.clone(),
        };
        if self.fail_clean {
            self.fail_clean = false;
            d.clean_checks[0].exit_code = 1;
            d.clean_checks[0].passed = 1;
            d.clean_checks[0].failed = 1;
        }
        if self.malformed_clean {
            d.clean_checks[0].scope = q::VerificationScope::Candidate;
        }
        Ok(super::pipeline::Poll::Ready(d))
    }
}
fn goal_loop_with_budget(
    manual: bool,
    reworks: u32,
) -> (Fixture, c::HostToken, LoopNative, LoopQuality, u64, PathBuf) {
    let mut f = Fixture::new();
    let import = import_request(&f);
    let project = f.repo.execute(import).unwrap();
    let mut p = plan();
    p.max_reworks = reworks;
    p.baseline_hash = project["manifest"]["treeHash"].as_str().unwrap().into();
    p.tasks[0].owned_paths = vec![".".into()];
    if manual {
        p.quality_policy.manual_acceptance_ids = vec!["AC-01".into()];
    }
    let goal = super::operator::Goal {
        goal_id: "goal-loop".into(),
        revision: 0,
        title: "真实文件闭环".into(),
        requirement: p.original_requirement.clone(),
        project_id: "project-one".into(),
        team_id: p.team_id.clone(),
        team_revision: p.team_revision,
        max_attempts: p.max_attempts,
        max_reworks: p.max_reworks,
        max_duration_ms: p.max_duration_ms,
    };
    f.repo
        .execute(Request::SaveGoal {
            operation_id: "save-loop-goal".into(),
            goal,
        })
        .unwrap();
    let request = Request::PrepareGoalRun {
        operation_id: "prepare-goal-loop".into(),
        goal_id: "goal-loop".into(),
        expected_goal_revision: 1,
        plan: p,
    };
    let run = f.repo.execute(request.clone()).unwrap();
    assert_eq!(f.repo.execute(request).unwrap(), run);
    let now = run["createdAtMs"].as_u64().unwrap() + 1;
    let host = f
        .tx(|tx| c::acquire(tx, &c::fixture_strict_permit(), "host-loop", now))
        .unwrap();
    f.tx(|tx| c::start(tx, &host, "run-one", now)).unwrap();
    let run = f.get();
    let path = super::candidates::active_path(&mut f.repo, &run).unwrap();
    let native = LoopNative(FakeNative::new(&f));
    let quality = LoopQuality::new(&f);
    (f, host, native, quality, now, path)
}
fn goal_loop(manual: bool) -> (Fixture, c::HostToken, LoopNative, LoopQuality, u64, PathBuf) {
    goal_loop_with_budget(manual, 1)
}
#[test]
fn clean_package_failure_repairs_the_candidate_and_reruns_all_final_gates() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop_with_budget(false, 2);
    worker.fail_clean = true;
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    assert_eq!(
        super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
            .unwrap(),
        super::pipeline::Progress::RepairQueued
    );
    assert_eq!(f.get().tasks[0].status, TaskStatus::Failed);
    assert!(f.get().pending_delivery.is_none());
    super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now).unwrap();
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now).unwrap();
    super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now).unwrap();
    assert_eq!(f.get().delivery_status, "accepted");
    assert_eq!(worker.final_calls, 2);
    assert_eq!(worker.package_calls, 2);
    assert_eq!(f.get().reworks_used, 1);
}
#[test]
fn malformed_negative_package_evidence_is_rejected_instead_of_triggering_repair() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(false);
    worker.fail_clean = true;
    worker.malformed_clean = true;
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    assert_eq!(
        super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
            .unwrap_err(),
        "team_evidence_scope_mismatch"
    );
    assert_eq!(f.get().tasks[0].status, TaskStatus::Passed);
    assert!(f.get().pending_delivery.is_none());
    assert_eq!(f.get().reworks_used, 0);
}
#[test]
fn finalization_stop_intent_blocks_late_acceptance_before_any_memory_flag_is_set() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now).unwrap();
    let run = f.get();
    let p = run.pending_delivery.unwrap();
    let proof = f
        .tx(|tx| c::evidence(tx, "run-one", &p.evidence_id))
        .unwrap();
    let checks: Vec<q::CheckEvidence> = serde_json::from_value(proof["checks"].clone()).unwrap();
    let review: q::ReviewEvidence = serde_json::from_value(proof["review"].clone()).unwrap();
    let delivery: q::DeliveryEvidence = serde_json::from_value(proof["delivery"].clone()).unwrap();
    f.repo
        .execute(Request::RecordAcceptance {
            operation_id: "accept-before-stop".into(),
            run_id: "run-one".into(),
            expected_revision: run.revision,
            requirement_id: "AC-01".into(),
            candidate_hash: p.candidate_hash.clone(),
            package_hash: p.package_hash.clone(),
            accepted: true,
            note: "test driver decision".into(),
        })
        .unwrap();
    let verified =
        super::delivery::verified_host(&mut f.repo, &host, "run-one", &p.package_hash).unwrap();
    f.repo
        .execute(Request::StartGoal {
            operation_id: "bind-stop-job".into(),
            goal_id: "goal-loop".into(),
            expected_goal_revision: 1,
        })
        .unwrap();
    f.tx(|tx| {
        let mut job: super::native_service::Job =
            serde_json::from_value(super::native_service::get(tx, "goal-loop")?).unwrap();
        job.run_id = Some("run-one".into());
        job.status = "running".into();
        super::native_service::save(tx, &job)
    })
    .unwrap();
    f.repo
        .execute(Request::StopGoal {
            operation_id: "stop-finalization".into(),
            goal_id: "goal-loop".into(),
            expected_goal_revision: 1,
        })
        .unwrap();
    assert_eq!(
        f.tx(|tx| c::finalize(
            tx,
            &verified,
            "run-one",
            &p.candidate_hash,
            &checks,
            &review,
            &delivery,
            now
        ))
        .unwrap_err(),
        "team_run_not_settled"
    );
    let stopped = f.get();
    assert_eq!(
        stopped.blocked_reason.as_deref(),
        Some("finalization_stop_requested")
    );
    assert_eq!(
        f.tx(|tx| c::resume(tx, &host, "run-one", stopped.revision, now))
            .unwrap_err(),
        "team_invalid_run_control"
    );
    f.tx(|tx| c::cancel_finalization(tx, "run-one")).unwrap();
    assert_eq!(f.get().status, RunStatus::Cancelled);
    assert_ne!(f.get().delivery_status, "accepted");
}
fn simulate_round(
    f: &mut Fixture,
    host: &c::HostToken,
    native: &mut LoopNative,
    quality: &mut LoopQuality,
    now: u64,
    path: &std::path::Path,
) {
    super::pipeline::tick(&mut f.repo, host, "run-one", native, quality, now).unwrap();
    super::pipeline::tick(&mut f.repo, host, "run-one", native, quality, now).unwrap();
    assert!(native.0.handoff.as_ref().unwrap().candidate_path.is_some());
    std::fs::write(
        path.join("main.txt"),
        format!("native-fixture-round-{}", native.0.sent),
    )
    .unwrap();
    let hash = super::workspace::scan(path).unwrap().tree_hash;
    let run = f.get();
    let a = run.tasks[0].attempts.last().unwrap();
    let mut event =
        native
            .0
            .final_event(super::native_protocol::Source::AssistantFinal, true, true);
    if let super::scheduler::Observation::Final {
        event_id,
        candidate_hash,
        turn,
        ..
    } = &mut event
    {
        *event_id = format!("final-{}", a.dispatch_id);
        *candidate_hash = hash;
        *turn = a.native_turn_id.clone().unwrap();
    }
    native.0.events.push_back(event);
    super::pipeline::tick(&mut f.repo, host, "run-one", native, quality, now).unwrap();
    super::pipeline::tick(&mut f.repo, host, "run-one", native, quality, now).unwrap();
}
#[test]
fn cohesive_pipeline_uses_actual_files_and_waits_for_real_user_record_before_finalization() {
    let (mut f, host, mut native, mut quality, now, path) = goal_loop(true);
    simulate_round(&mut f, &host, &mut native, &mut quality, now, &path);
    assert_eq!(f.get().status, RunStatus::Completed);
    assert_eq!(
        super::pipeline::tick(
            &mut f.repo,
            &host,
            "run-one",
            &mut native,
            &mut quality,
            now
        )
        .unwrap(),
        super::pipeline::Progress::WaitingForUser
    );
    let run = f.get();
    let proposal = run.pending_delivery.unwrap();
    assert_eq!(quality.final_calls, 1);
    assert_eq!(quality.package_calls, 1);
    assert_eq!(
        super::pipeline::tick(
            &mut f.repo,
            &host,
            "run-one",
            &mut native,
            &mut quality,
            now
        )
        .unwrap(),
        super::pipeline::Progress::WaitingForUser
    );
    f.repo
        .execute(Request::RecordAcceptance {
            operation_id: "accept-loop".into(),
            run_id: "run-one".into(),
            expected_revision: run.revision,
            requirement_id: "AC-01".into(),
            candidate_hash: proposal.candidate_hash,
            package_hash: proposal.package_hash.clone(),
            accepted: true,
            note: "人工核对".into(),
        })
        .unwrap();
    assert_eq!(
        super::pipeline::tick(
            &mut f.repo,
            &host,
            "run-one",
            &mut native,
            &mut quality,
            now
        )
        .unwrap(),
        super::pipeline::Progress::Delivered
    );
    assert_eq!((quality.final_calls, quality.package_calls), (1, 1));
    let defect = f
        .repo
        .execute(Request::ReportRunDefect {
            operation_id: "defect-loop".into(),
            run_id: "run-one".into(),
            package_hash: proposal.package_hash,
            summary: "交付后的缺陷".into(),
            reproduction: "已知复现".into(),
            expected: "预期".into(),
            actual: "实际".into(),
        })
        .unwrap();
    assert_eq!(defect["status"], "reported");
    let followup_request = Request::CreateDefectGoal {
        operation_id: "followup-loop".into(),
        defect_id: defect["defectId"].as_str().unwrap().into(),
    };
    let followup = f.repo.execute(followup_request.clone()).unwrap();
    assert_eq!(f.repo.execute(followup_request).unwrap(), followup);
    let repeated = f
        .repo
        .execute(Request::CreateDefectGoal {
            operation_id: "same-defect-again".into(),
            defect_id: defect["defectId"].as_str().unwrap().into(),
        })
        .unwrap();
    assert_eq!(repeated, followup);
    assert!(followup["requirement"]
        .as_str()
        .unwrap()
        .contains("交付后的缺陷"));
    let project = f
        .repo
        .execute(Request::GetProject {
            project_id: followup["projectId"].as_str().unwrap().into(),
        })
        .unwrap();
    assert_eq!(
        std::fs::read(
            std::path::Path::new(project["baselinePath"].as_str().unwrap()).join("main.txt")
        )
        .unwrap(),
        b"native-fixture-round-1"
    );

    let run = f.get();
    f.repo
        .execute(Request::ArchiveRun {
            operation_id: "archive-loop".into(),
            run_id: "run-one".into(),
            expected_control_revision: run.control_revision,
        })
        .unwrap();
    assert_eq!(
        f.repo.execute(Request::ListRuns {}).unwrap()["runs"],
        json!([])
    );
    assert_eq!(f.get().delivery_status, "accepted");
    assert_eq!(
        f.repo.execute(Request::ListArchivedRuns {}).unwrap()["runs"][0]["runId"],
        "run-one"
    );
    let archived = f.get();
    f.repo
        .execute(Request::RestoreRun {
            operation_id: "restore-loop".into(),
            run_id: "run-one".into(),
            expected_control_revision: archived.control_revision,
        })
        .unwrap();
    assert_eq!(
        f.repo.execute(Request::ListRuns {}).unwrap()["runs"][0]["archived"],
        false
    );

    assert_eq!(
        std::fs::read(f.path.parent().unwrap().join("input-project/main.txt")).unwrap(),
        b"uncommitted input"
    );
}
#[test]
fn cohesive_pipeline_automatically_repairs_failed_task_and_rechecks_final_findings() {
    let (mut f, host, mut native, mut quality, now, path) = goal_loop(false);
    quality.fail_task = true;
    simulate_round(&mut f, &host, &mut native, &mut quality, now, &path);
    assert_eq!(f.get().status, RunStatus::Blocked);
    assert_eq!(
        super::pipeline::tick(
            &mut f.repo,
            &host,
            "run-one",
            &mut native,
            &mut quality,
            now
        )
        .unwrap(),
        super::pipeline::Progress::RepairQueued
    );
    simulate_round(&mut f, &host, &mut native, &mut quality, now, &path);
    assert_eq!(f.get().reworks_used, 1);
    quality.fail_final = true;
    super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now,
    )
    .unwrap();
    assert_eq!(f.get().status, RunStatus::Blocked);
    assert_eq!(
        super::pipeline::tick(
            &mut f.repo,
            &host,
            "run-one",
            &mut native,
            &mut quality,
            now
        )
        .unwrap(),
        super::pipeline::Progress::RepairExhausted
    );
    assert_eq!(f.get().delivery_status, "unverified");
    assert_eq!(native.0.sent, 2);
}
#[test]
fn lineage_rejects_goal_changes_and_seal_rejects_real_out_of_scope_files() {
    let (mut f, host, mut native, mut quality, now, path) = goal_loop(false);
    // A real out-of-scope write cannot be hidden by a model-supplied candidate hash.
    let mut run = f.get();
    run.tasks[0].definition.owned_paths = vec!["src".into()];
    run.plan.tasks[0].owned_paths = vec!["src".into()];
    // Isolated fixture update rebinds lineage before any dispatch; no production mutation endpoint exists.
    f.tx(|tx| {
        c::save(tx, &mut run, "fixture-scope", json!({}))?;
        let mut o = super::candidates::origin(tx, "run-one")?;
        o.plan_hash = q::fingerprint(&run.plan)?;
        tx.execute(
            "UPDATE dev_team_run_origins SET body=?1 WHERE run_id='run-one'",
            [serde_json::to_string(&o).unwrap()],
        )
        .unwrap();
        Ok(())
    })
    .unwrap();
    super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now,
    )
    .unwrap();
    super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now,
    )
    .unwrap();
    std::fs::write(path.join("main.txt"), "forbidden change").unwrap();
    let mut event =
        native
            .0
            .final_event(super::native_protocol::Source::AssistantFinal, true, true);
    if let super::scheduler::Observation::Final {
        candidate_hash,
        turn,
        ..
    } = &mut event
    {
        *candidate_hash = super::workspace::scan(&path).unwrap().tree_hash;
        *turn = "service-turn-1".into();
    }
    native.0.events.push_back(event);
    super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now,
    )
    .unwrap();
    assert_eq!(
        super::pipeline::tick(
            &mut f.repo,
            &host,
            "run-one",
            &mut native,
            &mut quality,
            now
        )
        .unwrap_err(),
        "team_candidate_scope_exceeded"
    );
    assert_eq!(quality.task_calls, 0);
}
#[test]
fn physical_delivery_is_content_bound_verified_and_never_runs_or_changes_source() {
    let mut f = Fixture::new();
    let source = f.path.parent().unwrap().join("real-source");
    std::fs::create_dir_all(source.join("empty")).unwrap();
    std::fs::write(source.join("app.cjs"), "exports.fixture = true;\n").unwrap();
    let (candidate, baseline) =
        super::workspace::publish_copy(&source, &f.repo.data_root.join("candidates"), "run-one")
            .unwrap();
    let mut p = plan();
    p.baseline_hash = baseline.tree_hash.clone();
    f.prepared(&p);
    let host = f
        .tx(|tx| c::acquire(tx, &c::fixture_strict_permit(), "host-one", NOW))
        .unwrap();
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    let (dispatch, input) = f.sent(&host);
    let mut end = terminal(&input, c::NativeOutcome::Completed, true);
    end.candidate_hash = Some(baseline.tree_hash.clone());
    let run = f
        .tx(|tx| c::terminal(tx, &host, "run-one", &dispatch, "physical-final", end, NOW))
        .unwrap();
    let e = task_check(&run, "implement");
    f.tx(|tx| c::pass_task(tx, &host, "run-one", "implement", &[e], NOW))
        .unwrap();
    let package = super::delivery::publish(
        &mut f.repo,
        "run-one",
        &candidate,
        "Read source/app.cjs; this fixture must never execute it.",
    )
    .unwrap();
    assert_eq!(
        super::delivery::publish(&mut f.repo, "run-one", &candidate, &package.instructions)
            .unwrap()
            .package_hash,
        package.package_hash
    );
    assert_eq!(
        std::fs::read(source.join("app.cjs")).unwrap(),
        b"exports.fixture = true;\n"
    );
    assert!(std::path::Path::new(&package.path)
        .join("source/empty")
        .is_dir());
    let mut e = check(&p);
    e.candidate_hash = baseline.tree_hash.clone();
    let mut r = review(&p);
    r.candidate_hash = baseline.tree_hash.clone();
    let mut d = delivery(&p);
    d.candidate_hash = baseline.tree_hash.clone();
    d.package_hash = package.package_hash.clone();
    d.clean_checks[0].candidate_hash = baseline.tree_hash.clone();
    d.clean_checks[0].scope = q::VerificationScope::Delivery {
        package_hash: package.package_hash.clone(),
    };
    assert_eq!(
        f.tx(|tx| c::propose_delivery(
            tx,
            &host,
            "run-one",
            &baseline.tree_hash,
            &[e.clone()],
            &r,
            &d,
            NOW
        ))
        .unwrap_err(),
        "team_delivery_verification_required"
    );
    let verified =
        super::delivery::verified_host(&mut f.repo, &host, "run-one", &package.package_hash)
            .unwrap();
    f.tx(|tx| {
        c::propose_delivery(
            tx,
            &verified,
            "run-one",
            &baseline.tree_hash,
            &[e.clone()],
            &r,
            &d,
            NOW,
        )
    })
    .unwrap();
    let file = std::path::Path::new(&package.path).join("source/app.cjs");
    std::fs::write(&file, "tampered").unwrap();
    assert!(
        super::delivery::verified_host(&mut f.repo, &host, "run-one", &package.package_hash)
            .is_err()
    );
    assert_eq!(f.get().delivery_status, "needsUserValidation");
    std::fs::write(&file, b"exports.fixture = true;\n").unwrap();
    let verified =
        super::delivery::verified_host(&mut f.repo, &host, "run-one", &package.package_hash)
            .unwrap();
    assert_eq!(
        f.tx(|tx| c::finalize(
            tx,
            &verified,
            "run-one",
            &baseline.tree_hash,
            &[e],
            &r,
            &d,
            NOW
        ))
        .unwrap()
        .delivery_status,
        "accepted"
    );
    std::fs::write(
        std::path::Path::new(&package.path).join(".env"),
        "UNEXPECTED=fixture",
    )
    .unwrap();
    assert!(
        super::delivery::get_verified(&mut f.repo, "run-one", &package.package_hash).is_err(),
        "Excluded additions must not silently evade published-package verification"
    );
}
#[test]
fn native_start_binds_job_atomically_and_recovers_prepared_run_after_save_failure() {
    let mut f = Fixture::new();
    let prepared = f.prepared(&plan());
    let host = f.host("host-one", NOW);
    let team = serde_json::from_value(
        f.repo
            .execute(Request::GetTeam {
                team_id: "fixture-team".into(),
                revision: 1,
            })
            .unwrap(),
    )
    .unwrap();
    let mut job = super::native_service::Job {
        question: None,
        goal: super::operator::Goal {
            goal_id: "goal-atomic-start".into(),
            revision: 1,
            title: "atomic native start".into(),
            requirement: prepared.plan.original_requirement.clone(),
            project_id: "project-one".into(),
            team_id: prepared.plan.team_id.clone(),
            team_revision: prepared.plan.team_revision,
            max_attempts: prepared.plan.max_attempts,
            max_reworks: prepared.plan.max_reworks,
            max_duration_ms: prepared.plan.max_duration_ms,
        },
        team,
        status: "running".into(),
        phase: "preflight_passed".into(),
        model_calls: 2,
        run_id: None,
        message: String::new(),
        started_at_ms: NOW - 100,
    };
    f.tx(|tx| super::native_service::save(tx, &job)).unwrap();
    f.repo
        .connection
        .execute_batch(
            "CREATE TRIGGER reject_native_binding BEFORE UPDATE ON dev_team_goal_execution
             BEGIN SELECT RAISE(ABORT, 'injected native binding failure'); END;",
        )
        .unwrap();
    assert!(
        super::native_engine::bind_started_run(&mut f.repo, &mut job, &host, "run-one", NOW,)
            .is_err()
    );
    assert!(job.run_id.is_none());
    assert_eq!(
        serde_json::to_value(f.get()).unwrap(),
        serde_json::to_value(&prepared).unwrap()
    );
    let stored = f
        .tx(|tx| super::native_service::get(tx, &job.goal.goal_id))
        .unwrap();
    assert!(stored["runId"].is_null());
    f.repo
        .connection
        .execute_batch("DROP TRIGGER reject_native_binding")
        .unwrap();
    // Retrying the same prepared run commits its start and the job association together.
    super::native_engine::bind_started_run(&mut f.repo, &mut job, &host, "run-one", NOW).unwrap();
    assert_eq!(job.run_id.as_deref(), Some("run-one"));
    let run = f.get();
    assert_eq!(run.status, RunStatus::Running);
    assert_eq!(run.attempts_used, job.model_calls);
    assert_eq!(run.started_at_ms, Some(job.started_at_ms));
    assert_eq!(
        f.tx(|tx| super::native_service::get(tx, &job.goal.goal_id))
            .unwrap()["runId"],
        "run-one"
    );
}
#[test]
fn review_reservation_rechecks_admission_without_charging_a_stale_selection() {
    let mut f = Fixture::new();
    let host = f.started();
    let run = completed(&mut f, &host);
    let selected = super::native_quality::review_member(&run, None)
        .unwrap()
        .member
        .member_id
        .clone();
    f.tx(|tx| c::set_admission(tx, "run-one", run.control_revision, &selected, false))
        .unwrap();
    let paused = f.get();
    assert!(super::native_quality::review_member(&paused, None).is_err());
    assert_eq!(
        f.tx(|tx| c::reserve_review(tx, "run-one", &selected, NOW))
            .unwrap_err(),
        "team_invalid_reviewer"
    );
    let unchanged = f.get();
    assert_eq!(unchanged.attempts_used, paused.attempts_used);
    assert_eq!(unchanged.revision, paused.revision);
    f.tx(|tx| c::set_admission(tx, "run-one", paused.control_revision, &selected, true))
        .unwrap();
    f.tx(|tx| c::reserve_review(tx, "run-one", &selected, NOW))
        .unwrap();
    assert_eq!(f.get().attempts_used, paused.attempts_used + 1);
}
#[test]
fn review_selection_honors_admission_override_and_pins_an_active_owner() {
    let mut f = Fixture::new();
    let host = f.started();
    let mut run = completed(&mut f, &host);
    let reviewer = run
        .members
        .iter_mut()
        .find(|member| member.member.member_id == "reviewer")
        .unwrap();
    reviewer.member.accepting_tasks = false;
    run.member_admission.insert("reviewer".into(), true);
    assert_eq!(
        super::native_quality::review_member(&run, None)
            .unwrap()
            .member
            .member_id,
        "reviewer"
    );
    f.tx(|tx| c::save(tx, &mut run, "fixture_admission_override", json!({})))
        .unwrap();
    f.tx(|tx| c::reserve_review(tx, "run-one", "reviewer", NOW))
        .unwrap();
    run.member_admission.insert("reviewer".into(), false);
    let mut alternate = run
        .members
        .iter()
        .find(|member| member.member.member_id == "reviewer")
        .unwrap()
        .clone();
    alternate.member.member_id = "alternate-reviewer".into();
    alternate.member.accepting_tasks = true;
    run.members.insert(0, alternate);
    assert_eq!(
        super::native_quality::review_member(&run, None)
            .unwrap()
            .member
            .member_id,
        "alternate-reviewer"
    );
    assert_eq!(
        super::native_quality::review_member(&run, Some("reviewer"))
            .unwrap()
            .member
            .member_id,
        "reviewer"
    );
}
#[test]
fn review_reservation_rejects_nonreviewer_retired_and_nonindependent_members() {
    let mut f = Fixture::new();
    let host = f.started();
    let mut run = completed(&mut f, &host);
    run.members
        .iter_mut()
        .find(|member| member.member.member_id == "writer")
        .unwrap()
        .member
        .capabilities
        .push(Capability::Review);
    run.retired_members.push("reviewer".into());
    f.tx(|tx| c::save(tx, &mut run, "fixture_reviewer_ineligible", json!({})))
        .unwrap();
    for member_id in ["tester", "reviewer", "writer", "missing"] {
        assert_eq!(
            f.tx(|tx| c::reserve_review(tx, "run-one", member_id, NOW))
                .unwrap_err(),
            "team_invalid_reviewer"
        );
    }
    let unchanged = f.get();
    assert_eq!(unchanged.attempts_used, run.attempts_used);
    assert_eq!(unchanged.revision, run.revision);
}
#[test]
fn member_admission_keeps_current_attempt_and_frozen_definition_but_blocks_next_claim() {
    let mut f = Fixture::new();
    let mut p = plan();
    let mut next = p.tasks[0].clone();
    next.id = "next".into();
    next.depends_on = vec!["implement".into()];
    p.tasks.push(next);
    f.prepared(&p);
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    let (dispatch, input) = f.sent(&host);
    let control = f.get().control_revision;
    let paused = f
        .repo
        .execute(Request::SetRunMemberAdmission {
            operation_id: "pause-member".into(),
            run_id: "run-one".into(),
            expected_control_revision: control,
            member_id: "writer".into(),
            accepting_tasks: false,
        })
        .unwrap();
    assert_eq!(paused["memberAdmission"]["writer"], false);
    assert_eq!(paused["members"][0]["member"]["acceptingTasks"], true);
    let run = f
        .tx(|tx| {
            c::terminal(
                tx,
                &host,
                "run-one",
                &dispatch,
                "current-completed",
                terminal(&input, c::NativeOutcome::Completed, true),
                NOW,
            )
        })
        .unwrap();
    let e = task_check(&run, "implement");
    f.tx(|tx| c::pass_task(tx, &host, "run-one", "implement", &[e], NOW))
        .unwrap();
    assert_eq!(
        f.tx(|tx| c::claim(tx, &host, "run-one", NOW)).unwrap_err(),
        "team_role_unavailable"
    );
    let control = f.get().control_revision;
    f.repo
        .execute(Request::SetRunMemberAdmission {
            operation_id: "resume-member".into(),
            run_id: "run-one".into(),
            expected_control_revision: control,
            member_id: "writer".into(),
            accepting_tasks: true,
        })
        .unwrap();
    let next = f.claim(&host);
    assert_eq!(next.attempts_used, 2);
    assert_eq!(next.tasks[1].attempts[0].member_id, "writer");
}
#[test]
fn start_rechecks_admission_and_completed_review_is_not_revoked_by_pausing_member() {
    let mut f = Fixture::new();
    f.prepared(&plan());
    let control = f.get().control_revision;
    f.repo
        .execute(Request::SetRunMemberAdmission {
            operation_id: "pause-review".into(),
            run_id: "run-one".into(),
            expected_control_revision: control,
            member_id: "reviewer".into(),
            accepting_tasks: false,
        })
        .unwrap();
    let host = f.host("host-one", NOW);
    assert_eq!(
        f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap_err(),
        "team_quality_role_missing"
    );
    let mut f = Fixture::new();
    let host = f.started();
    let mut run = completed(&mut f, &host);
    run.members
        .iter_mut()
        .find(|m| m.member.member_id == "reviewer")
        .unwrap()
        .member
        .accepting_tasks = false;
    q::accept_delivery(
        &run,
        &"c".repeat(64),
        &"a".repeat(64),
        &[check(&plan())],
        &review(&plan()),
        &delivery(&plan()),
    )
    .unwrap();
}
#[test]
fn owned_service_loop_renews_owner_dispatches_once_and_leaves_live_work_for_reconciliation() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut f = Fixture::new();
    let _old = f.started();
    let mut client = FakeNative::new(&f);
    let stop = AtomicBool::new(false);
    let mut ticks = 0;
    super::scheduler::serve(
        &mut f.repo,
        &c::fixture_permit(),
        "service-owner",
        &mut client,
        &stop,
        || {
            ticks += 1;
            if ticks > 4 {
                stop.store(true, Ordering::Release);
            }
            40_000 + ticks
        },
    )
    .unwrap();
    assert_eq!(client.sent, 1);
    let run = f.get();
    assert_eq!(run.status, RunStatus::Running);
    assert!(!run.tasks[0].attempts[0].write_settled);
}
#[test]
fn user_control_intent_survives_native_progress_but_not_newer_user_control() {
    let mut f = Fixture::new();
    let host = f.started();
    let control_revision = f.get().control_revision;
    f.claim(&host);
    let run = f
        .repo
        .execute(Request::ControlRunIntent {
            operation_id: "intent-pause".into(),
            run_id: "run-one".into(),
            expected_control_revision: control_revision,
            control: RunControl::Pause,
        })
        .unwrap();
    assert_eq!(run["status"], "paused");
    assert_eq!(
        f.repo
            .execute(Request::ControlRunIntent {
                operation_id: "stale-intent-stop".into(),
                run_id: "run-one".into(),
                expected_control_revision: control_revision,
                control: RunControl::Stop
            })
            .unwrap_err(),
        "team_control_conflict"
    );
    let stop = f
        .repo
        .execute(Request::ControlRunIntent {
            operation_id: "intent-stop".into(),
            run_id: "run-one".into(),
            expected_control_revision: run["controlRevision"].as_u64().unwrap(),
            control: RunControl::Stop,
        })
        .unwrap();
    assert_eq!(stop["status"], "cancelled");
}
#[test]
fn goal_drafts_pin_real_project_and_team_and_use_revision_and_operation_checks() {
    let mut f = Fixture::new();
    let import = import_request(&f);
    f.repo.execute(import).unwrap();
    let goal = super::operator::Goal {
        goal_id: "goal-one".into(),
        revision: 0,
        title: "真实需求".into(),
        requirement: "原始需求不可丢失".into(),
        project_id: "project-one".into(),
        team_id: "fixture-team".into(),
        team_revision: 1,
        max_attempts: 24,
        max_reworks: 2,
        max_duration_ms: 7200000,
    };
    let request = Request::SaveGoal {
        operation_id: "save-goal".into(),
        goal: goal.clone(),
    };
    let saved = f.repo.execute(request.clone()).unwrap();
    assert_eq!(f.repo.execute(request).unwrap(), saved);
    assert_eq!(saved["revision"], 1);
    assert_eq!(
        f.repo
            .execute(Request::SaveGoal {
                operation_id: "stale-goal".into(),
                goal
            })
            .unwrap_err(),
        "team_revision_conflict"
    );
    assert_eq!(
        f.repo
            .execute(Request::GetGoal {
                goal_id: "goal-one".into()
            })
            .unwrap(),
        saved
    );
    assert_eq!(
        f.repo.execute(Request::ListGoals {}).unwrap()["goals"][0]["status"],
        "draft"
    );
    assert_eq!(
        f.repo.execute(Request::ListRuns {}).unwrap(),
        json!({"runs":[]})
    );
}
#[test]
fn manual_acceptance_requires_registered_proposal_and_user_control_not_model_claims() {
    let mut f = Fixture::new();
    let mut p = plan();
    p.quality_policy.manual_acceptance_ids.push("AC-01".into());
    f.prepared(&p);
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    let completed = completed(&mut f, &host);
    // Physical package fixture; native/quality evidence below remains explicitly synthetic.
    let package_source = f.path.parent().unwrap().join("manual-package");
    std::fs::create_dir(&package_source).unwrap();
    std::fs::write(package_source.join("fixture.txt"), "UI acceptance fixture").unwrap();
    let (package_path, manifest) = super::workspace::publish_copy(
        &package_source,
        &f.repo.data_root.join("deliveries"),
        "manual-fixture",
    )
    .unwrap();
    let package = super::delivery::Package {
        run_id: "run-one".into(),
        candidate_hash: completed.candidate_hash.clone(),
        plan_hash: q::fingerprint(&p).unwrap(),
        package_hash: manifest.tree_hash,
        path: package_path.to_string_lossy().into_owned(),
        instructions: "fixture".into(),
    };
    f.repo
        .connection
        .execute(
            "INSERT INTO dev_team_deliveries(run_id,package_hash,body) VALUES(?1,?2,?3)",
            rusqlite::params![
                package.run_id,
                package.package_hash,
                serde_json::to_string(&package).unwrap()
            ],
        )
        .unwrap();
    let mut delivery = delivery(&p);
    delivery.package_hash = package.package_hash.clone();
    delivery.clean_checks[0].scope = q::VerificationScope::Delivery {
        package_hash: package.package_hash.clone(),
    };
    let acceptance = |revision, accepted| Request::RecordAcceptance {
        operation_id: if accepted { "accept" } else { "reject" }.into(),
        run_id: "run-one".into(),
        expected_revision: revision,
        requirement_id: "AC-01".into(),
        candidate_hash: "c".repeat(64),
        package_hash: package.package_hash.clone(),
        accepted,
        note: "人工核对".into(),
    };
    assert_eq!(
        f.repo
            .execute(acceptance(completed.revision, true))
            .unwrap_err(),
        "team_acceptance_not_ready"
    );
    let mut forged = delivery.clone();
    forged.manual_accepted_ids = vec!["AC-01".into()];
    assert_eq!(
        f.tx(|tx| c::finalize(
            tx,
            &host,
            "run-one",
            &"c".repeat(64),
            &[check(&p)],
            &review(&p),
            &forged,
            NOW
        ))
        .unwrap_err(),
        "team_manual_acceptance_untrusted"
    );
    let proposal = f
        .tx(|tx| {
            c::propose_delivery(
                tx,
                &host,
                "run-one",
                &"c".repeat(64),
                &[check(&p)],
                &review(&p),
                &delivery,
                NOW,
            )
        })
        .unwrap();
    assert_eq!(proposal.delivery_status, "needsUserValidation");
    let rejected = f
        .repo
        .execute(acceptance(proposal.revision, false))
        .unwrap();
    assert_eq!(rejected["deliveryStatus"], "rejected");
    assert_eq!(
        f.tx(|tx| c::finalize(
            tx,
            &host,
            "run-one",
            &"c".repeat(64),
            &[check(&p)],
            &review(&p),
            &delivery,
            NOW
        ))
        .unwrap_err(),
        "team_manual_acceptance_required"
    );
    let accepted = f
        .repo
        .execute(acceptance(rejected["revision"].as_u64().unwrap(), true))
        .unwrap();
    assert_eq!(accepted["deliveryStatus"], "needsUserValidation");
    let run = f
        .tx(|tx| {
            c::finalize(
                tx,
                &host,
                "run-one",
                &"c".repeat(64),
                &[check(&p)],
                &review(&p),
                &delivery,
                NOW,
            )
        })
        .unwrap();
    assert_eq!(run.delivery_status, "accepted");
    let decisions = f
        .repo
        .execute(Request::RunDecisions {
            run_id: "run-one".into(),
        })
        .unwrap();
    assert_eq!(decisions["decisions"].as_array().unwrap().len(), 2);
    assert_eq!(decisions["decisions"][1]["record"]["actor"], "desktop-user");
    assert!(serde_json::from_value::<Request>(json!({"action":"recordAcceptance","operationId":"forged","runId":"run-one","expectedRevision":1,"requirementId":"AC-01","candidateHash":"c".repeat(64),"packageHash":"f".repeat(64),"accepted":true,"note":"","actor":"model"})).is_err());
}
struct Fixture {
    path: PathBuf,
    repo: Repository,
}
impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "linger-team-controller-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("teams.db");
        let mut repo = Repository::open(&path).unwrap();
        let members = [
            ("writer", "builtin-backend"),
            ("tester", "builtin-test"),
            ("reviewer", "builtin-review"),
        ]
        .into_iter()
        .map(|(member_id, role_id)| {
            let role = builtin_roles()
                .into_iter()
                .find(|r| r.role_id == role_id)
                .unwrap();
            Member {
                member_id: member_id.into(),
                name: member_id.into(),
                role_ref: RoleRef {
                    role_id: role_id.into(),
                    revision: 1,
                },
                client: "chatgpt".into(),
                model_preference: String::new(),
                capabilities: role.capabilities,
                owned_paths: vec![".".into()],
                accepting_tasks: true,
            }
        })
        .collect();
        repo.execute(Request::SaveTeam {
            operation_id: "team".into(),
            team: Team {
                team_id: "fixture-team".into(),
                revision: 0,
                name: "fixture".into(),
                brief: String::new(),
                members,
                archived: false,
            },
        })
        .unwrap();
        Self { path, repo }
    }
    fn tx<T>(&mut self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let tx = self
            .repo
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let result = f(&tx)?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(result)
    }
    fn prepared(&mut self, plan: &RunPlan) -> TeamRun {
        serde_json::from_value(self.tx(|tx| c::prepare(tx, plan, NOW)).unwrap()).unwrap()
    }
    fn host(&mut self, owner: &str, now: u64) -> c::HostToken {
        self.tx(|tx| c::acquire(tx, &c::fixture_permit(), owner, now))
            .unwrap()
    }
    fn started(&mut self) -> c::HostToken {
        self.prepared(&plan());
        let host = self.host("host-one", NOW);
        self.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
        host
    }
    fn get(&mut self) -> TeamRun {
        self.tx(|tx| c::get(tx, "run-one")).unwrap()
    }
    fn claim(&mut self, host: &c::HostToken) -> TeamRun {
        self.tx(|tx| c::claim(tx, host, "run-one", NOW)).unwrap()
    }
    fn sent(&mut self, host: &c::HostToken) -> (String, String) {
        let run = self.claim(host);
        let a = run.tasks.iter().find_map(|t| t.attempts.last()).unwrap();
        let dispatch = a.dispatch_id.clone();
        let input = a.input_hash.clone();
        self.tx(|tx| c::begin_send(tx, host, "run-one", &dispatch, NOW))
            .unwrap();
        self.tx(|tx| {
            c::receipt(
                tx,
                host,
                "run-one",
                &dispatch,
                "accepted",
                c::Receipt::Accepted {
                    session: "session-one".into(),
                    turn: "turn-one".into(),
                },
                NOW,
            )
        })
        .unwrap();
        (dispatch, input)
    }
}
fn plan() -> RunPlan {
    RunPlan {
        run_id: "run-one".into(),
        team_id: "fixture-team".into(),
        team_revision: 1,
        original_requirement: "实现并验证明确需求".into(),
        requirements: vec![Requirement {
            id: "AC-01".into(),
            text: "保留原有功能".into(),
        }],
        tasks: vec![PlannedTask {
            id: "implement".into(),
            task_kind: "implement".into(),
            instructions: String::new(),
            member_id: None,
            required_capabilities: vec![Capability::EditCandidate],
            owned_paths: vec!["src".into()],
            depends_on: vec![],
            requirement_ids: vec!["AC-01".into()],
            validation_check_ids: vec!["unit".into()],
        }],
        quality_policy: QualityPolicy {
            revision: 1,
            checks: vec![RequiredCheck {
                id: "unit".into(),
                requirement_ids: vec!["AC-01".into()],
                verifier_hash: "b".repeat(64),
                min_executed: 2,
            }],
            manual_acceptance_ids: vec![],
        },
        baseline_hash: "0".repeat(64),
        max_attempts: 5,
        max_reworks: 1,
        max_duration_ms: 600_000,
    }
}
fn terminal(input: &str, outcome: c::NativeOutcome, settled: bool) -> c::Terminal {
    c::Terminal {
        session: "session-one".into(),
        turn: "turn-one".into(),
        input_hash: input.into(),
        outcome,
        write_settled: settled,
        candidate_hash: Some("c".repeat(64)),
        summary: None,
    }
}
fn check(plan: &RunPlan) -> q::CheckEvidence {
    q::CheckEvidence {
        binding: q::binding(plan).unwrap(),
        scope: q::VerificationScope::Candidate,
        check_id: "unit".into(),
        candidate_hash: "c".repeat(64),
        policy_hash: q::fingerprint(&plan.quality_policy).unwrap(),
        verifier_hash: "b".repeat(64),
        environment_hash: "a".repeat(64),
        log_hash: "d".repeat(64),
        exit_code: 0,
        executed: 2,
        passed: 2,
        failed: 0,
        skipped: 0,
    }
}
fn review(plan: &RunPlan) -> q::ReviewEvidence {
    q::ReviewEvidence {
        binding: q::binding(plan).unwrap(),
        candidate_hash: "c".repeat(64),
        policy_hash: q::fingerprint(&plan.quality_policy).unwrap(),
        environment_hash: "a".repeat(64),
        member_id: "reviewer".into(),
        native_session_id: "review-session".into(),
        native_turn_id: "review-turn".into(),
        independent_readonly_context: true,
        blocking_findings: 0,
        passed: true,
        log_hash: "e".repeat(64),
    }
}
fn delivery(plan: &RunPlan) -> q::DeliveryEvidence {
    let mut clean = check(plan);
    clean.scope = q::VerificationScope::Delivery {
        package_hash: "f".repeat(64),
    };
    q::DeliveryEvidence {
        binding: q::binding(plan).unwrap(),
        candidate_hash: "c".repeat(64),
        package_hash: "f".repeat(64),
        clean_environment_hash: "a".repeat(64),
        clean_checks: vec![clean],
        manual_accepted_ids: vec![],
    }
}
fn task_check(run: &TeamRun, task_id: &str) -> q::CheckEvidence {
    let task = run
        .tasks
        .iter()
        .find(|t| t.definition.id == task_id)
        .unwrap();
    let a = task.attempts.last().unwrap();
    let mut e = check(&run.plan);
    e.candidate_hash = a.candidate_hash.clone().unwrap();
    e.scope = q::VerificationScope::Task {
        task_id: task_id.into(),
        dispatch_id: a.dispatch_id.clone(),
        input_manifest_hash: a.input_hash.clone(),
    };
    e
}
fn completed(f: &mut Fixture, host: &c::HostToken) -> TeamRun {
    let (dispatch, input) = f.sent(host);
    f.tx(|tx| {
        c::terminal(
            tx,
            host,
            "run-one",
            &dispatch,
            "terminal",
            terminal(&input, c::NativeOutcome::Completed, true),
            NOW,
        )
    })
    .unwrap();
    let e = task_check(&f.get(), "implement");
    f.tx(|tx| c::pass_task(tx, host, "run-one", "implement", &[e], NOW))
        .unwrap()
}

#[test]
fn plan_rejects_missing_requirements_cycles_unknown_checks_and_missing_roles() {
    let mut f = Fixture::new();
    let mut p = plan();
    p.requirements.push(Requirement {
        id: "AC-02".into(),
        text: "不能漏掉".into(),
    });
    assert_eq!(
        f.tx(|tx| c::prepare(tx, &p, NOW)).unwrap_err(),
        "team_uncovered_requirement"
    );
    let mut p = plan();
    p.tasks[0].depends_on.push("implement".into());
    assert_eq!(p.validate().unwrap_err(), "team_dependency_cycle");
    let mut p = plan();
    p.tasks[0].depends_on.push("unknown".into());
    assert_eq!(p.validate().unwrap_err(), "team_invalid_dependency");
    let mut p = plan();
    p.tasks[0].validation_check_ids.push("missing".into());
    assert_eq!(p.validate().unwrap_err(), "team_invalid_task_checks");
    let mut p = plan();
    p.tasks[0].member_id = Some("reviewer".into());
    assert_eq!(
        f.tx(|tx| c::prepare(tx, &p, NOW)).unwrap_err(),
        "team_role_unavailable"
    );
    let mut p = plan();
    p.tasks[0].owned_paths = vec!["../original".into()];
    assert!(p.validate().is_err());
    let mut team: Team = serde_json::from_value(
        f.repo
            .execute(Request::GetTeam {
                team_id: "fixture-team".into(),
                revision: 1,
            })
            .unwrap(),
    )
    .unwrap();
    team.members.retain(|m| m.member_id != "reviewer");
    f.repo
        .execute(Request::SaveTeam {
            operation_id: "remove-reviewer".into(),
            team,
        })
        .unwrap();
    let mut p = plan();
    p.team_revision = 2;
    assert_eq!(
        f.tx(|tx| c::prepare(tx, &p, NOW)).unwrap_err(),
        "team_quality_role_missing"
    );
    assert_eq!(
        f.repo.execute(Request::ListRuns {}).unwrap(),
        json!({"runs":[]})
    );
}

#[test]
fn public_prepare_is_idempotent_frozen_and_start_cannot_bypass_certification() {
    let mut f = Fixture::new();
    let request = Request::PrepareRun {
        operation_id: "prepare".into(),
        plan: plan(),
    };
    let first = f.repo.execute(request.clone()).unwrap();
    assert_eq!(f.repo.execute(request).unwrap(), first);
    let run: TeamRun = serde_json::from_value(first).unwrap();
    assert_eq!(run.status, RunStatus::Prepared);
    assert_eq!(run.delivery_status, "unverified");
    assert_eq!(run.members.len(), 3);
    let result = f.repo.execute(Request::ControlRun {
        operation_id: "start".into(),
        run_id: run.run_id.clone(),
        expected_revision: 1,
        control: RunControl::Start,
    });
    assert_eq!(result.unwrap_err(), "team_execution_unverified");
    assert_eq!(f.get().revision, 1);
    assert!(serde_json::from_value::<Request>(
        json!({"action":"nativeTerminal","runId":"run-one","passed":true})
    )
    .is_err());
    assert!(serde_json::from_value::<Request>(json!({"action":"controlRun","operationId":"forge","runId":"run-one","expectedRevision":1,"control":"start","executionEnabled":true})).is_err());
    let mut original: Team = serde_json::from_value(
        f.repo
            .execute(Request::GetTeam {
                team_id: "fixture-team".into(),
                revision: 1,
            })
            .unwrap(),
    )
    .unwrap();
    original.name = "后来改过的模板".into();
    f.repo
        .execute(Request::SaveTeam {
            operation_id: "edit-template".into(),
            team: original,
        })
        .unwrap();
    assert_ne!(f.get().team_snapshot.name, "后来改过的模板");
    assert_eq!(
        f.repo.execute(Request::ListRuns {}).unwrap()["runs"][0]["taskCount"],
        1
    );
}

#[test]
fn prepared_stop_has_revision_checks_and_survives_reopen() {
    let mut f = Fixture::new();
    f.prepared(&plan());
    assert_eq!(
        f.repo
            .execute(Request::ControlRun {
                operation_id: "old".into(),
                run_id: "run-one".into(),
                expected_revision: 0,
                control: RunControl::Stop
            })
            .unwrap_err(),
        "team_revision_conflict"
    );
    let stopped = f
        .repo
        .execute(Request::ControlRun {
            operation_id: "stop".into(),
            run_id: "run-one".into(),
            expected_revision: 1,
            control: RunControl::Stop,
        })
        .unwrap();
    assert_eq!(stopped["status"], "cancelled");
    let mut reopened = Repository::open(&f.path).unwrap();
    assert_eq!(
        reopened
            .execute(Request::GetRun {
                run_id: "run-one".into()
            })
            .unwrap()["status"],
        "cancelled"
    );
}

#[test]
fn claim_budget_attempt_outbox_and_event_roll_back_together() {
    let mut f = Fixture::new();
    let host = f.started();
    f.repo.connection.execute_batch("CREATE TRIGGER fail_claim BEFORE INSERT ON dev_team_run_events WHEN NEW.kind='claimed' BEGIN SELECT RAISE(ABORT,'injected disk failure'); END;").unwrap();
    assert!(f.tx(|tx| c::claim(tx, &host, "run-one", NOW)).is_err());
    let run = f.get();
    assert_eq!(run.attempts_used, 0);
    assert!(run.tasks[0].attempts.is_empty());
    assert_eq!(run.revision, 2);
    f.repo
        .connection
        .execute_batch("DROP TRIGGER fail_claim")
        .unwrap();
    let run = f.claim(&host);
    assert_eq!(run.attempts_used, 1);
    assert_eq!(run.tasks[0].attempts[0].send_status, SendStatus::Pending);
}

#[test]
fn two_hosts_compete_for_one_persisted_owner() {
    let f = Fixture::new();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let workers = (0..2)
        .map(|i| {
            let path = f.path.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let mut repo = Repository::open(&path).unwrap();
                barrier.wait();
                let tx = repo
                    .connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .unwrap();
                let result = c::acquire(&tx, &c::fixture_permit(), &format!("host-{i}"), NOW);
                if result.is_ok() {
                    tx.commit().unwrap();
                }
                result.is_ok()
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .filter(|won| *won)
            .count(),
        1
    );
}

#[test]
fn pause_before_send_blocks_dispatch_and_stop_releases_only_pending_intent() {
    let mut f = Fixture::new();
    let host = f.started();
    let run = f.claim(&host);
    let dispatch = run.tasks[0].attempts[0].dispatch_id.clone();
    f.tx(|tx| c::control(tx, "run-one", run.revision, &RunControl::Pause))
        .unwrap();
    assert_eq!(
        f.tx(|tx| c::begin_send(tx, &host, "run-one", &dispatch, NOW))
            .unwrap_err(),
        "team_run_not_running"
    );
    let run = f.get();
    let stopped: TeamRun = serde_json::from_value(
        f.tx(|tx| c::control(tx, "run-one", run.revision, &RunControl::Stop))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(stopped.status, RunStatus::Cancelled);
    assert_eq!(stopped.attempts_used, 1);
    assert_eq!(
        stopped.tasks[0].attempts[0].send_status,
        SendStatus::Cancelled
    );
}

#[test]
fn sending_unknown_and_host_takeover_never_auto_resend_or_release_writer() {
    let mut f = Fixture::new();
    let old = f.started();
    let run = f.claim(&old);
    let dispatch = run.tasks[0].attempts[0].dispatch_id.clone();
    f.tx(|tx| c::begin_send(tx, &old, "run-one", &dispatch, NOW))
        .unwrap();
    let new = f.host("host-two", 40_000);
    let run = f.tx(|tx| c::recover(tx, &new, "run-one", 40_000)).unwrap();
    assert_eq!(run.tasks[0].status, TaskStatus::Reconciling);
    assert_eq!(run.tasks[0].attempts[0].send_status, SendStatus::Unknown);
    assert_eq!(run.attempts_used, 1);
    assert_eq!(
        f.tx(|tx| c::claim(tx, &new, "run-one", 40_000))
            .unwrap_err(),
        "team_serial_resource_busy"
    );
    assert_eq!(
        f.tx(|tx| c::receipt(
            tx,
            &old,
            "run-one",
            &dispatch,
            "old-event",
            c::Receipt::NotSent,
            40_000
        ))
        .unwrap_err(),
        "team_stale_host"
    );
    f.tx(|tx| {
        c::receipt(
            tx,
            &new,
            "run-one",
            &dispatch,
            "known-not-sent",
            c::Receipt::NotSent,
            40_000,
        )
    })
    .unwrap();
    let run = f.tx(|tx| c::claim(tx, &new, "run-one", 40_000)).unwrap();
    assert_eq!(run.attempts_used, 2);
    assert_ne!(run.tasks[0].attempts[1].dispatch_id, dispatch);
}

#[test]
fn crash_before_send_claim_is_known_not_sent_but_attempt_budget_remains() {
    let mut f = Fixture::new();
    let old = f.started();
    f.claim(&old);
    let new = f.host("host-two", 40_000);
    let run = f.tx(|tx| c::recover(tx, &new, "run-one", 40_000)).unwrap();
    assert_eq!(run.tasks[0].status, TaskStatus::Pending);
    assert_eq!(run.tasks[0].attempts[0].send_status, SendStatus::NotSent);
    assert!(run.tasks[0].attempts[0].write_settled);
    assert_eq!(run.attempts_used, 1);
}

#[test]
fn duplicate_receipts_are_idempotent_but_conflicting_event_reuse_is_rejected() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, _) = f.sent(&host);
    let run = f.get();
    let duplicate = f
        .tx(|tx| {
            c::receipt(
                tx,
                &host,
                "run-one",
                &dispatch,
                "accepted",
                c::Receipt::Accepted {
                    session: "session-one".into(),
                    turn: "turn-one".into(),
                },
                NOW,
            )
        })
        .unwrap();
    assert_eq!(duplicate.revision, run.revision);
    assert_eq!(
        f.tx(|tx| c::receipt(
            tx,
            &host,
            "run-one",
            &dispatch,
            "accepted",
            c::Receipt::Unknown,
            NOW
        ))
        .unwrap_err(),
        "team_event_reused"
    );
    assert_eq!(f.get().revision, run.revision);
}

#[test]
fn stop_merges_late_acceptance_and_waits_for_terminal_write_barrier() {
    let mut f = Fixture::new();
    let host = f.started();
    let run = f.claim(&host);
    let a = &run.tasks[0].attempts[0];
    let dispatch = a.dispatch_id.clone();
    let input = a.input_hash.clone();
    let run = f
        .tx(|tx| c::begin_send(tx, &host, "run-one", &dispatch, NOW))
        .unwrap();
    f.tx(|tx| c::control(tx, "run-one", run.revision, &RunControl::Stop))
        .unwrap();
    let run = f
        .tx(|tx| {
            c::receipt(
                tx,
                &host,
                "run-one",
                &dispatch,
                "late-accepted",
                c::Receipt::Accepted {
                    session: "session-one".into(),
                    turn: "turn-one".into(),
                },
                NOW,
            )
        })
        .unwrap();
    assert_eq!(run.status, RunStatus::Stopping);
    let run = f
        .tx(|tx| {
            c::terminal(
                tx,
                &host,
                "run-one",
                &dispatch,
                "still-writing",
                terminal(&input, c::NativeOutcome::Completed, false),
                NOW,
            )
        })
        .unwrap();
    assert_eq!(run.status, RunStatus::Stopping);
    assert_eq!(run.tasks[0].status, TaskStatus::Reconciling);
    let run = f
        .tx(|tx| {
            c::terminal(
                tx,
                &host,
                "run-one",
                &dispatch,
                "writes-stopped",
                terminal(&input, c::NativeOutcome::Completed, true),
                NOW,
            )
        })
        .unwrap();
    assert_eq!(run.status, RunStatus::Cancelled);
    assert_eq!(run.tasks[0].status, TaskStatus::Cancelled);
    assert_eq!(run.tasks[0].attempts[0].send_status, SendStatus::Accepted);
}

#[test]
fn mismatched_native_identity_and_input_cannot_complete_task() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, input) = f.sent(&host);
    let before = f.get().revision;
    let mut fact = terminal(&input, c::NativeOutcome::Completed, true);
    fact.turn = "other-turn".into();
    assert_eq!(
        f.tx(|tx| c::terminal(tx, &host, "run-one", &dispatch, "wrong-turn", fact, NOW))
            .unwrap_err(),
        "team_terminal_mismatch"
    );
    let mut fact = terminal(&input, c::NativeOutcome::Completed, true);
    fact.input_hash = "9".repeat(64);
    assert_eq!(
        f.tx(|tx| c::terminal(tx, &host, "run-one", &dispatch, "wrong-input", fact, NOW))
            .unwrap_err(),
        "team_terminal_mismatch"
    );
    assert_eq!(f.get().revision, before);
}

#[test]
fn native_completion_requires_actual_bound_checks_before_task_passes() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, input) = f.sent(&host);
    let run = f
        .tx(|tx| {
            c::terminal(
                tx,
                &host,
                "run-one",
                &dispatch,
                "terminal",
                terminal(&input, c::NativeOutcome::Completed, true),
                NOW,
            )
        })
        .unwrap();
    assert_eq!(run.tasks[0].status, TaskStatus::Validating);
    assert_eq!(run.delivery_status, "unverified");
    assert_eq!(
        f.tx(|tx| c::pass_task(tx, &host, "run-one", "implement", &[], NOW))
            .unwrap_err(),
        "team_missing_check_evidence"
    );
    let e = task_check(&f.get(), "implement");
    let run = f
        .tx(|tx| c::pass_task(tx, &host, "run-one", "implement", &[e], NOW))
        .unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.delivery_status, "unverified");
    assert_eq!(run.candidate_hash, "c".repeat(64));
}

#[test]
fn checks_reject_skip_noop_missing_stale_policy_environment_and_verifier() {
    let p = plan();
    let candidate = "c".repeat(64);
    let environment = "a".repeat(64);
    for kind in 0..9 {
        let mut e = check(&p);
        match kind {
            0 => {
                e.executed = 0;
                e.passed = 0;
            }
            1 => e.skipped = 1,
            2 => e.failed = 1,
            3 => e.exit_code = 1,
            4 => e.candidate_hash = "0".repeat(64),
            5 => e.policy_hash = "0".repeat(64),
            6 => e.environment_hash = "0".repeat(64),
            7 => e.verifier_hash = "0".repeat(64),
            _ => e.log_hash = String::new(),
        };
        assert!(
            q::verify_checks(
                &p.quality_policy,
                &q::binding(&p).unwrap(),
                &q::VerificationScope::Candidate,
                &candidate,
                &environment,
                &[e]
            )
            .is_err(),
            "mutation {kind} must fail"
        );
    }
    q::verify_checks(
        &p.quality_policy,
        &q::binding(&p).unwrap(),
        &q::VerificationScope::Candidate,
        &candidate,
        &environment,
        &[check(&p)],
    )
    .unwrap();
}

#[test]
fn final_delivery_requires_independent_review_clean_package_and_manual_acceptance() {
    let mut f = Fixture::new();
    let host = f.started();
    let mut run = completed(&mut f, &host);
    let p = plan();
    let candidate = "c".repeat(64);
    let environment = "a".repeat(64);
    let mut r = review(&p);
    r.blocking_findings = 1;
    assert!(q::accept_delivery(
        &run,
        &candidate,
        &environment,
        &[check(&p)],
        &r,
        &delivery(&p)
    )
    .is_err());
    let mut r = review(&p);
    r.member_id = "writer".into();
    run.members[0].member.capabilities.push(Capability::Review);
    assert_eq!(
        q::accept_delivery(
            &run,
            &candidate,
            &environment,
            &[check(&p)],
            &r,
            &delivery(&p)
        )
        .unwrap_err(),
        "team_review_blocked"
    );
    let mut d = delivery(&p);
    d.clean_checks.clear();
    assert_eq!(
        q::accept_delivery(
            &run,
            &candidate,
            &environment,
            &[check(&p)],
            &review(&p),
            &d
        )
        .unwrap_err(),
        "team_delivery_unverified"
    );
    run.plan
        .quality_policy
        .manual_acceptance_ids
        .push("AC-01".into());
    let e = check(&run.plan);
    let r = review(&run.plan);
    assert_eq!(
        q::accept_delivery(
            &run,
            &candidate,
            &environment,
            &[e],
            &r,
            &delivery(&run.plan)
        )
        .unwrap_err(),
        "team_manual_acceptance_required"
    );
    let accepted = f
        .tx(|tx| {
            c::finalize(
                tx,
                &host,
                "run-one",
                &candidate,
                &[check(&p)],
                &review(&p),
                &delivery(&p),
                NOW,
            )
        })
        .unwrap();
    assert_eq!(accepted.delivery_status, "accepted");
    assert_eq!(accepted.evidence.len(), 2);
}

#[test]
fn bounded_repair_keeps_old_attempts_and_global_budget_after_reopen() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, input) = f.sent(&host);
    f.tx(|tx| {
        c::terminal(
            tx,
            &host,
            "run-one",
            &dispatch,
            "failed",
            terminal(&input, c::NativeOutcome::Failed, true),
            NOW,
        )
    })
    .unwrap();
    let run = f
        .tx(|tx| c::retry_failed(tx, &host, "run-one", "implement", NOW))
        .unwrap();
    assert_eq!(run.reworks_used, 1);
    assert_eq!(run.attempts_used, 1);
    f.repo = Repository::open(&f.path).unwrap();
    let run = f.claim(&host);
    let a = &run.tasks[0].attempts[1];
    let dispatch = a.dispatch_id.clone();
    let input = a.input_hash.clone();
    f.tx(|tx| c::begin_send(tx, &host, "run-one", &dispatch, NOW))
        .unwrap();
    f.tx(|tx| {
        c::receipt(
            tx,
            &host,
            "run-one",
            &dispatch,
            "accepted-2",
            c::Receipt::Accepted {
                session: "session-one".into(),
                turn: "turn-two".into(),
            },
            NOW,
        )
    })
    .unwrap();
    let mut second_failure = terminal(&input, c::NativeOutcome::Failed, true);
    second_failure.turn = "turn-two".into();
    f.tx(|tx| {
        c::terminal(
            tx,
            &host,
            "run-one",
            &dispatch,
            "failed-2",
            second_failure,
            NOW,
        )
    })
    .unwrap();
    assert_eq!(
        f.tx(|tx| c::retry_failed(tx, &host, "run-one", "implement", NOW))
            .unwrap_err(),
        "team_rework_exhausted"
    );
    let run = f.get();
    assert_eq!(run.attempts_used, 2);
    assert_eq!(run.reworks_used, 1);
    assert_eq!(run.tasks[0].attempts.len(), 2);
}

#[test]
fn attempt_and_time_budget_do_not_reset_for_known_not_sent() {
    let mut f = Fixture::new();
    let mut p = plan();
    p.max_attempts = 1;
    f.prepared(&p);
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    let run = f.claim(&host);
    let dispatch = run.tasks[0].attempts[0].dispatch_id.clone();
    f.tx(|tx| c::begin_send(tx, &host, "run-one", &dispatch, NOW))
        .unwrap();
    f.tx(|tx| {
        c::receipt(
            tx,
            &host,
            "run-one",
            &dispatch,
            "not-sent",
            c::Receipt::NotSent,
            NOW,
        )
    })
    .unwrap();
    assert_eq!(
        f.tx(|tx| c::claim(tx, &host, "run-one", NOW)).unwrap_err(),
        "team_budget_exhausted"
    );
    let mut f = Fixture::new();
    let mut p = plan();
    p.max_duration_ms = 1000;
    f.prepared(&p);
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    assert_eq!(
        f.tx(|tx| c::claim(tx, &host, "run-one", 2000)).unwrap_err(),
        "team_budget_exhausted"
    );
}

#[test]
fn dependency_handoff_and_global_serial_lock_are_enforced() {
    let mut f = Fixture::new();
    let mut p = plan();
    let mut second = p.tasks[0].clone();
    second.id = "second".into();
    second.depends_on = vec!["implement".into()];
    p.tasks.insert(0, second);
    f.prepared(&p);
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    let run = f.claim(&host);
    assert_eq!(run.tasks[1].status, TaskStatus::Dispatching);
    assert_eq!(run.tasks[0].status, TaskStatus::Pending);
    let mut other = plan();
    other.run_id = "run-two".into();
    f.prepared(&other);
    f.tx(|tx| c::start(tx, &host, "run-two", NOW)).unwrap();
    assert_eq!(
        f.tx(|tx| c::claim(tx, &host, "run-two", NOW)).unwrap_err(),
        "team_serial_resource_busy"
    );
    let a = run.tasks[1].attempts[0].clone();
    f.tx(|tx| c::begin_send(tx, &host, "run-one", &a.dispatch_id, NOW))
        .unwrap();
    f.tx(|tx| {
        c::receipt(
            tx,
            &host,
            "run-one",
            &a.dispatch_id,
            "accepted",
            c::Receipt::Accepted {
                session: "session-one".into(),
                turn: "turn-one".into(),
            },
            NOW,
        )
    })
    .unwrap();
    f.tx(|tx| {
        c::terminal(
            tx,
            &host,
            "run-one",
            &a.dispatch_id,
            "terminal",
            terminal(&a.input_hash, c::NativeOutcome::Completed, true),
            NOW,
        )
    })
    .unwrap();
    let e = task_check(&f.get(), "implement");
    f.tx(|tx| c::pass_task(tx, &host, "run-one", "implement", &[e], NOW))
        .unwrap();
    let next = f.claim(&host);
    assert_eq!(next.tasks[0].status, TaskStatus::Dispatching);
    assert_ne!(next.tasks[0].attempts[0].input_hash, a.input_hash);
}

#[test]
fn v1_team_database_migrates_without_losing_configuration_or_history() {
    let f = Fixture::new();
    f.repo.connection.execute_batch("DROP TABLE dev_team_runs; DROP TABLE dev_team_run_events; DROP TABLE dev_team_runtime_host; DROP TABLE dev_team_runtime_inbox; DROP TABLE dev_team_evidence; DROP TABLE dev_team_projects; DROP TABLE dev_team_file_jobs; DROP TABLE dev_team_goals; DROP TABLE dev_team_user_decisions; DROP TABLE dev_team_deliveries; DROP TABLE dev_team_run_archive; DROP TABLE dev_team_defects; DROP TABLE dev_team_run_origins; PRAGMA user_version=1;").unwrap();
    let mut upgraded = Repository::open(&f.path).unwrap();
    assert_eq!(
        upgraded
            .execute(Request::GetTeam {
                team_id: "fixture-team".into(),
                revision: 1
            })
            .unwrap()["members"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        upgraded.execute(Request::ListRuns {}).unwrap(),
        json!({"runs":[]})
    );
    assert_eq!(
        upgraded
            .connection
            .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        6
    );
}

#[test]
fn validation_failure_records_evidence_and_uses_same_bounded_repair_budget() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, input) = f.sent(&host);
    f.tx(|tx| {
        c::terminal(
            tx,
            &host,
            "run-one",
            &dispatch,
            "terminal",
            terminal(&input, c::NativeOutcome::Completed, true),
            NOW,
        )
    })
    .unwrap();
    let mut failed = task_check(&f.get(), "implement");
    failed.failed = 1;
    failed.passed = 1;
    failed.exit_code = 1;
    let run = f
        .tx(|tx| c::pass_task(tx, &host, "run-one", "implement", &[failed], NOW))
        .unwrap();
    assert_eq!(run.status, RunStatus::Blocked);
    assert_eq!(run.blocked_reason.as_deref(), Some("verification_failed"));
    assert_eq!(run.evidence.len(), 1);
    assert_eq!(run.candidate_hash, "c".repeat(64));
    let run = f
        .tx(|tx| c::retry_failed(tx, &host, "run-one", "implement", NOW))
        .unwrap();
    assert_eq!(run.reworks_used, 1);
    assert_eq!(run.attempts_used, 1);
    assert_eq!(
        run.tasks[0].attempts[0].candidate_hash.as_deref(),
        Some("c".repeat(64).as_str())
    );
}

#[test]
fn terminal_outcome_is_immutable_while_waiting_for_write_barrier() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, input) = f.sent(&host);
    f.tx(|tx| {
        c::terminal(
            tx,
            &host,
            "run-one",
            &dispatch,
            "failed-writing",
            terminal(&input, c::NativeOutcome::Failed, false),
            NOW,
        )
    })
    .unwrap();
    assert_eq!(
        f.tx(|tx| c::terminal(
            tx,
            &host,
            "run-one",
            &dispatch,
            "changed-outcome",
            terminal(&input, c::NativeOutcome::Completed, true),
            NOW
        ))
        .unwrap_err(),
        "team_terminal_conflict"
    );
    let run = f
        .tx(|tx| {
            c::terminal(
                tx,
                &host,
                "run-one",
                &dispatch,
                "failed-settled",
                terminal(&input, c::NativeOutcome::Failed, true),
                NOW,
            )
        })
        .unwrap();
    assert_eq!(run.tasks[0].status, TaskStatus::Failed);
    assert_eq!(run.candidate_hash, "c".repeat(64));
}

#[test]
fn native_turn_cannot_be_reused_for_another_attempt_even_after_known_completion() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, input) = f.sent(&host);
    f.tx(|tx| {
        c::terminal(
            tx,
            &host,
            "run-one",
            &dispatch,
            "failed",
            terminal(&input, c::NativeOutcome::Failed, true),
            NOW,
        )
    })
    .unwrap();
    f.tx(|tx| c::retry_failed(tx, &host, "run-one", "implement", NOW))
        .unwrap();
    let run = f.claim(&host);
    let dispatch = run.tasks[0].attempts[1].dispatch_id.clone();
    f.tx(|tx| c::begin_send(tx, &host, "run-one", &dispatch, NOW))
        .unwrap();
    assert_eq!(
        f.tx(|tx| c::receipt(
            tx,
            &host,
            "run-one",
            &dispatch,
            "reused-turn",
            c::Receipt::Accepted {
                session: "session-one".into(),
                turn: "turn-one".into()
            },
            NOW
        ))
        .unwrap_err(),
        "team_native_turn_reused"
    );
}

#[test]
fn receipt_replay_preserves_later_pause_and_deadline_is_rechecked_before_send() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, _) = f.sent(&host);
    let revision = f.get().revision;
    f.tx(|tx| c::control(tx, "run-one", revision, &RunControl::Pause))
        .unwrap();
    let replay = f
        .tx(|tx| {
            c::receipt(
                tx,
                &host,
                "run-one",
                &dispatch,
                "accepted",
                c::Receipt::Accepted {
                    session: "session-one".into(),
                    turn: "turn-one".into(),
                },
                NOW,
            )
        })
        .unwrap();
    assert_eq!(replay.status, RunStatus::Paused);
    let mut f = Fixture::new();
    let mut p = plan();
    p.max_duration_ms = 1000;
    f.prepared(&p);
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    let run = f.claim(&host);
    let dispatch = run.tasks[0].attempts[0].dispatch_id.clone();
    assert_eq!(
        f.tx(|tx| c::begin_send(tx, &host, "run-one", &dispatch, 2000))
            .unwrap_err(),
        "team_budget_exhausted"
    );
    assert_eq!(
        f.get().tasks[0].attempts[0].send_status,
        SendStatus::Pending
    );
}

#[test]
fn readonly_task_cannot_publish_a_modified_candidate() {
    let mut f = Fixture::new();
    let mut p = plan();
    p.tasks[0].task_kind = "test".into();
    p.tasks[0].required_capabilities = vec![Capability::Verify];
    f.prepared(&p);
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    let (dispatch, input) = f.sent(&host);
    assert_eq!(
        f.tx(|tx| c::terminal(
            tx,
            &host,
            "run-one",
            &dispatch,
            "modified-readonly",
            terminal(&input, c::NativeOutcome::Completed, true),
            NOW
        ))
        .unwrap_err(),
        "team_readonly_candidate_changed"
    );
    assert_eq!(f.get().candidate_hash, p.baseline_hash);
}

#[test]
fn evidence_is_stored_separately_and_oversized_run_snapshots_are_not_committed() {
    let mut f = Fixture::new();
    let host = f.started();
    let run = completed(&mut f, &host);
    assert_eq!(run.evidence.len(), 1);
    let e = f
        .repo
        .execute(Request::GetRunEvidence {
            run_id: "run-one".into(),
            evidence_id: run.evidence[0].clone(),
        })
        .unwrap();
    assert_eq!(e["checks"][0]["candidate_hash"], "c".repeat(64));
    assert!(f
        .repo
        .execute(Request::GetRunEvidence {
            run_id: "another-run".into(),
            evidence_id: run.evidence[0].clone()
        })
        .is_err());
    let mut f = Fixture::new();
    let mut role = builtin_roles()
        .into_iter()
        .find(|r| r.role_id == "builtin-backend")
        .unwrap();
    role.instructions = "\u{1}".repeat(20_000);
    role.description = "\u{1}".repeat(2000);
    role.inputs = "\u{1}".repeat(4000);
    role.deliverables = "\u{1}".repeat(4000);
    role.owned_paths = std::iter::once(".".into())
        .chain((0..63).map(|i| format!("{i}{}", "\u{1}".repeat(200))))
        .collect();
    let role: Role = serde_json::from_value(
        f.repo
            .execute(Request::SaveRole {
                operation_id: "large-role".into(),
                role,
            })
            .unwrap(),
    )
    .unwrap();
    let mut team: Team = serde_json::from_value(
        f.repo
            .execute(Request::GetTeam {
                team_id: "fixture-team".into(),
                revision: 1,
            })
            .unwrap(),
    )
    .unwrap();
    let writer = team.members.remove(0);
    team.members.extend((0..30).map(|i| Member {
        member_id: format!("writer-{i}"),
        role_ref: RoleRef {
            role_id: role.role_id.clone(),
            revision: role.revision,
        },
        ..writer.clone()
    }));
    f.repo
        .execute(Request::SaveTeam {
            operation_id: "large-team".into(),
            team,
        })
        .unwrap();
    let mut p = plan();
    p.team_revision = 2;
    assert_eq!(
        f.tx(|tx| c::prepare(tx, &p, NOW)).unwrap_err(),
        "team_run_too_large"
    );
    assert_eq!(
        f.repo.execute(Request::ListRuns {}).unwrap(),
        json!({"runs":[]})
    );
}

#[test]
fn repeated_recovery_does_not_churn_revisions_or_grow_event_history() {
    let mut f = Fixture::new();
    let old = f.started();
    let run = f.claim(&old);
    let dispatch = run.tasks[0].attempts[0].dispatch_id.clone();
    f.tx(|tx| c::begin_send(tx, &old, "run-one", &dispatch, NOW))
        .unwrap();
    let host = f.host("host-two", 40_000);
    let first = f.tx(|tx| c::recover(tx, &host, "run-one", 40_000)).unwrap();
    for _ in 0..5 {
        let again = f.tx(|tx| c::recover(tx, &host, "run-one", 40_000)).unwrap();
        assert_eq!(again.revision, first.revision);
        assert_eq!(again.attempts_used, first.attempts_used);
    }
    let events = f
        .repo
        .execute(Request::RunEvents {
            run_id: "run-one".into(),
            after_seq: 0,
        })
        .unwrap();
    assert_eq!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "recovery")
            .count(),
        1
    );
}

#[test]
fn late_failure_and_automatic_repair_cannot_undo_user_pause() {
    let mut f = Fixture::new();
    let host = f.started();
    let (dispatch, input) = f.sent(&host);
    let revision = f.get().revision;
    f.tx(|tx| c::control(tx, "run-one", revision, &RunControl::Pause))
        .unwrap();
    let run = f
        .tx(|tx| {
            c::terminal(
                tx,
                &host,
                "run-one",
                &dispatch,
                "failed-paused",
                terminal(&input, c::NativeOutcome::Failed, true),
                NOW,
            )
        })
        .unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    assert!(run.pause_requested);
    let run = f
        .tx(|tx| c::retry_failed(tx, &host, "run-one", "implement", NOW))
        .unwrap();
    assert_eq!(run.status, RunStatus::Paused);
    assert_eq!(run.reworks_used, 1);
    assert!(f.tx(|tx| c::claim(tx, &host, "run-one", NOW)).is_err());
    let run = f
        .tx(|tx| c::resume(tx, &host, "run-one", run.revision, NOW))
        .unwrap();
    assert_eq!(run.status, RunStatus::Running);
    assert!(!run.pause_requested);
    assert_eq!(f.claim(&host).attempts_used, 2);
}

#[test]
fn evidence_cannot_cross_runs_or_requirement_changes_with_same_candidate_and_policy() {
    let original = plan();
    let e = check(&original);
    let candidate = "c".repeat(64);
    let env = "a".repeat(64);
    for change in 0..2 {
        let mut current = original.clone();
        if change == 0 {
            current.run_id = "different-run".into();
        } else {
            current.original_requirement = "相同代码但业务要求已经改变".into();
            current.requirements[0].text = "新的验收语义".into();
        }
        assert_eq!(
            q::fingerprint(&current.quality_policy).unwrap(),
            e.policy_hash
        );
        assert_eq!(
            q::verify_checks(
                &current.quality_policy,
                &q::binding(&current).unwrap(),
                &q::VerificationScope::Candidate,
                &candidate,
                &env,
                &[e.clone()]
            )
            .unwrap_err(),
            "team_evidence_scope_mismatch"
        );
    }
}

#[test]
fn task_verification_is_bound_to_task_attempt_and_input_manifest() {
    let p = plan();
    let mut e = check(&p);
    let scope = q::VerificationScope::Task {
        task_id: "implement".into(),
        dispatch_id: "dispatch-new".into(),
        input_manifest_hash: "1".repeat(64),
    };
    e.scope = scope.clone();
    q::verify_checks(
        &p.quality_policy,
        &q::binding(&p).unwrap(),
        &scope,
        &"c".repeat(64),
        &"a".repeat(64),
        &[e.clone()],
    )
    .unwrap();
    for change in 0..3 {
        let mut old = e.clone();
        old.scope = q::VerificationScope::Task {
            task_id: if change == 0 { "old-task" } else { "implement" }.into(),
            dispatch_id: if change == 1 {
                "dispatch-old"
            } else {
                "dispatch-new"
            }
            .into(),
            input_manifest_hash: if change == 2 {
                "2".repeat(64)
            } else {
                "1".repeat(64)
            },
        };
        assert_eq!(
            q::verify_checks(
                &p.quality_policy,
                &q::binding(&p).unwrap(),
                &scope,
                &"c".repeat(64),
                &"a".repeat(64),
                &[old]
            )
            .unwrap_err(),
            "team_evidence_scope_mismatch"
        );
    }
}

#[test]
fn clean_delivery_requires_checks_bound_to_exact_package_and_current_review() {
    let mut f = Fixture::new();
    let host = f.started();
    let run = completed(&mut f, &host);
    let p = plan();
    let mut d = delivery(&p);
    d.package_hash = "9".repeat(64);
    assert_eq!(
        q::accept_delivery(
            &run,
            &"c".repeat(64),
            &"a".repeat(64),
            &[check(&p)],
            &review(&p),
            &d
        )
        .unwrap_err(),
        "team_delivery_unverified"
    );
    let mut d = delivery(&p);
    d.clean_checks[0].scope = q::VerificationScope::Candidate;
    assert_eq!(
        q::accept_delivery(
            &run,
            &"c".repeat(64),
            &"a".repeat(64),
            &[check(&p)],
            &review(&p),
            &d
        )
        .unwrap_err(),
        "team_delivery_unverified"
    );
    let mut other = p.clone();
    other.run_id = "old-review-run".into();
    assert_eq!(
        q::accept_delivery(
            &run,
            &"c".repeat(64),
            &"a".repeat(64),
            &[check(&p)],
            &review(&other),
            &delivery(&p)
        )
        .unwrap_err(),
        "team_review_blocked"
    );
}

#[test]
fn task_checks_cannot_replace_final_candidate_checks() {
    let mut f = Fixture::new();
    let host = f.started();
    let run = completed(&mut f, &host);
    let p = plan();
    let task_evidence = task_check(&run, "implement");
    assert_eq!(
        f.tx(|tx| c::finalize(
            tx,
            &host,
            "run-one",
            &"c".repeat(64),
            &[task_evidence],
            &review(&p),
            &delivery(&p),
            NOW
        ))
        .unwrap_err(),
        "team_evidence_scope_mismatch"
    );
    assert_eq!(f.get().delivery_status, "unverified");
    let accepted = f
        .tx(|tx| {
            c::finalize(
                tx,
                &host,
                "run-one",
                &"c".repeat(64),
                &[check(&p)],
                &review(&p),
                &delivery(&p),
                NOW,
            )
        })
        .unwrap();
    assert_eq!(accepted.delivery_status, "accepted");
}

#[test]
fn different_members_and_runs_cannot_share_a_native_session() {
    let mut f = Fixture::new();
    let mut p = plan();
    let mut reviewer = p.tasks[0].clone();
    reviewer.id = "review".into();
    reviewer.task_kind = "review".into();
    reviewer.member_id = Some("reviewer".into());
    reviewer.required_capabilities = vec![Capability::Review];
    reviewer.depends_on = vec!["implement".into()];
    p.tasks.push(reviewer);
    f.prepared(&p);
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    let (dispatch, input) = f.sent(&host);
    let run = f
        .tx(|tx| {
            c::terminal(
                tx,
                &host,
                "run-one",
                &dispatch,
                "writer-completed",
                terminal(&input, c::NativeOutcome::Completed, true),
                NOW,
            )
        })
        .unwrap();
    let e = task_check(&run, "implement");
    f.tx(|tx| c::pass_task(tx, &host, "run-one", "implement", &[e], NOW))
        .unwrap();
    let run = f.claim(&host);
    let dispatch = run.tasks[1].attempts[0].dispatch_id.clone();
    f.tx(|tx| c::begin_send(tx, &host, "run-one", &dispatch, NOW))
        .unwrap();
    assert_eq!(
        f.tx(|tx| c::receipt(
            tx,
            &host,
            "run-one",
            &dispatch,
            "shared-session",
            c::Receipt::Accepted {
                session: "session-one".into(),
                turn: "review-turn".into()
            },
            NOW
        ))
        .unwrap_err(),
        "team_native_session_reused"
    );
    let accepted = f
        .tx(|tx| {
            c::receipt(
                tx,
                &host,
                "run-one",
                &dispatch,
                "own-session",
                c::Receipt::Accepted {
                    session: "review-session".into(),
                    turn: "review-turn".into(),
                },
                NOW,
            )
        })
        .unwrap();
    assert_eq!(accepted.tasks[1].status, TaskStatus::Running);
    let mut f = Fixture::new();
    let host = f.started();
    completed(&mut f, &host);
    let mut next = plan();
    next.run_id = "run-two".into();
    f.prepared(&next);
    f.tx(|tx| c::start(tx, &host, "run-two", NOW)).unwrap();
    let run = f.tx(|tx| c::claim(tx, &host, "run-two", NOW)).unwrap();
    let dispatch = run.tasks[0].attempts[0].dispatch_id.clone();
    f.tx(|tx| c::begin_send(tx, &host, "run-two", &dispatch, NOW))
        .unwrap();
    assert_eq!(
        f.tx(|tx| c::receipt(
            tx,
            &host,
            "run-two",
            &dispatch,
            "old-run-session",
            c::Receipt::Accepted {
                session: "session-one".into(),
                turn: "new-turn".into()
            },
            NOW
        ))
        .unwrap_err(),
        "team_native_session_reused"
    );
}

#[test]
fn review_cannot_claim_independence_using_the_authors_native_session() {
    let mut f = Fixture::new();
    let host = f.started();
    let run = completed(&mut f, &host);
    let p = plan();
    let mut r = review(&p);
    r.native_session_id = "session-one".into();
    assert_eq!(
        q::accept_delivery(
            &run,
            &"c".repeat(64),
            &"a".repeat(64),
            &[check(&p)],
            &r,
            &delivery(&p)
        )
        .unwrap_err(),
        "team_review_blocked"
    );
}

struct FakeNative {
    path: PathBuf,
    sent: u32,
    cancelled: u32,
    unknown_send: bool,
    fail_cancel: bool,
    stop_during_send: bool,
    handoff: Option<super::scheduler::Handoff>,
    events: std::collections::VecDeque<super::scheduler::Observation>,
}
impl FakeNative {
    fn new(f: &Fixture) -> Self {
        Self {
            path: f.path.clone(),
            sent: 0,
            cancelled: 0,
            unknown_send: false,
            fail_cancel: false,
            stop_during_send: false,
            handoff: None,
            events: Default::default(),
        }
    }
    fn unlocked(&self) {
        let db = rusqlite::Connection::open(&self.path).unwrap();
        db.busy_timeout(std::time::Duration::ZERO).unwrap();
        db.execute_batch("BEGIN IMMEDIATE;ROLLBACK;")
            .expect("native calls must not hold the controller transaction");
    }
    fn final_event(
        &self,
        source: super::native_protocol::Source,
        native_success: bool,
        settled: bool,
    ) -> super::scheduler::Observation {
        let h = self.handoff.as_ref().unwrap();
        let body = format!(
            "```linger-team-result\n{}\n```",
            json!({"version":1,"taskId":h.task_id,"dispatchId":h.dispatch_id,"inputManifestHash":h.input_manifest_hash,"status":"completed","summary":"wait for actual verification","artifactIds":[]})
        );
        super::scheduler::Observation::Final {
            event_id: if settled {
                "settled-final"
            } else {
                "unsettled-final"
            }
            .into(),
            session: "service-session".into(),
            turn: "service-turn".into(),
            source,
            body,
            native_success,
            write_settled: settled,
            candidate_hash: "c".repeat(64),
            artifact_ids: vec![],
        }
    }
}
impl super::scheduler::NativeClient for FakeNative {
    fn dispatch(&mut self, h: &super::scheduler::Handoff) -> c::Receipt {
        self.unlocked();
        self.sent += 1;
        self.handoff = Some(h.clone());
        if self.stop_during_send {
            let mut repo = Repository::open(&self.path).unwrap();
            let run = repo
                .execute(Request::GetRun {
                    run_id: h.run_id.clone(),
                })
                .unwrap();
            repo.execute(Request::ControlRun {
                operation_id: "racing-stop".into(),
                run_id: h.run_id.clone(),
                expected_revision: run["revision"].as_u64().unwrap(),
                control: RunControl::Stop,
            })
            .unwrap();
        }
        if self.unknown_send {
            c::Receipt::Unknown
        } else {
            c::Receipt::Accepted {
                session: "service-session".into(),
                turn: "service-turn".into(),
            }
        }
    }
    fn poll(&mut self, _: &Attempt) -> super::scheduler::Observation {
        self.unlocked();
        self.events
            .pop_front()
            .unwrap_or(super::scheduler::Observation::Running)
    }
    fn cancel(&mut self, _: &c::CancelTicket) -> Result<()> {
        self.unlocked();
        self.cancelled += 1;
        if self.fail_cancel {
            Err("injected cancel failure".into())
        } else {
            Ok(())
        }
    }
}

#[test]
fn scheduler_dispatches_once_with_handoff_and_never_holds_db_during_native_calls() {
    use super::scheduler::{self, Tick};
    let mut f = Fixture::new();
    let host = f.started();
    let mut client = FakeNative::new(&f);
    assert_eq!(
        scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap(),
        Tick::Claimed
    );
    assert_eq!(
        scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap(),
        Tick::Dispatched
    );
    assert_eq!(client.sent, 1);
    assert_eq!(
        client.handoff.as_ref().unwrap().original_requirement,
        plan().original_requirement
    );
    assert_eq!(
        client.handoff.as_ref().unwrap().member.member.member_id,
        "writer"
    );
    let event = client.final_event(super::native_protocol::Source::AssistantFinal, true, true);
    client.events.push_back(event);
    assert_eq!(
        scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap(),
        Tick::Observed
    );
    assert_eq!(f.get().tasks[0].status, TaskStatus::Validating);
    assert_eq!(
        scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap(),
        Tick::AwaitingVerification
    );
    assert_eq!(client.sent, 1);
}

#[test]
fn scheduler_unknown_send_is_reconciled_without_resending_code() {
    use super::scheduler;
    let mut f = Fixture::new();
    let host = f.started();
    let mut client = FakeNative::new(&f);
    client.unknown_send = true;
    scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
    scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
    for _ in 0..5 {
        client.events.push_back(scheduler::Observation::Unknown);
        scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
    }
    assert_eq!(client.sent, 1);
    assert_eq!(f.get().attempts_used, 1);
    assert_eq!(f.get().tasks[0].status, TaskStatus::Reconciling);
    client.events.push_back(scheduler::Observation::Accepted {
        event_id: "reconciled-accepted".into(),
        session: "service-session".into(),
        turn: "service-turn".into(),
    });
    scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
    assert_eq!(f.get().tasks[0].status, TaskStatus::Running);
}

#[test]
fn scheduler_native_failure_or_tool_text_cannot_pass_model_completion() {
    for (source, native_success, expected) in [
        (
            super::native_protocol::Source::AssistantFinal,
            false,
            TaskStatus::Failed,
        ),
        (
            super::native_protocol::Source::ToolOutput,
            true,
            TaskStatus::NeedsInput,
        ),
    ] {
        let mut f = Fixture::new();
        let host = f.started();
        let mut client = FakeNative::new(&f);
        super::scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
        super::scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
        let event = client.final_event(source, native_success, true);
        client.events.push_back(event);
        super::scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
        assert_eq!(f.get().tasks[0].status, expected);
        assert_eq!(f.get().delivery_status, "unverified");
    }
}

#[test]
fn watchdog_stops_active_task_and_cancel_backoff_never_releases_writer_on_ack() {
    use super::scheduler;
    let mut f = Fixture::new();
    let mut p = plan();
    p.max_duration_ms = 1000;
    f.prepared(&p);
    let host = f.host("host-one", NOW);
    f.tx(|tx| c::start(tx, &host, "run-one", NOW)).unwrap();
    let mut client = FakeNative::new(&f);
    client.fail_cancel = true;
    scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
    scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
    scheduler::tick(&mut f.repo, &host, "run-one", &mut client, 2000).unwrap();
    assert_eq!(client.cancelled, 1);
    assert_eq!(f.get().status, RunStatus::Stopping);
    assert_eq!(f.get().blocked_reason.as_deref(), Some("run_timeout"));
    scheduler::tick(&mut f.repo, &host, "run-one", &mut client, 2001).unwrap();
    assert_eq!(client.cancelled, 1);
    client.fail_cancel = false;
    let retry_at = f.get().tasks[0].attempts[0].cancellation.next_retry_at_ms;
    scheduler::tick(&mut f.repo, &host, "run-one", &mut client, retry_at).unwrap();
    assert_eq!(client.cancelled, 2);
    assert_eq!(f.get().status, RunStatus::Stopping);
    let event = client.final_event(super::native_protocol::Source::AssistantFinal, false, false);
    client.events.push_back(event);
    scheduler::tick(&mut f.repo, &host, "run-one", &mut client, retry_at + 1).unwrap();
    assert_eq!(f.get().status, RunStatus::Stopping);
    let event = client.final_event(super::native_protocol::Source::AssistantFinal, false, true);
    client.events.push_back(event);
    scheduler::tick(&mut f.repo, &host, "run-one", &mut client, retry_at + 2).unwrap();
    assert_eq!(f.get().status, RunStatus::Cancelled);
    assert!(f.get().tasks[0].attempts[0].write_settled);
}

#[test]
fn service_merges_stop_racing_dispatch_and_does_not_revert_to_running() {
    let mut f = Fixture::new();
    let host = f.started();
    let mut client = FakeNative::new(&f);
    client.stop_during_send = true;
    super::scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
    super::scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
    assert_eq!(f.get().status, RunStatus::Stopping);
    assert_eq!(client.sent, 1);
    super::scheduler::tick(&mut f.repo, &host, "run-one", &mut client, NOW).unwrap();
    assert_eq!(client.cancelled, 1);
}

fn import_request(f: &Fixture) -> Request {
    let source = f.path.parent().unwrap().join("input-project");
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir(source.join("empty")).unwrap();
    std::fs::write(source.join("main.txt"), b"uncommitted input").unwrap();
    Request::ImportProject {
        operation_id: "import".into(),
        project_id: "project-one".into(),
        name: "真实输入夹具".into(),
        source_path: source.to_string_lossy().into_owned(),
    }
}
#[test]
fn project_import_is_idempotent_and_preserves_source_and_saved_snapshot() {
    let mut f = Fixture::new();
    let request = import_request(&f);
    let result = f.repo.execute(request.clone()).unwrap();
    let baseline = std::path::Path::new(result["baselinePath"].as_str().unwrap());
    assert!(baseline.join("empty").is_dir());
    assert_eq!(
        std::fs::read(baseline.join("main.txt")).unwrap(),
        b"uncommitted input"
    );
    let Request::ImportProject { source_path, .. } = &request else {
        unreachable!()
    };
    std::fs::write(PathBuf::from(source_path).join("main.txt"), b"later edit").unwrap();
    assert_eq!(f.repo.execute(request).unwrap(), result);
    assert_eq!(
        std::fs::read(baseline.join("main.txt")).unwrap(),
        b"uncommitted input"
    );
    assert_eq!(
        f.repo.execute(Request::ListProjects {}).unwrap()["projects"][0]["fileCount"],
        1
    );
    assert_eq!(
        f.repo
            .execute(Request::GetProject {
                project_id: "project-one".into()
            })
            .unwrap(),
        result
    );
}
#[test]
fn project_copy_is_reconciled_after_database_finalization_failure() {
    let mut f = Fixture::new();
    let request = import_request(&f);
    f.repo.connection.execute_batch("CREATE TRIGGER fail_project BEFORE INSERT ON dev_team_projects BEGIN SELECT RAISE(ABORT,'injected disk failure'); END;").unwrap();
    assert!(f.repo.execute(request.clone()).is_err());
    let path = f.repo.data_root.join("projects/project-one");
    let first = super::workspace::verify_published(&path).unwrap();
    assert_eq!(
        f.repo.execute(Request::ListProjects {}).unwrap(),
        json!({"projects":[]})
    );
    f.repo
        .connection
        .execute_batch("DROP TRIGGER fail_project")
        .unwrap();
    let result = f.repo.execute(request).unwrap();
    assert_eq!(result["manifest"]["treeHash"], first.tree_hash);
    assert_eq!(super::workspace::verify_published(&path).unwrap(), first);
}
#[test]
fn incomplete_import_is_never_overwritten_and_operation_ids_cannot_change_meaning() {
    let mut f = Fixture::new();
    let request = import_request(&f);
    let pending = f.repo.data_root.join("projects/.preparing-project-one");
    std::fs::create_dir_all(&pending).unwrap();
    std::fs::write(pending.join("preserve"), b"partial evidence").unwrap();
    assert_eq!(
        f.repo.execute(request.clone()).unwrap_err(),
        "team_project_import_incomplete"
    );
    assert_eq!(
        f.repo.execute(request.clone()).unwrap_err(),
        "team_project_import_incomplete"
    );
    assert_eq!(
        std::fs::read(pending.join("preserve")).unwrap(),
        b"partial evidence"
    );
    let mut changed = request.clone();
    if let Request::ImportProject { name, .. } = &mut changed {
        *name = "changed".into();
    }
    assert_eq!(
        f.repo.execute(changed).unwrap_err(),
        "team_operation_reused"
    );
    let r = builtin_roles().remove(0);
    assert_eq!(
        f.repo
            .execute(Request::SaveRole {
                operation_id: "import".into(),
                role: r
            })
            .unwrap_err(),
        "team_operation_reused"
    );
}

#[test]
fn a_last_task_finishing_during_pause_does_not_advance_to_review_or_delivery() {
    let (mut f, host, mut native, mut quality, now, path) = goal_loop(false);
    quality.pause_on_task = true;
    simulate_round(&mut f, &host, &mut native, &mut quality, now, &path);
    assert_eq!(f.get().status, RunStatus::Paused);
    super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now,
    )
    .unwrap();
    assert_eq!(quality.final_calls, 0);
    let r = f.get();
    f.tx(|tx| c::resume(tx, &host, "run-one", r.revision, now))
        .unwrap();
    super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now,
    )
    .unwrap();
    assert_eq!(quality.final_calls, 1);
}
#[test]
fn final_review_findings_are_repaired_and_all_final_gates_run_again() {
    let (mut f, host, mut native, mut quality, now, path) = goal_loop_with_budget(false, 2);
    quality.fail_final = true;
    simulate_round(&mut f, &host, &mut native, &mut quality, now, &path);
    super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now,
    )
    .unwrap();
    super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now,
    )
    .unwrap();
    simulate_round(&mut f, &host, &mut native, &mut quality, now, &path);
    super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now,
    )
    .unwrap();
    assert_eq!(
        super::pipeline::tick(
            &mut f.repo,
            &host,
            "run-one",
            &mut native,
            &mut quality,
            now
        )
        .unwrap(),
        super::pipeline::Progress::Delivered
    );
    assert_eq!(
        (
            native.0.sent,
            quality.task_calls,
            quality.final_calls,
            quality.package_calls
        ),
        (2, 2, 2, 1)
    );
}
#[test]
fn a_changed_published_package_cannot_be_finalized_from_cached_quality_proofs() {
    let (mut f, host, mut native, mut quality, now, path) = goal_loop(false);
    simulate_round(&mut f, &host, &mut native, &mut quality, now, &path);
    super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now,
    )
    .unwrap();
    let run = f.get();
    let p = super::delivery::get_verified(
        &mut f.repo,
        "run-one",
        &run.pending_delivery.unwrap().package_hash,
    )
    .unwrap();
    std::fs::write(
        std::path::Path::new(&p.path).join("README-LINGER.txt"),
        "changed after verification",
    )
    .unwrap();
    assert!(super::pipeline::tick(
        &mut f.repo,
        &host,
        "run-one",
        &mut native,
        &mut quality,
        now
    )
    .is_err());
    assert_ne!(f.get().delivery_status, "accepted");
}
#[test]
fn goal_plan_binding_cannot_substitute_another_requirement_or_budget() {
    let (mut f, _, _, _, _, _) = goal_loop(false);
    let mut p = f.get().plan;
    p.run_id = "different-run".into();
    p.original_requirement = "silently changed requirement".into();
    assert_eq!(
        f.repo
            .execute(Request::PrepareGoalRun {
                operation_id: "changed-goal-plan".into(),
                goal_id: "goal-loop".into(),
                expected_goal_revision: 1,
                plan: p
            })
            .unwrap_err(),
        "team_goal_plan_mismatch"
    );
    assert_eq!(
        f.repo.execute(Request::ListRuns {}).unwrap()["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn native_restart_recovers_old_epoch_pending_dispatch_before_the_next_send() {
    let (mut f, old, _, _, now, _) = goal_loop(false);
    let claimed = f.tx(|tx| c::claim(tx, &old, "run-one", now)).unwrap();
    let old_dispatch = claimed.tasks[0].attempts[0].dispatch_id.clone();
    let restarted_at = now + 40_000;
    let current = f
        .tx(|tx| {
            c::acquire(
                tx,
                &c::fixture_strict_permit(),
                "restarted-native-owner",
                restarted_at,
            )
        })
        .unwrap();
    assert_eq!(
        f.tx(|tx| c::begin_send(tx, &current, "run-one", &old_dispatch, restarted_at))
            .unwrap_err(),
        "team_send_already_claimed"
    );
    let recovered =
        super::native_engine::recover_existing_run(&mut f.repo, &current, "run-one", restarted_at)
            .unwrap();
    let old_attempt = &recovered.tasks[0].attempts[0];
    assert_eq!(old_attempt.send_status, SendStatus::NotSent);
    assert!(old_attempt.native_terminal && old_attempt.write_settled);
    assert_eq!(recovered.tasks[0].status, TaskStatus::Pending);
    assert_eq!(recovered.attempts_used, claimed.attempts_used);
    let next = f
        .tx(|tx| c::claim(tx, &current, "run-one", restarted_at))
        .unwrap();
    let next_attempt = next.tasks[0].attempts.last().unwrap();
    assert_ne!(next_attempt.dispatch_id, old_dispatch);
    assert_eq!(next_attempt.host_epoch, current.epoch());
    f.tx(|tx| {
        c::begin_send(
            tx,
            &current,
            "run-one",
            &next_attempt.dispatch_id,
            restarted_at,
        )
    })
    .unwrap();
}

#[test]
fn native_recertification_preserves_budget_pause_and_history_but_invalidates_old_proposal() {
    let (mut f, old, mut native, mut worker, now, path) = goal_loop(true);
    simulate_round(&mut f, &old, &mut native, &mut worker, now, &path);
    super::pipeline::tick(&mut f.repo, &old, "run-one", &mut native, &mut worker, now).unwrap();
    let mut previous = f.get();
    let proposal = previous.pending_delivery.clone().unwrap();
    previous.execution_profile_hash = Some("b".repeat(64));
    previous.pause_requested = true;
    previous.status = RunStatus::Paused;
    previous.attempts_used = 3;
    previous.reworks_used = 1;
    f.tx(|tx| {
        c::save(
            tx,
            &mut previous,
            "fixture_previous_profile_paused",
            json!({}),
        )
    })
    .unwrap();
    let stages: i64 = f
        .repo
        .connection
        .query_row(
            "SELECT COUNT(*) FROM dev_team_pipeline_stages WHERE run_id='run-one'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(stages > 0);
    let restarted_at = now + 40_000;
    let current = f
        .tx(|tx| {
            c::acquire(
                tx,
                &c::fixture_strict_permit(),
                "new-certified-owner",
                restarted_at,
            )
        })
        .unwrap();
    let recertified =
        super::native_engine::recover_existing_run(&mut f.repo, &current, "run-one", restarted_at)
            .unwrap();
    let mut expected = serde_json::to_value(&previous).unwrap();
    expected["revision"] = json!(previous.revision + 1);
    expected["executionProfileHash"] = json!(current.profile_hash());
    expected["pendingDelivery"] = serde_json::Value::Null;
    expected["deliveryStatus"] = json!("unverified");
    assert_eq!(serde_json::to_value(&recertified).unwrap(), expected);
    assert_eq!(
        f.repo
            .connection
            .query_row(
                "SELECT COUNT(*) FROM dev_team_pipeline_stages WHERE run_id='run-one'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
    assert!(f
        .tx(|tx| c::evidence(tx, "run-one", &proposal.evidence_id))
        .is_ok());
    assert!(super::delivery::get_verified(&mut f.repo, "run-one", &proposal.package_hash).is_ok());
    assert_eq!(
        super::native_engine::recover_existing_run(&mut f.repo, &current, "run-one", restarted_at,)
            .unwrap()
            .revision,
        recertified.revision
    );
    assert!(f
        .tx(|tx| c::claim(tx, &current, "run-one", restarted_at))
        .is_err());
}

#[test]
fn native_restart_rejects_excluded_files_and_settled_candidate_tampering() {
    let (mut f, host, _, _, now, path) = goal_loop(false);
    let before = f.get();
    std::fs::write(path.join(".env"), "unexpected secret file").unwrap();
    assert_eq!(
        super::native_engine::recover_existing_run(&mut f.repo, &host, "run-one", now).unwrap_err(),
        "team_candidate_reserved_files"
    );
    std::fs::remove_file(path.join(".env")).unwrap();
    std::fs::write(path.join("main.txt"), "changed without an unsettled writer").unwrap();
    assert_eq!(
        super::native_engine::recover_existing_run(&mut f.repo, &host, "run-one", now).unwrap_err(),
        "team_candidate_contents_mismatch"
    );
    assert_eq!(
        serde_json::to_value(f.get()).unwrap(),
        serde_json::to_value(before).unwrap()
    );
}

#[test]
fn native_restart_only_allows_partial_bytes_from_a_previously_sending_unsettled_writer() {
    let (mut f, old, _, _, now, path) = goal_loop(false);
    let original = std::fs::read(path.join("main.txt")).unwrap();
    let claimed = f.tx(|tx| c::claim(tx, &old, "run-one", now)).unwrap();
    let dispatch = claimed.tasks[0].attempts[0].dispatch_id.clone();
    std::fs::write(
        path.join("main.txt"),
        "a pending intent cannot have written",
    )
    .unwrap();
    assert_eq!(
        super::native_engine::recover_existing_run(&mut f.repo, &old, "run-one", now).unwrap_err(),
        "team_candidate_contents_mismatch"
    );
    std::fs::write(path.join("main.txt"), original).unwrap();
    f.tx(|tx| c::begin_send(tx, &old, "run-one", &dispatch, now))
        .unwrap();
    std::fs::write(
        path.join("main.txt"),
        "partial output of a reclaimed writer",
    )
    .unwrap();
    let restarted_at = now + 40_000;
    let current = f
        .tx(|tx| {
            c::acquire(
                tx,
                &c::fixture_strict_permit(),
                "partial-writer-recovery",
                restarted_at,
            )
        })
        .unwrap();
    let recovered =
        super::native_engine::recover_existing_run(&mut f.repo, &current, "run-one", restarted_at)
            .unwrap();
    assert_eq!(recovered.tasks[0].status, TaskStatus::Reconciling);
    assert_eq!(
        recovered.tasks[0].attempts[0].send_status,
        SendStatus::Unknown
    );
    assert!(!recovered.tasks[0].attempts[0].write_settled);
    assert_eq!(recovered.candidate_hash, claimed.candidate_hash);
    assert_ne!(
        super::workspace::scan(&path).unwrap().tree_hash,
        recovered.candidate_hash
    );
    let mut readonly = recovered.clone();
    readonly.tasks[0].definition.required_capabilities = vec![Capability::Verify];
    f.tx(|tx| c::save(tx, &mut readonly, "fixture_readonly_attempt", json!({})))
        .unwrap();
    assert_eq!(
        super::native_engine::recover_existing_run(&mut f.repo, &current, "run-one", restarted_at,)
            .unwrap_err(),
        "team_candidate_contents_mismatch"
    );
}

#[test]
fn native_recertification_requires_current_authorization_and_cannot_reopen_terminal_runs() {
    let mut f = Fixture::new();
    let old = f.started();
    let before = f.get();
    let current = f.host("current-owner", 40_000);
    assert_eq!(
        f.tx(|tx| {
            c::recertify_native(
                tx,
                &old,
                "run-one",
                before.revision,
                &before.candidate_hash,
                40_000,
            )
        })
        .unwrap_err(),
        "team_stale_host"
    );
    assert_eq!(
        f.tx(|tx| {
            c::recertify_native(
                tx,
                &current,
                "run-one",
                before.revision - 1,
                &before.candidate_hash,
                40_000,
            )
        })
        .unwrap_err(),
        "team_revision_conflict"
    );
    for status in [RunStatus::Completed, RunStatus::Cancelled] {
        let mut terminal = f.get();
        terminal.execution_profile_hash = Some("b".repeat(64));
        terminal.delivery_status = if status == RunStatus::Completed {
            "accepted"
        } else {
            "unverified"
        }
        .into();
        terminal.status = status;
        f.tx(|tx| c::save(tx, &mut terminal, "fixture_terminal_profile", json!({})))
            .unwrap();
        assert_eq!(
            f.tx(|tx| {
                c::recertify_native(
                    tx,
                    &current,
                    "run-one",
                    terminal.revision,
                    &terminal.candidate_hash,
                    40_000,
                )
            })
            .unwrap_err(),
            "team_native_recertification_not_allowed"
        );
        assert_eq!(
            serde_json::to_value(
                super::native_engine::recover_existing_run(
                    &mut f.repo,
                    &current,
                    "run-one",
                    40_000,
                )
                .unwrap()
            )
            .unwrap(),
            serde_json::to_value(&terminal).unwrap()
        );
    }
}
