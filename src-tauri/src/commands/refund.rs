//! 退款链的命令面。
//!
//! 这一层只做三件事：把载荷翻译成 [`RefundRuntime`] 的调用、把快照回给前端、
//! 把耗时的那几个挪到独立线程。业务逻辑一概不在这里——那样 `refund` 模块才能
//! 不依赖 Tauri，单测里直接跑。

use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, State};

use super::log_call;
use super::Payload;
use crate::refund::{RefundEmitter, RefundRuntime};

/// 把快照推成 `refund:state` 事件，与 `auto-chat:progress` 同一套路子。
pub struct TauriEmitter(pub AppHandle);

impl RefundEmitter for TauriEmitter {
    fn emit(&self, snapshot: &Value) {
        let _ = self.0.emit("refund:state", snapshot);
    }
}

fn text_of(payload: &Option<Value>, key: &str) -> String {
    payload
        .as_ref()
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[tauri::command(async)]
pub fn refund_get_state(runtime: State<Arc<RefundRuntime>>) -> Result<Value, String> {
    Ok(runtime.snapshot())
}

/// 只改传了的键。前端那三个控件各自独立提交，一次一个。
#[tauri::command(async)]
pub fn refund_update_config(
    runtime: State<Arc<RefundRuntime>>,
    payload: Payload,
) -> Result<Value, String> {
    // 这个载荷里没有机密，可以照常打日志。
    log_call("refund_update_config", &payload);
    runtime.update_config(payload.as_ref().unwrap_or(&json!({})));
    Ok(runtime.snapshot())
}

/// 写登录凭证。**不走 `log_call`**——那会把整串 `USER_ID::JWT` 打进日志。
/// 下面两个写机密的命令同理。
#[tauri::command(async)]
pub fn refund_set_token(
    runtime: State<Arc<RefundRuntime>>,
    payload: Payload,
) -> Result<Value, String> {
    let token = text_of(&payload, "token");
    eprintln!("[cmd] refund_set_token ({} 字符)", token.chars().count());
    runtime.set_manual_token(&token);
    Ok(runtime.snapshot())
}

#[tauri::command(async)]
pub fn refund_set_card(
    runtime: State<Arc<RefundRuntime>>,
    payload: Payload,
) -> Result<Value, String> {
    let code = text_of(&payload, "code");
    eprintln!("[cmd] refund_set_card ({} 字符)", code.chars().count());
    runtime.set_card(&code);
    Ok(runtime.snapshot())
}

/// 凭证体检。要走一次网络，所以是 async 命令；调用点很少，不额外起线程。
#[tauri::command(async)]
pub fn refund_check_token(
    runtime: State<Arc<RefundRuntime>>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("refund_check_token", &payload);
    let local_only = payload
        .as_ref()
        .and_then(|v| v.get("localOnly"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(runtime.check_token(local_only))
}

// 这里原先有 `refund_refresh_balance`：拿卡密去线路自己的余额接口单独查一次剩余次数。
// 地址改成自由填之后它没了立足点——「余额接口在哪、长什么样」是每一家各写各的，
// 通用不了。剩余次数改成只从提交的响应里捎带（见 `RefundRuntime::finish`）。

/// 「立即请求一次」。提交那一次最长等两分钟，绝不能占着命令线程等——
/// 起独立线程跑，结果经 `refund:state` 事件回前端。
#[tauri::command(async)]
pub fn refund_run_now(
    runtime: State<Arc<RefundRuntime>>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("refund_run_now", &payload);
    let runtime = Arc::clone(&runtime);
    // 点「立即请求一次」等于用户自己把倒计时提前，先把在跑的那个取消掉。
    runtime.cancel("已取消倒计时，改为立即请求。");
    std::thread::Builder::new()
        .name("linger-refund-now".into())
        .spawn(move || runtime.run_now())
        .map_err(|e| format!("起不了请求线程：{e}"))?;
    Ok(json!({ "ok": true }))
}

#[tauri::command(async)]
pub fn refund_cancel(
    runtime: State<Arc<RefundRuntime>>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("refund_cancel", &payload);
    let cancelled = runtime.cancel("已取消本次倒计时。");
    Ok(json!({ "cancelled": cancelled }))
}

#[tauri::command(async)]
pub fn refund_clear_log(runtime: State<Arc<RefundRuntime>>) -> Result<Value, String> {
    runtime.clear_log();
    Ok(runtime.snapshot())
}

/// 首次开启前给用户看的那句话：发的是什么、发给谁。
///
/// 地址优先取载荷里那一份。这句话是在「开启」**之前**给的，用户可能刚在输入框里
/// 改了地址还没提交；拿已存的那份会把话说错，而说错的恰好是「发给谁」这一半。
#[tauri::command(async)]
pub fn refund_disclosure(
    runtime: State<Arc<RefundRuntime>>,
    payload: Payload,
) -> Result<Value, String> {
    let typed = text_of(&payload, "serviceUrl");
    let service_url = if typed.trim().is_empty() {
        runtime.config().service_url
    } else {
        typed
    };
    Ok(json!({
        "serviceUrl": service_url,
        "text": RefundRuntime::disclosure(&service_url),
    }))
}
