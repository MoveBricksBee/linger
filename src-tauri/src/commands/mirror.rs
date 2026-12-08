//! 过程镜像的命令面。
//!
//! 与 `refund` 那一层同样的分工：这里只做载荷翻译与事件推送，逻辑都在 `crate::mirror`，
//! 于是那一层不依赖 Tauri，单测里直接跑。

use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use super::log_call;
use super::Payload;
use crate::mirror::{MirrorEmitter, MirrorRuntime};
use crate::platforms::chatgpt_lifecycle::{guard_history, is_deleted};
use crate::store::Store;

pub struct TauriMirrorEmitter(pub AppHandle);

impl MirrorEmitter for TauriMirrorEmitter {
    fn emit(&self, snapshot: &Value) {
        if let (Some(store), Some(id)) = (self.0.try_state::<Store>(), snapshot["composerId"].as_str()) {
            if is_deleted(&store, id) { return; }
        }
        let _ = self.0.emit("mirror:steps", snapshot);
        // 手机端按 composerId 转发给订了这个对话的客户端，与桌面同源同帧；
        // 没开手机同步时这一步是空转。
        if let Some(mobile) = self.0.try_state::<crate::mobile::MobileState>() {
            mobile.broadcast_mirror(snapshot);
        }
    }
}

fn composer_of(payload: &Option<Value>) -> String {
    payload
        .as_ref()
        .and_then(|v| v.get("composerId"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// 订阅者身份：`<窗口 label>:<来源>`。
///
/// 带上窗口 label 是为了 reload 不泄漏——重载后的 webview 用同一个 label 重订，
/// 在集合里是幂等插入；带上来源（chat / panel）是为了同一窗口里聊天视图与
/// 批量面板对同一个 composer 的订阅互不踢掉。
fn subscriber_of(window: &tauri::WebviewWindow, payload: &Option<Value>) -> String {
    let feed = payload
        .as_ref()
        .and_then(|v| v.get("feed"))
        .and_then(Value::as_str)
        .unwrap_or("panel");
    format!("{}:{feed}", window.label())
}

/// 订阅一个对话的过程。**展开面板才调，收起就退订**——
/// 不订阅一次查询都不发，这是批量跑 50 个任务时开销的全部区别。
#[tauri::command(async)]
pub fn mirror_subscribe(
    window: tauri::WebviewWindow,
    runtime: State<Arc<MirrorRuntime>>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("mirror_subscribe", &payload);
    let composer_id = composer_of(&payload);
    if composer_id.is_empty() {
        return Err("缺少 composerId".into());
    }
    let app = window.app_handle().clone();
    let store = app.state::<Store>();
    guard_history(&store, &composer_id)?;
    let antigravity = crate::commands::session_is_antigravity(&app.state::<crate::store::Store>(), &composer_id);
    let acp = crate::platforms::acp_cli::mirror_runtime_for_session(&app.state::<crate::store::Store>(), &composer_id);
    if antigravity || acp.is_some() { runtime.register_external_source(&composer_id); }
    crate::platforms::grok::prepare_external_mirror(&app, &composer_id);
    let chatgpt = crate::platforms::chatgpt_mirror::prepare(&app, &runtime, &composer_id);
    runtime.start();
    let snap = runtime.subscribe(&composer_id, &subscriber_of(&window, &payload));
    if chatgpt { crate::platforms::chatgpt_mirror::replay(&app, &runtime, &composer_id); }
    crate::platforms::grok::runtime_for_id(&composer_id).replay_into(&runtime, &composer_id);
    if let Some(acp) = acp.as_ref() {
        acp.replay_into(&runtime, &composer_id);
    }
    if crate::platforms::is_chatgpt_id(&composer_id) {
        crate::platforms::chatgpt_desktop::replay_into(&runtime, &composer_id);
    }
    if antigravity {
        crate::platforms::antigravity_desktop::prepare_mirror(&app, &runtime, &composer_id);
    }
    let snapshot = if crate::platforms::grok::mirror_is_memory(&composer_id)
        || chatgpt
        || acp.is_some()
        || crate::platforms::is_chatgpt_id(&composer_id)
        || antigravity
    {
        runtime.snapshot(&composer_id)
    } else {
        snap
    };
    if let Err(error) = guard_history(&store, &composer_id) {
        runtime.forget(&composer_id);
        return Err(error);
    }
    Ok(snapshot)
}

#[tauri::command(async)]
pub fn mirror_unsubscribe(
    window: tauri::WebviewWindow,
    runtime: State<Arc<MirrorRuntime>>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("mirror_unsubscribe", &payload);
    let composer_id = composer_of(&payload);
    runtime.unsubscribe(&composer_id, &subscriber_of(&window, &payload));
    Ok(json!({ "ok": true }))
}

/// 拿一份当前快照，不等下一次轮询。前端刚展开时用它先把界面填上。
#[tauri::command(async)]
pub fn mirror_get(runtime: State<Arc<MirrorRuntime>>, store: State<Store>, payload: Payload) -> Result<Value, String> {
    let id = composer_of(&payload);
    guard_history(&store, &id)?;
    let snapshot = runtime.snapshot(&id);
    guard_history(&store, &id)?;
    Ok(snapshot)
}

/// Paged, on-demand full visible ChatGPT execution records; separate from live windows.
#[tauri::command(async)]
pub fn mirror_archive(app: AppHandle, payload: Payload) -> Result<Value, String> {
    let session = composer_of(&payload);
    if session.is_empty() { return Err("缺少 composerId".into()); }
    mirror_presentation_query(&app, &session, payload.as_ref().unwrap_or(&Value::Null))
}

pub fn mirror_presentation_query(app: &AppHandle, session: &str, request: &Value) -> Result<Value,String> {
    let store = app.state::<Store>();
    guard_history(&store, session)?;
    if request["kind"] == "step" {
        let body = read_step_body(&store, &app.state::<Arc<MirrorRuntime>>(), session, request["bubbleId"].as_str().unwrap_or(""))?;
        return Ok(json!({"body":body}));
    }
    if request["kind"] == "preview" && !crate::commands::session_is_chatgpt(&app.state::<crate::store::Store>(),session) {
        let runtime=app.state::<Arc<MirrorRuntime>>();
        let snapshot=runtime.snapshot(session);
        let step=snapshot["steps"].as_array().and_then(|rows|rows.iter().find(|row|row["bubbleId"]==request["bubbleId"])).ok_or("找不到这条文件记录")?;
        let facet=&step["facet"];
        let path=facet["fullPath"].as_str().ok_or("文件没有完整路径")?;
        if facet["type"]!="file" || request["path"].as_str()!=Some(path) || !std::path::Path::new(path).is_absolute() {return Err("文件不属于这条记录".into());}
        return crate::artifacts::preview_local(path);
    }
    let archive = crate::platforms::chatgpt_mirror::archive_query(app,session,request)?;
    guard_history(&store, session)?;
    Ok(archive)
}

fn read_step_body(store: &Store, runtime: &MirrorRuntime, composer: &str, bubble: &str) -> Result<Value, String> {
    guard_history(store, composer)?;
    let body = runtime.step_body(composer, bubble);
    guard_history(store, composer)?;
    Ok(body)
}

/// 单步的展开体（逐行差异 / 完整输出 / 完整思考）。用户点开那一步才调，
/// 单气泡直取，不订阅、不进快照。
#[tauri::command(async)]
pub fn mirror_step_body(
    runtime: State<Arc<MirrorRuntime>>,
    store: State<Store>,
    payload: Payload,
) -> Result<Value, String> {
    let composer_id = composer_of(&payload);
    let bubble_id = payload
        .as_ref()
        .and_then(|v| v.get("bubbleId"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if composer_id.is_empty() || bubble_id.is_empty() {
        return Err("缺少 composerId / bubbleId".into());
    }
    read_step_body(&store, &runtime, &composer_id, bubble_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chatgpt_lifecycle_deleted_step_body_is_blocked_and_watch_is_removed() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-deleted-mirror-"));
        let store = Store::load(dir.clone());
        let id = "chatgpt-mirror-fixture";
        store.op_upsert_empty_session(id).unwrap();
        let runtime = MirrorRuntime::new(Arc::new(crate::mirror::store::UnavailableBubbles));
        runtime.register_external_source(id);
        runtime.subscribe(id, "desktop");
        runtime.subscribe(id, "phone");
        let frame = json!({"composerId":id,"bubbles":[
            {"bubbleId":"step","type":2,"text":"","thinking":"fixture command log ".repeat(150)}
        ]});
        runtime.ingest_stream(&frame);
        assert_eq!(read_step_body(&store, &runtime, id, "step").unwrap()["kind"], "think");

        store.mutate_sessions(|data| {
            data.sessions[0].extra.insert(crate::platforms::chatgpt_lifecycle::FIELD.into(), json!({"state":"deleted"}));
        }).unwrap();
        assert!(read_step_body(&store, &runtime, &format!(" {id} "), "step").is_err());
        assert!(!runtime.snapshot(id)["steps"].as_array().unwrap().is_empty());
        runtime.forget(id);
        runtime.ingest_stream(&frame);
        assert!(runtime.snapshot(id)["steps"].as_array().unwrap().is_empty());
        assert!(!runtime.subscribed().contains(&id.to_owned()));
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}
