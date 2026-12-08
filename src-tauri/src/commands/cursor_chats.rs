//! Cursor 自带「Agent 对话记录」的列举、批量清理、导出，以及当前对话所用模型的读取。
//!
//! 布局是实测出来的（当前 Cursor 版本）：对话**不在**工作区库里。
//! `workspaceStorage/<id>/state.vscdb` 的 `cursorDiskKV` 是空的，所有 agent 对话都躺在
//! `globalStorage/state.vscdb`：
//!
//! - `composerHeaders(composerId, workspaceId, createdAt, lastUpdatedAt, …)` —— 一行一个对话，
//!   `workspaceId` 就是把对话归到工作区的那把钥匙；
//! - `cursorDiskKV(key, value)` —— 正文，按前缀分若干命名空间。
//!
//! `workspaceId` 有三种形态：`workspaceStorage/` 下的目录名（能顺着 `workspace.json`
//! 查到真实文件夹）、`empty-window`、以及无文件夹窗口的时间戳数字。后两种没有路径可显示，
//! 但记录照样占地方，所以一并列出来让用户能清。
//!
//! 入参与返回形状逐字取自反混淆前端（`.linger-reference/command-contracts.md`）：
//! `Workspace { id, label, workspacePath, recordCount, bytes }`、
//! `ClearResult { workspaceCount, deletedRecords, cursorRestarted, cursorRestartMessage }`。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rusqlite::{params_from_iter, Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Value};

use super::workspace::{file_uri_to_path, normalize_path, same_workspace};
use super::Payload;
use crate::store::{now_ms, Store};

/// 能按 composerId 归属、可以随对话一起删掉的键前缀。
///
/// **刻意不含** `agentKv:blob:<sha256>` 与 `composer.content.<sha256>`：这两个是内容寻址的
/// 共享块（本机上分别 242MB / 33MB，是数据库里的大头），同一个 blob 可能被多个对话引用。
/// 没有引用计数就按对话删，等于随机破坏别的对话。宁可留着也不能删错。
/// 一个对话的全部状态（含 `modelConfig`）都在这一行里。
const COMPOSER_DATA_PREFIX: &str = "composerData:";

/// 窗口默认模型。新 Cursor 把「跟默认走」的会话落成 `modelName: "default"`，
/// 真正的 Grok / 档位在这一行，不在 `composerData`。
const WINDOW_DEFAULT_MODEL_KEY: &str = "cursor/applicationOpenModelAppliedConfig";

const COMPOSER_KEY_PREFIXES: &[&str] = &[
    COMPOSER_DATA_PREFIX,
    "bubbleId:",
    "checkpointId:",
    "composerVirtualRowHeights:",
    "codeBlockPartialInlineDiffFates:",
    "ofsContent:",
];

/// 按 workspaceId（而不是 composerId）归属的键前缀。
const WORKSPACE_KEY_PREFIXES: &[&str] = &["inlineDiff:"];

/// 保留几份删除前的整库备份。
///
/// 一份就是一整个全局库（本机 300MB）。不清理的话，用户每点一次「清理」都先多占
/// 一份，点五次就是 1.5GB 永远躺在 AppData 里——而这个功能本身是来腾空间的。
const BACKUP_KEEP: usize = 1;
const BACKUP_SUFFIX: &str = ".linger-backup-";

/// 等 Cursor 放锁的时长。
///
/// SQLite 缺省 busy_timeout = 0：Cursor 正开着时它随手一次写入就让我们的事务当场拿到
/// `database is locked`，用户看到的是一句莫名其妙的报错。给几秒的重试窗口，绝大多数
/// 争用都能等过去。
const BUSY_TIMEOUT_MS: u32 = 5_000;

pub(super) fn cursor_user_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        return std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Cursor")
                .join("User")
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|base| base.join("Cursor").join("User"))
    }
}

pub(crate) fn global_db_path() -> Result<PathBuf, String> {
    let path = cursor_user_dir()
        .ok_or_else(|| {
            #[cfg(target_os = "macos")]
            {
                return "无法定位 Cursor 用户目录（HOME 未设置）".to_string();
            }
            #[cfg(not(target_os = "macos"))]
            {
                "无法定位 Cursor 用户目录（APPDATA 未设置）".to_string()
            }
        })?
        .join("globalStorage")
        .join("state.vscdb");
    if !path.is_file() {
        return Err(format!("找不到 Cursor 全局库: {}", path.display()));
    }
    Ok(path)
}

/// 只读打开。`SQLITE_OPEN_READ_ONLY` 保证列举永远不可能改到 Cursor 的库，
/// 即便 Cursor 正开着也只是读。
fn open_read_only(path: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("打开 {} 失败: {e}", path.display()))
}

fn open_read_write(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open(path).map_err(|e| format!("打开 {} 失败: {e}", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_millis(BUSY_TIMEOUT_MS as u64))
        .map_err(|e| format!("设置 busy_timeout 失败: {e}"))?;
    Ok(conn)
}

fn has_composer_headers(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name='composerHeaders'",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

/// workspaceId -> （展示名, 真实路径）。查不到文件夹的窗口给一个说得清的名字，
/// 而不是把裸 id 甩给用户。
fn workspace_identity(workspace_id: &str) -> (String, String) {
    if let Some(user_dir) = cursor_user_dir() {
        let meta = user_dir
            .join("workspaceStorage")
            .join(workspace_id)
            .join("workspace.json");
        if let Ok(raw) = fs::read_to_string(&meta) {
            if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                let uri = value
                    .get("folder")
                    .or_else(|| value.get("workspace"))
                    .and_then(Value::as_str);
                if let Some(path) = uri.and_then(file_uri_to_path) {
                    let normalized = normalize_path(&path);
                    let label = normalized
                        .rsplit('/')
                        .find(|part| !part.is_empty())
                        .unwrap_or(&normalized)
                        .to_string();
                    return (label, normalized);
                }
            }
        }
    }
    let label = if workspace_id == "empty-window" {
        "空窗口".to_string()
    } else {
        format!("已关闭的窗口 {workspace_id}")
    };
    (label, String::new())
}

/// 启动时的幂等对账：给会话补上、或**纠正**工作区归属。
///
/// 只有 id 就是 composerId 的会话查得到（装过会话补丁之后 sessionId 即 composerId）：
/// 拿它去全局库的 `composerHeaders` 反查 workspaceId，再解析成真实路径。
/// `mcp-<pid>-<序号>` 那种老 id 反查不到，原样留着——store 里从没存过 composerId，
/// 它只活在 `WaitEntry` 里，进程一重启就没了。
///
/// **为什么允许纠正已有的章**：等待落盘时盖的章来自桥接上报的 cwd，而整个 Cursor 应用
/// 共用一个 stdio MCP 进程，cwd 分不开同一进程里属于不同仓库的对话。库里的 workspaceId
/// 是按对话记的，它说了算。能改写的只有这条路径——它不经 agent、不经连接，伪造不了；
/// 上报 cwd 那条路径的单向门（`op_stamp_workspace`）原样保留。
///
/// 返回改了几条。查不到库、表不在、写回失败都只告警：分组是锦上添花，不该拦住启动。
/// 没盖权威章的临时号：最后一句 assistant 的前 180 字只属于一个对话时，并进该 UUID。
/// 不够 180 字时仍按整段逐字匹配。目标会话还不存在时，合并会把第一条改成该 UUID，
/// 后面的同目标临时号再并进去。查得到工作区就盖权威章。
pub(crate) fn reconcile_ungrouped_minted(
    store: &Store,
    resolver: &crate::cursor_identity::IdentityResolver,
) -> usize {
    let pending: Vec<(String, String)> = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|session| crate::cursor_identity::looks_minted(&session.id))
            .filter(|session| !session.workspace_is_authoritative())
            .filter_map(|session| {
                let body = session
                    .messages
                    .iter()
                    .rev()
                    .find(|message| message.role == "assistant")?
                    .body
                    .clone();
                let body = body.trim().to_string();
                if body.is_empty() {
                    return None;
                }
                Some((session.id.clone(), body))
            })
            .collect()
    });
    let mut changed = 0;
    for (minted_id, body) in pending {
        let real = crate::cursor_identity::reconcile_text_prefix(&body)
            .and_then(|prefix| resolver.composer_for_text_prefix(prefix))
            .or_else(|| resolver.composer_for_past_wait(&body));
        let Some(real) = real else {
            continue;
        };
        if real == minted_id || !crate::cursor_identity::looks_like_composer_id(&real) {
            continue;
        }
        let workspace = composer_workspace_path(&real);
        if adopt_minted_session(store, &minted_id, &real, workspace.as_deref()) {
            changed += 1;
        }
    }
    changed
}

/// 把一条临时号并进 composer UUID，并在知道工作区时盖权威章。
///
/// 目标会话还不存在时，合并会把这条临时号改成该 UUID。后到的同目标临时号再并进去。
pub(crate) fn adopt_minted_session(
    store: &Store,
    minted_id: &str,
    real: &str,
    workspace: Option<&str>,
) -> bool {
    match store.op_merge_session(minted_id, real) {
        Ok(true) => {
            if let Some(path) = workspace {
                let _ = store.op_restamp_workspace(real, path);
            }
            eprintln!("[reconcile] adopt minted {minted_id} -> {real} reason=unique-wait");
            true
        }
        Ok(false) => false,
        Err(error) => {
            eprintln!("[reconcile] adopt minted {minted_id} -> {real} failed: {error}");
            false
        }
    }
}

pub(crate) fn reconcile_session_workspaces(store: &Store) -> usize {
    let known: Vec<String> = store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .map(|session| session.id.clone())
            .collect()
    });
    if known.is_empty() {
        return 0;
    }

    let conn = match global_db_path().and_then(|path| open_read_only(&path)) {
        Ok(conn) => conn,
        Err(e) => {
            eprintln!("[reconcile] 跳过工作区对账: {e}");
            return 0;
        }
    };
    if !has_composer_headers(&conn) {
        return 0;
    }

    // workspaceId -> 路径 只解析一次：同一个工作区下往往挂着好几个对话，
    // 而每次解析都要读一个 workspace.json。
    let mut resolved_paths: BTreeMap<String, String> = BTreeMap::new();
    let composer_to_path: BTreeMap<String, String> = composer_workspace_ids(&conn, &known)
        .into_iter()
        .filter_map(|(composer_id, workspace_id)| {
            let path = resolved_paths
                .entry(workspace_id.clone())
                .or_insert_with(|| workspace_identity(&workspace_id).1)
                .clone();
            // 空窗口 / 已关闭的无文件夹窗口没有路径可归，留「未归类」。
            (!path.is_empty()).then_some((composer_id, path))
        })
        .collect();
    apply_workspace_reconcile(store, &composer_to_path)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ReconnectReconcile {
    pub stamped: usize,
    pub discarded: usize,
    pub adopted: usize,
}

impl ReconnectReconcile {
    pub fn changed(self) -> bool {
        self.stamped + self.discarded + self.adopted > 0
    }
}

/// Cursor 重连（hello / composer 表）后再对账一次：补空章、清子集影子、按唯一标题收编。
///
/// Linger 启动已经跑过一遍；只重启 Cursor 时 MCP 换 pid，启动对账不会再来。
pub(crate) fn reconcile_after_client_reconnect(store: &Store) -> ReconnectReconcile {
    let stamped = reconcile_session_workspaces(store);
    let discarded = store.discard_redundant_minted_sessions();
    let adopted = store.adopt_minted_by_unique_title();
    if stamped + discarded + adopted > 0 {
        eprintln!(
            "[reconcile] after reconnect discarded={discarded} adopted={adopted} stamped={stamped}"
        );
    }
    ReconnectReconcile {
        stamped,
        discarded,
        adopted,
    }
}

/// 未命中时的缓存时效。
///
/// 新对话的第一条等待完全可能早于 Cursor 把 `composerHeaders` 那一行落盘，此时反查为空。
/// 把这个空值永久缓存下来会把整条对话钉死在「未归类」，所以只压一小段时间：够挡住同一
/// 轮里的重复查询，又能让下一条等待重新问一次库。
const COMPOSER_WORKSPACE_MISS_TTL_MS: i64 = 30_000;

/// composerId -> （工作区路径, 写入时刻）。未命中也记下来，靠时刻实现负结果 TTL。
type ComposerWorkspaceCache = Mutex<HashMap<String, (Option<String>, i64)>>;

fn composer_workspace_cache() -> &'static ComposerWorkspaceCache {
    static CACHE: OnceLock<ComposerWorkspaceCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 缓存条目还能不能直接用：命中永久有效，未命中只在 TTL 内有效。
///
/// 抽成纯函数是为了让 TTL 策略可单测——真正的查询要摸用户机器上的 Cursor 库，测不了。
fn cached_entry_is_fresh(hit: &Option<String>, stamped_at: i64, now: i64) -> bool {
    hit.is_some() || now.saturating_sub(stamped_at) < COMPOSER_WORKSPACE_MISS_TTL_MS
}

/// 权威的「这个对话属于哪个工作区」：拿 composerId 去 Cursor 全局库反查。
///
/// 这是唯一按**对话**粒度记录归属的来源。桥接上报的 cwd 是进程级的，而整个 Cursor 应用
/// 共用一个 MCP 进程，它分不开同一进程里属于不同仓库的对话。
///
/// 压在等待热路径上，所以只做主键点查（不扫表）并加一层进程内缓存：命中的结果永久留着
/// （对话的归属不会变），未命中只留 `COMPOSER_WORKSPACE_MISS_TTL_MS`。
pub(crate) fn composer_workspace_path(composer_id: &str) -> Option<String> {
    if !crate::cursor_identity::looks_like_composer_id(composer_id) {
        return None;
    }
    let now = now_ms();
    if let Ok(cache) = composer_workspace_cache().lock() {
        if let Some((hit, stamped_at)) = cache.get(composer_id) {
            if cached_entry_is_fresh(hit, *stamped_at, now) {
                return hit.clone();
            }
        }
    }

    let resolved = lookup_composer_workspace(composer_id);
    if let Ok(mut cache) = composer_workspace_cache().lock() {
        cache.insert(composer_id.to_string(), (resolved.clone(), now));
    }
    resolved
}

fn lookup_composer_workspace(composer_id: &str) -> Option<String> {
    let conn = global_db_path()
        .and_then(|path| open_read_only(&path))
        .ok()?;
    if !has_composer_headers(&conn) {
        return None;
    }
    let ids = [composer_id.to_string()];
    let workspace_id = composer_workspace_ids(&conn, &ids).remove(composer_id)?;
    let path = workspace_identity(&workspace_id).1;
    (!path.is_empty()).then_some(path)
}

/// composerId -> （是否子代理, 写入时刻）。`Some(true/false)` 永久有效；无行的 `None` 只压 TTL。
type ComposerSubagentCache = Mutex<HashMap<String, (Option<bool>, i64)>>;

fn composer_subagent_cache() -> &'static ComposerSubagentCache {
    static CACHE: OnceLock<ComposerSubagentCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached_flag_is_fresh(hit: &Option<bool>, stamped_at: i64, now: i64) -> bool {
    hit.is_some() || now.saturating_sub(stamped_at) < COMPOSER_WORKSPACE_MISS_TTL_MS
}

/// 这条 Cursor 对话是不是 Task / Explore 子代理。
///
/// `None`：库里还没有这一行（头可能晚于第一帧对话流）、或库打不开。不当子代理，
/// 避免把父对话误挡在门外；未命中只缓存一小段，头落盘后再问一次。
pub(crate) fn composer_is_subagent(composer_id: &str) -> Option<bool> {
    if composer_id.is_empty() {
        return None;
    }
    let now = now_ms();
    if let Ok(cache) = composer_subagent_cache().lock() {
        if let Some((hit, stamped_at)) = cache.get(composer_id) {
            if cached_flag_is_fresh(hit, *stamped_at, now) {
                return *hit;
            }
        }
    }

    let resolved = lookup_composer_is_subagent(composer_id);
    if let Ok(mut cache) = composer_subagent_cache().lock() {
        cache.insert(composer_id.to_string(), (resolved, now));
    }
    resolved
}

fn lookup_composer_is_subagent(composer_id: &str) -> Option<bool> {
    let conn = global_db_path()
        .and_then(|path| open_read_only(&path))
        .ok()?;
    if !has_composer_headers(&conn) {
        return None;
    }
    composer_subagent_flag(&conn, composer_id)
}

/// 有行：`isSubagent != 0` 为真，0 / NULL 为假。无行或列不存在：`None`。
fn composer_subagent_flag(conn: &Connection, composer_id: &str) -> Option<bool> {
    let mut stmt = conn
        .prepare("SELECT isSubagent FROM composerHeaders WHERE composerId = ?1")
        .ok()?;
    match stmt
        .query_row([composer_id], |row| row.get::<_, Option<i64>>(0))
        .optional()
    {
        Ok(Some(flag)) => Some(flag.unwrap_or(0) != 0),
        Ok(None) => None,
        Err(_) => None,
    }
}

/// 只查还没盖章的那几条。`composerHeaders.composerId` 是主键，点查比整表扫描便宜
/// 几个数量级（本机 28000 行），而这段代码压在启动路径上。
fn composer_workspace_ids(conn: &Connection, composer_ids: &[String]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(mut stmt) =
        conn.prepare("SELECT workspaceId FROM composerHeaders WHERE composerId = ?1")
    else {
        return out;
    };
    for composer_id in composer_ids {
        let found = stmt
            .query_row([composer_id], |row| row.get::<_, Option<String>>(0))
            .optional()
            .unwrap_or(None)
            .flatten()
            .filter(|workspace_id| !workspace_id.is_empty());
        if let Some(workspace_id) = found {
            out.insert(composer_id.clone(), workspace_id);
        }
    }
    out
}

/// 把「composerId -> 工作区路径」落到会话上，返回改了几条。
///
/// 整批走一次 `mutate_sessions`：逐条 `op_stamp_workspace` 的话，几十个会话就是几十次
/// 整库序列化 + 落盘，全压在启动那一下。
///
/// 映射里没有的会话一概不碰——反查不到 composerId 的老会话（`mcp-<pid>-<n>`）保持原样，
/// 别把它们从「已有的章」抹回空。
fn apply_workspace_reconcile(store: &Store, composer_to_path: &BTreeMap<String, String>) -> usize {
    if composer_to_path.is_empty() {
        return 0;
    }
    store
        .mutate_sessions(|s| {
            let mut changed = 0;
            for session in s.sessions.iter_mut() {
                let Some(path) = composer_to_path.get(&session.id) else {
                    continue;
                };
                if session
                    .workspace
                    .as_deref()
                    .is_some_and(|current| same_workspace(current, path))
                {
                    if session.workspace_source.as_deref()
                        == Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE)
                    {
                        continue;
                    }
                    session.workspace_source =
                        Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.to_string());
                    changed += 1;
                    continue;
                }
                session.workspace = Some(path.clone());
                session.workspace_source =
                    Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.to_string());
                changed += 1;
            }
            changed
        })
        .unwrap_or_else(|e| {
            eprintln!("[reconcile] 写回工作区失败: {e}");
            0
        })
}

/// 本机两条被进程级 cwd 锁进闲鱼组的 linger 对话。只认这两条 id，不扫标题。
const LEFTOVER_MCP_WORKSPACES: &[(&str, &str)] = &[
    ("mcp-19756-6", "C:/lcc/workspace/empty/linger"),
    ("mcp-19756-7", "C:/lcc/workspace/empty/linger"),
];

/// 把 `LEFTOVER_MCP_WORKSPACES` 里还在、且章还不是 linger 权威的会话纠正过来。
pub(crate) fn reconcile_leftover_mcp_stamps(store: &Store) -> usize {
    let mut changed = 0;
    for (id, path) in LEFTOVER_MCP_WORKSPACES {
        match store.op_restamp_workspace(id, path) {
            Ok(true) => {
                eprintln!("[reconcile] leftover mcp stamp {id} -> {path}");
                changed += 1;
            }
            Ok(false) => {}
            Err(e) => eprintln!("[reconcile] leftover mcp stamp {id} failed: {e}"),
        }
    }
    changed
}

#[derive(Default)]
struct WorkspaceUsage {
    record_count: u64,
    bytes: u64,
}

/// 扫一遍全局库，按工作区汇总对话数与占用字节。
///
/// `protected` 里的 composerId 直接跳过——那是「离线清理」模式：Linger 侧边栏里还活着的
/// 会话对应的 Cursor 对话不能被算进去，更不能被删。
fn collect_usage(
    conn: &Connection,
    protected: &HashSet<String>,
) -> Result<BTreeMap<String, WorkspaceUsage>, String> {
    let mut usage: BTreeMap<String, WorkspaceUsage> = BTreeMap::new();
    let mut composer_to_workspace: BTreeMap<String, String> = BTreeMap::new();

    let mut stmt = conn
        .prepare("SELECT composerId, workspaceId, LENGTH(value) FROM composerHeaders")
        .map_err(|e| format!("读 composerHeaders 失败: {e}"))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                row.get::<_, Option<i64>>(2)?.unwrap_or(0),
            ))
        })
        .map_err(|e| format!("读 composerHeaders 失败: {e}"))?;
    for row in rows {
        let (composer_id, workspace_id, len) = row.map_err(|e| e.to_string())?;
        if composer_id.is_empty() || protected.contains(&composer_id) {
            continue;
        }
        let workspace_id = if workspace_id.is_empty() {
            "unknown".to_string()
        } else {
            workspace_id
        };
        let entry = usage.entry(workspace_id.clone()).or_default();
        entry.record_count += 1;
        entry.bytes += len.max(0) as u64;
        composer_to_workspace.insert(composer_id, workspace_id);
    }

    // 正文的体积占大头，逐行扫一遍 cursorDiskKV 按前缀归属。一次全表扫描好过
    // 每个对话发 6 条 LIKE 查询（本机 28000 行、300MB，前者是后者的几十分之一开销）。
    let mut kv = conn
        .prepare("SELECT key, LENGTH(value) FROM cursorDiskKV")
        .map_err(|e| format!("读 cursorDiskKV 失败: {e}"))?;
    let kv_rows = kv
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<i64>>(1)?.unwrap_or(0),
            ))
        })
        .map_err(|e| format!("读 cursorDiskKV 失败: {e}"))?;
    for row in kv_rows {
        let (key, len) = row.map_err(|e| e.to_string())?;
        let len = len.max(0) as u64;
        if let Some(workspace_id) = owning_workspace(&key, &composer_to_workspace) {
            if let Some(entry) = usage.get_mut(&workspace_id) {
                entry.bytes += len;
            }
        } else if let Some(rest) = strip_any_prefix(&key, WORKSPACE_KEY_PREFIXES) {
            let workspace_id = rest.split(':').next().unwrap_or_default();
            if let Some(entry) = usage.get_mut(workspace_id) {
                entry.bytes += len;
            }
        }
    }

    Ok(usage)
}

fn strip_any_prefix<'a>(key: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes.iter().find_map(|prefix| key.strip_prefix(*prefix))
}

fn owning_workspace(key: &str, composer_to_workspace: &BTreeMap<String, String>) -> Option<String> {
    let rest = strip_any_prefix(key, COMPOSER_KEY_PREFIXES)?;
    let composer_id = rest.split(':').next()?;
    composer_to_workspace.get(composer_id).cloned()
}

fn usage_to_json(usage: BTreeMap<String, WorkspaceUsage>) -> Value {
    let mut rows: Vec<Value> = usage
        .into_iter()
        .filter(|(_, u)| u.record_count > 0)
        .map(|(id, u)| {
            let (label, workspace_path) = workspace_identity(&id);
            json!({
                "id": id,
                "label": label,
                "workspacePath": workspace_path,
                "recordCount": u.record_count,
                "bytes": u.bytes,
            })
        })
        .collect();
    // 占地方最多的排前面：用户是来清空间的。
    rows.sort_by(|a, b| {
        b["bytes"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&a["bytes"].as_u64().unwrap_or(0))
    });
    Value::Array(rows)
}

fn string_list(payload: Option<&Value>, key: &str) -> Vec<String> {
    payload
        .and_then(|value| value.get(key))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn list_workspaces(protected: &HashSet<String>) -> Result<Value, String> {
    let path = global_db_path()?;
    let conn = open_read_only(&path)?;
    if !has_composer_headers(&conn) {
        return Ok(Value::Array(Vec::new()));
    }
    Ok(usage_to_json(collect_usage(&conn, protected)?))
}

/// 列出所有带 agent 对话记录的工作区。
#[tauri::command(async)]
pub fn cursor_list_agent_chat_workspaces(payload: Payload) -> Result<Value, String> {
    super::log_call("cursor_list_agent_chat_workspaces", &payload);
    list_workspaces(&HashSet::new())
}

/// 同上，但排除 `protectedComposerIds`——Linger 侧边栏里还活着的那些对话不算「离线」。
#[tauri::command(async)]
pub fn cursor_list_inactive_agent_chat_workspaces(payload: Payload) -> Result<Value, String> {
    super::log_call("cursor_list_inactive_agent_chat_workspaces", &payload);
    let protected: HashSet<String> = string_list(payload.as_ref(), "protectedComposerIds")
        .into_iter()
        .collect();
    list_workspaces(&protected)
}

/// 真正的删除。返回 (删掉的对话数)。
///
/// 全程一个事务：中途失败就整体回滚，不会留下「header 删了正文还在」的半拉子状态
/// ——那种残骸在 Cursor 里表现为点开就报错的空对话。
fn delete_chats(
    db: &Path,
    workspace_ids: &[String],
    protected: &HashSet<String>,
) -> Result<u64, String> {
    let mut conn = open_read_write(db)?;
    if !has_composer_headers(&conn) {
        return Ok(0);
    }
    let wanted: HashSet<&str> = workspace_ids.iter().map(String::as_str).collect();

    // 每个目标工作区各有多少对话、其中多少要删。两者相等 = 这个工作区被清空了，
    // 它名下按 workspaceId 归属的键（inlineDiff）才可以一起收走。
    let mut per_workspace: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let victims: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT composerId, workspaceId FROM composerHeaders")
            .map_err(|e| format!("读 composerHeaders 失败: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                ))
            })
            .map_err(|e| format!("读 composerHeaders 失败: {e}"))?;
        let mut victims = Vec::new();
        for row in rows {
            let (composer_id, workspace_id) = row.map_err(|e| e.to_string())?;
            let workspace_id = if workspace_id.is_empty() {
                "unknown".to_string()
            } else {
                workspace_id
            };
            if !wanted.contains(workspace_id.as_str()) {
                continue;
            }
            let counters = per_workspace.entry(workspace_id).or_insert((0, 0));
            counters.0 += 1;
            if !composer_id.is_empty() && !protected.contains(&composer_id) {
                counters.1 += 1;
                victims.push(composer_id);
            }
        }
        victims
    };
    if victims.is_empty() {
        return Ok(0);
    }
    let emptied: Vec<String> = per_workspace
        .into_iter()
        .filter(|(_, (total, removed))| total == removed)
        .map(|(workspace_id, _)| workspace_id)
        .collect();

    let tx = conn
        .transaction()
        .map_err(|e| format!("开启事务失败: {e}"))?;
    for composer_id in &victims {
        for prefix in COMPOSER_KEY_PREFIXES {
            // `composerData:<id>` 是精确键，其余是 `<prefix><id>:<...>`。用 GLOB 一次盖住两种，
            // 且 GLOB 不像 LIKE 那样把 id 里的 `_` 当通配符。
            tx.execute(
                "DELETE FROM cursorDiskKV WHERE key = ?1 OR key GLOB ?2",
                rusqlite::params![
                    format!("{prefix}{composer_id}"),
                    format!("{prefix}{composer_id}:*")
                ],
            )
            .map_err(|e| format!("删除 {prefix}{composer_id} 失败: {e}"))?;
        }
    }
    // 工作区级的键只在整个工作区被清空时才动：还留着对话就说明它们仍有主人。
    // 不删的话，列表里算给这个工作区的体积就有一部分永远释放不掉，用户点完清理
    // 发现「说好的 XX MB 没少」。
    for workspace_id in &emptied {
        for prefix in WORKSPACE_KEY_PREFIXES {
            tx.execute(
                "DELETE FROM cursorDiskKV WHERE key = ?1 OR key GLOB ?2",
                rusqlite::params![
                    format!("{prefix}{workspace_id}"),
                    format!("{prefix}{workspace_id}:*")
                ],
            )
            .map_err(|e| format!("删除 {prefix}{workspace_id} 失败: {e}"))?;
        }
    }
    // header 最后删：正文删不掉时回滚，对话仍是完整的。
    for chunk in victims.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        tx.execute(
            &format!("DELETE FROM composerHeaders WHERE composerId IN ({placeholders})"),
            params_from_iter(chunk.iter()),
        )
        .map_err(|e| format!("删除 composerHeaders 失败: {e}"))?;
    }
    tx.commit().map_err(|e| format!("提交失败: {e}"))?;

    Ok(victims.len() as u64)
}

/// 删除前先整库拷一份。Cursor 的对话历史删掉就没了，而这一步只花一次文件拷贝。
fn backup_global_db(db: &Path) -> Result<PathBuf, String> {
    let backup = db.with_extension(format!("vscdb{BACKUP_SUFFIX}{}", crate::store::now_ms()));
    fs::copy(db, &backup).map_err(|e| format!("备份 {} 失败: {e}", db.display()))?;
    prune_old_backups(db, BACKUP_KEEP);
    Ok(backup)
}

/// 只留最近 `keep` 份备份，其余删掉。
///
/// 尽力而为：删不掉（占用中/权限）只记日志，不能让「清理成功了但清备份失败」把整个
/// 操作报成失败——真正的数据操作此刻已经完成了。
fn prune_old_backups(db: &Path, keep: usize) {
    let (Some(dir), Some(stem)) = (db.parent(), db.file_name().and_then(|n| n.to_str())) else {
        return;
    };
    let marker = format!("{stem}{BACKUP_SUFFIX}");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut backups: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            name.starts_with(&marker).then(|| (name, entry.path()))
        })
        .collect();
    // 名字尾部是毫秒时间戳，长度一致，字典序即时间序。
    backups.sort_by(|a, b| b.0.cmp(&a.0));
    for (name, path) in backups.into_iter().skip(keep) {
        if let Err(e) = fs::remove_file(&path) {
            eprintln!("[cursor-chats] 清理旧备份 {name} 失败: {e}");
        }
    }
}

/// 删完把空出来的页还给文件系统。
///
/// SQLite 的 DELETE 只把页标成空闲，文件一个字节都不会变小——而用户点「清理」就是
/// 冲着腾空间来的，列表里数字掉了、磁盘没动，等于没清。
///
/// 只在 Cursor 没运行时做：VACUUM 要整库重写并全程持写锁，Cursor 开着时既大概率
/// 拿不到锁，硬挤进去也会把它的连接卡住。尽力而为，失败只记日志。
fn reclaim_space(db: &Path) {
    if super::mcp_install::is_cursor_running() {
        eprintln!("[cursor-chats] Cursor 运行中，跳过 VACUUM（下次在 Cursor 关闭时清理会回收）");
        return;
    }
    let Ok(conn) = open_read_write(db) else {
        return;
    };
    if let Err(e) = conn.execute_batch("VACUUM") {
        eprintln!("[cursor-chats] VACUUM 失败（空间未回收，数据无损）: {e}");
    }
}

fn clear_result(
    workspace_count: usize,
    deleted: u64,
    restart_needed: bool,
    backup: &Path,
) -> Value {
    let message = if restart_needed {
        format!(
            "Cursor 仍在运行，请完全退出并重新打开使清理生效（备份：{}）",
            normalize_path(backup)
        )
    } else {
        format!("未重启 Cursor（备份：{}）", normalize_path(backup))
    };
    json!({
        "workspaceCount": workspace_count,
        "deletedRecords": deleted,
        // 不代劳杀进程：与 `auto_chat_restart_cursor` 保持同一套保守做法。前端会把
        // cursorRestarted=false 的这条 message 原样弹成 warning，用户看得到该做什么。
        "cursorRestarted": false,
        "cursorRestartMessage": message,
    })
}

#[tauri::command(async)]
pub fn cursor_clear_agent_chat_workspaces(payload: Payload) -> Result<Value, String> {
    super::log_call("cursor_clear_agent_chat_workspaces", &payload);
    let workspace_ids = string_list(payload.as_ref(), "workspaceIds");
    if workspace_ids.is_empty() {
        return Err("workspaceIds 为空".into());
    }
    let db = global_db_path()?;
    let backup = backup_global_db(&db)?;
    let deleted = delete_chats(&db, &workspace_ids, &HashSet::new())?;
    reclaim_space(&db);
    Ok(clear_result(
        workspace_ids.len(),
        deleted,
        super::mcp_install::is_cursor_running(),
        &backup,
    ))
}

#[tauri::command(async)]
pub fn cursor_clear_inactive_agent_chat_workspaces(payload: Payload) -> Result<Value, String> {
    super::log_call("cursor_clear_inactive_agent_chat_workspaces", &payload);
    let workspace_ids = string_list(payload.as_ref(), "workspaceIds");
    if workspace_ids.is_empty() {
        return Err("workspaceIds 为空".into());
    }
    let protected: HashSet<String> = string_list(payload.as_ref(), "protectedComposerIds")
        .into_iter()
        .collect();
    let db = global_db_path()?;
    let backup = backup_global_db(&db)?;
    let deleted = delete_chats(&db, &workspace_ids, &protected)?;
    reclaim_space(&db);
    // 离线清理只碰用户已经关掉的窗口，前端固定显示「未重启 Cursor」，这里也不催重启。
    Ok(clear_result(workspace_ids.len(), deleted, false, &backup))
}

/// 从全局库里读一个对话当前选的模型。查不到回 `None`。
///
/// `composerData:<id>` 里 `modelConfig` 长这样：
/// `{ modelName, maxMode, selectedModels: [...] }`；`modelConfig` 不在
/// `composerHeaders` 里（那一行只有标题、时间戳这类元信息），所以只能读正文。
///
/// 正文按对话大小从几 KB 到几百 KB 不等（本机 150 行、平均 35KB、最大 400KB），
/// 整条读出来再 serde 解析最坏 4ms，对着秒级轮询可以忽略；库是 WAL 模式，
/// 只读连接不会被 Cursor 的写入挡住。
fn read_composer_model(db: &Path, composer_id: &str) -> Result<Option<Value>, String> {
    let conn = open_read_only(db)?;
    // 列是 BLOB，`CAST(... AS TEXT)` 让 TEXT / BLOB 两种存法都能按字符串取出来。
    //
    // 取成 `Option<String>` 而不是 `String`：Cursor 会为草稿态留一行
    // `composerData:empty-state-draft`，**键在、值是 SQL NULL**。按 `String` 取会
    // 撞 `Invalid column type Null`——而这正是「刚开一个新对话」的常态，最该安静
    // 回 null 的场景反倒成了唯一报错的场景。
    let raw: Option<String> = conn
        .query_row(
            "SELECT CAST(value AS TEXT) FROM cursorDiskKV WHERE key = ?1",
            [format!("{COMPOSER_DATA_PREFIX}{composer_id}")],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|e| format!("读 {COMPOSER_DATA_PREFIX}{composer_id} 失败: {e}"))?
        .flatten();
    let Some(raw) = raw.filter(|text| !text.trim().is_empty()) else {
        return Ok(None);
    };
    let data: Value =
        serde_json::from_str(&raw).map_err(|e| format!("解析 composerData 失败: {e}"))?;
    let Some(config) = data.get("modelConfig") else {
        return Ok(None);
    };
    // 没有模型名等于没信息：前端 `if (!model || !model.modelName)` 与收到 null 同一分支，
    // 与其回一个只有 maxMode 的半拉子对象，不如直接说「不知道」。
    // `modelName` 空时退回 `selectedModels[0].modelId`：有的正文只写了后者。
    // `default` 且本会话没有具体 id 时，叠同一库 ItemTable 里的窗口默认。
    Ok(resolve_composer_model(
        config,
        read_window_default_from_conn(&conn).as_ref(),
    ))
}

fn is_concrete_model_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name != "default"
}

fn json_nonempty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

fn selected_model_id(config: &Value) -> Option<&str> {
    config
        .get("selectedModels")
        .and_then(Value::as_array)
        .and_then(|list| list.first())
        .and_then(|model| json_nonempty_str(model, "modelId"))
}

fn max_mode_of(config: &Value, window: Option<&Value>) -> bool {
    if let Some(flag) = config.get("maxMode").and_then(Value::as_bool) {
        return flag;
    }
    window
        .and_then(|item| item.get("maxMode"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn model_payload(name: &str, max_mode: bool, params: Vec<Value>) -> Value {
    json!({
        "modelName": name,
        "maxMode": max_mode,
        "params": params,
    })
}

/// 把 Cursor 的 `modelConfig`（或窗口默认那一行）收成花片用的 `{ modelName, maxMode, params }`。
/// `window` 已是同一形状；只有会话仍是 `default` 时才用它。
pub(crate) fn resolve_composer_model(config: &Value, window: Option<&Value>) -> Option<Value> {
    let raw_name = json_nonempty_str(config, "modelName");
    let selected_id = selected_model_id(config);
    let session_concrete = raw_name
        .filter(|name| is_concrete_model_name(name))
        .or_else(|| selected_id.filter(|id| is_concrete_model_name(id)));
    if let Some(name) = session_concrete {
        return Some(model_payload(
            name,
            max_mode_of(config, None),
            composer_model_params(config),
        ));
    }
    let session_is_default = raw_name == Some("default") || selected_id == Some("default");
    if !session_is_default {
        return None;
    }
    if let Some(window) = window {
        if let Some(name) = window
            .get("modelName")
            .and_then(Value::as_str)
            .filter(|name| is_concrete_model_name(name))
        {
            let session_params = composer_model_params(config);
            let params = if session_params.is_empty() {
                window
                    .get("params")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            } else {
                session_params
            };
            return Some(model_payload(
                name,
                max_mode_of(config, Some(window)),
                params,
            ));
        }
    }
    Some(model_payload(
        "default",
        max_mode_of(config, None),
        composer_model_params(config),
    ))
}

fn read_window_default_from_conn(conn: &Connection) -> Option<Value> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = ?1",
            [WINDOW_DEFAULT_MODEL_KEY],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .ok()?
        .flatten();
    let raw = raw.filter(|text| !text.trim().is_empty())?;
    let data: Value = serde_json::from_str(&raw).ok()?;
    resolve_composer_model(&data, None).filter(|model| {
        model
            .get("modelName")
            .and_then(Value::as_str)
            .is_some_and(is_concrete_model_name)
    })
}

pub(crate) fn read_window_default_model(db: &Path) -> Option<Value> {
    let conn = open_read_only(db).ok()?;
    read_window_default_from_conn(&conn)
}

fn composer_model_params(config: &Value) -> Vec<Value> {
    config
        .get("selectedModels")
        .and_then(Value::as_array)
        .and_then(|list| list.first())
        .and_then(|model| model.get("parameters"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|param| {
                    let id = param
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())?;
                    let value = param
                        .get("value")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| !value.is_empty())?;
                    Some(json!({ "id": id, "value": value }))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 输入栏「当前模型」的数据源，前端按 `settings.composerModelPollMs` 定时轮询。
///
/// 返回值是解析后的 `{ modelName, maxMode, params }`：会话 `default` 会叠窗口默认。
/// 仍为 `default` 时前端才画 `Auto`。`maxMode` 为真则追加 ` MAX`。
/// **查不到必须回 `null` 而不是报错**：没装 Cursor、对话还没落盘、草稿态都属正常，
/// 每隔几秒抛一次异常只是刷屏——前端的 catch 分支做的事和收到 null 完全一样。
/// 只有真读坏了（SQL 出错、正文不是 JSON）才报错。
#[tauri::command(async)]
pub fn cursor_get_composer_model(composer_id: Option<String>) -> Result<Value, String> {
    let Some(composer_id) = composer_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return Ok(Value::Null);
    };
    // 没装 Cursor / 还没建过库：不是错误，只是没得可报。
    let Ok(db) = global_db_path() else {
        return Ok(Value::Null);
    };
    Ok(read_composer_model(&db, composer_id)?.unwrap_or(Value::Null))
}

/// 把一个 Linger 会话导出成 Markdown。
///
/// 前端传 `lingerMessages`（Linger 侧的消息数组）；`sessionId` 只用来兜底命名。
/// 返回落盘路径，前端拿去显示「已导出到 …」。
#[tauri::command(async)]
pub fn cursor_export_agent_transcript(payload: Payload) -> Result<Value, String> {
    super::log_call("cursor_export_agent_transcript", &payload);
    let payload = payload.clone().unwrap_or(Value::Null);
    let session_id = payload
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("session");
    let dest_dir = payload
        .get("destDir")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "destDir 为空".to_string())?;
    let file_name = payload
        .get("fileName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{session_id}.md"));

    let dir = PathBuf::from(dest_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("创建 {} 失败: {e}", dir.display()))?;
    let target = dir.join(sanitize_file_name(&file_name));

    let mut out = String::new();
    out.push_str(&format!("# {session_id}\n\n"));
    for message in payload
        .get("lingerMessages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user");
        let body = message.get("body").and_then(Value::as_str).unwrap_or("");
        out.push_str(&format!("## {role}\n\n{body}\n\n"));
    }
    fs::write(&target, out).map_err(|e| format!("写入 {} 失败: {e}", target.display()))?;
    Ok(json!(normalize_path(&target)))
}

/// 文件名里出现路径分隔符就会把导出写到别处去，一律换成下划线。
fn sanitize_file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一个和 Cursor 同构的最小全局库。
    fn fixture(dir: &Path) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let db = dir.join("state.vscdb");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE composerHeaders (composerId TEXT PRIMARY KEY, workspaceId TEXT, \
             createdAt INTEGER, lastUpdatedAt INTEGER, isArchived INTEGER, isSubagent INTEGER, \
             recency INTEGER, checkpointAt INTEGER, value BLOB);
             CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);",
        )
        .unwrap();
        for (composer, workspace) in [("c-a", "ws-1"), ("c-b", "ws-1"), ("c-c", "ws-2")] {
            conn.execute(
                "INSERT INTO composerHeaders (composerId, workspaceId, value) VALUES (?1, ?2, ?3)",
                rusqlite::params![composer, workspace, "0123456789"],
            )
            .unwrap();
            for key in [
                format!("composerData:{composer}"),
                format!("bubbleId:{composer}:b1"),
                format!("ofsContent:{composer}:file:///x"),
            ] {
                conn.execute(
                    "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                    rusqlite::params![key, "01234"],
                )
                .unwrap();
            }
        }
        // 内容寻址的共享块：任何删除都不该碰它们。
        for key in ["agentKv:blob:deadbeef", "composer.content.deadbeef"] {
            conn.execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                rusqlite::params![key, "0123456789"],
            )
            .unwrap();
        }
        // 按 workspaceId 归属的键：清空该工作区时才连带删掉。
        for key in ["inlineDiff:ws-1:d1", "inlineDiff:ws-2:d1"] {
            conn.execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                rusqlite::params![key, "0123456789"],
            )
            .unwrap();
        }
        drop(conn);
        db
    }

    /// 只需要 `cursorDiskKV` 的最小库：读模型不碰 `composerHeaders`。
    fn model_fixture(dir: &Path, rows: &[(&str, &str)]) -> PathBuf {
        model_fixture_ex(dir, rows, &[])
    }

    fn model_fixture_ex(dir: &Path, kv: &[(&str, &str)], items: &[(&str, &str)]) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let db = dir.join("state.vscdb");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);")
            .unwrap();
        for (key, value) in kv {
            conn.execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                rusqlite::params![key, value],
            )
            .unwrap();
        }
        if !items.is_empty() {
            conn.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);")
                .unwrap();
            for (key, value) in items {
                conn.execute(
                    "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
                    rusqlite::params![key, value],
                )
                .unwrap();
            }
        }
        drop(conn);
        db
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "linger-cursor-chats-{tag}-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn kv_keys(db: &Path) -> Vec<String> {
        let conn = Connection::open(db).unwrap();
        let mut stmt = conn
            .prepare("SELECT key FROM cursorDiskKV ORDER BY key")
            .unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    #[test]
    fn usage_groups_by_workspace_and_counts_body_bytes() {
        let dir = temp_dir("usage");
        let db = fixture(&dir);
        let conn = open_read_only(&db).unwrap();
        let usage = collect_usage(&conn, &HashSet::new()).unwrap();

        assert_eq!(usage["ws-1"].record_count, 2);
        assert_eq!(usage["ws-2"].record_count, 1);
        // 每个对话 = header 10 字节 + 三条正文各 5 字节；再加工作区级的 inlineDiff 10 字节。
        assert_eq!(usage["ws-1"].bytes, 2 * (10 + 15) + 10);
        assert_eq!(usage["ws-2"].bytes, 10 + 15 + 10);

        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 回填只查还没盖章的那几条，查不到的（老的 `mcp-<pid>-<n>` id）安静跳过。
    #[test]
    fn composer_workspace_ids_only_answers_for_ids_the_db_knows() {
        let dir = temp_dir("composer-ws");
        let db = fixture(&dir);
        let conn = open_read_only(&db).unwrap();

        let found = composer_workspace_ids(
            &conn,
            &[
                "c-a".to_string(),
                "c-c".to_string(),
                "mcp-64732-1".to_string(),
            ],
        );
        assert_eq!(found.get("c-a").map(String::as_str), Some("ws-1"));
        assert_eq!(found.get("c-c").map(String::as_str), Some("ws-2"));
        assert!(
            !found.contains_key("mcp-64732-1"),
            "pid 派生的老 id 反查不到，只能留未归类"
        );
        assert!(composer_workspace_ids(&conn, &[]).is_empty());

        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 对账要补空、要纠错、要幂等，而且反查不到的会话一个都不许碰。
    ///
    /// 「纠错」这条是本轮的核心：等待落盘时盖的章来自进程级 cwd，整个 Cursor 应用共用
    /// 一个 MCP 进程，它分不开同进程里属于不同仓库的对话，盖错是常态。库里的
    /// `composerHeaders.workspaceId` 按对话记，它说了算。
    #[test]
    fn reconciling_fills_blanks_corrects_wrong_stamps_and_leaves_the_rest_alone() {
        let dir = temp_dir("reconcile");
        let store = crate::store::Store::load(dir.clone());
        for id in ["c-a", "c-c", "c-same", "mcp-64732-1"] {
            store
                .op_append_message(id, "assistant".into(), "hi".into(), true)
                .unwrap();
        }
        // c-c 被进程级 cwd 盖错了；c-same 盖的正好就是库里那个（只是大小写不同）。
        assert!(store.op_stamp_workspace("c-c", "C:/ws/relay").unwrap());
        assert!(store.op_stamp_workspace("c-same", "C:/ws/alpha").unwrap());
        // 反查不到的老会话也可能带着一个错章，对账同样不该碰它。
        assert!(store
            .op_stamp_workspace("mcp-64732-1", "C:/ws/relay")
            .unwrap());

        let map: BTreeMap<String, String> = [
            ("c-a".to_string(), "C:/ws/alpha".to_string()),
            ("c-c".to_string(), "C:/ws/digest".to_string()),
            ("c-same".to_string(), "c:/WS/Alpha".to_string()),
        ]
        .into_iter()
        .collect();

        assert_eq!(
            apply_workspace_reconcile(&store, &map),
            3,
            "补一条空的 + 纠一条错的 + 同路径升为权威章"
        );
        assert_eq!(
            store.session_workspace("c-a").as_deref(),
            Some("C:/ws/alpha"),
            "空的补上"
        );
        assert_eq!(
            store.session_workspace("c-c").as_deref(),
            Some("C:/ws/digest"),
            "错的纠正到库里记的仓库"
        );
        assert_eq!(
            store.session_workspace("c-same").as_deref(),
            Some("C:/ws/alpha"),
            "只是大小写不同的不该白写一遍"
        );
        assert_eq!(
            store.session_workspace("mcp-64732-1").as_deref(),
            Some("C:/ws/relay"),
            "映射里没有的会话原样留着，别把它抹回未归类"
        );

        assert_eq!(apply_workspace_reconcile(&store, &map), 0, "第二遍无事可做");
        assert_eq!(apply_workspace_reconcile(&store, &BTreeMap::new()), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn leftover_mcp_stamps_are_restamped_to_linger_once() {
        let dir = temp_dir("leftover-mcp");
        let store = crate::store::Store::load(dir.clone());
        for id in ["mcp-19756-6", "mcp-19756-7", "mcp-other-1"] {
            store
                .op_append_message(id, "assistant".into(), "hi".into(), true)
                .unwrap();
        }
        assert!(store
            .op_stamp_workspace("mcp-19756-6", "C:/lcc/workspace/xianyu-automatic-delivery")
            .unwrap());
        assert!(store
            .op_stamp_workspace("mcp-19756-7", "C:/lcc/workspace/xianyu-automatic-delivery")
            .unwrap());
        assert!(store
            .op_stamp_workspace("mcp-other-1", "C:/lcc/workspace/xianyu-automatic-delivery")
            .unwrap());

        assert_eq!(reconcile_leftover_mcp_stamps(&store), 2);
        assert_eq!(
            store.session_workspace("mcp-19756-6").as_deref(),
            Some("C:/lcc/workspace/empty/linger")
        );
        assert_eq!(
            store.session_workspace_source("mcp-19756-6").as_deref(),
            Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE)
        );
        assert_eq!(
            store.session_workspace("mcp-19756-7").as_deref(),
            Some("C:/lcc/workspace/empty/linger")
        );
        assert_eq!(
            store.session_workspace("mcp-other-1").as_deref(),
            Some("C:/lcc/workspace/xianyu-automatic-delivery"),
            "不在名单里的一条不动"
        );
        assert_eq!(reconcile_leftover_mcp_stamps(&store), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconnect_reconcile_adopts_unique_title_ghosts() {
        let dir = temp_dir("reconnect-adopt");
        let store = crate::store::Store::load(dir.clone());
        let real = "6771e5e8-68a3-444a-b7bc-ac565bb8c549";
        store
            .op_append_message(real, "user".into(), "问".into(), true)
            .unwrap();
        store.op_rename(real, "模板多店共享".into()).unwrap();
        store.op_restamp_workspace(real, "C:/ws/xianyu").unwrap();
        store
            .op_append_message("mcp-49820-2", "assistant".into(), "新影子".into(), true)
            .unwrap();
        store
            .op_rename("mcp-49820-2", "模板多店共享".into())
            .unwrap();
        store
            .op_restamp_workspace("mcp-49820-2", "C:/ws/xianyu")
            .unwrap();

        let report = reconcile_after_client_reconnect(&store);
        assert_eq!(report.adopted, 1);
        assert!(report.changed());
        assert!(!store.read(|d| d.sessions.sessions.iter().any(|s| s.id == "mcp-49820-2")));
        assert_eq!(reconcile_after_client_reconnect(&store).adopted, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    /// 未命中只压 TTL 那么久：新对话的第一条等待可能早于 Cursor 把 composerHeaders
    /// 落盘，把那个空值永久缓存下来会把整条对话钉死在「未归类」。
    #[test]
    fn a_cached_miss_expires_but_a_hit_never_does() {
        let hit = Some("C:/ws/alpha".to_string());
        let miss: Option<String> = None;

        assert!(cached_entry_is_fresh(&hit, 0, 0));
        assert!(
            cached_entry_is_fresh(&hit, 0, COMPOSER_WORKSPACE_MISS_TTL_MS * 100),
            "命中的归属不会变，永久有效"
        );

        assert!(cached_entry_is_fresh(&miss, 1_000, 1_000));
        assert!(cached_entry_is_fresh(
            &miss,
            1_000,
            1_000 + COMPOSER_WORKSPACE_MISS_TTL_MS - 1
        ));
        assert!(
            !cached_entry_is_fresh(&miss, 1_000, 1_000 + COMPOSER_WORKSPACE_MISS_TTL_MS),
            "过了 TTL 就该重新问一次库"
        );
        let known = Some(true);
        assert!(
            cached_flag_is_fresh(&known, 0, COMPOSER_WORKSPACE_MISS_TTL_MS * 100),
            "认过的子代理旗标不会变"
        );
        let unknown: Option<bool> = None;
        assert!(
            !cached_flag_is_fresh(&unknown, 1_000, 1_000 + COMPOSER_WORKSPACE_MISS_TTL_MS),
            "头还没落盘的空值过了 TTL 再问"
        );
    }

    #[test]
    fn composer_subagent_flag_reads_zero_one_and_missing() {
        let dir = temp_dir("composer-subagent");
        let db = fixture(&dir);
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO composerHeaders (composerId, workspaceId, isSubagent, value) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params!["c-sub", "ws-1", 1, "x"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO composerHeaders (composerId, workspaceId, isSubagent, value) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params!["c-parent", "ws-1", 0, "x"],
        )
        .unwrap();
        drop(conn);

        let conn = open_read_only(&db).unwrap();
        assert_eq!(composer_subagent_flag(&conn, "c-sub"), Some(true));
        assert_eq!(composer_subagent_flag(&conn, "c-parent"), Some(false));
        assert_eq!(
            composer_subagent_flag(&conn, "c-a"),
            Some(false),
            "夹具没写 isSubagent 当 0"
        );
        assert_eq!(
            composer_subagent_flag(&conn, "missing-id"),
            None,
            "无行不当子代理"
        );
        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 离线清理要按 composerId 放行 Linger 里还活着的对话。
    #[test]
    fn protected_composers_are_excluded_from_usage_and_deletion() {
        let dir = temp_dir("protected");
        let db = fixture(&dir);
        let protected: HashSet<String> = ["c-a".to_string()].into_iter().collect();

        let conn = open_read_only(&db).unwrap();
        let usage = collect_usage(&conn, &protected).unwrap();
        assert_eq!(usage["ws-1"].record_count, 1, "被保护的对话不该算进去");
        drop(conn);

        let deleted = delete_chats(&db, &["ws-1".to_string()], &protected).unwrap();
        assert_eq!(deleted, 1);
        let keys = kv_keys(&db);
        assert!(
            keys.iter().any(|k| k == "composerData:c-a"),
            "被保护的对话正文必须留着: {keys:?}"
        );
        assert!(
            !keys.iter().any(|k| k == "composerData:c-b"),
            "未保护的对话正文该删掉: {keys:?}"
        );
        assert!(
            keys.iter().any(|k| k == "inlineDiff:ws-1:d1"),
            "工作区里还留着对话时，工作区级的键不能删: {keys:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 列表把 `inlineDiff:<workspaceId>` 的体积算进了这个工作区，那清空它时就必须真删掉，
    /// 否则用户点完清理会发现「说好的空间没释放」。但只有该工作区一条对话不剩时才能动——
    /// 它是整个工作区共用的。
    #[test]
    fn emptying_a_workspace_also_drops_its_workspace_scoped_keys() {
        let dir = temp_dir("workspace-keys");
        let db = fixture(&dir);

        assert_eq!(
            delete_chats(&db, &["ws-1".to_string()], &HashSet::new()).unwrap(),
            2
        );
        let keys = kv_keys(&db);
        assert!(
            !keys.iter().any(|k| k == "inlineDiff:ws-1:d1"),
            "清空的工作区，它名下的工作区级键要一起收走: {keys:?}"
        );
        assert!(
            keys.iter().any(|k| k == "inlineDiff:ws-2:d1"),
            "没点中的工作区一个字节都不能少: {keys:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// 一份备份就是一整个全局库（真机 300MB）。不清理旧的，用户每点一次清理就多占一份，
    /// 而这个功能本身是来腾空间的。
    #[test]
    fn old_backups_are_pruned_so_they_do_not_pile_up() {
        let dir = temp_dir("backups");
        let db = fixture(&dir);

        let mut made = Vec::new();
        for _ in 0..3 {
            made.push(backup_global_db(&db).unwrap());
            // 备份名按毫秒时间戳排序，同一毫秒内连做会撞名。
            std::thread::sleep(std::time::Duration::from_millis(2));
        }

        let left: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains(BACKUP_SUFFIX))
            .collect();
        assert_eq!(left.len(), BACKUP_KEEP, "旧备份应被清掉: {left:?}");
        let newest = made.last().unwrap().file_name().unwrap().to_string_lossy();
        assert_eq!(left[0], newest, "留下的必须是最新那份");

        let _ = fs::remove_dir_all(&dir);
    }

    /// 内容寻址的共享块（`agentKv:blob:` / `composer.content.`）是数据库里的大头，但同一个
    /// blob 可能被多个对话引用。没有引用计数就按对话删 = 随机破坏别的对话，所以必须留着。
    #[test]
    fn deletion_never_touches_content_addressed_blobs() {
        let dir = temp_dir("blobs");
        let db = fixture(&dir);

        let deleted = delete_chats(
            &db,
            &["ws-1".to_string(), "ws-2".to_string()],
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(deleted, 3);

        let keys = kv_keys(&db);
        assert_eq!(
            keys,
            vec!["agentKv:blob:deadbeef", "composer.content.deadbeef"],
            "共享块之外的正文应删干净，共享块必须原样保留"
        );
        let conn = Connection::open(&db).unwrap();
        let headers: i64 = conn
            .query_row("SELECT COUNT(*) FROM composerHeaders", [], |r| r.get(0))
            .unwrap();
        assert_eq!(headers, 0);

        drop(conn);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 没点中的工作区一行都不能少。
    #[test]
    fn clearing_one_workspace_leaves_the_others_intact() {
        let dir = temp_dir("scoped");
        let db = fixture(&dir);

        assert_eq!(
            delete_chats(&db, &["ws-2".to_string()], &HashSet::new()).unwrap(),
            1
        );
        let keys = kv_keys(&db);
        assert!(keys.iter().any(|k| k == "composerData:c-a"));
        assert!(keys.iter().any(|k| k == "composerData:c-b"));
        assert!(keys.iter().any(|k| k == "inlineDiff:ws-1:d1"));
        assert!(!keys.iter().any(|k| k.contains("c-c")));
        assert!(!keys.iter().any(|k| k == "inlineDiff:ws-2:d1"));

        let _ = fs::remove_dir_all(&dir);
    }

    /// 打真库的只读验收：夹具是我照实测布局造的，这条用来确认真机上的 Cursor 库确实长这样
    /// （表在、workspaceId 能对回 workspaceStorage 目录、体积统计不为零）。只读，不写不删。
    /// 跑法：`LINGER_REAL_CURSOR_ACCEPT=1 cargo test -- --ignored real_cursor_`
    #[test]
    #[ignore = "reads the real ~/AppData Cursor db; run with LINGER_REAL_CURSOR_ACCEPT=1"]
    fn real_cursor_global_db_matches_the_assumed_layout() {
        if env::var("LINGER_REAL_CURSOR_ACCEPT").is_err() {
            return;
        }
        let db = global_db_path().expect("找不到真的 Cursor 全局库");
        let conn = open_read_only(&db).unwrap();
        assert!(has_composer_headers(&conn), "真库应有 composerHeaders 表");

        let usage = collect_usage(&conn, &HashSet::new()).unwrap();
        assert!(!usage.is_empty(), "真库里应能统计出带对话的工作区");
        let listed = usage_to_json(usage);
        let rows = listed.as_array().unwrap();
        eprintln!("[real] 工作区 {} 个", rows.len());
        for row in rows.iter().take(5) {
            eprintln!(
                "[real]   {} records={} bytes={} path={}",
                row["label"], row["recordCount"], row["bytes"], row["workspacePath"]
            );
        }
        assert!(
            rows.iter()
                .any(|r| !r["workspacePath"].as_str().unwrap_or_default().is_empty()),
            "至少要有一个 workspaceId 能对回真实文件夹，否则说明映射假设错了"
        );
        assert!(rows.iter().all(|r| r["bytes"].as_u64().unwrap_or(0) > 0));
    }

    /// 前端读 `modelName` / `maxMode` / `params`。`maxMode` 缺省必须是 `false`，
    /// 没有 selectedModels 时 `params` 是空数组而不是缺席。
    #[test]
    fn composer_model_reads_name_and_max_mode() {
        let dir = temp_dir("model");
        let db = model_fixture(
            &dir,
            &[
                (
                    "composerData:c-a",
                    r#"{"composerId":"c-a","modelConfig":{"modelName":"claude-opus-5","maxMode":true,"selectedModels":[]}}"#,
                ),
                (
                    "composerData:c-b",
                    r#"{"modelConfig":{"modelName":"default"}}"#,
                ),
            ],
        );

        let a = read_composer_model(&db, "c-a")
            .unwrap()
            .expect("应读到模型");
        assert_eq!(a["modelName"], "claude-opus-5");
        assert_eq!(a["maxMode"], true);
        assert_eq!(a["params"], json!([]));

        let b = read_composer_model(&db, "c-b")
            .unwrap()
            .expect("应读到模型");
        assert_eq!(b["modelName"], "default");
        assert_eq!(b["maxMode"], false);
        assert_eq!(b["params"], json!([]));

        let _ = fs::remove_dir_all(&dir);
    }

    /// `default` 且本会话没有具体模型时，叠 ItemTable 窗口默认；会话已是具体 id 则不覆盖。
    #[test]
    fn composer_model_resolves_default_from_window_item() {
        let dir = temp_dir("model-window-default");
        let window = r#"{"selectedModels":[{"modelId":"grok-4.6","parameters":[{"id":"effort","value":"high"},{"id":"fast","value":"false"}]}],"maxMode":false}"#;
        let other_window =
            r#"{"selectedModels":[{"modelId":"claude-opus-5","parameters":[]}],"maxMode":true}"#;
        let composer_window =
            r#"{"modelName":"default","selectedModels":[{"modelId":"composer-2.5"}]}"#;

        let inherit = model_fixture_ex(
            &dir.join("inherit"),
            &[(
                "composerData:c-default",
                r#"{"modelConfig":{"modelName":"default"}}"#,
            )],
            &[(WINDOW_DEFAULT_MODEL_KEY, window)],
        );
        let got = read_composer_model(&inherit, "c-default")
            .unwrap()
            .expect("窗口默认应顶上");
        assert_eq!(got["modelName"], "grok-4.6");
        assert_eq!(got["maxMode"], false);
        assert_eq!(
            got["params"],
            json!([{ "id": "effort", "value": "high" }, { "id": "fast", "value": "false" }])
        );

        let pinned = model_fixture_ex(
            &dir.join("pinned"),
            &[(
                "composerData:c-grok",
                r#"{"modelConfig":{"modelName":"grok-4.6","maxMode":true,"selectedModels":[{"modelId":"grok-4.6","parameters":[{"id":"effort","value":"xhigh"},{"id":"fast","value":"true"}]}]}}"#,
            )],
            &[(WINDOW_DEFAULT_MODEL_KEY, other_window)],
        );
        let got = read_composer_model(&pinned, "c-grok")
            .unwrap()
            .expect("钉死的会话不被窗口默认改掉");
        assert_eq!(got["modelName"], "grok-4.6");
        assert_eq!(got["maxMode"], true);
        assert_eq!(
            got["params"],
            json!([{ "id": "effort", "value": "xhigh" }, { "id": "fast", "value": "true" }])
        );

        let still_auto = model_fixture_ex(
            &dir.join("auto"),
            &[(
                "composerData:c-auto",
                r#"{"modelConfig":{"modelName":"default"}}"#,
            )],
            &[(WINDOW_DEFAULT_MODEL_KEY, r#"{"modelName":"default"}"#)],
        );
        let got = read_composer_model(&still_auto, "c-auto")
            .unwrap()
            .expect("窗口默认也是 default 就保持 default");
        assert_eq!(got["modelName"], "default");
        assert_eq!(got["params"], json!([]));

        let selected = model_fixture_ex(
            &dir.join("selected"),
            &[(
                "composerData:c-sel",
                r#"{"modelConfig":{"modelName":"default","selectedModels":[{"modelId":"grok-4.6","parameters":[{"id":"effort","value":"xhigh"}]}]}}"#,
            )],
            &[(WINDOW_DEFAULT_MODEL_KEY, composer_window)],
        );
        let got = read_composer_model(&selected, "c-sel")
            .unwrap()
            .expect("会话 selectedModels 优先于窗口默认");
        assert_eq!(got["modelName"], "grok-4.6");
        assert_eq!(got["params"], json!([{ "id": "effort", "value": "xhigh" }]));

        let _ = fs::remove_dir_all(&dir);
    }

    /// 档位在 `selectedModels[0].parameters`；`modelName` 空时退回 `modelId`。
    #[test]
    fn composer_model_reads_params_and_falls_back_to_selected_id() {
        let dir = temp_dir("model-params");
        let db = model_fixture(
            &dir,
            &[
                (
                    "composerData:c-params",
                    r#"{"modelConfig":{"modelName":"grok-4.6","maxMode":true,"selectedModels":[{"modelId":"grok-4.6","parameters":[{"id":"effort","value":"xhigh"},{"id":"fast","value":"true"},{"id":"","value":"x"},{"id":"skip","value":""}]}]}}"#,
                ),
                (
                    "composerData:c-id-only",
                    r#"{"modelConfig":{"modelName":"  ","selectedModels":[{"modelId":"claude-opus-5","parameters":[{"id":"thinking","value":"true"}]}]}}"#,
                ),
            ],
        );

        let a = read_composer_model(&db, "c-params")
            .unwrap()
            .expect("应读到带参数的模型");
        assert_eq!(a["modelName"], "grok-4.6");
        assert_eq!(a["maxMode"], true);
        assert_eq!(
            a["params"],
            json!([{ "id": "effort", "value": "xhigh" }, { "id": "fast", "value": "true" }])
        );

        let b = read_composer_model(&db, "c-id-only")
            .unwrap()
            .expect("只有 modelId 也应读到");
        assert_eq!(b["modelName"], "claude-opus-5");
        assert_eq!(b["params"], json!([{ "id": "thinking", "value": "true" }]));

        let _ = fs::remove_dir_all(&dir);
    }

    /// 这条命令是被秒级轮询的：草稿对话、正文还没落盘、`modelConfig` 尚未写入都属常态。
    /// 这些情况必须回 `None` 让标题栏显示空，而不是每隔几秒抛一次异常。
    #[test]
    fn absent_model_is_none_rather_than_an_error() {
        let dir = temp_dir("model-absent");
        let db = model_fixture(
            &dir,
            &[
                ("composerData:c-empty", r#"{"composerId":"c-empty"}"#),
                (
                    "composerData:c-blank",
                    r#"{"modelConfig":{"modelName":"  "}}"#,
                ),
            ],
        );

        // Cursor 给草稿态留的那一行：键在、值是 SQL NULL。真机上就叫
        // `composerData:empty-state-draft`，即「刚开一个新对话」的常态。
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES ('composerData:c-null', NULL)",
            [],
        )
        .unwrap();
        drop(conn);

        for (id, why) in [
            ("c-missing", "根本没有这一行"),
            ("c-null", "键在但值是 NULL（草稿态）"),
            ("c-empty", "有正文但没有 modelConfig"),
            ("c-blank", "模型名是空白"),
        ] {
            assert!(
                read_composer_model(&db, id).unwrap().is_none(),
                "{why} 时应回 None"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    /// 打真库的只读验收：模型这条契约整个是从混淆前端反推的，用它确认真机上
    /// `composerData:<id>.modelConfig.modelName` 确实取得到。
    /// 跑法：`LINGER_REAL_CURSOR_ACCEPT=1 cargo test -- --ignored real_cursor_`
    #[test]
    #[ignore = "reads the real ~/AppData Cursor db; run with LINGER_REAL_CURSOR_ACCEPT=1"]
    fn real_cursor_composer_model_is_readable() {
        if env::var("LINGER_REAL_CURSOR_ACCEPT").is_err() {
            return;
        }
        let db = global_db_path().expect("找不到真的 Cursor 全局库");
        let conn = open_read_only(&db).unwrap();
        let ids: Vec<String> = {
            let mut stmt = conn
                .prepare(
                    "SELECT composerId FROM composerHeaders ORDER BY lastUpdatedAt DESC LIMIT 20",
                )
                .unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            rows.map(Result::unwrap).collect()
        };
        drop(conn);

        let found: Vec<Value> = ids
            .iter()
            .filter_map(|id| read_composer_model(&db, id).unwrap())
            .collect();
        for model in found.iter().take(3) {
            eprintln!("[real]   {model}");
        }
        assert!(
            !found.is_empty(),
            "最近 {} 个对话一个模型都读不出来，说明 composerData.modelConfig 的假设错了",
            ids.len()
        );
        assert!(found
            .iter()
            .all(|m| m["modelName"].as_str().is_some_and(|s| !s.is_empty())));
    }

    #[test]
    fn export_writes_markdown_and_neutralises_path_separators() {
        let dir = temp_dir("export");
        fs::create_dir_all(&dir).unwrap();
        let out = cursor_export_agent_transcript(Payload(Some(json!({
            "sessionId": "s-1",
            "destDir": normalize_path(&dir),
            "fileName": "a/b:c.md",
            "lingerMessages": [
                { "role": "user", "body": "问题" },
                { "role": "assistant", "body": "回答" }
            ]
        }))))
        .unwrap();

        let path = PathBuf::from(out.as_str().unwrap());
        assert_eq!(path.file_name().unwrap().to_string_lossy(), "a_b_c.md");
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("## user\n\n问题"), "{body}");
        assert!(body.contains("## assistant\n\n回答"), "{body}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn adopting_two_minted_sessions_leaves_one_stamped_composer() {
        let dir = temp_dir("adopt-minted");
        let store = crate::store::Store::load(dir.clone());
        let real = "fba3737d-177d-49ee-bdbb-e1ee06a0e734";
        store
            .op_append_message("mcp-66028-66", "assistant".into(), "第一条".into(), true)
            .unwrap();
        store
            .op_append_message("mcp-66028-67", "assistant".into(), "第二条".into(), true)
            .unwrap();
        let workspace = "C:/lcc/workspace/xianyu-automatic-delivery";
        assert!(adopt_minted_session(
            &store,
            "mcp-66028-66",
            real,
            Some(workspace)
        ));
        assert!(adopt_minted_session(
            &store,
            "mcp-66028-67",
            real,
            Some(workspace)
        ));
        assert!(!store.knows_session("mcp-66028-66"));
        assert!(!store.knows_session("mcp-66028-67"));
        assert!(store.knows_session(real));
        assert_eq!(store.session_workspace(real).as_deref(), Some(workspace));
        assert_eq!(
            store.session_workspace_source(real).as_deref(),
            Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE)
        );
        let bodies = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == real)
                .map(|session| {
                    session
                        .messages
                        .iter()
                        .map(|message| message.body.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
        assert_eq!(bodies, vec!["第一条".to_string(), "第二条".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }
}
