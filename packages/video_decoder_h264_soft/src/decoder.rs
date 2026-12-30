//! The decoder: packets in, pictures out in display order.

use std::{
    collections::BTreeMap,
    panic::{AssertUnwindSafe, catch_unwind},
};

use altc264::{
    decoder::{Decoder, Frame},
    nal::{AnnexBIter, AvcConfig},
};
use moosicbox_video_pipeline_models::{
    BackendKind, Capabilities, CodecConfig, FieldInfo, FrameSpec, PixelFormat, Timestamp,
    VideoCodec,
};

use crate::headers::{HeaderError, HeaderReader, PictureHeader};

/// The name this backend has in a registry and in its "why not" reasons.
pub const BACKEND_NAME: &str = "h264-soft";

/// The widest picture decoded (level 6.2 allows no wider one at a usable height).
pub const MAX_WIDTH: u32 = 8_192;
/// The tallest picture decoded.
pub const MAX_HEIGHT: u32 = 4_352;

/// The most pictures whose timing is remembered. A stream reorders at most 16 frames; the rest
/// is room for second fields, frame threads and damage.
const MAX_REMEMBERED: usize = 256;

/// What this backend decodes.
#[must_use]
pub fn capabilities() -> Capabilities {
    Capabilities {
        codecs: [VideoCodec::H264].into(),
        pixel_formats: [
            PixelFormat::Yuv420p,
            PixelFormat::Yuv422p,
            PixelFormat::Yuv444p,
            PixelFormat::Yuv420p10,
            PixelFormat::Yuv422p10,
            PixelFormat::Yuv444p10,
        ]
        .into(),
        max_width: MAX_WIDTH,
        max_height: MAX_HEIGHT,
        ..Capabilities::new(BACKEND_NAME, BackendKind::Quarantined)
    }
}

/// Why decoding failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum H264Error {
    /// The out-of-band configuration is not an `avcC` record, or belongs to another codec.
    #[error("invalid decoder configuration: {0}")]
    Config(String),
    /// The stream uses something this decoder does not handle.
    #[error("unsupported H.264 stream: {0}")]
    Unsupported(String),
    /// A packet is damaged. Later packets can still be sent; pictures decoded from what was
    /// readable still come out.
    #[error("damaged H.264 packet: {0}")]
    Damaged(String),
    /// A plane buffer given to [`DecodedPicture::copy_plane`] does not fit the plane.
    #[error("the buffer for plane {plane} does not fit {rows} rows of {row_bytes} bytes")]
    Buffer {
        /// The plane asked for.
        plane: usize,
        /// The bytes of one row; 0 if the picture has no such plane.
        row_bytes: usize,
        /// The rows; 0 if the picture has no such plane.
        rows: usize,
    },
}

impl From<HeaderError> for H264Error {
    fn from(error: HeaderError) -> Self {
        match error {
            HeaderError::Invalid(what) => Self::Damaged(what),
            HeaderError::Unsupported(what) => Self::Unsupported(what),
        }
    }
}

/// How the decoder runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecoderOptions {
    /// The threads decoding several pictures at once. 0, the default, decodes on the calling
    /// thread.
    ///
    /// These are `altc264`'s own OS threads, not `switchy_thread`'s: leave this at 0 under the
    /// simulator. More threads delay the output by a few pictures.
    pub threads: usize,
}

/// One access unit of the stream, as a container delivers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet<'a> {
    /// The NAL units, length-prefixed if the decoder was given an `avcC` record, else in
    /// Annex B framing.
    pub data: &'a [u8],
    /// When its picture is shown.
    pub pts: Option<Timestamp>,
    /// How long its picture is shown.
    pub duration: Option<Timestamp>,
}

impl<'a> Packet<'a> {
    /// A packet without timing.
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pts: None,
            duration: None,
        }
    }

    /// The same packet shown at `pts`.
    #[must_use]
    pub const fn with_pts(mut self, pts: Timestamp) -> Self {
        self.pts = Some(pts);
        self
    }

    /// The same packet shown for `duration`.
    #[must_use]
    pub const fn with_duration(mut self, duration: Timestamp) -> Self {
        self.duration = Some(duration);
        self
    }
}

/// What is known of a picture before it comes out of the decoder.
#[derive(Debug, Clone, Copy)]
struct PictureInfo {
    header: PictureHeader,
    pts: Option<Timestamp>,
    duration: Option<Timestamp>,
}

/// A software H.264 decoder.
///
/// Call [`send`](Self::send) with each access unit in stream order and
/// [`receive`](Self::receive) until it returns `None` after each; at the end of the stream
/// [`flush`](Self::flush) and drain once more.
pub struct H264Decoder {
    inner: Decoder,
    options: DecoderOptions,
    /// The `avcC` record: the size of NAL length fields and the first parameter sets.
    config: Option<AvcConfig>,
    headers: HeaderReader,
    /// Pictures by the tag the inner decoder carries through reordering as their timestamp.
    pictures: BTreeMap<i64, PictureInfo>,
    next_tag: i64,
    last_header: Option<PictureHeader>,
    /// The inner decoder's count of damaged slices already reported.
    errors_seen: u64,
}

impl std::fmt::Debug for H264Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("H264Decoder")
            .field("options", &self.options)
            .field("config", &self.config)
            .field("pictures", &self.pictures.len())
            .finish_non_exhaustive()
    }
}

fn open(options: DecoderOptions) -> Decoder {
    let mut decoder = Decoder::with_threads(options.threads);
    // The second eye of a Blu-ray 3D stream has no place in a 2D pipeline.
    decoder.decode_all_views = false;
    decoder
}

impl H264Decoder {
    /// A decoder for a stream. `config` is the container's `avcC` record, `None` for a stream
    /// in Annex B framing, which carries its parameter sets itself.
    ///
    /// # Errors
    ///
    /// * [`H264Error::Config`] if `config` is not an `avcC` record or belongs to another codec
    /// * [`H264Error::Unsupported`] if its parameter sets describe a stream this decoder does
    ///   not handle
    /// * [`H264Error::Damaged`] if its parameter sets are damaged
    pub fn new(config: Option<&CodecConfig>, options: DecoderOptions) -> Result<Self, H264Error> {
        let config = match config {
            None => None,
            Some(CodecConfig::Avc(record)) => Some(AvcConfig::parse(record).ok_or_else(|| {
                H264Error::Config("not an AVCDecoderConfigurationRecord".to_string())
            })?),
            Some(other) => {
                return Err(H264Error::Config(format!(
                    "a {} configuration",
                    other.codec()
                )));
            }
        };
        let mut decoder = Self {
            inner: open(options),
            options,
            config,
            headers: HeaderReader::default(),
            pictures: BTreeMap::new(),
            next_tag: 0,
            last_header: None,
            errors_seen: 0,
        };
        decoder.send_config()?;
        Ok(decoder)
    }

    /// Takes one access unit.
    ///
    /// # Errors
    ///
    /// * [`H264Error::Damaged`] if part of it cannot be read or decoded; what could be is still
    ///   used, and later packets can be sent
    /// * [`H264Error::Unsupported`] if the stream uses something this decoder does not handle
    pub fn send(&mut self, packet: &Packet<'_>) -> Result<(), H264Error> {
        let mut state = PacketState {
            tagged: false,
            pts: packet.pts,
            duration: packet.duration,
        };
        let mut first_error = None;
        match self.config.as_ref().map(|c| c.length_size) {
            None => {
                for nal in AnnexBIter::new(packet.data) {
                    keep_first(&mut first_error, self.send_nal(nal, &mut state));
                }
            }
            Some(length_size) => {
                let mut rest = packet.data;
                while !rest.is_empty() {
                    let Some((nal, tail)) = split_nal(rest, length_size) else {
                        let error = "a NAL unit runs past the packet's end".to_string();
                        keep_first(&mut first_error, Err(H264Error::Damaged(error)));
                        break;
                    };
                    keep_first(&mut first_error, self.send_nal(nal, &mut state));
                    rest = tail;
                }
            }
        }
        keep_first(&mut first_error, self.new_slice_errors());
        first_error.map_or(Ok(()), Err)
    }

    /// The next picture in display order, or `None` until more packets are sent.
    ///
    /// # Errors
    ///
    /// * [`H264Error::Damaged`] if the decoder gave up on the stream; it starts afresh at the
    ///   next key picture
    /// * [`H264Error::Unsupported`] if the picture has a shape no pixel format describes
    pub fn receive(&mut self) -> Result<Option<DecodedPicture>, H264Error> {
        let Some(frame) = self.guard(Decoder::next_frame)? else {
            return Ok(None);
        };
        let info = frame.pts.and_then(|tag| self.pictures.get(&tag)).copied();
        DecodedPicture::new(frame, info).map(Some)
    }

    /// Ends the stream: every picture still held comes out of [`receive`](Self::receive).
    /// Packets may follow; they start a new stream.
    ///
    /// # Errors
    ///
    /// * [`H264Error::Damaged`] if the last pictures were damaged
    pub fn flush(&mut self) -> Result<(), H264Error> {
        self.guard(Decoder::flush)?;
        self.headers.reset();
        self.new_slice_errors()
    }

    /// Drops all pictures, for a seek. The parameter sets stay, and decoding continues with the
    /// next key picture.
    pub fn reset(&mut self) {
        if let Err(error) = self.guard(Decoder::discard) {
            log::debug!("reset: {error}");
        }
        self.headers.reset();
        self.pictures.clear();
        self.last_header = None;
        self.errors_seen = self.inner.errors();
    }

    /// Sends the parameter sets of the `avcC` record.
    fn send_config(&mut self) -> Result<(), H264Error> {
        let nals = self
            .config
            .as_ref()
            .map_or_else(Vec::new, |c| c.nals.clone());
        for nal in nals {
            self.headers.read(&nal, (MAX_WIDTH, MAX_HEIGHT))?;
            self.guard(|decoder| decoder.decode_nal(&nal))?;
        }
        Ok(())
    }

    fn send_nal(&mut self, nal: &[u8], state: &mut PacketState) -> Result<(), H264Error> {
        let Some(&first) = nal.first() else {
            return Ok(());
        };
        let is_slice = matches!(first & 0x1f, 1 | 5);
        let header = self.headers.read(nal, (MAX_WIDTH, MAX_HEIGHT))?;
        // A packet whose first slice is lost still has a picture, shaped like the last one.
        let header = header.or_else(|| self.last_header.filter(|_| is_slice && !state.tagged));
        if let Some(header) = header {
            state.tagged = true;
            self.last_header = Some(header);
            let tag = self.next_tag;
            self.next_tag += 1;
            // Only the first picture of a packet has the packet's time.
            let info = PictureInfo {
                header,
                pts: state.pts.take(),
                duration: state.duration.take(),
            };
            self.pictures.insert(tag, info);
            if self.pictures.len() > MAX_REMEMBERED {
                self.pictures.pop_first();
            }
            self.inner.set_timestamp(Some(tag));
        }
        self.guard(|decoder| decoder.decode_nal(nal))
    }

    /// Reports slices that failed since the last call.
    fn new_slice_errors(&mut self) -> Result<(), H264Error> {
        let errors = self.inner.errors();
        let failed = errors - self.errors_seen;
        self.errors_seen = errors;
        if failed == 0 {
            return Ok(());
        }
        let reason = self
            .inner
            .last_error()
            .map_or_else(String::new, |e| format!(": {e}"));
        Err(H264Error::Damaged(format!(
            "{failed} slices failed{reason}"
        )))
    }

    /// Runs `f` on the inner decoder. Third-party code meets untrusted bytes here, so should it
    /// panic, the packet fails, not the pipeline, and a new inner decoder takes over.
    fn guard<T>(&mut self, f: impl FnOnce(&mut Decoder) -> T) -> Result<T, H264Error> {
        if let Ok(value) = catch_unwind(AssertUnwindSafe(|| f(&mut self.inner))) {
            return Ok(value);
        }
        log::error!("altc264 panicked; starting a new decoder");
        self.inner = open(self.options);
        self.errors_seen = 0;
        self.pictures.clear();
        let nals = self
            .config
            .as_ref()
            .map_or_else(Vec::new, |c| c.nals.clone());
        for nal in nals {
            self.inner.decode_nal(&nal);
        }
        Err(H264Error::Damaged("the decoder panicked".to_string()))
    }
}

/// The timing of the packet being sent, until a picture takes it.
struct PacketState {
    tagged: bool,
    pts: Option<Timestamp>,
    duration: Option<Timestamp>,
}

fn keep_first(first: &mut Option<H264Error>, result: Result<(), H264Error>) {
    if let Err(error) = result {
        first.get_or_insert(error);
    }
}

/// The first length-prefixed NAL unit of `data` and what follows it.
fn split_nal(data: &[u8], length_size: usize) -> Option<(&[u8], &[u8])> {
    let (length, rest) = data.split_at_checked(length_size)?;
    let length = length
        .iter()
        .fold(0_usize, |length, &byte| length << 8 | usize::from(byte));
    rest.split_at_checked(length)
}

/// A decoded picture. Both fields of an interlaced picture are woven into one frame.
pub struct DecodedPicture {
    frame: Frame,
    spec: FrameSpec,
    field: FieldInfo,
    pts: Option<Timestamp>,
    duration: Option<Timestamp>,
}

impl std::fmt::Debug for DecodedPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedPicture")
            .field("spec", &self.spec)
            .field("field", &self.field)
            .field("pts", &self.pts)
            .field("duration", &self.duration)
            .finish_non_exhaustive()
    }
}

impl DecodedPicture {
    fn new(frame: Frame, info: Option<PictureInfo>) -> Result<Self, H264Error> {
        let shape = || {
            H264Error::Unsupported(format!(
                "a {}x{} picture with {}x{} chroma and {:?} bits",
                frame.width, frame.height, frame.chroma_width, frame.chroma_height, frame.bit_depth
            ))
        };
        let format = pixel_format(&frame).ok_or_else(shape)?;
        let width = u32::try_from(frame.width).map_err(|_| shape())?;
        let height = u32::try_from(frame.height).map_err(|_| shape())?;
        let mut spec = FrameSpec::new(format, width, height).ok_or_else(shape)?;
        if let Some(info) = &info {
            spec = spec
                .with_color(info.header.spec.color)
                .with_sample_aspect(info.header.spec.sample_aspect);
        }
        Ok(Self {
            frame,
            spec,
            field: info.map_or(FieldInfo::PROGRESSIVE, |i| i.header.field),
            pts: info.and_then(|i| i.pts),
            duration: info.and_then(|i| i.duration),
        })
    }

    /// The picture's shape: the cropped size, not the coded one.
    #[must_use]
    pub const fn spec(&self) -> &FrameSpec {
        &self.spec
    }

    /// How the picture is interlaced.
    #[must_use]
    pub const fn field(&self) -> FieldInfo {
        self.field
    }

    /// The time its packet had.
    #[must_use]
    pub const fn pts(&self) -> Option<Timestamp> {
        self.pts
    }

    /// The duration its packet had.
    #[must_use]
    pub const fn duration(&self) -> Option<Timestamp> {
        self.duration
    }

    /// Copies plane `plane` (Y, U, V) into `out`, whose rows start `stride` bytes apart. Samples
    /// of more than 8 bits take two bytes, little-endian. Bytes between rows are left alone.
    ///
    /// # Errors
    ///
    /// * [`H264Error::Buffer`] if the picture has no such plane, `stride` is shorter than a row,
    ///   or `out` is too short
    pub fn copy_plane(&self, plane: usize, out: &mut [u8], stride: usize) -> Result<(), H264Error> {
        let (row_bytes, rows) = self
            .spec
            .plane_size(plane)
            .map_or((0, 0), |(w, h)| (w as usize, h as usize));
        let fits = rows > 0
            && stride >= row_bytes
            && stride
                .checked_mul(rows - 1)
                .and_then(|last| last.checked_add(row_bytes))
                .is_some_and(|needed| out.len() >= needed);
        if !fits {
            return Err(H264Error::Buffer {
                plane,
                row_bytes,
                rows,
            });
        }
        let targets = out.chunks_mut(stride).take(rows);
        let Some(source) = self.frame.plane(plane) else {
            // Monochrome: neutral chroma.
            let neutral = 1_u16 << (self.spec.format.bit_depth() - 1);
            for target in targets {
                fill(&mut target[..row_bytes], neutral, self.spec.format);
            }
            return Ok(());
        };
        if self.spec.format.bytes_per_sample() == 1 {
            for (y, target) in targets.enumerate() {
                target[..row_bytes].copy_from_slice(source.row(y));
            }
        } else {
            for (y, target) in targets.enumerate() {
                for (out, sample) in target
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(source.row16(y))
                {
                    *out = sample.to_le_bytes();
                }
            }
        }
        Ok(())
    }

    /// The planes without padding, in new buffers.
    #[must_use]
    pub fn to_planes(&self) -> Vec<Vec<u8>> {
        (0..self.spec.format.plane_count())
            .filter_map(|plane| {
                let (row_bytes, rows) = self.spec.plane_size(plane)?;
                let mut out = vec![0; row_bytes as usize * rows as usize];
                self.copy_plane(plane, &mut out, row_bytes as usize)
                    .ok()
                    .map(|()| out)
            })
            .collect()
    }
}

fn fill(row: &mut [u8], sample: u16, format: PixelFormat) {
    if format.bytes_per_sample() == 1 {
        row.fill(sample.to_le_bytes()[0]);
    } else {
        for out in row.as_chunks_mut::<2>().0 {
            *out = sample.to_le_bytes();
        }
    }
}

fn pixel_format(frame: &Frame) -> Option<PixelFormat> {
    let mono = frame.chroma_width == 0;
    let deep = match frame.bit_depth {
        [8, 8] => false,
        [10, 10] => true,
        [8, _] if mono => false,
        [10, _] if mono => true,
        _ => return None,
    };
    let full = (frame.width, frame.height);
    let half_width = full.0.div_ceil(2);
    let format = match (frame.chroma_width, frame.chroma_height) {
        (0, _) => (PixelFormat::Yuv420p, PixelFormat::Yuv420p10),
        size if size == (half_width, full.1.div_ceil(2)) => {
            (PixelFormat::Yuv420p, PixelFormat::Yuv420p10)
        }
        size if size == (half_width, full.1) => (PixelFormat::Yuv422p, PixelFormat::Yuv422p10),
        size if size == full => (PixelFormat::Yuv444p, PixelFormat::Yuv444p10),
        _ => return None,
    };
    Some(if deep { format.1 } else { format.0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn a_configuration_must_be_an_avcc_record() {
        let options = DecoderOptions::default();
        let other = CodecConfig::Hevc(vec![1, 2, 3]);
        assert!(matches!(
            H264Decoder::new(Some(&other), options),
            Err(H264Error::Config(_))
        ));
        for record in [
            vec![],
            vec![1, 77, 0, 40],
            vec![1, 77, 0, 40, 0xff, 0xe1, 0, 200],
        ] {
            assert!(matches!(
                H264Decoder::new(Some(&CodecConfig::Avc(record)), options),
                Err(H264Error::Config(_))
            ));
        }
    }

    #[test]
    fn nal_units_are_split_by_their_lengths() {
        assert_eq!(
            split_nal(&[0, 2, 7, 8, 9], 2),
            Some((&[7, 8][..], &[9][..]))
        );
        assert_eq!(split_nal(&[0, 4, 7, 8, 9], 2), None);
        assert_eq!(split_nal(&[0], 2), None);
    }

    #[test]
    fn a_panic_becomes_an_error_and_the_decoder_goes_on() {
        let mut decoder = H264Decoder::new(None, DecoderOptions::default()).unwrap();
        let result = decoder.guard(|_| {
            assert!(std::hint::black_box(false), "on purpose");
        });
        assert!(matches!(result, Err(H264Error::Damaged(_))));
        assert!(decoder.receive().unwrap().is_none());
    }

    #[test]
    fn the_backend_describes_itself() {
        let capabilities = capabilities();
        assert_eq!(capabilities.backend, BACKEND_NAME);
        assert_eq!(capabilities.kind, BackendKind::Quarantined);
        assert!(capabilities.codecs.contains(&VideoCodec::H264));
    }

    #[test]
    fn the_decoder_can_move_between_threads() {
        const fn assert_send<T: Send>() {}
        assert_send::<H264Decoder>();
        assert_send::<DecodedPicture>();
    }
}
