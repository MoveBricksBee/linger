use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

use semver::Version;
use serde_json::Value;

use super::{
    executable_file,
    versions::{capture, run, PROBE_TIMEOUT, UPDATE_TIMEOUT},
};
use crate::commands::no_window_command;

const CODEX_CASK: &str = "homebrew/cask/codex";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cli {
    Codex,
    Grok,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Channel {
    Npm {
        client: Cli,
        prefix: PathBuf,
        npm: PathBuf,
    },
    CodexCask {
        prefix: PathBuf,
    },
    Grok {
        home: PathBuf,
        unified: bool,
    },
}

impl Cli {
    fn npm_package(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Codex => ("@openai/codex", "codex", "bin/codex.js"),
            Self::Grok => ("@xai-official/grok", "grok", "bin/grok"),
        }
    }

    pub(super) fn version(self, path: &Path) -> Result<Version, String> {
        let output = run(path, &["--version"], Duration::from_secs(8))?;
        let prefixes: &[&str] = match self {
            Self::Codex => &["codex-cli ", "codex "],
            Self::Grok => &["grok ", "grok-cli ", "grok-build ", "Grok Build "],
        };
        output
            .lines()
            .find_map(|line| {
                let line = line.trim();
                let version = match prefixes.iter().find_map(|prefix| line.strip_prefix(prefix)) {
                    Some(details) => details.split_ascii_whitespace().next()?,
                    None => line,
                };
                Version::parse(version.trim_start_matches('v')).ok()
            })
            .ok_or_else(|| "客户端没有返回可识别的版本".into())
    }

    pub(super) fn channel(
        self,
        path: &Path,
        version: &Version,
        home: Option<&Path>,
    ) -> Option<Channel> {
        if !version.pre.is_empty() {
            return None;
        }
        match self {
            Self::Codex => npm_channel(self, path, version).or_else(|| codex_cask(path)),
            Self::Grok => npm_channel(self, path, version)
                .or_else(|| grok_channel(path, home?, version.major)),
        }
    }
}

impl Channel {
    pub(super) fn client(&self) -> Cli {
        match self {
            Self::Npm { client, .. } => *client,
            Self::CodexCask { .. } => Cli::Codex,
            Self::Grok { .. } => Cli::Grok,
        }
    }

    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Npm {
                client: Cli::Codex, ..
            } => "npm · @openai/codex",
            Self::Npm {
                client: Cli::Grok, ..
            } => "npm · @xai-official/grok",
            Self::CodexCask { .. } => "Homebrew · codex",
            Self::Grok { unified: false, .. } => "Grok CLI · 旧版稳定渠道",
            Self::Grok { unified: true, .. } => "Grok Build · 稳定渠道",
        }
    }

    pub(super) fn latest(&self, path: &Path, installed: &Version) -> Result<Version, String> {
        match self {
            Self::Npm { client, .. } => {
                let (package, _, _) = client.npm_package();
                let (body, _) = fetch(
                    &format!(
                        "https://registry.npmjs.org/{}/latest",
                        package.replace('/', "%2f")
                    ),
                    &[],
                    256 * 1024,
                )?;
                let release: Value =
                    serde_json::from_slice(&body).map_err(|_| "npm 版本记录无法读取")?;
                if release["name"] != package {
                    return Err("npm 返回了不同的包名".into());
                }
                let version = stable_version(release["version"].as_str())?;
                if *client == Cli::Grok && version.major != installed.major {
                    return Err(
                        "npm 最新版属于不同的 Grok 主版本，请在原安装渠道确认升级方式".into(),
                    );
                }
                Ok(version)
            }
            Self::CodexCask { prefix } => {
                let (location, _) = capture(brew(prefix).arg("--prefix"), PROBE_TIMEOUT)?;
                if dunce::canonicalize(location.trim()).ok().as_ref() != Some(prefix) {
                    return Err("Homebrew 前缀与 Codex CLI 安装不一致".into());
                }
                let (body, _) = capture(
                    brew(prefix).args(["info", "--json=v2", "--cask", CODEX_CASK]),
                    PROBE_TIMEOUT,
                )?;
                let data: Value =
                    serde_json::from_str(&body).map_err(|_| "Homebrew 版本记录无法读取")?;
                let row = &data["casks"][0];
                let installed_versions = &row["installed"];
                let installed_official = installed_versions
                    .as_str()
                    .is_some_and(|value| value == installed.to_string())
                    || installed_versions.as_array().is_some_and(|values| {
                        values.iter().any(|value| value == &installed.to_string())
                    });
                if row["token"] != "codex" || row["tap"] != "homebrew/cask" || !installed_official {
                    return Err("Homebrew 未确认此 Codex CLI 安装".into());
                }
                stable_version(row["version"].as_str())
            }
            Self::Grok { home, unified } => {
                let (stdout, _) = capture(
                    grok_maintenance(path, home).args(["update", "--check", "--json"]),
                    PROBE_TIMEOUT,
                )?;
                let latest = grok_reported_release(&stdout, installed, *unified)?;
                if *unified {
                    // The unified updater reports the selected version but omits its feed name.
                    let (body, _) = fetch("https://x.ai/cli/unified/latest", &[], 4096).or_else(|_| {
                        fetch("https://storage.googleapis.com/grok-build-public-artifacts/cli/unified/latest", &[], 4096)
                    })?;
                    if stable_version(std::str::from_utf8(&body).ok().map(str::trim))? != latest {
                        return Err(
                            "Grok 原生检查结果与统一稳定渠道不一致，请使用原更新入口".into()
                        );
                    }
                }
                Ok(latest)
            }
        }
    }

    pub(super) fn install(&self, path: &Path, latest: &Version) -> Result<String, String> {
        let (stdout, stderr) = match self {
            Self::Npm {
                client,
                prefix,
                npm,
            } => {
                let (package, _, _) = client.npm_package();
                let mut command = no_window_command(npm);
                let mut paths = npm
                    .parent()
                    .into_iter()
                    .map(Path::to_owned)
                    .collect::<Vec<_>>();
                paths.extend(
                    std::env::var_os("PATH")
                        .iter()
                        .flat_map(std::env::split_paths),
                );
                command.env(
                    "PATH",
                    std::env::join_paths(paths).map_err(|e| e.to_string())?,
                );
                command
                    .args(["install", "--global", "--prefix"])
                    .arg(prefix)
                    .args([
                        "--registry=https://registry.npmjs.org",
                        "--no-audit",
                        "--no-fund",
                    ])
                    .arg(format!("{package}@{latest}"));
                capture(&mut command, UPDATE_TIMEOUT)?
            }
            Self::CodexCask { prefix } => capture(
                brew(prefix).args(["upgrade", "--cask", CODEX_CASK]),
                UPDATE_TIMEOUT,
            )?,
            Self::Grok { home, unified } => {
                let mut command = grok_maintenance(path, home);
                command.arg("update");
                if !unified {
                    command.arg("--stable");
                }
                capture(
                    command.arg("--version").arg(latest.to_string()),
                    UPDATE_TIMEOUT,
                )?
            }
        };
        Ok(stdout + &stderr)
    }
}

fn grok_maintenance(path: &Path, home: &Path) -> std::process::Command {
    let mut command = no_window_command(path);
    crate::client_accounts::grok::configure(&mut command, &home.join(".grok"));
    command.current_dir(home);
    command
}

fn grok_reported_release(
    body: &str,
    installed: &Version,
    unified: bool,
) -> Result<Version, String> {
    let release: Value =
        serde_json::from_str(body).map_err(|_| "无法读取 Grok 原生版本检查结果")?;
    if let Some(error) = release["error"].as_str().filter(|error| !error.is_empty()) {
        return Err(error.chars().take(280).collect());
    }
    let version = installed.to_string();
    if release["currentVersion"] != version
        || (unified && release["installedVersion"] != version)
        || (!unified && (release["channel"] != "stable" || release["installer"] != "internal"))
    {
        return Err("Grok 未确认选定安装的版本和稳定渠道，请使用原更新入口".into());
    }
    let latest = stable_version(release["latestVersion"].as_str())?;
    if latest.major != installed.major {
        return Err("Grok 返回了不同主版本，请在原更新入口确认迁移方式".into());
    }
    Ok(latest)
}

fn stable_version(value: Option<&str>) -> Result<Version, String> {
    value
        .and_then(|version| Version::parse(version).ok())
        .filter(|version| version.pre.is_empty())
        .ok_or_else(|| "发布源没有返回稳定版本".into())
}

fn npm_channel(client: Cli, path: &Path, version: &Version) -> Option<Channel> {
    let (name, command, script) = client.npm_package();
    let parent = dunce::canonicalize(path.parent()?).ok()?;
    let (prefix, package, npm) = if cfg!(windows) {
        if !path.extension()?.eq_ignore_ascii_case("cmd")
            || !path.file_stem()?.eq_ignore_ascii_case(command)
        {
            return None;
        }
        let shim = read_small(path, 32 * 1024)?.to_ascii_lowercase();
        let target = format!("node_modules/{name}/{script}");
        if !shim.contains(&target) && !shim.contains(&target.replace('/', "\\")) {
            return None;
        }
        (
            parent.clone(),
            parent.join("node_modules").join(name),
            parent.join("npm.cmd"),
        )
    } else {
        let prefix = parent.parent()?.to_owned();
        if path.file_name()? != command || parent != prefix.join("bin") {
            return None;
        }
        let package = prefix.join("lib/node_modules").join(name);
        if !same_file::is_same_file(path, package.join(script)).ok()? {
            return None;
        }
        (prefix, package, parent.join("npm"))
    };
    let npm = if executable_file(&npm) {
        npm
    } else {
        super::CommandSearch::from_host(None)
            .find(if cfg!(windows) { "npm.cmd" } else { "npm" }, false)?
    };
    let meta: Value =
        serde_json::from_str(&read_small(&package.join("package.json"), 128 * 1024)?).ok()?;
    (meta["name"] == name
        && meta["version"] == version.to_string()
        && meta["bin"][command] == script
        && executable_file(&npm))
    .then_some(Channel::Npm {
        client,
        prefix,
        npm,
    })
}

fn codex_cask(path: &Path) -> Option<Channel> {
    if !cfg!(target_os = "macos")
        || path.file_name()? != "codex"
        || !fs::symlink_metadata(path).ok()?.is_symlink()
    {
        return None;
    }
    let bin = dunce::canonicalize(path.parent()?).ok()?;
    let prefix = bin.parent()?.to_owned();
    if bin != prefix.join("bin") || !executable_file(&bin.join("brew")) {
        return None;
    }
    let cask = dunce::canonicalize(prefix.join("Caskroom/codex")).ok()?;
    let target = dunce::canonicalize(path).ok()?;
    let mut parts = target.strip_prefix(cask).ok()?.iter();
    Version::parse(parts.next()?.to_str()?).ok()?;
    let rest = parts.collect::<PathBuf>();
    (rest == Path::new("bin/codex")
        || (rest.components().count() == 1 && rest.to_str()?.starts_with("codex-")))
    .then_some(Channel::CodexCask { prefix })
}

fn brew(prefix: &Path) -> std::process::Command {
    let mut command = no_window_command(prefix.join("bin/brew"));
    command
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("HOMEBREW_NO_ANALYTICS", "1");
    command
}

fn grok_channel(path: &Path, home: &Path, major: u64) -> Option<Channel> {
    if !cfg!(unix) || !matches!(major, 1 | 2) || path.file_name()? != "grok" {
        return None;
    }
    let home = dunce::canonicalize(home).ok()?;
    let bin = dunce::canonicalize(path.parent()?).ok()?;
    if bin != home.join(".grok/bin") && bin != home.join(".local/bin") {
        return None;
    }
    let target = dunce::canonicalize(path).ok()?;
    let downloads = dunce::canonicalize(home.join(".grok/downloads")).ok()?;
    let launcher = home.join(".grok/bin/grok");
    let prefix = if major == 2 { "agent-host-" } else { "grok-" };
    (target.parent() == Some(&downloads)
        && target.file_name()?.to_str()?.starts_with(prefix)
        && same_file::is_same_file(path, launcher).ok()?)
    .then_some(Channel::Grok {
        home,
        unified: major == 2,
    })
}

pub(super) fn read_small(path: &Path, max: usize) -> Option<String> {
    let mut buffer = String::new();
    fs::File::open(path)
        .ok()?
        .take(max as u64 + 1)
        .read_to_string(&mut buffer)
        .ok()?;
    (buffer.len() <= max).then_some(buffer)
}

pub(super) fn fetch(
    url: &str,
    query: &[(&str, &str)],
    max: usize,
) -> Result<(Vec<u8>, u16), String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(5))
        .https_only(true)
        .user_agent(concat!("Linger/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client
        .get(url)
        .query(query)
        .send()
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let mut body = Vec::new();
    response
        .by_ref()
        .take(max as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|e| e.to_string())?;
    if body.len() > max {
        return Err("发布源返回的数据过大".into());
    }
    Ok((body, status))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn executable(path: &Path, script: &str) {
        fs::write(path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn npm_uses_the_owning_prefix_and_preserves_another_installation() {
        let fixture = tempfile::tempdir().unwrap();
        for (client, output) in [
            (Cli::Codex, "codex-cli 1.0.105"),
            (Cli::Grok, "grok 1.0.105 (d16a63479a2e)"),
        ] {
            let (package, command, script) = client.npm_package();
            let install = |name| {
                let prefix = fixture.path().join(command).join(name);
                let pkg = prefix.join("lib/node_modules").join(package);
                fs::create_dir_all(pkg.join("bin")).unwrap();
                fs::create_dir_all(prefix.join("bin")).unwrap();
                let metadata = serde_json::json!({
                    "name": package, "version": "1.0.105", "bin": { (command): script },
                });
                fs::write(pkg.join("package.json"), metadata.to_string()).unwrap();
                executable(
                    &pkg.join(script),
                    &format!("#!/bin/sh\nprintf '%s\\n' '{output}'\n"),
                );
                let launcher = prefix.join("bin").join(command);
                symlink(pkg.join(script), &launcher).unwrap();
                executable(&prefix.join("bin/npm"), concat!(
                    "#!/bin/sh\n",
                    "[ \"$1\" = install ] && [ \"$2\" = --global ] && [ \"$3\" = --prefix ] || exit 2\n",
                    "printf '%s' \"$8\" > \"$4/update-arguments\"\n",
                ));
                (prefix, launcher)
            };
            let (left, program) = install("selected prefix");
            let (right, _) = install("other prefix");
            let version = client.version(&program).unwrap();
            let channel = client.channel(&program, &version, None).unwrap();
            channel.install(&program, &Version::new(1, 0, 106)).unwrap();
            assert_eq!(
                fs::read_to_string(left.join("update-arguments")).unwrap(),
                format!("{package}@1.0.106")
            );
            assert!(!right.join("update-arguments").exists());
            assert!(client
                .channel(&program, &Version::new(1, 0, 104), None)
                .is_none());
        }
    }

    #[test]
    fn grok_install_layout_never_confuses_legacy_and_unified_channels() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".grok/bin");
        let downloads = home.path().join(".grok/downloads");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&downloads).unwrap();
        let program = bin.join("grok");
        let old = downloads.join("grok-1.0.106-macos-x86_64");
        executable(&old, "#!/bin/sh\nexit 0\n");
        symlink(old, &program).unwrap();
        assert!(matches!(
            grok_channel(&program, home.path(), 1),
            Some(Channel::Grok { unified: false, .. })
        ));
        assert!(grok_channel(&program, home.path(), 2).is_none());
        let new = downloads.join("agent-host-2.0.15-macos-x86_64");
        executable(&new, "#!/bin/sh\nexit 0\n");
        fs::remove_file(&program).unwrap();
        symlink(new, &program).unwrap();
        assert!(matches!(
            grok_channel(&program, home.path(), 2),
            Some(Channel::Grok { unified: true, .. })
        ));
        assert!(grok_channel(&program, home.path(), 1).is_none());
    }

    #[test]
    fn grok_native_reports_must_confirm_version_and_channel() {
        let legacy = r#"{"currentVersion":"1.0.105","latestVersion":"1.0.106","updateAvailable":true,"installer":"internal","channel":"stable","error":null}"#;
        let installed = Version::new(1, 0, 105);
        assert_eq!(
            grok_reported_release(legacy, &installed, false).unwrap(),
            Version::new(1, 0, 106)
        );
        assert!(
            grok_reported_release(&legacy.replace("stable", "alpha"), &installed, false).is_err()
        );
        assert!(
            grok_reported_release(&legacy.replace("1.0.106", "2.0.15"), &installed, false).is_err()
        );
        let unified = r#"{"currentVersion":"2.0.13","installedVersion":"2.0.13","latestVersion":"2.0.15","updateAvailable":true}"#;
        let installed = Version::new(2, 0, 13);
        assert_eq!(
            grok_reported_release(unified, &installed, true).unwrap(),
            Version::new(2, 0, 15)
        );
        assert!(
            grok_reported_release(&unified.replacen("2.0.13", "2.0.14", 1), &installed, true)
                .is_err()
        );
    }
}
