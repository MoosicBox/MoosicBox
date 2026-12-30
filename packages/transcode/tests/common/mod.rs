//! What the tests share: a harness, a host's sink, titles, and toy codecs that punish any
//! difference between runs.
#![allow(dead_code)] // each test binary uses a part of it

pub mod audio;
pub mod mkv;

use std::{collections::BTreeMap, io::Cursor, num::NonZeroU32, ops::Range};

use mkv::Block;
use moosicbox_mp4::Fragment;
use moosicbox_transcode::{
    Backends, InitSegment, Job, JobSummary, MediaRead, MediaSegment, SegmentSink, SinkError, Title,
    models::{LadderPlan, Progress, RenditionId, VideoRung},
};
use moosicbox_video_pipeline::{
    CodecRegistry, DecoderFactory, EncodedVideoPacket, EncoderFactory, ErrorKind, FramePool,
    PipelineError, Result, VideoDecoder, VideoEncoder, VideoFrame,
    models::{
        BackendKind, Capabilities, CodecConfig, EncoderSettings, FieldInfo, FieldOrder,
        PixelFormat, RateControl, RateControlMode, Rational, Timestamp, VideoCodec,
        VideoStreamSpec,
    },
};
use switchy_thread::sync::{Arc, Condvar, Mutex};

/// Runs `scenario` under several schedules of the deterministic simulator.
#[cfg(feature = "simulator")]
pub fn check(scenario: impl Fn()) {
    use switchy_thread::simulator;
    for seed in 0..8 {
        let outcome = simulator::run(seed, &scenario);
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

/// Runs `scenario` a few times on real threads.
#[cfg(not(feature = "simulator"))]
pub fn check(scenario: impl Fn()) {
    for _ in 0..3 {
        scenario();
    }
}

// The host.

type OnSegment = Box<dyn Fn(&MediaSegment) -> Result<(), SinkError> + Send + Sync>;

/// Keeps everything a job makes.
#[derive(Default)]
pub struct Store {
    pub inits: Mutex<BTreeMap<RenditionId, InitSegment>>,
    pub segments: Mutex<BTreeMap<(RenditionId, u64), MediaSegment>>,
    pub steps: Mutex<Vec<Progress>>,
    /// Called with every segment, before it is kept.
    pub on_segment: Option<OnSegment>,
}

impl SegmentSink for Store {
    fn init(&self, init: InitSegment) -> Result<(), SinkError> {
        let mut inits = self.inits.lock().unwrap();
        inits.insert(init.rendition.clone(), init);
        drop(inits);
        Ok(())
    }

    fn segment(&self, segment: MediaSegment) -> Result<(), SinkError> {
        if let Some(on_segment) = &self.on_segment {
            on_segment(&segment)?;
        }
        let key = (segment.rendition.clone(), segment.index);
        let before = self.segments.lock().unwrap().insert(key, segment);
        assert_eq!(before, None, "a segment was made twice");
        Ok(())
    }

    fn progress(&self, progress: Progress) {
        self.steps.lock().unwrap().push(progress);
    }
}

impl Store {
    pub fn segment(&self, rendition: &str, index: u64) -> MediaSegment {
        self.segments.lock().unwrap()[&(id(rendition), index)].clone()
    }

    /// The segments made of a rendition.
    pub fn indices(&self, rendition: &str) -> Vec<u64> {
        let segments = self.segments.lock().unwrap();
        let of_rendition = segments.keys().filter(|(id, _)| id.as_str() == rendition);
        of_rendition.map(|(_, index)| *index).collect()
    }

    pub fn fragment(&self, rendition: &str, index: u64) -> Fragment {
        let segment = self.segment(rendition, index);
        let mut fragments = Fragment::read_all(&segment.data).unwrap();
        assert_eq!(fragments.len(), 1);
        fragments.remove(0)
    }

    /// The levels of a video rung's frames, in the order they are shown.
    pub fn levels(&self, rendition: &str, index: u64) -> Vec<u8> {
        let track = &self.fragment(rendition, index).tracks[0];
        let mut shown = BTreeMap::new();
        let mut decoded = i64::try_from(track.base_decode_time).unwrap();
        for sample in &track.samples {
            let before = shown.insert(
                decoded + i64::from(sample.composition_offset),
                sample.data[0],
            );
            assert_eq!(before, None, "two frames are shown at once");
            decoded += i64::from(sample.duration);
        }
        shown.into_values().collect()
    }
}

/// A door that threads wait behind until it is opened.
#[derive(Clone, Default)]
pub struct Door(Arc<(Mutex<bool>, Condvar)>);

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

pub fn id(id: &str) -> RenditionId {
    RenditionId::new(id).unwrap()
}

pub fn rung(name: &str, height: u32) -> VideoRung {
    let kbps = |x| NonZeroU32::new(x).unwrap();
    VideoRung::new(
        id(name),
        VideoCodec::H264,
        kbps(height),
        RateControl::Vbr {
            target_kbps: kbps(1_000),
            max_kbps: kbps(1_500),
        },
    )
}

/// Segments of one second.
pub fn plan(rungs: &[VideoRung]) -> LadderPlan {
    LadderPlan {
        rungs: rungs.to_vec(),
        ..LadderPlan::new(1.try_into().unwrap())
    }
}

pub fn backends() -> Backends {
    let mut video = CodecRegistry::new();
    video.register_decoder(Toy);
    video.register_encoder(Toy);
    Backends {
        video,
        audio: audio::backends(),
        ..Backends::default()
    }
}

pub fn open(file: &Arc<Vec<u8>>) -> moosicbox_transcode::Result<Title> {
    let bytes = Arc::clone(file);
    let input = move || Ok(Box::new(Cursor::new(Vec::clone(&bytes))) as Box<dyn MediaRead>);
    let backends = backends();
    Title::open(Arc::new(input), &backends.video, &backends.decoders)
}

/// Runs a job to its end.
pub fn make(title: &Title, plan: &LadderPlan, segments: Range<u64>) -> (Arc<Store>, JobSummary) {
    let store = Arc::new(Store::default());
    let job = Job::start(title, plan, segments, &backends(), Arc::clone(&store) as _).unwrap();
    let summary = job.wait();
    (store, summary)
}

// Titles.

pub const WIDTH: usize = 64;
pub const HEIGHT: usize = 48;
/// A frame of 30000/1001 per second, in nanoseconds.
pub const NTSC_NANOS: u64 = 33_366_667;

/// When frame `index` is shown, rounded to Matroska's millisecond.
pub const fn ntsc_millis(index: u64) -> u64 {
    (index * 1_001 + 15) / 30
}

/// A coded picture that a decoder which began after its references spoils.
const LEADING: u8 = 1;
/// A picture that does not decode.
const CORRUPT: u8 = 2;
/// A picture like no other, in both fields.
const NOISE: u8 = 4;

/// `count` pictures at 30000/1001 frames a second in open groups of twelve, stored in decoding
/// order with two B-frames between the others: I2 B0 B1 P5 B3 B4 P8 B6 B7 I11 B9 B10 …
///
/// Pictures 59 and 119 are keyframes. They are the last before a segment of one second starts,
/// so that a run from there that does not read from before them misses what filters need.
pub fn pictures(count: u64) -> Vec<Block> {
    let picture = |index: u64| Block {
        track: 1,
        time: ntsc_millis(index),
        key: index % 12 == 11 || index == 2,
        data: vec![
            u8::from(index % 12 == 9 || index % 12 == 10) * LEADING,
            u8::try_from(index / 256).unwrap(),
            u8::try_from(index % 256).unwrap(),
        ],
    };
    let mut out = vec![];
    for start in (0..count).step_by(3) {
        let last = (start + 2).min(count - 1);
        out.push(picture(last));
        out.extend((start..last).map(picture));
    }
    out
}

pub fn corrupt(block: &mut Block) {
    block.data[0] = CORRUPT;
}

/// Makes `block` a picture unlike its neighbours, so that what a filter makes of it depends on
/// all the filter has seen.
pub fn scramble(block: &mut Block) {
    block.data[0] |= NOISE;
}

/// A title of `millis` milliseconds with these pictures.
pub fn title(millis: u32, blocks: &[Block]) -> Arc<Vec<u8>> {
    title_paced(millis, NTSC_NANOS, blocks)
}

/// The same with a container that says that frames last `frame_nanos` (nothing if zero).
pub fn title_paced(millis: u32, frame_nanos: u64, blocks: &[Block]) -> Arc<Vec<u8>> {
    let (width, height) = (WIDTH.try_into().unwrap(), HEIGHT.try_into().unwrap());
    let track = mkv::video(1, "V_MPEG2", frame_nanos, width, height);
    Arc::new(mkv::file(millis, &[track], blocks))
}

/// `seconds` seconds of video, near enough.
pub fn ntsc(seconds: u32) -> Arc<Vec<u8>> {
    title(
        seconds * 1_000,
        &pictures(u64::from(seconds) * 30_000 / 1_001 + 1),
    )
}

/// The level of film frame `film`.
pub fn level(film: usize) -> u8 {
    u8::try_from(40 + film * 37 % 160).unwrap()
}

// Codecs.

/// A backend for MPEG-2 decoding and H.264 encoding.
///
/// Its pictures are film with 3:2 pulldown: the fields of picture `n` are of the film frames
/// that hard telecine puts there. A decoder that starts at a keyframe spoils the pictures that
/// lead it, as real ones do in an open group.
///
/// Its encoder writes the level of a frame, then a hash of all it was ever given: any
/// difference in the frames, or in what came before them, shows in the bytes.
pub struct Toy;

fn capabilities(codec: VideoCodec) -> Capabilities {
    Capabilities {
        codecs: [codec].into(),
        pixel_formats: [PixelFormat::Yuv420p].into(),
        rate_controls: [RateControlMode::Vbr].into(),
        max_width: 1_920,
        max_height: 1_080,
        max_b_frames: 2,
        ..Capabilities::new("toy", BackendKind::Native)
    }
}

impl DecoderFactory for Toy {
    fn name(&self) -> &'static str {
        "toy"
    }

    fn capabilities(&self) -> Capabilities {
        capabilities(VideoCodec::Mpeg2)
    }

    fn open(&self, stream: &VideoStreamSpec) -> Result<Box<dyn VideoDecoder>> {
        // Its pictures are coded for 30000/1001 a second, but the container goes first.
        let mut stream = stream.clone();
        stream.frame_rate = stream.frame_rate.or(Rational::new(30_000, 1_001));
        Ok(Box::new(ToyDecoder {
            stream,
            keys: 0,
            held: BTreeMap::new(),
            flushed: false,
        }))
    }
}

struct ToyDecoder {
    stream: VideoStreamSpec,
    keys: u32,
    held: BTreeMap<i64, (EncodedVideoPacket, bool)>,
    flushed: bool,
}

impl VideoDecoder for ToyDecoder {
    fn spec(&self) -> &VideoStreamSpec {
        &self.stream
    }

    fn send(&mut self, packet: EncodedVideoPacket) -> Result<()> {
        self.keys += u32::from(packet.keyframe);
        if packet.data[0] == CORRUPT {
            return Err(PipelineError::new(ErrorKind::Decode, "corrupt picture"));
        }
        let spoilt = self.keys < 2 && packet.data[0] & LEADING != 0;
        self.held.insert(packet.pts.ticks(), (packet, spoilt));
        Ok(())
    }

    fn receive(&mut self, pool: &FramePool) -> Result<Option<VideoFrame>> {
        if self.held.len() <= 2 && !self.flushed {
            return Ok(None);
        }
        let Some((_, (packet, spoilt))) = self.held.pop_first() else {
            return Ok(None);
        };
        let index = usize::from(packet.data[1]) * 256 + usize::from(packet.data[2]);
        // Film frames A B C D as the pictures AA BB BC CD DD.
        let film = |fields: [usize; 5]| level(index / 5 * 4 + fields[index % 5]);
        let noise = |salt: usize| {
            let mixed = (index * 2 + salt).wrapping_mul(0x9E37_79B1) >> 13;
            u8::try_from(mixed % 200).unwrap() + 20
        };
        let (top, bottom) = if spoilt {
            (0, 255)
        } else if packet.data[0] & NOISE != 0 {
            (noise(0), noise(1))
        } else {
            (film([0, 1, 1, 2, 3]), film([0, 1, 2, 3, 3]))
        };
        let mut frame = pool.black_frame(self.stream.frame, packet.pts)?;
        let [luma, ..] = frame.planes_mut();
        for (y, row) in luma.unwrap().rows_mut().enumerate() {
            row.fill(if y % 2 == 0 { top } else { bottom });
        }
        frame.set_field(FieldInfo {
            order: FieldOrder::TopFirst,
            repeat_first_field: false,
        });
        Ok(Some(frame))
    }

    fn flush(&mut self) -> Result<()> {
        self.flushed = true;
        Ok(())
    }

    fn reset(&mut self) {
        self.keys = 0;
        self.held.clear();
        self.flushed = false;
    }
}

impl EncoderFactory for Toy {
    fn name(&self) -> &'static str {
        "toy"
    }

    fn capabilities(&self) -> Capabilities {
        capabilities(VideoCodec::H264)
    }

    fn open(&self, settings: &EncoderSettings) -> Result<Box<dyn VideoEncoder>> {
        Ok(Box::new(ToyEncoder {
            settings: *settings,
            config: avcc(),
            hash: 0xCBF2_9CE4_8422_2325,
            waiting: vec![],
            ready: vec![],
            decoded: None,
        }))
    }
}

/// The record of a real High profile stream of 64x48.
fn avcc() -> CodecConfig {
    CodecConfig::Avc(vec![
        0x01, 0x64, 0x00, 0x0A, 0xFF, 0xE1, 0x00, 0x04, 0x67, 0x64, 0x00, 0x0A, 0x01, 0x00, 0x04,
        0x68, 0xEB, 0xE3, 0xCB, 0xFD, 0xF8, 0xF8, 0x00,
    ])
}

struct ToyEncoder {
    settings: EncoderSettings,
    config: CodecConfig,
    hash: u64,
    /// B-frames waiting for the frame after them.
    waiting: Vec<EncodedVideoPacket>,
    ready: Vec<EncodedVideoPacket>,
    decoded: Option<i64>,
}

impl ToyEncoder {
    fn code(&mut self, mut packet: EncodedVideoPacket) {
        let first = packet.pts.ticks() - i64::from(self.settings.keyframes.b_frames);
        let dts = self.decoded.map_or(first, |last| last + 1);
        self.decoded = Some(dts);
        packet.dts = Some(Timestamp::new(dts, packet.pts.base()));
        self.ready.push(packet);
    }
}

impl VideoEncoder for ToyEncoder {
    fn config(&self) -> &CodecConfig {
        &self.config
    }

    fn send(&mut self, frame: VideoFrame, force_key: bool) -> Result<()> {
        assert_eq!(*frame.spec(), self.settings.frame);
        assert_eq!(frame.pts().base(), self.settings.time_base);
        for index in 0..3 {
            for row in frame.plane(index).unwrap().rows() {
                for byte in row {
                    self.hash = (self.hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01B3);
                }
            }
        }
        let level = frame.plane(0).unwrap().data[0];
        let data = [&[level][..], &self.hash.to_be_bytes()].concat();
        let packet = EncodedVideoPacket::new(data, frame.pts()).with_keyframe(force_key);
        if !force_key && self.waiting.len() < self.settings.keyframes.b_frames.into() {
            self.waiting.push(packet);
        } else {
            self.code(packet);
            for packet in std::mem::take(&mut self.waiting) {
                self.code(packet);
            }
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<Option<EncodedVideoPacket>> {
        Ok((!self.ready.is_empty()).then(|| self.ready.remove(0)))
    }

    fn flush(&mut self) -> Result<()> {
        for packet in std::mem::take(&mut self.waiting) {
            self.code(packet);
        }
        Ok(())
    }
}
