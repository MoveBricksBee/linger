//! Account capabilities from the installed client's read-only native protocol.
//! This host never starts/resumes a thread, sends a prompt, or changes login.
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        mpsc::{self, Receiver},
        Mutex,
    },
    time::{Duration, Instant, SystemTime},
};

const UNAVAILABLE: &str = "ChatGPT 原生模型目录不可用";
const TIMEOUT: &str = "ChatGPT 模型列表读取超时，请检查网络和代理节点后重试";
pub(super) const SIGNED_OUT: &str = "ChatGPT 未登录，请在官方客户端登录后刷新模型列表";
pub(super) const ACCOUNT_CHANGED: &str = "ChatGPT 账户正在切换，请稍后刷新模型列表";

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct AccountRevision {
    home: PathBuf,
    auth: (SystemTime, u64),
    config: Option<(SystemTime, u64)>,
}

// Read file metadata only. Do not read, copy or export login credentials.
pub(super) fn account_revision(home: &Path) -> Option<AccountRevision> {
    let stamp = |path: &Path| -> Option<(SystemTime, u64)> {
        let meta = fs::metadata(path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    };
    Some(AccountRevision {
        home: home.to_owned(),
        auth: stamp(&home.join("auth.json"))?,
        config: match fs::metadata(home.join("config.toml")) {
            Ok(_) => Some(stamp(&home.join("config.toml"))?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return None,
        },
    })
}

pub(super) fn current_account_revision() -> Option<AccountRevision> {
    let home = std::env::var_os("CODEX_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(|p| PathBuf::from(p).join(".codex")));
    home.as_deref().and_then(account_revision)
}

struct CatalogCache {
    revision: AccountRevision,
    at: Instant,
    value: Value,
}

fn cached(cache: Option<&CatalogCache>, revision: Option<&AccountRevision>) -> Option<Value> {
    let cache = cache?;
    if Some(&cache.revision) != revision || cache.at.elapsed() >= Duration::from_secs(30) {
        return None;
    }
    Some(cache.value.clone())
}

struct Reader {
    child: Child,
    input: Option<ChildStdin>,
    incoming: Receiver<Value>,
    deadline: Instant,
    sequence: u64,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.input.take();
        // Only our auxiliary read host, never the user's desktop/agent process.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Reader {
    fn start(command: &mut Command) -> Result<Self, String> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let child = command.spawn().map_err(|_| UNAVAILABLE)?;
        let (sender, incoming) = mpsc::sync_channel(64);
        let mut reader = Self {
            child,
            input: None,
            incoming,
            // Discovery itself can take 15s. Leave room for one account/read
            // recovery and the catalog, while bounding the entire reader.
            deadline: Instant::now() + Duration::from_secs(45),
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
                "name":"linger_models", "title":"Linger models", "version":"1"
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
        if !matches!(method, "initialize" | "account/read" | "model/list" | "config/read") {
            return Err("ChatGPT 模型目录仅允许只读请求".into());
        }
        self.sequence += 1;
        let id = self.sequence;
        self.write(&json!({"id":id,"method":method,"params":params}))?;
        let deadline = self.deadline.min(Instant::now() + Duration::from_secs(20));
        loop {
            let timeout = deadline
                .checked_duration_since(Instant::now())
                .ok_or(TIMEOUT)?;
            let value = self
                .incoming
                .recv_timeout(timeout)
                .map_err(|error| match error {
                    mpsc::RecvTimeoutError::Timeout => TIMEOUT,
                    _ => UNAVAILABLE,
                })?;
            if !value["method"].is_null() && !value["id"].is_null() {
                self.write(&json!({"id":value["id"],"error":{
                    "code":-32601,"message":"Read-only model catalog client"
                }}))?;
            } else if value["id"].as_u64() == Some(id) {
                if !value["error"].is_null() {
                    let message = value["error"]["message"].as_str().unwrap_or("");
                    return Err(super::chatgpt_errors::workspace_routing_hint(message).unwrap_or(UNAVAILABLE).into());
                }
                return Ok(value["result"].clone());
            }
        }
    }
}

fn unavailable(value: &Value) -> bool {
    value["hidden"] == true
        || value["disabled"] == true
        || value["isDisabled"] == true
        || value["isLocked"] == true
        || value["disabledReason"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
}

fn normalize(rows: &[Value]) -> Result<Value, String> {
    let mut models = Vec::new();
    for row in rows.iter().filter(|row| !unavailable(row)) {
        let Some(id) = row["model"]
            .as_str()
            .or_else(|| row["id"].as_str())
            .filter(|id| !id.trim().is_empty())
        else {
            continue;
        };
        if models.iter().any(|row: &Value| row["id"] == id) {
            continue;
        }
        let efforts: Vec<Value> = row["supportedReasoningEfforts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| !unavailable(entry))
            .filter_map(|entry| {
                let id = entry["reasoningEffort"]
                    .as_str()
                    .filter(|id| !id.is_empty())?;
                let label = entry["label"].as_str().or_else(|| entry["displayName"].as_str())
                    .or_else(|| entry["name"].as_str()).filter(|s| !s.is_empty()).unwrap_or(id);
                Some(json!({"id":id,"label":label,"default":row["defaultReasoningEffort"] == id}))
            })
            .collect();
        let mut tiers = Vec::new();
        // A null default is the native protocol's explicit standard tier.
        // Missing tier metadata does not establish any speed choices.
        if row.get("defaultServiceTier").is_some_and(Value::is_null)
            && !row["serviceTiers"].as_array().is_some_and(|rows| rows.iter().any(|tier| tier["id"] == "standard")) {
            tiers.push(json!({"value":"standard","label":"standard","default":true}));
        }
        for tier in row["serviceTiers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|tier| !unavailable(tier))
        {
            let Some(id) = tier["id"]
                .as_str()
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            if tiers.iter().any(|tier| tier["value"] == id) {
                continue;
            }
            // Usage/speed multipliers in catalog descriptions are not live picker evidence.
            tiers.push(json!({"value":id,"label":tier["label"].as_str().or_else(||tier["name"].as_str()).filter(|s| !s.is_empty()).unwrap_or(id),
                "default":row["defaultServiceTier"] == id}));
        }
        let params = if tiers.is_empty() { json!([]) } else { json!([{"id":"serviceTier","name":"速度","values":tiers}]) };
        models.push(json!({"id":id,"label":row["displayName"].as_str().filter(|s| !s.is_empty()).unwrap_or(id),
            "efforts":efforts,"params":params}));
    }
    if models.is_empty() {
        return Err("ChatGPT 当前账户没有返回可用模型，请稍后刷新".into());
    }
    let default_model = rows.iter().find(|row| row["isDefault"] == true && !unavailable(row))
        .and_then(|row| row["model"].as_str().or_else(|| row["id"].as_str())).unwrap_or("");
    Ok(json!({"ok":true,"engine":"chatgpt","models":models,"defaultModel":default_model,
        "source":"native","sourceRevision":2,"model":"","effort":"","serviceTier":"",
        "applied":false,"pending":false,
        "note":"已读取当前账户可用模型；所选设置将在客户端连接后应用并确认"}))
}

/// Presentation comes from the installed client's locale/picker, while allowed
/// values and order remain those of the selected transport's native catalog.
pub(super) fn with_client_presentation(mut catalog: Value, client: &Value) -> Value {
    if client["source"] != "desktop" || client["cached"] == true { return catalog; }
    if let Some(rows) = catalog["models"].as_array_mut() {
        for row in rows {
            let displayed = client["models"].as_array().and_then(|rows| rows.iter().find(|item| item["id"] == row["id"]));
            if let Some(label) = displayed.and_then(|item| item["label"].as_str()) { row["label"] = json!(label); }
            if let Some(efforts) = row["efforts"].as_array_mut() {
                for effort in efforts {
                    let id = effort["id"].as_str().unwrap_or("");
                    let label = client["effortLabels"].get(id).and_then(Value::as_str)
                        .or_else(|| displayed.and_then(|item| item["efforts"].as_array())
                            .and_then(|rows| rows.iter().find(|item| item["id"] == id))
                            .and_then(|item| item["label"].as_str()));
                    if let Some(label) = label { effort["label"] = json!(label); }
                }
            }
            if let Some(params) = row["params"].as_array_mut() {
                for param in params {
                    let source = displayed.and_then(|item| item["params"].as_array())
                        .and_then(|defs| defs.iter().find(|item| item["id"] == param["id"]));
                    if let Some(name) = source.and_then(|item| item["name"].as_str()) { param["name"] = json!(name); }
                    if let Some(values) = param["values"].as_array_mut() {
                        for value in values {
                            if let Some(option) = source.and_then(|item| item["values"].as_array())
                                .and_then(|values| values.iter().find(|item| item["value"] == value["value"])) {
                                for key in ["label", "description", "speedMultiplier"] {
                                    if let Some(text) = option.get(key) { value[key] = text.clone(); }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    catalog["presentationSource"] = json!("desktop");
    catalog
}

pub(super) fn read_with(
    mut request: impl FnMut(&str, Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let account = super::chatgpt_errors::read_account(||request("account/read", json!({"refreshToken":false})))?;
    if super::chatgpt_auth::local_auth(&account).is_none() {
        return Err(SIGNED_OUT.into());
    }
    let mut rows = Vec::new();
    let mut cursor = Value::Null;
    let mut seen = std::collections::HashSet::new();
    loop {
        let page = request(
            "model/list",
            json!({"includeHidden":false,"cursor":cursor,"limit":100}),
        )?;
        let data = page["data"].as_array().ok_or(UNAVAILABLE)?;
        if rows.len() + data.len() > 1024 {
            return Err(UNAVAILABLE.into());
        }
        rows.extend(data.iter().cloned());
        let Some(next) = page["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
            break;
        };
        if seen.len() >= 16 || !seen.insert(next.to_owned()) {
            return Err(UNAVAILABLE.into());
        }
        cursor = json!(next);
    }
    let after = super::chatgpt_errors::read_account(||request("account/read", json!({"refreshToken":false})))?;
    if super::chatgpt_auth::local_auth(&after).is_none() {
        return Err(SIGNED_OUT.into());
    }
    if after["account"] != account["account"] {
        return Err(ACCOUNT_CHANGED.into());
    }
    normalize(&rows)
}

pub(super) fn default_model() -> Result<String, String> {
    let executable = super::chatgpt_desktop::native_engine_exe()?;
    let mut command = Command::new(executable);
    command.args(["app-server", "--listen", "stdio://"]);
    let mut reader = Reader::start(&mut command)?;
    let account=super::chatgpt_errors::read_account(||reader.request("account/read",json!({"refreshToken":false})))?;
    if super::chatgpt_auth::local_auth(&account).is_none() {return Err(SIGNED_OUT.into());}
    let config=reader.request("config/read",json!({"includeLayers":false}))?;
    config["config"]["model"].as_str().filter(|s|!s.is_empty()).map(str::to_owned).ok_or_else(||"无法确定当前默认模型，请明确选择模型".into())
}

pub(super) fn read() -> Result<Value, String> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        static CACHE: Mutex<Option<CatalogCache>> = Mutex::new(None);
        let revision = current_account_revision();
        let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(value) = cached(cache.as_ref(), revision.as_ref()) {
            return Ok(value);
        }
        *cache = None;
        let executable = super::chatgpt_desktop::native_engine_exe()?;
        let mut command = Command::new(executable);
        command.args(["app-server", "--listen", "stdio://"]);
        let mut reader = Reader::start(&mut command)?;
        let value = read_with(|method, params| reader.request(method, params))?;
        if revision != current_account_revision() {
            return Err(ACCOUNT_CHANGED.into());
        }
        if let Some(revision) = revision {
            *cache = Some(CatalogCache {
                revision,
                at: Instant::now(),
                value: value.clone(),
            });
        }
        Ok(value)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err(UNAVAILABLE.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_cache_expires_and_invalidates_on_login_or_config_changes() {
        let root = std::env::temp_dir().join(format!(
            "linger-model-cache-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        fs::create_dir_all(&root).unwrap();
        assert!(account_revision(&root).is_none());
        fs::write(root.join("auth.json"), b"fixture").unwrap();
        let revision = account_revision(&root).unwrap();
        let mut cache = CatalogCache {
            revision: revision.clone(),
            at: Instant::now(),
            value: json!({"models":[{"id":"a"}]}),
        };
        assert!(cached(Some(&cache), Some(&revision)).is_some());
        assert!(cached(Some(&cache), None).is_none());
        assert!(cached(None, Some(&revision)).is_none());
        fs::write(root.join("config.toml"), b"fixture").unwrap();
        assert!(cached(Some(&cache), account_revision(&root).as_ref()).is_none());
        fs::remove_file(root.join("config.toml")).unwrap();
        fs::write(root.join("auth.json"), b"other-account-fixture").unwrap();
        assert!(cached(Some(&cache), account_revision(&root).as_ref()).is_none());
        cache.at = Instant::now() - Duration::from_secs(31);
        assert!(cached(Some(&cache), Some(&revision)).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn native_capabilities_filter_restrictions_and_never_claim_picker_selection() {
        let result = normalize(&[
            json!({"model":"a","displayName":"Model A","isDefault":true,"defaultReasoningEffort":"high","defaultServiceTier":null,
                "supportedReasoningEfforts":[{"reasoningEffort":"high"},{"reasoningEffort":"ultra","disabled":true}],
                "serviceTiers":[{"id":"priority","name":"Fast","description":"stale 2x usage","speedMultiplier":9},
                    {"id":"blocked","isLocked":true}]}),
            json!({"id":"hidden","hidden":true}),json!({"id":"locked","isLocked":true}),
            json!({"id":"disabled","disabledReason":"upgrade"}),json!({"id":""}),json!({"id":"a"}),
        ]).unwrap();
        assert_eq!(result["models"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["models"][0]["efforts"],
            json!([{"id":"high","label":"high","default":true}])
        );
        assert_eq!(
            result["models"][0]["params"][0]["values"],
            json!([
            {"value":"standard","label":"standard","default":true},{"value":"priority","label":"Fast","default":false}])
        );
        assert_eq!(result["model"], "");
        assert_eq!(result["applied"], false);
        assert!(result.get("threadId").is_none());
        assert!(result.get("catalogError").is_none());
        assert!(normalize(&[]).is_err());
        let missing = normalize(&[json!({"id":"unadvertised"})]).unwrap();
        assert_eq!(missing["models"][0]["efforts"],json!([]));
        assert_eq!(missing["models"][0]["params"],json!([]));
    }

    #[test]
    fn native_catalog_uses_client_labels_without_borrowing_its_capabilities() {
        let native = normalize(&[json!({"id":"a","isDefault":true,"defaultServiceTier":null,
            "supportedReasoningEfforts":[{"reasoningEffort":"low"},{"reasoningEffort":"max","label":"Native Max"}],
            "serviceTiers":[{"id":"priority","name":"Fast"}]})]).unwrap();
        let client = json!({"source":"desktop","effortLabels":{"low":"轻度","max":"Max","ultra":"Ultra"},
            "models":[{"id":"a","label":"Client A","efforts":[],"params":[{"id":"serviceTier","name":"原生速度","values":[
                {"value":"standard","label":"标准"},{"value":"priority","label":"快速","description":"原生速度说明"},
                {"value":"unavailable","label":"不可借用"}]}]}]});
        let result = with_client_presentation(native.clone(),&client);
        assert_eq!(result["defaultModel"],"a");
        assert_eq!(result["models"][0]["label"],"Client A");
        assert_eq!(result["models"][0]["efforts"],json!([
            {"id":"low","label":"轻度","default":false},{"id":"max","label":"Max","default":false}]));
        assert_eq!(result["models"][0]["params"][0]["values"].as_array().unwrap().len(),2);
        assert_eq!(result["models"][0]["params"][0]["values"][1]["label"],"快速");
        assert_eq!(result["models"][0]["params"][0]["values"][1]["description"],"原生速度说明");
        assert_eq!(with_client_presentation(native.clone(),&json!({"source":"cached"})),native);
    }

    #[test]
    fn native_catalog_paginates_checks_account_and_only_requests_metadata() {
        let mut calls = Vec::new();
        let value = read_with(|method, params| {
            calls.push(method.to_owned());
            match method {
                "account/read" => {
                    assert_eq!(params["refreshToken"], false);
                    Ok(json!({"account":{"type":"chatgpt","email":"fixture@example.test"}}))
                }
                "model/list" => {
                    assert_eq!(params["includeHidden"], false);
                    Ok(if params["cursor"].is_null() {
                        json!({"data":[{"id":"a"}],"nextCursor":"second"})
                    } else {
                        assert_eq!(params["cursor"], "second");
                        json!({"data":[{"id":"b"}],"nextCursor":null})
                    })
                }
                _ => panic!("unexpected mutating request: {method}"),
            }
        })
        .unwrap();
        assert_eq!(
            calls,
            ["account/read", "model/list", "model/list", "account/read"]
        );
        assert_eq!(value["models"].as_array().unwrap().len(), 2);
        assert!(!value.to_string().contains("fixture@example.test"));
        for changed in [
            Value::Null,
            json!({"type":"apiKey"}),
            json!({"type":"chatgpt","email":"other"}),
        ] {
            let mut reads = 0;
            assert!(read_with(|method, _| {
                if method == "model/list" { return Ok(json!({"data":[{"id":"a"}]})); }
                reads += 1;
                Ok(json!({"account":if reads == 1 { json!({"type":"chatgpt","email":"original"}) } else { changed.clone() }}))
            }).is_err());
        }
        assert!(read_with(|method, _| Ok(if method == "account/read" {
            json!({"account":{"type":"chatgpt"}})
        } else {
            json!({"data":[],"nextCursor":"loop"})
        }))
        .is_err());
        assert_eq!(
            read_with(|_, _| Ok(json!({"account":null}))).unwrap_err(),
            SIGNED_OUT
        );
    }

    #[test]
    fn api_key_catalog_is_available_and_mode_changes_are_rejected() {
        let mut reads = 0;
        let catalog = read_with(|method, _| match method {
            "account/read" => { reads += 1; Ok(json!({"account":{"type":"apiKey"},"requiresOpenaiAuth":true})) },
            "model/list" => Ok(json!({"data":[{"id":"fixture-model"}],"nextCursor":null})),
            _ => panic!("unexpected request: {method}"),
        }).unwrap();
        assert_eq!(reads, 2);
        assert_eq!(catalog["models"][0]["id"], "fixture-model");
        let mut reads = 0;
        let error = read_with(|method, _| {
            if method == "model/list" { return Ok(json!({"data":[{"id":"a"}]})); }
            reads += 1;
            Ok(json!({"account":{"type":if reads == 1 { "apiKey" } else { "chatgpt" }}}))
        }).unwrap_err();
        assert_eq!(error, ACCOUNT_CHANGED);
    }

    #[test]
    #[ignore = "Reads installed client account/model metadata; sends no prompts and never restarts the desktop"]
    fn installed_native_models_read_only() {
        let value = read().unwrap();
        assert!(!value["models"].as_array().unwrap().is_empty());
        assert_eq!(value["source"], "native");
        assert_eq!(value["applied"], false);
        println!(
            "Native models: {}; no prompts sent",
            value["models"].as_array().unwrap().len()
        );
    }
}
