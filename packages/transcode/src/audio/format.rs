//! What a Matroska audio track holds, in the audio pipeline's words.

use moosicbox_audio_pipeline::{
    CodecPrivate, FormatInfo,
    models::{
        AudioCodecConfig, ChannelLayout, Codec, Format, PacketFormat, SampleFormat, StreamSpec,
    },
};
use moosicbox_matroska::Track;

use super::RATE;

/// The format of `track`'s packets, with what decoders of its codec are to be told.
pub fn format_of(track: &Track) -> FormatInfo {
    let audio = track.audio.as_ref();
    let bits = audio.and_then(|x| x.bit_depth);
    let codec = codec_of(&track.codec_id, bits);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // saturates
    let sample_rate = audio
        .map(|x| x.output_sample_rate.unwrap_or(x.sample_rate).round() as u32)
        .filter(|x| *x > 0)
        .unwrap_or(RATE);
    let channels = audio.and_then(|x| u16::try_from(x.channels).ok());
    let source_format = match (codec, bits) {
        (Codec::Pcm(format), _) => format,
        (_, Some(16)) => SampleFormat::S16,
        (_, Some(20 | 24)) => SampleFormat::S24,
        _ => SampleFormat::F32,
    };
    let format = FormatInfo::new(Format::Packets(PacketFormat {
        codec,
        spec: StreamSpec::new(
            sample_rate,
            // The decoder knows better where the speakers are.
            ChannelLayout::from_count(channels.unwrap_or(2)),
            source_format,
        ),
        frames_per_packet: None,
    }));
    let bytes = track.codec_private.clone();
    let private = match codec {
        Codec::Opus => bytes.map(|x| CodecPrivate::new(AudioCodecConfig::OpusHead(x.to_vec()))),
        Codec::Aac => {
            bytes.map(|x| CodecPrivate::new(AudioCodecConfig::AudioSpecificConfig(x.to_vec())))
        }
        Codec::Other => Some(CodecPrivate::new(track.clone())),
        _ => bytes.map(CodecPrivate::new),
    };
    match private {
        Some(private) => format.with_private(private),
        None => format,
    }
}

fn codec_of(id: &str, bits: Option<u32>) -> Codec {
    match (id, bits) {
        ("A_PCM/INT/LIT", Some(8)) => Codec::Pcm(SampleFormat::U8),
        ("A_PCM/INT/LIT", Some(16)) => Codec::Pcm(SampleFormat::S16),
        ("A_PCM/INT/LIT", Some(24)) => Codec::Pcm(SampleFormat::S24),
        ("A_PCM/INT/LIT", Some(32)) => Codec::Pcm(SampleFormat::S32),
        ("A_PCM/FLOAT/IEEE", Some(32)) => Codec::Pcm(SampleFormat::F32),
        ("A_PCM/FLOAT/IEEE", Some(64)) => Codec::Pcm(SampleFormat::F64),
        ("A_FLAC", _) => Codec::Flac,
        ("A_MPEG/L3", _) => Codec::Mp3,
        ("A_OPUS", _) => Codec::Opus,
        ("A_VORBIS", _) => Codec::Vorbis,
        ("A_ALAC", _) => Codec::Alac,
        ("A_AC3", _) => Codec::Ac3,
        ("A_EAC3", _) => Codec::Eac3,
        ("A_TRUEHD", _) => Codec::TrueHd,
        // Old files name the profile, as in A_AAC/MPEG4/LC, and the bitstream, as in
        // A_AC3/BSID9.
        _ if id.starts_with("A_AAC") => Codec::Aac,
        _ if id.starts_with("A_AC3/") => Codec::Ac3,
        // A_DTS, and the DTS-HD names A_DTS/EXPRESS and A_DTS/LOSSLESS
        _ if id == "A_DTS" || id.starts_with("A_DTS/") => Codec::Dts,
        _ => Codec::Other,
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn codecs_go_by_their_matroska_names() {
        for (id, bits, codec) in [
            ("A_AC3", None, Codec::Ac3),
            ("A_AC3/BSID9", None, Codec::Ac3),
            ("A_EAC3", None, Codec::Eac3),
            ("A_DTS", None, Codec::Dts),
            ("A_DTS/LOSSLESS", None, Codec::Dts),
            ("A_DTSX", None, Codec::Other),
            ("A_AAC/MPEG4/LC", None, Codec::Aac),
            ("A_PCM/INT/LIT", Some(24), Codec::Pcm(SampleFormat::S24)),
            ("A_PCM/INT/LIT", Some(20), Codec::Other),
            ("A_PCM/INT/BIG", Some(16), Codec::Other),
            ("A_TRUEHD", Some(24), Codec::TrueHd),
        ] {
            assert_eq!(codec_of(id, bits), codec, "{id}");
        }
    }
}
