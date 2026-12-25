use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::{
    adapter::DeliveryReceipt,
    antigravity::{watch_native, VisibleTurn},
    types::{Role, StepAttempt, WorkflowRun},
    Result,
};
use crate::{
    autochat::LingerBridge, mirror::store::SqliteBubbles, platforms::grok_bot, store::Store,
    wait::WaitState,
};

pub(super) fn project_window(
    bridge: &LingerBridge,
    project: &str,
    owner: Option<&str>,
) -> Result<(String, String)> {
    let key = crate::autochat::linger_bridge::normalize_group_key(project);
    bridge
        .client_summaries()
        .into_iter()
        .find_map(|row| {
            let target = row["clientId"].as_str()?;
            let window = row["windowClientId"].as_str().unwrap_or(target);
            let path = row["workspacePaths"][0].as_str()?;
            if owner.is_some_and(|id| id != target && id != window) {
                return None;
            }
            // Git returns a canonical path. Cursor can advertise the same physical
            // checkout through a Windows short path or a symlink.
            let same = crate::autochat::linger_bridge::normalize_group_key(path) == key
                || same_file::is_same_file(path, project).unwrap_or(false);
            same.then(|| (target.to_owned(), path.to_owned()))
        })
        .ok_or_else(|| "请在 Cursor 中打开所选项目，并确认项目窗口已连接 Linger".into())
}

pub(super) fn create_cursor(store: &Store, bridge: &LingerBridge, project: &str, review: bool) -> Result<String> {
    let (client, path) = project_window(bridge, project, None)?;
    if review {
        // Creating an ordinary project composer installs the Linger rule in the
        // checkout. An evidence reviewer uses Ask and needs no project write.
        let draft = bridge.send_command(
            &client,
            "composer.create",
            json!({"text":"","title":"Review","options":{"background":true,"submit":false,"mode":"chat"}}),
            Some(Duration::from_secs(20)),
        )?;
        let session = draft["composerId"].as_str()
            .filter(|id| crate::cursor_identity::looks_like_composer_id(id))
            .ok_or("Cursor 未返回新评审会话编号")?;
        let workspace = crate::mobile::compose_stamp_workspace(session, Some(&path));
        crate::mobile::seed_draft_session(store, session, workspace.as_deref())?;
        crate::bridge::request_state_push();
        return Ok(session.to_owned());
    }
    let created = crate::commands::create_group_session(store, bridge, &path, Some(&client))?;
    created["sessionId"]
        .as_str()
        .filter(|id| crate::cursor_identity::looks_like_composer_id(id))
        .map(str::to_owned)
        .ok_or_else(|| "Cursor 未返回新会话编号".into())
}

/// Verify that the exact composer is present in the window for this checkout.
/// The same client id is then used for both configuration and delivery.
pub(super) fn cursor_status(
    bridge: &LingerBridge,
    session: &str,
    workspace: Option<&str>,
) -> Result<(String, Value)> {
    let owner = bridge.client_for_composer(session);
    let client = if let Some(path) = workspace.filter(|p| !p.is_empty()) {
        let (client, _) = project_window(bridge, path, owner.as_deref())?;
        if let Some(native) = crate::commands::composer_workspace_path(session) {
            if !same_file::is_same_file(&native, path).unwrap_or(false) {
                return Err("Cursor 原生会话与工作流项目目录不一致".into());
            }
        }
        client
    } else {
        owner
            .or_else(|| bridge.sole_connected_client())
            .ok_or("请在 Cursor 中打开所选会话")?
    };
    let status = bridge.send_command(
        &client,
        "composer.getStatus",
        json!({"composerId":session}),
        Some(Duration::from_secs(3)),
    )?;
    if status["composerId"] != session {
        return Err("所选项目窗口中找不到这个 Cursor 会话".into());
    }
    Ok((client, status))
}

fn cursor_send(
    app: &AppHandle,
    run: &WorkflowRun,
    a: &StepAttempt,
) -> std::result::Result<Value, DeliveryReceipt> {
    let bridge = app.state::<LingerBridge>();
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    let step = &run.definition.steps[a.step_index];
    let session = &a.session_id;
    let workspace = store.session_workspace(session);
    let project = if step.role == Role::Execute {
        run.run_workspace.as_deref()
    } else {
        workspace.as_deref()
    };
    let (client, status) = cursor_status(&bridge, session, project)
        .map_err(|reason| DeliveryReceipt::Rejected { reason })?;
    if wait.has_structured_decision(session) {
        return Err(DeliveryReceipt::Rejected {
            reason: "请先在 Cursor 处理当前会话的决策".into(),
        });
    }
    let via_wait =
        !wait.pending_request_ids(session).is_empty() && !wait.only_parked_waits(session);
    if !via_wait {
        match crate::bridge::running_hint(&status) {
            Some(false) if !wait.is_replying(session) => {}
            Some(_) => return Err(DeliveryReceipt::Busy),
            None => {
                return Err(DeliveryReceipt::Rejected {
                    reason: "无法确认 Cursor 会话是否空闲".into(),
                })
            }
        }
    }
    if step.role == Role::Review {
        if step.target.session_id.is_some() {
            let live = bridge.composer_live();
            let mode = status["unifiedMode"].as_str().or_else(|| live[session]["unifiedMode"].as_str());
            if mode != Some("chat") {
                return Err(DeliveryReceipt::Rejected {
                    reason: "Cursor 证据评审需要 Ask 模式，请新建专用会话，或先将所选会话切换为 Ask。".into(),
                });
            }
        } else {
            let configured = bridge.send_command(
                &client, "composer.setMode", json!({"composerId":session,"mode":"chat"}),
                Some(Duration::from_secs(3)),
            ).map_err(|reason| DeliveryReceipt::Rejected { reason })?;
            if configured["ok"] != true || configured["unifiedMode"] != "chat" {
                return Err(DeliveryReceipt::Rejected { reason: "Cursor 未确认评审会话的 Ask 模式".into() });
            }
        }
    }
    if let Some(model) = &step.target.model {
        let result = bridge
            .send_command(
                &client,
                "composer.setModel",
                json!({
                    "composerId": session, "model": model,
                    "maxMode": step.target.max_mode.unwrap_or(false),
                    "modelParams": step.target.model_params,
                }),
                Some(Duration::from_secs(5)),
            )
            .map_err(|reason| DeliveryReceipt::Rejected { reason })?;
        if result == false || result["ok"] == false {
            return Err(DeliveryReceipt::Rejected {
                reason: "Cursor 未接受所选模型设置".into(),
            });
        }
    }
    if via_wait {
        return crate::commands::resolve_and_append(
            &store,
            &wait,
            session,
            a.prompt.clone(),
            vec![],
        )
        .map_err(|reason| DeliveryReceipt::Unknown { reason });
    }
    let submitted = bridge
        .send_command(
            &client,
            "composer.submit",
            json!({"composerId":session,"text":a.prompt,"options":{"background":true}}),
            Some(Duration::from_secs(8)),
        )
        .map_err(|reason| DeliveryReceipt::Unknown { reason })?;
    if submitted["suppressed"].is_string() || submitted["ok"] == false {
        return Err(DeliveryReceipt::Rejected {
            reason: "Cursor 未接受本次步骤".into(),
        });
    }
    if submitted != true && submitted["ok"] != true && submitted["kicked"] != true {
        return Err(DeliveryReceipt::Unknown {
            reason: "Cursor 未返回本次投递的确认".into(),
        });
    }
    Ok(json!({"accepted":true}))
}

pub(super) fn send(app: &AppHandle, run: &WorkflowRun, a: &StepAttempt) -> DeliveryReceipt {
    let store = app.state::<Store>();
    let result = if run.definition.steps[a.step_index].target.engine == "cursor" {
        cursor_send(app, run, a)
    } else {
        grok_bot::submit_workflow(&store, &a.session_id, &a.prompt)
            .map_err(|reason| DeliveryReceipt::Unknown { reason })
    };
    match result {
        Err(receipt) => return receipt,
        Ok(v) if v == false || v["busy"] == true => return DeliveryReceipt::Busy,
        Ok(v) if v["rejected"] == true => {
            return DeliveryReceipt::Rejected {
                reason: v["reason"]
                    .as_str()
                    .unwrap_or("Grok Bot 未就绪，请确认所选 Agent 已在当前账号上线")
                    .into(),
            }
        }
        Ok(v) if v == true => {} // The MCP wait delivery already recorded the user message.
        Ok(v) if v["accepted"] == true => {
            if let Err(reason) = record_send(app, &store, a) {
                return DeliveryReceipt::Unknown { reason };
            }
        }
        Ok(_) => {
            return DeliveryReceipt::Unknown {
                reason: "客户端未确认本次投递".into(),
            }
        }
    }
    DeliveryReceipt::Accepted {
        turn_id: a.dispatch_id.clone(),
    }
}

fn record_send(app: &AppHandle, store: &Store, a: &StepAttempt) -> Result<()> {
    if !store.op_append_message(&a.session_id, "user".into(), a.prompt.clone(), true)? {
        return Err("工作流消息已投递，本地会话未能保存".into());
    }
    app.state::<WaitState>()
        .start_replying_from_user(&a.session_id, &a.session_id);
    crate::bridge::request_state_push();
    Ok(())
}

fn exchange(prompt: &str, user: &str, answer: Option<String>) -> VisibleTurn {
    let matched = !user.is_empty() && user.trim() == prompt.trim();
    VisibleTurn {
        matched,
        body: answer.filter(|_| matched),
        ..Default::default()
    }
}

fn cursor_wait_origin(store: &Store, a: &StepAttempt) -> Option<String> {
    store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|s| s.id == a.session_id)
            .and_then(|s| s.messages.iter().rev().find(|m| m.role == "user"))
            .filter(|m| {
                m.extra.get("workflowDispatchId").and_then(Value::as_str) == Some(&a.dispatch_id)
            })
            .and_then(|m| {
                m.extra
                    .get("workflowCursorWait")?
                    .as_str()
                    .map(str::to_owned)
            })
    })
}

pub(super) fn stop(app: &AppHandle, a: &StepAttempt) -> Result<Value> {
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    let session = &a.session_id;
    if grok_bot::is_grok_bot_id(session) {
        let snapshot = grok_bot::workflow_transcript(&store, session)?;
        if !snapshot
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "user" && !m.is_activity)
            .is_some_and(|m| m.text.trim() == a.prompt.trim())
        {
            return Err("Grok Bot 当前轮次与待停止的步骤不一致".into());
        }
        return grok_bot::stop_with_store(&store, &wait, session);
    }
    let db =
        SqliteBubbles::new(SqliteBubbles::default_path().ok_or("cursor_database_unavailable")?);
    let turn = db.latest_exchange(session)?;
    if turn.user.trim() != a.prompt.trim()
        && (turn.user_key.is_empty()
            || cursor_wait_origin(&store, a).as_deref() != Some(&turn.user_key))
    {
        return Err("Cursor 当前轮次与待停止的步骤不一致".into());
    }
    let scope = wait.stop_scope(session);
    let bridge = app.state::<LingerBridge>();
    let (client, _) = cursor_status(
        &bridge,
        session,
        store.session_workspace(session).as_deref(),
    )?;
    let result = bridge.send_command(
        &client,
        "composer.stop",
        json!({"composerId":session}),
        Some(Duration::from_secs(5)),
    )?;
    complete_cursor_stop(&wait, session, &scope, result)
}

fn complete_cursor_stop(
    wait: &WaitState, session: &str, scope: &crate::wait::StopScope, result: Value,
) -> Result<Value> {
    if result["ok"] != true {
        return Err("Cursor 未确认中止，已保留等待状态".into());
    }
    wait.abort_scoped_waits(session, scope)
        .ok_or("Cursor 中止期间会话已变化，已保留新回合状态")?;
    Ok(result)
}

fn cursor_quota_error_code(status: &Value) -> Option<&'static str> {
    let code = status
        .pointer("/error/code")
        .or_else(|| status.get("errorCode"))
        .or_else(|| status.pointer("/errorDetails/error"))
        .and_then(Value::as_str)?;
    match code {
        "ERROR_FREE_USER_RATE_LIMIT" => Some("cursor_free_user_rate_limit"),
        "ERROR_FREE_USER_USAGE_LIMIT" => Some("cursor_free_user_usage_limit"),
        "ERROR_PRO_USER_USAGE_LIMIT" => Some("cursor_pro_user_usage_limit"),
        "ERROR_OUT_OF_USAGE" => Some("cursor_out_of_usage"),
        _ => None,
    }
}

fn cursor_quota_failure(status: &Value) -> Option<super::adapter::DeliveryFailure> {
    if status["status"].as_str() == Some("aborted") {
        return None;
    }
    if let Some(reason) = cursor_quota_error_code(status) {
        let reading = crate::quota::cursor_quota_fresh().ok();
        let reset_at_ms = reading.as_ref().and_then(|(_, parsed)| parsed.reset_at_ms());
        return Some(super::adapter::DeliveryFailure::QuotaExhausted {
            reason: reason.into(),
            account_id: reading.map(|(key, _)| key),
            reset_at_ms,
        });
    }
    let (account_id, parsed) = crate::quota::cursor_quota_fresh().ok()?;
    parsed.is_exhausted().then(|| {
        super::adapter::DeliveryFailure::QuotaExhausted {
            reason: "cursor_usage_exhausted".into(),
            account_id: Some(account_id),
            reset_at_ms: parsed.reset_at_ms(),
        }
    })
}

pub(super) fn watch(app: &AppHandle, run: &WorkflowRun, a: &StepAttempt) -> Result<()> {
    if run.definition.steps[a.step_index].target.engine == "cursor" {
        let db = SqliteBubbles::default_path().map(SqliteBubbles::new);
        watch_native(
            app,
            &a.session_id,
            &a.dispatch_id,
            "cursor",
            move |app, run, a| {
                let store = app.state::<Store>();
                let workspace = store.session_workspace(&a.session_id);
                let project = if run.definition.steps[a.step_index].role == Role::Execute {
                    run.run_workspace.as_deref()
                } else {
                    workspace.as_deref()
                };
                let (_, status) =
                    cursor_status(&app.state::<LingerBridge>(), &a.session_id, project).ok()?;
                if crate::bridge::running_hint(&status)? {
                    return Some((
                        false,
                        VisibleTurn {
                            matched: true,
                            ..Default::default()
                        },
                    ));
                }
                let native = db.as_ref()?.latest_exchange(&a.session_id).ok()?;
                // A prompt delivered as an MCP tool result does not create a native
                // user bubble. The next MCP wait carries completion through ingress.
                // A native final answer can also prove identity with its result block.
                let mut turn = if let Some(origin) =
                    cursor_wait_origin(&store, a).filter(|_| native.user.trim() != a.prompt.trim())
                {
                    if !origin.is_empty() && native.user_key != origin {
                        return Some((true, VisibleTurn::default()));
                    }
                    let matched = native.answer.as_deref().is_some_and(|body| {
                        super::result::parse(
                            body,
                            &a.dispatch_id,
                            run.definition.steps[a.step_index].role,
                        )
                        .is_ok()
                    });
                    if origin.is_empty() && !matched { return Some((true, VisibleTurn::default())); }
                    VisibleTurn {
                        matched: true,
                        body: native.answer.filter(|_| matched),
                        ..Default::default()
                    }
                } else {
                    exchange(&a.prompt, &native.user, native.answer)
                };
                turn.failed = status["hasError"] == true
                    || matches!(status["status"].as_str(), Some("aborted" | "failed"));
                if turn.failed && turn.matched {
                    turn.failure = cursor_quota_failure(&status);
                }
                Some((true, turn))
            },
        )
    } else {
        watch_native(
            app,
            &a.session_id,
            &a.dispatch_id,
            "grok-bot",
            |app, _, a| {
                let snapshot =
                    grok_bot::workflow_transcript(&app.state::<Store>(), &a.session_id).ok()?;
                let mut tail = snapshot.messages.iter().rev().filter(|m| !m.is_activity);
                let mut answer = None;
                let user = tail
                    .find(|m| {
                        if answer.is_none() && m.role == "assistant" {
                            answer = Some(m.text.clone());
                        }
                        m.role == "user"
                    })
                    .map(|m| m.text.as_str())
                    .unwrap_or("");
                Some((!snapshot.working, exchange(&a.prompt, user, answer)))
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wait::WaitRequest;

    fn enqueue(wait: &WaitState, session: &str, request: &str) {
        wait.enqueue(WaitRequest {
            request_id: request.into(), session_id: session.into(),
            composer_id: Some(session.into()), message: "fixture".into(), prompt: "fixture".into(),
            title: None, followups: vec![], images: vec![], deadline_ms: 0, progress_total_ms: 0,
            mcp_client: None, grok_session_id: None, tool_call_id: None,
            execution_report: None, decision: None,
        }, None, None);
    }

    #[test]
    fn cursor_workflow_stop_requires_confirmation_and_preserves_new_waits() {
        let wait = WaitState::default();
        let session = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let other = "bbbbbbbb-bbbb-cccc-dddd-eeeeeeeeeeee";
        enqueue(&wait, session, "old");
        enqueue(&wait, other, "other");
        let original = wait.stop_scope(session);
        assert!(complete_cursor_stop(&wait, session, &original, json!({"ok":false})).is_err());
        assert!(complete_cursor_stop(&wait, session, &original, Value::Null).is_err());
        assert_eq!(wait.pending_request_ids(session), ["old"]);
        enqueue(&wait, session, "new");
        assert!(complete_cursor_stop(&wait, session, &original, json!({"ok":true})).is_err());
        assert!(wait.pending_request_ids(session).contains(&"new".into()));
        let current = wait.stop_scope(session);
        assert!(complete_cursor_stop(&wait, session, &current, json!({"ok":true})).is_ok());
        assert!(wait.pending_request_ids(session).is_empty());
        assert_eq!(wait.pending_request_ids(other), ["other"]);
    }

    #[test]
    fn cursor_quota_error_code_accepts_only_rolling_usage_enums() {
        assert_eq!(
            cursor_quota_error_code(&json!({"errorDetails":{"error":"ERROR_OUT_OF_USAGE"}})),
            Some("cursor_out_of_usage")
        );
        assert_eq!(
            cursor_quota_error_code(&json!({"errorCode":"ERROR_FREE_USER_RATE_LIMIT"})),
            Some("cursor_free_user_rate_limit")
        );
        assert_eq!(
            cursor_quota_error_code(&json!({"error":{"code":"ERROR_RATE_LIMITED_CHANGEABLE"}})),
            None
        );
        assert_eq!(
            cursor_quota_error_code(&json!({"error":{"code":"ERROR_USER_ABORTED_REQUEST"}})),
            None
        );
        assert_eq!(
            cursor_quota_error_code(&json!({"message":"429 usage limit exceeded"})),
            None
        );
    }
}
