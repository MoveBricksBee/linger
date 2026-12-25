//! A quota pause belongs to the last Linger question in a native turn. One
//! turn may contain several questions answered through the MCP wait tool.
use super::{writer_handoff, Actor, Session, Store, ACCOUNT_BINDING};
use crate::platforms::chatgpt_resume::{FIELD, QUOTA};
use serde_json::{json, Value};

const CHANGED: &str = "原会话的任务已变化，未发送继续指令";

pub(super) fn failure_notice(error: Option<&Value>) -> String {
    failure_notice_for_account(error, None)
}

pub(super) fn failure_notice_for_account(
    error: Option<&Value>,
    account_label: Option<&str>,
) -> String {
    let detail = error
        .and_then(|e| e["message"].as_str())
        .unwrap_or("静默模型请求失败");
    let account_tag = account_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|label| format!("（当前会话绑定账号：{label}）"))
        .unwrap_or_default();
    format!(
        "⚠️ 本轮已结束{account_tag}：{}。未自动重发。",
        detail.chars().take(500).collect::<String>()
    )
}

fn matches_failure_notice(body: &str, receipt: &Value) -> bool {
    let error = receipt.get("error");
    if body == failure_notice(error) {
        return true;
    }
    receipt
        .get("quotaAccountLabel")
        .and_then(Value::as_str)
        .is_some_and(|label| body == failure_notice_for_account(error, Some(label)))
}

// Also runs at startup for pre-upgrade failures. The SDK receipt establishes
// the cause. The warning only confirms a later reply hasn't replaced it.
fn boundary(session: &Session) -> Option<(&str, &str, &str, &str)> {
    let extra = &session.extra;
    if extra.get("chatgptTransport")? != "silent"
        || extra
            .get("sessionAutonomyMode")
            .is_some_and(|m| m == "unattended")
    {
        return None;
    }
    let receipt = writer_handoff::quota_receipt(extra)?;
    let thread = extra
        .get("chatgptThreadId")?
        .as_str()
        .filter(|id| !id.is_empty())?;
    let turn = receipt["turnId"].as_str()?;
    let mut tail = session.messages.iter().rev();
    let warning = tail.next()?;
    let user = tail.next()?;
    if receipt["stopRequested"] == true
        || warning.role != "assistant"
        || user.role != "user"
        || user.extra.get("chatgptNativeThreadId")? != thread
        || user.extra.get("chatgptNativeTurnId")? != turn
        || user.extra.contains_key("workflowDispatchId")
        || user.extra.get("autonomyControl").is_some_and(|v| v == true)
        || user.ts > receipt["finishedAt"].as_i64()?
        || !matches_failure_notice(&warning.body, receipt)
    {
        return None;
    }
    Some((thread, turn, &user.id, &warning.id))
}

pub(super) fn mark(session: &mut Session) -> bool {
    // Startup recovery must not infer the original account from today's binding,
    // and backfilled historical pauses only allow manual continuation.
    let marked = mark_fresh(session, None);
    if marked {
        if let Some(marker) = session.extra.get_mut(FIELD) {
            marker["backfilled"] = json!(true);
        }
    }
    marked
}

pub(super) fn mark_fresh(session: &mut Session, binding: Option<&Value>) -> bool {
    let Some((thread, turn, user, warning)) = boundary(session) else {
        return false;
    };
    if session.extra.get(FIELD).is_some_and(|p| {
        p["reason"] == QUOTA
            && p["turnId"] == turn
            && p["threadId"] == thread
            && p["userMessageId"] == user
    }) {
        return false;
    }
    let mut marker = json!({
        "id":crate::store::gen_id("pause-"), "reason":QUOTA, "phase":"paused",
        "threadId":thread, "turnId":turn, "userMessageId":user, "warningId":warning,
        "at":session.extra["chatgptNativeReceipt"]["finishedAt"]
    });
    // Preserve a non-secret fingerprint of the original bound identity, not
    // the current default account. Older unbound turns may have a receipt with
    // the same evidence. A missing identity never grants permission to send.
    if let Some(account) = binding.filter(|b| session.extra.get(ACCOUNT_BINDING) == Some(*b))
        .and_then(writer_handoff::Account::from_identity)
    {
        marker["accountIdentity"] = json!(account);
    } else if let Some(account) = session.extra["chatgptNativeReceipt"].get("quotaAccount") {
        marker["accountIdentity"] = account.clone();
    }
    session.extra.insert(FIELD.into(), marker);
    true
}

// Recheck under the store write lock before replacing the failed receipt.
pub(super) fn validate<'a>(session: &'a Session, pause: &str) -> Result<&'a Value, String> {
    let marker = session.extra.get(FIELD).ok_or(CHANGED)?;
    let (thread, turn, user, warning) = boundary(session).ok_or(CHANGED)?;
    if marker["id"] != pause
        || marker["reason"] != QUOTA
        || marker["phase"] == "resumed"
        || marker["threadId"] != thread
        || marker["turnId"] != turn
        || marker["userMessageId"] != user
        || marker["warningId"] != warning
    {
        return Err(CHANGED.into());
    }
    if let Some(binding) = session.extra.get(ACCOUNT_BINDING) {
        verify_original_account(session, marker, binding)?;
    }
    Ok(marker)
}

const ACCOUNT_CHANGED: &str = "无法确认原任务的账号及工作区，未发送继续指令。请确认原账号登录状态后重试";

fn verify_original_account(session: &Session, marker: &Value, identity: &Value) -> Result<(), String> {
    let original = marker.get("accountIdentity")
        .or_else(|| session.extra.get("chatgptNativeReceipt").and_then(|r| r.get("quotaAccount")))
        .and_then(|v| serde_json::from_value::<writer_handoff::Account>(v.clone()).ok())
        .ok_or(ACCOUNT_CHANGED)?;
    if !original.matches_identity(identity) {
        return Err(ACCOUNT_CHANGED.into());
    }
    if let Some(binding) = session.extra.get(ACCOUNT_BINDING) {
        super::verify_bound_identity(binding, identity)?;
    }
    Ok(())
}

fn check_limits(usage: &Value, model: &str) -> Result<(), String> {
    const UNKNOWN: &str = "暂时无法确认当前会话的额度，请稍后重试";
    const EXHAUSTED: &str = "当前会话的额度尚未恢复，请在恢复后继续";
    let buckets = &usage["rateLimitsByLimitId"];
    let general = buckets
        .get("codex")
        .filter(|v| v.is_object())
        .unwrap_or(&usage["rateLimits"]);
    for limit in [Some(general), buckets.get(model)].into_iter().flatten() {
        if !limit["rateLimitReachedType"].is_null() {
            return Err(EXHAUSTED.into());
        }
        let credits = &limit["credits"];
        if credits["unlimited"] == true || credits["hasCredits"] == true {
            continue;
        }
        let mut observed = false;
        for window in [&limit["primary"], &limit["secondary"]] {
            if window.is_null() {
                continue;
            }
            let used = window["usedPercent"]
                .as_f64()
                .filter(|v| *v >= 0.0)
                .ok_or(UNKNOWN)?;
            if used >= 100.0 {
                return Err(EXHAUSTED.into());
            }
            observed = true;
        }
        if !observed {
            return Err(UNKNOWN.into());
        }
    }
    Ok(())
}

impl Actor {
    pub(super) fn validate_quota_pause(&self, store: &Store, pause: &str) -> Result<(), String> {
        if self.turn.is_some()
            || self.shared_busy
            || self.shared_rpc.is_some()
            || !self.pending.is_empty()
            || self.wait.has_pending_for_session(&self.session)
            || self.wait.is_replying(&self.session)
            || self.wait.model_wait_pending(&self.session)
            || self.workflow_review
        {
            return Err("原会话正在执行或等待处理，请先查看当前状态".into());
        }
        store.read(|data| {
            let row = data
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == self.session)
                .ok_or(CHANGED)?;
            let marker = validate(row, pause)?;
            if !self.thread.is_empty() && marker["threadId"] != self.thread {
                return Err(CHANGED.into());
            }
            Ok(())
        })
    }

    pub(super) fn check_quota_resume(&mut self, store: &Store, pause: &str) -> Result<(), String> {
        // Use the sending engine: its account can differ from the global quota
        // bar and from the default selected for new conversations.
        let identity = self.autonomy_identity()?;
        if let Some(binding) = self.account_binding.as_ref() {
            super::verify_bound_identity(binding, &identity)?;
        }
        let usage = self.request("account/rateLimits/read", json!({}))?;
        if identity["accountId"] != usage["accountId"] {
            return Err(ACCOUNT_CHANGED.into());
        }
        let history = self.request(
            "thread/turns/list",
            json!({
                "threadId":self.thread,"limit":1,"sortDirection":"desc","itemsView":"summary"
            }),
        )?;
        let latest = &history["data"][0];
        store.read(|data| {
            let row = data
                .sessions
                .sessions
                .iter()
                .find(|s| s.id == self.session)
                .ok_or(CHANGED)?;
            let marker = validate(row, pause)?;
            verify_original_account(row, marker, &identity)?;
            if marker["threadId"] != self.thread
                || marker["turnId"] != latest["id"]
                || latest["status"] != "failed"
                || !writer_handoff::quota_failure(&latest["error"])
            {
                return Err(CHANGED.into());
            }
            let model = row
                .extra
                .get("chatgptAppliedModel")
                .and_then(Value::as_str)
                .unwrap_or("");
            check_limits(&usage, model)
        })?;
        let current = self.autonomy_identity()?;
        if current != identity { return Err(ACCOUNT_CHANGED.into()); }
        self.validate_quota_pause(store, pause)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platforms::chatgpt_native::{persist_pending_send, restore_interruption_notices};

    fn failed() -> Session {
        let thread = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let error = json!({"codexErrorInfo":"usageLimitExceeded", "message":"You’ve hit your usage limit."});
        serde_json::from_value(json!({
            "id":"chatgpt-quota", "title":"test", "platform":"chatgpt", "chatgptTransport":"silent",
            "chatgptThreadId":thread, "chatgptNativeState":"failed", "chatgptNativeConnection":"owned",
            "chatgptNativeReceipt":{"status":"failed","turnId":"turn","finishedAt":5,
                "clientUserMessageId":"first","error":error},
            "messages":[
                {"role":"user","id":"first","ts":1,"body":"first"},
                {"role":"assistant","id":"answer","ts":2,"body":"first response"},
                {"role":"user","id":"follow-up","ts":3,"body":"do the rest",
                    "chatgptNativeTurnId":"turn","chatgptNativeThreadId":thread},
                {"role":"assistant","id":"notice","ts":4,"body":failure_notice(Some(&error))}
            ]
        })).unwrap()
    }

    #[test]
    fn quota_pause_backfills_last_question_and_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::load(dir.path().to_owned());
        store
            .mutate_sessions(|data| data.sessions.push(failed()))
            .unwrap();
        assert!(restore_interruption_notices(&store).unwrap());
        let marker = store.read(|d| d.sessions.sessions[0].extra[FIELD].clone());
        assert_eq!(marker["userMessageId"], "follow-up");
        assert_eq!(marker["warningId"], "notice");
        assert_eq!(marker["reason"], QUOTA);
        drop(store);
        let store = Store::load(dir.path().to_owned());
        assert!(!restore_interruption_notices(&store).unwrap());
        let pause = marker["id"].as_str().unwrap();
        store.read(|d| assert_eq!(validate(&d.sessions.sessions[0], pause).unwrap(), &marker));
        store
            .op_append_message("chatgpt-quota", "user".into(), "new task".into(), false)
            .unwrap();
        let pending = json!({"resumePauseId":pause,"deliveryId":"test","status":"sending"});
        assert!(persist_pending_send(&store, "chatgpt-quota", "test", &pending).is_err());
        store.read(|d| {
            assert_eq!(
                d.sessions.sessions[0].extra["chatgptNativeReceipt"]["status"],
                "failed"
            )
        });
    }

    #[test]
    fn quota_pause_requires_a_settled_unfinished_manual_turn() {
        for (key, value) in [
            ("status", json!("completed")),
            ("status", json!("unknown")),
            ("localStopped", json!(true)),
            ("stopRequested", json!(true)),
            ("finishedAt", json!(2)),
            ("turnId", json!("different")),
            ("deliveryId", json!("autonomy:delivery")),
            ("workflowDispatchId", json!("workflow")),
            ("error", json!({"message":"You’ve hit your usage limit."})),
        ] {
            let mut session = failed();
            session.extra.get_mut("chatgptNativeReceipt").unwrap()[key] = value;
            assert!(!mark(&mut session), "{key}");
        }
        for (field, value) in [
            ("chatgptThreadId", json!("different")),
            ("sessionAutonomyMode", json!("unattended")),
            (
                "chatgptNativeDeliveries",
                json!({"other":{"status":"unknown"}}),
            ),
            ("chatgptTransport", json!("desktop")),
        ] {
            let mut session = failed();
            session.extra.insert(field.into(), value);
            assert!(!mark(&mut session), "{field}");
        }
        let mut session = failed();
        session.messages[2]
            .extra
            .insert("workflowDispatchId".into(), json!("follow-up"));
        assert!(!mark(&mut session));
        let mut session = failed();
        assert!(mark(&mut session));
        let pause = session.extra[FIELD]["id"].as_str().unwrap().to_owned();
        session.messages.last_mut().unwrap().body = "finished".into();
        assert!(validate(&session, &pause).is_err());
        assert!(!mark(&mut session));
    }

    #[test]
    fn quota_resume_original_identity_requires_both_user_and_workspace() {
        let mut session = failed();
        let original = json!({"userId":"original-user", "accountId":"workspace"});
        session.extra.insert(ACCOUNT_BINDING.into(), original.clone());
        assert!(mark_fresh(&mut session, Some(&original)));
        let marker = session.extra[FIELD].clone();
        assert!(verify_original_account(&session, &marker, &original).is_ok());
        for other in [json!({"userId":"other-user","accountId":"workspace"}),
            json!({"userId":"original-user","accountId":"other-workspace"}),
            json!({"userId":"original-user"}), json!({})] {
            assert!(verify_original_account(&session, &marker, &other).is_err());
        }
        session.extra.insert(ACCOUNT_BINDING.into(), json!({"userId":"other-user","accountId":"workspace"}));
        assert!(verify_original_account(&session, &marker, &original).is_err());
        let mut legacy = failed();
        assert!(mark(&mut legacy));
        let marker = legacy.extra[FIELD].clone();
        assert!(verify_original_account(&legacy, &marker, &original).is_err());
        legacy.extra.get_mut("chatgptNativeReceipt").unwrap()["quotaAccount"] =
            json!(writer_handoff::Account::from_identity(&original).unwrap());
        assert!(verify_original_account(&legacy, &marker, &original).is_ok());
    }

    #[test]
    fn quota_resume_checks_general_and_active_model_windows_and_credits() {
        let mut usage = json!({"rateLimits":{"primary":{"usedPercent":30}},
            "rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":100}},
                "special":{"secondary":{"usedPercent":100}}}});
        assert!(check_limits(&usage, "standard").is_err());
        usage["rateLimitsByLimitId"]["codex"]["credits"] = json!({"hasCredits":true});
        assert!(check_limits(&usage, "standard").is_ok());
        assert!(check_limits(&usage, "special").is_err());
        usage["rateLimitsByLimitId"]["special"]["secondary"]["usedPercent"] = json!(0);
        assert!(check_limits(&usage, "special").is_ok());
        usage["rateLimitsByLimitId"]["codex"]["rateLimitReachedType"] =
            json!("workspaceMemberUsageLimitReached");
        assert!(check_limits(&usage, "standard").is_err());
        assert!(check_limits(&json!({}), "standard").is_err());
        assert!(check_limits(
            &json!({"rateLimits":{"primary":{"usedPercent":0},"secondary":{}}}),
            "standard"
        )
        .is_err());
    }

    #[test]
    fn quota_failure_notice_includes_bound_account_and_keeps_legacy_compatibility() {
        let mut session = failed();
        let error = session.extra["chatgptNativeReceipt"]["error"].clone();
        let legacy_body = failure_notice(Some(&error));
        assert!(legacy_body.starts_with("⚠️ 本轮已结束："));
        let labeled_body = failure_notice_for_account(Some(&error), Some("old@example.invalid"));
        assert!(labeled_body.contains("当前会话绑定账号：old@example.invalid"));
        assert!(labeled_body.contains("You’ve hit your usage limit."));

        session.extra.get_mut("chatgptNativeReceipt").unwrap()["quotaAccountLabel"] =
            json!("old@example.invalid");
        session.messages.last_mut().unwrap().body = labeled_body;
        assert!(mark(&mut session));
        let pause = session.extra[FIELD]["id"].as_str().unwrap().to_owned();
        assert!(validate(&session, &pause).is_ok());

        // Mismatched label must not match arbitrary text.
        session.messages.last_mut().unwrap().body =
            failure_notice_for_account(Some(&error), Some("other@example.invalid"));
        assert!(validate(&session, &pause).is_err());
    }
}
