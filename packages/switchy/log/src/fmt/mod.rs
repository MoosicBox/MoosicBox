//! Records as lines of text:
//! `2026-12-01T09:30:00.123456Z  INFO span{a=1}:target: message key=value`.
//!
//! Lines have the timestamp (UTC, microseconds), the level padded to five columns, the
//! spans the event is in (outermost first, each with its fields), the target (optional),
//! the message and the remaining fields. Strings are quoted (`name="x"`), `%` values shown
//! through `Display`, other values through `Debug`. Messages and errors have control
//! characters escaped (`\x1b`). With ANSI on, timestamps, targets and separators are dimmed,
//! levels coloured, span names bold and field names italic.

mod format;
mod time;

use std::cell::RefCell;
use std::io::{self, Write as _};

use crate::dispatch::Event;
use crate::field::Fields;
use crate::level::LevelFilter;
use crate::registry::{Layer, Scope};
use crate::span::SpanData;
pub use time::{Clock, FormatTime, SystemTime};

/// Where formatted lines go. Each call receives one whole line, newline included.
pub trait MakeWriter: Send + Sync + 'static {
    /// Writes one record.
    ///
    /// # Errors
    ///
    /// Whatever writing failed with; the layer drops the record.
    fn write_record(&self, record: &[u8]) -> io::Result<()>;
}

/// The process's standard error.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stderr;

impl MakeWriter for Stderr {
    fn write_record(&self, record: &[u8]) -> io::Result<()> {
        io::stderr().write_all(record)
    }
}

/// Standard output through `print!`, which the test harness captures per test.
#[derive(Debug, Clone, Copy, Default)]
pub struct TestWriter;

impl MakeWriter for TestWriter {
    fn write_record(&self, record: &[u8]) -> io::Result<()> {
        print!("{}", String::from_utf8_lossy(record));
        Ok(())
    }
}

/// A function making a writer per record.
impl<F, W> MakeWriter for F
where
    F: Fn() -> W + Send + Sync + 'static,
    W: io::Write,
{
    fn write_record(&self, record: &[u8]) -> io::Result<()> {
        self().write_all(record)
    }
}

/// A span's fields as text, shared by every text layer: the first layer to see the span
/// writes them (in its ANSI mode), and every layer that sees a later record appends it.
struct FormattedFields {
    text: String,
    ansi: bool,
}

/// Writes records as text lines to a [`MakeWriter`].
pub struct FmtLayer {
    writer: Box<dyn MakeWriter>,
    timer: Box<dyn FormatTime>,
    ansi: bool,
    display_target: bool,
    level: LevelFilter,
}

impl FmtLayer {
    /// Lines to `writer`, without ANSI, with targets, at every level.
    #[must_use]
    pub fn new(writer: impl MakeWriter) -> Self {
        Self {
            writer: Box::new(writer),
            timer: Box::new(SystemTime),
            ansi: false,
            display_target: true,
            level: LevelFilter::TRACE,
        }
    }

    /// Whether to colour and style the lines with ANSI escapes.
    #[must_use]
    pub const fn with_ansi(mut self, ansi: bool) -> Self {
        self.ansi = ansi;
        self
    }

    /// Whether lines show the record's target.
    #[must_use]
    pub const fn with_target(mut self, display_target: bool) -> Self {
        self.display_target = display_target;
        self
    }

    /// Only records at or below `level` (spans too: others are left out of the scope).
    #[must_use]
    pub const fn with_level(mut self, level: LevelFilter) -> Self {
        self.level = level;
        self
    }

    /// Where timestamps come from.
    #[must_use]
    pub fn with_timer(mut self, timer: impl FormatTime) -> Self {
        self.timer = Box::new(timer);
        self
    }

    fn write_event(&self, out: &mut String, event: &Event<'_>, scope: Scope<'_>) {
        self.format_event(out, event, scope);
        // Failed writes are dropped: there is nowhere to report them.
        let _ = self.writer.write_record(out.as_bytes());
    }

    fn format_event(&self, out: &mut String, event: &Event<'_>, scope: Scope<'_>) {
        let style = format::Style::new(self.ansi);
        style.dimmed_with(out, |out| self.timer.format_time(out));
        out.push(' ');
        style.level(out, event.metadata().level());
        out.push(' ');
        let mut any_span = false;
        let _ = scope.from_root(|span| {
            style.bold(out, span.metadata().name());
            if let Some(fields) = span.extensions().get::<FormattedFields>()
                && !fields.text.is_empty()
            {
                style.bold(out, "{");
                out.push_str(&fields.text);
                style.bold(out, "}");
            }
            style.dimmed(out, ":");
            any_span = true;
            Ok::<(), ()>(())
        });
        if any_span {
            out.push(' ');
        }
        if self.display_target {
            style.dimmed(out, event.metadata().target());
            style.dimmed(out, ":");
            out.push(' ');
        }
        event
            .fields()
            .record(&mut format::FieldWriter::new(out, style, true));
        out.push('\n');
    }
}

impl Layer for FmtLayer {
    fn level(&self) -> LevelFilter {
        self.level
    }

    fn on_new_span(&self, span: &SpanData, fields: &dyn Fields) {
        let mut extensions = span.extensions();
        if extensions.get::<FormattedFields>().is_none() {
            let mut text = String::new();
            fields.record(&mut format::FieldWriter::new(
                &mut text,
                format::Style::new(self.ansi),
                true,
            ));
            extensions.insert(FormattedFields {
                text,
                ansi: self.ansi,
            });
        }
    }

    fn on_record(&self, span: &SpanData, fields: &dyn Fields) {
        let mut extensions = span.extensions();
        if let Some(formatted) = extensions.get_mut::<FormattedFields>() {
            if !formatted.text.is_empty() {
                formatted.text.push(' ');
            }
            let style = format::Style::new(formatted.ansi);
            fields.record(&mut format::FieldWriter::new(
                &mut formatted.text,
                style,
                true,
            ));
            return;
        }
        let mut text = String::new();
        fields.record(&mut format::FieldWriter::new(
            &mut text,
            format::Style::new(self.ansi),
            true,
        ));
        extensions.insert(FormattedFields {
            text,
            ansi: self.ansi,
        });
    }

    fn on_event(&self, event: &Event<'_>, scope: Scope<'_>) {
        thread_local! {
            static LINE: RefCell<String> = const { RefCell::new(String::new()) };
        }
        LINE.with(|line| {
            // A record written while formatting another (a `Debug` impl that logs) gets its
            // own buffer.
            match line.try_borrow_mut() {
                Ok(mut line) => {
                    self.write_event(&mut line, event, scope);
                    line.clear();
                }
                Err(_) => self.write_event(&mut String::new(), event, scope),
            }
        });
    }
}
