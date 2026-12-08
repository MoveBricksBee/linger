use super::Result;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Capability {
    Analyze,
    EditCandidate,
    Verify,
    Review,
    Integrate,
    Document,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Lifecycle {
    Draft,
    Active,
    Archived,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Role {
    pub role_id: String,
    pub revision: u64,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub task_kinds: Vec<String>,
    pub inputs: String,
    pub deliverables: String,
    pub capabilities: Vec<Capability>,
    /// Relative candidate paths, never host filesystem permissions.
    pub owned_paths: Vec<String>,
    pub lifecycle: Lifecycle,
    #[serde(default)]
    pub builtin: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoleRef {
    pub role_id: String,
    pub revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Member {
    pub member_id: String,
    pub name: String,
    pub role_ref: RoleRef,
    pub client: String,
    pub model_preference: String,
    pub capabilities: Vec<Capability>,
    pub owned_paths: Vec<String>,
    pub accepting_tasks: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Team {
    pub team_id: String,
    pub revision: u64,
    pub name: String,
    pub brief: String,
    pub members: Vec<Member>,
    pub archived: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    AmendAutonomousGoal {
        #[serde(rename="operationId")] operation_id:String,
        #[serde(rename="sessionId")] session_id:String,
        #[serde(rename="goalId")] goal_id:String,
        #[serde(rename="expectedRequirementRevision")] expected_requirement_revision:u64,
        supplement:String,
    },
    ControlAutonomousGoal {
        #[serde(rename="operationId")]
        operation_id:String,
        #[serde(rename="sessionId")]
        session_id:String,
        #[serde(rename="goalId")]
        goal_id:String,
        control:super::run_types::RunControl,
    },
    SubmitAutonomousGoal {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "sourcePath")]
        source_path: String,
        requirement: String,
    },
    GetAutonomousGoals {
        #[serde(rename = "sessionId")]
        session_id: String,
    },
    GetRunExecution { #[serde(rename="runId")] run_id:String },
    StopGoal {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "goalId")]
        goal_id: String,
        #[serde(rename = "expectedGoalRevision")]
        expected_goal_revision: u64,
    },
    StartGoal {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "goalId")]
        goal_id: String,
        #[serde(rename = "expectedGoalRevision")]
        expected_goal_revision: u64,
    },
    GetGoalExecution {
        #[serde(rename = "goalId")]
        goal_id: String,
    },
    List {},
    GetRole {
        #[serde(rename = "roleId")]
        role_id: String,
        revision: u64,
    },
    GetTeam {
        #[serde(rename = "teamId")]
        team_id: String,
        revision: u64,
    },
    RoleHistory {
        #[serde(rename = "roleId")]
        role_id: String,
        #[serde(default, rename = "beforeRevision")]
        before_revision: Option<u64>,
    },
    SaveRole {
        #[serde(rename = "operationId")]
        operation_id: String,
        role: Role,
    },
    ArchiveRole {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "roleId")]
        role_id: String,
        #[serde(rename = "expectedRevision")]
        expected_revision: u64,
    },
    SaveTeam {
        #[serde(rename = "operationId")]
        operation_id: String,
        team: Team,
    },
    ArchiveTeam {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "teamId")]
        team_id: String,
        #[serde(rename = "expectedRevision")]
        expected_revision: u64,
    },
    PrepareRun {
        #[serde(rename = "operationId")]
        operation_id: String,
        plan: super::run_types::RunPlan,
    },
    GetRun {
        #[serde(rename = "runId")]
        run_id: String,
    },
    ListRuns {},
    RunEvents {
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(default, rename = "afterSeq")]
        after_seq: u64,
    },
    GetRunEvidence {
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "evidenceId")]
        evidence_id: String,
    },
    ControlRun {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "expectedRevision")]
        expected_revision: u64,
        control: super::run_types::RunControl,
    },
    ImportProject {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "projectId")]
        project_id: String,
        name: String,
        #[serde(rename = "sourcePath")]
        source_path: String,
    },
    ListProjects {},
    GetProject {
        #[serde(rename = "projectId")]
        project_id: String,
    },
    SaveGoal {
        #[serde(rename = "operationId")]
        operation_id: String,
        goal: super::operator::Goal,
    },
    GetGoal {
        #[serde(rename = "goalId")]
        goal_id: String,
    },
    ListGoals {},
    RecordAcceptance {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "expectedRevision")]
        expected_revision: u64,
        #[serde(rename = "requirementId")]
        requirement_id: String,
        #[serde(rename = "candidateHash")]
        candidate_hash: String,
        #[serde(rename = "packageHash")]
        package_hash: String,
        accepted: bool,
        note: String,
    },
    RunDecisions {
        #[serde(rename = "runId")]
        run_id: String,
    },
    ControlRunIntent {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "expectedControlRevision")]
        expected_control_revision: u64,
        control: super::run_types::RunControl,
    },
    GetDelivery {
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "packageHash")]
        package_hash: String,
    },

    PrepareGoalRun {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "goalId")]
        goal_id: String,
        #[serde(rename = "expectedGoalRevision")]
        expected_goal_revision: u64,
        plan: super::run_types::RunPlan,
    },
    AnswerRunTask {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "expectedControlRevision")]
        expected_control_revision: u64,
        #[serde(rename = "taskId")]
        task_id: String,
        #[serde(rename = "dispatchId")]
        dispatch_id: String,
        answer: String,
    },
    AnswerRunTaskFromPhone {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "expectedControlRevision")]
        expected_control_revision: u64,
        #[serde(rename = "taskId")]
        task_id: String,
        #[serde(rename = "dispatchId")]
        dispatch_id: String,
        answer: String,
    },
    ReplaceRunMember {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "expectedControlRevision")]
        expected_control_revision: u64,
        #[serde(rename = "previousMemberId")]
        previous_member_id: String,
        member: Member,
    },
    ArchiveRun {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "expectedControlRevision")]
        expected_control_revision: u64,
    },
    ReportRunDefect {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "packageHash")]
        package_hash: String,
        summary: String,
        reproduction: String,
        expected: String,
        actual: String,
    },
    ListArchivedRuns {},
    RestoreRun {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "expectedControlRevision")]
        expected_control_revision: u64,
    },
    CreateDefectGoal {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "defectId")]
        defect_id: String,
    },
    RunDefects {
        #[serde(rename = "runId")]
        run_id: String,
    },
    SetRunMemberAdmission {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "expectedControlRevision")]
        expected_control_revision: u64,
        #[serde(rename = "memberId")]
        member_id: String,
        #[serde(rename = "acceptingTasks")]
        accepting_tasks: bool,
    },
}

impl Request {
    pub fn operation_id(&self) -> Option<&str> {
        match self {
            Self::AmendAutonomousGoal{operation_id,..}=>Some(operation_id),
            Self::ControlAutonomousGoal { operation_id, .. } => Some(operation_id),
            Self::SubmitAutonomousGoal { operation_id, .. } => Some(operation_id),
            Self::StopGoal { operation_id, .. } => Some(operation_id),
            Self::StartGoal { operation_id, .. } => Some(operation_id),
            Self::SaveRole { operation_id, .. }
            | Self::ArchiveRole { operation_id, .. }
            | Self::SaveTeam { operation_id, .. }
            | Self::ArchiveTeam { operation_id, .. }
            | Self::PrepareRun { operation_id, .. }
            | Self::ControlRun { operation_id, .. } => Some(operation_id),
            Self::CreateDefectGoal { operation_id, .. }
            | Self::RestoreRun { operation_id, .. }
            | Self::PrepareGoalRun { operation_id, .. }
            | Self::AnswerRunTask { operation_id, .. }
            | Self::AnswerRunTaskFromPhone { operation_id, .. }
            | Self::ReplaceRunMember { operation_id, .. }
            | Self::ArchiveRun { operation_id, .. }
            | Self::ReportRunDefect { operation_id, .. }
            | Self::ImportProject { operation_id, .. }
            | Self::SaveGoal { operation_id, .. }
            | Self::RecordAcceptance { operation_id, .. }
            | Self::ControlRunIntent { operation_id, .. }
            | Self::SetRunMemberAdmission { operation_id, .. } => Some(operation_id),
            _ => None,
        }
    }
}

pub fn id(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 100
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    {
        return Err("team_invalid_identity".into());
    }
    Ok(())
}

pub fn text(value: &str, max: usize, required: bool) -> Result<()> {
    if value.len() > max || value.contains('\0') || (required && value.trim().is_empty()) {
        return Err("team_invalid_field".into());
    }
    Ok(())
}

pub fn paths(values: &[String]) -> Result<()> {
    if values.is_empty() || values.len() > 64 {
        return Err("team_invalid_scope".into());
    }
    for p in values {
        if p == "." {
            continue;
        }
        if p.len() > 240
            || p.trim() != p
            || p.contains(['\\', ':', '*', '?', '\0'])
            || p.split('/')
                .any(|s| s.is_empty() || s == "." || s == ".." || s.trim() != s)
        {
            return Err("team_invalid_scope".into());
        }
    }
    Ok(())
}

pub fn scope_contains(ceiling: &[String], subset: &[String]) -> bool {
    subset.iter().all(|p| {
        ceiling.iter().any(|c| {
            c == "." || p == c || p.strip_prefix(c).is_some_and(|tail| tail.starts_with('/'))
        })
    })
}

impl Role {
    pub fn validate(&self) -> Result<()> {
        id(&self.role_id)?;
        text(&self.name, 120, true)?;
        text(&self.description, 2_000, false)?;
        text(&self.instructions, 20_000, true)?;
        text(&self.inputs, 4_000, false)?;
        text(&self.deliverables, 4_000, false)?;
        if self.task_kinds.is_empty()
            || self.task_kinds.len() > 24
            || self.capabilities.is_empty()
            || self.capabilities.len() > 6
        {
            return Err("team_invalid_role".into());
        }
        for kind in &self.task_kinds {
            text(kind, 100, true)?;
        }
        paths(&self.owned_paths)
    }
}

impl Team {
    pub fn validate(&self) -> Result<()> {
        id(&self.team_id)?;
        text(&self.name, 120, true)?;
        text(&self.brief, 20_000, false)?;
        if self.members.len() > 32 {
            return Err("team_member_limit".into());
        }
        let mut ids = std::collections::BTreeSet::new();
        for m in &self.members {
            id(&m.member_id)?;
            id(&m.role_ref.role_id)?;
            text(&m.name, 120, true)?;
            text(&m.model_preference, 160, false)?;
            if m.role_ref.revision == 0
                || m.client != "chatgpt"
                || m.capabilities.is_empty()
                || m.capabilities.len() > 6
                || !ids.insert(&m.member_id)
            {
                return Err("team_invalid_member".into());
            }
            paths(&m.owned_paths)?;
        }
        Ok(())
    }
}

pub fn builtin_roles() -> Vec<Role> {
    use Capability::*;
    [
        (
            "lead",
            "负责人",
            "提取原始需求、拆分任务和依赖，提出分工及阻塞项；不得降低验收要求。",
            "plan",
            vec![Analyze, Document],
        ),
        (
            "architect",
            "架构与接口",
            "定义模块边界、接口及数据契约，记录兼容性决策。",
            "design",
            vec![Analyze, Document],
        ),
        (
            "backend",
            "后端开发",
            "在分配的候选路径内实现接口、校验和持久化，提供变更及自检说明。",
            "implement",
            vec![Analyze, EditCandidate],
        ),
        (
            "frontend",
            "前端开发",
            "在分配的候选路径内实现界面、交互和错误状态，提供变更及自检说明。",
            "implement",
            vec![Analyze, EditCandidate],
        ),
        (
            "test",
            "测试与业务验收",
            "直接对照原始需求设计正反场景，向验证 runner 提交检查方案及缺陷复现。",
            "test",
            vec![Analyze, Verify],
        ),
        (
            "review",
            "独立审查",
            "在独立上下文中检查同一候选、需求覆盖和证据，产出有位置及理由的问题。",
            "review",
            vec![Analyze, Review],
        ),
        (
            "integrator",
            "集成",
            "提出候选集成顺序及冲突处理；由控制器核验提交和候选清单。",
            "integrate",
            vec![Analyze, Integrate],
        ),
        (
            "delivery",
            "文档与交付",
            "整理经过验收的成果清单、启动方式、版本和限制。",
            "document",
            vec![Analyze, Document],
        ),
    ]
    .into_iter()
    .map(|(key, name, instructions, kind, capabilities)| Role {
        role_id: format!("builtin-{key}"),
        revision: 1,
        name: name.into(),
        description: instructions.into(),
        instructions: instructions.into(),
        task_kinds: vec![kind.into()],
        inputs: "原始需求、契约及有效候选证据".into(),
        deliverables: "可追溯的职责产物、验证引用及未完成事项".into(),
        capabilities,
        owned_paths: vec![".".into()],
        lifecycle: Lifecycle::Active,
        builtin: true,
    })
    .collect()
}
