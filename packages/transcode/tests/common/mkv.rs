//! A small Matroska writer, enough for the titles the tests need.

fn id_bytes(id: u32) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    let start = bytes.iter().position(|x| *x != 0).unwrap();
    bytes[start..].to_vec()
}

fn element(id: u32, data: &[u8]) -> Vec<u8> {
    let size = (data.len() as u64 | 1 << 56).to_be_bytes();
    [id_bytes(id), size.to_vec(), data.to_vec()].concat()
}

fn master(id: u32, children: &[Vec<u8>]) -> Vec<u8> {
    element(id, &children.concat())
}

fn number(id: u32, value: u64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

fn float(id: u32, value: f64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

/// An element holding numbers.
pub fn numbers(id: u32, children: &[(u32, u64)]) -> Vec<u8> {
    let children: Vec<_> = children.iter().map(|(id, x)| number(*id, *x)).collect();
    master(id, &children)
}

/// A `VobSub` track with the text of its `.idx` file.
pub fn vobsub(number_: u64, idx: &str) -> Vec<u8> {
    let private = element(0x63A2, idx.as_bytes());
    track(number_, 17, "S_VOBSUB", 0, &[private])
}

/// A frame of a track.
#[derive(Debug, Clone)]
pub struct Block {
    pub track: u8,
    /// In milliseconds.
    pub time: u64,
    pub key: bool,
    pub data: Vec<u8>,
}

/// A track entry of `kind` (1 video, 2 audio) whose frames last `frame_nanos`,
/// unless that is zero.
pub fn track(number_: u64, kind: u64, codec: &str, frame_nanos: u64, more: &[Vec<u8>]) -> Vec<u8> {
    master(
        0xAE,
        &[
            number(0xD7, number_),
            number(0x73C5, number_ + 100),
            number(0x83, kind),
            element(0x86, codec.as_bytes()),
            if frame_nanos > 0 {
                number(0x0023_E383, frame_nanos)
            } else {
                vec![]
            },
            more.concat(),
        ],
    )
}

pub fn video(number_: u64, codec: &str, frame_nanos: u64, width: u32, height: u32) -> Vec<u8> {
    let picture = [number(0xB0, width.into()), number(0xBA, height.into())];
    track(number_, 1, codec, frame_nanos, &[master(0xE0, &picture)])
}

/// An audio track whose sound lags `delay_nanos` behind its packets' times.
pub fn audio(number_: u64, codec: &str, rate: u32, channels: u64, delay_nanos: u64) -> Vec<u8> {
    let sound = [float(0xB5, rate.into()), number(0x9F, channels)];
    let more = [master(0xE1, &sound), number(0x56AA, delay_nanos)];
    track(number_, 2, codec, 0, &more)
}

/// A track of little-endian integer PCM.
pub fn pcm(number_: u64, rate: u32, channels: u64, bits: u64) -> Vec<u8> {
    let sound = [
        float(0xB5, rate.into()),
        number(0x9F, channels),
        number(0x6264, bits),
    ];
    track(number_, 2, "A_PCM/INT/LIT", 0, &[master(0xE1, &sound)])
}

/// A file of `millis` milliseconds with `blocks` as they are to be stored, in clusters of half
/// a second or so.
pub fn file(millis: u32, tracks: &[Vec<u8>], blocks: &[Block]) -> Vec<u8> {
    let info = master(
        0x1549_A966,
        &[number(0x002A_D7B1, 1_000_000), float(0x4489, millis.into())],
    );
    let mut segment = [info, master(0x1654_AE6B, tracks)].concat();
    for blocks in blocks.chunk_by(|a, b| a.time / 500 == b.time / 500) {
        let start = blocks.iter().map(|x| x.time).min().unwrap();
        let mut cluster = number(0xE7, start);
        for block in blocks {
            let [high, low] = i16::try_from(block.time - start).unwrap().to_be_bytes();
            let flags = if block.key { 0x80 } else { 0 };
            let head = [0x80 | block.track, high, low, flags];
            cluster.extend(element(0xA3, &[&head, &block.data[..]].concat()));
        }
        segment.extend(element(0x1F43_B675, &cluster));
    }
    let head = master(
        0x1A45_DFA3,
        &[element(0x4282, b"matroska"), number(0x4285, 2)],
    );
    [head, element(0x1853_8067, &segment)].concat()
}
