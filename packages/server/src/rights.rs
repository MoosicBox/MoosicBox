//! What a device needs [`DeviceRights`] for, for every route of the server.
//!
//! Whatever isn't listed here needs full rights, so a new route is closed to limited devices
//! until someone opens it. The test in this module holds the whole table: a route that's
//! missing there fails it. What a `WebSocket` message needs is up to
//! `moosicbox_ws::models::InboundPayload::required_rights`.

use actix_web::http::Method;
use moosicbox_auth::{DeviceAuth, DeviceAuthMiddleware};
use moosicbox_auth_models::DeviceRights;

/// The routes that every signed-in device may read. Changing something there needs more.
const LISTEN_ONLY: &[&str] = &[
    "/audio-output/audio-outputs",
    "/audio-pipeline/sessions",
    "/audio-pipeline/sessions/{id}",
    "/audio-pipeline/sessions/{id}/ws",
    "/audio-zone",
    "/audio-zone/with-session",
    "/auth/rights",
    "/auth/settings",
    "/config/profiles",
    "/files/albums/{albumId}/source",
    "/files/albums/{albumId}/{size}",
    "/files/artists/{artistId}/source",
    "/files/artists/{artistId}/{size}",
    "/files/channel-banners/{channelId}/{size}",
    "/files/channels/{channelId}/{size}",
    "/files/media",
    "/files/media/dash/manifest.mpd",
    "/files/media/hls/master.m3u8",
    "/files/media/hls/media.m3u8",
    "/files/media/info",
    "/files/media/visualization",
    "/files/media/visualization/stream",
    r"/files/media/{protocol:hls|dash}/init.mp4",
    r"/files/media/{protocol:hls|dash}/{number:\d+}.m4s",
    "/files/medias/info",
    "/files/medias/url",
    "/files/silence",
    "/files/video-playlists/{playlistId}/{size}",
    "/files/videos/{videoId}/{size}",
    "/library/albums",
    "/library/albums/tracks",
    "/library/artists",
    "/library/artists/albums",
    "/library/favorites/albums",
    "/library/favorites/artists",
    "/library/favorites/tracks",
    "/library/search",
    "/library/track/url",
    "/library/tracks",
    "/media-api",
    "/media-api/search",
    "/menu/album",
    "/menu/album/tracks",
    "/menu/album/versions",
    "/menu/albums",
    "/menu/artist",
    "/menu/artist/albums",
    "/menu/artists",
    "/menu/tracks",
    "/music-api/lyrics",
    "/music-api/new-releases",
    "/player/signal-path",
    "/player/status",
    "/playlist/liked-items",
    "/playlist/playlist",
    "/playlist/playlist-items",
    "/playlist/playlists",
    "/qobuz/albums",
    "/qobuz/albums/tracks",
    "/qobuz/artists",
    "/qobuz/artists/albums",
    "/qobuz/favorites/albums",
    "/qobuz/favorites/artists",
    "/qobuz/favorites/tracks",
    "/qobuz/search",
    "/qobuz/track/url",
    "/qobuz/tracks",
    "/search/global-search",
    "/search/raw-global-search",
    "/session/play-history",
    "/session/schedules",
    "/session/session",
    "/session/session-audio-zone",
    "/session/session-playing",
    "/session/session-playlist",
    "/session/session-playlist-items",
    "/session/sessions",
    "/tidal/albums",
    "/tidal/albums/tracks",
    "/tidal/artists",
    "/tidal/artists/albums",
    "/tidal/favorites/albums",
    "/tidal/favorites/artists",
    "/tidal/favorites/tracks",
    "/tidal/search",
    "/tidal/track/playback-info",
    "/tidal/track/url",
    "/tidal/tracks",
    "/upnp/media-info",
    "/upnp/position-info",
    "/upnp/transport-info",
    "/upnp/volume",
    "/video-api/channel",
    "/video-api/channel/about",
    "/video-api/channel/playlists",
    "/video-api/channel/search",
    "/video-api/channel/shelves",
    "/video-api/channel/sorts",
    "/video-api/channel/tab",
    "/video-api/channel/tabs",
    "/video-api/channel/videos",
    "/video-api/channels",
    "/video-api/playlist",
    "/video-api/playlist/videos",
    "/video-api/playlists",
    "/video-api/video",
    "/video-api/video/page",
    "/video-api/video/stream-format",
    "/video-api/videos",
    // Each message is checked by itself
    "/ws",
];

/// Where a device sends its key, with the rights that it has over any other connection.
const DEVICE_KEY_PATH: &str = "/direct-connection/device-key";

/// What takes player rights: playback, the queue and playlists.
const PLAYER: &[(Method, &str)] = &[
    // The addresses that `UPnP` speakers play from
    (Method::POST, "/auth/media-urls"),
    (Method::POST, "/files/media/prefetch"),
    (Method::POST, "/player/next-track"),
    (Method::POST, "/player/pause"),
    (Method::POST, "/player/play/album"),
    (Method::POST, "/player/play/media"),
    (Method::POST, "/player/previous-track"),
    (Method::POST, "/player/resume"),
    (Method::POST, "/player/seek"),
    (Method::POST, "/player/stop"),
    (Method::POST, "/player/update-playback"),
    (Method::POST, "/playlist/liked-items"),
    (Method::DELETE, "/playlist/liked-items"),
    (Method::PATCH, "/playlist/playlist"),
    (Method::DELETE, "/playlist/playlist"),
    (Method::POST, "/playlist/playlist-items"),
    (Method::DELETE, "/playlist/playlist-items"),
    (Method::POST, "/playlist/playlist-items/move"),
    (Method::POST, "/playlist/playlists"),
    // A device offers its own outputs to play on
    (Method::POST, "/session/register-connection"),
    (Method::POST, "/session/register-players"),
    (Method::POST, "/session/schedules"),
    (Method::DELETE, "/session/schedules"),
    (Method::POST, "/upnp/pause"),
    (Method::POST, "/upnp/play"),
    (Method::POST, "/upnp/seek"),
    (Method::POST, "/upnp/volume"),
];

/// The rights that a request with `method` needs for `route`, given by its pattern.
pub fn required(method: &Method, route: &str) -> DeviceRights {
    if matches!(*method, Method::GET | Method::HEAD) && LISTEN_ONLY.contains(&route)
        // How a device sends its key, and no other's, to connect directly
        || *method == Method::PUT && route == DEVICE_KEY_PATH
    {
        DeviceRights::ListenOnly
    } else if PLAYER.iter().any(|(m, r)| m == method && *r == route) {
        DeviceRights::Player
    } else {
        DeviceRights::Full
    }
}

/// What checks every request: who it's from, and whether they may do it.
pub fn middleware(auth: DeviceAuth) -> DeviceAuthMiddleware {
    let middleware = DeviceAuthMiddleware::new(auth).with_rights(required);
    // A browser coming back from Qobuz's sign-in page has no token. It can only finish a
    // sign-in an authorized request started, which its unguessable `state` identifies
    #[cfg(feature = "qobuz")]
    let middleware = middleware.with_public_path(None, moosicbox_qobuz::sign_in::CALLBACK_PATH);
    // The tray opens these in a browser. They only describe the API
    #[cfg(feature = "openapi")]
    let middleware = middleware.with_public_prefix("/openapi/");
    middleware
}

#[cfg(all(test, feature = "sqlite-sqlx", not(feature = "simulator")))]
mod tests {
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::Arc,
        time::Duration,
    };

    use actix_web::{
        App, HttpResponse, HttpServer,
        dev::Service as _,
        http::StatusCode,
        introspection::IntrospectionTree,
        test::{self, TestRequest},
        web,
    };
    use futures_util::{SinkExt as _, StreamExt as _};
    use switchy_database::{Database, config::ConfigDatabase};
    use tokio_tungstenite::tungstenite::{Message, protocol::frame::coding::CloseCode};

    use super::*;

    /// Who may use a route: the least rights, or `None` for everyone, without signing in.
    type Level = Option<DeviceRights>;

    /// Every route of a server with all features, and who may use it: `public`, `listen`,
    /// `player` or `full`. With a `?`, not every build has it.
    const TABLE: &str = r"
        GET    /audio-output/audio-outputs                     listen
        GET    /audio-pipeline/sessions                        listen
        GET    /audio-pipeline/sessions/{id}                   listen
        GET    /audio-pipeline/sessions/{id}/ws                listen
        DELETE /audio-zone                                     full
        GET    /audio-zone                                     listen
        PATCH  /audio-zone                                     full
        POST   /audio-zone                                     full
        GET    /audio-zone/with-session                        listen
        POST   /auth/device/code                               public
        GET    /auth/devices                                   full
        POST   /auth/devices/pending/{user_code}/approve       full
        POST   /auth/devices/pending/{user_code}/deny          full
        DELETE /auth/devices/{id}                              full
        PATCH  /auth/devices/{id}                              full
        GET    /auth/magic-token                               public
        POST   /auth/magic-token                               full
        POST   /auth/media-urls                                player
        GET    /auth/rights                                    listen
        GET    /auth/settings                                  listen
        POST   /auth/settings                                  full
        POST   /auth/token                                     public
        DELETE /backup/backups                                 full
        GET    /backup/backups                                 full
        POST   /backup/backups                                 full
        POST   /backup/restore                                 full
        GET    /backup/verify                                  full
        DELETE /config/profiles                                full
        GET    /config/profiles                                listen
        POST   /config/profiles                                full
        PUT    /direct-connection/device-key                   listen?
        POST   /downloader/cancel-download                     full
        POST   /downloader/delete-download                     full
        POST   /downloader/download                            full
        DELETE /downloader/download-history                    full
        DELETE /downloader/download-locations                  full
        GET    /downloader/download-locations                  full
        POST   /downloader/download-locations                  full
        GET    /downloader/download-tasks                      full
        POST   /downloader/retry-download                      full
        GET    /downloader/settings                            full
        POST   /downloader/settings                            full
        GET    /favicon.ico                                    public
        HEAD   /favicon.ico                                    public
        GET    /files/account/{size}                           full
        HEAD   /files/account/{size}                           full
        GET    /files/albums/{albumId}/source                  listen
        HEAD   /files/albums/{albumId}/source                  listen
        GET    /files/albums/{albumId}/{size}                  listen
        HEAD   /files/albums/{albumId}/{size}                  listen
        GET    /files/artists/{artistId}/source                listen
        HEAD   /files/artists/{artistId}/source                listen
        GET    /files/artists/{artistId}/{size}                listen
        HEAD   /files/artists/{artistId}/{size}                listen
        GET    /files/channel-banners/{channelId}/{size}       listen
        HEAD   /files/channel-banners/{channelId}/{size}       listen
        GET    /files/channels/{channelId}/{size}              listen
        HEAD   /files/channels/{channelId}/{size}              listen
        GET    /files/media                                    listen
        HEAD   /files/media                                    listen
        GET    /files/media/dash/manifest.mpd                  listen?
        HEAD   /files/media/dash/manifest.mpd                  listen?
        GET    /files/media/hls/master.m3u8                    listen?
        HEAD   /files/media/hls/master.m3u8                    listen?
        GET    /files/media/hls/media.m3u8                     listen?
        HEAD   /files/media/hls/media.m3u8                     listen?
        GET    /files/media/{protocol:hls|dash}/init.mp4       listen?
        HEAD   /files/media/{protocol:hls|dash}/init.mp4       listen?
        GET    /files/media/{protocol:hls|dash}/{number:\d+}.m4s listen?
        HEAD   /files/media/{protocol:hls|dash}/{number:\d+}.m4s listen?
        GET    /files/media/info                               listen
        POST   /files/media/prefetch                           player
        GET    /files/media/visualization                      listen
        GET    /files/media/visualization/stream               listen
        GET    /files/medias/info                              listen
        GET    /files/medias/url                               listen
        GET    /files/silence                                  listen
        HEAD   /files/silence                                  listen
        GET    /files/video-playlists/{playlistId}/{size}      listen
        HEAD   /files/video-playlists/{playlistId}/{size}      listen
        GET    /files/videos/{videoId}/{size}                  listen
        HEAD   /files/videos/{videoId}/{size}                  listen
        GET    /health                                         public
        GET    /library/albums                                 listen
        GET    /library/albums/tracks                          listen
        GET    /library/artists                                listen
        GET    /library/artists/albums                         listen
        DELETE /library/contents                               full
        DELETE /library/excluded-files                         full
        GET    /library/excluded-files                         full
        DELETE /library/favorites/albums                       full
        GET    /library/favorites/albums                       listen
        POST   /library/favorites/albums                       full
        DELETE /library/favorites/artists                      full
        GET    /library/favorites/artists                      listen
        POST   /library/favorites/artists                      full
        DELETE /library/favorites/channels                     full
        POST   /library/favorites/channels                     full
        DELETE /library/favorites/tracks                       full
        GET    /library/favorites/tracks                       listen
        POST   /library/favorites/tracks                       full
        DELETE /library/favorites/video-playlists              full
        POST   /library/favorites/video-playlists              full
        DELETE /library/favorites/videos                       full
        POST   /library/favorites/videos                       full
        DELETE /library/hidden                                 full
        GET    /library/hidden                                 full
        POST   /library/hidden                                 full
        DELETE /library/items                                  full
        GET    /library/items/removal                          full
        POST   /library/reindex                                full
        GET    /library/search                                 listen
        GET    /library/track/url                              listen
        GET    /library/tracks                                 listen
        GET    /media-api                                      listen
        DELETE /media-api/auth                                 full
        POST   /media-api/auth                                 full
        GET    /media-api/search                               listen
        POST   /media-api/settings                             full
        DELETE /menu/album                                     full
        GET    /menu/album                                     listen
        POST   /menu/album                                     full
        POST   /menu/album/re-favorite                         full
        GET    /menu/album/tracks                              listen
        GET    /menu/album/versions                            listen
        GET    /menu/albums                                    listen
        GET    /menu/artist                                    listen
        GET    /menu/artist/albums                             listen
        GET    /menu/artists                                   listen
        GET    /menu/tracks                                    listen
        GET    /metrics                                        full
        GET    /music-api/lyrics                               listen
        GET    /music-api/new-releases                         listen
        POST   /music-api/scan                                 full
        POST   /music-api/scan-origins                         full
        GET    /openapi/api-docs/openapi.json                  public
        GET    /openapi/rapidoc                                public
        GET    /openapi/redoc                                  public
        GET    /openapi/scalar                                 public
        GET    /openapi/swagger-ui/{_:.*}                      public
        POST   /player/next-track                              player
        POST   /player/pause                                   player
        POST   /player/play/album                              player
        POST   /player/play/media                              player
        POST   /player/previous-track                          player
        POST   /player/resume                                  player
        POST   /player/seek                                    player
        GET    /player/signal-path                             listen
        GET    /player/status                                  listen
        POST   /player/stop                                    player
        POST   /player/update-playback                         player
        DELETE /playlist/liked-items                           player
        GET    /playlist/liked-items                           listen
        POST   /playlist/liked-items                           player
        DELETE /playlist/playlist                              player
        GET    /playlist/playlist                              listen
        PATCH  /playlist/playlist                              player
        DELETE /playlist/playlist-items                        player
        GET    /playlist/playlist-items                        listen
        POST   /playlist/playlist-items                        player
        POST   /playlist/playlist-items/move                   player
        GET    /playlist/playlists                             listen
        POST   /playlist/playlists                             player
        GET    /qobuz/albums                                   listen
        GET    /qobuz/albums/tracks                            listen
        GET    /qobuz/artists                                  listen
        GET    /qobuz/artists/albums                           listen
        POST   /qobuz/auth/login                               full
        GET    /qobuz/auth/oauth-callback                      public
        GET    /qobuz/favorites/albums                         listen
        GET    /qobuz/favorites/artists                        listen
        GET    /qobuz/favorites/tracks                         listen
        GET    /qobuz/search                                   listen
        GET    /qobuz/track/url                                listen
        GET    /qobuz/tracks                                   listen
        GET    /scan/issues                                    full
        POST   /scan/run-scan                                  full
        POST   /scan/run-scan-path                             full
        DELETE /scan/scan-origins                              full
        GET    /scan/scan-origins                              full
        POST   /scan/scan-origins                              full
        GET    /scan/scan-path-estimate                        full
        GET    /scan/scan-path-removal                         full
        DELETE /scan/scan-paths                                full
        GET    /scan/scan-paths                                full
        POST   /scan/scan-paths                                full
        GET    /scan/settings                                  full
        POST   /scan/settings                                  full
        POST   /scan/start-scan                                full
        GET    /search/global-search                           listen
        GET    /search/raw-global-search                       listen
        DELETE /session/connection                             full
        GET    /session/play-history                           listen
        POST   /session/register-connection                    player
        POST   /session/register-players                       player
        DELETE /session/schedules                              player
        GET    /session/schedules                              listen
        POST   /session/schedules                              player
        GET    /session/session                                listen
        GET    /session/session-audio-zone                     listen
        GET    /session/session-playing                        listen
        GET    /session/session-playlist                       listen
        GET    /session/session-playlist-items                 listen
        GET    /session/sessions                               listen
        GET    /tidal/albums                                   listen
        GET    /tidal/albums/tracks                            listen
        GET    /tidal/artists                                  listen
        GET    /tidal/artists/albums                           listen
        POST   /tidal/auth/device-authorization                full
        POST   /tidal/auth/device-authorization/token          full
        DELETE /tidal/favorites/albums                         full
        GET    /tidal/favorites/albums                         listen
        POST   /tidal/favorites/albums                         full
        DELETE /tidal/favorites/artists                        full
        GET    /tidal/favorites/artists                        listen
        POST   /tidal/favorites/artists                        full
        DELETE /tidal/favorites/tracks                         full
        GET    /tidal/favorites/tracks                         listen
        POST   /tidal/favorites/tracks                         full
        GET    /tidal/search                                   listen
        GET    /tidal/track/playback-info                      listen
        GET    /tidal/track/url                                listen
        GET    /tidal/tracks                                   listen
        POST   /tunnel/disable                                 full
        POST   /tunnel/enable                                  full
        POST   /tunnel/server-url                              full
        GET    /tunnel/status                                  full
        GET    /upnp/media-info                                listen
        POST   /upnp/pause                                     player
        POST   /upnp/play                                      player
        GET    /upnp/position-info                             listen
        GET    /upnp/scan-devices                              full
        POST   /upnp/seek                                      player
        POST   /upnp/subscribe                                 full
        GET    /upnp/transport-info                            listen
        GET    /upnp/volume                                    listen
        POST   /upnp/volume                                    player
        DELETE /video-api/channel                              full
        GET    /video-api/channel                              listen
        POST   /video-api/channel                              full
        GET    /video-api/channel/about                        listen
        GET    /video-api/channel/playlists                    listen
        GET    /video-api/channel/search                       listen
        GET    /video-api/channel/shelves                      listen
        GET    /video-api/channel/sorts                        listen
        GET    /video-api/channel/tab                          listen
        GET    /video-api/channel/tabs                         listen
        GET    /video-api/channel/videos                       listen
        GET    /video-api/channels                             listen
        DELETE /video-api/playlist                             full
        GET    /video-api/playlist                             listen
        POST   /video-api/playlist                             full
        GET    /video-api/playlist/videos                      listen
        GET    /video-api/playlists                            listen
        DELETE /video-api/video                                full
        GET    /video-api/video                                listen
        POST   /video-api/video                                full
        GET    /video-api/video/page                           listen
        GET    /video-api/video/stream-format                  listen
        GET    /video-api/videos                               listen
        GET    /ws                                             listen
        DELETE /youtube/auth                                   full
        GET    /youtube/auth                                   full
        PUT    /youtube/auth/browser-cookies                   full
        POST   /youtube/auth/cookies                           full
        GET    /youtube/auth/detected-browsers                 full
        POST   /youtube/auth/device                            full
        PUT    /youtube/auth/mode                              full
        PUT    /youtube/auth/po-token                          full
        POST   /youtube/auth/use-browser                       full
        DELETE /youtube/provisioning                           full
        GET    /youtube/provisioning                           full
        PUT    /youtube/provisioning                           full
        POST   /youtube/provisioning/update                    full
        GET    /youtube/status                                 full
        GET    /youtube/sync                                   full
        POST   /youtube/sync                                   full
    ";

    /// The rows of [`TABLE`] by method and route: who may use it, and whether every build has
    /// it.
    fn table() -> BTreeMap<(&'static str, &'static str), (Level, bool)> {
        TABLE
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let mut columns = line.split_whitespace();
                let mut next = || columns.next().unwrap();
                let route = (next(), next());
                let level = next();
                let everywhere = !level.ends_with('?');
                let level = match level.trim_end_matches('?') {
                    "public" => None,
                    "listen" => Some(DeviceRights::ListenOnly),
                    "player" => Some(DeviceRights::Player),
                    "full" => Some(DeviceRights::Full),
                    other => panic!("{other} is no level"),
                };
                (route, (level, everywhere))
            })
            .collect()
    }

    fn all_routes(config: &mut web::ServiceConfig) {
        crate::routes(
            config,
            #[cfg(feature = "openapi")]
            &crate::api::openapi::init(),
        );
    }

    async fn config_db() -> ConfigDatabase {
        let database = switchy_database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        moosicbox_schema::migrate_config(&*database).await.unwrap();
        Arc::new(database as Box<dyn Database>).into()
    }

    /// Sign-in that's required, with an access token for each of the rights, in their order.
    async fn sign_in(db: ConfigDatabase) -> (DeviceAuth, Vec<(DeviceRights, String, String)>) {
        let auth = DeviceAuth::init(db, None, false).await.unwrap();
        auth.set_require_sign_in(true).await.unwrap();
        // The one that manages the others
        auth.sign_in("Owner").await.unwrap();
        let mut devices = vec![];
        for rights in DeviceRights::ALL {
            let tokens = auth.sign_in(rights.as_str()).await.unwrap();
            let id = tokens.device_id;
            assert!(auth.set_device_rights(&id, rights).await.unwrap());
            devices.push((rights, id, tokens.access_token));
        }
        (auth, devices)
    }

    /// Every method and route that this build has.
    #[allow(clippy::future_not_send)]
    async fn registered() -> BTreeSet<(String, String)> {
        let app = test::init_service(App::new().configure(all_routes)).await;
        let request = TestRequest::get().uri("/health").to_request();
        let response = test::call_service(&app, request).await;
        let tree = response
            .request()
            .app_data::<web::Data<IntrospectionTree>>()
            .unwrap();
        let report: serde_json::Value = serde_json::from_str(&tree.report_as_json()).unwrap();
        let mut routes = BTreeSet::new();
        for item in report.as_array().unwrap() {
            if item["resource_type"] == "scope" {
                continue;
            }
            let path = item["full_path"].as_str().unwrap();
            let methods = item["methods"].as_array().unwrap();
            assert!(!methods.is_empty(), "{path} takes any method");
            for method in methods {
                routes.insert((method.as_str().unwrap().to_string(), path.to_string()));
            }
        }
        routes
    }

    /// A path that `route` matches.
    fn example(route: &str) -> String {
        route
            .split('/')
            .map(|part| {
                let Some((before, rest)) = part.split_once('{') else {
                    return part.to_string();
                };
                let (name, after) = rest.split_once('}').unwrap();
                let value = if name.ends_with("hls|dash") {
                    "hls"
                } else {
                    "1"
                };
                format!("{before}{value}{after}")
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    #[test_log::test(actix_web::test)]
    async fn every_route_is_in_the_table() {
        let registered = registered().await;
        let routes = registered
            .iter()
            .map(|(method, route)| (method.as_str(), route.as_str()))
            .collect::<BTreeSet<_>>();

        let table = table();
        let known = table.keys().copied().collect::<BTreeSet<_>>();
        let new = routes.difference(&known).collect::<Vec<_>>();
        assert!(
            new.is_empty(),
            "Decide who may use these, and add them to the table: {new:?}"
        );
        if cfg!(all(
            feature = "all-apis",
            feature = "all-sources",
            feature = "openapi",
            feature = "telemetry",
            feature = "tunnel"
        )) {
            let gone = table
                .iter()
                .filter(|(route, (_, everywhere))| *everywhere && !routes.contains(*route))
                .collect::<Vec<_>>();
            assert!(gone.is_empty(), "Remove these from the table: {gone:?}");
        }
        // Whatever else is let through would be for nothing, or a typo
        for route in LISTEN_ONLY {
            assert!(known.contains(&("GET", *route)), "{route}");
        }
        for (method, route) in PLAYER {
            assert!(known.contains(&(method.as_str(), *route)), "{route}");
        }
    }

    #[test_log::test(actix_web::test)]
    async fn each_route_takes_who_the_table_says() {
        let (auth, devices) = sign_in(config_db().await).await;
        let app = test::init_service(
            App::new()
                .configure(all_routes)
                // In place of the routes, which would do something
                .wrap_fn(|request, _| async {
                    Ok(request.into_response(HttpResponse::Ok().finish()))
                })
                .wrap(middleware(auth.clone())),
        )
        .await;
        let status = async |method: &str, path: &str, token: Option<&str>| {
            let mut request = TestRequest::default()
                .method(method.parse().unwrap())
                .uri(path);
            if let Some(token) = token {
                request = request.insert_header(("authorization", format!("Bearer {token}")));
            }
            match app.call(request.to_request()).await {
                Ok(response) => response.status(),
                Err(e) => e.as_response_error().status_code(),
            }
        };

        let registered = registered().await;
        for ((method, route), (level, _)) in table() {
            if !registered.contains(&(method.to_string(), route.to_string())) {
                continue;
            }
            let path = example(route);

            let expected = level.map_or(StatusCode::OK, |_| StatusCode::UNAUTHORIZED);
            assert_eq!(
                status(method, &path, None).await,
                expected,
                "{method} {route}"
            );
            for (rights, _, token) in &devices {
                let expected = if level.is_none_or(|level| *rights >= level) {
                    StatusCode::OK
                } else {
                    StatusCode::FORBIDDEN
                };
                assert_eq!(
                    status(method, &path, Some(token)).await,
                    expected,
                    "{method} {route} with {rights:?}"
                );
            }
        }

        // What isn't a route isn't open either
        for (rights, _, token) in &devices {
            let expected = if *rights == DeviceRights::Full {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            };
            let status = status("GET", "/library/new", Some(token)).await;
            assert_eq!(status, expected, "{rights:?}");
        }

        // Without sign-in, everyone may use everything
        auth.set_require_sign_in(false).await.unwrap();
        for (method, route) in [("POST", "/player/play/album"), ("POST", "/scan/start-scan")] {
            assert_eq!(status(method, route, None).await, StatusCode::OK);
            for (_, _, token) in &devices {
                assert_eq!(status(method, route, Some(token)).await, StatusCode::OK);
            }
        }
    }

    /// The status of the answer to a request without a body.
    #[cfg(feature = "direct-connections")]
    async fn status_over(
        connection: &mut tokio::net::TcpStream,
        method: &str,
        path: &str,
        token: &str,
    ) -> StatusCode {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let request = format!(
            "{method} {path} HTTP/1.1\r\nhost: moosicbox\r\nauthorization: Bearer {token}\r\n\
             content-length: 0\r\n\r\n"
        );
        connection.write_all(request.as_bytes()).await.unwrap();
        let mut head = vec![];
        while !head.ends_with(b"\r\n\r\n") {
            head.push(connection.read_u8().await.unwrap());
        }
        let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .map_or(0, |length| length.parse().unwrap());
        // The answer to a `HEAD` request has none
        if method != "HEAD" {
            connection.read_exact(&mut vec![0; length]).await.unwrap();
        }
        head.split(' ').nth(1).unwrap().parse().unwrap()
    }

    #[cfg(feature = "direct-connections")]
    #[test_log::test(actix_web::test)]
    async fn a_direct_connection_gives_no_other_rights_than_the_network() {
        let db = config_db().await;
        let (auth, devices) = sign_in(db.clone()).await;
        let app = {
            let auth = auth.clone();
            move || {
                App::new()
                    .configure(all_routes)
                    // In place of the routes, which would do something
                    .wrap_fn(|request, _| async {
                        Ok(request.into_response(HttpResponse::Ok().finish()))
                    })
                    .wrap(middleware(auth.clone()))
            }
        };
        let network = HttpServer::new(app.clone())
            .workers(1)
            .bind("127.0.0.1:0")
            .unwrap();
        let network_address = network.addrs()[0].to_string();
        actix_web::rt::spawn(network.run());
        let server = crate::direct::network_tests::Server::start(db, &auth, app).await;

        let registered = registered().await;
        for (rights, id, token) in &devices {
            let (_device, connection) = server.connect(id).await;
            let url = connection.url();
            let direct_address = url.strip_prefix("http://").unwrap();
            let mut ways = vec![];
            for address in [network_address.as_str(), direct_address] {
                let way = tokio::net::TcpStream::connect(address).await.unwrap();
                way.set_nodelay(true).unwrap();
                ways.push((address, way));
            }
            for ((method, route), (level, _)) in table() {
                if !registered.contains(&(method.to_string(), route.to_string())) {
                    continue;
                }
                let path = example(route);
                let expected = if level.is_none_or(|level| *rights >= level) {
                    StatusCode::OK
                } else {
                    StatusCode::FORBIDDEN
                };
                for (address, way) in &mut ways {
                    assert_eq!(
                        status_over(way, method, &path, token).await,
                        expected,
                        "{method} {route} with {rights:?} at {address}, directly at \
                         {direct_address}"
                    );
                }
            }
        }
        server.stop().await;
    }

    /// The types of the messages up to the answer to a `GET_CONNECTION_ID`, and why the
    /// server hung up if it did.
    async fn told(
        client: &mut (
                 impl futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
                 + Unpin
             ),
    ) -> (Vec<serde_json::Value>, Option<CloseCode>) {
        let mut told = vec![];
        let end = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(Ok(message)) = client.next().await {
                match message {
                    Message::Close(reason) => return reason.map(|x| x.code),
                    Message::Text(text) => {
                        let message: serde_json::Value = serde_json::from_str(&text).unwrap();
                        let done = message["type"] == "CONNECTION_ID";
                        told.push(message);
                        if done {
                            return None;
                        }
                    }
                    _ => {}
                }
            }
            None
        })
        .await
        .expect("timed out");
        (told, end)
    }

    #[test_log::test(actix_web::test)]
    async fn an_open_websocket_has_the_current_rights_of_its_device() {
        let db = config_db().await;
        let (auth, devices) = sign_in(db.clone()).await;
        moosicbox_profiles::PROFILES.add("test".to_string());
        let (ws_server, handle) = crate::ws::server::WsServer::new(db.clone());
        actix_web::rt::spawn(ws_server.run());
        crate::WS_SERVER_HANDLE.write().await.replace(handle);
        let app = {
            let auth = auth.clone();
            move || {
                App::new()
                    .app_data(web::Data::new(auth.clone()))
                    .service(crate::api::websocket)
                    .wrap(middleware(auth.clone()))
            }
        };
        let server = HttpServer::new(app.clone())
            .workers(1)
            .bind("127.0.0.1:0")
            .unwrap();
        let address = server.addrs()[0];
        actix_web::rt::spawn(server.run());
        let connect = async |token: &str| {
            let url = format!("ws://{address}/ws?moosicboxProfile=test&authorization={token}");
            tokio_tungstenite::connect_async(url).await
        };
        let ask = Message::text(r#"{"type":"GET_CONNECTION_ID"}"#);
        let create_zone =
            Message::text(r#"{"type":"CREATE_AUDIO_ZONE","payload":{"name":"Kitchen"}}"#);
        let seek = Message::text(
            r#"{"type":"SET_SEEK","payload":{"sessionId":1,"profile":"test","seek":1,
                "playbackTarget":{"type":"AUDIO_ZONE","audioZoneId":1}}}"#,
        );

        assert!(connect("nobody").await.is_err());

        let mut clients = vec![];
        for (rights, id, token) in &devices {
            let (mut client, _) = connect(token).await.unwrap();
            for (message, required) in [
                (&seek, DeviceRights::Player),
                (&create_zone, DeviceRights::Full),
            ] {
                client.send(message.clone()).await.unwrap();
                client.send(ask.clone()).await.unwrap();
                let (told, end) = told(&mut client).await;
                assert_eq!(end, None);
                let refused = told.iter().find(|x| x["type"] == "REFUSED");
                assert_eq!(
                    refused.is_some(),
                    *rights < required,
                    "{rights:?}: {told:?}"
                );
                if let Some(refused) = refused {
                    let type_ =
                        serde_json::from_str::<serde_json::Value>(message.to_text().unwrap())
                            .unwrap()["type"]
                            .clone();
                    assert_eq!(refused["payload"]["messageType"], type_);
                    assert_eq!(refused["payload"]["message"], rights.refusal());
                }
            }
            clients.push((*rights, id, token, client));
        }

        // Other rights end the connection, and count for the next one
        let (_, id, token, mut client) = clients.remove(0);
        assert!(
            auth.set_device_rights(id, DeviceRights::Player)
                .await
                .unwrap()
        );
        assert_eq!(told(&mut client).await.1, Some(CloseCode::Policy));
        let (mut client, _) = connect(token).await.unwrap();
        client.send(seek.clone()).await.unwrap();
        client.send(ask.clone()).await.unwrap();
        let (messages, _) = told(&mut client).await;
        assert!(
            messages.iter().all(|x| x["type"] != "REFUSED"),
            "{messages:?}"
        );

        // So does signing out, for good
        let (_, id, token, mut client) = clients.remove(0);
        assert!(auth.revoke_device(id).await.unwrap());
        assert_eq!(told(&mut client).await.1, Some(CloseCode::Policy));
        assert!(connect(token).await.is_err());

        // The others go on
        let (_, _, _, mut client) = clients.remove(0);
        client.send(ask.clone()).await.unwrap();
        assert_eq!(told(&mut client).await.1, None);

        // All of this holds over a direct connection too
        #[cfg(feature = "direct-connections")]
        {
            let server = crate::direct::network_tests::Server::start(db, &auth, app).await;
            let tokens = auth.sign_in("Display").await.unwrap();
            let id = tokens.device_id.as_str();
            let set = async |rights| auth.set_device_rights(id, rights).await.unwrap();
            assert!(set(DeviceRights::ListenOnly).await);
            let (_device, connection) = server.connect(id).await;
            let url = format!(
                "{}/ws?moosicboxProfile=test&authorization={}",
                connection.url().replacen("http", "ws", 1),
                tokens.access_token
            );

            let (mut client, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
            client.send(seek.clone()).await.unwrap();
            client.send(ask.clone()).await.unwrap();
            let (messages, end) = told(&mut client).await;
            assert_eq!(end, None);
            assert!(
                messages.iter().any(|x| x["type"] == "REFUSED"),
                "{messages:?}"
            );
            assert!(set(DeviceRights::Player).await);
            assert_eq!(told(&mut client).await.1, Some(CloseCode::Policy));
            server.stop().await;
        }
    }
}
