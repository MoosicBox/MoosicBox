//! Live audio pipelines (spec/audio-pipeline Phase 10).
//!
//! Each pipeline's graph with its automatic converters and negotiated formats, queue fill, per node load, the device
//! clock with underruns, and live level and spectrum meters fed by the
//! `/audio-pipeline/sessions/{id}/ws` monitor.

#![allow(clippy::future_not_send)]

use actix_web::{
    Scope,
    dev::{ServiceFactory, ServiceRequest},
    route,
};
use maud::{DOCTYPE, Markup, PreEscaped, html};
use moosicbox_audio_pipeline::{
    PipelineRegistry,
    models::{
        Format, LivePipelineDetail, MediaPos, NodeKind, PipelineDescription, PipelineSnapshot,
    },
};

/// Binds the live audio pipeline pages to `scope`.
#[must_use]
pub fn bind_services<
    T: ServiceFactory<ServiceRequest, Config = (), Error = actix_web::Error, InitError = ()>,
>(
    scope: Scope<T>,
) -> Scope<T> {
    scope
        .service(audio_pipeline_endpoint)
        .service(audio_pipeline_sessions_endpoint)
}

/// The live pipelines page.
///
/// # Errors
///
/// * Never (the signature is actix's)
#[route("/audio-pipeline", method = "GET")]
pub async fn audio_pipeline_endpoint() -> Result<Markup, actix_web::Error> {
    Ok(html! {
        (DOCTYPE)
        html lang="en-US" {
            head {
                title { "MoosicBox Audio Pipelines" }
                script
                    src="https://unpkg.com/htmx.org@2.0.2"
                    integrity="sha384-Y7hw+L/jvKeWIRRkqWYfPcvVxHzVzn5REgzbawhxAuQGwX1XWe70vji+VSeHOThJ"
                    crossorigin="anonymous"
                    {}
                style { (PreEscaped(STYLE)) }
            }
            body {
                h1 { "Audio pipelines" }
                p { a href="/admin" { "Admin" } }
                div
                    hx-get="/admin/audio-pipeline/sessions"
                    hx-trigger="load, every 1s"
                    hx-swap="innerHTML"
                { (sessions()) }
                script { (PreEscaped(METERS_SCRIPT)) }
            }
        }
    })
}

/// Every live pipeline, rendered (refreshed by the page every second).
///
/// # Errors
///
/// * Never (the signature is actix's)
#[route("/audio-pipeline/sessions", method = "GET")]
pub async fn audio_pipeline_sessions_endpoint() -> Result<Markup, actix_web::Error> {
    Ok(sessions())
}

/// Renders every live pipeline.
#[must_use]
pub fn sessions() -> Markup {
    let registry = PipelineRegistry::global();
    let now_millis = switchy_time::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        });
    let details: Vec<LivePipelineDetail> = registry
        .list()
        .into_iter()
        .filter_map(|pipeline| registry.detail(pipeline.id))
        .collect();
    html! {
        @if details.is_empty() {
            p { "No live pipelines." }
        }
        @for detail in &details {
            (session(detail, now_millis))
        }
    }
}

fn session(detail: &LivePipelineDetail, now_millis: u64) -> Markup {
    let pipeline = &detail.pipeline;
    let snapshot = &pipeline.snapshot;
    let elapsed_nanos = now_millis
        .saturating_sub(pipeline.started_at_millis)
        .saturating_mul(1_000_000)
        .max(1);
    html! {
        section.session data-session=(pipeline.id) {
            h2 { (pipeline.label) " " small { "#" (pipeline.id) " · " (format!("{:?}", snapshot.state)) " · epoch " (snapshot.epoch.0) } }
            @if let Some(clock) = &snapshot.clock {
                p {
                    "Device: played " (clock.played.map_or_else(|| "–".to_string(), seconds))
                    " of track " (clock.track.map_or_else(|| "–".to_string(), |track| track.0.to_string()))
                    " · latency " (clock.latency_frames) " frames"
                    " · " span.(if clock.underruns > 0 { "bad" } else { "good" }) { (clock.underruns) " underruns" }
                    @if clock.ended { " · ended" }
                }
            }
            div.meters {
                canvas.levels id=(format!("levels-{}", pipeline.id)) width="60" height="80" {}
                canvas.spectrum id=(format!("spectrum-{}", pipeline.id)) width="320" height="80" {}
            }
            (graph(&detail.description, snapshot, elapsed_nanos))
            (queues(snapshot))
        }
    }
}

fn graph(
    description: &PipelineDescription,
    snapshot: &PipelineSnapshot,
    elapsed_nanos: u64,
) -> Markup {
    html! {
        table {
            thead { tr { th { "Node" } th { "Kind" } th { "Segment" } th { "Out format" } th { "Frames in / out" } th { "Bytes in / out" } th { "Busy" } th { "Errors" } } }
            tbody {
                @for (id, node) in flow_order(description) {
                    @let stats = snapshot.nodes.get(id);
                    @let segment = description.segments.iter().find(|segment| segment.nodes.contains(id));
                    @let out = description.edges.iter().find(|edge| edge.from == *id);
                    tr.(if node.auto { "auto" } else { "" }) {
                        td {
                            (node.name)
                            @if node.auto { " (auto)" }
                            @if snapshot.nodes.get(id).is_some_and(|node| node.bypassed) { " (bypassed)" }
                            @for (key, value) in &node.config { br; small { (key) "=" (value) } }
                        }
                        td { (match node.kind { NodeKind::Source => "source", NodeKind::Processor => "processor", NodeKind::Sink => "sink" }) }
                        td { (segment.map_or_else(String::new, |segment| format!("{} ({:?})", segment.id.0, segment.executor))) }
                        td { (out.and_then(|edge| edge.format.as_ref()).map_or_else(String::new, format_label)) }
                        @if let Some(stats) = stats.map(|node| &node.stats) {
                            td { (stats.frames_in) " / " (stats.frames_out) }
                            td { (stats.bytes_in) " / " (stats.bytes_out) }
                            td {
                                (format!("{:.1} %", percent(stats.busy_nanos, elapsed_nanos)))
                                br; small { "max call " (format!("{:.2} ms", nanos_to_millis(stats.max_call_nanos))) }
                            }
                            td {
                                (stats.recovered_errors)
                                @if let Some(error) = &stats.last_error { br; small.bad { (error) } }
                            }
                        } @else {
                            td {} td {} td {} td {}
                        }
                    }
                }
            }
        }
    }
}

fn queues(snapshot: &PipelineSnapshot) -> Markup {
    html! {
        @if !snapshot.queues.is_empty() {
            table {
                thead { tr { th { "Queue" } th { "Fill" } th { "High" } th { "Producer / consumer waits" } th { "Flushed / dropped" } } }
                tbody {
                    @for (id, queue) in &snapshot.queues {
                        tr {
                            td { (id.0) }
                            td {
                                meter min="0" max=(queue.capacity) value=(queue.len) {}
                                " " (queue.len) " / " (queue.capacity) " " (format!("{:?}", queue.unit).to_lowercase())
                            }
                            td { (queue.high_watermark) }
                            td { (queue.producer_waits) " / " (queue.consumer_waits) }
                            td { (queue.flushed_items) " / " (queue.dropped_items) }
                        }
                    }
                }
            }
        }
    }
}

/// The nodes in the order audio flows through them: by segment, then by position in it.
fn flow_order(
    description: &PipelineDescription,
) -> Vec<(
    &moosicbox_audio_pipeline::models::NodeId,
    &moosicbox_audio_pipeline::models::NodeDescriptor,
)> {
    let position = |id: &moosicbox_audio_pipeline::models::NodeId| {
        description
            .segments
            .iter()
            .enumerate()
            .find_map(|(segment, description)| {
                description
                    .nodes
                    .iter()
                    .position(|node| node == id)
                    .map(|index| (segment, index))
            })
            .unwrap_or((usize::MAX, usize::MAX))
    };
    let mut nodes: Vec<_> = description.nodes.iter().collect();
    nodes.sort_by_key(|(id, _)| position(id));
    nodes
}

/// A short description of an edge's format.
#[must_use]
pub fn format_label(format: &Format) -> String {
    match format {
        Format::Pcm(spec) => format!(
            "PCM {} Hz {:?} {:?}",
            spec.sample_rate, spec.channels, spec.source_format
        ),
        Format::Packets(packets) => format!(
            "{:?} packets {} Hz {:?}",
            packets.codec, packets.spec.sample_rate, packets.spec.channels
        ),
        Format::Bytes(bytes) => {
            let mut label = bytes
                .mime_type
                .clone()
                .or_else(|| bytes.container.map(|container| format!("{container:?}")))
                .unwrap_or_else(|| "bytes".to_string());
            if let Some(len) = bytes.len {
                use std::fmt::Write as _;
                let _ = write!(label, " ({len} bytes)");
            }
            label
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn seconds(position: MediaPos) -> String {
    format!(
        "{:.2} s",
        position.frames() as f64 / f64::from(position.rate().get())
    )
}

#[allow(clippy::cast_precision_loss)]
fn percent(part: u64, whole: u64) -> f64 {
    part as f64 * 100.0 / whole as f64
}

#[allow(clippy::cast_precision_loss)]
fn nanos_to_millis(nanos: u64) -> f64 {
    nanos as f64 / 1_000_000.0
}

const STYLE: &str = r"
body { font-family: sans-serif; margin: 16px; }
section.session { border: 1px solid #8884; border-radius: 6px; padding: 8px 12px; margin-bottom: 16px; }
table { border-collapse: collapse; margin: 8px 0; font-size: 13px; }
th, td { border-bottom: 1px solid #8883; padding: 3px 8px; text-align: left; vertical-align: top; }
tr.auto td { font-style: italic; }
.bad { color: #c33; }
.good { color: #393; }
.meters { display: flex; gap: 8px; }
canvas { background: #111; border-radius: 4px; }
";

/// Opens one monitor websocket per pipeline on the page and draws its levels and spectrum
/// into the pipeline's canvases (looked up per frame, so the periodic refresh can replace
/// them).
const METERS_SCRIPT: &str = r"
const sockets = new Map();
function draw(id, frame) {
  const levels = document.getElementById('levels-' + id);
  if (levels) {
    const ctx = levels.getContext('2d');
    ctx.clearRect(0, 0, levels.width, levels.height);
    const width = levels.width / Math.max(frame.LEVELS.length, 1);
    frame.LEVELS.forEach((level, i) => {
      const db = (v) => Math.max(0, 1 + Math.log10(Math.max(v, 1e-6)) * 20 / 60);
      ctx.fillStyle = '#3a6';
      ctx.fillRect(i * width + 2, levels.height * (1 - db(level.RMS)), width - 4, levels.height);
      ctx.fillStyle = level.PEAK >= 1 ? '#e33' : '#ec4';
      ctx.fillRect(i * width + 2, levels.height * (1 - db(level.PEAK)), width - 4, 2);
    });
  }
  const spectrum = document.getElementById('spectrum-' + id);
  if (spectrum) {
    const ctx = spectrum.getContext('2d');
    ctx.clearRect(0, 0, spectrum.width, spectrum.height);
    const width = spectrum.width / Math.max(frame.SPECTRUM.length, 1);
    ctx.fillStyle = '#48c';
    frame.SPECTRUM.forEach((band, i) => {
      ctx.fillRect(i * width + 1, spectrum.height * (1 - band), width - 2, spectrum.height * band);
    });
  }
}
function connect() {
  document.querySelectorAll('section.session').forEach((section) => {
    const id = section.dataset.session;
    if (sockets.has(id)) return;
    const scheme = location.protocol === 'https:' ? 'wss' : 'ws';
    const socket = new WebSocket(`${scheme}://${location.host}/audio-pipeline/sessions/${id}/ws?snapshotMs=60000`);
    socket.onmessage = (message) => {
      const data = JSON.parse(message.data);
      if (data.type === 'MONITOR') draw(id, data.value);
    };
    socket.onclose = () => sockets.delete(id);
    sockets.set(id, socket);
  });
}
document.body.addEventListener('htmx:afterSwap', connect);
connect();
";

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use moosicbox_audio_pipeline::{
        PipelineBuilder, PipelineOptions,
        models::{ChannelLayout, SampleFormat, StreamSpec},
        nodes::{ClockedSink, Signal, ToneSource},
    };

    #[test]
    fn renders_a_live_pipeline_with_its_converters_and_queues() {
        let tone = ToneSource::new(
            StreamSpec::new(44_100, ChannelLayout::Stereo, SampleFormat::F32),
            Signal::Sine {
                frequency: 440.0,
                amplitude: 0.5,
            },
            44_100,
        )
        .unwrap();
        let handle = PipelineBuilder::new(tone)
            .with_options(PipelineOptions {
                linger: true,
                ..PipelineOptions::default()
            })
            .with_label("admin test <playback>")
            .start(ClockedSink::new(
                StreamSpec::new(48_000, ChannelLayout::Stereo, SampleFormat::F32),
                Duration::from_millis(50),
                Duration::from_millis(5),
            ))
            .unwrap();
        let id = handle.live_id().unwrap();
        for _ in 0..200 {
            if handle.describe().nodes.values().any(|node| node.auto) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let page = super::sessions().into_string();
        // Escaped label, the automatic rate converter, the device format, meters, the
        // clock.
        assert!(page.contains("admin test &lt;playback&gt;"), "{page}");
        assert!(page.contains("(auto)"), "{page}");
        assert!(page.contains("resample"), "{page}");
        assert!(page.contains("to_rate=48000"), "{page}");
        assert!(page.contains("PCM 44100 Hz Stereo"), "{page}");
        assert!(page.contains(&format!("id=\"spectrum-{id}\"")), "{page}");
        assert!(page.contains("underruns"), "{page}");
        drop(handle);
        assert!(
            !super::sessions()
                .into_string()
                .contains(&format!("data-session=\"{id}\""))
        );
    }
}
