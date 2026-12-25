//! Ordinary, persistent ChatGPT conversations over a privately owned native stdio host.
//! Missing transport metadata always means desktop; an uncertain send is never replayed.
mod process;
mod review_evidence;
#[cfg(any(windows, target_os = "macos"))]
mod durable;
mod writer_handoff;
mod quota_resume;
pub(crate) mod task_recovery;
#[cfg(test)]
mod tests;

use base64::Engine;
use sha2::{Digest,Sha256};
use serde_json::{json, Value};
use std::{collections::{HashMap, VecDeque}, fs, io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf}, process::Command,
    sync::{atomic::{AtomicBool,Ordering},mpsc::{self, Receiver, Sender, SyncSender}, Arc, Mutex, OnceLock}, time::{Duration, Instant}};
use tauri::{AppHandle, Manager};
use crate::{store::{Store, Message, Session}, wait::WaitState};
use crate::session_autonomy::GoalOwner;
use crate::workflows::runtime::WorkflowDispatch;

const RPC_TIMEOUT: Duration = Duration::from_secs(25);
const FIRST_REPLY_WARMUP_WINDOW: Duration = Duration::from_secs(10);

/// The inventory shows the same generated instructions used for create/resume.
pub(crate) fn wait_instructions(session: &str) -> String {
    format!("You are running in Linger's silent ChatGPT channel. This conversation is bound to Linger session {}. Follow workspace/user instructions. For interactive replies use the configured linger wait_for_user_input tool, always pass sessionId {}. Keep the same session binding on renewals. Do not create or select desktop UI conversations to send messages. Never claim a tool action completed without its result.",session,session)
}
// Preserve the existing eight 12-MiB base64 attachments. SDK user-item echoes
// must fit as well; keep the queue small instead of dropping legitimate frames.
const MAX_FRAME_BYTES: usize = 128 * 1024 * 1024;
const MAX_INPUT_BYTES: usize = 104 * 1024 * 1024;
const FILE_PREVIEW_CHARS:usize=256_000;
const FILE_ITEM_BYTES:usize=2*1024*1024;
const FILE_HISTORY_BYTES:usize=8*1024*1024;
const FILE_HISTORY_ITEMS:usize=128;
const UNCERTAIN: &str = "[delivery_unknown] 静默发送的受理状态尚未确认，已暂停重发；请等待历史核对或新建会话";
pub(crate) const WRITER_CONFLICT: &str = "[native_writer_conflict]";
pub(crate) const REVIEW_INVENTORY_UNCONFIRMED: &str = "静默引擎未确认评审会话的外部工具均已关闭，本次未发送";
pub fn delivery_unknown(error:&str)->bool { error.contains("[delivery_unknown]") }
static APP: OnceLock<AppHandle> = OnceLock::new();
static OWNERS: OnceLock<Mutex<HashMap<String, Arc<Handle>>>> = OnceLock::new();
static LIVE: OnceLock<Mutex<Value>> = OnceLock::new();
static FIRST_REPLY_WARMUP_IN_USE: AtomicBool = AtomicBool::new(false);
#[cfg(debug_assertions)]
static TEST_EXECUTABLE: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
#[cfg(debug_assertions)]
static TEST_SHARED_PIPE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

#[cfg(debug_assertions)]
pub(crate) fn set_test_shared_pipe(value:String)->Result<(),String>{
    let valid=if cfg!(windows){value.starts_with(r"\\.\pipe\linger-shared-owner-test-")}else{
        let path=Path::new(&value);
        path.is_absolute() && path.file_name().and_then(|n|n.to_str()).is_some_and(|n|n.starts_with("lg-shared-")&&n.ends_with(".sock"))
            && path.parent().and_then(|p|p.canonicalize().ok()).is_some_and(|parent|
                std::env::temp_dir().canonicalize().is_ok_and(|temp|temp==parent))
    };
    if !valid{return Err("共享连接测试管道无效".into());}
    *TEST_SHARED_PIPE.get_or_init(||Mutex::new(None)).lock().map_err(|_|"测试管道锁不可用")?=Some(value);Ok(())
}

#[cfg(debug_assertions)]
pub(crate) fn set_test_executable(path:PathBuf)->Result<(),String>{
    if !path.is_absolute() || !path.is_file(){return Err("无效的隔离测试引擎路径".into());}
    let mut value=TEST_EXECUTABLE.get_or_init(||Mutex::new(None)).lock().map_err(|_|"测试引擎锁不可用")?;
    if value.as_ref().is_some_and(|old|old!=&path){return Err("隔离测试引擎已固定".into());}
    *value=Some(path);Ok(())
}

pub fn transport(value: Option<&str>) -> Result<&'static str, String> {
    match value.unwrap_or("desktop") { "desktop" => Ok("desktop"), "silent" => Ok("silent"), _ => Err("无效的 ChatGPT 通道".into()) }
}
pub fn is_silent(store: &Store, session: &str) -> bool {
    store.read(|d| d.sessions.sessions.iter().any(|s| s.id == session
        && s.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent")
        && match s.extra.get("platform").and_then(Value::as_str) {Some(platform)=>platform=="chatgpt",None=>super::is_chatgpt_id(&s.id)}
        && !["grok-","grokbot-","claude-","kiro-","antigravity-"].iter().any(|prefix|s.id.starts_with(prefix))))
}
pub fn is_silent_attached(session: &str) -> bool {
    APP.get().is_some_and(|app| is_silent(&app.state::<Store>(), session))
}
pub fn live(mut value: Value) -> Value {
    if let (Some(out), Some(owned)) = (value.as_object_mut(), LIVE.get_or_init(|| Mutex::new(json!({}))).lock().unwrap().as_object()) {
        for(id,native) in owned {
            let mut row=native.clone();
            let mut cards=native["decisions"].as_array().cloned().unwrap_or_else(||native.get("pendingDecision").filter(|c|!c.is_null()).cloned().into_iter().collect());
            if let Some(renderer)=out.get(id) {for c in renderer["decisions"].as_array().into_iter().flatten().filter(|c|c["bubbleId"].as_str().is_some_and(|id|id.starts_with("async:"))){if !cards.iter().any(|old|old["bubbleId"]==c["bubbleId"]){cards.push(c.clone());}}}
            row["pendingDecision"]=cards.first().cloned().unwrap_or(Value::Null);row["decisionCount"]=json!(cards.len());row["decisions"]=json!(cards);out.insert(id.clone(),row);
        }
    }
    value
}
pub(crate) fn overlay_runtime_statuses(store: &Store, snapshot: &mut Value) {
    overlay_runtime_statuses_with(store, snapshot, &live(json!({})));
}

fn overlay_runtime_statuses_with(store: &Store, snapshot: &mut Value, owned: &Value) {
    // WaitState expires inferred replies after 30 minutes. A native actor has
    // explicit turn completion, so a long task must still look busy until then.
    // Only live owners count; persisted "running" metadata cannot prove liveness.
    let active = store.read(|data| data.sessions.sessions.iter().filter_map(|session| {
        if session.extra.get("chatgptTransport").and_then(Value::as_str) != Some("silent")
            || owned[&session.id]["chatgptTransport"] != "silent"
            || owned[&session.id]["generating"] != true { return None; }
        let since = if owned[&session.id]["externalGenerating"]==true {
            owned[&session.id]["observedSince"].as_i64().filter(|at|*at>0).unwrap_or(0)
        }else{session.messages.iter().rev().find(|message| message.role == "user").map(|message| message.ts).unwrap_or(0)};
        Some((session.id.clone(), since))
    }).collect::<Vec<_>>());
    let Some(object) = snapshot.as_object_mut() else { return; };
    let Some(statuses) = object.entry("sessionRuntimeStatuses").or_insert_with(||json!({})).as_object_mut() else { return; };
    for (id, since) in active {
        // A live MCP wait takes priority over the still-open native turn.
        statuses.entry(id).or_insert_with(||json!({"status":"replying","label":"回复中","since":since,"composerId":null}));
    }
}
fn publish(session: &str, decision: Value, busy: bool, error: Option<&str>) {
    publish_observed(session,decision,busy,false,0,error);
}
fn publish_observed(session:&str,decision:Value,busy:bool,external:bool,since:i64,error:Option<&str>){
    LIVE.get_or_init(|| Mutex::new(json!({}))).lock().unwrap()[session] = json!({
        "source":"chatgpt","chatgptTransport":"silent","pendingDecision":decision,"generating":busy||external,
        "externalGenerating":external&&!busy,"observedSince":since,"error":error});
    crate::bridge::request_state_push();
}

pub fn attach(app: AppHandle) {
    if APP.set(app.clone()).is_err() { return; }
    let _ = std::thread::Builder::new().name("chatgpt-native-recovery".into()).spawn(move || {
        let store = app.state::<Store>();
        let wait = app.state::<WaitState>();
        match restore_interruption_notices(&store) {
            Ok(true) => crate::bridge::request_state_push(),
            Ok(false) => {},
            Err(error) => eprintln!("[chatgpt-native] interrupted turn history: {error}"),
        }
        let ids = store.read(|d| d.sessions.sessions.iter().filter(|s| s.extra.get("chatgptTransport").and_then(Value::as_str)==Some("silent"))
            .map(|s|(s.id.clone(),s.extra.get("chatgptNativeReceipt").is_some_and(|r|r["localStopped"]!=true && matches!(r["status"].as_str(),Some("sending"|"unknown"|"accepted"))),
                s.extra.get("chatgptThreadId").and_then(Value::as_str).is_some_and(|id|!id.is_empty()))).collect::<Vec<_>>());
        for (id,recover,bound) in ids {
            if !is_silent(&store,&id){continue;}
            let live=match durable_owner_live(&store,&id){
                Ok(live)=>live,
                Err(error)=>{eprintln!("[chatgpt-native] owner discovery {id}: {error}");continue;}
            };
            if !live { wait.drop_parked_waits(&id); }
            if recover || wait.is_replying(&id) || (live && bound) {if let Ok(owner)=owner(&store,&wait,&id){schedule_recovery(&owner);}}
        }
        task_recovery::recover_on_startup(app.clone());
    });
}

fn durable_owner_live(_store: &Store, _session: &str) -> Result<bool,String> {
    #[cfg(any(windows, target_os = "macos"))]
    { durable::live(&_store.dir().join("chatgpt-native"), _session) }
    #[cfg(not(any(windows, target_os = "macos")))]
    { Ok(false) }
}

fn restore_interruption_notices(store: &Store) -> Result<bool, String> {
    let limit = store.read(|d| d.settings.max_messages as usize);
    store.mutate_sessions_if_dirty(|data| {
        let mut changed = false;
        for session in &mut data.sessions {
            if session.extra.get("chatgptNativeState").and_then(Value::as_str) == Some("interrupted") {
                changed |= append_interruption_notice(session, limit);
            }
            changed |= quota_resume::mark(session);
        }
        (changed, changed)
    })
}

// One native turn can serve several Linger questions through MCP waits.
// Attach host feedback only to the unanswered question owned by this receipt.
fn append_interruption_notice(session: &mut Session, limit: usize) -> bool {
    let Some(receipt) = session.extra.get("chatgptNativeReceipt") else { return false; };
    if session.extra.get("chatgptTransport").and_then(Value::as_str) != Some("silent")
        || receipt["status"] != "interrupted" || receipt["stopRequested"] == true || receipt["localStopped"] == true {
        return false;
    }
    let Some(turn) = receipt["turnId"].as_str().filter(|id| !id.is_empty()) else { return false; };
    let Some(thread) = session.extra.get("chatgptThreadId").and_then(Value::as_str).filter(|id| !id.is_empty()) else { return false; };
    let Some(index) = session.messages.iter().rposition(|m| m.role == "user") else { return false; };
    let user = &session.messages[index];
    let finished_at = receipt["finishedAt"].as_i64().unwrap_or_else(crate::store::now_ms);
    if user.extra.get("chatgptNativeThreadId").and_then(Value::as_str) != Some(thread)
        || user.extra.get("chatgptNativeTurnId").and_then(Value::as_str) != Some(turn)
        || user.ts > finished_at || receipt["interruptionNoticeFor"] == user.id.as_str()
        || session.messages[index + 1..].iter().any(|m| !m.body.trim().is_empty()) {
        return false;
    }
    let notice = Message {
        id: crate::store::gen_id("m"),
        role: "system".into(),
        ts: finished_at,
        body: "本轮执行已中断，未收到最终回复。可以在此会话继续。".into(),
        extra: serde_json::Map::from_iter([
            ("chatgptNativeOutcome".into(), json!("interrupted")),
            ("chatgptNativeUserMessageId".into(), json!(user.id)),
        ]),
    };
    // A deliberately deleted notice must not reappear at the next startup.
    if let Some(receipt) = session.extra.get_mut("chatgptNativeReceipt") {
        receipt["interruptionNoticeFor"] = json!(user.id);
    }
    session.messages.push(notice);
    if limit > 0 && session.messages.len() > limit {
        session.messages.drain(..session.messages.len() - limit);
    }
    true
}

pub fn preflight() -> Result<(), String> {
    let _ = executable()?;
    super::chatgpt_models::read().map(|_| ())
}
pub fn create_session(store: &Store, cwd: &str, model: &str, effort: &str, params: Option<&Value>) -> Result<Value, String> {
    let binding = crate::client_accounts::binding_for_model(store, model)?;
    create_draft(store, cwd, model, effort, params, super::chatgpt_desktop::DraftTransport::Silent(binding))
}

/// Creates an ordinary silent draft bound explicitly to `binding`, reusing
/// `with_chatgpt_binding` and `validate_options`. Preserves foreground focus
/// unless the user is currently viewing `follow_source_session`.
pub(crate) fn create_session_with_binding(
    store: &Store,
    cwd: &str,
    model: &str,
    effort: &str,
    params: Option<&Value>,
    binding: Value,
    follow_source_session: Option<&str>,
    extra_seed: Option<Value>,
) -> Result<Value, String> {
    let previous_active = store.read(|d| d.sessions.active_session_id.clone());
    let created = create_draft(
        store,
        cwd,
        model,
        effort,
        params,
        super::chatgpt_desktop::DraftTransport::Silent(Some(binding)),
    )?;
    let new_id = created["sessionId"].as_str().unwrap_or("");
    if !new_id.is_empty() {
        let should_follow = match follow_source_session {
            Some(source) => previous_active.as_deref() == Some(source),
            None => true,
        };
        let _ = store.mutate_sessions(|data| {
            if !should_follow {
                data.active_session_id = previous_active.clone();
            }
            if let Some(extra) = extra_seed.as_ref().and_then(Value::as_object) {
                if let Some(row) = data.sessions.iter_mut().find(|s| s.id == new_id) {
                    for (k, v) in extra {
                        row.extra.insert(k.clone(), v.clone());
                    }
                }
            }
        });
        crate::bridge::request_state_push();
    }
    Ok(created)
}

pub(crate) const ACCOUNT_BINDING: &str = "chatgptClientAccountBinding";

pub(crate) fn session_binding(store: &Store, session: &str) -> Option<Value> {
    store.read(|d| d.sessions.sessions.iter().find(|row| row.id == session)
        .and_then(|row| row.extra.get(ACCOUNT_BINDING)).cloned())
}

fn verify_bound_identity(binding: &Value, identity: &Value) -> Result<(), String> {
    if ["userId", "accountId"].iter().all(|&key| {
        binding[key].as_str().is_some_and(|expected| !expected.trim().is_empty() && identity[key].as_str() == Some(expected))
    }) {
        Ok(())
    } else {
        Err("静默引擎登录的用户或工作区与此会话绑定的账号不符".into())
    }
}

fn bound_quota_event(session: &crate::store::Session, turn: &str) -> Option<Value> {
    let mut event = session.extra.get(ACCOUNT_BINDING)?.clone();
    let receipt = writer_handoff::quota_receipt(&session.extra)?;
    if receipt["turnId"] != turn { return None; }
    event["sessionId"] = json!(session.id);
    event["turnId"] = json!(turn);
    if let Some(model) = session.extra.get("chatgptAppliedModel").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        event["model"] = json!(model);
    }
    Some(event)
}

pub(crate) fn create_workflow_session(store: &Store, cwd: &str) -> Result<Value, String> {
    create_workflow_session_with_binding(store, cwd, None)
}

pub(crate) fn create_workflow_session_with_binding(
    store: &Store,
    cwd: &str,
    binding: Option<Value>,
) -> Result<Value, String> {
    create_draft(store, cwd, "", "", None, super::chatgpt_desktop::DraftTransport::Silent(binding))
}

pub(crate) fn create_workflow_review_session(store: &Store, cwd: &str) -> Result<Value, String> {
    create_workflow_review_session_with_binding(store, cwd, None)
}

pub(crate) fn create_workflow_review_session_with_binding(
    store: &Store,
    cwd: &str,
    binding: Option<Value>,
) -> Result<Value, String> {
    create_draft(
        store,
        cwd,
        "",
        "",
        None,
        super::chatgpt_desktop::DraftTransport::SilentWorkflowReview(binding),
    )
}

fn is_workflow_review_session(store: &Store, id: &str) -> bool {
    store.read(|d| d.sessions.sessions.iter().find(|s| s.id == id).is_some_and(|s|
        s.extra.get("chatgptTransport").and_then(Value::as_str) == Some("silent")
        && s.extra.get("chatgptWorkflowReview").and_then(Value::as_bool) == Some(true)))
}

pub(crate) fn check_workflow_review_session(store: &Store, id: &str) -> Result<(), String> {
    if is_workflow_review_session(store, id) {
        Ok(())
    } else {
        Err("静默 Review 需要只读专用会话，请选择「新建专用会话」".into())
    }
}

/// Native dynamic tools stay bound to the thread that registered them. Older
/// threads can still accept inline reviews, but cannot acquire a tool on resume.
pub(crate) fn check_workflow_review_evidence_session(store: &Store, id: &str) -> Result<(), String> {
    check_workflow_review_session(store, id)?;
    let supported = store.read(|data| data.sessions.sessions.iter().find(|row| row.id == id)
        .is_some_and(|row| {
            let thread = row.extra.get("chatgptThreadId").and_then(Value::as_str).filter(|id| !id.is_empty());
            thread.is_none() || thread == row.extra.get("chatgptReviewEvidenceThreadId").and_then(Value::as_str)
        }));
    if supported { Ok(()) } else { Err("此评审线程创建时未注册分页证据工具，请为 Review 新建专用会话".into()) }
}

fn create_draft(store: &Store, cwd: &str, model: &str, effort: &str, params: Option<&Value>,
                transport: super::chatgpt_desktop::DraftTransport) -> Result<Value, String> {
    if cwd.trim().is_empty() { return Err("缺少工作区路径".into()); }
    let profile = match &transport {
        super::chatgpt_desktop::DraftTransport::Silent(binding)
        | super::chatgpt_desktop::DraftTransport::SilentWorkflowReview(binding) => binding.as_ref(),
        _ => None,
    };
    let options = validate_options(store, profile, model, effort, params)?;
    let binding = profile.cloned();
    let id = super::chatgpt_desktop::draft_linger_id(std::process::id(), crate::store::now_ms());
    let persist = || super::chatgpt_desktop::seed_session_configured(
        store, &id, cwd, "", "", true, (&options.0, &options.1, &options.2),
        transport,
    );
    if let Some(binding) = binding {
        crate::client_accounts::with_chatgpt_binding(store, &binding, persist)?;
    } else {
        persist()?;
    }
    crate::bridge::request_state_push();
    Ok(json!({"ok":true,"sessionId":id,"engine":"chatgpt","transport":"silent","chatgptTransport":"silent","threadId":"","draft":true}))
}

fn validate_options(store: &Store, binding: Option<&Value>, model: &str, effort: &str, params: Option<&Value>) -> Result<(String,String,String),String> {
    let tier=params.and_then(Value::as_array).and_then(|a|a.iter().find(|p|p["id"]=="serviceTier")).and_then(|p|p["value"].as_str()).unwrap_or("");
    if model.is_empty() && effort.is_empty() && tier.is_empty() { return Ok((String::new(),String::new(),String::new())); }
    let (catalog, profile_default) = match binding {
        Some(binding) => read_profile_models(store, binding, model.is_empty())?,
        None => (super::chatgpt_models::read()?, None),
    };
    {
        let effective = match (model.is_empty(), profile_default) {
            (true, Some(default)) => default,
            (true, None) => super::chatgpt_models::default_model()?,
            (false, _) => model.to_owned(),
        };
        let item=catalog["models"].as_array().and_then(|a|a.iter().find(|p|p["id"]==effective)).ok_or("所选模型当前不可用")?;
        if !effort.is_empty() && !item["efforts"].as_array().is_some_and(|a|a.iter().any(|p|p["id"]==effort)) {return Err("此模型不支持所选推理档位".into());}
        if !tier.is_empty() && !item["params"].as_array().into_iter().flatten().filter(|p|p["id"]=="serviceTier")
            .any(|p|p["values"].as_array().is_some_and(|a|a.iter().any(|v|v["value"]==tier))) {return Err("此模型不支持所选速度".into());}
    }
    Ok((model.into(),effort.into(),tier.into()))
}

fn image_input(images:&[Value])->Result<Vec<Value>,String>{
    if images.len()>8 {return Err("图片最多8张".into());}
    images.iter().map(|image| {
        let (_,mime,data)=crate::wait::image_markdown_parts(image).ok_or("无效图片")?;
        if !matches!(mime.to_ascii_lowercase().as_str(),"image/png"|"image/jpeg"|"image/jpg"|"image/gif"|"image/webp"|"image/bmp"|"image/tiff") || data.len()>12*1024*1024
            || base64::engine::general_purpose::STANDARD.decode(&data).map_or(true,|b|b.is_empty()) { return Err("无效图片或图片过大".into()); }
        Ok(json!({"type":"image","url":format!("data:{mime};base64,{data}")}))
    }).collect()
}

fn turn_input(text: &str, images: &[Value]) -> Result<Vec<Value>, String> {
    let mut input = vec![json!({"type":"text","text":text,"text_elements":[]})];
    input.extend(image_input(images)?);
    if serde_json::to_vec(&input).map_err(|_| "无法编码提问")?.len() > MAX_INPUT_BYTES {
        return Err("提问与图片总量过大，未发送".into());
    }
    Ok(input)
}

struct Handle { send: Sender<Control>, busy: Arc<Mutex<bool>>, cancel:Arc<AtomicBool>,recovery:Arc<AtomicBool> }
struct WarmupPermit;
impl Drop for WarmupPermit {
    fn drop(&mut self) {
        FIRST_REPLY_WARMUP_IN_USE.store(false, Ordering::Release);
    }
}

struct WarmedFirstReply {
    cwd: PathBuf,
    bridge_port: u16,
    account: super::chatgpt_models::AccountRevision,
    expires: Instant,
    result: Result<PathBuf, String>,
    _permit: WarmupPermit,
}

enum SubmitIntent {
    Reply,
    AfterCancel(String),
    ResumeQuota(String),
}

enum Control {
    WarmFirstReply { account: super::chatgpt_models::AccountRevision, permit: WarmupPermit },
    Submit {
        text: String,
        images: Vec<Value>,
        dispatch: Option<WorkflowDispatch>,
        delivery: String,
        intent: SubmitIntent,
        lifecycle_revision: u64,
        reply: Sender<Result<Value, String>>,
    },
    Stop(Sender<Result<Value,String>>),
    AutonomyStop{goal:String,generation:u64,turn:String,reply:Sender<Result<Value,String>>},
    Model((String,String,String),Sender<Result<Value,String>>),
    Decision{bubble:String,kind:String,action:String,answers:Option<Value>,reply:Sender<Result<Value,String>>},
    DecisionStatus{bubble:String,reply:Sender<Result<Value,String>>},
    Recover,
    Observe,
    #[cfg(debug_assertions)]
    Prepare(Sender<Result<Value,String>>),
    BindAutonomyThread { goal: String, generation: u64, account: String, user: Option<String>, reply: Sender<Result<Value,String>> },
    AutonomyProbe(Sender<Result<Value,String>>),
    ReadPermissions(Sender<Result<Value,String>>),
    ReadSkills{workspace:String,reply:Sender<Result<Value,String>>},
    Quiesce(Sender<Result<Value,String>>),
}
fn owners()->&'static Mutex<HashMap<String,Arc<Handle>>>{OWNERS.get_or_init(||Mutex::new(HashMap::new()))}
fn existing_owner(session:&str)->Result<Option<Arc<Handle>>,String>{
    Ok(owners().lock().map_err(|_|"原生所有者锁不可用")?.get(session).cloned())
}
fn owner(store:&Store,wait:&WaitState,session:&str)->Result<Arc<Handle>,String>{
    if !is_silent(store,session){return Err("这不是静默会话".into());}
    let mut all=owners().lock().map_err(|_|"静默会话锁不可用")?;
    if let Some(owner)=all.get(session){return Ok(owner.clone());}
    if !durable_owner_live(store,session)? { wait.drop_parked_waits(session); }
    let app=APP.get().ok_or("静默运行时尚未初始化")?.clone();
    let (send,recv)=mpsc::channel();let busy=Arc::new(Mutex::new(false));let cancel=Arc::new(AtomicBool::new(false));let recovery=Arc::new(AtomicBool::new(false));
    let handle=Arc::new(Handle{send,busy:busy.clone(),cancel:cancel.clone(),recovery:recovery.clone()});
    let id=session.to_owned();let waiter=wait.clone();let key=id.clone();
    std::thread::Builder::new().name(format!("chatgpt-native-{id}")).spawn(move ||{
        let mut actor=Actor::new(app,waiter,id,busy);actor.cancel=cancel;actor.recovery=recovery;actor.run(recv);
        owners().lock().unwrap().remove(&key);
    }).map_err(|e|e.to_string())?;
    all.insert(session.into(),handle.clone());Ok(handle)
}
fn call(owner:&Handle,make:impl FnOnce(Sender<Result<Value,String>>)->Control)->Result<Value,String>{
    let (tx,rx)=mpsc::channel();owner.send.send(make(tx)).map_err(|_|"静默会话已关闭")?;
    rx.recv_timeout(Duration::from_secs(90)).map_err(|_|UNCERTAIN.to_string())?
}

fn warmup_account_revision(_store: &Store) -> Option<super::chatgpt_models::AccountRevision> {
    #[cfg(debug_assertions)]
    if TEST_EXECUTABLE.get().is_some_and(|test| test.lock().is_ok_and(|path| path.is_some())) {
        return super::chatgpt_models::account_revision(_store.dir());
    }
    super::chatgpt_models::current_account_revision()
}

pub(crate) fn warm_first_reply(store: &Store, wait: &WaitState, session: &str) {
    if session_binding(store, session).is_some() { return; }
    let Some(account) = warmup_account_revision(store) else { return; };
    if FIRST_REPLY_WARMUP_IN_USE.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    let permit = WarmupPermit;
    if let Ok(handle) = owner(store, wait, session) {
        let _ = handle.send.send(Control::WarmFirstReply { account, permit });
    }
}
pub fn is_generating(session:&str)->bool{owners().lock().unwrap().get(session).is_some_and(|o|*o.busy.lock().unwrap())}
/// Batch stop must also see a write awaiting ACK, before WaitState marks it
/// replying. Only inspect active sessions and existing owners; never recover one.
pub fn stoppable_ids()->Vec<String>{
    let Some(app)=APP.get() else{return Vec::new();};
    let owned:HashMap<String,bool>=owners().lock().unwrap().iter().map(|(id,owner)|(id.clone(),*owner.busy.lock().unwrap())).collect();
    let store=app.state::<Store>();
    let mut ids=store.read(|d|d.sessions.sessions.iter().filter_map(|s|{
        let busy=owned.get(&s.id)?;
        let receipt=s.extra.get("chatgptNativeReceipt");
        if receipt.is_some_and(|r|r["localStopped"]==true){return None;}
        (*busy || receipt.is_some_and(|r|matches!(r["status"].as_str(),Some("sending"|"unknown")))).then(||s.id.clone())
    }).collect::<Vec<_>>());
    ids.retain(|id|is_silent(&store,id));ids.sort();ids
}
/// Compute outside any Store read closure: native owner discovery itself reads
/// Store. Public controls and the batch-stop handler share the same busy set.
pub(crate) fn public_stoppable_ids(store:&Store,wait:Option<&WaitState>)->Vec<String>{
    let mut ids=wait.map(WaitState::busy_session_ids).unwrap_or_default();ids.extend(stoppable_ids());
    let active=store.read(|d|d.sessions.sessions.iter().filter(|s|{
        !(s.extra.get("chatgptTransport")==Some(&json!("silent")) && s.extra.get("chatgptNativeReceipt").is_some_and(|r|r["localStopped"]==true))
    }).map(|s|s.id.clone()).collect::<std::collections::HashSet<_>>());
    ids.retain(|id|active.contains(id));ids.sort();ids.dedup();ids
}
/// Published file-change events captured from this exact native thread. These
/// records supplement SDK rollouts that omit nested tool activity.
pub(super) fn file_change_history(store:&Store,session:&str)->Vec<Value>{
    if !is_silent(store,session){return Vec::new();}
    store.read(|d|d.sessions.sessions.iter().find(|s|s.id==session).map(|s|{
        let thread=s.extra.get("chatgptThreadId").and_then(Value::as_str).unwrap_or("");
        s.extra.get("chatgptNativeFileChanges").and_then(Value::as_object).into_iter().flat_map(|items|items.values())
            .filter(|r|r["source"]=="sdk" && r["threadId"]==thread && file_change_key(r).is_some())
            .take(FILE_HISTORY_ITEMS).cloned().collect()
    }).unwrap_or_default())
}
fn schedule_recovery(handle:&Handle){
    if handle.recovery.compare_exchange(false,true,Ordering::AcqRel,Ordering::Acquire).is_ok() && handle.send.send(Control::Recover).is_err(){handle.recovery.store(false,Ordering::Release);}
}
pub(crate) fn observe_shared_session(store:&Store,wait:&WaitState,session:&str)->Result<(),String>{
    if !is_silent(store,session) || !store.read(|d|d.sessions.sessions.iter().find(|s|s.id==session)
        .is_some_and(|s|s.extra.get("chatgptNativeConnection").and_then(Value::as_str)==Some("sharedOwner"))){return Ok(());}
    let handle=owner(store,wait,session)?;
    if handle.recovery.compare_exchange(false,true,Ordering::AcqRel,Ordering::Acquire).is_ok()
        && handle.send.send(Control::Observe).is_err(){handle.recovery.store(false,Ordering::Release);}
    Ok(())
}
/// Status polling only reads the ledger or schedules history reconciliation.
/// It never needs the original input and never invokes turn/start or MCP resolve.
pub fn delivery_status(store:&Store,wait:&WaitState,session:&str,id:&str)->Option<Value>{
    let (entry,stopped)=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==session).map(|s|(
        s.extra.get("chatgptNativeDeliveries").and_then(|v|v.get(id)).cloned(),
        s.extra.get("chatgptNativeReceipt").is_some_and(|r|r["deliveryId"]==id && r["localStopped"]==true))))?;
    let entry=entry?;
    if entry["status"]=="accepted"{return Some(json!({"ok":true,"accepted":true,"requestId":id,"deliveryUnknown":false}));}
    if super::chatgpt_lifecycle::is_deleted(store,session) {
        return Some(json!({"ok":false,"requestId":id,"deliveryUnknown":true,"error":"原会话已删除，原投递结果待核对"}));
    }
    if stopped || entry["channel"]=="mcp"{return Some(json!({"ok":false,"requestId":id,"deliveryUnknown":true,"localStopped":stopped,"error":UNCERTAIN}));}
    match owner(store,wait,session){
        Ok(handle)=>{schedule_recovery(&handle);Some(json!({"ok":true,"pending":true,"requestId":id,"deliveryUnknown":true}))},
        Err(error)=>Some(json!({"ok":false,"requestId":id,"deliveryUnknown":true,"error":error})),
    }
}
pub fn submit(store:&Store,wait:&WaitState,session:&str,text:String,images:Vec<Value>)->Result<Value,String>{
    submit_with_delivery(store,wait,session,text,images,None)
}
pub fn submit_with_delivery(store:&Store,wait:&WaitState,session:&str,text:String,images:Vec<Value>,delivery:Option<&str>)->Result<Value,String>{
    submit_intent(store, wait, session, text, images, delivery, SubmitIntent::Reply)
}
pub(crate) fn submit_after_cancel(
    store: &Store, wait: &WaitState, session: &str, text: String, images: Vec<Value>,
    delivery: &str, after_user_message_id: &str,
) -> Result<Value, String> {
    submit_intent(store, wait, session, text, images, Some(delivery), SubmitIntent::AfterCancel(after_user_message_id.into()))
}
pub(super) fn submit_quota_resume(
    store: &Store, wait: &WaitState, session: &str, text: &str, delivery: &str, pause_id: &str,
) -> Result<Value, String> {
    submit_intent(store, wait, session, text.into(), Vec::new(), Some(delivery), SubmitIntent::ResumeQuota(pause_id.into()))
}
fn submit_intent(
    store: &Store, wait: &WaitState, session: &str, text: String, images: Vec<Value>,
    delivery: Option<&str>, intent: SubmitIntent,
) -> Result<Value, String> {
    crate::workflows::runtime::guard_send(session)?;
    image_input(&images)?;
    if delivery.is_some_and(|id|id.is_empty()||id.len()>256||id.chars().any(char::is_control)){return Err("无效的投递标识".into());}
    let dispatch=crate::workflows::runtime::outgoing_dispatch();
    let is_recovery_send = delivery.is_some_and(|id| id.starts_with("task-recovery-"));
    if matches!(intent, SubmitIntent::Reply) && !is_recovery_send {
        task_recovery::invalidate_timers(session);
        let _ = store.mutate_sessions(|d| {
            if let Some(row) = d.sessions.iter_mut().find(|s| s.id == session) {
                task_recovery::on_new_user_message(row);
            }
        });
    }
    let delivery=delivery.map(str::to_owned).or_else(||dispatch.as_ref().map(|stamp|format!("workflow:{}",stamp.id))).unwrap_or_else(||crate::store::gen_id(if crate::busy_auto::stamp_wanted(){"auto-native-"}else{"native-delivery-"}));
    let h=owner(store,wait,session)?;
    let lifecycle_revision = super::chatgpt_lifecycle::SendRevision::current()
        .unwrap_or_else(|| super::chatgpt_lifecycle::revision(store, session));
    call(&h, |reply| Control::Submit {
        text, images, dispatch, delivery, intent,
        lifecycle_revision, reply,
    })
}
pub fn stop(store:&Store,wait:&WaitState,session:&str)->Result<Value,String>{
    if !is_silent(store,session){return Err("这不是静默会话话".into());}
    let h=owner(store,wait,session)?;h.cancel.store(true,Ordering::Release);call(&h,Control::Stop)
}
pub fn stop_autonomy(store:&Store,wait:&WaitState,session:&str,goal:&str,generation:u64,turn:&str)->Result<Value,String>{
    let h=match existing_owner(session)?{Some(h)=>h,None=>owner(store,wait,session)?};
    call(&h,|reply|Control::AutonomyStop{goal:goal.into(),generation,turn:turn.into(),reply})
}
pub fn stop_if_owned(wait:&WaitState,session:&str)->Option<Result<Value,String>>{
    let app=APP.get()?;let store=app.state::<Store>();
    is_silent(&store,session).then(||stop(&store,wait,session))
}

/// Interrupt a turn owned by the desktop, including one parked in an MCP wait.
/// The adapter discovers the current turn from its owner, without a new SDK
/// writer, UI navigation, or permission/settings changes.
pub(super) fn stop_desktop_thread(thread:&str)->Result<Value,String>{
    if super::chatgpt_desktop::thread_uuid(thread).as_deref()!=Some(thread){return Err("ChatGPT 会话缺少确切的线程标识，未发送停止请求".into());}
    let mut command=Command::new(super::chatgpt_desktop::native_node_exe()?);
    command.arg("-e").arg(include_str!("shared_owner.cjs"));
    let mut rpc=Rpc::start(&mut command,Arc::new(AtomicBool::new(false)))?;
    rpc.write(&json!({"id":1,"method":"linger/stopThread","params":{"threadId":thread}}))?;
    let deadline=Instant::now()+RPC_TIMEOUT;
    loop{
        let remaining=deadline.saturating_duration_since(Instant::now());
        let value=rpc.frames.recv_timeout(remaining).map_err(|_|"ChatGPT 停止确认超时，尚未将会话标为已停止".to_string())??;
        if value["id"]!=1{continue;}
        if let Some(error) = value.get("error") {
            if error["data"]["stopEndpointUnavailable"] == true {
                drop(rpc);
                return super::chatgpt_desktop::stop_via_app_server(thread);
            }
            return Err(format!("ChatGPT 尚未确认停止：{}",error["message"].as_str().unwrap_or("后台连接失败")));
        }
        let result=&value["result"];
        if result["ok"]!=true || result["remoteConfirmed"]!=true{return Err("ChatGPT 尚未确认停止".into());}
        return Ok(result.clone());
    }
}


pub(crate) const DESKTOP_DISCONNECTED: &str = "请在 ChatGPT 桌面客户端打开原会话，连接后核对并继续";

pub fn inspect_session_permissions(store:&Store,session:&str,goal_owner:Option<GoalOwner<'_>>)->Result<Value,String>{
    if let Some(h)=existing_owner(session)?{
        match call(&h,Control::ReadPermissions){
            Err(error) if error=="原生连接尚不可检查"=>{},
            result=>return result,
        }
    }
    let row=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==session).cloned()).ok_or("会话不存在")?;
    let thread=row.extra.get("chatgptThreadId").and_then(Value::as_str).ok_or("已有会话尚无确切线程ID")?;
    let binding = row.extra.get(ACCOUNT_BINDING);
    let silent = is_silent(store, session);
    let desktop = if binding.is_none() {
        match inspect_desktop_thread(thread) {
            Ok(proof) => Some(proof),
            Err(_) if silent => None,
            Err(error) if error.starts_with(writer_handoff::ENDPOINT_MISSING) => {
                let cwd = row.workspace.as_deref().filter(|_| row.workspace_is_authoritative())
                    .ok_or("请先确认原桌面会话的项目目录")?;
                let command = desktop_owner_command(&native_node()?)
                    .map_err(|_| DESKTOP_DISCONNECTED)?;
                Some(inspect_owner(command, thread, json!({
                    "threadId":thread, "cwd":cwd, "readOnly":true,
                    "resumeOwner":goal_owner.and_then(|owner| owner.user_id.map(|user| json!({
                        "userDigest":format!("{:x}", Sha256::digest(user.as_bytes())),
                        "workspaceDigest":format!("{:x}", Sha256::digest(owner.account_id.as_bytes())),
                    }))),
                    "rolloutPath":row.extra.get("chatgptNativeRolloutPath"),
                }))?)
            }
            Err(error) => return Err(format!("原桌面会话权限核对失败：{error}")),
        }
    } else { None };
    if let Some(proof) = desktop {
        let settings=&proof["threadSettings"];
        return Ok(json!({"threadId":thread,"cwd":proof["cwd"],"active":proof["active"],"turnId":proof["turnId"],
            "modelOptions":{"model":settings["model"],"effort":settings["effort"],"serviceTier":settings["serviceTier"]},
            "permissions":{"activePermissionProfile":settings["activePermissionProfile"],
                "sandbox":settings["sandboxPolicy"],"approvalPolicy":settings["approvalPolicy"]}}));
    }
    if !silent{return Err("请使用原绑定账号的静默连接核对会话权限".into());}
    let mut rpc = readonly_session_rpc(row.workspace.as_deref(), binding.map(|b|(store,b)))?;
    let account=super::chatgpt_errors::read_account(||readonly_request(&mut rpc,"account/read",json!({"refreshToken":false})))?;
    if super::chatgpt_auth::local_auth(&account).is_none(){return Err("ChatGPT未登录，请在官方客户端登录".into());}
    let response=readonly_request(&mut rpc,"thread/resume",json!({"threadId":thread,"excludeTurns":true}))?;
    if response["thread"]["id"]!=thread {return Err("线程检查身份不符".into());}
    Ok(json!({"threadId":thread,"cwd":response.get("cwd").filter(|v|v.is_string()).unwrap_or(&response["thread"]["cwd"]),"active":response["thread"]["status"]["type"]=="active",
        "modelOptions":{"model":response["model"],"effort":response["reasoningEffort"],"serviceTier":response["serviceTier"]},"permissions":{"activePermissionProfile":response["activePermissionProfile"],"sandbox":response["sandbox"],"approvalPolicy":response["approvalPolicy"]}}))
}

fn readonly_session_rpc(workspace: Option<&str>, profile: Option<(&Store, &Value)>) -> Result<Rpc, String> {
    let mut command=Command::new(executable()?);
    command.args(["app-server","--listen","stdio://"]);
    if let Some(cwd) = workspace { command.current_dir(cwd); }
    for (key,_) in std::env::vars_os(){
        let upper=key.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("OPENAI_") || upper.starts_with("CHATGPT_") || (upper.starts_with("CODEX_")&&upper!="CODEX_HOME"){command.env_remove(key);}
    }
    if let Some((store, binding)) = profile {
        crate::client_accounts::configure_command(store, binding, &mut command)?;
    }
    let mut rpc=Rpc::start(&mut command,Arc::new(AtomicBool::new(false)))?;
    readonly_request(&mut rpc,"initialize",json!({"clientInfo":{"name":"linger_autonomy_inspect","version":"1"},"capabilities":{"experimentalApi":true}}))?;
    rpc.write(&json!({"method":"initialized"}))?;
    if let Some((_, binding)) = profile {
        let identity = crate::quota::read_chatgpt_identity_with(|method, params| readonly_request(&mut rpc, method, params))?;
        verify_bound_identity(binding, &identity)?;
    }
    Ok(rpc)
}

pub(super) fn restore_archived_thread(store: &Store, thread: &str, binding: Option<&Value>) -> Result<(), String> {
    let mut rpc = readonly_session_rpc(None, binding.map(|profile| (store, profile)))?;
    let response = readonly_request(&mut rpc, "thread/unarchive", json!({"threadId":thread}))?;
    if response["thread"]["id"] != thread {
        return Err("ChatGPT 未确认恢复的原会话".into());
    }
    Ok(())
}

pub(crate) fn verify_legacy_thread(workspace: &str, thread: &str, owner: GoalOwner<'_>) -> Result<(), String> {
    let mut rpc = readonly_session_rpc(Some(workspace), None)?;
    let proof = readonly_request(&mut rpc, "thread/read", json!({"threadId":thread,"includeTurns":false}))?;
    let identity = crate::quota::read_chatgpt_identity_with(|method, params| readonly_request(&mut rpc, method, params))?;
    if crate::session_autonomy_runtime::chatgpt_owner(&identity) != Some(owner)
        || proof["thread"]["id"] != thread
        || !proof["thread"]["cwd"].as_str().is_some_and(|path| crate::session_autonomy::same_project(path, workspace))
    {
        return Err("autonomy_goal_account_changed".into());
    }
    Ok(())
}
/// Inspect the already connected native host. No new thread, model round or
/// permission change is permitted for an instruction inventory refresh.
pub fn inspect_session_skills(store: &Store, session: &str, workspace: &str) -> Result<Value, String> {
    let row = store.read(|data| data.sessions.sessions.iter().find(|row| row.id == session).cloned())
        .ok_or("会话不存在")?;
    let path = row.workspace.as_deref().filter(|_| row.workspace_is_authoritative())
        .ok_or("项目绑定已变化，请刷新管理面板")?;
    if fs::canonicalize(path).ok().as_deref() != Some(Path::new(workspace)) {
        return Err("项目绑定已变化，请刷新管理面板".into());
    }
    let handle = existing_owner(session)?.ok_or("当前会话尚无可核对的原生连接")?;
    call(&handle, |reply| Control::ReadSkills { workspace: path.into(), reply })
}
fn readonly_request(rpc:&mut Rpc,method:&str,params:Value)->Result<Value,String>{
    rpc.sequence+=1;let id=rpc.sequence;
    rpc.write(&json!({"id":id,"method":method,"params":params}))?;
    let deadline=Instant::now()+RPC_TIMEOUT;
    loop {
        let remaining=deadline.checked_duration_since(Instant::now()).ok_or("只读原生检查超时")?;
        let frame=rpc.frames.recv_timeout(remaining).map_err(|_|"只读原生检查超时")??;
        if !frame["method"].is_null() && !frame["id"].is_null(){
            rpc.write(&json!({"id":frame["id"],"error":{"code":-32601,"message":"Read-only autonomy inspection"}}))?;
        } else if frame["id"].as_u64()==Some(id){return rpc_result(frame);}
    }
}

pub fn inspect_desktop_thread(thread:&str)->Result<Value,String>{
    if super::chatgpt_desktop::thread_uuid(thread).as_deref()!=Some(thread){return Err("会话缺少确切线程标识".into());}
    let mut command=Command::new(super::chatgpt_desktop::native_node_exe()?);
    command.arg("-e").arg(include_str!("shared_owner.cjs"));
    inspect_owner(command, thread, json!({"threadId":thread,"readOnly":true}))
}

fn desktop_owner_command(node: &Path) -> Result<Command, String> {
    let endpoint = super::chatgpt_desktop::app_server_page_endpoint()?;
    let mut command = Command::new(node);
    command.arg("-e").arg(include_str!("desktop_owner.cjs")).arg(endpoint)
        .arg(include_str!("../chatgpt_lifecycle_ui.js"));
    Ok(command)
}

fn inspect_owner(mut command: Command, thread: &str, params: Value) -> Result<Value, String> {
    let mut rpc=Rpc::start(&mut command,Arc::new(AtomicBool::new(false)))?;
    rpc.write(&json!({"id":1,"method":"linger/attach","params":params}))?;
    let deadline=Instant::now()+RPC_TIMEOUT;
    loop{
        let remaining=deadline.checked_duration_since(Instant::now()).ok_or("原线程检查超时")?;
        let frame=rpc.frames.recv_timeout(remaining).map_err(|_|"原线程检查超时")??;
        if frame["id"]!=1 {continue;}
        let result=rpc_result(frame)?;
        if result["threadId"]!=thread || !result["threadSettings"].is_object(){return Err("原线程身份或权限缺失".into());}
        return Ok(result);
    }
}
pub fn quiesce_autonomy(store:&Store,wait:&WaitState,session:&str)->Result<Value,String>{
    let h=match existing_owner(session)?{Some(h)=>h,None=>owner(store,wait,session)?};
    call(&h,Control::Quiesce)
}
#[cfg(debug_assertions)]
pub fn prepare_test_session(store:&Store,wait:&WaitState,session:&str)->Result<Value,String>{let h=owner(store,wait,session)?;call(&h,Control::Prepare)}
pub(crate) fn bind_autonomy_thread(store:&Store,wait:&WaitState,session:&str,goal:&str,generation:u64,identity:GoalOwner<'_>)->Result<Value,String>{
    let handle=owner(store,wait,session)?;
    call(&handle, |reply| Control::BindAutonomyThread {
        goal: goal.into(), generation, account: identity.account_id.into(), user: identity.user_id.map(str::to_owned), reply,
    })
}
pub fn probe_autonomy(store:&Store,wait:&WaitState,session:&str)->Result<Value,String>{
    if !owners().lock().map_err(|_|"原生所有者锁不可用")?.contains_key(session){
        let old=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==session).and_then(|s|s.extra.get("chatgptNativeOwnedJobName")).and_then(Value::as_str).map(str::to_owned));
        if let Some(job)=old{if !process::named_job_drained(&job)?{return Err("上次原生进程组尚未证明结束".into());}}
    }
    let h=owner(store,wait,session)?;
    call(&h,Control::AutonomyProbe)
}

pub fn model_snapshot(store:&Store,session:&str)->Result<Value,String>{
    let data=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==session).map(|s|s.extra.clone())).ok_or("会话不存在")?;
    let catalog = catalog_for_binding(store, data.get(ACCOUNT_BINDING))?;
    Ok(model_snapshot_from(catalog,&data))
}
// Managed deliveries use the model frozen during inspection. Leave unapplied
// picker preferences for the next user send, even after reconnecting.
fn pending_model_options(fields: &serde_json::Map<String, Value>, managed: bool) -> Option<(String, String, String)> {
    if managed || fields.get("chatgptPendingModelOptions") != Some(&Value::Bool(true)) {
        return None;
    }
    let read = |key: &str| fields.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    Some((read("preferredModel"), read("preferredEffort"), read("preferredServiceTier")))
}

fn resume_model_params(params: &mut Value, fields: &serde_json::Map<String, Value>, managed: bool) {
    let bound = fields.get("chatgptAutonomyModelOptions").filter(|v| managed && v.is_object());
    let option = |key: &str, preference: &str| {
        match bound {
            Some(options) => options.get(key),
            None if managed && fields.get("chatgptAutonomyPermissions").is_some_and(Value::is_object) => None,
            None => fields.get(preference),
        }.and_then(Value::as_str).filter(|v| !v.is_empty())
    };
    if let Some(model) = option("model", "preferredModel") { params["model"] = json!(model); }
    if let Some(effort) = option("effort", "preferredEffort") {
        params["config"]["model_reasoning_effort"] = json!(effort);
    }
    if let Some(tier) = option("serviceTier", "preferredServiceTier") {
        params["serviceTier"] = json!(if tier == "standard" { "default" } else { tier });
    }
}

fn confirmed_autonomy_model(fields: &serde_json::Map<String, Value>, mut actual: Value) -> Result<Value, String> {
    if actual["serviceTier"].is_null() || actual["serviceTier"] == "default" { actual["serviceTier"] = json!("standard"); }
    if let Some(expected) = fields.get("chatgptAutonomyModelOptions").filter(|v| *v != &actual) {
        let describe = |value: &Value| ["model", "effort", "serviceTier"].map(|k| value[k].as_str().unwrap_or("未返回")).join(" / ");
        return Err(format!("托管模型或付费选项已变化，未发送。原设置 {}，当前 {}", describe(expected), describe(&actual)));
    }
    Ok(actual)
}

fn model_snapshot_from(mut catalog:Value,data:&serde_json::Map<String,Value>)->Value{
    let effective=|pref:&str,applied:&str|data.get(pref).filter(|v|v.as_str().is_some_and(|s|!s.is_empty())).or_else(||data.get(applied)).cloned().unwrap_or(json!(""));
    catalog["model"]=effective("preferredModel","chatgptAppliedModel");
    catalog["effort"]=effective("preferredEffort","chatgptAppliedEffort");
    catalog["serviceTier"]=effective("preferredServiceTier","chatgptAppliedServiceTier");
    catalog["appliedModel"]=data.get("chatgptAppliedModel").cloned().unwrap_or(Value::Null);
    catalog["appliedEffort"]=data.get("chatgptAppliedEffort").cloned().unwrap_or(Value::Null);
    catalog["appliedServiceTier"]=data.get("chatgptAppliedServiceTier").cloned().unwrap_or(Value::Null);
    let draft=data.get("draft").and_then(Value::as_bool).unwrap_or(true);
    let pending=data.get("chatgptPendingModelOptions")==Some(&json!(true));
    let confirmed=!draft && !pending && ["model","effort","serviceTier"].iter().zip(["chatgptAppliedModel","chatgptAppliedEffort","chatgptAppliedServiceTier"])
        .all(|(key,applied)|catalog[*key].as_str().is_some_and(|v|!v.is_empty()) && data.get(applied)==Some(&catalog[*key]));
    let row=catalog["models"].as_array().and_then(|rows|rows.iter().find(|row|row["id"]==catalog["model"])).cloned().unwrap_or(Value::Null);
    catalog["modelLabel"]=row.get("label").cloned().unwrap_or_else(||catalog["model"].clone());
    catalog["effortLabel"]=row["efforts"].as_array().and_then(|rows|rows.iter().find(|row|row["id"]==catalog["effort"]))
        .and_then(|row|row.get("label")).cloned().unwrap_or_else(||catalog["effort"].clone());
    catalog["params"]=if catalog["serviceTier"].as_str().is_some_and(|v|!v.is_empty()){json!([{"id":"serviceTier","value":catalog["serviceTier"]}])}else{json!([])};
    catalog["transport"]=json!("silent");catalog["applied"]=json!(confirmed);catalog["pending"]=json!(pending);
    catalog["source"]=json!(if pending{"saved"}else{"native"});
    catalog["pendingReason"]=data.get("chatgptNativeModelOptionsError").cloned().unwrap_or(Value::Null);
    catalog["note"]=json!(if pending{"设置已保存，等待静默引擎确认；下次发送前会重新应用"}else if confirmed{"设置已由静默引擎确认"}else{"显示此会话设置，尚未确认静默引擎生效"});
    catalog
}
fn compose_catalog_scope(store: &Store, binding: Option<&Value>, quota: &Value) -> Option<String> {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    static HASHER: OnceLock<RandomState> = OnceLock::new();
    let (profile, revision, identity) = if let Some(binding) = binding {
        let home = crate::client_accounts::chatgpt_profile_directory(store, binding).ok()?;
        let revision = super::chatgpt_models::account_revision(&home)?;
        let profile = (binding["id"].as_str()?, binding["generation"].as_u64()?);
        (Some(profile), Some(revision), None)
    } else {
        let revision = super::chatgpt_models::current_account_revision();
        let identity = quota["userId"].as_str().zip(quota["accountId"].as_str());
        if revision.is_none() && identity.is_none() {
            return None;
        }
        (None, revision, identity)
    };
    // Opaque to the UI and valid only for this Linger process.
    let hash = HASHER.get_or_init(RandomState::new).hash_one((profile, revision, identity));
    Some(format!("{hash:016x}"))
}

pub(crate) fn compose_catalog_scopes(store: &Store, quota: &Value) -> Value {
    let desktop = compose_catalog_scope(store, None, quota);
    let silent = crate::client_accounts::binding_from_cached_quota(store, quota).ok()
        .and_then(|binding| match binding.as_ref() {
            Some(binding) => compose_catalog_scope(store, Some(binding), quota),
            None => desktop.clone(),
        });
    json!({"desktop":desktop,"silent":silent})
}

pub(crate) fn compose_models_for_transport(store: &Store, transport: &str) -> Result<Value, String> {
    let silent = transport == "silent";
    let binding = if silent { crate::client_accounts::binding(store)? } else { None };
    let scope = compose_catalog_scope(store, binding.as_ref(), &crate::quota::cached_json()["chatgpt"]);
    let mut catalog = if silent {
        catalog_for_binding(store, binding.as_ref())?
    } else {
        super::chatgpt_desktop::catalog_models()?
    };
    if let Some(scope) = scope.filter(|_| catalog["cached"] != true) {
        let quota = crate::quota::cached_json();
        let current = compose_catalog_scopes(store, &quota["chatgpt"]);
        if current[transport].as_str() == Some(scope.as_str()) {
            catalog["catalogScope"] = json!(scope);
        }
    }
    Ok(catalog)
}

fn bound_profile_model_error(error: String) -> String {
    match error.as_str() {
        super::chatgpt_auth::SIGNED_OUT | super::chatgpt_models::SIGNED_OUT =>
            "静默后台所选的 Codex 账号需要重新登录。请重新登录该账号，或在 Linger 的「客户端账号」中为新会话选择一个可用的账号。".into(),
        _ => error,
    }
}

fn read_profile_models(store: &Store, binding: &Value, need_default: bool) -> Result<(Value, Option<String>), String> {
    let mut rpc = readonly_session_rpc(None, Some((store, binding))).map_err(bound_profile_model_error)?;
    let catalog = super::chatgpt_models::read_with(|method, params| readonly_request(&mut rpc, method, params))
        .map_err(bound_profile_model_error)?;
    let default = if need_default {
        let config = readonly_request(&mut rpc, "config/read", json!({"includeLayers":false}))?;
        Some(config["config"]["model"].as_str().filter(|value| !value.is_empty())
            .ok_or("无法确定此账号的默认模型，请明确选择模型")?.to_owned())
    } else { None };
    Ok((catalog, default))
}

pub(crate) fn catalog_for_binding(store: &Store, profile: Option<&Value>) -> Result<Value, String> {
    if let Some(binding) = profile { return read_profile_models(store, binding, false).map(|(catalog, _)|catalog); }
    let catalog = super::chatgpt_models::read()?;
    Ok(match super::chatgpt_desktop::live_model_catalog() {
        Ok(client) => super::chatgpt_models::with_client_presentation(catalog, &client),
        Err(_) => catalog,
    })
}
pub fn set_model_options(store:&Store,session:&str,model:&str,effort:&str,params:Option<&Value>)->Result<Value,String>{
    set_model_options_deferred(store,session,model,effort,params,false)
}
pub fn set_model_options_deferred(store:&Store,session:&str,model:&str,effort:&str,params:Option<&Value>,defer_apply:bool)->Result<Value,String>{
    crate::workflows::runtime::guard_send(session)?;
    let saved=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==session).map(|s|s.extra.clone())).ok_or("会话不存在")?;
    let effective=|pref:&str,applied:&str|saved.get(pref).and_then(Value::as_str).filter(|s|!s.is_empty()).or_else(||saved.get(applied).and_then(Value::as_str)).unwrap_or("").to_owned();
    let requested_model=if model.is_empty(){effective("preferredModel","chatgptAppliedModel")}else{model.to_owned()};
    let tier=params.and_then(Value::as_array).and_then(|a|a.iter().find(|p|p["id"]=="serviceTier")).and_then(|p|p["value"].as_str()).map(str::to_owned)
        .unwrap_or_else(||effective("preferredServiceTier","chatgptAppliedServiceTier"));
    let merged=json!([{"id":"serviceTier","value":tier}]);
    let options=validate_options(store, saved.get(ACCOUNT_BINDING), &requested_model,effort,Some(&merged))?;
    let draft=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==session).is_some_and(|s|s.extra.get("draft")==Some(&json!(true))));
    save_model_options_using(store,session,&options,||if draft || defer_apply{Ok(json!({"ok":true}))}else{
        let app=APP.get().ok_or("静默运行时尚未初始化")?;let wait=app.state::<WaitState>();
        let h=owner(store,&wait,session)?;call(&h,|reply|Control::Model(options.clone(),reply))
    })?;
    model_snapshot(store,session)
}
fn save_model_options_using(store:&Store,session:&str,options:&(String,String,String),apply:impl FnOnce()->Result<Value,String>)->Result<(),String>{
    // A failed resume (for example another active writer) must not discard intent.
    save_options(store,session,options)?;
    if let Err(error)=apply(){
        store.mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==session){
            if preferred_options_match(s,options){s.extra.insert("chatgptNativeModelOptionsError".into(),json!(error));}
        })?;
        crate::bridge::request_state_push();
    }
    Ok(())
}
fn preferred_options_match(s:&crate::store::Session,options:&(String,String,String))->bool{
    [("preferredModel",&options.0),("preferredEffort",&options.1),("preferredServiceTier",&options.2)].iter()
        .all(|(key,value)|s.extra.get(*key).and_then(Value::as_str).unwrap_or("")==value.as_str())
}
fn save_options(store:&Store,session:&str,options:&(String,String,String))->Result<(),String>{
    store.mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==session){
        s.extra.insert("preferredModel".into(),json!(options.0));s.extra.insert("preferredEffort".into(),json!(options.1));s.extra.insert("preferredServiceTier".into(),json!(options.2));
        s.extra.insert("chatgptPendingModelOptions".into(),json!(true));s.extra.remove("chatgptNativeModelOptionsError");
    })?;crate::bridge::request_state_push();Ok(())
}
pub fn resolve_decision(_store:&Store,session:&str,bubble:&str,kind:&str,action:&str,answers:Option<&Value>)->Result<Value,String>{
    if !matches!(action,"accept"|"reject"){return Err("无效决策操作".into());}
    let h=existing_owner(session)?.ok_or("[decision_not_sent] 原生决策连接正在恢复，请稍后重新核对")?;
    call(&h,|reply|Control::Decision{bubble:bubble.into(),kind:kind.into(),action:action.into(),answers:answers.cloned(),reply})
}
pub fn decision_status(session:&str,bubble:&str)->Result<Value,String>{let h=existing_owner(session)?.ok_or("原生决策连接正在恢复")?;call(&h,|reply|Control::DecisionStatus{bubble:bubble.into(),reply})}

struct Rpc { process:process::OwnedProcess,input:Option<SyncSender<(Vec<u8>,Sender<Result<(),String>>)>>,frames:Receiver<Result<Value,String>>, sequence:u64,cancel:Arc<AtomicBool>, binding:Option<Value>,
    account: Option<writer_handoff::Account>,
    account_revision: Option<super::chatgpt_models::AccountRevision>,
}
impl Rpc {
    fn start(command:&mut Command,cancel:Arc<AtomicBool>)->Result<Self,String>{
        Self::from_process(process::OwnedProcess::spawn(command)?,cancel)
    }
    fn from_process(mut process:process::OwnedProcess,cancel:Arc<AtomicBool>)->Result<Self,String>{
        let (mut input,output)=process.streams()?;
        let (writer,writes)=mpsc::sync_channel::<(Vec<u8>,Sender<Result<(),String>>)>(1);
        std::thread::spawn(move||while let Ok((bytes,reply))=writes.recv(){
            let result=input.write_all(&bytes).and_then(|_|input.flush()).map_err(|_|"写入静默引擎失败".to_string());
            let failed=result.is_err();let _=reply.send(result);if failed{break;}
        });
        let (send,frames)=mpsc::sync_channel(4);
        std::thread::spawn(move||{
            let mut output=BufReader::new(output);
            loop{
                let mut line=Vec::new();
                match (&mut output).take(MAX_FRAME_BYTES as u64+1).read_until(b'\n',&mut line){
                    Ok(0)=>break,Ok(_) if line.len()<=MAX_FRAME_BYTES && line.last()==Some(&b'\n')=>{},_=>{let _=send.send(Err("静默引擎协议帧无效或过大".into()));return;}
                }
                let parsed=serde_json::from_slice(&line).map_err(|_|"静默引擎返回了无效JSON".to_string());
                if send.send(parsed).is_err(){return;}
            }
            let _=send.send(Err("静默引擎连接已关闭".into()));
        });
        Ok(Self{process,input:Some(writer),frames,sequence:0,cancel,binding:None,account:None,account_revision:None})
    }
    fn write(&mut self,value:&Value)->Result<(),String>{
        if self.cancel.load(Ordering::Acquire){self.input.take();self.process.stop();return Err("静默操作已由用户停止".into());}
        let input=self.input.as_ref().ok_or("静默引擎连接已关闭")?;
        let mut bytes=serde_json::to_vec(value).map_err(|_|"编码静默引擎请求失败")?;bytes.push(b'\n');
        if bytes.len()>MAX_FRAME_BYTES{return Err("静默引擎请求过大，未写入".into());}
        let (reply,written)=mpsc::channel();
        input.try_send((bytes,reply)).map_err(|_|"静默引擎写入队列不可用")?;
        let until=Instant::now()+if value["method"]=="turn/interrupt"{Duration::from_secs(3)}else{RPC_TIMEOUT};
        loop{match written.recv_timeout(Duration::from_millis(50)){
            Ok(result)=>return result,
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now()<until && !self.cancel.load(Ordering::Acquire)=>{},
            Err(_)=>{self.input.take();self.process.stop();return Err("静默引擎写入已取消或超时，已停止本地引擎".into());}
        }
        }
    }
}
impl Drop for Rpc {fn drop(&mut self){self.input.take();self.process.stop();}}

struct Pending { id:Value,method:String,params:Value,card:Value }

fn persist_pending_send(store: &Store, session_id: &str, delivery_id: &str, receipt: &Value) -> Result<(), String> {
    let mut previous = Vec::new();
    let saved = store.mutate_sessions(|data| -> Result<(), String> {
        let session = data.sessions.iter_mut().find(|row| row.id == session_id).ok_or("会话不存在")?;
        if let Some(pause) = receipt["resumePauseId"].as_str() {
            quota_resume::validate(session, pause)?;
        }
        let mut ledger = session.extra.get("chatgptNativeDeliveries").filter(|value| !value.is_null())
            .cloned().unwrap_or_else(|| json!({}));
        ledger.as_object_mut().ok_or("静默投递记录格式异常")?.insert(delivery_id.into(), json!({
            "status": "unknown",
            "channel": "sdk",
            "fingerprint": receipt["deliveryFingerprint"],
            "clientUserMessageId": receipt["clientUserMessageId"],
            "callerAcknowledged": false,
            "at": receipt["at"],
        }));
        for (key, value) in [
            ("chatgptNativeDeliveries", ledger),
            ("chatgptNativeReceipt", receipt.clone()),
            ("chatgptNativeState", json!("sending")),
        ] {
            previous.push((key, session.extra.insert(key.into(), value)));
        }
        Ok(())
    });
    if saved.is_err() && !previous.is_empty() {
        // The store retains failed edits in memory. No turn was submitted, so
        // restore the prior send metadata and allow a retry when storage recovers.
        let _ = store.mutate_sessions(|data| {
            let Some(session) = data.sessions.iter_mut().find(|row| row.id == session_id) else { return; };
            if session.extra.get("chatgptNativeReceipt") != Some(receipt) { return; }
            for (key, value) in previous {
                if let Some(value) = value { session.extra.insert(key.into(), value); }
                else { session.extra.remove(key); }
            }
        });
    }
    saved?
}

fn final_agent_message(item:&Value)->bool{
    item["type"]=="agentMessage" && matches!(item["phase"].as_str(),Some("final_answer"|"final"))
}

fn same_pending_receipt(current: &Value, snapshot: &Value) -> bool {
    current["localStopped"] != true && ["clientUserMessageId", "deliveryId", "turnId", "status"]
        .iter().all(|&field| current[field] == snapshot[field])
}

// Deltas carry no phase. Only a started final item can authorize streaming;
// completion can supply a final answer when its start was missed on reconnect.
#[derive(Default)]
struct FinalAnswerStream { item:Option<String>, text:String }
impl FinalAnswerStream {
    fn record(&mut self,method:&str,p:&Value)->Option<String>{
        match method{
            "item/started"=>{
                if p["item"]["type"]=="agentMessage"{
                    self.item=if final_agent_message(&p["item"]){p["item"]["id"].as_str().map(str::to_owned)}else{None};
                    self.text.clear();
                }
                None
            },
            "item/agentMessage/delta"=>{
                let id=p["itemId"].as_str()?;
                if self.item.as_deref()!=Some(id){return None;}
                self.text.push_str(p["delta"].as_str()?);
                Some(self.text.clone())
            },
            "item/completed"=>{
                let item=&p["item"];
                if item["type"]!="agentMessage"{return None;}
                if self.item.as_deref()==item["id"].as_str(){self.item=None;self.text.clear();}
                if final_agent_message(item){item["text"].as_str().map(str::to_owned)}else{None}
            },
            _=>None,
        }
    }
}

struct Actor {
    app:AppHandle,wait:WaitState,session:String,busy:Arc<Mutex<bool>>,rpc:Option<Rpc>,
    thread:String,turn:Option<String>,text:String,dispatch:Option<String>,pending:VecDeque<Pending>,cancel:Arc<AtomicBool>,recovery:Arc<AtomicBool>,
    cached:HashMap<u64,Value>,generation:String,last_used:Instant,stopping:bool,ready:bool,last_rpc_rejected:bool,
    pending_send:Option<(u64,Value)>,pre_ack:Vec<Value>,text_dirty:bool,last_flush:Instant,last_queue_wake:Instant,
    file_changes:HashMap<(String,String,String),Value>,
    last_agent_item:Option<String>,
    final_stream:FinalAnswerStream,shared_rpc:Option<Rpc>,rpc_is_reader:bool,shared_busy:bool,last_shared_poll:Instant,last_shared_recovery:Instant,shared_since:i64,shared_observed:bool,decision_generation:String,
    first_reply_warmup: Option<WarmedFirstReply>,
    workflow_review: bool,
    account_binding: Option<Value>,
    review_read_failures: review_evidence::ReadFailures,
}
impl Actor {
    fn new(app:AppHandle,wait:WaitState,session:String,busy:Arc<Mutex<bool>>)->Self{
        let workflow_review = is_workflow_review_session(&app.state::<Store>(), &session);
        let account_binding = session_binding(&app.state::<Store>(), &session);
        Self{account_binding,review_read_failures:Default::default(),workflow_review,app,wait,session,busy,rpc:None,thread:String::new(),turn:None,text:String::new(),dispatch:None,pending:VecDeque::new(),cancel:Arc::new(AtomicBool::new(false)),recovery:Arc::new(AtomicBool::new(false)),cached:HashMap::new(),generation:crate::store::gen_id("native-owner-"),last_used:Instant::now(),stopping:false,ready:false,last_rpc_rejected:false,pending_send:None,pre_ack:Vec::new(),text_dirty:false,last_flush:Instant::now(),last_queue_wake:Instant::now(),file_changes:HashMap::new(),last_agent_item:None,final_stream:FinalAnswerStream::default(),shared_rpc:None,rpc_is_reader:false,shared_busy:false,last_shared_poll:Instant::now(),last_shared_recovery:Instant::now(),shared_since:0,shared_observed:false,decision_generation:crate::store::gen_id("native-decision-"),first_reply_warmup:None}
    }
    fn run(mut self,controls:Receiver<Control>){
        let mut retry_recovery_at: Option<Instant> = None;
        loop{
            // Retry a busy guardian on this actor so Stop and other controls can
            // still run between attempts. It retains the original SDK and turn.
            let retry = retry_recovery_at.filter(|at| Instant::now() >= *at).map(|_| Control::Recover);
            for control in retry.into_iter().chain(controls.try_iter()){
                self.last_used=Instant::now();
                match control{
                    Control::WarmFirstReply { account, permit } => self.prepare_first_reply(account, permit),
                    Control::Submit{text,images,dispatch,delivery,intent,lifecycle_revision,reply}=>{
                        let _revision = super::chatgpt_lifecycle::SendRevision::enter(lifecycle_revision);
                        let r=self.send_delivery(text,images,dispatch,delivery.clone(),intent);
                        let accepted=r.as_ref().is_ok_and(|value|value==true);
                        if reply.send(r).is_ok() && accepted { let _=self.app.state::<Store>().mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==self.session){
                            if let Some(entry)=s.extra.get_mut("chatgptNativeDeliveries").and_then(|v|v.get_mut(&delivery)){entry["callerAcknowledged"]=json!(true);}
                            if let Some(receipt)=s.extra.get_mut("chatgptNativeReceipt"){if receipt["deliveryId"]==delivery{receipt["callerAcknowledged"]=json!(true);}}
                        }); }
                    },
                    Control::Stop(reply)=>{
                        let r=self.stop_turn();
                        if r.is_ok() && retry_recovery_at.take().is_some() { self.recovery.store(false,Ordering::Release); }
                        let _=reply.send(r);
                    },
                    Control::AutonomyStop{goal,generation,turn,reply}=>{
                        // Revalidate when the actor consumes the command, never set
                        // its cancellation flag from a stale controller timer.
                        let r=crate::session_autonomy_runtime::guard_native_stop(&self.session,&goal,generation,&turn,self.turn.as_deref()).and_then(|_|{
                            if self.shared_busy && self.turn.is_none() {return Err("autonomy_stop_turn_changed".into());}
                            self.stop_turn()
                        });
                        if r.is_ok() && retry_recovery_at.take().is_some() { self.recovery.store(false,Ordering::Release); }
                        let _=reply.send(r);
                    },
                    Control::Model(options,reply)=>{let r=self.apply_options(options);let _=reply.send(r);},
                    Control::Decision{bubble,kind,action,answers,reply}=>{let r=self.answer(&bubble,&kind,&action,answers.as_ref());let _=reply.send(r);},
                    Control::DecisionStatus{bubble,reply}=>{let r=self.inspect_decision(&bubble);let _=reply.send(r);},
                    #[cfg(debug_assertions)]
                    Control::Prepare(reply)=>{let r=self.ensure_ready(false).map(|_|json!({"threadId":self.thread}));let _=reply.send(r);},
                    Control::BindAutonomyThread{goal,generation,account,user,reply}=>{
                        let identity = GoalOwner { account_id: &account, user_id: user.as_deref() };
                        let result=self.ensure_ready_for_goal(false,Some((&goal,generation,identity)),None,false).map(|_|json!({"threadId":self.thread}));
                        let _=reply.send(result);
                    },
                    Control::Quiesce(reply)=>{
                        let _=reply.send(self.quiesce());
                    },
                    Control::ReadPermissions(reply)=>{
                        let r=if self.shared_rpc.is_some(){self.request("linger/probe",json!({"threadId":self.thread}))}else if !self.ready || self.rpc.is_none(){Err("原生连接尚不可检查".into())}else{
                            self.check_bound_account().and_then(|_|self.request("thread/resume",json!({"threadId":self.thread,"excludeTurns":true}))).map(|response|
                                json!({"threadId":response["thread"]["id"],"cwd":response.get("cwd").filter(|v|v.is_string()).unwrap_or(&response["thread"]["cwd"]),"active":self.turn.is_some(),"turnId":self.turn,
                                    "modelOptions":{"model":response["model"],"effort":response["reasoningEffort"],"serviceTier":response["serviceTier"]},"permissions":{"activePermissionProfile":response["activePermissionProfile"],"sandbox":response["sandbox"],"approvalPolicy":response["approvalPolicy"]}}))
                        };let _=reply.send(r);
                    },
                    Control::ReadSkills{workspace,reply}=>{
                        let result=if !self.ready||self.rpc.is_none()||self.shared_rpc.is_some(){Err("此连接尚未提供原生技能目录证据".into())}else{self.check_bound_account().and_then(|_|self.request("skills/list",json!({"cwds":[workspace],"forceReload":true})))};
                        let _=reply.send(result);
                    },
                    Control::AutonomyProbe(reply)=>{
                        let r=self.ensure_ready(true).and_then(|_|self.autonomy_probe());let _=reply.send(r);
                    },
                    Control::Recover=>{
                        let was_ready=self.ready;
                        let managed=self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session)
                            .is_some_and(|s|s.extra.get("sessionAutonomyMode").and_then(Value::as_str)==Some("unattended")));
                        let result=self.ensure_ready(managed).and_then(|_|{
                            let unresolved=self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeReceipt")).is_some_and(|r|matches!(r["status"].as_str(),Some("sending"|"unknown"))));
                            if was_ready && unresolved{self.reconcile_receipt()}else{Ok(())}
                        });
                        retry_recovery_at = None;
                        if let Err(error) = result {
                            #[cfg(any(windows, target_os = "macos"))]
                            if error == durable::BUSY {
                                retry_recovery_at = Some(Instant::now() + Duration::from_secs(2));
                                continue;
                            }
                            self.failure(&error, self.unresolved_receipt());
                        }
                        self.recovery.store(false,Ordering::Release);
                    },
                    Control::Observe=>{
                        if self.shared_rpc.is_none(){self.shared_observed=true;self.last_shared_recovery=Instant::now()-Duration::from_secs(3);}
                        self.poll_shared_owner();self.recovery.store(false,Ordering::Release);
                    },
                }
            }
            let exists=self.app.state::<Store>().read(|d|d.sessions.sessions.iter().any(|s|s.id==self.session));
            if !exists { let _=self.stop_turn();break; }
            if let Some(warmup) = self.first_reply_warmup.as_ref() {
                if Instant::now() < warmup.expires {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                self.drop_first_reply_warmup();
            }
            let frame=self.rpc.as_ref().map(|r|r.frames.recv_timeout(Duration::from_millis(25)));
            match frame {
                Some(Ok(Ok(value)))=>self.reader_frame(value),
                Some(Ok(Err(error)))=>{if self.shared_rpc.is_none(){self.failure(&error,self.turn.is_some());self.pending.clear();}self.rpc=None;self.ready=false;},
                Some(Err(mpsc::RecvTimeoutError::Disconnected))=>{if self.shared_rpc.is_none(){self.failure("静默引擎连接已断开",self.turn.is_some());}self.rpc=None;self.ready=false;},
                _=>std::thread::sleep(Duration::from_millis(10)),
            }
            if self.turn.is_some() && self.review_read_failures.begin_interrupt() {
                self.interrupt_invalid_review();
            }
            self.poll_shared_owner();
            self.save_text(false);
            if self.last_queue_wake.elapsed()>=Duration::from_millis(500) && (!self.wait.pending_request_ids(&self.session).is_empty() || (self.ready&&self.turn.is_none())){
                self.last_queue_wake=Instant::now();super::chatgpt_desktop::dispatch_queued_phone_replies();
            }
            if retry_recovery_at.is_none() && self.turn.is_none() && !self.shared_busy && self.pending.is_empty() && self.last_used.elapsed()>Duration::from_secs(120){break;}
        }
        LIVE.get_or_init(||Mutex::new(json!({}))).lock().unwrap().as_object_mut().map(|v|v.remove(&self.session));
    }
    fn request(&mut self,method:&str,params:Value)->Result<Value,String>{
        self.last_rpc_rejected=false;
        let shared=self.shared_rpc.is_some() && matches!(method,"linger/answerDecision"|"linger/decisionStatus"|"linger/attach"|"linger/probe"|"linger/readTurn"|"turn/start"|"turn/interrupt"|"thread/settings/update");
        let rpc=if shared{self.shared_rpc.as_mut()}else{self.rpc.as_mut()}.ok_or("静默引擎未连接")?;rpc.sequence+=1;let id=rpc.sequence;
        if method=="turn/start"{
            let receipt=self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeReceipt")).cloned()).ok_or("发送回执未持久化")?;
            self.pending_send=Some((id,receipt));self.pre_ack.clear();
        }
        {
            let _boundary=if method=="turn/start"{Some(crate::session_autonomy_runtime::dispatch_boundary()?)}else{None};
            if method=="turn/start"{
                if let Err(error) = self.app.state::<Store>().guard_recycling(&self.session) {
                    self.last_rpc_rejected = true;
                    return Err(error);
                }
                if let Err(error) = super::chatgpt_lifecycle::guard_send(&self.app.state::<Store>(), &self.wait, &self.session) {
                    self.last_rpc_rejected = true;
                    return Err(error);
                }
                if let Some((_,receipt))=&self.pending_send{
                    let delivery=receipt["deliveryId"].as_str().ok_or("发送回执缺少delivery ID")?;
                    if let Err(error)=crate::session_autonomy_runtime::guard_delivery(&self.session,delivery,receipt["text"].as_str().unwrap_or("")){self.last_rpc_rejected=true;return Err(error);}
                }
            }
            rpc.write(&json!({"id":id,"method":method,"params":params}))?;
        }
        let deadline=Instant::now()+if method=="turn/interrupt"{Duration::from_secs(if shared{5}else{3})}else{RPC_TIMEOUT};
        loop{
            if self.cancel.load(Ordering::Acquire){
                self.rpc=None;
                // Cancelling a read-only history RPC must leave the independent
                // owner-control channel available for Control::Stop. An
                // in-flight start remains unknown and uses the local-stop path.
                if shared && method=="turn/start"{self.shared_rpc=None;}
                self.ready=false;return Err("静默操作已由用户停止".into());
            }
            if let Some(value)=self.cached.remove(&id){self.last_rpc_rejected=!value["error"].is_null() && value["error"]["data"]["deliveryUnknown"]!=true;return rpc_result(value);}
            let timeout=deadline.checked_duration_since(Instant::now()).ok_or("静默引擎响应超时")?;
            let value=match (if shared{self.shared_rpc.as_ref()}else{self.rpc.as_ref()}).ok_or("静默引擎未连接")?.frames.recv_timeout(timeout.min(Duration::from_millis(100))){
                Ok(result)=>result?,Err(mpsc::RecvTimeoutError::Timeout)=>continue,Err(_)=>return Err("静默引擎连接已关闭".into()),
            };
            if value["method"].is_null() && value["id"].as_u64()==Some(id){self.last_rpc_rejected=!value["error"].is_null() && value["error"]["data"]["deliveryUnknown"]!=true;return rpc_result(value);}
            if shared{self.frame(value);}else{self.reader_frame(value);}
        }
    }
    fn autonomy_identity(&mut self) -> Result<Value, String> {
        crate::quota::read_chatgpt_identity_with(|method, params| self.request(method, params))
    }
    fn check_bound_account(&mut self) -> Result<(), String> {
        let Some(binding) = self.account_binding.clone() else { return Ok(()); };
        if self.shared_rpc.is_some() { return Err("绑定账号的会话需要独立的静默引擎".into()); }
        verify_bound_identity(&binding, &self.autonomy_identity()?)
    }
    fn autonomy_probe(&mut self)->Result<Value,String>{
        #[cfg(target_os="macos")]
        if self.shared_rpc.is_none() && !self.rpc.as_ref().is_some_and(|rpc|rpc.process.has_scope()){
            return Err("macOS 原生执行器缺少可验证的后台写入收束能力".into());
        }
        let app=self.app.clone();let store=app.state::<Store>();
        let row=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).cloned()).ok_or("会话不存在")?;
        let expected = GoalOwner {
            account_id: row.extra.get("chatgptAutonomyAccountId").and_then(Value::as_str).ok_or("托管账户未绑定")?,
            user_id: row.extra.get("chatgptAutonomyUserId").and_then(Value::as_str),
        };
        let identity = self.autonomy_identity()?;
        if crate::session_autonomy_runtime::chatgpt_owner(&identity) != Some(expected) {return Err("托管账户已变化，未发送".into());}
        let saved=row.extra.get("chatgptAutonomyPermissions").ok_or("托管权限未绑定")?;
        let (active,turn,permissions,backgrounds,current_model)=if self.shared_rpc.is_some() {
            let proof=self.request("linger/probe",json!({"threadId":self.thread}))?;
            (proof["active"]==true,proof["turnId"].clone(),proof["permissions"].clone(),proof["backgroundTerminals"].clone(),proof["modelOptions"].clone())
        } else {
            let current=self.request("thread/resume",json!({"threadId":self.thread,"excludeTurns":true}))?;
            let permissions=confirmed_preserved_permissions(&current,saved)?;
            let terminals=self.request("thread/backgroundTerminals/list",json!({"threadId":self.thread,"limit":100})).ok();
            (self.turn.is_some(),json!(self.turn),permissions,terminals.map(|v|if v["nextCursor"].is_null(){v["data"].clone()}else{Value::Null}).unwrap_or(Value::Null),json!({"model":current["model"],"effort":current["reasoningEffort"],"serviceTier":current["serviceTier"]}))
        };
        if permissions!=*saved {return Err("托管权限已变化，未发送".into());}
        let model=confirmed_autonomy_model(&row.extra,current_model)?;
        let decision=self.pending.front().map(|p|p.card.clone()).unwrap_or(Value::Null);
        Ok(json!({"threadId":self.thread,"turnId":turn,"shared":self.shared_rpc.is_some(),
            "active":active,"decision":decision,"accountId":identity["accountId"],"userId":identity["userId"],"permissions":permissions,
            "ownerGeneration":self.generation,"backgroundTerminals":backgrounds,"history":self.request("thread/read",json!({"threadId":self.thread,"includeTurns":true}))?.get("thread").cloned().unwrap_or(Value::Null),
            "modelOptions":model}))
    }
    fn metadata(&self,key:&str,value:Value)->Result<(),String>{
        self.app.state::<Store>().mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==self.session){s.extra.insert(key.into(),value);})
    }
    fn record_shared_writer_boundary(&self, delivery: &str)->Result<(),String>{
        #[cfg(target_os="macos")]
        if self.shared_rpc.is_some() && delivery.starts_with("autonomy:"){
            // An attachment or a historical receipt cannot establish that
            // any writes happened on the current boot.
            self.metadata("chatgptNativeSharedWriterBoot",json!(crate::session_autonomy::macos_writer::boot_id()?))?;
        }
        let _=delivery;
        Ok(())
    }
    fn quiesce(&mut self)->Result<Value,String>{
        if self.turn.is_some() || self.shared_busy || !self.pending.is_empty(){
            return Err("原回合或交互仍未结束".into());
        }
        let row=self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).map(|s|s.extra.clone())).ok_or("会话不存在")?;
        let shared=self.shared_rpc.is_some() || row.get("chatgptNativeConnection").is_some_and(|v|v=="sharedOwner");
        #[cfg(target_os="macos")]
        {
            use crate::session_autonomy::macos_writer;
            let prior=row.get("chatgptNativeSharedWriterBoot").and_then(Value::as_str);
            if shared || prior.is_some(){
                if prior.is_none(){
                    self.metadata("chatgptNativeSharedWriterBoot",json!(macos_writer::boot_id()?))?;
                }
                if !prior.is_some_and(macos_writer::rebooted_since){
                    return Ok(json!({"writersSettled":false,"reason":"shared_owner_writers_unproven_macos"}));
                }
                if shared{
                    // The recorded OS instance has no surviving processes.
                    // The current connection has not written since boot.
                    self.shared_rpc=None;
                    self.ready=false;
                }
            }
        }
        #[cfg(not(target_os="macos"))]
        if shared{return Ok(json!({"writersSettled":false,"reason":"shared_owner_writers_unproven"}));}
        let settled=if let Some(mut rpc)=self.rpc.take(){rpc.process.stop_and_confirm()}else{
            row.get("chatgptNativeOwnedJobName").and_then(Value::as_str)
                .map_or(Ok(shared),process::named_job_drained)?
        };
        self.ready=false;
        Ok(json!({"writersSettled":settled,"connection":if shared{"sharedOwner"}else{"owned"}}))
    }
    fn connect_shared_owner(&mut self,store:&Store,node:&Path,runtime_dir:&Path,read_only:bool)->Result<Value,String>{
        if self.account_binding.is_some() { return Err("绑定账号的会话需要独立的静默引擎".into()); }
        if self.workflow_review {
            return Err("只读评审线程需要独立连接，请为此步骤新建专用会话".into());
        }
        self.rpc_is_reader=true;
        // RPC IDs and decision IDs belong to this adapter/owner connection.
        // A replacement owner may reuse them for different requests.
        self.cached.clear();self.pending.clear();self.pre_ack.clear();
        self.decision_generation=crate::store::gen_id("native-decision-");
        let source=include_str!("shared_owner.cjs");
        let script=runtime_dir.join(format!("shared-owner-{:x}.cjs",Sha256::digest(source.as_bytes())));
        immutable_script(&script,source.as_bytes())?;
        let mut command=Command::new(node);command.arg(script);
        for (key,_) in std::env::vars_os(){let upper=key.to_string_lossy().to_ascii_uppercase();if upper.starts_with("CODEX_")&&upper!="CODEX_HOME" || upper.starts_with("OPENAI_")||upper.starts_with("CHATGPT_"){command.env_remove(key);}}
        #[cfg(debug_assertions)]
        if let Some(pipe)=TEST_SHARED_PIPE.get_or_init(||Mutex::new(None)).lock().map_err(|_|"测试管道锁不可用")?.clone(){command.arg(pipe);}
        let mut rpc=Rpc::start(&mut command,self.cancel.clone())?;rpc.sequence=1_000_000_000;
        self.shared_rpc=Some(rpc);
        let expected=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptAutonomyPermissions")).cloned());
        let attached = match self.request("linger/attach",json!({"threadId":self.thread,"expectedPermissions":expected,"readOnly":read_only})) {
            Err(error) if error.starts_with(writer_handoff::ENDPOINT_MISSING) => {
                self.shared_rpc = None;
                let (row, cwd) = self.session_workspace(store)?;
                // Preserve the separate account-switch continuation when a settled quota
                // receipt exists. The desktop can still be signed in to the old account.
                if writer_handoff::quota_receipt(&row.extra).is_some()
                    || expected.as_ref() != row.extra.get("chatgptAutonomyPermissions")
                    || (expected.is_none() && row.extra.get("sessionAutonomyMode").and_then(Value::as_str) == Some("unattended")) {
                    return Err(error);
                }
                self.connect_desktop_owner(node, &cwd, &row, read_only)?
            }
            result => result?,
        };
        if attached["threadId"]!=self.thread{return Err("共享后台返回了其他线程".into());}
        self.shared_busy=attached["active"]==true;
        Ok(attached)
    }

    fn connect_desktop_owner(&mut self, node: &Path, cwd: &Path, row: &Session, read_only: bool) -> Result<Value, String> {
        let expected = row.extra.get("chatgptAutonomyPermissions");
        let account = self.rpc.as_ref().and_then(|rpc| rpc.account.clone());
        if let Some(permissions) = expected {
            if account.is_none() || !permissions["sandbox"].is_object() || permissions["approvalPolicy"].is_null()
                || !row.extra.get("chatgptAutonomyModelOptions").is_some_and(|v| v["model"].is_string())
            {
                return Err("无法确认托管账号、权限或模型，未连接桌面线程".into());
            }
        }
        let mut command = desktop_owner_command(node)?;
        let mut rpc = Rpc::start(&mut command, self.cancel.clone())?;
        rpc.sequence = 1_000_000_000;
        self.shared_rpc = Some(rpc);

        self.request("linger/attach", json!({
            "threadId": self.thread, "cwd": cwd, "account": account, "readOnly": read_only,
            "expectedPermissions": expected, "expectedModel": row.extra.get("chatgptAutonomyModelOptions"),
            "rolloutPath": row.extra.get("chatgptNativeRolloutPath"),
        }))
    }
    fn attach_shared_owner(&mut self,store:&Store,node:&Path,runtime_dir:&Path)->Result<Value,String>{
        let attached=self.connect_shared_owner(store,node,runtime_dir,false)?;
        // The independent SDK remains a reader. It never resumes or starts this
        // externally owned thread after the coordination link is established.
        let observed=self.request("thread/read",json!({"threadId":self.thread,"includeTurns":false}))?;
        if observed["thread"]["id"]!=self.thread{return Err("共享后台历史身份不匹配".into());}
        let settings=&attached["threadSettings"];
        self.shared_busy=attached["active"]==true;
        Ok(json!({"thread":observed["thread"],"modelProvider":"openai","model":settings["model"],
            "reasoningEffort":settings["effort"],"serviceTier":settings["serviceTier"],
            "sandbox":settings["sandboxPolicy"],"approvalPolicy":settings["approvalPolicy"],
            "activePermissionProfile":settings["activePermissionProfile"]}))
    }
    fn poll_shared_owner(&mut self){
        if self.account_binding.is_some() { return; }
        if self.shared_rpc.is_none(){
            if self.cancel.load(Ordering::Acquire) || self.last_shared_recovery.elapsed()<Duration::from_secs(3){return;}
            self.last_shared_recovery=Instant::now();
            let app=self.app.clone();let store=app.state::<Store>();
            let binding=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session)
                .filter(|s|s.extra.get("chatgptTransport").and_then(Value::as_str)==Some("silent"))
                .filter(|s|self.shared_observed || s.extra.get("chatgptNativeReceipt").is_some_and(|r|r["ownerKind"]=="shared" && r["localStopped"]!=true
                    && matches!(r["status"].as_str(),Some("sending"|"unknown"|"accepted"))))
                .and_then(|s|s.extra.get("chatgptThreadId")).and_then(Value::as_str).map(str::to_owned));
            let Some(binding)=binding else{return;};
            if self.thread.is_empty(){self.thread=binding;}else if self.thread!=binding{return;}
            // Recover observation only. No SDK writer, model turn, permission
            // update or user-message replay is needed after a transient outage.
            let result=(||{
                let dir=store.dir().join("chatgpt-native");fs::create_dir_all(&dir).map_err(|e|e.to_string())?;
                self.connect_shared_owner(&store,&native_node()?,&dir,true).map(|_|())
            })();
            if let Err(error)=result{
                let visible=self.shared_busy || *self.busy.lock().unwrap() || !self.pending.is_empty();
                self.shared_rpc=None;self.ready=false;self.shared_busy=false;self.shared_since=0;
                self.pending.clear();self.pre_ack.clear();
                if visible{self.failure(&error,self.turn.is_some());}
            }else{
                // An unknown local receipt does not invalidate fresh external
                // activity from this exact owner. Keep observing without replay.
                let _=self.reconcile_receipt();
            }
            return;
        }
        for _ in 0..64{
            let next=self.shared_rpc.as_ref().map(|r|r.frames.try_recv());
            match next{
                Some(Ok(Ok(value)))=>self.frame(value),
                Some(Ok(Err(error)))=>{self.shared_rpc=None;self.shared_busy=false;self.shared_since=0;self.ready=false;self.pending.clear();self.pre_ack.clear();self.failure(&error,self.turn.is_some());return;},
                Some(Err(mpsc::TryRecvError::Disconnected))=>{self.shared_rpc=None;self.shared_busy=false;self.shared_since=0;self.ready=false;self.pending.clear();self.pre_ack.clear();self.failure("原线程后台连接已关闭",self.turn.is_some());return;},
                _=>break,
            }
        }
        if self.last_shared_poll.elapsed()<Duration::from_millis(750){return;}
        self.last_shared_poll=Instant::now();
        let receipt=self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session)
            .and_then(|s|s.extra.get("chatgptNativeReceipt")).cloned());
        // Observing an external turn is only busy-state evidence. Only an
        // accepted/pending local receipt authorizes reading an answer into this
        // session; reconciliation also checks the exact local user boundary.
        if receipt.as_ref().is_some_and(|r|matches!(r["status"].as_str(),Some("sending"|"unknown"|"accepted"))){
            let _=self.reconcile_receipt();
        }
    }
    fn state(&self,state:&str){let _=self.metadata("chatgptNativeState",json!(state));self.publish_pending();}
    fn publish_pending(&self){
        publish_observed(&self.session,self.pending.front().map(|p|p.card.clone()).unwrap_or(Value::Null),self.turn.is_some(),self.shared_busy,self.shared_since,None);
        if let Some(row)=LIVE.get_or_init(||Mutex::new(json!({}))).lock().unwrap().get_mut(&self.session){row["decisions"]=json!(self.pending.iter().map(|p|p.card.clone()).collect::<Vec<_>>());row["decisionCount"]=json!(self.pending.len());}
    }
    fn reset_connection(&mut self, preserve_waits: bool) {
        self.rpc=None;self.shared_rpc=None;self.rpc_is_reader=false;self.shared_busy=false;self.ready=false;self.turn=None;*self.busy.lock().unwrap()=false;
        if !preserve_waits { self.wait.drop_parked_waits(&self.session); }
        self.pending.clear();self.pending_send=None;self.pre_ack.clear();self.cached.clear();self.file_changes.clear();self.last_agent_item=None;self.final_stream=FinalAnswerStream::default();
        self.generation=crate::store::gen_id("native-owner-");
        self.decision_generation=crate::store::gen_id("native-decision-");
    }

    fn session_workspace(&self, store: &Store) -> Result<(crate::store::Session, PathBuf), String> {
        let row=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).cloned()).ok_or("会话不存在")?;
        if row.extra.get("chatgptTransport").and_then(Value::as_str)!=Some("silent"){return Err("会话通道已变化，未发送".into());}
        let cwd=row.workspace.as_ref().filter(|_|row.workspace_is_authoritative()).ok_or("静默会话缺少明确的工作目录")?;
        let cwd=Path::new(&cwd).canonicalize().map_err(|_|"静默会话工作目录不存在")?;
        Ok((row, cwd))
    }

    fn is_unbound_draft(row: &crate::store::Session) -> bool {
        row.extra.get("draft").and_then(Value::as_bool) == Some(true)
            && row.extra.get("chatgptThreadId").and_then(Value::as_str).unwrap_or("").is_empty()
            && row.messages.is_empty()
    }

    fn prepare_first_reply(&mut self, account: super::chatgpt_models::AccountRevision, permit: WarmupPermit) {
        if self.rpc.is_some() || self.first_reply_warmup.is_some() || self.cancel.load(Ordering::Acquire) { return; }
        let app = self.app.clone();
        let store = app.state::<Store>();
        let Ok((row, cwd)) = self.session_workspace(&store) else { return; };
        let Some(bridge_port) = self.wait.bridge_port() else { return; };
        if !Self::is_unbound_draft(&row) || warmup_account_revision(&store).as_ref() != Some(&account) { return; }
        let runtime_dir = store.dir().join("chatgpt-native");
        let result = native_connection_paths().and_then(|(exe, node)| {
            self.connect_native(&row, &cwd, &runtime_dir, &exe, &node, bridge_port)?;
            Ok(node)
        });
        if result.is_err() { self.rpc = None; }
        self.first_reply_warmup = Some(WarmedFirstReply {
            cwd, bridge_port, account, expires: Instant::now() + FIRST_REPLY_WARMUP_WINDOW, result, _permit: permit,
        });
    }

    fn drop_first_reply_warmup(&mut self) {
        if let Some(_warmup) = self.first_reply_warmup.take() {
            self.rpc = None;
        }
    }

    fn connect_native(&mut self, _row: &crate::store::Session, cwd: &Path, runtime_dir: &Path, exe: &Path, node: &Path, port: u16) -> Result<(), String> {
        #[cfg(target_os="macos")]
        let durable = crate::session_autonomy::macos_writer::available() || _row.extra.contains_key("chatgptAutonomyPermissions");
        #[cfg(windows)]
        let durable = true;
        #[cfg(not(any(windows, target_os = "macos")))]
        let durable = false;
        #[cfg(target_os="macos")]
        if let Some(scope)=_row.extra.get("chatgptNativeOwnedJobName").and_then(Value::as_str){
            // Legacy owners have no reconnectable descriptor. Do not start a
            // writer while that older process tree still exists.
            if !durable::live(runtime_dir, &self.session)? && !process::named_job_drained(scope)? {
                return Err("上次原生进程组尚未证明结束".into());
            }
        }
        fs::create_dir_all(runtime_dir).map_err(|e|e.to_string())?;
        let mut command=Command::new(exe);command.args(["app-server","--listen","stdio://"]).current_dir(cwd);
        for (key,_) in std::env::vars_os(){let upper=key.to_string_lossy().to_ascii_uppercase();if (upper.starts_with("CODEX_") && upper!="CODEX_HOME") || upper.starts_with("OPENAI_") || upper.starts_with("CHATGPT_"){command.env_remove(key);}}
        command.env_remove("CODEX_API_KEY").env_remove("INTERNAL_ORIGINATOR_OVERRIDE").env("LINGER_BIND_ID",&self.session).env("LINGER_CLIENT_ENGINE","chatgpt");
        if let Some(binding) = self.account_binding.as_ref() {
            crate::client_accounts::configure_command(&self.app.state::<Store>(), binding, &mut command)?;
        }
        let bundled = include_str!("../../../resources/mcp/linger_mcp_bridge.js");
        let script = runtime_dir.join(format!("linger-{:x}.js", Sha256::digest(bundled.as_bytes())));
        let portfile = crate::bridge::private_port_file(self.app.state::<Store>().dir());
        if !self.workflow_review {
            immutable_script(&script, bundled.as_bytes())?;
            if crate::bridge::read_port_file(&portfile) != Some(port) {
                return Err("当前 Linger 实例的 MCP 端口文件不可用".into());
            }
        }
        for option in native_mcp_overrides(self.workflow_review, durable, node, &script, &self.session, &portfile, cwd) {
            command.args(["-c", &option]);
        }
        #[cfg(any(windows, target_os = "macos"))]
        let initialized = if durable {
            let owner = durable::connect(runtime_dir, &self.session, cwd, node, &command, self.account_binding.as_ref())?;
            self.metadata("chatgptNativeOwnedJobName",json!(owner.process.job_name()))?;
            let mut rpc = Rpc::from_process(owner.process,self.cancel.clone())?;
            rpc.sequence = owner.sequence;
            rpc.binding = owner.binding;
            self.rpc = Some(rpc);
            owner.initialized
        } else {
            self.rpc = Some(Rpc::start(&mut command, self.cancel.clone())?);
            false
        };
        #[cfg(not(any(windows, target_os = "macos")))]
        let initialized = {
            self.rpc = Some(Rpc::start(&mut command, self.cancel.clone())?);
            false
        };
        if !initialized {
            let result=self.request("initialize",json!({"clientInfo":{"name":"linger_chatgpt_native","title":"Linger","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}));
            if let Err(e)=result{self.rpc=None;return Err(e);}
            self.rpc.as_mut().unwrap().write(&json!({"method":"initialized"}))?;
        }
        self.check_signed_in()
    }

    fn check_signed_in(&mut self) -> Result<(), String> {
        if self.account_binding.is_some() { return self.check_bound_account(); }
        let app = self.app.clone();
        let store = app.state::<Store>();
        let revision = warmup_account_revision(&store);
        let account=super::chatgpt_errors::read_account(||{
            if self.cancel.load(Ordering::Acquire){return Err("静默操作已由用户停止".into());}
            self.request("account/read",json!({"refreshToken":false}))
        })?;
        if super::chatgpt_auth::local_auth(&account).is_none(){self.rpc=None;return Err("ChatGPT未登录，请在官方客户端登录".into());}
        if let Some(rpc) = self.rpc.as_mut() {
            rpc.account = writer_handoff::Account::from_login(&account);
            rpc.account_revision = revision;
        }
        Ok(())
    }

    fn ensure_ready(&mut self, managed: bool)->Result<(),String>{
        self.ensure_ready_for_goal(managed,None,None,false)
    }

    fn continue_after_account_switch(&mut self, row: &Session, cwd: &Path, resume_params: Value) -> Result<Option<Value>, String> {
        let Some(receipt) = writer_handoff::quota_receipt(&row.extra) else { return Ok(None); };
        let Some(account) = self.rpc.as_ref().and_then(|rpc| rpc.account.clone()) else { return Ok(None); };
        let revision = self.rpc.as_ref().and_then(|rpc| rpc.account_revision.clone());
        let thread = self.thread.clone();
        let source = self.request("thread/read", json!({"threadId":thread,"includeTurns":false}))?;
        let source = &source["thread"];
        if source["id"] != thread || source["modelProvider"] != "openai"
            || !matches!(source["status"]["type"].as_str(), Some("idle" | "notLoaded"))
            || source["cwd"].as_str().and_then(|path| fs::canonicalize(path).ok()).as_deref() != Some(cwd)
        {
            return Err("原线程身份或空闲状态尚未确认".into());
        }
        if !writer_handoff::previous_account(receipt, source).is_some_and(|previous| account.differs_from(&previous)) {
            return Ok(None);
        }
        let failed_turn = &receipt["turnId"];
        let history = self.request("thread/turns/list", json!({"threadId":thread,"limit":1,"sortDirection":"desc","itemsView":"summary"}))?;
        let latest = &history["data"][0];
        if latest["id"] != *failed_turn || latest["status"] != "failed" || !writer_handoff::quota_failure(&latest["error"]) {
            return Err("原线程的最后一轮已变化，无法从额度失败处续接".into());
        }
        let goal = self.request("thread/goal/get", json!({"threadId":thread}))?;
        if goal.get("goal") != Some(&Value::Null) {
            return Err("原线程仍绑定目标，无法在手动发送中续接".into());
        }
        if revision.is_some() && revision != warmup_account_revision(&self.app.state::<Store>()) {
            return Err("ChatGPT 账号切换尚未完成，请重试".into());
        }
        // Prefer the original thread if its writer released the lock during
        // the read-only checks. Its exact rejection still precedes any fork.
        match self.request("thread/resume", resume_params.clone()) {
            Ok(response) if response["thread"]["id"] == thread => return Ok(Some(response)),
            Ok(_) => return Err("Codex 未确认原线程".into()),
            Err(error) if writer_handoff::resume_conflict("thread/resume", &thread, self.last_rpc_rejected, &error) => {}
            Err(error) => return Err(error),
        }
        let mut params = resume_params;
        params["lastTurnId"] = failed_turn.clone();
        params["deferGoalContinuation"] = json!(true);
        let mut response = self.request("thread/fork", params)?;
        if !writer_handoff::fork_matches(&response, &thread)
            || response["thread"]["cwd"].as_str().and_then(|path| fs::canonicalize(path).ok()).as_deref() != Some(cwd)
        {
            return Err("Codex 未确认续接线程与原线程的关系".into());
        }
        response["lingerQuotaFork"] = json!({"threadId":thread,"lastTurnId":failed_turn});
        // Keep the acknowledged fork if persistence or MCP readiness needs
        // another attempt. The Windows owner also retains it on controller loss.
        if let Some(rpc) = self.rpc.as_mut() { rpc.binding = Some(response.clone()); }
        Ok(Some(response))
    }

    fn ensure_ready_for_goal(&mut self, managed: bool, binding_goal: Option<(&str,u64,GoalOwner<'_>)>, dispatch: Option<&str>,
        allow_quota_continuation: bool)->Result<(),String>{
        if self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeReceipt")).is_some_and(|r|r["localStopped"]==true && matches!(r["status"].as_str(),Some("sending"|"unknown")))){return Err(UNCERTAIN.into());}
        let app = self.app.clone();
        let store = app.state::<Store>();
        let quota_continuation = allow_quota_continuation && self.account_binding.is_none() && !self.workflow_review
            && self.turn.is_none() && !self.shared_busy && self.pending.is_empty()
            && self.wait.pending_request_ids(&self.session).is_empty()
            && store.read(|d| d.sessions.sessions.iter().find(|s| s.id == self.session)
                .is_some_and(|s| writer_handoff::quota_receipt(&s.extra).is_some()));
        let refresh_account = quota_continuation && self.ready && self.shared_rpc.is_none()
            && self.rpc.as_ref().is_some_and(|rpc| warmup_account_revision(&store)
                .is_some_and(|revision| Some(&revision) != rpc.account_revision.as_ref()));
        // Reconnect the original shared owner before reconciling a lost ACK.
        let rediscover=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session)
            .and_then(|s|s.extra.get("chatgptNativeReceipt")).is_some_and(|r|r["ownerKind"]=="shared" && r["status"]=="unknown"));
        if self.rpc.is_some() && self.ready && !rediscover && !refresh_account{return self.check_bound_account();}
        let (row, cwd) = self.session_workspace(&store)?;
        let port = self.wait.bridge_port().ok_or("当前Linger MCP桥未启动")?;
        let runtime_dir = store.dir().join("chatgpt-native");
        #[cfg(any(windows, target_os = "macos"))]
        if refresh_account {
            self.ready = false;
            if let Some(mut rpc) = self.rpc.take() {
                if !rpc.process.stop_and_confirm() {
                    return Err("上一个账号的静默引擎尚未退出，请重试".into());
                }
            }
        }
        let node = match self.first_reply_warmup.take() {
            None if !rediscover && self.rpc.as_ref().is_some_and(|r|r.binding.is_some()) => {
                self.check_signed_in()?;
                native_node()?
            },
            Some(warmup) if Instant::now() < warmup.expires && warmup.cwd == cwd && warmup.bridge_port == port
                && !rediscover && Self::is_unbound_draft(&row) && warmup_account_revision(&store).as_ref() == Some(&warmup.account) => {
                let node = warmup.result?;
                if let Err(error) = self.check_signed_in() {
                    self.rpc = None;
                    return Err(error);
                }
                if warmup_account_revision(&store).as_ref() != Some(&warmup.account) {
                    self.rpc = None;
                    return Err(super::chatgpt_models::ACCOUNT_CHANGED.into());
                }
                node
            },
            expired => {
                let preserve_waits = self.rpc.is_none() && durable_owner_live(&store,&self.session)?;
                self.reset_connection(preserve_waits);
                drop(expired);
                let (exe, node) = native_connection_paths()?;
                self.connect_native(&row, &cwd, &runtime_dir, &exe, &node, port)?;
                node
            },
        };
        self.thread=row.extra.get("chatgptThreadId").and_then(Value::as_str).unwrap_or("").into();
        let mut params=json!({"cwd":cwd.to_string_lossy(),"modelProvider":"openai","approvalPolicy":"never"});
        let preserved=row.extra.get("chatgptAutonomyPermissions").filter(|v|v.is_object()).cloned();
        if self.workflow_review {
            params["config"] = self.request("config/read", json!({"includeLayers":false,"cwd":cwd.to_string_lossy()}))
                .and_then(|effective| workflow_review_config(&effective))
                .map_err(|error| format!("[review_config] {error}"))?;
            params["permissions"] = json!(":read-only");
            params["developerInstructions"] = json!(review_evidence::REVIEW_INSTRUCTIONS);
        } else {
            params["permissions"] = json!(":danger-full-access");
            params["developerInstructions"] = json!(wait_instructions(&self.session));
        }
        if binding_goal.is_some() && row.extra.get("chatgptTransport").and_then(Value::as_str)==Some("silent") {
            params.as_object_mut().unwrap().remove("permissions");
            params.as_object_mut().unwrap().remove("approvalPolicy");
        }
        if let Some(expected)=preserved.as_ref().filter(|_| !self.workflow_review) {
            params.as_object_mut().unwrap().remove("permissions"); params.as_object_mut().unwrap().remove("approvalPolicy");
            if let Some(profile)=expected["activePermissionProfile"]["id"].as_str(){params["permissions"]=json!(profile);}
            if !expected["approvalPolicy"].is_null(){params["approvalPolicy"]=expected["approvalPolicy"].clone();}
        }
        resume_model_params(&mut params, &row.extra, managed);
        let binding=self.rpc.as_ref().and_then(|r|r.binding.clone());
        let reattached=binding.is_some();
        let mut registering_evidence = self.workflow_review && !reattached && self.thread.is_empty();
        let response=if let Some(mut original)=binding {
            let id=original["thread"]["id"].as_str().filter(|id|!id.is_empty()).ok_or("静默引擎缺少原线程 ID")?;
            let continuing = !self.thread.is_empty() && self.thread != id;
            if continuing && (self.account_binding.is_some() || !writer_handoff::fork_matches(&original, &self.thread)
                || original["lingerQuotaFork"]["threadId"] != self.thread
                || !writer_handoff::quota_receipt(&row.extra)
                    .is_some_and(|r| r["turnId"] == original["lingerQuotaFork"]["lastTurnId"]))
            {
                return Err("静默引擎与原会话线程不匹配".into());
            }
            let live=self.request("thread/read", json!({"threadId":id,"includeTurns":false}))?;
            if live["thread"]["id"]!=id {return Err("静默引擎未确认原线程".into());}
            if continuing && (!writer_handoff::fork_matches(&live, &self.thread)
                || live["thread"]["cwd"].as_str().and_then(|path| fs::canonicalize(path).ok()).as_deref() != Some(cwd.as_path()))
            {
                return Err("静默引擎未确认续接线程".into());
            }
            original["thread"]=live["thread"].clone();
            original
        } else {
            let mut starting = self.thread.is_empty();
            loop {
            let mut request_params = params.clone();
            let method=if starting {
                if registering_evidence { request_params["dynamicTools"] = json!([review_evidence::tool_spec()]); }
                request_params["ephemeral"]=json!(false);request_params["historyMode"]=json!("paginated");
                if let Ok(projects)=self.request("project/list",json!({"limit":100})){if let Some(project)=projects["data"].as_array().into_iter().flatten().find(|p|p["roots"].as_array().into_iter().flatten().any(|r|r["path"].as_str().is_some_and(|s|crate::commands::same_workspace(s,&cwd.to_string_lossy())))){request_params["projectId"]=project["id"].clone();}}
                "thread/start"
            }else{request_params["threadId"]=json!(self.thread);request_params["excludeTurns"]=json!(true);"thread/resume"};
            let thread_binding = binding_goal.filter(|_| method == "thread/start");
            let start_permit=if let Some((goal,generation,owner))=thread_binding {
                let identity = self.autonomy_identity()?;
                if crate::session_autonomy_runtime::chatgpt_owner(&identity) != Some(owner) {return Err("托管账户已变化，未建立线程".into());}
                Some(crate::session_autonomy_runtime::begin_thread_binding(&app,&self.session,goal,generation,owner)?)
            }else{None};
            let response=self.request(method,request_params.clone());
            if response.is_err() && self.last_rpc_rejected {
                if let Some((goal, generation, _)) = thread_binding {
                    crate::session_autonomy_runtime::reject_thread_binding(&app, goal, generation)?;
                }
            }
            drop(start_permit);
            match response{
                Ok(response)=>break response,
                Err(error) if !starting && self.workflow_review && self.last_rpc_rejected
                    && review_evidence::missing_pristine_thread(&row, &self.thread, &error)
                    && dispatch.is_some_and(|id| review_evidence::active_dispatch(&app, &self.session, id)) => {
                    // An SDK thread with no first turn may have no durable rollout.
                    // Keep its Linger session and the same dispatch. Only the new
                    // confirmed thread binding replaces the old ID in the store.
                    starting = true;
                    registering_evidence = true;
                }
                Err(error) if writer_handoff::resume_conflict(method,&self.thread,self.last_rpc_rejected,&error)=>{
                    match self.attach_shared_owner(&store,&node,&runtime_dir) {
                        Ok(response) => break response,
                        Err(reason) => {
                            self.shared_rpc = None;
                            let missing = reason.strip_prefix(writer_handoff::ENDPOINT_MISSING);
                            if quota_continuation && missing.is_some() {
                                self.rpc_is_reader = false;
                                if let Some(response) = self.continue_after_account_switch(&row, &cwd, request_params)
                                    .map_err(|detail| format!("{WRITER_CONFLICT} 换号后无法续接原线程，本次未发送：{detail}"))?
                                {
                                    break response;
                                }
                            }
                            return Err(format!("{WRITER_CONFLICT} 无法连接原线程的后台写入方，本次未发送：{}", missing.unwrap_or(&reason)));
                        }
                    }
                },
                Err(error)=>return Err(error),
            }
            }
        };
        if response["modelProvider"]!="openai"{return Err("静默线程未使用ChatGPT登录提供方，未发送提问".into());}
        if managed {
            confirmed_autonomy_model(&row.extra, json!({"model":response["model"],"effort":response["reasoningEffort"],"serviceTier":response["serviceTier"]}))?;
        }
        let permissions=if self.workflow_review {confirmed_workflow_review_permissions(&response)?}
            else if let Some(expected)=&preserved {confirmed_preserved_permissions(&response,expected)?}
            else if binding_goal.is_some(){json!({"activePermissionProfile":response["activePermissionProfile"],"sandbox":response["sandbox"],"approvalPolicy":response["approvalPolicy"]})}
            else{confirmed_full_access(&response)?};
        let thread=response["thread"]["id"].as_str().filter(|v|!v.is_empty()).ok_or("静默引擎没有返回线程ID")?.to_owned();
        if self.account_binding.is_some() && !self.thread.is_empty() && thread != self.thread {
            return Err("绑定账号的静默引擎返回了其他线程".into());
        }
        let replacing_thread = thread != self.thread && response["lingerQuotaFork"]["threadId"] == self.thread;
        #[cfg(target_os="macos")]
        if row.extra.get("chatgptNativeConnection").is_some_and(|v|v=="sharedOwner")
            && !row.extra.contains_key("chatgptNativeSharedWriterBoot"){
            self.metadata("chatgptNativeSharedWriterBoot",json!(crate::session_autonomy::macos_writer::boot_id()?))?;
        }
        let bound = store.mutate_sessions_if_dirty(|d| {
            let Some(s) = d.sessions.iter_mut().find(|s| s.id == self.session) else { return (false, false); };
            if replacing_thread && (s.extra.get("chatgptThreadId").and_then(Value::as_str) != Some(&self.thread)
                || s.extra.get("chatgptTransport").and_then(Value::as_str) != Some("silent")
                || s.workspace != row.workspace || !s.workspace_is_authoritative()
                || writer_handoff::quota_receipt(&s.extra) != writer_handoff::quota_receipt(&row.extra))
            {
                return (false, false);
            }
            s.extra.insert("chatgptThreadId".into(),json!(thread));s.extra.insert("pageThreadId".into(),json!(thread));
            if registering_evidence { s.extra.insert("chatgptReviewEvidenceThreadId".into(), json!(thread)); }
            s.extra.insert("draft".into(),json!(false));
            s.extra.insert("chatgptNativeConnection".into(),json!(if self.shared_rpc.is_some(){"sharedOwner"}else{"owned"}));
            s.extra.insert("chatgptAppliedPermissions".into(),permissions.clone());
            if let Some(path)=response["thread"].get("path"){s.extra.insert("chatgptNativeRolloutPath".into(),path.clone());}
            s.extra.insert("chatgptAppliedModel".into(),response["model"].clone());
            s.extra.insert("chatgptAppliedEffort".into(),response["reasoningEffort"].clone());
            s.extra.insert("chatgptAppliedServiceTier".into(),if response["serviceTier"].is_null()||response["serviceTier"]=="default"{json!("standard")}else{response["serviceTier"].clone()});
            (true, true)
        })?;
        if !bound { return Err("会话已变化，未发送".into()); }
        self.thread = thread;
        self.reconcile_receipt()?;
        if reattached {
            // Locally persisted previews remain tied to the original turn and
            // item. Restore them before presenting any unanswered file approval.
            if let Some(records)=row.extra.get("chatgptNativeFileChanges").and_then(Value::as_object) {
                for record in records.values().filter(|r|r["threadId"]==self.thread && r["turnId"].as_str()==self.turn.as_deref()) {
                    if let Some(key)=file_change_key(record) {self.file_changes.insert(key,record.clone());}
                }
            }
            #[cfg(any(windows, target_os = "macos"))]
            self.request("linger/ownerPending",json!({}))?;
        }
        if self.workflow_review {
            let mut cursor = Value::Null;
            loop {
                let inventory = self.request("mcpServerStatus/list", json!({"threadId":self.thread,"cursor":cursor,"limit":100}))?;
                confirm_workflow_review_inventory(&inventory)?;
                cursor = inventory["nextCursor"].clone();
                if cursor.is_null() { break; }
            }
        } else if self.shared_rpc.is_none(){
        let deadline=Instant::now()+Duration::from_secs(30);
        loop{
            let inventory=self.request("mcpServerStatus/list",json!({"threadId":self.thread,"serverName":"linger","detail":"toolsAndAuthOnly","limit":100}))?;
            let ready=inventory["data"].as_array().into_iter().flatten().any(|s|s["name"]=="linger" && s["tools"].as_object().is_some_and(|t|t.keys().any(|name|name.ends_with("wait_for_user_input"))));
            if ready{break;}
            if Instant::now()>=deadline{return Err("Linger MCP未就绪，未发送提问".into());}
            std::thread::sleep(Duration::from_millis(100));
        }
        }
        let settled=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session)
            .and_then(|s|s.extra.get("chatgptNativeReceipt")).and_then(|r|r["status"].as_str())
            .filter(|status|matches!(*status,"completed"|"failed"|"interrupted")).map(str::to_owned));
        if let Some(rpc)=&mut self.rpc {rpc.binding=None;}
        self.ready=true;
        let state=if !self.pending.is_empty(){"waitingUser"}else if self.turn.is_some(){"running"}else{settled.as_deref().unwrap_or("idle")};
        self.state(state);Ok(())
    }
    fn delivery(&self,id:&str,fingerprint:&str)->Result<Option<Value>,String>{
        let entry=self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeDeliveries")).and_then(|v|v.get(id)).cloned());
        if entry.as_ref().is_some_and(|e|e["fingerprint"].as_str()!=Some(fingerprint)){return Err("投递标识已用于另一条消息".into());}
        Ok(entry)
    }
    fn record_delivery(&self,id:&str,value:Option<Value>)->Result<(),String>{
        self.app.state::<Store>().mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==self.session){
            let ledger=s.extra.entry("chatgptNativeDeliveries").or_insert_with(||json!({}));
            if let Some(ledger)=ledger.as_object_mut(){if let Some(value)=value{ledger.insert(id.into(),value);}else{ledger.remove(id);}}
        })
    }
    fn send_delivery(
        &mut self, text: String, images: Vec<Value>, workflow: Option<WorkflowDispatch>,
        delivery: String, intent: SubmitIntent,
    ) -> Result<Value, String> {
        let app = self.app.clone();
        let store = app.state::<Store>();
        let _activity = store.reserve_reply(&self.session, None)?;
        let quota_pause = match &intent {
            SubmitIntent::ResumeQuota(pause) => {
                self.validate_quota_pause(&store, pause)?;
                Some(pause.as_str())
            }
            _ => None,
        };
        crate::session_autonomy_runtime::guard_delivery(&self.session,&delivery,&text)?;
        let _autonomy_dispatch=crate::session_autonomy_runtime::InternalGuard::enter();
        let fingerprint=format!("{:x}",Sha256::digest(serde_json::to_vec(&json!({"text":text,"images":images})).map_err(|_|"无法编码提问")?));
        // This check precedes initialization/history reconciliation and MCP wait
        // resolution. Acceptance stays deduplicated even after a late ACK or restart.
        if let Some(entry)=self.delivery(&delivery,&fingerprint)?{
            if entry["status"]=="accepted"{return Ok(json!(true));}
            if entry["channel"]=="mcp" && entry["status"]=="unknown"{return Err(UNCERTAIN.into());}
        }
        let previously_unknown=self.delivery(&delivery,&fingerprint)?.is_some_and(|e|e["status"]=="unknown") ||
            self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeReceipt")).is_some_and(|r|matches!(r["status"].as_str(),Some("sending"|"unknown"))));
        if !previously_unknown {
            super::chatgpt_lifecycle::guard_send(&store, &self.wait, &self.session)?;
        }
        let managed = delivery.starts_with("autonomy:");
        let dispatch = workflow.as_ref().map(|stamp| stamp.id.as_str());
        if let Err(error) = self.ensure_ready_for_goal(managed, None, dispatch, !managed && dispatch.is_none() && quota_pause.is_none()) {
            // Only the actor knows this error preceded the delivery ledger and turn/start.
            // A previous ambiguous attempt or a lost actor reply must remain uncertain.
            if previously_unknown { return Err(format!("{UNCERTAIN}：{error}")); }
            if let Some(id) = dispatch.filter(|_| self.workflow_review) {
                if let Some(rejection) = review_config_rejection(id, &error) {
                    return Ok(rejection);
                }
            }
            return Err(error);
        }
        if let Some(pause) = quota_pause {
            self.validate_quota_pause(&store, pause)?;
        }
        if let Some(dispatch_id) = dispatch {
            if let Some(expected) = crate::workflows::runtime::execution_workspace(&self.app, &self.session, dispatch_id)? {
                let live = self.request("thread/read", json!({"threadId":self.thread,"includeTurns":false}))?;
                let actual = live["thread"]["cwd"].as_str().and_then(|cwd| fs::canonicalize(cwd).ok());
                let expected = fs::canonicalize(expected).map_err(|e| e.to_string())?;
                if live["thread"]["id"] != self.thread || actual.as_ref() != Some(&expected) {
                    return Err("chatgpt_execution_project_unconfirmed".into());
                }
            }
        }
        // A final answer can be persisted before the terminal notification is
        // consumed (or after that notification was lost). Before rejecting a
        // new empty-queue send, read this exact owned turn's history. Only its
        // terminal status may release busy; visible answer text is insufficient.
        // Live MCP waits and approval cards retain their existing handlers.
        if self.shared_rpc.is_none() && self.turn.is_some() && self.pending.is_empty()
            && self.wait.pending_request_ids(&self.session).is_empty(){
            if let Err(error)=self.reconcile_receipt(){
                eprintln!("[chatgpt-native] pre-send history not ready session={}: {error}",self.session);
                return Ok(json!(false));
            }
        }
        let mut prepared_input = None;
        if let SubmitIntent::AfterCancel(user_message_id) = &intent {
            prepared_input = Some(turn_input(&text, &images)?);
            if !self.prepare_queued_reply_after_cancel(&store, user_message_id) {
                return Ok(json!(false));
            }
        }
        let app=self.app.clone();let store=app.state::<Store>();
        let pending_options=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session)
            .and_then(|s| pending_model_options(&s.extra, managed)));
        // A queued send must not cancel another client's running turn merely
        // to apply its saved preferences. An explicit model action still uses
        // the existing exact-turn stop path.
        if self.shared_busy && pending_options.is_some() && self.wait.pending_request_ids(&self.session).is_empty(){return Ok(json!(false));}
        // Do not release an old MCP wait or start a turn under stale settings.
        if let Some(options)=pending_options{self.apply_options(options)?;}
        let receipt=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeReceipt")).cloned());
        if receipt.as_ref().is_some_and(|r|matches!(r["status"].as_str(),Some("sending"|"unknown"))){
            self.reconcile_receipt().map_err(|error|format!("{UNCERTAIN}：{error}"))?;
            if self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeReceipt")).is_some_and(|r|matches!(r["status"].as_str(),Some("sending"|"unknown")))){return Err(UNCERTAIN.into());}
        }
        if self.delivery(&delivery,&fingerprint)?.is_some_and(|entry|entry["status"]=="accepted"){return Ok(json!(true));}
        if self.turn.is_none() && store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeReceipt")).is_some_and(|r|matches!(r["status"].as_str(),Some("completed"|"failed"|"interrupted")))){
            self.wait.drop_parked_waits(&self.session);
        }
        if self.wait.only_parked_waits(&self.session){return Ok(json!(false));}
        if let Some(pause) = quota_pause {
            self.check_quota_resume(&store, pause)?;
        }
        let waits=self.wait.pending_request_ids(&self.session);
        if !waits.is_empty(){
            if quota_pause.is_some() { return Ok(json!(false)); }
            if self.workflow_review { return Err("只读评审会话意外出现工具等待，请新建专用会话".into()); }
            super::chatgpt_lifecycle::guard_send(&store, &self.wait, &self.session)?;
            self.record_shared_writer_boundary(&delivery)?;
            // Persist before releasing the MCP sender. A crash after that release
            // remains ambiguous instead of delivering again to the next wait.
            let entry=json!({"status":"unknown","channel":"mcp","fingerprint":fingerprint,"requestId":waits[0],"threadId":self.thread,"turnId":self.turn,"afterAgentItemId":self.last_agent_item,"at":crate::store::now_ms()});
            self.record_delivery(&delivery,Some(entry.clone()))?;
            let _outgoing = workflow.clone().map(crate::workflows::runtime::Outgoing::enter);
            let _host_control = delivery.starts_with("autonomy:").then(crate::session_autonomy_runtime::InternalGuard::enter);
            let resolved=crate::commands::resolve_and_append(&store,&self.wait,&self.session,text.clone(),images.clone());
            match resolved{
                Ok(value) if value==true=>{
                    let mut accepted=entry;accepted["status"]=json!("accepted");
                    store.mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==self.session){
                        if let Some(message)=s.messages.iter_mut().rev().find(|m|m.role=="user"){
                            message.extra.insert("chatgptNativeThreadId".into(),json!(self.thread));message.extra.insert("chatgptNativeTurnId".into(),json!(self.turn));
                            message.extra.insert("chatgptNativeDeliveryId".into(),json!(delivery));message.extra.insert("chatgptNativeWaitRequestId".into(),json!(waits[0]));
                            accepted["messageId"]=json!(message.id);
                        }
                        s.extra.entry("chatgptNativeDeliveries").or_insert_with(||json!({}))[&delivery]=accepted;
                    }).map_err(|error|format!("{UNCERTAIN}：{error}"))?;
                    return Ok(json!(true));
                },
                Ok(_)=>{self.record_delivery(&delivery,None)?;},
                Err(error) if super::chatgpt_lifecycle::blocked(&error) => {
                    self.record_delivery(&delivery,None)?;
                    return Err(error);
                }
                Err(error)=>{return Err(format!("{UNCERTAIN}：{error}"));}
            }
        }
        if self.turn.is_some() || self.shared_busy || !self.pending.is_empty(){return Ok(json!(false));}
        let input = match prepared_input {
            Some(input) => input,
            None => turn_input(&text, &images)?,
        };
        // Keep fallible preflight out of the durable send window: a failed
        // account/permission/owner probe has never reached turn/start.
        if delivery.starts_with("autonomy:"){self.autonomy_probe()?;crate::session_autonomy_runtime::guard_delivery(&self.session,&delivery,&text)?;}
        self.record_shared_writer_boundary(&delivery)?;
        let paused_receipt = quota_pause.and(receipt);
        let id=crate::store::gen_id("native-user-");let at=crate::store::now_ms();
        let anchor=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.messages.last()).map(|m|m.id.clone()));
        let mut receipt=json!({"clientUserMessageId":id,"deliveryId":delivery,"deliveryFingerprint":fingerprint,"callerAcknowledged":false,"status":"sending","text":text,"images":images,"at":at,"workflowDispatchId":dispatch,"afterMessageId":anchor});
        if let Some(pause) = quota_pause { receipt["resumePauseId"] = json!(pause); }
        if let Some(stamp) = workflow.as_ref() {
            stamp.stamp(receipt.as_object_mut().expect("native send receipt is an object"));
        }
        if self.shared_rpc.is_some(){receipt["ownerKind"]=json!("shared");}
        // Recovery needs the ledger and receipt at the same write-ahead boundary.
        persist_pending_send(&store, &self.session, &delivery, &receipt)?;
        self.publish_pending();
        let mut turn = json!({"threadId":self.thread,"clientUserMessageId":id,"input":input});
        if self.workflow_review {
            turn["permissions"] = json!(":read-only");
            turn["approvalPolicy"] = json!("never");
        }
        let result=self.request("turn/start",turn);
        let response=match result{
            Ok(value)=>value,
            Err(error)=>{
                let rejected=self.last_rpc_rejected;
                if let Some(failed) = paused_receipt.filter(|_| rejected) {
                    // No new turn exists. Keep the exact failure available for
                    // another explicit click, even after a client restart.
                    self.pending_send = None;
                    self.pre_ack.clear();
                    store.mutate_sessions(|data| {
                        if let Some(s) = data.sessions.iter_mut().find(|s| s.id == self.session) {
                            if s.extra.get("chatgptNativeReceipt") != Some(&receipt) { return; }
                            s.extra.insert("chatgptNativeReceipt".into(), failed);
                            s.extra.insert("chatgptNativeState".into(), json!("failed"));
                            if let Some(ledger) = s.extra.get_mut("chatgptNativeDeliveries").and_then(Value::as_object_mut) {
                                ledger.remove(&delivery);
                            }
                        }
                    })?;
                    return if error.starts_with("[native_busy]") { Ok(json!(false)) } else { Err(error) };
                }
                let mut pending=receipt;pending["status"]=json!(if rejected{"rejected"}else{"unknown"});
                self.metadata("chatgptNativeReceipt",pending)?;
                if rejected{self.record_delivery(&delivery,None)?;self.pending_send=None;self.pre_ack.clear();self.state("idle");return if error.starts_with("[native_busy]"){Ok(json!(false))}else{Err(error)};}
                self.state("uncertain");return Err(format!("{UNCERTAIN}：{error}"));
            }
        };
        let turn=response["turn"]["id"].as_str().filter(|s|!s.is_empty()).ok_or(UNCERTAIN)?.to_owned();
        self.pending_send=None;
        self.accept(&receipt,&turn).map_err(|error|format!("{UNCERTAIN}：{error}"))?;
        let buffered=std::mem::take(&mut self.pre_ack);for frame in buffered{self.frame(frame);}
        Ok(json!(true))
    }
    fn accept(&mut self,receipt:&Value,turn:&str)->Result<(),String>{
        if self.turn.as_deref()!=Some(turn){
            self.file_changes.clear();self.last_agent_item=None;
            self.review_read_failures = review_evidence::ReadFailures::restored(receipt);
        }
        let app=self.app.clone();let store=app.state::<Store>();
        let body=crate::wait::markdown_body_with_images(receipt["text"].as_str().unwrap_or(""),receipt["images"].as_array().map(Vec::as_slice).unwrap_or(&[]));
        let client=receipt["clientUserMessageId"].as_str().ok_or("缺少本次消息标识")?;
        let dispatch=receipt["workflowDispatchId"].as_str().map(str::to_owned);
        store.mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==self.session){
            if !s.messages.iter().any(|m|m.extra.get("chatgptClientUserMessageId").and_then(Value::as_str)==Some(client)){
                let mut extra=serde_json::Map::new();extra.insert("chatgptClientUserMessageId".into(),json!(client));
                if let Some(id) = &dispatch {
                    extra.insert("workflowDispatchId".into(), json!(id));
                    for key in ["workflowQuestion", "workflowRequirement"] {
                        if let Some(text) = receipt[key].as_str() {
                            extra.insert(key.into(), json!(text));
                        }
                    }
                }
                let insert=receipt["afterMessageId"].as_str().and_then(|anchor|s.messages.iter().position(|m|m.id==anchor).map(|p|p+1))
                    .unwrap_or_else(||if receipt["afterMessageId"].is_null(){0}else{s.messages.iter().position(|m|m.ts>receipt["at"].as_i64().unwrap_or(0)).unwrap_or(s.messages.len())});
                s.messages.insert(insert,Message{id:client.into(),role:"user".into(),body,ts:receipt["at"].as_i64().unwrap_or_else(crate::store::now_ms),extra});
                crate::store::apply_opening_title_from_send(s,receipt["text"].as_str().unwrap_or(""));
            }
            let mut accepted=receipt.clone();accepted["status"]=json!("accepted");accepted["turnId"]=json!(turn);
            if let Some(value)=accepted.as_object_mut(){value.remove("finishedAt");value.remove("error");}
            if let Some(message)=s.messages.iter_mut().find(|m|m.extra.get("chatgptClientUserMessageId").and_then(Value::as_str)==Some(client)){
                message.extra.insert("chatgptNativeThreadId".into(),json!(self.thread));message.extra.insert("chatgptNativeTurnId".into(),json!(turn));
                if receipt["deliveryId"].as_str().is_some_and(|id| id.starts_with("autonomy:")) { message.extra.insert("autonomyControl".into(), json!(true)); }
            }
            s.extra.insert("chatgptNativeReceipt".into(),accepted);s.extra.insert("chatgptNativeTurnId".into(),json!(turn));s.extra.remove("chatgptNativeError");
            s.extra.insert("chatgptNativeState".into(),json!("running"));
            if let Some(delivery)=receipt["deliveryId"].as_str(){
                let ledger=s.extra.entry("chatgptNativeDeliveries").or_insert_with(||json!({}));
                ledger[delivery]=json!({"status":"accepted","channel":"sdk","fingerprint":receipt["deliveryFingerprint"],"clientUserMessageId":client,"turnId":turn,"callerAcknowledged":receipt["callerAcknowledged"].as_bool().unwrap_or(false),"at":receipt["at"]});
            }
        })?;
        self.turn=Some(turn.into());self.text.clear();self.text_dirty=false;self.final_stream=FinalAnswerStream::default();self.dispatch=dispatch;*self.busy.lock().unwrap()=true;
        if receipt["status"]!="accepted" || (self.wait.pending_request_ids(&self.session).is_empty() && !self.wait.is_replying(&self.session)) {
            self.wait.start_replying_from_user(&self.session,&self.session);
        }
        self.publish_pending();Ok(())
    }
    fn reconcile_receipt(&mut self)->Result<(),String>{
        let app=self.app.clone();let store=app.state::<Store>();
        let receipt=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeReceipt")).cloned());
        let Some(receipt)=receipt else{return Ok(());};
        if receipt["localStopped"]==true || !matches!(receipt["status"].as_str(),Some("sending"|"unknown"|"accepted")){return Ok(());}
        let client=receipt["clientUserMessageId"].as_str().filter(|id|!id.is_empty()).ok_or(UNCERTAIN)?;
        let wanted=receipt["turnId"].as_str();
        // A newly resumed SDK can identify an orphan left by an older client
        // whose process died. A connected writer can publish completion while
        // its previous inProgress history page is still in flight.
        let fresh_writer = !self.ready && self.turn.is_none() && self.shared_rpc.is_none()
            && self.rpc.as_ref().is_some_and(|rpc| rpc.binding.is_none());
        let mut found=None;let mut cursor=Value::Null;let mut seen=std::collections::HashSet::new();
        if receipt["ownerKind"]=="shared"{
            if self.shared_rpc.is_none(){return Err(UNCERTAIN.into());}
            let observed=self.request("linger/readTurn",json!({"threadId":self.thread,"turnId":wanted,"clientUserMessageId":client}))?;
            let turn=&observed["turn"];
            if observed["threadId"] == self.thread && wanted.is_none_or(|id| turn["id"] == id)
                && matches!(turn["status"].as_str(),Some("inProgress"|"completed"|"failed"|"interrupted")) {
                found = Some(turn.clone());
            }
        }else{
        for _ in 0..8{
            // A known turn still needs its full persisted final message. Display
            // summaries deliberately omit it and cannot settle a partial stream.
            let page=self.request("thread/turns/list",json!({"threadId":self.thread,"limit":1,"sortDirection":"desc","itemsView":"full","cursor":cursor}))?;
            found=page["data"].as_array().into_iter().flatten().find(|turn|{
                if let Some(wanted)=wanted{return turn["id"]==wanted;}
                turn["items"].as_array().into_iter().flatten().any(|item|item["type"]=="userMessage" && (item["clientId"]==client || item["clientUserMessageId"]==client || item["id"]==client))
            }).cloned();
            if found.is_some(){break;}
            let Some(next)=page["nextCursor"].as_str().filter(|next|!next.is_empty())else{break;};
            if !seen.insert(next.to_owned()){break;}cursor=json!(next);
        }
        }
        // request() dispatches native notifications while awaiting its RPC
        // response. Keep a newer ACK, terminal event or stop from being undone
        // by the older page, including when that page has no matching row.
        if !store.read(|d| d.sessions.sessions.iter().find(|s| s.id == self.session)
            .and_then(|s| s.extra.get("chatgptNativeReceipt"))
            .is_some_and(|current| same_pending_receipt(current, &receipt))) {
            return Ok(());
        }
        if let Some(turn)=found{
            let id=turn["id"].as_str().ok_or("缺少原生回合ID")?;
            if self.shared_rpc.is_some() && receipt["status"]=="accepted" && receipt["ownerKind"]!="shared"
                && self.turn.is_none() && matches!(turn["status"].as_str(),Some("completed"|"failed"|"interrupted")){
                let mut settled=receipt.clone();settled["status"]=turn["status"].clone();self.metadata("chatgptNativeReceipt",settled)?;
                return Ok(());
            }
            if self.pending_send.as_ref().is_some_and(|(_,r)|r["clientUserMessageId"]==client){self.pending_send=None;}
            // Shared-owner history is polled while the same turn is live.
            // Re-accepting on every poll would reset the MCP waiting state and
            // its timer, as though a new user message had just been submitted.
            let observing=*self.busy.lock().unwrap();
            if receipt["status"]!="accepted" || self.turn.as_deref()!=Some(id) || !observing{self.accept(&receipt,id)?;}
            if self.shared_rpc.is_some(){
                for item in turn["items"].as_array().into_iter().flatten().filter(|item|item["type"]=="fileChange"){
                    self.frame(json!({"method":"item/completed","params":{"threadId":self.thread,"turnId":id,"item":item}}));
                }
            }
            let (latest,ledger)=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).map(|s|(
                s.messages.iter().rev().find(|m|m.role=="user").cloned(),s.extra.get("chatgptNativeDeliveries").cloned().unwrap_or(json!({}))))).unwrap_or((None,json!({})));
            self.dispatch=crate::workflows::runtime::user_dispatch(&store,&self.session).or(self.dispatch.take());
            let recovered=history_text_for_user(&turn,&self.thread,&self.session,client,latest.as_ref(),&ledger);
            match recovered{
                Ok(Some((text,item)))=>{self.text=text;self.last_agent_item=Some(item);self.text_dirty=true;self.save_text(true);},
                Ok(None)=>{self.text=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.messages.iter().rev().take_while(|m|m.role!="user").find(|m|m.role=="assistant")).map(|m|m.body.clone()).unwrap_or_default());},
                Err(error)=>{self.turn=None;self.failure(&error,true);self.ready=false;self.rpc=None;return Err(format!("{UNCERTAIN}：{error}"));}
            }
            if matches!(turn["status"].as_str(),Some("completed"|"failed"|"interrupted")){self.finish_observed(turn["status"].as_str().unwrap(),turn.get("error"));}
            else if fresh_writer && receipt["ownerKind"]!="shared" && turn["status"]=="inProgress" {
                let observed=self.request("thread/read",json!({"threadId":self.thread,"includeTurns":false}))?;
                if self.turn.as_deref() == Some(id) && observed["thread"]["id"] == self.thread
                    && observed["thread"]["status"]["type"] == "idle" { self.finish("interrupted",None); }
            }
            let buffered=std::mem::take(&mut self.pre_ack);for frame in buffered{self.frame(frame);}
        }else if matches!(receipt["status"].as_str(),Some("sending"|"unknown"|"accepted")){
            self.state("uncertain");return Err(UNCERTAIN.into());
        }
        Ok(())
    }
    fn apply_options(&mut self,options:(String,String,String))->Result<Value,String>{
        self.ensure_ready(false)?;
        // Consecutive steps can share a turn through an MCP wait. An exact
        // match needs no native change, so preserve that turn and its wait.
        if !self.options_applied(&options) {
            if self.turn.is_some(){self.stop_turn()?;}
            let mut params=json!({"threadId":self.thread});
            if !options.0.is_empty(){params["model"]=json!(options.0);}
            if !options.1.is_empty(){params["effort"]=json!(options.1);}
            if !options.2.is_empty(){params["serviceTier"]=if options.2=="standard"{json!("default")}else{json!(options.2)};}
            self.request("thread/settings/update",params)?;
            let until=Instant::now()+Duration::from_secs(3);
            while Instant::now()<until && !self.options_applied(&options){
                if let Ok(Ok(frame))=self.rpc.as_ref().ok_or("静默连接已关闭")?.frames.recv_timeout(Duration::from_millis(100)){self.reader_frame(frame);}
            }
            if !self.options_applied(&options){return Err("原生模型设置尚未确认，偏好未覆盖".into());}
        }
        self.app.state::<Store>().mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==self.session){
            if preferred_options_match(s,&options){s.extra.remove("chatgptPendingModelOptions");s.extra.remove("chatgptNativeModelOptionsError");}
        })?;
        crate::bridge::request_state_push();Ok(json!({"ok":true,"applied":true}))
    }
    fn stop_turn(&mut self)->Result<Value,String>{
        self.cancel.store(false,Ordering::Release);
        self.drop_first_reply_warmup();
        #[cfg(any(windows, target_os = "macos"))]
        if self.rpc.is_none() {
            let app=self.app.clone();
            let store=app.state::<Store>();
            let runtime=store.dir().join("chatgpt-native");
            if durable::live(&runtime,&self.session)? {
                let accepted=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session)
                    .and_then(|s|s.extra.get("chatgptNativeReceipt")).is_some_and(|r|r["status"]=="accepted" && r["localStopped"]!=true));
                // Stop may arrive ahead of startup recovery. Target the same
                // accepted turn, or drain the authenticated job for an unknown send.
                if accepted {self.ensure_ready(false)?;} else {durable::stop_detached(&runtime,&self.session)?;}
            }
        }
        let unresolved=self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeReceipt")).is_some_and(|r|matches!(r["status"].as_str(),Some("sending"|"unknown"))));
        if unresolved {
            // History may itself be unavailable. Stopping must still release
            // every local tool/process and must never revive the uncertain head.
            self.rpc=None;self.shared_rpc=None;self.ready=false;self.pending_send=None;self.pre_ack.clear();self.cached.clear();
            self.turn=None;self.pending.clear();self.stopping=false;*self.busy.lock().unwrap()=false;
            self.wait.abort_session_waits(&self.session);self.wait.end_replying(&self.session);
            self.app.state::<Store>().mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==self.session){
                if let Some(receipt)=s.extra.get_mut("chatgptNativeReceipt"){receipt["localStopped"]=json!(true);receipt["remoteConfirmed"]=json!(false);}
                s.extra.insert("chatgptNativeState".into(),json!("uncertainStopped"));
            })?;
            publish(&self.session,Value::Null,false,Some(UNCERTAIN));
            if self.dispatch.is_some(){crate::workflows::runtime::native_turn(&self.session,self.dispatch.as_deref(),crate::workflows::adapter::EvidenceKind::Disconnected,UNCERTAIN);}
            return Ok(json!({"ok":true,"transport":"silent","stopped":true,"localStopped":true,"remoteConfirmed":false,"deliveryUnknown":true,"error":UNCERTAIN}));
        }
        if self.turn.is_none() && self.shared_busy{
            return Err("当前回合由 ChatGPT 客户端运行，尚未停止；请在客户端中停止该回合".into());
        }
        if self.rpc.is_none() && self.turn.is_none(){
            self.wait.abort_session_waits(&self.session);self.wait.end_replying(&self.session);self.pending.clear();self.state("idle");
            return Ok(json!({"ok":true,"transport":"silent","stopped":true}));
        }
        self.stopping=true;
        let result=self.stop_active();
        if result.is_err(){self.rpc=None;self.ready=false;if self.turn.is_some(){self.finish("interrupted",None);}self.pending.clear();self.wait.abort_session_waits(&self.session);self.wait.end_replying(&self.session);}
        self.stopping=false;
        result
    }
    fn options_applied(&self,options:&(String,String,String))->bool{
        self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).is_some_and(|s|
            (options.0.is_empty()||s.extra.get("chatgptAppliedModel")==Some(&json!(options.0))) &&
            (options.1.is_empty()||s.extra.get("chatgptAppliedEffort")==Some(&json!(options.1))) &&
            (options.2.is_empty()||s.extra.get("chatgptAppliedServiceTier")==Some(&json!(options.2)))))
    }
    fn record_settings(&self,settings:&Value){
        let _=self.app.state::<Store>().mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==self.session){
            if settings["model"].is_string(){s.extra.insert("chatgptAppliedModel".into(),settings["model"].clone());}
            if settings["effort"].is_string(){s.extra.insert("chatgptAppliedEffort".into(),settings["effort"].clone());}
            if settings.get("serviceTier").is_some(){s.extra.insert("chatgptAppliedServiceTier".into(),if settings["serviceTier"].is_null()||settings["serviceTier"]=="default"{json!("standard")}else{settings["serviceTier"].clone()});}
        });crate::bridge::request_state_push();
    }
    fn prepare_queued_reply_after_cancel(&mut self, store: &Store, user_message_id: &str) -> bool {
        if !self.pending.is_empty() || self.wait.has_structured_decision(&self.session)
            || self.wait.confirming_reply(&self.session)
        {
            return false;
        }
        let Some(turn) = self.turn.clone() else { return true; };
        let still_same_turn = store.read(|data| {
            data.sessions.sessions.iter().find(|row| row.id == self.session).is_some_and(|row| {
                row.extra.get("chatgptNativeReceipt").is_some_and(|receipt| {
                    receipt["status"] == "accepted" && receipt["turnId"] == turn && receipt["localStopped"] != true
                }) && row.messages.iter().rev().find(|msg| msg.role == "user").is_some_and(|msg| {
                    msg.id == user_message_id
                        && msg.extra.get("chatgptNativeThreadId").and_then(Value::as_str) == Some(self.thread.as_str())
                        && msg.extra.get("chatgptNativeTurnId").and_then(Value::as_str) == Some(turn.as_str())
                })
            })
        });
        if !still_same_turn { return false; }
        // Prefer the original reply channel whenever the wait has reconnected.
        if self.wait.has_pending_for_session(&self.session) && !self.wait.only_parked_waits(&self.session) {
            return true;
        }
        self.stopping = true;
        let result = self.interrupt_active_turn(&turn);
        self.stopping = false;
        if let Err(error) = result {
            eprintln!("[chatgpt-native] queued reply could not interrupt session={}: {error}", self.session);
            return false;
        }
        let ended = self.turn.is_none() && store.read(|data| {
            data.sessions.sessions.iter().find(|row| row.id == self.session)
                .and_then(|row| row.extra.get("chatgptNativeReceipt"))
                .is_some_and(|receipt| receipt["turnId"] == turn
                    && matches!(receipt["status"].as_str(), Some("completed" | "failed" | "interrupted")))
        });
        if ended { self.wait.abort_session_waits(&self.session); }
        ended
    }

    fn interrupt_active_turn(&mut self, turn: &str) -> Result<bool, String> {
        let response = self.request("turn/interrupt", json!({"threadId":self.thread,"turnId":turn}))?;
        if self.shared_rpc.is_some() && response["turnId"] == turn && response["remoteConfirmed"] == true {
            self.finish("interrupted", None);
        }
        let deadline = Instant::now() + Duration::from_secs(6);
        while self.turn.is_some() && Instant::now() < deadline {
            if self.shared_rpc.is_some() {
                self.last_shared_poll = Instant::now() - Duration::from_secs(1);
                self.poll_shared_owner();
                if self.turn.is_none() { break; }
            }
            if let Some(rpc) = self.rpc.as_ref() {
                if let Ok(Ok(value)) = rpc.frames.recv_timeout(Duration::from_millis(100)) {
                    self.reader_frame(value);
                }
            } else {
                break;
            }
        }
        Ok(self.turn.is_none())
    }

    fn stop_active(&mut self)->Result<Value,String>{
        // Cancelling a queued local intent does not stop a desktop-only turn.
        // Keep that distinction in the public receipt instead of claiming it
        // was interrupted when we have no accepted local turn to target.
        let mut remote_confirmed=self.turn.is_some() || !self.shared_busy;
        if let Some(turn)=self.turn.clone(){
            if !self.interrupt_active_turn(&turn)? {
                remote_confirmed=false;self.rpc=None;self.ready=false;self.finish("interrupted",None);
            }
        }
        #[cfg(any(windows, target_os = "macos"))]
        if self.shared_rpc.is_none() { self.rpc=None;self.ready=false; }
        self.pending.clear();self.wait.abort_session_waits(&self.session);self.wait.end_replying(&self.session);
        self.state("idle");crate::platforms::chatgpt_desktop::dispatch_queued_phone_replies();
        Ok(json!({"ok":true,"engine":"chatgpt","transport":"silent","stopped":true,"localStopped":true,"remoteConfirmed":remote_confirmed}))
    }
    fn save_text(&mut self,force:bool){
        if self.text_dirty && (force||self.last_flush.elapsed()>=Duration::from_millis(100)) && self.turn.is_some() && !self.text.is_empty(){
            // A Linger wait carries the complete visible answer. Commentary
            // deltas must not overwrite that answer after the tool has mounted.
            if self.wait.pending_request_ids(&self.session).is_empty(){let _=self.app.state::<Store>().op_settle_turn_assistant(&self.session,self.text.clone());crate::bridge::request_state_push();}
            self.text_dirty=false;self.last_flush=Instant::now();
        }
    }
    fn interrupt_invalid_review(&mut self) {
        let (Some(turn), Some(dispatch)) = (self.turn.clone(), self.dispatch.clone()) else { return };
        let reason = review_evidence::INVALID_READ_FAILURE;
        let store = self.app.state::<Store>();
        if let Err(error) = store.mutate_sessions(|data| {
            if let Some(receipt) = data.sessions.iter_mut().find(|s| s.id == self.session)
                .and_then(|s| s.extra.get_mut("chatgptNativeReceipt"))
                .filter(|r| r["turnId"] == turn && r["workflowDispatchId"] == dispatch)
            {
                receipt["reviewEvidenceReadFailure"] = json!(reason);
                receipt["reviewEvidenceRetryable"] = json!(self.review_read_failures.retryable());
            }
        }) {
            eprintln!("[workflow] failed to persist evidence read failure: {error}");
        }
        let _ = self.request("turn/interrupt", json!({"threadId":self.thread, "turnId":turn}));
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.turn.as_deref() == Some(&turn) && Instant::now() < deadline {
            let Some(rpc) = self.rpc.as_ref() else { break };
            match rpc.frames.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(frame)) => self.reader_frame(frame),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ => break,
            }
        }
        if self.turn.as_deref() != Some(&turn) { return; }
        // Acknowledging an interrupt is not proof that execution ended. Only
        // an exact native terminal notification or terminal history row is.
        let history = self.request("thread/turns/list", json!({"threadId":self.thread,"limit":1,
            "sortDirection":"desc","itemsView":"summary"}));
        if self.turn.as_deref() != Some(&turn) { return; }
        if let Ok(page) = history {
            if let Some(row) = page["data"].as_array().into_iter().flatten().find(|r| r["id"] == turn) {
                if let Some(status @ ("completed" | "interrupted" | "failed")) = row["status"].as_str() {
                    self.finish_observed(status, row.get("error"));
                    return;
                }
            }
        }
        self.failure("评审分页调用连续失败，已请求停止；当前回合结束状态待核对", true);
    }

    fn finish_observed(&mut self, status: &str, error: Option<&Value>) {
        if self.workflow_review && self.review_read_failures.tripped() && self.turn.is_some() {
            let reason = review_evidence::INVALID_READ_FAILURE;
            let dispatch = self.dispatch.take();
            self.finish(status, Some(&json!({"message":reason})));
            // Keep the SDK's observed terminal status on its own receipt.
            // The workflow failed to read evidence, regardless of that status.
            if self.review_read_failures.retryable_terminal(status) && !self.stopping {
                crate::workflows::runtime::native_page_interrupted(&self.session, dispatch.as_deref(), reason);
            } else {
                crate::workflows::runtime::native(&self.session, dispatch.as_deref(),
                    crate::workflows::adapter::EvidenceKind::TransportFailed, reason);
            }
        } else {
            self.finish(status, error);
        }
    }
    fn finish(&mut self,status:&str,error:Option<&Value>){
        if self.turn.is_some(){self.wait.drop_parked_waits(&self.session);}
        self.save_text(true);
        let Some(turn)=self.turn.take()else{return;};
        *self.busy.lock().unwrap()=false;
        let app=self.app.clone();let store=app.state::<Store>();
        // Some terminal frames omit the detail already sent in a non-retrying
        // error event. Only reuse the receipt for this exact turn.
        let error = error.filter(|value| !value.is_null());
        let recorded = if status == "failed" && error.is_none() {
            store.read(|d| d.sessions.sessions.iter().find(|s| s.id == self.session)
                .and_then(|s| s.extra.get("chatgptNativeReceipt"))
                .filter(|r| r["turnId"] == turn).and_then(|r| r.get("error")).cloned())
        } else { None };
        let error = error.or(recorded.as_ref());
        let quota_failure = status == "failed" && self.shared_rpc.is_none() && error.is_some_and(writer_handoff::quota_failure);
        let quota_account = if quota_failure {
            self.rpc.as_ref().and_then(|rpc| rpc.account.as_ref())
        } else { None };
        let quota_account_label = if quota_failure {
            self.account_binding
                .as_ref()
                .and_then(|b| b["id"].as_str())
                .and_then(|id| crate::client_accounts::profile_label_by_id(&store, id))
                .filter(|s| !s.trim().is_empty())
        } else { None };
        if status=="failed"{
            // An accepted continuation can hit the very same limit again.
            // Allow an identical warning only for the matching native turn.
            let _ = store.op_settle_turn_assistant_if(&self.session, quota_resume::failure_notice_for_account(error, quota_account_label.as_deref()),
                quota_failure, |messages| !quota_failure || messages.iter().rev().find(|m| m.role == "user")
                    .is_some_and(|m| m.extra.get("chatgptNativeTurnId").and_then(Value::as_str) == Some(&turn)
                        && m.extra.get("chatgptNativeThreadId").and_then(Value::as_str) == Some(&self.thread)));
        }
        let limit = store.read(|d| d.settings.max_messages as usize);
        let has_queued = crate::platforms::chatgpt_desktop::has_queued_phone_replies(&self.session);
        let settled = store.mutate_sessions(|d| {
            let s = d.sessions.iter_mut().find(|s|s.id==self.session)?;
            if status=="completed" {
                if let Some(start)=s.messages.iter().rposition(|m| m.role=="user" && m.extra.get("chatgptNativeTurnId").and_then(Value::as_str)==Some(turn.as_str())) {
                    if let Some(message)=s.messages[start+1..].iter_mut().take_while(|m|m.role!="user")
                        .filter(|m|m.role=="assistant" && !m.body.is_empty()).last() {
                        message.extra.insert("chatgptNativeTurnId".into(),json!(turn));
                    }
                }
            }
            if let Some(r) = s.extra.get_mut("chatgptNativeReceipt").filter(|r| r["turnId"] == turn) {
                r["status"] = json!(status);
                r["finishedAt"] = json!(crate::store::now_ms());
                if let Some(error) = error.filter(|v| !v.is_null()) { r["error"] = error.clone(); }
                if let Some(account) = quota_account { r["quotaAccount"] = json!(account); }
                if let Some(label) = quota_account_label.as_deref() { r["quotaAccountLabel"] = json!(label); }
                if self.stopping && (status == "interrupted" || quota_failure) {
                    r["stopRequested"] = json!(true);
                }
                if status == "interrupted" {
                    append_interruption_notice(s, limit);
                }
            }
            s.extra.insert("chatgptNativeState".into(),json!(status));
            let mut enrolled_recovery = None;
            if status == "failed" && self.dispatch.is_none() && !self.stopping {
                quota_resume::mark_fresh(s, self.account_binding.as_ref());
                if quota_failure && self.shared_rpc.is_none() && self.pending.is_empty() {
                    enrolled_recovery = task_recovery::enroll_on_quota_failure(store.dir(), s, has_queued);
                }
            }
            let quota_event = if quota_failure && self.dispatch.is_none() && !s.messages.iter().rev().find(|m| m.role == "user")
                .is_some_and(|m| m.extra.contains_key("workflowDispatchId")) {
                bound_quota_event(s, &turn)
            } else { None };
            Some((enrolled_recovery, quota_event))
        });
        if status == "completed" {
            task_recovery::on_target_turn_completed(&store, &self.session);
        }
        self.pending.clear();self.wait.end_replying(&self.session);publish_observed(&self.session,Value::Null,false,self.shared_busy,self.shared_since,None);
        if let Ok(Some((enrolled_recovery, quota_event))) = settled {
            if let Some((sid, pid)) = enrolled_recovery {
                // Enrolled task recovery handles a single coordinated probe round
                // (including optional new-session default update when `automatic` is ON).
                task_recovery::schedule_check(app.clone(), sid, pid, 0);
            } else if let Some(event) = quota_event {
                let handle = app.clone();
                let _ = std::thread::Builder::new().name("codex-account-quota".into()).spawn(move || {
                    // A confirmed exhaustion can affect subsequent drafts. This worker owns no
                    // actor, turn, history or pending send and cannot resend the failed request.
                    let _ = crate::client_accounts::exhausted(&handle.state::<Store>(), &event);
                    crate::bridge::request_state_push();
                });
            }
        }
        let workflow_quota = status == "failed" && error.is_some_and(writer_handoff::quota_failure);
        let failure = workflow_quota.then(|| {
            crate::workflows::adapter::DeliveryFailure::QuotaExhausted {
                account_id: None,
                reason: "usage_limit_exceeded".into(),
                reset_at_ms: None,
            }
        });
        let kind=if status=="completed"{crate::workflows::adapter::EvidenceKind::NativeTurnSettled}else if status=="failed"{crate::workflows::adapter::EvidenceKind::TransportFailed}else{crate::workflows::adapter::EvidenceKind::Disconnected};
        let wf_body = if status == "failed" && self.text.trim().is_empty() {
            error.and_then(|e| e["message"].as_str()).unwrap_or(&self.text)
        } else {
            &self.text
        };
        crate::workflows::runtime::native_turn_with_failure(&self.session,self.dispatch.as_deref(),kind,wf_body,failure);
        crate::platforms::chatgpt_desktop::dispatch_queued_phone_replies();
    }
    fn unresolved_receipt(&self)->bool{
        self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|s.extra.get("chatgptNativeReceipt")).is_some_and(|r|matches!(r["status"].as_str(),Some("sending"|"unknown"|"accepted"))))
    }
    fn unresolved_shared_receipt(&self)->bool{
        self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session)
            .and_then(|s|s.extra.get("chatgptNativeReceipt")).is_some_and(|r|r["ownerKind"]=="shared" && r["localStopped"]!=true
                && matches!(r["status"].as_str(),Some("sending"|"unknown"|"accepted"))))
    }
    fn failure(&mut self,error:&str,uncertain:bool){
        // An unsuccessful resume did not send a turn. Do not overwrite a
        // desktop answer or clear its live MCP wait with a guessed failure.
        if error.starts_with(WRITER_CONFLICT) && !self.app.state::<Store>().read(|d|d.sessions.sessions.iter()
            .find(|s|s.id==self.session).is_some_and(|s|writer_handoff::unsettled(&s.extra))) {
            let _=self.metadata("chatgptNativeState",json!("writerConflict"));
            let _=self.metadata("chatgptNativeError",json!({"message":error,"uncertain":false,"at":crate::store::now_ms()}));
            publish(&self.session,Value::Null,false,Some(error));return;
        }
        let uncertain=uncertain||self.unresolved_receipt();
        if uncertain{self.dispatch=crate::workflows::runtime::user_dispatch(&self.app.state::<Store>(),&self.session).or(self.dispatch.take());}
        if uncertain{
            let _=self.metadata("chatgptNativeState",json!("uncertain"));
            let app=self.app.clone();let store=app.state::<Store>();
            let current=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).and_then(|s|{
                let receipt=s.extra.get("chatgptNativeReceipt")?;
                let user=s.messages.iter().rev().find(|m|m.role=="user")?;
                let owned=receipt["clientUserMessageId"].is_string() && user.extra.get("chatgptClientUserMessageId")==receipt.get("clientUserMessageId")
                    || receipt["turnId"].is_string() && user.extra.get("chatgptNativeTurnId")==receipt.get("turnId")
                        && user.extra.get("chatgptNativeThreadId").and_then(Value::as_str)==Some(self.thread.as_str());
                owned.then(||s.messages.iter().rev().take_while(|m|m.role!="user").find(|m|m.role=="assistant").map(|m|m.body.clone()).unwrap_or_default())
            }));
            // A lost ACK may precede the local user bubble. Feedback then
            // belongs in transport metadata, never on an older answer.
            if let Some(existing)=current{
                let note=format!("⚠️ 静默连接已中断：{}。本轮状态待核对，未自动重发。",error.chars().take(400).collect::<String>());
                let body=if existing.contains(&note){existing}else if existing.is_empty(){note}else{format!("{existing}\n\n{note}")};
                let _=store.op_settle_turn_assistant(&self.session,body);
            }
        }
        let _=self.metadata("chatgptNativeError",json!({"message":error,"uncertain":uncertain,"at":crate::store::now_ms()}));
        *self.busy.lock().unwrap()=false;
        self.wait.end_replying(&self.session);
        publish(&self.session,Value::Null,false,Some(error));
        if self.dispatch.is_some(){let kind=if uncertain{crate::workflows::adapter::EvidenceKind::Disconnected}else{crate::workflows::adapter::EvidenceKind::TransportFailed};crate::workflows::runtime::native_turn(&self.session,self.dispatch.as_deref(),kind,error);}
    }
    fn reader_frame(&mut self,value:Value){
        // After writer handoff the SDK may replay an old terminal notification
        // for this exact turn. Its responses remain useful to read-only RPCs,
        // but only the shared owner can publish turn/items/settings events.
        // Keep this role when that owner's socket is temporarily disconnected.
        if self.rpc_is_reader && value["method"].is_string(){return;}
        self.frame(value);
    }
    fn frame(&mut self,value:Value){
        if value["id"].is_null() && value["params"]["threadId"] == self.thread {
            super::chatgpt_lifecycle::native_notification(&self.app, &self.wait, &self.session, &value);
        }
        if value["method"].is_null(){
            if let Some(id)=value["id"].as_u64(){
                if self.pending_send.as_ref().is_some_and(|p|p.0==id){
                    if let Ok(result)=rpc_result(value.clone()){
                        if let Some(turn)=result["turn"]["id"].as_str(){
                            let receipt=self.pending_send.take().unwrap().1;
                            if self.accept(&receipt,turn).is_ok(){let buffered=std::mem::take(&mut self.pre_ack);for frame in buffered{self.frame(frame);}}
                        }
                    }
                }else if self.cached.len()<64{self.cached.insert(id,value);}
            }return;
        }
        if self.pending_send.is_some() && self.turn.is_none() && value["params"]["threadId"]==self.thread{
            if self.pre_ack.len()<256{self.pre_ack.push(value);}else{self.failure("静默引擎受理前事件过多，等待历史核对",true);}
            return;
        }
        if !value["id"].is_null(){
            // Recovery receives the owner's requests before the readTurn RPC
            // proves which local delivery owns them. Replay only after accept.
            if self.turn.is_none() && self.rpc_is_reader && self.unresolved_shared_receipt() && value["params"]["threadId"]==self.thread{
                if self.pre_ack.len()<256{self.pre_ack.push(value);}else{self.failure("共享回合待核对的交互过多",true);}
                return;
            }
            self.server_request(value);return;
        }
        let method=value["method"].as_str().unwrap_or("");let p=&value["params"];
        crate::session_autonomy_runtime::native_event(&self.session,&self.thread,self.turn.as_deref(),method,p);
        if p.get("threadId").and_then(Value::as_str).is_some_and(|t|t!=self.thread){return;}
        match method{
            "linger/sharedSnapshot"=>{
                self.shared_busy=p["active"]==true;
                self.shared_observed=self.shared_busy;
                self.shared_since=if !self.shared_busy{0}else{p["since"].as_i64().filter(|at|*at>0)
                    .unwrap_or_else(||if self.shared_since>0{self.shared_since}else{crate::store::now_ms()})};
                let settings=&p["threadSettings"];
                let changed=self.app.state::<Store>().read(|d|d.sessions.sessions.iter().find(|s|s.id==self.session).is_some_and(|s|
                    settings["model"].is_string()&&s.extra.get("chatgptAppliedModel")!=settings.get("model") ||
                    settings["effort"].is_string()&&s.extra.get("chatgptAppliedEffort")!=settings.get("effort") ||
                    settings["serviceTier"].as_str().is_some_and(|tier|s.extra.get("chatgptAppliedServiceTier").and_then(Value::as_str)!=Some(if tier=="default"{"standard"}else{tier}))));
                if changed{self.record_settings(settings);}
                self.publish_pending();
            },
            "linger/observedRequests" if self.shared_rpc.is_some() && self.rpc_is_reader && self.turn.is_none() && !self.unresolved_shared_receipt()=>{
                let turn=p["turnId"].as_str();let requests=p["requests"].as_array().cloned().unwrap_or_default();
                self.pending.retain(|entry|entry.card["observed"]!=true || requests.iter().any(|r|r["id"]==entry.id));
                if let Some(turn)=turn{
                    for request in requests{
                        let params=&request["params"];
                        if params["threadId"]!=self.thread || params["turnId"].as_str().is_some_and(|id|id!=turn) || self.pending.iter().any(|r|r.id==request["id"]){continue;}
                        let method=request["method"].as_str().unwrap_or("");
                        if let Some(mut card)=decision_card(method,params,&format!("silent:{}:{}",self.decision_generation,request["id"])){
                            if method=="item/fileChange/requestApproval"{card=file_change_card(card,params,file_change_key(params).and_then(|key|self.file_changes.get(&key)));}
                            card["observed"]=json!(true);card["ownerId"]=p["ownerId"].clone();card["observedTurnId"]=json!(turn);
                            self.pending.push_back(Pending{id:request["id"].clone(),method:method.into(),params:params.clone(),card});
                        }
                    }
                }
                self.state(if self.pending.is_empty(){"idle"}else{"waitingUser"});
            },
            "thread/settings/updated"=>self.record_settings(&p["threadSettings"]),
            "item/started"|"item/completed" if p["item"]["type"]=="fileChange"=>self.file_change(p,false),
            "item/fileChange/patchUpdated"=>self.file_change(p,true),
            "item/started"|"item/agentMessage/delta" if self.turn.is_some() && p["turnId"].as_str()==self.turn.as_deref()=>{
                task_recovery::on_target_turn_started(&self.app.state::<Store>(), &self.session);
                if method=="item/agentMessage/delta"{if let Some(id)=p["itemId"].as_str(){self.last_agent_item=Some(id.into());}}
                if let Some(text)=self.final_stream.record(method,p){self.text=text;self.text_dirty=true;self.save_text(false);}
            },
            "item/completed" if self.turn.is_some() && p["turnId"].as_str()==self.turn.as_deref()=>{
                if p["item"]["type"]=="agentMessage"{if let Some(id)=p["item"]["id"].as_str(){self.last_agent_item=Some(id.into());}if let Some(text)=self.final_stream.record(method,p){self.text=text;self.text_dirty=true;self.save_text(true);}}
                if p["item"]["type"]=="mcpToolCall" && p["item"]["server"]=="linger" && p["item"]["tool"].as_str().is_some_and(|t|t.ends_with("wait_for_user_input")){
                    self.text.clear();self.text_dirty=false;self.final_stream=FinalAnswerStream::default();self.dispatch=crate::workflows::runtime::user_dispatch(&self.app.state::<Store>(),&self.session);
                    crate::platforms::chatgpt_desktop::dispatch_queued_phone_replies();
                }
            },
            "error" if self.turn.is_some() && p["turnId"].as_str()==self.turn.as_deref() && p["willRetry"]!=true=>{
                let _=self.app.state::<Store>().mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==self.session){if let Some(r)=s.extra.get_mut("chatgptNativeReceipt"){if r["turnId"].as_str()==self.turn.as_deref(){r["error"]=p["error"].clone();}}});
            },
            "turn/completed" if p["turn"]["id"].as_str()==self.turn.as_deref()=>{
                let status = p["turn"]["status"].as_str();
                if self.review_read_failures.tripped()
                    && (p["threadId"] != self.thread || !matches!(status, Some("completed" | "interrupted" | "failed")))
                {
                    return;
                }
                self.finish_observed(status.unwrap_or("failed"), p["turn"].get("error"));
            }
            "serverRequest/resolved"=>{
                let id=&p["requestId"];self.pending.retain(|r|r.id!=*id);
                self.pre_ack.retain(|frame|frame["id"]!=*id || !frame["method"].is_string());
                self.state(if self.turn.is_some(){"running"}else{"idle"});
            },
            _=>{},
        }
    }
    fn server_request(&mut self,value:Value){
        let method=value["method"].as_str().unwrap_or("");let p=&value["params"];
        if self.turn.is_none() || p["threadId"]!=self.thread || (p.get("turnId").and_then(Value::as_str).is_some() && p["turnId"].as_str()!=self.turn.as_deref()){
            if !self.rpc_is_reader{let _=self.rpc.as_mut().map(|r|r.write(&json!({"id":value["id"],"error":{"code":-32601,"message":"Request is not owned by this Linger turn"}})));}return;
        }
        if self.workflow_review {
            let response = if method == "item/tool/call" {
                // While interrupt is pending, leave further calls suspended. A
                // tool loop cannot consume more evidence or issue new requests.
                if self.review_read_failures.tripped() { return; }
                let (result, outcome) = review_evidence::respond(
                    p, &self.thread, self.turn.as_deref(), self.dispatch.as_deref(),
                    |dispatch, offset, length| crate::workflows::runtime::read_review_evidence(&self.session, dispatch, offset, length),
                );
                if self.dispatch.is_some() && p["turnId"].as_str() == self.turn.as_deref() {
                    self.review_read_failures.record(outcome);
                }
                json!({"id":value["id"],"result":result})
            } else {
                match decision_response(method, p, "decline", None) {
                    Ok(denial) => json!({"id":value["id"],"result":denial}),
                    Err(_) => json!({"id":value["id"],"error":{"code":-32601,"message":"Workflow review cannot use this tool"}}),
                }
            };
            if let Some(rpc) = &mut self.rpc { let _ = rpc.write(&response); }
            return;
        }
        if let Some(mut card)=decision_card(method,p,&format!("silent:{}:{}",self.decision_generation,value["id"])){
            if method=="item/fileChange/requestApproval"{card=file_change_card(card,p,file_change_key(p).and_then(|key|self.file_changes.get(&key)));}
            if !self.pending.iter().any(|r|r.id==value["id"]){self.pending.push_back(Pending{id:value["id"].clone(),method:method.into(),params:p.clone(),card});}
            self.state("waitingUser");
        }else{
            if method=="mcpServer/elicitation/request" && self.turn.is_some(){
                let _=self.app.state::<Store>().op_settle_turn_assistant(&self.session,"⚠️ 此工具表单类型当前不支持，未自动批准；请取消该操作或改用受支持的表单。".into());
            }
            if !self.rpc_is_reader{let _=self.rpc.as_mut().map(|r|r.write(&json!({"id":value["id"],"error":{"code":-32601,"message":"Unsupported interactive request in Linger silent channel"}})));}
        }
    }
    fn file_change(&mut self,p:&Value,patch:bool){
        let params=if patch{p.clone()}else{json!({"threadId":p["threadId"],"turnId":p["turnId"],"itemId":p["item"]["id"]})};
        let Some(key)=file_change_key(&params)else{return;};
        if key.0!=self.thread || Some(key.1.as_str())!=self.turn.as_deref(){return;}
        if !self.file_changes.contains_key(&key) && self.file_changes.len()>=FILE_HISTORY_ITEMS{return;}
        let changes=if patch{&p["changes"]}else{&p["item"]["changes"]};
        let status=if patch{self.file_changes.get(&key).and_then(|r|r["status"].as_str()).unwrap_or("inProgress")}else{p["item"]["status"].as_str().unwrap_or("unknown")};
        let encoded=serde_json::to_vec(changes).unwrap_or_default();
        let revision=format!("{:x}",Sha256::digest(serde_json::to_vec(&json!({"key":key,"changes":changes,"status":status})).unwrap_or_default()));
        if self.file_changes.get(&key).is_some_and(|r|r["revision"]==revision){return;}
        let retained=self.file_changes.iter().filter(|(k,_)|*k!=&key).map(|(_,r)|r["bytes"].as_u64().unwrap_or(0) as usize).sum::<usize>();
        let bounded=encoded.len()<=FILE_ITEM_BYTES && retained+encoded.len()<=FILE_HISTORY_BYTES;
        let now=crate::store::now_ms();
        let created=self.file_changes.get(&key).and_then(|r|r["createdAt"].as_str()).map(str::to_owned)
            .unwrap_or_else(||crate::mirror::model::ms_to_iso_utc(now));
        let mut record=json!({"source":"sdk","threadId":key.0,"turnId":key.1,"itemId":key.2,"status":status,
            "revision":revision,"createdAt":created,"updatedAt":now,"bytes":if bounded{encoded.len()}else{0},
            "changes":if bounded{changes.clone()}else{Value::Null},"previewError":if bounded{""}else{"修改详情超过本地预览缓存上限，未保存完整差异，暂不能确认；仍可拒绝"}});
        let preview=file_change_card(json!({"bubbleId":"record","allowAccept":true}),&params,Some(&record));
        record["previewComplete"]=preview["previewComplete"].clone();
        let record_id=format!("native-file-{:x}",Sha256::digest(serde_json::to_vec(&key).unwrap_or_default()));
        self.file_changes.insert(key,record.clone());
        let result=self.app.state::<Store>().mutate_sessions(|d|if let Some(s)=d.sessions.iter_mut().find(|s|s.id==self.session){
            let history=s.extra.entry("chatgptNativeFileChanges").or_insert_with(||json!({}));
            if let Some(items)=history.as_object_mut(){
                items.insert(record_id,record);
                while items.len()>FILE_HISTORY_ITEMS || items.values().map(|v|v["bytes"].as_u64().unwrap_or(0) as usize).sum::<usize>()>FILE_HISTORY_BYTES{
                    let Some(oldest)=items.iter().min_by_key(|(_,v)|v["updatedAt"].as_i64().unwrap_or(0)).map(|(id,_)|id.clone())else{break;};
                    items.remove(&oldest);
                }
            }
        });
        if let Err(error)=result{
            if let Some(key)=file_change_key(&params){if let Some(record)=self.file_changes.get_mut(&key){record["previewError"]=json!(format!("修改详情未能持久化，暂不能确认：{error}"));}}
        }
        for pending in &mut self.pending{
            if pending.method=="item/fileChange/requestApproval" && file_change_key(&pending.params)==file_change_key(&params){
                if let Some(card)=decision_card(&pending.method,&pending.params,&format!("silent:{}:{}",self.decision_generation,pending.id)){
                    pending.card=file_change_card(card,&pending.params,file_change_key(&pending.params).and_then(|key|self.file_changes.get(&key)));
                }
            }
        }
        if !self.pending.is_empty(){self.state("waitingUser");}else{crate::bridge::request_state_push();}
    }
    fn inspect_decision(&mut self,bubble:&str)->Result<Value,String>{
        let Some(p)=self.pending.iter().find(|p|p.card["bubbleId"]==bubble)else{return Ok(json!({"state":"resolved","authoritative":true}));};
        if self.shared_rpc.is_some(){let params=json!({"threadId":self.thread,"requestId":p.id,"requestMethod":p.method,"requestParams":p.params});return self.request("linger/decisionStatus",params);}
        Ok(json!({"state":"pending","authoritative":false,"connected":self.rpc.is_some()}))
    }
    fn answer(&mut self,bubble:&str,kind:&str,action:&str,answers:Option<&Value>)->Result<Value,String>{
        self.check_bound_account()?;
        let index=self.pending.iter().position(|p|p.card["bubbleId"]==bubble && p.card["kind"]==kind).ok_or("决策已过期或类型不匹配")?;
        let p=&self.pending[index];
        if p.method=="item/fileChange/requestApproval" && action=="accept"{
            let current=file_change_card(decision_card(&p.method,&p.params,&format!("silent:{}:{}",self.decision_generation,p.id)).ok_or("文件审批已失效")?,&p.params,file_change_key(&p.params).and_then(|key|self.file_changes.get(&key)));
            if current["bubbleId"]!=bubble{return Err("文件修改预览已更新，请重新查看后确认".into());}
            if current["previewComplete"]!=true || current["allowAccept"]!=true{return Err(current["previewError"].as_str().filter(|s|!s.is_empty()).unwrap_or("文件修改详情不完整，暂不能确认；仍可拒绝").into());}
        }
        if action == "accept" && p.card["allowAccept"] == false {
            return Err("此请求在 Linger 中无法批准，请核对原请求".into());
        }
        let response=decision_response(&p.method,&p.params,action,answers)?;
        let id=p.id.clone();let method=p.method.clone();let params=p.params.clone();let observed_turn=p.card.get("observedTurnId").cloned();
        if self.shared_rpc.is_some(){
            let ack=self.request("linger/answerDecision",json!({"threadId":self.thread,"requestId":id,"requestMethod":method,"requestParams":params,"observedTurnId":observed_turn,"response":response}))?;
            if ack["accepted"]!=true||ack["requestId"]!=id{return Err("原执行方尚未确认接受此决策，请核对原端状态".into());}
        }else{self.rpc.as_mut().ok_or("原生决策连接已关闭")?.write(&json!({"id":id,"result":response}))?;}
        self.pending.retain(|p|p.card["bubbleId"]!=bubble);self.state(if self.turn.is_some(){"running"}else{"idle"});Ok(json!({"ok":true,"status":if self.shared_rpc.is_some(){"accepted"}else{"written"},"receiptLevel":if self.shared_rpc.is_some(){"native-owner-ack"}else{"pipe"}}))
    }
}

impl Drop for Actor { fn drop(&mut self){self.shared_rpc=None;self.rpc=None;} }

#[derive(Clone,Copy,PartialEq,Eq)]
enum WaitResultMatch{Missing,Matched,Foreign}
fn wait_result_match(result:&Value,wanted:&str,session:&str)->WaitResultMatch{
    let mut bodies=Vec::new();
    if result["structuredContent"].is_object(){bodies.push(result["structuredContent"].clone());}
    // MCP's standard text content may contain the same typed result object.
    // Never search user text or arbitrary descendants for a request identifier.
    for content in result["content"].as_array().into_iter().flatten().filter(|v|v["type"]=="text"){
        if let Some(body)=content["text"].as_str().and_then(|text|serde_json::from_str::<Value>(text).ok()).filter(Value::is_object){bodies.push(body);}
    }
    let mut found=WaitResultMatch::Missing;
    for body in bodies{
        if body["requestId"].as_str()!=Some(wanted){continue;}
        if body["sessionId"].as_str()!=Some(session){return WaitResultMatch::Foreign;}
        found=WaitResultMatch::Matched;
    }
    found
}
fn history_text_for_user(turn:&Value,thread:&str,session:&str,client:&str,latest:Option<&Message>,ledger:&Value)->Result<Option<(String,String)>,String>{
    let terminal=turn["status"]=="completed";
    let missing=||"原生回合已结束，但缺少当前用户段的完整回复锚点；保留正文并等待核对，未自动重发".to_owned();
    let Some(items)=turn["items"].as_array()else{return if terminal{Err(missing())}else{Ok(None)};};
    let Some(latest)=latest else{return if terminal{Err(missing())}else{Ok(None)};};
    let initial=latest.extra.get("chatgptClientUserMessageId").and_then(Value::as_str)==Some(client);
    let mut wait_boundary=None;
    let boundary=if initial{
        items.iter().position(|item|item["type"]=="userMessage" && (item["clientId"]==client||item["clientUserMessageId"]==client||item["id"]==client))
    }else{
        let delivery=latest.extra.get("chatgptNativeDeliveryId").and_then(Value::as_str).unwrap_or("");
        let accepted=&ledger[delivery];
        let anchored=latest.extra.get("chatgptNativeThreadId").and_then(Value::as_str)==Some(thread)
            && latest.extra.get("chatgptNativeTurnId")==turn.get("id")
            && accepted["status"]=="accepted" && accepted["channel"]=="mcp" && accepted["messageId"]==latest.id
            && accepted["threadId"]==thread && accepted["turnId"]==turn["id"];
        if !anchored{return if terminal{Err(missing())}else{Ok(None)};}
        if let Some(request)=accepted["requestId"].as_str(){
            for (index,item) in items.iter().enumerate().filter(|(_,item)|item["type"]=="mcpToolCall" && item["server"]=="linger" && item["tool"]=="wait_for_user_input"){
                match wait_result_match(&item["result"],request,session){
                    WaitResultMatch::Matched=>wait_boundary=Some(index),
                    WaitResultMatch::Foreign=>return Err("原生等待结果的会话标识不匹配；保留正文并等待核对，未自动重发".into()),
                    WaitResultMatch::Missing=>{},
                }
            }
        }
        wait_boundary
    };
    let Some(boundary)=boundary else{return if terminal{Err(missing())}else{Ok(None)};};
    let mut visible=None;
    for (index,item) in items.iter().enumerate().skip(boundary+1){
        if final_agent_message(item){
            if let Some(text)=item["text"].as_str().filter(|text|!text.is_empty()){visible=Some((text.to_owned(),item["id"].as_str().unwrap_or("").to_owned()));}
        }else if item["type"]=="mcpToolCall" && item["server"]=="linger" && (initial||wait_boundary.is_some_and(|boundary|index>boundary))
            && item["tool"].as_str().is_some_and(|tool|tool.ends_with("wait_for_user_input")){
            let parsed=item["arguments"].as_str().and_then(|raw|serde_json::from_str::<Value>(raw).ok());
            let args=parsed.as_ref().unwrap_or(&item["arguments"]);
            if args["sessionId"]==session{if let Some(text)=args["message"].as_str().filter(|text|!text.is_empty()){visible=Some((text.to_owned(),item["id"].as_str().unwrap_or("").to_owned()));}}
        }
    }
    if visible.is_none() && terminal{Err(missing())}else{Ok(visible)}
}

fn file_change_key(p:&Value)->Option<(String,String,String)>{
    let field=|key:&str|p[key].as_str().filter(|s|!s.is_empty()&&s.len()<=512).map(str::to_owned);
    Some((field("threadId")?,field("turnId")?,field("itemId")?))
}

fn file_change_card(mut card:Value,p:&Value,record:Option<&Value>)->Value{
    let key=file_change_key(p);
    let record=record.filter(|r|file_change_key(r)==key && key.is_some());
    let mut error=record.and_then(|r|r["previewError"].as_str()).unwrap_or("").to_owned();
    let changes=record.and_then(|r|r["changes"].as_array());
    if changes.is_none_or(|changes|changes.is_empty()) && error.is_empty(){error="尚未收到此文件修改的完整路径和差异，暂不能确认；仍可拒绝".into();}
    let mut command=String::new();
    if let Some(root)=p["grantRoot"].as_str().filter(|s|!s.is_empty()){command.push_str(&format!("请求写入范围（本会话）：{root}\n\n"));}
    for change in changes.into_iter().flatten(){
        let path=change["path"].as_str().filter(|s|!s.trim().is_empty());
        let kind=change["kind"]["type"].as_str().filter(|kind|matches!(*kind,"add"|"delete"|"update"));
        let diff=change["diff"].as_str();
        let moved=change["kind"].get("move_path");
        if (path.is_none()||kind.is_none()||diff.is_none()||moved.is_some_and(|v|!v.is_null()&&!v.is_string())) && error.is_empty(){error="文件修改路径、类型或差异不完整，暂不能确认；仍可拒绝".into();}
        command.push_str(&format!("文件：{}\n修改类型：{}\n",path.unwrap_or("（缺少路径）"),kind.unwrap_or("（未知）")));
        if let Some(target)=moved.and_then(Value::as_str){command.push_str(&format!("移动到：{target}\n"));}
        match diff{
            Some("")=>command.push_str("（SDK 明确提供空文本 diff）"),
            Some(diff)=>{if diff.trim().is_empty(){command.push_str("（SDK diff 仅含空白字符，以下按原样展示）\n");}command.push_str(diff);},
            None=>command.push_str("（缺少完整差异）"),
        }
        command.push_str("\n\n");
    }
    if command.chars().count()>FILE_PREVIEW_CHARS{
        command=command.chars().take(FILE_PREVIEW_CHARS).collect();command.push_str("\n…（修改预览超过256,000字符，未显示全部内容）");
        error="修改预览超过256,000字符显示上限，暂不能确认；仍可拒绝".into();
    }
    let complete=error.is_empty() && changes.is_some_and(|v|!v.is_empty());
    let current=record.is_some_and(|r|r["status"]=="inProgress");
    if complete && !current{error="此文件修改步骤已结束或状态尚未确认，不能再次批准；仍可拒绝".into();}
    if command.trim().is_empty(){command=error.clone();}
    let revision=format!("{:x}",Sha256::digest(serde_json::to_vec(&json!({"key":key,"recordRevision":record.and_then(|r|r.get("revision")),"error":error,"command":command})).unwrap_or_default()));
    let bubble=card["bubbleId"].as_str().unwrap_or("").to_owned();
    card["bubbleId"]=json!(format!("{bubble}:file:{revision}"));card["chatgptTransport"]=json!("silent");
    card["threadId"]=p["threadId"].clone();card["turnId"]=p["turnId"].clone();card["itemId"]=p["itemId"].clone();
    card["previewComplete"]=json!(complete);card["previewError"]=json!(error);card["previewRevision"]=json!(revision);
    card["allowAccept"]=json!(card["allowAccept"]==true && complete && current);card["command"]=json!(command);
    card["changes"]=json!(changes);card
}

fn immutable_script(path:&Path,contents:&[u8])->Result<(),String>{
    if let Ok(existing)=fs::read(path){return if existing==contents{Ok(())}else{Err("静默MCP脚本缓存不匹配，未执行".into())};}
    let temporary=path.with_extension(format!("{}.tmp",crate::store::gen_id("write-")));
    let mut file=fs::OpenOptions::new().write(true).create_new(true).open(&temporary).map_err(|e|e.to_string())?;
    let result=(||{file.write_all(contents).and_then(|_|file.sync_all()).map_err(|e|e.to_string())?;drop(file);
        match fs::rename(&temporary,path){Ok(())=>Ok(()),Err(_) if fs::read(path).ok().as_deref()==Some(contents)=>Ok(()),Err(e)=>Err(e.to_string())}})();
    if temporary.exists(){let _=fs::remove_file(&temporary);}result
}

fn rpc_result(value:Value)->Result<Value,String>{
    if !value["error"].is_null(){
        let message=value["error"]["message"].as_str().unwrap_or("静默引擎拒绝请求");
        return Err(super::chatgpt_errors::workspace_routing_hint(message).unwrap_or(message).chars().take(500).collect());
    }
    Ok(value["result"].clone())
}
fn toml_string(value:&str)->String{serde_json::to_string(value).unwrap()}
fn native_mcp_overrides(
    workflow_review: bool,
    durable: bool,
    node: &Path,
    script: &Path,
    session: &str,
    portfile: &Path,
    cwd: &Path,
) -> Vec<String> {
    if workflow_review {
        return Vec::new();
    }
    let mut overrides = vec![
        "mcp_servers.linger.enabled=true".to_string(),
        format!("mcp_servers.linger.command={}", toml_string(&node.to_string_lossy())),
        format!("mcp_servers.linger.args=[{}]", toml_string(&script.to_string_lossy())),
        format!("mcp_servers.linger.env.LINGER_BIND_ID={}", toml_string(session)),
        "mcp_servers.linger.env.LINGER_CLIENT_ENGINE=\"chatgpt\"".into(),
        format!("mcp_servers.linger.env.LINGER_BRIDGE_PORT_FILE={}", toml_string(&portfile.to_string_lossy())),
        format!("mcp_servers.linger.env.WORKSPACE_FOLDER_PATHS={}", toml_string(&cwd.to_string_lossy())),
    ];
    if durable {
        overrides.push(r#"mcp_servers.linger.env.LINGER_RECONNECT_GIVE_UP_MS="0""#.into());
    }
    overrides
}
fn review_config_rejection(dispatch: &str, error: &str) -> Option<Value> {
    if delivery_unknown(error) || !(error.starts_with("[review_config] ") || error.starts_with("failed to load configuration:")) {
        return None;
    }
    Some(json!({"deliveryRejected":true, "dispatchId":dispatch,
        "error":format!("review_config_not_sent:{error}")}))
}

fn workflow_review_config(effective: &Value) -> Result<Value, String> {
    let config = effective["config"].as_object().ok_or("静默引擎没有返回评审工具配置")?;
    let mut servers = serde_json::Map::new();
    if let Some(configured) = config.get("mcp_servers").filter(|v| !v.is_null()) {
        for (name, entry) in configured.as_object().ok_or("无法确认评审会话的工具配置")? {
            let entry = entry.as_object().ok_or("无法确认评审会话的工具配置")?;
            let mut disabled = serde_json::Map::new();
            // Per-thread `config.mcp_servers` replaces CLI `-c mcp_servers.*` overrides
            // before merging with config.toml. Keep the transport key so servers defined
            // only via CLI overrides still deserialize as valid disabled MCP entries.
            let transport = match (entry.get("command"), entry.get("url")) {
                (Some(Value::String(cmd)), None | Some(Value::Null)) if !cmd.trim().is_empty() => "command",
                (None | Some(Value::Null), Some(Value::String(url))) if !url.trim().is_empty() => "url",
                _ => return Err(format!("MCP 服务 {name} 缺少有效且唯一的连接方式")),
            };
            disabled.insert(transport.into(), entry[transport].clone());
            if entry.get("required").and_then(Value::as_bool) == Some(true) {
                disabled.insert("required".into(), json!(false));
            }
            disabled.insert("enabled".into(), json!(false));
            servers.insert(name.clone(), Value::Object(disabled));
        }
    }
    Ok(json!({
        "mcp_servers": servers, "web_search":"disabled", "notify":[], "project_doc_max_bytes":0,
        // Escaping a control byte can expand a JSON page sixfold. The native
        // 3,000-token default truncates such tool results before model input.
        "tool_output_token_limit": 2 * crate::workflows::context::REVIEW_EVIDENCE_PAGE_BYTES,
        "features":{"apps":false,"plugins":false,"multi_agent":false,"multi_agent_v2":false,
            "browser_use":false,"browser_use_external":false,"computer_use":false,"hooks":false,
            "shell_tool":false,"unified_exec":false,
            "skill_mcp_dependency_install":false,"skip_host_skill_discovery":true}
    }))
}

fn confirm_workflow_review_inventory(inventory: &Value) -> Result<(), String> {
    if !inventory["data"].as_array().is_some_and(|servers| servers.iter().all(|s| s["runtimeStatus"] == "disabled")) {
        return Err(REVIEW_INVENTORY_UNCONFIRMED.into());
    }
    Ok(())
}

fn confirmed_workflow_review_permissions(response: &Value) -> Result<Value, String> {
    let sandbox = &response["sandbox"];
    let profile = &response["activePermissionProfile"];
    if response["approvalPolicy"] != "never" || sandbox["type"] != "readOnly"
        || sandbox.get("networkAccess").is_some_and(|n| n != false)
        || (!profile.is_null() && profile["id"] != ":read-only") {
        return Err("[native_permissions_unconfirmed] 静默引擎未确认只读评审权限，本次未发送".into());
    }
    Ok(json!({"activePermissionProfile":profile, "sandbox":sandbox, "approvalPolicy":"never"}))
}

fn confirmed_preserved_permissions(response:&Value,expected:&Value)->Result<Value,String>{
    let actual=json!({"activePermissionProfile":response["activePermissionProfile"],"sandbox":response["sandbox"],"approvalPolicy":response["approvalPolicy"]});
    if expected["sandbox"].is_null() || expected["approvalPolicy"].is_null() || actual!=*expected {
        return Err("[native_permissions_unconfirmed] 原权限配置未被完整保留，托管本次未发送".into());
    }
    Ok(actual)
}
fn confirmed_full_access(response:&Value)->Result<Value,String>{
    let profile=&response["activePermissionProfile"];
    if response["approvalPolicy"]!="never" || response["sandbox"]["type"]!="dangerFullAccess"
        || (!profile.is_null() && profile["id"]!=":danger-full-access") {
        return Err("[native_permissions_unconfirmed] 静默引擎未确认完全授权，本次未发送；需要 dangerFullAccess 沙箱与 never 审批策略".into());
    }
    Ok(json!({"activePermissionProfile":profile,"sandbox":response["sandbox"],"approvalPolicy":response["approvalPolicy"]}))
}
fn executable()->Result<PathBuf,String>{
    #[cfg(debug_assertions)]
    if let Some(path)=TEST_EXECUTABLE.get_or_init(||Mutex::new(None)).lock().map_err(|_|"测试引擎锁不可用")?.clone(){return Ok(path);}
    super::chatgpt_desktop::native_engine_exe()
}

fn native_node()->Result<PathBuf,String>{
    #[cfg(debug_assertions)]
    if TEST_EXECUTABLE.get().is_some_and(|path|path.lock().is_ok_and(|p|p.is_some())){
        // Fixture engines may be installed without a matching desktop app.
        return Ok(super::chatgpt_desktop::native_node_exe().unwrap_or_else(|_|PathBuf::from("node")));
    }
    super::chatgpt_desktop::native_node_exe()
}

fn native_connection_paths() -> Result<(PathBuf, PathBuf), String> {
    #[cfg(debug_assertions)]
    if TEST_EXECUTABLE.get().is_some_and(|test| test.lock().is_ok_and(|path| path.is_some())) {
        return Ok((executable()?, native_node()?));
    }
    super::chatgpt_desktop::native_connection_paths()
}

fn approval_allowed(params: &Value, decision: &str) -> bool {
    params["availableDecisions"].as_array()
        .is_none_or(|choices| choices.iter().any(|choice| choice == decision))
}

fn decision_card(method:&str,p:&Value,bubble:&str)->Option<Value>{
    let (kind,title)=match method{
        "item/commandExecution/requestApproval" if p["networkApprovalContext"].is_object() => ("network_access","允许此次网络访问？"),
        "item/commandExecution/requestApproval"=>("run_terminal","允许执行命令？"),
        "item/fileChange/requestApproval"=>("file_change","允许修改文件？"),
        "item/permissions/requestApproval"=>("permissions","允许请求的权限？"),
        "item/tool/requestUserInput"=>("ask_question","需要你回答"),
        "mcpServer/elicitation/request" if p["mode"].as_str().unwrap_or("form")=="form"=>("ask_question","工具需要你填写"),
        _=>return None,
    };
    let questions=if method=="mcpServer/elicitation/request"{
        super::native_interactions::form_questions(p)?
    }else{p["questions"].as_array().into_iter().flatten().map(|q|json!({"id":q["id"],"prompt":q["question"],"allowCustomText":true,"secret":q["isSecret"]==true,"options":q["options"].as_array().into_iter().flatten().map(|o|json!({"id":o["label"],"label":o["label"],"description":o["description"]})).collect::<Vec<_>>()})).collect()};
    let command=p.get("command").cloned().or_else(||p.get("permissions").cloned()).or_else(||p.get("requestedSchema").cloned()).unwrap_or(Value::Null);
    let command=if let Some(text)=command.as_str(){text.to_owned()}else if command.is_null(){p["grantRoot"].as_str().unwrap_or("").into()}else{serde_json::to_string_pretty(&command).unwrap_or_default()};
    let mut details = Vec::new();
    if method == "item/commandExecution/requestApproval" {
        if let Some(network) = p.get("networkApprovalContext").filter(|v| v.is_object()) {
            details.push(serde_json::to_string_pretty(network).ok()?);
        }
        if let Some(permissions) = p.get("additionalPermissions").filter(|v| !v.is_null()) {
            details.push(format!("申请的权限\n{}", serde_json::to_string_pretty(permissions).ok()?));
        }
    }
    if !command.is_empty() { details.push(command); }
    let detail = details.join("\n\n");
    let truncated = detail.chars().nth(32000).is_some();
    let preview = if truncated { format!("{}\n…（内容已截断）", detail.chars().take(32000).collect::<String>()) } else { detail };
    Some(json!({"source":"chatgpt","bubbleId":bubble,"kind":kind,"blocking":p["isBlocking"]!=false,"title":p["reason"].as_str().or_else(||p["message"].as_str()).unwrap_or(title),"allowReject":approval_allowed(p,"decline"),"allowAccept":!truncated && approval_allowed(p,"accept"),"command":preview,"questions":questions}))
}
fn answer_strings(answers:Option<&Value>,id:&str,secret:bool)->Vec<String>{
    let Some(answer)=answers.and_then(Value::as_array).and_then(|a|a.iter().find(|a|a["questionId"]==id))else{return vec![];};
    if let Some(text)=answer.get("freeformText").or_else(||answer.get("text")).and_then(Value::as_str).filter(|s|if secret{!s.is_empty()}else{!s.trim().is_empty()}){return vec![if secret{text.into()}else{text.trim().into()}];}
    answer.get("selectedOptionIds").or_else(||answer.get("selected")).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}
fn decision_response(method:&str,p:&Value,action:&str,answers:Option<&Value>)->Result<Value,String>{
    let accept=action=="accept";
    match method{
        "item/commandExecution/requestApproval"|"item/fileChange/requestApproval"=>{
            let decision = if accept { "accept" } else { "decline" };
            if !approval_allowed(p,decision) { return Err("客户端不允许此审批操作".into()); }
            Ok(json!({"decision":decision}))
        },
        "item/permissions/requestApproval"=>Ok(json!({"permissions":if accept{p["permissions"].clone()}else{json!({})},"scope":"turn"})),
        "item/tool/requestUserInput"=>{let mut values=serde_json::Map::new();for q in p["questions"].as_array().into_iter().flatten(){let id=q["id"].as_str().ok_or("问题没有标识")?;let a=if accept{answer_strings(answers,id,q["isSecret"]==true)}else{vec![]};if accept&&a.len()!=1{return Err("请回答全部问题".into());}
            if accept{if let Some(answer)=answers.and_then(Value::as_array).and_then(|a|a.iter().find(|a|a["questionId"]==id)){
                let selected=answer.get("selectedOptionIds").or_else(||answer.get("selected"));
                if selected.is_some_and(|v|!v.is_array()) || selected.and_then(Value::as_array).is_some_and(|a|a.iter().any(|v|!q["options"].as_array().into_iter().flatten().any(|o|o["label"]==*v))){return Err("无效答案选项".into());}
            }}values.insert(id.into(),json!({"answers":a}));}Ok(json!({"answers":values}))},
        "mcpServer/elicitation/request"=>{
            if !accept{return Ok(json!({"action":"decline"}));}
            let request=json!({"method":"_kiro/mcp/elicitation","params":{"elicitation":p}});
            super::native_interactions::response(&request,&super::native_interactions::card("chatgpt",&request),action,answers)
        },_=>Err("不支持的原生决策".into())
    }
}
