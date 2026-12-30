//! Subpicture units: their control sequences and coded lines.

/// What a control sequence changes about the display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Shows the subpicture, even when subtitles are off if `forced`.
    Show {
        forced: bool,
    },
    Hide,
    /// The disc's colour for each of the four pixel values.
    Colors([u8; 4]),
    /// The opacity of each pixel value, 0 to 15.
    Opacity([u8; 4]),
    Area(Area),
    /// Where the lines of the upper and the lower field start in the unit.
    Lines([usize; 2]),
}

/// The area a subpicture covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// The four nibbles of two bytes, which stand for pixel values 3 to 0.
const fn nibbles([high, low]: [u8; 2]) -> [u8; 4] {
    [low & 15, low >> 4, high & 15, high >> 4]
}

/// Two numbers of 12 bits each.
fn pair([a, b, c]: [u8; 3]) -> (u32, u32) {
    let [a, b, c] = [a, b, c].map(u32::from);
    (a << 4 | b >> 4, (b & 15) << 8 | c)
}

/// The 16-bit number at `at`.
fn number(unit: &[u8], at: usize) -> Option<usize> {
    let bytes = unit.get(at..)?.first_chunk()?;
    Some(u16::from_be_bytes(*bytes).into())
}

/// The next control sequence and what follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sequence {
    /// When it is carried out after the unit's time, in ticks of 1024/90000 s.
    pub delay: u16,
    pub commands: Vec<Command>,
    /// Where the next sequence starts; `None` after the last.
    pub next: Option<usize>,
}

impl Sequence {
    /// Reads the sequence at `at`; `None` if it is cut or has an unknown command.
    pub fn read(unit: &[u8], at: usize) -> Option<Self> {
        let delay = u16::try_from(number(unit, at)?).ok()?;
        // The last one points to itself. One that points back would never end.
        let next = Some(number(unit, at + 2)?).filter(|&next| next > at);
        let mut rest = unit.get(at + 4..)?;
        let mut commands = vec![];
        loop {
            let (&code, content) = rest.split_first()?;
            let size = match code {
                0x00..=0x02 => 0,
                0x03 | 0x04 => 2,
                0x05 => 6,
                0x06 => 4,
                // Other colours for parts of the area, which are left as they are: discs
                // use it for karaoke, if at all. Its size counts itself.
                0x07 => number(content, 0)?,
                0xff => break,
                _ => return None,
            };
            let (content, after) = content.split_at_checked(size)?;
            rest = after;
            match (code, content) {
                (0x00 | 0x01, _) => commands.push(Command::Show { forced: code == 0 }),
                (0x02, _) => commands.push(Command::Hide),
                (0x03, &[a, b]) => commands.push(Command::Colors(nibbles([a, b]))),
                (0x04, &[a, b]) => commands.push(Command::Opacity(nibbles([a, b]))),
                (0x05, _) => {
                    let (columns, rows) = content.split_first_chunk()?;
                    let (left, right) = pair(*columns);
                    let (top, bottom) = pair(*rows.first_chunk()?);
                    commands.push(Command::Area(Area {
                        x: left,
                        y: top,
                        width: (right + 1).checked_sub(left)?,
                        height: (bottom + 1).checked_sub(top)?,
                    }));
                }
                (0x06, _) => {
                    commands.push(Command::Lines([number(content, 0)?, number(content, 2)?]));
                }
                _ => {}
            }
        }
        Some(Self {
            delay,
            commands,
            next,
        })
    }
}

/// Reads four bits at a time.
struct Nibbles<'a> {
    data: &'a [u8],
    /// In nibbles.
    at: usize,
}

impl Nibbles<'_> {
    fn read(&mut self) -> Option<u16> {
        let byte = u16::from(*self.data.get(self.at / 2)?);
        self.at += 1;
        Some(if self.at % 2 == 1 {
            byte >> 4
        } else {
            byte & 15
        })
    }

    /// A pixel value and how many pixels have it; none if they fill the line.
    fn run(&mut self) -> Option<(u8, usize)> {
        let mut code = 0;
        // Codes of 4, 8, 12 and 16 bits; each start of zeros makes them longer.
        for least in [0x4, 0x10, 0x40, 0] {
            code = code << 4 | self.read()?;
            if code >= least {
                break;
            }
        }
        let [_, low] = code.to_be_bytes();
        Some((low & 3, usize::from(code >> 2)))
    }
}

/// The pixel values (0 to 3) of a subpicture whose fields start at `lines` in the data
/// `unit`. Pixels missing from the data are 0, which is the background.
pub fn decode_lines(unit: &[u8], lines: [usize; 2], width: usize, height: usize) -> Vec<u8> {
    let mut indices = vec![0; width * height];
    for (field, start) in lines.into_iter().enumerate() {
        let mut nibbles = Nibbles {
            data: unit.get(start..).unwrap_or_default(),
            at: 0,
        };
        'field: for line in indices.chunks_exact_mut(width).skip(field).step_by(2) {
            let mut rest = line;
            while !rest.is_empty() {
                let Some((value, run)) = nibbles.run() else {
                    break 'field;
                };
                let run = if run == 0 {
                    rest.len()
                } else {
                    run.min(rest.len())
                };
                let (filled, after) = rest.split_at_mut(run);
                filled.fill(value);
                rest = after;
            }
            // Every line starts with a whole byte.
            nibbles.at = nibbles.at.next_multiple_of(2);
        }
    }
    indices
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn runs_of_every_length() {
        // 3 of 1 in 4 bits, 4 of 2 in 8 bits, 17 of 3 in 12 bits, 64 of 1 in 16 bits, and the
        // rest of the line of 2.
        let data = [0xd1, 0x20, 0x47, 0x01, 0x01, 0x00, 0x02];
        let line = decode_lines(&data, [0, 7], 100, 1);
        let runs: Vec<_> = line
            .chunk_by(|a, b| a == b)
            .map(|run| (run[0], run.len()))
            .collect();
        assert_eq!(runs, [(1, 3), (2, 4), (3, 17), (1, 64), (2, 12)]);
    }

    #[test]
    fn fields_take_turns_and_lines_start_with_bytes() {
        // Lines of 3 pixels in one code of 4 bits each.
        let data = [0xd0, 0xe0, 0xf0];
        let indices = decode_lines(&data, [0, 2], 3, 4);
        assert_eq!(indices, [1, 1, 1, 3, 3, 3, 2, 2, 2, 0, 0, 0]);
        assert_eq!(decode_lines(&data, [9, 9], 3, 1), [0; 3]);
    }

    #[test]
    fn control_sequences() {
        let bytes = [
            0, 5, 0, 24, 0x03, 0x32, 0x10, 0x04, 0x0f, 0xf0, 0x05, 0x01, 0x00, 0x1f, 0x02, 0x00,
            0x21, 0x06, 0, 4, 0, 9, 0x01, 0xff, 0, 9, 0, 24, 0x02, 0xff,
        ];
        let first = Sequence::read(&bytes, 0).unwrap();
        assert_eq!((first.delay, first.next), (5, Some(24)));
        let area = Area {
            x: 16,
            y: 32,
            width: 16,
            height: 2,
        };
        assert_eq!(
            first.commands,
            [
                Command::Colors([0, 1, 2, 3]),
                Command::Opacity([0, 15, 15, 0]),
                Command::Area(area),
                Command::Lines([4, 9]),
                Command::Show { forced: false },
            ]
        );
        let last = Sequence::read(&bytes, 24).unwrap();
        assert_eq!((last.next, last.commands), (None, vec![Command::Hide]));
        for cut in 0..24 {
            assert_eq!(Sequence::read(&bytes[..cut], 0), None);
        }
    }
}
