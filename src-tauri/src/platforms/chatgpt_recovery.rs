//! Discover running desktop chats before their first Linger tool call. Persist
//! exact thread identities so a restart does not depend on an in-flight MCP wait.
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::Manager;

use crate::store::{Session, Store, WORKSPACE_SOURCE_AUTHORITATIVE};
use crate::wait::WaitState;

const SNAPSHOT: &str = include_str!("chatgpt_recovery.js");
const SEND_RECEIPT: &str = include_str!("chatgpt_send_receipt.js");
const LIFECYCLE: &str = include_str!("chatgpt_lifecycle_ui.js");

fn first_send_receipt_key(session: &Session) -> Option<&str> {
    if !session.id.starts_with("chatgpt-draft-")
        || session.extra.get("platform").and_then(Value::as_str) != Some("chatgpt")
        || session.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent")
        || session.extra.get("chatgptThreadId").and_then(Value::as_str).is_some_and(|id| !id.is_empty())
        || session.extra.get("pageThreadId").and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty() && !super::chatgpt_identity::is_provisional_thread_id(id))
        || !session.messages.iter().any(|message| message.role == "user") { return None; }
    let receipt = session.extra.get("chatgptFirstSend")?;
    if receipt["at"].as_i64().map_or(true, |at| at <= 0) { return None; }
    receipt["receiptKey"].as_str()
        .filter(|key| !key.is_empty() && key.len() <= 256 && !key.chars().any(char::is_control))
}

fn recovery_expression(store: &Store) -> String {
    let keys = store.read(|data| data.sessions.sessions.iter().filter_map(first_send_receipt_key)
        .map(str::to_owned).collect::<BTreeSet<_>>());
    format!("(async () => {{ const lifecycle = {LIFECYCLE}; \
        const snapshot = await ({SNAPSHOT})(thread => lifecycle({{stopThread: thread}})); \
        const receipt = {SEND_RECEIPT}; const keys = {}; \
        snapshot.sendReceipts = keys.map(key => ({{key, ...receipt({{key, action:'identity'}})}})); \
        return snapshot; }})()", json!(keys))
}

// The durable first-send key points to the exact renderer submission, even if
// CDP timed out before the backend identity arrived. Never inspect another
// active page or send again to recover that identity.
fn bind_send_receipts(store: &Store, rows: &[Value]) -> Result<usize, String> {
    let mut bindings = BTreeMap::<String, BTreeSet<String>>::new();
    for row in rows {
        if !matches!(row["state"].as_str(), Some("pending" | "done")) || row["result"]["ok"] != true { continue; }
        let Some(key) = row["key"].as_str() else { continue; };
        let Some(thread) = row["result"]["threadId"].as_str().map(|id| id.strip_prefix("local:").unwrap_or(id)).filter(|id|
            super::chatgpt_desktop::thread_uuid(id).as_deref() == Some(*id)) else { continue; };
        bindings.entry(key.to_owned()).or_default().insert(thread.to_owned());
    }
    if bindings.is_empty() { return Ok(0); }
    store.mutate_sessions_if_dirty(|data| {
        let mut bound = 0;
        for (key, threads) in &bindings {
            let Some(thread) = threads.iter().next().filter(|_| threads.len() == 1) else { continue; };
            if bindings.values().flatten().filter(|id| *id == thread).count() != 1
                || data.deleted_sessions.iter().any(|row| matches(&row.session, thread)) { continue; }
            let candidates = data.sessions.iter().enumerate().filter(|(_, session)|
                first_send_receipt_key(session) == Some(key.as_str())).map(|(index, _)| index).collect::<Vec<_>>();
            let [index] = candidates.as_slice() else { continue; };
            bound += usize::from(super::chatgpt_identity::bind_confirmed_thread(&mut data.sessions[*index], thread).unwrap_or(false));
        }
        (bound, bound > 0)
    })
}

fn matches(session: &Session, thread: &str) -> bool {
    (super::is_chatgpt_id(&session.id)
        || session.extra.get("platform").and_then(Value::as_str) == Some("chatgpt"))
        && (session.extra.get("chatgptThreadId").and_then(Value::as_str) == Some(thread)
            || session.extra.get("pageThreadId").and_then(Value::as_str) == Some(thread)
            || session.id == format!("chatgpt-{thread}"))
}

// The sidebar owns both keys on the same row. Use that exact association,
// including for image sends whose native payload differs from the phone bubble.
// Resolve before discovery so a list-only phone never needs to open the chat.
fn bind_client_threads(store: &Store, rows: &[Value]) -> Result<usize, String> {
    let mut bindings = BTreeMap::<String, BTreeSet<(String, String)>>::new();
    for row in rows {
        let Some(thread) = row["id"].as_str().filter(|id|
            super::chatgpt_desktop::thread_uuid(id).as_deref() == Some(*id)) else { continue; };
        let Some(local) = row["clientThreadId"].as_str() else { continue; };
        let local = local.strip_prefix("local:").unwrap_or(local);
        if !super::chatgpt_identity::is_provisional_thread_id(local) { continue; }
        let Some(cwd) = row["cwd"].as_str() else { continue; };
        let crate::commands::workspace::WorkspaceClaim::Authoritative(cwd) =
            crate::commands::workspace::claim_from_grok_cli_cwd(cwd) else { continue; };
        bindings.entry(local.to_owned()).or_default().insert((thread.to_owned(), cwd));
    }
    if bindings.is_empty() { return Ok(0); }
    store.mutate_sessions_if_dirty(|data| {
        let mut bound = 0;
        for (local, claims) in &bindings {
            let Some((thread, cwd)) = claims.iter().next().filter(|_| claims.len() == 1) else { continue; };
            // Neither key may identify two different rows, even with equal titles.
            if bindings.values().flatten().filter(|(id, _)| id == thread).count() != 1
                || data.deleted_sessions.iter().any(|s| super::chatgpt_identity::matches(&s.session, thread)) {
                continue;
            }
            let candidates = data.sessions.iter().enumerate().filter(|(_, session)| {
                session.id.starts_with("chatgpt-draft-")
                    && session.extra.get("platform").and_then(Value::as_str) == Some("chatgpt")
                    && session.extra.get("pageThreadId").and_then(Value::as_str)
                        .is_some_and(|id| id.strip_prefix("local:").unwrap_or(id) == local)
            }).map(|(index, _)| index).collect::<Vec<_>>();
            let [index] = candidates.as_slice() else { continue; };
            let session = &mut data.sessions[*index];
            if session.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent")
                || session.workspace_source.as_deref() != Some(WORKSPACE_SOURCE_AUTHORITATIVE)
                || !session.workspace.as_deref().is_some_and(|path| crate::commands::same_workspace(path, cwd))
                || session.extra.get("chatgptThreadId").and_then(Value::as_str)
                    .is_some_and(|id| !id.is_empty() && id != thread)
                || session.extra.get("chatgptFirstSend").and_then(|v| v["at"].as_i64()).map_or(true, |at| at <= 0)
                || !session.messages.iter().any(|message| message.role == "user") {
                continue;
            }
            bound += usize::from(super::chatgpt_identity::bind_confirmed_thread(session, thread).unwrap_or(false));
        }
        (bound, bound > 0)
    })
}

fn sync(store: &Store, wait: &WaitState, snapshot: &Value) -> Result<bool, String> {
    let Some(rows) = snapshot["threads"].as_array() else {
        return Ok(false);
    };
    let mut changed = bind_send_receipts(store, snapshot["sendReceipts"].as_array().map(Vec::as_slice).unwrap_or(&[]))? > 0;
    changed |= bind_client_threads(store, rows)? > 0;
    changed |= super::chatgpt_identity::reconcile(store, wait)? > 0;
    for row in rows {
        let Some(thread) = row["id"]
            .as_str()
            .filter(|id| super::chatgpt_desktop::thread_uuid(id).as_deref() == Some(*id))
        else {
            continue;
        };
        let native_idle_at = row["nativeIdleAt"].as_i64().filter(|at| *at > 0);
        let running = match row["state"].as_str() {
            Some("loading") => native_idle_at.is_none(),
            Some("idle" | "error" | "paused" | "interrupted") => false,
            _ => continue, // Missing/unknown status is never interpreted as stopped.
        };
        let existing = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .filter(|s| matches(s, thread))
                .map(|s| s.id.clone())
                .collect::<Vec<_>>()
        });
        // More than one binding is ambiguous; do not change either conversation.
        if existing.len() > 1 {
            continue;
        }
        if running {
            if let Some(id) = existing.first() {
                // A loading badge alone cannot override a wait. A new native
                // user record, however, proves an earlier wait was superseded.
                // Do this for both desktop and shared-owner conversations,
                // including after ingress already consumed that user record.
                changed |= super::chatgpt_wait_turn::discard_stale_session_waits(store, wait, id) > 0;
            }
        }
        if let Some(id)=existing.first().filter(|id|super::chatgpt_native::is_silent(store,id)){
            // A completed shared session may be started directly in the desktop
            // after Linger restarts. Wake a read-only native observer; only its
            // exact-owner snapshot may publish liveness, never this sidebar.
            if running{let _=super::chatgpt_native::observe_shared_session(store,wait,id);}
            continue;
        }
        let id = if let Some(id) = existing.first() {
            id.clone()
        } else {
            if !running {
                continue;
            }
            let deleted = store.read(|data| {
                data.sessions
                    .deleted_sessions
                    .iter()
                    .any(|entry| matches(&entry.session, thread))
            });
            if deleted {
                continue;
            }
            let Some(cwd) = row["cwd"].as_str() else {
                continue;
            };
            let crate::commands::workspace::WorkspaceClaim::Authoritative(cwd) =
                crate::commands::workspace::claim_from_grok_cli_cwd(cwd)
            else {
                continue;
            };
            let title = row["title"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(thread);
            // One write for the whole seed: the first frame is already grouped.
            let resolved = store.mutate_sessions_if_dirty(|data| {
                let result = (|| {
                    let id = super::chatgpt_identity::resolve(data, thread)?;
                    if data.sessions.iter().any(|s| s.id == id) {
                        return Some((id, false));
                    }
                    if super::chatgpt_desktop::first_send_awaiting_identity(data, &cwd) {
                        return None;
                    }
                    let session: Session = serde_json::from_value(json!({
                        "id":id,"title":title,"title_provisional":true,"platform":"chatgpt",
                        "workspace":cwd,"workspace_source":WORKSPACE_SOURCE_AUTHORITATIVE,
                        "chatgptThreadId":thread,"pageThreadId":thread,"draft":false,"messages":[]
                    }))
                    .expect("desktop discovery session");
                    data.sessions.push(session);
                    Some((id, true))
                })();
                let dirty = result.as_ref().is_some_and(|(_, created)| *created);
                (result, dirty)
            })?;
            let Some((id, created)) = resolved else { continue; };
            changed |= created;
            id
        };
        // Wait tools own waitingUser. Active send watchers own their completion.
        if !wait.pending_request_ids(&id).is_empty() || super::chatgpt_desktop::is_generating(&id) {
            continue;
        }
        if running {
            changed |= wait.note_external_activity(&id, crate::store::now_ms());
        } else if let Some(checked_at) = native_idle_at {
            changed |= wait.end_replying_before(&id, checked_at);
        } else {
            if matches!(row["state"].as_str(), Some("paused" | "interrupted")) {
                changed |= super::chatgpt_resume::mark_paused(store, &id, "interrupted", true)?;
            }
            if matches!(row["state"].as_str(), Some("paused" | "interrupted")) && wait.is_replying(&id) {
                wait.abort_session_waits(&id);
                changed = true;
            }
            changed |= wait.end_replying(&id);
        }
    }
    Ok(changed)
}

pub fn spawn(app: tauri::AppHandle) {
    let _ = std::thread::Builder::new()
        .name("chatgpt-recovery".into())
        .spawn(move || loop {
            // Stored exact identities can be repaired even while CDP is offline.
            if super::chatgpt_identity::reconcile(&app.state::<Store>(), &app.state::<WaitState>())
                .unwrap_or(0) > 0 {
                crate::bridge::request_state_push();
            }
            // No ensure_debug_port: recovery must never restart the running client.
            let snapshot =
                super::grok_bot_cdp::list_page_targets(super::chatgpt_desktop::cdp_port())
                    .ok()
                    .and_then(|targets| {
                        targets.into_iter().find(|target| {
                            target.url.split(['?', '#']).next() == Some("app://-/index.html")
                        })
                    })
                    .and_then(|target| super::grok_bot_cdp::eval_ws(&target.ws_url,
                        &recovery_expression(&app.state::<Store>())).ok());
            if let Some(snapshot) = snapshot {
                if sync(&app.state::<Store>(), &app.state::<WaitState>(), &snapshot)
                    .unwrap_or(false)
                {
                    crate::bridge::request_state_push();
                }
                // A persisted first message has no waiter or window-release
                // event after restart. A healthy desktop snapshot must also
                // wake those queues, even when no session status changed.
                super::chatgpt_desktop::dispatch_queued_phone_replies();
            }
            std::thread::sleep(Duration::from_secs(2));
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    const B: &str = "11111111-2222-3333-4444-555555555555";
    fn snapshot(thread: &str, state: &str) -> Value {
        json!({"threads":[{"id":thread,"state":state,"cwd":"C:/projects/recovery","title":"Running chat"}]})
    }

    #[test]
    fn native_terminal_check_clears_stale_loading_without_stopping_a_newer_turn() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-recovery-terminal-"));
        let store = Store::load(dir.clone());
        let id = format!("chatgpt-{A}");
        store.op_upsert_empty_session(&id).unwrap();
        let checked_at = crate::store::now_ms();
        let mut desktop = snapshot(A, "loading");
        desktop["threads"][0]["nativeIdleAt"] = json!(checked_at);

        let stale = WaitState::default();
        assert!(stale.note_external_activity(&id, checked_at - 1));
        assert!(sync(&store, &stale, &desktop).unwrap());
        assert!(!stale.is_replying(&id));
        assert!(!sync(&store, &stale, &desktop).unwrap());

        let newer = WaitState::default();
        assert!(newer.note_external_activity(&id, checked_at + 1));
        assert!(!sync(&store, &newer, &desktop).unwrap());
        assert!(newer.is_replying(&id));

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn repaired_paused_sidebar_clears_replying_without_reviving_or_touching_waits() {
        let dir = std::env::temp_dir().join(format!("linger-recovery-paused-{}-{}", std::process::id(), crate::store::now_ms()));
        let store = Store::load(dir.clone());
        let wait = WaitState::default();
        let id = format!("chatgpt-{A}");
        let waiting = format!("chatgpt-{B}");
        for session in [&id, &waiting] { store.op_upsert_empty_session(session).unwrap(); }
        for state in ["paused", "interrupted"] {
            wait.start_replying_from_user(&id, &id);
            assert!(sync(&store, &wait, &snapshot(A, state)).unwrap());
            assert!(!wait.is_replying(&id));
            assert!(!sync(&store, &wait, &snapshot(A, state)).unwrap());
            assert!(!sync(&store, &wait, &snapshot(A, "loading")).unwrap(),
                "stale sidebar loading cannot relight a paused turn");
        }
        wait.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "sessionId":waiting,"requestId":"real-repair-wait","mcpClient":"chatgpt","message":"ready"}})), None, None);
        assert!(!sync(&store, &wait, &snapshot(B, "paused")).unwrap());
        assert!(wait.has_pending_for_session(&waiting));
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn chatgpt_boot_restore_requires_live_evidence_but_preserves_waits_and_other_clients() {
        let dir = std::env::temp_dir().join(format!(
            "linger-recovery-stale-{}-{}", std::process::id(), crate::store::now_ms()
        ));
        let store = Store::load(dir.clone());
        let canonical = format!("chatgpt-{A}");
        let waiting = format!("chatgpt-{B}");
        let alias = "mcp-legacy-chatgpt";
        let cursor = "22222222-3333-4444-5555-666666666666";
        for id in [&canonical, &waiting, alias, cursor] {
            store.op_upsert_empty_session(id).unwrap();
        }
        store.mutate_sessions(|data| {
            let session = data.sessions.iter_mut().find(|s| s.id == alias).unwrap();
            session.extra.insert("platform".into(), json!("chatgpt"));
        }).unwrap();
        let before = WaitState::default();
        before.enable_replying_persist(dir.join("replying.json"));
        for id in [&canonical, alias, cursor] {
            before.start_replying_from_user(id, id);
        }
        before.enqueue(crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "sessionId":waiting,"requestId":"wait-restart-stale",
            "mcpClient":"chatgpt","message":"a real pending reply"}})), None, None);

        let restarted = WaitState::default();
        restarted.enable_replying_persist(dir.join("replying.json"));
        super::super::grok::restore_persisted_wait_state(&store, &restarted);
        assert!(!restarted.is_replying(&canonical));
        assert!(!restarted.is_replying(alias));
        assert!(restarted.is_replying(cursor), "Other clients retain their boot recovery");
        assert!(restarted.has_pending_for_session(&waiting));
        assert_eq!(restarted.snapshot(None)["sessionRuntimeStatuses"][&waiting]["status"], "waitingUser");
        assert!(!sync(&store, &restarted, &json!({"threads":[]})).unwrap());
        assert!(!sync(&store, &restarted, &snapshot(A, "unknown")).unwrap());
        assert!(!restarted.is_replying(&canonical));

        assert!(sync(&store, &restarted, &snapshot(A, "loading")).unwrap(),
            "A live desktop status can restore a genuinely running turn");
        assert!(restarted.is_replying(&canonical));
        assert!(sync(&store, &restarted, &snapshot(A, "idle")).unwrap());
        assert!(!restarted.is_replying(&canonical));
        assert!(!sync(&store, &restarted, &snapshot(B, "idle")).unwrap());
        assert!(restarted.has_pending_for_session(&waiting));
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn chatgpt_first_send_sidebar_binds_image_draft_without_opening_its_chat() {
        for prefix in ["client-new-thread:", "local:client-new-thread:"] {
            let dir = std::env::temp_dir().join(crate::store::gen_id("linger-sidebar-first-send-"));
            std::fs::create_dir_all(&dir).unwrap();
            let store = Store::load(dir.clone());
            let wait = WaitState::default();
            let created = super::super::chatgpt_desktop::create_session(&store, &dir.to_string_lossy()).unwrap();
            let id = created["sessionId"].as_str().unwrap().to_owned();
            assert!(store.session_workspace_is_authoritative(&id));
            let body = "![original.png](data:image/png;base64,AAAA)\n\nExplain";
            store.op_append_message_with(&id, "user".into(), body.into(), false, |session| {
                session.extra.insert("draft".into(), json!(false));
                session.extra.insert("pageThreadId".into(), json!(format!("{prefix}{B}")));
                session.extra.insert("chatgptFirstSend".into(), json!({"body":"Explain","at":crate::store::now_ms()}));
                session.extra.insert("preferredModel".into(), json!("chosen-model"));
            }).unwrap();
            wait.start_replying_from_user(&id, &id);
            let mut native = snapshot(A, "loading");
            native["threads"][0]["cwd"] = json!(dir);
            native["threads"][0]["clientThreadId"] = json!(format!("local:client-new-thread:{B}"));
            // Native sidebar groups can expose the same row twice.
            let duplicate = native["threads"][0].clone();
            native["threads"].as_array_mut().unwrap().push(duplicate);
            assert!(sync(&store, &wait, &native).unwrap());
            assert!(!sync(&store, &wait, &native).unwrap());
            store.read(|data| {
                assert_eq!(data.sessions.sessions.len(), 1);
                let session = &data.sessions.sessions[0];
                assert_eq!(session.id, id);
                assert_eq!(session.extra["chatgptThreadId"], A);
                assert_eq!(session.extra["pageThreadId"], A);
                assert_eq!(session.extra["preferredModel"], "chosen-model");
                assert_eq!(session.messages.len(), 1);
                assert_eq!(session.messages[0].body, body);
                assert_eq!(data.sessions.active_session_id.as_deref(), Some(id.as_str()));
            });
            assert!(wait.is_replying(&id));
            assert!(!wait.is_replying(&format!("chatgpt-{A}")));
            drop(store);
            let restored = Store::load(dir.clone());
            assert_eq!(restored.read(|data| data.sessions.sessions.len()), 1);
            assert_eq!(restored.read(|data| data.sessions.sessions[0].extra["chatgptThreadId"].clone()), A);
            drop(restored);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn chatgpt_first_send_sidebar_rejects_ambiguous_or_conflicting_local_bindings() {
        const C: &str = "22222222-3333-4444-5555-666666666666";
        for variant in 0..12 {
            let dir = std::env::temp_dir().join(crate::store::gen_id("linger-sidebar-binding-guard-"));
            std::fs::create_dir_all(&dir).unwrap();
            let store = Store::load(dir.clone());
            let created = super::super::chatgpt_desktop::create_session(&store, &dir.to_string_lossy()).unwrap();
            let id = created["sessionId"].as_str().unwrap().to_owned();
            assert!(store.session_workspace_is_authoritative(&id));
            store.op_append_message_with(&id, "user".into(), "Explain".into(), false, |session| {
                session.extra.insert("draft".into(), json!(false));
                session.extra.insert("pageThreadId".into(), json!(format!("client-new-thread:{B}")));
                session.extra.insert("chatgptFirstSend".into(), json!({"body":"Explain","at":crate::store::now_ms()}));
            }).unwrap();
            let mut native = snapshot(A, "loading");
            native["threads"][0]["cwd"] = json!(dir);
            native["threads"][0]["clientThreadId"] = json!(format!("local:client-new-thread:{B}"));
            match variant {
                0 => native["threads"][0]["clientThreadId"] = json!(format!("local:client-new-thread:{C}")),
                1 => native["threads"][0]["cwd"] = Value::Null,
                2 => native["threads"][0]["cwd"] = json!("C:/another/project"),
                3 => store.mutate_sessions(|data| {
                    let mut duplicate = data.sessions[0].clone();
                    duplicate.id = "chatgpt-draft-another".into();
                    data.sessions.push(duplicate);
                }).unwrap(),
                4 | 5 => {
                    let mut duplicate = native["threads"][0].clone();
                    if variant == 4 { duplicate["id"] = json!(C); }
                    else { duplicate["clientThreadId"] = json!(format!("local:client-new-thread:{C}")); }
                    native["threads"].as_array_mut().unwrap().push(duplicate);
                }
                6 => store.mutate_sessions(|data| { data.sessions[0].extra.remove("chatgptFirstSend"); }).unwrap(),
                7 => store.mutate_sessions(|data| { data.sessions[0].extra.insert("chatgptTransport".into(), json!("silent")); }).unwrap(),
                8 => store.mutate_sessions(|data| { data.sessions[0].extra.insert("chatgptThreadId".into(), json!(C)); }).unwrap(),
                9 => native["threads"][0]["clientThreadId"] = Value::Null,
                10 => store.mutate_sessions(|data| { data.sessions[0].messages.clear(); }).unwrap(),
                _ => store.mutate_sessions(|data| { data.sessions[0].workspace_source = None; }).unwrap(),
            }
            assert_eq!(bind_client_threads(&store, native["threads"].as_array().unwrap()).unwrap(), 0, "variant {variant}");
            store.read(|data| {
                let session = data.sessions.sessions.iter().find(|s| s.id == id).unwrap();
                assert_eq!(session.extra["pageThreadId"], format!("client-new-thread:{B}"), "variant {variant}");
                assert_ne!(session.extra.get("chatgptThreadId"), Some(&json!(A)), "variant {variant}");
            });
            drop(store);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn chatgpt_first_send_late_receipt_binds_without_sidebar_or_payload_guessing() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-late-receipt-"));
        let store = Store::load(dir.clone());
        let wait = WaitState::default();
        let created = super::super::chatgpt_desktop::create_session(&store, &dir.to_string_lossy()).unwrap();
        let id = created["sessionId"].as_str().unwrap().to_owned();
        store.op_append_message_with(&id, "user".into(), "![original](data:image/png;base64,AAAA)\n\nExplain".into(), false, |session| {
            session.extra.insert("chatgptFirstSend".into(), json!({"body":"Explain","at":1,"receiptKey":"exact-first-send"}));
        }).unwrap();
        // No sidebar row, and the native client may have recompressed images.
        // The receipt key, rather than payload similarity, proves this owner.
        let mut snapshot = json!({"threads":[],"sendReceipts":[{
            "key":"exact-first-send","state":"pending","result":{"ok":true,"threadId":A}
        }]});
        snapshot["sendReceipts"][0]["result"]["threadId"] = json!(format!("local:{A}"));
        assert!(sync(&store, &wait, &snapshot).unwrap());
        store.read(|data| {
            assert_eq!(data.sessions.sessions.len(), 1);
            let row = &data.sessions.sessions[0];
            assert_eq!(row.id, id);
            assert_eq!(row.extra["chatgptThreadId"], A);
            assert_eq!(row.extra["pageThreadId"], A);
            assert_eq!(row.extra["draft"], false);
            assert_eq!(row.messages.len(), 1);
        });
        assert!(!sync(&store, &wait, &snapshot).unwrap());
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn chatgpt_first_send_late_receipt_rejects_weak_and_conflicting_claims() {
        for variant in 0..13 {
            let dir = std::env::temp_dir().join(crate::store::gen_id("linger-receipt-guard-"));
            let store = Store::load(dir.clone());
            let wait = WaitState::default();
            let base = json!({"id":"chatgpt-draft-receipt","title":"First question","platform":"chatgpt",
                "pageThreadId":"","draft":true,"messages":[{"id":"phone-user","role":"user","ts":1,"body":"Explain"}],
                "chatgptFirstSend":{"body":"Explain","at":1,"receiptKey":"owned-key"}});
            store.mutate_sessions(|data| {data.sessions = serde_json::from_value(json!([base.clone()])).unwrap();}).unwrap();
            let mut snapshot = json!({"threads":[],"sendReceipts":[{
                "key":"owned-key","state":"done","result":{"ok":true,"threadId":A}
            }]});
            match variant {
                0 => snapshot["sendReceipts"][0]["key"] = json!("different-send"),
                1 => snapshot["sendReceipts"][0]["state"] = json!("missing"),
                2 => snapshot["sendReceipts"][0]["result"]["ok"] = json!(false),
                3 => snapshot["sendReceipts"][0]["result"]["threadId"] = json!(format!("client-new-thread:{A}")),
                4 => snapshot["sendReceipts"][0]["result"]["threadId"] = json!(""),
                5 => store.mutate_sessions(|data| {data.sessions[0].extra.insert("pageThreadId".into(),json!(B));}).unwrap(),
                6 => store.mutate_sessions(|data| {data.sessions[0].extra.insert("chatgptThreadId".into(),json!(B));}).unwrap(),
                7 => store.mutate_sessions(|data| {
                    let mut other = base.clone(); other["id"] = json!("chatgpt-draft-conflicting-receipt");
                    data.sessions.push(serde_json::from_value(other).unwrap());
                }).unwrap(),
                8 => snapshot["sendReceipts"].as_array_mut().unwrap().push(json!({
                    "key":"owned-key","state":"done","result":{"ok":true,"threadId":B}
                })),
                9 => {
                    store.mutate_sessions(|data| {
                        let mut other = base.clone(); other["id"] = json!("chatgpt-draft-other-key");
                        other["chatgptFirstSend"]["receiptKey"] = json!("other-key");
                        data.sessions.push(serde_json::from_value(other).unwrap());
                    }).unwrap();
                    snapshot["sendReceipts"].as_array_mut().unwrap().push(json!({
                        "key":"other-key","state":"done","result":{"ok":true,"threadId":A}
                    }));
                },
                10 => {
                    store.mutate_sessions(|data| {data.sessions.push(serde_json::from_value(json!({
                        "id":format!("chatgpt-{A}"),"title":"Deleted","platform":"chatgpt","chatgptThreadId":A,"messages":[]
                    })).unwrap());}).unwrap();
                    store.op_delete_session(&format!("chatgpt-{A}")).unwrap();
                },
                11 => store.mutate_sessions(|data| {data.sessions[0].extra.insert("chatgptTransport".into(),json!("silent"));}).unwrap(),
                _ => store.mutate_sessions(|data| {data.sessions[0].messages.clear();}).unwrap(),
            }
            assert!(!sync(&store, &wait, &snapshot).unwrap(), "variant {variant}");
            store.read(|data| {
                assert_ne!(data.sessions.sessions[0].extra.get("chatgptThreadId"), Some(&json!(A)), "variant {variant}");
            });
            drop(store);
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn chatgpt_recovery_does_not_seed_a_second_row_during_first_send() {
        let dir = std::env::temp_dir().join(format!("linger-recovery-first-{}-{}",std::process::id(),crate::store::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::load(dir.clone());
        let wait = WaitState::default();
        let draft = super::super::chatgpt_desktop::create_session(&store, &dir.to_string_lossy()).unwrap();
        let id = draft["sessionId"].as_str().unwrap();
        let mut row = snapshot(A, "loading");
        row["threads"][0]["cwd"] = json!(dir);
        super::super::chatgpt_desktop::test_with_window_claim(id, || {
            assert!(!sync(&store, &wait, &row).unwrap());
            assert_eq!(store.read(|data| data.sessions.sessions.len()), 1);
        });
        store.mutate_sessions(|data| {
            data.sessions[0].extra.insert("chatgptFirstSend".into(), json!({"body":"first","at":crate::store::now_ms()}));
        }).unwrap();
        assert!(!sync(&store, &wait, &row).unwrap(), "wait for exact rollout evidence after UI submit returns");
        assert_eq!(store.read(|data| data.sessions.sessions.len()), 1);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn chatgpt_client_draft_recovery_waits_for_identity_in_both_local_key_formats() {
        let dir = std::env::temp_dir().join(format!("linger-recovery-local-key-{}-{}",std::process::id(),crate::store::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::load(dir.clone());
        let wait = WaitState::default();
        let draft = super::super::chatgpt_desktop::create_session(&store, &dir.to_string_lossy()).unwrap();
        let id = draft["sessionId"].as_str().unwrap();
        let mut row = snapshot(A, "loading");
        row["threads"][0]["cwd"] = json!(dir);
        for prefix in ["client-new-thread:", "local:client-new-thread:"] {
            store.mutate_sessions(|data| {
                let draft = data.sessions.iter_mut().find(|s| s.id == id).unwrap();
                draft.extra.insert("draft".into(), json!(false));
                draft.extra.insert("pageThreadId".into(), json!(format!("{prefix}{B}")));
                draft.extra.insert("chatgptFirstSend".into(), json!({"body":"first","at":crate::store::now_ms()}));
            }).unwrap();
            assert!(!sync(&store, &wait, &row).unwrap(), "{prefix}: an accepted local key still awaits exact rollout identity");
            assert_eq!(store.read(|data| data.sessions.sessions.len()), 1);
        }
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restart_discovers_before_first_wait_and_reuses_exact_binding() {
        let dir = std::env::temp_dir().join(format!(
            "linger-recovery-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::load(dir.clone());
        let wait = WaitState::default();
        let snapshot = |thread: &str, state: &str| {
            let mut row = snapshot(thread, state);
            row["threads"][0]["cwd"] = json!(dir);
            row
        };
        assert!(sync(&store, &wait, &snapshot(A, "loading")).unwrap());
        let id = format!("chatgpt-{A}");
        assert!(wait.is_replying(&id));
        assert!(!sync(&store, &wait, &snapshot(A, "loading")).unwrap());
        drop(store);
        let store = Store::load(dir.clone());
        let restarted = WaitState::default();
        assert!(sync(&store, &restarted, &snapshot(A, "loading")).unwrap());
        store.read(|data| {
            assert_eq!(data.sessions.sessions.len(), 1);
            let s = &data.sessions.sessions[0];
            assert_eq!(
                s.workspace.as_deref(),
                Some(crate::commands::workspace::normalize_path(&dir).as_str())
            );
            assert_eq!(s.extra["chatgptThreadId"], A);
        });
        // Unknown / absent snapshots do not clear running, explicit idle does.
        assert!(!sync(&store, &restarted, &snapshot(A, "unknown")).unwrap());
        assert!(restarted.is_replying(&id));
        assert!(!sync(&store, &restarted, &json!({"threads":[]})).unwrap());
        assert!(sync(&store, &restarted, &snapshot(A, "idle")).unwrap());
        assert!(!restarted.is_replying(&id));
        assert!(!sync(&store, &restarted, &snapshot(B, "idle")).unwrap());
        store.op_delete_session(&id).unwrap();
        assert!(!sync(&store, &restarted, &snapshot(A, "loading")).unwrap());
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pending_wait_and_explicit_stop_take_priority_over_loading_badge() {
        let dir = std::env::temp_dir().join(format!(
            "linger-recovery-wait-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let store = Store::load(dir.clone());
        let wait = WaitState::default();
        store.op_upsert_empty_session("mcp-123-1").unwrap();
        store
            .mutate_sessions(|data| {
                data.sessions[0]
                    .extra
                    .insert("platform".into(), json!("chatgpt"));
                data.sessions[0]
                    .extra
                    .insert("chatgptThreadId".into(), json!(A));
            })
            .unwrap();
        let request = crate::wait::WaitRequest::from_frame(&json!({"payload":{
            "requestId":"mcp-wait-recovery","sessionId":"mcp-123-1","mcpClient":"chatgpt","message":"done"}}));
        wait.enqueue(request, None, None);
        assert!(!sync(&store, &wait, &snapshot(A, "loading")).unwrap());
        assert!(!wait.is_replying("mcp-123-1"));
        assert_eq!(wait.pending_request_ids("mcp-123-1").len(), 1);
        wait.abort_session_waits("mcp-123-1");
        assert!(!sync(&store, &wait, &snapshot(A, "loading")).unwrap());
        store.read(|data| assert_eq!(data.sessions.sessions.len(), 1));
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}
