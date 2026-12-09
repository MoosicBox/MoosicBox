//! Main entry point for the `MoosicBox` native desktop application.
//!
//! This executable initializes the application runtime, logging, router, and UI framework.
//! It handles platform-specific configurations and manages the application lifecycle from
//! startup through shutdown.
//!
//! # Features
//!
//! * **Runtime initialization** - Configures async runtime with configurable thread pool
//! * **Logging** - Initializes file and console logging with optional console subscriber for tokio
//! * **UI frameworks** - Supports multiple rendering backends (HTML, FLTK, egui)
//! * **Bundled mode** - Optional embedded server for standalone operation
//! * **Visualization** - Real-time audio waveform display (with `_canvas` feature)
//!
//! # Platform Support
//!
//! * **Windows** - Hides console window in release builds (unless `windows-console` feature is enabled)
//! * **Android** - Logging configured without file output
//! * **Desktop** - Full feature set with file logging

// hide console window on Windows in release
#![cfg_attr(
    all(not(debug_assertions), not(feature = "windows-console")),
    windows_subsystem = "windows"
)]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::sync::Arc;

use flume::SendError;
use hyperchad::{actions::logic::Value, app::AppBuilder, renderer::Color};
use moosicbox_app_native::{
    DEFAULT_PROFILE, RENDERER, STATE, STATE_LOCK, actions::handle_action, init_app_state,
};
use moosicbox_app_native_ui::Action;
use switchy_env::{var_parse_opt, var_parse_or};

#[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Resolve the application data root before any lazy state or logging initialization.
    // This also permits native UI tests to run without reading the user's connections.
    if let Some(root) = std::env::var_os("MOOSICBOX_CONFIG_DIR") {
        let root = std::path::PathBuf::from(root);
        if !root.is_absolute() {
            return Err("MOOSICBOX_CONFIG_DIR must be an absolute path".into());
        }
        // Config files are read from the same place, so nothing of the user's is read
        moosicbox_config::file::set_config_home_dir(root.clone());
        moosicbox_config::set_root_dir(root);
    }

    // A broken config file doesn't stop the app; it's reported once logging is up
    let (file_config, file_config_error) =
        match moosicbox_config::file::load_global_config(moosicbox_config::AppType::App) {
            Ok(config) => (config, None),
            Err(e) => (moosicbox_config::file::GlobalConfig::default(), Some(e)),
        };

    let _log_handle = if cfg!(feature = "profiling-tracing") {
        // no global tracing defined here
        None
    } else {
        #[allow(unused_mut)]
        let mut layers = vec![];

        #[cfg(feature = "console-subscriber")]
        if let Some(layer) = moosicbox_logging::console_subscriber_layer() {
            layers.push(Box::new(layer) as moosicbox_log_runtime::DynLayer);
        }

        #[cfg(target_os = "android")]
        let filename = None;
        #[cfg(not(target_os = "android"))]
        let filename = Some("moosicbox_app_native.log");

        let paths =
            moosicbox_log_runtime::resolve_paths(&moosicbox_log_runtime::LogRuntimePathsConfig {
                app_name: "moosicbox",
                state_dir_env: "MOOSICBOX_STATE_DIR",
                log_dir_env: "MOOSICBOX_LOG_DIR",
            });
        let mut log_config = moosicbox_log_runtime::init::InitConfig::new(&paths);
        log_config.source_mode = moosicbox_log_runtime::init::SourceMode::Both;
        log_config.default_env_filter = file_config
            .logging
            .as_ref()
            .and_then(moosicbox_config::file::LoggingConfig::filter_directives);
        if let Some(filename) = filename {
            log_config.sinks.file = Some(moosicbox_log_runtime::init::FileSinkConfig {
                mode: moosicbox_log_runtime::init::FileMode::Exact(filename),
            });
        }
        // The terminal renderer exclusively owns stdout/stderr while in raw mode.
        log_config.sinks.stderr = !cfg!(feature = "bmux");
        log_config.extra_layers = layers;
        Some(moosicbox_log_runtime::init::init(log_config).expect("Failed to initialize logging"))
    };

    if let Some(e) = file_config_error {
        log::error!("Ignoring the config file: {e}");
    } else if let Some(path) =
        moosicbox_config::file::find_global_config_file(moosicbox_config::AppType::App)
    {
        log::info!("Using config file {}", path.display());
    }

    #[cfg(all(feature = "html", feature = "_canvas"))]
    moosicbox_app_native::visualization::disable_interval();

    let threads = var_parse_or("MAX_THREADS", 64usize);
    log::debug!("Running with {threads} max blocking threads");

    let runtime = switchy::unsync::runtime::Builder::new()
        .max_blocking_threads(u16::try_from(threads).unwrap())
        .build()
        .unwrap();

    let runtime = Arc::new(runtime);

    let router = moosicbox_app_native::init();

    let (action_tx, action_rx) = flume::unbounded();

    let width = var_parse_opt::<f32>("WINDOW_WIDTH")
        .unwrap_or(None)
        .unwrap_or(1000.0);
    let height = var_parse_opt::<f32>("WINDOW_HEIGHT")
        .unwrap_or(None)
        .unwrap_or(600.0);

    let mut app = AppBuilder::new()
        .with_title("MoosicBox".to_string())
        .with_description("A music app for cows".to_string())
        .with_router(router)
        .with_runtime_handle(runtime.handle())
        .with_background(Color::from_hex("#181a1b"))
        .with_element_defaults(moosicbox_app_native::element_defaults())
        // Phones lay the page out at their own width, where it adapts,
        // rather than a desktop's
        .with_viewport("width=device-width, initial-scale=1".to_string())
        .with_action_handler(move |x, value| {
            Ok::<_, Box<SendError<(Action, Option<Value>)>>>(match Action::try_from(x) {
                Ok(action) => {
                    action_tx.send((action, value.cloned())).map_err(Box::new)?;
                    true
                }
                Err(e) => {
                    log::error!("Failed to handle action: {e:?}");
                    false
                }
            })
        })
        .with_size(width, height);

    #[cfg(any(feature = "egui", feature = "fltk", feature = "bmux"))]
    app.initial_route("/");

    #[cfg(feature = "_canvas")]
    moosicbox_app_native::visualization::set_dimensions(
        width,
        f32::from(moosicbox_app_native_ui::VIZ_HEIGHT),
    );

    #[cfg(feature = "assets")]
    for asset in moosicbox_app_native::assets::ASSETS.iter().cloned() {
        log::trace!("app_native: adding static asset route: {asset:?}");
        app = app.with_static_asset_route_result(asset).unwrap();
    }

    let state = runtime
        .block_on(async move { init_app_state(moosicbox_app_state::AppState::new()).await })
        .unwrap();

    STATE_LOCK.set(state).unwrap();
    runtime.block_on(moosicbox_app_native::note_connection_starting(
        &STATE,
        cfg!(feature = "bundled"),
    ))?;

    for (name, trigger) in moosicbox_app_native::responsive_triggers() {
        app = app.with_responsive_trigger(name, trigger);
    }
    for (key, value) in runtime.block_on(moosicbox_app_native::initial_ui_states(&STATE))? {
        app = app.with_ui_state(key, value);
    }

    runtime.spawn(async move {
        while let Ok((action, value)) = action_rx.recv_async().await {
            if let Err(e) = handle_action(action, value).await {
                log::error!("Failed to handle action: {e:?}");
            }
        }
    });

    #[cfg(feature = "bundled")]
    let bundled_ready = {
        use moosicbox_app_native_bundled::service::Commander as _;

        log::debug!("Starting app server");

        let context = moosicbox_app_native_bundled::Context::new(&runtime.handle())?;
        let server_task = context.server_task();
        let server = moosicbox_app_native_bundled::service::Service::new(context);

        let app_server_handle = server.handle();
        let (tx, rx) = switchy::unsync::sync::oneshot::channel();

        let join_app_server = server.start_on(&runtime.handle());

        app_server_handle
            .send_command(moosicbox_app_native_bundled::Command::WaitForStartup { sender: tx })
            .map_err(|error| Box::<dyn std::error::Error>::from(error.to_string()))?;

        log::debug!("Waiting for app server to start");

        let ready = runtime.block_on(rx).map_err(|error| {
            Box::<dyn std::error::Error>::from(format!(
                "Bundled server startup channel closed: {error}"
            ))
        })??;

        log::debug!("App server started at {}", ready.endpoint);

        (ready, join_app_server, app_server_handle, server_task)
    };

    #[cfg(feature = "bundled")]
    let (ready, join_app_server, app_server_handle, server_task) = bundled_ready;

    if let (Some(x), Some(y)) = (
        var_parse_opt::<i32>("WINDOW_X").unwrap_or(None),
        var_parse_opt::<i32>("WINDOW_Y").unwrap_or(None),
    ) {
        app = app.with_position(x, y);
    }
    log::debug!("app_native: setting up routes");

    log::debug!("app_native: creating app");
    #[cfg(feature = "bmux")]
    let app = app.build_bmux_with_config(moosicbox_app_native::renderer_bmux::config())?;
    #[cfg(not(feature = "bmux"))]
    let app = app.build_default()?;

    moosicbox_assert::assert_or_panic!(
        RENDERER.set(Box::new(app.renderer.clone())).is_ok(),
        "Already set RENDERER"
    );

    // The built-in server is one the app can connect to, and the one it
    // uses until another is selected
    #[cfg(feature = "bundled")]
    STATE.set_built_in_endpoint(ready.endpoint);
    runtime.block_on(STATE.activate_persisted_connection(DEFAULT_PROFILE))?;

    #[cfg(feature = "bundled")]
    runtime.spawn(async move {
        let result = server_task.wait().await;
        if !server_task.abort_requested() {
            let message = result.map_or_else(
                |error| format!("Bundled server terminated: {error}"),
                |()| "Bundled server terminated unexpectedly".to_string(),
            );
            log::error!("{message}");
            STATE.fail_built_in_connection(message).await;
        }
    });

    log::debug!("app_native: running");
    app.run()?;

    #[cfg(feature = "bundled")]
    {
        use moosicbox_app_native_bundled::service::Commander as _;

        log::debug!("Shutting down app server..");
        if let Err(e) = app_server_handle.shutdown() {
            moosicbox_assert::die_or_error!("AppServer failed to shutdown: {e:?}");
        }

        log::debug!("Joining app server...");
        match runtime.block_on(join_app_server) {
            Err(e) => {
                moosicbox_assert::die_or_error!("Failed to join app server: {e:?}");
            }
            Ok(Err(e)) => {
                moosicbox_assert::die_or_error!("Failed to join app server: {e:?}");
            }
            _ => {}
        }
    }

    Ok(())
}
