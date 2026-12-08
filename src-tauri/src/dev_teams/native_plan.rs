//! Independent pre-implementation test design, frozen before the writer starts.
use super::{
    candidates::transaction,
    native_env::Environment,
    native_quality::{BaselineEvidence, Recipe, Worker},
    native_service::{save, update, Job},
    native_turn::Turn,
    projects::Project,
    quality,
    repository::Repository,
    run_types::RunMember,
    types::{Capability, Team},
    Result,
};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
pub(super) fn member(repo: &mut Repository, team: &Team, cap: Capability) -> Result<RunMember> {
    let m =
        team.members
            .iter()
            .find(|m| {
                m.accepting_tasks
                    && m.capabilities.contains(&cap)
                    && (cap != Capability::Verify
                        || !m.capabilities.iter().any(|c| {
                            matches!(c, Capability::EditCandidate | Capability::Integrate)
                        }))
            })
            .ok_or("team_role_unavailable")?
            .clone();
    transaction(repo, |tx| {
        let raw: String = tx
            .query_row(
                "SELECT body FROM dev_team_roles WHERE id=?1 AND revision=?2",
                params![
                    m.role_ref.role_id,
                    i64::try_from(m.role_ref.revision).map_err(|_| "team_revision_limit")?
                ],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        let role = serde_json::from_str(&raw).map_err(|_| "team_invalid_stored_data")?;
        Ok(RunMember { member: m, role })
    })
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Design {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work_plan: Option<super::semantic_plan::WorkPlan>,
    status: String,
    summary: String,
    test_script: String,
    coverage: String,
    implementation_instructions: String,
    launch_instructions: String,
    baseline_expectation: String,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DesignRecord {
    session: String,
    turn: String,
    member_id: String,
    proposal: Design,
    // Completed records from the original publisher already contain the exact script.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verifier_hash: Option<String>,
}
fn script_hash(script: &[u8]) -> String {
    format!("{:x}", Sha256::digest(script))
}
fn validate_record(record: &DesignRecord, team: &Team) -> Result<()> {
    for identity in [&record.session, &record.turn, &record.member_id] {
        super::types::text(identity, 256, true).map_err(|_| "team_native_planning_schema")?;
    }
    if !team.members.iter().any(|m| {
        m.member_id == record.member_id
            && m.accepting_tasks
            && m.capabilities.contains(&Capability::Verify)
            && !m
                .capabilities
                .iter()
                .any(|c| matches!(c, Capability::EditCandidate | Capability::Integrate))
    }) {
        return Err("team_native_planning_member_mismatch".into());
    }
    let d = &record.proposal;
    if d.status != "completed" || !matches!(d.baseline_expectation.as_str(), "fail" | "pass") {
        return Err("team_native_planning_schema".into());
    }
    for (text, max) in [
        (&d.test_script, 48000),
        (&d.coverage, 8000),
        (&d.implementation_instructions, 8000),
        (&d.launch_instructions, 4000),
    ] {
        super::types::text(text, max, true)?;
    }
    if record
        .verifier_hash
        .as_ref()
        .is_some_and(|hash| *hash != script_hash(d.test_script.as_bytes()))
    {
        return Err("team_verifier_changed".into());
    }
    Ok(())
}
fn decode_record(raw: &[u8], team: &Team) -> Result<DesignRecord> {
    if raw.len() > 128 * 1024 {
        return Err("team_native_planning_schema".into());
    }
    let record = serde_json::from_slice(raw).map_err(|_| "team_native_planning_schema")?;
    validate_record(&record, team)?;
    Ok(record)
}
// std::fs::rename replaces an existing destination. A committed verifier must never
// be replaced, including a destination appearing between the existence check and commit.
fn commit_stage(stage: &Path, path: &Path) -> Result<()> {
    // Recovery may find a complete stage whose writer died just before sync_all.
    fs::OpenOptions::new()
        .write(true)
        .open(stage)
        .and_then(|file| file.sync_all())
        .map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn MoveFileExW(source: *const u16, destination: *const u16, flags: u32) -> i32;
        }
        let source: Vec<u16> = stage.as_os_str().encode_wide().chain(Some(0)).collect();
        let destination: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // MOVEFILE_WRITE_THROUGH, without MOVEFILE_REPLACE_EXISTING.
        if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 8) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
    }
    #[cfg(not(windows))]
    {
        // Atomic no-replace publication on other filesystems; the stage is on the same volume.
        fs::hard_link(stage, path).map_err(|e| e.to_string())?;
        fs::remove_file(stage).map_err(|e| e.to_string())?;
        fs::File::open(path.parent().ok_or("team_native_planning_schema")?)
            .and_then(|directory| directory.sync_all())
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}
fn publish_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let stage = path.with_extension("preparing");
    let mut f = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&stage)
        .map_err(|e| e.to_string())?;
    f.write_all(bytes).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    drop(f);
    commit_stage(&stage, path)
}
fn publish_record(root: &Path, record: &DesignRecord, team: &Team) -> Result<()> {
    validate_record(record, team)?;
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let path = root.join("design.json");
    if path.exists() {
        let existing = decode_record(&fs::read(&path).map_err(|e| e.to_string())?, team)?;
        return if existing == *record {
            Ok(())
        } else {
            Err("team_native_design_changed".into())
        };
    }
    publish_file(
        &path,
        &serde_json::to_vec_pretty(record).map_err(|e| e.to_string())?,
    )
}
fn recover_record(root: &Path, team: &Team) -> Result<Option<DesignRecord>> {
    let path = root.join("design.json");
    match fs::read(&path) {
        Ok(raw) => return decode_record(&raw, team).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    // Never invent authorship for the old script-first crash state, or pay for a
    // second proposal which cannot safely replace that orphaned script.
    if root.join("acceptance.cjs").exists() {
        return Err("team_native_design_missing_for_verifier".into());
    }
    let stage = path.with_extension("preparing");
    match fs::read(&stage) {
        Ok(raw) => {
            if raw.len() <= 128 * 1024
                && serde_json::from_slice::<DesignRecord>(&raw).is_err_and(|e| e.is_eof())
            {
                // An interrupted stage is not a committed record and must not poison retries.
                fs::remove_file(stage).map_err(|e| e.to_string())?;
                return Ok(None);
            }
            let record = decode_record(&raw, team)?;
            commit_stage(&stage, &path)?;
            Ok(Some(record))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
fn reconcile_script(root: &Path, record: &DesignRecord) -> Result<Recipe> {
    let d = &record.proposal;
    let file = root.join("acceptance.cjs");
    match fs::read(&file) {
        Ok(raw) if raw != d.test_script.as_bytes() => return Err("team_verifier_changed".into()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            publish_file(&file, d.test_script.as_bytes())?;
        }
        Err(e) => return Err(e.to_string()),
    }
    let hash = super::native_env::file_hash(&file)?;
    if hash != script_hash(d.test_script.as_bytes()) {
        return Err("team_verifier_changed".into());
    }
    let mut task_verifiers = Vec::new();
    if let Some(plan) = &d.work_plan {
        for task in &plan.tasks {
            super::types::id(&task.id)?;
            super::types::text(&task.test_script, 16000, true)?;
            let path = root.join(format!("task-{}.cjs", task.id));
            if path.exists() {
                if fs::read(&path).map_err(|e| e.to_string())? != task.test_script.as_bytes() {
                    return Err("team_verifier_changed".into());
                }
            } else {
                publish_file(&path, task.test_script.as_bytes())?;
            }
            task_verifiers.push(super::semantic_plan::TaskVerifier {
                check_id: format!("task-{}", task.id),
                verifier_hash: script_hash(task.test_script.as_bytes()),
                test_file: path,
            });
        }
    }
    Ok(Recipe {
        work_plan: d.work_plan.clone(),
        task_verifiers,
        test_file: file,
        verifier_hash: hash,
        instructions: d.launch_instructions.clone(),
        coverage: format!(
            "{}\nImplementation: {}",
            d.coverage, d.implementation_instructions
        ),
        baseline_evidence: None,
    })
}
pub(super) fn design(
    repo: &mut Repository,
    job: &mut Job,
    env: &Environment,
    project: &Project,
    stop: &AtomicBool,
) -> Result<Recipe> {
    let mut feedback = None;
    for attempt in 0..2 {
        match design_once(repo, job, env, project, stop, feedback.as_deref()) {
            Err(error)
                if attempt == 0
                    && (error.starts_with("team_semantic_")
                        || matches!(
                            error.as_str(),
                            "team_dependency_cycle"
                                | "team_invalid_dependency"
                                | "team_unknown_requirement"
                                | "team_uncovered_requirement"
                                | "team_native_planning_schema"
                        )) =>
            {
                feedback = Some(error);
            }
            result => return result,
        }
    }
    Err("team_native_planning_schema".into())
}
fn design_once(
    repo: &mut Repository,
    job: &mut Job,
    env: &Environment,
    project: &Project,
    stop: &AtomicBool,
    feedback: Option<&str>,
) -> Result<Recipe> {
    super::amendments::ensure_goal_current(repo, &job.goal)?;
    if (crate::store::now_ms() as u64).saturating_sub(job.started_at_ms) >= job.goal.max_duration_ms
    {
        return Err("team_budget_exhausted".into());
    }
    if let Some(question) = &job.question {
        return Err(format!("team_planning_needs_input:{question}"));
    }
    let seed = super::amendments::seed(repo, &job.goal)?;
    let design_path = seed
        .as_ref()
        .map(|s| s.path.as_str())
        .unwrap_or(&project.baseline_path);
    let root = env
        .control
        .join("verifiers")
        .join(quality::fingerprint(&job.goal)?);
    if let Some(record) = recover_record(&root, &job.team)? {
        if let Some(work) = &record.proposal.work_plan {
            work.validate_executable_scope(Path::new(design_path))?;
            work.validate(
                &job.goal.requirement,
                &member(repo, &job.team, Capability::EditCandidate)?.member,
            )?;
        }
        let mut recipe = reconcile_script(&root, &record)?;
        recipe.baseline_evidence = Some(baseline(
            repo,
            job,
            env,
            project,
            &recipe,
            &record.proposal.baseline_expectation,
        )?);
        return Ok(recipe);
    }
    if job.model_calls.saturating_add(2) >= job.goal.max_attempts {
        return Err("team_budget_exhausted".into());
    }
    let tester = member(repo, &job.team, Capability::Verify)?;
    update(
        repo,
        job,
        "planning",
        "测试成员正在根据原始需求制定独立验收检查",
    )?;
    job.model_calls += 1;
    transaction(repo, |tx| save(tx, job))?;
    let automatic = transaction(repo, |tx| {
        super::autonomous::for_goal(tx, &job.goal.goal_id)
    })?
    .is_some();
    let mut schema = json!({"type":"object","additionalProperties":false,"required":["status","summary","testScript","coverage","implementationInstructions","launchInstructions","baselineExpectation"],"properties":{
        "status":{"type":"string","enum":["completed","needs_input"]},"summary":{"type":"string"},"testScript":{"type":"string"},"coverage":{"type":"string"},"implementationInstructions":{"type":"string"},"launchInstructions":{"type":"string"},"baselineExpectation":{"type":"string","enum":["fail","pass"]}}});
    if automatic {
        schema["required"]
            .as_array_mut()
            .unwrap()
            .push(json!("workPlan"));
        schema["properties"]["workPlan"] = json!({"type":"object","additionalProperties":false,"required":["requirements","tasks"],"properties":{
            "requirements":{"type":"array","maxItems":32,"items":{"type":"object","additionalProperties":false,"required":["id","text","sourceQuotes"],"properties":{"id":{"type":"string"},"text":{"type":"string"},"sourceQuotes":{"type":"array","items":{"type":"string"}}}}},
            "tasks":{"type":"array","maxItems":8,"items":{"type":"object","additionalProperties":false,"required":["id","instructions","ownedPaths","dependsOn","requirementIds","testScript"],"properties":{"id":{"type":"string"},"instructions":{"type":"string"},"ownedPaths":{"type":"array","items":{"type":"string"}},"dependsOn":{"type":"array","items":{"type":"string"}},"requirementIds":{"type":"array","items":{"type":"string"}},"testScript":{"type":"string"}}}}}});
    }
    let inventory = super::workspace::scan(Path::new(design_path))?;
    let history = super::amendments::history(repo, &job.goal.goal_id)?;
    let extra = if automatic {
        " Also produce workPlan: semantic acceptance requirements with exact sourceQuotes copied from originalRequirement, covering EVERY non-whitespace character including punctuation (copy complete original sentences); and 1-8 concrete implementation tasks with a DAG of dependsOn, explicit ownedPaths inside the writer's scope, and requirementIds. Split genuinely different modules/behaviors into separate tasks, typically 2-6 for a complex request; use one task for a small change. Each task needs its OWN compact node:test script checking only that task's behavior plus its already completed dependencies, never future tasks. The top-level testScript remains the full independent end-to-end acceptance and regression suite. Every task will also be rechecked on the final candidate. IDs use ASCII letters/digits/dash/underscore, <=60 chars. Tasks run serially and may share files. For ownedPaths, use existing files/directories from the inventory. To CREATE a new file or directory, assign its nearest EXISTING parent directory (use . for a new top-level file), inside writerScope: a sandbox grant to a nonexistent file cannot create it on Windows. Later supplemental requirements override earlier text only where explicitly changed; preserve all other constraints. Return empty workPlan arrays only with needs_input. Keep total output below 56KB."
    } else {
        ""
    };
    let mut turn=Turn::start(env,Path::new(design_path),&[],&env.control.join(quality::fingerprint(&job.goal.goal_id)?),&tester.member.model_preference,
        &format!("{} Design independent acceptance tests BEFORE implementation. This profile supports self-contained Node.js projects, built-in modules and loopback fixtures only; no installers or other toolchains. Read baseline source. Produce CommonJS using node:test and node:assert/strict. Locate source ONLY via process.env.LINGER_CANDIDATE; use process.env.LINGER_TEST_TEMP for temporary state and process.execPath for Node. Assert actual required behavior, positive/negative/edge cases, and preservation of existing behavior. No skipped/todo/empty tests, fake output or source mutation. Include exact startup instructions. baselineExpectation=fail for new behavior/bug fixes; pass only for behavior-preserving changes with a reason in coverage. If the goal cannot be tested with these tools or is underspecified return needs_input and a precise question in summary. Do not reduce the original goal.",tester.role.instructions),
        &json!({"originalRequirement":job.goal.requirement,"requirementRevision":job.goal.revision,"requirementHistory":history,"planningRules":extra,"previousPlanError":feedback,"writerScope":member(repo,&job.team,Capability::EditCandidate)?.member.owned_paths,"files":&inventory.files[..inventory.files.len().min(512)],"totalFiles":inventory.files.len(),"inventoryComplete":inventory.files.len()<=512,"baselineHash":project.manifest.tree_hash,"workingHash":inventory.tree_hash}),schema,Duration::from_millis(job.goal.max_duration_ms.min(600000)))?;
    let done = loop {
        if let Err(error) = super::amendments::ensure_goal_current(repo, &job.goal) {
            turn.stop()?;
            return Err(error);
        }
        if stop.load(Ordering::Acquire) {
            turn.stop()?;
            return Err("team_execution_stopped".into());
        }
        if (crate::store::now_ms() as u64).saturating_sub(job.started_at_ms)
            >= job.goal.max_duration_ms
        {
            turn.stop()?;
            return Err("team_budget_exhausted".into());
        }
        if let Some(done) = turn.poll()? {
            break done;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if !done.success {
        return Err(if done.text == super::native_turn::TURN_TIMEOUT {
            "team_native_planning_timeout"
        } else {
            "team_native_planning_failed"
        }
        .into());
    }
    let d: Design = serde_json::from_str(&done.text).map_err(|_| "team_native_planning_schema")?;
    if d.status != "completed" {
        return Err(format!("team_planning_needs_input:{}", d.summary));
    }
    if automatic {
        let plan = d.work_plan.as_ref().ok_or("team_semantic_plan_missing")?;
        plan.validate_executable_scope(Path::new(design_path))?;
        plan.validate(
            &job.goal.requirement,
            &member(repo, &job.team, Capability::EditCandidate)?.member,
        )?;
        if job
            .model_calls
            .saturating_add(plan.tasks.len() as u32)
            .saturating_add(1)
            > job.goal.max_attempts
        {
            return Err("team_budget_exhausted".into());
        }
    }
    let record = DesignRecord {
        session: done.session,
        turn: done.turn,
        member_id: tester.member.member_id,
        verifier_hash: Some(script_hash(d.test_script.as_bytes())),
        proposal: d,
    };
    if serde_json::to_vec(&record)
        .map_err(|e| e.to_string())?
        .len()
        > 128 * 1024
    {
        return Err("team_semantic_plan_size".into());
    }
    publish_record(&root, &record, &job.team)?;
    let mut recipe = reconcile_script(&root, &record)?;
    recipe.baseline_evidence = Some(baseline(
        repo,
        job,
        env,
        project,
        &recipe,
        &record.proposal.baseline_expectation,
    )?);
    Ok(recipe)
}
fn baseline(
    repo: &mut Repository,
    job: &mut Job,
    env: &Environment,
    project: &Project,
    recipe: &Recipe,
    expectation: &str,
) -> Result<BaselineEvidence> {
    update(
        repo,
        job,
        "baseline",
        "在输入副本上检查测试能否暴露待改行为",
    )?;
    if super::workspace::verify_published(Path::new(&project.baseline_path))?.tree_hash
        != project.manifest.tree_hash
    {
        return Err("team_stale_baseline".into());
    }
    let worker = Worker::new(env.clone(), env.control.join("quality"))?;
    let (code, executed, passed, failed, skipped, log_hash) =
        worker.execute(Path::new(&project.baseline_path), &recipe)?;
    if super::workspace::verify_published(Path::new(&project.baseline_path))?.tree_hash
        != project.manifest.tree_hash
    {
        return Err("team_stale_baseline".into());
    }
    if executed == 0 || skipped != 0 {
        return Err("team_baseline_tests_invalid".into());
    }
    if expectation == "fail" && (code == 0 || failed == 0) {
        return Err("team_baseline_did_not_expose_missing_behavior".into());
    }
    if expectation == "pass" && (code != 0 || failed != 0 || passed != executed) {
        return Err("team_baseline_regression".into());
    }
    worker.baseline_proof(&project.manifest.tree_hash, recipe, &log_hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(crate::store::gen_id("linger-plan-publication-"));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn team() -> Team {
        serde_json::from_value(json!({
            "teamId":"publication-fixture", "revision":1, "name":"fixture", "brief":"fixture",
            "archived":false, "members":[{
                "memberId":"tester", "name":"tester", "roleRef":{"roleId":"tester", "revision":1},
                "client":"fixture", "modelPreference":"fixture", "capabilities":["verify"],
                "ownedPaths":[], "acceptingTasks":true
            }]
        }))
        .unwrap()
    }
    fn record() -> DesignRecord {
        let proposal = Design {
            work_plan:None,
            status: "completed".into(),
            summary: "Synthetic publication test; no native or model calls".into(),
            test_script: "const test = require('node:test');\nconst assert = require('node:assert/strict');\ntest('fixture', () => assert.equal(1, 1));\n".into(),
            coverage: "fixture coverage".into(),
            implementation_instructions: "fixture instructions".into(),
            launch_instructions: "node --test acceptance.cjs".into(),
            baseline_expectation: "pass".into(),
        };
        DesignRecord {
            session: "fixture-native-session".into(),
            turn: "fixture-native-turn".into(),
            member_id: "tester".into(),
            verifier_hash: Some(script_hash(proposal.test_script.as_bytes())),
            proposal,
        }
    }
    #[test]
    fn model_design_cannot_supply_host_baseline_evidence() {
        let mut model_json = serde_json::to_value(record().proposal).unwrap();
        model_json["baselineEvidence"] = json!({"passed":true,"logHash":"0".repeat(64)});
        assert!(serde_json::from_value::<Design>(model_json).is_err());
        let root = Fixture::new();
        let record = record();
        publish_record(&root.0, &record, &team()).unwrap();
        assert!(reconcile_script(&root.0, &record)
            .unwrap()
            .baseline_evidence
            .is_none());
    }
    #[test]
    fn committed_design_recovers_missing_script_without_changing_native_authorship() {
        let root = Fixture::new();
        let record = record();
        publish_record(&root.0, &record, &team()).unwrap();
        let committed = fs::read(root.0.join("design.json")).unwrap();
        assert!(!root.0.join("acceptance.cjs").exists());

        // Simulate a crash immediately after the durable design commit.
        let recovered = recover_record(&root.0, &team()).unwrap().unwrap();
        let recipe = reconcile_script(&root.0, &recovered).unwrap();
        assert_eq!(
            fs::read(&recipe.test_file).unwrap(),
            record.proposal.test_script.as_bytes()
        );
        assert_eq!(recipe.verifier_hash, record.verifier_hash.unwrap());
        assert_eq!(recovered.session, "fixture-native-session");
        assert_eq!(recovered.turn, "fixture-native-turn");
        assert_eq!(recovered.member_id, "tester");
        assert_eq!(fs::read(root.0.join("design.json")).unwrap(), committed);
        assert!(recover_record(&root.0, &team()).unwrap().is_some());
    }
    #[test]
    fn partial_stages_do_not_poison_design_or_script_recovery() {
        let root = Fixture::new();
        fs::write(root.0.join("design.preparing"), b"{\"session\":").unwrap();
        assert!(recover_record(&root.0, &team()).unwrap().is_none());
        assert!(!root.0.join("design.json").exists());
        assert!(!root.0.join("design.preparing").exists());

        let record = record();
        publish_record(&root.0, &record, &team()).unwrap();
        fs::write(
            root.0.join("acceptance.preparing"),
            b"const test = require(",
        )
        .unwrap();
        let recovered = recover_record(&root.0, &team()).unwrap().unwrap();
        let recipe = reconcile_script(&root.0, &recovered).unwrap();
        assert_eq!(
            fs::read(recipe.test_file).unwrap(),
            record.proposal.test_script.as_bytes()
        );
        assert!(!root.0.join("acceptance.preparing").exists());
    }
    #[test]
    fn complete_design_stage_is_committed_before_script_recovery() {
        let root = Fixture::new();
        let record = record();
        let stage = root.0.join("design.preparing");
        let mut f = fs::File::create(&stage).unwrap();
        f.write_all(&serde_json::to_vec_pretty(&record).unwrap())
            .unwrap();
        f.sync_all().unwrap();
        drop(f);

        let recovered = recover_record(&root.0, &team()).unwrap().unwrap();
        assert!(root.0.join("design.json").exists());
        assert!(!stage.exists());
        assert_eq!(recovered.session, record.session);
        assert_eq!(recovered.turn, record.turn);
        assert_eq!(recovered.member_id, record.member_id);
        assert!(!root.0.join("acceptance.cjs").exists());
        reconcile_script(&root.0, &recovered).unwrap();
    }
    #[test]
    fn original_completed_record_retains_authorship_and_exact_script_without_hash_migration() {
        let root = Fixture::new();
        let mut record = record();
        record.verifier_hash = None;
        let committed = serde_json::to_vec_pretty(&record).unwrap();
        fs::write(root.0.join("design.json"), &committed).unwrap();
        let recovered = recover_record(&root.0, &team()).unwrap().unwrap();
        let recipe = reconcile_script(&root.0, &recovered).unwrap();
        assert_eq!(
            recipe.verifier_hash,
            script_hash(record.proposal.test_script.as_bytes())
        );
        assert_eq!(
            fs::read(recipe.test_file).unwrap(),
            record.proposal.test_script.as_bytes()
        );
        assert_eq!(fs::read(root.0.join("design.json")).unwrap(), committed);
        assert_eq!(recovered.session, record.session);
        assert_eq!(recovered.turn, record.turn);
        assert_eq!(recovered.member_id, record.member_id);
    }
    #[test]
    fn mismatched_existing_script_is_rejected_without_overwriting_any_artifact() {
        let root = Fixture::new();
        let record = record();
        publish_record(&root.0, &record, &team()).unwrap();
        let committed = fs::read(root.0.join("design.json")).unwrap();
        fs::write(root.0.join("acceptance.cjs"), b"modified verifier\n").unwrap();
        let recovered = recover_record(&root.0, &team()).unwrap().unwrap();
        assert!(
            matches!(reconcile_script(&root.0, &recovered), Err(e) if e == "team_verifier_changed")
        );
        assert_eq!(
            fs::read(root.0.join("acceptance.cjs")).unwrap(),
            b"modified verifier\n"
        );
        assert_eq!(fs::read(root.0.join("design.json")).unwrap(), committed);
    }
    #[test]
    fn legacy_script_without_authentic_design_is_blocked_before_planning() {
        let root = Fixture::new();
        fs::write(root.0.join("acceptance.cjs"), record().proposal.test_script).unwrap();
        assert!(
            matches!(recover_record(&root.0, &team()), Err(e) if e == "team_native_design_missing_for_verifier")
        );
        assert!(!root.0.join("design.json").exists());

        let mut unauthenticated = serde_json::to_value(record()).unwrap();
        unauthenticated.as_object_mut().unwrap().remove("memberId");
        fs::write(
            root.0.join("design.json"),
            serde_json::to_vec(&unauthenticated).unwrap(),
        )
        .unwrap();
        assert!(
            matches!(recover_record(&root.0, &team()), Err(e) if e == "team_native_planning_schema")
        );
    }
    #[test]
    fn record_hash_and_independent_tester_identity_are_required() {
        let root = Fixture::new();
        let mut record = record();
        record.verifier_hash = Some("0".repeat(64));
        assert!(
            matches!(publish_record(&root.0, &record, &team()), Err(e) if e == "team_verifier_changed")
        );
        assert!(!root.0.join("design.json").exists());
        record.verifier_hash = Some(script_hash(record.proposal.test_script.as_bytes()));
        record.member_id = "another-member".into();
        assert!(
            matches!(publish_record(&root.0, &record, &team()), Err(e) if e == "team_native_planning_member_mismatch")
        );
        record.member_id = "tester".into();
        record.session.clear();
        assert!(
            matches!(publish_record(&root.0, &record, &team()), Err(e) if e == "team_native_planning_schema")
        );
    }
    #[test]
    fn a_completed_design_or_racing_destination_is_never_replaced() {
        let root = Fixture::new();
        let mut record = record();
        publish_record(&root.0, &record, &team()).unwrap();
        let committed = fs::read(root.0.join("design.json")).unwrap();
        record.turn = "a-different-turn".into();
        assert!(
            matches!(publish_record(&root.0, &record, &team()), Err(e) if e == "team_native_design_changed")
        );
        assert_eq!(fs::read(root.0.join("design.json")).unwrap(), committed);

        // Exercise commit itself, so a destination created after a precheck is protected too.
        let stage = root.0.join("design.preparing");
        fs::write(&stage, b"replacement").unwrap();
        assert!(commit_stage(&stage, &root.0.join("design.json")).is_err());
        assert_eq!(fs::read(root.0.join("design.json")).unwrap(), committed);
    }
}
