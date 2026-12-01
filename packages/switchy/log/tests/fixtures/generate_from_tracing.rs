//! Generates switchy_log's fixtures from `tracing` 0.1.44, `tracing-subscriber` 0.3.23 and
//! `tracing-log` 0.2.0, once: the output BMUX's logs had before switchy_log replaced them.
//!
//! Build it as a binary crate named `fixtures` beside `scenarios.rs` and `log_scenarios.rs`
//! (`tracing-subscriber` with `fmt`, `ansi`, `env-filter`, `registry`, `std`, `tracing-log`,
//! the features BMUX built it with), run it from this directory, and commit what it writes.

use std::fmt::Write as _;
use std::io;
use std::sync::{Arc, Mutex};

use tracing_subscriber::filter::{Directive, EnvFilter, LevelFilter};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, Registry};

use tracing as api;

#[path = "log_scenarios.rs"]
mod log_scenarios;
#[path = "scenarios.rs"]
mod scenarios;

use scenarios::{CONFIGS, Config, DIRECTIVES, Shape, Sink};

/// Every record's timestamp, so fixtures do not depend on the clock.
struct Fixed;

impl FormatTime for Fixed {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        w.write_str("2026-12-01T00:00:00.000000Z")
    }
}

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Buffer {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

fn sink_layer<S>(sink: &Sink, buffer: Buffer) -> Box<dyn Layer<S> + Send + Sync>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    let layer = tracing_subscriber::fmt::layer()
        .with_timer(Fixed)
        .with_ansi(sink.ansi)
        .with_target(sink.target)
        .with_writer(move || buffer.clone());
    match sink.level {
        Some(level) => Box::new(layer.with_filter(level.parse::<LevelFilter>().unwrap())),
        None => Box::new(layer),
    }
}

fn run(config: &Config, scenario: impl FnOnce()) -> Vec<Buffer> {
    let buffers: Vec<Buffer> = config.sinks.iter().map(|_| Buffer::default()).collect();
    let filter = EnvFilter::new(config.directives);
    match config.shape {
        Shape::Listed => {
            let layers: Vec<_> = config
                .sinks
                .iter()
                .zip(&buffers)
                .map(|(sink, buffer)| sink_layer::<Registry>(sink, buffer.clone()))
                .collect();
            let subscriber = tracing_subscriber::registry().with(layers).with(filter);
            tracing::subscriber::with_default(subscriber, scenario);
        }
        Shape::Layered => {
            let [first, second] = config.sinks else {
                panic!("layered configurations have two sinks");
            };
            let subscriber = tracing_subscriber::registry().with(filter);
            let subscriber = subscriber.with(sink_layer(first, buffers[0].clone()));
            let subscriber = subscriber.with(sink_layer(second, buffers[1].clone()));
            tracing::subscriber::with_default(subscriber, scenario);
        }
    }
    buffers
}

fn main() {
    tracing_log::LogTracer::init().unwrap();

    let mut fmt = String::new();
    for config in CONFIGS {
        let buffers = run(config, || {
            scenarios::events();
            scenarios::spans();
            log_scenarios::log_records();
        });
        for (sink, buffer) in config.sinks.iter().zip(buffers) {
            writeln!(fmt, "=== {} / {}", config.name, sink.name).unwrap();
            fmt.push_str(&buffer.text());
        }
    }
    std::fs::write("fmt.txt", fmt).unwrap();

    let mut filter = String::new();
    for directives in DIRECTIVES {
        writeln!(filter, "=== {directives:?}").unwrap();
        for piece in directives.split(',').filter(|piece| !piece.is_empty()) {
            match piece.parse::<Directive>() {
                Ok(_) => writeln!(filter, "parse {piece:?} ok").unwrap(),
                Err(error) => writeln!(filter, "parse {piece:?} err {error}").unwrap(),
            }
        }
        let hint = EnvFilter::new(directives).max_level_hint();
        writeln!(filter, "max level {hint:?}").unwrap();
        let config = Config {
            name: "probe",
            directives,
            shape: Shape::Listed,
            sinks: &[Sink {
                name: "out",
                ansi: false,
                target: true,
                level: None,
            }],
        };
        let buffers = run(&config, scenarios::probe);
        filter.push_str(&buffers[0].text());
    }
    std::fs::write("filter.txt", filter).unwrap();
}
