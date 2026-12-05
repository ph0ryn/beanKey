//! Stops a running `beankey-daemon` so it reloads newly installed models.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::Path;

use crate::CliError;

/// Result of asking a running daemon to restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// No daemon holds the process lock.
    NotRunning,
    /// The daemon holding the lock received `SIGTERM`.
    Stopped(i32),
    /// A daemon holds the lock but did not record a usable process ID.
    UnknownProcess,
}

/// Sends `SIGTERM` to the daemon holding `lock_path`, if any.
pub fn stop_daemon(lock_path: &Path) -> Result<StopOutcome, CliError> {
    let mut lock = match File::open(lock_path) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(StopOutcome::NotRunning);
        }
        Err(error) => return Err(error.into()),
    };
    if !lock_is_held(&lock)? {
        // Release the probe lock before returning so a daemon can start later.
        // SAFETY: flock only inspects the valid descriptor.
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) };
        return Ok(StopOutcome::NotRunning);
    }
    let mut contents = String::new();
    lock.read_to_string(&mut contents)?;
    let Some(pid) = parse_daemon_pid(&contents) else {
        return Ok(StopOutcome::UnknownProcess);
    };
    // SAFETY: kill only takes plain values and does not retain pointers.
    if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
        return Ok(StopOutcome::Stopped(pid));
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        return Ok(StopOutcome::NotRunning);
    }
    Err(error.into())
}

/// Probes the exclusive lock without blocking. `true` means another process
/// holds it, which is how a live daemon advertises itself.
fn lock_is_held(lock: &File) -> Result<bool, CliError> {
    // SAFETY: flock only inspects the valid descriptor and does not retain pointers.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(false);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => Ok(true),
        _ => Err(error.into()),
    }
}

fn parse_daemon_pid(contents: &str) -> Option<i32> {
    contents.trim().parse().ok().filter(|pid| *pid > 1)
}

#[cfg(test)]
mod tests {
    use super::{StopOutcome, parse_daemon_pid, stop_daemon};
    use std::fs::{self, File, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::sync::{Mutex, MutexGuard};
    use tempfile::TempDir;

    /// Serializes tests that hold a process lock: a concurrently forked child
    /// inherits the locked descriptor until it execs, which would make an
    /// unrelated lock attempt fail spuriously.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> MutexGuard<'static, ()> {
        SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A child process that outlives the lock so the test can detect a stray signal.
    struct Child(std::process::Child);

    impl Child {
        fn sleep() -> Self {
            Self(
                std::process::Command::new("sleep")
                    .arg("30")
                    .spawn()
                    .expect("the test environment provides sleep"),
            )
        }

        fn id(&self) -> i32 {
            i32::try_from(self.0.id()).unwrap()
        }

        fn is_running(&mut self) -> bool {
            self.0.try_wait().unwrap().is_none()
        }
    }

    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn locked_file(path: &Path) -> File {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap();
        // SAFETY: flock only inspects the valid descriptor.
        let result = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(
            result,
            0,
            "flock failed: {}",
            std::io::Error::last_os_error()
        );
        lock
    }

    #[test]
    fn an_unlocked_lock_file_means_no_daemon_is_running() {
        let _serial = serial();
        let directory = TempDir::new().unwrap();
        let lock_path = directory.path().join("daemon.lock");
        let mut child = Child::sleep();
        fs::write(&lock_path, format!("{}\n", child.id())).unwrap();

        assert_eq!(stop_daemon(&lock_path).unwrap(), StopOutcome::NotRunning);
        assert!(child.is_running());
    }

    #[test]
    fn a_missing_lock_file_means_no_daemon_is_running() {
        let _serial = serial();
        let directory = TempDir::new().unwrap();
        assert_eq!(
            stop_daemon(&directory.path().join("daemon.lock")).unwrap(),
            StopOutcome::NotRunning
        );
    }

    #[test]
    fn a_locked_lock_file_without_a_usable_pid_is_left_alone() {
        let _serial = serial();
        let directory = TempDir::new().unwrap();
        let lock_path = directory.path().join("daemon.lock");
        for contents in ["", "\n", "not-a-pid\n", "0\n", "1\n", "-4\n"] {
            fs::write(&lock_path, contents).unwrap();
            let _lock = locked_file(&lock_path);
            assert_eq!(
                stop_daemon(&lock_path).unwrap(),
                StopOutcome::UnknownProcess,
                "accepted PID {contents:?}"
            );
        }
    }

    #[test]
    fn a_locked_lock_file_sends_sigterm_to_the_recorded_pid() {
        let _serial = serial();
        let directory = TempDir::new().unwrap();
        let lock_path = directory.path().join("daemon.lock");
        let mut child = Child::sleep();
        fs::write(&lock_path, format!("{}\n", child.id())).unwrap();
        let _lock = locked_file(&lock_path);

        assert_eq!(
            stop_daemon(&lock_path).unwrap(),
            StopOutcome::Stopped(child.id())
        );
        let status = child.0.wait().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }

    #[test]
    fn parses_only_positive_process_ids_above_init() {
        assert_eq!(parse_daemon_pid("4321\n"), Some(4321));
        assert_eq!(parse_daemon_pid(" 4321 "), Some(4321));
        for contents in ["", " ", "0", "1", "-1", "12x", "1\n2\n"] {
            assert_eq!(parse_daemon_pid(contents), None, "accepted {contents:?}");
        }
    }
}
