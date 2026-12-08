//! 离线续聊：把用户这句话塞进同一条 Cursor 对话（`composer.submit`）。
//!
//! 只负责找窗口 + 发命令。点亮 / 落盘 / 回滚在 `data::resolve_or_resume_and_append`。

use std::time::Duration;

use serde_json::{json, Value};

use super::LingerBridge;
use crate::bridge::resume_running_hint;

const SUBMIT_TIMEOUT: Duration = Duration::from_secs(8);
const STATUS_TIMEOUT: Duration = Duration::from_secs(3);

/// 发给哪个窗口：心跳表里列着这个对话的优先；找不到且只有一个在线窗口就用它。
///
/// 单窗口兜底是故意偏离 [`super::stop_session`]：stop 对错窗口会静默 ok，
/// submit 按 composerId 定位，单窗口误伤面小。多窗口不猜。
pub fn resolve_submit_client(bridge: &LingerBridge, composer_id: &str) -> Result<String, String> {
    if bridge.connected_clients().is_empty() {
        return Err("没有在线的 Cursor 窗口（补丁未生效，或 Cursor 没开）".into());
    }
    if let Some(client) = bridge.client_for_composer(composer_id) {
        return Ok(client);
    }
    let clients = bridge.connected_clients();
    if clients.len() == 1 {
        return Ok(clients.into_iter().next().expect("len == 1"));
    }
    Err("找不到承载这个对话的 Cursor 窗口（请先在 Cursor 里点开该对话）".into())
}

pub fn kick_submit(
    bridge: &LingerBridge,
    composer_id: &str,
    text: &str,
    images: &[Value],
) -> Result<Value, String> {
    kick_submit_bound(bridge, composer_id, text, images, None)
}

pub(crate) fn kick_submit_bound(
    bridge: &LingerBridge,
    composer_id: &str,
    text: &str,
    images: &[Value],
    profile: Option<&crate::client_accounts::managed::Profile>,
) -> Result<Value, String> {
    let client = resolve_submit_client(bridge, composer_id)?;
    let mut options = json!({ "background": true });
    if !images.is_empty() {
        options["images"] = Value::Array(images.to_vec());
    }
    bridge
        .send_command(
            &client,
            "composer.submit",
            crate::client_accounts::cursor::payload(json!({
                "composerId": composer_id,
                "text": text,
                "options": options
            }), profile),
            Some(SUBMIT_TIMEOUT),
        )
        .map_err(|e| format!("唤起失败：{e}"))
}

/// `Ok(Some(bool))` = 问到了；`Ok(None)` / `Err` = 问不到（调用方都当失败，不猜）。
pub fn probe_running(bridge: &LingerBridge, composer_id: &str) -> Result<Option<bool>, String> {
    let client = resolve_submit_client(bridge, composer_id)?;
    let status = bridge
        .send_command(
            &client,
            "composer.getStatus",
            json!({ "composerId": composer_id }),
            Some(STATUS_TIMEOUT),
        )
        .map_err(|e| format!("问不到 Cursor 是否在跑：{e}"))?;
    Ok(resume_running_hint(&status))
}

/// 轮询说停时：有 stash 就先 kick，没有才收掉回复中。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyingProbeFalse {
    Kick,
    End,
}

pub fn on_replying_probe_false(has_stash: bool) -> ReplyingProbeFalse {
    if has_stash {
        ReplyingProbeFalse::Kick
    } else {
        ReplyingProbeFalse::End
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kick_without_an_online_window_errors() {
        let err = kick_submit(
            &LingerBridge::default(),
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "继续",
            &[],
        )
        .unwrap_err();
        assert!(err.contains("没有在线"), "{err}");
    }

    #[test]
    fn probe_without_an_online_window_errors() {
        let err = probe_running(
            &LingerBridge::default(),
            "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        )
        .unwrap_err();
        assert!(err.contains("没有在线") || err.contains("问不到"), "{err}");
    }

    #[test]
    fn single_connected_window_is_used_when_composer_is_not_listed() {
        let bridge = LingerBridge::default();
        let (_gen, _rx) = bridge.register_sse("only");
        assert_eq!(
            resolve_submit_client(&bridge, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").as_deref(),
            Ok("only")
        );
    }

    #[test]
    fn multiple_windows_without_a_host_do_not_guess() {
        let bridge = LingerBridge::default();
        let (_a, _) = bridge.register_sse("a");
        let (_b, _) = bridge.register_sse("b");
        let err =
            resolve_submit_client(&bridge, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").unwrap_err();
        assert!(err.contains("点开"), "{err}");
    }

    #[test]
    fn probe_false_with_stash_kicks_instead_of_ending() {
        assert_eq!(on_replying_probe_false(true), ReplyingProbeFalse::Kick);
        assert_eq!(on_replying_probe_false(false), ReplyingProbeFalse::End);
    }

    #[test]
    fn listed_composer_wins_over_the_single_window_fallback() {
        let bridge = LingerBridge::default();
        bridge.set_composer_state(&json!({
            "clientId": "host",
            "composers": [{ "composerId": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee" }]
        }));
        let (_h, _) = bridge.register_sse("host");
        let (_o, _) = bridge.register_sse("other");
        assert_eq!(
            resolve_submit_client(&bridge, "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").as_deref(),
            Ok("host")
        );
    }
}
