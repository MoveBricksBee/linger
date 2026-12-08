use super::{types::*, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Requirement {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlannedTask {
    pub id: String,
    pub task_kind: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    pub member_id: Option<String>,
    pub required_capabilities: Vec<Capability>,
    pub owned_paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub requirement_ids: Vec<String>,
    pub validation_check_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RequiredCheck {
    pub id: String,
    pub requirement_ids: Vec<String>,
    /// Fingerprint of the protected verifier, not a model-selected command.
    pub verifier_hash: String,
    pub min_executed: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QualityPolicy {
    pub revision: u64,
    pub checks: Vec<RequiredCheck>,
    pub manual_acceptance_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunPlan {
    pub run_id: String,
    pub team_id: String,
    pub team_revision: u64,
    pub original_requirement: String,
    pub requirements: Vec<Requirement>,
    pub tasks: Vec<PlannedTask>,
    pub quality_policy: QualityPolicy,
    pub baseline_hash: String,
    pub max_attempts: u32,
    pub max_reworks: u32,
    pub max_duration_ms: u64,
}

pub(super) fn hash(value: &str) -> Result<()> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("team_invalid_hash".into());
    }
    Ok(())
}

impl RunPlan {
    pub(super) fn validate(&self) -> Result<()> {
        use std::collections::BTreeSet;
        id(&self.run_id)?;
        id(&self.team_id)?;
        hash(&self.baseline_hash)?;
        text(&self.original_requirement, 20_000, true)?;
        if self.team_revision == 0
            || self.requirements.is_empty()
            || self.requirements.len() > 64
            || self.tasks.is_empty()
            || self.tasks.len() > 64
            || self.quality_policy.revision != 1
            || self.quality_policy.checks.is_empty()
            || self.quality_policy.checks.len() > 128
            || self.quality_policy.manual_acceptance_ids.len() > 64
            || !(1..=1000).contains(&self.max_attempts)
            || self.max_reworks > 10
            || !(1000..=86_400_000).contains(&self.max_duration_ms)
        {
            return Err("team_invalid_run_plan".into());
        }
        let mut requirements = BTreeSet::new();
        for r in &self.requirements {
            id(&r.id)?;
            text(&r.text, 4000, true)?;
            if !requirements.insert(r.id.as_str()) {
                return Err("team_duplicate_requirement".into());
            }
        }
        let mut task_ids = BTreeSet::new();
        let mut covered = BTreeSet::new();
        for t in &self.tasks {
            id(&t.id)?;
            text(&t.task_kind, 100, true)?;
            text(&t.instructions, 8000, false)?;
            paths(&t.owned_paths)?;
            if t.required_capabilities.contains(&Capability::Review)
                && t.required_capabilities
                    .iter()
                    .any(|c| matches!(c, Capability::EditCandidate | Capability::Integrate))
            {
                return Err("team_invalid_review_task".into());
            }
            if let Some(m) = &t.member_id {
                id(m)?;
            }
            if !task_ids.insert(t.id.as_str())
                || t.required_capabilities.is_empty()
                || t.required_capabilities.len() > 6
                || t.validation_check_ids.is_empty()
                || t.validation_check_ids.len() > 128
                || t.depends_on.len() > 64
                || t.requirement_ids.is_empty()
                || t.requirement_ids.len() > 64
            {
                return Err("team_invalid_task".into());
            }
            for r in &t.requirement_ids {
                if !requirements.contains(r.as_str()) {
                    return Err("team_unknown_requirement".into());
                }
                covered.insert(r.as_str());
            }
        }
        if covered != requirements {
            return Err("team_uncovered_requirement".into());
        }
        // Kahn's algorithm also rejects missing dependencies, duplicate edges and self cycles.
        let mut ready = BTreeSet::new();
        for t in &self.tasks {
            let deps = t.depends_on.iter().collect::<BTreeSet<_>>();
            if deps.len() != t.depends_on.len()
                || deps.iter().any(|d| !task_ids.contains(d.as_str()))
            {
                return Err("team_invalid_dependency".into());
            }
        }
        loop {
            let before = ready.len();
            for t in &self.tasks {
                if t.depends_on.iter().all(|d| ready.contains(d.as_str())) {
                    ready.insert(t.id.as_str());
                }
            }
            if before == ready.len() {
                break;
            }
        }
        if ready != task_ids {
            return Err("team_dependency_cycle".into());
        }
        let mut checks = BTreeSet::new();
        let mut verified = BTreeSet::new();
        for c in &self.quality_policy.checks {
            id(&c.id)?;
            hash(&c.verifier_hash)?;
            if !checks.insert(c.id.as_str())
                || c.min_executed == 0
                || c.requirement_ids.is_empty()
                || c.requirement_ids.len() > 64
            {
                return Err("team_invalid_quality_policy".into());
            }
            for r in &c.requirement_ids {
                if !requirements.contains(r.as_str()) {
                    return Err("team_unknown_requirement".into());
                }
                verified.insert(r.as_str());
            }
        }
        if verified != requirements {
            return Err("team_unverified_requirement".into());
        }
        for t in &self.tasks {
            let ids = t.validation_check_ids.iter().collect::<BTreeSet<_>>();
            if ids.len() != t.validation_check_ids.len()
                || ids.iter().any(|c| !checks.contains(c.as_str()))
            {
                return Err("team_invalid_task_checks".into());
            }
            let covered = self
                .quality_policy
                .checks
                .iter()
                .filter(|c| t.validation_check_ids.contains(&c.id))
                .flat_map(|c| c.requirement_ids.iter())
                .collect::<BTreeSet<_>>();
            if t.requirement_ids.iter().any(|r| !covered.contains(r)) {
                return Err("team_unverified_task_requirement".into());
            }
        }
        let mut manual = BTreeSet::new();
        for r in &self.quality_policy.manual_acceptance_ids {
            if !requirements.contains(r.as_str()) || !manual.insert(r) {
                return Err("team_invalid_quality_policy".into());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RunControl {
    Start,
    Pause,
    Resume,
    Stop,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RunStatus {
    Prepared,
    Running,
    Paused,
    Stopping,
    Cancelled,
    Completed,
    Blocked,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum TaskStatus {
    Pending,
    Dispatching,
    Running,
    Reconciling,
    Validating,
    Passed,
    NeedsInput,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SendStatus {
    Pending,
    Dispatching,
    Accepted,
    NotSent,
    Unknown,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunMember {
    pub member: Member,
    pub role: Role,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    pub dispatch_id: String,
    pub member_id: String,
    pub host_epoch: u64,
    pub input_hash: String,
    pub send_status: SendStatus,
    pub native_session_id: Option<String>,
    pub native_turn_id: Option<String>,
    pub native_terminal: bool,
    pub native_outcome: Option<String>,
    pub write_settled: bool,
    pub candidate_hash: Option<String>,
    #[serde(default)]
    pub cancellation: Cancellation,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cancellation {
    pub requests: u32,
    pub next_retry_at_ms: u64,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunTask {
    pub definition: PlannedTask,
    pub status: TaskStatus,
    pub attempts: Vec<Attempt>,
    pub output_hash: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamRun {
    pub run_id: String,
    pub revision: u64,
    pub control_revision: u64,
    #[serde(default)]
    pub pause_requested: bool,
    pub status: RunStatus,
    pub delivery_status: String,
    pub plan: RunPlan,
    pub team_snapshot: Team,
    pub members: Vec<RunMember>,
    pub tasks: Vec<RunTask>,
    pub created_at_ms: u64,
    pub started_at_ms: Option<u64>,
    pub attempts_used: u32,
    pub reworks_used: u32,
    pub blocked_reason: Option<String>,
    pub execution_profile_hash: Option<String>,
    pub candidate_hash: String,
    pub evidence: Vec<String>,
    #[serde(default)]
    pub pending_delivery: Option<DeliveryProposal>,
    #[serde(default)]
    pub member_admission: std::collections::BTreeMap<String, bool>,
    #[serde(default)]
    pub task_answers: Vec<TaskAnswer>,
    #[serde(default)]
    pub retired_members: Vec<String>,
    #[serde(default)]
    pub assignment_overrides: std::collections::BTreeMap<String, String>,
}

impl TeamRun {
    pub(super) fn delivered(&self)->bool {matches!(self.delivery_status.as_str(),"accepted"|"automated")}
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryProposal {
    pub candidate_hash: String,
    pub package_hash: String,
    pub plan_hash: String,
    pub evidence_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskAnswer {
    pub task_id: String,
    pub dispatch_id: String,
    pub question_hash: String,
    pub answer: String,
    pub actor: String,
}
