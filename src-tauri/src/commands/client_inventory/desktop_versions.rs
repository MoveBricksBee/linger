use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use same_file::Handle;
use serde_json::{json, Value};
use tauri::AppHandle;
#[cfg(windows)]
use tauri_plugin_opener::OpenerExt;

use crate::{
    commands::no_window_command,
    store::{now_ms, Store},
    wait::WaitState,
};

use super::{
    cli_versions::{fetch, read_small},
    versions::{capture, desktop_version, selected_inventory_path},
};

static OFFERS: Mutex<BTreeMap<String, Offer>> = Mutex::new(BTreeMap::new());

struct Offer {
    path: PathBuf,
    identity: Handle,
    checked_at: i64,
    checked: Instant,
}

#[derive(Clone, Copy)]
enum Desktop {
    ChatGpt,
    Cursor,
    GrokBot,
    Antigravity,
    Kiro,
}

impl Desktop {
    fn by_id(id: &str) -> Option<Self> {
        Some(match id {
            "chatgpt-desktop" => Self::ChatGpt,
            "cursor-desktop" => Self::Cursor,
            "grok-bot-desktop" => Self::GrokBot,
            "antigravity-desktop" => Self::Antigravity,
            "kiro-desktop" => Self::Kiro,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            Self::ChatGpt => "ChatGPT 桌面版",
            Self::Cursor => "Grok Build",
            Self::GrokBot => "Grok Bot",
            Self::Antigravity => "Antigravity IDE",
            Self::Kiro => "Kiro IDE",
        }
    }

    fn engine(self) -> &'static str {
        match self {
            Self::ChatGpt => "chatgpt",
            Self::Cursor => "cursor",
            Self::GrokBot => "grok-bot",
            Self::Antigravity => "antigravity",
            Self::Kiro => "kiro-ide",
        }
    }

    fn instructions(self, path: &Path) -> &'static str {
        match self {
            Self::ChatGpt if store_installation(path) => {
                "在 Microsoft Store 中应用更新，随后回到这里重新检查。"
            }
            Self::ChatGpt => "在 ChatGPT 菜单中选择「检查更新」，随后回到这里重新检查。",
            Self::Cursor => "在 Grok Build 中选择「Check for Updates」，按原安装渠道应用更新。",
            Self::GrokBot => "在 Grok Bot 的设置中打开「Updates」，按客户端提示更新。",
            Self::Antigravity => "在 Antigravity 中打开命令面板，选择「Check for Updates」。",
            Self::Kiro => "在 Kiro 的设置中选择「Check for Updates」。",
        }
    }

    fn release(
        self,
        path: &Path,
        current: &str,
        metadata: &Value,
    ) -> Result<Option<String>, String> {
        let architecture = architecture(path);
        match self {
            #[cfg(target_os = "macos")]
            Self::ChatGpt
                if crate::host::app_bundle_value(path, "CFBundleIdentifier").as_deref()
                    == Some("com.openai.codex") =>
            {
                let (body, _) = fetch(
                    "https://updates.oaistatic.com/codex/app/appcast",
                    &[
                        ("arch", architecture),
                        ("app_version", current),
                        ("beta", "false"),
                        ("installation_id", "00000000-0000-4000-8000-000000000000"),
                    ],
                    1024 * 1024,
                )?;
                let xml = String::from_utf8_lossy(&body);
                let latest = xml_between(
                    &xml,
                    "<sparkle:shortVersionString>",
                    "</sparkle:shortVersionString>",
                )
                .filter(|release| ordered_version(release).is_some())
                .ok_or("ChatGPT 更新源未返回有效的发行版本")?;
                Ok(Some(latest.to_owned()))
            }
            Self::ChatGpt if store_installation(path) => {
                let (body, _) = fetch(
                    "https://persistent.oaistatic.com/codex-app-prod/windows-store-update.json",
                    &[],
                    32 * 1024,
                )?;
                let value: Value = serde_json::from_slice(&body)
                    .map_err(|_| "Microsoft Store 版本记录无法读取")?;
                if value["packageIdentity"] != "OpenAI.Codex"
                    || value["storeProductId"] != "9PLM9XGG6VKS"
                {
                    return Err("Microsoft Store 更新源没有确认 ChatGPT 安装标识".into());
                }
                published_version(value["buildVersion"].as_str())
            }
            Self::ChatGpt => Ok(None),
            Self::Cursor => cursor_release(path, architecture, metadata),
            Self::GrokBot => {
                let (body, _) = fetch(
                    "https://grok.com/product/bot/changelog",
                    &[],
                    2 * 1024 * 1024,
                )?;
                let html = String::from_utf8_lossy(&body);
                // The product changelog lists the desktop facts before iOS and Android.
                let version = html
                    .split_once(">Latest ")
                    .and_then(|(_, tail)| tail.split_once(','))
                    .map(|(version, _)| version);
                published_version(version)
            }
            Self::Antigravity => {
                if metadata["applicationName"] != "antigravity"
                    && metadata["nameShort"]
                        .as_str()
                        .is_none_or(|name| !matches!(name, "Antigravity" | "Antigravity IDE"))
                {
                    return Ok(None);
                }
                let (body, _) = fetch("https://antigravity.google/download/", &[], 1024 * 1024)?;
                let platform = match (std::env::consts::OS, architecture) {
                    ("macos", "arm64") => "darwin-arm",
                    ("macos", _) => "darwin-x64",
                    ("windows", "arm64") => "windows-arm64",
                    ("windows", _) => "windows-x64",
                    _ => return Ok(None),
                };
                antigravity_release(&String::from_utf8_lossy(&body), platform)
            }
            Self::Kiro => {
                if metadata["applicationName"] != "kiro" || metadata["quality"] != "stable" {
                    return Ok(None);
                }
                let platform = match (std::env::consts::OS, metadata["target"].as_str()) {
                    ("macos", _) => format!("darwin-{architecture}"),
                    ("windows", Some(target @ ("user" | "system"))) => {
                        format!("win32-{architecture}-{target}")
                    }
                    _ => return Ok(None),
                };
                let (body, _) = fetch(
                    &format!("https://prod.download.desktop.kiro.dev/stable/metadata-{platform}-stable.json"),
                    &[],
                    128 * 1024,
                )?;
                let manifest: Value = serde_json::from_slice(&body)
                    .map_err(|_| "Kiro 原生更新源返回的版本记录无法读取")?;
                published_version(manifest["currentRelease"].as_str())
            }
        }
    }
}

pub(super) fn supports(id: &str) -> bool {
    Desktop::by_id(id).is_some()
}

pub(super) fn clear_offers() -> Result<(), String> {
    OFFERS
        .lock()
        .map_err(|_| "桌面客户端更新状态不可用")?
        .clear();
    Ok(())
}

pub(super) fn check(id: &str, path: &Path) -> Value {
    let Some(desktop) = Desktop::by_id(id) else {
        return json!({"status":"managed", "currentVersion":desktop_version(path)});
    };
    let metadata = product_metadata(path);
    let current = metadata["version"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| desktop_version(path));
    let checked_at = now_ms();
    let mut report = json!({
        "status":"managed", "currentVersion":current, "checkedAt":checked_at,
        "path":path.to_string_lossy(), "channel":if store_installation(path) {"Microsoft Store"} else {"客户端更新器"},
        "updateLabel":if store_installation(path) {"打开 Microsoft Store"} else {"打开客户端更新"},
        "detail":desktop.instructions(path),
    });
    match current
        .as_deref()
        .map(|v| desktop.release(path, v, &metadata))
    {
        Some(Ok(Some(latest))) => {
            let comparison = latest.as_str() == current.as_deref().unwrap_or_default();
            let current = current.as_deref().and_then(ordered_version);
            if let Some((latest_order, current_order)) = ordered_version(&latest).zip(current) {
                report["status"] = json!(if latest_order > current_order {
                    "available"
                } else {
                    "current"
                });
                report["latestVersion"] = json!(latest);
            } else if comparison {
                report["status"] = json!("current");
            }
        }
        Some(Err(error)) => {
            report["status"] = json!("failed");
            report["detail"] = json!(format!("{error}。{}", desktop.instructions(path)));
        }
        _ => {}
    }
    if let (Ok(identity), Ok(mut offers)) = (Handle::from_path(path), OFFERS.lock()) {
        offers.insert(
            id.to_owned(),
            Offer {
                path: path.to_owned(),
                identity,
                checked_at,
                checked: Instant::now(),
            },
        );
        report["canUpdate"] = json!(true);
    }
    report
}

pub(super) fn launch(
    app: &AppHandle,
    store: &Store,
    wait: &WaitState,
    id: &str,
    checked_at: i64,
) -> Result<Value, String> {
    let desktop = Desktop::by_id(id).ok_or("此桌面客户端的更新入口不可用")?;
    let mut offers = OFFERS.lock().map_err(|_| "桌面客户端更新状态不可用")?;
    let offer = offers
        .get(id)
        .filter(|offer| {
            offer.checked_at == checked_at && offer.checked.elapsed() < Duration::from_secs(10 * 60)
        })
        .ok_or("更新信息已失效，请重新检查版本")?;
    let selected = selected_inventory_path(store, id)?;
    if selected != offer.path || Handle::from_path(&selected).ok().as_ref() != Some(&offer.identity)
    {
        offers.remove(id);
        return Err(format!("{} 安装已改变，请重新检查版本", desktop.label()));
    }
    let active = wait.busy_session_ids();
    let titles = store.read(|data| {
        data.sessions
            .sessions
            .iter()
            .filter(|session| {
                active.contains(&session.id)
                    && crate::workflows::adapter::session_engine(session) == Some(desktop.engine())
            })
            .map(|session| session.display_title().into_owned())
            .collect::<Vec<_>>()
    });
    if !titles.is_empty() {
        return Err(format!(
            "{} 还有活跃会话（{}），请在会话结束后更新",
            desktop.label(),
            titles.join("、")
        ));
    }
    open_native(app, &selected)?;
    offers.remove(id);
    Ok(json!({"status":"delegated", "detail":desktop.instructions(&selected)}))
}

fn open_native(_app: &AppHandle, path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let bundle = crate::host::app_bundle_of(path).ok_or("无法确认原应用安装包")?;
        capture(
            no_window_command("/usr/bin/open").arg("-a").arg(bundle),
            Duration::from_secs(12),
        )?;
        Ok(())
    }
    #[cfg(windows)]
    {
        if store_installation(path) {
            _app.opener()
                .open_url(
                    "ms-windows-store://pdp/?ProductId=9PLM9XGG6VKS",
                    None::<&str>,
                )
                .map_err(|e| e.to_string())
        } else {
            _app.opener()
                .open_path(path.to_string_lossy(), None::<&str>)
                .map_err(|e| e.to_string())
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = path;
        Err("当前系统请按原安装渠道更新客户端".into())
    }
}

fn store_installation(path: &Path) -> bool {
    cfg!(windows)
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.starts_with("OpenAI.Codex_") && name.ends_with("_2p2nqsd0c76g0")
            })
}

fn product_metadata(path: &Path) -> Value {
    let Some(parent) = path.parent() else {
        return Value::Null;
    };
    let resources = if cfg!(target_os = "macos") {
        parent.join("../Resources/app")
    } else {
        parent.join("resources/app")
    };
    read_small(&resources.join("product.json"), 2 * 1024 * 1024)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null)
}

pub(super) fn is_antigravity_ide(path: &Path) -> bool {
    let metadata = product_metadata(path);
    metadata["applicationName"] == "antigravity"
        || matches!(
            metadata["nameShort"].as_str(),
            Some("Antigravity" | "Antigravity IDE")
        )
}

fn architecture(_path: &Path) -> &'static str {
    #[cfg(target_os = "macos")]
    if let Ok((arches, _)) = capture(
        no_window_command("/usr/bin/lipo").arg("-archs").arg(_path),
        Duration::from_secs(5),
    ) {
        let mut values = arches.split_whitespace();
        if let (Some(arch), None) = (values.next(), values.next()) {
            return if arch == "arm64" { "arm64" } else { "x64" };
        }
    }
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

fn cursor_platform(path: &Path, architecture: &str) -> String {
    if cfg!(target_os = "macos") {
        return format!("darwin-{architecture}");
    }
    let user =
        std::env::var_os("LOCALAPPDATA").is_some_and(|root| path.starts_with(PathBuf::from(root)));
    format!("win32-{architecture}{}", if user { "-user" } else { "" })
}

fn cursor_release(
    path: &Path,
    architecture: &str,
    metadata: &Value,
) -> Result<Option<String>, String> {
    let Some(commit) = metadata["commit"]
        .as_str()
        .filter(|commit| commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()))
    else {
        return Ok(None);
    };
    if metadata["applicationName"] != "cursor" || metadata["quality"] != "stable" {
        return Ok(None);
    }
    let platform = cursor_platform(path, architecture);
    let url = format!("https://api2.cursor.sh/updates/api/update/{platform}/cursor/{commit}/0000000000000000000000000000000000000000000000000000000000000000/stable");
    let (body, status) = fetch(&url, &[], 128 * 1024)?;
    if status == 204 {
        // Cursor gates updates by installation cohort. A public request can
        // observe a release, but only the app can confirm its eligibility.
        return Ok(None);
    }
    let value: Value = serde_json::from_slice(&body).map_err(|_| "Cursor 更新响应无法读取")?;
    published_version(value["productVersion"].as_str())
}

fn antigravity_release(html: &str, platform: &str) -> Result<Option<String>, String> {
    let version = html.split("/antigravity/stable/").skip(1).find_map(|tail| {
        let (build, asset) = tail.split_once('/')?;
        let (version, _) = build.split_once('-')?;
        (asset
            .strip_prefix(platform)?
            .starts_with("/Antigravity%20IDE.")
            && ordered_version(version).is_some())
        .then_some(version)
    });
    published_version(version)
}

fn published_version(value: Option<&str>) -> Result<Option<String>, String> {
    value
        .filter(|version| ordered_version(version).is_some())
        .map(|version| Some(version.to_owned()))
        .ok_or_else(|| "发布源没有返回此安装渠道的有效版本".into())
}

#[cfg(target_os = "macos")]
fn xml_between<'a>(source: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let (_, tail) = source.split_once(start)?;
    Some(tail.split_once(end)?.0.trim())
}

fn ordered_version(value: &str) -> Option<[u64; 4]> {
    let mut result = [0; 4];
    let mut count = 0;
    for (i, component) in value.trim().split('.').enumerate() {
        *result.get_mut(i)? = component.parse().ok()?;
        count += 1;
    }
    (count >= 3).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_release_uses_the_desktop_ide_for_the_requested_platform() {
        let releases = concat!(
            "https://vendor.example/antigravity-hub/2.99.0-900/darwin-x64/Antigravity.dmg ",
            "https://vendor.example/antigravity/stable/2.14.1-200/darwin-arm/Antigravity%20IDE.dmg ",
            "https://vendor.example/antigravity/stable/2.14.0-100/darwin-x64/Antigravity%20IDE.dmg"
        );
        assert_eq!(
            antigravity_release(releases, "darwin-x64")
                .unwrap()
                .as_deref(),
            Some("2.14.0")
        );
        assert!(antigravity_release(releases, "windows-x64").is_err());
    }

    #[test]
    fn native_versions_compare_numerically_including_microsoft_store_revision() {
        assert!(ordered_version("26.1201.5006.0") > ordered_version("26.1013.4894.0"));
        assert_eq!(ordered_version("1.7.0"), ordered_version("1.7.0.0"));
        assert!(ordered_version("1.7.0-rc").is_none());
    }
}
