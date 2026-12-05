//! Service files that start the server when you log in.
//!
//! Each generator takes a [`LaunchSpec`] (the server binary, its arguments and any environment
//! variables) and returns the text of a file for one platform's service manager:
//!
//! * [`systemd_user_unit`] - a systemd user unit for Linux
//! * [`launchd_plist`] - a launchd agent property list for macOS
//! * [`windows_startup_script`] - a batch script for the Windows Startup folder

use std::{collections::BTreeMap, fmt::Write as _, path::PathBuf, str::FromStr};

/// The launchd label and the base name used for generated service files.
pub const SERVICE_LABEL: &str = "com.moosicbox.server";

/// The systemd unit and Windows script name, without an extension.
pub const SERVICE_NAME: &str = "moosicbox-server";

/// How to start the server: the binary, its arguments and extra environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    /// Absolute path to the server binary.
    pub program: PathBuf,
    /// Arguments passed to the server, such as the port.
    pub args: Vec<String>,
    /// Environment variables set for the server process.
    pub env: BTreeMap<String, String>,
}

impl LaunchSpec {
    /// Creates a spec that runs `program` with no arguments or extra environment.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: vec![],
            env: BTreeMap::new(),
        }
    }

    /// The program followed by its arguments, as strings.
    #[must_use]
    pub fn command_line(&self) -> Vec<String> {
        std::iter::once(self.program.to_string_lossy().into_owned())
            .chain(self.args.iter().cloned())
            .collect()
    }
}

/// A platform whose service file can be generated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceKind {
    /// A systemd user unit (Linux).
    Systemd,
    /// A launchd agent (macOS).
    Launchd,
    /// A batch script for the Windows Startup folder.
    Windows,
}

impl ServiceKind {
    /// The service kind for the platform this binary was built for, if it has one.
    #[must_use]
    pub const fn current() -> Option<Self> {
        if cfg!(target_os = "macos") {
            Some(Self::Launchd)
        } else if cfg!(target_os = "windows") {
            Some(Self::Windows)
        } else if cfg!(target_os = "linux") {
            Some(Self::Systemd)
        } else {
            None
        }
    }

    /// The file name to save the generated file as.
    #[must_use]
    pub fn file_name(self) -> String {
        match self {
            Self::Systemd => format!("{SERVICE_NAME}.service"),
            Self::Launchd => format!("{SERVICE_LABEL}.plist"),
            Self::Windows => format!("{SERVICE_NAME}.cmd"),
        }
    }

    /// Where to save the generated file and how to turn it on.
    #[must_use]
    pub fn install_hint(self) -> String {
        let file_name = self.file_name();
        match self {
            Self::Systemd => format!(
                "Save this as ~/.config/systemd/user/{file_name}, then run:\n  \
                 systemctl --user daemon-reload\n  \
                 systemctl --user enable --now {SERVICE_NAME}"
            ),
            Self::Launchd => format!(
                "Save this as ~/Library/LaunchAgents/{file_name}, then run:\n  \
                 launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/{file_name}"
            ),
            Self::Windows => format!(
                "Save this as {file_name} in the folder that opens when you run shell:startup \
                 (Win+R). It runs the next time you log in."
            ),
        }
    }

    /// Generates this kind's service file for `spec`.
    #[must_use]
    pub fn generate(self, spec: &LaunchSpec) -> String {
        match self {
            Self::Systemd => systemd_user_unit(spec),
            Self::Launchd => launchd_plist(spec),
            Self::Windows => windows_startup_script(spec),
        }
    }
}

/// The error returned when a service kind name is not recognized.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Unknown service kind '{0}' (expected systemd, launchd or windows)")]
pub struct UnknownServiceKind(pub String);

impl FromStr for ServiceKind {
    type Err = UnknownServiceKind;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "systemd" | "linux" => Ok(Self::Systemd),
            "launchd" | "macos" => Ok(Self::Launchd),
            "windows" => Ok(Self::Windows),
            _ => Err(UnknownServiceKind(s.to_string())),
        }
    }
}

/// Generates a systemd user unit that runs the server.
///
/// Save it as `~/.config/systemd/user/moosicbox-server.service` and enable it with
/// `systemctl --user enable --now moosicbox-server`.
#[must_use]
pub fn systemd_user_unit(spec: &LaunchSpec) -> String {
    let exec = spec
        .command_line()
        .iter()
        .map(|x| systemd_quote(x))
        .collect::<Vec<_>>()
        .join(" ");

    let mut unit = String::new();
    unit.push_str("[Unit]\n");
    unit.push_str("Description=MoosicBox server\n");
    unit.push_str("Wants=network-online.target\n");
    unit.push_str("After=network-online.target\n");
    unit.push('\n');
    unit.push_str("[Service]\n");
    unit.push_str("Type=simple\n");
    for (key, value) in &spec.env {
        let _ = writeln!(
            unit,
            "Environment={}",
            systemd_quote_env(&format!("{key}={value}"))
        );
    }
    let _ = writeln!(unit, "ExecStart={exec}");
    unit.push_str("Restart=on-failure\n");
    unit.push_str("RestartSec=5\n");
    unit.push('\n');
    unit.push_str("[Install]\n");
    unit.push_str("WantedBy=default.target\n");
    unit
}

/// Quotes one `ExecStart=` word for a systemd unit: wraps it in double quotes, escapes
/// backslashes and quotes, and doubles `%` and `$` so systemd does not expand them.
fn systemd_quote(value: &str) -> String {
    systemd_quote_with(value, true)
}

/// Quotes an `Environment=` assignment for a systemd unit. Like [`systemd_quote`], except
/// that `$` is left alone: systemd does not expand variables there, so a doubled `$$` would
/// stay doubled in the value.
fn systemd_quote_env(value: &str) -> String {
    systemd_quote_with(value, false)
}

fn systemd_quote_with(value: &str, escape_dollar: bool) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for c in value.chars() {
        match c {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '%' => quoted.push_str("%%"),
            '$' if escape_dollar => quoted.push_str("$$"),
            '\n' => quoted.push_str("\\n"),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// Generates a launchd agent property list that runs the server at login.
///
/// Save it as `~/Library/LaunchAgents/com.moosicbox.server.plist` and load it with
/// `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.moosicbox.server.plist`.
#[must_use]
pub fn launchd_plist(spec: &LaunchSpec) -> String {
    let mut plist = String::new();
    plist.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    plist.push_str(
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
    );
    plist.push_str("<plist version=\"1.0\">\n");
    plist.push_str("<dict>\n");
    plist.push_str("    <key>Label</key>\n");
    let _ = writeln!(plist, "    <string>{SERVICE_LABEL}</string>");
    plist.push_str("    <key>ProgramArguments</key>\n");
    plist.push_str("    <array>\n");
    for arg in spec.command_line() {
        let _ = writeln!(plist, "        <string>{}</string>", xml_escape(&arg));
    }
    plist.push_str("    </array>\n");
    if !spec.env.is_empty() {
        plist.push_str("    <key>EnvironmentVariables</key>\n");
        plist.push_str("    <dict>\n");
        for (key, value) in &spec.env {
            let _ = writeln!(plist, "        <key>{}</key>", xml_escape(key));
            let _ = writeln!(plist, "        <string>{}</string>", xml_escape(value));
        }
        plist.push_str("    </dict>\n");
    }
    plist.push_str("    <key>RunAtLoad</key>\n");
    plist.push_str("    <true/>\n");
    plist.push_str("    <key>KeepAlive</key>\n");
    plist.push_str("    <dict>\n");
    plist.push_str("        <key>SuccessfulExit</key>\n");
    plist.push_str("        <false/>\n");
    plist.push_str("    </dict>\n");
    plist.push_str("</dict>\n");
    plist.push_str("</plist>\n");
    plist
}

fn xml_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// Generates a batch script that starts the server minimized, for the Windows Startup folder.
///
/// Save it as `moosicbox-server.cmd` in the folder that `shell:startup` opens.
#[must_use]
pub fn windows_startup_script(spec: &LaunchSpec) -> String {
    let command = spec
        .command_line()
        .iter()
        .map(|x| cmd_quote(x))
        .collect::<Vec<_>>()
        .join(" ");

    let mut script = String::new();
    script.push_str("@echo off\r\n");
    for (key, value) in &spec.env {
        let _ = writeln!(
            script,
            "set \"{}={}\"\r",
            cmd_escape(key),
            cmd_escape(value)
        );
    }
    let _ = writeln!(script, "start \"MoosicBox server\" /min {command}\r");
    script
}

/// Escapes text for use inside double quotes in a batch file: `%` is doubled so it is not
/// expanded and `"` is dropped because `cmd` has no way to escape it inside quotes.
fn cmd_escape(value: &str) -> String {
    value.replace('"', "").replace('%', "%%")
}

fn cmd_quote(value: &str) -> String {
    format!("\"{}\"", cmd_escape(value))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn spec() -> LaunchSpec {
        let mut spec = LaunchSpec::new("/opt/moosicbox/bin/moosicbox_server");
        spec.args.push("8001".to_string());
        spec.env
            .insert("BIND_ADDR".to_string(), "127.0.0.1".to_string());
        spec
    }

    #[test]
    fn systemd_unit_runs_the_server_with_its_arguments_and_environment() {
        assert_eq!(
            systemd_user_unit(&spec()),
            "[Unit]\n\
             Description=MoosicBox server\n\
             Wants=network-online.target\n\
             After=network-online.target\n\
             \n\
             [Service]\n\
             Type=simple\n\
             Environment=\"BIND_ADDR=127.0.0.1\"\n\
             ExecStart=\"/opt/moosicbox/bin/moosicbox_server\" \"8001\"\n\
             Restart=on-failure\n\
             RestartSec=5\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n"
        );
    }

    #[test]
    fn systemd_quote_escapes_specifiers_variables_and_quotes() {
        assert_eq!(systemd_quote("/my dir/a"), "\"/my dir/a\"");
        assert_eq!(systemd_quote("50%"), "\"50%%\"");
        assert_eq!(systemd_quote("$HOME"), "\"$$HOME\"");
        assert_eq!(systemd_quote("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(systemd_quote("C:\\x"), "\"C:\\\\x\"");
    }

    #[test]
    fn systemd_environment_keeps_dollar_signs_literal() {
        let mut spec = LaunchSpec::new("/usr/bin/moosicbox_server");
        spec.env
            .insert("DB_PASSWORD".to_string(), "pa$w%rd".to_string());
        let unit = systemd_user_unit(&spec);
        assert!(
            unit.contains("Environment=\"DB_PASSWORD=pa$w%%rd\"\n"),
            "{unit}"
        );
    }

    #[test]
    fn launchd_plist_runs_at_load_and_restarts_after_a_crash() {
        assert_eq!(
            launchd_plist(&spec()),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.moosicbox.server</string>
    <key>ProgramArguments</key>
    <array>
        <string>/opt/moosicbox/bin/moosicbox_server</string>
        <string>8001</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>BIND_ADDR</key>
        <string>127.0.0.1</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
</dict>
</plist>
"#
        );
    }

    #[test]
    fn launchd_plist_leaves_out_an_empty_environment() {
        let plist = launchd_plist(&LaunchSpec::new("/usr/local/bin/moosicbox_server"));
        assert!(!plist.contains("EnvironmentVariables"));
    }

    #[test]
    fn launchd_plist_escapes_xml() {
        let plist = launchd_plist(&LaunchSpec::new("/Users/a&b/<server>"));
        assert!(plist.contains("<string>/Users/a&amp;b/&lt;server&gt;</string>"));
    }

    #[test]
    fn windows_script_starts_the_server_minimized() {
        let mut spec = LaunchSpec::new(r"C:\Program Files\MoosicBox\moosicbox_server.exe");
        spec.args.push("8001".to_string());
        spec.env.insert("PORT_NOTE".to_string(), "100%".to_string());
        assert_eq!(
            windows_startup_script(&spec),
            "@echo off\r\n\
             set \"PORT_NOTE=100%%\"\r\n\
             start \"MoosicBox server\" /min \"C:\\Program Files\\MoosicBox\\moosicbox_server.exe\" \"8001\"\r\n"
        );
    }

    #[test]
    fn service_kind_parses_platform_names() {
        assert_eq!("systemd".parse(), Ok(ServiceKind::Systemd));
        assert_eq!("Linux".parse(), Ok(ServiceKind::Systemd));
        assert_eq!("launchd".parse(), Ok(ServiceKind::Launchd));
        assert_eq!("macos".parse(), Ok(ServiceKind::Launchd));
        assert_eq!("windows".parse(), Ok(ServiceKind::Windows));
        assert_eq!(
            "upstart".parse::<ServiceKind>(),
            Err(UnknownServiceKind("upstart".to_string()))
        );
    }

    #[test]
    fn service_kind_names_its_file() {
        assert_eq!(ServiceKind::Systemd.file_name(), "moosicbox-server.service");
        assert_eq!(
            ServiceKind::Launchd.file_name(),
            "com.moosicbox.server.plist"
        );
        assert_eq!(ServiceKind::Windows.file_name(), "moosicbox-server.cmd");
    }

    #[test]
    fn install_hints_name_the_file_and_how_to_enable_it() {
        let systemd = ServiceKind::Systemd.install_hint();
        assert!(systemd.contains("~/.config/systemd/user/moosicbox-server.service"));
        assert!(systemd.contains("systemctl --user enable --now moosicbox-server"));

        let launchd = ServiceKind::Launchd.install_hint();
        assert!(launchd.contains("~/Library/LaunchAgents/com.moosicbox.server.plist"));
        assert!(launchd.contains("launchctl bootstrap"));

        assert!(
            ServiceKind::Windows
                .install_hint()
                .contains("moosicbox-server.cmd")
        );
    }

    #[test]
    fn generate_picks_the_kind_of_file() {
        let spec = spec();
        assert_eq!(
            ServiceKind::Systemd.generate(&spec),
            systemd_user_unit(&spec)
        );
        assert_eq!(ServiceKind::Launchd.generate(&spec), launchd_plist(&spec));
        assert_eq!(
            ServiceKind::Windows.generate(&spec),
            windows_startup_script(&spec)
        );
    }
}
