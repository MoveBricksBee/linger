// P0 skeleton - Tauri command stubs + Phase 1 真实实现（data 子模块）。
// Logs payload for P-1 runtime capture. See .linger-reference/command-contracts.md
#![allow(unused_variables)]
use serde_json::{json, Map, Value};
use tauri::{AppHandle, State};

use crate::autochat::decide::RetryCfg;
use crate::autochat::{
    self, orchestrator, AutoChatState, BatchPacing, LingerBridge, ModelParam, StartArgs,
};
use crate::cursor_net;
use crate::modes;
use crate::store::Store;

mod antigravity_environment;
pub use antigravity_environment::*;
mod chatgpt_environment;
pub use chatgpt_environment::*;
mod chatgpt_resume;
pub use chatgpt_resume::*;
mod client_inventory;
pub use client_inventory::*;
mod cursor_chats;
mod cursor_install;
mod data;
pub(crate) mod desktop_state;
mod fsops;
mod mcp_install;
mod mcp_peers;
mod mirror;
mod mobile_account;
mod mobile_sync;
mod platform;
mod refund;
mod screen;
pub mod titlebar;
pub(crate) mod workspace;
pub use cursor_chats::*;
pub(crate) use cursor_chats::{global_db_path, read_window_default_model, resolve_composer_model};
pub use cursor_install::*;
pub use data::*;
pub use desktop_state::*;
// 显式点名：手机端回复 / 删除复用的核心路径，glob 之外单独立一条免得可见性含糊。
pub(crate) use data::{read_reply_delivery_status, resolve_and_append, resolve_or_resume_and_append};
pub(crate) use data::{session_state_fields, session_state_json};
pub(crate) use client_inventory::inventory_for_host;
pub(crate) use data::{
    apply_grok_create_prefs, apply_owned_session_params, deliver_stashed_resume_to_wait,
    flush_stashed_resume, grok_compose_models_for_accounts, open_acp_session, open_claude_session,
    open_grok_cli_handoff_session, open_grok_cli_session, resolve_phone_reply, resolve_phone_reply_with_delivery, resolve_chatgpt_reply_with_delivery, session_acp_spec, session_is_chatgpt,
    session_is_grok_cli, set_composer_mode, set_grok_session_mode, set_owned_session_mode,
};
pub use fsops::*;
pub use mcp_install::*;
pub use mirror::*;
pub use mobile_account::*;
pub use mobile_sync::*;
pub use platform::*;
pub use refund::*;
pub use screen::*;
pub use titlebar::*;
pub use workspace::*;

/// 整包取参：把这次 invoke 的**整个 JSON body** 交给命令，而不是去 body 里
/// 找一个叫 `payload` 的键。
///
/// 为什么需要它：Tauri 是**按参数名当 key** 取值的
/// （`tauri::ipc::command` 的 `Deserializer::deserialize_option` → `v.get(self.key)`）。
/// 所以 `payload: Payload` 这个签名，实际要求前端发
/// `invoke("cmd", { payload: { … } })`。而前端（`tauriBridge`，是从原版包里
/// 还原出来的那一份，它才是契约的真身）一律发**扁平参数**：
/// `invoke("refund_update_config", { enabled: true })`。
///
/// 两边对不上时不会报错，只会静默地把 `payload` 判成 `None`——命令照常返回成功，
/// 只是一个参数都没看见。表现出来就是「点了开关没反应、也不报错」：
/// `refund_update_config` 收到 `None` → `update_config(&json!({}))` → 一个键都没应用，
/// 却照样把配置写回盘，于是快照里 `enabled` 永远是 `false`。
///
/// 空对象归一成 `None`：前端不带参数调用时 Tauri 送的是 `{}`，让这种情况与改动前
/// 逐字一致，免得原本吃 `None` 的分支换了条路走。
pub(crate) struct Payload(pub Option<Value>);

impl<'de, R: tauri::Runtime> tauri::ipc::CommandArg<'de, R> for Payload {
    fn from_command(
        command: tauri::ipc::CommandItem<'de, R>,
    ) -> Result<Self, tauri::ipc::InvokeError> {
        Ok(match command.message.payload() {
            tauri::ipc::InvokeBody::Json(Value::Object(map)) if map.is_empty() => Payload(None),
            tauri::ipc::InvokeBody::Json(value) => Payload(Some(value.clone())),
            tauri::ipc::InvokeBody::Raw(_) => Payload(None),
        })
    }
}

/// 解引用到 `Option<Value>`，这样 `payload.as_ref()`、`&payload` 这些既有写法
/// 一个字都不用改。
impl std::ops::Deref for Payload {
    type Target = Option<Value>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Per-command diagnostic logging toggle (default OFF).
///
/// `log_call`/`log_cmd` run on EVERY IPC command — including the ones the
/// frontend fires on every user action and on its status polls. Writing to
/// stderr synchronously on each call (and Debug-formatting the whole payload,
/// which for e.g. `write_file_content` is the entire file body) adds latency and
/// serializes threads on the stderr lock, which shows up as UI jank on Windows
/// dev consoles. Keep it off unless explicitly capturing runtime traffic via
/// `LINGER_LOG=1`.
pub(crate) fn logging_enabled() -> bool {
    use std::sync::OnceLock;
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LINGER_LOG")
            .map(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
            .unwrap_or(false)
    })
}

fn log_call(name: &str, payload: &Option<Value>) {
    if logging_enabled() {
        eprintln!("[stub] {name} payload={payload:?}");
    }
}

/// 创建一个**不弹控制台窗口**的子进程构造器。
///
/// Windows 上 `std::process::Command` 默认给子进程分配一个新控制台。对 GUI 程序
/// 来说，这就是每次 spawn 都在用户屏幕上弹一个 PowerShell/cmd 黑窗——而
/// `auto_chat_hook` 的状态检测每查一次就要拉起两个 powershell.exe
/// （cursor-locate + cursor-patch status），前端又会周期性轮询该状态，
/// 于是表现为"打开后老是弹 PowerShell 窗口"。
///
/// `CREATE_NO_WINDOW = 0x0800_0000`，配合 `.output()`（stdout/stderr 已被管道
/// 接走）即可完全静默执行。所有从桌面端拉起的外部进程都必须走这里。
pub(crate) fn no_window_command<S: AsRef<std::ffi::OsStr>>(program: S) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[tauri::command(async)]
pub fn lock_workspace(payload: Payload) -> Result<Value, String> {
    log_call("lock_workspace", &payload);
    Ok(Value::Null)
}

// pick_folder / pick_file / get_download_dir 在 `fsops` 真实现（要 AppHandle 起原生对话框）。

/// 命令名在 linger 的 157 表里，但这个前端**从不调用**它：群发走的是前端 outbox ——
/// `sessionStore.broadcastMessage(sessions, draft)` 只是给每个目标会话
/// `enqueueAction({type:"broadcast", draft, target_sessions})`，等各会话轮到自己时再发。
/// 后端要做的是把 `sessionQueueCounts` / `sessionRuntimeStatuses` 按会话给全（已实现），
/// 而不是在这里再写一条谁也不会走的群发路径。
#[tauri::command(async)]
pub fn broadcast(payload: Payload) -> Result<Value, String> {
    log_call("broadcast", &payload);
    Ok(Value::Null)
}


// cursor_list/clear_agent_chat_workspaces、cursor_list/clear_inactive_…、
// cursor_export_agent_transcript 与 cursor_get_composer_model 在 `cursor_chats`
// 真实现（读 Cursor 的 globalStorage）。




// cursor_get_custom_path / cursor_set_custom_path / cursor_get_default_path /
// cursor_select_executable_path / cursor_check_install_path / cursor_ensure_local_paths /
// cursor_check_auto_update_disabled / cursor_disable_auto_update / cursor_enable_auto_update
// 在 `cursor_install` 真实现。

/// 反混淆后全量扫描确认前端没有调用点：路径校验都并在 `cursor_check_install_path` 里做了。
#[tauri::command(async)]
pub fn cursor_validate_path(payload: Payload) -> Result<Value, String> {
    log_call("cursor_validate_path", &payload);
    Ok(Value::Null)
}












#[tauri::command(async)]
pub fn cursor_check_main_js_permission(payload: Payload) -> Result<Value, String> {
    log_call("cursor_check_main_js_permission", &payload);
    Ok(Value::Null)
}















#[tauri::command(async)]
pub fn overage_monitor_snapshot(payload: Payload) -> Result<Value, String> {
    log_call("overage_monitor_snapshot", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn overage_monitor_rows(payload: Payload) -> Result<Value, String> {
    log_call("overage_monitor_rows", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn overage_monitor_set_cap_threshold(payload: Payload) -> Result<Value, String> {
    log_call("overage_monitor_set_cap_threshold", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn overage_monitor_enabled_count(payload: Payload) -> Result<Value, String> {
    log_call("overage_monitor_enabled_count", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn overage_monitor_set_account(payload: Payload) -> Result<Value, String> {
    log_call("overage_monitor_set_account", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn overage_monitor_list_auth_sessions(payload: Payload) -> Result<Value, String> {
    log_call("overage_monitor_list_auth_sessions", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn overage_monitor_revoke_auth_session(payload: Payload) -> Result<Value, String> {
    log_call("overage_monitor_revoke_auth_session", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn overage_monitor_clear_logs(payload: Payload) -> Result<Value, String> {
    log_call("overage_monitor_clear_logs", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn overage_monitor_clear_arrears_block(payload: Payload) -> Result<Value, String> {
    log_call("overage_monitor_clear_arrears_block", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn overage_monitor_clear_ondemand_used_cap(payload: Payload) -> Result<Value, String> {
    log_call("overage_monitor_clear_ondemand_used_cap", &payload);
    Ok(Value::Null)
}

// list_cursor_skills 在 `workspace` 真实现（扫 `.cursor/skills`）。

// read_file_content / write_file_content / search_files_by_name / inspect_path /
// read_image_as_data_url / fs_watch_* 已在 `fsops` 真实现（stub 收不到入参：
// `payload: Payload` 只会匹配名为 payload 的键，而前端传的是 {path} 等）。

fn payload_str(payload: &Option<Value>, key: &str) -> Option<String> {
    payload
        .as_ref()
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// `[{id,value}]` → `Vec<ModelParam>`。
///
/// 只收两边都是字符串的那些，`id` 空的丢掉。值不做任何映射：布尔参数在 Cursor 那边
/// 存的就是 `"true"` / `"false"` 这两个字符串，这里替它「翻译」成真布尔会让它在
/// variants 表里对不上任何一档，然后静默退回默认档。
fn model_params_from_payload(payload: &Option<Value>) -> Vec<ModelParam> {
    payload
        .as_ref()
        .and_then(|v| v.get("modelParams"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let id = item.get("id").and_then(Value::as_str)?.trim();
                    let value = item.get("value").and_then(Value::as_str)?;
                    (!id.is_empty()).then(|| ModelParam {
                        id: id.to_string(),
                        value: value.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn start_args_from_payload(payload: &Option<Value>, default_mode_id: &str) -> StartArgs {
    let count = payload
        .as_ref()
        .and_then(|v| v.get("count"))
        .and_then(Value::as_u64)
        .unwrap_or(1) as u32;
    let selected_client_ids = payload
        .as_ref()
        .and_then(|v| v.get("selectedClientIds"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let (mode_id, config_trusted) = resolve_mode(payload, default_mode_id);
    let mode_config = modes::normalize_config(
        &mode_id,
        payload
            .as_ref()
            .filter(|_| config_trusted)
            .and_then(|v| v.get("modeConfig")),
    );
    StartArgs {
        count,
        selected_client_ids,
        command_template: payload_str(payload, "commandTemplate"),
        text: payload_str(payload, "text"),
        with_retry: modes::find(&mode_id)
            .map(|m| m.entry.with_retry())
            .unwrap_or(false),
        pacing: pacing_from_payload(payload, &mode_config),
        retry_cfg: retry_cfg_from_config(&mode_config),
        mode_id: Some(mode_id),
        // 「只创建，不发送」。缺省为 true，老调用点行为不变。
        submit: payload
            .as_ref()
            .and_then(|v| v.get("submit"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        session_mode: autochat::normalize_session_mode(
            payload_str(payload, "sessionMode").as_deref(),
        ),
        title_template: payload_str(payload, "titleTemplate"),
        // 两个模型旋钮都是「不给就别改」：`model` 空串 = 沿用 Cursor 当前模型，
        // `warmupModel` 缺席 = 跟随正式那一个（`start_batch` 里解析）。
        model: payload_str(payload, "model").unwrap_or_default(),
        max_mode: payload
            .as_ref()
            .and_then(|v| v.get("maxMode"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        model_params: model_params_from_payload(payload),
        warmup_model: payload_str(payload, "warmupModel"),
    }
}

/// 解析 `modeId`，返回 `(生效模式, 随附配置可不可信)`。
///
/// 认不出来的 id 回落到命令自己的内置模式，并**连带丢掉 `modeConfig`**：那份配置是
/// 按另一套 schema 填的，键名撞上了就套到回落模式头上，等于张冠李戴。
fn resolve_mode(payload: &Option<Value>, default_mode_id: &str) -> (String, bool) {
    match payload_str(payload, "modeId") {
        Some(id) if modes::find(&id).is_some() => (id, true),
        Some(unknown) => {
            eprintln!("[modes] 未知模式 {unknown}，回落 {default_mode_id}，随附配置一并忽略");
            (default_mode_id.to_string(), false)
        }
        None => (default_mode_id.to_string(), true),
    }
}

/// 派发节奏有三个来源，后者覆盖前者：`BatchPacing::default()` → 模式配置 →
/// 载荷里的 `pacing` 块。保留最后那一层是为了让不认识模式的老调用点行为逐字不变。
fn pacing_from_payload(payload: &Option<Value>, mode_config: &Map<String, Value>) -> BatchPacing {
    let mut pacing = BatchPacing::default();
    // 模式配置已按 schema 夹过范围，这里不重复夹。
    if let Some(v) = mode_config.get("launchDelayMs").and_then(Value::as_u64) {
        pacing.launch_delay_ms = v;
    }
    if let Some(v) = mode_config.get("warmupMs").and_then(Value::as_u64) {
        pacing.warmup_ms = v;
    }
    if let Some(v) = mode_config.get("burst").and_then(Value::as_bool) {
        pacing.burst = v;
    }
    let Some(node) = payload.as_ref().and_then(|v| v.get("pacing")) else {
        return pacing;
    };
    if let Some(v) = node.get("launchDelayMs").and_then(Value::as_u64) {
        pacing.launch_delay_ms = v.min(10_000);
    }
    if let Some(v) = node.get("warmupMs").and_then(Value::as_u64) {
        pacing.warmup_ms = v.min(60_000);
    }
    if let Some(v) = node.get("burst").and_then(Value::as_bool) {
        pacing.burst = v;
    }
    pacing
}

/// 重试参数：模式 schema 声明过的旋钮从配置取，没声明或没传的保持 `RetryCfg::default()`。
fn retry_cfg_from_config(mode_config: &Map<String, Value>) -> RetryCfg {
    let mut cfg = RetryCfg::default();
    if let Some(v) = mode_config.get("retryIdleMs").and_then(Value::as_u64) {
        cfg.retry_idle_ms = v;
    }
    if let Some(v) = mode_config
        .get("composerStalledRetryMs")
        .and_then(Value::as_u64)
    {
        cfg.composer_stalled_retry_ms = v;
    }
    if let Some(v) = mode_config.get("composerReviveMax").and_then(Value::as_u64) {
        cfg.composer_revive_max = v as u32;
    }
    cfg
}

/// 模式下拉与配置表单的数据源。
///
/// 保留为兼容壳：面板改走 [`list_panel_config`] 之后这里就没有调用点了，
/// 但留着，`list_panel_config` 才算「纯新增」，M1 的回滚就还是干净的。
#[tauri::command(async)]
pub fn list_modes(payload: Payload) -> Result<Value, String> {
    log_call("list_modes", &payload);
    Ok(modes::list_modes_json())
}

/// 面板要的全部配置：玩法注册表 + 全局档与它们各自摊开的块。
///
/// 一条命令还两样，而不是让前端再开一条往返去取块清单——两条各自到达的话，
/// 会出现「块摊开了但里头的标签是空的」。
#[tauri::command(async)]
pub fn list_panel_config(payload: Payload) -> Result<Value, String> {
    log_call("list_panel_config", &payload);
    Ok(modes::panel::list_panel_config_json())
}

/// 把 hook 回的模型清单收成一种形状。
///
/// 新补丁回 `[{name,label,supportsMaxMode,params,variants}]`；万一遇上只回名字数组的
/// 实现，也照样能用。收在一处是因为面板不该认识两种形状。
///
/// `params` / `variants` 原样透传，Rust 这一层不解释它们：哪个模型有哪几个旋钮、
/// 每个旋钮有哪些取值、哪些组合合法，全是 Cursor 服务端下发的数据，一家一个样。
/// 在这里翻译一遍只会多一处迟早对不上的表。缺席时补空数组——面板照着空表画，
/// 就是「这个模型没有额外旋钮」，与装着旧补丁那台机器上的表现一致。
fn parse_models(value: &Value) -> Vec<Value> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for item in items {
        let name = match item {
            Value::String(s) => s.trim().to_string(),
            _ => item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
        };
        if name.is_empty() || seen.iter().any(|s| s == &name) {
            continue;
        }
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&name)
            .to_string();
        let supports_max_mode = item
            .get("supportsMaxMode")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let array_of = |key: &str| {
            item.get(key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        seen.push(name.clone());
        out.push(json!({
            "name": name,
            "label": label,
            "supportsMaxMode": supports_max_mode,
            "params": array_of("params"),
            "variants": array_of("variants"),
        }));
    }
    out
}

/// 模型下拉的数据源：问一个在线的 Cursor 窗口要它自己的可选模型清单。
///
/// **不在 Linger 这边维护一张模型表。** 那张表只会过期——Cursor 上新模型、账号权限变化
/// 都不会通知我们。清单来自 hook 直读 Cursor 的 `aiSettingsService`，与模型选择器同源。
///
/// 取不到不是错：没窗口在线、补丁太旧都属于「现在问不到」，面板照样得能画出来
/// （只剩「不指定」一项）。所以失败走 `reason` 而不是 `Err`，让界面能说清是哪一种。
#[tauri::command(async)]
pub fn linger_list_models(bridge: State<LingerBridge>, payload: Payload) -> Result<Value, String> {
    log_call("linger_list_models", &payload);
    let preferred = payload_str(&payload, "clientId").unwrap_or_default();
    Ok(list_models_via(&bridge, &preferred))
}

/// `linger_list_models` 的本体，手机端 `/api/models` 共用：同一个问法、同一个形状
/// （`{models, clientId, reason}`），失败走 `reason` 不走 Err。
pub(crate) fn list_models_via(bridge: &LingerBridge, preferred: &str) -> Value {
    let connected = bridge.connected_clients();
    let Some(client_id) = orchestrator::resolve_client(&connected, preferred) else {
        return json!({
            "models": [],
            "clientId": "",
            "reason": "没有在线的 Cursor 窗口，暂时问不到可选模型",
        });
    };
    list_models_for_client(bridge, &client_id)
}

pub(crate) fn list_models_for_client(bridge: &LingerBridge, client_id: &str) -> Value {
    // 面板等着这一趟画下拉，超时给短的：问不到就先只给「不指定」，别把设置页卡住。
    match bridge.send_command(
        client_id,
        "composer.listModels",
        json!({}),
        Some(std::time::Duration::from_secs(5)),
    ) {
        Ok(value) => json!({
            "models": parse_models(&value),
            "clientId": client_id,
            "reason": "",
        }),
        Err(e) => json!({
            "models": [],
            "clientId": client_id,
            "reason": e,
        }),
    }
}

/// 模板预览：把「这一批会发出什么」按真实渲染算给前端看。
///
/// 载荷与 `auto_chat_start` 同构（多一个可选的 `limit`），所以预览走的是**同一条**
/// 解析与渲染路径——不会出现预览一套、实发另一套。
#[tauri::command(async)]
pub fn auto_chat_preview_batch(payload: Payload) -> Result<Value, String> {
    log_call("auto_chat_preview_batch", &payload);
    let limit = payload
        .as_ref()
        .and_then(|v| v.get("limit"))
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(1, 50) as u32;
    let args = start_args_from_payload(&payload, modes::MODE_NORMAL);
    Ok(autochat::preview_batch(&args, limit))
}

/// 这一批要不要给退款链上倒计时。
///
/// 两个条件都得成立：
/// 1. **选中的是「对话退款」模式**。它在下拉里是一个具名玩法，选别的模式时
///    哪怕退款配置还开着也不该发——否则用户切走之后还会被扣次数，
///    而界面上那一块已经收起来了，根本看不出为什么。
/// 2. 这一批里至少有一个 `submit=true` 的任务。「只创建，不发送」那一步没真正开跑，
///    不该白扣一次卡密。
///
/// 配置自身的开关（`refund.json` 的 `enabled`）在 `RefundRuntime` 里判，
/// 这里只判「这一批是不是那个模式」。
pub(crate) fn refund_should_arm(mode_id: Option<&str>, submit: bool) -> bool {
    submit && mode_id == Some(modes::MODE_REFUND)
}

/// 起一批。
///
/// **不在这里给退款上倒计时。** 触发点在批次全部停靠之后：`state.rs` 的
/// `maybe_complete_batch` 把批次转 `done` 时触发 `CompletionHook`，线上那个钩子
/// 是 `main.rs` 挂的批后链（延时 → 退款 → 查用量 → 按需甄别）。
///
/// 这推翻了退款链 `docs/plans/2026-08-04-refund-chain.md` §4.1 的第一条。
/// 原决策为了对齐扩展，把零点取在「点创建并发送」那一刻；在「只做退款」这个目标下
/// 那是对的。但退款现在只是一条更长的链里的一步，而这条链的意义是**撤干净之后再验证**：
/// 派发后 4 秒发退款，撤的是那一刻之前的扣费，而这一批的绝大部分消耗发生在那之后，
/// 于是甄别拿到的基线里混着一大块正常消耗。完整推理见
/// `docs/plans/2026-08-04-usage-screening.md` §二。
fn start_batch_and_dispatch(
    state: &AutoChatState,
    bridge: &LingerBridge,
    app: &AppHandle,
    payload: &Option<Value>,
    default_mode_id: &str,
) -> Value {
    let args = start_args_from_payload(payload, default_mode_id);
    let progress = state.start_batch(args);
    orchestrator::spawn_batch(state, bridge, app, state.retry_cfg());
    progress
}

#[tauri::command(async)]
pub fn auto_chat_start(
    state: State<AutoChatState>,
    bridge: State<LingerBridge>,
    app: AppHandle,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_start", &payload);
    Ok(start_batch_and_dispatch(
        &state,
        &bridge,
        &app,
        &payload,
        modes::MODE_NORMAL,
    ))
}

#[tauri::command(async)]
pub fn auto_chat_start_retry(
    state: State<AutoChatState>,
    bridge: State<LingerBridge>,
    app: AppHandle,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_start_retry", &payload);
    Ok(start_batch_and_dispatch(
        &state,
        &bridge,
        &app,
        &payload,
        modes::MODE_RETRY,
    ))
}

#[tauri::command(async)]
pub fn auto_chat_pause(state: State<AutoChatState>, payload: Payload) -> Result<Value, String> {
    log_call("auto_chat_pause", &payload);
    let progress = state.set_batch_status("paused");
    state.bump_generation(); // cancel in-flight driver threads
    Ok(progress)
}

#[tauri::command(async)]
pub fn auto_chat_resume(
    state: State<AutoChatState>,
    bridge: State<LingerBridge>,
    app: AppHandle,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_resume", &payload);
    state.set_batch_status("running");
    state.bump_generation();
    orchestrator::spawn_batch(&state, &bridge, &app, state.retry_cfg());
    Ok(state.progress())
}

#[tauri::command(async)]
pub fn auto_chat_stop(state: State<AutoChatState>, payload: Payload) -> Result<Value, String> {
    log_call("auto_chat_stop", &payload);
    let progress = state.set_batch_status("stopped");
    state.bump_generation(); // cancel in-flight driver threads
    Ok(progress)
}

#[tauri::command(async)]
pub fn auto_chat_pause_task(
    state: State<AutoChatState>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_pause_task", &payload);
    let task_id = payload_str(&payload, "taskId")
        .ok_or_else(|| "auto_chat_pause_task missing taskId".to_string())?;
    Ok(state.set_task_status(&task_id, "paused"))
}

#[tauri::command(async)]
pub fn auto_chat_resume_task(
    state: State<AutoChatState>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_resume_task", &payload);
    let task_id = payload_str(&payload, "taskId")
        .ok_or_else(|| "auto_chat_resume_task missing taskId".to_string())?;
    Ok(state.set_task_status(&task_id, "pending"))
}

#[tauri::command(async)]
pub fn auto_chat_retry_task(
    state: State<AutoChatState>,
    bridge: State<LingerBridge>,
    app: AppHandle,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_retry_task", &payload);
    let task_id = payload_str(&payload, "taskId")
        .ok_or_else(|| "auto_chat_retry_task missing taskId".to_string())?;
    let progress = state.retry_task(&task_id);
    orchestrator::respawn_task(&state, &bridge, &app, state.retry_cfg(), &task_id);
    Ok(progress)
}

/// 侧栏组头「+」：在该项目的在线 Cursor 窗口里建一条空草稿，不走 `start_batch`。
/// `preferred_client` 是手机上选中的窗口。它的首个工作区仍是这个项目才采用，否则按在线顺序挑。
pub(crate) fn resolve_group_session_target(
    bridge: &LingerBridge,
    workspace: &str,
    preferred_client: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let workspace = workspace.trim();
    if workspace.is_empty() {
        return Err("这个分组没有项目，无法新建".into());
    }
    let client_id = bridge
        .resolve_client_for_workspace_prefer(workspace, preferred_client)
        .ok_or_else(|| "这个项目没有在线的 Cursor 窗口（窗口没开或补丁未连上）".to_string())?;
    let selected_raw = bridge
        .client_summaries()
        .into_iter()
        .find(|c| c["clientId"].as_str() == Some(client_id.as_str()))
        .and_then(|c| c["workspacePaths"][0].as_str().map(str::to_string));
    Ok((client_id, selected_raw))
}

pub(crate) fn create_group_session(
    store: &Store,
    bridge: &LingerBridge,
    workspace: &str,
    preferred_client: Option<&str>,
) -> Result<Value, String> {
    let (client_id, selected_raw) =
        resolve_group_session_target(bridge, workspace, preferred_client)?;
    use crate::client_accounts::cursor;
    let (client_id, account) = cursor::route_create(store, bridge, client_id, selected_raw.as_deref())?;
    let (created, selected, wrote) =
        crate::mobile::compose_after_ensuring_rule(selected_raw.as_deref(), || {
            bridge.send_command(
                &client_id,
                "composer.create",
                cursor::payload(json!({
                    "text": "",
                    "title": "新会话",
                    "options": {
                        "background": true,
                        "submit": false,
                        "mode": "agent",
                    }
                }), account.as_ref()),
                Some(std::time::Duration::from_secs(20)),
            )
        })?;
    let composer_id = created
        .get("composerId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if composer_id.is_empty() {
        return Err("Cursor 建了对话但没回 composerId，去窗口里看一眼".into());
    }
    let stamp = crate::mobile::compose_stamp_workspace(&composer_id, selected.as_deref());
    cursor::seed(store, account.as_ref(), &composer_id,
        || crate::mobile::seed_draft_session(store, &composer_id, stamp.as_deref()))?;
    crate::bridge::request_state_push();
    eprintln!(
        "[sidebar] create group session={composer_id} via {client_id} workspace={} ruleWrote={wrote}",
        stamp.as_deref().unwrap_or("none")
    );
    Ok(json!({
        "sessionId": composer_id,
        "composerId": composer_id,
        "clientId": client_id,
    }))
}

#[tauri::command(async)]
pub fn linger_create_group_session(
    store: State<Store>,
    bridge: State<LingerBridge>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("linger_create_group_session", &payload);
    let workspace = payload_str(&payload, "workspace").unwrap_or_default();
    create_group_session(&store, &bridge, &workspace, None)
}

pub(crate) fn cursor_compose_models_for_workspace(
    store: &Store,
    bridge: &LingerBridge,
    workspace: &str,
) -> Value {
    if workspace.trim().is_empty() {
        return json!({
            "models": [],
            "clientId": "",
            "reason": "先选一个项目分组。",
            "last": Value::Null,
        });
    }
    let Some(client_id) = bridge.resolve_client_for_workspace(workspace) else {
        return json!({
            "models": [],
            "clientId": "",
            "reason": "这个项目没有在线的 Cursor 窗口，暂时问不到可选模型",
            "last": Value::Null,
        });
    };
    let client_id = match crate::client_accounts::cursor::route_create(store, bridge, client_id, Some(workspace)) {
        Ok((id, _)) => id,
        Err(error) => return json!({"models":[],"clientId":"","reason":error,"last":null}),
    };
    let mut out = list_models_for_client(bridge, &client_id);
    let has_models = out
        .get("models")
        .and_then(Value::as_array)
        .is_some_and(|models| !models.is_empty());
    let last = (has_models)
        .then(|| bridge.latest_composer_of(&client_id))
        .flatten()
        .filter(|composer_id| crate::cursor_identity::looks_like_composer_id(composer_id))
        .and_then(|composer_id| {
            bridge
                .send_command(
                    &client_id,
                    "composer.getStatus",
                    json!({ "composerId": composer_id }),
                    Some(std::time::Duration::from_secs(3)),
                )
                .ok()
                .and_then(|status| crate::mobile::model_config_of(&status))
        });
    out["last"] = last.unwrap_or(Value::Null);
    out
}

/// 桌面 Cursor「新建会话」弹框的模型清单。按项目找到在线窗口再问，问不到走 `reason`。
#[tauri::command(async)]
pub fn linger_cursor_compose_models(
    bridge: State<LingerBridge>,
    store: State<Store>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("linger_cursor_compose_models", &payload);
    let workspace = payload_str(&payload, "workspace").unwrap_or_default();
    Ok(cursor_compose_models_for_workspace(&store, &bridge, &workspace))
}

/// 弹框可以手选目录。主目录和系统目录不写规则，也不拿来建会话。
pub(crate) fn reject_unsafe_cursor_workspace(workspace: &str) -> Result<(), String> {
    let Some(path) = crate::mobile::compose_selected_workspace_path(Some(workspace)) else {
        return Ok(());
    };
    if crate::commands::is_safe_auto_rule_target(&path) {
        return Ok(());
    }
    Err("这个目录不能用来新建会话".into())
}

/// `composer.create` 的载荷。空草稿不提交；只有文字时建完即提交；有图时先空开，再 `composer.submit`。
pub(crate) fn cursor_compose_create_payload(
    user_text: &str,
    mode: Option<&str>,
    model: &str,
    max_mode: bool,
    model_params: &[ModelParam],
    has_images: bool,
) -> Value {
    let user_text = user_text.trim();
    let opening = !user_text.is_empty() || has_images;
    // 不指定模型时不带旋钮。Max 和参数都属于某一个模型。
    let model = model.trim();
    let max_mode = if model.is_empty() { false } else { max_mode };
    let model_params: &[ModelParam] = if model.is_empty() { &[] } else { model_params };
    let mut options = json!({
        "background": true,
        "mode": crate::autochat::normalize_composer_mode(mode),
        "maxMode": max_mode,
        "modelParams": model_params
            .iter()
            .map(|param| json!({ "id": param.id, "value": param.value }))
            .collect::<Vec<Value>>(),
    });
    if !model.is_empty() {
        options["model"] = json!(model);
    }
    if !opening || has_images {
        options["submit"] = json!(false);
    }
    let create_text = if opening && !has_images {
        crate::mobile::compose_cursor_text(user_text)
    } else {
        String::new()
    };
    let title = if user_text.is_empty() {
        "新会话".to_string()
    } else {
        crate::mobile::compose_title(user_text)
    };
    json!({
        "text": create_text,
        "title": title,
        "options": options,
    })
}

/// 在线 Cursor 窗口内创建空白会话草稿（支持可选 mode/model/maxMode/modelParams），自动补齐项目规则。
pub(crate) fn create_cursor_draft_session(
    store: &Store,
    bridge: &LingerBridge,
    workspace: &str,
    mode: Option<&str>,
    model: &str,
    max_mode: bool,
    model_params_val: Option<&Value>,
    preferred_client: Option<&str>,
) -> Result<Value, String> {
    reject_unsafe_cursor_workspace(workspace)?;
    let (client_id, selected_raw) =
        resolve_group_session_target(bridge, workspace, preferred_client)?;
    use crate::client_accounts::cursor;
    let (client_id, account) =
        cursor::route_create(store, bridge, client_id, selected_raw.as_deref())?;
    let wrapped = model_params_val.map(|v| json!({ "modelParams": v }));
    let model_params = model_params_from_payload(&wrapped);
    let create_body =
        cursor_compose_create_payload("", mode, model, max_mode, &model_params, false);
    let (created, selected, wrote) =
        crate::mobile::compose_after_ensuring_rule(selected_raw.as_deref(), || {
            bridge.send_command(
                &client_id,
                "composer.create",
                cursor::payload(create_body, account.as_ref()),
                Some(std::time::Duration::from_secs(20)),
            )
        })?;
    let composer_id = created
        .get("composerId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if composer_id.is_empty() {
        return Err("Cursor 建了对话但没回 composerId，去窗口里看一眼".into());
    }
    let stamp = crate::mobile::compose_stamp_workspace(&composer_id, selected.as_deref());
    cursor::seed(store, account.as_ref(), &composer_id, || {
        crate::mobile::seed_draft_session(store, &composer_id, stamp.as_deref())
    })?;
    crate::bridge::request_state_push();
    eprintln!(
        "[handoff] create cursor draft session={composer_id} via {client_id} workspace={} ruleWrote={wrote}",
        stamp.as_deref().unwrap_or("none")
    );
    Ok(json!({
        "sessionId": composer_id,
        "composerId": composer_id,
        "clientId": client_id,
        "workspace": stamp,
    }))
}

/// 桌面 Cursor 新建：项目、模式、模型、旋钮，以及可选的第一句和图片。
/// 和 Grok 弹框同一套交互；窗口、模式和 `composer.create` 是 Cursor 自己的。
#[tauri::command(async)]
pub fn linger_create_cursor_session(
    store: State<Store>,
    bridge: State<LingerBridge>,
    wait: State<crate::wait::WaitState>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("linger_create_cursor_session", &payload);
    let workspace = payload_str(&payload, "workspace").unwrap_or_default();
    reject_unsafe_cursor_workspace(&workspace)?;
    // 模型清单问的是哪扇窗口，就在那扇里建。窗口已经不在这个项目上时，再按在线顺序挑。
    let preferred = payload_str(&payload, "clientId");
    let (client_id, selected_raw) =
        resolve_group_session_target(&bridge, &workspace, preferred.as_deref())?;
    use crate::client_accounts::cursor;
    let (client_id, account) = cursor::route_create(&store, &bridge, client_id, selected_raw.as_deref())?;
    let body = payload.as_ref().cloned().unwrap_or_else(|| json!({}));
    let images = crate::mobile::phone_reply_images(&body)?;
    let user_text = payload_str(&payload, "text").unwrap_or_default();
    let mode = payload_str(&payload, "mode");
    let model = payload_str(&payload, "model").unwrap_or_default();
    let max_mode = payload
        .as_ref()
        .and_then(|value| value.get("maxMode"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let model_params = model_params_from_payload(&payload);
    let opening = !user_text.trim().is_empty() || !images.is_empty();
    let create_body = cursor_compose_create_payload(
        &user_text,
        mode.as_deref(),
        &model,
        max_mode,
        &model_params,
        !images.is_empty(),
    );
    let (created, selected, wrote) =
        crate::mobile::compose_after_ensuring_rule(selected_raw.as_deref(), || {
            bridge.send_command(
                &client_id,
                "composer.create",
                cursor::payload(create_body, account.as_ref()),
                Some(std::time::Duration::from_secs(20)),
            )
        })?;
    let composer_id = created
        .get("composerId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if composer_id.is_empty() {
        return Err("Cursor 建了对话但没回 composerId，去窗口里看一眼".into());
    }
    let mut send_error = None;
    if !images.is_empty() {
        let mut submit_options = json!({ "background": true });
        submit_options["images"] = json!(images);
        if let Err(error) = bridge.send_command(
            &client_id,
            "composer.submit",
            cursor::payload(json!({
                "composerId": composer_id,
                "text": crate::mobile::compose_cursor_text(&user_text),
                "options": submit_options,
            }), account.as_ref()),
            Some(std::time::Duration::from_secs(20)),
        ) {
            send_error = Some(format!("对话已建好，但图片没发出去：{error}"));
        }
    }
    let stamp = crate::mobile::compose_stamp_workspace(&composer_id, selected.as_deref());
    // 图片提交失败时对话是空的。不要把没发出去的第一句写成已发送气泡。
    cursor::seed(&store, account.as_ref(), &composer_id, || {
        if opening && send_error.is_none() {
            crate::mobile::seed_composed_session(&store, &wait, &composer_id, &user_text, &images, stamp.as_deref())
        } else {
            crate::mobile::seed_draft_session(&store, &composer_id, stamp.as_deref())
        }
    })?;
    crate::bridge::request_state_push();
    eprintln!(
        "[sidebar] create cursor session={composer_id} via {client_id} workspace={} images={} ruleWrote={wrote}",
        stamp.as_deref().unwrap_or("none"),
        images.len()
    );
    Ok(json!({
        "sessionId": composer_id,
        "composerId": composer_id,
        "clientId": client_id,
        "sent": if send_error.is_some() {
            "queued"
        } else if opening {
            "sent"
        } else {
            "created"
        },
        "sendError": send_error,
    }))
}

#[tauri::command(async)]
pub fn auto_chat_start_sidebar_retry(
    state: State<AutoChatState>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_start_sidebar_retry", &payload);
    let session_id = payload_str(&payload, "sessionId")
        .ok_or_else(|| "auto_chat_start_sidebar_retry missing sessionId".to_string())?;
    let target_client_id = payload_str(&payload, "targetClientId").unwrap_or_default();
    let retry_text = payload_str(&payload, "retryText").unwrap_or_default();
    Ok(state.start_sidebar_retry(&session_id, &target_client_id, &retry_text))
}

#[tauri::command(async)]
pub fn auto_chat_stop_sidebar_retry(
    state: State<AutoChatState>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_stop_sidebar_retry", &payload);
    let session_id = payload_str(&payload, "sessionId")
        .ok_or_else(|| "auto_chat_stop_sidebar_retry missing sessionId".to_string())?;
    Ok(state.stop_sidebar_retry(&session_id))
}

#[tauri::command(async)]
pub fn auto_chat_delete_task(
    state: State<AutoChatState>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_delete_task", &payload);
    let task_id = payload_str(&payload, "taskId")
        .ok_or_else(|| "auto_chat_delete_task missing taskId".to_string())?;
    Ok(state.delete_task(&task_id))
}

#[tauri::command(async)]
pub fn auto_chat_get_progress(
    state: State<AutoChatState>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_get_progress", &payload);
    Ok(state.progress())
}

/// 面板网络栏那行「调试：…」。
///
/// 窗口清单来自注册表，档位来自 Cursor 的用户设置——后者不是窗口属性，所以在这里合流：
/// 每个在线窗口都挂同一份 `networkType` / `disableHttp2` / `disableHttp1Sse`。
/// 读不到设置就整栏走 `error`，面板会显示「调试：读取失败 …」，比编一个档位诚实。
#[tauri::command(async)]
pub fn auto_chat_network_debug(
    state: State<AutoChatState>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_network_debug", &payload);
    let mut debug = state.network_debug();
    let mode = cursor_net::read_mode();
    if let Some(entries) = debug.as_array_mut() {
        for entry in entries {
            match &mode {
                Ok(mode) => {
                    entry["networkType"] = Value::from(mode.network_type.clone());
                    entry["disableHttp2"] = Value::from(mode.disable_http2);
                    entry["disableHttp1Sse"] = Value::from(mode.disable_http1_sse);
                    // 只认默认配置档，profile 恒为空；面板见空显示「默认」。
                    entry["profileId"] = Value::Null;
                }
                Err(e) => entry["error"] = Value::from(e.clone()),
            }
        }
    }
    Ok(debug)
}

/// 切 HTTP 档位：写 Cursor 的用户设置，与设置页 Network 那个下拉写的是同一处。
///
/// `clientId` 只用来确认面板确实选中了窗口——档位是用户级设置，改一次全 Cursor 生效，
/// 没有「只切这一个窗口」这回事，所以不拿它做路由。
#[tauri::command(async)]
pub fn auto_chat_switch_network_type(
    state: State<AutoChatState>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("auto_chat_switch_network_type", &payload);
    payload_str(&payload, "clientId")
        .ok_or_else(|| "auto_chat_switch_network_type missing clientId".to_string())?;
    let network_type = payload_str(&payload, "networkType").unwrap_or_default();
    let mode = cursor_net::write_mode(&network_type)?;
    Ok(state.set_network_type(&mode.network_type))
}

// open_external 在 `fsops` 真实现（走 opener 插件）。
// linger_get_platform / linger_get_encoding_status / linger_open_windows_region_settings /
// linger_show_in_folder / linger_open_installer / linger_force_exit / get_stable_machine_uid
// 在 `platform` 真实现。

/// 全量扫描过反混淆后的所有 chunk：前端**没有任何调用点**。
/// 与之相对，同族的 `linger_open_installer` 等确实在更新流程里被调用，已真实现。
#[tauri::command(async)]
pub fn save_image_from_url(payload: Payload) -> Result<Value, String> {
    log_call("save_image_from_url", &payload);
    Ok(Value::Null)
}

// linger_download_update 在 `platform` 真实现（HTTPS 下载 + 进度事件）。

/// 同 `save_image_from_url`：反混淆后全量扫描确认前端没有调用点。
#[tauri::command(async)]
pub fn linger_restart_app(payload: Payload) -> Result<Value, String> {
    log_call("linger_restart_app", &payload);
    Ok(Value::Null)
}

async fn activation_work<F>(
    gate: std::sync::Arc<crate::license::LicenseGate>,
    work: F,
) -> Result<Value, String>
where
    F: FnOnce(&crate::license::LicenseGate) -> Value + Send + 'static,
{
    // The license transport uses reqwest::blocking; it cannot create/drop its
    // internal runtime on a Tauri async executor thread.
    tauri::async_runtime::spawn_blocking(move || work(&gate))
        .await
        .map_err(|error| format!("授权校验任务中断，请重试: {error}"))
}

/// 访问门（`index` chunk）按对象消费 `activated`、`recoverable` 和 `message`。
/// 激活相关命令必须返回同一形状，不能返回 null。
#[tauri::command]
pub async fn get_activation_status(
    payload: Payload,
    gate: State<'_, std::sync::Arc<crate::license::LicenseGate>>,
) -> Result<Value, String> {
    log_call("get_activation_status", &payload);
    activation_work(gate.inner().clone(), |gate| gate.status()).await
}

#[tauri::command]
pub async fn retry_activation_policy(
    app: tauri::AppHandle,
    gate: State<'_, std::sync::Arc<crate::license::LicenseGate>>,
) -> Result<Value, String> {
    use tauri::Emitter;
    let status = activation_work(gate.inner().clone(), |gate| gate.retry_policy()).await?;
    let _ = app.emit_to(crate::MAIN_WINDOW_LABEL, crate::license::ACCESS_CHANGED, ());
    Ok(status)
}

/// 闪屏用的主题 id。**回字符串，不是对象**。
///
/// 消费方只有一处（`index-CC4Cx5mt.js` 的启动流程），写法是
/// `applyLaunchTheme(await get_launch_color_theme())`，而 `applyLaunchTheme(x)` 内部是
/// `cached = normalize(x ?? cached)`。也就是说整个返回值被当成主题 id 直接喂给归一化。
///
/// 原先这里是个桩，回的是 `{ mode, theme, accent }` 三元组。对象喂给 normalize 一个 id 都
/// 匹配不上，于是归一到 `daylight`——把 localStorage 里缓存的正确主题覆盖成浅色，等
/// `AppShell` 的 settings 到位才纠正回来。深色主题下连拍能量到启动途中约 240ms 的浅色闪，
/// 见 `docs/plans/2026-08-12-titlebar-theme-and-preview.md`。
///
/// 不归一化就直接回原值：前端自己会 normalize，而 `AppShell` 那条路径拿的也是未归一的
/// `settings.colorTheme`，两边喂给同一个函数才不会出现第二种归一时机。
#[tauri::command(async)]
pub fn get_launch_color_theme(
    payload: Payload,
    store: State<crate::store::Store>,
) -> Result<Value, String> {
    log_call("get_launch_color_theme", &payload);
    Ok(Value::String(
        store.read(|data| data.settings.color_theme.clone()),
    ))
}

#[tauri::command]
pub async fn get_access_identity_preview(
    payload: Payload,
    gate: State<'_, std::sync::Arc<crate::license::LicenseGate>>,
) -> Result<Value, String> {
    log_call("get_access_identity_preview", &payload);
    activation_work(gate.inner().clone(), |gate| gate.identity()).await
}

/// 访问门里是 `if ((await activation_redeem_invite_code(code)).activated)`，
/// 必须给对象。参数名是前端的 `inviteCode`。
#[tauri::command]
pub async fn activation_redeem_invite_code(
    payload: Payload,
    gate: State<'_, std::sync::Arc<crate::license::LicenseGate>>,
) -> Result<Value, String> {
    log_call("activation_redeem_invite_code", &None::<Value>);
    let code = crate::license::invite_code_from(&payload);
    activation_work(gate.inner().clone(), move |gate| gate.redeem(&code)).await
}

/// 访问门里是 `if ((await recover_activation()).activated)`。
#[tauri::command]
pub async fn recover_activation(
    payload: Payload,
    gate: State<'_, std::sync::Arc<crate::license::LicenseGate>>,
) -> Result<Value, String> {
    log_call("recover_activation", &payload);
    activation_work(gate.inner().clone(), |gate| gate.recover()).await
}

#[tauri::command]
pub async fn open_authorized_main_window(
    app: tauri::AppHandle,
    payload: Payload,
) -> Result<Value, String> {
    use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder};
    log_call("open_authorized_main_window", &payload);

    const AUTHORIZED_LABEL: &str = crate::MAIN_WINDOW_LABEL;

    let gate = app.state::<std::sync::Arc<crate::license::LicenseGate>>();
    if let Some(blocked) = gate.access_block() {
        return Err(blocked.message().to_string());
    }
    if let Some(existing) = app.get_webview_window(AUTHORIZED_LABEL) {
        let _ = existing.show();
        let _ = existing.set_focus();
        let _ = app.emit_to(AUTHORIZED_LABEL, crate::license::ACCESS_CHANGED, ());
        return Ok(serde_json::json!({ "opened": true, "existed": true }));
    }

    eprintln!("[win] building {AUTHORIZED_LABEL} window...");
    let builder = WebviewWindowBuilder::new(&app, AUTHORIZED_LABEL, WebviewUrl::App("index.html".into()))
        .title("linger")
        .initialization_script(crate::viewport::INIT_SCRIPT)
        .inner_size(1280.0, 820.0)
        // 与 `main.rs` 那条建窗路径同一套顺序：先藏着建 → 染标题栏 → 再露面。
        // 建完就可见的话，深色主题下会先白闪一条。
        .visible(false);
    match crate::window_chrome::configure(builder).build() {
        Ok(window) => {
            eprintln!("[win] {AUTHORIZED_LABEL} build OK");
            let theme = app
                .state::<crate::store::Store>()
                .read(|data| data.settings.color_theme.clone());
            titlebar::apply(&window, &theme);
            let _ = window.show();
        }
        Err(e) => {
            eprintln!("[win] {AUTHORIZED_LABEL} build ERR: {e}");
            return Err(e.to_string());
        }
    }

    let labels: Vec<String> = app.webview_windows().keys().cloned().collect();
    eprintln!("[win] windows now: {labels:?}");

    Ok(serde_json::json!({ "opened": true, "existed": false }))
}

#[tauri::command]
pub async fn revoke_local_activation_and_show_access(
    app: tauri::AppHandle,
    payload: Payload,
    gate: State<'_, std::sync::Arc<crate::license::LicenseGate>>,
) -> Result<Value, String> {
    use tauri::Emitter;
    log_call("revoke_local_activation_and_show_access", &payload);
    activation_work(gate.inner().clone(), |gate| {
        gate.revoke_local();
        Value::Null
    }).await?;
    let _ = app.emit_to(crate::MAIN_WINDOW_LABEL, crate::license::ACCESS_CHANGED, ());
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn get_close_eligibility(payload: Payload) -> Result<Value, String> {
    log_call("get_close_eligibility", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn create_invite_code(payload: Payload) -> Result<Value, String> {
    log_call("create_invite_code", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn get_access_auth_secret(payload: Payload) -> Result<Value, String> {
    log_call("get_access_auth_secret", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn set_access_auth_secret(payload: Payload) -> Result<Value, String> {
    log_call("set_access_auth_secret", &payload);
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn set_access_identity(payload: Payload) -> Result<Value, String> {
    log_call("set_access_identity", &payload);
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn activation_work_supports_blocking_http_from_async_commands() {
        let gate = std::sync::Arc::new(crate::license::LicenseGate::open(
            std::env::temp_dir().join("linger-activation-runtime-regression"),
        ));
        let result = tauri::async_runtime::block_on(async move {
            super::activation_work(gate, |_| {
                // Constructing/dropping this client in an async context caused
                // the activation command to panic without replying to the UI.
                let client = reqwest::blocking::Client::builder().build().unwrap();
                drop(client);
                serde_json::json!({ "activated": false, "message": "offline" })
            })
            .await
        });
        assert_eq!(result.unwrap()["message"], "offline");
    }

    #[test]
    fn activation_work_returns_an_error_when_the_worker_panics() {
        let gate = std::sync::Arc::new(crate::license::LicenseGate::open(
            std::env::temp_dir().join("linger-activation-panic-regression"),
        ));
        let result = tauri::async_runtime::block_on(async move {
            super::activation_work(gate, |_| panic!("simulated license worker failure")).await
        });
        assert!(result.unwrap_err().contains("授权校验任务中断，请重试"));
    }

    #[test]
    fn reject_unsafe_cursor_workspace_blocks_home_and_allows_a_temp_dir() {
        if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
            assert_eq!(
                reject_unsafe_cursor_workspace(&home).unwrap_err(),
                "这个目录不能用来新建会话"
            );
        }
        let dir = std::env::temp_dir().join(format!(
            "linger-cursor-compose-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(reject_unsafe_cursor_workspace(&dir.to_string_lossy()).is_ok());
        let _ = std::fs::remove_dir_all(dir);
        assert!(reject_unsafe_cursor_workspace("").is_ok());
    }

    #[test]
    fn cursor_compose_create_payload_keeps_an_empty_draft_unsent() {
        let body = cursor_compose_create_payload("", Some("plan"), "gpt", false, &[], false);
        assert_eq!(body["text"], "");
        assert_eq!(body["title"], "新会话");
        assert_eq!(body["options"]["submit"], false);
        assert_eq!(body["options"]["mode"], "plan");
        assert_eq!(body["options"]["model"], "gpt");
        assert_eq!(body["options"]["modelParams"], json!([]));
    }

    #[test]
    fn cursor_compose_create_payload_submits_text_and_holds_images() {
        let params = [ModelParam {
            id: "thinking".into(),
            value: "high".into(),
        }];
        let text = cursor_compose_create_payload("修一下", Some("nope"), "", true, &params, false);
        assert!(text["text"].as_str().unwrap().starts_with("修一下\n\n"));
        assert!(text["options"].get("submit").is_none());
        assert_eq!(text["options"]["mode"], "agent");
        assert!(text["options"].get("model").is_none());
        assert_eq!(text["options"]["maxMode"], false);
        assert_eq!(text["options"]["modelParams"], json!([]));

        let named = cursor_compose_create_payload("修一下", Some("agent"), "gpt", true, &params, false);
        assert_eq!(named["options"]["model"], "gpt");
        assert_eq!(named["options"]["maxMode"], true);
        assert_eq!(
            named["options"]["modelParams"],
            json!([{ "id": "thinking", "value": "high" }])
        );
        let images = cursor_compose_create_payload("看图", Some("chat"), "gpt", false, &params, true);
        assert_eq!(images["text"], "");
        assert_eq!(images["options"]["submit"], false);
        assert_eq!(images["options"]["mode"], "chat");
        assert_eq!(images["title"], "看图");
        assert_eq!(
            images["options"]["modelParams"],
            json!([{ "id": "thinking", "value": "high" }])
        );
    }

    #[test]
    fn group_session_target_rejects_empty_and_offline_workspaces() {
        let bridge = LingerBridge::default();
        assert_eq!(
            resolve_group_session_target(&bridge, "", None).unwrap_err(),
            "这个分组没有项目，无法新建"
        );
        assert_eq!(
            resolve_group_session_target(&bridge, "   ", None).unwrap_err(),
            "这个分组没有项目，无法新建"
        );
        assert_eq!(
            resolve_group_session_target(&bridge, "C:/w/hellome", None).unwrap_err(),
            "这个项目没有在线的 Cursor 窗口（窗口没开或补丁未连上）"
        );
    }

    #[test]
    fn only_the_refund_mode_arms_the_countdown() {
        assert!(refund_should_arm(Some(modes::MODE_REFUND), true));
        // 选别的模式时不发：切走之后还被扣次数，而那一块界面已经收起来了，
        // 用户根本看不出为什么。
        assert!(!refund_should_arm(Some(modes::MODE_NORMAL), true));
        assert!(!refund_should_arm(Some(modes::MODE_RETRY), true));
        assert!(!refund_should_arm(None, true));
        // 「只创建，不发送」那一步没真正开跑，不该白扣一次卡密。
        assert!(!refund_should_arm(Some(modes::MODE_REFUND), false));
    }

    #[test]
    fn the_refund_mode_reaches_start_args_so_the_gate_can_see_it() {
        let payload = Some(json!({ "count": 2, "modeId": modes::MODE_REFUND }));
        let args = start_args_from_payload(&payload, modes::MODE_NORMAL);
        assert_eq!(args.mode_id.as_deref(), Some(modes::MODE_REFUND));
        assert!(refund_should_arm(args.mode_id.as_deref(), args.submit));

        // 认不出的 id 回落到内置模式，于是也不会误触发退款。
        let unknown = Some(json!({ "count": 2, "modeId": "nope" }));
        let args = start_args_from_payload(&unknown, modes::MODE_NORMAL);
        assert!(!refund_should_arm(args.mode_id.as_deref(), args.submit));
    }

    #[test]
    fn mode_config_drives_the_dispatch_pacing() {
        let payload = Some(json!({
            "count": 3,
            "modeId": modes::MODE_NORMAL,
            "modeConfig": { "launchDelayMs": 250, "warmupMs": 5_000, "burst": true },
        }));
        let args = start_args_from_payload(&payload, modes::MODE_NORMAL);
        assert_eq!(args.pacing.launch_delay_ms, 250);
        assert_eq!(args.pacing.warmup_ms, 5_000);
        assert!(args.pacing.burst);
        assert_eq!(args.mode_id.as_deref(), Some(modes::MODE_NORMAL));

        // 超出 schema 范围的值由归一化夹住，不会一路传到 dispatcher。
        let wild = Some(json!({
            "modeId": modes::MODE_NORMAL,
            "modeConfig": { "launchDelayMs": 99_999 },
        }));
        assert_eq!(
            start_args_from_payload(&wild, modes::MODE_NORMAL)
                .pacing
                .launch_delay_ms,
            10_000
        );
    }

    #[test]
    fn mode_config_drives_the_retry_knobs() {
        let payload = Some(json!({
            "modeId": modes::MODE_RETRY,
            "modeConfig": {
                "retryIdleMs": 9_000,
                "composerStalledRetryMs": 120_000,
                "composerReviveMax": 5,
            },
        }));
        // 跑不跑重试由模式表说了算，不看是从哪个命令进来的。
        let args = start_args_from_payload(&payload, modes::MODE_NORMAL);
        assert!(args.with_retry);
        assert_eq!(args.retry_cfg.retry_idle_ms, 9_000);
        assert_eq!(args.retry_cfg.composer_stalled_retry_ms, 120_000);
        assert_eq!(args.retry_cfg.composer_revive_max, 5);
        // schema 没声明的旋钮保持 default，模式配置开不了它们的口子。
        assert_eq!(args.retry_cfg.poll_ms, RetryCfg::default().poll_ms);
        assert_eq!(
            args.retry_cfg.composer_stop_timeout_ms,
            RetryCfg::default().composer_stop_timeout_ms
        );
    }

    #[test]
    fn without_mode_config_the_behaviour_is_todays_byte_for_byte() {
        let payload = Some(json!({ "count": 2, "commandTemplate": "go ${index}" }));

        let normal = start_args_from_payload(&payload, modes::MODE_NORMAL);
        assert_eq!(normal.pacing, BatchPacing::default());
        assert_eq!(normal.retry_cfg, RetryCfg::default());
        assert!(!normal.with_retry);
        assert_eq!(normal.mode_id.as_deref(), Some(modes::MODE_NORMAL));

        let retry = start_args_from_payload(&payload, modes::MODE_RETRY);
        assert!(retry.with_retry);
        assert_eq!(retry.pacing, BatchPacing::default());
        assert_eq!(retry.retry_cfg, RetryCfg::default());

        // 只填了一格的表单，其余照样回落默认。
        let partial = Some(json!({
            "modeId": modes::MODE_NORMAL,
            "modeConfig": { "burst": true },
        }));
        let args = start_args_from_payload(&partial, modes::MODE_NORMAL);
        assert!(args.pacing.burst);
        assert_eq!(
            args.pacing.launch_delay_ms,
            BatchPacing::default().launch_delay_ms
        );

        // 显式 pacing 块是 S2 定的老契约，仍然压过模式配置。
        let both = Some(json!({
            "modeId": modes::MODE_NORMAL,
            "modeConfig": { "launchDelayMs": 250 },
            "pacing": { "launchDelayMs": 1_200 },
        }));
        assert_eq!(
            start_args_from_payload(&both, modes::MODE_NORMAL)
                .pacing
                .launch_delay_ms,
            1_200
        );
    }

    #[test]
    fn model_knobs_default_to_leaving_cursors_own_choice_alone() {
        let bare = Some(json!({ "count": 2, "commandTemplate": "go" }));
        let args = start_args_from_payload(&bare, modes::MODE_NORMAL);
        assert_eq!(args.model, "");
        assert!(!args.max_mode);
        assert_eq!(args.warmup_model, None);

        let picked = Some(json!({
            "count": 2,
            "commandTemplate": "go",
            "model": "claude-opus-5",
            "maxMode": true,
            "warmupModel": "composer-2.5",
        }));
        let args = start_args_from_payload(&picked, modes::MODE_NORMAL);
        assert_eq!(args.model, "claude-opus-5");
        assert!(args.max_mode);
        assert_eq!(args.warmup_model.as_deref(), Some("composer-2.5"));

        // 空串与缺席同义：前端下拉选回「不指定」时发的就是空串。
        let cleared = Some(json!({ "model": "", "warmupModel": "" }));
        let args = start_args_from_payload(&cleared, modes::MODE_NORMAL);
        assert_eq!(args.model, "");
        assert_eq!(args.warmup_model, None);

        // 只开 Max、不选模型是合法组合：补丁会把 Cursor 当前那个模型名带上，只翻这一位。
        let max_only = Some(json!({ "maxMode": true }));
        let args = start_args_from_payload(&max_only, modes::MODE_NORMAL);
        assert_eq!(args.model, "");
        assert!(args.max_mode);
    }

    #[test]
    fn model_list_is_deduped_and_accepts_both_shapes_the_hook_might_return() {
        let rich = json!([
            { "name": "claude-opus-5", "label": "Claude Opus 5", "supportsMaxMode": true },
            { "name": "composer-2.5", "label": "", "supportsMaxMode": false },
            { "name": "claude-opus-5", "label": "重复的一条" },
        ]);
        let models = parse_models(&rich);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["name"], "claude-opus-5");
        assert_eq!(models[0]["label"], "Claude Opus 5");
        assert_eq!(models[0]["supportsMaxMode"], true);
        // 没给 label 就拿 name 顶上，下拉里不能出现空白项。
        assert_eq!(models[1]["label"], "composer-2.5");
        assert_eq!(models[1]["supportsMaxMode"], false);

        // 只回名字数组的实现照样能用。
        let plain = json!(["grok-4.5", "  ", "grok-4.5"]);
        let models = parse_models(&plain);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["label"], "grok-4.5");

        // 不是数组就是没问到，给空清单而不是崩。
        assert!(parse_models(&Value::Null).is_empty());
        assert!(parse_models(&json!({ "error": "boom" })).is_empty());
    }

    #[test]
    fn unknown_mode_falls_back_and_drops_its_config() {
        let payload = Some(json!({
            "modeId": "no-such-mode",
            "modeConfig": { "launchDelayMs": 250 },
        }));
        let args = start_args_from_payload(&payload, modes::MODE_RETRY);
        assert_eq!(args.mode_id.as_deref(), Some(modes::MODE_RETRY));
        assert!(args.with_retry);
        assert_eq!(
            args.pacing.launch_delay_ms,
            BatchPacing::default().launch_delay_ms
        );
    }
}
