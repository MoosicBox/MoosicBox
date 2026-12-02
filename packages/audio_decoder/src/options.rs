//! Decoder options and construction.
use crate::DecodeError;
use symphonia::core::{
    codecs::{
        CodecParameters,
        audio::{AudioDecoder, AudioDecoderOptions},
        registry::CodecRegistry,
    },
    formats::Track,
};

/// Decoder options: symphonia's gapless trimming and verification.
#[derive(Clone, Copy, Debug, Default)]
pub struct DecodeOptions {
    /// Symphonia gapless and verification behavior.
    pub decoder: AudioDecoderOptions,
}

/// The decoder for `track`: the native Opus decoder for Opus, symphonia's otherwise.
pub fn make_decoder(
    track: &Track,
    options: DecodeOptions,
) -> Result<Box<dyn AudioDecoder>, DecodeError> {
    let params = track
        .codec_params
        .as_ref()
        .and_then(CodecParameters::audio)
        .ok_or(DecodeError::InvalidSource)?;
    #[cfg(feature = "opus")]
    if params.codec == symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS {
        return Ok(Box::new(moosicbox_opus::OpusDecoder::try_new(
            params,
            &options.decoder,
        )?));
    }
    let mut registry = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut registry);
    Ok(registry.make_audio_decoder(params, &options.decoder)?)
}
