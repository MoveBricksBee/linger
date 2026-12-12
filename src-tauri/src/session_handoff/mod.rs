//! 跨客户端会话转移恢复（支持全部 7 个客户端：ChatGPT、Cursor、Grok CLI、Grok Bot、Claude Code、Antigravity、Kiro/Kiro IDE）。

pub mod capabilities;
pub mod prompt;
pub mod repository;
pub mod runtime;
pub mod transcript;
pub mod types;

#[cfg(test)]
mod tests;

pub use runtime::{attach, handle_request, on_native_turn_settled, on_wait_arrived, Runtime};

use serde_json::Value;
use tauri::AppHandle;

#[tauri::command(async)]
pub fn session_handoff_request(app: AppHandle, request: Value) -> Result<Value, String> {
    handle_request(&app, request, false)
}

pub fn mobile_request(app: &AppHandle, body: &Value) -> Result<Value, String> {
    handle_request(app, body.clone(), true)
}
