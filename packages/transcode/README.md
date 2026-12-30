# MoosicBox Transcode

Turns one source into a ladder of streams, cut into fMP4 segments for HLS: video
rungs of several heights and bitrates that share one decoder, and audio renditions
of any tracks in Opus or AAC.

- Any segment can be made on its own, and is byte for byte the segment of a run
  over the whole title (with the same encoder), so runs can be resumed, and
  segments from different runs played one after another
- All renditions are cut at the same times
- Rungs can be added to and dropped from a running job at segment boundaries
- Audio packets sit exactly where their sound belongs, without an edit list, also
  when the container rounds times
- `Title::detect_fields` looks at the whole title once to tell whether its plans must
  deinterlace or restore film
- A PGS (Blu-ray) or VobSub (DVD) subtitle track can be drawn into the video, sharp at
  every size, all of it or only its forced pictures
- The host gives the input and takes the segments (`SegmentSink`); caching and
  sharing jobs are its business

See `spec/video-pipeline/` for the architecture. What to make is described with the
types of `moosicbox_transcode_models`, re-exported as `models`.

## Installation

```toml
[dependencies]
moosicbox_transcode = "0.6.0"
```

## Usage

```rust,no_run
use std::{fs::File, sync::Arc};

use moosicbox_transcode::{
    Backends, InitSegment, Job, MediaRead, MediaSegment, SegmentSink, SinkError, Title,
    models::LadderPlan,
};

struct Files;

impl SegmentSink for Files {
    fn init(&self, init: InitSegment) -> Result<(), SinkError> {
        Ok(std::fs::write(format!("{}-init.mp4", init.rendition), &init.data)?)
    }

    fn segment(&self, segment: MediaSegment) -> Result<(), SinkError> {
        let name = format!("{}-{}.m4s", segment.rendition, segment.index);
        Ok(std::fs::write(name, &segment.data)?)
    }
}

fn from_minute_ten(backends: &Backends, plan: &LadderPlan) -> moosicbox_transcode::Result<()> {
    let input = || Ok(Box::new(File::open("title.mkv")?) as Box<dyn MediaRead>);
    let title = Title::open(Arc::new(input), &backends.video, &backends.decoders)?;
    let count = title.timeline(plan)?.segment_count();
    let first = 600 / u64::from(plan.segment_seconds.get());
    let job = Job::start(&title, plan, first..count, backends, Arc::new(Files))?;
    for (rendition, outcome) in job.wait().renditions {
        println!("{rendition}: {} segments, {:?}", outcome.segments, outcome.error);
    }
    Ok(())
}
```

The codecs come from the host, which registers the backends it wants in `Backends`:
video ones by their factories, audio decoders in an `AudioDecoderRegistry`, and audio
encoders as `AudioEncoderFactory`s, of which `PacketEncoderFactory` is here.

## Features

- `aac`, `opus` (default): `PacketEncoderFactory`, which encodes audio renditions
  with `moosicbox_audio_encoder`
- `simulator`: run under switchy's deterministic simulator

## License

See the [LICENSE](../../LICENSE) file for details.
