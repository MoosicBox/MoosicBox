/* Pinned C opus_encode oracle for the Opus layer port (encoder/fix.rs).
   Per case: opus_encoder_create, the case's ctls, then `frames` packets of
   the integer test signal of celt/fix/celt_oracle.c. Where alt_every is set,
   every other block of alt_every packets uses the case's nonzero alt_*
   frame size, bitrate, bandwidth and forced mode instead. Each packet is
   written as a LE u16 length, its bytes, then the LE u32 final range. */
#include "opus.h"
#include <stdio.h>
#include <stdlib.h>

/* opus_private.h */
#define OPUS_SET_FORCE_MODE_REQUEST 11002
#define OPUS_SET_FORCE_MODE(x) OPUS_SET_FORCE_MODE_REQUEST, __opus_check_int(x)

static int isin(unsigned int phase) {
    long long h = 32768, x = (phase >> 16) & 32767, num = 4 * x * (h - x);
    int v = (int)((num * 4 * 32767) / (5 * h * h - num));
    return (phase & 0x80000000u) ? -v : v;
}

static unsigned int lcg(unsigned int s) { return s * 1664525u + 1013904223u; }

static short sample(unsigned int n, int ch, unsigned int seg_len) {
    unsigned int seg = (n / seg_len) % 6, k = n % seg_len;
    unsigned int noise = lcg(lcg(n * 2 + ch) ^ 0x9e3779b9u);
    int nz = (int)((noise >> 16) & 0xffff) - 32768;
    long long v = 0;
    switch (seg) {
    case 0:
        for (int h = 1; h <= 4; h++)
            v += isin(n * 13421773u * (unsigned int)h) * (8000 / h) / 32768;
        v += nz / 256;
        break;
    case 1:
        v = (long long)nz * 24000 / 32768 >> ((k % 1200) / 60);
        break;
    case 2:
        v = 0;
        break;
    case 3:
        v = isin(n * 89478485u) * 20000LL / 32768;
        break;
    case 4:
        v = (long long)nz * 9000 / 32768;
        break;
    default:
        v = isin(n * 5368709u) * 12000LL / 32768
            + isin((unsigned int)((unsigned long long)k * k * 3000u)) * 4000LL / 32768;
        break;
    }
    if (ch == 1) {
        int other = (int)((lcg(n ^ 0x5bd1e995u) >> 16) & 0xffff) - 32768;
        v = seg == 4 ? (long long)other * 9000 / 32768 : v * 3 / 4 + other / 64;
    }
    if (v > 32767) v = 32767;
    if (v < -32768) v = -32768;
    return (short)v;
}

typedef struct {
    int application, rate, channels, frame_size, frames;
    int bitrate, vbr, cvbr, complexity, force_mode, bandwidth, max_bytes, switch_every;
    int alt_every, alt_frame, alt_bitrate, alt_bandwidth, alt_mode;
} Case;

#define RLD OPUS_APPLICATION_RESTRICTED_LOWDELAY
#define AUD OPUS_APPLICATION_AUDIO
#define CELT 1002
#define HYB 1001
#define SILK 1000
#define FB OPUS_BANDWIDTH_FULLBAND
#define SWB OPUS_BANDWIDTH_SUPERWIDEBAND
#define WB OPUS_BANDWIDTH_WIDEBAND
#define MB OPUS_BANDWIDTH_MEDIUMBAND
#define NB OPUS_BANDWIDTH_NARROWBAND
#define AUTO OPUS_AUTO

static const Case cases[] = {
    /* app rate ch frame frames bitrate vbr cvbr cx mode bandwidth max_bytes switch */
    {RLD, 48000, 2, 960, 30, 64000, 0, 0, 10, AUTO, AUTO, 1500, 0},
    {RLD, 48000, 1, 480, 40, 32000, 1, 1, 9, AUTO, AUTO, 1500, 0},
    {AUD, 48000, 2, 960, 30, 128000, 0, 0, 9, CELT, AUTO, 1500, 0},
    {AUD, 48000, 2, 960, 40, 20000, 0, 0, 9, CELT, AUTO, 1500, 0},
    {AUD, 48000, 2, 1920, 20, 48000, 0, 0, 9, CELT, AUTO, 4000, 0},
    {AUD, 48000, 1, 2880, 12, 40000, 1, 1, 9, CELT, AUTO, 4000, 0},
    {AUD, 16000, 1, 320, 30, 24000, 0, 0, 9, CELT, AUTO, 1500, 0},
    {AUD, 24000, 2, 120, 120, 96000, 0, 0, 9, CELT, AUTO, 1500, 0},
    {AUD, 48000, 2, 960, 30, 96000, 0, 0, 9, AUTO, AUTO, 1500, 0},
    {AUD, 48000, 1, 120, 120, 64000, 1, 1, 10, CELT, AUTO, 1500, 0},
    {AUD, 48000, 2, 480, 40, 48000, 0, 0, 9, CELT, OPUS_BANDWIDTH_SUPERWIDEBAND, 1500, 0},
    {AUD, 48000, 1, 960, 10, 1000, 0, 0, 9, CELT, AUTO, 1500, 0},
    {AUD, 48000, 1, 5760, 6, 1000, 0, 0, 9, CELT, AUTO, 1500, 0},
    {AUD, 48000, 2, 5760, 8, 64000, 0, 0, 9, CELT, AUTO, 4000, 0},
    {AUD, 48000, 2, 960, 30, 14000, 1, 0, 5, CELT, AUTO, 1500, 0},
    {AUD, 8000, 2, 160, 30, 32000, 0, 0, 9, CELT, AUTO, 1500, 0},
    {AUD, 48000, 1, 960, 30, 32000, 0, 0, 9, HYB, FB, 1500, 0},
    {AUD, 48000, 2, 960, 30, 64000, 0, 0, 10, HYB, FB, 1500, 0},
    {AUD, 48000, 2, 480, 40, 32000, 0, 0, 9, HYB, SWB, 1500, 0},
    {AUD, 24000, 1, 480, 40, 24000, 1, 1, 9, HYB, SWB, 1500, 0},
    {AUD, 48000, 2, 960, 30, 48000, 1, 0, 9, HYB, FB, 1500, 0},
    {AUD, 48000, 2, 960, 32, 64000, 0, 0, 9, HYB, FB, 1500, 4},
    {AUD, 48000, 1, 480, 40, 32000, 0, 0, 9, HYB, SWB, 1500, 5},
    {AUD, 48000, 2, 1920, 16, 64000, 0, 0, 9, HYB, FB, 4000, 0},
    {AUD, 16000, 1, 320, 30, 20000, 0, 0, 9, SILK, WB, 1500, 0},
    {AUD, 48000, 2, 960, 30, 24000, 0, 0, 9, SILK, WB, 1500, 0},
    {AUD, 48000, 1, 960, 32, 32000, 0, 0, 9, SILK, WB, 1500, 4},
    /* SILK internal-rate switching: alt_every alt_frame alt_bitrate alt_bandwidth alt_mode */
    {AUD, 16000, 1, 160, 640, 24000, 0, 0, 9, SILK, AUTO, 1500, 0, 160, 0, 6000, 0, 0},
    {AUD, 48000, 2, 960, 450, 32000, 1, 0, 9, SILK, WB, 1500, 0, 150, 0, 0, NB, 0},
    {AUD, 12000, 1, 240, 540, 20000, 1, 1, 5, SILK, MB, 1500, 0, 180, 0, 0, NB, 0},
    {AUD, 24000, 1, 480, 300, 40000, 0, 0, 9, HYB, SWB, 1500, 0, 50, 0, 0, WB, 0},
    /* Packet-size changes */
    {AUD, 16000, 1, 320, 120, 20000, 0, 0, 9, SILK, WB, 1500, 0, 7, 160, 0, 0, 0},
    {AUD, 48000, 2, 960, 60, 32000, 0, 0, 9, SILK, WB, 4000, 0, 5, 2880, 0, 0, 0},
    {AUD, 48000, 1, 1920, 60, 24000, 1, 0, 9, SILK, WB, 4000, 0, 4, 480, 0, 0, 0},
    {AUD, 48000, 2, 960, 80, 64000, 0, 0, 9, HYB, FB, 1500, 0, 6, 480, 0, 0, 0},
    /* Auto mode with a changing bitrate */
    {AUD, 48000, 1, 960, 300, 48000, 0, 0, 9, AUTO, AUTO, 1500, 0, 50, 0, 9000, 0, 0},
    {AUD, 48000, 2, 960, 300, 80000, 1, 1, 9, AUTO, AUTO, 1500, 0, 40, 0, 14000, 0, 0},
    {AUD, 16000, 2, 320, 300, 40000, 0, 0, 9, AUTO, AUTO, 1500, 0, 60, 160, 10000, 0, 0},
};

int main(void) {
    for (unsigned int ci = 0; ci < sizeof cases / sizeof cases[0]; ci++) {
        const Case *c = &cases[ci];
        int err;
        OpusEncoder *st = opus_encoder_create(c->rate, c->channels, c->application, &err);
        if (err) return 1;
        opus_encoder_ctl(st, OPUS_SET_BITRATE(c->bitrate));
        opus_encoder_ctl(st, OPUS_SET_VBR(c->vbr));
        opus_encoder_ctl(st, OPUS_SET_VBR_CONSTRAINT(c->cvbr));
        opus_encoder_ctl(st, OPUS_SET_COMPLEXITY(c->complexity));
        opus_encoder_ctl(st, OPUS_SET_FORCE_MODE(c->force_mode));
        opus_encoder_ctl(st, OPUS_SET_BANDWIDTH(c->bandwidth));
        unsigned int seg_len = 2400 * (unsigned int)c->rate / 48000;
        int max_frame = c->alt_frame > c->frame_size ? c->alt_frame : c->frame_size;
        short *pcm = malloc(sizeof(short) * max_frame * c->channels);
        unsigned char *buf = malloc(c->max_bytes);
        unsigned int pos = 0;
        for (int f = 0; f < c->frames; f++) {
            int frame_size = c->frame_size;
            if (c->switch_every)
                opus_encoder_ctl(st, OPUS_SET_FORCE_MODE((f / c->switch_every) & 1 ? CELT : c->force_mode));
            if (c->alt_every) {
                int alt = (f / c->alt_every) & 1;
                if (alt && c->alt_frame) frame_size = c->alt_frame;
                if (c->alt_bitrate)
                    opus_encoder_ctl(st, OPUS_SET_BITRATE(alt ? c->alt_bitrate : c->bitrate));
                if (c->alt_bandwidth)
                    opus_encoder_ctl(st, OPUS_SET_BANDWIDTH(alt ? c->alt_bandwidth : c->bandwidth));
                if (c->alt_mode)
                    opus_encoder_ctl(st, OPUS_SET_FORCE_MODE(alt ? c->alt_mode : c->force_mode));
            }
            for (int i = 0; i < frame_size; i++)
                for (int ch = 0; ch < c->channels; ch++)
                    pcm[i * c->channels + ch] = sample(pos + (unsigned int)i, ch, seg_len);
            pos += (unsigned int)frame_size;
            int ret = opus_encode(st, pcm, frame_size, buf, c->max_bytes);
            if (ret < 0) return 2;
            opus_uint32 rng;
            opus_encoder_ctl(st, OPUS_GET_FINAL_RANGE(&rng));
            putchar(ret & 255);
            putchar(ret >> 8);
            fwrite(buf, 1, ret, stdout);
            for (int b = 0; b < 4; b++) putchar((rng >> (8 * b)) & 255);
        }
        free(pcm);
        free(buf);
        opus_encoder_destroy(st);
    }
    return 0;
}
