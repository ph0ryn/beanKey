use std::error::Error;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use beankey_daemon::{DaemonConfig, DaemonRuntime, DaemonServer, ServerError};

fn main() {
    if let Err(error) = run() {
        eprintln!("beankey-daemon: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    match parse_arguments(std::env::args_os().skip(1))? {
        Invocation::CheckConfig(path) => check_config(&path),
        Invocation::Serve(arguments) => serve(arguments),
    }
}

fn check_config(path: &Path) -> Result<(), Box<dyn Error>> {
    DaemonConfig::load(path)?;
    Ok(())
}

fn serve(arguments: DaemonArguments) -> Result<(), Box<dyn Error>> {
    let config = DaemonConfig::load(arguments.config_path)?;
    let reservation = match DaemonServer::reserve(arguments.runtime_root, "beankey/daemon.sock") {
        Ok(reservation) => reservation,
        Err(ServerError::AlreadyRunning) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let executable = std::env::current_exe()?.canonicalize()?;
    let assets = executable
        .parent()
        .ok_or("daemon executable has no parent directory")?
        .join("../share/beankey");
    let runtime = DaemonRuntime::open_with_config(
        &config,
        assets,
        arguments.learning_directory,
        arguments.models_directory,
    )?;
    reservation.bind(runtime)?.run()?;
    Ok(())
}

#[derive(Debug, Eq, PartialEq)]
struct DaemonArguments {
    config_path: PathBuf,
    runtime_root: PathBuf,
    learning_directory: PathBuf,
    models_directory: PathBuf,
}

#[derive(Debug, Eq, PartialEq)]
enum Invocation {
    CheckConfig(PathBuf),
    Serve(DaemonArguments),
}

const USAGE: &str = "usage: beankey-daemon --config PATH --runtime-root PATH --learning-directory PATH --models-directory PATH\n       beankey-daemon --check-config PATH";

fn parse_arguments(arguments: impl IntoIterator<Item = OsString>) -> Result<Invocation, String> {
    let mut arguments = arguments.into_iter();
    match arguments.next() {
        Some(flag) if flag == "--check-config" => {
            let config_path = required_value(&mut arguments, "--check-config requires a path")?;
            if arguments.next().is_some() {
                return Err(format!("unexpected daemon arguments; {USAGE}"));
            }
            Ok(Invocation::CheckConfig(config_path.into()))
        }
        Some(flag) if flag == "--config" => {
            let config_path = required_value(&mut arguments, "--config requires a path")?;
            let runtime_root = required_absolute_directory(&mut arguments, "--runtime-root")?;
            let learning_directory =
                required_absolute_directory(&mut arguments, "--learning-directory")?;
            let models_directory =
                required_absolute_directory(&mut arguments, "--models-directory")?;
            if arguments.next().is_some() {
                return Err(format!("unexpected daemon arguments; {USAGE}"));
            }
            Ok(Invocation::Serve(DaemonArguments {
                config_path: config_path.into(),
                runtime_root,
                learning_directory,
                models_directory,
            }))
        }
        _ => Err(USAGE.to_owned()),
    }
}

fn required_value(
    arguments: &mut impl Iterator<Item = OsString>,
    error: &str,
) -> Result<OsString, String> {
    arguments
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| error.to_owned())
}

fn required_absolute_directory(
    arguments: &mut impl Iterator<Item = OsString>,
    flag: &str,
) -> Result<PathBuf, String> {
    match arguments.next() {
        Some(value) if value == flag => {}
        _ => return Err(USAGE.to_owned()),
    }
    let path = PathBuf::from(required_value(
        arguments,
        &format!("{flag} requires a path"),
    )?);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("{flag} must be an absolute path"))
    }
}

#[cfg(test)]
mod tests {
    use super::{DaemonArguments, Invocation, check_config, parse_arguments};
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    fn serve_arguments(input: &[&str]) -> DaemonArguments {
        match parse_arguments(input.iter().map(OsString::from)).unwrap() {
            Invocation::Serve(arguments) => arguments,
            Invocation::CheckConfig(path) => {
                panic!("expected daemon arguments, got --check-config {path:?}")
            }
        }
    }

    #[test]
    fn parses_explicit_runtime_learning_and_models_paths() {
        let arguments = serve_arguments(&[
            "--config",
            "/configuration/config.toml",
            "--runtime-root",
            "/runtime",
            "--learning-directory",
            "/Users/test/Library/Application Support/beanKey/learning",
            "--models-directory",
            "/Users/test/Library/Application Support/beanKey/models",
        ]);

        assert_eq!(
            arguments.config_path,
            Path::new("/configuration/config.toml")
        );
        assert_eq!(arguments.runtime_root, Path::new("/runtime"));
        assert_eq!(
            arguments.learning_directory,
            Path::new("/Users/test/Library/Application Support/beanKey/learning")
        );
        assert_eq!(
            arguments.models_directory,
            Path::new("/Users/test/Library/Application Support/beanKey/models")
        );
    }

    #[test]
    fn parses_config_check_invocation() {
        assert_eq!(
            parse_arguments(["--check-config", "/configuration/config.toml"].map(OsString::from))
                .unwrap(),
            Invocation::CheckConfig(PathBuf::from("/configuration/config.toml"))
        );
    }

    #[test]
    fn rejects_missing_relative_and_unexpected_daemon_arguments() {
        assert!(parse_arguments([OsString::from("--config")]).is_err());
        assert!(
            parse_arguments(
                [
                    "--config",
                    "/configuration/config.toml",
                    "--runtime-root",
                    "relative",
                    "--learning-directory",
                    "/state/learning",
                    "--models-directory",
                    "/state/models",
                ]
                .map(OsString::from),
            )
            .is_err()
        );
        assert!(
            parse_arguments(
                [
                    "--config",
                    "/configuration/config.toml",
                    "--runtime-root",
                    "/runtime",
                    "--learning-directory",
                    "/state/learning",
                    "--models-directory",
                    "/state/models",
                    "unexpected",
                ]
                .map(OsString::from),
            )
            .is_err()
        );
        assert!(
            parse_arguments(
                [
                    "--config",
                    "/configuration/config.toml",
                    "--runtime-root",
                    "/runtime",
                    "--learning-directory",
                    "/state/learning",
                ]
                .map(OsString::from),
            )
            .is_err()
        );
        assert!(
            parse_arguments(
                [
                    "--config",
                    "/configuration/config.toml",
                    "--runtime-root",
                    "/runtime",
                    "--learning-directory",
                    "/state/learning",
                    "--models-directory",
                    "relative",
                ]
                .map(OsString::from),
            )
            .is_err()
        );
        assert!(parse_arguments([OsString::from("--check-config")]).is_err());
        assert!(parse_arguments(["--check-config", ""].map(OsString::from)).is_err());
        assert!(
            parse_arguments(
                ["--check-config", "/configuration/config.toml", "unexpected"].map(OsString::from)
            )
            .is_err()
        );
    }

    #[test]
    fn config_check_accepts_valid_and_rejects_invalid_configuration() {
        let directory = tempfile::tempdir().unwrap();
        let valid = directory.path().join("valid.toml");
        std::fs::write(&valid, "[conversion]\ntype_backslash = true\n").unwrap();
        assert!(check_config(&valid).is_ok());

        let invalid = directory.path().join("invalid.toml");
        std::fs::write(&invalid, "[conversion]\ntype_backslash = \"yes\"\n").unwrap();
        assert!(check_config(&invalid).is_err());
    }
}
