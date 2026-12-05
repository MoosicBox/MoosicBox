//! AAC frames read out of an ADTS stream as it arrives.

use std::time::Duration;

use bytes::{Buf as _, Bytes, BytesMut};

use super::SegmentedError;

/// Samples per channel in an AAC-LC frame.
pub const FRAME_SAMPLES: u32 = 1_024;

/// The sample rates an ADTS header can index.
const SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// What a decoder needs to know to play a stream's AAC frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AacFormat {
    /// The audio object type (2 for AAC-LC).
    pub object_type: u8,
    /// The index of the sample rate in the MPEG-4 table.
    frequency_index: u8,
    /// The sample rate, in Hz.
    pub sample_rate: u32,
    /// The channel configuration (the channel count for mono and stereo).
    pub channels: u8,
}

impl AacFormat {
    /// The MPEG-4 `AudioSpecificConfig` describing the frames.
    #[must_use]
    pub const fn audio_specific_config(&self) -> [u8; 2] {
        [
            (self.object_type << 3) | (self.frequency_index >> 1),
            ((self.frequency_index & 0x01) << 7) | (self.channels << 3),
        ]
    }

    /// The RFC 6381 codecs string of the frames, such as `mp4a.40.2`.
    #[must_use]
    pub fn codecs(&self) -> String {
        format!("mp4a.40.{}", self.object_type)
    }
}

/// Reads AAC frames out of an ADTS stream given in chunks of any size.
#[derive(Debug, Default)]
pub struct AdtsReader {
    /// Bytes received but not yet read as a frame.
    pending: BytesMut,
    /// Where `pending` starts in the stream.
    position: u64,
    format: Option<AacFormat>,
}

impl AdtsReader {
    /// A reader at the start of a stream.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The frames' format, once a frame has been read.
    #[must_use]
    pub const fn format(&self) -> Option<AacFormat> {
        self.format
    }

    /// Adds the next bytes of the stream.
    pub fn push(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
    }

    /// The next whole frame's bytes (without its header), or `None` until more
    /// of the stream arrives.
    ///
    /// # Errors
    ///
    /// * [`SegmentedError::Adts`] if the bytes aren't ADTS, or the format
    ///   changes part way through
    pub fn next_frame(&mut self) -> Result<Option<Bytes>, SegmentedError> {
        let Some(header) = self.pending.get(..7) else {
            return Ok(None);
        };
        if header[0] != 0xFF || header[1] & 0xF0 != 0xF0 {
            return Err(self.error("no ADTS sync word"));
        }
        let protection_absent = header[1] & 0x01 == 1;
        let object_type = (header[2] >> 6) + 1;
        let frequency_index = (header[2] >> 2) & 0x0F;
        let channels = ((header[2] & 0x01) << 2) | (header[3] >> 6);
        let length = (usize::from(header[3] & 0x03) << 11)
            | (usize::from(header[4]) << 3)
            | (usize::from(header[5]) >> 5);
        let blocks = (header[6] & 0x03) + 1;
        let header_len = if protection_absent { 7 } else { 9 };

        if blocks != 1 {
            return Err(self.error("more than one raw block in a frame"));
        }
        if length < header_len {
            return Err(self.error("a frame shorter than its header"));
        }
        let sample_rate = *SAMPLE_RATES
            .get(usize::from(frequency_index))
            .ok_or_else(|| self.error("an unknown sample rate"))?;
        let format = AacFormat {
            object_type,
            frequency_index,
            sample_rate,
            channels,
        };
        match self.format {
            None => self.format = Some(format),
            Some(existing) if existing != format => {
                return Err(self.error("the format changes"));
            }
            Some(_) => {}
        }
        if self.pending.len() < length {
            return Ok(None);
        }
        let mut frame = self.pending.split_to(length);
        frame.advance(header_len);
        self.position += length as u64;
        Ok(Some(frame.freeze()))
    }

    /// Checks that the stream ended on a frame boundary.
    ///
    /// # Errors
    ///
    /// * [`SegmentedError::Adts`] if the stream ended inside a frame, or had no
    ///   frames
    pub fn finish(&self) -> Result<(), SegmentedError> {
        if !self.pending.is_empty() {
            return Err(self.error("the stream ends inside a frame"));
        }
        if self.format.is_none() {
            return Err(self.error("the stream has no frames"));
        }
        Ok(())
    }

    fn error(&self, message: &str) -> SegmentedError {
        SegmentedError::Adts(format!("{message} (at byte {})", self.position))
    }
}

/// `samples` at `sample_rate` as a duration.
#[must_use]
pub fn samples_duration(samples: u64, sample_rate: u32) -> Duration {
    let nanos = u128::from(samples) * 1_000_000_000 / u128::from(sample_rate.max(1));
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

#[cfg(test)]
pub(crate) mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    /// An ADTS frame of AAC-LC at 44.1 kHz stereo holding `payload`.
    pub fn frame(payload: &[u8]) -> Vec<u8> {
        let length = payload.len() + 7;
        let mut frame = vec![
            0xFF,
            0xF1,
            // LC, 44.1 kHz (index 4), channel configuration 2
            (1 << 6) | (4 << 2),
            (2 << 6) | u8::try_from(length >> 11).unwrap(),
            u8::try_from((length >> 3) & 0xFF).unwrap(),
            (u8::try_from(length & 0x07).unwrap() << 5) | 0x1F,
            0xFC,
        ];
        frame.extend_from_slice(payload);
        frame
    }

    fn read_all(reader: &mut AdtsReader) -> Vec<Bytes> {
        let mut frames = vec![];
        while let Some(frame) = reader.next_frame().unwrap() {
            frames.push(frame);
        }
        frames
    }

    #[test]
    fn reads_the_frames_and_their_format() {
        let mut data = frame(&[1, 2, 3]);
        data.extend(frame(&[4, 5]));
        let mut reader = AdtsReader::new();

        reader.push(&data);

        assert_eq!(read_all(&mut reader), [&[1, 2, 3][..], &[4, 5][..]]);
        reader.finish().unwrap();
        let format = reader.format().unwrap();
        assert_eq!(format.sample_rate, 44_100);
        assert_eq!(format.channels, 2);
        assert_eq!(format.codecs(), "mp4a.40.2");
        // LC, index 4, stereo
        assert_eq!(format.audio_specific_config(), [0x12, 0x10]);
    }

    #[test]
    fn reads_frames_split_across_chunks() {
        let mut data = frame(&[1, 2, 3]);
        data.extend(frame(&[4, 5]));
        let mut reader = AdtsReader::new();
        let mut frames = vec![];

        for byte in data {
            reader.push(&[byte]);
            frames.extend(read_all(&mut reader));
        }

        assert_eq!(frames, [&[1, 2, 3][..], &[4, 5][..]]);
        reader.finish().unwrap();
    }

    #[test]
    fn refuses_a_truncated_stream() {
        let mut data = frame(&[1, 2, 3]);
        data.truncate(8);
        let mut reader = AdtsReader::new();

        reader.push(&data);

        assert_eq!(read_all(&mut reader), Vec::<Bytes>::new());
        assert!(reader.finish().is_err());
    }

    #[test]
    fn refuses_bytes_that_are_not_adts() {
        let mut reader = AdtsReader::new();
        reader.push(b"not audio at all");

        assert!(reader.next_frame().is_err());
        assert!(AdtsReader::new().finish().is_err());
    }
}
