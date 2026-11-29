#![cfg(all(
    feature = "files",
    feature = "encoder-aac",
    feature = "encoder-flac",
    feature = "encoder-mp3",
    feature = "encoder-opus"
))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
//! Characterization of the transcode path (spec/audio-pipeline Phase 0.2; since Phase 7 the
//! audio pipeline, whose fixes of K5 and K25 changed the golden lines).
//!
//! Transcodes a 2.0 s 44.1 kHz stereo WAV fixture to every enabled output format through
//! `get_audio_bytes`, then decodes the result and records what came out (rate,
//! channels, decoded frames, number of `fLaC` stream markers) in
//! `tests/transcode_characterization.golden`. Known defects show up here on purpose
//! (K5: concatenated FLAC streams; K6: forced 44.1 kHz stereo); the new pipeline is
//! expected to change those lines when it fixes them.
//!
//! Regenerate (only when fixtures, encoders, or symphonia change):
//!
//! ```sh
//! UPDATE_GOLDEN=1 cargo test -p moosicbox_files --all-features --test transcode_characterization
//! ```

use std::{
    collections::BTreeMap,
    io::Cursor,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use futures::StreamExt;
use moosicbox_audio_decoder::{
    AudioDecode, AudioDecodeError, AudioDecodeHandler, DecodeOptions,
    decode_media_source_with_options,
};
use moosicbox_files::files::track::get_audio_bytes;
use moosicbox_music_api::models::TrackSource;
use moosicbox_music_models::{ApiSource, AudioFormat, TrackApiSource};
use symphonia::core::{
    audio::{Audio, AudioBuffer, AudioSpec},
    formats::{Track, probe::Hint},
    io::{MediaSourceStream, MediaSourceStreamOptions},
    packet::Packet,
};

#[derive(Default, Clone)]
struct Summary {
    rate: u32,
    channels: usize,
    frames: u64,
}

struct Collect(Arc<Mutex<Summary>>);

impl AudioDecode for Collect {
    fn decoded(
        &mut self,
        decoded: AudioBuffer<f32>,
        _packet: &Packet,
        _track: &Track,
    ) -> Result<(), AudioDecodeError> {
        let mut summary = self.0.lock().unwrap();
        summary.rate = decoded.spec().rate();
        summary.channels = decoded.spec().channels().count();
        summary.frames += decoded.frames() as u64;
        drop(summary);
        Ok(())
    }
}

fn golden_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/transcode_characterization.golden")
}

async fn transcode(format: AudioFormat) -> Vec<u8> {
    let source = TrackSource::LocalFilePath {
        path: format!(
            "{}/../audio_pipeline/test_fixtures/chirp_s16_44100_stereo.wav",
            env!("CARGO_MANIFEST_DIR")
        ),
        format: AudioFormat::Source,
        track_id: None,
        source: TrackApiSource::Api(ApiSource::library()),
    };
    let bytes = get_audio_bytes(source, format, None, None, None)
        .await
        .unwrap();
    let mut stream = bytes.stream;
    let mut out = vec![];
    while let Some(item) = stream.next().await {
        out.extend_from_slice(&item.unwrap().unwrap());
    }
    out
}

fn summarize(format: AudioFormat, bytes: Vec<u8>) -> String {
    let markers = bytes.windows(4).filter(|w| *w == b"fLaC").count();
    let len = bytes.len();
    let summary = Arc::new(Mutex::new(Summary::default()));
    let collect = summary.clone();
    let mut handler =
        AudioDecodeHandler::new().with_output(Box::new(move |_spec: AudioSpec, _duration| {
            Ok(Box::new(Collect(collect.clone())))
        }));
    let mss = MediaSourceStream::new(
        Box::new(Cursor::new(bytes)),
        MediaSourceStreamOptions::default(),
    );
    let decoded = decode_media_source_with_options(
        mss,
        &Hint::new(),
        &mut handler,
        DecodeOptions::default(),
        None,
        None,
    );
    let summary = summary.lock().unwrap().clone();
    let status = match decoded {
        Ok(code) => format!("ok({code})"),
        Err(err) => format!("err({err})"),
    };
    format!(
        "{format} decode={status} rate={} channels={} frames={} flac_markers={markers} nonempty={}",
        summary.rate,
        summary.channels,
        summary.frames,
        len > 0
    )
}

#[test_log::test(switchy_async::test(real_fs))]
async fn transcode_matches_golden_summaries() {
    let update = std::env::var("UPDATE_GOLDEN").is_ok_and(|v| v == "1");
    let mut actual = BTreeMap::new();
    for format in [
        AudioFormat::Aac,
        AudioFormat::Flac,
        AudioFormat::Mp3,
        AudioFormat::Opus,
    ] {
        let bytes = transcode(format).await;
        if let Ok(dir) = std::env::var("TRANSCODE_DUMP_DIR") {
            std::fs::write(format!("{dir}/transcode.{format}"), &bytes).unwrap();
        }
        let line = summarize(format, bytes);
        actual.insert(format.to_string(), line);
    }

    let rendered = actual.values().cloned().collect::<Vec<_>>().join("\n") + "\n";
    if update {
        std::fs::write(
            golden_path(),
            format!(
                "# Transcode characterization (spec/audio-pipeline Phase 0.2; pipeline since Phase 7).\n\
                 # Source: chirp_s16_44100_stereo.wav (2.0 s = 88200 frames, 44.1 kHz stereo).\n\
                 # The legacy path recorded: FLAC decode=err(unexpected end of file) frames=59016\n\
                 # flac_markers=77 (K5); MP3 frames=91008; OPUS decode=err(stream ended before EOS)\n\
                 # (K25); AAC unchanged.\n{rendered}"
            ),
        )
        .unwrap();
        return;
    }

    let expected = std::fs::read_to_string(golden_path()).unwrap();
    let expected: String = expected
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| format!("{l}\n"))
        .collect();
    pretty_assertions::assert_eq!(expected, rendered);
}
