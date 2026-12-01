/* Pinned C silk_Encode prefill oracle: hybrid-style SILK at 48 kHz API,
   16 kHz internal, complexity 10, capped VBR. Per case: silk_InitEncoder,
   one 10 ms prefill (prefillFlag 1), then 6 packets; each packet is written
   as a LE u16 length and its bytes. Input: a 300/430 Hz stereo tone pair
   with LCG noise; the prefill frame is the 10 ms before the first packet. */
#include "config.h"
#include "API.h"
#include "entenc.h"
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
static opus_int16 sample(unsigned int n, int channel) {
    unsigned int v = (n * 2 + channel) * 1664525u + 1013904223u;
    double t = n / 48000.0, f = channel ? 430.0 : 300.0;
    return (opus_int16)(9000.0 * sin(6.283185307179586 * f * t) + (int)((v >> 16) & 1023) - 512);
}
int main(void) {
    const int channels[3] = {2, 2, 1}, ms[3] = {10, 20, 10};
    const int bit_rate[3] = {42800, 43000, 37700};
    const int max_bits[3] = {479, 963, 441};
    for (int c = 0; c < 3; c++) {
        opus_int32 size;
        silk_EncControlStruct control;
        if (silk_Get_Encoder_Size(&size)) return 1;
        void *state = malloc(size);
        if (silk_InitEncoder(state, 0, &control)) return 2;
        control.nChannelsAPI = channels[c];
        control.nChannelsInternal = channels[c];
        control.API_sampleRate = 48000;
        control.maxInternalSampleRate = 16000;
        control.minInternalSampleRate = 16000;
        control.desiredInternalSampleRate = 16000;
        control.payloadSize_ms = ms[c];
        control.bitRate = bit_rate[c];
        control.packetLossPercentage = 0;
        control.complexity = 10;
        control.useInBandFEC = 0;
        control.useDRED = 0;
        control.LBRR_coded = 0;
        control.useDTX = 0;
        control.useCBR = 0;
        control.maxBits = max_bits[c];
        control.toMono = 0;
        control.opusCanSwitch = 0;
        control.reducedDependency = 0;
        unsigned int position = 0;
        for (int packet = -1; packet < 6; packet++) {
            int n = packet < 0 ? 480 : 48 * ms[c];
            opus_int16 input[1920];
            for (int k = 0; k < n; k++, position++)
                for (int ch = 0; ch < channels[c]; ch++)
                    input[k * channels[c] + ch] = sample(position, ch);
            unsigned char buffer[1275];
            ec_enc enc;
            ec_enc_init(&enc, buffer, sizeof buffer);
            opus_int32 bytes = sizeof buffer;
            if (silk_Encode(state, &control, input, n, &enc, &bytes, packet < 0, 1)) return 3;
            if (packet < 0) continue;
            int length = (ec_tell(&enc) + 7) >> 3;
            ec_enc_done(&enc);
            putchar(length & 255);
            putchar(length >> 8);
            fwrite(buffer, 1, length, stdout);
        }
        free(state);
    }
    return 0;
}
