//! Team NeedsInput uses the same inbox without granting team administration.
use super::{repository::Repository, run_types::*, types::Request, Result, Runtime};
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use tauri::Manager;
static LIVE: OnceLock<Mutex<Value>> = OnceLock::new();
static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
pub(super) fn bind(app: tauri::AppHandle) {
    let _ = APP.set(app);
}
pub(super) fn publish(repo: &mut Repository, store: &crate::store::Store) -> Result<()> {
    let runs = {
        let mut q=repo.connection.prepare("SELECT body FROM dev_team_runs WHERE id NOT IN (SELECT run_id FROM dev_team_run_archive)").map_err(|e|e.to_string())?;
        let rows = q
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        rows
    };
    let mut live = json!({});
    for raw in runs {
        let run: TeamRun = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if !matches!(run.status, RunStatus::Blocked | RunStatus::Paused)
            || run.tasks.iter().any(super::controller::active)
            || !run
                .tasks
                .iter()
                .flat_map(|t| &t.attempts)
                .all(|a| a.native_terminal && a.write_settled)
        {
            continue;
        }
        let session = format!("chatgpt-team-{}", run.run_id);
        let cards = cards(&run, &session);
        if cards.is_empty() {
            continue;
        }
        if !store.knows_session(&session) {
            store.op_upsert_empty_session(&session)?;
            store.mutate_sessions(|s| {
                if let Some(s) = s.sessions.iter_mut().find(|s| s.id == session) {
                    s.title = format!(
                        "团队 · {}",
                        run.plan
                            .original_requirement
                            .lines()
                            .next()
                            .unwrap_or("需要输入")
                    );
                    s.extra.insert("platform".into(), json!("chatgpt"));
                    s.extra.insert("teamDecisionOnly".into(), json!(true));
                }
            })?;
        }
        live[&session] = json!({"source":"team","pendingDecision":cards[0],"decisions":cards,"decisionCount":cards.len()});
    }
    let mut held = LIVE.get_or_init(|| Mutex::new(json!({}))).lock().unwrap();
    if *held != live {
        *held = live;
        drop(held);
        crate::bridge::request_state_push();
    }
    Ok(())
}
fn cards(run: &TeamRun, session: &str) -> Vec<Value> {
    run.tasks.iter().filter(|t|t.status==TaskStatus::NeedsInput).filter_map(|task|{
        let a=task.attempts.last()?;let question=a.summary.as_deref().filter(|q|!q.trim().is_empty())?;
        Some(json!({"source":"team","bubbleId":format!("team:{}:{}:{}:{}",run.run_id,task.definition.id,a.dispatch_id,run.control_revision),"kind":"ask_question","blocking":true,"chatIndependent":false,"allowAccept":true,"allowReject":false,"title":"团队任务需要你的输入","sessionId":session,"runId":run.run_id,"taskId":task.definition.id,"dispatchId":a.dispatch_id,"revision":run.control_revision,"questions":[{"id":"answer","prompt":question,"required":true,"allowCustomText":true,"options":[]}]}))
    }).collect()
}
pub(crate) fn merge_live(mut live: Value) -> Value {
    let rows = LIVE
        .get_or_init(|| Mutex::new(json!({})))
        .lock()
        .unwrap()
        .clone();
    for (session, row) in rows.as_object().into_iter().flatten() {
        live[session] = row.clone();
    }
    live
}
pub(crate) fn resolve(
    session: &str,
    bubble: &str,
    answers: Option<&Value>,
    phone: bool,
) -> Result<Value> {
    let live = LIVE
        .get_or_init(|| Mutex::new(json!({})))
        .lock()
        .unwrap()
        .clone();
    let card = live[session]["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["bubbleId"] == bubble)
        .ok_or("team_stale_decision")?;
    let answer = answers
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|a| a["questionId"] == "answer")
        .and_then(|a| a.get("freeformText").or_else(|| a.get("text")))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or("team_answer_missing")?;
    let op = format!("decision-{}", crate::store::gen_id("answer"));
    let request = if phone {
        Request::AnswerRunTaskFromPhone {
            operation_id: op,
            run_id: card["runId"].as_str().unwrap().into(),
            expected_control_revision: card["revision"].as_u64().unwrap(),
            task_id: card["taskId"].as_str().unwrap().into(),
            dispatch_id: card["dispatchId"].as_str().unwrap().into(),
            answer: answer.into(),
        }
    } else {
        Request::AnswerRunTask {
            operation_id: op,
            run_id: card["runId"].as_str().unwrap().into(),
            expected_control_revision: card["revision"].as_u64().unwrap(),
            task_id: card["taskId"].as_str().unwrap().into(),
            dispatch_id: card["dispatchId"].as_str().unwrap().into(),
            answer: answer.into(),
        }
    };
    APP.get()
        .ok_or("team_host_unavailable")?
        .state::<Runtime>()
        .request(request)?;
    Ok(json!({"ok":true,"status":"accepted","receiptLevel":"team-transaction"}))
}
pub(crate) fn status(card: &Value) -> Result<Value> {
    let result = APP
        .get()
        .ok_or("team_host_unavailable")?
        .state::<Runtime>()
        .request(Request::GetRun {
            run_id: card["runId"].as_str().ok_or("team_run_missing")?.into(),
        })?;
    let run: TeamRun = serde_json::from_value(result.get("run").cloned().unwrap_or(result))
        .map_err(|e| e.to_string())?;
    let current = cards(&run, "");
    let pending = current
        .iter()
        .any(|c| c["bubbleId"] == card["sourceBubbleId"] || c["bubbleId"] == card["bubbleId"]);
    Ok(json!({"state":if pending{"pending"}else{"resolved"},"authoritative":true,"connected":true}))
}
