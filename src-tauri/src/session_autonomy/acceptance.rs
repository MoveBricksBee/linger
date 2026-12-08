//! Versioned acceptance proposals. Host fingerprints and permissions never come
//! from the model; the runtime resolves and freezes them after writers drain.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
pub const NODE_VERIFIER_SOURCE:&str=include_str!("../dev_teams/node_verifier.cjs");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct AcceptanceCheck {
    pub name: String,
    pub argv: Vec<String>,
    pub protected_inputs: Vec<String>,
    pub timeout_ms: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct AcceptanceCriterion {
    pub id: String,
    pub description: String,
    pub check_names: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct ExecutionStep {
    pub id: String,
    pub title: String,
    pub depends_on: Vec<String>,
    pub criterion_ids: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct AcceptancePlan {
    pub id: String,
    pub checks: Vec<AcceptanceCheck>,
    pub criteria: Vec<AcceptanceCriterion>,
    pub steps: Vec<ExecutionStep>,
    pub outputs: Vec<String>,
}
impl AcceptancePlan {
    /// A generated checker which already passes before implementation does
    /// not demonstrate that it detects this requested change.
    pub fn has_baseline_reproduction(&self,logs:&[String])->bool {
        let mut observed = HashSet::new();
        let mut reproduced = false;
        for log in logs.iter().filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok()) {
            let Some(check) = self.checks.iter().find(|check| log["check"] == check.name) else { continue };
            let result = &log["nativeResult"];
            if log["timedOut"] != false || result["environmentFailures"] != 0 || result["executed"].as_u64().unwrap_or(0) == 0 {
                return false;
            }
            observed.insert(&check.name);
            reproduced |= log["exitCode"].as_i64().is_some_and(|code| code != 0) && result["assertionFailures"].as_u64().unwrap_or(0) > 0;
        }
        reproduced && observed.len() == self.checks.len()
    }
    pub fn validate(&self) -> Result<()> {
        valid(&self.id)?;
        if self.checks.is_empty() || self.checks.len()>32 || self.criteria.is_empty() || self.criteria.len()>128 || self.steps.is_empty() || self.steps.len()>128 {
            return Err("autonomy_invalid_acceptance_size".into());
        }
        validate_output_paths(&self.outputs)?;
        let mut names=HashSet::new();
        for check in &self.checks {
            valid(&check.name)?;
            if !names.insert(check.name.as_str()) || check.argv.is_empty() || check.argv.len()>128 || check.argv.iter().any(|a|a.is_empty()||a.len()>32_768||a.contains('\0')) || !(1..=600_000).contains(&check.timeout_ms) || check.protected_inputs.is_empty() || check.protected_inputs.len()>128 {
                return Err("autonomy_invalid_acceptance_check".into());
            }
            validate_output_paths(&check.protected_inputs)?;
        }
        let mut criteria=HashSet::new();let mut mapped_checks=HashSet::new();
        for criterion in &self.criteria {
            valid(&criterion.id)?;
            if !criteria.insert(criterion.id.as_str()) || criterion.description.trim().is_empty() || criterion.description.len()>4_000 || criterion.check_names.is_empty() || criterion.check_names.len()>32 {
                return Err("autonomy_invalid_acceptance_criterion".into());
            }
            for name in &criterion.check_names {
                if !names.contains(name.as_str()){return Err("autonomy_unknown_acceptance_check".into());}
                mapped_checks.insert(name.as_str());
            }
        }
        if mapped_checks!=names {return Err("autonomy_unmapped_acceptance_check".into());}
        let mut steps=HashSet::new();let mut mapped_criteria=HashSet::new();
        for step in &self.steps {
            valid(&step.id)?;
            if step.title.trim().is_empty() || step.title.len()>512 || step.depends_on.len()>128 || step.criterion_ids.len()>128 || step.depends_on.iter().any(|id|!steps.contains(id.as_str())) || !steps.insert(step.id.as_str()) {
                return Err("autonomy_invalid_execution_step".into());
            }
            for id in &step.criterion_ids {
                if !criteria.contains(id.as_str()){return Err("autonomy_unknown_acceptance_criterion".into());}
                mapped_criteria.insert(id.as_str());
            }
        }
        if mapped_criteria!=criteria {return Err("autonomy_unmapped_acceptance_criterion".into());}
        Ok(())
    }
}
