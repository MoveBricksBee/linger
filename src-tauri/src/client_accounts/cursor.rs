use super::managed::{self, Adapter, Identity, Profile};
use super::Client;
use crate::{autochat::LingerBridge, store::Store};
use serde_json::{json, Value};
use std::{path::PathBuf, sync::OnceLock, time::{Duration, Instant}};

const CLIENT: Client = Client::Cursor;
static BRIDGE: OnceLock<LingerBridge> = OnceLock::new();
#[cfg(test)]
thread_local! { static FIXTURE_BRIDGE: std::cell::RefCell<Option<LingerBridge>> = const { std::cell::RefCell::new(None) }; }

pub(crate) const ADAPTER: Adapter = Adapter {
    register,
    observe,
    registration_label: "Cursor 登录邮箱（只有一个已登录账号时可留空）",
    login: false,
};

pub(crate) fn attach(bridge: &LingerBridge) {
    let _ = BRIDGE.set(bridge.clone());
}

fn bridge() -> Result<LingerBridge, String> {
    #[cfg(test)]
    if let Some(bridge) = FIXTURE_BRIDGE.with_borrow(Clone::clone) {
        return Ok(bridge);
    }
    BRIDGE
        .get()
        .cloned()
        .ok_or_else(|| "Cursor 本机桥尚未启动".into())
}

fn identity(bridge: &LingerBridge, target: &str) -> Result<Identity, String> {
    identity_with_timeout(bridge, target, Duration::from_secs(4))
}

fn identity_with_timeout(bridge: &LingerBridge, target: &str, timeout: Duration) -> Result<Identity, String> {
    let value = bridge
        .send_command(
            target,
            "account.identity",
            json!({}),
            Some(timeout),
        )
        .map_err(|_| "Cursor 窗口未提供账号身份，请更新 Linger 补丁并确认已登录")?;
    let key = value["key"]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or("Cursor 尚未确认登录身份")?;
    let label = value["label"]
        .as_str()
        .filter(|text| text.contains('@'))
        .ok_or("Cursor 尚未确认登录邮箱")?;
    Ok(Identity {
        key: key.into(),
        label: label.into(),
    })
}

pub(super) fn current_identity() -> Result<Identity, String> {
    let bridge = bridge()?;
    let windows = || {
        let mut windows = bridge.connected_clients();
        windows.sort_unstable();
        windows
    };
    let targets = windows();
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut account: Option<Identity> = None;
    for target in &targets {
        let time_left = deadline.checked_duration_since(Instant::now())
            .ok_or("检测 Cursor 窗口超时，请重新检测")?;
        let current = identity_with_timeout(&bridge, target, time_left.min(Duration::from_secs(4)))?;
        if account.as_ref().is_some_and(|previous| previous.key != current.key) {
            return Err("检测到多个在线 Cursor 账号，请填写要登记的邮箱".into());
        }
        account = Some(current);
    }
    if windows() != targets {
        return Err("Cursor 已连接窗口发生变化，请重新检测".into());
    }
    account.ok_or_else(|| "没有已连接的 Cursor 窗口，请确认已登录且 Linger 补丁已连接".into())
}

fn register(_: &Store, email: Option<&str>) -> Result<(Option<PathBuf>, Identity), String> {
    let bridge = bridge()?;
    let email = email.map(str::trim).filter(|value| !value.is_empty());
    let mut accounts = std::collections::BTreeMap::new();
    for client in bridge.connected_clients() {
        if let Ok(identity) = identity(&bridge, &client) {
            if email.is_none_or(|email| email.eq_ignore_ascii_case(&identity.label)) {
                accounts.insert(identity.key.clone(), identity);
            }
        }
    }
    match accounts.len() {
        1 => Ok((None, accounts.into_values().next().unwrap())),
        0 => Err("没有找到该账号的在线 Cursor 窗口，请确认已登录且 Linger 补丁已连接".into()),
        _ => Err("检测到多个在线 Cursor 账号，请填写登录邮箱，或打开要登记的工作区实例".into()),
    }
}

fn observe(_: &Store, profile: &Profile) -> Result<Identity, String> {
    let bridge = bridge()?;
    bridge
        .connected_clients()
        .iter()
        .find_map(|id| {
            identity(&bridge, id)
                .ok()
                .filter(|value| value.key == profile.identity.key)
        })
        .ok_or_else(|| "Cursor 未找到目标账号的在线窗口，当前默认账号已保留".into())
}

pub(crate) fn route_create(
    store: &Store,
    bridge: &LingerBridge,
    initial: String,
    workspace: Option<&str>,
) -> Result<(String, Option<Profile>), String> {
    let Some(profile) = managed::active_profile(store, CLIENT)? else {
        return Ok((initial, None));
    };
    if identity(bridge, &initial).is_ok_and(|id| id.key == profile.identity.key) {
        return Ok((initial, Some(profile)));
    }
    if let Some(workspace) = workspace {
        for row in bridge.client_summaries() {
            let Some(target) = row["clientId"].as_str() else {
                continue;
            };
            let matches_workspace = row["workspacePaths"][0]
                .as_str()
                .is_some_and(|path| crate::commands::same_workspace(path, workspace));
            if target != initial
                && matches_workspace
                && identity(bridge, target).is_ok_and(|id| id.key == profile.identity.key)
            {
                return Ok((target.to_owned(), Some(profile)));
            }
        }
    }
    Err("所选 Cursor 账号的实例未连接这个项目，请在对应实例打开项目".into())
}

pub(crate) fn payload(mut value: Value, profile: Option<&Profile>) -> Value {
    if let Some(profile) = profile {
        value["expectedClientAccount"] = json!(profile.identity.key);
    }
    value
}

pub(crate) fn seed<T>(
    store: &Store,
    profile: Option<&Profile>,
    id: &str,
    save: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    if let Some(profile) = profile {
        return managed::bind_session(store, CLIENT, profile, id, save);
    }
    save()
}

pub(crate) fn session_profile(store: &Store, id: &str) -> Result<Option<Profile>, String> {
    managed::session_profile(store, CLIENT, id)
}

pub(crate) fn verify_session(
    bridge: &LingerBridge,
    composer: &str,
    profile: &Profile,
) -> Result<(), String> {
    let client = crate::autochat::session_resume::resolve_submit_client(bridge, composer)?;
    managed::verify_identity(CLIENT, profile, identity(bridge, &client)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
        thread,
    };

    type Calls = Arc<Mutex<Vec<(String, String)>>>;

    struct Peer {
        email: Arc<Mutex<String>>,
        calls: Calls,
        done: Arc<AtomicBool>,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl Peer {
        fn start(
            bridge: &LingerBridge,
            window: &str,
            email: &str,
            workspace: &str,
            composer: &str,
        ) -> Self {
            bridge.heartbeat(&json!({"clientId":window,"workspacePaths":[workspace]}));
            let (_, commands) = bridge.register_sse(window);
            let mut peer = Self {
                email: Arc::new(Mutex::new(email.to_owned())),
                calls: Arc::new(Mutex::new(Vec::new())),
                done: Arc::new(AtomicBool::new(false)),
                worker: None,
            };
            let (bridge, window, composer, email, calls, done) = (
                bridge.clone(),
                window.to_owned(),
                composer.to_owned(),
                peer.email.clone(),
                peer.calls.clone(),
                peer.done.clone(),
            );
            peer.worker = Some(thread::spawn(move || {
                while !done.load(Ordering::Acquire) {
                    let Ok(frame) = commands.recv_timeout(Duration::from_millis(30)) else {
                        continue;
                    };
                    let data = frame
                        .lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .unwrap();
                    let command: Value = serde_json::from_str(data).unwrap();
                    let method = command["cmd"].as_str().unwrap();
                    let current = email.lock().unwrap().clone();
                    let key = json!([current, null]).to_string();
                    let payload = &command["payload"];
                    if matches!(method, "composer.create" | "composer.submit")
                        && payload["expectedClientAccount"] != key
                    {
                        bridge.resolve_result(
                            &json!({"id":command["id"],"ok":false,"error":"身份不匹配"}),
                        );
                        continue;
                    }
                    let result = match method {
                        "account.identity" => json!({"key":key,"label":current}),
                        "composer.create" => {
                            bridge.set_composer_state(
                                &json!({"clientId":window,"composers":[{"composerId":composer}]}),
                            );
                            calls
                                .lock()
                                .unwrap()
                                .push((method.into(), composer.clone()));
                            json!({"composerId":composer})
                        }
                        "composer.getStatus" => json!({"lingerIsComposerRunning":false}),
                        "composer.submit" => {
                            assert_eq!(payload["composerId"], composer);
                            calls
                                .lock()
                                .unwrap()
                                .push((method.into(), composer.clone()));
                            json!({"accepted":true})
                        }
                        _ => panic!("Unexpected Cursor command {method}"),
                    };
                    bridge.resolve_result(&json!({"id":command["id"],"ok":true,"result":result}));
                }
            }));
            peer
        }
    }

    impl Drop for Peer {
        fn drop(&mut self) {
            self.done.store(true, Ordering::Release);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    #[test]
    fn client_accounts_managed_cursor_execution() {
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                FIXTURE_BRIDGE.with(|slot| {
                    slot.take();
                });
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(crate::store::gen_id("linger-cursor-account-test-"));
        let cleanup = Cleanup(root);
        let project = cleanup.0.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let workspace = project.to_str().unwrap();
        let data = cleanup.0.join("store");
        let store = Store::load(data.clone());
        let bridge = LingerBridge::default();
        FIXTURE_BRIDGE.with(|slot| {
            slot.replace(Some(bridge.clone()));
        });
        let old = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let new = "bbbbbbbb-cccc-dddd-eeee-ffffffffffff";
        let peer_a = Peer::start(&bridge, "workbench-a", "a@example.invalid", workspace, old);
        let request = |store: &Store, command, desktop| {
            crate::client_accounts::handle(store, command, desktop)
        };
        let list = |store: &Store| {
            request(store, json!({"clientId":"cursor","action":"list"}), true).unwrap()
        };
        let detect = || request(&store, json!({
            "clientId":"cursor","action":"detectCurrent","revision":list(&store)["revision"]
        }), true).unwrap();
        let first = detect();
        assert_eq!(first["status"], "available");
        let added = request(&store, json!({
            "clientId":"cursor","action":"registerCurrent","revision":first["revision"],
            "candidateId":first["candidateId"],
        }), true).unwrap();
        let a = added["currentId"].clone();
        assert_eq!(detect()["currentId"], a);
        let peer_b = Peer::start(&bridge, "workbench-b", "b@example.invalid", workspace, new);
        assert_eq!(detect()["status"], "unavailable");
        let register = |email| {
            request(
                &store,
                json!({"clientId":"cursor","action":"register",
            "path":email,"revision":list(&store)["revision"]}),
                true,
            )
            .unwrap()
        };
        let b = register("b@example.invalid")["accounts"][1]["id"].clone();
        let select = |id: &Value| {
            request(
                &store,
                json!({"clientId":"cursor","action":"select",
            "id":id,"revision":list(&store)["revision"]}),
                false,
            )
        };
        assert_eq!(select(&a).unwrap()["activeId"], a);
        let create = || {
            crate::commands::create_group_session(&store, &bridge, workspace, Some("workbench-a"))
                .unwrap()["sessionId"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(create(), old);
        *peer_b.email.lock().unwrap() = "other@example.invalid".into();
        let before = list(&store);
        assert!(select(&b).is_err());
        assert_eq!(list(&store), before);
        *peer_b.email.lock().unwrap() = "b@example.invalid".into();
        assert_eq!(select(&b).unwrap()["activeId"], b);
        assert_eq!(create(), new);
        assert_eq!(session_profile(&store, old).unwrap().unwrap().id, a);
        assert_eq!(session_profile(&store, new).unwrap().unwrap().id, b);
        drop(store);

        let reopened = Store::load(data);
        assert_eq!(list(&reopened)["activeId"], b);
        let wait = crate::wait::WaitState::default();
        let send = |id| {
            crate::commands::resolve_or_resume_and_append(
                &reopened,
                &wait,
                &bridge,
                id,
                "fixture prompt".into(),
                Vec::new(),
            )
        };
        assert_eq!(send(old).unwrap(), true);
        assert_eq!(send(new).unwrap(), true);
        *peer_a.email.lock().unwrap() = "wrong@example.invalid".into();
        assert!(send(old).is_err());
        for (peer, id) in [(&peer_a, old), (&peer_b, new)] {
            let calls = peer.calls.lock().unwrap();
            assert_eq!(
                calls.as_slice(),
                &[
                    ("composer.create".to_owned(), id.to_owned()),
                    ("composer.submit".to_owned(), id.to_owned())
                ]
            );
        }
    }
}
