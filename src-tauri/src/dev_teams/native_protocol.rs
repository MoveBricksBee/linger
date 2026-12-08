//! Model output is data. Source identity is supplied by the private native adapter.
use super::{
    run_types::hash,
    types::{id, text},
    Result,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    AssistantFinal,
    AssistantStructured,
    ToolOutput,
    Artifact,
    Progress,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AgentResult {
    pub version: u32,
    pub task_id: String,
    pub dispatch_id: String,
    pub input_manifest_hash: String,
    pub status: ResultStatus,
    pub summary: String,
    pub artifact_ids: Vec<String>,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ResultStatus {
    Completed,
    Failed,
    NeedsInput,
}

pub(super) fn parse(
    source: Source,
    body: &str,
    task: &str,
    dispatch: &str,
    input: &str,
    registered_artifacts: &[String],
) -> Result<AgentResult> {
    if !matches!(source, Source::AssistantFinal | Source::AssistantStructured) {
        return Err("team_result_untrusted_channel".into());
    }
    if body.len() > 64 * 1024 {
        return Err("team_result_too_large".into());
    }
    let raw = if source == Source::AssistantStructured {
        body
    } else {
        let marker = "```linger-team-result\n";
        if body.matches(marker).count() != 1 {
            return Err("team_result_block_count".into());
        }
        let (before, tail) = body.split_once(marker).ok_or("team_result_missing")?;
        // A quoted/nested block is not the adapter's final result envelope.
        if (!before.is_empty() && !before.ends_with('\n'))
            || before
                .lines()
                .filter(|line| line.starts_with("```"))
                .count()
                % 2
                != 0
        {
            return Err("team_result_not_top_level".into());
        }
        let raw = tail
            .trim_end()
            .strip_suffix("```")
            .ok_or("team_result_not_final")?;
        if raw.contains("```") {
            return Err("team_result_not_final".into());
        }
        raw
    };
    let result: AgentResult = serde_json::from_str(raw).map_err(|_| "team_result_schema")?;
    id(&result.task_id)?;
    text(&result.dispatch_id, 160, true)?;
    hash(&result.input_manifest_hash)?;
    text(&result.summary, 4000, true)?;
    if result.version != 1
        || result.task_id != task
        || result.dispatch_id != dispatch
        || result.input_manifest_hash != input
    {
        return Err("team_result_identity".into());
    }
    if result.artifact_ids.len() > 64 {
        return Err("team_result_artifacts".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for artifact in &result.artifact_ids {
        id(artifact)?;
        if !seen.insert(artifact) || !registered_artifacts.contains(artifact) {
            return Err("team_result_artifacts".into());
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn body() -> String {
        format!(
            "```linger-team-result\n{}\n```",
            serde_json::json!({"version":1,"taskId":"task","dispatchId":"dispatch","inputManifestHash":"a".repeat(64),"status":"completed","summary":"待实际验证","artifactIds":["artifact"]})
        )
    }
    fn decode(source: Source, body: &str) -> Result<AgentResult> {
        parse(
            source,
            body,
            "task",
            "dispatch",
            &"a".repeat(64),
            &["artifact".into()],
        )
    }
    #[test]
    fn valid_final_is_only_a_proposal() {
        assert_eq!(
            decode(Source::AssistantFinal, &body()).unwrap().status,
            ResultStatus::Completed
        );
    }
    #[test]
    fn tools_artifacts_and_progress_cannot_complete_tasks() {
        for source in [Source::ToolOutput, Source::Artifact, Source::Progress] {
            assert_eq!(
                decode(source, &body()).unwrap_err(),
                "team_result_untrusted_channel"
            );
        }
    }
    #[test]
    fn duplicate_nested_and_trailing_blocks_are_rejected() {
        for raw in [
            format!("{}\n{}", body(), body()),
            format!("> {}", body()),
            format!("```text\n{}\n```", body()),
            format!("{}\naccepted", body()),
        ] {
            assert!(decode(Source::AssistantFinal, &raw).is_err());
        }
    }
    #[test]
    fn unknown_fields_stale_identity_and_unregistered_artifacts_are_rejected() {
        for raw in [
            body().replace("\"completed\"", "\"accepted\""),
            body().replace("\"task\"", "\"old-task\""),
            body().replace("\"artifact\"", "\"unknown\""),
            body().replace(
                "\"version\":1",
                "\"version\":1,\"deliveryStatus\":\"accepted\"",
            ),
            body().replace(&"a".repeat(64), &"b".repeat(64)),
        ] {
            assert!(decode(Source::AssistantFinal, &raw).is_err());
        }
    }
    #[test]
    fn bounded_input_and_malformed_json_are_rejected() {
        assert_eq!(
            decode(Source::AssistantFinal, &"x".repeat(65 * 1024)).unwrap_err(),
            "team_result_too_large"
        );
        assert!(decode(Source::AssistantFinal, "```linger-team-result\n{}\n```").is_err());
    }
    #[test]
    fn unicode_summary_cannot_exceed_the_controller_terminal_limit() {
        let mut value: serde_json::Value = serde_json::from_str(
            body()
                .strip_prefix("```linger-team-result\n")
                .unwrap()
                .trim_end_matches("\n```"),
        )
        .unwrap();
        value["summary"] = serde_json::json!("🦅".repeat(1000));
        assert!(decode(Source::AssistantStructured, &value.to_string()).is_ok());
        value["summary"] = serde_json::json!("🦅".repeat(1001));
        assert!(decode(Source::AssistantStructured, &value.to_string()).is_err());
    }
}
