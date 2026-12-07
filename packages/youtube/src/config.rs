//! Loading the provider's settings.
//!
//! Three layers, later ones winning field by field (see
//! [`moosicbox_youtube_models::config`]):
//!
//! 1. the config file's `services.youtube` object, passed in by the caller
//! 2. the environment, `YOUTUBE_*` variables ([`env_layer`])
//! 3. the profile database (`crate::db::get_youtube_settings`)

use moosicbox_youtube_models::config::{YoutubeConfig, YoutubeConfigError, YoutubeConfigLayer};

/// Reads the environment's settings layer from the `YOUTUBE_*` variables
/// listed in [`moosicbox_youtube_models::config::env`].
///
/// # Errors
///
/// * If a variable is invalid (see [`YoutubeConfigLayer::from_vars`])
pub fn env_layer() -> Result<YoutubeConfigLayer, YoutubeConfigError> {
    YoutubeConfigLayer::from_vars(|name| switchy_env::var(name).ok())
}

/// Merges the config-file layer, the environment, and the database layer, in
/// that order, into effective settings.
///
/// # Errors
///
/// * If the merged settings are invalid (see [`YoutubeConfig::from_layer`])
pub fn resolve_config(
    file: Option<YoutubeConfigLayer>,
    env: YoutubeConfigLayer,
    db: Option<YoutubeConfigLayer>,
) -> Result<YoutubeConfig, YoutubeConfigError> {
    YoutubeConfig::from_layers(file.into_iter().chain([env]).chain(db))
}

/// Why the provider's settings couldn't be loaded.
#[cfg(feature = "db")]
#[derive(Debug, thiserror::Error)]
pub enum LoadYoutubeConfigError {
    /// The settings are invalid
    #[error(transparent)]
    Config(#[from] YoutubeConfigError),
    /// The stored settings couldn't be read
    #[error(transparent)]
    Database(#[from] crate::db::GetYoutubeConfigError),
}

/// Loads the profile's effective settings: `file` (the config file's
/// `services.youtube` object, if any), then the environment, then the
/// settings stored in `db` (sealed credentials opened with `key`).
///
/// # Errors
///
/// * If a `YOUTUBE_*` variable is invalid
/// * If the stored settings can't be read, or a sealed credential opened
/// * If the merged settings are invalid
#[cfg(feature = "db")]
pub async fn load_config(
    db: &switchy_database::profiles::LibraryDatabase,
    key: Option<&crate::secrets::SecretKey>,
    file: Option<YoutubeConfigLayer>,
) -> Result<YoutubeConfig, LoadYoutubeConfigError> {
    let env = env_layer()?;
    let stored = crate::db::get_youtube_settings(db, key).await?;

    Ok(resolve_config(file, env, Some(stored))?)
}

#[cfg(test)]
mod tests {
    use moosicbox_youtube_models::{
        auth::AuthMode,
        config::{PreferredAudioFormat, env},
        ytdlp::{ReleaseChannel, YtDlpProvisioning},
    };
    use pretty_assertions::assert_eq;
    use serial_test::serial;

    use super::*;

    /// Sets `vars` in the simulated environment for the life of the guard.
    struct EnvGuard;

    impl EnvGuard {
        fn set(vars: &[(&str, &str)]) -> Self {
            for name in env::ALL {
                switchy_env::simulator::remove_var(name);
            }
            for (name, value) in vars {
                switchy_env::simulator::set_var(name, value);
            }
            Self
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for name in env::ALL {
                switchy_env::simulator::remove_var(name);
            }
        }
    }

    #[test]
    #[serial(youtube_env)]
    fn the_environment_layer_reads_youtube_variables() {
        let _env = EnvGuard::set(&[
            (env::PREFERRED_AUDIO_FORMAT, "aac"),
            (env::YTDLP, "MANAGED"),
            (env::YTDLP_CHANNEL, "NIGHTLY"),
        ]);

        assert_eq!(
            env_layer().unwrap(),
            YoutubeConfigLayer {
                preferred_audio_format: Some(PreferredAudioFormat::Aac),
                ytdlp: Some(YtDlpProvisioning::managed(ReleaseChannel::Nightly)),
                ..Default::default()
            }
        );
    }

    #[test]
    #[serial(youtube_env)]
    fn an_invalid_variable_is_an_error() {
        let _env = EnvGuard::set(&[(env::MAX_RETRIES, "many")]);

        assert!(matches!(
            env_layer(),
            Err(YoutubeConfigError::InvalidValue {
                name: env::MAX_RETRIES,
                ..
            })
        ));
    }

    #[test]
    fn the_database_beats_the_environment_which_beats_the_file() {
        let file = YoutubeConfigLayer {
            preferred_audio_format: Some(PreferredAudioFormat::Aac),
            max_retries: Some(7),
            extract_timeout_secs: Some(10),
            ..Default::default()
        };
        let env = YoutubeConfigLayer {
            preferred_audio_format: Some(PreferredAudioFormat::Opus),
            extract_timeout_secs: Some(20),
            ..Default::default()
        };
        let db = YoutubeConfigLayer {
            extract_timeout_secs: Some(30),
            ..Default::default()
        };

        let config = resolve_config(Some(file), env, Some(db)).unwrap();

        assert_eq!(config.pacing.max_retries, 7, "only the file sets it");
        assert_eq!(config.preferred_audio_format, PreferredAudioFormat::Opus);
        assert_eq!(config.extraction.timeout.as_secs(), 30);
    }

    #[test]
    fn no_layers_resolve_to_the_defaults() {
        assert_eq!(
            resolve_config(None, YoutubeConfigLayer::default(), None).unwrap(),
            YoutubeConfig::default()
        );
    }

    #[test]
    fn invalid_merged_settings_are_an_error() {
        // The file picks cookies mode, and nothing gives a jar
        let file = YoutubeConfigLayer {
            auth_mode: Some(AuthMode::Cookies),
            ..Default::default()
        };

        assert!(matches!(
            resolve_config(Some(file), YoutubeConfigLayer::default(), None),
            Err(YoutubeConfigError::MissingCookies {
                mode: AuthMode::Cookies,
                ..
            })
        ));
    }

    #[cfg(feature = "db")]
    mod db {
        use std::{path::PathBuf, sync::Arc};

        use moosicbox_youtube_models::auth::CookieSource;
        use pretty_assertions::assert_eq;
        use switchy_database::profiles::LibraryDatabase;

        use super::*;

        async fn library_db() -> LibraryDatabase {
            let database = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
            moosicbox_schema::migrate_library(&*database).await.unwrap();
            Arc::new(database).into()
        }

        #[test_log::test(switchy_async::test)]
        #[serial(youtube_env)]
        async fn loading_layers_the_file_the_environment_and_the_database() {
            let _env = EnvGuard::set(&[
                (env::COOKIES_FILE, "/env/cookies.txt"),
                (env::MAX_RETRIES, "2"),
            ]);
            let db = library_db().await;
            let file = YoutubeConfigLayer {
                ytdlp: Some(YtDlpProvisioning::Path {
                    path: PathBuf::from("/file/yt-dlp"),
                }),
                max_retries: Some(9),
                ..Default::default()
            };

            // Nothing stored yet: the file and the environment
            let config = load_config(&db, None, Some(file.clone())).await.unwrap();
            assert_eq!(config.auth_mode, AuthMode::Cookies);
            assert_eq!(
                config.active_cookies(),
                Some(&CookieSource::File {
                    path: PathBuf::from("/env/cookies.txt"),
                })
            );
            assert_eq!(
                config.ytdlp,
                YtDlpProvisioning::Path {
                    path: PathBuf::from("/file/yt-dlp"),
                }
            );
            assert_eq!(config.pacing.max_retries, 2);

            // The profile's own settings win
            crate::db::save_youtube_settings(
                &db,
                None,
                &YoutubeConfigLayer {
                    auth_mode: Some(AuthMode::Anonymous),
                    max_retries: Some(0),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let config = load_config(&db, None, Some(file)).await.unwrap();
            assert_eq!(config.auth_mode, AuthMode::Anonymous);
            assert_eq!(config.active_cookies(), None);
            assert_eq!(config.pacing.max_retries, 0);
        }

        #[test_log::test(switchy_async::test)]
        #[serial(youtube_env)]
        async fn loading_reports_each_kind_of_failure() {
            let db = library_db().await;

            // An invalid variable
            {
                let _env = EnvGuard::set(&[(env::YTDLP, "PATH")]);
                assert!(matches!(
                    load_config(&db, None, None).await,
                    Err(LoadYoutubeConfigError::Config(
                        YoutubeConfigError::InvalidValue { .. }
                    ))
                ));
            }

            let _env = EnvGuard::set(&[]);

            // Invalid merged settings
            crate::db::save_youtube_settings(
                &db,
                None,
                &YoutubeConfigLayer {
                    auth_mode: Some(AuthMode::BrowserCookies),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            assert!(matches!(
                load_config(&db, None, None).await,
                Err(LoadYoutubeConfigError::Config(
                    YoutubeConfigError::MissingCookies { .. }
                ))
            ));

            // Unreadable stored settings
            db.update(crate::db::TABLE)
                .value("auth_mode", "PASSWORD")
                .execute(&*db)
                .await
                .unwrap();
            assert!(matches!(
                load_config(&db, None, None).await,
                Err(LoadYoutubeConfigError::Database(_))
            ));
        }
    }
}
