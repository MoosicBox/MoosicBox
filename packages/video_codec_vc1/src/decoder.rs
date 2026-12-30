//! The decoder: packets in, pictures out in display order.

use std::{collections::VecDeque, sync::Arc};

use moosicbox_video_pipeline_models::{
    BackendKind, Capabilities, CodecConfig, FieldInfo, FieldOrder, FrameSpec, PixelFormat,
    Rational, Timestamp, VideoCodec,
};

use crate::{
    bdu::{Unit, UnitKind, units},
    bits::BitReader,
    field::Distances,
    filter::Residual,
    frame::{Frame, Lines, Lut, intensity_tables},
    grid::Grid,
    headers::{EntryPoint, SequenceHeader},
    picture::{Coding, FrameHeader, Kind, Layer, SliceHeader},
    picture_decoder::{Colocated, Picture, SliceDecoder, Source},
};

/// The name this backend has in a registry and in its "why not" reasons.
pub const BACKEND_NAME: &str = "vc1";

/// The widest picture decoded (level 4 allows 2048).
pub const MAX_WIDTH: u32 = 4_096;
/// The tallest picture decoded (level 4 allows 1536).
pub const MAX_HEIGHT: u32 = 4_096;

/// What this backend decodes.
#[must_use]
pub fn capabilities() -> Capabilities {
    Capabilities {
        codecs: [VideoCodec::Vc1].into(),
        pixel_formats: [PixelFormat::Yuv420p].into(),
        max_width: MAX_WIDTH,
        max_height: MAX_HEIGHT,
        ..Capabilities::new(BACKEND_NAME, BackendKind::Native)
    }
}

/// Why decoding failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Vc1Error {
    /// The out-of-band configuration has no readable sequence header, or belongs to another
    /// codec.
    #[error("invalid decoder configuration: {0}")]
    Config(String),
    /// The stream uses something this decoder does not handle.
    #[error("unsupported VC-1 stream: {0}")]
    Unsupported(String),
    /// A packet is damaged. Later packets can still be sent; pictures decoded from what was
    /// readable still come out.
    #[error("damaged VC-1 packet: {0}")]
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

/// One access unit of the stream, as a container delivers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet<'a> {
    /// Bitstream data units with their start codes. A lone frame may come without one, as some
    /// containers store it.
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

/// Changes of brightness for luma and chroma.
type Luts = Arc<[Lut; 2]>;

/// A picture that others refer to.
#[derive(Debug, Clone)]
struct Anchor {
    frame: Arc<Frame>,
    /// Of the frame, or of its top and bottom field.
    grids: Arc<[Grid; 2]>,
    coding: Coding,
    /// Changes of brightness that later pictures applied to the lines of each parity.
    luts: [Option<Luts>; 2],
    /// `REFDIST`, for pictures that refer to fields before this one.
    reference_distance: u32,
}

impl Anchor {
    fn source(&self) -> Source<'_> {
        Source {
            frame: Some(&self.frame),
            interlaced: self.coding != Coding::Progressive,
            luts: [0, 1].map(|parity| self.luts[parity].as_deref()),
        }
    }

    fn change_brightness(&mut self, changes: &[Option<Luts>; 2]) {
        for (lut, change) in self.luts.iter_mut().zip(changes) {
            compose(lut, change.as_ref());
        }
    }

    /// The frame with its changes of brightness, which a skipped picture repeats.
    fn repeated(&self) -> Arc<Frame> {
        if self.luts == [None, None] {
            return Arc::clone(&self.frame);
        }
        let mut frame = Frame::clone(&self.frame);
        for (index, plane) in frame.planes.iter_mut().enumerate() {
            for (line, samples) in plane.data.chunks_exact_mut(plane.stride).enumerate() {
                if let Some(luts) = &self.luts[line % 2] {
                    let lut = &luts[usize::from(index > 0)];
                    for sample in samples {
                        *sample = lut[usize::from(*sample)];
                    }
                }
            }
        }
        Arc::new(frame)
    }
}

/// Applies `change` after what `lut` does.
fn compose(lut: &mut Option<Luts>, change: Option<&Luts>) {
    let Some(change) = change else {
        return;
    };
    *lut = Some(lut.as_ref().map_or_else(
        || Arc::clone(change),
        |before| {
            Arc::new(
                [0, 1].map(|plane| before[plane].map(|sample| change[plane][usize::from(sample)])),
            )
        },
    ));
}

/// The timing of a packet, until a picture takes it.
#[derive(Debug, Clone, Copy, Default)]
struct Timing {
    pts: Option<Timestamp>,
    duration: Option<Timestamp>,
}

/// A frame while it is decoded, field by field.
struct Work {
    frame: Frame,
    /// Of the frame, or of its top and bottom field.
    grids: [Grid; 2],
    /// Changes of brightness that its second field applied to the first.
    luts: [Option<Luts>; 2],
}

/// A software VC-1 decoder for the Advanced profile.
///
/// Call [`send`](Self::send) with each access unit in stream order and
/// [`receive`](Self::receive) until it returns `None` after each; at the end of the stream
/// [`flush`](Self::flush) and drain once more.
#[derive(Debug)]
pub struct Vc1Decoder {
    sequence: Option<SequenceHeader>,
    entry: Option<EntryPoint>,
    /// The two latest references, the later one last.
    anchors: [Option<Anchor>; 2],
    /// The latest reference is shown once the B pictures before it are.
    held: Option<DecodedPicture>,
    ready: VecDeque<DecodedPicture>,
    residual: Residual,
    residual_size: (usize, usize),
}

impl Vc1Decoder {
    /// A decoder for a stream. `config` holds the sequence and entry-point headers a container
    /// keeps apart; `None` if they are in the stream, as on Blu-ray discs.
    ///
    /// # Errors
    ///
    /// * [`Vc1Error::Config`] if `config` belongs to another codec or has no sequence header
    /// * [`Vc1Error::Unsupported`] if its headers describe a stream this decoder does not
    ///   handle, such as one of the Simple or Main profile
    /// * [`Vc1Error::Damaged`] if its headers are damaged
    pub fn new(config: Option<&CodecConfig>) -> Result<Self, Vc1Error> {
        let mut decoder = Self {
            sequence: None,
            entry: None,
            anchors: [None, None],
            held: None,
            ready: VecDeque::new(),
            residual: Residual::default(),
            residual_size: (0, 0),
        };
        match config {
            None => {}
            Some(CodecConfig::Vc1(headers)) => {
                for unit in units(headers, false) {
                    decoder.read_header(&unit)?;
                }
                if decoder.sequence.is_none() {
                    return Err(Vc1Error::Config("no sequence header".to_string()));
                }
            }
            Some(other) => {
                return Err(Vc1Error::Config(format!(
                    "a {} configuration",
                    other.codec()
                )));
            }
        }
        Ok(decoder)
    }

    /// The shape of the pictures that the latest headers describe, once there are any.
    #[must_use]
    pub fn spec(&self) -> Option<FrameSpec> {
        let sequence = self.sequence.as_ref()?;
        let (width, height) = self
            .entry
            .as_ref()
            .map_or((sequence.max_width, sequence.max_height), |entry| {
                (entry.width, entry.height)
            });
        frame_spec(sequence, width, height)
    }

    /// The frames per second that the latest sequence header states, if it does.
    #[must_use]
    pub fn frame_rate(&self) -> Option<Rational> {
        self.sequence.as_ref()?.frame_rate
    }

    /// Takes one access unit. Pictures whose references are not there, as after a start in the
    /// middle of a stream, are passed over.
    ///
    /// # Errors
    ///
    /// * [`Vc1Error::Damaged`] if part of it cannot be read; what could be is still used, and
    ///   later packets can be sent
    /// * [`Vc1Error::Unsupported`] if the stream uses something this decoder does not handle
    pub fn send(&mut self, packet: &Packet<'_>) -> Result<(), Vc1Error> {
        let mut timing = Timing {
            pts: packet.pts,
            duration: packet.duration,
        };
        let units = units(packet.data, self.entry.is_some());
        let mut first_error = Ok(());
        let mut rest = &units[..];
        while let Some((unit, after)) = rest.split_first() {
            let result = if unit.kind == UnitKind::Frame {
                // Its other units: a second field, slices, and data that is passed over.
                let count = after
                    .iter()
                    .take_while(|unit| {
                        matches!(
                            unit.kind,
                            UnitKind::Field | UnitKind::Slice | UnitKind::Other(_)
                        )
                    })
                    .count();
                let picture = &rest[..=count];
                rest = &after[count..];
                // Only the first picture of a packet has the packet's time.
                self.decode_picture(picture, std::mem::take(&mut timing))
            } else {
                rest = after;
                self.read_header(unit)
            };
            first_error = first_error.and(result);
        }
        first_error
    }

    /// The next picture in display order, or `None` until more packets are sent.
    ///
    /// # Errors
    ///
    /// * None today; the signature is that of the pipeline's decoders
    #[allow(clippy::unnecessary_wraps)]
    pub fn receive(&mut self) -> Result<Option<DecodedPicture>, Vc1Error> {
        Ok(self.ready.pop_front())
    }

    /// Ends the stream: every picture still held comes out of [`receive`](Self::receive).
    /// Packets may follow; they start a new stream.
    pub fn flush(&mut self) {
        self.ready.extend(self.held.take());
        self.anchors = [None, None];
    }

    /// Drops all pictures, for a seek. The headers stay, and decoding continues with the next
    /// I picture.
    pub fn reset(&mut self) {
        self.flush();
        self.ready.clear();
    }

    fn read_header(&mut self, unit: &Unit<'_>) -> Result<(), Vc1Error> {
        let data = unit.unescape();
        let mut bits = BitReader::new(&data);
        match unit.kind {
            UnitKind::SequenceHeader => {
                let sequence = SequenceHeader::read(&mut bits)?;
                if self.sequence.as_ref() != Some(&sequence) {
                    self.ready.extend(self.held.take());
                    self.anchors = [None, None];
                    self.entry = None;
                    self.sequence = Some(sequence);
                }
            }
            UnitKind::EntryPoint => {
                let Some(sequence) = &self.sequence else {
                    return Err(Vc1Error::Damaged(
                        "an entry point before any sequence header".to_string(),
                    ));
                };
                let entry = EntryPoint::read(&mut bits, sequence)?;
                if entry.width > MAX_WIDTH || entry.height > MAX_HEIGHT {
                    return Err(Vc1Error::Unsupported(format!(
                        "a {}x{} picture",
                        entry.width, entry.height
                    )));
                }
                let size = |entry: &EntryPoint| (entry.width, entry.height);
                if self.entry.as_ref().map(size) != Some(size(&entry)) || entry.broken_link {
                    self.ready.extend(self.held.take());
                    self.anchors = [None, None];
                }
                self.entry = Some(entry);
            }
            UnitKind::EndOfSequence => self.flush(),
            // Units of a picture without its start.
            UnitKind::Slice | UnitKind::Field | UnitKind::Frame | UnitKind::Other(_) => {}
        }
        Ok(())
    }

    /// Decodes a picture, which is one frame, from its units.
    fn decode_picture(&mut self, units: &[Unit<'_>], timing: Timing) -> Result<(), Vc1Error> {
        let (Some(sequence), Some(entry)) = (self.sequence.clone(), self.entry.clone()) else {
            return Err(Vc1Error::Damaged(
                "a picture before any sequence and entry-point header".to_string(),
            ));
        };
        let data: Vec<_> = units.iter().map(Unit::unescape).collect();
        let mut bits = BitReader::new(&data[0]);
        let header = FrameHeader::read(&mut bits, &sequence, &entry)?;
        let shape = Shape::new(&entry, &header);
        let info = PictureInfo::new(&sequence, &entry, &header, timing)?;

        if header.kinds[0] == Kind::Skipped {
            self.repeat(&header, &shape, info);
            return Ok(());
        }
        let is_b = !header.kinds[0].is_anchor();
        let missing = match header.kinds {
            [Kind::I | Kind::Bi, Kind::I | Kind::Bi] => false,
            [Kind::I, _] => header.coding != Coding::Fields,
            [Kind::P, _] => self.anchors[1].is_none(),
            _ => self.anchors.iter().any(Option::is_none),
        };
        if missing {
            log::debug!("passing over a picture without its references");
            return Ok(());
        }
        if self.residual_size != (shape.columns, shape.frame_rows) {
            self.residual_size = (shape.columns, shape.frame_rows);
            self.residual = Residual::new(shape.columns, shape.frame_rows);
        }

        let mut work = Work {
            frame: Frame::new(
                entry.width as usize,
                entry.height as usize,
                shape.columns,
                shape.frame_rows,
            ),
            grids: Default::default(),
            luts: [None, None],
        };
        let mut result = Ok(());
        let mut from = 0;
        for field in 0..if header.coding == Coding::Fields {
            2
        } else {
            1
        } {
            let mut to = units.len();
            let second = units.iter().position(|unit| unit.kind == UnitKind::Field);
            match (field, second) {
                (0, Some(second)) if header.coding == Coding::Fields => to = second,
                (0, _) => {}
                (_, Some(second)) => {
                    from = second;
                    bits = BitReader::new(&data[from]);
                }
                (_, None) => {
                    let error = "a picture without its second field".to_string();
                    result = result.and(Err(Vc1Error::Damaged(error)));
                    break;
                }
            }
            let context = FieldContext {
                sequence: &sequence,
                entry: &entry,
                header: &header,
                shape: &shape,
                field,
            };
            let layer = match context.layer(&mut bits, &header) {
                Ok(layer) => layer,
                Err(error) if field == 0 => return Err(error),
                Err(error) => {
                    result = result.and(Err(error));
                    break;
                }
            };
            let (slices, error) = context.slices(&units[from + 1..to], &data[from + 1..to]);
            let decoded = self.decode_field(&context, &layer, &mut bits, &slices, &mut work);
            result = result.and(error).and(decoded);
        }

        let frame = Arc::new(work.frame);
        let picture = info.picture(Arc::clone(&frame));
        if is_b {
            self.ready.push_back(picture);
        } else {
            self.push_anchor(
                Anchor {
                    frame,
                    grids: Arc::new(work.grids),
                    coding: header.coding,
                    luts: work.luts,
                    reference_distance: header.reference_distance,
                },
                picture,
            );
        }
        result
    }

    /// Decodes a frame, or one of its fields, from its first `bits` and the `slices` after it.
    fn decode_field(
        &mut self,
        context: &FieldContext<'_>,
        layer: &Layer,
        bits: &mut BitReader<'_>,
        slices: &[Slice<'_>],
        work: &mut Work,
    ) -> Result<(), Vc1Error> {
        let &FieldContext {
            entry,
            header,
            shape,
            field,
            ..
        } = context;
        let in_fields = header.coding == Coding::Fields;
        let is_b = !layer.kind.is_anchor();
        let bottom = (field == 1) == header.top_first;
        let parity = usize::from(in_fields && bottom);

        let mut changes = layer
            .intensity
            .map(|change| change.map(|change| Arc::new(intensity_tables(change))));
        if !in_fields {
            changes = [changes[0].clone(), changes[0].clone()];
        }
        if field == 1 {
            // The field of the other parity is in this frame.
            compose(
                &mut work.luts[1 - parity],
                changes[1 - parity].take().as_ref(),
            );
        }
        if let Some(anchor) = &mut self.anchors[1] {
            anchor.change_brightness(&changes);
        }

        let after = self.anchors[1].as_ref().filter(|_| is_b);
        let distances = if is_b {
            let distance = after.map_or(0, |anchor| anchor.reference_distance);
            Distances::of_b(layer.fraction.scale(), distance, field == 1)
        } else {
            Distances::of_p(header.reference_distance, field == 1)
        };
        let grid = &mut work.grids[parity];
        *grid = Grid::new(shape.columns, shape.rows);
        grid.half = in_fields && layer.motion.half;
        let mut picture = Picture {
            layer,
            loop_filter: entry.loop_filter,
            overlap: entry.overlap,
            // Interlaced frames ignore it.
            fast_chroma: entry.fast_chroma && header.coding != Coding::InterlacedFrame,
            rounding: header.rounding,
            sources: sources(&self.anchors, header, field, parity, &work.luts),
            distances,
            colocated: after.map(|anchor| Colocated {
                grid: &anchor.grids[parity],
            }),
            frame: &mut work.frame,
            lines: if in_fields {
                Lines::field(bottom)
            } else {
                Lines::All
            },
            grid,
            residual: &mut self.residual,
        };
        let end = |index: usize| slices.get(index).map_or(shape.rows, |slice| slice.row);
        let mut result = SliceDecoder::new(&mut picture, 0).decode(bits, end(0));
        for (index, slice) in slices.iter().enumerate() {
            picture.layer = slice.layer.as_ref().unwrap_or(layer);
            let decoder = SliceDecoder::new(&mut picture, slice.row);
            let decoded = decoder.decode(&mut slice.bits.clone(), end(index + 1));
            result = result.and(decoded);
        }
        result
    }

    /// Takes a new reference; the one before it can be shown now.
    fn push_anchor(&mut self, anchor: Anchor, picture: DecodedPicture) {
        self.anchors.swap(0, 1);
        self.anchors[1] = Some(anchor);
        self.ready.extend(self.held.replace(picture));
    }

    /// A skipped picture: the latest reference again.
    fn repeat(&mut self, header: &FrameHeader, shape: &Shape, info: PictureInfo) {
        let Some(last) = &self.anchors[1] else {
            log::debug!("passing over a repeated picture without its reference");
            return;
        };
        let frame = last.repeated();
        let grid = Grid::new(shape.columns, shape.rows);
        let anchor = Anchor {
            frame: Arc::clone(&frame),
            grids: Arc::new([grid, Grid::default()]),
            coding: header.coding,
            luts: [None, None],
            reference_distance: 0,
        };
        self.push_anchor(anchor, info.picture(frame));
    }
}

/// The references of a picture, or of one field of it with parity `parity`.
fn sources<'a>(
    anchors: &'a [Option<Anchor>; 2],
    header: &FrameHeader,
    field: usize,
    parity: usize,
    own_luts: &'a [Option<Luts>; 2],
) -> [[Source<'a>; 2]; 2] {
    let source = |anchor: &'a Option<Anchor>| anchor.as_ref().map_or_default(Anchor::source);
    let [before, after] = [source(&anchors[0]), source(&anchors[1])];
    if header.kinds[field] != Kind::B {
        // References are the latest anchor and the first field.
        let mut sources = [after; 2];
        if field == 1 {
            sources[1 - parity] = own_source(own_luts);
        }
        return [sources, [after; 2]];
    }
    let mut backward = [before; 2];
    if field == 1 {
        backward[1 - parity] = own_source(own_luts);
    }
    [backward, [after; 2]]
}

fn own_source(luts: &[Option<Luts>; 2]) -> Source<'_> {
    Source {
        frame: None,
        interlaced: true,
        luts: [0, 1].map(|parity| luts[parity].as_deref()),
    }
}

/// The size of a picture in macroblocks.
#[derive(Debug, Clone, Copy)]
struct Shape {
    columns: usize,
    /// Of the picture, which may be a field.
    rows: usize,
    frame_rows: usize,
}

impl Shape {
    const fn new(entry: &EntryPoint, header: &FrameHeader) -> Self {
        let (width, height) = (entry.width as usize, entry.height as usize);
        let field_rows = height.div_ceil(2).div_ceil(16);
        let (rows, frame_rows) = match header.coding {
            Coding::Progressive => (height.div_ceil(16), height.div_ceil(16)),
            Coding::InterlacedFrame => (height.div_ceil(16), 2 * field_rows),
            Coding::Fields => (field_rows, 2 * field_rows),
        };
        Self {
            columns: width.div_ceil(16),
            rows,
            frame_rows,
        }
    }
}

/// A slice after the first one of a picture or field.
struct Slice<'a> {
    row: usize,
    bits: BitReader<'a>,
    layer: Option<Layer>,
}

/// What the header units say about a frame or one of its fields.
struct FieldContext<'a> {
    sequence: &'a SequenceHeader,
    entry: &'a EntryPoint,
    header: &'a FrameHeader,
    shape: &'a Shape,
    field: usize,
}

impl FieldContext<'_> {
    /// Reads the rest of a picture header, which every field has of its own.
    fn layer(&self, bits: &mut BitReader<'_>, header: &FrameHeader) -> Result<Layer, Vc1Error> {
        let kind = header.kinds[self.field];
        let size = (self.shape.columns, self.shape.rows);
        Layer::read(bits, self.sequence, self.entry, header, kind, size)
    }

    /// The slices among `units`, in order, and what was wrong with others.
    fn slices<'d>(
        &self,
        units: &[Unit<'_>],
        data: &'d [std::borrow::Cow<'_, [u8]>],
    ) -> (Vec<Slice<'d>>, Result<(), Vc1Error>) {
        let mut slices: Vec<Slice<'d>> = Vec::new();
        let mut result = Ok(());
        for (unit, data) in units.iter().zip(data) {
            if unit.kind != UnitKind::Slice {
                continue;
            }
            let after = slices.last().map_or(0, |slice| slice.row);
            match self.slice(BitReader::new(data), after) {
                Ok(slice) => slices.push(slice),
                Err(error) => result = result.and(Err(error)),
            }
        }
        (slices, result)
    }

    fn slice<'d>(&self, mut bits: BitReader<'d>, after: usize) -> Result<Slice<'d>, Vc1Error> {
        let start = SliceHeader::read(&mut bits);
        let row = start.row.checked_sub(self.field * self.shape.rows);
        let Some(row) = row.filter(|row| (after + 1..self.shape.rows).contains(row)) else {
            return Err(Vc1Error::Damaged(format!("a slice at row {}", start.row)));
        };
        let layer = if start.has_picture_header {
            let header = FrameHeader::read(&mut bits, self.sequence, self.entry)?;
            if header.coding != self.header.coding || header.kinds != self.header.kinds {
                return Err(Vc1Error::Damaged("a slice of another picture".to_string()));
            }
            Some(self.layer(&mut bits, &header)?)
        } else {
            None
        };
        Ok(Slice { row, bits, layer })
    }
}

/// The shape of the pictures of a sequence.
fn frame_spec(sequence: &SequenceHeader, width: u32, height: u32) -> Option<FrameSpec> {
    let mut spec = FrameSpec::new(PixelFormat::Yuv420p, width, height)?;
    if let Some(aspect) = sequence.sample_aspect {
        spec = spec.with_sample_aspect(aspect);
    }
    if let Some(color) = sequence.color {
        spec = spec.with_color(color);
    }
    Some(spec)
}

/// What is known of a picture besides its samples.
#[derive(Debug, Clone, Copy)]
struct PictureInfo {
    spec: FrameSpec,
    field: FieldInfo,
    repeat_frame: u32,
    range_map: [Option<u8>; 2],
    timing: Timing,
}

impl PictureInfo {
    fn new(
        sequence: &SequenceHeader,
        entry: &EntryPoint,
        header: &FrameHeader,
        timing: Timing,
    ) -> Result<Self, Vc1Error> {
        let spec = frame_spec(sequence, entry.width, entry.height)
            .ok_or_else(|| Vc1Error::Unsupported("an empty picture".to_string()))?;
        let order = match (header.coding, header.top_first) {
            (Coding::Progressive, _) => FieldOrder::Progressive,
            _ if sequence.segmented => FieldOrder::Progressive,
            (_, true) => FieldOrder::TopFirst,
            (_, false) => FieldOrder::BottomFirst,
        };
        Ok(Self {
            spec,
            field: FieldInfo {
                order,
                repeat_first_field: header.repeat_first_field,
            },
            repeat_frame: header.repeat_frame,
            range_map: entry.range_map,
            timing,
        })
    }

    const fn picture(self, frame: Arc<Frame>) -> DecodedPicture {
        DecodedPicture { frame, info: self }
    }
}

/// A decoded picture. Both fields of an interlaced picture are woven into one frame.
#[derive(Clone)]
pub struct DecodedPicture {
    frame: Arc<Frame>,
    info: PictureInfo,
}

impl std::fmt::Debug for DecodedPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedPicture")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl DecodedPicture {
    /// The picture's shape: the size the stream codes, not that of whole macroblocks.
    #[must_use]
    pub const fn spec(&self) -> &FrameSpec {
        &self.info.spec
    }

    /// How the picture is interlaced.
    #[must_use]
    pub const fn field(&self) -> FieldInfo {
        self.info.field
    }

    /// How many more times a progressive picture is to be shown, for streams that mark film
    /// at a higher frame rate so.
    #[must_use]
    pub const fn repeat_frame(&self) -> u32 {
        self.info.repeat_frame
    }

    /// The time its packet had.
    #[must_use]
    pub const fn pts(&self) -> Option<Timestamp> {
        self.info.timing.pts
    }

    /// The duration its packet had.
    #[must_use]
    pub const fn duration(&self) -> Option<Timestamp> {
        self.info.timing.duration
    }

    /// Copies plane `plane` (Y, U, V) into `out`, whose rows start `stride` bytes apart. Bytes
    /// between rows are left alone.
    ///
    /// # Errors
    ///
    /// * [`Vc1Error::Buffer`] if the picture has no such plane, `stride` is shorter than a row,
    ///   or `out` is too short
    pub fn copy_plane(&self, plane: usize, out: &mut [u8], stride: usize) -> Result<(), Vc1Error> {
        let (row_bytes, rows) = self
            .info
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
            return Err(Vc1Error::Buffer {
                plane,
                row_bytes,
                rows,
            });
        }
        let source = &self.frame.planes[plane];
        let stretch = self.info.range_map[usize::from(plane > 0)].map(|factor| {
            let stretched =
                |sample: usize| (((sample as i32 - 128) * i32::from(factor) + 4) >> 3) + 128;
            std::array::from_fn::<u8, 256, _>(|sample| stretched(sample).clamp(0, 255) as u8)
        });
        for (target, source) in out
            .chunks_mut(stride)
            .zip(source.data.chunks_exact(source.stride))
            .take(rows)
        {
            let (target, source) = (&mut target[..row_bytes], &source[..row_bytes]);
            match &stretch {
                None => target.copy_from_slice(source),
                Some(table) => {
                    for (target, &sample) in target.iter_mut().zip(source) {
                        *target = table[usize::from(sample)];
                    }
                }
            }
        }
        Ok(())
    }

    /// The planes without padding, in new buffers.
    #[must_use]
    pub fn to_planes(&self) -> Vec<Vec<u8>> {
        (0..self.info.spec.format.plane_count())
            .filter_map(|plane| {
                let (row_bytes, rows) = self.info.spec.plane_size(plane)?;
                let mut out = vec![0; row_bytes as usize * rows as usize];
                self.copy_plane(plane, &mut out, row_bytes as usize)
                    .ok()
                    .map(|()| out)
            })
            .collect()
    }
}
