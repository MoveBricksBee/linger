use super::*;
use serde::{Deserialize,Serialize};
pub const MAX_SCHEDULE_TIME_MS:i64=253_402_300_799_999;
#[derive(Debug,Clone,Serialize,Deserialize,PartialEq)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct ScheduledGoal {
    pub id:String,
    pub revision:u64,
    pub title:String,
    pub requirement:String,
    pub account_id:String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id:Option<String>,
    pub thread_id:String,
    pub binding:Binding,
    pub enabled:bool,
    pub archived:bool,
    pub next_run_at_ms:Option<i64>,
    pub interval_ms:Option<i64>,
    pub event_enabled:bool,
    pub pending_events:Vec<String>,
    pub run_count:u64,
    pub missed_runs:u64,
    pub last_goal_id:Option<String>,
    pub state:String,
}
impl ScheduledGoal {
    pub fn owner(&self) -> GoalOwner<'_> {
        GoalOwner { account_id: &self.account_id, user_id: self.user_id.as_deref() }
    }
    pub fn validate(&self)->Result<()> {
        for v in [&self.id,&self.title,&self.account_id,&self.thread_id]{valid(v)?;}
        if let Some(user) = &self.user_id { valid(user)?; }
        Goal::new("schedule-validation",&self.account_id,&self.thread_id,&self.requirement)?;
        self.binding.validate()?;
        if self.next_run_at_ms.is_some_and(|v|!(0..=MAX_SCHEDULE_TIME_MS).contains(&v)) || self.interval_ms.is_some_and(|v|!(60_000..=31_536_000_000).contains(&v)) || (self.interval_ms.is_some()&&self.next_run_at_ms.is_none()&&self.run_count==0) || self.pending_events.len()>64 {return Err("autonomy_invalid_schedule".into());}
        if !self.event_enabled&&self.next_run_at_ms.is_none()&&self.run_count==0{return Err("autonomy_schedule_trigger_required".into());}
        Ok(())
    }
}
