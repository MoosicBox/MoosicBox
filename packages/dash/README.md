# `MoosicBox` DASH

Reads MPEG-DASH manifests (MPDs) into the provider-neutral
[`SegmentedStream`](moosicbox_stream_utils_models::SegmentedStream) that
`MoosicBox` plays.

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
