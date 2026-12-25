//! ACP transport for Claude Code, Kiro CLI and Kiro IDE. Managed Claude accounts use
//! separate agent processes, so selecting a default does not restart anyone.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::grok_map::{self, Mapped};
use super::grok_process::SessionProcess;
use super::kiro_ide;
use crate::client_accounts::{claude, kiro, managed, Client};
use crate::mirror::MirrorRuntime;
use crate::store::Store;
use crate::wait::WaitState;

pub const CLAUDE_SESSION_PREFIX: &str = "claude-";
pub const CLAUDE_PLATFORM: &str = "claude";

/// 一个 ACP CLI 客户端的身份和启动方式。传输、过程镜像、等待、恢复都共用 [`AcpCli`]，
/// 只有这里的差异按引擎走。新增 ACP 客户端加一条 spec，再登记进 [`specs`]。
#[derive(Clone, Copy)]
pub struct AcpEngineSpec {
    /// 引擎 id，也是 `platform` 字符串和 `LINGER_CLIENT_ENGINE` 的值。
    pub engine: &'static str,
    maintenance: &'static parking_lot::RwLock<()>,
    /// Linger 会话 id 前缀。不得被 `grok-` / `grokbot-` / UUID 认走。
    pub prefix: &'static str,
    /// 面向用户的名字（标题兜底、错误文案）。
    pub label: &'static str,
    /// 单测用的假 agent 脚本（node 跑）。
    pub fake_env: &'static str,
    /// 直接指定可执行文件。
    pub bin_env: &'static str,
    /// 默认启动方式。
    pub launch: AcpLaunch,
    /// 父进程里不得传给这只进程的环境变量。
    pub strip_env: &'static [&'static str],
    /// 目录字段前缀：`<key>Modes` / `<key>Models` / `<key>EffortConfigId`。
    pub catalog_key: &'static str,
    /// 拉起进程前要做的准备（例如写好 agent 配置）。失败只记日志，不挡启动。
    pub prepare: Option<fn() -> Result<(), String>>,
    /// `modes.availableModes` 是否当成可切换的模式。kiro-cli 那里列的是 agent，
    /// 切过去会丢掉 Linger 的等待指令，所以不收。
    pub modes_selectable: bool,
    /// 换模型走哪个 RPC。
    pub model_rpc: AcpModelRpc,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AcpModelRpc {
    /// `session/set_config_option { configId: "model" }`（claude-agent-acp）。
    ConfigOption,
    /// `session/set_model { modelId }`（kiro-cli，目录在 `models.availableModels`）。
    SetModel,
}

#[derive(Clone, Copy)]
pub enum AcpLaunch {
    /// `npx -y <package>`，Windows 上是 `npx.cmd`。
    Npx(&'static str),
    /// 在 PATH 里找的可执行文件，加上参数。
    Bin(&'static str, &'static [&'static str]),
    KiroIde,
}

impl AcpEngineSpec {
    fn running(&self) -> Result<parking_lot::RwLockReadGuard<'_, ()>, String> {
        self.maintenance
            .try_read()
            .ok_or_else(|| format!("{} 正在更新，请稍后再试", self.label))
    }

    pub fn owns(&self, id: &str) -> bool {
        id.starts_with(self.prefix) && (self.engine != KIRO_PLATFORM || !id.starts_with(kiro_ide::PREFIX))
    }

    pub fn modes_key(&self) -> String {
        format!("{}Modes", self.catalog_key)
    }

    pub fn models_key(&self) -> String {
        format!("{}Models", self.catalog_key)
    }

    pub fn effort_key(&self) -> String {
        format!("{}EffortConfigId", self.catalog_key)
    }
}

static CLAUDE_UPDATE: parking_lot::RwLock<()> = parking_lot::RwLock::new(());
pub static CLAUDE_SPEC: AcpEngineSpec = AcpEngineSpec {
    engine: CLAUDE_PLATFORM,
    maintenance: &CLAUDE_UPDATE,
    prefix: CLAUDE_SESSION_PREFIX,
    label: "Claude",
    fake_env: "LINGER_CLAUDE_ACP_FAKE",
    bin_env: "CLAUDE_ACP_BIN",
    launch: AcpLaunch::Npx("@agentclientprotocol/claude-agent-acp"),
    // 官方 Claude。父进程里残留的网关地址和占位 token 不得传给这一只进程。
    strip_env: &["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"],
    catalog_key: "claude",
    prepare: None,
    modes_selectable: true,
    model_rpc: AcpModelRpc::ConfigOption,
};

pub const KIRO_SESSION_PREFIX: &str = "kiro-";
pub const KIRO_PLATFORM: &str = "kiro";
static KIRO_UPDATE: parking_lot::RwLock<()> = parking_lot::RwLock::new(());
/// Linger 拉起的 kiro-cli 用的 agent。只带等待指令；linger MCP 由 `session/new` 注入，
/// 带上这条会话的 bind id，避免和全局配置里的 linger 重复加载。
pub const KIRO_ACP_AGENT: &str = "linger-acp";

pub static KIRO_SPEC: AcpEngineSpec = AcpEngineSpec {
    engine: KIRO_PLATFORM,
    maintenance: &KIRO_UPDATE,
    prefix: KIRO_SESSION_PREFIX,
    label: "Kiro",
    fake_env: "LINGER_KIRO_ACP_FAKE",
    bin_env: "KIRO_ACP_BIN",
    launch: AcpLaunch::Bin("kiro-cli", &["acp", "--agent", KIRO_ACP_AGENT]),
    strip_env: &[],
    catalog_key: "kiro",
    prepare: Some(prepare_kiro),
    modes_selectable: false,
    model_rpc: AcpModelRpc::SetModel,
};

static KIRO_MANAGED_SPEC: AcpEngineSpec = AcpEngineSpec {
    launch: AcpLaunch::Bin("kiro-cli", &["acp", "--agent-engine=v3", "--auth-method=cli"]),
    prepare: None,
    model_rpc: AcpModelRpc::ConfigOption,
    ..KIRO_SPEC
};

static KIRO_IDE_UPDATE: parking_lot::RwLock<()> = parking_lot::RwLock::new(());
pub static KIRO_IDE_SPEC: AcpEngineSpec = AcpEngineSpec {
    engine: kiro_ide::PLATFORM,
    maintenance: &KIRO_IDE_UPDATE,
    prefix: kiro_ide::PREFIX,
    label: "Kiro IDE",
    fake_env: "",
    bin_env: "",
    launch: AcpLaunch::KiroIde,
    strip_env: &[],
    catalog_key: kiro_ide::PLATFORM,
    prepare: None,
    modes_selectable: false,
    model_rpc: AcpModelRpc::ConfigOption,
};

fn prepare_kiro() -> Result<(), String> {
    crate::commands::ensure_kiro_agents()
}

pub fn is_kiro_id(id: &str) -> bool {
    KIRO_SPEC.owns(id)
}

/// 所有走 [`AcpCli`] 的引擎。
pub fn specs() -> &'static [&'static AcpEngineSpec] {
    static ALL: [&AcpEngineSpec; 3] = [&CLAUDE_SPEC, &KIRO_SPEC, &KIRO_IDE_SPEC];
    &ALL
}

pub fn spec_for_engine(engine: &str) -> Option<&'static AcpEngineSpec> {
    let engine = engine.trim();
    specs().iter().copied().find(|spec| spec.engine == engine)
}

pub fn spec_for_id(id: &str) -> Option<&'static AcpEngineSpec> {
    specs().iter().copied().find(|spec| spec.owns(id))
}

/// 按 id 前缀，再按 `platform` 找这条会话的 ACP 引擎。
pub fn spec_for_session(id: &str, platform: Option<&str>) -> Option<&'static AcpEngineSpec> {
    spec_for_id(id).or_else(|| platform.and_then(spec_for_engine))
}

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(45);
// This release exposes auth/status backed by the live SDK session account.
const CLAUDE_ACCOUNT_ADAPTER: &str = "@agentclientprotocol/claude-agent-acp@0.113.0";

static TEST_BLOCK_TRANSPORT: AtomicBool = AtomicBool::new(false);

pub fn is_claude_id(id: &str) -> bool {
    id.starts_with(CLAUDE_SESSION_PREFIX)
}

fn transport_blocked() -> bool {
    TEST_BLOCK_TRANSPORT.load(Ordering::SeqCst)
}

#[cfg(test)]
pub fn test_block_transport(on: bool) {
    TEST_BLOCK_TRANSPORT.store(on, Ordering::SeqCst);
}

struct Inner {
    child: Option<Child>,
    stdin: Option<Box<dyn Write + Send>>,
    ide_socket: Option<TcpStream>,
    next_id: u64,
    pending: HashMap<u64, mpsc::Sender<Value>>,
    initialized: bool,
    linger_of: HashMap<String, String>,
    generating: HashSet<String>,
    turns: HashMap<String, u64>,
    agent_gen: u64,
    process: HashMap<String, SessionProcess>,
    process_saved_at: HashMap<String, i64>,
    text_buf: HashMap<String, String>,
    claude_rate_limits: HashMap<String, (String, Option<i64>)>,
    binds: HashMap<String, String>,
    ide_accounts: HashMap<String, String>,
    catalogs: HashMap<String, ClaudeCatalog>,
    #[cfg(test)]
    outgoing: Vec<String>,
    app: Option<AppHandle>,
    wait: Option<WaitState>,
    mirror: Option<Arc<MirrorRuntime>>,
    #[cfg(test)]
    test_store: Option<Arc<Store>>,
}

pub struct AcpCli {
    decisions: super::decisions::PermissionQueue,
    spec: &'static AcpEngineSpec,
    claude_account: Option<ClaudeAccount>,
    kiro_account: Option<KiroAccount>,
    kiro_ide: Option<kiro_ide::Workspace>,
    inner: Mutex<Inner>,
    write_mu: Mutex<()>,
    initialize_mu: Mutex<()>,
    // ACP auth/status is connection-scoped. Serialize managed new/load and
    // identity readback so one workspace cannot confirm another workspace.
    account_setup: Mutex<()>,
    compose_cache: Mutex<Option<(Instant, Value)>>,
}

struct ClaudeAccount {
    profile: claude::Profile,
    probe_executable: Option<PathBuf>,
}

impl ClaudeAccount {
    fn executable(&self) -> Result<PathBuf, String> {
        match &self.probe_executable {
            Some(path) => Ok(path.clone()),
            None => claude_executable(),
        }
    }
}

struct KiroAccount {
    directory: PathBuf,
    profile: Option<managed::Profile>,
}

impl AcpCli {
    pub fn new() -> Self {
        Self::with_spec(&CLAUDE_SPEC)
    }

    pub fn with_spec(spec: &'static AcpEngineSpec) -> Self {
        Self {
            decisions: super::decisions::PermissionQueue::default(),
            spec,
            claude_account: None,
            kiro_account: None,
            kiro_ide: None,
            inner: Mutex::new(Inner {
                child: None,
                stdin: None,
                ide_socket: None,
                next_id: 1,
                pending: HashMap::new(),
                initialized: false,
                linger_of: HashMap::new(),
                generating: HashSet::new(),
                turns: HashMap::new(),
                agent_gen: 0,
                process: HashMap::new(),
                process_saved_at: HashMap::new(),
                text_buf: HashMap::new(),
                claude_rate_limits: HashMap::new(),
                binds: HashMap::new(),
                ide_accounts: HashMap::new(),
                catalogs: HashMap::new(),
                #[cfg(test)]
                outgoing: Vec::new(),
                app: None,
                wait: None,
                mirror: None,
                #[cfg(test)]
                test_store: None,
            }),
            write_mu: Mutex::new(()),
            initialize_mu: Mutex::new(()),
            account_setup: Mutex::new(()),
            compose_cache: Mutex::new(None),
        }
    }

    fn for_claude_account(profile: claude::Profile, probe_executable: Option<PathBuf>) -> Self {
        let mut runtime = Self::with_spec(&CLAUDE_SPEC);
        runtime.claude_account = Some(ClaudeAccount { profile, probe_executable });
        runtime
    }

    fn account_id(&self) -> Option<&str> {
        self.claude_account.as_ref().map(|account| account.profile.id.as_str())
    }

    fn with_managed_kiro(directory: PathBuf, profile: Option<managed::Profile>) -> Self {
        let mut runtime = Self::with_spec(&KIRO_MANAGED_SPEC);
        runtime.kiro_account = Some(KiroAccount { directory, profile });
        runtime
    }

    fn kiro_profile(&self) -> Option<&managed::Profile> {
        self.kiro_account.as_ref().and_then(|account| account.profile.as_ref())
    }

    fn read_kiro_usage(self: &Arc<Self>) -> Result<Value, String> {
        self.ensure_initialized().map_err(|_| "无法启动 Kiro CLI V3，请检查安装与登录状态")?;
        self.rpc_wait("_kiro/account/getUsage", json!({}), Some(Duration::from_secs(12)))
            .map_err(|_| "Kiro CLI 无法读取当前执行账号的用量与身份".into())
    }

    fn verify_kiro_account(self: &Arc<Self>) -> Result<(), String> {
        if let Some(profile) = self.kiro_profile() {
            managed::verify_identity(Client::Kiro, profile, kiro::identity(&self.read_kiro_usage()?)?)?;
        }
        Ok(())
    }

    pub fn spec(&self) -> &'static AcpEngineSpec {
        self.spec
    }
    pub fn decision_live(&self) -> Value { self.decisions.live(self.spec.engine) }
    pub fn resolve_decision(&self, session:&str, bubble:&str, kind:&str, action:&str, answers:Option<&Value>) -> Result<Value,String> {
        self.decisions.dispatch_response(session,bubble,kind,action,answers,|response|self.write_json(response))?;
        Ok(json!({"ok":true,"status":"written","receiptLevel":"pipe"}))
    }

    pub fn attach(&self, app: AppHandle, wait: WaitState) {
        let mirror = app
            .try_state::<Arc<MirrorRuntime>>()
            .map(|state| Arc::clone(&*state));
        let mut inner = self.inner.lock().expect("claude lock");
        inner.app = Some(app);
        inner.wait = Some(wait);
        inner.mirror = mirror;
    }

    pub fn attach_wait(&self, wait: &WaitState) {
        let mut inner = self.inner.lock().expect("claude lock");
        if inner.wait.is_none() {
            inner.wait = Some(wait.clone());
        }
    }

    #[cfg(test)]
    pub fn attach_test_store(&self, store: Arc<Store>) {
        self.inner.lock().expect("claude lock").test_store = Some(store);
    }

    #[cfg(test)]
    pub fn test_set_generating(&self, session_id: &str, on: bool) {
        if on {
            self.begin_prompt(session_id);
        } else {
            self.end_prompt(session_id);
        }
    }

    pub fn is_generating(&self, session_id: &str) -> bool {
        self.inner
            .lock()
            .expect("claude lock")
            .generating
            .contains(session_id)
    }

    #[cfg(test)]
    pub fn outgoing(&self) -> Vec<String> {
        self.inner.lock().expect("claude lock").outgoing.clone()
    }

    fn with_store<R>(&self, f: impl FnOnce(&Store) -> R) -> Option<R> {
        #[cfg(test)]
        {
            let store = self
                .inner
                .lock()
                .expect("claude lock")
                .test_store
                .clone();
            if let Some(store) = store {
                return Some(f(&store));
            }
        }
        let app = self.inner.lock().expect("claude lock").app.clone();
        let app = app.as_ref()?;
        let state = app.try_state::<Store>()?;
        Some(f(&state))
    }

    fn write_json(&self, value: &Value) -> Result<(), String> {
        self.write_json_for(value, None, None)
    }

    fn write_json_for(
        &self, value: &Value, generation: Option<u64>, turn: Option<(&str, u64)>,
    ) -> Result<(), String> {
        let line = format!("{value}\n");
        #[cfg(test)]
        {
            let mut inner = self.inner.lock().expect("claude lock");
            inner.outgoing.push(value.to_string());
        }
        let _write = self.write_mu.lock().expect("claude write lock");
        let (mut stdin, gen) = {
            let mut inner = self.inner.lock().expect("claude lock");
            let gen = inner.agent_gen;
            if generation.is_some_and(|expected| expected != gen) {
                return Err(format!("{} 原会话连接已变化，请重试", self.spec.label));
            }
            if turn.is_some_and(|(session, expected)| {
                inner.turns.get(session).copied() != Some(expected) || !inner.generating.contains(session)
            }) {
                return Err("Kiro IDE 此回合已停止，消息尚未发送".into());
            }
            let stdin = inner
                .stdin
                .take()
                .ok_or_else(|| format!("{} agent 未启动", self.spec.engine))?;
            (stdin, gen)
        };
        let wrote = stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("写 {} stdin: {e}", self.spec.engine));
        let still_ours = {
            let mut inner = self.inner.lock().expect("claude lock");
            let still_ours = inner.agent_gen == gen;
            if wrote.is_ok() && still_ours {
                inner.stdin = Some(stdin);
            }
            still_ours
        };
        if wrote.is_err() && still_ours {
            self.on_agent_exit_for(gen);
        }
        wrote
    }

    fn rpc(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, String> {
        self.rpc_wait(method, params, Some(HANDSHAKE_TIMEOUT))
    }

    fn rpc_wait(
        self: &Arc<Self>,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, String> {
        self.rpc_wait_observing(method, params, timeout, None, |_| {})
    }

    fn rpc_wait_observing(
        self: &Arc<Self>, method: &str, params: Value, timeout: Option<Duration>,
        turn: Option<(&str, u64)>,
        observe: impl FnOnce(&Value),
    ) -> Result<Value, String> {
        let _running = self.spec.running()?;
        let finish = |message: Value| {
            observe(&message);
            rpc_result(method, message)
        };
        let ide_prompt = self.kiro_ide.is_some() && method == "session/prompt";
        if !ide_prompt {
            self.ensure_agent()?;
        }
        let (id, rx, generation) = {
            let mut inner = self.inner.lock().expect("claude lock");
            if ide_prompt && (!inner.initialized || !params["sessionId"].as_str()
                .and_then(|id| inner.linger_of.get(id))
                .is_some_and(|id| inner.generating.contains(id)))
            {
                return Err("Kiro IDE 原会话连接已变化，消息尚未发送".into());
            }
            let id = inner.next_id;
            inner.next_id += 1;
            let (tx, rx) = mpsc::channel();
            inner.pending.insert(id, tx);
            (id, rx, inner.agent_gen)
        };
        if let Err(error) = self.write_json_for(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }), Some(generation), turn) {
            self.inner.lock().expect("claude lock").pending.remove(&id);
            return Err(error);
        }
        if timeout.is_none() {
            return match rx.recv() {
                Ok(msg) => finish(msg),
                Err(_) => {
                    self.inner.lock().expect("claude lock").pending.remove(&id);
                    Err(format!("{} {method} 通道关闭", self.spec.engine))
                }
            };
        }
        let wait = timeout.unwrap_or(HANDSHAKE_TIMEOUT);
        match rx.recv_timeout(wait) {
            Ok(msg) => finish(msg),
            Err(RecvTimeoutError::Timeout) => {
                self.inner.lock().expect("claude lock").pending.remove(&id);
                Err(format!("{} {method} 超时", self.spec.engine))
            }
            Err(_) => {
                self.inner.lock().expect("claude lock").pending.remove(&id);
                Err(format!("{} {method} 通道关闭", self.spec.engine))
            }
        }
    }

    fn ensure_initialized(self: &Arc<Self>) -> Result<(), String> {
        self.ensure_initialized_for(HANDSHAKE_TIMEOUT)
    }

    fn ensure_initialized_for(self: &Arc<Self>, timeout: Duration) -> Result<(), String> {
        let _initialize = self.initialize_mu.lock().map_err(|_| "ACP 初始化锁不可用")?;
        if self.inner.lock().expect("claude lock").initialized {
            return Ok(());
        }
        let initialized = self.rpc_wait(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientInfo": { "name": "linger", "version": env!("CARGO_PKG_VERSION") },
                "clientCapabilities": {
                    "fs": { "readTextFile": self.kiro_ide.is_none(), "writeTextFile": false },
                    "terminal": false,
                    "_meta": if matches!(self.spec.engine, KIRO_PLATFORM | kiro_ide::PLATFORM) {
                        json!({"kiro":{"userInput":true}})
                    } else {
                        json!({})
                    }
                }
            }),
            Some(timeout),
        )?;
        if self.kiro_ide.is_some() && (initialized["agentCapabilities"]["loadSession"] != true ||
            initialized["agentCapabilities"]["_meta"]["kiro"]["strictSessionLoad"] != true) {
            return Err("Kiro IDE 未声明按原生标识恢复会话的能力".into());
        }
        self.inner.lock().expect("claude lock").initialized = true;
        Ok(())
    }

    fn ensure_agent(self: &Arc<Self>) -> Result<(), String> {
        let _running = self.spec.running()?;
        if let Some(ide) = &self.kiro_ide {
            let _connect = ide.connect.lock().map_err(|_| "Kiro IDE 连接状态不可用")?;
            if self.inner.lock().expect("ACP lock").ide_socket.is_some() {
                return Ok(());
            }
            let stream = ide.connect()?;
            let writer = stream.get_ref().try_clone().map_err(|e| e.to_string())?;
            let generation = {
                let mut inner = self.inner.lock().expect("ACP lock");
                inner.ide_socket = Some(writer.try_clone().map_err(|e| e.to_string())?);
                inner.stdin = Some(Box::new(writer));
                inner.initialized = false;
                inner.agent_gen
            };
            return self.start_reader(stream, generation);
        }
        let (stdout, generation) = {
            let mut inner = self.inner.lock().expect("claude lock");
            if inner.child.is_some() {
                return Ok(());
            }
            if let Some(prepare) = self.spec.prepare {
                if let Err(error) = prepare() {
                    eprintln!("[{}] prepare failed: {error}", self.spec.engine);
                }
            }
            let mut cmd = match &self.kiro_account {
                Some(account) => managed_kiro_command(&account.directory),
                None => spawn_command(self.spec, self.claude_account.is_some())?,
            };
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            prepend_local_bin(&mut cmd);
            if let Some(account) = &self.claude_account {
                account.profile.configure(&mut cmd);
                cmd.current_dir(account.profile.directory())
                    .env("CLAUDE_CODE_EXECUTABLE", account.executable()?)
                    .env("CLAUDE_AGENT_ACP_PROTOCOL", "v1");
            } else if self.spec.engine == "claude" && native_claude_override().is_none() {
                if let Ok(native) = claude_executable() {
                    cmd.env("CLAUDE_CODE_EXECUTABLE", native);
                }
            }
            for key in self.spec.strip_env {
                cmd.env_remove(key);
            }
            let engine = self.spec.engine;
            let managed_account = self.claude_account.is_some() || self.kiro_account.is_some();
            let mut child = cmd.spawn().map_err(|e| {
                #[cfg(target_os = "macos")]
                {
                    return crate::host::explain_exec_error(&format!("{engine} agent"), &e);
                }
                #[cfg(not(target_os = "macos"))]
                {
                    format!("启动 {engine} agent 失败: {e}")
                }
            })?;
            let stderr = child.stderr.take().ok_or_else(|| format!("{engine} stderr"))?;
            let stdin = child.stdin.take().ok_or_else(|| format!("{engine} stdin"))?;
            let stdout = child.stdout.take();
            inner.child = Some(child);
            inner.stdin = Some(Box::new(stdin));
            inner.initialized = false;
            thread::Builder::new()
                .name(format!("linger-{engine}-stderr"))
                .spawn(move || {
                    let mut reader = BufReader::new(stderr);
                    let mut buf = String::new();
                    loop {
                        buf.clear();
                        match reader.read_line(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(_) if !managed_account => eprint!("[{engine}-agent] {buf}"),
                            Ok(_) => {}
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            (stdout, inner.agent_gen)
        };
        let Some(stdout) = stdout else {
            return Ok(());
        };
        self.start_reader(BufReader::new(stdout), generation)
    }

    fn start_reader(self: &Arc<Self>, reader: impl BufRead + Send + 'static, generation: u64) -> Result<(), String> {
        let runtime = Arc::downgrade(self);
        let engine = self.spec.engine;
        thread::Builder::new()
            .name(format!("linger-{engine}-stdout"))
            .spawn(move || {
                for line in reader.lines() {
                    let Ok(line) = line else { break };
                    let line = line.trim();
                    if line.is_empty() || !line.starts_with('{') {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(line) else {
                        continue;
                    };
                    let Some(rt) = runtime.upgrade() else { break };
                    if rt.inner.lock().expect("ACP lock").agent_gen != generation {
                        break;
                    }
                    rt.on_rpc(msg);
                }
                eprintln!("[{engine}] agent stdout closed");
                if let Some(rt) = runtime.upgrade() {
                    rt.on_agent_exit_for(generation);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn on_rpc(&self, msg: Value) {
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            if method == "session/update" {
                if let Some(params) = msg.get("params") {
                    self.on_update(params);
                }
                return;
            }
            if msg.get("id").is_some() {
                self.on_client_request(&msg);
                return;
            }
            return;
        }
        let Some(id) = msg.get("id").and_then(Value::as_u64).or_else(|| {
            msg.get("id").and_then(Value::as_i64).map(|n| n as u64)
        }) else {
            return;
        };
        if let Some(tx) = self.inner.lock().expect("claude lock").pending.remove(&id) {
            let _ = tx.send(msg);
        }
    }

    fn on_client_request(&self, msg: &Value) {
        let Some(id) = msg.get("id") else { return };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let wf_session={let inner=self.inner.lock().expect("claude lock");grok_map::acp_session_id(&msg["params"]).and_then(|id|inner.linger_of.get(id).cloned()).or_else(||(inner.linger_of.len()==1).then(||inner.linger_of.values().next().cloned()).flatten())};
        if method=="session/request_permission"{if let Some(response)=wf_session.as_deref().and_then(|s|crate::workflows::runtime::permission(s,msg)){let _=self.write_json(&json!({"jsonrpc":"2.0","id":id,"result":response}));return;}}
        let result = if method == "fs/read_text_file" || method == "fs/readTextFile" {
            let path = msg
                .pointer("/params/path")
                .and_then(Value::as_str)
                .unwrap_or("");
            if let Some(session)=wf_session.as_deref(){if let Err(error)=crate::workflows::runtime::guard_read(session,path){let _=self.write_json(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":error}}));return;}}
            match std::fs::read_to_string(path) {
                Ok(content) => json!({ "content": content.chars().take(80_000).collect::<String>() }),
                Err(e) => {
                    let _ = self.write_json(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32000, "message": format!("read {path}: {e}") }
                    }));
                    return;
                }
            }
        } else if method == "session/request_permission" || super::native_interactions::supported(method) {
            let acp=grok_map::acp_session_id(&msg["params"]).unwrap_or("");
            let session=self.inner.lock().expect("claude lock").linger_of.get(acp).cloned();
            if let Some(session)=session {
                self.decisions.enqueue(self.spec.engine,&session,msg);
            } else {
                let _=self.write_json(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"Exact native session is not bound"}}));
            }
            return;
        } else {
            json!({})
        };
        let _ = self.write_json(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }

    fn on_update(&self, params: &Value) {
        let acp = grok_map::acp_session_id(params).unwrap_or("");
        let linger_id = {
            let inner = self.inner.lock().expect("claude lock");
            if self.spec.engine == kiro_ide::PLATFORM && inner.linger_of.get(acp)
                .is_none_or(|id| !inner.generating.contains(id))
            {
                // Native session/load replays history and can also emit updates
                // from IDE windows. Only our active prompt owns the Linger turn.
                return;
            }
            inner
                .linger_of
                .get(acp)
                .cloned()
                .unwrap_or_else(|| format!("{}{acp}", self.spec.prefix))
        };
        if self.spec.engine == CLAUDE_PLATFORM {
            if let Some(signal) = claude::rate_limit_from_update(params) {
                let mut inner = self.inner.lock().expect("claude lock");
                if inner.generating.contains(&linger_id) {
                    inner.claude_rate_limits.entry(linger_id.clone())
                        .and_modify(|prior| prior.1 = prior.1.max(signal.1))
                        .or_insert(signal);
                }
            }
        }
        let mapped = grok_map::map_update(params);
        self.decisions.observe_resolution(&linger_id,params);
        let output = grok_map::output_links(params);
        let now = crate::store::now_ms();
        let (changed, seq, flush_text) = {
            let mut inner = self.inner.lock().expect("claude lock");
            let mut flush_text = None;
            match &mapped {
                Mapped::Text(chunk) => {
                    inner
                        .text_buf
                        .entry(linger_id.clone())
                        .or_default()
                        .push_str(chunk);
                }
                Mapped::TurnEnd => {
                    flush_text = inner.text_buf.remove(&linger_id);
                }
                _ => {}
            }
            if !output.is_empty() { crate::artifacts::append_unique_links(inner.text_buf.entry(linger_id.clone()).or_default(), &output); }
            let proc = inner.process.entry(linger_id.clone()).or_default();
            let changed = proc.apply_with_output(&mapped, &output, now);
            let seq = proc.seq();
            (changed, seq, flush_text)
        };
        if let Some(text) = flush_text {
            self.append_assistant(&linger_id, &text);
        }
        self.push_mirror(&linger_id, &changed, now, seq);
        self.save_process(&linger_id, now, matches!(mapped, Mapped::TurnEnd));
    }

    fn save_process(&self, session_id: &str, now: i64, force: bool) {
        let bubbles = {
            let mut inner = self.inner.lock().expect("kiro mirror lock");
            if !force && inner.process_saved_at.get(session_id).is_some_and(|at| now - at < 2000) { return; }
            let Some(process) = inner.process.get(session_id) else { return; };
            let rows=process.bubbles();
            let bubbles=rows.iter().skip(rows.len().saturating_sub(200)).cloned().collect::<Vec<_>>();
            inner.process_saved_at.insert(session_id.into(),now);
            bubbles
        };
        let _=self.with_store(|store| store.mutate_sessions(|data| {
            if let Some(row)=data.sessions.iter_mut().find(|row|row.id == session_id) {
                row.extra.insert(format!("{}Process", self.spec.catalog_key),json!(bubbles));
            }
        }));
    }

    fn push_mirror(&self, linger_id: &str, bubbles: &[Value], now_ms: i64, seq: u64) {
        if bubbles.is_empty() {
            return;
        }
        let mirror = self.inner.lock().expect("claude lock").mirror.clone();
        let Some(mirror) = mirror else { return };
        mirror.ingest_stream(&json!({
            "composerId": linger_id,
            "authoritative": true,
            "ts": now_ms,
            "seq": seq,
            "bubbles": bubbles,
        }));
    }

    fn append_assistant(&self, linger_id: &str, body: &str) {
        if body.trim().is_empty() {
            return;
        }
        let changed = self.with_store(|store| {
            store
                .op_settle_turn_assistant(linger_id, body.to_string())
                .ok()
                .is_some_and(|write| {
                    matches!(
                        write,
                        crate::store::TurnAssistantWrite::Appended(_)
                            | crate::store::TurnAssistantWrite::Updated(_)
                    )
                })
        });
        if changed == Some(true) {
            crate::bridge::request_state_push();
        }
    }

    fn append_notice(&self, linger_id: &str, body: &str) {
        let _ = self.with_store(|store| {
            store.op_append_message(linger_id, "assistant".into(), body.to_string(), true)
        });
        crate::bridge::request_state_push();
    }

    fn flush_text(&self, linger_id: &str) {
        let text = self
            .inner
            .lock()
            .expect("claude lock")
            .text_buf
            .remove(linger_id)
            .unwrap_or_default();
        if !text.is_empty() {
            self.append_assistant(linger_id, &text);
        }
    }

    fn settle_process(&self, linger_id: &str) {
        let now = crate::store::now_ms();
        let (changed, seq) = {
            let mut inner = self.inner.lock().expect("claude lock");
            match inner.process.get_mut(linger_id) {
                Some(proc) => (proc.settle_open(now), proc.seq()),
                None => (Vec::new(), 0),
            }
        };
        self.push_mirror(linger_id, &changed, now, seq);
        self.save_process(linger_id,now,true);
    }

    fn begin_prompt(&self, session_id: &str) -> Option<u64> {
        let (turn, wait) = {
            let mut inner = self.inner.lock().expect("claude lock");
            if inner.generating.contains(session_id) {
                return None;
            }
            let turn = inner
                .turns
                .get(session_id)
                .copied()
                .unwrap_or(0)
                .wrapping_add(1);
            inner.turns.insert(session_id.to_string(), turn);
            inner.generating.insert(session_id.to_string());
            inner.claude_rate_limits.remove(session_id);
            (turn, inner.wait.clone())
        };
        if let Some(wait) = wait {
            wait.note_prompt_open(session_id);
        }
        Some(turn)
    }

    fn turn_is(&self, session_id: &str, turn: u64) -> bool {
        self.inner
            .lock()
            .expect("claude lock")
            .turns
            .get(session_id)
            .copied()
            == Some(turn)
    }

    fn abandon_turn(&self, session_id: &str, turn: u64) {
        if self.turn_is(session_id, turn) {
            self.end_prompt(session_id);
        }
    }

    /// 补一次取消。写失败只把 stdin 放回去，不走 `on_agent_exit`，避免拆掉别的回合。
    fn notify_session_cancel(&self, acp: &str) {
        let value = json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": { "sessionId": acp }
        });
        let line = format!("{value}\n");
        #[cfg(test)]
        {
            let mut inner = self.inner.lock().expect("claude lock");
            inner.outgoing.push(value.to_string());
        }
        let _write = self.write_mu.lock().expect("claude write lock");
        let (mut stdin, gen) = {
            let mut inner = self.inner.lock().expect("claude lock");
            let gen = inner.agent_gen;
            let Some(stdin) = inner.stdin.take() else {
                return;
            };
            (stdin, gen)
        };
        let _wrote = stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush());
        let mut inner = self.inner.lock().expect("claude lock");
        if inner.agent_gen == gen {
            inner.stdin = Some(stdin);
        }
    }

    /// 回合已经被停掉时告诉调用方不要再结算。
    /// 新的 `begin_prompt` 还占着这条会话时不补取消，避免打到新回合上。
    fn abandon_prompt_if_replaced(&self, session_id: &str, turn: u64, acp: &str) -> bool {
        if self.turn_is(session_id, turn) {
            return false;
        }
        if self.kiro_ide.is_some() || self.is_generating(session_id) {
            return true;
        }
        self.notify_session_cancel(acp);
        true
    }

    fn invalidate_turn(&self, session_id: &str) {
        let mut inner = self.inner.lock().expect("claude lock");
        let turn = inner
            .turns
            .get(session_id)
            .copied()
            .unwrap_or(0)
            .wrapping_add(1);
        inner.turns.insert(session_id.to_string(), turn);
    }

    fn flush_phone(&self, session_id: &str) {
        let app = self.inner.lock().expect("claude lock").app.clone();
        if let Some(app) = app {
            let _ = crate::bridge::deliver_mobile_outbox(&app, session_id);
        }
    }

    pub fn replay_into(&self, mirror: &MirrorRuntime, linger_id: &str) {
        let (bubbles, seq) = {
            let inner = self.inner.lock().expect("claude lock");
            match inner.process.get(linger_id) {
                Some(proc) => (proc.bubbles().to_vec(), proc.seq()),
                None => (Vec::new(), 0),
            }
        };
        if bubbles.is_empty() {
            let key = format!("{}Process", self.spec.catalog_key);
            if let Some(Some(rows))=self.with_store(|store|store.read(|data|data.sessions.sessions.iter().find(|s|s.id == linger_id).and_then(|s|s.extra.get(&key)).cloned())) {
                mirror.ingest_stream(&json!({"composerId":linger_id,"authoritative":true,"ts":crate::store::now_ms(),"bubbles":rows}));
            }
            return;
        }
        mirror.ingest_stream(&json!({
            "composerId": linger_id,
            "authoritative": true,
            "ts": crate::store::now_ms(),
            "seq": seq,
            "bubbles": bubbles,
        }));
    }

    fn end_prompt(&self, session_id: &str) {
        self.decisions.clear_session(session_id);
        let wait = {
            let mut inner = self.inner.lock().expect("claude lock");
            inner.generating.remove(session_id);
            inner.wait.clone()
        };
        if let Some(wait) = wait {
            wait.note_prompt_closed(session_id);
        }
    }

    pub fn create_session(self: &Arc<Self>, cwd: &str) -> Result<String, String> {
        let bind_id = crate::store::gen_id("bind");
        let ide_identity = self.kiro_ide.as_ref().map(|ide| {
            if !same_file::is_same_file(cwd, &ide.path).unwrap_or(false) {
                return Err("Kiro IDE 项目路径与连接不一致".into());
            }
            self.kiro_ide_identity()
        }).transpose()?;
        let result = self.open_agent_session(
            "session/new",
            json!({ "cwd": cwd, "mcpServers": linger_mcp_servers(self.spec, &bind_id) }),
        )?;
        let acp = result
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "session/new 没有 sessionId".to_string())?;
        if let Some(identity) = &ide_identity {
            if !kiro_ide::valid_session_id(&acp) {
                return Err("Kiro IDE 返回了无法核实的原生会话标识".into());
            }
            self.verify_kiro_ide_identity(identity)?;
        }
        let linger_id = format!("{}{acp}", self.spec.prefix);
        let catalog = catalog_from_acp(self.spec, &result);
        let mut inner = self.inner.lock().expect("claude lock");
        inner.linger_of.insert(acp, linger_id.clone());
        inner.binds.insert(linger_id.clone(), bind_id);
        if let Some(identity) = ide_identity {
            inner.ide_accounts.insert(linger_id.clone(), identity);
        }
        inner.catalogs.insert(linger_id.clone(), catalog);
        Ok(linger_id)
    }

    fn open_agent_session(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, String> {
        let _running = self.spec.running()?;
        if self.kiro_account.is_some() {
            let _setup = self.account_setup.lock().map_err(|_| "Kiro 账号验证锁不可用")?;
            self.verify_kiro_account()?;
            self.ensure_initialized()?;
            let generation = self.inner.lock().expect("kiro lock").agent_gen;
            let resume = params["sessionId"].as_str().map(str::to_owned);
            let result = self.rpc(method, params)?;
            let verified = self.verify_kiro_account();
            if self.inner.lock().expect("kiro lock").agent_gen != generation {
                return Err("核对身份时 Kiro 进程已退出".into());
            }
            if let Err(error) = verified {
                if let Some(id) = result["sessionId"].as_str().or(resume.as_deref()) {
                    let _ = self.close_agent_session(id);
                }
                return Err(error);
            }
            return Ok(result);
        }
        let Some(account) = &self.claude_account else {
            self.ensure_initialized()?;
            return self.rpc(method, params);
        };
        let _setup = self.account_setup.lock().map_err(|_| "Claude Code 账号验证锁不可用")?;
        let cwd = Path::new(params["cwd"].as_str().ok_or("缺少 Claude Code 工作区")?);
        let identity = account.profile.verify_cli(&account.executable()?, cwd)?;
        self.ensure_initialized().map_err(|_| "无法启动 Claude Code ACP，请检查 Node.js、Claude Code 与 ACP 适配器")?;
        let generation = self.inner.lock().expect("claude lock").agent_gen;
        let resume = params["sessionId"].as_str().map(str::to_owned);
        let result = self.rpc(method, params).map_err(|_| {
            if method == "session/load" {
                "Claude Code 无法在绑定账号下恢复此会话，请检查工作区与会话历史"
            } else {
                "Claude Code 无法用所选配置打开会话，请检查登录与工作区设置"
            }
        })?;
        // The adapter publishes the SDK's account during new/load, before
        // replying. Query the same agent that will receive session/prompt.
        let verified = self.rpc_wait("auth/status", json!({}), Some(Duration::from_secs(8)))
            .map_err(|_| "Claude Code 适配器无法核对执行身份，请更新 claude-agent-acp".to_owned())
            .and_then(|status| identity.verify_agent(&status));
        if self.inner.lock().expect("claude lock").agent_gen != generation {
            return Err("核对账号时 Claude Code 进程已退出，请重试".into());
        }
        if let Err(error) = verified {
            if let Some(id) = result["sessionId"].as_str().or(resume.as_deref()) {
                let _ = self.close_agent_session(id);
            }
            return Err(error);
        }
        Ok(result)
    }

    fn close_agent_session(self: &Arc<Self>, id: &str) -> Result<Value, String> {
        self.rpc_wait("session/close", json!({"sessionId":id}), Some(Duration::from_secs(3)))
    }

    fn kiro_ide_identity(self: &Arc<Self>) -> Result<String, String> {
        self.ensure_initialized()?;
        let result = self.rpc_wait("linger/kiro/identity", json!({}), Some(Duration::from_secs(12)))?;
        result["identity"].as_str()
            .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned)
            .ok_or_else(|| "未能确认 Kiro IDE 登录身份，请在 Linger 打开的 Kiro IDE 窗口中登录后重试".into())
    }

    fn verify_kiro_ide_identity(self: &Arc<Self>, expected: &str) -> Result<(), String> {
        (self.kiro_ide_identity()? == expected).then_some(())
            .ok_or_else(|| "当前 Kiro IDE 登录的账号与原会话不同，请切回原账号".into())
    }

    fn confirm_kiro_ide_session(self: &Arc<Self>, id: &str, cwd: &str) -> Result<(), String> {
        let mut cursor = None::<String>;
        let mut seen = HashSet::new();
        loop {
            let mut args = json!({"cwd":cwd});
            if let Some(cursor) = &cursor {
                args["cursor"] = json!(cursor);
            }
            let result = self.rpc("session/list", args)?;
            let rows = result["sessions"].as_array().ok_or("Kiro IDE 未返回本地会话目录")?;
            if rows.iter().any(|row| row["sessionId"] == id && row["cwd"].as_str()
                .is_none_or(|path| same_file::is_same_file(path, cwd).unwrap_or(false)))
            {
                return Ok(());
            }
            cursor = result["nextCursor"].as_str().filter(|value| !value.is_empty()).map(str::to_owned);
            if !cursor.as_ref().is_some_and(|value| seen.len() < 128 && seen.insert(value.clone())) {
                return Err("Kiro IDE 原项目中没有找到这条会话，请检查本机历史".into());
            }
        }
    }

    pub fn bound_acp(&self, linger_id: &str) -> Option<String> {
        self.mapped_acp(linger_id)
    }

    fn note_config_catalog(&self, acp: &str, value: &Value) -> Option<ClaudeCatalog> {
        if !value["configOptions"].is_array() { return None; }
        let mut fresh = catalog_from_acp(self.spec, value);
        let mut inner = self.inner.lock().ok()?;
        let id = inner.linger_of.get(acp)?.clone();
        if let Some(previous) = inner.catalogs.get(&id) {
            if fresh.modes.is_empty() { fresh.modes = previous.modes.clone(); }
            if fresh.current_mode.is_none() { fresh.current_mode = previous.current_mode.clone(); }
        }
        inner.catalogs.insert(id, fresh.clone());
        Some(fresh)
    }

    pub fn sync_catalog(&self, store: &Store, id: &str) {
        let catalog = self.inner.lock().ok().and_then(|inner| inner.catalogs.get(id).cloned());
        if let Some(catalog) = catalog { store_catalog(self.spec, store, id, &catalog); }
    }

    /// Query the real client's advertised choices without creating a sidebar row.
    pub fn workflow_catalog(self: &Arc<Self>, cwd: &str) -> Result<Value, String> {
        let mut cache = self.compose_cache.lock().map_err(|e|e.to_string())?;
        if let Some((_, value)) = cache.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(60)) { return Ok(value.clone()); }
        // Never switch an existing user session to inspect model-dependent
        // settings. This isolated metadata session has no prompts or MCP tools.
        let initial = self.open_agent_session("session/new", json!({"cwd":cwd,"mcpServers":[],
            "_meta":{"claudeCode":{"options":{"persistSession":false}}}}))?;
        let acp = initial["sessionId"].as_str().ok_or("模型目录未返回会话标识")?;
        let mut catalog = catalog_from_acp(self.spec, &initial);
        for model in &mut catalog.models {
            if model["id"].as_str() == catalog.current_model.as_deref() { continue; }
            let (method, params) = model_rpc_call(self.spec, acp, model["id"].as_str().unwrap_or(""));
            match self.rpc_wait(method, params, Some(Duration::from_secs(5))) {
                Ok(value) => {
                    let fresh = catalog_from_acp(self.spec, &value);
                    if let Some(row) = fresh.models.iter().find(|row| row["id"] == model["id"]) { *model = row.clone(); }
                }
                Err(_) => { model["optionsUnavailable"] = json!(true); }
            }
        }
        if self.claude_account.is_some() || self.kiro_account.is_some() {
            let _ = self.close_agent_session(acp);
        }
        let value = json!({"ok":true,"engine":self.spec.engine,"model":catalog.current_model,
            "mode":catalog.current_mode,"effort":catalog.current_effort,
            "models":catalog.models,"modes":catalog.modes});
        *cache = Some((Instant::now(), value.clone()));
        Ok(value)
    }

    fn mapped_acp(&self, linger_id: &str) -> Option<String> {
        let inner = self.inner.lock().expect("claude lock");
        inner
            .linger_of
            .iter()
            .find(|(_, linger)| linger.as_str() == linger_id)
            .map(|(acp, _)| acp.clone())
    }

    fn bind_for_send(self: &Arc<Self>, store: &Store, linger_id: &str) -> Result<String, String> {
        let _running = self.spec.running()?;
        let cwd = if self.spec.engine == CLAUDE_PLATFORM {
            let (binding, cwd) = claude_session_metadata(store, linger_id)?;
            if binding.as_deref() != self.account_id() {
                return Err("Claude Code 会话的绑定账号与执行进程不一致".into());
            }
            cwd
        } else if self.spec.engine == KIRO_PLATFORM {
            let profile = managed::session_profile(store, Client::Kiro, linger_id)?;
            if profile.as_ref().map(|profile| &profile.id) != self.kiro_profile().map(|profile| &profile.id) {
                return Err("Kiro CLI 会话的绑定账号与执行进程不一致".into());
            }
            store.read(|data| data.sessions.sessions.iter().find(|row| row.id == linger_id)
                .and_then(|row| row.extra.get(managed::SESSION_CWD))
                .and_then(Value::as_str).map(str::to_owned))
        } else {
            None
        };
        let cwd = cwd.or_else(|| store.session_workspace(linger_id))
            .filter(|path| !path.trim().is_empty())
            .unwrap_or_else(|| ".".into());
        let ide_account = self.kiro_ide.as_ref().map(|workspace| {
            if !same_file::is_same_file(&cwd, &workspace.path).unwrap_or(false) {
                return Err("Kiro IDE 会话的原工作区不可用".into());
            }
            let account = store.read(|data| data.sessions.sessions.iter().find(|row| row.id == linger_id)
                .filter(|row| row.extra.get("acpSessionId").and_then(Value::as_str)
                    == linger_id.strip_prefix(kiro_ide::PREFIX))
                .and_then(|row| row.extra.get(kiro_ide::ACCOUNT)).and_then(Value::as_str).map(str::to_owned))
                .ok_or("Kiro IDE 原会话的账号或原生标识缺失")?;
            self.verify_kiro_ide_identity(&account)?;
            Ok::<_, String>(account)
        }).transpose()?;
        if let Some(acp) = self.mapped_acp(linger_id) {
            if let Some(account) = &self.claude_account {
                account.profile.verify_cli(&account.executable()?, Path::new(&cwd))?;
            }
            self.verify_kiro_account()?;
            return Ok(acp);
        }
        let acp = linger_id
            .strip_prefix(self.spec.prefix)
            .unwrap_or(linger_id)
            .trim()
            .to_string();
        if acp.is_empty() || acp.starts_with("mcp-") || linger_id.starts_with("mcp-") {
            return Err(format!(
                "这条会话不是 Linger 拉起的 {}，没有去启动进程",
                self.spec.label
            ));
        }
        let bind_id = linger_bind_id(store, linger_id);
        let label = self.spec.label;
        if ide_account.is_some() {
            if !kiro_ide::valid_session_id(&acp) {
                return Err("Kiro IDE 原生会话标识无效".into());
            }
            self.confirm_kiro_ide_session(&acp, &cwd)?;
        }
        let mut load = json!({ "sessionId": acp, "cwd": cwd, "mcpServers": linger_mcp_servers(self.spec, &bind_id) });
        if ide_account.is_some() {
            load["_meta"] = json!({"kiro":{"sessionSource":"local","requireExisting":true,"noReplay":true}});
        }
        let loaded = self
            .open_agent_session("session/load", load)
            .map_err(|err| format!("加载 {label} 会话 {acp} 失败: {err}"))?;
        if let Some(account) = &ide_account {
            if loaded["sessionId"].as_str().is_some_and(|id| id != acp) {
                return Err("Kiro IDE 恢复了不同的原生会话，操作已停止".into());
            }
            self.verify_kiro_ide_identity(account)?;
        }
        let catalog = catalog_from_acp(self.spec, &loaded);
        self.inner
            .lock()
            .expect("claude lock")
            .catalogs
            .insert(linger_id.to_string(), catalog.clone());
        store_catalog(self.spec, store, linger_id, &catalog);
        let mut inner = self.inner.lock().expect("claude lock");
        inner
            .linger_of
            .retain(|id, linger| id == &acp || linger != linger_id);
        inner.linger_of.insert(acp.clone(), linger_id.to_string());
        Ok(acp)
    }

    pub fn cancel(&self, linger_id: &str) -> Result<(), String> {
        let (acp, generation, active, connected) = {
            let inner = self.inner.lock().expect("ACP lock");
            let id = inner.linger_of.iter().find(|(_, id)| id.as_str() == linger_id).map(|(acp, _)| acp.clone());
            (id, inner.agent_gen, inner.generating.contains(linger_id), inner.initialized)
        };
        if self.spec.engine == kiro_ide::PLATFORM && self.kiro_ide.is_none() {
            return Err("Kiro IDE 原会话的运行连接已断开，停止结果待核对".into());
        }
        if active && acp.is_none() {
            return Err(format!("{} 尚未确认原生会话，请稍后再停止", self.spec.label));
        }
        // Cancel the original native session before releasing permissions or
        // changing local state. A failed write is never a successful stop.
        if let Some(acp) = acp.filter(|_| active || connected || self.kiro_ide.is_some()) {
            self.write_json_for(&json!({
                "jsonrpc": "2.0",
                "method": "session/cancel",
                "params": { "sessionId": acp }
            }), Some(generation), None)?;
        }
        self.invalidate_turn(linger_id);
        for response in self.decisions.cancel_responses(linger_id) {
            let _ = self.write_json_for(&response, Some(generation), None);
        }
        self.end_prompt(linger_id);
        self.settle_process(linger_id);
        self.flush_text(linger_id);
        if let Some(wait) = self.inner.lock().expect("claude lock").wait.clone() {
            wait.end_replying(linger_id);
        }
        self.flush_phone(linger_id);
        crate::bridge::request_state_push();
        Ok(())
    }

    #[cfg(test)]
    fn on_agent_exit(&self) {
        let generation = self.inner.lock().expect("claude lock").agent_gen;
        self.on_agent_exit_for(generation);
    }

    fn on_agent_exit_for(&self, generation: u64) {
        let spec = self.spec;
        let mut inner = self.inner.lock().expect("claude lock");
        if inner.agent_gen != generation {
            return;
        }
        self.decisions.clear();
        inner.initialized = false;
        inner.agent_gen = inner.agent_gen.wrapping_add(1);
        let generating: Vec<String> = inner
            .generating
            .iter()
            .filter(|id| spec.owns(id))
            .cloned()
            .collect();
        for id in &generating {
            inner.generating.remove(id);
        }
        let pending = std::mem::take(&mut inner.pending);
        let drained: Vec<(String, String)> = inner
            .text_buf
            .iter()
            .filter(|(id, _)| spec.owns(id))
            .map(|(id, text)| (id.clone(), text.clone()))
            .collect();
        for (id, _) in &drained {
            inner.text_buf.remove(id);
        }
        let now = crate::store::now_ms();
        let settled: Vec<(String, Vec<Value>, u64, Vec<Value>)> = inner
            .process
            .iter_mut()
            .filter(|(id, _)| spec.owns(id))
            .map(|(id, proc)| {
                let changed = proc.settle_open(now);
                let rows = proc.bubbles();
                (id.clone(), changed, proc.seq(), rows.iter().skip(rows.len().saturating_sub(200)).cloned().collect::<Vec<_>>())
            })
            .filter(|(_, _, _, rows)| !rows.is_empty())
            .collect();
        inner.process.retain(|id, _| !spec.owns(id));
        inner.linger_of.retain(|_, linger| !spec.owns(linger));
        inner.binds.retain(|id, _| !spec.owns(id));
        inner.ide_accounts.clear();
        inner.catalogs.retain(|id, _| !spec.owns(id));
        inner.stdin = None;
        if let Some(socket) = inner.ide_socket.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
        if let Some(mut child) = inner.child.take() {
            crate::host::stop_owned_child(&mut child);
            let _ = child.wait();
        }
        let wait = inner.wait.clone();
        drop(inner);
        for (linger_id, bubbles, seq, rows) in settled {
            self.push_mirror(&linger_id, &bubbles, now, seq);
            let _ = self.with_store(|store| store.mutate_sessions(|data| {
                if let Some(row) = data.sessions.iter_mut().find(|row| row.id == linger_id) {
                    row.extra.insert(format!("{}Process", spec.catalog_key), json!(rows));
                }
            }));
        }
        for (linger_id, text) in drained {
            if !text.is_empty() {
                self.append_assistant(&linger_id, &text);
            }
        }
        if let Some(wait) = wait {
            for id in generating {
                wait.note_prompt_closed(&id);
                wait.end_replying(&id);
            }
        }
        let dead = json!({
            "jsonrpc": "2.0",
            "error": { "code": -32000, "message": format!("{} agent 已退出", spec.engine) }
        });
        for (_, tx) in pending {
            let _ = tx.send(dead.clone());
        }
        crate::bridge::request_state_push();
    }
}

impl Drop for AcpCli {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.stdin = None;
            if let Some(socket) = inner.ide_socket.take() {
                let _ = socket.shutdown(Shutdown::Both);
            }
            if let Some(mut child) = inner.child.take() {
                crate::host::stop_owned_child(&mut child);
                let _ = child.wait();
            }
        }
    }
}

#[derive(Default)]
struct Runtimes {
    engines: HashMap<&'static str, Arc<AcpCli>>,
    claude_accounts: HashMap<String, Arc<AcpCli>>,
    kiro_accounts: HashMap<String, Arc<AcpCli>>,
    kiro_ide_workspaces: HashMap<(PathBuf, PathBuf), Arc<AcpCli>>,
}

fn runtimes() -> &'static Mutex<Runtimes> {
    static SLOTS: OnceLock<Mutex<Runtimes>> = OnceLock::new();
    SLOTS.get_or_init(|| Mutex::new(Runtimes::default()))
}

/// Unbound sessions and ACP clients that use their existing local login.
pub fn runtime(spec: &'static AcpEngineSpec) -> Arc<AcpCli> {
    runtimes().lock().expect("acp runtimes lock").engines
        .entry(spec.engine).or_insert_with(|| Arc::new(AcpCli::with_spec(spec))).clone()
}

pub(super) fn live_runtimes() -> Vec<Arc<AcpCli>> {
    let slots = runtimes().lock().expect("acp runtimes lock");
    slots.engines.values().chain(slots.claude_accounts.values()).chain(slots.kiro_accounts.values())
        .chain(slots.kiro_ide_workspaces.values()).cloned().collect()
}

#[cfg(test)]
pub(crate) fn stop_claude_fixture_runtimes() {
    let (accounts, legacy) = {
        let mut slots = runtimes().lock().expect("acp runtimes lock");
        (std::mem::take(&mut slots.claude_accounts), slots.engines.remove(CLAUDE_PLATFORM))
    };
    for runtime in accounts.into_values().chain(legacy) {
        runtime.on_agent_exit();
    }
}

fn claude_runtime(profile: claude::Profile) -> Result<Arc<AcpCli>, String> {
    let base = runtime(&CLAUDE_SPEC);
    let id = profile.id.clone();
    if let Some(runtime) = runtimes().lock().expect("acp runtimes lock").claude_accounts.get(&id).cloned() {
        return Ok(runtime);
    }
    let _running = CLAUDE_SPEC.running()?;
    claude::executable()?;
    let runtime = Arc::new(AcpCli::for_claude_account(profile, None));
    {
        let inner = base.inner.lock().expect("claude lock");
        if let (Some(app), Some(wait)) = (&inner.app, &inner.wait) {
            runtime.attach(app.clone(), wait.clone());
        }
    }
    Ok(runtimes().lock().expect("acp runtimes lock").claude_accounts.entry(id).or_insert(runtime).clone())
}

pub(crate) fn kiro_review_runtime(profile: Option<managed::Profile>) -> Result<Arc<AcpCli>, String> {
    Ok(match profile {
        Some(profile) => {
            let directory = kiro::directory(&profile)?.to_owned();
            Arc::new(AcpCli::with_managed_kiro(directory, Some(profile)))
        }
        None => Arc::new(AcpCli::with_spec(&KIRO_SPEC)),
    })
}

pub(crate) fn kiro_runtime(profile: managed::Profile) -> Result<Arc<AcpCli>, String> {
    let directory = kiro::directory(&profile)?.to_owned();
    let id = profile.id.clone();
    if let Some(runtime) = runtimes().lock().expect("acp runtimes lock").kiro_accounts.get(&id).cloned() {
        return Ok(runtime);
    }
    let base = runtime(&KIRO_SPEC);
    let runtime = Arc::new(AcpCli::with_managed_kiro(directory, Some(profile)));
    {
        let inner = base.inner.lock().expect("kiro lock");
        if let (Some(app), Some(wait)) = (&inner.app, &inner.wait) {
            runtime.attach(app.clone(), wait.clone());
        }
    }
    Ok(runtimes().lock().expect("acp runtimes lock").kiro_accounts.entry(id).or_insert(runtime).clone())
}

pub(crate) fn probe_kiro_account(directory: &Path) -> Result<managed::Identity, String> {
    let probe = Arc::new(AcpCli::with_managed_kiro(directory.to_owned(), None));
    kiro::identity(&probe.read_kiro_usage()?)
}

pub(crate) fn probe_current_kiro_account(directory: &Path) -> Result<managed::Identity, String> {
    let probe = Arc::new(AcpCli::with_managed_kiro(directory.to_owned(), None));
    probe.ensure_initialized_for(Duration::from_secs(7))
        .map_err(|_| "无法读取 Kiro CLI V3 登录，请检查安装后重新检测")?;
    let reading = probe.rpc_wait("_kiro/account/getUsage", json!({}), Some(Duration::from_secs(4)))
        .map_err(|_| "Kiro CLI 未返回登录身份，请检查版本或登录后重试")?;
    kiro::identity(&reading)
}

pub(crate) fn probe_kiro_quota(profile: &managed::Profile, query: managed::QuotaQuery<'_>) -> Option<managed::QuotaWindow> {
    let directory = kiro::directory(profile).ok()?;
    let probe = Arc::new(AcpCli::with_managed_kiro(directory.to_owned(), None));
    let budget = || query.deadline.checked_duration_since(std::time::Instant::now())
        .map(|time| time.min(Duration::from_secs(10)));
    probe.ensure_initialized_for(budget()?).ok()?;
    let rpc = |method, params| probe.rpc_wait(method, params, Some(budget()?)).ok();
    let read = || {
        let usage = rpc("_kiro/account/getUsage", json!({}))?;
        managed::verify_identity(Client::Kiro, profile, kiro::identity(&usage).ok()?).ok()?;
        kiro::credit_window(&usage)
    };
    let window = read()?;
    if !window.available { return Some(window); }
    let cwd = if query.workspace.is_empty() { directory.to_str()? } else { query.workspace };
    // The model list belongs to this account and workspace. Open a metadata
    // session with no prompt and close it as soon as we have the catalog.
    let initial = rpc("session/new", json!({"cwd":cwd,"mcpServers":[]}))?;
    let acp = initial["sessionId"].as_str()?;
    let eligible = (|| {
        let catalog = catalog_from_acp(&KIRO_MANAGED_SPEC, &initial);
        let wanted = if query.model.is_empty() { catalog.current_model.as_deref()? } else { query.model };
        if !catalog.models.iter().any(|model| model["id"] == wanted) { return None; }
        if catalog.current_model.as_deref() != Some(wanted) {
            let (method, params) = model_rpc_call(&KIRO_MANAGED_SPEC, acp, wanted);
            let result = rpc(method, params)?;
            if catalog_from_acp(&KIRO_MANAGED_SPEC, &result).current_model.as_deref() != Some(wanted) { return None; }
        }
        read().filter(|fresh| fresh.available)
    })();
    let _ = probe.close_agent_session(acp);
    eligible
}

pub(crate) fn runtime_for_new_session(spec: &'static AcpEngineSpec, store: &Store) -> Result<Arc<AcpCli>, String> {
    if spec.engine == kiro_ide::PLATFORM {
        return Err("请先为 Kiro IDE 选择本地工作区".into());
    }
    if spec.engine == CLAUDE_PLATFORM {
        if let Some(profile) = claude::active_profile(store)? {
            return claude_runtime(profile);
        }
    }
    if spec.engine == KIRO_PLATFORM {
        if let Some(profile) = managed::active_profile(store, Client::Kiro)? {
            return kiro_runtime(profile);
        }
    }
    Ok(runtime(spec))
}

pub(crate) fn runtime_for_creation(spec: &'static AcpEngineSpec, store: &Store, workspace: &str, model: &str)
    -> Result<Arc<AcpCli>, String>
{
    if spec.engine == kiro_ide::PLATFORM {
        return kiro_ide_runtime(store, workspace);
    }
    if spec.engine == KIRO_PLATFORM {
        if let Some(profile) = managed::profile_for_creation(store, Client::Kiro, workspace, model)? {
            return kiro_runtime(profile);
        }
        return Ok(runtime(spec));
    }
    runtime_for_new_session(spec, store)
}

fn claude_session_metadata(store: &Store, id: &str) -> Result<(Option<String>, Option<String>), String> {
    store.read(|data| {
        let Some(row) = data.sessions.sessions.iter().find(|row| row.id == id) else {
            return Ok((None, None));
        };
        let Some(value) = row.extra.get(claude::SESSION_ACCOUNT) else {
            return Ok((None, None));
        };
        let account = value.as_str().filter(|value| !value.is_empty()).ok_or("Claude Code 会话账号绑定损坏")?;
        let cwd = row.extra.get(claude::SESSION_CWD).and_then(Value::as_str).map(str::to_owned);
        Ok((Some(account.to_owned()), cwd))
    })
}

pub(crate) fn runtime_for_session(
    spec: &'static AcpEngineSpec, store: &Store, id: &str,
) -> Result<Arc<AcpCli>, String> {
    if spec.engine == kiro_ide::PLATFORM {
        let cwd = store.session_workspace(id).ok_or("Kiro IDE 会话缺少原工作区")?;
        return kiro_ide_runtime(store, &cwd);
    }
    if spec.engine == CLAUDE_PLATFORM {
        if let (Some(account), _) = claude_session_metadata(store, id)? {
            return claude_runtime(claude::session_profile(store, &account)?);
        }
    }
    if spec.engine == KIRO_PLATFORM {
        if let Some(profile) = managed::session_profile(store, Client::Kiro, id)? {
            return kiro_runtime(profile);
        }
    }
    Ok(runtime(spec))
}

fn kiro_ide_runtime(store: &Store, workspace: &str) -> Result<Arc<AcpCli>, String> {
    let target = kiro_ide::Workspace::new(store, workspace)?;
    let key = (store.dir().to_owned(), target.path.clone());
    let base = runtime(&KIRO_IDE_SPEC);
    let mut slots = runtimes().lock().map_err(|_| "Kiro IDE 运行状态不可用")?;
    if let Some(existing) = slots.kiro_ide_workspaces.get(&key) {
        return Ok(existing.clone());
    }
    let mut runtime = AcpCli::with_spec(&KIRO_IDE_SPEC);
    runtime.kiro_ide = Some(target);
    let inner = base.inner.lock().expect("ACP lock");
    if let (Some(app), Some(wait)) = (&inner.app, &inner.wait) {
        runtime.attach(app.clone(), wait.clone());
    }
    let runtime = Arc::new(runtime);
    slots.kiro_ide_workspaces.insert(key, runtime.clone());
    Ok(runtime)
}

pub(crate) fn verify_claude_profile(profile: claude::Profile, executable: PathBuf) -> Result<(), String> {
    let cwd = profile.directory().to_str().ok_or("Claude Code 配置目录路径无效")?.to_owned();
    let probe = Arc::new(AcpCli::for_claude_account(profile, Some(executable)));
    let session = probe.open_agent_session("session/new", json!({
        "cwd":cwd, "mcpServers":[],
        "_meta":{"claudeCode":{"options":{"persistSession":false,"strictMcpConfig":true}}}
    }))?;
    let id = session["sessionId"].as_str().ok_or("Claude Code 未返回验证会话")?;
    let _ = probe.close_agent_session(id);
    Ok(())
}

/// Stop also needs to reach an in-memory prompt during session/load or after
/// the profile directory became unavailable.
pub fn runtime_for_id(id: &str) -> Option<Arc<AcpCli>> {
    let spec = spec_for_id(id)?;
    let accounts: Vec<_> = {
        let slots = runtimes().lock().expect("acp runtimes lock");
        match spec.engine {
            CLAUDE_PLATFORM => slots.claude_accounts.values().cloned().collect(),
            kiro_ide::PLATFORM => slots.kiro_ide_workspaces.values().cloned().collect(),
            _ => slots.kiro_accounts.values().cloned().collect(),
        }
    };
    for runtime in accounts {
        let inner = runtime.inner.lock().expect("acp account lock");
        if inner.generating.contains(id) || inner.linger_of.values().any(|linger| linger == id) {
            return Some(runtime.clone());
        }
    }
    Some(runtime(spec))
}

fn managed_kiro_command(home: &Path) -> Command {
    #[cfg(test)]
    if let Some(driver) = kiro_fixture_drivers().lock().unwrap().get(home) {
        let mut cmd = node_fixture_command();
        cmd.arg(driver).env("LINGER_ACCOUNT_FIXTURE_PROVIDER", "kiro");
        kiro::configure(&mut cmd, home);
        crate::host::mark_owned_group(&mut cmd);
        return cmd;
    }
    let AcpLaunch::Bin(_, args) = KIRO_MANAGED_SPEC.launch else { unreachable!() };
    let mut cmd = crate::commands::no_window_command(kiro_program(true));
    cmd.args(args);
    kiro::configure(&mut cmd, home);
    configure_cli_path(&mut cmd, cfg!(target_os = "macos"));
    crate::host::mark_owned_group(&mut cmd);
    cmd
}

#[cfg(test)]
fn kiro_fixture_drivers() -> &'static Mutex<HashMap<PathBuf, PathBuf>> {
    static DRIVERS: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
    DRIVERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Mirror routing uses the same platform identity as send/model commands.
/// Looking up a runtime never launches its CLI or creates a native conversation.
pub fn mirror_runtime_for_session(store: &Store, id: &str) -> Option<Arc<AcpCli>> {
    runtime_for_session(crate::commands::session_acp_spec(store, id)?, store, id).ok()
}

/// 启动时给每个 ACP 引擎接上 app 与等待。
pub fn attach_all(app: &AppHandle, wait: &WaitState) {
    for spec in specs() {
        runtime(spec).attach(app.clone(), wait.clone());
    }
}

fn rpc_result(method: &str, msg: Value) -> Result<Value, String> {
    if let Some(err) = msg.get("error") {
        return Err(err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("acp rpc error")
            .to_string());
    }
    let _ = method;
    Ok(msg.get("result").cloned().unwrap_or(Value::Null))
}

fn spawn_command(spec: &AcpEngineSpec, managed_claude: bool) -> Result<Command, String> {
    use crate::commands::no_window_command;
    let fake = std::env::var(spec.fake_env).ok().filter(|v| !v.trim().is_empty());
    let override_bin = std::env::var(spec.bin_env).ok().filter(|v| !v.trim().is_empty());
    let mut cmd = if let Some(fake) = fake {
        let mut cmd = no_window_command("node");
        cmd.arg(fake.trim());
        cmd
    } else if let Some(bin) = override_bin {
        if spec.engine == KIRO_PLATFORM {
            no_window_command(kiro_program(false))
        } else {
            no_window_command(bin.trim())
        }
    } else {
        match spec.launch {
            AcpLaunch::Npx(package) => {
                let mut cmd = no_window_command(resolve_program(if cfg!(windows) { "npx.cmd" } else { "npx" }));
                cmd.args(["-y", if managed_claude { CLAUDE_ACCOUNT_ADAPTER } else { package }]);
                cmd
            }
            AcpLaunch::Bin(program, args) => {
                let executable = if spec.engine == KIRO_PLATFORM { kiro_program(false) } else { resolve_program(program) };
                let mut cmd = no_window_command(executable);
                cmd.args(args);
                cmd
            }
            AcpLaunch::KiroIde => return Err("请先为 Kiro IDE 选择本地工作区".into()),
        }
    };
    configure_cli_path(&mut cmd, cfg!(target_os = "macos"));
    crate::host::mark_owned_group(&mut cmd);
    Ok(cmd)
}

pub(crate) fn kiro_program(managed: bool) -> PathBuf {
    let configured = (!managed)
        .then(|| std::env::var(KIRO_SPEC.bin_env).ok())
        .flatten();
    let name = configured.as_deref().map(str::trim).filter(|v| !v.is_empty()).unwrap_or("kiro-cli");
    let path = Path::new(name);
    if path.components().count() > 1 { path.to_owned() } else { resolve_program(name) }
}

pub(crate) fn with_idle_cli<T>(
    spec: &AcpEngineSpec,
    store: &Store,
    wait: &WaitState,
    update: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let upgrade = spec.maintenance.try_write();
    let runtimes: Vec<_> = live_runtimes()
        .into_iter()
        .filter(|runtime| runtime.spec.engine == spec.engine)
        .collect();
    let mut busy = std::collections::BTreeSet::new();
    for runtime in &runtimes {
        busy.extend(runtime.inner.lock().expect("acp lock").generating.iter().cloned());
    }
    let sessions = store.read(|data| {
        data.sessions.sessions.iter()
            .filter(|row| spec_for_session(&row.id, row.extra.get("platform").and_then(Value::as_str))
                .is_some_and(|session_spec| session_spec.engine == spec.engine))
            .map(|row| (row.id.clone(), row.display_title().into_owned()))
            .collect::<Vec<_>>()
    });
    let titles = sessions.into_iter()
        .filter(|(id, _)| busy.contains(id) || wait.has_pending_for_session(id))
        .map(|(_, title)| title).collect::<Vec<_>>();
    if !busy.is_empty() || !titles.is_empty() {
        return Err(format!("{} 还有活跃会话{}，请在会话结束后更新", spec.label,
            if titles.is_empty() { String::new() } else { format!("（{}）", titles.join("、")) }));
    }
    let _upgrade = upgrade.ok_or_else(|| format!("{} 正在处理请求，请等当前操作结束", spec.label))?;
    for runtime in runtimes {
        let generation = {
            let inner = runtime.inner.lock().expect("acp lock");
            inner.child.as_ref().map(|_| inner.agent_gen)
        };
        if let Some(generation) = generation {
            runtime.on_agent_exit_for(generation);
        }
    }
    update()
}
fn configure_cli_path(cmd:&mut Command,macos:bool){
    if !macos{return;}
    let home=std::env::var_os("HOME").map(std::path::PathBuf::from);
    let mut paths=cmd.get_envs().find(|(k,_)|*k=="PATH").and_then(|(_,v)|v).map(|v|v.to_os_string()).or_else(||std::env::var_os("PATH")).map(|v|std::env::split_paths(&v).collect::<Vec<_>>()).unwrap_or_default();
    paths.extend(crate::host::extra_bin_dirs(home.as_deref()));
    let mut unique=std::collections::HashSet::new();paths.retain(|p|unique.insert(p.clone()));
    if let Ok(joined)=std::env::join_paths(paths){cmd.env("PATH",joined);}
}

/// 在 PATH、`~/.local/bin`，以及 Mac 上的 Homebrew 目录里找可执行文件。
/// 找不到就原样返回名字，让 `spawn` 报「找不到程序」。
fn resolve_program(program: &str) -> std::path::PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(std::path::PathBuf::from);
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = home.as_ref() {
        dirs.push(home.join(".local").join("bin"));
    }
    if !cfg!(windows) {
        dirs.extend(crate::host::extra_bin_dirs(home.as_deref()));
    }
    let names: Vec<String> = if cfg!(windows) && !program.contains('.') {
        vec![format!("{program}.exe"), format!("{program}.cmd"), program.to_string()]
    } else {
        vec![program.to_string()]
    };
    for dir in dirs {
        for name in &names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    std::path::PathBuf::from(program)
}

#[cfg(test)]
pub(super) fn node_fixture_command() -> Command {
    // The desktop acceptance runner can inherit only macOS system bin paths.
    // Use the same installation lookup as the native ACP clients.
    crate::commands::no_window_command(resolve_program("node"))
}

fn native_claude_override() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CODE_EXECUTABLE").filter(|value| !value.is_empty()).map(PathBuf::from)
}

pub(crate) fn claude_program() -> Result<PathBuf, String> {
    let program = native_claude_override()
        .unwrap_or_else(|| resolve_program(if cfg!(windows) { "claude.exe" } else { "claude" }));
    let unsupported = program.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    if unsupported || !program.is_file() {
        return Err("找不到 Claude Code 原生 CLI，请先安装 Claude Code 或设置 CLAUDE_CODE_EXECUTABLE".into());
    }
    Ok(program)
}

pub(crate) fn claude_executable() -> Result<PathBuf, String> {
    dunce::canonicalize(claude_program()?).map_err(|_| "无法打开 Claude Code 原生 CLI".into())
}

fn prepend_local_bin(cmd: &mut Command) {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) else {
        return;
    };
    let bin = std::path::PathBuf::from(home).join(".local").join("bin");
    let mut paths = vec![bin];
    let existing = cmd
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .and_then(|(_, value)| value)
        .map(|value| value.to_os_string())
        .or_else(|| std::env::var_os("PATH"));
    if let Some(path) = existing {
        paths.extend(std::env::split_paths(&path));
    }
    if let Ok(joined) = std::env::join_paths(paths) {
        cmd.env("PATH", joined);
    }
}

pub fn seed_session(
    store: &Store,
    runtime: &AcpCli,
    linger_id: &str,
    cwd: &str,
    acp: &str,
) -> Result<(), String> {
    let workspace = crate::commands::workspace::claim_from_grok_cli_cwd(cwd);
    let spec = runtime.spec;
    let title = std::path::Path::new(cwd)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(spec.label);
    let (bind_id, catalog, ide_account) = {
        let mut inner = runtime.inner.lock().expect("claude lock");
        (
            inner.binds.remove(linger_id),
            inner.catalogs.get(linger_id).cloned().unwrap_or_default(),
            inner.ide_accounts.remove(linger_id),
        )
    };
    if spec.engine == kiro_ide::PLATFORM && ide_account.is_none() {
        return Err("Kiro IDE 原生会话的登录身份未确认".into());
    }
    let kiro_profile = runtime.kiro_profile();
    let seed = || store.op_seed_empty_session(linger_id, |session| {
        session.title = title.to_owned();
        session.title_provisional = true;
        if let crate::commands::workspace::WorkspaceClaim::Authoritative(path) = workspace {
            session.workspace = Some(path);
            session.workspace_source = Some(crate::store::WORKSPACE_SOURCE_AUTHORITATIVE.into());
        }
        session.extra.insert("platform".into(), json!(spec.engine));
        session.extra.insert("acpSessionId".into(), json!(acp));
        session.extra.insert("preferredMode".into(), json!(""));
        session.extra.insert("preferredModel".into(), json!(""));
        session.extra.insert("preferredEffort".into(), json!(""));
        if let Some(account) = runtime.account_id() {
            session.extra.insert(claude::SESSION_ACCOUNT.into(), json!(account));
            session.extra.insert(claude::SESSION_CWD.into(), json!(cwd));
        }
        if let Some(profile) = kiro_profile {
            session.extra.insert(managed::SESSION_ACCOUNT.into(), json!(profile.id));
            session.extra.insert(managed::SESSION_CWD.into(), json!(cwd));
        }
        if let Some(identity) = &ide_account {
            session.extra.insert(kiro_ide::ACCOUNT.into(), json!(identity));
        }
        if let Some(bind_id) = bind_id {
            session.extra.insert("lingerBindId".into(), json!(bind_id));
        }
        write_catalog_fields(spec, &mut session.extra, &catalog);
    });
    let created = if let Some(profile) = kiro_profile {
        managed::with_binding(store, Client::Kiro, profile, seed)?
    } else if let Some(account) = &runtime.claude_account {
        claude::with_binding(store, &account.profile, seed)?
    } else {
        seed()?
    };
    if !created {
        return Err(format!("{} 返回了已存在的会话标识", spec.label));
    }
    Ok(())
}

pub fn workflow_bind(runtime:&Arc<AcpCli>,store:&Store,session:&str)->Result<String,String>{runtime.bind_for_send(store,session)}
pub fn submit(
    runtime: &Arc<AcpCli>,
    store: &Store,
    wait: &WaitState,
    session_id: &str,
    text: String,
    images: Vec<Value>,
) -> Result<Value, String> {
    submit_internal(runtime, store, wait, session_id, text, images, None)
}

fn submit_internal(
    runtime: &Arc<AcpCli>, store: &Store, wait: &WaitState,
    session_id: &str, text: String, images: Vec<Value>, persisted_message: Option<&str>,
) -> Result<Value, String> {
    crate::workflows::runtime::guard_send(session_id)?;
    let spec = runtime.spec;
    let engine = spec.engine;
    if !spec.owns(session_id) {
        eprintln!("[{engine}] prompt held; session is not a {} row session={session_id}", spec.prefix);
        return Ok(Value::Bool(false));
    }
    if persisted_message.is_some_and(|message_id| !resume_retry_pending(runtime, store, wait, session_id, message_id)) {
        return Ok(Value::Bool(false));
    }
    if runtime.is_generating(session_id) || wait.grok_send_should_queue(session_id) {
        eprintln!("[{engine}] prompt held for composer queue session={session_id}");
        return Ok(Value::Bool(false));
    }
    if transport_blocked() {
        return Err(format!("{} 传输已关闭", spec.label));
    }
    let _running = spec.running()?;
    let Some(turn) = runtime.begin_prompt(session_id) else {
        return Ok(Value::Bool(false));
    };
    let blocks = match super::grok::prompt_blocks(&text, &images) {
        Ok(blocks) => blocks,
        Err(error) => {
            runtime.abandon_turn(session_id, turn);
            return Err(error);
        }
    };
    let body = crate::wait::markdown_body_with_images(&text, &images);
    runtime.attach_wait(wait);
    let acp = match runtime.bind_for_send(store, session_id) {
        Ok(acp) => acp,
        Err(error) => {
            runtime.abandon_turn(session_id, turn);
            return Err(error);
        }
    };
    if let Err(error) = apply_saved_choices(runtime, store, session_id, &acp) {
        runtime.abandon_turn(session_id, turn);
        return Err(error);
    }
    let model_params = store.read(|data| data.sessions.sessions.iter().find(|row| row.id == session_id)
        .and_then(|row| row.extra.get("preferredModelParams")).cloned());
    if let Some(params) = model_params.filter(|value| value.as_array().is_some_and(|rows| !rows.is_empty())) {
        runtime.sync_catalog(store, session_id);
        if let Err(error) = set_session_params(runtime, store, session_id, &params) {
            runtime.abandon_turn(session_id, turn);
            return Err(error);
        }
    }
    // A restored turn already owns its user row. Re-appending it duplicates
    // the prompt in history and invalidates the retry's original message id.
    if persisted_message.is_some() && (!wait.pending_request_ids(session_id).is_empty()
        || wait.blocks_new_wait(session_id)
        || wait.should_suppress_background_resume(session_id, crate::store::now_ms())
        || !store.read(|data| data.sessions.sessions.iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.messages.last())
            .is_some_and(|last| Some(last.id.as_str()) == persisted_message && last.role == "user"))) {
        runtime.abandon_turn(session_id, turn);
        return Ok(Value::Bool(false));
    }
    if persisted_message.is_none() {
        match store.op_append_message(session_id, "user".into(), body, true) {
            Ok(added) => {
                if added {
                    let _ = store.op_title_opening_from_send(session_id, &text);
                }
            }
            Err(error) => {
                runtime.abandon_turn(session_id, turn);
                return Err(error);
            }
        }
    }
    wait.start_replying_from_user(session_id, session_id);
    crate::bridge::request_state_push();
    let linger_id = session_id.to_string();
    let rt = Arc::clone(runtime);
    let wait_bg = wait.clone();
    let acp_for_cancel = acp.clone();
    let label = spec.label;
    let wf_dispatch=crate::workflows::runtime::user_dispatch(store,session_id);
    if let Err(error) = thread::Builder::new()
        .name(format!("linger-{engine}-prompt"))
        .spawn(move || {
            if rt.abandon_prompt_if_replaced(&linger_id, turn, &acp_for_cancel) {
                return;
            }
            let mut quota_rejected = false;
            let mut claude_quota: Option<(String, Option<i64>)> = None;
            let ran = rt.verify_kiro_account().and_then(|_| rt.rpc_wait_observing(
                    "session/prompt",
                    json!({ "sessionId": acp, "prompt": blocks }),
                    None,
                    rt.kiro_ide.as_ref().map(|_| (linger_id.as_str(), turn)),
                    |message| {
                        quota_rejected = kiro::exhausted_error(&message["error"]);
                        if rt.spec.engine == CLAUDE_PLATFORM {
                            claude_quota = claude::exhausted_error(&message["error"]);
                        }
                    },
                ))
                .map(|_| ())
                .map_err(|err| {
                    eprintln!("[{engine}] prompt failed session={linger_id} {err}");
                    if rt.turn_is(&linger_id, turn) {
                        rt.append_notice(&linger_id, &format!("（{label} 出错：{err}）"));
                    }
                });
            if let Some(profile) = rt.kiro_profile().filter(|_| quota_rejected && rt.turn_is(&linger_id, turn)) {
                rt.with_store(|store| {
                    let workspace = store.session_workspace(&linger_id).unwrap_or_default();
                    let model = store.read(|data| data.sessions.sessions.iter().find(|row| row.id == linger_id)
                        .and_then(|row| row.extra.get("preferredModel")).and_then(Value::as_str)
                        .unwrap_or("").to_owned());
                    if wf_dispatch.is_none() && crate::workflows::runtime::user_dispatch(store, &linger_id).is_none() {
                        let _ = managed::after_quota_rejection(store, Client::Kiro, profile, &workspace, &model);
                    }
                });
            }
            let wf_failed = ran.is_err();
            let claude_update_quota = {
                let mut inner = rt.inner.lock().expect("claude lock");
                if inner.turns.get(&linger_id) == Some(&turn) {
                    inner.claude_rate_limits.remove(&linger_id)
                } else { None }
            };
            if rt.abandon_prompt_if_replaced(&linger_id, turn, &acp_for_cancel) {
                return;
            }
            rt.settle_process(&linger_id);
            rt.flush_text(&linger_id);
            // Resolve a reused MCP wait while this turn still owns the prompt.
            let wf_dispatch = rt.with_store(|store| crate::workflows::runtime::user_dispatch(store, &linger_id))
                .flatten().or(wf_dispatch);
            if !rt.turn_is(&linger_id, turn) { return; }
            rt.end_prompt(&linger_id);
            wait_bg.end_replying(&linger_id);
            rt.flush_phone(&linger_id);
            let failure = if wf_failed && quota_rejected && rt.spec.engine == KIRO_PLATFORM {
                Some(crate::workflows::adapter::DeliveryFailure::QuotaExhausted {
                    account_id: None,
                    reason: "monthly_limit_reached".into(),
                    reset_at_ms: None,
                })
            } else if rt.spec.engine == CLAUDE_PLATFORM {
                let signal = match (claude_quota, claude_update_quota) {
                    (Some((reason, rpc)), Some((_, update))) => Some((reason, rpc.max(update))),
                    (rpc, update) => rpc.or(update),
                };
                signal.map(|(reason, reset_at_ms)| {
                    crate::workflows::adapter::DeliveryFailure::QuotaExhausted {
                        account_id: None,
                        reason,
                        reset_at_ms,
                    }
                })
            } else {
                None
            };
            crate::workflows::runtime::native_latest_with_failure(
                &linger_id, wf_dispatch.as_deref(),
                if wf_failed { crate::workflows::adapter::EvidenceKind::TransportFailed }
                else { crate::workflows::adapter::EvidenceKind::AcpTurnSettled },
                failure.filter(|_| wf_dispatch.is_some() && rt.turn_is(&linger_id, turn)),
            );
            crate::bridge::request_state_push();
        })
    {
        runtime.abandon_turn(session_id, turn);
        wait.end_replying(session_id);
        return Err(error.to_string());
    }
    Ok(Value::Bool(true))
}

/// 停一条 ACP 会话：取消这一轮，撤掉它的等待。
pub fn stop_session(
    runtime: &Arc<AcpCli>,
    wait: &WaitState,
    session_id: &str,
) -> Result<Value, String> {
    if runtime.spec.engine == kiro_ide::PLATFORM && runtime.kiro_ide.is_none() {
        return runtime.with_store(|store| {
            let bound = runtime_for_session(&KIRO_IDE_SPEC, store, session_id)?;
            bound.attach_wait(wait);
            if wait.busy_session_ids().iter().any(|id| id == session_id) && bound.mapped_acp(session_id).is_none() {
                bound.bind_for_send(store, session_id)?;
            }
            stop_session(&bound, wait, session_id)
        }).ok_or_else(|| "Kiro IDE 原会话的运行连接已断开，停止结果待核对".to_string())?;
    }
    runtime.attach_wait(wait);
    runtime.cancel(session_id)?;
    wait.abort_session_waits(session_id);
    Ok(json!({ "ok": true, "engine": runtime.spec.engine }))
}

/// 每条最后仍是用户消息、且没有等待的 ACP 会话，在原会话里续跑。所有 ACP 引擎都算。
pub fn resume_trailing_user_turn(store: &Store, wait: &WaitState) {
    // An IDE turn can outlive the TCP connection. A local trailing user row
    // cannot tell whether it reached the original native session.
    for spec in specs().iter().filter(|spec| spec.engine != kiro_ide::PLATFORM) {
        for turn in trailing_user_turns(spec, store) {
            match runtime_for_session(spec, store, &turn.0) {
                Ok(runtime) => resume_trailing_turn(&runtime, store, wait, turn),
                Err(error) => eprintln!("[{}] resume account unavailable session={} {error}", spec.engine, turn.0),
            }
        }
    }
}

#[cfg(test)]
fn resume_trailing_user_turn_for(runtime: &Arc<AcpCli>, store: &Store, wait: &WaitState) {
    for turn in trailing_user_turns(runtime.spec, store) {
        resume_trailing_turn(runtime, store, wait, turn);
    }
}

fn trailing_user_turns(spec: &AcpEngineSpec, store: &Store) -> Vec<(String, String, String, Vec<Value>)> {
    store.read(|data| {
        let mut turns = Vec::new();
        for session in &data.sessions.sessions {
            if !spec.owns(&session.id) {
                continue;
            }
            let Some(last) = session.messages.last() else {
                continue;
            };
            if last.role != "user" || crate::workflows::runtime::managed_message(last) {
                continue;
            }
            let (text, images) = crate::wait::split_embedded_images(&last.body);
            if text.trim().is_empty() && images.is_empty() {
                continue;
            }
            turns.push((session.id.clone(), last.id.clone(), text, images));
        }
        turns
    })
}

fn resume_trailing_turn(
    runtime: &Arc<AcpCli>, store: &Store, wait: &WaitState,
    (session_id, message_id, text, images): (String, String, String, Vec<Value>),
) {
    if !resume_retry_pending(runtime, store, wait, &session_id, &message_id) {
        return;
    }
    // An actual restored wait wins over the stale replying marker.
    wait.end_replying_quietly(&session_id);
    match submit_internal(runtime, store, wait, &session_id, text.clone(), images.clone(), Some(&message_id)) {
        Ok(Value::Bool(false)) => {
            schedule_resume_retry(runtime, wait, session_id, message_id, text, images);
        }
        Err(error) => eprintln!("[{}] resume trailing user failed session={session_id} {error}", runtime.spec.engine),
        _ => {}
    }
}

fn resume_retry_pending(runtime: &AcpCli, store: &Store, wait: &WaitState, session_id: &str, message_id: &str) -> bool {
    !runtime.is_generating(session_id)
        && wait.pending_request_ids(session_id).is_empty()
        && !wait.blocks_new_wait(session_id)
        && !wait.should_suppress_background_resume(session_id, crate::store::now_ms())
        && store.read(|data| data.sessions.sessions.iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.messages.last())
            .is_some_and(|last| last.id == message_id && last.role == "user"))
}

/// A boot-time transport/turn hold is temporary. Keep the original persisted
/// turn pending, and stop as soon as another send, wait, or explicit stop wins.
fn schedule_resume_retry(
    runtime: &Arc<AcpCli>, wait: &WaitState, session_id: String,
    message_id: String, text: String, images: Vec<Value>,
) {
    if runtime.with_store(|_| ()).is_none() {
        eprintln!("[{}] resume deferred without store session={session_id}", runtime.spec.engine);
        return;
    }
    let runtime = Arc::clone(runtime);
    let wait = wait.clone();
    let _ = thread::Builder::new().name(format!("linger-{}-resume", runtime.spec.engine)).spawn(move || {
        loop {
            thread::sleep(Duration::from_millis(500));
            let result = runtime.with_store(|store| {
                if !resume_retry_pending(&runtime, store, &wait, &session_id, &message_id) { return None; }
                Some(submit_internal(&runtime, store, &wait, &session_id, text.clone(), images.clone(), Some(&message_id)))
            });
            match result {
                Some(Some(Ok(Value::Bool(false)))) => continue,
                Some(Some(Err(error))) => eprintln!("[{}] resume retry failed session={session_id} {error}", runtime.spec.engine),
                _ => {}
            }
            break;
        }
    });
}

#[derive(Clone, Default)]
struct ClaudeCatalog {
    modes: Vec<Value>,
    models: Vec<Value>,
    effort_config_id: Option<String>,
    current_model: Option<String>,
    current_mode: Option<String>,
    current_effort: Option<String>,
}

fn claude_bridge_script_path() -> Option<String> {
    if let Some(path)=std::env::var_os("LINGER_WORKFLOW_BRIDGE_SCRIPT").map(std::path::PathBuf::from).filter(|p|p.is_file()){return Some(path.to_string_lossy().into());}
    let name = "linger_mcp_bridge.js";
    let mut candidates = Vec::new();
    if let Some(root) = std::env::var_os("APPDATA") {
        candidates.push(std::path::PathBuf::from(root).join("com.linger.app").join(name));
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        candidates.push(
            std::path::PathBuf::from(&home)
                .join("Library")
                .join("Application Support")
                .join("com.linger.app")
                .join(name),
        );
    }
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .map(|path| path.to_string_lossy().to_string())
}

fn linger_mcp_servers(spec: &AcpEngineSpec, bind_id: &str) -> Vec<Value> {
    let Some(script) = claude_bridge_script_path() else {
        return Vec::new();
    };
    vec![json!({
        "name": "linger",
        "command": "node",
        "args": [script],
        "env": [
            { "name": "LINGER_CLIENT_ENGINE", "value": spec.engine },
            { "name": "LINGER_BIND_ID", "value": bind_id }
        ]
    })]
}

fn option_rows(row: &Value) -> Vec<Value> {
    row.get("options")
        .and_then(Value::as_array)
        .map(|options| {
            options
                .iter()
                .filter_map(|opt| {
                    let id = opt
                        .get("value")
                        .or_else(|| opt.get("id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())?;
                    let name = opt
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .unwrap_or(id);
                    Some(json!({ "id": id, "name": name }))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn catalog_from_acp(spec: &AcpEngineSpec, result: &Value) -> ClaudeCatalog {
    let modes = result
        .pointer("/modes/availableModes")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let id = row
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())?;
                    let name = row
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .unwrap_or(id);
                    Some(json!({ "id": id, "name": name }))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut models = Vec::new();
    let mut effort_config_id = None;
    let mut efforts = Vec::new();
    let mut current_effort = None;
    let mut model_params = Vec::new();
    let mut effort_heading = None;
    if let Some(rows) = result.get("configOptions").and_then(Value::as_array) {
        for row in rows {
            let id = row.get("id").and_then(Value::as_str).unwrap_or("").trim();
            let category = row.get("category").and_then(Value::as_str).unwrap_or("");
            let key = id.to_ascii_lowercase();
            if key == "model" || category == "model" {
                let parsed = option_rows(row);
                if !parsed.is_empty() {
                    models = parsed;
                }
            } else if effort_config_id.is_none()
                && !id.is_empty()
                && (key.contains("effort") || key.contains("reasoning") || category == "effort")
            {
                effort_config_id = Some(id.to_string());
                effort_heading = row["name"].as_str().map(str::to_owned);
                current_effort = row.get("currentValue").and_then(Value::as_str).map(str::to_owned);
                efforts = option_rows(row).into_iter().map(|option| json!({
                    "id":option["id"],"label":option["name"],"default":option["id"].as_str() == current_effort.as_deref()
                })).collect();
            } else if category == "model_config" && row["type"] == "select" {
                let values = option_rows(row).into_iter().map(|option| json!({
                    "value":option["id"],"label":option["name"],"default":option["id"] == row["currentValue"]
                })).collect::<Vec<_>>();
                if !values.is_empty() {
                    model_params.push(json!({"id":id,"name":row["name"].as_str().unwrap_or(id),
                        "tooltip":row["description"],"values":values}));
                }
            }
        }
    }
    if models.is_empty() {
        // kiro-cli：`models: { currentModelId, availableModels: [{ modelId, name }] }`。
        if let Some(rows) = result.pointer("/models/availableModels").and_then(Value::as_array) {
            models = rows
                .iter()
                .filter_map(|row| {
                    let id = row
                        .get("modelId")
                        .or_else(|| row.get("id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())?;
                    let name = row
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .unwrap_or(id);
                    Some(json!({ "id": id, "name": name }))
                })
                .collect();
        }
    }
    let current_model = result.pointer("/models/currentModelId").and_then(Value::as_str).map(str::to_owned).or_else(|| {
        result["configOptions"].as_array()?.iter().find(|row| row["id"] == "model" || row["category"] == "model")?["currentValue"].as_str().map(str::to_owned)
    });
    for model in &mut models {
        if model["id"].as_str() == current_model.as_deref() {
            if !efforts.is_empty() { model["efforts"] = json!(efforts); }
            if let Some(name) = &effort_heading { model["effortHeading"] = json!(name); }
            if !model_params.is_empty() { model["params"] = json!(model_params); }
        }
    }
    ClaudeCatalog {
        modes: if spec.modes_selectable { modes } else { Vec::new() },
        models,
        effort_config_id,
        current_mode: result.pointer("/modes/currentModeId").and_then(Value::as_str).map(str::to_owned),
        current_effort,
        current_model,
    }
}

fn write_catalog_fields(
    spec: &AcpEngineSpec,
    extra: &mut serde_json::Map<String, Value>,
    catalog: &ClaudeCatalog,
) {
    if !catalog.modes.is_empty() {
        extra.insert(spec.modes_key(), json!(catalog.modes));
    }
    if !catalog.models.is_empty() {
        extra.insert(spec.models_key(), json!(catalog.models));
    }
    if extra.get("preferredModel").and_then(Value::as_str).map_or(true, |s| s.is_empty()) {
        if let Some(model)=catalog.current_model.as_deref() { extra.insert("preferredModel".into(),json!(model)); }
    }
    if extra.get("preferredEffort").and_then(Value::as_str).map_or(true, |s| s.is_empty()) {
        if let Some(effort)=catalog.current_effort.as_deref() { extra.insert("preferredEffort".into(),json!(effort)); }
    }
    if let Some(id) = catalog.effort_config_id.as_deref() {
        extra.insert(spec.effort_key(), json!(id));
    }
}

fn store_catalog(spec: &AcpEngineSpec, store: &Store, linger_id: &str, catalog: &ClaudeCatalog) {
    if catalog.modes.is_empty() && catalog.models.is_empty() && catalog.effort_config_id.is_none() {
        return;
    }
    let _ = store.mutate_sessions(|sessions| {
        if let Some(session) = sessions.sessions.iter_mut().find(|item| item.id == linger_id) {
            write_catalog_fields(spec, &mut session.extra, catalog);
        }
    });
}

fn linger_bind_id(store: &Store, linger_id: &str) -> String {
    let existing = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == linger_id)
            .and_then(|session| session.extra.get("lingerBindId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
    });
    if let Some(existing) = existing {
        return existing;
    }
    let minted = crate::store::gen_id("bind");
    let _ = store.mutate_sessions(|sessions| {
        if let Some(session) = sessions.sessions.iter_mut().find(|item| item.id == linger_id) {
            session
                .extra
                .insert("lingerBindId".into(), json!(minted));
        }
    });
    minted
}

fn saved_choices(
    spec: &AcpEngineSpec,
    store: &Store,
    session_id: &str,
) -> (String, String, String, bool, bool) {
    let modes_key = spec.modes_key();
    let models_key = spec.models_key();
    store.read(|data| {
        let session = data
            .sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id);
        let text = |key: &str| {
            session
                .and_then(|session| session.extra.get(key))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let mode = text("preferredMode");
        let model = text("preferredModel");
        let effort = text("preferredEffort");
        let mode_known = session
            .and_then(|session| session.extra.get(&modes_key))
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row.get("id").and_then(Value::as_str).is_some_and(|id| id == mode)
                })
            });
        let model_known = session
            .and_then(|session| session.extra.get(&models_key))
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| {
                    row.get("id").and_then(Value::as_str).is_some_and(|id| id == model)
                })
            });
        (mode, model, effort, mode_known, model_known)
    })
}

fn apply_saved_choices(runtime: &Arc<AcpCli>, store: &Store, session_id: &str, acp: &str) -> Result<(), String> {
    let spec = runtime.spec;
    let (mode, model, effort, mode_known, model_known) = saved_choices(spec, store, session_id);
    let timeout = Some(Duration::from_secs(3));
    if mode_known && !mode.is_empty() {
        runtime.rpc_wait(
            "session/set_mode",
            json!({ "sessionId": acp, "modeId": mode }),
            timeout,
        )?;
    }
    if model_known && !model.is_empty() {
        let effort_id = effort_config_id(spec, store, session_id);
        set_bound_model(runtime, acp, &model, &effort, effort_id.as_deref())?;
        runtime.sync_catalog(store, session_id);
    }
    Ok(())
}

/// 这条会话目录里记下的档位配置 id。
pub fn effort_config_id(spec: &AcpEngineSpec, store: &Store, session_id: &str) -> Option<String> {
    let key = spec.effort_key();
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.extra.get(&key))
            .and_then(Value::as_str)
            .map(str::to_string)
    })
}

/// 这条会话目录里的模型列表（没有时从同引擎其他会话回退）。
pub fn catalog_models(spec: &AcpEngineSpec, store: &Store, session_id: &str) -> Value {
    let key = spec.models_key();
    let own = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.extra.get(&key))
            .cloned()
            .filter(|value| value.is_array() && !value.as_array().map_or(true, |a| a.is_empty()))
    });
    if let Some(models) = own {
        return models;
    }
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|session| {
                spec.owns(&session.id)
                    || session.extra.get("platform").and_then(Value::as_str) == Some(spec.engine)
            })
            .find_map(|session| session.extra.get(&key))
            .cloned()
            .filter(|value| value.is_array())
            .unwrap_or_else(|| json!([]))
    })
}

pub fn catalog_contains_mode(
    spec: &AcpEngineSpec,
    store: &Store,
    session_id: &str,
    mode: &str,
) -> bool {
    let mode = mode.trim();
    if mode.is_empty() {
        return false;
    }
    let key = spec.modes_key();
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.extra.get(&key))
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row.get("id").and_then(Value::as_str) == Some(mode))
            })
    })
}

pub fn catalog_contains_model(
    spec: &AcpEngineSpec,
    store: &Store,
    session_id: &str,
    model: &str,
) -> bool {
    let model = model.trim();
    if model.is_empty() {
        return false;
    }
    let key = spec.models_key();
    store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .and_then(|session| session.extra.get(&key))
            .and_then(Value::as_array)
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row.get("id").and_then(Value::as_str) == Some(model))
            })
    })
}

pub fn set_bound_mode(runtime: &Arc<AcpCli>, acp: &str, mode: &str) -> Result<(), String> {
    runtime
        .rpc(
            "session/set_mode",
            json!({ "sessionId": acp, "modeId": mode }),
        )
        .map(|_| ())
}

/// 换模型的 RPC，按引擎走：Claude 是 config option，kiro-cli 是 `session/set_model`。
fn model_rpc_call(spec: &AcpEngineSpec, acp: &str, model: &str) -> (&'static str, Value) {
    match spec.model_rpc {
        AcpModelRpc::ConfigOption => (
            "session/set_config_option",
            json!({ "sessionId": acp, "configId": "model", "value": model }),
        ),
        AcpModelRpc::SetModel => (
            "session/set_model",
            json!({ "sessionId": acp, "modelId": model }),
        ),
    }
}

pub fn set_bound_model(
    runtime: &Arc<AcpCli>,
    acp: &str,
    model: &str,
    effort: &str,
    effort_config_id: Option<&str>,
) -> Result<(), String> {
    let (method, params) = model_rpc_call(runtime.spec, acp, model);
    let response = runtime.rpc(method, params)?;
    let fresh = runtime.note_config_catalog(acp, &response);
    if effort.is_empty() {
        return Ok(());
    }
    let Some(effort_config_id) = fresh.as_ref().map(|catalog| catalog.effort_config_id.as_deref()).unwrap_or(effort_config_id).filter(|id| !id.is_empty()) else {
        return Err("此模型未提供可切换的推理档位".into());
    };
    let response = runtime.rpc(
            "session/set_config_option",
            json!({ "sessionId": acp, "configId": effort_config_id, "value": effort }),
        )?;
    if response["configOptions"].is_array() && !response["configOptions"].as_array().unwrap().iter()
        .any(|option| option["id"] == effort_config_id && option["currentValue"] == effort) {
        return Err("客户端未确认所选推理档位".into());
    }
    runtime.note_config_catalog(acp, &response);
    Ok(())
}

pub(crate) fn configure_workflow_model(
    runtime: &Arc<AcpCli>,
    store: &Store,
    session_id: &str,
    acp: &str,
    model: &str,
    effort: &str,
    params: &[crate::autochat::ModelParam],
) -> Result<(), String> {
    let effort_id = effort_config_id(runtime.spec, store, session_id);
    set_bound_model(runtime, acp, model, effort, effort_id.as_deref())?;
    if !params.is_empty() {
        let catalog = runtime.inner.lock().map_err(|e| e.to_string())?
            .catalogs.get(session_id).map(|catalog| catalog.models.clone())
            .ok_or("当前模型目录不可用")?;
        validate_model_params(&catalog, model, params)?;
        apply_bound_model_params(runtime, acp, params)?;
    }
    store.mutate_sessions(|data| {
        if let Some(session) = data.sessions.iter_mut().find(|row| row.id == session_id) {
            session.extra.insert("preferredModel".into(), json!(model));
            session.extra.insert("preferredEffort".into(), json!(effort));
            session.extra.insert("preferredModelParams".into(), json!(params));
        }
    })?;
    runtime.sync_catalog(store, session_id);
    Ok(())
}

pub fn set_session_params(runtime: &Arc<AcpCli>, store: &Store, session_id: &str, params: &Value) -> Result<(), String> {
    let rows = params.as_array().ok_or("模型参数格式无效")?;
    if rows.is_empty() { return Ok(()); }
    let (model, catalog) = store.read(|data| {
        let session = data.sessions.sessions.iter().find(|row| row.id == session_id).ok_or("会话不存在")?;
        Ok::<_, String>((session.extra.get("preferredModel").and_then(Value::as_str).unwrap_or("").to_owned(),
            session.extra.get(&runtime.spec.models_key()).cloned().unwrap_or(json!([]))))
    })?;
    let params = rows.iter().map(|row| {
        let id = row["id"].as_str().ok_or("缺少模型参数标识")?;
        let value = row["value"].as_str().ok_or("模型参数值无效")?;
        Ok::<_, String>(crate::autochat::ModelParam { id: id.into(), value: value.into() })
    }).collect::<Result<Vec<_>, _>>()?;
    validate_model_params(catalog.as_array().map(Vec::as_slice).unwrap_or_default(), &model, &params)?;
    if let Some(acp) = runtime.bound_acp(session_id) {
        apply_bound_model_params(runtime, &acp, &params)?;
        runtime.sync_catalog(store, session_id);
    }
    store.mutate_sessions(|data| {
        if let Some(session) = data.sessions.iter_mut().find(|row| row.id == session_id) {
            session.extra.insert("preferredModelParams".into(),json!(params));
        }
    })?;
    Ok(())
}

/// Accept only IDs and values advertised by the exact model.
fn validate_model_params(catalog: &[Value], model: &str, params: &[crate::autochat::ModelParam]) -> Result<(), String> {
    let model = catalog.iter().find(|row| row["id"] == model).ok_or("当前模型目录不可用")?;
    for param in params {
        let id = param.id.as_str();
        let value = param.value.as_str();
        let allowed = model["params"].as_array().and_then(|defs| defs.iter().find(|def| def["id"] == id))
            .and_then(|def| def["values"].as_array()).is_some_and(|values| values.iter().any(|option| option["value"] == value));
        if !allowed { return Err(format!("当前模型不支持参数 {id}={value}")); }
    }
    Ok(())
}

fn apply_bound_model_params(runtime: &Arc<AcpCli>, acp: &str, params: &[crate::autochat::ModelParam]) -> Result<(), String> {
    for param in params {
        let id = param.id.as_str();
        let value = param.value.as_str();
        let response = runtime.rpc("session/set_config_option",json!({"sessionId":acp,"configId":id,"value":value}))?;
        let applied = response["configOptions"].as_array().and_then(|options| options.iter().find(|option| option["id"] == id))
            .is_some_and(|option| option["currentValue"] == value);
        if !applied { return Err(format!("客户端未确认模型参数 {id}")); }
        runtime.note_config_catalog(acp, &response);
    }
    Ok(())
}

pub fn compose_models(spec: &'static AcpEngineSpec, store: &Store) -> Value {
    if spec.engine == kiro_ide::PLATFORM {
        return json!({"ok":true,"engine":spec.engine,"models":[],"modes":[]});
    }
    if spec.engine == KIRO_PLATFORM && managed::active_profile(store, Client::Kiro).is_ok_and(|profile| profile.is_none()) {
        return super::kiro_cli_data::models().unwrap_or_else(|error| json!({"ok":false,"engine":"kiro","models":[],"error":error}));
    }
    runtime_for_new_session(spec, store)
        .and_then(|runtime| runtime.workflow_catalog(&std::env::temp_dir().to_string_lossy()))
        .unwrap_or_else(|error| json!({"ok":false,"engine":spec.engine,"models":[],"modes":[],"error":error}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kiro_ide_restores_original_target_and_scopes_replies_and_stop() {
        use std::net::TcpListener;

        const NATIVE: &str = "sess_8ad261f8-3bdd-4f9d-8cfc-4e86e14f606f";
        const OTHER: &str = "sess_00000000-0000-4000-a000-000000000000";
        let fixture = tempfile::tempdir().unwrap();
        let cwd = dunce::canonicalize(fixture.path()).unwrap();
        let cwd = cwd.to_str().unwrap();
        let switched = Arc::new(AtomicBool::new(false));
        let connect = |store: Arc<Store>, wait: &WaitState| {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (mut server, _) = listener.accept().unwrap();
            server.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
            let agent_cwd = cwd.to_owned();
            let switched = switched.clone();
            let (events, observed) = mpsc::channel();
            let agent = thread::spawn(move || {
                let reader = BufReader::new(server.try_clone().unwrap());
                let mut held = None;
                for line in reader.lines().map_while(Result::ok) {
                    let request: Value = serde_json::from_str(&line).unwrap();
                    let method = request["method"].as_str().unwrap();
                    let params = &request["params"];
                    let update = |session, text| json!({
                        "jsonrpc":"2.0", "method":"session/update",
                        "params":{"sessionId":session,"update":{
                            "sessionUpdate":"agent_message_chunk",
                            "content":{"type":"text","text":text}
                        }}
                    });
                    let result = match method {
                        "initialize" => json!({"agentCapabilities":{"loadSession":true,
                            "_meta":{"kiro":{"strictSessionLoad":true}}}}),
                        "linger/kiro/identity" => json!({"identity":if switched.load(Ordering::SeqCst) {
                            "b".repeat(64)
                        } else {
                            "a".repeat(64)
                        }}),
                        "session/new" => json!({"sessionId":NATIVE}),
                        "session/list" => json!({"sessions":[{"sessionId":OTHER,"cwd":agent_cwd},{"sessionId":NATIVE,"cwd":agent_cwd}]}),
                        "session/load" => {
                            assert_eq!(params["sessionId"], NATIVE);
                            assert_eq!(params["_meta"]["kiro"]["requireExisting"], true);
                            writeln!(server, "{}", update(NATIVE, "old history")).unwrap();
                            events.send("loaded").unwrap();
                            json!({})
                        }
                        "session/prompt" => {
                            assert_eq!(params["sessionId"], NATIVE);
                            if params["prompt"][0]["text"] == "stop this turn" {
                                held = Some(request["id"].clone());
                                events.send("prompt-pending").unwrap();
                                continue;
                            }
                            writeln!(server, "{}", update(OTHER, "another IDE session")).unwrap();
                            writeln!(server, "{}", update(NATIVE, "native reply")).unwrap();
                            json!({"stopReason":"end_turn"})
                        }
                        "session/cancel" => {
                            assert_eq!(params["sessionId"], NATIVE);
                            let id = held.take().expect("only the active original prompt is stopped");
                            writeln!(server, "{}", json!({"jsonrpc":"2.0","id":id,"result":{"stopReason":"cancelled"}})).unwrap();
                            events.send("stopped").unwrap();
                            continue;
                        }
                        _ => panic!("unexpected native request {method}"),
                    };
                    if writeln!(server, "{}", json!({"jsonrpc":"2.0","id":request["id"],"result":result})).is_err() {
                        break;
                    }
                }
            });
            let mut runtime = AcpCli::with_spec(&KIRO_IDE_SPEC);
            runtime.kiro_ide = Some(kiro_ide::Workspace::new(&store, cwd).unwrap());
            runtime.attach_test_store(store);
            runtime.attach_wait(wait);
            {
                let mut inner = runtime.inner.lock().unwrap();
                inner.ide_socket = Some(stream.try_clone().unwrap());
                inner.stdin = Some(Box::new(stream.try_clone().unwrap()));
            }
            let runtime = Arc::new(runtime);
            runtime.start_reader(BufReader::new(stream), 0).unwrap();
            (runtime, agent, observed)
        };
        let store_dir = fixture.path().join("store");
        let store = Arc::new(Store::load(store_dir.clone()));
        let wait = WaitState::default();
        let (rt, agent, _) = connect(store.clone(), &wait);
        let id = rt.create_session(cwd).unwrap();
        seed_session(&store, &rt, &id, cwd, NATIVE).unwrap();
        assert_eq!(spec_for_id(&id).unwrap().engine, "kiro-ide");
        assert!(!KIRO_SPEC.owns(&id));
        drop(rt);
        agent.join().unwrap();
        drop(store);

        let store = Arc::new(Store::load(store_dir));
        let (rt, agent, observed) = connect(store.clone(), &wait);
        switched.store(true, Ordering::SeqCst);
        assert!(submit(&rt, &store, &wait, &id, "wrong account".into(), vec![]).unwrap_err().contains("原账号"));
        switched.store(false, Ordering::SeqCst);
        assert_eq!(submit(&rt, &store, &wait, &id, "resume".into(), vec![]).unwrap(), true);
        assert_eq!(observed.recv_timeout(Duration::from_secs(3)).unwrap(), "loaded");
        let deadline = Instant::now() + Duration::from_secs(3);
        while (rt.is_generating(&id) || wait.is_replying(&id)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let transcript = store.read(|data| data.sessions.sessions.iter().find(|row| row.id == id).unwrap()
            .messages.iter().map(|message| message.body.clone()).collect::<Vec<_>>());
        assert_eq!(transcript, ["resume", "native reply"]);

        assert_eq!(submit(&rt, &store, &wait, &id, "stop this turn".into(), vec![]).unwrap(), true);
        assert_eq!(observed.recv_timeout(Duration::from_secs(3)).unwrap(), "prompt-pending");
        assert_eq!(stop_session(&rt, &wait, &id).unwrap()["engine"], "kiro-ide");
        assert_eq!(observed.recv_timeout(Duration::from_secs(3)).unwrap(), "stopped");
        drop(rt);
        agent.join().unwrap();
    }

    struct ManagedKiroFixture(PathBuf);
    impl ManagedKiroFixture {
        fn stop(&self) {
            let accounts: Vec<_> = {
                let mut slots = runtimes().lock().unwrap();
                let ids: Vec<_> = slots.kiro_accounts.iter().filter(|(_, runtime)| {
                    runtime.kiro_account.as_ref().is_some_and(|account| account.directory.starts_with(&self.0))
                }).map(|(id, _)| id.clone()).collect();
                ids.iter().filter_map(|id| slots.kiro_accounts.remove(id)).collect()
            };
            for runtime in accounts { runtime.on_agent_exit(); }
        }
    }
    impl Drop for ManagedKiroFixture {
        fn drop(&mut self) {
            self.stop();
            kiro_fixture_drivers().lock().unwrap().retain(|home, _| !home.starts_with(&self.0));
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn client_accounts_managed_kiro_cli_execution() {
        let dir = std::env::temp_dir().join(crate::store::gen_id("linger-kiro-account-test-"));
        std::fs::create_dir(&dir).unwrap();
        let fixture = ManagedKiroFixture(dunce::canonicalize(dir).unwrap());
        let driver = fixture.0.join("driver.cjs");
        std::fs::write(&driver, include_str!("../client_accounts/fixtures/acp-account.cjs")).unwrap();
        let [home_a, home_b] = ["a", "b"].map(|account| {
            let directory = fixture.0.join(account);
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join("account.txt"), account).unwrap();
            kiro_fixture_drivers().lock().unwrap().insert(directory.clone(), driver.clone());
            directory
        });
        let data = fixture.0.join("store");
        let project = fixture.0.join("project");
        std::fs::create_dir(&project).unwrap();
        let store = Arc::new(Store::load(data.clone()));
        let wait = WaitState::default();
        let request = |store: &Store, body, desktop| crate::client_accounts::handle(store, body, desktop);
        let list = |store: &Store| request(store, json!({"action":"list","clientId":"kiro"}), true).unwrap();
        let select = |store: &Store, id: &Value| request(store, json!({
            "action":"select","clientId":"kiro","id":id,"revision":list(store)["revision"],
        }), false);
        let register = |path: &Path| request(&store, json!({
            "action":"register","clientId":"kiro","path":path,"revision":list(&store)["revision"],
        }), true).unwrap();
        let a = register(&home_a)["accounts"][0]["id"].clone();
        let b = register(&home_b)["accounts"][1]["id"].clone();
        let create = |store: &Store| crate::commands::open_acp_session(&KIRO_SPEC, store, &wait,
            project.to_str().unwrap(), None, None, None).unwrap()["sessionId"].as_str().unwrap().to_owned();
        assert_eq!(select(&store, &a).unwrap()["activeId"], a);
        let old_id = create(&store);

        std::fs::write(home_b.join("account.txt"), "other").unwrap();
        let before = list(&store);
        assert!(select(&store, &b).unwrap_err().contains("身份"));
        assert_eq!(list(&store), before);
        std::fs::write(home_b.join("account.txt"), "b").unwrap();
        assert_eq!(select(&store, &b).unwrap()["activeId"], b);
        let new_id = create(&store);
        assert_eq!(managed::session_profile(&store, Client::Kiro, &old_id).unwrap().unwrap().id, a);
        assert_eq!(managed::session_profile(&store, Client::Kiro, &new_id).unwrap().unwrap().id, b);

        let send = |store: &Arc<Store>, id: &str, reply: &str| {
            let runtime = runtime_for_session(&KIRO_SPEC, store, id).unwrap();
            runtime.attach_test_store(store.clone());
            assert_eq!(submit(&runtime, store, &wait, id, "fixture prompt".into(), Vec::new()).unwrap(), true);
            let start = Instant::now();
            while runtime.is_generating(id) && start.elapsed() < Duration::from_secs(3) {
                thread::sleep(Duration::from_millis(20));
            }
            assert!(!runtime.is_generating(id));
            assert!(store.read(|data| data.sessions.sessions.iter().find(|row| row.id == id).unwrap()
                .messages.iter().any(|message| message.role == "assistant" && message.body == reply)));
        };
        send(&store, &new_id, "Reply from b");
        fixture.stop();
        drop(store);
        let reopened = Arc::new(Store::load(data));
        assert_eq!(list(&reopened)["activeId"], b);
        send(&reopened, &old_id, "Reply from a");
        let acp_a = old_id.strip_prefix(KIRO_SESSION_PREFIX).unwrap();
        let acp_b = new_id.strip_prefix(KIRO_SESSION_PREFIX).unwrap();
        let trace_a = std::fs::read_to_string(home_a.join("trace.jsonl")).unwrap();
        let trace_b = std::fs::read_to_string(home_b.join("trace.jsonl")).unwrap();
        assert!(trace_a.contains("session/load") && trace_a.contains(acp_a));
        assert!(trace_a.contains("session/prompt") && !trace_a.contains(acp_b));
        assert!(trace_b.contains("session/prompt") && trace_b.contains(acp_b));

        assert_eq!(select(&reopened, &a).unwrap()["activeId"], a);
        request(&reopened, json!({"clientId":"kiro","action":"auto","enabled":true,
            "revision":list(&reopened)["revision"]}), false).unwrap();
        let used = |home: &Path, value: Value| std::fs::write(home.join("usage.json"), value.to_string()).unwrap();
        used(&home_a, json!({"used":100,"rejection":"quota"}));
        used(&home_b, json!({"models":["different-model"]}));
        let choose = || crate::commands::open_acp_session(&KIRO_SPEC, &reopened, &wait,
            project.to_str().unwrap(), None, Some("kiro-test"), None);
        assert!(choose().unwrap_err().contains("备用账号"));
        assert_eq!(list(&reopened)["activeId"], a);
        used(&home_b, json!({"models":["different-model","kiro-test"]}));
        let created = choose().unwrap()["sessionId"].as_str().unwrap().to_owned();
        assert_eq!(list(&reopened)["activeId"], b);
        assert_eq!(managed::session_profile(&reopened, Client::Kiro, &created).unwrap().unwrap().id, b);
        assert_eq!(managed::session_profile(&reopened, Client::Kiro, &old_id).unwrap().unwrap().id, a);
    }

    #[test]
    fn native_cli_path_configuration_keeps_overrides_arguments_and_existing_entries(){
        let original=std::env::join_paths([std::path::PathBuf::from("/usr/local/bin"),std::path::PathBuf::from("/fixture/with spaces/工具")]).unwrap();
        let mut command=Command::new("/fixture/explicit cli");command.args(["arg with spaces","中文"]);command.env("PATH",&original);
        configure_cli_path(&mut command,true);
        assert_eq!(command.get_program(),std::ffi::OsStr::new("/fixture/explicit cli"));assert_eq!(command.get_args().collect::<Vec<_>>(),vec![std::ffi::OsStr::new("arg with spaces"),std::ffi::OsStr::new("中文")]);
        let path=command.get_envs().find(|(k,_)|*k=="PATH").and_then(|(_,v)|v).unwrap();let dirs=std::env::split_paths(path).collect::<Vec<_>>();assert_eq!(dirs[0],std::path::PathBuf::from("/usr/local/bin"));assert!(dirs.contains(&std::path::PathBuf::from("/opt/homebrew/bin")));assert_eq!(dirs.iter().filter(|p|**p==std::path::PathBuf::from("/usr/local/bin")).count(),1);assert!(dirs.contains(&std::path::PathBuf::from("/fixture/with spaces/工具")));
        let mut windows=Command::new("fixture.exe");windows.env("PATH",&original);configure_cli_path(&mut windows,false);assert_eq!(windows.get_envs().find(|(k,_)|*k=="PATH").and_then(|(_,v)|v),Some(original.as_os_str()));
    }

    #[test]
    fn claude_and_kiro_open_prompts_survive_three_hour_silent_execution() {
        for spec in specs() {
            let runtime = AcpCli::with_spec(spec);
            let wait = WaitState::default();
            runtime.attach_wait(&wait);
            let id = format!("{}long-task",spec.prefix);
            wait.start_replying_from_user(&id,&id);
            let since = wait.snapshot(Some(&id))["sessionRuntimeStatuses"][&id]["since"].as_i64().unwrap();
            assert!(runtime.begin_prompt(&id).is_some());
            assert!(wait.sweep_replying(since + 3*60*60_000).is_empty(), "{} must not expire while its real prompt is blocked",spec.engine);
            assert!(wait.is_replying(&id));
            runtime.end_prompt(&id);
            assert!(wait.sweep_replying(since + 3*60*60_000).iter().any(|(expired,_)|expired==&id));
        }
    }
    use crate::cursor_identity::looks_like_composer_id;
    use std::path::PathBuf;

    #[test]
    fn stop_disconnected_active_acp_preserves_turn_for_claude_and_kiro() {
        for spec in [&CLAUDE_SPEC, &KIRO_SPEC] {
            let runtime = AcpCli::with_spec(spec);
            let id = format!("{}fixture", spec.prefix);
            let turn = runtime.begin_prompt(&id).unwrap();
            runtime.inner.lock().unwrap().linger_of.insert("native-session".into(), id.clone());
            assert!(runtime.cancel(&id).is_err());
            assert!(runtime.is_generating(&id));
            assert!(runtime.turn_is(&id, turn));
        }
    }

    #[test]
    fn permission_decisions_wait_for_both_acp_clients_and_cancel_cleanly() {
        for spec in [&CLAUDE_SPEC,&KIRO_SPEC] {
            let runtime=AcpCli::with_spec(spec);
            runtime.inner.lock().unwrap().linger_of.insert("native-session".into(),format!("{}fixture",spec.prefix));
            runtime.on_client_request(&json!({"jsonrpc":"2.0","id":42,"method":"session/request_permission","params":{"sessionId":"native-session","toolCall":{"title":"Execute fixture"},"options":[{"optionId":"once","name":"Once","kind":"allow_once"}]}}));
            assert!(runtime.outgoing().is_empty(),"No automatic JSON-RPC approval");
            assert_eq!(runtime.decision_live()[format!("{}fixture",spec.prefix)]["pendingDecision"]["source"],spec.engine);
            runtime.cancel(&format!("{}fixture",spec.prefix)).unwrap();
            assert!(runtime.decision_live().as_object().unwrap().is_empty());
            let sent:Value=serde_json::from_str(&runtime.outgoing()[0]).unwrap();
            assert_eq!(sent["id"],42);assert_eq!(sent["result"]["outcome"]["outcome"],"cancelled");
        }
    }

    fn fake_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tools/grok-acp-fake.cjs")
    }

    fn temp_store(tag: &str) -> (Arc<AcpCli>, Arc<Store>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "linger-claude-{tag}-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::load(dir.clone()));
        let rt = Arc::new(AcpCli::new());
        rt.attach_test_store(Arc::clone(&store));
        (rt, store, dir)
    }

    #[test]
    fn claude_and_kiro_mirrors_survive_restart_and_keep_exit_state() {
        for spec in [&CLAUDE_SPEC, &KIRO_SPEC] {
            let (_, store, dir) = temp_store(&format!("{}-mirror-restart",spec.engine));
            let id = format!("{}mirror-fixture",spec.prefix);
            let alias = "mcp-991-1";
            for key in [&id, alias] {
                store.op_upsert_empty_session(key).unwrap();
                store.op_restamp_workspace(key,"C:/projects/mirror").unwrap();
            }
            store.mutate_sessions(|data|for row in &mut data.sessions {row.extra.insert("platform".into(),json!(spec.engine));}).unwrap();
            let rt = AcpCli::with_spec(spec);
            rt.attach_test_store(Arc::clone(&store));
            rt.inner.lock().unwrap().process.entry(id.clone()).or_default().apply(&Mapped::Tool {
                id:"read-file".into(),title:Some("read_file".into()),status:Some("in_progress".into()),file:None,
            },1000);
            rt.save_process(&id,2000,true);
            let key = format!("{}Process",spec.catalog_key);
            let rows = store.read(|data|data.sessions.sessions.iter().find(|s|s.id==id).unwrap().extra[&key].clone());
            assert!(!rows.as_array().unwrap().is_empty(),"both engines persist their real process");
            store.mutate_sessions(|data|data.sessions.iter_mut().find(|s|s.id==alias).unwrap().extra.insert(key.clone(),rows)).unwrap();
            assert_eq!(mirror_runtime_for_session(&store,alias).unwrap().spec.engine,spec.engine);
            assert!(mirror_runtime_for_session(&store,"mcp-unknown-1").is_none());
            let fresh = AcpCli::with_spec(spec);
            fresh.attach_test_store(Arc::clone(&store));
            let mirror = MirrorRuntime::new(Arc::new(crate::mirror::store::UnavailableBubbles));
            for sid in [id.as_str(),alias] {
                mirror.register_external_source(sid);mirror.subscribe(sid,"restart-check");
                fresh.replay_into(&mirror,sid);
                assert!(!mirror.snapshot(sid)["steps"].as_array().unwrap().is_empty(),"canonical and MCP keys replay saved steps");
            }
            rt.on_agent_exit();
            fresh.replay_into(&mirror,&id);
            assert!(mirror.snapshot(&id)["steps"].as_array().unwrap().iter().all(|step|step["status"]!="running" && step["status"]!="loading"));
            assert!(fresh.outgoing().is_empty(),"reading mirrors must not launch or prompt the CLI");
            drop(fresh);drop(rt);drop(store);let _=std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn compose_catalog_preserves_per_model_effort_and_fast_without_touching_user_sessions() {
        static SPEC: AcpEngineSpec = AcpEngineSpec {engine:"claude",maintenance:&CLAUDE_UPDATE,prefix:"claude-",label:"Claude",fake_env:"LINGER_COMPOSE_CATALOG_FIXTURE",
            bin_env:"LINGER_COMPOSE_UNUSED_BIN",launch:AcpLaunch::Npx("unused"),strip_env:&[],catalog_key:"claude",prepare:None,modes_selectable:true,model_rpc:AcpModelRpc::ConfigOption};
        std::env::set_var(SPEC.fake_env,PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tools/fixtures/acp-compose-options.cjs"));
        let rt=Arc::new(AcpCli::with_spec(&SPEC));
        let (_,store,dir)=temp_store("compose-native-options");
        let id=rt.create_session(dir.to_str().unwrap()).unwrap();
        let acp=rt.bound_acp(&id).unwrap();
        seed_session(&store,&rt,&id,dir.to_str().unwrap(),&acp).unwrap();
        let catalog=rt.workflow_catalog(dir.to_str().unwrap()).unwrap();
        assert_eq!(catalog["models"][0]["efforts"].as_array().unwrap().len(),6);
        assert_eq!(catalog["models"][0]["params"][0]["name"],"Fast mode");
        assert_eq!(catalog["models"][0]["params"][0]["values"][1],json!({"value":"off","label":"Off","default":true}));
        assert_eq!(catalog["models"][1]["efforts"].as_array().unwrap().len(),5);
        assert!(catalog["models"][1].get("params").is_none());
        assert!(catalog["models"][3].get("efforts").is_none());
        assert!(catalog["models"][3].get("params").is_none());
        assert_eq!(store.read(|data|data.sessions.sessions.len()),1,"metadata sessions never create sidebar rows");
        let count=rt.outgoing().len();assert_eq!(rt.workflow_catalog(".").unwrap(),catalog);assert_eq!(rt.outgoing().len(),count);
        set_bound_model(&rt,&acp,"default","high",Some("effort")).unwrap();rt.sync_catalog(&store,&id);
        set_session_params(&rt,&store,&id,&json!([{"id":"fast","value":"on"}])).unwrap();
        assert_eq!(store.read(|data|data.sessions.sessions.iter().find(|row|row.id==id).unwrap().extra["preferredModelParams"].clone()),json!([{"id":"fast","value":"on"}]));
        let count=rt.outgoing().len();assert!(set_session_params(&rt,&store,&id,&json!([{"id":"fast","value":"invented"}])).is_err());assert_eq!(rt.outgoing().len(),count);
        set_bound_model(&rt,&acp,"sonnet","high",Some("effort")).unwrap();rt.sync_catalog(&store,&id);
        store.mutate_sessions(|data|data.sessions.iter_mut().find(|row|row.id==id).unwrap().extra.insert("preferredModel".into(),json!("sonnet"))).unwrap();
        assert!(set_session_params(&rt,&store,&id,&json!([{"id":"fast","value":"on"}])).is_err());
        let params = [crate::autochat::ModelParam { id: "fast".into(), value: "on".into() }];
        let before = rt.outgoing().len();
        configure_workflow_model(&rt, &store, &id, &acp, "default", "high", &params).unwrap();
        apply_saved_choices(&rt, &store, &id, &acp).unwrap();
        assert_eq!(saved_choices(&SPEC, &store, &id).1, "default");
        let config_calls: Vec<_> = rt.outgoing()[before..].iter().filter_map(|line| {
            let value: Value = serde_json::from_str(line).ok()?;
            (value["method"] == "session/set_config_option").then(|| value["params"].clone())
        }).collect();
        assert!(config_calls.iter().any(|call| call["configId"] == "fast" && call["value"] == "on"));
        configure_workflow_model(&rt, &store, &id, &acp, "sonnet", "medium", &[]).unwrap();
        assert_eq!(store.read(|data|data.sessions.sessions.iter().find(|row|row.id==id).unwrap().extra["preferredModelParams"].clone()),json!([]));
        assert!(!rt.outgoing().iter().any(|line|line.contains("session/prompt")));
        drop(rt);drop(store);let _=std::fs::remove_dir_all(dir);
    }

    #[test]
    fn catalog_from_new_session_keeps_modes_and_models() {
        let value = json!({
            "modes": {
                "currentModeId": "plan",
                "availableModes": [
                    {"id": "default", "name": "Default"},
                    {"id": "plan", "name": "Plan"}
                ]
            },
            "configOptions": [
                {"id": "model", "currentValue":"opus", "options": [{"value": "opus", "name": "Opus"}]},
                {"id": "reasoning_effort", "currentValue":"high", "options": [{"value":"low","name":"Low"},{"value":"high","name":"High"}]}
            ]
        });
        let catalog = catalog_from_acp(&CLAUDE_SPEC, &value);
        assert_eq!(catalog.modes.len(), 2);
        assert_eq!(catalog.models[0]["id"], "opus");
        assert_eq!(catalog.current_model.as_deref(), Some("opus"));
        assert_eq!(catalog.current_mode.as_deref(), Some("plan"));
        assert_eq!(catalog.current_effort.as_deref(), Some("high"));
        assert_eq!(catalog.models[0]["efforts"][1], json!({"id":"high","label":"High","default":true}));
        assert_eq!(catalog.effort_config_id.as_deref(), Some("reasoning_effort"));
        assert!(catalog_from_acp(&CLAUDE_SPEC, &json!({})).modes.is_empty());
    }

    #[test]
    fn kiro_catalog_reads_available_models_and_skips_agent_modes() {
        // 实机 kiro-cli 2.32 `session/new` 的形状：modes 列的是 agent，models 在 availableModels。
        let value = json!({
            "sessionId": "b2841c53-eff1-48e9-bd65-25b4cc900a74",
            "modes": {
                "currentModeId": "kiro_default",
                "availableModes": [{ "id": "kiro_default", "name": "kiro_default" }]
            },
            "models": {
                "currentModelId": "auto",
                "availableModels": [
                    { "modelId": "auto", "name": "auto" },
                    { "modelId": "claude-sonnet-4.5", "name": "claude-sonnet-4.5" }
                ]
            }
        });
        let catalog = catalog_from_acp(&KIRO_SPEC, &value);
        assert!(catalog.modes.is_empty(), "kiro 的 agent 不能当模式切");
        assert_eq!(catalog.models.len(), 2);
        assert_eq!(catalog.models[1]["id"], "claude-sonnet-4.5");
        let (method, params) = model_rpc_call(&KIRO_SPEC, "acp-1", "auto");
        assert_eq!(method, "session/set_model");
        assert_eq!(params["modelId"], "auto");
        let (method, params) = model_rpc_call(&CLAUDE_SPEC, "acp-1", "opus");
        assert_eq!(method, "session/set_config_option");
        assert_eq!(params["configId"], "model");
    }

    #[test]
    fn fake_agent_create_and_prompt_does_not_look_like_cursor() {
        std::env::set_var("LINGER_CLAUDE_ACP_FAKE", fake_path());
        let rt = Arc::new(AcpCli::new());
        let linger_id = rt.create_session(".").expect("session/new");
        assert!(is_claude_id(&linger_id), "{linger_id}");
        assert!(!crate::platforms::is_grok_id(&linger_id));
        assert!(!crate::platforms::is_grok_bot_id(&linger_id));
        assert!(!looks_like_composer_id(&linger_id), "{linger_id}");
        let acp = linger_id.strip_prefix(CLAUDE_SESSION_PREFIX).unwrap();
        let blocks = crate::platforms::grok::prompt_blocks("hi README", &[]).unwrap();
        let result = rt
            .rpc_wait(
                "session/prompt",
                json!({ "sessionId": acp, "prompt": blocks }),
                Some(Duration::from_secs(10)),
            )
            .expect("prompt");
        assert_eq!(result["stopReason"], "end_turn");
        rt.cancel(&linger_id).expect("cancel");
        let cancel = rt
            .outgoing()
            .into_iter()
            .find(|line| line.contains("session/cancel"))
            .expect("cancel recorded");
        let value: Value = serde_json::from_str(&cancel).unwrap();
        assert!(value.get("id").is_none(), "session/cancel 不能带 id: {cancel}");
    }

    #[test]
    fn independent_prompt_admission_does_not_borrow_another_sessions_busy_state() {
        for spec in [&CLAUDE_SPEC, &KIRO_SPEC] {
            let rt = AcpCli::with_spec(spec);
            let source = format!("{}source", spec.prefix);
            let target = format!("{}target", spec.prefix);
            let source_turn = rt.begin_prompt(&source).unwrap();
            let target_turn = rt.begin_prompt(&target).expect("another session is independent");
            assert!(rt.begin_prompt(&source).is_none());
            assert!(rt.begin_prompt(&target).is_none());
            rt.abandon_turn(&target, target_turn);
            assert!(rt.is_generating(&source));
            assert!(!rt.is_generating(&target));
            assert!(rt.begin_prompt(&target).is_some());
            rt.abandon_turn(&source, source_turn);
            assert!(rt.is_generating(&target));
        }
    }

    #[test]
    fn replaced_prompt_turn_sends_cancel_and_stays_off_the_old_turn() {
        let rt = AcpCli::new();
        let id = "claude-replaced-turn";
        let turn = rt.begin_prompt(id).expect("turn");
        assert!(!rt.abandon_prompt_if_replaced(id, turn, "acp-1"));
        assert!(rt
            .outgoing()
            .iter()
            .all(|line| !line.contains("session/cancel")));
        rt.invalidate_turn(id);
        assert!(rt.is_generating(id));
        assert!(rt.abandon_prompt_if_replaced(id, turn, "acp-1"));
        assert!(rt
            .outgoing()
            .iter()
            .all(|line| !line.contains("session/cancel")));
        rt.end_prompt(id);
        assert!(rt.abandon_prompt_if_replaced(id, turn, "acp-1"));
        let cancel = rt
            .outgoing()
            .into_iter()
            .find(|line| line.contains("session/cancel"))
            .expect("cancel");
        let value: Value = serde_json::from_str(&cancel).unwrap();
        assert!(value.get("id").is_none(), "{cancel}");
        assert_eq!(value["params"]["sessionId"], "acp-1");
    }

    #[test]
    fn submit_replies_on_the_fake_agent() {
        std::env::set_var("LINGER_CLAUDE_ACP_FAKE", fake_path());
        let (rt, store, dir) = temp_store("submit");
        let linger_id = rt.create_session(".").expect("new");
        seed_session(
            &store,
            &rt,
            &linger_id,
            r"C:/proj",
            linger_id.strip_prefix("claude-").unwrap(),
        )
            .unwrap();
        let wait = WaitState::default();
        let sent = submit(&rt, &store, &wait, &linger_id, "hi".into(), Vec::new()).unwrap();
        assert_eq!(sent, Value::Bool(true));
        let mut count = 0;
        for _ in 0..40 {
            count = store.read(|data| {
                data.sessions
                    .sessions
                    .iter()
                    .find(|session| session.id == linger_id)
                    .map(|session| {
                        session
                            .messages
                            .iter()
                            .filter(|message| message.role == "assistant" && message.body.contains("pong"))
                            .count()
                    })
                    .unwrap_or(0)
            });
            if count >= 1 {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(count, 1, "假 ACP 的 pong 要落成一条助手气泡");
        rt.cancel(&linger_id).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spec_registry_routes_claude_and_rejects_unknown() {
        assert_eq!(spec_for_engine("claude").map(|s| s.prefix), Some("claude-"));
        assert_eq!(spec_for_engine(" claude ").map(|s| s.engine), Some("claude"));
        assert!(spec_for_engine("nope").is_none());
        assert!(spec_for_engine("").is_none());
        assert_eq!(
            spec_for_id("claude-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").map(|s| s.engine),
            Some("claude")
        );
        assert!(spec_for_id("grok-aaaaaaaa").is_none());
        assert!(spec_for_id("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee").is_none());
        assert_eq!(spec_for_session("mcp-1", Some("claude")).map(|s| s.engine), Some("claude"));
        assert!(spec_for_session("mcp-1", Some("grok")).is_none());
        assert_eq!(CLAUDE_SPEC.modes_key(), "claudeModes");
        assert_eq!(CLAUDE_SPEC.models_key(), "claudeModels");
        assert_eq!(CLAUDE_SPEC.effort_key(), "claudeEffortConfigId");
        assert!(Arc::ptr_eq(&runtime(&CLAUDE_SPEC), &runtime(&CLAUDE_SPEC)));
        assert_eq!(runtime(&CLAUDE_SPEC).spec().engine, "claude");
    }

    #[test]
    fn kiro_runtime_creates_seeds_and_replies_on_the_fake_agent() {
        std::env::set_var("LINGER_KIRO_ACP_FAKE", fake_path());
        let dir = std::env::temp_dir().join(format!(
            "linger-kiro-submit-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::load(dir.clone()));
        let rt = Arc::new(AcpCli::with_spec(&KIRO_SPEC));
        rt.attach_test_store(Arc::clone(&store));
        let linger_id = rt.create_session(".").expect("session/new");
        assert!(is_kiro_id(&linger_id), "{linger_id}");
        assert!(!is_claude_id(&linger_id));
        assert!(!crate::platforms::is_grok_id(&linger_id));
        assert!(!looks_like_composer_id(&linger_id));
        let acp = linger_id.strip_prefix(KIRO_SESSION_PREFIX).unwrap().to_string();
        seed_session(&store, &rt, &linger_id, r"C:/proj", &acp).unwrap();
        let platform = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == linger_id)
                .and_then(|session| session.extra.get("platform").cloned())
        });
        assert_eq!(platform, Some(json!("kiro")));
        let new_line = rt
            .outgoing()
            .into_iter()
            .find(|line| line.contains("session/new"))
            .expect("session/new recorded");
        if new_line.contains("LINGER_CLIENT_ENGINE") {
            assert!(new_line.contains("\"kiro\""), "{new_line}");
            assert!(!new_line.contains("\"claude\""), "{new_line}");
        }
        let wait = WaitState::default();
        rt.test_set_generating(&linger_id, true);
        let held = submit(&rt, &store, &wait, &linger_id, "hi".into(), Vec::new()).unwrap();
        assert_eq!(held, Value::Bool(false), "回复中时要留在待发队列");
        let bubbles = store.read(|data| {
            data.sessions
                .sessions
                .iter()
                .find(|session| session.id == linger_id)
                .map(|session| session.messages.len())
                .unwrap_or(0)
        });
        assert_eq!(bubbles, 0, "没准备好时不写气泡");
        rt.test_set_generating(&linger_id, false);
        let sent = submit(&rt, &store, &wait, &linger_id, "hi".into(), Vec::new()).unwrap();
        assert_eq!(sent, Value::Bool(true));
        let mut count = 0;
        for _ in 0..100 {
            count = store.read(|data| {
                data.sessions
                    .sessions
                    .iter()
                    .find(|session| session.id == linger_id)
                    .map(|session| {
                        session
                            .messages
                            .iter()
                            .filter(|m| m.role == "assistant" && m.body.contains("pong"))
                            .count()
                    })
                    .unwrap_or(0)
            });
            if count >= 1 {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(count, 1);
        rt.save_process(&linger_id,crate::store::now_ms(),true);
        let saved=store.read(|data|data.sessions.sessions.iter().find(|s|s.id==linger_id).and_then(|s|s.extra.get("kiroProcess")).cloned());
        assert!(saved.as_ref().and_then(Value::as_array).is_some_and(|rows|!rows.is_empty()),"Kiro process survives a runtime restart");
        stop_session(&rt, &wait, &linger_id).unwrap();
        assert!(!rt.is_generating(&linger_id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kiro_submit_refuses_rows_it_does_not_own() {
        let (rt, store, dir) = temp_store("kiro-owns");
        let rt_kiro = Arc::new(AcpCli::with_spec(&KIRO_SPEC));
        rt_kiro.attach_test_store(Arc::clone(&store));
        let wait = WaitState::default();
        for id in ["mcp-1-1", "claude-abc", "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"] {
            let got = submit(&rt_kiro, &store, &wait, id, "hi".into(), Vec::new()).unwrap();
            assert_eq!(got, Value::Bool(false), "{id}");
        }
        drop(rt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kiro_exit_only_clears_kiro_rows() {
        let rt = AcpCli::with_spec(&KIRO_SPEC);
        {
            let mut inner = rt.inner.lock().expect("lock");
            inner.generating.insert("kiro-one".into());
            inner.generating.insert("claude-keep".into());
            inner.process.insert("kiro-one".into(), SessionProcess::default());
            inner.process.insert("claude-keep".into(), SessionProcess::default());
        }
        rt.on_agent_exit();
        let inner = rt.inner.lock().expect("lock");
        assert!(!inner.generating.contains("kiro-one"));
        assert!(inner.generating.contains("claude-keep"));
        assert!(!inner.process.contains_key("kiro-one"));
        assert!(inner.process.contains_key("claude-keep"));
    }

    #[test]
    fn kiro_spec_launches_kiro_cli_acp_with_the_linger_agent() {
        assert_eq!(KIRO_SPEC.engine, "kiro");
        assert_eq!(KIRO_SPEC.prefix, "kiro-");
        assert_eq!(KIRO_SPEC.models_key(), "kiroModels");
        match KIRO_SPEC.launch {
            AcpLaunch::Bin(program, args) => {
                assert_eq!(program, "kiro-cli");
                assert_eq!(args, &["acp", "--agent", "linger-acp"]);
            }
            _ => panic!("Kiro CLI 使用它自己的可执行文件"),
        }
        assert_eq!(spec_for_engine("kiro").map(|s| s.prefix), Some("kiro-"));
        assert_eq!(spec_for_session("mcp-9", Some("kiro")).map(|s| s.engine), Some("kiro"));
        assert!(!Arc::ptr_eq(&runtime(&KIRO_SPEC), &runtime(&CLAUDE_SPEC)));
        let missing = resolve_program("linger-no-such-program-xyz");
        assert_eq!(missing, std::path::PathBuf::from("linger-no-such-program-xyz"));
    }

    #[test]
    fn claude_exit_does_not_clear_grok() {
        let rt = AcpCli::new();
        {
            let mut inner = rt.inner.lock().expect("lock");
            inner.generating.insert("claude-one".into());
            inner.generating.insert("grok-keep".into());
            inner.process.insert("claude-one".into(), SessionProcess::default());
            inner.process.insert("grok-keep".into(), SessionProcess::default());
            inner.linger_of.insert("acp".into(), "claude-one".into());
            inner.linger_of.insert("g".into(), "grok-keep".into());
        }
        crate::platforms::grok::global().test_set_generating("grok-keep-exit", true);
        rt.on_agent_exit();
        {
            let inner = rt.inner.lock().expect("lock");
            assert!(!inner.generating.contains("claude-one"));
            assert!(inner.generating.contains("grok-keep"));
            assert!(!inner.process.contains_key("claude-one"));
            assert!(inner.process.contains_key("grok-keep"));
            assert!(inner.linger_of.values().any(|id| id == "grok-keep"));
            assert!(!inner.linger_of.values().any(|id| id == "claude-one"));
        }
        assert!(crate::platforms::grok::global().is_generating("grok-keep-exit"));
        crate::platforms::grok::global().test_set_generating("grok-keep-exit", false);
    }

    fn recovery_fixture(tag: &str, spec: &'static AcpEngineSpec) -> (Arc<AcpCli>, Arc<Store>, PathBuf, String, String) {
        std::env::set_var(spec.fake_env, fake_path());
        let dir = std::env::temp_dir().join(format!("linger-acp-recovery-{tag}-{}-{}", spec.engine, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::load(dir.clone()));
        let rt = Arc::new(AcpCli::with_spec(spec));
        rt.attach_test_store(Arc::clone(&store));
        let native = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let sid = format!("{}{native}", spec.prefix);
        seed_session(&store, &rt, &sid, "C:/projects/recovery-fixture", native).unwrap();
        let message_id = store.op_append_message_returning_id(&sid, "user".into(), "recover once".into(), true).unwrap().unwrap();
        (rt, store, dir, sid, message_id)
    }

    fn recovery_prompt_count(rt: &AcpCli) -> usize {
        rt.outgoing().iter().filter(|line| serde_json::from_str::<Value>(line).unwrap()["method"] == "session/prompt").count()
    }

    fn wait_for_recovery(rt: &AcpCli, store: &Store, sid: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let answered = store.read(|data| data.sessions.sessions.iter().find(|session| session.id == sid)
                .is_some_and(|session| session.messages.iter().any(|message| message.role == "assistant" && message.body.contains("pong"))));
            if answered && !rt.is_generating(sid) { return; }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("{} recovered prompt did not settle", rt.spec.engine);
    }

    #[test]
    fn recovery_clears_restored_replying_and_runs_each_acp_prompt_once_without_duplicating_user() {
        for spec in [&CLAUDE_SPEC, &KIRO_SPEC] {
            let (rt, store, dir, sid, original_id) = recovery_fixture("stale-reply", spec);
            let wait = WaitState::default();
            wait.start_replying_from_user(&sid, &sid);
            assert!(wait.is_replying(&sid));

            resume_trailing_user_turn_for(&rt, &store, &wait);
            wait_for_recovery(&rt, &store, &sid);
            resume_trailing_user_turn_for(&rt, &store, &wait);

            assert_eq!(recovery_prompt_count(&rt), 1, "{} must recover exactly once", spec.engine);
            let user_ids = store.read(|data| data.sessions.sessions.iter().find(|session| session.id == sid).unwrap().messages.iter()
                .filter(|message| message.role == "user").map(|message| message.id.clone()).collect::<Vec<_>>());
            assert_eq!(user_ids, vec![original_id], "recovery must reuse the original persisted user row");
            assert!(!wait.is_replying(&sid));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn recovery_preserves_real_queued_waits_and_live_generating_turns() {
        for spec in [&CLAUDE_SPEC, &KIRO_SPEC] {
            for generating in [false, true] {
                let (rt, store, dir, sid, original_id) = recovery_fixture(if generating { "live" } else { "queued" }, spec);
                let wait = WaitState::default();
                wait.start_replying_from_user(&sid, &sid);
                if generating {
                    rt.test_set_generating(&sid, true);
                } else {
                    wait.enqueue(crate::wait::WaitRequest {
                        execution_report: None,
            decision: None,
                        request_id: "recovery-wait".into(), session_id: sid.clone(), composer_id: Some(sid.clone()),
                        message: "wait".into(), prompt: "wait".into(), title: None, followups: Vec::new(), images: Vec::new(),
                        deadline_ms: 0, progress_total_ms: 0, mcp_client: None, grok_session_id: None, tool_call_id: None,
                    }, None, None);
                }

                resume_trailing_user_turn_for(&rt, &store, &wait);

                assert_eq!(recovery_prompt_count(&rt), 0, "live work must not be resubmitted");
                assert!(!resume_retry_pending(&rt, &store, &wait, &sid, &original_id));
                if generating {
                    assert!(rt.is_generating(&sid));
                    assert!(wait.is_replying(&sid), "recovery must not clear live replying state");
                    rt.test_set_generating(&sid, false);
                } else {
                    assert_eq!(wait.pending_request_ids(&sid), vec!["recovery-wait".to_string()]);
                }
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    #[test]
    fn recovery_respects_explicit_stop_and_does_not_clear_its_cooldown() {
        for spec in [&CLAUDE_SPEC, &KIRO_SPEC] {
            let (rt, store, dir, sid, original_id) = recovery_fixture("stopped", spec);
            let wait = WaitState::default();
            wait.start_replying_from_user(&sid, &sid);
            wait.abort_session_waits(&sid);
            wait.end_replying(&sid);

            resume_trailing_user_turn_for(&rt, &store, &wait);

            assert_eq!(recovery_prompt_count(&rt), 0);
            assert!(wait.should_suppress_background_resume(&sid, crate::store::now_ms()));
            assert!(!resume_retry_pending(&rt, &store, &wait, &sid, &original_id));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn recovery_false_submit_remains_retryable_but_changed_message_is_never_replayed() {
        for spec in [&CLAUDE_SPEC, &KIRO_SPEC] {
            let (rt, store, dir, sid, original_id) = recovery_fixture("deferred", spec);
            let wait = WaitState::default();
            wait.note_external_activity(&sid, crate::store::now_ms());
            wait.end_replying_quietly(&sid);

            // The first attempt returns false and must arm the real 500 ms
            // worker. No second resume/submit call is made after the hold ends.
            resume_trailing_user_turn_for(&rt, &store, &wait);

            assert!(resume_retry_pending(&rt, &store, &wait, &sid, &original_id));
            assert_eq!(recovery_prompt_count(&rt), 0);
            wait.note_external_activity(&sid, crate::store::now_ms() - 60_000);
            wait.end_replying_quietly(&sid);
            wait_for_recovery(&rt, &store, &sid);
            assert_eq!(recovery_prompt_count(&rt), 1);
            assert!(!resume_retry_pending(&rt, &store, &wait, &sid, &original_id), "assistant completion must retire the old recovery token");
            store.op_append_message(&sid, "user".into(), "a newer request".into(), true).unwrap();
            assert!(!resume_retry_pending(&rt, &store, &wait, &sid, &original_id), "new user turn must invalidate the old retry");
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}
