/* Pinned C celt_encode_with_ec oracle. Per case: celt_encoder_init, the
   case's ctls, then `frames` frames of an integer-generated test signal
   (harmonic, clicks, silence, pure tone, noise and low tone segments; see
   sample()). Hybrid cases share a range coder that first codes a few
   SILK-like symbols. Each frame is written as a LE u16 length, its bytes,
   then the LE u32 final range. */
#include "config.h"
#include "celt.h"
#include "entenc.h"
#include "opus_defines.h"
#include <stdio.h>
#include <stdlib.h>

static int isin(unsigned int phase) {
    /* Bhaskara I sine on a 2^32 turn, Q15. */
    long long h = 32768, x = (phase >> 16) & 32767, num = 4 * x * (h - x);
    int v = (int)((num * 4 * 32767) / (5 * h * h - num));
    return (phase & 0x80000000u) ? -v : v;
}

static unsigned int lcg(unsigned int s) { return s * 1664525u + 1013904223u; }

/* Deterministic test signal; segments of seg_len samples cycle through six
   patterns. Channel 1 follows channel 0 with an independent component. */
static short sample(unsigned int n, int ch, unsigned int seg_len) {
    unsigned int seg = (n / seg_len) % 6, k = n % seg_len;
    unsigned int noise = lcg(lcg(n * 2 + ch) ^ 0x9e3779b9u);
    int nz = (int)((noise >> 16) & 0xffff) - 32768;
    long long v = 0;
    switch (seg) {
    case 0: /* harmonic, 150 Hz */
        for (int h = 1; h <= 4; h++)
            v += isin(n * 13421773u * (unsigned int)h) * (8000 / h) / 32768;
        v += nz / 256;
        break;
    case 1: /* decaying noise clicks every 1200 samples */
        v = (long long)nz * 24000 / 32768 >> ((k % 1200) / 60);
        break;
    case 2: /* silence */
        v = 0;
        break;
    case 3: /* pure 1 kHz tone */
        v = isin(n * 89478485u) * 20000LL / 32768;
        break;
    case 4: /* noise */
        v = (long long)nz * 9000 / 32768;
        break;
    default: /* 60 Hz tone with a rising chirp */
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
    int rate, channels, stream_channels, frame_size, frames;
    int bitrate, vbr, cvbr, complexity, bytes;
    int start, end, loss, lsb_depth, prediction, disable_inv;
} Case;

static const Case cases[] = {
    /* rate ch sch frame frames bitrate vbr cvbr cx bytes start end loss lsb pred inv */
    {48000, 1, 1, 960, 30, 64000, 0, 0, 10, 1275, 0, 21, 0, 24, 2, 0},
    {48000, 2, 2, 960, 30, 128000, 1, 1, 10, 1275, 0, 21, 0, 24, 2, 0},
    {48000, 2, 2, 480, 40, 96000, 1, 0, 9, 1275, 0, 21, 0, 24, 2, 0},
    {48000, 1, 1, 240, 60, 32000, 0, 0, 5, 1275, 0, 17, 0, 16, 2, 0},
    {48000, 2, 2, 120, 120, 128000, 0, 0, 10, 1275, 0, 21, 0, 24, 2, 1},
    {48000, 2, 1, 960, 30, 48000, 1, 1, 10, 1275, 0, 21, 0, 24, 2, 0},
    {16000, 1, 1, 320, 30, 24000, 1, 1, 8, 1275, 0, 21, 0, 24, 2, 0},
    {48000, 2, 2, 960, 30, -1, 0, 0, 7, 200, 0, 19, 0, 24, 2, 0},
    {48000, 1, 1, 480, 40, 40000, 1, 1, 3, 1275, 0, 21, 15, 24, 1, 0},
    {48000, 2, 2, 960, 30, 24000, 0, 0, 1, 1275, 0, 21, 0, 24, 0, 0},
    {24000, 2, 2, 480, 30, 64000, 1, 0, 4, 1275, 0, 21, 0, 24, 2, 0},
    {48000, 1, 1, 960, 30, 160000, 1, 1, 2, 1275, 0, 21, 0, 24, 2, 0},
    {48000, 1, 1, 960, 30, 12000, 1, 1, 10, 1275, 17, 21, 0, 24, 2, 0},
    {48000, 2, 2, 960, 30, 20000, 1, 1, 10, 1275, 17, 21, 0, 24, 2, 0},
    {48000, 2, 2, 480, 40, 18000, 1, 0, 6, 1275, 17, 19, 0, 24, 2, 0},
    {48000, 1, 1, 480, 40, -1, 0, 0, 10, 60, 17, 21, 0, 24, 2, 0},
    {48000, 1, 1, 960, 30, 5000, 1, 1, 10, 1275, 17, 21, 0, 24, 2, 0},
    {48000, 2, 2, 960, 30, 48000, 0, 0, 0, 1275, 0, 21, 0, 24, 2, 0},
};

int main(void) {
    for (unsigned int ci = 0; ci < sizeof cases / sizeof cases[0]; ci++) {
        const Case *c = &cases[ci];
        CELTEncoder *st = malloc(celt_encoder_get_size(c->channels));
        if (celt_encoder_init(st, c->rate, c->channels, 0)) return 1;
        celt_encoder_ctl(st, CELT_SET_SIGNALLING(0));
        celt_encoder_ctl(st, CELT_SET_CHANNELS(c->stream_channels));
        celt_encoder_ctl(st, OPUS_SET_COMPLEXITY(c->complexity));
        celt_encoder_ctl(st, OPUS_SET_VBR(c->vbr));
        celt_encoder_ctl(st, OPUS_SET_VBR_CONSTRAINT(c->cvbr));
        celt_encoder_ctl(st, OPUS_SET_BITRATE(c->bitrate));
        celt_encoder_ctl(st, CELT_SET_START_BAND(c->start));
        celt_encoder_ctl(st, CELT_SET_END_BAND(c->end));
        celt_encoder_ctl(st, OPUS_SET_PACKET_LOSS_PERC(c->loss));
        celt_encoder_ctl(st, OPUS_SET_LSB_DEPTH(c->lsb_depth));
        celt_encoder_ctl(st, CELT_SET_PREDICTION(c->prediction));
        celt_encoder_ctl(st, OPUS_SET_PHASE_INVERSION_DISABLED(c->disable_inv));
        unsigned int seg_len = 5 * c->frame_size * (48000 / c->rate);
        for (int f = 0; f < c->frames; f++) {
            short pcm[2 * 960];
            unsigned char buf[1275];
            int ret;
            for (int i = 0; i < c->frame_size; i++)
                for (int ch = 0; ch < c->channels; ch++)
                    pcm[i * c->channels + ch] = sample((unsigned int)(f * c->frame_size + i), ch, seg_len);
            if (c->start) {
                ec_enc enc;
                SILKInfo info;
                ec_enc_init(&enc, buf, c->bytes);
                ec_enc_bit_logp(&enc, f & 1, 1);
                ec_enc_uint(&enc, (unsigned int)(f % 7), 7);
                ec_enc_bits(&enc, (unsigned int)(0x2a5 ^ f), 10);
                ec_enc_icdf(&enc, f % 3, (const unsigned char[]){200, 90, 0}, 8);
                info.signalType = f % 3;
                info.offset = (f & 2) ? 80 : 120;
                celt_encoder_ctl(st, CELT_SET_SILK_INFO(&info));
                ret = celt_encode_with_ec(st, pcm, c->frame_size, NULL, c->bytes, &enc);
            } else {
                ret = celt_encode_with_ec(st, pcm, c->frame_size, buf, c->bytes, NULL);
            }
            if (ret < 0) return 2;
            opus_uint32 rng;
            celt_encoder_ctl(st, OPUS_GET_FINAL_RANGE(&rng));
            putchar(ret & 255);
            putchar(ret >> 8);
            fwrite(buf, 1, ret, stdout);
            for (int b = 0; b < 4; b++) putchar((rng >> (8 * b)) & 255);
        }
        free(st);
    }
    return 0;
}
