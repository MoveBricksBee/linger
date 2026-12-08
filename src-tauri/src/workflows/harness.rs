//! Debug-only, token-protected loopback host for real-client integration tests.
//! A fresh profile is mandatory. It never replaces the running user's instance.
use super::Result;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::Arc,
};
use tauri::Manager;

pub fn run(profile: PathBuf) -> Result<()> {
    if profile.exists() {
        let saved = fs::read(profile.join("control.json")).ok()
            .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok());
        let requested = std::env::var("LINGER_TEST_RESUME_TOKEN").ok();
        let permitted = requested.as_deref().is_some_and(|token| !token.is_empty()
            && saved.as_ref().and_then(|v| v["token"].as_str()) == Some(token));
        if !permitted {
            return Err("workflow_test_profile_must_be_new".into());
        }
    }
    // The test control credential must not reach model/MCP child environments.
    std::env::remove_var("LINGER_TEST_RESUME_TOKEN");
    let test_executable = std::env::var_os("LINGER_TEST_NATIVE_EXECUTABLE").map(PathBuf::from);
    std::env::remove_var("LINGER_TEST_NATIVE_EXECUTABLE");
    let shared_pipe=std::env::var("LINGER_TEST_SHARED_OWNER_PIPE").ok();
    std::env::remove_var("LINGER_TEST_SHARED_OWNER_PIPE");
    fs::create_dir_all(&profile).map_err(|e| e.to_string())?;
    let profile = profile.canonicalize().map_err(|e| e.to_string())?;
    crate::artifacts::init(&profile);
    let bridge_file = profile.join("bridge.port");
    let script = profile.join("linger_mcp_bridge.js");
    fs::write(
        &script,
        include_bytes!("../../resources/mcp/linger_mcp_bridge.js"),
    )
    .map_err(|e| e.to_string())?;
    std::env::set_var("LINGER_BRIDGE_PORT_FILE", &bridge_file);
    std::env::set_var("LINGER_WORKFLOW_BRIDGE_SCRIPT", &script);
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = crate::mobile::generate_token()?;
    let ready = profile.join("control.json");
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .setup(move |app| {
            app.manage(crate::store::Store::load(profile.clone()));
            app.manage(Arc::new(crate::license::LicenseGate::open(profile.clone())));
            crate::platforms::decision_registry::initialize(&profile)?;
            app.manage(Arc::new(crate::session_autonomy_runtime::Runtime::open(&profile)));
            let wait = crate::wait::WaitState::default();
            // Match ordinary startup: restored MCP waits have no live channel
            // until their owner reconnects or native recovery settles them.
            wait.enable_replying_persist(profile.join("replying.json"));
            {
                let store = app.state::<crate::store::Store>();
                crate::platforms::grok::restore_persisted_wait_state(&store, &wait);
                let _ = crate::platforms::chatgpt_identity::reconcile(&store, &wait);
            }
            app.manage(wait.clone());
            let bridge = crate::bridge::start_with_port_file(
                wait.clone(),
                bridge_file.clone(),
                Some(app.handle().clone()),
            )?;
            app.manage(bridge);
            let cursor_bridge = crate::autochat::LingerBridge::default();
            let auto_chat = crate::autochat::AutoChatState::default();
            let cursor_port = if std::env::var("LINGER_TEST_CURSOR_BRIDGE").as_deref() == Ok("1") {
                Some(crate::autochat::linger_bridge::start_with(cursor_bridge.clone(), auto_chat.clone(), None, 0)?.port)
            } else { None };
            app.manage(cursor_bridge);
            if cursor_port.is_some() {
                crate::bridge::spawn_replying_status_poller(app.handle().clone());
            }
            app.manage(auto_chat);
            let mobile = crate::mobile::MobileState::default();
            mobile.configure(true, token.clone());
            mobile.set_persist_dir(&profile);
            app.manage(mobile.clone());
            app.manage(crate::quick_commands::install(profile.clone()));
            app.manage(crate::reply_toast::ToastState::default());
            let mirror = Arc::new(crate::mirror::MirrorRuntime::new(Arc::new(
                crate::mirror::store::UnavailableBubbles,
            )));
            app.manage(mirror);
            app.manage(super::repository::Repository::open(
                &profile.join("workflows.db"),
            )?);
            super::runtime::attach(app.handle());
            let grok = Arc::new(crate::platforms::grok::GrokRuntime::new());
            grok.attach(app.handle().clone(), wait.clone());
            crate::platforms::grok::install(grok.clone());
            app.manage(grok);
            crate::platforms::acp_cli::attach_all(app.handle(), &wait);
            crate::platforms::chatgpt_desktop::attach(app.handle().clone());
            if let Some(path) = test_executable.as_ref() {
                crate::platforms::chatgpt_native::set_test_executable(path.clone())?;
            }
            if let Some(pipe)=shared_pipe.as_ref(){crate::platforms::chatgpt_native::set_test_shared_pipe(pipe.clone())?;}
            crate::platforms::chatgpt_native::attach(app.handle().clone());
            crate::session_autonomy_runtime::attach(app.handle().clone());
            crate::platforms::antigravity_desktop::attach(app.handle().clone());
            let phone = crate::mobile::start_with(
                mobile, Arc::new(crate::mobile::TauriHost(app.handle().clone())), "127.0.0.1", 0,
            )?;
            app.state::<crate::store::Store>().mutate_settings(|settings| {
                settings.mobile_sync_enabled = true;
                settings.mobile_sync_port = f64::from(phone.port);
                settings.mobile_sync_token = token.clone();
                settings.reply_sound_enabled = false;
            })?;
            app.state::<super::repository::Repository>()
                .recover(crate::store::now_ms())?;
            super::runtime::spawn(app.handle());
            crate::platforms::chatgpt_desktop::dispatch_queued_phone_replies();
            let handle = app.handle().clone();
            let server_token = token.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    if let Ok(stream) = stream {
                        let app = handle.clone();
                        let token = server_token.clone();
                        std::thread::spawn(move || {
                            if let Err(error) = serve(stream, &app, &token) {
                                eprintln!("[workflow-test] {error}");
                            }
                        });
                    }
                }
            });
            fs::write(
                &ready,
                serde_json::to_vec(&json!({"port":port,"mobilePort":phone.port,"cursorPort":cursor_port,"token":token,
                    "profile":profile,"pid":std::process::id()}))?,
            )?;
            Ok(())
        })
        .run(crate::app_context())
        .map_err(|e| e.to_string())
}

fn serve(mut stream: TcpStream, app: &tauri::AppHandle, token: &str) -> Result<()> {
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    let mut words = line.split_whitespace();
    let method = words.next().unwrap_or("").to_owned();
    let path = words.next().unwrap_or("").to_owned();
    let mut length = 0usize;
    let mut auth = false;
    let mut header_bytes = line.len();
    loop {
        line.clear();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        header_bytes += line.len();
        if header_bytes > 16 * 1024 {
            return Err("oversized_test_headers".into());
        }
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().map_err(|_| "invalid_length")?;
            }
            if name.eq_ignore_ascii_case("authorization") {
                auth = value.trim() == format!("Bearer {token}");
            }
        }
    }
    let (status, value) = if !auth {
        (401, json!({"error":"unauthorized"}))
    } else if length > 128 * 1024 * 1024 {
        (413, json!({"error":"body_too_large"}))
    } else {
        let mut body = vec![0; length];
        reader.read_exact(&mut body).map_err(|e| e.to_string())?;
        let value = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).map_err(|e| e.to_string())?
        };
        match path.as_str() {
            "/chatgpt/state" if method == "GET" => {
                let store = app.state::<crate::store::Store>();
                let wait = app.state::<crate::wait::WaitState>();
                (200, crate::mobile::mobile_state_json(&store, &wait, None))
            }
            "/chatgpt" if method == "POST" => match chatgpt_control(app, &value) {
                Ok(value) => (200, value),
                Err(error) => (409, json!({"error":error})),
            },
            "/session-autonomy" if method=="POST" => match crate::session_autonomy_runtime::request(app,value.clone()) {
                Ok(v) => (200, v),
                Err(e) => (409, crate::session_autonomy_runtime::request_error(&value, &e)),
            },
            "/session-autonomy/quota-fixture" if method=="POST" => {crate::quota::set_autonomy_test_quota(value.clone());(200,json!({"ok":true}))},
            "/workflows" => match super::commands::mobile(app, &method, &value) {
                Ok(v) => (200, v),
                Err(e) => (409, json!({"error":e})),
            },
            "/shutdown" if method == "POST" => {
                let app = app.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    app.exit(0);
                });
                (200, json!({"ok":true}))
            }
            _ => (404, json!({"error":"not_found"})),
        }
    };
    let bytes = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
    write!(stream,"HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len()).map_err(|e|e.to_string())?;
    stream.write_all(&bytes).map_err(|e| e.to_string())
}

/// Exercise production routes in a private, token-protected debug profile.
/// No operation grants permissions or approves a decision automatically.
fn chatgpt_control(app: &tauri::AppHandle, body: &Value) -> Result<Value> {
    let store = app.state::<crate::store::Store>();
    let wait = app.state::<crate::wait::WaitState>();
    let bridge = app.state::<crate::autochat::LingerBridge>();
    let session = body["sessionId"].as_str().unwrap_or("");
    match body["op"].as_str().unwrap_or("") {
        "prepare" => crate::platforms::chatgpt_native::prepare_test_session(&store,&wait,session),
        "observe" => crate::platforms::chatgpt_native::observe_shared_session(&store,&wait,session).map(|_|json!(true)),
        "create" => {
            let cwd = body["cwd"].as_str().ok_or("missing_cwd")?;
            let model = body["model"].as_str().unwrap_or("");
            let effort = body["effort"].as_str().unwrap_or("");
            let transport = match body.get("transport") {
                None | Some(Value::Null) => "desktop",
                Some(Value::String(value)) => value.as_str(),
                _ => return Err("invalid_chatgpt_transport".into()),
            };
            match transport {
                "silent" => crate::platforms::chatgpt_native::create_session(
                    &store, cwd, model, effort, body.get("modelParams"),
                ),
                "desktop" => crate::platforms::chatgpt_desktop::create_session_with_options(
                    &store, cwd, model, effort, body.get("modelParams"),
                ),
                _ => Err("invalid_chatgpt_transport".into()),
            }
        }
        "send" => {
            let text = body["text"].as_str().unwrap_or("").to_owned();
            let images = body["images"].as_array().cloned().unwrap_or_default();
            match body.get("deliveryId") {
                None | Some(Value::Null) => crate::commands::resolve_or_resume_and_append(
                    &store, &wait, &bridge, session, text, images,
                ),
                Some(Value::String(id)) if !id.trim().is_empty() => {
                    if crate::commands::session_is_antigravity(&store, session) {
                        return crate::commands::submit_desktop_reply(
                            &store, &wait, &bridge, session, text, images, Some(id), None, None,
                        );
                    }
                    if !crate::commands::session_is_chatgpt(&store, session) {
                        return Err("delivery_id_requires_chatgpt_session".into());
                    }
                    if let Some(user_message_id) = body["afterUserMessageId"].as_str() {
                        return crate::commands::submit_desktop_reply(
                            &store, &wait, &bridge, session, text, images,
                            Some(id), None, Some(user_message_id),
                        );
                    }
                    crate::commands::resolve_chatgpt_reply_with_delivery(
                        &store, &wait, session, text, images,
                        crate::platforms::chatgpt_desktop::SendOrigin::Desktop, Some(id),
                    )
                }
                _ => Err("invalid_delivery_id".into()),
            }
        }
        "stop" => crate::commands::stop_session_and_close(
            &store, &wait, &bridge, session, body["antigravityStopTarget"].as_str(),
        ),
        "recycle" => crate::commands::delete_session_and_waits(&store, &wait, session)
            .map(|(removed, waits)| json!({"removed":removed,"waits":waits})),
        "stop_sessions" => {
            let sessions = match body.get("sessionIds") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(ids)) => ids.iter().map(|id| {
                    id.as_str().filter(|id| !id.trim().is_empty())
                        .map(str::to_owned).ok_or_else(|| "invalid_session_ids".to_owned())
                }).collect::<std::result::Result<Vec<_>, _>>()?,
                _ => return Err("invalid_session_ids".into()),
            };
            crate::commands::stop_sessions_and_close(
                &store, &wait, &bridge, sessions, body["antigravityStopTargets"].as_object(),
            )
        }
        "model" => crate::commands::session_model_json(&store, &bridge, session),
        "set_model" => crate::commands::set_session_model_json(
            &store, &bridge, session, body["model"].as_str().unwrap_or(""),
            body["effort"].as_str().unwrap_or(""), false, body.get("modelParams"),
        ),
        "decision" => crate::commands::resolve_decision_json(
            &store, &bridge, session, body["bubbleId"].as_str().unwrap_or(""),
            body["kind"].as_str().unwrap_or(""), body["action"].as_str().unwrap_or(""),
            body.get("answers"),
        ),
        "delete" => crate::commands::delete_session(session.to_owned(), app.state(), app.state(), app.clone()),
        "clear_all" => crate::commands::clear_all_sessions(app.state(), app.state(), app.clone()),
        "set_mobile_enabled" => {
            let enabled = body["enabled"].as_bool().ok_or("missing_enabled")?;
            let mut settings = store.read(|data| data.settings.clone());
            settings.mobile_sync_enabled = enabled;
            crate::commands::update_settings(app.clone(), settings, app.state())
        }
        "wait_state" => Ok(wait.snapshot(Some(session))),
        _ => Err("unsupported_chatgpt_test_operation".into()),
    }
}
