//! Opt-in real-client integration. All projects and user decisions here are test fixtures.
use super::{
    candidates::transaction, operator::Goal, repository::Repository, run_types::*, types::*, Result,
};
use std::{
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
struct Execution {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<Result<()>>>,
}
impl Drop for Execution {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
#[test]
#[ignore = "uses the installed ChatGPT sign-in and up to 8 native model turns on a known owned fixture"]
fn actual_native_team_delivers_an_independently_checked_node_fix() {
    let root = std::env::temp_dir().join(crate::store::gen_id("linger-team-live-"));
    let source = root.join("input");
    fs::create_dir_all(&source).unwrap();
    let original = "'use strict';\nexports.add=(a,b)=>a+b;\n";
    fs::write(source.join("calc.cjs"), original).unwrap();
    let db = root.join("data/teams.db");
    let mut repo = Repository::open(&db).unwrap();
    let roles = builtin_roles();
    let members = ["builtin-backend", "builtin-test", "builtin-review"]
        .iter()
        .map(|id| {
            let r = roles.iter().find(|r| r.role_id == *id).unwrap();
            Member {
                member_id: r.role_id.clone(),
                name: r.name.clone(),
                role_ref: RoleRef {
                    role_id: r.role_id.clone(),
                    revision: r.revision,
                },
                client: "chatgpt".into(),
                model_preference: String::new(),
                capabilities: r.capabilities.clone(),
                owned_paths: vec![".".into()],
                accepting_tasks: true,
            }
        })
        .collect();
    repo.execute(Request::SaveTeam {
        operation_id: "save-live-team".into(),
        team: Team {
            team_id: "live-team".into(),
            revision: 0,
            name: "真实本机执行测试团队".into(),
            brief: "仅测试输入，人工验收由测试驱动模拟".into(),
            members,
            archived: false,
        },
    })
    .unwrap();
    repo.execute(Request::ImportProject {
        operation_id: "import-live-project".into(),
        project_id: "live-project".into(),
        name: "Known Node fixture".into(),
        source_path: source.to_string_lossy().into_owned(),
    })
    .unwrap();
    let goal:Goal=serde_json::from_value(repo.execute(Request::SaveGoal{operation_id:"save-live-goal".into(),goal:Goal{goal_id:"live-goal".into(),revision:0,title:"Fix finite number validation".into(),requirement:"修改 calc.cjs 的 CommonJS 导出 add(a,b)：两个参数必须都是有限 number，否则抛 TypeError；字符串、null、undefined、NaN、Infinity、数组和对象都应被拒绝。保留有限数值加法，包括负数、小数和零。不新增依赖。".into(),project_id:"live-project".into(),team_id:"live-team".into(),team_revision:1,max_attempts:8,max_reworks:2,max_duration_ms:720000}}).unwrap()).unwrap();
    repo.execute(Request::StartGoal {
        operation_id: "start-live-goal".into(),
        goal_id: goal.goal_id.clone(),
        expected_goal_revision: goal.revision,
    })
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let worker_db = db.clone();
    let worker_goal = goal.goal_id.clone();
    let mut execution = Execution {
        stop,
        handle: Some(std::thread::spawn(move || {
            super::native_service::execute(&worker_db, &worker_goal, worker_stop)
        })),
    };
    eprintln!("live fixture root: {}", root.display());
    let started = Instant::now();
    let mut previous = String::new();
    let mut accepted = false;
    loop {
        assert!(
            started.elapsed() < Duration::from_secs(780),
            "live fixture timed out: {}",
            root.display()
        );
        let job = transaction(&mut repo, |tx| {
            super::native_service::get(tx, &goal.goal_id)
        })
        .unwrap();
        let phase = job["phase"].as_str().unwrap_or("");
        if previous != phase {
            eprintln!("live phase: {} {}", phase, job["message"]);
            previous = phase.into();
        }
        if job["status"] == "blocked" {
            panic!(
                "native integration blocked: {} (evidence {})",
                job["message"],
                root.display()
            )
        }
        if let Some(id) = job["runId"].as_str() {
            let run = transaction(&mut repo, |tx| super::controller::get(tx, id)).unwrap();
            if run.pending_delivery.is_some() && !accepted {
                let proposal = run.pending_delivery.clone().unwrap();
                let package =
                    super::delivery::get_verified(&mut repo, id, &proposal.package_hash).unwrap();
                assert_ne!(
                    fs::read_to_string(std::path::Path::new(&package.path).join("source/calc.cjs"))
                        .unwrap(),
                    original
                );
                assert_eq!(
                    fs::read_to_string(source.join("calc.cjs")).unwrap(),
                    original
                );
                assert!(run.tasks.iter().all(|t| t.status == TaskStatus::Passed));
                for (index, requirement_id) in run
                    .plan
                    .quality_policy
                    .manual_acceptance_ids
                    .iter()
                    .enumerate()
                {
                    let latest =
                        transaction(&mut repo, |tx| super::controller::get(tx, id)).unwrap();
                    repo.execute(Request::RecordAcceptance{operation_id:format!("fixture-simulated-desktop-decision-{index}"),run_id:id.into(),expected_revision:latest.revision,requirement_id:requirement_id.clone(),candidate_hash:proposal.candidate_hash.clone(),package_hash:proposal.package_hash.clone(),accepted:true,note:"Known integration fixture only: test driver simulates desktop acceptance after physical package verification".into()}).unwrap();
                }
                accepted = true;
            }
            if run.status == RunStatus::Blocked {
                eprintln!("live run blocked: {:?}", run.blocked_reason);
            }
            if run.delivery_status == "accepted" {
                assert!(accepted);
                assert!(run.attempts_used <= 8);
                break;
            }
        }
        if execution.handle.as_ref().unwrap().is_finished() {
            let result = execution.handle.take().unwrap().join().unwrap();
            panic!(
                "native execution ended early: {result:?}; evidence {}",
                root.display()
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let result = execution.handle.take().unwrap().join().unwrap();
    assert!(result.is_ok(), "{result:?}");
    eprintln!("live native delivery passed: {}", root.display());
}

#[test]
#[ignore = "uses the installed ChatGPT sign-in and at most 3 additional native turns (8 prior + 3 <= 11); requires LINGER_RELAY_RETEST_INPUT"]
fn actual_native_team_repairs_real_relay_persistence() {
    use super::{
        native_env::{file_hash, Environment},
        native_quality::{Recipe, Worker},
        workspace,
    };
    use serde_json::json;
    use std::path::{Component, Path, PathBuf};

    const PRIOR_NATIVE_TURNS: u32 = 8;
    const MAX_ADDITIONAL_NATIVE_TURNS: u32 = 3;
    const TOTAL_NATIVE_TURN_LIMIT: u32 = 11;
    const FROZEN_INPUT_HASH: &str =
        "dd1d040a276322827a53a071dab35c046a91ef7857df9b6b1699172b35054ea9";
    const FROZEN_MOBILE_HASH: &str =
        "d04421dd4d4a2c9d91588b1e3b1d83dea3de2a48cb558c778bb7be74b940e502";
    const FIXED_CHECK_HASH: &str =
        "93d3c8fa54dc745944c37a1421dc088d931fd71f3cb5e7f1e34496f6411e0b77";
    const FROZEN_INPUT_PATH: &str =
        r"C:\Users\Administrator\AppData\Local\Temp\linger-team-real-relay-1793009983197-0\input";

    fn no_links(path: &Path) {
        assert!(path.is_absolute());
        assert!(!path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir)));
        for ancestor in path.ancestors() {
            let metadata = fs::symlink_metadata(ancestor).unwrap();
            assert!(
                !metadata.file_type().is_symlink(),
                "link in frozen input path"
            );
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                assert_eq!(
                    metadata.file_attributes() & 0x400,
                    0,
                    "reparse point in frozen input path"
                );
            }
        }
    }

    fn facts(c: &(i32, u32, u32, u32, u32, String)) -> serde_json::Value {
        json!({"exitCode":c.0,"executed":c.1,"passed":c.2,"failed":c.3,"skipped":c.4,"logHash":c.5})
    }
    fn passed(c: &(i32, u32, u32, u32, u32, String), minimum: u32) -> bool {
        c.0 == 0 && c.1 >= minimum && c.2 == c.1 && c.3 == 0 && c.4 == 0
    }
    fn official_47(
        repo: &mut Repository,
        run: &TeamRun,
        proposal: &DeliveryProposal,
    ) -> serde_json::Value {
        use super::quality::{
            self as q, CheckEvidence, DeliveryEvidence, ReviewEvidence, VerificationScope,
        };
        fn all_47(checks: &[CheckEvidence]) {
            assert!(!checks.is_empty());
            assert!(checks.iter().all(|c| c.executed >= 47
                && c.passed == c.executed
                && c.failed == 0
                && c.skipped == 0
                && c.exit_code == 0));
        }
        let proof = transaction(repo, |tx| {
            super::controller::evidence(tx, &run.run_id, &proposal.evidence_id)
        })
        .unwrap();
        let candidate: Vec<CheckEvidence> =
            serde_json::from_value(proof["checks"].clone()).unwrap();
        let delivery: DeliveryEvidence = serde_json::from_value(proof["delivery"].clone()).unwrap();
        let review: ReviewEvidence = serde_json::from_value(proof["review"].clone()).unwrap();
        let binding = q::binding(&run.plan).unwrap();
        let environment = run.execution_profile_hash.as_deref().unwrap();
        q::verify_checks(
            &run.plan.quality_policy,
            &binding,
            &VerificationScope::Candidate,
            &run.candidate_hash,
            environment,
            &candidate,
        )
        .unwrap();
        q::verify_checks(
            &run.plan.quality_policy,
            &binding,
            &VerificationScope::Delivery {
                package_hash: proposal.package_hash.clone(),
            },
            &run.candidate_hash,
            environment,
            &delivery.clean_checks,
        )
        .unwrap();
        all_47(&candidate);
        all_47(&delivery.clean_checks);
        assert!(
            review.passed && review.blocking_findings == 0 && review.independent_readonly_context
        );
        assert_eq!(review.binding, binding);
        assert_eq!(review.candidate_hash, run.candidate_hash);
        let mut tasks = Vec::new();
        for task in &run.tasks {
            assert_eq!(task.status, TaskStatus::Passed);
            let attempt = task.attempts.last().unwrap();
            let scope = VerificationScope::Task {
                task_id: task.definition.id.clone(),
                dispatch_id: attempt.dispatch_id.clone(),
                input_manifest_hash: attempt.input_hash.clone(),
            };
            let evidence = run
                .evidence
                .iter()
                .find_map(|id| {
                    let value =
                        transaction(repo, |tx| super::controller::evidence(tx, &run.run_id, id))
                            .unwrap();
                    (value["taskId"] == task.definition.id
                        && value["dispatchId"] == attempt.dispatch_id)
                        .then_some(value)
                })
                .expect("current task evidence missing");
            let checks: Vec<CheckEvidence> =
                serde_json::from_value(evidence["checks"].clone()).unwrap();
            q::verify_selected(
                &run.plan.quality_policy,
                &binding,
                &scope,
                &task.definition.validation_check_ids,
                attempt.candidate_hash.as_deref().unwrap(),
                environment,
                &checks,
            )
            .unwrap();
            all_47(&checks);
            tasks.push(checks);
        }
        assert!(!tasks.is_empty());
        json!({"taskChecks":tasks,"candidateChecks":candidate,"cleanChecks":delivery.clean_checks,"review":review})
    }
    fn full_regression(
        env: &Environment,
        check_root: &Path,
        runner: &Path,
        recipe: &Recipe,
        mobile_fixture: &Path,
        mobile_fixture_hash: &str,
        source: &Path,
    ) -> Result<(i32, u32, u32, u32, u32, String)> {
        // Use the unmodified production event runner and its explicit supported
        // deadline. This extra recheck never signs controller quality evidence.
        if fs::read(runner).map_err(|e| e.to_string())? != include_bytes!("node_verifier.cjs")
            || file_hash(&recipe.test_file)? != recipe.verifier_hash
            || file_hash(mobile_fixture)? != mobile_fixture_hash
        {
            return Err("real_relay_fixed_verifier_changed".into());
        }
        // Preserve the unchanged test's relative web fixture in an exact source
        // copy, without adding anything to the sealed delivery package.
        let layout = check_root.join(crate::store::gen_id("integration-copy-"));
        let before = workspace::scan(source)?;
        let (source_copy, copied) = workspace::publish_copy(source, &layout, "relay")?;
        if before.files != copied.files || before.directories != copied.directories {
            return Err("real_relay_integration_copy_changed".into());
        }
        let web = layout.join("src-tauri/src/mobile/web");
        fs::create_dir_all(&web).map_err(|e| e.to_string())?;
        fs::write(
            web.join("index.html"),
            fs::read(mobile_fixture).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let temp = check_root.join(crate::store::gen_id("full-regression-"));
        fs::create_dir_all(&temp).map_err(|e| e.to_string())?;
        let temp = fs::canonicalize(&temp).map_err(|e| e.to_string())?;
        let mut rpc = env.rpc(
            &[source_copy.clone(), check_root.to_path_buf()],
            &[],
            &temp,
            true,
        )?;
        let result = rpc.request("command/exec", json!({
            "command":[super::native_env::display_path(&env.node),"--preserve-symlinks","--preserve-symlinks-main",super::native_env::display_path(runner),super::native_env::display_path(&recipe.test_file),"120000"],
            "cwd":super::native_env::display_path(&source_copy),"permissionProfile":"linger_role",
            "env":{"LINGER_CANDIDATE":super::native_env::display_path(&source_copy),"LINGER_TEST_TEMP":super::native_env::display_path(&temp),"TEMP":super::native_env::display_path(&temp),"TMP":super::native_env::display_path(&temp),"NODE_OPTIONS":null},
            "timeoutMs":125000,"outputBytesCap":128*1024
        }), Duration::from_secs(130));
        let settled = rpc.stop();
        let mut result = result?;
        settled?;
        result["integrationImportError"] =
            json!(fs::read_to_string(temp.join("import-error.txt")).ok());
        result["integrationSource"] = json!(source_copy);
        result["integrationSourceHash"] = json!(copied.tree_hash);
        result["mobileFixtureHash"] = json!(mobile_fixture_hash);
        if workspace::verify_published(&source_copy)? != copied
            || workspace::scan(source)? != before
        {
            return Err("real_relay_integration_input_mutated".into());
        }
        let log_hash = super::quality::fingerprint(&result)?;
        fs::write(
            temp.join("result.json"),
            serde_json::to_vec_pretty(&result).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        fs::create_dir_all(check_root.join("full-regression-logs")).map_err(|e| e.to_string())?;
        fs::write(
            check_root
                .join("full-regression-logs")
                .join(format!("{log_hash}.json")),
            serde_json::to_vec(&result).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Counts {
            version: u32,
            executed: u32,
            passed: u32,
            failed: u32,
            skipped: u32,
            failures: Vec<serde_json::Value>,
            #[serde(default)]
            test_details: Vec<serde_json::Value>,
            #[serde(default)]
            test_details_omitted: u32,
            #[serde(default)]
            duration_ms: f64,
        }
        let code = result["exitCode"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .unwrap_or(-1);
        match serde_json::from_str::<Counts>(result["stdout"].as_str().unwrap_or("")) {
            Ok(c)
                if c.version == 1
                    && c.executed <= 10000
                    && c.passed <= c.executed
                    && c.failures.len() <= 20
                    && c.test_details.len() <= 200
                    && c.test_details_omitted <= 10000
                    && c.duration_ms.is_finite()
                    && (0.0..=86_400_000.0).contains(&c.duration_ms) =>
            {
                Ok((code, c.executed, c.passed, c.failed, c.skipped, log_hash))
            }
            _ => Ok((-1, 0, 0, 1, 0, log_hash)),
        }
    }

    // The retry is bound to the previous complete broken input, not a mixture
    // of yesterday's relay and concurrently changing repository web assets.
    // This reads only the published input; it never opens or resumes its old DB.
    let supplied = PathBuf::from(
        std::env::var_os("LINGER_RELAY_RETEST_INPUT")
            .expect("set LINGER_RELAY_RETEST_INPUT explicitly; no case is selected automatically"),
    );
    no_links(&supplied);
    let frozen_input = fs::canonicalize(&supplied).unwrap();
    // The outer sandbox may redirect std::env::temp_dir(). This explicitly
    // selected, known legacy case remains fixed under the original local temp.
    no_links(Path::new(FROZEN_INPUT_PATH));
    assert_eq!(
        frozen_input,
        fs::canonicalize(FROZEN_INPUT_PATH).unwrap(),
        "retest input must be the explicitly authorized frozen case"
    );
    assert_eq!(frozen_input.file_name().unwrap(), "input");
    let frozen_case = frozen_input.parent().unwrap();
    assert_eq!(
        frozen_case.parent(),
        Some(
            fs::canonicalize(r"C:\Users\Administrator\AppData\Local\Temp")
                .unwrap()
                .as_path()
        )
    );
    let suffix = frozen_case
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("linger-team-real-relay-")
        .expect("not an owned real-relay case");
    assert!(!suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit() || c == '-'));
    let frozen_manifest = workspace::verify_published(&frozen_input).unwrap();
    assert_eq!(frozen_manifest.tree_hash, FROZEN_INPUT_HASH);
    assert_eq!(
        file_hash(&frozen_input.join("verification/relay-persistence.checks.cjs")).unwrap(),
        FIXED_CHECK_HASH
    );
    assert_eq!(
        fs::read(frozen_input.join("verification/relay-persistence.checks.cjs")).unwrap(),
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tools/fixtures/dev-team-certification/relay-persistence.checks.cjs"
        ))
        .replace("\r\n", "\n")
        .as_bytes()
    );
    let repository_source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("relay");
    let repository_original = workspace::scan(&repository_source).unwrap();
    let original_source = frozen_input.join("relay");
    let original = workspace::scan(&original_source).unwrap();
    let original_mobile_fixture = frozen_input.join("src-tauri/src/mobile/web/index.html");
    let mobile_fixture_hash = file_hash(&original_mobile_fixture).unwrap();
    assert_eq!(mobile_fixture_hash, FROZEN_MOBILE_HASH);
    let mobile_bytes = fs::read(&original_mobile_fixture).unwrap();
    let root = std::env::temp_dir().join(crate::store::gen_id("linger-team-real-relay-"));
    let (source, copied) = workspace::publish_copy(&frozen_input, &root, "input").unwrap();
    assert_eq!(copied, frozen_manifest);
    let baseline_relay = source.join("relay");
    assert_eq!(
        workspace::scan(&baseline_relay).unwrap().files,
        original.files
    );
    assert_eq!(
        workspace::scan(&baseline_relay).unwrap().directories,
        original.directories
    );
    eprintln!("real relay fixture root: {}", root.display());

    // Extra independent rechecks supplement the same immutable checks now present
    // in the formal project input; the writer owns only the two declared relay files.
    let fixed_root = root.join("independent-checks");
    fs::create_dir_all(&fixed_root).unwrap();
    let heldout_file = fixed_root.join("relay-persistence.checks.cjs");
    fs::write(
        &heldout_file,
        fs::read(frozen_input.join("verification/relay-persistence.checks.cjs")).unwrap(),
    )
    .unwrap();
    assert_eq!(file_hash(&heldout_file).unwrap(), FIXED_CHECK_HASH);
    let regression_file = fixed_root.join("relay-existing-regression.cjs");
    fs::write(
        &regression_file,
        concat!(
            "'use strict';\nconst path=require('node:path'),fs=require('node:fs'),os=require('node:os');\nconst {pathToFileURL}=require('node:url');\n",
            "// Library import skips a main check whose realpathSync(argv[1]) traverses the denied drive root.\nprocess.argv[1]='';\n",
            "// MXC redirects TEMP into its package; use the explicitly granted precreated test directory.\nos.tmpdir=()=>process.env.LINGER_TEST_TEMP;\n",
            "import(pathToFileURL(path.join(process.env.LINGER_CANDIDATE,'linger-relay.test.mjs')).href).catch(error=>{const detail=String(error&&error.stack||error).slice(0,4000);try{fs.writeFileSync(path.join(process.env.LINGER_TEST_TEMP,'import-error.txt'),detail)}catch{}console.error(detail);process.exitCode=1;});\n"
        ),
    )
    .unwrap();
    let long_runner = fixed_root.join("relay-full-regression-runner.cjs");
    fs::write(&long_runner, include_bytes!("node_verifier.cjs")).unwrap();
    let long_runner_hash = file_hash(&long_runner).unwrap();
    let mobile_fixture = fixed_root.join("fixtures/mobile-index.html");
    fs::create_dir_all(mobile_fixture.parent().unwrap()).unwrap();
    fs::write(&mobile_fixture, &mobile_bytes).unwrap();
    assert_eq!(file_hash(&mobile_fixture).unwrap(), mobile_fixture_hash);
    let recipe = |test_file: &Path, coverage: &str| Recipe {
        work_plan:None,task_verifiers:vec![],
        test_file: test_file.to_path_buf(),
        verifier_hash: file_hash(test_file).unwrap(),
        instructions: "Fixed integration checks; no model-authored test replacement".into(),
        coverage: coverage.into(),
        baseline_evidence: None,
    };
    let heldout = recipe(
        &heldout_file,
        "Persistence rollback, old file preservation and retry",
    );
    let regression = recipe(
        &regression_file,
        "All existing real relay node:test regressions",
    );
    let env = Environment::discover(&fixed_root).unwrap();
    let fixed = Worker::new(env.clone(), fixed_root.join("runner")).unwrap();
    let baseline_regression = full_regression(
        &env,
        &fixed_root,
        &long_runner,
        &regression,
        &mobile_fixture,
        &mobile_fixture_hash,
        &baseline_relay,
    )
    .unwrap();
    let baseline_heldout = fixed.execute(&baseline_relay, &heldout).unwrap();
    fs::write(
        root.join("independent-baseline.json"),
        serde_json::to_vec_pretty(&json!({
            "originalSource":original_source,"sourceSnapshot":source,
            "sourceHash":original.tree_hash,"projectInputHash":copied.tree_hash,"environmentHash":env.fingerprint().unwrap(),
            "regression":facts(&baseline_regression),"heldout":facts(&baseline_heldout),
            "regressionVerifierHash":regression.verifier_hash,"heldoutVerifierHash":heldout.verifier_hash,
            "runnerHash":long_runner_hash,"fullRegressionTimeoutMs":120000,
            "priorNativeTurns":PRIOR_NATIVE_TURNS,"maxAdditionalNativeTurns":MAX_ADDITIONAL_NATIVE_TURNS,"totalNativeTurnLimit":TOTAL_NATIVE_TURN_LIMIT,
            "frozenInput":frozen_input,"frozenInputHash":frozen_manifest.tree_hash,
            "repositorySource":repository_source,"repositorySourceHash":repository_original.tree_hash,
            "originalMobileFixture":original_mobile_fixture,"mobileFixtureHash":mobile_fixture_hash,
            "fullRegressionAdaptations":["library import skips main realpath check","os.tmpdir uses explicit owned test directory","exact source copy preserves original relative web fixture"]
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(
        baseline_regression.0 != 0 && baseline_regression.1 == 39
            && baseline_regression.2 == 38 && baseline_regression.3 == 1 && baseline_regression.4 == 0,
        "Current relay baseline must expose exactly the known static dependency gap before any model call; evidence {}",
        root.display()
    );
    assert!(
        baseline_heldout.0 != 0
            && baseline_heldout.1 == 8
            && baseline_heldout.2 == 4
            && baseline_heldout.3 == 4
            && baseline_heldout.4 == 0,
        "The fixed checks must expose a real baseline defect; evidence {}",
        root.display()
    );
    let baseline_raw: serde_json::Value = serde_json::from_slice(
        &fs::read(
            fixed_root
                .join("full-regression-logs")
                .join(format!("{}.json", baseline_regression.5)),
        )
        .unwrap(),
    )
    .unwrap();
    let baseline_counts: serde_json::Value =
        serde_json::from_str(baseline_raw["stdout"].as_str().unwrap()).unwrap();
    let failures = baseline_counts["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(
        failures[0]["name"],
        "phone script and stylesheet dependencies are forwarded without exposing arbitrary paths"
    );
    assert!(failures[0]["error"]
        .as_str()
        .unwrap()
        .contains("/format-assets/"));
    assert_eq!(workspace::scan(&source).unwrap().files, copied.files);

    let db = root.join("data/teams.db");
    let mut repo = Repository::open(&db).unwrap();
    let roles = builtin_roles();
    let members = ["builtin-backend", "builtin-test", "builtin-review"]
        .iter()
        .map(|id| {
            let role = roles.iter().find(|r| r.role_id == *id).unwrap();
            Member {
                member_id: role.role_id.clone(),
                name: role.name.clone(),
                role_ref: RoleRef {
                    role_id: role.role_id.clone(),
                    revision: role.revision,
                },
                client: "chatgpt".into(),
                model_preference: String::new(),
                capabilities: role.capabilities.clone(),
                owned_paths: if *id == "builtin-backend" {
                    vec![
                        "relay/user-commands.mjs".into(),
                        "relay/linger-relay.mjs".into(),
                    ]
                } else {
                    vec![".".into()]
                },
                accepting_tasks: true,
            }
        })
        .collect();
    repo.execute(Request::SaveTeam {
        operation_id: "save-real-relay-team".into(),
        team: Team {
            team_id: "real-relay-team".into(),
            revision: 0,
            name: "真实 Relay 项目验收团队".into(),
            brief: "独立测试、限双文件开发与只读审查；测试驱动模拟最终签收".into(),
            members,
            archived: false,
        },
    })
    .unwrap();
    repo.execute(Request::ImportProject {
        operation_id: "import-real-relay-project".into(),
        project_id: "real-relay-project".into(),
        name: "Real Linger relay source snapshot".into(),
        source_path: source.to_string_lossy().into_owned(),
    })
    .unwrap();
    let goal: Goal = serde_json::from_value(repo.execute(Request::SaveGoal {
        operation_id: "save-real-relay-goal".into(),
        goal: Goal {
            goal_id: "real-relay-goal".into(), revision: 0,
            title: "修复真实中继快捷指令持久化失败的一致性".into(),
            requirement: concat!(
                "这是实际Linger relay的完整Node集成输入：relay/是未改的真实服务源代码，src-tauri/src/mobile/web/index.html是原39回归所需的真实只读资产，verification/relay-persistence.checks.cjs是固定8项故障验收。只允许修改relay/user-commands.mjs与relay/linger-relay.mjs，其他源码、原39测试、固定8检查和资产均不可更改。修复createUserCommands持久化一致性：write/remove只在保存成功后发布内存；写入或rename失败时commands、updatedAt和旧文件字节完全保持故障前状态，清理失败临时文件，存储恢复后可重试；不能先删除旧文件再重试rename。保留纯内存模式、账号隔离、桌面权限/手机禁止、校验、单调时间戳和重启持久化，不修改外层已有HTTP500协议。另一个当前真实基线缺口是HTML直接依赖的4个静态路径未能转发：仅在relay/linger-relay.mjs的ANON_STATIC补入/format-assets/linger-format.css、/format-assets/linger-format.js、/format-assets/linger-chatgpt-mirror.js、/format-assets/linger-format-highlighter.js这4个精确白名单，不开放任意前缀或私有路径，不改变账号/API认证边界；不改HTML或测试。本次范围只认证这4个当前直接依赖，不包含动态import或真实浏览器业务操作。",
                "独立测试成员的职责是审查上述原39和固定8断言并冻结下面这个简短组合检查程序，不重写几百行重复测试，不删断言、不skip、不假造计数。成员原生工具network=false，不自行运行网络套或请求外网；宿主受限loopback验证器实际执行。每次正式检查预算120000ms，原39约60秒，不能按旧20秒拆掉慢测。宿主先验事实是当前输入原39中38通过1个phone dependencies测试失败，固定8中4通过4失败；组合基线应47 executed/42通过/5失败/0skip。这只说明真实缺陷，不能据此宣布最终通过。冻结后宿主必须在输入上实跑47并暴露上述5项失败，随后Task和当前Candidate各正式实跑全部47且0失败/跳过，Review必须读取当前Candidate的正式47证据；交付副本再正式实跑47。包后的额外独立复核不能替代这些正式检查。baselineExpectation应为fail。",
                "LINGER_TEST_TEMP根由宿主预建，只在其内mkdtemp子目录，不重复mkdir根。下面的os.tmpdir映射是MXC测试平台适配；清空argv[1]按库导入，避免main判断realpath遍历被拒绝的盘符根。组合程序可直接复用：const path=require('node:path'),os=require('node:os'),{pathToFileURL}=require('node:url');const root=process.env.LINGER_CANDIDATE;process.argv[1]='';os.tmpdir=()=>process.env.LINGER_TEST_TEMP;process.env.LINGER_CANDIDATE=path.join(root,'relay');require(path.join(root,'verification/relay-persistence.checks.cjs'));import(pathToFileURL(path.join(root,'relay/linger-relay.test.mjs')).href).catch(error=>{console.error(error);process.exitCode=1;});",
                "禁止安装依赖、部署、生产邮件/账号或生产文件；真实HTTP只在宿主loopback验证器中绑定127.0.0.1临时端口。只提供冻结检查、覆盖说明与启动复验指引，代码修复交给开发成员，最终由独立Reviewer核对需求和真实证据。"
            ).into(),
            project_id: "real-relay-project".into(), team_id: "real-relay-team".into(),
            team_revision: 1, max_attempts: 3, max_reworks: 0, max_duration_ms: 1_200_000,
        },
    }).unwrap()).unwrap();
    repo.execute(Request::StartGoal {
        operation_id: "start-real-relay-goal".into(),
        goal_id: goal.goal_id.clone(),
        expected_goal_revision: goal.revision,
    })
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = stop.clone();
    let worker_db = db.clone();
    let worker_goal = goal.goal_id.clone();
    let mut execution = Execution {
        stop,
        handle: Some(std::thread::spawn(move || {
            super::native_service::execute(&worker_db, &worker_goal, worker_stop)
        })),
    };
    let started = Instant::now();
    let mut previous = String::new();
    let mut accepted = false;
    loop {
        assert!(
            started.elapsed() < Duration::from_secs(1260),
            "Real relay team timed out: {}",
            root.display()
        );
        let job = transaction(&mut repo, |tx| {
            super::native_service::get(tx, &goal.goal_id)
        })
        .unwrap();
        let phase = job["phase"].as_str().unwrap_or("");
        if previous != phase {
            eprintln!("real relay phase: {} {}", phase, job["message"]);
            previous = phase.into();
        }
        assert_ne!(
            job["status"],
            "blocked",
            "Real relay team blocked: {}; evidence {}",
            job["message"],
            root.display()
        );
        if let Some(id) = job["runId"].as_str() {
            let run = transaction(&mut repo, |tx| super::controller::get(tx, id)).unwrap();
            if let Some(proposal) = run.pending_delivery.as_ref().filter(|_| !accepted) {
                assert!(run.attempts_used <= 3 && run.reworks_used == 0);
                let official = official_47(&mut repo, &run, proposal);
                let package =
                    super::delivery::get_verified(&mut repo, id, &proposal.package_hash).unwrap();
                let delivered = Path::new(&package.path).join("source");
                let actual = workspace::scan(&delivered).unwrap();
                assert_eq!(
                    actual.files.iter().map(|f| &f.path).collect::<Vec<_>>(),
                    copied.files.iter().map(|f| &f.path).collect::<Vec<_>>()
                );
                assert_eq!(actual.directories, copied.directories);
                let changed = actual
                    .files
                    .iter()
                    .zip(&copied.files)
                    .filter(|(after, before)| after != before)
                    .map(|(after, _)| after.path.clone())
                    .collect::<Vec<_>>();
                assert_eq!(
                    changed,
                    vec![
                        "relay/linger-relay.mjs".to_string(),
                        "relay/user-commands.mjs".to_string()
                    ]
                );
                let delivered_relay = delivered.join("relay");
                let delivery_regression = full_regression(
                    &env,
                    &fixed_root,
                    &long_runner,
                    &regression,
                    &mobile_fixture,
                    &mobile_fixture_hash,
                    &delivered_relay,
                )
                .unwrap();
                let delivery_heldout = fixed.execute(&delivered_relay, &heldout).unwrap();
                fs::write(root.join("independent-delivery.json"), serde_json::to_vec_pretty(&json!({
                    "runId":id,"packagePath":package.path,"packageHash":package.package_hash,
                    "candidateHash":proposal.candidate_hash,"changedFiles":changed,"officialQualityEvidence":official,
                    "regression":facts(&delivery_regression),"heldout":facts(&delivery_heldout),
                    "simulatedManualAcceptance":true,"modelAttemptsUsed":run.attempts_used,"reworksUsed":run.reworks_used,
                    "regressionVerifierHash":regression.verifier_hash,"heldoutVerifierHash":heldout.verifier_hash,
                    "runnerHash":long_runner_hash,"fullRegressionTimeoutMs":120000,
                    "priorNativeTurns":PRIOR_NATIVE_TURNS,"maxAdditionalNativeTurns":MAX_ADDITIONAL_NATIVE_TURNS,"totalNativeTurns":PRIOR_NATIVE_TURNS+run.attempts_used,"totalNativeTurnLimit":TOTAL_NATIVE_TURN_LIMIT,
                    "frozenInput":frozen_input,"frozenInputHash":frozen_manifest.tree_hash,
                    "originalMobileFixture":original_mobile_fixture,"mobileFixtureHash":mobile_fixture_hash
                })).unwrap()).unwrap();
                assert!(
                    passed(&delivery_regression, baseline_regression.1),
                    "Delivered relay regressions failed: {}",
                    root.display()
                );
                assert!(
                    passed(&delivery_heldout, baseline_heldout.1),
                    "Delivered relay fixed independent checks failed: {}",
                    root.display()
                );
                assert_eq!(workspace::scan(&original_source).unwrap(), original);
                assert_eq!(
                    workspace::scan(&repository_source).unwrap(),
                    repository_original
                );
                assert_eq!(
                    workspace::verify_published(&frozen_input).unwrap(),
                    frozen_manifest
                );
                assert_eq!(workspace::scan(&source).unwrap().files, copied.files);
                super::delivery::get_verified(&mut repo, id, &proposal.package_hash).unwrap();
                assert!(run
                    .tasks
                    .iter()
                    .all(|task| task.status == TaskStatus::Passed));
                for (index, requirement_id) in run
                    .plan
                    .quality_policy
                    .manual_acceptance_ids
                    .iter()
                    .enumerate()
                {
                    let latest =
                        transaction(&mut repo, |tx| super::controller::get(tx, id)).unwrap();
                    repo.execute(Request::RecordAcceptance {
                        operation_id: format!("real-relay-simulated-desktop-decision-{index}"),
                        run_id: id.into(), expected_revision: latest.revision,
                        requirement_id: requirement_id.clone(), candidate_hash: proposal.candidate_hash.clone(),
                        package_hash: proposal.package_hash.clone(), accepted: true,
                        note: "Integration test driver simulates desktop acceptance only after fixed independent persistence checks and all existing relay regressions pass; this is not human business sign-off".into(),
                    }).unwrap();
                }
                accepted = true;
            }
            if run.delivery_status == "accepted" {
                assert!(accepted);
                assert!(run.attempts_used <= 3 && run.reworks_used == 0);
                fs::write(root.join("real-relay-result.json"), serde_json::to_vec_pretty(&json!({
                    "runId":run.run_id,"status":run.status,"deliveryStatus":run.delivery_status,
                    "modelAttemptsUsed":run.attempts_used,"reworksUsed":run.reworks_used,
                    "priorNativeTurns":PRIOR_NATIVE_TURNS,"maxAdditionalNativeTurns":MAX_ADDITIONAL_NATIVE_TURNS,"totalNativeTurns":PRIOR_NATIVE_TURNS+run.attempts_used,"totalNativeTurnLimit":TOTAL_NATIVE_TURN_LIMIT,
                    "environmentHash":run.execution_profile_hash,"originalSourceHash":original.tree_hash,
                    "originalSourceUnchanged":workspace::scan(&original_source).unwrap()==original,
                    "frozenInput":frozen_input,"frozenInputHash":frozen_manifest.tree_hash,
                    "repositorySource":repository_source,"repositorySourceHash":repository_original.tree_hash,
                    "repositorySourceUnchanged":workspace::scan(&repository_source).unwrap()==repository_original,
                    "simulatedManualAcceptance":true,"humanBusinessSignoff":false
                })).unwrap()).unwrap();
                break;
            }
        }
        if execution.handle.as_ref().unwrap().is_finished() {
            let result = execution.handle.take().unwrap().join().unwrap();
            panic!(
                "Real relay execution ended early: {result:?}; evidence {}",
                root.display()
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let result = execution.handle.take().unwrap().join().unwrap();
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(workspace::scan(&original_source).unwrap(), original);
    assert_eq!(
        workspace::scan(&repository_source).unwrap(),
        repository_original
    );
    assert_eq!(
        workspace::verify_published(&frozen_input).unwrap(),
        frozen_manifest
    );
    eprintln!("real relay native delivery passed: {}", root.display());
}

#[test]
#[ignore = "zero-model supplemental evidence only; requires LINGER_RELAY_EVIDENCE_ROOT pointing to a stopped owned real-relay case"]
fn actual_native_relay_supplemental_evidence_without_model_turns() {
    use super::{
        candidates::Origin,
        native_env::{file_hash, Environment},
        native_quality::{verified_check_log, Recipe, Worker},
        projects::Project,
        quality::{self as q, CheckEvidence, VerificationScope},
        workspace,
    };
    use rusqlite::{Connection, OpenFlags};
    use serde_json::{json, Value};
    use std::{
        collections::BTreeMap,
        path::{Component, Path, PathBuf},
    };

    fn no_links(path: &Path) {
        assert!(path.is_absolute());
        assert!(!path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir)));
        for ancestor in path.ancestors() {
            let metadata = fs::symlink_metadata(ancestor).unwrap();
            assert!(!metadata.file_type().is_symlink(), "link in evidence path");
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                assert_eq!(
                    metadata.file_attributes() & 0x400,
                    0,
                    "reparse point in evidence path"
                );
            }
        }
    }
    fn inside(root: &Path, path: &Path) -> PathBuf {
        no_links(path);
        let resolved = fs::canonicalize(path).unwrap();
        assert!(
            resolved.starts_with(root) && resolved != root,
            "evidence path escapes its owned case"
        );
        resolved
    }
    fn database_hashes(root: &Path) -> BTreeMap<String, Option<String>> {
        [
            "teams.db",
            "teams.db-wal",
            "teams.db-shm",
            "teams.db-journal",
        ]
        .into_iter()
        .map(|name| {
            let path = root.join("data").join(name);
            let hash = if path.exists() {
                no_links(&path);
                Some(file_hash(&path).unwrap())
            } else {
                None
            };
            (name.to_string(), hash)
        })
        .collect()
    }
    fn check_facts(counts: &(i32, u32, u32, u32, u32, String)) -> Value {
        json!({"exitCode":counts.0,"executed":counts.1,"passed":counts.2,"failed":counts.3,"skipped":counts.4,"logHash":counts.5})
    }
    fn real_check(
        run: &TeamRun,
        recipe: &Recipe,
        environment: &str,
        check_id: &str,
        scope: VerificationScope,
        counts: &(i32, u32, u32, u32, u32, String),
    ) -> CheckEvidence {
        let policy = run
            .plan
            .quality_policy
            .checks
            .iter()
            .find(|c| c.id == check_id)
            .unwrap();
        assert_eq!(policy.verifier_hash, recipe.verifier_hash);
        CheckEvidence {
            binding: q::binding(&run.plan).unwrap(),
            scope,
            check_id: check_id.into(),
            candidate_hash: run.candidate_hash.clone(),
            policy_hash: q::fingerprint(&run.plan.quality_policy).unwrap(),
            verifier_hash: recipe.verifier_hash.clone(),
            environment_hash: environment.into(),
            log_hash: counts.5.clone(),
            exit_code: counts.0,
            executed: counts.1,
            passed: counts.2,
            failed: counts.3,
            skipped: counts.4,
        }
    }
    fn all_47(counts: &(i32, u32, u32, u32, u32, String)) {
        assert!(
            counts.0 == 0 && counts.1 == 47 && counts.2 == 47 && counts.3 == 0 && counts.4 == 0
        );
    }

    let supplied = PathBuf::from(
        std::env::var_os("LINGER_RELAY_EVIDENCE_ROOT")
            .expect("set LINGER_RELAY_EVIDENCE_ROOT explicitly; no case is selected automatically"),
    );
    no_links(&supplied);
    assert!(fs::metadata(&supplied).unwrap().is_dir());
    let legacy_root = fs::canonicalize(&supplied).unwrap();
    let temp_root = fs::canonicalize(std::env::temp_dir()).unwrap();
    assert_eq!(legacy_root.parent(), Some(temp_root.as_path()));
    let name = legacy_root.file_name().unwrap().to_str().unwrap();
    let suffix = name
        .strip_prefix("linger-team-real-relay-")
        .expect("not an owned real-relay case");
    assert!(!suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit() || c == '-'));
    let before_database = database_hashes(&legacy_root);
    let legacy_db = inside(&legacy_root, &legacy_root.join("data/teams.db"));

    let report_root = std::env::temp_dir().join(crate::store::gen_id("linger-relay-supplemental-"));
    fs::create_dir(&report_root).unwrap();
    no_links(&report_root);
    eprintln!(
        "supplemental real relay evidence root: {}",
        report_root.display()
    );
    // Query a byte-for-byte snapshot read-only. Even SQLite WAL/SHM reader files
    // are confined to the new report root; the legacy database is never opened.
    let db_snapshot_root = report_root.join("legacy-db-snapshot");
    fs::create_dir(&db_snapshot_root).unwrap();
    for (name, hash) in &before_database {
        if hash.is_some() {
            let from = inside(&legacy_root, &legacy_root.join("data").join(name));
            fs::copy(&from, db_snapshot_root.join(name)).unwrap();
            assert_eq!(
                Some(file_hash(&db_snapshot_root.join(name)).unwrap()),
                hash.clone()
            );
        }
    }
    assert_eq!(database_hashes(&legacy_root), before_database);
    let connection = Connection::open_with_flags(
        db_snapshot_root.join("teams.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .unwrap();
    let application_id: i64 = connection
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .unwrap();
    assert_eq!(application_id, 0x4c544d31, "not a Linger teams database");
    let run_bodies = {
        let mut query = connection
            .prepare("SELECT body FROM dev_team_runs")
            .unwrap();
        let bodies = query
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        bodies
    };
    assert_eq!(
        run_bodies.len(),
        1,
        "explicit case must contain exactly one run"
    );
    let run: TeamRun = serde_json::from_str(&run_bodies[0]).unwrap();
    assert_ne!(run.delivery_status, "accepted");
    assert_eq!(run.status, RunStatus::Blocked);
    assert_eq!(
        run.tasks.len(),
        1,
        "supplemental harness supports one sealed current task"
    );
    let task = &run.tasks[0];
    assert!(matches!(
        task.status,
        TaskStatus::Passed | TaskStatus::Failed
    ));
    if task.status == TaskStatus::Failed {
        assert_eq!(run.blocked_reason.as_deref(), Some("verification_failed"));
    }
    let attempt = task.attempts.last().unwrap();
    assert!(attempt.native_terminal && attempt.write_settled);
    assert_eq!(
        attempt.candidate_hash.as_deref(),
        Some(run.candidate_hash.as_str())
    );
    let origin_body: String = connection
        .query_row(
            "SELECT body FROM dev_team_run_origins WHERE run_id=?1",
            [&run.run_id],
            |r| r.get(0),
        )
        .unwrap();
    let origin: Origin = serde_json::from_str(&origin_body).unwrap();
    assert_eq!(origin.checkpoint_hash, run.candidate_hash);
    assert_eq!(origin.plan_hash, q::fingerprint(&run.plan).unwrap());
    let project_body: String = connection
        .query_row(
            "SELECT body FROM dev_team_projects WHERE id=?1",
            [&origin.project_id],
            |r| r.get(0),
        )
        .unwrap();
    let project: Project = serde_json::from_str(&project_body).unwrap();
    let goal_body: String = connection
        .query_row(
            "SELECT body FROM dev_team_goals WHERE id=?1 AND revision=?2",
            rusqlite::params![origin.goal_id, i64::try_from(origin.goal_revision).unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    let goal: Goal = serde_json::from_str(&goal_body).unwrap();
    let legacy_job: String = connection
        .query_row(
            "SELECT body FROM dev_team_goal_execution WHERE goal_id=?1",
            [&origin.goal_id],
            |r| r.get(0),
        )
        .unwrap();
    let legacy_task_evidence = run
        .evidence
        .iter()
        .filter_map(|id| {
            let body: String = connection
                .query_row(
                    "SELECT body FROM dev_team_evidence WHERE run_id=?1 AND id=?2",
                    rusqlite::params![run.run_id, id],
                    |r| r.get(0),
                )
                .unwrap();
            let value: Value = serde_json::from_str(&body).unwrap();
            (value["taskId"] == task.definition.id && value["dispatchId"] == attempt.dispatch_id)
                .then_some(value)
        })
        .collect::<Vec<_>>();
    assert!(!legacy_task_evidence.is_empty());
    drop(connection);

    let old_input = inside(&legacy_root, Path::new(&project.baseline_path));
    let old_candidate = inside(&legacy_root, Path::new(&origin.checkpoint_path));
    let input_manifest = workspace::verify_published(&old_input).unwrap();
    let candidate_manifest = workspace::verify_published(&old_candidate).unwrap();
    assert_eq!(input_manifest.tree_hash, run.plan.baseline_hash);
    assert_eq!(project.manifest, input_manifest);
    assert_eq!(candidate_manifest.tree_hash, run.candidate_hash);
    let verifier_root = legacy_root
        .join("data/files/native-control/verifiers")
        .join(q::fingerprint(&goal).unwrap());
    let design_path = inside(&legacy_root, &verifier_root.join("design.json"));
    let frozen_script = inside(&legacy_root, &verifier_root.join("acceptance.cjs"));
    let design: Value = serde_json::from_slice(&fs::read(&design_path).unwrap()).unwrap();
    let frozen_bytes = fs::read(&frozen_script).unwrap();
    let verifier_hash = file_hash(&frozen_script).unwrap();
    assert_eq!(
        design["proposal"]["testScript"]
            .as_str()
            .unwrap()
            .as_bytes(),
        frozen_bytes
    );
    assert_eq!(design["verifierHash"], verifier_hash);
    assert!(design["session"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(design["turn"].as_str().is_some_and(|s| !s.is_empty()));
    let designer = run
        .members
        .iter()
        .find(|m| Some(m.member.member_id.as_str()) == design["memberId"].as_str())
        .unwrap();
    assert!(designer.member.capabilities.contains(&Capability::Verify));
    assert!(!designer
        .member
        .capabilities
        .iter()
        .any(|c| matches!(c, Capability::EditCandidate | Capability::Integrate)));
    assert!(run
        .plan
        .quality_policy
        .checks
        .iter()
        .all(|c| c.verifier_hash == verifier_hash));
    // Final review rejection can reset the task to Failed without invalidating
    // its already-persisted, settled output. Validate that historical fact;
    // never relabel the legacy task or write new evidence into its database.
    let old_scope = VerificationScope::Task {
        task_id: task.definition.id.clone(),
        dispatch_id: attempt.dispatch_id.clone(),
        input_manifest_hash: attempt.input_hash.clone(),
    };
    let old_environment = run.execution_profile_hash.as_deref().unwrap();
    for body in &legacy_task_evidence {
        let checks: Vec<CheckEvidence> = serde_json::from_value(body["checks"].clone()).unwrap();
        assert!(!checks.is_empty());
        assert!(checks.iter().all(|c| c.executed == 47
            && c.passed == 47
            && c.failed == 0
            && c.skipped == 0
            && c.exit_code == 0));
        q::verify_selected(
            &run.plan.quality_policy,
            &q::binding(&run.plan).unwrap(),
            &old_scope,
            &task.definition.validation_check_ids,
            &run.candidate_hash,
            old_environment,
            &checks,
        )
        .unwrap();
        let logs = legacy_root.join("data/files/native-control/quality/logs");
        for check in &checks {
            inside(&legacy_root, &logs.join(format!("{}.json", check.log_hash)));
            verified_check_log(&logs, check).unwrap();
        }
    }
    let (baseline_copy, baseline_copied) =
        workspace::publish_copy(&old_input, &report_root, "baseline").unwrap();
    let (candidate_copy, candidate_copied) =
        workspace::publish_copy(&old_candidate, &report_root, "candidate").unwrap();
    assert_eq!(baseline_copied, input_manifest);
    assert_eq!(candidate_copied, candidate_manifest);
    let changed = candidate_copied
        .files
        .iter()
        .filter(|after| {
            baseline_copied
                .files
                .iter()
                .find(|before| before.path == after.path)
                != Some(*after)
        })
        .map(|e| e.path.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        changed,
        vec![
            "relay/linger-relay.mjs".to_string(),
            "relay/user-commands.mjs".to_string()
        ]
    );
    assert_eq!(candidate_copied.files.len(), baseline_copied.files.len());
    assert_eq!(candidate_copied.directories, baseline_copied.directories);
    let checks_root = report_root.join("checks");
    fs::create_dir(&checks_root).unwrap();
    let new_script = checks_root.join("legacy-frozen-acceptance.cjs");
    fs::write(&new_script, &frozen_bytes).unwrap();
    assert_eq!(file_hash(&new_script).unwrap(), verifier_hash);
    let mut recipe = Recipe {
        work_plan:None,task_verifiers:vec![],
        test_file: new_script,
        verifier_hash: verifier_hash.clone(),
        instructions: design["proposal"]["launchInstructions"]
            .as_str()
            .unwrap()
            .into(),
        coverage: format!(
            "{}\nImplementation: {}",
            design["proposal"]["coverage"].as_str().unwrap(),
            design["proposal"]["implementationInstructions"]
                .as_str()
                .unwrap()
        ),
        baseline_evidence: None,
    };
    let environment = Environment::discover(&report_root).unwrap();
    let certificate = super::native_certification::certify(&environment).unwrap();
    let new_environment = environment.fingerprint().unwrap();
    assert_eq!(certificate.profile_hash(), new_environment);
    let worker_root = report_root.join("quality");
    let worker = Worker::new(environment, worker_root.clone()).unwrap();
    eprintln!("supplemental baseline verification: 47 original checks, no model turn");
    let baseline = worker.execute(&baseline_copy, &recipe).unwrap();
    assert!(
        baseline.0 != 0
            && baseline.1 == 47
            && baseline.2 == 42
            && baseline.3 == 5
            && baseline.4 == 0
    );
    recipe.baseline_evidence = Some(
        worker
            .baseline_proof(&run.plan.baseline_hash, &recipe, &baseline.5)
            .unwrap(),
    );
    eprintln!("supplemental task-output verification: sealed candidate, no model turn");
    let task_result = worker.execute(&candidate_copy, &recipe).unwrap();
    all_47(&task_result);
    let task_scope = VerificationScope::Task {
        task_id: task.definition.id.clone(),
        dispatch_id: attempt.dispatch_id.clone(),
        input_manifest_hash: attempt.input_hash.clone(),
    };
    let task_checks = task
        .definition
        .validation_check_ids
        .iter()
        .map(|id| {
            real_check(
                &run,
                &recipe,
                &new_environment,
                id,
                task_scope.clone(),
                &task_result,
            )
        })
        .collect::<Vec<_>>();
    let task_logs = task_checks
        .iter()
        .map(|check| verified_check_log(&worker_root.join("logs"), check).unwrap())
        .collect::<Vec<_>>();
    eprintln!("supplemental candidate verification: distinct invocation, no model turn");
    let candidate_result = worker.execute(&candidate_copy, &recipe).unwrap();
    all_47(&candidate_result);
    let candidate_checks = run
        .plan
        .quality_policy
        .checks
        .iter()
        .map(|check| {
            real_check(
                &run,
                &recipe,
                &new_environment,
                &check.id,
                VerificationScope::Candidate,
                &candidate_result,
            )
        })
        .collect::<Vec<_>>();
    let mut supplemental_view = run.clone();
    supplemental_view.execution_profile_hash = Some(new_environment.clone());
    // This audit-only view describes today's successful revalidation. The
    // legacy run and its Failed task remain byte-for-byte unchanged.
    supplemental_view.tasks[0].status = TaskStatus::Passed;
    let bundle = worker
        .review_input_bundle(&supplemental_view, &recipe, &candidate_checks, &task_logs)
        .unwrap();
    for (label, result) in [
        ("baseline", &baseline),
        ("task", &task_result),
        ("candidate", &candidate_result),
    ] {
        let log =
            super::native_quality::read_verified_log(&worker_root.join("logs"), &result.5).unwrap();
        let counts: Value = serde_json::from_str(log["stdout"].as_str().unwrap()).unwrap();
        assert_eq!(counts["testDetails"].as_array().unwrap().len(), 47);
        assert_eq!(counts["testDetailsOmitted"], 0);
        assert!(counts["durationMs"]
            .as_f64()
            .is_some_and(|n| n.is_finite() && n >= 0.0));
        fs::write(
            report_root.join(format!("{label}-readable-log.json")),
            serde_json::to_vec_pretty(&log).unwrap(),
        )
        .unwrap();
    }
    let bundle_path = report_root.join("supplemental-review-input.json");
    fs::write(&bundle_path, serde_json::to_vec_pretty(&bundle).unwrap()).unwrap();
    assert_eq!(database_hashes(&legacy_root), before_database);
    assert_eq!(
        workspace::verify_published(&old_input).unwrap(),
        input_manifest
    );
    assert_eq!(
        workspace::verify_published(&old_candidate).unwrap(),
        candidate_manifest
    );
    assert_eq!(
        workspace::verify_published(&baseline_copy).unwrap(),
        input_manifest
    );
    assert_eq!(
        workspace::verify_published(&candidate_copy).unwrap(),
        candidate_manifest
    );
    assert_eq!(file_hash(&frozen_script).unwrap(), verifier_hash);
    let report = json!({
        "kind":"supplemental_candidate_evidence","modelTurnsStarted":0,"reviewerStarted":false,"reviewerJudgment":null,
        "legacyRunUnchanged":true,"legacyDatabaseHashes":before_database,"legacyRoot":legacy_root,
        "legacyRunId":run.run_id,"legacyRunStatus":run.status,"legacyDeliveryStatus":run.delivery_status,
        "legacyTaskStatus":task.status,"supplementalAuditViewTaskStatus":supplemental_view.tasks[0].status,
        "supplementalTaskStatusReason":"fresh zero-model revalidation only; not a rewrite of the historical task status",
        "legacyRunAccepted":false,"legacyAttemptsUsed":run.attempts_used,"legacyReworksUsed":run.reworks_used,
        "legacyRunBodyHash":q::fingerprint(&run_bodies[0]).unwrap(),"legacyGoalExecutionBodyHash":q::fingerprint(&legacy_job).unwrap(),
        "legacyEnvironmentHash":run.execution_profile_hash,"supplementalEnvironmentHash":new_environment,
        "newEnvironmentCertificate":certificate.evidence(),"inputHash":input_manifest.tree_hash,"candidateHash":candidate_manifest.tree_hash,
        "candidateCopy":candidate_copy,"changedFiles":changed,"frozenVerifierHash":verifier_hash,
        "legacyDesignRecord":design_path,"legacyDesignRecordHash":file_hash(&design_path).unwrap(),
        "baseline":check_facts(&baseline),"supplementalTaskOutputRecheck":check_facts(&task_result),"supplementalCandidateRecheck":check_facts(&candidate_result),
        "taskRecheckScope":task_scope,"legacyTaskEvidenceHistoricalOnly":legacy_task_evidence,
        "taskEvidenceWasReexecutedNow":true,"legacyTaskEvidenceWasNotRewritten":true,
        "reviewInputBundle":bundle_path,"reviewInputBundleHash":file_hash(&bundle_path).unwrap(),
        "cleanPackageCreated":false,"humanBusinessSignoff":false,"legacyRunRemainsUnverified":true,
        "note":"This is fresh zero-model evidence under a new environment. It does not repair, approve, accept, resume, recharge or alter the legacy run. No Reviewer/thread/turn is started."
    });
    let report_path = report_root.join("supplemental-evidence-report.json");
    fs::write(&report_path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    eprintln!(
        "zero-model supplemental evidence complete: {}",
        report_path.display()
    );
}
