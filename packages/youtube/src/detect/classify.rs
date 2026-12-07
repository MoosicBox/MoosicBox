//! Telling from a browser's exported cookies whether it is signed in to
//! `YouTube`, or why they couldn't be read.

use moosicbox_youtube_models::detect::{BrowserLogin, SignedOutReason, UnreadableReason};

use super::profiles::BrowserProfile;
use crate::{
    extract::ytdlp::{
        RunError,
        cookies::{BrowserCookiesError, BrowserExport},
    },
    innertube::{
        auth::{Cookie, CookieJar, CookieJarError},
        cookies::SESSION_COOKIES,
    },
};

/// The cookies besides `SAPISID` a signed-in youtube.com session has: one
/// of them must be there and unexpired too.
pub const PSID_COOKIES: [&str; 2] = ["__Secure-1PSID", "__Secure-3PSID"];

/// What a browser's export says before `YouTube` is asked.
#[derive(Debug)]
pub enum Classified {
    /// It has a signed-in youtube.com session: these are its youtube.com
    /// cookies
    SignedIn(CookieJar),
    /// It isn't signed in
    SignedOut(SignedOutReason),
    /// Its cookies couldn't be read
    Unreadable {
        /// Why
        reason: UnreadableReason,
        /// What went wrong (never a cookie)
        message: String,
    },
}

impl Classified {
    /// The login this says, or the jar of a signed-in session (whose
    /// account is still to be asked).
    ///
    /// # Errors
    ///
    /// * The signed-in session's youtube.com cookies
    pub fn into_login(self) -> Result<BrowserLogin, CookieJar> {
        match self {
            Self::SignedIn(jar) => Err(jar),
            Self::SignedOut(reason) => Ok(BrowserLogin::SignedOut { reason }),
            Self::Unreadable { reason, message } => {
                Ok(BrowserLogin::Unreadable { reason, message })
            }
        }
    }
}

/// Whether `cookie` is a youtube.com cookie (the only ones a sign-in needs).
fn is_youtube(cookie: &Cookie) -> bool {
    let domain = cookie.domain.trim_start_matches('.').to_ascii_lowercase();
    domain == "youtube.com" || domain.ends_with(".youtube.com")
}

/// The youtube.com cookies of `jar`: what signing in with a browser
/// uploads, so nothing of the user's other sites leaves the machine.
#[must_use]
pub fn youtube_cookies(jar: &CookieJar) -> CookieJar {
    CookieJar::from_cookies(
        jar.cookies()
            .iter()
            .filter(|cookie| is_youtube(cookie))
            .cloned()
            .collect(),
    )
}

/// Whether `jar` has a signed-in youtube.com session at Unix time `now`:
/// `SAPISID` (or its `__Secure-*PAPISID` siblings) and a `__Secure-*PSID`
/// cookie, unexpired.
#[must_use]
pub fn has_signed_in_session(jar: &CookieJar, now: u64) -> bool {
    jar.is_signed_in(now)
        && PSID_COOKIES
            .iter()
            .any(|name| jar.value(name, CookieJar::YOUTUBE_HOST, "/", now).is_some())
}

/// Whether a yt-dlp message is about the key that decrypts the cookies (a
/// keyring, `KWallet`, the macOS Keychain, or Windows' DPAPI key).
fn is_key_trouble(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "no key found",
        "keyring",
        "kwallet",
        "secretstorage",
        "find-generic-password",
        "local state",
        "encrypted key",
        "invalid key",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

/// Unreadable for `reason`, saying `message`.
fn unreadable(reason: UnreadableReason, message: impl Into<String>) -> Classified {
    Classified::Unreadable {
        reason,
        message: message.into(),
    }
}

/// Classifies `profile`'s cookies as yt-dlp exported them (or failed to)
/// at Unix time `now`.
#[must_use]
pub fn classify(
    profile: &BrowserProfile,
    export: Result<BrowserExport, BrowserCookiesError>,
    now: u64,
) -> Classified {
    let export = match export {
        Ok(export) => export,
        Err(error) => return export_failure(&error),
    };
    let jar = match CookieJar::parse(&export.jar) {
        Ok(jar) => jar,
        Err(CookieJarError::Empty) => CookieJar::from_cookies(vec![]),
        Err(error) => {
            return unreadable(
                UnreadableReason::Failed,
                format!("yt-dlp's cookie file doesn't parse: {error}"),
            );
        }
    };
    // Nothing read at all: the key is what's missing
    let nothing_read = jar.is_empty();
    let jar = youtube_cookies(&jar);
    if has_signed_in_session(&jar, now) {
        return Classified::SignedIn(jar);
    }

    if export.undecryptable > 0 {
        let mut message = format!(
            "{} of its cookies couldn't be decrypted",
            export.undecryptable
        );
        for warning in &export.warnings {
            message.push_str("; ");
            message.push_str(warning);
        }
        let reason = if profile.app_bound_encryption {
            UnreadableReason::AppBoundEncryption
        } else if nothing_read
            || export
                .warnings
                .iter()
                .any(|warning| is_key_trouble(warning))
        {
            UnreadableReason::NoKey
        } else {
            UnreadableReason::Undecryptable
        };
        return unreadable(reason, message);
    }

    Classified::SignedOut(if has_expired_session(&jar, now) {
        SignedOutReason::SessionExpired
    } else {
        SignedOutReason::NoSession
    })
}

/// Whether one of `jar`'s session cookies (the `SAPISID` family or a
/// `__Secure-*PSID`) expired by Unix time `now`.
fn has_expired_session(jar: &CookieJar, now: u64) -> bool {
    jar.cookies().iter().any(|cookie| {
        (SESSION_COOKIES.contains(&cookie.name.as_str())
            || PSID_COOKIES.contains(&cookie.name.as_str()))
            && cookie.is_expired(now)
    })
}

/// Why yt-dlp couldn't export a browser's cookies.
fn export_failure(error: &BrowserCookiesError) -> Classified {
    let message = error.to_string();
    let reason = match error {
        BrowserCookiesError::Run(RunError::NotInstalled { .. }) => {
            UnreadableReason::ExtractorMissing
        }
        BrowserCookiesError::Run(RunError::Timeout { .. }) => UnreadableReason::TimedOut,
        BrowserCookiesError::Run(RunError::Io { .. }) | BrowserCookiesError::Io { .. } => {
            UnreadableReason::Failed
        }
        BrowserCookiesError::Failed { message, .. } => {
            if message.contains("Could not copy Chrome cookie database") {
                UnreadableReason::DatabaseLocked
            } else if is_key_trouble(message) {
                UnreadableReason::NoKey
            } else {
                UnreadableReason::Failed
            }
        }
    };
    unreadable(reason, message)
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use moosicbox_youtube_models::auth::BrowserCookies;
    use pretty_assertions::assert_eq;

    use super::*;

    const NOW: u64 = 1_796_668_557;
    const LATER: u64 = NOW + 86_400;
    const EARLIER: u64 = NOW - 86_400;

    fn profile(app_bound_encryption: bool) -> BrowserProfile {
        BrowserProfile {
            browser: BrowserCookies::new("chrome"),
            browser_name: "Google Chrome",
            profile_name: Some("Default".to_string()),
            path: PathBuf::from("/home/me/.config/google-chrome/Default"),
            app_bound_encryption,
        }
    }

    fn line(domain: &str, name: &str, expires: u64) -> String {
        format!("{domain}\tTRUE\t/\tTRUE\t{expires}\t{name}\tvalue-of-{name}\n")
    }

    /// A browser's whole jar: a youtube.com session (its cookies expiring
    /// at `expires`) and other sites' cookies.
    fn browser_jar(expires: u64) -> String {
        [
            "# Netscape HTTP Cookie File\n".to_string(),
            line(".youtube.com", "SAPISID", expires),
            line(".youtube.com", "__Secure-1PSID", expires),
            line(".youtube.com", "__Secure-3PSID", expires),
            line(".youtube.com", "LOGIN_INFO", expires),
            line(".youtube.com", "PREF", LATER),
            line("music.youtube.com", "MUSIC", LATER),
            line(".google.com", "SID", LATER),
            line(".example.com", "session", LATER),
            line("notyoutube.com", "x", LATER),
        ]
        .concat()
    }

    fn export(jar: String, undecryptable: u32, warnings: &[&str]) -> BrowserExport {
        BrowserExport {
            jar,
            undecryptable,
            warnings: warnings.iter().map(ToString::to_string).collect(),
        }
    }

    fn done(classified: Classified) -> BrowserLogin {
        classified
            .into_login()
            .unwrap_or_else(|jar| panic!("signed in: {jar:?}"))
    }

    #[test]
    fn a_signed_in_session_keeps_only_youtube_cookies() {
        let Classified::SignedIn(jar) =
            classify(&profile(false), Ok(export(browser_jar(LATER), 0, &[])), NOW)
        else {
            panic!("not signed in");
        };
        let names = jar
            .cookies()
            .iter()
            .map(|cookie| cookie.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "SAPISID",
                "__Secure-1PSID",
                "__Secure-3PSID",
                "LOGIN_INFO",
                "PREF",
                "MUSIC"
            ]
        );
    }

    #[test]
    fn a_session_without_a_psid_cookie_isnt_signed_in() {
        let jar = [
            line(".youtube.com", "SAPISID", LATER),
            line(".youtube.com", "LOGIN_INFO", LATER),
        ]
        .concat();
        assert_eq!(
            done(classify(&profile(false), Ok(export(jar, 0, &[])), NOW)),
            BrowserLogin::SignedOut {
                reason: SignedOutReason::NoSession
            }
        );
    }

    #[test]
    fn expired_sessions_and_no_sessions_are_signed_out() {
        assert_eq!(
            done(classify(
                &profile(false),
                Ok(export(browser_jar(EARLIER), 0, &[])),
                NOW
            )),
            BrowserLogin::SignedOut {
                reason: SignedOutReason::SessionExpired
            }
        );
        // A Chromium expiry yt-dlp writes as it is (2026-02-07)
        let chromium = [
            line(".youtube.com", "SAPISID", 13_414_962_561_293_028),
            line(".youtube.com", "__Secure-1PSID", 13_414_962_561_292_872),
        ]
        .concat();
        assert_eq!(
            done(classify(&profile(false), Ok(export(chromium, 0, &[])), NOW)),
            BrowserLogin::SignedOut {
                reason: SignedOutReason::SessionExpired
            }
        );
        let anonymous = [
            "# Netscape HTTP Cookie File\n".to_string(),
            line(".youtube.com", "VISITOR_INFO1_LIVE", LATER),
            line(".youtube.com", "PREF", LATER),
        ]
        .concat();
        assert_eq!(
            done(classify(
                &profile(false),
                Ok(export(anonymous, 0, &[])),
                NOW
            )),
            BrowserLogin::SignedOut {
                reason: SignedOutReason::NoSession
            }
        );
        // An empty jar (a browser that never saw YouTube)
        assert_eq!(
            done(classify(
                &profile(false),
                Ok(export("# Netscape HTTP Cookie File\n".to_string(), 0, &[])),
                NOW
            )),
            BrowserLogin::SignedOut {
                reason: SignedOutReason::NoSession
            }
        );
    }

    #[test]
    fn undecryptable_cookies_are_unreadable_with_the_reason() {
        let empty = "# Netscape HTTP Cookie File\n".to_string();
        // Windows Chrome with app-bound encryption: v20 cookies yt-dlp skips
        assert_eq!(
            done(classify(
                &profile(true),
                Ok(export(empty.clone(), 42, &[])),
                NOW
            )),
            BrowserLogin::Unreadable {
                reason: UnreadableReason::AppBoundEncryption,
                message: "42 of its cookies couldn't be decrypted".to_string(),
            }
        );
        // Linux Edge without the keyring's key (yt-dlp's real output)
        assert_eq!(
            done(classify(
                &profile(false),
                Ok(export(
                    empty,
                    96,
                    &["cannot decrypt v11 cookies: no key found"]
                )),
                NOW
            )),
            BrowserLogin::Unreadable {
                reason: UnreadableReason::NoKey,
                message: "96 of its cookies couldn't be decrypted; cannot decrypt v11 cookies: no key found"
                    .to_string(),
            }
        );
        // Some cookies read, the session's didn't
        let some = [line(".example.com", "x", LATER)].concat();
        assert_eq!(
            done(classify(&profile(false), Ok(export(some, 3, &[])), NOW)),
            BrowserLogin::Unreadable {
                reason: UnreadableReason::Undecryptable,
                message: "3 of its cookies couldn't be decrypted".to_string(),
            }
        );
    }

    #[test]
    fn a_session_that_decrypted_is_signed_in_even_when_others_didnt() {
        assert!(matches!(
            classify(&profile(true), Ok(export(browser_jar(LATER), 5, &[])), NOW),
            Classified::SignedIn(_)
        ));
    }

    #[test]
    fn export_failures_are_unreadable_with_the_reason() {
        let failed = |message: &str| {
            Err(BrowserCookiesError::Failed {
                browser: "chrome".to_string(),
                message: message.to_string(),
            })
        };
        let cases: Vec<(Result<BrowserExport, BrowserCookiesError>, UnreadableReason)> = vec![
            (
                Err(RunError::NotInstalled {
                    program: "yt-dlp".to_string(),
                }
                .into()),
                UnreadableReason::ExtractorMissing,
            ),
            (
                Err(RunError::Timeout {
                    program: "yt-dlp".to_string(),
                    timeout: Duration::from_secs(60),
                }
                .into()),
                UnreadableReason::TimedOut,
            ),
            (
                Err(BrowserCookiesError::Io {
                    action: "create",
                    source: std::io::Error::other("disk full"),
                }),
                UnreadableReason::Failed,
            ),
            (
                failed(
                    "Could not copy Chrome cookie database. See  https://github.com/yt-dlp/yt-dlp/issues/7271  for more info",
                ),
                UnreadableReason::DatabaseLocked,
            ),
            (
                failed("failed to read from keyring"),
                UnreadableReason::NoKey,
            ),
            (
                failed("could not find chrome cookies database in \"/x\""),
                UnreadableReason::Failed,
            ),
        ];
        for (result, reason) in cases {
            let message = result.as_ref().err().map(ToString::to_string).unwrap();
            assert_eq!(
                done(classify(&profile(false), result, NOW)),
                BrowserLogin::Unreadable { reason, message }
            );
        }
    }

    #[test]
    fn a_jar_that_doesnt_parse_is_unreadable() {
        let login = done(classify(
            &profile(false),
            Ok(export("not\ta\tjar\n".to_string(), 0, &[])),
            NOW,
        ));
        assert!(
            matches!(
                &login,
                BrowserLogin::Unreadable { reason: UnreadableReason::Failed, message }
                    if message.contains("line 1")
            ),
            "{login:?}"
        );
    }
}
