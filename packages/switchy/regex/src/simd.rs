//! Candidate scanning for literal needles, sixteen positions at a time with the CPU's vector
//! instructions: NEON on aarch64, SSE2 on x86-64 (both part of those targets' baselines, so the
//! choice is made at compile time), and a portable fallback elsewhere.
//!
//! This is the crate's only unsafe code: vector intrinsics. Loads read sixteen bytes from a slice
//! whose length was just checked to be sixteen; everything else computes on registers.

/// Two positions of a needle and the bytes (up to three each, repeats allowed) that must be at
/// them: a candidate start `p` has `first` at `p + first_at` and `second` at `p + second_at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Probe {
    pub first_at: usize,
    pub first: [u8; 3],
    pub second_at: usize,
    pub second: [u8; 3],
}

impl Probe {
    fn hits(&self, haystack: &[u8], p: usize) -> bool {
        let at = |offset: usize, bytes: [u8; 3]| {
            haystack.get(p + offset).is_some_and(|b| bytes.contains(b))
        };
        at(self.first_at, self.first) && at(self.second_at, self.second)
    }

    /// Whether both positions take one byte each.
    pub fn single(&self) -> bool {
        self.first.iter().all(|&b| b == self.first[0])
            && self.second.iter().all(|&b| b == self.second[0])
    }

    const fn reach(&self) -> usize {
        if self.first_at > self.second_at {
            self.first_at
        } else {
            self.second_at
        }
    }
}

/// Positions examined at once, and in one wide step.
const LANES: usize = 16;
const WIDE: usize = 4 * LANES;

/// Offers `accept` every candidate start in `start..=last`, in order, at which some probe's
/// bytes show; the first it accepts. At most four probes. `single`: every probe's positions take
/// one byte each ([`Probe::single`], worked out once by the caller).
pub fn find(
    probes: &[Probe],
    single: bool,
    haystack: &[u8],
    start: usize,
    last: usize,
    accept: impl FnMut(usize) -> bool,
) -> Option<usize> {
    debug_assert_eq!(single, probes.iter().all(Probe::single));
    // One instantiation per probe count and per kind of probe (single bytes compare once per
    // lane, sets of up to three thrice): the probes' vectors stay in registers.
    match (probes, single) {
        (&[a], true) => scan::<1, true>([a], haystack, start, last, accept),
        (&[a], false) => scan::<1, false>([a], haystack, start, last, accept),
        (&[a, b], true) => scan::<2, true>([a, b], haystack, start, last, accept),
        (&[a, b], false) => scan::<2, false>([a, b], haystack, start, last, accept),
        (&[a, b, c], true) => scan::<3, true>([a, b, c], haystack, start, last, accept),
        (&[a, b, c], false) => scan::<3, false>([a, b, c], haystack, start, last, accept),
        (&[a, b, c, d], true) => scan::<4, true>([a, b, c, d], haystack, start, last, accept),
        (&[a, b, c, d], false) => scan::<4, false>([a, b, c, d], haystack, start, last, accept),
        _ => scan_slow(probes, haystack, start, last, accept),
    }
}

/// Any number of probes, one position at a time.
fn scan_slow(
    probes: &[Probe],
    haystack: &[u8],
    start: usize,
    last: usize,
    mut accept: impl FnMut(usize) -> bool,
) -> Option<usize> {
    (start..=last).find(|&q| probes.iter().any(|probe| probe.hits(haystack, q)) && accept(q))
}

/// The `W` bytes at `at`, which the caller checked are in `haystack`.
#[inline]
fn window<const W: usize>(haystack: &[u8], at: usize) -> &[u8; W] {
    haystack
        .get(at..)
        .and_then(<[u8]>::first_chunk)
        .unwrap_or_else(|| unreachable!("a checked window is inside the haystack"))
}

fn scan<const N: usize, const SINGLE: bool>(
    probes: [Probe; N],
    haystack: &[u8],
    start: usize,
    last: usize,
    mut accept: impl FnMut(usize) -> bool,
) -> Option<usize> {
    let reach = probes.iter().map(Probe::reach).max().unwrap_or(0);
    // A block of candidates `p..p + width` fits when `p + width <= limit`: every candidate is
    // one, and every probe's bytes are in the haystack.
    let limit = (last + 1).min(haystack.len().saturating_sub(reach));
    let prepared = probes.map(|probe| imp::Prepared::new(&probe));
    let block = |p: usize| {
        let mut found = imp::zero();
        for probe in &prepared {
            found = imp::or(found, probe.hits::<SINGLE>(haystack, p));
        }
        found
    };
    let mut offer = |base: usize, found: imp::Vector, from: usize| {
        let mut mask = imp::mask(found);
        while mask != 0 {
            let lane = mask.trailing_zeros() as usize / imp::STRIDE;
            mask &= !(imp::LANE << (lane * imp::STRIDE));
            if base + lane >= from && accept(base + lane) {
                return Some(base + lane);
            }
        }
        None
    };
    let mut p = start;
    while p + WIDE <= limit {
        let mut blocks = [imp::zero(); 4];
        for probe in &prepared {
            let hits = probe.hits_wide::<SINGLE>(haystack, p);
            for (block, hit) in blocks.iter_mut().zip(hits) {
                *block = imp::or(*block, hit);
            }
        }
        let any = imp::or(imp::or(blocks[0], blocks[1]), imp::or(blocks[2], blocks[3]));
        if imp::any(any) {
            for (i, found) in blocks.into_iter().enumerate() {
                if let Some(at) = offer(p + i * LANES, found, p) {
                    return Some(at);
                }
            }
        }
        p += WIDE;
    }
    while p + LANES <= limit {
        if let Some(at) = offer(p, block(p), p) {
            return Some(at);
        }
        p += LANES;
    }
    // The rest of the blocks: one ending at the limit, its lanes before `p` already seen.
    if p < limit && limit >= LANES {
        let base = limit - LANES;
        if let Some(at) = offer(base, block(base), p) {
            return Some(at);
        }
        p = limit;
    }
    // Candidates whose probes reach past the end of a block (or a haystack under a block).
    (p..=last).find(|&q| probes.iter().any(|probe| probe.hits(haystack, q)) && accept(q))
}

/// Up to three byte ranges a match's first byte falls in (unused ones repeat the first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ranges([(u8, u8); 3]);

impl Ranges {
    /// The ranges of `set`, gaps merged until there are three, when they leave out most of
    /// printable ASCII (else scanning for them would stop almost everywhere).
    pub fn new(set: &[bool; 256]) -> Option<Self> {
        let mut ranges: Vec<(u8, u8)> = Vec::new();
        for b in 0..=255_u8 {
            if !set[usize::from(b)] {
                continue;
            }
            match ranges.last_mut() {
                Some(last) if usize::from(last.1) + 1 == usize::from(b) => last.1 = b,
                _ => ranges.push((b, b)),
            }
        }
        while ranges.len() > 3 {
            // Merge across the smallest gap.
            let i = (0..ranges.len() - 1).min_by_key(|&i| ranges[i + 1].0 - ranges[i].1)?;
            ranges[i].1 = ranges[i + 1].1;
            ranges.remove(i + 1);
        }
        let first = *ranges.first()?;
        let printable: usize = ranges
            .iter()
            .map(|&(a, b)| {
                let (lo, hi) = (a.max(0x20), b.min(0x7E));
                if lo <= hi {
                    usize::from(hi - lo) + 1
                } else {
                    0
                }
            })
            .sum();
        if printable > 16 {
            return None;
        }
        let mut out = [first; 3];
        for (slot, range) in out.iter_mut().zip(ranges) {
            *slot = range;
        }
        Some(Self(out))
    }

    const fn contains(self, b: u8) -> bool {
        let mut i = 0;
        while i < 3 {
            if self.0[i].0 <= b && b <= self.0[i].1 {
                return true;
            }
            i += 1;
        }
        false
    }

    /// The first position at or after `start` holding a byte in the ranges.
    pub fn find(self, haystack: &[u8], start: usize) -> Option<usize> {
        let prepared = imp::PreparedRanges::new(self.0);
        let mut p = start;
        while p + WIDE <= haystack.len() {
            let blocks = [0, 1, 2, 3].map(|i| prepared.hits(haystack, p + i * LANES));
            if imp::any(blocks.iter().fold(imp::zero(), |all, &b| imp::or(all, b))) {
                break;
            }
            p += WIDE;
        }
        while p + LANES <= haystack.len() {
            let mask = imp::mask(prepared.hits(haystack, p));
            if mask != 0 {
                return Some(p + mask.trailing_zeros() as usize / imp::STRIDE);
            }
            p += LANES;
        }
        (p..haystack.len()).find(|&q| self.contains(haystack[q]))
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
mod imp {
    use core::arch::aarch64::{
        uint8x16_t, vandq_u8, vceqq_u8, vcleq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vmaxvq_u8,
        vorrq_u8, vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16, vsubq_u8,
    };

    use super::{LANES, Probe, WIDE, window};

    pub type Vector = uint8x16_t;

    /// Mask bits per lane, and one lane's bits.
    pub const STRIDE: usize = 4;
    pub const LANE: u64 = 0xF;

    /// A probe's offsets and its bytes broadcast to every lane.
    #[derive(Clone, Copy)]
    pub struct Prepared {
        first_at: usize,
        second_at: usize,
        first: [Vector; 3],
        second: [Vector; 3],
    }

    impl Prepared {
        #[inline]
        pub fn new(probe: &Probe) -> Self {
            // SAFETY: NEON is enabled for this target (the cfg on this module); broadcasting
            // only writes registers.
            let splat = |bytes: [u8; 3]| bytes.map(|b| unsafe { vdupq_n_u8(b) });
            Self {
                first_at: probe.first_at,
                second_at: probe.second_at,
                first: splat(probe.first),
                second: splat(probe.second),
            }
        }

        /// Lanes `p..p + 16` where the probe hits.
        #[inline]
        pub fn hits<const SINGLE: bool>(&self, haystack: &[u8], p: usize) -> Vector {
            let first = any_of::<SINGLE>(load(haystack, p + self.first_at), self.first);
            let second = any_of::<SINGLE>(load(haystack, p + self.second_at), self.second);
            // SAFETY: a register-only NEON intrinsic on a NEON target.
            unsafe { vandq_u8(first, second) }
        }

        /// Lanes `p..p + 64` where the probe hits, sixteen per vector.
        #[inline]
        pub fn hits_wide<const SINGLE: bool>(&self, haystack: &[u8], p: usize) -> [Vector; 4] {
            let first = window::<WIDE>(haystack, p + self.first_at);
            let second = window::<WIDE>(haystack, p + self.second_at);
            [0, 1, 2, 3].map(|i| {
                let a = any_of::<SINGLE>(load_at(first, i), self.first);
                let b = any_of::<SINGLE>(load_at(second, i), self.second);
                // SAFETY: a register-only NEON intrinsic on a NEON target.
                unsafe { vandq_u8(a, b) }
            })
        }
    }

    /// Byte ranges as each range's start and width broadcast to every lane.
    #[derive(Clone, Copy)]
    pub struct PreparedRanges {
        start: [Vector; 3],
        width: [Vector; 3],
    }

    impl PreparedRanges {
        #[inline]
        pub fn new(ranges: [(u8, u8); 3]) -> Self {
            // SAFETY: NEON is enabled for this target (the cfg on this module); broadcasting
            // only writes registers.
            let splat = |f: fn((u8, u8)) -> u8| ranges.map(|r| unsafe { vdupq_n_u8(f(r)) });
            Self {
                start: splat(|(a, _)| a),
                width: splat(|(a, b)| b - a),
            }
        }

        /// Lanes `p..p + 16` whose byte is in a range.
        #[inline]
        pub fn hits(&self, haystack: &[u8], p: usize) -> Vector {
            let x = load(haystack, p);
            // SAFETY: register-only NEON intrinsics on a NEON target.
            unsafe {
                let within = |i: usize| vcleq_u8(vsubq_u8(x, self.start[i]), self.width[i]);
                vorrq_u8(vorrq_u8(within(0), within(1)), within(2))
            }
        }
    }

    #[inline]
    fn load(haystack: &[u8], at: usize) -> Vector {
        let bytes = window::<LANES>(haystack, at);
        // SAFETY: `bytes` is sixteen readable bytes; the load has no alignment requirement.
        unsafe { vld1q_u8(bytes.as_ptr()) }
    }

    /// The `i`th sixteen bytes of a wide window.
    #[inline]
    fn load_at(bytes: &[u8; WIDE], i: usize) -> Vector {
        load(bytes, i * LANES)
    }

    #[inline]
    fn any_of<const SINGLE: bool>(x: Vector, bytes: [Vector; 3]) -> Vector {
        // SAFETY: register-only NEON intrinsics on a NEON target.
        unsafe {
            if SINGLE {
                return vceqq_u8(x, bytes[0]);
            }
            vorrq_u8(
                vorrq_u8(vceqq_u8(x, bytes[0]), vceqq_u8(x, bytes[1])),
                vceqq_u8(x, bytes[2]),
            )
        }
    }

    #[inline]
    pub fn zero() -> Vector {
        // SAFETY: a register-only NEON intrinsic on a NEON target.
        unsafe { vdupq_n_u8(0) }
    }

    #[inline]
    pub fn or(a: Vector, b: Vector) -> Vector {
        // SAFETY: a register-only NEON intrinsic on a NEON target.
        unsafe { vorrq_u8(a, b) }
    }

    #[inline]
    pub fn any(v: Vector) -> bool {
        // SAFETY: a register-only NEON intrinsic on a NEON target.
        unsafe { vmaxvq_u8(v) != 0 }
    }

    /// Four bits per lane.
    #[inline]
    pub fn mask(v: Vector) -> u64 {
        // SAFETY: register-only NEON intrinsics on a NEON target.
        unsafe {
            vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(vreinterpretq_u16_u8(
                v,
            ))))
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod imp {
    use core::arch::x86_64::{
        __m128i, _mm_and_si128, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128,
        _mm_set1_epi8, _mm_setzero_si128, _mm_sub_epi8, _mm_subs_epu8,
    };

    use super::{LANES, Probe, WIDE, window};

    pub type Vector = __m128i;

    /// Mask bits per lane, and one lane's bits.
    pub const STRIDE: usize = 1;
    pub const LANE: u64 = 1;

    /// A probe's offsets and its bytes broadcast to every lane.
    #[derive(Clone, Copy)]
    pub struct Prepared {
        first_at: usize,
        second_at: usize,
        first: [Vector; 3],
        second: [Vector; 3],
    }

    impl Prepared {
        #[inline]
        pub fn new(probe: &Probe) -> Self {
            // SAFETY: SSE2 is enabled for this target (the cfg on this module); broadcasting
            // only writes registers.
            let splat =
                |bytes: [u8; 3]| bytes.map(|b| unsafe { _mm_set1_epi8(i8::from_ne_bytes([b])) });
            Self {
                first_at: probe.first_at,
                second_at: probe.second_at,
                first: splat(probe.first),
                second: splat(probe.second),
            }
        }

        /// Lanes `p..p + 16` where the probe hits.
        #[inline]
        pub fn hits<const SINGLE: bool>(&self, haystack: &[u8], p: usize) -> Vector {
            let first = any_of::<SINGLE>(load(haystack, p + self.first_at), self.first);
            let second = any_of::<SINGLE>(load(haystack, p + self.second_at), self.second);
            // SAFETY: a register-only SSE2 intrinsic on an SSE2 target.
            unsafe { _mm_and_si128(first, second) }
        }

        /// Lanes `p..p + 64` where the probe hits, sixteen per vector.
        #[inline]
        pub fn hits_wide<const SINGLE: bool>(&self, haystack: &[u8], p: usize) -> [Vector; 4] {
            let first = window::<WIDE>(haystack, p + self.first_at);
            let second = window::<WIDE>(haystack, p + self.second_at);
            [0, 1, 2, 3].map(|i| {
                let a = any_of::<SINGLE>(load(first, i * LANES), self.first);
                let b = any_of::<SINGLE>(load(second, i * LANES), self.second);
                // SAFETY: a register-only SSE2 intrinsic on an SSE2 target.
                unsafe { _mm_and_si128(a, b) }
            })
        }
    }

    /// Byte ranges as each range's start and width broadcast to every lane.
    #[derive(Clone, Copy)]
    pub struct PreparedRanges {
        start: [Vector; 3],
        width: [Vector; 3],
    }

    impl PreparedRanges {
        #[inline]
        pub fn new(ranges: [(u8, u8); 3]) -> Self {
            // SAFETY: SSE2 is enabled for this target (the cfg on this module); broadcasting
            // only writes registers.
            let splat = |f: fn((u8, u8)) -> u8| {
                ranges.map(|r| unsafe { _mm_set1_epi8(i8::from_ne_bytes([f(r)])) })
            };
            Self {
                start: splat(|(a, _)| a),
                width: splat(|(a, b)| b - a),
            }
        }

        /// Lanes `p..p + 16` whose byte is in a range.
        #[inline]
        pub fn hits(&self, haystack: &[u8], p: usize) -> Vector {
            let x = load(haystack, p);
            // SAFETY: register-only SSE2 intrinsics on an SSE2 target. `x - start` saturating
            // past `width` is zero exactly when the byte is within the range.
            unsafe {
                let zero = _mm_setzero_si128();
                let within = |i: usize| {
                    _mm_cmpeq_epi8(
                        _mm_subs_epu8(_mm_sub_epi8(x, self.start[i]), self.width[i]),
                        zero,
                    )
                };
                _mm_or_si128(_mm_or_si128(within(0), within(1)), within(2))
            }
        }
    }

    #[inline]
    fn load(haystack: &[u8], at: usize) -> Vector {
        let bytes = window::<LANES>(haystack, at);
        // SAFETY: `bytes` is sixteen readable bytes; `loadu` has no alignment requirement.
        unsafe { _mm_loadu_si128(bytes.as_ptr().cast()) }
    }

    #[inline]
    fn any_of<const SINGLE: bool>(x: Vector, bytes: [Vector; 3]) -> Vector {
        // SAFETY: register-only SSE2 intrinsics on an SSE2 target.
        unsafe {
            if SINGLE {
                return _mm_cmpeq_epi8(x, bytes[0]);
            }
            _mm_or_si128(
                _mm_or_si128(_mm_cmpeq_epi8(x, bytes[0]), _mm_cmpeq_epi8(x, bytes[1])),
                _mm_cmpeq_epi8(x, bytes[2]),
            )
        }
    }

    #[inline]
    pub fn zero() -> Vector {
        // SAFETY: a register-only SSE2 intrinsic on an SSE2 target.
        unsafe { _mm_setzero_si128() }
    }

    #[inline]
    pub fn or(a: Vector, b: Vector) -> Vector {
        // SAFETY: a register-only SSE2 intrinsic on an SSE2 target.
        unsafe { _mm_or_si128(a, b) }
    }

    #[inline]
    pub fn any(v: Vector) -> bool {
        mask(v) != 0
    }

    /// One bit per lane.
    #[inline]
    pub fn mask(v: Vector) -> u64 {
        // SAFETY: a register-only SSE2 intrinsic on an SSE2 target.
        u64::from(unsafe { _mm_movemask_epi8(v) }.cast_unsigned())
    }
}

#[cfg(not(any(
    all(target_arch = "aarch64", target_feature = "neon"),
    all(target_arch = "x86_64", target_feature = "sse2")
)))]
mod imp {
    use super::{LANES, Probe};

    /// One bit per lane.
    pub type Vector = u64;

    /// Mask bits per lane, and one lane's bits.
    pub const STRIDE: usize = 1;
    pub const LANE: u64 = 1;

    #[derive(Clone, Copy)]
    pub struct Prepared(Probe);

    #[derive(Clone, Copy)]
    pub struct PreparedRanges([(u8, u8); 3]);

    impl PreparedRanges {
        pub const fn new(ranges: [(u8, u8); 3]) -> Self {
            Self(ranges)
        }

        /// Lanes `p..p + 16` whose byte is in a range.
        pub fn hits(&self, haystack: &[u8], p: usize) -> Vector {
            (0..LANES)
                .filter(|&lane| {
                    let b = haystack[p + lane];
                    self.0.iter().any(|&(lo, hi)| lo <= b && b <= hi)
                })
                .fold(0, |mask, lane| mask | (1 << lane))
        }
    }

    impl Prepared {
        pub const fn new(probe: &Probe) -> Self {
            Self(*probe)
        }

        /// Lanes `p..p + 16` where the probe hits.
        pub fn hits<const SINGLE: bool>(&self, haystack: &[u8], p: usize) -> Vector {
            let probe = &self.0;
            (0..LANES)
                .filter(|&lane| {
                    probe.first.contains(&haystack[p + lane + probe.first_at])
                        && probe.second.contains(&haystack[p + lane + probe.second_at])
                })
                .fold(0, |mask, lane| mask | (1 << lane))
        }

        /// Lanes `p..p + 64` where the probe hits, sixteen per vector.
        pub fn hits_wide<const SINGLE: bool>(&self, haystack: &[u8], p: usize) -> [Vector; 4] {
            [0, 1, 2, 3].map(|i| self.hits::<SINGLE>(haystack, p + i * LANES))
        }
    }

    pub const fn zero() -> Vector {
        0
    }

    pub const fn or(a: Vector, b: Vector) -> Vector {
        a | b
    }

    pub const fn any(v: Vector) -> bool {
        v != 0
    }

    pub const fn mask(v: Vector) -> u64 {
        v
    }
}

#[cfg(test)]
mod tests {
    use super::{Probe, find};

    /// Unaligned starts of each haystack in a larger buffer (fewer under Miri, which is slow).
    const HEADS: usize = if cfg!(miri) { 2 } else { 8 };

    /// Search starts from `0..=end`: all of them, or under Miri the edges and a middle.
    fn starts(end: usize) -> Vec<usize> {
        if cfg!(miri) {
            let mut picked = vec![0, end.saturating_sub(1)];
            picked.retain(|&s| s <= end);
            picked.dedup();
            picked
        } else {
            (0..=end).collect()
        }
    }

    /// Every candidate a naive scan finds, in order.
    fn naive(probes: &[Probe], haystack: &[u8], start: usize, last: usize) -> Vec<usize> {
        (start..=last)
            .filter(|&p| probes.iter().any(|probe| probe.hits(haystack, p)))
            .collect()
    }

    fn all(probes: &[Probe], haystack: &[u8], start: usize, last: usize) -> Vec<usize> {
        let mut seen = Vec::new();
        let single = probes.iter().all(Probe::single);
        find(probes, single, haystack, start, last, |p| {
            seen.push(p);
            false
        });
        seen
    }

    const PROBES: [&[Probe]; 3] = [
        &[Probe {
            first_at: 0,
            first: [b'a'; 3],
            second_at: 0,
            second: [b'a'; 3],
        }],
        &[Probe {
            first_at: 1,
            first: *b"bBb",
            second_at: 3,
            second: [b'd'; 3],
        }],
        &[
            Probe {
                first_at: 0,
                first: [b'a'; 3],
                second_at: 2,
                second: [b'c'; 3],
            },
            Probe {
                first_at: 4,
                first: [0xFF; 3],
                second_at: 1,
                second: [b'x', b'y', 0],
            },
        ],
    ];

    #[test]
    fn every_length_and_offset_matches_a_naive_scan() {
        let pattern = b"abcdxyz\xFFaBcd\x00abc";
        for len in (0..=64).chain([65, 79, 80, 100, 143, 200]) {
            for head in (0..HEADS).map(|h| h * 3) {
                // A haystack that starts at an unaligned offset of a larger buffer.
                let buffer: Vec<u8> = (0..head + len)
                    .map(|i| pattern[(i * 7 + i / 3) % pattern.len()])
                    .collect();
                let haystack = &buffer[head..];
                for probes in PROBES {
                    let reach = probes.iter().map(Probe::reach).max().unwrap_or(0);
                    let Some(last) = haystack.len().checked_sub(reach + 1) else {
                        continue;
                    };
                    for start in starts(last + 1) {
                        assert_eq!(
                            all(probes, haystack, start, last),
                            naive(probes, haystack, start, last),
                            "len {len}, head {head}, start {start}, probes {probes:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_first_accepted_candidate_is_returned() {
        let haystack = b"aaaa-aaaa-aaaa-aaaa-aaaa-aaaa-aaaa-aaaa-a";
        let probe = [Probe {
            first_at: 0,
            first: [b'a'; 3],
            second_at: 0,
            second: [b'a'; 3],
        }];
        let last = haystack.len() - 1;
        assert_eq!(find(&probe, true, haystack, 3, last, |p| p > 30), Some(31));
        assert_eq!(find(&probe, true, haystack, 0, last, |_| false), None);
    }

    #[test]
    fn ranges_find_the_first_byte_in_them_at_every_length_and_offset() {
        let mut set = [false; 256];
        for b in (b'0'..=b'9').chain(0xC2..=0xF4) {
            set[usize::from(b)] = true;
        }
        let ranges = super::Ranges::new(&set).expect("digits and lead bytes are narrow enough");
        let pattern = "ab 7 c\u{e9}d \u{2500}x9".as_bytes();
        for len in (0..=64).chain([65, 79, 80, 100, 143, 200]) {
            for head in (0..HEADS).map(|h| h * 3) {
                let buffer: Vec<u8> = (0..head + len)
                    .map(|i| pattern[(i * 5 + i / 4) % pattern.len()])
                    .collect();
                let haystack = &buffer[head..];
                for start in starts(haystack.len()) {
                    let naive = (start..haystack.len()).find(|&q| set[usize::from(haystack[q])]);
                    assert_eq!(
                        ranges.find(haystack, start),
                        naive,
                        "len {len}, head {head}, start {start}"
                    );
                }
            }
        }
    }
}
