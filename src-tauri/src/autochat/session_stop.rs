//! 从 Linger 点停止：补丁 `composer.stop` + 静默撤这一轮 wait。
//!
//! 与 Cursor 停止按钮同一条路。桌面命令与手机 `/api/stop` 都走这里。

use std::collections::HashSet;
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::LingerBridge;
use crate::store::now_ms;
use crate::wait::WaitState;

/// 掐掉这个会话在 Cursor 里的当前回合，并断开这一轮 Linger wait。
///
/// 失败时队列不动。成功才 `abort_session_waits`（silent），避免模型把工具失败
/// 当成续跑信号再挂一条 wait。
pub fn stop_session(
    wait: &WaitState,
    bridge: &LingerBridge,
    session_id: &str,
) -> Result<Value, String> {
    let out = stop_session_inner(wait, bridge, session_id)?;
    crate::bridge::request_state_push();
    Ok(out)
}

/// `ids` 空 = 停全部进行中；非空只停其中属于进行中的（空闲勾选被跳过）。
/// 一条失败继续下一条，最后推一帧。
pub fn stop_sessions(wait: &WaitState, bridge: &LingerBridge, ids: Vec<String>) -> Value {
    stop_sessions_for_turns(wait, bridge, ids, None, |_| Ok(()))
}

pub(crate) fn stop_sessions_for_turns(
    wait: &WaitState, bridge: &LingerBridge, ids: Vec<String>,
    turns: Option<&serde_json::Map<String, Value>>,
    mut guard: impl FnMut(&str) -> Result<(), String>,
) -> Value {
    let mut active = wait.busy_session_ids();
    active.extend(crate::platforms::chatgpt_native::stoppable_ids());
    active.extend(crate::platforms::grok_bot::pending_journal_sessions());
    let mut seen = HashSet::new();
    active.retain(|id| seen.insert(id.clone()));
    let busy: HashSet<String> = active.iter().cloned().collect();
    let targets: Vec<String> = if ids.is_empty() {
        active
    } else {
        let mut seen = HashSet::new();
        ids.into_iter()
            .filter(|id| !id.is_empty() && busy.contains(id) && seen.insert(id.clone()))
            .collect()
    };
    let mut stopped = Vec::new();
    let mut failed = Vec::new();
    for session_id in &targets {
        let turn = turns.and_then(|turns| turns.get(session_id)).and_then(Value::as_str);
        match guard(session_id).and_then(|()| stop_session_for_turn(wait, bridge, session_id, turn)) {
            Ok(result) => stopped.push(json!({
                "sessionId": session_id,
                "result": result,
            })),
            Err(error) => failed.push(json!({
                "sessionId": session_id,
                "pending": error.starts_with(crate::platforms::antigravity_desktop::STOP_UNKNOWN)
                    || error.starts_with(crate::platforms::grok_bot::STOP_UNKNOWN),
                "error": error,
            })),
        }
    }
    if !stopped.is_empty() || !failed.is_empty() {
        crate::bridge::request_state_push();
    }
    eprintln!(
        "[stop] batch stopped={} failed={}",
        stopped.len(),
        failed.len()
    );
    json!({
        "ok": true,
        "stopped": stopped,
        "failed": failed,
    })
}

pub(crate) fn stop_session_inner(
    wait: &WaitState,
    bridge: &LingerBridge,
    session_id: &str,
) -> Result<Value, String> {
    stop_session_for_turn(wait, bridge, session_id, None)
}

pub(crate) fn stop_session_for_turn(
    wait: &WaitState, bridge: &LingerBridge, session_id: &str, turn: Option<&str>,
) -> Result<Value, String> {
    if crate::platforms::is_grok_bot_id(session_id) {
        return crate::platforms::grok_bot::stop(wait, session_id);
    }
    if crate::platforms::is_grok_id(session_id) {
        return crate::platforms::grok::stop_grok(
            &crate::platforms::grok::runtime_for_id(session_id),
            wait,
            session_id,
        );
    }
    if let Some(runtime) = crate::platforms::acp_cli::runtime_for_id(session_id) {
        return crate::platforms::acp_cli::stop_session(&runtime, wait, session_id);
    }
    if crate::platforms::is_chatgpt_id(session_id) {
        return crate::platforms::chatgpt_desktop::stop(wait, session_id);
    }
    if crate::platforms::antigravity_desktop::is_stop_session(session_id) {
        return crate::platforms::antigravity_desktop::stop(wait, session_id, turn);
    }
    let Some(composer_id) = wait.composer_id_for_session(session_id) else {
        // Grok CLI 的 mcp 号没有 Cursor composer。有等待、正在回复，或文件里
        // 还开着等待工具，就直接撤掉。最后一种侧栏已经是「回复中」，但队列和
        // `replying` 都还是空的。
        if wait.pending_request_ids(session_id).is_empty()
            && !wait.is_replying(session_id)
            && !wait.model_wait_pending(session_id)
        {
            return Err("拿不到这个会话的对话 id（老会话或尚未收编 composerId）".to_string());
        }
        let aborted = wait.abort_session_waits(session_id);
        wait.end_replying(session_id);
        eprintln!("[stop] session={session_id} waits={aborted} no composer");
        return Ok(json!({
            "ok": true,
            "engine": "wait",
            "aborted": aborted,
        }));
    };
    if bridge.connected_clients().is_empty() {
        return Err("没有在线的 Cursor 窗口（补丁未生效，或 Cursor 没开）".into());
    }
    // 先按对话表认窗口。表对不上（已装补丁曾漏报 clientId）时：只有一扇窗就发它，
    // 多窗口仍拒绝——`stopByComposerId` 对不承载它的窗口会静默 ok。
    let client = bridge
        .client_for_composer(&composer_id)
        .or_else(|| bridge.sole_connected_client())
        .ok_or_else(|| {
            "找不到承载这个对话的 Cursor 窗口（窗口每 2 秒上报一次对话表，稍后再试）".to_string()
        })?;
    let result = bridge
        .send_command(
            &client,
            "composer.stop",
            json!({ "composerId": composer_id }),
            Some(Duration::from_secs(5)),
        )
        .map_err(|e| format!("停止失败：{e}"))?;
    if result["ok"] != true {
        return Err("Cursor 未确认中止，已保留等待状态".into());
    }
    wait.abort_session_waits(session_id);
    wait.end_replying(session_id);
    eprintln!("[stop] session={session_id} composer={composer_id} via {client}");
    Ok(json!({
        "ok": true,
        "clientId": client,
        "composerId": composer_id,
        "result": result,
    }))
}

/// 明确停止之后的抑制窗内：对话流见到后台收尾脚手架就再发一次 `composer.stop`。
///
/// 失败不盖限频戳，下一帧还能再试。
pub(crate) fn suppress_background_resume(
    wait: &WaitState,
    bridge: &LingerBridge,
    session_id: &str,
    now: i64,
) -> bool {
    if !wait.should_suppress_background_resume(session_id, now)
        || !wait.can_fire_background_resume_stop(session_id, now)
    {
        return false;
    }
    match stop_session_inner(wait, bridge, session_id) {
        Ok(_) => {
            wait.mark_background_resume_stop(session_id, now);
            eprintln!("[stop] suppress-bg-resume session={session_id}");
            true
        }
        Err(error) => {
            eprintln!("[stop] suppress-bg-resume session={session_id} failed: {error}");
            false
        }
    }
}

pub(crate) fn suppress_background_resume_if_needed(
    app: &AppHandle,
    bridge: &LingerBridge,
    composer_id: &str,
) {
    let store = app.state::<crate::store::Store>();
    if !store.knows_session(composer_id) {
        return;
    }
    let wait = app.state::<WaitState>();
    if suppress_background_resume(&wait, bridge, composer_id, now_ms()) {
        crate::bridge::request_state_push();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wait::WaitRequest;

    fn request(id: &str, session_id: &str, composer_id: Option<&str>) -> WaitRequest {
        WaitRequest {
            execution_report: None,
            decision: None,
            request_id: id.into(),
            session_id: session_id.into(),
            composer_id: composer_id.map(str::to_string),
            message: "hi".into(),
            prompt: "hi".into(),
            title: None,
            followups: Vec::new(),
            images: Vec::new(),
            deadline_ms: 0,
            progress_total_ms: 0,
            mcp_client: None,
            grok_session_id: None,
            tool_call_id: None,
        }
    }

    #[test]
    fn stop_grok_session_does_not_need_a_cursor_window() {
        let wait = WaitState::default();
        let sid = "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        wait.enqueue(request("r1", sid, Some(sid)), None, None);
        let out = stop_session(&wait, &LingerBridge::default(), sid).expect("grok stop");
        assert_eq!(out["engine"], "grok");
        assert_eq!(wait.snapshot(Some(sid))["queueLength"], 0);
    }

    #[test]
    fn stop_mcp_open_model_wait_without_composer_aborts_the_round() {
        let wait = WaitState::default();
        let bridge = LingerBridge::default();
        assert!(wait.note_model_wait_open("mcp-8-9"));
        assert_eq!(
            wait.snapshot(Some("mcp-8-9"))["sessionRuntimeStatuses"]["mcp-8-9"]["status"],
            "replying"
        );
        let out = stop_session(&wait, &bridge, "mcp-8-9").expect("model wait stop");
        assert_eq!(out["engine"], "wait");
        assert!(
            wait.snapshot(Some("mcp-8-9"))["sessionRuntimeStatuses"]["mcp-8-9"].is_null(),
            "停止之后不该还画着回复中"
        );
        assert!(!wait.model_wait_pending("mcp-8-9"));
        let err = stop_session(&wait, &bridge, "mcp-8-10").unwrap_err();
        assert!(err.contains("拿不到"), "{err}");
    }

    #[test]
    fn stop_without_composer_id_aborts_the_wait() {
        let wait = WaitState::default();
        wait.enqueue(request("r1", "mcp-1-1", None), None, None);
        let out = stop_session(&wait, &LingerBridge::default(), "mcp-1-1").expect("mcp stop");
        assert_eq!(out["engine"], "wait");
        assert_eq!(wait.snapshot(Some("mcp-1-1"))["queueLength"], 0);
        assert_ne!(
            wait.snapshot(Some("mcp-1-1"))["sessionRuntimeStatuses"]["mcp-1-1"]["status"],
            "waitingUser"
        );
    }

    #[test]
    fn stop_without_an_online_window_leaves_the_wait() {
        let wait = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        wait.enqueue(request("r1", sid, Some(sid)), None, None);
        let err = stop_session(&wait, &LingerBridge::default(), sid).unwrap_err();
        assert!(err.contains("没有在线"), "{err}");
        assert_eq!(wait.snapshot(Some(sid))["queueLength"], 1);
    }

    #[test]
    fn stop_without_a_hosting_window_leaves_the_wait() {
        let wait = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        wait.enqueue(request("r1", sid, Some(sid)), None, None);
        let bridge = LingerBridge::default();
        // 心跳进了 clients 表，但没挂 SSE → connected_clients 仍空。
        bridge.heartbeat(&json!({ "clientId": "c1" }));
        let err = stop_session(&wait, &bridge, sid).unwrap_err();
        assert!(
            err.contains("没有在线") || err.contains("找不到承载"),
            "{err}"
        );
        assert_eq!(wait.snapshot(Some(sid))["queueLength"], 1);
    }

    fn auto_ok_commands(bridge: LingerBridge, rx: std::sync::mpsc::Receiver<String>, n: usize) {
        std::thread::spawn(move || {
            for _ in 0..n {
                let frame = rx
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .expect("command frame");
                let data = frame
                    .lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .expect("sse data");
                let parsed: Value = serde_json::from_str(data).unwrap();
                assert_eq!(parsed["cmd"], "composer.stop", "{parsed}");
                bridge.resolve_result(&json!({
                    "id": parsed["id"],
                    "ok": true,
                    "result": { "ok": true, "echo": "composer.stop", "method": "test" }
                }));
            }
        });
    }

    fn auto_ok_one_command(bridge: LingerBridge, rx: std::sync::mpsc::Receiver<String>) {
        auto_ok_commands(bridge, rx, 1);
    }

    #[test]
    fn stop_uses_the_only_online_window_when_composer_table_is_empty() {
        let wait = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        wait.enqueue(request("r1", sid, Some(sid)), None, None);
        let bridge = LingerBridge::default();
        let (_gen, rx) = bridge.register_sse("c1");
        auto_ok_one_command(bridge.clone(), rx);

        let out = stop_session(&wait, &bridge, sid).expect("single window should stop");
        assert_eq!(out["ok"], true);
        assert_eq!(out["clientId"], "c1");
        assert_eq!(out["composerId"], sid);
        assert_eq!(wait.snapshot(Some(sid))["queueLength"], 0);
        assert!(
            wait.snapshot(Some(sid))["sessionRuntimeStatuses"][sid].is_null(),
            "停止之后侧栏不该还写着等待回复"
        );
    }

    #[test]
    fn stop_cursor_failure_ack_preserves_wait() {
        let wait = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        wait.enqueue(request("r1", sid, Some(sid)), None, None);
        let bridge = LingerBridge::default();
        let (_gen, rx) = bridge.register_sse("c1");
        let reply = bridge.clone();
        let worker = std::thread::spawn(move || {
            let frame = rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
            let command: Value = serde_json::from_str(
                frame.lines().find_map(|line| line.strip_prefix("data: ")).unwrap()
            ).unwrap();
            assert_eq!(command["payload"]["composerId"], sid);
            reply.resolve_result(&json!({
                "id": command["id"], "ok": true, "result": {"ok":false}
            }));
        });
        let error = stop_session(&wait, &bridge, sid).unwrap_err();
        worker.join().unwrap();
        assert!(error.contains("未确认"), "{error}");
        assert_eq!(wait.pending_request_ids(sid), ["r1"]);
    }

    #[test]
    fn stop_does_not_guess_when_two_windows_are_online_and_table_misses() {
        let wait = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        wait.enqueue(request("r1", sid, Some(sid)), None, None);
        let bridge = LingerBridge::default();
        let (_g1, _r1) = bridge.register_sse("c1");
        let (_g2, _r2) = bridge.register_sse("c2");
        let err = stop_session(&wait, &bridge, sid).unwrap_err();
        assert!(err.contains("找不到承载"), "{err}");
        assert_eq!(wait.snapshot(Some(sid))["queueLength"], 1);
    }

    #[test]
    fn stop_sessions_empty_ids_stops_all_busy_and_skips_idle() {
        let wait = WaitState::default();
        let a = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let b = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
        wait.enqueue(request("r1", a, Some(a)), None, None);
        wait.enqueue(request("r2", b, Some(b)), None, None);
        let bridge = LingerBridge::default();
        let (_gen, rx) = bridge.register_sse("c1");
        auto_ok_commands(bridge.clone(), rx, 2);
        let out = stop_sessions(&wait, &bridge, Vec::new());
        assert_eq!(out["stopped"].as_array().map(|v| v.len()), Some(2));
        assert_eq!(out["failed"].as_array().map(|v| v.len()), Some(0));
        assert_eq!(wait.snapshot(None)["queueLength"], 0);
    }

    #[test]
    fn user_batch_stop_guard_preserves_protected_waits_in_all_and_selected_modes() {
        let managed = "mcp-81-1";
        let ordinary = "mcp-81-2";
        for ids in [Vec::new(), vec![managed.into(), ordinary.into()]] {
            let wait = WaitState::default();
            wait.enqueue(request("guarded-wait", managed, None), None, None);
            wait.enqueue(request("allowed-wait", ordinary, None), None, None);
            let result = stop_sessions_for_turns(
                &wait, &LingerBridge::default(), ids, None, |id| {
                    if id == managed {
                        Err("stop_the_managing_goal_first".into())
                    } else {
                        Ok(())
                    }
                },
            );
            assert_eq!(result["stopped"].as_array().unwrap().len(), 1);
            assert_eq!(result["stopped"][0]["sessionId"], ordinary);
            assert_eq!(result["failed"].as_array().unwrap().len(), 1);
            assert_eq!(result["failed"][0]["sessionId"], managed);
            assert_eq!(result["failed"][0]["error"], "stop_the_managing_goal_first");
            assert_eq!(wait.pending_request_ids(managed), ["guarded-wait"]);
            assert!(wait.pending_request_ids(ordinary).is_empty());
        }
    }

    #[test]
    fn stop_sessions_skips_idle_ids_and_reports_legacy_failures() {
        let wait = WaitState::default();
        let busy = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        wait.enqueue(request("r1", busy, Some(busy)), None, None);
        wait.enqueue(request("r2", "mcp-1-1", None), None, None);
        let bridge = LingerBridge::default();
        let (_gen, rx) = bridge.register_sse("c1");
        auto_ok_commands(bridge.clone(), rx, 1);
        let out = stop_sessions(
            &wait,
            &bridge,
            vec![busy.into(), "idle-not-busy".into(), "mcp-1-1".into()],
        );
        assert_eq!(out["stopped"].as_array().unwrap().len(), 2);
        assert_eq!(out["failed"].as_array().unwrap().len(), 0);
        assert_eq!(wait.snapshot(Some("mcp-1-1"))["queueLength"], 0);
        assert_eq!(wait.snapshot(Some(busy))["queueLength"], 0);
    }

    #[test]
    fn stop_sessions_with_nothing_busy_is_ok_and_empty() {
        let out = stop_sessions(&WaitState::default(), &LingerBridge::default(), Vec::new());
        assert_eq!(out["ok"], true);
        assert_eq!(out["stopped"].as_array().unwrap().len(), 0);
        assert_eq!(out["failed"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn suppress_background_resume_sends_stop_once_then_rate_limits() {
        let wait = WaitState::default();
        let sid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        wait.abort_session_waits(sid);
        let now = crate::store::now_ms();
        let bridge = LingerBridge::default();
        let (_gen, rx) = bridge.register_sse("c1");
        auto_ok_commands(bridge.clone(), rx, 2);

        assert!(
            suppress_background_resume(&wait, &bridge, sid, now),
            "刚 abort 过、抑制窗内应再发一次 composer.stop"
        );
        assert!(
            !suppress_background_resume(&wait, &bridge, sid, now + 1_000),
            "1 秒内不连发"
        );
        assert!(suppress_background_resume(
            &wait,
            &bridge,
            sid,
            now + crate::wait::BACKGROUND_RESUME_STOP_INTERVAL_MS
        ));
    }
}
