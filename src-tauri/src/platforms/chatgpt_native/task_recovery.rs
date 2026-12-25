//! Automatic quota-exhaustion task recovery for ordinary ChatGPT/Codex silent
//! sessions (Plan 1).
//!
//! Guarantees:
//! - Opt-in via `TaskResumePolicy` (initially off; explicit authorized accounts
//!   and workspaces; newly discovered accounts are never auto-included).
//! - Single-claim anti-duplicate dispatch under the store write lock keyed by
//!   `(sourceSessionId, pauseId)`, shared across scheduler, PC, and phone.
//! - Distinguishes `dispatched` ("已提交，正在确认") from `running` ("B 已开始续跑").
//! - Unknown delivery receipts only reconcile (`verify`) and NEVER resend or
//!   fail over to a third account C.
//! - Preserves A's native thread and history; creates an explicit-binding draft
//!   for B with a sanitized local summary and non-escalating permissions.

use std::{
    collections::HashMap,
    path::Path,
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{quota_resume, ACCOUNT_BINDING};
use crate::{
    client_accounts::{self, CandidateQueryInput, CandidateQueryOutcome, Client, TaskResumePolicy},
    platforms::chatgpt_resume::{FIELD as PAUSE_FIELD, QUOTA},
    session_handoff::transcript::{read_local_messages, sanitize_text},
    store::{Session, Store},
    wait::WaitState,
};

pub(crate) const FIELD: &str = "chatgptTaskRecovery";
pub(crate) const CHAIN_FIELD: &str = "chatgptTaskChain";
pub(crate) const MAX_AUTO_ATTEMPTS: u32 = 5;

const FAR_FUTURE_RECHECK_MS: i64 = 5 * 60 * 1000;
const UNKNOWN_RESET_RECHECK_MS: i64 = 60 * 1000;
const BACKOFF_BASE_MS: i64 = 15 * 1000;
const BACKOFF_MAX_MS: i64 = 5 * 60 * 1000;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskRecoveryState {
    pub task_id: String,
    pub root_session_id: String,
    pub source_session_id: String,
    pub pause_id: String,
    pub revision: u64,
    pub policy_revision: u64,
    pub phase: String,
    pub active_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
    pub attempts: u32,
    #[serde(default)]
    pub probe_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at: Option<i64>,
    #[serde(default)]
    pub exhausted_until: HashMap<String, i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub chain: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl TaskRecoveryState {
    fn is_terminal(&self) -> bool {
        matches!(self.phase.as_str(), "completed" | "stopped")
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskChainLink {
    pub task_id: String,
    pub root_session_id: String,
    pub parent_session_id: String,
    pub parent_pause_id: String,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_account_label: Option<String>,
}

/// Trait abstracting candidate probing, draft creation, dispatch, delivery
/// verification, and stop so unit tests can simulate multi-account failover,
/// lost ACKs, crashes, concurrent PC/phone/timer triggers, and A->B->C chains.
pub(crate) trait RecoveryDriver {
    fn query_candidates(
        &self,
        store: &Store,
        input: &CandidateQueryInput<'_>,
    ) -> CandidateQueryOutcome;
    fn create_bound_draft(
        &self,
        store: &Store,
        source_session_id: &str,
        cwd: &str,
        model: &str,
        effort: &str,
        service_tier: &str,
        binding: Value,
        permissions: Option<&Value>,
        chain: &TaskChainLink,
    ) -> Result<String, String>;
    fn submit_to_target(
        &self,
        store: &Store,
        wait: &WaitState,
        target_session_id: &str,
        prompt: String,
        delivery_id: &str,
    ) -> Result<Value, String>;
    fn submit_same_account_resume(
        &self,
        store: &Store,
        wait: &WaitState,
        source_session_id: &str,
        pause_id: &str,
        delivery_id: &str,
    ) -> Result<Value, String>;
    fn delivery_status(
        &self,
        store: &Store,
        wait: &WaitState,
        session_id: &str,
        delivery_id: &str,
    ) -> Option<Value>;
    fn stop_session(
        &self,
        store: &Store,
        wait: &WaitState,
        session_id: &str,
    ) -> Result<Value, String>;
    fn has_queued_messages(&self, session_id: &str) -> bool;
    fn is_busy(&self, wait: &WaitState, session_id: &str) -> bool;
    fn target_permissions_compatible(&self, source_permissions: Option<&Value>) -> Result<(), String>;
    fn maybe_update_default(
        &self,
        store: &Store,
        source_binding: &Value,
        chosen_profile_id: &str,
    ) -> Result<bool, String>;

    fn current_active_profile(
        &self,
        store: &Store,
    ) -> Result<Option<(String, String, Value)>, String> {
        client_accounts::current_chatgpt_profile(store)
    }
}

struct LiveDriver;

impl RecoveryDriver for LiveDriver {
    fn query_candidates(
        &self,
        store: &Store,
        input: &CandidateQueryInput<'_>,
    ) -> CandidateQueryOutcome {
        client_accounts::query_chatgpt_candidates(store, input)
    }

    fn create_bound_draft(
        &self,
        store: &Store,
        source_session_id: &str,
        cwd: &str,
        model: &str,
        effort: &str,
        service_tier: &str,
        binding: Value,
        permissions: Option<&Value>,
        chain: &TaskChainLink,
    ) -> Result<String, String> {
        let params = if service_tier.is_empty() {
            None
        } else {
            Some(json!([{"id":"serviceTier","value":service_tier}]))
        };
        let extra = json!({
            CHAIN_FIELD: chain,
            "chatgptInheritedPermissions": permissions.cloned().unwrap_or(Value::Null),
        });
        let created = super::create_session_with_binding(
            store,
            cwd,
            model,
            effort,
            params.as_ref(),
            binding,
            Some(source_session_id),
            Some(extra),
        )?;
        created["sessionId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "创建接续会话失败：未返回会话 ID".into())
    }

    fn submit_to_target(
        &self,
        store: &Store,
        wait: &WaitState,
        target_session_id: &str,
        prompt: String,
        delivery_id: &str,
    ) -> Result<Value, String> {
        super::submit_with_delivery(
            store,
            wait,
            target_session_id,
            prompt,
            Vec::new(),
            Some(delivery_id),
        )
    }

    fn submit_same_account_resume(
        &self,
        store: &Store,
        wait: &WaitState,
        source_session_id: &str,
        pause_id: &str,
        delivery_id: &str,
    ) -> Result<Value, String> {
        super::submit_quota_resume(
            store,
            wait,
            source_session_id,
            "原账号额度已恢复。请先核对当前工作区和已完成的工作，再从中断处继续完成尚未完成的任务。",
            delivery_id,
            pause_id,
        )
    }

    fn delivery_status(
        &self,
        store: &Store,
        wait: &WaitState,
        session_id: &str,
        delivery_id: &str,
    ) -> Option<Value> {
        super::delivery_status(store, wait, session_id, delivery_id)
    }

    fn stop_session(
        &self,
        store: &Store,
        wait: &WaitState,
        session_id: &str,
    ) -> Result<Value, String> {
        super::stop(store, wait, session_id)
    }

    fn has_queued_messages(&self, session_id: &str) -> bool {
        crate::platforms::chatgpt_desktop::has_queued_phone_replies(session_id)
    }

    fn is_busy(&self, wait: &WaitState, session_id: &str) -> bool {
        super::is_generating(session_id)
            || wait.is_replying(session_id)
            || wait.has_pending_for_session(session_id)
            || wait.model_wait_pending(session_id)
            || crate::platforms::chatgpt_decisions::has_pending(session_id)
    }

    fn target_permissions_compatible(&self, source_permissions: Option<&Value>) -> Result<(), String> {
        check_permissions_non_escalating(source_permissions)
    }

    fn maybe_update_default(
        &self,
        store: &Store,
        source_binding: &Value,
        chosen_profile_id: &str,
    ) -> Result<bool, String> {
        client_accounts::maybe_update_default_from_recovery(
            store,
            source_binding,
            chosen_profile_id,
        )
    }
}

fn scheduler_generations() -> &'static Mutex<HashMap<String, u64>> {
    static MAP: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    MAP.get_or_init(Default::default)
}

fn normalize_workspace(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    dunce::canonicalize(trimmed)
        .unwrap_or_else(|_| Path::new(trimmed).to_path_buf())
        .to_string_lossy()
        .to_string()
}

pub(crate) fn workspace_authorized(policy: &TaskResumePolicy, workspace: &str) -> bool {
    if !policy.enabled || policy.allowed_account_ids.len() < 2 {
        return false;
    }
    if policy.allowed_workspaces.is_empty() {
        return false;
    }
    let normalized = normalize_workspace(workspace);
    if normalized.is_empty() {
        return false;
    }
    policy
        .allowed_workspaces
        .iter()
        .any(|allowed| normalize_workspace(allowed) == normalized)
}

pub(crate) fn check_permissions_non_escalating(source_permissions: Option<&Value>) -> Result<(), String> {
    let Some(perms) = source_permissions.filter(|v| v.is_object()) else {
        return Err("无法确认原会话权限边界，为避免权限扩大已暂停自动续跑，请人工核对".into());
    };
    let sandbox_ok = perms.get("sandbox").is_some_and(|v| v.is_object() || v.is_string());
    let approval_ok = perms.get("approvalPolicy").is_some_and(|v| !v.is_null());
    if !sandbox_ok || !approval_ok {
        return Err("原会话权限或审批策略不明确，无法安全继承到备用账号".into());
    }
    Ok(())
}

pub(crate) fn compute_next_check_ms(
    now_ms: i64,
    reset_at_ms: Option<i64>,
    is_temporary_error: bool,
    probe_failures: u32,
) -> i64 {
    if is_temporary_error {
        let shift = probe_failures.saturating_sub(1).min(5);
        let delay = BACKOFF_BASE_MS.saturating_mul(1i64 << shift).min(BACKOFF_MAX_MS);
        return now_ms.saturating_add(delay);
    }
    match reset_at_ms {
        Some(reset) if reset <= now_ms => now_ms.saturating_add(1_000),
        Some(reset) if reset.saturating_sub(now_ms) > FAR_FUTURE_RECHECK_MS => {
            now_ms.saturating_add(FAR_FUTURE_RECHECK_MS)
        }
        Some(reset) => reset,
        None => now_ms.saturating_add(UNKNOWN_RESET_RECHECK_MS),
    }
}

fn read_recovery(session: &Session) -> Option<TaskRecoveryState> {
    session
        .extra
        .get(FIELD)
        .and_then(|v| serde_json::from_value::<TaskRecoveryState>(v.clone()).ok())
}

fn read_chain(session: &Session) -> Option<TaskChainLink> {
    session
        .extra
        .get(CHAIN_FIELD)
        .and_then(|v| serde_json::from_value::<TaskChainLink>(v.clone()).ok())
}

fn write_recovery(session: &mut Session, state: &TaskRecoveryState) {
    session.extra.insert(
        FIELD.into(),
        serde_json::to_value(state).expect("TaskRecoveryState serializes"),
    );
}

fn git_workspace_snapshot(workspace: &str) -> (Option<String>, Vec<String>) {
    let dir = Path::new(workspace);
    if !dir.is_dir() {
        return (None, Vec::new());
    }
    let branch = crate::commands::no_window_command("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|s| !s.is_empty());
    let status_lines = crate::commands::no_window_command("git")
        .args(["status", "--short", "--untracked-files=normal"])
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .take(40)
                .map(|line| sanitize_text(line))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    (branch, status_lines)
}

fn has_untransferable_attachments(session: &Session, user_message_id: &str) -> bool {
    session
        .messages
        .iter()
        .find(|m| m.id == user_message_id)
        .is_some_and(|m| {
            m.extra
                .get("images")
                .and_then(Value::as_array)
                .is_some_and(|arr| !arr.is_empty())
                || m.extra
                    .get("attachments")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| !arr.is_empty())
        })
}

fn mentions_irreversible_external_action(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const KEYWORDS: &[&str] = &[
        "付款",
        "支付",
        "转账",
        "正式发布",
        "发邮件",
        "外发",
        "wire transfer",
        "payment",
        "checkout",
        "publish to production",
        "send email",
    ];
    KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// Builds a compact, sanitized local task summary from Linger's session record
/// and local git working tree. Never calls a model on exhausted account A,
/// never exports full conversation history, and never closes session A.
pub(crate) fn build_local_handoff_summary(
    session: &Session,
    pause_user_message_id: &str,
    source_label: &str,
) -> Result<(String, Vec<String>), String> {
    build_local_handoff_summary_with(session, pause_user_message_id, source_label, false)
}

fn build_local_handoff_summary_with(
    session: &Session,
    pause_user_message_id: &str,
    source_label: &str,
    allow_irreversible: bool,
) -> Result<(String, Vec<String>), String> {
    let workspace = session
        .workspace
        .as_deref()
        .filter(|ws| !ws.trim().is_empty())
        .ok_or_else(|| "会话缺少有效的工作区路径，无法自动交接".to_string())?;
    if !session.workspace_is_authoritative() || !Path::new(workspace).is_dir() {
        return Err("工作区路径不可确认或目录不存在，请人工核对后再续跑".into());
    }
    if has_untransferable_attachments(session, pause_user_message_id) {
        return Err("最后一条提问包含无法自动验证迁移的附件或图片，请先人工核对后再续跑".into());
    }

    let entries = read_local_messages(session);
    let first_user = entries
        .iter()
        .find(|e| e.role == "user")
        .map(|e| sanitize_text(&e.body))
        .unwrap_or_default();
    let last_user = session
        .messages
        .iter()
        .find(|m| m.id == pause_user_message_id)
        .map(|m| sanitize_text(&m.body))
        .unwrap_or_default();
    if last_user.trim().is_empty() {
        return Err("找不到中断前的最后一条用户任务内容，无法自动交接".into());
    }
    let mut warnings = Vec::new();
    if mentions_irreversible_external_action(&last_user) {
        if !allow_irreversible {
            return Err("当前任务涉及发布、付款或外发等不可逆外部操作，需先人工核实当前状态后再继续".into());
        }
        warnings.push("任务涉及发布或外部操作，请先核对工作区与线上状态再继续".into());
    }

    // If the interrupted prompt was a short follow-up like "继续", include the
    // immediately preceding substantive user instruction for context.
    let prior_user = if last_user.trim().chars().count() <= 24 {
        session
            .messages
            .iter()
            .take_while(|m| m.id != pause_user_message_id)
            .filter(|m| m.role == "user" && m.body.trim().chars().count() > 8)
            .last()
            .map(|m| sanitize_text(&m.body))
            .filter(|text| !text.trim().is_empty() && text != &first_user && text != &last_user)
    } else {
        None
    };

    // Collect concise completed assistant progress (excluding the quota failure warning).
    let warning_id = session
        .extra
        .get(PAUSE_FIELD)
        .and_then(|p| p["warningId"].as_str())
        .unwrap_or("");
    let completed_notes: Vec<String> = session
        .messages
        .iter()
        .filter(|m| m.role == "assistant" && m.id != warning_id && !m.body.trim().is_empty())
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|m| {
            let clean = sanitize_text(&m.body);
            clean.chars().take(600).collect::<String>()
        })
        .collect();

    let (branch, git_changes) = git_workspace_snapshot(workspace);
    let mut prompt = String::new();
    prompt.push_str(if allow_irreversible {
        "【手动换号续跑任务】\n"
    } else {
        "【额度耗尽自动换号续跑任务】\n"
    });
    prompt.push_str(&format!(
        "原会话账号（{}）在执行过程中耗尽额度，由 Linger {}交接给你继续完成剩余工作。\n",
        if source_label.is_empty() { "原账号" } else { source_label },
        if allow_irreversible { "按用户确认" } else { "自动" }
    ));
    prompt.push_str(&format!("工作区路径：{workspace}\n"));
    if let Some(ref br) = branch {
        prompt.push_str(&format!("当前分支：{br}\n"));
    }
    if !first_user.is_empty() && first_user != last_user {
        prompt.push_str("\n## 原始任务目标\n");
        prompt.push_str(&first_user.chars().take(1200).collect::<String>());
        prompt.push('\n');
    }
    if let Some(ref prior) = prior_user {
        prompt.push_str("\n## 中断前的最近任务要求\n");
        prompt.push_str(&prior.chars().take(1600).collect::<String>());
        prompt.push('\n');
    }
    prompt.push_str("\n## 中断前的最新任务要求\n");
    prompt.push_str(&last_user.chars().take(2000).collect::<String>());
    prompt.push('\n');
    if !completed_notes.is_empty() {
        prompt.push_str("\n## 原账号已产出的阶段摘要（仅供参考，请以工作区现状为准）\n");
        for (idx, note) in completed_notes.iter().enumerate() {
            prompt.push_str(&format!("{}. {}\n", idx + 1, note));
        }
    }
    if !git_changes.is_empty() {
        prompt.push_str("\n## 当前工作区文件变更快照（git status --short）\n");
        for line in &git_changes {
            prompt.push_str(line);
            prompt.push('\n');
        }
    } else if branch.is_some() {
        warnings.push("工作区当前无未提交文件变更".into());
    }
    prompt.push_str("\n## 续跑执行要求\n");
    prompt.push_str("1. 请先核对工作区现有文件、分支与变更状态，不要覆盖用户已有修改。\n");
    prompt.push_str("2. 不要重复已经完成且可核验的步骤，直接从中断处继续完成剩余部分并做必要验证。\n");
    prompt.push_str("3. 仅使用获准的工具与权限范围，完成后汇报结果。\n");
    Ok((prompt, warnings))
}

fn is_eligible_for_auto_enrollment(session: &Session, policy: &TaskResumePolicy) -> bool {
    if session.extra.get("chatgptTransport").and_then(Value::as_str) != Some("silent") {
        return false;
    }
    if session
        .extra
        .get("sessionAutonomyMode")
        .is_some_and(|v| v == "unattended")
        || session
            .extra
            .get("chatgptWorkflowReview")
            .and_then(Value::as_bool)
            == Some(true)
        || session
            .extra
            .get("chatgptAccountLocked")
            .and_then(Value::as_bool)
            == Some(true)
        || session
            .extra
            .get("chatgptNativeConnection")
            .and_then(Value::as_str)
            == Some("sharedOwner")
    {
        return false;
    }
    let Some(marker) = session.extra.get(PAUSE_FIELD) else {
        return false;
    };
    if marker["reason"] != QUOTA
        || marker["phase"] != "paused"
        || marker["backfilled"] == true
    {
        return false;
    }
    let Some(binding) = session.extra.get(ACCOUNT_BINDING) else {
        return false;
    };
    let Some(source_id) = binding["id"].as_str() else {
        return false;
    };
    if !policy.allowed_account_ids.iter().any(|id| id == source_id) {
        return false;
    }
    let Some(workspace) = session.workspace.as_deref() else {
        return false;
    };
    workspace_authorized(policy, workspace)
}

/// Called inside `Actor::finish` under the store session mutation when a live
/// silent turn hits `usageLimitExceeded`. Enrolls the recovery record atomically
/// alongside `chatgptPausedTurn` and returns `Some((session_id, pause_id))` to
/// wake the background scheduler after the turn lock is released.
pub(crate) fn enroll_on_quota_failure(
    store_dir: &Path,
    session: &mut Session,
    has_queued_messages: bool,
) -> Option<(String, String)> {
    if has_queued_messages {
        return None;
    }
    let policy = client_accounts::load_task_resume_policy_from_dir(store_dir).ok()?;
    if !is_eligible_for_auto_enrollment(session, &policy) {
        return None;
    }
    let pause_id = session
        .extra
        .get(PAUSE_FIELD)?
        .get("id")?
        .as_str()?
        .to_owned();
    if read_recovery(session).is_some_and(|r| r.pause_id == pause_id) {
        return None;
    }

    let parent_chain = read_chain(session);
    let task_id = parent_chain
        .as_ref()
        .map(|c| c.task_id.clone())
        .unwrap_or_else(|| crate::store::gen_id("task-"));
    let root_session_id = parent_chain
        .as_ref()
        .map(|c| c.root_session_id.clone())
        .unwrap_or_else(|| session.id.clone());
    let attempts = parent_chain.as_ref().map(|c| c.attempts).unwrap_or(0);
    let source_account_id = session
        .extra
        .get(ACCOUNT_BINDING)
        .and_then(|b| b["id"].as_str())
        .map(str::to_owned);
    let source_account_label = source_account_id
        .as_deref()
        .and_then(|id| client_accounts::profile_label_from_dir(store_dir, id));

    let now = crate::store::now_ms();
    let (phase, reason, message) = if attempts >= MAX_AUTO_ATTEMPTS {
        (
            "paused".to_owned(),
            Some("max_attempts".to_owned()),
            Some(format!(
                "本任务已达到最大自动续跑次数上限（{MAX_AUTO_ATTEMPTS} 次），请人工检查后继续。"
            )),
        )
    } else {
        (
            "waiting".to_owned(),
            None,
            Some("原账号额度已用完，正在检查已授权的备用账号…".to_owned()),
        )
    };
    let state = TaskRecoveryState {
        task_id,
        root_session_id,
        source_session_id: session.id.clone(),
        pause_id: pause_id.clone(),
        revision: 1,
        policy_revision: policy.policy_revision,
        phase: phase.clone(),
        active_session_id: session.id.clone(),
        target_session_id: None,
        source_account_id,
        source_account_label,
        target_account_id: None,
        target_account_label: None,
        delivery_id: None,
        attempts,
        probe_failures: 0,
        next_check_at: (phase == "waiting").then_some(now),
        exhausted_until: HashMap::new(),
        reason,
        message,
        error: None,
        warnings: Vec::new(),
        chain: vec![session.id.clone()],
        created_at: now,
        updated_at: now,
    };
    write_recovery(session, &state);
    (phase == "waiting").then_some((session.id.clone(), pause_id))
}

/// Resets cumulative auto-resume attempt count when a completed task receives
/// an independent new user question.
pub(crate) fn on_new_user_message(session: &mut Session) {
    if let Some(mut rec) = read_recovery(session) {
        if !matches!(rec.phase.as_str(), "completed" | "stopped" | "running") {
            rec.phase = "stopped".into();
            rec.reason = Some("superseded_by_user".into());
            rec.next_check_at = None;
            rec.revision += 1;
            rec.updated_at = crate::store::now_ms();
            write_recovery(session, &rec);
        }
    }
    if let Some(mut chain) = read_chain(session) {
        // After a delivered/completed turn, an independent new question resets attempts.
        if session
            .extra
            .get("chatgptNativeState")
            .and_then(Value::as_str)
            == Some("completed")
        {
            chain.attempts = 0;
            session.extra.insert(
                CHAIN_FIELD.into(),
                serde_json::to_value(chain).expect("TaskChainLink serializes"),
            );
        }
    }
}

/// Called when target session B actually starts a turn or emits output.
/// Transitions source & root task state from `dispatched` ("已提交，正在确认")
/// to `running` ("A 额度已用完，B 已开始续跑"), atomically updating the root
/// task's `activeSessionId` and marking the source pause marker as `resumed`.
pub(crate) fn on_target_turn_started(store: &Store, target_session_id: &str) {
    let mut changed = false;
    let _ = store.mutate_sessions(|data| {
        let Some(chain) = data
            .sessions
            .iter()
            .find(|s| s.id == target_session_id)
            .and_then(read_chain)
        else {
            return;
        };
        let now = crate::store::now_ms();
        let src_label = chain
            .source_account_label
            .as_deref()
            .unwrap_or("原账号");
        let dst_label = chain
            .target_account_label
            .as_deref()
            .unwrap_or("备用账号");
        let banner = format!("{src_label} 额度已用完，{dst_label} 已开始续跑");

        if let Some(parent) = data
            .sessions
            .iter_mut()
            .find(|s| s.id == chain.parent_session_id)
        {
            if let Some(mut rec) = read_recovery(parent) {
                if rec.pause_id == chain.parent_pause_id
                    && matches!(rec.phase.as_str(), "dispatched" | "unknown")
                {
                    rec.phase = "running".into();
                    rec.active_session_id = target_session_id.to_owned();
                    rec.next_check_at = None;
                    rec.reason = None;
                    rec.error = None;
                    rec.message = Some(banner.clone());
                    rec.revision += 1;
                    rec.updated_at = now;
                    if !rec.chain.iter().any(|id| id == target_session_id) {
                        rec.chain.push(target_session_id.to_owned());
                    }
                    write_recovery(parent, &rec);
                    if let Some(pause) = parent.extra.get_mut(PAUSE_FIELD) {
                        if pause["id"] == chain.parent_pause_id {
                            pause["phase"] = json!("resumed");
                        }
                    }
                    changed = true;
                }
            }
        }
        // Update root task A so A -> B -> C always points directly to active executor C!
        if chain.root_session_id != chain.parent_session_id {
            if let Some(root) = data
                .sessions
                .iter_mut()
                .find(|s| s.id == chain.root_session_id)
            {
                if let Some(mut rec) = read_recovery(root) {
                    if rec.task_id == chain.task_id && rec.active_session_id != target_session_id {
                        rec.active_session_id = target_session_id.to_owned();
                        rec.target_session_id = Some(target_session_id.to_owned());
                        rec.target_account_id = chain.target_account_id.clone();
                        rec.target_account_label = chain.target_account_label.clone();
                        rec.attempts = rec.attempts.max(chain.attempts);
                        rec.phase = "running".into();
                        rec.message = Some(banner);
                        rec.revision += 1;
                        rec.updated_at = now;
                        if !rec.chain.iter().any(|id| id == target_session_id) {
                            rec.chain.push(target_session_id.to_owned());
                        }
                        write_recovery(root, &rec);
                        changed = true;
                    }
                }
            }
        }
    });
    if changed {
        crate::bridge::request_state_push();
    }
}

/// Called when target session B finishes its turn cleanly (`status == "completed"`).
pub(crate) fn on_target_turn_completed(store: &Store, target_session_id: &str) {
    let mut changed = false;
    let _ = store.mutate_sessions(|data| {
        let Some(chain) = data
            .sessions
            .iter()
            .find(|s| s.id == target_session_id)
            .and_then(read_chain)
        else {
            return;
        };
        let now = crate::store::now_ms();
        for sid in [chain.parent_session_id.as_str(), chain.root_session_id.as_str()] {
            if let Some(row) = data.sessions.iter_mut().find(|s| s.id == sid) {
                if let Some(mut rec) = read_recovery(row) {
                    if rec.task_id == chain.task_id
                        && rec.active_session_id == target_session_id
                        && matches!(rec.phase.as_str(), "dispatched" | "running")
                    {
                        rec.phase = "completed".into();
                        rec.next_check_at = None;
                        rec.revision += 1;
                        rec.updated_at = now;
                        write_recovery(row, &rec);
                        changed = true;
                    }
                }
            }
        }
    });
    if changed {
        crate::bridge::request_state_push();
    }
}

/// Spawns a non-blocking timer worker for a waiting recovery session.
/// Each schedule increments a generation token so pause/stop/new-message
/// immediately invalidates older timers.
pub(crate) fn schedule_check(
    app: tauri::AppHandle,
    session_id: String,
    pause_id: String,
    delay_ms: u64,
) {
    use tauri::Manager;
    let gen = {
        let mut map = scheduler_generations()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let next = map.get(&session_id).copied().unwrap_or(0).saturating_add(1);
        map.insert(session_id.clone(), next);
        next
    };
    let _ = std::thread::Builder::new()
        .name(format!("task-recovery-{}", session_id.chars().take(12).collect::<String>()))
        .spawn(move || {
            if delay_ms > 0 {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            let current = scheduler_generations()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&session_id)
                .copied()
                .unwrap_or(0);
            if current != gen {
                return;
            }
            let store = app.state::<Store>();
            let wait = app.state::<WaitState>();
            if let Ok(state) = step_with(&store, &wait, &session_id, &pause_id, false, &LiveDriver) {
                if state.phase == "waiting" {
                    if let Some(next_at) = state.next_check_at {
                        let wait_ms = next_at.saturating_sub(crate::store::now_ms()).max(1_000) as u64;
                        schedule_check(app.clone(), session_id, pause_id, wait_ms);
                    }
                }
            }
        });
}

pub(crate) fn invalidate_timers(session_id: &str) {
    let mut map = scheduler_generations()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let next = map.get(session_id).copied().unwrap_or(0).saturating_add(1);
    map.insert(session_id.to_owned(), next);
}

/// Startup recovery: restores registered active task recoveries without ever
/// replaying an unknown or already-dispatched send.
pub(crate) fn recover_on_startup(app: tauri::AppHandle) {
    use tauri::Manager;
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    let items: Vec<(String, TaskRecoveryState)> = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter_map(|s| read_recovery(s).map(|r| (s.id.clone(), r)))
            .filter(|(_, r)| !r.is_terminal() && r.phase != "paused" && r.phase != "needs_review")
            .collect()
    });
    for (sid, rec) in items {
        let _ = recover_one_on_startup_with(&store, &wait, &sid, &rec.pause_id, &LiveDriver);
        let refreshed = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == sid)
                .and_then(read_recovery)
        });
        if let Some(state) = refreshed {
            if state.phase == "waiting" {
                let delay = state
                    .next_check_at
                    .map(|at| at.saturating_sub(crate::store::now_ms()).max(500) as u64)
                    .unwrap_or(1_000);
                schedule_check(app.clone(), sid, state.pause_id, delay);
            }
        }
    }
}

pub(crate) fn recover_one_on_startup_with(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    pause_id: &str,
    driver: &impl RecoveryDriver,
) -> Result<TaskRecoveryState, String> {
    let rec = store
        .read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == session_id)
                .and_then(read_recovery)
        })
        .ok_or("未找到任务恢复记录")?;
    if rec.pause_id != pause_id {
        return Err("恢复记录版本已变化".into());
    }
    match rec.phase.as_str() {
        "waiting" => Ok(rec),
        "preparing" | "draft_created" => {
            // Check whether the target draft was provably never sent (no user messages & no delivery receipt).
            let provably_unsent = match (&rec.target_session_id, &rec.delivery_id) {
                (Some(tid), Some(did)) => {
                    let status = driver.delivery_status(store, wait, tid, did);
                    let has_msgs = store.read(|d| {
                        d.sessions
                            .sessions
                            .iter()
                            .find(|s| s.id == *tid)
                            .is_some_and(|s| !s.messages.is_empty())
                    });
                    status.is_none() && !has_msgs
                }
                (None, _) => true,
                (Some(tid), None) => store.read(|d| {
                    d.sessions
                        .sessions
                        .iter()
                        .find(|s| s.id == *tid)
                        .is_none_or(|s| s.messages.is_empty())
                }),
            };
            let mut updated = rec;
            updated.revision += 1;
            updated.updated_at = crate::store::now_ms();
            if provably_unsent {
                updated.phase = "waiting".into();
                updated.next_check_at = Some(updated.updated_at);
                updated.message = Some("重启后已恢复等待检查，原草稿未发送。".into());
            } else {
                updated.phase = "unknown".into();
                updated.next_check_at = None;
                updated.message = Some("重启后发送结果待核对，已停止自动重发，请先核对状态。".into());
            }
            persist_recovery_state(store, session_id, &updated)?;
            Ok(updated)
        }
        "dispatched" | "unknown" => verify_with(store, wait, session_id, pause_id, driver),
        _ => Ok(rec),
    }
}

fn persist_recovery_state(
    store: &Store,
    session_id: &str,
    state: &TaskRecoveryState,
) -> Result<(), String> {
    store.mutate_sessions(|data| {
        if let Some(session) = data.sessions.iter_mut().find(|s| s.id == session_id) {
            write_recovery(session, state);
        }
    })?;
    crate::bridge::request_state_push();
    Ok(())
}

/// Core single-claim execution step.
/// Shared by the automatic timer, PC `checkNow`/`resume`, and phone `checkNow`/`resume`.
pub(crate) fn step_with(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    pause_id: &str,
    manual_confirmed: bool,
    driver: &impl RecoveryDriver,
) -> Result<TaskRecoveryState, String> {
    if driver.has_queued_messages(session_id) {
        return Err("原会话已有排队中的新问题，优先处理原会话排队消息".into());
    }
    if driver.is_busy(wait, session_id) {
        return Err("原会话仍在执行或等待处理，请先查看当前状态".into());
    }

    let policy = client_accounts::task_resume_policy(store)?;

    // Step 1: Atomically claim `(sourceSessionId, pauseId)` under the store write lock.
    struct Claimed {
        state: TaskRecoveryState,
        session_snapshot: Session,
        binding: Value,
        model: String,
        effort: String,
        service_tier: String,
        pause_user_message_id: String,
        permissions: Option<Value>,
        reusable_target_id: Option<String>,
    }

    let claimed = store.mutate_sessions(|data| -> Result<Claimed, String> {
        let session = data
            .sessions
            .iter_mut()
            .find(|s| s.id == session_id)
            .ok_or("会话不存在")?;
        let mut rec = read_recovery(session).ok_or("此会话没有自动续跑记录")?;
        if rec.pause_id != pause_id {
            return Err("暂停标识已更新，请刷新状态".into());
        }
        if matches!(rec.phase.as_str(), "preparing" | "draft_created") {
            return Err("已有续跑检查正在进行，请稍候".into());
        }
        if matches!(rec.phase.as_str(), "dispatched" | "unknown" | "running" | "completed") {
            return Err("任务已提交或正在核对中，禁止重复派发".into());
        }
        if rec.phase == "stopped" {
            return Err("自动续跑已停止".into());
        }
        if rec.phase == "paused" && !manual_confirmed {
            return Err("自动续跑已暂停".into());
        }
        if rec.phase == "needs_review" && !manual_confirmed {
            return Err("请先核对工作区状态后再继续".into());
        }
        if !policy.enabled {
            rec.phase = "paused".into();
            rec.reason = Some("policy_disabled".into());
            rec.next_check_at = None;
            rec.message = Some("自动换号续跑策略已关闭，请手动继续或重新开启。".into());
            rec.revision += 1;
            rec.updated_at = crate::store::now_ms();
            write_recovery(session, &rec);
            return Err("自动换号续跑已关闭".into());
        }
        if rec.attempts >= MAX_AUTO_ATTEMPTS {
            rec.phase = "paused".into();
            rec.reason = Some("max_attempts".into());
            rec.next_check_at = None;
            rec.message = Some(format!(
                "整条任务已达到自动续跑上限（{MAX_AUTO_ATTEMPTS} 次），请人工接管。"
            ));
            rec.revision += 1;
            rec.updated_at = crate::store::now_ms();
            write_recovery(session, &rec);
            return Err("已达到自动续跑次数上限".into());
        }
        let marker = quota_resume::validate(session, pause_id)?.clone();
        let workspace = session.workspace.as_deref().unwrap_or("");
        if !workspace_authorized(&policy, workspace) {
            rec.phase = "paused".into();
            rec.reason = Some("unauthorized_workspace".into());
            rec.next_check_at = None;
            rec.message = Some("当前项目未在自动续跑授权范围内，保留原账号。".into());
            rec.revision += 1;
            rec.updated_at = crate::store::now_ms();
            write_recovery(session, &rec);
            return Err("当前项目未授权自动续跑".into());
        }
        let binding = session
            .extra
            .get(ACCOUNT_BINDING)
            .cloned()
            .ok_or("原会话缺少账号绑定，禁止套用当前默认账号")?;
        let model = session
            .extra
            .get("chatgptAppliedModel")
            .or_else(|| session.extra.get("preferredModel"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let effort = session
            .extra
            .get("chatgptAppliedEffort")
            .or_else(|| session.extra.get("preferredEffort"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let service_tier = session
            .extra
            .get("chatgptAppliedServiceTier")
            .or_else(|| session.extra.get("preferredServiceTier"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let permissions = session.extra.get("chatgptAppliedPermissions").cloned();
        let pause_user_message_id = marker["userMessageId"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let reusable_target_id = rec.target_session_id.clone();

        rec.phase = "preparing".into();
        rec.policy_revision = policy.policy_revision;
        rec.revision += 1;
        rec.updated_at = crate::store::now_ms();
        rec.error = None;
        rec.message = Some("正在实时核验原账号及已授权备用账号额度…".into());
        write_recovery(session, &rec);

        Ok(Claimed {
            state: rec,
            session_snapshot: session.clone(),
            binding,
            model,
            effort,
            service_tier,
            pause_user_message_id,
            permissions,
            reusable_target_id,
        })
    })??;
    crate::bridge::request_state_push();

    let claim_rev = claimed.state.revision;
    let mut rec = claimed.state;

    // Step 2: Outside store lock, probe real-time quota & candidates.
    let deadline = Instant::now() + Duration::from_secs(30);
    let query_input = CandidateQueryInput {
        current_binding: Some(&claimed.binding),
        model: &claimed.model,
        effort: &claimed.effort,
        service_tier: &claimed.service_tier,
        allowed_ids: Some(&policy.allowed_account_ids),
        exclude_ids: &[],
        exhausted_until: &rec.exhausted_until,
        deadline,
    };
    let outcome = driver.query_candidates(store, &query_input);
    let now = crate::store::now_ms();

    match outcome {
        CandidateQueryOutcome::SourceRecovered => {
            let delivery_id = format!("task-recovery-same-{pause_id}-{}", rec.attempts + 1);
            // Re-verify under lock and persist dispatched intent BEFORE sending.
            let allowed = recheck_and_mark_dispatched(
                store,
                session_id,
                pause_id,
                claim_rev,
                policy.policy_revision,
                &session_id.to_owned(),
                &delivery_id,
                rec.source_account_id.clone(),
                rec.source_account_label.clone(),
            )?;
            if !allowed {
                return Err("状态已变化，已取消本次派发".into());
            }
            let send_res = driver.submit_same_account_resume(
                store,
                wait,
                session_id,
                pause_id,
                &delivery_id,
            );
            return finalize_dispatch_result(
                store,
                session_id,
                pause_id,
                &session_id.to_owned(),
                &delivery_id,
                send_res,
                None,
                &claimed.binding,
                driver,
            );
        }
        CandidateQueryOutcome::SwitchTo {
            profile_id,
            label,
            binding: target_binding,
            exhausted_id,
            source_reset_ms,
        } => {
            if let Some(ms) = source_reset_ms {
                rec.exhausted_until.insert(exhausted_id, ms);
            }
            // Check permissions non-escalation BEFORE creating draft or sending.
            if let Err(perm_err) = driver.target_permissions_compatible(claimed.permissions.as_ref()) {
                rec.phase = "needs_review".into();
                rec.reason = Some("permission_escalation".into());
                rec.next_check_at = None;
                rec.error = Some(perm_err.clone());
                rec.message = Some(perm_err);
                rec.revision += 1;
                rec.updated_at = crate::store::now_ms();
                persist_if_claim_matches(store, session_id, claim_rev, &rec)?;
                return Ok(rec);
            }
            // Build local task summary and run workspace/safety checks (no model call on A!).
            let (prompt, warnings) = match build_local_handoff_summary(
                &claimed.session_snapshot,
                &claimed.pause_user_message_id,
                rec.source_account_label.as_deref().unwrap_or("原账号"),
            ) {
                Ok(built) => built,
                Err(review_err) => {
                    rec.phase = "needs_review".into();
                    rec.reason = Some("needs_review".into());
                    rec.next_check_at = None;
                    rec.error = Some(review_err.clone());
                    rec.message = Some(review_err);
                    rec.revision += 1;
                    rec.updated_at = crate::store::now_ms();
                    persist_if_claim_matches(store, session_id, claim_rev, &rec)?;
                    return Ok(rec);
                }
            };
            rec.warnings = warnings;
            let chain = TaskChainLink {
                task_id: rec.task_id.clone(),
                root_session_id: rec.root_session_id.clone(),
                parent_session_id: session_id.to_owned(),
                parent_pause_id: pause_id.to_owned(),
                attempts: rec.attempts + 1,
                source_account_id: rec.source_account_id.clone(),
                source_account_label: rec.source_account_label.clone(),
                target_account_id: Some(profile_id.clone()),
                target_account_label: Some(label.clone()),
            };

            let cwd = claimed
                .session_snapshot
                .workspace
                .as_deref()
                .unwrap_or("");
            // Reuse a proven-unsent draft if one was already recorded for this same target account.
            let target_session_id = if let Some(existing_tid) = claimed
                .reusable_target_id
                .as_deref()
                .filter(|_| rec.target_account_id.as_deref() == Some(profile_id.as_str()))
                .filter(|tid| {
                    store.read(|d| {
                        d.sessions
                            .sessions
                            .iter()
                            .find(|s| s.id == *tid)
                            .is_some_and(|s| s.messages.is_empty())
                    })
                }) {
                existing_tid.to_owned()
            } else {
                driver.create_bound_draft(
                    store,
                    session_id,
                    cwd,
                    &claimed.model,
                    &claimed.effort,
                    &claimed.service_tier,
                    target_binding,
                    claimed.permissions.as_ref(),
                    &chain,
                )?
            };

            let delivery_id = format!("task-recovery-{pause_id}-{}", rec.attempts + 1);
            // Re-check all invariants under lock BEFORE sending!
            let still_valid = !driver.has_queued_messages(session_id)
                && !driver.is_busy(wait, session_id)
                && recheck_and_mark_dispatched(
                    store,
                    session_id,
                    pause_id,
                    claim_rev,
                    policy.policy_revision,
                    &target_session_id,
                    &delivery_id,
                    Some(profile_id.clone()),
                    Some(label.clone()),
                )?;
            if !still_valid {
                // Clean up only the un-dispatched, unclaimed draft we just created.
                cleanup_unsent_draft(store, &target_session_id);
                return Err("原会话状态或策略已变化，已取消派发并清理未发送草稿".into());
            }

            let send_res = driver.submit_to_target(
                store,
                wait,
                &target_session_id,
                prompt,
                &delivery_id,
            );
            finalize_dispatch_result(
                store,
                session_id,
                pause_id,
                &target_session_id,
                &delivery_id,
                send_res,
                Some(&profile_id),
                &claimed.binding,
                driver,
            )
        }
        CandidateQueryOutcome::AllExhausted {
            reset_at_ms,
            per_account_resets,
            ..
        } => {
            rec.phase = "waiting".into();
            rec.probe_failures = 0;
            rec.exhausted_until.extend(per_account_resets);
            rec.next_check_at = Some(compute_next_check_ms(now, reset_at_ms, false, 0));
            rec.reason = Some("all_exhausted".into());
            rec.message = Some("额度全部用完，已按最早可恢复时间排程复查。".into());
            rec.revision += 1;
            rec.updated_at = now;
            persist_if_claim_matches(store, session_id, claim_rev, &rec)?;
            Ok(rec)
        }
        CandidateQueryOutcome::QuotaUnknown { reason } => {
            rec.phase = "waiting".into();
            rec.probe_failures = rec.probe_failures.saturating_add(1);
            rec.next_check_at = Some(compute_next_check_ms(now, None, true, rec.probe_failures));
            rec.reason = Some("quota_unknown".into());
            rec.error = Some(reason);
            rec.message = Some("额度无法确认，正在退避重试核验。".into());
            rec.revision += 1;
            rec.updated_at = now;
            persist_if_claim_matches(store, session_id, claim_rev, &rec)?;
            Ok(rec)
        }
        CandidateQueryOutcome::ModelUnavailable { reason } => {
            rec.phase = "paused".into();
            rec.next_check_at = None;
            rec.reason = Some("model_unavailable".into());
            rec.error = Some(reason.clone());
            rec.message = Some(format!("模型不可用：{reason}。请人工选择兼容账号或继续等待原账号。"));
            rec.revision += 1;
            rec.updated_at = now;
            persist_if_claim_matches(store, session_id, claim_rev, &rec)?;
            Ok(rec)
        }
        CandidateQueryOutcome::AuthOrIdentityFailed { reason } => {
            rec.phase = "paused".into();
            rec.next_check_at = None;
            rec.reason = Some("auth_failed".into());
            rec.error = Some(reason.clone());
            rec.message = Some(format!("授权失效或账号身份变化：{reason}。请人工核对登录状态。"));
            rec.revision += 1;
            rec.updated_at = now;
            persist_if_claim_matches(store, session_id, claim_rev, &rec)?;
            Ok(rec)
        }
        CandidateQueryOutcome::NoAuthorizedBackup => {
            rec.phase = "paused".into();
            rec.next_check_at = None;
            rec.reason = Some("no_authorized_backup".into());
            rec.message = Some("没有可用于本项目的已授权备用账号，保留原账号。".into());
            rec.revision += 1;
            rec.updated_at = now;
            persist_if_claim_matches(store, session_id, claim_rev, &rec)?;
            Ok(rec)
        }
    }
}

fn persist_if_claim_matches(
    store: &Store,
    session_id: &str,
    expected_claim_rev: u64,
    next: &TaskRecoveryState,
) -> Result<(), String> {
    store.mutate_sessions(|data| {
        if let Some(session) = data.sessions.iter_mut().find(|s| s.id == session_id) {
            if read_recovery(session).is_some_and(|r| r.revision == expected_claim_rev) {
                write_recovery(session, next);
            }
        }
    })?;
    crate::bridge::request_state_push();
    Ok(())
}

fn recheck_and_mark_dispatched(
    store: &Store,
    session_id: &str,
    pause_id: &str,
    expected_claim_rev: u64,
    expected_policy_rev: u64,
    target_session_id: &str,
    delivery_id: &str,
    target_account_id: Option<String>,
    target_account_label: Option<String>,
) -> Result<bool, String> {
    let policy = client_accounts::task_resume_policy(store)?;
    if !policy.enabled || policy.policy_revision != expected_policy_rev {
        return Ok(false);
    }
    let ok = store.mutate_sessions(|data| {
        let Some(session) = data.sessions.iter_mut().find(|s| s.id == session_id) else {
            return false;
        };
        let Some(mut rec) = read_recovery(session) else {
            return false;
        };
        if rec.revision != expected_claim_rev
            || rec.pause_id != pause_id
            || rec.phase != "preparing"
            || quota_resume::validate(session, pause_id).is_err()
        {
            return false;
        }
        rec.phase = "dispatched".into();
        rec.target_session_id = Some(target_session_id.to_owned());
        rec.target_account_id = target_account_id;
        rec.target_account_label = target_account_label;
        rec.delivery_id = Some(delivery_id.to_owned());
        rec.attempts = rec.attempts.saturating_add(1);
        rec.next_check_at = None;
        rec.reason = None;
        rec.error = None;
        rec.message = Some("已提交，正在确认目标账号开始执行…".into());
        rec.revision += 1;
        rec.updated_at = crate::store::now_ms();
        write_recovery(session, &rec);
        true
    })?;
    if ok {
        crate::bridge::request_state_push();
    }
    Ok(ok)
}

fn cleanup_unsent_draft(store: &Store, draft_session_id: &str) {
    let _ = store.mutate_sessions(|data| {
        if let Some(pos) = data.sessions.iter().position(|s| {
            s.id == draft_session_id
                && s.messages.is_empty()
                && s.extra.get("draft") == Some(&Value::Bool(true))
                && s.extra.get(CHAIN_FIELD).is_some()
        }) {
            data.sessions.remove(pos);
        }
    });
}

fn finalize_dispatch_result(
    store: &Store,
    source_session_id: &str,
    pause_id: &str,
    target_session_id: &str,
    delivery_id: &str,
    send_result: Result<Value, String>,
    chosen_profile_id: Option<&str>,
    source_binding: &Value,
    driver: &impl RecoveryDriver,
) -> Result<TaskRecoveryState, String> {
    let now = crate::store::now_ms();
    match send_result {
        Ok(_) => {
            // Coordinate new-session default update in this single probe round when `automatic` is also ON.
            if let Some(profile_id) = chosen_profile_id {
                let _ = driver.maybe_update_default(store, source_binding, profile_id);
            }
            // Remain in `dispatched` ("已提交，正在确认") unless `on_target_turn_started` already advanced it to `running`.
            let state = store
                .read(|d| {
                    d.sessions
                        .sessions
                        .iter()
                        .find(|s| s.id == source_session_id)
                        .and_then(read_recovery)
                })
                .ok_or("找不到任务恢复记录")?;
            let _ = (pause_id, target_session_id, delivery_id);
            Ok(state)
        }
        Err(err) if super::delivery_unknown(&err) || err.contains("尚未确认发送结果") => {
            let state = store.mutate_sessions(|data| {
                let session = data
                    .sessions
                    .iter_mut()
                    .find(|s| s.id == source_session_id)?;
                let mut rec = read_recovery(session)?;
                if rec.phase != "running" && rec.phase != "completed" {
                    rec.phase = "unknown".into();
                    rec.next_check_at = None;
                    rec.error = Some(err.clone());
                    rec.message = Some("继续结果待核对：已提交但未收到确认，已禁止重复派发或改投其他账号。".into());
                    rec.revision += 1;
                    rec.updated_at = now;
                    write_recovery(session, &rec);
                }
                Some(rec)
            })?
            .ok_or("找不到任务恢复记录")?;
            crate::bridge::request_state_push();
            Ok(state)
        }
        Err(err) => {
            // Provably rejected before acceptance: return to waiting with backoff.
            let state = store.mutate_sessions(|data| {
                let session = data
                    .sessions
                    .iter_mut()
                    .find(|s| s.id == source_session_id)?;
                let mut rec = read_recovery(session)?;
                if rec.phase == "dispatched" {
                    rec.phase = "waiting".into();
                    rec.probe_failures = rec.probe_failures.saturating_add(1);
                    rec.next_check_at = Some(compute_next_check_ms(now, None, true, rec.probe_failures));
                    rec.error = Some(err.clone());
                    rec.message = Some(format!("派发未成功，已排程重试：{err}"));
                    rec.revision += 1;
                    rec.updated_at = now;
                    write_recovery(session, &rec);
                }
                Some(rec)
            })?
            .ok_or("找不到任务恢复记录")?;
            crate::bridge::request_state_push();
            Ok(state)
        }
    }
}

/// Read-only reconciliation for `dispatched` / `unknown` deliveries. NEVER resends.
pub(crate) fn verify_with(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    pause_id: &str,
    driver: &impl RecoveryDriver,
) -> Result<TaskRecoveryState, String> {
    let rec = store
        .read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|s| s.id == session_id)
                .and_then(read_recovery)
        })
        .ok_or("找不到任务恢复记录")?;
    if rec.pause_id != pause_id {
        return Err("恢复记录版本已变化".into());
    }
    if !matches!(rec.phase.as_str(), "dispatched" | "unknown") {
        return Ok(rec);
    }
    let Some(target_id) = rec.target_session_id.clone() else {
        return Ok(rec);
    };
    let Some(delivery_id) = rec.delivery_id.clone() else {
        return Ok(rec);
    };
    let status = driver.delivery_status(store, wait, &target_id, &delivery_id);
    if status.as_ref().is_some_and(|s| s["accepted"] == true) {
        on_target_turn_started(store, &target_id);
        return store
            .read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == session_id)
                    .and_then(read_recovery)
            })
            .ok_or_else(|| "找不到任务恢复记录".into());
    }
    if status.as_ref().is_some_and(|s| s["deliveryRejected"] == true) {
        let mut updated = rec;
        updated.phase = "paused".into();
        updated.next_check_at = None;
        updated.message = Some("已核对：目标账号未接收该次派发，可重新检查或手动继续。".into());
        updated.revision += 1;
        updated.updated_at = crate::store::now_ms();
        persist_recovery_state(store, session_id, &updated)?;
        return Ok(updated);
    }
    let mut updated = rec;
    updated.phase = "unknown".into();
    updated.next_check_at = None;
    updated.message = Some("待核对：暂无法确认目标账号是否已接收本次续跑，请勿重复发送。".into());
    updated.revision += 1;
    updated.updated_at = crate::store::now_ms();
    persist_recovery_state(store, session_id, &updated)?;
    Ok(updated)
}

fn restore_manual_handoff_state(
    store: &Store,
    session_id: &str,
    expected_claim_rev: u64,
    previous: Option<TaskRecoveryState>,
) {
    let _ = store.mutate_sessions(|data| {
        if let Some(session) = data.sessions.iter_mut().find(|s| s.id == session_id) {
            if read_recovery(session).is_some_and(|r| r.revision == expected_claim_rev) {
                if let Some(prev) = previous {
                    write_recovery(session, &prev);
                } else {
                    session.extra.remove(FIELD);
                }
            }
        }
    });
    crate::bridge::request_state_push();
}

/// Explicit user-triggered handoff from a quota-paused silent session to a new
/// silent session bound to the currently active default ChatGPT account.
/// Does not require `taskResumePolicy.enabled`, preserves original session
/// history untouched, and keeps single-claim / anti-duplicate invariants.
pub(crate) fn handoff_to_current_with(
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    pause_id: &str,
    driver: &impl RecoveryDriver,
) -> Result<Value, String> {
    if driver.has_queued_messages(session_id) {
        return Err("原会话已有排队中的新问题，请先处理原会话排队消息".into());
    }
    if driver.is_busy(wait, session_id) {
        return Err("原会话仍在执行或等待处理，请先查看当前状态".into());
    }
    let Some((target_profile_id, target_label, mut target_binding)) =
        driver.current_active_profile(store)?
    else {
        return Err("当前没有可用的默认 ChatGPT 账号，请先在客户端账号中选择默认账号".into());
    };
    let target_account_id = target_binding["accountId"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    invalidate_timers(session_id);

    struct ManualClaim {
        state: TaskRecoveryState,
        previous: Option<TaskRecoveryState>,
        session_snapshot: Session,
        model: String,
        effort: String,
        service_tier: String,
        pause_user_message_id: String,
        permissions: Option<Value>,
        source_label: String,
    }

    let claimed = store.mutate_sessions(|data| -> Result<ManualClaim, String> {
        let session = data
            .sessions
            .iter_mut()
            .find(|s| s.id == session_id)
            .ok_or("会话不存在")?;
        if session
            .extra
            .get("chatgptTransport")
            .and_then(Value::as_str)
            != Some("silent")
        {
            return Err("仅支持从静默后台会话一键换号续跑".into());
        }
        let marker = quota_resume::validate(session, pause_id)?.clone();
        let previous = read_recovery(session);
        if let Some(prev) = previous.as_ref().filter(|r| r.pause_id == pause_id) {
            if matches!(
                prev.phase.as_str(),
                "preparing" | "draft_created" | "dispatched" | "unknown" | "running" | "completed"
            ) {
                return Err("此暂停任务已提交换号续跑或正在核对，请勿重复发起".into());
            }
        }
        let source_binding = session.extra.get(ACCOUNT_BINDING);
        let source_profile_id = source_binding
            .and_then(|b| b["id"].as_str())
            .map(str::to_owned);
        let source_account_id = source_binding
            .and_then(|b| b["accountId"].as_str())
            .unwrap_or("");
        if source_profile_id.as_deref() == Some(target_profile_id.as_str())
            || (!source_account_id.is_empty() && source_account_id == target_account_id)
        {
            return Err("当前默认账号与原会话绑定账号相同，请先在客户端账号中切换到有额度的账号".into());
        }
        let source_label = source_profile_id
            .as_deref()
            .and_then(|id| client_accounts::profile_label_by_id(store, id))
            .unwrap_or_else(|| "原账号".into());

        let model = session
            .extra
            .get("chatgptAppliedModel")
            .or_else(|| session.extra.get("preferredModel"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let effort = session
            .extra
            .get("chatgptAppliedEffort")
            .or_else(|| session.extra.get("preferredEffort"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let service_tier = session
            .extra
            .get("chatgptAppliedServiceTier")
            .or_else(|| session.extra.get("preferredServiceTier"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let permissions = session.extra.get("chatgptAppliedPermissions").cloned();
        let pause_user_message_id = marker["userMessageId"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        let now = crate::store::now_ms();
        let prev_chain = read_chain(session);
        let next_rev = previous.as_ref().map(|r| r.revision).unwrap_or(0) + 1;
        let rec = TaskRecoveryState {
            task_id: previous
                .as_ref()
                .map(|r| r.task_id.clone())
                .or_else(|| prev_chain.as_ref().map(|c| c.task_id.clone()))
                .unwrap_or_else(|| crate::store::gen_id("task-")),
            root_session_id: previous
                .as_ref()
                .map(|r| r.root_session_id.clone())
                .or_else(|| prev_chain.as_ref().map(|c| c.root_session_id.clone()))
                .unwrap_or_else(|| session.id.clone()),
            source_session_id: session.id.clone(),
            pause_id: pause_id.to_owned(),
            revision: next_rev,
            policy_revision: previous.as_ref().map(|r| r.policy_revision).unwrap_or(0),
            phase: "preparing".into(),
            active_session_id: session.id.clone(),
            target_session_id: None,
            source_account_id: source_profile_id,
            source_account_label: Some(source_label.clone()),
            target_account_id: Some(target_profile_id.clone()),
            target_account_label: Some(target_label.clone()),
            delivery_id: None,
            attempts: previous
                .as_ref()
                .map(|r| r.attempts)
                .or_else(|| prev_chain.as_ref().map(|c| c.attempts))
                .unwrap_or(0),
            probe_failures: 0,
            next_check_at: None,
            exhausted_until: previous
                .as_ref()
                .map(|r| r.exhausted_until.clone())
                .unwrap_or_default(),
            reason: Some("manual_handoff".into()),
            message: Some(format!("正在用当前账号（{target_label}）创建接续会话…")),
            error: None,
            warnings: Vec::new(),
            chain: previous
                .as_ref()
                .map(|r| r.chain.clone())
                .filter(|c| !c.is_empty())
                .unwrap_or_else(|| vec![session.id.clone()]),
            created_at: previous.as_ref().map(|r| r.created_at).unwrap_or(now),
            updated_at: now,
        };
        write_recovery(session, &rec);

        Ok(ManualClaim {
            state: rec,
            previous,
            session_snapshot: session.clone(),
            model,
            effort,
            service_tier,
            pause_user_message_id,
            permissions,
            source_label,
        })
    })??;
    crate::bridge::request_state_push();

    let claim_rev = claimed.state.revision;
    let mut rec = claimed.state;

    if let Some(perms) = claimed.permissions.as_ref() {
        if let Err(err) = driver.target_permissions_compatible(Some(perms)) {
            restore_manual_handoff_state(store, session_id, claim_rev, claimed.previous);
            return Err(err);
        }
    }

    let (prompt, warnings) = match build_local_handoff_summary_with(
        &claimed.session_snapshot,
        &claimed.pause_user_message_id,
        &claimed.source_label,
        true,
    ) {
        Ok(built) => built,
        Err(err) => {
            restore_manual_handoff_state(store, session_id, claim_rev, claimed.previous);
            return Err(err);
        }
    };
    rec.warnings = warnings;
    if !claimed.model.is_empty() {
        target_binding["model"] = json!(claimed.model);
    }

    let chain = TaskChainLink {
        task_id: rec.task_id.clone(),
        root_session_id: rec.root_session_id.clone(),
        parent_session_id: session_id.to_owned(),
        parent_pause_id: pause_id.to_owned(),
        attempts: rec.attempts + 1,
        source_account_id: rec.source_account_id.clone(),
        source_account_label: rec.source_account_label.clone(),
        target_account_id: Some(target_profile_id.clone()),
        target_account_label: Some(target_label.clone()),
    };

    let cwd = claimed
        .session_snapshot
        .workspace
        .as_deref()
        .unwrap_or("");
    let target_session_id = match driver.create_bound_draft(
        store,
        session_id,
        cwd,
        &claimed.model,
        &claimed.effort,
        &claimed.service_tier,
        target_binding,
        claimed.permissions.as_ref(),
        &chain,
    ) {
        Ok(id) => id,
        Err(err) => {
            restore_manual_handoff_state(store, session_id, claim_rev, claimed.previous);
            return Err(err);
        }
    };

    let delivery_id = format!("manual-handoff-{pause_id}-{}", rec.attempts + 1);
    let dispatched_rev = claim_rev + 1;
    let marked = !driver.has_queued_messages(session_id)
        && !driver.is_busy(wait, session_id)
        && store.mutate_sessions(|data| {
            let Some(session) = data.sessions.iter_mut().find(|s| s.id == session_id) else {
                return false;
            };
            let Some(mut cur) = read_recovery(session) else {
                return false;
            };
            if cur.revision != claim_rev
                || cur.pause_id != pause_id
                || cur.phase != "preparing"
                || quota_resume::validate(session, pause_id).is_err()
            {
                return false;
            }
            cur.phase = "dispatched".into();
            cur.target_session_id = Some(target_session_id.clone());
            cur.target_account_id = Some(target_profile_id.clone());
            cur.target_account_label = Some(target_label.clone());
            cur.delivery_id = Some(delivery_id.clone());
            cur.attempts = cur.attempts.saturating_add(1);
            cur.next_check_at = None;
            cur.reason = Some("manual_handoff".into());
            cur.error = None;
            cur.warnings = rec.warnings.clone();
            cur.message = Some(format!("已提交给 {target_label}，正在确认开始执行…"));
            cur.revision = dispatched_rev;
            cur.updated_at = crate::store::now_ms();
            write_recovery(session, &cur);
            true
        })?;
    if !marked {
        cleanup_unsent_draft(store, &target_session_id);
        restore_manual_handoff_state(store, session_id, claim_rev, claimed.previous);
        return Err("原会话状态已变化，已取消本次换号续跑".into());
    }
    crate::bridge::request_state_push();

    match driver.submit_to_target(store, wait, &target_session_id, prompt, &delivery_id) {
        Ok(_) => {
            let state = store
                .read(|d| {
                    d.sessions
                        .sessions
                        .iter()
                        .find(|s| s.id == session_id)
                        .and_then(read_recovery)
                })
                .ok_or("找不到任务恢复记录")?;
            Ok(json!({
                "ok": true,
                "recovery": state,
                "targetSessionId": target_session_id,
            }))
        }
        Err(err) if super::delivery_unknown(&err) || err.contains("尚未确认发送结果") => {
            let state = store
                .mutate_sessions(|data| {
                    let session = data.sessions.iter_mut().find(|s| s.id == session_id)?;
                    let mut cur = read_recovery(session)?;
                    if cur.phase != "running" && cur.phase != "completed" {
                        cur.phase = "unknown".into();
                        cur.next_check_at = None;
                        cur.error = Some(err.clone());
                        cur.message = Some(
                            "继续结果待核对：已提交但未收到确认，已禁止重复派发或改投其他账号。"
                                .into(),
                        );
                        cur.revision += 1;
                        cur.updated_at = crate::store::now_ms();
                        write_recovery(session, &cur);
                    }
                    Some(cur)
                })?
                .ok_or("找不到任务恢复记录")?;
            crate::bridge::request_state_push();
            Ok(json!({
                "ok": true,
                "recovery": state,
                "targetSessionId": target_session_id,
            }))
        }
        Err(err) => {
            cleanup_unsent_draft(store, &target_session_id);
            restore_manual_handoff_state(store, session_id, dispatched_rev, claimed.previous);
            Err(err)
        }
    }
}

pub(crate) fn control(
    store: &Store,
    wait: &WaitState,
    app: Option<tauri::AppHandle>,
    request: &Value,
) -> Result<Value, String> {
    control_with(store, wait, app, request, &LiveDriver)
}

pub(crate) fn control_with(
    store: &Store,
    wait: &WaitState,
    app: Option<tauri::AppHandle>,
    request: &Value,
    driver: &impl RecoveryDriver,
) -> Result<Value, String> {
    let action = request["action"].as_str().ok_or("缺少任务续跑操作")?;
    if action == "capabilities" {
        return Ok(cross_client_capabilities());
    }
    let session_id = request["sessionId"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("缺少会话 ID")?;
    crate::session_list::guard_visible(store, session_id)?;
    let existing = store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(read_recovery)
    });
    if action == "status" {
        return Ok(json!({
            "ok": true,
            "recovery": existing,
            "capabilities": cross_client_capabilities(),
        }));
    }
    if action == "handoffToCurrent" {
        let pause_id = request["pauseId"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("缺少暂停标识")?;
        return handoff_to_current_with(store, wait, session_id, pause_id, driver);
    }
    let mut rec = existing.ok_or("当前会话没有自动续跑记录")?;
    let pause_id = request["pauseId"]
        .as_str()
        .unwrap_or(&rec.pause_id)
        .to_owned();
    if pause_id != rec.pause_id {
        return Err("暂停状态已更新，请刷新会话".into());
    }

    match action {
        "checkNow" | "resume" => {
            invalidate_timers(session_id);
            let manual_confirmed = action == "resume" || request["confirmed"] == true;
            let next = step_with(store, wait, session_id, &pause_id, manual_confirmed, driver)?;
            if next.phase == "waiting" {
                if let (Some(app_handle), Some(next_at)) = (app, next.next_check_at) {
                    let delay = next_at.saturating_sub(crate::store::now_ms()).max(1_000) as u64;
                    schedule_check(app_handle, session_id.to_owned(), pause_id, delay);
                }
            }
            Ok(json!({"ok": true, "recovery": next}))
        }
        "pause" => {
            invalidate_timers(session_id);
            if matches!(rec.phase.as_str(), "waiting" | "needs_review") {
                rec.phase = "paused".into();
                rec.next_check_at = None;
                rec.reason = Some("paused".into());
                rec.message = Some("已暂停自动等待检查，可随时手动恢复或继续。".into());
                rec.revision += 1;
                rec.updated_at = crate::store::now_ms();
                persist_recovery_state(store, session_id, &rec)?;
            }
            Ok(json!({"ok": true, "recovery": rec}))
        }
        "verify" => {
            let next = verify_with(store, wait, session_id, &pause_id, driver)?;
            Ok(json!({"ok": true, "recovery": next}))
        }
        "stop" => {
            invalidate_timers(session_id);
            let executor_id = rec.active_session_id.clone();
            let stop_target = if matches!(rec.phase.as_str(), "dispatched" | "running") {
                rec.target_session_id.clone().unwrap_or(executor_id)
            } else {
                String::new()
            };
            let stop_receipt = if !stop_target.is_empty() {
                Some(driver.stop_session(store, wait, &stop_target)?)
            } else {
                None
            };
            rec.phase = "stopped".into();
            rec.next_check_at = None;
            rec.reason = Some("stopped".into());
            rec.message = Some(if stop_receipt.is_some() {
                "已停止当前执行账号并结束自动续跑。".into()
            } else {
                "已停止自动续跑，不再派发新任务。".into()
            });
            rec.revision += 1;
            rec.updated_at = crate::store::now_ms();
            persist_recovery_state(store, session_id, &rec)?;
            Ok(json!({"ok": true, "recovery": rec, "stopReceipt": stop_receipt}))
        }
        _ => Err("不支持的任务续跑操作".into()),
    }
}

/// Plan 1 A4: Cross-client ordinary-session quota recovery capability matrix
/// and candidate probe delegating to `client_accounts::managed::probe_workflow_quota`
/// for clients with verified per-account bindings and quota checks (Grok CLI,
/// Kiro CLI, Antigravity), while keeping wait/manual-only for Claude Code,
/// Cursor / Grok Build, and Grok Bot.
pub(crate) fn cross_client_capabilities() -> Value {
    json!({
        "chatgpt": { "autoAccountResume": true, "mode": "full", "label": "ChatGPT / Codex 静默会话" },
        "grok": { "autoAccountResume": true, "mode": "managed_probe", "label": "Grok CLI" },
        "kiro": { "autoAccountResume": true, "mode": "managed_probe", "label": "Kiro CLI" },
        "antigravity": { "autoAccountResume": true, "mode": "managed_probe", "label": "Antigravity" },
        "claude": { "autoAccountResume": false, "mode": "wait_or_manual", "label": "Claude Code（仅支持等待或手动切换）" },
        "cursor": { "autoAccountResume": false, "mode": "wait_or_manual", "label": "Cursor / Grok Build（仅支持等待或手动切换）" },
        "grok-bot": { "autoAccountResume": false, "mode": "wait_or_manual", "label": "Grok Bot（仅支持等待或手动切换）" },
    })
}

pub(crate) fn probe_cross_client_ordinary_quota(
    store: &Store,
    client: Client,
    session_id: &str,
    workspace: &str,
    model: &str,
    excluded: &[String],
    deadline: Instant,
) -> Result<Value, String> {
    if !matches!(client, Client::Grok | Client::Kiro | Client::Antigravity) {
        return Ok(json!({
            "supported": false,
            "mode": "wait_or_manual",
            "message": format!("{} 的备用账号额度暂无法独立核验，仅支持等待或手动切换", client.label())
        }));
    }
    let current = client_accounts::managed::session_profile(store, client, session_id)?;
    let mut candidates = crate::workflows::types::QuotaCandidates {
        excluded: excluded.to_vec(),
        source_reset_ms: None,
    };
    let outcome = client_accounts::managed::probe_workflow_quota(
        store,
        client,
        current.as_ref().map(|p| p.id.as_str()),
        workspace,
        model,
        &mut candidates,
        deadline,
    );
    Ok(match outcome {
        client_accounts::managed::WorkflowQuotaCheck::Recovered => {
            json!({"supported":true,"outcome":"recovered"})
        }
        client_accounts::managed::WorkflowQuotaCheck::SwitchTo {
            profile,
            exhausted_id,
        } => json!({
            "supported": true,
            "outcome": "switch_to",
            "profileId": profile.id,
            "label": profile.identity.label,
            "exhaustedId": exhausted_id,
        }),
        client_accounts::managed::WorkflowQuotaCheck::AllExhausted {
            reset_at_ms,
            exhausted_id,
        } => json!({
            "supported": true,
            "outcome": "all_exhausted",
            "resetAtMs": reset_at_ms,
            "exhaustedId": exhausted_id,
        }),
        client_accounts::managed::WorkflowQuotaCheck::Unavailable { reason } => {
            json!({"supported":true,"outcome":"unavailable","reason":reason})
        }
        client_accounts::managed::WorkflowQuotaCheck::NoManagedAccounts => {
            json!({"supported":true,"outcome":"no_managed_accounts"})
        }
        client_accounts::managed::WorkflowQuotaCheck::AccountMissing => {
            json!({"supported":true,"outcome":"account_missing"})
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    struct MockRecoveryDriver {
        outcome: RefCell<CandidateQueryOutcome>,
        send_result: RefCell<Result<Value, String>>,
        delivery_status_result: RefCell<Option<Value>>,
        sends: Cell<usize>,
        same_resumes: Cell<usize>,
        stops: Cell<usize>,
        drafts: Cell<usize>,
        queued: Cell<bool>,
        busy: Cell<bool>,
        default_updates: Cell<usize>,
        last_prompt: RefCell<String>,
        last_stopped: RefCell<String>,
        active_profile: RefCell<Option<(String, String, Value)>>,
    }

    impl MockRecoveryDriver {
        fn new(outcome: CandidateQueryOutcome) -> Self {
            Self {
                outcome: RefCell::new(outcome),
                send_result: RefCell::new(Ok(json!({"ok":true}))),
                delivery_status_result: RefCell::new(None),
                sends: Cell::new(0),
                same_resumes: Cell::new(0),
                stops: Cell::new(0),
                drafts: Cell::new(0),
                queued: Cell::new(false),
                busy: Cell::new(false),
                default_updates: Cell::new(0),
                last_prompt: RefCell::new(String::new()),
                last_stopped: RefCell::new(String::new()),
                active_profile: RefCell::new(None),
            }
        }
    }

    impl RecoveryDriver for MockRecoveryDriver {
        fn query_candidates(
            &self,
            _store: &Store,
            _input: &CandidateQueryInput<'_>,
        ) -> CandidateQueryOutcome {
            self.outcome.borrow().clone()
        }

        fn create_bound_draft(
            &self,
            store: &Store,
            _source_session_id: &str,
            cwd: &str,
            _model: &str,
            _effort: &str,
            _service_tier: &str,
            binding: Value,
            _permissions: Option<&Value>,
            chain: &TaskChainLink,
        ) -> Result<String, String> {
            let n = self.drafts.get() + 1;
            self.drafts.set(n);
            let id = format!("chatgpt-backup-{n}");
            store.op_seed_empty_session(&id, |row| {
                row.workspace = Some(cwd.to_owned());
                row.workspace_source = Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into());
                row.extra.insert("platform".into(), json!("chatgpt"));
                row.extra.insert("chatgptTransport".into(), json!("silent"));
                row.extra.insert("draft".into(), json!(true));
                row.extra.insert(ACCOUNT_BINDING.into(), binding);
                row.extra
                    .insert(CHAIN_FIELD.into(), serde_json::to_value(chain).unwrap());
            })?;
            Ok(id)
        }

        fn submit_to_target(
            &self,
            _store: &Store,
            _wait: &WaitState,
            _target_session_id: &str,
            prompt: String,
            _delivery_id: &str,
        ) -> Result<Value, String> {
            self.sends.set(self.sends.get() + 1);
            *self.last_prompt.borrow_mut() = prompt;
            self.send_result.borrow().clone()
        }

        fn submit_same_account_resume(
            &self,
            _store: &Store,
            _wait: &WaitState,
            _source_session_id: &str,
            _pause_id: &str,
            _delivery_id: &str,
        ) -> Result<Value, String> {
            self.same_resumes.set(self.same_resumes.get() + 1);
            self.send_result.borrow().clone()
        }

        fn delivery_status(
            &self,
            _store: &Store,
            _wait: &WaitState,
            _session_id: &str,
            _delivery_id: &str,
        ) -> Option<Value> {
            self.delivery_status_result.borrow().clone()
        }

        fn stop_session(
            &self,
            _store: &Store,
            _wait: &WaitState,
            session_id: &str,
        ) -> Result<Value, String> {
            self.stops.set(self.stops.get() + 1);
            *self.last_stopped.borrow_mut() = session_id.to_owned();
            Ok(json!({"ok":true,"stopped":session_id}))
        }

        fn has_queued_messages(&self, _session_id: &str) -> bool {
            self.queued.get()
        }

        fn is_busy(&self, _wait: &WaitState, _session_id: &str) -> bool {
            self.busy.get()
        }

        fn target_permissions_compatible(
            &self,
            source_permissions: Option<&Value>,
        ) -> Result<(), String> {
            check_permissions_non_escalating(source_permissions)
        }

        fn maybe_update_default(
            &self,
            _store: &Store,
            _source_binding: &Value,
            _chosen_profile_id: &str,
        ) -> Result<bool, String> {
            self.default_updates.set(self.default_updates.get() + 1);
            Ok(true)
        }

        fn current_active_profile(
            &self,
            store: &Store,
        ) -> Result<Option<(String, String, Value)>, String> {
            if let Some(custom) = self.active_profile.borrow().clone() {
                return Ok(Some(custom));
            }
            client_accounts::current_chatgpt_profile(store)
        }
    }

    fn setup_paused_session() -> (tempfile::TempDir, Store, WaitState, String, String, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("project");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = Store::load(dir.path().to_owned());
        client_accounts::seed_phone_route_registry(&store);
        let listed = client_accounts::handle(&store, json!({"action":"list"}), true).unwrap();
        let rev = listed["revision"].as_u64().unwrap();
        let a_id = listed["accounts"][0]["id"].as_str().unwrap().to_owned();
        let b_id = listed["accounts"][1]["id"].as_str().unwrap().to_owned();
        let c_id = listed["accounts"][2]["id"].as_str().unwrap().to_owned();
        client_accounts::handle(
            &store,
            json!({
                "action": "taskResumePolicy",
                "revision": rev,
                "enabled": true,
                "allowedAccountIds": [a_id, b_id, c_id],
                "allowedWorkspaces": [workspace.to_string_lossy()],
            }),
            true,
        )
        .unwrap();

        let thread = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let error = json!({"codexErrorInfo":"usageLimitExceeded","message":"You've hit your usage limit."});
        let binding = json!({"id": a_id, "userId": "fixture-user-A", "accountId": "fixture-workspace-A", "generation": 1});
        let mut session: Session = serde_json::from_value(json!({
            "id": "chatgpt-source-a",
            "title": "重构模块",
            "platform": "chatgpt",
            "workspace": workspace.to_string_lossy(),
            "workspace_source": "authoritative",
            "chatgptTransport": "silent",
            "chatgptThreadId": thread,
            "chatgptNativeState": "failed",
            "chatgptNativeConnection": "owned",
            "chatgptAppliedModel": "gpt-5",
            "chatgptAppliedPermissions": {"sandbox":{"type":"workspaceWrite"},"approvalPolicy":"on-request"},
            "chatgptClientAccountBinding": binding,
            "chatgptNativeReceipt": {
                "status": "failed",
                "turnId": "turn-1",
                "finishedAt": 10,
                "clientUserMessageId": "u1",
                "error": error
            },
            "messages": [
                {"role":"user","id":"u1","ts":1,"body":"完成剩余单元测试"},
                {"role":"assistant","id":"a1","ts":2,"body":"已写入标记文件 marker.txt"},
                {"role":"user","id":"u2","ts":3,"body":"运行剩余测试并验证",
                    "chatgptNativeTurnId":"turn-1","chatgptNativeThreadId":thread},
                {"role":"assistant","id":"w1","ts":4,"body":quota_resume::failure_notice(Some(&error))}
            ]
        }))
        .unwrap();
        assert!(quota_resume::mark_fresh(&mut session, Some(&binding)));
        let enrolled = enroll_on_quota_failure(store.dir(), &mut session, false);
        assert!(enrolled.is_some());
        let pause_id = enrolled.unwrap().1;
        store
            .mutate_sessions(|data| data.sessions.push(session))
            .unwrap();
        (dir, store, WaitState::default(), "chatgpt-source-a".into(), pause_id, b_id, c_id)
    }

    #[test]
    fn task_recovery_dispatches_once_distinguishes_started_and_stops_executor_b() {
        let (_dir, store, wait, sid, pause_id, b_id, _c_id) = setup_paused_session();
        let driver = MockRecoveryDriver::new(CandidateQueryOutcome::SwitchTo {
            profile_id: b_id.clone(),
            label: "B@example.invalid".into(),
            binding: json!({"id":b_id,"userId":"fixture-user-B","accountId":"fixture-workspace-B"}),
            exhausted_id: "a".into(),
            source_reset_ms: Some(crate::store::now_ms() + 3_600_000),
        });

        let after_dispatch = step_with(&store, &wait, &sid, &pause_id, false, &driver).unwrap();
        assert_eq!(after_dispatch.phase, "dispatched");
        assert_eq!(after_dispatch.attempts, 1);
        assert_eq!(driver.sends.get(), 1);
        assert_eq!(driver.drafts.get(), 1);
        assert_eq!(driver.default_updates.get(), 1);
        assert!(driver.last_prompt.borrow().contains("marker.txt"));

        // Second concurrent trigger (PC / phone / timer) MUST NOT dispatch again!
        assert!(step_with(&store, &wait, &sid, &pause_id, false, &driver).is_err());
        assert_eq!(driver.sends.get(), 1);

        // Observing B's actual turn start promotes phase to `running` and updates activeSessionId!
        let target_id = after_dispatch.target_session_id.clone().unwrap();
        on_target_turn_started(&store, &target_id);
        let running = store
            .read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == sid)
                    .and_then(read_recovery)
            })
            .unwrap();
        assert_eq!(running.phase, "running");
        assert_eq!(running.active_session_id, target_id);
        assert!(running.message.as_deref().unwrap().contains("已开始续跑"));

        // Stop targets actual executor B, not A!
        let stopped = control_with(
            &store,
            &wait,
            None,
            &json!({"action":"stop","sessionId":sid,"pauseId":pause_id}),
            &driver,
        )
        .unwrap();
        assert_eq!(stopped["recovery"]["phase"], "stopped");
        assert_eq!(driver.stops.get(), 1);
        assert_eq!(driver.last_stopped.borrow().as_str(), target_id.as_str());
    }

    #[test]
    fn task_recovery_unknown_delivery_never_resends_or_fails_over_to_c() {
        let (_dir, store, wait, sid, pause_id, b_id, _c_id) = setup_paused_session();
        let driver = MockRecoveryDriver::new(CandidateQueryOutcome::SwitchTo {
            profile_id: b_id.clone(),
            label: "B@example.invalid".into(),
            binding: json!({"id":b_id,"userId":"fixture-user-B","accountId":"fixture-workspace-B"}),
            exhausted_id: "a".into(),
            source_reset_ms: None,
        });
        *driver.send_result.borrow_mut() = Err("[delivery_unknown] lost ACK".into());

        let unknown = step_with(&store, &wait, &sid, &pause_id, false, &driver).unwrap();
        assert_eq!(unknown.phase, "unknown");
        assert_eq!(driver.sends.get(), 1);

        // Restart recovery checks delivery_status and NEVER resends!
        let recovered = recover_one_on_startup_with(&store, &wait, &sid, &pause_id, &driver).unwrap();
        assert_eq!(recovered.phase, "unknown");
        assert_eq!(driver.sends.get(), 1);

        // Another step attempt is rejected while unknown!
        assert!(step_with(&store, &wait, &sid, &pause_id, true, &driver).is_err());
        assert_eq!(driver.sends.get(), 1);

        // Once delivery_status confirms accepted, verify promotes to running cleanly.
        *driver.delivery_status_result.borrow_mut() = Some(json!({"accepted":true}));
        let verified = verify_with(&store, &wait, &sid, &pause_id, &driver).unwrap();
        assert_eq!(verified.phase, "running");
        assert_eq!(driver.sends.get(), 1);
    }

    #[test]
    fn task_recovery_waits_with_exact_timers_and_distinct_failure_reasons() {
        let (_dir, store, wait, sid, pause_id, _b_id, _c_id) = setup_paused_session();
        let now = crate::store::now_ms();
        let soon = now + 90_000;
        let driver = MockRecoveryDriver::new(CandidateQueryOutcome::AllExhausted {
            reset_at_ms: Some(soon),
            exhausted_id: None,
            source_reset_ms: Some(soon),
            per_account_resets: HashMap::new(),
        });
        let waiting = step_with(&store, &wait, &sid, &pause_id, false, &driver).unwrap();
        assert_eq!(waiting.phase, "waiting");
        assert_eq!(waiting.reason.as_deref(), Some("all_exhausted"));
        assert_eq!(waiting.attempts, 0, "probes must not consume attempt budget");
        assert!(waiting.next_check_at.is_some());

        // Temporary read failure -> backoff starting at 15s (distinct `quota_unknown`).
        *driver.outcome.borrow_mut() = CandidateQueryOutcome::QuotaUnknown {
            reason: "network_timeout".into(),
        };
        let unknown_q = step_with(&store, &wait, &sid, &pause_id, false, &driver).unwrap();
        assert_eq!(unknown_q.phase, "waiting");
        assert_eq!(unknown_q.reason.as_deref(), Some("quota_unknown"));
        assert_eq!(unknown_q.probe_failures, 1);

        // Incompatible model -> paused with `model_unavailable`.
        *driver.outcome.borrow_mut() = CandidateQueryOutcome::ModelUnavailable {
            reason: "no backup supports gpt-5".into(),
        };
        let bad_model = step_with(&store, &wait, &sid, &pause_id, false, &driver).unwrap();
        assert_eq!(bad_model.phase, "paused");
        assert_eq!(bad_model.reason.as_deref(), Some("model_unavailable"));
    }

    #[test]
    fn task_recovery_blocks_when_queued_messages_or_missing_permissions() {
        let (_dir, store, wait, sid, pause_id, b_id, _c_id) = setup_paused_session();
        let driver = MockRecoveryDriver::new(CandidateQueryOutcome::SwitchTo {
            profile_id: b_id.clone(),
            label: "B@example.invalid".into(),
            binding: json!({"id":b_id,"userId":"fixture-user-B","accountId":"fixture-workspace-B"}),
            exhausted_id: "a".into(),
            source_reset_ms: None,
        });
        driver.queued.set(true);
        assert!(step_with(&store, &wait, &sid, &pause_id, false, &driver).is_err());
        assert_eq!(driver.sends.get(), 0);
        driver.queued.set(false);

        // Clear source permissions -> blocks auto-dispatch to avoid privilege escalation!
        store
            .mutate_sessions(|data| {
                data.sessions
                    .iter_mut()
                    .find(|s| s.id == sid)
                    .unwrap()
                    .extra
                    .remove("chatgptAppliedPermissions");
            })
            .unwrap();
        let review = step_with(&store, &wait, &sid, &pause_id, false, &driver).unwrap();
        assert_eq!(review.phase, "needs_review");
        assert_eq!(review.reason.as_deref(), Some("permission_escalation"));
        assert_eq!(driver.sends.get(), 0);
    }

    #[test]
    fn task_recovery_chain_a_to_b_to_c_updates_root_active_session_and_keeps_attempts() {
        let (_dir, store, wait, sid_a, pause_a, b_id, c_id) = setup_paused_session();
        let driver = MockRecoveryDriver::new(CandidateQueryOutcome::SwitchTo {
            profile_id: b_id.clone(),
            label: "B@example.invalid".into(),
            binding: json!({"id":b_id,"userId":"fixture-user-B","accountId":"fixture-workspace-B"}),
            exhausted_id: "a".into(),
            source_reset_ms: None,
        });
        let dispatched_b = step_with(&store, &wait, &sid_a, &pause_a, false, &driver).unwrap();
        let sid_b = dispatched_b.target_session_id.clone().unwrap();
        on_target_turn_started(&store, &sid_b);

        // Now B exhausts and hands off to C!
        let thread_b = "bbbbbbbb-bbbb-cccc-dddd-eeeeeeeeeeee";
        let error = json!({"codexErrorInfo":"usageLimitExceeded","message":"You've hit your usage limit."});
        let binding_b = json!({"id": b_id, "userId": "fixture-user-B", "accountId": "fixture-workspace-B"});
        let pause_b = store
            .mutate_sessions(|data| {
                let b = data.sessions.iter_mut().find(|s| s.id == sid_b).unwrap();
                b.extra.insert("chatgptThreadId".into(), json!(thread_b));
                b.extra.insert("chatgptNativeState".into(), json!("failed"));
                b.extra.insert("chatgptNativeConnection".into(), json!("owned"));
                b.extra.insert("chatgptAppliedModel".into(), json!("gpt-5"));
                b.extra.insert(
                    "chatgptAppliedPermissions".into(),
                    json!({"sandbox":{"type":"workspaceWrite"},"approvalPolicy":"on-request"}),
                );
                b.extra.insert(
                    "chatgptNativeReceipt".into(),
                    json!({"status":"failed","turnId":"turn-b","finishedAt":20,"clientUserMessageId":"ub1","error":error}),
                );
                b.messages = vec![
                    serde_json::from_value(json!({"role":"user","id":"ub1","ts":15,"body":"继续剩余任务","chatgptNativeTurnId":"turn-b","chatgptNativeThreadId":thread_b})).unwrap(),
                    serde_json::from_value(json!({"role":"assistant","id":"wb1","ts":16,"body":quota_resume::failure_notice(Some(&error))})).unwrap(),
                ];
                assert!(quota_resume::mark_fresh(b, Some(&binding_b)));
                enroll_on_quota_failure(store.dir(), b, false).unwrap().1
            })
            .unwrap();

        *driver.outcome.borrow_mut() = CandidateQueryOutcome::SwitchTo {
            profile_id: c_id.clone(),
            label: "C@example.invalid".into(),
            binding: json!({"id":c_id,"userId":"fixture-user-C","accountId":"fixture-workspace-C"}),
            exhausted_id: b_id,
            source_reset_ms: None,
        };
        let dispatched_c = step_with(&store, &wait, &sid_b, &pause_b, false, &driver).unwrap();
        assert_eq!(dispatched_c.attempts, 2, "attempt count must carry across A -> B -> C");
        let sid_c = dispatched_c.target_session_id.clone().unwrap();
        on_target_turn_started(&store, &sid_c);

        let root_a = store
            .read(|d| {
                d.sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == sid_a)
                    .and_then(read_recovery)
            })
            .unwrap();
        assert_eq!(root_a.active_session_id, sid_c, "old page A must jump directly to C");
        assert_eq!(root_a.attempts, 2);
    }

    #[test]
    fn task_recovery_cross_client_capabilities_match_plan_a4() {
        let caps = cross_client_capabilities();
        assert_eq!(caps["chatgpt"]["autoAccountResume"], true);
        assert_eq!(caps["grok"]["autoAccountResume"], true);
        assert_eq!(caps["kiro"]["autoAccountResume"], true);
        assert_eq!(caps["antigravity"]["autoAccountResume"], true);
        assert_eq!(caps["claude"]["autoAccountResume"], false);
        assert_eq!(caps["cursor"]["autoAccountResume"], false);
        assert_eq!(caps["grok-bot"]["autoAccountResume"], false);
    }

    #[test]
    fn manual_handoff_to_current_works_without_auto_policy_and_preserves_context() {
        let (_dir, store, wait, sid, pause_id, b_id, _c_id) = setup_paused_session();
        // Disable auto-recovery policy and clear enrolled recovery state to simulate
        // an ordinary quota-paused session where taskResume is OFF.
        let _ = client_accounts::handle(
            &store,
            json!({"client":"codex","action":"taskResumePolicy","enabled":false,"allowedAccountIds":[],"allowedWorkspaces":[]}),
            true,
        );
        store
            .mutate_sessions(|data| {
                let s = data.sessions.iter_mut().find(|s| s.id == sid).unwrap();
                s.extra.remove(FIELD);
                // Replace messages to simulate user sending "继续" after a real task.
                let error = s.extra["chatgptNativeReceipt"]["error"].clone();
                let thread = s.extra["chatgptThreadId"].as_str().unwrap().to_owned();
                s.messages = vec![
                    serde_json::from_value(json!({"role":"user","id":"u0","ts":1,"body":"排查构建并修复问题"})).unwrap(),
                    serde_json::from_value(json!({"role":"user","id":"u1","ts":2,"body":"提交代码并重启客户端验证"})).unwrap(),
                    serde_json::from_value(json!({"role":"user","id":"u2","ts":3,"body":"继续","chatgptNativeTurnId":"turn-1","chatgptNativeThreadId":thread})).unwrap(),
                    serde_json::from_value(json!({"role":"assistant","id":"w1","ts":4,"body":quota_resume::failure_notice(Some(&error))})).unwrap(),
                ];
                s.extra.get_mut("chatgptNativeReceipt").unwrap()["clientUserMessageId"] = json!("u2");
                s.extra.get_mut(PAUSE_FIELD).unwrap()["userMessageId"] = json!("u2");
            })
            .unwrap();

        let driver = MockRecoveryDriver::new(CandidateQueryOutcome::NoAuthorizedBackup);
        // Same account must be rejected cleanly.
        let a_binding = store.read(|d| {
            d.sessions.sessions.iter().find(|s| s.id == sid).unwrap().extra[ACCOUNT_BINDING].clone()
        });
        *driver.active_profile.borrow_mut() = Some((
            a_binding["id"].as_str().unwrap().to_owned(),
            "A@example.invalid".into(),
            a_binding.clone(),
        ));
        let same_err = control_with(
            &store,
            &wait,
            None,
            &json!({"action":"handoffToCurrent","sessionId":sid,"pauseId":pause_id}),
            &driver,
        )
        .unwrap_err();
        assert!(same_err.contains("相同"));
        assert_eq!(driver.drafts.get(), 0);

        // Switch current active profile to B and verify provable send rejection cleans up draft & state.
        *driver.active_profile.borrow_mut() = Some((
            b_id.clone(),
            "B@example.invalid".into(),
            json!({"id":b_id,"userId":"fixture-user-B","accountId":"fixture-workspace-B"}),
        ));
        *driver.send_result.borrow_mut() = Err("目标账号授权失效".into());
        let rej = control_with(
            &store,
            &wait,
            None,
            &json!({"action":"handoffToCurrent","sessionId":sid,"pauseId":pause_id}),
            &driver,
        )
        .unwrap_err();
        assert!(rej.contains("授权失效"));
        assert!(store.read(|d| d.sessions.sessions.iter().find(|s| s.id == sid).and_then(read_recovery)).is_none());

        // Now succeed: creates new session bound to B, carries preceding instruction, blocks duplicates.
        *driver.send_result.borrow_mut() = Ok(json!({"ok":true}));
        let res = control_with(
            &store,
            &wait,
            None,
            &json!({"action":"handoffToCurrent","sessionId":sid,"pauseId":pause_id}),
            &driver,
        )
        .unwrap();
        assert_eq!(res["ok"], true);
        let target_id = res["targetSessionId"].as_str().unwrap().to_owned();
        assert_eq!(res["recovery"]["phase"], "dispatched");
        assert_eq!(res["recovery"]["targetAccountLabel"], "B@example.invalid");
        assert!(driver.last_prompt.borrow().contains("提交代码并重启客户端验证"));
        assert!(driver.last_prompt.borrow().contains("继续"));
        assert_eq!(
            store.read(|d| d.sessions.sessions.iter().find(|s| s.id == target_id).unwrap().extra[ACCOUNT_BINDING]["id"].as_str().unwrap().to_owned()),
            b_id
        );

        // Duplicate click must be rejected.
        let dup = control_with(
            &store,
            &wait,
            None,
            &json!({"action":"handoffToCurrent","sessionId":sid,"pauseId":pause_id}),
            &driver,
        );
        assert!(dup.is_err());
    }
}
