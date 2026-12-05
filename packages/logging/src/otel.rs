//! OpenTelemetry export of traces and logs over OTLP.
//!
//! Builds with the `otel` feature can send their spans and log events to an
//! OpenTelemetry collector (or anything that speaks OTLP, such as Grafana
//! Tempo, Loki or Jaeger). Everything is configured with the standard
//! `OTEL_*` environment variables:
//!
//! | Variable | Meaning | Default |
//! | --- | --- | --- |
//! | `OTEL_SDK_DISABLED` | `true` turns all export off | `false` |
//! | `OTEL_SERVICE_NAME` | The `service.name` resource attribute | the program's name |
//! | `OTEL_RESOURCE_ATTRIBUTES` | Extra resource attributes, `key=value,...` | (none) |
//! | `OTEL_TRACES_EXPORTER` | `otlp` or `none` | `otlp` |
//! | `OTEL_LOGS_EXPORTER` | `otlp` or `none` | `otlp` |
//! | `OTEL_EXPORTER_OTLP_PROTOCOL` | `grpc`, `http/protobuf` or `http/json` | `http/protobuf` |
//! | `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL` | The protocol for traces only | the general protocol |
//! | `OTEL_EXPORTER_OTLP_LOGS_PROTOCOL` | The protocol for logs only | the general protocol |
//! | `OTEL_EXPORTER_OTLP_ENDPOINT` | Base URL of the collector | `http://localhost:4318` (HTTP), `http://localhost:4317` (gRPC) |
//! | `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | Full URL for traces, used as is | base URL + `/v1/traces` over HTTP |
//! | `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` | Full URL for logs, used as is | base URL + `/v1/logs` over HTTP |
//!
//! The exporter also reads `OTEL_EXPORTER_OTLP_HEADERS` and
//! `OTEL_EXPORTER_OTLP_TIMEOUT` (and their per-signal forms) itself.
//!
//! Only the events that pass the program's log filter (`MOOSICBOX_LOG` or
//! `RUST_LOG`) are exported. Log events from the exporter's own network stack
//! are never exported, so a failing export can't feed itself.

use std::fmt;

use opentelemetry::trace::TracerProvider as _;
use opentelemetry_otlp::WithExportConfig as _;
use opentelemetry_sdk::{Resource, logs::SdkLoggerProvider, trace::SdkTracerProvider};
use thiserror::Error;
use tracing_subscriber::{
    Layer,
    layer::{Context, Filter},
    registry::LookupSpan,
};

/// `OTEL_SDK_DISABLED`
pub const OTEL_SDK_DISABLED: &str = "OTEL_SDK_DISABLED";
/// `OTEL_SERVICE_NAME`
pub const OTEL_SERVICE_NAME: &str = "OTEL_SERVICE_NAME";
/// `OTEL_RESOURCE_ATTRIBUTES`
pub const OTEL_RESOURCE_ATTRIBUTES: &str = "OTEL_RESOURCE_ATTRIBUTES";
/// `OTEL_TRACES_EXPORTER`
pub const OTEL_TRACES_EXPORTER: &str = "OTEL_TRACES_EXPORTER";
/// `OTEL_LOGS_EXPORTER`
pub const OTEL_LOGS_EXPORTER: &str = "OTEL_LOGS_EXPORTER";
/// `OTEL_EXPORTER_OTLP_PROTOCOL`
pub const OTEL_EXPORTER_OTLP_PROTOCOL: &str = "OTEL_EXPORTER_OTLP_PROTOCOL";
/// `OTEL_EXPORTER_OTLP_ENDPOINT`
pub const OTEL_EXPORTER_OTLP_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

const DEFAULT_GRPC_ENDPOINT: &str = "http://localhost:4317";
const DEFAULT_HTTP_ENDPOINT: &str = "http://localhost:4318";

/// Targets whose events are never exported as logs: the exporter's own
/// network stack and the OpenTelemetry SDK.
const SELF_TARGETS: &[&str] = &[
    "opentelemetry",
    "h2",
    "hyper",
    "hyper_util",
    "reqwest",
    "tonic",
    "tower",
];

/// A tracing layer that can be added to a subscriber of type `S`.
pub type BoxedLayer<S> = Box<dyn Layer<S> + Send + Sync + 'static>;

/// What kind of telemetry an exporter sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Signal {
    /// Spans.
    Traces,
    /// Log events.
    Logs,
}

impl Signal {
    const fn env_name(self) -> &'static str {
        match self {
            Self::Traces => "TRACES",
            Self::Logs => "LOGS",
        }
    }

    const fn http_path(self) -> &'static str {
        match self {
            Self::Traces => "/v1/traces",
            Self::Logs => "/v1/logs",
        }
    }
}

impl fmt::Display for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Traces => "traces",
            Self::Logs => "logs",
        })
    }
}

/// The OTLP transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum OtlpProtocol {
    /// OTLP over gRPC (usually port 4317).
    Grpc,
    /// Protobuf-encoded OTLP over HTTP (usually port 4318).
    #[default]
    HttpProtobuf,
    /// JSON-encoded OTLP over HTTP (usually port 4318).
    HttpJson,
}

impl OtlpProtocol {
    /// Parses a protocol name as the `OTEL_EXPORTER_OTLP_*PROTOCOL` variables
    /// spell it: `grpc`, `http/protobuf` or `http/json`.
    ///
    /// # Errors
    ///
    /// * [`OtelConfigError::UnknownProtocol`] if `value` is none of those
    pub fn parse(value: &str) -> Result<Self, OtelConfigError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "grpc" => Ok(Self::Grpc),
            "http/protobuf" => Ok(Self::HttpProtobuf),
            "http/json" => Ok(Self::HttpJson),
            _ => Err(OtelConfigError::UnknownProtocol(value.to_string())),
        }
    }

    const fn default_endpoint(self) -> &'static str {
        match self {
            Self::Grpc => DEFAULT_GRPC_ENDPOINT,
            Self::HttpProtobuf | Self::HttpJson => DEFAULT_HTTP_ENDPOINT,
        }
    }
}

/// Where and how one signal is exported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtlpExporterConfig {
    /// The transport.
    pub protocol: OtlpProtocol,
    /// The full URL the exporter sends to.
    pub endpoint: String,
}

/// OpenTelemetry export settings, read from the `OTEL_*` environment
/// variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtelConfig {
    /// The `service.name` resource attribute.
    pub service_name: String,
    /// How traces are exported, or `None` when they aren't.
    pub traces: Option<OtlpExporterConfig>,
    /// How logs are exported, or `None` when they aren't.
    pub logs: Option<OtlpExporterConfig>,
}

/// A problem with the `OTEL_*` environment variables.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum OtelConfigError {
    /// An `OTEL_EXPORTER_OTLP_*PROTOCOL` variable names a protocol that isn't
    /// supported.
    #[error("Unknown OTLP protocol '{0}': expected 'grpc', 'http/protobuf' or 'http/json'")]
    UnknownProtocol(String),
    /// `OTEL_TRACES_EXPORTER` or `OTEL_LOGS_EXPORTER` names an exporter other
    /// than `otlp` or `none`.
    #[error("Unsupported {signal} exporter '{exporter}': expected 'otlp' or 'none'")]
    UnsupportedExporter {
        /// The signal whose exporter was set.
        signal: Signal,
        /// The exporter that was asked for.
        exporter: String,
    },
}

/// A failure to set up OpenTelemetry export.
#[derive(Debug, Error)]
pub enum OtelInitError {
    /// The `OTEL_*` environment variables are invalid.
    #[error(transparent)]
    Config(#[from] OtelConfigError),
    /// An OTLP exporter couldn't be built.
    #[error(transparent)]
    Exporter(#[from] opentelemetry_otlp::ExporterBuildError),
}

impl OtelConfig {
    /// Reads the configuration from the process environment.
    ///
    /// `default_service_name` is used when neither `OTEL_SERVICE_NAME` nor a
    /// `service.name` in `OTEL_RESOURCE_ATTRIBUTES` names the service.
    ///
    /// Returns `None` when export is turned off, either by
    /// `OTEL_SDK_DISABLED=true` or by setting both exporters to `none`.
    ///
    /// # Errors
    ///
    /// * [`OtelConfigError::UnknownProtocol`] if a protocol variable is invalid
    /// * [`OtelConfigError::UnsupportedExporter`] if an exporter variable names
    ///   an exporter other than `otlp` or `none`
    pub fn from_env(default_service_name: &str) -> Result<Option<Self>, OtelConfigError> {
        Self::from_vars(default_service_name, |name| switchy_env::var(name).ok())
    }

    /// Reads the configuration through `var`, which looks up one environment
    /// variable by name.
    ///
    /// Empty values count as unset.
    ///
    /// # Errors
    ///
    /// * [`OtelConfigError::UnknownProtocol`] if a protocol variable is invalid
    /// * [`OtelConfigError::UnsupportedExporter`] if an exporter variable names
    ///   an exporter other than `otlp` or `none`
    pub fn from_vars(
        default_service_name: &str,
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, OtelConfigError> {
        let var = |name: &str| var(name).filter(|value| !value.trim().is_empty());

        if var(OTEL_SDK_DISABLED).is_some_and(|value| value.trim().eq_ignore_ascii_case("true")) {
            return Ok(None);
        }

        let traces = exporter_config(Signal::Traces, &var)?;
        let logs = exporter_config(Signal::Logs, &var)?;

        if traces.is_none() && logs.is_none() {
            return Ok(None);
        }

        let service_name = var(OTEL_SERVICE_NAME)
            .map(|name| name.trim().to_string())
            .or_else(|| {
                var(OTEL_RESOURCE_ATTRIBUTES)
                    .as_deref()
                    .and_then(service_name_attribute)
            })
            .unwrap_or_else(|| default_service_name.to_string());

        Ok(Some(Self {
            service_name,
            traces,
            logs,
        }))
    }
}

/// Reads `OTEL_<SIGNAL>_EXPORTER`, the protocol and the endpoint for one
/// signal.
fn exporter_config(
    signal: Signal,
    var: &impl Fn(&str) -> Option<String>,
) -> Result<Option<OtlpExporterConfig>, OtelConfigError> {
    let exporter_var = format!("OTEL_{}_EXPORTER", signal.env_name());
    let mut otlp = true;

    if let Some(exporters) = var(&exporter_var) {
        otlp = false;
        for exporter in exporters.split(',').map(str::trim) {
            match exporter.to_ascii_lowercase().as_str() {
                "otlp" => otlp = true,
                "none" | "" => {}
                _ => {
                    return Err(OtelConfigError::UnsupportedExporter {
                        signal,
                        exporter: exporter.to_string(),
                    });
                }
            }
        }
    }

    if !otlp {
        return Ok(None);
    }

    let protocol = var(&format!(
        "OTEL_EXPORTER_OTLP_{}_PROTOCOL",
        signal.env_name()
    ))
    .or_else(|| var(OTEL_EXPORTER_OTLP_PROTOCOL))
    .map_or_else(
        || Ok(OtlpProtocol::default()),
        |value| OtlpProtocol::parse(&value),
    )?;

    let endpoint = var(&format!(
        "OTEL_EXPORTER_OTLP_{}_ENDPOINT",
        signal.env_name()
    ))
    .map_or_else(
        || {
            let base = var(OTEL_EXPORTER_OTLP_ENDPOINT)
                .unwrap_or_else(|| protocol.default_endpoint().to_string());
            signal_endpoint(signal, protocol, &base)
        },
        |endpoint| endpoint.trim().to_string(),
    );

    Ok(Some(OtlpExporterConfig { protocol, endpoint }))
}

/// The URL for `signal` given the general base URL: over HTTP the signal's
/// path is appended, while gRPC uses the base URL as is.
fn signal_endpoint(signal: Signal, protocol: OtlpProtocol, base: &str) -> String {
    let base = base.trim();
    match protocol {
        OtlpProtocol::Grpc => base.to_string(),
        OtlpProtocol::HttpProtobuf | OtlpProtocol::HttpJson => {
            format!("{}{}", base.trim_end_matches('/'), signal.http_path())
        }
    }
}

/// The `service.name` in an `OTEL_RESOURCE_ATTRIBUTES` value.
fn service_name_attribute(attributes: &str) -> Option<String> {
    attributes.split(',').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        let value = value.trim();
        (key.trim() == "service.name" && !value.is_empty()).then(|| value.to_string())
    })
}

/// Keeps the OpenTelemetry exporters running, and flushes and stops them
/// when dropped.
///
/// Hold it until the program is about to exit so the last spans and logs are
/// sent.
#[must_use = "dropping the guard stops OpenTelemetry export"]
#[derive(Debug, Default)]
pub struct OtelGuard {
    tracer_provider: Option<SdkTracerProvider>,
    logger_provider: Option<SdkLoggerProvider>,
}

impl Drop for OtelGuard {
    fn drop(&mut self) {
        if let Some(provider) = self.tracer_provider.take()
            && let Err(e) = provider.shutdown()
        {
            eprintln!("Failed to shut down OpenTelemetry trace export: {e}");
        }
        if let Some(provider) = self.logger_provider.take()
            && let Err(e) = provider.shutdown()
        {
            eprintln!("Failed to shut down OpenTelemetry log export: {e}");
        }
    }
}

/// The tracing layers that export to OpenTelemetry, and the guard that keeps
/// the export running.
#[must_use = "the layers must be added to a subscriber, and the guard kept alive"]
pub struct OtelLayers<S> {
    /// The layers to add to the tracing subscriber.
    pub layers: Vec<BoxedLayer<S>>,
    /// Keeps the export running until dropped.
    pub guard: OtelGuard,
}

impl<S> fmt::Debug for OtelLayers<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OtelLayers")
            .field("layers", &self.layers.len())
            .field("guard", &self.guard)
            .finish()
    }
}

/// Builds the tracing layers that export spans and log events as `config`
/// describes.
///
/// When traces are exported, this also installs the tracer as OpenTelemetry's
/// global tracer provider, along with the W3C trace context propagator, so
/// that instrumentation using the global tracer (such as HTTP middleware)
/// joins the same traces.
///
/// The gRPC exporter needs a running tokio runtime, so call this from within
/// one.
///
/// # Errors
///
/// * [`OtelInitError::Exporter`] if an OTLP exporter couldn't be built
pub fn otel_layers<S>(config: &OtelConfig) -> Result<OtelLayers<S>, OtelInitError>
where
    S: tracing_core::Subscriber + for<'a> LookupSpan<'a> + Send + Sync,
{
    let resource = Resource::builder()
        .with_service_name(config.service_name.clone())
        .build();

    let mut layers: Vec<BoxedLayer<S>> = Vec::new();
    let mut guard = OtelGuard::default();

    if let Some(traces) = &config.traces {
        let provider = SdkTracerProvider::builder()
            .with_batch_exporter(span_exporter(traces)?)
            .with_resource(resource.clone())
            .build();

        let tracer = provider.tracer(config.service_name.clone());
        layers.push(Box::new(
            tracing_opentelemetry::layer()
                .with_tracer(tracer)
                .with_filter(NotSelf),
        ));

        opentelemetry::global::set_text_map_propagator(
            opentelemetry_sdk::propagation::TraceContextPropagator::new(),
        );
        opentelemetry::global::set_tracer_provider(provider.clone());
        guard.tracer_provider = Some(provider);
    }

    if let Some(logs) = &config.logs {
        let provider = SdkLoggerProvider::builder()
            .with_batch_exporter(log_exporter(logs)?)
            .with_resource(resource)
            .build();

        let layer =
            opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge::new(&provider)
                .with_filter(NotSelf);
        layers.push(Box::new(layer));
        guard.logger_provider = Some(provider);
    }

    Ok(OtelLayers { layers, guard })
}

/// Reads the configuration from the environment and builds the export
/// layers, or returns `None` when export is turned off.
///
/// See [`OtelConfig::from_env`] and [`otel_layers`].
///
/// # Errors
///
/// * [`OtelInitError::Config`] if the `OTEL_*` environment variables are invalid
/// * [`OtelInitError::Exporter`] if an OTLP exporter couldn't be built
pub fn otel_layers_from_env<S>(
    default_service_name: &str,
) -> Result<Option<OtelLayers<S>>, OtelInitError>
where
    S: tracing_core::Subscriber + for<'a> LookupSpan<'a> + Send + Sync,
{
    OtelConfig::from_env(default_service_name)?
        .map(|config| otel_layers(&config))
        .transpose()
}

/// Keeps spans and events from [`SELF_TARGETS`] out of the export, so that
/// exporting can't produce more telemetry to export.
///
/// Events forwarded from the `log` crate are checked by their own target too:
/// the bridge asks [`Filter::enabled`] with the record's target before it
/// dispatches the event.
struct NotSelf;

impl<S> Filter<S> for NotSelf {
    fn enabled(&self, metadata: &tracing_core::Metadata<'_>, _cx: &Context<'_, S>) -> bool {
        !is_self_target(metadata.target())
    }
}

fn is_self_target(target: &str) -> bool {
    SELF_TARGETS.iter().any(|prefix| {
        target
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with("::") || rest.starts_with('_'))
    })
}

fn span_exporter(
    config: &OtlpExporterConfig,
) -> Result<opentelemetry_otlp::SpanExporter, opentelemetry_otlp::ExporterBuildError> {
    let builder = opentelemetry_otlp::SpanExporter::builder();
    match config.protocol {
        OtlpProtocol::Grpc => builder
            .with_tonic()
            .with_endpoint(config.endpoint.clone())
            .build(),
        OtlpProtocol::HttpProtobuf | OtlpProtocol::HttpJson => builder
            .with_http()
            .with_protocol(http_protocol(config.protocol))
            .with_endpoint(config.endpoint.clone())
            .build(),
    }
}

fn log_exporter(
    config: &OtlpExporterConfig,
) -> Result<opentelemetry_otlp::LogExporter, opentelemetry_otlp::ExporterBuildError> {
    let builder = opentelemetry_otlp::LogExporter::builder();
    match config.protocol {
        OtlpProtocol::Grpc => builder
            .with_tonic()
            .with_endpoint(config.endpoint.clone())
            .build(),
        OtlpProtocol::HttpProtobuf | OtlpProtocol::HttpJson => builder
            .with_http()
            .with_protocol(http_protocol(config.protocol))
            .with_endpoint(config.endpoint.clone())
            .build(),
    }
}

const fn http_protocol(protocol: OtlpProtocol) -> opentelemetry_otlp::Protocol {
    match protocol {
        OtlpProtocol::Grpc => opentelemetry_otlp::Protocol::Grpc,
        OtlpProtocol::HttpProtobuf => opentelemetry_otlp::Protocol::HttpBinary,
        OtlpProtocol::HttpJson => opentelemetry_otlp::Protocol::HttpJson,
    }
}

#[cfg(test)]
#[allow(clippy::unnecessary_wraps)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn config(vars: &[(&str, &str)]) -> Result<Option<OtelConfig>, OtelConfigError> {
        let vars: BTreeMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        OtelConfig::from_vars("moosicbox_server", |name| vars.get(name).cloned())
    }

    fn exporter(protocol: OtlpProtocol, endpoint: &str) -> Option<OtlpExporterConfig> {
        Some(OtlpExporterConfig {
            protocol,
            endpoint: endpoint.to_string(),
        })
    }

    #[test]
    fn defaults_export_both_signals_over_http() {
        assert_eq!(
            config(&[]),
            Ok(Some(OtelConfig {
                service_name: "moosicbox_server".to_string(),
                traces: exporter(
                    OtlpProtocol::HttpProtobuf,
                    "http://localhost:4318/v1/traces"
                ),
                logs: exporter(OtlpProtocol::HttpProtobuf, "http://localhost:4318/v1/logs"),
            }))
        );
    }

    #[test]
    fn sdk_disabled_turns_everything_off() {
        assert_eq!(config(&[(OTEL_SDK_DISABLED, "true")]), Ok(None));
        assert_eq!(config(&[(OTEL_SDK_DISABLED, " TRUE ")]), Ok(None));
    }

    #[test]
    fn sdk_disabled_only_means_true() {
        for value in ["false", "1", ""] {
            assert!(
                config(&[(OTEL_SDK_DISABLED, value)]).unwrap().is_some(),
                "{value:?}"
            );
        }
    }

    #[test]
    fn none_exporters_turn_signals_off() {
        let only_logs = config(&[(OTEL_TRACES_EXPORTER, "none")]).unwrap().unwrap();
        assert_eq!(only_logs.traces, None);
        assert!(only_logs.logs.is_some());

        let only_traces = config(&[(OTEL_LOGS_EXPORTER, "none")]).unwrap().unwrap();
        assert!(only_traces.traces.is_some());
        assert_eq!(only_traces.logs, None);

        assert_eq!(
            config(&[(OTEL_TRACES_EXPORTER, "none"), (OTEL_LOGS_EXPORTER, "none")]),
            Ok(None)
        );
    }

    #[test]
    fn exporter_lists_accept_otlp_anywhere() {
        let config = config(&[(OTEL_TRACES_EXPORTER, "none, OTLP")])
            .unwrap()
            .unwrap();
        assert!(config.traces.is_some());
    }

    #[test]
    fn unsupported_exporters_are_errors() {
        assert_eq!(
            config(&[(OTEL_LOGS_EXPORTER, "console")]),
            Err(OtelConfigError::UnsupportedExporter {
                signal: Signal::Logs,
                exporter: "console".to_string(),
            })
        );
        assert_eq!(
            config(&[(OTEL_TRACES_EXPORTER, "otlp,zipkin")]),
            Err(OtelConfigError::UnsupportedExporter {
                signal: Signal::Traces,
                exporter: "zipkin".to_string(),
            })
        );
    }

    #[test]
    fn grpc_uses_the_base_endpoint_as_is() {
        let config = config(&[(OTEL_EXPORTER_OTLP_PROTOCOL, "grpc")])
            .unwrap()
            .unwrap();
        assert_eq!(
            config.traces,
            exporter(OtlpProtocol::Grpc, "http://localhost:4317")
        );
        assert_eq!(
            config.logs,
            exporter(OtlpProtocol::Grpc, "http://localhost:4317")
        );
    }

    #[test]
    fn http_appends_signal_paths_to_the_base_endpoint() {
        let config = config(&[
            (OTEL_EXPORTER_OTLP_PROTOCOL, "http/json"),
            (OTEL_EXPORTER_OTLP_ENDPOINT, "http://collector:4318/"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(
            config.traces,
            exporter(OtlpProtocol::HttpJson, "http://collector:4318/v1/traces")
        );
        assert_eq!(
            config.logs,
            exporter(OtlpProtocol::HttpJson, "http://collector:4318/v1/logs")
        );
    }

    #[test]
    fn signal_settings_override_the_general_ones() {
        let config = config(&[
            (OTEL_EXPORTER_OTLP_PROTOCOL, "http/protobuf"),
            (OTEL_EXPORTER_OTLP_ENDPOINT, "http://collector:4318"),
            ("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL", "grpc"),
            ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "http://tempo:4317"),
            (
                "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
                "http://loki:3100/otlp/v1/logs",
            ),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(
            config.traces,
            exporter(OtlpProtocol::Grpc, "http://tempo:4317")
        );
        assert_eq!(
            config.logs,
            exporter(OtlpProtocol::HttpProtobuf, "http://loki:3100/otlp/v1/logs")
        );
    }

    #[test]
    fn unknown_protocols_are_errors() {
        assert_eq!(
            config(&[(OTEL_EXPORTER_OTLP_PROTOCOL, "carrier-pigeon")]),
            Err(OtelConfigError::UnknownProtocol(
                "carrier-pigeon".to_string()
            ))
        );
        assert_eq!(
            config(&[
                (OTEL_TRACES_EXPORTER, "none"),
                ("OTEL_EXPORTER_OTLP_LOGS_PROTOCOL", "udp")
            ]),
            Err(OtelConfigError::UnknownProtocol("udp".to_string()))
        );
    }

    #[test]
    fn protocol_of_a_turned_off_signal_is_ignored() {
        assert!(
            config(&[
                (OTEL_TRACES_EXPORTER, "none"),
                ("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL", "udp"),
            ])
            .is_ok()
        );
    }

    #[test]
    fn service_name_comes_from_the_environment() {
        let named = |vars: &[(&str, &str)]| config(vars).unwrap().unwrap().service_name;

        assert_eq!(named(&[]), "moosicbox_server");
        assert_eq!(
            named(&[(
                OTEL_RESOURCE_ATTRIBUTES,
                "deployment.environment=dev, service.name = living-room"
            )]),
            "living-room"
        );
        assert_eq!(
            named(&[
                (OTEL_SERVICE_NAME, "kitchen"),
                (OTEL_RESOURCE_ATTRIBUTES, "service.name=living-room"),
            ]),
            "kitchen"
        );
        assert_eq!(
            named(&[(OTEL_RESOURCE_ATTRIBUTES, "service.namespace=home")]),
            "moosicbox_server"
        );
    }

    #[test]
    fn empty_values_count_as_unset() {
        let config = config(&[
            (OTEL_SERVICE_NAME, ""),
            (OTEL_EXPORTER_OTLP_PROTOCOL, " "),
            (OTEL_TRACES_EXPORTER, ""),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(config.service_name, "moosicbox_server");
        assert_eq!(
            config.traces,
            exporter(
                OtlpProtocol::HttpProtobuf,
                "http://localhost:4318/v1/traces"
            )
        );
    }

    #[test]
    fn self_targets_are_matched_by_crate() {
        for target in [
            "opentelemetry",
            "opentelemetry_sdk",
            "opentelemetry_otlp::exporter",
            "h2::proto",
            "hyper_util::client",
            "tonic::transport",
            "reqwest::connect",
        ] {
            assert!(is_self_target(target), "{target}");
        }
        for target in ["moosicbox_server", "h2o", "hyperchad", "towers"] {
            assert!(!is_self_target(target), "{target}");
        }
    }

    #[test]
    fn self_events_are_filtered_out_including_ones_from_the_log_crate() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        use tracing_subscriber::layer::SubscriberExt as _;

        struct Count(Arc<AtomicUsize>);

        impl<S: tracing_core::Subscriber> Layer<S> for Count {
            fn on_event(&self, _event: &tracing_core::Event<'_>, _cx: Context<'_, S>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let count = Arc::new(AtomicUsize::new(0));
        let subscriber =
            tracing_subscriber::registry().with(Count(count.clone()).with_filter(NotSelf));

        let log_record = |target: &str| {
            tracing_log::format_trace(
                &log::Record::builder()
                    .level(log::Level::Info)
                    .target(target)
                    .args(format_args!("message"))
                    .build(),
            )
            .unwrap();
        };

        tracing_core::dispatcher::with_default(&subscriber.into(), || {
            log_record("reqwest::connect");
            log_record("opentelemetry_sdk::logs");
            assert_eq!(count.load(Ordering::SeqCst), 0);

            log_record("moosicbox_server");
            assert_eq!(count.load(Ordering::SeqCst), 1);
        });
    }

    #[test]
    fn builds_http_layers_without_a_collector() {
        let config = config(&[]).unwrap().unwrap();
        let otel = otel_layers::<tracing_subscriber::Registry>(&config).unwrap();
        assert_eq!(otel.layers.len(), 2);
        drop(otel);
    }
}
