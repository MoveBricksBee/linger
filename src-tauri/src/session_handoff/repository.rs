use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::types::*;

const APP_ID: i64 = 0x4c534831; // "LSH1"
const SCHEMA_VERSION: i64 = 1;

pub struct Repository {
    db: Connection,
}

fn sql_err(err: rusqlite::Error) -> String {
    format!("handoff_storage: {err}")
}

fn encode<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| format!("handoff_encode: {e}"))
}

fn decode<T: serde::de::DeserializeOwned>(raw: String) -> Result<T> {
    serde_json::from_str(&raw).map_err(|e| format!("handoff_decode: {e}"))
}

impl Repository {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("handoff_mkdir: {e}"))?;
        }
        let mut db = Connection::open(path).map_err(sql_err)?;
        db.busy_timeout(Duration::from_secs(5)).map_err(sql_err)?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(sql_err)?;

        let version: i64 = db
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(sql_err)?;
        if version == 0 {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sql_err)?;
            tx.execute_batch(&format!(
                "PRAGMA application_id = {APP_ID};
                 CREATE TABLE IF NOT EXISTS handoffs (
                     id TEXT PRIMARY KEY,
                     operation_id TEXT UNIQUE NOT NULL,
                     source_id TEXT NOT NULL,
                     target_id TEXT NOT NULL,
                     phase TEXT NOT NULL,
                     revision INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL,
                     body TEXT NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS idx_handoffs_source ON handoffs(source_id, updated_at DESC);
                 CREATE INDEX IF NOT EXISTS idx_handoffs_target ON handoffs(target_id, updated_at DESC);
                 CREATE INDEX IF NOT EXISTS idx_handoffs_phase ON handoffs(phase, updated_at DESC);
                 CREATE TABLE IF NOT EXISTS operations (
                     operation_id TEXT PRIMARY KEY,
                     handoff_id TEXT NOT NULL,
                     kind TEXT NOT NULL,
                     created_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS events (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     handoff_id TEXT NOT NULL,
                     kind TEXT NOT NULL,
                     detail TEXT NOT NULL,
                     created_at INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS idx_events_handoff ON events(handoff_id, id DESC);
                 PRAGMA user_version = {SCHEMA_VERSION};"
            ))
            .map_err(sql_err)?;
            tx.commit().map_err(sql_err)?;
        }
        Ok(Self { db })
    }

    fn ensure_available(tx: &rusqlite::Transaction<'_>, record: &HandoffRecord) -> Result<()> {
        // A preflight outside this transaction cannot reserve either endpoint
        // against concurrently started transfers with different operation IDs.
        let occupied: bool = tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM handoffs
                WHERE phase NOT IN ('completed', 'failed', 'cancelled')
                  AND (source_id = ?1 OR target_id = ?1
                       OR (?2 <> '' AND (source_id = ?2 OR target_id = ?2)))
            )",
            params![record.source_id, record.target_id],
            |row| row.get(0),
        ).map_err(sql_err)?;
        if occupied {
            return Err("源或目标会话已有进行中的转移任务".into());
        }
        Ok(())
    }

    pub fn create_idempotent(
        &mut self,
        record: &HandoffRecord,
        event_detail: &str,
    ) -> Result<(HandoffRecord, bool)> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_err)?;
        if let Some(existing_raw) = tx
            .query_row(
                "SELECT body FROM handoffs WHERE operation_id = ?1",
                [&record.operation_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_err)?
        {
            let existing: HandoffRecord = decode(existing_raw)?;
            return Ok((existing, false));
        }
        Self::ensure_available(&tx, record)?;
        let body = encode(record)?;
        tx.execute(
            "INSERT INTO handoffs (id, operation_id, source_id, target_id, phase, revision, updated_at, body)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                record.id,
                record.operation_id,
                record.source_id,
                record.target_id,
                record.phase.as_str(),
                record.revision as i64,
                record.updated_at,
                body
            ],
        )
        .map_err(sql_err)?;
        tx.execute(
            "INSERT INTO operations (operation_id, handoff_id, kind, created_at)
             VALUES (?1, ?2, 'start', ?3)",
            params![record.operation_id, record.id, record.created_at],
        )
        .map_err(sql_err)?;
        tx.execute(
            "INSERT INTO events (handoff_id, kind, detail, created_at)
             VALUES (?1, 'created', ?2, ?3)",
            params![record.id, event_detail, record.created_at],
        )
        .map_err(sql_err)?;
        tx.commit().map_err(sql_err)?;
        Ok((record.clone(), true))
    }

    pub fn get(&self, id: &str) -> Result<Option<HandoffRecord>> {
        self.db
            .query_row("SELECT body FROM handoffs WHERE id = ?1", [id], |row| {
                row.get::<_, String>(0)
            })
            .optional()
            .map_err(sql_err)?
            .map(decode)
            .transpose()
    }

    pub fn get_by_operation(&self, operation_id: &str) -> Result<Option<HandoffRecord>> {
        let handoff_id: Option<String> = self
            .db
            .query_row(
                "SELECT handoff_id FROM operations WHERE operation_id = ?1",
                [operation_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_err)?;
        match handoff_id {
            Some(id) => self.get(&id),
            None => Ok(None),
        }
    }

    pub fn replay_action(
        &self, operation_id: &str, handoff_id: &str, kind: &str,
    ) -> Result<Option<HandoffRecord>> {
        let seen: Option<(String, String)> = self.db.query_row(
            "SELECT handoff_id, kind FROM operations WHERE operation_id = ?1",
            [operation_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(sql_err)?;
        match seen {
            None => Ok(None),
            Some((id, action)) if id == handoff_id && action == kind => self.get(handoff_id),
            Some(_) => Err("handoff_operation_conflict".into()),
        }
    }

    pub fn list(&self, session_filter: Option<&str>, limit: usize) -> Result<Vec<HandoffRecord>> {
        let limit = limit.clamp(1, 200) as i64;
        let session = session_filter.filter(|s| !s.trim().is_empty());
        // The history limit must not hide work that still reserves a session.
        // Apply both filters in one snapshot, including for the phone's poll.
        let mut stmt = self.db.prepare(
            "WITH recent AS (
                 SELECT body, updated_at, id FROM handoffs
                 WHERE phase IN ('completed', 'failed', 'cancelled')
                   AND (?1 IS NULL OR source_id = ?1 OR target_id = ?1)
                 ORDER BY updated_at DESC, id DESC LIMIT ?2
             )
             SELECT body FROM (
                 SELECT body, updated_at, id, 0 AS history FROM handoffs
                 WHERE phase NOT IN ('completed', 'failed', 'cancelled')
                   AND (?1 IS NULL OR source_id = ?1 OR target_id = ?1)
                 UNION ALL
                 SELECT body, updated_at, id, 1 AS history FROM recent
             ) ORDER BY history, updated_at DESC, id DESC",
        ).map_err(sql_err)?;
        let rows = stmt.query_map(params![session, limit], |row| row.get::<_, String>(0))
            .map_err(sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(decode(row.map_err(sql_err)?)?);
        }
        Ok(out)
    }

    pub fn list_active(&self) -> Result<Vec<HandoffRecord>> {
        let mut stmt = self
            .db
            .prepare(
                "SELECT body FROM handoffs
                 WHERE phase NOT IN ('completed', 'failed', 'cancelled')
                 ORDER BY updated_at ASC",
            )
            .map_err(sql_err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(decode(row.map_err(sql_err)?)?);
        }
        Ok(out)
    }

    pub fn active_session_ids(&self) -> Result<HashSet<String>> {
        let mut out = HashSet::new();
        for item in self.list_active()? {
            if !item.source_id.trim().is_empty() {
                out.insert(item.source_id);
            }
            if !item.target_id.trim().is_empty() {
                out.insert(item.target_id);
            }
        }
        Ok(out)
    }

    pub fn update(
        &mut self,
        expected_revision: u64,
        next: &mut HandoffRecord,
        event_kind: Option<&str>,
        event_detail: &str,
    ) -> Result<HandoffRecord> {
        let now = crate::store::now_ms();
        next.revision = expected_revision.saturating_add(1);
        next.updated_at = now;
        if next.phase.is_terminal() {
            if next.completed_at.is_none() {
                next.completed_at = Some(now);
            }
        } else {
            next.completed_at = None;
        }
        let body = encode(next)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_err)?;
        let changed = tx
            .execute(
                "UPDATE handoffs
                 SET target_id = ?3, phase = ?4, revision = ?5, updated_at = ?6, body = ?7
                 WHERE id = ?1 AND revision = ?2",
                params![
                    next.id,
                    expected_revision as i64,
                    next.target_id,
                    next.phase.as_str(),
                    next.revision as i64,
                    next.updated_at,
                    body
                ],
            )
            .map_err(sql_err)?;
        if changed == 0 {
            return Err("handoff_revision_conflict".into());
        }
        if let Some(kind) = event_kind {
            let detail = if event_detail.is_empty() {
                next.status_message.as_str()
            } else {
                event_detail
            };
            tx.execute(
                "INSERT INTO events (handoff_id, kind, detail, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![next.id, kind, detail, now],
            )
            .map_err(sql_err)?;
        }
        tx.commit().map_err(sql_err)?;
        Ok(next.clone())
    }

    pub fn apply_idempotent_action(
        &mut self,
        operation_id: Option<&str>,
        handoff_id: &str,
        kind: &str,
        expected_revision: Option<u64>,
        mutate: impl FnOnce(&mut HandoffRecord) -> Result<String>,
    ) -> Result<(HandoffRecord, bool)> {
        let now = crate::store::now_ms();
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_err)?;
        if let Some(op_id) = operation_id.map(str::trim).filter(|s| !s.is_empty()) {
            let seen: Option<(String, String)> = tx
                .query_row(
                    "SELECT handoff_id, kind FROM operations WHERE operation_id = ?1",
                    [op_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(sql_err)?;
            if let Some((existing_handoff_id, previous_kind)) = seen {
                if existing_handoff_id != handoff_id || previous_kind != kind {
                    return Err("handoff_operation_conflict".into());
                }
                let raw: String = tx
                    .query_row(
                        "SELECT body FROM handoffs WHERE id = ?1",
                        [&existing_handoff_id],
                        |row| row.get(0),
                    )
                    .map_err(sql_err)?;
                return Ok((decode(raw)?, false));
            }
        }
        let raw: String = tx
            .query_row(
                "SELECT body FROM handoffs WHERE id = ?1",
                [handoff_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_err)?
            .ok_or_else(|| "找不到对应的会话转移记录".to_string())?;
        let mut record: HandoffRecord = decode(raw)?;
        if let Some(expected) = expected_revision {
            // A busy platform round-trip commits "sending" then "waiting".
            // Cancel may span these pairs only within the same unsent part.
            let same_wait = kind == "cancel" && record.is_queued()
                && record.waiting_since_revision.is_some_and(|start| start <= expected)
                && expected < record.revision && (record.revision - expected) % 2 == 0;
            if record.revision != expected && !same_wait {
                return Err("handoff_revision_conflict".into());
            }
        }
        let prev_rev = record.revision;
        let was_terminal = record.phase.is_terminal();
        let detail = mutate(&mut record)?;
        if was_terminal && record.phase.is_active() {
            Self::ensure_available(&tx, &record)?;
        }
        record.revision = prev_rev.saturating_add(1);
        record.updated_at = now;
        if record.phase.is_terminal() {
            if record.completed_at.is_none() {
                record.completed_at = Some(now);
            }
        } else {
            record.completed_at = None;
        }
        let body = encode(&record)?;
        tx.execute(
            "UPDATE handoffs SET target_id = ?3, phase = ?4, revision = ?5, updated_at = ?6, body = ?7
             WHERE id = ?1 AND revision = ?2",
            params![
                record.id,
                prev_rev as i64,
                record.target_id,
                record.phase.as_str(),
                record.revision as i64,
                record.updated_at,
                body
            ],
        )
        .map_err(sql_err)?;
        if let Some(op_id) = operation_id.map(str::trim).filter(|s| !s.is_empty()) {
            tx.execute(
                "INSERT INTO operations (operation_id, handoff_id, kind, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![op_id, record.id, kind, now],
            )
            .map_err(sql_err)?;
        }
        tx.execute(
            "INSERT INTO events (handoff_id, kind, detail, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![record.id, kind, detail, now],
        )
        .map_err(sql_err)?;
        tx.commit().map_err(sql_err)?;
        Ok((record, true))
    }

    pub fn events(&self, handoff_id: &str, limit: usize) -> Result<Vec<HandoffEvent>> {
        let limit = limit.clamp(1, 200) as i64;
        let mut stmt = self
            .db
            .prepare(
                "SELECT id, handoff_id, kind, detail, created_at
                 FROM events
                 WHERE handoff_id = ?1
                 ORDER BY id DESC
                 LIMIT ?2",
            )
            .map_err(sql_err)?;
        let rows = stmt
            .query_map(params![handoff_id, limit], |row| {
                Ok(HandoffEvent {
                    id: row.get(0)?,
                    handoff_id: row.get(1)?,
                    kind: row.get(2)?,
                    detail: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })
            .map_err(sql_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(sql_err)?);
        }
        out.reverse();
        Ok(out)
    }
}
