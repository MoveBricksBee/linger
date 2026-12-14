//! Production scheduling and native completion ingress. Transport callbacks only
//! enqueue durable evidence; snapshots and tests run on per-run worker threads.
use super::{adapter::*, engine, repository::{Repository, StartReceipt}, review_evidence, types::*, workspace::Workspace, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager};

static APP: OnceLock<AppHandle> = OnceLock::new();
#[derive(Clone)]
pub(crate) struct WorkflowDispatch {
    pub id: String,
    question: String,
    requirement: String,
}

impl WorkflowDispatch {
    pub(crate) fn stamp(&self, fields: &mut serde_json::Map<String, Value>) {
        fields.insert("workflowDispatchId".into(), Value::String(self.id.clone()));
        fields.insert("workflowQuestion".into(), Value::String(self.question.clone()));
        fields.insert("workflowRequirement".into(), Value::String(self.requirement.clone()));
    }
}

thread_local! {static OUTGOING:RefCell<Option<WorkflowDispatch>>=const {RefCell::new(None)};}
pub struct Outgoing(Option<WorkflowDispatch>);
impl Outgoing {
    pub(crate) fn enter(dispatch: WorkflowDispatch) -> Self {
        Self(OUTGOING.with(|s| s.replace(Some(dispatch))))
    }
}
impl Drop for Outgoing {
    fn drop(&mut self) {
        OUTGOING.with(|s| {
            s.replace(self.0.take());
        });
    }
}
pub fn outgoing_stamp() -> Option<String> {
    OUTGOING.with(|s| s.borrow().as_ref().map(|dispatch| dispatch.id.clone()))
}
pub(crate) fn outgoing_dispatch() -> Option<WorkflowDispatch> {
    OUTGOING.with(|s| s.borrow().clone())
}

thread_local! { static CREATING_STEP_SESSION: Cell<bool> = const { Cell::new(false) }; }

struct CreatingStepSession(bool);

impl CreatingStepSession {
    fn enter() -> Self {
        Self(CREATING_STEP_SESSION.replace(true))
    }
}

impl Drop for CreatingStepSession {
    fn drop(&mut self) {
        CREATING_STEP_SESSION.set(self.0);
    }
}

pub(crate) fn creating_step_session() -> bool {
    CREATING_STEP_SESSION.get()
}

#[cfg(test)]
#[test]
fn workflow_step_creation_keeps_the_current_chat_selected() {
    let root = std::env::temp_dir().join(crate::store::gen_id("workflow-step-selection"));
    let store = crate::store::Store::load(root.clone());
    store.op_upsert_empty_session("current").unwrap();
    {
        let _step = CreatingStepSession::enter();
        store.op_upsert_empty_session("step").unwrap();
    }
    store.read(|data| {
        assert_eq!(data.sessions.active_session_id.as_deref(), Some("current"));
        let step = data.sessions.sessions.iter().find(|session| session.id == "step").unwrap();
        assert_eq!(step.extra["workflowStepSeed"], true);
    });
    store.op_upsert_empty_session("ordinary").unwrap();
    assert_eq!(store.read(|data| data.sessions.active_session_id.clone()).as_deref(), Some("ordinary"));
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

pub(crate) fn original_send_start(
    store: &crate::store::Store,
    session: &str,
    dispatch: &str,
) -> Option<i64> {
    let app = APP.get()?;
    if app.try_state::<crate::store::Store>()?.dir() != store.dir() {
        return None;
    }
    let attempt = app.try_state::<Repository>()?.attempt(dispatch).ok()??;
    (attempt.session_id == session).then_some(attempt.started_at).flatten()
}

#[cfg(test)]
#[test]
fn workflow_question_survives_reload_without_rewriting_the_delivery() {
    let root = std::env::temp_dir().join(crate::store::gen_id("linger-workflow-question-"));
    let store = crate::store::Store::load(root.clone());
    let session = "workflow-question-test";
    let raw = "Formatting correction ONLY. Previous output as JSON: ...";
    let question = "仅修正上一步结果的格式";
    let requirement = "修复登录页并运行验证";
    {
        let _dispatch = Outgoing::enter(WorkflowDispatch {
            id: "dispatch-retry".into(), question: question.into(), requirement: requirement.into(),
        });
        store.op_append_message(session, "user".into(), raw.into(), true).unwrap();
    }
    store.op_append_message(session, "user".into(), raw.into(), true).unwrap();
    drop(store);
    crate::store::Store::load(root.clone()).read(|data| {
        let rows = &data.sessions.sessions.iter().find(|s| s.id == session).unwrap().messages;
        assert_eq!(rows[0].body, raw);
        assert_eq!(rows[0].extra["workflowDispatchId"], "dispatch-retry");
        assert_eq!(rows[0].extra["workflowQuestion"], question);
        assert_eq!(rows[0].extra["workflowRequirement"], requirement);
        assert!(rows[1].extra.get("workflowQuestion").is_none());
        assert!(rows[1].extra.get("workflowRequirement").is_none());
        assert!(rows[1].extra.get("workflowDispatchId").is_none());
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[derive(Default)]
pub struct Runtime {
    workers: Mutex<HashSet<String>>,
    stop_requested: super::stop_retry::StopRequests,
    reviews: Mutex<HashMap<String, Arc<crate::platforms::acp_cli::AcpCli>>>,
    grok_reviews: Mutex<HashMap<String, Arc<crate::platforms::grok::GrokRuntime>>>,
    emitted: Mutex<HashMap<String, u64>>,
}
pub fn attach(app: &AppHandle) {
    let _ = APP.set(app.clone());
    app.manage(Arc::new(Runtime::default()));
    app.manage(Arc::new(super::antigravity::Observers::default()));
}

/// The native reader supplies the identity from its correlated tool call.
/// Its only user inputs are byte offsets into this dispatch's frozen evidence.
pub(crate) fn read_review_evidence(session: &str, dispatch: &str, offset: usize, length: usize) -> Result<Value> {
    let app = APP.get().ok_or("workflow_runtime_unavailable")?;
    let repo = app.state::<Repository>();
    for _ in 0..3 {
        match read_evidence_page(&repo, session, dispatch, offset, length) {
            Err(error) if error == "workflow_revision_conflict" => continue,
            result => return result,
        }
    }
    Err("workflow_revision_conflict".into())
}

pub(super) fn read_evidence_page(repo: &Repository, session: &str, dispatch: &str, offset: usize, length: usize) -> Result<Value> {
    let owner = repo.lease_owner(session)?.ok_or("workflow_lease_lost")?;
    let run = repo.run(&owner)?;
    let attempt = run.active_attempt().filter(|a|
        a.dispatch_id == dispatch && a.session_id == session && a.step_index == run.current_step &&
        matches!(a.status, AttemptStatus::Running | AttemptStatus::Dispatching) &&
        matches!(run.status, RunStatus::Running | RunStatus::Paused) &&
        run.definition.steps.get(a.step_index).is_some_and(|s| s.role == Role::Review && s.target.engine == "chatgpt")
    ).ok_or("inactive_review_evidence")?;
    let evidence = attempt.review_evidence.as_ref().ok_or("inactive_review_evidence")?;
    if evidence.mode == ReviewEvidenceMode::SnapshotFiles {
        return Err("inactive_review_evidence".into());
    }
    let payload = super::context::evidence_text(&run, evidence.kind)?;
    if payload.len() != evidence.bytes || super::context::hash(&payload) != evidence.sha256 {
        return Err("review_evidence_hash_mismatch".into());
    }
    let length = if attempt.auto_review_resume { length.min(8_000) } else { length };
    if evidence.mode == ReviewEvidenceMode::Checkpointed {
        return repo.update_review_checkpoint(&run, evidence, |checkpoint| {
            checkpoint.read(dispatch, &payload, evidence, offset, length)
        });
    }
    let page = review_evidence::page(&payload, evidence, offset, length, None)?;
    let end = page["nextOffset"].as_u64().ok_or("review_evidence_next_offset_missing")? as usize;
    repo.record_evidence_page(&evidence.read_id, offset, end)?;
    Ok(page)
}
pub fn spawn(app: &AppHandle) {
    let handle = app.clone();
    let _ = std::thread::Builder::new()
        .name("linger-workflows".into())
        .spawn(move || {
            let mut writer_retries = HashMap::new();
            loop {
                if let Err(error) = tick(&handle, &mut writer_retries) {
                    eprintln!("[workflow] tick: {error}");
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
}
pub fn native_latest(session: &str, dispatch: Option<&str>, kind: EvidenceKind) {
    let Some(app) = APP.get() else {
        return;
    };
    let store = app.state::<crate::store::Store>();
    let body = store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|s| s.id == session)
            .and_then(|s| current_turn_body(&s.messages))
            .map(str::to_owned)
            .unwrap_or_default()
    });
    if kind.completion_candidate() {
        crate::session_handoff::on_native_turn_settled(
            session,
            (!body.trim().is_empty()).then_some(body.as_str()),
        );
    }
    if kind.completion_candidate() && body.trim().is_empty() {
        native_turn(
            session,
            dispatch,
            EvidenceKind::TransportFailed,
            "client_completed_without_current_turn_output",
        );
    } else {
        native_turn(session, dispatch, kind, &body);
    }
}

fn current_turn_body(messages: &[crate::store::Message]) -> Option<&str> {
    messages
        .iter()
        .rev()
        .take_while(|m| m.role != "user")
        .find(|m| m.role == "assistant")
        .map(|m| m.body.as_str())
}

/// A native prompt can remain blocked inside a Linger wait across several
/// logical workflow steps. Resolving that wait carries the next durable user
/// stamp, while the native thread still holds its original prompt's stamp.
pub fn native_turn(session: &str, captured: Option<&str>, kind: EvidenceKind, body: &str) {
    if kind.completion_candidate() {
        crate::session_handoff::on_native_turn_settled(
            session,
            (!body.trim().is_empty()).then_some(body),
        );
    }
    if captured.is_none() {
        return;
    }
    let Some(app) = APP.get() else {
        return;
    };
    let store = app.state::<crate::store::Store>();
    let latest = user_dispatch(&store, session);
    if let Some(latest) = latest {
        native(session, Some(&latest), kind, body);
    } else {
        native(
            session,
            captured,
            EvidenceKind::UserIntervention,
            "原客户端出现人工输入，需要核对当前步骤",
        );
    }
}
pub fn user_dispatch(store: &crate::store::Store, session: &str) -> Option<String> {
    store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|s| s.id == session)
            .and_then(|s| s.messages.iter().rev().find(|m| m.role == "user"))
            .and_then(message_dispatch)
            .map(str::to_owned)
    })
}

fn message_dispatch(message: &crate::store::Message) -> Option<&str> {
    message.extra.get("workflowDispatchId").and_then(Value::as_str)
}

pub(super) fn latest_user_owns(messages: &[crate::store::Message], dispatch: &str) -> bool {
    messages.iter().rev().find(|m| m.role == "user").and_then(message_dispatch) == Some(dispatch)
}

fn local_input_conflicts(
    messages: &[crate::store::Message],
    dispatch: &str,
    sent_at: Option<i64>,
    allow_missing: bool,
) -> bool {
    let mut users = messages.iter().rev().filter(|message| message.role == "user");
    let latest = users.next();
    if latest.and_then(message_dispatch) == Some(dispatch) {
        return false;
    }
    if !allow_missing {
        return true;
    }
    latest.is_some_and(|message| {
        sent_at.is_none_or(|sent_at| message.ts >= sent_at)
            || users.any(|previous| message_dispatch(previous) == Some(dispatch))
    })
}

pub(super) fn local_dispatch_conflicts(store: &crate::store::Store, attempt: &StepAttempt, allow_missing: bool) -> bool {
    store.read(|data| {
        let messages = data.sessions.sessions.iter().find(|row| row.id == attempt.session_id)
            .map(|row| row.messages.as_slice()).unwrap_or(&[]);
        local_input_conflicts(messages, &attempt.dispatch_id, attempt.started_at, allow_missing)
    })
}

fn tracked_antigravity_dispatch(store: &crate::store::Store, run: &WorkflowRun, attempt: &StepAttempt) -> bool {
    run.definition.steps[attempt.step_index].target.engine == "antigravity"
        && crate::platforms::antigravity_desktop::has_delivery(
            store, &attempt.session_id, attempt.antigravity_delivery_id(),
        )
}

fn can_restore_antigravity_input(store: &crate::store::Store, run: &WorkflowRun, attempt: &StepAttempt) -> bool {
    tracked_antigravity_dispatch(store, run, attempt)
        || run.definition.steps[attempt.step_index].target.engine == "antigravity"
            && crate::platforms::antigravity_desktop::workflow_turn(
                store, &attempt.session_id, attempt.antigravity_delivery_id(), &attempt.dispatch_id,
            ).is_some()
}
pub(super) fn guard_session_send(repo: &Repository, store: &crate::store::Store, session: &str) -> Result<()> {
    const OWNED: &str = "该会话由工作流占用；请在工作流中停止并接管，或先处理待核对状态";
    if repo.lease_owner(session)?.is_some() {
        return Err(OWNED.into());
    }
    // A native client may merge or rekey a session while a workflow still
    // holds a lease for its previous identity.
    for id in crate::session_list::workflow_session_identity(store, session) {
        if repo.lease_owner(&id)?.is_some() {
            return Err(OWNED.into());
        }
    }
    Ok(())
}

pub fn guard_send(session: &str) -> Result<()> {
    if outgoing_stamp().is_some() {
        return Ok(());
    }
    if let Some(app) = APP.get() {
        if let (Some(repo), Some(store)) = (app.try_state::<Repository>(), app.try_state::<crate::store::Store>()) {
            return guard_session_send(&repo, &store, session);
        }
    }
    Ok(())
}

pub(crate) fn pause_for_chatgpt_lifecycle(store: &crate::store::Store, session: &str) -> Result<()> {
    let Some(app) = APP.get() else { return Ok(()); };
    if app.try_state::<crate::store::Store>().is_none_or(|current| current.dir() != store.dir()) { return Ok(()); }
    let Some(repo) = app.try_state::<Repository>() else { return Ok(()); };
    if let Some(owner) = repo.lease_owner(session)? {
        let run = repo.run(&owner)?;
        if run.status == RunStatus::Running {
            engine::pause(&repo, &owner, run.revision, crate::store::now_ms())?;
        }
    }
    Ok(())
}
pub(crate) fn session_change_boundary() -> Result<std::sync::MutexGuard<'static, ()>> {
    PREPARATION.lock().map_err(|_| "workflow_preparation_lock".into())
}

pub(crate) fn try_session_change_boundary() -> Option<std::sync::MutexGuard<'static, ()>> {
    PREPARATION.try_lock().ok()
}

pub(crate) fn sidebar_runs(store: &crate::store::Store) -> Option<Arc<Vec<crate::session_list::WorkflowSummary>>> {
    let app = APP.get()?;
    if app.try_state::<crate::store::Store>()?.dir() != store.dir() { return None; }
    app.try_state::<Repository>()?.sidebar_runs().ok()
}

pub(crate) fn removal_blockers(store: &crate::store::Store, ids: &std::collections::BTreeSet<&str>)
    -> Result<Vec<crate::session_list::RemovalBlock>>
{
    let Some(app) = APP.get() else { return Ok(vec![]); };
    if app.try_state::<crate::store::Store>().is_none_or(|current| current.dir() != store.dir()) {
        return Ok(vec![]);
    }
    app.try_state::<Repository>().map_or(Ok(vec![]), |repo| repo.removal_blockers(ids))
}

/// Look up the checkout owned by this exact dispatch before a silent thread can write.
pub(crate) fn execution_workspace(app: &AppHandle, session: &str, dispatch: &str) -> Result<Option<String>> {
    let repo = app.state::<Repository>();
    let owner = repo.lease_owner(session)?.ok_or("workflow_lease_lost")?;
    let run = repo.run(&owner)?;
    let attempt = run.active_attempt()
        .filter(|attempt| attempt.dispatch_id == dispatch && attempt.session_id == session)
        .ok_or("workflow_dispatch_changed")?;
    if run.definition.steps[attempt.step_index].role == Role::Execute {
        return run.run_workspace.ok_or_else(|| "workspace_required".into()).map(Some);
    }
    Ok(None)
}

pub fn managed_message(message: &crate::store::Message) -> bool {
    message.extra.get("workflowDispatchId").is_some()
}

pub fn native(session: &str, dispatch: Option<&str>, kind: EvidenceKind, body: &str) {
    if let Err(error) = enqueue_observed_turn(session, dispatch, kind, body, false, false) {
        eprintln!("[workflow] native ingress: {error}");
    }
}

pub(super) fn antigravity_native(session: &str, dispatch: &str, kind: EvidenceKind, body: &str) -> Result<()> {
    enqueue_observed_turn(session, Some(dispatch), kind, body, false, true)
}

/// Called only after the owning SDK reports that the paged Review turn ended.
pub(crate) fn native_page_interrupted(session: &str, dispatch: Option<&str>, reason: &str) {
    if let Err(error) = enqueue_observed_turn(session, dispatch, EvidenceKind::TransportFailed, reason, true, false) {
        eprintln!("[workflow] native ingress: {error}");
    }
}

fn enqueue_observed_turn(
    session: &str,
    dispatch: Option<&str>,
    kind: EvidenceKind,
    body: &str,
    review_page_interrupted: bool,
    antigravity_dispatch_verified: bool,
) -> Result<()> {
    let (Some(app), Some(dispatch)) = (APP.get(), dispatch) else {
        return Ok(());
    };
    let Some(repo) = app.try_state::<Repository>() else {
        return Ok(());
    };
    persist_observed_turn(
        &repo,
        &app.state::<crate::store::Store>(),
        ClientEvent {
            dispatch_id: dispatch.into(), session_id: session.into(), turn_id: dispatch.into(),
            kind, body: body.into(), code_snapshot_id: None, code_diff: None, verification: None,
            review_page_interrupted,
        },
        antigravity_dispatch_verified,
    )
}

fn persist_observed_turn(
    repo: &Repository,
    store: &crate::store::Store,
    mut event: ClientEvent,
    antigravity_dispatch_verified: bool,
) -> Result<()> {
    let Some(owner) = repo.lease_owner(&event.session_id)? else {
        return Ok(());
    };
    let run = repo.run(&owner)?;
    let Some(attempt) = run
        .active_attempt()
        .filter(|a| a.session_id == event.session_id && a.dispatch_id == event.dispatch_id)
    else {
        return Ok(());
    };
    if run.status.terminal()
        || !matches!(
            attempt.status,
            AttemptStatus::Dispatching | AttemptStatus::Running | AttemptStatus::CancelRequested
        )
    {
        return Ok(());
    }
    if event.kind.completion_candidate() && is_foreign_completion(&event.body, &event.dispatch_id) {
        return Ok(());
    }
    let tracked = tracked_antigravity_dispatch(store, &run, attempt);
    if tracked && event.kind.completion_candidate() && !crate::platforms::antigravity_delivery::is_accepted(
        store, &attempt.session_id, attempt.antigravity_delivery_id(),
    ) {
        return Ok(());
    }
    let allow_missing = antigravity_dispatch_verified && can_restore_antigravity_input(store, &run, attempt);
    if local_dispatch_conflicts(store, attempt, allow_missing) {
        event.kind = EvidenceKind::UserIntervention;
        event.body = "原客户端出现人工输入，需要核对当前步骤".into();
        event.review_page_interrupted = false;
    }
    if event.kind.completion_candidate() && run.artifacts.iter().any(|a| a.body == event.body) {
        return Ok(());
    }
    repo.enqueue_native(&owner, &event)
}

fn is_foreign_completion(body: &str, dispatch: &str) -> bool {
    super::result::candidate_dispatch_id(body).is_some_and(|candidate| candidate != dispatch)
}

#[cfg(test)]
#[test]
fn late_foreign_completions_are_filtered_before_footer_validation() {
    let result = json!({"version":1,"dispatchId":"previous","status":"completed",
        "summary":"Finished with the literal ```linger-workflow-result in the summary."});
    let start = format!("Done\r\n```linger-workflow-result\r\n{result}");
    for candidate in [start.clone(), format!("{start}\r\n```\r\nExtra text")] {
        assert!(is_foreign_completion(&candidate, "current"));
        assert!(!is_foreign_completion(&candidate, "previous"));
        assert!(super::result::parse(&candidate, "previous", Role::Text).is_err());
    }
    let valid = format!("{start}\r\n```\r\n");
    assert!(super::result::parse(&valid, "previous", Role::Text).is_ok());
    for incomplete in [
        "```linger-workflow-result\n{\"dispatchId\":\"previous\"",
        "Quoted ```linger-workflow-result\n{\"dispatchId\":\"previous\"}",
        "```linger-workflow-result\n[\"previous\"]",
    ] {
        assert!(!is_foreign_completion(incomplete, "current"));
    }
}

#[cfg(test)]
#[test]
fn antigravity_native_recovery_respects_a_newer_local_user() {
    use crate::store::{self, Store};

    let root = std::env::temp_dir().join(store::gen_id("linger-ag-local-user-"));
    let store = Store::load(root.clone());
    let repo = Repository::memory();
    let mut definition = antigravity_text_template();
    definition.workspace = Some(root.to_string_lossy().into_owned());
    let sessions = definition.steps.iter().map(|step| (step.id.clone(), format!("antigravity-{}", step.id))).collect();
    let run = engine::start(&repo, definition, "fixture".into(), None, sessions, None, None, 100).unwrap();
    let run = repo.update(&run.id, run.revision, "fixture_running", 101, |r| {
        let a = r.attempts.last_mut().unwrap();
        a.status = AttemptStatus::Running;
        a.outbox = OutboxStatus::Accepted;
        a.started_at = Some(101);
        Ok(true)
    }).unwrap();
    let attempt = run.active_attempt().unwrap();
    let session = &attempt.session_id;
    store.op_append_message(session, "user".into(), "previous history".into(), true).unwrap();
    store.mutate_sessions(|data| {
        let row = data.sessions.iter_mut().find(|row| row.id == *session).unwrap();
        row.messages[0].ts = 100;
        row.extra.insert("antigravityDeliveries".into(), json!({(attempt.antigravity_delivery_id()): {"status":"accepted"}}));
    }).unwrap();
    let late_result = || ClientEvent {
        dispatch_id: attempt.dispatch_id.clone(), session_id: session.clone(), turn_id: attempt.dispatch_id.clone(),
        kind: EvidenceKind::DesktopTurnSettled, body: "old result".into(), code_snapshot_id: None,
        code_diff: None, verification: None, review_page_interrupted: false,
    };
    persist_observed_turn(&repo, &store, late_result(), true).unwrap();
    let (inbox, _, event) = repo.native_events().unwrap().remove(0);
    assert_eq!(event.kind, EvidenceKind::DesktopTurnSettled);
    repo.ack_native(&inbox).unwrap();

    store.op_append_message(session, "user".into(), "new manual input".into(), false).unwrap();
    persist_observed_turn(&repo, &store, late_result(), true).unwrap();
    let (_, _, event) = repo.native_events().unwrap().remove(0);
    assert_eq!(event.kind, EvidenceKind::UserIntervention);
    let outcome = engine::observe(&repo, &run.id, &event, 102).unwrap();
    assert_eq!(outcome.reason.as_deref(), Some("client_user_intervention"));
    assert_eq!(outcome.current_step, 0);
    assert!(outcome.artifacts.is_empty());
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

pub fn permission(session: &str, request: &Value) -> Option<Value> {
    let app = APP.get()?;
    let repo = app.try_state::<Repository>()?;
    let owner = repo.lease_owner(session).ok()??;
    let run = repo.run(&owner).ok()?;
    let step = run
        .definition
        .steps
        .get(run.current_step)
        .filter(|s| run.sessions.get(&s.id).is_some_and(|id| id == session))?;
    let response = permission_for_step(step.role, evidence_review(step), request);
    let audit=permission_policy_audit(step.role,request,&response,json!({"runId":run.id,"revision":run.revision,"stepId":step.id}));
    use sha2::{Digest,Sha256};
    let key=format!("decision-policy:{}:{:x}",run.id,Sha256::digest(json!([step.id,request["id"]]).to_string().as_bytes()));
    if repo.put_meta(&key,&audit).is_err(){
        eprintln!("[workflow] policy audit unavailable; permission cancelled");
        return Some(json!({"outcome":{"outcome":"cancelled"}}));
    }
    Some(response)
}
fn permission_policy_audit(role:Role,request:&Value,response:&Value,context:Value)->Value{
    let selected=response.pointer("/outcome/optionId");
    let allow=selected.is_some_and(|id|request["params"]["options"].as_array().into_iter().flatten().any(|o|o["optionId"]==*id&&o["kind"]=="allow_once"));
    json!({"schemaVersion":1,"policy":if allow{"auto_allow"}else{"auto_deny"},"origin":"workflow-step-role","role":role,"context":context,"toolKind":request["params"]["toolCall"]["kind"].as_str().unwrap_or("unknown"),"at":crate::store::now_ms()})
}
fn evidence_review(step: &StepDefinition) -> bool {
    step.role == Role::Review && !uses_review_snapshot(&step.target.engine)
}

fn permission_for_step(role: Role, evidence_only: bool, request: &Value) -> Value {
    let options = request
        .pointer("/params/options")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let kind = request
        .pointer("/params/toolCall/kind")
        .and_then(Value::as_str)
        .unwrap_or("");
    let allow = !evidence_only && (role == Role::Execute || matches!(kind, "read" | "search"));
    let option = options
        .iter()
        .find(|o| o["kind"] == if allow { "allow_once" } else { "reject_once" });
    match option.filter(|o| o["optionId"].as_str().is_some_and(|id| !id.is_empty())) {
        Some(o) => json!({"outcome":{"outcome":"selected","optionId":o["optionId"]}}),
        None => json!({"outcome":{"outcome":"cancelled"}}),
    }
}

#[cfg(test)]
mod permission_tests {
    use super::*;
    #[test]
    fn automatic_permission_audit_records_role_without_private_tool_input(){
        let request=json!({"id":"native-rpc","params":{"toolCall":{"kind":"read","rawInput":"private-command"},"options":[{"kind":"allow_once","optionId":"a"},{"kind":"reject_once","optionId":"d"}]}});
        let response=permission_for_step(Role::Review,false,&request);let audit=permission_policy_audit(Role::Review,&request,&response,json!({"runId":"fixture","revision":3,"stepId":"review"}));
        assert_eq!(audit["policy"],"auto_allow");assert_eq!(audit["origin"],"workflow-step-role");assert_eq!(audit["context"]["revision"],3);assert!(!audit.to_string().contains("private-command"));
        assert_eq!(permission_policy_audit(Role::Review,&request,&json!({"outcome":{"outcome":"cancelled"}}),json!({}))["policy"],"auto_deny");
    }
    #[test]
    fn review_permissions_use_actual_option_ids_and_deny_mutations() {
        let mut request = json!({"params":{"toolCall":{"kind":"read"},"options":[{"kind":"allow_once","optionId":"vendor-allow-97"},{"kind":"reject_once","optionId":"vendor-deny-42"}]}});
        assert_eq!(
            permission_for_step(Role::Review, false, &request)["outcome"]["optionId"],
            "vendor-allow-97"
        );
        for kind in ["execute", "edit", "delete", "other", ""] {
            request["params"]["toolCall"]["kind"] = json!(kind);
            assert_eq!(
                permission_for_step(Role::Review, false, &request)["outcome"]["optionId"],
                "vendor-deny-42"
            );
        }
        assert_eq!(
            permission_for_step(Role::Execute, false, &request)["outcome"]["optionId"],
            "vendor-allow-97"
        );
        request["params"]["options"] = json!([{"kind":"allow_once","optionId":"do-not-select"}]);
        assert_eq!(
            permission_for_step(Role::Review, false, &request)["outcome"]["outcome"],
            "cancelled"
        );
    }

    #[test]
    fn evidence_only_review_declines_acp_tools_including_reads() {
        for kind in ["read", "search", "execute", "edit"] {
            let request = json!({"params":{"toolCall":{"kind":kind},"options":[
                {"kind":"allow_once","optionId":"yes"},{"kind":"reject_once","optionId":"no"}
            ]}});
            assert_eq!(permission_for_step(Role::Review, true, &request)["outcome"]["optionId"], "no");
        }
    }

    #[test]
    fn reviews_bind_registered_project_windows_and_keep_cli_evidence_outside_the_checkout() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-review-session-test-"));
        let ws = Workspace {
            root: root.join("run"), source: root.join("project"), source_head: String::new(),
            baseline: String::new(), branch: Some("main".into()), runtime_files: vec![], excluded: vec![], isolated_repair: false,
        };
        let mut review = default_template().steps.pop().unwrap();
        for engine in ["claude", "grok"] {
            review.target.engine = engine.into();
            assert_eq!(review_session_directory(&ws, &review).unwrap(), ws.review());
        }
        for engine in ["chatgpt", "cursor", "antigravity", "grok-bot"] {
            review.target.engine = engine.into();
            assert_eq!(review_session_directory(&ws, &review).unwrap(), ws.source);
        }
        for (engine, transport) in [("kiro", None), ("chatgpt", Some("silent"))] {
            review.target.engine = engine.into();
            review.target.transport = transport.map(str::to_owned);
            let cwd = review_session_directory(&ws, &review).unwrap();
            assert!(cwd.is_dir() && cwd.starts_with(&ws.root) && !cwd.starts_with(ws.review()));
            assert!(std::fs::read_dir(cwd).unwrap().next().is_none());
        }
        assert!(!ws.source.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn review_rejects_an_explicit_execution_session_before_any_clients_are_bound() {
        let mut definition = default_template();
        definition.steps[1].target.engine = "grok-bot".into();
        definition.steps[1].target.session_id = Some("grokbot-fixture".into());
        definition.steps[2].target = definition.steps[1].target.clone();
        assert_eq!(definition.validate_template().unwrap_err(), "review_requires_separate_session");
    }

    #[test]
    fn native_completion_never_reuses_an_earlier_turns_assistant_text() {
        let message = |role: &str, body: &str| crate::store::Message {
            id: body.into(),
            role: role.into(),
            body: body.into(),
            ts: 0,
            extra: Default::default(),
        };
        let mut messages = vec![
            message("user", "first task"),
            message("assistant", "old deliverable"),
            message("user", "second task"),
        ];
        assert_eq!(current_turn_body(&messages), None);
        messages.push(message("assistant", "current deliverable"));
        assert_eq!(current_turn_body(&messages), Some("current deliverable"));
    }
}
pub fn guard_read(session: &str, path: &str) -> Result<()> {
    let Some(app) = APP.get() else {
        return Ok(());
    };
    let Some(repo) = app.try_state::<Repository>() else {
        return Ok(());
    };
    let Some(owner) = repo.lease_owner(session)? else {
        return Ok(());
    };
    let run = repo.run(&owner)?;
    let bound = |s: &StepDefinition| run.sessions.get(&s.id).is_some_and(|id| id == session);
    let step = run.definition.steps.get(run.current_step).filter(|s| bound(s))
        .or_else(|| run.definition.steps.iter().find(|s| s.role == Role::Review && bound(s)));
    if step.is_some_and(evidence_review) {
        return Err("review_uses_supplied_evidence_only".into());
    }
    if step.is_some_and(|s| s.role == Role::Review) {
        let root = run
            .review_directory()
            .ok_or("review_workspace_missing")?
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !Path::new(path)
            .canonicalize()
            .map_err(|e| e.to_string())?
            .starts_with(root)
        {
            return Err("review_read_outside_snapshot".into());
        }
    }
    Ok(())
}

static PREPARATION:Mutex<()>=Mutex::new(());
struct CommonPreparation{rollback:bool}
impl Drop for CommonPreparation{fn drop(&mut self){if self.rollback{let _=crate::session_autonomy_runtime::external_release("legacy-workflows",true);}}}

fn claim_preparation(app: &AppHandle, repo: &Repository) -> Result<CommonPreparation> {
    let mut known_drained = true;
    for run in repo.runs()? {
        if !run.status.terminal() || !repo.writers_attested(&run.id)? {
            known_drained = false;
            break;
        }
    }
    let fresh = crate::session_autonomy_runtime::claim_workflow_writer(app)?;
    Ok(CommonPreparation { rollback: fresh && known_drained })
}
pub fn restore_writer_admission(app:&AppHandle)->Result<()>{
    let Some(repo)=app.try_state::<Repository>()else{return Ok(());};
    let _preparation = PREPARATION.lock().map_err(|_| "workflow_preparation_lock")?;
    for run in repo.runs()?{
        if !run.status.terminal() || !repo.writers_attested(&run.id)?{
            crate::session_autonomy_runtime::external_claim("legacy-workflows")?;break;
        }
    }Ok(())
}

fn review_session_directory(ws: &Workspace, step: &StepDefinition) -> Result<std::path::PathBuf> {
    if uses_review_snapshot(&step.target.engine) {
        return Ok(ws.review());
    }
    // These integrations address a window by its registered project. The review
    // handoff contains only evidence and has no runWorkspace.
    let native_project = matches!(step.target.engine.as_str(), "antigravity" | "cursor" | "grok-bot")
        || step.target.engine == "chatgpt" && step.target.transport.as_deref() != Some("silent");
    if native_project {
        return Ok(ws.source.clone());
    }
    let dir = ws.root.join("evidence").join(format!("step-{}", step.id));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

pub fn start(
    app: &AppHandle,
    definition: WorkflowDefinition,
    requirement: String,
    task_title: Option<String>,
    list_engine: Option<String>,
    request_id: Option<String>,
) -> Result<WorkflowRun> {
    let repo = app.state::<Repository>();
    let receipt = request_id.as_deref().map(|request_id| {
        if request_id.is_empty() || request_id.len() > 96 ||
            !request_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_') {
            return Err("invalid_workflow_start_request_id".to_owned());
        }
        let payload = serde_json::to_vec(&(&definition, &requirement, &task_title, &list_engine))
            .map_err(|error| error.to_string())?;
        Ok(StartReceipt { request_id, fingerprint: format!("{:x}", Sha256::digest(payload)) })
    }).transpose()?;
    let _preparation = PREPARATION.lock().map_err(|_| "workflow_preparation_lock")?;
    if let Some(receipt) = &receipt {
        if let Some(run) = repo.replay_start(receipt)? {
            return Ok(run);
        }
    }
    definition.validate()?;
    if requirement.trim().is_empty() {
        return Err("empty_requirement".into());
    }
    let task_title = task_title.as_deref().map(validate_task_title).transpose()?;
    let store = app.state::<crate::store::Store>();
    let wait = app.state::<crate::wait::WaitState>();
    // Reject stale or busy selections before preparing a checkout or creating
    // any dedicated client sessions that would have no run to own them.
    for step in definition.steps.iter().filter(|step| step.target.session_id.is_some()) {
        existing_step_target(step, &store, &wait, &repo, None)?;
    }
    if definition
        .steps
        .iter()
        .any(|s| s.target.engine == "chatgpt" && !s.target.session_id.as_deref()
            .map(|id|crate::platforms::chatgpt_native::is_silent(&app.state::<crate::store::Store>(),id))
            .unwrap_or(s.target.transport.as_deref()==Some("silent")))
    {
        desktop_preflight()?;
    }
    if definition
        .steps
        .iter()
        .any(|s| s.target.engine == "antigravity")
    {
        super::antigravity::preflight(
            definition
                .workspace
                .as_deref()
                .ok_or("antigravity_requires_open_native_project")?,
        )?;
    }
    let runtime = app.state::<Arc<Runtime>>();
    let mut preparation = claim_preparation(app, &repo)?;
    let code = definition.steps.iter().any(|s| s.role == Role::Execute);
    let launch = |mut definition: WorkflowDefinition, ws: Option<&Workspace>| -> Result<WorkflowRun> {
        let text_dir = definition.workspace.as_deref().map(std::path::PathBuf::from)
            .unwrap_or_else(|| store.dir().join("workflow-text"));
        std::fs::create_dir_all(&text_dir).map_err(|e| e.to_string())?;
        if let Some(w) = ws {
            definition.branch = w.branch.clone();
            if let Some(project) = definition.workspace.as_deref() {
                store.workflow_groups.write().register(&super::workspace::display_path(&w.review()), project);
            }
        }
        let mut sessions = BTreeMap::new();
        for step in &definition.steps {
            let cwd = match (ws, step.role) {
                (Some(w), Role::Execute) => w.execution(),
                (Some(w), Role::Review) => review_session_directory(w, step)?,
                _ => text_dir.clone(),
            };
            let session = bind_step(app, step, code, cwd, &store, &wait, &repo, &runtime, None)?;
            sessions.insert(step.id.clone(), session);
        }
        if let Some(w) = ws { w.ensure_branch()?; }
        engine::start_in_client(&repo, definition, requirement, task_title, list_engine, sessions,
            ws.map(|w| super::workspace::display_path(&w.execution())),
            ws.map(|w| super::workspace::display_path(&w.review())), crate::store::now_ms(), receipt.as_ref())
    };
    let run = if code {
        let source = super::workspace::project_root(Path::new(definition.workspace.as_deref().ok_or("workspace_required")?))?;
        repo.ensure_workspace_available(&super::workspace::display_path(&source))?;
        let branch = definition.branch.clone();
        super::workspace::on_branch(&source, branch.as_deref(), |chosen| {
            let ws = Workspace::prepare(&source, store.dir(), &definition.runtime_files, chosen)?;
            let result = launch(definition, Some(&ws));
            if result.is_err() { ws.discard_unstarted(); }
            result
        })?
    } else { launch(definition, None)? };
    preparation.rollback = false;
    crate::bridge::request_state_push();
    Ok(run)
}

fn existing_step_target(
    step: &StepDefinition,
    store: &crate::store::Store,
    wait: &crate::wait::WaitState,
    repo: &Repository,
    current_run: Option<&str>,
) -> Result<crate::store::Session> {
    let existing = step.target.session_id.as_ref().ok_or("selected_session_missing")?;
    store.guard_recycling(existing)?;
    let (found, aliases) = store
        .read(|d| {
            let rows = &d.sessions.sessions;
            let found = rows.iter().find(|s| &s.id == existing)?;
            let aliases = crate::session_list::unclaimed_aliases(rows, found)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            Some((found.clone(), aliases))
        })
        .ok_or("selected_session_missing")?;
    for id in std::iter::once(existing).chain(aliases.iter()) {
        if repo.lease_owner(id)?.as_deref().is_some_and(|owner| Some(owner) != current_run) {
            return Err("workflow_session_already_owned".into());
        }
        if wait.is_replying(id) {
            return Err("selected_session_busy".into());
        }
    }
    if super::adapter::session_engine(&found) != Some(step.target.engine.as_str()) {
        return Err("selected_session_engine_mismatch".into());
    }
    if step.target.engine == "chatgpt" && step.target.transport.as_deref().is_some_and(|transport|
        (transport == "silent") != (found.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent"))) {
        return Err("selected_session_transport_mismatch".into());
    }
    Ok(found)
}

#[cfg(test)]
#[test]
fn workflow_existing_target_preflight_rejects_invalid_reuse_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::Store::load(dir.path().to_path_buf());
    let wait = crate::wait::WaitState::default();
    let repo = Repository::memory();
    let mut template = super::types::default_template();
    let step = &mut template.steps[1];
    let session = "chatgpt-reused-fixture";
    step.target.engine = "chatgpt".into();
    step.target.session_id = Some(session.into());
    step.target.transport = Some("silent".into());
    let preflight = || existing_step_target(step, &store, &wait, &repo, None);
    assert_eq!(preflight().err().as_deref(), Some("selected_session_missing"));
    assert!(store.read(|data| data.sessions.sessions.is_empty()));
    store.op_upsert_empty_session(session).unwrap();
    let stamp = |engine: &str, transport: &str| {
        store.mutate_sessions(|data| {
            let row = data.sessions.iter_mut().find(|row| row.id == session).unwrap();
            row.extra.insert("platform".into(), json!(engine));
            row.extra.insert("chatgptTransport".into(), json!(transport));
        }).unwrap();
    };
    stamp("grok", "silent");
    assert_eq!(preflight().err().as_deref(), Some("selected_session_engine_mismatch"));
    stamp("chatgpt", "desktop");
    assert_eq!(preflight().err().as_deref(), Some("selected_session_transport_mismatch"));
    stamp("chatgpt", "silent");
    assert_eq!(preflight().unwrap().id, session);
    wait.start_replying_from_user(session, session);
    assert_eq!(preflight().err().as_deref(), Some("selected_session_busy"));
    assert_eq!(store.read(|data| data.sessions.sessions.len()), 1);
    assert!(repo.runs().unwrap().is_empty());
}

fn bind_step(
    app: &AppHandle,
    step: &StepDefinition,
    code: bool,
    cwd: std::path::PathBuf,
    store: &crate::store::Store,
    wait: &crate::wait::WaitState,
    repo: &Repository,
    runtime: &Runtime,
    current_run: Option<&str>,
) -> Result<String> {
    // Workflow scheduling must never restart the interactive desktop client.
    if step.target.engine == "chatgpt" {
        let silent=step.target.session_id.as_deref().map(|id|crate::platforms::chatgpt_native::is_silent(store,id))
            .unwrap_or(step.target.transport.as_deref()==Some("silent"));
        if silent { crate::platforms::chatgpt_native::preflight()?; } else { desktop_preflight()?; }
    }
    let cwd = cwd.canonicalize().map_err(|e| e.to_string())?;
    let cwd_display = super::workspace::display_path(&cwd);
    let cwd_text = cwd_display.as_str();
    let session = if let Some(existing) = &step.target.session_id {
        let found = existing_step_target(step, store, wait, repo, current_run)?;
        if step.target.engine == "grok-bot" {
            crate::platforms::grok_bot::bound_workflow_agent(store, existing)?;
        }
        if step.role == Role::Review && crate::platforms::chatgpt_native::is_silent(store, existing) {
            crate::platforms::chatgpt_native::check_workflow_review_session(store, existing)?;
        }
        if matches!(step.role, Role::Execute | Role::Review)
            && code && !evidence_review(step)
        {
            let stored = found.workspace.as_deref().filter(|p| !p.trim().is_empty());
            let native = if step.target.engine == "cursor" {
                crate::commands::composer_workspace_path(existing)
            } else { None };
            let project = native.as_deref().or(stored);
            // Ungrouped Bot agents receive the absolute checkout in the prompt.
            // For legacy Cursor rows the native database supplies the directory.
            if !(step.target.engine == "grok-bot" && project.is_none())
                && !project.is_some_and(|path| same_file::is_same_file(path, &cwd).unwrap_or(false))
            {
                return Err("selected_session_workspace_mismatch_use_new_session".into());
            }
        }
        existing.clone()
    } else {
        let _creating_step = CreatingStepSession::enter();
        match step.target.engine.as_str() {
            "cursor" => super::desktop_clients::create_cursor(store, &app.state::<crate::autochat::LingerBridge>(), cwd_text, step.role == Role::Review)?,
            "grok-bot" => return Err("请先选择已绑定的 Grok Bot Agent 会话".into()),
            "chatgpt" => (if step.role == Role::Review && step.target.transport.as_deref() == Some("silent") {
                crate::platforms::chatgpt_native::create_workflow_review_session(store, cwd_text)?
            } else if step.target.transport.as_deref()==Some("silent") {
                crate::platforms::chatgpt_native::create_workflow_session(store,cwd_text)?
            }else{crate::platforms::chatgpt_desktop::create_session(&store,cwd_text)?})["sessionId"]
                .as_str()
                .ok_or("created_session_missing")?
                .into(),
            "antigravity" => crate::platforms::antigravity_desktop::create_session(
                store,
                cwd_text,
                step.target.model.as_deref(),
            )?["sessionId"]
                .as_str()
                .ok_or("created_session_missing")?
                .into(),
            "grok" => {
                let rt = if step.role == Role::Review {
                    let r = Arc::new(crate::platforms::grok::GrokRuntime::new());
                    r.set_workflow_readonly();
                    r.attach(app.clone(), wait.clone());
                    r
                } else {
                    crate::platforms::grok::global()
                };
                let id = rt.create_session(cwd_text)?;
                crate::platforms::grok::seed_session(
                    &store,
                    &id,
                    cwd_text,
                    id.strip_prefix("grok-").ok_or("bad_grok_session")?,
                )?;
                if step.role == Role::Review {
                    runtime
                        .grok_reviews
                        .lock()
                        .map_err(|e| e.to_string())?
                        .insert(id.clone(), rt);
                }
                id
            }
            "claude" | "kiro" | "kiro-ide" => {
                let spec = crate::platforms::acp_cli::spec_for_engine(&step.target.engine).ok_or("unsupported_workflow_client")?;
                let rt = if spec.engine == "kiro-ide" {
                    crate::platforms::acp_cli::runtime_for_creation(spec, &store, cwd_text, "")?
                } else if step.role == Role::Review {
                    let r = Arc::new(crate::platforms::acp_cli::AcpCli::with_spec(spec));
                    r.attach(app.clone(), wait.clone());
                    r
                } else {
                    crate::platforms::acp_cli::runtime(spec)
                };
                let id = rt.create_session(cwd_text)?;
                crate::platforms::acp_cli::seed_session(
                    &store,
                    &rt,
                    &id,
                    cwd_text,
                    id.strip_prefix(spec.prefix).ok_or("bad_acp_session")?,
                )?;
                if step.role == Role::Review && uses_review_snapshot(&step.target.engine) {
                    if !crate::platforms::acp_cli::catalog_contains_mode(spec, &store, &id, "plan")
                    {
                        return Err("review_client_has_no_readonly_plan_mode".into());
                    }
                    crate::platforms::acp_cli::set_bound_mode(
                        &rt,
                        id.strip_prefix(spec.prefix).ok_or("bad_acp_session")?,
                        "plan",
                    )?;
                    store.mutate_sessions(|data| {
                        if let Some(s) = data.sessions.iter_mut().find(|s| s.id == id) {
                            s.extra.insert("preferredMode".into(), json!("plan"));
                        }
                    })?;
                }
                if step.role == Role::Review {
                    runtime
                        .reviews
                        .lock()
                        .map_err(|e| e.to_string())?
                        .insert(id.clone(), rt);
                }
                id
            }
            _ => return Err("unsupported_workflow_client".into()),
        }
    };
    if let Some(mode) = &step.target.mode {
        if step.role == Role::Review && mode != "plan" {
            return Err("review_mode_must_remain_readonly".into());
        }
        // The actual RPC is applied by the run's own runtime before dispatch,
        // including private review processes. Never route review settings via
        // the ordinary shared client runtime.
        store.mutate_sessions(|data| {
            if let Some(s) = data.sessions.iter_mut().find(|s| s.id == session) {
                s.extra.insert("preferredMode".into(), json!(mode));
            }
        })?;
    }
    Ok(session)
}

struct NativeAdapter<'a> {
    app: &'a AppHandle,
}

fn desktop_preflight() -> Result<()> {
    let port = crate::platforms::chatgpt_desktop::cdp_port();
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(300),
    )
    .map(|_| ())
    .map_err(|_| format!("workflow_chatgpt_debug_port_unavailable:{port};请先在客户端连接设置中启用调试连接，工作流不会自动重启当前窗口"))
}

fn editable_step(run: &WorkflowRun, step_id: &str) -> Result<usize> {
    if run.manual_review.is_some() {
        return Err("workflow_manual_review_session_changed".into());
    }
    let index = run.definition.steps.iter().position(|s| s.id == step_id).ok_or("step_missing")?;
    match run.status {
        RunStatus::Paused => {
            if index < run.current_step || index == run.current_step
                && !run.active_attempt().is_some_and(|a| a.step_index == index
                    && a.status == AttemptStatus::Queued && a.outbox == OutboxStatus::Pending)
            {
                return Err("cannot_edit_an_executed_or_running_step".into());
            }
        }
        RunStatus::NeedsInput if index == run.current_step && !run.has_in_flight()
            && !run.active_attempt().is_some_and(|a| matches!(a.outbox, OutboxStatus::Dispatching | OutboxStatus::Unknown)) => {}
        _ => return Err("pause_before_editing_pending_steps".into()),
    }
    Ok(index)
}

pub(super) fn set_step_binding(run: &mut WorkflowRun, definition: WorkflowDefinition, index: usize, session: String) -> Result<()> {
    let step_id = &definition.steps[index].id;
    let previous = run.legacy_created_sessions();
    let created = run.created_sessions.get_or_insert(previous);
    if definition.steps[index].target.session_id.is_none() {
        created.insert(session.clone());
    }
    if run.definition != definition {
        run.definition_history.push(run.definition.clone());
    }
    run.sessions.insert(step_id.clone(), session);
    run.definition = definition;
    // A paused queue has an unsent intent to refresh. A NeedsInput retry will
    // create a new intent in engine::answer and must retain its old receipts.
    if run.status == RunStatus::Paused && index == run.current_step {
        refresh_pending_prompt(run)?;
    }
    Ok(())
}

fn refresh_pending_prompt(run: &mut WorkflowRun) -> Result<()> {
    let attempt = run.active_attempt().ok_or("attempt_missing")?;
    if attempt.step_index != run.current_step || attempt.status != AttemptStatus::Queued || attempt.outbox != OutboxStatus::Pending {
        return Err("step_already_dispatched".into());
    }
    let session = run.sessions.get(&run.definition.steps[run.current_step].id).ok_or("unresolved_session")?;
    let (prompt, inputs, evidence) = super::context::build(run, &attempt.dispatch_id)?;
    let attempt = run.attempts.last_mut().unwrap();
    if &attempt.session_id != session || attempt.review_evidence != evidence {
        attempt.auto_review_resume = false;
    }
    if run.definition.steps[run.current_step].target.engine == "antigravity" && attempt.prompt != prompt {
        attempt.antigravity_delivery_id = Some(crate::store::gen_id("antigravity-workflow-"));
    }
    attempt.session_id.clone_from(session);
    attempt.prompt_hash = super::context::hash(&prompt);
    attempt.prompt = prompt;
    attempt.input_artifacts = inputs;
    attempt.review_evidence = evidence;
    Ok(())
}

pub fn retarget(
    app: &AppHandle,
    id: &str,
    revision: u64,
    step_id: &str,
    target: Target,
    instruction: Option<String>,
) -> Result<WorkflowRun> {
    let repo = app.state::<Repository>();
    let store = app.state::<crate::store::Store>();
    let wait = app.state::<crate::wait::WaitState>();
    let runtime = app.state::<Arc<Runtime>>();
    let _preparation = PREPARATION.lock().map_err(|_| "workflow_preparation_lock")?;
    let run = repo.run(id)?;
    if run.revision != revision {
        return Err("workflow_revision_conflict".into());
    }
    let index = editable_step(&run, step_id)?;
    let mut definition = run.definition.clone();
    definition.steps[index].target = target;
    if let Some(instruction) = instruction {
        definition.steps[index].instruction = instruction;
    }
    definition.validate()?;
    let ws = load_workspace(&repo, &run)?;
    let step = &definition.steps[index];
    if let Some(session) = &step.target.session_id {
        let incompatible = definition.steps.iter().any(|other| {
            matches!((step.role, other.role), (Role::Execute, Role::Review) | (Role::Review, Role::Execute))
                && run.sessions.get(&other.id) == Some(session)
        });
        if incompatible {
            return Err("review_requires_separate_session".into());
        }
    }
    let cwd = match (&ws, step.role) {
        (Some(w), Role::Execute) => w.execution(),
        (Some(w), Role::Review) => review_session_directory(w, step)?,
        _ => Path::new(definition.workspace.as_deref().unwrap_or("")).to_path_buf(),
    };
    let cwd = if cwd.as_os_str().is_empty() {
        store.dir().join("workflow-text")
    } else {
        cwd
    };
    std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
    let session = bind_step(app, step, ws.is_some(), cwd, &store, &wait, &repo, &runtime, Some(id))?;
    let updated = repo.update(
        id,
        revision,
        "pending_step_changed",
        crate::store::now_ms(),
        |r| {
            set_step_binding(r, definition, index, session)?;
            Ok(true)
        },
    )?;
    crate::bridge::request_state_push();
    Ok(updated)
}
/// This one native initialization error occurs before the write-ahead delivery
/// ledger or turn/start. Require a pristine dedicated owner as independent
/// corroboration, including when repairing a persisted pre-upgrade receipt.
pub(crate) fn pristine_review_owner(session: &crate::store::Session) -> bool {
    let meta = &session.extra;
    let thread = meta.get("chatgptThreadId").and_then(Value::as_str).filter(|id| !id.is_empty());
    meta.get("chatgptWorkflowReview") == Some(&Value::Bool(true))
        && meta.get("chatgptTransport").and_then(Value::as_str) == Some("silent")
        && meta.get("chatgptNativeConnection").and_then(Value::as_str) == Some("owned")
        && meta.get("chatgptNativeState").and_then(Value::as_str) == Some("idle")
        && thread.is_some()
        && thread == meta.get("chatgptReviewEvidenceThreadId").and_then(Value::as_str)
        && session.messages.is_empty()
        && meta.get("chatgptNativeTurnId").is_none_or(Value::is_null)
        && meta.get("chatgptNativeReceipt").is_none_or(Value::is_null)
        && meta.get("chatgptNativeDeliveries").is_none_or(|ledger|
            ledger.as_object().is_some_and(|entries| entries.is_empty()))
}

#[cfg(test)]
mod review_preflight_tests {
    use super::*;

    #[test]
    fn terminal_review_needs_one_exact_sdk_delivery_and_native_abort_event() {
        let path = std::env::temp_dir().join(crate::store::gen_id("linger-review-") + "-thread.jsonl");
        let value = json!({
            "id":"review","title":"Review","chatgptTransport":"silent","chatgptWorkflowReview":true,
            "chatgptNativeConnection":"owned","chatgptNativeState":"idle","chatgptThreadId":"thread",
            "chatgptNativeTurnId":"turn","chatgptNativeRolloutPath":path,
            "chatgptNativeReceipt":{"turnId":"turn","status":"interrupted","workflowDispatchId":"abc",
                "deliveryId":"workflow:abc","at":1,"finishedAt":2,"clientUserMessageId":"user"},
            "chatgptNativeDeliveries":{"workflow:abc":{"turnId":"turn","status":"accepted","channel":"sdk","clientUserMessageId":"user"}},
            "messages":[{"id":"user","role":"user","body":"Review","ts":1,"workflowDispatchId":"abc",
                "chatgptNativeThreadId":"thread","chatgptNativeTurnId":"turn"}]
        });
        let session = serde_json::from_value(value.clone()).unwrap();
        let (outcome, rollout, turn) = ended_review_receipt(&session, "abc").unwrap();
        assert_eq!(outcome, "interrupted");
        assert!(ended_review_receipt(&session, "earlier").is_none());
        for (pointer, bad) in [
            ("/chatgptNativeReceipt/localStopped", json!(true)),
            ("/chatgptNativeDeliveries/workflow:abc/status", json!("unknown")),
            ("/messages/0/chatgptNativeTurnId", json!("unrelated")),
            ("/chatgptNativeState", json!("running")),
        ] {
            let mut changed = value.clone();
            if pointer.ends_with("/localStopped") {
                changed["chatgptNativeReceipt"]["localStopped"] = bad;
            } else {
                *changed.pointer_mut(pointer).unwrap() = bad;
            }
            assert!(ended_review_receipt(&serde_json::from_value(changed).unwrap(), "abc").is_none(), "{pointer}");
        }
        let aborted = |id: &str| json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":id}}).to_string();
        std::fs::write(&rollout, aborted("old")).unwrap();
        assert!(!rollout_confirms_review_abort(&rollout, &turn));
        std::fs::write(&rollout, aborted(&turn)).unwrap();
        assert!(rollout_confirms_review_abort(&rollout, &turn));
        std::fs::remove_file(rollout).unwrap();
    }

    #[test]
    fn pristine_owner_proof_rejects_any_prior_delivery_or_different_thread() {
        let row: crate::store::Session = serde_json::from_value(json!({
            "id":"review", "title":"Review", "chatgptTransport":"silent", "chatgptWorkflowReview":true,
            "chatgptNativeConnection":"owned", "chatgptNativeState":"idle", "chatgptThreadId":"thread-a",
            "chatgptReviewEvidenceThreadId":"thread-a"
        })).unwrap();
        assert!(pristine_review_owner(&row));
        for (key, value) in [
            ("chatgptNativeReceipt", json!({"status":"unknown"})),
            ("chatgptNativeDeliveries", json!({"workflow:dispatch":{"status":"sending"}})),
            ("chatgptNativeDeliveries", Value::Null),
            ("chatgptNativeTurnId", json!("turn")),
            ("chatgptNativeState", json!("running")),
            ("chatgptReviewEvidenceThreadId", json!("another-thread")),
            ("chatgptWorkflowReview", json!(false)),
            ("chatgptNativeConnection", json!("sharedOwner")),
        ] {
            let mut changed = row.clone();
            changed.extra.insert(key.into(), value);
            assert!(!pristine_review_owner(&changed), "{key}");
        }
    }
}

fn review_preflight_not_sent(store: &crate::store::Store, run: &WorkflowRun, a: &StepAttempt, reason: &str) -> bool {
    if reason != crate::platforms::chatgpt_native::REVIEW_INVENTORY_UNCONFIRMED
        || a.status != AttemptStatus::Dispatching || a.turn_id.is_some()
        || !matches!(a.outbox, OutboxStatus::Unknown | OutboxStatus::Dispatching)
        || run.current_step != a.step_index || run.active_attempt() != Some(a)
    {
        return false;
    }
    let Some(step) = run.definition.steps.get(a.step_index) else { return false };
    step.role == Role::Review && step.target.engine == "chatgpt"
        && run.sessions.get(&step.id) == Some(&a.session_id)
        && store.read(|data| data.sessions.sessions.iter()
            .find(|row| row.id == a.session_id).is_some_and(pristine_review_owner))
}

/// A locally synthesized interruption can be recorded if the interrupt RPC
/// times out. Require the exact SDK turn's terminal event in the bound rollout.
fn rollout_confirms_review_abort(path: &Path, turn: &str) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let Ok(metadata) = file.metadata() else { return false };
    const TAIL: u64 = 256 * 1024;
    let start = metadata.len().saturating_sub(TAIL);
    if file.seek(SeekFrom::Start(start)).is_err() { return false; }
    let mut bytes = Vec::new();
    if file.take(TAIL).read_to_end(&mut bytes).is_err() { return false; }
    bytes.split(|c| *c == b'\n').skip(usize::from(start != 0)).filter_map(|line| {
        serde_json::from_slice::<Value>(line).ok()
    }).any(|record| {
        let event = &record["payload"];
        record["type"] == "event_msg" && event["turn_id"] == turn
            && matches!(event["type"].as_str(), Some("task_aborted" | "turn_aborted"))
    })
}

fn ended_review_receipt(session: &crate::store::Session, dispatch: &str) -> Option<(&'static str, std::path::PathBuf, String)> {
    let meta = &session.extra;
    let thread = meta.get("chatgptThreadId")?.as_str().filter(|id| !id.is_empty())?;
    let receipt = meta.get("chatgptNativeReceipt")?;
    let turn = receipt["turnId"].as_str().filter(|id| !id.is_empty())?;
    let delivery = format!("workflow:{dispatch}");
    let ledger = meta.get("chatgptNativeDeliveries")?.get(&delivery)?;
    let user = session.messages.iter().rev().find(|m| m.role == "user")?;
    if meta.get("chatgptTransport")? != "silent" || meta.get("chatgptWorkflowReview")? != true
        || meta.get("chatgptNativeConnection")? != "owned" || meta.get("chatgptNativeTurnId")? != turn
        || !matches!(meta.get("chatgptNativeState")?.as_str(), Some("idle" | "failed" | "interrupted"))
        || receipt["workflowDispatchId"] != dispatch || receipt["deliveryId"] != delivery
        || receipt["finishedAt"].as_i64()? < receipt["at"].as_i64()? || receipt["localStopped"] == true
        || ledger["status"] != "accepted" || ledger["channel"] != "sdk" || ledger["turnId"] != turn
        || ledger["clientUserMessageId"] != user.id || receipt["clientUserMessageId"] != user.id
        || user.extra.get("workflowDispatchId")? != dispatch || user.extra.get("chatgptNativeThreadId")? != thread
        || user.extra.get("chatgptNativeTurnId")? != turn
    {
        return None;
    }
    let path = std::path::PathBuf::from(meta.get("chatgptNativeRolloutPath")?.as_str()?);
    // The SDK binds its canonical rollout path to this specific thread.
    if !path.is_absolute() || !path.file_name()?.to_str()?.ends_with(&format!("-{thread}.jsonl")) { return None; }
    let outcome = match receipt["status"].as_str()? {
        "failed" if !receipt["error"].is_null() => "failed",
        "interrupted" => "interrupted",
        _ => return None,
    };
    Some((outcome, path, turn.to_owned()))
}

impl WorkflowAdapter for NativeAdapter<'_> {
    fn send(&self, a: &StepAttempt) -> DeliveryReceipt {
        let app = self.app;
        let store = app.state::<crate::store::Store>();
        let wait = app.state::<crate::wait::WaitState>();
        let bridge = app.state::<crate::autochat::LingerBridge>();
        let runtime = app.state::<Arc<Runtime>>();
        let lifecycle_revision = crate::platforms::chatgpt_lifecycle::revision(&store, &a.session_id);
        let binding = (|| -> Result<WorkflowRun> {
            let repo = app.state::<Repository>();
            let owner = repo
                .lease_owner(&a.session_id)?
                .ok_or("workflow_lease_lost")?;
            repo.run(&owner)
        })();
        let run = match binding { Ok(run) => run, Err(reason) => return DeliveryReceipt::Rejected { reason } };
        if run.status != RunStatus::Running {
            return DeliveryReceipt::Rejected { reason: "工作流已停止派发".into() };
        }
        if let Err(reason) = crate::platforms::chatgpt_lifecycle::guard_cached(&store, &a.session_id) {
            return DeliveryReceipt::Rejected { reason };
        }
        let step = &run.definition.steps[run.current_step];
        let question = super::context::transcript_question(&a.prompt, &a.dispatch_id)
            .map(|text| text.into_owned())
            .unwrap_or_else(|| step.instruction.clone());
        let _scope = Outgoing::enter(WorkflowDispatch {
            id: a.dispatch_id.clone(), question, requirement: run.requirement.clone(),
        });
        let _lifecycle = crate::platforms::chatgpt_lifecycle::SendRevision::enter(lifecycle_revision);
        if matches!(step.target.engine.as_str(), "cursor" | "grok-bot") {
            return super::desktop_clients::send(app, &run, a);
        }
        let settings = (|| -> Result<()> {
            let model = step.target.model.as_deref();
            let effort = step.target.effort.as_deref().unwrap_or("");
            if step.target.engine == "chatgpt" {
                let silent = crate::platforms::chatgpt_native::is_silent(&store,&a.session_id);
                if step.role == Role::Execute && !silent { return Err("chatgpt_execution_requires_silent".into()); }
                if silent {
                    if step.role == Role::Review {
                        crate::platforms::chatgpt_native::check_workflow_review_session(&store, &a.session_id)?;
                        if a.review_evidence.is_some() {
                            crate::platforms::chatgpt_native::check_workflow_review_evidence_session(&store, &a.session_id)?;
                        }
                    }
                    crate::platforms::chatgpt_native::preflight()?;
                } else { desktop_preflight()?; }
                if let Some(model) = model {
                    let tier = step.target.model_params.iter().find(|p| p.id == "serviceTier")
                        .map_or("", |p| p.value.as_str());
                    // An empty tier uses this model's default, even on a previously configured session.
                    let params = json!([{"id": "serviceTier", "value": tier}]);
                    if silent {
                        crate::platforms::chatgpt_native::set_model_options_deferred(
                            &store, &a.session_id, model, effort, Some(&params), true,
                        )?;
                    } else {
                        crate::platforms::chatgpt_desktop::set_model_options(
                            &store, &a.session_id, model, effort, Some(&params),
                        )?;
                    }
                }
            } else if step.target.engine == "antigravity" {
                if step.role == Role::Execute {
                    super::antigravity::verify_execution_project(&store, &a.session_id, run.run_workspace.as_deref().ok_or("workspace_required")?, true)?;
                }
                super::antigravity::preflight(
                    run.definition
                        .workspace
                        .as_deref()
                        .ok_or("antigravity_requires_open_native_project")?,
                )?;
                if let Some(model) = model {
                    // The submit path verifies this preference in the bound native conversation.
                    store.mutate_sessions(|data| {
                        if let Some(s) = data.sessions.iter_mut().find(|s| s.id == a.session_id) {
                            s.extra.insert("preferredModel".into(), json!(model));
                        }
                    })?;
                }
            } else if step.target.engine == "grok" {
                let cached = runtime
                    .grok_reviews
                    .lock()
                    .map_err(|e| e.to_string())?
                    .get(&a.session_id)
                    .cloned();
                let rt = if let Some(rt) = cached {
                    rt
                } else if step.role == Role::Review {
                    let rt = Arc::new(crate::platforms::grok::GrokRuntime::new());
                    rt.set_workflow_readonly();
                    rt.attach(app.clone(), wait.inner().clone());
                    runtime
                        .grok_reviews
                        .lock()
                        .map_err(|e| e.to_string())?
                        .insert(a.session_id.clone(), rt.clone());
                    rt
                } else {
                    crate::platforms::grok::global()
                };
                let acp = crate::platforms::grok::workflow_bind(&rt, &store, &a.session_id)?;
                rt.configure_workflow(
                    &acp,
                    model,
                    effort,
                    if step.role == Role::Review {
                        Some("plan")
                    } else {
                        step.target.mode.as_deref()
                    },
                )?;
                if let Some(model) = model {
                    store.mutate_sessions(|data| {
                        if let Some(s) = data.sessions.iter_mut().find(|s| s.id == a.session_id) {
                            s.extra.insert("preferredModel".into(), json!(model));
                            s.extra.insert("preferredEffort".into(), json!(effort));
                        }
                    })?;
                }
            } else if let Some(spec) = crate::platforms::acp_cli::spec_for_engine(&step.target.engine) {
                let cached = runtime
                    .reviews
                    .lock()
                    .map_err(|e| e.to_string())?
                    .get(&a.session_id)
                    .cloned();
                let rt = if let Some(rt) = cached {
                    rt
                } else if spec.engine == "kiro-ide" {
                    crate::platforms::acp_cli::runtime_for_session(spec, &store, &a.session_id)?
                } else if step.role == Role::Review {
                    let rt = Arc::new(crate::platforms::acp_cli::AcpCli::with_spec(spec));
                    rt.attach(app.clone(), wait.inner().clone());
                    runtime
                        .reviews
                        .lock()
                        .map_err(|e| e.to_string())?
                        .insert(a.session_id.clone(), rt.clone());
                    rt
                } else {
                    crate::platforms::acp_cli::runtime(spec)
                };
                let acp = crate::platforms::acp_cli::workflow_bind(&rt, &store, &a.session_id)?;
                if let Some(model) = model {
                    crate::platforms::acp_cli::configure_workflow_model(
                        &rt, &store, &a.session_id, &acp, model, effort, &step.target.model_params,
                    )?;
                }
                if step.role == Role::Review && uses_review_snapshot(&step.target.engine) {
                    crate::platforms::acp_cli::set_bound_mode(&rt, &acp, "plan")?;
                } else if let Some(mode) = &step.target.mode {
                    crate::platforms::acp_cli::set_bound_mode(&rt, &acp, mode)?;
                }
            }
            Ok(())
        })();
        if let Err(reason) = settings {
            return DeliveryReceipt::Rejected { reason };
        }
        let antigravity = crate::commands::session_is_antigravity(&store, &a.session_id);
        let result = if antigravity {
            crate::platforms::antigravity_desktop::submit_with_delivery(
                &store, &wait, &a.session_id, a.prompt.clone(), vec![], Some(a.antigravity_delivery_id()),
            )
        } else if crate::platforms::chatgpt_native::is_silent(&store, &a.session_id) {
            // Silent MCP replies share the same delivery ledger as new turns.
            // Preserve the outgoing scope so the actor captures this dispatch.
            crate::platforms::chatgpt_native::submit(
                &store,
                &wait,
                &a.session_id,
                a.prompt.clone(),
                vec![],
            )
        } else if !wait.pending_request_ids(&a.session_id).is_empty()
            && (step.target.engine != "chatgpt"
                || !crate::platforms::chatgpt_desktop::has_pending_model_options(&store, &a.session_id))
        {
            crate::commands::resolve_and_append(
                &store,
                &wait,
                &a.session_id,
                a.prompt.clone(),
                vec![],
            )
        } else if let Some(rt) = runtime
            .reviews
            .lock()
            .ok()
            .and_then(|m| m.get(&a.session_id).cloned())
        {
            crate::platforms::acp_cli::submit(
                &rt,
                &store,
                &wait,
                &a.session_id,
                a.prompt.clone(),
                vec![],
            )
        } else if let Some(rt) = runtime
            .grok_reviews
            .lock()
            .ok()
            .and_then(|m| m.get(&a.session_id).cloned())
        {
            crate::platforms::grok::submit(
                &rt,
                &store,
                &wait,
                &a.session_id,
                a.prompt.clone(),
                vec![],
            )
        } else {
            crate::commands::resolve_or_resume_and_append(
                &store,
                &wait,
                &bridge,
                &a.session_id,
                a.prompt.clone(),
                vec![],
            )
        };
        match result {
            Ok(Value::Bool(false)) => DeliveryReceipt::Busy,
            Ok(value) if value["deliveryUnknown"] == true => DeliveryReceipt::Unknown {
                reason: value["error"].as_str().unwrap_or("原提交结果待核对").to_owned(),
            },
            Ok(_) => {
                if antigravity {
                    if let Err(reason) =
                        super::antigravity::observe_accepted(app, &a.session_id, &a.dispatch_id, false)
                    {
                        // The send is already durable. Tick can recover observation.
                        eprintln!("[workflow] Antigravity observer will be restored: {reason}");
                    }
                }
                DeliveryReceipt::Accepted {
                    turn_id: a.dispatch_id.clone(),
                }
            }
            Err(reason) if crate::platforms::chatgpt_lifecycle::blocked(&reason)
                || antigravity && crate::platforms::antigravity_desktop::delivery_status(
                    &store, &wait, &a.session_id, a.antigravity_delivery_id(),
                ).is_some_and(|status| status["deliveryRejected"] == true)
                || review_preflight_not_sent(&store, &run, a, &reason) => {
                DeliveryReceipt::Rejected { reason }
            }
            Err(reason) => {
                // Current transports can fail after writing to the native client.
                // Never classify an arbitrary exception as proof of non-delivery.
                DeliveryReceipt::Unknown { reason }
            }
        }
    }
    fn reconcile(&self, a: &StepAttempt) -> DeliveryObservation {
        let store = self.app.state::<crate::store::Store>();
        if crate::commands::session_is_antigravity(&store, &a.session_id) {
            let wait = self.app.state::<crate::wait::WaitState>();
            let receipt = crate::platforms::antigravity_desktop::delivery_status(
                &store, &wait, &a.session_id, a.antigravity_delivery_id(),
            );
            if receipt.as_ref().is_some_and(|receipt| receipt["deliveryRejected"] == true) {
                return DeliveryObservation::NotSent;
            }
            // Native transcript + lifecycle state remain available after our
            // observer thread dies. Never resend to discover delivery.
            let accepted = receipt.as_ref().is_some_and(|receipt| receipt["accepted"] == true);
            if let Ok(observation) = super::antigravity::reconcile(self.app, a, accepted) {
                if observation != DeliveryObservation::Unknown {
                    return observation;
                }
            }
            if receipt.is_some() && !accepted || crate::platforms::antigravity_desktop::has_unconfirmed_mcp_turn(
                &store, &a.session_id, a.antigravity_delivery_id(), &a.dispatch_id,
            ) {
                return DeliveryObservation::Unknown;
            }
        }
        let repo = self.app.state::<Repository>();
        let Ok(matching) = repo.native_events_for_attempt(&a.dispatch_id, &a.session_id) else {
            return DeliveryObservation::Unknown;
        };
        if matching.iter().any(|(_, _, e)| e.kind.completion_candidate()) {
            return DeliveryObservation::Accepted { turn_id: a.dispatch_id.clone() };
        }
        if matching.is_empty() {
            let store = self.app.state::<crate::store::Store>();
            if let Ok(Some(owner)) = repo.lease_owner(&a.session_id) {
                if let Ok(run) = repo.run(&owner) {
                    if run.status == RunStatus::NeedsReconcile && run.reason.as_deref()
                        .is_some_and(|reason| review_preflight_not_sent(&store, &run, a, reason))
                    {
                        return DeliveryObservation::NotSent;
                    }
                    if run.status == RunStatus::NeedsReconcile && run.active_attempt() == Some(a)
                        && run.current_step == a.step_index && a.outbox == OutboxStatus::Accepted
                        && run.definition.steps.get(a.step_index).is_some_and(|step| step.role == Role::Review
                            && step.target.engine == "chatgpt" && run.sessions.get(&step.id) == Some(&a.session_id))
                    {
                        let proof = store.read(|data| data.sessions.sessions.iter().find(|s| s.id == a.session_id)
                            .and_then(|s| ended_review_receipt(s, &a.dispatch_id)));
                        if let Some((outcome, path, turn)) = proof {
                            if outcome == "failed" || rollout_confirms_review_abort(&path, &turn) {
                                return DeliveryObservation::ReviewEnded { dispatch_id: a.dispatch_id.clone(), outcome };
                            }
                        }
                    }
                }
            }
        }
        DeliveryObservation::Unknown
    }
    fn cancel(&self, a: &StepAttempt) -> bool {
        let runtime = self.app.state::<Arc<Runtime>>();
        let Some(claim) = runtime
            .stop_requested
            .claim(&a.dispatch_id, crate::store::now_ms())
        else {
            return false;
        };
        let wait = self.app.state::<crate::wait::WaitState>();
        let bridge = self.app.state::<crate::autochat::LingerBridge>();
        let store = self.app.state::<crate::store::Store>();
        let result = if crate::commands::session_is_antigravity(&store, &a.session_id) {
            let repo = self.app.state::<Repository>();
            let request = repo.lease_owner(&a.session_id).ok().flatten()
                .and_then(|run| repo.latest_stop_request(&run, &a.dispatch_id).ok().flatten());
            crate::platforms::antigravity_desktop::stop_workflow(
                &store, &wait, &a.session_id, a.antigravity_delivery_id(), &a.dispatch_id, request,
            )
        } else if crate::cursor_identity::looks_like_composer_id(&a.session_id)
            || crate::platforms::is_grok_bot_id(&a.session_id) {
            super::desktop_clients::stop(self.app, a)
        } else if let Some(rt) = runtime
            .reviews
            .lock()
            .ok()
            .and_then(|m| m.get(&a.session_id).cloned())
        {
            crate::platforms::acp_cli::stop_session(&rt, &wait, &a.session_id)
        } else if let Some(rt) = runtime
            .grok_reviews
            .lock()
            .ok()
            .and_then(|m| m.get(&a.session_id).cloned())
        {
            crate::platforms::grok::stop_grok(&rt, &wait, &a.session_id)
        } else {
            crate::autochat::stop_session(&wait, &bridge, &a.session_id)
        };
        claim.complete(result.is_ok(), crate::store::now_ms());
        match result {
            Ok(receipt) => receipt["stopOutcome"] == "ended",
            Err(error) => {
                eprintln!("[workflow] stop requires verification: {error}");
                false
            }
        }
    }
}

fn tick(app: &AppHandle, writer_retries: &mut HashMap<String, WriterRetry>) -> Result<()> {
    let repo = app.state::<Repository>();
    let runtime = app.state::<Arc<Runtime>>();
    let inbox = repo.scheduler_native_events()?;
    reconcile_common_writers(app, &runtime, writer_retries)?;
    for run in repo.runs()? {
        let events = repo.events(
            &run.id,
            *runtime
                .emitted
                .lock()
                .map_err(|e| e.to_string())?
                .get(&run.id)
                .unwrap_or(&0),
        )?;
        if !events.is_empty() {
            crate::bridge::request_state_push();
        }
        for event in events {
            let _ = app.emit("workflow:event", &event);
            runtime
                .emitted
                .lock()
                .map_err(|e| e.to_string())?
                .insert(run.id.clone(), event.seq);
        }
        if run.status.terminal() {
            continue;
        }
        if crate::session_autonomy_runtime::external_claim("legacy-workflows").is_err(){continue;}
        // Idempotently reattach accepted/uncertain native desktop turns, including
        // those that completed while Linger was not running.
        super::antigravity::restore(app, &run)?;
        if run.status == RunStatus::Running {
            if let Some(attempt) = run
                .active_attempt()
                .filter(|a| a.status == AttemptStatus::Running)
            {
                let store = app.state::<crate::store::Store>();
                let allow_missing = can_restore_antigravity_input(&store, &run, attempt);
                if local_dispatch_conflicts(&store, attempt, allow_missing) {
                    native(
                        &attempt.session_id,
                        Some(&attempt.dispatch_id),
                        EvidenceKind::UserIntervention,
                        "检测到原客户端的人工输入",
                    );
                }
            }
        }
        if run.definition.limits.step_timeout_ms.is_some() || run.definition.limits.run_timeout_ms.is_some() {
            let _ = engine::check_timeout(&repo, &run.id, run.revision, crate::store::now_ms());
        }
        let pending = inbox.iter().find(|(_, id, _)| id == &run.id).cloned();
        let current = repo.run(&run.id)?;
        let ready = current.status == RunStatus::Stopping
            || pending.is_some()
                && !current
                    .reason
                    .as_deref()
                    .is_some_and(|r| r.starts_with("runtime_error:"))
            || current.status == RunStatus::Running
                && current.active_attempt().is_some_and(|a| {
                    a.outbox == OutboxStatus::Pending && a.not_before <= crate::store::now_ms()
                });
        if !ready
            || !runtime
                .workers
                .lock()
                .map_err(|e| e.to_string())?
                .insert(run.id.clone())
        {
            continue;
        }
        let app = app.clone();
        let run_id = run.id.clone();
        let rt = runtime.inner().clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                work(&app, &run_id, pending)
            }))
            .unwrap_or_else(|_| Err("workflow_worker_panicked".into()));
            if let Err(error) = result {
                eprintln!("[workflow] run {run_id}: {error}");
                let repo = app.state::<Repository>();
                if error != "workflow_revision_conflict" {
                    if let Ok(r) = repo.run(&run_id) {
                        if !r.status.terminal() {
                            let _ = repo.update(
                                &run_id,
                                r.revision,
                                "runtime_error",
                                crate::store::now_ms(),
                                |r| {
                                    r.status = if r.status == RunStatus::Stopping {
                                        RunStatus::Stopping
                                    } else if r.has_in_flight() {
                                        RunStatus::NeedsReconcile
                                    } else {
                                        RunStatus::NeedsInput
                                    };
                                    r.reason = Some(format!("runtime_error:{error}"));
                                    Ok(true)
                                },
                            );
                        }
                    }
                }
            }
            if let Ok(mut workers) = rt.workers.lock() {
                workers.remove(&run_id);
            }
        });
    }
    Ok(())
}
fn load_workspace(repo: &Repository, run: &WorkflowRun) -> Result<Option<Workspace>> {
    if let Some(review) = run.review_directory() {
        let directory = review.parent().ok_or("review_workspace_missing")?;
        return Workspace::load(directory)?.bind_run_checkout(
            run.run_workspace.as_deref(), run.definition.branch.as_deref()
        ).map(Some);
    }
    repo.meta(&format!("workspace:{}", run.id))?
        .map(|v| serde_json::from_value::<Workspace>(v).map_err(|e| e.to_string()))
        .transpose()
}

fn execution_checks(
    workspace: &Workspace, run: &WorkflowRun, attempt: &StepAttempt, snapshot: &str,
    stop: impl Fn() -> bool,
) -> Result<Value> {
    let mut checks = super::verification::run(
        &workspace.execution(), snapshot, &run.definition.verification_commands,
        run.definition.limits.remaining_ms(run.timing_started_at(), attempt.started_at, crate::store::now_ms())
            .map(Duration::from_millis),
        stop,
    )?;
    match super::executor_report::read(workspace, &attempt.dispatch_id, snapshot) {
        Ok(Some(report)) => checks["executorReport"] = report,
        Ok(None) => {}
        Err(error) => checks["executorReportError"] = json!(error),
    }
    Ok(checks)
}

/// Format-only corrections reuse the original dispatch's frozen evidence,
/// even when its answer never became the accepted run result.
pub(super) fn correction_execution_bundle(
    repo: &Repository, run: &WorkflowRun, attempt: &StepAttempt, snapshot: &str,
) -> Result<Value> {
    let original = run.attempts.iter().rev().nth(1)
        .filter(|original| original.step_index == attempt.step_index && original.format_corrections == 0)
        .ok_or("correction_snapshot_missing")?;
    if let Some(bundle) = repo.meta(&format!("snapshot:{}", original.dispatch_id))? {
        if bundle["snapshot"].as_str() != Some(snapshot) {
            return Err("verification_snapshot_mismatch".into());
        }
        return Ok(bundle);
    }
    // Legacy hosts could have recorded the first checks directly on the run.
    if run.verification["snapshotId"].as_str() == Some(snapshot) {
        return Ok(json!({"snapshot":snapshot,"diff":run.code_diff,"checks":run.verification}));
    }
    Err("correction_verification_missing".into())
}

/// Attach a late report to a settled run. Already-issued prompts and verdicts
/// remain historical records. A subsequent Review will receive the supplement.
pub fn attach_saved_verification(repo: &Repository, id: &str) -> Result<WorkflowRun> {
    let run = repo.run(id)?;
    if !matches!(run.status, RunStatus::NeedsInput | RunStatus::Stopped | RunStatus::Failed | RunStatus::Succeeded)
        || run.has_in_flight()
    {
        return Err("verification_run_has_not_settled".into());
    }
    let snapshot = run.code_snapshot_id.as_deref().ok_or("review_snapshot_missing")?;
    if run.verification["snapshotId"].as_str() != Some(snapshot) {
        return Err("verification_snapshot_mismatch".into());
    }
    let artifact = run.artifacts.iter().rev().find(|a| {
        a.code_snapshot_id.as_deref() == Some(snapshot) && run.outputs.get(&a.step_id) == Some(&a.id)
            && run.definition.steps.iter().any(|step| step.id == a.step_id && step.role == Role::Execute)
    }).ok_or("verification_writer_missing")?;
    let mut attempts = run.attempts.iter().rev();
    let attempt = attempts.find(|a| a.dispatch_id == artifact.dispatch_id && a.status == AttemptStatus::Succeeded
        && a.artifact_id.as_ref() == Some(&artifact.id)).ok_or("verification_writer_missing")?;
    let writer = if attempt.format_corrections == 0 {
        attempt
    } else {
        attempts.next().filter(|previous| {
            previous.step_index == attempt.step_index && previous.format_corrections == 0
                && attempt.correction_snapshot_id.as_deref() == Some(snapshot)
                && previous.artifact_id.as_ref().is_some_and(|id| run.artifacts.iter()
                    .any(|a| &a.id == id && a.dispatch_id == previous.dispatch_id
                        && a.code_snapshot_id.as_deref() == Some(snapshot)))
        }).ok_or("verification_writer_missing")?
    };
    let workspace = load_workspace(repo, &run)?.ok_or("review_workspace_missing")?;
    if let Some(existing) = run.verification.get("executorReport") {
        if existing["snapshotId"].as_str() != Some(snapshot) || existing["dispatchId"] != writer.dispatch_id {
            return Err("verification_snapshot_mismatch".into());
        }
        super::executor_report::ensure_archive(&workspace, &writer.dispatch_id, snapshot, existing)?;
        return Ok(run);
    }
    let report = super::executor_report::read(&workspace, &writer.dispatch_id, snapshot)?
        .ok_or("executor_report_missing")?;
    repo.attach_snapshot_report(&run, &attempt.dispatch_id, report, crate::store::now_ms())
}
fn review_requires_current_source(step: &StepDefinition, store: &crate::store::Store, session: &str) -> bool {
    evidence_review(step) && !(step.target.engine == "chatgpt"
        && crate::platforms::chatgpt_native::check_workflow_review_session(store, session).is_ok())
}

#[cfg(test)]
#[test]
fn only_dedicated_silent_evidence_reviews_can_use_a_superseded_tree() {
    let root = std::env::temp_dir().join(crate::store::gen_id("linger-review-source-test-"));
    let store = crate::store::Store::load(root.clone());
    let path = root.to_str().unwrap();
    let session = crate::platforms::chatgpt_native::create_workflow_review_session(&store, path).unwrap();
    let session = session["sessionId"].as_str().unwrap();
    let mut step = default_template().steps.pop().unwrap();
    step.target.engine = "chatgpt".into();
    step.target.transport = Some("silent".into());
    assert!(!review_requires_current_source(&step, &store, session));
    assert!(review_requires_current_source(&step, &store, "chatgpt-ordinary"));
    step.target.engine = "cursor".into();
    assert!(review_requires_current_source(&step, &store, session));
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

pub(super) fn prepare_execution_dispatch(repo: &Repository, run: &WorkflowRun, ws: &Workspace, now: i64) -> Result<u64> {
    let Some(review) = run.pending_repair_review() else {
        ws.ensure_branch()?;
        return Ok(run.revision);
    };
    let snapshot = review.code_snapshot_id.as_deref().ok_or("review_snapshot_missing")?;
    if Some(snapshot) != run.code_snapshot_id.as_deref()
        && !run.manual_review.as_ref().and_then(|m| m.repair.as_ref()).is_some_and(|repair| repair.source_review == review.id) {
        return Err("review_snapshot_stale".into());
    }
    let tree = ws.repair_source_tree(snapshot)?;
    let attempt = run.active_attempt().ok_or("attempt_missing")?;
    if attempt.repair_source_tree == tree {
        return Ok(run.revision);
    }
    if super::context::hash(&attempt.prompt) != attempt.prompt_hash {
        return Err("prompt_hash_mismatch".into());
    }
    // Only the pending delivery is updated. The prior review, its evidence
    // and the configured repair budget remain tied to the original snapshot.
    let prepared = repo.update(&run.id, run.revision, "repair_source_reconciled", now, |r| {
        r.attempts.last_mut().ok_or("attempt_missing")?.repair_source_tree = tree;
        refresh_pending_prompt(r)?;
        Ok(true)
    })?;
    Ok(prepared.revision)
}

fn manual_review_workspace(repo: &Repository, run: &WorkflowRun) -> Result<Workspace> {
    let workspace = load_workspace(repo, run)?.ok_or("review_workspace_missing")?;
    let original = run.run_workspace.as_deref().ok_or("review_workspace_missing")?;
    if !same_file::is_same_file(original, workspace.execution()).unwrap_or(false) {
        return Err("workflow_manual_review_workspace_changed".into());
    }
    workspace.ensure_branch()?;
    Ok(workspace)
}

pub(super) fn prepare_manual_review_snapshot(repo: &Repository, run: &WorkflowRun) -> Result<WorkflowRun> {
    let workspace = manual_review_workspace(repo, run)?;
    let snapshot = workspace.checkpoint("Linger manual repair review snapshot")?;
    let mut verifying = run.active_attempt().ok_or("attempt_missing")?.clone();
    verifying.started_at = Some(run.timing_started_at());
    let checks = execution_checks(&workspace, run, &verifying, &snapshot, || {
        repo.run(&run.id).map_or(true, |latest| latest.status == RunStatus::Stopping)
    })?;
    if !workspace.snapshot_is_current(&snapshot)? {
        return Err("verification_changed_snapshot_requires_reconciliation".into());
    }
    let diff = workspace.diff(&snapshot)?;
    repo.update(&run.id, run.revision, "manual_review_snapshot_prepared", crate::store::now_ms(), |current| {
        if current.status != RunStatus::Running || !current.manual_review_snapshot_pending() {
            return Err("workflow_revision_conflict".into());
        }
        current.code_snapshot_id = Some(snapshot);
        current.code_diff = diff;
        current.verification = checks;
        current.manual_review.as_mut().unwrap().snapshot_pending = false;
        current.reason = None;
        refresh_pending_prompt(current)?;
        Ok(true)
    })
}

fn work(app: &AppHandle, id: &str, pending: Option<(String, String, ClientEvent)>) -> Result<()> {
    let repo = app.state::<Repository>();
    let mut run = repo.run(id)?;
    if run.status.terminal() {
        return Ok(());
    }
    crate::session_autonomy_runtime::external_claim("legacy-workflows")?;
    let adapter = NativeAdapter { app };
    if let Some((inbox, _, mut event)) = pending {
        if let Some(active) = run
            .active_attempt()
            .filter(|a| a.dispatch_id == event.dispatch_id && a.session_id == event.session_id && !run.status.terminal())
        {
            let step = &run.definition.steps[run.current_step];
            if step.target.engine == "antigravity" && event.kind.completion_candidate() {
                let store = app.state::<crate::store::Store>();
                let allow_missing = can_restore_antigravity_input(&store, &run, active);
                if local_dispatch_conflicts(&store, active, allow_missing) {
                    event.kind = EvidenceKind::UserIntervention;
                    event.body = "原客户端出现人工输入，需要核对当前步骤".into();
                }
            }
            if let Some(ws) = load_workspace(&repo, &run)? {
                if run.status != RunStatus::Stopping
                    && (event.kind.completion_candidate() || step.role == Role::Review && event.page_interrupted())
                {
                    if step.role == Role::Execute {
                        ws.ensure_branch()?;
                        if step.target.engine == "antigravity" {
                            super::antigravity::verify_execution_project(&app.state::<crate::store::Store>(), &event.session_id, &super::workspace::display_path(&ws.execution()), false)?;
                        }
                        if step.target.engine == "cursor" {
                            super::desktop_clients::cursor_status(&app.state::<crate::autochat::LingerBridge>(), &event.session_id,
                                Some(&super::workspace::display_path(&ws.execution())))?;
                        }
                        let key = format!("snapshot:{}", event.dispatch_id);
                        let bundle = if let Some(existing) = repo.meta(&key)? {
                            existing
                        } else {
                            let value = if active.format_corrections > 0 {
                                let snapshot = active.correction_snapshot_id.as_deref().ok_or("correction_snapshot_missing")?;
                                correction_execution_bundle(&repo, &run, active, snapshot)?
                            } else {
                                let snapshot = ws.checkpoint("Linger execution snapshot")?;
                                let checks = execution_checks(&ws, &run, active, &snapshot, || {
                                    repo.run(id)
                                        .map(|r| r.status == RunStatus::Stopping)
                                        .unwrap_or(true)
                                })?;
                                json!({"snapshot":snapshot,"diff":ws.diff(&snapshot)?,"checks":checks})
                            };
                            let snapshot = value["snapshot"].as_str().ok_or("verification_snapshot_mismatch")?;
                            if !ws.snapshot_is_current(snapshot)? {
                                return Err(
                                    "verification_changed_snapshot_requires_reconciliation".into(),
                                );
                            }
                            repo.put_meta(&key, &value)?;
                            value
                        };
                        event.code_snapshot_id = bundle["snapshot"].as_str().map(str::to_string);
                        event.code_diff = bundle["diff"].as_str().map(str::to_string);
                        event.verification = Some(bundle["checks"].clone());
                        if bundle["checks"]["status"] == "failed" {
                            event.body=format!("Verification failed. Evidence: {}\n```linger-workflow-result\n{}\n```",bundle["checks"],json!({"version":1,"dispatchId":event.dispatch_id,"status":"failed","summary":"验证失败，已保留实际日志，请处理后重试","review":null}));
                        }
                    } else if step.role == Role::Review {
                        let expected = repo
                            .meta(&format!("review-hash:{}", event.dispatch_id))?
                            .and_then(|v| v.as_str().map(str::to_owned))
                            .ok_or("review_baseline_hash_missing")?;
                        if ws.review_hash()? != expected {
                            return Err("review_modified_snapshot".into());
                        }
                        if review_requires_current_source(step, &app.state::<crate::store::Store>(), &active.session_id) {
                            let snapshot = run.code_snapshot_id.as_deref().ok_or("review_snapshot_missing")?;
                            if !ws.snapshot_is_current(snapshot)? {
                                return Err("review_development_workspace_changed".into());
                            }
                        }
                        event.code_snapshot_id = run.code_snapshot_id.clone();
                    }
                }
            }
            engine::observe(&repo, id, &event, crate::store::now_ms())?;
        }
        repo.ack_native(&inbox)?;
        return Ok(());
    }
    if run.status == RunStatus::Stopping {
        if run.active_attempt().is_some_and(|a| {
            if a.outbox != OutboxStatus::Unknown || run.definition.steps[a.step_index].target.engine != "antigravity" {
                return false;
            }
            let store = app.state::<crate::store::Store>();
            let delivery = a.antigravity_delivery_id();
            crate::platforms::antigravity_desktop::has_delivery(&store, &a.session_id, delivery)
                || crate::platforms::antigravity_desktop::has_workflow_turn(&store, &a.session_id, delivery, &a.dispatch_id)
        }) {
            // A restarted workflow may have recovered the native turn before
            // the original send receipt reached its outbox.
            engine::reconcile(&repo, id, run.revision, &adapter, crate::store::now_ms())?;
        }
        engine::cancel(&repo, id, &adapter, crate::store::now_ms())?;
        return Ok(());
    }
    if run.status != RunStatus::Running {
        return Ok(());
    }
    if run.manual_review_snapshot_pending() {
        let wait = app.state::<crate::wait::WaitState>();
        let store = app.state::<crate::store::Store>();
        let account = crate::platforms::grok_bot::cached_signed_in_account();
        let writers = run.writer_sessions_with_aliases(|id| {
            crate::session_list::resolve_workflow_session(&store, id, account.as_deref())
        });
        if writers.iter().any(|id| wait.is_replying(id)) {
            return Err("workflow_manual_review_writer_busy".into());
        }
        run = match prepare_manual_review_snapshot(&repo, &run) {
            Ok(prepared) => prepared,
            Err(_) if repo.run(id)?.status == RunStatus::Stopping => {
                engine::cancel(&repo, id, &adapter, crate::store::now_ms())?;
                return Ok(());
            }
            Err(error) => return Err(error),
        };
    }
    let attempt = run.active_attempt().ok_or("attempt_missing")?;
    let step = &run.definition.steps[run.current_step];
    let mut revision = run.revision;
    if step.role == Role::Execute {
        if let Some(ws) = load_workspace(&repo, &run)? {
            revision = prepare_execution_dispatch(&repo, &run, &ws, crate::store::now_ms())?;
        }
    }
    if run.definition.steps[run.current_step].role == Role::Review {
        let ws = load_workspace(&repo, &run)?.ok_or("review_workspace_missing")?;
        let snapshot = run.code_snapshot_id.as_deref().ok_or("review_snapshot_missing")?;
        let key = format!("review-hash:{}", attempt.dispatch_id);
        if let Some(expected) = repo.meta(&key)? {
            if expected != json!(ws.review_hash()?) {
                return Err("review_modified_snapshot".into());
            }
        } else {
            ws.review_checkout(snapshot)?;
            if let Some(evidence) = attempt.review_evidence.as_ref().filter(|evidence| {
                evidence.mode == ReviewEvidenceMode::SnapshotFiles && attempt.format_corrections == 0
            }) {
                review_evidence::write_snapshot_files(&ws, &run, &attempt.dispatch_id, evidence)?;
            }
            repo.put_meta(&key, &json!(ws.review_hash()?))?;
        }
        if review_requires_current_source(step, &app.state::<crate::store::Store>(), &attempt.session_id)
            && !ws.snapshot_is_current(snapshot)? {
            return Err("review_development_workspace_changed".into());
        }
    }
    engine::dispatch(&repo, id, revision, &adapter, crate::store::now_ms())?;
    Ok(())
}

pub(super) fn interrupted_dedicated_review(run: &WorkflowRun) -> Option<&StepDefinition> {
    let step = run.definition.steps.get(run.current_step)?;
    let attempt = run.active_attempt()?;
    (run.status == RunStatus::NeedsInput
        && matches!(run.reason.as_deref(), Some("client_turn_failed:review_interrupted" | "client_turn_failed:review_failed"))
        && step.role == Role::Review && step.target.engine == "chatgpt"
        && step.target.transport.as_deref() == Some("silent") && step.target.session_id.is_none()
        && attempt.step_index == run.current_step && attempt.status == AttemptStatus::Failed
        && attempt.outbox == OutboxStatus::Accepted && attempt.turn_id.as_ref() == Some(&attempt.dispatch_id)
        && run.sessions.get(&step.id) == Some(&attempt.session_id)).then_some(step)
}

/// Queue the approved repair in the run's existing development checkout.
fn assign_repair_target(app: &AppHandle, id: &str, revision: u64, target: &str) -> Result<WorkflowRun> {
    let _preparation = PREPARATION.lock().map_err(|_| "workflow_preparation_lock")?;
    let repo = app.state::<Repository>();
    let run = repo.run(id)?;
    if run.revision != revision { return Err("workflow_revision_conflict".into()); }
    engine::validate_repair_target(&run, target, crate::store::now_ms())?;
    let ws = load_workspace(&repo, &run)?.ok_or("review_workspace_missing")?;
    ws.ensure_branch()?;
    engine::assign_repair_target(&repo, id, revision, target, crate::store::now_ms())
}

fn submit_manual_review(app: &AppHandle, id: &str, revision: u64, action: ManualReviewAction<'_>) -> Result<WorkflowRun> {
    let _preparation = PREPARATION.lock().map_err(|_| "workflow_preparation_lock")?;
    let repo = app.state::<Repository>();
    let run = repo.run(id)?;
    if run.revision != revision {
        let received = match action {
            ManualReviewAction::Evidence(text) => run.received_answer(revision, text),
            ManualReviewAction::Repair(request) => run.received_repair(revision, request),
            ManualReviewAction::Snapshot => false,
        };
        if received {
            return Ok(run);
        }
        return Err("workflow_revision_conflict".into());
    }
    let store = app.state::<crate::store::Store>();
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    let resolve = |id: &str| crate::session_list::resolve_workflow_session(&store, id, account.as_deref());
    let sessions = engine::manual_review_sessions(&run, action, resolve)?;
    if !repo.writers_attested(id)? { return Err("workflow_writers_not_confirmed".into()); }
    let wait = app.state::<crate::wait::WaitState>();
    if sessions.writers.iter().any(|id| wait.is_replying(id)) {
        return Err("workflow_manual_review_writer_busy".into());
    }
    let workspace = manual_review_workspace(&repo, &run)?;
    let mut step = run.definition.steps[run.manual_review_step()].clone();
    step.target.session_id = Some(sessions.reviewer.clone());
    let cwd = review_session_directory(&workspace, &step)?;
    let runtime = app.state::<Arc<Runtime>>();
    bind_step(app, &step, true, cwd, &store, &wait, &repo, &runtime, Some(id))?;
    if let Some((index, session)) = &sessions.executor {
        let mut executor = run.definition.steps[*index].clone();
        executor.target.session_id = Some(session.clone());
        bind_step(app, &executor, true, workspace.execution(), &store, &wait, &repo, &runtime, Some(id))?;
    }
    let mut preparation = claim_preparation(app, &repo)?;
    let updated = engine::submit_manual_review(&repo, id, revision, crate::store::now_ms(), action, sessions)?;
    preparation.rollback = false;
    crate::bridge::request_state_push();
    Ok(updated)
}

pub fn control(
    app: &AppHandle,
    run_id: &str,
    revision: u64,
    action: &str,
    text: Option<String>,
) -> Result<WorkflowRun> {
    let repo = app.state::<Repository>();
    let now = crate::store::now_ms();
    match action {
        "submit_manual_review" => submit_manual_review(app, run_id, revision, ManualReviewAction::Snapshot),
        "repair_and_review" => {
            let request = serde_json::from_str(text.as_deref().unwrap_or_default()).map_err(|_| "invalid_chat_repair_request")?;
            submit_manual_review(app, run_id, revision, ManualReviewAction::Repair(&request))
        }
        "finish_review_followup" => engine::finish_review_followup(&repo, run_id, revision, now),
        "assign_repair_target" => assign_repair_target(app, run_id, revision,
            text.as_deref().filter(|s| !s.is_empty()).ok_or("repair_target_required")?),
        "pause" => engine::pause(&repo, run_id, revision, now),
        "resume" => engine::resume(&repo, run_id, revision, now),
        "stop" | "takeover" => engine::stop(&repo, run_id, revision, now),
        "answer" | "retry" | "answer_review" => {
            let run = repo.run(run_id)?;
            let answer = if action == "answer_review" {
                text.filter(|t| !t.trim().is_empty()).ok_or("empty_answer")?
            } else {
                text.filter(|t| !t.trim().is_empty()).unwrap_or_else(|| {
                    "Retry the current step using the evidence and prior constraints.".into()
                })
            };
            if run.revision != revision {
                return if run.received_answer(revision, &answer) { Ok(run) } else { Err("workflow_revision_conflict".into()) };
            }
            if action == "answer_review" && run.status == RunStatus::Stopped {
                return submit_manual_review(app, run_id, revision, ManualReviewAction::Evidence(&answer));
            }
            if action == "answer_review" && (run.review_followup_closed || matches!(run.reason.as_deref(),
                Some("review_has_no_repair_target" | "rework_limit_reached"))) {
                return Err("workflow_not_awaiting_input".into());
            }
            let mut retry_revision = revision;
            if let Some(step) = interrupted_dedicated_review(&run).filter(|_| run.manual_review.is_none()) {
                // Only a reconciled terminal receipt authorizes rotation; a model
                // can write the same reason string in an ordinary failed result.
                let reconciled = repo.events(run_id, revision.saturating_sub(1))?
                    .iter().any(|event| event.revision == revision && event.kind == "reconciled");
                if reconciled {
                    if run.definition.limits.remaining_ms(run.timing_started_at(), None, now) == Some(0) {
                        return Err("run_timeout".into());
                    }
                    retry_revision = retarget(app, run_id, revision, &step.id, step.target.clone(), None)?.revision;
                }
            }
            let _preparation = if action == "answer_review" {
                Some(PREPARATION.lock().map_err(|_| "workflow_preparation_lock")?)
            } else { None };
            let session = if action == "answer_review" && retry_revision == revision && run.status == RunStatus::NeedsInput {
                let mut step = run.definition.steps.get(run.current_step).cloned().ok_or("no_step_to_retry")?;
                let bound = run.sessions.get(&step.id).ok_or("unresolved_session")?;
                let store = app.state::<crate::store::Store>();
                let account = crate::platforms::grok_bot::cached_signed_in_account();
                let current = crate::session_list::resolve_workflow_session(&store, bound, account.as_deref())?;
                if &current == bound { None } else {
                    let workspace = load_workspace(&repo, &run)?.ok_or("review_workspace_missing")?;
                    let cwd = if step.role == Role::Review { review_session_directory(&workspace, &step)? }
                        else { workspace.execution() };
                    step.target.session_id = Some(current.clone());
                    bind_step(app, &step, true, cwd, &store, &app.state::<crate::wait::WaitState>(),
                        &repo, &app.state::<Arc<Runtime>>(), Some(run_id))?;
                    Some(current)
                }
            } else { None };
            engine::answer_review_question(&repo, run_id, retry_revision, revision, answer, crate::store::now_ms(), session)
        }
        "reconcile" => engine::reconcile(&repo, run_id, revision, &NativeAdapter { app }, now),
        // This action is a human attestation after inspecting the original
        // client. It is separate from automatic cancellation acknowledgement.
        "confirm_writers_stopped" => repo.update_with_writer_check(
            run_id, revision, "user_confirmed_writers_settled", now, true, |_| Ok(false),
        ),
        "confirm_stopped" => engine::confirm_stopped(&repo, run_id, revision, now),
        _ => Err("unknown_workflow_control".into()),
    }
}

#[derive(Default)]
pub(super) struct WriterRetry {
    failed_checks: usize,
    next_check_at: i64,
}

/// Check ended runs separately. Releasing the shared writer claim still
/// requires every run and its host worker to have finished.
pub(super) fn reconcile_finished_writers(
    repo: &Repository,
    runs: &[WorkflowRun],
    workers: &HashSet<String>,
    retries: &mut HashMap<String, WriterRetry>,
    now: i64,
    mut verify: impl FnMut(&str) -> WriterCheck,
) -> Result<bool> {
    let mut release = !runs.is_empty();
    let worker_sessions: HashSet<&str> = runs.iter()
        .filter(|run| workers.contains(&run.id))
        .flat_map(|run| run.sessions.values().map(String::as_str)
            .chain(run.attempts.iter().map(|attempt| attempt.session_id.as_str())))
        .collect();
    let mut checked_sessions = HashMap::new();
    'runs: for run in runs {
        if !run.status.terminal() || run.has_in_flight() || workers.contains(&run.id) {
            release = false;
            continue;
        }
        let current = repo.writer_check(&run.id)?;
        if current == WriterCheck::Confirmed {
            retries.remove(&run.id);
            continue;
        }
        if retries.get(&run.id).is_some_and(|retry| retry.next_check_at > now) {
            release = false;
            continue;
        }
        let sessions = run.possible_writer_sessions();
        for session in &sessions {
            if worker_sessions.contains(session) || repo.lease_owner(session)?.is_some() {
                // The original session may now belong to another workflow.
                release = false;
                continue 'runs;
            }
        }
        let mut check = WriterCheck::Confirmed;
        for session in sessions {
            match *checked_sessions.entry(session).or_insert_with(|| verify(session)) {
                WriterCheck::Confirmed => {}
                WriterCheck::Checking => check = WriterCheck::Checking,
                WriterCheck::NeedsConfirmation => {
                    check = WriterCheck::NeedsConfirmation;
                    break;
                }
            }
        }
        if check == WriterCheck::Confirmed {
            repo.update_with_writer_check(
                &run.id, run.revision, "writers_settled", now, true, |_| Ok(false),
            )?;
            retries.remove(&run.id);
        } else {
            release = false;
            let retry = retries.entry(run.id.clone()).or_default();
            retry.failed_checks = retry.failed_checks.saturating_add(1);
            // Allow an idle handoff to settle before prompting. A later proof
            // can clear the prompt even after it was shown.
            let require_confirmation = check == WriterCheck::NeedsConfirmation || retry.failed_checks >= 3;
            if require_confirmation && current == WriterCheck::Checking {
                repo.update_with_writer_check(
                    &run.id, run.revision, "writers_confirmation_required", now, false, |_| Ok(false),
                )?;
            }
            let delay = if require_confirmation || current == WriterCheck::NeedsConfirmation {
                15_000
            } else if retry.failed_checks == 1 {
                2_000
            } else {
                4_000
            };
            retry.next_check_at = now.saturating_add(delay);
        }
    }
    Ok(release)
}

fn reconcile_common_writers(
    app: &AppHandle,
    runtime: &Runtime,
    retries: &mut HashMap<String, WriterRetry>,
) -> Result<()> {
    let _preparation = PREPARATION.lock().map_err(|_| "workflow_preparation_lock")?;
    let repo = app.state::<Repository>();
    let runs = repo.runs()?;
    let workers = runtime.workers.lock().map_err(|_| "workflow_worker_lock")?.clone();
    let store = app.state::<crate::store::Store>();
    let wait = app.state::<crate::wait::WaitState>();
    let native = |session: &str| {
        use crate::platforms::chatgpt_native;
        if !chatgpt_native::is_silent(&store, session) {
            return WriterCheck::NeedsConfirmation;
        }
        if wait.is_replying(session) {
            return WriterCheck::Checking;
        }
        match chatgpt_native::quiesce_autonomy(&store, &wait, session) {
            Ok(proof) if proof["writersSettled"] == true => WriterCheck::Confirmed,
            Ok(proof) if matches!(proof["reason"].as_str(),
                Some("shared_owner_writers_unproven" | "shared_owner_writers_unproven_macos")) => {
                WriterCheck::NeedsConfirmation
            }
            _ => WriterCheck::Checking,
        }
    };
    if reconcile_finished_writers(&repo, &runs, &workers, retries, crate::store::now_ms(), native)? {
        match crate::session_autonomy_runtime::external_release("legacy-workflows", true) {
            Ok(()) => {}
            Err(error) if error == "autonomy_stale_owner" => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
