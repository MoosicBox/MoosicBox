//! Settings that decide whether the tray icon is shown and what it links to.

/// The environment variable that turns the tray icon off when set to `0`, `false`, `no` or
/// `off`.
pub const TRAY_ENV: &str = "MOOSICBOX_TRAY";

/// Whether to show the tray icon.
///
/// `tray_env` is the value of [`TRAY_ENV`]. The icon is shown unless that turns it off or
/// there is no desktop session to show it in.
#[must_use]
pub fn tray_enabled(tray_env: Option<&str>, desktop: bool) -> bool {
    desktop && !tray_env.is_some_and(is_off)
}

fn is_off(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Whether there is a desktop session to show a tray icon in.
///
/// On Linux and the BSDs this needs an X11 or Wayland display, read through `var` (normally
/// [`std::env::var`]). macOS and Windows always have one.
#[must_use]
pub fn desktop_available(var: impl Fn(&str) -> Option<String>) -> bool {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        return true;
    }

    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| var(name).is_some_and(|x| !x.is_empty()))
}

/// The address a browser on this machine uses to reach the server.
///
/// A wildcard bind address (`0.0.0.0`, `::` or empty) becomes `localhost` and IPv6
/// addresses are bracketed. `path` is appended as is and should start with `/`.
#[must_use]
pub fn local_url(bind_addr: &str, port: u16, path: &str) -> String {
    let host = match bind_addr.trim() {
        "" | "0.0.0.0" | "::" | "[::]" => "localhost".to_string(),
        host if host.contains(':') && !host.starts_with('[') => format!("[{host}]"),
        host => host.to_string(),
    };

    format!("http://{host}:{port}{path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_is_on_by_default_on_a_desktop() {
        assert!(tray_enabled(None, true));
        assert!(tray_enabled(Some("1"), true));
        assert!(tray_enabled(Some("true"), true));
    }

    #[test]
    fn tray_env_turns_the_tray_off() {
        for value in ["0", "false", "FALSE", "no", " off "] {
            assert!(!tray_enabled(Some(value), true), "{value}");
        }
    }

    #[test]
    fn tray_is_off_without_a_desktop() {
        assert!(!tray_enabled(None, false));
        assert!(!tray_enabled(Some("1"), false));
    }

    #[test]
    fn desktop_needs_a_display_on_linux() {
        if cfg!(any(target_os = "macos", target_os = "windows")) {
            assert!(desktop_available(|_| None));
            return;
        }

        assert!(!desktop_available(|_| None));
        assert!(!desktop_available(|_| Some(String::new())));
        assert!(desktop_available(|name| {
            (name == "WAYLAND_DISPLAY").then(|| "wayland-0".to_string())
        }));
        assert!(desktop_available(|name| {
            (name == "DISPLAY").then(|| ":0".to_string())
        }));
    }

    #[test]
    fn local_url_points_wildcard_binds_at_localhost() {
        assert_eq!(local_url("0.0.0.0", 8000, "/"), "http://localhost:8000/");
        assert_eq!(local_url("::", 8000, ""), "http://localhost:8000");
        assert_eq!(
            local_url("127.0.0.1", 8001, "/openapi/swagger-ui/"),
            "http://127.0.0.1:8001/openapi/swagger-ui/"
        );
    }

    #[test]
    fn local_url_brackets_ipv6_addresses() {
        assert_eq!(local_url("::1", 8000, "/"), "http://[::1]:8000/");
        assert_eq!(local_url("[::1]", 8000, "/"), "http://[::1]:8000/");
    }
}
