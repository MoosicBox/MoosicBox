//! Bit-exactness of the Opus layer port against the pinned C `opus_encode`
//! (`fix_oracle.c`).

use super::celt::fix::tests::sample;
use super::fix::{
    APPLICATION_AUDIO as AUD, APPLICATION_RESTRICTED_LOWDELAY as RLD, BANDWIDTH_SUPERWIDEBAND,
    MODE_CELT_ONLY as CELT, OPUS_AUTO as AUTO, OpusEncoder,
};

/// `(application, rate, channels, frame, frames, bitrate, vbr, cvbr,
/// complexity, force_mode, bandwidth, max_bytes)` as in `fix_oracle.c`.
type Case = (
    i32,
    i32,
    i32,
    usize,
    usize,
    i32,
    bool,
    bool,
    i32,
    i32,
    i32,
    usize,
);

const SWB: i32 = BANDWIDTH_SUPERWIDEBAND;

#[rustfmt::skip]
const CASES: [Case; 16] = [
    (RLD, 48000, 2, 960, 30, 64000, false, false, 10, AUTO, AUTO, 1500),
    (RLD, 48000, 1, 480, 40, 32000, true, true, 9, AUTO, AUTO, 1500),
    (AUD, 48000, 2, 960, 30, 128_000, false, false, 9, CELT, AUTO, 1500),
    (AUD, 48000, 2, 960, 40, 20000, false, false, 9, CELT, AUTO, 1500),
    (AUD, 48000, 2, 1920, 20, 48000, false, false, 9, CELT, AUTO, 4000),
    (AUD, 48000, 1, 2880, 12, 40000, true, true, 9, CELT, AUTO, 4000),
    (AUD, 16000, 1, 320, 30, 24000, false, false, 9, CELT, AUTO, 1500),
    (AUD, 24000, 2, 120, 120, 96000, false, false, 9, CELT, AUTO, 1500),
    (AUD, 48000, 2, 960, 30, 96000, false, false, 9, AUTO, AUTO, 1500),
    (AUD, 48000, 1, 120, 120, 64000, true, true, 10, CELT, AUTO, 1500),
    (AUD, 48000, 2, 480, 40, 48000, false, false, 9, CELT, SWB, 1500),
    (AUD, 48000, 1, 960, 10, 1000, false, false, 9, CELT, AUTO, 1500),
    (AUD, 48000, 1, 5760, 6, 1000, false, false, 9, CELT, AUTO, 1500),
    (AUD, 48000, 2, 5760, 8, 64000, false, false, 9, CELT, AUTO, 4000),
    (AUD, 48000, 2, 960, 30, 14000, true, false, 5, CELT, AUTO, 1500),
    (AUD, 8000, 2, 160, 30, 32000, false, false, 9, CELT, AUTO, 1500),
];

#[test]
fn opus_encoder_celt_matches_pinned_c() {
    let reference = include_bytes!("reference/opus.bin");
    let mut pos = 0;
    let mut mismatches = Vec::new();
    for (ci, &(app, rate, ch, frame, frames, bitrate, vbr, cvbr, cx, mode, bw, max_bytes)) in
        CASES.iter().enumerate()
    {
        let mut st = OpusEncoder::new(rate, ch, app).unwrap();
        st.set_bitrate(bitrate);
        st.set_vbr(vbr);
        st.set_vbr_constraint(cvbr);
        st.set_complexity(cx);
        st.set_force_mode(mode);
        st.set_bandwidth(bw);
        let seg_len = (2400 * rate / 48000) as u32;
        let channels = ch as usize;
        for f in 0..frames {
            let mut pcm = vec![0_i16; frame * channels];
            for i in 0..frame {
                for c in 0..channels {
                    pcm[i * channels + c] = sample((f * frame + i) as u32, c as u32, seg_len);
                }
            }
            let packet = st.encode(&pcm, frame, max_bytes);
            let len = usize::from(u16::from_le_bytes([reference[pos], reference[pos + 1]]));
            let expected = &reference[pos + 2..pos + 2 + len];
            let rng =
                u32::from_le_bytes(reference[pos + 2 + len..pos + 6 + len].try_into().unwrap());
            pos += 6 + len;
            match packet {
                Ok(p) if p == expected && st.final_range() == rng => {}
                Ok(p) => mismatches.push(format!(
                    "case {ci} frame {f}: len {} vs {len}, toc {:02x} vs {:02x}, rng {:08x} vs {rng:08x}",
                    p.len(),
                    p[0],
                    expected[0],
                    st.final_range()
                )),
                Err(e) => mismatches.push(format!("case {ci} frame {f}: {e:?}")),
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
