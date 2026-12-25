use super::*;
use crate::platforms::chatgpt_native as native;
fn now() -> i64 {
    crate::store::now_ms()
}
fn phase(state: &Runtime, g: &Goal, next: Phase) -> Result<Goal> {
    state.with_repo(|r| r.transition(&g.id, g.generation, next))
}
fn save(state: &Runtime, g: &Goal, s: &ExecutionState) -> Result<()> {
    state.with_repo(|r| r.save_runtime(&g.id, g.generation, s))
}
/// Local state must be durable before the intent becomes indistinguishable
/// from an externally dispatched operation. The repository still fences the
/// generation and writer claim when it marks the intent as Sending.
fn save_before_send(state: &Runtime, g: &Goal, s: &ExecutionState, delivery: &str) -> Result<()> {
    save(state, g, s)?;
    state.with_repo(|r| r.mark_sending(delivery))?;
    Ok(())
}

fn note(
    state: &Runtime,
    g: &Goal,
    s: &mut ExecutionState,
    message: &str,
    next: Option<Phase>,
) -> Result<()> {
    s.message = message.into();
    s.next_wake_at_ms = now() + 5_000;
    save(state, g, s)?;
    if let Some(next) = next {
        phase(state, g, next)?;
    }
    crate::bridge::request_state_push();
    Ok(())
}
pub fn schedule(app: &AppHandle) {
    let state = runtime(app);
    let Ok(goals) = state.with_repo(|r| r.list()) else {
        return;
    };
    for goal in goals {
        if goal.phase.terminal() {
            continue;
        }
        let Ok(s) = state.with_repo(|r| r.runtime(&goal.id)) else {
            continue;
        };
        if goal.needs_legacy_handoff() && !s.stop_requested { continue; }
        if s.next_wake_at_ms > now() {
            continue;
        }
        let stale_verification = goal.phase == Phase::NeedsInput
            && goal.mode == Mode::Unattended
            && s.has_stale_verification_claim()
            && state.with_repo(|r| r.claim_token(&goal.id)).is_ok_and(|claim| {
                claim == Some((s.owner_token.clone(), goal.generation))
            });
        if matches!(
            goal.phase,
            Phase::NeedsInput | Phase::AwaitingAcceptance | Phase::BudgetExhausted
        ) && !s.stop_requested && !stale_verification
        {
            continue;
        }
        if goal.mode != Mode::Unattended
            && !s.stop_requested
            && state
                .with_repo(|r| r.claim_token(&goal.id))
                .ok()
                .flatten()
                .is_none()
        {
            continue;
        }
        if !state
            .workers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(goal.id.clone())
        {
            continue;
        }
        let app = app.clone();
        let id = goal.id.clone();
        let generation = goal.generation;
        let started = std::thread::Builder::new()
            .name("autonomy-goal".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if stale_verification {
                        release_idle_verification(&app, &id, generation)
                    } else {
                        tick(&app, &id, generation)
                    }
                })).unwrap_or_else(|_| Err("autonomy_worker_panicked".into()));
                // Missing drain evidence keeps the parked claim. This maintenance
                // operation must never enter the worker's stop/recovery path.
                if let Some(error) = result.err().filter(|_| !stale_verification) {
                    let state = runtime(&app);
                    if let (Ok(g), Ok(mut s)) = (
                        state.with_repo(|r| r.get(&id)),
                        state.with_repo(|r| r.runtime(&id)),
                    ) {
                        if g.generation != generation {
                            runtime(&app)
                                .workers
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .remove(&id);
                            return;
                        }
                        let has_unsettled = has_unsettled_intents(&state, &id).unwrap_or(true);
                        let retry = waiting_quota_retryable(&g, has_unsettled, &error)
                            || native::delivery_unknown(&error)
                            || retryable_host_error(&error);
                        if !retry {
                            let _ = state.with_repo(|r| {
                                r.require_attention(&id, g.generation, &format!("需核对：{error}"))
                            });
                            crate::bridge::request_state_push();
                            runtime(&app)
                                .workers
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .remove(&id);
                            return;
                        }
                        let waiting_for_owner = error.starts_with(native::WRITER_CONFLICT)
                            && (g.phase == Phase::Attaching || g.phase.permits(Phase::Attaching))
                            && state
                                .with_repo(|r| r.intents_for(&id))
                                .is_ok_and(|intents| {
                                    !intents.iter().any(|i| {
                                        matches!(
                                            i.state,
                                            DeliveryState::Sending
                                                | DeliveryState::Unknown
                                                | DeliveryState::Accepted
                                        )
                                    })
                                });
                        let keep_waiting_quota = g.phase == Phase::WaitingQuota && !has_unsettled;
                        s.message = if keep_waiting_quota {
                            format!("等待额度刷新，暂无法核实或连接后台，将自动重试：{error}")
                        } else if waiting_for_owner {
                            "原会话后台暂不可用，将自动重连。本次未发送。".into()
                        } else {
                            format!("连接或投递暂不可确认，保留原意图自动核对：{error}")
                        };
                        retry_at(&mut s);
                        let _ = save(&state, &g, &s);
                        if g.mode == Mode::Unattended && !s.stop_requested && g.phase != Phase::Verifying {
                            let _ = phase(
                                &state,
                                &g,
                                next_phase_after_retry(g.phase, has_unsettled, waiting_for_owner),
                            );
                        }
                        crate::bridge::request_state_push();
                    }
                }
                runtime(&app)
                    .workers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
            });
        if started.is_err() {
            state
                .workers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&goal.id);
        }
    }
}
fn release_idle_verification(app: &AppHandle, id: &str, generation: u64) -> Result<()> {
    let state = runtime(app);
    let candidate = state.with_repo(|r| {
        let g = r.get(id)?;
        let mut s = r.runtime(id)?;
        if g.generation != generation || g.phase != Phase::NeedsInput || g.mode != Mode::Unattended
            || !s.has_stale_verification_claim()
            || r.claim_token(id)? != Some((s.owner_token.clone(), generation))
        {
            return Ok(None);
        }
        // Reserve the next check before examining OS records. An unreadable
        // record can remain unavailable for the rest of the session.
        s.next_wake_at_ms = now() + 60_000;
        r.save_runtime(id, generation, &s)?;
        Ok(r.binding(id)?.map(|b| (g, b, s)))
    })?;
    let Some((g, b, s)) = candidate else { return Ok(()) };
    let dir = Path::new(&s.verification_directory);
    if b.checks.is_empty() || !(0..b.checks.len()).all(|n| dir.join(format!("job-{n}.json")).is_file()) {
        return Ok(());
    }
    verification_drained(&s)?;

    // Manual sends and controls change ownership at this boundary. Inspect the
    // recorded job directly: quiesce_bound can terminate a live native RPC.
    let _boundary = dispatch_boundary()?;
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    if !native::is_silent(&store, &b.session_id) || wait.is_replying(&b.session_id)
        || wait.has_pending_for_session(&b.session_id) || s.last_turn_id.is_empty()
    {
        return Ok(());
    }
    let job = store.read(|d| {
        let row = d.sessions.sessions.iter().find(|row| row.id == b.session_id)?;
        let extra = &row.extra;
        #[cfg(target_os = "macos")]
        if extra.get("chatgptNativeSharedWriterBoot").is_some_and(|boot| {
            !boot.as_str().is_some_and(crate::session_autonomy::macos_writer::rebooted_since)
        }) {
            return None;
        }
        if !row.workspace_is_authoritative()
            || !row.workspace.as_deref().is_some_and(|p| same_project(p, &b.workspace))
            || extra.get("chatgptThreadId")?.as_str()? != g.thread_id
            || extra.get("chatgptAutonomyAccountId")?.as_str()? != g.account_id
            || extra.get("chatgptAutonomyUserId").and_then(Value::as_str) != g.user_id.as_deref()
            || extra.get("chatgptNativeState")?.as_str()? != "completed"
            || extra.get("chatgptNativeConnection")?.as_str()? != "owned"
            || extra.get("chatgptNativeReceipt")?["turnId"].as_str()? != s.last_turn_id
        {
            return None;
        }
        extra.get("chatgptNativeOwnedJobName")?.as_str().map(str::to_owned)
    });
    let Some(job) = job else { return Ok(()) };
    if named_job_drained(&job)? && state.with_repo(|r| {
        r.release_stale_verification(id, generation, &s.owner_token, &s.verification_directory)
    })? {
        crate::bridge::request_state_push();
    }
    Ok(())
}
fn tick(app: &AppHandle, id: &str, generation: u64) -> Result<()> {
    let state = runtime(app);
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    let mut g = state.with_repo(|r| r.get(id))?;
    let mut b = state
        .with_repo(|r| r.binding(id))?
        .ok_or("autonomy_binding_missing")?;
    let mut s = state.with_repo(|r| r.runtime(id))?;
    s.next_wake_at_ms = now() + 5_000;
    if g.generation != generation || g.phase.terminal() || (!s.stop_requested
        && matches!(g.phase, Phase::NeedsInput | Phase::AwaitingAcceptance | Phase::BudgetExhausted))
    {
        return Ok(());
    }
    // A controller generation never assumes ownership of a predecessor's writers.
    if let Some((token, generation)) = state.with_repo(|r| r.claim_token(id))? {
        if generation != g.generation || g.mode != Mode::Unattended || s.stop_requested {
            if s.manual_takeover {
                return note(
                    &state,
                    &g,
                    &mut s,
                    "人工回合正在接管；项目认领保留，等待人工确认写入收束",
                    Some(Phase::NeedsInput),
                );
            }
            if s.attention_after_quiesce
                && s.last_accounted_at_ms > 0
                && matches!(
                    g.phase,
                    Phase::Running | Phase::Quiescing | Phase::Verifying
                )
            {
                account_time(&state, &mut g, &mut s)?;
            }
            let undispatched =
                state.with_repo(|r| r.release_undispatched(id, &token, g.generation))?;
            if !undispatched && s.stop_requested {
                stop_bound(app, &b, &g, &s.last_turn_id);
            }
            if !undispatched {
                let proof = quiesce_bound(&store, &wait, &b)?;
                if proof["writersSettled"] != true {
                    if proof["reason"] == "shared_owner_writers_unproven_macos" {
                        return wait_for_shared_macos_reboot(&state, &g, &mut s);
                    }
                    return note(
                        &state,
                        &g,
                        &mut s,
                        "原后台尚不能证明全部写入停止，项目锁保留",
                        Some(Phase::NeedsInput),
                    );
                }
            }
            // Do not transform unknown delivery into a refund, even after stopping.
            if state
                .with_repo(|r| r.intents_for(id))?
                .iter()
                .any(|i| matches!(i.state, DeliveryState::Sending | DeliveryState::Unknown))
            {
                return note(
                    &state,
                    &g,
                    &mut s,
                    "发送结果未决，已停止写入但仍需对账，未自动重发",
                    Some(Phase::NeedsInput),
                );
            }
            if !s.verification_directory.is_empty() {
                verification_drained(&s)?;
            }
            if s.attention_after_quiesce
                && s.last_accounted_at_ms > 0
                && matches!(
                    g.phase,
                    Phase::Running | Phase::Quiescing | Phase::Verifying
                )
            {
                account_time(&state, &mut g, &mut s)?;
            }
            finish_accepted(&state, id)?;
            if !undispatched {
                state.with_repo(|r| r.release_current(id, &token, g.generation, true))?;
            }
            state
                .active_clocks
                .lock()
                .map_err(|_| "autonomy_clock_lock")?
                .remove(id);
            s.owner_token.clear();
            s.last_accounted_at_ms = 0;
            if s.stop_requested {
                state.with_repo(|r| r.finish_drained_stop(id, g.generation, &s))?;
                crate::bridge::request_state_push();
                return Ok(());
            }
            if g.mode != Mode::Unattended {
                save(&state, &g, &s)?;
                phase(&state, &g, Phase::Paused)?;
                return Ok(());
            }
            g = phase(&state, &g, Phase::Attaching)?;
            s.generation_seen = g.generation;
            s.bootstrap_sent = false;
            s.finalize_sent = false;
            s.finalize_delivery_id.clear();
        }
    }
    if g.mode != Mode::Unattended {
        if s.stop_requested && !state.with_repo(|r|r.intents_for(id))?.iter().any(|i|matches!(i.state,DeliveryState::Sending|DeliveryState::Unknown)) {
            finish_accepted(&state,id)?;
            state.with_repo(|r| r.finish_drained_stop(id, g.generation, &s))?;
            crate::bridge::request_state_push();
            return Ok(());
        }
        return save(&state, &g, &s);
    }
    if s.generation_seen != g.generation {
        s.generation_seen = g.generation;
        s.bootstrap_sent = false;
        s.finalize_sent = false;
        s.finalize_delivery_id.clear();
    }
    if g.active_ms >= g.max_active_ms {
        return budget_stop(app, &g, &mut s, &b);
    }
    let mut row = store
        .read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|v| v.id == b.session_id)
                .cloned()
        })
        .ok_or("托管会话已移除，保留未决记录")?;
    if cursor_bound(&b) {
        if g.account_id != CURSOR_GOAL_ACCOUNT
            || g.thread_id != b.session_id
            || !row.workspace_is_authoritative()
            || !row
                .workspace
                .as_ref()
                .is_some_and(|v| same_project(v, &b.workspace))
        {
            return Err("会话线程或项目归属已变化".into());
        }
    } else if !row.workspace_is_authoritative()
        || !row
            .workspace
            .as_ref()
            .is_some_and(|v| same_project(v, &b.workspace))
    {
        return Err("会话线程或项目归属已变化".into());
    }
    if s.wait_for_manual_turn && (wait.is_replying(&b.session_id) || wait.has_pending_for_session(&b.session_id) ||
        native::is_generating(&b.session_id)) {
        s.queue_ticket = 0;
        return note(&state,&g,&mut s,"正在等待人工回合结束",None);
    }
    verify_artifacts(&state.directory, &b.artifacts)?;
    let goal_image_refs: Vec<ArtifactRef> = state
        .with_repo(|r| r.goal_images(id))?
        .into_iter()
        .map(|img| img.to_artifact_ref())
        .collect();
    if !goal_image_refs.is_empty() {
        verify_artifacts(&state.directory, &goal_image_refs)?;
    }
    let waiting_quota_idle = g.phase == Phase::WaitingQuota
        && !s.native_active
        && !has_unsettled_intents(&state, id)?;
    if waiting_quota_idle {
        clear_stale_owner_token(&state, &g, &mut s)?;
    }
    if waiting_quota_idle
        || ((g.phase == Phase::Attaching && s.last_dispatch_at_ms == 0)
            || !visible_account(&g, chatgpt_owner(&crate::quota::chatgpt_cached())))
            && !s.native_active
            && s.owner_token.is_empty()
    {
        if !quota(&state, &g, &mut s)? {
            if !s.owner_token.is_empty() {
                release_idle_quota(app, &g, &b, &mut s)?;
            }
            return Ok(());
        }
        if g.phase == Phase::WaitingQuota {
            save(&state, &g, &s)?;
            g = phase(&state, &g, Phase::Attaching)?;
        }
    }
    if !cursor_bound(&b) && g.awaits_native_thread(&b.session_id) {
        if wait.is_replying(&b.session_id) || wait.has_pending_for_session(&b.session_id) || native::is_generating(&b.session_id) {
            return note(&state,&g,&mut s,"正在等待人工回合结束",None);
        }
        let thread=match row.extra.get("chatgptThreadId").and_then(Value::as_str).filter(|id|!id.is_empty()) {
            Some(thread)=>thread.to_owned(),
            None if s.thread_start_requested=>return note(&state,&g,&mut s,
                "原会话的线程建立结果未知。请在原会话核对后继续。",Some(Phase::NeedsInput)),
            None=>{
                {
                    let _boundary=dispatch_boundary()?;
                    if state.with_repo(|r|r.get(id))?.generation!=g.generation{return Ok(());}
                    store.mutate_sessions(|d|{
                        if let Some(row)=d.sessions.iter_mut().find(|row|row.id==b.session_id) {
                            row.extra.insert("chatgptTransport".into(),json!("silent"));
                        }
                    })?;
                }
                let prepared=native::bind_autonomy_thread(&store,&wait,&b.session_id,id,g.generation,g.owner());
                let current=state.with_repo(|r|r.get(id))?;
                if current.generation!=g.generation{return Ok(());}
                // The native actor commits the start marker before calling the
                // SDK. Preserve this tick's generation and wake state.
                s.thread_start_requested=state.with_repo(|r|Ok(r.runtime(id)?.thread_start_requested))?;
                row=store.read(|d|d.sessions.sessions.iter().find(|row|row.id==b.session_id).cloned())
                    .ok_or("托管会话已移除，保留未决记录")?;
                let persisted=row.extra.get("chatgptThreadId").and_then(Value::as_str).filter(|id|!id.is_empty());
                match persisted {
                    Some(thread)=>thread.to_owned(),
                    None if s.thread_start_requested=>return note(&state,&g,&mut s,
                        "线程建立结果未确认。请在原会话核对，核对前不会再次建立线程。",Some(Phase::NeedsInput)),
                    None=>return note(&state, &g, &mut s,
                        &prepared.err().unwrap_or_else(|| "线程建立尚未持久保存".into()), Some(Phase::NeedsInput)),
                }
            }
        };
        g=state.with_repo(|r|r.bind_native_thread(id,&b.session_id,&thread))?;
        if g.generation!=generation || g.mode!=Mode::Unattended || g.phase.terminal(){return Ok(());}
        if !quota(&state,&g,&mut s)?{return Ok(());}
    }
    if !cursor_bound(&b) && row.extra.get("chatgptThreadId").and_then(Value::as_str)!=Some(g.thread_id.as_str()) {
        return Err("会话线程或项目归属已变化".into());
    }
    if b.permissions.is_null() {
        if g.phase == Phase::Reconciling {
            g = phase(&state, &g, Phase::Attaching)?;
        }
        if cursor_bound(&b) {
            b.permissions = json!({"cursor":"ide"});
            b.model_options = json!({"model":"cursor-current","effort":"cursor","serviceTier":"standard"});
            state.with_repo(|r| r.bind(id, g.generation, &b))?;
        } else {
        // Inspect before changing transport, resume options or original owner settings.
        let read = native::inspect_session_permissions(&store, &b.session_id, Some(g.owner()))?;
        if read["threadId"] != g.thread_id {
            return Err("原线程只读身份核对失败".into());
        }
        let settings = &read["threadSettings"];
        b.permissions = if read["permissions"].is_object() {
            read["permissions"].clone()
        } else {
            json!({"activePermissionProfile":settings["activePermissionProfile"],"sandbox":settings["sandboxPolicy"],"approvalPolicy":settings["approvalPolicy"]})
        };
        b.model_options = if read["modelOptions"].is_object() {
            read["modelOptions"].clone()
        } else {
            json!({"model":settings["model"],"effort":settings["effort"],"serviceTier":settings["serviceTier"]})
        };
        normalize_model(&mut b.model_options);
        if !b.permissions["sandbox"].is_object()
            || b.permissions["approvalPolicy"].is_null()
            || !b.model_options["model"].is_string()
        {
            return Err("无法冻结原线程的完整权限与模型设置".into());
        }
        if let Some(cwd) = read["cwd"].as_str() {
            if !same_project(cwd, &b.workspace) {
                return Err("原线程工作目录不一致".into());
            }
        }
        state.with_repo(|r| r.bind(id, g.generation, &b))?;
        }
    }
    let manual_check=b.permissions["sandbox"]["type"]!="dangerFullAccess" || b.permissions["approvalPolicy"]!="never";
    if manual_check && s.manual_preparation_revision!=g.requirement_revision && !s.bootstrap_sent && s.result_revision==0 {
        s.manual_preparation="在原会话确认当前项目可读、目标允许的修改可执行，并记录你会如何核对最终交付。".into();
        return note(&state,&g,&mut s,"当前会话需要人工核对执行条件",Some(Phase::NeedsInput));
    }
    let _ = crate::dev_teams::window_lease::reconcile_common(
        crate::platforms::chatgpt_desktop::cdp_port(),
    );
    // Claim all resources in one transaction; no model slot is held while parked.
    let base = resources(&g, &b)?;
    let admission = state.with_repo(|r| {
        if let Some((token, generation)) = r.claim_token(id)? {
            let current = r.get(id)?;
            if generation != g.generation || current.generation != g.generation
                || current.mode != g.mode || current.phase != g.phase
            {
                return Err("autonomy_stale_owner".into());
            }
            return Ok(token);
        }
        let token = crate::store::gen_id("autonomy-lease");
        r.acquire_for_goal(&g, &token, &base)?;
        Ok(token)
    });
    s.owner_token = match admission {
        Err(error) if error == "autonomy_stale_owner" => return Ok(()),
        Err(error) if error == "autonomy_resource_busy" => {
            let next = (g.phase != Phase::Verifying).then_some(Phase::WaitingResource);
            let message = resource_wait_message(app, &state, id, &base, &b.workspace);
            return note(&state, &g, &mut s, &message, next);
        }
        result => result?,
    };
    if !s.permission_checked {
        let snapshot = snapshot_workspace(Path::new(&b.workspace))?;
        s.baseline_hash = snapshot.hash;
        s.permission_checked = true;
    }
    if !cursor_bound(&b) {
        store.mutate_sessions(|d| {
            if let Some(row) = d.sessions.iter_mut().find(|v| v.id == b.session_id) {
                row.extra
                    .insert("chatgptAutonomyPermissions".into(), b.permissions.clone());
                row.extra
                    .insert("chatgptAutonomyAccountId".into(), json!(g.account_id));
                row.extra
                    .insert("chatgptAutonomyUserId".into(), json!(g.user_id));
                row.extra.insert(
                    "chatgptAutonomyModelOptions".into(),
                    b.model_options.clone(),
                );
                row.extra.insert("chatgptTransport".into(), json!("silent"));
            }
        })?;
    }
    let proof = if cursor_bound(&b) {
        cursor_activity_proof(app, &g, &b, &wait, s.bootstrap_sent)?
    } else {
        match native::probe_autonomy(&store, &wait, &b.session_id) {
        Ok(proof) => proof,
        Err(error) => {
            // Initial attach failed before any controller side effect: preserve
            // the user's original channel, without inventing another conversation.
            let unsent = state.with_repo(|r| {
                Ok(r.get(id)?.generation == g.generation
                    && r.intents_for(id)?.iter().all(|i| {
                        matches!(
                            i.state,
                            DeliveryState::Prepared
                                | DeliveryState::NotSent
                                | DeliveryState::Cancelled
                        )
                    }))
            })?;
            if unsent && !b.original_transport.is_empty() {
                store.mutate_sessions(|d| {
                    if let Some(row) = d.sessions.iter_mut().find(|v| v.id == b.session_id) {
                        row.extra
                            .insert("chatgptTransport".into(), json!(b.original_transport));
                    }
                })?;
            }
            if state.with_repo(|r| r.release_undispatched(id, &s.owner_token, g.generation))? {
                s.owner_token.clear();
                save(&state, &g, &s)?;
            }
            return Err(error);
        }
        }
    };
    if proof["threadId"] != g.thread_id
        || proof["accountId"] != g.account_id
        || proof["userId"].as_str() != g.user_id.as_deref()
        || proof["permissions"] != b.permissions
    {
        return Err("派发前账号、权限或线程不一致".into());
    }
    let mut model = proof["modelOptions"].clone();
    normalize_model(&mut model);
    if model != b.model_options {
        return Err("原线程模型或付费选项已变化，请人工核对".into());
    }
    // Reload after every slow external read so a PC/phone control wins over this tick.
    if state.with_repo(|r| r.get(id))?.generation != g.generation {
        return Ok(());
    }
    s.native_active = proof["active"] == true;
    if s.wait_for_manual_turn {
        if s.native_active || !proof["decision"].is_null() {
            s.queue_ticket = 0;
            return note(&state,&g,&mut s,"正在等待人工回合结束",None);
        }
        s.wait_for_manual_turn=false;
    }
    let turn = proof["turnId"].as_str().unwrap_or("").to_owned();
    let owner = proof["ownerGeneration"].as_str().unwrap_or("");
    if s.native_owner_generation != owner {
        s.observed_sequence = 0;
    }
    s.native_owner_generation = owner.into();
    if g.phase == Phase::Verifying && s.native_active {
        return note(&state, &g, &mut s, "正在等待原回合结束，然后重新验收", None);
    }
    if !proof["decision"].is_null() {
        return note(
            &state,
            &g,
            &mut s,
            "原回合需要审批或人工输入",
            Some(Phase::NeedsInput),
        );
    }
    reconcile(&state, &store, &wait, &g, &b, &proof)?;
    // The original SDK receipt identifies our own repair/start; a different turn
    // is external intervention, even when the desktop reports itself as idle later.
    for intent in state.with_repo(|r| r.intents_for(id))?.into_iter().rev() {
        if intent.generation != g.generation
            || !matches!(
                intent.state,
                DeliveryState::Accepted | DeliveryState::Finished
            )
        {
            continue;
        }
        let payload: Value = serde_json::from_str(&intent.payload).unwrap_or(Value::Null);
        if payload["kind"] != "native" {
            continue;
        }
        // The send caller may never receive its ACK. Recover the one allowed
        // missing-report prompt from the accepted intent as well as live ACKs.
        if s.bootstrap_sent && payload["missingReportPrompt"] == true {
            s.missing_report_prompts = s.missing_report_prompts.max(1);
        }
        if let Some(turn) = store.read(|d| {
            d.sessions
                .sessions
                .iter()
                .find(|v| v.id == b.session_id)
                .and_then(|v| v.extra.get("chatgptNativeDeliveries"))
                .and_then(|v| v.get(&intent.delivery_id))
                .and_then(|v| v["turnId"].as_str())
                .map(str::to_owned)
        }) {
            s.last_turn_id = turn;
        }
        break;
    }
    if state
        .with_repo(|r| r.intents_for(id))?
        .iter()
        .any(|i| matches!(i.state, DeliveryState::Sending | DeliveryState::Unknown))
    {
        if s.unresolved_since_ms == 0 {
            s.unresolved_since_ms = now();
        }
        let next = if now() - s.unresolved_since_ms >= 300_000 {
            Phase::NeedsInput
        } else {
            Phase::Reconciling
        };
        return note(
            &state,
            &g,
            &mut s,
            "投递未决，保留预算和写锁；可核对原回合并明确记录投递结果",
            Some(next),
        );
    }
    s.unresolved_since_ms = 0;
    for intent in state.with_repo(|r| r.intents_for(id))? {
        let payload: Value = serde_json::from_str(&intent.payload).unwrap_or(Value::Null);
        if payload["kind"] == "finalize"
            && matches!(
                intent.state,
                DeliveryState::Accepted | DeliveryState::Finished
            )
            && intent.generation == g.generation
            && intent.delivery_id == s.finalize_delivery_id
        {
            s.finalize_sent = true;
        }
    }
    g = state.with_repo(|r| r.get(id))?;
    if let Some(intent) = state
        .with_repo(|r| r.intents_for(id))?
        .into_iter()
        .find(|i| i.state == DeliveryState::Prepared)
    {
        return replay_prepared(app, &g, &b, &mut s, &proof, &intent);
    }
    if g.phase == Phase::Reconciling {
        g = phase(
            &state,
            &g,
            if proof["active"] == true {
                Phase::Running
            } else {
                Phase::Ready
            },
        )?;
    }
    if proof["active"] == true {
        if !s.bootstrap_sent && wait.pending_request_ids(&b.session_id).is_empty() {
            s.queue_ticket = 0;
            return note(&state,&g,&mut s,"正在等待原会话的人工回合结束",None);
        }
        if s.finalize_sent {
            if g.phase != Phase::Quiescing {
                g = phase(&state, &g, Phase::Quiescing)?;
            }
            account_time(&state, &mut g, &mut s)?;
            if now() - s.last_dispatch_at_ms > 120_000 {
                stop_bound(app, &b, &g, &s.last_turn_id);
            }
            return note(
                &state,
                &g,
                &mut s,
                "已发送收尾，等待确切原回合和写入进程结束",
                None,
            );
        }
        if g.phase != Phase::Running {
            g = phase(&state, &g, Phase::Running)?;
        }
        if wait.pending_request_ids(&b.session_id).is_empty() {
            account_time(&state, &mut g, &mut s)?;
        } else {
            if s.last_accounted_at_ms > 0 {
                let parked = wait
                    .autonomy_parked_at(&b.session_id)
                    .unwrap_or_else(now)
                    .min(now());
                g = state.with_repo(|r| {
                    r.record_active(
                        id,
                        g.generation,
                        parked.saturating_sub(s.last_accounted_at_ms).max(0) as u64,
                    )
                })?;
            }
            s.last_accounted_at_ms = 0;
            state
                .active_clocks
                .lock()
                .map_err(|_| "autonomy_clock_lock")?
                .remove(id);
        }
        if g.active_ms >= g.max_active_ms {
            return budget_stop(app, &g, &mut s, &b);
        }
        if !s.last_turn_id.is_empty() && s.last_turn_id != turn && s.bootstrap_sent {
            return note(
                &state,
                &g,
                &mut s,
                "检测到原桌面开启了另一个回合，自动派发已暂停",
                Some(Phase::NeedsInput),
            );
        }
        s.last_turn_id = turn.clone();
        {
            let mut gate = state.recovery.lock().map_err(|_| "autonomy_gate_lock")?;
            if gate.goal_id == g.id && gate.generation == g.generation && gate.turn_id.is_empty() {
                gate.turn_id = turn.clone();
                state.with_repo(|r| {
                    r.set_global("recovery", &serde_json::to_value(&*gate).unwrap())
                })?;
            }
        }
        if let Some(sequence) = progress(&b.session_id, &g.thread_id, &turn, s.last_dispatch_at_ms)
        {
            if sequence > s.observed_sequence {
                s.observed_sequence = sequence;
                s.last_progress_at_ms = now();
                let mut gate = state.recovery.lock().map_err(|_| "autonomy_gate_lock")?;
                if gate.observe(id, g.generation, &turn, RecoveryEvidence::NewText) {
                    state.with_repo(|r| {
                        r.set_global("recovery", &serde_json::to_value(&*gate).unwrap())
                    })?;
                }
            }
        }
        if let Some((request, report, supported)) = wait.autonomy_front(&b.session_id).filter(|(_, report, _)| {
            !cursor_bound(&b) || cursor_report_accepted(&g.id, g.generation, report)
        }) {
            if !supported {
                return note(
                    &state,
                    &g,
                    &mut s,
                    "当前MCP桥不支持托管协议v1，请更新并重连",
                    Some(Phase::NeedsInput),
                );
            }
            let report: ExecutionReport =
                serde_json::from_value(report).map_err(|_| "无效托管报告")?;
            let tool = if cursor_bound(&b) {
                request.clone()
            } else {
                checkpoint(
                    &b.session_id,
                    &g.thread_id,
                    &turn,
                    &serde_json::to_value(&report).map_err(|e| e.to_string())?,
                )
                .map(Ok)
                .unwrap_or_else(|| checkpoint_identity(&proof["history"], &turn, &report))?
            };
            let identity = NativeIdentity {
                account_id: g.account_id.clone(),
                thread_id: g.thread_id.clone(),
                turn_id: if cursor_bound(&b) { request.clone() } else { turn },
                tool_call_id: tool,
            };
            let signature = stable(&format!(
                "{}:{:?}:{:?}",
                snapshot_artifacts(Path::new(&b.workspace), &b.outputs)?.hash,
                report.evidence,
                report.status
            ));
            let (fresh, checkpoint_state, checkpoint_goal) =
                state.with_repo(|r| r.checkpoint(&report, &identity, &signature, &s))?;
            s = checkpoint_state;
            g = checkpoint_goal;
            if fresh {
                for path in report.evidence.iter().filter_map(|e|e.strip_prefix("visual-checkpoint:")) {
                    // A snapshot is evidence for human comparison, not an
                    // automatic visual quality verdict or completion signal.
                    if let Err(error)=state.with_repo(|r|r.capture_visual(&state.directory,&g.id,path.trim(),&report.summary,&report.report_id)){
                        eprintln!("[autonomy] visual checkpoint rejected: {error}");
                    }
                }
            }
            if !fresh
                && state.with_repo(|r| r.intents_for(id))?.iter().any(|i| {
                    let p: Value = serde_json::from_str(&i.payload).unwrap_or(Value::Null);
                    p["reportId"] == report.report_id
                        && matches!(
                            i.state,
                            DeliveryState::Accepted
                                | DeliveryState::Finished
                                | DeliveryState::Sending
                                | DeliveryState::Unknown
                        )
                })
            {
                return save(&state, &g, &s);
            }
            // This exact wait completed the preceding model segment. Release its
            // slot before joining the next FIFO turn; keep every writer resource.
            state.with_repo(|r| r.release_model_slots(id, &s.owner_token))?;
            if report.status == ReportStatus::NeedsInput || s.same_step_streak >= 3 {
                return note(
                    &state,
                    &g,
                    &mut s,
                    &format!("需要人工处理：{}", report.summary),
                    Some(Phase::NeedsInput),
                );
            }
            if report.status == ReportStatus::ProposedComplete {
                if state.with_repo(|r| r.needs_acceptance_plan(id))? && report.acceptance_plan.is_none() {
                    if wait.autonomy_report_version(&b.session_id)<2 {
                        return note(&state,&g,&mut s,"当前 MCP 桥未协商验收报告 v2，请更新桥并重新连接后恢复原任务",Some(Phase::NeedsInput));
                    }
                    return dispatch(app,&g,&b,&mut s,Some(request),Some(report));
                }
                g = phase(&state, &g, Phase::Ready)?;
                let control = ControlResponse::new(
                    &g,
                    ControlDirective::Finalize,
                    "冻结新的工作；返回本次最终总结并结束当前回合，不再等待或启动后台写入。".into(),
                );
                let control = serde_json::to_value(control).map_err(|e| e.to_string())?;
                let payload = json!({"kind":"finalize","request":request,"reportId":report.report_id,"control":control});
                let delivery = format!("autonomy:{}", crate::store::gen_id("finalize"));
                state.with_repo(|r| {
                    r.prepare_finalize(
                        id,
                        g.generation,
                        &s.owner_token,
                        &delivery,
                        &payload.to_string(),
                    )
                })?;
                s.finalize_delivery_id = delivery.clone();
                s.last_dispatch_at_ms = now();
                save(&state, &g, &s)?;
                state.with_repo(|r| r.mark_sending(&delivery))?;
                match (|| {
                    let _boundary = dispatch_boundary()?;
                    guard_checkpoint(&b.session_id, &delivery, &request, &control)?;
                    wait.resolve_control_confirmed(&b.session_id, &request, control)
                })() {
                    Ok(Some(_)) => {
                        state.with_repo(|r| r.settle(&delivery, DeliveryState::Accepted))?;
                    }
                    Ok(None) => {
                        state.with_repo(|r| r.settle(&delivery, DeliveryState::NotSent))?;
                        return Err("完成握手未被当前工具调用确认".into());
                    }
                    Err(e) => {
                        state.with_repo(|r| r.settle(&delivery, failed_delivery(&e)))?;
                        return Err(e);
                    }
                }
                s.finalize_sent = true;
                s.last_dispatch_at_ms = now();
                save(&state, &g, &s)?;
                phase(&state, &g, Phase::Quiescing)?;
                return Ok(());
            }
            // Continue always resumes this exact live wait; never starts another turn.
            g = phase(&state, &g, Phase::Ready)?;
            return dispatch(app, &g, &b, &mut s, Some(request), Some(report));
        }
        if s.last_progress_at_ms > 0
            && now() - s.last_progress_at_ms > 1_800_000
            && wait.pending_request_ids(&b.session_id).is_empty()
        {
            return budget_stop(app, &g, &mut s, &b);
        }
        if !wait.pending_request_ids(&b.session_id).is_empty() && !s.bootstrap_sent {
            g = phase(&state, &g, Phase::Ready)?;
            return dispatch(app, &g, &b, &mut s, None, None);
        }
        if !wait.pending_request_ids(&b.session_id).is_empty() && s.bootstrap_sent {
            state.with_repo(|r| r.release_model_slots(id, &s.owner_token))?;
            return note(
                &state,
                &g,
                &mut s,
                "当前等待缺少托管v1报告；请更新MCP桥或核对工具调用",
                Some(Phase::NeedsInput),
            );
        }
        s.message = "原回合执行中，监测有效报告与额度；未重复启动".into();
        return save(&state, &g, &s);
    }
    if s.last_accounted_at_ms > 0
        && matches!(
            g.phase,
            Phase::Running | Phase::Quiescing | Phase::Verifying
        )
    {
        let ended = row
            .extra
            .get("chatgptNativeReceipt")
            .and_then(|v| v["finishedAt"].as_i64())
            .unwrap_or_else(now)
            .max(s.last_accounted_at_ms);
        g = state.with_repo(|r| {
            r.record_active(
                id,
                g.generation,
                ended.saturating_sub(s.last_accounted_at_ms) as u64,
            )
        })?;
    }
    state
        .active_clocks
        .lock()
        .map_err(|_| "autonomy_clock_lock")?
        .remove(id);
    s.last_accounted_at_ms = 0;
    finish_accepted(&state, id)?;
    state.with_repo(|r| r.release_model_slots(id, &s.owner_token))?;
    if s.finalize_sent || g.phase == Phase::Verifying {
        if g.phase != Phase::Quiescing && g.phase != Phase::Verifying {
            g = phase(&state, &g, Phase::Quiescing)?;
        }
        let stopped = quiesce_bound(&store, &wait, &b)?;
        if stopped["writersSettled"] != true {
            if stopped["reason"] == "shared_owner_writers_unproven_macos" {
                return wait_for_shared_macos_reboot(&state, &g, &mut s);
            }
            return note(
                &state,
                &g,
                &mut s,
                "当前共享后台不能证明写入进程全部结束，暂不验收",
                Some(Phase::NeedsInput),
            );
        }
        if g.phase != Phase::Verifying {
            g = phase(&state, &g, Phase::Verifying)?;
        }
        return verify(app, &g, &b, &mut s);
    }
    if s.bootstrap_sent
        && row
            .extra
            .get("chatgptNativeState")
            .and_then(Value::as_str)
            .is_some_and(|v| matches!(v, "failed" | "interrupted"))
    {
        let receipt = row
            .extra
            .get("chatgptNativeReceipt")
            .cloned()
            .unwrap_or(Value::Null);
        if receipt["status"] == "failed"
            && receipt["turnId"].as_str() == Some(s.last_turn_id.as_str())
            && !s.last_turn_id.is_empty()
            && s.recovered_failure_turn != s.last_turn_id
            && retryable_native_failure(&receipt["error"])
        {
            // Accepted, definitively ended original turn: a new same-thread work round
            // is recovery, never a replay of an unknown delivery or a no-report prompt.
            s.recovered_failure_turn = s.last_turn_id.clone();
            s.bootstrap_sent = false;
            s.quota_status = "exhausted".into();
            s.message = "原生回合遇到额度或可恢复服务错误，保留原需求等待真实额度后续跑".into();
            let delay = retry_delay_ms(s.quota_attempt, None, now() as u64);
            s.quota_attempt = s.quota_attempt.saturating_add(1);
            s.next_wake_at_ms = now() + delay as i64;
            save(&state, &g, &s)?;
            g = phase(&state, &g, Phase::WaitingQuota)?;
            {
                let mut gate = state.recovery.lock().map_err(|_| "autonomy_gate_lock")?;
                if gate.goal_id == g.id && gate.generation == g.generation {
                    gate.clear();
                    state.with_repo(|r| {
                        r.set_global("recovery", &serde_json::to_value(&*gate).unwrap())
                    })?;
                }
            }
            release_idle_quota(app, &g, &b, &mut s)?;
            return Ok(());
        }
        return note(
            &state,
            &g,
            &mut s,
            "原生回合失败或被中断；保留原需求与预算，未启动替代回合",
            Some(Phase::NeedsInput),
        );
    }
    if s.bootstrap_sent && s.missing_report_prompts >= 1 {
        return note(
            &state,
            &g,
            &mut s,
            "回合结束仍无有效完成报告，停止自动追问",
            Some(Phase::NeedsInput),
        );
    }

    if matches!(
        g.phase,
        Phase::Attaching | Phase::WaitingQuota | Phase::WaitingResource | Phase::Running
    ) {
        g = phase(&state, &g, Phase::Ready)?;
    }
    dispatch(app, &g, &b, &mut s, None, None)
}
fn normalize_model(v: &mut Value) {
    if v["serviceTier"].is_null() || v["serviceTier"] == "default" {
        v["serviceTier"] = json!("standard");
    }
}
fn retry_at(s: &mut ExecutionState) {
    let delay = retry_delay_ms(s.quota_attempt, None, now() as u64);
    s.quota_attempt = s.quota_attempt.saturating_add(1);
    s.next_wake_at_ms = now() + delay as i64;
}
fn wait_for_shared_macos_reboot(state: &Runtime, g: &Goal, s: &mut ExecutionState) -> Result<()> {
    s.message = "共享 ChatGPT 后台未能证明全部写入已停止，保留项目锁。Mac 完整重启后会重新核对原投递与收束。".into();
    s.next_wake_at_ms = now() + 60_000;
    save(state, g, s)?;
    crate::bridge::request_state_push();
    Ok(())
}
fn failed_delivery(error: &str) -> DeliveryState {
    if native::delivery_unknown(error) {
        DeliveryState::Unknown
    } else {
        DeliveryState::NotSent
    }
}
fn account_time(state: &Runtime, g: &mut Goal, s: &mut ExecutionState) -> Result<()> {
    let mut clocks = state
        .active_clocks
        .lock()
        .map_err(|_| "autonomy_clock_lock")?;
    let elapsed = if let Some(last) = clocks.insert(g.id.clone(), Instant::now()) {
        last.elapsed().as_millis().min(u64::MAX as u128) as u64
    } else if s.last_accounted_at_ms > 0 {
        restart_elapsed_ms(now(), s.last_accounted_at_ms)
    } else {
        0
    };
    if elapsed > 0 {
        *g = state.with_repo(|r| r.record_active(&g.id, g.generation, elapsed))?;
    }
    s.last_accounted_at_ms = now();
    save(state, g, s)
}
fn checkpoint_identity(history: &Value, turn: &str, report: &ExecutionReport) -> Result<String> {
    let expected = serde_json::to_value(report).map_err(|e| e.to_string())?;
    for t in history["turns"].as_array().into_iter().flatten() {
        if t["id"] != turn {
            continue;
        }
        for item in t["items"].as_array().into_iter().flatten() {
            if item["type"] != "mcpToolCall"
                || item["server"] != "linger"
                || !item["tool"]
                    .as_str()
                    .is_some_and(|v| v.ends_with("wait_for_user_input"))
            {
                continue;
            }
            let args = if item["arguments"].is_string() {
                serde_json::from_str(item["arguments"].as_str().unwrap()).unwrap_or(Value::Null)
            } else {
                item["arguments"].clone()
            };
            if args["executionReport"] == expected {
                return item["id"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or("原生工具调用缺少ID".into());
            }
        }
    }
    Err("尚未取得原生回合内工具调用的可信报告证据".into())
}
fn finish_accepted(state: &Runtime, id: &str) -> Result<()> {
    for i in state.with_repo(|r| r.intents_for(id))? {
        if i.state == DeliveryState::Accepted {
            state.with_repo(|r| r.settle(&i.delivery_id, DeliveryState::Finished))?;
        }
    }
    Ok(())
}
fn reconcile(
    state: &Runtime,
    store: &Store,
    wait: &WaitState,
    g: &Goal,
    b: &Binding,
    proof: &Value,
) -> Result<()> {
    for mut i in state.with_repo(|r| r.intents_for(&g.id))? {
        if matches!(i.state, DeliveryState::Sending | DeliveryState::Unknown) {
            let payload: Value =
                serde_json::from_str(&i.payload).map_err(|_| "autonomy_payload_invalid")?;
            if payload["kind"] == "native" {
                if cursor_bound(b) {
                } else if let Some(status) =
                    native::delivery_status(store, wait, &b.session_id, &i.delivery_id)
                {
                    if status["accepted"] == true {
                        i = state
                            .with_repo(|r| r.settle(&i.delivery_id, DeliveryState::Accepted))?;
                    }
                }
            } else if let Some(report) = state.with_repo(|r| r.latest_report(&g.id))? {
                if payload["reportId"] == report.report_id
                    && report.generation == i.generation
                    && report.requirement_revision == i.requirement_revision
                {
                    let expected = if payload["kind"] == "finalize" {
                        serde_json::from_value::<ControlResponse>(payload["control"].clone()).ok()
                    } else {
                        Some(ControlResponse {
                            protocol_version: 1,
                            kind: "controller".into(),
                            goal_id: i.goal_id.clone(),
                            requirement_revision: i.requirement_revision,
                            generation: i.generation,
                            directive: ControlDirective::Continue,
                            text: payload["text"].as_str().unwrap_or("").into(),
                        })
                    };
                    if let Some(expected) = expected {
                        if let Some((turn_id, tool_call_id)) =
                            control_receipt(&proof["history"], &report, &expected)
                        {
                            let identity = NativeIdentity {
                                account_id: g.account_id.clone(),
                                thread_id: g.thread_id.clone(),
                                turn_id,
                                tool_call_id,
                            };
                            if !state.with_repo(|r| r.report(&report, &identity))? {
                                i = state.with_repo(|r| {
                                    r.settle(&i.delivery_id, DeliveryState::Accepted)
                                })?;
                            }
                        }
                    }
                }
            }
        }
        if i.state == DeliveryState::Accepted && proof["active"] != true {
            state.with_repo(|r| r.settle(&i.delivery_id, DeliveryState::Finished))?;
        }
    }
    Ok(())
}
fn cursor_bound(b: &Binding) -> bool {
    b.original_transport == "cursor"
}
fn stop_bound(app: &AppHandle, b: &Binding, g: &Goal, turn: &str) {
    if cursor_bound(b) {
        let wait = app.state::<WaitState>();
        let bridge = app.state::<crate::autochat::LingerBridge>();
        let _ = crate::autochat::session_stop::stop_session_inner(&wait, &bridge, &b.session_id);
        return;
    }
    let _ = native::stop_autonomy(
        &app.state::<Store>(),
        &app.state::<WaitState>(),
        &b.session_id,
        &g.id,
        g.generation,
        turn,
    );
}
fn quiesce_bound(store: &Store, wait: &WaitState, b: &Binding) -> Result<Value> {
    if cursor_bound(b) {
        let busy = wait.is_replying(&b.session_id) || !wait.pending_request_ids(&b.session_id).is_empty();
        return Ok(json!({"writersSettled": !busy}));
    }
    native::quiesce_autonomy(store, wait, &b.session_id)
}
fn cursor_activity_proof(
    app: &AppHandle,
    g: &Goal,
    b: &Binding,
    wait: &WaitState,
    bootstrap_sent: bool,
) -> Result<Value> {
    let pending = !wait.pending_request_ids(&b.session_id).is_empty();
    let replying = wait.is_replying(&b.session_id);
    let active = if pending || replying {
        true
    } else {
        let bridge = app.state::<crate::autochat::LingerBridge>();
        match crate::autochat::probe_running(&bridge, &b.session_id) {
            Ok(Some(running)) => running,
            Ok(None) | Err(_) => bootstrap_sent,
        }
    };
    Ok(json!({
        "threadId": g.thread_id,
        "accountId": g.account_id,
        "permissions": b.permissions,
        "modelOptions": b.model_options,
        "active": active,
        "turnId": b.session_id,
        "ownerGeneration": "cursor",
        "decision": Value::Null,
        "history": {"turns": []}
    }))
}
fn deliver_native(
    app: &AppHandle,
    store: &Store,
    wait: &WaitState,
    b: &Binding,
    text: String,
    images: Vec<Value>,
    delivery: &str,
) -> Result<Value> {
    let _internal = InternalGuard::enter();
    if cursor_bound(b) {
        let _boundary=dispatch_boundary()?;
        guard_delivery(&b.session_id,delivery,&text)?;
        let bridge = app.state::<crate::autochat::LingerBridge>();
        return crate::commands::resolve_or_resume_and_append(
            store,
            wait,
            &bridge,
            &b.session_id,
            text,
            images,
        );
    }
    native::submit_with_delivery(store, wait, &b.session_id, text, images, Some(delivery))
}
fn quota(state: &Runtime, g: &Goal, s: &mut ExecutionState) -> Result<bool> {
    if cursor_quota_allows(&g.account_id) {
        s.quota_attempt = 0;
        return Ok(true);
    }
    let snapshot = match crate::quota::chatgpt_fresh() {
        Ok(v) => v,
        Err(e) => {
            let delay = retry_delay_ms(s.quota_attempt, None, now() as u64);
            s.quota_attempt = s.quota_attempt.saturating_add(1);
            let logged_out=e.contains("未登录") || e.contains("登录已失效");
            s.quota_status=if logged_out{"signed_out"}else{"unavailable"}.into();
            s.message=if logged_out{"请重新登录原账号"}else{"暂时无法核实额度"}.into();
            s.next_wake_at_ms = now() + delay as i64;
            save(state, g, s)?;
            phase(state, g, Phase::WaitingQuota)?;
            return Ok(false);
        }
    };
    let identity = crate::quota::chatgpt_execution_identity();
    let decision = match chatgpt_owner(&identity) {
        Some(owner) if owner == g.owner() && chatgpt_owner(&snapshot) == Some(owner) => evaluate_account_quota(&snapshot, &g.account_id, now()),
        Some(_) => QuotaDecision::AccountMismatch,
        None => QuotaDecision::Unknown("quota_identity_unavailable".into()),
    };
    match decision {
        QuotaDecision::Allowed => {
            s.quota_attempt = 0;
            s.quota_status.clear();
            Ok(true)
        }
        QuotaDecision::Wait { next_at_ms, .. } => {
            s.quota_status="exhausted".into();
            s.message = if s.last_dispatch_at_ms==0 {"目标已保存，等待额度"} else {"等待额度恢复，恢复后自动继续"}.into();
            s.next_wake_at_ms = next_at_ms.min(now() + 60_000).max(now() + 1_000);
            save(state, g, s)?;
            phase(state, g, Phase::WaitingQuota)?;
            let mut gate = state.recovery.lock().map_err(|_| "autonomy_gate_lock")?;
            gate.clear();
            state
                .with_repo(|r| r.set_global("recovery", &serde_json::to_value(&*gate).unwrap()))?;
            if !s.owner_token.is_empty() {
                release_model_slots_if_claimed(&state, g, s)?;
            }
            Ok(false)
        }
        QuotaDecision::Unknown(e) => {
            let next = if e == "quota_model_bucket_requires_mapping" {
                Phase::NeedsInput
            } else {
                Phase::WaitingQuota
            };
            s.quota_status="unavailable".into();
            note(state, g, s, if next==Phase::WaitingQuota{"暂时无法核实额度"}else{&e}, Some(next))?;
            Ok(false)
        }
        QuotaDecision::AccountMismatch => {
            s.quota_status="account_changed".into();
            s.message="请重新登录原账号".into();
            s.next_wake_at_ms=now()+15_000;
            save(state,g,s)?;
            phase(state,g,Phase::WaitingQuota)?;
            Ok(false)
        },
    }
}
fn recovery_available(state: &Runtime, gate: &mut RecoveryGate, g: &Goal) -> Result<bool> {
    if gate.goal_id.is_empty()
        || gate.opened
        || (gate.goal_id == g.id && gate.generation == g.generation)
    {
        return Ok(true);
    }
    if state.with_repo(|r| r.get(&gate.goal_id)).is_ok_and(|v| {
        v.generation != gate.generation
            || v.mode != Mode::Unattended
            || matches!(
                v.phase,
                Phase::WaitingQuota
                    | Phase::NeedsInput
                    | Phase::AwaitingAcceptance
                    | Phase::BudgetExhausted
                    | Phase::Completed
                    | Phase::Cancelled
            )
    }) {
        gate.clear();
        state.with_repo(|r| r.set_global("recovery", &serde_json::to_value(&*gate).unwrap()))?;
        return Ok(true);
    }
    Ok(false)
}
fn has_unsettled_intents(state: &Runtime, id: &str) -> Result<bool> {
    Ok(state
        .with_repo(|r| r.intents_for(id))?
        .iter()
        .any(|i| {
            matches!(
                i.state,
                DeliveryState::Sending | DeliveryState::Unknown | DeliveryState::Accepted
            )
        }))
}
fn waiting_quota_retryable(goal: &Goal, has_unsettled: bool, error: &str) -> bool {
    goal.phase == Phase::WaitingQuota
        && !has_unsettled
        && matches!(
            error,
            "额度缓存不可用" | "autonomy_gate_lock" | "原生所有者锁不可用"
        )
}
fn next_phase_after_retry(current: Phase, has_unsettled: bool, waiting_for_owner: bool) -> Phase {
    if current == Phase::WaitingQuota && !has_unsettled {
        Phase::WaitingQuota
    } else if waiting_for_owner {
        Phase::Attaching
    } else {
        Phase::Reconciling
    }
}
fn clear_stale_owner_token(state: &Runtime, g: &Goal, s: &mut ExecutionState) -> Result<bool> {
    if s.owner_token.is_empty() {
        return Ok(false);
    }
    let claim = state.with_repo(|r| r.claim_token(&g.id))?;
    if claim.is_none() {
        s.owner_token.clear();
        save(state, g, s)?;
        return Ok(true);
    }
    Ok(false)
}
fn release_model_slots_if_claimed(state: &Runtime, g: &Goal, s: &mut ExecutionState) -> Result<bool> {
    if s.owner_token.is_empty() {
        return Ok(false);
    }
    match state.with_repo(|r| r.claim_token(&g.id))? {
        Some((token, generation)) if token == s.owner_token && generation == g.generation => {
            state.with_repo(|r| r.release_model_slots(&g.id, &s.owner_token))?;
            Ok(true)
        }
        None => {
            s.owner_token.clear();
            save(state, g, s)?;
            Ok(false)
        }
        Some(_) => Ok(false),
    }
}
fn release_idle_quota(
    app: &AppHandle,
    g: &Goal,
    b: &Binding,
    s: &mut ExecutionState,
) -> Result<()> {
    let state = runtime(app);
    if !release_model_slots_if_claimed(&state, g, s)? {
        return Ok(());
    }
    if !s.native_active
        && !state.with_repo(|r| r.intents_for(&g.id))?.iter().any(|i| {
            matches!(
                i.state,
                DeliveryState::Prepared
                    | DeliveryState::Sending
                    | DeliveryState::Unknown
                    | DeliveryState::Accepted
            )
        })
    {
        match quiesce_bound(
            &app.state::<Store>(),
            &app.state::<WaitState>(),
            b,
        ) {
            Ok(proof) if proof["writersSettled"] == true => {
                state.with_repo(|r| r.release_current(&g.id, &s.owner_token, g.generation, true))?;
                s.owner_token.clear();
                save(&state, g, s)?;
            }
            Ok(_) => {}
            Err(error) => {
                // Keep WaitingQuota and the unproven claim intact; the next
                // wake tick will re-check quota and retry writer settlement.
                eprintln!("[autonomy] release_idle_quota deferred goal={}: {error}", g.id);
            }
        }
    }
    Ok(())
}
fn admit_model_slot(
    state: &Runtime,
    g: &Goal,
    b: &Binding,
    s: &mut ExecutionState,
    waiting_message: &str,
) -> Result<bool> {
    let base = resources(g, b)?;
    let admission = state.with_repo(|r| {
        *s = r.queue_model_work(&g.id, g.generation, s)?;
        if r.model_queue_head()?.as_deref() != Some(g.id.as_str()) {
            return Ok(false);
        }
        for slot in 0..state.concurrency.load(Ordering::Acquire) {
            let mut all = base.clone();
            all.push(Resource::named(&format!("autonomy-slot:{slot}"))?);
            match r.acquire_for_goal(g, &s.owner_token, &all) {
                Ok(()) => {
                    s.queue_ticket = 0;
                    r.save_runtime(&g.id, g.generation, s)?;
                    return Ok(true);
                }
                Err(e) if e == "autonomy_resource_busy" => {}
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    });
    match admission {
        Err(error) if error == "autonomy_stale_owner" => Ok(false),
        Ok(false) => {
            note(state, g, s, waiting_message, Some(Phase::WaitingResource))?;
            Ok(false)
        }
        result => result,
    }
}
fn dispatch(
    app: &AppHandle,
    g: &Goal,
    b: &Binding,
    s: &mut ExecutionState,
    request: Option<String>,
    report: Option<ExecutionReport>,
) -> Result<()> {
    let state = runtime(app);
    let store = app.state::<Store>();
    let wait = app.state::<WaitState>();
    if !quota(&state, g, s)? {
        release_idle_quota(app, g, b, s)?;
        return Ok(());
    }
    if !g.has_budget() {
        return budget_stop(app, g, s, b);
    }
    let mut gate = state.recovery.lock().map_err(|_| "autonomy_gate_lock")?;
    if !recovery_available(&state, &mut gate, g)? {
        s.queue_ticket = 0;
        return note(&state, g, s, "等待首个恢复任务出现新的真实模型活动", None);
    }
    if state.with_repo(|r| r.has_git_operation_on(Path::new(&b.workspace)))? {
        s.queue_ticket = 0;
        return note(&state, g, s, "等待当前项目的 Git 操作完成", Some(Phase::WaitingResource));
    }
    if !admit_model_slot(&state, g, b, s, "按FIFO等待模型并发槽位")? {
        return Ok(());
    }
    let retry_missing_report = s.bootstrap_sent && request.is_none();
    let goal_images = if report.is_none() && !retry_missing_report {
        state.with_repo(|r| r.goal_images(&g.id))?
    } else {
        Vec::new()
    };
    let staged = if report.is_none() && !retry_missing_report {stage_artifacts(
        Path::new(&b.workspace),
        &g.id,
        &state.directory,
        &b.artifacts,
    )?}else{Vec::new()};
    let staged_images = if !goal_images.is_empty() {
        let refs: Vec<ArtifactRef> = goal_images.iter().map(GoalImage::to_artifact_ref).collect();
        stage_artifacts(Path::new(&b.workspace), &g.id, &state.directory, &refs)?
    } else {
        Vec::new()
    };
    let selected_images = select_dispatch_images(&goal_images);
    let selected_image_ids: Vec<String> = selected_images.iter().map(|img| img.id.clone()).collect();
    let dispatch_images = if !selected_images.is_empty() {
        load_goal_image_payloads(&state.directory, &selected_images)?
    } else {
        Vec::new()
    };
    let preparing = state.with_repo(|r| r.needs_acceptance_plan(&g.id))?;
    let mut control_text = if let Some(report) = &report {
        format!("继续步骤 {}。剩余 {} 轮。", report.step_id, g.max_rounds.saturating_sub(g.rounds_used))
    } else if retry_missing_report {
        format!("上轮未收到有效步骤报告。请核对已完成的工作并补交 executionReport。goalId={}，requirementRevision={}，generation={}，剩余 {} 轮。",g.id,g.requirement_revision,g.generation,g.max_rounds.saturating_sub(g.rounds_used))
    } else {
        let mut prompt = format!("[Linger 主机托管初始化 protocol v1]\n需求：{}\n逻辑goalId={}，requirementRevision={}，generation={}。沿用本会话、项目、权限、模型和付费档位。每步调用 linger.wait_for_user_input(sessionId={})，按工具 schema 提交 executionReport：常规报告用 v1，reportId 唯一、stepId 稳定，附实际进展和证据。续等复用原报告，按 controller 指令继续，finalize 时结束回合。", g.requirement, g.id, g.requirement_revision, g.generation, b.session_id);
        if !staged.is_empty() {
            prompt.push_str(&format!("\n本地输入（不提交或上传 .linger-inputs）：{}", serde_json::to_string(&staged).map_err(|e| e.to_string())?));
        }
        if !staged_images.is_empty() {
            prompt.push_str(&format!(
                "\n目标图片（共 {} 张，已随当前消息附带 {} 张；本地 .linger-inputs 文件路径，不提交或上传）：{}",
                goal_images.len(),
                selected_images.len(),
                serde_json::to_string(&staged_images).map_err(|e| e.to_string())?
            ));
        }
        if !b.checks.is_empty() && !preparing {
            let commands: Vec<_> = b.checks.iter().map(|c| (&c.name, &c.argv)).collect();
            prompt.push_str(&format!("\n验收命令：{}。交付路径：{:?}", serde_json::to_string(&commands).map_err(|e| e.to_string())?, b.outputs));
        }
        if s.manual_preparation_revision==g.requirement_revision {
            prompt.push_str("\n已人工核对准备条件。执行目标并在交付总结中提供实际产出、核对依据和人工验收步骤。");
        }
        if !s.verification_logs.is_empty() {
            prompt.push_str(if s.verification_result["status"] == "failed" { "\n上次主机验收失败，请按记录修复：" } else { "\n上次验收记录：" });
            for line in &s.verification_logs {
                if let Some(log) = serde_json::from_str::<Value>(line).ok().filter(|v| v["stdout"].is_string()) {
                    prompt.push_str(&format!("\n{}", json!({"check":log["check"],"exitCode":log["exitCode"],
                        "timedOut":log["timedOut"],"stdout":log["stdout"],"stderr":log["stderr"]})));
                } else {
                    prompt.push('\n');
                    prompt.push_str(line);
                }
            }
        }
        prompt.push_str("\n页面任务用真实浏览器验证；可在 evidence 附 visual-checkpoint:项目相对PNG路径。最终结果以主机检查为准。");
        prompt
    };
    if preparing && !retry_missing_report && (report.is_none() || report.as_ref().is_some_and(|r|r.status==ReportStatus::ProposedComplete)) {
        if report.is_none() {
            control_text.push_str("\n当前为验收准备阶段。先用 node:test 和 node:assert/strict 写能复现缺失行为的真实检查和正反例，业务实现留到基线核对后。运行 node [--test] check.cjs，检查实际产物；在 protectedInputs 列出检查器及助手文件。");
            if let Some(prior) = state.with_repo(|r| r.global(&format!("acceptance-plan/{}",g.id)))? {
                if prior["requirementRevision"] == json!(g.requirement_revision) {
                    control_text.push_str(&format!("\n旧基线只记录了启动失败。复用已有检查和计划重新提交，由主机复跑：{}",prior["plan"]));
                }
            }
        }
        control_text.push_str("\n准备完成后按工具 schema 发送 v2 proposed_complete 和 acceptancePlan，列明 outputs、checks、criteria 与 steps 的关联。由主机运行基线并进入实现。");
    } else if report.is_none() && !retry_missing_report {
        if let Some(plan) = state.with_repo(|r| r.global(&format!("acceptance-plan/{}",g.id)))? {
            if plan["requirementRevision"] == json!(g.requirement_revision) {
                control_text.push_str(&format!("\n按冻结的 steps 报告，保留检查及断言：{}", plan["plan"]));
            }
        }
    }
    let kind = if request.is_some() {
        "checkpoint"
    } else {
        "native"
    };
    let mut payload = json!({"kind":kind,"text":control_text,"request":request,"reportId":report.as_ref().map(|r|&r.report_id),"missingReportPrompt":retry_missing_report});
    if !selected_image_ids.is_empty() {
        payload["imageIds"] = json!(selected_image_ids);
    }
    let delivery = format!("autonomy:{}", crate::store::gen_id("step"));
    let intent = state.with_repo(|r| {
        r.prepare(
            &g.id,
            g.generation,
            &s.owner_token,
            &delivery,
            &payload.to_string(),
        )
    })?;
    s.last_dispatch_at_ms = now();
    s.last_progress_at_ms = now();
    s.last_accounted_at_ms = now();
    s.bootstrap_sent = true;
    if gate.goal_id.is_empty() {
        gate.begin(
            &g.id,
            g.generation,
            if kind == "native" {
                ""
            } else {
                &s.last_turn_id
            },
        );
    }
    state.with_repo(|r| r.set_global("recovery", &serde_json::to_value(&*gate).unwrap()))?;
    drop(gate);
    save_before_send(&state, g, s, &intent.delivery_id)?;
    let result = if let Some(request) = request {
        let response = ControlResponse::new(g, ControlDirective::Continue, control_text);
        (|| {
            let response = serde_json::to_value(response).map_err(|e| e.to_string())?;
            let _boundary = dispatch_boundary()?;
            guard_checkpoint(&b.session_id, &delivery, &request, &response)?;
            wait.resolve_control_confirmed(&b.session_id, &request, response)
                .map(|v| json!(v.is_some()))
        })()
    } else {
        let _internal = InternalGuard::enter();
        deliver_native(app, &store, &wait, b, control_text, dispatch_images, &delivery)
    };
    match result {
        Ok(v) if v == true => {
            state.with_repo(|r| r.settle(&delivery, DeliveryState::Accepted))?;
            // A valid checkpoint receipt completes the previous work segment.
            if kind == "checkpoint" {
                state.with_repo(|r| r.settle(&delivery, DeliveryState::Finished))?;
            }
            phase(&state, g, Phase::Running)?;
            if retry_missing_report {
                s.missing_report_prompts = s.missing_report_prompts.saturating_add(1);
            }
            s.message = "已确认派发，等待本回合的真实进展".into();
            save(&state, g, s)?;
        }
        Ok(_) => {
            rejected_work(
                &state,
                g,
                s,
                &delivery,
                kind == "checkpoint" || retry_missing_report,
            )?;
            note(
                &state,
                g,
                s,
                "原通道暂未接收，保留原线程等待下一次准入",
                None,
            )?;
        }
        Err(e) => {
            if failed_delivery(&e) == DeliveryState::Unknown {
                state.with_repo(|r| r.settle(&delivery, DeliveryState::Unknown))?;
                note(
                    &state,
                    g,
                    s,
                    &format!("发送结果需核对，未自动重试：{e}"),
                    Some(Phase::Reconciling),
                )?;
            } else {
                rejected_work(
                    &state,
                    g,
                    s,
                    &delivery,
                    kind == "checkpoint" || retry_missing_report,
                )?;
                return Err(e);
            }
        }
    }
    Ok(())
}
fn rejected_work(
    state: &Runtime,
    g: &Goal,
    s: &mut ExecutionState,
    delivery: &str,
    bootstrapped: bool,
) -> Result<()> {
    state.with_repo(|r| r.settle(delivery, DeliveryState::NotSent))?;
    if state.with_repo(|r| r.get(&g.id))?.generation != g.generation {
        return Ok(());
    }
    state.with_repo(|r| r.release_model_slots(&g.id, &s.owner_token))?;
    let mut gate = state.recovery.lock().map_err(|_| "autonomy_gate_lock")?;
    if gate.goal_id == g.id && gate.generation == g.generation && !gate.opened {
        gate.clear();
        state.with_repo(|r| r.set_global("recovery", &serde_json::to_value(&*gate).unwrap()))?;
    }
    s.bootstrap_sent = bootstrapped;
    s.last_accounted_at_ms = 0;
    save(state, g, s)
}
fn budget_stop(app: &AppHandle, g: &Goal, s: &mut ExecutionState, b: &Binding) -> Result<()> {
    let state = runtime(app);
    s.stop_requested = true;
    s.next_wake_at_ms = now() + 1_000;
    s.message = "预算或单回合时间达到上限，停止并保留原需求进度".into();
    save(&state, g, s)?;
    stop_bound(app, b, g, &s.last_turn_id);
    phase(&state, g, Phase::BudgetExhausted)?;
    crate::bridge::request_state_push();
    Ok(())
}
fn repair_preparation(state:&Runtime,g:&Goal,s:&mut ExecutionState,reason:&str)->Result<()> {
    let key=format!("acceptance-recovery/{}-{}",g.id,g.requirement_revision);
    let attempt=state.with_repo(|r|r.recovery_attempt(&key))?;
    if attempt>=3{return note(state,g,s,&format!("验收准备连续失败 {attempt} 次，需要处理：{reason}"),Some(Phase::NeedsInput));}
    s.bootstrap_sent=false;s.finalize_sent=false;s.finalize_delivery_id.clear();s.missing_report_prompts=0;
    s.verification_logs=vec![format!("验收准备失败：{reason}。修复检查器并提交新的验收计划，不要开始业务实现。当前验证目录：{}",s.verification_directory)];
    note(state,g,s,"验收检查器需要修复，沿用当前需求和预算重新准备",Some(Phase::Repair))
}
fn prepare_node_guard(state:&Runtime,draft:&AcceptanceCheck,executable:&Path)->Result<NodeTestGuard>{
    use std::io::Write;
    let program=executable.file_stem().and_then(|s|s.to_str()).unwrap_or_default().to_ascii_lowercase();
    if !matches!(program.as_str(),"node"|"nodejs"){return Err("autonomy_generated_checks_require_node_test".into());}
    let test_file=match draft.argv.as_slice(){[_,file]=>file,[_,flag,file]if flag=="--test"=>file,_=>return Err("autonomy_generated_check_use_node_test_file".into())};
    if !draft.protected_inputs.contains(test_file) || ![".js",".cjs",".mjs"].iter().any(|ext|test_file.ends_with(ext)){return Err("autonomy_generated_check_file_not_protected".into());}
    let directory=state.directory.join("session-autonomy-verifiers");std::fs::create_dir_all(&directory).map_err(|e|e.to_string())?;
    let hash=stable(NODE_VERIFIER_SOURCE);let runner=directory.join(format!("{hash}.cjs"));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&runner){
        Ok(mut file)=>{file.write_all(NODE_VERIFIER_SOURCE.as_bytes()).and_then(|_|file.sync_all()).map_err(|e|e.to_string())?;},
        Err(error)if error.kind()==std::io::ErrorKind::AlreadyExists=>{},
        Err(error)=>return Err(error.to_string()),
    }
    if file_hash(&runner)?!=hash || !runner.canonicalize().map_err(|e|e.to_string())?.starts_with(directory.canonicalize().map_err(|e|e.to_string())?){return Err("autonomy_host_verifier_changed".into());}
    Ok(NodeTestGuard{runner_path:runner.to_string_lossy().into_owned(),runner_sha256:hash,test_file:test_file.clone()})
}
fn start_verification(
    state: &Runtime,
    g: &Goal,
    workspace: &Path,
    s: &mut ExecutionState,
    preparing: bool,
) -> Result<Option<PathBuf>> {
    // Git claims cover the project. A pending log path is neither the project
    // nor evidence that a verifier has started.
    if state.with_repo(|r| r.has_git_operation_on(workspace))? {
        return Ok(None);
    }
    let parent = state.directory.join("session-autonomy-checks").join(&g.id);
    std::fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
    let dir = parent.join(crate::store::gen_id("check"));
    std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
    s.verification_directory = dir.to_string_lossy().into_owned();
    s.message = if preparing {
        "验收准备：原回合及写入已收束，正在验证检查器基线"
    } else {
        "原回合及写入已收束，执行固定的主机验收"
    }.into();
    s.last_accounted_at_ms = now();
    save(state, g, s)?;
    state.active_clocks.lock().map_err(|_| "autonomy_clock_lock")?
        .insert(g.id.clone(), Instant::now());
    Ok(Some(dir))
}

fn verify(app: &AppHandle, g: &Goal, b: &Binding, s: &mut ExecutionState) -> Result<()> {
    let state = runtime(app);
    // A crashed verifier must be proven stopped before preparing another plan.
    if !s.verification_directory.is_empty() {verification_drained(s)?;}
    let preparing=state.with_repo(|r| r.needs_acceptance_plan(&g.id))?;
    let mut prepared=b.clone();
    let mut preparation_report=None;
    let baseline=snapshot_workspace(Path::new(&b.workspace))?.hash;
    if preparing {
        let preparation=(||->Result<String>{
        let report=state.with_repo(|r| r.latest_report(&g.id))?.ok_or("autonomy_acceptance_report_missing")?;
        if report.generation!=g.generation || report.requirement_revision!=g.requirement_revision {return Err("autonomy_stale_acceptance_report".into());}
        let plan=report.acceptance_plan.as_ref().ok_or("autonomy_acceptance_plan_missing")?;
        plan.validate()?;
        prepared.checks.clear();prepared.outputs=plan.outputs.clone();
        for draft in &plan.checks {
            let executable=resolve_executable(&draft.argv[0])?;
            let mut argv=draft.argv.clone();argv[0]=executable.to_string_lossy().into_owned();
            let protected_inputs=draft.protected_inputs.iter().map(|path|Ok(ArtifactRef{label:path.clone(),relative_path:path.clone(),sha256:hash_workspace_file(Path::new(&b.workspace),path)?})).collect::<Result<Vec<_>>>()?;
            let node_guard=Some(prepare_node_guard(&state,draft,&executable)?);
            prepared.checks.push(CheckSpec{name:draft.name.clone(),argv,executable_sha256:Some(executable_hash(&executable)?),timeout_ms:draft.timeout_ms,protected_inputs,node_guard});
        }
        prepared.validate()?;
        Ok(report.report_id)
        })();
        match preparation {
            Ok(report)=>preparation_report=Some(report),
            Err(error)=>return repair_preparation(&state,g,s,&error),
        }
    }
    let remaining = g.max_active_ms.saturating_sub(g.active_ms);
    if remaining == 0 {
        return budget_stop(app, g, s, b);
    }
    let Some(dir) = start_verification(&state, g, Path::new(&b.workspace), s, preparing)? else {
        s.last_accounted_at_ms = 0;
        return note(&state, g, s, "等待当前项目的 Git 操作完成后继续验收", None);
    };
    let mut bounded = prepared.clone();
    // Baseline checks run against source before implementation; declared final
    // outputs may not exist yet. The activated binding retains those outputs.
    if preparing {bounded.outputs.clear();}
    let share = (remaining / bounded.checks.len().max(1) as u64).max(1);
    for check in &mut bounded.checks {
        check.timeout_ms = check.timeout_ms.min(share);
    }
    let generation = g.generation;
    let goal_id = g.id.clone();
    let resource_token = s.owner_token.clone();
    let mut live_goal = g.clone();
    let mut last_observation = Instant::now();
    let result = verify_checks_with_hooks(
        &bounded,
        &dir,
        &b.permissions,
        || {
            let permit = dispatch_boundary()?;
            state.with_repo(|r| {
                let current = r.get(&goal_id)?;
                if current.generation != generation
                    || current.phase != Phase::Verifying
                    || current.mode != Mode::Unattended
                    || r.claim_token(&goal_id)? != Some((resource_token.clone(), generation))
                {
                    return Err("autonomy_stale_verifier".into());
                }
                Ok(())
            })?;
            Ok(permit)
        },
        || {
            let current = state.with_repo(|r| r.get(&goal_id))?;
            if current.generation != generation {
                return Err("autonomy_stale_verifier".into());
            }
            if last_observation.elapsed() >= std::time::Duration::from_secs(1) {
                account_time(&state, &mut live_goal, s)?;
                last_observation = Instant::now();
                if live_goal.phase == Phase::BudgetExhausted {
                    return Err("autonomy_budget_exhausted".into());
                }
            }
            Ok(())
        },
    );
    let current = state.with_repo(|r| r.get(&goal_id))?;
    if current.generation != generation {
        return Ok(());
    }
    if current.phase == Phase::Verifying {
        account_time(&state, &mut live_goal, s)?;
    } else {
        live_goal = current;
    }
    state
        .active_clocks
        .lock()
        .map_err(|_| "autonomy_clock_lock")?
        .remove(&goal_id);
    s.last_accounted_at_ms = 0;
    let g = &live_goal;
    if g.phase == Phase::BudgetExhausted {
        return budget_stop(app, g, s, b);
    }
    let result = result?;
    s.verification_result = serde_json::to_value(&result).map_err(|e| e.to_string())?;
    if g.phase == Phase::BudgetExhausted {
        return budget_stop(app, g, s, b);
    }
    if state.with_repo(|r| r.get(&g.id))?.generation != g.generation {
        return Ok(());
    }
    if let Some(report_id)=preparation_report {
        if let VerificationOutcome::Passed{logs,..}|VerificationOutcome::Failed{logs}=&result {
            let report=state.with_repo(|r|r.latest_report(&g.id))?.ok_or("autonomy_acceptance_report_missing")?;
            if !report.acceptance_plan.as_ref().is_some_and(|plan|plan.has_baseline_reproduction(logs)){
                return repair_preparation(&state,g,s,"检查在实现前没有复现任何业务失败。请提供能检测当前缺失行为的真实断言及正反例；已全部满足的需求不能用空断言或旧回归自动认证。");
            }
            state.with_repo(|r| r.activate_acceptance(&g.id,g.generation,&s.owner_token,&report_id,&prepared,&baseline,logs))?;
            crate::bridge::request_state_push();
            return Ok(());
        }
        if let VerificationOutcome::NeedsInput{reason}=&result {
            if reason=="node_guard_invalid_or_empty_checks" || reason.starts_with("验收环境失败") {
                return repair_preparation(&state,g,s,reason);
            }
        }
        return note(&state,g,s,&format!("验收准备未能完成基线核对：{}",serde_json::to_string(&result).unwrap_or_default()),Some(Phase::NeedsInput));
    }
    s.result_revision=g.requirement_revision;
    s.result_turn_id=s.last_turn_id.clone();
    let store = app.state::<Store>();
    s.result_message_id = if cursor_bound(b) {
        state.with_repo(|r| r.latest_report(&g.id))?
            .filter(|report| report.status == ReportStatus::ProposedComplete && report.generation == g.generation
                && report.requirement_revision == g.requirement_revision)
            .and_then(|report| cursor_result_message(&store, b, &report))
    } else {
        result_message(&store, b, &s.result_turn_id)
    }.unwrap_or_default();
    s.result_summary=state.with_repo(|repo|repo.latest_progress(g))?
        .and_then(|report|report["summary"].as_str().map(str::to_owned)).unwrap_or_default();
    match result {
        VerificationOutcome::Passed {
            artifact_hash,
            logs,
        } => {
            s.accepted_artifact_hash = artifact_hash;
            s.verification_logs = logs;
            (s.result_paths, s.result_links) = crate::artifacts::publish_goal_outputs(
                Path::new(&b.workspace), &b.outputs, &s.accepted_artifact_hash,
            )?.into_iter().unzip();
            note(&state, g, s, "主机验收通过，需求已完成", None)?;
            state.with_repo(|r| {
                r.complete(
                    &g.id,
                    g.generation,
                    &s.owner_token,
                    &s.accepted_artifact_hash,
                )
            })?;
        }
        VerificationOutcome::Failed { logs } => {
            s.verification_logs = logs;
            s.bootstrap_sent = false;
            s.finalize_sent = false;
            s.finalize_delivery_id.clear();
            s.missing_report_prompts = 0;
            note(&state, g, s, "业务验收失败，沿用原需求和预算自动修复", None)?;
            phase(&state, g, Phase::Repair)?;
        }
        VerificationOutcome::NeedsInput { reason } => {
            let next = prepare_manual_acceptance(s, &reason, || {
                let workspace = Path::new(&b.workspace);
                verify_outputs_present(workspace, &b.outputs)?;
                let hash = snapshot_artifacts(workspace, &b.outputs)?.hash;
                let (paths, links) = crate::artifacts::publish_goal_outputs(
                    workspace, &b.outputs, &hash,
                )?.into_iter().unzip();
                Ok((hash, paths, links))
            })?;
            let message = if next == Phase::AwaitingAcceptance {
                format!("等待人工验收或原权限runner：{reason}")
            } else {
                format!("验收受阻：{reason}")
            };
            note(&state, g, s, &message, Some(next))?;
        }
        VerificationOutcome::Stale { reason } => {
            note(
                &state,
                g,
                s,
                &format!("验收期间产物变化，旧证据作废：{reason}"),
                Some(Phase::NeedsInput),
            )?;
        }
    }
    crate::bridge::request_state_push();
    Ok(())
}

/// Only an explicitly requested manual acceptance can expose outputs.
/// Other verifier blockers may mean files are missing or still being written.
fn prepare_manual_acceptance(
    state: &mut ExecutionState,
    reason: &str,
    publish: impl FnOnce() -> Result<(String, Vec<String>, Vec<String>)>,
) -> Result<Phase> {
    if !matches!(reason, "manual_acceptance_required" | "native_permission_runner_required") {
        state.accepted_artifact_hash.clear();
        state.result_paths.clear();
        state.result_links.clear();
        return Ok(Phase::NeedsInput);
    }
    let (hash, paths, links) = publish()?;
    state.accepted_artifact_hash = hash;
    state.result_paths = paths;
    state.result_links = links;
    Ok(Phase::AwaitingAcceptance)
}

/// Prepared is the sole crash state that may be automatically retried: no
/// external effect has crossed its durable sending boundary yet.
fn replay_prepared(
    app: &AppHandle,
    g: &Goal,
    b: &Binding,
    s: &mut ExecutionState,
    proof: &Value,
    i: &Intent,
) -> Result<()> {
    let state = runtime(app);
    let wait = app.state::<WaitState>();
    let store = app.state::<Store>();
    let payload: Value =
        serde_json::from_str(&i.payload).map_err(|_| "autonomy_payload_invalid")?;
    if i.generation != g.generation || i.requirement_revision != g.requirement_revision {
        state.with_repo(|r| r.settle(&i.delivery_id, DeliveryState::Cancelled))?;
        return Ok(());
    }
    let kind = payload["kind"].as_str().ok_or("autonomy_payload_invalid")?;
    let request = payload["request"].as_str().unwrap_or("");
    if kind != "native" {
        let Some((current, report, supported)) = wait.autonomy_front(&b.session_id) else {
            return note(
                &state,
                g,
                s,
                "等待原报告重新连接；未发送的意图保持原ID",
                None,
            );
        };
        if !supported {
            return Err("原桥不支持托管协议v1".into());
        }
        if current != request || report["reportId"] != payload["reportId"] {
            state.with_repo(|r| r.settle(&i.delivery_id, DeliveryState::Cancelled))?;
            return Ok(());
        }
    } else if proof["active"] == true && wait.pending_request_ids(&b.session_id).is_empty() {
        return note(&state, g, s, "原回合仍在执行，未发送的意图等待原通道", None);
    }
    if i.work_round && !quota(&state, g, s)? {
        return Ok(());
    }
    let current = if matches!(g.phase, Phase::Ready | Phase::Repair) {
        g.clone()
    } else {
        phase(&state, g, Phase::Ready)?
    };
    let g = &current;
    if i.work_round {
        if state.with_repo(|r| r.has_git_operation_on(Path::new(&b.workspace)))? {
            s.queue_ticket = 0;
            return note(&state, g, s, "等待当前项目的 Git 操作完成", Some(Phase::WaitingResource));
        }
        let mut gate = state.recovery.lock().map_err(|_| "autonomy_gate_lock")?;
        if !recovery_available(&state, &mut gate, g)? {
            s.queue_ticket = 0;
            return note(&state, g, s, "等待恢复试运行的真实模型进展", None);
        }
        if gate.goal_id.is_empty() {
            gate.begin(
                &g.id,
                g.generation,
                if kind == "native" {
                    ""
                } else {
                    proof["turnId"].as_str().unwrap_or("")
                },
            );
            state
                .with_repo(|r| r.set_global("recovery", &serde_json::to_value(&*gate).unwrap()))?;
        }
        drop(gate);
        // Clear any pre-crash slot before re-admitting (supports nonzero slots and lowered concurrency).
        let _ = state.with_repo(|r| r.release_model_slots(&g.id, &s.owner_token));
        if !admit_model_slot(&state, g, b, s, "按FIFO等待可恢复意图的模型槽位")? {
            return Ok(());
        }
    }
    stage_artifacts(
        Path::new(&b.workspace),
        &g.id,
        &state.directory,
        &b.artifacts,
    )?;
    let goal_images = state.with_repo(|r| r.goal_images(&g.id))?;
    if !goal_images.is_empty() {
        let refs: Vec<ArtifactRef> = goal_images.iter().map(GoalImage::to_artifact_ref).collect();
        stage_artifacts(Path::new(&b.workspace), &g.id, &state.directory, &refs)?;
    }
    let replay_images = if kind == "native" {
        if let Some(ids) = payload["imageIds"].as_array().filter(|arr| !arr.is_empty()) {
            let mut chosen = Vec::with_capacity(ids.len());
            for id_value in ids {
                let target_id = id_value.as_str().ok_or("autonomy_payload_invalid")?;
                let found = goal_images
                    .iter()
                    .find(|img| img.id == target_id)
                    .cloned()
                    .ok_or("autonomy_image_not_found")?;
                chosen.push(found);
            }
            load_goal_image_payloads(&state.directory, &chosen)?
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    if kind == "finalize" {
        s.finalize_delivery_id = i.delivery_id.clone();
    }
    s.last_dispatch_at_ms = now();
    s.last_accounted_at_ms = now();
    if i.work_round {
        s.bootstrap_sent = true;
    }
    save_before_send(&state, g, s, &i.delivery_id)?;
    let result = if kind == "native" {
        let _internal = InternalGuard::enter();
        deliver_native(
            app,
            &store,
            &wait,
            b,
            payload["text"]
                .as_str()
                .ok_or("autonomy_payload_invalid")?
                .into(),
            replay_images,
            &i.delivery_id,
        )
    } else {
        (|| {
            let control = if kind == "finalize" {
                payload["control"].clone()
            } else {
                serde_json::to_value(ControlResponse::new(
                    g,
                    ControlDirective::Continue,
                    payload["text"]
                        .as_str()
                        .ok_or("autonomy_payload_invalid")?
                        .into(),
                ))
                .map_err(|e| e.to_string())?
            };
            let _boundary = dispatch_boundary()?;
            guard_checkpoint(&b.session_id, &i.delivery_id, request, &control)?;
            wait.resolve_control_confirmed(&b.session_id, request, control)
                .map(|v| json!(v.is_some()))
        })()
    };
    match result {
        Ok(v) if v == true => {
            state.with_repo(|r| r.settle(&i.delivery_id, DeliveryState::Accepted))?;
            if kind == "checkpoint" {
                state.with_repo(|r| r.settle(&i.delivery_id, DeliveryState::Finished))?;
            }
            if kind == "finalize" {
                s.finalize_sent = true;
                phase(&state, g, Phase::Quiescing)?;
            } else {
                phase(&state, g, Phase::Running)?;
            }
            if payload["missingReportPrompt"] == true {
                s.missing_report_prompts = s.missing_report_prompts.saturating_add(1);
            }
            note(
                &state,
                g,
                s,
                "已按原ID恢复未发送意图，并取得原通道确认",
                None,
            )?;
        }
        Ok(_) => {
            if i.work_round {
                rejected_work(
                    &state,
                    g,
                    s,
                    &i.delivery_id,
                    kind == "checkpoint" || payload["missingReportPrompt"] == true,
                )?;
            } else {
                state.with_repo(|r| r.settle(&i.delivery_id, DeliveryState::NotSent))?;
            }
        }
        Err(e) => {
            if failed_delivery(&e) == DeliveryState::NotSent {
                if i.work_round {
                    rejected_work(
                        &state,
                        g,
                        s,
                        &i.delivery_id,
                        kind == "checkpoint" || payload["missingReportPrompt"] == true,
                    )?;
                } else {
                    state.with_repo(|r| r.settle(&i.delivery_id, DeliveryState::NotSent))?;
                }
                return Err(e);
            }
            state.with_repo(|r| r.settle(&i.delivery_id, DeliveryState::Unknown))?;
            note(
                &state,
                g,
                s,
                &format!("投递需核对：{e}"),
                Some(Phase::Reconciling),
            )?;
        }
    }
    Ok(())
}

fn resource_wait_message(
    _app: &AppHandle,
    state: &Runtime,
    goal_id: &str,
    base: &[Resource],
    _workspace: &str,
) -> String {
    let Ok(blockers) = state.with_repo(|r| r.blocking_owners(goal_id, base)) else {
        return "等待项目资源释放".into();
    };
    let Some(owner) = blockers.first() else {
        return "等待项目资源释放".into();
    };
    let suffix = if blockers.len() > 1 {
        format!("（另有 {} 项资源占用）", blockers.len() - 1)
    } else {
        String::new()
    };
    let primary = if owner.starts_with("git:") {
        "等待当前项目的 Git 操作完成".into()
    } else if let Ok((other_goal, other_binding)) =
        state.with_repo(|r| Ok((r.get(owner)?, r.binding(owner)?)))
    {
        let label = other_binding
            .as_ref()
            .and_then(|binding| {
                _app.state::<Store>().read(|d| {
                    d.sessions
                        .sessions
                        .iter()
                        .find(|row| row.id == binding.session_id)
                        .and_then(|row| {
                            let t = row.title.trim();
                            (!t.is_empty()).then(|| t.to_string())
                        })
                })
            })
            .unwrap_or_else(|| {
                let mut chars = other_goal.requirement.trim().chars();
                let preview: String = chars.by_ref().take(24).collect();
                if chars.next().is_some() {
                    format!("{preview}…")
                } else {
                    preview
                }
            });
        let phase = match other_goal.phase {
            Phase::Running => "执行中",
            Phase::Quiescing => "收尾中",
            Phase::Verifying => "验收中",
            Phase::Repair => "修复中",
            Phase::NeedsInput => "需要处理",
            Phase::WaitingQuota => "等待额度",
            Phase::WaitingResource => "等待资源",
            Phase::Paused => "已暂停",
            _ => "未释放",
        };
        format!("等待另一个自动执行任务释放共同资源（「{label}」· {phase}）")
    } else {
        format!("等待项目资源释放（占用方：{owner}）")
    };
    format!("{primary}{suffix}")
}

fn resources(g: &Goal, b: &Binding) -> Result<Vec<Resource>> {
    let mut all = vec![Resource::named(&format!("thread:{}:{}", g.account_id, g.thread_id))?];
    for key in &b.shared_resources {
        all.push(Resource::named(&format!("project-shared:{key}"))?);
    }
    Ok(all)
}

pub(super) fn verification_drained(s: &ExecutionState) -> Result<()> {
    if s.verification_directory.is_empty() {
        return Err("尚无主机验收记录".into());
    }
    let path = Path::new(&s.verification_directory);
    if !path.is_dir() {
        return if matches!(
            s.verification_result["reason"].as_str(),
            Some(
                "manual_acceptance_required"
                    | "native_permission_runner_required"
                    | "verifier_changed"
            )
        ) {
            Ok(())
        } else {
            Err("验收进程记录缺失，不能证明写入收束".into())
        };
    }
    for entry in std::fs::read_dir(path).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.extension().and_then(|v| v.to_str()) != Some("json") {
            continue;
        }
        let record: Value =
            serde_json::from_slice(&std::fs::read(path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        if !named_job_drained(record["jobName"].as_str().ok_or("验收进程证明缺失")?)? {
            return Err("验收子进程尚未证明停止".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod dispatch_durability_tests {
    use super::*;

    #[test]
    fn failed_local_save_preserves_prepared_delivery_for_restart() {
        let directory = tempfile::tempdir().unwrap();
        let state = Runtime::open(directory.path());
        let goal = state.with_repo(|repo| {
            let goal = Goal::new("goal", "account", "thread", "verify dispatch")?;
            repo.create("create", &goal)?;
            let goal = repo.set_mode(&goal.id, goal.control_revision, Mode::Unattended)?;
            let goal = repo.transition(&goal.id, goal.generation, Phase::Ready)?;
            repo.acquire(&goal.id, "lease", goal.generation, &[Resource::named("writer")?])?;
            repo.prepare(&goal.id, goal.generation, "lease", "delivery", r#"{"kind":"native"}"#)?;
            Ok(goal)
        }).unwrap();
        let runtime = ExecutionState { bootstrap_sent: true, ..Default::default() };
        let db = rusqlite::Connection::open(directory.path().join("session_autonomy.db")).unwrap();
        db.execute_batch("CREATE TRIGGER fixture_fail_save BEFORE INSERT ON runtime
            BEGIN SELECT RAISE(ABORT,'fixture local save failed'); END;").unwrap();
        assert!(save_before_send(&state, &goal, &runtime, "delivery").is_err());
        drop(state);

        let state = Runtime::open(directory.path());
        state.with_repo(|repo| {
            assert_eq!(repo.intents_for(&goal.id)?[0].state, DeliveryState::Prepared);
            assert_eq!(repo.get(&goal.id)?.rounds_reserved, 1);
            assert!(!repo.runtime(&goal.id)?.bootstrap_sent);
            Ok(())
        }).unwrap();
        db.execute_batch("DROP TRIGGER fixture_fail_save").unwrap();
        save_before_send(&state, &goal, &runtime, "delivery").unwrap();
        state.with_repo(|repo| {
            assert!(repo.runtime(&goal.id)?.bootstrap_sent);
            assert_eq!(repo.intents_for(&goal.id)?[0].state, DeliveryState::Sending);
            repo.settle("delivery", DeliveryState::Unknown)?;
            assert_eq!(repo.get(&goal.id)?.rounds_reserved, 1);
            Ok(())
        }).unwrap();
    }
}


#[cfg(test)]
mod verification_result_tests {
    use super::*;

    #[test]
    fn git_wait_precedes_log_creation_and_verification_clock() -> Result<()> {
        let profile = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let state = Runtime::open(profile.path());
        let goal = Goal::new("verify", "account", "thread", "test")?;
        let mut run = ExecutionState::default();
        state.with_repo(|r| {
            r.create("create", &goal)?;
            r.acquire("git:pending", "token", 1, &[Resource::directory(project.path())?])
        })?;
        assert!(start_verification(&state, &goal, project.path(), &mut run, true)?.is_none());
        assert!(!profile.path().join("session-autonomy-checks").exists());
        assert!(run.verification_directory.is_empty());
        assert_eq!(run.last_accounted_at_ms, 0);
        assert!(state.active_clocks.lock().unwrap().is_empty());

        state.with_repo(|r| r.release("git:pending", "token", true))?;
        let dir = start_verification(&state, &goal, project.path(), &mut run, true)?.unwrap();
        assert!(dir.is_dir());
        let saved = state.with_repo(|r| r.runtime(&goal.id))?;
        assert_eq!(Path::new(&saved.verification_directory), dir);
        assert!(saved.last_accounted_at_ms > 0);
        assert!(state.active_clocks.lock().unwrap().contains_key(&goal.id));
        verification_drained(&saved)?;
        std::fs::remove_dir(&dir).unwrap();
        assert!(verification_drained(&saved).is_err());
        Ok(())
    }

    #[test]
    fn failed_verification_setup_never_publishes_a_missing_directory() -> Result<()> {
        let profile = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let state = Runtime::open(profile.path());
        let goal = Goal::new("verify", "account", "thread", "test")?;
        state.with_repo(|r| r.create("create", &goal))?;
        let mut run = ExecutionState::default();
        std::fs::write(profile.path().join("session-autonomy-checks"), b"blocked").unwrap();
        assert!(start_verification(&state, &goal, project.path(), &mut run, false).is_err());
        assert!(run.verification_directory.is_empty());
        assert!(state.with_repo(|r| r.runtime(&goal.id))?.verification_directory.is_empty());
        assert!(state.active_clocks.lock().unwrap().is_empty());
        Ok(())
    }

    #[test]
    fn blocked_verifier_does_not_publish_outputs_or_mask_its_reason() {
        let mut state = ExecutionState::default();
        for reason in ["check_writers_unsettled", "verifier_changed"] {
            state.verification_result = json!({"status":"needs_input","reason":reason});
            state.accepted_artifact_hash = "old".into();
            state.result_paths = vec!["old.txt".into()];
            state.result_links = vec!["old-link".into()];
            let phase = prepare_manual_acceptance(&mut state, reason, || {
                panic!("a blocked verifier must not read or publish outputs")
            }).unwrap();
            assert_eq!(phase, Phase::NeedsInput);
            assert_eq!(state.verification_result["reason"], reason);
            assert!(state.accepted_artifact_hash.is_empty());
            assert!(state.result_paths.is_empty());
            assert!(state.result_links.is_empty());
        }
        for reason in ["manual_acceptance_required", "native_permission_runner_required"] {
            assert_eq!(prepare_manual_acceptance(&mut state, reason, || {
                Err("fixture output missing".into())
            }).unwrap_err(), "fixture output missing");
            assert_eq!(prepare_manual_acceptance(&mut state, reason, || {
                Ok(("hash".into(), vec!["result.txt".into()], vec!["artifact-link".into()]))
            }).unwrap(), Phase::AwaitingAcceptance);
            assert_eq!(state.accepted_artifact_hash, "hash");
            assert_eq!(state.result_paths, vec!["result.txt"]);
            assert_eq!(state.result_links, vec!["artifact-link"]);
        }
    }
}

#[cfg(test)]
mod waiting_quota_restart_tests {
    use super::*;

    #[test]
    fn waiting_quota_survives_restart_clears_stale_token_and_preserves_phase_on_retry() {
        let directory = tempfile::tempdir().unwrap();
        let wake_at = now() + 45_000;
        let goal_id = "wait-quota-restart";
        {
            let state = Runtime::open(directory.path());
            state.with_repo(|repo| {
                let goal = Goal::new(goal_id, "acct-1", "thread-1", "等到额度刷新自动执行")?;
                repo.create("create-wq", &goal)?;
                let goal = repo.set_mode(goal_id, goal.control_revision, Mode::Unattended)?;
                let goal = repo.transition(goal_id, goal.generation, Phase::WaitingQuota)?;
                let runtime = ExecutionState {
                    quota_status: "exhausted".into(),
                    quota_attempt: 2,
                    next_wake_at_ms: wake_at,
                    owner_token: "stale-claim-after-crash".into(),
                    message: "目标已保存，等待额度".into(),
                    ..Default::default()
                };
                repo.save_runtime(goal_id, goal.generation, &runtime)?;
                let mut gate = RecoveryGate::default();
                gate.begin(goal_id, goal.generation, "");
                repo.set_global("recovery", &serde_json::to_value(gate).unwrap())?;
                Ok(())
            }).unwrap();
        }

        // Simulate full Linger client restart by reopening the DB cleanly.
        let reopened = Runtime::open(directory.path());
        let (goal, mut run) = reopened.with_repo(|repo| {
            Ok((repo.get(goal_id)?, repo.runtime(goal_id)?))
        }).unwrap();
        assert_eq!(goal.phase, Phase::WaitingQuota);
        assert_eq!(goal.mode, Mode::Unattended);
        assert_eq!(run.quota_status, "exhausted");
        assert_eq!(run.next_wake_at_ms, wake_at);
        assert_eq!(has_unsettled_intents(&reopened, goal_id).unwrap(), false);

        // A stale owner_token with no backing claim must clear instead of
        // crashing release_model_slots and pushing WaitingQuota into NeedsInput.
        assert!(!release_model_slots_if_claimed(&reopened, &goal, &mut run).unwrap());
        assert!(run.owner_token.is_empty());
        assert!(reopened.with_repo(|repo| repo.runtime(goal_id)).unwrap().owner_token.is_empty());

        // Transient retry errors while idle in WaitingQuota keep WaitingQuota.
        assert!(waiting_quota_retryable(&goal, false, "额度缓存不可用"));
        assert!(!waiting_quota_retryable(&goal, true, "额度缓存不可用"));
        assert_eq!(next_phase_after_retry(Phase::WaitingQuota, false, false), Phase::WaitingQuota);
        assert_eq!(next_phase_after_retry(Phase::WaitingQuota, false, true), Phase::WaitingQuota);
        assert_eq!(next_phase_after_retry(Phase::WaitingQuota, true, false), Phase::Reconciling);

        // Recovery gate pointing at a WaitingQuota goal must not block other goals.
        let mut gate: RecoveryGate = reopened.with_repo(|repo| {
            Ok(repo.global("recovery")?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
        }).unwrap();
        let other = Goal::new("other-goal", "acct-1", "thread-2", "another").unwrap();
        assert!(recovery_available(&reopened, &mut gate, &other).unwrap());
        assert!(gate.goal_id.is_empty());
    }

    #[test]
    fn autonomy_and_legacy_writers_do_not_block_each_other_or_same_workspace() {
        let directory = tempfile::tempdir().unwrap();
        let state = Runtime::open(directory.path());
        assert_eq!(state.concurrency.load(Ordering::Acquire), 4);
        state.with_repo(|repo| repo.set_global("concurrency", &json!(8))).unwrap();
        assert_eq!(Runtime::open(directory.path()).concurrency.load(Ordering::Acquire), 8);
        state.with_repo(|repo| repo.set_global("concurrency", &json!(9))).unwrap();
        assert_eq!(Runtime::open(directory.path()).concurrency.load(Ordering::Acquire), 4);

        let workspace = directory.path().to_string_lossy().into_owned();
        let make_binding = |session: &str, shared_resources: Vec<String>| Binding {
            session_id: session.into(),
            workspace: workspace.clone(),
            permissions: Value::Null,
            model_options: Value::Null,
            original_transport: "silent".into(),
            shared_resources,
            outputs: vec![],
            checks: vec![],
            artifacts: vec![],
        };

        let first = Goal::new("g1", "acct", "thread-1", "task 1").unwrap();
        let second = Goal::new("g2", "acct", "thread-2", "task 2").unwrap();
        let dup_thread = Goal::new("g3", "acct", "thread-1", "dup thread").unwrap();
        let first_shared = Goal::new("g4", "acct", "thread-4", "shared a").unwrap();
        let second_shared = Goal::new("g5", "acct", "thread-5", "shared b").unwrap();
        state.with_repo(|repo| {
            let wf_fence = Resource::Fence { domain: "workspace-writers".into(), shared: false };
            repo.acquire("legacy-workflows", "legacy-workflows", 0, &[wf_fence])?;
            for goal in [&first, &second, &first_shared, &second_shared] {
                repo.create(&format!("create-{}", goal.id), goal)?;
            }
            assert!(repo.create("create-g3", &dup_thread).unwrap_err().contains("UNIQUE constraint failed"));
            let r1 = resources(&first, &make_binding("s1", vec![]))?;
            let r2 = resources(&second, &make_binding("s2", vec![]))?;
            repo.acquire(&first.id, "lease-1", first.generation, &r1)?;
            repo.acquire(&second.id, "lease-2", second.generation, &r2)?;

            let r_dup = resources(&dup_thread, &make_binding("s3", vec![]))?;
            assert_eq!(
                repo.acquire(&dup_thread.id, "lease-3", dup_thread.generation, &r_dup).unwrap_err(),
                "autonomy_resource_busy"
            );

            let r4 = resources(&first_shared, &make_binding("s4", vec!["db".into()]))?;
            let r5 = resources(&second_shared, &make_binding("s5", vec!["db".into()]))?;
            repo.acquire(&first_shared.id, "lease-4", first_shared.generation, &r4)?;
            assert_eq!(
                repo.acquire(&second_shared.id, "lease-5", second_shared.generation, &r5).unwrap_err(),
                "autonomy_resource_busy"
            );

            // H2: releasing a nonzero autonomy-slot allows re-admitting slot 0 without autonomy_owner_already_claimed.
            let mut slot3 = r1.clone();
            slot3.push(Resource::named("autonomy-slot:3")?);
            repo.acquire(&first.id, "lease-1", first.generation, &slot3)?;
            repo.release_model_slots(&first.id, "lease-1")?;
            let mut slot0 = r1.clone();
            slot0.push(Resource::named("autonomy-slot:0")?);
            repo.acquire(&first.id, "lease-1", first.generation, &slot0)?;

            // H3: active git_delivery directory lock is detected.
            assert!(!repo.has_git_operation_on(Path::new(&workspace))?);
            repo.acquire("git:op-1", "git-tok", 1, &[Resource::directory(Path::new(&workspace))?])?;
            assert!(repo.has_git_operation_on(Path::new(&workspace))?);
            repo.release("git:op-1", "git-tok", true)?;
            assert!(!repo.has_git_operation_on(Path::new(&workspace))?);

            // M1: model_queue_head skips a goal waiting for a manual turn.
            let g1 = repo.set_mode(&first.id, first.control_revision, Mode::Unattended)?;
            let g1 = repo.transition(&g1.id, g1.generation, Phase::Ready)?;
            let g2 = repo.set_mode(&second.id, second.control_revision, Mode::Unattended)?;
            let g2 = repo.transition(&g2.id, g2.generation, Phase::Ready)?;
            repo.release(&first.id, "lease-1", true)?;
            repo.release(&second.id, "lease-2", true)?;
            repo.acquire(&g1.id, "q-1", g1.generation, &r1)?;
            repo.acquire(&g2.id, "q-2", g2.generation, &r2)?;
            let mut s1 = ExecutionState { wait_for_manual_turn: true, ..Default::default() };
            let mut s2 = ExecutionState::default();
            s1 = repo.queue_model_work(&g1.id, g1.generation, &s1)?;
            s2 = repo.queue_model_work(&g2.id, g2.generation, &s2)?;
            assert!(s1.queue_ticket < s2.queue_ticket);
            assert_eq!(repo.model_queue_head()?.as_deref(), Some(g2.id.as_str()));
            Ok(())
        }).unwrap();
    }
}
