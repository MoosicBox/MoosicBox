//! The server the app is connected to, as file URLs need it.
//!
//! Album and artist images load straight from the server, so their URLs
//! carry the active profile (and, for servers that need it, the access
//! token). The app keeps this in step with its connection through
//! [`set_profile`].

use std::sync::RwLock;

static PROFILE: RwLock<String> = RwLock::new(String::new());

/// The profile file URLs ask the server for.
const DEFAULT_PROFILE: &str = "master";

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
