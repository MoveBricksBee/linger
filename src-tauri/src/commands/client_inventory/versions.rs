use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};

use same_file::Handle;
use semver::Version;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::{
    client_account_commands::AccountChild,
    client_accounts::{managed, Client},
    platforms::acp_cli,
    store::{now_ms, Store},
    wait::WaitState,
};

use super::{claude_versions as claude, cli_versions as cli, desktop_versions as desktop};

static MAINTENANCE: Mutex<BTreeMap<&'static str, Offer>> = Mutex::new(BTreeMap::new());
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(38);
pub(super) const UPDATE_TIMEOUT: Duration = Duration::from_secs(240);

#[derive(Debug, PartialEq, Eq)]
enum Channel {
    KiroUser,
    Claude(claude::Channel),
    OtherCli(cli::Channel),
}

impl Channel {
    fn label(&self) -> String {
        match self {
            Self::KiroUser => "Kiro 用户安装".into(),
            Self::Claude(channel) => channel.label(),
            Self::OtherCli(channel) => channel.label().into(),
        }
    }

    fn version(&self, path: &Path) -> Result<Version, String> {
        match self {
            Self::KiroUser => kiro_version(path),
            Self::Claude(_) => claude::version(path),
            Self::OtherCli(channel) => channel.client().version(path),
        }
    }

    fn matches(&self, path: &Path, version: &Version, home: Option<&Path>) -> bool {
        match self {
            Self::KiroUser => home.is_some_and(|home| user_install(path, home)),
            Self::Claude(channel) => claude::channel(path, home).as_ref() == Some(channel),
            Self::OtherCli(channel) => channel.client().channel(path, version, home).as_ref() == Some(channel),
        }
    }

    fn update_target(&self, path: &Path, installed: &Version) -> Result<Version, String> {
        match self {
            Self::KiroUser => run(path, &["update", "--check"], PROBE_TIMEOUT)
                .and_then(|out| kiro_latest(&out, installed)),
            Self::Claude(channel) => {
                let release = channel.release(installed)?;
                if let Some(detail) = release.detail {
                    return Err(detail.into());
                }
                Ok(release.version)
            }
            Self::OtherCli(channel) => channel.latest(path, installed),
        }
    }
}

struct Offer {
    path: PathBuf,
    identity: Handle,
    channel: Channel,
    installed: Version,
    latest: Version,
    checked_at: i64,
    checked: Instant,
}

impl Offer {
    fn capture(
        path: PathBuf,
        identity: Handle,
        channel: Channel,
        installed: Version,
        latest: Version,
        result: &mut Value,
    ) -> Self {
        result["canUpdate"] = json!(true);
        Self {
            path,
            identity,
            channel,
            installed,
            latest,
            checked_at: result["checkedAt"].as_i64().unwrap_or_default(),
            checked: Instant::now(),
        }
    }
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(super) fn run(path: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut cmd = crate::commands::no_window_command(path);
    capture(cmd.args(args), timeout).map(|(stdout, stderr)| stdout + "\n" + &stderr)
}

pub(super) fn capture(cmd: &mut Command, timeout: Duration) -> Result<(String, String), String> {
    let output = tempfile::tempfile().map_err(|e| e.to_string())?;
    let errors = tempfile::tempfile().map_err(|e| e.to_string())?;
    cmd.stdin(Stdio::null())
        .stdout(output.try_clone().map_err(|e| e.to_string())?)
        .stderr(errors.try_clone().map_err(|e| e.to_string())?)
        .env("NO_COLOR", "1");
    let mut child = AccountChild::spawn(cmd).map_err(|e| format!("无法启动客户端程序：{e}"))?;
    let status = child.wait_until(Instant::now() + timeout, "客户端操作超时");
    if status.is_err() && matches!(child.0.try_wait(), Ok(None)) {
        crate::host::stop_owned_child(&mut child.0);
        let _ = child.0.wait();
    }
    let status = status?;
    let read_output = |mut stream: fs::File| -> Result<String, String> {
        stream.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        stream
            .take(64 * 1024)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    let stdout = read_output(output)?;
    let stderr = read_output(errors)?;
    if !status.success() {
        let cause = stderr
            .lines()
            .rev()
            .chain(stdout.lines().rev())
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .trim();
        return Err(format!(
            "客户端操作返回 {status}。{}",
            cause.chars().take(280).collect::<String>()
        ));
    }
    Ok((stdout, stderr))
}

fn kiro_version(path: &Path) -> Result<Version, String> {
    let output = run(path, &["--version"], Duration::from_secs(8))?;
    output
        .lines()
        .find_map(|line| Version::parse(line.trim().strip_prefix("kiro-cli ")?.trim()).ok())
        .ok_or_else(|| "无法确认 Kiro CLI 版本".into())
}

fn kiro_latest(output: &str, installed: &Version) -> Result<Version, String> {
    for line in output.lines().map(str::trim) {
        if let Some(range) = line.strip_prefix("Update available: ") {
            if let Some((current, latest)) = range.split_once(" → ") {
                if Version::parse(current).is_ok_and(|version| &version == installed) {
                    if let Ok(latest) = Version::parse(latest) {
                        if latest > *installed {
                            return Ok(latest);
                        }
                    }
                }
            }
        }
        if let Some(current) = line
            .strip_prefix("You are on the current version (")
            .and_then(|s| s.strip_suffix(')'))
        {
            if Version::parse(current).is_ok_and(|version| &version == installed) {
                return Ok(installed.clone());
            }
        }
    }
    Err("Kiro CLI 未返回可核实的版本结果".into())
}

pub(super) fn selected_kiro(store: &Store) -> Result<PathBuf, String> {
    let managed = managed::active_profile(store, Client::Kiro)?.is_some();
    let path = acp_cli::kiro_program(managed);
    if !path.is_absolute() || !super::executable_file(&path) {
        return Err("未找到 Linger 会话使用的 Kiro CLI".into());
    }
    Ok(path)
}

fn user_install(path: &Path, home: &Path) -> bool {
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return false;
    }
    let target = home.join(".local/bin/kiro-cli");
    // The supported official updater writes the per-user installation. Resolve
    // directory aliases, but require the file at this location, not a symlink.
    fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_file())
        && dunce::canonicalize(&target)
            .ok()
            .zip(dunce::canonicalize(path).ok())
            .is_some_and(|(target, chosen)| target == chosen)
        && fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

pub(super) fn selected_claude() -> Result<PathBuf, String> {
    let path = acp_cli::claude_program()?;
    if !path.is_absolute() || !super::executable_file(&path) {
        return Err("未找到 Linger 会话使用的 Claude Code".into());
    }
    Ok(path)
}

fn checked_kiro(
    store: &Store,
    offers: &mut BTreeMap<&'static str, Offer>,
    detected_path: Option<&Path>,
) -> Value {
    let mut result = json!({"status":"failed","checkedAt":now_ms()});
    let path = match selected_kiro(store) {
        Ok(path) => path,
        Err(error) => {
            result["detail"] = json!(error);
            return result;
        }
    };
    if detected_path
        .is_none_or(|detected| !same_file::is_same_file(detected, &path).unwrap_or(false))
    {
        result["detail"] = json!("Linger 会话使用的程序与检测结果不同，请重新检测");
        return result;
    }
    let identity = Handle::from_path(&path).ok();
    result["path"] = json!(display_path(&path));
    let version = match kiro_version(&path) {
        Ok(version) => version,
        Err(error) => {
            result["detail"] = json!(error);
            return result;
        }
    };
    result["currentVersion"] = json!(version.to_string());
    let updater = run(&path, &["update", "--help"], Duration::from_secs(8));
    if !updater.as_ref().is_ok_and(|text| {
        text.lines()
            .any(|line| line.trim_start().starts_with("--check "))
    }) {
        result["status"] = json!("managed");
        result["detail"] = json!("此版本需通过 Kiro 官方安装渠道检查更新");
        return result;
    }
    let latest = match run(&path, &["update", "--check"], PROBE_TIMEOUT)
        .and_then(|out| kiro_latest(&out, &version))
    {
        Ok(latest) => latest,
        Err(error) => {
            result["detail"] = json!(error);
            return result;
        }
    };
    let available = latest > version;
    let checked_at = now_ms();
    result["checkedAt"] = json!(checked_at);
    result["status"] = json!(if available { "available" } else { "current" });
    result["latestVersion"] = json!(latest.to_string());
    if let Some(identity) =
        identity.filter(|_| dirs::home_dir().is_some_and(|home| user_install(&path, &home)))
    {
        result["channel"] = json!("Kiro 用户安装");
        if available {
            let offer = Offer::capture(
                path,
                identity,
                Channel::KiroUser,
                version,
                latest,
                &mut result,
            );
            offers.insert("kiro-cli", offer);
        }
    } else if available {
        result["detail"] = json!("按原安装渠道更新此程序");
    }
    result
}

fn checked_claude(
    offers: &mut BTreeMap<&'static str, Offer>,
    detected_path: Option<&Path>,
) -> Value {
    let mut result = json!({"status":"managed","checkedAt":now_ms()});
    let Ok(path) = selected_claude() else {
        result["detail"] = json!("此安装由其安装渠道更新");
        return result;
    };
    if detected_path != Some(path.as_path()) {
        result["status"] = json!("failed");
        result["detail"] = json!("Linger 会话使用的程序与检测结果不同，请重新检测");
        return result;
    }
    let identity = Handle::from_path(&path).ok();
    result["path"] = json!(display_path(&path));
    let version = match claude::version(&path) {
        Ok(version) => version,
        Err(error) => {
            result["status"] = json!("failed");
            result["detail"] = json!(error);
            return result;
        }
    };
    result["currentVersion"] = json!(version.to_string());
    let Some(channel) = claude::channel(&path, dirs::home_dir().as_deref()) else {
        result["detail"] = json!("请通过 Claude Code 的原安装渠道检查和更新");
        return result;
    };
    result["channel"] = json!(channel.label());
    let release = match channel.release(&version) {
        Ok(release) => release,
        Err(error) => {
            result["checkedAt"] = json!(now_ms());
            result["status"] = json!("failed");
            result["detail"] = json!(error);
            return result;
        }
    };
    let available = release.version > version;
    result["checkedAt"] = json!(now_ms());
    result["status"] = json!(if available { "available" } else { "current" });
    result["latestVersion"] = json!(release.version.to_string());
    if let Some(detail) = release.detail {
        result["detail"] = json!(detail);
    } else if let Some(identity) = identity.filter(|_| available) {
        if matches!(channel, claude::Channel::Native { .. }) {
            result["detail"] = json!("已发布更新的稳定版，Claude Code 会按当前频道执行更新");
            result["updateLabel"] = json!("运行官方更新");
        }
        let offer = Offer::capture(
            path,
            identity,
            Channel::Claude(channel),
            version,
            release.version,
            &mut result,
        );
        offers.insert("claude-cli", offer);
    }
    result
}

fn official_guide(id: &str) -> Option<&'static str> {
    Some(match id {
        "kiro-cli" | "kiro-desktop" => "https://kiro.dev/docs/getting-started/installation/",
        "claude-cli" => "https://code.claude.com/docs/en/setup",
        "chatgpt-desktop" => "https://chatgpt.com/download/",
        "codex-cli" => "https://github.com/openai/codex#installing-and-running-codex-cli",
        "grok-cli" => "https://docs.grok.com/build/overview#update",
        "grok-bot-desktop" => "https://grok.com/bot/download",
        "cursor-desktop" | "cursor-cli" => "https://cursor.com/download",
        "antigravity-desktop" | "antigravity-cli" => "https://antigravity.google/download",
        _ => return None,
    })
}

pub(super) fn desktop_version(path: &Path) -> Option<String> {
    #[cfg(target_os = "macos")]
    return crate::host::app_bundle_version(path);
    #[cfg(windows)]
    {
        // The AppX package directory includes the registered desktop version.
        if let Some(package) = path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
        {
            if let Some(version) = package
                .strip_prefix("OpenAI.Codex_")
                .and_then(|name| name.split('_').next())
            {
                return Some(version.to_owned());
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let resources = path.parent()?.join("resources/app/package.json");
        let version = super::cli_versions::read_small(&resources, 2 * 1024 * 1024)
            .and_then(|body| serde_json::from_str::<Value>(&body).ok())
            .and_then(|meta| meta["version"].as_str().map(str::to_owned));
        if version.is_some() {
            return version;
        }
        #[cfg(windows)]
        {
            let mut command = crate::commands::no_window_command("powershell.exe");
            command.env("LINGER_VERSION_EXE", path)
                .args(["-NoProfile", "-NonInteractive", "-Command",
                    "[Diagnostics.FileVersionInfo]::GetVersionInfo($env:LINGER_VERSION_EXE).ProductVersion"]);
            return capture(&mut command, Duration::from_secs(6)).ok()
                .map(|(version, _)| version.trim().to_owned())
                .filter(|version| !version.is_empty() && version.len() <= 64);
        }
        #[cfg(not(windows))]
        None
    }
}

fn checked_other_cli(
    id: &'static str,
    client: cli::Cli,
    path: &Path,
    offers: &mut BTreeMap<&'static str, Offer>,
) -> Value {
    let mut report = json!({"status":"failed", "path":display_path(path), "checkedAt":now_ms()});
    let check = || -> Result<_, String> {
        if client == cli::Cli::Grok && crate::platforms::grok::installed_program()
            .is_none_or(|selected| !same_file::is_same_file(&selected, path).unwrap_or(false))
        {
            return Err("Linger 未能将检测到的 Grok CLI 确认为会话启动程序".into());
        }
        let identity = Handle::from_path(path).map_err(|e| format!("无法读取安装文件：{e}"))?;
        let installed = client.version(path)?;
        let channel = client.channel(path, &installed, dirs::home_dir().as_deref());
        let latest = channel.as_ref().map(|channel| channel.latest(path, &installed)).transpose();
        Ok((identity, installed, channel, latest))
    };
    match check() {
        Ok((identity, installed, Some(channel), latest)) => {
            report["currentVersion"] = json!(installed.to_string());
            report["channel"] = json!(channel.label());
            match latest {
                Ok(Some(latest)) if latest > installed => {
                    report["status"] = json!("available");
                    report["latestVersion"] = json!(latest.to_string());
                    offers.insert(id, Offer::capture(path.to_owned(), identity, Channel::OtherCli(channel), installed, latest, &mut report));
                }
                Ok(_) => report["status"] = json!("current"),
                Err(error) => report["detail"] = json!(error),
            }
        }
        Ok((_, installed, None, _)) => {
            report["status"] = json!("managed");
            report["currentVersion"] = json!(installed.to_string());
            report["detail"] = json!("请按此安装的原渠道检查版本并更新");
        }
        Err(error) => report["detail"] = json!(error),
    }
    report
}

#[tauri::command]
pub async fn check_client_versions(app: AppHandle) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || check_versions_for_host(&app.state::<Store>()))
        .await
        .map_err(|error| format!("版本检查任务中断：{error}"))?
}

fn check_versions_for_host(store: &Store) -> Result<Value, String> {
    let mut offers = MAINTENANCE
        .try_lock()
        .map_err(|_| "已有客户端版本操作正在进行")?;
    offers.clear();
    desktop::clear_offers()?;
    let mut inventory = super::inventory_for_host(store)?;
    for product in inventory["products"]
        .as_array_mut()
        .ok_or("客户端目录格式无效")?
    {
        for variant in product["variants"]
            .as_array_mut()
            .ok_or("客户端形态格式无效")?
        {
            let id = variant["id"].as_str().unwrap_or_default();
            let guide = official_guide(id);
            let path = variant["installation"]["path"].as_str().map(Path::new);
            let mut report = match path.filter(|_| variant["installation"]["status"] == "detected") {
                None => json!({"status":"unavailable"}),
                Some(path) => match id {
                    "kiro-cli" => checked_kiro(store, &mut offers, Some(path)),
                    "claude-cli" => checked_claude(&mut offers, Some(path)),
                    "codex-cli" => checked_other_cli("codex-cli", cli::Cli::Codex, path, &mut offers),
                    "grok-cli" => checked_other_cli("grok-cli", cli::Cli::Grok, path, &mut offers),
                    _ if variant["kind"] == "desktop" => desktop::check(id, path),
                    _ => json!({"status":"managed"}),
                },
            };
            if let Some(guide) = guide {
                report["guide"] = json!(guide);
            }
            variant["versionCheck"] = report;
        }
    }
    Ok(inventory)
}

fn install_result(
    variant_id: &str,
    offer: &Offer,
    outcome: Result<String, String>,
    home: Option<&Path>,
) -> Value {
    let actual = offer.channel.version(&offer.path).ok();
    let same_channel = actual.as_ref().is_some_and(|actual| offer.channel.matches(&offer.path, actual, home));
    let verified = outcome.is_ok()
        && same_channel
        && actual
            .as_ref()
            .is_some_and(|version| *version > offer.installed && *version >= offer.latest);
    let detail = match outcome {
        Err(reason) => reason,
        Ok(_) if !same_channel => "更新结束后无法确认所选路径仍使用原安装渠道".into(),
        Ok(_) if !verified => "更新器已结束，但所选路径的版本没有达到目标版本".into(),
        Ok(_) => "已核实更新后的版本".into(),
    };
    json!({
        "status": if verified { "updated" } else { "failed" },
        "currentVersion": actual.map(|v| v.to_string()), "latestVersion": offer.latest.to_string(),
        "checkedAt": now_ms(), "path": display_path(&offer.path), "channel": offer.channel.label(),
        "detail": detail, "guide": official_guide(variant_id),
    })
}

fn update_installation(
    app: &AppHandle,
    store: &Store,
    wait: &WaitState,
    variant_id: &str,
    checked_at: i64,
) -> Result<Value, String> {
    let mut offers = MAINTENANCE
        .try_lock()
        .map_err(|_| "已有客户端版本操作正在进行")?;
    if desktop::supports(variant_id) {
        return desktop::launch(app, store, wait, variant_id, checked_at);
    }
    let offer = offers
        .get(variant_id)
        .filter(|offer| {
            offer.checked_at == checked_at && offer.checked.elapsed() < Duration::from_secs(10 * 60)
        })
        .ok_or("更新信息已失效，请重新检查版本")?;
    let (label, spec) = match variant_id {
        "kiro-cli" => ("Kiro CLI", Some(&acp_cli::KIRO_SPEC)),
        "claude-cli" => ("Claude Code", Some(&acp_cli::CLAUDE_SPEC)),
        "codex-cli" => ("Codex CLI", None),
        "grok-cli" => ("Grok CLI", None),
        _ => return Err("此客户端由原安装渠道更新".into()),
    };
    let selected = || match variant_id {
        "kiro-cli" => selected_kiro(store),
        "claude-cli" => selected_claude(),
        _ => selected_inventory_path(store, variant_id),
    };
    let path = selected()?;
    let home = dirs::home_dir();
    if path != offer.path
        || Handle::from_path(&path).ok().as_ref() != Some(&offer.identity)
        || !offer.channel.matches(&path, &offer.installed, home.as_deref())
        || offer.channel.version(&path)? != offer.installed
    {
        offers.remove(variant_id);
        return Err(format!("{label} 安装已改变，请重新检查版本"));
    }
    let latest = offer.channel.update_target(&path, &offer.installed)?;
    if latest != offer.latest || Handle::from_path(&path).ok().as_ref() != Some(&offer.identity) {
        offers.remove(variant_id);
        return Err(format!("{label} 版本或发布目标已改变，请重新检查版本"));
    }
    let mut update = || {
        let offer = offers.remove(variant_id).ok_or("更新信息已失效")?;
        let selected = selected()?;
        if selected != offer.path
            || Handle::from_path(&selected).ok().as_ref() != Some(&offer.identity)
            || !offer.channel.matches(&selected, &offer.installed, home.as_deref())
        {
            return Err(format!("{label} 安装已改变，请重新检查版本"));
        }
        let outcome = match &offer.channel {
            Channel::KiroUser => run(&selected, &["update"], UPDATE_TIMEOUT),
            Channel::Claude(channel) => channel.install(store, &selected),
            Channel::OtherCli(channel) => channel.install(&selected, &offer.latest),
        };
        Ok(install_result(variant_id, &offer, outcome, home.as_deref()))
    };
    match spec {
        Some(spec) => acp_cli::with_idle_cli(spec, store, wait, update),
        None if variant_id == "grok-cli" => crate::platforms::grok::with_idle_cli(store, wait, update),
        None => update(),
    }
}

pub(super) fn selected_inventory_path(store: &Store, variant_id: &str) -> Result<PathBuf, String> {
    let inventory = super::inventory_for_host(store)?;
    inventory["products"].as_array().into_iter().flatten()
        .flat_map(|product| product["variants"].as_array().into_iter().flatten())
        .find(|variant| variant["id"] == variant_id && variant["installation"]["status"] == "detected")
        .and_then(|variant| variant["installation"]["path"].as_str())
        .map(PathBuf::from)
        .ok_or_else(|| "没有找到选定的安装，请重新检测".into())
}

#[tauri::command]
pub async fn update_client_installation(
    app: AppHandle,
    variant_id: String,
    checked_at: i64,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        update_installation(
            &app,
            &app.state::<Store>(),
            &app.state::<WaitState>(),
            &variant_id,
            checked_at,
        )
    })
    .await
    .map_err(|error| format!("客户端更新任务中断：{error}"))?
}

#[tauri::command]
pub async fn update_kiro_cli(app: AppHandle, checked_at: i64) -> Result<Value, String> {
    update_client_installation(app, "kiro-cli".into(), checked_at).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kiro_check_uses_the_vendor_report_for_the_exact_installed_version() {
        let installed = Version::new(3, 8, 1);
        assert_eq!(
            kiro_latest(
                "Checking for updates...\nUpdate available: 3.8.1 → 3.8.2\n",
                &installed
            ),
            Ok(Version::new(3, 8, 2))
        );
        assert_eq!(
            kiro_latest("You are on the current version (3.8.1)", &installed),
            Ok(installed.clone())
        );
        assert!(kiro_latest("Update available: 2.1.0 → 3.8.2", &installed).is_err());
        assert!(kiro_latest("Checking for updates...", &installed).is_err());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn kiro_install_verifies_the_selected_program_and_rejects_no_change() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(".local/bin/kiro-cli");
        let other = root.path().join("elsewhere/kiro-cli");
        let fixture = r#"#!/bin/sh
case "$1" in
  --version) printf 'kiro-cli %s\n' "$(cat "$0.version")" ;;
  update) [ -f "$0.allow" ] && printf '3.8.2\n' > "$0.version" ; exit 0 ;;
esac
"#;
        for program in [&path, &other] {
            fs::create_dir_all(program.parent().unwrap()).unwrap();
            fs::write(program, fixture).unwrap();
            fs::set_permissions(program, fs::Permissions::from_mode(0o755)).unwrap();
            fs::write(program.with_extension("version"), "3.8.1\n").unwrap();
        }
        assert!(user_install(&path, root.path()));
        assert!(!user_install(&other, root.path()));
        let offer = Offer::capture(
            path.clone(),
            Handle::from_path(&path).unwrap(),
            Channel::KiroUser,
            Version::new(3, 8, 1),
            Version::new(3, 8, 2),
            &mut json!({"checkedAt":now_ms()}),
        );
        let install = || {
            let outcome = run(&path, &["update"], UPDATE_TIMEOUT);
            install_result("kiro-cli", &offer, outcome, Some(root.path()))
        };
        assert_eq!(install()["status"], "failed");
        fs::write(path.with_extension("allow"), "").unwrap();
        let outcome = install();
        assert_eq!(outcome["status"], "updated");
        assert_eq!(outcome["currentVersion"], "3.8.2");
        assert_eq!(kiro_version(&other), Ok(offer.installed));
    }
}
