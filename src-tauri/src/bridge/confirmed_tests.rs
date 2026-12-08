//! Test the real TCP reader/writer, capability handshake and delivery receipt.
use super::*;

#[test]
fn confirmed_receipts_cross_the_real_bridge_and_preserve_acceptance() {
    for accepted in [false, true] {
        let wait = WaitState::default();
        let file = std::env::temp_dir().join(crate::store::gen_id("linger-receipt-port"));
        let server = start_with_port_file(wait.clone(), file, None).unwrap();
        let mut socket = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        for frame in [
            json!({"type":"bridgeHello", "payload":{"replyReceipts":true}}),
            json!({"type":"waitRequest", "payload":{"requestId":"tcp-wait",
                "sessionId":"chatgpt-tcp-receipt", "mcpClient":"chatgpt", "message":"ready"}}),
        ] {
            writeln!(socket, "{frame}").unwrap();
        }
        for _ in 0..100 {
            if wait.has_pending_for_session("chatgpt-tcp-receipt") {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(wait.has_pending_for_session("chatgpt-tcp-receipt"));
        let sender = wait.clone();
        let submitted = thread::spawn(move || {
            sender.resolve_front_confirmed("chatgpt-tcp-receipt", "follow-up".into(), vec![])
        });
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let checked: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(checked["type"], "resolveChecked");
        assert_eq!(checked["payload"]["text"], "follow-up");
        let mut payload = checked["payload"].clone();
        payload["accepted"] = json!(accepted);
        writeln!(
            socket,
            "{}",
            json!({"type":"resolveReceipt", "payload":payload})
        )
        .unwrap();
        let outcome = submitted.join().unwrap().unwrap();
        assert_eq!(
            outcome.as_deref(),
            if accepted { Some("tcp-wait") } else { None }
        );
        assert_eq!(wait.is_replying("chatgpt-tcp-receipt"), accepted);
    }
}

#[test]
fn queued_phone_reply_is_confirmed_while_wait_dispatch_is_blocked() {
    const SESSION: &str = "chatgpt-outbox-receipt";
    struct Host(WaitState, crate::store::Store);
    impl crate::mobile::MobileHost for Host {
        fn state_json(&self, _: Option<&str>) -> Value { Value::Null }
        fn reply(&self, session: &str, text: &str) -> Result<Value, String> {
            crate::commands::resolve_and_append(&self.1, &self.0, session, text.into(), vec![])
        }
        fn mirror_subscribe(&self, _: &str, _: &str) -> Result<Value, String> { Ok(Value::Null) }
        fn mirror_unsubscribe(&self, _: &str, _: &str) {}
        fn mirror_snapshot(&self, _: &str) -> Value { Value::Null }
    }

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let (server, _) = listener.accept().unwrap();
    let wait = WaitState::default();
    wait.register_connection("fixture".into(), None, None);
    let (frames, queued) = mpsc::channel();
    let (reply_tx, replies) = mpsc::channel();
    let writer = server.try_clone().unwrap();
    let writer = thread::spawn(move || writer_loop(writer, replies));
    let reader_wait = wait.clone();
    let reader = thread::spawn(move || read_client_frames("fixture", &reader_wait, BufReader::new(server), frames));

    let path = std::env::temp_dir().join(crate::store::gen_id("linger-outbox-bridge-test"));
    let store = crate::store::Store::load(path.clone());
    store.op_upsert_empty_session(SESSION).unwrap();
    let host = Host(wait.clone(), store);
    let mobile = crate::mobile::MobileState::default();
    mobile.configure(true, "test-token".into());
    mobile.enqueue_outbox(SESSION, "queued phone message").unwrap();
    let dispatcher = thread::spawn(move || {
        for frame in queued {
            let is_wait = frame_kind(&frame) == "waitRequest";
            handle_frame("fixture", &wait, None, &reply_tx, frame).unwrap();
            if is_wait {
                // Just as in production, flush synchronously before this
                // dispatcher can advance to another incoming frame.
                assert!(mobile.flush_outbox(SESSION, &host));
            }
        }
        assert_eq!(mobile.outbox_len(SESSION), 0);
        assert!(wait.is_replying(SESSION));
        host.1.read(|d| {
            let messages = &d.sessions.sessions[0].messages;
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].body, "queued phone message");
        });
    });

    for frame in [
        json!({"type":"bridgeHello", "payload":{"replyReceipts":true}}),
        json!({"type":"waitRequest", "payload":{"requestId":"tcp-outbox-wait",
            "sessionId":SESSION,"mcpClient":"chatgpt","message":"ready"}}),
    ] {
        writeln!(client, "{frame}").unwrap();
    }
    let mut line = String::new();
    BufReader::new(&client).read_line(&mut line).unwrap();
    let checked: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(checked["type"], "resolveChecked");
    assert_eq!(checked["payload"]["text"], "queued phone message");
    let mut payload = checked["payload"].clone();
    payload["accepted"] = json!(true);
    writeln!(client, "{}", json!({"type":"resolveReceipt","payload":payload})).unwrap();
    client.shutdown(std::net::Shutdown::Write).unwrap();
    reader.join().unwrap();
    dispatcher.join().unwrap();
    drop(client);
    writer.join().unwrap();
    let _ = fs::remove_dir_all(path);
}
