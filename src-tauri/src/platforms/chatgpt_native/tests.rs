use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

#[test]
fn client_account_binding_quota_signal_carries_confirmed_turn_and_generation_only() {
    let mut row: crate::store::Session = serde_json::from_value(json!({"id":"session-a","title":"Session A","messages":[]})).unwrap();
    row.extra.insert(ACCOUNT_BINDING.into(), json!({"id":"profile-a","accountId":"account-a","userId":"user-a","generation":7}));
    row.extra.insert("chatgptNativeConnection".into(), json!("owned"));
    row.extra.insert("chatgptAppliedModel".into(), json!("model-z"));
    row.extra.insert("chatgptNativeReceipt".into(), json!({"status":"failed","turnId":"turn-a","deliveryId":"reply-a",
        "error":{"codexErrorInfo":"usageLimitExceeded"},"text":"private prompt","images":["secret"]}));
    let event = bound_quota_event(&row, "turn-a").unwrap();
    assert_eq!(event, json!({"id":"profile-a","accountId":"account-a","userId":"user-a","generation":7,
        "sessionId":"session-a","turnId":"turn-a","model":"model-z"}));
    assert!(bound_quota_event(&row, "turn-other").is_none());
    for (field, value) in [("error",json!({"message":"429"})),("workflowDispatchId",json!("workflow")),
        ("ownerKind",json!("shared")),("localStopped",json!(true)),("status",json!("unknown"))] {
        let mut changed = row.clone();
        changed.extra.get_mut("chatgptNativeReceipt").unwrap()[field] = value;
        assert!(bound_quota_event(&changed, "turn-a").is_none());
    }
}

#[test]
fn client_account_binding_requires_both_native_identity_fields() {
    let bound = json!({"userId":"user","accountId":"workspace"});
    verify_bound_identity(&bound, &bound).unwrap();
    for wrong in [
        json!({"userId":"other","accountId":"workspace"}),
        json!({"userId":"user","accountId":"other"}),
        json!({"userId":"user"}),
        json!({"accountId":"workspace"}),
        json!({"userId":" ","accountId":"workspace"}),
    ] {
        assert!(verify_bound_identity(&bound, &wrong).is_err());
        assert!(verify_bound_identity(&wrong, &bound).is_err());
    }
    assert!(verify_bound_identity(&Value::Null, &Value::Null).is_err());
}

#[test]
fn bound_model_catalog_distinguishes_profile_sign_out_from_other_failures() {
    for error in [super::super::chatgpt_auth::SIGNED_OUT, super::super::chatgpt_models::SIGNED_OUT] {
        let message = bound_profile_model_error(error.into());
        assert!(message.contains("静默后台所选的 Codex 账号"));
        assert!(message.contains("客户端账号"));
    }
    for error in [super::super::chatgpt_models::ACCOUNT_CHANGED, "只读原生检查超时"] {
        assert_eq!(bound_profile_model_error(error.into()), error);
    }
}

#[test]
fn chatgpt_compose_catalog_scope_tracks_bound_login() {
    let (root, store) = fixture_store("compose-catalog-scope");
    crate::client_accounts::seed_phone_route_registry(&store);
    let binding = crate::client_accounts::binding(&store).unwrap().unwrap();
    let home = root.join("A");
    fs::create_dir_all(&home).unwrap();
    let quota = json!({"userId":"desktop-user","accountId":"desktop-workspace"});
    assert!(compose_catalog_scopes(&store, &quota)["silent"].is_null());

    fs::write(home.join("auth.json"), "first fixture login").unwrap();
    let first = compose_catalog_scopes(&store, &quota);
    assert!(first["silent"].is_string());
    assert_ne!(first["silent"], first["desktop"]);
    assert_eq!(first["silent"], json!(compose_catalog_scope(&store, Some(&binding), &quota)));

    fs::write(home.join("auth.json"), "changed fixture login revision").unwrap();
    let changed = compose_catalog_scopes(&store, &quota);
    assert_ne!(changed["silent"], first["silent"]);
    assert_eq!(changed["desktop"], first["desktop"]);
    let new_desktop = json!({"userId":"other-user","accountId":"other-workspace"});
    let switched = compose_catalog_scopes(&store, &new_desktop);
    assert_ne!(switched["desktop"], changed["desktop"]);
    assert_eq!(switched["silent"], changed["silent"]);
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn client_account_binding_is_immutable_on_seed_and_private_on_phone() {
    use crate::platforms::chatgpt_desktop::{DraftTransport, seed_session_configured};
    let (root, store) = fixture_store("account-binding");
    let cwd = root.to_str().unwrap();
    let bound = json!({"id":"profile-a","userId":"user-a","accountId":"workspace-a","generation":2,"revision":5});
    let id = "chatgpt-binding-fixture";
    seed_session_configured(&store,id,cwd,"","",true,("","",""),DraftTransport::Silent(Some(bound.clone()))).unwrap();
    let other = json!({"id":"profile-b","userId":"user-b","accountId":"workspace-b","generation":3,"revision":6});
    seed_session_configured(&store,id,cwd,"","",true,("","",""),DraftTransport::Silent(Some(other))).unwrap();
    let review = create_workflow_review_session(&store, cwd).unwrap();
    let workflow = create_workflow_session(&store, cwd).unwrap();
    let regular = create_session(&store, cwd, "", "", None).unwrap();
    drop(store);
    let restored = Store::load(root);
    assert_eq!(session_binding(&restored, id).as_ref(), Some(&bound));
    for result in [review, workflow, regular] {
        assert!(session_binding(&restored, result["sessionId"].as_str().unwrap()).is_none());
    }
    restored.read(|d| {
        let mut row = d.sessions.sessions.iter().find(|s|s.id==id).unwrap().clone();
        row.extra.insert("chatgptNativeRolloutPath".into(), json!("/private-profile/home/sessions/thread"));
        let public = crate::commands::session_state_fields(&row);
        assert_eq!(public[ACCOUNT_BINDING], json!({"id":"profile-a"}));
        assert!(public.get("chatgptNativeRolloutPath").is_none());
    });
}

#[test]
fn interrupted_turn_notice_survives_restart_and_belongs_to_the_unanswered_question() {
    let (root, store) = fixture_store("interrupted-turn-notice");
    let id = "chatgpt-interruption";
    store.op_upsert_empty_session(id).unwrap();
    let message = |id: &str, role: &str, body: &str| Message {
        id: id.into(), role: role.into(), body: body.into(), ts: 9,
        extra: serde_json::Map::from_iter([
            ("chatgptNativeThreadId".into(), json!("thread")),
            ("chatgptNativeTurnId".into(), json!("turn")),
        ]),
    };
    store.mutate_sessions(|data| {
        let session = data.sessions.iter_mut().find(|s| s.id == id).unwrap();
        session.extra.insert("chatgptTransport".into(), json!("silent"));
        session.extra.insert("chatgptThreadId".into(), json!("thread"));
        session.extra.insert("chatgptNativeState".into(), json!("interrupted"));
        session.extra.insert("chatgptNativeReceipt".into(), json!({
            "status":"interrupted","turnId":"turn","clientUserMessageId":"initial","finishedAt":15
        }));
        session.messages = vec![message("initial", "user", "最初的问题"),
            message("answer", "assistant", "第一轮答复"), message("follow-up", "user", "核对结果")];
    }).unwrap();
    let original = store.read(|d| d.sessions.sessions.iter().find(|s| s.id == id).unwrap().clone());
    assert!(restore_interruption_notices(&store).unwrap());
    drop(store);
    let store = Store::load(root);
    assert!(!restore_interruption_notices(&store).unwrap());
    store.read(|d| {
        let session = d.sessions.sessions.iter().find(|s| s.id == id).unwrap();
        assert_eq!(session.messages.len(), 4);
        assert_eq!(&session.messages[..3], &original.messages);
        let notice = &session.messages[3];
        assert_eq!(notice.role, "system");
        assert_eq!(notice.ts, 15);
        assert_eq!(notice.extra["chatgptNativeUserMessageId"], "follow-up");
        assert_eq!(notice.extra["chatgptNativeOutcome"], "interrupted");
    });
    store.mutate_sessions(|data| { data.sessions.iter_mut().find(|s| s.id == id).unwrap().messages.pop(); }).unwrap();
    restore_interruption_notices(&store).unwrap();
    assert_eq!(store.read(|d| d.sessions.sessions.iter().find(|s| s.id == id).unwrap().messages.len()), 3);
    let mut answered = original.clone();
    answered.messages.push(message("current-answer", "assistant", "本轮正式答复"));
    assert!(!append_interruption_notice(&mut answered, 200));
    for (field, value) in [("chatgptNativeTurnId", "new-turn"), ("chatgptNativeThreadId", "other-thread")] {
        let mut other = original.clone();
        other.messages.last_mut().unwrap().extra.insert(field.into(), json!(value));
        assert!(!append_interruption_notice(&mut other, 200));
    }
    for (field, value) in [("localStopped", json!(true)), ("stopRequested", json!(true)), ("status", json!("accepted"))] {
        let mut other = original.clone();
        other.extra.get_mut("chatgptNativeReceipt").unwrap()[field] = value;
        assert!(!append_interruption_notice(&mut other, 200));
    }
    let mut newer_question = original;
    newer_question.messages.last_mut().unwrap().ts = 16;
    assert!(!append_interruption_notice(&mut newer_question, 200));
}

#[test]
fn in_flight_history_cannot_restore_a_terminal_or_replaced_receipt() {
    let snapshot = json!({
        "clientUserMessageId":"message", "deliveryId":"delivery", "turnId":"turn", "status":"accepted"
    });
    assert!(same_pending_receipt(&snapshot, &snapshot));
    for (field, value) in [("status", json!("completed")), ("status", json!("interrupted")),
        ("status", json!("failed")), ("localStopped", json!(true)), ("turnId", json!("later")),
        ("deliveryId", json!("other")), ("clientUserMessageId", json!("next"))] {
        let mut current = snapshot.clone();
        current[field] = value;
        assert!(!same_pending_receipt(&current, &snapshot));
    }
    let before_ack = json!({"clientUserMessageId":"message", "deliveryId":"delivery", "status":"unknown"});
    assert!(!same_pending_receipt(&snapshot, &before_ack));
}

#[test]
fn long_native_turn_remains_replying_after_inferred_status_expires() {
    let (_, store) = fixture_store("long-native-status");
    let id = "chatgpt-long-native";
    store.op_upsert_empty_session(id).unwrap();
    store.mutate_sessions(|data| {
        let session = data.sessions.iter_mut().find(|s| s.id == id).unwrap();
        session.extra.insert("chatgptTransport".into(), json!("silent"));
        session.extra.insert("chatgptNativeState".into(), json!("running"));
        session.messages.push(Message { id:"user".into(), role:"user".into(), body:"long task".into(),
            ts:1_000, extra:serde_json::Map::new() });
    }).unwrap();
    let wait = WaitState::default();
    wait.start_replying_from_user(id, id);
    wait.sweep_replying(crate::store::now_ms() + 31 * 60_000);
    let mut snapshot = wait.snapshot(Some(id));
    assert!(snapshot["sessionRuntimeStatuses"][id].is_null());
    let active = json!({id:{"chatgptTransport":"silent","generating":true}});
    overlay_runtime_statuses_with(&store, &mut snapshot, &active);
    assert_eq!(snapshot["sessionRuntimeStatuses"][id]["status"], "replying");
    assert_eq!(snapshot["sessionRuntimeStatuses"][id]["since"], 1_000);
    snapshot["sessionRuntimeStatuses"][id] = json!({"status":"waitingUser","since":9_000});
    overlay_runtime_statuses_with(&store, &mut snapshot, &active);
    assert_eq!(snapshot["sessionRuntimeStatuses"][id]["status"], "waitingUser");
    assert_eq!(snapshot["sessionRuntimeStatuses"][id]["since"], 9_000);
    for live in [json!({}), json!({id:{"chatgptTransport":"silent","generating":false}})] {
        let mut stopped = json!({"sessionRuntimeStatuses":{}});
        overlay_runtime_statuses_with(&store, &mut stopped, &live);
        assert!(stopped["sessionRuntimeStatuses"][id].is_null(), "persisted running metadata must not revive a stopped actor");
    }
}

#[test]
fn full_access_requires_observed_sandbox_and_approval_confirmation(){
    let legacy=json!({"sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"never"});
    assert!(confirmed_full_access(&legacy).is_ok());
    let mut named=legacy.clone();named["activePermissionProfile"]=json!({"id":":danger-full-access"});
    assert_eq!(confirmed_full_access(&named).unwrap()["activePermissionProfile"]["id"],":danger-full-access");
    for bad in [json!({}),json!({"approvalPolicy":"never"}),
        json!({"sandbox":{"type":"workspaceWrite"},"approvalPolicy":"never"}),
        json!({"sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"on-request"}),
        json!({"sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"never","activePermissionProfile":{"id":":workspace"}}),
        json!({"sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"never","activePermissionProfile":{}})]{
        assert!(confirmed_full_access(&bad).unwrap_err().contains("native_permissions_unconfirmed"),"{bad}");
    }
}

#[test]
fn workflow_review_silent_drafts_remain_distinct_across_reload() {
    let (root, store) = fixture_store("workflow-review-drafts");
    let path = root.to_str().unwrap();
    let regular = create_session(&store, path, "", "", None).unwrap()["sessionId"].as_str().unwrap().to_owned();
    let review = create_workflow_review_session(&store, path).unwrap()["sessionId"].as_str().unwrap().to_owned();
    drop(store);
    let reloaded = Store::load(root);
    check_workflow_review_session(&reloaded, &review).unwrap();
    assert!(check_workflow_review_session(&reloaded, &regular).is_err());
    assert!(check_workflow_review_session(&reloaded, "unknown").is_err());
    check_workflow_review_evidence_session(&reloaded, &review).unwrap();
    assert!(check_workflow_review_evidence_session(&reloaded, &regular).is_err());
    for (marker, supported) in [(Value::Null, false), (json!("stale"), false), (json!("thread"), true)] {
        reloaded.mutate_sessions(|data| {
            let row = data.sessions.iter_mut().find(|row| row.id == review).unwrap();
            row.extra.insert("chatgptThreadId".into(), json!("thread"));
            row.extra.insert("chatgptReviewEvidenceThreadId".into(), marker);
        }).unwrap();
        assert_eq!(check_workflow_review_evidence_session(&reloaded, &review).is_ok(), supported);
    }
}

#[test]
fn workflow_review_silent_requires_confirmed_readonly_and_disabled_external_tools() {
    let response = json!({"approvalPolicy":"never","sandbox":{"type":"readOnly","networkAccess":false},
                          "activePermissionProfile":{"id":":read-only"}});
    confirmed_workflow_review_permissions(&response).unwrap();
    for (key, invalid) in [
        ("approvalPolicy", json!("on-request")), ("sandbox", json!({"type":"dangerFullAccess"})),
        ("sandbox", json!({"type":"readOnly","networkAccess":true})), ("activePermissionProfile", json!({"id":":workspace"}))
    ] {
        let mut changed = response.clone();
        changed[key] = invalid;
        assert!(confirmed_workflow_review_permissions(&changed).is_err());
    }
    let mut params = json!({"config":workflow_review_config(&json!({"config":{"mcp_servers":{
        "linger":{"command":"node","enabled":true},"another":{"url":"https://example.invalid"}
    }}})).unwrap()});
    let options = json!({"preferredModel":"gpt-6.2-astra","preferredEffort":"max","preferredServiceTier":"priority"});
    resume_model_params(&mut params, options.as_object().unwrap(), false);
    assert_eq!(params["model"], "gpt-6.2-astra");
    assert_eq!(params["serviceTier"], "priority");
    let config = &params["config"];
    assert_eq!(config["model_reasoning_effort"], "max");
    assert_eq!(config["mcp_servers"], json!({
        "linger":{"command":"node","enabled":false},"another":{"url":"https://example.invalid","enabled":false}
    }));
    assert_eq!(config["features"]["shell_tool"], false);
    assert_eq!(config["features"]["unified_exec"], false);
    assert_eq!(config["tool_output_token_limit"], 2 * crate::workflows::context::REVIEW_EVIDENCE_PAGE_BYTES);
    confirm_workflow_review_inventory(&json!({"data":[{"name":"linger","runtimeStatus":"disabled"}]})).unwrap();
    for inventory in [json!({}), json!({"data":[{"runtimeStatus":"starting"}]}), json!({"data":[{"runtimeStatus":"ready"}]})] {
        assert!(confirm_workflow_review_inventory(&inventory).is_err());
    }
}

#[test]
fn workflow_review_config_rejects_incomplete_transports_before_sending() {
    for invalid in [
        json!({}), json!({"enabled":false}), json!({"command":"  "}), json!({"url":42}),
        json!({"command":"node","url":"https://example.invalid"}),
    ] {
        let error = workflow_review_config(&json!({"config":{"mcp_servers":{"linger":invalid}}})).unwrap_err();
        let receipt = review_config_rejection("dispatch-a", &format!("[review_config] {error}")).unwrap();
        assert_eq!(receipt["deliveryRejected"], true);
        assert_eq!(receipt["dispatchId"], "dispatch-a");
        assert!(receipt["error"].as_str().unwrap().starts_with("review_config_not_sent:"));
    }
    assert!(review_config_rejection("a", "failed to load configuration: invalid transport").is_some());
    assert!(review_config_rejection("a", "socket closed").is_none());
    assert!(review_config_rejection("a", "[review_config] [delivery_unknown] timeout").is_none());
}

#[test]
fn workflow_review_config_preserves_mcp_transport_and_omits_cli_linger_overrides() {
    let config = workflow_review_config(&json!({
        "config": {
            "mcp_servers": {
                "linger": {
                    "command": "/usr/local/bin/node",
                    "args": ["/tmp/linger.js"],
                    "env": {"LINGER_BIND_ID": "s1"},
                    "environment_id": "local",
                    "tool_timeout_sec": null,
                    "enabled": false
                },
                "dotted.http": {
                    "url": "https://example.invalid/mcp",
                    "bearer_token_env_var": "API_TOKEN",
                    "http_headers": {"Authorization": "Bearer secret"},
                    "tool_timeout_sec": null,
                    "required": true,
                    "enabled": true
                }
            }
        }
    }))
    .unwrap();
    assert_eq!(
        config["mcp_servers"],
        json!({
            "linger": {"command": "/usr/local/bin/node", "enabled": false},
            "dotted.http": {"url": "https://example.invalid/mcp", "required": false, "enabled": false}
        })
    );
    assert_eq!(
        workflow_review_config(&json!({"config": {"mcp_servers": null}})).unwrap()["mcp_servers"],
        json!({})
    );
    assert_eq!(
        workflow_review_config(&json!({"config": {}})).unwrap()["mcp_servers"],
        json!({})
    );
    assert!(workflow_review_config(&json!({"config": {"mcp_servers": []}})).is_err());
    assert!(workflow_review_config(&json!({"config": {"mcp_servers": {"broken": "not-an-object"}}})).is_err());

    let node = Path::new("/opt/node");
    let script = Path::new("/tmp/linger.js");
    let portfile = Path::new("/tmp/mcp.port");
    let cwd = Path::new("/tmp/work");
    assert!(native_mcp_overrides(true, false, node, script, "s1", portfile, cwd).is_empty());
    assert!(native_mcp_overrides(true, true, node, script, "s1", portfile, cwd).is_empty());

    let normal = native_mcp_overrides(false, false, node, script, "s1", portfile, cwd);
    assert_eq!(normal[0], "mcp_servers.linger.enabled=true");
    assert!(normal.iter().any(|item| item.starts_with("mcp_servers.linger.command=")));
    assert!(!normal.iter().any(|item| item.contains("LINGER_RECONNECT_GIVE_UP_MS")));

    let durable = native_mcp_overrides(false, true, node, script, "s1", portfile, cwd);
    assert!(durable.iter().any(|item| item == r#"mcp_servers.linger.env.LINGER_RECONNECT_GIVE_UP_MS="0""#));
}

#[test]
fn shared_external_activity_uses_live_evidence_without_granting_local_turn_ownership(){
    let (_,store)=fixture_store("shared-observed-runtime");let id="chatgpt-shared-observed-runtime";
    store.op_upsert_empty_session(id).unwrap();
    store.mutate_sessions(|data|{
        let row=data.sessions.iter_mut().find(|s|s.id==id).unwrap();
        row.extra.insert("chatgptTransport".into(),json!("silent"));
        row.messages.push(Message{id:"old-user".into(),role:"user".into(),body:"older finished task".into(),ts:1,extra:serde_json::Map::new()});
    }).unwrap();
    let observed=json!({id:{"chatgptTransport":"silent","generating":true,"externalGenerating":true,"observedSince":9000}});
    let mut frame=json!({"sessionRuntimeStatuses":{}});
    overlay_runtime_statuses_with(&store,&mut frame,&observed);
    assert_eq!(frame["sessionRuntimeStatuses"][id]["status"],"replying");
    assert_eq!(frame["sessionRuntimeStatuses"][id]["since"],9000);
    assert!(!is_generating(id),"read-only observation never acquires an owned turn or stop target");
    frame["sessionRuntimeStatuses"][id]=json!({"status":"waitingUser","since":10000});
    overlay_runtime_statuses_with(&store,&mut frame,&observed);
    assert_eq!(frame["sessionRuntimeStatuses"][id]["status"],"waitingUser");
    let mut disconnected=json!({"sessionRuntimeStatuses":{}});
    overlay_runtime_statuses_with(&store,&mut disconnected,&json!({}));
    assert!(disconnected["sessionRuntimeStatuses"][id].is_null());
}

#[test]
fn writer_handoff_requires_an_explicit_rejection_of_the_exact_resume() {
    let error="thread exact-thread already has an active writer";
    assert!(writer_handoff::resume_conflict("thread/resume","exact-thread",true,error));
    for (method,thread,rejected,message) in [
        ("turn/start","exact-thread",true,error),
        ("thread/resume","other-thread",true,error),
        ("thread/resume","exact-thread",false,error),
        ("thread/resume","exact-thread",true,"transport timeout"),
        ("thread/resume","",true,error),
    ] {assert!(!writer_handoff::resume_conflict(method,thread,rejected,message));}
}

#[test]
fn native_rpc_routing_timeout_is_actionable_and_other_errors_keep_their_identity() {
    let error=rpc_result(json!({"error":{"code":-32603,"message":"workspace routing discovery timed out"}})).unwrap_err();
    assert!(error.contains("账号工作区连接超时"));
    assert!(error.contains("代理节点"));
    assert!(!delivery_unknown(&error));
    for message in ["[delivery_unknown] workspace routing discovery timed out", "thread exact-thread already has an active writer"] {
        assert_eq!(rpc_result(json!({"error":{"message":message}})).unwrap_err(),message);
    }
}

fn handoff_fixture(label:&str)->(PathBuf,Store) {
    let (root,store)=fixture_store(label);
    for id in ["chatgpt-owned","chatgpt-other"] {store.op_upsert_empty_session(id).unwrap();}
    store.mutate_sessions(|data| {
        let row=data.sessions.iter_mut().find(|s|s.id=="chatgpt-owned").unwrap();
        row.extra.extend(json!({"platform":"chatgpt","chatgptTransport":"silent","chatgptThreadId":"exact-thread",
            "pageThreadId":"exact-thread","preferredModel":"saved-model","preferredEffort":"low",
            "chatgptNativeReceipt":{"status":"accepted","deliveryId":"old","turnId":"old-turn"},
            "chatgptNativeDeliveries":{"old":{"status":"accepted","fingerprint":"unchanged"}},
            "chatgptNativeFileChanges":{"fixture":"keep"}}).as_object().unwrap().clone());
    }).unwrap();
    store.op_append_message("chatgpt-owned","assistant".into(),"Original desktop answer".into(),false).unwrap();
    (root,store)
}

#[test]
fn writer_handoff_deduplicates_old_native_delivery_in_the_desktop_route_after_restart() {
    let (root,store)=handoff_fixture("writer-dedup");
    let fingerprint=format!("{:x}",Sha256::digest(serde_json::to_vec(&json!({"text":"original","images":[]})).unwrap()));
    store.mutate_sessions(|data|data.sessions.iter_mut().find(|s|s.id=="chatgpt-owned").unwrap().extra["chatgptNativeDeliveries"]["old"]["fingerprint"]=json!(fingerprint)).unwrap();
    store.mutate_sessions(|data|{data.sessions.iter_mut().find(|s|s.id=="chatgpt-owned").unwrap().extra.insert("chatgptTransport".into(),json!("desktop"));}).unwrap();
    let restored=Store::load(root);
    assert_eq!(super::super::chatgpt_delivery::once(&restored,"chatgpt-owned",Some("old"),"original",&[],||panic!("must not replay an accepted native prompt")).unwrap(),true);
    assert!(super::super::chatgpt_delivery::once(&restored,"chatgpt-owned",Some("old"),"edited",&[],||panic!("must not reuse a native id for other input")).is_err());
    assert_eq!(super::super::chatgpt_delivery::status(&restored,"chatgpt-owned","old").unwrap()["accepted"],true);
    let sends=std::cell::Cell::new(0);
    for _ in 0..2 {assert_eq!(super::super::chatgpt_delivery::once(&restored,"chatgpt-owned",Some("new"),"original",&[],||{sends.set(sends.get()+1);Ok(json!(true))}).unwrap(),true);}
    assert_eq!(sends.get(),1,"a fresh intent is sent once, even with identical text");
}

#[test]
fn silent_reply_stream_filters_process_text_and_keeps_final_streaming(){
    let mut stream=FinalAnswerStream::default();
    for phase in [json!("commentary"),json!("analysis"),Value::Null,json!("unknown")]{
        let item=json!({"type":"agentMessage","id":"process","phase":phase,"text":"我先看项目里的实现"});
        assert_eq!(stream.record("item/started",&json!({"item":item})),None);
        assert_eq!(stream.record("item/agentMessage/delta",&json!({"itemId":"process","delta":"我先看项目里的实现"})),None);
        assert_eq!(stream.record("item/completed",&json!({"item":item})),None);
    }
    // A phase-less delta must never create a bubble before its item is known.
    assert_eq!(stream.record("item/agentMessage/delta",&json!({"itemId":"unclassified","delta":"过程文字"})),None);
    let item=json!({"type":"agentMessage","id":"final","phase":"final_answer","text":"正式答复"});
    assert_eq!(stream.record("item/started",&json!({"item":item})),None);
    assert_eq!(stream.record("item/agentMessage/delta",&json!({"itemId":"process","delta":"迟到的过程文字"})),None);
    assert_eq!(stream.record("item/agentMessage/delta",&json!({"itemId":"final","delta":"正式"})),Some("正式".into()));
    assert_eq!(stream.record("item/agentMessage/delta",&json!({"itemId":"final","delta":"答复"})),Some("正式答复".into()));
    assert_eq!(stream.record("item/completed",&json!({"item":item})),Some("正式答复".into()));
    assert_eq!(stream.record("item/agentMessage/delta",&json!({"itemId":"final","delta":"重复片段"})),None);
    // Completion alone is enough if reconnect missed the started event.
    assert_eq!(stream.record("item/completed",&json!({"item":{"type":"agentMessage","id":"recovered","phase":"final","text":"先检查文件也可以是正式答复"}})),Some("先检查文件也可以是正式答复".into()));
    assert_eq!(stream.record("item/completed",&json!({"item":{"type":"agentMessage","id":"trailing","phase":"commentary","text":"末尾过程文字"}})),None);
}

#[test]
fn silent_reply_history_does_not_promote_unclassified_process_text(){
    let user=reviewed_user(json!({"chatgptClientUserMessageId":"client-owned"}));
    let mut turn=json!({"id":"turn","status":"completed","items":[
        {"type":"userMessage","id":"u","clientId":"client-owned"},
        {"type":"agentMessage","id":"unclassified","text":"过程文字"}]});
    assert!(history_text_for_user(&turn,"thread","session","client-owned",Some(&user),&json!({})).is_err());
    turn["items"][1]["phase"]=json!("final_answer");
    assert_eq!(history_text_for_user(&turn,"thread","session","client-owned",Some(&user),&json!({})).unwrap(),Some(("过程文字".into(),"unclassified".into())));
}

fn settings_catalog()->Value{
    json!({"ok":true,"engine":"chatgpt","models":[{"id":"fixture-model","label":"Fixture model",
        "efforts":[{"id":"low","label":"低"},{"id":"xhigh","label":"超高"}]}]})
}

// Opt in with an already loaded desktop thread and its project. This checks
// the real read-only fallback without sending a turn or changing the live store.
#[test]
#[ignore = "requires a loaded ChatGPT desktop thread and unavailable shared IPC"]
fn autonomy_desktop_permission_inspection_live() {
    let thread = std::env::var("LINGER_TEST_DESKTOP_THREAD").unwrap();
    let project = std::env::var("LINGER_TEST_DESKTOP_PROJECT").unwrap();
    assert!(inspect_desktop_thread(&thread).unwrap_err().starts_with(writer_handoff::ENDPOINT_MISSING));
    let root = tempfile::tempdir().unwrap();
    let store = Store::load(root.path().to_owned());
    let session = format!("chatgpt-{thread}");
    store.op_upsert_empty_session(&session).unwrap();
    store.mutate_sessions(|data| {
        let row = data.sessions.iter_mut().find(|s| s.id == session).unwrap();
        row.workspace = Some(project.clone());
        row.workspace_source = Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into());
        row.extra.insert("platform".into(), json!("chatgpt"));
        row.extra.insert("chatgptThreadId".into(), json!(thread));
    }).unwrap();
    let proof = inspect_session_permissions(&store, &session, None).unwrap();
    assert_eq!(proof["threadId"], thread);
    assert!(same_file::is_same_file(proof["cwd"].as_str().unwrap(), project).unwrap());
    assert!(proof["modelOptions"]["model"].is_string());
    assert!(proof["permissions"]["sandbox"].is_object());
    assert!(!proof["permissions"]["approvalPolicy"].is_null());
    assert!(!is_silent(&store, &session));
}

#[test]
fn autonomy_reconnect_restores_bound_options_and_checks_the_owner_response() {
    let fields = json!({"chatgptPendingModelOptions":true,"preferredModel":"gpt-6.2-sol","preferredEffort":"low","preferredServiceTier":"priority",
        "chatgptAutonomyPermissions":{"approvalPolicy":"never"},
        "chatgptAutonomyModelOptions":{"model":"gpt-6.2-astra","effort":"max","serviceTier":"standard"}});
    let fields = fields.as_object().unwrap();
    assert_eq!(pending_model_options(fields, true), None);
    assert_eq!(pending_model_options(fields, false), Some(("gpt-6.2-sol".into(), "low".into(), "priority".into())));
    let mut params = json!({"permissions":"original"});
    resume_model_params(&mut params, fields, true);
    assert_eq!(params, json!({"permissions":"original","model":"gpt-6.2-astra","config":{"model_reasoning_effort":"max"},"serviceTier":"default"}));
    assert!(confirmed_autonomy_model(fields, json!({"model":"gpt-6.2-astra","effort":"max","serviceTier":null})).is_ok());
    let error = confirmed_autonomy_model(fields, json!({"model":"gpt-6.2-sol","effort":"low","serviceTier":"priority"})).unwrap_err();
    assert!(error.contains("gpt-6.2-astra / max / standard") && error.contains("gpt-6.2-sol / low / priority"));
    resume_model_params(&mut params, fields, false);
    assert_eq!(params["model"], "gpt-6.2-sol");
    assert_eq!(params["serviceTier"], "priority");
}

#[test]
fn model_selection_survives_active_writer_failure_and_reload_without_claiming_applied(){
    let (root,store)=fixture_store("pending-native-settings");let sid="chatgpt-settings-fixture";
    store.op_upsert_empty_session(sid).unwrap();
    store.mutate_sessions(|d|{let s=d.sessions.iter_mut().find(|s|s.id==sid).unwrap();
        s.extra.extend(json!({"draft":false,"chatgptAppliedModel":"fixture-model","chatgptAppliedEffort":"xhigh","chatgptAppliedServiceTier":"priority"}).as_object().unwrap().clone());
    }).unwrap();
    let options=("fixture-model".into(),"low".into(),"priority".into());
    save_model_options_using(&store,sid,&options,||Err("thread fixture already has an active writer".into())).unwrap();
    let restored=Store::load(root);
    let data=restored.read(|d|d.sessions.sessions.iter().find(|s|s.id==sid).unwrap().extra.clone());
    for _ in 0..3{
        let snapshot=model_snapshot_from(settings_catalog(),&data);
        assert_eq!(snapshot["effort"],"low");assert_eq!(snapshot["effortLabel"],"低");
        assert_eq!(snapshot["appliedEffort"],"xhigh");assert_eq!(snapshot["applied"],false);
        assert_eq!(snapshot["pending"],true);assert_eq!(snapshot["source"],"saved");
        assert_eq!(snapshot["params"],json!([{"id":"serviceTier","value":"priority"}]));
        assert!(snapshot["pendingReason"].as_str().unwrap().contains("active writer"));
    }
}

#[test]
fn native_snapshot_requires_matching_settings_instead_of_only_a_bound_thread(){
    let mut data=json!({"draft":false,"preferredModel":"fixture-model","preferredEffort":"low","preferredServiceTier":"standard",
        "chatgptAppliedModel":"fixture-model","chatgptAppliedEffort":"xhigh","chatgptAppliedServiceTier":"standard"}).as_object().unwrap().clone();
    assert_eq!(model_snapshot_from(settings_catalog(),&data)["applied"],false);
    data.insert("chatgptAppliedEffort".into(),json!("low"));
    assert_eq!(model_snapshot_from(settings_catalog(),&data)["applied"],true);
    data.insert("chatgptPendingModelOptions".into(),json!(true));
    assert_eq!(model_snapshot_from(settings_catalog(),&data)["applied"],false);
}

#[test]
fn older_native_settings_failure_cannot_replace_a_newer_choice_or_error(){
    let (_,store)=fixture_store("pending-native-settings-race");let sid="chatgpt-settings-race";
    store.op_upsert_empty_session(sid).unwrap();
    let first=("fixture-model".into(),"low".into(),"standard".into());
    let latest=("fixture-model".into(),"xhigh".into(),"priority".into());
    save_model_options_using(&store,sid,&first,||{
        save_model_options_using(&store,sid,&latest,||Err("newer error".into()))?;
        Err("old error".into())
    }).unwrap();
    let data=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==sid).unwrap().extra.clone());
    assert_eq!(data["preferredEffort"],"xhigh");assert_eq!(data["preferredServiceTier"],"priority");
    assert_eq!(data["chatgptNativeModelOptionsError"],"newer error");
}

fn reviewed_user(extra:Value)->Message {
    let mut value=json!({"id":"local-user","role":"user","body":"current question","ts":1});
    for (key,value_extra) in extra.as_object().unwrap(){value[key]=value_extra.clone();}
    serde_json::from_value(value).unwrap()
}

#[test]
fn reviewed_history_uses_real_client_id_and_final_answer_instead_of_commentary() {
    let user=reviewed_user(json!({"chatgptClientUserMessageId":"client-owned"}));
    let mut turn=json!({"id":"turn-owned","status":"completed","items":[
        {"type":"agentMessage","id":"older","phase":"final_answer","text":"UNRELATED_OLDER"},
        {"type":"userMessage","id":"server-uuid-distinct","clientId":"client-owned"},
        {"type":"agentMessage","id":"partial","phase":"commentary","text":"PARTIAL"},
        {"type":"agentMessage","id":"final","phase":"final_answer","text":"FINAL"},
        {"type":"agentMessage","id":"comment-after","phase":"commentary","text":"NOT_FINAL"}]});
    assert_eq!(history_text_for_user(&turn,"thread","session","client-owned",Some(&user),&json!({})).unwrap(),Some(("FINAL".into(),"final".into())));
    turn["items"].as_array_mut().unwrap().retain(|item|item["id"]!="final");
    assert!(history_text_for_user(&turn,"thread","session","client-owned",Some(&user),&json!({})).is_err(),"terminal commentary cannot bless a partial reply");
    turn["items"][1]["clientId"]=json!("other-client");
    assert!(history_text_for_user(&turn,"thread","session","client-owned",Some(&user),&json!({})).is_err());
}

#[test]
fn reviewed_history_later_mcp_reply_is_bound_to_exact_request_session_and_delivery() {
    let user=reviewed_user(json!({"chatgptNativeThreadId":"thread","chatgptNativeTurnId":"turn","chatgptNativeDeliveryId":"delivery","chatgptNativeWaitRequestId":"request-owned"}));
    let ledger=json!({"delivery":{"status":"accepted","channel":"mcp","threadId":"thread","turnId":"turn","messageId":"local-user","requestId":"request-owned"}});
    let turn=json!({"id":"turn","status":"completed","items":[
        {"type":"agentMessage","id":"old-final","phase":"final_answer","text":"OLD_SEGMENT"},
        {"type":"mcpToolCall","id":"sdk-exec-uuid","server":"linger","tool":"wait_for_user_input","status":"completed","arguments":{"sessionId":"session","message":"BEFORE_REPLY"},"result":{"structuredContent":{"requestId":"request-owned","sessionId":"session","text":"current question","images":[]}}},
        {"type":"agentMessage","id":"new-final","phase":"final_answer","text":"CURRENT_FINAL"}]});
    assert_eq!(history_text_for_user(&turn,"thread","session","initial-client",Some(&user),&ledger).unwrap(),Some(("CURRENT_FINAL".into(),"new-final".into())));
    for (field,bad) in [("requestId","wrong-request"),("sessionId","wrong-session")] {
        let mut mismatched=turn.clone();mismatched["items"][1]["result"]["structuredContent"][field]=json!(bad);
        assert!(history_text_for_user(&mismatched,"thread","session","initial-client",Some(&user),&ledger).is_err(),"wrong {field} must not anchor another session's final");
    }
    let mut conflict=turn.clone();conflict["items"][1]["result"]["structuredContent"]["sessionId"]=json!("foreign-session");
    let mut fallback=ledger.clone();fallback["delivery"]["afterAgentItemId"]=json!("old-final");
    assert!(history_text_for_user(&conflict,"thread","session","initial-client",Some(&user),&fallback).is_err(),"a generic after-agent fallback cannot override an explicit foreign MCP session result");
    let mut missing=turn.clone();missing["items"][0]["phase"]=json!("commentary");missing["items"][1]["result"]=json!({});missing["items"][2]["text"]=json!("OLDER_UNATTRIBUTABLE_FINAL");
    assert!(history_text_for_user(&missing,"thread","session","initial-client",Some(&user),&fallback).is_err(),"an after-agent marker alone cannot prove where the later bridge user's segment begins");
    let unanchored=reviewed_user(json!({}));
    assert!(history_text_for_user(&turn,"thread","session","initial-client",Some(&unanchored),&ledger).is_err());
    let mut commentary=turn;commentary["items"][2]["phase"]=json!("commentary");
    assert!(history_text_for_user(&commentary,"thread","session","initial-client",Some(&user),&ledger).is_err());
}

fn fixture_store(label: &str) -> (PathBuf, Store) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
        .join(".linger-recon/dual-transport-implementation/rust-tests")
        .join(format!("{label}-{}-{}-{}", std::process::id(), crate::store::now_ms(), NEXT.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir_all(&root).unwrap();
    let store = Store::load(root.clone());
    (root, store)
}

#[test]
fn transport_defaults_to_desktop_and_rejects_unrecognized_values() {
    assert_eq!(transport(None).unwrap(), "desktop");
    assert_eq!(transport(Some("desktop")).unwrap(), "desktop");
    assert_eq!(transport(Some("silent")).unwrap(), "silent");
    for value in ["", "native", "Silent", "desktop ", "auto"] {
        assert!(transport(Some(value)).is_err(), "must reject {value:?}");
    }
}

#[test]
fn silent_draft_creation_is_local_and_survives_store_reload() {
    let (root, store) = fixture_store("native-draft");
    let result = create_session(&store, root.to_str().unwrap(), "", "", None).unwrap();
    let id = result["sessionId"].as_str().unwrap();
    assert_eq!(result["transport"], "silent");
    assert_eq!(result["threadId"], "");
    assert_eq!(result["draft"], true);
    assert!(is_silent(&store, id));
    assert!(!owners().lock().unwrap().contains_key(id), "local draft must not start an owner");
    let restored = Store::load(root);
    assert!(is_silent(&restored, id));
}

#[test]
fn pending_send_is_saved_with_ledger_and_can_retry_after_write_failure() {
    let (root, store) = fixture_store("pending-send-write");
    let created = create_session(&store, root.to_str().unwrap(), "", "", None).unwrap();
    let id = created["sessionId"].as_str().unwrap();
    let original = store.read(|data| data.sessions.sessions[0].extra.clone());
    let receipt = json!({
        "status":"sending", "deliveryId":"delivery", "clientUserMessageId":"client-user",
        "deliveryFingerprint":"same-payload", "callerAcknowledged":false, "at":1234,
    });
    let blocked_write = root.join("sessions.json.tmp");
    fs::create_dir(&blocked_write).unwrap();
    assert!(persist_pending_send(&store, id, "delivery", &receipt).is_err());
    fs::remove_dir(blocked_write).unwrap();
    store.read(|data| assert_eq!(data.sessions.sessions[0].extra, original));

    persist_pending_send(&store, id, "delivery", &receipt).unwrap();
    Store::load(root).read(|data| {
        let extra = &data.sessions.sessions[0].extra;
        assert_eq!(extra["chatgptNativeReceipt"], receipt);
        assert_eq!(extra["chatgptNativeState"], "sending");
        let entry = &extra["chatgptNativeDeliveries"]["delivery"];
        assert_eq!(entry["status"], "unknown");
        assert_eq!(entry["fingerprint"], "same-payload");
        assert_eq!(entry["clientUserMessageId"], "client-user");
    });
}

#[test]
fn legacy_chatgpt_rows_and_other_engines_do_not_become_silent() {
    let (_, store) = fixture_store("legacy-routing");
    store.op_upsert_empty_session("chatgpt-legacy").unwrap();
    assert!(!is_silent(&store, "chatgpt-legacy"));
    let cursor = "11111111-2222-3333-4444-555555555555";
    store.op_upsert_empty_session(cursor).unwrap();
    store.mutate_sessions(|data| {
        let row = data.sessions.iter_mut().find(|row| row.id == cursor).unwrap();
        row.extra.insert("platform".into(), json!("cursor"));
        row.extra.insert("chatgptTransport".into(), json!("silent"));
    }).unwrap();
    assert!(!is_silent(&store, cursor), "a stray ChatGPT preference cannot reroute Cursor");
}

#[test]
fn stop_without_an_attached_runtime_returns_a_clear_error_without_creating_an_owner() {
    let (root, store) = fixture_store("stop-local-draft");
    let result = create_session(&store, root.to_str().unwrap(), "", "", None).unwrap();
    let id = result["sessionId"].as_str().unwrap();
    let wait = WaitState::default();
    let error = stop(&store, &wait, id).unwrap_err();
    assert!(error.contains("运行时尚未初始化"));
    assert!(!owners().lock().unwrap().contains_key(id));
    assert!(!wait.is_replying(id));
}

#[test]
fn native_images_enforce_count_mime_and_base64_before_owner_creation() {
    let image = json!({"name":"fixture.png","mimeType":"image/png","data":"aGVsbG8="});
    let values = image_input(&vec![image.clone(); 8]).unwrap();
    assert_eq!(values.len(), 8);
    assert_eq!(values[0]["type"], "image");
    assert_eq!(values[0]["url"], "data:image/png;base64,aGVsbG8=");
    assert!(image_input(&vec![image; 9]).is_err());
    assert!(image_input(&[json!({"mimeType":"text/html","data":"aGVsbG8="})]).is_err());
    assert!(image_input(&[json!({"mimeType":"image/png","data":"%%%"})]).is_err());
    assert!(image_input(&[json!({"mimeType":"image/png","data":""})]).is_err());
}

#[test]
fn native_decision_cards_use_existing_ui_contract_and_do_not_auto_accept() {
    for (method, kind) in [
        ("item/commandExecution/requestApproval", "run_terminal"),
        ("item/fileChange/requestApproval", "file_change"),
        ("item/permissions/requestApproval", "permissions"),
        ("item/tool/requestUserInput", "ask_question"),
    ] {
        let card = decision_card(method, &json!({"threadId":"fixture-thread","turnId":"fixture-turn"}), "native:fixture:42").unwrap();
        assert_eq!(card["kind"], kind);
        assert_eq!(card["bubbleId"], "native:fixture:42");
        assert_eq!(card["allowReject"], true);
        assert_eq!(card["blocking"], true);
        assert!(card.get("decision").is_none());
    }
}

#[test]
fn command_and_file_approvals_respect_native_available_decisions() {
    for method in ["item/commandExecution/requestApproval", "item/fileChange/requestApproval"] {
        let denied = json!({"availableDecisions":["decline","cancel"]});
        assert_eq!(decision_card(method, &denied, "denied").unwrap()["allowAccept"], false);
        assert!(decision_response(method, &denied, "accept", None).is_err());
        assert_eq!(decision_response(method, &denied, "reject", None).unwrap(), json!({"decision":"decline"}));
        assert_eq!(decision_response(method, &json!({"availableDecisions":["accept","decline"]}), "accept", None).unwrap(), json!({"decision":"accept"}));
    }
}

#[test]
fn network_approval_shows_destination_and_respects_available_actions() {
    let method = "item/commandExecution/requestApproval";
    let params = json!({
        "networkApprovalContext":{"host":"fixture.example","protocol":"https","port":8443},
        "additionalPermissions":{"fileSystem":{"read":["/fixture"]}},
        "availableDecisions":["accept","cancel"]
    });
    let card = decision_card(method, &params, "network").unwrap();
    assert_eq!(card["kind"], "network_access");
    let command = card["command"].as_str().unwrap();
    for expected in ["fixture.example", "https", "8443", "/fixture"] {
        assert!(command.contains(expected));
    }
    assert_eq!(card["allowReject"], false);
    assert!(decision_response(method, &params, "reject", None).is_err());
    assert_eq!(decision_response(method, &params, "accept", None).unwrap(), json!({"decision":"accept"}));
}

#[test]
fn permission_response_cannot_expand_requested_scope() {
    let permissions = json!({"fileSystem":{"write":["C:/fixture/grant"]},"network":false});
    let params = json!({"permissions":permissions});
    let malicious = json!([{"questionId":"permissions","text":"grant C:/ and network"}]);
    assert_eq!(decision_response("item/permissions/requestApproval", &params, "accept", Some(&malicious)).unwrap(), json!({"permissions":permissions,"scope":"turn"}));
    assert_eq!(decision_response("item/permissions/requestApproval", &params, "reject", None).unwrap(), json!({"permissions":{},"scope":"turn"}));
}

#[test]
fn user_input_requires_each_answer_and_rejects_unknown_selected_option() {
    let params = json!({"questions":[{"id":"color","question":"Pick","options":[{"label":"Cobalt"},{"label":"Amber"}]}]});
    assert!(decision_response("item/tool/requestUserInput", &params, "accept", None).is_err());
    let invalid = json!([{"questionId":"color","selectedOptionIds":["Injected unknown choice"]}]);
    assert!(decision_response("item/tool/requestUserInput", &params, "accept", Some(&invalid)).is_err());
    let valid = json!([{"questionId":"color","selectedOptionIds":["Cobalt"]}]);
    assert_eq!(decision_response("item/tool/requestUserInput", &params, "accept", Some(&valid)).unwrap(), json!({"answers":{"color":{"answers":["Cobalt"]}}}));
    let custom = json!([{"questionId":"color","selectedOptionIds":[],"text":"Custom answer"}]);
    assert_eq!(decision_response("item/tool/requestUserInput", &params, "accept", Some(&custom)).unwrap()["answers"]["color"]["answers"], json!(["Custom answer"]));
}

#[test]
fn mcp_form_preserves_typed_values_and_rejects_invalid_enum_and_required_fields() {
    let params = json!({"mode":"form","requestedSchema":{"type":"object","properties":{
        "choice":{"type":"string","enum":["accept","decline"]},"count":{"type":"integer"},
        "ready":{"type":"boolean"},"ratio":{"type":"number"}},"required":["choice","count","ready","ratio"]}});
    let answers = json!([
        {"questionId":"choice","selectedOptionIds":["\"accept\""]},
        {"questionId":"count","text":"7"},{"questionId":"ready","selectedOptionIds":["true"]},{"questionId":"ratio","text":"1.5"}
    ]);
    assert_eq!(decision_response("mcpServer/elicitation/request", &params, "accept", Some(&answers)).unwrap(), json!({"action":"accept","content":{"choice":"accept","count":7,"ready":true,"ratio":1.5}}));
    assert!(decision_response("mcpServer/elicitation/request", &params, "accept", None).is_err());
    let invalid = json!([{"questionId":"choice","text":"outside enum"}]);
    assert!(decision_response("mcpServer/elicitation/request", &params, "accept", Some(&invalid)).is_err());
    assert_eq!(decision_response("mcpServer/elicitation/request", &params, "reject", None).unwrap(), json!({"action":"decline"}));
}

#[test]
fn mcp_forms_reject_url_and_unsupported_nested_schema() {
    assert!(decision_card("mcpServer/elicitation/request", &json!({"mode":"url","url":"https://example.invalid/"}), "url").is_none());
    assert!(decision_card("mcpServer/elicitation/request", &json!({"mode":"form","requestedSchema":{"type":"object","properties":{"nested":{"type":"object"}}}}), "nested").is_none());
    assert!(decision_card("unknown/server/request", &json!({}), "unknown").is_none());
}
#[test]
fn mcp_form_password_preserves_whitespace(){
    let params=json!({"mode":"form","requestedSchema":{"type":"object","properties":{"password":{"type":"string","format":"password"}},"required":["password"]}});
    let answers=json!([{"questionId":"password","text":"  private fixture  "}]);
    assert_eq!(decision_response("mcpServer/elicitation/request",&params,"accept",Some(&answers)).unwrap()["content"]["password"],"  private fixture  ");
}
#[test]
fn mcp_form_typed_multiselect_uses_original_rpc_shape(){
    let p=json!({"mode":"form","requestedSchema":{"type":"object","required":["tags"],"properties":{"tags":{"type":"array","items":{"type":"string","enum":["A","B"]},"minItems":1,"maxItems":2}}}});
    let card=decision_card("mcpServer/elicitation/request",&p,"native-card").unwrap();assert_eq!(card["questions"][0]["selectionMode"],"multiple");
    let answers=json!([{"questionId":"tags","selectedOptionIds":["\"A\"","\"B\""]}]);assert_eq!(decision_response("mcpServer/elicitation/request",&p,"accept",Some(&answers)).unwrap(),json!({"action":"accept","content":{"tags":["A","B"]}}));
    assert!(decision_response("mcpServer/elicitation/request",&p,"accept",Some(&json!([{"questionId":"tags","selectedOptionIds":["forged"]}]))).is_err());
}

#[test]
fn native_rpc_error_is_not_an_acceptance_receipt() {
    assert!(rpc_result(json!({"id":1,"error":{"code":-32600,"message":"rejected"}})).is_err());
    assert_eq!(rpc_result(json!({"id":1,"result":{"turn":{"id":"confirmed"}}})).unwrap()["turn"]["id"], "confirmed");
}

fn file_preview_fixture() -> (Value, Value, Value) {
    let request=json!({"threadId":"thread-a","turnId":"turn-a","itemId":"file-a"});
    let base=json!({"bubbleId":"approval-42","allowAccept":true,"allowReject":true});
    let record=json!({"source":"sdk","threadId":"thread-a","turnId":"turn-a","itemId":"file-a",
        "status":"inProgress","revision":"v1","previewError":"","changes":[{"path":"src/old.rs",
        "kind":{"type":"update","move_path":"src/new.rs"},"diff":"@@ -1 +1 @@\n-old\n+完整🦅"}]});
    (base,request,record)
}

#[test]
fn file_preview_exact_scope_preserves_complete_sdk_diff_and_move_path() {
    let (base,request,record)=file_preview_fixture();
    let card=file_change_card(base,&request,Some(&record));
    assert_eq!(card["previewComplete"],true);assert_eq!(card["allowAccept"],true);
    assert!(card["command"].as_str().unwrap().contains("src/old.rs"));
    assert!(card["command"].as_str().unwrap().contains("src/new.rs"));
    assert!(card["command"].as_str().unwrap().contains(record["changes"][0]["diff"].as_str().unwrap()));
    assert_eq!(card["changes"],record["changes"]);
    assert_eq!(card["previewRevision"].as_str().unwrap().len(),64);
    for field in ["threadId","turnId","itemId"] {
        let mut wrong=record.clone();wrong[field]=json!("unrelated");
        let blocked=file_change_card(json!({"bubbleId":"wrong","allowAccept":true,"allowReject":true}),&request,Some(&wrong));
        assert_eq!(blocked["allowAccept"],false,"mismatched {field} must not borrow another diff");
        assert_eq!(blocked["allowReject"],true);assert!(blocked["changes"].is_null());
        let mut absent=request.clone();absent.as_object_mut().unwrap().remove(field);
        assert!(file_change_key(&absent).is_none());
    }
}

#[test]
fn file_preview_missing_truncated_or_settled_details_never_enable_approval() {
    let (base,request,record)=file_preview_fixture();
    for changes in [json!([]),json!([{"path":"src/a","kind":{"type":"update"}}]),
        json!([{"path":"src/a","kind":{"type":"update"},"diff":null}]),
        json!([{"path":"src/a","kind":{"type":"update"},"diff":17}]),
        json!([{"path":"","kind":{"type":"add"},"diff":"+hello"}]),
        json!([{"path":"src/a","kind":{"type":"unknown"},"diff":"+hello"}])] {
        let mut invalid=record.clone();invalid["changes"]=changes;
        let card=file_change_card(base.clone(),&request,Some(&invalid));
        assert_eq!(card["allowAccept"],false);assert_eq!(card["allowReject"],true);
        assert!(!card["previewError"].as_str().unwrap().is_empty());
    }
    for kind in ["add","delete"] {for diff in [""," \n\t"] {
        let mut empty=record.clone();empty["changes"]=json!([{"path":"empty.txt","kind":{"type":kind},"diff":diff}]);
        let card=file_change_card(base.clone(),&request,Some(&empty));
        assert_eq!(card["previewComplete"],true,"legal {kind} empty/whitespace SDK diff is complete");
        assert_eq!(card["allowAccept"],true);assert_eq!(card["changes"][0]["diff"],diff);
        assert!(!card["command"].as_str().unwrap().trim().is_empty());
    }}
    let mut large=record.clone();large["changes"][0]["diff"]=json!("+".repeat(FILE_PREVIEW_CHARS+1));
    let card=file_change_card(base.clone(),&request,Some(&large));
    assert_eq!(card["previewComplete"],false);assert_eq!(card["allowAccept"],false);
    assert!(card["command"].as_str().unwrap().chars().count()<large["changes"][0]["diff"].as_str().unwrap().chars().count()+1000);
    for status in ["completed","declined","failed"] {
        let mut settled=record.clone();settled["status"]=json!(status);
        let card=file_change_card(base.clone(),&request,Some(&settled));
        assert_eq!(card["allowAccept"],false);assert_eq!(card["allowReject"],true);
    }
}

#[test]
fn file_preview_patch_revision_invalidates_the_previous_approval_identity() {
    let (base,request,mut record)=file_preview_fixture();
    let old=file_change_card(base.clone(),&request,Some(&record));
    record["changes"][0]["diff"]=json!("@@ -1 +1 @@\n-old\n+new patch");record["revision"]=json!("v2");
    let current=file_change_card(base,&request,Some(&record));
    assert_ne!(old["previewRevision"],current["previewRevision"]);assert_ne!(old["bubbleId"],current["bubbleId"]);
    assert_eq!(current["allowAccept"],true);assert!(current["command"].as_str().unwrap().contains("new patch"));
}

#[test]
fn file_preview_history_survives_store_reload_and_keeps_only_the_owned_thread() {
    let (root,store)=fixture_store("file-history");
    let session=create_session(&store,root.to_str().unwrap(),"","",None).unwrap()["sessionId"].as_str().unwrap().to_owned();
    let (_,_,one)=file_preview_fixture();let mut two=one.clone();two["turnId"]=json!("turn-b");
    let mut other=one.clone();other["threadId"]=json!("different-thread");
    store.mutate_sessions(|d|{let row=d.sessions.iter_mut().find(|s|s.id==session).unwrap();
        row.extra.insert("chatgptThreadId".into(),json!("thread-a"));
        row.extra.insert("chatgptNativeFileChanges".into(),json!({"one":one,"two":two,"unrelated":other}));}).unwrap();
    let restored=Store::load(root);let history=file_change_history(&restored,&session);
    assert_eq!(history.len(),2);assert!(history.iter().all(|r|r["threadId"]=="thread-a"));
    assert!(history.iter().any(|r|r["turnId"]=="turn-a"));assert!(history.iter().any(|r|r["turnId"]=="turn-b"));
}

#[test]
fn unattended_preserves_restricted_permission_profile_without_full_access() {
    let original=json!({"activePermissionProfile":{"id":":workspace"},
        "sandbox":{"type":"workspaceWrite","writableRoots":["C:/project"]},"approvalPolicy":"on-request"});
    assert_eq!(confirmed_preserved_permissions(&original,&original).unwrap(),original);
    let expanded=json!({"activePermissionProfile":{"id":":danger-full-access"},
        "sandbox":{"type":"dangerFullAccess"},"approvalPolicy":"never"});
    assert!(confirmed_preserved_permissions(&expanded,&original).is_err());
    let mut changed=original.clone();changed["sandbox"]["writableRoots"]=json!(["C:/"]);
    assert!(confirmed_preserved_permissions(&changed,&original).is_err());
    assert!(confirmed_preserved_permissions(&json!({}),&original).is_err());
}
