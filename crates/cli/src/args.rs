//! Command-line surface. Targets are named, never pathed.

use std::ffi::OsString;

/// Model targets accepted by `beankey setup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupTarget {
    All,
    Zenzai,
    LmTypo,
}

impl SetupTarget {
    pub fn targets(self) -> &'static [crate::Target] {
        match self {
            Self::All => crate::Target::ALL,
            Self::Zenzai => &[crate::Target::Zenzai],
            Self::LmTypo => &[crate::Target::LmTypo],
        }
    }
}

/// Parsed invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Setup(SetupTarget),
    Status,
    Help,
}

pub const USAGE: &str = "usage: beankey setup [zenzai|lm-typo]
       beankey status
       beankey --help

Downloads, verifies, and installs beanKey's fixed models into the standard
user models directory. Running a setup also asks a running beankey-daemon to
restart so it picks up the new models.";

/// Parses arguments after the program name.
pub fn parse_arguments(arguments: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut arguments = arguments.into_iter();
    let Some(command) = arguments.next() else {
        return Err(format!("missing command\n{USAGE}"));
    };
    match command.to_str() {
        Some("setup") => {
            let target = match arguments.next() {
                None => SetupTarget::All,
                Some(target) => match target.to_str() {
                    Some("zenzai") => SetupTarget::Zenzai,
                    Some("lm-typo") => SetupTarget::LmTypo,
                    _ => {
                        return Err(format!(
                            "unknown setup target '{0}'; expected 'zenzai' or 'lm-typo'\n{USAGE}",
                            target.to_string_lossy()
                        ));
                    }
                },
            };
            ensure_no_extra_arguments(&mut arguments)?;
            Ok(Command::Setup(target))
        }
        Some("status") => {
            ensure_no_extra_arguments(&mut arguments)?;
            Ok(Command::Status)
        }
        Some("--help" | "-h") => {
            ensure_no_extra_arguments(&mut arguments)?;
            Ok(Command::Help)
        }
        _ => Err(format!(
            "unknown command '{0}'\n{USAGE}",
            command.to_string_lossy()
        )),
    }
}

fn ensure_no_extra_arguments(arguments: &mut impl Iterator<Item = OsString>) -> Result<(), String> {
    match arguments.next() {
        None => Ok(()),
        Some(argument) => Err(format!(
            "unexpected argument '{0}'\n{USAGE}",
            argument.to_string_lossy()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, SetupTarget, USAGE, parse_arguments};
    use std::ffi::OsString;

    fn parse(arguments: &[&str]) -> Result<Command, String> {
        parse_arguments(arguments.iter().map(OsString::from))
    }

    #[test]
    fn parses_every_supported_command() {
        assert_eq!(parse(&["setup"]).unwrap(), Command::Setup(SetupTarget::All));
        assert_eq!(
            parse(&["setup", "zenzai"]).unwrap(),
            Command::Setup(SetupTarget::Zenzai)
        );
        assert_eq!(
            parse(&["setup", "lm-typo"]).unwrap(),
            Command::Setup(SetupTarget::LmTypo)
        );
        assert_eq!(parse(&["status"]).unwrap(), Command::Status);
        assert_eq!(parse(&["--help"]).unwrap(), Command::Help);
        assert_eq!(parse(&["-h"]).unwrap(), Command::Help);
    }

    #[test]
    fn setup_all_follows_the_fixed_target_order() {
        assert_eq!(
            SetupTarget::All
                .targets()
                .iter()
                .map(|target| target.name())
                .collect::<Vec<_>>(),
            ["zenzai", "lm-typo"]
        );
    }

    #[test]
    fn rejects_unknown_and_extra_arguments_with_usage() {
        for arguments in [
            &[][..],
            &["fetch"][..],
            &["--models-directory", "/tmp/models"][..],
            &["setup", "both"][..],
            &["setup", "zenzai", "extra"][..],
            &["status", "extra"][..],
            &["--help", "extra"][..],
        ] {
            let error = parse(arguments).unwrap_err();
            assert!(
                error.contains(USAGE),
                "error for {arguments:?} does not print usage: {error}"
            );
        }
    }
}
