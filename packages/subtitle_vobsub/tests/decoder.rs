//! Subpicture units written by the tests, and files made or fetched by scripts.

use std::{
    fs::{self, File},
    io::BufReader,
    path::Path,
};

use moosicbox_matroska::Demuxer;
use moosicbox_subtitle_vobsub::{
    OverlayColor, SubtitlePicture, VobSubConfig, VobSubDecoder, VobSubError,
    models::{MatrixCoefficients, Rational, Timestamp},
};
use pretty_assertions::assert_eq;

/// Ticks of 1024/90000 s, in milliseconds.
const DELAY: i64 = 100;
const SHORT_DELAY: u16 = 9;

fn config() -> VobSubConfig {
    VobSubConfig {
        width: 32,
        height: 16,
        ..VobSubConfig::from_idx("palette: 000000, ffffff, ff0000, 00ff00")
    }
}

fn at(ms: i64) -> Timestamp {
    Timestamp::new(ms, Rational::MILLISECONDS)
}

/// Commands for an area of 4 by 3 pixels at 10, 5, colours 0 to 3 in order and full opacity
/// but for value 0. The upper field's lines start at 4, the lower field's at 6.
const SETUP: [u8; 18] = [
    3, 0x32, 0x10, 4, 0xff, 0xf0, 5, 0, 0xa0, 0x0d, 0, 0x50, 0x07, 6, 0, 4, 0, 6,
];
const SHOW: u8 = 1;
const SHOW_FORCED: u8 = 0;
const HIDE: u8 = 2;

/// A unit with these lines and control sequences, each with its delay.
fn unit(lines: &[u8], sequences: &[(u16, &[u8])]) -> Vec<u8> {
    let control = 4 + lines.len();
    let mut body = lines.to_vec();
    for (index, (delay, commands)) in sequences.iter().enumerate() {
        let here = 4 + body.len();
        let next = if index + 1 == sequences.len() {
            here
        } else {
            here + 5 + commands.len()
        };
        body.extend(delay.to_be_bytes());
        body.extend(u16::try_from(next).unwrap().to_be_bytes());
        body.extend(*commands);
        body.push(0xff);
    }
    let number = |value: usize| u16::try_from(value).unwrap().to_be_bytes();
    [&number(4 + body.len())[..], &number(control), &body].concat()
}

/// Upper field: 1 1 1 2, then a line of 3. Lower field: a line of 0 0 2 2.
const LINES: [u8; 5] = [0xd6, 0x00, 0x03, 0x8a, 0];

fn setup_and(command: u8) -> Vec<u8> {
    let mut setup = SETUP.to_vec();
    setup[17] = 7;
    setup.push(command);
    setup
}

fn simple(command: u8) -> Vec<u8> {
    unit(&LINES, &[(0, &setup_and(command)), (SHORT_DELAY, &[HIDE])])
}

fn drain(decoder: &mut VobSubDecoder) -> Vec<SubtitlePicture> {
    let pictures: Vec<_> = std::iter::from_fn(|| decoder.receive()).collect();
    for picture in &pictures {
        picture.check().unwrap();
    }
    pictures
}

fn decode(config: VobSubConfig, unit: &[u8]) -> Vec<SubtitlePicture> {
    let mut decoder = VobSubDecoder::new(config);
    decoder.send(unit, at(1_000)).unwrap();
    drain(&mut decoder)
}

#[test]
fn a_unit_is_a_picture_with_an_end() {
    let pictures = decode(config(), &simple(SHOW));
    assert_eq!(pictures.len(), 1);
    let picture = &pictures[0];
    // 9 ticks are 102.4 ms.
    assert_eq!(
        (picture.start, picture.end),
        (at(1_000), Some(at(1_002 + DELAY)))
    );
    assert_eq!((picture.canvas_width, picture.canvas_height), (32, 16));
    let bitmap = &picture.bitmaps[0];
    assert_eq!(
        (bitmap.x, bitmap.y, bitmap.width, bitmap.height),
        (10, 5, 4, 3)
    );
    assert_eq!(bitmap.indices, [1, 1, 1, 2, 0, 0, 2, 2, 3, 3, 3, 3]);
    assert!(!bitmap.forced);
    let alphas: Vec<_> = bitmap.palette.iter().map(|color| color.alpha).collect();
    assert_eq!(alphas, [0, 255, 255, 255]);
    let red = OverlayColor::from_rgb([255, 0, 0], 255, MatrixCoefficients::Smpte170m);
    assert_eq!(bitmap.palette[2], red);
    assert!(decode(config(), &simple(SHOW_FORCED))[0].bitmaps[0].forced);
}

#[test]
fn a_fade_is_a_picture_for_each_step() {
    let fade = unit(
        &LINES,
        &[
            (0, &setup_and(SHOW)),
            (SHORT_DELAY, &[4, 0x88, 0x80]),
            // Nothing new.
            (2 * SHORT_DELAY, &[4, 0x88, 0x80]),
        ],
    );
    let pictures = decode(config(), &fade);
    assert_eq!(pictures.len(), 2);
    assert_eq!(pictures[0].end, Some(pictures[1].start));
    assert_eq!(pictures[1].end, None);
    assert_eq!(pictures[1].bitmaps[0].palette[1].alpha, 8 * 17);
    assert_eq!(
        pictures[0].bitmaps[0].indices,
        pictures[1].bitmaps[0].indices
    );
}

#[test]
fn units_come_in_parts_with_padding() {
    let whole = simple(SHOW);
    let mut decoder = VobSubDecoder::new(config());
    decoder.send(&whole[..1], at(1_000)).unwrap();
    decoder.send(&whole[1..20], at(1_500)).unwrap();
    assert_eq!(decoder.receive(), None);
    decoder
        .send(&[&whole[20..], &[0xff; 5]].concat(), at(1_500))
        .unwrap();
    assert_eq!(drain(&mut decoder), decode(config(), &whole));
    // A seek drops a part.
    decoder.send(&whole[..20], at(0)).unwrap();
    decoder.reset();
    decoder.send(&whole, at(1_000)).unwrap();
    assert_eq!(drain(&mut decoder), decode(config(), &whole));
}

#[test]
fn the_screen_cuts_what_sticks_out() {
    let small = |width, height| VobSubConfig {
        width,
        height,
        ..config()
    };
    let bitmaps = |config| decode(config, &simple(SHOW)).remove(0).bitmaps;
    assert_eq!(bitmaps(small(13, 7))[0].indices, [1, 1, 1, 0, 0, 2]);
    assert_eq!(bitmaps(small(10, 16)), []);
}

#[test]
fn damage_is_an_error_and_the_next_unit_is_fine() {
    let mut decoder = VobSubDecoder::new(config());
    let bad_command = unit(&LINES, &[(0, &setup_and(SHOW)), (SHORT_DELAY, &[0x33])]);
    let beyond = [0, 6, 0, 9, 0, 0];
    for (unit, pictures) in [(&bad_command[..], 1), (&beyond, 0), (&[0, 0], 0)] {
        let error = decoder.send(unit, at(0));
        assert!(matches!(error, Err(VobSubError::Damaged(_))), "{unit:?}");
        assert_eq!(drain(&mut decoder).len(), pictures);
    }
    decoder.send(&simple(SHOW), at(0)).unwrap();
    assert_eq!(drain(&mut decoder).len(), 1);
}

#[test]
fn a_unit_cannot_ask_for_endless_pictures() {
    // The whole of a large screen, in ever new opacities.
    let mut setup = setup_and(SHOW);
    setup[7..13].copy_from_slice(&[0, 0x0f, 0xff, 0, 0x0f, 0xff]);
    let steps: Vec<[u8; 3]> = (0..2_000)
        .map(|step| [4, 0xff, (step % 255) as u8])
        .collect();
    let mut sequences: Vec<(u16, &[u8])> = vec![(0, &setup)];
    sequences.extend(steps.iter().map(|step| (1, &step[..])));
    let config = VobSubConfig::from_idx("size: 4096x4096");
    let mut decoder = VobSubDecoder::new(config);
    let error = decoder.send(&unit(&LINES, &sequences), at(0));
    assert!(matches!(error, Err(VobSubError::Damaged(_))));
    assert!(drain(&mut decoder).len() < 10);
}

#[test]
fn random_damage_does_not_panic() {
    let whole = simple(SHOW);
    let mut state = 1_u32;
    let mut random = |below: usize| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) as usize % below
    };
    for _ in 0..20_000 {
        let mut unit = whole.clone();
        for _ in 0..=random(4) {
            let at = random(unit.len());
            unit[at] = random(256).to_le_bytes()[0];
        }
        let mut decoder = VobSubDecoder::new(config());
        let _ = decoder.send(&unit, at(0));
        drain(&mut decoder);
    }
}

/// The pictures of `subtitle_dvd.mkv` against those another decoder drew.
#[test]
fn pipeline_fixture() {
    let generated =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../video_pipeline/test_fixtures/generated");
    if !generated.is_dir() {
        eprintln!("skipped: run packages/video_pipeline/test_fixtures/generate.sh");
        return;
    }
    let file = BufReader::new(File::open(generated.join("subtitle_dvd.mkv")).unwrap());
    let mut demuxer = Demuxer::open(file).unwrap();
    let private = demuxer.tracks()[0].codec_private.clone().unwrap();
    let text = String::from_utf8_lossy(&private).into_owned();
    // The palette is black, white and shades of grey, which have no colour in any matrix.
    let config = VobSubConfig::from_idx(&text);
    assert_eq!((config.width, config.height), (720, 480));
    let mut decoder = VobSubDecoder::new(config);
    while let Some(packet) = demuxer.next_packet().unwrap() {
        decoder.send(&packet.data, packet.timestamp).unwrap();
    }
    let pictures = drain(&mut decoder);

    let events = fs::read_to_string(generated.join("subtitle_dvd.events")).unwrap();
    let samples = fs::read(generated.join("subtitle_dvd.rgba")).unwrap();
    let mut samples = &samples[..];
    let events: Vec<_> = events
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect();
    assert_eq!((events.len(), pictures.len()), (2, 2));
    for (event, shown) in events.into_iter().zip(&pictures) {
        let numbers: Vec<i64> = event
            .split(' ')
            .take(9)
            .map(|number| number.parse().unwrap())
            .collect();
        let [_, start, end, x, y, width, height, forced, bytes] = numbers[..] else {
            panic!("another format");
        };
        let ms = |time: Timestamp| time.rescale(Rational::MILLISECONDS).unwrap().ticks();
        assert_eq!(ms(shown.start), start);
        // To the tick of 11 ms.
        assert!((ms(shown.end.unwrap()) - end).abs() <= 12);
        let bitmap = &shown.bitmaps[0];
        assert_eq!(bitmap.forced, forced == 1);
        let (picture, rest) = samples.split_at(usize::try_from(bytes).unwrap());
        samples = rest;
        // The encoder may have cut invisible edges off.
        let picture = picture.as_chunks::<4>().0;
        let mut visible = 0;
        for (row, line) in (y..).zip(picture.chunks_exact(usize::try_from(width).unwrap())) {
            for (column, pixel) in (x..).zip(line) {
                let within = |at: i64, start: u32, size: u32| {
                    u32::try_from(at)
                        .ok()
                        .and_then(|at| at.checked_sub(start))
                        .filter(|&at| at < size)
                };
                let index = within(row, bitmap.y, bitmap.height)
                    .zip(within(column, bitmap.x, bitmap.width))
                    .map_or(0, |(row, column)| {
                        bitmap.indices[(row * bitmap.width + column) as usize]
                    });
                let color = bitmap.palette[usize::from(index)];
                assert_eq!(pixel[3], color.alpha);
                if color.alpha > 0 {
                    let level = (f64::from(color.y) - 16.0) * 255.0 / 219.0;
                    assert!((level - f64::from(pixel[0])).abs() < 2.0, "{pixel:?}");
                    visible += 1;
                }
            }
        }
        assert!(visible > height);
    }
}

/// The payloads of the subpicture packets of an `MPEG` program stream.
fn subpicture_packets(stream: &[u8]) -> Vec<&[u8]> {
    let mut packets = vec![];
    let mut at = 0;
    while let Some(&[0, 0, 1, code, high, low]) = stream.get(at..).and_then(<[u8]>::first_chunk) {
        at += match code {
            // A pack header with its stuffing.
            0xba => 14 + usize::from(stream[at + 13] & 7),
            _ => {
                let end = at + 6 + usize::from(u16::from_be_bytes([high, low]));
                if code == 0xbd {
                    let header = usize::from(stream[at + 8]);
                    // After the number of the stream.
                    packets.push(&stream[at + 9 + header + 1..end]);
                }
                end - at
            }
        };
    }
    packets
}

/// The files of a disc. `test_fixtures/fetch.sh` fetches them.
#[test]
fn disc_files() {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("test_fixtures/fate");
    if !directory.is_dir() {
        eprintln!("skipped: no VobSub files; run test_fixtures/fetch.sh");
        return;
    }
    let text = fs::read_to_string(directory.join("vobsub.idx")).unwrap();
    let stream = fs::read(directory.join("vobsub.sub")).unwrap();
    let mut decoder = VobSubDecoder::new(VobSubConfig::from_idx(&text));
    for (packet, ms) in subpicture_packets(&stream).into_iter().zip(0..) {
        decoder.send(packet, at(ms)).unwrap();
    }
    let pictures = drain(&mut decoder);
    // The index lists 47, but three of them are the second parts of units, and the last is
    // not in the file.
    assert_eq!(pictures.len(), 43);
    for picture in &pictures {
        assert!(picture.end.unwrap() > picture.start);
        let bitmap = &picture.bitmaps[0];
        let place = (bitmap.x, bitmap.y, bitmap.width, bitmap.height);
        assert_eq!(place, (0, 2, 720, 478));
    }
    // As FFmpeg draws the first four: every pixel has the same opacity.
    let visible = pictures[..4].iter().flat_map(|picture| {
        let bitmap = &picture.bitmaps[0];
        let alpha = |&index: &u8| bitmap.palette[usize::from(index)].alpha;
        bitmap.indices.iter().map(alpha).filter(|&alpha| alpha > 0)
    });
    assert_eq!(visible.count(), 20_234);
}
