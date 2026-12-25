use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::client_accounts::{self, Client};
use crate::store::Store;

enum Login {
    Idle,
    Pending,
    Complete,
    Failed(String),
}

impl Login {
    fn status(&self) -> Value {
        match self {
            Self::Idle => json!({"state":"idle"}),
            Self::Pending => json!({"state":"pending"}),
            Self::Complete => json!({"state":"complete"}),
            Self::Failed(error) => json!({"state":"failed","error":error}),
        }
    }
}

fn login_slot(client: Client) -> Result<&'static Mutex<Login>, String> {
    static CODEX: Mutex<Login> = Mutex::new(Login::Idle);
    static CLAUDE: Mutex<Login> = Mutex::new(Login::Idle);
    static GROK: Mutex<Login> = Mutex::new(Login::Idle);
    match client {
        Client::Codex => Ok(&CODEX),
        Client::Claude => Ok(&CLAUDE),
        Client::Grok => Ok(&GROK),
        _ => Err(format!("请先在 {} 完成登录，再登记账号", client.label())),
    }
}

// This process belongs to this login attempt. Reap it on timeout and on error.
pub(crate) struct AccountChild(pub(crate) Child);

impl AccountChild {
    pub(crate) fn spawn(command: &mut Command) -> std::io::Result<Self> {
        crate::host::mark_owned_group(command);
        command.spawn().map(Self)
    }

    pub(crate) fn wait_until(
        &mut self,
        deadline: Instant,
        timeout: &str,
    ) -> Result<ExitStatus, String> {
        loop {
            if let Some(status) = self.0.try_wait().map_err(|e| e.to_string())? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(timeout.into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for AccountChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            // An OAuth launcher may open the user's browser. Only terminate the CLI.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn profile_directory(store: &Store, client: Client) -> Result<PathBuf, String> {
    let root = store.dir().join(client.profile_root());
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let path = root.join(crate::store::gen_id("profile-"));
    let builder = &mut fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&path).map_err(|e| e.to_string())?;
    dunce::canonicalize(path).map_err(|e| e.to_string())
}

fn configure_codex_login(command: &mut Command, path: &Path) -> Result<(), String> {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("CODEX_")
            || upper.starts_with("CHATGPT_")
            || upper.starts_with("OPENAI_")
        {
            command.env_remove(name);
        }
    }
    // Persist the official storage selection in this private profile so login,
    // the identity reader and the session owner select the same credential store.
    fs::write(
        path.join("config.toml"),
        "cli_auth_credentials_store = \"file\"\n",
    )
    .map_err(|e| e.to_string())?;
    command.env("CODEX_HOME", path).arg("login");
    Ok(())
}

fn login(client: Client, executable: &Path, path: &Path) -> Result<(), String> {
    let (mut command, label) = match client {
        Client::Codex => {
            let mut command = crate::commands::no_window_command(executable);
            configure_codex_login(&mut command, path)?;
            command.stdin(Stdio::null());
            (command, "Codex")
        }
        Client::Claude => (
            client_accounts::claude::login_command(executable, path)?,
            "Claude Code",
        ),
        Client::Grok => (crate::platforms::grok::login_command(executable, path), "Grok CLI"),
        _ => return Err("此客户端没有接入独立登录命令".into()),
    };
    let mut child = AccountChild::spawn(
        command
            .current_dir(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    )
    .map_err(|e| format!("启动 {label} 登录失败：{e}"))?;
    let status = child.wait_until(
        Instant::now() + Duration::from_secs(300),
        "登录已超时，请重新添加账号",
    )?;
    if !status.success() {
        return Err(format!("{label} 登录未完成，请重新登录"));
    }
    Ok(())
}

pub(crate) fn run_login(store: &Store, client: Client) -> Result<(), String> {
    let executable = match client {
        Client::Codex => crate::platforms::chatgpt_desktop::native_engine_exe()?,
        Client::Claude => client_accounts::claude::executable()?,
        Client::Grok => crate::platforms::grok::executable(),
        _ => return Err(format!("请先在 {} 完成登录，再登记账号", client.label())),
    };
    let path = profile_directory(store, client)?;
    if let Err(error) = login(client, &executable, &path) {
        // Only clean the freshly created, unregistered folder from this attempt.
        let _ = fs::remove_dir_all(&path);
        return Err(error);
    }
    let status =
        client_accounts::handle(store, json!({"action":"list","clientId":client.id()}), true)?;
    client_accounts::handle(
        store,
        json!({
            "action":"register","clientId":client.id(),"revision":status["revision"],"path":path
        }),
        true,
    )
    .map_err(|error| format!("{error}。已登录的配置可从电脑导入：{}", path.display()))?;
    Ok(())
}

fn start_login(app: AppHandle, client: Client) -> Result<Value, String> {
    let slot = login_slot(client)?;
    let mut state = slot.lock().map_err(|_| "登录状态不可用")?;
    if matches!(*state, Login::Pending) {
        return Ok(state.status());
    }
    *state = Login::Pending;
    let result = std::thread::Builder::new()
        .name(format!("{}-account-login", client.id()))
        .spawn(move || {
            let outcome = run_login(&app.state::<Store>(), client);
            if let Ok(mut state) = slot.lock() {
                *state = match outcome {
                    Ok(()) => Login::Complete,
                    Err(error) => Login::Failed(error),
                };
            }
        });
    if let Err(error) = result {
        *state = Login::Failed(error.to_string());
        return Err(error.to_string());
    }
    Ok(state.status())
}

#[tauri::command]
pub(crate) async fn linger_client_accounts(
    app: AppHandle,
    request: Value,
) -> Result<Value, String> {
    let client = Client::from_request(&request)?;
    match request["action"].as_str() {
        Some("login") => start_login(app, client),
        Some("loginStatus") => match login_slot(client) {
            Ok(slot) => slot.lock().map(|state| state.status()).map_err(|_| "登录状态不可用".into()),
            Err(_) => Ok(Login::Idle.status()),
        },
        _ => tauri::async_runtime::spawn_blocking(move || {
            let discovering = matches!(request["action"].as_str(), Some("detectCurrent" | "registerCurrent" | "readCurrentQuota"));
            let listing = request["action"] == "list";
            let mut result = client_accounts::handle_checked_with_running(
                &app.state::<Store>(),
                request,
                true,
                || {
                    if discovering {
                        if let Ok(slot) = login_slot(client) {
                            let state = slot.lock().map_err(|_| "登录状态不可用")?;
                            if matches!(*state, Login::Pending) {
                                return Err("请先完成正在进行的登录，再重新检测".into());
                            }
                            return Ok(Some(state));
                        }
                    }
                    Ok(None)
                },
                &|id| {
                    app.try_state::<crate::wait::WaitState>()
                        .is_some_and(|wait| wait.is_replying(id))
                },
            )?;
            if listing {
                result["currentDetection"] = json!(true);
            }
            Ok(result)
        })
        .await
        .map_err(|e| e.to_string())?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Run tools/client-accounts-engine-fixture.py for synthetic loopback accounts"]
    fn installed_engine_manual_and_exhausted_switch() {
        let root = PathBuf::from(std::env::var_os("LINGER_CLIENT_ACCOUNTS_FIXTURE").unwrap());
        assert!(root
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("linger-client-accounts-"));
        assert_eq!(
            root.parent().unwrap().canonicalize().unwrap(),
            std::env::temp_dir().canonicalize().unwrap()
        );
        let store = Store::load(root.join("linger-store"));
        let request =
            |value, desktop| crate::client_accounts::handle(&store, value, desktop).unwrap();
        let list = || request(json!({"action":"list"}), true);
        let register = |name: &str| {
            request(
                json!({"action":"register",
            "path":root.join(name),"revision":list()["revision"]}),
                true,
            )
        };
        let desktop_b = crate::quota::registered_profile_usage(
            &root.join("B"),
            "",
            Instant::now() + Duration::from_secs(45),
        )
        .unwrap();
        crate::client_accounts::TEST_DESKTOP_USAGE.set(desktop_b);
        let first = register("A");
        assert_eq!(first["activeId"], Value::Null);
        assert!(first["desktopAccount"].is_object());
        assert!(first["desktopAccount"]["id"].is_null());
        assert!(crate::client_accounts::binding(&store).unwrap().is_none());
        let a = first["accounts"][0]["id"].clone();
        let registered = register("B");
        let b = registered["accounts"][1]["id"].clone();
        assert_eq!(registered["desktopAccount"]["id"], b);
        assert_eq!(registered["activeId"], b);
        assert!(registered["silentDefaultId"].is_null());
        let c = register("C")["accounts"][2]["id"].clone();
        let draft = || {
            let result = crate::platforms::chatgpt_native::create_session(
                &store,
                root.to_str().unwrap(),
                "",
                "",
                None,
            )
            .unwrap();
            result["sessionId"].as_str().unwrap().to_owned()
        };
        let draft_identity = |id: &str| {
            store.read(|data| {
                data.sessions
                    .sessions
                    .iter()
                    .find(|row| row.id == id)
                    .unwrap()
                    .extra[crate::platforms::chatgpt_native::ACCOUNT_BINDING]["userId"]
                    .clone()
            })
        };
        let choose = |id: &Value| {
            request(
                json!({"action":"select","id":id,"revision":list()["revision"]}),
                false,
            )
        };
        assert_eq!(draft_identity(&draft()), "fixture-user-b");
        assert_eq!(choose(&b)["activeId"], b);
        let b_binding = crate::client_accounts::binding(&store).unwrap().unwrap();
        assert_eq!(b_binding["userId"], "fixture-user-b");
        let manual_draft = draft();
        assert_eq!(draft_identity(&manual_draft), "fixture-user-b");
        let switched = choose(&a);
        assert_eq!(switched["activeId"], a);
        assert_eq!(switched["desktopAccount"]["id"], b);
        let first_draft = draft();
        assert_eq!(draft_identity(&first_draft), "fixture-user-a");
        request(
            json!({"action":"auto","revision":list()["revision"],"enabled":true}),
            false,
        );
        let reordered = request(
            json!({"action":"reorder","revision":list()["revision"],"ids":[c,b]}),
            false,
        );
        assert_eq!(reordered["accounts"][1]["id"], c);
        assert_eq!(reordered["accounts"][2]["id"], b);
        let a_binding = crate::client_accounts::binding(&store).unwrap().unwrap();
        assert_eq!(a_binding["userId"], "fixture-user-a");
        fs::write(root.join("empty-A"), b"quota").unwrap();
        crate::client_accounts::exhausted(&store, &a_binding).unwrap();
        assert_eq!(list()["activeId"], c);
        let switched = crate::client_accounts::binding(&store).unwrap().unwrap();
        assert_eq!(switched["userId"], "fixture-user-c");
        assert_eq!(draft_identity(&draft()), "fixture-user-c");
        assert_eq!(draft_identity(&first_draft), "fixture-user-a");
        assert_eq!(draft_identity(&manual_draft), "fixture-user-b");
        let revision = list()["revision"].clone();
        let _ = crate::client_accounts::exhausted(&store, &a_binding);
        assert_eq!(
            list()["revision"],
            revision,
            "late event from A must not switch again"
        );
        let restored = Store::load(root.join("linger-store"));
        let restored =
            crate::client_accounts::handle(&restored, json!({"action":"list"}), false).unwrap();
        assert_eq!(restored["activeId"], c);
        assert_eq!(restored["accounts"][1]["id"], c);
        assert_eq!(restored["automatic"], true);

        fs::write(root.join("empty-B"), b"quota").unwrap();
        fs::write(root.join("empty-C"), b"quota").unwrap();
        let failure = crate::client_accounts::binding_for_model(&store, "").unwrap_err();
        assert!(failure.contains("没有已确认可用的备用工作区"));
        let exhausted = list();
        assert_eq!(exhausted["activeId"], c);
        assert_eq!(exhausted["exhausted"], true);
        assert!(exhausted["retryAt"].is_i64());
    }
}
