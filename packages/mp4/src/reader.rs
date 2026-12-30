//! Reading init segments and fragments back.

use std::num::NonZeroU32;

use bytes::Bytes;
use moosicbox_video_pipeline_models::{
    CodecConfig, ColorInfo, ColorPrimaries, ColorRange, MatrixCoefficients, Rational, Timestamp,
    TransferCharacteristics,
};

use crate::{
    boxes::{BoxRef, Boxes, Fields},
    entry::{AacConfig, OpusConfig, OpusMapping, SampleEntry, VideoEntry, descriptor},
    error::{Error, Result},
    fragment::{DEFAULT_BASE_IS_MOOF, Fragment, NOT_SYNC, Sample, TrackFragment, run},
    init::{Edit, InitSegment, Track, seconds},
};

/// The size of what precedes the boxes in a video sample entry.
const VIDEO_ENTRY_SIZE: usize = 78;
/// The size of what precedes the boxes in an audio sample entry.
const AUDIO_ENTRY_SIZE: usize = 28;

impl InitSegment {
    /// Reads the tracks from the `moov` of `bytes`, an init segment or a whole file.
    ///
    /// # Errors
    ///
    /// * If the file is malformed, or lacks a box that describes a track
    /// * If a track's codec is not one this crate writes
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let file = BoxRef {
            kind: *b"file",
            offset: 0,
            data_offset: 0,
            data: bytes,
        };
        let moov = file.child(*b"moov")?;
        let (version, _, mut fields) = moov.child(*b"mvhd")?.full()?;
        fields.versioned(version)?;
        fields.versioned(version)?;
        let timescale = read_timescale(&mut fields, &moov)?;
        let mut tracks = vec![];
        for child in moov.children() {
            let child = child?;
            if child.kind == *b"trak" {
                tracks.push(read_track(&child, timescale)?);
            }
        }
        let duration = match moov.find(*b"mvex")?.map(|x| x.find(*b"mehd")).transpose()? {
            Some(Some(mehd)) => {
                let (version, _, mut fields) = mehd.full()?;
                Some(timestamp(fields.versioned(version)?, timescale, &mehd)?)
            }
            _ => None,
        };
        Ok(Self { tracks, duration })
    }
}

fn read_timescale(fields: &mut Fields<'_>, at: &BoxRef<'_>) -> Result<NonZeroU32> {
    NonZeroU32::new(fields.u32()?).ok_or_else(|| Error::malformed(at.offset, "a timescale of zero"))
}

fn timestamp(ticks: u64, timescale: NonZeroU32, at: &BoxRef<'_>) -> Result<Timestamp> {
    i64::try_from(ticks)
        .map(|x| Timestamp::new(x, seconds(timescale)))
        .map_err(|_| Error::malformed(at.offset, "a time is out of range"))
}

fn read_track(trak: &BoxRef<'_>, movie_timescale: NonZeroU32) -> Result<Track> {
    let (version, _, mut fields) = trak.child(*b"tkhd")?.full()?;
    fields.versioned(version)?;
    fields.versioned(version)?;
    let id = fields.u32()?;

    let mdhd = trak.descendant(&[*b"mdia", *b"mdhd"])?;
    let (version, _, mut fields) = mdhd.full()?;
    fields.versioned(version)?;
    fields.versioned(version)?;
    let timescale = read_timescale(&mut fields, &mdhd)?;
    fields.versioned(version)?;
    let packed = fields.u16()?;
    let language = [10, 5, 0].map(|x| 0x60 + (packed >> x & 0x1F).to_be_bytes()[1]);

    let edit = match trak.find(*b"edts")? {
        Some(edts) => read_edit(&edts.child(*b"elst")?, timescale, movie_timescale)?,
        None => None,
    };
    let stsd = trak.descendant(&[*b"mdia", *b"minf", *b"stbl", *b"stsd"])?;
    let (_, _, mut fields) = stsd.full()?;
    fields.u32()?;
    let entry = Boxes::new(fields.rest(), stsd.data_offset + 8)
        .next()
        .ok_or_else(|| Error::malformed(stsd.offset, "it has no sample entry"))??;
    Ok(Track {
        id,
        timescale,
        entry: read_entry(&entry)?,
        language,
        edit,
    })
}

fn read_edit(
    elst: &BoxRef<'_>,
    timescale: NonZeroU32,
    movie_timescale: NonZeroU32,
) -> Result<Option<Edit>> {
    let (version, _, mut fields) = elst.full()?;
    match fields.u32()? {
        0 => return Ok(None),
        1 => {}
        _ => return Err(Error::Unsupported("more than one edit")),
    }
    let duration = fields.versioned(version)?;
    let start = fields.versioned(version)?;
    let empty = if version == 0 {
        u32::MAX.into()
    } else {
        u64::MAX
    };
    if start == empty {
        return Err(Error::Unsupported("empty edits"));
    }
    let duration = if duration == 0 {
        None
    } else {
        let ticks = timestamp(duration, movie_timescale, elst)?
            .rescale(seconds(timescale))
            .and_then(|x| u64::try_from(x.ticks()).ok())
            .ok_or_else(|| Error::malformed(elst.offset, "a time is out of range"))?;
        Some(ticks)
    };
    Ok(Some(Edit { start, duration }))
}

fn read_entry(entry: &BoxRef<'_>) -> Result<SampleEntry> {
    match &entry.kind {
        b"avc1" => read_video(entry, *b"avcC", CodecConfig::Avc),
        b"hvc1" => read_video(entry, *b"hvcC", CodecConfig::Hevc),
        b"av01" => read_video(entry, *b"av1C", CodecConfig::Av1),
        b"mp4a" => {
            let mut fields = entry.fields();
            fields.bytes(16)?;
            let channels = fields.u16()?;
            fields.bytes(6)?;
            let sample_rate = fields.u32()? >> 16;
            let esds = after(entry, AUDIO_ENTRY_SIZE)?.child(*b"esds")?;
            let (audio_specific_config, bitrate) = read_esds(&esds)?;
            Ok(SampleEntry::Aac(AacConfig {
                audio_specific_config,
                channels,
                sample_rate,
                bitrate,
            }))
        }
        b"Opus" => read_opus(&after(entry, AUDIO_ENTRY_SIZE)?.child(*b"dOps")?),
        _ => Err(Error::Unsupported("the codec of a track")),
    }
}

/// `entry` without its first `size` bytes, leaving the boxes in it.
fn after<'a>(entry: &BoxRef<'a>, size: usize) -> Result<BoxRef<'a>> {
    let mut fields = entry.fields();
    fields.bytes(size)?;
    Ok(BoxRef {
        data: fields.rest(),
        data_offset: entry.data_offset + size,
        ..*entry
    })
}

fn read_video(
    entry: &BoxRef<'_>,
    config_kind: [u8; 4],
    config: fn(Vec<u8>) -> CodecConfig,
) -> Result<SampleEntry> {
    let mut fields = entry.fields();
    fields.bytes(24)?;
    let width = fields.u16()?;
    let height = fields.u16()?;
    let boxes = after(entry, VIDEO_ENTRY_SIZE)?;
    let sample_aspect = match boxes.find(*b"pasp")? {
        Some(pasp) => {
            let mut fields = pasp.fields();
            Rational::new(fields.u32()?, fields.u32()?)
                .ok_or_else(|| Error::malformed(pasp.offset, "pixels without a shape"))?
        }
        None => Rational::ONE,
    };
    let color = match boxes.find(*b"colr")? {
        Some(colr) if colr.data.starts_with(b"nclx") => Some(read_color(&colr)?),
        _ => None,
    };
    Ok(SampleEntry::Video(VideoEntry {
        config: config(boxes.child(config_kind)?.data.to_vec()),
        width,
        height,
        sample_aspect,
        color,
    }))
}

fn read_color(colr: &BoxRef<'_>) -> Result<ColorInfo> {
    let mut fields = colr.fields();
    fields.bytes(4)?;
    // 2 is "unspecified" in H.273
    let mut code = || Ok::<_, Error>(u8::try_from(fields.u16()?).unwrap_or(2));
    Ok(ColorInfo {
        primaries: ColorPrimaries::from_h273(code()?),
        transfer: TransferCharacteristics::from_h273(code()?),
        matrix: MatrixCoefficients::from_h273(code()?),
        range: if fields.u8()? & 0x80 == 0 {
            ColorRange::Limited
        } else {
            ColorRange::Full
        },
    })
}

/// The `AudioSpecificConfig` and the average bitrate.
fn read_esds(esds: &BoxRef<'_>) -> Result<(Vec<u8>, u32)> {
    let (_, _, mut fields) = esds.full()?;
    let mut stream = read_descriptor(&mut fields, descriptor::ES, esds)?;
    stream.bytes(2)?;
    if stream.u8()? & 0xE0 != 0 {
        return Err(Error::Unsupported("streams that refer to others"));
    }
    let mut decoder = read_descriptor(&mut stream, descriptor::DECODER_CONFIG, esds)?;
    if decoder.u8()? != 0x40 {
        return Err(Error::Unsupported("mp4a audio other than AAC"));
    }
    decoder.bytes(8)?;
    let bitrate = decoder.u32()?;
    let config = read_descriptor(&mut decoder, descriptor::DECODER_SPECIFIC, esds)?;
    Ok((config.rest().to_vec(), bitrate))
}

/// The fields of the descriptor here, which must have the tag `tag`.
fn read_descriptor<'a>(fields: &mut Fields<'a>, tag: u8, at: &BoxRef<'a>) -> Result<Fields<'a>> {
    if fields.u8()? != tag {
        return Err(Error::malformed(at.offset, "an unexpected descriptor"));
    }
    let mut length = 0;
    for _ in 0..4 {
        let byte = fields.u8()?;
        length = length << 7 | usize::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            break;
        }
    }
    let data = fields.bytes(length)?;
    Ok(BoxRef { data, ..*at }.fields())
}

fn read_opus(dops: &BoxRef<'_>) -> Result<SampleEntry> {
    let mut fields = dops.fields();
    if fields.u8()? != 0 {
        return Err(Error::Unsupported("a newer version of dOps"));
    }
    let channels = fields.u8()?;
    let pre_skip = fields.u16()?;
    let input_sample_rate = fields.u32()?;
    let output_gain = fields.u16()?.cast_signed();
    let mapping = match fields.u8()? {
        0 => None,
        family => Some(OpusMapping {
            family,
            streams: fields.u8()?,
            coupled_streams: fields.u8()?,
            channel_mapping: fields.bytes(channels.into())?.to_vec(),
        }),
    };
    let config = OpusConfig {
        channels,
        pre_skip,
        input_sample_rate,
        output_gain,
        mapping,
    };
    config.validate()?;
    Ok(SampleEntry::Opus(config))
}

impl Fragment {
    /// Reads all fragments in `bytes`, a media segment or a whole file.
    ///
    /// Values that neither a run of samples nor its track fragment gives are zero, which is
    /// what the init segments of this crate say they are.
    ///
    /// # Errors
    ///
    /// * If the file is malformed, or a sample's data is outside of it
    /// * If a track has more than one `traf` in a fragment, or data offsets do not count from
    ///   the `moof`
    pub fn read_all(bytes: &[u8]) -> Result<Vec<Self>> {
        let file = Bytes::copy_from_slice(bytes);
        let mut fragments = vec![];
        for moof in Boxes::new(bytes, 0) {
            let moof = moof?;
            if moof.kind != *b"moof" {
                continue;
            }
            let (_, _, mut fields) = moof.child(*b"mfhd")?.full()?;
            let sequence = fields.u32()?;
            let mut tracks: Vec<TrackFragment> = vec![];
            for traf in moof.children() {
                let traf = traf?;
                if traf.kind != *b"traf" {
                    continue;
                }
                let track = read_track_fragment(&file, &moof, &traf)?;
                if tracks.iter().any(|x| x.track_id == track.track_id) {
                    return Err(Error::Unsupported("a track twice in a fragment"));
                }
                tracks.push(track);
            }
            fragments.push(Self { sequence, tracks });
        }
        Ok(fragments)
    }
}

/// What `tfhd` says about the samples that do not say it themselves.
#[derive(Debug, Clone, Copy, Default)]
struct Defaults {
    duration: u32,
    size: u32,
    flags: u32,
}

fn read_track_fragment(
    file: &Bytes,
    moof: &BoxRef<'_>,
    traf: &BoxRef<'_>,
) -> Result<TrackFragment> {
    let (_, flags, mut fields) = traf.child(*b"tfhd")?.full()?;
    if flags & 1 != 0 || flags & DEFAULT_BASE_IS_MOOF == 0 {
        return Err(Error::Unsupported("data offsets not from the moof"));
    }
    let track_id = fields.u32()?;
    if flags & 0x02 != 0 {
        fields.u32()?; // sample description index
    }
    let mut optional = |flag| {
        if flags & flag == 0 {
            Ok(0)
        } else {
            fields.u32()
        }
    };
    let defaults = Defaults {
        duration: optional(0x08)?,
        size: optional(0x10)?,
        flags: optional(0x20)?,
    };
    let (version, _, mut fields) = traf.child(*b"tfdt")?.full()?;
    let base_decode_time = fields.versioned(version)?;
    let mut samples = vec![];
    // A run without a data offset follows the one before
    let mut position = moof.offset;
    for trun in traf.children() {
        let trun = trun?;
        if trun.kind == *b"trun" {
            position = read_run(file, moof, &trun, defaults, position, &mut samples)?;
        }
    }
    Ok(TrackFragment {
        track_id,
        base_decode_time,
        samples,
    })
}

/// Adds the samples of a `trun` to `samples`, returning where their data ends.
fn read_run(
    file: &Bytes,
    moof: &BoxRef<'_>,
    trun: &BoxRef<'_>,
    defaults: Defaults,
    mut position: usize,
    samples: &mut Vec<Sample>,
) -> Result<usize> {
    let outside = || Error::malformed(trun.offset, "a sample is outside of the file");
    let (version, flags, mut fields) = trun.full()?;
    let count = fields.u32()?;
    if flags & run::DATA_OFFSET != 0 {
        let offset = isize::try_from(fields.u32()?.cast_signed()).map_err(|_| outside())?;
        position = moof.offset.checked_add_signed(offset).ok_or_else(outside)?;
    }
    let first_flags = if flags & run::FIRST_SAMPLE_FLAGS == 0 {
        None
    } else {
        Some(fields.u32()?)
    };
    for index in 0..count {
        // More samples than bytes take no space, and are not real
        if samples.len() >= file.len() {
            return Err(Error::malformed(trun.offset, "it has too many samples"));
        }
        let mut field = |flag, default| {
            if flags & flag == 0 {
                Ok(default)
            } else {
                fields.u32()
            }
        };
        let duration = field(run::DURATION, defaults.duration)?;
        let size = field(run::SIZE, defaults.size)?;
        let mut sample_flags = field(run::FLAGS, defaults.flags)?;
        let composition_offset = field(run::COMPOSITION_OFFSET, 0)?;
        if let Some(first) = first_flags.filter(|_| index == 0) {
            sample_flags = first;
        }
        let end = usize::try_from(size)
            .ok()
            .and_then(|x| x.checked_add(position))
            .filter(|x| *x <= file.len())
            .ok_or_else(outside)?;
        samples.push(Sample {
            data: file.slice(position..end),
            duration,
            composition_offset: if version == 0 {
                i32::try_from(composition_offset)
                    .map_err(|_| Error::malformed(trun.offset, "a time is out of range"))?
            } else {
                composition_offset.cast_signed()
            },
            keyframe: sample_flags & NOT_SYNC == 0,
        });
        position = end;
    }
    Ok(position)
}
