//! The extension substream: its header and the asset descriptors (clause 7.5).

use crate::{
    DtsError,
    bits::{BitReader, crc16},
};

/// The sync word of an extension substream.
pub const SYNC: u32 = 0x6458_2025;

const COMPONENT_CORE: u32 = 0x010;
const COMPONENT_XBR: u32 = 0x020;
const COMPONENT_XXCH: u32 = 0x040;
const COMPONENT_X96: u32 = 0x080;
const COMPONENT_LBR: u32 = 0x100;
const COMPONENT_XLL: u32 = 0x200;

/// A coding component's place in the substream, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Component {
    pub offset: usize,
    pub size: usize,
}

impl Component {
    pub fn of(self, substream: &[u8]) -> Option<&[u8]> {
        substream.get(self.offset..self.offset + self.size)
    }
}

/// The lossless component of an asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Lossless {
    pub component: Component,
    /// Offset of the first sync word in the component, and the number of frames to buffer
    /// before decoding from it.
    pub sync: Option<(usize, u32)>,
    /// Changes when the player switches to another stream.
    pub stream: u32,
}

/// What the decoder needs to know about the first asset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Asset {
    pub core: Option<Component>,
    pub residual: Option<Component>,
    pub extra_channels: Option<Component>,
    pub wide: Option<Component>,
    pub low_rate: Option<Component>,
    pub lossless: Option<Lossless>,
    /// Whether every channel feeds a speaker, if the frame says so.
    pub one_to_one: Option<bool>,
}

/// The sizes at the start of a substream header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizes {
    pub index: u32,
    pub header: usize,
    pub frame: usize,
    long: bool,
}

impl Sizes {
    /// Reads the sizes of the substream at the start of `data`.
    pub fn parse(data: &[u8]) -> Result<Self, DtsError> {
        Self::read(&mut BitReader::new(data))
    }

    fn read(bits: &mut BitReader<'_>) -> Result<Self, DtsError> {
        if bits.read(32)? != SYNC {
            return Err(DtsError::NoSync);
        }
        bits.skip(8)?;
        let index = bits.read(2)?;
        let long = bits.flag()?;
        let header = bits.read_usize(if long { 12 } else { 8 })? + 1;
        let frame = bits.read_usize(if long { 20 } else { 16 })? + 1;
        if frame < header || header < 10 {
            return Err(DtsError::Invalid("substream size"));
        }
        Ok(Self {
            index,
            header,
            frame,
            long,
        })
    }
}

/// Fields of the substream header that the asset descriptors depend on.
#[derive(Debug, Default)]
struct Context {
    static_fields: bool,
    /// Channels of each mixer output configuration.
    mixes: Vec<u32>,
    mixing: bool,
    size_bits: u32,
}

/// Reads the header of the substream at the start of `data`, and its first asset.
pub fn parse(data: &[u8]) -> Result<(Sizes, Asset), DtsError> {
    let mut bits = BitReader::new(data);
    let sizes = Sizes::read(&mut bits)?;
    let header = data.get(..sizes.header).ok_or(DtsError::Truncated)?;
    // The check leaves out the sync word and the user defined bits.
    if crc16(&header[5..]) != 0 {
        return Err(DtsError::Invalid("substream header"));
    }

    let mut context = Context {
        static_fields: bits.flag()?,
        size_bits: if sizes.long { 20 } else { 16 },
        ..Context::default()
    };
    let mut assets = 1;
    if context.static_fields {
        // The reference clock and the frame duration.
        bits.skip(2 + 3)?;
        if bits.flag()? {
            bits.skip(36)?;
        }
        let presentations = bits.read_usize(3)? + 1;
        assets = bits.read_usize(3)? + 1;
        let mut active = [0; 8];
        for active in &mut active[..presentations] {
            *active = bits.read(sizes.index + 1)?;
        }
        for active in &active[..presentations] {
            bits.skip(8 * active.count_ones() as usize)?;
        }
        context.mixing = bits.flag()?;
        if context.mixing {
            bits.skip(2)?;
            let mask_bits = (bits.read(2)? + 1) << 2;
            for _ in 0..=bits.read(2)? {
                context.mixes.push(speaker_count(bits.read(mask_bits)?));
            }
        }
    }

    let mut size = 0;
    for asset in 0..assets {
        let value = bits.read_usize(context.size_bits)? + 1;
        if asset == 0 {
            size = value;
        }
    }
    if sizes.header + size > sizes.frame {
        return Err(DtsError::Invalid("asset size"));
    }
    let asset = read_asset(&mut bits, &context, sizes.header, size)?;
    Ok((sizes, asset))
}

/// The channels of a mask with one bit for each speaker or pair (table 7-10).
const fn speaker_count(mask: u32) -> u32 {
    const PAIRS: u32 = 0xae66;
    mask.count_ones() + (mask & PAIRS).count_ones()
}

fn read_asset(
    bits: &mut BitReader<'_>,
    context: &Context,
    start: usize,
    size: usize,
) -> Result<Asset, DtsError> {
    let mut asset = Asset::default();
    // The size of the descriptor and the index of the asset.
    bits.skip(9 + 3)?;

    let mut channels = 0;
    let mut stereo = false;
    let mut six = false;
    if context.static_fields {
        if bits.flag()? {
            bits.skip(4)?;
        }
        if bits.flag()? {
            bits.skip(24)?;
        }
        if bits.flag()? {
            let text = bits.read_usize(10)? + 1;
            bits.skip(8 * text)?;
        }
        // The resolution and the highest sampling rate.
        bits.skip(5 + 4)?;
        channels = bits.read_usize(8)? + 1;
        let one_to_one = bits.flag()?;
        asset.one_to_one = Some(one_to_one);
        if one_to_one {
            stereo = channels > 2 && bits.flag()?;
            six = channels > 6 && bits.flag()?;
            let mut mask_bits = 0;
            if bits.flag()? {
                mask_bits = (bits.read(2)? + 1) << 2;
                bits.read(mask_bits)?;
            }
            let remaps = bits.read_usize(3)?;
            if remaps > 0 && mask_bits == 0 {
                return Err(DtsError::Invalid("speaker remapping"));
            }
            let mut masks = [0; 7];
            for mask in &mut masks[..remaps] {
                *mask = bits.read(mask_bits)?;
            }
            for &mask in &masks[..remaps] {
                let inputs = bits.read(5)? + 1;
                for _ in 0..speaker_count(mask) {
                    let factors = bits.read(inputs)?.count_ones() as usize;
                    bits.skip(5 * factors)?;
                }
            }
        } else {
            bits.skip(3)?;
        }
    }

    // Dynamic range, dialog level and mixing.
    let dynamic_range = bits.flag()?;
    if dynamic_range {
        bits.skip(8)?;
    }
    if bits.flag()? {
        bits.skip(5)?;
    }
    if dynamic_range && stereo {
        bits.skip(8)?;
    }
    let mixed = context.mixing && bits.flag()?;
    if mixed {
        bits.skip(1 + 6)?;
        let control = bits.read(2)?;
        bits.skip(if control < 3 { 3 } else { 8 })?;
        skip_main_scales(bits, context)?;
        let mut downmixes = vec![channels];
        if six {
            downmixes.push(6);
        }
        if stereo {
            downmixes.push(2);
        }
        for &outputs in &context.mixes {
            for &inputs in &downmixes {
                for _ in 0..inputs {
                    let factors = bits.read(outputs)?.count_ones() as usize;
                    bits.skip(6 * factors)?;
                }
            }
        }
    }

    read_components(bits, context, start, size, &mut asset)?;
    Ok(asset)
}

fn skip_main_scales(bits: &mut BitReader<'_>, context: &Context) -> Result<(), DtsError> {
    let per_channel = bits.flag()?;
    for &channels in &context.mixes {
        bits.skip(6 * if per_channel { channels as usize } else { 1 })?;
    }
    Ok(())
}

/// Reads which components an asset has (table 7-7). Their data follow each other in the order
/// of their bits.
fn read_components(
    bits: &mut BitReader<'_>,
    context: &Context,
    start: usize,
    size: usize,
    asset: &mut Asset,
) -> Result<(), DtsError> {
    let mut offset = start;
    let end = start + size;
    let mut place = |size: usize| {
        let component = Component { offset, size };
        offset += size;
        if offset > end {
            return Err(DtsError::Invalid("component size"));
        }
        Ok(component)
    };

    let mode = bits.read(2)?;
    let components = match mode {
        0 => bits.read(12)?,
        1 => COMPONENT_XLL,
        2 => COMPONENT_LBR,
        _ => return Err(DtsError::Unsupported("auxiliary coding mode")),
    };
    if components & COMPONENT_CORE != 0 {
        asset.core = Some(place(bits.read_usize(14)? + 1)?);
        if bits.flag()? {
            bits.skip(2)?;
        }
    }
    if components & COMPONENT_XBR != 0 {
        asset.residual = Some(place(bits.read_usize(14)? + 1)?);
    }
    if components & COMPONENT_XXCH != 0 {
        asset.extra_channels = Some(place(bits.read_usize(14)? + 1)?);
    }
    if components & COMPONENT_X96 != 0 {
        asset.wide = Some(place(bits.read_usize(12)? + 1)?);
    }
    if components & COMPONENT_LBR != 0 {
        asset.low_rate = Some(place(bits.read_usize(14)? + 1)?);
        if bits.flag()? {
            bits.skip(2)?;
        }
    }
    if components & COMPONENT_XLL != 0 {
        let component = place(bits.read_usize(context.size_bits)? + 1)?;
        let sync = if bits.flag()? {
            bits.skip(4)?;
            let delay_bits = bits.read(5)? + 1;
            let delay = bits.read(delay_bits)?;
            Some((bits.read_usize(context.size_bits)?, delay))
        } else {
            None
        };
        // Two reserved components come before the stream number.
        bits.skip(16 * (components >> 10).count_ones() as usize)?;
        asset.lossless = Some(Lossless {
            component,
            sync,
            stream: bits.read(3)?,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn counts_the_speakers_of_pairs() {
        // C, L/R, Ls/Rs, LFE.
        assert_eq!(speaker_count(0x000f), 6);
        // With Lss/Rss and Lsr/Rsr.
        assert_eq!(speaker_count(0x084b), 8);
        assert_eq!(speaker_count(0xffff), 16 + 9);
    }

    #[test]
    fn refuses_a_damaged_header() {
        let mut data = vec![
            0x64, 0x58, 0x20, 0x25, 0, 0x0f, 0xff, 0xff, 0xff, 0xff, 0, 0,
        ];
        data.resize(1 << 13, 0);
        assert!(parse(&data).is_err());
        assert!(matches!(parse(&[0; 64]), Err(DtsError::NoSync)));
        assert!(matches!(Sizes::parse(&data[..6]), Err(DtsError::Truncated)));
    }
}
