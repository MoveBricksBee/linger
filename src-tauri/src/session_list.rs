use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    store::{Session, Store},
    workflows,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkflowStep {
    id: String,
    name: String,
    engine: String,
    selected: Option<String>,
    role: Option<String>,
    repair_target: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkflowSummary {
    id: String,
    task_title: Option<String>,
    template_name: String,
    requirement: String,
    list_engine: Option<String>,
    workspace: Option<String>,
    status: String,
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
    current_step: Option<usize>,
    #[serde(default)]
    revision: u64,
    last_review: Option<String>,
    reason: Option<String>,
    #[serde(default)]
    manual_review: bool,
    #[serde(default)]
    review_followup_closed: bool,
    repair_review_step: Option<usize>,
    writer_check: Option<bool>,
    steps: Vec<WorkflowStep>,
    bindings: BTreeMap<String, String>,
    attempts: Vec<WorkflowAttemptBinding>,
    created_sessions: Option<BTreeSet<String>>,
    legacy_stable: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowAttemptBinding {
    id: String,
    session_id: String,
    step_index: usize,
    artifact_id: Option<String>,
    status: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChatRepair<'a> {
    pub(crate) session_id: Option<&'a str>,
    pub(crate) review_session_id: Option<&'a str>,
    pub(crate) stage: &'a str,
    revision: u64,
    review_id: Option<&'a str>,
    pub(crate) writer_check: Option<bool>,
    reason: Option<&'a str>,
    can_close: bool,
    executor_unavailable: bool,
    reviewer_unavailable: bool,
}

impl WorkflowSummary {
    pub(crate) fn id(&self) -> &str { &self.id }

    pub(crate) fn title(&self) -> String {
        workflows::types::resolve_task_title(self.task_title.as_deref(), &self.requirement, &self.template_name)
    }

    fn terminal(&self) -> bool {
        matches!(self.status.as_str(), "succeeded" | "failed" | "stopped")
    }

    pub(crate) fn chat_repair(&self) -> Option<ChatRepair<'_>> {
        let reason = self.reason.as_deref();
        let exhausted = reason == Some("rework_limit_reached");
        let unassigned = reason == Some("review_has_no_repair_target");
        let review_index = self.repair_review_step.or(self.current_step)?;
        let review = self.steps.get(review_index).filter(|s| s.role.as_deref() == Some("review"))?;
        let settled = self.last_review.as_ref().is_some_and(|id| self.attempts.last().is_some_and(|attempt|
            attempt.step_index == review_index && attempt.artifact_id.as_ref() == Some(id)
                && attempt.status.as_deref() == Some("succeeded")));
        let stage = match (self.status.as_str(), reason) {
            _ if self.review_followup_closed => "closed",
            ("needs_input", Some("review_has_no_repair_target")) | ("stopped", Some("review_has_no_repair_target")) => "choose_target",
            ("needs_input", Some("rework_limit_reached")) => "awaiting_takeover",
            ("stopped", Some("rework_limit_reached")) => "ready",
            ("needs_input", _) if !self.manual_review && settled => "review_evidence",
            ("needs_input", _) => "needs_input",
            ("running", _) if self.manual_review && self.current_step == Some(review_index) => "reviewing",
            ("running", _) if self.manual_review => "repairing",
            ("stopped", Some("manual_review_passed")) => "passed",
            ("stopped", Some("manual_review_changes_requested")) => "changes_requested",
            ("stopped", Some("manual_review_blocked")) => "blocked",
            ("stopped", _) if self.manual_review => "stopped",
            (other, _) if self.manual_review => other,
            _ => return None,
        };
        let target = review.repair_target.as_ref();
        let executor = self.steps[..review_index].iter()
            .find(|step| Some(&step.id) == target && step.role.as_deref() == Some("execute"))
            .and_then(|step| self.bindings.get(&step.id)).map(String::as_str);
        Some(ChatRepair {
            session_id: executor,
            review_session_id: self.bindings.get(&review.id).map(String::as_str),
            stage,
            revision: self.revision,
            review_id: self.last_review.as_deref(),
            writer_check: self.writer_check,
            reason: reason.filter(|_| matches!(stage, "needs_input" | "needs_reconcile" | "review_evidence")),
            can_close: self.last_review.is_some() && (exhausted || unassigned || settled && stage == "review_evidence"
                || matches!(stage, "ready" | "changes_requested" | "blocked" | "stopped")) && stage != "closed",
            executor_unavailable: false,
            reviewer_unavailable: false,
        })
    }

    pub(crate) fn pending_review_sessions(&self) -> impl Iterator<Item = &str> {
        let pending = self.chat_repair().filter(|repair| self.terminal() && repair.can_close);
        let choose_target = pending.as_ref().is_some_and(|repair| repair.stage == "choose_target");
        pending.into_iter().flat_map(|repair| repair.session_id.into_iter().chain(repair.review_session_id)).chain(
            self.steps.iter().take(self.current_step.unwrap_or_default())
                .filter(move |step| choose_target && step.role.as_deref() == Some("execute"))
                .filter_map(|step| self.bindings.get(&step.id).map(String::as_str)),
        )
    }

    fn origins(&self) -> impl Iterator<Item = &String> {
        let infer_legacy = self.created_sessions.is_none() && self.legacy_stable;
        self.created_sessions.iter().flatten().chain(
            self.steps.iter()
                .filter(move |step| infer_legacy && step.selected.is_none())
                .filter_map(|step| self.bindings.get(&step.id)),
        )
    }

    fn session_ids(&self) -> impl Iterator<Item = &str> {
        self.bindings.values().map(String::as_str)
            .chain(self.attempts.iter().map(|attempt| attempt.session_id.as_str()))
            .chain(self.origins().map(String::as_str))
    }
}

pub(crate) struct WorkflowSessions<'a> {
    sessions: &'a crate::store::SessionsFile,
    live: BTreeMap<&'a str, Option<&'a Session>>,
    account: Option<&'a str>,
}

impl<'a> WorkflowSessions<'a> {
    pub(crate) fn new(sessions: &'a crate::store::SessionsFile, account: Option<&'a str>) -> Self {
        let mut live = BTreeMap::new();
        for row in &sessions.sessions {
            for alias in aliases(row) {
                live.entry(alias).and_modify(|value: &mut Option<&Session>| {
                    if value.is_some_and(|current| current.id != row.id) { *value = None; }
                }).or_insert(Some(row));
            }
        }
        live.extend(sessions.sessions.iter().map(|row| (row.id.as_str(), Some(row))));
        Self { sessions, live, account }
    }

    pub(crate) fn live(&self, id: &str) -> Option<&'a Session> {
        self.live.get(id).copied().flatten().filter(|row| visible(row, self.account))
    }

    pub(crate) fn may_read(&self, id: &str) -> bool {
        if let Some(row) = self.live.get(id) {
            return row.is_some_and(|row| visible(row, self.account));
        }
        if let Some(deleted) = self.sessions.deleted_sessions.iter().find(|entry| {
            let row = &entry.session;
            row.id == id || aliases(row).any(|alias| alias == id)
        }) {
            return visible(&deleted.session, self.account);
        }
        // A missing Bot binding without a tombstone cannot prove account ownership.
        (!id.starts_with("grokbot-") || self.sessions.recycle_generation(id) > 0)
            && self.sessions.previously_visible(id, self.account)
    }
}

impl<'a> ChatRepair<'a> {
    fn session_ids(&self) -> impl Iterator<Item = &'a str> {
        self.session_id.into_iter().chain(self.review_session_id)
    }

    fn actionable(&self) -> bool {
        !matches!(self.stage, "passed" | "closed" | "failed")
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemovalBlock {
    pub(crate) session_id: String,
    kind: &'static str,
    execution_id: String,
    title: String,
}

impl RemovalBlock {
    pub(crate) fn new(
        session_id: String,
        kind: &'static str,
        execution_id: String,
        title: String,
    ) -> Self {
        Self {
            session_id,
            kind,
            execution_id,
            title,
        }
    }

    pub(crate) fn message(&self) -> String {
        match self.kind {
            "review" => format!("工作流「{}」还有评审意见待处理。请先在 Review 中结束跟进。", self.title),
            "workflow" => format!(
                "工作流「{}」仍占用会话。请在工作流中停止并等待收束。",
                self.title
            ),
            "schedule" => format!(
                "定时或事件规则「{}」仍在启用。请在自动执行中停用该规则。",
                self.title
            ),
            "account" => "会话有其他账号下的执行或规则，请切回对应账号后处理。".into(),
            "legacy" => "会话关联的旧版自动执行仍有操作待处理，请检查原会话。".into(),
            "delivery" => "会话有正在投递的消息或回收操作，请稍后重试。".into(),
            _ => format!("自动执行「{}」仍占用会话。请先停止并等待收束。", self.title),
        }
    }
}

/// Order the boundaries the same way as workflow start, which already holds its
/// preparation lock when it consults the autonomy repository.
pub(crate) fn removal_boundary() -> Result<
    (
        std::sync::MutexGuard<'static, ()>,
        std::sync::MutexGuard<'static, ()>,
    ),
    String,
> {
    Ok((
        workflows::runtime::session_change_boundary()?,
        crate::session_autonomy_runtime::dispatch_boundary()?,
    ))
}

pub(crate) fn try_removal_boundary() -> Option<(
    std::sync::MutexGuard<'static, ()>,
    std::sync::MutexGuard<'static, ()>,
)> {
    Some((
        workflows::runtime::try_session_change_boundary()?,
        crate::session_autonomy_runtime::try_dispatch_boundary()?,
    ))
}
fn removal_aliases(store: &Store, ids: &[String]) -> BTreeMap<String, String> {
    let canonical: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
    store.read(|data| {
        let live: BTreeSet<_> = data.sessions.sessions.iter().map(|row| row.id.as_str()).collect();
        data.sessions
            .sessions
            .iter()
            .filter(|row| canonical.contains(row.id.as_str()))
            .flat_map(|row| aliases(row).filter(|alias| !live.contains(alias))
                .map(|alias| (alias.to_owned(), row.id.clone())))
            .collect::<BTreeMap<_, _>>()
    })
}

pub(crate) fn reserve_removal<'a>(store: &'a Store, ids: &[String]) -> Result<crate::store::SessionActivity<'a>, String> {
    let all: BTreeSet<_> = ids.iter().cloned().chain(removal_aliases(store, ids).into_keys()).collect();
    store.reserve_recycling(all.into_iter().collect())
}

pub(crate) fn removal_blockers(store: &Store, ids: &[String], local_recycle: bool) -> Result<Vec<RemovalBlock>, String> {
    if ids.is_empty() { return Ok(vec![]); }
    let aliases = removal_aliases(store, ids);
    let mut all: BTreeSet<_> = ids.iter().map(String::as_str).collect();
    all.extend(aliases.keys().map(String::as_str));
    let mut blocks = workflows::runtime::removal_blockers(store, &all)?;
    blocks.extend(crate::session_autonomy_runtime::removal_blockers(
        store, &all, local_recycle,
    )?);
    for block in &mut blocks {
        if let Some(id) = aliases.get(&block.session_id) {
            block.session_id = id.clone();
        }
    }
    Ok(blocks)
}

pub(crate) fn guard_removal(store: &Store, ids: &[String]) -> Result<(), String> {
    match removal_blockers(store, ids, false)?.first() {
        Some(block) => Err(block.message()),
        None => Ok(()),
    }
}

pub(crate) fn aliases(session: &Session) -> impl Iterator<Item = &str> {
    ["sessionListAliases", "chatgptSessionAliases"].into_iter()
        .filter_map(|key| session.extra.get(key))
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| !id.is_empty() && *id != session.id.as_str())
}

pub(crate) fn record_alias(session: &mut Session, old: &str) {
    if old.is_empty() { return; }
    if aliases(session).any(|id| id == old) {
        return;
    }
    let mut history = session
        .extra
        .remove("sessionListAliases")
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    history.push(json!(old));
    session
        .extra
        .insert("sessionListAliases".into(), Value::Array(history));
}

pub(crate) fn merge_metadata(target: &mut Session, source: &Session) {
    for id in std::iter::once(source.id.as_str()).chain(aliases(source)) {
        if id != target.id { record_alias(target, id); }
    }
    if source.extra.get("sessionFixedReplyUsed") == Some(&Value::Bool(true)) {
        target.extra.insert("sessionFixedReplyUsed".into(), Value::Bool(true));
    }
}

pub(crate) fn visible(session: &Session, account: Option<&str>) -> bool {
    crate::platforms::grok_bot::session_listed_for_account(session, account)
}

pub(crate) fn guard_visible(store: &Store, id: &str) -> Result<(), String> {
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    if !store.read(|data| data.sessions.sessions.iter().find(|row| row.id == id).map_or_else(
        || data.sessions.previously_visible(id, account.as_deref()),
        |row| visible(row, account.as_deref()),
    ))
    {
        return Err("会话不存在或当前账号不可用".into());
    }
    Ok(())
}

fn session_by_id_or_alias<'a>(rows: &'a [Session], id: &str) -> Option<&'a Session> {
    if let Some(exact) = rows.iter().find(|row| row.id == id) { return Some(exact); }
    let mut matches = rows.iter().filter(|row| aliases(row).any(|alias| alias == id));
    matches.next().filter(|_| matches.next().is_none())
}

pub(crate) fn unclaimed_aliases<'a>(rows: &'a [Session], session: &'a Session) -> impl Iterator<Item = &'a str> {
    aliases(session).filter(move |id| !rows.iter().any(|row| row.id == *id))
}

pub(crate) fn workflow_session_identity(store: &Store, id: &str) -> Vec<String> {
    store.read(|data| {
        let rows = &data.sessions.sessions;
        let Some(session) = session_by_id_or_alias(rows, id) else { return Vec::new(); };
        std::iter::once(session.id.as_str()).chain(unclaimed_aliases(rows, session))
            .filter(|candidate| *candidate != id)
            .map(str::to_owned)
            .collect()
    })
}

pub(crate) fn resolve_workflow_session(store: &Store, id: &str, account: Option<&str>) -> Result<String, String> {
    store.read(|data| {
        if let Some(session) = session_by_id_or_alias(&data.sessions.sessions, id)
            .filter(|row| visible(row, account) && !crate::platforms::chatgpt_lifecycle::closed(row)) {
            return Ok(session.id.clone());
        }
        if data.sessions.deleted_sessions.iter().any(|row| visible(&row.session, account)
            && !crate::platforms::chatgpt_lifecycle::deleted(&row.session)
            && (row.session.id == id || aliases(&row.session).any(|alias| alias == id))) {
            return Err("workflow_session_in_trash".into());
        }
        Err("selected_session_missing".into())
    })
}

pub(crate) fn scope_wait_snapshot(frame: &mut Value, hidden: &BTreeSet<String>) {
    if hidden.is_empty() { return; }
    let removed = frame["sessionFronts"].as_object().into_iter().flat_map(|rows| rows.iter())
        .filter(|(id, _)| hidden.contains(*id))
        .map(|(_, row)| row["pendingCount"].as_u64().unwrap_or(0)).sum::<u64>();
    if let Some(length) = frame["queueLength"].as_u64() {
        frame["queueLength"] = json!(length.saturating_sub(removed));
    }
    for key in ["sessionFronts", "sessionQueueCounts", "sessionRuntimeStatuses", "cursorComposerStatuses"] {
        if let Some(rows) = frame[key].as_object_mut() { rows.retain(|id, _| !hidden.contains(id)); }
    }
    if let Some(ids) = frame["decisionUpgradeSessionIds"].as_array_mut() {
        ids.retain(|id| id.as_str().is_none_or(|value| !hidden.contains(value)));
    }
}

pub(crate) fn trash(store: &Store) -> Value {
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    store.read(|data| {
        json!(data
            .sessions
            .deleted_sessions
            .iter()
            .filter(|row| visible(&row.session, account.as_deref()))
            .filter(|row| !crate::platforms::chatgpt_lifecycle::deleted(&row.session))
            .map(
                |row| json!({"id": row.session.id, "title": row.session.display_title(),
                          "deletedAt": row.deleted_at})
            )
            .collect::<Vec<_>>())
    })
}

pub(crate) fn restore_exact(store: &Store, id: &str) -> Result<bool, String> {
    let _boundary = removal_boundary()?;
    store.guard_recycling(id)?;
    if store.read(|data| data.sessions.deleted_sessions.iter().any(|row|
        row.session.id == id && crate::platforms::chatgpt_lifecycle::deleted(&row.session))) {
        return Ok(false);
    }
    store.op_restore_session_exact(id)
}

/// One lookup for a whole run. Resolve aliases and give live rows precedence
/// when a native client already recreated a session under the same ID.
pub(crate) fn links(store: &Store, ids: &BTreeSet<&str>) -> Value {
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    store.read(|data| {
        let mut links = BTreeMap::new();
        for (rows, status) in [
            (
                data.sessions
                    .deleted_sessions
                    .iter()
                    .map(|row| &row.session)
                    .collect::<Vec<_>>(),
                "trash",
            ),
            (data.sessions.sessions.iter().collect(), "active"),
        ] {
            let rows = rows.into_iter().filter(|row| {
                visible(row, account.as_deref()) && !crate::platforms::chatgpt_lifecycle::deleted(row)
            });
            // A real ID wins over an alias in the same list. Live rows win over trash.
            for exact in [false, true] {
                for session in rows.clone().rev() {
                    for id in std::iter::once(session.id.as_str()).chain(aliases(session))
                        .filter(|id| (*id == session.id.as_str()) == exact && ids.contains(*id))
                    {
                        links.insert(id.to_owned(), json!({"id":session.id,"title":session.display_title(),"status":status}));
                    }
                }
            }
        }
        json!(links)
    })
}

pub(crate) fn desktop_auto_reply_enabled(settings: &crate::store::Settings, id: &str, now: i64) -> bool {
    settings.auto_reply_sessions.get(id).is_some_and(|row| {
        row["enabled"] == true
            && row["untilMs"]
                .as_i64()
                .is_none_or(|until| until <= 0 || until > now)
    })
}

pub(crate) fn auto_reply(settings: &crate::store::Settings, id: &str, now: i64) -> (bool, bool) {
    let fixed = settings.auto_reply_sessions.get(id);
    let busy = settings.busy_auto.sessions.get(id);
    let active_fixed = desktop_auto_reply_enabled(settings, id, now);
    let active_busy =
        busy.is_some_and(|row| row.enabled && (row.until_ms <= 0 || row.until_ms > now));
    let used = fixed.is_some_and(|row| row["usedCount"].as_u64().unwrap_or(0) > 0)
        || settings
            .busy_auto
            .sent
            .get(id)
            .is_some_and(|row| row["used"].as_u64().unwrap_or(0) > 0);
    (active_fixed || active_busy, used)
}

/// Shared list projection. Read workflow metadata before taking the Store lock.
pub(crate) fn attach(store: &Store, frame: &mut Value, account: Option<&str>) {
    let workflow = workflows::runtime::sidebar_runs(store);
    let runs = workflow.as_deref().map(Vec::as_slice).unwrap_or_default();
    attach_from(store, frame, runs, account);
}

fn attach_from(store: &Store, frame: &mut Value, runs: &[WorkflowSummary], account: Option<&str>) {
    let now = crate::store::now_ms();
    let (metadata, visible_runs) = store.read(|data| {
        let rows = &data.sessions.sessions;
        let live: Vec<_> = rows.iter().filter(|row| visible(row, account)).collect();
        let sessions = WorkflowSessions::new(&data.sessions, account);
        let available = |id| sessions.live(id).filter(|row| !crate::platforms::chatgpt_lifecycle::closed(row))
            .map(|row| row.id.as_str());
        let mut participation = BTreeSet::new();
        let mut explicitly_reused = BTreeSet::new();
        let mut origins = BTreeMap::new();
        let mut repair_stages = BTreeMap::new();
        let mut visible_runs = Vec::new();
        for run in runs {
            let dedicated: Vec<_> = run.origins().filter_map(|id| sessions.live(id)).collect();
            for row in &dedicated {
                origins.entry(row.id.as_str()).or_insert(run.id.as_str());
            }
            if !run.session_ids().all(|id| sessions.may_read(id)) { continue; }
            let participants: BTreeSet<_> = run.session_ids().filter_map(|id| sessions.live(id))
                .map(|row| row.id.as_str()).collect();
            participation.extend(participants.iter().copied());
            let steps: Vec<_> = run.steps.iter().filter_map(|step| {
                let id = run.bindings.get(&step.id)?;
                let session = sessions.live(id)?;
                if step.selected.as_deref() == Some(id.as_str()) {
                    explicitly_reused.insert(session.id.as_str());
                }
                Some(json!({"id":step.id,"name":step.name,"engine":step.engine,"sessionId":session.id,"title":session.display_title()}))
            }).collect();
            let dispatches: Vec<_> = run.attempts.iter().filter_map(|attempt| {
                let session = sessions.live(&attempt.session_id)?;
                let step = run.steps.get(attempt.step_index)?;
                Some(json!({"id":attempt.id,"sessionId":session.id,"stepName":step.name}))
            }).collect();
            let current_step = run.current_step
                .filter(|_| run.status != "succeeded")
                .and_then(|index| run.steps.get(index).map(|step| json!({"index":index,"name":step.name})));
            let list_engine = run.list_engine.as_deref().or_else(|| run.steps.first().map(|step| step.engine.as_str()));
            let reply_id = run.attempts.iter().rev().find_map(|attempt| attempt.artifact_id.as_deref());
            let live_reply_version = run.attempts.last().filter(|attempt| attempt.artifact_id.is_none())
                .and_then(|attempt| {
                    let session = sessions.live(&attempt.session_id)?;
                    session.workflow_live_reply_version(&attempt.id)
                });
            let mut entry = json!({
                "id":run.id,"title":run.title(),"templateName":run.template_name,"requirement":run.requirement,
                "status":run.status,"createdAt":run.created_at,"currentStep":current_step,
                "stepCount":run.steps.len(),"steps":steps,"sessionIds":participants,"dispatches":dispatches,
                "stepNames":run.steps.iter().map(|step| &step.name).collect::<Vec<_>>(),
                "listEngine":list_engine,"workspace":run.workspace,"revision":run.revision,"updatedAt":run.updated_at,
                "pinned":dedicated.iter().any(|row| row.pinned),
                "dedicatedSessionIds":dedicated.iter().map(|row| &row.id).collect::<Vec<_>>(),
                "replyId":reply_id,"liveReplyVersion":live_reply_version,
            });
            if let Some(mut repair) = run.chat_repair() {
                let executor = repair.session_id.and_then(available);
                let reviewer = repair.review_session_id.and_then(available);
                let expects_executor = repair.session_id.is_some();
                repair.session_id = executor.filter(|id| Some(*id) != reviewer);
                repair.executor_unavailable = expects_executor && repair.session_id.is_none();
                repair.reviewer_unavailable = reviewer.is_none();
                repair.review_session_id = reviewer;
                if repair.session_ids().next().is_some() {
                    if repair.actionable() {
                        let priority = (!run.terminal(), run.updated_at);
                        for id in repair.session_ids() {
                            let entry = repair_stages.entry(id).or_insert((priority, repair.stage));
                            if priority >= entry.0 { *entry = (priority, repair.stage); }
                        }
                    }
                    entry["repairChat"] = json!(repair);
                }
            }
            visible_runs.push(entry);
        }
        let metadata = live.into_iter().map(|row| {
            let id = row.id.as_str();
            let origin = origins.get(id).copied();
            let workflow = participation.contains(id);
            let (fixed_active, fixed_used) = auto_reply(&data.settings, id, now);
            let visible = row.extra.get("sessionAutonomyVisible") == Some(&Value::Bool(true));
            let known_goal = visible && row.extra.get("sessionAutonomyRevision").is_some();
            let activity = row.extra.get("sessionAutonomyListPhase").and_then(Value::as_str).filter(|_| visible);
            let label = match activity {
                Some("awaiting_acceptance") => Some("等你验收"),
                Some("waiting_quota") => Some("等待额度"),
                Some("waiting_resource") => Some("等待资源"),
                Some("reconciling") | Some("needs_input") => Some("需要处理"),
                Some("paused") => Some("自动执行已暂停"),
                Some("budget_exhausted") => Some("执行预算用尽"),
                Some("quiescing") => Some("正在收束"),
                Some("verifying") => Some("检查结果中"),
                Some(_) => Some("自动执行中"),
                None if fixed_active => Some("自动回复已启用"),
                None => None,
            };
            let unknown_origin = origin.is_none() && !explicitly_reused.contains(id) && row.messages.first().is_some_and(|msg|
                msg.extra.contains_key("workflowDispatchId") || msg.extra.contains_key("workflowResultDispatchId"));
            let preparing = origin.is_none() && row.messages.is_empty()
                && row.extra.get("workflowStepSeed") == Some(&Value::Bool(true));
            (id.to_owned(), json!({"ordinary":origin.is_none() && !unknown_origin && !preparing, "workflow":workflow,
                "workflowStepSeed":preparing,
                "workflowOrigin":origin, "repairStage":repair_stages.get(id).map(|(_, stage)| stage), "automation":known_goal || fixed_active || fixed_used
                    || row.extra.get("sessionFixedReplyUsed") == Some(&Value::Bool(true)), "automationLabel":label}))
        }).collect::<BTreeMap<_, _>>();
        (metadata, visible_runs)
    });
    fn attach_row(row: &mut Value, metadata: &BTreeMap<String, Value>) {
        if let Some(meta) = row["id"].as_str().and_then(|id| metadata.get(id)) {
            row["sessionList"] = meta.clone();
        }
    }
    if let Some(rows) = frame["sessions"].as_array_mut() {
        for row in rows {
            attach_row(row, &metadata);
        }
    }
    if let Some(row) = frame.get_mut("activeSession").filter(|row| row.is_object()) {
        attach_row(row, &metadata);
    }
    frame["sessionWorkflowRuns"] = Value::Array(visible_runs);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_chat_list_uses_the_bound_pair_until_the_verdict_is_settled() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-review-list"));
        let store = Store::load(dir.clone());
        for id in ["writer", "reviewer", "old-reviewer"] {
            store.op_upsert_empty_session(id).unwrap();
        }
        store.op_rekey_session("reviewer", "current-reviewer").unwrap();
        let mut run: WorkflowSummary = serde_json::from_value(json!({
            "id":"run","templateName":"Review","requirement":"check","status":"stopped","createdAt":1,
            "currentStep":1,"lastReview":"review-2","manualReview":true,"reason":"manual_review_changes_requested",
            "steps":[{"id":"code","name":"Code","engine":"chatgpt","role":"execute"},
                     {"id":"review","name":"Review","engine":"chatgpt","role":"review","repairTarget":"code"}],
            "bindings":{"code":"writer","review":"reviewer"},"legacyStable":false,
            "attempts":[{"id":"old","stepIndex":1,"sessionId":"old-reviewer"}]
        })).unwrap();
        let frame = |run: &WorkflowSummary| {
            let mut frame = json!({"sessions":[{"id":"writer"},{"id":"current-reviewer"},{"id":"old-reviewer"}]});
            attach_from(&store, &mut frame, std::slice::from_ref(run), None);
            frame
        };
        let pending = frame(&run);
        let chat = &pending["sessionWorkflowRuns"][0]["repairChat"];
        assert_eq!(chat["sessionId"], "writer");
        assert_eq!(chat["reviewSessionId"], "current-reviewer");
        assert_eq!(pending["sessions"][0]["sessionList"]["repairStage"], "changes_requested");
        assert_eq!(pending["sessions"][1]["sessionList"]["repairStage"], "changes_requested");
        assert!(pending["sessions"][2]["sessionList"]["repairStage"].is_null());
        store.op_delete_sessions(&["writer".into()]).unwrap();
        let missing = frame(&run);
        let chat = &missing["sessionWorkflowRuns"][0]["repairChat"];
        assert_eq!(chat["executorUnavailable"], true);
        assert_eq!(chat["reviewSessionId"], "current-reviewer");
        assert_eq!(missing["sessions"][1]["sessionList"]["repairStage"], "changes_requested");
        run.review_followup_closed = true;
        let done = frame(&run);
        assert_eq!(done["sessionWorkflowRuns"][0]["repairChat"]["stage"], "closed");
        assert!(done["sessions"].as_array().unwrap().iter().all(|row| row["sessionList"]["repairStage"].is_null()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn session_links_skip_native_tombstones_but_keep_recoverable_trash() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().to_path_buf());
        for id in ["remote-live", "remote-trash", "local-trash"] {
            store.op_upsert_empty_session(id).unwrap();
        }
        store.op_delete_sessions(&["remote-trash".into(), "local-trash".into()]).unwrap();
        store.mutate_sessions(|data| {
            let live = data.sessions.iter_mut().find(|row| row.id == "remote-live").unwrap();
            live.extra.insert(crate::platforms::chatgpt_lifecycle::FIELD.into(), json!({"state":"deleted"}));
            let trash = &mut data.deleted_sessions.iter_mut()
                .find(|row| row.session.id == "remote-trash").unwrap().session;
            trash.extra.insert(crate::platforms::chatgpt_lifecycle::FIELD.into(), json!({"state":"deleted"}));
        }).unwrap();
        let ids = BTreeSet::from(["remote-live", "remote-trash", "local-trash"]);
        let projection = links(&store, &ids);
        assert!(!restore_exact(&store, "remote-trash").unwrap());
        assert_eq!(projection, json!({
            "local-trash": { "id":"local-trash", "title":projection["local-trash"]["title"], "status":"trash" }
        }));
        assert!(restore_exact(&store, "local-trash").unwrap());
        assert_eq!(links(&store, &ids)["local-trash"]["status"], "active");
    }

    #[test]
    fn mixed_session_list_keeps_reused_chats_and_history_through_trash() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-mixed-list"));
        let store = Store::load(dir.clone());
        for id in ["ordinary", "dedicated", "legacy"] {
            store
                .op_append_message(id, "user".into(), id.into(), true)
                .unwrap();
        }
        store
            .mutate_sessions(|data| {
                data.sessions
                    .iter_mut()
                    .find(|row| row.id == "legacy")
                    .unwrap()
                    .messages[0]
                    .extra
                    .insert("workflowDispatchId".into(), json!("unresolved-old-attempt"));
            })
            .unwrap();
        store
            .mutate_settings(|settings| {
                settings
                    .auto_reply_sessions
                    .insert("ordinary".into(), json!({"enabled":true,"usedCount":1}));
            })
            .unwrap();
        let bindings = BTreeMap::from([
            ("plan".into(), "dedicated".into()),
            ("review".into(), "ordinary".into()),
        ]);
        let steps = vec![
            WorkflowStep {
                id: "plan".into(),
                name: "Plan".into(),
                role: Some("plan".into()), repair_target: None,
                engine: "cursor".into(),
                selected: None,
            },
            WorkflowStep {
                id: "review".into(),
                name: "Review".into(),
                role: Some("review".into()), repair_target: None,
                engine: "cursor".into(),
                selected: Some("ordinary".into()),
            },
        ];
        let runs = [WorkflowSummary {
            id: "run".into(),
            task_title: None,
            template_name: "Plan to review".into(),
            requirement: "Review the mobile list".into(),
            list_engine: None,
            workspace: None,
            status: "succeeded".into(),
            created_at: 5,
            updated_at: 5,
            current_step: Some(2),
            revision: 1, last_review: None, reason: None, manual_review: false,
            repair_review_step: None, review_followup_closed: false, writer_check: None,
            bindings,
            steps,
            attempts: vec![WorkflowAttemptBinding {
                id: "dispatch-reused".into(),
                session_id: "ordinary".into(),
                step_index: 1,
                artifact_id: None,
                status: None,
            }],
            created_sessions: Some(BTreeSet::from(["dedicated".into()])),
            legacy_stable: false,
        }];
        let frame = |ids: &[&str]| {
            let rows = ids.iter().map(|id| json!({"id":id})).collect::<Vec<_>>();
            let mut frame = json!({"sessions":rows});
            attach_from(&store, &mut frame, &runs, None);
            frame
        };
        let state = frame(&["ordinary", "dedicated", "legacy"]);
        assert_eq!(state["sessions"][0]["sessionList"]["ordinary"], true);
        assert_eq!(state["sessions"][0]["sessionList"]["workflow"], true);
        assert_eq!(state["sessions"][0]["sessionList"]["automation"], true);
        assert_eq!(state["sessions"][1]["sessionList"]["workflowOrigin"], "run");
        assert_eq!(state["sessions"][2]["sessionList"]["ordinary"], false);
        assert_eq!(state["sessionWorkflowRuns"][0]["title"], "Review the mobile list");
        assert_eq!(state["sessionWorkflowRuns"][0]["listEngine"], "cursor");
        assert_eq!(state["sessionWorkflowRuns"][0]["stepNames"], json!(["Plan", "Review"]));
        assert_eq!(state["sessionWorkflowRuns"][0]["dedicatedSessionIds"], json!(["dedicated"]));
        assert_eq!(state["sessionWorkflowRuns"][0]["templateName"], "Plan to review");
        assert_eq!(state["sessionWorkflowRuns"][0]["dispatches"][0],
            json!({"id":"dispatch-reused","sessionId":"ordinary","stepName":"Review"}));
        assert_eq!(
            state["sessionWorkflowRuns"][0]["steps"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        store.op_rekey_session("dedicated", "rekeyed").unwrap();
        store.op_upsert_empty_session("merged").unwrap();
        assert!(store.op_merge_session("rekeyed", "merged").unwrap());
        assert_eq!(
            links(&store, &BTreeSet::from(["dedicated"]))["dedicated"]["id"],
            "merged"
        );
        store
            .op_delete_sessions(&["merged".into(), "ordinary".into()])
            .unwrap();
        assert_eq!(
            links(&store, &BTreeSet::from(["dedicated"]))["dedicated"]["status"],
            "trash"
        );
        let without_chats = frame(&[]);
        assert_eq!(without_chats["sessionWorkflowRuns"][0]["id"], "run");
        assert_eq!(without_chats["sessionWorkflowRuns"][0]["sessionIds"], json!([]));
        assert!(!restore_exact(&store, "dedicated").unwrap());
        assert!(restore_exact(&store, "merged").unwrap());
        assert!(restore_exact(&store, "ordinary").unwrap());
        let restored = frame(&["ordinary", "merged"]);
        assert_eq!(
            restored["sessions"][1]["sessionList"]["workflowOrigin"],
            "run"
        );
        assert_eq!(restored["sessions"][0]["sessionList"]["automation"], true);
        assert!(restored["sessions"][0]["sessionList"]["automationLabel"].is_null());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
