use super::*;
use serde_json::json;

// Old runners counted every before-hook build failure as a failed test. Only
// discard legacy evidence when all its failed checks show that launch error.
fn legacy_baseline_failed_to_start(plan: &serde_json::Value) -> bool {
    let Some(logs) = plan["baselineLogs"].as_array() else { return false };
    let mut failed_to_start = false;
    for raw in logs {
        let Some(log) = raw.as_str().and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()) else { continue };
        if log["exitCode"] == 0 { continue; }
        let result = &log["nativeResult"];
        let Some(errors) = result["failures"].as_array() else { return false };
        if result.get("assertionFailures").is_some() || errors.is_empty() || result["passed"] != 0 ||
            !errors.iter().all(|f| f["error"].as_str().is_some_and(|e| e.starts_with("Error: Command failed:"))) { return false; }
        failed_to_start = true;
    }
    failed_to_start
}

#[cfg(test)]
#[test]
fn acceptance_reopens_legacy_build_failures_and_preserves_business_evidence() {
    fn stored(passed: u64, error: &str) -> serde_json::Value {
        json!({"baselineLogs":[json!({"exitCode":1,"nativeResult":{"passed":passed,"failed":1,"failures":[{"error":error}]}}).to_string()]})
    }
    assert!(legacy_baseline_failed_to_start(&stored(0,"Error: Command failed: npm.cmd run build")));
    assert!(!legacy_baseline_failed_to_start(&stored(0,"AssertionError [ERR_ASSERTION]: wrong value")));
    assert!(!legacy_baseline_failed_to_start(&stored(1,"Error: Command failed: git")));
}
impl Repository {
    pub fn recovery_attempt(&mut self,key:&str)->Result<u64>{
        valid(key)?;
        self.transaction(|tx|{
            let prior:Option<String>=tx.query_row("SELECT body FROM globals WHERE key=?1",[key],|r|r.get(0)).optional().map_err(sql)?;
            let next=prior.map(decode::<u64>).transpose()?.unwrap_or(0).saturating_add(1);
            tx.execute("INSERT INTO globals(key,body) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET body=excluded.body",params![key,encode(&next)?]).map_err(sql)?;Ok(next)
        })
    }
    pub fn needs_acceptance_plan(&self, id:&str)->Result<bool>{
        if self.global(&format!("acceptance-enabled/{id}"))?!=Some(json!(true)){return Ok(false);}
        let goal=self.get(id)?;
        if self.runtime(id)?.manual_preparation_revision == goal.requirement_revision {return Ok(false);}
        Ok(self.global(&format!("acceptance-plan/{id}"))?.is_none_or(|p|
            p["requirementRevision"]!=json!(goal.requirement_revision) || legacy_baseline_failed_to_start(&p)))
    }
    /// Only called by the host after exact turn/writer settlement and a real
    /// baseline run. Activation cannot overlap any unresolved dispatch.
    pub fn activate_acceptance(&mut self,id:&str,generation:u64,token:&str,report_id:&str,binding:&Binding,baseline:&str,logs:&[String])->Result<()> {
        binding.validate()?;
        self.transaction(|tx|{
            let mut goal=get(tx,id)?;
            if goal.generation==generation {
                let prior:Option<String>=tx.query_row("SELECT body FROM globals WHERE key=?1",[format!("acceptance-plan/{id}")],|r|r.get(0)).optional().map_err(sql)?;
                if let Some(prior)=prior {
                    let prior:serde_json::Value=decode(prior)?;
                    if prior["generation"]==json!(generation) && prior["requirementRevision"]==json!(goal.requirement_revision) && prior["reportId"]==report_id {return Ok(());}
                }
            }
            if goal.generation!=generation || goal.mode!=Mode::Unattended || goal.phase!=Phase::Verifying {return Err("autonomy_stale_acceptance_activation".into());}
            let enabled:Option<String>=tx.query_row("SELECT body FROM globals WHERE key=?1",[format!("acceptance-enabled/{id}")],|r|r.get(0)).optional().map_err(sql)?;
            if enabled.as_deref()!=Some("true"){return Err("autonomy_acceptance_not_enabled".into());}
            let claim:Option<(String,u64)>=tx.query_row("SELECT token,generation FROM claims WHERE owner=?1",[id],|r|Ok((r.get(0)?,r.get::<_,i64>(1)? as u64))).optional().map_err(sql)?;
            if claim!=Some((token.into(),generation)){return Err("autonomy_stale_acceptance_claim".into());}
            let inflight:i64=tx.query_row("SELECT count(*) FROM intents WHERE goal=?1 AND state IN ('prepared','sending','unknown','accepted')",[id],|r|r.get(0)).map_err(sql)?;
            if inflight!=0{return Err("autonomy_acceptance_unsettled".into());}
            let body:String=tx.query_row("SELECT body FROM reports WHERE goal=?1 AND id=?2",params![id,report_id],|r|r.get(0)).map_err(sql)?;
            let report:ExecutionReport=decode(body)?;
            let plan=report.acceptance_plan.as_ref().ok_or("autonomy_acceptance_plan_missing")?;
            plan.validate()?;
            if !plan.has_baseline_reproduction(logs){return Err("autonomy_baseline_has_no_behavior_reproduction".into());}
            if report.protocol_version!=2 || report.generation!=generation || report.requirement_revision!=goal.requirement_revision || report.status!=ReportStatus::ProposedComplete{return Err("autonomy_stale_acceptance_report".into());}
            let old:Binding=decode(tx.query_row("SELECT body FROM bindings WHERE goal=?1",[id],|r|r.get(0)).map_err(sql)?)?;
            if old.workspace!=binding.workspace || old.session_id!=binding.session_id || old.permissions!=binding.permissions || old.model_options!=binding.model_options || old.artifacts!=binding.artifacts || old.shared_resources!=binding.shared_resources || old.original_transport!=binding.original_transport || binding.outputs!=plan.outputs || binding.checks.len()!=plan.checks.len(){return Err("autonomy_acceptance_binding_changed".into());}
            for (draft,frozen) in plan.checks.iter().zip(&binding.checks){
                let executable_hash=executable_hash(Path::new(&frozen.argv[0]))?;
                if draft.name!=frozen.name || draft.argv[1..]!=frozen.argv[1..] || draft.timeout_ms!=frozen.timeout_ms || draft.protected_inputs!=frozen.protected_inputs.iter().map(|p|p.relative_path.clone()).collect::<Vec<_>>() || frozen.executable_sha256.as_deref()!=Some(executable_hash.as_str()) {return Err("autonomy_acceptance_checks_changed".into());}
                for input in &frozen.protected_inputs{if hash_workspace_file(Path::new(&binding.workspace),&input.relative_path)?!=input.sha256{return Err("autonomy_acceptance_verifier_changed".into());}}
            }
            if snapshot_workspace(Path::new(&binding.workspace))?.hash!=baseline{return Err("autonomy_acceptance_baseline_changed".into());}
            let value=json!({"plan":plan,"requirementRevision":goal.requirement_revision,"generation":generation,"reportId":report_id,"baseline":baseline,"baselineLogs":logs});
            tx.execute("INSERT INTO globals(key,body) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET body=excluded.body",params![format!("acceptance-plan/{id}"),encode(&value)?]).map_err(sql)?;
            tx.execute("UPDATE bindings SET body=?2 WHERE goal=?1",params![id,encode(binding)?]).map_err(sql)?;
            let mut state:ExecutionState=tx.query_row("SELECT body FROM runtime WHERE goal=?1",[id],|r|r.get::<_,String>(0)).optional().map_err(sql)?.map(decode).transpose()?.unwrap_or_default();
            state.bootstrap_sent=false;state.finalize_sent=false;state.finalize_delivery_id.clear();state.missing_report_prompts=0;state.verification_logs=logs.to_vec();state.message="验收计划已冻结，开始实现与独立检查".into();
            tx.execute("INSERT INTO runtime(goal,body) VALUES(?1,?2) ON CONFLICT(goal) DO UPDATE SET body=excluded.body",params![id,encode(&state)?]).map_err(sql)?;
            goal.phase=Phase::Repair;put(tx,&goal)?;event(tx,id,"acceptance_activated",&encode(&value)?)?;
            Ok(())
        })
    }
}
