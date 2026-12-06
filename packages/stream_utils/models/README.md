# `MoosicBox` Stream Utils Models

Provider-neutral descriptions of media streams that `moosicbox_stream_utils` reads.

## Overview

A [`SegmentedStream`] is audio split across several HTTP resources that are read in
order as one stream: an optional initialization segment, then media segments. DASH
(`SegmentTemplate`, `SegmentTimeline`, `SegmentList`) and HLS (`EXT-X-MAP` and media
segments) both describe streams this way, so a manifest parser for either produces
this one model, and anything that plays a segmented stream works with every source
that provides one.

The crate is `no_std`: it needs only `core` and `alloc`.

## Installation

```toml
[dependencies]
moosicbox_stream_utils_models = "0.5.0"
```
