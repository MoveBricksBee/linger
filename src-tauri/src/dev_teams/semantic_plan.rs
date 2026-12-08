//! Model-proposed decomposition, checked against the complete requirement and role scope.
use super::{
    native_quality::Recipe,
    operator::Goal,
    run_types::*,
    types::{self, Capability, Member},
    Result,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Criterion {
    pub id: String,
    pub text: String,
    pub source_quotes: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct WorkTask {
    pub id: String,
    pub instructions: String,
    pub owned_paths: Vec<String>,
    pub depends_on: Vec<String>,
    pub requirement_ids: Vec<String>,
    pub test_script: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct WorkPlan {
    pub requirements: Vec<Criterion>,
    pub tasks: Vec<WorkTask>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskVerifier {
    pub check_id: String,
    pub test_file: PathBuf,
    pub verifier_hash: String,
}

impl WorkPlan {
    pub(super) fn validate_executable_scope(&self, root: &std::path::Path) -> Result<()> {
        for task in &self.tasks {
            for scope in &task.owned_paths {
                if !root.join(scope).exists() {
                    return Err(format!(
                        "team_semantic_new_path_requires_existing_parent_scope:{scope}"
                    ));
                }
            }
        }
        Ok(())
    }
    pub(super) fn validate(&self, original: &str, writer: &Member) -> Result<()> {
        if self.requirements.is_empty()
            || self.requirements.len() > 32
            || self.tasks.is_empty()
            || self.tasks.len() > 8
        {
            return Err("team_semantic_plan_size".into());
        }
        let mut ids = BTreeSet::new();
        let mut covered = vec![false; original.len()];
        for r in &self.requirements {
            types::id(&r.id)?;
            types::text(&r.text, 4000, true)?;
            if !ids.insert(r.id.as_str())
                || r.source_quotes.is_empty()
                || r.source_quotes.len() > 32
            {
                return Err("team_semantic_requirements_invalid".into());
            }
            for quote in &r.source_quotes {
                if quote.trim().is_empty() || !original.contains(quote) {
                    return Err("team_semantic_quote_missing".into());
                }
                for (start, _) in original.match_indices(quote) {
                    covered[start..start + quote.len()].fill(true);
                }
            }
        }
        if original
            .char_indices()
            .any(|(i, c)| !c.is_whitespace() && !covered[i])
        {
            return Err("team_semantic_requirement_omitted".into());
        }
        let mut task_ids = BTreeSet::new();
        let mut assigned = BTreeSet::new();
        for task in &self.tasks {
            types::id(&task.id)?;
            types::text(&task.instructions, 8000, true)?;
            types::paths(&task.owned_paths)?;
            types::text(&task.test_script, 16000, true)?;
            if task.id.len() > 60
                || !task_ids.insert(task.id.as_str())
                || !types::scope_contains(&writer.owned_paths, &task.owned_paths)
                || task.requirement_ids.is_empty()
            {
                return Err("team_semantic_task_invalid".into());
            }
            for id in &task.requirement_ids {
                if !ids.contains(id.as_str()) {
                    return Err("team_unknown_requirement".into());
                }
                assigned.insert(id.as_str());
            }
            if task.requirement_ids.iter().collect::<BTreeSet<_>>().len()
                != task.requirement_ids.len()
            {
                return Err("team_semantic_task_invalid".into());
            }
        }
        if assigned != ids {
            return Err("team_uncovered_requirement".into());
        }
        let mut ready = BTreeSet::new();
        for task in &self.tasks {
            if task.depends_on.iter().collect::<BTreeSet<_>>().len() != task.depends_on.len()
                || task
                    .depends_on
                    .iter()
                    .any(|d| !task_ids.contains(d.as_str()))
            {
                return Err("team_invalid_dependency".into());
            }
        }
        loop {
            let count = ready.len();
            for task in &self.tasks {
                if task.depends_on.iter().all(|d| ready.contains(d.as_str())) {
                    ready.insert(task.id.as_str());
                }
            }
            if ready.len() == count {
                break;
            }
        }
        if ready != task_ids {
            return Err("team_dependency_cycle".into());
        }
        Ok(())
    }
    pub(super) fn compile(
        &self,
        goal: &Goal,
        writer: &Member,
        recipe: &Recipe,
        baseline: String,
    ) -> Result<RunPlan> {
        self.validate(&goal.requirement, writer)?;
        let requirements = self
            .requirements
            .iter()
            .map(|r| Requirement {
                id: r.id.clone(),
                text: r.text.clone(),
            })
            .collect::<Vec<_>>();
        let ids = requirements
            .iter()
            .map(|r| r.id.clone())
            .collect::<Vec<_>>();
        let mut checks = vec![RequiredCheck {
            id: "independent-node-checks".into(),
            requirement_ids: ids.clone(),
            verifier_hash: recipe.verifier_hash.clone(),
            min_executed: 1,
        }];
        let mut tasks = Vec::new();
        for t in &self.tasks {
            let check_id = format!("task-{}", t.id);
            let verifier = recipe
                .task_verifiers
                .iter()
                .find(|v| v.check_id == check_id)
                .ok_or("team_task_verifier_missing")?;
            checks.push(RequiredCheck {
                id: check_id.clone(),
                requirement_ids: t.requirement_ids.clone(),
                verifier_hash: verifier.verifier_hash.clone(),
                min_executed: 1,
            });
            tasks.push(PlannedTask {
                id: t.id.clone(),
                task_kind: "implement".into(),
                instructions: t.instructions.clone(),
                member_id: Some(writer.member_id.clone()),
                required_capabilities: vec![Capability::EditCandidate],
                owned_paths: t.owned_paths.clone(),
                depends_on: t.depends_on.clone(),
                requirement_ids: t.requirement_ids.clone(),
                validation_check_ids: vec![check_id],
            });
        }
        let plan = RunPlan {
            run_id: format!("run-{}", &super::quality::fingerprint(goal)?[..32]),
            team_id: goal.team_id.clone(),
            team_revision: goal.team_revision,
            original_requirement: goal.requirement.clone(),
            requirements,
            tasks,
            quality_policy: QualityPolicy {
                revision: 1,
                checks,
                manual_acceptance_ids: ids,
            },
            baseline_hash: baseline,
            max_attempts: goal.max_attempts,
            max_reworks: goal.max_reworks,
            max_duration_ms: goal.max_duration_ms,
        };
        plan.validate()?;
        Ok(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn writer() -> Member {
        serde_json::from_value(json!({"memberId":"developer","name":"开发","roleRef":{"roleId":"backend","revision":1},"client":"chatgpt","modelPreference":"","capabilities":["editCandidate"],"ownedPaths":["lib"],"acceptingTasks":true})).unwrap()
    }
    fn plan() -> WorkPlan {
        serde_json::from_value(json!({"requirements":[{"id":"AC-add","text":"加法拒绝字符串","sourceQuotes":["加法拒绝字符串。"]},{"id":"AC-mul","text":"增加乘法","sourceQuotes":["增加乘法，保留零。"]}],"tasks":[{"id":"add","instructions":"修复加法校验","ownedPaths":["lib/add.cjs"],"dependsOn":[],"requirementIds":["AC-add"],"testScript":"require('node:test')('add',()=>{});"},{"id":"mul","instructions":"实现乘法与零的边界","ownedPaths":["lib/mul.cjs"],"dependsOn":["add"],"requirementIds":["AC-mul"],"testScript":"require('node:test')('mul',()=>{});"}]})).unwrap()
    }
    const TEXT: &str = "加法拒绝字符串。\n增加乘法，保留零。";
    #[test]
    fn new_files_require_an_existing_parent_scope_before_any_model_implementation() {
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-m2-scope-"));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("lib")).unwrap();
        std::fs::write(root.join("lib/add.cjs"), "exports.add=()=>0").unwrap();
        let mut p = plan();
        assert_eq!(
            p.validate_executable_scope(&root).unwrap_err(),
            "team_semantic_new_path_requires_existing_parent_scope:lib/mul.cjs"
        );
        p.tasks[1].owned_paths = vec!["lib".into()];
        p.validate_executable_scope(&root).unwrap();
        std::fs::remove_file(root.join("lib/add.cjs")).unwrap();
        std::fs::remove_dir(root.join("lib")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
    #[test]
    fn semantic_traceability_covers_unicode_and_does_not_depend_on_sentence_length() {
        let p = plan();
        p.validate(TEXT, &writer()).unwrap();
        assert_eq!(p.tasks.len(), 2);
        assert_eq!(
            p.validate(&format!("{TEXT}不能新增依赖"), &writer())
                .unwrap_err(),
            "team_semantic_requirement_omitted"
        );
    }
    #[test]
    fn invented_quotes_cycles_scope_escape_and_unassigned_criteria_are_rejected() {
        let mut p = plan();
        p.requirements[0].source_quotes = vec!["不存在的要求".into()];
        assert_eq!(
            p.validate(TEXT, &writer()).unwrap_err(),
            "team_semantic_quote_missing"
        );
        let mut p = plan();
        p.tasks[0].depends_on = vec!["mul".into()];
        assert_eq!(
            p.validate(TEXT, &writer()).unwrap_err(),
            "team_dependency_cycle"
        );
        let mut p = plan();
        p.tasks[1].owned_paths = vec!["outside.cjs".into()];
        assert_eq!(
            p.validate(TEXT, &writer()).unwrap_err(),
            "team_semantic_task_invalid"
        );
        let mut p = plan();
        p.tasks[1].requirement_ids = vec!["AC-add".into()];
        assert_eq!(
            p.validate(TEXT, &writer()).unwrap_err(),
            "team_uncovered_requirement"
        );
        let mut p = plan();
        p.tasks[0].depends_on = vec!["future".into()];
        assert_eq!(
            p.validate(TEXT, &writer()).unwrap_err(),
            "team_invalid_dependency"
        );
    }
    #[test]
    fn compiled_stages_have_independent_checks_and_a_revision_bound_full_acceptance() {
        let p = plan();
        let mut goal = Goal {
            goal_id: "goal".into(),
            revision: 1,
            title: "complex".into(),
            requirement: TEXT.into(),
            project_id: "project".into(),
            team_id: "team".into(),
            team_revision: 1,
            max_attempts: 12,
            max_reworks: 2,
            max_duration_ms: 60000,
        };
        let recipe = Recipe {
            test_file: "global.cjs".into(),
            verifier_hash: "a".repeat(64),
            instructions: "node".into(),
            coverage: "all".into(),
            baseline_evidence: None,
            work_plan: Some(p.clone()),
            task_verifiers: p
                .tasks
                .iter()
                .map(|t| TaskVerifier {
                    check_id: format!("task-{}", t.id),
                    test_file: format!("{}.cjs", t.id).into(),
                    verifier_hash: "b".repeat(64),
                })
                .collect(),
        };
        let first = p
            .compile(&goal, &writer(), &recipe, "c".repeat(64))
            .unwrap();
        assert_eq!(first.quality_policy.checks.len(), 3);
        assert_eq!(first.tasks[0].validation_check_ids, ["task-add"]);
        assert_eq!(first.tasks[1].depends_on, ["add"]);
        assert_eq!(first.quality_policy.checks[0].requirement_ids.len(), 2);
        goal.revision = 2;
        let next = p
            .compile(&goal, &writer(), &recipe, "c".repeat(64))
            .unwrap();
        assert_ne!(first.run_id, next.run_id);
        assert_ne!(
            super::super::quality::binding(&first).unwrap(),
            super::super::quality::binding(&next).unwrap()
        );
    }
}
