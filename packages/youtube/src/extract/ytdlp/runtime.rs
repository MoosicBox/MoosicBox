//! Which JavaScript runtimes yt-dlp can use.
//!
//! yt-dlp solves `YouTube`'s signature and `n` challenges in a JavaScript
//! runtime (Deno by default; Node, Bun, and `QuickJS` when enabled). Without
//! one most videos fail to extract, so [`probe`] asks yt-dlp itself: run
//! with `--verbose` and no URL, it prints a debug header with a
//! `[debug] JS runtimes: deno-2.9.8` line (`none` when it found none) and
//! exits with a usage error. Asking yt-dlp, rather than searching the `PATH`,
//! sees what its own environment provides (the Nix package wraps Deno onto
//! yt-dlp's `PATH` only).

use std::{ffi::OsString, time::Duration};

use super::YtDlpRunner;

/// How long the `--verbose` probe may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// The arguments of the probe: `--ignore-config --verbose`, no URL.
#[must_use]
pub fn probe_args() -> Vec<OsString> {
    vec!["--ignore-config".into(), "--verbose".into()]
}

/// The runtimes yt-dlp's verbose output lists: `Some(empty)` for `none`,
/// `None` without a `JS runtimes` line (an older yt-dlp, or no output).
#[must_use]
pub fn parse(stderr: &str) -> Option<Vec<String>> {
    let line = stderr.lines().find_map(|line| {
        line.trim()
            .strip_prefix("[debug] JS runtimes:")
            .map(str::trim)
    })?;
    if line.eq_ignore_ascii_case("none") || line.is_empty() {
        return Some(vec![]);
    }
    Some(
        line.split(',')
            .map(str::trim)
            .filter(|runtime| !runtime.is_empty())
            .map(ToString::to_string)
            .collect(),
    )
}

/// The runtimes `runner`'s yt-dlp can use, or `None` when it can't tell (the
/// run failed, or yt-dlp doesn't report them).
pub async fn probe(runner: &dyn YtDlpRunner) -> Option<Vec<String>> {
    match runner.run(&probe_args(), PROBE_TIMEOUT).await {
        Ok(output) => {
            let runtimes = parse(&output.stderr);
            if runtimes.is_none() {
                log::debug!("probe: '{}' reported no JS runtimes line", runner.program());
            }
            runtimes
        }
        Err(error) => {
            log::debug!("probe: {error}");
            None
        }
    }
}

/// What to tell a user whose yt-dlp found no JavaScript runtime.
pub const MISSING_MESSAGE: &str = "yt-dlp found no JavaScript runtime, so it can't solve \
    YouTube's signature challenges and most videos won't play: install Deno \
    (https://deno.com) on the server's PATH";

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const HEADER: &str = "[debug] Command-line config: ['-v', '--ignore-config']
[debug] yt-dlp version stable@2026.11.23 from yt-dlp/yt-dlp [696c0673e]
[debug] Optional libraries: Cryptodome-3.24.1, yt_dlp_ejs-0.8.0
";

    #[test]
    fn runtimes_are_read_from_the_debug_header() {
        assert_eq!(
            parse(&format!(
                "{HEADER}[debug] JS runtimes: deno-2.9.8\n[debug] Proxy map: {{}}\n"
            )),
            Some(vec!["deno-2.9.8".to_string()])
        );
        assert_eq!(
            parse(&format!(
                "{HEADER}[debug] JS runtimes: deno-2.9.8, node-22.1.0\n"
            )),
            Some(vec!["deno-2.9.8".to_string(), "node-22.1.0".to_string()])
        );
        assert_eq!(
            parse(&format!("{HEADER}[debug] JS runtimes: none\n")),
            Some(vec![])
        );
        assert_eq!(parse(HEADER), None);
        assert_eq!(parse(""), None);
    }
}
