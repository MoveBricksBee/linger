use std::env;
use std::path::Path;
use std::process::Command;

const BOUND_HOME: &str = "LINGER_BOUND_CODEX_HOME";
const DESKTOP_HOME: &str = "LINGER_DESKTOP_CODEX_HOME";

/// The engine receives the selected account's CODEX_HOME. A GUI launched from
/// one of its tools also needs the original desktop setting, including unset.
pub(super) fn remember_desktop(command: &mut Command, profile: &Path) {
    command.env(BOUND_HOME, profile);
    match env::var_os("CODEX_HOME").filter(|value| !value.is_empty()) {
        Some(home) => command.env(DESKTOP_HOME, home),
        None => command.env_remove(DESKTOP_HOME),
    };
}

fn same_directory(left: &Path, right: &Path) -> bool {
    left == right || same_file::is_same_file(left, right).unwrap_or(false)
}

fn desktop_home<'a>(
    current: &'a Path,
    bound: Option<&Path>,
    desktop: Option<&'a Path>,
    data_dir: Option<&Path>,
) -> Option<&'a Path> {
    if let Some(bound) = bound {
        return if same_directory(current, bound) {
            desktop
        } else {
            Some(current)
        };
    }
    // Owners from before the desktop setting was passed down can outlive an
    // update. Recognize this installation's private login directory.
    if let Some(dir) = data_dir {
        let profiles = dir.join(super::Client::Codex.profile_root());
        let resolved = dunce::canonicalize(current);
        if resolved
            .as_deref()
            .unwrap_or(current)
            .parent()
            .is_some_and(|parent| same_directory(parent, &profiles))
        {
            return None;
        }
    }
    Some(current)
}

/// Called only during single-threaded GUI startup. Writer children keep their
/// explicitly bound environment through the separate worker entry point.
pub(crate) fn restore_for_desktop(data_dir: Option<&Path>) {
    let bound = env::var_os(BOUND_HOME);
    let desktop = env::var_os(DESKTOP_HOME);
    env::remove_var(BOUND_HOME);
    env::remove_var(DESKTOP_HOME);

    let Some(current) = env::var_os("CODEX_HOME").filter(|value| !value.is_empty()) else {
        return;
    };
    let current = Path::new(&current);
    match desktop_home(
        current,
        bound.as_deref().map(Path::new),
        desktop
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(Path::new),
        data_dir,
    ) {
        Some(home) if home != current => env::set_var("CODEX_HOME", home),
        None => env::remove_var("CODEX_HOME"),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_relaunch_uses_original_home_for_registered_and_private_profiles() {
        let root = env::temp_dir().join(crate::store::gen_id("linger-codex-home-"));
        let profiles = root.join("linger").join("codex-login-profiles");
        let data_dir = profiles.parent();
        let private = profiles.join("profile-1");
        let imported = root.join("registered-elsewhere");
        let custom = root.join("custom-desktop");
        let lookalike = root.join("another-app/codex-login-profiles/profile-1");
        for directory in [&private, &imported, &custom, &lookalike] {
            std::fs::create_dir_all(directory).unwrap();
        }

        assert_eq!(desktop_home(&private, None, None, data_dir), None);
        assert_eq!(
            desktop_home(&lookalike, None, None, data_dir),
            Some(lookalike.as_path())
        );
        assert_eq!(
            desktop_home(&custom, None, None, data_dir),
            Some(custom.as_path())
        );
        for profile in [&private, &imported] {
            assert_eq!(desktop_home(profile, Some(profile), None, data_dir), None);
            assert_eq!(
                desktop_home(profile, Some(profile), Some(&custom), data_dir),
                Some(custom.as_path())
            );
            // An explicit override in the launching shell still takes effect.
            assert_eq!(
                desktop_home(&custom, Some(profile), None, data_dir),
                Some(custom.as_path())
            );
        }
        #[cfg(unix)]
        {
            let alias = root.join("profile-link");
            std::os::unix::fs::symlink(&private, &alias).unwrap();
            assert_eq!(desktop_home(&alias, None, None, data_dir), None);
            assert_eq!(
                desktop_home(&alias, Some(&private), Some(&custom), data_dir),
                Some(custom.as_path())
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
