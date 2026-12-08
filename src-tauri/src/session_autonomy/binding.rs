use super::*;
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArtifactRef {
    pub label: String,
    pub sha256: String,
    pub relative_path: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckSpec {
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub node_guard: Option<NodeTestGuard>,
    pub name: String,
    pub argv: Vec<String>,
    #[serde(default)]
    pub executable_sha256: Option<String>,
    pub timeout_ms: u64,
    pub protected_inputs: Vec<ArtifactRef>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct NodeTestGuard {
    pub runner_path:String,
    pub runner_sha256:String,
    pub test_file:String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Binding {
    pub session_id: String,
    pub workspace: String,
    pub permissions: serde_json::Value,
    #[serde(default)]
    pub model_options: serde_json::Value,
    #[serde(default)]
    pub original_transport: String,
    #[serde(default)]
    pub shared_resources: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    pub checks: Vec<CheckSpec>,
    pub artifacts: Vec<ArtifactRef>,
}
impl Binding {
    pub fn validate(&self) -> Result<()> {
        valid(&self.session_id)?;
        validate_output_paths(&self.outputs)?;
        if !std::path::Path::new(&self.workspace).is_absolute()
            || !std::path::Path::new(&self.workspace).is_dir()
        {
            return Err("autonomy_invalid_workspace".into());
        }
        if self.shared_resources.len() > 128 {
            return Err("autonomy_too_many_resources".into());
        }
        for key in &self.shared_resources {
            super::Resource::named(&format!("project-shared:{key}"))?;
        }
        if self.checks.len() > 32 || self.artifacts.len() > 128 {
            return Err("autonomy_too_many_inputs".into());
        }
        for check in &self.checks {
            if let Some(guard)=&check.node_guard {
                if !std::path::Path::new(&guard.runner_path).is_absolute() || guard.runner_sha256.len()!=64 || !guard.runner_sha256.bytes().all(|b|b.is_ascii_hexdigit()) || !check.protected_inputs.iter().any(|p|p.relative_path==guard.test_file) {return Err("autonomy_invalid_node_guard".into());}
                validate_output_paths(std::slice::from_ref(&guard.test_file))?;
            }
            valid(&check.name)?;
            if check.argv.is_empty()
                || check.argv.len() > 128
                || check
                    .argv
                    .iter()
                    .any(|arg| arg.contains('\0') || arg.len() > 32_768)
                || check.argv[0].trim().is_empty()
                || !(1..=600_000).contains(&check.timeout_ms)
                || check.protected_inputs.is_empty()
            {
                return Err("autonomy_invalid_check".into());
            }
        }
        for artifact in self
            .artifacts
            .iter()
            .chain(self.checks.iter().flat_map(|c| c.protected_inputs.iter()))
        {
            if artifact.sha256.len() != 64
                || !artifact.sha256.chars().all(|c| c.is_ascii_hexdigit())
                || artifact.relative_path.is_empty()
                || std::path::Path::new(&artifact.relative_path).is_absolute()
                || std::path::Path::new(&artifact.relative_path)
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                return Err("autonomy_invalid_artifact".into());
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct ExecutionState {
    pub thread_start_requested: bool,
    pub wait_for_manual_turn: bool,
    pub manual_preparation: String,
    pub manual_preparation_revision: u64,
    pub repair_reason: String,
    pub result_revision: u64,
    pub result_turn_id: String,
    pub result_message_id: String,
    pub result_summary: String,
    pub result_links: Vec<String>,
    pub result_paths: Vec<String>,
    pub quota_status: String,
    pub host_failure: String,
    pub next_wake_at_ms: i64,
    pub generation_seen: u64,
    pub stop_requested: bool,
    pub pause_after_quiesce: bool,
    pub attention_after_quiesce: bool,
    pub attention_reason: String,
    pub unresolved_since_ms: i64,
    pub manual_takeover: bool,
    pub last_accounted_at_ms: i64,
    pub last_dispatch_at_ms: i64,
    pub missing_report_prompts: u32,
    pub accepted_artifact_hash: String,
    pub observed_sequence: u64,
    pub native_owner_generation: String,
    pub native_active: bool,
    pub quota_attempt: u32,
    pub recovered_failure_turn: String,
    pub queue_ticket: u64,
    pub queue_generation: u64,
    pub last_progress_signature: String,
    pub verification_directory: String,
    pub message: String,
    pub notified_signature: String,
    pub bootstrap_sent: bool,
    pub finalize_sent: bool,
    pub finalize_delivery_id: String,
    pub last_turn_id: String,
    pub last_progress_at_ms: i64,
    pub last_report_id: String,
    pub step_id: String,
    pub same_step_streak: u32,
    pub baseline_hash: String,
    pub permission_checked: bool,
    pub owner_token: String,
    pub verification_result: serde_json::Value,
    pub verification_logs: Vec<String>,
}

impl ExecutionState {
    pub(crate) fn has_stale_verification_claim(&self) -> bool {
        self.verification_result["status"] == "stale"
            && !self.verification_directory.is_empty()
            && !self.owner_token.is_empty()
            && !self.native_active
            && !self.manual_takeover
            && !self.stop_requested
    }
}
