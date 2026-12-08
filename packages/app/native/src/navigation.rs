//! Where the user came from: the pages the app showed, so a page's back
//! link returns to the page before it.
//!
//! Every titled view a route answers is a page ([`record`]): the page
//! shown last is the one a new page was opened from. A page with several
//! routes of its own (a channel's tabs and sorts) remembers the page it was
//! first opened from ([`came_from`]), so going from tab to tab doesn't make
//! its back link return to the last tab.

use std::sync::{LazyLock, Mutex, PoisonError};

/// A page the app showed: its URL, and its title as the window shows it
/// (without the app's name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// The page's URL (its route and query).
    pub url: String,
    /// What it's called.
    pub title: String,
}

/// The suffix of every page's title.
const TITLE_SUFFIX: &str = " - MoosicBox";

/// The most pages whose origin is remembered: the oldest is forgotten
/// first.
const REMEMBERED_ORIGINS: usize = 64;

#[derive(Debug, Default)]
struct Pages {
    /// The page shown last.
    current: Option<Shown>,
    /// The page each page (by its key) was opened from, oldest first.
    origins: Vec<(String, Shown)>,
}

impl Pages {
    fn record(&mut self, url: &str, title: &str) {
        self.current = Some(Shown {
            url: url.to_string(),
            title: title
                .strip_suffix(TITLE_SUFFIX)
                .unwrap_or(title)
                .to_string(),
        });
    }

    fn came_from(&mut self, key: &str, same: impl Fn(&str) -> bool) -> Option<Shown> {
        let known = self.origins.iter().position(|(page, _)| page == key);
        match self.current.clone() {
            Some(previous) if !same(&previous.url) => {
                if let Some(index) = known {
                    self.origins.remove(index);
                }
                self.origins.push((key.to_string(), previous.clone()));
                if self.origins.len() > REMEMBERED_ORIGINS {
                    self.origins.remove(0);
                }
                Some(previous)
            }
            // Another route of the same page, or nothing shown before
            Some(_) | None => known.map(|index| self.origins[index].1.clone()),
        }
    }
}

static PAGES: LazyLock<Mutex<Pages>> = LazyLock::new(Mutex::default);

/// Records that the page at `url`, titled `title` (as a view's title, with
/// the app's name), is shown.
pub fn record(url: &str, title: &str) {
    PAGES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .record(url, title);
}

/// The page the page `key` was opened from, `None` when it was the first
/// page shown.
///
/// The page shown before it is where it was opened from, unless that is the
/// same page (`same` says so of its URL, as for another of its tabs): then
/// it's where that was opened from.
pub fn came_from(key: &str, same: impl Fn(&str) -> bool) -> Option<Shown> {
    PAGES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .came_from(key, same)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(url: &str, title: &str) -> Shown {
        Shown {
            url: url.into(),
            title: title.into(),
        }
    }

    fn channel(url: &str) -> bool {
        url.starts_with("/channels?channelId=UC1")
    }

    #[test]
    fn a_page_returns_to_the_page_it_was_opened_from_past_its_own_routes() {
        let mut pages = Pages::default();
        assert_eq!(
            pages.came_from("UC1", channel),
            None,
            "the first page shown"
        );

        pages.record("/search", "Search - MoosicBox");
        assert_eq!(
            pages.came_from("UC1", channel),
            Some(shown("/search", "Search"))
        );
        pages.record("/channels?channelId=UC1", "Blender - MoosicBox");

        // Another tab, then another sort: still back to the search
        assert_eq!(
            pages.came_from("UC1", channel),
            Some(shown("/search", "Search"))
        );
        pages.record("/channels?channelId=UC1&tab=VIDEOS", "Blender - MoosicBox");
        assert_eq!(
            pages.came_from("UC1", channel),
            Some(shown("/search", "Search"))
        );
        pages.record(
            "/channels?channelId=UC1&tab=VIDEOS&sort=POPULAR",
            "Blender - MoosicBox",
        );

        // Opened again from a video's page, it returns there
        pages.record("/videos?videoId=v1", "A Video - MoosicBox");
        assert_eq!(
            pages.came_from("UC1", channel),
            Some(shown("/videos?videoId=v1", "A Video"))
        );

        // Another channel has its own
        pages.record("/channels?channelId=UC1", "Blender - MoosicBox");
        assert_eq!(
            pages.came_from("UC2", |url| url.starts_with("/channels?channelId=UC2")),
            Some(shown("/channels?channelId=UC1", "Blender"))
        );
        // A title without the app's name is kept whole
        pages.record("/x", "Untitled");
        assert_eq!(
            pages.came_from("UC3", |_| false),
            Some(shown("/x", "Untitled"))
        );
    }

    #[test]
    fn only_the_latest_origins_are_remembered() {
        let mut pages = Pages::default();
        pages.record("/", "Home - MoosicBox");
        for page in 0..=REMEMBERED_ORIGINS {
            pages.came_from(&page.to_string(), |_| false);
        }
        pages.record("/channels", "A Channel - MoosicBox");
        assert_eq!(pages.came_from("0", |_| true), None, "forgotten");
        assert_eq!(pages.came_from("1", |_| true), Some(shown("/", "Home")));
    }
}
