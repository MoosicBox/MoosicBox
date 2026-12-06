# `MoosicBox` DASH

Reads MPEG-DASH manifests (MPDs) into the provider-neutral
[`SegmentedStream`](moosicbox_stream_utils_models::SegmentedStream) that
`MoosicBox` plays, and writes the manifests the `MoosicBox` server serves.

## Overview

[`parse`] picks the best audio representation of an on-demand (`static`)
manifest and lists its initialization and media segments, with their
durations, from any of DASH's ways of addressing them:

- `SegmentTemplate` with `$Number$` or `$Time$`, from a `SegmentTimeline` or a
  fixed `duration`
- `SegmentList`
- `SegmentBase` (a single file)

`BaseURL`s at every level resolve against the manifest's address. Live
(`dynamic`) manifests, encrypted (`ContentProtection`) streams and manifests
with more than one period are refused rather than played wrong.

## Usage

```rust,ignore
let stream = moosicbox_dash::parse(mpd_xml, Some("https://example.com/track.mpd"))?;
```

## Writing manifests

[`Manifest`] writes an on-demand manifest of one audio adaptation set: its
representations (qualities) share a `SegmentTemplate` with a
`SegmentTimeline`, so every quality has the same numbered segments.

```rust,ignore
let xml = moosicbox_dash::Manifest {
    duration,
    min_buffer_time: Duration::from_secs(6),
    mime_type: "audio/mp4".to_string(),
    sample_rate: 44_100,
    channels: 2,
    segments: moosicbox_dash::SegmentTemplate {
        timescale: 44_100,
        initialization: "init.mp4?bitrate=$RepresentationID$".to_string(),
        media: "$Number$.m4s?bitrate=$RepresentationID$".to_string(),
        start_number: 1,
        timeline: moosicbox_dash::SegmentTemplate::timeline(durations),
    },
    representations: vec![moosicbox_dash::Representation {
        id: "320".to_string(),
        bandwidth: 320_000,
        codecs: "mp4a.40.2".to_string(),
    }],
}
.to_xml();
```

## Features

- `std` (default): the standard library features of `roxmltree`, `url` and
  `thiserror`. Without it the crate is `no_std` and needs only `core` and
  `alloc`.
