//! Pure gate. Evidence comes from the private native runner, never IPC/model JSON.
use super::{run_types::*, Result};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct RunBinding {
    pub run_id: String,
    pub input_hash: String,
}

pub(super) fn binding(plan: &RunPlan) -> Result<RunBinding> {
    Ok(RunBinding {
        run_id: plan.run_id.clone(),
        input_hash: fingerprint(plan)?,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum VerificationScope {
    Task {
        task_id: String,
        dispatch_id: String,
        input_manifest_hash: String,
    },
    Candidate,
    Delivery {
        package_hash: String,
    },
    Integrated {
        package_hash: String,
    },
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct CheckEvidence {
    pub binding: RunBinding,
    pub scope: VerificationScope,
    pub check_id: String,
    pub candidate_hash: String,
    pub policy_hash: String,
    pub verifier_hash: String,
    pub environment_hash: String,
    pub log_hash: String,
    pub exit_code: i32,
    pub executed: u32,
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct ReviewEvidence {
    pub binding: RunBinding,
    pub candidate_hash: String,
    pub policy_hash: String,
    pub environment_hash: String,
    pub member_id: String,
    pub native_session_id: String,
    pub native_turn_id: String,
    pub independent_readonly_context: bool,
    pub blocking_findings: u32,
    pub passed: bool,
    pub log_hash: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct DeliveryEvidence {
    pub binding: RunBinding,
    pub candidate_hash: String,
    pub package_hash: String,
    pub clean_environment_hash: String,
    pub clean_checks: Vec<CheckEvidence>,
    pub manual_accepted_ids: Vec<String>,
}

pub(super) fn fingerprint<T: serde::Serialize>(value: &T) -> Result<String> {
    use sha2::{Digest, Sha256};
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).map_err(|e| e.to_string())?)
    ))
}

pub(super) fn verify_checks(
    policy: &QualityPolicy,
    binding: &RunBinding,
    scope: &VerificationScope,
    candidate: &str,
    environment: &str,
    evidence: &[CheckEvidence],
) -> Result<()> {
    verify_selected(
        policy,
        binding,
        scope,
        &policy
            .checks
            .iter()
            .map(|c| c.id.clone())
            .collect::<Vec<_>>(),
        candidate,
        environment,
        evidence,
    )
}

pub(super) fn verify_selected(
    policy: &QualityPolicy,
    binding: &RunBinding,
    scope: &VerificationScope,
    ids: &[String],
    candidate: &str,
    environment: &str,
    evidence: &[CheckEvidence],
) -> Result<()> {
    verify_selected_identity(
        policy,
        binding,
        scope,
        ids,
        candidate,
        environment,
        evidence,
    )?;
    for e in evidence {
        let c = policy
            .checks
            .iter()
            .find(|c| c.id == e.check_id)
            .ok_or("team_unknown_check_evidence")?;
        if e.exit_code != 0
            || e.executed < c.min_executed
            || e.failed != 0
            || e.skipped != 0
            || e.passed != e.executed
        {
            return Err("team_checks_failed".into());
        }
    }
    Ok(())
}
pub(super) fn verify_selected_identity(
    policy: &QualityPolicy,
    binding: &RunBinding,
    scope: &VerificationScope,
    ids: &[String],
    candidate: &str,
    environment: &str,
    evidence: &[CheckEvidence],
) -> Result<()> {
    hash(candidate)?;
    hash(environment)?;
    let policy_hash = fingerprint(policy)?;
    if evidence.len() != ids.len() {
        return Err("team_missing_check_evidence".into());
    }
    let mut seen = BTreeSet::new();
    for e in evidence {
        let c = policy
            .checks
            .iter()
            .find(|c| c.id == e.check_id && ids.contains(&c.id))
            .ok_or("team_unknown_check_evidence")?;
        hash(&e.log_hash)?;
        if e.binding != *binding || e.scope != *scope {
            return Err("team_evidence_scope_mismatch".into());
        }
        if !seen.insert(&e.check_id)
            || e.candidate_hash != candidate
            || e.policy_hash != policy_hash
            || e.verifier_hash != c.verifier_hash
            || e.environment_hash != environment
        {
            return Err("team_stale_check_evidence".into());
        }
    }
    Ok(())
}

pub(super) fn verify_automated_delivery(
    run: &TeamRun,
    candidate: &str,
    environment: &str,
    checks: &[CheckEvidence],
    review: &ReviewEvidence,
    delivery: &DeliveryEvidence,
) -> Result<()> {
    if run.status != RunStatus::Completed
        || run.pause_requested
        || run.tasks.iter().any(|t| t.status != TaskStatus::Passed)
        || run.tasks.iter().flat_map(|t| &t.attempts).any(|a| {
            !a.write_settled
                || !a.native_terminal
                || matches!(
                    a.send_status,
                    SendStatus::Unknown | SendStatus::Pending | SendStatus::Dispatching
                )
        })
    {
        return Err("team_run_not_settled".into());
    }
    if run.candidate_hash != candidate {
        return Err("team_stale_candidate".into());
    }
    let binding = binding(&run.plan)?;
    verify_checks(
        &run.plan.quality_policy,
        &binding,
        &VerificationScope::Candidate,
        candidate,
        environment,
        checks,
    )?;
    verify_review(run, candidate, environment, review)?;
    hash(&delivery.package_hash)?;
    hash(&delivery.clean_environment_hash)?;
    if delivery.binding != binding
        || delivery.candidate_hash != candidate
        || delivery.clean_environment_hash != environment
    {
        return Err("team_delivery_unverified".into());
    }
    verify_checks(
        &run.plan.quality_policy,
        &binding,
        &VerificationScope::Delivery {
            package_hash: delivery.package_hash.clone(),
        },
        candidate,
        environment,
        &delivery.clean_checks,
    )
    .map_err(|_| "team_delivery_unverified")?;
    Ok(())
}

pub(super) fn accept_delivery(
    run: &TeamRun,
    candidate: &str,
    environment: &str,
    checks: &[CheckEvidence],
    review: &ReviewEvidence,
    delivery: &DeliveryEvidence,
) -> Result<()> {
    verify_automated_delivery(run, candidate, environment, checks, review, delivery)?;
    let manual = delivery.manual_accepted_ids.iter().collect::<BTreeSet<_>>();
    if manual.len() != delivery.manual_accepted_ids.len()
        || manual
            != run
                .plan
                .quality_policy
                .manual_acceptance_ids
                .iter()
                .collect::<BTreeSet<_>>()
    {
        return Err("team_manual_acceptance_required".into());
    }
    Ok(())
}

pub(super) fn verify_review_identity(
    run: &TeamRun,
    candidate: &str,
    environment: &str,
    review: &ReviewEvidence,
) -> Result<()> {
    let binding = binding(&run.plan)?;
    let policy_hash = fingerprint(&run.plan.quality_policy)?;
    hash(&review.log_hash)?;
    super::types::text(&review.native_session_id, 200, true)?;
    super::types::text(&review.native_turn_id, 200, true)?;
    let reviewer = run
        .members
        .iter()
        .find(|m| m.member.member_id == review.member_id)
        .ok_or("team_invalid_reviewer")?;
    if review.binding != binding
        || !reviewer
            .member
            .capabilities
            .contains(&super::types::Capability::Review)
        || !review.independent_readonly_context
        || review.candidate_hash != candidate
        || review.policy_hash != policy_hash
        || review.environment_hash != environment
        || run
            .tasks
            .iter()
            .filter(|t| {
                t.definition.required_capabilities.iter().any(|c| {
                    matches!(
                        c,
                        super::types::Capability::EditCandidate
                            | super::types::Capability::Integrate
                    )
                })
            })
            .flat_map(|t| &t.attempts)
            .any(|a| {
                a.member_id == review.member_id
                    || a.native_session_id.as_ref() == Some(&review.native_session_id)
            })
    {
        return Err("team_review_blocked".into());
    }
    Ok(())
}
pub(super) fn verify_review(
    run: &TeamRun,
    candidate: &str,
    environment: &str,
    review: &ReviewEvidence,
) -> Result<()> {
    verify_review_identity(run, candidate, environment, review)?;
    if !review.passed || review.blocking_findings != 0 {
        return Err("team_review_blocked".into());
    }
    Ok(())
}
