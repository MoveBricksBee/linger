use std::error::Error;
use std::path::PathBuf;

use serde_json::{json, Value};
use tauri::{Manager, State, WebviewUrl, WebviewWindowBuilder};

use crate::store::Store;
use crate::wait::WaitState;

const BRIDGE_SOURCE: &[u8] = include_bytes!("../resources/mcp/linger_mcp_bridge.js");

struct BridgeFiles {
    script: PathBuf,
    port_file: PathBuf,
}

#[tauri::command(async)]
fn standalone_state(
    session_id: Option<String>,
    store: State<Store>,
    wait: State<WaitState>,
    files: State<BridgeFiles>,
) -> Value {
    let snapshot = wait.snapshot(None);
    let counts = &snapshot["sessionQueueCounts"];
    let (sessions, selected, messages) = store.read(|data| {
        let selection = session_id
            .as_deref()
            .and_then(|id| data.sessions.sessions.iter().find(|session| session.id == id))
            .or_else(|| {
                data.sessions.sessions.iter().find(|session| {
                    counts[&session.id].as_u64().unwrap_or_default() > 0
                })
            })
            .or_else(|| data.sessions.sessions.first());
        let sessions: Vec<_> = data.sessions.sessions.iter().map(|session| {
            json!({
                "id": session.id,
                "title": session.display_title(),
                "pending": counts[&session.id].as_u64().unwrap_or_default(),
                "updatedAt": session.messages.last().map(|message| message.ts)
            })
        }).collect();
        let messages: Vec<_> = selection.into_iter().flat_map(|session| {
            session.messages.iter().skip(session.messages.len().saturating_sub(120))
        }).map(|message| {
            json!({"id": message.id, "role": message.role, "body": message.body, "ts": message.ts})
        }).collect();
        (sessions, selection.map(|session| session.id.clone()), messages)
    });
    let request_id = selected.as_deref().and_then(|id| {
        if wait.has_structured_decision(id) {
            return None;
        }
        wait.front_reply_target(id).map(|target| target.request_id)
    });
    json!({
        "sessions": sessions,
        "selectedId": selected,
        "messages": messages,
        "requestId": request_id,
        "bridgeReady": wait.bridge_port().is_some(),
        "mcp": {
            "command": "node",
            "args": [files.script],
            "env": { "LINGER_BRIDGE_PORT_FILE": files.port_file }
        }
    })
}

#[tauri::command(async)]
fn standalone_reply(
    session_id: String,
    request_id: String,
    text: String,
    store: State<Store>,
    wait: State<WaitState>,
) -> Result<bool, String> {
    if text.trim().is_empty() {
        return Err("请输入回复内容".into());
    }
    let _activity = store.reserve_reply(&session_id, None)?;
    let target = wait
        .front_reply_target(&session_id)
        .filter(|target| target.request_id == request_id)
        .ok_or("这条请求已变更，请刷新后再回复")?;
    let result = crate::commands::resolve_and_append_for_target(
        &store, &wait, &session_id, text, Vec::new(), Some(&target),
    )?;
    Ok(result.as_bool() == Some(true))
}

fn setup(app: &mut tauri::App<tauri::Wry>) -> Result<(), Box<dyn Error>> {
    let directory = match std::env::var_os("LINGER_STANDALONE_DATA_DIR") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => app.path().app_data_dir()?.join("standalone"),
    };
    std::fs::create_dir_all(&directory)?;
    if crate::single_instance::hand_off_to_running_instance(&directory) {
        app.handle().exit(0);
        return Ok(());
    }

    let script = directory.join("linger_mcp_bridge.cjs");
    let port_file = directory.join("bridge.port");
    crate::account_vault::durable_write(&script, BRIDGE_SOURCE).map_err(std::io::Error::other)?;
    app.manage(Store::load(directory.clone()));
    let wait = WaitState::default();
    wait.enable_replying_persist(directory.join("replying.json"));
    app.manage(wait.clone());

    let bridge = crate::bridge::start_with_port_file(
        wait.clone(), port_file.clone(), Some(app.handle().clone()),
    ).map_err(std::io::Error::other)?;
    crate::single_instance::record(&directory, bridge.port);
    app.manage(bridge);
    app.manage(BridgeFiles { script, port_file });
    crate::bridge::spawn_wait_ticker(wait, app.handle().clone());

    WebviewWindowBuilder::new(
        app, crate::MAIN_WINDOW_LABEL, WebviewUrl::App("index.html".into()),
    )
    .title("Linger")
    .inner_size(1100.0, 760.0)
    .min_inner_size(460.0, 460.0)
    .build()?;
    Ok(())
}

pub(crate) fn run() {
    tauri::Builder::default()
        .setup(setup)
        .invoke_handler(tauri::generate_handler![standalone_state, standalone_reply])
        .run(crate::app_context())
        .expect("could not start Linger desktop");
}
