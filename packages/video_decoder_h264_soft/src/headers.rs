//! Reads what the pipeline wants to know about a picture from the stream's headers: its shape,
//! its colour, and how it is interlaced.

use std::collections::BTreeMap;

use altc264::{
    bits::BitReader,
    nal::{NalHeader, NalType, unescape_into},
    ps::{Pps, Sps, Vui},
    slice::SliceHeader,
};
use moosicbox_video_pipeline_models::{
    ColorInfo, ColorPrimaries, ColorRange, FieldInfo, FieldOrder, FrameSpec, MatrixCoefficients,
    PixelFormat, Rational, TransferCharacteristics,
};

/// `payloadType` of the picture timing SEI message (D.1.3).
const SEI_PIC_TIMING: u32 = 1;

/// Sample aspect ratios by `aspect_ratio_idc` (Table E-1), from 1.
const SAMPLE_ASPECTS: [(u32, u32); 16] = [
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
    (4, 3),
    (3, 2),
    (2, 1),
];

/// What a picture's headers say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureHeader {
    pub spec: FrameSpec,
    pub field: FieldInfo,
}

/// Why a parameter set or slice cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderError {
    Invalid(String),
    Unsupported(String),
}

impl From<altc264::Error> for HeaderError {
    fn from(error: altc264::Error) -> Self {
        match error {
            altc264::Error::Unsupported(_) => Self::Unsupported(error.to_string()),
            _ => Self::Invalid(error.to_string()),
        }
    }
}

/// Follows a stream's parameter sets and picture timing.
#[derive(Debug, Default)]
pub struct HeaderReader {
    sps: BTreeMap<u8, Sps>,
    pps: BTreeMap<u8, Pps>,
    /// The picture timing message since the last slice, read once the slice says which
    /// parameter set it is written for.
    timing: Option<Vec<u8>>,
    rbsp: Vec<u8>,
}

impl HeaderReader {
    /// Reads one NAL unit. Returns the header of the picture it starts, if it starts one.
    ///
    /// # Errors
    ///
    /// * [`HeaderError::Invalid`] if a parameter set or slice header is damaged, or names a
    ///   parameter set that was not sent
    /// * [`HeaderError::Unsupported`] if the stream uses a coding tool, size or bit depth this
    ///   decoder does not handle
    pub fn read(
        &mut self,
        nal: &[u8],
        max: (u32, u32),
    ) -> Result<Option<PictureHeader>, HeaderError> {
        let Ok(header) = NalHeader::parse(nal) else {
            return Ok(None);
        };
        let mut rbsp = std::mem::take(&mut self.rbsp);
        rbsp.clear();
        unescape_into(&nal[header.len..], &mut rbsp);
        let result = self.read_rbsp(&header, &rbsp, max);
        self.rbsp = rbsp;
        result
    }

    /// Forgets the messages of the picture in progress; parameter sets stay.
    pub fn reset(&mut self) {
        self.timing = None;
    }

    fn read_rbsp(
        &mut self,
        header: &NalHeader,
        rbsp: &[u8],
        max: (u32, u32),
    ) -> Result<Option<PictureHeader>, HeaderError> {
        match header.nal_type {
            NalType::Sps => {
                let sps = Sps::parse(rbsp)?;
                frame_spec(&sps, max)?;
                self.sps.insert(sps.id, sps);
            }
            NalType::Pps => {
                let pps = Pps::parse(rbsp)?;
                self.pps.insert(pps.id, pps);
            }
            NalType::Sei => {
                if let Some(timing) = sei_message(rbsp, SEI_PIC_TIMING) {
                    self.timing = Some(timing.to_vec());
                }
            }
            NalType::Slice | NalType::SliceIdr => return self.slice(header, rbsp, max),
            _ => {}
        }
        Ok(None)
    }

    fn slice(
        &mut self,
        header: &NalHeader,
        rbsp: &[u8],
        max: (u32, u32),
    ) -> Result<Option<PictureHeader>, HeaderError> {
        let mut active = None;
        let slice = SliceHeader::parse(rbsp, header, |id| {
            let pps = self.pps.get(&id)?;
            let sps = self.sps.get(&pps.sps_id)?;
            active = Some(sps);
            Some((sps, pps))
        })?;
        let timing = self.timing.take();
        let Some(sps) = active else { return Ok(None) };
        if slice.first_mb_in_slice != 0 || slice.redundant_pic_cnt != 0 {
            return Ok(None);
        }
        let timing = timing
            .zip(sps.vui.as_ref())
            .and_then(|(payload, vui)| pic_timing(&payload, vui));
        Ok(Some(PictureHeader {
            spec: frame_spec(sps, max)?,
            field: field_info(sps, &slice, timing),
        }))
    }
}

/// The payload of the first SEI message of type `wanted` (7.3.2.3.1).
fn sei_message(rbsp: &[u8], wanted: u32) -> Option<&[u8]> {
    let mut rest = rbsp;
    while !matches!(rest, [] | [0x80]) {
        let kind = sei_varint(&mut rest)?;
        let size = usize::try_from(sei_varint(&mut rest)?).ok()?;
        let payload = rest.get(..size)?;
        if kind == wanted {
            return Some(payload);
        }
        rest = &rest[size..];
    }
    None
}

fn sei_varint(rest: &mut &[u8]) -> Option<u32> {
    let mut value = 0_u32;
    loop {
        let (&byte, tail) = rest.split_first()?;
        *rest = tail;
        value = value.checked_add(u32::from(byte))?;
        if byte != 0xff {
            return Some(value);
        }
    }
}

/// How the picture timing message says a picture is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PicTiming {
    /// `pic_struct` (Table D-1).
    structure: u32,
    /// `ct_type` of the first clock timestamp (Table D-2): 0 progressive, 1 interlaced.
    scan: Option<u32>,
}

fn pic_timing(payload: &[u8], vui: &Vui) -> Option<PicTiming> {
    if !vui.pic_struct_present {
        return None;
    }
    let mut bits = BitReader::new(payload);
    if let Some(hrd) = vui.nal_hrd.as_ref().or(vui.vcl_hrd.as_ref()) {
        bits.skip(usize::from(hrd.cpb_removal_delay_length));
        bits.skip(usize::from(hrd.dpb_output_delay_length));
    }
    let structure = bits.u(4);
    if bits.overrun() {
        return None;
    }
    let scan = bits.flag().then(|| bits.u(2)).filter(|_| !bits.overrun());
    Some(PicTiming { structure, scan })
}

/// How the picture that `slice` starts is interlaced. The picture timing message knows best:
/// progressive film on a 1080i disc is coded as field pictures but marked progressive. Without
/// it the coding decides.
fn field_info(sps: &Sps, slice: &SliceHeader, timing: Option<PicTiming>) -> FieldInfo {
    if sps.frame_mbs_only {
        return FieldInfo::PROGRESSIVE;
    }
    let bottom_first = if slice.field_pic {
        slice.bottom_field
    } else {
        slice.delta_pic_order_cnt_bottom < 0 || slice.delta_pic_order_cnt[1] < 0
    };
    let coded = if bottom_first {
        FieldOrder::BottomFirst
    } else {
        FieldOrder::TopFirst
    };
    let coded_as_fields = slice.field_pic || sps.mb_adaptive_frame_field;
    let Some(PicTiming { structure, scan }) = timing else {
        return FieldInfo {
            order: if coded_as_fields {
                coded
            } else {
                FieldOrder::Progressive
            },
            repeat_first_field: false,
        };
    };
    let shown = match structure {
        3 | 5 => FieldOrder::TopFirst,
        4 | 6 => FieldOrder::BottomFirst,
        1 | 2 => coded,
        _ => FieldOrder::Progressive,
    };
    let repeat_first_field = matches!(structure, 5 | 6);
    // A repeated field needs its order even when both fields are of one instant.
    let progressive = scan == Some(0) && !repeat_first_field;
    let order = match (progressive, scan) {
        (true, _) => FieldOrder::Progressive,
        (false, Some(1)) if shown == FieldOrder::Progressive => coded,
        _ => shown,
    };
    FieldInfo {
        order,
        repeat_first_field,
    }
}

/// The shape of the pictures `sps` describes.
fn frame_spec(sps: &Sps, (max_width, max_height): (u32, u32)) -> Result<FrameSpec, HeaderError> {
    let format = pixel_format(sps)?;
    let coded = (
        u64::from(sps.pic_width_in_mbs) * 16,
        u64::from(sps.pic_height_in_map_units) * if sps.frame_mbs_only { 16 } else { 32 },
    );
    if coded.0 > u64::from(max_width) || coded.1 > u64::from(max_height) {
        return Err(HeaderError::Unsupported(format!(
            "{}x{} is larger than {max_width}x{max_height}",
            coded.0, coded.1
        )));
    }
    let (width, height) = sps.cropped_size();
    let spec = FrameSpec::new(format, width, height)
        .ok_or_else(|| HeaderError::Invalid("an empty picture".to_string()))?;
    let Some(vui) = &sps.vui else {
        return Ok(spec);
    };
    let mut spec = spec.with_color(color(vui));
    if let Some(aspect) = sample_aspect(vui) {
        spec = spec.with_sample_aspect(aspect);
    }
    Ok(spec)
}

fn pixel_format(sps: &Sps) -> Result<PixelFormat, HeaderError> {
    let depth = (sps.bit_depth_luma, sps.bit_depth_chroma);
    // Monochrome streams may carry any chroma depth; it means nothing.
    let depth = if sps.chroma_format_idc == 0 {
        (depth.0, depth.0)
    } else {
        depth
    };
    match (sps.chroma_format_idc, depth) {
        (0 | 1, (8, 8)) => Ok(PixelFormat::Yuv420p),
        (2, (8, 8)) => Ok(PixelFormat::Yuv422p),
        (3, (8, 8)) => Ok(PixelFormat::Yuv444p),
        (0 | 1, (10, 10)) => Ok(PixelFormat::Yuv420p10),
        (2, (10, 10)) => Ok(PixelFormat::Yuv422p10),
        (3, (10, 10)) => Ok(PixelFormat::Yuv444p10),
        (_, (luma, chroma)) => Err(HeaderError::Unsupported(format!(
            "{luma}-bit luma with {chroma}-bit chroma"
        ))),
    }
}

fn sample_aspect(vui: &Vui) -> Option<Rational> {
    let (num, den) = match (vui.sar, vui.aspect_ratio_idc) {
        (Some((width, height)), _) => (u32::from(width), u32::from(height)),
        (None, Some(idc)) => *SAMPLE_ASPECTS.get(usize::from(idc).checked_sub(1)?)?,
        (None, None) => return None,
    };
    Rational::new(num, den)
}

fn color(vui: &Vui) -> ColorInfo {
    let mut color = ColorInfo {
        range: if vui.video_full_range {
            ColorRange::Full
        } else {
            ColorRange::Limited
        },
        ..ColorInfo::default()
    };
    if let Some((primaries, transfer, matrix)) = vui.colour_description {
        color.primaries = ColorPrimaries::from_h273(primaries);
        color.transfer = TransferCharacteristics::from_h273(transfer);
        color.matrix = MatrixCoefficients::from_h273(matrix);
    }
    color
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const fn timing(structure: u32, scan: Option<u32>) -> PicTiming {
        PicTiming { structure, scan }
    }

    /// An SPS and slice header for 1920x1088 interlaced video.
    fn interlaced(field_pic: bool, bottom: bool, mbaff: bool) -> (Sps, SliceHeader) {
        // profile 77, level 40, id 0, frame_num and POC of 4 bits, one reference, no gaps,
        // 120x34 map units, not frame_mbs_only.
        let mut bits = Bits::default();
        bits.u(77, 8).u(0, 8).u(40, 8).ue(0).ue(0).ue(0).ue(0).ue(1);
        bits.u(0, 1).ue(119).ue(33).u(0, 1).u(u32::from(mbaff), 1);
        bits.u(1, 1).u(0, 1).u(0, 1).stop();
        let sps = Sps::parse(&bits.bytes()).unwrap();
        let mut bits = Bits::default();
        bits.ue(0).ue(0).u(0, 1).u(0, 1).ue(0).ue(0).ue(0).u(0, 1);
        bits.u(0, 2).ue(0).ue(0).ue(0).u(0, 3).stop();
        let pps = Pps::parse(&bits.bytes()).unwrap();
        let mut bits = Bits::default();
        bits.ue(0).ue(7).ue(0).u(0, 4).u(u32::from(field_pic), 1);
        if field_pic {
            bits.u(u32::from(bottom), 1);
        }
        bits.ue(0).u(0, 4).u(0, 2).ue(0).stop();
        let nal = NalHeader::parse(&[0x65]).unwrap();
        let slice = SliceHeader::parse(&bits.bytes(), &nal, |_| Some((&sps, &pps))).unwrap();
        (sps, slice)
    }

    #[derive(Default)]
    struct Bits(Vec<bool>);

    impl Bits {
        fn u(&mut self, value: u32, count: u32) -> &mut Self {
            self.0.extend((0..count).rev().map(|i| value >> i & 1 != 0));
            self
        }
        fn ue(&mut self, value: u32) -> &mut Self {
            let length = (value + 1).ilog2();
            self.u(0, length).u(value + 1, length + 1)
        }
        fn stop(&mut self) {
            self.u(1, 1);
            while !self.0.len().is_multiple_of(8) {
                self.u(0, 1);
            }
        }
        fn bytes(&self) -> Vec<u8> {
            self.0
                .chunks(8)
                .map(|c| c.iter().fold(0, |byte, &bit| byte << 1 | u8::from(bit)))
                .collect()
        }
    }

    #[test]
    fn the_coding_decides_without_picture_timing() {
        let (sps, slice) = interlaced(true, false, false);
        assert_eq!(field_info(&sps, &slice, None).order, FieldOrder::TopFirst);
        let (sps, slice) = interlaced(true, true, false);
        assert_eq!(
            field_info(&sps, &slice, None).order,
            FieldOrder::BottomFirst
        );
        let (sps, slice) = interlaced(false, false, true);
        assert_eq!(field_info(&sps, &slice, None).order, FieldOrder::TopFirst);
        let (sps, slice) = interlaced(false, false, false);
        assert_eq!(field_info(&sps, &slice, None), FieldInfo::PROGRESSIVE);
    }

    #[test]
    fn picture_timing_overrides_the_coding() {
        let (sps, slice) = interlaced(true, false, false);
        // Progressive film coded as fields.
        let film = field_info(&sps, &slice, Some(timing(1, Some(0))));
        assert_eq!(film, FieldInfo::PROGRESSIVE);
        let shown = field_info(&sps, &slice, Some(timing(4, Some(1))));
        assert_eq!(shown.order, FieldOrder::BottomFirst);
        assert_eq!(
            field_info(&sps, &slice, Some(timing(5, Some(0)))),
            FieldInfo {
                order: FieldOrder::TopFirst,
                repeat_first_field: true
            }
        );
        let (sps, slice) = interlaced(false, false, true);
        assert_eq!(
            field_info(&sps, &slice, Some(timing(0, None))),
            FieldInfo::PROGRESSIVE
        );
        let marked = field_info(&sps, &slice, Some(timing(0, Some(1))));
        assert_eq!(marked.order, FieldOrder::TopFirst);
    }

    #[test]
    fn sei_messages_are_found_and_damage_is_not_followed() {
        let rbsp = [0, 2, 7, 7, 1, 3, 1, 2, 3, 0x80];
        assert_eq!(sei_message(&rbsp, 1), Some(&[1, 2, 3][..]));
        assert_eq!(sei_message(&rbsp, 5), None);
        assert_eq!(sei_message(&[1, 200, 0], 1), None);
        assert_eq!(sei_message(&[0xff, 0xff], 1), None);
        assert_eq!(sei_message(&[], 1), None);
    }

    #[test]
    fn frames_larger_than_the_limit_are_refused() {
        let (sps, _) = interlaced(false, false, false);
        let spec = frame_spec(&sps, (1_920, 1_088)).unwrap();
        assert_eq!((spec.width.get(), spec.height.get()), (1_920, 1_088));
        assert!(matches!(
            frame_spec(&sps, (1_280, 720)),
            Err(HeaderError::Unsupported(_))
        ));
    }

    #[test]
    fn aspect_ratios_and_colour_come_from_the_vui() {
        let vui = Vui {
            aspect_ratio_idc: Some(14),
            colour_description: Some((1, 1, 1)),
            video_full_range: true,
            ..Vui::default()
        };
        assert_eq!(sample_aspect(&vui), Rational::new(4, 3));
        assert_eq!(color(&vui).matrix, MatrixCoefficients::from_h273(1));
        assert_eq!(color(&vui).range, ColorRange::Full);
        let explicit = Vui {
            aspect_ratio_idc: Some(255),
            sar: Some((8, 9)),
            ..Vui::default()
        };
        assert_eq!(sample_aspect(&explicit), Rational::new(8, 9));
        let unknown = Vui {
            aspect_ratio_idc: Some(200),
            ..Vui::default()
        };
        assert_eq!(sample_aspect(&unknown), None);
        assert_eq!(sample_aspect(&Vui::default()), None);
    }
}
