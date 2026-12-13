//! 快捷指令按中继账号同步。判断只在这里：网页只画抽屉。
//!
//! 缓存是 `%APPDATA%/com.linger.app/quick-commands/<sha256(邮箱)>.json`。
//! 未登录不读、不写这个文件，也不把本机列表交给手机。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};

use crate::store::Store;

const MAX_COMMANDS: usize = 40;
const MAX_TEXT: usize = 2000;

static FRAME_REV: AtomicU64 = AtomicU64::new(0);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// 状态帧只读这个数，不读指令正文。没装过运行时就是 0。
pub fn published_rev() -> u64 {
    FRAME_REV.load(Ordering::Relaxed)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub id: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CacheFile {
    commands: Vec<Command>,
    dirty: bool,
    #[serde(default, rename = "lastSyncedAt")]
    last_synced_at: u64,
    #[serde(default, rename = "importAsked")]
    import_asked: bool,
    /// 中继 400 之后不再自动 PUT，直到用户再改一版。
    #[serde(default)]
    hold: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    LoggedOut,
    Pending,
    Ready,
    Conflict,
    Import,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::LoggedOut => "out",
            Phase::Pending => "pending",
            Phase::Ready => "ready",
            Phase::Conflict => "conflict",
            Phase::Import => "import",
        }
    }
}

#[derive(Clone, Debug)]
struct ServerSnap {
    updated_at: u64,
    commands: Vec<Command>,
}

struct Inflight {
    epoch: u64,
    gen: u64,
    writes: u64,
}

struct Inner {
    dir: PathBuf,
    email: String,
    session: String,
    relay_origin: String,
    epoch: u64,
    phase: Phase,
    commands: Vec<Command>,
    dirty: bool,
    last_synced_at: u64,
    import_asked: bool,
    hold: bool,
    auth_stopped: bool,
    writes: u64,
    put_generation: u64,
    put_in_flight: bool,
    /// 传输失败后再试一次。停在 1 次，避免账号一直不可达时把线程打满。
    transport_fails: u32,
    inflight: Option<Inflight>,
    rev: u64,
    local_texts: Vec<String>,
    server: Option<ServerSnap>,
    error: String,
}

pub(crate) trait CommandRelay: Send + Sync {
    fn get_commands(&self, token: &str) -> RelayResult;
    fn put_commands(&self, token: &str, commands: &[Command]) -> RelayResult;
    fn get_commands_at(&self, _origin: &str, token: &str) -> RelayResult { self.get_commands(token) }
    fn put_commands_at(&self, _origin: &str, token: &str, commands: &[Command]) -> RelayResult { self.put_commands(token,commands) }
}

#[derive(Clone, Debug)]
pub(crate) enum RelayResult {
    Saved { updated_at: u64, commands: Vec<Command> },
    Status(u16),
    Transport,
    /// 测试把响应留到以后再交，用来模拟较早的 PUT 晚到。
    Deferred,
}

pub struct QuickCommands {
    inner: Mutex<Inner>,
    relay: Arc<dyn CommandRelay>,
    app: Mutex<Option<AppHandle>>,
    me: Mutex<Weak<QuickCommands>>,
    inline: bool,
    reports_frame: AtomicBool,
}

pub fn install(dir: PathBuf) -> Arc<QuickCommands> {
    QuickCommands::open(dir, Arc::new(HttpRelay), false, true)
}

pub fn boot(app: &AppHandle) {
    on_account_changed(app);
}

pub fn on_account_changed(app: &AppHandle) {
    let Some(qc) = app.try_state::<Arc<QuickCommands>>() else {
        return;
    };
    if let Ok(mut slot) = qc.app.lock() {
        if slot.is_none() {
            *slot = Some(app.clone());
        }
    }
    let store = app.state::<Store>();
    let public = crate::mobile::relay::PUBLIC_RELAY_URL;
    let (key, session, origin) = if let Some(vault)=app.try_state::<crate::account_vault::AccountVault>() {
        if !vault.ready() { (String::new(),String::new(),public.to_owned()) } else {
            vault.snapshot().ok().and_then(|data|data.active().cloned().map(|account|(data.relay_origin,account))).map(|(origin,account)| {
                let base=account.user_id.as_ref().map(|id|format!("user:{id}")).unwrap_or_else(||format!("local:{}",account.id));
                let key=if origin==public {base} else {format!("relay:{}:{base}",sha256_hex(origin.as_bytes()))};
                if origin==public {
                    if let Some(target)=cache_path(store.dir(),&key).filter(|path|!path.exists()) {
                        let legacy=if account.user_id.is_none(){account.email.clone()}else{format!("local:{}",account.id)};
                        if let Some(cache)=read_cache(store.dir(),&legacy) {
                            if let Ok(bytes)=serde_json::to_vec_pretty(&cache){let _=atomic_write(&target,&bytes);}
                        }
                    }
                }
                (key,account.credential,origin)
            }).unwrap_or_else(||(String::new(),String::new(),public.to_owned()))
        }
    } else { store.read(|data|(data.settings.mobile_account_email.clone(),data.settings.mobile_account_session.clone(),public.to_owned())) };
    // Begin synchronously: an older thread cannot become the active account
    // merely because the scheduler started it after a newer one.
    let Some(epoch)=qc.begin_account_at(&key,&session,&origin) else { return; };
    if store.read(|d|d.settings.mobile_e2ee_required) {
        { let mut inner=qc.lock();if inner.epoch==epoch {inner.auth_stopped=true;inner.phase=Phase::Ready;inner.error="端到端加密模式：快捷指令仅保存在此电脑，通过加密通道提供给手机。".into();} }
        qc.publish();return;
    }
    let qc = Arc::clone(&*qc);
    let _ = std::thread::Builder::new().name("linger-quick-commands".into()).spawn(move || {
        if qc.lock().epoch != epoch { return; }
        let result=qc.relay.get_commands_at(&origin,&session);
        qc.on_get(epoch,result);
    });
}

pub(crate) fn pause_account(app:&AppHandle) {
    if let Some(qc)=app.try_state::<Arc<QuickCommands>>(){qc.begin_account("","");}
}

#[tauri::command]
pub fn quick_commands_state(app: AppHandle) -> Value {
    app.state::<Arc<QuickCommands>>().drawer_json()
}

#[tauri::command]
pub fn quick_commands_save(app: AppHandle, commands: Vec<Command>) -> Value {
    let qc = app.state::<Arc<QuickCommands>>();
    let value = serde_json::to_value(&commands).unwrap_or(Value::Null);
    qc.replace_commands(&value);
    qc.drawer_json()
}

#[tauri::command]
pub fn quick_commands_resolve(app: AppHandle, choice: String) -> Value {
    let qc = app.state::<Arc<QuickCommands>>();
    qc.resolve(&choice);
    qc.drawer_json()
}

#[tauri::command]
pub fn quick_commands_bind_local(app: AppHandle, texts: Vec<String>) -> Value {
    let qc = app.state::<Arc<QuickCommands>>();
    qc.bind_local(texts);
    qc.drawer_json()
}

#[tauri::command]
pub fn quick_commands_import(app: AppHandle, accept: bool) -> Value {
    let qc = app.state::<Arc<QuickCommands>>();
    if accept {
        qc.accept_import();
    } else {
        qc.dismiss_import();
    }
    qc.drawer_json()
}

impl QuickCommands {
    fn open(
        dir: PathBuf,
        relay: Arc<dyn CommandRelay>,
        inline: bool,
        reports_frame: bool,
    ) -> Arc<Self> {
        let qc = Arc::new(Self {
            inner: Mutex::new(Inner {
                dir,
                email: String::new(),
                session: String::new(),
                relay_origin: crate::mobile::relay::PUBLIC_RELAY_URL.to_owned(),
                epoch: 0,
                phase: Phase::LoggedOut,
                commands: Vec::new(),
                dirty: false,
                last_synced_at: 0,
                import_asked: false,
                hold: false,
                auth_stopped: false,
                writes: 0,
                put_generation: 0,
                put_in_flight: false,
                transport_fails: 0,
                inflight: None,
                rev: 0,
                local_texts: Vec::new(),
                server: None,
                error: String::new(),
            }),
            relay,
            app: Mutex::new(None),
            me: Mutex::new(Weak::new()),
            inline,
            reports_frame: AtomicBool::new(reports_frame),
        });
        *qc.me.lock().expect("quick commands self") = Arc::downgrade(&qc);
        qc
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("quick commands lock")
    }

    fn begin_account(&self, email: &str, session: &str) -> Option<u64> {
        self.begin_account_at(email,session,crate::mobile::relay::PUBLIC_RELAY_URL)
    }

    fn begin_account_at(&self, email: &str, session: &str, origin: &str) -> Option<u64> {
        let email = email.trim().to_lowercase();
        let session = session.trim().to_string();
        let epoch = {
            let mut g = self.lock();
            g.epoch += 1;
            g.put_generation += 1;
            g.put_in_flight = false;
            g.inflight = None;
            g.email = email.clone();
            g.session = session.clone();
            g.relay_origin = origin.to_owned();
            g.error.clear();
            g.auth_stopped = false;
            g.server = None;
            if session.is_empty() {
                g.phase = Phase::LoggedOut;
                g.commands.clear();
                g.dirty = false;
                g.last_synced_at = 0;
                g.import_asked = false;
                g.hold = false;
                drop(g);
                self.publish();
                return None;
            }
            match read_cache(&g.dir, &email) {
                Some(cache) => {
                    g.commands = cache.commands;
                    g.dirty = cache.dirty;
                    g.last_synced_at = cache.last_synced_at;
                    g.import_asked = cache.import_asked;
                    g.hold = cache.hold;
                }
                None => {
                    g.commands.clear();
                    g.dirty = false;
                    g.last_synced_at = 0;
                    g.import_asked = false;
                    g.hold = false;
                }
            }
            g.phase = Phase::Pending;
            let epoch = g.epoch;
            drop(g);
            self.publish();
            epoch
        };
        Some(epoch)
    }

    pub fn apply_account(&self,email:&str,session:&str) {
        if let Some(epoch)=self.begin_account(email,session){let result=self.relay.get_commands(session);self.on_get(epoch,result);}
    }

    fn on_get(&self, epoch: u64, result: RelayResult) {
        let follow_put = {
            let mut g = self.lock();
            if g.epoch != epoch {
                return;
            }
            match result {
                RelayResult::Saved {
                    updated_at,
                    commands,
                } => self.adopt_get(&mut g, updated_at, commands),
                RelayResult::Status(401) | RelayResult::Status(403) => {
                    g.auth_stopped = true;
                    g.phase = Phase::Ready;
                    false
                }
                RelayResult::Deferred => false,
                RelayResult::Status(_) | RelayResult::Transport => {
                    // 404、5xx、网络失败：不当成空列表，不上传，不清缓存。
                    g.phase = Phase::Ready;
                    false
                }
            }
        };
        if follow_put {
            self.start_put();
        }
        self.publish();
    }

    fn adopt_get(&self, g: &mut Inner, updated_at: u64, commands: Vec<Command>) -> bool {
        if !g.dirty {
            g.commands = commands;
            g.last_synced_at = updated_at;
            g.hold = false;
            g.error.clear();
            g.save();
            g.phase = if offer_import(updated_at, g.import_asked, &g.local_texts) {
                Phase::Import
            } else {
                Phase::Ready
            };
            return false;
        }
        if updated_at != g.last_synced_at {
            g.server = Some(ServerSnap {
                updated_at,
                commands,
            });
            g.phase = Phase::Conflict;
            return false;
        }
        if g.hold {
            g.phase = Phase::Ready;
            return false;
        }
        g.phase = Phase::Ready;
        true
    }

    pub fn bind_local(&self, texts: Vec<String>) {
        let texts = texts
            .into_iter()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
            .take(MAX_COMMANDS)
            .collect::<Vec<_>>();
        let mut g = self.lock();
        if g.local_texts == texts {
            return;
        }
        g.local_texts = texts;
        if g.phase == Phase::Ready
            && g.last_synced_at == 0
            && offer_import(0, g.import_asked, &g.local_texts)
            && !g.dirty
            && !g.session.is_empty()
        {
            g.phase = Phase::Import;
            drop(g);
            self.publish();
        }
    }

    pub fn resolve(&self, choice: &str) {
        // Esc、关闭、点外面都走这里的「不是 local」。取消不能变成上传本机。
        let keep_local = choice == "local";
        let mut follow = false;
        {
            let mut g = self.lock();
            if g.phase != Phase::Conflict {
                return;
            }
            if keep_local {
                g.server = None;
                g.phase = Phase::Ready;
                g.dirty = true;
                g.hold = false;
                g.error.clear();
                g.save();
                follow = true;
            } else if let Some(server) = g.server.take() {
                g.commands = server.commands;
                g.last_synced_at = server.updated_at;
                g.dirty = false;
                g.hold = false;
                g.error.clear();
                g.save();
                g.phase = if offer_import(server.updated_at, g.import_asked, &g.local_texts) {
                    Phase::Import
                } else {
                    Phase::Ready
                };
            }
        }
        if follow {
            self.start_put();
        }
        self.publish();
    }

    pub fn accept_import(&self) {
        {
            let mut g = self.lock();
            if g.phase != Phase::Import {
                return;
            }
            g.commands = texts_to_commands(&g.local_texts);
            g.import_asked = true;
            g.dirty = true;
            g.hold = false;
            g.phase = Phase::Ready;
            g.error.clear();
            g.writes += 1;
            g.save();
        }
        self.start_put();
        self.publish();
    }

    pub fn dismiss_import(&self) {
        {
            let mut g = self.lock();
            if g.phase != Phase::Import {
                return;
            }
            g.import_asked = true;
            g.commands.clear();
            g.dirty = false;
            g.hold = false;
            g.phase = Phase::Ready;
            g.save();
        }
        self.publish();
    }

    fn replace_commands(&self, value: &Value) {
        let normalized = match normalize_commands(value) {
            Ok(commands) => commands,
            Err(error) => {
                let mut g = self.lock();
                g.error = error.to_string();
                drop(g);
                self.publish();
                return;
            }
        };
        let follow = {
            let mut g = self.lock();
            if g.phase == Phase::LoggedOut || g.session.is_empty() {
                g.error = "还没有登录".to_string();
                false
            } else {
                let follow = apply_commands(&mut g, normalized);
                follow
            }
        };
        if follow {
            self.start_put();
        }
        self.publish();
    }

    pub fn api_get(&self) -> Value {
        let g = self.lock();
        if g.phase == Phase::LoggedOut {
            return json!({
                "ok": true,
                "pending": false,
                "updatedAt": 0,
                "commands": [],
            });
        }
        // 只有账号列表还在向中继要的时候才算正在读。导入和冲突已经有结果，
        // 不能再让手机停在「正在读取」。
        if g.phase == Phase::Pending {
            return json!({
                "ok": true,
                "pending": true,
                "updatedAt": 0,
                "commands": [],
            });
        }
        json!({
            "ok": true,
            "pending": false,
            "updatedAt": g.last_synced_at,
            "commands": g.commands,
            "importOffer": g.phase == Phase::Import,
            "conflict": g.phase == Phase::Conflict,
        })
    }

    pub fn api_post(&self, body: &Value) -> (u16, Value) {
        #[cfg(test)]
        if let Some(hook) = take_before_phone_write() {
            hook(self);
        }
        // 判定和写入在同一把锁里。放锁后再写，桌面在这个窗口里的保存会被手机盖掉。
        let mut follow = false;
        let decision = {
            let mut g = self.lock();
            if g.phase == Phase::LoggedOut || g.session.is_empty() {
                PhoneDecision::LoggedOut
            } else if matches!(g.phase, Phase::Pending | Phase::Conflict)
                || g.dirty
                || g.put_in_flight
                || g.auth_stopped
            {
                // dirty 也算还没定：同一份 updatedAt 再 409 带回列表会让手机死循环。
                PhoneDecision::Pending
            } else {
                let base = body.get("baseUpdatedAt").and_then(json_u64);
                if base != Some(g.last_synced_at) {
                    PhoneDecision::Stale
                } else {
                    let Some(list) = body.get("commands") else {
                        return (400, json!({ "ok": false, "error": "指令格式不对" }));
                    };
                    match normalize_commands(list) {
                        Err(error) => {
                            return (400, json!({ "ok": false, "error": error }));
                        }
                        Ok(commands) => {
                            follow = apply_commands(&mut g, commands);
                            PhoneDecision::Accept
                        }
                    }
                }
            }
        };
        if follow {
            self.start_put();
        }
        match decision {
            PhoneDecision::LoggedOut => (
                400,
                json!({ "ok": false, "error": "登录电脑上的账号后才能保存" }),
            ),
            PhoneDecision::Pending => (409, json!({ "ok": false, "pending": true })),
            PhoneDecision::Stale => {
                let g = self.lock();
                (
                    409,
                    json!({
                        "ok": false,
                        "pending": false,
                        "updatedAt": g.last_synced_at,
                        "commands": g.commands,
                    }),
                )
            }
            PhoneDecision::Accept => {
                self.publish();
                let g = self.lock();
                let pending = g.dirty || g.put_in_flight;
                (
                    if pending { 202 } else { 200 },
                    json!({
                        "ok": true,
                        "pending": pending,
                        "updatedAt": g.last_synced_at,
                        "commands": g.commands,
                    }),
                )
            }
        }
    }

    fn start_put(&self) {
        let job = {
            let mut g = self.lock();
            if g.put_in_flight
                || g.hold
                || g.auth_stopped
                || g.session.is_empty()
                || g.phase != Phase::Ready
                || !g.dirty
            {
                return;
            }
            g.put_generation += 1;
            g.put_in_flight = true;
            let epoch = g.epoch;
            let gen = g.put_generation;
            let writes = g.writes;
            g.inflight = Some(Inflight { epoch, gen, writes });
            (epoch, gen, writes, g.session.clone(), g.commands.clone(), g.relay_origin.clone())
        };
        let (epoch, gen, writes, token, commands, origin) = job;
        if self.inline {
            let result = self.relay.put_commands_at(&origin, &token, &commands);
            if !matches!(result, RelayResult::Deferred) {
                self.finish_put(epoch, gen, writes, result);
            }
            return;
        }
        let relay = Arc::clone(&self.relay);
        let weak = self.me.lock().expect("quick commands self").clone();
        let _ = std::thread::Builder::new()
            .name("linger-quick-commands-put".into())
            .spawn(move || {
                let result = relay.put_commands_at(&origin, &token, &commands);
                if matches!(result, RelayResult::Deferred) {
                    return;
                }
                if let Some(qc) = weak.upgrade() {
                    qc.finish_put(epoch, gen, writes, result);
                }
            });
    }

    fn finish_put(&self, epoch: u64, gen: u64, writes: u64, result: RelayResult) {
        let follow = {
            let mut g = self.lock();
            if g.epoch != epoch || g.put_generation != gen {
                return;
            }
            g.put_in_flight = false;
            g.inflight = None;
            match result {
                RelayResult::Saved {
                    updated_at,
                    commands,
                } => {
                    // The remote base moved even if a newer edit is already
                    // waiting locally. Keep that edit dirty, but remember the
                    // confirmed timestamp so reconnect doesn't conflict with
                    // our own earlier save.
                    g.last_synced_at = updated_at;
                    g.transport_fails = 0;
                    if g.writes == writes {
                        g.commands = commands;
                        g.dirty = false;
                        g.hold = false;
                        g.error.clear();
                    }
                    g.save();
                    g.dirty && !g.hold && !g.auth_stopped && g.phase == Phase::Ready
                }
                RelayResult::Status(400) => {
                    g.hold = true;
                    g.dirty = true;
                    g.error = "这条没写上".to_string();
                    g.save();
                    false
                }
                RelayResult::Status(401) | RelayResult::Status(403) => {
                    g.auth_stopped = true;
                    g.dirty = true;
                    g.save();
                    false
                }
                RelayResult::Deferred => false,
                RelayResult::Status(status) if (500..600).contains(&status) => {
                    retry_transport(&mut g)
                }
                RelayResult::Transport => retry_transport(&mut g),
                RelayResult::Status(_) => {
                    g.dirty = true;
                    g.save();
                    false
                }
            }
        };
        if follow {
            self.start_put();
        }
        self.publish();
    }

    fn publish(&self) {
        let (rev, snapshot) = {
            let mut g = self.lock();
            g.rev = g.rev.saturating_add(1);
            (g.rev, drawer_json(&g))
        };
        if self.reports_frame.load(Ordering::Relaxed) {
            FRAME_REV.store(rev, Ordering::Relaxed);
        }
        let _ = crate::bridge::request_state_push();
        let app = self.app.lock().expect("quick commands app").clone();
        if let Some(app) = app {
            let _ = app.emit("linger:quick-commands", snapshot);
        }
    }

    fn drawer_json(&self) -> Value {
        drawer_json(&self.lock())
    }

    #[cfg(test)]
    fn deliver(&self, result: RelayResult) {
        let job = {
            let g = self.lock();
            g.inflight
                .as_ref()
                .map(|job| (job.epoch, job.gen, job.writes))
        };
        if let Some((epoch, gen, writes)) = job {
            self.finish_put(epoch, gen, writes, result);
        }
    }
}

fn drawer_json(g: &Inner) -> Value {
    let logged_in = g.phase != Phase::LoggedOut;
    json!({
        "loggedIn": logged_in,
        "phase": g.phase.as_str(),
        "commands": if logged_in { json!(g.commands) } else { Value::Null },
        "updatedAt": g.last_synced_at,
        "rev": g.rev,
        "error": g.error,
        "conflict": g.phase == Phase::Conflict,
        "importOffer": g.phase == Phase::Import,
    })
}

enum PhoneDecision {
    LoggedOut,
    Pending,
    Stale,
    Accept,
}

fn retry_transport(g: &mut Inner) -> bool {
    g.dirty = true;
    g.transport_fails = g.transport_fails.saturating_add(1);
    g.save();
    g.transport_fails <= 1 && !g.hold && !g.auth_stopped && g.phase == Phase::Ready
}

fn apply_commands(g: &mut Inner, commands: Vec<Command>) -> bool {
    g.commands = commands;
    g.dirty = true;
    g.hold = false;
    g.error.clear();
    g.writes += 1;
    if g.phase == Phase::Import {
        g.import_asked = true;
        g.phase = Phase::Ready;
    }
    g.save();
    g.phase == Phase::Ready && !g.put_in_flight && !g.auth_stopped
}

impl Inner {
    fn save(&self) {
        let Some(path) = cache_path(&self.dir, &self.email) else {
            return;
        };
        let file = CacheFile {
            commands: self.commands.clone(),
            dirty: self.dirty,
            last_synced_at: self.last_synced_at,
            import_asked: self.import_asked,
            hold: self.hold,
        };
        if let Ok(text) = serde_json::to_vec_pretty(&file) {
            if let Err(error) = atomic_write(&path, &text) {
                eprintln!("[quick-commands] 缓存没写上: {error}");
            }
        }
    }
}

fn offer_import(updated_at: u64, import_asked: bool, local_texts: &[String]) -> bool {
    updated_at == 0 && !import_asked && !local_texts.is_empty()
}

/// 冲突框的 Esc、关闭、点外面。不是「用这台电脑的」。
pub(crate) fn dismiss_keeps_server(choice: &str) -> bool {
    choice != "local"
}

fn texts_to_commands(texts: &[String]) -> Vec<Command> {
    texts
        .iter()
        .map(|text| Command {
            id: fresh_id(),
            text: text.clone(),
        })
        .collect()
}

fn normalize_commands(value: &Value) -> Result<Vec<Command>, &'static str> {
    let Some(list) = value.as_array() else {
        return Err("指令格式不对");
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in list {
        let Some(obj) = item.as_object() else {
            return Err("指令项格式无效");
        };
        let Some(text) = obj.get("text").and_then(Value::as_str) else {
            return Err("指令项格式无效");
        };
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if text.chars().count() > MAX_TEXT {
            return Err("指令太长");
        }
        if out.len() >= MAX_COMMANDS {
            return Err("指令太多");
        }
        let raw_id = obj.get("id").and_then(Value::as_str).unwrap_or("");
        let mut id = raw_id.to_string();
        if !id_ok(&id) || !seen.insert(id.clone()) {
            id = fresh_id();
            seen.insert(id.clone());
        }
        out.push(Command {
            id,
            text: text.to_string(),
        });
    }
    Ok(out)
}

fn id_ok(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("c_") else {
        return false;
    };
    (1..=40).contains(&rest.len())
        && rest
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn fresh_id() -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!("c_{n:x}")
}

fn json_u64(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_i64()
            .filter(|n| *n >= 0)
            .map(|n| n as u64)
    })
}

fn cache_path(dir: &Path, email: &str) -> Option<PathBuf> {
    let email = email.trim();
    if email.is_empty() {
        return None;
    }
    Some(
        dir.join("quick-commands")
            .join(format!("{}.json", sha256_hex(email.as_bytes()))),
    )
}

fn read_cache(dir: &Path, email: &str) -> Option<CacheFile> {
    let path = cache_path(dir, email)?;
    read_cache_file(&path).or_else(|| read_cache_file(&path.with_extension("bak")))
}

fn read_cache_file(path: &Path) -> Option<CacheFile> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// 先把旧文件挪到旁边，新文件就位后再删。换名失败就把旧文件搬回来。
/// 正本缺失时 `read_cache` 读这份备份，避免删完正本、改名还没完成时崩溃把未同步的指令丢掉。
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("tmp");
    let bak = path.with_extension("bak");
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    if path.exists() {
        if bak.exists() {
            fs::remove_file(&bak).map_err(|e| e.to_string())?;
        }
        if let Err(error) = fs::rename(path, &bak) {
            let _ = fs::remove_file(&tmp);
            return Err(error.to_string());
        }
    }
    if replace_should_fail() {
        restore_backup(path, &bak);
        let _ = fs::remove_file(&tmp);
        return Err("rename failed".to_string());
    }
    match fs::rename(&tmp, path) {
        Ok(()) => {
            let _ = fs::remove_file(&bak);
            Ok(())
        }
        Err(error) => {
            restore_backup(path, &bak);
            Err(error.to_string())
        }
    }
}

fn restore_backup(path: &Path, bak: &Path) {
    if !path.exists() && bak.exists() {
        let _ = fs::rename(bak, path);
    }
}

fn replace_should_fail() -> bool {
    #[cfg(test)]
    {
        FAIL_REPLACE.with(|cell| cell.get())
    }
    #[cfg(not(test))]
    {
        false
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_REPLACE: std::cell::Cell<bool> = std::cell::Cell::new(false);
    static BEFORE_PHONE_WRITE: std::cell::Cell<Option<fn(&QuickCommands)>> = std::cell::Cell::new(None);
}

#[cfg(test)]
fn testing_fail_replace(fail: bool) {
    FAIL_REPLACE.with(|cell| cell.set(fail));
}

#[cfg(test)]
fn testing_before_phone_write(hook: fn(&QuickCommands)) {
    BEFORE_PHONE_WRITE.with(|cell| cell.set(Some(hook)));
}

#[cfg(test)]
fn take_before_phone_write() -> Option<fn(&QuickCommands)> {
    BEFORE_PHONE_WRITE.with(|cell| cell.take())
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xf) as usize] as char);
    }
    out
}

struct HttpRelay;

impl CommandRelay for HttpRelay {
    fn get_commands(&self, token: &str) -> RelayResult {
        exchange_at(crate::mobile::relay::PUBLIC_RELAY_URL, token, None)
    }

    fn put_commands(&self, token: &str, commands: &[Command]) -> RelayResult {
        exchange_at(crate::mobile::relay::PUBLIC_RELAY_URL, token, Some(commands))
    }
    fn get_commands_at(&self, origin: &str, token: &str) -> RelayResult { exchange_at(origin,token,None) }
    fn put_commands_at(&self, origin: &str, token: &str, commands: &[Command]) -> RelayResult { exchange_at(origin,token,Some(commands)) }
}

fn exchange_at(origin: &str, token: &str, commands: Option<&[Command]>) -> RelayResult {
    let Ok(origin)=crate::mobile::relay::normalize_origin(origin) else { return RelayResult::Transport; };
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .build()
    {
        Ok(client) => client,
        Err(_) => return RelayResult::Transport,
    };
    let url = format!(
        "{}/_account/commands",
        origin
    );
    let mut builder = if commands.is_some() {
        client.put(url)
    } else {
        client.get(url)
    };
    builder = builder.bearer_auth(token);
    if let Some(commands) = commands {
        builder = builder.json(&json!({ "commands": commands }));
    }
    let response = match builder.send() {
        Ok(response) => response,
        Err(_) => return RelayResult::Transport,
    };
    let status = response.status().as_u16();
    let text = response.text().unwrap_or_default();
    if status != 200 {
        return RelayResult::Status(status);
    }
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let updated_at = body.get("updatedAt").and_then(json_u64).unwrap_or(0);
    let commands = body
        .get("commands")
        .and_then(|value| normalize_commands(value).ok())
        .unwrap_or_default();
    RelayResult::Saved {
        updated_at,
        commands,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct MemRelay {
        gets: Mutex<Vec<RelayResult>>,
        puts: Mutex<Vec<RelayResult>>,
        put_log: Mutex<Vec<Vec<Command>>>,
        put_count: AtomicUsize,
    }

    impl MemRelay {
        fn new(get: RelayResult) -> Arc<Self> {
            Arc::new(Self {
                gets: Mutex::new(vec![get]),
                puts: Mutex::new(Vec::new()),
                put_log: Mutex::new(Vec::new()),
                put_count: AtomicUsize::new(0),
            })
        }

        fn push_put(&self, result: RelayResult) {
            self.puts.lock().expect("puts").push(result);
        }

        fn push_get(&self, result: RelayResult) {
            self.gets.lock().expect("gets").push(result);
        }

        fn put_count(&self) -> usize {
            self.put_count.load(Ordering::SeqCst)
        }

        fn put_text(&self, index: usize) -> String {
            self.put_log.lock().expect("log")[index]
                .iter()
                .map(|command| command.text.clone())
                .collect::<Vec<_>>()
                .join("|")
        }
    }

    impl CommandRelay for MemRelay {
        fn get_commands(&self, _token: &str) -> RelayResult {
            let mut gets = self.gets.lock().expect("gets");
            if gets.is_empty() {
                RelayResult::Transport
            } else {
                gets.remove(0)
            }
        }

        fn put_commands(&self, _token: &str, commands: &[Command]) -> RelayResult {
            self.put_count.fetch_add(1, Ordering::SeqCst);
            self.put_log.lock().expect("log").push(commands.to_vec());
            let mut puts = self.puts.lock().expect("puts");
            if puts.is_empty() {
                return RelayResult::Saved {
                    updated_at: 100,
                    commands: commands.to_vec(),
                };
            }
            match puts.remove(0) {
                RelayResult::Saved {
                    updated_at,
                    commands: scripted,
                } if scripted.is_empty() && updated_at != 0 => RelayResult::Saved {
                    updated_at,
                    commands: commands.to_vec(),
                },
                other => other,
            }
        }
    }

    fn dir(name: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(1);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "linger-qc-{name}-{n}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn open(name: &str, get: RelayResult) -> (Arc<QuickCommands>, Arc<MemRelay>) {
        let relay = MemRelay::new(get);
        let qc = QuickCommands::open(dir(name), relay.clone(), true, false);
        (qc, relay)
    }

    fn saved(updated_at: u64, text: &str) -> RelayResult {
        RelayResult::Saved {
            updated_at,
            commands: vec![Command {
                id: "c_srv".into(),
                text: text.into(),
            }],
        }
    }

    fn cache_text(qc: &QuickCommands) -> String {
        let g = qc.lock();
        let path = cache_path(&g.dir, &g.email).unwrap();
        fs::read_to_string(path).unwrap_or_default()
    }

    #[test]
    fn stale_account_gets_cannot_publish_after_rapid_round_trip() {
        let (qc, _) = open("account-roundtrip", saved(1, "initial"));
        let first = qc.begin_account("user:a", "token-a").unwrap();
        let second = qc.begin_account("user:b", "token-b").unwrap();
        let current = qc.begin_account("user:a", "token-a").unwrap();
        qc.on_get(current, saved(3, "current A"));
        qc.on_get(second, saved(2, "late B"));
        qc.on_get(first, saved(1, "old A"));
        assert_eq!(qc.lock().email, "user:a");
        assert_eq!(qc.lock().commands[0].text, "current A");
        assert!(cache_text(&qc).contains("current A"));
        qc.begin_account("", "");
        qc.on_get(current, saved(4, "late after logout"));
        assert!(qc.lock().commands.is_empty());
    }

    #[test]
    fn dismiss_choice_keeps_the_server_copy() {
        assert!(dismiss_keeps_server("esc"));
        assert!(dismiss_keeps_server(""));
        assert!(dismiss_keeps_server("server"));
        assert!(!dismiss_keeps_server("local"));
    }

    #[test]
    fn empty_local_storage_is_not_imported_and_a_cleared_account_is_not_either() {
        let (qc, _) = open("import", saved(0, ""));
        // updatedAt 0 with an empty command list from the helper still has one item.
        // Drive the two cases directly.
        {
            let mut g = qc.lock();
            g.session = "tok".into();
            g.email = "a@b.co".into();
            g.phase = Phase::Ready;
        }
        qc.bind_local(vec![]);
        assert_ne!(qc.lock().phase, Phase::Import);

        let (qc, relay) = open(
            "import-never",
            RelayResult::Saved {
                updated_at: 0,
                commands: vec![],
            },
        );
        qc.bind_local(vec![]);
        qc.apply_account("a@b.co", "tok");
        assert_eq!(qc.lock().phase, Phase::Ready);
        assert!(qc.lock().commands.is_empty());
        assert_eq!(relay.put_count(), 0);

        let (qc, relay) = open(
            "import-cleared",
            RelayResult::Saved {
                updated_at: 8,
                commands: vec![],
            },
        );
        qc.bind_local(vec!["旧的本机指令".into()]);
        qc.apply_account("a@b.co", "tok");
        assert_eq!(qc.lock().phase, Phase::Ready, "删光过的账号不再问导入");
        assert!(qc.lock().commands.is_empty());
        assert_eq!(relay.put_count(), 0);
    }

    #[test]
    fn real_local_storage_is_offered_once_when_the_account_was_never_written() {
        let (qc, relay) = open(
            "import-offer",
            RelayResult::Saved {
                updated_at: 0,
                commands: vec![],
            },
        );
        qc.bind_local(vec!["  本机一条  ".into(), "  ".into()]);
        qc.apply_account("a@b.co", "tok");
        assert_eq!(qc.lock().phase, Phase::Import);
        let view = qc.api_get();
        assert_eq!(view["pending"], false, "导入提问不是还在读取");
        assert_eq!(view["importOffer"], true);
        assert!(view["commands"].as_array().unwrap().is_empty());
        assert_eq!(relay.put_count(), 0, "没点确认不能上传");
        qc.dismiss_import();
        assert_eq!(qc.lock().phase, Phase::Ready);
        assert!(qc.lock().commands.is_empty());
        assert!(qc.lock().import_asked);
        assert!(cache_text(&qc).contains("\"importAsked\": true"));
        assert_eq!(relay.put_count(), 0);
    }

    #[test]
    fn accepting_import_puts_the_local_text() {
        let (qc, relay) = open(
            "import-yes",
            RelayResult::Saved {
                updated_at: 0,
                commands: vec![],
            },
        );
        qc.bind_local(vec!["本机一条".into()]);
        qc.apply_account("a@b.co", "tok");
        qc.accept_import();
        assert_eq!(relay.put_count(), 1);
        assert_eq!(relay.put_text(0), "本机一条");
        assert!(!qc.lock().dirty);
        assert_eq!(qc.lock().last_synced_at, 100);
    }

    #[test]
    fn phone_save_during_import_uses_the_phone_list() {
        let (qc, relay) = open(
            "import-phone",
            RelayResult::Saved {
                updated_at: 0,
                commands: vec![],
            },
        );
        qc.bind_local(vec!["本机一条".into()]);
        qc.apply_account("a@b.co", "tok");
        assert_eq!(qc.lock().phase, Phase::Import);
        let (status, body) = qc.api_post(&json!({
            "baseUpdatedAt": 0,
            "commands": [{ "id": "c_phone", "text": "手机写的" }],
        }));
        assert_eq!(status, 200, "{body}");
        assert_eq!(relay.put_text(0), "手机写的");
        assert_eq!(qc.lock().phase, Phase::Ready);
        assert!(qc.lock().import_asked);
        assert_eq!(qc.api_get()["importOffer"], false);
    }

    #[test]
    fn a_clean_get_adopts_the_server_and_does_not_put() {
        let (qc, relay) = open("adopt", saved(9, "服务器"));
        write_cache(&qc, false, 1, "旧");
        qc.apply_account("a@b.co", "tok");
        assert_eq!(relay.put_count(), 0);
        assert_eq!(qc.lock().commands[0].text, "服务器");
        assert_eq!(qc.lock().last_synced_at, 9);
        assert!(!qc.lock().dirty);
        assert!(cache_text(&qc).contains("服务器"));
    }

    #[test]
    fn dirty_with_the_same_timestamp_puts_and_a_different_one_does_not() {
        let (qc, relay) = open("dirty-same", saved(4, "服务器旧"));
        write_cache(&qc, true, 4, "本地");
        qc.apply_account("a@b.co", "tok");
        assert_eq!(relay.put_count(), 1);
        assert_eq!(relay.put_text(0), "本地");
        assert!(!qc.lock().dirty);

        let (qc, relay) = open("dirty-diff", saved(9, "服务器新"));
        write_cache(&qc, true, 4, "本地");
        qc.apply_account("a@b.co", "tok");
        assert_eq!(relay.put_count(), 0, "时间对不上不能自动 PUT");
        assert_eq!(qc.lock().phase, Phase::Conflict);
        let view = qc.api_get();
        assert_eq!(view["pending"], false, "冲突不是还在读取");
        assert_eq!(view["conflict"], true);
        assert_eq!(view["commands"][0]["text"], "本地");
        assert_eq!(qc.lock().commands[0].text, "本地");
    }

    #[test]
    fn escape_keeps_the_server_copy_and_local_choice_puts() {
        let (qc, relay) = open("esc", saved(9, "账号上的"));
        write_cache(&qc, true, 4, "这台电脑的");
        qc.apply_account("a@b.co", "tok");
        qc.resolve("esc");
        assert_eq!(qc.lock().commands[0].text, "账号上的");
        assert!(!qc.lock().dirty);
        assert_eq!(relay.put_count(), 0);
        assert_eq!(qc.lock().phase, Phase::Ready);

        let (qc, relay) = open("local-choice", saved(9, "账号上的"));
        write_cache(&qc, true, 4, "这台电脑的");
        qc.apply_account("a@b.co", "tok");
        qc.resolve("local");
        assert_eq!(relay.put_count(), 1);
        assert_eq!(relay.put_text(0), "这台电脑的");
        assert!(!qc.lock().dirty);
    }

    #[test]
    fn not_found_keeps_the_cache_and_does_not_upload() {
        let (qc, relay) = open("missing", RelayResult::Status(404));
        write_cache(&qc, true, 3, "还在");
        qc.apply_account("a@b.co", "tok");
        assert_eq!(qc.lock().commands[0].text, "还在");
        assert!(qc.lock().dirty);
        assert!(cache_text(&qc).contains("还在"));
        assert_eq!(relay.put_count(), 0);
        assert!(!qc.api_get()["pending"].as_bool().unwrap());
    }

    #[test]
    fn a_failed_cache_replace_keeps_the_previous_file() {
        let (qc, _) = open("bak", saved(5, "第一份"));
        qc.apply_account("a@b.co", "tok");
        assert!(cache_text(&qc).contains("第一份"));
        testing_fail_replace(true);
        qc.replace_commands(&json!([{ "id": "c_next", "text": "第二份" }]));
        testing_fail_replace(false);
        let disk = cache_text(&qc);
        assert!(disk.contains("第一份"), "{disk}");
        assert!(!disk.contains("第二份"), "{disk}");
    }

    #[test]
    fn a_missing_command_cache_falls_back_to_the_backup() {
        let (qc, _) = open("crash-bak", saved(1, "服务器"));
        write_cache(&qc, true, 4, "还没同步");
        let path = {
            let g = qc.lock();
            cache_path(&g.dir, "a@b.co").unwrap()
        };
        fs::rename(&path, path.with_extension("bak")).unwrap();
        let loaded = read_cache(&qc.lock().dir, "a@b.co").unwrap();
        assert_eq!(loaded.commands[0].text, "还没同步");
        assert!(loaded.dirty);
    }

    #[test]
    fn a_failed_account_put_stays_pending_until_the_retry_lands() {
        let relay = MemRelay::new(saved(5, "现有"));
        relay.push_put(RelayResult::Deferred);
        relay.push_put(RelayResult::Saved {
            updated_at: 80,
            commands: vec![],
        });
        let qc = QuickCommands::open(dir("phone-put-fail"), relay.clone(), true, false);
        write_cache(&qc, false, 5, "现有");
        qc.apply_account("a@b.co", "tok");
        let (status, body) = qc.api_post(&json!({
            "baseUpdatedAt": 5,
            "commands": [{ "id": "c_phone", "text": "手机改的" }],
        }));
        assert_eq!(status, 202, "{body}");
        assert_eq!(body["pending"], true);
        assert!(qc.lock().put_in_flight);
        qc.deliver(RelayResult::Transport);
        assert_eq!(relay.put_count(), 2);
        assert_eq!(relay.put_text(1), "手机改的");
        assert!(!qc.lock().dirty);
        assert_eq!(qc.lock().last_synced_at, 80);
    }

    #[test]
    fn binding_again_before_login_replaces_the_import_offer() {
        let (qc, relay) = open(
            "rebind-empty",
            RelayResult::Saved {
                updated_at: 0,
                commands: vec![],
            },
        );
        qc.bind_local(vec!["旧".into()]);
        qc.bind_local(vec![]);
        qc.apply_account("a@b.co", "tok");
        assert_ne!(qc.lock().phase, Phase::Import);
        assert!(qc.lock().commands.is_empty());
        assert_eq!(relay.put_count(), 0);

        let (qc, relay) = open(
            "rebind-new",
            RelayResult::Saved {
                updated_at: 0,
                commands: vec![],
            },
        );
        qc.bind_local(vec!["旧".into()]);
        qc.bind_local(vec!["新的".into()]);
        qc.apply_account("a@b.co", "tok");
        assert_eq!(qc.lock().phase, Phase::Import);
        qc.accept_import();
        assert_eq!(relay.put_text(0), "新的");
        assert_eq!(qc.lock().commands[0].text, "新的");
    }

    fn dirty_the_desktop(qc: &QuickCommands) {
        let mut g = qc.lock();
        if let Some(command) = g.commands.get_mut(0) {
            command.text = "桌面刚改".into();
        }
        g.dirty = true;
    }

    #[test]
    fn phone_post_rechecks_before_it_writes() {
        let (qc, relay) = open("phone-gap", saved(5, "现有"));
        write_cache(&qc, false, 5, "现有");
        qc.apply_account("a@b.co", "tok");
        testing_before_phone_write(dirty_the_desktop);
        let (status, body) = qc.api_post(&json!({
            "baseUpdatedAt": 5,
            "commands": [{ "id": "c_phone", "text": "手机改的" }],
        }));
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["pending"], true);
        assert_eq!(qc.lock().commands[0].text, "桌面刚改");
        assert_eq!(relay.put_count(), 0);
    }

    #[test]
    fn a_rejected_put_is_not_retried() {
        let (qc, relay) = open("hold", saved(4, "服务器"));
        relay.push_put(RelayResult::Status(400));
        write_cache(&qc, true, 4, "写不上");
        qc.apply_account("a@b.co", "tok");
        assert_eq!(relay.put_count(), 1);
        assert!(qc.lock().hold);
        assert!(qc.lock().dirty);
        assert_eq!(qc.lock().error, "这条没写上");
        relay.push_get(saved(4, "服务器"));
        qc.apply_account("a@b.co", "tok");
        assert_eq!(relay.put_count(), 1, "再 GET 到同一版也不再 PUT 这份");
    }

    #[test]
    fn an_older_put_response_does_not_clear_dirty() {
        let (qc, relay) = open("stale-put", saved(4, "服务器"));
        relay.push_put(RelayResult::Deferred);
        relay.push_put(RelayResult::Saved {
            updated_at: 80,
            commands: vec![],
        });
        write_cache(&qc, true, 4, "第一版");
        qc.apply_account("a@b.co", "tok");
        assert!(qc.lock().put_in_flight);
        qc.replace_commands(&json!([{ "id": "c_new", "text": "第二版" }]));
        assert!(qc.lock().dirty);
        qc.deliver(RelayResult::Saved {
            updated_at: 50,
            commands: vec![Command {
                id: "c_old".into(),
                text: "第一版".into(),
            }],
        });
        assert_eq!(relay.put_count(), 2, "晚到之后还要把新的再 PUT 一次");
        assert_eq!(relay.put_text(1), "第二版");
        assert!(!qc.lock().dirty);
        assert_eq!(qc.lock().last_synced_at, 80);
        assert_ne!(qc.lock().last_synced_at, 50);
        assert_eq!(qc.lock().commands[0].text, "第二版");
    }

    #[test]
    fn older_put_advances_remote_base_without_overwriting_newer_edit_on_reconnect() {
        let (qc, relay) = open("stale-put-reconnect", saved(4, "服务器"));
        relay.push_put(RelayResult::Deferred);
        relay.push_put(RelayResult::Transport);
        relay.push_put(RelayResult::Transport);
        write_cache(&qc, true, 4, "第一版");
        qc.apply_account("a@b.co", "initial-token");
        qc.replace_commands(&json!([{ "id": "c_new", "text": "第二版" }]));
        qc.deliver(saved(50, "第一版"));
        assert!(qc.lock().dirty);
        assert_eq!(qc.lock().last_synced_at, 50);
        assert_eq!(qc.lock().commands[0].text, "第二版");

        relay.push_get(saved(50, "第一版"));
        relay.push_put(RelayResult::Saved { updated_at: 80, commands: vec![] });
        qc.apply_account("a@b.co", "fresh-token");
        assert_eq!(qc.lock().phase, Phase::Ready);
        assert_eq!(qc.lock().commands[0].text, "第二版");
        assert_eq!(qc.lock().last_synced_at, 80);
        assert!(!qc.lock().dirty);
    }

    #[test]
    fn phone_post_writes_only_when_the_base_matches_and_desktop_is_clean() {
        let (qc, relay) = open("phone-ok", saved(5, "现有"));
        write_cache(&qc, false, 5, "现有");
        qc.apply_account("a@b.co", "tok");
        let (status, body) = qc.api_post(&json!({
            "baseUpdatedAt": 5,
            "commands": [{ "id": "c_phone", "text": "手机改的" }],
        }));
        assert_eq!(status, 200, "{body}");
        assert_eq!(relay.put_text(0), "手机改的");
        assert_eq!(body["commands"][0]["text"], "手机改的");
        assert!(!qc.lock().dirty);

        let (qc, relay) = open("phone-stale", saved(5, "服务器"));
        write_cache(&qc, false, 5, "服务器");
        qc.apply_account("a@b.co", "tok");
        let (status, body) = qc.api_post(&json!({
            "baseUpdatedAt": 4,
            "commands": [{ "id": "c_phone", "text": "过期编辑" }],
        }));
        assert_eq!(status, 409);
        assert_eq!(body["pending"], false);
        assert_eq!(body["commands"][0]["text"], "服务器");
        assert_eq!(qc.lock().commands[0].text, "服务器");
        assert_eq!(relay.put_count(), 0);

        let (qc, relay) = open("phone-dirty", saved(5, "服务器"));
        write_cache(&qc, true, 5, "桌面还没传");
        relay.push_put(RelayResult::Deferred);
        qc.apply_account("a@b.co", "tok");
        let (status, body) = qc.api_post(&json!({
            "baseUpdatedAt": 5,
            "commands": [{ "text": "手机想覆盖" }],
        }));
        assert_eq!(status, 409);
        assert_eq!(body["pending"], true);
        assert_eq!(qc.lock().commands[0].text, "桌面还没传");

        let (qc, _) = open("phone-pending", RelayResult::Deferred);
        write_cache(&qc, false, 1, "缓存");
        qc.apply_account("a@b.co", "tok");
        assert_eq!(qc.lock().phase, Phase::Pending);
        let (status, body) = qc.api_post(&json!({
            "baseUpdatedAt": 1,
            "commands": [{ "text": "不行" }],
        }));
        assert_eq!(status, 409);
        assert_eq!(body["pending"], true);
        assert_eq!(qc.lock().commands[0].text, "缓存");
    }

    #[test]
    fn phone_post_rejects_a_long_command_without_saving() {
        let (qc, relay) = open("phone-long", saved(5, "现有"));
        write_cache(&qc, false, 5, "现有");
        qc.apply_account("a@b.co", "tok");
        let (status, body) = qc.api_post(&json!({
            "baseUpdatedAt": 5,
            "commands": [{ "text": "字".repeat(2001) }],
        }));
        assert_eq!(status, 400);
        assert_eq!(body["error"], "指令太长");
        assert_eq!(qc.lock().commands[0].text, "现有");
        assert_eq!(relay.put_count(), 0);
    }

    #[test]
    fn logout_bumps_rev_and_the_phone_sees_an_empty_list() {
        let (qc, _) = open("logout", saved(3, "有"));
        qc.reports_frame.store(true, Ordering::Relaxed);
        let before = published_rev();
        write_cache(&qc, false, 3, "有");
        qc.apply_account("a@b.co", "tok");
        let mid = published_rev();
        assert!(mid > before);
        qc.apply_account("a@b.co", "");
        assert!(published_rev() > mid, "退出也要加一");
        let view = qc.api_get();
        assert_eq!(view["pending"], false);
        assert_eq!(view["commands"].as_array().unwrap().len(), 0);
        assert!(cache_text(&qc).contains("有"), "退出不删磁盘缓存");
        let frame_text = "指令正文不会进状态帧";
        assert!(!serde_json::to_string(&view).unwrap().contains(frame_text));
    }

    #[test]
    fn the_state_frame_has_a_rev_and_no_command_body() {
        let store = Store::load(dir("frame"));
        let wait = crate::wait::WaitState::default();
        let frame = crate::mobile::mobile_state_json(&store, &wait, None);
        assert!(frame.get("quickCommandsRev").and_then(Value::as_u64).is_some());
        assert!(frame.get("commands").is_none());
        assert!(frame.get("quickCommands").is_none());
        assert!(!frame.to_string().contains("指令正文不会进状态帧"));
    }

    fn write_cache(qc: &QuickCommands, dirty: bool, last_synced_at: u64, text: &str) {
        let email = "a@b.co";
        let path = {
            let g = qc.lock();
            cache_path(&g.dir, email).unwrap()
        };
        let file = CacheFile {
            commands: vec![Command {
                id: "c_local".into(),
                text: text.into(),
            }],
            dirty,
            last_synced_at,
            import_asked: false,
            hold: false,
        };
        atomic_write(&path, &serde_json::to_vec_pretty(&file).unwrap()).unwrap();
    }
}
