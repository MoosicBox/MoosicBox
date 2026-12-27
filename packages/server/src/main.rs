//! `MoosicBox` server binary entry point.
//!
//! This is the main executable that starts the `MoosicBox` server with all features enabled
//! based on compile-time feature flags. It configures logging, telemetry, and runtime settings
//! before launching the server.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use moosicbox_config::{AppType, file::GlobalConfig};
use moosicbox_log_runtime::DynLayer;
use switchy_env::{var_parse_opt, var_parse_or};

const DEFAULT_BIND_ADDR: &str = "0.0.0.0";
const DEFAULT_PORT: u16 = 8000;

/// The address to bind to: `BIND_ADDR`, else the config file's `server.host`, else
/// `0.0.0.0`.
fn bind_addr(env: Option<String>, config: &GlobalConfig) -> String {
    env.or_else(|| config.server.as_ref().and_then(|x| x.host.clone()))
        .unwrap_or_else(|| DEFAULT_BIND_ADDR.to_string())
}

/// The port to listen on: the first argument, else `PORT`, else the config file's
/// `server.port`, else 8000.
fn service_port(arg: Option<u16>, env: Option<u16>, config: &GlobalConfig) -> u16 {
    arg.or(env)
        .or_else(|| config.server.as_ref().and_then(|x| x.port))
        .unwrap_or(DEFAULT_PORT)
}

/// Where and how to run the HTTP server.
struct ServeConfig {
    file_config: GlobalConfig,
    addr: String,
    service_port: u16,
    actix_workers: Option<usize>,
}

fn main() -> std::io::Result<()> {
    let mut args: Vec<String> = std::env::args().collect();

    #[cfg(feature = "service")]
    if let Some(command) = moosicbox_server_service::cli::parse(args.get(1..).unwrap_or_default())
        .map_err(std::io::Error::other)?
    {
        return service::run_command(command);
    }

    let file_config = moosicbox_config::file::load_global_config(AppType::Server)
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    let sign_in_link = args.get(1).is_some_and(|arg| arg == "sign-in-link");
    if sign_in_link {
        // The port of the server comes after the command
        args.remove(1);
    }

    let addr = bind_addr(switchy_env::var("BIND_ADDR").ok(), &file_config);
    let port_arg = args
        .get(1)
        .map(|x| x.parse::<u16>())
        .transpose()
        .map_err(|e| std::io::Error::other(format!("Invalid port argument: {e}")))?;
    let port_env = var_parse_opt::<u16>("PORT")
        .map_err(|e| std::io::Error::other(format!("Invalid PORT: {e:?}")))?;
    let service_port = service_port(port_arg, port_env, &file_config);
    let actix_workers = var_parse_opt::<usize>("ACTIX_WORKERS")
        .map_err(|e| std::io::Error::other(format!("Invalid ACTIX_WORKERS: {e:?}")))?;

    if sign_in_link {
        return print_sign_in_link(service_port);
    }

    let config = ServeConfig {
        file_config,
        addr,
        service_port,
        actix_workers,
    };

    #[cfg(feature = "tray")]
    if service::tray_enabled() {
        let options = service::tray_options(&config, args.get(1..).unwrap_or_default());
        return moosicbox_server_service::tray::run(options, move |tray| {
            serve(config, move |handle| service::connect_tray(&tray, handle))
        });
    }

    serve(config, |_| {})
}

/// Prints a link that signs one device in to this machine's server, which listens on `port`.
/// The server may be running meanwhile.
#[cfg(feature = "auth-api")]
fn print_sign_in_link(port: u16) -> std::io::Result<()> {
    let link = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(moosicbox_server::sign_in_link::create(
            AppType::Server,
            port,
        ))
        .unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1);
        });
    eprintln!(
        "This link signs one device in, within a day. Enter it in the MoosicBox app where it \
         asks for a setup code or a sign-in link:"
    );
    println!("{link}");
    Ok(())
}

#[cfg(not(feature = "auth-api"))]
fn print_sign_in_link(_port: u16) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "sign-in-link needs a server built with the auth-api feature",
    ))
}

/// Starts logging and runs the server until it stops. `on_started` gets the HTTP server's
/// handle once it is accepting connections.
#[cfg_attr(feature = "profiling", profiling::function)]
#[allow(clippy::too_many_lines, clippy::vec_init_then_push)]
fn serve(
    config: ServeConfig,
    on_started: impl FnOnce(moosicbox_server::ServerHandle) + Send,
) -> std::io::Result<()> {
    let ServeConfig {
        file_config,
        addr,
        service_port,
        actix_workers,
    } = config;

    actix_web::rt::System::with_tokio_rt(|| {
        let threads = var_parse_or("MAX_THREADS", 64usize);
        log::debug!("Running with {threads} max blocking threads");
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .max_blocking_threads(threads)
            .build()
            .unwrap()
    })
    .block_on(async move {
        #[allow(unused_mut)]
        let mut layers: Vec<DynLayer> = vec![];

        #[cfg(feature = "console-subscriber")]
        if let Some(layer) = moosicbox_logging::console_subscriber_layer() {
            layers.push(Box::new(layer));
        }

        #[cfg(feature = "otel")]
        let _otel_guard = moosicbox_logging::otel_layers_from_env(env!("CARGO_PKG_NAME"))
            .map_err(std::io::Error::other)?
            .map(|otel| {
                layers.extend(otel.layers);
                otel.guard
            });

        #[cfg(all(feature = "telemetry", not(feature = "otel")))]
        layers.push(
            switchy_telemetry::init_tracer(env!("CARGO_PKG_NAME"))
                .map_err(std::io::Error::other)?,
        );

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
        log_config.sinks.file = Some(moosicbox_log_runtime::init::FileSinkConfig {
            mode: moosicbox_log_runtime::init::FileMode::Exact("moosicbox_server.log"),
        });
        log_config.extra_layers = layers;
        let _log_handle =
            moosicbox_log_runtime::init::init(log_config).expect("Failed to initialize logging");

        if let Some(path) = moosicbox_config::file::find_global_config_file(AppType::Server) {
            log::info!("Using config file {}", path.display());
        }

        #[cfg(feature = "telemetry")]
        let request_metrics = std::sync::Arc::new(switchy_telemetry::get_http_metrics_handler());

        moosicbox_server::run(
            AppType::Server,
            &addr,
            service_port,
            actix_workers,
            None,
            #[cfg(feature = "player")]
            true,
            #[cfg(feature = "upnp")]
            true,
            #[cfg(feature = "telemetry")]
            request_metrics,
            false,
            on_started,
        )
        .await?;

        Ok(())
    })
}

/// The service subcommands and the tray icon.
#[cfg(feature = "service")]
mod service {
    use moosicbox_server_service::{
        cli::{Command, StartAtLoginAction},
        units::LaunchSpec,
    };

    /// Runs a `service-file` or `start-at-login` subcommand.
    pub fn run_command(command: Command) -> std::io::Result<()> {
        match command {
            Command::ServiceFile {
                kind,
                env,
                server_args,
            } => {
                let spec = LaunchSpec {
                    program: moosicbox_server_service::current_exe()?,
                    args: server_args,
                    env,
                };
                print!("{}", kind.generate(&spec));
                eprintln!("{}", kind.install_hint());
                Ok(())
            }
            Command::StartAtLogin {
                action,
                server_args,
            } => start_at_login(action, &server_args),
        }
    }

    #[cfg(feature = "autostart")]
    fn start_at_login(action: StartAtLoginAction, server_args: &[String]) -> std::io::Result<()> {
        use moosicbox_server_service::autostart::StartAtLogin;

        let control = StartAtLogin::for_current_exe(server_args).map_err(std::io::Error::other)?;
        match action {
            StartAtLoginAction::On => {
                control.set_enabled(true).map_err(std::io::Error::other)?;
                println!("The server will start when you log in.");
            }
            StartAtLoginAction::Off => {
                control.set_enabled(false).map_err(std::io::Error::other)?;
                println!("The server will no longer start when you log in.");
            }
            StartAtLoginAction::Status => {
                let enabled = control.is_enabled().map_err(std::io::Error::other)?;
                println!("Start at login is {}.", if enabled { "on" } else { "off" });
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "autostart"))]
    fn start_at_login(_action: StartAtLoginAction, _server_args: &[String]) -> std::io::Result<()> {
        Err(std::io::Error::other(
            "start-at-login needs a server built with the autostart feature",
        ))
    }

    /// Whether to show the tray icon: on a desktop, unless `MOOSICBOX_TRAY` turns it off.
    #[cfg(feature = "tray")]
    pub fn tray_enabled() -> bool {
        use moosicbox_server_service::options;

        options::tray_enabled(
            switchy_env::var(options::TRAY_ENV).ok().as_deref(),
            options::desktop_available(|name| switchy_env::var(name).ok()),
        )
    }

    /// The tray menu for this server. "Start at login" registers the server with the same
    /// arguments it was started with.
    #[cfg(feature = "tray")]
    pub fn tray_options(
        config: &super::ServeConfig,
        #[cfg_attr(not(feature = "autostart"), allow(unused_variables))] server_args: &[String],
    ) -> moosicbox_server_service::tray::TrayOptions {
        moosicbox_server_service::tray::TrayOptions {
            browser_url: cfg!(feature = "openapi").then(|| {
                moosicbox_server_service::options::local_url(
                    &config.addr,
                    config.service_port,
                    "/openapi/swagger-ui/",
                )
            }),
            #[cfg(feature = "autostart")]
            start_at_login: moosicbox_server_service::autostart::StartAtLogin::for_current_exe(
                server_args,
            )
            .inspect_err(|e| eprintln!("Start at login is unavailable: {e}"))
            .ok(),
        }
    }

    /// Shows the server as running in the tray and stops it when the user quits from the
    /// tray menu.
    #[cfg(feature = "tray")]
    pub fn connect_tray(
        tray: &moosicbox_server_service::tray::TrayHandle,
        handle: moosicbox_server::ServerHandle,
    ) {
        use moosicbox_server_service::tray::ServerStatus;

        tray.set_status(ServerStatus::Running);

        let tray = tray.clone();
        switchy_async::runtime::Handle::current().spawn_with_name(
            "server: tray quit",
            async move {
                tray.stop_requested().await;
                handle.stop(true).await;
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_config::file::{GlobalConfig, ServerConfig};

    use super::{bind_addr, service_port};

    fn config(host: Option<&str>, port: Option<u16>) -> GlobalConfig {
        GlobalConfig {
            server: Some(ServerConfig {
                host: host.map(ToString::to_string),
                port,
            }),
            ..GlobalConfig::default()
        }
    }

    #[test]
    fn bind_addr_env_overrides_config_file() {
        let config = config(Some("127.0.0.1"), None);
        assert_eq!(bind_addr(Some("10.0.0.1".into()), &config), "10.0.0.1");
    }

    #[test]
    fn bind_addr_falls_back_to_config_file_then_default() {
        assert_eq!(
            bind_addr(None, &config(Some("127.0.0.1"), None)),
            "127.0.0.1"
        );
        assert_eq!(bind_addr(None, &GlobalConfig::default()), "0.0.0.0");
    }

    #[test]
    fn service_port_argument_overrides_env_and_config_file() {
        let config = config(None, Some(9000));
        assert_eq!(service_port(Some(7000), Some(8001), &config), 7000);
    }

    #[test]
    fn service_port_env_overrides_config_file() {
        let config = config(None, Some(9000));
        assert_eq!(service_port(None, Some(8001), &config), 8001);
    }

    #[test]
    fn service_port_falls_back_to_config_file_then_default() {
        assert_eq!(service_port(None, None, &config(None, Some(9000))), 9000);
        assert_eq!(service_port(None, None, &GlobalConfig::default()), 8000);
    }
}
