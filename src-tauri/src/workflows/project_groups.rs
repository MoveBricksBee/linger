use std::{collections::BTreeMap, path::Path};

use serde::Serialize;

use crate::autochat::linger_bridge::normalize_group_key;

/// Only directories owned by this Linger installation have a display override.
/// The selected project is kept as entered. Session and client cwd stay intact.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProjectGroups {
    data_dirs: Vec<String>,
    projects: BTreeMap<String, String>,
}

impl ProjectGroups {
    pub(crate) fn new(data_dir: &Path) -> Self {
        let mut data_dirs = vec![normalize_group_key(&super::workspace::display_path(
            data_dir,
        ))];
        if let Ok(canonical) = data_dir.canonicalize() {
            let key = normalize_group_key(&super::workspace::display_path(&canonical));
            if key != data_dirs[0] {
                data_dirs.push(key);
                data_dirs.sort_by_key(|dir| std::cmp::Reverse(dir.len()));
            }
        }
        Self {
            data_dirs,
            projects: BTreeMap::new(),
        }
    }

    fn relative_path<'a>(&self, key: &'a str) -> Option<&'a str> {
        self.data_dirs
            .iter()
            .find_map(|dir| key.strip_prefix(dir)?.strip_prefix('/'))
    }

    pub(super) fn register(&mut self, checkout: &str, project: &str) {
        let key = normalize_group_key(checkout);
        let Some((owner, directory)) = self
            .relative_path(&key)
            .and_then(|rest| rest.strip_prefix("workflow-runs/"))
            .and_then(|rest| rest.split_once('/'))
        else {
            return;
        };
        if owner.starts_with("workspace-")
            && matches!(directory, "review" | "execute" | "repair")
            && !project.trim().is_empty()
        {
            self.projects
                .insert(owner.to_owned(), project.trim().to_owned());
        }
    }

    /// An empty override means the run has no known project.
    pub(crate) fn project_for(&self, path: &str) -> Option<&str> {
        let key = normalize_group_key(path);
        let relative = self.relative_path(&key)?;
        if relative == "workflow-text" {
            return Some("");
        }
        let owner = relative.strip_prefix("workflow-runs/")?.split('/').next()?;
        owner
            .starts_with("workspace-")
            .then(|| self.projects.get(owner).map_or("", String::as_str))
    }
}
