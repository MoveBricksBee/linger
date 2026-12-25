//! Read-only inventory of the programs known to Orca and the Linger session adapters.

mod claude_versions;
mod cli_versions;
mod desktop_versions;
mod orca_overrides;
mod versions;
pub use versions::*;

use serde_json::{json, Value};
use std::{
    collections::HashSet,
    env,
    path::{Path, PathBuf},
};
use tauri::State;

use crate::{platforms::chatgpt_desktop, store::Store};

fn detected(path: &Path) -> Value {
    json!({ "status": "detected", "path": path.to_string_lossy() })
}

fn not_detected() -> Value {
    json!({ "status": "notDetected" })
}

fn directory_list(variable: &str) -> Vec<PathBuf> {
    env::var_os(variable)
        .map(|value| env::split_paths(&value).collect())
        .unwrap_or_default()
}

struct CommandSearch {
    dirs: Vec<PathBuf>,
    suffixes: Vec<String>,
    bundled_codex: Option<PathBuf>,
}

impl CommandSearch {
    fn from_host(bundled_codex: Option<PathBuf>) -> Self {
        let home = dirs::home_dir();
        let mut dirs = directory_list("PATH");
        if cfg!(target_os = "macos") {
            dirs.extend(crate::host::extra_bin_dirs(home.as_deref()));
        }
        if let Some(pnpm) = env::var_os("PNPM_HOME") {
            dirs.push(PathBuf::from(pnpm));
        }
        for var in ["BUN_INSTALL", "CARGO_HOME", "VOLTA_HOME"] {
            if let Some(root) = env::var_os(var) {
                dirs.push(PathBuf::from(root).join("bin"));
            }
        }
        if let Some(home) = home {
            dirs.extend(
                [
                    ".local/bin",
                    ".cargo/bin",
                    ".bun/bin",
                    ".volta/bin",
                    ".opencode/bin",
                ]
                .iter()
                .map(|dir| home.join(dir)),
            );
        }
        if cfg!(windows) {
            if let Some(appdata) = env::var_os("APPDATA") {
                dirs.push(PathBuf::from(appdata).join("npm"));
            }
        }
        dirs.extend(directory_list("ORCA_MANAGED_AGENT_PATH"));
        let mut seen = HashSet::new();
        dirs.retain(|p| p.is_absolute() && seen.insert(p.clone()));
        #[cfg(windows)]
        let suffixes = env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|s| s.starts_with('.') && s[1..].chars().all(|ch| ch.is_ascii_alphanumeric()))
            .map(str::to_owned)
            .collect();
        #[cfg(not(windows))]
        let suffixes = vec![String::new()];
        Self {
            dirs,
            suffixes,
            bundled_codex,
        }
    }

    fn find(&self, name: &str, independent_codex: bool) -> Option<PathBuf> {
        let exact_suffix = [String::new()];
        let suffixes = if cfg!(windows) && Path::new(name).extension().is_some() {
            &exact_suffix[..]
        } else {
            self.suffixes.as_slice()
        };
        self.dirs
            .iter()
            .flat_map(|dir| {
                suffixes
                    .iter()
                    .map(move |ext| dir.join(format!("{name}{ext}")))
            })
            .find(|path| {
                executable_file(path) && !(independent_codex && self.is_bundled_codex(path))
            })
    }

    fn configured(&self, program: &Path, codex: bool) -> Option<PathBuf> {
        if program.is_absolute() {
            return (executable_file(program) && !(codex && self.is_bundled_codex(program)))
                .then(|| program.to_owned());
        }
        if program.components().count() != 1 {
            return None;
        }
        self.find(program.to_str()?, codex)
    }

    fn is_bundled_codex(&self, path: &Path) -> bool {
        if self
            .bundled_codex
            .as_ref()
            .is_some_and(|bundled| same_file::is_same_file(path, bundled).unwrap_or(false))
        {
            return true;
        }
        // A PATH entry or shim may point inside another ChatGPT installation.
        let resolved = dunce::canonicalize(path).unwrap_or_else(|_| path.to_owned());
        let normalized = resolved
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        normalized.ends_with(".app/contents/resources/codex-cli/codexcli.app/contents/macos/codex")
            || (normalized.ends_with("/app/resources/codex.exe")
                && resolved
                    .parent()
                    .and_then(Path::parent)
                    .is_some_and(|app| app.join("ChatGPT.exe").is_file()))
    }
}

fn executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
    }
    #[cfg(windows)]
    {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["exe", "com", "bat", "cmd"]
                    .iter()
                    .any(|kind| ext.eq_ignore_ascii_case(kind))
            })
    }
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn cli_installation(
    variant: &Value,
    search: &CommandSearch,
    runtime: &str,
    configured: Option<&Path>,
    orca_override: Option<&Path>,
) -> Value {
    if strings(&variant["unsupportedRuntimes"]).any(|unsupported| unsupported == runtime) {
        return json!({"status":"unsupported"});
    }
    let codex = variant["orcaId"] == "codex";
    let path = match configured {
        Some(path) => search.configured(path, codex),
        None => strings(&variant["commands"]).find_map(|command| search.find(command, codex)),
    };
    let via_orca = path.is_none();
    let path = path.or_else(|| search.configured(orca_override?, codex));
    let Some(path) = path else {
        return if configured.is_some() {
            json!({"status":"notDetected","detail":"指定的客户端程序在宿主搜索位置不可用"})
        } else {
            not_detected()
        };
    };
    let missing: Vec<_> = strings(&variant["requiredCommands"])
        .filter(|command| search.find(command, false).is_none())
        .collect();
    if !missing.is_empty() {
        return json!({"status":"incomplete","path":path.to_string_lossy(),"detail":format!("缺少所需命令：{}",missing.join("、"))});
    }
    let mut result = detected(&path);
    if via_orca {
        result["detail"] = json!("通过 Orca 的本机启动配置识别");
    }
    result
}

fn known_desktop(result: Result<PathBuf, String>) -> Value {
    match result {
        Ok(path) => detected(&path),
        Err(message)
            if message.starts_with("没有找到应用：")
                || message.starts_with("没有查到官方 ChatGPT") =>
        {
            not_detected()
        }
        Err(message) => json!({ "status":"unknown", "detail":message }),
    }
}

fn named_desktop(name: &str) -> Value {
    #[cfg(target_os = "macos")]
    {
        let candidates = crate::host::macos_bundle_candidates(
            dirs::home_dir().as_deref(),
            &format!("{name}.app"),
        );
        known_desktop(crate::host::find_macos_app_exe(&candidates))
    }
    #[cfg(windows)]
    {
        let local = env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("Programs"));
        let system = env::var_os("ProgramFiles").map(PathBuf::from);
        [local, system]
            .into_iter()
            .flatten()
            .map(|root| root.join(name).join(format!("{name}.exe")))
            .find(|exe| exe.is_file())
            .map_or_else(not_detected, |path| detected(&path))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = name;
        json!({"status":"unsupported"})
    }
}

fn cursor_desktop(store: &Store) -> Value {
    if let Some(configured) = super::cursor_install::read_custom(store) {
        let path = PathBuf::from(configured);
        #[cfg(target_os = "macos")]
        let valid = crate::host::app_bundle_of(&path)
            .and_then(|bundle| crate::host::mac_cursor_hit(&bundle, |p| p.is_file()))
            .is_some_and(|hit| hit.exe == path);
        #[cfg(not(target_os = "macos"))]
        let valid = super::cursor_install::looks_like_cursor(&path);
        return if valid {
            detected(&path)
        } else {
            json!({"status":"notDetected","detail":"设置中的 Cursor 安装路径无效"})
        };
    }
    #[cfg(windows)]
    {
        super::cursor_install::locate_cursor_exe()
            .map_or_else(not_detected, |path| detected(Path::new(&path)))
    }
    #[cfg(not(windows))]
    {
        let current = named_desktop("Grok Build");
        if current["status"] == "detected" { current } else { named_desktop("Cursor") }
    }
}

#[tauri::command(async)]
pub fn get_client_inventory(store: State<Store>) -> Result<Value, String> {
    inventory_for_host(&store)
}

#[tauri::command(async)]
pub fn set_default_client_variant(
    store: State<Store>,
    product_id: String,
    variant_id: String,
) -> Result<(), String> {
    if product_id == "kiro" && variant_id == "kiro-desktop" {
        let path = crate::platforms::kiro_ide::install_exe()?;
        crate::platforms::kiro_ide::check_compatibility(&path)?;
    }
    crate::client_catalog::set_default(&store, &product_id, &variant_id)?;
    crate::bridge::request_state_push();
    Ok(())
}

pub(crate) fn inventory_for_host(store: &Store) -> Result<Value, String> {
    let mut inventory = crate::client_catalog::inventory().clone();
    inventory["sessionClients"] = crate::client_catalog::session_clients(store);
    let runtime = match env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    let chatgpt = if cfg!(any(target_os = "macos", windows)) {
        known_desktop(chatgpt_desktop::install_exe())
    } else {
        json!({"status":"unsupported"})
    };
    let bundled = chatgpt["path"]
        .as_str()
        .and_then(|path| chatgpt_desktop::native_engine_path(Path::new(path)));
    let search = CommandSearch::from_host(bundled);
    let overrides = orca_overrides::read_host_overrides();
    inventory["hostOs"] = json!(env::consts::OS);
    for product in inventory["products"]
        .as_array_mut()
        .ok_or("客户端目录格式无效")?
    {
        for variant in product["variants"]
            .as_array_mut()
            .ok_or("客户端形态格式无效")?
        {
            let installation = match (variant["kind"].as_str(), variant["id"].as_str()) {
                (Some("cli"), id) => {
                    let selected = match id {
                        Some("kiro-cli") => versions::selected_kiro(store).ok(),
                        Some("claude-cli") => versions::selected_claude().ok(),
                        Some("grok-cli") => crate::platforms::grok::installed_program(),
                        _ => None,
                    };
                    if let Some(path) = selected {
                        variant["installation"] = detected(&path);
                        continue;
                    }
                    let configured = match id {
                        Some("claude-cli") => env::var_os("CLAUDE_CODE_EXECUTABLE"),
                        Some("kiro-cli") => env::var_os("KIRO_ACP_BIN"),
                        Some("grok-cli") => env::var_os("GROK_BIN"),
                        _ => None,
                    }
                    .filter(|p| !p.is_empty())
                    .map(PathBuf::from);
                    let orca_override = variant["orcaId"].as_str().and_then(|id| overrides.get(id));
                    cli_installation(
                        variant,
                        &search,
                        runtime,
                        configured.as_deref(),
                        orca_override.map(PathBuf::as_path),
                    )
                }
                (_, Some("chatgpt-desktop")) => chatgpt.clone(),
                (_, Some("cursor-desktop")) => cursor_desktop(store),
                (_, Some("antigravity-desktop")) => {
                    let ide = named_desktop("Antigravity IDE");
                    if ide["status"] == "detected" {
                        ide
                    } else {
                        let older = named_desktop("Antigravity");
                        if older["path"].as_str().is_some_and(|path| !desktop_versions::is_antigravity_ide(Path::new(path))) {
                            not_detected()
                        } else {
                            older
                        }
                    }
                }
                (_, Some("kiro-desktop")) => {
                    let exe = crate::platforms::kiro_ide::install_exe();
                    let compatibility = exe.as_ref().ok().map(|path| crate::platforms::kiro_ide::check_compatibility(path));
                    let mut installation = if cfg!(any(target_os = "macos", windows)) {
                        known_desktop(exe)
                    } else {
                        json!({"status":"unsupported"})
                    };
                    if let Some(Err(error)) = compatibility {
                        installation["canStart"] = json!(false);
                        installation["detail"] = json!(error);
                    }
                    installation
                }
                (_, Some("grok-bot-desktop")) if cfg!(any(windows, target_os = "macos")) => {
                    crate::platforms::grok_bot::locate_exe()
                        .map_or_else(not_detected, |exe| detected(Path::new(&exe)))
                }
                _ => json!({"status":"unsupported"}),
            };
            variant["installation"] = installation;
        }
    }
    Ok(inventory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!(
                "linger-client-inventory-{name}-{}-{}",
                std::process::id(),
                crate::store::now_ms()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn executable(&self, name: &str) -> PathBuf {
            let mut path = self.0.join(name);
            if cfg!(windows) && path.extension().is_none() {
                path.set_extension("exe");
            }
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"fixture").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }

        fn search(&self) -> CommandSearch {
            CommandSearch {
                dirs: vec![self.0.clone()],
                suffixes: vec![if cfg!(windows) {
                    ".exe".into()
                } else {
                    String::new()
                }],
                bundled_codex: None,
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn aliases_dependencies_and_runtime_are_checked_separately() {
        let f = Fixture::new("aliases");
        let variant = json!({"commands":["primary","alias"], "requiredCommands":["support"],"unsupportedRuntimes":["wsl"]});
        let search = f.search();
        assert_eq!(
            cli_installation(&variant, &search, "darwin", None, None)["status"],
            "notDetected"
        );
        let alias = f.executable("alias");
        assert_eq!(
            cli_installation(&variant, &search, "darwin", None, None)["status"],
            "incomplete"
        );
        f.executable("support");
        assert_eq!(
            cli_installation(&variant, &search, "darwin", None, None),
            detected(&alias)
        );
        let primary = f.executable("primary");
        assert_eq!(
            cli_installation(&variant, &search, "darwin", None, None),
            detected(&primary)
        );
        assert_eq!(
            cli_installation(&variant, &search, "wsl", None, None)["status"],
            "unsupported"
        );
        let absent = f.0.join("missing-override");
        assert_eq!(
            cli_installation(&variant, &search, "darwin", Some(&absent), None)["status"],
            "notDetected"
        );
    }

    #[test]
    fn grouped_codex_cli_detects_only_its_own_installation() {
        let catalog = crate::client_catalog::inventory();
        let variants = catalog["products"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|product| {
                let variants = product["variants"].as_array()?;
                variants
                    .iter()
                    .any(|v| v["id"] == "chatgpt-desktop")
                    .then_some(variants)
            })
            .expect("ChatGPT desktop must have a management group");
        let codex = variants
            .iter()
            .find(|v| v["id"] == "codex-cli")
            .expect("independent Codex CLI belongs to the same management group");
        let fixture = Fixture::new("codex");
        let helper = if cfg!(windows) {
            fixture.executable("OpenAI.Codex/app/ChatGPT.exe");
            fixture.executable("OpenAI.Codex/app/resources/codex.exe")
        } else {
            fixture.executable(
                "ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
            )
        };
        let alias = fixture.0.join(helper.file_name().unwrap());
        fs::hard_link(&helper, &alias).unwrap();
        let mut search = fixture.search();
        search.dirs.insert(0, helper.parent().unwrap().to_owned());
        search.bundled_codex = Some(helper.clone());
        assert_eq!(
            cli_installation(codex, &search, "darwin", None, None)["status"],
            "notDetected"
        );
        assert_eq!(
            cli_installation(codex, &search, "darwin", None, Some(&helper))["status"],
            "notDetected"
        );
        let independent = fixture.executable("installed/bin/codex");
        let via_orca = cli_installation(codex, &search, "darwin", None, Some(&independent));
        assert_eq!(via_orca["path"], independent.to_string_lossy().as_ref());
        assert!(via_orca["detail"].is_string());
        search.dirs.push(independent.parent().unwrap().to_owned());
        assert_eq!(
            cli_installation(codex, &search, "darwin", None, None),
            detected(&independent)
        );
        search.bundled_codex = None;
        assert!(search.is_bundled_codex(&helper));
    }

    #[cfg(unix)]
    #[test]
    fn an_unexecutable_file_and_a_directory_do_not_count_as_a_cli() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = Fixture::new("executable");
        let path = fixture.executable("foo");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::create_dir(fixture.0.join("bar")).unwrap();
        let search = fixture.search();
        assert!(search.find("foo", false).is_none());
        assert!(search.find("bar", false).is_none());
    }

    /// Read-only acceptance of the installed programs on this host, using an isolated Linger store.
    #[test]
    #[ignore = "opt-in local client inventory"]
    fn reports_local_host_inventory() {
        let fixture = Fixture::new("host");
        let inventory = inventory_for_host(&Store::load(fixture.0.clone())).unwrap();
        let products = inventory["products"].as_array().unwrap();
        let mut seen = HashSet::new();
        for variant in products
            .iter()
            .flat_map(|product| product["variants"].as_array().unwrap())
        {
            assert!(seen.insert(variant["id"].as_str().unwrap()));
            let install = &variant["installation"];
            assert!(matches!(
                install["status"].as_str(),
                Some("detected" | "notDetected" | "unsupported" | "incomplete" | "unknown")
            ));
            if install["status"] == "detected" {
                assert!(Path::new(install["path"].as_str().unwrap()).is_file());
            }
            if matches!(
                variant["id"].as_str(),
                Some("chatgpt-desktop" | "codex-cli" | "cursor-desktop")
            ) {
                eprintln!("{} {}", variant["id"], install["status"]);
            }
        }
        eprintln!(
            "{} products, {} distinct forms on {}",
            products.len(),
            seen.len(),
            inventory["hostOs"]
        );
    }
}
