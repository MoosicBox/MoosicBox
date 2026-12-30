//! What an E-AC-3 syncframe says once for all of its audio blocks: `audfrm` (clause E.1.2.3).

use moosicbox_audio_pipeline::Result;

use crate::{
    bits::BitReader,
    corrupt,
    header::Ac3Header,
    syncframe::{COUPLING, FULL, LFE},
    transform::BLOCK,
};

/// The most blocks in a syncframe.
pub const BLOCKS: usize = 6;

/// Where a syncframe has its SNR offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offsets {
    /// Here, for everything: the coarse and the fine one.
    Frame(i32, i32),
    /// In its blocks, one fine offset for all channels.
    Block,
    /// In its blocks, a fine offset for every channel.
    Channel,
}

/// The fields of `audfrm`.
#[derive(Debug, Clone)]
pub struct Frame {
    /// Whether channels are coupled, in blocks with a new strategy.
    pub coupling: [Option<bool>; BLOCKS],
    /// Exponent strategies by block, 0 to use the last ones again.
    pub coupling_exponents: [usize; BLOCKS],
    pub exponents: [[usize; FULL]; BLOCKS],
    pub lfe_exponents: [bool; BLOCKS],
    /// The channels, among them the coupling channel, with an adaptive hybrid transform.
    pub hybrid: [bool; COUPLING + 1],
    pub offsets: Offsets,
    /// Which optional fields the blocks have.
    pub has: Optional,
    /// Where transients are, and how much shorter the corrections before them are.
    pub transients: [Option<(u16, u8)>; FULL],
    /// The attenuation at the borders of spectral extension.
    pub attenuation: [Option<usize>; FULL],
}

/// Fields that blocks have only if the syncframe says so.
#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)] // one bit each
pub struct Optional {
    pub block_switches: bool,
    pub dither_flags: bool,
    pub allocation: bool,
    pub fast_gains: bool,
    pub delta: bool,
    pub skip: bool,
    /// The SNR offset for a converter to AC-3.
    pub converter: bool,
}

impl Frame {
    /// Reads the fields between the header and the first block.
    #[allow(clippy::too_many_lines)] // it follows the syntax
    pub fn read(bits: &mut BitReader<'_>, header: &Ac3Header) -> Result<Self> {
        let blocks = header.frames as usize / BLOCK;
        let count = header.full_bandwidth();
        let whole = blocks == BLOCKS;
        let independent = header.stream_type == 0;

        let every_strategy = !whole || bits.flag()?;
        let any_hybrid = whole && bits.flag()?;
        let offsets = bits.read(2)?;
        let any_transient = bits.flag()?;
        let has = Optional {
            block_switches: bits.flag()?,
            dither_flags: bits.flag()?,
            allocation: bits.flag()?,
            fast_gains: bits.flag()?,
            delta: bits.flag()?,
            skip: bits.flag()?,
            converter: independent,
        };
        let any_attenuation = bits.flag()?;

        let mut coupling = [None; BLOCKS];
        let mut coupled = [false; BLOCKS];
        if header.coding_mode > 1 {
            for block in 0..blocks {
                if block == 0 || bits.flag()? {
                    coupling[block] = Some(bits.flag()?);
                }
                coupled[block] = coupling[block].unwrap_or_else(|| coupled[block - 1]);
            }
        }

        let mut coupling_exponents = [0; BLOCKS];
        let mut exponents = [[0; FULL]; BLOCKS];
        if every_strategy {
            for block in 0..blocks {
                if coupled[block] {
                    coupling_exponents[block] = bits.index(2)?;
                }
                for strategy in &mut exponents[block][..count] {
                    *strategy = bits.index(2)?;
                }
            }
        } else {
            if coupled.contains(&true) {
                coupling_exponents = STRATEGIES[bits.index(5)?];
            }
            for channel in 0..count {
                let strategies = STRATEGIES[bits.index(5)?];
                for (exponents, strategy) in exponents.iter_mut().zip(strategies) {
                    exponents[channel] = strategy;
                }
            }
        }
        let mut lfe_exponents = [false; BLOCKS];
        if header.lfe {
            for new in &mut lfe_exponents[..blocks] {
                *new = bits.flag()?;
            }
        }
        if independent && (whole || bits.flag()?) {
            // convexpstr
            bits.skip(5 * count)?;
        }

        // Only channels with the same exponents throughout can have the second transform.
        let mut hybrid = [false; COUPLING + 1];
        if any_hybrid {
            let news = (0..BLOCKS)
                .filter(|block| coupling[*block].is_some() || coupling_exponents[*block] > 0);
            hybrid[COUPLING] = coupled == [true; BLOCKS] && news.count() == 1 && bits.flag()?;
            for channel in 0..count {
                let news = exponents.iter().filter(|block| block[channel] > 0);
                hybrid[channel] = news.count() == 1 && bits.flag()?;
            }
            let news = lfe_exponents.iter().filter(|new| **new);
            hybrid[LFE] = header.lfe && news.count() == 1 && bits.flag()?;
        }

        let offsets = match offsets {
            0 => Offsets::Frame(bits.read(6)?.cast_signed(), bits.read(4)?.cast_signed()),
            1 => Offsets::Block,
            2 => Offsets::Channel,
            _ => return Err(corrupt("a reserved strategy for SNR offsets")),
        };
        let mut transients = [None; FULL];
        if any_transient {
            for transient in &mut transients[..count] {
                if bits.flag()? {
                    let location = bits.read(10)?.to_le_bytes();
                    let location = u16::from_le_bytes([location[0], location[1]]) * 4;
                    *transient = Some((location, bits.read_u8(8)?));
                }
            }
        }
        let mut attenuation = [None; FULL];
        if any_attenuation {
            for attenuation in &mut attenuation[..count] {
                if bits.flag()? {
                    *attenuation = Some(bits.index(5)?);
                }
            }
        }
        if blocks > 1 && bits.flag()? {
            // blkstrtinfo
            let words = header.frame_size / 2;
            let width = 4 + words.next_power_of_two().ilog2() as usize;
            bits.skip((blocks - 1) * width)?;
        }
        Ok(Self {
            coupling,
            coupling_exponents,
            exponents,
            lfe_exponents,
            hybrid,
            offsets,
            has,
            transients,
            attenuation,
        })
    }
}

/// Exponent strategies of all blocks by their common code (table E.1.9).
pub const STRATEGIES: [[usize; BLOCKS]; 32] = [
    [1, 0, 0, 0, 0, 0],
    [1, 0, 0, 0, 0, 3],
    [1, 0, 0, 0, 2, 0],
    [1, 0, 0, 0, 3, 3],
    [2, 0, 0, 2, 0, 0],
    [2, 0, 0, 2, 0, 3],
    [2, 0, 0, 3, 2, 0],
    [2, 0, 0, 3, 3, 3],
    [2, 0, 1, 0, 0, 0],
    [2, 0, 2, 0, 0, 3],
    [2, 0, 2, 0, 2, 0],
    [2, 0, 2, 0, 3, 3],
    [2, 0, 3, 2, 0, 0],
    [2, 0, 3, 2, 0, 3],
    [2, 0, 3, 3, 2, 0],
    [2, 0, 3, 3, 3, 3],
    [3, 1, 0, 0, 0, 0],
    [3, 1, 0, 0, 0, 3],
    [3, 2, 0, 0, 2, 0],
    [3, 2, 0, 0, 3, 3],
    [3, 2, 0, 2, 0, 0],
    [3, 2, 0, 2, 0, 3],
    [3, 2, 0, 3, 2, 0],
    [3, 2, 0, 3, 3, 3],
    [3, 3, 1, 0, 0, 0],
    [3, 3, 2, 0, 0, 3],
    [3, 3, 2, 0, 2, 0],
    [3, 3, 2, 0, 3, 3],
    [3, 3, 3, 2, 0, 0],
    [3, 3, 3, 2, 0, 3],
    [3, 3, 3, 3, 2, 0],
    [3, 3, 3, 3, 3, 3],
];
