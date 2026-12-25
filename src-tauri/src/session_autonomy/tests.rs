use super::*;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Barrier,
    },
};
const OWNER: GoalOwner<'static> = GoalOwner { account_id: "account", user_id: Some("user-a") };
static SEQ: AtomicU64 = AtomicU64::new(0);
#[test]
fn inbox_pages_current_notices_and_resets_an_acknowledged_cursor(){
    let f=Fixture::new();let mut r=f.repo();
    for n in 0..51{let id=format!("inbox-{n}");let g=Goal::new(&id,"account",&format!("thread-{n}"),"needs review").unwrap();r.create(&format!("create-{n}"),&g).unwrap();let g=r.set_mode(&id,0,Mode::Unattended).unwrap();r.transition(&id,g.generation,Phase::Ready).unwrap();r.transition(&id,g.generation,Phase::Running).unwrap();r.transition(&id,g.generation,Phase::NeedsInput).unwrap();}
    let first=r.inbox("").unwrap();assert_eq!(first["total"],51);assert_eq!(first["rows"].as_array().unwrap().len(),50);let cursor=first["nextCursor"].as_str().unwrap();
    let second=r.inbox(cursor).unwrap();assert_eq!(second["rows"].as_array().unwrap().len(),1);assert!(!first["rows"].as_array().unwrap().iter().any(|v|v["notice"]["id"]==second["rows"][0]["notice"]["id"]));
    let last=first["rows"].as_array().unwrap().last().unwrap();r.acknowledge_notice(last["goal"]["id"].as_str().unwrap(),cursor).unwrap();let reset=r.inbox(cursor).unwrap();assert_eq!(reset["resetRequired"],true);assert_eq!(reset["total"],50);
}
#[test]
fn recurring_schedule_stops_before_unsupported_civil_time(){
    let f=Fixture::new();let mut r=f.repo();let draft=scheduled_fixture(&f,"end-of-time",Some(MAX_SCHEDULE_TIME_MS),Some(60_000),false);r.save_schedule("save-last-date",0,&draft).unwrap();
    assert_eq!(r.start_due_schedules(MAX_SCHEDULE_TIME_MS, OWNER, |_| true).unwrap().len(),1);let value=r.schedules().unwrap().pop().unwrap();assert_eq!(value.run_count,1);assert!(!value.enabled);assert!(value.next_run_at_ms.is_none());assert!(value.interval_ms.is_none());value.validate().unwrap();assert!(r.start_due_schedules(MAX_SCHEDULE_TIME_MS, OWNER, |_| true).unwrap().is_empty());
}
#[test]
fn schema_four_upgrade_preserves_a_consistent_wal_backup_and_legacy_behavior(){
    let f=Fixture::new();let mut repo=f.repo();let goal=Goal::new("old-goal","account","old-thread","legacy input").unwrap();repo.create("old-create",&goal).unwrap();drop(repo);
    let old=rusqlite::Connection::open(f.0.join("session_autonomy.db")).unwrap();old.execute_batch("PRAGMA user_version=3;PRAGMA wal_autocheckpoint=0;").unwrap();old.execute("INSERT INTO globals VALUES('wal-only','{\"present\":true}')",[]).unwrap();
    let upgraded=f.repo();assert_eq!(upgraded.get(&goal.id).unwrap(),goal);assert!(!upgraded.needs_acceptance_plan(&goal.id).unwrap());
    let backups=std::fs::read_dir(&f.0).unwrap().map(|e|e.unwrap().path()).filter(|p|p.file_name().unwrap().to_string_lossy().starts_with("session-autonomy-backup-v3-")).collect::<Vec<_>>();assert_eq!(backups.len(),1);
    let copy=rusqlite::Connection::open(&backups[0]).unwrap();assert_eq!(copy.query_row("PRAGMA user_version",[],|r|r.get::<_,i64>(0)).unwrap(),3);assert_eq!(copy.query_row("SELECT body FROM globals WHERE key='wal-only'",[],|r|r.get::<_,String>(0)).unwrap(),"{\"present\":true}");assert_eq!(copy.query_row("SELECT count(*) FROM goals",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    drop(copy);drop(upgraded);drop(old);
}
#[test]
fn visual_snapshots_are_owned_immutable_and_separate_from_acceptance(){
    use base64::{Engine,engine::general_purpose::STANDARD};
    let f=Fixture::new();let mut r=f.repo();let binding=scheduled_fixture(&f,"visual",Some(1),None,false).binding;
    let goal=Goal::new("visual-goal","account","scheduled-thread","verify page").unwrap();r.enroll("enroll-visual",&goal,&binding).unwrap();
    let png=STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aL1sAAAAASUVORK5CYII=").unwrap();
    std::fs::write(PathBuf::from(&binding.workspace).join("page.png"),&png).unwrap();
    let first=r.capture_visual(&f.0,&goal.id,"page.png","baseline","report-one").unwrap();assert_eq!(first["width"],1);assert_eq!(r.get(&goal.id).unwrap().phase,Phase::Paused);
    let again=r.capture_visual(&f.0,&goal.id,"page.png","baseline","report-one").unwrap();assert_eq!(again["id"],first["id"]);assert_eq!(r.visuals(&goal.id).unwrap().as_array().unwrap().len(),1);
    std::fs::write(PathBuf::from(&binding.workspace).join("page.png"),"not a PNG").unwrap();assert!(r.capture_visual(&f.0,&goal.id,"page.png","changed","report-two").is_err());assert!(r.capture_visual(&f.0,&goal.id,"../outside.png","escape","report-three").is_err());
    assert_eq!(r.visual_image(&f.0,&goal.id,first["id"].as_str().unwrap()).unwrap()["base64"],STANDARD.encode(&png));
    std::fs::write(f.0.join("visual-checkpoints").join(format!("{}.png",first["sha256"].as_str().unwrap())),"tampered").unwrap();assert!(r.visual_image(&f.0,&goal.id,first["id"].as_str().unwrap()).is_err());
}
#[test]
fn native_usage_is_identity_bound_and_thread_totals_are_not_counted_twice(){
    let f=Fixture::new();let mut r=f.repo();let binding=scheduled_fixture(&f,"usage",Some(1),None,false).binding;let goal=Goal::new("usage-goal","account","scheduled-thread","implement").unwrap();r.enroll("enroll-usage",&goal,&binding).unwrap();
    let mut state=ExecutionState::default();state.last_turn_id="owned-turn".into();r.save_runtime(&goal.id,goal.generation,&state).unwrap();
    let usage=serde_json::json!({"total":{"totalTokens":1200,"inputTokens":1000,"cachedInputTokens":600,"outputTokens":200,"reasoningOutputTokens":100},"last":{"totalTokens":300,"inputTokens":200,"cachedInputTokens":0,"outputTokens":100,"reasoningOutputTokens":30}});
    assert!(r.record_native_usage(&goal.id,"other-thread","owned-turn",&usage).is_err());assert!(r.record_native_usage(&goal.id,&goal.thread_id,"old-turn",&usage).is_err());
    r.record_native_usage(&goal.id,&goal.thread_id,"owned-turn",&usage).unwrap();r.record_native_usage(&goal.id,&goal.thread_id,"owned-turn",&usage).unwrap();
    let value=r.analysis().unwrap();assert_eq!(value["billing"]["tokens"]["totalTokens"],1200);assert_eq!(value["billing"]["threads"],1);assert!(value["billing"]["apiCost"].is_null());assert_eq!(value["billing"]["tokenScope"],"thread_lifetime_latest");
}
fn scheduled_fixture(f:&Fixture,id:&str,next:Option<i64>,interval:Option<i64>,events:bool)->ScheduledGoal{
    let workspace=f.0.join("scheduled-project");std::fs::create_dir_all(&workspace).unwrap();
    ScheduledGoal{id:id.into(),revision:0,title:"Check project".into(),requirement:"Verify behavior and repair failures".into(),account_id:"account".into(),user_id:Some("user-a".into()),thread_id:"scheduled-thread".into(),binding:Binding{session_id:"scheduled-session".into(),workspace:workspace.to_string_lossy().into_owned(),permissions:serde_json::Value::Null,model_options:serde_json::Value::Null,original_transport:"silent".into(),shared_resources:vec![],outputs:vec![],checks:vec![],artifacts:vec![]},enabled:true,archived:false,next_run_at_ms:next,interval_ms:interval,event_enabled:events,pending_events:vec![],run_count:0,missed_runs:0,last_goal_id:None,state:"scheduled".into()}
}
#[test]
fn mixed_session_list_blocks_active_targets_and_enabled_schedules() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let draft = scheduled_fixture(&fixture, "periodic", Some(10_000), Some(60_000), false);
    let schedule = repo.save_schedule("schedule-create", 0, &draft).unwrap();
    let ids = std::collections::BTreeSet::from(["scheduled-session"]);
    assert_eq!(repo.removal_blockers(&ids, Some(OWNER), true).unwrap()[0].1, "schedule");
    let hidden = &repo.removal_blockers(&ids, None, true).unwrap()[0];
    assert_eq!((hidden.1, hidden.2.as_str(), hidden.3.as_str()), ("account", "", "其他账号的执行或规则"));
    repo.control_schedule("disable", &schedule.id, schedule.revision, false, false).unwrap();
    assert!(repo.removal_blockers(&ids, Some(OWNER), true).unwrap().is_empty());
    let mut goal = Goal::new("goal", "account", "scheduled-thread", "Check project").unwrap();
    goal.user_id = Some("user-a".into());
    let goal = repo.enroll("goal-create", &goal, &draft.binding).unwrap();
    assert_eq!(repo.removal_blockers(&ids, Some(OWNER), true).unwrap()[0].1, "automation");
    let foreign = GoalOwner { user_id: Some("user-b"), ..OWNER };
    let hidden = &repo.removal_blockers(&ids, Some(foreign), true).unwrap()[0];
    assert_eq!((hidden.1, hidden.2.as_str(), hidden.3.as_str()), ("account", "", "其他账号的执行或规则"));
    repo.transition(&goal.id, goal.generation, Phase::Cancelled).unwrap();
    assert!(repo.removal_blockers(&ids, Some(OWNER), true).unwrap().is_empty());
}

#[test]
fn local_recycle_allows_parked_legacy_goals_after_delivery_and_claims_settle() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let paused = Goal::new("paused", "account", "paused-thread", "Historical requirement").unwrap();
    repo.create("create-paused", &paused).unwrap();
    let ids = std::collections::BTreeSet::from(["paused-thread"]);
    assert!(repo.removal_blockers(&ids, None, true).unwrap().is_empty());
    assert_eq!(repo.removal_blockers(&ids, Some(OWNER), false).unwrap()[0].1, "legacy");
    assert_eq!(repo.get(&paused.id).unwrap(), paused);

    let goal = ready(&mut repo);
    repo.prepare(&goal.id, goal.generation, "lease", "old-round", "work").unwrap();
    repo.mark_sending("old-round").unwrap();
    repo.settle("old-round", DeliveryState::Accepted).unwrap();
    let off = repo.set_mode(&goal.id, goal.control_revision, Mode::Off).unwrap();
    let parked = repo.require_attention(&goal.id, off.generation, "Historical delivery").unwrap();
    let ids = std::collections::BTreeSet::from(["thread"]);
    repo.release(&goal.id, "lease", true).unwrap();
    assert_eq!(repo.removal_blockers(&ids, None, true).unwrap()[0].1, "legacy");

    repo.settle("old-round", DeliveryState::Finished).unwrap();
    let mut observation = ExecutionState { native_active: true, ..Default::default() };
    repo.save_runtime(&goal.id, parked.generation, &observation).unwrap();
    assert!(repo.removal_blockers(&ids, None, true).unwrap().is_empty());
    assert_eq!(repo.get(&goal.id).unwrap(), parked);
    assert_eq!(repo.intents_for(&goal.id).unwrap()[0].state, DeliveryState::Finished);

    repo.acquire(&goal.id, "recovered-lease", parked.generation, &[Resource::named("writer").unwrap()]).unwrap();
    assert_eq!(repo.removal_blockers(&ids, None, true).unwrap()[0].1, "legacy");
    repo.release(&goal.id, "recovered-lease", true).unwrap();
    observation.stop_requested = true;
    repo.save_runtime(&goal.id, parked.generation, &observation).unwrap();
    assert_eq!(repo.removal_blockers(&ids, None, true).unwrap()[0].1, "legacy");
}

#[test]
fn schedule_history_is_captured_once_after_validation_and_revision_checks() {
    let f = Fixture::new();
    let mut repo = f.repo();
    let draft = scheduled_fixture(&f, "scheduled-history", Some(10_000), None, false);
    let mut invalid = draft.clone();
    invalid.interval_ms = Some(1);
    let forbidden = || panic!("invalid, stale or replayed requests must not capture history");
    assert!(repo.save_schedule_with_artifacts("save-invalid", 0, &invalid, forbidden).is_err());
    assert!(repo.save_schedule_with_artifacts("save-stale", 1, &draft, forbidden).is_err());
    assert!(repo.schedules().unwrap().is_empty());

    // A failed local capture cannot partially register the schedule or consume
    // the request ID. Retrying once capture is available is safe.
    assert!(repo.save_schedule_with_artifacts("save", 0, &draft, || Err("fixture_file_error".into())).is_err());
    assert!(repo.schedules().unwrap().is_empty());
    let input = f.0.join("schedule-input.json");
    std::fs::write(&input, b"original input").unwrap();
    let saved = repo.save_schedule_with_artifacts("save", 0, &draft, || {
        Ok(vec![capture_artifact(&f.0, &input, "original input")?])
    }).unwrap();
    assert_eq!(saved.binding.artifacts.len(), 1);
    verify_artifacts(&f.0, &saved.binding.artifacts).unwrap();
    std::fs::write(&input, b"changed conversation").unwrap();
    assert_eq!(repo.save_schedule_with_artifacts("save", 0, &draft, forbidden).unwrap(), saved);
    assert!(repo.save_schedule_with_artifacts("edit-stale", 0, &draft, forbidden).is_err());
    let mut switched = draft.clone();
    switched.thread_id = "other-thread".into();
    assert!(repo.save_schedule_with_artifacts("edit-switched", 1, &switched, forbidden).is_err());
    assert_eq!(repo.schedules().unwrap(), vec![saved]);
}

#[test]
fn schedule_enable_replay_survives_missing_binding_after_restart() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let mut draft = scheduled_fixture(&fixture, "enable-replay", Some(10_000), None, false);
    draft.enabled = false;
    let saved = repo.save_schedule("save", 0, &draft).unwrap();
    let enabled = repo.control_schedule_with_binding_check(
        "enable", &saved.id, saved.revision, true, false, |schedule| {
            assert_eq!(schedule, &saved);
            Ok(())
        },
    ).unwrap();
    assert!(enabled.enabled);
    drop(repo);

    let mut repo = fixture.repo();
    assert_eq!(repo.control_schedule_with_binding_check(
        "enable", &saved.id, saved.revision, true, false,
        |_| panic!("committed replay must not revalidate a live binding"),
    ).unwrap(), enabled);
    assert_eq!(repo.control_schedule_with_binding_check(
        "enable", &saved.id, saved.revision, false, false, |_| Ok(()),
    ).unwrap_err(), "autonomy_operation_conflict");
    assert_eq!(repo.control_schedule_with_binding_check(
        "fresh", &saved.id, enabled.revision, true, false,
        |_| Err("fixture_binding_unavailable".into()),
    ).unwrap_err(), "fixture_binding_unavailable");
    assert!(!repo.has_operation("fresh").unwrap());
    assert_eq!(repo.schedules().unwrap(), vec![enabled]);
}

#[test]
fn schedule_time_restart_and_busy_session_never_duplicate_a_goal(){
    let f=Fixture::new();let mut r=f.repo();let draft=scheduled_fixture(&f,"periodic",Some(10_000),Some(60_000),false);
    let saved=r.save_schedule("save",0,&draft).unwrap();assert_eq!(r.save_schedule("save",0,&draft).unwrap(),saved);
    assert!(r.save_schedule("stale",0,&draft).is_err());assert!(r.start_due_schedules(9999, OWNER, |_| true).unwrap().is_empty());
    assert!(r.start_due_schedules(10_000, GoalOwner {user_id:Some("user-b"),..OWNER}, |_| true).unwrap().is_empty());
    assert!(r.start_due_schedules(10_000, OWNER, |_| false).unwrap().is_empty());
    assert_eq!(r.schedules().unwrap()[0].run_count, 0);
    assert_eq!(r.start_due_schedules(10_000, OWNER, |_| true).unwrap(),vec!["scheduled-session"]);let first=r.list().unwrap().pop().unwrap();assert_eq!(first.max_rounds,100);assert_eq!(first.rounds_used,0);assert!(r.needs_acceptance_plan(&first.id).unwrap());
    drop(r);let mut r=f.repo();assert!(r.start_due_schedules(70_000, OWNER, |_| true).unwrap().is_empty());assert_eq!(r.list().unwrap().len(),1);assert_eq!(r.schedules().unwrap()[0].state,"waiting_previous");
    r.transition(&first.id,first.generation,Phase::Cancelled).unwrap();assert_eq!(r.start_due_schedules(190_000, OWNER, |_| true).unwrap().len(),1);
    let schedule=r.schedules().unwrap().pop().unwrap();assert_eq!(schedule.run_count,2);assert_eq!(schedule.missed_runs,2);assert_eq!(schedule.next_run_at_ms,Some(250_000));assert_eq!(r.list().unwrap().len(),2);
    assert!(r.start_due_schedules(0, OWNER, |_| true).unwrap().is_empty(),"clock rollback does not replay a completed trigger");
}
#[test]
fn schedule_events_are_durable_bounded_and_disable_only_future_runs(){
    let f=Fixture::new();let mut r=f.repo();r.save_schedule("save",0,&scheduled_fixture(&f,"events",None,None,true)).unwrap();
    assert!(r.trigger_schedule("events","issue:1").unwrap());assert!(!r.trigger_schedule("events","issue:1").unwrap());
    r.start_due_schedules(0, OWNER, |_| true).unwrap();let goal=r.list().unwrap().pop().unwrap();
    let disabled=r.control_schedule("disable","events",1,false,false).unwrap();assert_eq!(disabled.revision,2);assert_eq!(r.get(&goal.id).unwrap().phase,Phase::Attaching);
    assert_eq!(r.control_schedule("disable","events",1,false,false).unwrap(),disabled);assert!(r.trigger_schedule("events","issue:2").is_err());
    assert!(!r.trigger_schedule("events","issue:1").unwrap(), "retry still acknowledges an earlier receipt after disable");
    let enabled=r.control_schedule("enable","events",2,true,false).unwrap();assert_eq!(enabled.revision,3);
    for n in 0..64{assert!(r.trigger_schedule("events",&format!("queued:{n}")).unwrap());}
    assert!(r.trigger_schedule("events","overflow").is_err());assert!(!r.trigger_schedule("events","queued:1").unwrap());
    drop(r);let r=f.repo();assert_eq!(r.schedules().unwrap()[0].pending_events.len(),64);assert_eq!(r.list().unwrap().len(),1);
}
#[test]
fn disabling_event_trigger_does_not_launch_or_consume_old_events_on_reopen() {
    let f = Fixture::new();
    let mut r = f.repo();
    let mut draft = scheduled_fixture(&f, "event-and-clock", Some(60_000), Some(60_000), true);
    let saved = r.save_schedule("save", 0, &draft).unwrap();
    assert!(r.trigger_schedule(&draft.id, "issue:1").unwrap());
    draft.event_enabled = false;
    let edited = r.save_schedule("only-time", saved.revision, &draft).unwrap();
    assert_eq!(edited.pending_events.len(), 1);
    assert!(r.trigger_schedule(&draft.id, "new-event").is_err());
    assert!(!r.trigger_schedule(&draft.id, "issue:1").unwrap());
    drop(r);

    let mut r = f.repo();
    assert!(!r.has_due_schedule(59_999).unwrap());
    assert!(r.start_due_schedules(59_999, OWNER, |_| true).unwrap().is_empty());
    assert!(r.has_due_schedule(60_000).unwrap());
    assert_eq!(r.start_due_schedules(60_000, OWNER, |_| true).unwrap(), vec!["scheduled-session"]);
    let after_clock = r.schedules().unwrap().pop().unwrap();
    assert_eq!(after_clock.pending_events, edited.pending_events);
    assert_eq!(after_clock.next_run_at_ms, Some(120_000));
}

#[test]
fn due_schedules_share_one_session_fairly_across_restart() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    for id in ["first", "second"] {
        let draft = scheduled_fixture(&fixture, id, Some(60_000), Some(60_000), false);
        repo.save_schedule(&format!("save-{id}"), 0, &draft).unwrap();
    }
    drop(repo);

    for (now, expected, first_runs, second_runs) in [
        (60_000, "first", 1, 0),
        (120_000, "second", 1, 1),
        (180_000, "first", 2, 1),
        (240_000, "second", 2, 2),
    ] {
        let mut repo = fixture.repo();
        assert_eq!(repo.start_due_schedules(now, OWNER, |_| true).unwrap(), vec!["scheduled-session"]);
        let rows = repo.schedules().unwrap();
        assert_eq!((rows[0].run_count, rows[1].run_count), (first_runs, second_runs));
        let winner = rows.iter().find(|row| row.id == expected).unwrap();
        let goal = repo.get(winner.last_goal_id.as_deref().unwrap()).unwrap();
        assert_eq!(goal.phase, Phase::Attaching);
        repo.transition(&goal.id, goal.generation, Phase::Cancelled).unwrap();
    }
}

#[test]
fn simultaneous_schedule_triggers_alternate_across_restarts_with_a_steady_queue() {
    let f = Fixture::new();
    let mut repo = f.repo();
    let draft = scheduled_fixture(&f, "mixed-triggers", Some(60_000), Some(60_000), true);
    repo.save_schedule("save", 0, &draft).unwrap();
    repo.trigger_schedule(&draft.id, "queued-first").unwrap();
    drop(repo);
    for (n, expected_next, expected_pending) in [
        (1, 120_000, 2), (2, 120_000, 2), (3, 240_000, 3), (4, 240_000, 3),
    ] {
        let mut repo = f.repo();
        assert!(repo.trigger_schedule(&draft.id, &format!("event-{n}")).unwrap());
        assert_eq!(repo.start_due_schedules(n * 60_000, OWNER, |_| true).unwrap(), vec!["scheduled-session"]);
        let schedule = repo.schedules().unwrap().pop().unwrap();
        assert_eq!(schedule.next_run_at_ms, Some(expected_next));
        assert_eq!(schedule.pending_events.len(), expected_pending);
        let goal = repo.get(schedule.last_goal_id.as_deref().unwrap()).unwrap();
        repo.transition(&goal.id, goal.generation, Phase::Cancelled).unwrap();
    }
}

#[test]
fn schedule_due_claim_is_atomic_between_two_hosts(){
    let f=Fixture::new();let mut r=f.repo();r.save_schedule("save",0,&scheduled_fixture(&f,"once",Some(1),None,false)).unwrap();drop(r);
    let barrier=Arc::new(Barrier::new(2));let mut tasks=vec![];
    for _ in 0..2{let barrier=barrier.clone();let path=f.path();tasks.push(std::thread::spawn(move||{let mut r=Repository::open(&path).unwrap();barrier.wait();r.start_due_schedules(1, OWNER, |_| true).unwrap().len()}));}
    assert_eq!(tasks.into_iter().map(|t|t.join().unwrap()).sum::<usize>(),1);
    let r=f.repo();assert_eq!(r.list().unwrap().len(),1);assert!(!r.schedules().unwrap()[0].enabled);
}
#[test]
fn analysis_uses_durable_work_counters_without_inventing_billing() {
    let f=Fixture::new();let mut r=f.repo();let g=ready(&mut r);
    r.prepare("g",g.generation,"lease","d","work").unwrap();r.mark_sending("d").unwrap();r.settle("d",DeliveryState::Accepted).unwrap();
    r.transition("g",g.generation,Phase::Running).unwrap();r.record_active("g",g.generation,1500).unwrap();r.transition("g",g.generation,Phase::NeedsInput).unwrap();
    r.create("other",&Goal::new("other","account","other-thread","another requirement").unwrap()).unwrap();
    let a=r.analysis().unwrap();assert_eq!(a["totals"]["goals"],2);assert_eq!(a["totals"]["attention"],1);assert_eq!(a["totals"]["roundsUsed"],1);assert_eq!(a["totals"]["activeMs"],1500);
    assert_eq!(a["projects"][0]["phases"]["needs_input"],1);assert_eq!(a["projects"][0]["phases"]["paused"],1);
    assert_eq!(a["billing"]["available"],false);assert!(a["billing"]["apiCost"].is_null());
    drop(r);let mut r=f.repo();assert_eq!(r.analysis().unwrap()["totals"],a["totals"]);
}
#[cfg(windows)]
#[test]
fn acceptance_activation_is_atomic_versioned_and_preserves_budget() {
    let f = Fixture::new();
    let binding = super::acceptance_tests::guarded_fixture(&f.0, "require('node:test')('behavior',()=>require('node:assert/strict').equal(1,2));");
    let logs = f.0.join("logs");
    let mut r=f.repo();let g=Goal::new("g","account","thread","implement validation").unwrap();
    let mut initial=binding.clone();initial.checks.clear();
    r.enroll("enroll",&g,&initial).unwrap();
    let g=r.set_mode("g",0,Mode::Unattended).unwrap();r.transition("g",g.generation,Phase::Ready).unwrap();
    r.acquire("g","lease",g.generation,&[Resource::named("project").unwrap()]).unwrap();
    assert!(r.needs_acceptance_plan("g").unwrap());
    let check=&binding.checks[0];
    let plan=AcceptancePlan{id:"plan".into(),outputs:binding.outputs.clone(),checks:vec![AcceptanceCheck{name:check.name.clone(),argv:check.argv.clone(),protected_inputs:check.protected_inputs.iter().map(|a|a.relative_path.clone()).collect(),timeout_ms:check.timeout_ms}],criteria:vec![AcceptanceCriterion{id:"AC1".into(),description:"observed behavior".into(),check_names:vec![check.name.clone()]}],steps:vec![ExecutionStep{id:"implement".into(),title:"Implement behavior".into(),depends_on:vec![],criterion_ids:vec!["AC1".into()]}]};
    let report=ExecutionReport{protocol_version:2,report_id:"plan-report".into(),goal_id:g.id.clone(),requirement_revision:1,generation:g.generation,step_id:"prepare".into(),status:ReportStatus::ProposedComplete,summary:"prepared".into(),evidence:vec![],acceptance_plan:Some(plan)};
    r.report(&report,&NativeIdentity{account_id:g.account_id.clone(),thread_id:g.thread_id.clone(),turn_id:"turn".into(),tool_call_id:"tool".into()}).unwrap();
    let baseline=snapshot_workspace(PathBuf::from(&binding.workspace).as_path()).unwrap().hash;
    assert!(r.activate_acceptance("g",g.generation,"lease","plan-report",&binding,&baseline,&[]).is_err());
    r.prepare("g",g.generation,"lease","pending","original payload").unwrap();
    r.mark_sending("pending").unwrap();
    r.transition("g",g.generation,Phase::Running).unwrap();r.transition("g",g.generation,Phase::Quiescing).unwrap();r.transition("g",g.generation,Phase::Verifying).unwrap();
    assert!(r.activate_acceptance("g",g.generation,"lease","plan-report",&binding,&baseline,&[]).is_err());
    r.settle("pending",DeliveryState::NotSent).unwrap();
    let outcome=verify_checks(&binding,&logs,&binding.permissions).unwrap();
    let VerificationOutcome::Failed{logs}=outcome else {panic!("baseline must reproduce missing behavior")};
    assert!(r.activate_acceptance("g",g.generation,"wrong-lease","plan-report",&binding,&baseline,&logs).is_err());
    assert!(r.activate_acceptance("g",g.generation,"lease","plan-report",&binding,"outdated baseline",&logs).is_err());
    r.activate_acceptance("g",g.generation,"lease","plan-report",&binding,&baseline,&logs).unwrap();
    r.activate_acceptance("g",g.generation,"lease","plan-report",&binding,&baseline,&logs).unwrap();
    let after=r.get("g").unwrap();assert_eq!(after.phase,Phase::Repair);assert_eq!(after.rounds_used,g.rounds_used);
    assert!(!r.needs_acceptance_plan("g").unwrap());assert_eq!(r.binding("g").unwrap().unwrap(),binding);
    assert!(r.activity("g",0).unwrap()["steps"].as_array().unwrap().iter().any(|s|s["id"]=="implement"&&s["state"]=="pending"));
    drop(r);let mut r=f.repo();assert!(!r.needs_acceptance_plan("g").unwrap());
    r.control_once("amend","g",after.control_revision,ControlAction::Amend{requirement:"new acceptance requirement".into()}).unwrap();assert!(r.needs_acceptance_plan("g").unwrap());
}
#[test]
fn activity_marks_planned_checks_verified_only_from_current_host_completion(){
    for host_verified in [false,true] {
        let f=Fixture::new();let mut r=f.repo();let g=ready(&mut r);
        let plan=AcceptancePlan{id:"projection-plan".into(),outputs:vec![],checks:vec![AcceptanceCheck{name:"behavior".into(),argv:vec!["node".into(),"checks.cjs".into()],protected_inputs:vec!["checks.cjs".into()],timeout_ms:1000}],criteria:vec![AcceptanceCriterion{id:"AC1".into(),description:"observable behavior".into(),check_names:vec!["behavior".into()]}],steps:vec![ExecutionStep{id:"implement".into(),title:"Implement behavior".into(),depends_on:vec![],criterion_ids:vec!["AC1".into()]}]};
        r.set_global("acceptance-plan/g",&serde_json::json!({"requirementRevision":g.requirement_revision,"plan":plan})).unwrap();
        r.report(&ExecutionReport{protocol_version:1,report_id:"reported-done".into(),goal_id:g.id.clone(),requirement_revision:g.requirement_revision,generation:g.generation,step_id:"implement".into(),status:ReportStatus::ProposedComplete,summary:"model says done".into(),evidence:vec![],acceptance_plan:None},&NativeIdentity{account_id:g.account_id.clone(),thread_id:g.thread_id.clone(),turn_id:"turn".into(),tool_call_id:"tool".into()}).unwrap();
        assert_eq!(r.activity("g",0).unwrap()["steps"][0]["state"],"awaiting_verification");
        r.transition("g",g.generation,Phase::Quiescing).unwrap();r.transition("g",g.generation,Phase::Verifying).unwrap();
        let hash="a".repeat(64);
        if host_verified{r.complete("g",g.generation,"lease",&hash).unwrap();}else{r.transition("g",g.generation,Phase::Completed).unwrap();}
        let step=r.activity("g",0).unwrap()["steps"][0].clone();
        assert_eq!(step["reportedState"],"awaiting_verification");
        if host_verified{assert_eq!(step["state"],"verified");assert_eq!(step["source"],"host_verification");assert_eq!(step["verification"]["checkNames"],serde_json::json!(["behavior"]));assert_eq!(step["verification"]["artifactHash"],hash);}else{assert_eq!(step["state"],"awaiting_verification");assert!(step["verification"].is_null());}
    }
}
#[test]
fn activity_pagination_and_requirement_versions_preserve_evidence() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let native = NativeIdentity {
        account_id: g.account_id.clone(),
        thread_id: g.thread_id.clone(),
        turn_id: "turn".into(),
        tool_call_id: "tool".into(),
    };
    for i in 0..230 {
        r.report(
            &ExecutionReport {
                acceptance_plan: None,
                protocol_version: 1,
                report_id: format!("report-{i}"),
                goal_id: g.id.clone(),
                requirement_revision: g.requirement_revision,
                generation: g.generation,
                step_id: format!("step-{i}"),
                status: ReportStatus::ProposedComplete,
                summary: format!("Result {i}"),
                evidence: vec![],
            },
            &native,
        )
        .unwrap();
    }
    let page = r.activity("g", 0).unwrap();
    assert_eq!(page["events"].as_array().unwrap().len(), 200);
    assert_eq!(page["hasMore"], true);
    assert!(page["steps"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["state"] == "awaiting_verification"));
    let cursor = page["nextCursor"].as_u64().unwrap();
    let last = r.activity("g", cursor).unwrap();
    assert_eq!(last["hasMore"], false);
    assert_eq!(last["highWater"], page["highWater"]);
    assert!(last["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["sequence"].as_u64().unwrap() > cursor));
    r.control_once(
        "amend-activity",
        "g",
        g.control_revision,
        ControlAction::Amend {
            requirement: "updated requirement".into(),
        },
    )
    .unwrap();
    assert!(r.activity("g", 0).unwrap()["steps"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(r.activity("another-goal", 0).is_err());
}
#[test]
fn activity_notice_acknowledgement_is_scoped_idempotent_and_durable() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.transition("g", g.generation, Phase::NeedsInput).unwrap();
    let n = r.pending_notices(0).unwrap().pop().unwrap();
    let id = n["id"].as_str().unwrap().to_owned();
    assert!(r.acknowledge_notice("g", "concurrency").is_err());
    assert!(r.acknowledge_notice("other-goal", &id).is_err());
    r.acknowledge_notice("g", &id).unwrap();
    r.acknowledge_notice("g", &id).unwrap();
    drop(r);
    let mut r = f.repo();
    assert_eq!(
        r.activity("g", 0).unwrap()["notices"][0]["acknowledged"],
        true
    );
    assert!(r.pending_notices(500_000).unwrap().is_empty());
    r.set_mode("g", g.control_revision, Mode::Unattended)
        .unwrap();
    assert!(r.acknowledge_notice("g", &id).is_err());
}
#[test]
fn durable_attention_retries_after_restart_and_rejects_stale_attempt() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.transition("g", g.generation, Phase::NeedsInput).unwrap();
    let notice = r.pending_notices(100).unwrap().pop().unwrap();
    let id = notice["id"].as_str().unwrap().to_owned();
    assert!(r.pending_notices(101).unwrap().is_empty());
    drop(r);
    let mut r = f.repo();
    let retry = r.pending_notices(60_100).unwrap().pop().unwrap();
    assert_eq!(retry["attempts"], 2);
    assert!(r.finish_notice(&id, 1, 60_100, None, false).is_err());
    r.finish_notice(&id, 2, 60_100, Some("offline"), false)
        .unwrap();
    assert!(r.pending_notices(60_101).unwrap().is_empty());
    let next = r.pending_notices(68_100).unwrap().pop().unwrap();
    r.finish_notice(&id, next["attempts"].as_u64().unwrap(), 68_100, None, true)
        .unwrap();
    assert_eq!(r.pending_notices(1_000_000).unwrap().len(),1,"mobile enqueue is not provider acceptance");
    let activity = r.activity("g", 0).unwrap();
    assert_eq!(activity["notices"][0]["desktopStatus"], "accepted");
    assert_ne!(activity["notices"][0]["mobileStatus"], "delivered");
}

fn mobile_notice_target(binding: char, recipient: char) -> MobileNoticeTarget {
    MobileNoticeTarget {
        binding_key: binding.to_string().repeat(64),
        recipient_key: recipient.to_string().repeat(64),
    }
}

#[test]
fn durable_mobile_notice_retries_only_failed_subscription_and_replaces_identity() {
    let f=Fixture::new();let mut r=f.repo();let g=ready(&mut r);
    r.transition("g",g.generation,Phase::NeedsInput).unwrap();
    let n=r.pending_notices(0).unwrap().pop().unwrap();let id=n["id"].as_str().unwrap();
    let phone_a = mobile_notice_target('a', '1');
    let phone_b = mobile_notice_target('b', '2');
    let phone_c = mobile_notice_target('c', '3');
    let rebound_a = mobile_notice_target('d', '1');
    let a = &phone_a.binding_key;
    let b = &phone_b.binding_key;
    let c = &phone_c.binding_key;
    assert_eq!(r.mobile_notice_targets(id,1,&[phone_a.clone(),phone_b.clone()]).unwrap().len(),2);
    r.finish_mobile_notice(id,1,&a,"accepted").unwrap();r.finish_mobile_notice(id,1,&b,"retrying").unwrap();
    r.mark_notice_displayed(id, a, 1).unwrap();
    r.finish_notice(id,1,0,None,false).unwrap();drop(r);let mut r=f.repo();
    let retry=r.pending_notices(4000).unwrap().pop().unwrap();let attempt=retry["attempts"].as_u64().unwrap();
    assert_eq!(r.mobile_notice_targets(id,attempt,&[rebound_a.clone(),phone_b.clone()]).unwrap(),vec![b.clone()]);
    assert_eq!(r.mobile_notice_targets(id,attempt,&[rebound_a.clone(),phone_c.clone()]).unwrap(),vec![c.clone()]);
    assert!(r.finish_mobile_notice(id,attempt,&b,"accepted").is_err());
    r.finish_mobile_notice(id,attempt,&c,"accepted").unwrap();r.finish_notice(id,attempt,4000,None,false).unwrap();
    assert!(r.mark_notice_displayed(id,&b,5000).is_err());
    assert!(r.mark_notice_displayed(id, &rebound_a.binding_key, 5000).is_err());
    r.mark_notice_displayed(id,&c,5000).unwrap();
    r.finish_mobile_notice(id,attempt,&c,"accepted").unwrap();
    assert!(r.pending_notices(1_000_000).unwrap().is_empty());
    assert_eq!(r.activity("g",0).unwrap()["notices"][0]["mobileStatus"],"displayed");
    assert!(r.notice_is_current(id,attempt).unwrap());
    r.acknowledge_notice("g",id).unwrap();assert!(!r.notice_is_current(id,attempt).unwrap());
}
#[test]
fn durable_mobile_notice_does_not_replay_after_account_switch() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let goal = ready(&mut repo);
    repo.transition("g", goal.generation, Phase::NeedsInput).unwrap();
    let notice = repo.pending_notices(0).unwrap().pop().unwrap();
    let id = notice["id"].as_str().unwrap();
    let original = mobile_notice_target('a', '1');
    let rebound = mobile_notice_target('b', '1');
    let other_phone = mobile_notice_target('c', '2');
    assert_eq!(repo.mobile_notice_targets(id, 1, &[original.clone()]).unwrap(), vec![original.binding_key.clone()]);
    repo.finish_mobile_notice(id, 1, &original.binding_key, "accepted").unwrap();
    repo.finish_notice(id, 1, 0, None, false).unwrap();
    drop(repo);

    let mut repo = fixture.repo();
    repo.wake_mobile_notices(100, &rebound).unwrap();
    assert!(repo.pending_notices(100).unwrap().is_empty(), "account rebind reopened a delivered notice");
    assert_eq!(repo.activity("g", 0).unwrap()["notices"][0]["mobileStatus"], "accepted");

    repo.wake_mobile_notices(200, &other_phone).unwrap();
    let attempt = repo.pending_notices(200).unwrap().pop().unwrap()["attempts"].as_u64().unwrap();
    assert_eq!(repo.mobile_notice_targets(id, attempt, &[rebound, other_phone.clone()]).unwrap(), vec![other_phone.binding_key]);
}

#[test]
fn durable_mobile_notice_legacy_delivery_is_preserved_across_rebind() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let goal = ready(&mut repo);
    repo.transition("g", goal.generation, Phase::NeedsInput).unwrap();
    let notice = repo.pending_notices(0).unwrap().pop().unwrap();
    let id = notice["id"].as_str().unwrap();
    let original = mobile_notice_target('a', '1');
    repo.mobile_notice_targets(id, 1, std::slice::from_ref(&original)).unwrap();
    repo.finish_mobile_notice(id, 1, &original.binding_key, "accepted").unwrap();
    repo.mark_notice_displayed(id, &original.binding_key, 5).unwrap();
    repo.finish_notice(id, 1, 0, Some("desktop retry"), false).unwrap();
    let mut saved = repo.global(id).unwrap().unwrap();
    saved["mobileDeliveries"][&original.binding_key].as_object_mut().unwrap().remove("recipientKey");
    repo.set_global(id, &saved).unwrap();

    let rebound = mobile_notice_target('b', '1');
    repo.wake_mobile_notices(100, &rebound).unwrap();
    assert!(repo.pending_notices(100).unwrap().is_empty());
    let retry = repo.pending_notices(4000).unwrap().pop().unwrap();
    assert!(repo.mobile_notice_targets(id, retry["attempts"].as_u64().unwrap(), &[rebound]).unwrap().is_empty());
    assert_eq!(repo.global(id).unwrap().unwrap()["mobileStatus"], "displayed");
}

#[test]
fn durable_mobile_notice_no_subscription_and_expiry_are_explicit() {
    let f=Fixture::new();let mut r=f.repo();let g=ready(&mut r);
    r.transition("g",g.generation,Phase::NeedsInput).unwrap();
    let n=r.pending_notices(0).unwrap().pop().unwrap();let id=n["id"].as_str().unwrap();
    assert!(r.mobile_notice_targets(id,1,&[]).unwrap().is_empty());r.finish_notice(id,1,0,None,false).unwrap();
    assert!(r.pending_notices(59_999).unwrap().is_empty());
    let n=r.pending_notices(60_000).unwrap().pop().unwrap();let attempt=n["attempts"].as_u64().unwrap();
    let target = mobile_notice_target('d', '1');
    r.mobile_notice_targets(id,attempt,std::slice::from_ref(&target)).unwrap();
    r.finish_mobile_notice(id,attempt,&target.binding_key,"expired").unwrap();r.finish_notice(id,attempt,60_000,None,false).unwrap();
    assert_eq!(r.activity("g",0).unwrap()["notices"][0]["mobileStatus"],"expired");
    assert!(r.pending_notices(1_000_000).unwrap().is_empty());
}
#[test]
fn activity_cursor_replays_without_inventing_completed_steps() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let a = r.activity("g", 0).unwrap();
    assert!(a["steps"].as_array().unwrap().is_empty());
    let high = a["highWater"].as_u64().unwrap();
    assert_eq!(a["hasMore"], false);
    assert!(r.activity("g", high).unwrap()["events"]
        .as_array()
        .unwrap()
        .is_empty());
    let reset = r.activity("g", u64::MAX).unwrap();
    assert_eq!(reset["resetRequired"], true);
    r.transition("g", g.generation, Phase::NeedsInput).unwrap();
    let blocked = r.activity("g", high).unwrap();
    assert_eq!(blocked["notices"].as_array().unwrap().len(), 1);
    let g = r
        .set_mode("g", g.control_revision, Mode::Unattended)
        .unwrap();
    let _ = g;
    assert!(r.pending_notices(0).unwrap().is_empty());
}
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "linger-autonomy-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> PathBuf {
        self.0.join("session_autonomy.db")
    }
    fn repo(&self) -> Repository {
        Repository::open(&self.path()).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn ready(r: &mut Repository) -> Goal {
    let g = Goal::new("g", "account", "thread", "implement and verify feature").unwrap();
    r.create("op", &g).unwrap();
    let g = r.set_mode("g", 0, Mode::Unattended).unwrap();
    let g = r.transition("g", g.generation, Phase::Ready).unwrap();
    r.acquire(
        "g",
        "lease",
        g.generation,
        &[Resource::named("project").unwrap()],
    )
    .unwrap();
    g
}
#[test]
fn handoff_requires_writer_claim_release_after_pause_or_manual_takeover() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let goal = ready(&mut repo);
    assert!(repo.guard_handoff(&goal.id, &goal.thread_id).unwrap_err().contains("托管中"));
    let paused = repo.control_once("pause", &goal.id, goal.control_revision, ControlAction::Pause).unwrap();
    assert_eq!(paused.phase, Phase::Paused);
    let mut runtime = repo.runtime(&goal.id).unwrap();
    assert!(!runtime.stop_requested);
    assert!(repo.guard_handoff(&goal.id, &goal.thread_id).unwrap_err().contains("仍在收束"));
    runtime.manual_takeover = true;
    runtime.wait_for_manual_turn = true;
    repo.save_runtime(&goal.id, paused.generation, &runtime).unwrap();
    drop(repo);

    let mut repo = fixture.repo();
    assert!(repo.guard_handoff(&goal.id, &goal.thread_id).unwrap_err().contains("仍在收束"));
    let db = rusqlite::Connection::open(fixture.path()).unwrap();
    db.execute_batch("ALTER TABLE claims RENAME TO fixture_claims").unwrap();
    assert!(repo.guard_handoff(&goal.id, &goal.thread_id).is_err());
    db.execute_batch("ALTER TABLE fixture_claims RENAME TO claims").unwrap();
    repo.release(&goal.id, "lease", true).unwrap();
    assert!(repo.guard_handoff(&goal.id, &goal.thread_id).is_ok());
    repo.control_once("stop", &goal.id, paused.control_revision, ControlAction::Stop).unwrap();
    assert!(repo.get(&goal.id).unwrap().phase.terminal());
    assert!(repo.guard_handoff(&goal.id, &goal.thread_id).is_ok());
}

#[test]
fn handoff_blocks_writer_claim_from_an_older_terminal_goal() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let binding = scheduled_fixture(&fixture, "handoff", Some(10_000), None, false).binding;
    let original = Goal::new("original", "account", "handoff-thread", "original task").unwrap();
    repo.enroll("original-create", &original, &binding).unwrap();
    let older = repo.set_mode(&original.id, 0, Mode::Unattended).unwrap();
    repo.acquire(&older.id, "lease", older.generation, &[Resource::named("writer").unwrap()]).unwrap();
    repo.transition(&older.id, older.generation, Phase::Cancelled).unwrap();
    let replacement = Goal::new("replacement", &older.account_id, &older.thread_id, "next task").unwrap();
    repo.enroll("replacement-create", &replacement, &binding).unwrap();
    assert!(repo.guard_handoff(&replacement.id, &binding.session_id).unwrap_err().contains("仍在收束"));
    assert!(repo.guard_handoff(&replacement.id, &older.thread_id).unwrap_err().contains("仍在收束"));
    repo.release(&older.id, "lease", true).unwrap();
    assert!(repo.guard_handoff(&replacement.id, &binding.session_id).is_ok());
}

#[test]
fn no_automatic_activation() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = Goal::new("g", "a", "t", "req").unwrap();
    assert_eq!(r.create("op", &g).unwrap(), g);
    assert_eq!(r.get("g").unwrap().mode, Mode::Off);
}
#[test]
fn registration_replays_across_clients_and_cannot_reopen_a_stopped_goal() {
    let fixture = Fixture::new();
    let binding = scheduled_fixture(&fixture, "registration", Some(1), None, false).binding;
    let mut repo = fixture.repo();
    let thread = Goal::local_thread(&binding.session_id);
    let mut first = Goal::new("first", "account", &thread, "修复搜索").unwrap();
    first.user_id = Some("user-a".into());
    let enrolled = repo.register("desktop", &first, &binding, None, "registration/desktop").unwrap();
    assert_eq!(enrolled.phase, Phase::Attaching);
    repo.transition(&first.id, enrolled.generation, Phase::WaitingQuota).unwrap();
    let paused = repo.control_once("phone-pause", &first.id, enrolled.control_revision, ControlAction::Pause).unwrap();
    let same_text = Goal { id: "late".into(), ..first.clone() };
    assert_eq!(repo.register("web", &same_text, &binding, None, "registration/desktop").unwrap(), paused);
    assert_eq!(repo.register("other-check", &same_text, &binding, None, "registration/different-check").unwrap_err(),
        "autonomy_session_has_goal");
    let other_user = Goal { user_id: Some("user-b".into()), ..same_text.clone() };
    assert_eq!(repo.register("other-user", &other_user, &binding, None, "registration/other-user").unwrap_err(),
        "autonomy_goal_account_changed");
    let different = Goal { id: "other".into(), requirement: "另一个目标".into(), ..first.clone() };
    assert_eq!(repo.register("different", &different, &binding, None, "registration/other").unwrap_err(),
        "autonomy_session_has_goal");
    let amended = repo.control_once("phone-amend", &first.id, paused.control_revision,
        ControlAction::Amend { requirement: "修复搜索\n\n补充要求：检查手机键盘".into() }).unwrap();
    assert_eq!(amended.phase, Phase::Paused);
    assert_eq!((amended.mode, amended.max_rounds, amended.rounds_used), (Mode::Off, enrolled.max_rounds, 0));
    assert!(repo.control_once("web-amend", &first.id, paused.control_revision, ControlAction::Amend {requirement:"旧版本".into()}).is_err());
    assert_eq!(repo.bind_native_thread(&first.id, &binding.session_id, "native-thread").unwrap().phase, Phase::Paused);
    drop(repo);

    let mut repo = fixture.repo();
    assert_eq!(repo.enrollment_receipt("web", OWNER, &binding.session_id).unwrap().unwrap().thread_id, "native-thread");
    assert!(repo.enrollment_receipt("desktop", GoalOwner { user_id: Some("user-b"), ..OWNER }, &binding.session_id).unwrap().is_none());
    let stopped = repo.control_once("phone-stop", &first.id, amended.control_revision, ControlAction::Stop).unwrap();
    assert_eq!(stopped.phase, Phase::Cancelled);
    assert!(repo.control_once("old-resume", &first.id, amended.control_revision, ControlAction::Resume).is_err());
    assert!(repo.register("late-new-key",&same_text,&binding,None,"registration/old").is_err());
    let second = Goal { id: "second".into(), thread_id: "native-thread".into(), requirement: "下一个目标".into(), ..first.clone() };
    repo.register("explicit-next", &second, &binding, Some(&first.id), "registration/second").unwrap();
    assert_eq!(repo.register("duplicate-next", &second, &binding, Some(&first.id), "registration/second").unwrap().id, second.id);
    assert!(repo.register("wrong-previous", &second, &binding, None, "registration/wrong-previous").is_err());
    assert_eq!(repo.register("web",&same_text,&binding,None,"registration/desktop").unwrap().id,first.id);
    assert_eq!(repo.current_session_goal("account",&binding.session_id).unwrap().unwrap().id, second.id);
}

#[test]
fn requirement_byte_limits_apply_to_the_complete_goal() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let good = "目".repeat(6666) + "ab";
    let bad = "目".repeat(6667);
    assert!(Goal::new("boundary", "account", "thread", &good).is_ok());
    assert_eq!(Goal::new("too-long", "account", "thread", &bad).unwrap_err(), "autonomy_requirement_too_long:1");
    for (n, original, suffix) in [(0, 6660, "目"), (1, 6661, "x")] {
        let id = format!("goal-{n}");
        let goal = Goal::new(&id, "account", &format!("thread-{n}"), &"目".repeat(original)).unwrap();
        repo.create(&format!("create-{n}"), &goal).unwrap();
        let full = format!("{}\n\n补充要求：{suffix}", goal.requirement);
        let result = repo.control_once(&format!("amend-{n}"), &id, 0, ControlAction::Amend { requirement: full });
        if n == 0 {
            let amended = result.unwrap();
            assert_eq!(amended.requirement.len(), 20_000);
            assert_eq!(amended.phase, Phase::Paused);
        } else {
            assert_eq!(result.unwrap_err(), "autonomy_requirement_too_long:1");
            assert_eq!(repo.get(&id).unwrap(), goal);
        }
    }
}

#[test]
fn acceptance_and_return_are_exclusive_and_replays_keep_the_budget() {
    for return_first in [true, false] {
        let fixture = Fixture::new();
        let mut repo = fixture.repo();
        let goal = ready(&mut repo);
        for phase in [Phase::Running, Phase::Quiescing, Phase::Verifying, Phase::AwaitingAcceptance] {
            repo.transition(&goal.id, goal.generation, phase).unwrap();
        }
        assert_eq!(repo.control_once("mode-bypass", &goal.id, goal.control_revision,
            ControlAction::SetMode { mode: Mode::Unattended }).unwrap_err(), "autonomy_decision_required");
        let hash = "a".repeat(64);
        let run = ExecutionState {accepted_artifact_hash: hash.clone(), result_revision: 1, ..Default::default()};
        repo.save_runtime(&goal.id, goal.generation, &run).unwrap();
        let accept = ControlAction::Accept { artifact_hash: hash.clone() };
        let repair = ControlAction::ReturnForRepair { artifact_hash: hash, reason: "320px 上键盘遮住搜索".into() };
        let (first, second, expected) = if return_first {(repair,accept,Phase::Repair)} else {(accept,repair,Phase::Completed)};
        let saved = repo.control_once("first-choice", &goal.id, goal.control_revision, first.clone()).unwrap();
        assert_eq!(saved.phase, expected);
        assert_eq!(repo.control_once("first-choice", &goal.id, goal.control_revision, first).unwrap(), saved);
        assert!(repo.control_once("old-choice", &goal.id, goal.control_revision, second).is_err());
        assert_eq!(saved.max_rounds, goal.max_rounds);
        if return_first {
            let run = repo.runtime(&goal.id).unwrap();
            assert!(run.verification_logs[0].contains("320px 上键盘遮住搜索"));
            assert!(run.accepted_artifact_hash.is_empty());
            assert!(repo.claim_token(&goal.id).unwrap().is_none());
        }
    }
}

#[test]
fn preparation_requires_recorded_evidence_before_execution() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let binding = scheduled_fixture(&fixture, "manual", Some(1), None, false).binding;
    let initial = Goal::new("manual", "account", "thread", "完成并验收").unwrap();
    let goal = repo.register("start-manual", &initial, &binding, None, "registration/manual").unwrap();
    let run = ExecutionState { manual_preparation: "在原会话核对只读权限".into(), ..Default::default() };
    repo.save_runtime(&goal.id, goal.generation, &run).unwrap();
    repo.transition(&goal.id, goal.generation, Phase::NeedsInput).unwrap();
    assert_eq!(repo.control_once("skip", &goal.id, goal.control_revision, ControlAction::Resume).unwrap_err(), "autonomy_decision_required");
    assert_eq!(repo.control_once("mode-skip", &goal.id, goal.control_revision,
        ControlAction::SetMode { mode: Mode::Unattended }).unwrap_err(), "autonomy_decision_required");
    assert!(repo.control_once("empty-proof", &goal.id, goal.control_revision,
        ControlAction::ConfirmPreparation {evidence: String::new()}).is_err());
    let paused = repo.control_once("park-preparation", &goal.id, goal.control_revision, ControlAction::Pause).unwrap();
    assert_eq!(paused.phase, Phase::Paused);
    drop(repo);
    let mut repo = fixture.repo();
    let resumed = repo.control_once("resume-preparation", &goal.id, paused.control_revision, ControlAction::Resume).unwrap();
    assert_eq!(resumed.phase, Phase::NeedsInput);
    assert_ne!(repo.runtime(&goal.id).unwrap().manual_preparation_revision, goal.requirement_revision);
    let approved = repo.control_once("approve", &goal.id, resumed.control_revision,
        ControlAction::ConfirmPreparation {evidence: "已在原会话打开项目并确认人工验收路径".into()}).unwrap();
    assert_eq!(approved.phase, Phase::Attaching);
    assert_eq!(approved.rounds_used, 0);
    assert_eq!(repo.runtime(&goal.id).unwrap().manual_preparation_revision, goal.requirement_revision);
    assert!(!repo.needs_acceptance_plan(&goal.id).unwrap());
}

#[test]
fn legacy_enrollment_receipt_uses_the_original_binding_after_upgrade() {
    let fixture = Fixture::new();
    let mut repository = fixture.repo();
    let mut binding = scheduled_fixture(&fixture, "legacy-receipt", Some(1), None, false).binding;
    binding.original_transport = "cursor".into();
    let goal = Goal::new("old-cursor-goal", CURSOR_GOAL_ACCOUNT, &binding.session_id, "旧版已登记").unwrap();
    repository.enroll("old-enroll", &goal, &binding).unwrap();
    let later = repository.control_once("control-only", &goal.id, 0, ControlAction::Resume).unwrap();
    binding.model_options = serde_json::json!({"model":"cursor-current"});
    repository.bind(&goal.id, later.generation, &binding).unwrap();
    drop(repository);

    let repository = fixture.repo();
    assert_eq!(repository.enrollment_receipt("old-enroll", GoalOwner::CURSOR, &binding.session_id).unwrap(), Some(later));
    assert!(repository.enrollment_receipt("control-only", GoalOwner::CURSOR, &binding.session_id).unwrap().is_none());
    assert!(repository.enrollment_receipt("old-enroll", GoalOwner::CURSOR, "another-session").unwrap().is_none());
    assert!(repository.enrollment_receipt("old-enroll", OWNER, &binding.session_id).unwrap().is_none());
}

#[test]
fn schedule_cannot_reassign_a_terminal_goal_session_to_another_workspace_member() {
    let fixture = Fixture::new();
    let mut repository = fixture.repo();
    let mut draft = scheduled_fixture(&fixture, "new-timer", Some(1), None, false);
    let mut old = Goal::new("other-member-goal", OWNER.account_id, &draft.thread_id, "prior request").unwrap();
    old.user_id = OWNER.user_id.map(str::to_owned);
    repository.enroll("old-request", &old, &draft.binding).unwrap();
    repository.control_once("cancel-old", &old.id, 0, ControlAction::Stop).unwrap();
    draft.user_id = Some("user-b".into());
    assert_eq!(repository.save_schedule("attempt-other-member", 0, &draft).unwrap_err(), "autonomy_goal_account_changed");
    assert!(!repository.has_operation("attempt-other-member").unwrap());
    assert!(!repository.has_due_schedule(1).unwrap());
}

#[test]
fn stopping_with_unknown_delivery_keeps_the_stop_decision_on_reconciliation() {
    for accepted in [true, false] {
        let fixture = Fixture::new();
        let mut repo = fixture.repo();
        let goal = ready(&mut repo);
        repo.prepare(&goal.id, goal.generation, "lease", "unresolved", "intended text").unwrap();
        repo.mark_sending("unresolved").unwrap();
        repo.settle("unresolved", DeliveryState::Unknown).unwrap();
        let stopping = repo.control_once("stop", &goal.id, goal.control_revision, ControlAction::Stop).unwrap();
        assert_eq!(stopping.phase, Phase::Quiescing);
        assert!(repo.control_once("resume", &goal.id, stopping.control_revision, ControlAction::Resume).is_err());
        let settled = repo.adjudicate_once("settle", &goal.id, stopping.control_revision, "unresolved", accepted, "查了原回合").unwrap();
        assert_eq!(settled.rounds_used, u32::from(accepted));
        assert_eq!(settled.rounds_reserved, 0);
        assert_eq!(repo.adjudicate_once("settle", &goal.id, stopping.control_revision, "unresolved", accepted, "查了原回合").unwrap(), settled);
        let run = repo.runtime(&goal.id).unwrap();
        assert!(run.stop_requested && !run.pause_after_quiesce);
    }
}

#[test]
fn progress_reports_keep_same_step_order_and_ignore_previous_requirements() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let goal = ready(&mut repo);
    let native = NativeIdentity { account_id: goal.account_id.clone(), thread_id: goal.thread_id.clone(),
        turn_id: "turn".into(), tool_call_id: "checkpoint".into() };
    for (id, summary) in [("first", "已定位遮挡"), ("second", "已修复并复测")] {
        let report = ExecutionReport { protocol_version: 1, report_id: id.into(), goal_id: goal.id.clone(),
            requirement_revision: goal.requirement_revision, generation: goal.generation, step_id: "search".into(),
            status: ReportStatus::Continue, summary: summary.into(), evidence: vec![], acceptance_plan: None };
        assert!(repo.report(&report, &native).unwrap());
        assert!(!repo.report(&report, &native).unwrap());
    }
    let latest = repo.latest_progress(&goal).unwrap().unwrap();
    assert_eq!(latest["summary"], "已修复并复测");
    assert_eq!(latest["sequence"], 2);
    let amended = repo.control_once("amend", &goal.id, goal.control_revision,
        ControlAction::Amend { requirement: "新的要求".into() }).unwrap();
    assert!(repo.latest_progress(&amended).unwrap().is_none());
}
#[test]
fn a_failed_attach_can_release_its_claim_but_unresolved_work_cannot() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    assert!(r
        .release_undispatched("g", "lease", g.generation + 1)
        .is_err());
    assert!(r.release_undispatched("g", "lease", g.generation).unwrap());
    assert!(r.claim_token("g").unwrap().is_none());
    r.acquire(
        "g",
        "new-lease",
        g.generation,
        &[Resource::named("project").unwrap()],
    )
    .unwrap();
    r.prepare("g", g.generation, "new-lease", "delivery", "payload")
        .unwrap();
    assert!(!r
        .release_undispatched("g", "new-lease", g.generation)
        .unwrap());
    r.mark_sending("delivery").unwrap();
    r.settle("delivery", DeliveryState::Unknown).unwrap();
    assert!(!r
        .release_undispatched("g", "new-lease", g.generation)
        .unwrap());
    r.settle("delivery", DeliveryState::NotSent).unwrap();
    assert!(r
        .release_undispatched("g", "new-lease", g.generation)
        .unwrap());
    assert_eq!(r.get("g").unwrap().rounds_used, 0);
}
#[test]
fn fixed_reply_handoff_waits_for_claims_and_delivery_evidence() {
    let f = Fixture::new();
    let mut r = f.repo();
    let goal = ready(&mut r);
    r.prepare("g", goal.generation, "lease", "handoff-delivery", "payload")
        .unwrap();
    r.mark_sending("handoff-delivery").unwrap();
    r.settle("handoff-delivery", DeliveryState::Accepted)
        .unwrap();
    let switched = r
        .control_once(
            "handoff",
            "g",
            goal.control_revision,
            ControlAction::SetMode {
                mode: Mode::AutoReply,
            },
        )
        .unwrap();
    assert_eq!(switched.phase, Phase::Quiescing);
    let handoff = f.repo().runtime("g").unwrap();
    assert!(
        handoff.stop_requested && handoff.pause_after_quiesce,
        "handoff and exact-stop intent commit together"
    );
    assert!(!r.auto_reply_ready("g").unwrap());
    r.release_current("g", "lease", switched.generation, true)
        .unwrap();
    assert!(
        !r.auto_reply_ready("g").unwrap(),
        "accepted turn still needs terminal evidence"
    );
    r.settle("handoff-delivery", DeliveryState::Finished)
        .unwrap();
    r.transition("g", switched.generation, Phase::Paused)
        .unwrap();
    assert!(r.auto_reply_ready("g").unwrap());
    assert_eq!(
        r.get("g").unwrap().rounds_used,
        1,
        "switch preserves quota accounting"
    );
}
#[test]
fn migration_and_create_replay() {
    let f = Fixture::new();
    {
        let mut r = f.repo();
        let g = Goal::new("g", "a", "t", "req").unwrap();
        r.create("op", &g).unwrap();
        assert_eq!(r.create("op", &g).unwrap(), g);
    }
    assert_eq!(f.repo().get("g").unwrap().requirement, "req");
}
#[test]
fn operation_payload_conflict() {
    let f = Fixture::new();
    let mut r = f.repo();
    r.create("op", &Goal::new("g", "a", "t", "one").unwrap())
        .unwrap();
    assert!(r
        .create("op", &Goal::new("g", "a", "t", "two").unwrap())
        .is_err());
}
#[test]
fn one_active_goal_per_thread() {
    let f = Fixture::new();
    let mut r = f.repo();
    r.create("one", &Goal::new("one", "a", "t", "req").unwrap())
        .unwrap();
    assert!(r
        .create("two", &Goal::new("two", "a", "t", "req").unwrap())
        .is_err());
}
#[test]
fn stale_control_is_rejected() {
    let f = Fixture::new();
    let mut r = f.repo();
    ready(&mut r);
    assert!(r.set_mode("g", 0, Mode::Off).is_err());
}
#[test]
fn terminal_cannot_resume_or_skip_verification() {
    assert!(!Phase::Completed.permits(Phase::Ready));
    assert!(!Phase::Running.permits(Phase::Completed));
    assert!(Phase::Verifying.permits(Phase::Repair));
}
#[test]
fn claim_all_or_nothing() {
    let f = Fixture::new();
    let mut r = f.repo();
    let a = Resource::named("a").unwrap();
    let b = Resource::named("b").unwrap();
    r.acquire("first", "one", 1, std::slice::from_ref(&a))
        .unwrap();
    assert!(r.acquire("second", "two", 1, &[b.clone(), a]).is_err());
    r.acquire("third", "three", 1, &[b]).unwrap();
}
#[test]
fn stale_token_and_unsettled_writers_keep_lock() {
    let f = Fixture::new();
    let mut r = f.repo();
    let x = Resource::named("x").unwrap();
    r.acquire("a", "one", 1, std::slice::from_ref(&x)).unwrap();
    assert!(r.release("a", "one", false).is_err());
    assert!(r.release("a", "wrong", true).is_err());
    assert!(r.acquire("b", "two", 1, std::slice::from_ref(&x)).is_err());
    r.release("a", "one", true).unwrap();
    r.acquire("b", "two", 1, &[x]).unwrap();
}
#[test]
fn parent_child_lock_overlaps() {
    let f = Fixture::new();
    std::fs::create_dir(f.0.join("child")).unwrap();
    let mut r = f.repo();
    r.acquire("a", "one", 1, &[Resource::directory(&f.0).unwrap()])
        .unwrap();
    assert!(r
        .acquire(
            "b",
            "two",
            1,
            &[Resource::directory(&f.0.join("child")).unwrap()]
        )
        .is_err());
}
#[test]
fn sibling_directories_are_independent() {
    let f = Fixture::new();
    std::fs::create_dir(f.0.join("a")).unwrap();
    std::fs::create_dir(f.0.join("ab")).unwrap();
    let mut r = f.repo();
    r.acquire(
        "a",
        "one",
        1,
        &[Resource::directory(&f.0.join("a")).unwrap()],
    )
    .unwrap();
    r.acquire(
        "b",
        "two",
        1,
        &[Resource::directory(&f.0.join("ab")).unwrap()],
    )
    .unwrap();
}
#[test]
fn concurrent_claim_has_exactly_one_winner() {
    let f = Fixture::new();
    drop(f.repo());
    let gate = Arc::new(Barrier::new(8));
    let handles = (0..8)
        .map(|n| {
            let p = f.path();
            let gate = gate.clone();
            std::thread::spawn(move || {
                let mut r = Repository::open(&p).unwrap();
                gate.wait();
                r.acquire(
                    &format!("owner-{n}"),
                    "token",
                    1,
                    &[Resource::named("shared").unwrap()],
                )
                .is_ok()
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        handles
            .into_iter()
            .filter(|h| h.thread().id() != std::thread::current().id())
            .map(|h| h.join().unwrap() as usize)
            .sum::<usize>(),
        1
    );
}
#[test]
fn intent_and_reservation_survive_reopen() {
    let f = Fixture::new();
    {
        let mut r = f.repo();
        let g = ready(&mut r);
        r.prepare("g", g.generation, "lease", "d", "original payload")
            .unwrap();
    }
    let r = f.repo();
    assert_eq!(r.get("g").unwrap().rounds_reserved, 1);
    assert_eq!(r.pending().unwrap()[0].payload, "original payload");
}
#[test]
fn replay_does_not_reserve_twice() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let i = r
        .prepare("g", g.generation, "lease", "d", "payload")
        .unwrap();
    assert_eq!(
        r.prepare("g", g.generation, "lease", "d", "payload")
            .unwrap(),
        i
    );
    assert_eq!(r.get("g").unwrap().rounds_reserved, 1);
    assert!(r
        .prepare("g", g.generation, "lease", "d", "different")
        .is_err());
}
#[test]
fn unclaimed_cannot_prepare() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.release("g", "lease", true).unwrap();
    assert!(r.prepare("g", g.generation, "lease", "d", "p").is_err());
    assert_eq!(r.get("g").unwrap().rounds_reserved, 0);
}
#[test]
fn only_one_inflight_per_goal_rollback_reservation() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    assert!(r.prepare("g", g.generation, "lease", "d2", "p").is_err());
    assert_eq!(r.get("g").unwrap().rounds_reserved, 1);
}
#[test]
fn stopped_generation_cannot_send() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    r.set_mode("g", g.control_revision, Mode::Off).unwrap();
    assert!(r.mark_sending("d").is_err());
}
#[test]
fn released_and_replaced_lease_cannot_send_old_intent() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    r.release("g", "lease", true).unwrap();
    r.acquire(
        "g",
        "replacement",
        g.generation,
        &[Resource::named("project").unwrap()],
    )
    .unwrap();
    assert!(r.mark_sending("d").is_err());
}
#[test]
fn unknown_never_refunds_or_resends() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    r.mark_sending("d").unwrap();
    r.settle("d", DeliveryState::Unknown).unwrap();
    assert_eq!(r.get("g").unwrap().rounds_reserved, 1);
    assert!(r.mark_sending("d").is_err());
    assert!(r.settle("d", DeliveryState::Cancelled).is_err());
}
#[test]
fn accepted_is_counted_once() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    r.mark_sending("d").unwrap();
    r.settle("d", DeliveryState::Accepted).unwrap();
    r.settle("d", DeliveryState::Accepted).unwrap();
    let g = r.get("g").unwrap();
    assert_eq!((g.rounds_used, g.rounds_reserved), (1, 0));
    assert!(r.settle("d", DeliveryState::NotSent).is_err());
    r.settle("d", DeliveryState::Finished).unwrap();
    assert!(r.pending().unwrap().is_empty());
}
#[test]
fn confirmed_not_sent_refunds_reservation() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    r.mark_sending("d").unwrap();
    r.settle("d", DeliveryState::NotSent).unwrap();
    let g = r.get("g").unwrap();
    assert_eq!((g.rounds_used, g.rounds_reserved), (0, 0));
}
#[test]
fn restart_after_send_requires_reconciliation() {
    let f = Fixture::new();
    {
        let mut r = f.repo();
        let g = ready(&mut r);
        r.prepare("g", g.generation, "lease", "d", "p").unwrap();
        r.mark_sending("d").unwrap();
    }
    let mut r = f.repo();
    assert_eq!(r.pending().unwrap()[0].state, DeliveryState::Sending);
    assert!(r.mark_sending("d").is_err());
    r.settle("d", DeliveryState::Accepted).unwrap();
    assert_eq!(r.get("g").unwrap().rounds_used, 1);
}
#[test]
fn hundred_rounds_then_refuse_101st() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    for n in 0..100 {
        let d = format!("d-{n}");
        r.prepare("g", g.generation, "lease", &d, "p").unwrap();
        r.mark_sending(&d).unwrap();
        r.settle(&d, DeliveryState::Accepted).unwrap();
        r.settle(&d, DeliveryState::Finished).unwrap();
    }
    assert!(r.prepare("g", g.generation, "lease", "101", "p").is_err());
    let g = r.get("g").unwrap();
    r.set_mode("g", g.control_revision, Mode::Off).unwrap();
    let g = r.get("g").unwrap();
    assert!(r
        .set_mode("g", g.control_revision, Mode::Unattended)
        .is_err());
    assert_eq!(r.get("g").unwrap().rounds_used, 100);
}
#[test]
fn incompatible_database_is_not_migrated() {
    let f = Fixture::new();
    let c = rusqlite::Connection::open(f.path()).unwrap();
    c.execute_batch("CREATE TABLE foreign_data(id);").unwrap();
    drop(c);
    assert!(Repository::open(&f.path()).is_err());
}
#[test]
fn future_schema_is_rejected() {
    let f = Fixture::new();
    drop(f.repo());
    let c = rusqlite::Connection::open(f.path()).unwrap();
    c.execute_batch("PRAGMA user_version=999;").unwrap();
    drop(c);
    assert!(Repository::open(&f.path()).is_err());
}

#[test]
fn active_budget_is_monotonic_and_survives_restart() {
    let f = Fixture::new();
    {
        let mut r = f.repo();
        let g = ready(&mut r);
        assert!(r.record_active("g", g.generation, 100).is_err());
        r.transition("g", g.generation, Phase::Running).unwrap();
        r.record_active("g", g.generation, 86_400_000).unwrap();
    }
    let mut r = f.repo();
    let g = r.get("g").unwrap();
    assert_eq!(g.active_ms, 86_400_000);
    assert_eq!(g.phase, Phase::BudgetExhausted);
    assert!(r
        .set_mode("g", g.control_revision, Mode::Unattended)
        .is_err());
}
#[test]
fn budget_raise_rejects_noop_and_requires_headroom_on_both_dimensions() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let goal = ready(&mut repo);
    // Exhaust the round allowance with one genuinely reserved, unconfirmed
    // delivery; an increase must not treat any pending round as refunded.
    for round in 1..=goal.max_rounds {
        let delivery = format!("budget-round-{round}");
        repo.prepare(&goal.id, goal.generation, "lease", &delivery, "work").unwrap();
        repo.mark_sending(&delivery).unwrap();
        if round != goal.max_rounds {
            repo.settle(&delivery, DeliveryState::Accepted).unwrap();
            repo.settle(&delivery, DeliveryState::Finished).unwrap();
        }
    }
    repo.transition(&goal.id, goal.generation, Phase::Running).unwrap();
    let exhausted = repo.record_active(&goal.id, goal.generation, goal.max_active_ms).unwrap();
    assert_eq!(exhausted.phase, Phase::BudgetExhausted);
    assert_eq!(exhausted.rounds_reserved, 1);
    assert_eq!(repo.control_once("no-op", &goal.id, exhausted.control_revision, ControlAction::RaiseBudget {
        max_rounds: exhausted.max_rounds,
        max_active_ms: exhausted.max_active_ms,
    }).unwrap_err(), "autonomy_invalid_budget");
    assert!(!repo.has_operation("no-op").unwrap());
    assert_eq!(repo.get(&goal.id).unwrap(), exhausted);

    let partial = repo.control_once("raise-time", &goal.id, exhausted.control_revision, ControlAction::RaiseBudget {
        max_rounds: exhausted.max_rounds,
        max_active_ms: exhausted.max_active_ms + 1,
    }).unwrap();
    assert_eq!(partial.phase, Phase::BudgetExhausted);
    assert_eq!(partial.rounds_reserved, 1);
    assert_eq!(partial.max_active_ms, exhausted.max_active_ms + 1);
    assert!(!partial.has_budget());
    assert_eq!(repo.control_once("early-resume", &goal.id, partial.control_revision,
        ControlAction::Resume).unwrap_err(), "autonomy_budget_exhausted");

    let paused = repo.control_once("raise-rounds", &goal.id, partial.control_revision, ControlAction::RaiseBudget {
        max_rounds: partial.max_rounds + 1,
        max_active_ms: partial.max_active_ms,
    }).unwrap();
    assert_eq!((paused.phase, paused.mode), (Phase::Paused, Mode::Off));
    assert!(paused.has_budget());
    assert_eq!(paused.rounds_reserved, 1);
    assert_eq!(repo.control_once("resume", &goal.id, paused.control_revision,
        ControlAction::Resume).unwrap().phase, Phase::Reconciling);
}

#[test]
fn verification_failure_returns_to_repair_without_reset() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    r.mark_sending("d").unwrap();
    r.settle("d", DeliveryState::Accepted).unwrap();
    r.settle("d", DeliveryState::Finished).unwrap();
    r.transition("g", g.generation, Phase::Running).unwrap();
    r.transition("g", g.generation, Phase::Quiescing).unwrap();
    r.transition("g", g.generation, Phase::Verifying).unwrap();
    let g = r.transition("g", g.generation, Phase::Repair).unwrap();
    assert_eq!(g.rounds_used, 1);
    assert_eq!(g.requirement_revision, 1);
}

#[test]
fn explicit_controls_replay_without_restarting_generation() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let a = r
        .control_once("pause", "g", g.control_revision, ControlAction::Pause)
        .unwrap();
    let b = r
        .control_once("pause", "g", g.control_revision, ControlAction::Pause)
        .unwrap();
    assert_eq!(a, b);
    assert!(r
        .control_once("pause", "g", g.control_revision, ControlAction::Resume)
        .is_err());
}
#[test]
fn stop_cancels_unsent_but_unknown_remains_unresolved() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    let g = r
        .control_once("stop", "g", g.control_revision, ControlAction::Stop)
        .unwrap();
    assert_eq!(g.phase, Phase::Quiescing);
    assert_eq!(g.rounds_reserved, 0);
    assert!(r.mark_sending("d").is_err());
}
#[test]
fn user_stop_does_not_turn_unknown_into_safe_retry() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    r.mark_sending("d").unwrap();
    r.settle("d", DeliveryState::Unknown).unwrap();
    let g = r
        .control_once("stop", "g", g.control_revision, ControlAction::Stop)
        .unwrap();
    assert_eq!(g.phase, Phase::Quiescing);
    assert_eq!(g.rounds_reserved, 1);
    assert_eq!(r.pending().unwrap()[0].state, DeliveryState::Unknown);
}
#[test]
fn amendments_keep_used_budget_and_invalidate_old_generation() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    r.mark_sending("d").unwrap();
    r.settle("d", DeliveryState::Accepted).unwrap();
    r.settle("d", DeliveryState::Finished).unwrap();
    let amended = r
        .control_once(
            "amend",
            "g",
            g.control_revision,
            ControlAction::Amend {
                requirement: "new requirement".into(),
            },
        )
        .unwrap();
    assert_eq!(amended.rounds_used, 1);
    assert_eq!(amended.requirement_revision, 2);
    assert!(r.transition("g", g.generation, Phase::Ready).is_err());
}
#[test]
fn invalid_control_rolls_back_prepared_cancellation() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "p").unwrap();
    assert!(r
        .control_once(
            "bad",
            "g",
            g.control_revision,
            ControlAction::RaiseBudget {
                max_rounds: 1,
                max_active_ms: 1
            }
        )
        .is_err());
    assert_eq!(r.get("g").unwrap().rounds_reserved, 1);
    assert_eq!(r.pending().unwrap()[0].state, DeliveryState::Prepared);
}
#[test]
fn protocol_requires_current_host_identity_and_revision() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let identity = NativeIdentity {
        account_id: g.account_id.clone(),
        thread_id: g.thread_id.clone(),
        turn_id: "turn".into(),
        tool_call_id: "tool".into(),
    };
    let mut report = ExecutionReport {
        acceptance_plan: None,
        protocol_version: 1,
        report_id: "report".into(),
        goal_id: g.id.clone(),
        requirement_revision: g.requirement_revision,
        generation: g.generation,
        step_id: "step".into(),
        status: ReportStatus::Continue,
        summary: "finished a useful step".into(),
        evidence: vec![],
    };
    report.validate(&g, &identity).unwrap();
    report.generation += 1;
    assert!(report.validate(&g, &identity).is_err());
    report.generation = g.generation;
    report.protocol_version = 3;
    assert!(report.validate(&g, &identity).is_err());
}
#[test]
fn model_report_cannot_include_control_or_budget_fields() {
    let raw = serde_json::json!({"protocolVersion":1,"reportId":"r","goalId":"g","requirementRevision":1,
        "generation":1,"stepId":"step","status":"continue","summary":"done","maxRounds":10000});
    assert!(serde_json::from_value::<ExecutionReport>(raw).is_err());
}

#[test]
fn quota_recovery_does_not_use_stale_or_weekly_exhausted_values() {
    use serde_json::json;
    let mut v = json!({"accountId":"a","updatedAt":100000,"error":null,
        "primary":{"usedPercent":0,"resetsAt":110},"secondary":{"usedPercent":100,"resetsAt":604800}});
    assert!(matches!(
        evaluate_quota(&v, "a", "codex", 100100),
        QuotaDecision::Wait {
            next_at_ms: 604800000,
            ..
        }
    ));
    v["secondary"]["usedPercent"] = json!(0);
    assert_eq!(
        evaluate_quota(&v, "a", "codex", 100100),
        QuotaDecision::Allowed
    );
    v["error"] = json!("offline");
    assert!(matches!(
        evaluate_quota(&v, "a", "codex", 100100),
        QuotaDecision::Unknown(_)
    ));
    assert_eq!(
        evaluate_quota(&v, "different", "codex", 100100),
        QuotaDecision::AccountMismatch
    );
}
#[test]
fn model_bucket_is_separate_and_missing_bucket_is_not_assumed_available() {
    let v = serde_json::json!({"accountId":"a","updatedAt":100000,"rawLimits":{
        "codex":{"primary":{"usedPercent":10},"rateLimitReachedType":null},
        "specific":{"primary":{"usedPercent":100,"resetsAt":200},"rateLimitReachedType":"model"}}});
    assert_eq!(
        evaluate_quota(&v, "a", "codex", 100001),
        QuotaDecision::Allowed
    );
    assert!(matches!(
        evaluate_quota(&v, "a", "specific", 100001),
        QuotaDecision::Wait { .. }
    ));
    assert!(matches!(
        evaluate_quota(&v, "a", "missing", 100001),
        QuotaDecision::Unknown(_)
    ));
}
#[test]
fn recovery_gate_ignores_receipts_history_renewals_and_wrong_turns() {
    let mut gate = RecoveryGate::default();
    gate.begin("g", 7, "turn");
    for e in [
        RecoveryEvidence::Accepted,
        RecoveryEvidence::History,
        RecoveryEvidence::KeepAlive,
    ] {
        assert!(!gate.observe("g", 7, "turn", e));
    }
    assert!(!gate.observe("g", 6, "turn", RecoveryEvidence::NewText));
    assert!(!gate.observe("g", 7, "old-turn", RecoveryEvidence::NewTool));
    assert!(gate.observe("g", 7, "turn", RecoveryEvidence::NewThinking));
    gate.clear();
    assert!(!gate.opened);
    assert!(gate.goal_id.is_empty());
}
#[test]
fn retry_after_wins_and_network_retry_is_bounded() {
    assert_eq!(retry_delay_ms(0, Some(700000), 999), 700000);
    assert_eq!(retry_delay_ms(100, None, 999999), 300000);
    assert!((15000..=16500).contains(&retry_delay_ms(0, None, 100)));
}

#[test]
fn workspace_snapshot_detects_untracked_changes_and_preserves_files() {
    let f = Fixture::new();
    let root = f.0.join("project");
    std::fs::create_dir(&root).unwrap();
    let file = root.join("source.txt");
    std::fs::write(&file, "one").unwrap();
    let a = snapshot_workspace(&root).unwrap();
    std::fs::write(&file, "two").unwrap();
    let b = snapshot_workspace(&root).unwrap();
    assert_ne!(a.hash, b.hash);
    assert_eq!(std::fs::read_to_string(file).unwrap(), "two");
}
#[test]
fn artifact_survives_source_deletion_and_corruption_is_detected() {
    let f = Fixture::new();
    let source = f.0.join("input.png");
    std::fs::write(&source, "image payload").unwrap();
    let blobs = f.0.join("blob");
    let a = capture_artifact(&blobs, &source, "reference image").unwrap();
    std::fs::remove_file(source).unwrap();
    verify_artifacts(&blobs, std::slice::from_ref(&a)).unwrap();
    std::fs::write(blobs.join(&a.relative_path), "changed").unwrap();
    assert!(verify_artifacts(&blobs, &[a]).is_err());
}
#[test]
fn protected_input_cannot_escape_workspace() {
    let f = Fixture::new();
    assert!(hash_workspace_file(&f.0, "../outside").is_err());
    let a = ArtifactRef {
        label: "bad".into(),
        sha256: "0".repeat(64),
        relative_path: "../outside".into(),
    };
    assert!(verify_artifacts(&f.0, &[a]).is_err());
}

#[cfg(windows)]
fn verification_fixture(script: &str) -> (Fixture, Binding, PathBuf) {
    let f = Fixture::new();
    let project = f.0.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("acceptance.txt"), "fixed acceptance contract").unwrap();
    let exe = PathBuf::from(std::env::var_os("WINDIR").unwrap())
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let permissions =
        serde_json::json!({"sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"never"});
    let binding = Binding {
        session_id: "s".into(),
        workspace: project.to_string_lossy().into_owned(),
        permissions,
        model_options: serde_json::Value::Null,
        original_transport: String::new(),
        shared_resources: vec![],
        outputs: vec![],
        checks: vec![CheckSpec {
            node_guard:None,
            name: "acceptance".into(),
            argv: vec![
                exe.to_string_lossy().into_owned(),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                script.into(),
            ],
            executable_sha256: Some(executable_hash(&exe).unwrap()),
            timeout_ms: 5000,
            protected_inputs: vec![ArtifactRef {
                label: "contract".into(),
                sha256: hash_workspace_file(&project, "acceptance.txt").unwrap(),
                relative_path: "acceptance.txt".into(),
            }],
        }],
        artifacts: vec![],
    };
    let logs = f.0.join("logs");
    (f, binding, logs)
}
#[cfg(windows)]
#[test]
fn verification_executes_real_exit_codes_and_records_failed_checks() {
    let (_f, binding, logs) = verification_fixture("Write-Output 'checked'; exit 3");
    assert!(matches!(
        verify_checks(&binding, &logs, &binding.permissions).unwrap(),
        VerificationOutcome::Failed { .. }
    ));
    assert!(std::fs::read_to_string(logs.join("check-0.out"))
        .unwrap()
        .contains("checked"));
}
#[cfg(windows)]
#[test]
fn verification_success_requires_unchanged_inputs_and_original_permissions() {
    let (_f, binding, logs) = verification_fixture("exit 0");
    assert!(matches!(
        verify_checks(&binding, &logs, &binding.permissions).unwrap(),
        VerificationOutcome::Passed { .. }
    ));
    let restricted =
        serde_json::json!({"sandbox":{"type":"readOnly"},"approvalPolicy":"on-request"});
    assert!(matches!(
        verify_checks(&binding, &logs, &restricted).unwrap(),
        VerificationOutcome::NeedsInput { .. }
    ));
}
#[cfg(windows)]
#[test]
fn verifier_mutation_is_not_accepted_even_with_zero_exit_code() {
    let (_f, binding, logs) =
        verification_fixture("Set-Content -LiteralPath acceptance.txt -Value altered; exit 0");
    assert!(matches!(
        verify_checks(&binding, &logs, &binding.permissions).unwrap(),
        VerificationOutcome::Stale { .. }
    ));
}
#[cfg(windows)]
#[test]
fn verification_timeout_stops_owned_process_tree() {
    let (_f, mut binding, logs) = verification_fixture("Start-Sleep -Seconds 10; exit 0");
    binding.checks[0].timeout_ms = 75;
    let started = std::time::Instant::now();
    assert!(matches!(
        verify_checks(&binding, &logs, &binding.permissions).unwrap(),
        VerificationOutcome::Failed { .. }
    ));
    assert!(started.elapsed() < std::time::Duration::from_secs(4));
}

#[test]
fn common_executor_barrier_is_bidirectional_and_allows_independent_sessions() {
    let f = Fixture::new();
    let mut r = f.repo();
    let shared = Resource::Fence {
        domain: "execution".into(),
        shared: true,
    };
    let exclusive = Resource::Fence {
        domain: "execution".into(),
        shared: false,
    };
    r.acquire("a", "a", 1, std::slice::from_ref(&shared))
        .unwrap();
    r.acquire("b", "b", 1, &[shared]).unwrap();
    assert!(r
        .acquire("team", "team", 1, std::slice::from_ref(&exclusive))
        .is_err());
    r.release("a", "a", true).unwrap();
    r.release("b", "b", true).unwrap();
    r.acquire("team", "team", 1, &[exclusive]).unwrap();
    assert!(r
        .acquire(
            "a",
            "new",
            2,
            &[Resource::Fence {
                domain: "execution".into(),
                shared: true
            }]
        )
        .is_err());
}
#[test]
fn workflow_writer_reports_the_blocking_executor_and_retries_after_release() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let goal = Goal::new("scheduled-goal", "account", "thread", "verify changes").unwrap();
    repo.create("create-goal", &goal).unwrap();
    for (owner, shared, expected) in [
        ("legacy-team:run", false, "workflow_writer_busy:team"),
        (goal.id.as_str(), true, "workflow_writer_busy:autonomy"),
        ("other-writer", false, "autonomy_resource_busy"),
    ] {
        let fence = Resource::Fence { domain: "workspace-writers".into(), shared };
        repo.acquire(owner, owner, 0, &[fence]).unwrap();
        assert_eq!(repo.acquire_workflow_writer().unwrap_err(), expected);
        assert_eq!(repo.claim_token("legacy-workflows").unwrap(), None);
        repo.release(owner, owner, true).unwrap();
    }
    assert!(repo.acquire_workflow_writer().unwrap());
    assert!(!repo.acquire_workflow_writer().unwrap());
    let shared = Resource::Fence { domain: "workspace-writers".into(), shared: true };
    assert_eq!(repo.acquire(&goal.id, "new-lease", 1, &[shared.clone()]).unwrap_err(), "autonomy_resource_busy");
    assert_eq!(repo.blocking_owners(&goal.id, &[shared.clone()]).unwrap(), vec!["legacy-workflows"]);
    assert!(repo.blocking_owners("legacy-workflows", &[shared]).unwrap().is_empty());
}

#[test]
fn stale_verification_claim_can_let_a_workflow_start_without_resuming_the_goal() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let g = ready(&mut repo);
    let project = Resource::named("project").unwrap();
    let fence = Resource::Fence { domain: "workspace-writers".into(), shared: true };
    repo.acquire("g", "lease", g.generation, &[project.clone(), fence.clone()]).unwrap();
    repo.prepare_finalize("g", g.generation, "lease", "final", "finalize").unwrap();
    repo.mark_sending("final").unwrap();
    repo.settle("final", DeliveryState::Accepted).unwrap();
    repo.transition("g", g.generation, Phase::Quiescing).unwrap();
    repo.transition("g", g.generation, Phase::Verifying).unwrap();
    let mut state = ExecutionState {
        generation_seen: g.generation,
        owner_token: "lease".into(),
        verification_directory: "check-dir".into(),
        verification_result: serde_json::json!({"status":"stale","reason":"workspace_changed_during_verification"}),
        ..Default::default()
    };
    repo.save_runtime("g", g.generation, &state).unwrap();
    let parked = repo.transition("g", g.generation, Phase::NeedsInput).unwrap();
    drop(repo);

    // An existing installation can recover a proven stale verifier after restart.
    let mut repo = fixture.repo();
    assert!(!repo.release_stale_verification("g", g.generation, "lease", "check-dir").unwrap());
    repo.settle("final", DeliveryState::Finished).unwrap();
    state.manual_takeover = true;
    repo.save_runtime("g", g.generation, &state).unwrap();
    assert!(!repo.release_stale_verification("g", g.generation, "lease", "check-dir").unwrap());
    state.manual_takeover = false;
    repo.save_runtime("g", g.generation, &state).unwrap();
    assert!(!repo.release_stale_verification("g", g.generation, "lease", "other-check").unwrap());
    assert!(!repo.release_stale_verification("g", g.generation + 1, "lease", "check-dir").unwrap());
    assert_eq!(repo.acquire_workflow_writer().unwrap_err(), "workflow_writer_busy:autonomy");
    assert!(repo.release_stale_verification("g", g.generation, "lease", "check-dir").unwrap());
    assert!(!repo.release_stale_verification("g", g.generation, "lease", "check-dir").unwrap());
    assert!(repo.acquire_workflow_writer().unwrap());
    assert_eq!(repo.get("g").unwrap(), parked);
    let released = repo.runtime("g").unwrap();
    assert!(released.owner_token.is_empty());
    assert_eq!(released.verification_result, state.verification_result);
    let recheck = repo.control_once("recheck", "g", parked.control_revision, ControlAction::Recheck).unwrap();
    assert_eq!(recheck.phase, Phase::Verifying);
    let resources = [project, fence];
    assert_eq!(repo.acquire_for_goal(&recheck, "new-lease", &resources).unwrap_err(), "autonomy_resource_busy");
    repo.release("legacy-workflows", "legacy-workflows", true).unwrap();
    repo.acquire_for_goal(&recheck, "new-lease", &resources).unwrap();
    assert_eq!(repo.get("g").unwrap().rounds_used, parked.rounds_used);
}

#[test]
fn stopped_recheck_cannot_recreate_a_released_writer_claim() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let g = ready(&mut repo);
    repo.transition("g", g.generation, Phase::NeedsInput).unwrap();
    let state = ExecutionState { verification_directory: "check-dir".into(), ..Default::default() };
    repo.save_runtime("g", g.generation, &state).unwrap();
    repo.release("g", "lease", true).unwrap();
    let recheck = repo.control_once("recheck", "g", g.control_revision, ControlAction::Recheck).unwrap();

    let mut other_connection = fixture.repo();
    let stopped = other_connection.control_once("stop", "g", recheck.control_revision, ControlAction::Stop).unwrap();
    assert_eq!(stopped.phase, Phase::Cancelled);
    let resources = [Resource::named("project").unwrap()];
    assert_eq!(repo.acquire_for_goal(&recheck, "late-lease", &resources).unwrap_err(), "autonomy_stale_owner");
    assert!(repo.claim_token("g").unwrap().is_none());
}

#[test]
fn old_verification_result_cannot_release_a_different_attention_state() {
    let fixture = Fixture::new();
    let mut repo = fixture.repo();
    let goal = ready(&mut repo);
    repo.transition("g", goal.generation, Phase::NeedsInput).unwrap();
    let stale = ExecutionState {
        generation_seen: goal.generation,
        owner_token: "lease".into(),
        verification_directory: "previous-check".into(),
        verification_result: serde_json::json!({"status": "stale"}),
        ..Default::default()
    };
    repo.save_runtime("g", goal.generation, &stale).unwrap();
    assert!(!repo.release_stale_verification("g", goal.generation, "lease", "previous-check").unwrap());
    assert_eq!(repo.claim_token("g").unwrap(), Some(("lease".into(), goal.generation)));
}

#[test]
fn dropping_model_slot_keeps_directory_and_reacquisition_is_atomic() {
    let f = Fixture::new();
    let mut r = f.repo();
    let dir = Resource::named("directory").unwrap();
    let slot = Resource::named("autonomy-slot:0").unwrap();
    r.acquire("a", "one", 1, &[dir.clone(), slot.clone()])
        .unwrap();
    r.release_model_slots("a", "one").unwrap();
    r.acquire("b", "two", 1, std::slice::from_ref(&slot))
        .unwrap();
    assert!(r.acquire("a", "one", 1, &[dir.clone(), slot]).is_err());
    assert!(r.acquire("c", "three", 1, &[dir]).is_err());
    r.release("b", "two", true).unwrap();
    r.acquire(
        "a",
        "one",
        1,
        &[
            Resource::named("directory").unwrap(),
            Resource::named("autonomy-slot:0").unwrap(),
        ],
    )
    .unwrap();
}
#[test]
fn report_deduplication_survives_reconnect_but_rejects_changed_payload() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let mut identity = NativeIdentity {
        account_id: g.account_id.clone(),
        thread_id: g.thread_id.clone(),
        turn_id: "turn".into(),
        tool_call_id: "first".into(),
    };
    let mut report = ExecutionReport {
        acceptance_plan: None,
        protocol_version: 1,
        report_id: "rep".into(),
        goal_id: g.id.clone(),
        requirement_revision: 1,
        generation: g.generation,
        step_id: "s".into(),
        status: ReportStatus::Continue,
        summary: "done".into(),
        evidence: vec![],
    };
    assert!(r.report(&report, &identity).unwrap());
    identity.tool_call_id = "renewed".into();
    assert!(!r.report(&report, &identity).unwrap());
    report.summary = "different".into();
    assert!(r.report(&report, &identity).is_err());
}

#[test]
fn finalize_is_durable_and_does_not_consume_a_work_round() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let i = r
        .prepare_finalize("g", g.generation, "lease", "final", "typed finalize")
        .unwrap();
    assert!(!i.work_round);
    assert_eq!(r.get("g").unwrap().rounds_reserved, 0);
    r.mark_sending("final").unwrap();
    r.settle("final", DeliveryState::Accepted).unwrap();
    assert_eq!(r.get("g").unwrap().rounds_used, 0);
    r.settle("final", DeliveryState::Finished).unwrap();
    assert_eq!(
        r.prepare_finalize("g", g.generation, "lease", "final", "typed finalize")
            .unwrap()
            .state,
        DeliveryState::Finished
    );
    assert!(r
        .prepare("g", g.generation, "lease", "final", "typed finalize")
        .is_err());
}
#[test]
fn stopped_unsent_finalize_has_no_budget_refund_underflow() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare_finalize("g", g.generation, "lease", "final", "typed finalize")
        .unwrap();
    r.control_once("pause", "g", g.control_revision, ControlAction::Pause)
        .unwrap();
    assert_eq!(r.get("g").unwrap().rounds_reserved, 0);
}
#[test]
fn terminal_mode_switch_cannot_resurrect_a_goal() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.release("g", "lease", true).unwrap();
    let g = r
        .control_once("stop", "g", g.control_revision, ControlAction::Stop)
        .unwrap();
    let g = r
        .control_once(
            "legacy",
            "g",
            g.control_revision,
            ControlAction::SetMode {
                mode: Mode::AutoReply,
            },
        )
        .unwrap();
    assert_eq!(g.phase, Phase::Cancelled);
    assert_eq!(g.mode, Mode::AutoReply);
    assert!(r
        .control_once("resume", "g", g.control_revision, ControlAction::Resume)
        .is_err());
}

#[test]
fn actual_workspace_comparison_accepts_extended_windows_paths() {
    let f = Fixture::new();
    let actual = f.0.canonicalize().unwrap();
    assert!(same_project(
        &f.0.to_string_lossy(),
        &actual.to_string_lossy()
    ));
    let sibling = f.0.join("sibling");
    std::fs::create_dir(&sibling).unwrap();
    assert!(!same_project(
        &f.0.to_string_lossy(),
        &sibling.to_string_lossy()
    ));
}

#[test]
fn ignored_nested_project_cannot_produce_an_empty_artifact_fingerprint() {
    let f = Fixture::new();
    let parent = &f.0;
    assert!(crate::commands::no_window_command("git")
        .args(["init", "--quiet"])
        .arg(parent)
        .status()
        .unwrap()
        .success());
    std::fs::write(parent.join(".gitignore"), "project/\n").unwrap();
    let project = parent.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("input.txt"), "old").unwrap();
    let before = snapshot_workspace(&project).unwrap();
    assert!(before.files.contains_key("input.txt"));
    std::fs::write(project.join("input.txt"), "new").unwrap();
    assert_ne!(before.hash, snapshot_workspace(&project).unwrap().hash);
}

#[test]
fn work_finalize_verification_repair_lifecycle_preserves_goal_and_budget() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "work", "implement")
        .unwrap();
    r.mark_sending("work").unwrap();
    r.settle("work", DeliveryState::Accepted).unwrap();
    r.transition("g", g.generation, Phase::Running).unwrap();
    r.record_active("g", g.generation, 200).unwrap();
    r.settle("work", DeliveryState::Finished).unwrap();
    r.transition("g", g.generation, Phase::Ready).unwrap();
    r.prepare_finalize("g", g.generation, "lease", "finalize", "finish")
        .unwrap();
    r.mark_sending("finalize").unwrap();
    r.settle("finalize", DeliveryState::Accepted).unwrap();
    r.transition("g", g.generation, Phase::Quiescing).unwrap();
    r.settle("finalize", DeliveryState::Finished).unwrap();
    r.transition("g", g.generation, Phase::Verifying).unwrap();
    r.record_active("g", g.generation, 100).unwrap();
    r.transition("g", g.generation, Phase::Repair).unwrap();
    r.prepare("g", g.generation, "lease", "repair", "fix failure")
        .unwrap();
    r.mark_sending("repair").unwrap();
    r.settle("repair", DeliveryState::Accepted).unwrap();
    let done = r.transition("g", g.generation, Phase::Running).unwrap();
    assert_eq!(done.rounds_used, 2);
    assert_eq!(done.active_ms, 300);
    assert_eq!(done.id, g.id);
}

#[test]
fn checkpoint_streak_and_next_readiness_commit_together_across_restarts() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let native = NativeIdentity {
        account_id: g.account_id.clone(),
        thread_id: g.thread_id.clone(),
        turn_id: "turn".into(),
        tool_call_id: "tool".into(),
    };
    let mut last = None;
    for n in 0..4 {
        r.transition("g", g.generation, Phase::Running).unwrap();
        let report = ExecutionReport {
            acceptance_plan: None,
            protocol_version: 1,
            report_id: format!("report-{n}"),
            goal_id: "g".into(),
            requirement_revision: 1,
            generation: g.generation,
            step_id: "same-step".into(),
            status: ReportStatus::Continue,
            summary: format!("different cosmetic summary {n}"),
            evidence: vec![],
        };
        let observed = r.runtime("g").unwrap();
        let (fresh, state, goal) = r
            .checkpoint(&report, &native, &"a".repeat(64), &observed)
            .unwrap();
        assert!(fresh);
        assert_eq!(state.same_step_streak, n);
        assert_eq!(
            goal.phase,
            if n == 3 {
                Phase::NeedsInput
            } else {
                Phase::Ready
            }
        );
        last = Some(report);
        drop(r);
        r = f.repo();
        assert_eq!(r.runtime("g").unwrap().same_step_streak, n);
    }
    let (fresh, state, goal) = r
        .checkpoint(
            &last.unwrap(),
            &native,
            &"a".repeat(64),
            &r.runtime("g").unwrap(),
        )
        .unwrap();
    assert!(!fresh);
    assert_eq!(state.same_step_streak, 3);
    assert_eq!(goal.phase, Phase::NeedsInput);
}

#[test]
fn generic_quota_waits_for_all_exhausted_model_buckets_to_recover() {
    use serde_json::json;
    let mut v = json!({
        "accountId": "a", "updatedAt": 100000,
        "rawLimits": {
            "codex": {"primary":{"usedPercent":0}},
            "special-model": {"primary":{"usedPercent":100,"resetsAt":200}}
        }
    });
    assert_eq!(
        evaluate_quota(&v, "a", "codex", 100001),
        QuotaDecision::Allowed
    );
    assert_eq!(
        evaluate_account_quota(&v, "a", 100001),
        QuotaDecision::Wait {
            next_at_ms: 200000,
            reason: "usage_limit".into()
        }
    );
    v["rawLimits"]["weekly-model"] = json!({"secondary":{"usedPercent":100,"resetsAt":300}});
    v["updatedAt"] = json!(200000);
    v["rawLimits"]["special-model"]["primary"]["usedPercent"] = json!(0);
    assert!(matches!(
        evaluate_account_quota(&v, "a", 200001),
        QuotaDecision::Wait { next_at_ms: 300000, .. }
    ));
    v["updatedAt"] = json!(300000);
    v["rawLimits"]["weekly-model"]["secondary"]["usedPercent"] = json!(0);
    assert_eq!(evaluate_account_quota(&v, "a", 300001), QuotaDecision::Allowed);
    v["rawLimits"]["weekly-model"]["secondary"]["usedPercent"] = json!(null);
    assert!(matches!(
        evaluate_account_quota(&v, "a", 300001),
        QuotaDecision::Unknown(_)
    ));
}

#[test]
fn disconnections_retry_but_permission_and_account_changes_require_attention() {
    assert!(retryable_host_error("[delivery_unknown] connection closed"));
    assert!(retryable_host_error("原生连接超时"));
    assert!(!retryable_host_error("原生连接权限已变化"));
    assert!(!retryable_host_error("账户连接发生变化"));
    assert!(!retryable_host_error("autonomy_invalid_transition"));
}

#[test]
fn unknown_delivery_requires_explicit_evidence_and_adjudicates_only_once() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "d", "work").unwrap();
    r.mark_sending("d").unwrap();
    r.settle("d", DeliveryState::Unknown).unwrap();
    assert!(r
        .adjudicate_once("human", "g", g.control_revision, "d", true, "")
        .is_err());
    let resolved = r
        .adjudicate_once(
            "human",
            "g",
            g.control_revision,
            "d",
            true,
            "Confirmed the original native turn and its output",
        )
        .unwrap();
    assert_eq!(resolved.rounds_used, 1);
    assert_eq!(resolved.rounds_reserved, 0);
    assert_eq!(resolved.mode, Mode::Off);
    drop(r);
    let mut r = f.repo();
    let replay = r
        .adjudicate_once(
            "human",
            "g",
            g.control_revision,
            "d",
            true,
            "Confirmed the original native turn and its output",
        )
        .unwrap();
    assert_eq!(resolved, replay);
    assert!(r
        .adjudicate_once(
            "human",
            "g",
            g.control_revision,
            "d",
            false,
            "Confirmed the original native turn and its output"
        )
        .is_err());
}

#[test]
fn stale_timer_cannot_release_after_a_user_control_changes_generation() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let paused = r
        .control_once("pause", "g", g.control_revision, ControlAction::Pause)
        .unwrap();
    assert!(r.release_current("g", "lease", g.generation, true).is_err());
    assert!(r.claim_token("g").unwrap().is_some());
    r.release_current("g", "lease", paused.generation, true)
        .unwrap();
}
#[test]
fn verified_terminal_and_claim_release_are_one_commit() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.transition("g", g.generation, Phase::Running).unwrap();
    r.transition("g", g.generation, Phase::Quiescing).unwrap();
    r.transition("g", g.generation, Phase::Verifying).unwrap();
    let done = r
        .complete("g", g.generation, "lease", &"a".repeat(64))
        .unwrap();
    assert_eq!(done.phase, Phase::Completed);
    assert_eq!(done.mode, Mode::Off);
    assert!(r.claim_token("g").unwrap().is_none());
    drop(r);
    let mut r = f.repo();
    assert_eq!(r.get("g").unwrap(), done);
    assert_eq!(
        r.complete("g", g.generation, "lease", &"a".repeat(64))
            .unwrap(),
        done
    );
}

#[test]
fn archived_input_stages_inside_original_workspace_and_never_overwrites_changes() {
    let f = Fixture::new();
    let project = f.0.join("project");
    std::fs::create_dir(&project).unwrap();
    let source = f.0.join("requirements.txt");
    std::fs::write(&source, "original input").unwrap();
    let archive = f.0.join("data");
    let input = capture_artifact(&archive, &source, "requirements.txt").unwrap();
    std::fs::remove_file(source).unwrap();
    let staged = stage_artifacts(&project, "goal", &archive, std::slice::from_ref(&input)).unwrap();
    assert_eq!(
        std::fs::read_to_string(&staged[0]).unwrap(),
        "original input"
    );
    assert!(staged[0].starts_with(project.canonicalize().unwrap()));
    assert_eq!(
        stage_artifacts(&project, "goal", &archive, std::slice::from_ref(&input)).unwrap(),
        staged
    );
    std::fs::write(&staged[0], "user edit").unwrap();
    assert!(stage_artifacts(&project, "goal", &archive, std::slice::from_ref(&input)).is_err());
    assert_eq!(std::fs::read_to_string(&staged[0]).unwrap(), "user edit");
    assert!(stage_artifacts(&project, "../escape", &archive, &[input]).is_err());
}

#[test]
fn native_quota_recovery_requires_typed_sdk_error_not_prose() {
    use serde_json::json;
    assert!(retryable_native_failure(
        &json!({"codexErrorInfo":"usageLimitExceeded"})
    ));
    assert!(retryable_native_failure(
        &json!({"codexErrorInfo":"rateLimitExceeded"})
    ));
    assert!(retryable_native_failure(
        &json!({"codexErrorInfo":{"httpConnectionFailed":{"httpStatusCode":429}}})
    ));
    assert!(retryable_native_failure(
        &json!({"codexErrorInfo":{"responseStreamDisconnected":{"httpStatusCode":503}}})
    ));
    for error in [
        json!({"message":"UsageLimitExceeded"}),
        json!({"codexErrorInfo":"unauthorized"}),
        json!({"codexErrorInfo":{"httpConnectionFailed":{"httpStatusCode":401}}}),
        json!({"codexErrorInfo":"contextWindowExceeded"}),
    ] {
        assert!(!retryable_native_failure(&error));
    }
}
#[cfg(windows)]
#[test]
fn verifier_generation_guard_prevents_spawn_and_cancels_owned_tree() {
    let (_f, binding, logs) = verification_fixture("Start-Sleep -Seconds 10; exit 0");
    let denied = verify_checks_with_hooks(
        &binding,
        &logs,
        &binding.permissions,
        || Err::<(), _>("stale_generation".into()),
        || Ok(()),
    );
    assert_eq!(denied.unwrap_err(), "stale_generation");
    assert!(!logs.join("job-0.json").exists());
    let start = std::time::Instant::now();
    let cancelled = verify_checks_with_hooks(
        &binding,
        &logs,
        &binding.permissions,
        || Ok(()),
        || Err("stop_requested".into()),
    );
    assert_eq!(cancelled.unwrap_err(), "stop_requested");
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
    let proof: serde_json::Value =
        serde_json::from_slice(&std::fs::read(logs.join("job-0.json")).unwrap()).unwrap();
    assert!(named_job_drained(
        proof["name"]
            .as_str()
            .or_else(|| proof["jobName"].as_str())
            .unwrap()
    )
    .unwrap());
}
#[test]
fn only_exact_completed_native_tool_receipt_proves_controller_delivery() {
    use serde_json::json;
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let report = ExecutionReport {
        acceptance_plan: None,
        protocol_version: 1,
        report_id: "report".into(),
        goal_id: g.id.clone(),
        requirement_revision: g.requirement_revision,
        generation: g.generation,
        step_id: "step".into(),
        status: ReportStatus::Continue,
        summary: "work".into(),
        evidence: vec![],
    };
    let control = ControlResponse::new(&g, ControlDirective::Continue, "continue".into());
    let mut history = json!({"turns":[{"id":"turn","items":[{"id":"tool","type":"mcpToolCall","server":"linger","tool":"wait_for_user_input","status":"completed","arguments":{"executionReport":report},"result":{"structuredContent":{"kind":"controller","controller":control}}}]}]});
    assert_eq!(
        control_receipt(&history, &report, &control),
        Some(("turn".into(), "tool".into()))
    );
    history["turns"][0]["items"][0]["status"] = json!("inProgress");
    assert!(control_receipt(&history, &report, &control).is_none());
    history["turns"][0]["items"][0]["status"] = json!("completed");
    history["turns"][0]["items"][0]["arguments"]["executionReport"]["generation"] = json!(99);
    assert!(control_receipt(&history, &report, &control).is_none());
    history["turns"][0]["items"][0]["type"] = json!("agentMessage");
    assert!(control_receipt(&history, &report, &control).is_none());
}

#[test]
fn ready_work_fifo_survives_restart_and_skips_quota_and_stale_generations() {
    let f = Fixture::new();
    let mut r = f.repo();
    let first = ready(&mut r);
    let second = Goal::new("second", "account", "other-thread", "other task").unwrap();
    r.create("other-op", &second).unwrap();
    let second = r.set_mode("second", 0, Mode::Unattended).unwrap();
    r.transition("second", second.generation, Phase::Ready)
        .unwrap();
    r.acquire(
        "second",
        "second-lease",
        second.generation,
        &[Resource::named("independent").unwrap()],
    )
    .unwrap();
    let a = r
        .queue_model_work(&first.id, first.generation, &ExecutionState::default())
        .unwrap();
    let b = r
        .queue_model_work(&second.id, second.generation, &ExecutionState::default())
        .unwrap();
    assert!(a.queue_ticket < b.queue_ticket);
    drop(r);
    let mut r = f.repo();
    assert_eq!(r.model_queue_head().unwrap().as_deref(), Some("g"));
    assert_eq!(
        r.queue_model_work(&first.id, first.generation, &a)
            .unwrap()
            .queue_ticket,
        a.queue_ticket
    );
    r.transition("g", first.generation, Phase::WaitingQuota)
        .unwrap();
    assert_eq!(r.model_queue_head().unwrap().as_deref(), Some("second"));
    r.control_once(
        "pause-second",
        "second",
        second.control_revision,
        ControlAction::Pause,
    )
    .unwrap();
    assert_eq!(r.model_queue_head().unwrap(), None);
}

#[test]
fn restored_chat_context_is_ignored_by_normal_git_add() {
    let f = Fixture::new();
    let project = f.0.join("project");
    let archive = f.0.join("archive");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(&archive).unwrap();
    assert!(crate::commands::no_window_command("git")
        .args(["init", "--quiet"])
        .current_dir(&project)
        .status()
        .unwrap()
        .success());
    std::fs::write(project.join("deliverable.txt"), "visible").unwrap();
    let original = f.0.join("chat.json");
    std::fs::write(&original, "private original chat").unwrap();
    let artifact = capture_artifact(&archive, &original, "chat.json").unwrap();
    let staged = stage_artifacts(&project, "goal", &archive, &[artifact]).unwrap();
    assert!(staged[0].is_file());
    let output = crate::commands::no_window_command("git")
        .args(["add", "--dry-run", "."])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("deliverable.txt"));
    assert!(!text.contains(".linger-inputs"), "{text}");
    std::fs::write(project.join(".linger-inputs/.gitignore"), "user changes").unwrap();
    assert_eq!(
        stage_artifacts(&project, "goal", &archive, &[]).unwrap_err(),
        "autonomy_staged_ignore_changed"
    );
}

#[test]
fn stop_intent_survives_restart_and_rejects_resume() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "work", "payload")
        .unwrap();
    r.mark_sending("work").unwrap();
    r.settle("work", DeliveryState::Accepted).unwrap();
    r.transition("g", g.generation, Phase::Running).unwrap();
    let stopped = r
        .control_once("atomic-stop", "g", g.control_revision, ControlAction::Stop)
        .unwrap();
    drop(r);
    let mut r = f.repo();
    let state = r.runtime("g").unwrap();
    assert!(state.stop_requested);
    assert!(!state.pause_after_quiesce);
    assert_eq!(state.next_wake_at_ms, 0);
    assert_eq!(r.get("g").unwrap(), stopped);
    assert_eq!(
        r.control_once(
            "atomic-resume",
            "g",
            stopped.control_revision,
            ControlAction::Resume,
        )
        .unwrap_err(), "autonomy_stopping"
    );
    assert_eq!(
        r.control_once("atomic-stop", "g", g.control_revision, ControlAction::Stop)
            .unwrap(),
        stopped
    );
    assert_eq!(r.get("g").unwrap(), stopped);
    assert!(r.runtime("g").unwrap().stop_requested);
}

#[test]
fn drained_stop_commits_attention_and_clears_intent_together_after_restart() {
    let f = Fixture::new();
    let mut repo = f.repo();
    let g = ready(&mut repo);
    repo.prepare("g", g.generation, "lease", "work", "payload").unwrap();
    repo.mark_sending("work").unwrap();
    repo.settle("work", DeliveryState::Accepted).unwrap();
    repo.transition("g", g.generation, Phase::Running).unwrap();
    let stopping = repo.control_once("stop-then-attention", "g", g.control_revision, ControlAction::Stop).unwrap();
    let mut state = repo.runtime("g").unwrap();
    state.attention_after_quiesce = true;
    state.attention_reason = "必须检查最后一次执行的结果".into();
    repo.save_runtime("g", stopping.generation, &state).unwrap();
    assert_eq!(repo.finish_drained_stop("g", stopping.generation, &state).unwrap_err(), "autonomy_delivery_unsettled");
    repo.settle("work", DeliveryState::Finished).unwrap();
    repo.release_current("g", "lease", stopping.generation, true).unwrap();
    drop(repo);

    let mut repo = f.repo();
    assert!(repo.claim_token("g").unwrap().is_none());
    assert_eq!(repo.get("g").unwrap().phase, Phase::Quiescing);
    let state = repo.runtime("g").unwrap();
    assert!(state.stop_requested, "closing the claim must leave stop recovery durable");
    let settled = repo.finish_drained_stop("g", stopping.generation, &state).unwrap();
    assert_eq!(settled.phase, Phase::NeedsInput);
    drop(repo);

    let repo = f.repo();
    assert_eq!(repo.get("g").unwrap(), settled);
    let state = repo.runtime("g").unwrap();
    assert!(!state.stop_requested && !state.attention_after_quiesce);
    assert_eq!(state.message, "必须检查最后一次执行的结果");
}

#[test]
fn explicitly_resuming_a_manually_paused_goal_clears_takeover_after_restart() {
    let f = Fixture::new();
    let mut r = f.repo();
    let goal = ready(&mut r);
    let paused = r
        .control_once(
            "manual-pause-restart",
            "g",
            goal.control_revision,
            ControlAction::Pause,
        )
        .unwrap();
    let mut manual = r.runtime("g").unwrap();
    manual.manual_takeover = true;
    manual.pause_after_quiesce = true;
    r.save_runtime("g", paused.generation, &manual).unwrap();
    drop(r);
    let mut r = f.repo();
    let resumed = r
        .control_once(
            "manual-resume-restart",
            "g",
            paused.control_revision,
            ControlAction::Resume,
        )
        .unwrap();
    drop(r);
    let r = f.repo();
    assert_eq!(r.get("g").unwrap(), resumed);
    assert!(!r.runtime("g").unwrap().manual_takeover);
    assert!(!r.runtime("g").unwrap().pause_after_quiesce);
}
#[test]
fn delivery_adjudication_persists_its_pause_intent_atomically() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.prepare("g", g.generation, "lease", "unknown", "payload")
        .unwrap();
    r.mark_sending("unknown").unwrap();
    r.settle("unknown", DeliveryState::Unknown).unwrap();
    let result = r
        .adjudicate_once(
            "human",
            "g",
            g.control_revision,
            "unknown",
            true,
            "original turn inspected",
        )
        .unwrap();
    drop(r);
    let r = f.repo();
    let state = r.runtime("g").unwrap();
    assert!(state.stop_requested && state.pause_after_quiesce);
    assert!(!state.manual_takeover);
    assert_eq!(r.get("g").unwrap(), result);
}
#[test]
fn permanent_error_persists_cleanup_without_releasing_active_writer_or_slot() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.acquire(
        "g",
        "lease",
        g.generation,
        &[
            Resource::named("project").unwrap(),
            Resource::named("autonomy-slot:0").unwrap(),
        ],
    )
    .unwrap();
    r.transition("g", g.generation, Phase::Running).unwrap();
    let error = r
        .require_attention("g", g.generation, "permission revoked")
        .unwrap();
    drop(r);
    let mut r = f.repo();
    assert_eq!(error.phase, Phase::Quiescing);
    assert_eq!(error.mode, Mode::Off);
    let state = r.runtime("g").unwrap();
    assert!(state.stop_requested && state.attention_after_quiesce && state.pause_after_quiesce);
    assert_eq!(state.attention_reason, "permission revoked");
    assert!(r
        .acquire(
            "other",
            "other",
            1,
            &[Resource::named("autonomy-slot:0").unwrap()]
        )
        .is_err());
    let stopped = r
        .control_once(
            "explicit-stop",
            "g",
            g.control_revision,
            ControlAction::Stop,
        )
        .unwrap();
    assert!(!r.runtime("g").unwrap().attention_after_quiesce);
    assert!(r.require_attention("g", g.generation, "old error").is_err());
    assert_eq!(r.get("g").unwrap(), stopped);
    let budget_f = Fixture::new();
    let mut budget_repo = budget_f.repo();
    let budget = ready(&mut budget_repo);
    budget_repo
        .transition("g", budget.generation, Phase::Running)
        .unwrap();
    budget_repo
        .record_active("g", budget.generation, budget.max_active_ms)
        .unwrap();
    let attention = budget_repo
        .require_attention("g", budget.generation, "failure after budget cap")
        .unwrap();
    assert_eq!(attention.phase, Phase::BudgetExhausted);
    assert!(budget_repo.runtime("g").unwrap().stop_requested);
}
#[test]
fn permanent_error_cannot_interrupt_an_explicit_manual_takeover() {
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    let paused = r
        .control_once(
            "manual-pause",
            "g",
            g.control_revision,
            ControlAction::Pause,
        )
        .unwrap();
    let state = ExecutionState {
        manual_takeover: true,
        ..Default::default()
    };
    r.save_runtime("g", paused.generation, &state).unwrap();
    r.require_attention("g", paused.generation, "late probe failure")
        .unwrap();
    assert_eq!(r.get("g").unwrap(), paused);
    assert!(r.runtime("g").unwrap().manual_takeover);
    assert!(!r.runtime("g").unwrap().stop_requested);
}
#[test]
fn wall_clock_rollback_never_wraps_or_exhausts_budget() {
    assert_eq!(restart_elapsed_ms(1000, 2000), 0);
    assert_eq!(restart_elapsed_ms(i64::MIN, i64::MAX), 0);
    assert_eq!(restart_elapsed_ms(2000, 1000), 1000);
    let f = Fixture::new();
    let mut r = f.repo();
    let g = ready(&mut r);
    r.transition("g", g.generation, Phase::Running).unwrap();
    let billed = r
        .record_active("g", g.generation, restart_elapsed_ms(1000, 2000))
        .unwrap();
    assert_eq!(billed.active_ms, 0);
    assert_eq!(billed.phase, Phase::Running);
}
#[test]
fn artifact_fingerprint_covers_ignored_dist_and_explicit_build_outputs() {
    let f = Fixture::new();
    assert!(crate::commands::no_window_command("git")
        .args(["init", "--quiet"])
        .current_dir(&f.0)
        .status()
        .unwrap()
        .success());
    std::fs::write(f.0.join(".gitignore"), "dist/\ntarget/\n").unwrap();
    std::fs::write(f.0.join("source.txt"), "same source").unwrap();
    std::fs::create_dir(f.0.join("dist")).unwrap();
    std::fs::write(f.0.join("dist/result.txt"), "good").unwrap();
    let source = snapshot_workspace(&f.0).unwrap();
    let before = snapshot_artifacts(&f.0, &[]).unwrap();
    std::fs::write(f.0.join("dist/result.txt"), "changed").unwrap();
    assert_eq!(source, snapshot_workspace(&f.0).unwrap());
    assert_ne!(before.hash, snapshot_artifacts(&f.0, &[]).unwrap().hash);
    std::fs::create_dir(f.0.join("target")).unwrap();
    std::fs::write(f.0.join("target/app.exe"), "first").unwrap();
    let outputs = vec!["target/app.exe".into()];
    let first = snapshot_artifacts(&f.0, &outputs).unwrap();
    std::fs::write(f.0.join("target/app.exe"), "second").unwrap();
    assert_ne!(first.hash, snapshot_artifacts(&f.0, &outputs).unwrap().hash);
    assert!(snapshot_artifacts(&f.0, &["../outside".into()]).is_err());
    assert!(verify_outputs_present(&f.0, &["dist/missing".into()]).is_err());
}
#[cfg(windows)]
#[test]
fn passing_check_cannot_hide_a_mutation_to_gitignored_deliverable() {
    let (_f, binding, logs) =
        verification_fixture("Set-Content -LiteralPath dist/result.txt -Value changed; exit 0");
    let project = PathBuf::from(&binding.workspace);
    assert!(crate::commands::no_window_command("git")
        .args(["init", "--quiet"])
        .current_dir(&project)
        .status()
        .unwrap()
        .success());
    std::fs::write(project.join(".gitignore"), "dist/\n").unwrap();
    std::fs::create_dir(project.join("dist")).unwrap();
    std::fs::write(project.join("dist/result.txt"), "original").unwrap();
    assert!(matches!(
        verify_checks(&binding, &logs, &binding.permissions).unwrap(),
        VerificationOutcome::Stale { .. }
    ));
}

#[cfg(windows)]
#[test]
fn declared_outputs_allow_unrelated_ignored_runtime_logs_without_weakening_artifacts() {
    let (_f, mut binding, logs) =
        verification_fixture("Add-Content -LiteralPath logs/runtime.log -Value diagnostic; exit 0");
    let project = PathBuf::from(&binding.workspace);
    assert!(crate::commands::no_window_command("git")
        .args(["init", "--quiet"])
        .current_dir(&project)
        .status()
        .unwrap()
        .success());
    std::fs::write(project.join(".gitignore"), "dist/\nlogs/\n").unwrap();
    std::fs::create_dir(project.join("dist")).unwrap();
    std::fs::create_dir(project.join("logs")).unwrap();
    std::fs::write(project.join("dist/result.txt"), "stable deliverable").unwrap();
    std::fs::write(project.join("logs/runtime.log"), "initial").unwrap();
    binding.outputs = vec!["dist".into()];
    assert!(matches!(
        verify_checks(&binding, &logs, &binding.permissions).unwrap(),
        VerificationOutcome::Passed { .. }
    ));
}
