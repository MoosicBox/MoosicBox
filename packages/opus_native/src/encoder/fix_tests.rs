//! Bit-exactness of the Opus layer port against the pinned C `opus_encode`
//! (`fix_oracle.c`).

use super::celt::fix::tests::sample;
use super::fix::{
    APPLICATION_AUDIO as AUD, APPLICATION_RESTRICTED_LOWDELAY as RLD, BANDWIDTH_FULLBAND as FB,
    BANDWIDTH_MEDIUMBAND as MB, BANDWIDTH_NARROWBAND as NB, BANDWIDTH_SUPERWIDEBAND,
    BANDWIDTH_WIDEBAND as WB, MODE_CELT_ONLY as CELT, MODE_HYBRID as HYB, MODE_SILK_ONLY as SILK,
    OPUS_AUTO as AUTO, OpusEncoder,
};

/// `(application, rate, channels, frame, frames, bitrate, vbr, cvbr,
/// complexity, force_mode, bandwidth, max_bytes, switch_every, alt_every,
/// alt_frame, alt_bitrate, alt_bandwidth, alt_mode)` as in `fix_oracle.c`.
#[rustfmt::skip]
type Case = (
    i32, i32, i32, usize, usize, i32, bool, bool, i32, i32, i32, usize, usize, usize, usize, i32,
    i32, i32,
);

const SWB: i32 = BANDWIDTH_SUPERWIDEBAND;

#[rustfmt::skip]
const CASES: [Case; 38] = [
    (RLD, 48000, 2, 960, 30, 64000, false, false, 10, AUTO, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (RLD, 48000, 1, 480, 40, 32000, true, true, 9, AUTO, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 960, 30, 128_000, false, false, 9, CELT, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 960, 40, 20000, false, false, 9, CELT, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 1920, 20, 48000, false, false, 9, CELT, AUTO, 4000, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 1, 2880, 12, 40000, true, true, 9, CELT, AUTO, 4000, 0, 0, 0, 0, 0, 0),
    (AUD, 16000, 1, 320, 30, 24000, false, false, 9, CELT, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 24000, 2, 120, 120, 96000, false, false, 9, CELT, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 960, 30, 96000, false, false, 9, AUTO, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 1, 120, 120, 64000, true, true, 10, CELT, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 480, 40, 48000, false, false, 9, CELT, SWB, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 1, 960, 10, 1000, false, false, 9, CELT, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 1, 5760, 6, 1000, false, false, 9, CELT, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 5760, 8, 64000, false, false, 9, CELT, AUTO, 4000, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 960, 30, 14000, true, false, 5, CELT, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 8000, 2, 160, 30, 32000, false, false, 9, CELT, AUTO, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 1, 960, 30, 32000, false, false, 9, HYB, FB, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 960, 30, 64000, false, false, 10, HYB, FB, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 480, 40, 32000, false, false, 9, HYB, SWB, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 24000, 1, 480, 40, 24000, true, true, 9, HYB, SWB, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 960, 30, 48000, true, false, 9, HYB, FB, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 960, 32, 64000, false, false, 9, HYB, FB, 1500, 4, 0, 0, 0, 0, 0),
    (AUD, 48000, 1, 480, 40, 32000, false, false, 9, HYB, SWB, 1500, 5, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 1920, 16, 64000, false, false, 9, HYB, FB, 4000, 0, 0, 0, 0, 0, 0),
    (AUD, 16000, 1, 320, 30, 20000, false, false, 9, SILK, WB, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 2, 960, 30, 24000, false, false, 9, SILK, WB, 1500, 0, 0, 0, 0, 0, 0),
    (AUD, 48000, 1, 960, 32, 32000, false, false, 9, SILK, WB, 1500, 4, 0, 0, 0, 0, 0),
    (AUD, 16000, 1, 160, 640, 24000, false, false, 9, SILK, AUTO, 1500, 0, 160, 0, 6000, 0, 0),
    (AUD, 48000, 2, 960, 450, 32000, true, false, 9, SILK, WB, 1500, 0, 150, 0, 0, NB, 0),
    (AUD, 12000, 1, 240, 540, 20000, true, true, 5, SILK, MB, 1500, 0, 180, 0, 0, NB, 0),
    (AUD, 24000, 1, 480, 300, 40000, false, false, 9, HYB, SWB, 1500, 0, 50, 0, 0, WB, 0),
    (AUD, 16000, 1, 320, 120, 20000, false, false, 9, SILK, WB, 1500, 0, 7, 160, 0, 0, 0),
    (AUD, 48000, 2, 960, 60, 32000, false, false, 9, SILK, WB, 4000, 0, 5, 2880, 0, 0, 0),
    (AUD, 48000, 1, 1920, 60, 24000, true, false, 9, SILK, WB, 4000, 0, 4, 480, 0, 0, 0),
    (AUD, 48000, 2, 960, 80, 64000, false, false, 9, HYB, FB, 1500, 0, 6, 480, 0, 0, 0),
    (AUD, 48000, 1, 960, 300, 48000, false, false, 9, AUTO, AUTO, 1500, 0, 50, 0, 9000, 0, 0),
    (AUD, 48000, 2, 960, 300, 80000, true, true, 9, AUTO, AUTO, 1500, 0, 40, 0, 14000, 0, 0),
    (AUD, 16000, 2, 320, 300, 40000, false, false, 9, AUTO, AUTO, 1500, 0, 60, 160, 10000, 0, 0),
];

#[test]
fn opus_encoder_matches_pinned_c() {
    let reference = include_bytes!("reference/opus.bin");
    let mut pos = 0;
    let mut mismatches = Vec::new();
    for (
        ci,
        &(
            app,
            rate,
            ch,
            frame,
            frames,
            bitrate,
            vbr,
            cvbr,
            cx,
            mode,
            bw,
            max_bytes,
            every,
            alt_every,
            alt_frame,
            alt_bitrate,
            alt_bandwidth,
            alt_mode,
        ),
    ) in CASES.iter().enumerate()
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
        let mut position = 0;
        for f in 0..frames {
            let mut frame = frame;
            if let Some(block) = f.checked_div(every) {
                st.set_force_mode(if block & 1 == 1 { CELT } else { mode });
            }
            if let Some(block) = f.checked_div(alt_every) {
                let alt = block & 1 == 1;
                if alt && alt_frame != 0 {
                    frame = alt_frame;
                }
                if alt_bitrate != 0 {
                    st.set_bitrate(if alt { alt_bitrate } else { bitrate });
                }
                if alt_bandwidth != 0 {
                    st.set_bandwidth(if alt { alt_bandwidth } else { bw });
                }
                if alt_mode != 0 {
                    st.set_force_mode(if alt { alt_mode } else { mode });
                }
            }
            let mut pcm = vec![0_i16; frame * channels];
            for i in 0..frame {
                for c in 0..channels {
                    pcm[i * channels + c] = sample((position + i) as u32, c as u32, seg_len);
                }
            }
            position += frame;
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
