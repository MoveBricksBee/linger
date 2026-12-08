//! Keep an earlier exec's keepalive from claiming a newer desktop turn.
//! Text equality alone is insufficient: a fresh call may repeat the same answer.
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

use crate::store::Store;
use crate::wait::WaitState;

const MAX_TAIL_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) const STALE_WAIT_REASON: &str = "superseded: this wait belongs to an earlier user turn; stop its keepalive loop and let the newer turn finish";

fn wait_text(args: &Value) -> &str {
    args.get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| args.get("prompt").and_then(Value::as_str))
        .unwrap_or("")
}

// Only real tool-call records are evidence. User text, diagnostic strings and
// tool outputs cannot manufacture a fresh wait. Completed exec calls remain
// evidence: their yielded JS cell can still be renewing in the background.
fn stale_in_records(
    bytes: &[u8],
    partial_first_line: bool,
    message: &str,
    accepted_user_ms: Option<i64>,
) -> bool {
    if message.is_empty() {
        return false;
    }
    let mut saved = HashMap::new();
    let mut stale = None;
    for line in bytes
        .split(|b| *b == b'\n')
        .skip(usize::from(partial_first_line))
    {
        let Ok(record) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let payload = &record["payload"];
        if (record["type"] == "event_msg"
            && (payload["type"] == "user_message"
                || (payload["type"] == "item_completed"
                    && payload["item"]["type"] == "UserMessage")))
            || (record["type"] == "response_item"
                && payload["type"] == "message"
                && payload["role"] == "user")
        {
            if stale.is_some() {
                stale = Some(true);
            }
        }
        if record["type"] != "response_item"
            || !matches!(
                payload["type"].as_str(),
                Some("function_call" | "custom_tool_call")
            )
        {
            continue;
        }
        let name = payload["name"].as_str().unwrap_or("");
        let args = payload["arguments"]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let calls = if matches!(
            name,
            "mcp__linger__wait_for_user_input" | "linger.wait_for_user_input"
        ) {
            args.into_iter().filter(Value::is_object).collect()
        } else if matches!(name, "exec" | "functions.exec") {
            let code = payload["input"]
                .as_str()
                .or_else(|| args.as_ref().and_then(|v| v["code"].as_str()))
                .unwrap_or("");
            super::chatgpt_wait_call::arguments(code, &mut saved)
        } else {
            Vec::new()
        };
        if calls.iter().any(|args| wait_text(args) == message) {
            // Phone submission is committed before the rollout's next user
            // record necessarily flushes. The accepted user timestamp closes
            // that gap without using a timer or guessing from answer text.
            stale = Some(
                record["timestamp"]
                    .as_str()
                    .and_then(crate::mirror::model::iso_utc_to_ms)
                    .zip(accepted_user_ms)
                    .is_some_and(|(call, user)| call < user),
            );
        }
    }
    stale == Some(true)
}

fn stale_in_rollout(path: &Path, message: &str, accepted_user_ms: Option<i64>) -> Option<bool> {
    let mut file = File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(MAX_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    Some(stale_in_records(
        &bytes,
        start > 0,
        message,
        accepted_user_ms,
    ))
}

pub(crate) fn is_stale(store: &Store, session_id: &str, message: &str) -> bool {
    // The rollout path is looked up by the exact bound thread and checked to
    // remain under Codex sessions/. Never infer ownership from the active tab.
    let accepted_user_ms = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| {
                s.messages
                    .iter()
                    .rev()
                    .find(|m| m.role == "user" && m.ts > 0)
                    .map(|m| m.ts)
            })
    });
    super::chatgpt_workspaces::rollout_path(store, session_id)
        .and_then(|path| stale_in_rollout(&path, message, accepted_user_ms))
        .unwrap_or(false)
}

pub(crate) fn discard_stale_waits(store: &Store, wait: &WaitState) -> usize {
    discard_stale_waits_if(wait, |session, message| is_stale(store, session, message))
}

pub(super) fn discard_stale_session_waits(store: &Store, wait: &WaitState, session: &str) -> usize {
    let removed = discard_stale_waits_if(wait, |id, message| {
        id == session && is_stale(store, id, message)
    });
    if removed > 0 && !wait.has_pending_for_session(session) {
        wait.note_model_wait_closed(session);
    }
    removed
}

// Ingress has already validated this exact thread's rollout path. Retire an
// earlier user's tool before deciding whether the new desktop user is running;
// waiting for waitRenew can otherwise leave waitingUser visible indefinitely.
pub(super) fn discard_superseded_waits_at(
    wait: &WaitState,
    session: &str,
    path: &Path,
    user_at: i64,
) -> usize {
    let removed = discard_stale_waits_if(wait, |id, message| {
        id == session && stale_in_rollout(path, message, (user_at > 0).then_some(user_at)) == Some(true)
    });
    if removed > 0 && !wait.has_pending_for_session(session) {
        wait.note_model_wait_closed(session);
    }
    removed
}

// A tool can outlive the model turn when an exec cell was yielded and the
// assistant then finalized. Even an attached MCP call cannot resume that ended
// turn. On an explicit send, retire its leftover wait before desktop submission.
fn latest_turn_finished(bytes: &[u8], partial_first_line: bool) -> bool {
    let mut current: Option<String> = None;
    let mut finished = false;
    let mut pending_user = false;
    for line in bytes.split(|b| *b == b'\n').skip(usize::from(partial_first_line)) {
        let Ok(record) = serde_json::from_slice::<Value>(line) else { continue; };
        let payload = &record["payload"];
        let event = payload["type"].as_str().unwrap_or("");
        if record["type"] == "event_msg" && event == "task_started" {
            current = payload["turn_id"].as_str().map(str::to_string);
            finished = false;
            pending_user = false;
        } else if record["type"] == "event_msg" && matches!(event, "task_complete" | "task_aborted") {
            if !pending_user && payload["turn_id"].as_str().is_some_and(|turn| current.as_deref().map_or(true, |id| id == turn)) {
                finished = true;
            }
        } else if (record["type"] == "response_item" && event == "message" && payload["role"] == "user")
            || (record["type"] == "event_msg" && (event == "user_message"
                || (event == "item_completed" && payload["item"]["type"] == "UserMessage")))
        {
            // Native flush order may put the user record after task_started.
            pending_user |= finished || current.is_none();
            finished = false;
        }
    }
    finished
}

pub(crate) fn retire_finished_waits_on_send(store: &Store, wait: &WaitState, session: &str) -> usize {
    let entries: Vec<_> = wait.queued_waits().into_iter().filter(|entry| entry.session_id == session).collect();
    if entries.is_empty() { return 0; }
    let finished = (|| {
        let path = super::chatgpt_workspaces::rollout_path(store, session)?;
        let mut file = File::open(path).ok()?;
        let start = file.metadata().ok()?.len().saturating_sub(MAX_TAIL_BYTES);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut bytes = Vec::new(); file.take(MAX_TAIL_BYTES).read_to_end(&mut bytes).ok()?;
        Some(latest_turn_finished(&bytes, start > 0))
    })().unwrap_or(false);
    if !finished { return 0; }
    let removed = entries.into_iter().filter(|entry| wait.cancel_silent(session, &entry.request_id)).count();
    if removed > 0 && !wait.has_pending_for_session(session) {
        wait.note_model_wait_closed(session);
        wait.end_replying(session);
        super::chatgpt_desktop::retire_waiting_reply_watch(session);
    }
    removed
}

fn discard_stale_waits_if(wait: &WaitState, mut stale: impl FnMut(&str, &str) -> bool) -> usize {
    let mut removed = 0;
    for entry in wait.queued_waits() {
        if stale(&entry.session_id, &entry.message)
            && wait.cancel_silent(&entry.session_id, &entry.request_id)
        {
            removed += 1;
            eprintln!(
                "[chatgpt] discarded superseded wait req={} session={}",
                entry.request_id, entry.session_id
            );
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn exec(code: &str) -> Value {
        json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","call_id":"c1","input":code}})
    }
    fn user() -> Value {
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[]}})
    }
    fn check(records: &[Value], message: &str) -> bool {
        let bytes = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        stale_in_records(bytes.as_bytes(), false, message, None)
    }
    fn old_wait() -> Value {
        exec("const args={message:'old answer'};store('reply',args);while(true){const r=await tools.mcp__linger__wait_for_user_input(args);}")
    }

    #[test]
    fn chatgpt_finished_turn_wait_is_not_a_live_caller_even_with_a_tool_result() {
        let event = |kind: &str, turn: &str| json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn}});
        let records = |rows: Vec<Value>| rows.iter().map(|r| format!("{r}\n")).collect::<String>();
        let old = vec![event("task_started", "old"), user(), old_wait(), event("task_complete", "old"),
            json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"McpToolCall"}}})];
        assert!(latest_turn_finished(records(old.clone()).as_bytes(), false));
        let mut newer = old.clone(); newer.push(event("task_started", "new"));
        newer.push(event("task_complete", "old"));
        assert!(!latest_turn_finished(records(newer).as_bytes(), false), "late old completion cannot end the new turn");
        let mut pending_user = old; pending_user.push(user());
        pending_user.push(event("task_complete", "old"));
        assert!(!latest_turn_finished(records(pending_user).as_bytes(), false));
        assert!(!latest_turn_finished(b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\",\"turn_id\":\"old\"}}", true));
    }

    #[test]
    fn chatgpt_old_exec_wait_cannot_renew_across_a_new_user_turn() {
        let old = old_wait();
        assert!(
            !check(&[old.clone()], "old answer"),
            "same-turn keepalive remains valid"
        );
        let yielded = json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"c1","output":"Script running with cell ID 15"}});
        assert!(check(
            &[
                old,
                yielded,
                user(),
                exec("await tools.exec_command({cmd:'cargo build --release'});")
            ],
            "old answer"
        ));
        assert!(
            !check(&[user()], "unknown answer"),
            "missing evidence must not reject a wait"
        );
    }

    #[test]
    fn chatgpt_fresh_wait_may_repeat_an_old_answer_after_a_new_user() {
        let fresh = exec("await tools.mcp__linger__wait_for_user_input(load('reply'));");
        assert!(!check(&[old_wait(), user(), fresh.clone()], "old answer"));
        assert!(check(&[old_wait(), user(), fresh, user()], "old answer"));
        assert!(!check(
            &[
                old_wait(),
                user(),
                exec("await tools.mcp__linger__wait_for_user_input({message:'new answer'});")
            ],
            "new answer"
        ));
    }

    #[test]
    fn chatgpt_direct_wait_and_user_event_obey_turn_boundaries() {
        let call = json!({"type":"response_item","payload":{"type":"function_call","name":"mcp__linger__wait_for_user_input","arguments":json!({"prompt":"old answer"}).to_string()}});
        let user_event =
            json!({"type":"event_msg","payload":{"type":"user_message","message":"next question"}});
        assert!(check(&[call.clone(), user_event], "old answer"));
        assert!(check(
            &[
                call.clone(),
                json!({"type":"event_msg","payload":{
                    "type":"item_completed","item":{"type":"UserMessage","id":"u2"}
                }})
            ],
            "old answer"
        ));
        assert!(!check(&[user(), call], "old answer"));
    }

    #[test]
    fn chatgpt_diagnostics_and_outputs_cannot_revalidate_an_old_wait() {
        let diagnostic = exec("await tools.exec_command({cmd:\"tools.mcp__linger__wait_for_user_input({message:'old answer'})\"});");
        let output = json!({"type":"response_item","payload":{"type":"custom_tool_call_output","output":{"message":"old answer"}}});
        assert!(check(
            &[old_wait(), user(), diagnostic, output],
            "old answer"
        ));
    }

    #[test]
    fn chatgpt_accepted_phone_user_closes_the_rollout_flush_race() {
        let mut old = old_wait();
        old["timestamp"] = json!("2026-10-25T13:33:48.319Z");
        let accepted = crate::mirror::model::iso_utc_to_ms("2026-10-25T23:22:04.724Z");
        assert!(stale_in_records(
            old.to_string().as_bytes(),
            false,
            "old answer",
            accepted
        ));
        old["timestamp"] = json!("2026-10-25T23:22:08.000Z");
        assert!(!stale_in_records(
            old.to_string().as_bytes(),
            false,
            "old answer",
            accepted
        ));
        assert!(!stale_in_records(
            b"partial record",
            true,
            "old answer",
            accepted
        ));
    }

    #[test]
    fn chatgpt_discarding_old_wait_preserves_new_reply_and_other_sessions() {
        let wait = WaitState::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let request = |session: &str, id: &str, message: &str| {
            crate::wait::WaitRequest::from_frame(&json!({"payload":{
                "sessionId":session,"requestId":id,"message":message,"mcpClient":"chatgpt"
            }}))
        };
        wait.enqueue(request("chatgpt-a", "old", "old answer"), None, Some(tx));
        wait.enqueue(request("chatgpt-b", "other", "other answer"), None, None);
        wait.start_replying_from_user("chatgpt-a", "chatgpt-a");
        assert_eq!(
            wait.snapshot(Some("chatgpt-a"))["sessionRuntimeStatuses"]["chatgpt-a"]["status"],
            "waitingUser"
        );
        assert_eq!(
            discard_stale_waits_if(&wait, |session, message| {
                session == "chatgpt-a" && check(&[old_wait(), user()], message)
            }),
            1
        );
        assert_eq!(
            wait.snapshot(Some("chatgpt-a"))["sessionRuntimeStatuses"]["chatgpt-a"]["status"],
            "replying"
        );
        assert!(
            !wait.blocks_new_wait("chatgpt-a"),
            "cleanup must not stop/block the newer turn"
        );
        assert_eq!(wait.pending_request_ids("chatgpt-b"), vec!["other"]);
        assert!(matches!(
            rx.try_recv().unwrap(),
            crate::wait::BridgeReply::Cancel { silent: true, .. }
        ));
        assert_eq!(discard_stale_waits_if(&wait, |_, _| false), 0);
        wait.enqueue(request("chatgpt-a", "fresh", "new answer"), None, None);
        assert_eq!(
            discard_stale_waits_if(&wait, |_, message| check(&[old_wait(), user()], message)),
            0
        );
        assert_eq!(
            wait.snapshot(Some("chatgpt-a"))["sessionRuntimeStatuses"]["chatgpt-a"]["status"],
            "waitingUser"
        );
    }
}
