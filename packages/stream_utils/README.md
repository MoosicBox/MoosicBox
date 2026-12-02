# MoosicBox Stream Utils

Stream utilities for the MoosicBox audio pipeline.

## Overview

* `http_range_source::HttpRangeSource` - an HTTP resource as an audio pipeline source:
  ranged GETs from the current offset, a new request on every seek, and an I/O error (never
  a hang or a silent truncation) on a stall, a transport error, or a short body
  (`http-range-source`)
* `http_range_source::HeaderHttpFetcher` - sends the source's request headers
  (authentication) with every range, and refuses a server that answers a range with the
  whole body
* `http_fetcher::HttpFetcher` - how ranges are fetched (`DefaultHttpFetcher` uses
  `switchy_http`; tests supply their own)
* `stalled_monitor::StalledReadMonitor` - a timeout and throttle for any stream
  (`stalled-monitor`)
* `new_byte_writer_id` - unique ids for byte streams

## Installation

```toml
[dependencies]
moosicbox_stream_utils = "0.5.0"
```

### Features

* `http-range-source` (default) - the range source and its fetchers
* `stalled-monitor` (default) - `StalledReadMonitor`

## Usage

```rust,no_run
use moosicbox_stream_utils::stalled_monitor::StalledReadMonitor;
use std::time::Duration;

# async fn example(stream: impl futures::Stream<Item = std::io::Result<bytes::Bytes>> + Unpin) {
// Fails with a timeout if no data arrives within 30 seconds.
let monitored = StalledReadMonitor::new(stream).with_timeout(Duration::from_secs(30));
# }
```

## See Also

* [MoosicBox Audio Pipeline](../audio_pipeline/README.md)
