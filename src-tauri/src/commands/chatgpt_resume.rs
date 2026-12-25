use serde_json::Value;
use tauri::State;
use crate::{store::Store, wait::WaitState};

#[tauri::command(async)]
pub fn resume_chatgpt_task(store: State<Store>, wait: State<WaitState>, session_id: String,
    pause_id: String, check_only: Option<bool>) -> Result<Value, String> {
    crate::platforms::chatgpt_resume::resume(&store, &wait, &session_id, &pause_id,
        check_only.unwrap_or(false), crate::platforms::chatgpt_desktop::SendOrigin::Desktop)
}

#[tauri::command(async)]
pub fn chatgpt_session_lifecycle(store: State<Store>, wait: State<WaitState>, session_id: String,
    action: String, expected_revision: Option<u64>) -> Result<Value, String> {
    crate::platforms::chatgpt_lifecycle::request(&store, &wait, &session_id, &action, expected_revision)
}

#[tauri::command(async)]
pub fn chatgpt_task_recovery(
    app: tauri::AppHandle,
    store: State<Store>,
    wait: State<WaitState>,
    request: Value,
) -> Result<Value, String> {
    crate::platforms::chatgpt_native::task_recovery::control(&store, &wait, Some(app), &request)
}
