//! Protocol and file fixtures; real model execution is covered separately.
#[path="amendments_tests.rs"]
mod amendments_tests;
use super::*;
use crate::dev_teams::{autonomous, integration};

#[test]
fn integration_preserves_ignored_files_and_applies_additions_deletions_and_directories() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    bind_auto(&mut f);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    let root = f.path.parent().unwrap().join("owned-package");
    let target = root.join("source");
    std::fs::create_dir_all(target.join("lib")).unwrap();
    std::fs::create_dir(target.join("new-empty")).unwrap();
    std::fs::write(target.join("lib/new.cjs"), b"exports.value=42;").unwrap();
    std::fs::create_dir(source(&f).join(".git")).unwrap();
    std::fs::write(source(&f).join(".git/keep"), b"preserve history").unwrap();
    let mut run = f.get();
    run.candidate_hash = super::super::workspace::scan(&target).unwrap().tree_hash;
    f.tx(|tx| c::save(tx, &mut run, "synthetic_integration_candidate", json!({})))
        .unwrap();
    let package = super::super::delivery::Package {
        run_id: run.run_id.clone(),
        candidate_hash: run.candidate_hash.clone(),
        plan_hash: q::fingerprint(&run.plan).unwrap(),
        package_hash: "a".repeat(64),
        path: root.to_string_lossy().into_owned(),
        instructions: "Synthetic file integration fixture".into(),
    };
    integration::apply(&mut f.repo, &run, &package, host.profile_hash()).unwrap();
    assert!(!source(&f).join("main.txt").exists());
    assert!(!source(&f).join("empty").exists());
    assert!(source(&f).join("new-empty").is_dir());
    assert_eq!(
        std::fs::read(source(&f).join("lib/new.cjs")).unwrap(),
        b"exports.value=42;"
    );
    assert_eq!(
        std::fs::read(source(&f).join(".git/keep")).unwrap(),
        b"preserve history"
    );
}

fn bind_auto(f: &mut Fixture) {
    let project = f
        .tx(|tx| super::super::projects::get(tx, "project-one"))
        .unwrap();
    let goal = f
        .tx(|tx| super::super::operator::get_goal(tx, "goal-loop"))
        .unwrap();
    let intake = autonomous::Intake {
        version: 1,
        goal_id: goal.goal_id,
        session_id: "conversation-one".into(),
        source_path: project.source_path,
        requirement: goal.requirement,
        completion_policy: "automated-v1".into(),
    };
    f.repo.connection.execute("INSERT INTO dev_team_autonomous(operation_id,fingerprint,goal_id,session_id,body) VALUES('fixture-bind','fixture','goal-loop','conversation-one',?1)",[serde_json::to_string(&intake).unwrap()]).unwrap();
}
fn source(f: &Fixture) -> PathBuf {
    f.path.parent().unwrap().join("input-project")
}
fn auto_request(f: &Fixture, op: &str, session: &str) -> Request {
    let import = import_request(f);
    let Request::ImportProject { source_path, .. } = import else {
        unreachable!()
    };
    Request::SubmitAutonomousGoal {
        operation_id: op.into(),
        session_id: session.into(),
        source_path,
        requirement: "修复 main.txt，保持已有文件。".into(),
    }
}
#[test]
fn intake_prepares_and_queues_once_without_manual_configuration_or_models() {
    let mut f = Fixture::new();
    let request = auto_request(&f, "one-intent", "chat-one");
    let initial = f.repo.execute(request.clone()).unwrap();
    assert_eq!(initial["completionPolicy"], "automated-v1");
    assert_eq!(initial["execution"]["status"], "queued");
    assert_eq!(initial["execution"]["modelCalls"], 0);
    assert_eq!(
        initial["execution"]["team"]["members"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(f.repo.execute(request.clone()).unwrap(), initial);
    // A transport retry still works if the input directory has since disappeared.
    std::fs::rename(source(&f), f.path.parent().unwrap().join("moved-input")).unwrap();
    assert_eq!(f.repo.execute(request).unwrap(), initial);
    assert_eq!(
        f.repo
            .connection
            .query_row("SELECT COUNT(*) FROM dev_team_goal_execution", [], |r| r
                .get::<_, u32>(0))
            .unwrap(),
        1
    );
    let other = f
        .repo
        .execute(Request::GetAutonomousGoals {
            session_id: "chat-two".into(),
        })
        .unwrap();
    assert!(other["goals"].as_array().unwrap().is_empty());
    let owned = f
        .repo
        .execute(Request::GetAutonomousGoals {
            session_id: "chat-one".into(),
        })
        .unwrap();
    assert_eq!(owned["goals"].as_array().unwrap().len(), 1);
}
#[test]
fn intake_rejects_reused_identity_and_frozen_goal_edits() {
    let mut f = Fixture::new();
    let request = auto_request(&f, "intent", "chat-one");
    let first = f.repo.execute(request.clone()).unwrap();
    let mut different = request;
    if let Request::SubmitAutonomousGoal { requirement, .. } = &mut different {
        *requirement = "different".into();
    }
    assert_eq!(
        f.repo.execute(different).unwrap_err(),
        "team_operation_reused"
    );
    let id = first["goalId"].as_str().unwrap();
    let mut goal = f.tx(|tx| super::super::operator::get_goal(tx, id)).unwrap();
    goal.requirement = "weaker requirement".into();
    assert_eq!(
        f.repo
            .execute(Request::SaveGoal {
                operation_id: "weaken".into(),
                goal
            })
            .unwrap_err(),
        "team_autonomous_goal_frozen"
    );
    assert_eq!(
        f.repo
            .execute(Request::ControlAutonomousGoal {
                operation_id: "wrong-owner".into(),
                session_id: "chat-two".into(),
                goal_id: id.into(),
                control: RunControl::Stop
            })
            .unwrap_err(),
        "team_autonomous_session_mismatch"
    );
}
#[test]
fn durable_projection_deduplicates_messages_after_a_delivery_ack_is_lost() {
    let mut f = Fixture::new();
    let request = auto_request(&f, "project-intent", "chat-one");
    f.repo.execute(request).unwrap();
    let store = crate::store::Store::load(f.path.parent().unwrap().join("chat-store"));
    store.op_upsert_empty_session("chat-one").unwrap();
    autonomous::publish(&mut f.repo, &store).unwrap();
    let messages = store.read(|d| d.sessions.sessions[0].messages.clone());
    assert_eq!(messages.len(), 2);
    f.repo
        .connection
        .execute("UPDATE dev_team_auto_outbox SET delivered=0", [])
        .unwrap();
    autonomous::publish(&mut f.repo, &store).unwrap();
    assert_eq!(
        store.read(|d| d.sessions.sessions[0].messages.clone()),
        messages
    );
}
#[test]
fn automatic_pipeline_integrates_and_verifies_source_without_forging_human_acceptance() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    bind_auto(&mut f);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    assert_eq!(
        super::super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
            .unwrap(),
        super::super::pipeline::Progress::WaitingForUser
    );
    assert_eq!(
        std::fs::read(source(&f).join("main.txt")).unwrap(),
        b"uncommitted input"
    );
    assert_eq!(
        super::super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
            .unwrap(),
        super::super::pipeline::Progress::Delivered
    );
    let run = f.get();
    assert_eq!(run.delivery_status, "automated");
    assert_eq!(worker.integrated_calls, 1);
    assert_eq!(
        std::fs::read(source(&f).join("main.txt")).unwrap(),
        b"native-fixture-round-1"
    );
    let decisions = f
        .repo
        .execute(Request::RunDecisions {
            run_id: "run-one".into(),
        })
        .unwrap();
    assert!(decisions["decisions"].as_array().unwrap().is_empty());
    let p = run.pending_delivery.as_ref().unwrap();
    f.tx(|tx| integration::verify_receipt(tx, &run, &p.package_hash, host.profile_hash()))
        .unwrap();
    assert_eq!(
        f.repo
            .execute(Request::RecordAcceptance {
                operation_id: "fake-manual".into(),
                run_id: "run-one".into(),
                expected_revision: run.revision,
                requirement_id: "AC-01".into(),
                candidate_hash: run.candidate_hash.clone(),
                package_hash: p.package_hash.clone(),
                accepted: true,
                note: "not a business signature".into()
            })
            .unwrap_err(),
        "team_automatic_acceptance_is_technical"
    );
}
#[test]
fn source_conflicts_preserve_user_changes_and_never_complete() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    bind_auto(&mut f);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    super::super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
        .unwrap();
    std::fs::write(
        source(&f).join("main.txt"),
        b"another conversation's change",
    )
    .unwrap();
    assert_eq!(
        super::super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
            .unwrap_err(),
        "team_integration_conflict"
    );
    assert_eq!(
        std::fs::read(source(&f).join("main.txt")).unwrap(),
        b"another conversation's change"
    );
    assert!(!f.get().delivered());
    assert_eq!(worker.integrated_calls, 0);
}
#[test]
fn failed_checks_on_actual_source_restore_baseline_and_queue_rework() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    bind_auto(&mut f);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    super::super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
        .unwrap();
    worker.fail_integrated = true;
    assert_eq!(
        super::super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
            .unwrap(),
        super::super::pipeline::Progress::RepairQueued
    );
    assert_eq!(
        std::fs::read(source(&f).join("main.txt")).unwrap(),
        b"uncommitted input"
    );
    assert!(!f.get().delivered());
    super::super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
        .unwrap();
    assert_eq!(f.get().reworks_used, 1);
}
#[test]
fn integration_journal_recovers_applied_files_but_requires_fresh_verification() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    bind_auto(&mut f);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    super::super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
        .unwrap();
    let run = f.get();
    let proposal = run.pending_delivery.as_ref().unwrap();
    let package =
        super::super::delivery::get_verified(&mut f.repo, "run-one", &proposal.package_hash)
            .unwrap();
    integration::apply(&mut f.repo, &run, &package, host.profile_hash()).unwrap();
    assert_eq!(
        f.tx(|tx| integration::verify_receipt(
            tx,
            &run,
            &package.package_hash,
            host.profile_hash()
        ))
        .unwrap_err(),
        "team_integration_verification_required"
    );
    let again = integration::apply(&mut f.repo, &run, &package, host.profile_hash()).unwrap();
    assert_eq!(
        super::super::workspace::scan(&again).unwrap().tree_hash,
        run.candidate_hash
    );
    assert_eq!(
        super::super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
            .unwrap(),
        super::super::pipeline::Progress::Delivered
    );
}
#[test]
fn an_automatic_goal_cannot_finalize_with_clean_package_evidence_alone() {
    let (mut f, host, mut native, mut worker, now, path) = goal_loop(true);
    bind_auto(&mut f);
    simulate_round(&mut f, &host, &mut native, &mut worker, now, &path);
    super::super::pipeline::tick(&mut f.repo, &host, "run-one", &mut native, &mut worker, now)
        .unwrap();
    let run = f.get();
    let p = run.pending_delivery.as_ref().unwrap();
    let raw = f
        .tx(|tx| c::evidence(tx, "run-one", &p.evidence_id))
        .unwrap();
    let checks: Vec<q::CheckEvidence> = serde_json::from_value(raw["checks"].clone()).unwrap();
    let review: q::ReviewEvidence = serde_json::from_value(raw["review"].clone()).unwrap();
    let delivery: q::DeliveryEvidence = serde_json::from_value(raw["delivery"].clone()).unwrap();
    let verified =
        super::super::delivery::verified_host(&mut f.repo, &host, "run-one", &p.package_hash)
            .unwrap();
    assert_eq!(
        f.tx(|tx| c::finalize(
            tx,
            &verified,
            "run-one",
            &run.candidate_hash,
            &checks,
            &review,
            &delivery,
            now
        ))
        .unwrap_err(),
        "team_integration_verification_required"
    );
    assert_eq!(
        std::fs::read(source(&f).join("main.txt")).unwrap(),
        b"uncommitted input"
    );
}
