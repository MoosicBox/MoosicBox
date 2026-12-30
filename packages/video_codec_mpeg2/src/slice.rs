//! Decoding slices into samples (6.2.4 to 6.2.6 and clause 7).
//!
//! A picture is decoded in [`Band`]s of macroblock rows. Bands borrow disjoint parts of the
//! frame, so threads decode them side by side without sharing anything they write.

use moosicbox_video_pipeline_models::PixelFormat;

use crate::{
    bits::BitReader,
    frame::PlanarBuffer,
    headers::{PictureHeader, PictureType, QuantMatrices},
    idct::inverse_dct,
    motion::{Source, predict},
    tables::{
        ADDRESS_INCREMENT, ALTERNATE_SCAN, CODED_BLOCK_PATTERN, COEFFICIENTS_ONE,
        COEFFICIENTS_ZERO, CoefficientVlc, DC_SIZE_CHROMA, DC_SIZE_LUMA, INCREMENT_ESCAPE,
        INCREMENT_STUFFING, MB_BACKWARD, MB_FORWARD, MB_INTRA, MB_PATTERN, MB_QUANT, MB_TYPE_B,
        MB_TYPE_D, MB_TYPE_I, MB_TYPE_P, MOTION_CODE, NON_LINEAR_SCALE, RUN_END, RUN_ESCAPE,
        RUN_INVALID, Vlc, ZIGZAG_SCAN,
    },
};

/// The slice cannot be decoded further: a code that does not exist, or a value out of range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Damaged;

type Result<T> = core::result::Result<T, Damaged>;

/// A motion vector in half samples, horizontal then vertical.
type Vector = [i32; 2];

/// Everything the slices of one picture share.
pub struct Picture<'a> {
    pub header: &'a PictureHeader,
    pub mpeg1: bool,
    pub format: PixelFormat,
    pub mb_width: usize,
    /// Height of the picture (of the field, for a field picture) in macroblocks.
    pub mb_height: usize,
    /// The frame's height is above 2800 lines, so slices carry three more position bits.
    pub tall: bool,
    /// Quantiser matrices in scan order: intra, non-intra, chroma intra, chroma non-intra.
    weights: [[u16; 64]; 4],
    /// Where each coefficient goes in the transposed block [`inverse_dct`] takes.
    scan: [u8; 64],
    /// Reference frames by direction (forward, backward) and by the parity of the field
    /// wanted; for frame prediction both parities are the same frame.
    pub references: [[Option<&'a PlanarBuffer>; 2]; 2],
}

impl<'a> Picture<'a> {
    #[allow(clippy::too_many_arguments)] // gathers a picture's context in one place
    pub fn new(
        header: &'a PictureHeader,
        matrices: &QuantMatrices,
        mpeg1: bool,
        format: PixelFormat,
        mb_width: usize,
        mb_height: usize,
        tall: bool,
        references: [[Option<&'a PlanarBuffer>; 2]; 2],
    ) -> Self {
        let scan = if header.alternate_scan {
            &ALTERNATE_SCAN
        } else {
            &ZIGZAG_SCAN
        };
        // 4:2:0 has no chroma matrices of its own.
        let own_chroma = format != PixelFormat::Yuv420p;
        let (chroma_intra, chroma_non_intra) = if own_chroma {
            (&matrices.chroma_intra, &matrices.chroma_non_intra)
        } else {
            (&matrices.intra, &matrices.non_intra)
        };
        let in_scan_order =
            |matrix: &[u8; 64]| core::array::from_fn(|i| u16::from(matrix[usize::from(scan[i])]));
        Self {
            header,
            mpeg1,
            format,
            mb_width,
            mb_height,
            tall,
            weights: [
                in_scan_order(&matrices.intra),
                in_scan_order(&matrices.non_intra),
                in_scan_order(chroma_intra),
                in_scan_order(chroma_non_intra),
            ],
            scan: core::array::from_fn(|i| (scan[i] & 7) << 3 | scan[i] >> 3),
            references,
        }
    }

    /// Lines of the frame one macroblock row covers.
    pub const fn row_lines(&self) -> usize {
        if self.header.structure.parity().is_some() {
            32
        } else {
            16
        }
    }

    /// The macroblock row a slice starts in, from its start code and first bits, or `None`
    /// when that is below the picture.
    pub fn slice_row(&self, code: u8, data: &[u8]) -> Option<usize> {
        let high = if self.tall {
            usize::from(data.first()? >> 5)
        } else {
            0
        };
        let row = (high << 7) + usize::from(code) - 1;
        (row < self.mb_height).then_some(row)
    }
}

/// Some macroblock rows of the frame being decoded.
pub struct Band<'a> {
    pub first_row: usize,
    /// The rows' samples in the three planes.
    pub planes: [&'a mut [u8]; 3],
    pub strides: [usize; 3],
    /// Which macroblocks were decoded, row by row.
    pub decoded: &'a mut [bool],
}

/// How a macroblock's motion vectors are laid out (`frame_motion_type`, `field_motion_type`).
#[derive(Clone, Copy)]
enum Motion {
    Frame,
    /// Two field predictions in a frame picture, or one in a field picture.
    Field,
    /// Upper and lower halves apart, in a field picture.
    Split,
    DualPrime,
}

/// Decodes slices into one band.
pub struct SliceDecoder<'p, 'b> {
    picture: &'p Picture<'p>,
    band: Band<'b>,
    vlc: &'static CoefficientVlc,
    /// `[first or second][direction][horizontal or vertical]`; vertical components are in
    /// frame lines in frame pictures.
    predictors: [[Vector; 2]; 2],
    /// The DC of the block before, by component.
    dc: [i32; 3],
    scale: i32,
    /// Transposed coefficients, all zero between blocks.
    block: [[f32; 8]; 8],
}

impl<'p, 'b> SliceDecoder<'p, 'b> {
    pub fn new(picture: &'p Picture<'p>, band: Band<'b>) -> Self {
        Self {
            picture,
            band,
            vlc: if picture.header.intra_vlc_format {
                &COEFFICIENTS_ONE
            } else {
                &COEFFICIENTS_ZERO
            },
            predictors: [[[0; 2]; 2]; 2],
            dc: [0; 3],
            scale: 0,
            block: [[0.0; 8]; 8],
        }
    }

    /// Decodes the slice `data` (after its start code) that starts in macroblock row `row`.
    ///
    /// # Errors
    ///
    /// * If the slice is damaged; what was decoded up to there is kept
    pub fn decode(&mut self, row: usize, data: &[u8]) -> Result<()> {
        let mut reader = BitReader::new(data);
        if self.picture.tall {
            reader.read(3);
        }
        self.read_scale(&mut reader)?;
        while reader.flag() {
            reader.read(8); // intra_slice and reserved bits, or extra information
            if reader.overrun() {
                return Err(Damaged);
            }
        }
        self.reset_dc();
        self.predictors = [[[0; 2]; 2]; 2];

        let mb_width = self.picture.mb_width;
        // The position before the slice's first macroblock.
        let mut address = row * mb_width;
        address += self.read_increment(&mut reader)? - 1;
        let mut last_kind = self.macroblock(&mut reader, address)?;
        loop {
            reader.refill();
            if reader.overrun() {
                return Err(Damaged);
            }
            if reader.peek(23) == 0 {
                return Ok(());
            }
            let increment = self.read_increment(&mut reader)?;
            for skipped in address + 1..address + increment {
                self.skip_macroblock(skipped, last_kind)?;
            }
            address += increment;
            last_kind = self.macroblock(&mut reader, address)?;
        }
    }

    const fn reset_dc(&mut self) {
        self.dc = [128 << self.picture.header.intra_dc_precision; 3];
    }

    fn read_scale(&mut self, reader: &mut BitReader<'_>) -> Result<()> {
        let code = reader.read(5);
        if code == 0 {
            return Err(Damaged);
        }
        self.scale = if self.picture.header.non_linear_scale {
            i32::from(NON_LINEAR_SCALE[code as usize & 31])
        } else {
            code.cast_signed() * 2
        };
        Ok(())
    }

    fn read_increment(&self, reader: &mut BitReader<'_>) -> Result<usize> {
        let mut increment = 0;
        loop {
            match read_vlc(reader, &ADDRESS_INCREMENT)? {
                INCREMENT_ESCAPE => increment += 33,
                INCREMENT_STUFFING if self.picture.mpeg1 => {}
                INCREMENT_STUFFING => return Err(Damaged),
                value => return Ok(increment + usize::from(value)),
            }
            if increment > self.picture.mb_width * self.picture.mb_height {
                return Err(Damaged);
            }
        }
    }

    /// The column and row of macroblock `address`, when it is in this band.
    fn locate(&self, address: usize) -> Result<(usize, usize)> {
        let index = address
            .checked_sub(self.band.first_row * self.picture.mb_width)
            .ok_or(Damaged)?;
        if index >= self.band.decoded.len() {
            return Err(Damaged);
        }
        Ok((
            address % self.picture.mb_width,
            address / self.picture.mb_width,
        ))
    }

    const fn mark_decoded(&mut self, address: usize) {
        let index = address - self.band.first_row * self.picture.mb_width;
        self.band.decoded[index] = true;
    }

    /// Predicts a macroblock the stream left out (7.6.6). `last_kind` is the type of the one
    /// before.
    fn skip_macroblock(&mut self, address: usize, last_kind: u8) -> Result<()> {
        let (column, row) = self.locate(address)?;
        self.reset_dc();
        let directions = match self.picture.header.kind {
            PictureType::P => {
                self.predictors = [[[0; 2]; 2]; 2];
                MB_FORWARD
            }
            PictureType::B if last_kind & MB_INTRA == 0 => last_kind,
            _ => return Err(Damaged),
        };
        self.predict_whole(column, row, directions)?;
        self.mark_decoded(address);
        Ok(())
    }

    /// Predicts a macroblock with one vector per direction, the predictors, from the frame or
    /// from the field of the same parity.
    fn predict_whole(&mut self, column: usize, row: usize, directions: u8) -> Result<()> {
        let parity = self.picture.header.structure.parity();
        let mut average = false;
        for (direction, flag) in [MB_FORWARD, MB_BACKWARD].into_iter().enumerate() {
            if directions & flag != 0 {
                let vector = self.to_half_samples(self.predictors[0][direction], direction);
                self.predict(
                    direction,
                    parity,
                    parity,
                    column,
                    row * 16,
                    16,
                    vector,
                    average,
                )?;
                average = true;
            }
        }
        Ok(())
    }

    /// MPEG-1 may count vectors in whole samples.
    fn to_half_samples(&self, vector: Vector, direction: usize) -> Vector {
        if self.picture.header.full_pel[direction] {
            vector.map(|component| component * 2)
        } else {
            vector
        }
    }

    /// Decodes the macroblock at `address` and returns its type flags.
    fn macroblock(&mut self, reader: &mut BitReader<'_>, address: usize) -> Result<u8> {
        let (column, row) = self.locate(address)?;
        let header = self.picture.header;
        let kind = read_vlc(
            reader,
            match header.kind {
                PictureType::I => &MB_TYPE_I,
                PictureType::P => &MB_TYPE_P,
                PictureType::B => &MB_TYPE_B,
                PictureType::D => &MB_TYPE_D,
            },
        )?;
        let intra = kind & MB_INTRA != 0;
        let directions = kind & (MB_FORWARD | MB_BACKWARD);
        let is_frame = header.structure.parity().is_none();

        let motion = if directions == 0 || (is_frame && header.frame_pred_frame_dct) {
            Motion::Frame
        } else {
            match (reader.read(2), is_frame) {
                (1, _) => Motion::Field,
                (2, true) => Motion::Frame,
                (2, false) => Motion::Split,
                (3, _) => Motion::DualPrime,
                _ => return Err(Damaged),
            }
        };
        let field_dct = is_frame
            && !header.frame_pred_frame_dct
            && kind & (MB_INTRA | MB_PATTERN) != 0
            && reader.flag();
        if kind & MB_QUANT != 0 {
            self.read_scale(reader)?;
        }

        if intra {
            if header.concealment_vectors {
                // One vector, for concealing errors in the macroblock below. Decoding only
                // needs it as the next macroblock's predictor.
                if !is_frame {
                    reader.read(1);
                }
                self.read_vector(reader, 0, 0, false, None)?;
                self.predictors[1][0] = self.predictors[0][0];
                if !reader.flag() {
                    return Err(Damaged);
                }
            } else {
                self.predictors = [[[0; 2]; 2]; 2];
            }
        } else {
            self.reset_dc();
            if directions == 0 {
                // P pictures only: predicted without a vector.
                self.predictors = [[[0; 2]; 2]; 2];
                self.predict_whole(column, row, MB_FORWARD)?;
            } else {
                self.predict_moved(reader, column, row, directions, motion)?;
            }
        }

        let blocks = match self.picture.format {
            PixelFormat::Yuv422p => 8,
            PixelFormat::Yuv444p => 12,
            _ => 6,
        };
        let pattern = if intra {
            (1 << blocks) - 1
        } else if kind & MB_PATTERN != 0 {
            let luma_and_first_chroma = u32::from(read_vlc(reader, &CODED_BLOCK_PATTERN)?);
            let more = blocks - 6;
            let pattern = luma_and_first_chroma << more | reader.read(more);
            if pattern == 0 && more == 0 {
                return Err(Damaged);
            }
            pattern
        } else {
            0
        };
        for index in 0..blocks {
            if pattern & 1 << (blocks - 1 - index) != 0 {
                self.coded_block(reader, column, row, index as usize, intra, field_dct)?;
            }
        }
        if header.kind == PictureType::D && !reader.flag() {
            return Err(Damaged);
        }
        if reader.overrun() {
            return Err(Damaged);
        }
        self.mark_decoded(address);
        Ok(kind)
    }

    /// Reads one motion vector (7.6.3) and returns it, in field lines when `field` is set.
    /// The predictor `[index][direction]` becomes the vector.
    ///
    /// With `differential`, reads the dual-prime differential vector into it as well.
    fn read_vector(
        &mut self,
        reader: &mut BitReader<'_>,
        index: usize,
        direction: usize,
        field: bool,
        mut differential: Option<&mut Vector>,
    ) -> Result<Vector> {
        // Field vectors of frame pictures are predicted from vectors kept in frame lines.
        let halved = field && self.picture.header.structure.parity().is_none();
        let mut vector = [0; 2];
        for component in 0..2 {
            let f_code = self.picture.header.f_code[direction][component];
            if !(1..=9).contains(&f_code) {
                return Err(Damaged);
            }
            let residual_bits = u32::from(f_code) - 1;
            let magnitude = i32::from(read_vlc(reader, &MOTION_CODE)?);
            let mut delta = 0;
            if magnitude != 0 {
                let negative = reader.flag();
                delta = ((magnitude - 1) << residual_bits)
                    + reader.read(residual_bits).cast_signed()
                    + 1;
                if negative {
                    delta = -delta;
                }
            }
            if let Some(differential) = differential.as_deref_mut() {
                differential[component] = if !reader.flag() {
                    0
                } else if reader.flag() {
                    -1
                } else {
                    1
                };
            }

            let shift = u32::from(halved && component == 1);
            let predictor = &mut self.predictors[index][direction][component];
            // Wrap into -16f..16f, a power-of-two range.
            let limit = 16 << residual_bits;
            let value = (((*predictor >> shift) + delta + limit) & (2 * limit - 1)) - limit;
            *predictor = value << shift;
            vector[component] = value;
        }
        Ok(vector)
    }

    /// Reads a macroblock's motion vectors and predicts it from them.
    fn predict_moved(
        &mut self,
        reader: &mut BitReader<'_>,
        column: usize,
        row: usize,
        directions: u8,
        motion: Motion,
    ) -> Result<()> {
        let parity = self.picture.header.structure.parity();
        let mut average = false;
        for (direction, flag) in [MB_FORWARD, MB_BACKWARD].into_iter().enumerate() {
            if directions & flag == 0 {
                continue;
            }
            match (motion, parity) {
                (Motion::Frame, _) => {
                    let vector = self.read_vector(reader, 0, direction, false, None)?;
                    self.predictors[1][direction] = self.predictors[0][direction];
                    let vector = self.to_half_samples(vector, direction);
                    self.predict(direction, None, None, column, row * 16, 16, vector, average)?;
                }
                (Motion::Field, None) => {
                    for field in 0..2 {
                        let from = Some(reader.read(1) as usize);
                        let vector = self.read_vector(reader, field, direction, true, None)?;
                        let to = Some(field);
                        self.predict(direction, from, to, column, row * 8, 8, vector, average)?;
                    }
                }
                (Motion::Field, Some(_)) => {
                    let from = Some(reader.read(1) as usize);
                    let vector = self.read_vector(reader, 0, direction, true, None)?;
                    self.predictors[1][direction] = self.predictors[0][direction];
                    self.predict(
                        direction,
                        from,
                        parity,
                        column,
                        row * 16,
                        16,
                        vector,
                        average,
                    )?;
                }
                (Motion::Split, _) => {
                    for half in 0..2 {
                        let from = Some(reader.read(1) as usize);
                        let vector = self.read_vector(reader, half, direction, true, None)?;
                        let line = row * 16 + half * 8;
                        self.predict(direction, from, parity, column, line, 8, vector, average)?;
                    }
                }
                (Motion::DualPrime, _) => {
                    if directions != MB_FORWARD || self.picture.header.kind != PictureType::P {
                        return Err(Damaged);
                    }
                    self.predict_dual_prime(reader, column, row)?;
                }
            }
            average = true;
        }
        Ok(())
    }

    /// Dual prime (7.6.3.6): each field is the mean of a prediction from the field of the same
    /// parity and one from the other field, whose vector is scaled by the time between them.
    fn predict_dual_prime(
        &mut self,
        reader: &mut BitReader<'_>,
        column: usize,
        row: usize,
    ) -> Result<()> {
        let mut differential = [0; 2];
        let vector = self.read_vector(reader, 0, 0, true, Some(&mut differential))?;
        self.predictors[1][0] = self.predictors[0][0];

        // The vector to the opposite field, `distance` field periods away where the coded one
        // spans two. The bottom field lies half a line lower.
        let opposite = |to: usize, distance: i32| -> Vector {
            let scaled = vector.map(|v| (v * distance + i32::from(v > 0)) >> 1);
            let offset = if to == 0 { -1 } else { 1 };
            [
                scaled[0] + differential[0],
                scaled[1] + offset + differential[1],
            ]
        };
        if let Some(parity) = self.picture.header.structure.parity() {
            let (to, line) = (Some(parity), row * 16);
            self.predict(0, to, to, column, line, 16, vector, false)?;
            let vector = opposite(parity, 1);
            self.predict(0, Some(1 - parity), to, column, line, 16, vector, true)?;
        } else {
            for field in 0..2 {
                // The field shown first is one period from the other field of the reference.
                let first = (field == 0) == self.picture.header.top_field_first;
                let (to, line) = (Some(field), row * 8);
                self.predict(0, to, to, column, line, 8, vector, false)?;
                let vector = opposite(field, if first { 1 } else { 3 });
                self.predict(0, Some(1 - field), to, column, line, 8, vector, true)?;
            }
        }
        Ok(())
    }

    /// Predicts `height` luma lines of a macroblock, and the chroma beside them, from the
    /// reference in `direction`.
    ///
    /// `from` and `to` are the parities of the fields read and written, or `None` for whole
    /// frames; `line` is the first line, counted in the field or frame written.
    #[allow(clippy::too_many_arguments)]
    fn predict(
        &mut self,
        direction: usize,
        from: Option<usize>,
        to: Option<usize>,
        column: usize,
        line: usize,
        height: usize,
        vector: Vector,
        average: bool,
    ) -> Result<()> {
        let reference = self.picture.references[direction][from.unwrap_or(0) & 1].ok_or(Damaged)?;
        let band_line = self.band.first_row * self.picture.row_lines();
        let (shift_x, shift_y) = self.picture.format.chroma_shift();
        for plane in 0..3 {
            let (shift_x, shift_y, vector) = if plane == 0 {
                (0, 0, vector)
            } else {
                // Chroma vectors are halved toward zero.
                let halve = |v: i32, shift: u8| if shift == 0 { v } else { v / 2 };
                (
                    shift_x,
                    shift_y,
                    [halve(vector[0], shift_x), halve(vector[1], shift_y)],
                )
            };
            let (width, height) = (16 >> shift_x, height >> shift_y);
            let (x, y) = (column * width, line >> shift_y);

            let stride = self.band.strides[plane];
            let samples = reference.plane(plane);
            let lines = samples.len() / stride;
            let source = from.map_or(
                Source {
                    samples,
                    stride,
                    width: stride,
                    height: lines,
                },
                |parity| Source {
                    samples: samples.get(parity * stride..).unwrap_or(&[]),
                    stride: stride * 2,
                    width: stride,
                    height: lines / 2,
                },
            );
            let (first_line, step) = to.map_or((y, stride), |parity| (y * 2 + parity, stride * 2));
            let start = (first_line - (band_line >> shift_y)) * stride + x;
            let target = self.band.planes[plane].get_mut(start..).ok_or(Damaged)?;
            #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // < 2^15
            let (x, y) = (x as i32 * 2 + vector[0], y as i32 * 2 + vector[1]);
            predict(target, step, source, x, y, width, height, average);
        }
        Ok(())
    }

    /// Reads block `index` of a macroblock and adds it to the prediction (or writes it, for
    /// intra macroblocks).
    fn coded_block(
        &mut self,
        reader: &mut BitReader<'_>,
        column: usize,
        row: usize,
        index: usize,
        intra: bool,
        field_dct: bool,
    ) -> Result<()> {
        // Where the block lies: its plane, and its place among the plane's 8x8 blocks.
        let (plane, block_x, block_y) = if index < 4 {
            (0, index & 1, index >> 1)
        } else {
            let place = (index - 4) >> 1;
            (1 + (index & 1), place >> 1, place & 1)
        };
        let (width, height, field_dct) = if plane == 0 {
            (16, 16, field_dct)
        } else {
            let (shift_x, shift_y) = self.picture.format.chroma_shift();
            // 4:2:0 chroma is one block high and never split into fields.
            (16 >> shift_x, 16 >> shift_y, field_dct && shift_y == 0)
        };

        let component = plane;
        let coded = if intra {
            self.read_intra(reader, component)
        } else {
            self.read_non_intra(reader, component != 0)
        };
        let coded = match coded {
            Ok(coded) => coded,
            Err(damaged) => {
                self.block = [[0.0; 8]; 8];
                return Err(damaged);
            }
        };
        let samples = match coded {
            Coded::Flat(value) => {
                self.block[0][0] = 0.0;
                self.block[7][7] = 0.0;
                [[value; 8]; 8]
            }
            Coded::Full => {
                let samples = inverse_dct(&self.block);
                self.block = [[0.0; 8]; 8];
                samples
            }
        };

        let stride = self.band.strides[plane];
        let (line, step) = if field_dct {
            (block_y, 2)
        } else {
            (block_y * 8, 1)
        };
        let row = row - self.band.first_row;
        // Field pictures write every other line of a band twice as tall.
        let (line, step) = self
            .picture
            .header
            .structure
            .parity()
            .map_or((row * height + line, step), |parity| {
                ((row * height + line) * 2 + parity, step * 2)
            });
        let start = line * stride + column * width + block_x * 8;
        let target = self.band.planes[plane].get_mut(start..).ok_or(Damaged)?;
        for (to, from) in target.chunks_mut(step * stride).zip(&samples) {
            let Some(to) = to.first_chunk_mut::<8>() else {
                break;
            };
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped
            for (to, &from) in to.iter_mut().zip(from) {
                let base = if intra { 0 } else { i16::from(*to) };
                *to = (base + from).clamp(0, 255) as u8;
            }
        }
        Ok(())
    }

    fn read_intra(&mut self, reader: &mut BitReader<'_>, component: usize) -> Result<Coded> {
        let size = u32::from(if component == 0 {
            read_vlc(reader, &DC_SIZE_LUMA)?
        } else {
            read_vlc(reader, &DC_SIZE_CHROMA)?
        });
        if size > 0 {
            let bits = reader.read(size).cast_signed();
            // A leading zero bit marks a negative difference.
            let negative = bits >> (size - 1) == 0;
            self.dc[component] += if negative {
                bits - (1 << size) + 1
            } else {
                bits
            };
        }
        let dc =
            (self.dc[component] << (3 - self.picture.header.intra_dc_precision)).clamp(-2048, 2047);
        if self.picture.header.kind == PictureType::D {
            #[allow(clippy::cast_precision_loss)] // 12 bits
            {
                self.block[0][0] = dc as f32;
            }
            return Ok(finish(&mut self.block, dc, true, 0, false));
        }
        self.read_coefficients::<true>(reader, component != 0, dc)
    }

    fn read_non_intra(&mut self, reader: &mut BitReader<'_>, chroma: bool) -> Result<Coded> {
        self.read_coefficients::<false>(reader, chroma, 0)
    }

    /// Reads and dequantises a block's coefficients (7.2, 7.4) up to its end; `dc` is the first
    /// one of an intra block.
    #[inline]
    fn read_coefficients<const INTRA: bool>(
        &mut self,
        reader: &mut BitReader<'_>,
        chroma: bool,
        dc: i32,
    ) -> Result<Coded> {
        let picture = self.picture;
        let weights = &picture.weights[usize::from(chroma) * 2 + usize::from(!INTRA)];
        let vlc = if INTRA { self.vlc } else { &COEFFICIENTS_ZERO };
        let mut first = dc;
        let mut last = 0;
        let mut sum = dc;
        let mut only_first = true;
        // The scan position after the last coefficient.
        let mut at = usize::from(INTRA);

        reader.refill();
        if !INTRA && reader.peek(1) == 1 {
            // A first coefficient of run 0 and level 1 has a shorter code: a block cannot
            // start with its end.
            let negative = reader.peek(2) & 1 == 1;
            reader.skip(2);
            let value = self.dequantise::<INTRA>(1, negative, weights[0]);
            first = value;
            sum = value;
            at = 1;
        }
        loop {
            reader.refill();
            let code = vlc.get(reader.peek(16));
            let (run, magnitude, negative);
            if code.run < RUN_END {
                let bits = reader.peek(u32::from(code.len) + 1);
                reader.skip(u32::from(code.len) + 1);
                (run, magnitude) = (usize::from(code.run), i32::from(code.level));
                negative = bits & 1 == 1;
            } else if code.run == RUN_END {
                reader.skip(u32::from(code.len));
                break;
            } else if code.run == RUN_ESCAPE {
                reader.skip(u32::from(code.len));
                run = reader.peek(6) as usize;
                reader.skip(6);
                let level = if picture.mpeg1 {
                    read_mpeg1_level(reader)
                } else {
                    let level = (reader.peek(12) << 20).cast_signed() >> 20;
                    reader.skip(12);
                    level
                };
                if level == 0 || level == -2048 {
                    return Err(Damaged);
                }
                (magnitude, negative) = (level.abs(), level < 0);
            } else {
                debug_assert_eq!(code.run, RUN_INVALID);
                return Err(Damaged);
            }
            at += run;
            if at > 63 {
                return Err(Damaged);
            }
            let value = self.dequantise::<INTRA>(magnitude, negative, weights[at]);
            sum ^= value;
            if at == 0 {
                first = value;
            } else {
                only_first = false;
                if at == 63 {
                    last = value;
                }
                let place = usize::from(picture.scan[at]);
                #[allow(clippy::cast_precision_loss)] // 12 bits
                {
                    self.block[place >> 3][place & 7] = value as f32;
                }
            }
            at += 1;
        }
        #[allow(clippy::cast_precision_loss)] // 12 bits
        {
            self.block[0][0] = first as f32;
        }
        let mismatch = !picture.mpeg1 && sum & 1 == 0;
        Ok(finish(&mut self.block, first, only_first, last, mismatch))
    }

    /// Reconstructs a coefficient from its quantised magnitude (7.4.2, 7.4.3).
    #[inline]
    fn dequantise<const INTRA: bool>(&self, magnitude: i32, negative: bool, weight: u16) -> i32 {
        let doubled = magnitude * 2 + i32::from(!INTRA);
        let mut value = (doubled * i32::from(weight) * self.scale) >> 5;
        if self.picture.mpeg1 && value > 0 {
            // MPEG-1 makes every coefficient odd instead of controlling mismatch per block.
            value = (value - 1) | 1;
        }
        if negative {
            -value.min(2048)
        } else {
            value.min(2047)
        }
    }
}

/// A block's coefficients, ready to transform.
enum Coded {
    /// The transform is this value everywhere.
    Flat(i16),
    Full,
}

/// Applies mismatch control (7.4.4) and finds blocks that need no transform.
#[inline]
fn finish(
    block: &mut [[f32; 8]; 8],
    first: i32,
    only_first: bool,
    last: i32,
    mismatch: bool,
) -> Coded {
    if only_first {
        // The mismatch bit alone moves a sample by at most 0.241, which only matters when the
        // DC leaves it within that distance of a rounding threshold.
        if !mismatch || !matches!(first & 7, 3..=5) {
            #[allow(clippy::cast_possible_truncation)] // 12 bits
            return Coded::Flat((((first + 4) >> 3).clamp(-256, 255)) as i16);
        }
    }
    if mismatch {
        #[allow(clippy::cast_precision_loss)] // 12 bits
        {
            block[7][7] = (last ^ 1) as f32;
        }
    }
    Coded::Full
}

/// The level after an MPEG-1 escape: 8 bits, or 16 for magnitudes from 128 on.
const fn read_mpeg1_level(reader: &mut BitReader<'_>) -> i32 {
    let short = (reader.peek(8) << 24).cast_signed() >> 24;
    reader.skip(8);
    if short != 0 && short != -128 {
        return short;
    }
    let long = reader.peek(8).cast_signed();
    reader.skip(8);
    if short == 0 { long } else { long - 256 }
}

#[inline]
fn read_vlc<const N: usize>(reader: &mut BitReader<'_>, vlc: &Vlc<N>) -> Result<u8> {
    reader.refill();
    let entry = vlc.get(reader.peek(Vlc::<N>::BITS));
    if entry.len == 0 {
        return Err(Damaged);
    }
    reader.skip(u32::from(entry.len));
    Ok(entry.value)
}
