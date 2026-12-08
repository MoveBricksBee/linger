//! Native desktop decisions shared by desktop IPC and authenticated phone HTTP.
use crate::store::Store;
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use tauri::Manager;

static LIVE: OnceLock<Mutex<Value>> = OnceLock::new();
static RESOLVE: Mutex<()> = Mutex::new(());
static SURFACES: OnceLock<Mutex<super::native_surfaces::Cache>> = OnceLock::new();
const UI: &str = include_str!("chatgpt_decisions_ui.js");

fn evaluate(args: Value) -> Result<Value, String> {
    super::chatgpt_desktop::eval_page(
        super::chatgpt_desktop::cdp_port(),
        &format!("({UI})({args})"),
    )
}
fn evaluate_bound(args: Value, card: &Value) -> Result<Value, String> {
    if card["source"] != "chatgpt"
        || card["surfacePort"].as_u64() != Some(super::chatgpt_desktop::cdp_port() as u64)
    {
        return Err("[decision_not_sent] 原生窗口连接作用域已变化，请重新核对".into());
    }
    if card["surfaceConflict"] == true {
        return Err("原生窗口回调归属不唯一，请在原端处理".into());
    }
    let surface = card["surfaceId"].as_str().ok_or("原窗口身份尚未核对")?;
    super::native_surfaces::eval_bound(
        super::native_surfaces::Engine::Chatgpt,
        super::chatgpt_desktop::cdp_port(),
        surface,
        &format!("({UI})({args})"),
    )
}

fn confirmed_delivery(result: Value) -> Result<Value, String> {
    if result["ok"] == true {
        Ok(result)
    } else {
        Err("[delivery_unknown] 未收到 ChatGPT 审批回执，请在原客户端核对".into())
    }
}

pub fn merge_live(mut live: Value) -> Value {
    if let (Some(out), Some(native)) = (
        live.as_object_mut(),
        LIVE.get_or_init(|| Mutex::new(json!({})))
            .lock()
            .unwrap()
            .as_object(),
    ) {
        out.extend(native.clone());
    }
    super::chatgpt_native::live(live)
}

pub fn has_pending(session: &str) -> bool {
    LIVE.get_or_init(|| Mutex::new(json!({})))
        .lock()
        .unwrap()
        .get(session)
        .is_some_and(has_blocking_decision)
}

pub(super) fn retire_lifecycle(session: &str) {
    if let Some(live) = LIVE.get() {
        live.lock().unwrap().as_object_mut().map(|rows| rows.remove(session));
    }
}

fn has_blocking_decision(row: &Value) -> bool {
    row["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(row.get("pendingDecision"))
        .any(|card| card.is_object() && card["blocking"] != false)
}
pub fn decision_status(
    store: &Store,
    session: &str,
    request: &str,
    card: &Value,
) -> Result<Value, String> {
    let _guard = RESOLVE.lock().unwrap();
    let pairs = bindings(store);
    let thread = pairs
        .iter()
        .find(|(id, _)| id == session)
        .map(|(_, thread)| thread)
        .ok_or("缺少确切线程")?;
    if pairs.iter().filter(|(_, t)| t == thread).count() != 1 {
        return Err("线程绑定不唯一".into());
    }
    evaluate_bound(
        json!({"op":"inspect","threadId":thread,"requestId":request,"expectedOwner":card["ownerId"],"expectedRevision":card["sourceRevision"]}),
        card,
    )
}

pub fn decorate_status(frame: &mut Value, live: &Value) {
    if let Some(rows) = live.as_object() {
        for (session, row) in rows {
            let visible = frame["sessions"]
                .as_array()
                .is_some_and(|sessions| sessions.iter().any(|s| s["id"] == *session));
            if visible && row["source"] == "chatgpt" && !row["pendingDecision"].is_null() {
                frame["waitSnapshot"]["sessionRuntimeStatuses"][session] =
                    json!({"status":"waitingUser","label":"需要决策","interactionKind":"decision"});
            }
        }
    }
}

fn bindings(store: &Store) -> Vec<(String, String)> {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|s| !super::chatgpt_lifecycle::closed(s))
            .filter(|s| {
                super::is_chatgpt_id(&s.id)
                    || s.extra.get("platform").and_then(Value::as_str) == Some("chatgpt")
            })
            .filter_map(|s| {
                s.extra
                    .get("chatgptThreadId")
                    .and_then(Value::as_str)
                    .filter(|id| super::chatgpt_desktop::thread_uuid(id).as_deref() == Some(*id))
                    .map(|id| (s.id.clone(), id.to_owned()))
            })
            .collect()
    })
}

pub fn resolve(
    store: &Store,
    session: &str,
    request: &str,
    kind: &str,
    action: &str,
    answers: Option<&Value>,
) -> Result<Value, String> {
    resolve_bound(store, session, request, kind, action, answers, None)
}
pub fn resolve_bound(
    store: &Store,
    session: &str,
    request: &str,
    kind: &str,
    action: &str,
    answers: Option<&Value>,
    card: Option<&Value>,
) -> Result<Value, String> {
    let _guard = RESOLVE.lock().unwrap();
    if !matches!(action, "accept" | "reject") || request.trim().is_empty() {
        return Err("无效决策操作".into());
    }
    let all = bindings(store);
    let thread = all
        .iter()
        .find(|(id, _)| id == session)
        .map(|(_, thread)| thread)
        .ok_or("这条 ChatGPT 会话没有绑定真实线程")?;
    if all.iter().filter(|(_, t)| t == thread).count() != 1 {
        return Err("ChatGPT 会话绑定不唯一".into());
    }
    let _team_window =
        crate::dev_teams::window_lease::ordinary(super::chatgpt_desktop::cdp_port())?;
    let args = json!({"op":"resolve","threadId":thread,"requestId":request,"kind":kind,"action":action,"answers":answers.unwrap_or(&json!([])),"expectedOwner":card.and_then(|c|c.get("ownerId")),"expectedRevision":card.and_then(|c|c.get("sourceRevision"))});
    let result = if let Some(card) = card {
        evaluate_bound(args, card)
    } else {
        evaluate(args)
    }
    .and_then(confirmed_delivery)?;
    // Both devices see the same native state; never clear a newer request here.
    if let Some(entry) = LIVE
        .get_or_init(|| Mutex::new(json!({})))
        .lock()
        .unwrap()
        .get_mut(session)
    {
        let remaining = entry["decisions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["bubbleId"] != request)
            .cloned()
            .collect::<Vec<_>>();
        entry["pendingDecision"] = remaining.first().cloned().unwrap_or(Value::Null);
        entry["decisionCount"] = json!(remaining.len());
        entry["decisions"] = json!(remaining);
    }
    crate::bridge::request_state_push();
    Ok(result)
}

pub fn spawn(app: tauri::AppHandle) {
    let _ = std::thread::Builder::new().name("chatgpt-decisions".into()).spawn(move || loop {
        // Serialize reads and writes so an old poll cannot restore a resolved card.
        {
            let _guard = RESOLVE.lock().unwrap();
            let pairs = bindings(&app.state::<Store>());
            let ids: Vec<_> = pairs.iter().map(|(_, thread)| thread).collect();
            let async_only:Vec<_>=pairs.iter().filter(|(session,_)|super::chatgpt_native::is_silent(&app.state::<Store>(),session)).map(|(_,thread)|thread).collect();
            let mut next = json!({});
            if !ids.is_empty() {
                let args=json!({"threadIds":ids,"asyncOnlyThreadIds":async_only});
                let mut surfaces=SURFACES.get_or_init(||Mutex::new(super::native_surfaces::Cache::default())).lock().unwrap();
                surfaces.poll(super::native_surfaces::Engine::Chatgpt,super::chatgpt_desktop::cdp_port(),&format!("({UI})({args})"));
                for(session,thread)in &pairs{
                    if pairs.iter().filter(|(_,t)|t==thread).count()!=1{continue;}
                    let decisions=surfaces.decisions(thread).into_iter().filter(|c|!async_only.contains(&thread)||c["bubbleId"].as_str().is_some_and(|id|id.starts_with("async:"))).collect::<Vec<_>>();next[session]=json!({"source":"chatgpt","pendingDecision":decisions.first(),"decisions":decisions,"generating":false});
                }
            }
            let mut live = LIVE.get_or_init(|| Mutex::new(json!({}))).lock().unwrap();
            if *live != next { *live = next; crate::bridge::request_state_push(); }
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_an_explicit_native_receipt_confirms_delivery() {
        let receipt = json!({"ok":true});
        assert_eq!(confirmed_delivery(receipt.clone()).unwrap(), receipt);
        for missing in [Value::Null, json!({}), json!({"ok":false})] {
            assert!(confirmed_delivery(missing)
                .unwrap_err()
                .starts_with("[delivery_unknown]"));
        }
    }

    #[test]
    fn a_blocking_approval_behind_an_async_question_still_blocks_sends() {
        let question = json!({"bubbleId":"async:q","blocking":false});
        let approval = json!({"bubbleId":"approval","kind":"run_terminal"});
        assert!(has_blocking_decision(&json!({
            "pendingDecision":question, "decisions":[question, approval]
        })));
        assert!(!has_blocking_decision(&json!({
            "pendingDecision":question, "decisions":[question]
        })));
        assert!(has_blocking_decision(&json!({"pendingDecision":approval})));
        assert!(!has_blocking_decision(
            &json!({"pendingDecision":null,"decisions":[]})
        ));
    }

    #[test]
    fn decisions_require_exact_unique_thread_binding_before_transport() {
        let dir = std::env::temp_dir().join(format!(
            "linger-decisions-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let store = Store::load(dir.clone());
        assert!(
            resolve(&store, "missing", "r", "ask_question", "accept", None)
                .unwrap_err()
                .contains("真实线程")
        );
        assert!(
            resolve(&store, "missing", "r", "ask_question", "auto", None)
                .unwrap_err()
                .contains("无效")
        );
        for id in ["chatgpt-a", "chatgpt-b"] {
            store.op_upsert_empty_session(id).unwrap();
        }
        store
            .mutate_sessions(|data| {
                for session in &mut data.sessions {
                    session.extra.insert(
                        "chatgptThreadId".into(),
                        json!("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"),
                    );
                }
            })
            .unwrap();
        assert!(
            resolve(&store, "chatgpt-a", "r", "ask_question", "accept", None)
                .unwrap_err()
                .contains("不唯一")
        );
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn decision_status_only_decorates_visible_native_sessions() {
        let mut frame =
            json!({"sessions":[{"id":"chatgpt-a"}],"waitSnapshot":{"sessionRuntimeStatuses":{}}});
        decorate_status(
            &mut frame,
            &json!({
                "chatgpt-a":{"source":"chatgpt","pendingDecision":{"bubbleId":"r"}},
                "chatgpt-hidden":{"source":"chatgpt","pendingDecision":{"bubbleId":"x"}},
                "cursor-a":{"pendingDecision":{"bubbleId":"y"}}
            }),
        );
        assert_eq!(
            frame["waitSnapshot"]["sessionRuntimeStatuses"]["chatgpt-a"]["status"],
            "waitingUser"
        );
        assert_eq!(
            frame["waitSnapshot"]["sessionRuntimeStatuses"]
                .as_object()
                .unwrap()
                .len(),
            1
        );
    }
}
