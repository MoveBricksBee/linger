use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    bump_active_revision, now_ms, write_active_sidecar, DeletedSession, Session, SessionsFile,
    Settings, Store,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecycleVersion {
    generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bot_account_id: Option<String>,
}

impl SessionsFile {
    pub(crate) fn recycle_generation(&self, id: &str) -> u64 {
        self.recycle_versions
            .get(id)
            .map_or(0, |version| version.generation)
    }

    pub(crate) fn visible_recycle_versions(&self, account: Option<&str>) -> BTreeMap<&str, u64> {
        self.recycle_versions
            .iter()
            .filter_map(|(id, version)| {
                version
                    .visible(account)
                    .then_some((id.as_str(), version.generation))
            })
            .collect()
    }

    pub(crate) fn previously_visible(&self, id: &str, account: Option<&str>) -> bool {
        self.recycle_versions
            .get(id)
            .is_none_or(|version| version.visible(account))
            && self
                .deleted_sessions
                .iter()
                .find(|row| row.session.id == id)
                .is_none_or(|row| crate::session_list::visible(&row.session, account))
    }

    pub(super) fn backfill_recycle_versions(&mut self) {
        // The generation survives recovery and trash pruning. Legacy entries
        // still in the trash also invalidate queues saved before this upgrade.
        for entry in &self.deleted_sessions {
            self.recycle_versions
                .entry(entry.session.id.clone())
                .or_insert_with(|| RecycleVersion::new(&entry.session, 1));
        }
    }
}

impl RecycleVersion {
    fn visible(&self, account: Option<&str>) -> bool {
        self.bot_account_id
            .as_deref()
            .is_none_or(|owner| Some(owner) == account)
    }

    fn new(session: &Session, generation: u64) -> Self {
        Self {
            generation,
            bot_account_id: (session.client_engine() == "grok-bot")
                .then(|| crate::platforms::grok_bot::session_bot_account_id(session))
                .flatten()
                .map(str::to_owned),
        }
    }
}

fn clean_automation(settings: &mut Settings, id: &str) {
    settings.busy_auto.forget(id);
    if let Some(entry) = settings
        .auto_reply_sessions
        .get_mut(id)
        .filter(|entry| entry.is_object())
    {
        entry["enabled"] = Value::Bool(false);
    }
}

pub(super) fn apply_recycle_versions(settings: &mut Settings, sessions: &SessionsFile) {
    for (id, version) in &sessions.recycle_versions {
        if settings.session_automation_versions.get(id) != Some(&version.generation) {
            clean_automation(settings, id);
            settings
                .session_automation_versions
                .insert(id.clone(), version.generation);
        }
    }
}

pub(super) fn preserve_current_automation(
    settings: &mut Settings,
    current: &Settings,
    sessions: &SessionsFile,
) {
    let live: BTreeSet<_> = sessions
        .sessions
        .iter()
        .map(|row| row.id.as_str())
        .collect();
    if sessions.recycle_versions.iter().any(|(id, version)| {
        settings.session_automation_versions.get(id) != Some(&version.generation)
    }) {
        settings.busy_auto = current.busy_auto.clone();
    }
    for (id, version) in &sessions.recycle_versions {
        let stale = settings.session_automation_versions.get(id) != Some(&version.generation);
        let in_trash = !live.contains(id.as_str());
        if stale || in_trash {
            // A full settings save from an old desktop frame must not revive
            // a cancelled rule or replace an explicit post-recovery setting.
            match current.auto_reply_sessions.get(id) {
                Some(entry) => {
                    settings
                        .auto_reply_sessions
                        .insert(id.clone(), entry.clone());
                }
                None => {
                    settings.auto_reply_sessions.remove(id);
                }
            }
        }
        if in_trash {
            clean_automation(settings, id);
        }
    }
    settings
        .session_automation_versions
        .clone_from(&current.session_automation_versions);
}

#[derive(Default)]
pub(super) struct Activity {
    recycling: bool,
    writers: usize,
}

pub(crate) struct SessionActivity<'a> {
    store: &'a Store,
    ids: Vec<String>,
    recycling: bool,
}

impl Drop for SessionActivity<'_> {
    fn drop(&mut self) {
        let mut active = self
            .store
            .session_activity
            .lock()
            .expect("session activity lock");
        for id in &self.ids {
            let Some(entry) = active.get_mut(id) else {
                continue;
            };
            if self.recycling {
                entry.recycling = false;
            } else {
                entry.writers -= 1;
            }
            if !entry.recycling && entry.writers == 0 {
                active.remove(id);
            }
        }
    }
}

impl Store {
    pub(crate) fn session_recycling(&self, id: &str) -> bool {
        self.session_activity
            .lock()
            .expect("session activity lock")
            .get(id)
            .is_some_and(|entry| entry.recycling)
    }

    pub(crate) fn session_change_busy(&self, id: &str) -> bool {
        self.session_activity
            .lock()
            .expect("session activity lock")
            .contains_key(id)
    }

    pub(crate) fn guard_recycling(&self, id: &str) -> Result<(), String> {
        if self.session_recycling(id) {
            return Err("session_recycling: 会话正在移入回收站".into());
        }
        Ok(())
    }

    pub(crate) fn reserve_recycling(
        &self,
        ids: Vec<String>,
    ) -> Result<SessionActivity<'_>, String> {
        let mut active = self.session_activity.lock().map_err(|e| e.to_string())?;
        if ids.iter().any(|id| active.contains_key(id)) {
            return Err("会话正在投递或回收，请等当前操作结束后重试".into());
        }
        for id in &ids {
            active.insert(
                id.clone(),
                Activity {
                    recycling: true,
                    writers: 0,
                },
            );
        }
        Ok(SessionActivity {
            store: self,
            ids,
            recycling: true,
        })
    }

    pub(super) fn reserve_identity_change(
        &self,
        from: &str,
        to: &str,
    ) -> Result<SessionActivity<'_>, String> {
        let mut active = self.session_activity.lock().map_err(|e| e.to_string())?;
        let ids = BTreeSet::from([from, to])
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if ids
            .iter()
            .any(|id| active.get(id).is_some_and(|entry| entry.recycling))
        {
            return Err("session_recycling: 会话正在移入回收站".into());
        }
        for id in &ids {
            active.entry(id.clone()).or_default().writers += 1;
        }
        Ok(SessionActivity {
            store: self,
            ids,
            recycling: false,
        })
    }

    pub(crate) fn reserve_reply(
        &self,
        id: &str,
        expected: Option<u64>,
    ) -> Result<SessionActivity<'_>, String> {
        let mut active = self.session_activity.lock().map_err(|e| e.to_string())?;
        if active.get(id).is_some_and(|entry| entry.recycling) {
            return Err("session_recycling: 会话正在移入回收站".into());
        }
        self.read(|data| {
            let generation = data.sessions.recycle_generation(id);
            if expected.is_some_and(|value| value != generation)
                || (generation != 0 && !data.sessions.sessions.iter().any(|row| row.id == id))
            {
                Err("session_recycled: 该条待发消息已随原会话回收".to_owned())
            } else {
                Ok(())
            }
        })?;
        active.entry(id.to_owned()).or_default().writers += 1;
        Ok(SessionActivity {
            store: self,
            ids: vec![id.to_owned()],
            recycling: false,
        })
    }

    pub(super) fn commit_recycle(&self, ids: &[String]) -> Result<Vec<String>, String> {
        let mut persistence = self.persistence.lock().map_err(|e| e.to_string())?;
        let data = self.data.lock().map_err(|e| e.to_string())?;
        let mut staged = data.sessions.clone();
        let staged_before = staged.active_session_id.clone();
        let at = now_ms();
        let deleted = recycle_rows(&mut staged, &data.settings, ids, at);
        if deleted.is_empty() {
            return Ok(deleted);
        }
        bump_active_revision(&mut staged, staged_before.as_deref());
        drop(data);
        // Save first. A failed write must not publish queue invalidations or
        // expose an in-memory trash record that disappears on restart.
        persistence.save(&self.dir, Arc::new(staged))?;
        let mut data = self.data.lock().map_err(|e| e.to_string())?;
        let before = data.sessions.active_session_id.clone();
        let super::StoreData {
            sessions, settings, ..
        } = &mut *data;
        recycle_rows(sessions, settings, ids, at);
        // sessions.json is authoritative for this reset, even if the process
        // exits before the next successful settings.json write.
        apply_recycle_versions(settings, sessions);
        bump_active_revision(&mut data.sessions, before.as_deref());
        if before != data.sessions.active_session_id {
            if let Err(error) =
                write_active_sidecar(&self.dir, data.sessions.active_session_id.as_deref(), data.sessions.active_revision)
            {
                eprintln!("[store] recycle active sidecar: {error}");
            }
        }
        Ok(deleted)
    }
}

fn recycle_rows(
    sessions: &mut SessionsFile,
    settings: &Settings,
    ids: &[String],
    at: i64,
) -> Vec<String> {
    let closed_client = sessions
        .sessions
        .iter()
        .find(|row| Some(&row.id) == sessions.active_session_id.as_ref() && ids.contains(&row.id))
        .map(Session::client_engine);
    let mut deleted = Vec::new();
    for id in ids {
        let Some(index) = sessions.sessions.iter().position(|row| row.id == *id) else {
            continue;
        };
        let mut session = sessions.sessions.remove(index);
        if crate::session_list::auto_reply(settings, id, at).1 {
            session
                .extra
                .insert("sessionFixedReplyUsed".into(), Value::Bool(true));
        }
        for key in std::iter::once(id.as_str()).chain(crate::session_list::aliases(&session)) {
            if key != id && sessions.sessions.iter().any(|row| row.id == key) {
                continue;
            }
            let generation = sessions.recycle_generation(key).saturating_add(1);
            sessions
                .recycle_versions
                .insert(key.to_owned(), RecycleVersion::new(&session, generation));
        }
        sessions.deleted_sessions.insert(
            0,
            DeletedSession {
                session,
                deleted_at: at,
            },
        );
        deleted.push(id.clone());
    }
    if let Some(client) = closed_client {
        sessions.active_session_id = sessions
            .sessions
            .iter()
            .find(|row| row.client_engine() == client)
            .map(|row| row.id.clone());
    }
    let limit = settings.deleted_sessions_limit as usize;
    if limit > 0 {
        sessions.deleted_sessions.truncate(limit);
    }
    deleted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{gen_id, SESSIONS_FILE, SETTINGS_FILE};
    use serde_json::json;
    use std::fs;

    #[test]
    fn mixed_session_list_recycle_fences_stale_settings_and_queues_across_restart() {
        let dir = std::env::temp_dir().join(gen_id("linger-recycle-restart-"));
        let id = "chatgpt-recycle";
        let store = Store::load(dir.clone());
        store.op_upsert_empty_session(id).unwrap();
        store
            .mutate_settings(|settings| {
                settings
                    .auto_reply_sessions
                    .insert(id.into(), json!({"enabled": true, "usedCount": 2}));
                settings.busy_auto.sessions.insert(
                    id.into(),
                    crate::busy_auto::SessionBusy {
                        enabled: true,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        let stale_settings = store.read(|data| data.settings.clone());
        // Recycle commits while settings are unavailable during account cutover.
        store.account_transition(true);
        assert!(store.op_delete_session(id).unwrap());
        assert!(store.reserve_reply(id, Some(0)).is_err());
        let disk: Settings =
            serde_json::from_slice(&fs::read(dir.join(SETTINGS_FILE)).unwrap()).unwrap();
        assert_eq!(disk.auto_reply_sessions[id]["enabled"], true);
        drop(store);

        let store = Store::load(dir.clone());
        assert!(store.op_restore_session_exact(id).unwrap());
        assert!(store.reserve_reply(id, Some(0)).is_err());
        assert!(store.reserve_reply(id, Some(1)).is_ok());
        store.op_update_settings(stale_settings.clone()).unwrap();
        store.read(|data| {
            assert_eq!(data.settings.auto_reply_sessions[id]["enabled"], false);
            assert!(!data.settings.busy_auto.sessions.contains_key(id));
            assert_eq!(
                data.sessions.sessions[0].extra["sessionFixedReplyUsed"],
                true
            );
        });
        let mut fresh = store.read(|data| data.settings.clone());
        fresh.auto_reply_sessions[id] = json!({"enabled": true, "usedCount": 0});
        store.op_update_settings(fresh).unwrap();
        store.op_update_settings(stale_settings).unwrap();
        assert_eq!(
            store.read(|data| data.settings.auto_reply_sessions[id]["usedCount"].clone()),
            0
        );

        assert!(store.op_delete_session(id).unwrap());
        store.op_clear_deleted().unwrap();
        store.op_upsert_empty_session(id).unwrap();
        drop(store);
        let store = Store::load(dir.clone());
        assert!(store.reserve_reply(id, Some(1)).is_err());
        assert!(store.reserve_reply(id, Some(2)).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn mixed_session_list_failed_recycle_write_does_not_change_effective_state() {
        let dir = std::env::temp_dir().join(gen_id("linger-recycle-failure-"));
        let id = "session";
        let store = Store::load(dir.clone());
        store.op_upsert_empty_session(id).unwrap();
        store
            .mutate_settings(|settings| {
                settings
                    .auto_reply_sessions
                    .insert(id.into(), json!({"enabled": true}));
            })
            .unwrap();
        let blocked_path = dir.join(SESSIONS_FILE).with_extension("json.tmp");
        fs::create_dir(&blocked_path).unwrap();
        assert!(store.op_delete_session(id).is_err());
        store.read(|data| {
            assert!(data.sessions.deleted_sessions.is_empty());
            assert_eq!(data.sessions.recycle_generation(id), 0);
            assert_eq!(data.settings.auto_reply_sessions[id]["enabled"], true);
        });
        fs::remove_dir(&blocked_path).unwrap();
        assert!(store.op_delete_session(id).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }
}
