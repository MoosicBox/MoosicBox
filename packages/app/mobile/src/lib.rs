//! `MoosicBox` on Android and iOS, shown with `HyperChad`'s native toolkits.
//!
//! The app is the same `HyperChad` app the desktop and Tauri builds run
//! (`moosicbox_app_native`): its routes, actions and player run here, in the
//! app's own process, and the platform's views show its pages. With the
//! `bundled` feature (the default) the `MoosicBox` server runs in the app too,
//! as the server it uses until another is selected.
//!
//! Built for Android, the library exports the app to the Android toolkits
//! (`hyperchad_renderer_android::export_app!`), or with the `flutter` feature
//! to Flutter; built for iOS, to the iOS toolkits and Flutter
//! (`hyperchad_renderer_ios::export_app!`). `hyperchad-app` builds the apps
//! around it (see the `[package.metadata.hyperchad.app]` in its manifest).

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

mod media;

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, OnceLock},
};

use hyperchad::{actions::logic::Value, color::Color, router::Router};
use hyperchad_renderer_native::session::{AppConfig, AppRoutes, Session};
use hyperchad_transformer::layout::font::FontMetrics;
use moosicbox_app_native::{DEFAULT_PROFILE, RENDERER, STATE, STATE_LOCK};
use moosicbox_app_native_ui::Action;

/// The async runtime the app's tasks (actions, the player, the bundled server)
/// run on, for as long as the process lives.
static RUNTIME: OnceLock<switchy::unsync::runtime::Runtime> = OnceLock::new();

/// The bundled server, for as long as the process lives.
#[cfg(feature = "bundled")]
static SERVER: OnceLock<moosicbox_app_native_bundled::service::Handle> = OnceLock::new();

pub(crate) fn runtime() -> &'static switchy::unsync::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        switchy::unsync::runtime::Builder::new()
            .max_blocking_threads(64)
            .build()
            .expect("the app's async runtime")
    })
}

/// Starts the app in `data_dir` (the app's private storage) and describes it to
/// the platform host.
///
/// # Panics
///
/// * If the app's state can't be read or the bundled server can't start
#[must_use]
pub fn app(data_dir: &Path) -> AppConfig {
    // The library, settings, downloads and caches live where the Tauri app keeps
    // them, so this app installed over it keeps them: on Android the app's data
    // directory (above `files`, where `data_dir` points), on iOS its
    // identifier's folder in Application Support.
    moosicbox_config::set_root_dir(root_dir(data_dir));

    let runtime = runtime();
    let state = moosicbox_app_state::AppState::new();
    // The phone's media notification and lock screen follow playback.
    let state = media::with_listeners(state);
    let state = runtime
        .block_on(moosicbox_app_native::init_app_state(state))
        .expect("the app's state");
    moosicbox_assert::assert_or_panic!(STATE_LOCK.set(state).is_ok(), "Already set STATE");
    if let Err(e) = runtime.block_on(moosicbox_app_native::note_connection_starting(
        &STATE,
        cfg!(feature = "bundled"),
    )) {
        log::warn!("Failed to read the selected server: {e:?}");
    }

    let router: Router = moosicbox_app_native::init();

    #[cfg(feature = "bundled")]
    start_bundled_server(runtime);

    AppConfig {
        routes: AppRoutes::Bundled(router),
        initial_route: "/".to_owned(),
        background: Some(Color::from_hex("#181a1b")),
        live: None,
        responsive_triggers: moosicbox_app_native::responsive_triggers()
            .into_iter()
            .map(|(name, trigger)| (name.to_owned(), trigger))
            .collect::<BTreeMap<_, _>>(),
    }
}

/// Where the Tauri app (`com.moosicbox`) keeps its data, from `data_dir`, the
/// directory the platform host gives the app: Android's `filesDir`, iOS's
/// Application Support.
fn root_dir(data_dir: &Path) -> std::path::PathBuf {
    if cfg!(target_os = "android") {
        data_dir
            .parent()
            .map_or_else(|| data_dir.to_path_buf(), Path::to_path_buf)
    } else if cfg!(target_os = "ios") {
        data_dir.join("com.moosicbox")
    } else {
        data_dir.to_path_buf()
    }
}

/// Starts the bundled server and makes it the server the app can connect to.
#[cfg(feature = "bundled")]
fn start_bundled_server(runtime: &switchy::unsync::runtime::Runtime) {
    use moosicbox_app_native_bundled::service::Commander as _;

    let context = moosicbox_app_native_bundled::Context::new(&runtime.handle())
        .expect("the bundled server's context");
    let server_task = context.server_task();
    let server = moosicbox_app_native_bundled::service::Service::new(context);
    let handle = server.handle();
    let (sender, ready) = switchy::unsync::sync::oneshot::channel();
    // The service runs as long as the process; its join handle isn't needed.
    drop(server.start_on(&runtime.handle()));
    handle
        .send_command(moosicbox_app_native_bundled::Command::WaitForStartup { sender })
        .expect("the bundled server");
    let ready = runtime
        .block_on(ready)
        .expect("the bundled server's startup")
        .expect("the bundled server started");
    log::debug!("bundled server started at {}", ready.endpoint);
    STATE.set_built_in_endpoint(ready.endpoint);
    let _ = SERVER.set(handle);

    runtime.spawn(async move {
        let result = server_task.wait().await;
        if !server_task.abort_requested() {
            let message = result.map_or_else(
                |error| format!("Bundled server terminated: {error}"),
                |()| "Bundled server terminated unexpectedly".to_owned(),
            );
            log::error!("{message}");
            STATE.fail_built_in_connection(message).await;
        }
    });
}

/// Sets the session up before its first frame: the app's styles and UI states,
/// its renderer for what it pushes (playback, queue, downloads) and its action
/// handler, then connects to the selected server.
///
/// # Panics
///
/// * If the app was set up already
pub fn setup<M: FontMetrics>(session: &mut Session<M>) {
    let runtime = runtime();
    session.set_element_defaults(moosicbox_app_native::element_defaults());
    // The app's icons and images, built into it.
    session.set_asset_source(Arc::new(|path| {
        moosicbox_app_native_image::Asset::get(path).map(|file| file.data.into_owned())
    }));
    match runtime.block_on(moosicbox_app_native::initial_ui_states(&STATE)) {
        Ok(states) => {
            for (key, value) in states {
                session.set_initial_ui_state(key, value);
            }
        }
        Err(e) => log::warn!("Failed to read the navigation settings: {e:?}"),
    }
    moosicbox_assert::assert_or_panic!(
        RENDERER.set(Box::new(session.renderer())).is_ok(),
        "Already set RENDERER"
    );

    let (actions, received) = flume::unbounded::<(Action, Option<Value>)>();
    runtime.spawn(async move {
        while let Ok((action, value)) = received.recv_async().await {
            // One failed action mustn't stop the ones after it.
            if let Err(e) = moosicbox_app_native::actions::handle_action(action, value).await {
                log::error!("Failed to handle action: {e:?}");
            }
        }
    });
    session.set_action_handler(Arc::new(move |name, value| {
        Action::try_from(name).is_ok_and(|action| actions.send((action, value.cloned())).is_ok())
    }));

    runtime.spawn(async move {
        if let Err(e) = STATE.activate_persisted_connection(DEFAULT_PROFILE).await {
            log::error!("Failed to connect to the selected server: {e:?}");
        }
    });
}

#[cfg(all(target_os = "android", not(feature = "flutter")))]
hyperchad_renderer_android::export_app!(
    |environment: &hyperchad_renderer_android::AppEnvironment| app(&environment.data_dir),
    setup
);

// Flutter on Android: the C interface, as on iOS. The Android host still
// brings the HTTPS verification `remote` sets up.
#[cfg(all(target_os = "android", feature = "flutter"))]
use hyperchad_renderer_android as _;
// Flutter on Android: the C interface, as on iOS.
#[cfg(all(target_os = "android", feature = "flutter"))]
hyperchad_renderer_native::export_ffi_app!(
    |environment: &hyperchad_renderer_native::ffi::AppEnvironment| app(&environment.data_dir),
    setup
);

#[cfg(target_os = "ios")]
hyperchad_renderer_ios::export_app!(
    |environment: &hyperchad_renderer_ios::AppEnvironment| app(&environment.data_dir),
    setup
);
