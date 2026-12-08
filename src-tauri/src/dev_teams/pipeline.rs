//! Cohesive serial workflow. Worker interfaces require a certified private implementation.
//! No fabricated quality results, external I/O in transactions, or automatic human acceptance.
use super::{
    candidates::{self, transaction},
    controller as c, delivery, quality as q,
    repository::Repository,
    run_types::*,
    scheduler, Result,
};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
pub(super) enum Poll<T> {
    Pending,
    Ready(T),
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Assessment {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub feedback: String,
    pub checks: Vec<q::CheckEvidence>,
    pub review: Option<q::ReviewEvidence>,
    pub instructions: String,
    pub repair_task_id: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    #[serde(rename = "candidateHash")]
    candidate_hash: String,
    checks: Vec<q::CheckEvidence>,
    review: q::ReviewEvidence,
    delivery: q::DeliveryEvidence,
}
/// Poll methods must be bounded and idempotent for the exact run/attempt/content scope.
/// A native Review is its own durable job; polling must never create another model turn.
pub(super) trait QualityWorker {
    fn integrated_project(&mut self, _run:&TeamRun, _package:&delivery::Package, _path:&std::path::Path)->Result<Poll<Vec<q::CheckEvidence>>> {
        Err("team_integration_verifier_unsupported".into())
    }
    fn task(
        &mut self,
        run: &TeamRun,
        task: &RunTask,
        sealed: &std::path::Path,
    ) -> Result<Poll<Vec<q::CheckEvidence>>>;
    fn final_candidate(
        &mut self,
        run: &TeamRun,
        sealed: &std::path::Path,
    ) -> Result<Poll<Assessment>>;
    fn clean_package(
        &mut self,
        run: &TeamRun,
        package: &delivery::Package,
    ) -> Result<Poll<q::DeliveryEvidence>>;
}
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Progress {
    Native,
    Pending,
    TaskVerified,
    RepairQueued,
    RepairExhausted,
    FinalReviewBlocked,
    WaitingForUser,
    Delivered,
    Idle,
}
fn cached<T: serde::de::DeserializeOwned>(
    repo: &mut Repository,
    run_id: &str,
    scope: &str,
    stage: &str,
) -> Result<Option<T>> {
    transaction(repo, |tx| {
        let raw:Option<String>=tx.query_row("SELECT body FROM dev_team_pipeline_stages WHERE run_id=?1 AND scope=?2 AND stage=?3",params![run_id,scope,stage],|r|r.get(0)).optional().map_err(|e|e.to_string())?;
        raw.map(|s| serde_json::from_str(&s).map_err(|_| "team_invalid_stage".into()))
            .transpose()
    })
}
fn cache<T: Serialize>(
    repo: &mut Repository,
    host: &c::HostToken,
    run: &TeamRun,
    scope: &str,
    stage: &str,
    value: &T,
    now: u64,
) -> Result<()> {
    let body = serde_json::to_string(value).map_err(|e| e.to_string())?;
    if body.len() > 1024 * 1024 {
        return Err("team_evidence_too_large".into());
    }
    transaction(repo, |tx| {
        c::authorize(tx, host, now)?;
        let latest = c::get(tx, &run.run_id)?;
        if latest.status != RunStatus::Completed
            || latest.pause_requested
            || latest.candidate_hash != run.candidate_hash
            || latest.reworks_used != run.reworks_used
        {
            return Err("team_stale_candidate".into());
        }
        tx.execute("INSERT INTO dev_team_pipeline_stages(run_id,scope,stage,body) VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING",params![run.run_id,scope,stage,body]).map_err(|e|e.to_string())?;
        Ok(())
    })
}
pub(super) fn tick(
    repo: &mut Repository,
    host: &c::HostToken,
    run_id: &str,
    native: &mut impl scheduler::NativeClient,
    worker: &mut impl QualityWorker,
    now: u64,
) -> Result<Progress> {
    let started = std::time::Instant::now();
    let timestamp =
        || now.saturating_add(started.elapsed().as_millis().min(u64::MAX as u128) as u64);
    let run = transaction(repo, |tx| c::watchdog(tx, host, run_id, timestamp()))?;
    if run.pause_requested || matches!(run.status, RunStatus::Paused | RunStatus::Stopping) {
        scheduler::tick(repo, host, run_id, native, timestamp())?;
        return Ok(Progress::Native);
    }
    if run.status == RunStatus::Blocked
        && matches!(
            run.blocked_reason.as_deref(),
            Some("execution_failed" | "verification_failed")
        )
    {
        if run.reworks_used >= run.plan.max_reworks || run.attempts_used >= run.plan.max_attempts {
            return Ok(Progress::RepairExhausted);
        }
        let task = run
            .tasks
            .iter()
            .find(|t| t.status == TaskStatus::Failed)
            .ok_or("team_task_missing")?;
        transaction(repo, |tx| {
            c::retry_failed(tx, host, run_id, &task.definition.id, timestamp())
        })?;
        return Ok(Progress::RepairQueued);
    }
    if let Some(task) = run
        .tasks
        .iter()
        .find(|t| t.status == TaskStatus::Validating)
    {
        let sealed = candidates::seal(repo, &run, task)?;
        let Poll::Ready(checks) = worker.task(&run, task, &sealed.path)? else {
            return Ok(Progress::Pending);
        };
        let passed = transaction(repo, |tx| {
            let latest = c::pass_task(tx, host, run_id, &task.definition.id, &checks, timestamp())?;
            if latest
                .tasks
                .iter()
                .any(|t| t.definition.id == task.definition.id && t.status == TaskStatus::Passed)
            {
                candidates::commit_checkpoint(tx, &latest, &sealed)?;
            }
            Ok(latest)
        })?;
        return Ok(
            if passed.blocked_reason.as_deref() == Some("verification_failed") {
                Progress::Pending
            } else {
                Progress::TaskVerified
            },
        );
    }
    if run.status != RunStatus::Completed {
        return match scheduler::tick(repo, host, run_id, native, timestamp())? {
            scheduler::Tick::Idle | scheduler::Tick::Blocked => Ok(Progress::Idle),
            _ => Ok(Progress::Native),
        };
    }
    if run.delivered() {
        return Ok(Progress::Delivered);
    }
    if let Some(proposal) = &run.pending_delivery {
        if run.delivery_status == "rejected" {
            if run.reworks_used >= run.plan.max_reworks
                || run.attempts_used >= run.plan.max_attempts
            {
                return Ok(Progress::WaitingForUser);
            }
            let repair = run
                .tasks
                .iter()
                .rev()
                .find(|t| {
                    t.definition.required_capabilities.iter().any(|c| {
                        matches!(
                            c,
                            super::types::Capability::EditCandidate
                                | super::types::Capability::Integrate
                        )
                    })
                })
                .map(|t| t.definition.id.clone());
            let decisions = transaction(repo, |tx| super::operator::decisions(tx, run_id))?;
            transaction(repo, |tx| {
                c::final_repair(
                    tx,
                    host,
                    run_id,
                    repair.as_deref(),
                    serde_json::json!({"manualRejection":decisions,"packageHash":proposal.package_hash,"candidateHash":proposal.candidate_hash}),
                    timestamp(),
                )
            })?;
            return Ok(Progress::RepairQueued);
        }
        let value = transaction(repo, |tx| c::evidence(tx, run_id, &proposal.evidence_id))?;
        let proof: Proof = serde_json::from_value(value).map_err(|_| "team_invalid_stage")?;
        let verified = delivery::verified_host(repo, host, run_id, &proposal.package_hash)?;
        if transaction(repo,|tx|super::autonomous::for_run(tx,run_id))?.is_some() {
            let package=delivery::get_verified(repo,run_id,&proposal.package_hash)?;
            let source=super::integration::apply(repo,&run,&package,host.profile_hash())?;
            let Poll::Ready(checks)=worker.integrated_project(&run,&package,&source)? else{return Ok(Progress::Pending)};
            if let Err(error)=q::verify_checks(&run.plan.quality_policy,&q::binding(&run.plan)?,&q::VerificationScope::Integrated{package_hash:package.package_hash.clone()},&run.candidate_hash,host.profile_hash(),&checks) {
                if error!="team_checks_failed"{return Err(error)}
                super::integration::rollback(repo,&run,&package)?;
                let repair=run.tasks.iter().rev().find(|task|task.definition.required_capabilities.contains(&super::types::Capability::EditCandidate)).map(|task|task.definition.id.as_str());
                transaction(repo,|tx|c::final_repair(tx,host,run_id,repair,serde_json::json!({"phase":"integrated_project","checks":checks,"feedback":"Checks on the integrated source failed; source restored to baseline. Repair the candidate and rerun all gates."}),timestamp()))?;
                return Ok(Progress::RepairQueued)
            }
            super::integration::verified(repo,&run,&package,host.profile_hash(),checks)?;
        }
        return match transaction(repo, |tx| {
            c::finalize(
                tx,
                &verified,
                run_id,
                &proof.candidate_hash,
                &proof.checks,
                &proof.review,
                &proof.delivery,
                timestamp(),
            )
        }) {
            Ok(_) => Ok(Progress::Delivered),
            Err(e) if e == "team_manual_acceptance_required" => Ok(Progress::WaitingForUser),
            Err(e) => Err(e),
        };
    }
    let origin = transaction(repo, |tx| candidates::origin(tx, run_id))?;
    if origin.checkpoint_hash != run.candidate_hash {
        return Err("team_stale_candidate".into());
    }
    if super::workspace::verify_published(std::path::Path::new(&origin.checkpoint_path))?.tree_hash
        != run.candidate_hash
    {
        return Err("team_candidate_contents_mismatch".into());
    }
    let scope = q::fingerprint(
        &serde_json::json!({"binding":q::binding(&run.plan)?,"candidate":run.candidate_hash,"environment":host.profile_hash(),"rework":run.reworks_used}),
    )?;
    let assessment = if let Some(value) = cached::<Assessment>(repo, run_id, &scope, "assessment")?
    {
        value
    } else {
        let Poll::Ready(value) =
            worker.final_candidate(&run, std::path::Path::new(&origin.checkpoint_path))?
        else {
            return Ok(Progress::Pending);
        };
        let checks = q::verify_checks(
            &run.plan.quality_policy,
            &q::binding(&run.plan)?,
            &q::VerificationScope::Candidate,
            &run.candidate_hash,
            host.profile_hash(),
            &value.checks,
        );
        if let Err(e) = &checks {
            if e != "team_checks_failed" {
                return Err(e.clone());
            }
        }
        if let Some(review) = &value.review {
            q::verify_review_identity(&run, &run.candidate_hash, host.profile_hash(), review)?;
        }
        if checks.is_ok() && value.review.is_none() {
            return Err("team_review_missing".into());
        }
        if checks.is_err()
            || value
                .review
                .as_ref()
                .is_some_and(|r| !r.passed || r.blocking_findings != 0)
        {
            transaction(repo, |tx| {
                c::final_repair(
                    tx,
                    host,
                    run_id,
                    value.repair_task_id.as_deref(),
                    serde_json::to_value(&value).map_err(|e| e.to_string())?,
                    timestamp(),
                )
            })?;
            return Ok(if value.repair_task_id.is_some() {
                Progress::RepairQueued
            } else {
                Progress::FinalReviewBlocked
            });
        }
        super::types::text(&value.instructions, 4000, true)?;
        cache(repo, host, &run, &scope, "assessment", &value, timestamp())?;
        value
    };
    let path = candidates::active_path(repo, &run)?;
    let package = delivery::publish(repo, run_id, &path, &assessment.instructions)?;
    let package_scope = q::fingerprint(
        &serde_json::json!({"candidateScope":scope,"packageHash":package.package_hash}),
    )?;
    let clean = if let Some(value) =
        cached::<q::DeliveryEvidence>(repo, run_id, &package_scope, "clean")?
    {
        value
    } else {
        let Poll::Ready(value) = worker.clean_package(&run, &package)? else {
            return Ok(Progress::Pending);
        };
        let binding = q::binding(&run.plan)?;
        if value.binding != binding
            || value.candidate_hash != run.candidate_hash
            || value.clean_environment_hash != host.profile_hash()
            || value.package_hash != package.package_hash
            || !value.manual_accepted_ids.is_empty()
        {
            return Err("team_delivery_unverified".into());
        }
        let delivery_scope = q::VerificationScope::Delivery {
            package_hash: package.package_hash.clone(),
        };
        q::verify_selected_identity(
            &run.plan.quality_policy,
            &binding,
            &delivery_scope,
            &run.plan
                .quality_policy
                .checks
                .iter()
                .map(|c| c.id.clone())
                .collect::<Vec<_>>(),
            &run.candidate_hash,
            host.profile_hash(),
            &value.clean_checks,
        )?;
        if let Err(error) = q::verify_checks(
            &run.plan.quality_policy,
            &binding,
            &delivery_scope,
            &run.candidate_hash,
            host.profile_hash(),
            &value.clean_checks,
        ) {
            if error != "team_checks_failed" {
                return Err(error);
            }
            let repair = assessment.repair_task_id.clone().or_else(|| {
                run.tasks
                    .iter()
                    .rev()
                    .find(|t| {
                        t.definition.required_capabilities.iter().any(|c| {
                            matches!(
                                c,
                                super::types::Capability::EditCandidate
                                    | super::types::Capability::Integrate
                            )
                        })
                    })
                    .map(|t| t.definition.id.clone())
            });
            transaction(repo, |tx| {
                c::final_repair(
                    tx,
                    host,
                    run_id,
                    repair.as_deref(),
                    serde_json::json!({"phase":"clean_package","delivery":value,"feedback":"Clean delivery checks failed; repair the candidate and rerun final gates"}),
                    timestamp(),
                )
            })?;
            return Ok(if repair.is_some() {
                Progress::RepairQueued
            } else {
                Progress::FinalReviewBlocked
            });
        }
        q::verify_automated_delivery(
            &run,
            &run.candidate_hash,
            host.profile_hash(),
            &assessment.checks,
            assessment.review.as_ref().ok_or("team_review_missing")?,
            &value,
        )?;
        if value.package_hash != package.package_hash || !value.manual_accepted_ids.is_empty() {
            return Err("team_delivery_unverified".into());
        }
        cache(
            repo,
            host,
            &run,
            &package_scope,
            "clean",
            &value,
            timestamp(),
        )?;
        value
    };
    let verified = delivery::verified_host(repo, host, run_id, &package.package_hash)?;
    transaction(repo, |tx| {
        c::propose_delivery(
            tx,
            &verified,
            run_id,
            &run.candidate_hash,
            &assessment.checks,
            assessment.review.as_ref().ok_or("team_review_missing")?,
            &clean,
            timestamp(),
        )
    })?;
    // One durable step per tick; user acceptance may arrive before the following finalization.
    Ok(Progress::WaitingForUser)
}

pub(super) fn serve(
    repo: &mut Repository,
    permit: &c::ExecutionPermit,
    owner: &str,
    native: &mut impl scheduler::NativeClient,
    worker: &mut impl QualityWorker,
    stop: &std::sync::atomic::AtomicBool,
    clock: impl FnMut() -> u64,
) -> Result<()> {
    scheduler::serve_with(
        repo,
        permit,
        owner,
        stop,
        clock,
        true,
        |repo, host, id, now| tick(repo, host, id, native, worker, now).map(|_| ()),
    )
}
