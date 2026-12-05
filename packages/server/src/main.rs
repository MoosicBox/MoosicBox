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

#[cfg_attr(feature = "profiling", profiling::function)]
#[allow(clippy::too_many_lines, clippy::vec_init_then_push)]
fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().collect();

    let file_config = moosicbox_config::file::load_global_config(AppType::Server)
        .map_err(|e| std::io::Error::other(e.to_string()))?;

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
            |_| {},
        )
        .await?;

        Ok(())
    })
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
