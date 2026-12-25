use std::{collections::BTreeSet, path::Path, sync::{Arc, Mutex}, time::Duration};

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::{review_evidence::Checkpoint, types::*, Result};
use crate::session_list::{RemovalBlock, WorkflowSummary};

pub struct Repository {
    db: Mutex<Connection>,
    sidebar: Mutex<Option<Arc<Vec<WorkflowSummary>>>>,
}

pub(super) struct StartReceipt<'a> {
    pub request_id: &'a str,
    pub fingerprint: String,
}

const WRITERS_ATTESTED_PREFIX: &str = "writers-attested:";

pub(super) const OUTPUT_CHANGED: &str = "workflow_output_changed";

pub(super) fn truncated_attempt(run: &WorkflowRun) -> Result<&StepAttempt> {
    let step = run.definition.steps.get(run.current_step).ok_or(OUTPUT_CHANGED)?;
    let attempt = run.active_attempt().ok_or(OUTPUT_CHANGED)?;
    // A model can return the same string in a normal failed result. Only a
    // transport failure has no artifact and still owns this accepted turn.
    if run.status != RunStatus::NeedsInput
        || run.reason.as_deref() != Some("client_turn_failed:antigravity_visible_output_truncated")
        || step.target.engine != "antigravity" || run.manual_review_snapshot_pending()
        || attempt.step_index != run.current_step || attempt.status != AttemptStatus::Failed
        || attempt.outbox != OutboxStatus::Accepted || attempt.artifact_id.is_some()
        || attempt.turn_id.as_ref() != Some(&attempt.dispatch_id)
        || run.sessions.get(&step.id) != Some(&attempt.session_id)
    {
        return Err(OUTPUT_CHANGED.into());
    }
    Ok(attempt)
}

#[derive(Default)]
struct WorkflowEventBefore {
    status: Option<RunStatus>,
    attempt_count: usize,
    artifact_id: Option<String>,
    reason: Option<String>,
    reworks: u32,
}

impl WorkflowEventBefore {
    fn capture(run: &WorkflowRun) -> Self {
        let attempt = run.attempts.last();
        let step = attempt.and_then(|a| run.definition.steps.get(a.step_index));
        Self {
            status: Some(run.status),
            attempt_count: run.attempts.len(),
            artifact_id: attempt.and_then(|a| a.artifact_id.clone()),
            reason: run.reason.clone(),
            reworks: step.and_then(|s| run.reworks.get(&s.id)).copied().unwrap_or(0),
        }
    }

    fn details(&self, run: &WorkflowRun, kind: &str) -> WorkflowEventDetails {
        // A result can queue a different step in this transaction. Its receipt
        // still belongs to the attempt that was active before the update.
        let attempt = match kind {
            "dispatch_claimed" | "delivery_recorded" | "client_result" | "recovery_required" | "output_recovered"
            | "repair_target_assigned" | "user_answer" | "reconciled" | "runtime_error"
            | "manual_review_submitted" | "manual_review_snapshot_prepared" | "chat_repair_submitted"
            | "stop_requested" | "cancellation_confirmed" | "user_confirmed_stopped"
            | "repair_source_changed" | "repair_source_reconciled" | "repair_resumed" | "timeout"
            | "quota_wait_started" | "quota_probe_updated" | "quota_resumed"
            | "quota_account_switched" | "quota_retry_requested" | "quota_wait_exhausted" => self.attempt_count.checked_sub(1)
                .and_then(|index| run.attempts.get(index)),
            _ => None,
        };
        let previous_status = self.status.filter(|old| *old != run.status);
        let reason = run.reason.as_deref().filter(|reason| {
            Some(*reason) != self.reason.as_deref()
                || (run.status.terminal() && previous_status.is_some())
        });
        let rework = attempt
            .and_then(|a| run.definition.steps.get(a.step_index))
            .filter(|step| step.role == Role::Review)
            .and_then(|step| {
                let used = run.reworks.get(&step.id).copied().unwrap_or(0);
                (used > self.reworks || reason == Some("rework_limit_reached")).then_some(
                    WorkflowReworkBudget {
                        used,
                        limit: step.max_reworks.unwrap_or(run.definition.limits.max_reworks),
                    },
                )
            });
        WorkflowEventDetails {
            status: run.status,
            previous_status,
            dispatch_id: attempt.map(|a| a.dispatch_id.clone()),
            attempt_status: attempt.map(|a| a.status),
            outbox: attempt.map(|a| a.outbox),
            artifact_id: attempt.and_then(|a| a.artifact_id.as_ref())
                .filter(|id| Some(*id) != self.artifact_id.as_ref()).cloned(),
            queued_dispatch_id: run.attempts.get(self.attempt_count).map(|a| a.dispatch_id.clone()),
            reason: reason.map(|value| match value.char_indices().nth(640) {
                Some((end, _)) => format!("{}…", &value[..end]),
                None => value.to_owned(),
            }),
            rework,
        }
    }
}

fn sql(error: impl std::fmt::Display) -> String {
    format!("workflow_storage:{error}")
}
fn encode(value: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(sql)
}
fn integer(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| "workflow_revision_overflow".into())
}

impl Repository {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(sql)?;
        }
        Self::from_connection(Connection::open(path).map_err(sql)?)
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        Self::from_connection(Connection::open_in_memory().unwrap()).unwrap()
    }

    pub(super) fn from_connection(mut db: Connection) -> Result<Self> {
        db.busy_timeout(Duration::from_secs(5)).map_err(sql)?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;",
        )
        .map_err(sql)?;
        let version: u32 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(sql)?;
        if version > 2 {
            return Err("workflow_database_newer_than_application".into());
        }
        let tx = db.transaction().map_err(sql)?;
        tx.execute_batch("
            CREATE TABLE IF NOT EXISTS definitions (id TEXT PRIMARY KEY, revision INTEGER NOT NULL, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS runs (id TEXT PRIMARY KEY, revision INTEGER NOT NULL, body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS start_receipts (request_id TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, run_id TEXT NOT NULL REFERENCES runs(id));
            CREATE TABLE IF NOT EXISTS attempts (dispatch_id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id), body TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS workflow_attempts_run ON attempts(run_id);
            CREATE TABLE IF NOT EXISTS outbox (dispatch_id TEXT PRIMARY KEY REFERENCES attempts(dispatch_id), run_id TEXT NOT NULL REFERENCES runs(id), status TEXT NOT NULL, not_before INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS outbox_ready ON outbox(status, not_before);
            CREATE TABLE IF NOT EXISTS artifacts (id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS leases (resource TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id));
            CREATE TABLE IF NOT EXISTS events (run_id TEXT NOT NULL REFERENCES runs(id), seq INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(run_id, seq));
            CREATE TABLE IF NOT EXISTS native_inbox (id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id), body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS runtime_meta (key TEXT PRIMARY KEY, body TEXT NOT NULL);
            PRAGMA user_version=2;
        ").map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(Self { db: Mutex::new(db), sidebar: Mutex::new(None) })
    }

    /// Revision zero creates; otherwise CAS against the stored revision.
    pub fn save_definition(
        &self,
        mut definition: WorkflowDefinition,
    ) -> Result<WorkflowDefinition> {
        definition.validate_template()?;
        let mut db = self.db.lock().map_err(sql)?;
        let tx = db.transaction().map_err(sql)?;
        let previous: Option<i64> = tx
            .query_row(
                "SELECT revision FROM definitions WHERE id=?1",
                [&definition.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        if previous.unwrap_or(0) != integer(definition.revision)? {
            return Err("workflow_revision_conflict".into());
        }
        definition.revision = definition
            .revision
            .checked_add(1)
            .ok_or("workflow_revision_overflow")?;
        tx.execute("INSERT INTO definitions(id,revision,body) VALUES(?1,?2,?3) ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,body=excluded.body",
            params![definition.id, integer(definition.revision)?, encode(&definition)?]).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(definition)
    }

    pub fn definitions(&self) -> Result<Vec<WorkflowDefinition>> {
        let db = self.db.lock().map_err(sql)?;
        let mut query = db
            .prepare("SELECT body FROM definitions ORDER BY id")
            .map_err(sql)?;
        let rows = query
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql)?;
        rows.map(|r| serde_json::from_str(&r.map_err(sql)?).map_err(sql))
            .collect()
    }

    pub(super) fn replay_start(&self, receipt: &StartReceipt<'_>) -> Result<Option<WorkflowRun>> {
        let db = self.db.lock().map_err(sql)?;
        read_start_receipt(&db, receipt)
    }

    pub(super) fn create_run(
        &self, mut run: WorkflowRun, now: i64, receipt: Option<&StartReceipt<'_>>,
    ) -> Result<WorkflowRun> {
        let mut db = self.db.lock().map_err(sql)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(sql)?;
        if let Some(receipt) = receipt {
            if let Some(previous) = read_start_receipt(&tx, receipt)? {
                return Ok(previous);
            }
        }
        run.revision = 1;
        tx.execute(
            "INSERT INTO runs(id,revision,body) VALUES(?1,?2,?3)",
            params![run.id, integer(run.revision)?, encode(&run)?],
        )
        .map_err(sql)?;
        for session in run
            .sessions
            .values()
            .collect::<std::collections::BTreeSet<_>>()
        {
            acquire(&tx, &format!("session:{session}"), &run.id)?;
        }
        let details = WorkflowEventBefore::default().details(&run, "run_started");
        persist(&tx, &run, "run_started", now, details)?;
        if let Some(receipt) = receipt {
            tx.execute(
                "INSERT INTO start_receipts(request_id,fingerprint,run_id) VALUES(?1,?2,?3)",
                params![receipt.request_id, receipt.fingerprint, run.id],
            ).map_err(sql)?;
        }
        tx.commit().map_err(sql)?;
        self.invalidate_sidebar();
        Ok(run)
    }

    pub fn run(&self, id: &str) -> Result<WorkflowRun> {
        let db = self.db.lock().map_err(sql)?;
        read_run(&db, id)
    }

    pub(super) fn rename_run(
        &self,
        id: &str,
        expected_title: &str,
        title: &str,
    ) -> Result<WorkflowRun> {
        let title = validate_task_title(title)?;
        let mut db = self.db.lock().map_err(sql)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(sql)?;
        let mut run = read_run(&tx, id)?;
        let current = run.display_task_title();
        if current == title {
            return Ok(run);
        }
        if current != expected_title {
            return Err("workflow_task_title_conflict".into());
        }
        // Keep display metadata outside the execution revision and its attempt history.
        tx.execute(
            "UPDATE runs SET body=json_set(body, '$.taskTitle', ?2) WHERE id=?1",
            params![id, title],
        ).map_err(sql)?;
        tx.commit().map_err(sql)?;
        self.invalidate_sidebar();
        run.task_title = Some(title);
        Ok(run)
    }

    pub fn runs(&self) -> Result<Vec<WorkflowRun>> {
        let db = self.db.lock().map_err(sql)?;
        let mut q = db
            .prepare("SELECT body FROM runs ORDER BY rowid DESC")
            .map_err(sql)?;
        let rows = q.query_map([], |r| r.get::<_, String>(0)).map_err(sql)?;
        rows.map(|r| serde_json::from_str(&r.map_err(sql)?).map_err(sql))
            .collect()
    }

    fn invalidate_sidebar(&self) {
        *self.sidebar.lock().unwrap_or_else(|error| error.into_inner()) = None;
    }

    /// Read compact run metadata once per committed revision, outside the Store lock.
    pub(crate) fn sidebar_runs(&self) -> Result<Arc<Vec<WorkflowSummary>>> {
        if let Some(cached) = self.sidebar.lock().map_err(sql)?.as_ref() {
            return Ok(Arc::clone(cached));
        }
        let db = self.db.lock().map_err(sql)?;
        let mut cache = self.sidebar.lock().map_err(sql)?;
        if let Some(cached) = cache.as_ref() {
            return Ok(Arc::clone(cached));
        }
        let mut query = db.prepare(
            "SELECT json_object(
               'id', id,
               'taskTitle', json_extract(body, '$.taskTitle'),
               'templateName', json_extract(body, '$.definition.name'),
               'requirement', coalesce(json_extract(body, '$.requirement'), ''),
               'listEngine', coalesce(json_extract(body, '$.listEngine'),
                   json_extract(body, '$.definitionHistory[0].steps[0].target.engine'),
                   json_extract(body, '$.definition.steps[0].target.engine')),
               'workspace', json_extract(body, '$.definition.workspace'),
               'status', json_extract(body, '$.status'),
               'createdAt', json_extract(body, '$.createdAt'),
               'updatedAt', coalesce(json_extract(body, '$.updatedAt'), json_extract(body, '$.createdAt')),
               'currentStep', json_extract(body, '$.currentStep'),
               'revision', revision, 'lastReview', json_extract(body, '$.lastReview'),
               'reason', substr(json_extract(body, '$.reason'), 1, 480),
               'manualReview', json(CASE WHEN json_type(body, '$.manualReview')='object' THEN 'true' ELSE 'false' END),
               'reviewFollowupClosed', json(CASE WHEN json_extract(body, '$.reviewFollowupClosed') THEN 'true' ELSE 'false' END),
               'repairReviewStep', json_extract(body, '$.manualReview.repair.reviewStep'),
               'writerCheck', (SELECT json(meta.body) FROM runtime_meta AS meta WHERE meta.key = ?1 || runs.id),
               'bindings', json_extract(body, '$.sessions'),
               'createdSessions', json_extract(body, '$.createdSessions'),
               'legacyStable', json(CASE WHEN coalesce(json_array_length(body, '$.definitionHistory'), 0) = 0
                   THEN 'true' ELSE 'false' END),
               'steps', (SELECT json_group_array(json_object(
                   'id', json_extract(step.value, '$.id'), 'name', json_extract(step.value, '$.name'),
                   'role', json_extract(step.value, '$.role'), 'repairTarget', json_extract(step.value, '$.repairTarget'),
                   'engine', json_extract(step.value, '$.target.engine'),
                   'selected', json_extract(step.value, '$.target.sessionId')))
                 FROM json_each(runs.body, '$.definition.steps') AS step),
               'attempts', (SELECT json_group_array(json_object(
                   'id', dispatch_id, 'sessionId', json_extract(attempts.body, '$.sessionId'),
                   'artifactId', json_extract(attempts.body, '$.artifactId'),
                   'status', json_extract(attempts.body, '$.status'),
                   'stepIndex', json_extract(attempts.body, '$.stepIndex')) ORDER BY attempts.rowid)
                 FROM attempts WHERE attempts.run_id = runs.id)
             ) FROM runs ORDER BY rowid"
        ).map_err(sql)?;
        let rows = query.query_map([WRITERS_ATTESTED_PREFIX], |row| row.get::<_, String>(0)).map_err(sql)?;
        let runs = rows.map(|row| serde_json::from_str(&row.map_err(sql)?).map_err(sql))
            .collect::<Result<Vec<_>>>()?;
        let value = Arc::new(runs);
        *cache = Some(Arc::clone(&value));
        Ok(value)
    }

    pub(crate) fn removal_blockers(&self, ids: &BTreeSet<&str>) -> Result<Vec<RemovalBlock>> {
        let mut blocks = self.active_removal_blockers(ids)?;
        for run in self.sidebar_runs()?.iter() {
            for session in run.pending_review_sessions().filter(|id| ids.contains(*id)) {
                if blocks.iter().any(|block| block.session_id == session) { continue; }
                blocks.push(RemovalBlock::new(session.into(), "review", run.id().into(), run.title()));
            }
        }
        Ok(blocks)
    }

    fn active_removal_blockers(&self, ids: &BTreeSet<&str>) -> Result<Vec<RemovalBlock>> {
        let db = self.db.lock().map_err(sql)?;
        let mut query = db.prepare(
            "SELECT substr(leases.resource, 9), runs.id, json_extract(runs.body, '$.definition.name')
             FROM leases JOIN runs ON leases.run_id = runs.id
             WHERE leases.resource LIKE 'session:%'"
        ).map_err(sql)?;
        let mut rows = query.query([]).map_err(sql)?;
        let mut blocks = Vec::new();
        while let Some(row) = rows.next().map_err(sql)? {
            let session: String = row.get(0).map_err(sql)?;
            if ids.contains(session.as_str()) {
                blocks.push(RemovalBlock::new(session, "workflow", row.get(1).map_err(sql)?, row.get(2).map_err(sql)?));
            }
        }
        Ok(blocks)
    }

    pub fn run_view(&self, run: WorkflowRun) -> Result<WorkflowRunView> {
        let check = if run.status.terminal() {
            self.writer_check(&run.id)?
        } else {
            WriterCheck::Checking
        };
        Ok(WorkflowRunView::new(run, check))
    }

    pub fn run_views(&self) -> Result<Vec<WorkflowRunView>> {
        let db = self.db.lock().map_err(sql)?;
        let mut query = db.prepare(
            "SELECT runs.body, CASE runtime_meta.body WHEN 'true' THEN 1 WHEN 'false' THEN 0 END
             FROM runs
             LEFT JOIN runtime_meta ON runtime_meta.key = ?1 || runs.id
             ORDER BY runs.rowid DESC",
        ).map_err(sql)?;
        let rows = query.query_map([WRITERS_ATTESTED_PREFIX], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<bool>>(1)?))
        }).map_err(sql)?;
        rows.map(|row| {
            let (body, attested) = row.map_err(sql)?;
            let run = serde_json::from_str(&body).map_err(sql)?;
            Ok(WorkflowRunView::new(run, attested.into()))
        }).collect()
    }

    pub fn run_list_views(&self) -> Result<Vec<WorkflowRunSummaryView>> {
        let db = self.db.lock().map_err(sql)?;
        let mut query = db.prepare(
            "SELECT json_object(
               'id', runs.id,
               'revision', runs.revision,
               'definition', json_object(
                 'name', json_extract(runs.body, '$.definition.name'),
                 'steps', coalesce((
                   SELECT json_group_array(json_object(
                     'id', json_extract(s.value, '$.id'),
                     'name', json_extract(s.value, '$.name'),
                     'role', json_extract(s.value, '$.role'),
                     'target', json_object('engine', json_extract(s.value, '$.target.engine'))
                   ))
                   FROM (SELECT key, value FROM json_each(runs.body, '$.definition.steps') ORDER BY CAST(key AS INTEGER)) AS s
                 ), json('[]'))
               ),
               'status', json_extract(runs.body, '$.status'),
               'currentStep', json_extract(runs.body, '$.currentStep'),
               'requirement', CASE
                 WHEN trim(coalesce(json_extract(runs.body, '$.taskTitle'), '')) <> ''
                 THEN substr(coalesce(json_extract(runs.body, '$.requirement'), ''), 1, 500)
                 ELSE coalesce(json_extract(runs.body, '$.requirement'), '')
               END,
               'taskTitle', json_extract(runs.body, '$.taskTitle'),
               'listEngine', json_extract(runs.body, '$.listEngine'),
               'sessions', coalesce(json_extract(runs.body, '$.sessions'), json('{}')),
               'lastStepAttempt', (
                 SELECT json_object(
                   'dispatchId', attempts.dispatch_id,
                   'stepIndex', json_extract(attempts.body, '$.stepIndex'),
                   'turnId', json_extract(attempts.body, '$.turnId'),
                   'sessionId', json_extract(attempts.body, '$.sessionId'),
                   'status', json_extract(attempts.body, '$.status'),
                   'outbox', json_extract(attempts.body, '$.outbox'),
                   'artifactId', json_extract(attempts.body, '$.artifactId')
                 )
                 FROM attempts
                 WHERE attempts.run_id = runs.id
                   AND json_extract(attempts.body, '$.stepIndex') = json_extract(runs.body, '$.currentStep')
                 ORDER BY attempts.rowid DESC LIMIT 1
               ),
               'lastAttempt', (
                 SELECT json_object(
                   'dispatchId', attempts.dispatch_id,
                   'stepIndex', json_extract(attempts.body, '$.stepIndex'),
                   'turnId', json_extract(attempts.body, '$.turnId'),
                   'sessionId', json_extract(attempts.body, '$.sessionId'),
                   'status', json_extract(attempts.body, '$.status'),
                   'outbox', json_extract(attempts.body, '$.outbox'),
                   'artifactId', json_extract(attempts.body, '$.artifactId')
                 )
                 FROM attempts
                 WHERE attempts.run_id = runs.id
                 ORDER BY attempts.rowid DESC LIMIT 1
               ),
               'reviewFollowupClosed', CASE WHEN json_extract(runs.body, '$.reviewFollowupClosed') THEN json('true') ELSE json('false') END,
               'reason', json_extract(runs.body, '$.reason'),
               'createdAt', coalesce(json_extract(runs.body, '$.createdAt'), 0),
               'updatedAt', coalesce(json_extract(runs.body, '$.updatedAt'), json_extract(runs.body, '$.createdAt'), 0)
             ), CASE runtime_meta.body WHEN 'true' THEN 1 WHEN 'false' THEN 0 END
             FROM runs
             LEFT JOIN runtime_meta ON runtime_meta.key = ?1 || runs.id
             ORDER BY runs.rowid DESC",
        ).map_err(sql)?;
        let rows = query.query_map([WRITERS_ATTESTED_PREFIX], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<bool>>(1)?))
        }).map_err(sql)?;
        rows.map(|row| {
            let (body, attested) = row.map_err(sql)?;
            let parsed: WorkflowRunSummaryRow = serde_json::from_str(&body).map_err(sql)?;
            Ok(WorkflowRunSummaryView::from_row(parsed, attested.into()))
        }).collect()
    }

    pub(crate) fn load_project_groups(
        &self,
        groups: &mut super::project_groups::ProjectGroups,
    ) -> Result<()> {
        let db = self.db.lock().map_err(sql)?;
        // Older runs kept only runWorkspace, the sibling of the review checkout.
        let mut query = db.prepare(
            "SELECT coalesce(json_extract(body, '$.reviewWorkspace'), json_extract(body, '$.runWorkspace')),
                    json_extract(body, '$.definition.workspace')
             FROM runs WHERE json_type(body, '$.definition.workspace') = 'text'
                       AND (json_type(body, '$.reviewWorkspace') = 'text' OR json_type(body, '$.runWorkspace') = 'text')"
        ).map_err(sql)?;
        let mut rows = query.query([]).map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            let checkout: String = row.get(0).map_err(sql)?;
            let project: String = row.get(1).map_err(sql)?;
            groups.register(&checkout, &project);
        }
        Ok(())
    }

    /// f only mutates an isolated snapshot; all records/events commit together.
    /// Returning an error or no change leaves the stored revision untouched.
    pub fn update(
        &self,
        id: &str,
        expected: u64,
        kind: &str,
        now: i64,
        f: impl FnOnce(&mut WorkflowRun) -> Result<bool>,
    ) -> Result<WorkflowRun> {
        self.update_with_transaction(id, expected, kind, now, |run, _| f(run))
    }

    pub(super) fn writers_attested(&self, id: &str) -> Result<bool> {
        Ok(self.writer_check(id)? == WriterCheck::Confirmed)
    }

    pub(super) fn writer_check(&self, id: &str) -> Result<WriterCheck> {
        Ok(self.meta(&format!("{WRITERS_ATTESTED_PREFIX}{id}"))?
            .and_then(|value| value.as_bool()).into())
    }

    /// Admit a new Review and invalidate the earlier stop attestation in the
    /// same transaction that reclaims the run's workspace and sessions.
    pub(super) fn submit_manual_review(
        &self,
        id: &str,
        expected: u64,
        now: i64,
        event: &str,
        snapshot_writers: &BTreeSet<String>,
        queue: impl FnOnce(&mut WorkflowRun) -> Result<()>,
    ) -> Result<WorkflowRun> {
        self.update_with_transaction(id, expected, event, now, |run, tx| {
            if run.status != RunStatus::Stopped {
                return Err("workflow_manual_review_requires_takeover".into());
            }
            if tx.execute(
                "DELETE FROM runtime_meta WHERE key=?1 AND body='true'",
                [format!("{WRITERS_ATTESTED_PREFIX}{id}")],
            ).map_err(sql)? != 1 {
                return Err("workflow_writers_not_confirmed".into());
            }
            for writer in snapshot_writers {
                acquire(tx, &format!("session:{writer}"), id)?;
            }
            queue(run)?;
            Ok(true)
        })
    }

    /// The marker and its event must agree. A manual fallback never replaces a confirmation.
    pub(super) fn update_with_writer_check(
        &self,
        id: &str,
        expected: u64,
        kind: &str,
        now: i64,
        confirmed: bool,
        update: impl FnOnce(&mut WorkflowRun) -> Result<bool>,
    ) -> Result<WorkflowRun> {
        self.update_with_transaction(id, expected, kind, now, |run, tx| {
            let run_changed = update(run)?;
            if !run.status.terminal() {
                return Err("workflow_not_terminal".into());
            }
            let attestation_changed = tx.execute(
                "INSERT INTO runtime_meta(key, body) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET body = excluded.body
                 WHERE runtime_meta.body <> 'true' AND runtime_meta.body <> excluded.body",
                params![format!("{WRITERS_ATTESTED_PREFIX}{id}"), if confirmed { "true" } else { "false" }],
            ).map_err(sql)?;
            Ok(run_changed || attestation_changed != 0)
        })
    }

    /// Update both views consumed by normal delivery and by receipt replay.
    /// A stale run revision or a mismatched cache rolls back both writes.
    pub(super) fn attach_snapshot_report(
        &self, run: &WorkflowRun, dispatch: &str, report: serde_json::Value, now: i64,
    ) -> Result<WorkflowRun> {
        self.update_with_transaction(&run.id, run.revision, "executor_report_attached", now, |stored, tx| {
            let key = format!("snapshot:{dispatch}");
            let raw: String = tx.query_row("SELECT body FROM runtime_meta WHERE key=?1", [&key], |row| row.get(0))
                .optional().map_err(sql)?.ok_or("verification_snapshot_bundle_missing")?;
            let mut bundle: serde_json::Value = serde_json::from_str(&raw).map_err(sql)?;
            let snapshot = stored.code_snapshot_id.as_deref().ok_or("review_snapshot_missing")?;
            if bundle["snapshot"].as_str() != Some(snapshot) || report["snapshotId"].as_str() != Some(snapshot)
                || stored.verification != bundle["checks"] || stored.verification["snapshotId"].as_str() != Some(snapshot) {
                return Err("verification_snapshot_mismatch".into());
            }
            if stored.verification.get("executorReport").is_some() {
                return Err("executor_report_already_attached".into());
            }
            stored.verification.as_object_mut().ok_or("verification_record_invalid")?.remove("executorReportError");
            stored.verification["executorReport"] = report;
            bundle["checks"] = stored.verification.clone();
            tx.execute("UPDATE runtime_meta SET body=?1 WHERE key=?2", params![encode(&bundle)?, key]).map_err(sql)?;
            Ok(true)
        })
    }

    fn update_with_transaction(
        &self, id: &str, expected: u64, kind: &str, now: i64,
        f: impl FnOnce(&mut WorkflowRun, &Transaction<'_>) -> Result<bool>,
    ) -> Result<WorkflowRun> {
        let mut db = self.db.lock().map_err(sql)?;
        let tx = db.transaction().map_err(sql)?;
        let mut run = read_run(&tx, id)?;
        if run.revision != expected {
            return Err("workflow_revision_conflict".into());
        }
        let before = WorkflowEventBefore::capture(&run);
        if !f(&mut run, &tx)? {
            return Ok(run);
        }
        // A pause, stop or settled receipt ends this recovery. A later
        // reconciliation must never inherit permission from a previous turn.
        if run.status != RunStatus::NeedsReconcile {
            run.continue_on_restart_receipt = false;
        }
        run.revision = run
            .revision
            .checked_add(1)
            .ok_or("workflow_revision_overflow")?;
        // A late receipt can carry a timestamp older than a concurrent pause.
        run.updated_at = now.max(run.updated_at);
        let details = before.details(&run, kind);
        persist(&tx, &run, kind, run.updated_at, details)?;
        tx.commit().map_err(sql)?;
        self.invalidate_sidebar();
        Ok(run)
    }

    pub fn events(&self, id: &str, after: u64) -> Result<Vec<WorkflowEvent>> {
        let db = self.db.lock().map_err(sql)?;
        let mut q = db
            .prepare("SELECT body FROM events WHERE run_id=?1 AND seq>?2 ORDER BY seq LIMIT 1000")
            .map_err(sql)?;
        let rows = q
            .query_map(params![id, integer(after)?], |r| r.get::<_, String>(0))
            .map_err(sql)?;
        rows.map(|r| serde_json::from_str(&r.map_err(sql)?).map_err(sql))
            .collect()
    }

    pub fn lease_owner(&self, session: &str) -> Result<Option<String>> {
        self.resource_owner(&format!("session:{session}"))
    }

    pub(super) fn latest_stop_request(&self, run: &str, dispatch: &str) -> Result<Option<u64>> {
        let db = self.db.lock().map_err(sql)?;
        db.query_row(
            "SELECT seq FROM events WHERE run_id=?1 AND json_extract(body,'$.kind')='stop_requested'
             AND json_extract(body,'$.details.dispatchId')=?2 ORDER BY seq DESC LIMIT 1",
            params![run, dispatch], |row| row.get::<_, i64>(0),
        ).optional().map(|seq| seq.and_then(|seq| u64::try_from(seq).ok())).map_err(sql)
    }

    pub(super) fn attempt(&self, dispatch: &str) -> Result<Option<StepAttempt>> {
        let db = self.db.lock().map_err(sql)?;
        let body: Option<String> = db.query_row(
            "SELECT body FROM attempts WHERE dispatch_id=?1",
            [dispatch],
            |row| row.get(0),
        ).optional().map_err(sql)?;
        body.map(|body| serde_json::from_str(&body).map_err(sql)).transpose()
    }

    fn resource_owner(&self, resource: &str) -> Result<Option<String>> {
        let db = self.db.lock().map_err(sql)?;
        db.query_row(
            "SELECT run_id FROM leases WHERE resource=?1",
            [resource],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)
    }

    /// Durable dispatcher input, excluding paused and uncertain runs.
    pub fn pending_dispatches(&self, now: i64) -> Result<Vec<(String, String)>> {
        let db = self.db.lock().map_err(sql)?;
        let mut query = db.prepare("SELECT o.run_id,o.dispatch_id FROM outbox o JOIN runs r ON r.id=o.run_id WHERE o.status='pending' AND o.not_before<=?1 AND json_extract(r.body,'$.status')='running' ORDER BY o.not_before,o.dispatch_id LIMIT 100").map_err(sql)?;
        let rows = query
            .query_map([now], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(sql)?;
        rows.map(|r| r.map_err(sql)).collect()
    }

    pub fn put_meta(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        self.db.lock().map_err(sql)?.execute("INSERT INTO runtime_meta(key,body) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET body=excluded.body",params![key,encode(value)?]).map_err(sql)?;
        Ok(())
    }
    /// Concurrent reads may overlap or replay, but cannot skip unread bytes.
    pub(super) fn record_evidence_page(&self, id: &str, offset: usize, end: usize) -> Result<()> {
        let key = format!("review-read:{id}");
        let mut db = self.db.lock().map_err(sql)?;
        let tx = db.transaction().map_err(sql)?;
        let previous: Option<String> = tx.query_row(
            "SELECT body FROM runtime_meta WHERE key=?1", [&key], |row| row.get(0)
        ).optional().map_err(sql)?;
        let cursor = previous.map(|s| s.parse::<usize>()).transpose().map_err(sql)?.unwrap_or(0);
        if offset > cursor { return Err(format!("read_workflow_evidence_expected_offset:{cursor}")); }
        tx.execute("INSERT OR REPLACE INTO runtime_meta(key,body) VALUES(?1,?2)",
            params![key, cursor.max(end).to_string()]).map_err(sql)?;
        tx.commit().map_err(sql)
    }
    pub(super) fn confirmed_review_offset(&self, evidence: &ReviewEvidence) -> Result<usize> {
        let Some(value) = self.meta(&format!("review-read:{}", evidence.read_id))? else {
            return Ok(0);
        };
        if evidence.mode == ReviewEvidenceMode::Checkpointed {
            serde_json::from_value::<Checkpoint>(value).map(|state| state.confirmed).map_err(sql)
        } else {
            serde_json::from_value(value).map_err(sql)
        }
    }
    pub(super) fn update_review_checkpoint(
        &self,
        run: &WorkflowRun,
        evidence: &ReviewEvidence,
        read: impl FnOnce(&mut Checkpoint) -> Result<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let mut db = self.db.lock().map_err(sql)?;
        let tx = db.transaction().map_err(sql)?;
        let revision: i64 = tx.query_row("SELECT revision FROM runs WHERE id=?1", [&run.id], |row| row.get(0)).map_err(sql)?;
        if revision != integer(run.revision)? {
            return Err("workflow_revision_conflict".into());
        }
        let key = format!("review-read:{}", evidence.read_id);
        let previous: Option<String> = tx.query_row(
            "SELECT body FROM runtime_meta WHERE key=?1", [&key], |row| row.get(0)
        ).optional().map_err(sql)?;
        let mut checkpoint = previous.as_deref().map(serde_json::from_str).transpose().map_err(sql)?.unwrap_or_default();
        let response = read(&mut checkpoint)?;
        tx.execute("INSERT OR REPLACE INTO runtime_meta(key,body) VALUES(?1,?2)", params![key, encode(&checkpoint)?]).map_err(sql)?;
        tx.commit().map_err(sql)?;
        Ok(response)
    }
    pub fn meta(&self, key: &str) -> Result<Option<serde_json::Value>> {
        let raw: Option<String> = self
            .db
            .lock()
            .map_err(sql)?
            .query_row("SELECT body FROM runtime_meta WHERE key=?1", [key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(sql)?;
        raw.map(|s| serde_json::from_str(&s).map_err(sql))
            .transpose()
    }
    fn insert_native(db: &Connection, run: &str, event: &super::adapter::ClientEvent) -> Result<usize> {
        let key = super::context::hash(&format!(
            "{}:{:?}:{}",
            event.dispatch_id, event.kind, event.body
        ));
        db.execute(
            "INSERT OR IGNORE INTO native_inbox(id,run_id,body) SELECT ?1,?2,?3 FROM runs WHERE id=?2 AND json_extract(body,'$.status') NOT IN ('succeeded','stopped','failed')",
            params![key, run, encode(event)?],
        ).map_err(sql)
    }

    pub fn enqueue_native(&self, run: &str, event: &super::adapter::ClientEvent) -> Result<()> {
        let db = self.db.lock().map_err(sql)?;
        Self::insert_native(&db, run, event)?;
        Ok(())
    }

    /// Reopen the accepted attempt and persist its verified reply together.
    /// Leave the outbox accepted so even a restart cannot resend this step.
    pub(super) fn recover_native_output(
        &self, id: &str, revision: u64, event: &super::adapter::ClientEvent, now: i64,
    ) -> Result<WorkflowRun> {
        self.update_with_transaction(id, revision, "output_recovered", now, |run, tx| {
            let attempt = truncated_attempt(run)?;
            if attempt.dispatch_id != event.dispatch_id || attempt.session_id != event.session_id
                || attempt.turn_id.as_ref() != Some(&event.turn_id) || !event.kind.completion_candidate()
            {
                return Err("workflow_output_changed".into());
            }
            if run.remaining_ms(None, now) == Some(0) {
                return Err("run_timeout".into());
            }
            if run.remaining_ms(attempt.started_at, now) == Some(0) {
                return Err("workflow_output_expired".into());
            }
            // Editing a pending instruction can retain both the session and
            // the old failure. Never complete the new instruction with it.
            let original_failure: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE run_id=?1 AND seq=?2
                    AND json_extract(body,'$.kind')='client_result'
                    AND json_extract(body,'$.details.dispatchId')=?3)",
                params![id, integer(revision)?, event.dispatch_id], |row| row.get(0),
            ).map_err(sql)?;
            if !original_failure {
                return Err("workflow_output_changed".into());
            }
            let pending: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM native_inbox WHERE run_id=?1 AND json_extract(body,'$.dispatch_id')=?2)",
                params![id, event.dispatch_id], |row| row.get(0),
            ).map_err(sql)?;
            if pending || Self::insert_native(tx, id, event)? != 1 {
                return Err("workflow_output_unavailable".into());
            }
            run.attempts.last_mut().unwrap().status = AttemptStatus::Running;
            run.status = RunStatus::Running;
            run.reason = None;
            Ok(true)
        })
    }
    pub fn native_events(&self) -> Result<Vec<(String, String, super::adapter::ClientEvent)>> {
        self.read_native_events(false, None)
    }

    pub(super) fn scheduler_native_events(&self) -> Result<Vec<(String, String, super::adapter::ClientEvent)>> {
        self.read_native_events(true, None)
    }

    pub(super) fn native_events_for_attempt(&self, dispatch: &str, session: &str) -> Result<Vec<(String, String, super::adapter::ClientEvent)>> {
        self.read_native_events(false, Some((dispatch, session)))
    }

    fn read_native_events(&self, scheduler_only: bool, attempt: Option<(&str, &str)>) -> Result<Vec<(String, String, super::adapter::ClientEvent)>> {
        let db = self.db.lock().map_err(sql)?;
        // Parked evidence remains available to manual reconciliation. Exclude
        // it before the scheduler's global limit so later runs can still drain.
        let mut query = db.prepare("
            SELECT n.id,n.run_id,n.body
            FROM native_inbox n JOIN runs r ON n.run_id=r.id
            WHERE json_extract(r.body,'$.status') NOT IN ('succeeded','stopped','failed')
              AND (NOT ?1 OR json_extract(r.body,'$.status') = 'stopping'
                   OR substr(coalesce(json_extract(r.body,'$.reason'),''), 1, length(?2)) <> ?2)
              AND (?3 IS NULL OR (json_extract(n.body,'$.dispatch_id')=?3 AND json_extract(n.body,'$.session_id')=?4))
            ORDER BY n.rowid LIMIT CASE WHEN ?3 IS NULL THEN 100 ELSE -1 END
        ").map_err(sql)?;
        let rows = query
            .query_map(params![scheduler_only, "runtime_error:", attempt.map(|a| a.0), attempt.map(|a| a.1)], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(sql)?;
        rows.map(|r| {
            let (id, run, body) = r.map_err(sql)?;
            Ok((id, run, serde_json::from_str(&body).map_err(sql)?))
        })
        .collect()
    }
    pub fn ack_native(&self, id: &str) -> Result<()> {
        self.db
            .lock()
            .map_err(sql)?
            .execute("DELETE FROM native_inbox WHERE id=?1", [id])
            .map_err(sql)?;
        Ok(())
    }

    pub fn delete_definition(&self, id: &str, revision: u64) -> Result<()> {
        if self
            .db
            .lock()
            .map_err(sql)?
            .execute(
                "DELETE FROM definitions WHERE id=?1 AND revision=?2",
                params![id, integer(revision)?],
            )
            .map_err(sql)?
            != 1
        {
            return Err("workflow_revision_conflict".into());
        }
        Ok(())
    }

    /// No sending happens here. An in-flight send/turn must be reconciled after
    /// restart. An unclaimed, durable pending intent remains safe to dispatch.
    pub fn recover(&self, now: i64) -> Result<usize> {
        let mut recovered = 0;
        for snapshot in self.runs()? {
            // Older hosts parked this exact, unsent intent on worktree drift.
            // The recorded transition distinguishes it from a human decision
            // or an executor returning a similarly worded question.
            if snapshot.status == RunStatus::NeedsInput && snapshot.pending_repair_review().is_some()
                && self.events(&snapshot.id, snapshot.revision.saturating_sub(1))?.last()
                    .is_some_and(|event| event.kind == "repair_source_changed")
            {
                self.update(&snapshot.id, snapshot.revision, "repair_resumed", now, |run| {
                    run.status = RunStatus::Running;
                    run.reason = None;
                    Ok(true)
                })?;
                recovered += 1;
                continue;
            }
            if snapshot.status.terminal() || !snapshot.has_in_flight() {
                continue;
            }
            // Keep the concrete adapter receipt for reconciliation. A completed
            // send call already recorded as unknown cannot become more
            // ambiguous merely because the scheduler restarted.
            if snapshot.status == RunStatus::NeedsReconcile
                && snapshot.active_attempt().is_some_and(|a| a.outbox == OutboxStatus::Unknown)
                && snapshot.reason.is_some()
            {
                continue;
            }
            if matches!(
                snapshot.status,
                RunStatus::NeedsReconcile | RunStatus::Stopping
            ) && snapshot.reason.as_deref() == Some("restart_requires_delivery_reconciliation")
            {
                continue;
            }
            self.update(
                &snapshot.id,
                snapshot.revision,
                "recovery_required",
                now,
                |run| {
                    if run.status == RunStatus::Running {
                        run.continue_on_restart_receipt = true;
                    }
                    if run.status != RunStatus::Stopping {
                        run.status = RunStatus::NeedsReconcile;
                    }
                    run.reason = Some("restart_requires_delivery_reconciliation".into());
                    if let Some(a) = run.attempts.last_mut() {
                        if a.outbox == OutboxStatus::Dispatching {
                            a.outbox = OutboxStatus::Unknown;
                        }
                    }
                    Ok(true)
                },
            )?;
            recovered += 1;
        }
        Ok(recovered)
    }
}

fn read_start_receipt(db: &Connection, receipt: &StartReceipt<'_>) -> Result<Option<WorkflowRun>> {
    let existing: Option<(String, String)> = db.query_row(
        "SELECT fingerprint, run_id FROM start_receipts WHERE request_id=?1",
        [receipt.request_id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(sql)?;
    match existing {
        Some((fingerprint, run_id)) if fingerprint == receipt.fingerprint =>
            read_run(db, &run_id).map(Some),
        Some(_) => Err("workflow_start_request_conflict".into()),
        None => Ok(None),
    }
}

fn read_run(db: &Connection, id: &str) -> Result<WorkflowRun> {
    let body: String = db
        .query_row("SELECT body FROM runs WHERE id=?1", [id], |r| r.get(0))
        .optional()
        .map_err(sql)?
        .ok_or("workflow_run_not_found")?;
    serde_json::from_str(&body).map_err(sql)
}

fn acquire(tx: &Transaction<'_>, resource: &str, run_id: &str) -> Result<()> {
    let owner: Option<String> = tx
        .query_row(
            "SELECT run_id FROM leases WHERE resource=?1",
            [resource],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    if owner.as_deref().is_some_and(|id| id != run_id) {
        return Err(format!("workflow_resource_busy:{resource}"));
    }
    tx.execute(
        "INSERT OR IGNORE INTO leases(resource,run_id) VALUES(?1,?2)",
        params![resource, run_id],
    )
    .map_err(sql)?;
    Ok(())
}

fn persist(
    tx: &Transaction<'_>,
    run: &WorkflowRun,
    kind: &str,
    now: i64,
    details: WorkflowEventDetails,
) -> Result<()> {
    if !run.status.terminal() {
        for session in run.sessions.values() {
            acquire(tx, &format!("session:{session}"), &run.id)?;
        }
    }
    tx.execute(
        "UPDATE runs SET revision=?2,body=?3 WHERE id=?1",
        params![run.id, integer(run.revision)?, encode(run)?],
    )
    .map_err(sql)?;
    for attempt in &run.attempts {
        tx.execute("INSERT INTO attempts(dispatch_id,run_id,body) VALUES(?1,?2,?3) ON CONFLICT(dispatch_id) DO UPDATE SET body=excluded.body",
            params![attempt.dispatch_id, run.id, encode(attempt)?]).map_err(sql)?;
        tx.execute("INSERT INTO outbox(dispatch_id,run_id,status,not_before) VALUES(?1,?2,?3,?4) ON CONFLICT(dispatch_id) DO UPDATE SET status=excluded.status,not_before=excluded.not_before",
            params![attempt.dispatch_id, run.id, attempt.outbox.as_str(), attempt.not_before]).map_err(sql)?;
    }
    for artifact in &run.artifacts {
        let body = encode(artifact)?;
        let previous: Option<String> = tx
            .query_row(
                "SELECT body FROM artifacts WHERE id=?1",
                [&artifact.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        if previous.as_deref().is_some_and(|s| s != body) {
            return Err("workflow_artifact_is_immutable".into());
        }
        tx.execute(
            "INSERT OR IGNORE INTO artifacts(id,run_id,body) VALUES(?1,?2,?3)",
            params![artifact.id, run.id, body],
        )
        .map_err(sql)?;
    }
    if run.status.terminal() && !run.has_in_flight() {
        tx.execute("DELETE FROM leases WHERE run_id=?1", [&run.id])
            .map_err(sql)?;
        tx.execute("DELETE FROM native_inbox WHERE run_id=?1", [&run.id])
            .map_err(sql)?;
    }
    let event = WorkflowEvent {
        run_id: run.id.clone(),
        seq: run.revision,
        revision: run.revision,
        kind: kind.into(),
        at: now,
        details: Some(details),
    };
    tx.execute(
        "INSERT INTO events(run_id,seq,body) VALUES(?1,?2,?3)",
        params![run.id, integer(event.seq)?, encode(&event)?],
    )
    .map_err(sql)?;
    Ok(())
}
