//! What the integration tests share: a harness that runs a scenario on real threads or
//! under the simulator, small nodes, and toy codecs and converters.
#![allow(dead_code)] // each test uses its part

use std::collections::VecDeque;

use moosicbox_video_pipeline::{
    ConverterFactory, ConverterRegistry, Data, DecoderFactory, Emitter, EncodedVideoPacket,
    EncoderFactory, ErrorKind, Format, FrameConverter, FramePool, FrameStreamSpec, Item,
    Negotiated, NodeDescriptor, PipelineError, PortKind, Processor, Result, Sink, StreamEvent,
    VideoDecoder, VideoEncoder, VideoFrame,
    models::{
        BackendKind, Capabilities, CodecConfig, EncoderSettings, EncoderSpeed, FrameSpec,
        KeyframePolicy, PixelFormat, RateControl, Rational, Timestamp, Unsupported, VideoCodec,
        VideoStreamSpec,
    },
    nodes::MemorySource,
};
use switchy_thread::sync::{Arc, Mutex};

/// Runs `scenario` under many schedules of the deterministic simulator, each given its seed.
#[cfg(feature = "simulator")]
pub fn check(scenario: impl Fn(u64)) {
    use switchy_thread::simulator;
    for seed in 0..100 {
        let outcome = simulator::run(seed, || scenario(seed));
        if let Err(panic) = outcome.result {
            eprintln!("failed with seed {seed}");
            std::panic::resume_unwind(panic);
        }
        assert!(
            outcome.report.leaked.is_empty(),
            "seed {seed}: {:?}",
            outcome.report
        );
    }
}

/// Runs `scenario` a few times on real threads, each given its number.
#[cfg(not(feature = "simulator"))]
pub fn check(scenario: impl Fn(u64)) {
    for seed in 0..10 {
        scenario(seed);
    }
}

/// Lets other threads run a number of times that depends on `seed`.
pub fn dawdle(seed: u64, most: u64) {
    let turns = seed.wrapping_mul(6_364_136_223_846_793_005) >> 33;
    for _ in 0..turns % most {
        switchy_thread::thread::yield_now();
    }
}

/// Waits until `condition` holds, letting other threads run.
pub fn wait_until(condition: impl Fn() -> bool) {
    while !condition() {
        switchy_thread::thread::sleep(std::time::Duration::from_micros(100));
    }
}

pub const FPS: Rational = Rational::per_second(25).inverse();

pub fn spec(format: PixelFormat, width: u32, height: u32) -> FrameSpec {
    FrameSpec::new(format, width, height).unwrap()
}

/// Frames of `frame`, whose timestamps count frames.
pub const fn frames_of(frame: FrameSpec) -> FrameStreamSpec {
    FrameStreamSpec {
        frame,
        frame_rate: Some(FPS),
        time_base: FPS.inverse(),
    }
}

pub fn small() -> FrameStreamSpec {
    frames_of(spec(PixelFormat::Yuv420p, 16, 16))
}

pub const fn at(index: i64) -> Timestamp {
    Timestamp::new(index, FPS.inverse())
}

/// A source of `count` small frames, the luma of each filled with its number.
pub fn counting(count: u8) -> MemorySource {
    let pool = FramePool::default();
    let frames = (0..count).map(|index| {
        let mut frame = pool
            .black_frame(small().frame, at(i64::from(index)))
            .unwrap();
        frame.planes_mut()[0].as_mut().unwrap().data.fill(index);
        frame
    });
    MemorySource::new(small().into(), frames.collect::<Vec<_>>()).unwrap()
}

pub fn luma(data: &Data) -> u8 {
    match data {
        Data::Frame(frame) => frame.plane(0).unwrap().data[0],
        Data::Packet(packet) => packet.data[0],
    }
}

/// The timestamps, in frames, of `data`.
pub fn times(data: &[Data]) -> Vec<i64> {
    data.iter().map(|data| data.pts().ticks()).collect()
}

/// Passes frames on after calling a function on each.
pub struct Each<F>(pub F);

impl<F: FnMut(&mut VideoFrame) -> Result<()> + Send + 'static> Processor for Each<F> {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::processor("each", PortKind::Frames, PortKind::Frames)
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn process(&mut self, data: Data, out: &mut Emitter<'_>) -> Result<()> {
        let Data::Frame(mut frame) = data else {
            panic!("frames only");
        };
        (self.0)(&mut frame)?;
        out.emit(frame)
    }
}

/// Fails on the frame numbered `at`.
pub fn failing_at(
    at: i64,
    kind: ErrorKind,
) -> Each<impl FnMut(&mut VideoFrame) -> Result<()> + Send + 'static> {
    Each(move |frame: &mut VideoFrame| {
        if frame.pts().ticks() == at {
            return Err(PipelineError::new(kind, "it broke"));
        }
        Ok(())
    })
}

/// Calls a function on every item.
pub struct SinkFn<F>(pub F);

impl<F: FnMut(&Item) + Send + 'static> Sink for SinkFn<F> {
    fn descriptor(&self) -> NodeDescriptor {
        NodeDescriptor::sink("sink_fn", PortKind::Frames)
    }

    fn negotiate(&mut self, input: &Format) -> Result<Negotiated> {
        Ok(Negotiated::accept(input))
    }

    fn consume(&mut self, item: Item) -> Result<()> {
        (self.0)(&item);
        Ok(())
    }
}

/// A door that threads wait behind until it is opened.
#[derive(Clone, Default)]
pub struct Door(Arc<(Mutex<bool>, switchy_thread::sync::Condvar)>);

impl Door {
    pub fn open(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }

    pub fn wait(&self) {
        let mut open = self.0.0.lock().unwrap();
        while !*open {
            open = self.0.1.wait(open).unwrap();
        }
        drop(open);
    }
}

// Converters.

/// Interleaves or separates 8-bit 4:2:0 chroma.
pub struct Layout;

impl ConverterFactory for Layout {
    fn name(&self) -> &'static str {
        "layout"
    }

    fn supports(&self, from: &FrameSpec, to: &FrameSpec) -> bool {
        from.format.planar() == PixelFormat::Yuv420p
            && *to
                == FrameSpec {
                    format: to.format,
                    ..*from
                }
            && to.format.planar() == PixelFormat::Yuv420p
    }

    fn open(&self, _: &FrameSpec, to: &FrameSpec) -> Result<Box<dyn FrameConverter>> {
        Ok(Box::new(ConvertTo(*to)))
    }
}

/// Picks the nearest sample, for planar 4:2:0.
pub struct Nearest;

impl ConverterFactory for Nearest {
    fn name(&self) -> &'static str {
        "nearest"
    }

    fn supports(&self, from: &FrameSpec, to: &FrameSpec) -> bool {
        from.format == PixelFormat::Yuv420p && to.format == from.format
    }

    fn open(&self, _: &FrameSpec, to: &FrameSpec) -> Result<Box<dyn FrameConverter>> {
        Ok(Box::new(ConvertTo(*to)))
    }
}

struct ConvertTo(FrameSpec);

/// The sample of `plane` (0 to 2) at `x`, `y`, whatever the layout.
fn sample(frame: &VideoFrame, plane: usize, x: usize, y: usize) -> u8 {
    if plane > 0 && frame.spec().format.is_semi_planar() {
        frame.plane(1).unwrap().row(y).unwrap()[x * 2 + plane - 1]
    } else {
        frame.plane(plane).unwrap().row(y).unwrap()[x]
    }
}

impl FrameConverter for ConvertTo {
    fn convert(&mut self, frame: &VideoFrame, pool: &FramePool) -> Result<VideoFrame> {
        let (from, to) = (*frame.spec(), self.0);
        let mut output = pool.frame(to, at(0))?;
        let scale = |at: usize, from: u32, to: u32| at * from as usize / to as usize;
        for (index, plane) in output.planes_mut().into_iter().flatten().enumerate() {
            let mut plane = plane;
            for (y, row) in plane.rows_mut().enumerate() {
                let y = scale(y, from.height.get(), to.height.get());
                for (x, out) in row.iter_mut().enumerate() {
                    let (plane, x) = if index == 1 && to.format.is_semi_planar() {
                        (1 + x % 2, x / 2)
                    } else {
                        (index, x)
                    };
                    let x = scale(x, from.width.get(), to.width.get());
                    *out = sample(frame, plane, x, y);
                }
            }
        }
        Ok(output)
    }
}

pub fn converters() -> std::sync::Arc<ConverterRegistry> {
    std::sync::Arc::new(ConverterRegistry::new().with(Layout).with(Nearest))
}

// Codecs. A "coded" picture is the luma of its first sample, or `CORRUPT`.

pub const CORRUPT: u8 = 0xff;

pub fn stream() -> VideoStreamSpec {
    let small = small();
    VideoStreamSpec::new(VideoCodec::Mpeg2, small.frame, small.time_base).with_frame_rate(FPS)
}

/// `count` coded pictures, a keyframe every `gop`.
pub fn coded(count: u8, gop: u8) -> Vec<EncodedVideoPacket> {
    (0..count)
        .map(|index| {
            EncodedVideoPacket::new(vec![index], at(i64::from(index)))
                .with_keyframe(index % gop == 0)
        })
        .collect()
}

pub fn settings(format: PixelFormat, width: u32, height: u32) -> EncoderSettings {
    EncoderSettings {
        codec: VideoCodec::H264,
        frame: spec(format, width, height),
        frame_rate: FPS,
        time_base: FPS.inverse(),
        profile: None,
        level: None,
        rate_control: RateControl::ConstantQuality {
            level: 23,
            max_kbps: None,
        },
        buffer_kbits: None,
        keyframes: KeyframePolicy {
            max_interval: 1_000.try_into().unwrap(),
            closed_gop: true,
            scene_cut: false,
            b_frames: 0,
        },
        speed: EncoderSpeed::Balanced,
    }
}

/// A backend named `name` for `codec` in `formats` up to 1920x1080.
pub fn capabilities(name: &str, codec: VideoCodec, formats: &[PixelFormat]) -> Capabilities {
    Capabilities {
        codecs: [codec].into(),
        pixel_formats: formats.iter().copied().collect(),
        max_width: 1_920,
        max_height: 1_080,
        ..Capabilities::new(name, BackendKind::Native)
    }
}

/// A toy backend, decoding MPEG-2 or encoding H.264.
#[derive(Clone)]
pub struct Toy {
    pub name: &'static str,
    pub capabilities: Capabilities,
    pub missing: Option<&'static str>,
    pub broken: bool,
    /// How many codecs were opened.
    pub opened: Arc<Mutex<u32>>,
}

impl Toy {
    pub fn decoder(name: &'static str) -> Self {
        Self::new(name, VideoCodec::Mpeg2, &[PixelFormat::Yuv420p])
    }

    pub fn encoder(name: &'static str, format: PixelFormat) -> Self {
        Self::new(name, VideoCodec::H264, &[format])
    }

    fn new(name: &'static str, codec: VideoCodec, formats: &[PixelFormat]) -> Self {
        Self {
            name,
            capabilities: capabilities(name, codec, formats),
            missing: None,
            broken: false,
            opened: Arc::default(),
        }
    }

    pub const fn missing(mut self, what: &'static str) -> Self {
        self.missing = Some(what);
        self
    }

    pub const fn broken(mut self) -> Self {
        self.broken = true;
        self
    }

    fn available(&self) -> Result<(), Unsupported> {
        self.missing
            .map_or(Ok(()), |what| Err(Unsupported::Unavailable(what.into())))
    }

    fn opening(&self) -> Result<()> {
        if self.broken {
            return Err(PipelineError::new(ErrorKind::Device, "out of sessions"));
        }
        *self.opened.lock().unwrap() += 1;
        Ok(())
    }
}

impl DecoderFactory for Toy {
    fn name(&self) -> &'static str {
        self.name
    }

    fn availability(&self) -> Result<(), Unsupported> {
        self.available()
    }

    fn capabilities(&self) -> Capabilities {
        self.capabilities.clone()
    }

    fn open(&self, stream: &VideoStreamSpec) -> Result<Box<dyn VideoDecoder>> {
        self.opening()?;
        Ok(Box::new(ToyDecoder {
            stream: stream.clone(),
            started: false,
            held: VecDeque::new(),
            flushed: false,
        }))
    }
}

impl EncoderFactory for Toy {
    fn name(&self) -> &'static str {
        self.name
    }

    fn availability(&self) -> Result<(), Unsupported> {
        self.available()
    }

    fn capabilities(&self) -> Capabilities {
        self.capabilities.clone()
    }

    fn open(&self, settings: &EncoderSettings) -> Result<Box<dyn VideoEncoder>> {
        self.opening()?;
        Ok(Box::new(ToyEncoder {
            settings: *settings,
            config: CodecConfig::Avc(self.name.as_bytes().to_vec()),
            sent: 0,
            held: VecDeque::new(),
            flushed: false,
        }))
    }
}

/// How many pictures the toy codecs hold back until they are flushed.
pub const DELAY: usize = 2;

struct ToyDecoder {
    stream: VideoStreamSpec,
    started: bool,
    held: VecDeque<EncodedVideoPacket>,
    flushed: bool,
}

impl VideoDecoder for ToyDecoder {
    fn spec(&self) -> &VideoStreamSpec {
        &self.stream
    }

    fn send(&mut self, packet: EncodedVideoPacket) -> Result<()> {
        assert!(!self.flushed, "sent a packet after the end");
        if packet.data[0] == CORRUPT {
            return Err(PipelineError::new(ErrorKind::Decode, "corrupt picture"));
        }
        if !self.started && !packet.keyframe {
            return Err(PipelineError::new(ErrorKind::Decode, "no keyframe yet"));
        }
        self.started = true;
        self.held.push_back(packet);
        Ok(())
    }

    fn receive(&mut self, pool: &FramePool) -> Result<Option<VideoFrame>> {
        if self.held.is_empty() || (self.held.len() <= DELAY && !self.flushed) {
            return Ok(None);
        }
        let packet = self.held.pop_front().unwrap();
        // Pictures from number 100 on are twice as wide, as if a new sequence began.
        if packet.data[0] >= 100 {
            self.stream.frame = spec(PixelFormat::Yuv420p, 32, 16);
        }
        let mut frame = pool.black_frame(self.stream.frame, packet.pts)?;
        frame.planes_mut()[0]
            .as_mut()
            .unwrap()
            .data
            .fill(packet.data[0]);
        Ok(Some(frame))
    }

    fn flush(&mut self) -> Result<()> {
        self.flushed = true;
        Ok(())
    }

    fn reset(&mut self) {
        self.started = false;
        self.flushed = false;
        self.held.clear();
    }
}

struct ToyEncoder {
    settings: EncoderSettings,
    config: CodecConfig,
    sent: u32,
    held: VecDeque<EncodedVideoPacket>,
    flushed: bool,
}

impl VideoEncoder for ToyEncoder {
    fn config(&self) -> &CodecConfig {
        &self.config
    }

    fn send(&mut self, frame: VideoFrame, force_key: bool) -> Result<()> {
        assert!(!self.flushed, "sent a frame after the end");
        assert_eq!(*frame.spec(), self.settings.frame);
        let key = force_key || self.sent % self.settings.keyframes.max_interval == 0;
        self.sent += 1;
        let luma = frame.plane(0).unwrap().data[0];
        self.held.push_back(
            EncodedVideoPacket::new(vec![luma], frame.pts())
                .with_dts(frame.pts())
                .with_keyframe(key),
        );
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<EncodedVideoPacket>> {
        if self.held.len() <= DELAY && !self.flushed {
            return Ok(None);
        }
        Ok(self.held.pop_front())
    }

    fn flush(&mut self) -> Result<()> {
        self.flushed = true;
        Ok(())
    }
}

/// Whether `event` is a format.
pub const fn is_format(event: &StreamEvent) -> bool {
    matches!(event, StreamEvent::Format(_))
}
