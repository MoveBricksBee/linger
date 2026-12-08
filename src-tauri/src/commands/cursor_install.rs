//! Cursor 装在哪、用哪一份，以及它的自动更新开关。
//!
//! 契约取自反混淆前端（`SettingsModal` 的「Cursor 路径」区、`CursorAccountModal` 的
//! 安装路径横幅）：
//!
//! - `cursor_get_custom_path()` -> 字符串或 `null`（前端 `?? ''`）
//! - `cursor_set_custom_path({ path })` -> `path` 传 `null` 表示**恢复自动探测**
//! - `cursor_get_default_path()` -> 探测到的默认位置，或 `null`
//! - `cursor_select_executable_path()` -> 原生文件选择器，取消回 `null`
//! - `cursor_check_install_path()` -> 见 `InstallCheck`
//! - `cursor_ensure_local_paths()` -> `{ cursorExecutablePath, cursorDataDir,
//!   executableSaved, dataDirSaved }`，两个 `*Saved` 表示这次调用有没有帮用户存下来
//! - `cursor_check_auto_update_disabled()` -> 布尔（直接进一个 ref）
//! - `cursor_disable_auto_update()` / `cursor_enable_auto_update()` -> 无返回，靠**抛错**
//!   反馈失败

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

use super::workspace::normalize_path;
use super::Payload;
use crate::store::Store;

/// 用户手动指定的 Cursor 可执行文件路径存这儿。
///
/// **不进 Settings**：那 35 个键是和前端逐字对齐的契约，前端还会对整个 settings 做深
/// 比较来判断「有没有改动」，多塞一个键可能让它一直觉得脏。
const CUSTOM_PATH_FILE: &str = "cursor-path.json";

/// 前端认这几个状态：`ok` / `info_custom_install` 不弹横幅，`warn_default_not_found`
/// 与 `check_failed` 弹黄条，**任何 `err_` 开头的都弹红条**。
const STATUS_OK: &str = "ok";
const STATUS_CUSTOM: &str = "info_custom_install";
const STATUS_DEFAULT_MISSING: &str = "warn_default_not_found";

/// 前端用 `message.toLowerCase().includes("cursor not found")` 判断「要不要提示用户去
/// 改路径」，所以这句话必须原样出现在错误里。
const ERR_NOT_FOUND: &str = "cursor not found";

#[derive(Debug, Default, Serialize, Deserialize)]
struct CursorPathFile {
    #[serde(default)]
    executable: Option<String>,
}

fn custom_path_file(store: &Store) -> PathBuf {
    store.dir().join(CUSTOM_PATH_FILE)
}

pub(super) fn read_custom(store: &Store) -> Option<String> {
    let saved: CursorPathFile = crate::store::read_json_or_default(&custom_path_file(store));
    saved
        .executable
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
}

fn write_custom(store: &Store, executable: Option<String>) -> Result<(), String> {
    crate::store::write_json_atomic(&custom_path_file(store), &CursorPathFile { executable })
}

/// 这个路径看起来像不像一份 Cursor 安装。
///
/// 只检查文件名不够：用户完全可能选到一个同名的快捷方式或别的程序。同目录下必须有
/// `resources/app`（Electron 应用的标配布局），后面装 workbench 补丁也要靠它。
pub(super) fn looks_like_cursor(exe: &Path) -> bool {
    if !exe.is_file() {
        return false;
    }
    let named_right = exe
        .file_stem()
        .map(|stem| stem.to_string_lossy().eq_ignore_ascii_case("cursor"))
        .unwrap_or(false);
    let has_resources = exe
        .parent()
        .map(|root| root.join("resources").join("app").is_dir())
        .unwrap_or(false);
    named_right && has_resources
}

pub(super) fn locate_cursor_exe() -> Option<String> {
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let exe_name = if cfg!(windows) { "Cursor.exe" } else { "Cursor" };
    let mut candidates: Vec<PathBuf> = ["LOCALAPPDATA", "ProgramFiles"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .flat_map(|root| [root.join("Programs").join("Cursor"), root.join("Cursor")])
        .map(|dir| dir.join(exe_name))
        .collect();
    candidates.extend(std::env::split_paths(&paths).map(|dir| dir.join(exe_name)));
    candidates.into_iter().find(|path| looks_like_cursor(path))
        .map(|path| path.to_string_lossy().into_owned())
}

/// 两个路径指的是不是同一个文件。Windows 上大小写与分隔符都不稳定，逐字比会把
/// `C:\Users\...` 和 `C:/users/...` 判成两份安装。
fn same_path(a: &str, b: &str) -> bool {
    normalize_path(Path::new(a)).eq_ignore_ascii_case(&normalize_path(Path::new(b)))
}

#[tauri::command(async)]
pub fn cursor_get_custom_path(store: State<Store>) -> Result<Value, String> {
    Ok(match read_custom(&store) {
        Some(path) => json!(path),
        None => Value::Null,
    })
}

/// `path` 传 `null`（或空串）= 清掉覆盖，恢复自动探测。前端的「恢复默认路径」按钮
/// 走的就是这条。
#[tauri::command(async)]
pub fn cursor_set_custom_path(store: State<Store>, path: Option<String>) -> Result<Value, String> {
    let cleaned = path
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if let Some(candidate) = cleaned.as_deref() {
        let exe = PathBuf::from(candidate);
        if !exe.is_file() {
            return Err(format!("路径不存在或不是文件: {candidate}"));
        }
    }
    write_custom(&store, cleaned)?;
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn cursor_get_default_path(payload: Payload) -> Result<Value, String> {
    super::log_call("cursor_get_default_path", &payload);
    Ok(match locate_cursor_exe() {
        Some(path) => json!(path),
        None => Value::Null,
    })
}

/// 让用户自己挑一个 Cursor 可执行文件。取消回 `null`——前端拿 `if (picked)` 判断，
/// 报错会被当成「选择失败」弹红字。
#[tauri::command(async)]
pub fn cursor_select_executable_path(app: AppHandle) -> Result<Value, String> {
    let mut dialog = app.dialog().file().set_title("选择 Cursor 可执行文件");
    #[cfg(windows)]
    {
        dialog = dialog.add_filter("Cursor", &["exe"]);
    }
    let Some(picked) = dialog.blocking_pick_file() else {
        return Ok(Value::Null);
    };
    let path = picked
        .into_path()
        .map_err(|e| format!("解析所选路径失败: {e}"))?;
    Ok(json!(normalize_path(&path)))
}

struct InstallCheck {
    saved_custom_path: Option<String>,
    probed_default_path: Option<String>,
}

impl InstallCheck {
    fn run(store: &Store) -> Self {
        Self {
            saved_custom_path: read_custom(store),
            probed_default_path: locate_cursor_exe(),
        }
    }

    fn to_json(&self) -> Value {
        let effective = self
            .saved_custom_path
            .as_deref()
            .or(self.probed_default_path.as_deref());
        let exists = effective.map(|p| Path::new(p).is_file()).unwrap_or(false);
        let valid = effective
            .map(|p| looks_like_cursor(Path::new(p)))
            .unwrap_or(false);
        let same_as_default = match (&self.saved_custom_path, &self.probed_default_path) {
            (Some(custom), Some(default)) => same_path(custom, default),
            _ => false,
        };

        let (status, hint) = self.verdict(effective, exists, valid, same_as_default);
        json!({
            "status": status,
            "hint": hint,
            "saved_custom_path": self.saved_custom_path,
            "probed_default_path": self.probed_default_path,
            "effective_path": effective,
            "effective_exists": exists,
            "effective_valid": valid,
            "uses_probed_default_only": self.saved_custom_path.is_none(),
            "same_as_probed_default": same_as_default,
        })
    }

    /// `err_` 开头前端一律渲染成红条，所以只有「用户配的路径真的用不了」才配用它；
    /// 探测不到默认位置只是黄条——用户手动指一下就能继续。
    fn verdict(
        &self,
        effective: Option<&str>,
        exists: bool,
        valid: bool,
        same_as_default: bool,
    ) -> (&'static str, String) {
        let Some(effective) = effective else {
            return (
                STATUS_DEFAULT_MISSING,
                "没有探测到 Cursor 安装位置。点「更改路径」手动指定 Cursor.exe。".into(),
            );
        };
        if !exists {
            return (
                "err_path_missing",
                format!(
                    "配置的 Cursor 路径不存在：{effective}。它可能被卸载或移动了，请重新指定。"
                ),
            );
        }
        if !valid {
            return (
                "err_not_cursor",
                format!(
                    "{effective} 看起来不是 Cursor 主程序（同目录下没有 resources/app）。请选择 Cursor.exe 本身。"
                ),
            );
        }
        match &self.saved_custom_path {
            None => (STATUS_OK, format!("已自动探测到 Cursor：{effective}")),
            Some(_) if same_as_default => (
                STATUS_OK,
                format!("使用的路径与自动探测结果一致：{effective}"),
            ),
            Some(custom) => (
                STATUS_CUSTOM,
                match &self.probed_default_path {
                    Some(default) => {
                        format!("使用手动指定的 Cursor：{custom}（自动探测到的是 {default}）")
                    }
                    None => format!("使用手动指定的 Cursor：{custom}（未探测到默认安装）"),
                },
            ),
        }
    }
}

#[tauri::command(async)]
pub fn cursor_check_install_path(store: State<Store>) -> Result<Value, String> {
    Ok(InstallCheck::run(&store).to_json())
}

/// 启动时把「Cursor 在哪、用户数据目录在哪」补齐。
///
/// 只在**还没配过**时才写：用户手动指过就不能被自动探测覆盖掉。两个 `*Saved` 告诉前端
/// 这次有没有真写，写了它才去刷新一遍状态并弹「已自动保存」。
#[tauri::command(async)]
pub fn cursor_ensure_local_paths(store: State<Store>) -> Result<Value, String> {
    let mut executable = read_custom(&store);
    let mut executable_saved = false;
    if executable.is_none() {
        if let Some(probed) = locate_cursor_exe() {
            write_custom(&store, Some(probed.clone()))?;
            executable = Some(probed);
            executable_saved = true;
        }
    }

    let mut data_dir = store.read(|d| d.settings.cursor_data_dir.clone());
    let mut data_dir_saved = false;
    if data_dir.trim().is_empty() {
        if let Some(probed) = super::cursor_chats::cursor_user_dir().filter(|dir| dir.is_dir()) {
            let probed = normalize_path(&probed);
            store.mutate_settings(|settings| settings.cursor_data_dir = probed.clone())?;
            data_dir = probed;
            data_dir_saved = true;
        }
    }

    Ok(json!({
        "cursorExecutablePath": executable,
        "cursorDataDir": data_dir,
        "executableSaved": executable_saved,
        "dataDirSaved": data_dir_saved,
    }))
}

// ---------------------------------------------------------------------------
// 自动更新开关
// ---------------------------------------------------------------------------

fn missing_updater_env() -> String {
    #[cfg(target_os = "macos")]
    {
        return "无法定位 HOME".to_string();
    }
    #[cfg(not(target_os = "macos"))]
    {
        "无法定位 LOCALAPPDATA".to_string()
    }
}

/// Cursor 的更新器把新版本下载到这个**目录**里。
///
/// 把目录换成一个只读的空文件，更新器就建不出它要的目录、下不动包，自动更新于是安静
/// 地失败——这是把 Cursor 钉在当前版本的通行做法，也是实测本机上生效的那一种（探测时
/// 这个路径就是个文件）。比起改 `Cursor.exe` 或它的资源包，这条只碰用户自己 AppData
/// 下的一个路径，随时能改回去。
fn updater_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        return std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("cursor-updater")
        });
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|base| base.join("cursor-updater"))
    }
}

fn auto_update_disabled_at(updater: &Path) -> bool {
    updater.is_file()
}

/// 动更新器之前先确认 Cursor 真的装着。
///
/// 不确认的话，没装 Cursor 的机器上「禁用自动更新」会一声不响地成功，用户以为生效了。
/// 错误里必须带 `cursor not found`：前端靠这句话决定弹「请在账号管理里更改路径」。
fn require_cursor_installed(store: &Store) -> Result<(), String> {
    let effective = read_custom(store).or_else(locate_cursor_exe);
    match effective {
        Some(path) if Path::new(&path).is_file() => Ok(()),
        Some(path) => Err(format!("{ERR_NOT_FOUND}: 配置的路径不存在 {path}")),
        None => Err(format!("{ERR_NOT_FOUND}: 未探测到 Cursor 安装位置")),
    }
}

#[tauri::command(async)]
pub fn cursor_check_auto_update_disabled(payload: Payload) -> Result<Value, String> {
    super::log_call("cursor_check_auto_update_disabled", &payload);
    let Some(updater) = updater_path() else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(auto_update_disabled_at(&updater)))
}

fn disable_auto_update_at(updater: &Path) -> Result<(), String> {
    if updater.is_dir() {
        fs::remove_dir_all(updater)
            .map_err(|e| format!("删除更新器目录 {} 失败: {e}", updater.display()))?;
    }
    if !updater.is_file() {
        if let Some(parent) = updater.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建 {} 失败: {e}", parent.display()))?;
        }
        fs::write(updater, b"").map_err(|e| format!("写入 {} 失败: {e}", updater.display()))?;
    }
    set_readonly(updater, true)
}

fn enable_auto_update_at(updater: &Path) -> Result<(), String> {
    if updater.is_file() {
        // 占位文件是只读的，不先摘掉这个属性 remove_file 会被拒。
        set_readonly(updater, false)?;
        fs::remove_file(updater)
            .map_err(|e| format!("删除占位文件 {} 失败: {e}", updater.display()))?;
    }
    fs::create_dir_all(updater)
        .map_err(|e| format!("恢复更新器目录 {} 失败: {e}", updater.display()))
}

fn set_readonly(path: &Path, readonly: bool) -> Result<(), String> {
    let mut perms = fs::metadata(path)
        .map_err(|e| format!("读取 {} 属性失败: {e}", path.display()))?
        .permissions();
    perms.set_readonly(readonly);
    fs::set_permissions(path, perms).map_err(|e| format!("设置 {} 属性失败: {e}", path.display()))
}

#[tauri::command(async)]
pub fn cursor_disable_auto_update(store: State<Store>) -> Result<Value, String> {
    require_cursor_installed(&store)?;
    let updater = updater_path().ok_or_else(missing_updater_env)?;
    disable_auto_update_at(&updater)?;
    Ok(Value::Null)
}

#[tauri::command(async)]
pub fn cursor_enable_auto_update(store: State<Store>) -> Result<Value, String> {
    require_cursor_installed(&store)?;
    let updater = updater_path().ok_or_else(missing_updater_env)?;
    enable_auto_update_at(&updater)?;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "linger-cursor-install-{tag}-{}-{}",
            std::process::id(),
            crate::store::now_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 造一份看起来合法的 Cursor 安装。
    fn fake_install(root: &Path) -> PathBuf {
        fs::create_dir_all(root.join("resources").join("app")).unwrap();
        let exe = root.join("Cursor.exe");
        fs::write(&exe, b"stub").unwrap();
        exe
    }

    #[test]
    fn custom_path_round_trips_and_null_clears_it() {
        let dir = temp_dir("custom");
        let store = Store::load(dir.clone());
        assert_eq!(read_custom(&store), None);

        write_custom(&store, Some("C:/x/Cursor.exe".into())).unwrap();
        assert_eq!(read_custom(&store).as_deref(), Some("C:/x/Cursor.exe"));

        // 「恢复自动探测」传的就是 null。
        write_custom(&store, None).unwrap();
        assert_eq!(read_custom(&store), None);

        // 空串等同于没配：否则前端一个空输入就会把探测结果永久顶掉。
        write_custom(&store, Some("   ".into())).unwrap();
        assert_eq!(read_custom(&store), None);

        let _ = fs::remove_dir_all(&dir);
    }

    /// 光看文件名会把随便一个同名文件当成 Cursor，而后面装 workbench 补丁要靠
    /// `resources/app` 那套布局。
    #[test]
    fn only_a_real_install_layout_counts_as_cursor() {
        let dir = temp_dir("layout");
        let exe = fake_install(&dir);
        assert!(looks_like_cursor(&exe));

        let lonely = dir.join("sub");
        fs::create_dir_all(&lonely).unwrap();
        let bare = lonely.join("Cursor.exe");
        fs::write(&bare, b"stub").unwrap();
        assert!(!looks_like_cursor(&bare), "没有 resources/app 不算");

        let other = dir.join("Code.exe");
        fs::write(&other, b"stub").unwrap();
        assert!(!looks_like_cursor(&other), "名字不对不算");
        assert!(!looks_like_cursor(&dir.join("nope.exe")), "不存在不算");

        let _ = fs::remove_dir_all(&dir);
    }

    /// 前端只有 `ok` / `info_custom_install` 不弹横幅，`err_` 开头弹红条。状态给错
    /// 的话，要么一直挂着一条消不掉的警告，要么真出问题时一声不响。
    #[test]
    fn install_status_matches_what_the_banner_expects() {
        let dir = temp_dir("status");
        let exe = normalize_path(&fake_install(&dir));

        let probed_only = InstallCheck {
            saved_custom_path: None,
            probed_default_path: Some(exe.clone()),
        }
        .to_json();
        assert_eq!(probed_only["status"], STATUS_OK);
        assert_eq!(probed_only["uses_probed_default_only"], true);
        assert_eq!(probed_only["effective_path"], exe.as_str());
        assert_eq!(probed_only["effective_valid"], true);

        // 手动指的就是探测到的那一份：不该显示成「自定义安装」。
        let same = InstallCheck {
            saved_custom_path: Some(exe.clone()),
            probed_default_path: Some(exe.clone()),
        }
        .to_json();
        assert_eq!(same["status"], STATUS_OK);
        assert_eq!(same["same_as_probed_default"], true);

        let elsewhere = normalize_path(&fake_install(&temp_dir("status-other")));
        let custom = InstallCheck {
            saved_custom_path: Some(elsewhere),
            probed_default_path: Some(exe.clone()),
        }
        .to_json();
        assert_eq!(custom["status"], STATUS_CUSTOM);
        assert_eq!(custom["same_as_probed_default"], false);

        let nothing = InstallCheck {
            saved_custom_path: None,
            probed_default_path: None,
        }
        .to_json();
        assert_eq!(nothing["status"], STATUS_DEFAULT_MISSING);
        assert_eq!(nothing["effective_path"], Value::Null);

        let missing = InstallCheck {
            saved_custom_path: Some(format!("{}/gone/Cursor.exe", normalize_path(&dir))),
            probed_default_path: None,
        }
        .to_json();
        assert!(
            missing["status"].as_str().unwrap().starts_with("err_"),
            "配的路径不存在必须是红条: {missing}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// Windows 上同一份安装的路径可能大小写、分隔符都不一样，逐字比会把它判成两份，
    /// 于是横幅永远显示「自定义安装」。
    #[test]
    fn same_path_ignores_case_and_separators() {
        assert!(same_path(r"C:\Users\a\Cursor.exe", "c:/users/a/cursor.exe"));
        assert!(!same_path(r"C:\a\Cursor.exe", r"C:\b\Cursor.exe"));
    }

    /// 禁用 = 把更新器要用的目录换成只读文件；启用 = 换回目录。**必须能来回切**：
    /// 占位文件是只读的，恢复时不先摘属性就删不掉，用户会卡在「禁用了就再也开不回来」。
    #[test]
    fn auto_update_toggle_round_trips() {
        let dir = temp_dir("updater");
        let updater = dir.join("cursor-updater");

        // 初始是目录 = 自动更新开着。
        fs::create_dir_all(&updater).unwrap();
        fs::write(updater.join("pending.zip"), b"partial").unwrap();
        assert!(!auto_update_disabled_at(&updater));

        disable_auto_update_at(&updater).unwrap();
        assert!(auto_update_disabled_at(&updater), "禁用后该是个文件");
        assert!(fs::metadata(&updater).unwrap().permissions().readonly());

        // 重复禁用不该报错（前端会连点）。
        disable_auto_update_at(&updater).unwrap();
        assert!(auto_update_disabled_at(&updater));

        enable_auto_update_at(&updater).unwrap();
        assert!(updater.is_dir(), "恢复后该是个目录");
        assert!(!auto_update_disabled_at(&updater));

        enable_auto_update_at(&updater).unwrap();
        assert!(updater.is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    /// 打真机的只读验收：`looks_like_cursor` 要求可执行文件同目录下有 `resources/app`，
    /// 这个判据是从「Electron 应用的标配布局」反推的。真实安装要是不长这样，每一个正常
    /// 安装都会被判成 `err_not_cursor` 挂红条——恰恰是最不该出问题的默认路径。
    /// 跑法：`LINGER_REAL_CURSOR_ACCEPT=1 cargo test -- --ignored real_cursor_`
    #[test]
    #[ignore = "probes the real Cursor install; run with LINGER_REAL_CURSOR_ACCEPT=1"]
    fn real_cursor_install_passes_the_layout_check() {
        if std::env::var("LINGER_REAL_CURSOR_ACCEPT").is_err() {
            return;
        }
        let exe =
            super::locate_cursor_exe().expect("真机上应能探测到 Cursor");
        println!("[real] 探测到 {exe}");
        assert!(
            looks_like_cursor(Path::new(&exe)),
            "真实安装没通过布局判据，说明判据写错了: {exe}"
        );

        let check = InstallCheck {
            saved_custom_path: None,
            probed_default_path: Some(exe),
        }
        .to_json();
        println!("[real] status={} hint={}", check["status"], check["hint"]);
        assert_eq!(check["status"], STATUS_OK);

        // 只读：只看更新器当前是什么形态，不去改它。
        let updater = updater_path().expect("Windows 上应有 LOCALAPPDATA");
        println!(
            "[real] {} 自动更新已禁用={}",
            updater.display(),
            auto_update_disabled_at(&updater)
        );
    }

    /// 没装 Cursor 时禁用自动更新必须报错，且错误里要带前端认的那句话——否则用户
    /// 只会看到一句「操作失败: ...」，不知道该去改路径。
    #[test]
    fn missing_cursor_reports_the_phrase_the_frontend_looks_for() {
        let dir = temp_dir("not-found");
        let store = Store::load(dir.clone());
        write_custom(
            &store,
            Some(format!("{}/gone/Cursor.exe", normalize_path(&dir))),
        )
        .unwrap();

        let err = require_cursor_installed(&store).unwrap_err();
        assert!(
            err.to_lowercase().contains(ERR_NOT_FOUND),
            "前端按这句话分支: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
