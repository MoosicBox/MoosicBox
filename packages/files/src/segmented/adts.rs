//! AAC frames read out of an ADTS stream.

use std::{ops::Range, time::Duration};

use bytes::Bytes;

use super::SegmentedError;

/// Samples per channel in an AAC-LC frame.
pub const FRAME_SAMPLES: u32 = 1_024;

/// The sample rates an ADTS header can index.
const SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// An encoded AAC track: its raw frames (ADTS headers stripped) and what a
/// decoder needs to know to play them.
#[derive(Debug)]
pub struct AacTrack {
    /// The audio object type (2 for AAC-LC).
    pub object_type: u8,
    /// The index of the sample rate in the MPEG-4 table.
    frequency_index: u8,
    /// The sample rate, in Hz.
    pub sample_rate: u32,
    /// The channel configuration (the channel count for mono and stereo).
    pub channels: u8,
    /// The ADTS stream the frames are in.
    data: Bytes,
    /// Each frame's bytes in `data`, without its header.
    frames: Vec<Range<usize>>,
}

impl AacTrack {
    /// Reads the frames of an ADTS stream.
    ///
    /// # Errors
    ///
    /// * [`SegmentedError::Adts`] if the stream is empty, isn't ADTS, ends in
    ///   the middle of a frame, or changes its format part way through
    pub fn from_adts(data: Bytes) -> Result<Self, SegmentedError> {
        let mut frames = vec![];
        let mut format = None;
        let mut position = 0;
        while position < data.len() {
            let header = data
                .get(position..position + 7)
                .ok_or_else(|| adts_error(position, "the stream ends inside a frame header"))?;
            if header[0] != 0xFF || header[1] & 0xF0 != 0xF0 {
                return Err(adts_error(position, "no ADTS sync word"));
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
                return Err(adts_error(position, "more than one raw block in a frame"));
            }
            if length < header_len || position + length > data.len() {
                return Err(adts_error(
                    position,
                    "the frame's length is past the stream",
                ));
            }
            match format {
                None => format = Some((object_type, frequency_index, channels)),
                Some(existing) if existing != (object_type, frequency_index, channels) => {
                    return Err(adts_error(position, "the format changes"));
                }
                Some(_) => {}
            }
            frames.push(position + header_len..position + length);
            position += length;
        }

        let (object_type, frequency_index, channels) =
            format.ok_or_else(|| adts_error(0, "the stream has no frames"))?;
        let sample_rate = *SAMPLE_RATES
            .get(usize::from(frequency_index))
            .ok_or_else(|| adts_error(0, "an unknown sample rate"))?;

        Ok(Self {
            object_type,
            frequency_index,
            sample_rate,
            channels,
            data,
            frames,
        })
    }

    /// How many frames the track has.
    #[must_use]
    pub const fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// The bytes of frame `index`, without its header.
    #[must_use]
    pub fn frame(&self, index: usize) -> &[u8] {
        &self.data[self.frames[index].clone()]
    }

    /// How long the track is.
    #[must_use]
    pub fn duration(&self) -> Duration {
        samples_duration(
            self.frame_count() as u64 * u64::from(FRAME_SAMPLES),
            self.sample_rate,
        )
    }

    /// The track's average bitrate, in bits per second.
    #[must_use]
    pub fn bitrate(&self) -> u64 {
        let samples = self.frame_count() as u64 * u64::from(FRAME_SAMPLES);
        if samples == 0 {
            return 0;
        }
        let bits = self.data.len() as u64 * 8;
        bits * u64::from(self.sample_rate) / samples
    }

    /// How many bytes the track holds in memory.
    #[must_use]
    pub const fn memory_size(&self) -> u64 {
        (self.data.len() + self.frames.len() * size_of::<Range<usize>>()) as u64
    }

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

/// `samples` at `sample_rate` as a duration.
#[must_use]
pub fn samples_duration(samples: u64, sample_rate: u32) -> Duration {
    let nanos = u128::from(samples) * 1_000_000_000 / u128::from(sample_rate.max(1));
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

fn adts_error(position: usize, message: &str) -> SegmentedError {
    SegmentedError::Adts(format!("{message} (at byte {position})"))
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    /// An ADTS frame of AAC-LC at 44.1 kHz stereo holding `payload`.
    fn frame(payload: &[u8]) -> Vec<u8> {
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

    #[test]
    fn reads_the_frames_and_their_format() {
        let mut data = frame(&[1, 2, 3]);
        data.extend(frame(&[4, 5]));

        let track = AacTrack::from_adts(Bytes::from(data)).unwrap();

        assert_eq!(track.frame_count(), 2);
        assert_eq!(track.frame(0), [1, 2, 3]);
        assert_eq!(track.frame(1), [4, 5]);
        assert_eq!(track.sample_rate, 44_100);
        assert_eq!(track.channels, 2);
        assert_eq!(track.codecs(), "mp4a.40.2");
        // LC, index 4, stereo
        assert_eq!(track.audio_specific_config(), [0x12, 0x10]);
        assert_eq!(track.duration(), samples_duration(2_048, 44_100));
    }

    #[test]
    fn refuses_a_truncated_stream() {
        let mut data = frame(&[1, 2, 3]);
        data.truncate(8);

        assert!(AacTrack::from_adts(Bytes::from(data)).is_err());
    }

    #[test]
    fn refuses_bytes_that_are_not_adts() {
        assert!(AacTrack::from_adts(Bytes::from_static(b"not audio at all")).is_err());
        assert!(AacTrack::from_adts(Bytes::new()).is_err());
    }
}
