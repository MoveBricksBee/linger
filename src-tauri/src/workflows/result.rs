use serde::{Deserialize, Serialize};

use super::{types::Role, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputStatus {
    Completed,
    NeedsInput,
    Failed,
    RetryEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Passed,
    ChangesRequested,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Severity {
    P0,
    P1,
    P2,
    P3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Finding {
    pub severity: Severity,
    pub file: String,
    pub line: Option<u32>,
    pub description: String,
    pub impact: String,
    pub suggestion: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    pub verdict: Verdict,
    pub findings: Vec<Finding>,
}

impl Review {
    pub fn effective_verdict(&self) -> Verdict {
        if self.verdict == Verdict::Blocked {
            return Verdict::Blocked;
        }
        if self.verdict == Verdict::ChangesRequested
            || self.findings.iter().any(|f| f.severity != Severity::P3)
        {
            Verdict::ChangesRequested
        } else {
            Verdict::Passed
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkflowResult {
    pub version: u32,
    pub dispatch_id: String,
    pub status: OutputStatus,
    pub summary: String,
    #[serde(default)]
    pub review: Option<Review>,
}

fn result_block_start(body: &str) -> Result<(&str, &str)> {
    let mut start = None;
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let next = offset + line.len();
        if line.trim_end_matches([' ', '\t', '\r', '\n']) == "```linger-workflow-result"
            && start.replace((offset, next)).is_some()
        {
            return Err("result_requires_one_trailing_block".into());
        }
        offset = next;
    }
    let (answer_end, raw_start) = start.ok_or("result_requires_one_trailing_block")?;
    Ok((&body[..answer_end], &body[raw_start..]))
}

/// Read ownership from a complete JSON object before checking the footer's format.
pub(super) fn candidate_dispatch_id(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DispatchIdentity {
        dispatch_id: String,
    }
    let (_, tail) = result_block_start(body).ok()?;
    let tail = tail.trim_start();
    if !tail.starts_with('{') {
        return None;
    }
    let identity = serde_json::Deserializer::from_str(tail)
        .into_iter::<DispatchIdentity>()
        .next()?
        .ok()?;
    (!identity.dispatch_id.is_empty()).then_some(identity.dispatch_id)
}

pub(crate) fn trailing_result_block(body: &str) -> Result<(&str, &str)> {
    let (answer, tail) = result_block_start(body)?;
    let mut offset = 0;
    for line in tail.split_inclusive('\n') {
        let next = offset + line.len();
        if line.trim_end_matches([' ', '\t', '\r', '\n']) == "```" {
            if !tail[next..].trim().is_empty() {
                return Err("result_block_must_be_last".into());
            }
            return Ok((answer, &tail[..offset]));
        }
        offset = next;
    }
    Err("result_block_unclosed".into())
}

/// Render the public part of a workflow reply, even during an incomplete stream.
pub(super) fn conversation_reply<'a>(body: &'a str, dispatch: &str) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    if let Ok((answer, raw)) = trailing_result_block(body) {
        let answer = answer.trim();
        if !answer.is_empty() {
            return Cow::Borrowed(answer);
        }
        if let Ok(result) = serde_json::from_str::<WorkflowResult>(raw) {
            if result.version == 1 && result.dispatch_id == dispatch {
                return Cow::Owned(result.summary.trim().to_owned());
            }
        }
    }
    let mut length = 0;
    for line in body.split_inclusive('\n') {
        if line.trim_end() == "```linger-workflow-result" {
            return Cow::Borrowed(body[..length].trim());
        }
        length += line.len();
    }
    Cow::Borrowed(body.trim())
}

/// Require one trailing result block. Never infer success from prose or UI.
pub fn parse(body: &str, dispatch_id: &str, role: Role) -> Result<WorkflowResult> {
    let (_, raw) = trailing_result_block(body)?;
    let result: WorkflowResult =
        serde_json::from_str(raw.trim()).map_err(|e| format!("invalid_result:{e}"))?;
    if result.version != 1 || result.dispatch_id != dispatch_id || result.summary.trim().is_empty()
    {
        return Err("result_identity_or_summary_invalid".into());
    }
    if result.status == OutputStatus::Completed && role == Role::Review && result.review.is_none() {
        return Err("review_verdict_missing".into());
    }
    if role != Role::Review && result.review.is_some() {
        return Err("unexpected_review_result".into());
    }
    if result.status == OutputStatus::RetryEvidence && (role != Role::Review || result.review.is_some()) {
        return Err("invalid_review_evidence_retry".into());
    }
    if let Some(review) = &result.review {
        if review.findings.iter().any(|f| {
            f.file.trim().is_empty()
                || f.line == Some(0)
                || f.description.trim().is_empty()
                || f.impact.trim().is_empty()
                || f.suggestion.trim().is_empty()
        }) {
            return Err("invalid_review_finding".into());
        }
    }
    Ok(result)
}
