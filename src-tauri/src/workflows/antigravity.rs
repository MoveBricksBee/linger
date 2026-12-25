//! Observe only visible outputs from the exact accepted native conversation.
//! Transcript thinking/token fields are ignored and never enter handoff data.
use super::{
    adapter::{ClientEvent, DeliveryObservation, EvidenceKind},
    repository::{truncated_attempt, Repository, OUTPUT_CHANGED},
    types::*,
    Result,
};
use crate::platforms::{
    antigravity_desktop::{bound_conversation as bound, transcript_path},
    antigravity_transcript::{self, Cursor},
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tauri::{AppHandle, Manager};

fn same_project(a: &str, b: &str) -> bool {
    crate::commands::same_workspace(
        &crate::commands::workspace::normalize_path(std::path::Path::new(a)),
        &crate::commands::workspace::normalize_path(std::path::Path::new(b)),
    )
}
pub fn preflight(workspace: &str) -> Result<()> {
    let native = &crate::platforms::antigravity_desktop::models_snapshot()?;
    if native["models"].as_array().is_none_or(|m| m.is_empty()) {
        return Err("antigravity_model_catalog_unavailable".into());
    }
    let open = match crate::platforms::antigravity_desktop::registered_project(workspace)? {
        Some(registered) => registered,
        None => crate::platforms::antigravity_desktop::list_summaries()?
            .iter()
            .any(|s| s.workspace.as_deref().is_some_and(|p| same_project(p, workspace))),
    };
    if !open {
        return Err("antigravity_project_not_open_in_native_client".into());
    }
    Ok(())
}

/// A bound native conversation must belong to the execution checkout before
/// sending, and still resolve there before accepting its Git checkpoint.
pub fn verify_execution_project(
    store: &crate::store::Store,
    session: &str,
    workspace: &str,
    allow_draft: bool,
) -> Result<()> {
    let matches = if let Some(conversation) =
        crate::platforms::antigravity_desktop::bound_conversation(store, session)
    {
        crate::platforms::antigravity_desktop::list_summaries()?.iter().any(|s| {
            s.conversation_id == conversation
                && s.workspace.as_deref().is_some_and(|p| same_project(p, workspace))
        })
    } else {
        allow_draft && store.read(|data| data.sessions.sessions.iter().any(|s| {
            s.id == session
                && s.extra.get("antigravityDraft").and_then(serde_json::Value::as_bool) == Some(true)
                && s.workspace.as_deref().is_some_and(|p| same_project(p, workspace))
        }))
    };
    if matches { Ok(()) } else { Err("antigravity_execution_project_unconfirmed".into()) }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct VisibleTurn {
    pub(super) matched: bool,
    pub(super) body: Option<String>,
    pub(super) failed: bool,
    pub(super) native_terminal_failure: bool,
    pub(super) truncated: bool,
    pub(super) native_position: Option<(Cursor, u64)>,
    pub(super) failure: Option<super::adapter::DeliveryFailure>,
}

#[cfg(test)]
fn visible_turn(path: &std::path::Path, dispatch: &str) -> Result<VisibleTurn> {
    visible_scoped_turn(path, dispatch, None)
}

fn visible_scoped_turn(
    path: &std::path::Path, dispatch: &str, proof: Option<&crate::platforms::antigravity_delivery::AcceptedTurn>,
) -> Result<VisibleTurn> {
    let native = antigravity_transcript::latest_turn(path).map_err(|error| error.to_string())?;
    let continuation = proof.and_then(|turn| turn.continued_after.as_ref());
    let matches_marker = native.input["content"].as_str().is_some_and(|text|
        text.lines().any(|line| line.strip_prefix("Dispatch: ") == Some(dispatch)));
    if proof.is_some_and(|proof| !proof.matches_workflow_result_input(path, &native))
        || continuation.is_none() && !matches_marker {
        return Ok(VisibleTurn::default());
    }
    let output = native.output.as_ref().filter(|_| {
        continuation.is_none_or(|before| native.output_end.is_some_and(|end| end > before.offset()))
    });
    let has_truncated_content = |value: &serde_json::Value| {
        value["oversized"] == true
            || value["truncated_fields"]
                .as_array()
                .is_some_and(|fields| fields.iter().any(|field| field == "content"))
    };
    let resolved_output = output.map(|value| {
        if value["oversized"] != true && has_truncated_content(value) {
            if let Ok(Some(full)) = antigravity_transcript::full_record_for(path, value) {
                if antigravity_transcript::planner_completed(&full)
                    && !has_truncated_content(&full)
                    && !full["truncated_fields"]
                        .as_array()
                        .is_some_and(|fields| fields.iter().any(|field| field == "tool_calls"))
                {
                    return full;
                }
            }
        }
        value.as_ref().clone()
    });
    Ok(VisibleTurn {
        matched: true,
        body: resolved_output
            .as_ref()
            .and_then(|value| value["content"].as_str())
            .map(str::to_owned),
        truncated: resolved_output.as_ref().is_some_and(has_truncated_content),
        failed: native.failed_at.is_some_and(|end| continuation.is_none_or(|before| end > before.offset())),
        native_terminal_failure: native.terminal_failure_after(continuation),
        native_position: Some((native.cursor.clone(), native.end)),
        failure: None,
    })
}

#[derive(Default)]
pub struct Observers(Mutex<HashSet<String>>);
struct ObserverGuard(Arc<Observers>, String);
impl Observers {
    fn claim(self: &Arc<Self>, dispatch: &str) -> Option<ObserverGuard> {
        self.0
            .lock()
            .ok()?
            .insert(dispatch.into())
            .then(|| ObserverGuard(self.clone(), dispatch.into()))
    }
}
impl Drop for ObserverGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0 .0.lock() {
            active.remove(&self.1);
        }
    }
}

// Recreated observers must establish consecutive native terminal evidence.
#[derive(Default)]
struct TurnPoller {
    stable: u32,
    last_turn: Option<VisibleTurn>,
    native_input: Option<Cursor>,
    missing: u32,
    unmatched: u32,
}
impl TurnPoller {
    fn poll(
        &mut self,
        engine: &str,
        snapshot: Option<(bool, VisibleTurn)>,
        stopping: bool,
    ) -> Option<(EvidenceKind, String)> {
        let Some((idle, turn)) = snapshot else {
            self.stable = 0;
            self.missing += 1;
            return (self.missing >= 60).then(|| {
                (
                    EvidenceKind::Disconnected,
                    format!("{engine} native evidence unavailable"),
                )
            });
        };
        self.missing = 0;
        let same_input = turn.matched && turn.native_position.as_ref().is_none_or(|(input, _)| {
            &*self.native_input.get_or_insert_with(|| input.clone()) == input
        });
        if !same_input {
            self.stable = 0;
            self.unmatched += 1;
            return (self.unmatched >= 40).then(|| {
                (
                    EvidenceKind::UserIntervention,
                    format!("{engine} current user turn does not match workflow dispatch"),
                )
            });
        }
        self.unmatched = 0;
        if !idle {
            self.stable = 0;
            return None;
        }
        if self.last_turn.as_ref() == Some(&turn) {
            self.stable += 1;
        } else {
            self.last_turn = Some(turn.clone());
            self.stable = 1;
        }
        // Bot's native journal can briefly report idle between tool calls. Give
        // unfinished prose the same settling interval as its ordinary mirror.
        let stable_polls = if engine == "grok-bot" && !stopping
            && !turn.body.as_deref().is_some_and(|body| body.trim_end().ends_with("```") && body.contains("```linger-workflow-result")) {
            24
        } else if engine == "antigravity" && turn.truncated && !turn.failed && !stopping {
            // The full log may lag the compact one. Poll it for up to ten
            // seconds. A complete reply still needs three identical samples.
            20
        } else {
            3
        };
        if self.stable < stable_polls {
            return None;
        }
        if stopping {
            return Some((
                EvidenceKind::DesktopTurnSettled,
                format!("{engine} native cancellation settled"),
            ));
        }
        if turn.failed {
            Some((
                EvidenceKind::TransportFailed,
                format!("{engine}_native_turn_failed"),
            ))
        } else if turn.truncated {
            Some((
                EvidenceKind::TransportFailed,
                format!("{engine}_visible_output_truncated"),
            ))
        } else if let Some(body) = turn.body {
            Some((EvidenceKind::DesktopTurnSettled, body))
        } else {
            (self.stable >= 40).then(|| {
                (
                    EvidenceKind::TransportFailed,
                    format!("{engine}_native_turn_has_no_visible_output"),
                )
            })
        }
    }
}

fn needs_observer(run: &WorkflowRun) -> bool {
    !run.status.terminal()
        && run.reason.as_deref() != Some("client_user_intervention")
        && run.active_attempt().is_some_and(|a| {
            matches!(run.definition.steps[a.step_index].target.engine.as_str(), "antigravity" | "cursor" | "grok-bot")
                && matches!(a.outbox, OutboxStatus::Accepted | OutboxStatus::Unknown)
                && matches!(
                    a.status,
                    AttemptStatus::Dispatching
                        | AttemptStatus::Running
                        | AttemptStatus::CancelRequested
                )
        })
}

pub fn restore(app: &AppHandle, run: &WorkflowRun) -> Result<()> {
    if needs_observer(run) {
        let a = run.active_attempt().ok_or("attempt_missing")?;
        if run.definition.steps[a.step_index].target.engine != "antigravity" {
            return super::desktop_clients::watch(app, run, a);
        }
        let store = app.state::<crate::store::Store>();
        let delivery = a.antigravity_delivery_id();
        use crate::platforms::antigravity_desktop as desktop;
        let pending_delivery = desktop::has_delivery(&store, &a.session_id, delivery)
            && !crate::platforms::antigravity_delivery::is_accepted(&store, &a.session_id, delivery)
            || desktop::has_unconfirmed_mcp_turn(&store, &a.session_id, delivery, &a.dispatch_id);
        if pending_delivery {
            let receipt = desktop::delivery_status(
                &store,
                &app.state::<crate::wait::WaitState>(),
                &a.session_id,
                delivery,
            );
            if !receipt.is_some_and(|receipt| receipt["accepted"] == true)
                && !recover_mcp_result(app, a, run.definition.steps[a.step_index].role).unwrap_or(false)
            {
                return Ok(());
            }
        }
        if bound(&store, &a.session_id).is_some() {
            if let Err(error) = observe_accepted(
                app,
                &a.session_id,
                &a.dispatch_id,
                run.status == RunStatus::Stopping,
            ) {
                eprintln!("[workflow] Antigravity observer unavailable: {error}");
            }
        }
    }
    Ok(())
}

pub fn reconcile(
    app: &AppHandle,
    attempt: &StepAttempt,
    receipt_accepted: bool,
) -> Result<DeliveryObservation> {
    let store = app.state::<crate::store::Store>();
    let mut receipt_accepted = receipt_accepted;
    use crate::platforms::antigravity_desktop as desktop;
    let delivery = attempt.antigravity_delivery_id();
    if !receipt_accepted && (desktop::has_delivery(&store, &attempt.session_id, delivery)
        || desktop::has_unconfirmed_mcp_turn(&store, &attempt.session_id, delivery, &attempt.dispatch_id))
    {
        let repo = app.state::<Repository>();
        let Some(owner) = repo.lease_owner(&attempt.session_id)? else { return Ok(DeliveryObservation::Unknown); };
        let run = repo.run(&owner)?;
        if run.active_attempt() != Some(attempt)
            || !recover_mcp_result(app, attempt, run.definition.steps[attempt.step_index].role)?
        {
            return Ok(DeliveryObservation::Unknown);
        }
        receipt_accepted = true;
    }
    if !receipt_accepted
        && !bound(&store, &attempt.session_id)
            .and_then(|thread| scoped_snapshot(&store, attempt, &thread, false))
            .is_some_and(|(_, turn)| turn.matched)
    {
        return Ok(DeliveryObservation::Unknown);
    }
    observe_accepted(
        app,
        &attempt.session_id,
        &attempt.dispatch_id,
        attempt.status == AttemptStatus::CancelRequested,
    )?;
    Ok(DeliveryObservation::Accepted {
        turn_id: attempt.dispatch_id.clone(),
    })
}

fn recover_mcp_result(app: &AppHandle, attempt: &StepAttempt, role: Role) -> Result<bool> {
    use crate::platforms::antigravity_desktop;
    let store = app.state::<crate::store::Store>();
    let session = &attempt.session_id;
    let dispatch = &attempt.dispatch_id;
    antigravity_desktop::recover_workflow_mcp(
        &store, &app.state::<crate::wait::WaitState>(), session, attempt.antigravity_delivery_id(), dispatch, &attempt.prompt,
        |proof| {
            let Some(path) = transcript_path(&proof.thread) else { return false; };
            let Some(before) = &proof.continued_after else { return false; };
            let sample = || {
                if bound(&store, session).as_deref() != Some(&proof.thread)
                    || !antigravity_transcript::checked(&path, before)
                {
                    return None;
                }
                let (idle, visible) = snapshot(&proof.thread, dispatch, Some(proof))?;
                let native = antigravity_transcript::latest_turn(&path).ok()?;
                let same_terminal = native.output_end == Some(native.end)
                    && visible.native_position.as_ref().is_some_and(|(cursor, end)| *cursor == native.cursor && *end == native.end);
                (idle && same_terminal && visible.matched && !visible.failed && !visible.truncated
                    && visible.body.as_deref().is_some_and(|body| super::result::parse(body, dispatch, role).is_ok()))
                    .then_some(visible)
            };
            let Some(final_turn) = sample() else { return false; };
            if super::runtime::local_dispatch_conflicts(&store, attempt, true)
                || !antigravity_desktop::verify_workflow_turn_account(&store, session, proof)
            {
                return false;
            }
            // Three identical idle samples, as for the ordinary turn observer.
            (0..2).all(|_| {
                thread::sleep(Duration::from_millis(500));
                sample().as_ref() == Some(&final_turn)
            }) && !super::runtime::local_dispatch_conflicts(&store, attempt, true)
        },
    )
}

fn snapshot(
    conversation: &str, dispatch: &str, proof: Option<&crate::platforms::antigravity_delivery::AcceptedTurn>,
) -> Option<(bool, VisibleTurn)> {
    let turn = visible_scoped_turn(&transcript_path(conversation)?, dispatch, proof).ok()?;
    let summary = crate::platforms::antigravity_desktop::list_summaries()
        .ok()?
        .into_iter()
        .find(|s| s.conversation_id == conversation)?;
    Some((
        summary.status == "CASCADE_RUN_STATUS_IDLE" && !summary.not_fully_idle,
        turn,
    ))
}

fn scoped_snapshot(
    store: &crate::store::Store,
    attempt: &StepAttempt,
    thread: &str,
    stopping: bool,
) -> Option<(bool, VisibleTurn)> {
    use crate::platforms::{antigravity_delivery, antigravity_desktop};
    if bound(store, &attempt.session_id).as_deref() != Some(thread) {
        return None;
    }
    let delivery = attempt.antigravity_delivery_id();
    let tracked = antigravity_desktop::has_delivery(store, &attempt.session_id, delivery);
    if tracked && !antigravity_delivery::is_accepted(store, &attempt.session_id, delivery) {
        return None;
    }
    let proof = antigravity_desktop::workflow_turn(store, &attempt.session_id, delivery, &attempt.dispatch_id);
    let has_scope = tracked || antigravity_desktop::has_workflow_turn(store, &attempt.session_id, delivery, &attempt.dispatch_id);
    if proof.as_ref().is_some_and(|turn| turn.thread != thread) || has_scope && proof.is_none() {
        return None;
    }
    let (mut idle, mut turn) = snapshot(thread, &attempt.dispatch_id, proof.as_ref())?;
    if stopping && antigravity_desktop::stop_pilot() {
        // Scoped interruption is acknowledged by the stop adapter. The
        // observer can confirm natural completion only for the original input.
        turn.matched &= proof.is_some();
        idle &= if turn.failed {
            turn.native_terminal_failure && proof.as_ref().is_some_and(|proof| {
                antigravity_desktop::verify_workflow_turn_account(store, &attempt.session_id, proof)
            })
        } else {
            !turn.truncated && turn.body.is_some()
        };
    }
    Some((idle, turn))
}

const OUTPUT_UNAVAILABLE: &str = "workflow_output_unavailable";

fn read_recovered_body(
    run: &WorkflowRun, mut sample: impl FnMut() -> Result<(bool, VisibleTurn)>, mut pause: impl FnMut(),
) -> Result<String> {
    let attempt = truncated_attempt(run)?;
    let role = run.definition.steps[run.current_step].role;
    let mut poller = TurnPoller::default();
    for index in 0..3 {
        if index != 0 { pause(); }
        let (idle, turn) = sample()?;
        if !turn.matched {
            return Err(OUTPUT_CHANGED.into());
        }
        if !idle || turn.failed || turn.truncated {
            return Err(OUTPUT_UNAVAILABLE.into());
        }
        if let Some((EvidenceKind::DesktopTurnSettled, body)) = poller.poll("antigravity", Some((idle, turn)), false) {
            // A manual read must never trigger a formatting-correction send.
            super::result::parse(&body, &attempt.dispatch_id, role).map_err(|_| OUTPUT_UNAVAILABLE)?;
            return Ok(body);
        }
    }
    Err(OUTPUT_UNAVAILABLE.into())
}

/// Retrieve only the original terminal reply. The ordinary inbox worker
/// verifies the project, captures the checkout and runs the configured checks.
pub(super) fn recover_output(
    repo: &Repository, store: &crate::store::Store, id: &str, revision: u64,
) -> Result<WorkflowRun> {
    let run = repo.run(id)?;
    if run.revision != revision {
        return Err("workflow_revision_conflict".into());
    }
    let attempt = truncated_attempt(&run)?;
    let session = &attempt.session_id;
    let dispatch = &attempt.dispatch_id;
    if repo.lease_owner(session)?.as_deref() != Some(id) {
        return Err(OUTPUT_CHANGED.into());
    }
    let thread = bound(store, session).ok_or(OUTPUT_CHANGED)?;
    let path = transcript_path(&thread).ok_or(OUTPUT_UNAVAILABLE)?;
    let body = read_recovered_body(&run, || {
        let observed = scoped_snapshot(store, attempt, &thread, false).ok_or(OUTPUT_UNAVAILABLE)?;
        let native = antigravity_transcript::latest_turn(&path).map_err(|_| OUTPUT_UNAVAILABLE)?;
        // Legacy deliveries can lack a saved cursor. Reject a later turn even
        // if a user has pasted both the old prompt and its result block.
        let created = native.last["created_at"].as_str().and_then(crate::quota::parse_rfc3339_ms);
        if native.output_end != Some(native.end)
            || observed.1.native_position.as_ref().is_none_or(|(cursor, end)| *cursor != native.cursor || *end != native.end)
            || created.is_none_or(|when| when > run.updated_at)
            || super::runtime::local_dispatch_conflicts(store, attempt, super::runtime::can_restore_antigravity_input(store, &run, attempt))
        {
            return Err(OUTPUT_CHANGED.into());
        }
        Ok(observed)
    }, || thread::sleep(Duration::from_millis(500)))?;
    let event = ClientEvent {
        dispatch_id: dispatch.clone(), session_id: session.clone(), turn_id: dispatch.clone(),
        kind: EvidenceKind::DesktopTurnSettled, body, code_snapshot_id: None, code_diff: None,
        verification: None, review_page_interrupted: false, failure: None,
    };
    let updated = repo.recover_native_output(id, revision, &event, crate::store::now_ms())?;
    let _ = store.op_settle_turn_assistant_if(session, event.body, false,
        |messages| super::runtime::latest_user_owns(messages, dispatch));
    Ok(updated)
}

fn observe_or_recover(
    watch: Result<()>,
    mut read: impl FnMut() -> Option<(bool, VisibleTurn)>,
    stopping: bool,
    mut pause: impl FnMut(),
    publish: impl FnOnce(EvidenceKind, &str) -> Result<()>,
) -> Result<()> {
    let Err(error) = watch else {
        return Ok(());
    };
    let mut poller = TurnPoller::default();
    for sample in 0..5 {
        if sample != 0 {
            pause();
        }
        let observed = read().filter(|(_, turn)| turn.matched).ok_or_else(|| error.clone())?;
        if let Some((kind, body)) = poller.poll("antigravity", Some(observed), stopping) {
            return publish(kind, &body);
        }
    }
    Err(error)
}

pub fn observe_accepted(
    app: &AppHandle,
    session: &str,
    dispatch: &str,
    stopping: bool,
) -> Result<()> {
    let store = app.state::<crate::store::Store>();
    let conversation = bound(&store, session).ok_or("antigravity_accepted_conversation_missing")?;
    let watched_thread = conversation.clone();
    let watch = watch_native(app, session, dispatch, "antigravity", move |app, run, a| {
        scoped_snapshot(&app.state::<crate::store::Store>(), a, &watched_thread, run.status == RunStatus::Stopping)
    });
    observe_or_recover(
        watch,
        || {
            let attempt = app.state::<Repository>().attempt(dispatch).ok()??;
            (attempt.session_id == session).then(|| scoped_snapshot(&store, &attempt, &conversation, stopping)).flatten()
        },
        stopping,
        || thread::sleep(Duration::from_millis(500)),
        |kind, body| super::runtime::antigravity_native(session, dispatch, kind, body),
    )
}

pub(super) fn watch_native(
    app: &AppHandle, session: &str, dispatch: &str, engine: &'static str,
    mut snapshot: impl FnMut(&AppHandle, &WorkflowRun, &StepAttempt) -> Option<(bool, VisibleTurn)> + Send + 'static,
) -> Result<()> {
    let observers = app.state::<Arc<Observers>>();
    let Some(guard) = observers.claim(dispatch) else {
        return Ok(());
    };
    let app = app.clone();
    let session = session.to_owned();
    let dispatch = dispatch.to_owned();
    thread::Builder::new()
        .name(format!("{engine}-workflow-turn"))
        .spawn(move || {
            let _guard = guard;
            let mut poller = TurnPoller::default();
            loop {
                thread::sleep(Duration::from_millis(500));
                let repo = app.state::<Repository>();
                let Some(owner) = repo.lease_owner(&session).ok().flatten() else {
                    return;
                };
                let Ok(run) = repo.run(&owner) else { return };
                if run.status.terminal()
                    || run.active_attempt().is_none_or(|a| {
                        a.dispatch_id != dispatch
                            || !matches!(
                                a.status,
                                AttemptStatus::Dispatching
                                    | AttemptStatus::Running
                                    | AttemptStatus::CancelRequested
                            )
                    })
                {
                    return;
                }
                let observed = snapshot(&app, &run, run.active_attempt().unwrap());
                let Some((kind, body)) = poller.poll(engine, observed, run.status == RunStatus::Stopping)
                else {
                    continue;
                };
                let store = app.state::<crate::store::Store>();
                let owns_turn = super::runtime::user_dispatch(&store, &session).as_deref() == Some(dispatch.as_str());
                if owns_turn && kind.completion_candidate() && run.status != RunStatus::Stopping {
                    let _ = store.op_settle_turn_assistant_if(&session, body.clone(), false,
                        |messages| super::runtime::latest_user_owns(messages, &dispatch));
                }
                let wait = app.state::<crate::wait::WaitState>();
                if owns_turn { wait.end_replying(&session); }
                if engine == "antigravity" && matches!(kind, EvidenceKind::DesktopTurnSettled | EvidenceKind::TransportFailed) {
                    if let Err(error) = super::runtime::antigravity_native(&session, &dispatch, kind, &body) {
                        eprintln!("[workflow] Antigravity result could not be stored: {error}");
                    }
                } else {
                    let failure = (kind == EvidenceKind::TransportFailed)
                        .then(|| poller.last_turn.as_ref().and_then(|turn| turn.failure.clone()))
                        .flatten();
                    super::runtime::native_with_failure(&session, Some(&dispatch), kind, &body, failure);
                }
                return;
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{adapter::*, engine};
    use super::*;

    #[test]
    fn terminal_result_rechecks_input_when_append_can_reuse_cached_cursor() {
        use serde_json::{json, to_string};
        use std::fs;

        let path = std::env::temp_dir().join(crate::store::gen_id("ag-rewritten-turn-"));
        let body = to_string(&format!("Dispatch: expected\n{}", "x".repeat(8192))).unwrap();
        let record = |trajectory: &str| format!(
            "{{\"type\":\"USER_INPUT\",\"step_index\":1,\"created_at\":\"1970-01-01T00:00:01.123456789Z\",\"source_trajectory_step_info\":{{\"cascade_id\":\"thread\",\"step_index\":1,\"trajectory_id\":\"{trajectory}\"}},\"content\":{body}}}\n"
        );
        fs::write(&path, record("original")).unwrap();
        let cursor = antigravity_transcript::latest_turn(&path).unwrap().cursor.clone();
        let proof = serde_json::from_value(json!({"thread":"thread","cursor":cursor,"page_input":{
            "position":{"stepIndex":1,"createdAtSeconds":1},"trajectoryId":"original","nanos":123_456_789,
        }})).unwrap();
        assert!(visible_scoped_turn(&path, "expected", Some(&proof)).unwrap().matched);

        let terminal = "{\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"output\"}\n";
        fs::write(&path, format!("{}{terminal}", record("replayed"))).unwrap();
        assert_eq!(antigravity_transcript::latest_turn(&path).unwrap().cursor, cursor);
        let visible = visible_scoped_turn(&path, "expected", Some(&proof)).unwrap();
        assert!(!visible.matched && visible.body.is_none());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn workflow_observers_reuse_two_long_turns_and_refresh_on_append_or_rotation() {
        use std::{fs, io::Write, time::Instant};
        let root = std::env::temp_dir().join(crate::store::gen_id("ag-observer-cache-"));
        fs::create_dir(&root).unwrap();
        let paths = [root.join("first.jsonl"), root.join("second.jsonl")];
        let input = "{\"type\":\"USER_INPUT\",\"content\":\"Dispatch: expected\"}\n";
        let padding = serde_json::json!({"type":"TOOL_RESULT","content":"x".repeat(65600)});
        for path in &paths {
            let mut file = fs::File::create(path).unwrap();
            file.write_all(input.as_bytes()).unwrap();
            for _ in 0..66 {
                writeln!(file, "{padding}").unwrap();
            }
            let turn = visible_turn(path, "expected").unwrap();
            assert!(turn.matched && turn.body.is_none());
        }
        let counter = &antigravity_transcript::SCANNED_LOG_BYTES;
        counter.set(0);
        let elapsed = Instant::now();
        for _ in 0..20 {
            for path in &paths {
                assert!(visible_turn(path, "expected").unwrap().matched);
            }
        }
        assert_eq!(counter.get(), 0);
        eprintln!("40 unchanged workflow samples took {:?}", elapsed.elapsed());
        let result = "{\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"content\":\"final\"}\n";
        for path in &paths {
            fs::OpenOptions::new().append(true).open(path).unwrap().write_all(result.as_bytes()).unwrap();
            assert_eq!(visible_turn(path, "expected").unwrap().body.as_deref(), Some("final"));
        }
        assert_eq!(counter.get(), (2 * result.len()) as u64);
        fs::write(&paths[0], input).unwrap();
        assert!(visible_turn(&paths[0], "expected").unwrap().body.is_none());
        counter.set(0);
        assert!(visible_turn(&paths[0], "expected").unwrap().body.is_none());
        assert_eq!(counter.get(), 0);
        fs::rename(&paths[1], root.join("rotated.jsonl")).unwrap();
        fs::write(&paths[1], input.replace("expected", "new")).unwrap();
        assert!(!visible_turn(&paths[1], "expected").unwrap().matched);
        fs::remove_dir_all(root).unwrap();
    }
    use serde_json::json;

    fn snapshot(_dispatch: &str, body: &str, idle: bool) -> Option<(bool, VisibleTurn)> {
        Some((idle, VisibleTurn { matched: true, body: Some(body.into()), ..Default::default() }))
    }

    fn transcript(raw: &str, dispatch: &str) -> VisibleTurn {
        let path = std::env::temp_dir().join(crate::store::gen_id("linger-ag-visible-turn-"));
        std::fs::write(&path, format!("{raw}\n")).unwrap();
        let turn = visible_turn(&path, dispatch);
        std::fs::remove_file(path).unwrap();
        turn.unwrap()
    }

    #[test]
    fn registry_deduplicates_recovery_and_releases_finished_observers() {
        let observers = Arc::new(Observers::default());
        let first = observers.claim("dispatch").unwrap();
        assert!(observers.claim("dispatch").is_none());
        let other = observers.claim("other").unwrap();
        drop(first);
        assert!(observers.claim("dispatch").is_some());
        drop(other);
    }

    #[test]
    fn recovered_observer_requires_consecutive_idle_evidence_and_exact_turn() {
        let mut poller = TurnPoller::default();
        for _ in 0..5 {
            assert!(poller.poll("antigravity", snapshot("d", "answer", false), false).is_none());
        }
        for _ in 0..2 {
            assert!(poller.poll("antigravity", snapshot("d", "answer", true), false).is_none());
        }
        assert!(poller.poll("antigravity", None, false).is_none());
        for _ in 0..2 {
            assert!(poller.poll("antigravity", snapshot("d", "answer", true), false).is_none());
        }
        assert_eq!(
            poller.poll("antigravity", snapshot("d", "answer", true), false),
            Some((EvidenceKind::DesktopTurnSettled, "answer".into()))
        );
        let mut wrong = TurnPoller::default();
        for _ in 0..39 {
            assert!(wrong
                .poll("antigravity", Some((true, VisibleTurn::default())), false)
                .is_none());
        }
        assert_eq!(
            wrong
                .poll("antigravity", Some((true, VisibleTurn::default())), false)
                .unwrap()
                .0,
            EvidenceKind::UserIntervention
        );
        let mut stopping = TurnPoller::default();
        assert!(stopping
            .poll("antigravity", snapshot("d", "answer", false), true)
            .is_none());
        for _ in 0..2 {
            assert!(stopping.poll("antigravity", snapshot("d", "answer", true), true).is_none());
        }
        assert_eq!(
            stopping
                .poll("antigravity", snapshot("d", "answer", true), true)
                .unwrap()
                .0,
            EvidenceKind::DesktopTurnSettled
        );
    }

    #[test]
    fn delayed_full_log_recovers_before_a_bounded_truncation_failure() {
        let dir = tempfile::tempdir().unwrap();
        let compact = dir.path().join("transcript.jsonl");
        let full = dir.path().join("transcript_full.jsonl");
        let user = json!({"type":"USER_INPUT","content":"Dispatch: original"});
        let mut output = json!({"type":"PLANNER_RESPONSE","step_index":172,"status":"DONE",
            "created_at":"2026-12-20T04:56:42Z","content":"short","truncated_fields":["content"]});
        std::fs::write(&compact, format!("{user}\n{output}\n")).unwrap();
        let sample = || Some((true, visible_turn(&compact, "original").unwrap()));
        let mut waiting = TurnPoller::default();
        for _ in 0..19 {
            assert!(waiting.poll("antigravity", sample(), false).is_none());
        }
        assert_eq!(waiting.poll("antigravity", sample(), false),
            Some((EvidenceKind::TransportFailed, "antigravity_visible_output_truncated".into())));

        let mut delayed = TurnPoller::default();
        for _ in 0..5 {
            assert!(delayed.poll("antigravity", sample(), false).is_none());
        }
        output.as_object_mut().unwrap().remove("truncated_fields");
        output["content"] = json!("complete");
        std::fs::write(&full, format!("{user}\n{output}\n")).unwrap();
        for _ in 0..2 {
            assert!(delayed.poll("antigravity", sample(), false).is_none());
        }
        assert_eq!(delayed.poll("antigravity", sample(), false),
            Some((EvidenceKind::DesktopTurnSettled, "complete".into())));
    }

    #[test]
    fn truncated_output_recovery_preserves_dispatch_and_uses_the_durable_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.db");
        let repo = Repository::open(&path).unwrap();
        let mut definition = antigravity_text_template();
        definition.workspace = Some("C:/project".into());
        definition.limits.step_timeout_ms = Some(1000);
        let sessions = definition.steps.iter().map(|s| (s.id.clone(), format!("antigravity-{}", s.id))).collect();
        let run = engine::start(&repo, definition, "fixture".into(), None, sessions, None, None, 100).unwrap();
        let run = repo.update(&run.id, run.revision, "fixture_running", 101, |r| {
            let a = r.attempts.last_mut().unwrap();
            a.status = AttemptStatus::Running;
            a.started_at = Some(101);
            a.outbox = OutboxStatus::Accepted;
            a.turn_id = Some(a.dispatch_id.clone());
            Ok(true)
        }).unwrap();
        let a = run.active_attempt().unwrap();
        let mut event = ClientEvent {
            dispatch_id: a.dispatch_id.clone(), session_id: a.session_id.clone(), turn_id: a.dispatch_id.clone(),
            kind: EvidenceKind::TransportFailed, body: "antigravity_visible_output_truncated".into(),
            code_snapshot_id: None, code_diff: None, verification: None, review_page_interrupted: false, failure: None,
        };
        let failed = engine::observe(&repo, &run.id, &event, 102).unwrap();
        assert!(!needs_observer(&failed));
        let body = format!("Recovered\n```linger-workflow-result\n{}\n```",
            json!({"version":1,"dispatchId":a.dispatch_id,"status":"completed","summary":"done"}));
        let sample = |text: &str, idle| Ok(snapshot("", text, idle).unwrap());
        let read = |text: &str, idle| read_recovered_body(&failed, || sample(text, idle), || {});
        assert!(read(&body, false).is_err());
        assert!(read("incomplete", true).is_err());
        assert!(read(&body.replace(&a.dispatch_id, "foreign"), true).is_err());
        let mut forged = failed.clone();
        forged.attempts.last_mut().unwrap().artifact_id = Some("ordinary-failure".into());
        assert!(truncated_attempt(&forged).is_err());
        let mut retargeted = failed.clone();
        retargeted.sessions.insert(run.definition.steps[0].id.clone(), "antigravity-other".into());
        assert!(truncated_attempt(&retargeted).is_err());
        assert!(repo.native_events().unwrap().is_empty());

        event.kind = EvidenceKind::DesktopTurnSettled;
        event.body = read(&body, true).unwrap();
        assert_eq!(repo.recover_native_output(&run.id, failed.revision, &event, 1101).unwrap_err(),
            "workflow_output_expired");
        let edited = Repository::memory();
        let copied = edited.create_run(failed.clone(), 102, None).unwrap();
        let changed = edited.update(&copied.id, copied.revision, "pending_step_changed", 103, |r| {
            r.definition.steps[0].instruction = "A different task".into();
            Ok(true)
        }).unwrap();
        assert_eq!(edited.recover_native_output(&run.id, changed.revision, &event, 104).unwrap_err(),
            OUTPUT_CHANGED);
        assert!(edited.native_events().unwrap().is_empty());
        assert_eq!(repo.run(&run.id).unwrap(), failed);
        repo.enqueue_native(&run.id, &event).unwrap();
        assert_eq!(repo.recover_native_output(&run.id, failed.revision, &event, 104).unwrap_err(),
            OUTPUT_UNAVAILABLE);
        repo.ack_native(&repo.native_events().unwrap()[0].0).unwrap();
        let resume = || repo.recover_native_output(&run.id, failed.revision, &event, 104);
        let recovered = resume().unwrap();
        assert_eq!(recovered.status, RunStatus::Running);
        assert_eq!(recovered.active_attempt(), Some(a));
        assert_eq!(resume().unwrap_err(), "workflow_revision_conflict");
        assert!(recovered.artifacts.is_empty() && recovered.user_answers.is_empty());
        drop(repo);
        let reopened = Repository::open(&path).unwrap();
        assert_eq!(reopened.recover(105).unwrap(), 1);
        let events = reopened.scheduler_native_events().unwrap();
        assert_eq!(events.len(), 1);
        let (_, id, pending) = &events[0];
        let next = engine::observe(&reopened, id, pending, 106).unwrap();
        assert_eq!(next.current_step, 1);
        assert_eq!(next.status, RunStatus::Running);
        assert_eq!(next.attempts.len(), 2);
        assert_eq!(next.attempts[0].status, AttemptStatus::Succeeded);
        assert_eq!(next.artifacts[0].body, body);
        assert_eq!(next.artifacts[0].dispatch_id, a.dispatch_id);
    }

    /// Supply an offline snapshot containing a truncated run and its session.
    /// Native logs are read in place. No scheduler, dispatch or Git work runs.
    #[test]
    #[ignore = "requires LINGER_TRUNCATED_SNAPSHOT and the original Antigravity logs"]
    fn recover_saved_truncated_output_in_copy() {
        let source = std::path::PathBuf::from(std::env::var_os("LINGER_TRUNCATED_SNAPSHOT").unwrap());
        let dir = tempfile::tempdir().unwrap();
        for file in ["workflows.db", "sessions.json"] {
            std::fs::copy(source.join(file), dir.path().join(file)).unwrap();
        }
        let repo = Repository::open(&dir.path().join("workflows.db")).unwrap();
        let store = crate::store::Store::load(dir.path().to_owned());
        let run = repo.runs().unwrap().into_iter().find(|r| truncated_attempt(r).is_ok()).unwrap();
        let attempt = truncated_attempt(&run).unwrap();
        let recovered = recover_output(&repo, &store, &run.id, run.revision).unwrap();
        assert_eq!(recovered.attempts.len(), run.attempts.len());
        assert_eq!(recovered.active_attempt().unwrap().outbox, OutboxStatus::Accepted);
        let pending = repo.native_events_for_attempt(&attempt.dispatch_id, &attempt.session_id).unwrap();
        assert_eq!(pending.len(), 1);
        let reply = &pending[0].2;
        assert_eq!(reply.kind, EvidenceKind::DesktopTurnSettled);
        let role = run.definition.steps[run.current_step].role;
        let parsed = super::super::result::parse(&reply.body, &attempt.dispatch_id, role).unwrap();
        assert_eq!(parsed.status, super::super::result::OutputStatus::Completed);
        assert_eq!(recover_output(&repo, &store, &run.id, run.revision).unwrap_err(), "workflow_revision_conflict");
    }

    #[test]
    fn native_result_after_database_reopen_continues_with_the_next_step() {
        use std::cell::Cell;
        struct Native {
            sends: Cell<usize>,
        }
        impl WorkflowAdapter for Native {
            fn send(&self, a: &StepAttempt) -> DeliveryReceipt {
                self.sends.set(self.sends.get() + 1);
                DeliveryReceipt::Accepted {
                    turn_id: a.dispatch_id.clone(),
                }
            }
            fn reconcile(&self, _: &StepAttempt) -> DeliveryObservation {
                DeliveryObservation::Unknown
            }
            fn cancel(&self, _: &StepAttempt) -> bool {
                false
            }
        }
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-ag-restart-test"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workflows.db");
        let native = Native {
            sends: Cell::new(0),
        };
        let id = {
            let repo = Repository::open(&path).unwrap();
            let mut definition = antigravity_text_template();
            definition.workspace = Some("C:/project".into());
            let sessions = definition
                .steps
                .iter()
                .map(|s| (s.id.clone(), format!("antigravity-{}", s.id)))
                .collect();
            let run = engine::start(
                &repo,
                definition,
                "requirement".into(),
                None,
                sessions,
                None,
                None,
                1000,
            )
            .unwrap();
            let run = engine::dispatch(&repo, &run.id, run.revision, &native, 1001).unwrap();
            assert_eq!(run.active_attempt().unwrap().outbox, OutboxStatus::Accepted);
            run.id
        };
        {
            let repo = Repository::open(&path).unwrap();
            assert_eq!(repo.recover(1002).unwrap(), 1);
            let run = repo.run(&id).unwrap();
            assert_eq!(run.status, RunStatus::NeedsReconcile);
            assert!(needs_observer(&run));
            let attempt = run.active_attempt().unwrap();
            let body = format!(
                "Recovered native deliverable\n```linger-workflow-result\n{}\n```",
                json!({"version":1,"dispatchId":attempt.dispatch_id,"status":"completed","summary":"done","review":null})
            );
            let unavailable = || Err("test observer spawn failure".into());
            assert!(observe_or_recover(
                unavailable(), || snapshot(&attempt.dispatch_id, &body, false), false,
                || {},
                |_, _| panic!("a live turn is not terminal evidence"),
            ).is_err());
            let mut samples = [(true, "intermediate"), (false, "intermediate"), (true, &body),
                (true, &body), (true, &body)].into_iter();
            observe_or_recover(
                unavailable(), || {
                    let (idle, visible) = samples.next().unwrap();
                    snapshot(&attempt.dispatch_id, visible, idle)
                }, false, || {},
                |kind, observed| repo.enqueue_native(&id, &ClientEvent {
                    dispatch_id: attempt.dispatch_id.clone(),
                    session_id: attempt.session_id.clone(),
                    turn_id: attempt.dispatch_id.clone(),
                    kind,
                    body: observed.to_owned(),
                    code_snapshot_id: None,
                    code_diff: None,
                    verification: None,
                    review_page_interrupted: false,
                    failure: None,
                }),
            ).unwrap();
            let (inbox, _, event) = repo.native_events().unwrap().remove(0);
            let resumed = engine::observe(&repo, &id, &event, 1003).unwrap();
            repo.ack_native(&inbox).unwrap();
            assert_eq!(resumed.status, RunStatus::Running);
            assert_eq!(resumed.current_step, 1);
            assert_eq!(resumed.artifacts[0].body, body);
            assert_eq!(native.sends.get(), 1, "importing a result cannot resend the completed turn");
            assert!(
                !needs_observer(&resumed),
                "pending next step is not an accepted native turn"
            );
            assert_eq!(
                repo.lease_owner(&attempt.session_id).unwrap().as_deref(),
                Some(id.as_str())
            );
            let next = engine::dispatch(&repo, &id, resumed.revision, &native, 1004).unwrap();
            assert_eq!(next.active_attempt().unwrap().step_index, 1);
            assert_eq!(next.active_attempt().unwrap().outbox, OutboxStatus::Accepted);
            assert_eq!(native.sends.get(), 2);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn project_paths_compare_native_slashes_and_windows_directory_input() {
        assert!(same_project(
            "c:/lcc/workspace/empty/linger",
            "C:\\lcc\\workspace\\empty\\linger"
        ));
    }
    #[test]
    fn only_the_exact_current_user_turns_visible_done_output_is_handed_off() {
        let entries = [
            json!({"type":"USER_INPUT","content":"Dispatch: dispatch-current\nTask:\njob"}),
            json!({"type":"PLANNER_RESPONSE","status":"DONE","thinking":"private field must not leave native client","content":"visible output"}),
            json!({"type":"PLANNER_RESPONSE","status":"DONE","tool_calls":[{"name":"read_file"}],"content":"tool explanation"}),
        ];
        let raw = entries
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let turn = transcript(&raw, "dispatch-current");
        assert_eq!(turn.body.as_deref(), Some("visible output"));
        assert!(!turn.body.unwrap().contains("private"));
        assert!(!transcript(&raw, "other-dispatch").matched);
        assert!(!transcript(&raw, "dispatch-cur").matched);
        let replaced =
            raw + "\n" + &json!({"type":"USER_INPUT","content":"manual message"}).to_string();
        assert_eq!(
            transcript(&replaced, "dispatch-current"),
            VisibleTurn::default()
        );
    }
    #[test]
    fn native_failure_and_truncation_cannot_be_accepted_as_success() {
        let user = json!({"type":"USER_INPUT","content":"Dispatch: dispatch-test"}).to_string();
        for kind in ["GENERIC", "TOOL_RESULT"] {
            let step_error = user.clone() + "\n" + &json!({"type":kind,"status":"ERROR"}).to_string();
            let turn = transcript(&step_error, "dispatch-test");
            assert!(turn.matched);
            assert!(!turn.failed && turn.body.is_none());
        }
        let failed = user.clone() + "\n" + &json!({"type":"PLANNER_RESPONSE","status":"ERROR"}).to_string();
        assert!(transcript(&failed, "dispatch-test").failed);
        let cut=user+"\n"+&json!({"type":"PLANNER_RESPONSE","status":"DONE","content":"cut","truncated_fields":["content"]}).to_string();
        assert!(transcript(&cut, "dispatch-test").truncated);
    }

    #[test]
    fn truncated_compact_output_resolves_only_matching_completed_full_record() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("antigravity-full-fallback-"));
        std::fs::create_dir(&dir).unwrap();
        let compact = dir.join("transcript.jsonl");
        let full = dir.join("transcript_full.jsonl");
        let user = json!({"type":"USER_INPUT","step_index":1,"created_at":"2026-12-20T04:48:18Z","content":"Dispatch: dispatch-full"});
        let truncated_planner = json!({
            "type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-12-20T04:56:42Z",
            "status":"DONE","content":"cut","truncated_fields":["content"]
        });
        std::fs::write(&compact, format!("{user}\n{truncated_planner}\n")).unwrap();

        // Missing sibling full log stays fail-closed.
        let missing = visible_turn(&compact, "dispatch-full").unwrap();
        assert!(missing.truncated);

        // Mismatched timestamp stays fail-closed.
        let wrong_time = json!({
            "type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-12-20T04:56:43Z",
            "status":"DONE","content":"wrong record"
        });
        std::fs::write(&full, format!("{user}\n{wrong_time}\n")).unwrap();
        assert!(visible_turn(&compact, "dispatch-full").unwrap().truncated);

        // Non-terminal full record with tool_calls stays fail-closed.
        let tool_call = json!({
            "type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-12-20T04:56:42Z",
            "status":"DONE","content":"intermediate","tool_calls":[{"name":"read_file"}]
        });
        std::fs::write(&full, format!("{user}\n{tool_call}\n")).unwrap();
        assert!(visible_turn(&compact, "dispatch-full").unwrap().truncated);

        // Still-truncated full record stays fail-closed.
        let still_cut = json!({
            "type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-12-20T04:56:42Z",
            "status":"DONE","content":"still cut","truncated_fields":["content"]
        });
        std::fs::write(&full, format!("{user}\n{still_cut}\n")).unwrap();
        assert!(visible_turn(&compact, "dispatch-full").unwrap().truncated);

        // Exact matching completed full record resolves full content without leaking thinking.
        let complete = json!({
            "type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-12-20T04:56:42Z",
            "status":"DONE","thinking":"private chain","content":"full visible result"
        });
        std::fs::write(&full, format!("{user}\n{complete}\n")).unwrap();
        let resolved = visible_turn(&compact, "dispatch-full").unwrap();
        assert!(resolved.matched);
        assert!(!resolved.truncated);
        assert_eq!(resolved.body.as_deref(), Some("full visible result"));

        // source_trajectory_step_info mismatch stays fail-closed.
        let compact_with_src = json!({
            "type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-12-20T04:56:42Z",
            "status":"DONE","content":"cut","truncated_fields":["content"],
            "source_trajectory_step_info":{"cascade_id":"c","trajectory_id":"t1","step_index":2}
        });
        std::fs::write(&compact, format!("{user}\n{compact_with_src}\n")).unwrap();
        let full_wrong_src = json!({
            "type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-12-20T04:56:42Z",
            "status":"DONE","content":"wrong src",
            "source_trajectory_step_info":{"cascade_id":"c","trajectory_id":"t2","step_index":2}
        });
        std::fs::write(&full, format!("{user}\n{full_wrong_src}\n")).unwrap();
        assert!(visible_turn(&compact, "dispatch-full").unwrap().truncated);

        let full_right_src = json!({
            "type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-12-20T04:56:42Z",
            "status":"DONE","content":"right src",
            "source_trajectory_step_info":{"cascade_id":"c","trajectory_id":"t1","step_index":2}
        });
        std::fs::write(&full, format!("{user}\n{full_right_src}\n")).unwrap();
        let resolved_src = visible_turn(&compact, "dispatch-full").unwrap();
        assert!(!resolved_src.truncated);
        assert_eq!(resolved_src.body.as_deref(), Some("right src"));

        // Asymmetric source_trajectory_step_info (omitted in compact, present in full) stays fail-closed.
        let compact_no_src = json!({
            "type":"PLANNER_RESPONSE","step_index":2,"created_at":"2026-12-20T04:56:42Z",
            "status":"DONE","content":"","truncated_fields":["content"]
        });
        std::fs::write(&compact, format!("{user}\n{compact_no_src}\n")).unwrap();
        std::fs::write(&full, format!("{user}\n{full_right_src}\n")).unwrap();
        assert!(visible_turn(&compact, "dispatch-full").unwrap().truncated);

        // Empty compact content + truncated_fields resolves matching full record even with incomplete trailing line.
        std::fs::write(&full, format!("{user}\n{complete}\n{{\"type\":\"GENERIC\",\"partial")).unwrap();
        let resolved_empty = visible_turn(&compact, "dispatch-full").unwrap();
        assert!(resolved_empty.matched);
        assert!(!resolved_empty.truncated);
        assert_eq!(resolved_empty.body.as_deref(), Some("full visible result"));

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
