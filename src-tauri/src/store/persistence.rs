use std::path::Path;
use std::sync::Arc;

use super::{write_json_atomic, SessionsFile, SESSIONS_FILE};

/// The last successfully saved snapshot also makes arbitrary mutation closures
/// safe to deduplicate. No guessed dirty flags or lossy content fingerprints.
pub(super) struct Persistence {
    saved: Option<Arc<SessionsFile>>,
    pub(super) active_sidecar_needs_refresh: bool,
    #[cfg(test)]
    pub(super) writes: usize,
    #[cfg(test)]
    pub(super) before_write: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Persistence {
    pub(super) fn new(dir: &Path, sessions: &SessionsFile) -> Self {
        Self {
            saved: dir.join(SESSIONS_FILE).is_file().then(|| Arc::new(sessions.clone())),
            active_sidecar_needs_refresh: false,
            #[cfg(test)]
            writes: 0,
            #[cfg(test)]
            before_write: None,
        }
    }

    pub(super) fn prepare(&self, sessions: &SessionsFile) -> Option<Arc<SessionsFile>> {
        if self.saved.as_ref().is_some_and(|saved| {
            // Active selection has its own small, atomically written sidecar.
            saved.sessions == sessions.sessions
                && saved.deleted_sessions == sessions.deleted_sessions
                && saved.recycle_versions == sessions.recycle_versions
        }) {
            None
        } else {
            Some(Arc::new(sessions.clone()))
        }
    }

    pub(super) fn save(&mut self, dir: &Path, snapshot: Arc<SessionsFile>) -> Result<(), String> {
        #[cfg(test)]
        if let Some(hook) = &self.before_write { hook(); }
        write_json_atomic(&dir.join(SESSIONS_FILE), snapshot.as_ref())?;
        self.saved = Some(snapshot);
        #[cfg(test)]
        { self.writes += 1; }
        Ok(())
    }

    pub(super) fn invalidate(&mut self) { self.saved = None; }
}
