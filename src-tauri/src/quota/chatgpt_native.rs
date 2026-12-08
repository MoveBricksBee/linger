//! Read usage through the installed client's managed sign-in, without a desktop debug port.
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        mpsc::{self, Receiver},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant, SystemTime},
};

const UNAVAILABLE: &str = "ChatGPT 原生额度接口不可用";
const TIMEOUT: &str = "ChatGPT 原生额度读取超时";
pub(super) const ACCOUNT_CHANGED: &str = "ChatGPT 账户正在切换，请稍后刷新";
pub(super) const RESET_UNAVAILABLE: &str =
    "当前客户端无法锁定兑换账号，请在 ChatGPT 用量设置中操作";
const CONSUME: &str = "account/rateLimitResetCredit/consume";
const OFFICIAL_BASE: &str = "https://chatgpt.com/backend-api";

struct Reader {
    child: Child,
    input: Option<ChildStdin>,
    incoming: Receiver<Value>,
    deadline: Instant,
    sequence: u64,
}

struct RpcError {
    code: Option<i64>,
    message: String,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.input.take();
        // This is our auxiliary read-only host, never the desktop's process.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Reader {
    fn start(command: &mut Command) -> Result<Self, String> {
        Self::start_until(command, Instant::now() + Duration::from_secs(45))
    }

    fn start_until(command: &mut Command, deadline: Instant) -> Result<Self, String> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let child = command.spawn().map_err(|_| UNAVAILABLE)?;
        let (sender, incoming) = mpsc::sync_channel(16);
        let mut reader = Self {
            child,
            input: None,
            incoming,
            deadline,
            sequence: 0,
        };
        reader.input = reader.child.stdin.take();
        let output = reader.child.stdout.take().ok_or(UNAVAILABLE)?;
        std::thread::spawn(move || {
            let mut output = BufReader::new(output);
            loop {
                let mut line = Vec::new();
                if (&mut output)
                    .take(1024 * 1024 + 1)
                    .read_until(b'\n', &mut line)
                    .unwrap_or(0)
                    == 0
                    || line.len() > 1024 * 1024
                    || line.last() != Some(&b'\n')
                {
                    break;
                }
                let Ok(value) = serde_json::from_slice(&line) else {
                    break;
                };
                if sender.try_send(value).is_err() {
                    break;
                }
            }
        });
        reader.request(
            "initialize",
            json!({"clientInfo":{
                "name":"linger_quota", "title":"Linger quota", "version":"1"
            }}),
        )?;
        reader.write(&json!({"method":"initialized"}))?;
        Ok(reader)
    }

    fn write(&mut self, message: &Value) -> Result<(), String> {
        let input = self.input.as_mut().ok_or(UNAVAILABLE)?;
        writeln!(input, "{message}")
            .and_then(|_| input.flush())
            .map_err(|_| UNAVAILABLE.into())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.call(method, params).map_err(|error| error.message)
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcError> {
        let id = self.send(method, params)?;
        self.receive(id)
    }

    fn send(&mut self, method: &str, params: Value) -> Result<u64, RpcError> {
        self.sequence += 1;
        self.write(&json!({"id":self.sequence,"method":method,"params":params}))
            .map_err(|message| RpcError {
                code: None,
                message,
            })?;
        Ok(self.sequence)
    }

    fn receive(&mut self, id: u64) -> Result<Value, RpcError> {
        let transport = |message| RpcError {
            code: None,
            message,
        };
        loop {
            let timeout = self
                .deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| transport(TIMEOUT.into()))?;
            let value = self.incoming.recv_timeout(timeout).map_err(|error| {
                transport(
                    match error {
                        mpsc::RecvTimeoutError::Timeout => TIMEOUT,
                        _ => UNAVAILABLE,
                    }
                    .into(),
                )
            })?;
            if !value["method"].is_null() && !value["id"].is_null() {
                self.write(&json!({"id":value["id"],"error":{
                    "code":-32601,"message":"Account UI requests are not supported"
                }}))
                .map_err(transport)?;
            } else if value["id"].as_u64() == Some(id) {
                if !value["error"].is_null() {
                    let message = value["error"]["message"].as_str().unwrap_or("");
                    return Err(RpcError {
                        code: value["error"]["code"].as_i64(),
                        message: crate::platforms::chatgpt_errors::workspace_routing_hint(message)
                            .unwrap_or(UNAVAILABLE)
                            .into(),
                    });
                }
                return Ok(value["result"].clone());
            }
        }
    }
}

fn normalize(account: &Value, usage: &Value) -> Result<Value, String> {
    use crate::platforms::chatgpt_auth::{local_auth, LocalAuth};
    match local_auth(account) {
        Some(LocalAuth::ApiKey) => {
            return Ok(json!({"auth_mode":"apiKey",
            "quota_note":"API Key 按量计费，客户端不提供余额或订阅额度；请在服务商控制台查看用量。"}))
        }
        Some(LocalAuth::Chatgpt) => {}
        None => return Err("ChatGPT 未登录，请在官方客户端登录".into()),
    }
    let user_id = account["userId"]
        .as_str()
        .filter(|id| !id.trim().is_empty());
    let account = &account["account"];
    let id = usage["accountId"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .ok_or(UNAVAILABLE)?;
    // Select the overall Codex limit, never a per-model secondary entry.
    let limits = usage
        .get("rateLimitsByLimitId")
        .and_then(|v| v.get("codex"))
        .filter(|v| v.is_object())
        .unwrap_or(&usage["rateLimits"]);
    if !limits["primary"].is_object()
        && !limits["secondary"].is_object()
        && !usage["rateLimitResetCredits"]["availableCount"].is_u64()
    {
        return Err("ChatGPT 当前账户暂无可读取的额度窗口".into());
    }
    let window = |value: &Value| {
        if !value.is_object() {
            return Value::Null;
        }
        json!({"used_percent":value["usedPercent"],
            "limit_window_seconds":value["windowDurationMins"].as_i64().and_then(|n| n.checked_mul(60)),
            "reset_at":value["resetsAt"]})
    };
    Ok(
        json!({"auth_mode":"chatgpt", "account_id":id, "user_id":user_id,
        "email":account["email"], "plan_type":account["planType"], "workspace_name":account["workspaceName"],
        "reset_credits":usage["rateLimitResetCredits"], "limit_id":limits["limitId"],
        "raw_limits":usage["rateLimitsByLimitId"], "limit_reason":limits["rateLimitReachedType"],
        "rate_limit":{"primary_window":window(&limits["primary"]),
            "secondary_window":window(&limits["secondary"])}}),
    )
}

fn read_with(
    request: impl FnMut(&str, Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let (account, usage) = read_profile_and_limits(request)?;
    normalize(&account, &usage)
}

fn read_profile_and_limits(
    mut request: impl FnMut(&str, Value) -> Result<Value, String>,
) -> Result<(Value, Value), String> {
    use crate::platforms::chatgpt_auth::{local_auth, LocalAuth};
    let account = crate::platforms::chatgpt_errors::read_account(|| {
        request("account/read", json!({"refreshToken":false}))
    })?;
    let auth = local_auth(&account).ok_or("ChatGPT 未登录，请在官方客户端登录")?;
    // The rate limit method is ChatGPT-only. An API key account has no
    // subscription window and must not trigger OAuth/CDP fallback or repair.
    let usage = if auth == LocalAuth::Chatgpt {
        request("account/rateLimits/read", json!({}))?
    } else {
        Value::Null
    };
    let after = crate::platforms::chatgpt_errors::read_account(|| {
        request("account/read", json!({"refreshToken":false}))
    })?;
    // Routing metadata can arrive between reads without changing the login identity.
    if after["account"] != account["account"] || after["userId"] != account["userId"] {
        return Err(ACCOUNT_CHANGED.into());
    }
    Ok((account, usage))
}

pub(crate) fn read_identity_with(
    request: impl FnMut(&str, Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let (account, usage) = read_profile_and_limits(request)?;
    let user = account["userId"].as_str().filter(|id| !id.trim().is_empty()).ok_or(UNAVAILABLE)?;
    let workspace = usage["accountId"].as_str().filter(|id| !id.trim().is_empty()).ok_or(UNAVAILABLE)?;
    Ok(json!({"accountId":workspace,"userId":user}))
}

pub(super) fn read_identity() -> Result<Value, String> {
    let mut reader = Reader::start(&mut reader_command(&executable()?))?;
    read_identity_with(|method, params| reader.request(method, params))
}

/// Both the probe and the session it selects must use the same official
/// login. Apply the override to the child only, preserving the host's login.
pub(crate) fn configure_registered_profile(command: &mut Command, home: &Path) {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("OPENAI_") || upper.starts_with("CHATGPT_")
            || (upper.starts_with("CODEX_") && upper != "CODEX_HOME")
        {
            command.env_remove(name);
        }
    }
    command.env("CODEX_HOME", home);
    for setting in ["forced_login_method=\"chatgpt\"", "model_provider=\"openai\""] {
        command.args(["-c", setting]);
    }
    let base = OFFICIAL_BASE.to_owned();
    #[cfg(test)]
    let base = std::env::var("LINGER_TEST_CLIENT_ACCOUNTS_BASE").ok().filter(|url|
        url.strip_prefix("http://127.0.0.1:").and_then(|p| p.parse::<u16>().ok()).is_some_and(|p| p != 0)
    ).unwrap_or(base);
    command.arg("-c").arg(format!("chatgpt_base_url={}", json!(base)));
}

pub(crate) fn registered_profile_usage(
    home: &Path, model: &str, deadline: Instant,
) -> Result<Value, String> {
    let engine = crate::platforms::chatgpt_desktop::native_engine_exe()?;
    if Instant::now() >= deadline { return Err(TIMEOUT.into()); }
    let stamp = AuthStamp::read(home).ok();
    let mut command = reader_command(&engine);
    configure_registered_profile(&mut command, home);
    for setting in ["features.apps=false", "features.plugins=false", "features.hooks=false"] {
        command.args(["-c", setting]);
    }
    let mut reader = Reader::start_until(&mut command, deadline)?;
    let mut usage = read_with(|method, params| reader.request(method, params))?;
    if !model.is_empty() {
        let mut cursor = Value::Null;
        let mut supported = false;
        for _ in 0..8 {
            let page = reader.request("model/list", json!({"limit":100,"cursor":cursor}))?;
            supported = page["data"].as_array().is_some_and(|models| models.iter().any(|entry|
                entry["id"].as_str() == Some(model) || entry["model"].as_str() == Some(model)));
            cursor = page["nextCursor"].clone();
            if supported || cursor.as_str().unwrap_or("").is_empty() { break; }
        }
        usage["modelAvailable"] = json!(supported);
    }
    if stamp != AuthStamp::read(home).ok() {
        return Err(ACCOUNT_CHANGED.into());
    }
    Ok(usage)
}

fn executable() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Discover the installed version; do not pin a WindowsApps version or read tokens.
        let output = Command::new("powershell.exe").creation_flags(0x08000000)
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);$p=Get-AppxPackage -Name OpenAI.Codex | Select-Object -First 1;if($p){Join-Path $p.InstallLocation 'app\\resources\\codex.exe'}"])
            .output().map_err(|_| UNAVAILABLE)?;
        let executable = std::path::PathBuf::from(
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .trim_start_matches('\u{feff}'),
        );
        if !output.status.success() || !executable.is_file() {
            return Err(UNAVAILABLE.into());
        }
        Ok(executable)
    }
    #[cfg(target_os = "macos")]
    {
        crate::platforms::chatgpt_desktop::native_engine_exe().map_err(|_| UNAVAILABLE.into())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err(UNAVAILABLE.into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AuthStamp {
    home: PathBuf,
    file: Arc<same_file::Handle>,
    modified: SystemTime,
    len: u64,
}

impl AuthStamp {
    fn current() -> Option<Self> {
        #[allow(deprecated)]
        let home = std::env::var_os("CODEX_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|dir| dir.join(".codex")))?;
        Self::read(&home).ok()
    }

    pub(super) fn read(home: &Path) -> std::io::Result<Self> {
        let home = home.canonicalize()?;
        let path = home.join("auth.json");
        // The native engine coordinates commits by this path. Alternate or symlinked
        // storage needs its own identity proof.
        if !path.symlink_metadata()?.file_type().is_file() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let file = File::open(path)?;
        let meta = file.metadata()?;
        Ok(Self {
            home,
            file: Arc::new(same_file::Handle::from_file(file)?),
            modified: meta.modified()?,
            len: meta.len(),
        })
    }

    pub(super) fn still_current(&self) -> bool {
        Self::read(&self.home).ok().as_ref() == Some(self)
    }
}

struct AuthLease {
    // Match the official engine's managed-auth commit locks. The Windows
    // handle also excludes replacement by older processes while we submit.
    _writer: File,
    _commit: File,
    #[cfg(windows)]
    _auth_file: File,
}

impl AuthLease {
    fn take(stamp: &AuthStamp) -> Result<Self, String> {
        fn lock(path: PathBuf) -> Result<File, String> {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .map_err(|_| RESET_UNAVAILABLE)?;
            file.try_lock().map_err(|_| ACCOUNT_CHANGED)?;
            Ok(file)
        }

        let writer = lock(stamp.home.join("auth.lock"))?;
        let commit = lock(stamp.home.join("auth.json.lock"))?;
        #[cfg(windows)]
        let auth_file = {
            use std::os::windows::fs::OpenOptionsExt;
            OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(stamp.home.join("auth.json"))
                .map_err(|_| ACCOUNT_CHANGED)?
        };
        if Self::stamp_in(&stamp.home).as_ref() != Some(stamp) {
            return Err(ACCOUNT_CHANGED.into());
        }
        Ok(Self {
            _writer: writer,
            _commit: commit,
            #[cfg(windows)]
            _auth_file: auth_file,
        })
    }

    fn stamp_in(home: &Path) -> Option<AuthStamp> {
        AuthStamp::read(home).ok()
    }
}

fn reader_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command.args(["app-server", "--listen", "stdio://"]);
    command
}

fn managed_file_auth(reader: &mut Reader, base: &str) -> bool {
    let Ok(value) = reader.request("config/read", json!({"includeLayers":false})) else {
        return false;
    };
    let config = &value["config"];
    config["cli_auth_credentials_store"] == "file"
        && config["chatgpt_base_url"]
            .as_str()
            .is_some_and(|url| url.trim_end_matches('/') == base)
}

fn supports_exact_reset(path: &Path) -> bool {
    type EngineCheck = (PathBuf, SystemTime, u64, bool);
    static ENGINE: OnceLock<Mutex<Option<EngineCheck>>> = OnceLock::new();
    let Ok(meta) = path.metadata() else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let mut cached = ENGINE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((previous, time, len, supported)) = cached.as_ref() {
        if previous == path && *time == modified && *len == meta.len() {
            return *supported;
        }
    }
    // These releases implement both managed credential commit locks and
    // explicitly forward creditId. Certify additional builds with the
    // installed-engine, two-account fixture before enabling their writes.
    let checked = crate::commands::no_window_command(path)
        .arg("--version")
        .output()
        .ok()
        .filter(|result| result.status.success())
        .is_some_and(|result| reset_version(&String::from_utf8_lossy(&result.stdout)));
    *cached = Some((path.to_owned(), modified, meta.len(), checked));
    checked
}

fn reset_version(version: &str) -> bool {
    matches!(
        version.trim(),
        "codex-cli 0.171.0-alpha.13" | "codex-cli 0.171.0-alpha.13.2"
    )
}

pub(super) struct NativeUsage {
    pub value: Value,
    pub stamp: Option<AuthStamp>,
    pub identity_stamp: Option<AuthStamp>,
}

pub(super) fn read() -> Result<NativeUsage, String> {
    let executable = executable()?;
    let stamp = AuthStamp::current();
    let mut reader = Reader::start(&mut reader_command(&executable))?;
    let value = read_with(|method, params| reader.request(method, params))?;
    if stamp.is_some() && stamp != AuthStamp::current() {
        return Err(ACCOUNT_CHANGED.into());
    }
    let identity_stamp = stamp.filter(|_| {
        value["auth_mode"] == "chatgpt"
            && value["user_id"].is_string()
            && managed_file_auth(&mut reader, OFFICIAL_BASE)
    });
    let stamp = identity_stamp.clone().filter(|stamp| {
        stamp.home.join("auth.lock").is_file()
            && stamp.home.join("auth.json.lock").is_file()
            && supports_exact_reset(&executable)
    });
    if identity_stamp.as_ref().is_some_and(|stamp| !stamp.still_current()) {
        return Err(ACCOUNT_CHANGED.into());
    }
    Ok(NativeUsage { value, stamp, identity_stamp })
}

pub(super) enum ConsumeResult {
    Redeemed,
    NothingToReset,
    NoCredit,
    Unsupported,
    Unknown,
}

pub(super) struct PinnedReader {
    reader: Reader,
    _lease: AuthLease,
}

impl PinnedReader {
    pub(super) fn start(stamp: &AuthStamp) -> Result<Self, String> {
        let executable = executable()?;
        if !supports_exact_reset(&executable) {
            return Err(RESET_UNAVAILABLE.into());
        }
        Self::open(&executable, stamp, OFFICIAL_BASE)
    }

    fn open(executable: &Path, stamp: &AuthStamp, base: &str) -> Result<Self, String> {
        let lease = AuthLease::take(stamp)?;
        let mut command = reader_command(executable);
        // Keep auth storage and service routing fixed for the lifetime of this
        // dedicated connection, even if another client edits its config.
        command.env("CODEX_HOME", &stamp.home);
        command.args([
            "-c",
            "cli_auth_credentials_store=\"file\"",
            "-c",
            "forced_login_method=\"chatgpt\"",
        ]);
        command
            .arg("-c")
            .arg(format!("chatgpt_base_url={}", json!(base)));
        let reader = Reader::start(&mut command)?;
        Ok(Self {
            reader,
            _lease: lease,
        })
    }

    pub(super) fn usage(&mut self) -> Result<Value, String> {
        read_with(|method, params| self.reader.request(method, params))
    }

    pub(super) fn begin(&mut self, card: &str, request_id: &str) -> Result<(), String> {
        if card.trim().is_empty() || request_id.is_empty() {
            return Err(ACCOUNT_CHANGED.into());
        }
        self.reader.deadline = Instant::now() + Duration::from_secs(18);
        self.reader
            .send(
                CONSUME,
                json!({"creditId":card,"idempotencyKey":request_id}),
            )
            .map(|_| ())
            .map_err(|error| error.message)
    }

    pub(super) fn outcome(&mut self) -> ConsumeResult {
        match self.reader.receive(self.reader.sequence) {
            Ok(result) => match result["outcome"].as_str() {
                Some("reset" | "alreadyRedeemed") => ConsumeResult::Redeemed,
                Some("nothingToReset") => ConsumeResult::NothingToReset,
                Some("noCredit") => ConsumeResult::NoCredit,
                _ => ConsumeResult::Unknown,
            },
            Err(error) if error.code == Some(-32601) => ConsumeResult::Unsupported,
            Err(_) => ConsumeResult::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_usage_maps_to_the_existing_cache_without_losing_zero() {
        let account =
            json!({"account":{"type":"chatgpt","email":"fixture@example.test","planType":"pro"}});
        let usage = json!({"accountId":"fixture", "rateLimits":{"primary":{"usedPercent":99}},
            "rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":0,"windowDurationMins":10080,"resetsAt":1793513443},"secondary":null},
                "per-model":{"primary":{"usedPercent":88}}}, "secret":"must not export"});
        let value = normalize(&account, &usage).unwrap();
        assert_eq!(value["rate_limit"]["primary_window"]["used_percent"], 0);
        assert_eq!(
            value["rate_limit"]["primary_window"]["limit_window_seconds"],
            604800
        );
        assert!(value["rate_limit"]["secondary_window"].is_null());
        assert!(value.get("secret").is_none());
        assert_eq!(
            normalize(&json!({"account":{"type":"apiKey"}}), &usage).unwrap()["auth_mode"],
            "apiKey"
        );
        assert!(normalize(&account, &json!({"accountId":"fixture"})).is_err());
    }
    #[test]
    fn api_key_skips_subscription_limits_and_rejects_account_switches() {
        let mut calls = Vec::new();
        let value = read_with(|method, _| {
            calls.push(method.to_owned());
            assert_eq!(method, "account/read");
            Ok(json!({"account":{"type":"apiKey"},"requiresOpenaiAuth":true}))
        })
        .unwrap();
        assert_eq!(calls, ["account/read", "account/read"]);
        assert_eq!(value["auth_mode"], "apiKey");
        assert!(value["account_id"].is_null() && value["rate_limit"].is_null());
        let mut reads = 0;
        assert!(read_with(|_, _| {
            reads += 1;
            Ok(json!({"account":if reads == 1 {json!({"type":"apiKey"})} else {Value::Null}}))
        })
        .unwrap_err()
        .contains("账户正在切换"));
        assert!(read_with(|_, _| Ok(json!({"account":null})))
            .unwrap_err()
            .contains("未登录"));
    }
    #[test]
    #[ignore = "Reads the installed official client's managed account; sends no prompts"]
    fn installed_native_quota_read_only() {
        let native = read().unwrap();
        let value = native.value;
        assert!(
            value["auth_mode"] == "apiKey"
                || value["rate_limit"]["primary_window"].is_object()
                || value["rate_limit"]["secondary_window"].is_object()
        );
        println!(
            "Official native quota read passed, card count: {:?}, exact-card support: {}",
            value["reset_credits"]["availableCount"].as_u64(),
            native.stamp.is_some()
        );
        if let Some(stamp) = native.stamp {
            let mut pinned = PinnedReader::start(&stamp).unwrap();
            let checked = pinned.usage().unwrap();
            assert_eq!(checked["user_id"], value["user_id"]);
            assert_eq!(checked["account_id"], value["account_id"]);
            println!("Pinned connection read the same managed identity");
        }
    }

    #[test]
    #[ignore = "Run through tools/chatgpt-reset-engine-fixture.py with isolated loopback accounts"]
    fn installed_engine_exact_reset_against_loopback() {
        let home = PathBuf::from(std::env::var_os("LINGER_RESET_TEST_HOME").unwrap());
        let base = std::env::var("LINGER_RESET_TEST_BASE").unwrap();
        assert!(base
            .strip_prefix("http://127.0.0.1:")
            .and_then(|port| port.parse::<u16>().ok())
            .is_some());
        assert!(home
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap()
            .starts_with("linger-reset-engine-"));
        let engine = executable().unwrap();
        assert!(supports_exact_reset(&engine));
        let stamp = AuthStamp::read(&home).unwrap();
        let mut pinned = PinnedReader::open(&engine, &stamp, &base).unwrap();
        let usage = pinned.usage().unwrap();
        assert_eq!(usage["user_id"], "fixture-user-a");
        let account = usage["account_id"].clone();
        assert_eq!(usage["reset_credits"]["availableCount"], 2);

        // Another official process tries to replace the file-backed login while
        // the first process holds the lease, at the last step before dispatch.
        let mut competing_command = reader_command(&engine);
        competing_command.env("CODEX_HOME", &home);
        competing_command
            .arg("-c")
            .arg(format!("chatgpt_base_url={}", json!(base)));
        let mut competing = Reader::start(&mut competing_command).unwrap();
        competing.deadline = Instant::now() + Duration::from_secs(3);
        let (result, competing) = std::thread::spawn(move || {
            let result = competing.call(
                "account/login/start",
                json!({"type":"apiKey","apiKey":"fixture-only"}),
            );
            (result.is_err(), competing)
        })
        .join()
        .unwrap();
        drop(competing);
        assert!(
            result,
            "another managed writer acquired the pinned credential"
        );
        #[cfg(windows)]
        {
            assert!(
                std::fs::rename(home.join("account-b.json"), home.join("auth.json")).is_err(),
                "a file replacement bypassed the Windows credential handle"
            );
        }
        assert!(stamp.still_current());
        pinned
            .begin("fixture-card-a2", "1a234567-1234-4234-8234-123456789012")
            .unwrap();
        assert!(matches!(pinned.outcome(), ConsumeResult::Unknown));
        drop(pinned);

        let mut reopened = PinnedReader::open(&engine, &stamp, &base).unwrap();
        let after = reopened.usage().unwrap();
        assert_eq!(after["reset_credits"]["availableCount"], 1);
        assert_eq!(after["rate_limit"]["primary_window"]["used_percent"], 3);
        reopened
            .begin("fixture-card-a2", "1a234567-1234-4234-8234-123456789012")
            .unwrap();
        assert!(matches!(reopened.outcome(), ConsumeResult::Redeemed));
        drop(reopened);

        std::fs::rename(home.join("account-b.json"), home.join("auth.json")).unwrap();
        assert!(PinnedReader::open(&engine, &stamp, &base).is_err());
        let b_stamp = AuthStamp::read(&home).unwrap();
        let mut b = PinnedReader::open(&engine, &b_stamp, &base).unwrap();
        let b_usage = b.usage().unwrap();
        assert_eq!(b_usage["user_id"], "fixture-user-b");
        assert_eq!(
            b_usage["account_id"], account,
            "two users share the same workspace in this fixture"
        );
        assert_eq!(b_usage["reset_credits"]["availableCount"], 1);
    }
}
