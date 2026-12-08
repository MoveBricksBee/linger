//! Pure retry decision engine ported from linger auto-chat-hook-v052 (retry-cfg.json).
//! Offline-testable: no Cursor runtime required.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryCfg {
    pub poll_ms: u64,
    pub retry_idle_ms: u64,
    pub composer_success_stable_ms: u64,
    pub composer_confirm_success_max_ms: u64,
    pub composer_confirm_retry_ms: u64,
    pub composer_stalled_retry_ms: u64,
    pub composer_stop_timeout_ms: u64,
    pub composer_revive_max: u32,
}

impl Default for RetryCfg {
    fn default() -> Self {
        Self {
            poll_ms: 600,
            retry_idle_ms: 1500,
            composer_success_stable_ms: 2500,
            composer_confirm_success_max_ms: 5000,
            composer_confirm_retry_ms: 180_000,
            composer_stalled_retry_ms: 45_000,
            composer_stop_timeout_ms: 30_000,
            composer_revive_max: 30,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ComposerStatus {
    pub composer_id: String,
    pub found: bool,
    pub status: String,
    pub text: String,
    pub last_ai_text: String,
    pub last_ai_bubble_id: String,
    pub ai_bubble_count: u32,
    pub has_error: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RetryTask {
    // `id`, `retry_baseline_locked`, `linger_assistant_baseline` mirror the hook task
    // model; the settle-tick engine (M-B) does not read them yet — the injected hook
    // wiring (M-C) will. Kept here so the data shape stays authoritative.
    #[allow(dead_code)]
    pub id: String,
    pub composer_id: String,
    pub text: String,
    pub retry_baseline_ai_bubble_id: String,
    pub retry_baseline_ai_bubble_count: u32,
    #[allow(dead_code)]
    pub retry_baseline_locked: bool,
    pub composer_revive_streak: u32,
    #[allow(dead_code)]
    pub linger_assistant_baseline: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct SettleLoopState {
    pub stable_since_ms: Option<i64>,
    pub linger_wait_since_ms: Option<i64>,
    pub success_candidate_locked: bool,
    pub progress_since_ms: i64,
    pub progress_signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettleAction {
    Done { evidence: String },
    Again { reason: String },
    Continue { step: String, sleep_ms: u64 },
    Stopped,
}

fn norm_text(s: &str) -> String {
    s.trim().to_string()
}

pub fn is_composer_retry_success(status: &ComposerStatus) -> bool {
    if !status.found {
        return false;
    }
    let state = status.status.as_str();
    if state == "generating" || state == "applying" {
        return false;
    }
    if status.has_error {
        return false;
    }
    if !norm_text(&status.last_ai_text).is_empty() {
        return true;
    }
    let lower = state.to_lowercase();
    matches!(
        lower.as_str(),
        "completed" | "complete" | "done" | "finished" | "success" | "succeeded"
    ) || lower.contains("complete")
        || lower.contains("done")
        || lower.contains("finish")
        || lower.contains("success")
        || lower.contains("succeed")
}

pub fn is_composer_retry_waiting(status: &ComposerStatus) -> bool {
    let state = status.status.as_str();
    if state == "generating" || state == "applying" {
        return true;
    }
    if status.has_error {
        return false;
    }
    norm_text(&status.last_ai_text).is_empty()
}

pub fn is_composer_busy(status: &ComposerStatus) -> bool {
    let state = status.status.to_lowercase();
    state.contains("generating")
        || state.contains("applying")
        || state.contains("reading")
        || state.contains("running")
        || state.contains("streaming")
        || state.contains("thinking")
        || state.contains("tool")
        || state.contains("pending")
}

pub fn has_pending_composer_input(task: &RetryTask, status: &ComposerStatus) -> bool {
    if !status.found {
        return false;
    }
    if is_composer_busy(status) {
        return false;
    }
    let input_text = norm_text(&status.text);
    if input_text.is_empty() {
        return false;
    }
    let task_text = norm_text(&task.text);
    task_text.is_empty() || input_text == task_text || input_text.contains(&task_text)
}

pub fn composer_progress_signature(status: &ComposerStatus) -> String {
    format!(
        "{}|{}|{}|{}",
        norm_text(&status.status),
        norm_text(&status.last_ai_bubble_id),
        status.ai_bubble_count,
        if status.has_error { "error" } else { "ok" }
    )
}

pub fn has_new_composer_ai_bubble(task: &RetryTask, status: &ComposerStatus) -> bool {
    if !status.found {
        return false;
    }
    if norm_text(&status.composer_id) != norm_text(&task.composer_id) {
        return false;
    }
    if norm_text(&status.last_ai_text).is_empty() {
        return false;
    }
    let baseline_id = norm_text(&task.retry_baseline_ai_bubble_id);
    let current_id = norm_text(&status.last_ai_bubble_id);
    let baseline_count = task.retry_baseline_ai_bubble_count;
    let current_count = status.ai_bubble_count;
    current_count > baseline_count || (!current_id.is_empty() && current_id != baseline_id)
}

/// 一条会话是不是这个 composer 的。`sessionId` 可能带前缀（`…:<composerId>`），
/// 所以比的是最后一段。
///
/// 单独抽出来是因为**两处必须用同一个判据**：这里按它挑出该看哪条会话，而上游的
/// 窄查询（`commands::composer_evidence_state`）按它把整库先过滤成一条。判据一旦分家，
/// 取证会静默地少看几条会话——表现成任务明明答完了却一直在重试。
pub fn session_belongs_to_composer(session_id: &str, composer_id: &str) -> bool {
    let id = session_id.trim();
    let composer_id = composer_id.trim();
    if id.is_empty() || composer_id.is_empty() {
        return false;
    }
    id.rsplit(':').next().unwrap_or(id) == composer_id
}

pub fn linger_session_success_evidence(
    state: &Value,
    composer_id: &str,
    baseline: Option<u32>,
) -> Option<String> {
    let composer_id = norm_text(composer_id);
    if composer_id.is_empty() {
        return None;
    }
    let sessions = state.get("sessions").and_then(Value::as_array)?;
    let wait = state.get("waitSnapshot").unwrap_or(&Value::Null);
    // 两张表都只按会话 id 查一项，整份克隆下来纯属白拷。
    let statuses = wait
        .get("sessionRuntimeStatuses")
        .and_then(Value::as_object);
    let queue_counts = wait.get("sessionQueueCounts").and_then(Value::as_object);

    for session in sessions {
        let id = norm_text(session.get("id").and_then(Value::as_str).unwrap_or(""));
        if !session_belongs_to_composer(&id, &composer_id) {
            continue;
        }
        let runtime = statuses.and_then(|table| table.get(&id));
        let queue_count = queue_counts
            .and_then(|table| table.get(&id))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let messages = session.get("messages").and_then(Value::as_array);
        let assistant_messages = messages
            .map(|msgs| {
                msgs.iter()
                    .filter(|m| {
                        m.get("role").and_then(Value::as_str) == Some("assistant")
                            && !norm_text(m.get("body").and_then(Value::as_str).unwrap_or(""))
                                .is_empty()
                    })
                    .count() as u32
            })
            .unwrap_or(0);
        let runtime_status = runtime
            .and_then(|entry| entry.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let runtime_ok = runtime_status == "waitingUser" || queue_count > 0;
        let has_assistant = match baseline {
            None => assistant_messages > 0,
            Some(b) => assistant_messages > b,
        };
        if runtime_ok && has_assistant {
            return Some(format!(
                "lingerSession:WaitingUser:assistantMessages:{assistant_messages}:queue:{queue_count}"
            ));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub fn settle_tick(
    cfg: &RetryCfg,
    task: &mut RetryTask,
    loop_state: &mut SettleLoopState,
    status: &ComposerStatus,
    linger_evidence: Option<&str>,
    now_ms: i64,
    should_stop: bool,
    active: bool,
) -> SettleAction {
    if !active {
        return SettleAction::Stopped;
    }
    if should_stop {
        return SettleAction::Stopped;
    }
    if let Some(evidence) = linger_evidence.filter(|s| !s.is_empty()) {
        return SettleAction::Done {
            evidence: evidence.to_string(),
        };
    }

    if is_composer_busy(status) {
        task.composer_revive_streak = 0;
    }
    let signature = composer_progress_signature(status);
    if signature != loop_state.progress_signature {
        loop_state.progress_signature = signature;
        loop_state.progress_since_ms = now_ms;
    }

    let has_success_candidate =
        has_new_composer_ai_bubble(task, status) && is_composer_retry_success(status);

    if has_success_candidate {
        if loop_state.stable_since_ms.is_none() {
            loop_state.stable_since_ms = Some(now_ms);
        }
    } else if !loop_state.success_candidate_locked {
        loop_state.stable_since_ms = None;
        loop_state.linger_wait_since_ms = None;
    }

    if has_success_candidate || loop_state.success_candidate_locked {
        let stable_enough = loop_state.success_candidate_locked
            || loop_state
                .stable_since_ms
                .map(|since| now_ms - since >= cfg.composer_success_stable_ms as i64)
                .unwrap_or(false);
        if !stable_enough {
            return SettleAction::Continue {
                step: "confirm_success".into(),
                sleep_ms: 500,
            };
        }
        loop_state.success_candidate_locked = true;
        if loop_state.linger_wait_since_ms.is_none() {
            loop_state.linger_wait_since_ms = Some(now_ms);
        }
        let waited = now_ms - loop_state.linger_wait_since_ms.unwrap_or(now_ms);
        if waited >= cfg.composer_confirm_retry_ms as i64 {
            return SettleAction::Again {
                reason: "linger_waiting_user_timeout_keep_retrying".into(),
            };
        }
        return SettleAction::Continue {
            step: "confirm_success".into(),
            sleep_ms: 500,
        };
    }

    if status.has_error {
        return SettleAction::Again {
            reason: "composer_error".into(),
        };
    }

    if has_pending_composer_input(task, status) {
        return SettleAction::Continue {
            step: "pending_input_resubmit".into(),
            sleep_ms: cfg.retry_idle_ms,
        };
    }

    if !is_composer_busy(status) {
        task.composer_revive_streak += 1;
        let streak = task.composer_revive_streak;
        if streak >= cfg.composer_revive_max {
            task.composer_revive_streak = 0;
            return SettleAction::Again {
                reason: format!("composer_revive_limit_keep_retrying:{streak}"),
            };
        }
        return SettleAction::Again {
            reason: if status.found {
                format!("composer_not_running_retry:revive#{streak}")
            } else {
                format!("composer_status_missing_retry:revive#{streak}")
            },
        };
    }

    if is_composer_busy(status)
        && now_ms - loop_state.progress_since_ms >= cfg.composer_stalled_retry_ms as i64
    {
        return SettleAction::Again {
            reason: format!("composer_stalled_retry:{}", status.status),
        };
    }

    let sleep_ms = if is_composer_retry_waiting(status) {
        1500
    } else {
        cfg.retry_idle_ms
    };
    SettleAction::Continue {
        step: if status.found {
            "retry_waiting".into()
        } else {
            "composer_status_missing".into()
        },
        sleep_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(busy: &str, ai: &str, count: u32) -> ComposerStatus {
        ComposerStatus {
            composer_id: "c1".into(),
            found: true,
            status: busy.into(),
            last_ai_text: ai.into(),
            ai_bubble_count: count,
            ..Default::default()
        }
    }

    fn task_with_baseline(count: u32) -> RetryTask {
        RetryTask {
            id: "t1".into(),
            composer_id: "c1".into(),
            text: "hello".into(),
            retry_baseline_ai_bubble_count: count,
            retry_baseline_locked: true,
            ..Default::default()
        }
    }

    #[test]
    fn busy_and_success_predicates() {
        assert!(is_composer_busy(&status("generating", "", 0)));
        assert!(!is_composer_retry_success(&status("generating", "hi", 1)));
        assert!(is_composer_retry_success(&status("", "hello", 1)));
        assert!(is_composer_retry_waiting(&status("generating", "", 0)));
    }

    #[test]
    fn new_ai_bubble_requires_text_and_count_increase() {
        let task = task_with_baseline(1);
        assert!(!has_new_composer_ai_bubble(&task, &status("", "", 1)));
        assert!(has_new_composer_ai_bubble(&task, &status("", "answer", 2)));
    }

    #[test]
    fn linger_evidence_requires_waiting_user_and_assistant_growth() {
        let state = json!({
            "sessions": [{
                "id": "win:c1",
                "messages": [
                    {"role":"assistant","body":"wait"},
                    {"role":"assistant","body":"reply"}
                ]
            }],
            "waitSnapshot": {
                "sessionRuntimeStatuses": { "win:c1": { "status": "waitingUser" } },
                "sessionQueueCounts": { "win:c1": 0 }
            }
        });
        assert!(linger_session_success_evidence(&state, "c1", Some(0)).is_some());
        assert!(linger_session_success_evidence(&state, "c1", Some(2)).is_none());
    }

    #[test]
    fn latched_candidate_does_not_done_without_waiting_user() {
        let cfg = RetryCfg::default();
        let mut task = task_with_baseline(0);
        let mut loop_state = SettleLoopState {
            progress_since_ms: 0,
            ..Default::default()
        };
        let st = status("", "partial", 1);
        let mut now = 0i64;
        for _ in 0..10 {
            now += 600;
            match settle_tick(
                &cfg,
                &mut task,
                &mut loop_state,
                &st,
                None,
                now,
                false,
                true,
            ) {
                SettleAction::Done { .. } => panic!("must not degrade to done without evidence"),
                SettleAction::Again { .. } | SettleAction::Continue { .. } => {}
                SettleAction::Stopped => panic!("unexpected stop"),
            }
        }
        assert!(loop_state.success_candidate_locked || loop_state.stable_since_ms.is_some());
    }

    #[test]
    fn primary_evidence_yields_done_immediately() {
        let cfg = RetryCfg::default();
        let mut task = task_with_baseline(0);
        let mut loop_state = SettleLoopState::default();
        let st = status("generating", "", 0);
        let action = settle_tick(
            &cfg,
            &mut task,
            &mut loop_state,
            &st,
            Some("lingerSession:WaitingUser:assistantMessages:1:queue:0"),
            1000,
            false,
            true,
        );
        assert_eq!(
            action,
            SettleAction::Done {
                evidence: "lingerSession:WaitingUser:assistantMessages:1:queue:0".into()
            }
        );
    }

    #[test]
    fn stalled_busy_triggers_again() {
        let cfg = RetryCfg::default();
        let mut task = task_with_baseline(0);
        let mut loop_state = SettleLoopState {
            progress_since_ms: 0,
            progress_signature: composer_progress_signature(&status("generating", "", 0)),
            ..Default::default()
        };
        let st = status("generating", "", 0);
        let action = settle_tick(
            &cfg,
            &mut task,
            &mut loop_state,
            &st,
            None,
            cfg.composer_stalled_retry_ms as i64 + 1,
            false,
            true,
        );
        assert!(matches!(action, SettleAction::Again { .. }));
    }
}
