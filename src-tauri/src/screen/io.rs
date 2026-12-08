//! [`ProbeIo`] 的生产实现：把纯控制流那一层接到 `WaitState` / `Store` / SSE 桥上。
//!
//! 这一层刻意很薄，唯一有分量的东西是 [`LiveProbeIo::drop_target`] 里那四步的**顺序**。

use std::time::Duration;

use serde_json::json;
use tauri::{AppHandle, Manager};

use crate::autochat::LingerBridge;
use crate::store::Store;
use crate::wait::WaitState;

use super::probe::{ProbeIo, Target};

/// 发 composer 命令的超时。停止/删除都是一次渲染进程往返，给足但不无限等——
/// 甄别是串行的，一个卡死的客户端会把整轮拖住。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);

/// 只揣一个 `AppHandle`，用到哪个 state 现取哪个——`Store` 不是 `Clone`
/// （它直接持有 `Mutex`，不是 `Arc<Mutex>`），克隆一份也不该克隆。
/// 与 `orchestrator::LingerTransport` 同一套做法。
pub struct LiveProbeIo {
    pub app: AppHandle,
}

impl LiveProbeIo {
    fn wait(&self) -> tauri::State<'_, WaitState> {
        self.app.state::<WaitState>()
    }
}

impl ProbeIo for LiveProbeIo {
    fn pending_ids(&self, session_id: &str) -> Vec<String> {
        self.wait().pending_request_ids(session_id)
    }

    fn send_probe(&self, session_id: &str, text: &str) -> Option<String> {
        // 走 resolve 而不是 `composer.submit`：会话此刻正卡在 MCP 的
        // `wait_for_user_input` 上，它等的是队列的 resolve，不是编辑器里的新输入。
        // 直接往 composer 里塞文本，那条 MCP 调用还挂着，等于同时开两个输入源。
        let request_id = self
            .wait()
            .resolve_front(session_id, text.to_string(), Vec::new())?;
        // 探针作为一条 user 消息落进会话历史。事后要回答「这个会话到底被探过没有、
        // 探的是哪句话」时，除了这条消息没有别的证据。
        let _ = self.app.state::<Store>().op_append_message(
            session_id,
            "user".into(),
            text.to_string(),
            true,
        );
        crate::bridge::request_state_push();
        Some(request_id)
    }

    /// 四步，顺序不能换。
    ///
    /// **清队列排在删 composer 之后。** 直觉上会想先 cancel 让 MCP 调用干净返回，
    /// 但那个担心不成立——`BridgeReply::Cancel` 走 `entry.reply_tx` 那条 mpsc，
    /// 直通 MCP 服务端的处理线程，跟 composer 还在不在毫无关系。
    ///
    /// 反过来倒有真竞态：此刻 agent 还活着，而它普遍被规则要求「绝不因 cancel
    /// 停止轮询」，收到 cancel 会立刻再调一次 `wait_for_user_input` 重新入队；
    /// 等走到删 store 会话那一步，队列里就留下一条**指向已删会话的孤儿等待**——
    /// 它继续占着队首把别的会话的 index 顶下去，而那条 MCP 调用永远收不到答复。
    /// 先删 composer 就没有这个窗口：对话没了，agent 不可能再入队。
    fn drop_target(&self, target: &Target) -> Result<(), String> {
        let store = self.app.state::<Store>();
        let ids = [target.session_id.clone()];
        let _reservation = {
            let _boundary = crate::session_list::removal_boundary()?;
            crate::session_list::guard_removal(&store, &ids)?;
            crate::session_list::reserve_removal(&store, &ids)?
        };
        let mut trouble: Vec<String> = Vec::new();
        let payload = json!({ "composerId": target.composer_id });

        let bridge = self.app.state::<LingerBridge>();
        if bridge.connected_clients().contains(&target.client_id) {
            for cmd in ["composer.stop", "composer.delete"] {
                if let Err(err) = bridge.send_command(
                    &target.client_id,
                    cmd,
                    payload.clone(),
                    Some(COMMAND_TIMEOUT),
                ) {
                    trouble.push(format!("{cmd}：{err}"));
                }
            }
        } else {
            // 几分钟前派发时那个窗口可能已经关了。**不改发给别的客户端**——
            // 多窗口时那会删错地方。linger 侧照删，Cursor 侧留给用户。
            trouble.push(format!(
                "客户端 {} 已断开，Cursor 侧未删除",
                target.client_id
            ));
        }

        // linger 侧两步都要做，一个都不能省：只删 store 会留下孤儿等待
        // （`commands::data::delete_session` 上面那段注释写了它的表现）。
        let deleted = {
            let _boundary = crate::session_list::removal_boundary()?;
            crate::session_list::guard_removal(&store, &ids)?;
            store.op_delete_session(&target.session_id)
        };
        if let Err(err) = deleted {
            trouble.push(format!("删会话：{err}"));
        } else if deleted == Ok(true) {
            if let Some(mobile) = self.app.try_state::<crate::mobile::MobileState>() {
                if let Err(error) = mobile.drop_outbox_checked(&ids) { trouble.push(error); }
            }
            self.wait().clear_session(&target.session_id, true);
        }
        crate::bridge::request_state_push();

        if trouble.is_empty() {
            Ok(())
        } else {
            Err(trouble.join("；"))
        }
    }
}
