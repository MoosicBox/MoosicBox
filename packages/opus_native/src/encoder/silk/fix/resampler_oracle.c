/* Pinned C SILK encoder resampler oracle: every encoder rate pair, persistent
   calls of 20, 20, 20, 10, 10 and 10 ms of full-scale LCG noise; LE i16. */
#include "config.h"
#include "resampler_private.h"
#include <stdio.h>
int main(void) {
    const int in_rates[5]={8000,12000,16000,24000,48000}, out_rates[3]={8000,12000,16000};
    const int ms[6]={20,20,20,10,10,10};
    for(int i=0;i<5;i++) for(int o=0;o<3;o++) {
        silk_resampler_state_struct state;
        unsigned int position=0;
        if(silk_resampler_init(&state,in_rates[i],out_rates[o],1)) return 1;
        for(int call=0;call<6;call++) {
            opus_int16 input[960],output[320];
            int n=in_rates[i]/1000*ms[call];
            for(int k=0;k<n;k++,position++) {
                unsigned int v=position*1664525u+1013904223u;
                input[k]=(opus_int16)((int)(v>>16)-32768);
            }
            if(silk_resampler(&state,output,input,n)) return 2;
            for(int k=0;k<out_rates[o]/1000*ms[call];k++) {
                unsigned short v=(unsigned short)output[k];
                putchar(v&255);putchar(v>>8);
            }
        }
    }
    return 0;
}
