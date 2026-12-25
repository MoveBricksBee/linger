use super::*;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};
const APP: i64 = 0x4c534131;
mod activity;
mod acceptance;
mod analysis;
mod schedules;
mod visuals;
pub struct Repository {
    db: Connection,
}
fn sql(e: rusqlite::Error) -> String {
    format!("autonomy_storage: {e}")
}
fn encode<T: Serialize + ?Sized>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}
fn decode<T: DeserializeOwned>(v: String) -> Result<T> {
    serde_json::from_str(&v).map_err(|_| "autonomy_invalid_record".into())
}
pub fn fingerprint(payload: &str) -> String {
    format!("{:x}", Sha256::digest(payload.as_bytes()))
}
fn get(tx: &Connection, id: &str) -> Result<Goal> {
    tx.query_row("SELECT body FROM goals WHERE id=?1", [id], |r| r.get(0))
        .map_err(sql)
        .and_then(decode)
}
fn put(tx: &Transaction<'_>, g: &Goal) -> Result<()> {
    tx.execute(
        "UPDATE goals SET body=?2,phase=?3,thread=?4 WHERE id=?1",
        params![g.id, encode(g)?, encode(&g.phase)?, g.thread_id],
    )
    .map_err(sql)?;
    activity::enqueue_notice(tx, g)?;
    Ok(())
}
fn intent(tx: &Connection, id: &str) -> Result<Option<Intent>> {
    tx.query_row("SELECT body FROM intents WHERE id=?1", [id], |r| r.get(0))
        .optional()
        .map_err(sql)?
        .map(decode)
        .transpose()
}
fn put_intent(tx: &Transaction<'_>, i: &Intent) -> Result<()> {
    tx.execute(
        "UPDATE intents SET body=?2,state=?3 WHERE id=?1",
        params![i.delivery_id, encode(i)?, i.state.key()],
    )
    .map_err(sql)?;
    Ok(())
}
fn event(tx: &Transaction<'_>, goal: &str, kind: &str, body: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO events(goal,kind,body) VALUES(?1,?2,?3)",
        params![goal, kind, body],
    )
    .map_err(sql)?;
    Ok(())
}
impl Repository {
    pub fn open(path: &Path) -> Result<Self> {
        if path.file_name().and_then(|v| v.to_str()) != Some("session_autonomy.db") {
            return Err("autonomy_wrong_database".into());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut db = Connection::open(path).map_err(sql)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(sql)?;
        let app: i64 = db
            .query_row("PRAGMA application_id", [], |r| r.get(0))
            .map_err(sql)?;
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(sql)?;
        let tables: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'",
                [],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if (app != 0 && app != APP) || (app == 0 && tables != 0) || version > 4 {
            return Err("autonomy_database_incompatible".into());
        }
        if app==APP && tables>0 && version<4 {
            // VACUUM INTO takes a consistent SQLite snapshot, including WAL.
            // Copying only the main .db would silently omit committed rows.
            let integrity:String=db.query_row("PRAGMA integrity_check(1)",[],|row|row.get(0)).map_err(sql)?;
            if integrity!="ok"{return Err("autonomy_migration_source_corrupt".into());}
            let stamp=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e|e.to_string())?.as_nanos();
            let backup=path.with_file_name(format!("session-autonomy-backup-v{version}-{}-{stamp}.db",std::process::id()));
            db.execute("VACUUM INTO ?1",[backup.to_string_lossy().as_ref()]).map_err(|e|format!("autonomy_migration_backup_failed: {e}"))?;
            std::fs::OpenOptions::new().read(true).write(true).open(&backup).and_then(|file|file.sync_all()).map_err(|e|format!("autonomy_migration_backup_sync: {e}"))?;
            let copy=Connection::open_with_flags(&backup,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(sql)?;
            let valid:String=copy.query_row("PRAGMA integrity_check(1)",[],|row|row.get(0)).map_err(sql)?;
            if valid!="ok"{return Err("autonomy_migration_backup_corrupt".into());}
        }
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;",
        )
        .map_err(sql)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS goals(id TEXT PRIMARY KEY,account TEXT NOT NULL,thread TEXT NOT NULL,phase TEXT NOT NULL,body TEXT NOT NULL);
            CREATE UNIQUE INDEX IF NOT EXISTS one_active_goal ON goals(account,thread) WHERE phase NOT IN ('\"completed\"','\"cancelled\"');
            CREATE TABLE IF NOT EXISTS operations(id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,result TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS claims(owner TEXT PRIMARY KEY,token TEXT NOT NULL,generation INTEGER NOT NULL,body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS intents(id TEXT PRIMARY KEY,goal TEXT NOT NULL REFERENCES goals(id),state TEXT NOT NULL,body TEXT NOT NULL);
            CREATE UNIQUE INDEX IF NOT EXISTS one_active_intent ON intents(goal) WHERE state IN ('prepared','sending','unknown','accepted');
            CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT,goal TEXT NOT NULL,kind TEXT NOT NULL,body TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS schedule_start_by_goal ON events(goal,seq) WHERE kind='scheduled_start';
            CREATE TABLE IF NOT EXISTS bindings(goal TEXT PRIMARY KEY REFERENCES goals(id),body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS runtime(goal TEXT PRIMARY KEY REFERENCES goals(id),body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS reports(id TEXT PRIMARY KEY,goal TEXT NOT NULL REFERENCES goals(id),fingerprint TEXT NOT NULL,body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS globals(key TEXT PRIMARY KEY,body TEXT NOT NULL); PRAGMA user_version=4;").map_err(sql)?;
        // Use the constant rather than trusting a copied numeric pragma.
        tx.pragma_update(None, "application_id", APP).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(Self { db })
    }
    fn transaction<T>(&mut self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)?;
        let value = f(&tx)?;
        tx.commit().map_err(sql)?;
        Ok(value)
    }
    pub fn get(&self, id: &str) -> Result<Goal> {
        get(&self.db, id)
    }
    /// A mode handoff cannot send a fixed reply until prior writers and receipts drain.
    pub fn auto_reply_ready(&self, id: &str) -> Result<bool> {
        let goal = self.get(id)?;
        Ok(goal.mode == Mode::AutoReply
            && !matches!(goal.phase, Phase::Reconciling | Phase::Quiescing)
            && self.claim_token(id)?.is_none()
            && self.intents_for(id)?.iter().all(|intent| {
                !matches!(intent.state, DeliveryState::Sending | DeliveryState::Unknown | DeliveryState::Accepted)
            }))
    }
    pub fn create(&mut self, operation: &str, goal: &Goal) -> Result<Goal> {
        valid(operation)?;
        goal.validate_initial()?;
        let hash = fingerprint(&encode(goal)?);
        self.transaction(|tx| {
            let prior: Option<(String, String)> = tx
                .query_row(
                    "SELECT fingerprint,result FROM operations WHERE id=?1",
                    [operation],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sql)?;
            if let Some((old, body)) = prior {
                if old != hash {
                    return Err("autonomy_operation_conflict".into());
                }
                return decode(body);
            }
            tx.execute(
                "INSERT INTO goals(id,account,thread,phase,body) VALUES(?1,?2,?3,?4,?5)",
                params![
                    goal.id,
                    goal.account_id,
                    goal.thread_id,
                    encode(&goal.phase)?,
                    encode(goal)?
                ],
            )
            .map_err(sql)?;
            tx.execute(
                "INSERT INTO operations VALUES(?1,?2,?3)",
                params![operation, hash, encode(goal)?],
            )
            .map_err(sql)?;
            event(tx, &goal.id, "created", &encode(goal)?)?;
            Ok(goal.clone())
        })
    }
    pub fn set_mode(&mut self, id: &str, expected: u64, mode: Mode) -> Result<Goal> {
        self.transaction(|tx| {
            let mut g = get(tx, id)?;
            if g.control_revision != expected {
                return Err("autonomy_revision_conflict".into());
            }
            if g.phase.terminal() {
                return Err("autonomy_terminal".into());
            }
            if mode == Mode::Unattended && !g.has_budget() {
                return Err("autonomy_budget_exhausted".into());
            }
            g.control_revision = g
                .control_revision
                .checked_add(1)
                .ok_or("autonomy_revision_limit")?;
            g.generation = g
                .generation
                .checked_add(1)
                .ok_or("autonomy_revision_limit")?;
            g.mode = mode;
            g.phase = if mode == Mode::Unattended {
                Phase::Attaching
            } else {
                Phase::Paused
            };
            put(tx, &g)?;
            event(tx, id, "mode", &encode(&g)?)?;
            Ok(g)
        })
    }
    /// Trusted host transitions only; never expose directly to model reports.
    pub fn transition(&mut self, id: &str, generation: u64, next: Phase) -> Result<Goal> {
        self.transaction(|tx| {
            let mut g = get(tx, id)?;
            if g.generation != generation {
                return Err("autonomy_stale_owner".into());
            }
            if g.phase == next {
                return Ok(g);
            }
            if !g.phase.permits(next) {
                return Err("autonomy_invalid_transition".into());
            }
            g.phase = next;
            put(tx, &g)?;
            event(tx, id, "phase", &encode(&g)?)?;
            Ok(g)
        })
    }
    /// Shared by all executors. No automatic lease expiry implies writers settled.
    pub fn acquire(
        &mut self,
        owner: &str,
        token: &str,
        generation: u64,
        resources: &[Resource],
    ) -> Result<()> {
        self.transaction(|tx| {
            Self::acquire_in(tx, owner, token, generation, resources, |_, _| Ok("autonomy_resource_busy"))
        })
        .map(|_| ())
    }

    /// An explicit stop or a newer control can arrive while a worker is waiting
    /// for admission. Check its authority inside the same transaction as the claim.
    pub(crate) fn acquire_for_goal(&mut self, goal: &Goal, token: &str, resources: &[Resource]) -> Result<()> {
        self.transaction(|tx| {
            let current = get(tx, &goal.id)?;
            if current.generation != goal.generation || current.mode != Mode::Unattended
                || current.phase != goal.phase || current.phase.terminal()
            {
                return Err("autonomy_stale_owner".into());
            }
            Self::acquire_in(tx, &goal.id, token, goal.generation, resources, |_, _| Ok("autonomy_resource_busy"))
        }).map(|_| ())
    }

    /// Returns true if an active `git_delivery` operation holds a directory barrier overlapping `workspace`.
    pub(crate) fn has_git_operation_on(&mut self, workspace: &Path) -> Result<bool> {
        let target = Resource::directory(workspace)?;
        let mut stmt = self
            .db
            .prepare("SELECT owner,body FROM claims WHERE owner LIKE 'git:%'")
            .map_err(sql)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(sql)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(sql)?;
        for (_, body) in rows {
            let held: Vec<Resource> = decode(body)?;
            if held.iter().any(|item| item.overlaps(&target)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Returns claims overlapping `resources` that do not belong to `owner`.
    pub(crate) fn blocking_owners(&mut self, owner: &str, resources: &[Resource]) -> Result<Vec<String>> {
        let mut stmt = self
            .db
            .prepare("SELECT owner,body FROM claims WHERE owner!=?1 ORDER BY owner")
            .map_err(sql)?;
        let rows = stmt
            .query_map([owner], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(sql)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(sql)?;
        let mut blockers = Vec::new();
        for (other, body) in rows {
            let held: Vec<Resource> = decode(body)?;
            if held.iter().any(|a| resources.iter().any(|b| a.overlaps(b))) {
                blockers.push(other);
            }
        }
        Ok(blockers)
    }

    pub(crate) fn acquire_workflow_writer(&mut self) -> Result<bool> {
        let owner = "legacy-workflows";
        let fence = Resource::Fence {
            domain: "workspace-writers".into(),
            shared: false,
        };
        self.transaction(|tx| Self::acquire_in(tx, owner, owner, 0, &[fence], |tx, blocker| {
            if blocker.starts_with("legacy-team:") {
                return Ok("workflow_writer_busy:team");
            }
            let is_goal: bool = tx
                .query_row("SELECT EXISTS(SELECT 1 FROM goals WHERE id=?1)", [blocker], |r| r.get(0))
                .map_err(sql)?;
            Ok(if is_goal { "workflow_writer_busy:autonomy" } else { "autonomy_resource_busy" })
        }))
    }

    /// Returns true when this transaction created the owner's claim.
    fn acquire_in(
        tx: &Transaction<'_>,
        owner: &str,
        token: &str,
        generation: u64,
        resources: &[Resource],
        conflict: impl FnOnce(&Transaction<'_>, &str) -> Result<&'static str>,
    ) -> Result<bool> {
        valid(owner)?;
        valid(token)?;
        if resources.is_empty() {
            return Err("autonomy_empty_resources".into());
        }
        let generation = i64::try_from(generation).map_err(|_| "autonomy_revision_limit")?;
        let rows = {
            let mut stmt = tx
                .prepare("SELECT owner,token,generation,body FROM claims")
                .map_err(sql)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(sql)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(sql)?
        };
        let mut fresh = true;
        for (old_owner, old_token, old_gen, body) in rows {
            let held: Vec<Resource> = decode(body)?;
            if old_owner == owner {
                if old_token == token && old_gen == generation {
                    fresh = false;
                    if held == resources { return Ok(false); }
                    if held.iter().all(|r| resources.contains(r)) { continue; }
                }
                return Err("autonomy_owner_already_claimed".into());
            }
            if held.iter().any(|a| resources.iter().any(|b| a.overlaps(b))) {
                return Err(conflict(tx, &old_owner)?.into());
            }
        }
        tx.execute(
            "INSERT INTO claims VALUES(?1,?2,?3,?4) ON CONFLICT(owner) DO UPDATE SET body=excluded.body",
            params![owner, token, generation, encode(&resources)?],
        )
        .map_err(sql)?;
        Ok(fresh)
    }
    pub fn release(&mut self, owner: &str, token: &str, writers_settled: bool) -> Result<()> {
        if !writers_settled {
            return Err("autonomy_writers_unsettled".into());
        }
        self.transaction(|tx| {
            let n = tx
                .execute(
                    "DELETE FROM claims WHERE owner=?1 AND token=?2",
                    params![owner, token],
                )
                .map_err(sql)?;
            if n != 1 {
                return Err("autonomy_stale_owner".into());
            }
            Ok(())
        })
    }
    pub fn prepare(
        &mut self,
        id: &str,
        generation: u64,
        token: &str,
        delivery: &str,
        payload: &str,
    ) -> Result<Intent> {
        self.prepare_kind(id, generation, token, delivery, payload, true)
    }
    pub fn prepare_finalize(
        &mut self,
        id: &str,
        generation: u64,
        token: &str,
        delivery: &str,
        payload: &str,
    ) -> Result<Intent> {
        self.prepare_kind(id, generation, token, delivery, payload, false)
    }
    fn prepare_kind(
        &mut self,
        id: &str,
        generation: u64,
        token: &str,
        delivery: &str,
        payload: &str,
        work_round: bool,
    ) -> Result<Intent> {
        valid(delivery)?;
        if payload.is_empty() || payload.len() > 1_048_576 {
            return Err("autonomy_invalid_payload".into());
        }
        let hash = fingerprint(payload);
        self.transaction(|tx|{
            if let Some(old)=intent(tx,delivery)? {
                if old.goal_id!=id || old.payload_hash!=hash || old.work_round!=work_round {return Err("autonomy_delivery_conflict".into());}
                return Ok(old);
            }
            let mut g=get(tx,id)?;
            if g.generation!=generation || g.mode!=Mode::Unattended || !matches!(g.phase,Phase::Ready|Phase::Repair) {
                return Err("autonomy_not_ready".into());
            }
            let held:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM claims WHERE owner=?1 AND token=?2 AND generation=?3)",
                params![id,token,i64::try_from(generation).map_err(|_|"autonomy_revision_limit")?],|r|r.get(0)).map_err(sql)?;
            if !held{return Err("autonomy_resource_unclaimed".into());}
            if work_round && !g.has_budget(){return Err("autonomy_budget_exhausted".into());}
            let i=Intent{delivery_id:delivery.into(),goal_id:id.into(),generation,
                requirement_revision:g.requirement_revision,resource_token:token.into(),payload:payload.into(),payload_hash:hash,work_round,state:DeliveryState::Prepared};
            tx.execute("INSERT INTO intents VALUES(?1,?2,?3,?4)",params![delivery,id,i.state.key(),encode(&i)?]).map_err(sql)?;
            if work_round{g.rounds_reserved+=1;}put(tx,&g)?;event(tx,id,"prepared",&encode(&i)?)?;Ok(i)
        })
    }
    pub fn mark_sending(&mut self, delivery: &str) -> Result<Intent> {
        self.transaction(|tx|{
            let mut i=intent(tx,delivery)?.ok_or("autonomy_intent_missing")?;
            if i.state!=DeliveryState::Prepared{return Err("autonomy_delivery_not_prepared".into());}
            let g=get(tx,&i.goal_id)?;
            if g.mode!=Mode::Unattended || g.generation!=i.generation || g.requirement_revision!=i.requirement_revision ||
                !matches!(g.phase,Phase::Ready|Phase::Repair) {return Err("autonomy_stale_owner".into());}
            let held:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM claims WHERE owner=?1 AND generation=?2 AND token=?3)",params![g.id,i64::try_from(g.generation).map_err(|_|"autonomy_revision_limit")?,i.resource_token],|r|r.get(0)).map_err(sql)?;
            if !held{return Err("autonomy_resource_unclaimed".into());}
            i.state=DeliveryState::Sending;put_intent(tx,&i)?;event(tx,&i.goal_id,"sending",&encode(&i)?)?;Ok(i)
        })
    }
    /// Native evidence settles reservations; Unknown is never refunded or resent.
    pub fn settle(&mut self, delivery: &str, state: DeliveryState) -> Result<Intent> {
        self.transaction(|tx| {
            let mut i = intent(tx, delivery)?.ok_or("autonomy_intent_missing")?;
            if i.state == state {
                return Ok(i);
            }
            let permitted = match i.state {
                DeliveryState::Prepared => state == DeliveryState::Cancelled,
                DeliveryState::Sending | DeliveryState::Unknown => matches!(
                    state,
                    DeliveryState::Unknown | DeliveryState::Accepted | DeliveryState::NotSent
                ),
                DeliveryState::Accepted => state == DeliveryState::Finished,
                _ => false,
            };
            if !permitted {
                return Err("autonomy_invalid_delivery_transition".into());
            }
            if i.work_round
                && matches!(
                    state,
                    DeliveryState::Accepted | DeliveryState::NotSent | DeliveryState::Cancelled
                )
            {
                let mut g = get(tx, &i.goal_id)?;
                g.rounds_reserved = g
                    .rounds_reserved
                    .checked_sub(1)
                    .ok_or("autonomy_budget_inconsistent")?;
                if state == DeliveryState::Accepted {
                    g.rounds_used = g
                        .rounds_used
                        .checked_add(1)
                        .ok_or("autonomy_budget_overflow")?;
                }
                put(tx, &g)?;
            }
            i.state = state;
            put_intent(tx, &i)?;
            event(tx, &i.goal_id, "settled", &encode(&i)?)?;
            Ok(i)
        })
    }
    /// Host supplies elapsed monotonic execution time, never a wall-clock timestamp.
    pub fn record_active(&mut self, id: &str, generation: u64, elapsed_ms: u64) -> Result<Goal> {
        self.transaction(|tx| {
            let mut g = get(tx, id)?;
            if g.generation != generation
                || !matches!(
                    g.phase,
                    Phase::Running | Phase::Quiescing | Phase::Verifying
                )
            {
                return Err("autonomy_not_running".into());
            }
            g.active_ms = g
                .active_ms
                .checked_add(elapsed_ms)
                .ok_or("autonomy_budget_overflow")?;
            if g.active_ms >= g.max_active_ms {
                g.phase = Phase::BudgetExhausted;
            }
            put(tx, &g)?;
            event(tx, id, "active_time", &encode(&g)?)?;
            Ok(g)
        })
    }
    pub fn pending(&self) -> Result<Vec<Intent>> {
        let mut stmt=self.db.prepare("SELECT body FROM intents WHERE state IN ('prepared','sending','unknown','accepted') ORDER BY rowid").map_err(sql)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(sql)?;
        rows.map(|r| r.map_err(sql).and_then(decode)).collect()
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlAction {
    SetMode { mode: Mode },
    Pause,
    Resume,
    Stop,
    RaiseBudget { max_rounds: u32, max_active_ms: u64 },
    Amend { requirement: String },
    Accept { artifact_hash: String },
    ReturnForRepair { artifact_hash: String, reason: String },
    ConfirmPreparation { evidence: String },
    Recheck,
}
impl Repository {
    pub(crate) fn removal_blockers(&self, ids: &std::collections::BTreeSet<&str>, account: Option<GoalOwner<'_>>, local_recycle: bool)
        -> Result<Vec<(String, &'static str, String, String)>>
    {
        let mut query = self.db.prepare(
            "SELECT coalesce(json_extract(bindings.body, '$.sessionId'), goals.thread),
                    goals.body, claims.owner IS NOT NULL
             FROM goals LEFT JOIN bindings ON goals.id = bindings.goal
             LEFT JOIN claims ON goals.id = claims.owner
             WHERE goals.phase NOT IN ('\"completed\"','\"cancelled\"') OR claims.owner IS NOT NULL"
        ).map_err(sql)?;
        let mut rows = query.query([]).map_err(sql)?;
        let mut blocks = Vec::new();
        while let Some(row) = rows.next().map_err(sql)? {
            let session: String = row.get(0).map_err(sql)?;
            if ids.contains(session.as_str()) {
                let goal: Goal = decode(row.get::<_, String>(1).map_err(sql)?)?;
                let owner = goal.owner();
                if owner != GoalOwner::CURSOR && owner.user_id.is_none() {
                    // The worker cannot resume an ownerless goal. A parked
                    // goal with no outstanding work may keep its history
                    // while the session moves to the local recycle bin.
                    let claimed: bool = row.get(2).map_err(sql)?;
                    if local_recycle && !claimed && self.legacy_goal_allows_recycle(&goal)? {
                        continue;
                    }
                    blocks.push((session, "legacy", String::new(), "旧版自动执行".into()));
                    continue;
                }
                if owner != GoalOwner::CURSOR && account != Some(owner) {
                    blocks.push((session, "account", String::new(), "其他账号的执行或规则".into()));
                    continue;
                }
                let first = goal.requirement.lines().next().unwrap_or_default();
                let mut title: String = first.chars().take(40).collect();
                if title.len() < first.len() || goal.requirement.contains('\n') { title.push('…'); }
                blocks.push((session, "automation", goal.id, title));
            }
        }
        for schedule in self.schedules()? {
            if schedule.enabled && !schedule.archived && ids.contains(schedule.binding.session_id.as_str()) {
                if account == Some(schedule.owner()) {
                    blocks.push((schedule.binding.session_id, "schedule", schedule.id, schedule.title));
                } else {
                    blocks.push((schedule.binding.session_id, "account", String::new(), "其他账号的执行或规则".into()));
                }
            }
        }
        blocks.sort();
        blocks.dedup();
        Ok(blocks)
    }

    fn legacy_goal_allows_recycle(&self, goal: &Goal) -> Result<bool> {
        if !goal.needs_legacy_handoff() || goal.mode != Mode::Off
            || !matches!(goal.phase, Phase::Paused | Phase::NeedsInput) || goal.rounds_reserved != 0
        {
            return Ok(false);
        }
        let runtime = self.runtime(&goal.id)?;
        if runtime.stop_requested || runtime.thread_start_requested || !runtime.verification_directory.is_empty() {
            return Ok(false);
        }
        // native_active is a last observation. The recycle command still
        // runs the client's normal stop handling before committing.
        let pending: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM intents WHERE goal=?1 AND state IN ('prepared','sending','unknown','accepted'))",
            [&goal.id], |row| row.get(0),
        ).map_err(sql)?;
        Ok(!pending)
    }

    pub fn list(&self) -> Result<Vec<Goal>> {
        let mut stmt = self
            .db
            .prepare("SELECT body FROM goals ORDER BY rowid")
            .map_err(sql)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(sql)?;
        rows.map(|r| r.map_err(sql).and_then(decode)).collect()
    }
    /// Explicit user controls only. Runtime observations cannot invoke this API.
    pub fn control_once(
        &mut self,
        operation: &str,
        id: &str,
        expected: u64,
        action: ControlAction,
    ) -> Result<Goal> {
        self.control_once_with_images(operation, id, expected, action, &[])
    }
    pub fn control_once_with_images(
        &mut self,
        operation: &str,
        id: &str,
        expected: u64,
        action: ControlAction,
        images: &[GoalImage],
    ) -> Result<Goal> {
        valid(operation)?;
        if !images.is_empty()
            && !matches!(
                action,
                ControlAction::Amend { .. } | ControlAction::ReturnForRepair { .. }
            )
        {
            return Err("autonomy_images_not_supported_for_action".into());
        }
        validate_goal_images(images)?;
        let hash = if images.is_empty() {
            fingerprint(&encode(&("control", id, expected, &action))?)
        } else {
            fingerprint(&encode(&("control", id, expected, &action, images))?)
        };
        let image_source = match &action {
            ControlAction::Amend { .. } => "amend",
            ControlAction::ReturnForRepair { .. } => "repair",
            _ => "",
        };
        self.transaction(|tx|{
            let old:Option<(String,String)>=tx.query_row("SELECT fingerprint,result FROM operations WHERE id=?1",[operation],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(sql)?;
            if let Some((prior,body))=old {
                if prior!=hash {return Err("autonomy_operation_conflict".into());}
                return decode(body);
            }
            let mut g=get(tx,id)?;
            if g.control_revision!=expected {return Err("autonomy_revision_conflict".into());}
            let terminal_only=g.phase.terminal();
            if terminal_only && !matches!(&action,ControlAction::SetMode{mode:Mode::Off|Mode::AutoReply}) {return Err("autonomy_terminal".into());}
            let body:Option<String>=tx.query_row("SELECT body FROM runtime WHERE goal=?1",[id],|r|r.get(0)).optional().map_err(sql)?;
            let mut execution:ExecutionState=body.map(decode).transpose()?.unwrap_or_default();
            if execution.stop_requested && g.mode==Mode::Off && !execution.pause_after_quiesce {
                return Err("autonomy_stopping".into());
            }
            let unresolved:i64=tx.query_row("SELECT count(*) FROM intents WHERE goal=?1 AND state IN ('sending','unknown','accepted')",[id],|r|r.get(0)).map_err(sql)?;
            // Prepared intents have not crossed the external side-effect boundary.
            let prepared:Vec<Intent>={
                let mut stmt=tx.prepare("SELECT body FROM intents WHERE goal=?1 AND state='prepared'").map_err(sql)?;
                let rows=stmt.query_map([id],|r|r.get::<_,String>(0)).map_err(sql)?;
                rows.map(|r|r.map_err(sql).and_then(decode)).collect::<Result<Vec<_>>>()?
            };
            for mut i in prepared {
                i.state=DeliveryState::Cancelled;put_intent(tx,&i)?;
                if i.work_round{g.rounds_reserved=g.rounds_reserved.checked_sub(1).ok_or("autonomy_budget_inconsistent")?;}
            }
            let stopping=matches!(&action,ControlAction::Stop);
            let reply_handoff=matches!(&action,ControlAction::SetMode{mode:Mode::AutoReply});
            let resuming=matches!(&action,ControlAction::Resume|ControlAction::ConfirmPreparation{..}|ControlAction::ReturnForRepair{..}|ControlAction::SetMode{mode:Mode::Unattended});
            let rechecking=matches!(&action,ControlAction::Recheck);
            let raising=matches!(&action,ControlAction::RaiseBudget{..});
            match action {
                ControlAction::SetMode { mode: Mode::Unattended } | ControlAction::Resume=>{

                    if !g.has_budget(){return Err("autonomy_budget_exhausted".into());}
                    let preparing = !execution.manual_preparation.is_empty()
                        && execution.manual_preparation_revision != g.requirement_revision;
                    if g.phase == Phase::AwaitingAcceptance || (preparing && g.phase != Phase::Paused) {
                        return Err("autonomy_decision_required".into());
                    }
                    g.mode = Mode::Unattended;
                    g.phase = if unresolved > 0 { Phase::Reconciling } else if preparing { Phase::NeedsInput } else { Phase::Attaching };
                }
                ControlAction::SetMode{mode}=>{
                    g.mode=mode;
                    g.phase=if terminal_only {g.phase} else if unresolved>0 {Phase::Reconciling} else {Phase::Paused};
                }
                ControlAction::Pause=>{g.mode=Mode::Off;g.phase=if unresolved>0{Phase::Reconciling}else{Phase::Paused};}
                ControlAction::Stop=>{let claimed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM claims WHERE owner=?1)",[id],|r|r.get(0)).map_err(sql)?;g.mode=Mode::Off;g.phase=if unresolved>0 || claimed{Phase::Quiescing}else{Phase::Cancelled};}
                ControlAction::RaiseBudget{max_rounds,max_active_ms}=>{
                    if max_rounds<g.max_rounds || max_active_ms<g.max_active_ms || max_rounds==0 ||
                        max_active_ms==0 || max_rounds>10_000 || max_active_ms>31_536_000_000 ||
                        (max_rounds==g.max_rounds && max_active_ms==g.max_active_ms) {
                        return Err("autonomy_invalid_budget".into());
                    }
                    g.max_rounds=max_rounds;g.max_active_ms=max_active_ms;
                    if g.phase==Phase::BudgetExhausted {
                        g.mode=Mode::Off;
                        if g.has_budget() { g.phase=Phase::Paused; }
                    }
                }
                ControlAction::Recheck=>{
                    if unresolved>0 || !matches!(g.phase,Phase::NeedsInput|Phase::AwaitingAcceptance){return Err("autonomy_recheck_not_quiescent".into());}
                    let body:Option<String>=tx.query_row("SELECT body FROM runtime WHERE goal=?1",[id],|r|r.get(0)).optional().map_err(sql)?;
                    let execution:ExecutionState=body.map(decode).transpose()?.ok_or("autonomy_evidence_missing")?;
                    if execution.verification_directory.is_empty(){return Err("autonomy_verification_not_started".into());}
                    g.mode=Mode::Unattended;g.phase=Phase::Verifying;
                }
                ControlAction::Accept{artifact_hash}=>{
                    if g.phase!=Phase::AwaitingAcceptance || artifact_hash.is_empty() || execution.accepted_artifact_hash!=artifact_hash{return Err("autonomy_evidence_stale".into());}
                    g.phase=Phase::Completed;g.mode=Mode::Off;
                    if unresolved>0{return Err("autonomy_delivery_unsettled".into());}
                    tx.execute("DELETE FROM claims WHERE owner=?1",[id]).map_err(sql)?;
                }
                ControlAction::ReturnForRepair{artifact_hash,reason}=>{
                    if g.phase!=Phase::AwaitingAcceptance || artifact_hash.is_empty() || execution.accepted_artifact_hash!=artifact_hash || unresolved>0 {
                        return Err("autonomy_evidence_stale".into());
                    }
                    if reason.trim().is_empty() || reason.len()>8000 {return Err("autonomy_repair_reason_required".into());}
                    execution.repair_reason=reason.trim().into();
                    execution.verification_logs=vec![format!("人工退回交付版本 {artifact_hash}：{}", execution.repair_reason)];
                    execution.verification_result=serde_json::json!({"status":"failed","source":"manual_acceptance","artifactHash":artifact_hash});
                    execution.verification_directory.clear();
                    execution.accepted_artifact_hash.clear();
                    execution.result_revision=0;
                    execution.result_turn_id.clear();
                    execution.result_message_id.clear();
                    execution.result_summary.clear();
                    execution.result_links.clear();
                    execution.result_paths.clear();
                    g.mode=Mode::Unattended;
                    g.phase=if g.has_budget(){Phase::Repair}else{g.mode=Mode::Off;Phase::BudgetExhausted};
                    tx.execute("DELETE FROM claims WHERE owner=?1",[id]).map_err(sql)?;
                }
                ControlAction::ConfirmPreparation{evidence}=>{
                    if g.phase!=Phase::NeedsInput || execution.manual_preparation.is_empty() || execution.manual_preparation_revision==g.requirement_revision || unresolved>0 {
                        return Err("autonomy_preparation_not_pending".into());
                    }
                    if evidence.trim().is_empty() || evidence.len()>8000 {return Err("autonomy_preparation_evidence_required".into());}
                    if !g.has_budget(){return Err("autonomy_budget_exhausted".into());}
                    execution.manual_preparation_revision=g.requirement_revision;
                    event(tx,id,"manual_preparation",&encode(&(g.requirement_revision,evidence.trim()))?)?;
                    g.mode=Mode::Unattended;
                    g.phase=Phase::Attaching;
                }
                ControlAction::Amend{requirement}=>{
                    let requirement=requirement.trim();
                    validate_requirement(requirement)?;
                    g.requirement=requirement.into();
                    g.requirement_revision=g.requirement_revision.checked_add(1).ok_or("autonomy_revision_limit")?;
                    execution.accepted_artifact_hash.clear();
                    execution.result_revision=0;
                    execution.result_turn_id.clear();
                    execution.result_message_id.clear();
                    execution.result_summary.clear();
                    execution.result_links.clear();
                    execution.result_paths.clear();
                    execution.repair_reason.clear();
                    execution.manual_preparation.clear();
                    execution.verification_logs.clear();
                    if g.phase==Phase::AwaitingAcceptance {execution.verification_directory.clear();}
                    execution.verification_result=serde_json::Value::Null;
                    g.phase=if unresolved>0{Phase::Reconciling}
                        else if matches!(g.phase,Phase::WaitingQuota|Phase::BudgetExhausted){g.phase}
                        else if g.mode==Mode::Unattended{Phase::Attaching}else{Phase::Paused};
                    if g.phase==Phase::Attaching{execution.next_wake_at_ms=0;}
                }
            }
            g.control_revision=g.control_revision.checked_add(1).ok_or("autonomy_revision_limit")?;
            g.generation=g.generation.checked_add(1).ok_or("autonomy_revision_limit")?;
            if g.phase==Phase::Verifying{
                tx.execute("UPDATE claims SET generation=?2 WHERE owner=?1",params![id,i64::try_from(g.generation).map_err(|_|"autonomy_revision_limit")?]).map_err(sql)?;
            }
            if reply_handoff {
                let claimed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM claims WHERE owner=?1)",[id],|r|r.get(0)).map_err(sql)?;
                if claimed && !g.phase.terminal() {
                    execution.stop_requested=true;execution.pause_after_quiesce=true;
                    execution.attention_after_quiesce=false;execution.attention_reason.clear();execution.next_wake_at_ms=0;
                    execution.message="正在切换自动回复：停止原执行并核对写入".into();
                    if g.phase!=Phase::BudgetExhausted {g.phase=Phase::Quiescing;}
                }
            }
            if stopping{
                execution.stop_requested = !g.phase.terminal();execution.pause_after_quiesce=false;execution.manual_takeover=false;
                execution.attention_after_quiesce=false;execution.attention_reason.clear();execution.next_wake_at_ms=0;
                execution.message="正在停止并核对原回合与写入进程".into();
            }
            if resuming || rechecking{
                execution.manual_takeover=false;execution.pause_after_quiesce=false;execution.stop_requested=false;
                execution.attention_after_quiesce=false;execution.attention_reason.clear();execution.next_wake_at_ms=0;
                execution.host_failure.clear();
                execution.message="正在重新核对原线程，预算沿用".into();
                if g.phase == Phase::NeedsInput { execution.message = "当前会话需要人工核对执行条件".into(); }
                if !execution.repair_reason.is_empty(){execution.message="检查发现问题，正在修复".into();}
            }
            if raising && execution.stop_requested {execution.pause_after_quiesce=true;}
            if !images.is_empty() {
                let key = format!("goal-images/{id}");
                let existing: Vec<GoalImage> = tx
                    .query_row("SELECT body FROM globals WHERE key=?1", [&key], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()
                    .map_err(sql)?
                    .map(decode)
                    .transpose()?
                    .unwrap_or_default();
                let mut attached = Vec::with_capacity(images.len());
                for image in images {
                    let mut stamped = image.clone();
                    stamped.requirement_revision = g.requirement_revision;
                    stamped.source = image_source.into();
                    attached.push(stamped);
                }
                let mut merged = existing;
                merged.extend(attached.iter().cloned());
                validate_goal_images(&merged)?;
                tx.execute(
                    "INSERT INTO globals(key,body) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET body=excluded.body",
                    params![key, encode(&merged)?],
                )
                .map_err(sql)?;
                event(tx, id, "images_attached", &encode(&attached)?)?;
            }
            tx.execute("INSERT INTO runtime VALUES(?1,?2) ON CONFLICT(goal) DO UPDATE SET body=excluded.body",params![id,encode(&execution)?]).map_err(sql)?;
            put(tx,&g)?;
            tx.execute("INSERT INTO operations VALUES(?1,?2,?3)",params![operation,hash,encode(&g)?]).map_err(sql)?;
            event(tx,id,"control",&encode(&g)?)?;Ok(g)
        })
    }
}

impl Repository {
    pub fn binding(&self, id: &str) -> Result<Option<Binding>> {
        self.db
            .query_row("SELECT body FROM bindings WHERE goal=?1", [id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(sql)?
            .map(decode)
            .transpose()
    }
    pub fn bind(&mut self, id: &str, generation: u64, binding: &Binding) -> Result<()> {
        binding.validate()?;
        self.transaction(|tx|{
            let g=get(tx,id)?;
            if g.generation!=generation || !matches!(g.phase,Phase::Paused|Phase::Attaching) {return Err("autonomy_binding_not_idle".into());}
            let inflight:i64=tx.query_row("SELECT count(*) FROM intents WHERE goal=?1 AND state IN ('prepared','sending','unknown','accepted')",[id],|r|r.get(0)).map_err(sql)?;
            if inflight!=0 {return Err("autonomy_binding_unsettled".into());}
            tx.execute("INSERT INTO bindings(goal,body) VALUES(?1,?2) ON CONFLICT(goal) DO UPDATE SET body=excluded.body",params![id,encode(binding)?]).map_err(sql)?;
            event(tx,id,"binding",&encode(binding)?)?;Ok(())
        })
    }
    pub fn runtime(&self, id: &str) -> Result<ExecutionState> {
        self.db
            .query_row("SELECT body FROM runtime WHERE goal=?1", [id], |r| r.get(0))
            .optional()
            .map_err(sql)?
            .map(decode)
            .transpose()
            .map(|v| v.unwrap_or_default())
    }
    pub fn save_runtime(
        &mut self,
        id: &str,
        generation: u64,
        state: &ExecutionState,
    ) -> Result<()> {
        self.transaction(|tx|{
            let g=get(tx,id)?;
            if g.generation!=generation {return Err("autonomy_stale_owner".into());}
            tx.execute("INSERT INTO runtime(goal,body) VALUES(?1,?2) ON CONFLICT(goal) DO UPDATE SET body=excluded.body",params![id,encode(state)?]).map_err(sql)?;
            Ok(())
        })
    }
    /// The runtime already proved native writers drained. Commit the phase
    /// and the cleared stop intent together so restart cannot strand a goal.
    pub(crate) fn finish_drained_stop(
        &mut self,
        id: &str,
        generation: u64,
        observed: &ExecutionState,
    ) -> Result<Goal> {
        self.transaction(|tx| {
            let mut goal = get(tx, id)?;
            if goal.generation != generation || goal.phase.terminal() || !observed.stop_requested {
                return Err("autonomy_stale_owner".into());
            }
            let pending: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM claims WHERE owner=?1)
                    OR EXISTS(SELECT 1 FROM intents WHERE goal=?1
                        AND state IN ('prepared','sending','unknown','accepted'))",
                [id], |row| row.get(0),
            ).map_err(sql)?;
            if pending {
                return Err("autonomy_delivery_unsettled".into());
            }

            let mut state = observed.clone();
            let next = if goal.phase == Phase::BudgetExhausted {
                Phase::BudgetExhausted
            } else if state.attention_after_quiesce {
                state.message = state.attention_reason.clone();
                Phase::NeedsInput
            } else if state.pause_after_quiesce {
                state.message = "已暂停，原回合写入已结束".into();
                Phase::Paused
            } else {
                state.message = "自动执行已停止".into();
                Phase::Cancelled
            };
            if goal.phase != next && !goal.phase.permits(next) {
                return Err("autonomy_invalid_transition".into());
            }
            state.stop_requested = false;
            state.pause_after_quiesce = false;
            state.attention_after_quiesce = false;
            state.owner_token.clear();
            state.last_accounted_at_ms = 0;
            tx.execute(
                "INSERT INTO runtime(goal,body) VALUES(?1,?2) ON CONFLICT(goal) DO UPDATE SET body=excluded.body",
                params![id, encode(&state)?],
            ).map_err(sql)?;
            if goal.phase != next {
                goal.phase = next;
                put(tx, &goal)?;
                event(tx, id, "phase", &encode(&goal)?)?;
            }
            Ok(goal)
        })
    }
    pub fn report(&mut self, report: &ExecutionReport, native: &NativeIdentity) -> Result<bool> {
        self.store_checkpoint(report, native, None, None)
            .map(|v| v.0)
    }
    /// Commit inbox deduplication, stable no-progress counter, the completed work
    /// segment and next readiness in one transaction. Renewals cannot add work.
    pub fn checkpoint(
        &mut self,
        report: &ExecutionReport,
        native: &NativeIdentity,
        signature: &str,
        observed: &ExecutionState,
    ) -> Result<(bool, ExecutionState, Goal)> {
        if signature.len() != 64 || !signature.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("autonomy_invalid_progress_signature".into());
        }
        self.store_checkpoint(report, native, Some(signature), Some(observed))
    }
    fn store_checkpoint(
        &mut self,
        report: &ExecutionReport,
        native: &NativeIdentity,
        signature: Option<&str>,
        observed: Option<&ExecutionState>,
    ) -> Result<(bool, ExecutionState, Goal)> {
        self.transaction(|tx|{
            let mut g=get(tx,&report.goal_id)?;report.validate(&g,native)?;
            let hash=fingerprint(&encode(&(report,&native.account_id,&native.thread_id,&native.turn_id))?);
            let old:Option<String>=tx.query_row("SELECT fingerprint FROM reports WHERE id=?1",[&report.report_id],|r|r.get(0)).optional().map_err(sql)?;
            let fresh=if let Some(old)=old{if old!=hash{return Err("autonomy_report_conflict".into());}false}else{
                tx.execute("INSERT INTO reports(id,goal,fingerprint,body) VALUES(?1,?2,?3,?4)",params![report.report_id,report.goal_id,hash,encode(report)?]).map_err(sql)?;
                event(tx,&report.goal_id,"checkpoint",&encode(report)?)?;true
            };
            let stored:ExecutionState=tx.query_row("SELECT body FROM runtime WHERE goal=?1",[&g.id],|r|r.get::<_,String>(0)).optional().map_err(sql)?.map(decode).transpose()?.unwrap_or_default();
            let mut next=observed.cloned().unwrap_or_else(||stored.clone());
            next.notified_signature=stored.notified_signature.clone();
            next.step_id=stored.step_id.clone();next.last_report_id=stored.last_report_id.clone();next.last_progress_signature=stored.last_progress_signature.clone();next.same_step_streak=stored.same_step_streak;
            if let Some(signature)=signature{
                if fresh{
                    next.same_step_streak=if stored.step_id==report.step_id && stored.last_progress_signature==signature{stored.same_step_streak.saturating_add(1)}else{0};
                    next.step_id=report.step_id.clone();next.last_report_id=report.report_id.clone();next.last_progress_signature=signature.into();
                }
                let accepted:Vec<Intent>={let mut stmt=tx.prepare("SELECT body FROM intents WHERE goal=?1 AND state='accepted'").map_err(sql)?;let rows=stmt.query_map([&g.id],|r|r.get::<_,String>(0)).map_err(sql)?;rows.map(|r|r.map_err(sql).and_then(decode)).collect::<Result<_>>()?};
                for mut intent in accepted{intent.state=DeliveryState::Finished;put_intent(tx,&intent)?;event(tx,&g.id,"segment_finished",&encode(&intent)?)?;}
                let phase=if report.status==ReportStatus::NeedsInput || next.same_step_streak>=3{Phase::NeedsInput}else{Phase::Ready};
                if g.phase!=phase && !g.phase.permits(phase){return Err("autonomy_checkpoint_not_running".into());}
                g.phase=phase;put(tx,&g)?;
                tx.execute("INSERT INTO runtime(goal,body) VALUES(?1,?2) ON CONFLICT(goal) DO UPDATE SET body=excluded.body",params![g.id,encode(&next)?]).map_err(sql)?;
            }
            Ok((fresh,next,g))
        })
    }
    pub fn latest_report(&self, id: &str) -> Result<Option<ExecutionReport>> {
        self.db
            .query_row(
                "SELECT body FROM reports WHERE goal=?1 ORDER BY rowid DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?
            .map(decode)
            .transpose()
    }
}

impl Repository {
    pub(crate) fn guard_handoff(&self, id: &str, session: &str) -> Result<()> {
        let goal = self.get(id)?;
        if !goal.phase.terminal() && goal.mode == Mode::Unattended {
            return Err("该会话正处于「按目标执行」托管中，请先停止或完成后再转移".into());
        }
        // A pause or manual takeover disables dispatch; neither proves that
        // the original writer has drained and released its ownership claim.
        let claimed: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM claims c JOIN goals g ON g.id=c.owner
             LEFT JOIN bindings b ON b.goal=g.id
             WHERE g.id=?1 OR g.thread=?2 OR json_extract(b.body,'$.sessionId')=?2)",
            params![id, session],
            |row| row.get(0),
        ).map_err(sql)?;
        if claimed {
            return Err("托管原回合仍在收束，确认停止后再转移".into());
        }
        Ok(())
    }

    pub fn claim_token(&self, owner: &str) -> Result<Option<(String, u64)>> {
        self.db
            .query_row(
                "SELECT token,generation FROM claims WHERE owner=?1",
                [owner],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(sql)?
            .map(|(token, generation)| {
                u64::try_from(generation)
                    .map(|g| (token, g))
                    .map_err(|_| "autonomy_invalid_record".into())
            })
            .transpose()
    }
    /// Release only scheduling slots. Filesystem and executor barriers remain held.
    pub fn release_model_slots(&mut self, owner: &str, token: &str) -> Result<()> {
        self.transaction(|tx| {
            let body: String = tx
                .query_row(
                    "SELECT body FROM claims WHERE owner=?1 AND token=?2",
                    params![owner, token],
                    |r| r.get(0),
                )
                .map_err(sql)?;
            let mut resources: Vec<Resource> = decode(body)?;
            resources
                .retain(|r| !matches!(r,Resource::Named(key) if key.starts_with("autonomy-slot:")));
            tx.execute(
                "UPDATE claims SET body=?3 WHERE owner=?1 AND token=?2",
                params![owner, token, encode(&resources)?],
            )
            .map_err(sql)?;
            Ok(())
        })
    }
    pub fn intents_for(&self, goal: &str) -> Result<Vec<Intent>> {
        let mut stmt = self
            .db
            .prepare("SELECT body FROM intents WHERE goal=?1 ORDER BY rowid")
            .map_err(sql)?;
        let rows = stmt
            .query_map([goal], |r| r.get::<_, String>(0))
            .map_err(sql)?;
        rows.map(|r| r.map_err(sql).and_then(decode)).collect()
    }
}

impl Repository {
    #[cfg(test)]
    pub fn current_session_goal(&self, account: &str, session: &str) -> Result<Option<Goal>> {
        self.db.query_row(
            "SELECT g.body FROM goals g JOIN bindings b ON b.goal=g.id \
             WHERE g.account=?1 AND json_extract(b.body,'$.sessionId')=?2 ORDER BY g.rowid DESC LIMIT 1",
            params![account, session], |row| row.get(0),
        ).optional().map_err(sql)?.map(decode).transpose()
    }

    pub fn enrollment_receipt(&self, operation: &str, owner: GoalOwner<'_>, session: &str) -> Result<Option<Goal>> {
        valid(operation)?;
        let receipt: Option<(String, String)> = self.db.query_row(
            "SELECT fingerprint,result FROM operations WHERE id=?1", [operation], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(sql)?;
        let Some((hash, body)) = receipt else { return Ok(None) };
        let Ok(original) = decode::<Goal>(body) else { return Ok(None) };
        if original.owner() != owner || !self.binding(&original.id)?.is_some_and(|b| b.session_id == session) {
            return Ok(None);
        }
        if !hash.starts_with("registration/") {
            // Later permission binding and acceptance planning can change the live binding.
            // The first enrolled event contains the exact binding the old receipt hashed.
            let enrolled: Option<String> = self.db.query_row(
                "SELECT body FROM events WHERE goal=?1 AND kind='enrolled' ORDER BY seq LIMIT 1",
                [&original.id], |row| row.get(0),
            ).optional().map_err(sql)?;
            let Some(enrolled) = enrolled else { return Ok(None) };
            let binding: Binding = decode(enrolled)?;
            if binding.session_id != session || hash != fingerprint(&encode(&("enroll", &original, &binding))?) {
                return Ok(None);
            }
        }
        let current = self.get(&original.id)?;
        Ok((current.owner() == owner).then_some(current))
    }

    pub fn verify_session_owner(&self, session: &str, owner: GoalOwner<'_>) -> Result<()> {
        verify_session_owner(&self.db, session, owner)
    }

    pub fn bind_native_thread(&mut self, id: &str, session: &str, thread: &str) -> Result<Goal> {
        valid(thread)?;
        if thread.starts_with("local:") { return Err("autonomy_invalid_native_thread".into()); }
        self.transaction(|tx| {
            let mut goal = get(tx, id)?;
            if goal.thread_id == thread { return Ok(goal); }
            if !goal.awaits_native_thread(session) || goal.phase.terminal() {
                return Err("autonomy_thread_binding_changed".into());
            }
            let binding: Binding = decode(tx.query_row(
                "SELECT body FROM bindings WHERE goal=?1", [id], |row| row.get(0),
            ).map_err(sql)?)?;
            if binding.session_id != session { return Err("autonomy_thread_binding_changed".into()); }
            goal.thread_id = thread.to_owned();
            put(tx, &goal)?;
            event(tx, id, "native_thread_bound", &encode(&goal)?)?;
            Ok(goal)
        })
    }

    /// Match retries and current goals before any checks or input artifacts are read.
    /// Register checks the same conditions again in the write transaction.
    pub fn check_registration(
        &self, operation: &str, owner: GoalOwner<'_>, session: &str, requirement: &str,
        previous: Option<&str>, hash: &str,
    ) -> Result<Option<Goal>> {
        registration_candidate(&self.db, operation, owner, session, requirement, previous, hash)
    }

    pub fn goal_images(&self, goal_id: &str) -> Result<Vec<GoalImage>> {
        self.global(&format!("goal-images/{goal_id}"))?
            .map(|value| serde_json::from_value(value).map_err(|_| "autonomy_invalid_record".into()))
            .transpose()
            .map(|v| v.unwrap_or_default())
    }

    pub fn register(
        &mut self, operation: &str, goal: &Goal, binding: &Binding,
        previous: Option<&str>, hash: &str,
    ) -> Result<Goal> {
        self.register_with_images(operation, goal, binding, previous, hash, &[])
    }

    pub fn register_with_images(
        &mut self, operation: &str, goal: &Goal, binding: &Binding,
        previous: Option<&str>, hash: &str, images: &[GoalImage],
    ) -> Result<Goal> {
        binding.validate()?;
        validate_goal_images(images)?;
        self.transaction(|tx| {
            let found = registration_candidate(tx, operation, goal.owner(), &binding.session_id,
                &goal.requirement, previous, hash)?;
            let goal = if let Some(found) = found {
                found
            } else {
                goal.validate_initial()?;
                let mut active = goal.clone();
                active.mode = Mode::Unattended;
                active.phase = Phase::Attaching;
                active.control_revision = 1;
                active.generation = 1;
                insert_enrolled(tx, &active, binding)?;
                if !images.is_empty() {
                    let key = format!("goal-images/{}", active.id);
                    tx.execute(
                        "INSERT INTO globals(key,body) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET body=excluded.body",
                        params![key, encode(images)?],
                    )
                    .map_err(sql)?;
                    event(tx, &active.id, "images_attached", &encode(images)?)?;
                }
                active
            };
            tx.execute("INSERT INTO operations VALUES(?1,?2,?3) ON CONFLICT(id) DO NOTHING",
                params![operation, hash, encode(&goal)?]).map_err(sql)?;
            Ok(goal)
        })
    }

    pub fn enroll(&mut self, operation: &str, goal: &Goal, binding: &Binding) -> Result<Goal> {
        valid(operation)?;
        binding.validate()?;
        goal.validate_initial()?;
        let hash = fingerprint(&encode(&("enroll", goal, binding))?);
        self.transaction(|tx| {
            let old: Option<(String, String)> = tx
                .query_row(
                    "SELECT fingerprint,result FROM operations WHERE id=?1",
                    [operation],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sql)?;
            if let Some((prior, body)) = old {
                if prior != hash {
                    return Err("autonomy_operation_conflict".into());
                }
                return decode(body);
            }
            insert_enrolled(tx, goal, binding)?;
            tx.execute(
                "INSERT INTO operations VALUES(?1,?2,?3)",
                params![operation, hash, encode(goal)?],
            )
            .map_err(sql)?;
            Ok(goal.clone())
        })
    }
}

fn registration_candidate(
    db: &Connection, operation: &str, owner: GoalOwner<'_>, session: &str, requirement: &str,
    previous: Option<&str>, hash: &str,
) -> Result<Option<Goal>> {
    valid(operation)?;
    let receipt: Option<(String, String)> = db.query_row(
        "SELECT fingerprint,result FROM operations WHERE id=?1", [operation],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(sql)?;
    if let Some((old_hash, body)) = receipt {
        if old_hash != hash { return Err("autonomy_operation_conflict".into()); }
        let goal = get(db, &decode::<Goal>(body)?.id)?;
        if goal.owner() != owner { return Err("autonomy_goal_account_changed".into()); }
        return Ok(Some(goal));
    }
    verify_session_owner(db, session, owner)?;
    let current: Option<Goal> = db.query_row(
        "SELECT g.body FROM goals g JOIN bindings b ON b.goal=g.id \
         WHERE json_extract(b.body,'$.sessionId')=?1 ORDER BY g.rowid DESC LIMIT 1",
        [session], |row| row.get(0),
    ).optional().map_err(sql)?.map(decode).transpose()?;
    if let Some(current) = current {
        if current.owner() != owner { return Err("autonomy_goal_account_changed".into()); }
        if !current.phase.terminal() {
            if current.requirement == requirement {
                let original_hash: Option<String> = db.query_row(
                    "SELECT fingerprint FROM operations WHERE fingerprint LIKE 'registration/%' \
                     AND json_extract(result,'$.id')=?1 ORDER BY rowid LIMIT 1",
                    [&current.id], |row| row.get(0),
                ).optional().map_err(sql)?;
                if original_hash.as_deref() == Some(hash) {
                    return Ok(Some(current));
                }
            }
            return Err("autonomy_session_has_goal".into());
        }
        if previous != Some(current.id.as_str()) { return Err("autonomy_previous_goal_changed".into()); }
    } else if previous.is_some() {
        return Err("autonomy_previous_goal_changed".into());
    }
    Ok(None)
}

fn verify_session_owner(db: &Connection, session: &str, owner: GoalOwner<'_>) -> Result<()> {
    let conflict: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM goals g JOIN bindings b ON b.goal=g.id
            WHERE json_extract(b.body,'$.sessionId')=?1
            AND (g.account<>?2 OR json_extract(g.body,'$.user_id') IS NOT ?3))
        OR EXISTS(SELECT 1 FROM globals WHERE key LIKE 'schedule/%'
            AND json_extract(body,'$.binding.sessionId')=?1
            AND (json_extract(body,'$.accountId') IS NOT ?2 OR json_extract(body,'$.userId') IS NOT ?3))",
        params![session, owner.account_id, owner.user_id], |row| row.get(0),
    ).map_err(sql)?;
    if conflict { return Err("autonomy_goal_account_changed".into()); }
    Ok(())
}

fn insert_enrolled(tx: &Transaction<'_>, goal: &Goal, binding: &Binding) -> Result<()> {
    tx.execute("INSERT INTO goals(id,account,thread,phase,body) VALUES(?1,?2,?3,?4,?5)",
        params![goal.id, goal.account_id, goal.thread_id, encode(&goal.phase)?, encode(goal)?]).map_err(sql)?;
    tx.execute("INSERT INTO bindings VALUES(?1,?2)", params![goal.id, encode(binding)?]).map_err(sql)?;
    event(tx, &goal.id, "enrolled", &encode(binding)?)?;
    if binding.checks.is_empty() {
        tx.execute("INSERT INTO globals(key,body) VALUES(?1,'true')", [format!("acceptance-enabled/{}",goal.id)]).map_err(sql)?;
    }
    Ok(())
}

impl Repository {
    pub fn global(&self, key: &str) -> Result<Option<serde_json::Value>> {
        valid(key)?;
        self.db
            .query_row("SELECT body FROM globals WHERE key=?1", [key], |r| r.get(0))
            .optional()
            .map_err(sql)?
            .map(decode)
            .transpose()
    }
    pub fn set_global(&mut self, key: &str, value: &serde_json::Value) -> Result<()> {
        valid(key)?;
        let body = encode(value)?;
        if body.len() > 1_048_576 {
            return Err("autonomy_setting_too_large".into());
        }
        self.transaction(|tx|{
            tx.execute("INSERT INTO globals VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET body=excluded.body",params![key,body]).map_err(sql)?;Ok(())
        })
    }
}

impl Repository {
    /// Explicit human adjudication, never invoked from model reports or timers.
    pub fn adjudicate_once(
        &mut self,
        operation: &str,
        id: &str,
        expected: u64,
        delivery: &str,
        accepted: bool,
        evidence: &str,
    ) -> Result<Goal> {
        valid(operation)?;
        valid(delivery)?;
        if evidence.trim().is_empty() || evidence.len() > 8000 {
            return Err("autonomy_delivery_evidence_required".into());
        }
        let hash = fingerprint(&encode(&(
            "adjudicate",
            id,
            expected,
            delivery,
            accepted,
            evidence,
        ))?);
        self.transaction(|tx| {
            let prior: Option<(String, String)> = tx
                .query_row(
                    "SELECT fingerprint,result FROM operations WHERE id=?1",
                    [operation],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(sql)?;
            if let Some((old, result)) = prior {
                if old != hash {
                    return Err("autonomy_operation_conflict".into());
                }
                return decode(result);
            }
            let mut g = get(tx, id)?;
            if g.control_revision != expected {
                return Err("autonomy_revision_conflict".into());
            }
            if g.phase.terminal() {
                return Err("autonomy_terminal".into());
            }
            let mut i = intent(tx, delivery)?.ok_or("autonomy_intent_missing")?;
            if i.goal_id != id
                || !matches!(i.state, DeliveryState::Sending | DeliveryState::Unknown)
            {
                return Err("autonomy_delivery_not_unresolved".into());
            }
            i.state = if accepted {
                DeliveryState::Accepted
            } else {
                DeliveryState::NotSent
            };
            if i.work_round {
                g.rounds_reserved = g
                    .rounds_reserved
                    .checked_sub(1)
                    .ok_or("autonomy_budget_inconsistent")?;
                if accepted {
                    g.rounds_used = g
                        .rounds_used
                        .checked_add(1)
                        .ok_or("autonomy_budget_overflow")?;
                }
            }
            put_intent(tx, &i)?;
            let body:Option<String>=tx.query_row("SELECT body FROM runtime WHERE goal=?1",[id],|r|r.get(0)).optional().map_err(sql)?;
            let mut execution:ExecutionState=body.map(decode).transpose()?.unwrap_or_default();
            let ending=execution.stop_requested && g.mode==Mode::Off && !execution.pause_after_quiesce;
            execution.stop_requested=true;execution.pause_after_quiesce=!ending;execution.manual_takeover=false;
            execution.attention_after_quiesce=false;execution.attention_reason.clear();execution.next_wake_at_ms=0;
            execution.message=if ending{"人工投递核对已记录，正在收束原回合并停止"}else{"人工投递核对已记录，正在收束原回合并暂停"}.into();
            tx.execute("INSERT INTO runtime VALUES(?1,?2) ON CONFLICT(goal) DO UPDATE SET body=excluded.body",params![id,encode(&execution)?]).map_err(sql)?;
            g.mode = Mode::Off;
            g.phase = Phase::Quiescing;
            g.generation = g
                .generation
                .checked_add(1)
                .ok_or("autonomy_revision_limit")?;
            g.control_revision = g
                .control_revision
                .checked_add(1)
                .ok_or("autonomy_revision_limit")?;
            put(tx, &g)?;
            tx.execute(
                "INSERT INTO operations VALUES(?1,?2,?3)",
                params![operation, hash, encode(&g)?],
            )
            .map_err(sql)?;
            event(
                tx,
                id,
                "human_delivery_evidence",
                &encode(&(delivery, accepted, evidence))?,
            )?;
            Ok(g)
        })
    }
}

impl Repository {
    pub fn has_operation(&self, id: &str) -> Result<bool> {
        self.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM operations WHERE id=?1)",
                [id],
                |r| r.get(0),
            )
            .map_err(sql)
    }
}

impl Repository {
    /// A controller that never crossed a send boundary has no writers to drain.
    /// Check the ledger and drop its claim together; an old tick cannot release
    /// the current generation's claim or mistake a missing ACK for no send.
    pub fn release_undispatched(&mut self, id: &str, token: &str, generation: u64) -> Result<bool> {
        self.transaction(|tx| {
            if get(tx, id)?.generation != generation {
                return Err("autonomy_stale_owner".into());
            }
            let crossed: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM intents WHERE goal=?1 AND state IN ('prepared','sending','unknown','accepted','finished'))",
                [id],
                |r| r.get(0),
            ).map_err(sql)?;
            if crossed {
                return Ok(false);
            }
            Ok(tx.execute("DELETE FROM claims WHERE owner=?1 AND token=?2", params![id, token]).map_err(sql)? == 1)
        })
    }

    pub fn release_current(
        &mut self,
        id: &str,
        token: &str,
        generation: u64,
        writers_settled: bool,
    ) -> Result<()> {
        if !writers_settled {
            return Err("autonomy_writers_unsettled".into());
        }
        self.transaction(|tx| {
            if get(tx, id)?.generation != generation {
                return Err("autonomy_stale_owner".into());
            }
            if tx
                .execute(
                    "DELETE FROM claims WHERE owner=?1 AND token=?2",
                    params![id, token],
                )
                .map_err(sql)?
                != 1
            {
                return Err("autonomy_stale_owner".into());
            }
            Ok(())
        })
    }
    /// Called after the host has proven that the native writer and verifier
    /// processes for this parked check have drained. Keep the result for recheck.
    pub(crate) fn release_stale_verification(
        &mut self,
        id: &str,
        generation: u64,
        token: &str,
        directory: &str,
    ) -> Result<bool> {
        self.transaction(|tx| {
            let goal = get(tx, id)?;
            if goal.generation != generation
                || goal.mode != Mode::Unattended
                || goal.phase != Phase::NeedsInput
            {
                return Ok(false);
            }
            let record: String = tx
                .query_row("SELECT body FROM runtime WHERE goal=?1", [id], |r| r.get(0))
                .map_err(sql)?;
            let mut state: ExecutionState = decode(record)?;
            if !state.has_stale_verification_claim()
                || state.owner_token != token
                || state.verification_directory != directory
                || state.generation_seen != generation
            {
                return Ok(false);
            }
            // Older versions keep the last verification result across later turns.
            // Trace the current pause to its verifier, including rechecks entered by control.
            let generation = i64::try_from(generation).map_err(|_| "autonomy_revision_limit")?;
            let mut history = tx.prepare(
                "SELECT kind, json_extract(body,'$.phase'), json_extract(body,'$.generation')
                 FROM events WHERE goal=?1 AND kind IN ('phase','control','mode','attention_cleanup')
                 ORDER BY seq DESC LIMIT 2",
            ).map_err(sql)?;
            let states = history
                .query_map([id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?))
                })
                .map_err(sql)?
                .collect::<std::result::Result<Vec<_>, _>>().map_err(sql)?;
            if !matches!(states.as_slice(), [(kind, current, current_gen), (_, previous, previous_gen)]
                if kind == "phase" && current == "needs_input" && previous == "verifying"
                    && *current_gen == generation && *previous_gen == generation)
            {
                return Ok(false);
            }
            let released = tx.execute(
                "DELETE FROM claims WHERE owner=?1 AND token=?2 AND generation=?3
                 AND NOT EXISTS(SELECT 1 FROM intents WHERE goal=?1 AND state IN ('prepared','sending','unknown','accepted'))",
                params![id, token, generation],
            ).map_err(sql)?;
            if released == 0 {
                return Ok(false);
            }
            state.owner_token.clear();
            tx.execute("UPDATE runtime SET body=?2 WHERE goal=?1", params![id, encode(&state)?])
                .map_err(sql)?;
            event(tx, id, "verification_writers_drained", &encode(&state.verification_result)?)?;
            Ok(true)
        })
    }

    /// Terminal evidence and resource release commit together; no timer may
    /// resurrect this goal or race a terminal mode switch between the two.
    pub fn complete(&mut self, id: &str, generation: u64, token: &str, hash: &str) -> Result<Goal> {
        if hash.len() != 64 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("autonomy_invalid_artifact_hash".into());
        }
        self.transaction(|tx|{
            let mut g=get(tx,id)?;
            if g.generation!=generation{return Err("autonomy_stale_owner".into());}
            if g.phase==Phase::Completed{return Ok(g);}
            if g.phase!=Phase::Verifying || g.mode!=Mode::Unattended{return Err("autonomy_not_verifying".into());}
            let unresolved:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM intents WHERE goal=?1 AND state IN ('prepared','sending','unknown','accepted'))",[id],|r|r.get(0)).map_err(sql)?;
            if unresolved{return Err("autonomy_delivery_unsettled".into());}
            if tx.execute("DELETE FROM claims WHERE owner=?1 AND token=?2 AND generation=?3",params![id,token,i64::try_from(generation).map_err(|_|"autonomy_revision_limit")?]).map_err(sql)?!=1{return Err("autonomy_stale_owner".into());}
            g.phase=Phase::Completed;g.mode=Mode::Off;put(tx,&g)?;event(tx,id,"verified_complete",&encode(&(hash,&g))?)?;Ok(g)
        })
    }
}

impl Repository {
    /// Persistent FIFO for ready work that already owns all project resources.
    pub fn queue_model_work(
        &mut self,
        id: &str,
        generation: u64,
        observed: &ExecutionState,
    ) -> Result<ExecutionState> {
        self.transaction(|tx|{
            let g=get(tx,id)?;if g.generation!=generation || g.mode!=Mode::Unattended{return Err("autonomy_stale_owner".into());}
            let old:ExecutionState=tx.query_row("SELECT body FROM runtime WHERE goal=?1",[id],|r|r.get::<_,String>(0)).optional().map_err(sql)?.map(decode).transpose()?.unwrap_or_default();
            let mut state=observed.clone();
            if old.queue_ticket!=0 && old.queue_generation==generation {state.queue_ticket=old.queue_ticket;}else{
                let n=tx.query_row("SELECT body FROM globals WHERE key='modelQueueTicket'",[],|r|r.get::<_,String>(0)).optional().map_err(sql)?.map(decode::<u64>).transpose()?.unwrap_or(0).checked_add(1).ok_or("autonomy_queue_limit")?;
                tx.execute("INSERT INTO globals VALUES('modelQueueTicket',?1) ON CONFLICT(key) DO UPDATE SET body=excluded.body",[encode(&n)?]).map_err(sql)?;state.queue_ticket=n;
            }
            state.queue_generation=generation;
            tx.execute("INSERT INTO runtime VALUES(?1,?2) ON CONFLICT(goal) DO UPDATE SET body=excluded.body",params![id,encode(&state)?]).map_err(sql)?;
            Ok(state)
        })
    }
    pub fn model_queue_head(&self) -> Result<Option<String>> {
        let mut head: Option<(u64, String)> = None;
        for goal in self.list()? {
            if goal.mode != Mode::Unattended
                || !matches!(
                    goal.phase,
                    Phase::Ready | Phase::Repair | Phase::WaitingResource
                )
            {
                continue;
            }
            let state = self.runtime(&goal.id)?;
            if state.queue_ticket == 0
                || state.queue_generation != goal.generation
                || state.wait_for_manual_turn
                || state.manual_takeover
                || state.stop_requested
                || self
                    .claim_token(&goal.id)?
                    .is_none_or(|(_, generation)| generation != goal.generation)
            {
                continue;
            }
            if head
                .as_ref()
                .is_none_or(|(ticket, _)| state.queue_ticket < *ticket)
            {
                head = Some((state.queue_ticket, goal.id));
            }
        }
        Ok(head.map(|(_, id)| id))
    }
}

impl Repository {
    /// Permanent host errors stop admission immediately but retain an executable
    /// cleanup intent until every owned writer has been proven stopped.
    pub fn require_attention(&mut self, id: &str, generation: u64, message: &str) -> Result<Goal> {
        let message: String = message.chars().take(4000).collect();
        self.transaction(|tx|{
            let mut g=get(tx,id)?;if g.generation!=generation{return Err("autonomy_stale_owner".into());}
            if g.phase.terminal(){return Ok(g);}
            let body:Option<String>=tx.query_row("SELECT body FROM runtime WHERE goal=?1",[id],|r|r.get(0)).optional().map_err(sql)?;
            let mut execution:ExecutionState=body.map(decode).transpose()?.unwrap_or_default();
            let claimed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM claims WHERE owner=?1)",[id],|r|r.get(0)).map_err(sql)?;
            if execution.manual_takeover {return Ok(g);}
            execution.host_failure=message.clone();
            if g.mode==Mode::Unattended && claimed && !execution.stop_requested {
                execution.attention_after_quiesce=true;execution.attention_reason=message.clone();
                execution.stop_requested=true;execution.pause_after_quiesce=true;
                g.mode=Mode::Off;
                if g.phase!=Phase::BudgetExhausted {g.phase=Phase::Quiescing;}
            }else if !execution.stop_requested {g.phase=Phase::NeedsInput;}
            execution.message=if execution.attention_after_quiesce{format!("{}；正在停止原执行者并保留项目认领",execution.attention_reason)}else{message};
            execution.next_wake_at_ms=0;
            tx.execute("INSERT INTO runtime VALUES(?1,?2) ON CONFLICT(goal) DO UPDATE SET body=excluded.body",params![id,encode(&execution)?]).map_err(sql)?;
            put(tx,&g)?;event(tx,id,"attention_cleanup",&encode(&g)?)?;Ok(g)
        })
    }
}
