//! Severity belongs to report data, never inferred from rendered wording.
use bmux_tui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum Role {
    Error,
    Warning,
    Candidate,
    Success,
    Heading,
    #[default]
    Context,
}

impl Role {
    const fn style(self) -> Style {
        let (color, bold) = match self {
            Self::Error => (Color::Rgb(245, 125, 140), true),
            Self::Warning => (Color::Rgb(240, 195, 105), true),
            Self::Candidate => (Color::Rgb(110, 205, 235), true),
            Self::Success => (Color::Rgb(120, 210, 155), true),
            Self::Heading => (Color::Rgb(210, 220, 235), true),
            Self::Context => (Color::Rgb(150, 160, 180), false),
        };
        let style = Style::new().fg(color);
        if bold {
            style.add_modifier(Modifier::BOLD)
        } else {
            style
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Row {
    pub role: Role,
    pub text: String,
}

impl Row {
    pub(super) fn line(&self) -> Line {
        Line::from_spans(vec![Span::styled(self.text.clone(), self.role.style())])
    }
}

#[derive(Default)]
pub(super) struct Document {
    pub rows: Vec<Row>,
    role: Role,
    pending: Vec<u8>,
}

impl Document {
    pub(super) fn role(&mut self, role: Role) {
        debug_assert!(self.pending.is_empty(), "severity must change between rows");
        self.role = role;
    }

    pub(super) fn render(&self, out: &mut impl Write, color: bool) -> io::Result<()> {
        render_rows(out, &self.rows, color)
    }
}

pub(super) fn render_rows(out: &mut impl Write, rows: &[Row], color: bool) -> io::Result<()> {
    use bmux_tui::{ansi::write_ansi_inline_frame, buffer::Buffer, geometry::Rect};
    for row in rows {
        if !color {
            writeln!(out, "{}", row.text)?;
            continue;
        }
        let line = row.line();
        let Ok(width) = u16::try_from(line.width().max(1)) else {
            writeln!(out, "{}", row.text)?;
            continue;
        };
        let area = Rect::new(0, 0, width, 1);
        let mut buffer = Buffer::empty(area);
        buffer.write_line(area, &line);
        write_ansi_inline_frame(out, &buffer)?;
    }
    Ok(())
}

impl Write for Document {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for byte in bytes {
            if *byte == b'\n' {
                let text = String::from_utf8(std::mem::take(&mut self.pending))
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                self.rows.push(Row {
                    role: self.role,
                    text,
                });
            } else {
                self.pending.push(*byte);
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_does_not_depend_on_english_prefixes() {
        let row = Row {
            role: Role::Error,
            text: "arbitrary changed wording".into(),
        };
        let line = row.line();
        assert_eq!(
            line,
            Line::from_spans(vec![Span::styled(
                "arbitrary changed wording",
                Role::Error.style()
            )])
        );
        assert_ne!(Role::Error.style(), Role::Context.style());
        assert_ne!(Role::Warning.style(), Role::Error.style());
        let mut output = Vec::new();
        render_rows(&mut output, &[row], true).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("38;2;245;125;140"), "{output:?}");
    }
}
