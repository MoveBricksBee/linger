//! Single-owner orchestration over actual native sessions, protected checks and delivery gates.
use super::{
    candidates::transaction,
    controller as c,
    native_client::Client,
    native_env::Environment,
    native_plan,
    native_quality::Worker,
    native_service::{update, Job},
    pipeline, quality,
    repository::Repository,
    run_types::*,
    types::{Capability, Request},
    Result,
};
use serde_json::json;
use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
fn now() -> u64 {
    crate::store::now_ms().max(0) as u64
}
fn requirements(text: &str) -> Vec<Requirement> {
    let mut values = vec![];
    let mut chunk = String::new();
    for c in text.chars() {
        if chunk.len() + c.len_utf8() > 3800 {
            values.push(Requirement {
                id: format!("AC-{:02}", values.len() + 1),
                text: std::mem::take(&mut chunk),
            });
        }
        chunk.push(c);
    }
    if !chunk.is_empty() {
        values.push(Requirement {
            id: format!("AC-{:02}", values.len() + 1),
            text: chunk,
        });
    }
    values
}
fn bounded(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1
    }
    text[..end].to_string()
}
struct Heartbeat {
    end: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Heartbeat {
    fn drop(&mut self) {
        self.end.store(true, Ordering::Release);
        if let Some(t) = self.handle.take() {
            let _ = t.join();
        }
    }
}
fn heartbeat(path: &Path, owner: String, epoch: u64, stop: Arc<AtomicBool>) -> Heartbeat {
    let path = path.to_path_buf();
    let end = Arc::new(AtomicBool::new(false));
    let done = end.clone();
    let handle = std::thread::spawn(move || {
        let Ok(mut repo) = Repository::open(&path) else {
            stop.store(true, Ordering::Release);
            return;
        };
        while !done.load(Ordering::Acquire) {
            if transaction(&mut repo, |tx| c::renew_owner(tx, &owner, epoch, now())).is_err() {
                stop.store(true, Ordering::Release);
                break;
            }
            for _ in 0..10 {
                if done.load(Ordering::Acquire) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    });
    Heartbeat {
        end,
        handle: Some(handle),
    }
}
pub(super) fn bind_started_run(
    repo: &mut Repository,
    job: &mut Job,
    host: &c::HostToken,
    run_id: &str,
    started_at: u64,
) -> Result<()> {
    let mut bound = job.clone();
    bound.run_id = Some(run_id.into());
    transaction(repo, |tx| {
        let mut run = c::get(tx, run_id)?;
        run.attempts_used = bound.model_calls;
        c::save(
            tx,
            &mut run,
            "planning_completed",
            json!({"modelCalls":bound.model_calls}),
        )?;
        c::start(tx, host, run_id, started_at)?;
        let mut run = c::get(tx, run_id)?;
        run.started_at_ms = Some(bound.started_at_ms);
        c::save(
            tx,
            &mut run,
            "goal_budget_bound",
            json!({"goalStartedAtMs":bound.started_at_ms}),
        )?;
        super::native_service::save(tx, &bound)
    })?;
    *job = bound;
    Ok(())
}
/// The caller has freshly certified the native adapter while holding the window
/// lease, whose acquisition proves all previously registered writer Jobs drained.
pub(super) fn recover_existing_run(
    repo: &mut Repository,
    host: &c::HostToken,
    run_id: &str,
    recovered_at: u64,
) -> Result<TeamRun> {
    let run = transaction(repo, |tx| c::get(tx, run_id))?;
    if run.status == RunStatus::Cancelled || run.delivered() {
        return Ok(run);
    }
    let active = super::candidates::active_path(repo, &run)?;
    let actual = super::workspace::scan(&active)?;
    if !actual.excluded.is_empty() {
        return Err("team_candidate_reserved_files".into());
    }
    transaction(repo, |tx| {
        c::recertify_native(
            tx,
            host,
            run_id,
            run.revision,
            &actual.tree_hash,
            recovered_at,
        )?;
        c::recover(tx, host, run_id, recovered_at)
    })
}
pub(super) fn execute(
    repo: &mut Repository,
    path: &Path,
    job: &mut Job,
    stop: &Arc<AtomicBool>,
) -> Result<()> {
    let automatic = transaction(repo, |tx| {
        super::autonomous::for_goal(tx, &job.goal.goal_id)
    })?
    .is_some();
    job.status = "running".into();
    update(
        repo,
        job,
        "preflight",
        "检查现有 ChatGPT 登录、本机工具与执行权限",
    )?;
    let env = Environment::discover(&repo.data_root)?;
    let mut worker = Worker::new(env.clone(), env.control.join("quality"))?;
    let mut native = Client::new(env.clone(), env.control.join("dispatches"))?;
    let mut lease = Some(super::window_lease::TeamWindow::acquire(
        crate::platforms::chatgpt_desktop::cdp_port(),
        &job.goal.goal_id,
        "current-chatgpt-client",
        &format!("native:{}:{}", env.executable_hash, env.account_hash),
        true,
    )?);
    let mut checkpoint_host = None;
    let mut heartbeat_guard = None;
    let result = (|| -> Result<()> {
        let cert = super::native_certification::certify(&env)?;
        update(
            repo,
            job,
            "preflight_passed",
            "本机执行检查通过，使用现有 ChatGPT 登录和独立成员会话",
        )?;
        let permit = c::native_permit(&cert);
        let owner = format!("native-service-{}", std::process::id());
        let host = transaction(repo, |tx| c::acquire(tx, &permit, &owner, now()))?;
        native.certify_owner(&cert, lease.as_ref().ok_or("team_window_owned")?)?;
        checkpoint_host = Some(host.clone());
        heartbeat_guard = Some(heartbeat(path, owner, host.epoch(), stop.clone()));
        let stopping = transaction(repo, |tx| super::native_service::get(tx, &job.goal.goal_id))?
            ["status"]
            == "stopping";
        if stop.load(Ordering::Acquire) || stopping {
            return Err("team_execution_stopped".into());
        }
        super::amendments::ensure_goal_current(repo, &job.goal)?;
        let run_id = if let Some(id) = job.run_id.clone() {
            let recovered = recover_existing_run(repo, &host, &id, now())?;
            if recovered.status == RunStatus::Cancelled || recovered.delivered() {
                job.status = if recovered.status == RunStatus::Cancelled {
                    "cancelled"
                } else {
                    "completed"
                }
                .into();
                let phase = job.status.clone();
                update(repo, job, &phase, "运行已结束")?;
                return Ok(());
            }
            id
        } else {
            let project = transaction(repo, |tx| super::projects::get(tx, &job.goal.project_id))?;
            let recipe = native_plan::design(repo, job, &env, &project, stop)?;
            let writer = native_plan::member(repo, &job.team, Capability::EditCandidate)?;
            let requirements = requirements(&job.goal.requirement);
            let ids = requirements
                .iter()
                .map(|r| r.id.clone())
                .collect::<Vec<_>>();
            let id = format!("run-{}", &quality::fingerprint(&job.goal)?[..32]);
            let legacy_plan = RunPlan {
                run_id: id.clone(),
                team_id: job.goal.team_id.clone(),
                team_revision: job.goal.team_revision,
                original_requirement: job.goal.requirement.clone(),
                requirements,
                tasks: vec![PlannedTask {
                    id: "implement".into(),
                    task_kind: writer
                        .role
                        .task_kinds
                        .first()
                        .ok_or("team_role_unavailable")?
                        .clone(),
                    instructions: bounded(&recipe.coverage, 8000),
                    member_id: Some(writer.member.member_id.clone()),
                    required_capabilities: vec![Capability::EditCandidate],
                    owned_paths: writer.member.owned_paths.clone(),
                    depends_on: vec![],
                    requirement_ids: ids.clone(),
                    validation_check_ids: vec!["independent-node-checks".into()],
                }],
                quality_policy: QualityPolicy {
                    revision: 1,
                    checks: vec![RequiredCheck {
                        id: "independent-node-checks".into(),
                        requirement_ids: ids.clone(),
                        verifier_hash: recipe.verifier_hash.clone(),
                        min_executed: 1,
                    }],
                    manual_acceptance_ids: ids,
                },
                baseline_hash: project.manifest.tree_hash,
                max_attempts: job.goal.max_attempts,
                max_reworks: job.goal.max_reworks,
                max_duration_ms: job.goal.max_duration_ms,
            };
            let plan = if let Some(work) = &recipe.work_plan {
                work.compile(
                    &job.goal,
                    &writer.member,
                    &recipe,
                    legacy_plan.baseline_hash.clone(),
                )?
            } else {
                legacy_plan
            };
            let seed = super::amendments::seed(repo, &job.goal)?;
            super::amendments::ensure_goal_current(repo, &job.goal)?;
            super::candidates::prepare_goal_seeded(
                repo,
                &Request::PrepareGoalRun {
                    operation_id: format!("prepare-{id}"),
                    goal_id: job.goal.goal_id.clone(),
                    expected_goal_revision: job.goal.revision,
                    plan,
                },
                seed.as_ref(),
            )?;
            fs::write(
                env.control.join(format!("recipe-{id}.json")),
                serde_json::to_vec(&recipe).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
            bind_started_run(repo, job, &host, &id, now())?;
            update(repo, job, "development", "开发成员正在候选副本中实现需求")?;
            id
        };
        let recipe = serde_json::from_slice(
            &fs::read(env.control.join(format!("recipe-{run_id}.json")))
                .map_err(|e| e.to_string())?,
        )
        .map_err(|_| "team_verifier_missing")?;
        worker.register(run_id.clone(), recipe)?;
        worker.set_database(path.to_path_buf());
        loop {
            if stop.load(Ordering::Acquire) {
                return Err("team_execution_stopped".into());
            }
            super::amendments::ensure_goal_current(repo, &job.goal)?;
            apply_controls(repo, &host, &run_id)?;
            let current = transaction(repo, |tx| c::get(tx, &run_id))?;
            if current.blocked_reason.as_deref() == Some("finalization_stop_requested") {
                return Err("team_execution_stopped".into());
            }
            if current.pause_requested {
                worker.pause()?;
            }
            if !current.pause_requested && current.pending_delivery.is_none() && lease.is_none() {
                lease = Some(super::window_lease::TeamWindow::acquire(
                    crate::platforms::chatgpt_desktop::cdp_port(),
                    &job.goal.goal_id,
                    "current-chatgpt-client",
                    &format!("native:{}:{}", env.executable_hash, env.account_hash),
                    false,
                )?);
            }
            if current.status == RunStatus::Completed
                && (current.pending_delivery.is_none() || automatic)
                && now().saturating_sub(current.started_at_ms.unwrap_or(now()))
                    >= current.plan.max_duration_ms
            {
                return Err("team_budget_exhausted".into());
            }
            let progress = pipeline::tick(repo, &host, &run_id, &mut native, &mut worker, now())?;
            let run = transaction(repo, |tx| c::get(tx, &run_id))?;
            if run.blocked_reason.as_deref() == Some("finalization_stop_requested") {
                return Err("team_execution_stopped".into());
            }
            if progress == pipeline::Progress::RepairExhausted
                || run.blocked_reason.as_deref() == Some("attempt_budget_exhausted")
            {
                return Err("team_budget_exhausted".into());
            }
            if (run.pause_requested || (run.pending_delivery.is_some() && !automatic))
                && native.is_settled()
                && worker.is_settled()
            {
                if let Some(owner) = lease.take() {
                    owner.release()?;
                }
            }
            if matches!(progress, pipeline::Progress::Delivered)
                || run.status == RunStatus::Cancelled
            {
                job.status = if run.status == RunStatus::Cancelled {
                    "cancelled"
                } else {
                    "completed"
                }
                .into();
                let phase = job.status.clone();
                update(repo, job, &phase, "运行已结束")?;
                break;
            }
            let (phase, message) = if run.pending_delivery.is_some() {
                if automatic {
                    ("integration", "正在将成果集成到项目并复验")
                } else {
                    ("acceptance", "交付检查通过，等待人工验收")
                }
            } else if run.pause_requested {
                ("paused", "已暂停派发，等待现有写入结束")
            } else if run.status == RunStatus::Completed {
                worker
                    .progress(&run_id)
                    .unwrap_or(("review", "最终检查、独立审查和交付副本检查进行中"))
            } else if run.status == RunStatus::Blocked {
                ("blocked", "等待补充信息或处理检查失败")
            } else if run
                .tasks
                .iter()
                .any(|task| task.status == TaskStatus::Validating)
            {
                worker
                    .progress(&run_id)
                    .unwrap_or(("task_checks", "正在独立检查开发任务输出"))
            } else {
                ("development", "开发与任务检查进行中")
            };
            if job.phase != phase || job.message != message {
                update(repo, job, phase, message)?;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        Ok(())
    })();
    // Native Job handles drop and drain inside the closure, before ownership is released.
    native.shutdown()?;
    worker.pause()?;
    let needs_revision =
        super::amendments::requested(super::amendments::ensure_goal_current(repo, &job.goal));
    let user_stopping = transaction(repo, |tx| super::native_service::get(tx, &job.goal.goal_id))
        .ok()
        .is_some_and(|v| matches!(v["status"].as_str(), Some("stopping" | "cancelled")));
    if user_stopping {
        if let (Some(id), Some(host)) = (&job.run_id, checkpoint_host.as_ref()) {
            let run = transaction(repo, |tx| c::get(tx, id))?;
            if !run.delivered() {
                let active = super::candidates::active_path(repo, &run)?;
                let actual = super::workspace::scan(&active)?;
                transaction(repo, |tx| {
                    c::stop_after_drain(tx, host, id, &actual.tree_hash, now())
                })?;
            }
        }
    }
    let result = if needs_revision? && !stop.load(Ordering::Acquire) && !user_stopping {
        super::amendments::checkpoint(repo, job, checkpoint_host.as_ref())
    } else {
        result
    };
    if let Some(owner) = lease.take() {
        owner.release()?;
    }
    drop(heartbeat_guard);
    let persisted_stop = if let Some(id) = &job.run_id {
        transaction(repo, |tx| c::get(tx, id))
            .ok()
            .is_some_and(|r| r.blocked_reason.as_deref() == Some("finalization_stop_requested"))
    } else {
        false
    };
    if (stop.load(Ordering::Acquire) || persisted_stop || user_stopping) && result.is_err() {
        Err("team_execution_stopped".into())
    } else {
        result
    }
}
pub(super) fn apply_controls(
    repo: &mut Repository,
    host: &c::HostToken,
    run_id: &str,
) -> Result<()> {
    use rusqlite::OptionalExtension;
    transaction(repo, |tx| {
        let raw: Option<String> = tx
            .query_row(
                "SELECT body FROM dev_team_native_controls WHERE run_id=?1",
                [run_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(raw) = raw else { return Ok(()) };
        let value: serde_json::Value =
            serde_json::from_str(&raw).map_err(|_| "team_control_invalid")?;
        let run = c::get(tx, run_id)?;
        if value["controlRevision"].as_u64() == Some(run.control_revision) {
            let control: RunControl = serde_json::from_value(value["control"].clone())
                .map_err(|_| "team_control_invalid")?;
            match control {
                RunControl::Start => {
                    c::start(tx, host, run_id, now())?;
                }
                RunControl::Resume => {
                    c::resume(tx, host, run_id, run.revision, now())?;
                }
                _ => return Err("team_control_invalid".into()),
            };
        }
        tx.execute(
            "DELETE FROM dev_team_native_controls WHERE run_id=?1",
            [run_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_requirement_chunks_preserve_every_byte_and_fit_policy_limits() {
        let raw = "保持已有行为，同时完成完整的业务验收。".repeat(250);
        let items = requirements(&raw);
        assert!(items.len() > 1);
        assert!(items.iter().all(|r| r.text.len() <= 4000));
        assert_eq!(
            items.iter().map(|r| r.text.as_str()).collect::<String>(),
            raw
        );
        assert_eq!(bounded("海鸥开发", 5), "海");
    }
}
