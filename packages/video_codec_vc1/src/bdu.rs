//! Bitstream data units: start codes and emulation prevention (SMPTE ST 421, annex E).

use std::borrow::Cow;

/// What a bitstream data unit holds, by the byte after its start code prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    EndOfSequence,
    Slice,
    /// The second field of a picture.
    Field,
    Frame,
    EntryPoint,
    SequenceHeader,
    /// User data (captions, for example) and reserved units, which a decoder passes over.
    Other(u8),
}

impl From<u8> for UnitKind {
    fn from(suffix: u8) -> Self {
        match suffix {
            0x0a => Self::EndOfSequence,
            0x0b => Self::Slice,
            0x0c => Self::Field,
            0x0d => Self::Frame,
            0x0e => Self::EntryPoint,
            0x0f => Self::SequenceHeader,
            other => Self::Other(other),
        }
    }
}

/// A bitstream data unit as it stands in the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unit<'a> {
    pub kind: UnitKind,
    /// What follows the start code, still with emulation prevention bytes.
    pub payload: &'a [u8],
}

impl<'a> Unit<'a> {
    /// The payload without emulation prevention bytes.
    pub fn unescape(&self) -> Cow<'a, [u8]> {
        unescape(self.payload)
    }
}

/// The position after the next start code prefix `00 00 01`.
fn after_prefix(data: &[u8], from: usize) -> Option<usize> {
    let mut at = from + 2;
    while let Some(&byte) = data.get(at) {
        match byte {
            0 => at += 1,
            1 if data[at - 1] == 0 && data[at - 2] == 0 => return Some(at + 1),
            _ => at += 3,
        }
    }
    None
}

/// The units of `data`. What stands before the first start code is given as a frame if
/// `bare_frame` is set, which is how some containers store the only unit of a packet.
pub fn units(data: &[u8], bare_frame: bool) -> Vec<Unit<'_>> {
    let mut units = Vec::new();
    let mut start = after_prefix(data, 0);
    let lead = start.map_or(data.len(), |start| start - 3);
    if bare_frame && data[..lead].iter().any(|&byte| byte != 0) {
        units.push(Unit {
            kind: UnitKind::Frame,
            payload: &data[..lead],
        });
    }
    while let Some(suffix) = start {
        let next = after_prefix(data, suffix);
        let end = next.map_or(data.len(), |next| next - 3);
        if let Some((&kind, payload)) = data
            .get(suffix..end.max(suffix))
            .and_then(<[u8]>::split_first)
        {
            units.push(Unit {
                kind: kind.into(),
                payload,
            });
        }
        start = next;
    }
    units
}

/// Removes the `03` of every `00 00 03 xx` with `xx` at most 3.
fn unescape(payload: &[u8]) -> Cow<'_, [u8]> {
    let mut out = Vec::new();
    let mut copied = 0;
    let mut at = 2;
    while at + 1 < payload.len() {
        if payload[at] > 3 {
            at += 3;
        } else if payload[at] == 3
            && payload[at - 1] == 0
            && payload[at - 2] == 0
            && payload[at + 1] <= 3
        {
            if copied == 0 {
                out.reserve(payload.len());
            }
            out.extend_from_slice(&payload[copied..at]);
            copied = at + 1;
            // The bytes before the removed one do not count for the next pattern.
            at += 3;
        } else {
            at += 1;
        }
    }
    if copied == 0 {
        return Cow::Borrowed(payload);
    }
    out.extend_from_slice(&payload[copied..]);
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_are_split_at_start_codes() {
        let data = [
            0, 0, 1, 0x0f, 0xaa, 0, 0, 0, 1, 0x0e, 0xbb, 0, 0, 1, 0x0d, 1, 0, 0, 1, 0x0a,
        ];
        let units = units(&data, false);
        let kinds: Vec<_> = units.iter().map(|unit| unit.kind).collect();
        assert_eq!(
            kinds,
            [
                UnitKind::SequenceHeader,
                UnitKind::EntryPoint,
                UnitKind::Frame,
                UnitKind::EndOfSequence
            ]
        );
        assert_eq!(units[0].payload, [0xaa, 0]);
        assert_eq!(units[2].payload, [1]);
        assert_eq!(units[3].payload, []);
    }

    #[test]
    fn a_packet_may_lack_the_frame_start_code() {
        let data = [0x55, 0x66, 0, 0, 1, 0x0c, 0x77];
        let with = units(&data, true);
        assert_eq!(with[0].kind, UnitKind::Frame);
        assert_eq!(with[0].payload, [0x55, 0x66]);
        assert_eq!(with[1].kind, UnitKind::Field);
        assert_eq!(units(&data, false).len(), 1);
        assert_eq!(units(&[0, 0], true), []);
        assert_eq!(units(&[], true), []);
    }

    #[test]
    fn emulation_prevention_is_removed() {
        let escaped = |data: &'static [u8]| unescape(data).into_owned();
        assert_eq!(escaped(&[0, 0, 3, 1, 9]), [0, 0, 1, 9]);
        assert_eq!(escaped(&[7, 0, 0, 3, 0, 0, 3, 0, 5]), [7, 0, 0, 0, 0, 0, 5]);
        assert_eq!(escaped(&[0, 0, 3, 4]), [0, 0, 3, 4]);
        assert_eq!(escaped(&[0, 0, 3]), [0, 0, 3]);
        assert!(matches!(unescape(&[1, 2, 3, 0, 0, 1]), Cow::Borrowed(_)));
    }
}
