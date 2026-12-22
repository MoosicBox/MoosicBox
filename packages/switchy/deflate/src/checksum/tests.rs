//! The checksums against their definitions, and every hardware tier against the portable code.

use super::*;

fn crc32_bitwise(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

fn adler32_bytewise(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1_u32, 0_u32);
    for &byte in bytes {
        a = (a + u32::from(byte)) % ADLER_MOD;
        b = (b + a) % ADLER_MOD;
    }
    (b << 16) | a
}

#[test]
fn published_check_values() {
    // The "check" values of the CRC catalogue and RFC 1950's example.
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    assert_eq!(crc32(b""), 0);
    assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    assert_eq!(adler32(b""), 1);
}

#[test]
fn match_the_definitions_across_lengths_and_splits() {
    let mut seed = 0x9e37_79b9_u32;
    let data: Vec<u8> = (0..40_000)
        .map(|i| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            // Long runs of 0xff stress Adler-32's overflow bound.
            if i % 20_000 < 12_000 {
                0xff
            } else {
                seed as u8
            }
        })
        .collect();
    for len in [0, 1, 15, 16, 17, 255, 5551, 5552, 5553, 11_104, 40_000] {
        let bytes = &data[..len];
        assert_eq!(crc32(bytes), crc32_bitwise(bytes), "crc {len}");
        assert_eq!(adler32(bytes), adler32_bytewise(bytes), "adler {len}");
        for split in [0, len.min(1), len / 3, len.saturating_sub(1)] {
            let mut crc = Crc32::new();
            let mut adler = Adler32::new();
            for part in [&bytes[..split], &bytes[split..]] {
                crc.update(part);
                adler.update(part);
            }
            assert_eq!(crc.finish(), crc32_bitwise(bytes));
            assert_eq!(adler.finish(), adler32_bytewise(bytes));
        }
    }
}

/// Every CRC-32 backend this CPU runs.
fn crc_backends() -> Vec<CrcBackend> {
    vec![
        CrcBackend::Portable,
        #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
        CrcBackend::Pclmul,
        #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
        CrcBackend::Vpclmul256,
        #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
        CrcBackend::Vpclmul512,
        #[cfg(all(
            target_arch = "aarch64",
            target_endian = "little",
            not(feature = "simulator")
        ))]
        CrcBackend::Crc,
        #[cfg(all(
            target_arch = "aarch64",
            target_endian = "little",
            not(feature = "simulator")
        ))]
        CrcBackend::Pmull,
    ]
    .into_iter()
    .filter(|backend| match backend {
        CrcBackend::Portable => true,
        #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
        CrcBackend::Pclmul => x86_64::pclmul_supported(),
        #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
        CrcBackend::Vpclmul256 => x86_64::vpclmul256_supported(),
        #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
        CrcBackend::Vpclmul512 => x86_64::vpclmul512_supported(),
        #[cfg(all(
            target_arch = "aarch64",
            target_endian = "little",
            not(feature = "simulator")
        ))]
        CrcBackend::Crc => aarch64::crc_supported(),
        #[cfg(all(
            target_arch = "aarch64",
            target_endian = "little",
            not(feature = "simulator")
        ))]
        CrcBackend::Pmull => aarch64::pmull_supported(),
    })
    .collect()
}

/// Every Adler-32 backend this CPU runs.
fn adler_backends() -> Vec<AdlerBackend> {
    vec![
        AdlerBackend::Portable,
        #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
        AdlerBackend::Avx2,
        #[cfg(all(
            target_arch = "aarch64",
            target_endian = "little",
            not(feature = "simulator")
        ))]
        AdlerBackend::Neon,
    ]
    .into_iter()
    .filter(|backend| match backend {
        AdlerBackend::Portable => true,
        #[cfg(all(target_arch = "x86_64", not(feature = "simulator")))]
        AdlerBackend::Avx2 => x86_64::avx2_supported(),
        #[cfg(all(
            target_arch = "aarch64",
            target_endian = "little",
            not(feature = "simulator")
        ))]
        AdlerBackend::Neon => true,
    })
    .collect()
}

/// `bytes` through every backend from the given states, against the portable one.
fn assert_backends_agree(crc: u32, (a, b): (u32, u32), bytes: &[u8]) {
    let expected = portable::crc32(crc, bytes);
    for backend in crc_backends() {
        let len = bytes.len();
        assert_eq!(
            backend.update(crc, bytes),
            expected,
            "{backend:?} {len} bytes"
        );
    }
    let expected = portable::adler32(a, b, bytes);
    for backend in adler_backends() {
        let len = bytes.len();
        assert_eq!(
            backend.update(a, b, bytes),
            expected,
            "{backend:?} {len} bytes"
        );
    }
}

#[test]
fn backends_agree_at_every_length_and_alignment() {
    // Every split of the vector loops, their single steps and their tails, at each offset
    // from a 64-byte boundary, and on each side of Adler-32's reductions.
    let data: Vec<u8> = (0..12_000_u32)
        .map(|i| (i.wrapping_mul(0x9e37_79b1) >> 24) as u8)
        .collect();
    for len in (0..=1100).chain(5400..5700).chain(11_000..11_100) {
        let at = len % 64;
        assert_backends_agree(0x1234_5678, (1, 0), &data[at..at + len]);
    }
    for at in 0..64 {
        assert_backends_agree(!0, (1, 0), &data[at..at + 777]);
    }
}

#[test]
fn backends_agree_on_the_largest_sums() {
    // All 0xff from the largest sums: Adler-32's 32-bit totals come closest to overflowing.
    let data = vec![0xff; 40_000];
    let most = ADLER_MOD - 1;
    for len in [64, 5504, 5536, 5552, 5553, 11_104, 40_000] {
        assert_backends_agree(!0, (most, most), &data[..len]);
    }
    assert_backends_agree(0, (0, 0), &vec![0; 40_000]);
}

/// What short and long inputs use on this machine, so a tier can't silently drop out.
#[test]
fn detection_picks_a_supported_backend() {
    for len in [0, 1, 7, 8, 63, 64, 127, 128, 255, 256, 65_536] {
        assert!(crc_backends().contains(&CrcBackend::detect(len)));
        assert!(adler_backends().contains(&AdlerBackend::detect(len)));
    }
    if crc_backends().len() > 1 {
        assert_ne!(CrcBackend::detect(65_536), CrcBackend::Portable);
    }
    if adler_backends().len() > 1 {
        assert_ne!(AdlerBackend::detect(65_536), AdlerBackend::Portable);
    }
}

proptest::proptest! {
    #[test]
    fn backends_agree(
        crc in proptest::num::u32::ANY,
        a in 0..ADLER_MOD,
        b in 0..ADLER_MOD,
        bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..20_000),
        at in 0_usize..64,
    ) {
        assert_backends_agree(crc, (a, b), &bytes[at.min(bytes.len())..]);
    }

    #[test]
    fn pieces_add_up_to_the_whole(
        bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..5000),
        cuts in proptest::collection::vec(0_usize..5000, 0..6),
    ) {
        let mut cuts: Vec<usize> = cuts.into_iter().map(|cut| cut.min(bytes.len())).collect();
        cuts.extend([0, bytes.len()]);
        cuts.sort_unstable();
        let (mut crc, mut adler) = (Crc32::new(), Adler32::new());
        for pair in cuts.windows(2) {
            crc.update(&bytes[pair[0]..pair[1]]);
            adler.update(&bytes[pair[0]..pair[1]]);
        }
        proptest::prop_assert_eq!(crc.finish(), crc32_bitwise(&bytes));
        proptest::prop_assert_eq!(adler.finish(), adler32_bytewise(&bytes));
    }
}
