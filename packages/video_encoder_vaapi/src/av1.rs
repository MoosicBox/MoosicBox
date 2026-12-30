//! AV1 headers and parameters: one tile a frame, each predicted from the one before.

use moosicbox_video_codec_config::{av1::OBU_SEQUENCE_HEADER, bits::BitWriter};
use moosicbox_video_encoder::{EncodeError, level};
use moosicbox_video_pipeline_models::{ColorRange, EncoderSettings};

use crate::{
    ffi::{
        INVALID_ID, PACKED_HEADER_PICTURE, PACKED_HEADER_SEQUENCE, PACKED_TYPE_PICTURE,
        PACKED_TYPE_SEQUENCE, PictureAv1, SequenceAv1, TileGroupAv1, Zeroed as _,
    },
    limits::Offer,
    rate::Rate,
    session::{Header, Parameters},
    stream::{ORDER_BITS, Picture},
};

/// `obu_type` of a frame: its header and tiles in one unit.
const OBU_FRAME: u8 = 6;

/// `PRIMARY_REF_NONE`.
const PRIMARY_REF_NONE: u8 = 7;

/// The first reference, `LAST_FRAME`.
const LAST_FRAME: u32 = 1;

/// The side of a superblock.
const SUPERBLOCK: u32 = 64;

/// The most a tile may measure, in superblocks across and in all.
const MAX_TILE_COLUMNS: u32 = 64;

/// `interpolation_filter`: chosen for each block.
const FILTER_SWITCHABLE: u8 = 4;
const FILTER_EIGHTTAP: u8 = 0;

/// `TxMode`.
const TX_MODE_LARGEST: u32 = 1;
const TX_MODE_SELECT: u32 = 2;

/// Constrained directional enhancement: the damping less 3, the bits that choose a strength,
/// and the strengths (primary times 4 plus secondary), alike for luma and chroma. Drivers that
/// control the rate replace them.
const CDEF_DAMPING: u8 = 2;
const CDEF_BITS: u8 = 3;
const CDEF_STRENGTHS: [u8; 8] = [36, 50, 0, 24, 8, 17, 4, 9];

/// An AV1 stream.
pub struct Av1Stream {
    settings: EncoderSettings,
    level: u8,
    /// The quantisers for keyframes and others.
    quantizers: (u8, u8),
    peak: u32,
    filter: u8,
    tx_mode: u32,
    /// The bytes of the frame unit's size, which the driver fills in.
    size_bytes: usize,
}

/// Where the parts of the frame header are that the driver changes, in bits from its start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Offsets {
    quantizer: usize,
    segmentation: usize,
    loop_filter: usize,
    cdef: usize,
    cdef_size: usize,
    /// The end of the header, before it is filled up to a whole byte.
    end: usize,
}

impl Av1Stream {
    /// The stream for `settings`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::NoLevel`] if no level allows the stream
    pub fn new(
        settings: &EncoderSettings,
        offer: &Offer,
        rate: &Rate,
    ) -> Result<Self, EncodeError> {
        // Ext1: the filters the driver has, a bit each from the lowest.
        let switchable = offer
            .av1_ext1
            .is_some_and(|value| value >> FILTER_SWITCHABLE & 1 != 0);
        // Ext2: 2 bits for the tile size's bytes, 2 for the unit size's, 3 for transform modes.
        let select = offer
            .av1_ext2
            .is_none_or(|value| value >> 4 >> TX_MODE_SELECT & 1 != 0);
        Ok(Self {
            settings: *settings,
            level: level(settings, 0)?,
            quantizers: (rate.key_quantizer, rate.quantizer),
            peak: rate.peak,
            filter: if switchable {
                FILTER_SWITCHABLE
            } else {
                FILTER_EIGHTTAP
            },
            tx_mode: if select {
                TX_MODE_SELECT
            } else {
                TX_MODE_LARGEST
            },
            size_bytes: offer
                .av1_ext2
                .map_or(4, |value| (value >> 2 & 3) as usize + 1),
        })
    }

    const fn size(&self) -> (u32, u32) {
        (
            self.settings.frame.width.get(),
            self.settings.frame.height.get(),
        )
    }

    const fn quantizer(&self, picture: &Picture) -> u8 {
        if picture.key() {
            self.quantizers.0
        } else {
            self.quantizers.1
        }
    }

    /// The deblocking strength for luma: a parabola through what libaom's formula gives for
    /// 8-bit video. Drivers that control the rate replace it.
    fn filter_level(&self, picture: &Picture) -> u8 {
        let quantizer = u32::from(self.quantizer(picture));
        u8::try_from((quantizer * quantizer / 1_200 + 4).min(63)).unwrap_or(63)
    }

    fn sequence_header(&self) -> Header {
        let (width, height) = self.size();
        let (width_bits, height_bits) = (bits_for(width - 1), bits_for(height - 1));
        let mut bits = BitWriter::new();
        bits.bits(3, 0) // seq_profile
            .flag(false) // still_picture
            .flag(false) // reduced_still_picture_header
            .flag(false) // timing_info_present_flag
            .flag(false) // initial_display_delay_present_flag
            .bits(5, 0) // operating_points_cnt_minus_1
            .bits(12, 0) // operating_point_idc
            .bits(5, self.level.into()); // seq_level_idx
        if self.level > 7 {
            bits.flag(false); // seq_tier
        }
        bits.bits(4, width_bits - 1)
            .bits(4, height_bits - 1)
            .bits(width_bits, width - 1)
            .bits(height_bits, height - 1)
            .flag(false) // frame_id_numbers_present_flag
            .flag(false) // use_128x128_superblock
            .flag(false) // enable_filter_intra
            .flag(false) // enable_intra_edge_filter
            .flag(false) // enable_interintra_compound
            .flag(false) // enable_masked_compound
            .flag(false) // enable_warped_motion
            .flag(false) // enable_dual_filter
            .flag(true) // enable_order_hint
            .flag(false) // enable_jnt_comp
            .flag(false) // enable_ref_frame_mvs
            .flag(true) // seq_choose_screen_content_tools
            .flag(true) // seq_choose_integer_mv
            .bits(3, ORDER_BITS - 1) // order_hint_bits_minus_1
            .flag(false) // enable_superres
            .flag(true) // enable_cdef
            .flag(false); // enable_restoration
        let color = self.settings.frame.color;
        bits.flag(self.ten_bit()) // high_bitdepth
            .flag(false) // mono_chrome
            .flag(true) // color_description_present_flag
            .bits(8, color.primaries.h273().into())
            .bits(8, color.transfer.h273().into())
            .bits(8, color.matrix.h273().into())
            .flag(color.range == ColorRange::Full)
            .bits(2, 0) // chroma_sample_position
            .flag(false) // separate_uv_delta_q
            .flag(false) // film_grain_params_present
            .trailing();
        obu(OBU_SEQUENCE_HEADER, bits, 1)
    }

    const fn ten_bit(&self) -> bool {
        self.settings.frame.format.bit_depth() > 8
    }

    /// The header of the frame unit, to which the driver adds the tile.
    #[allow(clippy::branches_sharing_code)] // Two fields of the format that are both 0.
    fn frame_header(&self, picture: &Picture) -> (Header, Offsets) {
        let mut offsets = Offsets::default();
        let mut bits = BitWriter::new();
        bits.flag(false) // show_existing_frame
            .bits(2, u32::from(!picture.key())) // frame_type
            .flag(true); // show_frame
        if !picture.key() {
            bits.flag(false); // error_resilient_mode, implied for keyframes
        }
        bits.flag(false) // disable_cdf_update
            .flag(false) // allow_screen_content_tools
            .flag(false) // frame_size_override_flag
            .bits(ORDER_BITS, picture.order()); // order_hint
        if picture.key() {
            // Every reference is refreshed, and the size is the sequence's.
            bits.flag(false); // render_and_frame_size_different
        } else {
            bits.bits(3, 0) // primary_ref_frame
                .bits(8, refreshed(picture).into())
                .flag(false); // frame_refs_short_signaling
            for _ in 0..7 {
                bits.bits(3, 0); // ref_frame_idx
            }
            bits.flag(false) // render_and_frame_size_different
                .flag(false) // allow_high_precision_mv
                .flag(self.filter == FILTER_SWITCHABLE);
            if self.filter != FILTER_SWITCHABLE {
                bits.bits(2, self.filter.into());
            }
            bits.flag(false); // is_motion_mode_switchable
        }
        bits.flag(false); // disable_frame_end_update_cdf
        self.tile_info(&mut bits);

        offsets.quantizer = bits.bit_len();
        bits.bits(8, self.quantizer(picture).into())
            .flag(false) // delta_coded of luma DC
            .flag(false) // of chroma DC
            .flag(false) // of chroma AC
            .flag(false); // using_qmatrix
        offsets.segmentation = bits.bit_len();
        bits.flag(false) // segmentation_enabled
            .flag(false); // delta_q_present

        offsets.loop_filter = bits.bit_len();
        let level = u32::from(self.filter_level(picture));
        bits.bits(6, level)
            .bits(6, level)
            .bits(6, level / 2) // of U
            .bits(6, level / 2) // of V
            .bits(3, 0) // loop_filter_sharpness
            .flag(false); // loop_filter_delta_enabled

        offsets.cdef = bits.bit_len();
        bits.bits(2, CDEF_DAMPING.into()).bits(2, CDEF_BITS.into());
        for strength in CDEF_STRENGTHS {
            bits.bits(6, strength.into()).bits(6, strength.into());
        }
        offsets.cdef_size = bits.bit_len() - offsets.cdef;

        bits.flag(self.tx_mode == TX_MODE_SELECT);
        if !picture.key() {
            bits.flag(false); // reference_select
        }
        bits.flag(true); // reduced_tx_set
        if !picture.key() {
            bits.bits(7, 0); // is_global, of each reference
        }
        offsets.end = bits.bit_len();
        bits.align();

        let header = obu(OBU_FRAME, bits, self.size_bytes);
        let start = 8 * (1 + self.size_bytes);
        for offset in [
            &mut offsets.quantizer,
            &mut offsets.segmentation,
            &mut offsets.loop_filter,
            &mut offsets.cdef,
            &mut offsets.end,
        ] {
            *offset += start;
        }
        (header, offsets)
    }

    /// `tile_info`: a single tile. Frames are small enough for it, so that nothing makes the
    /// lowest number of tiles more than one.
    fn tile_info(&self, bits: &mut BitWriter) {
        let (width, height) = self.size();
        bits.flag(true); // uniform_tile_spacing_flag
        // Each count would be raised by ones up to its limit, here 64; a 0 ends it.
        if width.div_ceil(SUPERBLOCK).min(MAX_TILE_COLUMNS) > 1 {
            bits.flag(false); // increment_tile_cols_log2
        }
        if height.div_ceil(SUPERBLOCK) > 1 {
            bits.flag(false); // increment_tile_rows_log2
        }
    }

    /// The sequence parameters.
    pub fn sequence(&self) -> SequenceAv1 {
        let mut sequence = SequenceAv1::zeroed();
        sequence.seq_level_idx = self.level;
        sequence.intra_period = self.settings.keyframes.max_interval.get();
        sequence.ip_period = 1;
        sequence.bits_per_second = self.peak;
        let depth = if self.ten_bit() { 2 } else { 0 };
        sequence.seq_fields = SequenceAv1::ORDER_HINT
            | SequenceAv1::CDEF
            | SequenceAv1::SUBSAMPLING_420
            | depth << SequenceAv1::BIT_DEPTH_MINUS8_SHIFT;
        sequence.order_hint_bits_minus_1 = u8::try_from(ORDER_BITS - 1).unwrap_or(0);
        sequence
    }

    /// The picture parameters; `before` is how many bytes of headers precede the frame's.
    fn picture(&self, picture: &Picture, offsets: &Offsets, before: usize) -> PictureAv1 {
        let bits = |bits: usize| u32::try_from(bits).unwrap_or(0);
        let last = |side: u32| u16::try_from(side - 1).unwrap_or(u16::MAX);
        let (width, height) = self.size();
        let mut parameters = PictureAv1::zeroed();
        parameters.frame_width_minus_1 = last(width);
        parameters.frame_height_minus_1 = last(height);
        parameters.reconstructed_frame = picture.surface;
        parameters.coded_buf = picture.coded;
        parameters.reference_frames = [INVALID_ID; 8];
        parameters.primary_ref_frame = PRIMARY_REF_NONE;
        parameters.order_hint = u8::try_from(picture.order()).unwrap_or(0);
        parameters.refresh_frame_flags = refreshed(picture);
        parameters.picture_flags = PictureAv1::REDUCED_TX_SET | PictureAv1::ENABLE_FRAME_OBU;
        if picture.key() {
            parameters.picture_flags |= PictureAv1::ERROR_RESILIENT_MODE;
        } else {
            parameters.reference_frames[0] = picture.reference;
            parameters.primary_ref_frame = 0;
            parameters.ref_frame_ctrl_l0 = LAST_FRAME;
            parameters.picture_flags |= PictureAv1::INTER_FRAME;
        }
        let level = self.filter_level(picture);
        parameters.filter_level = [level; 2];
        parameters.filter_level_u = level / 2;
        parameters.filter_level_v = level / 2;
        parameters.interpolation_filter = self.filter;
        parameters.base_qindex = self.quantizer(picture);
        parameters.mode_control_flags = self.tx_mode << PictureAv1::TX_MODE_SHIFT;
        parameters.tile_cols = 1;
        parameters.tile_rows = 1;
        parameters.width_in_sbs_minus_1[0] = last(width.div_ceil(SUPERBLOCK));
        parameters.height_in_sbs_minus_1[0] = last(height.div_ceil(SUPERBLOCK));
        parameters.cdef_damping_minus_3 = CDEF_DAMPING;
        parameters.cdef_bits = CDEF_BITS;
        parameters.cdef_y_strengths = CDEF_STRENGTHS;
        parameters.cdef_uv_strengths = CDEF_STRENGTHS;
        parameters.bit_offset_qindex = bits(offsets.quantizer);
        parameters.bit_offset_segmentation = bits(offsets.segmentation);
        parameters.bit_offset_loopfilter_params = bits(offsets.loop_filter);
        parameters.bit_offset_cdef_params = bits(offsets.cdef);
        parameters.size_in_bits_cdef_params = bits(offsets.cdef_size);
        // Counted from the first header of the picture, unlike the others.
        parameters.byte_offset_frame_hdr_obu_size = bits(before + 1);
        parameters.size_in_bits_frame_hdr_obu = bits(offsets.end);
        parameters.tile_group_obu_hdr_info = PictureAv1::TILE_GROUP_HAS_SIZE;
        parameters
    }

    /// Adds the picture's parameters and headers.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn describe(
        &self,
        picture: &Picture,
        parameters: &mut Parameters<'_>,
    ) -> Result<(), EncodeError> {
        let mut before = 0;
        if picture.key() {
            let header = self.sequence_header();
            before = header.data.len();
            parameters.add_header(PACKED_HEADER_SEQUENCE, PACKED_TYPE_SEQUENCE, &header)?;
        }
        let (header, offsets) = self.frame_header(picture);
        parameters.add(&self.picture(picture, &offsets, before))?;
        parameters.add_header(PACKED_HEADER_PICTURE, PACKED_TYPE_PICTURE, &header)?;
        parameters.add(&TileGroupAv1::zeroed())
    }
}

/// `refresh_frame_flags`: a keyframe replaces every reference, others the first.
const fn refreshed(picture: &Picture) -> u8 {
    if picture.key() { 0xFF } else { 1 }
}

/// How many bits `value` takes, at least one.
const fn bits_for(value: u32) -> u32 {
    if value == 0 {
        1
    } else {
        32 - value.leading_zeros()
    }
}

/// A unit of `kind` whose size takes at least `size_bytes` bytes.
fn obu(kind: u8, payload: BitWriter, size_bytes: usize) -> Header {
    let payload = payload.into_bytes();
    let mut data = vec![kind << 3 | 2];
    let mut size = payload.len();
    let mut written = 0;
    loop {
        let byte = u8::try_from(size & 0x7F).unwrap_or(0);
        size >>= 7;
        written += 1;
        if size == 0 && written >= size_bytes {
            data.push(byte);
            break;
        }
        data.push(byte | 0x80);
    }
    data.extend(payload);
    Header {
        bits: data.len() * 8,
        data,
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_video_codec_config::{
        av1::{Av1Config, obus},
        bits::BitReader,
    };
    use moosicbox_video_pipeline_models::{CodecProfile, FrameSpec, PixelFormat, VideoCodec};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{fake::settings, limits::tests::offer};

    fn stream(offer: &Offer, frame: FrameSpec) -> Av1Stream {
        let settings = EncoderSettings {
            frame,
            ..settings(VideoCodec::Av1)
        };
        Av1Stream::new(&settings, offer, &Rate::new(&settings, offer.rate_controls)).unwrap()
    }

    const KEY: Picture = Picture {
        number: 0,
        keys: 0,
        surface: 5,
        reference: 6,
        coded: 7,
    };

    #[test]
    fn the_sequence_header_says_what_the_stream_is() {
        for (format, width, height, depth) in [
            (PixelFormat::Nv12, 1_920, 1_080, 8),
            (PixelFormat::P010, 4_096, 2_304, 10),
            (PixelFormat::Yuv420p, 64, 2, 8),
        ] {
            let frame = FrameSpec::new(format, width, height).unwrap();
            let stream = stream(&offer(CodecProfile::Av1Main), frame);
            let sequence = Av1Config::from_temporal_unit(&stream.sequence_header().data)
                .unwrap()
                .sequence;
            assert_eq!((sequence.width, sequence.height), (width, height));
            assert_eq!((sequence.bit_depth, sequence.profile), (depth, 0));
            assert_eq!(sequence.level_idx, stream.level);
            assert_eq!(sequence.color, frame.color);
        }
    }

    #[test]
    fn offsets_point_to_what_the_driver_changes() {
        let frame = FrameSpec::new(PixelFormat::Nv12, 1_920, 1_080).unwrap();
        // A size of two bytes, every filter, and transform sizes chosen for each block.
        let drivers = Offer {
            av1_ext1: Some(0x1F),
            av1_ext2: Some(0b11 | 0b01 << 2 | 0b100 << 4),
            ..offer(CodecProfile::Av1Main)
        };
        for (offer, size_bytes) in [(offer(CodecProfile::Av1Main), 4), (drivers, 2)] {
            let stream = stream(&offer, frame);
            for picture in [KEY, Picture { number: 5, ..KEY }] {
                let (header, offsets) = stream.frame_header(&picture);
                let at = |offset: usize, count: u32| {
                    let mut reader = BitReader::new(&header.data);
                    for _ in 0..offset {
                        reader.flag().unwrap();
                    }
                    reader.bits(count).unwrap()
                };
                let units = obus(&header.data).unwrap();
                assert_eq!((units.len(), units[0].kind), (1, OBU_FRAME));
                assert_eq!(units[0].payload.len(), header.data.len() - 1 - size_bytes);
                assert_eq!(at(offsets.quantizer, 8), stream.quantizer(&picture).into());
                assert_eq!(offsets.segmentation, offsets.quantizer + 12);
                assert_eq!(
                    at(offsets.loop_filter, 6),
                    stream.filter_level(&picture).into()
                );
                assert_eq!(at(offsets.cdef, 4), 0b10_11);
                assert_eq!(offsets.cdef_size, 4 + 8 * 12);
                assert_eq!(offsets.end.next_multiple_of(8), header.bits);

                let parameters = stream.picture(&picture, &offsets, 11);
                assert_eq!(parameters.byte_offset_frame_hdr_obu_size, 12);
                assert_eq!(parameters.size_in_bits_frame_hdr_obu as usize, offsets.end);
            }
        }
    }

    #[test]
    fn structures_follow_the_picture() {
        let frame = FrameSpec::new(PixelFormat::Nv12, 1_280, 720).unwrap();
        let stream = stream(&offer(CodecProfile::Av1Main), frame);
        let offsets = Offsets::default();
        let key = stream.picture(&KEY, &offsets, 0);
        assert_eq!(key.reference_frames, [INVALID_ID; 8]);
        assert_eq!((key.refresh_frame_flags, key.primary_ref_frame), (0xFF, 7));
        assert_eq!(key.picture_flags & 0b111, 0b100);
        assert_eq!(key.width_in_sbs_minus_1[0], 19);
        assert_eq!(key.height_in_sbs_minus_1[0], 11);
        let next = stream.picture(&Picture { number: 257, ..KEY }, &offsets, 0);
        assert_eq!((next.reference_frames[0], next.order_hint), (6, 1));
        assert_eq!((next.refresh_frame_flags, next.primary_ref_frame), (1, 0));
        assert_eq!(next.ref_frame_ctrl_l0, 1);
        assert_eq!(next.picture_flags & 0b111, 0b001);
        assert!(next.base_qindex > key.base_qindex);
    }
}
