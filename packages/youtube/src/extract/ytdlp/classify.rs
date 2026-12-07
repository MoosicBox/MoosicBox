//! Turning a failed yt-dlp run's error output into an [`ExtractError`].
//!
//! yt-dlp reports a failure as `ERROR: [youtube] <id>: <reason>`, sometimes
//! followed by more lines (a region lock names the countries on the next
//! line). The reason's wording, as captured in spec/youtube Phase 0
//! (`tests/fixtures/ytdlp/*.stderr`), decides the variant.

use crate::extract::{ExtractError, UnavailableReason};

/// The error a yt-dlp run that exited with `exit_code` and wrote `stderr`
/// failed with.
#[must_use]
pub fn classify(stderr: &str, exit_code: Option<i32>) -> ExtractError {
    let message = reason(stderr);
    let lower = message.to_ascii_lowercase();
    let has = |needle: &str| lower.contains(needle);

    if has("confirm you\u{2019}re not a bot") || has("confirm you're not a bot") {
        ExtractError::BotCheck { message }
    } else if has("confirm your age")
        || has("age-restricted")
        || has("inappropriate for some users")
    {
        ExtractError::AgeRestricted { message }
    } else if has("members-only") || has("channel's members") || has("join this channel") {
        unavailable(UnavailableReason::MembersOnly, message)
    } else if has("not made this video available in your country")
        || has("not available in your country")
        || has("blocked it in your country")
    {
        unavailable(UnavailableReason::RegionLocked, message)
    } else if has("private video") {
        unavailable(UnavailableReason::Private, message)
    } else if has("removed")
        || has("terminated")
        || has("no longer available")
        || has("has been deleted")
    {
        unavailable(UnavailableReason::Removed, message)
    } else if has("live event will begin")
        || has("premieres in")
        || has("premiere will begin")
        || has("this live event will")
    {
        unavailable(UnavailableReason::Upcoming, message)
    } else if has("video is unavailable")
        || has("video unavailable")
        || has("incomplete youtube id")
        || has("unsupported url")
        || has("not a valid url")
        || has("http error 404")
    {
        ExtractError::NotFound { message }
    } else if has("http error 429") || has("too many requests") {
        ExtractError::RateLimited { message }
    } else if has("signature extraction failed")
        || has("nsig extraction failed")
        || has("challenge solving failed")
        || has("unable to extract")
        || has("please report this issue")
    {
        ExtractError::Outdated { message }
    } else {
        ExtractError::Failed { exit_code, message }
    }
}

const fn unavailable(reason: UnavailableReason, message: String) -> ExtractError {
    ExtractError::Unavailable { reason, message }
}

/// The reason in yt-dlp's error output: everything from the first `ERROR:`
/// line on, without the `ERROR: [extractor] <id>: ` prefix, its lines joined
/// with spaces. Output without an `ERROR:` line is kept whole.
fn reason(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().map(str::trim).collect();
    let Some(start) = lines.iter().position(|line| line.starts_with("ERROR:")) else {
        return lines
            .into_iter()
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
    };

    let first = lines[start].trim_start_matches("ERROR:").trim_start();
    let first = first
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
        .map_or(first, |(_, rest)| {
            // `<id>: <reason>`, unless the reason itself has the colon
            match rest.split_once(": ") {
                Some((id, reason)) if !id.contains(' ') => reason,
                _ => rest,
            }
        });

    std::iter::once(first)
        .chain(lines[start + 1..].iter().copied())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reasons_lose_the_prefix_and_keep_every_line() {
        assert_eq!(
            reason("ERROR: [youtube] xxxxxxxxxxx: This video is unavailable\n"),
            "This video is unavailable"
        );
        assert_eq!(
            reason(
                "WARNING: something\nERROR: [youtube] sJL6WA-aGkQ: The uploader has not made \
                 this video available in your country\nThis video is available in Japan.\n"
            ),
            "The uploader has not made this video available in your country This video is \
             available in Japan."
        );
        assert_eq!(
            reason("ERROR: [youtube:tab] Some thing: with colon"),
            "Some thing: with colon"
        );
        assert_eq!(reason("ERROR: plain failure"), "plain failure");
        assert_eq!(reason("  \nTraceback\n  boom \n"), "Traceback boom");
        assert_eq!(reason(""), "");
    }

    #[test]
    fn unrecognized_failures_keep_the_exit_code() {
        assert_eq!(
            classify("ERROR: [youtube] abc: Something new happened", Some(1)),
            ExtractError::Failed {
                exit_code: Some(1),
                message: "Something new happened".into()
            }
        );
        assert_eq!(
            classify("", None),
            ExtractError::Failed {
                exit_code: None,
                message: String::new()
            }
        );
    }

    #[test]
    fn known_reasons_are_classified() {
        let cases = [
            (
                "Private video. Sign in if you've been granted access",
                "PRIVATE",
            ),
            ("This video has been removed by the uploader", "REMOVED"),
            (
                "This video is no longer available because the YouTube account associated with \
                 this video has been terminated.",
                "REMOVED",
            ),
            ("Premieres in 3 hours", "UPCOMING"),
            ("HTTP Error 429: Too Many Requests", "RATE_LIMITED"),
            (
                "Signature extraction failed: Some formats may be missing",
                "OUTDATED",
            ),
            (
                "nsig extraction failed: You may experience throttling",
                "OUTDATED",
            ),
            (
                "Unable to extract yt initial data; please report this issue",
                "OUTDATED",
            ),
            ("Incomplete YouTube ID abc", "NOT_FOUND"),
            ("Video unavailable", "NOT_FOUND"),
            ("This video is age-restricted", "AGE"),
            ("This video is available to members-only", "MEMBERS"),
        ];
        for (reason, kind) in cases {
            let error = classify(&format!("ERROR: [youtube] SkVqJ1SGeL0: {reason}"), Some(1));
            let actual = match &error {
                ExtractError::Unavailable {
                    reason: why,
                    message,
                } => {
                    assert_eq!(message, reason);
                    match why {
                        UnavailableReason::Private => "PRIVATE",
                        UnavailableReason::Removed => "REMOVED",
                        UnavailableReason::Upcoming => "UPCOMING",
                        UnavailableReason::MembersOnly => "MEMBERS",
                        UnavailableReason::RegionLocked => "REGION",
                        UnavailableReason::Other => "OTHER",
                    }
                }
                ExtractError::RateLimited { .. } => "RATE_LIMITED",
                ExtractError::Outdated { .. } => "OUTDATED",
                ExtractError::NotFound { .. } => "NOT_FOUND",
                ExtractError::AgeRestricted { .. } => "AGE",
                other => panic!("{reason}: {other:?}"),
            };
            assert_eq!(actual, kind, "{reason}");
        }
    }
}
