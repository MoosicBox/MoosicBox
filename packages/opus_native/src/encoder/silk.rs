//! Qualification of explicit SILK, which the Opus layer port ([`super::fix`])
//! codes: libopus's `opus_encode` with the mode forced to SILK and capped at
//! wideband, over the libopus SILK core ([`super::silk_fix`]), with the
//! approved stereo departures.
#[cfg(test)]
#[path = "silk_completion.rs"]
mod completion;
#[cfg(test)]
#[path = "silk_public.rs"]
mod public;
#[cfg(test)]
#[path = "silk_qualification.rs"]
mod qualification;
