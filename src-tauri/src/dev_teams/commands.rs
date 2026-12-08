use super::{types::Request, Result, Runtime};
use serde_json::Value;
use tauri::State;

fn authorized(window: &tauri::WebviewWindow) -> Result<()> {
    if window.label() != crate::MAIN_WINDOW_LABEL {
        return Err("team_window_unauthorized".into());
    }
    Ok(())
}

#[tauri::command(async)]
pub fn dev_team_conversation_context(
    session_id: Option<String>,
    window: tauri::WebviewWindow,
    store: State<crate::store::Store>,
) -> Result<Value> {
    authorized(&window)?;
    Ok(store.read(|data| {
        let id = session_id
            .as_deref()
            .or(data.sessions.active_session_id.as_deref())
            .unwrap_or("");
        let workspace = data
            .sessions
            .sessions
            .iter()
            .find(|s| s.id == id)
            .and_then(|s| s.workspace.as_deref())
            .unwrap_or("");
        serde_json::json!({"sessionId":id,"workspace":workspace})
    }))
}

#[tauri::command(async)]
pub fn dev_team_status(runtime: State<Runtime>) -> Value {
    runtime.status()
}

#[tauri::command(async)]
pub fn dev_team_set_enabled(
    enabled: bool,
    window: tauri::WebviewWindow,
    runtime: State<Runtime>,
) -> Result<Value> {
    authorized(&window)?;
    runtime.set_enabled(enabled)
}

#[tauri::command(async)]
pub fn dev_team_request(
    mut request: Request,
    window: tauri::WebviewWindow,
    runtime: State<Runtime>,
    store: State<crate::store::Store>,
    app: tauri::AppHandle,
) -> Result<Value> {
    authorized(&window)?;
    if let Request::SubmitAutonomousGoal {
        session_id,
        source_path,
        ..
    } = &mut request
    {
        if !store.knows_session(session_id) {
            return Err("team_autonomous_session_missing".into());
        }
        if let Some(bound) = store.session_workspace(session_id) {
            if !source_path.is_empty()
                && std::fs::canonicalize(&bound).ok() != std::fs::canonicalize(&*source_path).ok()
            {
                return Err("team_autonomous_workspace_mismatch".into());
            }
            *source_path = bound;
        }
    }
    if let Request::GetAutonomousGoals { session_id } = &request {
        if !store.knows_session(session_id) {
            return Err("team_autonomous_session_missing".into());
        }
    }
    if let Request::ControlAutonomousGoal { session_id, .. } = &request {
        if !store.knows_session(session_id) {
            return Err("team_autonomous_session_missing".into());
        }
    }
    if let Request::AmendAutonomousGoal { session_id, .. } = &request {
        if !store.knows_session(session_id){return Err("team_autonomous_session_missing".into())}
    }
    let binding = match &request {
        Request::SubmitAutonomousGoal {
            session_id,
            source_path,
            ..
        } if store.session_workspace(session_id).is_none() => {
            Some((session_id.clone(), source_path.clone()))
        }
        _ => None,
    };
    runtime.attach(app);
    let value = runtime.request(request)?;
    if let Some((session, path)) = binding {
        store.op_stamp_workspace(&session, &path)?;
    }
    Ok(value)
}

#[tauri::command(async)]
pub fn dev_team_open_delivery(
    run_id: String,
    package_hash: String,
    window: tauri::WebviewWindow,
    runtime: State<Runtime>,
    app: tauri::AppHandle,
) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    authorized(&window)?;
    let package = runtime.request(Request::GetDelivery {
        run_id,
        package_hash,
    })?;
    let path = package["path"].as_str().ok_or("team_delivery_path")?;
    app.opener()
        .open_path(path, None::<String>)
        .map_err(|e| e.to_string())
}
