//! Lyrics of local audio files.
//!
//! A file's lyrics come from an `.lrc` file next to it (`Song.flac` and
//! `Song.lrc`), or from its own tags: an ID3 `USLT` frame, a Vorbis `LYRICS`
//! (or `UNSYNCEDLYRICS`, `SYNCEDLYRICS`) comment, an MP4 `©lyr` atom or an
//! APE `Lyrics` item. Time-synced lyrics win over plain ones.

use std::path::Path;

use moosicbox_lofty::{ItemKey, ParseOptions, Probe, TaggedFileExt as _};
use moosicbox_music_models::lyrics::{Lyrics, LyricsSource};

/// Tag names that hold lyrics but that the tag library doesn't know as
/// lyrics.
const LYRICS_TAG_NAMES: &[&str] = &["LYRICS", "UNSYNCEDLYRICS", "SYNCEDLYRICS"];

/// Reads the lyrics of the audio file at `path`, from an `.lrc` file next to
/// it or from its tags.
///
/// A file whose tags can't be read just has no embedded lyrics.
///
/// Returns `None` when neither has any.
#[must_use]
pub fn read_lyrics(path: &Path) -> Option<Lyrics> {
    let sidecar = sidecar_lyrics(path);
    if sidecar.as_ref().is_some_and(|lyrics| lyrics.synced) {
        return sidecar;
    }

    let embedded = embedded_lyrics(path);
    if embedded.as_ref().is_some_and(|lyrics| lyrics.synced) {
        return embedded;
    }

    sidecar.or(embedded)
}

/// Reads the lyrics in the `.lrc` file next to the audio file at `path`.
fn sidecar_lyrics(path: &Path) -> Option<Lyrics> {
    ["lrc", "LRC"].iter().find_map(|extension| {
        let bytes = std::fs::read(path.with_extension(extension)).ok()?;
        Lyrics::parse(&String::from_utf8_lossy(&bytes), LyricsSource::File)
    })
}

/// Reads the lyrics in the tags of the audio file at `path`.
fn embedded_lyrics(path: &Path) -> Option<Lyrics> {
    let file = Probe::open(path)
        .and_then(|probe| {
            probe
                .options(ParseOptions::new().read_picture(false))
                .read()
        })
        .inspect_err(|e| log::debug!("Couldn't read the tags of {}: {e:?}", path.display()))
        .ok()?;

    let mut found = file
        .tags()
        .iter()
        .flat_map(moosicbox_lofty::Tag::items)
        .filter(|item| match item.key() {
            ItemKey::Lyrics => true,
            ItemKey::Unknown(key) => LYRICS_TAG_NAMES
                .iter()
                .any(|name| key.eq_ignore_ascii_case(name)),
            _ => false,
        })
        .filter_map(|item| item.value().text())
        .filter_map(|text| Lyrics::parse(text, LyricsSource::Embedded))
        .collect::<Vec<_>>();

    let synced = found.iter().position(|lyrics| lyrics.synced).unwrap_or(0);
    (!found.is_empty()).then(|| found.swap_remove(synced))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use moosicbox_lofty::{ItemValue, Tag, TagExt as _, TagItem, TagType};
    use pretty_assertions::assert_eq;

    use super::*;

    /// Copies an audio fixture into a fresh temporary directory.
    fn fixture(dir: &tempfile::TempDir, fixture: &str) -> PathBuf {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../audio_pipeline/test_fixtures")
            .join(fixture);
        let path = dir.path().join(fixture);
        std::fs::copy(source, &path).unwrap();
        path
    }

    fn tag_lyrics(path: &Path, tag_type: TagType, key: ItemKey, lyrics: &str) {
        let mut tag = Tag::new(tag_type);
        tag.insert_unchecked(TagItem::new(key, ItemValue::Text(lyrics.to_string())));
        tag.save_to_path(path).unwrap();
    }

    fn texts(lyrics: &Lyrics) -> Vec<&str> {
        lyrics.lines.iter().map(|line| line.text.as_str()).collect()
    }

    #[test_log::test]
    fn reads_id3_lyrics() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(&dir, "sine_44100_stereo_cbr320.mp3");
        tag_lyrics(&path, TagType::Id3v2, ItemKey::Lyrics, "One\nTwo");

        let lyrics = read_lyrics(&path).unwrap();

        assert_eq!(lyrics.source, LyricsSource::Embedded);
        assert!(!lyrics.synced);
        assert_eq!(texts(&lyrics), vec!["One", "Two"]);
    }

    #[test_log::test]
    fn reads_synced_vorbis_lyrics() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(&dir, "sine_s16_44100_stereo.flac");
        tag_lyrics(
            &path,
            TagType::VorbisComments,
            ItemKey::Unknown("SYNCEDLYRICS".into()),
            "[00:01.00]One\n[00:02.00]Two",
        );

        let lyrics = read_lyrics(&path).unwrap();

        assert!(lyrics.synced);
        assert_eq!(lyrics.line_at(1.5), Some(0));
    }

    #[test_log::test]
    fn reads_an_lrc_file_next_to_the_track() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(&dir, "sine_s16_44100_stereo.flac");
        tag_lyrics(&path, TagType::VorbisComments, ItemKey::Lyrics, "Embedded");
        std::fs::write(
            dir.path().join("sine_s16_44100_stereo.lrc"),
            "[ti:Sine]\n[00:00.50]From the file",
        )
        .unwrap();

        let lyrics = read_lyrics(&path).unwrap();

        assert_eq!(lyrics.source, LyricsSource::File);
        assert_eq!(texts(&lyrics), vec!["From the file"]);
    }

    #[test_log::test]
    fn prefers_synced_embedded_lyrics_to_a_plain_lrc_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(&dir, "sine_s16_44100_stereo.flac");
        tag_lyrics(
            &path,
            TagType::VorbisComments,
            ItemKey::Lyrics,
            "[00:01.00]Synced",
        );
        std::fs::write(dir.path().join("sine_s16_44100_stereo.lrc"), "Plain").unwrap();

        let lyrics = read_lyrics(&path).unwrap();

        assert_eq!(lyrics.source, LyricsSource::Embedded);
        assert_eq!(texts(&lyrics), vec!["Synced"]);
    }

    #[test_log::test]
    fn has_no_lyrics_without_any() {
        let dir = tempfile::tempdir().unwrap();
        let path = fixture(&dir, "sine_s16_44100_stereo.flac");

        assert_eq!(read_lyrics(&path), None);
        assert_eq!(read_lyrics(&dir.path().join("missing.flac")), None);
    }
}
