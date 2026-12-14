use super::*;
use serde_json::{json,Value};
fn key(id:&str)->String{format!("schedule/{id}")}
fn save(tx:&Transaction<'_>,value:&ScheduledGoal)->Result<()> {
    tx.execute("INSERT INTO globals(key,body) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET body=excluded.body",params![key(&value.id),encode(value)?]).map_err(sql)?;Ok(())
}
fn load(db:&Connection,id:&str)->Result<ScheduledGoal>{decode(db.query_row("SELECT body FROM globals WHERE key=?1",[key(id)],|r|r.get(0)).map_err(sql)?)}
fn all(db:&Connection)->Result<Vec<ScheduledGoal>>{
    let mut statement=db.prepare("SELECT body FROM globals WHERE key LIKE 'schedule/%' ORDER BY key").map_err(sql)?;
    let rows=statement.query_map([],|r|r.get::<_,String>(0)).map_err(sql)?;rows.map(|r|decode(r.map_err(sql)?)).collect()
}
impl Repository {
    pub fn schedules(&self)->Result<Vec<ScheduledGoal>>{
        let mut values=all(&self.db)?;
        for value in &mut values {
            if value.state=="running" {
                if let Some(goal)=value.last_goal_id.as_deref().map(|id|self.get(id)).transpose()? {
                    if goal.phase.terminal(){value.state=if value.enabled{"scheduled"}else if goal.phase==Phase::Completed{"completed"}else{"stopped"}.into();}
                }
            }
        }
        Ok(values)
    }
    pub fn save_schedule(&mut self,operation:&str,expected:u64,draft:&ScheduledGoal)->Result<ScheduledGoal>{
        self.save_schedule_with_artifacts(operation, expected, draft, || Ok(Vec::new()))
    }

    /// Capture new input only when the edit can actually be accepted. A replay
    /// returns its original immutable snapshot, never the current conversation.
    pub fn save_schedule_with_artifacts(
        &mut self, operation: &str, expected: u64, draft: &ScheduledGoal,
        capture: impl FnOnce() -> Result<Vec<ArtifactRef>>,
    ) -> Result<ScheduledGoal> {
        valid(operation)?;draft.validate()?;let hash=fingerprint(&encode(&json!(["save-schedule",expected,draft.id,draft.title,draft.requirement,draft.account_id,draft.user_id,draft.thread_id,draft.binding.session_id,draft.binding.workspace,draft.enabled,draft.archived,draft.next_run_at_ms,draft.interval_ms,draft.event_enabled]))?);
        self.transaction(|tx|{
            verify_session_owner(tx, &draft.binding.session_id, draft.owner())?;
            let replay:Option<(String,String)>=tx.query_row("SELECT fingerprint,result FROM operations WHERE id=?1",[operation],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql)?;
            if let Some((prior,result))=replay{if prior!=hash{return Err("autonomy_operation_conflict".into());}return decode(result);}
            let old:Option<String>=tx.query_row("SELECT body FROM globals WHERE key=?1",[key(&draft.id)],|r|r.get(0)).optional().map_err(sql)?;
            let old:ScheduledGoal=old.map(decode).transpose()?.unwrap_or_else(||ScheduledGoal{revision:0,..draft.clone()});
            if old.revision!=expected{return Err("autonomy_schedule_revision_conflict".into());}
            if old.revision!=0&&(old.owner()!=draft.owner()||old.thread_id!=draft.thread_id||old.binding.session_id!=draft.binding.session_id||old.binding.workspace!=draft.binding.workspace){return Err("autonomy_schedule_identity_changed".into());}
            let mut next=draft.clone();next.revision=expected.checked_add(1).ok_or("autonomy_revision_limit")?;
            next.binding.artifacts.extend(capture()?);
            next.binding.validate()?;
            next.run_count=if expected==0{0}else{old.run_count};next.missed_runs=if expected==0{0}else{old.missed_runs};next.last_goal_id=if expected==0{None}else{old.last_goal_id};next.pending_events=if expected==0{vec![]}else{old.pending_events};next.state=if next.archived{"archived"}else if next.enabled{"scheduled"}else{"disabled"}.into();
            save(tx,&next)?;tx.execute("INSERT INTO operations(id,fingerprint,result) VALUES(?1,?2,?3)",params![operation,hash,encode(&next)?]).map_err(sql)?;Ok(next)
        })
    }
    pub fn trigger_schedule(&mut self,id:&str,event_id:&str)->Result<bool>{
        valid(id)?;valid(event_id)?;
        self.transaction(|tx|{
            let mut schedule=load(tx,id)?;
            let event_key=format!("schedule-event/{}/{}",id,fingerprint(event_id));
            let existed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM globals WHERE key=?1)",[&event_key],|r|r.get(0)).map_err(sql)?;
            // A retried event receipt is a no-op even if settings changed.
            if existed{return Ok(false);}
            if !schedule.enabled||schedule.archived||!schedule.event_enabled{return Err("autonomy_schedule_event_disabled".into());}
            if schedule.pending_events.len()>=64{return Err("autonomy_schedule_event_queue_full".into());}
            schedule.pending_events.push(fingerprint(event_id));save(tx,&schedule)?;
            tx.execute("INSERT INTO globals(key,body) VALUES(?1,?2)",params![event_key,encode(&json!({"accepted":true,"scheduleRevision":schedule.revision}))?]).map_err(sql)?;Ok(true)
        })
    }
    #[cfg(test)]
    pub fn control_schedule(&mut self,operation:&str,id:&str,expected:u64,enabled:bool,archived:bool)->Result<ScheduledGoal>{
        self.control_schedule_with_binding_check(operation,id,expected,enabled,archived, |_| Ok(()))
    }

    pub fn control_schedule_with_binding_check(
        &mut self, operation: &str, id: &str, expected: u64, enabled: bool, archived: bool,
        check_binding: impl FnOnce(&ScheduledGoal) -> Result<()>,
    ) -> Result<ScheduledGoal> {
        valid(operation)?;valid(id)?;let hash=fingerprint(&encode(&json!(["control-schedule",id,expected,enabled,archived]))?);
        self.transaction(|tx|{
            let replay:Option<(String,String)>=tx.query_row("SELECT fingerprint,result FROM operations WHERE id=?1",[operation],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql)?;
            if let Some((prior,result))=replay{if prior!=hash{return Err("autonomy_operation_conflict".into());}return decode(result);}
            let mut value=load(tx,id)?;if value.revision!=expected{return Err("autonomy_schedule_revision_conflict".into());}
            if enabled && !archived {
                if value.next_run_at_ms.is_none() && !value.event_enabled {
                    return Err("autonomy_schedule_trigger_required".into());
                }
                // Only a new enable needs a live binding. A committed receipt
                // remains replayable when the original session is unavailable.
                check_binding(&value)?;
            }
            value.revision=value.revision.checked_add(1).ok_or("autonomy_revision_limit")?;value.enabled=enabled&&!archived;value.archived=archived;value.state=if archived{"archived"}else if enabled{"scheduled"}else{"disabled"}.into();save(tx,&value)?;
            tx.execute("INSERT INTO operations(id,fingerprint,result) VALUES(?1,?2,?3)",params![operation,hash,encode(&value)?]).map_err(sql)?;Ok(value)
        })
    }
    /// Registers the logical goal and advances the trigger in one transaction.
    /// Dispatch, resource claims, quota, budgets and verification remain owned by
    /// the ordinary controller; this method never starts a model process.
    pub fn has_due_schedule(&self, now: i64) -> Result<bool> {
        Ok(all(&self.db)?.iter().any(|schedule| schedule_due(schedule, now)))
    }

    pub fn start_due_schedules(&mut self,now:i64, owner: GoalOwner<'_>, binding_is_current: impl Fn(&ScheduledGoal) -> bool)->Result<Vec<String>>{
        if !(0..=MAX_SCHEDULE_TIME_MS).contains(&now){return Err("autonomy_invalid_schedule_clock".into());}
        self.transaction(|tx|{
            let mut started=vec![];
            let mut due = Vec::new();
            for schedule in all(tx)? {
                if !schedule_due(&schedule, now) || schedule.owner() != owner { continue; }
                let last_started: Option<i64> = tx.query_row(
                    "SELECT MAX(seq) FROM events WHERE goal=?1 AND kind='scheduled_start'",
                    [schedule.last_goal_id.as_deref()], |row| row.get(0),
                ).map_err(sql)?;
                due.push((last_started, schedule));
            }
            // Never-run rules first, then the least recently started. This
            // persists fairness when several rules share a single session.
            due.sort_by(|(a, lhs), (b, rhs)| a.cmp(b).then_with(|| lhs.id.cmp(&rhs.id)));
            for (_, mut schedule) in due {
                if !binding_is_current(&schedule) { continue; }
                match verify_session_owner(tx, &schedule.binding.session_id, owner) {
                    Ok(()) => {},
                    Err(error) if error == "autonomy_goal_account_changed" => continue,
                    Err(error) => return Err(error),
                }
                let busy:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM goals g LEFT JOIN bindings b ON b.goal=g.id WHERE g.phase NOT IN ('\"completed\"','\"cancelled\"') AND (json_extract(b.body,'$.sessionId')=?1 OR (g.account=?2 AND g.thread=?3)))",params![schedule.binding.session_id,schedule.account_id,schedule.thread_id],|r|r.get(0)).map_err(sql)?;
                if busy {if schedule.state!="waiting_previous"{schedule.state="waiting_previous".into();save(tx,&schedule)?;}continue;}
                let counter=schedule.run_count.checked_add(1).ok_or("autonomy_schedule_run_limit")?;
                let event_due = schedule_event_due(&schedule);
                let time_due = schedule.next_run_at_ms.is_some_and(|at| at <= now);
                // When both are due, alternate using the last persisted
                // dispatch receipt. Prefer the clock for the first tie.
                let last_was_time = if event_due && time_due {
                    let last_trigger: Option<String> = tx.query_row(
                        "SELECT json_extract(body, '$.trigger') FROM events
                         WHERE goal=?1 AND kind='scheduled_start' ORDER BY seq DESC LIMIT 1",
                        [schedule.last_goal_id.as_deref()], |row| row.get(0),
                    ).optional().map_err(sql)?.flatten();
                    last_trigger.is_some_and(|trigger| trigger.starts_with("time:"))
                } else { false };
                let trigger=if event_due && (!time_due || last_was_time) {
                    format!("event:{}",schedule.pending_events.remove(0))
                } else {
                    format!("time:{}",schedule.next_run_at_ms.unwrap_or(now))
                };
                let goal_id=format!("scheduled-{}",fingerprint(&format!("{}:{}:{counter}:{trigger}",schedule.id,schedule.revision)));
                let mut goal=Goal::new(&goal_id,&schedule.account_id,&schedule.thread_id,&schedule.requirement)?;
                goal.user_id.clone_from(&schedule.user_id);
                goal.mode=Mode::Unattended;goal.phase=Phase::Attaching;goal.generation=1;goal.control_revision=1;
                tx.execute("INSERT INTO goals(id,account,thread,phase,body) VALUES(?1,?2,?3,?4,?5)",params![goal.id,goal.account_id,goal.thread_id,encode(&goal.phase)?,encode(&goal)?]).map_err(sql)?;
                tx.execute("INSERT INTO bindings(goal,body) VALUES(?1,?2)",params![goal.id,encode(&schedule.binding)?]).map_err(sql)?;
                if schedule.binding.checks.is_empty(){tx.execute("INSERT INTO globals(key,body) VALUES(?1,'true')",[format!("acceptance-enabled/{}",goal.id)]).map_err(sql)?;}
                event(tx,&goal.id,"scheduled_start",&encode(&json!({"scheduleId":schedule.id,"scheduleRevision":schedule.revision,"trigger":trigger,"goal":goal}))?)?;
                if trigger.starts_with("time:") {
                    schedule.next_run_at_ms=if let Some(interval)=schedule.interval_ms {
                        let due=schedule.next_run_at_ms.unwrap_or(now);let missed=now.saturating_sub(due)/interval;
                        schedule.missed_runs=schedule.missed_runs.saturating_add(missed as u64);
                        let next=due.checked_add(missed.saturating_add(1).saturating_mul(interval)).filter(|value|*value<=MAX_SCHEDULE_TIME_MS);
                        if next.is_none(){schedule.interval_ms=None;}next
                    }else{None};
                    if schedule.next_run_at_ms.is_none()&&!schedule.event_enabled {schedule.enabled=false;}
                }
                schedule.run_count=counter;schedule.last_goal_id=Some(goal.id.clone());schedule.state="running".into();save(tx,&schedule)?;started.push(schedule.binding.session_id);
            }
            Ok(started)
        })
    }
    pub fn schedule_status(&self)->Result<Value>{Ok(json!({"schedules":self.schedules()?}))}
}

fn schedule_due(schedule: &ScheduledGoal, now: i64) -> bool {
    schedule.enabled && !schedule.archived && (schedule.next_run_at_ms.is_some_and(|at| at <= now) || schedule_event_due(schedule))
}

fn schedule_event_due(schedule: &ScheduledGoal) -> bool {
    // Keep received events durable while their trigger is disabled; a time
    // trigger must not consume a queued event instead of advancing its clock.
    schedule.event_enabled && !schedule.pending_events.is_empty()
}
