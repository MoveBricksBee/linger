//! Actual signed-in model pipeline; no simulated human acceptance.
use super::{candidates::transaction, repository::Repository, types::Request};
use std::{
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

#[test]
#[ignore = "uses the installed sign-in on an owned Node fixture, bounded by the autonomous task's 12 model turns"]
fn actual_autonomous_requirement_integrates_verified_node_source_without_user_acceptance() {
    let root = std::env::current_dir()
        .unwrap()
        .join("../.linger-recon/autonomous")
        .join(crate::store::gen_id("live-"));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let source = root.join("input");
    fs::create_dir(&source).unwrap();
    fs::write(
        source.join("calc.cjs"),
        "'use strict';\nexports.add=(a,b)=>a+b;\n",
    )
    .unwrap();
    let db = root.join("data/teams.db");
    let mut repo = Repository::open(&db).unwrap();
    let request=Request::SubmitAutonomousGoal{operation_id:"one-requirement".into(),session_id:"owned-autonomous-fixture".into(),source_path:source.to_string_lossy().into_owned(),requirement:"修改 calc.cjs 的 CommonJS 导出 add(a,b)：两个参数都必须是有限 number，否则抛 TypeError。拒绝字符串、null、undefined、NaN、Infinity、数组和对象。保留有限数值加法，包括负数、小数和零。只修改此项目，不新增依赖。交付提供 node 运行示例。".into()};
    let accepted = repo.execute(request.clone()).unwrap();
    let goal = accepted["goalId"].as_str().unwrap().to_string();
    assert_eq!(repo.execute(request).unwrap(), accepted);
    eprintln!("autonomous live evidence: {}", root.display());
    let stop = Arc::new(AtomicBool::new(false));
    let owned_stop = stop.clone();
    let owned_db = db.clone();
    let owned_goal = goal.clone();
    let handle = std::thread::spawn(move || {
        super::native_service::execute(&owned_db, &owned_goal, owned_stop)
    });
    let started = Instant::now();
    let mut phase = String::new();
    let mut timed_out = false;
    loop {
        let value = transaction(&mut repo, |tx| super::native_service::get(tx, &goal)).unwrap();
        let next = format!("{}: {}", value["phase"], value["message"]);
        if phase != next {
            eprintln!("{next}");
            phase = next;
        }
        if handle.is_finished() {
            break;
        }
        if started.elapsed() > Duration::from_secs(720) {
            stop.store(true, Ordering::Release);
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let result = handle.join().unwrap();
    let job = transaction(&mut repo, |tx| super::native_service::get(tx, &goal)).unwrap();
    fs::write(
        root.join("execution.json"),
        serde_json::to_vec_pretty(&job).unwrap(),
    )
    .unwrap();
    assert!(
        !timed_out,
        "autonomous deadline, evidence {}",
        root.display()
    );
    result.unwrap();
    assert_eq!(job["status"], "completed");
    let id = job["runId"].as_str().unwrap();
    let run = transaction(&mut repo, |tx| super::controller::get(tx, id)).unwrap();
    assert_eq!(run.delivery_status, "automated");
    let decisions = repo
        .execute(Request::RunDecisions { run_id: id.into() })
        .unwrap();
    assert!(decisions["decisions"].as_array().unwrap().is_empty());
    let p = run.pending_delivery.as_ref().unwrap();
    transaction(&mut repo, |tx| {
        super::integration::verify_receipt(
            tx,
            &run,
            &p.package_hash,
            run.execution_profile_hash.as_deref().unwrap(),
        )
    })
    .unwrap();
    assert_eq!(
        super::workspace::scan(&source).unwrap().tree_hash,
        run.candidate_hash
    );
    // A host-authored oracle independently verifies the requested behavior after integration.
    let output=crate::commands::no_window_command("node").arg("-e").arg("const a=require('node:assert/strict');const {add}=require('./calc.cjs');for(const x of [null,undefined,'2',NaN,Infinity,[],{}]){a.throws(()=>add(x,1),TypeError);a.throws(()=>add(1,x),TypeError);}a.equal(add(-2,3),1);a.equal(add(0,0),0);a.equal(add(.5,.25),.75);").current_dir(&source).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::write(root.join("result.json"),serde_json::to_vec_pretty(&serde_json::json!({"ok":true,"elapsedMs":started.elapsed().as_millis(),"goalId":goal,"runId":run.run_id,"attemptsUsed":run.attempts_used,"reworksUsed":run.reworks_used,"deliveryStatus":run.delivery_status,"sourceHash":run.candidate_hash,"packageHash":p.package_hash,"humanAcceptanceRecords":0,"independentHostOraclePassed":true})).unwrap()).unwrap();
}

#[test]
#[ignore = "signed-in native M2 decomposition + in-flight amendment; bounded by one goal's 12 cumulative turns"]
fn actual_m2_decomposes_modules_and_replans_a_running_supplement_before_verified_integration() {
    use serde_json::json;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join(".linger-recon/autonomous-m2")
        .join(crate::store::gen_id("live-"));
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let source = root.join("input");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("calc.cjs"), "exports.add=(a,b)=>a+b;\n").unwrap();
    fs::write(
        source.join("format.cjs"),
        "exports.label=value=>'value:'+value;\n",
    )
    .unwrap();
    let db = root.join("data/teams.db");
    let mut repo = Repository::open(&db).unwrap();
    let initial=repo.execute(Request::SubmitAutonomousGoal{operation_id:"m2-initial".into(),session_id:"m2-owned-conversation".into(),source_path:source.to_string_lossy().into_owned(),requirement:"完成两个独立模块。calc.cjs 的 CommonJS add(a,b) 必须只接受有限 number，否则抛 TypeError，保留负数、小数和零的加法。format.cjs 的 CommonJS label(value) 必须只接受有限 number，否则抛 TypeError；返回 value: 后接数字的字符串，保留零、负数和小数。不新增依赖，不修改项目外文件。提供 node 命令运行示例。".into()}).unwrap();
    let goal = initial["goalId"].as_str().unwrap().to_string();
    eprintln!("M2 native evidence {}", root.display());
    let stop = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let mut amended = false;
    let mut old_run = None;
    let mut phases = Vec::new();
    let mut phase = String::new();
    let mut final_job = serde_json::Value::Null;
    for _ in 0..3 {
        let db2 = db.clone();
        let goal2 = goal.clone();
        let stop2 = stop.clone();
        let handle =
            std::thread::spawn(move || super::native_service::execute(&db2, &goal2, stop2));
        while !handle.is_finished() {
            let job = transaction(&mut repo, |tx| super::native_service::get(tx, &goal)).unwrap();
            let next = format!(
                "v{} {}: {}",
                job["goal"]["revision"], job["phase"], job["message"]
            );
            if next != phase {
                eprintln!("{next}");
                phases.push(next.clone());
                phase = next;
            }
            if let Some(id) = job["runId"].as_str() {
                let run = transaction(&mut repo, |tx| super::controller::get(tx, id)).unwrap();
                if run.blocked_reason.as_deref() == Some("needs_input") {
                    eprintln!(
                        "M2 fixture needs input: {}",
                        serde_json::to_string(&run.tasks).unwrap()
                    );
                    stop.store(true, Ordering::Release);
                }
            }
            if !amended {
                if let Some(id) = job["runId"].as_str() {
                    let run = transaction(&mut repo, |tx| super::controller::get(tx, id)).unwrap();
                    let first_done = run
                        .tasks
                        .iter()
                        .any(|t| t.status == super::run_types::TaskStatus::Passed);
                    let writing = run.tasks.iter().any(|t| {
                        t.status == super::run_types::TaskStatus::Running
                            && t.attempts.last().is_some_and(|a| {
                                a.send_status == super::run_types::SendStatus::Accepted
                            })
                    });
                    if first_done && writing {
                        assert!(
                            run.tasks.len() >= 2,
                            "separate modules must be semantically decomposed"
                        );
                        let request=Request::AmendAutonomousGoal{operation_id:"m2-live-supplement".into(),session_id:"m2-owned-conversation".into(),goal_id:goal.clone(),expected_requirement_revision:1,supplement:"追加要求：calc.cjs 再导出 multiply(a,b)，两个参数也只能是有限 number，否则抛 TypeError；保留零、负数和小数的乘法。原 add 和 label 要求继续保留。运行示例包括 multiply(2,3) 得到 6。".into()};
                        let ack = repo.execute(request.clone()).unwrap();
                        assert_eq!(ack["requirementRevision"], 2);
                        assert_eq!(repo.execute(request).unwrap(), ack);
                        old_run = Some(id.to_string());
                        amended = true;
                        eprintln!("M2 supplement accepted during native writer {id}");
                    }
                }
            }
            if started.elapsed() > Duration::from_secs(900) {
                stop.store(true, Ordering::Release);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let result = handle.join().unwrap();
        final_job = transaction(&mut repo, |tx| super::native_service::get(tx, &goal)).unwrap();
        fs::write(
            root.join("execution.json"),
            serde_json::to_vec_pretty(&final_job).unwrap(),
        )
        .unwrap();
        fs::write(
            root.join("phases.json"),
            serde_json::to_vec_pretty(&phases).unwrap(),
        )
        .unwrap();
        result.unwrap_or_else(|e| panic!("{e}, evidence {}", root.display()));
        if final_job["status"] != "queued" {
            break;
        }
    }
    assert!(
        amended,
        "never observed two decomposed implementation turns; evidence {}",
        root.display()
    );
    assert_eq!(final_job["status"], "completed");
    assert_eq!(final_job["goal"]["revision"], 2);
    let old_id = old_run.unwrap();
    let old = transaction(&mut repo, |tx| super::controller::get(tx, &old_id)).unwrap();
    assert_eq!(old.delivery_status, "superseded");
    assert!(!old.delivered());
    let id = final_job["runId"].as_str().unwrap();
    let run = transaction(&mut repo, |tx| super::controller::get(tx, id)).unwrap();
    assert_ne!(id, old_id);
    assert_eq!(run.delivery_status, "automated");
    assert!(run.attempts_used <= 12);
    assert!(run.attempts_used > old.attempts_used);
    assert!(run.tasks.len() >= 2);
    let decisions = repo
        .execute(Request::RunDecisions { run_id: id.into() })
        .unwrap();
    assert!(decisions["decisions"].as_array().unwrap().is_empty());
    let output=crate::commands::no_window_command("node").arg("-e").arg("const a=require('node:assert/strict');const {add,multiply}=require('./calc.cjs');const {label}=require('./format.cjs');for(const x of [null,undefined,'2',NaN,Infinity,[],{}]){for(const f of [add,multiply]){a.throws(()=>f(x,1),TypeError);a.throws(()=>f(1,x),TypeError);}a.throws(()=>label(x),TypeError);}a.equal(add(-2,3),1);a.equal(add(.5,.25),.75);a.equal(multiply(2,3),6);a.equal(multiply(0,7),0);a.equal(multiply(-2,.5),-1);a.equal(label(0),'value:0');a.equal(label(-2),'value:-2');a.equal(label(.5),'value:0.5');").current_dir(&source).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        super::workspace::scan(&source).unwrap().tree_hash,
        run.candidate_hash
    );
    fs::write(root.join("result.json"),serde_json::to_vec_pretty(&json!({"ok":true,"goalId":goal,"requirementRevision":2,"oldRunId":old_id,"runId":run.run_id,"oldRunStatus":old.delivery_status,"decomposedTasks":run.tasks.len(),"attemptsUsed":run.attempts_used,"oldAttemptsUsed":old.attempts_used,"reworksUsed":run.reworks_used,"elapsedMs":started.elapsed().as_millis(),"sourceHash":run.candidate_hash,"humanAcceptanceRecords":0,"independentHostOraclePassed":true})).unwrap()).unwrap();
}

#[test]
#[ignore = "zero-model regression: requires LINGER_M2_RETEST_ROOT naming an owned stopped M2 fixture"]
fn actual_m2_rechecks_owned_nested_node_verifier_without_model_calls() {
    use super::native_quality::{Recipe, Worker};
    let root = std::path::PathBuf::from(
        std::env::var("LINGER_M2_RETEST_ROOT").expect("owned stopped M2 fixture required"),
    )
    .canonicalize()
    .unwrap();
    let owned = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join(".linger-recon/autonomous-m2")
        .canonicalize()
        .unwrap();
    assert!(root.starts_with(owned));
    let mut repo = Repository::open(&root.join("data/teams.db")).unwrap();
    let raw: String = repo
        .connection
        .query_row("SELECT body FROM dev_team_goal_execution", [], |r| r.get(0))
        .unwrap();
    let job: super::native_service::Job = serde_json::from_str(&raw).unwrap();
    assert!(matches!(job.status.as_str(), "blocked" | "cancelled"));
    let id = job.run_id.unwrap();
    let run = transaction(&mut repo, |tx| super::controller::get(tx, &id)).unwrap();
    let path = super::candidates::active_path(&mut repo, &run).unwrap();
    let env = super::native_env::Environment::discover(&repo.data_root).unwrap();
    let worker = Worker::new(env.clone(), env.control.join("quality")).unwrap();
    let mut recipe: Recipe =
        serde_json::from_slice(&fs::read(env.control.join(format!("recipe-{id}.json"))).unwrap())
            .unwrap();
    let verifier = recipe
        .task_verifiers
        .iter()
        .find(|v| v.check_id == "task-calc-multiply")
        .unwrap()
        .clone();
    recipe.test_file = verifier.test_file;
    recipe.verifier_hash = verifier.verifier_hash;
    recipe.task_verifiers.clear();
    recipe.work_plan = None;
    let before = super::workspace::scan(&path).unwrap().tree_hash;
    let (code, executed, passed, failed, skipped, log_hash) =
        worker.execute(&path, &recipe).unwrap();
    assert_eq!((code, executed, passed, failed, skipped), (0, 3, 3, 0, 0));
    assert_eq!(before, super::workspace::scan(&path).unwrap().tree_hash);
    fs::write(root.join("nested-node-retest.json"),serde_json::to_vec_pretty(&serde_json::json!({"ok":true,"modelCalls":0,"executed":executed,"passed":passed,"failed":failed,"skipped":skipped,"logHash":log_hash,"verifierHash":recipe.verifier_hash,"historicalRunReopened":false})).unwrap()).unwrap();
}
