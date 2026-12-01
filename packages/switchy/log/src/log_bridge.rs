//! Between `switchy_log` and the `log` crate, in both directions.
//!
//! [`LogBridge`] sends `log` records to `switchy_log`'s subscriber, as events with the record's
//! target and level, the message as `message`, and the record's own metadata as `log.target`,
//! `log.module_path`, `log.file` and `log.line` fields (text layers leave those out).
//! Without a `switchy_log` subscriber, `switchy_log`'s own events go to the `log` crate's logger.

use std::fmt::{self, Write as _};

use crate::dispatch;
use crate::field::{Field, Fields, Value, ValueSet, Visit};
use crate::level::{Level, LevelFilter};
use crate::metadata::{Kind, Metadata};

const FIELDS: &[&str] = &[
    "message",
    "log.target",
    "log.module_path",
    "log.file",
    "log.line",
];

const fn from_log(level: log::Level) -> Level {
    match level {
        log::Level::Error => Level::ERROR,
        log::Level::Warn => Level::WARN,
        log::Level::Info => Level::INFO,
        log::Level::Debug => Level::DEBUG,
        log::Level::Trace => Level::TRACE,
    }
}

const fn to_log(level: Level) -> log::Level {
    match level {
        Level::ERROR => log::Level::Error,
        Level::WARN => log::Level::Warn,
        Level::INFO => log::Level::Info,
        Level::DEBUG => log::Level::Debug,
        _ => log::Level::Trace,
    }
}

fn to_log_filter(filter: LevelFilter) -> log::LevelFilter {
    filter.into_level().map_or(log::LevelFilter::Off, |level| {
        to_log(level).to_level_filter()
    })
}

/// The `log` crate's logger, sending records to `switchy_log`'s subscriber.
#[derive(Debug, Clone, Copy, Default)]
pub struct LogBridge;

impl LogBridge {
    /// Installs the bridge as the `log` crate's logger, passing records as verbose as the
    /// current subscriber could want.
    ///
    /// # Errors
    ///
    /// The `log` crate already has a logger.
    pub fn init() -> Result<(), log::SetLoggerError> {
        log::set_logger(&Self)?;
        log::set_max_level(to_log_filter(dispatch::max_level()));
        Ok(())
    }
}

impl log::Log for LogBridge {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        let level = from_log(metadata.level());
        dispatch::level_enabled(level)
            && dispatch::enabled(&Metadata::new(
                "log event",
                metadata.target(),
                level,
                None,
                None,
                None,
                FIELDS,
                Kind::Event,
            ))
    }

    fn log(&self, record: &log::Record<'_>) {
        let level = from_log(record.level());
        let metadata = Metadata::new(
            "log event",
            record.target(),
            level,
            record.module_path(),
            record.file(),
            record.line(),
            FIELDS,
            Kind::Event,
        );
        if !(dispatch::level_enabled(level) && dispatch::enabled(&metadata)) {
            return;
        }
        let target = record.target();
        let module_path = record.module_path();
        let file = record.file();
        let line = record.line();
        let values: [&dyn Value; 5] = [record.args(), &target, &module_path, &file, &line];
        dispatch::event(&metadata, &ValueSet::new(FIELDS, &values));
    }

    fn flush(&self) {}
}

/// Whether the `log` crate's logger wants a record like this (no `switchy_log` subscriber).
pub(crate) fn forward_enabled(metadata: &Metadata<'_>) -> bool {
    let level = to_log(metadata.level());
    level <= log::max_level()
        && log::logger().enabled(
            &log::Metadata::builder()
                .level(level)
                .target(metadata.target())
                .build(),
        )
}

/// Sends an event to the `log` crate's logger: the message, then `name=value` per field.
pub(crate) fn forward(metadata: &Metadata<'_>, fields: &dyn Fields) {
    struct Text(String);
    impl Visit for Text {
        fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            let _ = if field.name() == "message" {
                write!(self.0, "{value:?}")
            } else {
                write!(self.0, "{field}={value:?}")
            };
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            if field.name() == "message" {
                self.record_debug(field, &format_args!("{value}"));
            } else {
                self.record_debug(field, &value);
            }
        }
    }
    let mut text = Text(String::new());
    fields.record(&mut text);
    log::logger().log(
        &log::Record::builder()
            .args(format_args!("{}", text.0))
            .level(to_log(metadata.level()))
            .target(metadata.target())
            .module_path(metadata.module_path())
            .file(metadata.file())
            .line(metadata.line())
            .build(),
    );
}
