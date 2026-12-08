//! 从 Cursor 自己的库里把用户的开场提问补回会话。
//!
//! 会话是被 agent 的第一条 `wait_for_user_input` upsert 出来的（`persist_wait_request_to_store`），
//! 那一步只追加 assistant 消息；用户在 Cursor 里敲的原话进 Linger 本来只有一条路——补丁的
//! 对话流首帧预建（`seed_session_from_stream`）。补丁一失效就没有第二条路：2026-09-07 真机，
//! Cursor 3 的 glass 界面加载的是另一份 bundle，补丁没进去，当天 16:22 之后的 18 条会话全部
//! 以 assistant 开头；这套机制上线之前的存量会话也一样。
//!
//! 而那句话一直躺在盘上：Cursor 全局库 `bubbleId:<composerId>:*` 里 `type = 1` 的用户气泡。
//! Linger 已经在读这份库做镜像、活性探针与身份反查（`cursor_identity`）——身份认出来的那一刻，
//! composerId 与「库里已有这一轮的气泡」同时成立，正是补回提问的时机。
//!
//! **开场**：只在会话第一条不是用户消息时补（`Store::op_backfill_user_question` 再守一道）。
//! 第一条已经是用户的话（预建成功）仍会再读一次库：同文纯文字且库里带图就地补图。
//! 补的是库里**最早**的真人用户气泡。
//!
//! **后续轮次**：离线续聊或人在 Cursor 里直接敲的字，对话流预建因 `knows_session` 直接
//! return，wait 又只追 assistant。`ingest_turn_question` 把库里**最新**真人句插到末条
//! assistant 前面。最后一条已经是 user 时改为 enrich 同文附图，不再直接跳过。
//!
//! **Grok CLI**：开场在 `%USERPROFILE%\.grok\sessions\...\chat_history.jsonl` 的
//! `<user_query>` 里，不在 Cursor 库。`mcp-` 临时号走不了上面的回填。第一次等待绑上
//! `grokSessionId` 时，以及启动回填时，从那份文件把开场插到第 0 位。

use std::thread;
use std::time::Duration;

use serde_json::Value;
use tauri::{AppHandle, Manager};

use crate::mirror::model::{iso_utc_to_ms, user_question};
use crate::mirror::store::{BubbleSource, SqliteBubbles};
use crate::store::Store;

/// 重试节拍与上限。Cursor 攒批刷盘实测 2.6–19.4 s：等待到达时这一轮的用户气泡多半已经落库，
/// 极快的回合可能还没有。每 2 s 看一眼、最多 30 s，与身份反查的守候上限（`WATCH_TIMEOUT`）
/// 同一量级；到点放弃，退回「没有提问」的今天。
const RETRY_INTERVAL: Duration = Duration::from_secs(2);
const RETRY_LIMIT: usize = 15;

/// 开场那句允许比首条回答「晚」多少。`createdAt` 是刷盘时刻，可能比真实敲字晚几秒到十几秒；
/// 再晚就不是这条回答之前的话了——多半是身份认错、把别的对话的气泡拿来了。宁可不补。
const OPENER_SLACK_MS: i64 = 60_000;

/// 后续轮次：库里那句比 Linger 最后一条 user 还早，超过这点就当旧气泡，不是新提问。
/// 只容钟差，不用开场那 60s——否则 Linger 回第二句后会把开场再插一遍。
const TURN_CLOCK_SLACK_MS: i64 = 2_000;

/// 启动后多久开始给存量会话补开场：让 bridge / 镜像 / 前端先起来，别在启动风暴里抢 Cursor 的库。
const RETROFILL_DELAY: Duration = Duration::from_secs(5);

/// 库里读出来的一句真人提问。`created_ms` 是气泡 `createdAt` 换成的本机毫秒，认不出就 `None`。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UserQuestion {
    pub text: String,
    pub created_ms: Option<i64>,
    pub images: Vec<Value>,
}

/// 一批气泡里**开场**那句真人提问。按 `(createdAt, bubbleId)` 取最小，与 `mirror::model::digest`
/// 的排序同源（缺 `createdAt` 的空串排最前 = 视为最早，真机见过开场气泡正好没有它）；
/// 全是助手气泡或脚手架 → `None`。
pub(crate) fn pick_first_user_question(bubbles: &[(String, Value)]) -> Option<UserQuestion> {
    bubbles
        .iter()
        .filter_map(|(id, bubble)| {
            user_question(bubble).map(|(text, created_at)| {
                let images =
                    crate::wait::load_images_from_refs(&crate::mirror::model::user_images(bubble));
                (created_at, id, text, images)
            })
        })
        .min_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)))
        .map(|(created_at, _, text, images)| UserQuestion {
            text,
            created_ms: iso_utc_to_ms(&created_at),
            images,
        })
}

/// 读库：这条对话的开场提问。`Ok(None)` = 库里还没有（或全是脚手架）。
///
/// 取整条对话的正文（长对话实测 1500 气泡 13 MB / 141 ms）：只在会话缺开场的那一次跑，
/// 不在热路径上，不值得为它再造一套按 `createdAt` 分批的查询。
pub(crate) fn first_user_question(
    source: &dyn BubbleSource,
    composer_id: &str,
) -> Result<Option<UserQuestion>, String> {
    let ids = source.list_bubble_ids(composer_id)?;
    if ids.is_empty() {
        return Ok(None);
    }
    let bubbles = source.fetch_bubbles(composer_id, &ids)?;
    Ok(pick_first_user_question(&bubbles))
}

/// 一批气泡里**最新**那句真人提问。按 `(createdAt, bubbleId)` 取最大；缺 `createdAt`
/// 的空串最小，不会赢——那是开场气泡的形状，不是这一轮。
pub(crate) fn pick_latest_user_question(bubbles: &[(String, Value)]) -> Option<UserQuestion> {
    bubbles
        .iter()
        .filter_map(|(id, bubble)| {
            user_question(bubble).map(|(text, created_at)| {
                let images =
                    crate::wait::load_images_from_refs(&crate::mirror::model::user_images(bubble));
                (created_at, id, text, images)
            })
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)))
        .map(|(created_at, _, text, images)| UserQuestion {
            text,
            created_ms: iso_utc_to_ms(&created_at),
            images,
        })
}

/// 读库：这条对话此刻最后一句真人提问。
pub(crate) fn latest_user_question(
    source: &dyn BubbleSource,
    composer_id: &str,
) -> Result<Option<UserQuestion>, String> {
    let ids = source.list_bubble_ids(composer_id)?;
    if ids.is_empty() {
        return Ok(None);
    }
    let bubbles = source.fetch_bubbles(composer_id, &ids)?;
    Ok(pick_latest_user_question(&bubbles))
}

fn session_exists(store: &Store, session_id: &str) -> bool {
    store.read(|d| d.sessions.sessions.iter().any(|s| s.id == session_id))
}

fn last_message_is_user(store: &Store, session_id: &str) -> bool {
    store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| s.messages.last())
            .is_some_and(|last| last.role == "user")
    })
}

fn question_body(question: &UserQuestion) -> String {
    crate::wait::markdown_body_with_images(&question.text, &question.images)
}

fn last_user_needs_images(store: &Store, session_id: &str) -> bool {
    last_user_line(store, session_id)
        .is_some_and(|(body, _)| !crate::wait::has_embedded_images(&body))
}

/// 末条 user 已是同文纯文字、库里这句带图 → 就地补图。
pub(crate) fn enrich_last_user_images(
    store: &Store,
    source: &dyn BubbleSource,
    session_id: &str,
) -> Result<bool, BackfillMiss> {
    let Some((body, _)) = last_user_line(store, session_id) else {
        return Ok(false);
    };
    if crate::wait::has_embedded_images(&body) {
        return Ok(false);
    }
    let question = latest_user_question(source, session_id)
        .map_err(BackfillMiss::Db)?
        .ok_or(BackfillMiss::NotYet)?;
    if crate::wait::plain_user_text(&body) != question.text.trim() {
        return Ok(false);
    }
    if question.images.is_empty() {
        return Ok(false);
    }
    let new_body = question_body(&question);
    let wrote = store
        .op_insert_turn_user(session_id, new_body, question.created_ms)
        .map_err(BackfillMiss::Db)?;
    if wrote {
        eprintln!(
            "[bridge] enrich user images session={session_id} n={}",
            question.images.len()
        );
    }
    Ok(wrote)
}

fn last_user_line(store: &Store, session_id: &str) -> Option<(String, i64)> {
    store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| s.messages.iter().rev().find(|m| m.role == "user"))
            .map(|m| (m.body.clone(), m.ts))
    })
}

fn any_user_has_plain(store: &Store, session_id: &str, plain: &str) -> bool {
    store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .is_some_and(|s| {
                s.messages
                    .iter()
                    .any(|m| m.role == "user" && crate::wait::plain_user_text(&m.body) == plain)
            })
    })
}

/// 把库里最新一句真人提问接到这条 wait 结果前面。
///
/// - `Ok(true)`：写上了；
/// - `Ok(false)`：会话不在 / 末条已是 user（对话流刚落过，不读库）/ 这句纯文字已经在会话里
///   （含开场 replay）/ 库里那句比最后一条 user 还早；
/// - `Err(NotYet)`：库里还没有用户句（刷盘未到）——值得再看；
/// - `Err(Db(_))`：读库或落盘失败。
pub(crate) fn ingest_turn_question(
    store: &Store,
    source: &dyn BubbleSource,
    session_id: &str,
) -> Result<bool, BackfillMiss> {
    if !session_exists(store, session_id) {
        return Ok(false);
    }
    if last_message_is_user(store, session_id) {
        return enrich_last_user_images(store, source, session_id);
    }
    let question = latest_user_question(source, session_id)
        .map_err(BackfillMiss::Db)?
        .ok_or(BackfillMiss::NotYet)?;
    let incoming_plain = question.text.trim();
    if any_user_has_plain(store, session_id, incoming_plain) {
        return Ok(false);
    }
    if let Some((_, ts)) = last_user_line(store, session_id) {
        if question
            .created_ms
            .is_some_and(|created| created + TURN_CLOCK_SLACK_MS < ts)
        {
            return Ok(false);
        }
    }
    store
        .op_insert_turn_user(session_id, question_body(&question), question.created_ms)
        .map_err(BackfillMiss::Db)
}

/// 这条会话现在缺开场吗：在活动列表里、有消息、且第一条不是用户消息。
/// 缺的话给出首条消息的 ts（判开场是否真在它之前）。不存在 / 空会话按「不缺」算。
fn missing_opener(store: &Store, session_id: &str) -> Option<i64> {
    store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| s.messages.first())
            .filter(|first| first.role != "user")
            .map(|first| first.ts)
    })
}

/// 补一次：会话缺开场 → 读库 → 落进第 0 位。
///
/// - `Ok(true)`：补上了；
/// - `Ok(false)`：不缺开场（第一条已是用户 / 会话不在 / 空会话），且无需或无法补图；
///   或库里那句比首条回答还晚一分钟以上——不是这条回答之前的话，不补也不再试；
/// - `Err(NotYet)`：库里还没有这一轮的用户气泡，值得稍后再看；
/// - `Err(Db(_))`：读库失败（Cursor 正在写、库不在），同样值得再看。
pub(crate) fn backfill_first_question(
    store: &Store,
    source: &dyn BubbleSource,
    session_id: &str,
) -> Result<bool, BackfillMiss> {
    let Some(first_ts) = missing_opener(store, session_id) else {
        return enrich_last_user_images(store, source, session_id);
    };
    let question = first_user_question(source, session_id)
        .map_err(BackfillMiss::Db)?
        .ok_or(BackfillMiss::NotYet)?;
    if !opener_precedes_reply(question.created_ms, first_ts) {
        eprintln!(
            "[backfill] session={session_id} skipped: earliest user bubble ({}) is newer than the first reply ({first_ts})",
            question.created_ms.unwrap_or_default()
        );
        return Ok(false);
    }
    store
        .op_backfill_user_question(session_id, question_body(&question), question.created_ms)
        .map_err(BackfillMiss::Db)
}

/// 库里那句是不是这条回答**之前**的话。没有 `createdAt` 无从比，按是；有就允许晚
/// [`OPENER_SLACK_MS`]（刷盘滞后），再晚就不是开场。
fn opener_precedes_reply(created_ms: Option<i64>, first_reply_ts: i64) -> bool {
    match created_ms {
        None => true,
        Some(created) => created <= first_reply_ts + OPENER_SLACK_MS,
    }
}

/// 这一拍没补上的原因，决定要不要再试。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BackfillMiss {
    /// 库里还没有这一轮的用户气泡（Cursor 还没刷盘）。
    NotYet,
    /// 读库或落盘失败。
    Db(String),
}

/// 在当前线程上守着补：每 2 s 一次、最多 30 s。**只能在后台线程调**——读库会撞 Cursor 的
/// 写锁（busy_timeout 3 s），不能压在 bridge 读线程或 wait 锁上。
///
/// 会话 id 不是 composerId 形状（`mcp-<pid>-<n>` 临时号、用户自己起的名）就没有可查的对话，
/// 直接返回；身份反查认出 composerId 之后会带着新 id 再来一次。
pub(crate) fn backfill_with_retry(app: &AppHandle, session_id: &str) {
    if !crate::cursor_identity::looks_like_composer_id(session_id) {
        return;
    }
    let Some(path) = SqliteBubbles::default_path() else {
        return;
    };
    // 自己开一条连接：镜像 / 探针 / 身份反查各用各的，谁撞上 3 秒 busy 都挡不住别人。
    let source = SqliteBubbles::new(path);
    let store = app.state::<Store>();
    for attempt in 1..=RETRY_LIMIT {
        match backfill_first_question(&store, &source, session_id) {
            Ok(true) => {
                eprintln!(
                    "[backfill] session={session_id} opening question restored from cursor db (attempt {attempt})"
                );
                super::request_state_push();
                return;
            }
            // 不缺了：预建到了、会话没了、或库里那句不是这条回答之前的——都不是这里的事。
            Ok(false) => return,
            Err(BackfillMiss::NotYet) => {}
            Err(BackfillMiss::Db(error)) => {
                if attempt == 1 {
                    eprintln!("[backfill] session={session_id} cursor db read failed: {error}");
                }
            }
        }
        if attempt < RETRY_LIMIT {
            thread::sleep(RETRY_INTERVAL);
        }
    }
    eprintln!(
        "[backfill] session={session_id} gave up: no user bubble in cursor db after {}s",
        RETRY_INTERVAL.as_secs() * RETRY_LIMIT as u64
    );
}

/// 起一条后台线程去补。先同步做两道便宜的门（id 形状、会话是否缺开场），绝大多数等待
/// ——预建成功的、第二轮起的——在这里就返回，不起线程、不读库。
pub(crate) fn spawn_backfill(app: &AppHandle, session_id: &str) {
    if !crate::cursor_identity::looks_like_composer_id(session_id) {
        return;
    }
    let store = app.state::<Store>();
    if missing_opener(&store, session_id).is_none() && !last_user_needs_images(&store, session_id) {
        return;
    }
    let app = app.clone();
    let owned = session_id.to_string();
    if let Err(error) = thread::Builder::new()
        .name("linger-backfill".into())
        .spawn(move || backfill_with_retry(&app, &owned))
    {
        eprintln!("[backfill] session={session_id} spawn failed: {error}");
    }
}

/// 守着补这一轮提问：每 2 s、最多 30 s。与开场回填同一条后台纪律。
pub(crate) fn turn_ingest_with_retry(app: &AppHandle, session_id: &str) {
    if !crate::cursor_identity::looks_like_composer_id(session_id) {
        return;
    }
    let Some(path) = SqliteBubbles::default_path() else {
        return;
    };
    let source = SqliteBubbles::new(path);
    let store = app.state::<Store>();
    for attempt in 1..=RETRY_LIMIT {
        match ingest_turn_question(&store, &source, session_id) {
            Ok(true) => {
                eprintln!(
                    "[backfill] session={session_id} turn question from cursor db (attempt {attempt})"
                );
                super::request_state_push();
                return;
            }
            Ok(false) => return,
            Err(BackfillMiss::NotYet) => {}
            Err(BackfillMiss::Db(error)) => {
                if attempt == 1 {
                    eprintln!(
                        "[backfill] session={session_id} turn ingest db read failed: {error}"
                    );
                }
            }
        }
        if attempt < RETRY_LIMIT {
            thread::sleep(RETRY_INTERVAL);
        }
    }
    eprintln!(
        "[backfill] session={session_id} turn ingest gave up after {}s",
        RETRY_INTERVAL.as_secs() * RETRY_LIMIT as u64
    );
}

/// 预建已经写下纯文字时，按开场回填同一节拍再读库补图。
pub(crate) fn spawn_image_enrich(app: &AppHandle, session_id: &str) {
    if !crate::cursor_identity::looks_like_composer_id(session_id) {
        return;
    }
    if !last_user_needs_images(&app.state::<Store>(), session_id) {
        return;
    }
    let app = app.clone();
    let owned = session_id.to_string();
    if let Err(error) = thread::Builder::new()
        .name("linger-image-enrich".into())
        .spawn(move || image_enrich_with_retry(&app, &owned))
    {
        eprintln!("[bridge] enrich spawn failed session={session_id}: {error}");
    }
}

fn image_enrich_with_retry(app: &AppHandle, session_id: &str) {
    let Some(path) = SqliteBubbles::default_path() else {
        return;
    };
    let source = SqliteBubbles::new(path);
    let store = app.state::<Store>();
    for attempt in 1..=RETRY_LIMIT {
        match enrich_last_user_images(&store, &source, session_id) {
            Ok(true) => {
                eprintln!(
                    "[bridge] enrich user images session={session_id} from cursor db (attempt {attempt})"
                );
                super::request_state_push();
                return;
            }
            Ok(false) => return,
            Err(BackfillMiss::NotYet) => {}
            Err(BackfillMiss::Db(error)) => {
                if attempt == 1 {
                    eprintln!(
                        "[bridge] enrich session={session_id} cursor db read failed: {error}"
                    );
                }
            }
        }
        if attempt < RETRY_LIMIT {
            thread::sleep(RETRY_INTERVAL);
        }
    }
}

/// wait 落盘后起线程补这一轮提问。只挡非 composerId；末条已是 user 时 ingest 自己立刻返回。
pub(crate) fn spawn_turn_ingest(app: &AppHandle, session_id: &str) {
    if !crate::cursor_identity::looks_like_composer_id(session_id) {
        return;
    }
    let app = app.clone();
    let owned = session_id.to_string();
    if let Err(error) = thread::Builder::new()
        .name("linger-turn-ingest".into())
        .spawn(move || turn_ingest_with_retry(&app, &owned))
    {
        eprintln!("[backfill] session={session_id} turn ingest spawn failed: {error}");
    }
}

/// 给存量会话补开场：活动列表里 id 是 composerId 形状、第一条不是用户消息的，每条读一次库。
/// 返回 `(补上的条数, 候选条数)`。库里没气泡的（对话已被清掉）与读库失败的只记日志，不重试——
/// 下次启动还会再看一眼，而候选只会越来越少。
pub(crate) fn retrofill_existing_sessions(
    store: &Store,
    source: &dyn BubbleSource,
) -> (usize, usize) {
    let candidates: Vec<String> = store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .filter(|s| crate::cursor_identity::looks_like_composer_id(&s.id))
            .filter(|s| s.messages.first().is_some_and(|m| m.role != "user"))
            .map(|s| s.id.clone())
            .collect()
    });
    let mut filled = 0;
    for id in &candidates {
        match backfill_first_question(store, source, id) {
            Ok(true) => filled += 1,
            Ok(false) => {}
            Err(BackfillMiss::NotYet) => {
                eprintln!("[backfill] retrofill session={id}: no user bubble in cursor db");
            }
            Err(BackfillMiss::Db(error)) => {
                eprintln!("[backfill] retrofill session={id}: {error}");
            }
        }
    }
    (filled, candidates.len())
}

/// 只修「最后一轮结果上方缺提问」：末条是 assistant 的 composerId 会话，各读一次库。
pub(crate) fn retrofill_missing_turn_questions(
    store: &Store,
    source: &dyn BubbleSource,
) -> (usize, usize) {
    let candidates: Vec<String> = store.read(|d| {
        d.sessions
            .sessions
            .iter()
            .filter(|s| crate::cursor_identity::looks_like_composer_id(&s.id))
            .filter(|s| s.messages.last().is_some_and(|m| m.role == "assistant"))
            .map(|s| s.id.clone())
            .collect()
    });
    let mut filled = 0;
    for id in &candidates {
        match ingest_turn_question(store, source, id) {
            Ok(true) => filled += 1,
            Ok(false) => {}
            Err(BackfillMiss::NotYet) => {}
            Err(BackfillMiss::Db(error)) => {
                eprintln!("[backfill] turn retrofill session={id}: {error}");
            }
        }
    }
    (filled, candidates.len())
}

/// 这条 Grok 会话缺开场时，从它的 `chat_history.jsonl` 把第一句插到第 0 位。
/// 已经有用户开场、文件里没有 `<user_query>`、或会话不在，返回 false。
pub(crate) fn backfill_grok_opener(store: &Store, session_id: &str, grok_session_id: &str) -> bool {
    let Some(text) = crate::platforms::grok_file::opening_user_prompt(grok_session_id) else {
        return false;
    };
    apply_grok_opener(store, session_id, &text)
}

fn apply_grok_opener(store: &Store, session_id: &str, text: &str) -> bool {
    if missing_opener(store, session_id).is_none() {
        return false;
    }
    match store.op_backfill_user_question(session_id, text.to_string(), None) {
        Ok(true) => {
            eprintln!(
                "[backfill] session={session_id} opening question restored from grok chat_history"
            );
            true
        }
        Ok(false) => false,
        Err(error) => {
            eprintln!("[backfill] session={session_id} grok opener failed: {error}");
            false
        }
    }
}

/// 存量 Grok 会话：第一条不是用户消息、并且挂着 `grokSessionId`（或 platform=grok 的
/// `acpSessionId`）的，各读一次 `chat_history.jsonl`。
pub(crate) fn retrofill_grok_openers(store: &Store) -> (usize, usize) {
    let candidates: Vec<(String, String)> = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter_map(|session| {
                let first_is_user = session
                    .messages
                    .first()
                    .is_some_and(|message| message.role == "user");
                if session.messages.is_empty() || first_is_user {
                    return None;
                }
                let platform = session.extra.get("platform").and_then(Value::as_str);
                let grok_id = extra_id(session, "grokSessionId");
                let acp_id = extra_id(session, "acpSessionId");
                let gid = if let Some(id) = grok_id {
                    id
                } else if platform == Some("grok") {
                    acp_id?
                } else {
                    return None;
                };
                Some((session.id.clone(), gid))
            })
            .collect()
    });
    let mut filled = 0;
    for (id, gid) in &candidates {
        if backfill_grok_opener(store, id, gid) {
            filled += 1;
        }
    }
    (filled, candidates.len())
}

fn extra_id(session: &crate::store::Session, key: &str) -> Option<String> {
    session
        .extra
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// 启动后起一条线程跑 Cursor 与 Grok 的存量开场回填。两边都没有来源时线程仍会跑，
/// 只是候选为空。
pub(crate) fn spawn_retrofill(app: AppHandle) {
    let cursor_path = SqliteBubbles::default_path();
    if let Err(error) = thread::Builder::new()
        .name("linger-retrofill".into())
        .spawn(move || {
            thread::sleep(RETROFILL_DELAY);
            let store = app.state::<Store>();
            let mut filled = 0;
            let mut turn_filled = 0;
            if let Some(path) = cursor_path {
                let source = SqliteBubbles::new(path);
                let (n, candidates) = retrofill_existing_sessions(&store, &source);
                filled = n;
                if candidates > 0 {
                    eprintln!("[backfill] retrofill: filled {filled} of {candidates} sessions missing their opening question");
                }
                let (n, turn_candidates) = retrofill_missing_turn_questions(&store, &source);
                turn_filled = n;
                if turn_candidates > 0 {
                    eprintln!(
                        "[backfill] turn retrofill: filled {turn_filled} of {turn_candidates} sessions missing their last question"
                    );
                }
            }
            let (grok_filled, grok_candidates) = retrofill_grok_openers(&store);
            if grok_candidates > 0 {
                eprintln!(
                    "[backfill] grok retrofill: filled {grok_filled} of {grok_candidates} sessions missing their opening question"
                );
            }
            if filled > 0 || turn_filled > 0 || grok_filled > 0 {
                super::request_state_push();
            }
        })
    {
        eprintln!("[backfill] retrofill spawn failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::mirror::store::testing::FakeBubbles;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("linger-backfill-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn user(at: &str, text: &str) -> Value {
        json!({ "type": 1, "createdAt": at, "text": text })
    }

    fn user_with_image(at: &str, text: &str, path: &str) -> Value {
        json!({
            "type": 1,
            "createdAt": at,
            "text": text,
            "context": {
                "selectedImages": [{
                    "uuid": "img-1",
                    "path": path,
                    "dimension": { "width": 1, "height": 1 }
                }]
            }
        })
    }

    fn scaffold(at: &str) -> Value {
        json!({
            "type": 1, "createdAt": at,
            "text": "<timestamp>x</timestamp>\n<system_notification>\ndone\n</system_notification>\n<user_query>Briefly inform the user</user_query>"
        })
    }

    fn session(store: &Store, id: &str) -> crate::store::Session {
        store
            .read(|d| d.sessions.sessions.iter().find(|s| s.id == id).cloned())
            .unwrap_or_else(|| panic!("session {id} should exist"))
    }

    /// 库里含历史上每一句提问；用户要看的是开场那句。后台任务播报那种伪用户气泡即便更早也不算。
    #[test]
    fn the_opening_user_bubble_wins() {
        let bubbles = vec![
            (
                "b3".to_string(),
                json!({ "type": 2, "createdAt": "2026-09-07T10:06:00.000Z", "text": "答" }),
            ),
            ("b2".to_string(), user("2026-09-07T10:05:00.000Z", "第二句")),
            ("b0".to_string(), scaffold("2026-09-07T09:59:00.000Z")),
            ("b1".to_string(), user("2026-09-07T10:00:00.000Z", "第一句")),
        ];
        let picked = pick_first_user_question(&bubbles).expect("有真人提问");
        assert_eq!(picked.text, "第一句");
        assert_eq!(picked.created_ms, iso_utc_to_ms("2026-09-07T10:00:00.000Z"));
        assert!(picked.created_ms.is_some());

        // 开场气泡缺 createdAt（真机 90934901 就是）：空串最小，仍是开场。
        let headless = vec![
            ("b2".to_string(), user("2026-09-08T01:44:25.893Z", "跟进")),
            (
                "b1".to_string(),
                json!({ "type": 1, "text": "没有时间戳的开场" }),
            ),
        ];
        let picked = pick_first_user_question(&headless).unwrap();
        assert_eq!(picked.text, "没有时间戳的开场");
        assert_eq!(picked.created_ms, None);
    }

    #[test]
    fn no_user_bubble_means_nothing_to_backfill() {
        let only_assistant = vec![("b1".to_string(), json!({ "type": 2, "text": "答" }))];
        assert_eq!(pick_first_user_question(&only_assistant), None);
        assert_eq!(
            pick_first_user_question(&[("b1".to_string(), scaffold("2026-09-07T10:07:00.000Z"))]),
            None
        );
        assert_eq!(pick_first_user_question(&[]), None);

        let source = FakeBubbles::default();
        assert_eq!(
            first_user_question(&source, "cmp").unwrap(),
            None,
            "库里没这条对话"
        );
        assert_eq!(*source.fetch_calls.lock().unwrap(), 0, "没有 id 就不取正文");
    }

    /// 第一条已是用户消息的会话（预建成功）一次库都不读；缺开场的会话补一次，再来是空操作。
    #[test]
    fn a_session_that_already_opens_with_the_user_never_touches_the_db() {
        let dir = temp_dir("has-user");
        let store = Store::load(dir.clone());
        let source = FakeBubbles::default();
        source.insert(
            "seeded",
            "b1",
            user("2026-09-07T10:00:00.000Z", "库里的那句"),
        );
        source.insert(
            "blank",
            "b1",
            user("2026-09-07T10:00:00.000Z", "帮我改登录页"),
        );
        source.insert(
            "blank",
            "b2",
            json!({ "type": 2, "createdAt": "2026-09-07T10:01:00.000Z", "text": "改好了" }),
        );

        store
            .op_append_message("seeded", "user".into(), "预建的那句".into(), true)
            .unwrap();
        store
            .op_append_message("seeded", "assistant".into(), "答".into(), true)
            .unwrap();
        assert_eq!(
            backfill_first_question(&store, &source, "seeded"),
            Ok(false)
        );
        assert_eq!(
            session(&store, "seeded").messages[0].body,
            "预建的那句",
            "库里是另一句，不改已经预建的提问"
        );

        store
            .op_append_message("blank", "assistant".into(), "改好了".into(), true)
            .unwrap();
        assert_eq!(backfill_first_question(&store, &source, "blank"), Ok(true));
        let filled = session(&store, "blank");
        assert_eq!(
            filled
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["帮我改登录页", "改好了"]
        );
        assert!(filled.messages[0].ts < filled.messages[1].ts);
        assert_eq!(filled.title, "帮我改登录页");
        assert!(filled.title_provisional);
        assert_eq!(
            backfill_first_question(&store, &source, "blank"),
            Ok(false),
            "补过了、也没有图可补"
        );

        assert_eq!(
            backfill_first_question(&store, &source, "ghost"),
            Ok(false),
            "会话不在按不缺算"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 库里还没刷出用户气泡是「再等等」，读库失败是「再试试」——两种都不会被当成成功吞掉。
    #[test]
    fn a_missing_bubble_and_a_db_error_are_told_apart() {
        let dir = temp_dir("miss");
        let store = Store::load(dir.clone());
        store
            .op_append_message("cmp", "assistant".into(), "答".into(), true)
            .unwrap();

        let source = FakeBubbles::default();
        assert_eq!(
            backfill_first_question(&store, &source, "cmp"),
            Err(BackfillMiss::NotYet)
        );
        source.insert("cmp", "b1", json!({ "type": 2, "text": "只有助手" }));
        assert_eq!(
            backfill_first_question(&store, &source, "cmp"),
            Err(BackfillMiss::NotYet)
        );

        *source.fail.lock().unwrap() = Some("database is locked".into());
        assert_eq!(
            backfill_first_question(&store, &source, "cmp"),
            Err(BackfillMiss::Db("database is locked".into()))
        );
        assert_eq!(session(&store, "cmp").messages.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 库里最早的用户气泡比首条回答还晚一分钟以上——不是这条回答之前的话（多半身份认错），
    /// 一条不插，也不算「再等等」。刷盘晚几秒的正常情形在宽限之内，照补。
    #[test]
    fn a_bubble_newer_than_the_first_reply_is_not_an_opener() {
        // 宽限的边界：刷盘晚几秒到一分钟以内算开场，再晚就不是；没有 createdAt 无从比，按是。
        let reply = 1_788_825_600_000;
        assert!(opener_precedes_reply(None, reply));
        assert!(
            opener_precedes_reply(Some(reply - 43 * 60_000), reply),
            "正常：开场早于回答"
        );
        assert!(
            opener_precedes_reply(Some(reply + 5_000), reply),
            "刷盘晚五秒"
        );
        assert!(
            opener_precedes_reply(Some(reply + OPENER_SLACK_MS), reply),
            "恰好在宽限上"
        );
        assert!(!opener_precedes_reply(
            Some(reply + OPENER_SLACK_MS + 1),
            reply
        ));

        let dir = temp_dir("late");
        let store = Store::load(dir.clone());
        store
            .op_append_message("cmp", "assistant".into(), "答".into(), true)
            .unwrap();

        // 库里唯一的用户气泡在遥远的将来：不是这条回答之前的话，一条不插、也不算「再等等」。
        let source = FakeBubbles::default();
        source.insert(
            "cmp",
            "b1",
            user("2099-01-01T00:00:00.000Z", "别的对话的话"),
        );
        assert_eq!(backfill_first_question(&store, &source, "cmp"), Ok(false));
        assert_eq!(session(&store, "cmp").messages.len(), 1, "一条不插");

        // 早于回答的照补，ts 就用气泡自己的。
        let source = FakeBubbles::default();
        source.insert("cmp", "b1", user("2026-09-07T10:28:10.624Z", "真正的开场"));
        assert_eq!(backfill_first_question(&store, &source, "cmp"), Ok(true));
        let filled = session(&store, "cmp");
        assert_eq!(filled.messages[0].body, "真正的开场");
        assert_eq!(
            filled.messages[0].ts,
            iso_utc_to_ms("2026-09-07T10:28:10.624Z").unwrap()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_grok_opener_lands_before_the_first_reply_and_a_later_user_turn() {
        let dir = temp_dir("grok-opener");
        let store = Store::load(dir.clone());
        store
            .op_append_message("mcp-7-1", "assistant".into(), "Release 已编完".into(), true)
            .unwrap();
        store
            .op_append_message("mcp-7-1", "user".into(), "后来从手机问的".into(), true)
            .unwrap();
        store
            .op_append_message("mcp-7-2", "user".into(), "已经有开场".into(), true)
            .unwrap();

        assert!(apply_grok_opener(&store, "mcp-7-1", "重编并重启"));
        assert_eq!(
            session(&store, "mcp-7-1")
                .messages
                .iter()
                .map(|message| (message.role.as_str(), message.body.as_str()))
                .collect::<Vec<_>>(),
            [
                ("user", "重编并重启"),
                ("assistant", "Release 已编完"),
                ("user", "后来从手机问的"),
            ]
        );
        let first_ts = session(&store, "mcp-7-1").messages[0].ts;
        let reply_ts = session(&store, "mcp-7-1").messages[1].ts;
        assert!(first_ts < reply_ts);

        assert!(!apply_grok_opener(&store, "mcp-7-2", "不该再插"));
        assert_eq!(session(&store, "mcp-7-2").messages.len(), 1);
        assert!(!apply_grok_opener(&store, "missing", "没有这条会话"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// 存量回填只碰「composerId 形状 + 第一条不是用户消息」的会话；库里没气泡的算候选但补不上。
    #[test]
    fn retrofill_touches_only_sessions_missing_their_opener() {
        let dir = temp_dir("retrofill");
        let store = Store::load(dir.clone());
        let a = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let b = "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";
        let d = "2b3c4d5e-6f70-4b8c-9d0e-1f2a3b4c5d6e";
        // A：存量形状——assistant 开头、后面有面板回复。
        store
            .op_append_message(a, "assistant".into(), "计划已写好".into(), true)
            .unwrap();
        store
            .op_append_message(a, "user".into(), "可行".into(), true)
            .unwrap();
        store.op_rename(a, "首句提问补全".into()).unwrap();
        // B：已有开场。
        store
            .op_append_message(b, "user".into(), "开场".into(), true)
            .unwrap();
        store
            .op_append_message(b, "assistant".into(), "答".into(), true)
            .unwrap();
        // C：临时号，没有可查的对话。
        store
            .op_append_message("mcp-42-1", "assistant".into(), "答".into(), true)
            .unwrap();
        // D：缺开场，但库里已没有这条对话。
        store
            .op_append_message(d, "assistant".into(), "答".into(), true)
            .unwrap();

        let source = FakeBubbles::default();
        source.insert(
            a,
            "b1",
            user(
                "2026-09-07T10:28:10.624Z",
                "我希望在聊天框里面看到第一句提问",
            ),
        );
        source.insert(b, "b1", user("2026-09-07T10:00:00.000Z", "开场"));
        source.insert(
            "mcp-42-1",
            "b1",
            user("2026-09-07T10:00:00.000Z", "不该被查到"),
        );

        assert_eq!(retrofill_existing_sessions(&store, &source), (1, 2));
        assert_eq!(
            session(&store, a)
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["我希望在聊天框里面看到第一句提问", "计划已写好", "可行"]
        );
        assert_eq!(session(&store, a).title, "首句提问补全");
        assert_eq!(session(&store, b).messages.len(), 2, "B 不动");
        assert_eq!(session(&store, "mcp-42-1").messages.len(), 1, "C 不动");
        assert_eq!(session(&store, d).messages.len(), 1, "D 库里没气泡，补不上");
        assert_eq!(*source.list_calls.lock().unwrap(), 2, "只为 A、D 查过库");

        // 再跑一遍：A 已有开场，只剩 D 还是候选。
        assert_eq!(retrofill_existing_sessions(&store, &source), (0, 1));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_latest_real_user_bubble_wins() {
        let bubbles = vec![
            (
                "b3".to_string(),
                json!({ "type": 2, "createdAt": "2026-09-07T10:06:00.000Z", "text": "答" }),
            ),
            ("b2".to_string(), user("2026-09-07T10:05:00.000Z", "第二句")),
            ("b0".to_string(), scaffold("2026-09-07T10:07:00.000Z")),
            ("b1".to_string(), user("2026-09-07T10:00:00.000Z", "第一句")),
        ];
        let picked = pick_latest_user_question(&bubbles).expect("有真人提问");
        assert_eq!(picked.text, "第二句");
        assert_eq!(picked.created_ms, iso_utc_to_ms("2026-09-07T10:05:00.000Z"));

        let headless = vec![
            ("b2".to_string(), user("2026-09-08T01:44:25.893Z", "跟进")),
            (
                "b1".to_string(),
                json!({ "type": 1, "text": "没有时间戳的开场" }),
            ),
        ];
        let picked = pick_latest_user_question(&headless).unwrap();
        assert_eq!(picked.text, "跟进", "空 createdAt 最小，不会赢");
    }

    /// Linger 已回第二句后，库里最新仍是开场：不把开场再插一遍。
    #[test]
    fn ingest_does_not_replay_opener_after_linger_reply() {
        let dir = temp_dir("ingest-no-replay");
        let store = Store::load(dir.clone());
        let cmp = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(cmp, "user".into(), "开场".into(), true)
            .unwrap();
        store
            .op_append_message(cmp, "assistant".into(), "答".into(), true)
            .unwrap();
        store
            .op_append_message(cmp, "user".into(), "第二句".into(), true)
            .unwrap();
        store
            .op_append_message(cmp, "assistant".into(), "又问".into(), true)
            .unwrap();
        let source = FakeBubbles::default();
        source.insert(cmp, "b1", user("2026-09-07T10:00:00.000Z", "开场"));
        assert_eq!(ingest_turn_question(&store, &source, cmp), Ok(false));
        assert_eq!(
            session(&store, cmp)
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["开场", "答", "第二句", "又问"]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 库里最新句正文不同、但时间戳早于 Linger 最后一条 user：是旧气泡，不是新一轮。
    #[test]
    fn ingest_skips_a_stale_cursor_bubble_older_than_the_last_user() {
        let dir = temp_dir("ingest-stale");
        let store = Store::load(dir.clone());
        let cmp = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(cmp, "user".into(), "开场".into(), true)
            .unwrap();
        store
            .op_append_message(cmp, "assistant".into(), "答".into(), true)
            .unwrap();
        store
            .op_append_message(cmp, "user".into(), "第二句".into(), true)
            .unwrap();
        store
            .op_append_message(cmp, "assistant".into(), "又问".into(), true)
            .unwrap();
        let source = FakeBubbles::default();
        source.insert(cmp, "b1", user("2026-09-07T10:00:00.000Z", "别的对话的话"));
        assert_eq!(ingest_turn_question(&store, &source, cmp), Ok(false));
        assert_eq!(session(&store, cmp).messages.len(), 4, "旧气泡一条不插");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ingest_skips_when_last_message_is_already_user() {
        let dir = temp_dir("ingest-last-user");
        let store = Store::load(dir.clone());
        let source = FakeBubbles::default();
        source.insert(
            "cmp",
            "b1",
            user("2026-09-07T10:05:00.000Z", "再次启动前后端"),
        );
        store
            .op_append_message("cmp", "user".into(), "再次启动前后端".into(), true)
            .unwrap();
        assert_eq!(ingest_turn_question(&store, &source, "cmp"), Ok(false));
        assert_eq!(
            session(&store, "cmp").messages[0].body,
            "再次启动前后端",
            "同文但库里没图，不改"
        );
        assert_eq!(ingest_turn_question(&store, &source, "ghost"), Ok(false));
        assert_eq!(
            *source.list_calls.lock().unwrap(),
            1,
            "ghost 不存在，不再读库"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ingest_puts_the_latest_question_ahead_of_the_last_reply() {
        let dir = temp_dir("ingest-ahead");
        let store = Store::load(dir.clone());
        let cmp = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        store
            .op_append_message(cmp, "user".into(), "继续".into(), true)
            .unwrap();
        store
            .op_append_message(cmp, "assistant".into(), "Nacos".into(), true)
            .unwrap();
        store
            .op_append_message(cmp, "assistant".into(), "前后端已重新拉起".into(), true)
            .unwrap();
        let source = FakeBubbles::default();
        source.insert(cmp, "b1", user("2026-09-07T10:00:00.000Z", "继续"));
        source.insert(
            cmp,
            "b2",
            user("2026-12-01T12:00:00.000Z", "再次启动前后端"),
        );
        assert_eq!(ingest_turn_question(&store, &source, cmp), Ok(true));
        assert_eq!(
            session(&store, cmp)
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["继续", "Nacos", "再次启动前后端", "前后端已重新拉起"]
        );
        assert_eq!(
            ingest_turn_question(&store, &source, cmp),
            Ok(false),
            "已经是最新句：会话里有了，不再空转重试"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ingest_source_errors_are_reported_not_swallowed() {
        let dir = temp_dir("ingest-err");
        let store = Store::load(dir.clone());
        store
            .op_append_message("cmp", "assistant".into(), "答".into(), true)
            .unwrap();
        let source = FakeBubbles::default();
        *source.fail.lock().unwrap() = Some("database is locked".into());
        assert_eq!(
            ingest_turn_question(&store, &source, "cmp"),
            Err(BackfillMiss::Db("database is locked".into()))
        );
        assert_eq!(session(&store, "cmp").messages.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn turn_retrofill_only_touches_trailing_assistant_sessions() {
        let dir = temp_dir("turn-retro");
        let store = Store::load(dir.clone());
        let a = "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0";
        let b = "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";
        store
            .op_append_message(a, "user".into(), "继续".into(), true)
            .unwrap();
        store
            .op_append_message(a, "assistant".into(), "结果".into(), true)
            .unwrap();
        store
            .op_append_message(b, "user".into(), "刚敲的".into(), true)
            .unwrap();
        store
            .op_append_message("mcp-42-1", "assistant".into(), "答".into(), true)
            .unwrap();

        let source = FakeBubbles::default();
        source.insert(a, "b1", user("2026-09-07T10:00:00.000Z", "继续"));
        source.insert(a, "b2", user("2026-12-01T12:00:00.000Z", "再次启动前后端"));
        source.insert(b, "b1", user("2026-12-01T12:00:00.000Z", "刚敲的"));

        assert_eq!(retrofill_missing_turn_questions(&store, &source), (1, 1));
        assert_eq!(
            session(&store, a)
                .messages
                .iter()
                .map(|m| m.body.as_str())
                .collect::<Vec<_>>(),
            ["继续", "再次启动前后端", "结果"]
        );
        assert_eq!(session(&store, b).messages.len(), 1, "末条是 user 不读库");
        assert_eq!(session(&store, "mcp-42-1").messages.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 预建写下纯文字后，库里同句带 path → 就地换成带图 body，不追加第二条。
    #[test]
    fn enrich_replaces_the_same_plain_line_with_images_from_the_db() {
        let dir = temp_dir("enrich-images");
        let store = Store::load(dir.clone());
        let png_dir = dir.join("pix");
        fs::create_dir_all(&png_dir).unwrap();
        let png = png_dir.join("shot.png");
        fs::write(&png, b"foobar").unwrap();
        let path = png.to_string_lossy().into_owned();

        store
            .op_append_message("cmp", "user".into(), "看这张".into(), true)
            .unwrap();
        let source = FakeBubbles::default();
        source.insert(
            "cmp",
            "b1",
            user_with_image("2026-09-10T05:00:00.000Z", "看这张", &path),
        );

        assert_eq!(enrich_last_user_images(&store, &source, "cmp"), Ok(true));
        let filled = session(&store, "cmp");
        assert_eq!(filled.messages.len(), 1, "就地补图，不追加");
        assert!(
            filled.messages[0]
                .body
                .contains("data:image/png;base64,Zm9vYmFy"),
            "body={}",
            filled.messages[0].body
        );
        assert!(filled.messages[0].body.contains("看这张"));
        assert_eq!(
            enrich_last_user_images(&store, &source, "cmp"),
            Ok(false),
            "已经有图就不再写"
        );
        assert_eq!(
            backfill_first_question(&store, &source, "cmp"),
            Ok(false),
            "已有开场时走 enrich，不再当缺开场"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
