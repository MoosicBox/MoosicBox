//! The now playing page's lyrics panel.
//!
//! The panel loads the current track's lyrics when it's shown, and only
//! takes room when the track has some. Synced lyrics follow along: the line
//! being sung stands out, and is kept in view as the track plays.

#![allow(clippy::module_name_repetitions)]

use std::cmp::Ordering;

use hyperchad::{
    actions::{ActionType, Target},
    template::{Containers, container},
};
use moosicbox_music_models::lyrics::{Lyrics, LyricsSource};

/// URL the lyrics panel loads the current track's lyrics from.
pub const LYRICS_URL: &str = "/now-playing/lyrics";
/// DOM element ID of the lyrics panel.
pub const LYRICS_ID: &str = "now-playing-lyrics";
/// DOM element ID of the lyrics panel's lines, which are drawn again as the
/// line being sung changes.
pub const LYRICS_LINES_ID: &str = "now-playing-lyrics-lines";

/// Colour of the line being sung.
const CURRENT_LINE_COLOR: &str = "#fff";
/// Colour of the lines already sung.
const SUNG_LINE_COLOR: &str = "#777";
/// Colour of the lines still to come, and of plain lyrics.
const LINE_COLOR: &str = "#bbb";

/// DOM element ID of the lyrics line at `index`.
#[must_use]
pub fn lyrics_line_id(index: usize) -> String {
    format!("lyrics-line-{index}")
}

/// Renders the lyrics panel before it has the current track's lyrics: it
/// takes no room, and loads them.
#[must_use]
pub fn lyrics_slot() -> Containers {
    container! {
        div id=(LYRICS_ID) {
            div width=0 height=0 hx-get=(LYRICS_URL) hx-trigger="load" {}
        }
    }
}

/// Renders the lyrics panel with `lyrics`, if the track has any, `seek`
/// seconds into the track.
#[must_use]
pub fn lyrics_panel(lyrics: Option<&Lyrics>, seek: f64) -> Containers {
    let Some(lyrics) = lyrics else {
        return container! { div id=(LYRICS_ID) {} };
    };

    container! {
        div id=(LYRICS_ID) flex=1 height=100% overflow-y=auto {
            div padding=20 gap=15 {
                h2 { "Lyrics" }
                (lyrics_lines(lyrics, lyrics.line_at(seek)))
                div color=#888 font-size=12 { (lyrics_source_label(&lyrics.source)) }
            }
        }
    }
}

/// Says where lyrics came from.
fn lyrics_source_label(source: &LyricsSource) -> String {
    match source {
        LyricsSource::Embedded => "From the file's tags".to_string(),
        LyricsSource::File => "From an .lrc file".to_string(),
        LyricsSource::Service { name } => format!("From {name}"),
    }
}

/// Renders the lines of `lyrics`, with the line at `current` being sung.
#[must_use]
pub fn lyrics_lines(lyrics: &Lyrics, current: Option<usize>) -> Containers {
    container! {
        div id=(LYRICS_LINES_ID) gap=6 font-size=18 {
            @for (index, line) in lyrics.lines.iter().enumerate() {
                (lyrics_line(index, &line.text, current.map(|current| index.cmp(&current))))
            }
        }
    }
}

/// Renders the lyrics line at `index`: before, at or after the line being
/// sung, when they're synced. The line being sung scrolls itself into view.
fn lyrics_line(index: usize, text: &str, sung: Option<Ordering>) -> Containers {
    let id = lyrics_line_id(index);

    if text.is_empty() {
        return container! { div id=(id) height=12 {} };
    }

    match sung {
        Some(Ordering::Equal) => container! {
            div
                id=(id.clone())
                color=(CURRENT_LINE_COLOR)
                font-weight=bold
                fx-immediate=(ActionType::scroll_into_view_by_id(Target::literal(id)))
            {
                (text)
            }
        },
        Some(Ordering::Less) => container! {
            div id=(id) color=(SUNG_LINE_COLOR) { (text) }
        },
        Some(Ordering::Greater) | None => container! {
            div id=(id) color=(LINE_COLOR) { (text) }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(containers: &Containers) -> String {
        containers.iter().map(ToString::to_string).collect()
    }

    fn synced() -> Lyrics {
        Lyrics::parse(
            "[00:10.00]First\n[00:20.00]Second\n[00:30.00]Third",
            LyricsSource::File,
        )
        .unwrap()
    }

    /// The HTML of the line at `index` in `html`.
    fn line(html: &str, index: usize) -> &str {
        let id = format!("\"{}\"", lyrics_line_id(index));
        let start = html[..html.find(&id).unwrap()].rfind('<').unwrap();
        let end = start + html[start..].find("</div>").unwrap();
        &html[start..end]
    }

    #[test_log::test]
    fn loads_the_lyrics_when_shown() {
        let html = html(&lyrics_slot());

        assert!(html.contains(LYRICS_ID));
        assert!(html.contains(LYRICS_URL));
    }

    #[test_log::test]
    fn takes_no_room_without_lyrics() {
        let html = html(&lyrics_panel(None, 0.0));

        assert!(html.contains(LYRICS_ID));
        assert!(!html.contains("Lyrics"));
        assert!(!html.contains(LYRICS_LINES_ID));
    }

    #[test_log::test]
    fn shows_every_line_and_where_they_came_from() {
        let html = html(&lyrics_panel(Some(&synced()), 0.0));

        for (index, text) in ["First", "Second", "Third"].into_iter().enumerate() {
            assert!(line(&html, index).contains(text));
        }
        assert!(html.contains("From an .lrc file"));
    }

    #[test_log::test]
    fn the_line_being_sung_stands_out_and_keeps_itself_in_view() {
        let html = html(&lyrics_panel(Some(&synced()), 21.0));

        let current = line(&html, 1);
        assert!(current.contains("bold"), "{current}");
        assert!(current.contains("ScrollIntoView"), "{current}");

        for index in [0, 2] {
            let other = line(&html, index);
            assert!(!other.contains("bold"), "{other}");
            assert!(!other.contains("ScrollIntoView"), "{other}");
        }
        // Colours come out in full: #777 is #777777
        assert!(line(&html, 0).contains("#777777"), "sung");
        assert!(line(&html, 2).contains("#BBBBBB"), "to come");
    }

    #[test_log::test]
    fn nothing_is_being_sung_before_the_first_line() {
        let html = html(&lyrics_lines(&synced(), synced().line_at(1.0)));

        assert!(!html.contains("ScrollIntoView"));
    }

    #[test_log::test]
    fn plain_lyrics_dont_follow_along() {
        let lyrics = Lyrics::parse("One\n\nTwo", LyricsSource::Embedded).unwrap();
        let html = html(&lyrics_panel(Some(&lyrics), 100.0));

        assert!(!html.contains("ScrollIntoView"));
        assert!(line(&html, 0).contains("#BBBBBB"));
        assert!(html.contains(&lyrics_line_id(1)));
        assert!(line(&html, 2).contains("Two"));
    }
}
