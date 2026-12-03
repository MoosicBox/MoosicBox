//! The server the app is connected to, as file URLs need it.
//!
//! Album and artist images load straight from the server, so their URLs
//! carry the active profile (and, for servers that need it, the access
//! token). The app keeps this in step with its connection through
//! [`set_profile`] and [`set_token`].

use std::sync::RwLock;

static PROFILE: RwLock<String> = RwLock::new(String::new());
static TOKEN: RwLock<Option<String>> = RwLock::new(None);

/// The profile used when a connection doesn't choose one.
pub(crate) const DEFAULT_PROFILE: &str = "master";

/// Sets the profile file URLs ask the server for.
///
/// # Panics
///
/// * If the server profile lock is poisoned
pub fn set_profile(profile: &str) {
    let mut current = PROFILE.write().unwrap();
    if *current != profile {
        profile.clone_into(&mut current);
    }
}

/// The profile file URLs ask the server for.
///
/// # Panics
///
/// * If the server profile lock is poisoned
#[must_use]
pub fn profile() -> String {
    let profile = PROFILE.read().unwrap();
    if profile.is_empty() {
        DEFAULT_PROFILE.to_string()
    } else {
        profile.clone()
    }
}

/// Sets the access token server requests and file URLs carry, for servers
/// that require one.
///
/// # Panics
///
/// * If the server token lock is poisoned
pub fn set_token(token: Option<&str>) {
    let mut current = TOKEN.write().unwrap();
    if current.as_deref() != token {
        *current = token.map(ToString::to_string);
    }
}

/// The access token server requests and file URLs carry, if any.
///
/// # Panics
///
/// * If the server token lock is poisoned
#[must_use]
pub fn token() -> Option<String> {
    TOKEN.read().unwrap().clone()
}

/// The query parameters a file URL needs: the profile, and the access token
/// when the server requires one.
#[must_use]
pub fn files_query() -> String {
    let profile = crate::albums::encode_query_value(&profile());
    token().map_or_else(
        || format!("moosicboxProfile={profile}"),
        |token| {
            format!(
                "moosicboxProfile={profile}&authorization={}",
                crate::albums::encode_query_value(&token)
            )
        },
    )
}
