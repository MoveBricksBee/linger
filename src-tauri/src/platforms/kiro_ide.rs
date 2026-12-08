use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{commands::no_window_command, host, store::Store};

pub const PLATFORM: &str = "kiro-ide";
pub const PREFIX: &str = "kiro-ide-";
pub const ACCOUNT: &str = "kiroIdeAccount";

const EXTENSION: &str = include_str!("kiro_ide_bridge.cjs");
const MANIFEST: &str = r#"{
    "name": "linger-kiro-workspace",
    "publisher": "linger",
    "version": "0.1.0",
    "engines": {"vscode":"^1.80.0"},
    "activationEvents": ["onStartupFinished"],
    "main": "./bridge.cjs",
    "capabilities": {"untrustedWorkspaces":{"supported":false}}
}"#;

pub fn install_exe() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("LINGER_KIRO_IDE_EXE")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_file() && !host::is_app_translocation(path))
    {
        return Ok(path);
    }
    #[cfg(target_os = "macos")]
    {
        return host::find_macos_app_exe(&host::macos_bundle_candidates(
            dirs::home_dir().as_deref(),
            "Kiro.app",
        ));
    }
    #[cfg(windows)]
    {
        return [
            std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("Programs")),
            std::env::var_os("ProgramFiles").map(PathBuf::from),
        ]
        .into_iter()
        .flatten()
        .map(|root| root.join("Kiro/Kiro.exe"))
        .find(|path| path.is_file())
        .ok_or("没有找到应用：Kiro IDE".into());
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    Err("当前系统不支持连接 Kiro IDE".into())
}

pub(crate) fn check_compatibility(exe: &Path) -> Result<(), String> {
    let parent = exe.parent().ok_or("Kiro IDE 安装路径无效")?;
    let resources = if cfg!(target_os = "macos") {
        parent.join("../Resources/app")
    } else {
        parent.join("resources/app")
    };
    let data: serde_json::Value = serde_json::from_slice(
        &fs::read(resources.join("product.json"))
            .map_err(|_| "Kiro IDE 安装不完整，请重新安装官方版本")?,
    )
    .map_err(|_| "无法读取 Kiro IDE 版本")?;
    let version = data["version"]
        .as_str()
        .and_then(|value| semver::Version::parse(value).ok());
    if data["applicationName"] != "kiro"
        || !version.is_some_and(|v| v.major == 1 && v >= semver::Version::new(1, 6, 42))
    {
        return Err("请安装支持本地会话接入的 Kiro IDE 1.6.42 或更新的 1.x 发行版".into());
    }
    Ok(())
}

pub(crate) struct Workspace {
    pub(crate) path: PathBuf,
    root: PathBuf,
    pub(crate) connect: Mutex<()>,
}

#[derive(Deserialize)]
struct Endpoint {
    workspace: PathBuf,
    secret: String,
    port: u16,
}

impl Workspace {
    pub(crate) fn new(store: &Store, path: &str) -> Result<Self, String> {
        let path = dunce::canonicalize(path).map_err(|_| "Kiro IDE 项目目录不可用")?;
        if !path.is_dir() || path.to_str().is_none() {
            return Err("Kiro IDE 会话需要可访问的本地项目目录".into());
        }
        Ok(Self {
            path,
            root: store.dir().join("kiro-ide"),
            connect: Mutex::new(()),
        })
    }

    pub(crate) fn connect(&self) -> Result<BufReader<TcpStream>, String> {
        let exe = install_exe()?;
        check_compatibility(&exe)?;
        let sockets = self.root.join("connections");
        let report = sockets.join(self.report_name());
        if let Ok(connected) = self.read_endpoint(&report) {
            return Ok(connected);
        }
        let key = self.report_name();
        // Kiro reuses an Extension Development Host with the same extension
        // path. Separate paths keep two projects in independent IDE windows.
        let extension = self
            .root
            .join("bridge-v1")
            .join(key.trim_end_matches(".json"));
        private_directory(&extension)?;
        private_directory(&sockets)?;
        write_if_changed(&extension.join("package.json"), MANIFEST)?;
        write_if_changed(&extension.join("bridge.cjs"), EXTENSION)?;
        // This launch uses Kiro's own login and settings in a Linger-owned IDE profile.
        // It leaves any other running Kiro windows with their original profiles.
        let mut process = no_window_command(exe);
        let mut development = std::ffi::OsString::from("--extensionDevelopmentPath=");
        development.push(&extension);
        process
            .arg(development)
            .arg("--user-data-dir")
            .arg(self.root.join("profile"))
            .arg("--extensions-dir")
            .arg(self.root.join("extensions"))
            .arg("--new-window")
            .arg(&self.path)
            .env("LINGER_KIRO_IDE_BRIDGE_ROOT", &sockets)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = process
            .spawn()
            .map_err(|e| format!("无法打开 Kiro IDE 项目：{e}"))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        let deadline = Instant::now() + Duration::from_secs(42);
        while Instant::now() < deadline {
            if let Ok(connected) = self.read_endpoint(&report) {
                return Ok(connected);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err("Kiro IDE 未确认项目连接，请打开该项目、确认工作区信任，再重试".into())
    }

    fn report_name(&self) -> String {
        let path = self.path.to_string_lossy();
        let key = if cfg!(windows) {
            path.to_lowercase()
        } else {
            path.into_owned()
        };
        format!("{:x}.json", Sha256::digest(key.as_bytes()))
    }

    fn read_endpoint(&self, report: &Path) -> Result<BufReader<TcpStream>, String> {
        use std::io::Read;
        let mut bytes = Vec::new();
        fs::File::open(report)
            .and_then(|file| file.take(8193).read_to_end(&mut bytes))
            .map_err(|_| "未找到 Kiro IDE 项目连接")?;
        let endpoint: Endpoint =
            serde_json::from_slice(&bytes).map_err(|_| "Kiro IDE 连接记录无效")?;
        if bytes.len() > 8192
            || endpoint.port == 0
            || endpoint.secret.len() != 64
            || !endpoint.secret.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !same_file::is_same_file(&endpoint.workspace, &self.path).unwrap_or(false)
        {
            return Err("Kiro IDE 连接记录与指定项目不一致".into());
        }
        let address = SocketAddr::from(([127, 0, 0, 1], endpoint.port));
        let timeout = Duration::from_secs(3);
        let mut stream =
            TcpStream::connect_timeout(&address, timeout).map_err(|_| "Kiro IDE 窗口离线")?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| e.to_string())?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|e| e.to_string())?;
        writeln!(stream, "{}", endpoint.secret).map_err(|_| "Kiro IDE 项目连接失败")?;
        let mut reader = BufReader::new(stream);
        let mut response = String::new();
        reader
            .by_ref()
            .take(512)
            .read_line(&mut response)
            .map_err(|_| "Kiro IDE 项目连接未确认")?;
        if serde_json::from_str::<serde_json::Value>(&response)
            .ok()
            .is_none_or(|response| response["ready"] != true)
        {
            return Err("Kiro IDE 未确认指定项目的代理连接".into());
        }
        reader
            .get_ref()
            .set_read_timeout(None)
            .map_err(|e| e.to_string())?;
        Ok(reader)
    }
}

fn private_directory(directory: &Path) -> Result<(), String> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(true)
        .create(directory)
        .map_err(|e| format!("无法准备 Kiro IDE 连接目录：{e}"))
}

fn write_if_changed(path: &Path, content: &str) -> Result<(), String> {
    if fs::read_to_string(path).ok().as_deref() == Some(content) {
        return Ok(());
    }
    let mut temporary =
        tempfile::NamedTempFile::new_in(path.parent().ok_or("Kiro IDE 连接目录无效")?)
            .map_err(|e| e.to_string())?;
    temporary
        .write_all(content.as_bytes())
        .map_err(|e| e.to_string())?;
    temporary.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn valid_session_id(id: &str) -> bool {
    let Some(uuid) = id.strip_prefix("sess_") else {
        return false;
    };
    uuid.len() == 36
        && uuid.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}
