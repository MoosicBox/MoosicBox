//! Each profile's media APIs.
//!
//! [`PROFILES`] is where a server keeps every profile's sources, music and
//! video alike. With the `api` feature, [`MediaApis`] is an actix-web
//! extractor for the requesting profile's sources.

use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock, RwLock},
};

use crate::MediaApis;

/// Every profile's media APIs.
pub static PROFILES: LazyLock<MediaApisProfiles> = LazyLock::new(MediaApisProfiles::default);

/// A registry of media APIs by profile.
#[allow(clippy::module_name_repetitions)]
#[derive(Default)]
pub struct MediaApisProfiles {
    profiles: Arc<RwLock<BTreeMap<String, MediaApis>>>,
}

impl std::fmt::Debug for MediaApisProfiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaApisProfiles")
            .field("profiles", &self.names())
            .finish()
    }
}

impl MediaApisProfiles {
    /// Adds `profile`'s media APIs, registering the profile.
    ///
    /// # Panics
    ///
    /// * If the `RwLock` is poisoned
    pub fn add(&self, profile: String, media_apis: MediaApis) {
        moosicbox_profiles::PROFILES.add(profile.clone());
        self.profiles.write().unwrap().insert(profile, media_apis);
    }

    /// Sets `profile`'s media APIs, replacing any it had.
    ///
    /// # Panics
    ///
    /// * If the `RwLock` is poisoned
    pub fn upsert(&self, profile: String, media_apis: MediaApis) {
        self.profiles.write().unwrap().insert(profile, media_apis);
    }

    /// Removes `profile`'s media APIs.
    ///
    /// # Panics
    ///
    /// * If the `RwLock` is poisoned
    pub fn remove(&self, profile: &str) {
        self.profiles.write().unwrap().remove(profile);
    }

    /// Adds `profile`'s media APIs and returns them.
    ///
    /// # Panics
    ///
    /// * If the `RwLock` is poisoned
    #[must_use]
    pub fn add_fetch(&self, profile: &str, media_apis: MediaApis) -> MediaApis {
        self.add(profile.to_owned(), media_apis.clone());
        media_apis
    }

    /// `profile`'s media APIs.
    ///
    /// # Panics
    ///
    /// * If the `RwLock` is poisoned
    #[must_use]
    pub fn get(&self, profile: &str) -> Option<MediaApis> {
        self.profiles.read().unwrap().get(profile).cloned()
    }

    /// Every profile with media APIs.
    ///
    /// # Panics
    ///
    /// * If the `RwLock` is poisoned
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.profiles.read().unwrap().keys().cloned().collect()
    }
}

#[cfg(feature = "api")]
pub mod api {
    //! Actix-web request extraction for the requesting profile's media APIs.

    use actix_web::{FromRequest, HttpRequest, dev::Payload, error::ErrorBadRequest};
    use moosicbox_profiles::api::ProfileName;

    use super::{MediaApis, PROFILES};

    impl FromRequest for MediaApis {
        type Error = actix_web::Error;
        type Future = std::future::Ready<Result<Self, actix_web::Error>>;

        fn from_request(req: &HttpRequest, _: &mut Payload) -> Self::Future {
            std::future::ready(ProfileName::from_request_inner(req).and_then(|profile| {
                PROFILES
                    .get(&profile.0)
                    .ok_or_else(|| ErrorBadRequest("Invalid profile"))
            }))
        }
    }
}
