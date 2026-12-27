#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![cfg(feature = "format-flac")]
//! Audio zones (spec/audio-pipeline Phase 9.2a): one session playing to several outputs at
//! once, each converted for its own device, with a failing device detached while the rest
//! keep playing.

use std::{sync::Arc, time::Duration};

use moosicbox_audio_pipeline::{
    FormatInfo, Item, Negotiated, PipelineError, Result, Sink, SinkClock,
    models::{ChannelLayout, NodeDescriptor, PipelineEvent, SampleFormat, StreamSpec, TrackTag},
    nodes::{ClockedSink, DeviceCapture, SequencedTrack},
};
use moosicbox_music_models::{AudioFormat, PlaybackQuality};
use moosicbox_player::session::{PlaybackSession, SinkFactory, TrackLocation, open_track};

fn fixture(name: &str) -> String {
    format!(
        "{}/../audio_pipeline/test_fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn track(name: &str) -> SequencedTrack {
    let path = fixture(name);
    SequencedTrack {
        tag: TrackTag(1),
        start: Duration::ZERO,
        open: Arc::new(move |start, _| {
            open_track(
                &TrackLocation::File(path.clone()),
                moosicbox_music_api::models::StreamFormat::from_audio_format(AudioFormat::Flac),
                PlaybackQuality::new(AudioFormat::Source),
                moosicbox_audio_decoder::DecodeOptions::default(),
                start,
            )
        }),
        crossfade_into: true,
    }
}

type Probe = Arc<std::sync::Mutex<Vec<(DeviceCapture, SinkClock)>>>;

fn device(rate: u32, probe: &Probe) -> SinkFactory {
    let probe = Arc::clone(probe);
    Arc::new(move |_rate| {
        let sink = ClockedSink::new(
            StreamSpec::new(rate, ChannelLayout::Stereo, SampleFormat::F32),
            Duration::from_millis(100),
            Duration::from_millis(5),
        );
        probe
            .lock()
            .unwrap()
            .push((sink.capture(), sink.sink_clock()));
        Ok(Box::new(sink) as Box<dyn Sink>)
    })
}

/// A device that fails after `blocks` blocks.
struct Failing {
    inner: ClockedSink,
    blocks: usize,
}

impl Sink for Failing {
    fn descriptor(&self) -> NodeDescriptor {
        self.inner.descriptor()
    }

    fn negotiate(&mut self, input: &FormatInfo) -> Result<Negotiated> {
        self.inner.negotiate(input)
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        if matches!(item, Item::Data(_)) {
            if self.blocks == 0 {
                return Err(PipelineError::new(
                    moosicbox_audio_pipeline::ErrorKind::Device,
                    "the device went away",
                ));
            }
            self.blocks -= 1;
        }
        self.inner.consume(item)
    }

    fn clock(&self) -> Option<SinkClock> {
        self.inner.clock()
    }
}

/// The index of the first audible sample (left channel) and how many there are.
fn audible(capture: &DeviceCapture) -> (usize, usize) {
    let left: Vec<f32> = capture.samples().into_iter().step_by(2).collect();
    let first = left.iter().position(|s| *s != 0.0).unwrap_or(left.len());
    let last = left
        .iter()
        .rposition(|s| *s != 0.0)
        .map_or(first, |i| i + 1);
    (first, last - first)
}

#[test_log::test(switchy_async::test(real_fs, real_time))]
async fn a_zone_plays_to_every_output_and_survives_a_failing_one() {
    let probe: Probe = Arc::default();
    let failing: SinkFactory = Arc::new(|_rate| {
        Ok(Box::new(Failing {
            inner: ClockedSink::new(
                StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32),
                Duration::from_millis(100),
                Duration::from_millis(5),
            ),
            blocks: 20,
        }) as Box<dyn Sink>)
    });
    let session =
        PlaybackSession::start_zone(&[device(44_100, &probe), device(48_000, &probe), failing])
            .unwrap();
    let mut events = session.handle().events_from_start();
    session
        .play(vec![track("sine_s16_44100_stereo.flac")], Duration::ZERO)
        .await
        .unwrap();
    for _ in 0..400 {
        if session.clock().stats().ended {
            break;
        }
        switchy_async::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        session.clock().stats().ended,
        "the primary output never finished"
    );

    let devices = probe.lock().unwrap().clone();
    let (first_44, _) = audible(&devices[0].0);
    let (first_48, _) = audible(&devices[1].0);
    // Each played the whole 2 s track, converted for its own rate (counted as what each
    // device took from its ring, so a brief underrun on a loaded machine adds nothing).
    // The primary ending says nothing of the other output's ring, which may still be
    // draining its last period, so wait for both to take their whole track.
    let consumed = |index: usize| usize::try_from(devices[index].1.consumed_frames()).unwrap();
    for _ in 0..40 {
        if consumed(0) + 64 > 88_200 && consumed(1) + 64 > 96_000 {
            break;
        }
        switchy_async::time::sleep(Duration::from_millis(25)).await;
    }
    let frames_44 = consumed(0);
    let frames_48 = consumed(1);
    assert!(
        frames_44.abs_diff(88_200) < 64,
        "{frames_44} frames at 44.1 kHz"
    );
    assert!(
        frames_48.abs_diff(96_000) < 64,
        "{frames_48} frames at 48 kHz"
    );
    // Started together. Each device's clock runs from its creation, so the gap also counts
    // what each branch sets up before its first block: the 48 kHz branch builds its
    // resampler once it learns the track's rate, which a coverage build on a loaded runner
    // stretches past 30 ms. Bound it by the device ring, so an output that started a
    // whole buffer late still fails.
    let start_44 = first_44 as f64 / 44_100.0;
    let start_48 = first_48 as f64 / 48_000.0;
    assert!(
        (start_44 - start_48).abs() < 0.1,
        "{start_44} s vs {start_48} s"
    );

    // The failing device was detached and announced; the others were not interrupted.
    let mut detached = false;
    while let Some(record) = events.try_next() {
        if matches!(record.event, PipelineEvent::BranchDetached { .. }) {
            detached = true;
        }
    }
    assert!(detached, "the failing output was not detached");

    // Per output trims scale the session volume.
    session.set_volume(0.5);
    session.set_trim(1, 0.5);
    let clocks = session.clocks();
    assert!((clocks[0].volume() - 0.5).abs() < 1e-6);
    assert!((clocks[1].volume() - 0.25).abs() < 1e-6);
    session.close().await;
}
