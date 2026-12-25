use crate::session_autonomy::*;
use crate::store::Store;
use crate::wait::WaitState;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Instant,
};
use tauri::{AppHandle, Manager};
mod admission;
mod worker;
mod schedules;
pub use admission::*;
static APP: OnceLock<AppHandle> = OnceLock::new();
static MANAGED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static USAGE:OnceLock<Mutex<std::collections::VecDeque<(String,String,String,Value)>>> = OnceLock::new();
fn queue_native_usage(session:&str,thread:&str,turn:&str,usage:&Value){
    if let Ok(mut queue)=USAGE.get_or_init(Default::default).lock(){if queue.len()>=512{queue.pop_front();}queue.push_back((session.into(),thread.into(),turn.into(),usage.clone()));}
}
fn managed(session: &str) -> bool {
    MANAGED
        .get_or_init(Default::default)
        .lock()
        .map(|m| m.contains(session))
        .unwrap_or(true)
}
thread_local! {static INTERNAL:Cell<bool>=const{Cell::new(false)};}
pub(crate) struct InternalGuard(bool);
impl InternalGuard {
    pub(crate) fn active() -> bool { INTERNAL.with(Cell::get) }
    pub(crate) fn enter() -> Self {
        let old = INTERNAL.with(|v| v.replace(true));
        Self(old)
    }
}
impl Drop for InternalGuard {
    fn drop(&mut self) {
        INTERNAL.with(|v| v.set(self.0));
    }
}
pub struct Runtime {
    pub(crate) repo: Mutex<Result<Repository>>,
    pub(crate) directory: PathBuf,
    pub(crate) workers: Mutex<HashSet<String>>,
    pub(crate) concurrency: AtomicUsize,
    pub(crate) recovery: Mutex<RecoveryGate>,
    pub(crate) active_clocks: Mutex<std::collections::HashMap<String, Instant>>,
}
impl Runtime {
    pub fn open(directory: &Path) -> Self {
        let repo = Repository::open(&directory.join("session_autonomy.db"));
        let limit = repo
            .as_ref()
            .ok()
            .and_then(|r| r.global("concurrency").ok().flatten())
            .and_then(|v| v.as_u64())
            .filter(|n| (1..=8).contains(n))
            .unwrap_or(4) as usize;
        let gate = repo
            .as_ref()
            .ok()
            .and_then(|r| r.global("recovery").ok().flatten())
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        Self {
            repo: Mutex::new(repo),
            directory: directory.to_owned(),
            workers: Mutex::new(HashSet::new()),
            concurrency: AtomicUsize::new(limit),
            recovery: Mutex::new(gate),
            active_clocks: Mutex::new(std::collections::HashMap::new()),
        }
    }
    pub(crate) fn with_repo<T>(&self, f: impl FnOnce(&mut Repository) -> Result<T>) -> Result<T> {
        let mut lock = self.repo.lock().map_err(|_| "autonomy_repository_lock")?;
        match &mut *lock {
            Ok(repo) => f(repo),
            Err(error) => Err(error.clone()),
        }
    }
    pub(crate) fn find(&self, session: &str) -> Result<Option<Goal>> {
        self.with_repo(|repo| {
            let mut goals = repo.list()?;
            goals.reverse();
            for g in goals {
                let binding = repo.binding(&g.id)?;
                if binding.as_ref().is_some_and(|b| b.session_id == session)
                    || g.thread_id == session
                {
                    return Ok(Some(g));
                }
            }
            Ok(None)
        })
    }
    pub fn snapshot(&self, app: &AppHandle, session: Option<&str>) -> Value {
        let store = app.state::<Store>();
        let cursor = session.is_some_and(|id| session_is_cursor(&store, id));
        let quota = if cursor { crate::quota::chatgpt_pinned_identity() } else { crate::quota::chatgpt_execution_identity() };
        let account = chatgpt_owner(&quota);
        let session_owner = if cursor { Some(GoalOwner::CURSOR) } else { account };
        let account_scope = session_owner.map(owner_scope);
        let result=self.with_repo(|repo|{
            let mut views=vec![];
            let mut todos=std::collections::HashMap::new();
            for goal in repo.list()?{
                if !visible_account(&goal, account) {continue;}
                let binding=repo.binding(&goal.id)?;
                if let Some(b)=&binding {
                    if let Some(todo)=goal_todo(repo,&goal)? {
                        todos.insert(b.session_id.clone(),todo);
                    } else {todos.remove(&b.session_id);}
                }
                if session.is_some_and(|id|!binding.as_ref().is_some_and(|b|b.session_id==id)){continue;}
                let runtime=repo.runtime(&goal.id)?;
                let preparing=repo.needs_acceptance_plan(&goal.id)?;
                let plan=repo.global(&format!("acceptance-plan/{}",goal.id))?
                    .filter(|plan|plan["requirementRevision"]==goal.requirement_revision);
                let step_title=plan.as_ref().and_then(|plan|plan["plan"]["steps"].as_array())
                    .and_then(|steps|steps.iter().find(|step|step["id"]==runtime.step_id))
                    .and_then(|step|step["title"].as_str());
                let unresolved=repo.intents_for(&goal.id)?.into_iter().filter(|i|matches!(i.state,DeliveryState::Sending|DeliveryState::Unknown)).map(|i| {
                    let payload=serde_json::from_str::<Value>(&i.payload).unwrap_or(Value::Null);
                    let message_id=binding.as_ref().and_then(|b|delivery_message(&store,b,&i,&payload));
                    json!({"deliveryId":i.delivery_id,"state":i.state,"payload":payload,"messageId":message_id})
                }).collect::<Vec<_>>();
                let result=if matches!(goal.phase,Phase::Completed|Phase::AwaitingAcceptance) && (runtime.result_revision==0 || runtime.result_revision==goal.requirement_revision) {
                    let message_id = binding.as_ref().and_then(|binding| {
                        if runtime.result_message_id.is_empty() {
                            result_message(&store, binding, &runtime.result_turn_id)
                        } else {
                            session_assistant_message(&store, binding, |message| message.id == runtime.result_message_id)
                        }
                    });
                    Some(json!({"messageId":message_id,"summary":runtime.result_summary,"links":runtime.result_links,
                        "paths":runtime.result_paths,"artifactHash":runtime.accepted_artifact_hash}))
                } else {None};
                views.push(json!({"goal":goal,"sessionId":binding.as_ref().map(|b|&b.session_id),
                    "workspace":binding.as_ref().map(|b|&b.workspace),
                    "checks":binding.as_ref().map(|b|&b.checks),"outputs":binding.as_ref().map(|b|&b.outputs),
                    "images":repo.goal_images(&goal.id)?.iter().map(GoalImage::public_json).collect::<Vec<_>>(),
                    "desktopConnectionPending":unresolved.is_empty() && desktop_connection_pending(&goal, &runtime),
                    "runtime":runtime,"unresolvedDeliveries":unresolved,
                    "legacyAutoReplyReady":repo.auto_reply_ready(&goal.id)?,"preparingAcceptance":preparing,
                    "acceptanceReportId":plan.as_ref().and_then(|plan|plan["reportId"].as_str()),
                    "report":repo.latest_progress(&goal)?,"lastProgressPhase":repo.last_progress_phase(&goal)?,"stepTitle":step_title,"result":result,"revision":repo.event_high_water(&goal.id)?}));
            }
            Ok(json!({"available":true,"protocolVersion":1,"concurrency":self.concurrency.load(Ordering::Acquire),
                "executionClient":if cursor {"cursor"} else {"chatgpt"}, "accountScope":account_scope,
                "legacyAccountScope":account.map(|owner| stable(owner.account_id)),
                "accountStatus":if session_owner.is_some(){"identified"}else if confirmed_logout(&quota){"signed_out"}else{"pending"},"todos":todos,
                "requiresLogin":confirmed_logout(&quota) && session.is_some_and(|session|store.read(|d|d.sessions.sessions.iter().any(|s|s.id==session && s.extra.get("sessionAutonomyManaged")==Some(&json!(true)) && crate::platforms::is_chatgpt_id(&s.id)))),
                "schedules":repo.schedules()?.into_iter().filter(|s|s.enabled && !s.archived && account==Some(s.owner()) && session.is_none_or(|id|s.binding.session_id==id))
                    .map(|s|json!({"id":s.id,"title":s.title,"revision":s.revision,"nextRunAtMs":s.next_run_at_ms})).collect::<Vec<_>>(),"goals":views}))
        });
        result.unwrap_or_else(|error| json!({"available":false,"error":error,"goals":[]}))
    }
}
pub fn attach(app: AppHandle) {
    let ids = app.state::<Store>().read(|d| {
        d.sessions
            .sessions
            .iter()
            .filter(|s| s.extra.get("sessionAutonomyManaged") == Some(&json!(true)))
            .map(|s| s.id.clone())
            .collect::<HashSet<_>>()
    });
    *MANAGED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = ids;
    if APP.set(app.clone()).is_err() {
        return;
    }
    project_modes(&app);
    let notice_app=app.clone();
    std::thread::Builder::new().name("autonomy-notices".into()).spawn(move||loop{
        publish_notices(&notice_app);
        std::thread::sleep(std::time::Duration::from_secs(1));
    }).ok();
    std::thread::Builder::new()
        .name("session-autonomy".into())
        .spawn(move || loop {
            schedules::tick(&app);
            worker::schedule(&app);
            project_modes(&app);
            keep_awake(&app);
            std::thread::sleep(std::time::Duration::from_secs(1));
        })
        .ok();
}
pub(crate) fn runtime(app: &AppHandle) -> tauri::State<'_, Arc<Runtime>> {
    app.state::<Arc<Runtime>>()
}
pub fn status(app: &AppHandle, session: Option<&str>) -> Value {
    runtime(app).snapshot(app, session)
}

fn session_is_cursor(store: &Store, session: &str) -> bool {
    store.read(|data| data.sessions.sessions.iter().find(|row| row.id == session).is_some_and(|row|
        cursor_goal_identity_parts(session, row.extra.get("platform").and_then(Value::as_str)).is_some()))
}

fn visible_account(goal: &Goal, account: Option<GoalOwner<'_>>) -> bool {
    goal.owner() == GoalOwner::CURSOR || account == Some(goal.owner())
}

pub(crate) fn chatgpt_owner(quota: &Value) -> Option<GoalOwner<'_>> {
    let account_id = quota["accountId"].as_str().filter(|id| !id.trim().is_empty())?;
    let user_id = quota["userId"].as_str().filter(|id| !id.trim().is_empty())?;
    Some(GoalOwner { account_id, user_id: Some(user_id) })
}

fn owner_scope(owner: GoalOwner<'_>) -> String {
    if owner == GoalOwner::CURSOR { return CURSOR_GOAL_ACCOUNT.into(); }
    stable(&json!([owner.account_id, owner.user_id]).to_string())
}

fn goal_todo(repo:&Repository,goal:&Goal)->Result<Option<&'static str>>{
    Ok(match goal.phase{
        Phase::AwaitingAcceptance=>Some("待你验收"),
        Phase::NeedsInput|Phase::BudgetExhausted=>Some("待你处理"),
        Phase::Reconciling|Phase::Quiescing if repo.intents_for(&goal.id)?.iter().any(|i|matches!(i.state,DeliveryState::Sending|DeliveryState::Unknown))=>Some("待你处理"),
        _=>None,
    })
}

fn confirmed_logout(quota: &Value) -> bool {
    quota["accountId"].is_null() && quota["error"].as_str().is_some_and(|error|
        error.contains("未登录") || error.contains("登录已失效"))
}

fn authorize_goal(state: &Runtime, id: &str) -> Result<()> {
    let goal = state.with_repo(|repo|repo.get(id))?;
    if goal.owner() == GoalOwner::CURSOR {return Ok(());}
    if goal.user_id.is_none() || !visible_account(&goal, chatgpt_owner(&crate::quota::chatgpt_execution_identity())) {
        return Err("autonomy_goal_account_changed".into());
    }
    Ok(())
}

fn visible_schedules(repo: &Repository, owner: Option<GoalOwner<'_>>) -> Result<Vec<ScheduledGoal>> {
    Ok(repo.schedules()?.into_iter().filter(|schedule| owner == Some(schedule.owner())).collect())
}

fn session_identity(app: &AppHandle, session: &str) -> Value {
    if session_is_cursor(&app.state::<Store>(), session) { Value::Null } else { crate::quota::chatgpt_execution_identity() }
}

fn row_owner_matches(row: &crate::store::Session, owner: GoalOwner<'_>) -> bool {
    let account = row.extra.get("chatgptAutonomyAccountId").and_then(Value::as_str);
    let user = row.extra.get("chatgptAutonomyUserId").and_then(Value::as_str);
    (account.is_none() && user.is_none()) || (account == Some(owner.account_id) && user == owner.user_id)
}

fn verify_session_owner(state: &Runtime, row: &crate::store::Session, owner: GoalOwner<'_>) -> Result<()> {
    if !row_owner_matches(row, owner) { return Err("autonomy_goal_account_changed".into()); }
    state.with_repo(|repo| repo.verify_session_owner(&row.id, owner))
}

fn delivery_message(store: &Store, binding: &Binding, intent: &Intent, payload: &Value) -> Option<String> {
    store.read(|data| {
        let session=data.sessions.sessions.iter().find(|s|s.id==binding.session_id)?;
        let ledger=session.extra.get("chatgptNativeDeliveries").and_then(|v|v.get(&intent.delivery_id));
        let message_id=ledger.and_then(|l|l["messageId"].as_str());
        let request_id=payload["request"].as_str();
        session.messages.iter().find(|message|
            message_id==Some(message.id.as_str()) ||
            message.extra.get("chatgptNativeDeliveryId").and_then(Value::as_str)==Some(intent.delivery_id.as_str()) ||
            request_id.is_some_and(|id|message.extra.get("requestId").and_then(Value::as_str)==Some(id))
        ).map(|message|message.id.clone())
    })
}

fn result_message(store: &Store, binding: &Binding, turn: &str) -> Option<String> {
    if turn.is_empty() {return None;}
    session_assistant_message(store, binding, |message|
        message.extra.get("chatgptNativeTurnId").and_then(Value::as_str) == Some(turn))
}

pub(crate) fn cursor_result_marker(report: &Value) -> Option<Value> {
    if report["status"] != "proposed_complete" { return None; }
    Some(json!([report["goalId"].as_str()?, report["requirementRevision"].as_u64()?,
        report["generation"].as_u64()?, report["reportId"].as_str()?]))
}

fn cursor_result_message(store: &Store, binding: &Binding, report: &ExecutionReport) -> Option<String> {
    let marker = json!([report.goal_id, report.requirement_revision, report.generation, report.report_id]);
    session_assistant_message(store, binding, |message| message.extra.get("autonomyResultReport") == Some(&marker))
}

fn session_assistant_message(store: &Store, binding: &Binding, matches: impl Fn(&crate::store::Message) -> bool) -> Option<String> {
    store.read(|data| {
        let session=data.sessions.sessions.iter().find(|s|s.id==binding.session_id)?;
        session.messages.iter().rev().find(|message| message.role == "assistant" && matches(message))
            .map(|message|message.id.clone())
    })
}
#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CheckDraft {
    name: String,
    argv: Vec<String>,
    protected_inputs: Vec<String>,
    #[serde(default = "check_timeout")]
    timeout_ms: u64,
}
fn check_timeout() -> u64 {
    120_000
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Inbox { #[serde(default)] after:String },
    Visuals { #[serde(rename="goalId")] goal_id:String },
    VisualImage { #[serde(rename="goalId")] goal_id:String,id:String },
    GoalImage { #[serde(rename="goalId")] goal_id:String,id:String },
    CaptureVisual { #[serde(rename="goalId")] goal_id:String,#[serde(rename="relativePath")] relative_path:String,label:String },
    GitReview { #[serde(rename="goalId")] goal_id:String },
    GitAction { #[serde(rename="goalId")] goal_id:String, operation:GitAction },
    GitReconcile { #[serde(rename="goalId")] goal_id:String,#[serde(rename="operationId")] operation_id:String },
    RetryDesktopConnection {
        #[serde(rename="goalId")] goal_id: String,
        #[serde(rename="sessionId")] session_id: String,
        #[serde(rename="expectedRevision")] expected_revision: u64,
    },
    Preflight { #[serde(rename="sessionId")] session_id:String },
    Registration {
        #[serde(rename="sessionId")]
        session_id: String,
        #[serde(rename="operationId")]
        operation_id: String,
        #[serde(default, rename = "accountScope")]
        account_scope: Option<String>,
    },
    Schedules,
    SaveSchedule {
        #[serde(rename="operationId")] operation_id:String,
        #[serde(rename="scheduleId")] schedule_id:String,
        #[serde(rename="expectedRevision")] expected_revision:u64,
        #[serde(rename="sessionId")] session_id:String,
        title:String,
        requirement:String,
        enabled:bool,
        #[serde(rename="nextRunAtMs")] next_run_at_ms:Option<i64>,
        #[serde(rename="intervalMs")] interval_ms:Option<i64>,
        #[serde(rename="eventEnabled")] event_enabled:bool,
    },
    ControlSchedule {
        #[serde(rename="operationId")] operation_id:String,
        #[serde(rename="scheduleId")] schedule_id:String,
        #[serde(rename="expectedRevision")] expected_revision:u64,
        enabled:bool,archived:bool,
    },
    TriggerSchedule {
        #[serde(rename="scheduleId")] schedule_id:String,
        #[serde(rename="eventId")] event_id:String,
    },
    Analysis,
    NoticeDisplayed {
        #[serde(rename="noticeId")]
        notice_id:String,
        #[serde(rename="targetKey")]
        target_key:String,
    },
    AcknowledgeNotice {
        #[serde(rename = "goalId")]
        goal_id: String,
        #[serde(rename = "noticeId")]
        notice_id: String,
    },
    Activity {
        #[serde(rename = "goalId")]
        goal_id: String,
        #[serde(default)]
        after: u64,
    },
    Status {
        #[serde(rename = "sessionId")]
        session_id: Option<String>,
    },
    Enroll {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(default, rename = "accountScope")]
        account_scope: Option<String>,
        requirement: String,
        #[serde(default)]
        resources: Vec<String>,
        #[serde(default)]
        inputs: Vec<String>,
        #[serde(default)]
        outputs: Vec<String>,
        #[serde(default)]
        checks: Vec<CheckDraft>,
        #[serde(default)]
        images: Vec<Value>,
        #[serde(default, rename = "newRequirement")]
        new_requirement: bool,
        #[serde(default, rename = "previousGoalId")]
        previous_goal_id: Option<String>,
    },
    Control {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "goalId")]
        goal_id: String,
        #[serde(rename = "expectedRevision")]
        expected_revision: u64,
        control: ControlAction,
        #[serde(default)]
        images: Vec<Value>,
    },
    Reconcile {
        #[serde(rename = "operationId")]
        operation_id: String,
        #[serde(rename = "goalId")]
        goal_id: String,
        #[serde(rename = "expectedRevision")]
        expected_revision: u64,
        #[serde(rename = "deliveryId")]
        delivery_id: String,
        accepted: bool,
        evidence: String,
    },
    Concurrency {
        value: usize,
    },
}
fn stable(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
fn resolve_executable(program: &str) -> Result<PathBuf> {
    let given = Path::new(program);
    if given.is_absolute() {
        return given
            .canonicalize()
            .map_err(|_| "autonomy_check_executable_missing".into());
    }
    if program.contains('/') || program.contains('\\') {
        return Err("autonomy_check_executable_absolute_required".into());
    }
    let search = std::env::var_os("PATH").ok_or("autonomy_path_missing")?;
    for directory in std::env::split_paths(&search) {
        for extension in if cfg!(windows) {
            vec!["", ".exe", ".cmd", ".bat"]
        } else {
            vec![""]
        } {
            let path = directory.join(format!("{program}{extension}"));
            if path.is_file() {
                return path.canonicalize().map_err(|e| e.to_string());
            }
        }
    }
    Err("autonomy_check_executable_missing".into())
}
fn desktop_connection_pending(goal: &Goal, run: &ExecutionState) -> bool {
    goal.mode == Mode::Unattended && goal.phase == Phase::Reconciling
        && goal.owner() != GoalOwner::CURSOR && !run.stop_requested
        && run.message.ends_with(crate::platforms::chatgpt_native::DESKTOP_DISCONNECTED)
}

pub fn request(app: &AppHandle, body: Value) -> Result<Value> {
    let request: Request = serde_json::from_value(body).map_err(|_| "autonomy_invalid_request")?;
    let state = runtime(app);
    match request {
        Request::Inbox{after}=>{
            let quota=crate::quota::chatgpt_execution_identity();
            return state.with_repo(|repo|repo.inbox_filtered(&after, |goal| visible_account(goal, chatgpt_owner(&quota))));
        },
        Request::GitReconcile{goal_id,operation_id}=>{authorize_goal(&state,&goal_id)?;return state.with_repo(|repo|{let binding=repo.binding(&goal_id)?.ok_or("autonomy_binding_missing")?;git_reconcile(repo,Path::new(&binding.workspace),&state.directory.join("git-delivery-logs"),&operation_id)});},
        Request::Visuals{goal_id}=>{authorize_goal(&state,&goal_id)?;return state.with_repo(|repo|repo.visuals(&goal_id));},
        Request::VisualImage{goal_id,id}=>{authorize_goal(&state,&goal_id)?;return state.with_repo(|repo|repo.visual_image(&state.directory,&goal_id,&id));},
        Request::GoalImage{goal_id,id}=>{
            authorize_goal(&state,&goal_id)?;
            let image=state.with_repo(|repo|repo.goal_images(&goal_id))?
                .into_iter()
                .find(|item|item.id==id)
                .ok_or("autonomy_image_not_found")?;
            let payload=load_goal_image_payloads(&state.directory,std::slice::from_ref(&image))?
                .into_iter()
                .next()
                .ok_or("autonomy_image_not_found")?;
            let data=payload["data"].as_str().unwrap_or("");
            return Ok(json!({
                "id":image.id,
                "name":image.name,
                "mimeType":image.mime_type,
                "data":data,
                "dataUrl":format!("data:{};base64,{data}",image.mime_type),
            }));
        },
        Request::CaptureVisual{goal_id,relative_path,label}=>{authorize_goal(&state,&goal_id)?;return state.with_repo(|repo|repo.capture_visual(&state.directory,&goal_id,&relative_path,&label,"manual-capture"));},
        Request::GitReview{goal_id}=>{authorize_goal(&state,&goal_id)?;return state.with_repo(|repo|{
            let binding=repo.binding(&goal_id)?.ok_or("autonomy_binding_missing")?;
            git_snapshot(Path::new(&binding.workspace),&state.directory.join("git-delivery-logs"))
        });},
        Request::GitAction{goal_id,operation}=>{authorize_goal(&state,&goal_id)?;return state.with_repo(|repo|{
            let goal=repo.get(&goal_id)?;
            if !matches!(goal.phase,Phase::Completed|Phase::Cancelled|Phase::Paused|Phase::AwaitingAcceptance|Phase::NeedsInput)||repo.claim_token(&goal_id)?.is_some(){return Err("git_pause_and_settle_goal_first".into());}
            let binding=repo.binding(&goal_id)?.ok_or("autonomy_binding_missing")?;
            git_action(repo,Path::new(&binding.workspace),&state.directory.join("git-delivery-logs"),&operation)
        });},
        Request::RetryDesktopConnection { goal_id, session_id, expected_revision } => {
            authorize_goal(&state, &goal_id)?;
            if crate::platforms::chatgpt_desktop::environment_status()?["connected"] != true {
                return Err("ChatGPT 连接尚未恢复，请重新检查".into());
            }
            // Only advance the original scheduler deadline. No delivery or phase
            // change here, so a concurrent pause, stop or unknown receipt wins.
            let workers = state.workers.lock().map_err(|_| "autonomy_workers_lock")?;
            let queued = state.with_repo(|repo| {
                let goal = repo.get(&goal_id)?;
                let mut run = repo.runtime(&goal_id)?;
                if goal.control_revision != expected_revision
                    || !repo.binding(&goal_id)?.is_some_and(|binding| binding.session_id == session_id)
                    || !desktop_connection_pending(&goal, &run)
                    || workers.contains(&goal_id)
                    || repo.intents_for(&goal_id)?.iter().any(|i| matches!(i.state, DeliveryState::Sending | DeliveryState::Unknown))
                {
                    return Ok(false);
                }
                run.next_wake_at_ms = 0;
                repo.save_runtime(&goal_id, goal.generation, &run)?;
                Ok(true)
            })?;
            drop(workers);
            return Ok(json!({"queued":queued}));
        }
        Request::Preflight{session_id}=>return Ok(preflight(app,&session_id)),
        Request::Registration{session_id,operation_id,account_scope}=>{
            let quota = session_identity(app, &session_id);
            let owner = request_owner(app, &session_id, &quota)?;
            let scope = owner_scope(owner);
            if account_scope.as_ref().is_some_and(|expected| expected != &scope) {
                return Err("autonomy_registration_scope_changed".into());
            }
            let receipt = state.with_repo(|repo| repo.enrollment_receipt(&operation_id, owner, &session_id))?;
            return Ok(registration_snapshot(app, &state, &session_id, &scope, receipt.as_ref().map(|goal| goal.id.as_str())));
        },
        Request::Schedules=>{
            let identity = crate::quota::chatgpt_execution_identity();
            return state.with_repo(|r| Ok(json!({"schedules":visible_schedules(r, chatgpt_owner(&identity))?})));
        }
        Request::SaveSchedule{operation_id,schedule_id,expected_revision,session_id,title,requirement,enabled,next_run_at_ms,interval_ms,event_enabled}=>{
            let (draft, messages) = schedules::draft(
                app, schedule_id, session_id, title, requirement, enabled, next_run_at_ms, interval_ms, event_enabled,
            )?;
            let _boundary = dispatch_boundary()?;
            let identity = crate::quota::chatgpt_execution_identity();
            let owner = chatgpt_owner(&identity);
            if owner != Some(draft.owner()) || !schedules::binding_is_current(&app.state::<Store>(), &draft) {
                return Err("autonomy_goal_account_changed".into());
            }
            return state.with_repo(|r| {
                r.save_schedule_with_artifacts(&operation_id, expected_revision, &draft, || {
                    Ok(vec![schedules::capture_history(&state.directory, &draft, &messages)?])
                })?;
                Ok(json!({"schedules": visible_schedules(r, owner)?}))
            });
        },
        Request::ControlSchedule{operation_id,schedule_id,expected_revision,enabled,archived}=>{
            let _boundary = dispatch_boundary()?;
            let identity = crate::quota::chatgpt_execution_identity();
            let owner = chatgpt_owner(&identity);
            return state.with_repo(|r|{
                if !visible_schedules(r, owner)?.into_iter().any(|s| s.id == schedule_id) {
                    return Err("autonomy_goal_account_changed".into());
                }
                r.control_schedule_with_binding_check(
                    &operation_id, &schedule_id, expected_revision, enabled, archived, |schedule| {
                        if !schedules::binding_is_current(&app.state::<Store>(), schedule) {
                            return Err("原会话不可用，请先恢复会话".into());
                        }
                        Ok(())
                    },
                )?;
                Ok(json!({"schedules":visible_schedules(r,owner)?}))
            });
        },
        Request::TriggerSchedule{schedule_id,event_id}=>{
            let identity = crate::quota::chatgpt_execution_identity();
            let accepted=state.with_repo(|r|{
                if !visible_schedules(r,chatgpt_owner(&identity))?.iter().any(|s|s.id==schedule_id){return Err("autonomy_goal_account_changed".into());}
                r.trigger_schedule(&schedule_id,&event_id)
            })?;
            return Ok(json!({"accepted":accepted}));
        },
        Request::Analysis=>{
            let quota = crate::quota::chatgpt_execution_identity();
            return state.with_repo(|r| r.analysis_filtered(|goal| visible_account(goal, chatgpt_owner(&quota))));
        }
        Request::NoticeDisplayed{notice_id,target_key}=>{
            let quota = crate::quota::chatgpt_execution_identity();
            state.with_repo(|r|r.mark_visible_notice_displayed(&notice_id,&target_key,crate::store::now_ms(),
                |goal| visible_account(goal, chatgpt_owner(&quota))))?;
            return Ok(json!({"ok":true}));
        }
        Request::AcknowledgeNotice { goal_id, notice_id } => {
            authorize_goal(&state,&goal_id)?;
            state.with_repo(|r| r.acknowledge_notice(&goal_id, &notice_id))?;
            return state.with_repo(|r| r.activity(&goal_id, 0));
        }
        Request::Activity { goal_id, after } => {authorize_goal(&state,&goal_id)?;return state.with_repo(|r| r.activity(&goal_id, after));},
        Request::Status { session_id } => return Ok(state.snapshot(app,session_id.as_deref())),
        Request::Reconcile {
            operation_id,
            goal_id,
            expected_revision,
            delivery_id,
            accepted,
            evidence,
        } => {
            let _boundary = dispatch_boundary()?;
            authorize_goal(&state,&goal_id)?;
            let (g, fresh) = state.with_repo(|r| {
                let replay = r.has_operation(&operation_id)?;
                let g = r.adjudicate_once(
                    &operation_id,
                    &goal_id,
                    expected_revision,
                    &delivery_id,
                    accepted,
                    &evidence,
                )?;
                Ok((g, !replay))
            })?;
            if !fresh {
                return Ok(state.snapshot(app,None));
            }
            let _ = g;
        }
        Request::Concurrency { value } => {
            if !(1..=8).contains(&value) {
                return Err("autonomy_invalid_concurrency".into());
            }
            state.with_repo(|r| r.set_global("concurrency", &json!(value)))?;
            state.concurrency.store(value, Ordering::Release);
        }
        Request::Control {
            operation_id,
            goal_id,
            expected_revision,
            mut control,
            images,
        } => {
            if !images.is_empty()
                && !matches!(
                    control,
                    ControlAction::Amend { .. } | ControlAction::ReturnForRepair { .. }
                )
            {
                return Err("autonomy_images_not_supported_for_action".into());
            }
            let image_source = match &control {
                ControlAction::Amend { .. } => "amend",
                ControlAction::ReturnForRepair { .. } => "repair",
                _ => "goal",
            };
            let decoded_images = parse_goal_images(&images, image_source, expected_revision)?;
            let image_meta: Vec<GoalImage> = decoded_images.iter().map(|i| i.meta.clone()).collect();
            if !image_meta.is_empty() {
                match &mut control {
                    ControlAction::Amend { requirement } if requirement.trim().is_empty() => {
                        *requirement = "补充参考所附图片".into();
                    }
                    ControlAction::ReturnForRepair { reason, .. } if reason.trim().is_empty() => {
                        *reason = "请参考所附图片修复".into();
                    }
                    _ => {}
                }
            }
            authorize_goal(&state,&goal_id)?;
            let replay = state.with_repo(|r| {
                if !r.has_operation(&operation_id)? {
                    return Ok(false);
                }
                r.control_once_with_images(&operation_id, &goal_id, expected_revision, control.clone(), &image_meta)?;
                Ok(true)
            })?;
            if replay {
                return Ok(state.snapshot(app,None));
            }
            if matches!(
                control,
                ControlAction::Accept { .. } | ControlAction::Recheck | ControlAction::ReturnForRepair { .. }
            ) {
                let prior = state.with_repo(|r| r.get(&goal_id))?;
                if prior.control_revision != expected_revision {
                    return Err("autonomy_revision_conflict".into());
                }
                if matches!(control,ControlAction::Accept{..}|ControlAction::ReturnForRepair{..}) &&
                    prior.phase!=Phase::AwaitingAcceptance{return Err("autonomy_evidence_stale".into());}
                if matches!(control,ControlAction::Recheck) && !matches!(prior.phase,Phase::NeedsInput|Phase::AwaitingAcceptance){
                    return Err("autonomy_recheck_not_quiescent".into());
                }
                let b = state
                    .with_repo(|r| r.binding(&goal_id))?
                    .ok_or("autonomy_binding_missing")?;
                let s = state.with_repo(|r| r.runtime(&goal_id))?;
                worker::verification_drained(&s)?;
                // A stale check may already have yielded the session to another
                // writer. Recheck proves native drain in the worker after admission.
                let stale_recheck = matches!(control, ControlAction::Recheck)
                    && s.verification_result["status"] == "stale";
                if !stale_recheck && prior.account_id != CURSOR_GOAL_ACCOUNT {
                    let proof = crate::platforms::chatgpt_native::quiesce_autonomy(
                        &app.state::<Store>(),
                        &app.state::<WaitState>(),
                        &b.session_id,
                    )?;
                    if proof["writersSettled"] != true {
                        return Err("当前写入尚未证明停止，不能验收或放锁".into());
                    }
                }
            }
            let _dispatch = dispatch_boundary()?;
            authorize_goal(&state,&goal_id)?;
            let prior = state.with_repo(|r| r.get(&goal_id))?;
            if matches!(control, ControlAction::Resume | ControlAction::SetMode { mode: Mode::Unattended })
                && prior.control_revision == expected_revision
            {
                if let Some(binding) = state.with_repo(|r| r.binding(&goal_id))? {
                    app.state::<Store>().guard_recycling(&binding.session_id)?;
                }
                let manual=state.with_repo(|r|Ok(r.runtime(&goal_id)?.wait_for_manual_turn))?;
                if manual {
                    let binding=state.with_repo(|r|r.binding(&goal_id))?.ok_or("autonomy_binding_missing")?;
                    let wait=app.state::<WaitState>();
                    if wait.is_replying(&binding.session_id) || wait.has_pending_for_session(&binding.session_id) ||
                        crate::platforms::chatgpt_native::is_generating(&binding.session_id) {
                        return Err("autonomy_manual_turn_active".into());
                    }
                }
            }
            if prior.control_revision == expected_revision
                && matches!(
                    prior.phase,
                    Phase::Running | Phase::Quiescing | Phase::Verifying
                )
            {
                if let Some(last) = state
                    .active_clocks
                    .lock()
                    .map_err(|_| "autonomy_clock_lock")?
                    .remove(&goal_id)
                {
                    state.with_repo(|r| {
                        r.record_active(
                            &goal_id,
                            prior.generation,
                            last.elapsed().as_millis().min(u64::MAX as u128) as u64,
                        )
                    })?;
                }
            }
            let accepting = matches!(control, ControlAction::Accept { .. });
            if let ControlAction::Accept { artifact_hash } = &control {
                let binding = state
                    .with_repo(|r| r.binding(&goal_id))?
                    .ok_or("autonomy_binding_missing")?;
                if snapshot_artifacts(Path::new(&binding.workspace), &binding.outputs)?.hash
                    != *artifact_hash
                {
                    return Err("产物已变化，旧验收证据作废".into());
                }
                let execution = state.with_repo(|r| r.runtime(&goal_id))?;
                if execution.accepted_artifact_hash != *artifact_hash {
                    return Err("autonomy_evidence_stale".into());
                }
            }
            if !decoded_images.is_empty() {
                let prior = state.with_repo(|r| r.get(&goal_id))?;
                if prior.control_revision != expected_revision {
                    return Err("autonomy_revision_conflict".into());
                }
                if prior.phase.terminal() {
                    return Err("autonomy_terminal".into());
                }
                let existing_count = state.with_repo(|r| Ok(r.goal_images(&goal_id)?.len()))?;
                if existing_count + decoded_images.len() > MAX_GOAL_IMAGES_TOTAL {
                    return Err("autonomy_too_many_images".into());
                }
                archive_goal_images(&state.directory, &decoded_images)?;
            }
            let fresh = state.with_repo(|r| {
                let replay = r.has_operation(&operation_id)?;
                r.control_once_with_images(&operation_id, &goal_id, expected_revision, control, &image_meta)?;
                Ok(!replay)
            })?;
            if !fresh {
                return Ok(state.snapshot(app,None));
            }
            if accepting {
                if let Some((token, _)) = state.with_repo(|r| r.claim_token(&goal_id))? {
                    state.with_repo(|r| r.release(&goal_id, &token, true))?;
                }
            }
        }
        Request::Enroll {
            operation_id,
            session_id,
            account_scope,
            requirement,
            resources,
            inputs,
            outputs,
            checks,
            images,
            new_requirement,
            previous_goal_id,
        } => {
            let decoded_images = parse_goal_images(&images, "goal", 1)?;
            let image_meta: Vec<GoalImage> = decoded_images.iter().map(|i| i.meta.clone()).collect();
            let requirement = if requirement.trim().is_empty() && !image_meta.is_empty() {
                "参考所附图片完成任务"
            } else {
                requirement.trim()
            };
            validate_requirement(requirement)?;
            if new_requirement && previous_goal_id.is_none(){return Err("autonomy_previous_goal_changed".into());}
            let previous=previous_goal_id.as_deref();
            let store = app.state::<Store>();
            let row = store
                .read(|d| {
                    d.sessions
                        .sessions
                        .iter()
                        .find(|s| s.id == session_id)
                        .cloned()
                })
                .ok_or("会话不存在")?;
            let platform = row.extra.get("platform").and_then(Value::as_str);
            let kind = goal_client(
                &row.id,
                platform,
                row.workspace_is_authoritative(),
            )?;
            crate::workflows::runtime::guard_send(&session_id)?;
            let workspace = row.workspace.as_ref().ok_or("会话未绑定项目")?;
            let workspace = Path::new(workspace)
                .canonicalize()
                .map_err(|_| "项目目录不存在")?;
            let quota = session_identity(app, &session_id);
            let owner = request_owner(app, &session_id, &quota).map_err(|_| "autonomy_registration_scope_changed")?;
            let scope = owner_scope(owner);
            if account_scope.as_deref() != Some(scope.as_str()) {
                return Err("autonomy_registration_scope_changed".into());
            }
            verify_session_owner(&state, &row, owner)?;
            let thread = match kind {
                GoalClient::Cursor => row.id.clone(),
                GoalClient::Chatgpt => {
                    row.extra.get("chatgptThreadId").and_then(Value::as_str).filter(|id| !id.is_empty())
                        .map(str::to_owned).unwrap_or_else(|| Goal::local_thread(&session_id))
                }
            };
            let hash = if image_meta.is_empty() {
                format!("registration/{}",stable(&serde_json::to_string(&(
                    &scope,&session_id,requirement,previous,&resources,&inputs,&outputs,&checks,
                )).map_err(|e|e.to_string())?))
            } else {
                format!("registration/{}",stable(&serde_json::to_string(&(
                    &scope,&session_id,requirement,previous,&resources,&inputs,&outputs,&checks,&image_meta,
                )).map_err(|e|e.to_string())?))
            };
            if let Some(existing)=state.with_repo(|r|r.check_registration(&operation_id,owner,&session_id,requirement,previous,&hash))? {
                let _boundary = dispatch_boundary()?;
                store.guard_recycling(&session_id)?;
                if request_owner(app, &session_id, &session_identity(app, &session_id)).ok() != Some(owner) {
                    return Err("autonomy_registration_scope_changed".into());
                }
                let binding=state.with_repo(|r|r.binding(&existing.id))?.ok_or("autonomy_binding_missing")?;
                let saved=state.with_repo(|r|r.register_with_images(&operation_id,&existing,&binding,previous,&hash,&image_meta))?;
                return Ok(registration_snapshot(app, &state, &session_id, &scope, Some(&saved.id)));
            }
            let id = format!(
                "auto-{}",
                &stable(&format!("{operation_id}:{session_id}"))[..32]
            );
            let mut goal = Goal::new(&id, owner.account_id, &thread, requirement)?;
            goal.user_id = owner.user_id.map(str::to_owned);
            let mut specs = vec![];
            for draft in checks {
                if draft.argv.is_empty() {
                    return Err("检查命令不能为空".into());
                }
                let executable = resolve_executable(&draft.argv[0])?;
                let mut argv = draft.argv;
                argv[0] = executable.to_string_lossy().into_owned();
                let mut protected = vec![];
                for path in draft.protected_inputs {
                    protected.push(ArtifactRef {
                        label: path.clone(),
                        sha256: hash_workspace_file(&workspace, &path)?,
                        relative_path: path,
                    });
                }
                specs.push(CheckSpec {
                    node_guard:None,
                    name: draft.name,
                    argv,
                    executable_sha256: Some(executable_hash(&executable)?),
                    timeout_ms: draft.timeout_ms,
                    protected_inputs: protected,
                });
            }
            let input_dir = state.directory.join("session-autonomy-inputs");
            std::fs::create_dir_all(&input_dir).map_err(|e| e.to_string())?;
            let input = input_dir.join(format!("{}.json", crate::store::gen_id("history")));
            let bytes=serde_json::to_vec(&json!({"sessionId":session_id,"threadId":if goal.awaits_native_thread(&session_id){None}else{Some(&thread)},"requirement":requirement,"messages":row.messages})).map_err(|e|e.to_string())?;
            if bytes.len() > 64 * 1024 * 1024 {
                return Err("历史与附件超过64MiB，请先明确本需求输入".into());
            }
            std::fs::write(&input, &bytes).map_err(|e| e.to_string())?;
            let archived = capture_artifact(
                &state.directory,
                &input,
                "原需求及会话输入（含内嵌附件）.json",
            )?;
            std::fs::remove_file(&input).map_err(|e| e.to_string())?;
            if inputs.len() > 32 {
                return Err("最多固定32个额外输入文件".into());
            }
            let mut total = bytes.len() as u64;
            for image in &decoded_images {
                total = total
                    .checked_add(image.meta.size_bytes)
                    .ok_or("输入过大")?;
                if total > 256 * 1024 * 1024 {
                    return Err("本需求固定输入总量超过256MiB".into());
                }
            }
            let mut artifacts = vec![archived];
            for path in inputs {
                let path = Path::new(&path);
                if !path.is_absolute() {
                    return Err("输入文件必须使用绝对路径".into());
                }
                let source = path.canonicalize().map_err(|_| "输入文件不存在")?;
                total = total
                    .checked_add(std::fs::metadata(&source).map_err(|e| e.to_string())?.len())
                    .ok_or("输入过大")?;
                if total > 256 * 1024 * 1024 {
                    return Err("本需求固定输入总量超过256MiB".into());
                }
                let name = source
                    .file_name()
                    .and_then(|v| v.to_str())
                    .ok_or("输入文件名无效")?;
                artifacts.push(capture_artifact(&state.directory, &source, name)?);
            }
            let binding = Binding {
                session_id: session_id.clone(),
                workspace: workspace.to_string_lossy().into_owned(),
                permissions: Value::Null,
                model_options: Value::Null,
                original_transport: if matches!(kind, GoalClient::Cursor) {
                    "cursor".into()
                } else {
                    row.extra
                        .get("chatgptTransport")
                        .and_then(Value::as_str)
                        .unwrap_or("desktop")
                        .into()
                },
                shared_resources: resources,
                outputs,
                checks: specs,
                artifacts,
            };
            let _boundary=dispatch_boundary()?;
            store.guard_recycling(&session_id)?;
            if !store.read(|data| data.sessions.sessions.iter().any(|row| row.id == session_id)) {
                return Err("会话不存在".into());
            }
            crate::workflows::runtime::guard_send(&session_id)?;
            if request_owner(app, &session_id, &session_identity(app, &session_id)).ok() != Some(owner) {
                return Err("autonomy_registration_scope_changed".into());
            }
            archive_goal_images(&state.directory, &decoded_images)?;
            let saved=state.with_repo(|r|r.register_with_images(&operation_id,&goal,&binding,previous,&hash,&image_meta))?;
            // Only the registration transaction decides whether the request was accepted.
            MANAGED
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(session_id.clone());
            if let Err(error) = store.mutate_sessions(|d| {
                if let Some(s) = d.sessions.iter_mut().find(|s| s.id == session_id) {
                    s.extra.insert("sessionAutonomyManaged".into(), json!(true));
                    if owner != GoalOwner::CURSOR {
                        s.extra.insert("chatgptAutonomyAccountId".into(), json!(owner.account_id));
                        s.extra.insert("chatgptAutonomyUserId".into(), json!(owner.user_id));
                    }
                }
            }) {
                eprintln!("[autonomy] registration saved but session projection failed: {error}");
            }
            project_modes(app);
            crate::bridge::request_state_push();
            return Ok(registration_snapshot(app, &state, &session_id, &scope, Some(&saved.id)));
        }
    }
    project_modes(app);
    crate::bridge::request_state_push();
    Ok(state.snapshot(app,None))
}
fn registration_snapshot(app: &AppHandle, state: &Runtime, session: &str, scope: &str, goal: Option<&str>) -> Value {
    let mut snapshot = state.snapshot(app, Some(session));
    if snapshot["accountScope"].as_str() == Some(scope) {
        snapshot["registrationGoalId"] = json!(goal);
    }
    snapshot
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GoalClient {
    Cursor,
    Chatgpt,
}
pub(crate) fn cursor_goal_identity_parts(
    session_id: &str,
    platform: Option<&str>,
) -> Option<(&'static str, String)> {
    if !crate::cursor_identity::looks_like_composer_id(session_id) {
        return None;
    }
    if platform.is_some_and(|value| !value.is_empty() && value != "cursor") {
        return None;
    }
    Some((CURSOR_GOAL_ACCOUNT, session_id.to_owned()))
}
pub(crate) fn goal_client(
    session_id: &str,
    platform: Option<&str>,
    authoritative: bool,
) -> Result<GoalClient> {
    if cursor_goal_identity_parts(session_id, platform).is_some() {
        return if authoritative {
            Ok(GoalClient::Cursor)
        } else {
            Err("会话缺少权威项目归属".into())
        };
    }
    let chatgpt = platform == Some(crate::platforms::CHATGPT_PLATFORM)
        || crate::platforms::is_chatgpt_id(session_id);
    if !chatgpt {
        return Err("首版托管仅支持ChatGPT会话".into());
    }
    if !authoritative {
        return Err("会话缺少权威项目归属".into());
    }
    Ok(GoalClient::Chatgpt)
}

fn request_owner<'a>(app: &AppHandle, session: &str, quota: &'a Value) -> Result<GoalOwner<'a>> {
    if session_is_cursor(&app.state::<Store>(), session) { return Ok(GoalOwner::CURSOR); }
    chatgpt_owner(quota).ok_or_else(||if confirmed_logout(quota){
        "请重新登录原账号".into()
    }else{"暂时无法核实额度和账号".into()})
}

pub(crate) fn begin_thread_binding(app:&AppHandle,session:&str,goal_id:&str,generation:u64,owner:GoalOwner<'_>)
    ->Result<std::sync::MutexGuard<'static,()>> {
    let boundary=dispatch_boundary()?;
    let state=runtime(app);
    if request_owner(app,session,&session_identity(app,session))?!=owner {return Err("autonomy_goal_account_changed".into());}
    let store=app.state::<Store>();
    let wait=app.state::<WaitState>();
    state.with_repo(|repo|{
        let goal=repo.get(goal_id)?;
        let mut run=repo.runtime(goal_id)?;
        if goal.generation!=generation || goal.mode!=Mode::Unattended || goal.phase.terminal() || run.stop_requested ||
            !goal.awaits_native_thread(session) || goal.owner()!=owner || !goal.has_budget() || run.thread_start_requested {
            return Err("autonomy_stale_thread_binding".into());
        }
        let binding=repo.binding(goal_id)?.ok_or("autonomy_binding_missing")?;
        let valid=store.read(|d|d.sessions.sessions.iter().find(|row|row.id==session).is_some_and(|row|
            row.workspace_is_authoritative() && row.workspace.as_deref().is_some_and(|path|same_project(path,&binding.workspace)) &&
            row.extra.get("chatgptThreadId").and_then(Value::as_str).unwrap_or("").is_empty()));
        if !valid || wait.is_replying(session) || wait.has_pending_for_session(session) {
            return Err("autonomy_stale_thread_binding".into());
        }
        run.thread_start_requested=true;
        repo.save_runtime(goal_id,generation,&run)
    })?;
    Ok(boundary)
}
pub(crate) fn reject_thread_binding(app: &AppHandle, goal_id: &str, generation: u64) -> Result<()> {
    runtime(app).with_repo(|repo| {
        let goal = repo.get(goal_id)?;
        if goal.generation != generation { return Ok(()); }
        let mut run = repo.runtime(goal_id)?;
        run.thread_start_requested = false;
        repo.save_runtime(goal_id, generation, &run)
    })
}
pub(crate) fn cursor_quota_allows(account: &str) -> bool {
    account == CURSOR_GOAL_ACCOUNT
}
pub(crate) fn cursor_report_accepted(goal_id: &str, generation: u64, report: &Value) -> bool {
    report.get("goalId").and_then(Value::as_str) == Some(goal_id)
        && report.get("generation").and_then(Value::as_u64) == Some(generation)
}
fn preflight(app:&AppHandle,session:&str)->Value {
    let store=app.state::<Store>();let wait=app.state::<WaitState>();
    let row=store.read(|d|d.sessions.sessions.iter().find(|s|s.id==session).cloned());
    let Some(row)=row else{return json!({"sessionId":session,"mode":"unavailable","reason":"session_missing"});};
    let platform=row.extra.get("platform").and_then(Value::as_str);
    if cursor_goal_identity_parts(session, platform).is_some() {
        if !row.workspace_is_authoritative() || row.workspace.as_deref().map(str::trim).unwrap_or("").is_empty() {
            return json!({"sessionId":session,"mode":"unavailable","reason":"cursor_project_required"});
        }
        let bridge=wait.autonomy_report_version(session);
        return json!({"sessionId":session,"mode":"manual_acceptance_required","reason":"native_permission_runner_required","reportVersion":bridge,"requiredReportVersion":1,"writerProof":"cursor_ide_agent","changesPermissions":false,"certified":false,"permissions":{"cursor":"ide"}});
    }
    if !crate::commands::session_is_chatgpt(&store,session)||!row.workspace_is_authoritative(){return json!({"sessionId":session,"mode":"unavailable","reason":"chatgpt_project_session_required"});}
    let quota = crate::quota::chatgpt_cached();
    if chatgpt_owner(&quota).is_none() && !confirmed_logout(&quota) {
        let _ = crate::quota::chatgpt_fresh();
    }
    let bridge=wait.autonomy_report_version(session);
    if row.extra.get("chatgptThreadId").and_then(Value::as_str).unwrap_or("").is_empty(){
        return json!({"sessionId":session,"mode":"inspection_pending","reason":"native_thread_pending","reportVersion":bridge,
            "writerProof":"checked_at_dispatch","changesPermissions":false});
    }
    let inspected=crate::platforms::chatgpt_native::inspect_session_permissions(&store,session,None);
    let (mode,reason)=match inspected {
        Ok(proof)if proof["permissions"]["sandbox"]["type"]=="dangerFullAccess"&&proof["permissions"]["approvalPolicy"]=="never"=>("automatic_checks_available",None),
        Ok(_)=>("manual_acceptance_required",Some("native_permission_runner_required".to_owned())),
        Err(error)=>("inspection_pending",Some(error)),
    };
    let shared=row.extra.get("chatgptNativeReceipt").is_some_and(|r|r["ownerKind"]=="shared");
    json!({"sessionId":session,"mode":mode,"reason":reason,"reportVersion":bridge,"requiredReportVersion":2,"writerProof":if shared{"shared_owner_requires_reconciliation"}else{"checked_at_dispatch"},"checksAdapter":"node_native_events","changesPermissions":false,"certified":false})
}
#[tauri::command(async)]
pub fn session_autonomy_request(app: AppHandle, request: Value) -> std::result::Result<Value, Value> {
    self::request(&app, request.clone()).map_err(|error| {
        if request["action"] == "enroll" { request_error(&request, &error) } else { json!(error) }
    })
}
pub(crate) fn request_error(request: &Value, error: &str) -> Value {
    let mut response = json!({"error":error});
    if request["action"] == "enroll" {
        response["code"] = json!(if error == "autonomy_registration_scope_changed" {
            "autonomy_registration_scope_changed"
        } else if error.starts_with("autonomy_storage:") {
            "autonomy_registration_unknown"
        } else {
            "autonomy_registration_rejected"
        });
    }
    response
}
pub fn automatic_allowed(session: &str) -> bool {
    let Some(app) = APP.get() else {
        return true;
    };
    let state = runtime(app);
    match state.find(session) {
        Ok(Some(goal)) => {
            state.with_repo(|r| r.auto_reply_ready(&goal.id)).unwrap_or(false) && authorize_goal(&state, &goal.id).is_ok()
        }
        Ok(None) => true,
        Err(_) => !managed(session),
    }
}
pub fn guard_user_stop(session: &str) -> Result<()> {
    if let Some(app) = APP.get() {
        let state = runtime(app);
        if let Some(goal) = state.find(session)? {
            if goal.needs_legacy_handoff() { return guard_send(session, false); }
            if !goal.phase.terminal() { authorize_goal(&state, &goal.id)?; }
            if state.with_repo(|r| Ok(r.runtime(&goal.id)?.stop_requested))? {
                return Ok(());
            }
        }
    }
    guard_send(session, false)
}
/// 只读检查：供会话转移判断是否被「按目标执行」托管占用，不会暂停或修改任务状态。
pub(crate) fn guard_handoff(session: &str) -> Result<()> {
    let Some(app) = APP.get() else {
        return Ok(());
    };
    let state = runtime(app);
    let found = match state.find(session) {
        Ok(v) => v,
        Err(_) if !managed(session) => None,
        Err(e) => return Err(e),
    };
    if let Some(goal) = found {
        state.with_repo(|repo| repo.guard_handoff(&goal.id, session))?;
    }
    Ok(())
}

pub fn guard_send(session: &str, automatic: bool) -> Result<()> {
    if INTERNAL.with(Cell::get) {
        return Ok(());
    }
    let Some(app) = APP.get() else {
        return Ok(());
    };
    if automatic {
        return if automatic_allowed(session) {
            Ok(())
        } else {
            Err("此会话由托管控制器统一派发，旧自动回复未发送".into())
        };
    }
    let _dispatch = dispatch_boundary()?;
    let state = runtime(app);
    let found = match state.find(session) {
        Ok(v) => v,
        Err(_) if !managed(session) => None,
        Err(e) => return Err(e),
    };
    if let Some(goal) = found {
        if goal.needs_legacy_handoff() { return legacy_manual_handoff(app, &state, session, &goal); }
        if !goal.phase.terminal() { authorize_goal(&state, &goal.id)?; }
        if state.with_repo(|r| {
            Ok(r.runtime(&goal.id)?.stop_requested && r.claim_token(&goal.id)?.is_some())
        })? {
            return Err("托管原回合仍在收束，确认停止后再发送人工消息".into());
        }
        if goal.mode == Mode::Unattended && !goal.phase.terminal() {
            if matches!(
                goal.phase,
                Phase::Running | Phase::Quiescing | Phase::Verifying
            ) {
                if let Some(last) = state
                    .active_clocks
                    .lock()
                    .map_err(|_| "autonomy_clock_lock")?
                    .remove(&goal.id)
                {
                    state.with_repo(|r| {
                        r.record_active(
                            &goal.id,
                            goal.generation,
                            last.elapsed().as_millis().min(u64::MAX as u128) as u64,
                        )
                    })?;
                }
            }
            let operation = format!("manual-{}", crate::store::gen_id("takeover"));
            let paused = state.with_repo(|r| {
                r.control_once(
                    &operation,
                    &goal.id,
                    goal.control_revision,
                    ControlAction::Pause,
                )
            })?;
            let mut execution = state.with_repo(|r| r.runtime(&goal.id))?;
            execution.manual_takeover = true;
            execution.wait_for_manual_turn = true;
            execution.stop_requested = false;
            execution.message = "人工已接管，托管派发已冻结".into();
            state.with_repo(|r| r.save_runtime(&goal.id, paused.generation, &execution))?;
            crate::bridge::request_state_push();
        }
    }
    Ok(())
}

pub(crate) fn pause_for_chatgpt_lifecycle(store: &Store, session: &str, revision: u64) -> Result<()> {
    let Some(app) = APP.get() else { return Ok(()); };
    if app.try_state::<Store>().is_none_or(|current| current.dir() != store.dir()) { return Ok(()); }
    let state = runtime(app);
    let Some(goal) = state.find(session)? else { return Ok(()); };
    if goal.mode == Mode::Unattended && !goal.phase.terminal() {
        state.with_repo(|repo| repo.control_once(
            &format!("chatgpt-lifecycle-{}-{revision}-{}", goal.id, goal.control_revision),
            &goal.id, goal.control_revision, ControlAction::Pause,
        ))?;
    }
    Ok(())
}

/// The old record knows its workspace and thread but cannot authorize new work
/// for a particular member. A manual send can retire it after checking the
/// original binding. Its receipts and ownerless historical data stay intact.
fn legacy_manual_handoff(app: &AppHandle, state: &Runtime, session: &str, goal: &Goal) -> Result<()> {
    let identity = crate::quota::chatgpt_execution_identity();
    let owner = chatgpt_owner(&identity).filter(|owner| owner.account_id == goal.account_id)
        .ok_or("请先登录此旧会话的原工作区账号")?;
    let store = app.state::<Store>();
    let binding = state.with_repo(|repo| repo.binding(&goal.id))?.ok_or("autonomy_binding_missing")?;
    let thread_pending = goal.awaits_native_thread(session);
    let matches = store.read(|data| data.sessions.sessions.iter().find(|row| row.id == session).is_some_and(|row| {
        let thread = row.extra.get("chatgptThreadId").and_then(Value::as_str).filter(|id| !id.is_empty());
        binding.session_id == session && row.workspace_is_authoritative()
            && row.workspace.as_deref().is_some_and(|path| same_project(path, &binding.workspace))
            && thread == (!thread_pending).then_some(goal.thread_id.as_str())
            && row.extra.get("chatgptAutonomyAccountId").and_then(Value::as_str).is_none_or(|id| id == owner.account_id)
            && row.extra.get("chatgptAutonomyUserId").and_then(Value::as_str).is_none_or(|id| Some(id) == owner.user_id)
    }));
    if !matches { return Err("旧版任务的原会话或项目无法核实".into()); }
    let (execution, claimed) = state.with_repo(|repo| Ok((repo.runtime(&goal.id)?, repo.claim_token(&goal.id)?.is_some())))?;
    if execution.stop_requested && !execution.pause_after_quiesce && goal.mode == Mode::Off {
        return Err("旧版自动执行仍在收束或核对投递，请等原回合结束后再发送".into());
    }
    if thread_pending {
        if claimed || execution.thread_start_requested || goal.rounds_reserved != 0 || goal.rounds_used != 0 {
            return Err("旧版任务的原生线程仍待核对".into());
        }
    } else {
        crate::platforms::chatgpt_native::verify_legacy_thread(&binding.workspace, &goal.thread_id, owner)?;
    }
    if chatgpt_owner(&crate::quota::chatgpt_execution_identity()) != Some(owner) {
        return Err("autonomy_goal_account_changed".into());
    }
    if !claimed {
        let wait = app.state::<WaitState>();
        if wait.is_replying(session) || wait.has_pending_for_session(session) || crate::platforms::chatgpt_native::is_generating(session) {
            return Err("原会话仍有回合或交互待完成".into());
        }
        if !execution.verification_directory.is_empty() { worker::verification_drained(&execution)?; }
    }
    let retired = state.with_repo(|repo| repo.control_once(
        &format!("legacy-handoff-{}", crate::store::gen_id("stop")), &goal.id, goal.control_revision, ControlAction::Stop,
    ))?;
    crate::bridge::request_state_push();
    if retired.phase == Phase::Cancelled { Ok(()) } else {
        Err("旧版自动执行正在收束原回合，结束后可发送人工消息".into())
    }
}

fn publish_notices(app: &AppHandle) {
    use tauri::Emitter;
    use tauri_plugin_notification::NotificationExt;
    let state = runtime(app);
    let now = crate::store::now_ms();
    let Ok(notices) = state.with_repo(|r| r.pending_notices(now)) else { return; };
    for n in notices {
        let Some(goal_id) = n["goalId"].as_str() else { continue; };
        if authorize_goal(&state,goal_id).is_err(){continue;}
        let Ok(Some(binding)) = state.with_repo(|r| r.binding(goal_id)) else { continue; };
        let title = if n["phase"] == "completed" { "自动执行已完成" } else { "自动执行需要关注" };
        let body = state.with_repo(|r| r.runtime(goal_id)).ok().map(|s| s.message)
            .filter(|s| !s.is_empty()).unwrap_or_else(|| n["body"].as_str().unwrap_or("").into());
        let notice = json!({"sessionId":binding.session_id,"title":title,"body":body,"goalId":goal_id,"noticeId":n["id"]});
        if n["desktopStatus"]!="accepted" {let _ = app.emit("session-autonomy:notice", &notice);}
        let notice_id=n["id"].as_str().unwrap_or("");
        let attempt=n["attempts"].as_u64().unwrap_or(0);
        let mobile=app.try_state::<crate::mobile::MobileState>();
        let targets=mobile.as_ref().map(|m|m.autonomy_push_targets()).unwrap_or_default();
        let identities = targets.iter().map(|(identity, _)| identity.clone()).collect::<Vec<_>>();
        if let Ok(pending)=state.with_repo(|r|r.mobile_notice_targets(notice_id,attempt,&identities)){
            if let Some(mobile)=mobile {
                for (identity,target) in targets {
                    let key = &identity.binding_key;
                    if !pending.contains(key){continue;}
                    // Recheck the goal before every slow network side effect.
                    if authorize_goal(&state,goal_id).is_err() || !state.with_repo(|r|r.notice_is_current(notice_id,attempt)).unwrap_or(false){break;}
                    let report=mobile.deliver_autonomy_notice(&notice,key,&target);
                    let status=if report.sent>0{"accepted"}else if !report.pruned.is_empty(){"expired"}else{"retrying"};
                    let _=state.with_repo(|r|r.finish_mobile_notice(notice_id,attempt,key,status));
                }
            }
        }
        if authorize_goal(&state,goal_id).is_err() || !state.with_repo(|r|r.notice_is_current(notice_id,attempt)).unwrap_or(false){continue;}
        let result = if n["desktopStatus"]=="accepted" {Ok(())} else {app.notification().builder().title(title).body(&body).show()};
        let error = result.err().map(|e| e.to_string());
        let _ = state.with_repo(|r| r.finish_notice(notice_id, attempt, crate::store::now_ms(), error.as_deref(), false));
    }
}

fn keep_awake(app: &AppHandle) {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn SetThreadExecutionState(flags: u32) -> u32;
        }
        let pending = runtime(app)
            .with_repo(|r| {
                Ok(r.list()?.iter().any(|g| {
                    g.mode == Mode::Unattended
                        && !g.phase.terminal()
                        && !g.needs_legacy_handoff()
                        && !matches!(
                            g.phase,
                            Phase::NeedsInput | Phase::AwaitingAcceptance | Phase::BudgetExhausted
                        )
                }))
            })
            .unwrap_or(false);
        unsafe {
            SetThreadExecutionState(0x80000000 | if pending { 1 } else { 0 });
        }
    }
    #[cfg(not(windows))]
    let _ = app;
}

/// UI projection only. The database remains the authority for every send.
fn project_modes(app: &AppHandle) {
    let state = runtime(app);
    let quota=crate::quota::chatgpt_pinned_identity();
    let account=chatgpt_owner(&quota);
    let Ok(modes) = state.with_repo(|r| {
        let pending=USAGE.get_or_init(Default::default).lock().map(|mut queue|queue.drain(..).collect::<Vec<_>>()).unwrap_or_default();
        if !pending.is_empty(){let mut goals=r.list()?;goals.reverse();for(session,thread,turn,usage)in pending{for goal in &goals{if goal.thread_id==thread&&r.binding(&goal.id)?.is_some_and(|b|b.session_id==session){let _=r.record_native_usage(&goal.id,&thread,&turn,&usage);break;}}}}
        let mut modes = std::collections::HashMap::new();
        for g in r.list()? {
            if let Some(b) = r.binding(&g.id)? {
                let visible=visible_account(&g,account);
                if !visible && modes.contains_key(&b.session_id){continue;}
                let allowed = visible && r.auto_reply_ready(&g.id)?;
                let revision=r.event_high_water(&g.id)?;
                let attention = if visible && g.mode == Mode::Unattended && g.phase == Phase::NeedsInput {
                    Some(r.runtime(&g.id)?.message)
                } else { None };
                let todo=if visible{goal_todo(r,&g)?}else{None};
                modes.insert(
                    b.session_id,
                    (if allowed {
                        "auto_reply"
                    } else if visible && g.mode == Mode::Unattended {
                        "unattended"
                    } else {
                        "off"
                    },revision,attention,todo,visible,
                        (visible && g.mode == Mode::Unattended && !g.phase.terminal()).then_some(g.phase)),
                );
            }
        }
        Ok(modes)
    }) else {
        return;
    };
    let store = app.state::<Store>();
    let changed = store.read(|d| {
        d.sessions.sessions.iter().any(|s| {
            modes.get(&s.id).is_some_and(|(mode,revision,attention,todo,visible,phase)| {
                s.extra.get("sessionAutonomyMode").and_then(Value::as_str) != Some(*mode) || s.extra.get("sessionAutonomyRevision").and_then(Value::as_u64)!=Some(*revision)
                    || s.extra.get("sessionAutonomyAttention").and_then(Value::as_str) != attention.as_deref()
                    || s.extra.get("sessionAutonomyTodo").and_then(Value::as_str)!=*todo
                    || s.extra.get("sessionAutonomyVisible").and_then(Value::as_bool)!=Some(*visible)
                    || s.extra.get("sessionAutonomyListPhase").and_then(Value::as_str) != json!(phase).as_str()
            })
        })
    });
    if !changed {
        return;
    }
    if store
        .mutate_sessions(|d| {
            for row in &mut d.sessions {
                if let Some((mode,revision,attention,todo,visible,phase)) = modes.get(&row.id) {
                    row.extra.insert("sessionAutonomyMode".into(), json!(mode));
                    row.extra.insert("sessionAutonomyRevision".into(),json!(revision));
                    if let Some(reason) = attention { row.extra.insert("sessionAutonomyAttention".into(),json!(reason)); }
                    else { row.extra.remove("sessionAutonomyAttention"); }
                    row.extra.insert("sessionAutonomyVisible".into(),json!(visible));
                    if let Some(phase) = phase { row.extra.insert("sessionAutonomyListPhase".into(),json!(phase)); }
                    else { row.extra.remove("sessionAutonomyListPhase"); }
                    if let Some(todo)=todo {row.extra.insert("sessionAutonomyTodo".into(),json!(todo));}
                    else{row.extra.remove("sessionAutonomyTodo");}
                }
            }
        })
        .is_ok()
    {
        use tauri::Emitter;
        let _=app.emit("session-autonomy:changed",modes);
        crate::bridge::request_state_push();
    }
}
#[cfg(test)]
#[test]
fn desktop_connection_retry_only_for_disconnected_automatic_goal() {
    let mut goal = Goal::new("auto-desktop", "account", "thread", "task").unwrap();
    let mut run = ExecutionState::default();
    goal.mode = Mode::Unattended;
    goal.phase = Phase::Reconciling;
    assert!(!desktop_connection_pending(&goal, &run));
    run.message = format!("自动核对：{}", crate::platforms::chatgpt_native::DESKTOP_DISCONNECTED);
    assert!(desktop_connection_pending(&goal, &run));
    run.stop_requested = true;
    assert!(!desktop_connection_pending(&goal, &run));
    run.stop_requested = false;
    goal.phase = Phase::Paused;
    assert!(!desktop_connection_pending(&goal, &run));
}

#[cfg(test)]
mod cursor_goal_tests {
    use super::*;
    const CURSOR: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    #[test]
    fn cursor_composer_with_a_project_can_enroll() {
        assert_eq!(
            goal_client(CURSOR, None, true).unwrap(),
            GoalClient::Cursor
        );
        let (account, thread) = cursor_goal_identity_parts(CURSOR, None).unwrap();
        assert_eq!(account, CURSOR_GOAL_ACCOUNT);
        assert_eq!(thread, CURSOR);
        let goal = Goal::new("auto-cursor", account, &thread, "把当前项目的说明补全").unwrap();
        assert_eq!(goal.account_id, "cursor-local");
        assert_eq!(goal.thread_id, CURSOR);
    }
    #[test]
    fn grok_is_rejected_and_an_authoritative_chatgpt_draft_is_admitted() {
        let err = goal_client(
            "grok-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            None,
            true,
        )
        .unwrap_err();
        assert_eq!(err, "首版托管仅支持ChatGPT会话");
        assert_eq!(goal_client("chatgpt-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",Some("chatgpt"),true).unwrap(), GoalClient::Chatgpt);
    }
    #[test]
    fn cursor_preflight_does_not_ask_for_a_chatgpt_project() {
        assert!(cursor_goal_identity_parts(CURSOR, None).is_some());
        assert!(cursor_goal_identity_parts(CURSOR, Some("chatgpt")).is_none());
        assert_eq!(
            goal_client(CURSOR, None, false).unwrap_err(),
            "会话缺少权威项目归属"
        );
    }
    #[test]
    fn cursor_local_quota_does_not_read_chatgpt() {
        assert!(cursor_quota_allows("cursor-local"));
        assert!(!cursor_quota_allows("acct-1"));
    }
    #[test]
    fn a_cursor_wait_report_is_accepted_only_for_the_same_goal() {
        let report = json!({"goalId":"auto-cursor","generation":3,"summary":"done"});
        assert!(cursor_report_accepted("auto-cursor", 3, &report));
        assert!(!cursor_report_accepted("auto-other", 3, &report));
        assert!(!cursor_report_accepted("auto-cursor", 4, &report));
    }
}
