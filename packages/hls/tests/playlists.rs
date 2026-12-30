//! Whole playlists, and what makes none.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use moosicbox_hls::{
    AudioRendition, Error, MasterPlaylist, MediaPlaylist, Segment, Variant, codecs,
};
use moosicbox_video_pipeline_models::{CodecConfig, Rational, Timestamp};
use pretty_assertions::assert_eq;

/// Two video rungs, the lower also with AAC, over two languages of Opus and one of AAC.
fn ladder() -> MasterPlaylist {
    let av1 = codecs::video(&CodecConfig::Av1(vec![0x81, 8, 0x4C, 0])).unwrap();
    let h264 = codecs::avc1(&[1, 0x4D, 0x40, 0x1E, 0xFF, 0xE1]).unwrap();
    let low = Variant {
        average_bandwidth: Some(1_100_000),
        resolution: Some((854, 480)),
        frame_rate: Rational::new(30_000, 1_001),
        codecs: vec![h264.clone(), codecs::OPUS.to_string()],
        audio_group: Some("opus".to_string()),
        ..Variant::new("480p/index.m3u8", 1_500_000)
    };
    MasterPlaylist {
        audio: vec![
            AudioRendition {
                language: Some("en".to_string()),
                channels: Some(6),
                default: true,
                ..AudioRendition::new("opus", "English 5.1", "audio/en.m3u8")
            },
            AudioRendition {
                language: Some("fr-CA".to_string()),
                channels: Some(2),
                ..AudioRendition::new("opus", "Français", "audio/fr.m3u8")
            },
            AudioRendition {
                autoselect: false,
                ..AudioRendition::new(
                    "aac",
                    "Commentary, with \u{201C}quotes\u{201D}",
                    "audio/aac.m3u8",
                )
            },
        ],
        variants: vec![
            low.clone(),
            Variant {
                codecs: vec![av1, codecs::OPUS.to_string()],
                resolution: Some((1_920, 1_080)),
                frame_rate: Some(Rational::new(25, 1).unwrap()),
                audio_group: Some("opus".to_string()),
                ..Variant::new("1080p/index.m3u8?v=1#t", 6_000_000)
            },
            Variant {
                codecs: vec![h264, codecs::AAC_LC.to_string()],
                audio_group: Some("aac".to_string()),
                ..low
            },
            Variant::new("plain.m3u8", 1),
        ],
    }
}

#[test]
fn a_master_playlist_lists_audio_and_variants() {
    assert_eq!(
        ladder().render().unwrap(),
        "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-INDEPENDENT-SEGMENTS
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"opus\",NAME=\"English 5.1\",LANGUAGE=\"en\",DEFAULT=YES,AUTOSELECT=YES,CHANNELS=\"6\",URI=\"audio/en.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"opus\",NAME=\"Français\",LANGUAGE=\"fr-CA\",DEFAULT=NO,AUTOSELECT=YES,CHANNELS=\"2\",URI=\"audio/fr.m3u8\"
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aac\",NAME=\"Commentary, with \u{201C}quotes\u{201D}\",DEFAULT=NO,AUTOSELECT=NO,URI=\"audio/aac.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=1500000,AVERAGE-BANDWIDTH=1100000,CODECS=\"avc1.4d401e,opus\",RESOLUTION=854x480,FRAME-RATE=29.970,AUDIO=\"opus\"
480p/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=6000000,CODECS=\"av01.0.08M.10,opus\",RESOLUTION=1920x1080,FRAME-RATE=25.000,AUDIO=\"opus\"
1080p/index.m3u8?v=1#t
#EXT-X-STREAM-INF:BANDWIDTH=1500000,AVERAGE-BANDWIDTH=1100000,CODECS=\"avc1.4d401e,mp4a.40.2\",RESOLUTION=854x480,FRAME-RATE=29.970,AUDIO=\"aac\"
480p/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1
plain.m3u8
"
    );
}

#[test]
fn a_media_playlist_lists_the_whole_title() {
    // 180 NTSC frames each, but for the last
    let frame = Rational::new(1_001, 30_000).unwrap();
    let playlist = MediaPlaylist {
        init_uri: "init.mp4".to_string(),
        segments: vec![
            Segment::new("seg_0.m4s", Timestamp::new(180, frame)),
            Segment::new("seg_1.m4s", Timestamp::new(180, frame)),
            Segment::new("seg_2.m4s", Timestamp::new(2_500, Rational::MILLISECONDS)),
        ],
    };
    assert_eq!(
        playlist.render().unwrap(),
        "\
#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:0
#EXT-X-PLAYLIST-TYPE:VOD
#EXT-X-INDEPENDENT-SEGMENTS
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:6.006000,
seg_0.m4s
#EXTINF:6.006000,
seg_1.m4s
#EXTINF:2.500000,
seg_2.m4s
#EXT-X-ENDLIST
"
    );
}

#[test]
fn the_target_duration_is_the_longest_rounded() {
    for (millis, target) in [(100, 1), (6_499, 6), (6_500, 7), (8_900, 9)] {
        let playlist = MediaPlaylist {
            init_uri: "i".to_string(),
            segments: vec![
                Segment::new("a", Timestamp::new(100, Rational::MILLISECONDS)),
                Segment::new("b", Timestamp::new(millis, Rational::MILLISECONDS)),
            ],
        };
        let line = format!("#EXT-X-TARGETDURATION:{target}\n");
        assert!(playlist.render().unwrap().contains(&line), "{millis}");
    }
}

#[test]
fn contradictions_are_refused() {
    let refused = |change: fn(&mut MasterPlaylist)| {
        let mut master = ladder();
        change(&mut master);
        assert!(
            matches!(master.render(), Err(Error::Invalid(_))),
            "{master:?}"
        );
    };
    refused(|x| x.variants.clear());
    refused(|x| x.variants[0].audio_group = Some("none".to_string()));
    refused(|x| x.variants[0].bandwidth = 0);
    refused(|x| x.variants[0].average_bandwidth = Some(1_500_001));
    refused(|x| x.audio[1].name = x.audio[0].name.clone());
    refused(|x| x.audio[1].default = true);
    refused(|x| x.audio[0].autoselect = false);
    refused(|x| x.audio[0].channels = Some(0));
}

#[test]
fn texts_cannot_break_out_of_their_place() {
    let refused = |change: fn(&mut MasterPlaylist)| {
        let mut master = ladder();
        change(&mut master);
        let result = master.render();
        assert!(
            matches!(result, Err(Error::InvalidText { .. })),
            "{result:?}"
        );
    };
    refused(|x| x.audio[0].name = "The \"best\"".to_string());
    refused(|x| x.audio[0].name.clear());
    refused(|x| x.audio[0].language = Some("en\n#EXT".to_string()));
    refused(|x| x.audio[0].uri = "a\",URI=\"b".to_string());
    refused(|x| x.variants[0].codecs.push("\"".to_string()));
    refused(|x| x.variants[0].uri = "a\nb".to_string());
    refused(|x| x.variants[0].uri = "#a".to_string());
    refused(|x| x.variants[0].uri = " a".to_string());

    let second = Timestamp::new(1, Rational::ONE);
    let media = |init: &str, uri: &str, duration| {
        MediaPlaylist {
            init_uri: init.to_string(),
            segments: vec![Segment::new(uri, duration)],
        }
        .render()
    };
    assert!(media("i", "s", second).is_ok());
    assert!(matches!(
        media("\"", "s", second),
        Err(Error::InvalidText { .. })
    ));
    assert!(matches!(
        media("i", "", second),
        Err(Error::InvalidText { .. })
    ));
    for ticks in [0, -1] {
        let duration = Timestamp::new(ticks, Rational::ONE);
        assert!(matches!(media("i", "s", duration), Err(Error::Invalid(_))));
    }
    let empty = MediaPlaylist {
        init_uri: "i".to_string(),
        segments: vec![],
    };
    assert!(matches!(empty.render(), Err(Error::Invalid(_))));
}
