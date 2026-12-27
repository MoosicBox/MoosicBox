//! Where the user came from: the pages the app showed, so a page's back
//! link returns to the page before it.
//!
//! Every titled view a route answers is a page ([`record`]): the page
//! shown last is the one a new page was opened from. A page with several
//! routes of its own (a channel's tabs and sorts) remembers the page it was
//! first opened from ([`came_from`]), so going from tab to tab doesn't make
//! its back link return to the last tab, and returning to it from a page it
//! opened doesn't make its back link return to that page.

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
    /// The key of the page shown last, when it has one.
    current_key: Option<String>,
    /// The key of the page being opened: the next page shown is it.
    opening: Option<String>,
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
        self.current_key = self.opening.take();
    }

    /// The page the page `key` was opened from, when it's known.
    fn origin(&self, key: &str) -> Option<&Shown> {
        self.origins
            .iter()
            .find(|(page, _)| page == key)
            .map(|(_, from)| from)
    }

    fn came_from(&mut self, key: &str, same: impl Fn(&str) -> bool) -> Option<Shown> {
        self.opening = Some(key.to_string());
        let known = self.origins.iter().position(|(page, _)| page == key);
        // Back from a page it opened: it returns where it did before
        let returning = self
            .current_key
            .as_deref()
            .and_then(|previous| self.origin(previous))
            .is_some_and(|from| same(&from.url));
        match self.current.clone() {
            Some(previous) if !same(&previous.url) && !returning => {
                if let Some(index) = known {
                    self.origins.remove(index);
                }
                self.origins.push((key.to_string(), previous.clone()));
                if self.origins.len() > REMEMBERED_ORIGINS {
                    self.origins.remove(0);
                }
                Some(previous)
            }
            // Another route of the same page, back from a page it opened, or
            // nothing shown before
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

/// The URL of the page shown last.
pub fn current() -> Option<String> {
    PAGES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .current
        .as_ref()
        .map(|page| page.url.clone())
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
    fn back_from_a_page_it_opened_a_page_still_returns_where_it_was_opened_from() {
        let other = |url: &str| url.starts_with("/channels?channelId=UC2");
        let mut pages = Pages::default();
        pages.record("/search", "Search - MoosicBox");
        pages.came_from("UC1", channel);
        pages.record("/channels?channelId=UC1", "Blender - MoosicBox");

        // A channel its home page features, opened from it
        assert_eq!(
            pages.came_from("UC2", other),
            Some(shown("/channels?channelId=UC1", "Blender"))
        );
        pages.record("/channels?channelId=UC2", "Other - MoosicBox");

        // Back to the first: it still returns to the search, not the other
        assert_eq!(
            pages.came_from("UC1", channel),
            Some(shown("/search", "Search"))
        );
        pages.record("/channels?channelId=UC1&tab=VIDEOS", "Blender - MoosicBox");
        assert_eq!(
            pages.came_from("UC1", channel),
            Some(shown("/search", "Search"))
        );

        // A page without a key between them is where it was opened from
        pages.record("/videos?videoId=v1", "A Video - MoosicBox");
        assert_eq!(
            pages.came_from("UC2", other),
            Some(shown("/videos?videoId=v1", "A Video"))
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
