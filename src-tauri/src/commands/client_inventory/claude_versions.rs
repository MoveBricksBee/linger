use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use semver::Version;
use serde_json::Value;

use crate::{client_accounts::claude, commands::no_window_command, store::Store};

use super::versions::{capture, run, PROBE_TIMEOUT, UPDATE_TIMEOUT};

const RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Channel {
    Native { home: PathBuf },
    Homebrew { prefix: PathBuf, cask: Cask },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cask {
    Stable,
    Latest,
}

impl Cask {
    fn token(&self) -> &'static str {
        match self {
            Self::Stable => "claude-code",
            Self::Latest => "claude-code@latest",
        }
    }

    fn qualified(&self) -> String {
        format!("homebrew/cask/{}", self.token())
    }
}

pub(super) struct Release {
    pub(super) version: Version,
    pub(super) detail: Option<&'static str>,
}

impl Channel {
    pub(super) fn label(&self) -> String {
        match self {
            Self::Native { .. } => "Claude Code 用户安装".into(),
            Self::Homebrew { cask, .. } => format!("Homebrew · {}", cask.token()),
        }
    }

    pub(super) fn release(&self, installed: &Version) -> Result<Release, String> {
        match self {
            Self::Native { .. } => native_release(installed, published_version),
            Self::Homebrew { prefix, cask } => {
                let mut brew = brew_command(prefix);
                let root = capture(brew.arg("--prefix"), PROBE_TIMEOUT)?.0;
                if dunce::canonicalize(root.trim()).ok().as_ref() != Some(prefix) {
                    return Err("Homebrew 报告的安装前缀与 Claude Code 位置不一致".into());
                }
                let mut brew = brew_command(prefix);
                let json = capture(
                    brew.args(["info", "--json=v2", "--cask", &cask.qualified()]),
                    PROBE_TIMEOUT,
                )?
                .0;
                let version = cask_release(&json, cask, installed)?;
                Ok(Release {
                    version,
                    detail: None,
                })
            }
        }
    }

    pub(super) fn install(&self, store: &Store, path: &Path) -> Result<String, String> {
        let mut command = match self {
            Self::Native { home } => {
                let mut command = no_window_command(path);
                if let Some(profile) = claude::active_profile(store)? {
                    profile.configure(&mut command);
                }
                command.arg("update").current_dir(home);
                command
            }
            Self::Homebrew { prefix, cask } => {
                let mut command = brew_command(prefix);
                command.args(["upgrade", "--cask", &cask.qualified()]);
                command
            }
        };
        capture(&mut command, UPDATE_TIMEOUT).map(|(stdout, stderr)| stdout + &stderr)
    }
}

pub(super) fn channel(path: &Path, home: Option<&Path>) -> Option<Channel> {
    if !cfg!(any(target_os = "macos", target_os = "linux"))
        || !fs::symlink_metadata(path).ok()?.is_symlink()
        || path.file_name()? != "claude"
    {
        return None;
    }
    let target = dunce::canonicalize(path).ok()?;
    let launcher = dunce::canonicalize(path.parent()?).ok()?.join("claude");
    if let Some(home) = home.and_then(|home| dunce::canonicalize(home).ok()) {
        let native_versions = home.join(".local/share/claude/versions");
        if launcher == home.join(".local/bin/claude")
            && target.parent() == Some(native_versions.as_path())
            && target
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| Version::parse(name).is_ok())
        {
            return Some(Channel::Native { home });
        }
    }
    let prefix = launcher.parent()?.parent()?.to_owned();
    if launcher != prefix.join("bin/claude") || !super::executable_file(&prefix.join("bin/brew")) {
        return None;
    }
    let caskroom = dunce::canonicalize(prefix.join("Caskroom")).ok()?;
    let install = target.strip_prefix(caskroom).ok()?;
    let mut parts = install.iter();
    let cask = match parts.next()?.to_str()? {
        "claude-code" => Cask::Stable,
        "claude-code@latest" => Cask::Latest,
        _ => return None,
    };
    Version::parse(parts.next()?.to_str()?).ok()?;
    (parts.next()?.to_str()? == "claude" && parts.next().is_none())
        .then_some(Channel::Homebrew { prefix, cask })
}

pub(super) fn version(path: &Path) -> Result<Version, String> {
    let output = run(path, &["--version"], Duration::from_secs(8))?;
    output
        .lines()
        .find_map(|line| Version::parse(line.trim().strip_suffix(" (Claude Code)")?).ok())
        .ok_or_else(|| "无法确认 Claude Code 版本".into())
}

fn brew_command(prefix: &Path) -> Command {
    let mut command = no_window_command(prefix.join("bin/brew"));
    command
        .env("HOMEBREW_NO_ANALYTICS", "1")
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("HOMEBREW_NO_INSTALL_CLEANUP", "1")
        .env("HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK", "1")
        .env("HOMEBREW_NO_ASK", "1")
        .env("HOMEBREW_NO_SUDO", "1");
    command
}

fn cask_release(text: &str, cask: &Cask, installed: &Version) -> Result<Version, String> {
    let data: Value = serde_json::from_str(text).map_err(|_| "Homebrew 未返回可读取的版本信息")?;
    let error = "Homebrew 的安装记录与当前 Claude Code 程序不一致";
    let rows = data["casks"]
        .as_array()
        .filter(|rows| rows.len() == 1)
        .ok_or(error)?;
    let row = &rows[0];
    let registered = row["installed"]
        .as_str()
        .and_then(|value| Version::parse(value).ok());
    if row["token"] != cask.token()
        || row["tap"] != "homebrew/cask"
        || registered.as_ref() != Some(installed)
    {
        return Err(error.into());
    }
    row["version"]
        .as_str()
        .and_then(|value| Version::parse(value).ok())
        .ok_or_else(|| "Homebrew 未返回有效的候选版本".into())
}

fn native_release(
    installed: &Version,
    published: impl Fn(&str) -> Result<Version, String>,
) -> Result<Release, String> {
    let stable = published("stable")?;
    let latest = published("latest")?;
    if stable > latest {
        return Err("Claude Code 官方发布频道的版本信息不一致".into());
    }
    // The native updater honors local and managed policies, including stable
    // downgrades. Only offer an upgrade when either official channel can move
    // forward. The CLI still chooses the actual release and enforces its pins.
    if stable > *installed {
        return Ok(Release {
            version: stable,
            detail: None,
        });
    }
    Ok(Release {
        detail: (latest > *installed)
            .then_some("最新发布高于本机版本，请通过 Claude Code 当前发布频道更新"),
        version: latest,
    })
}

fn published_version(track: &str) -> Result<Version, String> {
    let response = reqwest::blocking::Client::builder()
        .min_tls_version(reqwest::tls::Version::TLS_1_2)
        .https_only(true)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .build()
        .and_then(|client| client.get(format!("{RELEASES}/{track}")).send())
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|e| format!("无法获取 Claude Code 官方版本：{e}"))?;
    let mut text = String::new();
    response
        .take(129)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() > 128 {
        return Err("Claude Code 官方版本响应过长".into());
    }
    Version::parse(text.trim()).map_err(|_| "Claude Code 官方版本格式无效".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_release_requires_an_upgrade_in_both_channels() {
        let published = |track: &str| {
            Ok(Version::new(
                2,
                1,
                if track == "stable" { 332 } else { 337 },
            ))
        };
        let behind_stable = native_release(&Version::new(2, 1, 328), published).unwrap();
        assert_eq!(behind_stable.version, Version::new(2, 1, 332));
        assert_eq!(behind_stable.detail, None);
        let between = native_release(&Version::new(2, 1, 335), published).unwrap();
        assert_eq!(between.version, Version::new(2, 1, 337));
        assert!(between.detail.is_some());
        let current = native_release(&Version::new(2, 1, 337), published).unwrap();
        assert_eq!(current.version, Version::new(2, 1, 337));
        assert_eq!(current.detail, None);
    }

    #[test]
    fn cask_release_requires_the_matching_official_install() {
        let installed = Version::new(2, 1, 328);
        let reply = r#"{"casks":[{"token":"claude-code@latest","tap":"homebrew/cask",
                "installed":"2.1.328","version":"2.1.337"}]}"#;
        assert_eq!(
            cask_release(reply, &Cask::Latest, &installed),
            Ok(Version::new(2, 1, 337))
        );
        assert!(cask_release(reply, &Cask::Stable, &installed).is_err());
        assert!(cask_release(reply, &Cask::Latest, &Version::new(2, 1, 326)).is_err());
        assert!(cask_release(
            &reply.replace("homebrew/cask", "custom/cask"),
            &Cask::Latest,
            &installed
        )
        .is_err());
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn homebrew_updates_only_the_cask_and_prefix_that_own_the_selected_launcher() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let fixture = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(fixture.path()).unwrap();
        let write_executable = |path: &Path, text: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let prefix = root.join("brew");
        let other = root.join("other");
        let old_cli = "Caskroom/claude-code/2.1.328/claude";
        let new_cli = "Caskroom/claude-code/2.1.332/claude";
        for installation in [&prefix, &other] {
            fs::create_dir_all(installation.join("bin")).unwrap();
            write_executable(
                &installation.join(old_cli),
                "#!/bin/sh\nprintf '2.1.328 (Claude Code)\\n'\n",
            );
            symlink(installation.join(old_cli), installation.join("bin/claude")).unwrap();
        }
        write_executable(
            &prefix.join(new_cli),
            "#!/bin/sh\nprintf '2.1.332 (Claude Code)\\n'\n",
        );
        write_executable(
            &prefix.join("bin/brew"),
            r#"#!/bin/sh
prefix=$(cd "$(dirname "$0")/.." && pwd -P)
case "$*" in
  --prefix) printf '%s\n' "$prefix" ;;
  'info --json=v2 --cask homebrew/cask/claude-code')
    printf 'A warning on stderr\n' >&2
    printf '%s\n' '{"casks":[{"token":"claude-code","tap":"homebrew/cask","installed":"2.1.328","version":"2.1.332"}]}' ;;
  'upgrade --cask homebrew/cask/claude-code')
    ln -sfn "$prefix/Caskroom/claude-code/2.1.332/claude" "$prefix/bin/claude" ;;
  *) exit 7 ;;
esac
"#,
        );
        let launcher = prefix.join("bin/claude");
        let channel = channel(&launcher, Some(&root)).unwrap();
        assert_eq!(
            channel,
            Channel::Homebrew {
                prefix,
                cask: Cask::Stable
            }
        );
        let installed = version(&launcher).unwrap();
        assert_eq!(
            channel.release(&installed).unwrap().version,
            Version::new(2, 1, 332)
        );
        let store = Store::load(root.join("store"));
        channel.install(&store, &launcher).unwrap();
        assert_eq!(version(&launcher), Ok(Version::new(2, 1, 332)));
        assert_eq!(version(&other.join("bin/claude")), Ok(installed));
    }
}
