//! Registers the server to start when the user logs in.
//!
//! This uses the platform's own login items: an XDG autostart entry on Linux, a launch agent
//! on macOS and the `Run` registry key on Windows.

use std::path::{Path, PathBuf};

/// The name the server is registered under.
pub const APP_NAME: &str = "moosicbox_server";

/// Errors from registering the server to start at login.
#[derive(Debug, thiserror::Error)]
pub enum AutostartError {
    /// The path to the running server binary could not be found.
    #[error("Could not find the server binary: {0}")]
    CurrentExe(#[source] std::io::Error),
    /// The program to start is not an absolute path to an existing file.
    #[error("Not an absolute path to the server binary: {}", .0.display())]
    InvalidProgram(PathBuf),
    /// The platform's login items could not be read or changed.
    #[error(transparent)]
    AutoLaunch(#[from] auto_launch::Error),
}

/// Controls whether the server starts at login.
#[derive(Debug)]
pub struct StartAtLogin {
    auto_launch: auto_launch::AutoLaunch,
}

impl StartAtLogin {
    /// Controls starting `program` with `args` at login.
    ///
    /// # Errors
    ///
    /// * [`AutostartError::InvalidProgram`] if `program` is not an absolute path to an existing
    ///   file
    /// * [`AutostartError::AutoLaunch`] if the platform is not supported
    pub fn new(program: &Path, args: &[String]) -> Result<Self, AutostartError> {
        if !program.is_absolute() || !program.is_file() {
            return Err(AutostartError::InvalidProgram(program.to_path_buf()));
        }

        let auto_launch = auto_launch::AutoLaunchBuilder::new()
            .set_app_name(APP_NAME)
            .set_app_path(&program.to_string_lossy())
            .set_args(args)
            // Only for the user who turned it on. The default writes the machine-wide key
            // when the server runs as an administrator, starting it for every user.
            .set_windows_enable_mode(auto_launch::WindowsEnableMode::CurrentUser)
            .build()?;

        Ok(Self { auto_launch })
    }

    /// Controls starting the running server binary with `args` at login.
    ///
    /// # Errors
    ///
    /// * [`AutostartError::CurrentExe`] if the running binary's path cannot be found
    /// * [`AutostartError::AutoLaunch`] if the platform is not supported
    pub fn for_current_exe(args: &[String]) -> Result<Self, AutostartError> {
        let program = crate::current_exe().map_err(AutostartError::CurrentExe)?;
        Self::new(&program, args)
    }

    /// Whether the server is registered to start at login.
    ///
    /// # Errors
    ///
    /// * [`AutostartError::AutoLaunch`] if the platform's login items cannot be read
    pub fn is_enabled(&self) -> Result<bool, AutostartError> {
        Ok(self.auto_launch.is_enabled()?)
    }

    /// Registers the server to start at login, or removes the registration.
    ///
    /// # Errors
    ///
    /// * [`AutostartError::AutoLaunch`] if the platform's login items cannot be changed
    pub fn set_enabled(&self, enabled: bool) -> Result<(), AutostartError> {
        if enabled {
            self.auto_launch.enable()?;
        } else {
            self.auto_launch.disable()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_an_absolute_path_to_an_existing_binary() {
        for program in [
            "moosicbox_server",
            "/nonexistent/moosicbox/moosicbox_server",
        ] {
            assert!(matches!(
                StartAtLogin::new(Path::new(program), &[]),
                Err(AutostartError::InvalidProgram(_))
            ));
        }
    }

    #[test]
    fn registers_the_running_binary_with_its_arguments() {
        let control = StartAtLogin::for_current_exe(&["8001".to_string()]).unwrap();
        assert_eq!(control.auto_launch.get_app_name(), APP_NAME);
        assert_eq!(control.auto_launch.get_args(), ["8001".to_string()]);
    }
}
