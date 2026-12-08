//! Protected Node checks and an independent, read-only native review.
use super::{
    delivery,
    native_env::{file_hash, Environment},
    native_turn::Turn,
    pipeline::{Assessment, Poll, QualityWorker},
    quality as q,
    run_types::*,
    types::Capability,
    workspace, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
// A host-selected ceiling supports existing slow tests without giving model output
// control over process lifetime. The native command has its own outer deadline.
const HOST_CHECK_TIMEOUT_MS: u64 = 120_000;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QualityStage {
    TaskChecks,
    CandidateChecks,
    CandidateReview,
    CleanChecks,
}
impl QualityStage {
    fn description(self) -> (&'static str, &'static str) {
        match self {
            Self::TaskChecks => ("task_checks", "正在独立检查开发任务输出，单次检查最多120秒"),
            Self::CandidateChecks => ("candidate_checks", "正在检查封存候选，单次检查最多120秒"),
            Self::CandidateReview => (
                "candidate_review",
                "独立审查成员正在核对候选源码和完整检查证据",
            ),
            Self::CleanChecks => (
                "clean_checks",
                "正在干净交付副本上重新检查，单次检查最多120秒",
            ),
        }
    }
}
/// Display-only progress; never creates evidence or overrides user stop/pause.
pub(super) fn publish_progress(
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
    stage: QualityStage,
) -> Result<()> {
    let value = super::native_service::for_run(tx, run_id)?;
    if value.is_null() {
        return Ok(());
    }
    let mut job: super::native_service::Job =
        serde_json::from_value(value).map_err(|_| "team_execution_record_invalid")?;
    if job.status != "running" {
        return Ok(());
    }
    let run = super::controller::get(tx, run_id)?;
    if !matches!(run.status, RunStatus::Running | RunStatus::Completed)
        || run.pause_requested
        || run.pending_delivery.is_some()
        || run.delivered()
    {
        return Ok(());
    }
    let (phase, message) = stage.description();
    job.phase = phase.into();
    job.message = message.into();
    super::native_service::save(tx, &job)
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Recipe {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_plan: Option<super::semantic_plan::WorkPlan>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_verifiers: Vec<super::semantic_plan::TaskVerifier>,
    pub test_file: PathBuf,
    pub verifier_hash: String,
    pub instructions: String,
    pub coverage: String,
    // Populated only by a host baseline execution, never the design/model schema.
    #[serde(default)]
    pub baseline_evidence: Option<BaselineEvidence>,
}
impl Recipe {
    fn verifier_for(&self, id: &str) -> Self {
        let mut selected = self.clone();
        if let Some(v) = self.task_verifiers.iter().find(|v| v.check_id == id) {
            selected.test_file = v.test_file.clone();
            selected.verifier_hash = v.verifier_hash.clone();
        }
        selected.work_plan = None;
        selected.task_verifiers.clear();
        selected
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Counts {
    version: u32,
    executed: u32,
    passed: u32,
    failed: u32,
    skipped: u32,
    failures: Vec<Value>,
    #[serde(default)]
    test_details: Vec<TestDetail>,
    #[serde(default)]
    test_details_omitted: u32,
    #[serde(default)]
    duration_ms: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TestDetail {
    name: String,
    status: TestStatus,
    duration_ms: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum TestStatus {
    Passed,
    Failed,
    Skipped,
    Todo,
}
impl Counts {
    fn parse(log: &Value) -> Result<Self> {
        let counts: Self = serde_json::from_str(log["stdout"].as_str().unwrap_or(""))
            .map_err(|_| "team_check_log_invalid")?;
        if counts.version != 1
            || counts.executed > 10000
            || counts.passed > counts.executed
            || counts.failed > 10000
            || counts.skipped > 10000
            || counts.failures.len() > 20
            || counts.test_details.len() > 200
            || counts.test_details_omitted > 10000
            || !finite_duration(counts.duration_ms)
            || counts.test_details.iter().any(|detail| {
                detail.name.chars().count() > 200 || !finite_duration(detail.duration_ms)
            })
        {
            return Err("team_check_log_invalid".into());
        }
        Ok(counts)
    }
}
fn finite_duration(value: f64) -> bool {
    value.is_finite() && (0.0..=86_400_000.0).contains(&value)
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BaselineEvidence {
    input_hash: String,
    environment_hash: String,
    verifier_hash: String,
    runner_hash: String,
    exit_code: i32,
    counts: Counts,
    log_hash: String,
    actual_log: Value,
}
// Construction requires a protected log whose hash and scalar evidence agree.
pub(super) struct VerifiedCheckLog {
    evidence: q::CheckEvidence,
    counts: Counts,
    actual_log: Value,
}
pub(super) fn read_verified_log(logs_root: &Path, log_hash: &str) -> Result<Value> {
    hash(log_hash)?;
    let path = logs_root.join(format!("{log_hash}.json"));
    if fs::metadata(&path).map_err(|e| e.to_string())?.len() > 512 * 1024 {
        return Err("team_check_log_invalid".into());
    }
    let value: Value = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|_| "team_check_log_invalid")?;
    if q::fingerprint(&value)? != log_hash {
        return Err("team_check_log_changed".into());
    }
    Ok(value)
}
fn exit_code(log: &Value) -> i32 {
    log["exitCode"]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .unwrap_or(-1)
}
pub(super) fn verified_check_log(
    logs_root: &Path,
    evidence: &q::CheckEvidence,
) -> Result<VerifiedCheckLog> {
    let actual_log = read_verified_log(logs_root, &evidence.log_hash)?;
    let counts = Counts::parse(&actual_log)?;
    if (
        exit_code(&actual_log),
        counts.executed,
        counts.passed,
        counts.failed,
        counts.skipped,
    ) != (
        evidence.exit_code,
        evidence.executed,
        evidence.passed,
        evidence.failed,
        evidence.skipped,
    ) {
        return Err("team_check_log_evidence_mismatch".into());
    }
    Ok(VerifiedCheckLog {
        evidence: evidence.clone(),
        counts,
        actual_log,
    })
}
fn validate_review_log(log: &Value, runner_hash: &str) -> Result<()> {
    if log["runnerHash"].as_str() != Some(runner_hash)
        || log["cwd"]
            .as_str()
            .is_none_or(|cwd| cwd.is_empty() || cwd.len() > 4096)
        || log["hostElapsedMs"]
            .as_u64()
            .is_none_or(|elapsed| elapsed > 86_400_000)
        || log["hostCommand"].as_array().is_none_or(|command| {
            command.len() != 6
                || command
                    .iter()
                    .any(|arg| arg.as_str().is_none_or(|arg| arg.len() > 4096))
                || command[1] != "--preserve-symlinks"
                || command[2] != "--preserve-symlinks-main"
                || command[5] != HOST_CHECK_TIMEOUT_MS.to_string()
        })
    {
        return Err("team_review_host_log_invalid".into());
    }
    let counts = Counts::parse(log)?;
    if counts.executed > 0 && counts.test_details.is_empty() {
        return Err("team_review_log_details_missing".into());
    }
    Ok(())
}
// Review gets command results, never process configuration, credentials or turn transcripts.
fn review_log(log: &Value) -> Value {
    let mut visible = serde_json::Map::new();
    for key in [
        "stdout",
        "stderr",
        "exitCode",
        "hostCommand",
        "cwd",
        "hostElapsedMs",
        "runnerHash",
    ] {
        if let Some(value) = log.get(key) {
            visible.insert(key.into(), value.clone());
        }
    }
    Value::Object(visible)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Judgment {
    stage: ReviewStage,
    candidate_passed: bool,
    findings: Vec<Finding>,
    summary: String,
}
impl Judgment {
    fn candidate_approved(&self) -> bool {
        self.candidate_passed && self.findings.iter().all(|finding| finding.priority > 2)
    }
}
#[derive(Deserialize)]
enum ReviewStage {
    #[serde(rename = "candidate_review")]
    CandidateReview,
}
fn parse_judgment(text: &str) -> Result<Judgment> {
    let judgment: Judgment = serde_json::from_str(text).map_err(|_| "team_native_review_schema")?;
    let ReviewStage::CandidateReview = &judgment.stage;
    if judgment.findings.len() > 100 || judgment.summary.len() > 8000 {
        return Err("team_native_review_schema".into());
    }
    for finding in &judgment.findings {
        super::types::text(&finding.location, 1000, true)?;
        super::types::text(&finding.reason, 4000, true)?;
        if finding.priority > 3 {
            return Err("team_native_review_schema".into());
        }
    }
    Ok(judgment)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Finding {
    priority: u8,
    location: String,
    reason: String,
}
pub(super) fn review_member<'a>(
    run: &'a TeamRun,
    started_member_id: Option<&str>,
) -> Result<&'a RunMember> {
    run.members
        .iter()
        .find(|member| {
            if let Some(member_id) = started_member_id {
                return member.member.member_id == member_id;
            }
            super::controller::admitted(run, member)
                && !run.retired_members.contains(&member.member.member_id)
                && member.member.capabilities.contains(&Capability::Review)
                && !run
                    .tasks
                    .iter()
                    .flat_map(|task| &task.attempts)
                    .any(|attempt| attempt.member_id == member.member.member_id)
        })
        .ok_or_else(|| "team_invalid_reviewer".into())
}
pub(super) struct Worker {
    database: Option<PathBuf>,
    stage: Option<(String, QualityStage)>,
    env: Environment,
    root: PathBuf,
    runner: PathBuf,
    recipes: BTreeMap<String, Recipe>,
    reviews: BTreeMap<String, (String, Turn)>,
    checks: BTreeMap<String, Vec<q::CheckEvidence>>,
}
impl Worker {
    pub(super) fn new(env: Environment, root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let bytes = include_bytes!("node_verifier.cjs");
        let runner_root = root
            .join("runners")
            .join(format!("{:x}", Sha256::digest(bytes)));
        fs::create_dir_all(&runner_root).map_err(|e| e.to_string())?;
        let runner = runner_root.join("runner.cjs");
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&runner)
        {
            Ok(mut file) => {
                file.write_all(bytes).map_err(|e| e.to_string())?;
                file.sync_all().map_err(|e| e.to_string())?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
        if fs::read(&runner).map_err(|e| e.to_string())? != bytes {
            return Err("team_verifier_changed".into());
        }
        Ok(Self {
            database: None,
            stage: None,
            env,
            root,
            runner,
            recipes: BTreeMap::new(),
            reviews: BTreeMap::new(),
            checks: BTreeMap::new(),
        })
    }
    pub(super) fn set_database(&mut self, path: PathBuf) {
        self.database = Some(path);
    }
    pub(super) fn progress(&self, run_id: &str) -> Option<(&'static str, &'static str)> {
        self.stage
            .as_ref()
            .filter(|(id, _)| id == run_id)
            .map(|(_, stage)| stage.description())
    }
    fn set_stage(&mut self, run_id: &str, stage: QualityStage) -> Result<()> {
        if self
            .stage
            .as_ref()
            .is_some_and(|(id, current)| id == run_id && *current == stage)
        {
            return Ok(());
        }
        if let Some(path) = &self.database {
            let mut repo = super::repository::Repository::open(path)?;
            super::candidates::transaction(&mut repo, |tx| publish_progress(tx, run_id, stage))?;
        }
        self.stage = Some((run_id.into(), stage));
        Ok(())
    }
    pub(super) fn pause(&mut self) -> Result<()> {
        for (_, (_, mut turn)) in std::mem::take(&mut self.reviews) {
            turn.stop()?;
        }
        Ok(())
    }
    pub(super) fn is_settled(&self) -> bool {
        self.reviews.is_empty()
    }
    pub(super) fn register(&mut self, run_id: String, recipe: Recipe) -> Result<()> {
        if file_hash(&recipe.test_file)? != recipe.verifier_hash {
            return Err("team_verifier_changed".into());
        }
        self.recipes.insert(run_id, recipe);
        Ok(())
    }
    pub(super) fn execute(
        &self,
        path: &Path,
        recipe: &Recipe,
    ) -> Result<(i32, u32, u32, u32, u32, String)> {
        if file_hash(&recipe.test_file)? != recipe.verifier_hash
            || fs::read(&self.runner).map_err(|e| e.to_string())?
                != include_bytes!("node_verifier.cjs")
        {
            return Err("team_verifier_changed".into());
        }
        let temp = self.root.join(crate::store::gen_id("check-"));
        let mut rpc = self.env.rpc(
            &[
                path.to_path_buf(),
                self.root.clone(),
                recipe
                    .test_file
                    .parent()
                    .ok_or("team_verifier_path")?
                    .to_path_buf(),
            ],
            &[],
            &temp,
            true,
        )?;
        let command = json!([
            super::native_env::display_path(&self.env.node),
            "--preserve-symlinks",
            "--preserve-symlinks-main",
            super::native_env::display_path(&self.runner),
            super::native_env::display_path(&recipe.test_file),
            HOST_CHECK_TIMEOUT_MS.to_string()
        ]);
        let started = Instant::now();
        let result=rpc.request("command/exec",json!({"command":command,"cwd":super::native_env::display_path(path),
            "permissionProfile":"linger_role","env":{"LINGER_CANDIDATE":super::native_env::display_path(path),"LINGER_TEST_TEMP":super::native_env::display_path(&temp),"TEMP":super::native_env::display_path(&temp),"TMP":super::native_env::display_path(&temp),"NODE_OPTIONS":null},
            "timeoutMs":HOST_CHECK_TIMEOUT_MS+5000,"outputBytesCap":128*1024}),Duration::from_millis(HOST_CHECK_TIMEOUT_MS+10000));
        let settled = rpc.stop();
        let mut result = result?;
        settled?;
        let actual = result.as_object_mut().ok_or("team_check_log_invalid")?;
        actual.insert("hostCommand".into(), command);
        actual.insert("cwd".into(), json!(super::native_env::display_path(path)));
        actual.insert(
            "hostElapsedMs".into(),
            json!(started.elapsed().as_millis().min(u64::MAX as u128) as u64),
        );
        actual.insert("runnerHash".into(), json!(file_hash(&self.runner)?));
        let log_hash = q::fingerprint(&result)?;
        fs::create_dir_all(self.root.join("logs")).map_err(|e| e.to_string())?;
        fs::write(
            self.root.join("logs").join(format!("{log_hash}.json")),
            serde_json::to_vec(&result).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        fs::write(
            temp.join("result.json"),
            serde_json::to_vec_pretty(&result).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let counts = Counts::parse(&result);
        let code = exit_code(&result);
        match counts {
            Ok(c) => Ok((code, c.executed, c.passed, c.failed, c.skipped, log_hash)),
            _ => Ok((-1, 0, 0, 1, 0, log_hash)),
        }
    }
    pub(super) fn baseline_proof(
        &self,
        input_hash: &str,
        recipe: &Recipe,
        log_hash: &str,
    ) -> Result<BaselineEvidence> {
        hash(input_hash)?;
        let actual_log = read_verified_log(&self.root.join("logs"), log_hash)?;
        validate_review_log(&actual_log, &file_hash(&self.runner)?)?;
        let counts = Counts::parse(&actual_log)?;
        if counts.executed == 0 || counts.skipped != 0 {
            return Err("team_baseline_tests_invalid".into());
        }
        Ok(BaselineEvidence {
            input_hash: input_hash.into(),
            environment_hash: self.env.fingerprint()?,
            verifier_hash: recipe.verifier_hash.clone(),
            runner_hash: file_hash(&self.runner)?,
            exit_code: exit_code(&actual_log),
            counts,
            log_hash: log_hash.into(),
            actual_log,
        })
    }
    fn task_logs(&self, run: &TeamRun) -> Result<Vec<VerifiedCheckLog>> {
        let mut repo = super::repository::Repository::open(
            self.database
                .as_ref()
                .ok_or("team_review_task_evidence_missing")?,
        )?;
        let bodies = super::candidates::transaction(&mut repo, |tx| {
            run.evidence
                .iter()
                .map(|id| super::controller::evidence(tx, &run.run_id, id))
                .collect::<Result<Vec<_>>>()
        })?;
        let mut logs = Vec::new();
        for task in &run.tasks {
            let attempt = task.attempts.last().ok_or("team_attempt_missing")?;
            let body = bodies
                .iter()
                .rev()
                .find(|body| {
                    body["taskId"] == task.definition.id
                        && body["dispatchId"] == attempt.dispatch_id
                })
                .ok_or("team_review_task_evidence_missing")?;
            let checks: Vec<q::CheckEvidence> = serde_json::from_value(body["checks"].clone())
                .map_err(|_| "team_review_task_evidence_missing")?;
            for check in checks {
                logs.push(verified_check_log(&self.root.join("logs"), &check)?);
            }
        }
        Ok(logs)
    }
    pub(super) fn review_input_bundle(
        &self,
        run: &TeamRun,
        recipe: &Recipe,
        candidate_checks: &[q::CheckEvidence],
        task_logs: &[VerifiedCheckLog],
    ) -> Result<Value> {
        if file_hash(&recipe.test_file)? != recipe.verifier_hash
            || fs::read(&self.runner).map_err(|e| e.to_string())?
                != include_bytes!("node_verifier.cjs")
            || run.plan.quality_policy.checks.iter().any(|check| {
                let selected = recipe.verifier_for(&check.id);
                check.verifier_hash != selected.verifier_hash
                    || file_hash(&selected.test_file).ok().as_deref()
                        != Some(selected.verifier_hash.as_str())
            })
        {
            return Err("team_verifier_changed".into());
        }
        let binding = q::binding(&run.plan)?;
        let environment = self.env.fingerprint()?;
        q::verify_checks(
            &run.plan.quality_policy,
            &binding,
            &q::VerificationScope::Candidate,
            &run.candidate_hash,
            &environment,
            candidate_checks,
        )?;
        let runner_hash = file_hash(&self.runner)?;
        let mut candidate_logs = Vec::new();
        for check in candidate_checks {
            candidate_logs.push(verified_check_log(&self.root.join("logs"), check)?);
        }
        let baseline = recipe
            .baseline_evidence
            .as_ref()
            .ok_or("team_review_baseline_evidence_missing")?;
        let baseline_log = read_verified_log(&self.root.join("logs"), &baseline.log_hash)?;
        if baseline.input_hash != run.plan.baseline_hash
            || baseline.environment_hash != environment
            || baseline.verifier_hash != recipe.verifier_hash
            || baseline.runner_hash != runner_hash
            || baseline.actual_log != baseline_log
            || baseline.counts != Counts::parse(&baseline_log)?
            || baseline.exit_code != exit_code(&baseline_log)
        {
            return Err("team_review_baseline_evidence_mismatch".into());
        }
        let mut used_task_logs = 0;
        for task in &run.tasks {
            if task.status != TaskStatus::Passed {
                return Err("team_review_task_evidence_missing".into());
            }
            let attempt = task.attempts.last().ok_or("team_attempt_missing")?;
            let scope = q::VerificationScope::Task {
                task_id: task.definition.id.clone(),
                dispatch_id: attempt.dispatch_id.clone(),
                input_manifest_hash: attempt.input_hash.clone(),
            };
            let checks = task_logs
                .iter()
                .filter(|log| log.evidence.scope == scope)
                .map(|log| log.evidence.clone())
                .collect::<Vec<_>>();
            q::verify_selected(
                &run.plan.quality_policy,
                &binding,
                &scope,
                &task.definition.validation_check_ids,
                attempt
                    .candidate_hash
                    .as_ref()
                    .ok_or("team_candidate_missing")?,
                &environment,
                &checks,
            )?;
            used_task_logs += checks.len();
        }
        if used_task_logs != task_logs.len() {
            return Err("team_review_task_evidence_mismatch".into());
        }
        fn visible(log: &VerifiedCheckLog, runner_hash: &str) -> Result<Value> {
            validate_review_log(&log.actual_log, runner_hash)?;
            Ok(
                json!({"evidence":log.evidence,"counts":log.counts,"actualLog":review_log(&log.actual_log)}),
            )
        }
        validate_review_log(&baseline_log, &runner_hash)?;
        let candidate_logs = candidate_logs
            .iter()
            .map(|log| visible(log, &runner_hash))
            .collect::<Result<Vec<_>>>()?;
        let task_logs = task_logs
            .iter()
            .map(|log| visible(log, &runner_hash))
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({
            "stage":"candidate_review",
            "completedStage":["baseline_checks","task_checks","candidate_checks"],
            "scheduledStages":[{"stage":"clean_package_checks","controllerEnforced":true},{"stage":"manual_acceptance","controllerEnforced":true,"requiredAcceptanceIds":run.plan.quality_policy.manual_acceptance_ids}],
            "reviewContract":{"scope":"Approve or reject the current candidate code using the completed-stage evidence. P0/P1/P2 findings block this candidate. Future clean-package, delivery and manual-acceptance records are produced only after candidate approval and are independently enforced by the controller; do not require these future records as a precondition for candidate approval. Missing completed-stage evidence is a current-stage defect.","outputStage":"candidate_review"},
            "originalRequirement":run.plan.original_requirement,"requirements":run.plan.requirements,
            "candidateHash":run.candidate_hash,"testCoverage":recipe.coverage,
            "protectedAcceptanceTests":fs::read_to_string(&recipe.test_file).map_err(|e|e.to_string())?,
            "workPlan":recipe.work_plan,
            "launchInstructions":recipe.instructions,"checks":candidate_checks,
            "candidateEvidence":candidate_logs,"taskEvidence":task_logs,
            "baselineEvidence":{"inputHash":baseline.input_hash,"environmentHash":baseline.environment_hash,"verifierHash":baseline.verifier_hash,"runnerHash":baseline.runner_hash,"exitCode":baseline.exit_code,"counts":baseline.counts,"logHash":baseline.log_hash,"actualLog":review_log(&baseline_log)}
        }))
    }
    fn checks(
        &self,
        run: &TeamRun,
        path: &Path,
        scope: q::VerificationScope,
        ids: &[String],
    ) -> Result<Vec<q::CheckEvidence>> {
        let integrated = matches!(scope, q::VerificationScope::Integrated { .. });
        let before = if integrated {
            workspace::scan(path)?
        } else {
            workspace::verify_published(path)?
        };
        if before.tree_hash != run.candidate_hash {
            return Err("team_stale_candidate".into());
        }
        let recipe = self
            .recipes
            .get(&run.run_id)
            .ok_or("team_verifier_missing")?;
        ids.iter()
            .map(|id| {
                if let Some(database) = &self.database {
                    let mut repo = super::repository::Repository::open(database)?;
                    super::candidates::transaction(&mut repo, |tx| {
                        super::amendments::ensure_run_current(tx, &run.run_id)
                    })?;
                    if (crate::store::now_ms().max(0) as u64)
                        .saturating_sub(run.started_at_ms.ok_or("team_invalid_time")?)
                        >= run.plan.max_duration_ms
                    {
                        return Err("team_budget_exhausted".into());
                    }
                }
                let selected = recipe.verifier_for(id);
                let (code, executed, passed, failed, skipped, log_hash) =
                    self.execute(path, &selected)?;
                let after = if integrated {
                    workspace::scan(path)?
                } else {
                    workspace::verify_published(path)?
                };
                if after.tree_hash != before.tree_hash {
                    return Err("team_integration_conflict".into());
                }
                let check = run
                    .plan
                    .quality_policy
                    .checks
                    .iter()
                    .find(|c| c.id == *id)
                    .ok_or("team_unknown_check")?;
                if check.verifier_hash != selected.verifier_hash {
                    return Err("team_verifier_changed".into());
                }
                Ok(q::CheckEvidence {
                    binding: q::binding(&run.plan)?,
                    scope: scope.clone(),
                    check_id: id.clone(),
                    candidate_hash: run.candidate_hash.clone(),
                    policy_hash: q::fingerprint(&run.plan.quality_policy)?,
                    verifier_hash: selected.verifier_hash.clone(),
                    environment_hash: self.env.fingerprint()?,
                    log_hash: log_hash.clone(),
                    exit_code: code,
                    executed,
                    passed,
                    failed,
                    skipped,
                })
            })
            .collect()
    }
}
impl QualityWorker for Worker {
    fn integrated_project(
        &mut self,
        run: &TeamRun,
        package: &delivery::Package,
        path: &Path,
    ) -> Result<Poll<Vec<q::CheckEvidence>>> {
        Ok(Poll::Ready(
            self.checks(
                run,
                path,
                q::VerificationScope::Integrated {
                    package_hash: package.package_hash.clone(),
                },
                &run.plan
                    .quality_policy
                    .checks
                    .iter()
                    .map(|c| c.id.clone())
                    .collect::<Vec<_>>(),
            )?,
        ))
    }
    fn task(
        &mut self,
        run: &TeamRun,
        task: &RunTask,
        path: &Path,
    ) -> Result<Poll<Vec<q::CheckEvidence>>> {
        self.set_stage(&run.run_id, QualityStage::TaskChecks)?;
        let a = task.attempts.last().ok_or("team_attempt_missing")?;
        Ok(Poll::Ready(self.checks(
            run,
            path,
            q::VerificationScope::Task {
                task_id: task.definition.id.clone(),
                dispatch_id: a.dispatch_id.clone(),
                input_manifest_hash: a.input_hash.clone(),
            },
            &task.definition.validation_check_ids,
        )?))
    }
    fn final_candidate(&mut self, run: &TeamRun, path: &Path) -> Result<Poll<Assessment>> {
        let key = q::fingerprint(
            &json!({"run":run.run_id,"hash":run.candidate_hash,"rework":run.reworks_used}),
        )?;
        let repair = run
            .tasks
            .iter()
            .rev()
            .find(|t| {
                t.definition
                    .required_capabilities
                    .iter()
                    .any(|c| matches!(c, Capability::EditCandidate | Capability::Integrate))
            })
            .map(|t| t.definition.id.clone());
        let recipe = self
            .recipes
            .get(&run.run_id)
            .ok_or("team_verifier_missing")?
            .clone();
        if !self.checks.contains_key(&key) {
            self.set_stage(&run.run_id, QualityStage::CandidateChecks)?;
            let checks = self.checks(
                run,
                path,
                q::VerificationScope::Candidate,
                &run.plan
                    .quality_policy
                    .checks
                    .iter()
                    .map(|c| c.id.clone())
                    .collect::<Vec<_>>(),
            )?;
            if q::verify_checks(
                &run.plan.quality_policy,
                &q::binding(&run.plan)?,
                &q::VerificationScope::Candidate,
                &run.candidate_hash,
                &self.env.fingerprint()?,
                &checks,
            )
            .is_err()
            {
                return Ok(Poll::Ready(Assessment {
                    feedback:"Actual candidate checks failed. Inspect verificationDiagnostics for the bound failure output.".into(),
                    checks,
                    review: None,
                    instructions: recipe.instructions,
                    repair_task_id: repair,
                }));
            }
            self.checks.insert(key.clone(), checks);
        }
        let reviewer = review_member(
            run,
            self.reviews
                .get(&key)
                .map(|(member_id, _)| member_id.as_str()),
        )?;
        if !self.reviews.contains_key(&key) {
            self.set_stage(&run.run_id, QualityStage::CandidateReview)?;
            let input =
                self.review_input_bundle(run, &recipe, &self.checks[&key], &self.task_logs(run)?)?;
            if let Some(path) = &self.database {
                let mut repo = super::repository::Repository::open(path)?;
                super::candidates::transaction(&mut repo, |tx| {
                    super::controller::reserve_review(
                        tx,
                        &run.run_id,
                        &reviewer.member.member_id,
                        crate::store::now_ms() as u64,
                    )
                })?;
            }
            let schema = json!({"type":"object","additionalProperties":false,"required":["stage","candidatePassed","findings","summary"],"properties":{"stage":{"type":"string","const":"candidate_review"},"candidatePassed":{"type":"boolean"},"summary":{"type":"string"},"findings":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["priority","location","reason"],"properties":{"priority":{"type":"integer","minimum":0,"maximum":3},"location":{"type":"string"},"reason":{"type":"string"}}}}}});
            let turn=Turn::start(&self.env,path,&[],&self.root.join(format!("review-{key}")),&reviewer.member.model_preference,&format!("{} You are performing candidate_review only. Review the exact original requirement, current implementation, test coverage and verified baseline/task/candidate host logs. Read source yourself. Report actionable current-stage defects; every P0/P1/P2 blocks this candidate. Do not approve unimplemented business requirements. Judge only completedStage evidence. Clean-package verification, delivery and manual acceptance happen AFTER this review and remain mandatory controller gates; their future records are not prerequisites for candidatePassed. Do not claim those future stages have passed. Return JSON with stage=candidate_review and candidatePassed.",reviewer.role.instructions),
                &input,schema,Duration::from_secs(600))?;
            self.reviews
                .insert(key.clone(), (reviewer.member.member_id.clone(), turn));
            return Ok(Poll::Pending);
        }
        let Some(done) = self.reviews.get_mut(&key).unwrap().1.poll()? else {
            return Ok(Poll::Pending);
        };
        self.reviews.remove(&key);
        workspace::verify_published(path)?;
        if !done.success {
            return Err("team_native_review_failed".into());
        }
        let judgment = parse_judgment(&done.text)?;
        let blocking = judgment.findings.iter().filter(|f| f.priority <= 2).count() as u32;
        let log_hash = q::fingerprint(&done.text)?;
        fs::write(self.root.join(format!("review-{key}.json")), done.text)
            .map_err(|e| e.to_string())?;
        let review = q::ReviewEvidence {
            binding: q::binding(&run.plan)?,
            candidate_hash: run.candidate_hash.clone(),
            policy_hash: q::fingerprint(&run.plan.quality_policy)?,
            environment_hash: self.env.fingerprint()?,
            member_id: reviewer.member.member_id.clone(),
            native_session_id: done.session,
            native_turn_id: done.turn,
            independent_readonly_context: true,
            blocking_findings: blocking,
            passed: judgment.candidate_approved(),
            log_hash,
        };
        Ok(Poll::Ready(Assessment {
            feedback: format!(
                "{}\n{}",
                judgment.summary,
                serde_json::to_string(&judgment.findings).map_err(|e| e.to_string())?
            ),
            checks: self.checks.remove(&key).unwrap(),
            review: Some(review),
            instructions: recipe.instructions,
            repair_task_id: repair,
        }))
    }
    fn clean_package(
        &mut self,
        run: &TeamRun,
        package: &delivery::Package,
    ) -> Result<Poll<q::DeliveryEvidence>> {
        self.set_stage(&run.run_id, QualityStage::CleanChecks)?;
        let root = self.root.join("clean");
        let name = format!("package-{}", package.package_hash);
        let path = root.join(&name);
        let path = if path.exists() {
            workspace::verify_published(&path)?;
            path
        } else {
            workspace::publish_copy(&Path::new(&package.path).join("source"), &root, &name)?.0
        };
        let checks = self.checks(
            run,
            &path,
            q::VerificationScope::Delivery {
                package_hash: package.package_hash.clone(),
            },
            &run.plan
                .quality_policy
                .checks
                .iter()
                .map(|c| c.id.clone())
                .collect::<Vec<_>>(),
        )?;
        Ok(Poll::Ready(q::DeliveryEvidence {
            binding: q::binding(&run.plan)?,
            candidate_hash: run.candidate_hash.clone(),
            package_hash: package.package_hash.clone(),
            clean_environment_hash: self.env.fingerprint()?,
            clean_checks: checks,
            manual_accepted_ids: vec![],
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(crate::store::gen_id("linger-review-bundle-"));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn environment(&self) -> Environment {
            Environment {
                executable: self.0.join("native.exe"),
                node: self.0.join("node.exe"),
                tools: self.0.join("tools"),
                control: self.0.clone(),
                executable_hash: "a".repeat(64),
                node_hash: "b".repeat(64),
                shell: self.0.join("shell.exe"),
                shell_hash: "c".repeat(64),
                account_hash: "d".repeat(64),
                model: "fixture".into(),
                base_overrides: vec![],
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn counts_value() -> Value {
        json!({"version":1,"executed":1,"passed":1,"failed":0,"skipped":0,"failures":[],
            "testDetails":[{"name":"synthetic parser fixture","status":"passed","durationMs":1.25}],
            "testDetailsOmitted":0,"durationMs":2.5})
    }
    #[test]
    fn content_addressed_runner_preserves_legacy_runner_and_logs_on_upgrade() {
        let fixture = Fixture::new();
        let root = fixture.0.join("quality");
        fs::create_dir_all(root.join("logs")).unwrap();
        fs::write(root.join("runner.cjs"), b"// old compiled runner").unwrap();
        fs::write(root.join("logs/legacy.json"), b"historical protected log").unwrap();
        let worker = Worker::new(fixture.environment(), root.clone()).unwrap();
        let bytes = include_bytes!("node_verifier.cjs");
        assert_eq!(
            worker.runner,
            root.join("runners")
                .join(format!("{:x}", Sha256::digest(bytes)))
                .join("runner.cjs")
        );
        assert_eq!(fs::read(&worker.runner).unwrap(), bytes);
        assert_eq!(
            fs::read(root.join("runner.cjs")).unwrap(),
            b"// old compiled runner"
        );
        assert_eq!(
            fs::read(root.join("logs/legacy.json")).unwrap(),
            b"historical protected log"
        );
        assert!(Worker::new(fixture.environment(), root).is_ok());
    }
    #[test]
    fn content_addressed_runner_tampering_is_rejected_without_replacement() {
        let fixture = Fixture::new();
        let root = fixture.0.join("quality");
        let worker = Worker::new(fixture.environment(), root.clone()).unwrap();
        fs::write(&worker.runner, b"tampered current runner").unwrap();
        assert!(
            matches!(Worker::new(fixture.environment(), root), Err(e) if e=="team_verifier_changed")
        );
        assert_eq!(
            fs::read(&worker.runner).unwrap(),
            b"tampered current runner"
        );
    }
    #[test]
    fn check_counts_accept_legacy_metadata_but_reject_unbounded_details() {
        let mut counts = counts_value();
        assert!(Counts::parse(&json!({"stdout":counts.to_string()})).is_ok());
        for key in ["testDetails", "testDetailsOmitted", "durationMs"] {
            counts.as_object_mut().unwrap().remove(key);
        }
        assert!(Counts::parse(&json!({"stdout":counts.to_string()}))
            .unwrap()
            .test_details
            .is_empty());
        let mut bad = counts_value();
        bad["testDetails"][0]["durationMs"] = json!(-1);
        assert!(Counts::parse(&json!({"stdout":bad.to_string()})).is_err());
        bad = counts_value();
        bad["testDetails"][0]["name"] = json!("x".repeat(201));
        assert!(Counts::parse(&json!({"stdout":bad.to_string()})).is_err());
        bad = counts_value();
        bad["testDetails"] = json!(vec![bad["testDetails"][0].clone(); 201]);
        assert!(Counts::parse(&json!({"stdout":bad.to_string()})).is_err());
    }
    #[test]
    fn candidate_review_requires_exact_stage_and_preserves_all_blocking_priorities() {
        let mut raw = json!({"stage":"candidate_review","candidatePassed":true,"findings":[],"summary":"current candidate only"});
        assert!(parse_judgment(&raw.to_string())
            .unwrap()
            .candidate_approved());
        for priority in 0..=3 {
            raw["findings"] = json!([{"priority":priority,"location":"source.cjs:1","reason":"actionable fixture defect"}]);
            let judgment = parse_judgment(&raw.to_string()).unwrap();
            assert_eq!(judgment.findings.len(), 1);
            assert_eq!(judgment.candidate_approved(), priority == 3);
        }
        raw["stage"] = json!("delivery");
        assert!(parse_judgment(&raw.to_string()).is_err());
        raw.as_object_mut().unwrap().remove("stage");
        assert!(parse_judgment(&raw.to_string()).is_err());
        raw["stage"] = json!("candidate_review");
        raw["passed"] = json!(true);
        assert!(parse_judgment(&raw.to_string()).is_err());
    }
    #[test]
    fn review_bundle_requires_bound_logs_and_rejects_hash_or_baseline_tampering() {
        // Local synthetic parser fixtures only: no RPC, model, candidate mutation or claims of host execution.
        let root = Fixture::new();
        let env = root.environment();
        let worker = Worker::new(env.clone(), root.0.join("quality")).unwrap();
        let test_file = root.0.join("acceptance.cjs");
        fs::write(&test_file, "// synthetic unit fixture, never executed").unwrap();
        let mut recipe = Recipe {
            work_plan: None,
            task_verifiers: vec![],
            verifier_hash: file_hash(&test_file).unwrap(),
            test_file,
            instructions: "fixture command".into(),
            coverage: "fixture coverage".into(),
            baseline_evidence: None,
        };
        let candidate_hash = "e".repeat(64);
        let baseline_hash = "f".repeat(64);
        let task = json!({"id":"implement","taskKind":"implementation","memberId":null,"requiredCapabilities":["editCandidate"],"ownedPaths":["source.cjs"],"dependsOn":[],"requirementIds":["AC-01"],"validationCheckIds":["acceptance"]});
        let run: TeamRun = serde_json::from_value(json!({
            "runId":"fixture-run","revision":1,"controlRevision":1,"status":"completed","deliveryStatus":"unverified",
            "plan":{"runId":"fixture-run","teamId":"fixture-team","teamRevision":1,"originalRequirement":"fixture requirement","requirements":[{"id":"AC-01","text":"fixture requirement"}],"tasks":[task],
                "qualityPolicy":{"revision":1,"checks":[{"id":"acceptance","requirementIds":["AC-01"],"verifierHash":recipe.verifier_hash,"minExecuted":1}],"manualAcceptanceIds":["AC-01"]},
                "baselineHash":baseline_hash,"maxAttempts":2,"maxReworks":1,"maxDurationMs":60000},
            "teamSnapshot":{"teamId":"fixture-team","revision":1,"name":"fixture","brief":"fixture","archived":false,"members":[]},
            "members":[],"tasks":[{"definition":task,"status":"passed","attempts":[{"dispatchId":"fixture-dispatch","memberId":"writer","hostEpoch":1,"inputHash":"1".repeat(64),"sendStatus":"accepted","nativeTerminal":true,"writeSettled":true,"candidateHash":candidate_hash}],"outputHash":candidate_hash}],
            "createdAtMs":1,"attemptsUsed":1,"reworksUsed":0,"candidateHash":candidate_hash,"evidence":[]
        })).unwrap();
        let actual = json!({"stdout":counts_value().to_string(),"stderr":"","exitCode":0,
            "hostCommand":[super::super::native_env::display_path(&env.node),"--preserve-symlinks","--preserve-symlinks-main",super::super::native_env::display_path(&worker.runner),super::super::native_env::display_path(&recipe.test_file),"120000"],
            "cwd":super::super::native_env::display_path(&root.0),"hostElapsedMs":10,"runnerHash":file_hash(&worker.runner).unwrap(),
            "credentials":"SYNTHETIC_SECRET_CANARY","thinking":"SYNTHETIC_THINKING_CANARY"});
        let log_hash = q::fingerprint(&actual).unwrap();
        fs::create_dir_all(worker.root.join("logs")).unwrap();
        let log_path = worker.root.join("logs").join(format!("{log_hash}.json"));
        fs::write(&log_path, serde_json::to_vec(&actual).unwrap()).unwrap();
        recipe.baseline_evidence = Some(
            worker
                .baseline_proof(&baseline_hash, &recipe, &log_hash)
                .unwrap(),
        );
        let candidate = q::CheckEvidence {
            binding: q::binding(&run.plan).unwrap(),
            scope: q::VerificationScope::Candidate,
            check_id: "acceptance".into(),
            candidate_hash,
            policy_hash: q::fingerprint(&run.plan.quality_policy).unwrap(),
            verifier_hash: recipe.verifier_hash.clone(),
            environment_hash: env.fingerprint().unwrap(),
            log_hash,
            exit_code: 0,
            executed: 1,
            passed: 1,
            failed: 0,
            skipped: 0,
        };
        let mut task_check = candidate.clone();
        task_check.scope = q::VerificationScope::Task {
            task_id: "implement".into(),
            dispatch_id: "fixture-dispatch".into(),
            input_manifest_hash: "1".repeat(64),
        };
        let task_log = verified_check_log(&worker.root.join("logs"), &task_check).unwrap();
        let task_logs = [task_log];
        let bundle = worker
            .review_input_bundle(&run, &recipe, &[candidate.clone()], &task_logs)
            .unwrap();
        assert_eq!(bundle["stage"], "candidate_review");
        assert_eq!(
            bundle["candidateEvidence"][0]["counts"]["testDetails"][0]["name"],
            "synthetic parser fixture"
        );
        assert_eq!(bundle["taskEvidence"].as_array().unwrap().len(), 1);
        assert_eq!(
            bundle["scheduledStages"][0]["stage"],
            "clean_package_checks"
        );
        assert_eq!(
            bundle["scheduledStages"][1]["requiredAcceptanceIds"],
            json!(["AC-01"])
        );
        assert!(!bundle.to_string().contains("SYNTHETIC_SECRET_CANARY"));
        assert!(!bundle.to_string().contains("SYNTHETIC_THINKING_CANARY"));
        recipe.baseline_evidence.as_mut().unwrap().input_hash = "0".repeat(64);
        assert!(
            matches!(worker.review_input_bundle(&run,&recipe,&[candidate.clone()],&task_logs),Err(e) if e=="team_review_baseline_evidence_mismatch")
        );
        recipe.baseline_evidence.as_mut().unwrap().input_hash = baseline_hash;
        let mut mismatched = candidate.clone();
        mismatched.passed = 0;
        assert!(
            matches!(verified_check_log(&worker.root.join("logs"),&mismatched),Err(e) if e=="team_check_log_evidence_mismatch")
        );
        let mut changed = actual;
        changed["hostElapsedMs"] = json!(999);
        fs::write(log_path, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(
            matches!(worker.review_input_bundle(&run,&recipe,&[candidate],&task_logs),Err(e) if e=="team_check_log_changed")
        );
    }
}
