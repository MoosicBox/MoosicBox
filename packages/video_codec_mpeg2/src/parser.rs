//! Finding start codes, and cutting an elementary stream into access units.

use std::collections::VecDeque;

use moosicbox_video_pipeline_models::Timestamp;

pub const PICTURE_START: u8 = 0x00;
pub const FIRST_SLICE: u8 = 0x01;
pub const LAST_SLICE: u8 = 0xaf;
pub const SEQUENCE_HEADER: u8 = 0xb3;
pub const EXTENSION_START: u8 = 0xb5;
pub const SEQUENCE_END: u8 = 0xb7;
pub const GROUP_START: u8 = 0xb8;

/// Where the next start code prefix (`00 00 01`) at or after `from` begins.
fn find_prefix(data: &[u8], from: usize) -> Option<usize> {
    let mut at = from;
    while let Some(&[a, b, c]) = data.get(at..).and_then(|rest| rest.first_chunk::<3>()) {
        if c > 1 {
            at += 3;
        } else if a == 0 && b == 0 && c == 1 {
            return Some(at);
        } else {
            at += 1;
        }
    }
    None
}

/// Every start code in `data` with the bytes up to the next one.
pub fn units(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut next = find_prefix(data, 0);
    core::iter::from_fn(move || {
        let start = next? + 3;
        let &code = data.get(start)?;
        next = find_prefix(data, start + 1);
        Some((code, &data[start + 1..next.unwrap_or(data.len())]))
    })
}

/// One coded picture (a frame or a single field) with the headers before it: what
/// [`crate::Mpeg2Decoder::send`] takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessUnit {
    /// The bytes, from the first header's start code.
    pub data: Vec<u8>,
    /// The timestamp that belongs to this picture, if one was given.
    pub pts: Option<Timestamp>,
}

/// Cuts a raw MPEG-1/2 video elementary stream, arriving in pieces of any size, into access
/// units.
///
/// Containers that keep pictures apart (Matroska) do not need it; program and transport
/// streams, and `.m2v` files, do.
///
/// ```rust
/// use moosicbox_video_codec_mpeg2::ElementaryStreamParser;
///
/// let mut parser = ElementaryStreamParser::new();
/// parser.push(&[0, 0, 1, 0x00, 0x00, 0x0f, 0xff, 0xf8, 0, 0, 1], None);
/// parser.push(&[0x01, 0x12, 0x34], None);
/// assert_eq!(parser.next_unit(), None);
/// parser.finish();
/// assert_eq!(parser.next_unit().unwrap().data.len(), 14);
/// ```
#[derive(Debug, Default)]
pub struct ElementaryStreamParser {
    /// The unit being gathered, from its first start code.
    pending: Vec<u8>,
    /// How far `pending` has been searched for start codes.
    searched: usize,
    /// Whether `pending` holds a picture's slices, so that the next header starts a new unit.
    has_slices: bool,
    /// Where the unit's picture starts in `pending`.
    picture: Option<usize>,
    /// The stream position of `pending`'s first byte.
    position: u64,
    /// Timestamps with the position they were given at.
    timestamps: VecDeque<(u64, Timestamp)>,
    ready: VecDeque<AccessUnit>,
}

impl ElementaryStreamParser {
    /// A unit longer than this is cut: no level allows pictures half as large, so it is not
    /// video.
    const MAX_UNIT: usize = 32 << 20;

    /// A parser at the start of a stream.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the next bytes of the stream. `pts` belongs to the first picture that starts in
    /// them, as in a PES packet.
    pub fn push(&mut self, data: &[u8], pts: Option<Timestamp>) {
        if let Some(pts) = pts {
            let at = self.position + self.pending.len() as u64;
            self.timestamps.push_back((at, pts));
        }
        self.pending.extend_from_slice(data);

        while let Some(at) = find_prefix(&self.pending, self.searched) {
            let Some(&code) = self.pending.get(at + 3) else {
                // The code itself is still to come.
                self.searched = at;
                self.limit();
                return;
            };
            self.searched = at + 4;
            match code {
                PICTURE_START | SEQUENCE_HEADER | GROUP_START => {
                    if self.has_slices {
                        self.cut(at);
                    }
                    if code == PICTURE_START {
                        self.picture = Some(self.searched - 4);
                    }
                }
                FIRST_SLICE..=LAST_SLICE => self.has_slices = self.picture.is_some(),
                _ => {}
            }
        }
        // A prefix may be split across pushes.
        self.searched = self.searched.max(self.pending.len().saturating_sub(2));
        self.limit();
    }

    fn limit(&mut self) {
        if self.pending.len() > Self::MAX_UNIT {
            self.cut(self.pending.len());
        }
    }

    /// Emits the first `end` pending bytes as a unit.
    fn cut(&mut self, end: usize) {
        let rest = self.pending.split_off(end);
        let data = std::mem::replace(&mut self.pending, rest);
        let mut pts = None;
        if let Some(picture) = self.picture {
            let start = self.position + picture as u64;
            while let Some((_, given)) = self.timestamps.pop_front_if(|(at, _)| *at <= start) {
                pts = Some(given);
            }
            self.ready.push_back(AccessUnit { data, pts });
        }
        self.position += end as u64;
        self.searched = self.searched.saturating_sub(end);
        self.has_slices = false;
        self.picture = None;
    }

    /// The next complete access unit, or `None` until more of the stream is pushed.
    pub fn next_unit(&mut self) -> Option<AccessUnit> {
        self.ready.pop_front()
    }

    /// Ends the stream: what is pending becomes the last unit.
    pub fn finish(&mut self) {
        self.cut(self.pending.len());
    }

    /// Forgets everything, for a seek.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moosicbox_video_pipeline_models::Rational;
    use pretty_assertions::assert_eq;

    fn unit(code: u8, payload: &[u8]) -> Vec<u8> {
        [&[0, 0, 1, code], payload].concat()
    }

    fn at(ticks: i64) -> Timestamp {
        Timestamp::new(ticks, Rational::MPEG_CLOCK)
    }

    #[test]
    fn start_codes_are_found() {
        let data = [
            vec![9, 0, 0],
            unit(0xb3, &[1, 2, 0]),
            unit(0x01, &[]),
            unit(0x02, &[0, 0, 2]),
            vec![0, 0, 1],
        ]
        .concat();
        let found = units(&data).collect::<Vec<_>>();
        assert_eq!(
            found,
            [
                (0xb3, [1, 2, 0].as_slice()),
                (0x01, &[]),
                (0x02, &[0, 0, 2]),
            ]
        );
        assert_eq!(units(&[0, 0]).count(), 0);
        assert_eq!(units(&[]).count(), 0);
    }

    #[test]
    fn a_stream_is_cut_the_same_however_it_arrives() {
        let first = [
            unit(SEQUENCE_HEADER, &[1; 8]),
            unit(GROUP_START, &[2; 4]),
            unit(PICTURE_START, &[3; 4]),
            unit(0x01, &[4; 5]),
            unit(0x02, &[5, 0]),
        ]
        .concat();
        let second = [unit(PICTURE_START, &[6; 4]), unit(0x01, &[7; 9])].concat();
        let third = [
            unit(GROUP_START, &[8; 4]),
            unit(PICTURE_START, &[9; 4]),
            unit(0x01, &[10]),
            unit(SEQUENCE_END, &[]),
        ]
        .concat();
        let stream = [first.as_slice(), &second, &third].concat();
        for size in 1..=stream.len() {
            let mut parser = ElementaryStreamParser::new();
            for (i, chunk) in stream.chunks(size).enumerate() {
                parser.push(chunk, (i == 0).then(|| at(100)));
            }
            parser.finish();
            let units = std::iter::from_fn(|| parser.next_unit()).collect::<Vec<_>>();
            assert_eq!(units.len(), 3, "chunks of {size}");
            assert_eq!((&units[0].data, units[0].pts), (&first, Some(at(100))));
            assert_eq!((&units[1].data, units[1].pts), (&second, None));
            assert_eq!((&units[2].data, units[2].pts), (&third, None));
        }
    }

    #[test]
    fn timestamps_go_to_the_first_picture_starting_in_their_packet() {
        let picture = |n: u8| [unit(PICTURE_START, &[n; 4]), unit(0x01, &[n; 6])].concat();
        let mut parser = ElementaryStreamParser::new();
        let two = [picture(1), picture(2)].concat();
        // The second packet starts inside picture 2 and holds the start of 3 and 4.
        parser.push(&two[..20], Some(at(1)));
        let rest = [&two[20..], &picture(3), &picture(4)].concat();
        parser.push(&rest, Some(at(3)));
        parser.push(&picture(5), Some(at(5)));
        parser.finish();
        let pts = std::iter::from_fn(|| parser.next_unit())
            .map(|unit| unit.pts)
            .collect::<Vec<_>>();
        assert_eq!(pts, [Some(at(1)), None, Some(at(3)), None, Some(at(5))]);
    }

    #[test]
    fn units_without_a_picture_and_resets_yield_nothing() {
        let mut parser = ElementaryStreamParser::new();
        parser.push(&[1, 2, 3, 4], None);
        parser.finish();
        assert_eq!(parser.next_unit(), None);
        parser.push(&unit(PICTURE_START, &[1]), Some(at(1)));
        parser.push(&unit(0x01, &[1]), None);
        parser.reset();
        parser.finish();
        assert_eq!(parser.next_unit(), None);
    }

    #[test]
    fn endless_units_are_cut() {
        let mut parser = ElementaryStreamParser::new();
        parser.push(&unit(PICTURE_START, &[1]), None);
        parser.push(&vec![0xff; ElementaryStreamParser::MAX_UNIT], None);
        assert!(parser.next_unit().is_some());
        assert_eq!(parser.pending, []);
    }
}
