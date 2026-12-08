//! A writable bridge socket is not evidence of a live MCP caller. During lease
//! renewal the bridge may have no attached call, so desktop sends need a receipt
//! before committing a user bubble or the durable "accepted" delivery record.
use super::*;
use std::time::Duration;

#[derive(Debug)]
pub(super) struct PendingReceipt {
    client: String,
    request: String,
    pub(super) session: String,
    tx: Option<mpsc::Sender<bool>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn fixture(supported: bool) -> (WaitState, mpsc::Receiver<BridgeReply>) {
        let state = WaitState::default();
        state.register_connection("bridge".into(), None, None);
        state.set_reply_receipts("bridge", supported);
        let (tx, rx) = mpsc::channel();
        state.enqueue(
            WaitRequest::from_frame(&json!({"requestId":"wait-1",
            "sessionId":"chatgpt-receipt", "mcpClient":"chatgpt", "message":"answer"})),
            Some("bridge".into()),
            Some(tx),
        );
        (state, rx)
    }

    fn submit(state: WaitState) -> thread::JoinHandle<Result<Option<String>, String>> {
        thread::spawn(move || {
            state.resolve_front_confirmed_with_timeout(
                "chatgpt-receipt",
                "next question".into(),
                vec![json!({"data":"pixels"})],
                Duration::from_millis(150),
            )
        })
    }

    fn checked(rx: &mpsc::Receiver<BridgeReply>) -> Value {
        let frame = rx.recv_timeout(Duration::from_secs(1)).unwrap().to_frame();
        assert_eq!(frame["type"], "resolveChecked");
        assert_eq!(frame["payload"]["text"], "next question");
        assert_eq!(frame["payload"]["images"][0]["data"], "pixels");
        frame["payload"].clone()
    }

    #[test]
    fn confirmed_reply_requires_exact_client_request_and_session_receipt() {
        let (state, rx) = fixture(true);
        let task = submit(state.clone());
        let mut payload = checked(&rx);
        payload["accepted"] = json!(true);
        assert!(!state.is_replying("chatgpt-receipt"));
        assert!(state.grok_send_should_queue("chatgpt-receipt"));
        assert_eq!(
            state
                .resolve_front_confirmed("chatgpt-receipt", "racing send".into(), vec![])
                .unwrap(),
            None
        );
        assert!(!state.acknowledge_reply("other-client", &payload));
        for field in ["requestId", "sessionId", "receiptId"] {
            let mut wrong = payload.clone();
            wrong[field] = json!("wrong");
            assert!(!state.acknowledge_reply("bridge", &wrong));
        }
        assert!(state.acknowledge_reply("bridge", &payload));
        assert!(!state.acknowledge_reply("bridge", &payload));
        assert_eq!(task.join().unwrap().unwrap().as_deref(), Some("wait-1"));
        assert!(state.is_replying("chatgpt-receipt"));
    }

    #[test]
    fn detached_caller_rejection_allows_fallback_without_claiming_delivery() {
        let (state, rx) = fixture(true);
        let task = submit(state.clone());
        let mut payload = checked(&rx);
        payload["accepted"] = json!(false);
        assert!(state.acknowledge_reply("bridge", &payload));
        assert_eq!(task.join().unwrap().unwrap(), None);
        assert!(!state.is_replying("chatgpt-receipt"));
        assert!(!state.has_pending_for_session("chatgpt-receipt"));
    }

    #[test]
    fn missing_receipt_is_unknown_and_late_receipts_cannot_change_it() {
        let (state, rx) = fixture(true);
        let task = submit(state.clone());
        let mut payload = checked(&rx);
        payload["accepted"] = json!(true);
        assert!(task
            .join()
            .unwrap()
            .unwrap_err()
            .contains("delivery_unknown"));
        assert!(!state.acknowledge_reply("bridge", &payload));
        assert!(state.inner.lock().unwrap().reply_receipts.is_empty());
    }

    #[test]
    fn stop_while_confirming_does_not_restart_replying_after_a_late_ack() {
        let (state, rx) = fixture(true);
        let task = submit(state.clone());
        let mut payload = checked(&rx);
        payload["accepted"] = json!(true);
        state.abort_session_waits("chatgpt-receipt");
        assert!(state.acknowledge_reply("bridge", &payload));
        assert!(task.join().unwrap().unwrap().is_some());
        assert!(!state.is_replying("chatgpt-receipt"));
        assert!(state.blocks_new_wait("chatgpt-receipt"));
    }

    #[test]
    fn legacy_or_closed_channels_are_definitively_not_delivered() {
        let (state, rx) = fixture(false);
        assert_eq!(submit(state.clone()).join().unwrap().unwrap(), None);
        assert_eq!(rx.recv().unwrap().to_frame()["type"], "waitCancel");
        assert!(!state.is_replying("chatgpt-receipt"));
        let (state, rx) = fixture(true);
        drop(rx);
        assert_eq!(submit(state).join().unwrap().unwrap(), None);
    }

    #[test]
    fn confirmed_wire_alias_and_parallel_session_remain_isolated() {
        let (state, old_rx) = fixture(true);
        state.register_connection("renewed".into(), None, None);
        state.set_reply_receipts("renewed", true);
        let (tx, rx) = mpsc::channel();
        let request = WaitRequest::from_frame(&json!({"requestId":"new-wire",
            "sessionId":"chatgpt-receipt", "mcpClient":"chatgpt", "message":"answer"}));
        assert!(state.adopt_renewal(&request, "renewed", tx).is_some());
        assert_eq!(old_rx.recv().unwrap().to_frame()["type"], "waitCancel");
        state.enqueue(
            WaitRequest::from_frame(&json!({"requestId":"other-wait",
            "sessionId":"chatgpt-other", "mcpClient":"chatgpt", "message":"other"})),
            None,
            None,
        );
        let task = submit(state.clone());
        let mut payload = checked(&rx);
        assert_eq!(payload["requestId"], "new-wire");
        payload["accepted"] = json!(true);
        assert!(state.acknowledge_reply("renewed", &payload));
        assert_eq!(task.join().unwrap().unwrap().as_deref(), Some("wait-1"));
        assert!(state.has_pending_for_session("chatgpt-other"));
    }

    #[test]
    fn confirmed_receipt_controls_bubble_and_durable_delivery_commit() {
        for accepted in [false, true] {
            let (state, rx) = fixture(true);
            let dir = std::env::temp_dir().join(gen_id("linger-confirmed-ledger"));
            let store = crate::store::Store::load(dir.clone());
            store.op_upsert_empty_session("chatgpt-receipt").unwrap();
            let receiver = state.clone();
            let responder = thread::spawn(move || {
                let frame = rx.recv_timeout(Duration::from_secs(1)).unwrap().to_frame();
                assert_eq!(frame["type"], "resolveChecked");
                assert_eq!(frame["payload"]["text"], "next question");
                let mut payload = frame["payload"].clone();
                payload["accepted"] = json!(accepted);
                assert!(receiver.acknowledge_reply("bridge", &payload));
            });
            let images = vec![];
            let send = || {
                crate::commands::resolve_and_append(
                    &store,
                    &state,
                    "chatgpt-receipt",
                    "next question".into(),
                    images.clone(),
                )
            };
            let result = crate::platforms::chatgpt_delivery::once(
                &store,
                "chatgpt-receipt",
                Some("intent-1"),
                "next question",
                &images,
                send,
            )
            .unwrap();
            responder.join().unwrap();
            assert_eq!(result, json!(accepted));
            store.read(|data| {
                let session = data
                    .sessions
                    .sessions
                    .iter()
                    .find(|s| s.id == "chatgpt-receipt")
                    .unwrap();
                assert_eq!(session.messages.len(), usize::from(accepted));
                assert_eq!(
                    session.extra["chatgptDesktopDeliveries"]["intent-1"]["status"],
                    if accepted { "accepted" } else { "rejected" }
                );
            });
            if accepted {
                drop(store);
                let restored = crate::store::Store::load(dir.clone());
                assert_eq!(
                    crate::platforms::chatgpt_delivery::once(
                        &restored,
                        "chatgpt-receipt",
                        Some("intent-1"),
                        "next question",
                        &images,
                        || panic!("accepted intent replayed after restart")
                    )
                    .unwrap(),
                    json!(true)
                );
            }
        }
    }

    #[test]
    fn unknown_receipt_never_commits_a_bubble_or_replays_the_same_intent() {
        let (state, rx) = fixture(true);
        let store =
            crate::store::Store::load(std::env::temp_dir().join(gen_id("linger-unknown-receipt")));
        store.op_upsert_empty_session("chatgpt-receipt").unwrap();
        let responder = thread::spawn(move || {
            let frame = rx.recv_timeout(Duration::from_secs(1)).unwrap().to_frame();
            assert_eq!(frame["type"], "resolveChecked");
            // Deliberately lose the receipt; receipt of the user result is unknown.
        });
        let error = crate::platforms::chatgpt_delivery::once(
            &store,
            "chatgpt-receipt",
            Some("uncertain-intent"),
            "next question",
            &[],
            || {
                crate::commands::resolve_and_append(
                    &store,
                    &state,
                    "chatgpt-receipt",
                    "next question".into(),
                    vec![],
                )
            },
        )
        .unwrap_err();
        responder.join().unwrap();
        assert!(error.contains("delivery_unknown"));
        store.read(|data| {
            let session = data
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == "chatgpt-receipt")
                .unwrap();
            assert!(session.messages.is_empty());
            assert_eq!(
                session.extra["chatgptDesktopDeliveries"]["uncertain-intent"]["status"],
                "unknown"
            );
        });
        assert!(crate::platforms::chatgpt_delivery::once(
            &store,
            "chatgpt-receipt",
            Some("uncertain-intent"),
            "next question",
            &[],
            || panic!("unknown receipt must not resend")
        )
        .unwrap_err()
        .contains("delivery_unknown"));
    }
}

impl WaitState {
    pub fn confirming_reply(&self, session: &str) -> bool {
        self.inner
            .lock()
            .expect("wait lock poisoned")
            .reply_receipts
            .values()
            .any(|pending| pending.session == session)
    }

    pub fn set_reply_receipts(&self, client: &str, supported: bool) {
        if let Some(connection) = self
            .inner
            .lock()
            .expect("wait lock poisoned")
            .connections
            .get_mut(client)
        {
            connection.reply_receipts = supported;
        }
    }

    pub fn acknowledge_reply(&self, client: &str, payload: &Value) -> bool {
        let Some(receipt) = payload["receiptId"].as_str() else {
            return false;
        };
        let Some(accepted) = payload["accepted"].as_bool() else {
            return false;
        };
        let mut inner = self.inner.lock().expect("wait lock poisoned");
        let Some(pending) = inner.reply_receipts.get_mut(receipt) else {
            return false;
        };
        if pending.client != client
            || payload["requestId"] != pending.request
            || payload["sessionId"] != pending.session
        {
            return false;
        }
        let Some(tx) = pending.tx.take() else {
            return false;
        };
        tx.send(accepted).is_ok()
    }

    pub fn resolve_front_confirmed(
        &self,
        session: &str,
        text: String,
        images: Vec<Value>,
    ) -> Result<Option<String>, String> {
        self.resolve_front_confirmed_with_timeout(session, text, images, Duration::from_secs(3))
    }

    pub(crate) fn resolve_request_confirmed(
        &self, session: &str, request: &ReplyTarget, text: String, images: Vec<Value>,
    ) -> Result<Option<String>, String> {
        self.resolve_confirmed_impl(session, text, images, Duration::from_secs(3),
            Some(ReplyExpectation::Live(request)), None)
    }

    fn resolve_front_confirmed_with_timeout(
        &self,
        session: &str,
        text: String,
        images: Vec<Value>,
        timeout: Duration,
    ) -> Result<Option<String>, String> {
        self.resolve_confirmed_impl(session, text, images, timeout, None, None)
    }

    pub fn resolve_control_confirmed(
        &self, session: &str, request: &str, controller: Value,
    ) -> Result<Option<String>, String> {
        if controller["protocolVersion"] != 1 || controller["kind"] != "controller" {
            return Err("autonomy_invalid_controller_response".into());
        }
        self.resolve_confirmed_impl(session, String::new(), vec![], Duration::from_secs(3),
            Some(ReplyExpectation::Request(request)), Some(controller))
    }

    fn resolve_confirmed_impl(
        &self, session: &str, text: String, images: Vec<Value>, timeout: Duration,
        expected_request: Option<ReplyExpectation<'_>>, controller: Option<Value>,
    ) -> Result<Option<String>, String> {
        let receipt = gen_id("reply-receipt");
        let (tx, rx) = mpsc::channel();
        {
            let mut inner = self.inner.lock().expect("wait lock poisoned");
            if inner
                .reply_receipts
                .values()
                .any(|pending| pending.session == session)
            {
                return Ok(None);
            }
            // Reserve before removing the wait: another send must remain queued
            // throughout receipt confirmation, including a delayed ACK.
            inner.reply_receipts.insert(
                receipt.clone(),
                PendingReceipt {
                    client: String::new(),
                    request: String::new(),
                    session: session.into(),
                    tx: Some(tx),
                },
            );
        }
        let (entry, retired) = match self.take_resolve_target(session, expected_request) {
            Ok(Some(target)) => target,
            result => {
                self.inner.lock().expect("wait lock poisoned").reply_receipts.remove(&receipt);
                if result.is_err() && controller.is_some() { return Err("autonomy_stale_wait".into()); }
                return Ok(None);
            }
        };
        for old in retired {
            reply_superseded(old);
        }
        let supported = {
            let mut inner = self.inner.lock().expect("wait lock poisoned");
            let client = entry.source_client_id.as_deref().unwrap_or("");
            let supported = entry.reply_tx.is_some()
                && entry.parked_at.is_none()
                && inner
                    .connections
                    .get(client)
                    .is_some_and(|c| c.reply_receipts && (controller.is_none() || c.autonomy_protocol >= 1));
            if supported {
                let pending = inner
                    .reply_receipts
                    .get_mut(&receipt)
                    .expect("reserved receipt");
                pending.client = client.into();
                pending.request = entry.wire_id();
                pending.session = entry.session_id.clone();
            }
            supported
        };
        if !supported {
            self.inner
                .lock()
                .expect("wait lock poisoned")
                .reply_receipts
                .remove(&receipt);
            // Old bridge processes cannot prove consumption. Retire that wait
            // before the caller uses the existing exact-thread desktop path.
            self.finish_cancel(entry, true, true);
            return Ok(None);
        }
        let sent = entry
            .reply_tx
            .as_ref()
            .expect("checked bridge sender")
            .send(BridgeReply::Frame(
                json!({"type":"resolveChecked", "payload":{
                    "requestId":entry.wire_id(), "sessionId":entry.session_id,
                    "receiptId":receipt, "text":text, "images":images, "controller":controller,
                }}),
            ))
            .is_ok();
        let outcome = if sent {
            rx.recv_timeout(timeout).ok()
        } else {
            Some(false)
        };
        let result = match outcome {
            Some(true) => {
                if !self.has_pending_for_session(session) && !self.blocks_new_wait(session) {
                    self.start_replying_from_user(session, session);
                }
                Ok(Some(entry.request_id))
            }
            Some(false) => Ok(None), // Definitive rejection; native fallback is safe.
            None => {
                Err("[delivery_unknown] 等待通道没有确认接收，已暂停重发；请先核对原会话".into())
            }
        };
        self.inner
            .lock()
            .expect("wait lock poisoned")
            .reply_receipts
            .remove(&receipt);
        self.persist_waits();
        result
    }
}

impl WaitState {
    pub fn set_autonomy_protocol(&self,client:&str,version:u32) {
        if let Some(connection)=self.inner.lock().expect("wait lock poisoned").connections.get_mut(client) {
            connection.autonomy_protocol=if matches!(version,1|2){version}else{0};
        }
    }
    pub fn autonomy_front(&self,session:&str)->Option<(String,Value,bool)> {
        let inner=self.inner.lock().expect("wait lock poisoned");
        let e=inner.queue.iter().rev().find(|e|e.session_id==session)?;
        let report=e.execution_report.clone()?;
        let supported=e.parked_at.is_none() && e.reply_tx.is_some() &&
            e.source_client_id.as_ref().and_then(|id|inner.connections.get(id)).is_some_and(|c|c.autonomy_protocol>=1 && c.autonomy_protocol as u64>=report["protocolVersion"].as_u64().unwrap_or(u64::MAX) && c.reply_receipts);
        Some((e.request_id.clone(),report,supported))
    }
    pub fn autonomy_report_version(&self,session:&str)->u32 {
        let inner=self.inner.lock().expect("wait lock poisoned");
        inner.queue.iter().rev().find(|e|e.session_id==session).and_then(|e|e.source_client_id.as_ref()).and_then(|id|inner.connections.get(id)).map(|c|c.autonomy_protocol).unwrap_or(0)
    }
}

impl WaitState {
    pub fn autonomy_parked_at(&self,session:&str)->Option<i64>{
        self.inner.lock().ok()?.queue.iter().rev().find(|e|e.session_id==session).map(|e|e.read_since)
    }
}
