//! 用量甄别的命令面，外加批后链的安装。
//!
//! 这一层只做三件事：把终态钩子接到 [`ScreenRuntime`]、把快照回给前端、
//! 把耗时的那一段挪到独立线程。业务逻辑一概不在这里——那样 `screen` 模块
//! 才能不依赖 Tauri，单测里直接跑。

use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use super::log_call;
use super::Payload;
use crate::autochat::AutoChatState;
use crate::modes::{BatchSummary, CompletionHook};
use crate::refund::RefundRuntime;
use crate::screen::io::LiveProbeIo;
use crate::screen::usage::CursorUsageReader;
use crate::screen::{ScreenEmitter, ScreenRuntime};

/// 把快照推成 `screen:state` 事件，与 `refund:state` 同一套路子。
pub struct TauriScreenEmitter(pub AppHandle);

impl ScreenEmitter for TauriScreenEmitter {
    fn emit(&self, snapshot: &Value) {
        let _ = self.0.emit("screen:state", snapshot);
    }
}

/// 把批后链挂到批次终态钩子上。
///
/// 钩子本身跑在 **driver 线程**上（`fire_completion` 虽然在锁外调，但仍旧是那条线程），
/// 而这条链要跑几分钟——退款那一步阻塞、甄别串行。所以这里只起线程然后立刻返回，
/// 绝不能同步跑完，否则占住一条 driver 线程不放。
pub fn install_post_batch_chain(app: AppHandle) {
    let state = app.state::<AutoChatState>();
    let handle = app.clone();
    state.set_completion_hook(CompletionHook::new(
        move |mode_id: &str, summary: &BatchSummary| {
            // 内置模式照旧什么都不做，保持 `modes::on_batch_complete` 的行为。
            let submitted = summary.tasks.iter().any(|t| t.submit);
            if !super::refund_should_arm(Some(mode_id), submitted) {
                crate::modes::on_batch_complete(mode_id, summary);
                return;
            }
            let app = handle.clone();
            let summary = summary.clone();
            let spawned = std::thread::Builder::new()
                .name("linger-screen".into())
                .spawn(move || run_post_batch_chain(&app, &summary));
            if let Err(e) = spawned {
                eprintln!("[screen] 起不了批后链线程：{e}");
            }
        },
    ));
}

fn run_post_batch_chain(app: &AppHandle, summary: &BatchSummary) {
    let screen = app.state::<Arc<ScreenRuntime>>();
    let refund = app.state::<Arc<RefundRuntime>>();
    let io = LiveProbeIo { app: app.clone() };
    let usage = CursorUsageReader::new(Arc::new(crate::refund::http::ReqwestTransport));
    screen.run_chain(summary, &refund, &usage, &io);
}

#[tauri::command(async)]
pub fn screen_get_state(runtime: State<Arc<ScreenRuntime>>) -> Result<Value, String> {
    Ok(runtime.snapshot())
}

/// 取消在跑的那一轮。未探的会话转「未甄别」，**不会被默认放行**。
#[tauri::command(async)]
pub fn screen_cancel(
    runtime: State<Arc<ScreenRuntime>>,
    payload: Payload,
) -> Result<Value, String> {
    log_call("screen_cancel", &payload);
    Ok(json!({ "cancelled": runtime.cancel() }))
}
