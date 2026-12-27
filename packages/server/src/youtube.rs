//! The `YouTube` provider's server setup (feature `youtube`).
//!
//! One [`YoutubeProfiles`] holds the yt-dlp provisioner (managed binaries
//! under the data directory's `youtube/yt-dlp`), the profiles' shared
//! sign-ins (credentials encrypted with `YOUTUBE_SECRET_KEY`, else the data
//! directory's `youtube/secret.key`), and each profile's provider. A
//! profile's config file (`services.youtube`) is its lowest settings layer.
//! `YOUTUBE_INNERTUBE_URL` points every provider at another `InnerTube`
//! endpoint, and `YOUTUBE_THUMBNAIL_URL` at another place for video
//! thumbnails.

use std::path::{Path, PathBuf};

use moosicbox_config::AppType;
use moosicbox_youtube::{
    YoutubeConfigLayer,
    profiles::{YoutubeProfiles, YoutubeSetupError},
    secrets::{SecretKey, SecretKeyError},
};

/// Why `YouTube` couldn't be set up for the server.
#[derive(Debug, thiserror::Error)]
pub enum YoutubeInitError {
    /// There is no data directory to keep yt-dlp and the secret key in
    #[error("YouTube needs the MoosicBox data directory, which couldn't be found")]
    NoDataDir,
    /// The secret key or the provisioner couldn't be set up
    #[error(transparent)]
    Setup(#[from] YoutubeSetupError),
    /// A simulated server's key couldn't be made
    #[error(transparent)]
    SecretKey(#[from] SecretKeyError),
}

/// The data directory of `app_type`'s server.
fn data_dir(app_type: AppType) -> Option<PathBuf> {
    moosicbox_config::get_app_config_dir_path(app_type)
}

/// Sets `YouTube` up for a server of `app_type`.
///
/// A simulated server keeps nothing on disk: its key is `YOUTUBE_SECRET_KEY`
/// or a new one for the run, like its databases.
///
/// # Errors
///
/// * [`YoutubeInitError::NoDataDir`] if there is no data directory
/// * [`YoutubeInitError::Setup`] if the secret key can't be read or made,
///   or the provisioner can't be built
/// * [`YoutubeInitError::SecretKey`] if a simulated server's key can't be
///   made
pub fn init(app_type: AppType) -> Result<YoutubeProfiles, YoutubeInitError> {
    let _ = &*moosicbox_youtube::API_SOURCE;

    if cfg!(feature = "simulator") {
        let dir = data_dir(app_type).unwrap_or_else(std::env::temp_dir);
        let key = match SecretKey::from_env()? {
            Some(key) => key,
            None => SecretKey::generate()?,
        };
        return Ok(YoutubeProfiles::for_data_dir_with_key(&dir, Some(key))?
            .with_innertube_url_from_env()
            .with_thumbnail_url_from_env());
    }

    let dir = data_dir(app_type).ok_or(YoutubeInitError::NoDataDir)?;
    init_in(&dir)
}

/// Sets `YouTube` up for a server whose data directory is `dir`.
pub fn init_in(dir: &Path) -> Result<YoutubeProfiles, YoutubeInitError> {
    let profiles = YoutubeProfiles::for_data_dir(dir)?
        .with_innertube_url_from_env()
        .with_thumbnail_url_from_env();
    log::debug!(
        "YouTube: yt-dlp managed under {}, credentials encrypted",
        dir.join(moosicbox_youtube::extract::ytdlp::provision::DATA_SUBDIR)
            .display()
    );
    Ok(profiles)
}

/// The `services.youtube` settings of `profile`'s config file, if it has
/// any.
///
/// # Errors
///
/// * If the profile's config file can't be read or parsed
pub fn profile_file_layer(
    app_type: AppType,
    profile: &str,
) -> Result<Option<YoutubeConfigLayer>, moosicbox_config::file::ConfigError> {
    Ok(
        moosicbox_config::file::load_profile_config(app_type, profile)?
            .youtube()
            .cloned(),
    )
}

/// Puts every profile's yt-dlp provisioning in place in the background
/// (installing a managed binary can take a while), logging what fails.
///
/// A simulated server doesn't: yt-dlp is a real program, which would run
/// outside the simulation.
pub fn apply_provisioning(profiles: &YoutubeProfiles) {
    if cfg!(feature = "simulator") {
        return;
    }

    let profiles = profiles.clone();
    switchy_async::runtime::Handle::current().spawn_with_name(
        "server: apply YouTube provisioning",
        async move {
            let applied = profiles.apply_provisioning().await;
            for (profile, error) in &applied.failed {
                log::error!("YouTube: yt-dlp isn't ready for the profile '{profile}': {error}");
            }
            if !applied.stopped.is_empty() {
                log::debug!(
                    "YouTube: stopped the yt-dlp updaters no profile uses: {:?}",
                    applied.stopped
                );
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use moosicbox_youtube::profiles::SECRET_KEY_FILE;

    use super::*;

    #[test]
    fn a_server_keeps_its_secret_key_in_its_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let profiles = init_in(dir.path()).unwrap();
        let key_file = dir.path().join(SECRET_KEY_FILE);
        assert!(key_file.is_file());
        assert_eq!(
            profiles
                .auths()
                .options()
                .secret_key()
                .map(SecretKey::to_hex),
            Some(
                std::fs::read_to_string(&key_file)
                    .unwrap()
                    .trim()
                    .to_string()
            )
        );
        // The same key on the next start
        let again = init_in(dir.path()).unwrap();
        assert_eq!(
            again.auths().options().secret_key().map(SecretKey::to_hex),
            profiles
                .auths()
                .options()
                .secret_key()
                .map(SecretKey::to_hex)
        );
    }

    #[test]
    fn a_broken_key_file_fails_the_setup() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join(SECRET_KEY_FILE);
        std::fs::create_dir_all(key_file.parent().unwrap()).unwrap();
        std::fs::write(&key_file, "not a key").unwrap();
        assert!(matches!(
            init_in(dir.path()),
            Err(YoutubeInitError::Setup(YoutubeSetupError::SecretKey(
                SecretKeyError::Invalid
            )))
        ));
    }
}
