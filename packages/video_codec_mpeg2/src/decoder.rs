//! The decoder: headers in, slices spread over threads, frames out in display order.

use std::collections::VecDeque;

use moosicbox_video_pipeline_models::{
    CodecConfig, FieldInfo, FieldOrder, PixelFormat, Rational, Timestamp, VideoCodec,
    VideoStreamSpec,
};
use switchy_thread::{
    sync::{Arc, Mutex, PoisonError},
    thread,
};

use crate::{
    bits::BitReader,
    error::DecodeError,
    frame::{DecodedFrame, PlanarBuffer},
    headers::{
        GroupHeader, PictureHeader, PictureType, QuantMatrices, SequenceHeader, SequenceInfo,
        Structure,
    },
    parser::{
        EXTENSION_START, FIRST_SLICE, GROUP_START, LAST_SLICE, PICTURE_START, SEQUENCE_END,
        SEQUENCE_HEADER, units,
    },
    slice::{Band, Picture, SliceDecoder},
};

/// How a [`Mpeg2Decoder`] works.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecoderOptions {
    /// How many threads decode a picture's slices, the calling one included. The output does
    /// not depend on it.
    pub threads: usize,
    /// The most pixels a picture may have. Larger ones are refused before anything is
    /// allocated for them.
    pub max_pixels: u32,
}

impl Default for DecoderOptions {
    /// The machine's parallelism, up to 8 threads, and pictures up to 4096×2304.
    fn default() -> Self {
        Self {
            threads: thread::available_parallelism().map_or(1, |threads| threads.get().min(8)),
            max_pixels: 4_096 * 2_304,
        }
    }
}

/// What a decoder has done so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DecoderStats {
    /// Coded pictures (frames or single fields) decoded.
    pub decoded_pictures: u64,
    /// Coded pictures left out because what they are predicted from is not there: before the
    /// first sequence header or intra picture, or after a cut.
    pub skipped_pictures: u64,
    /// Macroblocks that were damaged or missing and are concealed.
    pub damaged_macroblocks: u64,
}

/// A frame being decoded, or waiting for its second field.
struct Current {
    /// Not shared yet.
    buffer: Arc<PlanarBuffer>,
    /// The frame's header, or the first field's.
    header: PictureHeader,
    pts: Option<Timestamp>,
    damaged: u32,
}

/// The first of two field pictures.
enum FirstField {
    Decoded(Current),
    /// It could not be decoded, so neither can the second.
    Skipped(Structure, PictureType),
}

/// Extends timestamps over frames that have none.
#[derive(Default)]
struct Timeline {
    /// The last given timestamp, and the field periods shown since.
    anchor: Option<(Timestamp, i64)>,
}

impl Timeline {
    fn stamp(&mut self, given: Option<Timestamp>, duration: Timestamp) -> Option<Timestamp> {
        let (start, periods) = match (given, self.anchor) {
            (Some(given), _) => (given, 0),
            (None, Some(anchor)) => anchor,
            (None, None) => return None,
        };
        let pts = start.checked_add(Timestamp::new(periods, duration.base()));
        self.anchor = periods
            .checked_add(duration.ticks())
            .map(|periods| (start, periods));
        pts
    }
}

/// A slice's start code and the bytes after it.
type Slice<'a> = (u8, &'a [u8]);

/// An MPEG-1 and MPEG-2 video decoder.
///
/// Give it coded pictures with [`Self::send`] and take frames, in display order, with
/// [`Self::receive`]; end with [`Self::flush`].
///
/// ```rust
/// use moosicbox_video_codec_mpeg2::{DecodeError, DecodedFrame, ElementaryStreamParser, Mpeg2Decoder};
///
/// fn decode(stream: &[u8]) -> Result<Vec<DecodedFrame>, DecodeError> {
///     let mut parser = ElementaryStreamParser::new();
///     parser.push(stream, None);
///     parser.finish();
///
///     let mut decoder = Mpeg2Decoder::new();
///     while let Some(unit) = parser.next_unit() {
///         decoder.send(&unit.data, unit.pts)?;
///     }
///     decoder.flush();
///     Ok(std::iter::from_fn(|| decoder.receive()).collect())
/// }
/// # assert_eq!(decode(&[]).unwrap().len(), 0);
/// ```
pub struct Mpeg2Decoder {
    options: DecoderOptions,
    /// A sequence header whose extensions may still follow.
    pending_sequence: Option<SequenceHeader>,
    sequence: Option<SequenceInfo>,
    matrices: QuantMatrices,
    group: GroupHeader,
    /// Reference frames started since the last group header.
    group_references: u32,
    first_field: Option<FirstField>,
    /// The two last reference frames.
    older: Option<Arc<PlanarBuffer>>,
    newer: Option<Arc<PlanarBuffer>>,
    /// The newest reference frame, until the B frames shown before it are out.
    held: Option<DecodedFrame>,
    output: VecDeque<DecodedFrame>,
    timeline: Timeline,
    /// Buffers to use again once nobody else holds them.
    pool: Vec<Arc<PlanarBuffer>>,
    /// The first field as the second one's reference, while that is written into the frame.
    field_copy: Option<PlanarBuffer>,
    stats: DecoderStats,
}

impl Default for Mpeg2Decoder {
    fn default() -> Self {
        Self::with_options(DecoderOptions::default())
    }
}

impl Mpeg2Decoder {
    /// The most buffers kept for reuse: the references, the frame being decoded, and a queue
    /// of frames downstream.
    const POOL_SIZE: usize = 16;
    /// Threads are worth starting for this many macroblocks each (a DVD frame has 1350).
    const MACROBLOCKS_PER_THREAD: usize = 300;

    /// A decoder with default options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A decoder with `options`.
    #[must_use]
    pub fn with_options(options: DecoderOptions) -> Self {
        Self {
            options,
            pending_sequence: None,
            sequence: None,
            matrices: QuantMatrices::default(),
            group: GroupHeader {
                closed: false,
                broken: false,
            },
            group_references: 0,
            first_field: None,
            older: None,
            newer: None,
            held: None,
            output: VecDeque::new(),
            timeline: Timeline::default(),
            pool: Vec::new(),
            field_copy: None,
            stats: DecoderStats::default(),
        }
    }

    /// Reads the sequence header a container keeps apart from the pictures (Matroska's
    /// `CodecPrivate`).
    ///
    /// # Errors
    ///
    /// * [`DecodeError::WrongCodec`] if the configuration is for another codec
    /// * The errors of [`Self::send`] for a malformed header
    pub fn configure(&mut self, config: &CodecConfig) -> Result<(), DecodeError> {
        if config.codec() != VideoCodec::Mpeg2 {
            return Err(DecodeError::WrongCodec);
        }
        self.send(config.bytes(), None)?;
        self.start_sequence()
    }

    /// The sequence being decoded, once its header was read.
    #[must_use]
    pub const fn sequence(&self) -> Option<&SequenceInfo> {
        self.sequence.as_ref()
    }

    /// The stream as the rest of the pipeline describes it, with packet timestamps in
    /// `time_base`, once its sequence header was read.
    #[must_use]
    pub fn stream_spec(&self, time_base: Rational) -> Option<VideoStreamSpec> {
        self.sequence.map(|sequence| {
            VideoStreamSpec::new(VideoCodec::Mpeg2, sequence.frame, time_base)
                .with_frame_rate(sequence.frame_rate)
        })
    }

    /// What was decoded, skipped, and concealed so far.
    #[must_use]
    pub const fn stats(&self) -> DecoderStats {
        self.stats
    }

    /// Decodes `data`: whole coded pictures with their headers, as a Matroska block or an
    /// [`AccessUnit`](crate::AccessUnit) holds them. The two fields of a frame may come
    /// together or one by one. `pts` is when the first picture in `data` is shown.
    ///
    /// Pictures that lack what they are predicted from, as the first ones after a seek may, are
    /// skipped and counted in [`Self::stats`]. Damaged slices are concealed.
    ///
    /// # Errors
    ///
    /// The first problem found; the rest of `data` is decoded all the same.
    ///
    /// * [`DecodeError::InvalidSequence`] or [`DecodeError::InvalidPicture`] if a header is
    ///   malformed
    /// * [`DecodeError::Unsupported`] if the stream is scalable
    /// * [`DecodeError::TooLarge`] if the pictures exceed [`DecoderOptions::max_pixels`]
    pub fn send(&mut self, data: &[u8], pts: Option<Timestamp>) -> Result<(), DecodeError> {
        let mut result = Ok(());
        let mut keep_first = |step: Result<(), DecodeError>| {
            if result.is_ok() {
                result = step;
            }
        };
        let mut pts = pts;
        let mut picture: Option<PictureHeader> = None;
        let mut slices: Vec<Slice<'_>> = Vec::new();

        for (code, payload) in units(data) {
            match code {
                FIRST_SLICE..=LAST_SLICE => slices.push((code, payload)),
                EXTENSION_START => keep_first(self.extension(payload, &mut picture)),
                PICTURE_START | SEQUENCE_HEADER | GROUP_START | SEQUENCE_END => {
                    if let Some(picture) = picture.take() {
                        keep_first(self.picture(picture, &slices, pts.take()));
                    }
                    slices.clear();
                    match code {
                        SEQUENCE_HEADER => match SequenceHeader::parse(payload) {
                            Ok(header) => self.pending_sequence = Some(header),
                            Err(error) => keep_first(Err(error)),
                        },
                        SEQUENCE_END => self.end_sequence(),
                        _ => {
                            keep_first(self.start_sequence());
                            if code == GROUP_START {
                                self.group = GroupHeader::parse(payload);
                                self.group_references = 0;
                            } else {
                                match PictureHeader::parse(payload) {
                                    Ok(header) => picture = Some(header),
                                    Err(error) => keep_first(Err(error)),
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(picture) = picture {
            keep_first(self.picture(picture, &slices, pts.take()));
        }
        result
    }

    /// The next frame in display order, or `None` until more is sent.
    pub fn receive(&mut self) -> Option<DecodedFrame> {
        self.output.pop_front()
    }

    /// Ends the stream: the frames still held back for reordering come out.
    pub fn flush(&mut self) {
        self.finish_first_field();
        self.release_held();
    }

    /// Drops everything decoded and waiting, for a seek. The sequence header is kept, so
    /// decoding can go on at any intra picture.
    pub fn reset(&mut self) {
        self.first_field = None;
        self.held = None;
        self.output.clear();
        self.timeline = Timeline::default();
        self.forget_references();
    }

    fn forget_references(&mut self) {
        self.older = None;
        self.newer = None;
        self.group = GroupHeader {
            closed: false,
            broken: false,
        };
        self.group_references = 0;
    }

    fn end_sequence(&mut self) {
        self.flush();
        self.forget_references();
    }

    fn extension(
        &mut self,
        payload: &[u8],
        picture: &mut Option<PictureHeader>,
    ) -> Result<(), DecodeError> {
        let mut reader = BitReader::new(payload);
        match (reader.read(4), &mut self.pending_sequence, picture) {
            (1, Some(sequence), _) => sequence.read_extension(&mut reader),
            (2, Some(sequence), _) => {
                sequence.read_display(&mut reader);
                Ok(())
            }
            (3, _, _) => {
                self.matrices.read_extension(&mut reader);
                Ok(())
            }
            (5, sequence @ Some(_), _) => {
                *sequence = None;
                Err(DecodeError::Unsupported("scalable coding"))
            }
            (8, _, Some(picture)) if self.sequence.is_some_and(|sequence| !sequence.mpeg1) => {
                picture.read_extension(&mut reader)
            }
            _ => Ok(()),
        }
    }

    /// Puts a sequence header into effect once its extensions are read.
    fn start_sequence(&mut self) -> Result<(), DecodeError> {
        let Some(header) = self.pending_sequence.take() else {
            return Ok(());
        };
        let info = header.info()?;
        let (width, height) = (info.frame.width.get(), info.frame.height.get());
        if u64::from(width) * u64::from(height) > u64::from(self.options.max_pixels) {
            self.end_sequence();
            self.sequence = None;
            return Err(DecodeError::TooLarge {
                width,
                height,
                max_pixels: self.options.max_pixels,
            });
        }
        let same_pictures = self.sequence.is_some_and(|old| {
            (old.frame.width, old.frame.height, old.frame.format)
                == (info.frame.width, info.frame.height, info.frame.format)
                && (old.mpeg1, old.progressive) == (info.mpeg1, info.progressive)
        });
        if !same_pictures {
            self.end_sequence();
            self.pool.clear();
            self.field_copy = None;
        }
        self.matrices = header.matrices;
        self.sequence = Some(info);
        Ok(())
    }

    /// Decodes one coded picture.
    fn picture(
        &mut self,
        header: PictureHeader,
        slices: &[Slice<'_>],
        pts: Option<Timestamp>,
    ) -> Result<(), DecodeError> {
        let Some(sequence) = self.sequence else {
            self.stats.skipped_pictures += 1;
            return Ok(());
        };
        if !sequence.mpeg1 && !header.extended {
            return Err(DecodeError::InvalidPicture("missing coding extension"));
        }
        if sequence.progressive && header.structure != Structure::Frame {
            return Err(DecodeError::InvalidPicture(
                "field picture in a progressive sequence",
            ));
        }
        if !sequence.mpeg1 && header.kind == PictureType::D {
            return Err(DecodeError::InvalidPicture("D picture in MPEG-2"));
        }

        match self.first_field.take() {
            Some(FirstField::Decoded(current)) if pairs(&current.header, &header) => {
                self.second_field(&sequence, current, &header, slices);
                return Ok(());
            }
            Some(FirstField::Skipped(structure, kind))
                if is_pair((structure, kind), (header.structure, header.kind)) =>
            {
                self.stats.skipped_pictures += 1;
                return Ok(());
            }
            other => {
                self.first_field = other;
                self.finish_first_field();
            }
        }

        if matches!(header.kind, PictureType::I | PictureType::P) {
            self.group_references += 1;
        }
        let Some((forward, backward)) = self.references(header.kind) else {
            self.stats.skipped_pictures += 1;
            if header.structure != Structure::Frame {
                self.first_field = Some(FirstField::Skipped(header.structure, header.kind));
            }
            return Ok(());
        };

        let mut current = Current {
            buffer: self.take_buffer(&sequence),
            header,
            pts,
            damaged: 0,
        };
        if let Some(buffer) = Arc::get_mut(&mut current.buffer) {
            let references = [[forward.as_deref(); 2], [backward.as_deref(); 2]];
            current.damaged = decode_slices(
                &sequence,
                &self.matrices,
                self.options.threads,
                &current.header,
                slices,
                buffer,
                references,
                forward.as_deref().or(self.newer.as_deref()),
            );
        }
        self.stats.decoded_pictures += 1;
        if current.header.structure == Structure::Frame {
            self.complete(&sequence, current);
        } else {
            self.first_field = Some(FirstField::Decoded(current));
        }
        Ok(())
    }

    /// The forward and backward references of a new frame of type `kind`, or `None` when one it
    /// needs is missing.
    #[allow(clippy::type_complexity)] // a pair, used once
    fn references(
        &self,
        kind: PictureType,
    ) -> Option<(Option<Arc<PlanarBuffer>>, Option<Arc<PlanarBuffer>>)> {
        match kind {
            PictureType::I | PictureType::D => Some((None, None)),
            PictureType::P => self.newer.clone().map(|newer| (Some(newer), None)),
            PictureType::B => {
                let newer = self.newer.clone()?;
                // B pictures right after a group's first reference are shown before it, and
                // predicted from the group before unless this one is closed.
                let leading = self.group_references == 1;
                if leading && self.group.broken && !self.group.closed {
                    return None;
                }
                let forward = match &self.older {
                    Some(older) => older.clone(),
                    None if leading && self.group.closed => newer.clone(),
                    None => return None,
                };
                Some((Some(forward), Some(newer)))
            }
        }
    }

    /// Decodes the second field of `current`.
    fn second_field(
        &mut self,
        sequence: &SequenceInfo,
        mut current: Current,
        header: &PictureHeader,
        slices: &[Slice<'_>],
    ) {
        let (forward, backward) = match header.kind {
            PictureType::P => (self.newer.clone(), None),
            kind => self.references(kind).unwrap_or((None, None)),
        };
        // A P field is predicted from the two fields before it: the frame's first field, and
        // the field of its own parity in the frame before.
        let first_field = if header.kind == PictureType::P {
            match &mut self.field_copy {
                Some(copy) => copy.clone_from(&current.buffer),
                empty => *empty = Some(PlanarBuffer::clone(&current.buffer)),
            }
            self.field_copy.as_ref()
        } else {
            None
        };
        if let Some(buffer) = Arc::get_mut(&mut current.buffer) {
            let mut references = [[forward.as_deref(); 2], [backward.as_deref(); 2]];
            if let Some(first_field) = first_field {
                let parity = header.structure.parity().unwrap_or(0);
                references[0][1 - parity] = Some(first_field);
                references[0][parity] = forward.as_deref().or(Some(first_field));
            }
            current.damaged += decode_slices(
                sequence,
                &self.matrices,
                self.options.threads,
                header,
                slices,
                buffer,
                references,
                forward.as_deref().or(self.newer.as_deref()),
            );
        }
        self.stats.decoded_pictures += 1;
        self.complete(sequence, current);
    }

    /// Shows a first field whose second never came, its lines doubled.
    fn finish_first_field(&mut self) {
        let (Some(FirstField::Decoded(mut current)), Some(sequence)) =
            (self.first_field.take(), self.sequence)
        else {
            return;
        };
        if let Some(buffer) = Arc::get_mut(&mut current.buffer) {
            let missing = 1 - current.header.structure.parity().unwrap_or(0);
            let strides = [0, 1, 2].map(|plane| buffer.stride(plane));
            for (plane, stride) in buffer.planes_mut().iter_mut().zip(strides) {
                for lines in plane.chunks_exact_mut(stride * 2) {
                    let (top, bottom) = lines.split_at_mut(stride);
                    if missing == 0 {
                        top.copy_from_slice(bottom);
                    } else {
                        bottom.copy_from_slice(top);
                    }
                }
            }
            current.damaged = current
                .damaged
                .saturating_add(as_count(sequence.mb_width() * sequence.mb_height() / 2));
        }
        self.complete(&sequence, current);
    }

    /// Puts a decoded frame where it is shown, and keeps it as a reference if it is one.
    fn complete(&mut self, sequence: &SequenceInfo, current: Current) {
        let header = &current.header;
        if self.pool.len() < Self::POOL_SIZE {
            self.pool.push(Arc::clone(&current.buffer));
        }
        self.stats.damaged_macroblocks += u64::from(current.damaged);
        let top_field_first = match header.structure {
            Structure::Frame => header.top_field_first,
            first => first == Structure::TopField,
        };
        let is_frame = header.structure == Structure::Frame;
        let progressive_frame = is_frame && header.progressive_frame;
        // In progressive sequences the flags repeat whole frames instead of a field.
        let periods = match (
            header.repeat_first_field,
            sequence.progressive,
            top_field_first,
        ) {
            (false, _, _) => 2,
            (true, false, _) => 3,
            (true, true, false) => 4,
            (true, true, true) => 6,
        };
        let order = if progressive_frame || sequence.progressive {
            FieldOrder::Progressive
        } else if top_field_first {
            FieldOrder::TopFirst
        } else {
            FieldOrder::BottomFirst
        };
        let rate = sequence.frame_rate;
        // Rates are at most 60·4 frames of 1001·32 ticks, so twice the terms fit.
        let field_period =
            Rational::new(rate.den(), rate.num() * 2).unwrap_or_else(|| rate.inverse());
        let frame = DecodedFrame {
            spec: sequence.frame,
            field: FieldInfo {
                order,
                repeat_first_field: header.repeat_first_field && !sequence.progressive,
            },
            pts: current.pts,
            duration: Timestamp::new(periods, field_period),
            picture_type: header.kind,
            top_field_first,
            progressive_frame,
            temporal_reference: header.temporal_reference,
            damaged_macroblocks: current.damaged,
            buffer: current.buffer,
        };

        if matches!(header.kind, PictureType::I | PictureType::P) {
            self.release_held();
            self.older = self.newer.replace(Arc::clone(&frame.buffer));
            if sequence.low_delay {
                self.show(frame);
            } else {
                self.held = Some(frame);
            }
        } else {
            self.show(frame);
        }
    }

    fn release_held(&mut self) {
        if let Some(frame) = self.held.take() {
            self.show(frame);
        }
    }

    fn show(&mut self, mut frame: DecodedFrame) {
        frame.pts = self.timeline.stamp(frame.pts, frame.duration);
        self.output.push_back(frame);
    }

    /// A buffer for a frame of `sequence` that nobody else holds.
    fn take_buffer(&mut self, sequence: &SequenceInfo) -> Arc<PlanarBuffer> {
        let (format, mb_width, mb_height) = (
            sequence.frame.format,
            sequence.mb_width(),
            sequence.mb_height(),
        );
        for (i, buffer) in self.pool.iter_mut().enumerate() {
            if Arc::get_mut(buffer).is_some() && buffer.matches(format, mb_width, mb_height) {
                return self.pool.swap_remove(i);
            }
        }
        Arc::new(PlanarBuffer::new(format, mb_width, mb_height))
    }
}

fn is_pair(first: (Structure, PictureType), second: (Structure, PictureType)) -> bool {
    let opposite = matches!(
        (first.0, second.0),
        (Structure::TopField, Structure::BottomField)
            | (Structure::BottomField, Structure::TopField)
    );
    opposite
        && match first.1 {
            PictureType::I => matches!(second.1, PictureType::I | PictureType::P),
            kind => kind == second.1,
        }
}

/// Whether `second` is the other field of the frame `first` began.
fn pairs(first: &PictureHeader, second: &PictureHeader) -> bool {
    first.temporal_reference == second.temporal_reference
        && is_pair(
            (first.structure, first.kind),
            (second.structure, second.kind),
        )
}

fn as_count(macroblocks: usize) -> u32 {
    u32::try_from(macroblocks).unwrap_or(u32::MAX)
}

/// A band and the slices that start in it, by macroblock row.
struct Task<'a> {
    band: Band<'a>,
    slices: &'a [(usize, &'a [u8])],
}

impl Task<'_> {
    fn run(self, picture: &Picture<'_>) {
        let mut decoder = SliceDecoder::new(picture, self.band);
        for &(row, data) in self.slices {
            // What a damaged slice leaves undecoded is concealed afterwards.
            let _ = decoder.decode(row, data);
        }
    }
}

/// Decodes a picture's slices into `buffer`, conceals what is missing from `conceal_from`, and
/// returns how many macroblocks that were.
#[allow(clippy::too_many_arguments)]
fn decode_slices(
    sequence: &SequenceInfo,
    matrices: &QuantMatrices,
    threads: usize,
    header: &PictureHeader,
    slices: &[Slice<'_>],
    buffer: &mut PlanarBuffer,
    references: [[Option<&PlanarBuffer>; 2]; 2],
    conceal_from: Option<&PlanarBuffer>,
) -> u32 {
    let is_field = header.structure != Structure::Frame;
    let mb_width = sequence.mb_width();
    let mb_height = sequence.mb_height() / if is_field { 2 } else { 1 };
    let format = sequence.frame.format;
    let picture = Picture::new(
        header,
        matrices,
        sequence.mpeg1,
        format,
        mb_width,
        mb_height,
        sequence.frame.height.get() > 2_800,
        references,
    );

    let mut slices = slices
        .iter()
        .filter_map(|&(code, data)| Some((picture.slice_row(code, data)?, data)))
        .collect::<Vec<_>>();
    slices.sort_by_key(|&(row, _)| row);

    // MPEG-2 slices stay in their row; MPEG-1 ones may run on to the picture's end.
    let band_rows = if sequence.mpeg1 { mb_height } else { 1 };
    let strides = [0, 1, 2].map(|plane| buffer.stride(plane));
    let shift_y = format.chroma_shift().1;
    let band_lines = picture.row_lines() * band_rows;
    let mut decoded = vec![false; mb_width * mb_height];

    let mut tasks = Vec::with_capacity(mb_height / band_rows);
    let mut rest = slices.as_slice();
    let [luma, cb, cr] = buffer.planes_mut();
    let chroma_size = strides[1] * (band_lines >> shift_y);
    let planes = luma
        .chunks_mut(strides[0] * band_lines)
        .zip(cb.chunks_mut(chroma_size).zip(cr.chunks_mut(chroma_size)));
    let bands = planes.zip(decoded.chunks_mut(mb_width * band_rows));
    for (index, ((luma, (cb, cr)), decoded)) in bands.enumerate() {
        let first_row = index * band_rows;
        let count = rest.partition_point(|&(row, _)| row < first_row + band_rows);
        let (own, others) = rest.split_at(count);
        rest = others;
        if !own.is_empty() {
            tasks.push(Task {
                band: Band {
                    first_row,
                    planes: [luma, cb, cr],
                    strides,
                    decoded,
                },
                slices: own,
            });
        }
    }

    let threads = threads
        .min(tasks.len())
        .min(1 + mb_width * mb_height / Mpeg2Decoder::MACROBLOCKS_PER_THREAD);
    if threads > 1 {
        let queue = Mutex::new(tasks.into_iter());
        let work = || {
            loop {
                let task = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                let Some(task) = task else {
                    break;
                };
                task.run(&picture);
            }
        };
        thread::scope(|scope| {
            for _ in 1..threads {
                scope.spawn(work);
            }
            work();
        });
    } else {
        for task in tasks {
            task.run(&picture);
        }
    }

    let mut damaged = 0;
    for (address, _) in decoded.iter().enumerate().filter(|(_, decoded)| !**decoded) {
        damaged += 1;
        let (column, row) = (address % mb_width, address / mb_width);
        conceal(buffer, format, header.structure, column, row, conceal_from);
    }
    damaged
}

/// Fills a macroblock with the same place of `from`, or with black.
fn conceal(
    buffer: &mut PlanarBuffer,
    format: PixelFormat,
    structure: Structure,
    column: usize,
    row: usize,
    from: Option<&PlanarBuffer>,
) {
    let (shift_x, shift_y) = format.chroma_shift();
    let strides = [0, 1, 2].map(|plane| buffer.stride(plane));
    for (plane, samples) in buffer.planes_mut().iter_mut().enumerate() {
        let (width, height) = if plane == 0 {
            (16, 16)
        } else {
            (16 >> shift_x, 16 >> shift_y)
        };
        for line in row * height..(row + 1) * height {
            let line = structure.parity().map_or(line, |parity| line * 2 + parity);
            let start = line * strides[plane] + column * width;
            let Some(to) = samples.get_mut(start..start + width) else {
                continue;
            };
            match from.and_then(|from| from.plane(plane).get(start..start + width)) {
                Some(from) => to.copy_from_slice(from),
                None => to.fill(if plane == 0 { 16 } else { 128 }),
            }
        }
    }
}
