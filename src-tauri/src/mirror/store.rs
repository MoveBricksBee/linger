//! 从 Cursor 的全局库里按 composerId 读气泡。
//!
//! **只读，一个字都不改**，与 `commands::cursor_chats` 同一套约束。
//!
//! 两条实测出来的性质决定了这里的写法：
//!
//! 1. `cursorDiskKV(key TEXT UNIQUE …)` 的唯一索引让**前缀范围查询走 SEARCH 而不是 SCAN**。
//!    实测 1573 个气泡「只取 key」1.5 ms、「取 key+value」13 MB / 141 ms。
//!    所以增量轮询必须先只查 key，差集之后才去取正文。
//! 2. **绝不能用 `immutable=1` 打开**。那等于告诉 SQLite 这个文件永不改变，
//!    于是整个 WAL 被跳过，只看得到上一次 checkpoint 之前的旧数据——
//!    表现成「Cursor 根本不落库」，而本机 WAL 有 5 MB、随时在被写。
//!    普通的 `SQLITE_OPEN_READ_ONLY` 是对的，别去「优化」它。

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

/// 等 Cursor 放锁的时长。缺省 busy_timeout = 0 会让 Cursor 随手一次写入就把我们撞成
/// `database is locked`，而这里是每秒都要跑的热路径。
const BUSY_TIMEOUT: Duration = Duration::from_secs(3);

/// 气泡来源。抽成 trait 是为了让解析与轮询逻辑离线可测——
/// 单测不该依赖本机真有一个 1.5 GB 的 Cursor 库。
pub trait BubbleSource: Send + Sync {
    /// 只取 key。增量轮询的热路径，每秒都会走。
    fn list_bubble_ids(&self, composer_id: &str) -> Result<Vec<String>, String>;

    /// 按需取正文。只对新出现的 id 调。
    fn fetch_bubbles(
        &self,
        composer_id: &str,
        ids: &[String],
    ) -> Result<Vec<(String, Value)>, String>;

    /// 对话头（`composerData:<id>`）里活性探针要看的三个字段：`status` /
    /// `lastUpdatedAt` / `conversationCheckpointLastUpdatedAt`，装在一个对象里回来。
    /// `Ok(None)` = 库里没有这个头、值是 NULL 或不是合法 JSON。
    ///
    /// 只在「有工具还没落定」那一拍才问，拿来判这一轮是不是已经被中止
    /// （见 `liveness::abort_moment`）。**不搬整份头**：本机最大的头 475 KB
    /// （`fullConversationHeadersOnly` 上千条），整份读回来解析一次 4–6 ms，
    /// `json_extract` 只抠三个字段 0.8 ms——这是每秒一拍的热路径。
    ///
    /// 缺省实现回 `None`：读不到头就是「不知道」，探针维持原判，所以不实现它的
    /// 气泡源行为一字不变。
    fn fetch_header_facts(&self, composer_id: &str) -> Result<Option<Value>, String> {
        let _ = composer_id;
        Ok(None)
    }

    /// 「库自上次问起有没有被别人写过」的凭据。同一来源两次返回**不同的值** ⇔ 中间有别的连接
    /// 提交过；相同 ⇔ 一个字节都没变，这一拍连 key 查询都不必发。
    ///
    /// 只保证「变了就不同」，不保证单调，也不保证跨连接可比——调用方只做相等比较。
    /// `Ok(None)` = 这个来源答不上来，调用方按「不知道、照旧查」处理，所以不实现它的
    /// 气泡源行为一字不变。
    fn data_version(&self) -> Result<Option<i64>, String> {
        Ok(None)
    }
}

/// External sources still work on machines without a Cursor installation.
pub struct UnavailableBubbles;

impl BubbleSource for UnavailableBubbles {
    fn list_bubble_ids(&self, _: &str) -> Result<Vec<String>, String> {
        Err("没有可用的 Cursor 过程数据源".into())
    }
    fn fetch_bubbles(&self, _: &str, _: &[String]) -> Result<Vec<(String, Value)>, String> {
        Err("没有可用的 Cursor 过程数据源".into())
    }
}

/// 活性探针读的三个头字段，按这个顺序从 `json_extract` 的多路径结果里取。
const HEADER_FACT_FIELDS: [&str; 3] = [
    "status",
    "lastUpdatedAt",
    "conversationCheckpointLastUpdatedAt",
];

/// `json_extract(value, '$.a', '$.b', '$.c')` 回的是一个 JSON 数组文本；缺的键是 null。
/// 拼回按字段名索引的对象，调用方就不用知道顺序。数组形状不对（不是三个元素）= 不知道。
fn header_facts_from_row(raw: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let items = parsed.as_array()?;
    if items.len() != HEADER_FACT_FIELDS.len() {
        return None;
    }
    let mut out = serde_json::Map::new();
    for (name, item) in HEADER_FACT_FIELDS.iter().zip(items) {
        if !item.is_null() {
            out.insert((*name).to_string(), item.clone());
        }
    }
    Some(Value::Object(out))
}

/// `bubbleId:<composerId>:` 与它的上界。`;` 是 `:` 的下一个 ASCII 字符，
/// 于是 `[前缀, 上界)` 正好圈住这个对话的全部气泡，且两端都能用索引。
fn range_of(composer_id: &str) -> (String, String) {
    (
        format!("bubbleId:{composer_id}:"),
        format!("bubbleId:{composer_id};"),
    )
}

fn bubble_id_of(key: &str) -> Option<&str> {
    key.rsplit_once(':').map(|(_, id)| id)
}

#[derive(Default)]
pub(crate) struct CursorExchange {
    pub user_key: String,
    pub user: String,
    pub answer: Option<String>,
}

pub struct SqliteBubbles {
    db: PathBuf,
    /// 连着不放。每秒重开一次连接，就是每秒把 1.5 GB 的库重走一遍
    /// 文件打开 + WAL 索引映射，而这是热路径上唯一不必要的固定开销。
    ///
    /// 留着它**不会**挡住 Cursor 自己的 checkpoint：autocommit 下两条语句之间
    /// 不持有任何读事务，只在单条查询执行的那一瞬间加读锁。
    conn: Mutex<Option<Connection>>,
}

impl SqliteBubbles {
    pub fn new(db: impl Into<PathBuf>) -> Self {
        Self {
            db: db.into(),
            conn: Mutex::new(None),
        }
    }

    /// Cursor 的全局库。对话**不在**工作区库里——这一条 `cursor_chats` 已经实测过。
    pub fn default_path() -> Option<PathBuf> {
        let base = if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from)
        } else if cfg!(target_os = "macos") {
            std::env::var_os("HOME").map(|h| {
                PathBuf::from(h)
                    .join("Library")
                    .join("Application Support")
            })
        } else {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))
        }?;
        Some(
            base.join("Cursor")
                .join("User")
                .join("globalStorage")
                .join("state.vscdb"),
        )
    }

    fn open(&self) -> Result<Connection, String> {
        let conn = Connection::open_with_flags(
            &self.db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(|e| format!("打不开 Cursor 库 {}: {e}", self.db.display()))?;
        conn.busy_timeout(BUSY_TIMEOUT)
            .map_err(|e| format!("设置 busy_timeout 失败: {e}"))?;
        Ok(conn)
    }

    /// Return the latest real user message and the latest visible answer
    /// following it. Tool and thinking payloads stay in Cursor's database.
    pub(crate) fn latest_exchange(&self, composer: &str) -> Result<CursorExchange, String> {
        let (lo, hi) = range_of(composer);
        self.with_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT json_extract(value,'$.type'), json_extract(value,'$.text'), key FROM cursorDiskKV
                 WHERE key >= ?1 AND key < ?2 AND json_valid(value)
                   AND (json_extract(value,'$.type') = 1 OR
                        (json_extract(value,'$.type') = 2 AND json_extract(value,'$.capabilityType') IS NULL))
                   AND json_type(value,'$.text') = 'text'
                 ORDER BY json_extract(value,'$.createdAt') DESC, rowid DESC"
            ).map_err(|e| e.to_string())?;
            let mut rows = stmt.query([lo, hi]).map_err(|e| e.to_string())?;
            let mut answer = None;
            while let Some(row) = rows.next().map_err(|e| e.to_string())? {
                let kind: i64 = row.get(0).map_err(|e| e.to_string())?;
                let body: String = row.get(1).map_err(|e| e.to_string())?;
                if body.trim().is_empty() { continue; }
                if kind == 1 {
                    if let Some(user) = super::model::user_text(&body) {
                        let user_key = row.get(2).map_err(|e| e.to_string())?;
                        return Ok(CursorExchange { user_key, user, answer });
                    }
                } else if answer.is_none() {
                    answer = Some(body);
                }
            }
            Ok(CursorExchange::default())
        })
    }

    /// 借缓存的连接跑一段查询，跑砸了就把它扔掉、下次重开。
    ///
    /// 扔掉这一步是必要的：Cursor 换库、句柄失效之类的情况下，
    /// 一个坏连接会让过程镜像永久瘫着，而重开的代价只是偶尔多花几毫秒。
    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
        let mut slot = self.conn.lock().unwrap();
        if slot.is_none() {
            *slot = Some(self.open()?);
        }
        let result = f(slot.as_ref().expect("上一行刚放进去"));
        if result.is_err() {
            *slot = None;
        }
        result
    }
}

impl BubbleSource for SqliteBubbles {
    fn list_bubble_ids(&self, composer_id: &str) -> Result<Vec<String>, String> {
        let (lo, hi) = range_of(composer_id);
        self.with_conn(|conn| {
            // `prepare_cached` 让这条每秒都要跑的语句只编译一次。
            let mut stmt = conn
                .prepare_cached("SELECT key FROM cursorDiskKV WHERE key >= ?1 AND key < ?2")
                .map_err(|e| format!("准备查询失败: {e}"))?;
            let rows = stmt
                .query_map([&lo, &hi], |row| row.get::<_, String>(0))
                .map_err(|e| format!("查气泡键失败: {e}"))?;
            let mut out = Vec::new();
            for row in rows {
                let key = row.map_err(|e| format!("读气泡键失败: {e}"))?;
                if let Some(id) = bubble_id_of(&key) {
                    out.push(id.to_string());
                }
            }
            Ok(out)
        })
    }

    fn fetch_bubbles(
        &self,
        composer_id: &str,
        ids: &[String],
    ) -> Result<Vec<(String, Value)>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare_cached("SELECT value FROM cursorDiskKV WHERE key = ?1")
                .map_err(|e| format!("准备查询失败: {e}"))?;
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                let key = format!("bubbleId:{composer_id}:{id}");
                // 单个气泡读不出来（刚被删、撞上写锁、或不是 JSON）不该让整轮轮询失败。
                // 这里只是跳过它，**由调用方按「没回来的」重试**——
                // 光跳过而照样记进 `seen` 的话就没有下一轮了，那一步会永远丢。
                let raw: Option<String> = stmt.query_row([&key], |row| row.get(0)).ok();
                if let Some(parsed) = raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()) {
                    out.push((id.clone(), parsed));
                }
            }
            Ok(out)
        })
    }

    fn fetch_header_facts(&self, composer_id: &str) -> Result<Option<Value>, String> {
        let key = format!("composerData:{composer_id}");
        self.with_conn(|conn| {
            // `json_valid` 守在前面：值不是合法 JSON 时 `json_extract` 会**报错**而不是回 NULL，
            // 报错会让 `with_conn` 把连接扔掉、每拍重开。CASE 是惰性求值，不合法就直接 NULL。
            // 键在、值是 SQL NULL 也是真实形态（`cursor_chats` 实测过
            // `composerData:empty-state-draft`），同样落到 NULL。
            let mut stmt = conn
                .prepare_cached(
                    "SELECT CASE WHEN json_valid(value) THEN json_extract(value, \
                     '$.status', '$.lastUpdatedAt', '$.conversationCheckpointLastUpdatedAt') END \
                     FROM cursorDiskKV WHERE key = ?1",
                )
                .map_err(|e| format!("准备查询失败: {e}"))?;
            let raw: Option<Option<String>> = stmt.query_row([&key], |row| row.get(0)).ok();
            Ok(raw.flatten().and_then(|r| header_facts_from_row(&r)))
        })
    }

    /// `PRAGMA data_version`：同一连接上两次取值不同 ⇔ 中间有**别的连接**提交过
    /// （跨进程、WAL 下都成立；自己连接的写入不计，而我们只读）。读的是 wal-index /
    /// 文件头的变更计数，微秒级、不扫表——这就是它能挡在每拍 key 查询前面的理由。
    ///
    /// 连接被 `with_conn` 因错误扔掉重开后，新连接给的是另一条基线，与旧值必然不等；
    /// 调用方按「变了」处理，代价只是多查一拍。
    fn data_version(&self) -> Result<Option<i64>, String> {
        self.with_conn(|conn| {
            conn.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
                .map(Some)
                .map_err(|e| format!("读 data_version 失败: {e}"))
        })
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;

    use super::*;

    /// 内存气泡源。测试往里塞 JSON，被测代码照常走增量那套。
    pub struct FakeBubbles {
        bubbles: Mutex<BTreeMap<String, BTreeMap<String, Value>>>,
        pub list_calls: Mutex<usize>,
        pub fetch_calls: Mutex<usize>,
        /// 每次 `fetch_bubbles` 实际被问到的 id 数，按调用顺序记。用来验分批。
        pub fetch_sizes: Mutex<Vec<usize>>,
        /// 设上就让读库失败。Cursor 正在写的时候 `database is locked` 是常态，
        /// 而「报错」与「从报错里恢复」两条路都得测得到。
        pub fail: Mutex<Option<String>>,
        /// 这些 id 列得出键、取不到正文——真实里对应撞上写锁、刚被删、正文不是 JSON。
        /// `fetch_bubbles` 对它们静默跳过，正是「丢步」那条路的入口。
        pub swallow: Mutex<BTreeSet<String>>,
        /// 各对话的头（`composerData:<id>`）。没设 = 库里没有这个头。
        /// 测试里整份塞进来，`fetch_header_facts` 原样回——真实实现只回三个字段，
        /// 多带字段对调用方是超集，无害。
        headers: Mutex<BTreeMap<String, Value>>,
        pub header_calls: Mutex<usize>,
        /// 库的「版本」：每次 `insert` 自增，对应真库里别的连接提交一次。
        /// `None` = 这个来源答不上来（模拟不实现 `data_version` 的气泡源）。
        pub version: Mutex<Option<i64>>,
        pub version_calls: Mutex<usize>,
    }

    impl Default for FakeBubbles {
        fn default() -> Self {
            Self {
                bubbles: Mutex::new(BTreeMap::new()),
                list_calls: Mutex::new(0),
                fetch_calls: Mutex::new(0),
                fetch_sizes: Mutex::new(Vec::new()),
                fail: Mutex::new(None),
                swallow: Mutex::new(BTreeSet::new()),
                headers: Mutex::new(BTreeMap::new()),
                header_calls: Mutex::new(0),
                version: Mutex::new(Some(1)),
                version_calls: Mutex::new(0),
            }
        }
    }

    impl FakeBubbles {
        pub fn insert(&self, composer_id: &str, bubble_id: &str, value: Value) {
            self.bubbles
                .lock()
                .unwrap()
                .entry(composer_id.to_string())
                .or_default()
                .insert(bubble_id.to_string(), value);
            if let Some(v) = self.version.lock().unwrap().as_mut() {
                *v += 1;
            }
        }

        pub fn set_header(&self, composer_id: &str, header: Value) {
            self.headers
                .lock()
                .unwrap()
                .insert(composer_id.to_string(), header);
        }

        pub fn swallow(&self, bubble_id: &str) {
            self.swallow.lock().unwrap().insert(bubble_id.to_string());
        }

        pub fn stop_swallowing(&self) {
            self.swallow.lock().unwrap().clear();
        }
    }

    impl BubbleSource for FakeBubbles {
        fn list_bubble_ids(&self, composer_id: &str) -> Result<Vec<String>, String> {
            *self.list_calls.lock().unwrap() += 1;
            if let Some(err) = self.fail.lock().unwrap().clone() {
                return Err(err);
            }
            Ok(self
                .bubbles
                .lock()
                .unwrap()
                .get(composer_id)
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default())
        }

        fn fetch_bubbles(
            &self,
            composer_id: &str,
            ids: &[String],
        ) -> Result<Vec<(String, Value)>, String> {
            *self.fetch_calls.lock().unwrap() += 1;
            self.fetch_sizes.lock().unwrap().push(ids.len());
            if let Some(err) = self.fail.lock().unwrap().clone() {
                return Err(err);
            }
            let swallow = self.swallow.lock().unwrap();
            let all = self.bubbles.lock().unwrap();
            let Some(map) = all.get(composer_id) else {
                return Ok(Vec::new());
            };
            Ok(ids
                .iter()
                .filter(|id| !swallow.contains(*id))
                .filter_map(|id| map.get(id).map(|v| (id.clone(), v.clone())))
                .collect())
        }

        fn fetch_header_facts(&self, composer_id: &str) -> Result<Option<Value>, String> {
            *self.header_calls.lock().unwrap() += 1;
            if let Some(err) = self.fail.lock().unwrap().clone() {
                return Err(err);
            }
            Ok(self
                .headers
                .lock()
                .unwrap()
                .get(composer_id)
                .cloned()
                .filter(Value::is_object))
        }

        fn data_version(&self) -> Result<Option<i64>, String> {
            *self.version_calls.lock().unwrap() += 1;
            if let Some(err) = self.fail.lock().unwrap().clone() {
                return Err(err);
            }
            Ok(*self.version.lock().unwrap())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_range_covers_exactly_one_composer() {
        let (lo, hi) = range_of("abc-123");
        assert_eq!(lo, "bubbleId:abc-123:");
        assert_eq!(hi, "bubbleId:abc-123;");
        // `;` 紧跟在 `:` 之后，所以这个半开区间圈全了自己这个对话的全部气泡。
        assert!(lo < hi);
        assert!("bubbleId:abc-123:0000" >= lo.as_str());
        assert!("bubbleId:abc-123:ffff" < hi.as_str());

        // 别的对话一个都不能落进来，两侧各挡一边——挡它们的**不是同一个边界**：
        // `abc-1234` 里 '4' < ':'，所以它整个排在 lo 之下，靠下界挡；
        // `abc-12` 里 ':' > '3'，所以它整个排在 hi 之上，靠上界挡。
        assert!(
            "bubbleId:abc-1234:0000" < lo.as_str(),
            "更长的 id 该被下界挡住"
        );
        assert!(
            "bubbleId:abc-12:0000" >= hi.as_str(),
            "更短的 id 该被上界挡住"
        );
    }

    #[test]
    fn the_bubble_id_is_the_last_segment_of_the_key() {
        assert_eq!(bubble_id_of("bubbleId:comp-1:bub-9"), Some("bub-9"));
        assert_eq!(bubble_id_of("nocolon"), None);
    }

    #[test]
    fn workflow_exchange_distinguishes_repeated_user_bubbles_and_private_activity() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT)").unwrap();
        let source = SqliteBubbles { db: PathBuf::new(), conn: Mutex::new(Some(conn)) };
        let insert = |key: &str, value: serde_json::Value| {
            source.with_conn(|db| db.execute("INSERT INTO cursorDiskKV VALUES (?1, ?2)",
                rusqlite::params![key, value.to_string()]).map_err(|e| e.to_string())).unwrap();
        };
        insert("bubbleId:c:u1", serde_json::json!({"type":1,"text":"continue"}));
        insert("bubbleId:c:a1", serde_json::json!({"type":2,"text":"visible"}));
        insert("bubbleId:c:tool", serde_json::json!({"type":2,"text":"private","capabilityType":30}));
        let active = source.latest_exchange("c").unwrap();
        assert_eq!(active.answer.as_deref(), Some("visible"));
        insert("bubbleId:c:u2", serde_json::json!({"type":1,"text":"continue"}));
        insert("bubbleId:other:a2", serde_json::json!({"type":2,"text":"another composer"}));
        let manual = source.latest_exchange("c").unwrap();
        assert_eq!(manual.user, active.user);
        assert_ne!(manual.user_key, active.user_key);
        assert!(manual.answer.is_none());
    }

    #[test]
    fn header_facts_are_rebuilt_from_the_extract_array_by_name() {
        let facts = header_facts_from_row(r#"["aborted",1788689153826,1788689118699]"#).unwrap();
        assert_eq!(facts["status"], "aborted");
        assert_eq!(facts["lastUpdatedAt"], 1_788_689_153_826_i64);
        assert_eq!(
            facts["conversationCheckpointLastUpdatedAt"],
            1_788_689_118_699_i64
        );

        // 缺的键在数组里是 null，对象里就不该有这个键——`abort_moment` 靶的是「字段缺失」。
        let partial = header_facts_from_row(r#"[null,1788689153826,null]"#).unwrap();
        assert!(partial.get("status").is_none());
        assert!(partial.get("conversationCheckpointLastUpdatedAt").is_none());
        assert_eq!(partial["lastUpdatedAt"], 1_788_689_153_826_i64);

        assert!(header_facts_from_row("not json").is_none());
        assert!(
            header_facts_from_row(r#"{"status":"aborted"}"#).is_none(),
            "不是数组"
        );
        assert!(
            header_facts_from_row(r#"["aborted",1]"#).is_none(),
            "元素数对不上"
        );
    }

    /// 对着真 SQLite 走一遍：合法头抠出三个字段；值是 NULL、值不是 JSON、键不存在都回 None
    /// 而**不报错**——报错会让 `with_conn` 把缓存连接扔掉、每拍重开。
    #[test]
    fn header_facts_come_from_json_extract_and_never_error_on_junk() {
        let dir = std::env::temp_dir().join(format!(
            "linger-header-facts-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.vscdb");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);")
                .unwrap();
            for (key, value) in [
                (
                    "composerData:c-aborted",
                    Some(
                        r#"{"status":"aborted","lastUpdatedAt":1788689153826,"conversationCheckpointLastUpdatedAt":1788689118699,"fullConversationHeadersOnly":[{"bubbleId":"x"}]}"#,
                    ),
                ),
                ("composerData:c-thin", Some(r#"{"name":"没有那三个字段"}"#)),
                ("composerData:c-null", None),
                ("composerData:c-junk", Some("this is not json")),
            ] {
                conn.execute(
                    "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                    rusqlite::params![key, value],
                )
                .unwrap();
            }
        }
        let source = SqliteBubbles::new(&db);

        let facts = source
            .fetch_header_facts("c-aborted")
            .unwrap()
            .expect("合法头");
        assert_eq!(facts["status"], "aborted");
        assert_eq!(facts["lastUpdatedAt"], 1_788_689_153_826_i64);
        assert_eq!(
            facts["conversationCheckpointLastUpdatedAt"],
            1_788_689_118_699_i64
        );
        assert!(
            facts.get("fullConversationHeadersOnly").is_none(),
            "只抠三个字段，整份头不该搬回来"
        );

        let thin = source
            .fetch_header_facts("c-thin")
            .unwrap()
            .expect("合法但缺字段的头");
        assert!(thin.get("status").is_none());
        assert!(thin.get("lastUpdatedAt").is_none());

        assert_eq!(
            source.fetch_header_facts("c-null").unwrap(),
            None,
            "值是 SQL NULL"
        );
        assert_eq!(
            source.fetch_header_facts("c-junk").unwrap(),
            None,
            "值不是 JSON 也不报错"
        );
        assert_eq!(
            source.fetch_header_facts("c-missing").unwrap(),
            None,
            "键不存在"
        );
        // 连接还活着（上面几次都没把它扔掉）：再读一次合法头照常。
        assert!(source.fetch_header_facts("c-aborted").unwrap().is_some());

        drop(source);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `data_version` 是每拍 key 查询前面那道闸，闸的语义得对着真 SQLite 钉死：
    /// **别的连接**提交了才变，自己连读多次不变。反了的话要么每拍白查（闸不关），
    /// 要么 Cursor 写了我们看不见（闸关死）——后者在界面上就是「镜像不动了」。
    #[test]
    fn data_version_changes_only_when_another_connection_commits() {
        let dir = std::env::temp_dir().join(format!(
            "linger-data-version-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.vscdb");
        let writer = Connection::open(&db).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL; \
                 CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);",
            )
            .unwrap();
        let source = SqliteBubbles::new(&db);

        let first = source.data_version().unwrap().expect("真库答得上来");
        let again = source.data_version().unwrap().unwrap();
        assert_eq!(first, again, "没人写，连问两次得一样，否则闸永远关不上");

        writer
            .execute(
                "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                rusqlite::params!["bubbleId:c1:b1", r#"{"type":2,"text":"x"}"#],
            )
            .unwrap();
        let after_write = source.data_version().unwrap().unwrap();
        assert_ne!(
            first, after_write,
            "别的连接提交了，值必须变，否则 Cursor 写了我们看不见"
        );

        // 变过之后再稳住：闸能重新关上。
        assert_eq!(after_write, source.data_version().unwrap().unwrap());

        drop(writer);
        drop(source);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 随便找一个有气泡的对话：直接从键上把 composerId 切出来。
    #[cfg(test)]
    fn any_composer_id(source: &SqliteBubbles) -> Option<String> {
        let conn = source.open().ok()?;
        conn.query_row(
            "SELECT substr(key, 10, 36) FROM cursorDiskKV WHERE key LIKE 'bubbleId:%' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .ok()
    }

    /// 量一下「每轮重开连接」与「连着不放」到底差多少。
    ///
    /// 这条不断言绝对耗时——本机磁盘、库有多大、Cursor 当时在不在写都会晃。
    /// 它只钉住方向：复用不该比重开慢。数字打在 `--nocapture` 里给人看。
    ///
    /// ```text
    /// cargo test -p linger --bin linger \
    ///   mirror::store::tests::keeping_the_connection_open_beats_reopening_it_every_tick \
    ///   -- --ignored --exact --nocapture
    /// ```
    #[test]
    #[ignore = "依赖本机真实的 Cursor 库"]
    fn keeping_the_connection_open_beats_reopening_it_every_tick() {
        use std::time::Instant;

        let Some(path) = SqliteBubbles::default_path().filter(|p| p.exists()) else {
            eprintln!("本机没有 Cursor 库，跳过");
            return;
        };
        let kept = SqliteBubbles::new(&path);
        let Some(composer_id) = any_composer_id(&kept) else {
            eprintln!("库里一个气泡都没有，跳过");
            return;
        };

        const ROUNDS: u32 = 30;
        // 预热一次，别把第一次的页缓存缺失算进去。
        let _ = kept.list_bubble_ids(&composer_id);

        let started = Instant::now();
        for _ in 0..ROUNDS {
            kept.list_bubble_ids(&composer_id).expect("列气泡");
        }
        let with_cache = started.elapsed();

        let started = Instant::now();
        for _ in 0..ROUNDS {
            // 每轮换一个新实例 = 每轮重开一次连接，也就是改之前的行为。
            SqliteBubbles::new(&path)
                .list_bubble_ids(&composer_id)
                .expect("列气泡");
        }
        let reopening = started.elapsed();

        eprintln!(
            "{ROUNDS} 轮「只查 key」：连着不放 {:?}（{:?}/轮），每轮重开 {:?}（{:?}/轮）",
            with_cache,
            with_cache / ROUNDS,
            reopening,
            reopening / ROUNDS
        );
        assert!(
            with_cache <= reopening,
            "复用连接反而更慢了，说明这个优化的前提不成立"
        );
    }

    /// 探针：**气泡第一次出现之后，Cursor 还会不会回写它？**
    ///
    /// 这一条决定增量策略成不成立。我们的轮询按 id 差集只取新键、每个气泡只读一次，
    /// 于是「工具跑完补上 `status`」「思考文本边想边追加」这类回写会全部看不见——
    /// 界面上那一步会永远冻在第一次读到的样子（比如一个转不完的进行中）。
    ///
    /// 跑法（**要一边跑一边让 Cursor 真的在干活**）：
    ///
    /// ```text
    /// cargo test -p linger --bin linger \
    ///   mirror::store::tests::do_bubbles_get_rewritten_after_they_first_appear \
    ///   -- --ignored --exact --nocapture
    /// ```
    #[test]
    #[ignore = "依赖本机 Cursor 正在跑一个对话"]
    fn do_bubbles_get_rewritten_after_they_first_appear() {
        use std::collections::hash_map::DefaultHasher;
        use std::collections::BTreeMap;
        use std::hash::{Hash, Hasher};

        let Some(path) = SqliteBubbles::default_path().filter(|p| p.exists()) else {
            eprintln!("本机没有 Cursor 库，跳过");
            return;
        };
        let source = SqliteBubbles::new(&path);

        // 全表的键 → 每个对话有多少个气泡。两次之间涨了的那个对话就是活的。
        let census = || -> BTreeMap<String, usize> {
            let conn = source.open().expect("打开库");
            let mut stmt = conn
                .prepare(
                    "SELECT key FROM cursorDiskKV WHERE key >= 'bubbleId:' AND key < 'bubbleId;'",
                )
                .expect("准备查询");
            let mut out: BTreeMap<String, usize> = BTreeMap::new();
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .expect("查键");
            for row in rows.flatten() {
                // `bubbleId:<composer>:<bubble>`
                if let Some(rest) = row.strip_prefix("bubbleId:") {
                    if let Some((composer, _)) = rest.split_once(':') {
                        *out.entry(composer.to_string()).or_insert(0) += 1;
                    }
                }
            }
            out
        };

        // 选谁来盯：这段时间里**新长出气泡最多**的那个对话。
        // 「有个 loading 的工具」不能当活跃的判据——老对话里会留下永远停在 loading 的残骸
        // （实测某个 1463 气泡的对话就有一个），盯上它等于盯了一具尸体。
        // 一直等到真有对话在长气泡为止。不重试的话，census 那几秒很容易正好落在
        // 「一次长工具调用正跑着」的空档里——那期间一个新气泡都不会出现，
        // 于是探针以为全场都闲着就退了。
        let mut previous = census();
        let mut picked = None;
        for _ in 0..25 {
            std::thread::sleep(Duration::from_secs(2));
            let now = census();
            if let Some((id, _)) = now
                .iter()
                .max_by_key(|(id, n)| n.saturating_sub(previous.get(*id).copied().unwrap_or(0)))
                .filter(|(id, n)| **n > previous.get(*id).copied().unwrap_or(0))
            {
                picked = Some(id.clone());
                break;
            }
            previous = now;
        }
        let Some(composer_id) = picked else {
            eprintln!("等了 50 秒也没见哪个对话在长气泡——让 Cursor 跑点活再来");
            return;
        };
        let composer_id = &composer_id;
        eprintln!("盯上活跃对话 {}…", &composer_id[..8.min(composer_id.len())]);

        let digest_all = || -> BTreeMap<String, u64> {
            let ids = source.list_bubble_ids(composer_id).expect("列气泡");
            source
                .fetch_bubbles(composer_id, &ids)
                .expect("取气泡")
                .into_iter()
                .map(|(id, value)| {
                    let mut hasher = DefaultHasher::new();
                    value.to_string().hash(&mut hasher);
                    (id, hasher.finish())
                })
                .collect()
        };

        let first = digest_all();
        std::thread::sleep(Duration::from_secs(8));
        let second = digest_all();

        let rewritten: Vec<&String> = first
            .iter()
            .filter(|(id, hash)| second.get(*id).is_some_and(|now| now != *hash))
            .map(|(id, _)| id)
            .collect();
        let added = second.len().saturating_sub(first.len());

        eprintln!(
            "8 秒里：原有 {} 个气泡，新增 {}，**被回写 {}**",
            first.len(),
            added,
            rewritten.len()
        );
        for id in rewritten.iter().take(5) {
            eprintln!("  回写过的气泡 {id}");
        }
        eprintln!(
            "结论：{}",
            if rewritten.is_empty() {
                "气泡一次写定，只读一次的增量策略成立"
            } else {
                "气泡会被回写，只读一次会让那些步骤冻在旧内容上"
            }
        );

        // 另一半：工具气泡是「先写、跑完再补 status」还是「跑完才落库」？
        // 前者面板能看见进行中的那一步，后者只能看见已经结束的。
        let ids = source.list_bubble_ids(composer_id).expect("列气泡");
        let mut with_status: BTreeMap<String, usize> = BTreeMap::new();
        let mut tool_total = 0usize;
        for (_, value) in source.fetch_bubbles(composer_id, &ids).expect("取气泡") {
            let Some(tool) = value.get("toolFormerData") else {
                continue;
            };
            tool_total += 1;
            let status = tool
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("<无 status＝进行中>");
            *with_status.entry(status.to_string()).or_insert(0) += 1;
        }
        eprintln!("工具气泡 {tool_total} 个，status 分布：{with_status:?}");

        // 最关键的一问：`loading` 会不会**原地**翻成 `completed`？
        // 会的话，只读一次的增量就让面板上那一步永远转不完。
        let status_of = || -> BTreeMap<String, String> {
            let ids = source.list_bubble_ids(composer_id).expect("列气泡");
            source
                .fetch_bubbles(composer_id, &ids)
                .expect("取气泡")
                .into_iter()
                .filter_map(|(id, value)| {
                    let tool = value.get("toolFormerData")?;
                    let status = tool
                        .get("status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("<无>")
                        .to_string();
                    Some((id, status))
                })
                .collect()
        };

        let mut seen_status = status_of();
        let mut flips: Vec<String> = Vec::new();
        for _ in 0..30 {
            std::thread::sleep(Duration::from_secs(1));
            for (id, status) in status_of() {
                match seen_status.get(&id) {
                    Some(was) if *was != status => {
                        flips.push(format!("{id}: {was} → {status}"));
                        seen_status.insert(id, status);
                    }
                    None => {
                        seen_status.insert(id, status);
                    }
                    _ => {}
                }
            }
        }
        eprintln!("盯了 30 秒，工具状态原地翻转 {} 次", flips.len());
        for flip in flips.iter().take(10) {
            eprintln!("  {flip}");
        }

        // 回写只发生在工具上，还是思考正文也会边想边追加？这决定「该重读哪些气泡」。
        let kind_of = |v: &Value| -> String {
            let t = v.get("type").and_then(|x| x.as_i64()).unwrap_or(-1);
            let c = v.get("capabilityType").and_then(|x| x.as_i64());
            match (t, c) {
                (1, _) => "user".into(),
                (2, Some(30)) => "think".into(),
                (2, Some(15)) => "tool".into(),
                (2, None) => "text".into(),
                _ => format!("type={t} cap={c:?}"),
            }
        };
        let snap = || -> BTreeMap<String, (String, u64)> {
            let ids = source.list_bubble_ids(composer_id).expect("列气泡");
            source
                .fetch_bubbles(composer_id, &ids)
                .expect("取气泡")
                .into_iter()
                .map(|(id, value)| {
                    let mut hasher = DefaultHasher::new();
                    value.to_string().hash(&mut hasher);
                    (id, (kind_of(&value), hasher.finish()))
                })
                .collect()
        };
        let mut last = snap();
        let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
        for _ in 0..25 {
            std::thread::sleep(Duration::from_secs(1));
            let now = snap();
            for (id, (kind, hash)) in &now {
                if let Some((_, was)) = last.get(id) {
                    if was != hash {
                        *by_kind.entry(kind.clone()).or_insert(0) += 1;
                    }
                }
            }
            last = now;
        }
        eprintln!("再盯 25 秒，按种类统计的回写次数：{by_kind:?}");
    }

    /// 对着**本机真实的 Cursor 库**跑一遍，确认映射表还对得上。
    ///
    /// `#[ignore]` 是因为它依赖本机装着 Cursor 且有对话记录，CI 上没有。
    /// 但它是这一层唯一能真正回答「Cursor 升级之后还认不认得出来」的测试——
    /// 其余单测喂的都是我们自己造的 JSON，Cursor 改了字段它们照样全绿。
    ///
    /// 跑法（**这一长串不能省**）：
    ///
    /// ```text
    /// cargo test -p linger --bin linger \
    ///   mirror::store::tests::real_cursor_bubbles_still_parse_into_steps \
    ///   -- --ignored --exact --nocapture
    /// ```
    ///
    /// `--exact` 比的是**完整模块路径**，只写 `real_cursor` 会被判成不匹配，
    /// 跑出来是「0 passed，230 filtered out」——看着像过了，其实一个都没跑。
    #[test]
    #[ignore = "依赖本机真实的 Cursor 库"]
    fn real_cursor_bubbles_still_parse_into_steps() {
        use crate::mirror::model::digest;

        let Some(path) = SqliteBubbles::default_path() else {
            eprintln!("定位不到 Cursor 库，跳过");
            return;
        };
        if !path.exists() {
            eprintln!("本机没有 {}，跳过", path.display());
            return;
        }
        let source = SqliteBubbles::new(&path);

        // 随便找一个有气泡的对话：直接从键上把 composerId 切出来。
        let conn = source.open().expect("打开库");
        let composer_id: String = conn
            .query_row(
                "SELECT substr(key, 10, 36) FROM cursorDiskKV WHERE key LIKE 'bubbleId:%' LIMIT 1",
                [],
                |row| row.get(0),
            )
            .expect("库里一个气泡都没有");
        drop(conn);

        let ids = source.list_bubble_ids(&composer_id).expect("列气泡");
        assert!(!ids.is_empty(), "{composer_id} 名下没有气泡");

        // 只取前 60 个：这个测试是验映射，不是压测。
        let sample: Vec<String> = ids.into_iter().take(60).collect();
        let bubbles = source.fetch_bubbles(&composer_id, &sample).expect("取气泡");
        let parsed = digest(&bubbles);

        eprintln!(
            "对话 {}… 取样 {} 个气泡 → {} 步，未识别 {:?}",
            &composer_id[..8.min(composer_id.len())],
            bubbles.len(),
            parsed.steps.len(),
            parsed.unknown
        );
        assert!(
            !parsed.steps.is_empty(),
            "一步都解析不出来——Cursor 大概改了 type/capabilityType 那套内部值"
        );
    }

    /// **`+N −M` 的行数到底存在哪**——只读探针，不猜字段名。
    ///
    /// Cursor 界面上文件修改那一行是有增删行数的，但没有任何公开契约说它落在
    /// `toolFormerData` 的哪个键上。这条测试对本机真库把「名字像文件修改」的工具气泡
    /// 捞出来，**递归**收集键路径里带 line/add/remov/diff/chunk 的项并打出来，
    /// 让「读哪个字段」这件事有实测依据而不是拍脑袋。
    ///
    /// 跑法（`--exact` 比的是完整模块路径，少一段就是 0 passed）：
    ///
    /// ```text
    /// cargo test -p linger --bin linger \
    ///   mirror::store::tests::where_do_edit_tools_keep_their_line_counts \
    ///   -- --ignored --exact --nocapture
    /// ```
    #[test]
    #[ignore = "依赖本机真实的 Cursor 库"]
    fn where_do_edit_tools_keep_their_line_counts() {
        use std::collections::BTreeMap;

        /// 键名带这些词、且值是**数字**的路径全记下来——现成的增删行数只可能长这样。
        fn scan_numbers(
            prefix: &str,
            value: &Value,
            depth: usize,
            out: &mut BTreeMap<String, (usize, String)>,
        ) {
            if depth > 7 {
                return;
            }
            const NEEDLES: [&str; 6] = ["add", "remov", "delet", "line", "insert", "change"];
            match value {
                Value::Object(map) => {
                    for (key, child) in map {
                        let path = if prefix.is_empty() {
                            key.clone()
                        } else {
                            format!("{prefix}.{key}")
                        };
                        let lower = key.to_lowercase();
                        if child.is_number() && NEEDLES.iter().any(|n| lower.contains(n)) {
                            let slot = out.entry(path.clone()).or_insert((0, String::new()));
                            slot.0 += 1;
                            if slot.1.len() < 40 {
                                slot.1.push_str(&format!("{child},"));
                            }
                        }
                        if let Value::String(text) = child {
                            let head = text.trim_start();
                            if (head.starts_with('{') || head.starts_with('['))
                                && text.len() < 200_000
                            {
                                if let Ok(inner) = serde_json::from_str::<Value>(text) {
                                    scan_numbers(&format!("{path}(json)"), &inner, depth + 1, out);
                                    continue;
                                }
                            }
                        }
                        scan_numbers(&path, child, depth + 1, out);
                    }
                }
                Value::Array(items) => {
                    for child in items.iter().take(2) {
                        scan_numbers(&format!("{prefix}[]"), child, depth + 1, out);
                    }
                }
                _ => {}
            }
        }

        let Some(path) = SqliteBubbles::default_path() else {
            eprintln!("定位不到 Cursor 库，跳过");
            return;
        };
        if !path.exists() {
            eprintln!("本机没有 {}，跳过", path.display());
            return;
        }
        let source = SqliteBubbles::new(&path);
        let conn = source.open().expect("打开库");
        // 小对话里未必有文件修改，按气泡数挑最大的几个。
        let mut stmt = conn
            .prepare(
                "SELECT substr(key, 10, 36) AS cid, count(*) AS n FROM cursorDiskKV \
                 WHERE key >= 'bubbleId:' AND key < 'bubbleId;' \
                 GROUP BY cid ORDER BY n DESC LIMIT 3",
            )
            .expect("准备语句");
        let composers: Vec<(String, i64)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("查对话")
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        drop(conn);
        eprintln!("最大的几个对话：{composers:?}");

        let mut names: BTreeMap<String, usize> = BTreeMap::new();
        // 每一层的键集合：additionalData 有什么、precomputedDiff 有什么、一行有什么。
        let mut extra_keys: BTreeMap<String, usize> = BTreeMap::new();
        let mut diff_keys: BTreeMap<String, usize> = BTreeMap::new();
        let mut line_keys: BTreeMap<String, usize> = BTreeMap::new();
        // 一行的 `type` 都取到过哪些值——`+N/−M` 就是按它数出来的。
        let mut line_types: BTreeMap<String, usize> = BTreeMap::new();
        let mut numeric: BTreeMap<String, (usize, String)> = BTreeMap::new();
        let mut bubble_keys: BTreeMap<String, usize> = BTreeMap::new();
        let mut binary_shapes: BTreeMap<String, usize> = BTreeMap::new();
        let mut tool_total = 0usize;
        let mut edit_total = 0usize;
        let mut with_extra = 0usize;
        let mut with_diff = 0usize;
        let mut samples = 0usize;

        for (composer_id, _) in &composers {
            let ids = source.list_bubble_ids(composer_id).unwrap_or_default();
            for chunk in ids.chunks(256) {
                let bubbles = source.fetch_bubbles(composer_id, chunk).unwrap_or_default();
                for (_, value) in bubbles {
                    let Some(tool) = value.get("toolFormerData") else {
                        continue;
                    };
                    tool_total += 1;
                    let name = tool.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                    let lower = name.to_lowercase();
                    if !["edit", "replace", "write", "apply", "patch"]
                        .iter()
                        .any(|n| lower.contains(n))
                    {
                        continue;
                    }
                    edit_total += 1;
                    *names.entry(name.to_string()).or_insert(0) += 1;

                    // 整个气泡（不止 toolFormerData）里所有**数值**字段，键名带
                    // add/remov/delet/line/insert/change 的都记下来：真有现成的行数就在这儿。
                    scan_numbers("", &value, 0, &mut numeric);
                    if let Some(map) = value.as_object() {
                        for key in map.keys() {
                            *bubble_keys.entry(key.clone()).or_insert(0) += 1;
                        }
                    }
                    if let Some(bin) = tool.get("toolCallBinary") {
                        let shape = match bin {
                            Value::String(s) => format!("string/{}", s.len()),
                            Value::Array(a) => format!("array/{}", a.len()),
                            Value::Object(o) => {
                                format!("object/{:?}", o.keys().collect::<Vec<_>>())
                            }
                            other => format!("{other:?}"),
                        };
                        *binary_shapes.entry(shape).or_insert(0) += 1;
                    }

                    let Some(extra) = tool.get("additionalData").and_then(|v| v.as_object()) else {
                        continue;
                    };
                    with_extra += 1;
                    for key in extra.keys() {
                        *extra_keys.entry(key.clone()).or_insert(0) += 1;
                    }
                    let Some(diff) = extra.get("precomputedDiff").and_then(|v| v.as_object())
                    else {
                        continue;
                    };
                    for key in diff.keys() {
                        *diff_keys.entry(key.clone()).or_insert(0) += 1;
                    }
                    let Some(lines) = diff.get("lines").and_then(|v| v.as_array()) else {
                        continue;
                    };
                    with_diff += 1;
                    let mut added = 0usize;
                    let mut removed = 0usize;
                    for line in lines {
                        if let Some(row) = line.as_object() {
                            for key in row.keys() {
                                *line_keys.entry(key.clone()).or_insert(0) += 1;
                            }
                        }
                        let kind = line.get("type").and_then(|v| v.as_str()).unwrap_or("<无>");
                        *line_types.entry(kind.to_string()).or_insert(0) += 1;
                        match kind {
                            "added" => added += 1,
                            "removed" | "deleted" => removed += 1,
                            _ => {}
                        }
                    }
                    if samples < 6 {
                        samples += 1;
                        let file = tool
                            .get("params")
                            .and_then(|v| v.as_str())
                            .map(|s| s.chars().take(80).collect::<String>())
                            .unwrap_or_default();
                        eprintln!("  样本 {name}：+{added} −{removed}   params⟨{file}⟩");
                    }
                }
            }
        }

        eprintln!("工具气泡 {tool_total} 个，文件修改类 {edit_total} 个：{names:?}");
        eprintln!(
            "其中带 additionalData 的 {with_extra} 个，带 precomputedDiff.lines 的 {with_diff} 个"
        );
        eprintln!("additionalData 的键：{extra_keys:?}");
        eprintln!("precomputedDiff 的键：{diff_keys:?}");
        eprintln!("一行的键：{line_keys:?}");
        eprintln!("一行的 type 取值分布：{line_types:?}");
        eprintln!("气泡顶层的键：{bubble_keys:?}");
        eprintln!("toolCallBinary 的形态：{binary_shapes:?}");
        eprintln!("── 键名带 add/remov/delet/line/insert/change 的**数值**字段：");
        let mut ranked: Vec<(&String, &(usize, String))> = numeric.iter().collect();
        ranked.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
        for (path, (count, sample)) in ranked.iter().take(25) {
            eprintln!("  {count:>5}  {path}  ⟨{sample}…⟩");
        }
        if edit_total == 0 {
            eprintln!("没捞到文件修改类工具——换个跑过编辑的对话再来");
        }
    }

    /// **哪些工具气泡的正文与用户消息重复**——只读探针。
    ///
    /// `wait_for_user_input` 那一步已经在前端滤掉了（它就是聊天气泡本身）。问题是
    /// 「向用户提问」类的 `ask_question`、以及派子代理的 `task_v2`（`prompt` 里装着
    /// 用户原话）算不算同一类重复。判据是**同一个对话里有没有一条 `type=1` 的用户气泡
    /// 与它正文重合**：有 = 画两遍，该滤；没有 = 那是唯一的呈现，滤掉就丢信息。
    ///
    /// 跑法：
    ///
    /// ```text
    /// cargo test -p linger --bin linger \
    ///   mirror::store::tests::which_tool_bubbles_repeat_what_the_user_typed \
    ///   -- --ignored --exact --nocapture
    /// ```
    #[test]
    #[ignore = "依赖本机真实的 Cursor 库"]
    fn which_tool_bubbles_repeat_what_the_user_typed() {
        /// 比对用的指纹：去掉空白，取前 30 个字。用户原话被转发时前后可能加壳，
        /// 整串相等的判据太严；前 30 个字重合已经足以说明「同一段话」。
        fn fingerprint(raw: &str) -> String {
            raw.chars()
                .filter(|c| !c.is_whitespace())
                .take(30)
                .collect()
        }

        let Some(path) = SqliteBubbles::default_path() else {
            eprintln!("定位不到 Cursor 库，跳过");
            return;
        };
        if !path.exists() {
            eprintln!("本机没有 {}，跳过", path.display());
            return;
        }
        let source = SqliteBubbles::new(&path);
        let conn = source.open().expect("打开库");
        let mut stmt = conn
            .prepare(
                "SELECT substr(key, 10, 36) AS cid, count(*) AS n FROM cursorDiskKV \
                 WHERE key >= 'bubbleId:' AND key < 'bubbleId;' \
                 GROUP BY cid ORDER BY n DESC LIMIT 3",
            )
            .expect("准备语句");
        let composers: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .expect("查对话")
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        drop(conn);

        let mut asked = 0usize;
        let mut asked_dup = 0usize;
        let mut asked_answered = 0usize;
        let mut tasks = 0usize;
        let mut tasks_dup = 0usize;
        let mut sample = String::new();

        for composer_id in &composers {
            let ids = source.list_bubble_ids(composer_id).unwrap_or_default();
            let mut user_texts: Vec<String> = Vec::new();
            let mut pending: Vec<(String, String)> = Vec::new();
            for chunk in ids.chunks(256) {
                for (_, value) in source.fetch_bubbles(composer_id, chunk).unwrap_or_default() {
                    if value.get("type").and_then(Value::as_i64) == Some(1) {
                        if let Some(text) = value.get("text").and_then(Value::as_str) {
                            if !text.trim().is_empty() {
                                user_texts.push(fingerprint(text));
                            }
                        }
                        continue;
                    }
                    let Some(tool) = value.get("toolFormerData") else {
                        continue;
                    };
                    let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
                    if name != "ask_question" && name != "task_v2" {
                        continue;
                    }
                    // `params` 实测是一段 JSON 文本。
                    let args: Value = tool
                        .get("params")
                        .and_then(Value::as_str)
                        .and_then(|s| serde_json::from_str(s).ok())
                        .unwrap_or(Value::Null);
                    let result: Value = tool
                        .get("result")
                        .and_then(Value::as_str)
                        .and_then(|s| serde_json::from_str(s).ok())
                        .unwrap_or(Value::Null);
                    if name == "ask_question" {
                        asked += 1;
                        // 用户的回答落在 `answers[].freeformText`（实测结果键就是 answers）。
                        let answers = result
                            .get("answers")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        for answer in &answers {
                            if let Some(text) = answer.get("freeformText").and_then(Value::as_str) {
                                if text.trim().is_empty() {
                                    continue;
                                }
                                asked_answered += 1;
                                pending.push(("ask_question".into(), fingerprint(text)));
                                if sample.is_empty() {
                                    sample = text.chars().take(60).collect();
                                }
                            }
                        }
                    } else {
                        tasks += 1;
                        for key in ["prompt", "description"] {
                            if let Some(text) = args.get(key).and_then(Value::as_str) {
                                pending.push(("task_v2".into(), fingerprint(text)));
                            }
                        }
                    }
                }
            }
            // 用户气泡与工具气泡不保证谁先读到，所以整个对话读完再比。
            for (kind, print) in pending {
                let dup = user_texts.iter().any(|u| u == &print);
                if dup {
                    if kind == "ask_question" {
                        asked_dup += 1;
                    } else {
                        tasks_dup += 1;
                    }
                }
            }
        }

        eprintln!(
            "ask_question {asked} 条，其中带用户回答的 {asked_answered} 条，回答与某条用户气泡重复的 {asked_dup} 条"
        );
        eprintln!("task_v2 {tasks} 条，prompt/description 与某条用户气泡重复的 {tasks_dup} 条");
        eprintln!("一条 ask_question 的用户回答样本：{sample}");
    }

    /// **各类工具的参数与结果到底长什么样**——只读探针，给「人话摘要」找字段依据。
    ///
    /// 面板上原先把 `params`/`rawArgs` 的 JSON 原文贴出来，观感很糙。要按工具类型翻成
    /// 一行人话，就得先知道每个工具的参数键叫什么（`targetFile`？`path`？`file_path`？）。
    /// 这条测试按工具名分组，打出每组的**参数键集合**与**结果键集合**加一条样本。
    ///
    /// 顺带把思考气泡也数一遍：面板上「思考」只有两个字、没有正文，怀疑
    /// `thinking.text` / `thinkingDurationMs` 不在我们读的那个位置。
    ///
    /// 跑法（`--exact` 比的是完整模块路径，少一段就是 0 passed）：
    ///
    /// ```text
    /// cargo test -p linger --bin linger \
    ///   mirror::store::tests::what_do_the_tool_args_and_results_actually_look_like \
    ///   -- --ignored --exact --nocapture
    /// ```
    #[test]
    #[ignore = "依赖本机真实的 Cursor 库"]
    fn what_do_the_tool_args_and_results_actually_look_like() {
        use std::collections::BTreeMap;

        /// 一个值的键集合。**JSON 字符串就地解析后再取键**——`params` 实测是字符串。
        fn shape(value: &Value) -> String {
            let parsed = value.as_str().and_then(|s| {
                let head = s.trim_start();
                if head.starts_with('{') && s.len() < 200_000 {
                    serde_json::from_str::<Value>(s).ok()
                } else {
                    None
                }
            });
            let target = parsed.as_ref().unwrap_or(value);
            match target {
                Value::Object(map) => map.keys().cloned().collect::<Vec<_>>().join(","),
                Value::String(_) => "<字符串>".to_string(),
                Value::Null => "<无>".to_string(),
                other => format!("<{}>", if other.is_array() { "数组" } else { "标量" }),
            }
        }

        let Some(path) = SqliteBubbles::default_path() else {
            eprintln!("定位不到 Cursor 库，跳过");
            return;
        };
        if !path.exists() {
            eprintln!("本机没有 {}，跳过", path.display());
            return;
        }
        let source = SqliteBubbles::new(&path);
        let conn = source.open().expect("打开库");
        let mut stmt = conn
            .prepare(
                "SELECT substr(key, 10, 36) AS cid, count(*) AS n FROM cursorDiskKV \
                 WHERE key >= 'bubbleId:' AND key < 'bubbleId;' \
                 GROUP BY cid ORDER BY n DESC LIMIT 3",
            )
            .expect("准备语句");
        let composers: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .expect("查对话")
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        drop(conn);

        // 工具名 → (条数, 参数键集合分布, 结果键集合分布, 一条样本)
        type ToolFacts = (
            usize,
            BTreeMap<String, usize>,
            BTreeMap<String, usize>,
            String,
        );
        let mut tools: BTreeMap<String, ToolFacts> = BTreeMap::new();
        let mut statuses: BTreeMap<String, usize> = BTreeMap::new();
        let mut think_total = 0usize;
        let mut think_with_text = 0usize;
        let mut think_with_ms = 0usize;
        let mut think_keys: BTreeMap<String, usize> = BTreeMap::new();
        // 「有正文 / 没正文」各自的 thinkingDurationMs 取值分布。前端把「没时长」当成
        // 「还在想」，所以这两栏决定了空思考会不会永远转圈。
        let mut think_ms: BTreeMap<(bool, &str), usize> = BTreeMap::new();
        let mut think_blocks = 0usize;
        let mut think_top_text = 0usize;
        let mut think_block_sample = String::new();

        for composer_id in &composers {
            let ids = source.list_bubble_ids(composer_id).unwrap_or_default();
            for chunk in ids.chunks(256) {
                for (_, value) in source.fetch_bubbles(composer_id, chunk).unwrap_or_default() {
                    // 30 = 思考气泡（`model::CAP_THINK`，那边是私有常量，探针里写字面量）。
                    if value.get("capabilityType").and_then(Value::as_i64) == Some(30) {
                        think_total += 1;
                        if let Some(map) = value.get("thinking").and_then(|v| v.as_object()) {
                            for key in map.keys() {
                                *think_keys.entry(key.clone()).or_insert(0) += 1;
                            }
                        }
                        let text = value
                            .get("thinking")
                            .and_then(|t| t.get("text"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !text.trim().is_empty() {
                            think_with_text += 1;
                        }
                        if value.get("thinkingDurationMs").is_some() {
                            think_with_ms += 1;
                        }
                        let ms = value.get("thinkingDurationMs").and_then(Value::as_i64);
                        let bucket = match ms {
                            None => "缺字段",
                            Some(0) => "0",
                            Some(n) if n < 1000 => "1..999",
                            Some(_) => "≥1000",
                        };
                        *think_ms
                            .entry((!text.trim().is_empty(), bucket))
                            .or_insert(0) += 1;
                        // 正文会不会搬到别处去了？`allThinkingBlocks` 与顶层 `text` 各数一遍——
                        // 空思考到底是「占位气泡」还是「我们读错了字段」，全看这两栏。
                        let blocks = value
                            .get("allThinkingBlocks")
                            .and_then(Value::as_array)
                            .map(|a| a.len())
                            .unwrap_or(0);
                        let top_text = value
                            .get("text")
                            .and_then(Value::as_str)
                            .map(|s| s.trim().len())
                            .unwrap_or(0);
                        if blocks > 0 {
                            think_blocks += 1;
                            if think_block_sample.is_empty() {
                                think_block_sample = value
                                    .get("allThinkingBlocks")
                                    .map(|v| v.to_string().chars().take(300).collect())
                                    .unwrap_or_default();
                            }
                        }
                        if top_text > 0 {
                            think_top_text += 1;
                        }
                    }
                    let Some(tool) = value.get("toolFormerData") else {
                        continue;
                    };
                    let name = tool
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("?")
                        .to_string();
                    let status = tool
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("<无>")
                        .to_string();
                    *statuses.entry(status).or_insert(0) += 1;
                    let args = tool
                        .get("params")
                        .filter(|v| !v.is_null())
                        .or_else(|| tool.get("rawArgs"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let result = tool.get("result").cloned().unwrap_or(Value::Null);
                    let slot = tools.entry(name).or_insert((
                        0,
                        BTreeMap::new(),
                        BTreeMap::new(),
                        String::new(),
                    ));
                    slot.0 += 1;
                    *slot.1.entry(shape(&args)).or_insert(0) += 1;
                    *slot.2.entry(shape(&result)).or_insert(0) += 1;
                    if slot.3.is_empty() {
                        let arg_text = args
                            .as_str()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| args.to_string());
                        let res_text = result
                            .as_str()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| result.to_string());
                        slot.3 = format!(
                            "args⟨{}⟩ result⟨{}⟩",
                            arg_text.chars().take(220).collect::<String>(),
                            res_text.chars().take(160).collect::<String>()
                        );
                    }
                }
            }
        }

        let mut ranked: Vec<(&String, &ToolFacts)> = tools.iter().collect();
        ranked.sort_by_key(|(_, facts)| std::cmp::Reverse(facts.0));
        for (name, (count, arg_shapes, res_shapes, sample)) in ranked.iter().take(16) {
            eprintln!("── {name}  ×{count}");
            eprintln!("   参数键：{arg_shapes:?}");
            eprintln!("   结果键：{res_shapes:?}");
            eprintln!("   {sample}");
        }
        eprintln!("工具 status 分布：{statuses:?}");
        eprintln!(
            "思考气泡 {think_total} 条：有正文 {think_with_text}，有 thinkingDurationMs {think_with_ms}"
        );
        eprintln!("thinking 的键：{think_keys:?}");
        eprintln!("thinkingDurationMs 分布（有正文?, 桶）：{think_ms:?}");
        eprintln!(
            "有 allThinkingBlocks 的 {think_blocks} 条，顶层 text 非空的 {think_top_text} 条"
        );
        eprintln!("allThinkingBlocks 样本：{think_block_sample}");
        // 一行一个工具，短行——长行会被 `Out-File` 按控制台宽度截掉，看不全。
        eprintln!("── 全部工具（名 ×条数 · 最常见的参数键）");
        for (name, (count, arg_shapes, _, _)) in &tools {
            let top = arg_shapes
                .iter()
                .max_by_key(|(_, n)| **n)
                .map(|(s, _)| s.chars().take(90).collect::<String>())
                .unwrap_or_default();
            eprintln!("  {name} x{count} :: {top}");
        }
    }

    /// **助手正文到底有多长，又有多少条与聊天气泡重复**——只读探针。
    ///
    /// 两个问题一次问清，因为它们共用同一趟扫库：
    ///
    /// 1. **上限定多少。** 正文原先与用户消息共用 400 字的 `TEXT_LIMIT`，一次完整回答
    ///    被砍成一行。放宽到多少要有依据：打出码点长度的分位数与分桶，
    ///    再顺带算出「一屏 200 步在各候选上限下最多有多重」。
    /// 2. **会不会画两遍。** 这种用法下助手的最终回答往往同时是
    ///    `wait_for_user_input` 的 `message` 参数（= linger 自己那条聊天气泡）。
    ///    判据：同一对话里 `wait_for_user_input` 的 `params.message` 与正文气泡
    ///    取同一个指纹比对。**重复率决定要不要去重**，而不是拍脑袋。
    ///
    /// 跑法（`--exact` 比的是完整模块路径，少一段就是 0 passed）：
    ///
    /// ```text
    /// cargo test -p linger --bin linger \
    ///   mirror::store::tests::how_long_are_assistant_replies_and_do_they_repeat_the_chat_bubble \
    ///   -- --ignored --exact --nocapture
    /// ```
    #[test]
    #[ignore = "依赖本机真实的 Cursor 库"]
    fn how_long_are_assistant_replies_and_do_they_repeat_the_chat_bubble() {
        /// 比对用的指纹：**只留字母数字与汉字**，取前 40 个。
        ///
        /// 比 `which_tool_bubbles_repeat_what_the_user_typed` 那套（只去空白）更宽：
        /// 这里两边一边可能带 Markdown 标记（`**好了**`）、另一边是纯文本（`好了`），
        /// 只去空白的话会判成不重复——那是**漏报**，而漏报会让「不用去重」这个结论
        /// 站不住脚。标点一起丢掉，宁可宽松也不要把重复放过去。
        fn fingerprint(raw: &str) -> String {
            raw.chars()
                .filter(|c| c.is_alphanumeric())
                .take(40)
                .collect()
        }

        let Some(path) = SqliteBubbles::default_path() else {
            eprintln!("定位不到 Cursor 库，跳过");
            return;
        };
        if !path.exists() {
            eprintln!("本机没有 {}，跳过", path.display());
            return;
        }
        let source = SqliteBubbles::new(&path);
        let conn = source.open().expect("打开库");
        let mut stmt = conn
            .prepare(
                "SELECT substr(key, 10, 36) AS cid, count(*) AS n FROM cursorDiskKV \
                 WHERE key >= 'bubbleId:' AND key < 'bubbleId;' \
                 GROUP BY cid ORDER BY n DESC LIMIT 40",
            )
            .expect("准备语句");
        let composers: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .expect("查对话")
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);
        drop(conn);

        /// 候选上限，用来算「一屏最多有多重」。
        const CANDIDATES: [usize; 5] = [400, 2_000, 4_000, 8_000, 16_000];

        let mut lens: Vec<usize> = Vec::new();
        // 正文步在所有气泡里占多大比例——决定「一屏 200 步」实际会重多少。
        let mut scanned = 0usize;
        let mut empty = 0usize;
        let mut dup = 0usize;
        let mut dup_loose = 0usize;
        let mut waits = 0usize;
        // 「0 条重复」这个结论只有在**确实取到了 wait 的 message**时才算数：
        // 参数键要是改了名，`wait_prints` 会是空的，重复数当然也是 0——那是量错了，
        // 不是没重复。所以把「取到几条」与一条样本一起打出来自证。
        let mut wait_msgs = 0usize;
        let mut adjacent_dup = 0usize;
        let mut pairs = 0usize;
        let mut wait_sample = String::new();
        let mut sample = String::new();
        // 一屏 200 步在各候选上限下的正文码点总和（只统计正文步，其余步不受影响）。
        let mut weight = [0usize; CANDIDATES.len()];

        for composer_id in &composers {
            let ids = source.list_bubble_ids(composer_id).unwrap_or_default();
            let mut wait_prints: Vec<String> = Vec::new();
            // 去空白的整串，用来做「宽松命中」：正文是 message 的一段也算重复
            //（助手先写正文、再把同一段塞进 message 时，前 30 字未必对齐）。
            let mut wait_full: Vec<String> = Vec::new();
            let mut texts: Vec<(String, usize)> = Vec::new();
            // 「挨着的那两条一不一样」——真正要防的重复是**相邻**的两遍，
            // 全对话任意配对只能算旁证。按 createdAt 排完取「wait 之前最近的一条正文」。
            let mut timeline: Vec<(String, bool, String)> = Vec::new();
            for chunk in ids.chunks(256) {
                for (_, value) in source.fetch_bubbles(composer_id, chunk).unwrap_or_default() {
                    scanned += 1;
                    if let Some(tool) = value.get("toolFormerData") {
                        let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
                        if !name.contains("wait_for_user_input") {
                            continue;
                        }
                        waits += 1;
                        // `params` 实测是一段 JSON 文本，不是对象。
                        let args: Value = tool
                            .get("params")
                            .and_then(Value::as_str)
                            .and_then(|s| serde_json::from_str(s).ok())
                            .unwrap_or(Value::Null);
                        // MCP 工具的参数**套了两层 JSON 文本**：`params` 是字符串，
                        // 解出来是 `{ tools: [ { name, parameters } ] }`，而 `parameters`
                        // **又是一段字符串**。只认 `params.message` 会一条都取不到，
                        // 然后把「量错了」读成「没重复」——第一版就栽在这儿。
                        let nested: Value = args
                            .get("tools")
                            .and_then(Value::as_array)
                            .and_then(|list| list.first())
                            .and_then(|t| t.get("parameters"))
                            .map(|p| match p.as_str() {
                                Some(text) => serde_json::from_str(text).unwrap_or(Value::Null),
                                None => p.clone(),
                            })
                            .unwrap_or(Value::Null);
                        let message = args
                            .get("message")
                            .and_then(Value::as_str)
                            .or_else(|| nested.get("message").and_then(Value::as_str));
                        if let Some(text) = message {
                            if !text.trim().is_empty() {
                                wait_msgs += 1;
                                if wait_sample.is_empty() {
                                    wait_sample = text.chars().take(90).collect();
                                }
                                wait_prints.push(fingerprint(text));
                                wait_full
                                    .push(text.chars().filter(|c| !c.is_whitespace()).collect());
                                timeline.push((
                                    value
                                        .get("createdAt")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    true,
                                    fingerprint(text),
                                ));
                            }
                        } else if wait_sample.is_empty() {
                            // 连 message 都取不到：把参数键打出来，好知道是不是又换了地方。
                            wait_sample = format!(
                                "<无 message，params 原文：{}>",
                                tool.get("params")
                                    .and_then(Value::as_str)
                                    .unwrap_or("<params 不是字符串>")
                                    .chars()
                                    .take(400)
                                    .collect::<String>()
                            );
                        }
                        continue;
                    }
                    // 助手正文：`(type=2, 没有 capabilityType)`，与 `step_from_bubble` 同一判据。
                    if value.get("type").and_then(Value::as_i64) != Some(2)
                        || value.get("capabilityType").is_some()
                    {
                        continue;
                    }
                    let Some(text) = value.get("text").and_then(Value::as_str) else {
                        continue;
                    };
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        empty += 1;
                        continue;
                    }
                    let n = trimmed.chars().count();
                    texts.push((fingerprint(trimmed), n));
                    timeline.push((
                        value
                            .get("createdAt")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        false,
                        fingerprint(trimmed),
                    ));
                    if sample.is_empty() && n > 400 {
                        sample = trimmed.chars().take(90).collect();
                    }
                }
            }

            // 相邻判定：createdAt 是 ISO-8601，字典序即时间序（与 `Step` 的排序同源）。
            timeline.sort_by(|a, b| a.0.cmp(&b.0));
            let mut last_text: Option<&String> = None;
            let mut here_pairs = 0usize;
            let mut here_dup = 0usize;
            for (_, is_wait, print) in &timeline {
                if *is_wait {
                    here_pairs += 1;
                    if last_text == Some(print) {
                        here_dup += 1;
                    }
                    last_text = None;
                } else {
                    last_text = Some(print);
                }
            }
            pairs += here_pairs;
            adjacent_dup += here_dup;
            // 逐对话打一行：整体 0% 有可能是「大对话把小对话摊平了」，
            // 而真正用这套 MCP 循环的可能恰恰是某几个对话。
            if here_pairs > 0 {
                eprintln!(
                    "  对话 {}… wait {here_pairs} 对，相邻重复 {here_dup}",
                    &composer_id[..8.min(composer_id.len())]
                );
            }
            // 正文与 wait 气泡不保证谁先读到，整个对话读完再比。
            for (print, n) in texts {
                lens.push(n);
                for (slot, cap) in weight.iter_mut().zip(CANDIDATES) {
                    *slot += n.min(cap);
                }
                if wait_prints.iter().any(|w| w == &print) {
                    dup += 1;
                } else if !print.is_empty() && wait_full.iter().any(|w| w.contains(&print)) {
                    dup_loose += 1;
                }
            }
        }

        if lens.is_empty() {
            eprintln!("这三个对话里一条助手正文都没有——换个对话再来");
            return;
        }
        lens.sort_unstable();
        let at = |q: f64| lens[((lens.len() as f64 - 1.0) * q).round() as usize];
        let over = |n: usize| lens.iter().filter(|&&l| l > n).count();
        eprintln!(
            "助手正文 {} 条（另有 {empty} 条空气泡）；p50={} p90={} p99={} max={}",
            lens.len(),
            at(0.50),
            at(0.90),
            at(0.99),
            lens[lens.len() - 1]
        );
        eprintln!(
            "超过各候选上限的条数：400→{} 2000→{} 4000→{} 8000→{} 16000→{}",
            over(400),
            over(2_000),
            over(4_000),
            over(8_000),
            over(16_000)
        );
        let total: usize = lens.iter().sum();
        eprintln!("正文码点合计 {total}；按候选上限截断后合计 {weight:?}（对应 {CANDIDATES:?}）");
        eprintln!(
            "平均每条正文在各上限下的码点：{:?}",
            weight.iter().map(|w| w / lens.len()).collect::<Vec<_>>()
        );
        // 载荷影响：一屏 200 步里按这个比例摊到几条正文，再乘上「每条重了多少」。
        let share = lens.len() as f64 / scanned as f64;
        let per_window = 200.0 * share;
        eprintln!(
            "扫过气泡 {scanned} 个，正文占 {:.1}%；一屏 200 步约 {:.0} 条正文，\
             各上限下这一屏的正文码点约 {:?}",
            share * 100.0,
            per_window,
            weight
                .iter()
                .map(|w| (per_window * (*w as f64 / lens.len() as f64)) as usize)
                .collect::<Vec<_>>()
        );
        eprintln!(
            "wait_for_user_input 气泡 {waits} 条，其中取到 message 的 {wait_msgs} 条；\
             正文开头与某条 wait 的 message 开头重合的 {dup} 条（{:.1}%），\
             另有 {dup_loose} 条只是被 message 包含（{:.1}%）",
            dup as f64 * 100.0 / lens.len() as f64,
            dup_loose as f64 * 100.0 / lens.len() as f64
        );
        eprintln!("紧挨着的那一对（wait 之前最近的一条正文）：{pairs} 对里重复 {adjacent_dup} 对");
        eprintln!("一条 wait 的 message 样本：{wait_sample}");
        eprintln!("一条超过 400 字的正文样本：{sample}");
    }
}
