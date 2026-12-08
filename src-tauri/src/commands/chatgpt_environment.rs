use serde_json::Value;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

#[tauri::command]
pub async fn linger_chatgpt_environment_confirm(window: tauri::WebviewWindow) -> Result<bool, String> {
    // WKWebView has no browser confirm handler. Use a parented native dialog,
    // and keep its blocking wait off the UI/event-loop thread.
    tauri::async_runtime::spawn_blocking(move || {
        eprintln!("[chatgpt-environment] restart confirmation requested");
        let confirmed = window.dialog()
            .message("修复连接需要重启 ChatGPT。正常退出失败时将结束其主进程后重启，正在进行的对话可能中断，未发送内容可能丢失。请先保存内容。")
            .title("修复 ChatGPT 连接")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom("重启并修复".into(), "取消".into()))
            .parent(&window)
            .blocking_show();
        eprintln!("[chatgpt-environment] restart confirmed={confirmed}");
        confirmed
    }).await.map_err(|e| format!("无法显示重启确认，请重试: {e}"))
}

#[tauri::command]
pub async fn linger_chatgpt_environment_status() -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(crate::platforms::chatgpt_desktop::environment_status)
        .await.map_err(|e| format!("环境检查中断，请重试: {e}"))?
}

#[tauri::command]
pub async fn linger_chatgpt_environment_repair(confirm_restart: bool) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        eprintln!("[chatgpt-environment] repair requested");
        let result = crate::platforms::chatgpt_desktop::repair_environment(confirm_restart);
        match &result {
            Ok(_) => eprintln!("[chatgpt-environment] repair connected"),
            Err(error) => eprintln!("[chatgpt-environment] repair failed: {error}"),
        }
        result
    }).await.map_err(|e| format!("环境修复中断，请重试: {e}"))?
}
