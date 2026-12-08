//! Admission and trusted native evidence; model text never grants host authority.
use super::*;
use std::collections::HashMap;
static HOST_REPO: OnceLock<PathBuf> = OnceLock::new();
pub fn bind_external_host(directory: &Path) {
    let _ = HOST_REPO.set(directory.join("session_autonomy.db"));
}
#[derive(Clone)]
struct Progress {
    thread: String,
    turn: String,
    sequence: u64,
    at: i64,
}
static CHECKPOINTS: OnceLock<Mutex<HashMap<String, (String, String, String, Value)>>> =
    OnceLock::new();
static PROGRESS: OnceLock<Mutex<HashMap<String, Progress>>> = OnceLock::new();
pub fn native_event(
    session: &str,
    thread: &str,
    owned_turn: Option<&str>,
    method: &str,
    p: &Value,
) {
    let Some(turn) = owned_turn else {
        return;
    };
    if p["threadId"] != thread || p["turnId"] != turn {
        return;
    }
    if method=="thread/tokenUsage/updated" {queue_native_usage(session,thread,turn,&p["tokenUsage"]);return;}
    if method == "item/started"
        && p["item"]["type"] == "mcpToolCall"
        && p["item"]["server"] == "linger"
        && p["item"]["tool"]
            .as_str()
            .is_some_and(|v| v.ends_with("wait_for_user_input"))
    {
        let args = if p["item"]["arguments"].is_string() {
            serde_json::from_str(p["item"]["arguments"].as_str().unwrap()).unwrap_or(Value::Null)
        } else {
            p["item"]["arguments"].clone()
        };
        if args["executionReport"].is_object() {
            if let Some(id) = p["item"]["id"].as_str() {
                CHECKPOINTS
                    .get_or_init(Default::default)
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(
                        session.into(),
                        (
                            thread.into(),
                            turn.into(),
                            id.into(),
                            args["executionReport"].clone(),
                        ),
                    );
            }
        }
    }
    let actual = matches!(
        method,
        "item/agentMessage/delta" | "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta"
    ) || method == "item/started"
        && matches!(
            p["item"]["type"].as_str(),
            Some("reasoning" | "commandExecution" | "mcpToolCall" | "webSearch" | "fileChange")
        );
    let renewal_tool = p["item"]["type"] == "mcpToolCall"
        && p["item"]["server"] == "linger"
        && p["item"]["tool"]
            .as_str()
            .is_some_and(|v| v.ends_with("wait_for_user_input"));
    if !actual || renewal_tool {
        return;
    }
    let mut events = PROGRESS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let sequence = events
        .get(session)
        .map(|v| v.sequence)
        .unwrap_or(0)
        .saturating_add(1);
    events.insert(
        session.into(),
        Progress {
            thread: thread.into(),
            turn: turn.into(),
            sequence,
            at: crate::store::now_ms(),
        },
    );
}
pub(super) fn progress(session: &str, thread: &str, turn: &str, since: i64) -> Option<u64> {
    PROGRESS
        .get_or_init(Default::default)
        .lock()
        .ok()?
        .get(session)
        .filter(|v| v.thread == thread && v.turn == turn && v.at >= since)
        .map(|v| v.sequence)
}
pub fn guard_delivery(session: &str, delivery: &str, text: &str) -> Result<()> {
    if !delivery.starts_with("autonomy:") {
        if delivery.starts_with("auto-") || delivery.starts_with("auto:") {
            return if automatic_allowed(session) {
                Ok(())
            } else {
                Err("旧自动回复已被托管模式阻止".into())
            };
        }
        if INTERNAL.with(Cell::get) {
            if let Some(app) = APP.get() {
                if runtime(app)
                    .find(session)
                    .or_else(|e| if managed(session) { Err(e) } else { Ok(None) })?
                    .is_some_and(|g| {
                        (g.mode == Mode::Unattended && !g.phase.terminal())
                            || runtime(app)
                                .with_repo(|r| {
                                    Ok(r.runtime(&g.id)?.stop_requested
                                        && r.claim_token(&g.id)?.is_some())
                                })
                                .unwrap_or(true)
                    })
                {
                    return Err("人工发送与托管恢复发生竞争，请重新发送".into());
                }
            }
            return Ok(());
        }
        return guard_send(session, false);
    }
    let app = APP.get().ok_or("autonomy_not_attached")?;
    let identity = session_identity(app, session);
    runtime(app).with_repo(|r| {
        let intent = r
            .pending()?
            .into_iter()
            .find(|i| i.delivery_id == delivery)
            .ok_or("autonomy_intent_missing")?;
        let goal = r.get(&intent.goal_id)?;
        let binding = r.binding(&goal.id)?.ok_or("autonomy_binding_missing")?;
        let payload: Value =
            serde_json::from_str(&intent.payload).map_err(|_| "autonomy_payload_invalid")?;
        if binding.session_id != session
            || !visible_account(&goal, chatgpt_owner(&identity))
            || intent.state != DeliveryState::Sending
            || goal.mode != Mode::Unattended
            || goal.generation != intent.generation
            || goal.requirement_revision != intent.requirement_revision
            || payload["text"] != text
            || r.claim_token(&goal.id)? != Some((intent.resource_token, goal.generation))
        {
            return Err("autonomy_stale_dispatch".into());
        }
        Ok(())
    })
}
pub fn preserve_session(session: &str) -> Result<()> {
    let Some(app) = APP.get() else {
        return Ok(());
    };
    let state = runtime(app);
    if let Some(g) =
        state
            .find(session)
            .or_else(|e| if managed(session) { Err(e) } else { Ok(None) })?
    {
        if !g.phase.terminal() || state.with_repo(|r| r.claim_token(&g.id))?.is_some() {
            return Err("该会话有托管需求，请先停止并等待写入收束后再删除或归档".into());
        }
    }
    Ok(())
}

pub(crate) fn removal_blockers(store: &Store, ids: &std::collections::BTreeSet<&str>, local_recycle: bool)
    -> Result<Vec<crate::session_list::RemovalBlock>>
{
    let Some(app) = APP.get() else { return Ok(vec![]); };
    if app.try_state::<Store>().is_none_or(|current| current.dir() != store.dir()) { return Ok(vec![]); }
    let state = runtime(app);
    let pinned = crate::quota::chatgpt_pinned_identity();
    let mut blocks = state.with_repo(|repo| repo.removal_blockers(ids, chatgpt_owner(&pinned), local_recycle))?;
    // Some credential stores only prove ownership on an explicit identity read.
    if chatgpt_owner(&pinned).is_none() && blocks.iter().any(|block| block.1 == "account") {
        let identity = crate::quota::chatgpt_execution_identity();
        if let Some(owner) = chatgpt_owner(&identity) {
            blocks = state.with_repo(|repo| repo.removal_blockers(ids, Some(owner), local_recycle))?;
        }
    }
    Ok(blocks.into_iter()
        .map(|(session, kind, id, title)| crate::session_list::RemovalBlock::new(session, kind, id, title))
        .collect())
}
/// Opaque legacy executors keep their internal locks and acquire one common
/// exclusive fence. Stale claims remain until their original lifecycle proves drain.
pub fn external_claim(owner: &str) -> Result<()> {
    let Some(app) = APP.get() else {
        return if let Some(path) = HOST_REPO.get() {
            Repository::open(path)?.acquire(
                owner,
                owner,
                0,
                &[Resource::Fence {
                    domain: "workspace-writers".into(),
                    shared: false,
                }],
            )
        } else {
            Ok(())
        };
    };
    runtime(app).with_repo(|r| {
        r.acquire(
            owner,
            owner,
            0,
            &[Resource::Fence {
                domain: "workspace-writers".into(),
                shared: false,
            }],
        )
    })
}
pub fn external_release(owner: &str, writers_settled: bool) -> Result<()> {
    let Some(app) = APP.get() else {
        return if let Some(path) = HOST_REPO.get() {
            Repository::open(path)?.release(owner, owner, writers_settled)
        } else {
            Ok(())
        };
    };
    runtime(app).with_repo(|r| r.release(owner, owner, writers_settled))
}

pub(super) fn checkpoint(
    session: &str,
    thread: &str,
    turn: &str,
    report: &Value,
) -> Option<String> {
    CHECKPOINTS
        .get_or_init(Default::default)
        .lock()
        .ok()?
        .get(session)
        .filter(|(t, u, _, r)| t == thread && u == turn && r == report)
        .map(|(_, _, id, _)| id.clone())
}

static DISPATCH_BOUNDARY: Mutex<()> = Mutex::new(());
pub(crate) fn dispatch_boundary() -> Result<std::sync::MutexGuard<'static, ()>> {
    DISPATCH_BOUNDARY
        .lock()
        .map_err(|_| "autonomy_dispatch_boundary_poisoned".into())
}

pub(crate) fn try_dispatch_boundary() -> Option<std::sync::MutexGuard<'static, ()>> {
    DISPATCH_BOUNDARY.try_lock().ok()
}
pub(crate) fn guard_checkpoint(
    session: &str,
    delivery: &str,
    request: &str,
    control: &Value,
) -> Result<()> {
    let app = APP.get().ok_or("autonomy_not_attached")?;
    crate::platforms::chatgpt_lifecycle::guard_send(&app.state::<Store>(), &app.state::<WaitState>(), session)?;
    let identity = session_identity(app, session);
    runtime(app).with_repo(|r| {
        let i = r
            .pending()?
            .into_iter()
            .find(|i| i.delivery_id == delivery)
            .ok_or("autonomy_intent_missing")?;
        let g = r.get(&i.goal_id)?;
        let b = r.binding(&g.id)?.ok_or("autonomy_binding_missing")?;
        let p: Value = serde_json::from_str(&i.payload).map_err(|_| "autonomy_payload_invalid")?;
        if b.session_id != session
            || !visible_account(&g, chatgpt_owner(&identity))
            || g.mode != Mode::Unattended
            || i.state != DeliveryState::Sending
            || g.generation != i.generation
            || g.requirement_revision != i.requirement_revision
            || p["request"] != request
            || control["goalId"] != g.id
            || control["generation"] != g.generation
            || r.claim_token(&g.id)? != Some((i.resource_token, g.generation))
        {
            return Err("autonomy_stale_dispatch".into());
        }
        if p["kind"] == "finalize" {
            if p["control"] != *control {
                return Err("autonomy_payload_conflict".into());
            }
        } else if p["kind"] != "checkpoint" || p["text"] != control["text"] {
            return Err("autonomy_payload_conflict".into());
        }
        Ok(())
    })
}

pub fn external_claim_fresh(owner: &str) -> Result<bool> {
    let Some(app) = APP.get() else {
        external_claim(owner)?;
        return Ok(false);
    };
    runtime(app).with_repo(|r| {
        let fresh = r.claim_token(owner)?.is_none();
        r.acquire(
            owner,
            owner,
            0,
            &[Resource::Fence {
                domain: "workspace-writers".into(),
                shared: false,
            }],
        )?;
        Ok(fresh)
    })
}

pub(crate) fn claim_workflow_writer(app: &AppHandle) -> Result<bool> {
    runtime(app).with_repo(Repository::acquire_workflow_writer)
}

pub fn external_claim_present(owner: &str) -> Result<bool> {
    if let Some(app) = APP.get() {
        return runtime(app).with_repo(|r| Ok(r.claim_token(owner)?.is_some()));
    }
    if let Some(path) = HOST_REPO.get() {
        return Ok(Repository::open(path)?.claim_token(owner)?.is_some());
    }
    Ok(false)
}

pub fn guard_native_stop(
    session: &str,
    id: &str,
    generation: u64,
    expected: &str,
    current: Option<&str>,
) -> Result<()> {
    let app = APP.get().ok_or("autonomy_not_attached")?;
    let receipt = app.state::<Store>().read(|d| {
        d.sessions
            .sessions
            .iter()
            .find(|s| s.id == session)
            .and_then(|s| s.extra.get("chatgptNativeReceipt"))
            .cloned()
            .unwrap_or(Value::Null)
    });
    runtime(app).with_repo(|r| {
        let goal = r.get(id)?;
        let state = r.runtime(id)?;
        if goal.generation != generation
            || state.manual_takeover
            || r.binding(id)?.is_none_or(|b| b.session_id != session)
            || !(state.stop_requested || (goal.mode == Mode::Unattended && state.finalize_sent))
        {
            return Err("autonomy_stale_stop".into());
        }
        if let Some(turn) = current.filter(|turn| *turn != expected) {
            let owned = receipt["turnId"].as_str() == Some(turn)
                && r.intents_for(id)?.iter().any(|i| {
                    receipt["deliveryId"] == i.delivery_id
                        && matches!(
                            i.state,
                            DeliveryState::Sending
                                | DeliveryState::Unknown
                                | DeliveryState::Accepted
                                | DeliveryState::Finished
                        )
                });
            if !owned {
                return Err("autonomy_stop_turn_changed".into());
            }
        }
        Ok(())
    })
}
