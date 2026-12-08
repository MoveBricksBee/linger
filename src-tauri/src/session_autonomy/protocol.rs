//! Versioned checkpoint contract. Identity is supplied by the native adapter,
//! never copied from model-supplied executionReport fields.
use super::*;
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportStatus {
    Continue,
    NeedsInput,
    ProposedComplete,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionReport {
    pub protocol_version: u32,
    pub report_id: String,
    pub goal_id: String,
    pub requirement_revision: u64,
    pub generation: u64,
    pub step_id: String,
    pub status: ReportStatus,
    pub summary: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance_plan: Option<AcceptancePlan>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeIdentity {
    pub account_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub tool_call_id: String,
}
impl ExecutionReport {
    pub fn validate(&self, goal: &Goal, native: &NativeIdentity) -> Result<()> {
        for value in [
            &self.report_id,
            &self.goal_id,
            &self.step_id,
            &native.turn_id,
            &native.tool_call_id,
        ] {
            valid(value)?;
        }
        if !matches!(self.protocol_version,1|2) || (self.protocol_version==1 && self.acceptance_plan.is_some()) {
            return Err("autonomy_protocol_unsupported".into());
        }
        if let Some(plan)=&self.acceptance_plan {
            if self.status!=ReportStatus::ProposedComplete {return Err("autonomy_acceptance_requires_finalize".into());}
            plan.validate()?;
        }
        if self.goal_id != goal.id
            || self.requirement_revision != goal.requirement_revision
            || self.generation != goal.generation
            || native.account_id != goal.account_id
            || native.thread_id != goal.thread_id
        {
            return Err("autonomy_report_identity_mismatch".into());
        }
        if goal.mode != Mode::Unattended || goal.phase.terminal() {
            return Err("autonomy_report_inactive".into());
        }
        if self.summary.trim().is_empty()
            || self.summary.len() > 8000
            || self.evidence.len() > 64
            || self
                .evidence
                .iter()
                .any(|e| e.trim().is_empty() || e.len() > 2000 || e.chars().any(char::is_control))
        {
            return Err("autonomy_invalid_report".into());
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlDirective {
    Continue,
    Finalize,
    Pause,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ControlResponse {
    pub protocol_version: u32,
    pub kind: String,
    pub goal_id: String,
    pub requirement_revision: u64,
    pub generation: u64,
    pub directive: ControlDirective,
    pub text: String,
}
impl ControlResponse {
    pub fn new(goal: &Goal, directive: ControlDirective, text: String) -> Self {
        Self {
            protocol_version: 1,
            kind: "controller".into(),
            goal_id: goal.id.clone(),
            requirement_revision: goal.requirement_revision,
            generation: goal.generation,
            directive,
            text,
        }
    }
}

/// Causal receipt from an actual MCP tool result, never an assistant summary.
pub fn control_receipt(
    history: &serde_json::Value,
    report: &ExecutionReport,
    expected: &ControlResponse,
) -> Option<(String, String)> {
    let args = serde_json::to_value(report).ok()?;
    let control = serde_json::to_value(expected).ok()?;
    for turn in history["turns"].as_array().into_iter().flatten() {
        for item in turn["items"].as_array().into_iter().flatten() {
            if item["type"] != "mcpToolCall"
                || item["server"] != "linger"
                || item["status"] != "completed"
                || !item["tool"]
                    .as_str()
                    .is_some_and(|t| t.ends_with("wait_for_user_input"))
            {
                continue;
            }
            let input = if item["arguments"].is_string() {
                serde_json::from_str(item["arguments"].as_str()?).ok()?
            } else {
                item["arguments"].clone()
            };
            if input["executionReport"] != args {
                continue;
            }
            let structured = &item["result"]["structuredContent"];
            let direct = structured["kind"] == "controller" && structured["controller"] == control;
            let text=item["result"]["content"].as_array().into_iter().flatten().filter_map(|c|c["text"].as_str()).any(|text|{
            text.strip_prefix("[linger controller] This is an execution controller directive, not a new user request.\n").and_then(|s|serde_json::from_str::<serde_json::Value>(s).ok()).is_some_and(|v|v==control)
        });
            if direct || text {
                return Some((turn["id"].as_str()?.into(), item["id"].as_str()?.into()));
            }
        }
    }
    None
}
