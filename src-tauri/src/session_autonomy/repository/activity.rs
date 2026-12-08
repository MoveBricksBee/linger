//! Durable attention and a consistent, replayable view over existing events.
//! No model report is promoted to independently verified completion here.
use super::*;
use serde_json::{json, Map, Value};

pub(super) fn enqueue_notice(tx: &Transaction<'_>, g: &Goal) -> Result<()> {
    if !matches!(
        g.phase,
        Phase::NeedsInput
            | Phase::Completed
            | Phase::Cancelled
            | Phase::BudgetExhausted
            | Phase::AwaitingAcceptance
    ) {
        return Ok(());
    }
    let id = format!(
        "notice/{}",
        fingerprint(&encode(&(
            &g.id,
            g.requirement_revision,
            g.generation,
            g.phase
        ))?)
    );
    let notice = json!({"id":id,"goalId":g.id,"requirementRevision":g.requirement_revision,
        "generation":g.generation,"phase":g.phase,"body":g.requirement,
        "desktopStatus":"pending","attempts":0,"nextAttemptAtMs":0,
        "mobileStatus":"pending","acknowledged":false,"createdAtMs":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d|d.as_millis().min(i64::MAX as u128) as i64).unwrap_or(0)});
    tx.execute(
        "INSERT INTO globals(key,body) VALUES(?1,?2) ON CONFLICT(key) DO NOTHING",
        params![id, encode(&notice)?],
    )
    .map_err(sql)?;
    Ok(())
}

impl Repository {
    pub fn latest_progress(&self, goal: &Goal) -> Result<Option<Value>> {
        let revision=i64::try_from(goal.requirement_revision).map_err(|_|"autonomy_revision_limit")?;
        let row: Option<(i64, String)> = self.db.query_row(
            "SELECT rowid,body FROM reports WHERE goal=?1 AND json_extract(body,'$.requirementRevision')=?2 ORDER BY rowid DESC LIMIT 1",
            params![goal.id, revision], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(sql)?;
        row.map(|(sequence, body)| {
            let report: ExecutionReport = decode(body)?;
            Ok(json!({"sequence":sequence,"reportId":report.report_id,"stepId":report.step_id,
                "summary":report.summary,"source":"model_report","requirementRevision":report.requirement_revision}))
        }).transpose()
    }

    pub fn last_progress_phase(&self, goal: &Goal) -> Result<Option<Phase>> {
        let revision=i64::try_from(goal.requirement_revision).map_err(|_|"autonomy_revision_limit")?;
        self.db.query_row(
            "SELECT json_quote(json_extract(body,'$.phase')) FROM events WHERE goal=?1 \
             AND kind IN ('phase','control','mode') AND json_extract(body,'$.requirement_revision')=?2 \
             AND json_extract(body,'$.phase') IN ('attaching','ready','running','repair','verifying','awaiting_acceptance') \
             ORDER BY seq DESC LIMIT 1",
            params![goal.id, revision], |row| row.get(0),
        ).optional().map_err(sql)?.map(decode).transpose()
    }
    pub fn inbox(&mut self,after:&str)->Result<Value>{
        self.inbox_filtered(after, |_| true)
    }
    pub fn inbox_filtered(&mut self, after:&str, visible:impl Fn(&Goal)->bool)->Result<Value>{
        self.transaction(|tx|{
            let mut notices=read_notices(tx)?;notices.sort_by(|a,b|b["createdAtMs"].as_i64().cmp(&a["createdAtMs"].as_i64()).then_with(||a["id"].as_str().cmp(&b["id"].as_str())));
            let mut rows=vec![];
            for notice in notices{if !notice_current(tx,&notice)?{continue;}let id=notice["goalId"].as_str().ok_or("autonomy_invalid_notice")?;let goal=get(tx,id)?;if !visible(&goal){continue;}
                let binding:Option<Binding>=tx.query_row("SELECT body FROM bindings WHERE goal=?1",[id],|row|row.get::<_,String>(0)).optional().map_err(sql)?.map(decode).transpose()?;
                let runtime:ExecutionState=tx.query_row("SELECT body FROM runtime WHERE goal=?1",[id],|row|row.get::<_,String>(0)).optional().map_err(sql)?.map(decode).transpose()?.unwrap_or_default();
                rows.push(json!({"notice":notice,"goal":goal,"sessionId":binding.as_ref().map(|b|&b.session_id),"workspace":binding.as_ref().map(|b|&b.workspace),"message":runtime.message}));
            }
            let start=if after.is_empty(){0}else{rows.iter().position(|r|r["notice"]["id"]==after).map(|index|index+1).unwrap_or(0)};
            let page=rows.iter().skip(start).take(50).cloned().collect::<Vec<_>>();let more=start+page.len()<rows.len();
            Ok(json!({"rows":page,"total":rows.len(),"nextCursor":if more{page.last().map(|r|r["notice"]["id"].clone())}else{None},"resetRequired":!after.is_empty()&&start==0}))
        })
    }
    pub fn event_high_water(&self,id:&str)->Result<u64>{
        self.db.query_row("SELECT coalesce(max(seq),0) FROM events WHERE goal=?1",[id],|r|r.get::<_,i64>(0)).map(|v|v as u64).map_err(sql)
    }
    /// Goal, report projection, event page and high-water mark share one read
    /// transaction. Clients must page to highWater before advancing their cursor.
    pub fn activity(&mut self, id: &str, after: u64) -> Result<Value> {
        self.transaction(|tx| {
            let goal = get(tx,id)?;
            let high = tx.query_row("SELECT coalesce(max(seq),0) FROM events WHERE goal=?1",[id],|r|r.get::<_,i64>(0)).map_err(sql)? as u64;
            let reset = after > high;
            let cursor = if reset {0} else {after};
            let mut statement = tx.prepare("SELECT seq,kind,body FROM events WHERE goal=?1 AND seq>?2 ORDER BY seq LIMIT 200").map_err(sql)?;
            let events = statement.query_map(params![id,cursor as i64],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))
                .map_err(sql)?.map(|r|{let (seq,kind,body)=r.map_err(sql)?;Ok(json!({"sequence":seq,"kind":kind,"body":serde_json::from_str::<Value>(&body).map_err(|e|e.to_string())?}))}).collect::<Result<Vec<_>>>()?;
            let next = events.last().and_then(|e|e["sequence"].as_u64()).unwrap_or(cursor);
            let mut statement = tx.prepare("SELECT body FROM reports WHERE goal=?1 ORDER BY rowid").map_err(sql)?;
            let reports = statement.query_map([id],|r|r.get::<_,String>(0)).map_err(sql)?;
            let mut steps: Vec<Value> = vec![];
            for report in reports {
                let report: ExecutionReport = decode(report.map_err(sql)?)?;
                if report.requirement_revision != goal.requirement_revision {continue;}
                let state = match report.status {ReportStatus::Continue=>"reported_progress",ReportStatus::NeedsInput=>"needs_input",ReportStatus::ProposedComplete=>"awaiting_verification"};
                let step = json!({"id":report.step_id,"summary":report.summary,"state":state,"source":"model_report",
                    "reportId":report.report_id,"evidence":report.evidence,"generation":report.generation,"requirementRevision":report.requirement_revision});
                if let Some(old) = steps.iter_mut().find(|v|v["id"]==step["id"]) {*old=step;} else {steps.push(step);}
            }
            let notices = read_notices(tx)?.into_iter().filter(|n|n["goalId"]==id && n["requirementRevision"]==json!(goal.requirement_revision) && n["generation"]==json!(goal.generation) && n["phase"]==json!(goal.phase)).collect::<Vec<_>>();
            let plan:Option<Value>=tx.query_row("SELECT body FROM globals WHERE key=?1",[format!("acceptance-plan/{id}")],|r|r.get::<_,String>(0)).optional().map_err(sql)?.map(decode).transpose()?;
            let plan=plan.filter(|p|p["requirementRevision"]==json!(goal.requirement_revision));
            let verified = if goal.phase==Phase::Completed {
                tx.query_row("SELECT body FROM events WHERE goal=?1 AND kind='verified_complete' ORDER BY seq DESC LIMIT 1",[id],|r|r.get::<_,String>(0)).optional().map_err(sql)?.map(decode::<(String,Goal)>).transpose()?
                    .filter(|(_,completed)|completed.id==goal.id&&completed.requirement_revision==goal.requirement_revision&&completed.generation==goal.generation)
            } else {None};
            if let Some(plan)=&plan {
                let definition:AcceptancePlan=serde_json::from_value(plan["plan"].clone()).map_err(|e|e.to_string())?;
                let mut planned=vec![];
                for item in &definition.steps {
                    let report=steps.iter().find(|s|s["id"]==item.id);
                    let mut checks=definition.criteria.iter().filter(|criterion|item.criterion_ids.contains(&criterion.id)).flat_map(|criterion|criterion.check_names.clone()).collect::<Vec<_>>();checks.sort();checks.dedup();
                    let reported=report.map(|s|s["state"].clone()).unwrap_or(json!("pending"));
                    let verification=verified.as_ref().map(|(hash,_)|json!({"status":"passed","checkNames":checks,"artifactHash":hash}));
                    planned.push(json!({"id":item.id,"summary":item.title,"state":if verification.is_some(){json!("verified")}else{reported.clone()},"reportedState":reported,"source":if verification.is_some(){"host_verification"}else if report.is_some(){"model_report"}else{"acceptance_plan"},"verification":verification,"evidence":report.map(|s|s["evidence"].clone()).unwrap_or(json!([])),"dependsOn":item.depends_on,"criterionIds":item.criterion_ids}));
                }
                planned.extend(steps.into_iter().filter(|s|!definition.steps.iter().any(|p|s["id"]==p.id)));
                steps=planned;
            }
            Ok(json!({"goal":goal,"highWater":high,"nextCursor":next,"hasMore":next<high,"resetRequired":reset,"events":events,"steps":steps,"notices":notices,"acceptance":plan}))
        })
    }
    pub fn pending_notices(&mut self, now: i64) -> Result<Vec<Value>> {
        self.transaction(|tx| {
            // Backfill attention from pre-upgrade goals, including interrupted
            // old notification attempts. The same immutable key deduplicates.
            let goals: Vec<Goal> = {
                let mut query = tx.prepare("SELECT body FROM goals").map_err(sql)?;
                let rows = query
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(sql)?;
                rows.map(|r| decode(r.map_err(sql)?))
                    .collect::<Result<_>>()?
            };
            for goal in goals {
                if matches!(goal.phase,Phase::Completed|Phase::Cancelled) {
                    let runtime:Option<String>=tx.query_row("SELECT body FROM runtime WHERE goal=?1",[&goal.id],|r|r.get(0)).optional().map_err(sql)?;
                    if runtime.map(decode::<ExecutionState>).transpose()?.is_some_and(|s|!s.notified_signature.is_empty()){continue;}
                }
                enqueue_notice(tx, &goal)?;
            }
            let mut result = vec![];
            for mut n in read_notices(tx)? {
                let Some(id) = n["goalId"].as_str() else {
                    continue;
                };
                let g = get(tx, id)?;
                if n["requirementRevision"] != json!(g.requirement_revision)
                    || n["generation"] != json!(g.generation)
                    || n["phase"] != json!(g.phase)
                {
                    continue;
                }
                if n["acknowledged"] == true
                    || (n["desktopStatus"] == "accepted" && matches!(n["mobileStatus"].as_str(),Some("accepted"|"expired"|"displayed")))
                    || n["nextAttemptAtMs"].as_i64().unwrap_or(0) > now
                {
                    continue;
                }
                // Durable lease: crash after taking a notice permits a later retry.
                n["nextAttemptAtMs"] = json!(now.saturating_add(60_000));
                n["attempts"] = json!(n["attempts"].as_u64().unwrap_or(0).saturating_add(1));
                save_notice(tx, &n)?;
                result.push(n);
            }
            Ok(result)
        })
    }
    pub fn acknowledge_notice(&mut self, goal: &str, id: &str) -> Result<()> {
        if !id.starts_with("notice/") {
            return Err("autonomy_invalid_notice".into());
        }
        self.transaction(|tx| {
            let g = get(tx, goal)?;
            let body: String = tx
                .query_row("SELECT body FROM globals WHERE key=?1", [id], |r| r.get(0))
                .map_err(sql)?;
            let mut n: Value = decode(body)?;
            if n["goalId"] != goal
                || n["generation"] != json!(g.generation)
                || n["requirementRevision"] != json!(g.requirement_revision)
                || n["phase"] != json!(g.phase)
            {
                return Err("autonomy_stale_notice".into());
            }
            n["acknowledged"] = json!(true);
            save_notice(tx, &n)
        })
    }
    pub fn mobile_notice_targets(
        &mut self,
        id: &str,
        attempt: u64,
        targets: &[MobileNoticeTarget],
    ) -> Result<Vec<String>> {
        if targets.len() > 8
            || targets.iter().any(|target| {
                [&target.binding_key, &target.recipient_key].into_iter().any(|key| {
                    key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
            })
        {
            return Err("autonomy_invalid_notice_target".into());
        }
        self.transaction(|tx| {
            let body: String = tx
                .query_row("SELECT body FROM globals WHERE key=?1", [id], |r| r.get(0))
                .map_err(sql)?;
            let mut n: Value = decode(body)?;
            if n["attempts"].as_u64() != Some(attempt) {
                return Err("autonomy_stale_notice_attempt".into());
            }
            if !notice_current(tx, &n)? {
                return Ok(vec![]);
            }
            let mut deliveries = n["mobileDeliveries"].as_object().cloned().unwrap_or_default();
            for target in targets {
                if let Some(state) = deliveries.get_mut(&target.binding_key) {
                    state["recipientKey"] = json!(target.recipient_key);
                }
            }
            // A subscription can disappear during account switching. Keep its
            // successful delivery for the same phone's next subscription.
            deliveries.retain(|key, state| {
                mobile_delivery_accepted(state)
                    || targets.iter().any(|target| target.binding_key == *key)
            });
            let mut pending = Vec::new();
            for target in targets {
                if mobile_delivery_satisfied(&deliveries, target) {
                    continue;
                }
                let state = deliveries.entry(target.binding_key.clone()).or_insert_with(|| {
                    json!({"status": "pending", "recipientKey": target.recipient_key})
                });
                if state["status"] != "expired" {
                    pending.push(target.binding_key.clone());
                }
            }
            n["mobileStatus"] = json!(if targets.is_empty() {
                "no_subscription"
            } else {
                mobile_delivery_status(&deliveries)
            });
            n["mobileDeliveries"] = json!(deliveries);
            save_notice(tx, &n)?;
            Ok(pending)
        })
    }
    pub fn finish_mobile_notice(&mut self,id:&str,attempt:u64,target:&str,status:&str)->Result<()> {
        if !matches!(status,"accepted"|"retrying"|"expired"){return Err("autonomy_invalid_mobile_notice_status".into());}
        self.transaction(|tx|{
            let body:String=tx.query_row("SELECT body FROM globals WHERE key=?1",[id],|r|r.get(0)).map_err(sql)?;
            let mut n:Value=decode(body)?;
            if n["attempts"].as_u64()!=Some(attempt){return Err("autonomy_stale_notice_attempt".into());}
            let deliveries=n["mobileDeliveries"].as_object_mut().ok_or("autonomy_missing_notice_targets")?;
            let item=deliveries.get_mut(target).ok_or("autonomy_stale_notice_target")?;
            if item["status"]=="displayed" {return Ok(());}
            item["status"]=json!(status);
            item["attempts"]=json!(item["attempts"].as_u64().unwrap_or(0).saturating_add(1));
            n["mobileStatus"] = json!(mobile_delivery_status(deliveries));
            save_notice(tx, &n)
        })
    }
    pub fn mark_notice_displayed(&mut self,id:&str,target:&str,now:i64)->Result<()> {
        self.mark_visible_notice_displayed(id, target, now, |_| true)
    }
    pub fn mark_visible_notice_displayed(&mut self,id:&str,target:&str,now:i64,visible:impl Fn(&Goal)->bool)->Result<()> {
        if !id.starts_with("notice/") || target.len()!=64 || !target.bytes().all(|c|c.is_ascii_hexdigit()){return Err("autonomy_invalid_notice_receipt".into());}
        self.transaction(|tx|{
            let body:String=tx.query_row("SELECT body FROM globals WHERE key=?1",[id],|r|r.get(0)).map_err(sql)?;
            let mut n:Value=decode(body)?;
            let g=get(tx,n["goalId"].as_str().ok_or("autonomy_invalid_notice")?)?;
            if !visible(&g) {return Err("autonomy_goal_account_changed".into());}
            if n["generation"]!=json!(g.generation) || n["requirementRevision"]!=json!(g.requirement_revision) || n["phase"]!=json!(g.phase){return Err("autonomy_stale_notice".into());}
            let deliveries=n["mobileDeliveries"].as_object_mut().ok_or("autonomy_missing_notice_targets")?;
            let item=deliveries.get_mut(target).ok_or("autonomy_stale_notice_target")?;
            if item["status"]=="displayed" {return Ok(());}
            item["status"]=json!("displayed");item["displayReceiptAtMs"]=json!(now);
            if deliveries.values().all(|v|v["status"]=="displayed"){n["mobileStatus"]=json!("displayed");}
            save_notice(tx,&n)
        })
    }
    pub fn wake_mobile_notices(&mut self, now: i64, target: &MobileNoticeTarget) -> Result<()> {
        self.transaction(|tx| {
            for mut n in read_notices(tx)? {
                if !notice_current(tx, &n)? {
                    continue;
                }
                if matches!(n["phase"].as_str(), Some("completed" | "cancelled"))
                    && now.saturating_sub(n["createdAtMs"].as_i64().unwrap_or(0)) > 1_800_000
                {
                    continue;
                }
                if n["mobileDeliveries"].as_object().is_some_and(|deliveries| {
                    mobile_delivery_satisfied(deliveries, target)
                }) {
                    continue;
                }
                n["mobileStatus"] = json!("pending");
                n["nextAttemptAtMs"] = json!(0);
                save_notice(tx, &n)?;
            }
            Ok(())
        })
    }
    pub fn notice_is_current(&self,id:&str,attempt:u64)->Result<bool>{
        let body:String=self.db.query_row("SELECT body FROM globals WHERE key=?1",[id],|r|r.get(0)).map_err(sql)?;
        let n:Value=decode(body)?;
        Ok(n["attempts"].as_u64()==Some(attempt) && notice_current(&self.db,&n)?)
    }
    pub fn finish_notice(
        &mut self,
        id: &str,
        attempt: u64,
        now: i64,
        error: Option<&str>,
        mobile_enqueued: bool,
    ) -> Result<()> {
        self.transaction(|tx| {
            let body: String = tx
                .query_row("SELECT body FROM globals WHERE key=?1", [id], |r| r.get(0))
                .map_err(sql)?;
            let mut notice: Value = decode(body)?;
            if notice["attempts"].as_u64() != Some(attempt) {
                return Err("autonomy_stale_notice_attempt".into());
            }
            notice["desktopStatus"] = json!(if error.is_some() {
                "retrying"
            } else {
                "accepted"
            });
            notice["lastError"] = json!(error.map(|e| e.chars().take(500).collect::<String>()));
            let mut delay = 2_000_i64
                .saturating_mul(1_i64 << attempt.min(8))
                .min(300_000);
            if notice["mobileStatus"]=="no_subscription" {delay=delay.max(60_000);}
            notice["nextAttemptAtMs"] = json!(now.saturating_add(delay));
            if mobile_enqueued {
                notice["mobileStatus"] = json!("requested");
            }
            save_notice(tx, &notice)
        })
    }
}

fn mobile_delivery_accepted(delivery: &Value) -> bool {
    matches!(delivery["status"].as_str(), Some("accepted" | "displayed"))
}

fn mobile_delivery_satisfied(deliveries: &Map<String, Value>, target: &MobileNoticeTarget) -> bool {
    let binding = deliveries.get(&target.binding_key);
    binding.is_some_and(mobile_delivery_accepted)
        || deliveries.values().any(|delivery| {
            // Older records only know the binding. Honor their successful delivery
            // on an unknown binding while allowing an existing failed binding to retry.
            mobile_delivery_accepted(delivery)
                && delivery["recipientKey"].as_str().map_or(binding.is_none(), |key| {
                    key == target.recipient_key
                })
        })
}

fn mobile_delivery_status(deliveries: &Map<String, Value>) -> &'static str {
    if deliveries.values().any(|v| !mobile_delivery_accepted(v) && v["status"] != "expired") {
        "retrying"
    } else if deliveries.values().any(|v| v["status"] == "expired") {
        "expired"
    } else if deliveries.values().all(|v| v["status"] == "displayed") {
        "displayed"
    } else {
        "accepted"
    }
}

fn notice_current(db:&Connection,n:&Value)->Result<bool>{
    let g=get(db,n["goalId"].as_str().ok_or("autonomy_invalid_notice")?)?;
    Ok(n["acknowledged"]!=true && n["generation"]==json!(g.generation) && n["requirementRevision"]==json!(g.requirement_revision) && n["phase"]==json!(g.phase))
}
fn read_notices(db: &Connection) -> Result<Vec<Value>> {
    let mut statement = db
        .prepare("SELECT body FROM globals WHERE key LIKE 'notice/%' ORDER BY key")
        .map_err(sql)?;
    let rows = statement
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(sql)?;
    rows.map(|r| decode(r.map_err(sql)?)).collect()
}
fn save_notice(tx: &Transaction<'_>, notice: &Value) -> Result<()> {
    tx.execute(
        "UPDATE globals SET body=?2 WHERE key=?1",
        params![
            notice["id"].as_str().ok_or("autonomy_invalid_notice")?,
            encode(notice)?
        ],
    )
    .map_err(sql)?;
    event(tx,notice["goalId"].as_str().ok_or("autonomy_invalid_notice")?,"notice_changed",&encode(notice)?)?;
    Ok(())
}
