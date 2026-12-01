//! Static mode data of the pinned 48 kHz / 960-sample CELT mode
//! (`celt/static_modes_fixed.h`, `modes.c`, `quant_bands.c`, `celt.h`,
//! `celt.c`, `rate.c`). Large tables are shared with the decoder, which
//! is bit-exact with the same build.

pub(super) use crate::celt::constants::{
    CACHE_CAPS as CACHE_CAPS50, ENERGY_PROB_MODEL as E_PROB_MODEL, LOG2_FRAC_TABLE,
};
pub(super) use crate::celt::{CACHE_BITS50, CACHE_INDEX50};

pub(super) const NB_EBANDS: usize = 21;
pub(super) const EFF_EBANDS: usize = 21;
pub(super) const OVERLAP: usize = 120;
pub(super) const MAX_LM: usize = 3;
pub(super) const SHORT_MDCT_SIZE: usize = 120;
pub(super) const NB_ALLOC_VECTORS: usize = 11;
pub(super) const COMBFILTER_MAXPERIOD: usize = 1024;
pub(super) const COMBFILTER_MINPERIOD: usize = 15;
/// `mode->preemph[0]`.
pub(super) const PREEMPH0: i32 = 27853;

pub(super) const EBANDS: [i16; 22] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 20, 24, 28, 34, 40, 48, 60, 78, 100,
];

pub(super) const LOGN400: [i16; 21] = [
    0, 0, 0, 0, 0, 0, 0, 0, 8, 8, 8, 8, 16, 16, 16, 21, 21, 24, 29, 34, 36,
];

/// `eMeans` in Q4.
pub(super) const EMEANS: [i8; 25] = [
    103, 100, 92, 85, 81, 77, 72, 70, 78, 75, 73, 71, 78, 74, 69, 72, 70, 74, 76, 71, 60, 60, 60,
    60, 60,
];

pub(super) const BAND_ALLOCATION: [u8; 11 * 21] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, //
    90, 80, 75, 69, 63, 56, 49, 40, 34, 29, 20, 18, 10, 0, 0, 0, 0, 0, 0, 0, 0, //
    110, 100, 90, 84, 78, 71, 65, 58, 51, 45, 39, 32, 26, 20, 12, 0, 0, 0, 0, 0, 0, //
    118, 110, 103, 93, 86, 80, 75, 70, 65, 59, 53, 47, 40, 31, 23, 15, 4, 0, 0, 0, 0, //
    126, 119, 112, 104, 95, 89, 83, 78, 72, 66, 60, 54, 47, 39, 32, 25, 17, 12, 1, 0, 0, //
    134, 127, 120, 114, 103, 97, 91, 85, 78, 72, 66, 60, 54, 47, 41, 35, 29, 23, 16, 10, 1, //
    144, 137, 130, 124, 113, 107, 101, 95, 88, 82, 76, 70, 64, 57, 51, 45, 39, 33, 26, 15,
    1, //
    152, 145, 138, 132, 123, 117, 111, 105, 98, 92, 86, 80, 74, 67, 61, 55, 49, 43, 36, 20,
    1, //
    162, 155, 148, 142, 133, 127, 121, 115, 108, 102, 96, 90, 84, 77, 71, 65, 59, 53, 46, 30,
    1, //
    172, 165, 158, 152, 143, 137, 131, 125, 118, 112, 106, 100, 94, 87, 81, 75, 69, 63, 56, 45,
    20, //
    200, 200, 200, 200, 200, 200, 200, 200, 198, 193, 188, 183, 178, 173, 168, 163, 158, 153, 148,
    129, 104,
];

/// `pred_coef`, `beta_coef`, `beta_intra` (`quant_bands.c`).
pub(super) const PRED_COEF: [i32; 4] = [29440, 26112, 21248, 16384];
pub(super) const BETA_COEF: [i32; 4] = [30147, 22282, 12124, 6554];
pub(super) const BETA_INTRA: i32 = 4915;

pub(super) const SMALL_ENERGY_ICDF: [u8; 3] = [2, 1, 0];
pub(super) const TRIM_ICDF: [u8; 11] = [126, 124, 119, 109, 87, 41, 19, 9, 4, 2, 0];
pub(super) const SPREAD_ICDF: [u8; 4] = [25, 23, 2, 0];
pub(super) const TAPSET_ICDF: [u8; 3] = [2, 1, 0];

/// `tf_select_table[LM][4*isTransient + 2*tf_select + flag]`.
pub(super) const TF_SELECT_TABLE: [[i8; 8]; 4] = [
    [0, -1, 0, -1, 0, -1, 0, -1],
    [0, -1, 0, -2, 1, 0, 1, -1],
    [0, -2, 0, -3, 2, 0, 1, -1],
    [0, -2, 0, -3, 3, 0, 1, -1],
];

pub(super) const SPREAD_NONE: i32 = 0;
pub(super) const SPREAD_NORMAL: i32 = 2;
pub(super) const SPREAD_AGGRESSIVE: i32 = 3;
