//! `.sup` files: segments, each with its times.

use moosicbox_video_pipeline_models::{Rational, Timestamp};

use crate::{PgsError, bytes::Bytes};

/// A segment of a `.sup` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupPacket<'a> {
    /// When it takes effect, in ticks of 90 kHz.
    pub pts: Timestamp,
    /// The segment: its type, size and content, as [`PgsDecoder`](crate::PgsDecoder) takes it.
    pub data: &'a [u8],
}

/// The packets of a `.sup` file; see [`sup_packets`].
#[derive(Debug, Clone)]
pub struct SupPackets<'a>(&'a [u8]);

/// The packets of a `.sup` file. After an error there are no more.
///
/// # Errors
///
/// Each packet can be
///
/// * [`PgsError::Damaged`] if it does not start with `PG` or is cut
#[must_use]
pub const fn sup_packets(file: &[u8]) -> SupPackets<'_> {
    SupPackets(file)
}

impl<'a> Iterator for SupPackets<'a> {
    type Item = Result<SupPacket<'a>, PgsError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let packet = read(self.0);
        self.0 = packet.as_ref().map_or(&[], |(_, rest)| rest);
        let damage = || PgsError::Damaged("a packet of the .sup file is cut or lost".to_string());
        Some(packet.map(|(packet, _)| packet).ok_or_else(damage))
    }
}

/// The first packet, and what follows it.
fn read(file: &[u8]) -> Option<(SupPacket<'_>, &[u8])> {
    let mut bytes = Bytes(file);
    if bytes.array()? != *b"PG" {
        return None;
    }
    let pts = Timestamp::new(bytes.u32()?.into(), Rational::MPEG_CLOCK);
    // The decoding time, which says nothing about what is shown.
    bytes.u32()?;
    let segment = bytes.0;
    bytes.u8()?;
    let size = bytes.u16()?;
    bytes.take(size.into())?;
    let (data, rest) = segment.split_at(3 + usize::from(size));
    Some((SupPacket { pts, data }, rest))
}
