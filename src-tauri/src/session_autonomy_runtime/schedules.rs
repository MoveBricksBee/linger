use super::*;
pub(super) fn draft(
    app: &AppHandle, id: String, session: String, title: String, requirement: String,
    enabled: bool, next: Option<i64>, interval: Option<i64>, events: bool,
) -> Result<(ScheduledGoal, Vec<crate::store::Message>)> {
    let store = app.state::<Store>();
    let row = store.read(|d| d.sessions.sessions.iter().find(|s| s.id == session).cloned())
        .ok_or("会话不存在")?;
    if !crate::commands::session_is_chatgpt(&store, &session) || !row.workspace_is_authoritative() {
        return Err("定时执行需要已绑定项目的 ChatGPT 会话".into());
    }
    let workspace = Path::new(row.workspace.as_deref().ok_or("会话未绑定项目")?)
        .canonicalize().map_err(|_| "项目目录不存在")?;
    let thread = row.extra.get("chatgptThreadId").and_then(Value::as_str)
        .filter(|s| !s.is_empty()).ok_or("已有会话尚无原生线程ID")?.to_owned();
    let quota = crate::quota::chatgpt_execution_identity();
    let owner = chatgpt_owner(&quota).ok_or("无法确认任务账号")?;
    verify_session_owner(&runtime(app), &row, owner)?;
    let binding = Binding {
        session_id: session, workspace: workspace.to_string_lossy().into_owned(),
        permissions: Value::Null, model_options: Value::Null,
        original_transport: row.extra.get("chatgptTransport").and_then(Value::as_str)
            .unwrap_or("desktop").into(),
        shared_resources: vec![], outputs: vec![], checks: vec![], artifacts: vec![],
    };
    let value = ScheduledGoal {
        id, revision: 0, title, requirement, account_id: owner.account_id.into(),
        user_id: owner.user_id.map(str::to_owned), thread_id: thread, binding,
        enabled, archived: false, next_run_at_ms: next, interval_ms: interval,
        event_enabled: events, pending_events: vec![], run_count: 0, missed_runs: 0,
        last_goal_id: None, state: "scheduled".into(),
    };
    value.validate()?;
    Ok((value, row.messages))
}

pub(super) fn capture_history(
    root: &Path, draft: &ScheduledGoal, messages: &[crate::store::Message],
) -> Result<ArtifactRef> {
    use std::io::Write;
    let bytes = serde_json::to_vec(&json!({
        "sessionId": draft.binding.session_id, "threadId": draft.thread_id,
        "requirement": draft.requirement, "messages": messages,
    })).map_err(|e| e.to_string())?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err("历史与附件超过64MiB".into());
    }
    let directory = root.join("session-autonomy-inputs");
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let mut input = tempfile::Builder::new().prefix("schedule-history-").tempfile_in(&directory)
        .map_err(|e| e.to_string())?;
    input.write_all(&bytes).map_err(|e| e.to_string())?;
    capture_artifact(root, input.path(), "定时任务原需求与会话输入.json")
}

pub(super) fn binding_is_current(store: &Store, schedule: &ScheduledGoal) -> bool {
    if store.session_recycling(&schedule.binding.session_id) { return false; }
    store.read(|data| data.sessions.sessions.iter().find(|row| row.id == schedule.binding.session_id).is_some_and(|row| {
        row.workspace_is_authoritative()
            && row.workspace.as_deref().is_some_and(|path| same_project(path, &schedule.binding.workspace))
            && row.extra.get("chatgptThreadId").and_then(Value::as_str) == Some(schedule.thread_id.as_str())
            && row_owner_matches(row, schedule.owner())
    }))
}

pub(super) fn tick(app:&AppHandle){
    let state=runtime(app);
    let now = crate::store::now_ms();
    if !state.with_repo(|repo| repo.has_due_schedule(now)).unwrap_or(false) { return; }
    let Ok(_boundary) = dispatch_boundary() else { return; };
    let quota = crate::quota::chatgpt_execution_identity();
    let Some(owner) = chatgpt_owner(&quota) else { return; };
    let store = app.state::<Store>();
    let Ok(sessions) = state.with_repo(|r| {
        r.start_due_schedules(now, owner, |schedule| binding_is_current(&store, schedule))
    }) else { return; };
    if sessions.is_empty(){return;}
    if let Ok(mut managed)=MANAGED.get_or_init(Default::default).lock(){managed.extend(sessions.iter().cloned());}
    let _=app.state::<Store>().mutate_sessions(|d|{for row in &mut d.sessions{if sessions.contains(&row.id){row.extra.insert("sessionAutonomyManaged".into(),json!(true));}}});
    crate::bridge::request_state_push();
}
