//! [`YoutubeProfiles`]: what a server keeps for `YouTube` across its
//! profiles.
//!
//! One yt-dlp provisioner, one [`YoutubeAuths`] registry (the providers and
//! the `/youtube` routes share each profile's sign-in through it), and one
//! [`YoutubeVideoApis`] registry of the profiles' providers. For each profile
//! [`YoutubeProfiles::add`] signs the profile in (with its config-file
//! settings), builds its [`StreamCache`] over a [`ProfileYtDlpExtractor`],
//! builds its [`YoutubeVideoApi`], registers it, and starts its periodic
//! account sync. [`YoutubeProfiles::apply_provisioning`] puts every
//! profile's yt-dlp provisioning in place and stops the background updaters
//! no profile uses.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use moosicbox_youtube_models::{
    config::YoutubeConfigLayer,
    ytdlp::{ReleaseChannel, YtDlpProvisioning},
};
use switchy_database::profiles::LibraryDatabase;
use thiserror::Error;

use crate::{
    auth::{
        AuthOptions, YoutubeAuthError, YoutubeAuths, browser::YtDlpCookieExporter,
        oauth::OAuthClient,
    },
    extract::{
        StreamCache,
        ytdlp::{
            ProfileYtDlpExtractor,
            provision::{DATA_SUBDIR, ProvisionError, YtDlpProvisioner},
        },
    },
    innertube::transport::HttpTransport,
    provider::{YoutubeVideoApi, YoutubeVideoApiBuilder, YoutubeVideoApiError, YoutubeVideoApis},
    secrets::{SecretKey, SecretKeyError},
};

/// Where the server's secret key file is, under the `MoosicBox` data
/// directory (when `YOUTUBE_SECRET_KEY` doesn't give the key).
pub const SECRET_KEY_FILE: &str = "youtube/secret.key";

/// The environment variable naming another `InnerTube` endpoint for every
/// profile's provider.
///
/// Unset, it's `https://www.youtube.com/youtubei/v1`. It can be a proxy, or
/// a stand-in serving recorded responses, like the screenshot tests' seeded
/// server.
pub const INNERTUBE_URL_ENV: &str = "YOUTUBE_INNERTUBE_URL";

/// The environment variable naming another base URL for the OAuth device
/// flow's endpoints (the phone sign-in).
///
/// Unset, it's [`crate::auth::oauth::DEFAULT_BASE_URL`]. Like
/// [`INNERTUBE_URL_ENV`], it is for a proxy or a stand-in, like the
/// screenshot tests' seeded server.
pub const OAUTH_URL_ENV: &str = "YOUTUBE_OAUTH_URL";

/// The environment variable naming another place `YouTube`'s video
/// thumbnails are kept (`{url}/vi/{id}/{name}.jpg`) for every profile's
/// provider.
///
/// Unset, it's [`crate::provider::DEFAULT_THUMBNAIL_URL`]. Like
/// [`INNERTUBE_URL_ENV`], it is for a proxy or a stand-in, like the
/// screenshot tests' seeded server.
pub const THUMBNAIL_URL_ENV: &str = "YOUTUBE_THUMBNAIL_URL";

/// The value of the environment variable `name`, trimmed, when it is set and
/// not empty.
fn env_url(name: &str) -> Option<String> {
    switchy_env::var(name)
        .ok()
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty())
}

/// Why the server's `YouTube` setup couldn't be made.
#[derive(Debug, Error)]
pub enum YoutubeSetupError {
    /// The secret key couldn't be read from the environment or its file
    #[error(transparent)]
    SecretKey(#[from] SecretKeyError),
    /// The yt-dlp provisioner couldn't be built
    #[error(transparent)]
    Provision(#[from] ProvisionError),
}

/// Why a profile's provider couldn't be set up.
#[derive(Debug, Error)]
pub enum YoutubeProfileError {
    /// The profile's sign-in couldn't be made
    #[error(transparent)]
    Auth(#[from] YoutubeAuthError),
    /// The provider couldn't be built
    #[error(transparent)]
    Build(#[from] YoutubeVideoApiError),
}

/// Why one profile's provisioning wasn't put in place.
#[derive(Debug, Error)]
pub enum ApplyProvisioningError {
    /// The profile's settings couldn't be read or are invalid
    #[error(transparent)]
    Config(#[from] YoutubeAuthError),
    /// yt-dlp couldn't be installed
    #[error(transparent)]
    Provision(#[from] ProvisionError),
}

/// What [`YoutubeProfiles::apply_provisioning`] did.
#[derive(Debug, Default)]
pub struct AppliedProvisioning {
    /// The profiles whose provisioning was put in place
    pub applied: BTreeSet<String>,
    /// The profiles whose provisioning wasn't, and why
    pub failed: BTreeMap<String, ApplyProvisioningError>,
    /// The channels whose background updater was stopped because no
    /// profile auto-updates it
    pub stopped: Vec<ReleaseChannel>,
}

/// The server's `YouTube` state across its profiles. Cheap to clone: clones
/// share everything.
#[derive(Debug, Clone)]
pub struct YoutubeProfiles {
    provisioner: Arc<YtDlpProvisioner>,
    auths: YoutubeAuths,
    apis: YoutubeVideoApis,
    apply_lock: Arc<switchy_async::sync::Mutex<()>>,
    innertube_url: Option<String>,
    thumbnail_url: Option<String>,
}

impl YoutubeProfiles {
    /// The options a server signs profiles in with: the TV client over HTTP
    /// for OAuth (at [`OAUTH_URL_ENV`]'s endpoints when it's set), browser
    /// cookies read by the yt-dlp `provisioner` provides, no secret key, and
    /// no config-file settings.
    #[must_use]
    pub fn default_options(provisioner: &Arc<YtDlpProvisioner>) -> AuthOptions {
        let mut oauth = OAuthClient::http(HttpTransport::DEFAULT_TIMEOUT);
        if let Some(url) = env_url(OAUTH_URL_ENV) {
            log::info!("YouTube's OAuth endpoints are at {url} ({OAUTH_URL_ENV})");
            oauth = oauth.with_base_url(url);
        }
        AuthOptions::new(oauth)
            .with_browser_exporter(Arc::new(YtDlpCookieExporter::new(provisioner.clone())))
    }

    /// The server's key: `YOUTUBE_SECRET_KEY` when it is set, else the key
    /// in the file at `key_file` (made, readable by its owner only, when it
    /// doesn't exist).
    ///
    /// # Errors
    ///
    /// * [`SecretKeyError::Invalid`] if the variable or the file doesn't
    ///   hold a key
    /// * [`SecretKeyError::Io`] if the file can't be read or written
    /// * [`SecretKeyError::Random`] if a new key can't be generated
    pub fn secret_key(key_file: &Path) -> Result<SecretKey, SecretKeyError> {
        SecretKey::from_env()?.map_or_else(|| SecretKey::load_or_create(key_file), Ok)
    }

    /// The setup of a server whose data directory is `data_dir`: managed
    /// yt-dlp binaries under [`DATA_SUBDIR`] there, and stored credentials
    /// encrypted with the key [`Self::secret_key`] finds (its file is
    /// [`SECRET_KEY_FILE`] there).
    ///
    /// # Errors
    ///
    /// * [`YoutubeSetupError::SecretKey`] if the key can't be read or made
    /// * [`YoutubeSetupError::Provision`] if the provisioner's HTTP client
    ///   can't be built
    pub fn for_data_dir(data_dir: &Path) -> Result<Self, YoutubeSetupError> {
        let key = Self::secret_key(&data_dir.join(SECRET_KEY_FILE))?;
        Self::for_data_dir_with_key(data_dir, Some(key))
    }

    /// The setup of a server whose data directory is `data_dir` (managed
    /// yt-dlp binaries under [`DATA_SUBDIR`] there), encrypting stored
    /// credentials with `key`.
    ///
    /// # Errors
    ///
    /// * [`YoutubeSetupError::Provision`] if the provisioner's HTTP client
    ///   can't be built
    pub fn for_data_dir_with_key(
        data_dir: &Path,
        key: Option<SecretKey>,
    ) -> Result<Self, YoutubeSetupError> {
        let provisioner = Arc::new(YtDlpProvisioner::new(managed_root(data_dir))?);
        let options = Self::default_options(&provisioner).with_secret_key(key);
        Ok(Self::new(options, provisioner))
    }

    /// The setup signing profiles in with `options` and running yt-dlp as
    /// `provisioner` provides it. A new binary the provisioner installs
    /// clears every provider's outdated flag.
    #[must_use]
    pub fn new(options: AuthOptions, provisioner: Arc<YtDlpProvisioner>) -> Self {
        let apis = YoutubeVideoApis::new();
        let registry = apis.downgrade();
        provisioner.on_update(Arc::new(move |_| {
            if let Some(apis) = YoutubeVideoApis::upgrade(&registry) {
                for (_, api) in apis.all() {
                    api.streams().reset_outdated();
                }
            }
        }));
        Self {
            provisioner,
            auths: YoutubeAuths::new(options),
            apis,
            apply_lock: Arc::default(),
            innertube_url: None,
            thumbnail_url: None,
        }
    }

    /// The same setup, with every profile's provider asking `InnerTube` at
    /// `url` instead of `YouTube`'s own endpoint.
    #[must_use]
    pub fn with_innertube_url(mut self, url: impl Into<String>) -> Self {
        self.innertube_url = Some(url.into());
        self
    }

    /// The setup with the `InnerTube` endpoint [`INNERTUBE_URL_ENV`] names,
    /// when it's set and not empty.
    #[must_use]
    pub fn with_innertube_url_from_env(self) -> Self {
        match env_url(INNERTUBE_URL_ENV) {
            Some(url) => {
                log::info!("YouTube's InnerTube endpoint is {url} ({INNERTUBE_URL_ENV})");
                self.with_innertube_url(url)
            }
            None => self,
        }
    }

    /// The `InnerTube` endpoint the providers ask, when it isn't `YouTube`'s
    /// own.
    #[must_use]
    pub fn innertube_url(&self) -> Option<&str> {
        self.innertube_url.as_deref()
    }

    /// The same setup, with every profile's provider finding video
    /// thumbnails at `url` instead of `YouTube`'s own place.
    #[must_use]
    pub fn with_thumbnail_url(mut self, url: impl Into<String>) -> Self {
        self.thumbnail_url = Some(url.into());
        self
    }

    /// The setup with the thumbnail place [`THUMBNAIL_URL_ENV`] names, when
    /// it's set and not empty.
    #[must_use]
    pub fn with_thumbnail_url_from_env(self) -> Self {
        match env_url(THUMBNAIL_URL_ENV) {
            Some(url) => {
                log::info!("YouTube's video thumbnails are at {url} ({THUMBNAIL_URL_ENV})");
                self.with_thumbnail_url(url)
            }
            None => self,
        }
    }

    /// Where the providers find video thumbnails, when it isn't `YouTube`'s
    /// own place.
    #[must_use]
    pub fn thumbnail_url(&self) -> Option<&str> {
        self.thumbnail_url.as_deref()
    }

    /// The yt-dlp provisioner.
    #[must_use]
    pub const fn provisioner(&self) -> &Arc<YtDlpProvisioner> {
        &self.provisioner
    }

    /// The profiles' sign-ins.
    #[must_use]
    pub const fn auths(&self) -> &YoutubeAuths {
        &self.auths
    }

    /// The profiles' providers.
    #[must_use]
    pub const fn video_apis(&self) -> &YoutubeVideoApis {
        &self.apis
    }

    /// The `/youtube` routes' state, sharing these sign-ins and providers.
    /// Detected browsers' accounts are asked of the same `InnerTube`
    /// endpoint as the providers.
    #[cfg(feature = "api")]
    #[must_use]
    pub fn api_state(&self) -> crate::api::YoutubeApiState {
        let state = crate::api::YoutubeApiState::new(self.provisioner.clone())
            .with_auths(self.auths.clone())
            .with_video_apis(self.apis.clone());
        match &self.innertube_url {
            Some(url) => state.with_browser_detector(
                crate::detect::BrowserDetector::with_provisioner(self.provisioner.clone())
                    .with_account_lookup(Some(Arc::new(
                        crate::detect::InnerTubeAccountLookup::new().with_base_url(url.clone()),
                    ))),
            ),
            None => state,
        }
    }

    /// Sets `profile` (whose database is `db`) up: signs it in with
    /// `file_layer` (its config-file settings) over the shared ones, builds
    /// its provider over a stream cache of the yt-dlp its settings name,
    /// registers it (replacing, and stopping, one set up before), and starts
    /// its periodic account sync. Returns the provider.
    ///
    /// # Errors
    ///
    /// * [`YoutubeProfileError::Auth`] if the sign-in can't be made
    /// * [`YoutubeProfileError::Build`] if the provider can't be built
    pub async fn add(
        &self,
        profile: &str,
        db: &LibraryDatabase,
        file_layer: Option<YoutubeConfigLayer>,
    ) -> Result<YoutubeVideoApi, YoutubeProfileError> {
        self.add_with(profile, db, file_layer, |builder| builder)
            .await
    }

    /// [`Self::add`], letting `configure` set the provider's builder up
    /// (its transport, sleepers, or stream sizer).
    ///
    /// # Errors
    ///
    /// * [`YoutubeProfileError::Auth`] if the sign-in can't be made
    /// * [`YoutubeProfileError::Build`] if the provider can't be built
    pub async fn add_with(
        &self,
        profile: &str,
        db: &LibraryDatabase,
        file_layer: Option<YoutubeConfigLayer>,
        configure: impl FnOnce(YoutubeVideoApiBuilder) -> YoutubeVideoApiBuilder + Send,
    ) -> Result<YoutubeVideoApi, YoutubeProfileError> {
        let auth = self.auths.open(profile, db, file_layer).await?;
        let cache = Arc::new(StreamCache::new(Arc::new(ProfileYtDlpExtractor::new(
            auth.clone(),
            self.provisioner.clone(),
        ))));
        let mut builder = YoutubeVideoApi::builder(auth, cache);
        if let Some(url) = &self.innertube_url {
            builder = builder.base_url(url.clone());
        }
        if let Some(url) = &self.thumbnail_url {
            builder = builder.thumbnail_url(url.clone());
        }
        let api = configure(builder).build().await?;

        self.apis.remove(profile);
        self.apis.insert(profile, api.clone());
        api.start_periodic_sync();
        log::debug!("add: YouTube is set up for the profile '{profile}'");

        Ok(api)
    }

    /// Forgets `profile` (it was removed): stops its provider's periodic
    /// sync and drops its provider and sign-in. Returns whether it had a
    /// provider.
    pub async fn remove(&self, profile: &str) -> bool {
        let removed = self.apis.remove(profile).is_some();
        self.auths.remove(profile).await;
        removed
    }

    /// Puts each registered profile's yt-dlp provisioning in place
    /// (installing a managed binary that isn't there, starting or stopping
    /// its channel's background updater), then stops the updaters of the
    /// channels no profile auto-updates. A profile that fails is reported
    /// and doesn't stop the others; when a profile's settings can't be
    /// read, no updater is stopped (it may be that profile's). Runs one at a
    /// time.
    pub async fn apply_provisioning(&self) -> AppliedProvisioning {
        let _lock = self.apply_lock.lock().await;
        let mut result = AppliedProvisioning::default();
        let mut wanted = BTreeSet::new();
        let mut unknown = false;

        for (profile, api) in self.apis.all() {
            let config = match api.youtube_auth().config().await {
                Ok(config) => config,
                Err(e) => {
                    log::warn!(
                        "Couldn't read the YouTube settings of the profile '{profile}': {e}"
                    );
                    unknown = true;
                    result.failed.insert(profile, e.into());
                    continue;
                }
            };
            if let YtDlpProvisioning::Managed {
                channel,
                auto_update: true,
                ..
            } = &config.ytdlp
            {
                wanted.insert(*channel);
            }
            match self.provisioner.apply(&config.ytdlp).await {
                Ok(_) => {
                    result.applied.insert(profile);
                }
                Err(e) => {
                    log::warn!(
                        "Couldn't put yt-dlp ({}) in place for the profile '{profile}': {e}",
                        config.ytdlp.kind()
                    );
                    result.failed.insert(profile, e.into());
                }
            }
        }

        if !unknown {
            for channel in self.provisioner.auto_updating_channels() {
                if !wanted.contains(&channel) && self.provisioner.stop_auto_update(channel) {
                    log::debug!("apply_provisioning: no profile auto-updates yt-dlp {channel}");
                    result.stopped.push(channel);
                }
            }
        }

        result
    }
}

/// Where managed yt-dlp binaries go under `data_dir`.
fn managed_root(data_dir: &Path) -> PathBuf {
    data_dir.join(DATA_SUBDIR)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn managed_binaries_go_under_the_data_directory() {
        assert_eq!(
            managed_root(Path::new("/data/server")),
            PathBuf::from("/data/server/youtube/yt-dlp")
        );
    }
}
