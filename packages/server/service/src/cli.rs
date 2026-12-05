//! The server's service subcommands.
//!
//! The server binary takes an optional port as its first argument. These subcommands are
//! recognized by name in that position instead:
//!
//! * `service-file [systemd|launchd|windows] [--env KEY=VALUE]... [SERVER_ARGS]...` prints a
//!   service file that starts the server at login
//! * `start-at-login on|off|status [SERVER_ARGS]...` registers the server to start at login,
//!   removes that registration, or reports whether it is registered

use std::collections::BTreeMap;

use crate::units::{ServiceKind, UnknownServiceKind};

/// A service subcommand given on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Print a service file for a service manager.
    ServiceFile {
        /// Which service manager to generate the file for.
        kind: ServiceKind,
        /// Environment variables to set for the server.
        env: BTreeMap<String, String>,
        /// Arguments to start the server with.
        server_args: Vec<String>,
    },
    /// Change or report whether the server starts at login.
    StartAtLogin {
        /// What to do.
        action: StartAtLoginAction,
        /// Arguments to start the server with when registering it.
        server_args: Vec<String>,
    },
}

/// What the `start-at-login` subcommand does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartAtLoginAction {
    /// Register the server to start at login.
    On,
    /// Remove the registration.
    Off,
    /// Report whether the server is registered.
    Status,
}

/// Errors from parsing a service subcommand.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CliError {
    /// The service kind was not recognized.
    #[error(transparent)]
    UnknownServiceKind(#[from] UnknownServiceKind),
    /// No service kind was given and this platform has no default.
    #[error(
        "No service kind given and this platform has no default (use systemd, launchd or windows)"
    )]
    NoDefaultServiceKind,
    /// An `--env` value was not in `KEY=VALUE` form.
    #[error("Expected --env KEY=VALUE, got '{0}'")]
    InvalidEnv(String),
    /// `--env` was given without a value.
    #[error("--env needs a KEY=VALUE argument")]
    MissingEnv,
    /// `start-at-login` was given an unknown or missing action.
    #[error("Expected start-at-login on, off or status")]
    InvalidStartAtLoginAction,
}

/// Parses the service subcommand from the server's arguments, not counting the program name.
///
/// Returns `Ok(None)` when the first argument is not a service subcommand, so the server
/// starts normally.
///
/// # Errors
///
/// * [`CliError::UnknownServiceKind`] if `service-file` is given an unknown kind
/// * [`CliError::NoDefaultServiceKind`] if `service-file` has no kind and the platform has no
///   default
/// * [`CliError::InvalidEnv`] or [`CliError::MissingEnv`] if an `--env` flag is malformed
/// * [`CliError::InvalidStartAtLoginAction`] if `start-at-login` is not given `on`, `off` or
///   `status`
pub fn parse(args: &[String]) -> Result<Option<Command>, CliError> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(None);
    };

    match first.as_str() {
        "service-file" => parse_service_file(rest).map(Some),
        "start-at-login" => parse_start_at_login(rest).map(Some),
        _ => Ok(None),
    }
}

fn parse_service_file(args: &[String]) -> Result<Command, CliError> {
    let mut kind = None;
    let mut env = BTreeMap::new();
    let mut server_args = vec![];
    let mut args = args.iter();

    while let Some(arg) = args.next() {
        if arg == "--env" {
            let pair = args.next().ok_or(CliError::MissingEnv)?;
            let (key, value) = pair
                .split_once('=')
                .filter(|(key, _)| !key.is_empty())
                .ok_or_else(|| CliError::InvalidEnv(pair.clone()))?;
            env.insert(key.to_string(), value.to_string());
        } else if kind.is_none() && server_args.is_empty() && env.is_empty() && is_kind_word(arg) {
            kind = Some(arg.parse::<ServiceKind>()?);
        } else {
            server_args.push(arg.clone());
        }
    }

    let kind = match kind {
        Some(kind) => kind,
        None => ServiceKind::current().ok_or(CliError::NoDefaultServiceKind)?,
    };

    Ok(Command::ServiceFile {
        kind,
        env,
        server_args,
    })
}

/// Whether `arg` names a service kind rather than being a server argument such as a port.
fn is_kind_word(arg: &str) -> bool {
    !arg.is_empty() && !arg.starts_with('-') && arg.chars().all(|c| c.is_ascii_alphabetic())
}

fn parse_start_at_login(args: &[String]) -> Result<Command, CliError> {
    let (action, server_args) = args
        .split_first()
        .ok_or(CliError::InvalidStartAtLoginAction)?;

    let action = match action.as_str() {
        "on" => StartAtLoginAction::On,
        "off" => StartAtLoginAction::Off,
        "status" => StartAtLoginAction::Status,
        _ => return Err(CliError::InvalidStartAtLoginAction),
    };

    Ok(Command::StartAtLogin {
        action,
        server_args: server_args.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn args(args: &[&str]) -> Vec<String> {
        args.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_port_or_no_arguments_is_not_a_subcommand() {
        assert_eq!(parse(&[]), Ok(None));
        assert_eq!(parse(&args(&["8001"])), Ok(None));
    }

    #[test]
    fn service_file_takes_a_kind_environment_and_server_arguments() {
        assert_eq!(
            parse(&args(&[
                "service-file",
                "launchd",
                "--env",
                "BIND_ADDR=127.0.0.1",
                "8001"
            ])),
            Ok(Some(Command::ServiceFile {
                kind: ServiceKind::Launchd,
                env: BTreeMap::from([("BIND_ADDR".to_string(), "127.0.0.1".to_string())]),
                server_args: args(&["8001"]),
            }))
        );
    }

    #[test]
    fn service_file_defaults_to_this_platform() {
        let parsed = parse(&args(&["service-file", "8001"]));
        match ServiceKind::current() {
            Some(kind) => assert_eq!(
                parsed,
                Ok(Some(Command::ServiceFile {
                    kind,
                    env: BTreeMap::new(),
                    server_args: args(&["8001"]),
                }))
            ),
            None => assert_eq!(parsed, Err(CliError::NoDefaultServiceKind)),
        }
    }

    #[test]
    fn service_file_rejects_unknown_kinds_and_bad_environment() {
        assert_eq!(
            parse(&args(&["service-file", "upstart"])),
            Err(CliError::UnknownServiceKind(UnknownServiceKind(
                "upstart".to_string()
            )))
        );
        assert_eq!(
            parse(&args(&["service-file", "systemd", "--env", "NOVALUE"])),
            Err(CliError::InvalidEnv("NOVALUE".to_string()))
        );
        assert_eq!(
            parse(&args(&["service-file", "systemd", "--env", "=x"])),
            Err(CliError::InvalidEnv("=x".to_string()))
        );
        assert_eq!(
            parse(&args(&["service-file", "systemd", "--env"])),
            Err(CliError::MissingEnv)
        );
    }

    #[test]
    fn start_at_login_takes_an_action_and_server_arguments() {
        assert_eq!(
            parse(&args(&["start-at-login", "on", "8001"])),
            Ok(Some(Command::StartAtLogin {
                action: StartAtLoginAction::On,
                server_args: args(&["8001"]),
            }))
        );
        assert_eq!(
            parse(&args(&["start-at-login", "status"])),
            Ok(Some(Command::StartAtLogin {
                action: StartAtLoginAction::Status,
                server_args: vec![],
            }))
        );
    }

    #[test]
    fn start_at_login_needs_a_known_action() {
        assert_eq!(
            parse(&args(&["start-at-login"])),
            Err(CliError::InvalidStartAtLoginAction)
        );
        assert_eq!(
            parse(&args(&["start-at-login", "maybe"])),
            Err(CliError::InvalidStartAtLoginAction)
        );
    }
}
