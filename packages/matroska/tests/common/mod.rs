//! A small Matroska writer, enough to build the files the tests need.
#![allow(dead_code)] // each test binary uses a part of it

pub const EBML: u32 = 0x1A45_DFA3;
pub const SEGMENT: u32 = 0x1853_8067;
pub const SEEK_HEAD: u32 = 0x114D_9B74;
pub const INFO: u32 = 0x1549_A966;
pub const TRACKS: u32 = 0x1654_AE6B;
pub const CLUSTER: u32 = 0x1F43_B675;
pub const CUES: u32 = 0x1C53_BB6B;
pub const TAGS: u32 = 0x1254_C367;
pub const VOID: u32 = 0xEC;

pub const KEY: u8 = 0x80;

/// An element's id and size.
pub fn header(id: u32, size: usize) -> Vec<u8> {
    let mut out = id_bytes(id);
    // Always eight bytes, so that sizes do not move what follows
    out.extend((size as u64 | 1 << 56).to_be_bytes());
    out
}

pub fn id_bytes(id: u32) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    let start = bytes.iter().position(|x| *x != 0).unwrap();
    bytes[start..].to_vec()
}

pub fn element(id: u32, data: &[u8]) -> Vec<u8> {
    [header(id, data.len()), data.to_vec()].concat()
}

/// An element of unknown size.
pub fn unknown(id: u32, data: &[u8]) -> Vec<u8> {
    [id_bytes(id), vec![0xFF], data.to_vec()].concat()
}

pub fn master(id: u32, children: &[Vec<u8>]) -> Vec<u8> {
    element(id, &children.concat())
}

pub fn number(id: u32, value: u64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

pub fn text(id: u32, value: &str) -> Vec<u8> {
    element(id, value.as_bytes())
}

pub fn float(id: u32, value: f64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

pub fn ebml_header() -> Vec<u8> {
    master(EBML, &[text(0x4282, "matroska"), number(0x4285, 2)])
}

/// Info with a tick of `scale` nanoseconds.
pub fn info(scale: u64) -> Vec<u8> {
    master(
        INFO,
        &[
            number(0x002A_D7B1, scale),
            float(0x4489, 2_000.0),
            text(0x7BA9, "Title"),
            text(0x4D80, "tests"),
            text(0x5741, "writer"),
        ],
    )
}

/// A track entry; `more` holds further elements.
pub fn track(number_: u64, kind: u64, codec: &str, more: &[Vec<u8>]) -> Vec<u8> {
    master(
        0xAE,
        &[
            number(0xD7, number_),
            number(0x73C5, number_ + 100),
            number(0x83, kind),
            text(0x86, codec),
            more.concat(),
        ],
    )
}

/// Track 1: 25 fps MPEG-2 video. Track 2: AC-3 audio in frames of 32 ms.
pub fn tracks() -> Vec<u8> {
    let video = track(1, 1, "V_MPEG2", &[number(0x0023_E383, 40_000_000)]);
    let audio = track(2, 2, "A_AC3", &[number(0x0023_E383, 32_000_000)]);
    master(TRACKS, &[video, audio])
}

/// What blocks start with.
pub fn block_data(track: u8, relative: i16, flags: u8, data: &[u8]) -> Vec<u8> {
    let [high, low] = relative.to_be_bytes();
    [&[0x80 | track, high, low, flags], data].concat()
}

pub fn simple(track: u8, relative: i16, flags: u8, data: &[u8]) -> Vec<u8> {
    element(0xA3, &block_data(track, relative, flags, data))
}

/// A block group; `more` holds its elements besides the block.
pub fn group(track: u8, relative: i16, flags: u8, data: &[u8], more: &[Vec<u8>]) -> Vec<u8> {
    let block = element(0xA1, &block_data(track, relative, flags, data));
    master(0xA0, &[block, more.concat()])
}

pub fn cluster_data(timestamp: u64, blocks: &[Vec<u8>]) -> Vec<u8> {
    [number(0xE7, timestamp), blocks.concat()].concat()
}

pub fn cluster(timestamp: u64, blocks: &[Vec<u8>]) -> Vec<u8> {
    element(CLUSTER, &cluster_data(timestamp, blocks))
}

pub fn file(segment: &[Vec<u8>]) -> Vec<u8> {
    [ebml_header(), master(SEGMENT, segment)].concat()
}

/// Cues of (timestamp, track, position in the Segment).
pub fn cues(points: &[(u64, u64, usize)]) -> Vec<u8> {
    let points: Vec<_> = points
        .iter()
        .map(|(time, track, position)| {
            let position = master(
                0xB7,
                &[number(0xF7, *track), number(0xF1, *position as u64)],
            );
            master(0xBB, &[number(0xB3, *time), position])
        })
        .collect();
    master(CUES, &points)
}

/// A seek head of (id, position in the Segment).
pub fn seek_head(entries: &[(u32, usize)]) -> Vec<u8> {
    let entries: Vec<_> = entries
        .iter()
        .map(|(id, position)| {
            let id = element(0x53AB, &id_bytes(*id));
            master(0x4DBB, &[id, number(0x53AC, *position as u64)])
        })
        .collect();
    master(SEEK_HEAD, &entries)
}

/// How [`movie`] is to say where its keyframes are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Index {
    /// Cues after the clusters, found through a seek head.
    SeekHead,
    /// Cues after the clusters, which nothing points to.
    Unannounced,
    None,
}

/// Four clusters of a second each: video at 5 fps with a keyframe 200 ms into each cluster
/// (and, in the first, at its start too), and audio every 500 ms. A frame's data is its track
/// and its timestamp in units of 100 ms.
pub fn movie(index: Index) -> Vec<u8> {
    let frame = |track: u8, second: u8, tenths: u8, flags| {
        let data = [track, second * 10 + tenths];
        simple(track, i16::from(tenths) * 100, flags, &data)
    };
    let clusters: Vec<_> = (0..4)
        .map(|second| {
            cluster(
                u64::from(second) * 1_000,
                &[
                    frame(1, second, 0, if second == 0 { KEY } else { 0 }),
                    frame(2, second, 0, KEY),
                    frame(1, second, 2, KEY),
                    frame(1, second, 4, 0),
                    frame(2, second, 5, KEY),
                    frame(1, second, 6, 0),
                    frame(1, second, 8, 0),
                ],
            )
        })
        .collect();
    // Numbers have a fixed size, so a seek head to anywhere is as long
    let front = |at| [seek_head(&[(CUES, at)]), info(1_000_000), tracks()].concat();
    let start = front(0).len();
    let points: Vec<_> = (0..4)
        .map(|x| (x as u64 * 1_000 + 200, 1, start + x * clusters[0].len()))
        .collect();
    let end = start + clusters.concat().len();
    match index {
        Index::SeekHead => file(&[front(end), clusters.concat(), cues(&points)]),
        Index::Unannounced => file(&[
            element(VOID, &vec![0; seek_head(&[(CUES, 0)]).len() - 9]),
            info(1_000_000),
            tracks(),
            clusters.concat(),
            cues(&points),
        ]),
        Index::None => file(&[info(1_000_000), tracks(), clusters.concat()]),
    }
}
