//! Bounded, session-scoped cancellation and immutable directory snapshots.
use super::*;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

const TTL: Duration = Duration::from_secs(60);
type Key = (PathBuf, String, String);
struct Job {
    flag: Arc<AtomicBool>,
    started: Instant,
    active: bool,
}
struct Snapshot {
    rows: Vec<Resource>,
    created: Instant,
}
#[derive(Default)]
struct State {
    jobs: BTreeMap<Key, Job>,
    snapshots: BTreeMap<Key, Snapshot>,
}
fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}
fn store_key(store: &Store) -> PathBuf {
    fs::canonicalize(store.dir()).unwrap_or_else(|_| store.dir().to_path_buf())
}
fn job_key(store: &Store, ctx: &Context, id: &str) -> Key {
    (store_key(store), ctx.session_id.clone(), id.into())
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn prune(state: &mut State) {
    state
        .jobs
        .retain(|_, job| job.active || job.started.elapsed() < TTL);
    state
        .snapshots
        .retain(|_, snapshot| snapshot.created.elapsed() < TTL);
}
pub(super) struct Lease {
    key: Key,
    pub flag: Arc<AtomicBool>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut state) = state().lock() {
            if let Some(job) = state.jobs.get_mut(&self.key) {
                job.active = false;
            }
        }
    }
}
pub(super) fn begin(store: &Store, ctx: &Context, id: &str) -> Result<Lease, String> {
    let id = if id.is_empty() {
        crate::store::gen_id("scan-")
    } else {
        id.to_string()
    };
    if !valid_id(&id) {
        return Err("目录请求标识无效".into());
    }
    let key = job_key(store, ctx, &id);
    let mut state = state().lock().map_err(|_| "目录扫描状态不可用")?;
    prune(&mut state);
    if let Some(job) = state.jobs.get(&key) {
        return Err(if job.flag.load(Ordering::Relaxed) {
            "目录扫描已取消"
        } else {
            "目录请求标识已使用，请刷新重试"
        }
        .into());
    }
    if state.jobs.values().filter(|job| job.active).count() >= 8 {
        return Err("正在读取的目录较多，请稍后刷新".into());
    }
    if state.jobs.len() >= 256 {
        if let Some(old) = state
            .jobs
            .iter()
            .filter(|(_, job)| !job.active)
            .min_by_key(|(_, job)| job.started)
            .map(|(key, _)| key.clone())
        {
            state.jobs.remove(&old);
        }
    }
    let flag = Arc::new(AtomicBool::new(false));
    state.jobs.insert(
        key.clone(),
        Job {
            flag: flag.clone(),
            started: Instant::now(),
            active: true,
        },
    );
    Ok(Lease { key, flag })
}
pub(super) fn cancel(store: &Store, ctx: &Context, id: &str) -> Result<Value, String> {
    if !valid_id(id) {
        return Err("目录请求标识无效".into());
    }
    let key = job_key(store, ctx, id);
    let mut state = state().lock().map_err(|_| "目录扫描状态不可用")?;
    prune(&mut state);
    if let Some(job) = state.jobs.get_mut(&key) {
        job.flag.store(true, Ordering::Relaxed);
    } else if state.jobs.len() < 256 {
        // Remember a cancellation that overtook registration on another connection.
        state.jobs.insert(
            key,
            Job {
                flag: Arc::new(AtomicBool::new(true)),
                started: Instant::now(),
                active: false,
            },
        );
    } else {
        return Err("目录请求较多，请稍后重试取消".into());
    }
    Ok(json!({"ok":true,"requestId":id,"cancelled":true}))
}
pub(super) fn remember(store: &Store, ctx: &Context, revision: &str, rows: &[Resource]) {
    if let Ok(mut state) = state().lock() {
        prune(&mut state);
        while state.snapshots.len() >= 16 {
            let old = state
                .snapshots
                .iter()
                .min_by_key(|(_, snapshot)| snapshot.created)
                .map(|(key, _)| key.clone());
            if let Some(old) = old {
                state.snapshots.remove(&old);
            }
        }
        state.snapshots.insert(
            (store_key(store), ctx.context_id.clone(), revision.into()),
            Snapshot {
                rows: rows.to_vec(),
                created: Instant::now(),
            },
        );
    }
}
pub(super) fn snapshot(
    store: &Store,
    ctx: &Context,
    revision: &str,
) -> Result<Vec<Resource>, String> {
    let mut state = state().lock().map_err(|_| "目录快照不可用")?;
    prune(&mut state);
    state
        .snapshots
        .get(&(store_key(store), ctx.context_id.clone(), revision.into()))
        .map(|snapshot| snapshot.rows.clone())
        .ok_or_else(|| "目录快照已过期，请刷新后查看原文".into())
}
