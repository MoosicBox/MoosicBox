//! ANSI styles and the field writer.

use std::fmt::{self, Write as _};

use crate::field::{Field, Visit};
use crate::level::Level;

/// Styles text with ANSI escapes, or leaves it plain.
#[derive(Clone, Copy)]
pub(super) struct Style {
    ansi: bool,
}

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIMMED: &str = "\x1b[2m";
const ITALIC: &str = "\x1b[3m";

impl Style {
    pub(super) const fn new(ansi: bool) -> Self {
        Self { ansi }
    }

    fn paint(self, out: &mut String, code: &str, text: &str) {
        if self.ansi {
            out.push_str(code);
            out.push_str(text);
            out.push_str(RESET);
        } else {
            out.push_str(text);
        }
    }

    pub(super) fn bold(self, out: &mut String, text: &str) {
        self.paint(out, BOLD, text);
    }

    pub(super) fn dimmed(self, out: &mut String, text: &str) {
        self.paint(out, DIMMED, text);
    }

    fn italic(self, out: &mut String, text: &str) {
        self.paint(out, ITALIC, text);
    }

    /// Dims whatever `write` appends.
    pub(super) fn dimmed_with(self, out: &mut String, write: impl FnOnce(&mut String)) {
        if self.ansi {
            out.push_str(DIMMED);
            write(out);
            out.push_str(RESET);
        } else {
            write(out);
        }
    }

    /// The level in five columns, coloured by importance.
    pub(super) fn level(self, out: &mut String, level: Level) {
        let (text, colour) = match level {
            Level::TRACE => ("TRACE", "\x1b[35m"),
            Level::DEBUG => ("DEBUG", "\x1b[34m"),
            Level::INFO => (" INFO", "\x1b[32m"),
            Level::WARN => (" WARN", "\x1b[33m"),
            _ => ("ERROR", "\x1b[31m"),
        };
        self.paint(out, colour, text);
    }
}

/// Writes through to `inner`, escaping characters a terminal would act on.
struct Escaping<'a, 'b>(&'a mut fmt::Formatter<'b>);

impl fmt::Write for Escaping<'_, '_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for c in text.chars() {
            match c {
                '\x1b' => self.0.write_str("\\x1b")?,
                '\x07' => self.0.write_str("\\x07")?,
                '\x08' => self.0.write_str("\\x08")?,
                '\x0c' => self.0.write_str("\\x0c")?,
                '\x7f' => self.0.write_str("\\x7f")?,
                '\u{80}'..='\u{9f}' => write!(self.0, "\\u{{{:x}}}", u32::from(c))?,
                c => self.0.write_char(c)?,
            }
        }
        Ok(())
    }
}

/// A value whose text is escaped as it is written.
struct Escaped<T>(T);

impl<T: fmt::Debug> fmt::Debug for Escaped<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(Escaping(f), "{:?}", self.0)
    }
}

impl<T: fmt::Display> fmt::Display for Escaped<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(Escaping(f), "{}", self.0)
    }
}

/// `[error, its source, ...]`, each escaped.
struct SourceList<'a>(&'a (dyn std::error::Error + 'static));

impl fmt::Display for SourceList<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut list = f.debug_list();
        let mut error = Some(self.0);
        while let Some(current) = error {
            list.entry(&Escaped(format_args!("{current}")));
            error = current.source();
        }
        list.finish()
    }
}

/// Writes fields as `message name=value ...`.
pub(super) struct FieldWriter<'a> {
    out: &'a mut String,
    style: Style,
    empty: bool,
}

impl<'a> FieldWriter<'a> {
    /// `empty`: nothing written yet, so the first field needs no separating space.
    pub(super) const fn new(out: &'a mut String, style: Style, empty: bool) -> Self {
        Self { out, style, empty }
    }

    fn named(&mut self, name: &str, value: &dyn fmt::Debug) {
        self.style.italic(self.out, name);
        self.style.dimmed(self.out, "=");
        let _ = write!(self.out, "{value:?}");
    }
}

impl Visit for FieldWriter<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.record_debug(field, &format_args!("{value}"));
        } else {
            self.record_debug(field, &value);
        }
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        let name = field.name();
        match value.source() {
            Some(source) => {
                let mut sources = String::new();
                self.style.italic(&mut sources, name);
                self.style.italic(&mut sources, ".sources");
                self.style.dimmed(&mut sources, "=");
                self.record_debug(
                    field,
                    &format_args!("{} {sources}{}", Escaped(value), SourceList(source)),
                );
            }
            None => self.record_debug(field, &format_args!("{}", Escaped(value))),
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let name = field.name();
        // Bridged `log` records carry their metadata as `log.*` fields; the line shows it.
        if name.starts_with("log.") {
            return;
        }
        if self.empty {
            self.empty = false;
        } else {
            self.out.push(' ');
        }
        match name {
            "message" => {
                let _ = write!(self.out, "{:?}", Escaped(value));
            }
            name => self.named(name.strip_prefix("r#").unwrap_or(name), value),
        }
    }
}
