//! Per-process native permission profiles. Never edits the user's configuration or login.
use super::{
    native_rpc::{self, Rpc},
    quality, Result,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
#[cfg(windows)]
use std::process::Command;

pub(super) const EXECUTION_PROFILE: &str = if cfg!(target_os = "macos") {
    "macos-native-seatbelt-local"
} else {
    "windows-native-mxc-local"
};

pub(super) const SUPPORTED: bool = cfg!(any(windows, target_os = "macos"));
#[derive(Clone)]
pub(super) struct Environment {
    pub executable: PathBuf,
    pub node: PathBuf,
    pub tools: PathBuf,
    pub control: PathBuf,
    pub executable_hash: String,
    pub node_hash: String,
    pub shell: PathBuf,
    pub shell_hash: String,
    pub account_hash: String,
    pub model: String,
    pub base_overrides: Vec<String>,
}
pub(super) fn file_hash(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() > 512 * 1024 * 1024 {
        return Err("team_native_tool_size".into());
    }
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub(super) fn display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    return raw.strip_prefix(r"\\?\").unwrap_or(&raw).replace('\\', "/");
    #[cfg(not(windows))]
    raw.into_owned()
}
#[cfg(windows)]
fn hidden(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x08000000);
}
fn installed() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let mut command = Command::new("powershell.exe");
        hidden(&mut command);
        let result=command.args(["-NoProfile","-NonInteractive","-Command","[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);$p=Get-AppxPackage -Name OpenAI.Codex | Select-Object -First 1;if($p){Join-Path $p.InstallLocation 'app\\resources\\codex.exe'}"]).output().map_err(|e|e.to_string())?;
        let path = PathBuf::from(
            String::from_utf8_lossy(&result.stdout)
                .trim()
                .trim_start_matches('\u{feff}'),
        );
        if result.status.success() && path.is_file() {
            return fs::canonicalize(path).map_err(|e| e.to_string());
        }
        Err("team_native_client_not_installed".into())
    }
    #[cfg(target_os = "macos")]
    return crate::platforms::chatgpt_desktop::native_engine_exe()?.canonicalize()
        .map_err(|e| e.to_string());
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err("team_native_platform_not_certified".into())
    }
}

fn local_tools(executable: &Path, control: &Path) -> Result<(PathBuf, PathBuf)> {
    #[cfg(windows)]
    {
        let fallback = executable.parent().ok_or("team_native_layout")?.join("cua_node/bin/node.exe");
        let mut node_query = Command::new("where.exe");
        hidden(&mut node_query);
        let source = node_query.arg("node.exe").current_dir(control).output().ok()
            .filter(|r| r.status.success())
            .and_then(|r| {
                String::from_utf8_lossy(&r.stdout).lines().map(str::trim).map(PathBuf::from)
                    .find(|p| p.is_file() && p.metadata().map(|m| m.len() > 1024 * 1024).unwrap_or(false))
            }).unwrap_or(fallback);
        let mut shell_query = Command::new("where.exe");
        hidden(&mut shell_query);
        let shell_result = shell_query.arg("pwsh.exe").current_dir(control).output()
            .map_err(|_| "team_native_shell_missing")?;
        let shell = String::from_utf8_lossy(&shell_result.stdout).lines().map(str::trim)
            .map(PathBuf::from).find(|p| p.is_file()).ok_or("team_native_shell_missing")?;
        Ok((source, shell))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (executable, control);
        Ok((crate::platforms::chatgpt_desktop::native_node_exe()?, PathBuf::from("/bin/sh")))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (executable, control);
        Err("team_native_platform_not_certified".into())
    }
}
impl Environment {
    pub(super) fn discover(data_root: &Path) -> Result<Self> {
        fs::create_dir_all(data_root.join("native-control")).map_err(|e| e.to_string())?;
        let control =
            fs::canonicalize(data_root.join("native-control")).map_err(|e| e.to_string())?;
        let executable = installed()?;
        let executable_hash = file_hash(&executable)?;
        let (source, shell) = local_tools(&executable, &control)?;
        let source = fs::canonicalize(source).map_err(|_| "team_native_node_missing")?;
        let node_hash = file_hash(&source)?;
        let tools = control.join("tools").join(&node_hash);
        fs::create_dir_all(&tools).map_err(|e| e.to_string())?;
        let node = tools.join(if cfg!(windows) { "node.exe" } else { "node" });
        if !node.exists() {
            let staging = tools.join(crate::store::gen_id(".preparing-node-"));
            let installed = (|| -> Result<()> {
                let mut input = fs::File::open(&source).map_err(|e| e.to_string())?;
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(target_os = "macos")]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o700);
                }
                let mut output = options.open(&staging).map_err(|e| e.to_string())?;
                std::io::copy(&mut input, &mut output).map_err(|e| e.to_string())?;
                output.sync_all().map_err(|e| e.to_string())?;
                drop(output);
                if file_hash(&staging)? != node_hash || file_hash(&source)? != node_hash {
                    return Err("team_native_tool_changed".into());
                }
                fs::rename(&staging, &node).map_err(|e| e.to_string())
            })();
            if let Err(error) = installed {
                let _ = fs::remove_file(&staging);
                if !file_hash(&node).is_ok_and(|hash| hash == node_hash) {
                    return Err(error);
                }
            }
        }
        if file_hash(&node)? != node_hash {
            return Err("team_native_tool_changed".into());
        }
        let tools = fs::canonicalize(tools).map_err(|e| e.to_string())?;
        let node = fs::canonicalize(node).map_err(|e| e.to_string())?;
        let shell = fs::canonicalize(shell).map_err(|_| "team_native_shell_missing")?;
        let shell_hash = file_hash(&shell)?;
        let mut rpc = Rpc::start(&executable, &control, &[])?;
        let account = rpc.request(
            "account/read",
            json!({"refreshToken":false}),
            Duration::from_secs(10),
        )?;
        if account["account"]["type"] != "chatgpt" {
            return Err("team_native_chatgpt_login_required".into());
        }
        let account_hash = quality::fingerprint(&account["account"])?;
        let config = rpc.request(
            "config/read",
            json!({"includeLayers":false}),
            Duration::from_secs(10),
        )?;
        let mut server_overrides = Vec::new();
        if let Some(entries) = config["config"]["mcp_servers"].as_object() {
            for name in entries.keys() {
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err("team_native_mcp_name_unsupported".into());
                }
                server_overrides.push(format!("mcp_servers.{name}.enabled=false"));
            }
        }
        let model = config["config"]["model"].as_str().unwrap_or("").to_string();
        rpc.stop()?;
        let mut base_overrides = vec![
            #[cfg(windows)]
            "windows.sandbox=\"mxc\"".into(),
            "web_search=\"disabled\"".into(),
            "notify=[]".into(),
            "allow_login_shell=false".into(),
            "project_doc_max_bytes=0".into(),
            "shell_environment_policy.inherit=\"core\"".into(),
            "shell_environment_policy.exclude=[\"*KEY*\",\"*TOKEN*\",\"*SECRET*\"]".into(),
        ];
        base_overrides.extend(server_overrides);
        for feature in [
            "multi_agent",
            "multi_agent_v2",
            "apps",
            "plugins",
            "browser_use",
            "browser_use_external",
            "browser_use_full_cdp_access",
            "computer_use",
            "in_app_browser",
            "hooks",
            "memories",
            "skill_mcp_dependency_install",
            "skill_search",
            "shell_snapshot",
        ] {
            base_overrides.push(format!("features.{feature}=false"));
        }
        base_overrides.push("features.skip_host_skill_discovery=true".into());
        Ok(Self {
            executable,
            node,
            tools,
            control,
            executable_hash,
            node_hash,
            shell,
            shell_hash,
            account_hash,
            model,
            base_overrides,
        })
    }
    pub(super) fn profiles(
        &self,
        read: &[PathBuf],
        write: &[PathBuf],
        temp: &Path,
        loopback: bool,
    ) -> Result<Value> {
        // Root deny already excludes ungranted temporary locations. A :tmpdir deny
        // aliases the explicit TEMP below and overrides its write grant on MXC.
        let mut files = Map::from_iter([
            (":root".into(), json!("deny")),
            (":minimal".into(), json!("read")),
            (":slash_tmp".into(), json!("deny")),
        ]);
        files.insert(display_path(&self.tools), json!("read"));
        #[cfg(target_os = "macos")]
        files.insert("/System/Library/OpenSSL".into(), json!("read"));
        files.insert(
            display_path(self.shell.parent().ok_or("team_native_shell_missing")?),
            json!("read"),
        );
        for path in read {
            let path = fs::canonicalize(path).map_err(|e| e.to_string())?;
            files.insert(display_path(&path), json!("read"));
        }
        for path in write {
            let path = if path.exists() {
                fs::canonicalize(path).map_err(|e| e.to_string())?
            } else {
                path.clone()
            };
            if !path.is_absolute()
                || path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err("team_native_scope".into());
            }
            files.insert(display_path(&path), json!("write"));
        }
        fs::create_dir_all(temp).map_err(|e| e.to_string())?;
        let temp = fs::canonicalize(temp).map_err(|e| e.to_string())?;
        files.insert(display_path(&temp), json!("write"));
        let network = if loopback {
            json!({"enabled":true,"allow_local_binding":true,"allow_upstream_proxy":false,"domains":{"127.0.0.1":"allow","localhost":"allow"},"proxy_url":"http://127.0.0.1:0","socks_url":"http://127.0.0.1:0"})
        } else {
            json!({"enabled":false})
        };
        Ok(json!({"linger_role":{"filesystem":files,"network":network}}))
    }
    pub(super) fn rpc(
        &self,
        read: &[PathBuf],
        write: &[PathBuf],
        temp: &Path,
        loopback: bool,
    ) -> Result<Rpc> {
        if file_hash(&self.executable)? != self.executable_hash
            || file_hash(&self.node)? != self.node_hash
            || file_hash(&self.shell)? != self.shell_hash
        {
            return Err("team_native_tool_changed".into());
        }
        let mut options = self.base_overrides.clone();
        let mut profiles = self.profiles(read, write, temp, loopback)?;
        for root in read {
            for (relative, access) in [
                (".codex", "deny"),
                (".git", "deny"),
                (".linger-manifest.json", "read"),
            ] {
                profiles["linger_role"]["filesystem"][display_path(&root.join(relative))] =
                    json!(access);
            }
        }
        options.push(format!("permissions={}", native_rpc::toml(&profiles)?));
        options.push("default_permissions=\"linger_role\"".into());
        options.push("shell_environment_policy.set.NODE_OPTIONS=\"--preserve-symlinks --preserve-symlinks-main\"".into());
        #[cfg(windows)]
        let system =
            PathBuf::from(std::env::var_os("SystemRoot").ok_or("team_native_windows_missing")?);
        #[cfg(windows)]
        let path = [
            self.tools.clone(),
            self.shell
                .parent()
                .ok_or("team_native_shell_missing")?
                .to_path_buf(),
            system.join("System32"),
            system.join("System32/WindowsPowerShell/v1.0"),
        ]
        .iter()
        .map(|p| display_path(p))
        .collect::<Vec<_>>()
        .join(";");
        #[cfg(not(windows))]
        let path = format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", display_path(&self.tools));
        options.push(format!(
            "shell_environment_policy.set.PATH={}",
            native_rpc::toml(&json!(path))?
        ));
        for (key, value) in [
            (
                "LINGER_CANDIDATE",
                read.first().map(|p| display_path(p)).unwrap_or_default(),
            ),
            ("LINGER_TEST_TEMP", display_path(temp)),
            ("TEMP", display_path(temp)),
            ("TMP", display_path(temp)),
            #[cfg(target_os = "macos")]
            ("TMPDIR", display_path(temp)),
        ] {
            options.push(format!(
                "shell_environment_policy.set.{key}={}",
                native_rpc::toml(&json!(value))?
            ));
        }
        if loopback {
            options.push("features.network_proxy=true".into());
        }
        fs::write(
            temp.join("native-options.json"),
            serde_json::to_vec_pretty(&options).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let mut rpc = Rpc::start(&self.executable, &self.control, &options)?;
        let account = rpc.request(
            "account/read",
            json!({"refreshToken":false}),
            Duration::from_secs(10),
        )?;
        if quality::fingerprint(&account["account"])? != self.account_hash {
            return Err("team_native_account_changed".into());
        }
        let config = rpc.request(
            "config/read",
            json!({"includeLayers":false}),
            Duration::from_secs(10),
        )?;
        if config["config"]["mcp_servers"]
            .as_object()
            .is_some_and(|servers| servers.values().any(|v| v["enabled"] != false))
        {
            return Err("team_native_undeclared_mcp".into());
        }
        Ok(rpc)
    }
    pub(super) fn fingerprint(&self) -> Result<String> {
        quality::fingerprint(
            &json!({"native":self.executable_hash,"node":self.node_hash,"shell":self.shell_hash,"account":self.account_hash,"model":self.model,"recipe":if cfg!(target_os = "macos") {"linger-native-seatbelt-v1"} else {"linger-native-mxc-v6"},"controllerSources":quality::fingerprint(&[include_str!("native_env.rs"),include_str!("native_certification.rs"),include_str!("native_turn.rs"),include_str!("native_client.rs"),include_str!("native_quality.rs"),include_str!("native_engine.rs"),include_str!("native_job.rs"),include_str!("native_rpc.rs"),include_str!("native_plan.rs"),include_str!("native_service.rs"),include_str!("window_lease.rs"),include_str!("pipeline.rs"),include_str!("quality.rs"),include_str!("controller.rs"),include_str!("candidates.rs"),include_str!("delivery.rs"),include_str!("run_types.rs"),include_str!("types.rs"),include_str!("operator.rs"),include_str!("host.rs"),include_str!("commands.rs")])?,"verifierRunner":quality::fingerprint(&include_bytes!("node_verifier.cjs").as_slice())?,"overrides":self.base_overrides,"controller":env!("CARGO_PKG_VERSION")}),
        )
    }
}
