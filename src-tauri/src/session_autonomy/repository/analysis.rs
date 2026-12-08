use super::*;
use serde_json::{json,Value};
use std::collections::BTreeMap;
impl Repository {
    pub fn record_native_usage(&mut self,goal_id:&str,thread:&str,turn:&str,usage:&Value)->Result<()> {
        let goal=self.get(goal_id)?;let binding=self.binding(goal_id)?.ok_or("autonomy_binding_missing")?;
        if goal.thread_id!=thread||self.runtime(goal_id)?.last_turn_id!=turn{return Err("autonomy_usage_identity_mismatch".into());}
        for group in ["total","last"]{for key in ["totalTokens","inputTokens","cachedInputTokens","outputTokens","reasoningOutputTokens"]{if !usage[group][key].as_u64().is_some_and(|n|n<=9_007_199_254_740_991){return Err("autonomy_invalid_native_usage".into());}}}
        let key=format!("native-usage/{}",fingerprint(&json!([goal.account_id,goal.user_id,thread]).to_string()));
        if let Some(prior)=self.global(&key)?{if prior["usage"]["total"]["totalTokens"].as_u64().unwrap_or(0)>usage["total"]["totalTokens"].as_u64().unwrap_or(0){return Ok(());}}
        self.set_global(&key,&json!({"source":"native_thread_token_usage","scope":"thread_lifetime","goalId":goal.id,"threadId":thread,"turnId":turn,"workspace":binding.workspace,"usage":usage}))
    }
    pub fn analysis(&mut self)->Result<Value>{
        self.analysis_filtered(|_| true)
    }
    pub fn analysis_filtered(&mut self, visible:impl Fn(&Goal)->bool)->Result<Value>{
        self.transaction(|tx|{
            let mut statement=tx.prepare("SELECT g.body,b.body FROM goals g LEFT JOIN bindings b ON b.goal=g.id ORDER BY g.rowid").map_err(sql)?;
            let rows=statement.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?))).map_err(sql)?;
            let mut projects:BTreeMap<String,Value>=BTreeMap::new();
            let mut totals=json!({"goals":0,"completed":0,"cancelled":0,"attention":0,"roundsUsed":0,"activeMs":0});
            let mut goal_ids=std::collections::HashSet::new();
            for row in rows {
                let (body,binding)=row.map_err(sql)?;let goal:Goal=decode(body)?;
                if !visible(&goal) {continue;}
                goal_ids.insert(goal.id);
                let binding:Option<Binding>=binding.map(decode).transpose()?;
                let workspace=binding.as_ref().map(|b|b.workspace.clone()).unwrap_or_default();
                let project=projects.entry(workspace.clone()).or_insert_with(||json!({"workspace":workspace,"goals":0,"completed":0,"cancelled":0,"attention":0,"roundsUsed":0,"activeMs":0,"phases":{}}));
                for metric in [&mut totals,&mut *project]{
                    for (key,value) in [("goals",1),("completed",u64::from(goal.phase==Phase::Completed)),("cancelled",u64::from(goal.phase==Phase::Cancelled)),("attention",u64::from(matches!(goal.phase,Phase::NeedsInput|Phase::AwaitingAcceptance|Phase::BudgetExhausted|Phase::Reconciling))),("roundsUsed",goal.rounds_used as u64),("activeMs",goal.active_ms)]{
                        metric[key]=json!(metric[key].as_u64().unwrap_or(0).saturating_add(value));
                    }
                }
                let phase=serde_json::to_value(goal.phase).map_err(|e|e.to_string())?.as_str().ok_or("autonomy_invalid_phase")?.to_owned();
                project["phases"][&phase]=json!(project["phases"][&phase].as_u64().unwrap_or(0).saturating_add(1));
            }
            let high=tx.query_row("SELECT coalesce(max(seq),0) FROM events",[],|r|r.get::<_,i64>(0)).map_err(sql)?;
            let mut native=tx.prepare("SELECT body FROM globals WHERE key LIKE 'native-usage/%'").map_err(sql)?;
            let rows=native.query_map([],|row|row.get::<_,String>(0)).map_err(sql)?;
            let mut tokens=json!({"totalTokens":0,"inputTokens":0,"cachedInputTokens":0,"outputTokens":0,"reasoningOutputTokens":0});let mut threads=0;
            for row in rows{let record:Value=decode(row.map_err(sql)?)?;
                if !record["goalId"].as_str().is_some_and(|id|goal_ids.contains(id)) {continue;}
                let workspace=record["workspace"].as_str().unwrap_or("");threads+=1;
                for key in ["totalTokens","inputTokens","cachedInputTokens","outputTokens","reasoningOutputTokens"]{let count=record["usage"]["total"][key].as_u64().unwrap_or(0);tokens[key]=json!(tokens[key].as_u64().unwrap_or(0).saturating_add(count));if let Some(project)=projects.get_mut(workspace){if project.get("nativeTokens").is_none(){project["nativeTokens"]=json!({});}project["nativeTokens"][key]=json!(project["nativeTokens"][key].as_u64().unwrap_or(0).saturating_add(count));}}
            }
            Ok(json!({"totals":totals,"projects":projects.into_values().collect::<Vec<_>>(),"highWater":high,"billing":{"available":false,"apiCost":null,"tokens":if threads>0{tokens}else{Value::Null},"tokenScope":"thread_lifetime_latest","threads":threads,"reason":if threads>0{"native_usage_available_billed_amount_unreported"}else{"native_usage_not_reported"}}}))
        })
    }
}
