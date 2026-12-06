//! Removing artists, albums and tracks from the library.
//!
//! A library item's menu asks whether to remove it. Removing leaves its music
//! files on the server, and scans leave them out until they're let back in
//! from the hidden items page. Deleting the files too is a separate choice,
//! with a warning of its own.

#![allow(clippy::module_name_repetitions)]

use hyperchad::template::{Containers, container};
use moosicbox_library_models::{LibraryItemKind, api::ApiItemRemoval};
use moosicbox_music_models::id::Id;

use crate::{DialogChoice, albums::encode_query_value, confirm_dialog_with_details, hidden};

/// The route that asks whether to remove a library item (`GET`) and
/// removes it (`DELETE`).
pub const REMOVE_ROUTE: &str = "/library-items";

/// The route that lets a removed music file back into scans (`DELETE`).
pub const EXCLUDED_FILES_ROUTE: &str = "/excluded-files";

/// A library item to remove: its kind, ID and title.
#[derive(Debug, Clone, Copy)]
pub struct RemovedItem<'a> {
    /// The kind of item.
    pub kind: LibraryItemKind,
    /// The item's library ID.
    pub id: &'a Id,
    /// The item's title, for the dialogs.
    pub title: &'a str,
}

impl RemovedItem<'_> {
    /// The URL of the dialog that asks whether to remove the item, or with
    /// `delete_files` whether to delete its files too.
    #[must_use]
    pub fn confirm_url(&self, delete_files: bool) -> String {
        format!(
            "{}&title={}{}",
            self.query(),
            encode_query_value(self.title),
            if delete_files { "&files=true" } else { "" },
        )
    }

    /// The URL that removes the item with a `DELETE`, deleting its files too
    /// when `delete_files`.
    #[must_use]
    pub fn remove_url(&self, delete_files: bool) -> String {
        format!(
            "{}{}",
            self.query(),
            if delete_files { "&files=true" } else { "" },
        )
    }

    fn query(&self) -> String {
        format!(
            "{REMOVE_ROUTE}?kind={}&id={}",
            self.kind,
            encode_query_value(&self.id.to_string()),
        )
    }

    /// The item in a sentence, like `the album "Title"`.
    fn described(&self) -> String {
        let kind = match self.kind {
            LibraryItemKind::Artist => "artist",
            LibraryItemKind::Album => "album",
            LibraryItemKind::Track => "track",
        };
        format!("the {kind} \"{}\"", self.title)
    }

    /// The listing to go to once the item is removed, since its page, if
    /// open, shows nothing any more. A track is removed where it's listed.
    const fn listing(&self) -> Option<&'static str> {
        match self.kind {
            LibraryItemKind::Artist => Some("/artists"),
            LibraryItemKind::Album => Some("/albums"),
            LibraryItemKind::Track => None,
        }
    }

    /// The dialog choice that removes the item, labelled `label`.
    fn remove_choice<'a>(&self, label: &'a str, delete_files: bool) -> DialogChoice<'a> {
        let url = self.remove_url(delete_files);
        match self.listing() {
            Some(listing) => DialogChoice::DeleteThenGo(label, url, listing),
            None => DialogChoice::Delete(label, url),
        }
    }
}

/// "1 track" or "2 tracks", for `count` of `noun`.
fn counted(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

/// Renders the dialog that asks whether to remove `item`, which `removal`
/// says what it holds. When it has music files on the server, it offers to
/// delete them too, which asks again.
#[must_use]
pub fn confirm_removal(item: &RemovedItem<'_>, removal: &ApiItemRemoval) -> Containers {
    let holds = match item.kind {
        LibraryItemKind::Track => String::new(),
        LibraryItemKind::Artist | LibraryItemKind::Album => {
            format!(", with its {},", counted(removal.tracks, "track"))
        }
    };
    let files = if removal.files == 0 {
        String::new()
    } else {
        " Its music files stay on the server, and scans leave them out until you let them back in from Settings > Hidden.".to_string()
    };

    let mut choices = vec![DialogChoice::Dismiss("Cancel")];
    if removal.files > 0 {
        choices.push(DialogChoice::Get(
            "Delete files too…",
            item.confirm_url(true),
        ));
    }
    choices.push(item.remove_choice("Remove", false));

    confirm_dialog_with_details(
        &format!("Remove {} from your library?", item.described()),
        &format!(
            "This takes it{holds} out of your library and search. Playlists and liked tracks keep what they had.{files}"
        ),
        choices,
    )
}

/// Renders the dialog that warns before removing `item` and deleting its
/// music files from the server, which `removal` counts.
#[must_use]
pub fn confirm_file_deletion(item: &RemovedItem<'_>, removal: &ApiItemRemoval) -> Containers {
    let files = counted(removal.files, "music file");

    confirm_dialog_with_details(
        &format!("Delete {files} from the server?"),
        &format!(
            "This removes {} from your library and permanently deletes its {files} from the server's disk. It can't be undone. Folders, covers and other files stay.",
            item.described(),
        ),
        vec![
            DialogChoice::Dismiss("Cancel"),
            item.remove_choice("Delete files", true),
        ],
    )
}

/// What removing an item did, said in a sentence: whether its files were
/// deleted, and which couldn't be.
#[must_use]
pub fn removed_message(files_deleted: usize, files_not_deleted: usize) -> String {
    match (files_deleted, files_not_deleted) {
        (0, 0) => "Removed from your library.".to_string(),
        (deleted, 0) => format!(
            "Removed from your library, and deleted {}.",
            counted(deleted, "music file")
        ),
        (deleted, kept) => format!(
            "Removed from your library and deleted {}, but {} couldn't be deleted; scans leave {} out.",
            counted(deleted, "music file"),
            counted(kept, "file"),
            if kept == 1 { "it" } else { "them" },
        ),
    }
}

/// The URL that lets the removed music file at `path` back into scans with a
/// `DELETE`.
#[must_use]
pub fn include_file_url(path: &str) -> String {
    format!("{EXCLUDED_FILES_ROUTE}?path={}", encode_query_value(path))
}

/// Renders the music files removed from the library that scans leave out,
/// each with a button that lets it back in. Nothing renders when there are
/// none.
#[must_use]
pub fn excluded_files(paths: &[String]) -> Containers {
    container! {
        @if !paths.is_empty() {
            (hidden::section("Removed files", &container! {
                div color=#aaa {
                    "Music files of what you removed from your library stay on the server, and scans leave them out. Let one back in and the next scan adds it again."
                }
                @for path in paths {
                    div direction=row gap=10 align-items=center {
                        div flex=1 color=#ccc { (path) }
                        (hidden::undo_button("Let back in", &include_file_url(path)))
                    }
                }
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(markup: &Containers) -> String {
        markup.iter().map(ToString::to_string).collect()
    }

    fn album() -> RemovedItem<'static> {
        static ID: Id = Id::Number(3);
        RemovedItem {
            kind: LibraryItemKind::Album,
            id: &ID,
            title: "Record & Co",
        }
    }

    #[test_log::test]
    fn test_removing_asks_first_and_offers_deleting_files_separately() {
        let html = render(&confirm_removal(
            &album(),
            &ApiItemRemoval {
                tracks: 2,
                files: 2,
            },
        ));
        assert!(html.contains("Remove the album \"Record & Co\" from your library?"));
        assert!(html.contains("with its 2 tracks"));
        // Removing keeps the files, and goes back to the albums
        assert!(
            html.contains("hx-delete=\"/library-items?kind=ALBUM&amp;id=3\""),
            "{html}"
        );
        assert!(html.contains("Navigate") && html.contains("/albums"));
        // Deleting the files asks again
        assert!(html.contains(
            "hx-get=\"/library-items?kind=ALBUM&amp;id=3&amp;title=Record%20%26%20Co&amp;files=true\""
        ), "{html}");

        let html = render(&confirm_file_deletion(
            &album(),
            &ApiItemRemoval {
                tracks: 2,
                files: 2,
            },
        ));
        assert!(html.contains("Delete 2 music files from the server?"));
        assert!(html.contains("can't be undone"));
        assert!(html.contains("hx-delete=\"/library-items?kind=ALBUM&amp;id=3&amp;files=true\""));
    }

    #[test_log::test]
    fn test_items_without_files_on_the_server_have_none_to_delete() {
        let html = render(&confirm_removal(
            &album(),
            &ApiItemRemoval {
                tracks: 5,
                files: 0,
            },
        ));
        assert!(!html.contains("files=true"));
        assert!(!html.contains("Settings"));
    }

    #[test_log::test]
    fn test_a_removed_track_stays_where_it_was_listed() {
        let id = Id::Number(7);
        let track = RemovedItem {
            kind: LibraryItemKind::Track,
            id: &id,
            title: "Song",
        };
        let html = render(&confirm_removal(
            &track,
            &ApiItemRemoval {
                tracks: 1,
                files: 1,
            },
        ));
        assert!(!html.contains("with its"));
        assert!(!html.contains("Navigate"));
    }

    #[test_log::test]
    fn test_removed_messages_say_what_happened_to_the_files() {
        assert_eq!(removed_message(0, 0), "Removed from your library.");
        assert_eq!(
            removed_message(1, 0),
            "Removed from your library, and deleted 1 music file."
        );
        assert_eq!(
            removed_message(1, 2),
            "Removed from your library and deleted 1 music file, but 2 files couldn't be deleted; scans leave them out."
        );
    }

    #[test_log::test]
    fn test_removed_files_can_be_let_back_in() {
        assert_eq!(render(&excluded_files(&[])), "");

        let html = render(&excluded_files(&["/music/a b.flac".to_string()]));
        assert!(html.contains("/music/a b.flac"));
        assert!(
            html.contains("/excluded-files?path=%2Fmusic%2Fa%20b.flac"),
            "{html}"
        );
    }
}
