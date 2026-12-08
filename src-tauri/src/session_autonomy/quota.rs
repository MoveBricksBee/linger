use serde::{Deserialize, Serialize};
use serde_json::Value;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuotaDecision {
    Allowed,
    Wait { next_at_ms: i64, reason: String },
    Unknown(String),
    AccountMismatch,
}
pub fn evaluate_quota(value: &Value, account: &str, bucket: &str, now: i64) -> QuotaDecision {
    if value["accountId"].as_str() != Some(account) {
        return QuotaDecision::AccountMismatch;
    }
    let updated = value["updatedAt"].as_i64().unwrap_or(0);
    if !value["error"].is_null() || updated <= 0 || now < updated || now - updated > 30_000 {
        return QuotaDecision::Unknown("quota_not_fresh".into());
    }
    let raw = value["rawLimits"].get(bucket);
    if raw.is_none() && bucket != "codex" {
        return QuotaDecision::Unknown("quota_bucket_unmapped".into());
    }
    let source = raw.unwrap_or(value);
    let mut observed = 0;
    let mut blocked = false;
    let mut reset = 0i64;
    for key in ["primary", "secondary"] {
        let window = &source[key];
        if !window.is_object() {
            continue;
        }
        let used = window["usedPercent"].as_f64();
        if let Some(used) = used.filter(|v| v.is_finite() && *v >= 0.0) {
            observed += 1;
            if used >= 100.0 {
                blocked = true;
                if let Some(next) = window["resetsAt"]
                    .as_i64()
                    .and_then(|n| n.checked_mul(1000))
                    .filter(|v| *v > now)
                {
                    reset = reset.max(next);
                }
            }
        } else {
            return QuotaDecision::Unknown("quota_window_unknown".into());
        }
    }
    if observed == 0 {
        return QuotaDecision::Unknown("quota_windows_missing".into());
    }
    let reason = raw
        .map(|r| &r["rateLimitReachedType"])
        .unwrap_or(&value["limitReason"]);
    if blocked || (!reason.is_null() && reason != false && reason != "") {
        return QuotaDecision::Wait {
            next_at_ms: if reset > now {
                reset
            } else {
                now.saturating_add(60_000)
            },
            reason: "usage_limit".into(),
        };
    }
    QuotaDecision::Allowed
}
pub fn retry_delay_ms(attempt: u32, retry_after: Option<u64>, jitter: u64) -> u64 {
    if let Some(delay) = retry_after {
        return delay.max(1000);
    }
    let base = [15_000, 30_000, 60_000, 120_000, 240_000, 300_000][attempt.min(5) as usize];
    (base + jitter % (base / 10 + 1)).min(300_000)
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryGate {
    pub goal_id: String,
    pub generation: u64,
    pub turn_id: String,
    pub opened: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryEvidence {
    NewThinking,
    NewText,
    NewTool,
    Accepted,
    History,
    KeepAlive,
}
impl RecoveryGate {
    pub fn begin(&mut self, goal: &str, generation: u64, turn: &str) {
        self.goal_id = goal.into();
        self.generation = generation;
        self.turn_id = turn.into();
        self.opened = false;
    }
    pub fn observe(
        &mut self,
        goal: &str,
        generation: u64,
        turn: &str,
        evidence: RecoveryEvidence,
    ) -> bool {
        if self.goal_id == goal
            && self.generation == generation
            && !self.turn_id.is_empty()
            && self.turn_id == turn
            && matches!(
                evidence,
                RecoveryEvidence::NewThinking
                    | RecoveryEvidence::NewText
                    | RecoveryEvidence::NewTool
            )
        {
            self.opened = true;
        }
        self.opened
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// The generic Codex bucket is insufficient if another model bucket is blocked
/// and the server supplied no binding from the selected model to its limit ID.
pub fn evaluate_account_quota(value: &Value, account: &str, now: i64) -> QuotaDecision {
    let general = evaluate_quota(value, account, "codex", now);
    if general != QuotaDecision::Allowed {
        return general;
    }
    if let Some(all) = value["rawLimits"].as_object() {
        for key in all.keys().filter(|k| k.as_str() != "codex") {
            match evaluate_quota(value, account, key, now) {
                QuotaDecision::Allowed => {}
                // A known exhausted bucket can clear without user intervention.
                // Every dispatch will check all buckets again after the reset.
                wait @ QuotaDecision::Wait { .. } => return wait,
                _ => return QuotaDecision::Unknown("quota_model_bucket_requires_mapping".into()),
            }
        }
    }
    QuotaDecision::Allowed
}

pub fn retryable_host_error(error: &str) -> bool {
    let e = error.to_lowercase();
    if [
        "permission",
        "权限",
        "account",
        "账号",
        "账户",
        "未登录",
        "authentication",
        "quota_model_bucket",
        "autonomy_invalid",
    ]
    .iter()
    .any(|s| e.contains(s))
    {
        return false;
    }
    [
        "连接",
        "网络",
        "超时",
        "断开",
        "timeout",
        "timed out",
        "connection",
        "disconnected",
        "network",
        "broken pipe",
        "unexpected eof",
        "delivery_unknown",
        "进程组尚未",
    ]
    .iter()
    .any(|s| e.contains(s))
}

/// Only SDK error discriminants are trusted; assistant/error prose cannot classify a limit.
pub fn retryable_native_failure(error: &Value) -> bool {
    let info = &error["codexErrorInfo"];
    if matches!(
        info.as_str(),
        Some(
            "usageLimitExceeded"
                | "UsageLimitExceeded"
                | "rateLimitExceeded"
                | "serverOverloaded"
                | "flexUnavailable"
        )
    ) {
        return true;
    }
    if let Some(map) = info.as_object() {
        for (kind, details) in map {
            if !matches!(
                kind.as_str(),
                "httpConnectionFailed"
                    | "responseStreamConnectionFailed"
                    | "responseStreamDisconnected"
                    | "responseTooManyFailedAttempts"
            ) {
                continue;
            }
            let status = details["httpStatusCode"].as_u64();
            if status.is_none() || status.is_some_and(|s| s == 429 || (500..=599).contains(&s)) {
                return true;
            }
        }
    }
    false
}

/// Wall time is used only to conservatively bridge a restart; negative clock
/// adjustments must never wrap into an unsigned budget charge.
pub fn restart_elapsed_ms(now: i64, last: i64) -> u64 {
    now.saturating_sub(last).max(0) as u64
}
