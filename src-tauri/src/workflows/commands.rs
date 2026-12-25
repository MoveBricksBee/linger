//! Desktop IPC and authenticated mobile service over the same runtime.
use std::collections::BTreeMap;

use serde_json::{json, Value};
use tauri::{Emitter, Manager, State};

use super::{adapter, context, project_groups::ProjectGroups, repository::Repository, types::*, Result};

#[tauri::command(async)]
pub fn workflow_catalog(store: State<crate::store::Store>) -> Value {
    workflow_catalog_for(&store)
}

fn workflow_catalog_for(store: &crate::store::Store) -> Value {
    let mut catalog = workflow_capabilities();
    catalog["sessionClients"] = crate::client_catalog::session_clients(store);
    catalog
}

pub(super) fn workflow_capabilities() -> Value {
    let capabilities: Vec<_> = adapter::ENGINES.iter().copied()
        .filter_map(adapter::capabilities)
        .collect();
    json!({
        "schemaVersion": super::SCHEMA_VERSION,
        "projectBranchExecution": true,
        "startReceipts": true,
        "recoverAntigravityOutput": true,
        "optionalTimeouts": true,
        "manualReviewSubmission": true,
        "chatRepairReview": true,
        "executionEnabled": true,
        "executionDisabledReason": null,
        "chatgptTransports": ["desktop", "silent"],
        "capabilities": capabilities,
        "unavailableClients": [],
        "templates": [super::types::default_template(),super::types::antigravity_text_template()],
    })
}

#[tauri::command(async)]
pub fn workflow_validate(definition: WorkflowDefinition) -> Value {
    validation(&definition)
}

pub fn validation(definition: &WorkflowDefinition) -> Value {
    match definition.validate() {
        Ok(()) => json!({"valid": true, "executionEnabled": true, "errors": []}),
        Err(error) => json!({"valid": false, "executionEnabled": false, "errors": [error]}),
    }
}

#[tauri::command(async)]
pub fn workflow_save(
    definition: WorkflowDefinition,
    repo: State<Repository>,
) -> Result<WorkflowDefinition> {
    repo.save_definition(definition)
}

#[tauri::command(async)]
pub fn workflow_list(repo: State<Repository>) -> Result<Vec<WorkflowDefinition>> {
    repo.definitions()
}

// The picker needs names, never message bodies, payloads or full app state.
fn session_choices(sessions: &[crate::store::Session], account: Option<&str>) -> Value {
    Value::Array(
        sessions
            .iter()
            .filter_map(|session| {
                let engine = adapter::session_engine(session)?;
                let mut row = json!({"id": session.id, "title": session.title, "engine": engine});
                if engine == "grok-bot" {
                    crate::platforms::grok_bot::workflow_agent(sessions, session, account)?;
                    if let Some(name) = session.extra.get("botAgentName").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        row["title"] = json!(name);
                    }
                }
                if engine == "chatgpt" {
                    row["chatgptTransport"] = session.extra.get("chatgptTransport").cloned().unwrap_or(json!("desktop"));
                }
                Some(row)
            })
            .collect(),
    )
}

#[tauri::command(async)]
pub fn workflow_sessions(store: State<crate::store::Store>, engine: Option<String>) -> Result<Value> {
    if engine.as_deref() == Some("grok-bot") {
        crate::platforms::grok_bot::discover_workflow_sessions(&store)?;
    }
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    Ok(store.read(|data| session_choices(&data.sessions.sessions, account.as_deref())))
}

fn project_group_choices(
    sessions: &[crate::store::Session],
    account: Option<&str>,
    selected: &str,
    workflow_groups: &ProjectGroups,
) -> Value {
    use crate::autochat::linger_bridge::normalize_group_key;

    let mut groups = BTreeMap::new();
    for session in sessions {
        if !session.workspace_is_authoritative()
            || !crate::platforms::grok_bot::session_listed_for_account(session, account)
        {
            continue;
        }
        let Some(path) = session.workspace.as_deref().map(str::trim) else {
            continue;
        };
        let path = workflow_groups.project_for(path).unwrap_or(path);
        let key = normalize_group_key(path);
        if !key.is_empty() {
            groups.entry(key).or_insert(path);
        }
    }
    let groups: Vec<_> = groups
        .into_iter()
        .map(|(key, path)| {
            let name = path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path);
            json!({"key": key, "name": name, "path": path})
        })
        .collect();
    json!({"groups":groups,"selectedKey":normalize_group_key(selected)})
}

#[tauri::command(async)]
pub fn workflow_project_groups(
    store: State<crate::store::Store>,
    workspace: Option<String>,
) -> Value {
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    store.read(|data| {
        project_group_choices(
            &data.sessions.sessions,
            account.as_deref(),
            workspace.as_deref().unwrap_or(""),
            &store.workflow_groups.read(),
        )
    })
}

#[tauri::command(async)]
pub fn workflow_branches(workspace: String) -> Result<Value> {
    let root = super::workspace::project_root(std::path::Path::new(&workspace))?;
    let (current, branches) = super::workspace::local_branches(&root)?;
    Ok(json!({"current":current,"branches":branches}))
}

#[tauri::command(async)]
pub fn workflow_get_run(run_id: String, repo: State<Repository>) -> Result<WorkflowRunView> {
    repo.run_view(repo.run(&run_id)?)
}

#[tauri::command(async)]
pub fn workflow_conversation(
    run_id: String,
    repo: State<Repository>,
    store: State<crate::store::Store>,
) -> Result<Value> {
    let run = repo.run(&run_id)?;
    let account = crate::platforms::grok_bot::cached_signed_in_account();
    super::conversation::read(&store, &run, account.as_deref())
}

#[tauri::command(async)]
pub fn workflow_events(
    run_id: String,
    after_seq: u64,
    repo: State<Repository>,
) -> Result<Vec<WorkflowEvent>> {
    repo.events(&run_id, after_seq)
}

#[tauri::command(async)]
pub fn workflow_preview(
    definition: WorkflowDefinition,
    requirement: String,
    step_id: String,
    inputs: BTreeMap<String, String>,
) -> Result<Value> {
    preview(definition, requirement, &step_id, inputs)
}

#[tauri::command(async)]
pub fn workflow_start(
    app: tauri::AppHandle,
    definition: WorkflowDefinition,
    requirement: String,
    task_title: Option<String>,
    list_engine: Option<String>,
    request_id: Option<String>,
) -> Result<WorkflowRun> {
    super::runtime::start(&app, definition, requirement, task_title, list_engine, request_id)
}

#[tauri::command(async)]
pub fn workflow_rename_run(
    app: tauri::AppHandle,
    run_id: String,
    expected_title: String,
    title: String,
) -> Result<WorkflowRunView> {
    rename_run(&app, &run_id, &expected_title, &title)
}

fn rename_run(app: &tauri::AppHandle, id: &str, expected_title: &str, title: &str) -> Result<WorkflowRunView> {
    let repo = app.state::<Repository>();
    let run = repo.rename_run(id, expected_title, title)?;
    crate::bridge::request_state_push();
    let _ = app.emit("workflow:title-changed", id);
    repo.run_view(run)
}
#[tauri::command(async)]
pub fn workflow_control(
    app: tauri::AppHandle,
    run_id: String,
    revision: u64,
    action: String,
    text: Option<String>,
) -> Result<WorkflowRunView> {
    let run = super::runtime::control(&app, &run_id, revision, &action, text)?;
    app.state::<Repository>().run_view(run)
}
#[tauri::command(async)]
pub fn workflow_runs(repo: State<Repository>) -> Result<Vec<WorkflowRunView>> {
    repo.run_views()
}
#[tauri::command(async)]
pub fn workflow_delete(id: String, revision: u64, repo: State<Repository>) -> Result<()> {
    repo.delete_definition(&id, revision)
}
#[tauri::command(async)]
pub fn workflow_export(run_id: String, repo: State<Repository>) -> Result<Value> {
    export_run(&repo, &run_id)
}

fn export_run(repo: &Repository, run_id: &str) -> Result<Value> {
    let mut run = repo.run(run_id)?;
    // Older versions could overwrite a settled run's diff/checks when a
    // later execution failed. Preserve them without attributing them to the
    // accepted snapshot.
    let unlinked = run.verification["snapshotId"].as_str().is_some_and(|id|
        run.code_snapshot_id.as_deref() != Some(id)
    ).then(|| json!({
        "codeDiff": std::mem::take(&mut run.code_diff),
        "verification": std::mem::take(&mut run.verification),
    }));
    let mut events = Vec::new();
    let mut after = 0;
    loop {
        // Freeze the export at the run snapshot's revision, even when a live
        // worker continues appending events while pages are read.
        let batch: Vec<_> = repo
            .events(run_id, after)?
            .into_iter()
            .take_while(|event| event.seq <= run.revision)
            .collect();
        if batch.is_empty() {
            break;
        }
        after = batch.last().unwrap().seq;
        events.extend(batch);
        if after >= run.revision {
            break;
        }
    }
    let mut record = json!({"run":run,"events":events});
    if let Some(unlinked) = unlinked {
        record["unlinkedCodeEvidence"] = unlinked;
    }
    Ok(record)
}
#[tauri::command(async)]
pub fn workflow_models(
    app: tauri::AppHandle,
    engine: String,
    transport: Option<String>,
    workspace: Option<String>,
    session_id: Option<String>,
) -> Result<Value> {
    let store = app.state::<crate::store::Store>();
    match engine.as_str() {
        "chatgpt" => {
            let transport = transport.or_else(|| {
                session_id.as_deref()
                    .filter(|id| crate::platforms::chatgpt_native::is_silent(&store, id))
                    .map(|_| "silent".into())
            });
            if crate::platforms::chatgpt_native::transport(transport.as_deref())? == "silent" {
                let binding = session_id.as_deref().and_then(|id| crate::platforms::chatgpt_native::session_binding(&store, id));
                return crate::platforms::chatgpt_native::catalog_for_binding(&store, binding.as_ref());
            }
            crate::commands::linger_compose_catalog(store, engine, transport, None)
        }
        "cursor" => {
            let bridge = app.state::<crate::autochat::LingerBridge>();
            let session_workspace = session_id.as_deref().and_then(|id| store.session_workspace(id));
            let workspace = session_workspace.as_deref().or(workspace.as_deref())
                .filter(|path| !path.trim().is_empty());
            if let Some(client) = session_id.as_deref().and_then(|id| bridge.client_for_composer(id)) {
                return Ok(crate::commands::list_models_for_client(&bridge, &client));
            }
            if let Some(workspace) = workspace {
                let (client, _) = super::desktop_clients::project_window(&bridge, workspace, None)?;
                return Ok(crate::commands::list_models_for_client(&bridge, &client));
            }
            Ok(crate::commands::list_models_via(&bridge, ""))
        }
        "grok-bot" => Ok(crate::platforms::grok_bot::model_snapshot()),
        "antigravity" | "grok" | "claude" | "kiro" | "kiro-ide" => crate::commands::linger_compose_catalog(store, engine, transport, None),
        _ => Err("unsupported_engine".into()),
    }
}

#[tauri::command(async)]
pub fn workflow_retarget(
    app: tauri::AppHandle,
    run_id: String,
    revision: u64,
    step_id: String,
    target: Target,
    instruction: Option<String>,
) -> Result<WorkflowRun> {
    super::runtime::retarget(&app, &run_id, revision, &step_id, target, instruction)
}

fn mobile_template_action(repo: &Repository, action: &str, body: &Value) -> Result<Value> {
    match action {
        "save" => serde_json::to_value(repo.save_definition(
            serde_json::from_value(body["definition"].clone()).map_err(|e| e.to_string())?,
        )?)
        .map_err(|e| e.to_string()),
        "delete" => {
            repo.delete_definition(
                body["id"].as_str().ok_or("template_id_missing")?,
                body["revision"].as_u64().ok_or("revision_missing")?,
            )?;
            Ok(Value::Null)
        }
        _ => Err("invalid_template_action".into()),
    }
}

fn mobile_run_read(repo: &Repository, id: &str, body: &Value) -> Result<Value> {
    let mut run = repo.run(id)?;
    match body["view"].as_str() {
        Some("detail") => {
            // A poll needs the controls and results. The diff and event log
            // can be several MiB and have their own disclosures on the phone.
            let deferred = !run.code_diff.is_empty() && run.code_snapshot_id.is_some();
            if deferred {
                run.code_diff.clear();
            }
            let mut detail = json!({"run": repo.run_view(run)?});
            if deferred {
                detail["run"]["codeDiffDeferred"] = json!(true);
            }
            Ok(detail)
        }
        Some("code-diff") => {
            let snapshot = body["snapshotId"].as_str().ok_or("review_snapshot_missing")?;
            if run.code_snapshot_id.as_deref() != Some(snapshot)
                || run.verification["snapshotId"].as_str().is_some_and(|id| id != snapshot)
            {
                return Err("workflow_snapshot_changed".into());
            }
            Ok(json!({"runId": id, "snapshotId": snapshot, "codeDiff": run.code_diff}))
        }
        // Older clients use get for both the run and paginated events.
        _ => Ok(json!({
            "run": repo.run_view(run)?,
            "events": repo.events(id, body["afterSeq"].as_u64().unwrap_or(0))?,
        })),
    }
}

pub fn mobile(app: &tauri::AppHandle, method: &str, body: &Value) -> Result<Value> {
    let repo = app.state::<Repository>();
    match method {
        "GET" if body["view"] == "project-groups" => Ok(workflow_project_groups(
            app.state(), body["workspace"].as_str().map(str::to_owned),
        )),
        "GET" if body["view"] == "summary" => Ok(
            json!({"runs":repo.run_list_views()?,"templates":repo.definitions()?,"catalog":workflow_catalog_for(&app.state::<crate::store::Store>())}),
        ),
        "GET" if body["view"] == "runs-summary" => Ok(
            json!({"runs":repo.run_list_views()?}),
        ),
        "GET" => Ok(
            json!({"runs":repo.run_views()?,"templates":repo.definitions()?,"catalog":workflow_catalog_for(&app.state::<crate::store::Store>())}),
        ),
        "POST" => {
            let action = body["action"].as_str().ok_or("workflow_action_missing")?;
            match action {
                "branches" => return workflow_branches(body["workspace"].as_str().ok_or("workspace_required")?.into()),
                "save" | "delete" => return mobile_template_action(&repo, action, body),
                "sessions" => {
                    return workflow_sessions(app.state(), body["engine"].as_str().map(str::to_owned))
                }
                "models" => {
                    return workflow_models(
                        app.clone(),
                        body["engine"].as_str().ok_or("engine_missing")?.into(),
                        body["transport"].as_str().map(str::to_owned),
                        body["workspace"].as_str().map(str::to_owned),
                        body["sessionId"].as_str().map(str::to_owned),
                    )
                }
                "preview" => {
                    return preview(
                        serde_json::from_value(body["definition"].clone())
                            .map_err(|e| e.to_string())?,
                        body["requirement"]
                            .as_str()
                            .ok_or("requirement_missing")?
                            .into(),
                        body["stepId"].as_str().ok_or("step_id_missing")?,
                        serde_json::from_value(body["inputs"].clone())
                            .map_err(|e| e.to_string())?,
                    )
                }
                _ => {}
            }
            if action == "start" {
                return serde_json::to_value(super::runtime::start(
                    app,
                    serde_json::from_value(body["definition"].clone())
                        .map_err(|e| e.to_string())?,
                    body["requirement"]
                        .as_str()
                        .ok_or("requirement_missing")?
                        .into(),
                    body["taskTitle"].as_str().map(str::to_owned),
                    body["listEngine"].as_str().map(str::to_owned),
                    match &body["requestId"] {
                        Value::Null => None,
                        Value::String(id) => Some(id.clone()),
                        _ => return Err("invalid_workflow_start_request_id".into()),
                    },
                )?)
                .map_err(|e| e.to_string());
            }
            let id = body["runId"].as_str().ok_or("run_id_missing")?;
            if action == "conversation" {
                return workflow_conversation(id.to_owned(), repo, app.state());
            }
            if action == "events" {
                return serde_json::to_value(repo.events(id, body["afterSeq"].as_u64().unwrap_or(0))?)
                    .map_err(|e| e.to_string());
            }
            if action == "get" {
                return mobile_run_read(&repo, id, body);
            }
            if action == "export" {
                return export_run(&repo, id);
            }
            if action == "rename_run" {
                return serde_json::to_value(rename_run(
                    app, id,
                    body["expectedTitle"].as_str().ok_or("workflow_task_title_missing")?,
                    body["title"].as_str().ok_or("workflow_task_title_empty")?,
                )?).map_err(|e| e.to_string());
            }
            let revision = body["revision"].as_u64().ok_or("revision_missing")?;
            if action == "retarget" {
                return serde_json::to_value(super::runtime::retarget(
                    app, id, revision, body["stepId"].as_str().ok_or("step_id_missing")?,
                    serde_json::from_value(body["target"].clone()).map_err(|e| e.to_string())?,
                    serde_json::from_value(body["instruction"].clone()).map_err(|e| e.to_string())?,
                )?).map_err(|e| e.to_string());
            }
            let run = super::runtime::control(
                app,
                id,
                revision,
                action,
                body["text"].as_str().map(str::to_owned),
            )?;
            serde_json::to_value(repo.run_view(run)?).map_err(|e| e.to_string())
        }
        _ => Err("invalid_workflow_method".into()),
    }
}

pub fn preview(
    definition: WorkflowDefinition,
    requirement: String,
    step_id: &str,
    inputs: BTreeMap<String, String>,
) -> Result<Value> {
    definition.validate_template()?;
    if requirement.trim().is_empty() {
        return Err("empty_requirement".into());
    }
    let index = definition
        .steps
        .iter()
        .position(|s| s.id == step_id)
        .ok_or("preview_step_not_found")?;
    if inputs
        .keys()
        .any(|id| !definition.steps[index].inputs.contains(id))
    {
        return Err("unexpected_preview_input".into());
    }
    let mut artifacts = Vec::new();
    let mut outputs = BTreeMap::new();
    for (id, body) in inputs {
        let artifact_id = format!("preview-input-{id}");
        outputs.insert(id.clone(), artifact_id.clone());
        artifacts.push(Artifact {
            id: artifact_id,
            step_id: id,
            dispatch_id: "preview".into(),
            sha256: context::hash(&body),
            body,
            code_snapshot_id: None,
        });
    }
    let run = WorkflowRun {
        id: "preview".into(),
        revision: 0,
        definition,
        definition_history: vec![],
        status: RunStatus::Paused,
        continue_on_restart_receipt: false,
        current_step: index,
        requirement,
        task_title: None,
        list_engine: None,
        user_answers: vec![],
        answer_receipts: Default::default(),
        run_workspace: None,
        review_workspace: None,
        code_snapshot_id: None,
        code_diff: String::new(),
        verification: Value::Null,
        sessions: BTreeMap::new(),
        created_sessions: None,
        attempts: vec![],
        artifacts,
        outputs,
        last_review: None,
        manual_review: None,
        repair_receipts: Default::default(),
        review_followup_closed: false,
        reworks: BTreeMap::new(),
        quota_wait: None,
        total_quota_wait_ms: 0,
        step_quota_elapsed_ms: 0,
        quota_auto_resumes: 0,
        quota_exhausted_accounts: Vec::new(),
        quota_account_resets: Default::default(),
        reason: None,
        created_at: 0,
        updated_at: 0,
    };
    let (prompt, input_artifacts, _) = context::build(&run, "preview-not-dispatchable")?;
    Ok(
        json!({"prompt": prompt, "sha256": context::hash(&prompt), "characters": prompt.chars().count(),
        "inputArtifacts": input_artifacts, "executionEnabled": false}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_template_save_edit_reload_and_revision_conflicts() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-mobile-template-"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workflows.db");
        {
            let repo = Repository::open(&path).unwrap();
            let mut definition = default_template();
            definition.id = "phone-created".into();
            definition.revision = 0;
            let created =
                mobile_template_action(&repo, "save", &json!({"definition":definition})).unwrap();
            assert_eq!(created["revision"], 1);
            assert!(created["workspace"].is_null());
            let mut edited = created.clone();
            edited["name"] = json!("手机修改的模板");
            edited["workspace"] = json!("C:/phone-project");
            let saved =
                mobile_template_action(&repo, "save", &json!({"definition":edited})).unwrap();
            assert_eq!(saved["revision"], 2);
            assert_eq!(
                mobile_template_action(&repo, "save", &json!({"definition":created})).unwrap_err(),
                "workflow_revision_conflict"
            );
            assert!(mobile_template_action(
                &repo,
                "delete",
                &json!({"id":"phone-created","revision":1})
            )
            .is_err());
            let mut invalid = saved;
            invalid["steps"] = json!([]);
            assert!(mobile_template_action(&repo, "save", &json!({"definition":invalid})).is_err());
        }
        {
            let repo = Repository::open(&path).unwrap();
            let definitions = repo.definitions().unwrap();
            assert_eq!(definitions.len(), 1);
            assert_eq!(definitions[0].name, "手机修改的模板");
            assert_eq!(definitions[0].workspace.as_deref(), Some("C:/phone-project"));
            mobile_template_action(&repo, "delete", &json!({"id":"phone-created","revision":2}))
                .unwrap();
            assert!(repo.definitions().unwrap().is_empty());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn session_picker_omits_large_history_and_session_payloads() {
        let session: crate::store::Session = serde_json::from_value(json!({
            "id": "chatgpt-picker", "title": "已有会话",
            "messages": [{"id":"m1", "role":"user", "ts":1, "body":"history".repeat(200_000)}],
            "payload": {"enabled":true,"position":"suffix","text":"private payload"},
            "privateExtension": "not needed by the picker"
        }))
        .unwrap();
        let rows = session_choices(&[session], None);
        assert_eq!(rows, json!([{"id":"chatgpt-picker", "engine":"chatgpt", "title":"已有会话", "chatgptTransport":"desktop"}]));
        assert!(serde_json::to_vec(&rows).unwrap().len() < 128);
        assert_eq!(session_choices(&[], None), json!([]));
    }

    #[test]
    fn picker_identifies_native_composers_and_only_bound_current_bot_agents() {
        let uuid = "4cdb16b9-acaf-43be-a225-e2fad066ce71";
        let sessions = serde_json::from_value::<Vec<crate::store::Session>>(json!([
            {"id":uuid, "title":"Cursor"},
            {"id":"grokbot-a","title":"chat","botAgentId":"a","botAgentName":"Agent A","botAccountId":"me"},
            {"id":"grokbot-b","title":"other","botAgentId":"b","botAccountId":"other"},
            {"id":"grokbot-empty","title":"unbound"},
            {"id":"mcp-1-1","title":"unidentified"}
        ])).unwrap();
        assert_eq!(session_choices(&sessions, Some("me")), json!([
            {"id":uuid, "title":"Cursor", "engine":"cursor"},
            {"id":"grokbot-a", "title":"Agent A", "engine":"grok-bot"}
        ]));
    }

    #[test]
    fn project_groups_use_visible_authoritative_paths_and_preserve_the_selected_alias() {
        let mut workflow_groups = ProjectGroups::new(std::path::Path::new("C:/LingerData"));
        workflow_groups.register("C:/LingerData/workflow-runs/workspace-1/review", r"C:\Team A\Demo");
        let sessions: Vec<crate::store::Session> = serde_json::from_value(json!([
            {"id":"chatgpt-a","title":"legacy","workspace":" C:\\Team A\\Demo "},
            {"id":"mcp-2-1","title":"stamped","workspace":"c:/team a/DEMO/","workspace_source":"authoritative"},
            {"id":"claude-b","title":"other disk","workspace":"D:/Team B/Demo/"},
            {"id":"mcp-2-2","title":"unknown","workspace":"C:/unknown"},
            {"id":"cursor-x","title":"reported","workspace":"C:/reported","workspace_source":"reported"},
            {"id":"grokbot-other","title":"hidden","workspace":"C:/another-account","botAccountId":"other"},
            {"id":"chatgpt-missing","title":"no project"},
            {"id":"chatgpt-review","title":"review","workspace":"C:/LingerData/workflow-runs/workspace-1/evidence/step-two"},
            {"id":"chatgpt-repair","title":"repair","workspace":"C:/LingerData/workflow-runs/workspace-1/repair"},
            {"id":"claude-text","title":"text","workspace":"C:/LingerData/workflow-text"}
        ])).unwrap();
        let result = project_group_choices(&sessions, Some("current"), r"\\?\C:\Team A\DEMO\", &workflow_groups);
        assert_eq!(result, json!({"selectedKey":"c:/team a/demo","groups":[
            {"key":"c:/team a/demo","name":"Demo","path":"C:\\Team A\\Demo"},
            {"key":"d:/team b/demo","name":"Demo","path":"D:/Team B/Demo/"}
        ]}));
        assert_eq!(project_group_choices(&[], None, "", &workflow_groups), json!({"groups":[],"selectedKey":""}));
    }

    #[test]
    fn preview_does_not_claim_dispatch_and_requires_the_selected_inputs() {
        let definition = default_template();
        assert!(preview(
            definition.clone(),
            "task".into(),
            "execute",
            BTreeMap::new()
        )
        .is_err());
        let output = preview(
            definition.clone(),
            "task".into(),
            "execute",
            BTreeMap::from([("plan".into(), "exact plan".into())]),
        )
        .unwrap();
        assert!(output["prompt"].as_str().unwrap().contains("exact plan"));
        assert_eq!(output["executionEnabled"], false);
        assert!(output["prompt"]
            .as_str()
            .unwrap()
            .contains("preview-not-dispatchable"));
        assert!(preview(
            definition,
            "task".into(),
            "execute",
            BTreeMap::from([("review".into(), "wrong".into())])
        )
        .is_err());
    }

    #[test]
    fn catalog_exposes_unverified_clients_as_unready() {
        let catalog = workflow_capabilities();
        assert_eq!(catalog["executionEnabled"], true);
        assert_eq!(catalog["startReceipts"], true);
        assert!(catalog["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["workflowReady"] == true && c["liveValidated"] == false));
    }

    #[test]
    fn record_export_separates_legacy_mismatched_code_evidence() {
        let repo = Repository::memory();
        let mut definition = default_template();
        definition.steps.truncate(1);
        let running = super::super::engine::start(
            &repo,
            definition,
            "export fixture".into(),
            None,
            BTreeMap::from([("plan".into(), "chatgpt-export-mismatched".into())]),
            None,
            None,
            1,
        ).unwrap();
        let legacy = repo.update(&running.id, running.revision, "export_legacy_fixture", 2, |run| {
            run.code_snapshot_id = Some("accepted-a".into());
            run.code_diff = "+attempt B".into();
            run.verification = json!({"snapshotId":"failed-b","status":"failed"});
            Ok(true)
        }).unwrap();
        let archive = export_run(&repo, &legacy.id).unwrap();
        assert_eq!(archive["run"]["codeSnapshotId"], "accepted-a");
        assert_eq!(archive["run"]["codeDiff"], "");
        assert!(archive["run"]["verification"].is_null());
        assert_eq!(archive["unlinkedCodeEvidence"]["codeDiff"], "+attempt B");
        assert_eq!(archive["unlinkedCodeEvidence"]["verification"]["snapshotId"], "failed-b");
        assert_eq!(repo.run(&legacy.id).unwrap().code_diff, "+attempt B");
        assert!(mobile_run_read(&repo, &legacy.id, &json!({
            "view":"code-diff","snapshotId":"accepted-a"
        })).is_err());
    }

    #[test]
    fn mobile_detail_defers_diff_and_events_without_changing_export_or_legacy_get() {
        let repo = Repository::memory();
        let mut definition = default_template();
        definition.steps.truncate(1);
        let running = super::super::engine::start(
            &repo, definition, "detail fixture".into(), None,
            BTreeMap::from([("plan".into(), "chatgpt-detail".into())]),
            None, None, 1,
        ).unwrap();
        let detail = json!({"view":"detail"});
        let initial = mobile_run_read(&repo, &running.id, &detail).unwrap();
        assert!(initial["run"].get("codeDiffDeferred").is_none());
        let run = repo.update(&running.id, running.revision, "detail_fixture", 2, |run| {
            run.code_snapshot_id = Some("snapshot-a".into());
            run.code_diff = "+new line\n".repeat(50_000);
            run.verification = json!({"snapshotId":"snapshot-a","status":"passed"});
            Ok(true)
        }).unwrap();
        let compact = mobile_run_read(&repo, &run.id, &detail).unwrap();
        assert!(serde_json::to_vec(&compact).unwrap().len() < 10_000);
        assert!(compact.get("events").is_none());
        assert_eq!(compact["run"]["codeDiffDeferred"], true);
        assert_eq!(compact["run"]["verification"]["status"], "passed");
        let diff = mobile_run_read(&repo, &run.id, &json!({
            "view":"code-diff","snapshotId":"snapshot-a"
        })).unwrap();
        assert_eq!(diff["codeDiff"], run.code_diff);
        assert_eq!(diff["runId"], run.id);
        assert_eq!(diff["snapshotId"], "snapshot-a");
        assert_eq!(mobile_run_read(&repo, &run.id, &json!({
            "view":"code-diff","snapshotId":"snapshot-b"
        })).unwrap_err(), "workflow_snapshot_changed");
        let legacy = mobile_run_read(&repo, &run.id, &json!({"afterSeq":1})).unwrap();
        assert_eq!(legacy["run"]["codeDiff"], run.code_diff);
        assert_eq!(legacy["events"].as_array().unwrap().len(), 1);
        assert_eq!(export_run(&repo, &run.id).unwrap()["run"]["codeDiff"], run.code_diff);
    }

    #[test]
    fn record_export_contains_all_event_pages() {
        let repo = Repository::memory();
        let mut definition = default_template();
        definition.steps.truncate(1);
        let mut run = super::super::engine::start(
            &repo,
            definition,
            "export fixture".into(),
            None,
            BTreeMap::from([("plan".into(), "chatgpt-export-fixture".into())]),
            None,
            None,
            1,
        )
        .unwrap();
        for now in 2..1004 {
            run = repo
                .update(&run.id, run.revision, "export-fixture", now, |r| {
                    r.reason = Some(now.to_string());
                    Ok(true)
                })
                .unwrap();
        }
        let value = export_run(&repo, &run.id).unwrap();
        let events = value["events"].as_array().unwrap();
        assert_eq!(value["run"]["id"], run.id);
        assert_eq!(events.len() as u64, run.revision);
        assert_eq!(events.last().unwrap()["seq"], run.revision);
    }

    #[test]
    fn run_list_summary_omits_heavy_fields_and_preserves_polling_state() {
        let repo = Repository::memory();
        let mut def_a = default_template();
        def_a.workspace = Some("/tmp/workspace".into());
        def_a.steps.truncate(2);
        let run_a = super::super::engine::start(
            &repo,
            def_a,
            "修复工作流加载\n\n".to_owned() + &"详细背景".repeat(200),
            None,
            BTreeMap::from([
                ("plan".into(), "chatgpt-a".into()),
                ("execute".into(), "grok-a".into()),
            ]),
            Some("/tmp/workspace".into()),
            None,
            1,
        )
        .unwrap();
        let long_reason = "reason_".to_owned() + &"x".repeat(600);
        let run_a = repo
            .update(&run_a.id, run_a.revision, "summary_fixture", 2, |r| {
                r.code_diff = "+diff\n".repeat(20_000);
                r.verification = json!({"status":"passed","log":"very long log"});
                r.definition_history = vec![r.definition.clone()];
                r.current_step = 1;
                r.status = RunStatus::Stopped;
                r.review_followup_closed = true;
                r.reason = Some(long_reason.clone());
                let make_attempt = |id: &str, step_index: usize| StepAttempt {
                    dispatch_id: id.into(),
                    step_index,
                    ordinal: 1,
                    session_id: if step_index == 0 { "chatgpt-a" } else { "grok-a" }.into(),
                    turn_id: Some(id.into()),
                    status: AttemptStatus::Failed,
                    outbox: OutboxStatus::Accepted,
                    prompt: "P".repeat(20_000),
                    prompt_hash: "h".into(),
                    input_artifacts: vec![],
                    artifact_id: None,
                    started_at: Some(2),
                    not_before: 0,
                    busy_since: None,
                    busy_count: 0,
                    format_corrections: 0,
                    correction_snapshot_id: None,
                    repair_source_tree: None,
                    antigravity_delivery_id: None,
                    review_evidence: None,
                    auto_review_resume: false,
                };
                r.attempts = vec![
                    make_attempt("a-0", 0),
                    make_attempt("a-1", 1),
                    make_attempt("a-2", 0),
                ];
                r.artifacts = vec![Artifact {
                    id: "art-a".into(),
                    step_id: "plan".into(),
                    dispatch_id: "a-0".into(),
                    body: "A".repeat(10_000),
                    sha256: "sha".into(),
                    code_snapshot_id: None,
                }];
                Ok(true)
            })
            .unwrap();
        repo.put_meta(&format!("writers-attested:{}", run_a.id), &json!(true))
            .unwrap();

        let mut def_b = antigravity_text_template();
        def_b.workspace = Some("/tmp/workspace".into());
        def_b.steps.truncate(1);
        let run_b = super::super::engine::start(
            &repo,
            def_b,
            "短需求".into(),
            Some("自定义标题".into()),
            BTreeMap::from([("plan".into(), "antigravity-b".into())]),
            None,
            None,
            3,
        )
        .unwrap();
        let run_b = repo
            .update(&run_b.id, run_b.revision, "summary_fixture_b", 4, |r| {
                r.status = RunStatus::NeedsInput;
                r.reason = Some("client_turn_failed:antigravity_visible_output_truncated".into());
                r.attempts = vec![StepAttempt {
                    dispatch_id: "b-0".into(),
                    step_index: 0,
                    ordinal: 1,
                    session_id: "antigravity-b".into(),
                    turn_id: Some("b-0".into()),
                    status: AttemptStatus::Failed,
                    outbox: OutboxStatus::Accepted,
                    prompt: "B".repeat(5_000),
                    prompt_hash: "hb".into(),
                    input_artifacts: vec![],
                    artifact_id: None,
                    started_at: Some(4),
                    not_before: 0,
                    busy_since: None,
                    busy_count: 0,
                    format_corrections: 0,
                    correction_snapshot_id: None,
                    repair_source_tree: None,
                    antigravity_delivery_id: None,
                    review_evidence: None,
                    auto_review_resume: false,
                }];
                Ok(true)
            })
            .unwrap();

        let full_bytes = serde_json::to_vec(&repo.run_views().unwrap()).unwrap().len();
        let summaries = serde_json::to_value(repo.run_list_views().unwrap()).unwrap();
        let summary_bytes = serde_json::to_vec(&summaries).unwrap().len();
        assert!(full_bytes > 100_000);
        assert!(summary_bytes < 5_000, "summary payload was {summary_bytes} bytes");

        let rows = summaries.as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let b = &rows[0];
        let a = &rows[1];
        assert_eq!(b["id"], run_b.id);
        assert_eq!(b["summary"], true);
        assert!(b.get("writerCheck").is_none());
        assert_eq!(b["taskTitle"], "自定义标题");
        assert_eq!(b["attempts"].as_array().unwrap().len(), 1);
        assert_eq!(b["attempts"][0]["dispatchId"], "b-0");

        assert_eq!(a["id"], run_a.id);
        assert_eq!(a["summary"], true);
        assert_eq!(a["writerCheck"], "confirmed");
        assert_eq!(a["taskTitle"], "修复工作流加载");
        assert_eq!(a["reviewFollowupClosed"], true);
        assert_eq!(a["reason"], long_reason);
        assert_eq!(a["requirement"].as_str().unwrap().chars().count(), 500);
        for heavy in ["codeDiff", "artifacts", "verification", "definitionHistory"] {
            assert!(a.get(heavy).is_none(), "unexpected heavy field {heavy}");
        }
        let a_attempts = a["attempts"].as_array().unwrap();
        assert_eq!(a_attempts.len(), 2);
        assert_eq!(a_attempts[0]["dispatchId"], "a-1");
        assert_eq!(a_attempts[1]["dispatchId"], "a-2");
        assert!(a_attempts[0].get("prompt").is_none());
    }
}
