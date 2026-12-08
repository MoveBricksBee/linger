use crate::store::Store;
use serde_json::{json, Value};
use std::sync::{Mutex, OnceLock};
use tauri::Manager;

const UI: &str = include_str!("desktop_decisions_ui.js");
static LIVE: OnceLock<Mutex<Value>> = OnceLock::new();
static SERIAL: Mutex<()> = Mutex::new(());
static SURFACES: OnceLock<
    Mutex<std::collections::BTreeMap<String, super::native_surfaces::Cache>>,
> = OnceLock::new();
fn surface_engine(engine: &str) -> Result<super::native_surfaces::Engine, String> {
    match engine {
        "antigravity" => Ok(super::native_surfaces::Engine::Antigravity),
        "grok-bot" => Ok(super::native_surfaces::Engine::GrokBot),
        _ => Err("未知桌面客户端".into()),
    }
}
fn port(engine: &str) -> u16 {
    if engine == "antigravity" {
        super::antigravity_desktop::cdp_port()
    } else {
        super::grok_bot_cdp::cdp_port()
    }
}
fn eval_bound(engine: &str, args: Value, card: &Value) -> Result<Value, String> {
    if card["source"] != engine || card["surfacePort"].as_u64() != Some(port(engine) as u64) {
        return Err("[decision_not_sent] 原生窗口连接作用域已变化，请重新核对".into());
    }
    if card["surfaceConflict"] == true {
        return Err("原窗口回调归属不唯一".into());
    }
    super::native_surfaces::eval_bound(
        surface_engine(engine)?,
        port(engine),
        card["surfaceId"].as_str().ok_or("原窗口身份尚未核对")?,
        &format!("({UI})({args})"),
    )
}

fn eval(engine: &str, args: Value) -> Result<Value, String> {
    let expression = format!("({UI})({args})");
    match engine {
        "antigravity" => super::antigravity_desktop::eval_page(
            super::antigravity_desktop::cdp_port(),
            &expression,
        ),
        "grok-bot" => {
            super::grok_bot_cdp::eval_on_port(super::grok_bot_cdp::cdp_port(), &expression)
        }
        _ => Err("未知桌面客户端".into()),
    }
}
fn bindings(store: &Store, engine: &str) -> Vec<(String, String)> {
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|s| {
                s.extra.get("platform").and_then(Value::as_str) == Some(engine)
                    || (engine == "antigravity" && super::is_antigravity_id(&s.id))
                    || (engine == "grok-bot" && super::is_grok_bot_id(&s.id))
            })
            .filter_map(|s| {
                let id = if engine == "antigravity" {
                    s.extra
                        .get("antigravityConversationId")
                        .and_then(Value::as_str)
                        .or_else(|| s.id.strip_prefix("antigravity-"))
                } else {
                    s.extra.get("botAgentId").and_then(Value::as_str)
                }?;
                Some((s.id.clone(), id.to_owned()))
            })
            .collect()
    })
}
pub fn live() -> Value {
    LIVE.get_or_init(|| Mutex::new(json!({})))
        .lock()
        .unwrap()
        .clone()
}
pub fn decision_status(
    store: &Store,
    session: &str,
    bubble: &str,
    card: &Value,
) -> Result<Value, String> {
    let _guard = SERIAL.lock().unwrap();
    let engine = store
        .read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|s| s.id == session)
                .and_then(|s| s.extra.get("platform"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .ok_or("未知客户端会话")?;
    let pairs = bindings(store, &engine);
    let thread = pairs
        .iter()
        .find(|(s, _)| s == session)
        .map(|(_, t)| t)
        .ok_or("会话未绑定客户端线程")?;
    if pairs.iter().filter(|(_, t)| t == thread).count() != 1 {
        return Err("客户端线程绑定不唯一".into());
    }
    eval_bound(
        &engine,
        json!({"engine":engine,"op":"inspect","threadId":thread,"bubbleId":bubble,"expectedOwner":card["ownerId"]}),
        card,
    )
}
pub fn resolve(
    store: &Store,
    session: &str,
    bubble: &str,
    kind: &str,
    action: &str,
    answers: Option<&Value>,
) -> Result<Value, String> {
    resolve_bound(store, session, bubble, kind, action, answers, None)
}
pub fn resolve_bound(
    store: &Store,
    session: &str,
    bubble: &str,
    kind: &str,
    action: &str,
    answers: Option<&Value>,
    card: Option<&Value>,
) -> Result<Value, String> {
    let _guard = SERIAL.lock().unwrap();
    let engine = store
        .read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|s| s.id == session)
                .and_then(|s| s.extra.get("platform"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .ok_or("未知客户端会话")?;
    let pairs = bindings(store, &engine);
    let thread = pairs
        .iter()
        .find(|(s, _)| s == session)
        .map(|(_, t)| t)
        .ok_or("会话未绑定客户端线程")?;
    if pairs.iter().filter(|(_, t)| t == thread).count() != 1 {
        return Err("客户端线程绑定不唯一".into());
    }
    let args = json!({"engine":engine,"op":"resolve","threadId":thread,"bubbleId":bubble,"kind":kind,"action":action,"answers":answers.unwrap_or(&json!([])),"expectedOwner":card.and_then(|c|c.get("ownerId"))});
    let result = if let Some(card) = card {
        eval_bound(&engine, args, card)
    } else {
        eval(&engine, args)
    }?;
    LIVE.get_or_init(|| Mutex::new(json!({})))
        .lock()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove(session);
    crate::bridge::request_state_push();
    Ok(result)
}
pub fn spawn(app: tauri::AppHandle) {
    let _=std::thread::Builder::new().name("desktop-decisions".into()).spawn(move||loop{
        {
            let _guard=SERIAL.lock().unwrap();let mut next=json!({});
            for engine in ["antigravity","grok-bot"]{
                let pairs=bindings(&app.state::<Store>(),engine);if pairs.is_empty(){continue}
                let args=json!({"engine":engine});
                let mut caches=SURFACES.get_or_init(||Mutex::new(std::collections::BTreeMap::new())).lock().unwrap();let cache=caches.entry(engine.into()).or_default();
                cache.poll(surface_engine(engine).unwrap(),port(engine),&format!("({UI})({args})"));
                for(session,thread)in &pairs{
                    if pairs.iter().filter(|(_,t)|t==thread).count()!=1{continue;}
                    let decisions=cache.decisions(thread);if !decisions.is_empty(){next[session]=json!({"source":engine,"pendingDecision":decisions.first(),"decisions":decisions,"decisionCount":decisions.len(),"generating":false});}
                }
            }
            let mut live=LIVE.get_or_init(||Mutex::new(json!({}))).lock().unwrap();if *live!=next{*live=next;crate::bridge::request_state_push();}
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
}
