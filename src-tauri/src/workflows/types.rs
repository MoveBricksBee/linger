use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::autochat::ModelParam;

use super::{adapter, Result, SCHEMA_VERSION};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Plan,
    Execute,
    Review,
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Target {
    pub engine: String,
    #[serde(default)]
    pub transport: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_params: Vec<ModelParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mode: Option<bool>,
    #[serde(default)]
    pub mode: Option<String>,
}

impl Target {
    fn valid_model_options(&self) -> bool {
        if self.effort.is_none() && self.model_params.is_empty() && self.max_mode.is_none() {
            return true;
        }
        if self.model.as_deref().is_none_or(|model| model.trim().is_empty())
            || self.max_mode.is_some() && self.engine != "cursor"
            || self.effort.as_deref().is_some_and(|effort| {
                effort.trim().is_empty()
                    || !matches!(self.engine.as_str(), "chatgpt" | "grok" | "claude" | "kiro")
            })
        {
            return false;
        }
        let mut ids = HashSet::new();
        self.model_params.iter().all(|param| {
            !param.id.trim().is_empty()
                && !param.value.trim().is_empty()
                && ids.insert(param.id.as_str())
                && match self.engine.as_str() {
                    "chatgpt" => param.id == "serviceTier",
                    "cursor" | "claude" | "kiro" => true,
                    _ => false,
                }
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StepDefinition {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub target: Target,
    pub instruction: String,
    /// Explicit references to earlier steps; not arbitrary prompt expressions.
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub repair_target: Option<String>,
    /// Legacy review steps inherit the template-level limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_reworks: Option<u32>,
    #[serde(default)]
    pub confirm_after: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaPolicy {
    #[default]
    WaitAndResume,
    NeedsInput,
}

fn is_default_quota_policy(policy: &QuotaPolicy) -> bool {
    *policy == QuotaPolicy::WaitAndResume
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredLimits", into = "StoredLimits")]
pub struct Limits {
    pub max_reworks: u32,
    pub step_timeout_ms: Option<i64>,
    pub run_timeout_ms: Option<i64>,
    pub quota_policy: QuotaPolicy,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_reworks: 2,
            step_timeout_ms: None,
            run_timeout_ms: None,
            quota_policy: QuotaPolicy::WaitAndResume,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredLimits {
    max_reworks: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    step_timeout_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run_timeout_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custom_timeouts: Option<bool>,
    #[serde(default, skip_serializing_if = "is_default_quota_policy")]
    quota_policy: QuotaPolicy,
}

impl From<StoredLimits> for Limits {
    fn from(stored: StoredLimits) -> Self {
        // Old editors saved these exact values even when nobody set a deadline.
        let legacy_defaults = stored.custom_timeouts != Some(true)
            && stored.step_timeout_ms == Some(30 * 60_000)
            && stored.run_timeout_ms == Some(120 * 60_000);
        if legacy_defaults {
            return Self {
                max_reworks: stored.max_reworks,
                quota_policy: stored.quota_policy,
                ..Self::default()
            };
        }
        Self {
            max_reworks: stored.max_reworks,
            step_timeout_ms: stored.step_timeout_ms,
            run_timeout_ms: stored.run_timeout_ms,
            quota_policy: stored.quota_policy,
        }
    }
}

impl From<Limits> for StoredLimits {
    fn from(limits: Limits) -> Self {
        Self {
            max_reworks: limits.max_reworks,
            step_timeout_ms: limits.step_timeout_ms,
            run_timeout_ms: limits.run_timeout_ms,
            custom_timeouts: (limits.step_timeout_ms.is_some() || limits.run_timeout_ms.is_some()).then_some(true),
            quota_policy: limits.quota_policy,
        }
    }
}

impl Limits {
    /// No deadline exists unless a duration was configured for this run or step.
    pub fn remaining_ms(&self, created: i64, step_started: Option<i64>, now: i64) -> Option<u64> {
        self.remaining_ms_excluding(created, step_started, now, 0)
    }

    pub fn remaining_ms_excluding(
        &self,
        created: i64,
        step_started: Option<i64>,
        now: i64,
        paused_total_ms: i64,
    ) -> Option<u64> {
        let elapsed = |start: i64, paused: i64| now.saturating_sub(start).saturating_sub(paused.max(0)).max(0);
        let remaining = |start: i64, limit: i64, paused: i64| limit.saturating_sub(elapsed(start, paused)).max(0) as u64;
        let total = self.run_timeout_ms.map(|limit| remaining(created, limit, paused_total_ms));
        let step = step_started.zip(self.step_timeout_ms).map(|(start, limit)| remaining(start, limit, 0));
        total.into_iter().chain(step).min()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowDefinition {
    pub schema_version: u32,
    pub id: String,
    pub revision: u64,
    pub name: String,
    /// Git working directory selected from the project groups.
    #[serde(default)]
    pub workspace: Option<String>,
    /// None follows the checked-out branch when the run starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub runtime_files: Vec<String>,
    #[serde(default)]
    pub verification_commands: Vec<Vec<String>>,
    pub steps: Vec<StepDefinition>,
    #[serde(default)]
    pub limits: Limits,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl WorkflowDefinition {
    /// A reusable template may be saved before its target project is chosen.
    pub fn validate_template(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            return Err("unsupported_workflow_schema".into());
        }
        if !valid_id(&self.id) || self.name.trim().is_empty() {
            return Err("invalid_workflow_identity".into());
        }
        if self.steps.is_empty() || self.steps.len() > 64 {
            return Err("workflow_requires_1_to_64_steps".into());
        }
        if self.limits.max_reworks > 10
            || [self.limits.step_timeout_ms, self.limits.run_timeout_ms].into_iter().flatten().any(|ms| ms <= 0 || ms > 9_007_199_254_740_991)
            || self.limits.step_timeout_ms.zip(self.limits.run_timeout_ms).is_some_and(|(step, total)| total < step)
        {
            return Err("invalid_workflow_limits".into());
        }
        let mut seen = HashSet::new();
        for step in &self.steps {
            if !valid_id(&step.id)
                || seen.contains(&step.id)
                || step.name.trim().is_empty()
                || step.instruction.trim().is_empty()
            {
                return Err(format!("invalid_step:{}", step.id));
            }
            let caps = adapter::capabilities(&step.target.engine)
                .ok_or_else(|| format!("unsupported_engine:{}", step.target.engine))?;
            if step.target.transport.as_deref().is_some_and(|v| step.target.engine != "chatgpt" || !matches!(v,"desktop"|"silent")) {
                return Err(format!("invalid_workflow_transport:{}", step.id));
            }
            if !caps.supported_roles.contains(&step.role) {
                return Err(format!("unsupported_workflow_role:{}", step.id));
            }
            if step.role == Role::Execute && caps.execution_transport.is_some()
                && caps.execution_transport != step.target.transport.as_deref() {
                return Err(format!("chatgpt_execution_requires_silent:{}", step.id));
            }
            if !caps.session_modes && step.target.mode.is_some() {
                return Err(format!("engine_has_no_session_modes:{}", step.id));
            }
            if !caps.session_models && step.target.model.is_some() {
                return Err(format!("engine_has_no_session_models:{}", step.id));
            }
            if !step.target.valid_model_options() {
                return Err(format!("invalid_workflow_model_options:{}", step.id));
            }
            if step.role == Role::Review && caps.review_access == adapter::ReviewAccess::Snapshot
                && step.target.mode.as_deref().is_some_and(|m| m != "plan")
            {
                return Err(format!("review_requires_readonly_plan_mode:{}", step.id));
            }
            if step.role == Role::Review
                && !self
                    .steps
                    .iter()
                    .any(|s| s.role == Role::Execute && seen.contains(&s.id))
            {
                return Err(format!("review_requires_prior_execution:{}", step.id));
            }
            if step
                .target
                .session_id
                .as_ref()
                .is_some_and(|id| !adapter::owns_session(&step.target.engine, id))
            {
                return Err(format!("session_engine_mismatch:{}", step.id));
            }
            if step.role == Role::Review && step.target.session_id.is_some()
                && self.steps.iter().any(|other| other.role == Role::Execute
                    && other.target.session_id == step.target.session_id)
            {
                return Err("review_requires_separate_session".into());
            }
            if step
                .target
                .model
                .as_ref()
                .is_some_and(|s| s.trim().is_empty())
                || step
                    .target
                    .mode
                    .as_ref()
                    .is_some_and(|s| s.trim().is_empty())
            {
                return Err(format!("empty_model_or_mode:{}", step.id));
            }
            let mut refs = HashSet::new();
            for input in &step.inputs {
                if !seen.contains(input) || !refs.insert(input) {
                    return Err(format!("invalid_input_reference:{}:{input}", step.id));
                }
            }
            if let Some(target) = &step.repair_target {
                if step.role != Role::Review
                    || !seen.contains(target)
                    || !self
                        .steps
                        .iter()
                        .any(|s| s.id == *target && s.role == Role::Execute)
                {
                    return Err(format!("invalid_repair_target:{}", step.id));
                }
            }
            if step.max_reworks.is_some_and(|limit| step.role != Role::Review || limit > 10) {
                return Err(format!("invalid_review_rework_limit:{}", step.id));
            }
            seen.insert(step.id.clone());
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_template()?;
        if self.steps.iter().any(|s| s.role == Role::Execute)
            && self
                .workspace
                .as_ref()
                .map_or(true, |s| s.trim().is_empty())
        {
            return Err("execution_requires_workspace".into());
        }
        if self.steps.iter().any(|s| s.target.engine == "antigravity")
            && self.workspace.as_ref().is_none_or(|p| p.trim().is_empty())
        {
            return Err("antigravity_requires_open_native_project".into());
        }
        for step in &self.steps {
            if step.target.engine == "grok-bot" && step.target.session_id.is_none() {
                return Err(format!("grok_bot_agent_required:{}", step.id));
            }
            if step.target.engine == "cursor" && step.target.session_id.is_none()
                && self.workspace.as_deref().is_none_or(|p| p.trim().is_empty()) {
                return Err("cursor_requires_open_project".into());
            }
        }
        Ok(())
    }
}

pub fn default_template() -> WorkflowDefinition {
    let step = |id: &str, name: &str, role, engine: &str, inputs: &[&str], instruction: &str| {
        StepDefinition {
            id: id.into(),
            name: name.into(),
            role,
            target: Target {
                engine: engine.into(),
                transport: (engine == "chatgpt").then(|| "silent".into()),
                session_id: None,
                model: None,
                effort: None,
                model_params: Vec::new(),
                max_mode: None,
                mode: None,
            },
            instruction: instruction.into(),
            inputs: inputs.iter().map(|s| (*s).into()).collect(),
            repair_target: None,
            max_reworks: None,
            confirm_after: false,
        }
    };
    let mut review = step("review", "Claude Review", Role::Review, "claude", &["plan", "execute"],
        "Review the exact supplied code snapshot against the requirement and plan. Report actionable findings with severity and file location. Do not modify code.");
    review.repair_target = Some("execute".into());
    WorkflowDefinition {
        schema_version: SCHEMA_VERSION, id: "plan-execute-review".into(), revision: 0,
        name: "ChatGPT 计划 → Grok 执行 → Claude Review".into(), workspace: None, branch: None,
        runtime_files: vec![], verification_commands: vec![],
        limits: Limits::default(), steps: vec![
            step("plan", "ChatGPT 计划", Role::Plan, "chatgpt", &[],
                "Create an executable plan with goal, implementation steps, acceptance criteria and unresolved questions."),
            step("execute", "Grok 执行", Role::Execute, "grok", &["plan"],
                "Implement the plan in the supplied run workspace. Address supplied review findings. Report changed files, verification and remaining work."),
            review,
        ],
    }
}

pub fn antigravity_text_template() -> WorkflowDefinition {
    let mut d = default_template();
    d.id = "antigravity-text-chain".into();
    d.name = "Antigravity 计划 → 代码文本 → 文本复核".into();
    for step in &mut d.steps {
        step.target.engine = "antigravity".into();
        step.target.transport = None;
        step.repair_target = None;
        step.role = Role::Text;
    }
    d.steps[0].role = Role::Plan;
    d.steps[0].name = "Antigravity 计划".into();
    d.steps[0].instruction="Create a concise plan as text. Do not read/write files or run commands. This automated job is authorized to finish with a native final answer; do not call any Linger waiting tool.".into();
    d.steps[1].name = "Antigravity 代码文本".into();
    d.steps[1].instruction="Produce the implementation as code text using the supplied plan. Do not read/write files or run commands. Return a native final answer, without Linger waiting tools.".into();
    d.steps[2].name = "Antigravity 文本复核".into();
    d.steps[2].instruction="Review the supplied requirement, plan and code text. Give concrete findings and example checks; never claim tests ran. Do not read/write files, run commands or call Linger waiting tools. Return a native final answer.".into();
    d
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Paused,
    WaitingQuota,
    NeedsInput,
    NeedsReconcile,
    Stopping,
    Stopped,
    Failed,
    Succeeded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaWaitSource {
    PreSendRejected,
    TurnFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWait {
    pub engine: String,
    pub session_id: String,
    pub step_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub source: QuotaWaitSource,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at_ms: Option<i64>,
    pub next_check_at_ms: i64,
    #[serde(default)]
    pub probe_attempts: u32,
    #[serde(default)]
    pub auto_resumes: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub switched_accounts: Vec<String>,
    pub entered_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_note: Option<String>,
}
impl QuotaWait {
    /// A shared bucket can block the model even if the model row still has
    /// capacity. Missing data is not proof of recovery.
    pub(super) fn antigravity_window(&self, snapshot: &serde_json::Value, now: i64) -> Option<Option<i64>> {
        let selected = self.model.as_deref().filter(|m| !m.is_empty())
            .or_else(|| snapshot["model"].as_str())?;
        let mut rows = snapshot["models"].as_array()?.iter()
            .filter(|row| row["id"] == selected || row["label"] == selected);
        let row = rows.next()?;
        if rows.next().is_some() || row["disabled"] == true { return None; }
        let model = row["modelId"].as_str().filter(|id| !id.is_empty())
            .or_else(|| row["id"].as_str())?.to_ascii_lowercase();
        let pools: &[&str] = if model.starts_with("gemini-") {
            &["gemini-weekly"]
        } else if model.starts_with("claude-") || model.starts_with("gpt-") {
            &["3p-5h", "3p-weekly"]
        } else { return None };
        let groups = snapshot["usageGroups"].as_array()?;
        let mut reset = None;
        let mut complete = true;
        for window in pools.iter().map(|id| groups.iter()
            .flat_map(|g| g["buckets"].as_array().into_iter().flatten())
            .find(|b| b["id"] == *id)).chain(std::iter::once(Some(row)))
        {
            let Some(window) = window else { complete = false; continue };
            match window["usedPercent"].as_f64() {
                Some(used) if used >= 100.0 => {
                    let at = window["resetsAt"].as_i64()?.checked_mul(1000)?;
                    if at <= now { return None; }
                    reset = reset.max(Some(at));
                }
                Some(used) if used >= 0.0 => {}
                _ => complete = false,
            }
        }
        (complete || reset.is_some()).then_some(reset)
    }
}

/// Per-probe exclusions and the original account's window. The earliest
/// candidate reset is a wake-up hint, never the identity's expiry.
#[derive(Default)]
pub(crate) struct QuotaCandidates {
    pub excluded: Vec<String>,
    pub source_reset_ms: Option<i64>,
}
impl std::ops::Deref for QuotaCandidates {
    type Target = [String];
    fn deref(&self) -> &[String] { &self.excluded }
}

impl RunStatus {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Stopped | Self::Failed | Self::Succeeded)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    Queued,
    Dispatching,
    Running,
    Succeeded,
    NeedsInput,
    Failed,
    CancelRequested,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxStatus {
    Pending,
    Dispatching,
    Accepted,
    Cancelled,
    Unknown,
    Rejected,
}

impl OutboxStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Dispatching => "dispatching",
            Self::Accepted => "accepted",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepAttempt {
    pub dispatch_id: String,
    pub step_index: usize,
    pub ordinal: u32,
    pub session_id: String,
    pub turn_id: Option<String>,
    pub status: AttemptStatus,
    pub outbox: OutboxStatus,
    pub prompt: String,
    pub prompt_hash: String,
    pub input_artifacts: Vec<String>,
    pub artifact_id: Option<String>,
    pub started_at: Option<i64>,
    pub not_before: i64,
    pub busy_since: Option<i64>,
    pub busy_count: u32,
    pub format_corrections: u32,
    /// A format-only follow-up retains the original deliverable's snapshot.
    pub correction_snapshot_id: Option<String>,
    /// Git tree of intervening edits observed before this repair was sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_source_tree: Option<String>,
    /// Antigravity retries a refreshed unsent prompt with a new transport ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity_delivery_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_evidence: Option<ReviewEvidence>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_review_resume: bool,
}

impl StepAttempt {
    pub(super) fn antigravity_delivery_id(&self) -> &str {
        self.antigravity_delivery_id.as_deref().unwrap_or(&self.dispatch_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewEvidenceKind {
    CodeDiff,
    InputJson,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReviewEvidenceMode {
    #[default]
    Legacy,
    Checkpointed,
    SnapshotFiles,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewEvidence {
    pub kind: ReviewEvidenceKind,
    pub sha256: String,
    pub bytes: usize,
    pub read_id: String,
    #[serde(default)]
    pub mode: ReviewEvidenceMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Artifact {
    pub id: String,
    pub step_id: String,
    pub dispatch_id: String,
    pub body: String,
    pub sha256: String,
    pub code_snapshot_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualReview {
    pub submitted_at: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub quota_wait_at_submission_ms: i64,
    // Only written when accepting a verified reviewer or committing a quota switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_session: Option<String>,
    pub snapshot_pending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<ManualRepair>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualRepair {
    pub review_step: usize,
    pub source_revision: u64,
    pub source_review: String,
    pub instruction: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ChatRepairRequest {
    pub review_id: String,
    pub session_id: String,
    pub instruction: String,
    pub target_step: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum ManualReviewAction<'a> {
    Snapshot,
    Repair(&'a ChatRepairRequest),
    Evidence(&'a str),
}

pub(super) struct ManualReviewSessions {
    pub reviewer: String,
    pub executor: Option<(usize, String)>,
    pub writers: std::collections::BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRun {
    pub id: String,
    pub revision: u64,
    pub definition: WorkflowDefinition,
    #[serde(default)]
    pub definition_history: Vec<WorkflowDefinition>,
    pub status: RunStatus,
    /// Set only when startup interrupted a running workflow with a turn in flight.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continue_on_restart_receipt: bool,
    pub current_step: usize,
    pub requirement: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_engine: Option<String>,
    pub user_answers: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub answer_receipts: BTreeMap<u64, usize>,
    pub run_workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_workspace: Option<String>,
    pub code_snapshot_id: Option<String>,
    /// New dedicated sessions are resolved by the adapter before starting.
    pub sessions: BTreeMap<String, String>,
    /// None denotes a run written before session creation was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_sessions: Option<std::collections::BTreeSet<String>>,
    #[serde(default)]
    pub code_diff: String,
    #[serde(default)]
    pub verification: serde_json::Value,
    pub attempts: Vec<StepAttempt>,
    pub artifacts: Vec<Artifact>,
    /// Only currently valid outputs: rewinding invalidates downstream entries.
    pub outputs: BTreeMap<String, String>,
    pub last_review: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_review: Option<ManualReview>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub repair_receipts: BTreeMap<u64, ManualRepair>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_followup_closed: bool,
    pub reworks: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_wait: Option<QuotaWait>,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub total_quota_wait_ms: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub step_quota_elapsed_ms: i64,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub quota_auto_resumes: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quota_exhausted_accounts: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub quota_account_resets: BTreeMap<String, i64>,
    pub reason: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl WorkflowRun {
    pub(super) fn record_answer(&mut self, revision: u64, text: String) {
        self.answer_receipts.insert(revision, self.user_answers.len());
        self.user_answers.push(text);
    }

    pub(super) fn received_answer(&self, revision: u64, text: &str) -> bool {
        self.answer_receipts.get(&revision).and_then(|index| self.user_answers.get(*index))
            .is_some_and(|answer| answer == text)
    }

    pub(super) fn received_repair(&self, revision: u64, request: &ChatRepairRequest) -> bool {
        self.repair_receipts.get(&revision).is_some_and(|repair| {
            repair.source_review == request.review_id
                && repair.session_id.as_ref() == Some(&request.session_id)
                && repair.instruction == request.instruction.trim()
                && repair.target_step == request.target_step
        })
    }

    pub(super) fn adopt_session(&mut self, index: usize, session: String) {
        let step = &mut self.definition.steps[index];
        if let Some(previous) = self.sessions.insert(step.id.clone(), session.clone()) {
            if let Some(created) = &mut self.created_sessions {
                if created.remove(&previous) {
                    created.insert(session.clone());
                }
            }
        }
        if step.target.session_id.is_some() {
            step.target.session_id = Some(session);
        }
    }

    pub(super) fn manual_review_step(&self) -> usize {
        self.manual_review.as_ref().and_then(|review| review.repair.as_ref())
            .map_or(self.current_step, |repair| repair.review_step)
    }

    pub(super) fn correction_origin(&self, attempt: &StepAttempt) -> Option<&StepAttempt> {
        let index = self.attempts.iter().rposition(|a| a.dispatch_id == attempt.dispatch_id)?;
        self.attempts[..index].iter().rev()
            .take_while(|a| a.step_index == attempt.step_index)
            .find(|a| a.format_corrections == 0)
    }

    pub(super) fn timing_started_at(&self) -> i64 {
        self.manual_review.as_ref().map_or(self.created_at, |review| review.submitted_at)
    }

    pub(super) fn remaining_ms(&self, started: Option<i64>, now: i64) -> Option<u64> {
        let active_wait = self.quota_wait.as_ref()
            .filter(|_| self.status == RunStatus::WaitingQuota)
            .map_or(0, |wait| now.saturating_sub(wait.entered_at_ms).max(0));
        let baseline = self.manual_review.as_ref().map_or(0, |r| r.quota_wait_at_submission_ms);
        let waited = self.total_quota_wait_ms.saturating_sub(baseline).max(0).saturating_add(active_wait);
        self.definition.limits.remaining_ms_excluding(
            self.timing_started_at(),
            started.map(|at| at.saturating_sub(self.step_quota_elapsed_ms.max(0))),
            now,
            waited,
        )
    }

    pub(super) fn finish_quota_wait(&mut self, now: i64) -> Option<QuotaWait> {
        let wait = self.quota_wait.take()?;
        if self.status == RunStatus::WaitingQuota {
            self.total_quota_wait_ms = self.total_quota_wait_ms
                .saturating_add(now.saturating_sub(wait.entered_at_ms).max(0));
        }
        Some(wait)
    }

    pub(super) fn clear_step_quota_state(&mut self) {
        self.step_quota_elapsed_ms = 0;
        self.reset_quota_routing();
    }

    pub(super) fn reset_quota_routing(&mut self) {
        self.quota_auto_resumes = 0;
        self.quota_exhausted_accounts.clear();
        self.quota_account_resets.clear();
    }

    pub(super) fn manual_review_snapshot_pending(&self) -> bool {
        self.manual_review.as_ref().is_some_and(|review| review.snapshot_pending)
    }

    pub(super) fn display_task_title(&self) -> String {
        resolve_task_title(self.task_title.as_deref(), &self.requirement, &self.definition.name)
    }

    pub(super) fn legacy_created_sessions(&self) -> std::collections::BTreeSet<String> {
        // Retargeted legacy runs have no reliable creation record for replaced steps.
        if !self.definition_history.is_empty() {
            return Default::default();
        }
        self.definition.steps.iter().filter(|step| step.target.session_id.is_none())
            .filter_map(|step| self.sessions.get(&step.id).cloned()).collect()
    }

    pub fn review_directory(&self) -> Option<std::path::PathBuf> {
        self.review_workspace.as_ref().map(std::path::PathBuf::from).or_else(|| {
            // Stored runs from the detached-worktree implementation use sibling directories.
            self.run_workspace.as_deref().and_then(|p| std::path::Path::new(p).parent()).map(|p| p.join("review"))
        })
    }
    pub fn active_attempt(&self) -> Option<&StepAttempt> {
        self.attempts.last()
    }
    /// A busy or unsent repair can still be prepared. Once a writer accepts
    /// it, its own edits belong to the new execution, not to the old review.
    pub(super) fn pending_repair_review(&self) -> Option<&Artifact> {
        let execute = self.definition.steps.get(self.current_step)?;
        let attempt = self.active_attempt()?;
        if execute.role != Role::Execute || attempt.step_index != self.current_step
            || attempt.status != AttemptStatus::Queued || attempt.outbox != OutboxStatus::Pending
            || attempt.turn_id.is_some() || attempt.started_at.is_some()
            || attempt.format_corrections != 0 || self.sessions.get(&execute.id) != Some(&attempt.session_id)
        {
            return None;
        }
        let review_id = self.last_review.as_ref()?;
        let manual = self.manual_review.as_ref().and_then(|review| review.repair.as_ref())
            .is_some_and(|repair| &repair.source_review == review_id);
        let prior = self.attempts.iter().rev().find(|a| a.outbox == OutboxStatus::Accepted &&
            (!manual || a.artifact_id.as_ref() == Some(review_id)))?;
        let step = self.definition.steps.get(prior.step_index)?;
        if prior.status != AttemptStatus::Succeeded || prior.artifact_id.as_ref() != Some(review_id)
            || step.role != Role::Review || step.repair_target.as_ref() != Some(&execute.id)
        {
            return None;
        }
        self.artifacts.iter().find(|a| &a.id == review_id && a.dispatch_id == prior.dispatch_id && a.step_id == step.id)
    }
    pub fn has_in_flight(&self) -> bool {
        self.active_attempt().is_some_and(|a| {
            matches!(
                a.status,
                AttemptStatus::Dispatching
                    | AttemptStatus::Running
                    | AttemptStatus::CancelRequested
            )
        })
    }

    pub(super) fn possible_writer_sessions(&self) -> std::collections::BTreeSet<&str> {
        self.attempts.iter().filter_map(|attempt| {
            // A cancelled delivery may have started before its receipt was
            // recorded. Its dispatch claim survives unless non-delivery was proven.
            let may_have_run = attempt.turn_id.is_some()
                || matches!(attempt.outbox, OutboxStatus::Dispatching | OutboxStatus::Accepted | OutboxStatus::Unknown)
                || attempt.outbox == OutboxStatus::Cancelled && attempt.started_at.is_some();
            may_have_run.then_some(attempt.session_id.as_str())
        }).collect()
    }

    pub(super) fn writer_sessions_with_aliases(
        &self, resolve: impl Fn(&str) -> super::Result<String>,
    ) -> std::collections::BTreeSet<String> {
        let historical = self.possible_writer_sessions();
        historical.iter().filter_map(|id| resolve(id).ok())
            .chain(historical.iter().map(|id| (*id).to_owned())).collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WriterCheck {
    Checking,
    NeedsConfirmation,
    Confirmed,
}

impl From<Option<bool>> for WriterCheck {
    fn from(attestation: Option<bool>) -> Self {
        match attestation {
            None => Self::Checking,
            Some(false) => Self::NeedsConfirmation,
            Some(true) => Self::Confirmed,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunView {
    #[serde(flatten)]
    run: WorkflowRun,
    #[serde(skip_serializing_if = "Option::is_none")]
    writer_check: Option<WriterCheck>,
}

impl WorkflowRunView {
    pub(super) fn new(mut run: WorkflowRun, check: WriterCheck) -> Self {
        if run.task_title.is_none() {
            run.task_title = Some(run.display_task_title());
        }
        Self {
            writer_check: run.status.terminal().then_some(check),
            run,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunSummaryTarget {
    pub engine: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunSummaryStep {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub target: WorkflowRunSummaryTarget,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunSummaryDefinition {
    pub name: String,
    pub steps: Vec<WorkflowRunSummaryStep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunSummaryAttempt {
    pub dispatch_id: String,
    pub step_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub session_id: String,
    pub status: AttemptStatus,
    pub outbox: OutboxStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRunSummaryView {
    pub id: String,
    pub revision: u64,
    pub summary: bool,
    pub definition: WorkflowRunSummaryDefinition,
    pub status: RunStatus,
    pub current_step: usize,
    pub requirement: String,
    pub task_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_engine: Option<String>,
    #[serde(default)]
    pub sessions: BTreeMap<String, String>,
    #[serde(default)]
    pub attempts: Vec<WorkflowRunSummaryAttempt>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_followup_closed: bool,
    pub reason: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    writer_check: Option<WriterCheck>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WorkflowRunSummaryRow {
    pub id: String,
    pub revision: u64,
    pub definition: WorkflowRunSummaryDefinition,
    pub status: RunStatus,
    pub current_step: usize,
    #[serde(default)]
    pub requirement: String,
    #[serde(default)]
    pub task_title: Option<String>,
    #[serde(default)]
    pub list_engine: Option<String>,
    #[serde(default)]
    pub sessions: BTreeMap<String, String>,
    #[serde(default)]
    pub last_step_attempt: Option<WorkflowRunSummaryAttempt>,
    #[serde(default)]
    pub last_attempt: Option<WorkflowRunSummaryAttempt>,
    #[serde(default)]
    pub review_followup_closed: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

impl WorkflowRunSummaryView {
    pub(super) fn from_row(row: WorkflowRunSummaryRow, check: WriterCheck) -> Self {
        let task_title = resolve_task_title(
            row.task_title.as_deref(),
            &row.requirement,
            &row.definition.name,
        );
        let requirement = match row.requirement.char_indices().nth(500) {
            Some((end, _)) => row.requirement[..end].to_owned(),
            None => row.requirement,
        };
        let mut attempts = Vec::with_capacity(2);
        if let Some(step_attempt) = row.last_step_attempt {
            let duplicate = row
                .last_attempt
                .as_ref()
                .is_some_and(|last| last.dispatch_id == step_attempt.dispatch_id);
            if !duplicate {
                attempts.push(step_attempt);
            }
        }
        if let Some(last_attempt) = row.last_attempt {
            attempts.push(last_attempt);
        }
        Self {
            writer_check: row.status.terminal().then_some(check),
            id: row.id,
            revision: row.revision,
            summary: true,
            definition: row.definition,
            status: row.status,
            current_step: row.current_step,
            requirement,
            task_title,
            list_engine: row.list_engine,
            sessions: row.sessions,
            attempts,
            review_followup_closed: row.review_followup_closed,
            reason: row.reason,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

const MAX_TASK_TITLE_CHARS: usize = 60;
const SUGGESTED_TITLE_CHARS: usize = 40;
const TASK_LABELS: &[&str] = &[
    "本次任务", "任务", "任务名称", "任务目标", "需求", "需求描述", "目标", "背景", "说明",
    "task", "goal", "requirement", "requirements", "objective", "request",
];

pub(super) fn validate_task_title(title: &str) -> Result<String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err("workflow_task_title_empty".into());
    }
    if title.chars().count() > MAX_TASK_TITLE_CHARS || title.chars().any(char::is_control) {
        return Err("workflow_task_title_invalid".into());
    }
    Ok(title)
}

pub(crate) fn resolve_task_title(title: Option<&str>, requirement: &str, template: &str) -> String {
    if let Some(title) = title.and_then(|value| validate_task_title(value).ok()) {
        return title;
    }

    // Keep the suggestion deterministic for a run that predates task titles.
    for line in requirement.lines() {
        let line = line.trim_start_matches(|ch: char| ch.is_whitespace() || "#>*-+".contains(ch));
        if line.starts_with("```") {
            continue;
        }
        let line = ["[ ]", "[x]", "[X]"].iter()
            .find_map(|prefix| line.strip_prefix(prefix)).unwrap_or(line).trim();
        let label = |value: &str| {
            let value = value.trim_matches(|ch: char| ch.is_whitespace() || "`*_".contains(ch));
            TASK_LABELS.iter().any(|label| label.eq_ignore_ascii_case(value))
        };
        let text = match line.split_once([':', '：']) {
            Some((prefix, rest)) if label(prefix) => rest.trim(),
            _ if label(line) => continue,
            _ => line,
        };
        let text = ["请帮我", "帮我", "请"]
            .iter()
            .find_map(|prefix| text.strip_prefix(prefix))
            .unwrap_or(text);
        let sentence = text.split(['。', '！', '？', '；', '!', '?', ';']).next().unwrap_or("");
        let sentence = sentence.split_once(". ").map_or(sentence, |(first, _)| first);
        let sentence = sentence.trim_matches(|ch: char| ch.is_whitespace() || "`*_".contains(ch));
        let title = sentence.split_whitespace().collect::<Vec<_>>().join(" ");
        if !title.is_empty() && !title.chars().any(char::is_control) {
            return match title.char_indices().nth(SUGGESTED_TITLE_CHARS) {
                Some((end, _)) => format!("{}…", title[..end].trim_end()),
                None => title,
            };
        }
    }
    template.to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEvent {
    pub run_id: String,
    pub seq: u64,
    pub kind: String,
    pub at: i64,
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<WorkflowEventDetails>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowEventDetails {
    pub status: RunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_status: Option<RunStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_status: Option<AttemptStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbox: Option<OutboxStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_dispatch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rework: Option<WorkflowReworkBudget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowReworkBudget {
    pub used: u32,
    pub limit: u32,
}
