use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{
    result::conversation_reply,
    types::{AttemptStatus, WorkflowRun},
    Result,
};
use crate::{session_list::WorkflowSessions, store::Store};

pub(super) fn read(store: &Store, run: &WorkflowRun, account: Option<&str>) -> Result<Value> {
    let live_replies = store.read(|data| {
        let sessions = WorkflowSessions::new(&data.sessions, account);
        let ids = run.sessions.values().chain(run.attempts.iter().map(|attempt| &attempt.session_id))
            .chain(run.created_sessions.iter().flatten());
        if !ids.map(String::as_str).all(|id| sessions.may_read(id)) {
            return Err("workflow_conversation_unavailable".into());
        }

        let replies = run.attempts.iter().filter(|attempt| attempt.artifact_id.is_none() && attempt.status != AttemptStatus::Queued)
            .filter_map(|attempt| {
                let session = sessions.live(&attempt.session_id)
                    .filter(|session| !crate::platforms::chatgpt_lifecycle::deleted(session))?;
                let (message, _) = session.messages_with_dispatch(0)
                    .filter(|(message, dispatch)| *dispatch == Some(attempt.dispatch_id.as_str())
                        && !message.body.trim().is_empty())
                    .last()?;
                Some((attempt.dispatch_id.as_str(), message.body.clone()))
            }).collect::<BTreeMap<_, _>>();
        Ok::<_, String>(replies)
    })?;

    let artifacts: BTreeMap<_, _> = run.artifacts.iter().map(|artifact| (artifact.id.as_str(), artifact)).collect();
    let mut rounds = vec![0; run.definition.steps.len()];
    let mut previous_step = 0;
    let mut messages = vec![json!({
        "id": run.id, "role": "user", "body": run.requirement,
    })];
    let mut current_reply_id = None;
    for attempt in &run.attempts {
        let Some(step) = run.definition.steps.get(attempt.step_index) else { continue };
        if attempt.step_index < previous_step {
            // The repair and every revisited step through its review share a round.
            let revisited = &mut rounds[attempt.step_index..=previous_step];
            let round = revisited.iter().copied().max().unwrap_or(0) + 1;
            revisited.fill(round);
        }
        previous_step = attempt.step_index;
        let round = rounds[attempt.step_index];
        // A format-only retry updates the same visible reply.
        if attempt.format_corrections == 0 || current_reply_id.is_none() {
            current_reply_id = Some(attempt.dispatch_id.as_str());
        }
        let body = attempt.artifact_id.as_deref().and_then(|id| artifacts.get(id))
            .filter(|artifact| artifact.dispatch_id == attempt.dispatch_id)
            .map(|artifact| artifact.body.as_str())
            .or_else(|| live_replies.get(attempt.dispatch_id.as_str()).map(String::as_str));
        let Some(body) = body.map(|body| conversation_reply(body, &attempt.dispatch_id))
            .filter(|body| !body.is_empty()) else { continue };
        let stage = if round == 0 { step.name.clone() } else {
            format!("{} · 第 {} 轮返工", step.name, round)
        };
        let reply = json!({"id":current_reply_id,"role":"assistant","stage":stage,"body":body});
        if messages.last().is_some_and(|previous| previous["id"] == reply["id"]) {
            *messages.last_mut().unwrap() = reply;
        } else {
            messages.push(reply);
        }
    }
    Ok(json!({"runId":run.id,"revision":run.revision,"messages":messages}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::{
        engine,
        repository::Repository,
        types::{Artifact, WorkflowDefinition},
    };

    #[test]
    fn conversation_reads_dispatch_replies_and_keeps_history_in_run_order() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-workflow-conversation"));
        let store = Store::load(dir.clone());
        let repo = Repository::memory();
        let definition: WorkflowDefinition = serde_json::from_value(json!({
            "schemaVersion":1,"id":"text-flow","revision":0,"name":"Workflow",
            "steps":[
                {"id":"plan","name":"计划","role":"plan","instruction":"Plan","target":{"engine":"chatgpt","sessionId":"chatgpt-shared"}},
                {"id":"text","name":"文本","role":"text","instruction":"Write","target":{"engine":"claude","sessionId":"claude-shared"}}
            ]
        })).unwrap();
        let mut run = engine::start_in_client(&repo, definition, "原始任务".into(), None, Some("grok".into()),
            BTreeMap::from([("plan".into(), "chatgpt-shared".into()), ("text".into(), "claude-shared".into())]),
            None, None, 100, None).unwrap();
        assert_eq!(repo.run(&run.id).unwrap().list_engine.as_deref(), Some("grok"));
        let first = run.attempts[0].clone();
        run.attempts[0].artifact_id = Some("artifact-plan".into());
        run.artifacts.push(Artifact {
            id: "artifact-plan".into(),
            step_id: "plan".into(),
            dispatch_id: first.dispatch_id.clone(),
            body: format!("```linger-workflow-result\n{}\n```", json!({
                "version":1,"dispatchId":first.dispatch_id,"status":"completed","summary":"已写好计划",
            })),
            sha256: String::new(),
            code_snapshot_id: None,
        });
        let text = super::super::types::StepAttempt {
            dispatch_id: "text-turn".into(), step_index: 1, session_id: "claude-shared".into(),
            status: AttemptStatus::Running, ..first.clone()
        };
        run.attempts.push(text);

        let add = |session: &str, role: &str, body: &str, dispatch: Option<&str>| {
            store.op_append_message_with(session, role.into(), body.into(), true, |row| {
                if let Some(dispatch) = dispatch {
                    row.messages.last_mut().unwrap().extra.insert("workflowDispatchId".into(), json!(dispatch));
                }
            }).unwrap()
        };
        add("claude-shared", "user", "另一任务", Some("another-run-turn"));
        add("claude-shared", "assistant", "另一任务的回复", None);
        add("claude-shared", "user", "工作流投递原文", Some("text-turn"));
        add("claude-shared", "assistant", "本次文本回复\n```linger-workflow-result\n{", None);
        add("claude-shared", "user", "私人消息", None);
        add("claude-shared", "assistant", "私人回复", None);
        store.op_rekey_session("claude-shared", "claude-rekeyed").unwrap();

        let repair = super::super::types::StepAttempt {
            dispatch_id: "repair-turn".into(), status: AttemptStatus::Running, ..first.clone()
        };
        run.attempts.push(repair);
        add("chatgpt-shared", "user", "修订要求", Some("repair-turn"));
        add("chatgpt-shared", "assistant", "修订后的计划", None);
        let snapshot = read(&store, &run, None).unwrap();
        assert_eq!(snapshot["messages"], json!([
            {"id":run.id,"role":"user","body":"原始任务"},
            {"id":first.dispatch_id,"role":"assistant","stage":"计划","body":"已写好计划"},
            {"id":"text-turn","role":"assistant","stage":"文本","body":"本次文本回复"},
            {"id":"repair-turn","role":"assistant","stage":"计划 · 第 1 轮返工","body":"修订后的计划"},
        ]));

        let foreign = "grokbot-foreign";
        store.op_seed_empty_session(foreign, |row| {
            row.extra.insert("botAccountId".into(), json!("grok|owner"));
        }).unwrap();
        run.sessions.insert("foreign".into(), foreign.into());
        assert!(read(&store, &run, Some("grok|other")).is_err());
        assert!(read(&store, &run, Some("grok|owner")).is_ok());
        store.op_delete_sessions(&[foreign.into()]).unwrap();
        assert!(read(&store, &run, Some("grok|other")).is_err());
        assert!(read(&store, &run, Some("grok|owner")).is_ok());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rework_execution_and_review_share_the_round_after_format_correction() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-workflow-rework-conversation"));
        let store = Store::load(dir.clone());
        let repo = Repository::memory();
        let workspace = dir.to_string_lossy().into_owned();
        let definition: WorkflowDefinition = serde_json::from_value(json!({
            "schemaVersion":1,"id":"repair-flow","revision":0,"name":"Workflow","workspace":workspace,"branch":"main",
            "steps":[
                {"id":"execute","name":"编码","role":"execute","instruction":"Implement","target":{"engine":"grok","sessionId":"grok-execute"}},
                {"id":"review","name":"评审","role":"review","instruction":"Review","inputs":["execute"],"repairTarget":"execute","target":{"engine":"claude","sessionId":"claude-review"}}
            ]
        })).unwrap();
        let mut run = engine::start(&repo, definition, "原始任务".into(), None,
            BTreeMap::from([("execute".into(), "grok-execute".into()), ("review".into(), "claude-review".into())]),
            Some(workspace), None, 100).unwrap();
        let first = run.attempts.pop().unwrap();
        for (id, step_index, format_corrections, body) in [
            ("initial-execution", 0, 0, "首轮编码"), ("initial-review", 1, 0, "需要返工"),
            ("repair-one", 0, 0, "修复"), ("review-one", 1, 0, "未修正格式"),
            ("review-correction", 1, 1, "继续返工"),
            ("repair-two", 0, 0, "再次修复"), ("review-two", 1, 0, "通过"),
        ] {
            let step = &run.definition.steps[step_index];
            let session = &run.sessions[&step.id];
            store.op_upsert_empty_session(session).unwrap();
            let artifact_id = format!("artifact-{id}");
            run.attempts.push(super::super::types::StepAttempt {
                dispatch_id: id.into(), step_index, session_id: session.clone(), status: AttemptStatus::Succeeded,
                format_corrections, artifact_id: Some(artifact_id.clone()), ..first.clone()
            });
            run.artifacts.push(Artifact { id: artifact_id, step_id: step.id.clone(), dispatch_id: id.into(),
                body: body.into(), sha256: String::new(), code_snapshot_id: None });
        }
        let snapshot = read(&store, &run, None).unwrap();
        let stages: Vec<_> = snapshot["messages"].as_array().unwrap().iter().skip(1)
            .map(|message| message["stage"].as_str().unwrap()).collect();
        assert_eq!(stages, ["编码", "评审", "编码 · 第 1 轮返工", "评审 · 第 1 轮返工", "编码 · 第 2 轮返工", "评审 · 第 2 轮返工"]);
        assert_eq!(snapshot["messages"][4]["id"], "review-one");
        assert_eq!(snapshot["messages"][4]["body"], "继续返工");
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
