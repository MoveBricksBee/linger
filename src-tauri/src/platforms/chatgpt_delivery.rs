//! Durable idempotency across the desktop/MCP routing boundary. A queue retry
//! must not deliver an accepted prompt into the next wait of the same chat.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::store::Store;

const FIELD: &str = "chatgptDesktopDeliveries";
const UNKNOWN: &str = "[delivery_unknown] 原消息的发送结果尚未确认，已暂停重发，请先核对原会话";

pub(crate) fn status(store: &Store, session: &str, id: &str) -> Option<Value> {
    let entry = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|s| s.id == session)
            .and_then(|s| s.extra.get(FIELD))
            .and_then(|v| v.get(id))
            .or_else(|| data.sessions.sessions.iter().find(|s|s.id==session)
                .and_then(|s|s.extra.get("chatgptNativeDeliveries")).and_then(|v|v.get(id)))
            .cloned()
    })?;
    match entry["status"].as_str() {
        Some("accepted") => {
            Some(json!({"ok":true,"accepted":true,"requestId":id,"deliveryUnknown":false}))
        }
        Some("sending" | "unknown") => {
            Some(json!({"ok":false,"requestId":id,"deliveryUnknown":true,"error":UNKNOWN}))
        }
        Some("rejected") if entry["error"].is_string() => {
            Some(json!({"ok":false,"deliveryRejected":true,"requestId":id,"error":entry["error"]}))
        }
        _ => None,
    }
}

/// An explicit status check can establish that a pre-submit busy response was
/// definitely unsent, even after the caller reloaded during its write-ahead
/// reservation. Keep the legacy summary API's queue precedence unchanged.
pub(crate) fn query_status(store:&Store,session:&str,id:&str)->Option<Value>{
    status(store,session,id).or_else(||{
        let busy=store.read(|data|data.sessions.sessions.iter().find(|s|s.id==session)
            .and_then(|s|s.extra.get(FIELD)).and_then(|v|v.get(id))
            .is_some_and(|entry|entry["status"]=="rejected"&&!entry["error"].is_string()));
        busy.then(||json!({"ok":false,"deliveryRejected":true,"retryable":true,"requestId":id,
            "error":"原提交当时因客户端繁忙未发出，内容已保留，可重试发送"}))
    })
}

pub(crate) fn once(
    store: &Store,
    session: &str,
    id: Option<&str>,
    text: &str,
    images: &[Value],
    send: impl FnOnce() -> Result<Value, String>,
) -> Result<Value, String> {
    let Some(id) = id else {
        return send();
    };
    if id.is_empty() || id.len() > 256 || id.chars().any(char::is_control) {
        return Err("无效的投递标识".into());
    }
    let fingerprint = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&json!([text, images])).expect("delivery JSON"))
    );
    // Native receipts survive a writer handoff. Their original object-shaped
    // fingerprint differs from the desktop ledger's array-shaped fingerprint.
    let native_fingerprint=format!("{:x}",Sha256::digest(
        serde_json::to_vec(&json!({"text":text,"images":images})).expect("native delivery JSON")));
    let accepted = store.mutate_sessions_if_dirty(|data| {
        let reservation = (|| {
            let s = data
                .sessions
                .iter_mut()
                .find(|s| s.id == session)
                .ok_or("会话不存在")?;
            if let Some(native)=s.extra.get("chatgptNativeDeliveries").and_then(|v|v.get(id)) {
                if native["fingerprint"]!=native_fingerprint { return Err("投递标识已用于另一条消息".to_string()); }
                return if native["status"]=="accepted" {Ok(true)}else{Err(UNKNOWN.to_string())};
            }
            let entries = s.extra.entry(FIELD).or_insert_with(|| json!({}));
            let entries = entries.as_object_mut().ok_or("投递记录损坏")?;
            if let Some(old) = entries.get(id) {
                if old["fingerprint"] != fingerprint {
                    return Err("投递标识已用于另一条消息".to_string());
                }
                match old["status"].as_str() {
                    Some("accepted") => return Ok(true),
                    Some("rejected") => {} // definitely not submitted; explicit retry is safe
                    _ => return Err(UNKNOWN.to_string()),
                }
            }
            entries.insert(
                id.into(),
                json!({"status":"sending","fingerprint":fingerprint}),
            );
            Ok(false)
        })();
        let dirty = matches!(reservation, Ok(false));
        (reservation, dirty)
    })??;
    if accepted {
        return Ok(Value::Bool(true));
    }
    let result = send();
    let state = match &result {
        Ok(value) if *value == Value::Bool(false) => "rejected",
        Ok(_) => "accepted",
        Err(error) if error.contains("delivery_unknown") || error.contains("尚未确认发送结果") => {
            "unknown"
        }
        Err(_) => "rejected",
    };
    if store
        .mutate_sessions(|data| {
            if let Some(entry) = data
                .sessions
                .iter_mut()
                .find(|s| s.id == session)
                .and_then(|s| s.extra.get_mut(FIELD))
                .and_then(|v| v.get_mut(id))
            {
                entry["status"] = json!(state);
                if let Err(error) = &result { entry["error"] = json!(error); }
            }
        })
        .is_err()
    {
        // The reserved 'sending' entry remains conservative after a failed write.
        return Err(UNKNOWN.into());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc,
    };

    fn fixture(name: &str) -> (Store, std::path::PathBuf) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join(".linger-recon/offline-send-loop-20261027/tests")
            .join(format!(
                "{name}-{}-{}",
                std::process::id(),
                crate::store::now_ms()
            ));
        std::fs::create_dir_all(&root).unwrap();
        let store = Store::load(root.clone());
        store.op_upsert_empty_session("chatgpt-test").unwrap();
        (store, root)
    }

    #[test]
    fn ambiguous_api_delivery_survives_restart_without_replaying() {
        let (store, root) = fixture("ambiguous-api");
        let error = super::super::chatgpt_desktop::interpret_send_result(
            &json!({"ok":false,"reason":"delivery-unknown"}),
            super::super::chatgpt_desktop::SendOrigin::Desktop,
        ).unwrap_err();
        assert!(once(&store, "chatgpt-test", Some("api-call"), "question", &[], || Err(error)).is_err());
        drop(store);
        let store = Store::load(root);
        assert_eq!(status(&store, "chatgpt-test", "api-call").unwrap()["deliveryUnknown"], true);
        assert!(once(&store, "chatgpt-test", Some("api-call"), "question", &[], || {
            panic!("An uncertain API call must not be replayed on retry")
        }).unwrap_err().contains("delivery_unknown"));
        store.read(|data| assert!(data.sessions.sessions.iter()
            .find(|session| session.id == "chatgpt-test").unwrap().messages.is_empty()));
    }

    #[test]
    fn rejected_error_survives_restart_but_busy_does_not_override_queue_status() {
        let (store, root) = fixture("rejected-error");
        assert!(once(&store,"chatgpt-test",Some("failed"),"question",&[],
            || Err("desktop connection unavailable".into())).is_err());
        assert_eq!(once(&store,"chatgpt-test",Some("busy"),"question",&[],
            || Ok(json!(false))).unwrap(),json!(false));
        drop(store);
        let store=Store::load(root);
        let result=status(&store,"chatgpt-test","failed").unwrap();
        assert_eq!(result["error"],"desktop connection unavailable");
        assert_eq!(result["deliveryRejected"],true);
        assert_ne!(result["deliveryCancelled"],true);
        assert!(status(&store,"chatgpt-test","busy").is_none());
        let busy=query_status(&store,"chatgpt-test","busy").unwrap();
        assert_eq!(busy["deliveryRejected"],true);assert_eq!(busy["retryable"],true);
        assert_ne!(busy["deliveryUnknown"],true);
        assert_eq!(once(&store,"chatgpt-test",Some("failed"),"question",&[],
            || Ok(json!(true))).unwrap(),json!(true));
        assert_eq!(status(&store,"chatgpt-test","failed").unwrap()["accepted"],true);
    }

    #[test]
    fn accepted_intent_survives_restart_and_never_resolves_another_wait() {
        let (store, root) = fixture("accepted");
        assert_eq!(
            once(&store, "chatgpt-test", Some("one"), "same", &[], || Ok(
                json!(true)
            ))
            .unwrap(),
            json!(true)
        );
        drop(store);
        let store = Store::load(root);
        assert_eq!(
            once(&store, "chatgpt-test", Some("one"), "same", &[], || panic!(
                "must not resolve the next wait"
            ))
            .unwrap(),
            json!(true)
        );
        assert!(once(
            &store,
            "chatgpt-test",
            Some("one"),
            "changed",
            &[],
            || panic!("changed intent")
        )
        .is_err());
        assert_eq!(
            once(&store, "chatgpt-test", Some("two"), "same", &[], || Ok(
                json!(true)
            ))
            .unwrap(),
            json!(true)
        );
        assert_eq!(
            status(&store, "chatgpt-test", "one").unwrap()["accepted"],
            true
        );
    }

    #[test]
    fn busy_can_retry_but_an_unknown_ack_never_replays() {
        let (store, _) = fixture("unknown");
        assert_eq!(
            once(
                &store,
                "chatgpt-test",
                Some("busy"),
                "question",
                &[],
                || Ok(json!(false))
            )
            .unwrap(),
            json!(false)
        );
        assert!(once(
            &store,
            "chatgpt-test",
            Some("busy"),
            "question",
            &[],
            || Err(UNKNOWN.into())
        )
        .is_err());
        assert!(once(
            &store,
            "chatgpt-test",
            Some("busy"),
            "question",
            &[],
            || panic!("unknown send replayed")
        )
        .unwrap_err()
        .contains("delivery_unknown"));
        assert_eq!(
            status(&store, "chatgpt-test", "busy").unwrap()["deliveryUnknown"],
            true
        );
    }

    #[test]
    fn concurrent_retries_cannot_cross_the_reserved_delivery() {
        let (store, _) = fixture("concurrent");
        let store = Arc::new(store);
        let worker = store.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let (entered, ready) = mpsc::channel();
        let (finish, blocked) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            once(
                &worker,
                "chatgpt-test",
                Some("one"),
                "question",
                &[],
                || {
                    count.fetch_add(1, Ordering::SeqCst);
                    entered.send(()).unwrap();
                    blocked.recv().unwrap();
                    Ok(json!(true))
                },
            )
        });
        ready
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(once(
            &store,
            "chatgpt-test",
            Some("one"),
            "question",
            &[],
            || panic!("concurrent replay")
        )
        .is_err());
        finish.send(()).unwrap();
        assert_eq!(thread.join().unwrap().unwrap(), json!(true));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn desktop_mcp_route_does_not_deliver_an_old_queue_item_into_a_new_wait() {
        let (store, _) = fixture("mcp-route");
        let wait = crate::wait::WaitState::default();
        let enqueue = |request: &str| {
            let (tx, rx) = mpsc::channel();
            wait.register_connection(request.into(), None, None);
            wait.set_reply_receipts(request, true);
            wait.enqueue(
                crate::wait::WaitRequest::from_frame(&json!({
                    "sessionId":"chatgpt-test", "requestId":request,
                    "message":"ready", "mcpClient":"ChatGPT"
                })),
                Some(request.into()),
                Some(tx),
            );
            let (observed_tx, observed_rx) = mpsc::channel();
            let state = wait.clone();
            let client = request.to_string();
            std::thread::spawn(move || {
                let frame = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap().to_frame();
                assert_eq!(frame["type"], "resolveChecked");
                let mut receipt = frame["payload"].clone();
                receipt["accepted"] = json!(true);
                assert!(state.acknowledge_reply(&client, &receipt));
                observed_tx.send(frame).unwrap();
            });
            observed_rx
        };
        let first = enqueue("first");
        let send = |id: &str| {
            crate::commands::resolve_chatgpt_reply_with_delivery(
                &store,
                &wait,
                "chatgpt-test",
                "review this".into(),
                vec![],
                super::super::chatgpt_desktop::SendOrigin::Desktop,
                Some(id),
            )
        };
        assert_eq!(send("one").unwrap(), json!(true));
        first
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        let next = enqueue("next");
        assert_eq!(send("one").unwrap(), json!(true));
        assert!(next.try_recv().is_err(), "retry consumed the next MCP wait");
        assert_eq!(wait.pending_request_ids("chatgpt-test"), vec!["next"]);
        assert_eq!(send("two").unwrap(), json!(true));
        next.recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        store.read(|data| {
            let s = data
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "chatgpt-test")
                .unwrap();
            assert_eq!(s.messages.iter().filter(|m| m.role == "user").count(), 2);
        });
    }
}
