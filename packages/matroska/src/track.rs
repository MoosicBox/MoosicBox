//! What a file's Tracks element says about each track.

use std::time::Duration;

use bytes::Bytes;
use moosicbox_video_pipeline_models::{
    CodecConfig, ColorInfo, ColorPrimaries, ColorRange, FieldInfo, FieldOrder, MatrixCoefficients,
    Rational, TransferCharacteristics, VideoCodec,
};

use crate::{
    ebml::Element,
    error::{Error, Result},
    ids,
};

/// The most one compressed frame may decompress to.
const MAX_DECOMPRESSED: u64 = 64 * 1024 * 1024;

/// The codec id of Video-for-Windows tracks, whose private data is a `BITMAPINFOHEADER` and
/// what the codec adds to it.
const VFW: &str = "V_MS/VFW/FOURCC";
const BITMAP_INFO_HEADER_SIZE: usize = 40;

/// Frame rates whose frame duration in nanoseconds is a rounded number.
const COMMON_FRAME_RATES: [(u32, u32); 6] = [
    (24_000, 1_001),
    (24, 1),
    (30_000, 1_001),
    (30, 1),
    (60_000, 1_001),
    (60, 1),
];

/// How far, in nanoseconds, a frame duration may be from a common rate's to count as it.
const FRAME_DURATION_TOLERANCE: u64 = 1_000;

/// What a track carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TrackKind {
    /// Video.
    Video,
    /// Audio.
    Audio,
    /// Subtitles, as text or bitmaps.
    Subtitle,
    /// Any other `TrackType` value (complex, logo, buttons, control, metadata).
    Other(u8),
}

/// The picture of a video track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoTrack {
    /// The coded width in pixels.
    pub pixel_width: u32,
    /// The coded height in pixels.
    pub pixel_height: u32,
    /// Pixels to hide at the left, top, right and bottom edges.
    pub crop: Crop,
    /// The shape of a pixel, from the display size; `None` when the file gives none that
    /// makes sense.
    pub sample_aspect: Option<Rational>,
    /// How the frames are stored as fields; `None` when the file does not say.
    pub field: Option<FieldInfo>,
    /// The colour description, when there is one.
    pub color: Option<ColorInfo>,
}

/// Pixels to hide at each edge of the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Crop {
    /// Columns at the left.
    pub left: u32,
    /// Rows at the top.
    pub top: u32,
    /// Columns at the right.
    pub right: u32,
    /// Rows at the bottom.
    pub bottom: u32,
}

/// The sound of an audio track.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioTrack {
    /// The sample rate in Hz.
    pub sample_rate: f64,
    /// The sample rate after spectral band replication, when it differs.
    pub output_sample_rate: Option<f64>,
    /// The number of channels.
    pub channels: u32,
    /// Bits per sample, for PCM and lossless codecs.
    pub bit_depth: Option<u32>,
}

/// One track of a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    /// The number the track's packets carry. Never zero; not necessarily consecutive.
    pub number: u64,
    /// The track's unique id, zero when the file lacks it.
    pub uid: u64,
    /// What the track carries.
    pub kind: TrackKind,
    /// The Matroska codec id, such as `V_MPEG2` or `A_AC3`.
    pub codec_id: String,
    /// The codec's out-of-band configuration, as Matroska defines it for the codec id.
    pub codec_private: Option<Bytes>,
    /// The name given to the track.
    pub name: Option<String>,
    /// The language: a BCP 47 tag when the file has one, else the ISO 639-2 code (`eng`
    /// unless the file says otherwise).
    pub language: String,
    /// Whether the track may be used.
    pub enabled: bool,
    /// Whether the track is a candidate for being picked without the user asking.
    pub default: bool,
    /// Whether the track holds forced subtitles (or similar) to show regardless of choice.
    pub forced: bool,
    /// The duration of each frame, when constant.
    pub default_duration: Option<Duration>,
    /// The delay the codec builds in (Opus pre-skip): what to subtract from the packets'
    /// timestamps for the time their sound is heard. The demuxer does not subtract it.
    pub codec_delay: Duration,
    /// How much to decode before a seek target until the output is right.
    pub seek_pre_roll: Duration,
    /// The picture, for video tracks.
    pub video: Option<VideoTrack>,
    /// The sound, for audio tracks.
    pub audio: Option<AudioTrack>,
    /// How to undo what was done to each frame, in the order to undo it.
    pub(crate) encodings: Vec<Encoding>,
}

impl Track {
    /// The video codec, or `None` when the pipeline has no name for it.
    ///
    /// For Video-for-Windows tracks (`V_MS/VFW/FOURCC`) it is VC-1 only when the private data
    /// names a VC-1 `FourCC`.
    #[must_use]
    pub fn video_codec(&self) -> Option<VideoCodec> {
        if self.codec_id == VFW {
            // biCompression is at byte 16
            let private = self.codec_private.as_ref()?;
            let vc1 = matches!(private.get(16..20)?, b"WVC1" | b"wvc1" | b"WMV3" | b"wmv3");
            return vc1.then_some(VideoCodec::Vc1);
        }
        VideoCodec::from_matroska_id(&self.codec_id)
    }

    /// The video decoder configuration, when the codec is known and the file has one. For
    /// Video-for-Windows tracks it is what follows the `BITMAPINFOHEADER`.
    #[must_use]
    pub fn codec_config(&self) -> Option<CodecConfig> {
        let mut private = self.codec_private.as_deref()?;
        if self.codec_id == VFW {
            private = private.get(BITMAP_INFO_HEADER_SIZE..)?;
        }
        let codec = self.video_codec()?;
        (!private.is_empty()).then(|| CodecConfig::new(codec, private.to_vec()))
    }

    /// Frames per second, from a constant frame duration.
    ///
    /// Matroska stores the duration in whole nanoseconds, so durations next to that of a
    /// common film or television rate give the exact rate (`30000/1001`).
    #[must_use]
    pub fn frame_rate(&self) -> Option<Rational> {
        let nanos = u64::try_from(self.default_duration?.as_nanos()).ok()?;
        for (num, den) in COMMON_FRAME_RATES {
            let duration = 1_000_000_000 * u64::from(den) / u64::from(num);
            if nanos.abs_diff(duration) <= FRAME_DURATION_TOLERANCE {
                return Rational::new(num, den);
            }
        }
        Some(Rational::new(1_000_000_000, u32::try_from(nanos).ok()?)?.reduced())
    }

    /// Whether the demuxer can undo the track's content encodings (compression). Packets of a
    /// track where it cannot, because it is encrypted or compressed with bzlib or LZO, fail
    /// with [`Error::Unsupported`].
    #[must_use]
    pub fn is_readable(&self) -> bool {
        !self
            .encodings
            .iter()
            .any(|x| x.frames && matches!(x.kind, EncodingKind::Unsupported(_)))
    }

    /// `frame` with the track's content encodings undone.
    pub(crate) fn decode_frame(&self, frame: Bytes, offset: u64) -> Result<Bytes> {
        self.encodings
            .iter()
            .filter(|x| x.frames)
            .try_fold(frame, |data, encoding| encoding.undo(data, offset))
    }

    pub(crate) fn parse(entry: &Element<'_>) -> Result<Self> {
        let mut track = Self {
            number: 0,
            uid: 0,
            kind: TrackKind::Other(0),
            codec_id: String::new(),
            codec_private: None,
            name: None,
            language: "eng".to_string(),
            enabled: true,
            default: true,
            forced: false,
            default_duration: None,
            codec_delay: Duration::ZERO,
            seek_pre_roll: Duration::ZERO,
            video: None,
            audio: None,
            encodings: vec![],
        };
        let mut bcp47 = None;
        for child in entry.children() {
            let child = child?;
            match child.id {
                ids::TRACK_NUMBER => track.number = child.unsigned(0)?,
                ids::TRACK_UID => track.uid = child.unsigned(0)?,
                ids::TRACK_TYPE => {
                    track.kind = match child.unsigned(0)? {
                        1 => TrackKind::Video,
                        2 => TrackKind::Audio,
                        17 => TrackKind::Subtitle,
                        other => TrackKind::Other(u8::try_from(other).unwrap_or(0)),
                    }
                }
                ids::FLAG_ENABLED => track.enabled = child.unsigned(1)? != 0,
                ids::FLAG_DEFAULT => track.default = child.unsigned(1)? != 0,
                ids::FLAG_FORCED => track.forced = child.unsigned(0)? != 0,
                ids::DEFAULT_DURATION => {
                    track.default_duration = Some(child.unsigned(0)?)
                        .filter(|x| *x != 0)
                        .map(Duration::from_nanos);
                }
                ids::NAME => track.name = Some(child.string()),
                ids::LANGUAGE if !child.data.is_empty() => track.language = child.string(),
                ids::LANGUAGE_BCP47 => bcp47 = Some(child.string()).filter(|x| !x.is_empty()),
                ids::CODEC_ID => track.codec_id = child.string(),
                ids::CODEC_PRIVATE => {
                    track.codec_private = Some(Bytes::copy_from_slice(child.data));
                }
                ids::CODEC_DELAY => {
                    track.codec_delay = Duration::from_nanos(child.unsigned(0)?);
                }
                ids::SEEK_PRE_ROLL => {
                    track.seek_pre_roll = Duration::from_nanos(child.unsigned(0)?);
                }
                ids::VIDEO => track.video = Some(parse_video(&child)?),
                ids::AUDIO => track.audio = Some(parse_audio(&child)?),
                ids::CONTENT_ENCODINGS => track.encodings = parse_encodings(&child)?,
                _ => {}
            }
        }
        if track.number == 0 {
            return Err(Error::invalid(entry.offset, "a track without a number"));
        }
        if let Some(language) = bcp47 {
            track.language = language;
        }
        // Private data that cannot be decoded stays as it is: the track's frames cannot be
        // read either, and the other tracks can.
        if let Some(mut private) = track.codec_private.take() {
            for encoding in track.encodings.iter().filter(|x| x.private) {
                if matches!(encoding.kind, EncodingKind::Unsupported(_)) {
                    break;
                }
                private = encoding.undo(private, entry.offset)?;
            }
            track.codec_private = Some(private);
        }
        Ok(track)
    }
}

fn parse_video(element: &Element<'_>) -> Result<VideoTrack> {
    let mut size = (0, 0);
    let mut display = (None, None);
    let mut unit = 0;
    let mut crop = Crop::default();
    let mut interlaced = 0;
    let mut order = 2;
    let mut color = None;
    for child in element.children() {
        let child = child?;
        match child.id {
            ids::PIXEL_WIDTH => size.0 = pixels(&child)?,
            ids::PIXEL_HEIGHT => size.1 = pixels(&child)?,
            ids::PIXEL_CROP_LEFT => crop.left = pixels(&child)?,
            ids::PIXEL_CROP_TOP => crop.top = pixels(&child)?,
            ids::PIXEL_CROP_RIGHT => crop.right = pixels(&child)?,
            ids::PIXEL_CROP_BOTTOM => crop.bottom = pixels(&child)?,
            ids::DISPLAY_WIDTH => display.0 = Some(pixels(&child)?),
            ids::DISPLAY_HEIGHT => display.1 = Some(pixels(&child)?),
            ids::DISPLAY_UNIT => unit = child.unsigned(0)?,
            ids::FLAG_INTERLACED => interlaced = child.unsigned(0)?,
            ids::FIELD_ORDER => order = child.unsigned(2)?,
            ids::COLOUR => color = Some(parse_color(&child)?),
            _ => {}
        }
    }
    let shown = (
        size.0.saturating_sub(crop.left.saturating_add(crop.right)),
        size.1.saturating_sub(crop.top.saturating_add(crop.bottom)),
    );
    // Units 0 to 3 (pixels, centimetres, inches, aspect ratio) all give the shape; 4 is
    // "unknown". The display size defaults to the shown pixels, which are then square.
    let sample_aspect = if unit > 3 {
        None
    } else {
        // (display width / display height) / (shown width / shown height)
        Rational::new(display.0.unwrap_or(shown.0), display.1.unwrap_or(shown.1))
            .zip(Rational::new(shown.1, shown.0))
            .and_then(|(display, shown)| display.checked_mul(shown))
    };
    Ok(VideoTrack {
        pixel_width: size.0,
        pixel_height: size.1,
        crop,
        sample_aspect,
        field: field_info(interlaced, order),
        color,
    })
}

/// The field structure `FlagInterlaced` and `FieldOrder` describe.
const fn field_info(interlaced: u64, order: u64) -> Option<FieldInfo> {
    let order = match (interlaced, order) {
        (2, _) => return Some(FieldInfo::PROGRESSIVE),
        // 1 and 6 name the first displayed field with fields stored separately, 9 and 14
        // with interleaved ones.
        (1, 1 | 9) => FieldOrder::TopFirst,
        (1, 6 | 14) => FieldOrder::BottomFirst,
        _ => return None,
    };
    Some(FieldInfo {
        order,
        repeat_first_field: false,
    })
}

fn parse_color(element: &Element<'_>) -> Result<ColorInfo> {
    let mut color = ColorInfo::default();
    for child in element.children() {
        let child = child?;
        // 2 is "unspecified" in H.273.
        let code = |child: &Element<'_>| -> Result<u8> {
            Ok(u8::try_from(child.unsigned(2)?).unwrap_or(2))
        };
        match child.id {
            ids::MATRIX_COEFFICIENTS => color.matrix = MatrixCoefficients::from_h273(code(&child)?),
            ids::TRANSFER_CHARACTERISTICS => {
                color.transfer = TransferCharacteristics::from_h273(code(&child)?);
            }
            ids::PRIMARIES => color.primaries = ColorPrimaries::from_h273(code(&child)?),
            ids::RANGE if child.unsigned(0)? == 2 => color.range = ColorRange::Full,
            _ => {}
        }
    }
    Ok(color)
}

fn parse_audio(element: &Element<'_>) -> Result<AudioTrack> {
    let mut audio = AudioTrack {
        sample_rate: 8_000.0,
        output_sample_rate: None,
        channels: 1,
        bit_depth: None,
    };
    for child in element.children() {
        let child = child?;
        match child.id {
            ids::SAMPLING_FREQUENCY if !child.data.is_empty() => {
                audio.sample_rate = sample_rate(&child)?;
            }
            ids::OUTPUT_SAMPLING_FREQUENCY if !child.data.is_empty() => {
                audio.output_sample_rate = Some(sample_rate(&child)?);
            }
            ids::CHANNELS => {
                audio.channels = u32::try_from(child.unsigned(1)?)
                    .ok()
                    .filter(|x| *x != 0)
                    .ok_or_else(|| Error::invalid(child.offset, "not a channel count"))?;
            }
            ids::BIT_DEPTH => {
                audio.bit_depth = u32::try_from(child.unsigned(0)?).ok().filter(|x| *x != 0);
            }
            _ => {}
        }
    }
    Ok(audio)
}

fn sample_rate(element: &Element<'_>) -> Result<f64> {
    let rate = element.float()?;
    if rate.is_finite() && rate > 0.0 {
        Ok(rate)
    } else {
        Err(Error::invalid(element.offset, "not a sample rate"))
    }
}

fn pixels(element: &Element<'_>) -> Result<u32> {
    u32::try_from(element.unsigned(0)?)
        .map_err(|_| Error::invalid(element.offset, "a picture dimension is too large"))
}

/// One transformation applied to a track's data when it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoding {
    /// Whether it applies to the frames.
    frames: bool,
    /// Whether it applies to the codec private data.
    private: bool,
    kind: EncodingKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EncodingKind {
    /// These bytes were removed from the start of the data.
    HeaderStripping(Bytes),
    /// The data is a zlib stream.
    Zlib,
    Unsupported(&'static str),
}

impl Encoding {
    fn undo(&self, data: Bytes, offset: u64) -> Result<Bytes> {
        match &self.kind {
            EncodingKind::HeaderStripping(header) if header.is_empty() => Ok(data),
            EncodingKind::HeaderStripping(header) => {
                Ok([header.as_ref(), data.as_ref()].concat().into())
            }
            EncodingKind::Zlib => switchy_deflate::zlib_decompress(&data, MAX_DECOMPRESSED)
                .map(Bytes::from)
                .map_err(|_| Error::invalid(offset, "zlib-compressed data does not decompress")),
            EncodingKind::Unsupported(what) => Err(Error::Unsupported(what)),
        }
    }
}

/// A track's encodings in the order to undo them: highest `ContentEncodingOrder` first.
fn parse_encodings(element: &Element<'_>) -> Result<Vec<Encoding>> {
    let mut encodings = vec![];
    for child in element.children() {
        let child = child?;
        if child.id == ids::CONTENT_ENCODING {
            encodings.push(parse_encoding(&child)?);
        }
    }
    encodings.sort_by_key(|(order, _)| std::cmp::Reverse(*order));
    Ok(encodings
        .into_iter()
        .map(|(_, encoding)| encoding)
        .collect())
}

fn parse_encoding(element: &Element<'_>) -> Result<(u64, Encoding)> {
    let mut order = 0;
    let mut scope = 1;
    let mut encrypted = false;
    let mut algorithm = 0;
    let mut settings: &[u8] = &[];
    for child in element.children() {
        let child = child?;
        match child.id {
            ids::CONTENT_ENCODING_ORDER => order = child.unsigned(0)?,
            ids::CONTENT_ENCODING_SCOPE => scope = child.unsigned(1)?,
            ids::CONTENT_ENCODING_TYPE => encrypted = child.unsigned(0)? != 0,
            ids::CONTENT_COMPRESSION => {
                for child in child.children() {
                    let child = child?;
                    match child.id {
                        ids::CONTENT_COMP_ALGO => algorithm = child.unsigned(0)?,
                        ids::CONTENT_COMP_SETTINGS => settings = child.data,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let kind = match (encrypted, algorithm) {
        (true, _) => EncodingKind::Unsupported("encrypted tracks"),
        (false, 0) => EncodingKind::Zlib,
        (false, 1) => EncodingKind::Unsupported("bzlib-compressed tracks"),
        (false, 2) => EncodingKind::Unsupported("LZO-compressed tracks"),
        (false, 3) => EncodingKind::HeaderStripping(Bytes::copy_from_slice(settings)),
        _ => EncodingKind::Unsupported("tracks with an unknown compression"),
    };
    let encoding = Encoding {
        frames: scope & 1 != 0,
        private: scope & 2 != 0,
        kind,
    };
    Ok((order, encoding))
}
