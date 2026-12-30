//! Display sets written by the tests, and files made or fetched by scripts.

use std::{fs, path::Path};

use moosicbox_subtitle_pgs::{
    OverlayColor, PgsDecoder, PgsError, SubtitlePicture,
    models::{Rational, Timestamp},
    sup_packets,
};
use pretty_assertions::assert_eq;

const EPOCH: u8 = 0x80;
const ACQUISITION: u8 = 0x40;
const NORMAL: u8 = 0;

fn segment(kind: u8, content: &[u8]) -> Vec<u8> {
    let size = u16::try_from(content.len()).unwrap().to_be_bytes();
    [&[kind], &size[..], content].concat()
}

/// A composition on a 32 by 16 screen with palette 0 and coded `objects`.
fn composition(state: u8, objects: &[Vec<u8>]) -> Vec<u8> {
    let count = u8::try_from(objects.len()).unwrap();
    let head = [0, 32, 0, 16, 0x10, 0, 0, state, 0, 0, count];
    segment(0x16, &[&head[..], &objects.concat()].concat())
}

/// An object at `x` and `y`, with flags and perhaps a crop.
fn shown(id: u8, flags: u8, x: u8, y: u8, crop: Option<[u8; 4]>) -> Vec<u8> {
    let mut bytes = vec![0, id, 0, flags, 0, x, 0, y];
    bytes.extend(crop.into_iter().flatten().flat_map(|side| [0, side]));
    bytes
}

/// Palette 0 with these entries: index, Y, Cr, Cb, opacity.
fn palette(entries: &[[u8; 5]]) -> Vec<u8> {
    segment(0x14, &[&[0, 0][..], &entries.concat()].concat())
}

/// The object of 4 by 2 pixels: 1 1 1 1, 2 0 0 2.
const LINES: [u8; 12] = [0, 0x84, 1, 0, 0, 2, 0, 2, 2, 0, 0, 0];

fn object_start(id: u8, size: u8, width: u16, height: u16, data: &[u8]) -> Vec<u8> {
    let mut content = vec![0, id, 0, 0x80, 0, 0, size + 4];
    content.extend(width.to_be_bytes());
    content.extend(height.to_be_bytes());
    content.extend(data);
    segment(0x15, &content)
}

fn object(id: u8) -> Vec<u8> {
    object_start(id, 11, 4, 2, &LINES[..11])
}

fn end() -> Vec<u8> {
    segment(0x80, &[])
}

const WHITE: [u8; 5] = [1, 235, 128, 128, 255];
const RED: [u8; 5] = [2, 81, 240, 90, 200];

/// An epoch start that shows object 0 at 10, 5.
fn first() -> Vec<u8> {
    let objects = [shown(0, 0, 10, 5, None)];
    [
        composition(EPOCH, &objects),
        palette(&[WHITE, RED]),
        object(0),
        end(),
    ]
    .concat()
}

fn at(ms: i64) -> Timestamp {
    Timestamp::new(ms, Rational::MILLISECONDS)
}

fn drain(decoder: &mut PgsDecoder) -> Vec<SubtitlePicture> {
    let pictures: Vec<_> = std::iter::from_fn(|| decoder.receive()).collect();
    for picture in &pictures {
        picture.check().unwrap();
    }
    pictures
}

/// The pictures of `packets`, sent 100 ms apart.
fn decode(packets: &[Vec<u8>]) -> Vec<SubtitlePicture> {
    let mut decoder = PgsDecoder::new();
    for (packet, ms) in packets.iter().zip((0..).step_by(100)) {
        decoder.send(packet, at(ms)).unwrap();
    }
    drain(&mut decoder)
}

#[test]
fn a_display_set_shows_and_the_next_clears() {
    let pictures = decode(&[first(), [composition(NORMAL, &[]), end()].concat()]);
    assert_eq!(pictures.len(), 2);
    let picture = &pictures[0];
    assert_eq!((picture.start, picture.end), (at(0), None));
    assert_eq!((picture.canvas_width, picture.canvas_height), (32, 16));
    let bitmap = &picture.bitmaps[0];
    assert_eq!(
        (bitmap.x, bitmap.y, bitmap.width, bitmap.height),
        (10, 5, 4, 2)
    );
    assert_eq!(bitmap.indices, [1, 1, 1, 1, 2, 0, 0, 2]);
    assert!(!bitmap.forced);
    let red = OverlayColor {
        y: 81,
        u: 90,
        v: 240,
        alpha: 200,
    };
    assert_eq!(bitmap.palette[2], red);
    assert_eq!(bitmap.palette[0], OverlayColor::TRANSPARENT);
    assert_eq!(bitmap.palette[255], OverlayColor::TRANSPARENT);
    assert_eq!((pictures[1].start, pictures[1].bitmaps.len()), (at(100), 0));
}

#[test]
fn later_sets_reuse_objects_and_change_the_palette() {
    let half = [1, 235, 128, 128, 128];
    let moved = [shown(0, 0x40, 0, 0, None), shown(0, 0, 20, 8, None)];
    let next = [composition(NORMAL, &moved), palette(&[half]), end()].concat();
    let pictures = decode(&[first(), next]);
    let bitmaps = &pictures[1].bitmaps;
    assert_eq!(bitmaps.len(), 2);
    assert_eq!((bitmaps[0].forced, bitmaps[1].forced), (true, false));
    assert_eq!((bitmaps[1].x, bitmaps[1].y), (20, 8));
    let alpha = |index: usize| bitmaps[0].palette[index].alpha;
    assert_eq!((alpha(1), alpha(2)), (128, 200));
    assert_eq!(pictures[0].bitmaps[0].palette[1].alpha, 255);
}

#[test]
fn crops_and_edges_cut_objects() {
    let objects = [
        shown(0, 0x80, 3, 3, Some([1, 1, 3, 1])),
        shown(0, 0, 30, 15, None),
    ];
    let packet = [composition(EPOCH, &objects), palette(&[]), object(0), end()].concat();
    let picture = &decode(&[packet])[0];
    assert_eq!(picture.bitmaps[0].indices, [0, 0, 2]);
    assert_eq!(picture.bitmaps[1].indices, [1, 1]);
    // Wholly outside, or nothing left of it.
    let objects = [
        shown(0, 0, 32, 0, None),
        shown(0, 0x80, 0, 0, Some([4, 0, 1, 1])),
    ];
    let packet = [composition(EPOCH, &objects), palette(&[]), object(0), end()].concat();
    assert_eq!(decode(&[packet])[0].bitmaps, []);
}

#[test]
fn objects_and_sets_come_in_parts() {
    let whole = object(0);
    let content = &whole[3..];
    let start = segment(0x15, &content[..15]);
    let rest = segment(0x15, &[&[0, 0, 0, 0x40][..], &content[15..]].concat());
    let objects = [shown(0, 0, 10, 5, None)];
    let packets = [
        [composition(EPOCH, &objects), palette(&[WHITE, RED]), start].concat(),
        [rest, end()].concat(),
    ];
    assert_eq!(decode(&packets), decode(&[first()]));
}

#[test]
fn a_lost_end_ends_with_the_next_set() {
    let mut cut = first();
    cut.truncate(cut.len() - 3);
    let pictures = decode(&[cut, [composition(NORMAL, &[]), end()].concat()]);
    assert_eq!((pictures.len(), pictures[0].bitmaps.len()), (2, 1));
}

#[test]
fn after_a_seek_pictures_start_with_an_acquisition_point() {
    let mut decoder = PgsDecoder::new();
    decoder.send(&first(), at(0)).unwrap();
    decoder.reset();
    assert_eq!(drain(&mut decoder), []);
    let objects = [shown(0, 0, 10, 5, None)];
    let normal = [composition(NORMAL, &objects), end()].concat();
    decoder.send(&normal, at(1)).unwrap();
    assert_eq!(drain(&mut decoder), []);
    // Clearing the screen needs nothing from before.
    let clear = [composition(NORMAL, &[]), end()].concat();
    decoder.send(&clear, at(2)).unwrap();
    let mut again = first();
    again[10] = ACQUISITION;
    decoder.send(&again, at(3)).unwrap();
    decoder.send(&normal, at(4)).unwrap();
    let shown: Vec<_> = drain(&mut decoder)
        .iter()
        .map(|picture| (picture.start, picture.bitmaps.len()))
        .collect();
    assert_eq!(shown, [(at(2), 0), (at(3), 1), (at(4), 1)]);
}

#[test]
fn damage_is_reported_and_the_rest_is_used() {
    let objects = [shown(0, 0, 0, 0, None), shown(7, 0, 9, 0, None)];
    let missing = [
        composition(EPOCH, &objects),
        palette(&[WHITE]),
        object(0),
        end(),
    ]
    .concat();
    let mut decoder = PgsDecoder::new();
    let error = decoder.send(&missing, at(0));
    assert_eq!(
        error,
        Err(PgsError::Damaged("object 7 is missing".to_string()))
    );
    assert_eq!(drain(&mut decoder)[0].bitmaps.len(), 1);

    let one = [shown(0, 0, 0, 0, None)];
    let three = [one[0].clone(), one[0].clone(), one[0].clone()];
    let mut empty = composition(EPOCH, &one);
    empty[4] = 0;
    for packet in [
        first()[..first().len() - 1].to_vec(),
        composition(EPOCH, &three),
        empty,
        segment(0x16, &[0; 10]),
        segment(0x14, &[0, 0, 1, 2]),
        segment(0x15, &[0, 0]),
        segment(0x15, &[0, 9, 0, 0x40, 1]),
        object_start(0, 4, 4_097, 1, &[]),
        [composition(EPOCH, &one), object(0), end()].concat(),
        [
            composition(EPOCH, &one),
            palette(&[]),
            object_start(0, 9, 4, 2, &[1]),
            end(),
        ]
        .concat(),
    ] {
        let error = PgsDecoder::new().send(&packet, at(0));
        assert!(matches!(error, Err(PgsError::Damaged(_))), "{packet:?}");
    }
}

#[test]
fn random_damage_does_not_panic() {
    let set = first();
    let mut state = 1_u32;
    let mut random = |below: usize| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) as usize % below
    };
    for _ in 0..20_000 {
        let mut set = set.clone();
        for _ in 0..=random(4) {
            let at = random(set.len());
            set[at] = random(256).to_le_bytes()[0];
        }
        let mut decoder = PgsDecoder::new();
        let _ = decoder.send(&set, at(0));
        drain(&mut decoder);
    }
}

#[test]
fn sup_files_are_cut_into_segments() {
    let packet =
        |pts: u32, segment: &[u8]| [b"PG", &pts.to_be_bytes()[..], &[0; 4], segment].concat();
    let file = [packet(90_000, &end()), packet(180_000, &palette(&[RED]))].concat();
    let packets: Vec<_> = sup_packets(&file).map(Result::unwrap).collect();
    assert_eq!(packets.len(), 2);
    assert_eq!(packets[0].pts, Timestamp::new(90_000, Rational::MPEG_CLOCK));
    assert_eq!(packets[1].data, palette(&[RED]));
    for damaged in [&file[1..], &file[..file.len() - 1], b"PG"] {
        let results: Vec<_> = sup_packets(damaged).collect();
        assert!(matches!(results.last(), Some(Err(PgsError::Damaged(_)))));
        assert!(results.len() <= 2);
    }
}

fn decode_sup(path: &Path) -> Vec<SubtitlePicture> {
    let file = fs::read(path).unwrap();
    let mut decoder = PgsDecoder::new();
    for packet in sup_packets(&file) {
        let packet = packet.unwrap();
        decoder.send(packet.data, packet.pts).unwrap();
    }
    drain(&mut decoder)
}

/// A colour as 8-bit RGB, by BT.709 or BT.601.
fn rgb(color: OverlayColor, high_definition: bool) -> [f64; 3] {
    let (red, blue): (f64, f64) = if high_definition {
        (0.2126, 0.0722)
    } else {
        (0.299, 0.114)
    };
    let y = (f64::from(color.y) - 16.0) * 255.0 / 219.0;
    let [u, v] = [color.u, color.v].map(|level| (f64::from(level) - 128.0) * 255.0 / 112.0);
    let (r, b) = ((1.0 - red).mul_add(v, y), (1.0 - blue).mul_add(u, y));
    [r, (y - red * r - blue * b) / (1.0 - red - blue), b]
}

/// The pictures of `subtitle_pgs.sup` against those another decoder drew.
#[test]
fn pipeline_fixture() {
    let generated =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../video_pipeline/test_fixtures/generated");
    if !generated.is_dir() {
        eprintln!("skipped: run packages/video_pipeline/test_fixtures/generate.sh");
        return;
    }
    let pictures = decode_sup(&generated.join("subtitle_pgs.sup"));
    let events = fs::read_to_string(generated.join("subtitle_pgs.events")).unwrap();
    let samples = fs::read(generated.join("subtitle_pgs.rgba")).unwrap();
    let mut samples = &samples[..];
    let events = events.lines().filter(|line| !line.starts_with('#'));
    let mut count = 0;
    for (event, pictures) in events.zip(pictures.chunks(2)) {
        let numbers: Vec<i64> = event
            .split(' ')
            .take(9)
            .map(|number| number.parse().unwrap())
            .collect();
        let [_, start, end, x, y, width, height, forced, bytes] = numbers[..] else {
            panic!("another format");
        };
        let ms = |picture: &SubtitlePicture| picture.start.rescale(Rational::MILLISECONDS);
        assert_eq!(
            (ms(&pictures[0]), ms(&pictures[1])),
            (Some(at(start)), Some(at(end)))
        );
        assert_eq!(pictures[1].bitmaps, []);
        let bitmap = &pictures[0].bitmaps[0];
        let place = [bitmap.x, bitmap.y, bitmap.width, bitmap.height].map(i64::from);
        assert_eq!(place, [x, y, width, height]);
        assert_eq!(bitmap.forced, forced == 1);
        let (picture, rest) = samples.split_at(usize::try_from(bytes).unwrap());
        samples = rest;
        for (pixel, &index) in picture.as_chunks::<4>().0.iter().zip(&bitmap.indices) {
            let color = bitmap.palette[usize::from(index)];
            assert_eq!(pixel[3], color.alpha);
            if color.alpha > 0 {
                for (level, expected) in rgb(color, true).into_iter().zip(pixel) {
                    assert!((level - f64::from(*expected)).abs() < 2.0, "{pixel:?}");
                }
            }
        }
        count += 1;
    }
    assert_eq!((count, pictures.len()), (2, 4));
}

/// A stream of a disc, whose objects are in several segments. `test_fixtures/fetch.sh`
/// fetches it.
#[test]
fn disc_stream() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/fate/pgs_sub.sup");
    if !path.exists() {
        eprintln!("skipped: no pgs_sub.sup; run test_fixtures/fetch.sh");
        return;
    }
    let pictures = decode_sup(&path);
    let list: Vec<_> = pictures
        .iter()
        .map(|picture| {
            let bitmaps = picture.bitmaps.iter();
            let place = |b: &moosicbox_subtitle_pgs::SubtitleBitmap| (b.x, b.y, b.width, b.height);
            (
                picture.start.ticks(),
                bitmaps.map(place).collect::<Vec<_>>(),
            )
        })
        .collect();
    // The file ends within the second display set.
    let bitmaps = vec![(383, 956, 1_156, 67), (100, 958, 123, 63)];
    assert_eq!(list, [(6_072, bitmaps)]);
    // As FFmpeg draws it: every pixel has the same opacity, and these are their sums.
    let opacity = pictures[0].bitmaps.iter().flat_map(|bitmap| {
        let palette = &bitmap.palette;
        bitmap
            .indices
            .iter()
            .map(|&index| u32::from(palette[usize::from(index)].alpha))
    });
    let visible = opacity.filter(|&alpha| alpha > 0).collect::<Vec<_>>();
    assert_eq!(
        (visible.len(), visible.iter().sum::<u32>()),
        (38_320, 9_100_474)
    );
}
