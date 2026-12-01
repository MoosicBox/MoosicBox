//! switchy_log against the output `tracing-subscriber` 0.3.23 gave for the same scenarios
//! (`fixtures/generate_from_tracing.rs` wrote `fixtures/*.txt` once, from tracing 0.1.44).
//!
//! The scenarios run three ways: through switchy_log's macros, through `tracing`'s macros
//! and the [`TracingBridge`], and (records of the `log` crate) through the [`LogBridge`].

use std::io;
use std::sync::{Arc, Mutex, Once};

use switchy_log::LevelFilter;
use switchy_log::filter::Filter;
use switchy_log::fmt::{FmtLayer, FormatTime};
use switchy_log::log_bridge::LogBridge;
use switchy_log::registry::{Layer, Registry};
use switchy_log::tracing_bridge::TracingBridge;

use switchy_log as api;

#[path = "fixtures/log_scenarios.rs"]
mod log_scenarios;
#[path = "fixtures/scenarios.rs"]
mod scenarios;
#[path = "fixtures/value_scenarios.rs"]
mod value_scenarios;

/// The scenarios again, written with `tracing`.
#[path = "fixtures"]
mod via_tracing {
    use tracing as api;

    // The same file again on purpose, its `api` now `tracing`. Only the scenarios run this
    // way; the configurations come from the first copy.
    #[allow(dead_code, clippy::duplicate_mod)]
    #[path = "scenarios.rs"]
    pub mod scenarios;
}

use scenarios::{CONFIGS, DIRECTIVES, PROBE, Shape, Sink};
use value_scenarios::{PATTERNS, VALUES};

struct Fixed;

impl FormatTime for Fixed {
    fn format_time(&self, out: &mut String) {
        out.push_str("2026-12-01T00:00:00.000000Z");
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

fn bridges() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        LogBridge::init().unwrap();
        TracingBridge::init().unwrap();
    });
}

/// Runs `scenario` with `directives` and `sinks`; what each sink wrote.
fn run(directives: &str, shape: Shape, sinks: &[Sink], scenario: impl FnOnce()) -> Vec<Buffer> {
    bridges();
    let buffers: Vec<Buffer> = sinks.iter().map(|_| Buffer::default()).collect();
    let layers = sinks
        .iter()
        .zip(&buffers)
        .map(|(sink, buffer): (&Sink, &Buffer)| {
            let buffer = buffer.clone();
            let layer = FmtLayer::new(move || buffer.clone())
                .with_timer(Fixed)
                .with_ansi(sink.ansi)
                .with_target(sink.target)
                .with_level(
                    sink.level
                        .map_or(LevelFilter::TRACE, |level| level.parse().unwrap()),
                );
            Box::new(layer) as Box<dyn Layer>
        })
        .collect();
    // Both shapes give their sinks spans and records in the order listed.
    let (Shape::Listed | Shape::Layered) = shape;
    switchy_log::with_default(Registry::new(Filter::new(directives), layers), scenario);
    buffers
}

/// The fixture's sections: `=== name` lines, then the text up to the next one.
fn sections(fixture: &str) -> Vec<(&str, String)> {
    let mut sections: Vec<(&str, String)> = Vec::new();
    for line in fixture.split_inclusive('\n') {
        if let Some(name) = line.strip_prefix("=== ") {
            sections.push((name.trim_end_matches('\n'), String::new()));
        } else {
            sections.last_mut().unwrap().1.push_str(line);
        }
    }
    sections
}

fn compare(name: &str, actual: &str, expected: &str) {
    if actual != expected {
        let line = actual
            .lines()
            .zip(expected.lines())
            .position(|(a, e)| a != e)
            .unwrap_or_else(|| actual.lines().count().min(expected.lines().count()));
        panic!(
            "{name}: first difference at line {}\n  actual: {:?}\nexpected: {:?}",
            line + 1,
            actual.lines().nth(line),
            expected.lines().nth(line),
        );
    }
}

fn check_formatting(scenario: impl Fn(), adjust: impl Fn(&str) -> String) {
    let expected = sections(include_str!("fixtures/fmt.txt"));
    let mut index = 0;
    for config in CONFIGS {
        let buffers = run(config.directives, config.shape, config.sinks, &scenario);
        for (sink, buffer) in config.sinks.iter().zip(buffers) {
            let (name, text) = &expected[index];
            assert_eq!(*name, format!("{} / {}", config.name, sink.name));
            compare(name, &buffer.text(), &adjust(text));
            index += 1;
        }
    }
    assert_eq!(index, expected.len());
}

#[test]
fn formatting_matches_the_fixture() {
    check_formatting(
        || {
            scenarios::events();
            scenarios::spans();
            log_scenarios::log_records();
        },
        str::to_owned,
    );
}

#[test]
fn tracing_events_through_the_bridge_match_the_fixture() {
    check_formatting(
        || {
            via_tracing::scenarios::events();
            via_tracing::scenarios::spans();
            log_scenarios::log_records();
        },
        |text| text.replace("fixtures::scenarios", "fixtures::via_tracing::scenarios"),
    );
}

#[test]
fn filtering_matches_the_fixture() {
    let expected = sections(include_str!("fixtures/filter.txt"));
    assert_eq!(expected.len(), DIRECTIVES.len());
    for (directives, (name, text)) in DIRECTIVES.iter().zip(&expected) {
        assert_eq!(*name, format!("{directives:?}"));
        let mut actual = String::new();
        for piece in directives.split(',').filter(|piece| !piece.is_empty()) {
            match switchy_log::filter::Directive::parse(piece) {
                Ok(_) => actual.push_str(&format!("parse {piece:?} ok\n")),
                Err(error) => actual.push_str(&format!("parse {piece:?} err {error}\n")),
            }
        }
        let hint = Filter::new(directives).max_level();
        actual.push_str(&format!("max level Some({hint:?})\n"));
        actual.push_str(&run(directives, Shape::Listed, &[PROBE], scenarios::probe)[0].text());
        compare(name, &actual, text);
    }
}

#[test]
fn field_values_match_as_the_fixture_does() {
    let expected = sections(include_str!("fixtures/value_match.txt"));
    let written = PATTERNS.iter().map(|pattern| {
        (
            pattern.to_string(),
            VALUES.iter().map(ToString::to_string).collect(),
        )
    });
    let cases: Vec<(String, Vec<String>)> = written.chain(value_scenarios::generated()).collect();
    assert_eq!(expected.len(), cases.len());
    for ((pattern, values), (name, text)) in cases.iter().zip(&expected) {
        let directives = value_scenarios::directive(pattern);
        assert_eq!(*name, format!("{directives:?}"));
        let mut actual = String::new();
        for piece in directives.split(',').filter(|piece| !piece.is_empty()) {
            match switchy_log::filter::Directive::parse(piece) {
                Ok(_) => actual.push_str(&format!("parse {piece:?} ok\n")),
                Err(error) => actual.push_str(&format!("parse {piece:?} err {error}\n")),
            }
        }
        for value in values {
            let buffers = run(&directives, Shape::Listed, &[PROBE], || {
                value_scenarios::probe(value);
            });
            let forms = value_scenarios::forms(&buffers[0].text());
            actual.push_str(&format!("{value:?}:{forms}\n"));
        }
        compare(name, &actual, text);
    }
}
