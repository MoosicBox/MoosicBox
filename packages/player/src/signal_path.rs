//! Tip-to-tail audio [`SignalPath`] assembly from a live [`PlaybackSession`].

use moosicbox_audio_pipeline::models::{
    Codec, Format, NodeDescriptor, NodeKind, NodeSnapshot, PipelineDescription, PipelineSnapshot,
    SampleFormat, SignalPath, SignalQuality, SignalStage, SignalStageKind, StreamSpec,
};
use moosicbox_media_models::{MediaItem, Playable as _};
use moosicbox_music_api::models::StreamFormat;
use moosicbox_music_models::{AudioFormat, TrackApiSource};
use moosicbox_stream_utils::http_range_source::HttpSourceTelemetry;
use moosicbox_video_models::VideoSource;

use crate::{Playback, session::PlaybackSession};

/// Builds a complete tip-to-tail [`SignalPath`] for the active playback state and
/// optional running [`PlaybackSession`].
#[must_use]
pub fn build_signal_path(
    playback: Option<&Playback>,
    session: Option<&PlaybackSession>,
    http_telemetry: Option<&HttpSourceTelemetry>,
    playback_target: impl Into<String>,
) -> SignalPath {
    let playback_target = playback_target.into();
    let Some(playback) = playback else {
        return SignalPath {
            live: false,
            quality: SignalQuality::Idle,
            playback_target,
            track_summary: None,
            format_summary: None,
            stages: Vec::new(),
        };
    };

    let current_track = playback.current_item();
    let live = playback.playing && session.is_some_and(|s| !s.is_paused() && !s.is_failed());
    let track_summary = current_track.map(|item| {
        item.subtitle().map_or_else(
            || item.title().to_string(),
            |subtitle| format!("{} — {subtitle}", item.title()),
        )
    });

    let outer = session.map(|s| (s.handle().describe(), s.handle().snapshot()));
    let inner = session.and_then(|s| s.sequencer().active_feed_detail());
    let probed = inner.as_ref().map(|(desc, _)| probed_source_info(desc));
    let output_spec = outer.as_ref().and_then(|(desc, _)| output_sink_spec(desc));

    let mut stages = Vec::new();
    let mut is_lossy = false;
    let mut is_enhanced = false;

    // 1. Origin stage (from track metadata + server provenance + live probed stream format).
    if let Some(track) = current_track {
        let (origin_stage, origin_lossy) =
            build_origin_stage(track, http_telemetry, probed.as_ref());
        is_lossy |= origin_lossy;
        stages.push(origin_stage);
    }

    // 2. Server-side processing stage (when streamed over HTTP from MoosicBox Server).
    if let Some(telemetry) = http_telemetry
        && !telemetry.headers.is_empty()
        && let Some((server_stage, server_lossy)) = build_server_stage(telemetry)
    {
        is_lossy |= server_lossy;
        stages.push(server_stage);
    }

    // 3. Inner TrackFeed pipeline (Transport -> Demux -> Decode -> optional in-process transcode).
    if let Some((desc, snap)) = &inner {
        append_pipeline_stages(
            desc,
            snap,
            http_telemetry,
            probed.as_ref(),
            output_spec.as_ref(),
            &mut stages,
            &mut is_lossy,
            &mut is_enhanced,
        );
    }

    // 4. Outer PlaybackSession pipeline (Sequencer -> auto converters -> DeviceSink(s)).
    if let Some((desc, snap)) = &outer {
        append_pipeline_stages(
            desc,
            snap,
            None,
            probed.as_ref(),
            output_spec.as_ref(),
            &mut stages,
            &mut is_lossy,
            &mut is_enhanced,
        );
    }

    // 5. Session volume/gain stage (applied inside SinkClock during device callback).
    if let Some(session) = session {
        let (stage, attenuated) = build_volume_stage(session.volume());
        is_enhanced |= attenuated;
        stages.push(stage);
    }

    // Dynamically inserted nodes (such as `auto_convert`) receive higher NodeIds than
    // the sink created at startup; keep Output sink stages strictly at the tail.
    stages.sort_by_key(|stage| matches!(stage.kind, SignalStageKind::Output));

    let quality = if !live {
        SignalQuality::Idle
    } else if is_lossy {
        SignalQuality::HighQuality
    } else if is_enhanced {
        SignalQuality::Enhanced
    } else {
        SignalQuality::Lossless
    };

    let format_summary = build_format_summary(
        current_track,
        http_telemetry,
        probed.as_ref(),
        output_spec.as_ref(),
    );

    SignalPath {
        live,
        quality,
        playback_target,
        track_summary,
        format_summary,
        stages,
    }
}

struct ProbedSource {
    codec: Option<Codec>,
    spec: Option<StreamSpec>,
}

struct OutputSinkInfo {
    sample_rate: u32,
    channels: u16,
    device_format: Option<String>,
}

fn probed_source_info(desc: &PipelineDescription) -> ProbedSource {
    let mut codec = None;
    let mut spec = None;
    for edge in &desc.edges {
        match &edge.format {
            Some(Format::Packets(pkt)) => {
                codec.get_or_insert(pkt.codec);
                spec.get_or_insert(pkt.spec);
            }
            Some(Format::Pcm(pcm)) => {
                spec.get_or_insert(*pcm);
            }
            _ => {}
        }
    }
    ProbedSource { codec, spec }
}

fn output_sink_spec(desc: &PipelineDescription) -> Option<OutputSinkInfo> {
    let (sink_id, node) = desc.nodes.iter().find(|(_, n)| n.kind == NodeKind::Sink)?;
    let in_pcm = desc
        .edges
        .iter()
        .find(|e| e.to == *sink_id)
        .and_then(|e| e.format.as_ref())
        .and_then(pcm_spec);
    let sample_rate = in_pcm
        .map(|s| s.sample_rate)
        .or_else(|| node.config.get("rate").and_then(|r| r.parse::<u32>().ok()))?;
    let channels = in_pcm
        .map(|s| s.channels.count())
        .or_else(|| {
            node.config
                .get("channels")
                .and_then(|c| c.parse::<u16>().ok())
        })
        .unwrap_or(2);
    let device_format = node.config.get("device_format").cloned();
    Some(OutputSinkInfo {
        sample_rate,
        channels,
        device_format,
    })
}

/// What an item's catalog says about its audio, when it says (a video's format is its
/// source's to pick).
#[derive(Default)]
struct CatalogAudio {
    format: Option<AudioFormat>,
    sample_rate: Option<u32>,
    bit_depth: Option<u8>,
    channels: Option<u8>,
}

impl CatalogAudio {
    fn of(item: Option<&MediaItem>) -> Self {
        let Some(format) = item.and_then(MediaItem::stream_format) else {
            return Self::default();
        };
        let audio = format.audio;
        Self {
            format: StreamFormat::as_audio_format(&format),
            sample_rate: audio.and_then(|audio| audio.sample_rate),
            bit_depth: audio.and_then(|audio| audio.bit_depth),
            channels: audio.and_then(|audio| audio.channels),
        }
    }
}

fn build_format_summary(
    track: Option<&MediaItem>,
    http_telemetry: Option<&HttpSourceTelemetry>,
    probed: Option<&ProbedSource>,
    output: Option<&OutputSinkInfo>,
) -> Option<String> {
    let catalog = CatalogAudio::of(track);
    let codec_label = resolve_codec_label(track, http_telemetry, probed);
    let lossy = probed.and_then(|p| p.codec).is_some_and(codec_is_lossy)
        || codec_label.as_deref().is_some_and(format_str_is_lossy)
        || catalog.format.is_some_and(audio_format_is_lossy);
    let src_rate = catalog
        .sample_rate
        .or_else(|| probed.and_then(|p| p.spec.map(|s| s.sample_rate)));
    let src_depth = if lossy {
        None
    } else {
        catalog.bit_depth.map(|d| format!("{d}-bit")).or_else(|| {
            probed.and_then(|p| {
                p.spec
                    .map(|s| format_sample_format(s.source_format).to_string())
            })
        })
    };
    let src_ch = catalog
        .channels
        .map(u16::from)
        .or_else(|| probed.and_then(|p| p.spec.map(|s| s.channels.count())));

    let mut left = Vec::new();
    if let Some(c) = codec_label {
        left.push(c);
    }
    if let Some(r) = src_rate {
        left.push(format_sample_rate(r));
    }
    if let Some(d) = src_depth {
        left.push(d);
    }
    if let Some(ch) = src_ch {
        left.push(format_channels(ch));
    }
    if left.is_empty() {
        return None;
    }
    let left_str = left.join(" · ");
    if let Some(out) = output
        && (src_rate.is_some_and(|r| r != out.sample_rate)
            || src_ch.is_some_and(|c| c != out.channels))
    {
        let mut right = vec![format_sample_rate(out.sample_rate)];
        if let Some(fmt) = &out.device_format {
            right.push(fmt.clone());
        }
        return Some(format!("{left_str} → {}", right.join(" · ")));
    }
    Some(left_str)
}

fn resolve_codec_label(
    track: Option<&MediaItem>,
    http_telemetry: Option<&HttpSourceTelemetry>,
    probed: Option<&ProbedSource>,
) -> Option<String> {
    if let Some(codec) = probed.and_then(|p| p.codec) {
        return Some(format_codec(codec).to_string());
    }
    if let Some(fmt) = http_telemetry
        .and_then(|t| t.headers.get("x-moosicbox-source-format"))
        .filter(|s| !s.eq_ignore_ascii_case("SOURCE"))
    {
        return Some(fmt.clone());
    }
    CatalogAudio::of(track)
        .format
        .filter(|f| *f != AudioFormat::Source)
        .map(|f| f.to_string())
}

const fn format_codec(codec: Codec) -> &'static str {
    match codec {
        Codec::Flac => "FLAC",
        Codec::Alac => "ALAC",
        Codec::Mp3 => "MP3",
        Codec::Aac => "AAC",
        Codec::Opus => "Opus",
        Codec::Vorbis => "Vorbis",
        Codec::Pcm(_) => "PCM",
        Codec::Ac3 => "Dolby Digital",
        Codec::Eac3 => "Dolby Digital Plus",
        Codec::TrueHd => "Dolby TrueHD",
        Codec::Dts => "DTS",
        Codec::DvdLpcm | Codec::BlurayLpcm => "LPCM",
        Codec::Other => "Audio",
    }
}

fn build_volume_stage(volume: f64) -> (SignalStage, bool) {
    let unity = (volume - 1.0).abs() < 1e-3;
    let pct = (volume * 100.0).round();
    let db = if volume <= 0.0 {
        "-∞ dB".to_string()
    } else {
        format!("{:+.1} dB", 20.0 * volume.log10())
    };
    let mut stage = SignalStage::new(
        SignalStageKind::Dsp,
        "Volume Attenuation",
        if unity {
            "100% (0.0 dB · Unity)".to_string()
        } else {
            format!("{pct:.0}% ({db})")
        },
    )
    .with_summary(!unity)
    .with_detail("Gain", db)
    .with_detail("Level", format!("{pct:.0}%"));
    if unity {
        stage = stage.with_badge("UNITY");
    }
    (stage, !unity)
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn build_origin_stage(
    track: &MediaItem,
    http_telemetry: Option<&HttpSourceTelemetry>,
    probed: Option<&ProbedSource>,
) -> (SignalStage, bool) {
    // Where the bytes are from: the source a library item was added from, else its own
    let bytes_source = match track {
        MediaItem::Track(track) => match &track.track_source {
            TrackApiSource::Api(source) => Some(source),
            TrackApiSource::Local => None,
        },
        MediaItem::Video(video) => match &video.source {
            VideoSource::Api(source) => Some(source),
            VideoSource::Local => None,
        },
    };
    let origin_name = bytes_source.map_or_else(
        || {
            http_telemetry
                .and_then(|t| t.headers.get("x-moosicbox-source-origin"))
                .filter(|s| !s.eq_ignore_ascii_case("Library"))
                .cloned()
                .unwrap_or_else(|| track.media_ref().api_source().to_string())
        },
        ToString::to_string,
    );
    let catalog = CatalogAudio::of(Some(track));

    let fmt_str = resolve_codec_label(Some(track), http_telemetry, probed)
        .unwrap_or_else(|| "Source".to_string());

    let lossy = probed.and_then(|p| p.codec).is_some_and(codec_is_lossy)
        || format_str_is_lossy(&fmt_str)
        || catalog.format.is_some_and(audio_format_is_lossy);

    let sample_rate = catalog
        .sample_rate
        .or_else(|| probed.and_then(|p| p.spec.map(|s| s.sample_rate)));
    let bit_depth = if lossy {
        None
    } else {
        catalog.bit_depth.map(|d| format!("{d}-bit")).or_else(|| {
            probed.and_then(|p| {
                p.spec
                    .map(|s| format_sample_format(s.source_format).to_string())
            })
        })
    };
    let channels = catalog
        .channels
        .map(u16::from)
        .or_else(|| probed.and_then(|p| p.spec.map(|s| s.channels.count())));
    let duration = track.duration();

    let mut parts = vec![fmt_str];
    if let Some(rate) = sample_rate {
        parts.push(format_sample_rate(rate));
    }
    if let Some(depth) = &bit_depth {
        parts.push(depth.clone());
    }
    if let Some(ch) = channels {
        parts.push(format_channels(ch));
    }
    let bitrate_kbps = http_telemetry
        .and_then(|t| t.total_bytes)
        .filter(|&bytes| bytes > 0 && duration > 1.0)
        .map(|bytes| ((bytes as f64 * 8.0) / (duration * 1000.0)).round() as u64);
    if let Some(kbps) = bitrate_kbps
        && kbps > 0
    {
        parts.push(format!("~{kbps} kbps"));
    }

    let badge = if lossy { "LOSSY" } else { "LOSSLESS" };

    let mut stage = SignalStage::new(
        SignalStageKind::Origin,
        format!("{origin_name} Source"),
        parts.join(" · "),
    )
    .with_badge(badge);
    stage = match track {
        MediaItem::Track(track) => stage
            .with_detail("Track", track.title.clone())
            .with_detail("Artist", track.artist.clone())
            .with_detail("Album", track.album.clone()),
        MediaItem::Video(video) => {
            let stage = stage.with_detail("Video", video.title.clone());
            match &video.channel {
                Some(channel) => stage.with_detail("Channel", channel.name.clone()),
                None => stage,
            }
        }
    };
    if let Some(rate) = sample_rate {
        stage = stage.with_detail("Sample Rate", format!("{rate} Hz"));
    }
    if let Some(depth) = bit_depth {
        stage = stage.with_detail("Bit Depth", depth);
    }
    if let Some(kbps) = bitrate_kbps {
        stage = stage.with_detail("Avg Bitrate", format!("~{kbps} kbps"));
    }
    if let Some(file) = crate::session::local_file(track) {
        stage = stage.with_detail("File", file.to_string());
    }
    (stage, lossy)
}

fn build_server_stage(telemetry: &HttpSourceTelemetry) -> Option<(SignalStage, bool)> {
    let tier = telemetry.headers.get("x-moosicbox-transcode-tier")?;
    let source_fmt = telemetry
        .headers
        .get("x-moosicbox-source-format")
        .map_or("Source", String::as_str);
    let served_fmt = telemetry
        .headers
        .get("x-moosicbox-served-format")
        .map_or(source_fmt, String::as_str);

    let passthrough = tier == "passthrough";
    let lossy = !passthrough && format_str_is_lossy(served_fmt);
    let subtitle = if passthrough {
        format!("Bit-exact passthrough ({served_fmt})")
    } else {
        format!("Transcoded {source_fmt} → {served_fmt} ({tier})")
    };
    let badge = if passthrough {
        "PASSTHROUGH"
    } else {
        "TRANSCODED"
    };
    let mut stage = SignalStage::new(SignalStageKind::Server, "MoosicBox Server", subtitle)
        .with_badge(badge)
        .with_summary(!passthrough)
        .with_detail("Tier", tier.clone())
        .with_detail("Source Format", source_fmt.to_string())
        .with_detail("Served Format", served_fmt.to_string());
    if let Some(ct) = telemetry.headers.get("content-type") {
        stage = stage.with_detail("Content-Type", ct.clone());
    }
    Some((stage, lossy))
}

#[allow(clippy::too_many_arguments)]
fn append_pipeline_stages(
    desc: &PipelineDescription,
    snap: &PipelineSnapshot,
    http_telemetry: Option<&HttpSourceTelemetry>,
    probed: Option<&ProbedSource>,
    output_spec: Option<&OutputSinkInfo>,
    stages: &mut Vec<SignalStage>,
    is_lossy: &mut bool,
    is_enhanced: &mut bool,
) {
    for (node_id, node) in &desc.nodes {
        // Skip internal bridge sink connecting TrackFeed to Sequencer.
        if node.name == "pcm_feed_sink" {
            continue;
        }
        let in_format = desc
            .edges
            .iter()
            .find(|e| e.to == *node_id)
            .and_then(|e| e.format.as_ref());
        let out_format = desc
            .edges
            .iter()
            .find(|e| e.from == *node_id)
            .and_then(|e| e.format.as_ref());
        let node_snap = snap.nodes.get(node_id);

        if let Some(stage) = stage_from_node(
            node,
            in_format,
            out_format,
            node_snap,
            snap.clock.as_ref(),
            http_telemetry,
            probed,
            output_spec,
            is_lossy,
            is_enhanced,
        ) {
            stages.push(stage);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stage_from_node(
    node: &NodeDescriptor,
    in_format: Option<&Format>,
    out_format: Option<&Format>,
    snap: Option<&NodeSnapshot>,
    clock: Option<&moosicbox_audio_pipeline::models::SinkClockStats>,
    http_telemetry: Option<&HttpSourceTelemetry>,
    probed: Option<&ProbedSource>,
    output_spec: Option<&OutputSinkInfo>,
    is_lossy: &mut bool,
    is_enhanced: &mut bool,
) -> Option<SignalStage> {
    let mut stage = match node.name.as_str() {
        "http_range_source" => build_http_transport_stage(node, http_telemetry),
        "symphonia_demuxer" | "start_at" => build_demux_stage(node, out_format),
        "symphonia_decoder" => build_decoder_stage(in_format, out_format, is_lossy),
        "sequencer" => SignalStage::new(
            SignalStageKind::Dsp,
            "Track Sequencer",
            out_format
                .and_then(pcm_spec)
                .map_or_else(|| "Gapless handoff".to_string(), format_stream_spec),
        )
        .with_summary(false),
        "auto_convert" => build_auto_convert_stage(
            node,
            in_format,
            out_format,
            probed,
            output_spec,
            is_enhanced,
        )?,
        "resample" => {
            *is_enhanced = true;
            let from = in_format
                .and_then(pcm_spec)
                .map_or_else(|| "?".to_string(), |s| format_sample_rate(s.sample_rate));
            let to = out_format
                .and_then(pcm_spec)
                .map(|s| format_sample_rate(s.sample_rate))
                .or_else(|| {
                    node.config
                        .get("to_rate")
                        .and_then(|r| r.parse::<u32>().ok())
                        .map(format_sample_rate)
                })
                .unwrap_or_else(|| "?".to_string());
            SignalStage::new(
                SignalStageKind::Convert,
                "Sample Rate Converter",
                format!("{from} → {to}"),
            )
            .with_badge("RESAMPLED")
        }
        "channel_map" => {
            *is_enhanced = true;
            let from = in_format
                .and_then(pcm_spec)
                .map_or_else(|| "?".to_string(), |s| format_channels(s.channels.count()));
            let to = out_format
                .and_then(pcm_spec)
                .map_or_else(|| "?".to_string(), |s| format_channels(s.channels.count()));
            SignalStage::new(
                SignalStageKind::Convert,
                "Channel Mapper",
                format!("{from} → {to}"),
            )
            .with_badge("REMIXED")
        }
        "gain" => {
            *is_enhanced = true;
            SignalStage::new(SignalStageKind::Dsp, "Gain", "Linear volume scaling")
        }
        name if node.kind == NodeKind::Sink => build_output_stage(name, node, in_format, clock),
        name if name.contains("encoder") => {
            *is_lossy = true;
            SignalStage::new(
                SignalStageKind::Dsp,
                format!("Encoder ({name})"),
                "In-process transcode",
            )
            .with_badge("TRANSCODED")
        }
        _ => return None,
    };

    for (k, v) in &node.config {
        if k != "url" {
            stage.details.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    if let Some(snap) = snap {
        if snap.stats.frames_out > 0 {
            stage = stage.with_detail("Frames", snap.stats.frames_out.to_string());
        } else if snap.stats.frames_in > 0 {
            stage = stage.with_detail("Frames", snap.stats.frames_in.to_string());
        }
        if snap.stats.bytes_out > 0 {
            stage = stage.with_detail("Bytes", format_bytes(snap.stats.bytes_out));
        }
    }
    Some(stage)
}

fn build_decoder_stage(
    in_format: Option<&Format>,
    out_format: Option<&Format>,
    is_lossy: &mut bool,
) -> SignalStage {
    let codec_prefix = match in_format {
        Some(Format::Packets(pkt)) => {
            if codec_is_lossy(pkt.codec) {
                *is_lossy = true;
            }
            Some(format_codec(pkt.codec))
        }
        _ => None,
    };
    let pcm_desc = out_format
        .and_then(pcm_spec)
        .map_or_else(|| "PCM".to_string(), format_stream_spec);
    let subtitle = codec_prefix.map_or_else(
        || pcm_desc.clone(),
        |codec| format!("{codec} → PCM {pcm_desc}"),
    );
    let mut stage = SignalStage::new(SignalStageKind::Decode, "Symphonia Decoder", subtitle);
    if let Some(Format::Packets(pkt)) = in_format {
        stage = stage.with_detail("Codec", format_codec(pkt.codec).to_string());
        stage = stage.with_detail("Source Rate", format!("{} Hz", pkt.spec.sample_rate));
        stage = stage.with_detail(
            "Source Bit Depth",
            format_sample_format(pkt.spec.source_format).to_string(),
        );
    }
    stage
}

fn build_auto_convert_stage(
    node: &NodeDescriptor,
    in_format: Option<&Format>,
    out_format: Option<&Format>,
    probed: Option<&ProbedSource>,
    output_spec: Option<&OutputSinkInfo>,
    is_enhanced: &mut bool,
) -> Option<SignalStage> {
    let in_spec = in_format.and_then(pcm_spec);
    let out_spec = out_format.and_then(pcm_spec);
    let from_rate = in_spec
        .map(|s| s.sample_rate)
        .or_else(|| probed.and_then(|p| p.spec.map(|s| s.sample_rate)));
    let to_rate = out_spec
        .map(|s| s.sample_rate)
        .or_else(|| output_spec.map(|o| o.sample_rate));
    let from_ch = in_spec
        .map(|s| s.channels.count())
        .or_else(|| probed.and_then(|p| p.spec.map(|s| s.channels.count())));
    let to_ch = out_spec
        .map(|s| s.channels.count())
        .or_else(|| output_spec.map(|o| o.channels));

    let steps = node.config.get("steps").map_or("", String::as_str);
    let resampled = match (from_rate, to_rate) {
        (Some(a), Some(b)) => a != b,
        _ => steps.contains("resample"),
    };
    let remixed = match (from_ch, to_ch) {
        (Some(a), Some(b)) => a != b,
        _ => steps.contains("channel_map"),
    };
    if !resampled && !remixed {
        return None;
    }
    *is_enhanced = true;
    let mut parts = Vec::new();
    if resampled {
        let from = from_rate.map_or_else(|| "?".to_string(), format_sample_rate);
        let to = to_rate.map_or_else(|| "?".to_string(), format_sample_rate);
        parts.push(format!("{from} → {to}"));
    }
    if remixed {
        let from = from_ch.map_or_else(|| "?".to_string(), format_channels);
        let to = to_ch.map_or_else(|| "?".to_string(), format_channels);
        parts.push(format!("{from} → {to}"));
    }
    let (title, badge) = match (resampled, remixed) {
        (true, false) => ("Sample Rate Converter", "RESAMPLED"),
        (false, true) => ("Channel Mapper", "REMIXED"),
        _ => ("Format Converter", "CONVERTED"),
    };
    Some(SignalStage::new(SignalStageKind::Convert, title, parts.join(" · ")).with_badge(badge))
}

fn build_http_transport_stage(
    node: &NodeDescriptor,
    http_telemetry: Option<&HttpSourceTelemetry>,
) -> SignalStage {
    let cached = http_telemetry.map_or(0, |t| t.cached_bytes);
    let total = http_telemetry
        .and_then(|t| t.total_bytes)
        .or_else(|| node.config.get("len").and_then(|v| v.parse::<u64>().ok()));

    let (subtitle, badge) = match (cached, total) {
        (c, Some(t)) if c > 0 && (c as u64) >= t => (
            format!("HTTP Range · {} cached in memory", format_bytes(t)),
            Some("CACHED"),
        ),
        (c, Some(t)) if c > 0 => (
            format!(
                "HTTP Range · {} / {} cached",
                format_bytes(c as u64),
                format_bytes(t)
            ),
            Some("STREAMING"),
        ),
        (c, None) if c > 0 => (
            format!("HTTP Range · {} cached", format_bytes(c as u64)),
            Some("STREAMING"),
        ),
        _ => ("HTTP Range Stream".to_string(), Some("STREAMING")),
    };

    let mut stage = SignalStage::new(SignalStageKind::Transport, "HTTP Transport", subtitle);
    if let Some(badge) = badge {
        stage = stage.with_badge(badge);
    }
    if let Some(url) = node.config.get("url") {
        let host = url
            .split("://")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or(url);
        stage = stage.with_detail("Host", host.to_string());
    }
    if let Some(t) = total {
        stage = stage.with_detail("Size", format_bytes(t));
    }
    stage
}

fn build_demux_stage(node: &NodeDescriptor, out_format: Option<&Format>) -> SignalStage {
    let subtitle = match out_format {
        Some(Format::Packets(pkt)) => {
            format!("{:?} · {}", pkt.codec, format_stream_spec(&pkt.spec))
        }
        _ => "Container demux".to_string(),
    };
    let mut stage =
        SignalStage::new(SignalStageKind::Demux, "Symphonia Demuxer", subtitle).with_summary(false);
    if let Some(path) = node.config.get("path") {
        stage = stage.with_detail("Path", path.clone());
    }
    stage
}

fn build_output_stage(
    name: &str,
    node: &NodeDescriptor,
    in_format: Option<&Format>,
    clock: Option<&moosicbox_audio_pipeline::models::SinkClockStats>,
) -> SignalStage {
    let device = node
        .config
        .get("device")
        .cloned()
        .unwrap_or_else(|| name.to_string());
    let backend = node.config.get("backend").cloned();
    let title = backend
        .as_ref()
        .map_or_else(|| device.clone(), |b| format!("{device} ({b})"));

    let mut parts = Vec::new();
    if let Some(spec) = in_format.and_then(pcm_spec) {
        parts.push(format_sample_rate(spec.sample_rate));
        parts.push(format_channels(spec.channels.count()));
    } else if let Some(rate) = node.config.get("rate").and_then(|r| r.parse::<u32>().ok()) {
        parts.push(format_sample_rate(rate));
        if let Some(ch) = node
            .config
            .get("channels")
            .and_then(|c| c.parse::<u16>().ok())
        {
            parts.push(format_channels(ch));
        }
    }
    if let Some(dev_fmt) = node.config.get("device_format") {
        parts.push(dev_fmt.clone());
    }
    if let Some(buf) = node.config.get("buffer_ms") {
        parts.push(format!("{buf} ms ring"));
    }

    let mut stage =
        SignalStage::new(SignalStageKind::Output, title, parts.join(" · ")).with_badge("OUTPUT");
    if let Some(clock) = clock {
        stage = stage.with_detail("Underruns", clock.underruns.to_string());
        stage = stage.with_detail("Latency Frames", clock.latency_frames.to_string());
    }
    stage
}

const fn pcm_spec(format: &Format) -> Option<&StreamSpec> {
    match format {
        Format::Pcm(spec) => Some(spec),
        _ => None,
    }
}

fn format_stream_spec(spec: &StreamSpec) -> String {
    format!(
        "{} · {} · {}",
        format_sample_rate(spec.sample_rate),
        format_sample_format(spec.source_format),
        format_channels(spec.channels.count()),
    )
}

fn format_sample_rate(rate: u32) -> String {
    if rate.is_multiple_of(1000) {
        format!("{} kHz", rate / 1000)
    } else {
        format!("{:.1} kHz", f64::from(rate) / 1000.0)
    }
}

const fn format_sample_format(format: SampleFormat) -> &'static str {
    match format {
        SampleFormat::U8 => "8-bit",
        SampleFormat::S16 => "16-bit",
        SampleFormat::S24 => "24-bit",
        SampleFormat::S32 => "32-bit",
        SampleFormat::F32 => "32-bit float",
        SampleFormat::F64 => "64-bit float",
    }
}

fn format_channels(count: u16) -> String {
    match count {
        1 => "Mono".to_string(),
        2 => "Stereo".to_string(),
        6 => "5.1".to_string(),
        8 => "7.1".to_string(),
        n => format!("{n} ch"),
    }
}

#[allow(clippy::cast_precision_loss)]
fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

const fn codec_is_lossy(codec: Codec) -> bool {
    matches!(
        codec,
        Codec::Mp3
            | Codec::Aac
            | Codec::Opus
            | Codec::Vorbis
            | Codec::Ac3
            | Codec::Eac3
            | Codec::Dts
    )
}

const fn audio_format_is_lossy(format: AudioFormat) -> bool {
    #[allow(unreachable_patterns)]
    match format {
        #[cfg(feature = "format-mp3")]
        AudioFormat::Mp3 => true,
        #[cfg(feature = "format-aac")]
        AudioFormat::Aac => true,
        #[cfg(feature = "format-opus")]
        AudioFormat::Opus => true,
        _ => false,
    }
}

fn format_str_is_lossy(s: &str) -> bool {
    matches!(
        s.to_ascii_uppercase().as_str(),
        "MP3" | "AAC" | "OPUS" | "OGG" | "VORBIS" | "LOW" | "HIGH"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_when_no_playback() {
        let path = build_signal_path(None, None, None, "This device (Bundled)");
        assert!(!path.live);
        assert_eq!(path.quality, SignalQuality::Idle);
        assert_eq!(path.playback_target, "This device (Bundled)");
        assert_eq!(path.stages.len(), 0);
    }

    #[test]
    fn server_passthrough_vs_transcode_stage() {
        let mut telemetry = HttpSourceTelemetry::default();
        telemetry
            .headers
            .insert("x-moosicbox-transcode-tier".into(), "passthrough".into());
        telemetry
            .headers
            .insert("x-moosicbox-source-format".into(), "FLAC".into());
        telemetry
            .headers
            .insert("x-moosicbox-served-format".into(), "FLAC".into());

        let (stage, lossy) = build_server_stage(&telemetry).expect("server stage");
        assert!(!lossy);
        assert!(!stage.summary);
        assert_eq!(stage.badge.as_deref(), Some("PASSTHROUGH"));

        telemetry
            .headers
            .insert("x-moosicbox-transcode-tier".into(), "time-seek".into());
        telemetry
            .headers
            .insert("x-moosicbox-served-format".into(), "OPUS".into());
        let (stage, lossy) = build_server_stage(&telemetry).expect("transcoded stage");
        assert!(lossy);
        assert!(stage.summary);
        assert_eq!(stage.badge.as_deref(), Some("TRANSCODED"));
    }
}
