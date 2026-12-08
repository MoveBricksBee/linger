//! 手机详情副标题用的当前分支。只读工作区 `.git/HEAD`，不写进会话。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use crate::store::now_ms;

const TTL: Duration = Duration::from_secs(3);
const MAX_BRANCH_CHARS: usize = 240;
const MAX_LOOKUP_PATHS: usize = 512;

struct Slot {
    branch: Option<String>,
    at: i64,
}

static CACHE: Mutex<Option<HashMap<String, Slot>>> = Mutex::new(None);

/// 给新建会话的项目列表用。键是归一后的路径，没有本地分支的路径不出现。
pub fn branches_for(paths: &[String]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for path in paths.iter().take(MAX_LOOKUP_PATHS) {
        let Some(branch) = cached_branch(path) else {
            continue;
        };
        out.insert(cache_key(path), branch);
    }
    out
}

/// 同一路径 3 秒内不重复读盘。检出一切换，下一次状态帧就会跟上。
pub fn cached_branch(workspace: &str) -> Option<String> {
    let key = cache_key(workspace);
    if key.is_empty() {
        return None;
    }
    let now = now_ms();
    if let Some(hit) = cache_get(&key, now) {
        return hit;
    }
    let branch = read_head_branch(workspace);
    cache_put(key, branch.clone(), now);
    branch
}

fn cache_key(workspace: &str) -> String {
    workspace
        .trim()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

fn cache_get(key: &str, now: i64) -> Option<Option<String>> {
    let guard = CACHE.lock().ok()?;
    let map = guard.as_ref()?;
    let slot = map.get(key)?;
    if now.saturating_sub(slot.at) > TTL.as_millis() as i64 {
        return None;
    }
    Some(slot.branch.clone())
}

fn cache_put(key: String, branch: Option<String>, now: i64) {
    let Ok(mut guard) = CACHE.lock() else {
        return;
    };
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() > 128 {
        map.retain(|_, slot| now.saturating_sub(slot.at) <= TTL.as_millis() as i64);
    }
    map.insert(key, Slot { branch, at: now });
}

/// 读检出的当前分支。普通仓库读 `.git/HEAD`，工作区读 `gitdir:` 指到的 HEAD。
/// 分离头指针给出前 7 位。不是本地分支就没有名字。
pub fn read_head_branch(workspace: &str) -> Option<String> {
    let root = workspace_path(workspace)?;
    let head = head_file(&root)?;
    let text = fs::read_to_string(&head).ok()?;
    parse_head(&text)
}

fn workspace_path(workspace: &str) -> Option<PathBuf> {
    let text = workspace
        .trim()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    let text = text.trim_end_matches('/');
    if text.is_empty() {
        return None;
    }
    Some(PathBuf::from(text))
}

fn head_file(root: &Path) -> Option<PathBuf> {
    let git = root.join(".git");
    if git.is_dir() {
        return Some(git.join("HEAD"));
    }
    if !git.is_file() {
        return None;
    }
    let text = fs::read_to_string(&git).ok()?;
    let gitdir = text.trim().strip_prefix("gitdir:")?.trim();
    if gitdir.is_empty() || gitdir.contains(['\n', '\r', '\0']) {
        return None;
    }
    let dir = Path::new(gitdir);
    let resolved = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        root.join(dir)
    };
    Some(resolved.join("HEAD"))
}

fn parse_head(text: &str) -> Option<String> {
    let text = text.trim();
    if let Some(rest) = text.strip_prefix("ref:") {
        let rest = rest.trim();
        let branch = rest.strip_prefix("refs/heads/")?.trim();
        return clean_branch(branch);
    }
    if text.len() >= 7 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(text[..7].to_string());
    }
    None
}

fn clean_branch(branch: &str) -> Option<String> {
    if branch.is_empty()
        || branch.len() > MAX_BRANCH_CHARS
        || branch.chars().any(|c| c.is_control())
        || branch.contains('\\')
        || branch.starts_with('/')
        || branch == "."
        || branch == ".."
    {
        return None;
    }
    Some(branch.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "linger-git-branch-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_branch_ref_is_the_name_after_heads() {
        let dir = scratch("branch");
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join(".git").join("HEAD"), "ref: refs/heads/feat/phone-sub\n").unwrap();
        assert_eq!(
            read_head_branch(dir.to_str().unwrap()).as_deref(),
            Some("feat/phone-sub")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_detached_head_is_seven_hex_digits() {
        let dir = scratch("detach");
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(
            dir.join(".git").join("HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(
            read_head_branch(dir.to_str().unwrap()).as_deref(),
            Some("0123456")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_worktree_gitdir_file_is_followed() {
        let root = scratch("worktree");
        let main = root.join("main");
        let wt = root.join("wt");
        fs::create_dir_all(main.join(".git")).unwrap();
        fs::create_dir_all(&wt).unwrap();
        fs::write(
            main.join(".git").join("HEAD"),
            "ref: refs/heads/from-main\n",
        )
        .unwrap();
        fs::write(wt.join(".git"), "gitdir: ../main/.git\n").unwrap();
        assert_eq!(
            read_head_branch(wt.to_str().unwrap()).as_deref(),
            Some("from-main")
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_git_and_non_local_refs_have_no_branch() {
        let dir = scratch("none");
        assert_eq!(read_head_branch(dir.to_str().unwrap()), None);
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(
            dir.join(".git").join("HEAD"),
            "ref: refs/remotes/origin/main\n",
        )
        .unwrap();
        assert_eq!(read_head_branch(dir.to_str().unwrap()), None);
        fs::write(dir.join(".git").join("HEAD"), "ref: refs/heads/\n").unwrap();
        assert_eq!(read_head_branch(dir.to_str().unwrap()), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn branches_for_keys_the_normalized_path_and_skips_non_repos() {
        let dir = scratch("map");
        let bare = dir.join("bare");
        let repo = dir.join("repo");
        fs::create_dir_all(&bare).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let map = branches_for(&[
            bare.to_str().unwrap().to_string(),
            repo.to_str().unwrap().to_string(),
        ]);
        assert_eq!(map.len(), 1);
        assert_eq!(map.get(&cache_key(repo.to_str().unwrap())).map(String::as_str), Some("main"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn branches_for_includes_paths_past_the_old_sixty_four_cap() {
        let dir = scratch("many");
        let mut paths = Vec::new();
        for i in 0..65 {
            let repo = dir.join(format!("r{i:02}"));
            fs::create_dir_all(repo.join(".git")).unwrap();
            fs::write(repo.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
            paths.push(repo.to_str().unwrap().to_string());
        }
        let map = branches_for(&paths);
        assert_eq!(map.len(), 65);
        let last = paths.last().unwrap();
        assert_eq!(map.get(&cache_key(last)).map(String::as_str), Some("main"));
        let _ = fs::remove_dir_all(&dir);
    }
}
