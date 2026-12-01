//! Bit-exactness against the pinned C encoder (`celt_oracle.c`).

use super::{BITRATE_MAX, CeltEncoder, SilkInfo};
use crate::range::RangeEncoder;

fn isin(phase: u32) -> i64 {
    let h = 32768_i64;
    let x = i64::from((phase >> 16) & 32767);
    let num = 4 * x * (h - x);
    let v = (num * 4 * 32767) / (5 * h * h - num);
    if phase & 0x8000_0000 != 0 { -v } else { v }
}

const fn lcg(s: u32) -> u32 {
    s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)
}

/// `sample()` of `celt_oracle.c`.
pub fn sample(n: u32, ch: u32, seg_len: u32) -> i16 {
    let seg = (n / seg_len) % 6;
    let k = n % seg_len;
    let noise = lcg(lcg(n.wrapping_mul(2).wrapping_add(ch)) ^ 0x9e37_79b9);
    let nz = i64::from((noise >> 16) & 0xffff) - 32768;
    let mut v: i64 = match seg {
        0 => {
            let mut v = 0;
            for h in 1..=4_u32 {
                v += isin(n.wrapping_mul(13_421_773).wrapping_mul(h)) * (8000 / i64::from(h))
                    / 32768;
            }
            v + nz / 256
        }
        1 => (nz * 24000 / 32768) >> ((k % 1200) / 60),
        2 => 0,
        3 => isin(n.wrapping_mul(89_478_485)) * 20000 / 32768,
        4 => nz * 9000 / 32768,
        _ => {
            isin(n.wrapping_mul(5_368_709)) * 12000 / 32768
                + isin((u64::from(k) * u64::from(k) * 3000) as u32) * 4000 / 32768
        }
    };
    if ch == 1 {
        let other = i64::from((lcg(n ^ 0x5bd1_e995) >> 16) & 0xffff) - 32768;
        v = if seg == 4 {
            other * 9000 / 32768
        } else {
            v * 3 / 4 + other / 64
        };
    }
    v.clamp(-32768, 32767) as i16
}

struct Case {
    rate: u32,
    channels: usize,
    stream_channels: usize,
    frame_size: usize,
    frames: usize,
    bitrate: i32,
    vbr: bool,
    cvbr: bool,
    complexity: i32,
    bytes: usize,
    start: usize,
    end: usize,
    loss: i32,
    lsb_depth: i32,
    prediction: i32,
    disable_inv: bool,
}

const fn case(
    rate: u32,
    ch: usize,
    sch: usize,
    frame: usize,
    frames: usize,
    bitrate: i32,
    vbr: u8,
    cvbr: u8,
    complexity: i32,
    bytes: usize,
    start: usize,
    end: usize,
    loss: i32,
    lsb_depth: i32,
    prediction: i32,
    inv: u8,
) -> Case {
    Case {
        rate,
        channels: ch,
        stream_channels: sch,
        frame_size: frame,
        frames,
        bitrate,
        vbr: vbr != 0,
        cvbr: cvbr != 0,
        complexity,
        bytes,
        start,
        end,
        loss,
        lsb_depth,
        prediction,
        disable_inv: inv != 0,
    }
}

const CASES: [Case; 18] = [
    case(
        48000, 1, 1, 960, 30, 64000, 0, 0, 10, 1275, 0, 21, 0, 24, 2, 0,
    ),
    case(
        48000, 2, 2, 960, 30, 128_000, 1, 1, 10, 1275, 0, 21, 0, 24, 2, 0,
    ),
    case(
        48000, 2, 2, 480, 40, 96000, 1, 0, 9, 1275, 0, 21, 0, 24, 2, 0,
    ),
    case(
        48000, 1, 1, 240, 60, 32000, 0, 0, 5, 1275, 0, 17, 0, 16, 2, 0,
    ),
    case(
        48000, 2, 2, 120, 120, 128_000, 0, 0, 10, 1275, 0, 21, 0, 24, 2, 1,
    ),
    case(
        48000, 2, 1, 960, 30, 48000, 1, 1, 10, 1275, 0, 21, 0, 24, 2, 0,
    ),
    case(
        16000, 1, 1, 320, 30, 24000, 1, 1, 8, 1275, 0, 21, 0, 24, 2, 0,
    ),
    case(
        48000,
        2,
        2,
        960,
        30,
        BITRATE_MAX,
        0,
        0,
        7,
        200,
        0,
        19,
        0,
        24,
        2,
        0,
    ),
    case(
        48000, 1, 1, 480, 40, 40000, 1, 1, 3, 1275, 0, 21, 15, 24, 1, 0,
    ),
    case(
        48000, 2, 2, 960, 30, 24000, 0, 0, 1, 1275, 0, 21, 0, 24, 0, 0,
    ),
    case(
        24000, 2, 2, 480, 30, 64000, 1, 0, 4, 1275, 0, 21, 0, 24, 2, 0,
    ),
    case(
        48000, 1, 1, 960, 30, 160_000, 1, 1, 2, 1275, 0, 21, 0, 24, 2, 0,
    ),
    case(
        48000, 1, 1, 960, 30, 12000, 1, 1, 10, 1275, 17, 21, 0, 24, 2, 0,
    ),
    case(
        48000, 2, 2, 960, 30, 20000, 1, 1, 10, 1275, 17, 21, 0, 24, 2, 0,
    ),
    case(
        48000, 2, 2, 480, 40, 18000, 1, 0, 6, 1275, 17, 19, 0, 24, 2, 0,
    ),
    case(
        48000,
        1,
        1,
        480,
        40,
        BITRATE_MAX,
        0,
        0,
        10,
        60,
        17,
        21,
        0,
        24,
        2,
        0,
    ),
    case(
        48000, 1, 1, 960, 30, 5000, 1, 1, 10, 1275, 17, 21, 0, 24, 2, 0,
    ),
    case(
        48000, 2, 2, 960, 30, 48000, 0, 0, 0, 1275, 0, 21, 0, 24, 2, 0,
    ),
];

#[test]
fn celt_encoder_matches_pinned_c() {
    let reference = include_bytes!("reference/celt.bin");
    let mut pos = 0;
    let mut mismatches = Vec::new();
    for (ci, c) in CASES.iter().enumerate() {
        let mut st = CeltEncoder::new(c.rate, c.channels).unwrap();
        st.set_stream_channels(c.stream_channels);
        st.set_complexity(c.complexity);
        st.set_vbr(c.vbr);
        st.set_vbr_constraint(c.cvbr);
        st.set_bitrate(c.bitrate);
        st.set_start_band(c.start);
        st.set_end_band(c.end);
        st.set_packet_loss_perc(c.loss);
        st.set_lsb_depth(c.lsb_depth);
        st.set_prediction(c.prediction);
        st.set_phase_inversion_disabled(c.disable_inv);
        let seg_len = (5 * c.frame_size * (48000 / c.rate as usize)) as u32;
        for f in 0..c.frames {
            let mut pcm = vec![0_i16; c.frame_size * c.channels];
            for i in 0..c.frame_size {
                for ch in 0..c.channels {
                    pcm[i * c.channels + ch] =
                        sample((f * c.frame_size + i) as u32, ch as u32, seg_len);
                }
            }
            let packet = if c.start != 0 {
                let mut enc = RangeEncoder::new(c.bytes).unwrap();
                let f32_ = f as u32;
                enc.ec_enc_bit_logp(f & 1 != 0, 1).unwrap();
                enc.ec_enc_uint(f32_ % 7, 7).unwrap();
                enc.ec_enc_bits(0x2a5 ^ f32_, 10).unwrap();
                enc.ec_enc_icdf(f % 3, &[200, 90, 0], 8).unwrap();
                st.set_silk_info(SilkInfo {
                    signal_type: (f % 3) as i32,
                    offset: if f & 2 != 0 { 80 } else { 120 },
                });
                let n = st
                    .encode_with_ec(&pcm, c.frame_size, c.bytes, &mut enc)
                    .unwrap();
                let mut bytes = enc.finish().unwrap();
                bytes.truncate(n);
                bytes
            } else {
                st.encode(&pcm, c.frame_size, c.bytes).unwrap()
            };
            let len = usize::from(u16::from_le_bytes([reference[pos], reference[pos + 1]]));
            let expected = &reference[pos + 2..pos + 2 + len];
            let rng =
                u32::from_le_bytes(reference[pos + 2 + len..pos + 6 + len].try_into().unwrap());
            pos += 6 + len;
            if packet != expected || st.final_range() != rng {
                mismatches.push(format!(
                    "case {ci} frame {f}: len {} vs {len}, rng {:08x} vs {rng:08x}",
                    packet.len(),
                    st.final_range()
                ));
            }
        }
    }
    assert_eq!(pos, reference.len());
    assert!(
        mismatches.is_empty(),
        "{} mismatches:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}
