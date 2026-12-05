//! Fixed-model setup for beanKey.
//!
//! The `beankey` binary installs beanKey's fixed models into the standard user
//! directory. Model URLs, hashes, and destinations are compiled in; the command
//! line only selects a target so users cannot redirect the download or the
//! installation path.

use std::error::Error;
use std::fmt;
use std::io;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!("beankey-cli supports macOS and Linux");

pub mod args;
pub mod daemon;
pub mod install;
pub mod paths;
pub mod spec;

pub use args::{Command, SetupTarget, USAGE, parse_arguments};
pub use daemon::{StopOutcome, stop_daemon};
pub use install::{InstallOutcome, TargetStatus, install, status};
pub use paths::{daemon_lock_path, models_directory};
pub use spec::{ArchiveFile, ArchiveSpec, FileSpec, InstallSpec, Target};

/// Failures that abort a `beankey` command.
#[derive(Debug)]
pub enum CliError {
    /// No OS-standard models directory can be derived from the environment.
    ModelsDirectoryUnavailable,
    /// Local filesystem operation failed.
    Io(io::Error),
    /// The HTTP request could not be completed.
    Http(ureq::Error),
    /// The server answered with a status other than `200 OK`.
    HttpStatus(u16),
    /// The downloaded archive could not be read.
    Zip(zip::result::ZipError),
    /// A fixed file is missing from the downloaded archive.
    MissingArchiveEntry(String),
    /// The downloaded bytes do not match the compiled-in digest.
    HashMismatch {
        source: String,
        expected: String,
        actual: String,
    },
    /// Neither the new layout nor the previous one could be moved into place.
    RestoreFailed {
        installed: io::Error,
        restore: io::Error,
        backup: String,
    },
}

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModelsDirectoryUnavailable => write!(
                formatter,
                "could not determine the models directory; set HOME or XDG_DATA_HOME"
            ),
            Self::Io(error) => error.fmt(formatter),
            Self::Http(error) => write!(formatter, "download failed: {error}"),
            Self::HttpStatus(status) => write!(formatter, "server returned HTTP status {status}"),
            Self::Zip(error) => write!(formatter, "could not read the downloaded archive: {error}"),
            Self::MissingArchiveEntry(name) => {
                write!(formatter, "downloaded archive does not contain {name}")
            }
            Self::HashMismatch {
                source,
                expected,
                actual,
            } => write!(
                formatter,
                "SHA-256 mismatch for {source}: expected {expected}, got {actual}"
            ),
            Self::RestoreFailed {
                installed,
                restore,
                backup,
            } => write!(
                formatter,
                "could not install the new models ({installed}) and could not restore the previous models from {backup} ({restore})"
            ),
        }
    }
}

impl Error for CliError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Http(error) => Some(error),
            Self::Zip(error) => Some(error),
            Self::ModelsDirectoryUnavailable
            | Self::HttpStatus(_)
            | Self::MissingArchiveEntry(_)
            | Self::HashMismatch { .. }
            | Self::RestoreFailed { .. } => None,
        }
    }
}

impl From<io::Error> for CliError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<zip::result::ZipError> for CliError {
    fn from(error: zip::result::ZipError) -> Self {
        Self::Zip(error)
    }
}
