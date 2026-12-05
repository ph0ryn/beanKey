//! OS-standard locations for models and the daemon's process lock.

use std::path::{Path, PathBuf};

use crate::CliError;

/// Operating systems beanKey supports.
// Both variants are exercised by unit tests on either host.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Platform {
    MacOs,
    Linux,
}

impl Platform {
    #[cfg(target_os = "macos")]
    const CURRENT: Self = Self::MacOs;
    #[cfg(target_os = "linux")]
    const CURRENT: Self = Self::Linux;
}

/// The standard user directory holding beanKey's fixed models.
pub fn models_directory() -> Result<PathBuf, CliError> {
    models_directory_on(
        Platform::CURRENT,
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("XDG_DATA_HOME").as_deref(),
    )
    .ok_or(CliError::ModelsDirectoryUnavailable)
}

/// Path of the daemon process lock, when the OS-standard runtime directory is
/// available.
pub fn daemon_lock_path() -> Option<PathBuf> {
    daemon_lock_path_on(
        Platform::CURRENT,
        std::env::var_os("HOME").as_deref(),
        std::env::var_os("XDG_RUNTIME_DIR").as_deref(),
    )
}

fn models_directory_on(
    platform: Platform,
    home: Option<&std::ffi::OsStr>,
    xdg_data_home: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    match platform {
        Platform::MacOs => {
            Some(Path::new(home?).join("Library/Application Support/beanKey/models"))
        }
        Platform::Linux => xdg_data_home
            .map(Path::new)
            .filter(|directory| directory.is_absolute())
            .map(|directory| directory.join("beankey/models"))
            .or_else(|| Some(Path::new(home?).join(".local/share/beankey/models"))),
    }
}

fn daemon_lock_path_on(
    platform: Platform,
    home: Option<&std::ffi::OsStr>,
    xdg_runtime_directory: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    match platform {
        Platform::MacOs => {
            Some(Path::new(home?).join("Library/Caches/beanKey/runtime/beankey/daemon.lock"))
        }
        Platform::Linux => xdg_runtime_directory
            .map(Path::new)
            .filter(|directory| directory.is_absolute())
            .map(|directory| directory.join("beankey/daemon.lock")),
    }
}

#[cfg(test)]
mod tests {
    use super::{Platform, daemon_lock_path_on, models_directory_on};
    use std::ffi::OsString;
    use std::path::PathBuf;

    fn os_string(value: &str) -> OsString {
        OsString::from(value)
    }

    #[test]
    fn macos_uses_application_support_for_models_and_caches_for_the_lock() {
        let home = os_string("/Users/test");
        assert_eq!(
            models_directory_on(Platform::MacOs, Some(&home), None).unwrap(),
            PathBuf::from("/Users/test/Library/Application Support/beanKey/models")
        );
        assert_eq!(
            daemon_lock_path_on(Platform::MacOs, Some(&home), None).unwrap(),
            PathBuf::from("/Users/test/Library/Caches/beanKey/runtime/beankey/daemon.lock")
        );
    }

    #[test]
    fn linux_prefers_an_absolute_xdg_data_home() {
        let home = os_string("/home/test");
        let data_home = os_string("/var/data/test");
        assert_eq!(
            models_directory_on(Platform::Linux, Some(&home), Some(&data_home)).unwrap(),
            PathBuf::from("/var/data/test/beankey/models")
        );
    }

    #[test]
    fn linux_falls_back_to_the_home_data_directory_for_relative_xdg_values() {
        let home = os_string("/home/test");
        for data_home in ["relative/data", ""] {
            let data_home = os_string(data_home);
            assert_eq!(
                models_directory_on(Platform::Linux, Some(&home), Some(&data_home)).unwrap(),
                PathBuf::from("/home/test/.local/share/beankey/models")
            );
        }
    }

    #[test]
    fn linux_lock_requires_an_absolute_xdg_runtime_directory() {
        let runtime = os_string("/run/user/1000");
        assert_eq!(
            daemon_lock_path_on(Platform::Linux, None, Some(&runtime)).unwrap(),
            PathBuf::from("/run/user/1000/beankey/daemon.lock")
        );

        let relative = os_string("runtime");
        assert_eq!(
            daemon_lock_path_on(Platform::Linux, None, Some(&relative)),
            None
        );
        assert_eq!(daemon_lock_path_on(Platform::Linux, None, None), None);
    }

    #[test]
    fn missing_home_leaves_the_models_directory_undetermined() {
        assert_eq!(models_directory_on(Platform::MacOs, None, None), None);
        assert_eq!(models_directory_on(Platform::Linux, None, None), None);
    }
}
