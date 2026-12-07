use std::io::Cursor;

use moosicbox_audio_decoder::pipeline::{SymphoniaDecoder, SymphoniaDemuxer};
use moosicbox_audio_pipeline::{Chain, models::PortKind, nodes::CaptureSink};
use moosicbox_ogg_opus::{OggOpusReader, OpusHead};
use pretty_assertions::assert_eq;
use symphonia::core::formats::probe::Hint;

use super::*;

/// `YouTube`'s itag 251 of "Sine Sweep" (`Kkju7BqYtws`): 385 packets of 20 ms, a 312
/// sample pre-skip, and 369 samples of discard padding on the last block.
fn fixture() -> Vec<u8> {
    std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/resources/test/sine_sweep_251.webm"
    ))
    .unwrap()
}

/// Frames `FFmpeg` decodes from the fixture (pre-skip and end trimming applied).
const FIXTURE_FRAMES: u64 = 368_919;

fn tags() -> OpusTags {
    OpusTags {
        vendor: b"MoosicBox".to_vec(),
        comments: vec![b"TITLE=Sine Sweep".to_vec(), b"ARTIST=Acoustics".to_vec()],
    }
}

fn packets(webm: &[u8]) -> Vec<WebmPacket> {
    let mut reader = WebmOpusReader::new(Cursor::new(webm)).unwrap();
    let mut packets = vec![];
    while let Some(packet) = reader.next_packet().unwrap() {
        packets.push(packet);
    }
    packets
}

/// Decodes an Ogg Opus stream through the audio pipeline, to its frame count.
fn decoded_frames(ogg: Vec<u8>) -> u64 {
    let mut hint = Hint::new();
    hint.with_extension("opus");
    let mut chain = Chain::new(SymphoniaDemuxer::new(Box::new(Cursor::new(ogg)), hint));
    chain.push(SymphoniaDecoder::default());
    let (sink, captured) = CaptureSink::new(PortKind::Pcm);
    chain.into_segment(sink).unwrap().run_to_end().unwrap();
    // Stereo.
    u64::try_from(captured.take_interleaved().len() / 2).unwrap()
}

#[test_log::test]
fn youtube_opus_is_copied_packet_for_packet_into_a_decodable_ogg_opus() {
    let webm = fixture();
    let mut ogg = vec![];
    let remuxed = webm_opus_to_ogg(Cursor::new(&webm), &mut ogg, &tags()).unwrap();
    assert_eq!(
        remuxed,
        RemuxedOpus {
            packets: 385,
            samples: FIXTURE_FRAMES,
            pre_skip: 312,
            channels: 2,
        }
    );

    // The Ogg stream holds the WebM's packets as they were, under its OpusHead and
    // the tags given.
    let source = packets(&webm);
    let head = WebmOpusReader::new(Cursor::new(&webm))
        .unwrap()
        .head()
        .clone();
    let mut reader = OggOpusReader::new(Cursor::new(ogg.clone())).unwrap();
    assert_eq!(reader.head(), &head);
    assert_eq!(reader.tags(), &tags());
    let mut copied = vec![];
    let mut audible = 0_u64;
    while let Some(packet) = reader.next_packet().unwrap() {
        audible += u64::from(packet.audible_samples());
        copied.push(packet.data);
    }
    assert_eq!(
        copied,
        source.into_iter().map(|x| x.data).collect::<Vec<_>>()
    );
    assert_eq!(audible, FIXTURE_FRAMES);

    // And it decodes to exactly the samples FFmpeg finds in the WebM.
    assert_eq!(decoded_frames(ogg), FIXTURE_FRAMES);
}

#[test_log::test]
fn the_last_blocks_discard_padding_is_read_with_its_last_frame() {
    let packets = packets(&fixture());
    assert_eq!(packets.len(), 385);
    assert!(packets[..384].iter().all(|x| x.discard_padding.is_none()));
    assert_eq!(packets[384].discard_padding, Some(7_687_500));
    assert_eq!(padding_samples(7_687_500), 369);
}

#[test_log::test]
fn padding_is_rounded_to_the_nearest_sample_and_negative_padding_drops_nothing() {
    assert_eq!(padding_samples(0), 0);
    assert_eq!(padding_samples(20_833), 1);
    assert_eq!(padding_samples(10_000), 0);
    assert_eq!(padding_samples(20_000_000), 960);
    assert_eq!(padding_samples(-6_500_000), 0);
}

// A small `WebM` writer, for what the fixture doesn't cover.

/// A 20 ms CELT packet (TOC `0xF8`: one frame) of `len` bytes.
fn opus_packet(len: usize, fill: u8) -> Vec<u8> {
    let mut packet = vec![0xF8];
    packet.resize(len, fill);
    packet
}

/// The bytes of an element id.
fn id_bytes(id: u32) -> Vec<u8> {
    id.to_be_bytes()
        .into_iter()
        .skip_while(|x| *x == 0)
        .collect()
}

/// An element with a known size (written in eight bytes).
fn element(id: u32, data: &[u8]) -> Vec<u8> {
    let mut bytes = id_bytes(id);
    bytes.push(0x01);
    bytes.extend(&(data.len() as u64).to_be_bytes()[1..]);
    bytes.extend(data);
    bytes
}

/// An element of unknown size, whose children follow.
fn unsized_element(id: u32) -> Vec<u8> {
    let mut bytes = id_bytes(id);
    bytes.push(0xFF);
    bytes
}

fn uint(id: u32, value: u64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

fn int(id: u32, value: i64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

fn track_entry(number: u64, kind: u64, codec: &str, private: Option<Vec<u8>>) -> Vec<u8> {
    let mut data = uint(webm_ids::TRACK_NUMBER, number);
    data.extend(uint(webm_ids::TRACK_TYPE, kind));
    data.extend(element(webm_ids::CODEC_ID, codec.as_bytes()));
    if let Some(private) = private {
        data.extend(element(webm_ids::CODEC_PRIVATE, &private));
    }
    element(webm_ids::TRACK_ENTRY, &data)
}

fn opus_head() -> Vec<u8> {
    OpusHead::new(2, 312, 48_000).unwrap().encode().unwrap()
}

/// A block of `track` with `frames` laced as `lacing` (0 none, 1 Xiph, 2 fixed, 3 EBML).
fn block_data(track: u8, lacing: u8, frames: &[Vec<u8>]) -> Vec<u8> {
    let mut data = vec![0x80 | track, 0, 0, lacing << 1];
    if lacing != 0 {
        data.push(u8::try_from(frames.len() - 1).unwrap());
        let sizes = frames[..frames.len() - 1]
            .iter()
            .map(Vec::len)
            .collect::<Vec<_>>();
        match lacing {
            1 => {
                for size in sizes {
                    data.extend(std::iter::repeat_n(255, size / 255));
                    data.push(u8::try_from(size % 255).unwrap());
                }
            }
            3 => {
                // Two-byte sizes: the first unsigned, the rest differences biased by
                // 2^13 - 1.
                for (i, size) in sizes.iter().enumerate() {
                    let value = if i == 0 {
                        i64::try_from(*size).unwrap()
                    } else {
                        i64::try_from(*size).unwrap() - i64::try_from(sizes[i - 1]).unwrap() + 8191
                    };
                    let value = u16::try_from(value).unwrap() | 0x4000;
                    data.extend(value.to_be_bytes());
                }
            }
            _ => {}
        }
    }
    for frame in frames {
        data.extend(frame);
    }
    data
}

fn simple_block(track: u8, lacing: u8, frames: &[Vec<u8>]) -> Vec<u8> {
    element(webm_ids::SIMPLE_BLOCK, &block_data(track, lacing, frames))
}

fn block_group(track: u8, frames: &[Vec<u8>], discard_padding: Option<i64>) -> Vec<u8> {
    let mut data = element(webm_ids::BLOCK, &block_data(track, 0, frames));
    if let Some(padding) = discard_padding {
        data.extend(int(webm_ids::DISCARD_PADDING, padding));
    }
    element(webm_ids::BLOCK_GROUP, &data)
}

/// A `WebM` file of `tracks` and then `body` (clusters), with an unknown-size segment.
fn webm_file(tracks: &[Vec<u8>], body: &[Vec<u8>]) -> Vec<u8> {
    let mut file = element(webm_ids::EBML, &element(0x4282, b"webm"));
    file.extend(unsized_element(webm_ids::SEGMENT));
    file.extend(element(0x1549_A966, &uint(0x2A_D7B1, 1_000_000)));
    file.extend(element(webm_ids::TRACKS, &tracks.concat()));
    for part in body {
        file.extend(part);
    }
    file
}

/// Element ids the writer above uses.
mod webm_ids {
    pub const EBML: u32 = 0x1A45_DFA3;
    pub const SEGMENT: u32 = 0x1853_8067;
    pub const TRACKS: u32 = 0x1654_AE6B;
    pub const TRACK_ENTRY: u32 = 0xAE;
    pub const TRACK_NUMBER: u32 = 0xD7;
    pub const TRACK_TYPE: u32 = 0x83;
    pub const CODEC_ID: u32 = 0x86;
    pub const CODEC_PRIVATE: u32 = 0x63A2;
    pub const CLUSTER: u32 = 0x1F43_B675;
    pub const TIMECODE: u32 = 0xE7;
    pub const SIMPLE_BLOCK: u32 = 0xA3;
    pub const BLOCK_GROUP: u32 = 0xA0;
    pub const BLOCK: u32 = 0xA1;
    pub const DISCARD_PADDING: u32 = 0x75A2;
}

fn cluster(blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut data = uint(webm_ids::TIMECODE, 0);
    data.extend(blocks.concat());
    element(webm_ids::CLUSTER, &data)
}

/// A video track (1) and an Opus track (2).
fn av_tracks() -> Vec<Vec<u8>> {
    vec![
        track_entry(1, 1, "V_VP9", None),
        track_entry(2, 2, "A_OPUS", Some(opus_head())),
    ]
}

#[test_log::test]
fn laced_blocks_of_every_kind_are_split_into_their_frames() {
    let frames = |sizes: &[usize], fill: u8| {
        sizes
            .iter()
            .map(|size| opus_packet(*size, fill))
            .collect::<Vec<_>>()
    };
    let unlaced = frames(&[40], 1);
    let xiph = frames(&[300, 7, 255, 90], 2);
    let fixed = frames(&[64, 64, 64], 3);
    let ebml = frames(&[500, 20, 260, 33], 4);
    let last = frames(&[50], 5);
    let file = webm_file(
        &av_tracks(),
        &[
            // An unknown-size cluster, as a live recording has, then sized ones.
            unsized_element(webm_ids::CLUSTER),
            uint(webm_ids::TIMECODE, 0),
            simple_block(1, 0, &[vec![9; 100]]),
            simple_block(2, 0, &unlaced),
            simple_block(2, 1, &xiph),
            cluster(&[
                simple_block(2, 2, &fixed),
                simple_block(1, 1, &[vec![9; 10], vec![9; 20]]),
                simple_block(2, 3, &ebml),
            ]),
            cluster(&[block_group(2, &last, Some(10_000_000))]),
        ],
    );

    let read = packets(&file);
    let expected = [unlaced, xiph, fixed, ebml, last].concat();
    assert_eq!(
        read.iter().map(|x| x.data.clone()).collect::<Vec<_>>(),
        expected
    );
    assert_eq!(read.last().unwrap().discard_padding, Some(10_000_000));

    // 13 packets of 960 samples, less the pre-skip and 480 samples of padding.
    let mut ogg = vec![];
    let remuxed = webm_opus_to_ogg(Cursor::new(&file), &mut ogg, &OpusTags::default()).unwrap();
    assert_eq!(remuxed.packets, 13);
    assert_eq!(remuxed.samples, 13 * 960 - 312 - 480);
    let mut reader = OggOpusReader::new(Cursor::new(ogg)).unwrap();
    let mut audible = 0_u64;
    while let Some(packet) = reader.next_packet().unwrap() {
        audible += u64::from(packet.audible_samples());
    }
    assert_eq!(audible, remuxed.samples);
}

#[test_log::test]
fn padding_only_trims_the_end_of_the_stream() {
    // Padding on a block that isn't the last is ignored (Ogg trims only its end), and
    // padding longer than the last packet trims that packet only.
    let file = webm_file(
        &av_tracks(),
        &[cluster(&[
            block_group(2, &[opus_packet(10, 1)], Some(5_000_000)),
            block_group(2, &[opus_packet(10, 2)], None),
            block_group(2, &[opus_packet(10, 3)], Some(1_000_000_000)),
        ])],
    );
    let mut ogg = vec![];
    let remuxed = webm_opus_to_ogg(Cursor::new(&file), &mut ogg, &OpusTags::default()).unwrap();
    assert_eq!(remuxed.samples, 2 * 960 - 312);
}

#[test_log::test]
fn what_is_not_a_webm_opus_stream_is_refused() {
    let remux = |file: Vec<u8>| {
        webm_opus_to_ogg(Cursor::new(file), &mut vec![], &OpusTags::default()).unwrap_err()
    };
    let one_packet = || vec![cluster(&[simple_block(2, 0, &[opus_packet(10, 0)])])];

    let error = remux(b"OggS, or anything but EBML".to_vec());
    assert!(
        matches!(error, RemuxError::Invalid("not a WebM file")),
        "{error:?}"
    );

    let error = remux(webm_file(
        &[
            track_entry(1, 1, "V_VP9", None),
            track_entry(2, 2, "A_VORBIS", Some(vec![2, 0, 0])),
        ],
        &one_packet(),
    ));
    assert!(
        matches!(&error, RemuxError::NotOpus(codec) if codec == "A_VORBIS"),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "The WebM's audio is \"A_VORBIS\", not Opus"
    );

    let error = remux(webm_file(
        &[track_entry(1, 1, "V_VP9", None)],
        &one_packet(),
    ));
    assert!(matches!(error, RemuxError::NoAudioTrack), "{error:?}");

    let error = remux(webm_file(
        &[track_entry(2, 2, "A_OPUS", None)],
        &one_packet(),
    ));
    assert!(
        matches!(
            error,
            RemuxError::Invalid("an Opus track without an OpusHead")
        ),
        "{error:?}"
    );

    let error = remux(webm_file(
        &[track_entry(2, 2, "A_OPUS", Some(b"OpusHead".to_vec()))],
        &one_packet(),
    ));
    assert!(
        matches!(error, RemuxError::Invalid("an invalid OpusHead")),
        "{error:?}"
    );

    let error = remux(webm_file(&av_tracks(), &[]));
    assert!(matches!(error, RemuxError::Empty), "{error:?}");

    // Only the video track has blocks.
    let error = remux(webm_file(
        &av_tracks(),
        &[cluster(&[simple_block(1, 0, &[vec![0; 10]])])],
    ));
    assert!(matches!(error, RemuxError::Empty), "{error:?}");
}

#[test_log::test]
fn a_broken_webm_opus_stream_is_refused() {
    let remux = |file: Vec<u8>| {
        webm_opus_to_ogg(Cursor::new(file), &mut vec![], &OpusTags::default()).unwrap_err()
    };
    let one_packet = || vec![cluster(&[simple_block(2, 0, &[opus_packet(10, 0)])])];

    // A cluster before the track list.
    let mut file = element(webm_ids::EBML, &[]);
    file.extend(unsized_element(webm_ids::SEGMENT));
    file.extend(cluster(&[simple_block(2, 0, &[opus_packet(10, 0)])]));
    file.extend(element(webm_ids::TRACKS, &av_tracks().concat()));
    let error = remux(file);
    assert!(
        matches!(
            error,
            RemuxError::Invalid("a cluster before the track list")
        ),
        "{error:?}"
    );

    // A file cut off inside a block.
    let mut file = webm_file(&av_tracks(), &one_packet());
    file.truncate(file.len() - 3);
    let error = remux(file);
    assert!(
        matches!(&error, RemuxError::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof),
        "{error:?}"
    );

    // Uneven fixed-size lacing.
    let mut block = block_data(2, 2, &[opus_packet(10, 0), opus_packet(10, 0)]);
    block.push(0);
    let error = remux(webm_file(
        &av_tracks(),
        &[cluster(&[element(webm_ids::SIMPLE_BLOCK, &block)])],
    ));
    assert!(
        matches!(
            error,
            RemuxError::Invalid("fixed-size lacing of uneven frames")
        ),
        "{error:?}"
    );

    // A packet that isn't Opus (no frames in its TOC).
    let error = remux(webm_file(
        &av_tracks(),
        &[cluster(&[simple_block(2, 0, &[vec![0x03]])])],
    ));
    assert!(matches!(error, RemuxError::Io(_)), "{error:?}");

    // More pre-skip and padding than audio.
    let error = remux(webm_file(
        &av_tracks(),
        &[cluster(&[block_group(
            2,
            &[opus_packet(10, 0)],
            Some(15_000_000),
        )])],
    ));
    assert!(
        matches!(error, RemuxError::Invalid("padding longer than the audio")),
        "{error:?}"
    );
}
