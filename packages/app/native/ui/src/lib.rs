//! `MoosicBox` native UI component library.
//!
//! This crate provides UI components and templates for rendering the `MoosicBox`
//! music player interface using the hyperchad templating system.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![allow(clippy::branches_sharing_code)]

pub mod albums;
pub mod artists;
pub mod audio_zones;
pub mod backups;
pub mod channels;
pub mod devices;
pub mod downloads;
pub mod formatting;
pub mod hidden;
pub mod lyrics;
pub mod media;
pub mod menus;
pub mod new_releases;
pub mod now_playing;
pub mod play_queue;
pub mod playback_quality;
pub mod playback_sessions;
pub mod playlists;
pub mod profile;
pub mod removal;
pub mod rights;
pub mod schedules;
pub mod search;
pub mod server;
pub mod settings;
pub mod setup;
pub mod signal_path;
pub mod spectrum;
pub mod state;
pub mod video_library;
pub mod video_page;
pub mod video_playlists;
#[cfg(feature = "youtube")]
pub mod youtube;

use formatting::TimeFormat;
use hyperchad::{
    actions::{ActionType, Key},
    template::{Containers, IntoActionEffect, container, if_responsive, if_ui_state},
    transformer::{
        Flex, Number,
        models::{ImageLoading, LayoutDirection, LayoutOverflow, SourceSet},
    },
};
use moosicbox_media_models::{ApiMediaItem, MediaRef, Playable as _};
use moosicbox_music_models::{API_SOURCES, ApiSource, TrackApiSource, id::Id};
use moosicbox_session_models::{ApiSession, ApiUpdateSession, RepeatMode};
use moosicbox_video_models::{
    ChannelRef, ChannelSort, ChannelTab, Chapter, Thumbnail, api::ApiVideo,
};
use play_queue::play_queue;
use playback_quality::PLAYBACK_QUALITY_ID;
use search::search;
use serde::{Deserialize, Serialize};
use state::State;

/// Height of the visualization canvas in pixels.
pub const VIZ_HEIGHT: u16 = 35;
/// Padding around the visualization canvas in pixels.
pub const VIZ_PADDING: u16 = 5;
/// Border size of the footer in pixels.
pub const FOOTER_BORDER_SIZE: u16 = 3;
/// Total height of the footer including visualization and padding.
pub const FOOTER_HEIGHT: u16 =
    PLAYER_ROW_HEIGHT + VIZ_HEIGHT + VIZ_PADDING * 2 + FOOTER_BORDER_SIZE;
/// Height of the player's row of controls, below the visualization.
const PLAYER_ROW_HEIGHT: u16 = 80;
/// Size of icons in the footer in pixels.
pub const FOOTER_ICON_SIZE: u16 = 25;
/// Size of the current album artwork in the player in pixels.
pub const CURRENT_ALBUM_SIZE: u16 = 56;

/// Artwork extent for the selected presentation.
pub const ALBUM_ART_SIZE: u16 = 200;

/// Dark background color used in the UI.
pub const DARK_BACKGROUND: &str = "#080a0b";
/// Standard background color used in the UI.
pub const BACKGROUND: &str = "#181a1b";
/// Color of secondary text, such as an album's artist and year under its title.
pub const MUTED_TEXT: &str = "#a0a0a0";

/// Constructs a path to a public image asset.
///
/// # Examples
///
/// ```
/// # use moosicbox_app_native_ui::public_img;
/// let icon_path = public_img!("icon128.png");
/// assert_eq!(icon_path, "/public/img/icon128.png");
/// ```
#[macro_export]
macro_rules! public_img {
    ($path:expr $(,)?) => {
        concat!("/public/img/", $path)
    };
}

/// A list of items (tracks and videos) the server keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum TrackList {
    /// A saved playlist.
    Playlist {
        /// The playlist's ID.
        id: u64,
    },
    /// The liked items.
    Liked,
}

/// Custom UI actions that can be triggered in the application.
///
/// Actions are serialized to JSON and sent to the frontend for execution.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Action {
    /// Requests the visualization canvas to refresh with current dimensions.
    RefreshVisualization,
    /// Reports the spectrum visualizer is shown, with its width or height
    /// in pixels as the value, so the app draws the playing audio's spectrum
    /// on it.
    ShowSpectrum {
        /// Which of the visualizer's sizes the value is.
        dimension: spectrum::Dimension,
    },
    /// Toggles between play and pause states.
    TogglePlayback,
    /// Skips to the previous track in the playlist.
    PreviousTrack,
    /// Skips to the next track in the playlist.
    NextTrack,
    /// Sets the playback volume.
    SetVolume,
    /// Mutes playback, or restores the volume from before muting.
    ToggleMute,
    /// Starts playback on the chosen playback target, moving the session there.
    PlayOnChosenTarget,
    /// Starts playback where the session was already playing.
    PlayOnSessionTarget,
    /// Seeks to a specific position in the current track as a percentage.
    SeekCurrentTrackPercent,
    /// Plays an album from the beginning.
    PlayAlbum {
        /// The album identifier.
        album_id: Id,
        /// The API source for the album.
        api_source: ApiSource,
        /// The specific version source to use.
        version_source: Option<TrackApiSource>,
        /// The desired sample rate in Hz.
        sample_rate: Option<u32>,
        /// The desired bit depth.
        bit_depth: Option<u8>,
    },
    /// Adds an album to the end of the current queue.
    AddAlbumToQueue {
        /// The album identifier.
        album_id: Id,
        /// The API source for the album.
        api_source: ApiSource,
        /// The specific version source to use.
        version_source: Option<TrackApiSource>,
        /// The desired sample rate in Hz.
        sample_rate: Option<u32>,
        /// The desired bit depth.
        bit_depth: Option<u8>,
    },
    /// Queues an album to play right after the current track.
    PlayAlbumNext {
        /// The album identifier.
        album_id: Id,
        /// The API source for the album.
        api_source: ApiSource,
        /// The specific version source to use.
        version_source: Option<TrackApiSource>,
        /// The desired sample rate in Hz.
        sample_rate: Option<u32>,
        /// The desired bit depth.
        bit_depth: Option<u8>,
    },
    /// Plays an album starting from a specific track.
    PlayAlbumStartingAtTrackId {
        /// The album identifier.
        album_id: Id,
        /// The track to start playback from.
        start_track_id: Id,
        /// The API source for the album.
        api_source: ApiSource,
        /// The specific version source to use.
        version_source: Option<TrackApiSource>,
        /// The desired sample rate in Hz.
        sample_rate: Option<u32>,
        /// The desired bit depth.
        bit_depth: Option<u8>,
    },
    /// Replaces the queue with an artist's albums and singles, shuffled when
    /// `shuffle`, and plays them.
    PlayArtist {
        /// The artist's ID.
        artist_id: Id,
        /// The source of the artist.
        api_source: ApiSource,
        /// Whether to shuffle the tracks.
        shuffle: bool,
    },
    /// Adds an artist's albums and singles to the queue, right after the
    /// current track when `next`.
    QueueArtist {
        /// The artist's ID.
        artist_id: Id,
        /// The source of the artist.
        api_source: ApiSource,
        /// Whether to queue them right after the current track.
        next: bool,
    },
    /// Plays a list of specific tracks.
    PlayTracks {
        /// The track identifiers to play.
        track_ids: Vec<Id>,
        /// The API source for the tracks.
        api_source: ApiSource,
    },
    /// Adds tracks to the queue, right after the current track when `next`.
    QueueTracks {
        /// The track identifiers to queue.
        track_ids: Vec<Id>,
        /// The API source for the tracks.
        api_source: ApiSource,
        /// Whether to queue them right after the current track.
        next: bool,
    },
    /// Replaces the queue with a saved track list, playing from the track at
    /// `position`.
    PlayTrackList {
        /// The track list.
        list: TrackList,
        /// The track to start from, counting from zero.
        position: u16,
    },
    /// Adds a saved track list's tracks to the queue, right after the current
    /// track when `next`.
    QueueTrackList {
        /// The track list.
        list: TrackList,
        /// Whether to queue them right after the current track.
        next: bool,
    },
    /// Plays a list of videos.
    PlayVideos {
        /// The videos.
        videos: ActionVideos,
    },
    /// Plays a video from `start` seconds in, like a chapter or a moment
    /// its description names: seeks there when it's the video playing,
    /// else plays `videos` (it first) from there.
    PlayVideoFrom {
        /// The video, first.
        videos: ActionVideos,
        /// Where to start, in seconds from the video's start.
        start: f64,
    },
    /// Adds videos to the queue, right after the current item when `next`.
    QueueVideos {
        /// The videos.
        videos: ActionVideos,
        /// Whether to queue them right after the current item.
        next: bool,
    },
    /// Replaces the queue with the videos of a channel's `tab` sorted as
    /// `sort` says (its latest videos without a tab), shuffled when
    /// `shuffle`, and plays them. The queue keeps loading the tab's next
    /// videos as it nears its end.
    PlayChannel {
        /// The channel's ID.
        channel_id: Id,
        /// The source of the channel.
        api_source: ApiSource,
        /// Whether to shuffle the videos.
        shuffle: bool,
        /// The tab whose videos play (its videos when `None`).
        #[serde(default)]
        tab: Option<ChannelTab>,
        /// How the tab is sorted (its own order when `None`).
        #[serde(default)]
        sort: Option<ChannelSort>,
    },
    /// Adds a channel's latest videos to the queue, right after the current
    /// item when `next`.
    QueueChannel {
        /// The channel's ID.
        channel_id: Id,
        /// The source of the channel.
        api_source: ApiSource,
        /// Whether to queue them right after the current item.
        next: bool,
    },
    /// Replaces the queue with a video playlist, playing from the video at
    /// `position`.
    PlayVideoPlaylist {
        /// The playlist's ID.
        playlist_id: Id,
        /// The source of the playlist.
        api_source: ApiSource,
        /// The video to start from, counting from zero.
        position: u16,
    },
    /// Adds a video playlist's videos to the queue, right after the current
    /// item when `next`.
    QueueVideoPlaylist {
        /// The playlist's ID.
        playlist_id: Id,
        /// The source of the playlist.
        api_source: ApiSource,
        /// Whether to queue them right after the current item.
        next: bool,
    },
    /// Downloads what `query` names, as posting it to the downloads route
    /// does (`/download?<query>`), and shows the answer: the toast saying
    /// what's downloading and its download controls.
    ///
    /// Unlike a request from the button, the answer shows whatever became
    /// of the button meanwhile: a download that starts (or fails) at once
    /// redraws its controls, that button among them, before the answer
    /// arrives.
    Download {
        /// The downloads route's query (`source=..&videoId=..`).
        query: String,
    },
    /// Opens a video's menu.
    ShowVideoMenu {
        /// The video's ID.
        video_id: Id,
        /// The video's source.
        api_source: ApiSource,
    },
    /// Opens a track's menu.
    ShowTrackMenu {
        /// The track's ID.
        track_id: Id,
        /// The track's source.
        api_source: ApiSource,
    },
    /// Opens an album's menu.
    ShowAlbumMenu {
        /// The album's ID.
        album_id: Id,
        /// The album's source.
        api_source: ApiSource,
    },
    /// Opens an artist's menu.
    ShowArtistMenu {
        /// The artist's ID.
        artist_id: Id,
        /// The artist's source.
        api_source: ApiSource,
    },
    /// Moves the queue track that was dropped here, named by the event value
    /// (its [`play_queue::queue_item_id`]), to `to`.
    DropInQueue {
        /// The index the track moves to.
        to: u16,
    },
    /// Moves the track at `from` in the queue to `to`.
    MoveInQueue {
        /// The track's index in the queue.
        from: u16,
        /// Its new index.
        to: u16,
        /// The track, in case the queue changed meanwhile.
        item: MediaRef,
    },
    /// Moves the playlist track that was dropped here, named by the event
    /// value (its [`playlists::playlist_track_id`]), to `to`.
    DropInPlaylist {
        /// The playlist's ID.
        playlist_id: u64,
        /// The position the track moves to.
        to: u16,
    },
    /// Moves the track at `from` in a saved playlist to `to`.
    MoveInPlaylist {
        /// The playlist's ID.
        playlist_id: u64,
        /// The track's position in the playlist.
        from: u16,
        /// Its new position.
        to: u16,
    },
    /// Plays the queue from the track at `position`.
    PlayQueuePosition {
        /// The track's index in the queue.
        position: u16,
        /// The track, in case the queue changed meanwhile.
        item: MediaRef,
    },
    /// Removes the track at `position` from the queue.
    RemoveFromQueue {
        /// The track's index in the queue.
        position: u16,
        /// The track, in case the queue changed meanwhile.
        item: MediaRef,
    },
    /// Clears the queue, keeping only the current track.
    ClearQueue,
    /// Shuffles the tracks after the current one.
    ShuffleQueue,
    /// Turns shuffle on (the tracks after the current one play in random
    /// order) or off (they go back to their order).
    ToggleShuffle,
    /// Cycles how the session repeats: off, all, one.
    CycleRepeat,
}

/// The videos a play or queue action acts on.
///
/// A page that shows a video has it already, so its actions carry it
/// ([`ActionVideos::Videos`]) and playing it asks the server nothing more:
/// the stream is resolved when it plays. Only an action that knows nothing
/// but ids ([`ActionVideos::Ids`]) looks them up, all in one request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ActionVideos {
    /// The videos themselves, as the queue keeps them (see
    /// [`ActionVideos::of`]).
    Videos {
        /// The videos.
        videos: Vec<ApiVideo>,
    },
    /// The ids of videos of one source.
    Ids {
        /// The videos' ids.
        video_ids: Vec<Id>,
        /// Their source.
        api_source: ApiSource,
    },
}

impl ActionVideos {
    /// `videos` as an action carries them: without what playing and the
    /// queue don't use, which would make every action on a page of videos
    /// long. That's their descriptions and tags, and their (and their
    /// channels' and chapters') image URLs: the server serves every image by
    /// the item's id, and the app never loads a source's images itself. A
    /// video keeps its best thumbnail's size without its URL, to say it has
    /// one, so the queue, the player, and the OS media session show its
    /// artwork from the server ([`Playable::artwork`]).
    ///
    /// [`Playable::artwork`]: moosicbox_media_models::Playable::artwork
    #[must_use]
    pub fn of<'a>(videos: impl IntoIterator<Item = &'a ApiVideo>) -> Self {
        Self::Videos {
            videos: videos
                .into_iter()
                .map(|video| ApiVideo {
                    description: None,
                    keywords: vec![],
                    thumbnails: video
                        .thumbnail()
                        .map(|thumbnail| Thumbnail {
                            url: String::new(),
                            ..thumbnail.clone()
                        })
                        .into_iter()
                        .collect(),
                    channel: video.channel.as_ref().map(|channel| ChannelRef {
                        thumbnails: vec![],
                        ..channel.clone()
                    }),
                    chapters: video
                        .chapters
                        .iter()
                        .map(|chapter| Chapter {
                            thumbnails: vec![],
                            ..chapter.clone()
                        })
                        .collect(),
                    ..video.clone()
                })
                .collect(),
        }
    }

    /// The videos with `video_ids` on `api_source`, to look up.
    #[must_use]
    pub const fn ids(video_ids: Vec<Id>, api_source: ApiSource) -> Self {
        Self::Ids {
            video_ids,
            api_source,
        }
    }

    /// Which video is first, if there are any.
    #[must_use]
    pub fn first(&self) -> Option<moosicbox_media_models::MediaRef> {
        match self {
            Self::Videos { videos } => videos
                .first()
                .map(moosicbox_media_models::Playable::media_ref),
            Self::Ids {
                video_ids,
                api_source,
            } => video_ids
                .first()
                .map(|id| moosicbox_media_models::MediaRef::video(id.clone(), api_source)),
        }
    }
}

impl From<&ApiVideo> for ActionVideos {
    fn from(video: &ApiVideo) -> Self {
        Self::of([video])
    }
}

impl IntoActionEffect for Action {
    fn into_action_effect(self) -> hyperchad::actions::ActionEffect {
        ActionType::Custom {
            action: self.to_string(),
        }
        .into()
    }
}

impl From<Action> for hyperchad::actions::Action {
    fn from(value: Action) -> Self {
        ActionType::Custom {
            action: value.to_string(),
        }
        .into()
    }
}

impl From<Action> for ActionType {
    fn from(value: Action) -> Self {
        Self::Custom {
            action: value.to_string(),
        }
    }
}

impl std::fmt::Display for Action {
    /// # Panics
    ///
    /// * Panics if the action cannot be serialized to JSON
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&serde_json::to_string(self).unwrap())
    }
}

impl TryFrom<String> for Action {
    type Error = serde_json::Error;

    /// # Errors
    ///
    /// * Returns an error if the string is not valid JSON or does not match the `Action` schema
    fn try_from(value: String) -> Result<Self, Self::Error> {
        serde_json::from_str(&value)
    }
}

impl TryFrom<&String> for Action {
    type Error = serde_json::Error;

    /// # Errors
    ///
    /// * Returns an error if the string is not valid JSON or does not match the `Action` schema
    fn try_from(value: &String) -> Result<Self, Self::Error> {
        serde_json::from_str(value)
    }
}

impl core::str::FromStr for Action {
    type Err = serde_json::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.try_into()
    }
}

impl<'a> TryFrom<&'a str> for Action {
    type Error = serde_json::Error;

    /// # Errors
    ///
    /// * Returns an error if the string is not valid JSON or does not match the `Action` schema
    fn try_from(value: &'a str) -> Result<Self, Self::Error> {
        serde_json::from_str(value)
    }
}

/// The breakpoint below which the sidebar gives way to a drawer opened from
/// a menu button.
pub const NARROW: &str = "narrow";
/// The widest viewport, in pixels, that is [`NARROW`].
pub const NARROW_MAX_WIDTH: u16 = 700;
/// The UI state holding whether the sidebar is [`SIDEBAR_EXPANDED`] or
/// [`SIDEBAR_COLLAPSED`] to a rail of icons.
pub const SIDEBAR_STATE: &str = "sidebar";
/// The [`SIDEBAR_STATE`] of a sidebar showing its labels.
pub const SIDEBAR_EXPANDED: &str = "expanded";
/// The [`SIDEBAR_STATE`] of a sidebar collapsed to a rail of icons.
pub const SIDEBAR_COLLAPSED: &str = "collapsed";
/// The UI state holding the side the drawer opens from on narrow screens:
/// a [`NavigationSide::ui_state`].
///
/// [`NavigationSide::ui_state`]: moosicbox_app_models::NavigationSide::ui_state
pub const NAVIGATION_SIDE_STATE: &str = "navigation-side";
/// Where the sidebar's collapsed state and the drawer's side are saved.
pub const NAVIGATION_SETTINGS_ROUTE: &str = "/settings/navigation";
/// DOM element ID of the navigation drawer on narrow screens.
pub const NAVIGATION_DRAWER_ID: &str = "navigation-drawer";

use moosicbox_app_models::NavigationSide;

const SIDEBAR_WIDTH: i32 = 260;
const RAIL_WIDTH: i32 = 64;

/// Renders the sidebar navigation menu: the full sidebar, or a rail of icons
/// while collapsed. On narrow screens it gives way to
/// [`navigation_drawer`].
#[must_use]
pub fn sidebar_navigation(state: &State) -> Containers {
    container! {
        aside
            width=(if_ui_state(SIDEBAR_STATE, SIDEBAR_COLLAPSED).then::<i32>(RAIL_WIDTH).or_else(SIDEBAR_WIDTH))
            hidden=(if_responsive(NARROW).then::<bool>(true))
            height=100%
            overflow-y=auto
            background=(DARK_BACKGROUND)
        {
            (navigation(state, true))
        }
    }
}

/// Renders the navigation drawer for narrow screens.
///
/// It's hidden until the menu button in [`narrow_header`] opens it over the
/// content, from the side [`NAVIGATION_SIDE_STATE`] names, with the rest of
/// the screen dimmed. Choosing a page or tapping the dimmed part closes it.
#[must_use]
pub fn navigation_drawer(state: &State) -> Containers {
    let close = ActionType::hide_by_id(NAVIGATION_DRAWER_ID);
    container! {
        div
            id=(NAVIGATION_DRAWER_ID)
            position=fixed
            top=0
            left=0
            width=100%
            height=100%
            direction=row
            visibility=hidden
        {
            div
                flex=1
                background="#000000aa"
                hidden=(if_ui_state(NAVIGATION_SIDE_STATE, NavigationSide::Right.ui_state()).then::<bool>(false).or_else(true))
                fx-click=(close.clone())
            {}
            div width=calc(min(300, 85%)) height=100% overflow-y=auto background=(DARK_BACKGROUND) {
                (navigation(state, false))
            }
            div
                flex=1
                background="#000000aa"
                hidden=(if_ui_state(NAVIGATION_SIDE_STATE, NavigationSide::Right.ui_state()).then::<bool>(true))
                fx-click=(close)
            {}
        }
    }
}

/// Renders the bar along the top of narrow screens: the app's name, and the
/// button that opens [`navigation_drawer`] on the side it opens from.
#[must_use]
pub fn narrow_header() -> Containers {
    container! {
        div
            hidden=(if_responsive(NARROW).then::<bool>(false).or_else(true))
            direction=row
            align-items=center
            gap=10
            padding-left=15
            // Clear of the search button in the top right corner
            padding-right=80
            padding-y=10
            background=(DARK_BACKGROUND)
        {
            div hidden=(if_ui_state(NAVIGATION_SIDE_STATE, NavigationSide::Right.ui_state()).then::<bool>(true)) { (menu_button()) }
            anchor href="/" flex=1 direction=row align-items=center gap=8 {
                image width=28 height=28 src=(public_img!("icon128.png"));
                div font-size=18 font-weight=600 { "MoosicBox" }
            }
            div hidden=(if_ui_state(NAVIGATION_SIDE_STATE, NavigationSide::Right.ui_state()).then::<bool>(false).or_else(true)) { (menu_button()) }
        }
    }
}

fn menu_button() -> Containers {
    let size = 24;
    container! {
        button
            direction=row
            padding=6
            border-radius=6
            fx-click=(ActionType::show_by_id(NAVIGATION_DRAWER_ID))
        {
            image width=(size) height=(size) src=(public_img!("menu-white.svg"));
        }
    }
}

/// The navigation's content: in the sidebar (`rail`), collapsible to icons;
/// otherwise in the drawer, which closes when a page is chosen.
fn navigation(state: &State, rail: bool) -> Containers {
    let label = |content: Containers| -> Containers {
        if rail {
            container! { div hidden=(if_ui_state(SIDEBAR_STATE, SIDEBAR_COLLAPSED).then::<bool>(true)) { (content) } }
        } else {
            content
        }
    };
    let link = |href: &str, text: &str, icon: &str| nav_link(href, text, icon, rail);
    container! {
        div .navigation-bar padding-x=10 padding-y=20 gap=6 {
            @if rail {
                (rail_header())
            } @else {
                (drawer_header())
            }
            ul gap=2 {
                (link("/", "Home", public_img!("home-white.svg")))
                (link(new_releases::NEW_RELEASES_URL, "New Releases", public_img!("new-releases-white.svg")))
                (link(downloads::DOWNLOADS_URL, "Downloads", public_img!("download-white.svg")))
            }
            (label(container! {
                h2 .my-collection-header font-size=12 font-weight=600 color=(MUTED_TEXT) margin-top=10 padding-x=10 {
                    "My Collection"
                }
            }))
            ul gap=2 {
                (link("/albums", "Albums", public_img!("album-white.svg")))
                (link("/artists", "Artists", public_img!("artist-white.svg")))
                (link("/playlists", "Playlists", public_img!("playlist-white.svg")))
                (link(video_library::LIBRARY_VIDEOS_URL, "Videos", public_img!("video-white.svg")))
                (link("/liked-items", "Liked Tracks", public_img!("heart-white.svg")))
            }
            (label(container! {
                div padding-x=10 margin-top=10 {
                    @if rail {
                        (connection_indicator(&state.connection_status))
                    } @else {
                        (connection_indicator_in(DRAWER_CONNECTION_INDICATOR_ID, &state.connection_status))
                    }
                }
                (youtube_reconnect_banner(state, rail))
            }))
        }
    }
}

/// The sidebar's header: the app's name, settings, and the button that
/// collapses the sidebar to a rail of icons, which shows only the icon,
/// settings and the button that expands it again, stacked.
fn rail_header() -> Containers {
    let icon_size = 36;
    let size = 22;
    let save =
        |collapsed: bool| format!("{NAVIGATION_SETTINGS_ROUTE}?sidebarCollapsed={collapsed}");
    container! {
        div
            .navigation-bar-header
            direction=(if_ui_state(SIDEBAR_STATE, SIDEBAR_COLLAPSED).then::<LayoutDirection>(LayoutDirection::Column).or_else(LayoutDirection::Row))
            align-items=center
            gap=12
            padding-x=(if_ui_state(SIDEBAR_STATE, SIDEBAR_COLLAPSED).then::<i32>(0).or_else(10))
            margin-bottom=10
        {
            anchor href="/" direction=row align-items=center gap=6 height=(icon_size) {
                image width=(icon_size) height=(icon_size) src=(public_img!("icon128.png"));
                h1
                    .navigation-bar-header-home-link-text
                    font-size=18
                    hidden=(if_ui_state(SIDEBAR_STATE, SIDEBAR_COLLAPSED).then::<bool>(true))
                {
                    "MoosicBox"
                }
            }
            div
                flex=1
                direction=(if_ui_state(SIDEBAR_STATE, SIDEBAR_COLLAPSED).then::<LayoutDirection>(LayoutDirection::Column).or_else(LayoutDirection::Row))
                justify-content=end
                align-items=center
                gap=12
            {
                anchor href="/settings" direction=row width=(size) {
                    image width=(size) height=(size) src=(public_img!("settings-gear-white.svg"));
                }
                button
                    direction=row
                    width=(size)
                    hidden=(if_ui_state(SIDEBAR_STATE, SIDEBAR_COLLAPSED).then::<bool>(true))
                    hx-post=(save(true))
                    fx-click=(ActionType::set_ui_state(SIDEBAR_STATE, SIDEBAR_COLLAPSED))
                {
                    image width=(size) height=(size) src=(public_img!("chevron-left-white.svg"));
                }
                button
                    direction=row
                    width=(size)
                    hidden=(if_ui_state(SIDEBAR_STATE, SIDEBAR_COLLAPSED).then::<bool>(false).or_else(true))
                    hx-post=(save(false))
                    fx-click=(ActionType::set_ui_state(SIDEBAR_STATE, SIDEBAR_EXPANDED))
                {
                    image width=(size) height=(size) src=(public_img!("chevron-right-white.svg"));
                }
            }
        }
    }
}

/// The drawer's header: the app's name, settings, and the button that
/// closes the drawer.
fn drawer_header() -> Containers {
    let icon_size = 36;
    let size = 22;
    let close = ActionType::hide_by_id(NAVIGATION_DRAWER_ID);
    container! {
        div .navigation-bar-header direction=row align-items=center gap=8 padding-x=10 margin-bottom=10 {
            anchor href="/" direction=row align-items=center gap=6 height=(icon_size) fx-click=(close.clone()) {
                image width=(icon_size) height=(icon_size) src=(public_img!("icon128.png"));
                h1 font-size=18 { "MoosicBox" }
            }
            div flex=1 direction=row justify-content=end align-items=center gap=12 {
                anchor href="/settings" direction=row width=(size) fx-click=(close.clone()) {
                    image width=(size) height=(size) src=(public_img!("settings-gear-white.svg"));
                }
                button direction=row width=(size) fx-click=(close) {
                    image width=(size) height=(size) src=(public_img!("cross-white.svg"));
                }
            }
        }
    }
}

/// One of the navigation's links: an icon and a label in a row that lights
/// up while hovered. In the sidebar (`rail`) the label hides while it's
/// collapsed; in the drawer, choosing it closes the drawer.
fn nav_link(href: &str, label: &str, icon: &str, rail: bool) -> Containers {
    let icon_size = 20;
    let content = container! {
        image width=(icon_size) height=(icon_size) src=(icon);
        @if rail {
            div hidden=(if_ui_state(SIDEBAR_STATE, SIDEBAR_COLLAPSED).then::<bool>(true)) { (label) }
        } @else {
            (label)
        }
    };
    container! {
        li {
            @if rail {
                anchor
                    href=(href)
                    direction=row
                    align-items=center
                    gap=12
                    padding-x=12
                    padding-y=5
                    border-radius=6
                    font-weight=500
                    fx-hover=fx { set_background_self("#1f2224") }
                {
                    (content)
                }
            } @else {
                anchor
                    href=(href)
                    direction=row
                    align-items=center
                    gap=12
                    padding-x=12
                    padding-y=5
                    border-radius=6
                    font-weight=500
                    fx-hover=fx { set_background_self("#1f2224") }
                    fx-click=(ActionType::hide_by_id(NAVIGATION_DRAWER_ID))
                {
                    (content)
                }
            }
        }
    }
}

/// DOM element ID for the sidebar's connection status.
pub const CONNECTION_INDICATOR_ID: &str = "connection-indicator";

/// The color of `status`'s dot, and how it's put in a few words.
pub(crate) const fn connection_status_style(
    status: &moosicbox_app_models::ConnectionStatus,
) -> (&'static str, &'static str) {
    use moosicbox_app_models::ConnectionStatus;

    match status {
        ConnectionStatus::Ready => ("#4c4", "Connected"),
        ConnectionStatus::Connecting | ConnectionStatus::StartingBackend => ("#cc4", "Connecting…"),
        ConnectionStatus::Reconnecting { .. } => ("#cc4", "Reconnecting…"),
        ConnectionStatus::AuthenticationRequired => ("#c84", "Sign-in required"),
        ConnectionStatus::ProfileMissing { .. } => ("#c84", "Profile needed"),
        ConnectionStatus::Failed { .. } => ("#c44", "Can't reach the server"),
        ConnectionStatus::Unconfigured => ("#888", "No server"),
        ConnectionStatus::ShuttingDown => ("#888", "Disconnecting…"),
    }
}

/// A status dot in `color`.
pub(crate) fn status_dot(color: &str) -> Containers {
    let dot_size = 8;
    container! {
        div width=(dot_size) height=(dot_size) border-radius=(dot_size) background=(color) {}
    }
}

/// Where the app switches to its built-in server (`POST`), and offers to
/// when it has one (`GET`).
pub const BUILT_IN_SERVER_ROUTE: &str = "/connection/built-in";

/// Renders a button that switches to the server built into the app, when
/// it's `available`, or nothing.
#[must_use]
pub fn use_built_in_server(available: bool) -> Containers {
    container! {
        div {
            @if available {
                button hx-post=(BUILT_IN_SERVER_ROUTE) color=#8af { "Use built-in server" }
            }
        }
    }
}

/// Asks the app whether it has a built-in server to offer instead of one
/// it can't reach, and replaces itself with [`use_built_in_server`]. It has
/// no id, as the sidebar and the drawer each show one.
#[must_use]
pub fn use_built_in_server_loader() -> Containers {
    container! {
        div hx-get=(BUILT_IN_SERVER_ROUTE) hx-trigger="load" {}
    }
}

/// Renders the server connection's status as a colored dot and label, with
/// a retry button when the connection failed, and a way to the built-in
/// server when the app has one.
#[must_use]
pub fn connection_indicator(status: &moosicbox_app_models::ConnectionStatus) -> Containers {
    connection_indicator_in(CONNECTION_INDICATOR_ID, status)
}

/// DOM element ID for the navigation drawer's connection status.
pub const DRAWER_CONNECTION_INDICATOR_ID: &str = "drawer-connection-indicator";

/// Renders the connection's status in both the sidebar and the navigation
/// drawer, each updated in place by its id.
#[must_use]
pub fn connection_indicators(status: &moosicbox_app_models::ConnectionStatus) -> Containers {
    let mut indicators = connection_indicator(status);
    indicators.extend(connection_indicator_in(
        DRAWER_CONNECTION_INDICATOR_ID,
        status,
    ));
    indicators
}

/// Renders the connection's status (see [`connection_indicator`]) as `id`.
fn connection_indicator_in(
    id: &str,
    status: &moosicbox_app_models::ConnectionStatus,
) -> Containers {
    use moosicbox_app_models::ConnectionStatus;

    let (color, label) = connection_status_style(status);

    container! {
        div id=(id) direction=row gap=8 align-items=center color=#aaa {
            (status_dot(color))
            (label)
            @if matches!(status, ConnectionStatus::Failed { .. }) {
                button hx-post="/connection/reconnect" color=#8af { "Retry" }
                (use_built_in_server_loader())
            }
            @if matches!(status, ConnectionStatus::ProfileMissing { .. }) {
                anchor href="/settings" color=#8af { "Fix" }
            }
        }
    }
}

/// Renders the player control panel.
///
/// Includes visualization canvas, playback controls, current track information, and volume controls.
#[must_use]
pub fn player(state: &State) -> Containers {
    container! {
        div height=(FOOTER_HEIGHT) border-top=((FOOTER_BORDER_SIZE, "#222")) {
            (seek_bar())
            div height=(PLAYER_ROW_HEIGHT) direction=row {
                // Shrinks, cutting off a long title, rather than push the
                // controls off a narrow screen, where it takes the room the
                // fewer controls there leave
                div
                    flex=1
                    min-width=(if_responsive(NARROW).then::<i32>(0).or_else(i32::from(
                        PLAYING_WIDTH + signal_path::SIGNAL_PATH_DOT_SLOT_WIDTH,
                    )))
                    overflow-x=hidden
                    direction=row
                    align-items=center
                {
                    (player_current_item_from_state(state, CURRENT_ALBUM_SIZE))
                    // No room for it in a phone's player bar
                    div hidden=(if_responsive(NARROW).then::<bool>(true)) {
                        (signal_path::signal_path_dot_slot(is_playing(state)))
                    }
                }
                div
                    flex=(if_responsive(NARROW).then::<Flex>(Flex::initial()).or_else(2))
                    align-items=center
                    justify-content=center
                {
                    @let progress_size = 20;
                    (transport(state, true))
                    // The now playing page shows it on a phone
                    div
                        height=(progress_size)
                        margin-top=10
                        hidden=(if_responsive(NARROW).then::<bool>(true))
                    {
                        (player_current_progress_from_state(state))
                    }
                }
                div
                    flex=(if_responsive(NARROW).then::<Flex>(Flex::initial()).or_else(1))
                    direction=row
                    justify-content=end
                    align-items=center
                    padding-right=(if_responsive(NARROW).then::<i32>(8).or_else(20))
                {
                    // A phone's own buttons set its volume
                    div hidden=(if_responsive(NARROW).then::<bool>(true)) {
                        (volume(state, FOOTER_ICON_SIZE))
                    }
                    button
                        direction=row
                        align-items=center
                        gap=5
                        margin-left=10
                        hx-get="/audio-zones"
                        fx-click=fx { element_by_id(AUDIO_ZONES_ID).toggle_visibility() }
                    {
                        image
                            width=(FOOTER_ICON_SIZE)
                            height=(FOOTER_ICON_SIZE)
                            src=(public_img!("speaker-white.svg"));
                        // Too wide for a phone's player bar, which would
                        // push the page wider than the screen
                        div hidden=(if_responsive(NARROW).then::<bool>(true)) {
                            div id=(PLAYING_ON_ID) hx-get="/playing-on" hx-trigger="load" {}
                        }
                    }
                    // On a phone, the now playing page and the queue have
                    // room for these
                    div direction=row hidden=(if_responsive(NARROW).then::<bool>(true)) {
                        (playback_quality_button())
                    }
                    button
                        hidden=(if_responsive(NARROW).then::<bool>(true))
                        id=(PLAYBACK_SESSIONS_BUTTON_ID)
                        width=(FOOTER_ICON_SIZE)
                        height=(FOOTER_ICON_SIZE)
                        margin-left=10
                        hx-get="/playback-sessions"
                        fx-click=fx { element_by_id(PLAYBACK_SESSIONS_ID).toggle_visibility() }
                    {
                        image
                            width=(FOOTER_ICON_SIZE)
                            height=(FOOTER_ICON_SIZE)
                            src=(public_img!("sessions-white.svg"));
                    }
                    button
                        id=(PLAY_QUEUE_BUTTON_ID)
                        fx-click=fx { element_by_id(PLAY_QUEUE_ID).toggle_visibility() }
                        width=(FOOTER_ICON_SIZE)
                        height=(FOOTER_ICON_SIZE)
                        margin-left=10
                    {
                        image
                            width=(FOOTER_ICON_SIZE)
                            height=(FOOTER_ICON_SIZE)
                            src=(public_img!("playlist-white.svg"));
                    }
                }
            }
        }
    }
}

/// How wide the player bar shows what's playing: room for its artwork and
/// a title, artist and album of common length; a longer one is cut short
/// rather than pushing the controls past the window's edge.
const PLAYING_WIDTH: u16 = 320;

/// Whether the current session is playing.
fn is_playing(state: &State) -> bool {
    state.player.playback.as_ref().is_some_and(|x| x.playing)
}

/// Whether the current session is playing but waiting for audio: its track
/// is loading, or playback ran out of audio.
fn is_loading(state: &State) -> bool {
    state
        .player
        .playback
        .as_ref()
        .is_some_and(|x| x.playing && x.buffering)
}

/// Renders the visualization of the current track, which seeks where it's
/// clicked or dragged.
#[must_use]
pub fn seek_bar() -> Containers {
    container! {
        div height=(VIZ_HEIGHT) padding-y=(VIZ_PADDING) direction=row {
            canvas
                #visualization
                cursor=pointer
                width=100%
                height=(VIZ_HEIGHT)
                fx-click=fx {
                    invoke(
                        Action::SeekCurrentTrackPercent,
                        (get_mouse_x_self() / get_width_px_self()).clamp(0.0, 1.0)
                    )
                }
                fx-mouse-down=fx {
                    invoke(
                        Action::SeekCurrentTrackPercent,
                        (get_mouse_x_self() / get_width_px_self()).clamp(0.0, 1.0)
                    ).throttle(150)
                }
                fx-resize=fx { invoke(Action::RefreshVisualization, get_width_px_self()) }
                fx-immediate=fx { invoke(Action::RefreshVisualization, get_width_px_self()) }
            {}
        }
    }
}

/// Size of the transport buttons (previous, play/pause, next) in pixels.
const TRANSPORT_BUTTON_SIZE: u16 = 40;

/// Renders the shuffle, previous, play/pause, next and repeat buttons. The
/// space bar plays and pauses wherever they're shown.
#[must_use]
pub fn transport_controls(state: &State) -> Containers {
    transport(state, false)
}

/// Renders the transport buttons; in the player bar (`compact`), a narrow
/// screen has room for play/pause and next alone, and the now playing page
/// has the rest.
fn transport(state: &State, compact: bool) -> Containers {
    let shuffle = shuffle_button(state.player.playback.as_ref().is_some_and(|x| x.shuffle));
    let previous = transport_button(
        public_img!("previous-button-white.svg"),
        Action::PreviousTrack,
    );
    let repeat = repeat_button(state.player.playback.as_ref().map_or_default(|x| x.repeat));
    let wide_only = |button: Containers| -> Containers {
        if compact {
            container! { div direction=row hidden=(if_responsive(NARROW).then::<bool>(true)) { (button) } }
        } else {
            button
        }
    };
    container! {
        div
            height=(TRANSPORT_BUTTON_SIZE)
            direction=row
            justify-content=center
            fx-global-shortcut=fx {
                if get_event_value() == Key::Space {
                    invoke(Action::TogglePlayback, get_event_value());
                }
            }
        {
            (wide_only(shuffle))
            (wide_only(previous))
            (player_play_button_from_state(state))
            (transport_button(public_img!("next-button-white.svg"), Action::NextTrack))
            (wide_only(repeat))
        }
    }
}

/// Renders a round transport button showing `icon`.
fn transport_button(icon: &str, action: Action) -> Containers {
    let icon_size = 18;

    container! {
        button
            width=(TRANSPORT_BUTTON_SIZE)
            height=(TRANSPORT_BUTTON_SIZE)
            margin-x=5
            direction=row
            justify-content=center
            align-items=center
            background=(BACKGROUND)
            border-radius=100%
            fx-click=(action)
        {
            image width=(icon_size) height=(icon_size) src=(icon);
        }
    }
}

/// Renders the button that opens the playback quality choices.
#[must_use]
pub fn playback_quality_button() -> Containers {
    container! {
        button
            width=(FOOTER_ICON_SIZE)
            height=(FOOTER_ICON_SIZE)
            margin-left=10
            hx-get="/playback-quality"
            fx-click=fx { element_by_id(PLAYBACK_QUALITY_ID).toggle_visibility() }
        {
            image
                width=(FOOTER_ICON_SIZE)
                height=(FOOTER_ICON_SIZE)
                src=(public_img!("more-options-white.svg"));
        }
    }
}

/// DOM element ID for the volume slider container.
pub const VOLUME_SLIDER_CONTAINER_ID: &str = "volume-slider-container";
/// DOM element ID for the volume slider.
pub const VOLUME_SLIDER_ID: &str = "volume-slider";
/// DOM element ID for the volume slider value container.
pub const VOLUME_SLIDER_VALUE_CONTAINER_ID: &str = "volume-slider-value-container";
/// DOM element ID for the volume slider value display.
pub const VOLUME_SLIDER_VALUE_ID: &str = "volume-slider-value";

/// Renders the volume control button with hover-activated slider.
///
/// Returns a container with a speaker icon button that reveals a vertical volume slider on hover.
#[must_use]
pub fn volume(state: &State, size: u16) -> Containers {
    let volume_percent = state.player.playback.as_ref().map_or(1.0, |x| x.volume);
    container! {
        div
            id=(VOLUME_SLIDER_CONTAINER_ID)
            width=(size)
            height=(size)
            position=relative
            fx-hover=fx { element_by_id(VOLUME_SLIDER_ID).show().delay_off(400) }
        {
            (mute_button(size, volume_percent))
            (volume_slider(size, volume_percent))
        }
    }
}

/// DOM element ID for the shuffle button.
pub const SHUFFLE_BUTTON_ID: &str = "shuffle-button";

/// Renders the button that turns shuffle on or off, dimmed while it's off.
fn shuffle_button(shuffle: bool) -> Containers {
    mode_button(
        SHUFFLE_BUTTON_ID,
        public_img!("shuffle-white.svg"),
        shuffle,
        Action::ToggleShuffle,
    )
}

/// DOM element ID for the repeat button.
pub const REPEAT_BUTTON_ID: &str = "repeat-button";

/// Renders the button that cycles how the session repeats, showing the
/// current mode: dimmed when off, a "1" when repeating one track.
fn repeat_button(repeat: RepeatMode) -> Containers {
    mode_button(
        REPEAT_BUTTON_ID,
        if repeat == RepeatMode::One {
            public_img!("repeat-one-white.svg")
        } else {
            public_img!("repeat-white.svg")
        },
        repeat != RepeatMode::Off,
        Action::CycleRepeat,
    )
}

/// Renders a small player button for a playback mode, dimmed while the mode
/// is off.
fn mode_button(id: &str, icon: &str, on: bool, action: Action) -> Containers {
    let icon_size = 18;

    container! {
        button
            id=(id)
            width=(icon_size + 12)
            height=(icon_size + 12)
            margin-x=5
            direction=row
            justify-content=center
            align-items=center
            opacity=[(!on).then_some(0.5)]
            fx-click=(action)
        {
            image width=(icon_size) height=(icon_size) src=(icon);
        }
    }
}

/// DOM element ID for the mute button.
pub const MUTE_BUTTON_ID: &str = "mute-button";

/// Renders the speaker button that mutes playback, or restores the volume,
/// showing whether playback is muted.
fn mute_button(size: u16, volume_percent: f64) -> Containers {
    container! {
        button .also-shows id=(MUTE_BUTTON_ID) fx-click=(Action::ToggleMute) {
            image
                width=(size)
                height=(size)
                src=(if volume_percent > 0.0 {
                    public_img!("audio-white.svg")
                } else {
                    public_img!("audio-off-white.svg")
                });
        }
    }
}

/// Renders the vertical volume slider control.
///
/// Displays an interactive vertical slider that updates volume on mouse interaction.
fn volume_slider(size: u16, volume_percent: f64) -> Containers {
    container! {
        div
            id=(VOLUME_SLIDER_ID)
            visibility=hidden
            width=30
            height=130
            padding-y=15
            position=absolute
            bottom=(size)
            left=0
            margin-y=5
            align-items=center
            justify-content=center
            border-radius=30
            background=(BACKGROUND)
            cursor=pointer
            fx-mouse-down=fx {
                let element = element_by_id(VOLUME_SLIDER_VALUE_CONTAINER_ID);
                invoke(
                    Action::SetVolume,
                    ((element.get_height_px() - element.get_mouse_y()) / element.get_height_px())
                        .clamp(0.0, 1.0)
                ).throttle(30)
            }
            fx-hover=fx { show_self().delay_off(400) }
        {
            div
                id=(VOLUME_SLIDER_VALUE_CONTAINER_ID)
                position=relative
                width=3
                height=100%
                border-radius=30
                background=#444
            {
                (volume_slider_value(size, volume_percent))
            }
        }
    }
}

/// Renders the visual indicator for the current volume level.
///
/// Shows a filled bar within the volume slider representing the current volume percentage.
fn volume_slider_value(size: u16, volume_percent: f64) -> Containers {
    container! {
        div
            id=(VOLUME_SLIDER_VALUE_ID)
            position=absolute
            bottom=0
            left=0
            width=100%
            height=(volume_percent * 100.0)%
            border-radius=30
            background=#fff
        {
            div position=relative {
                @let slider_top_width = f32::from(size) / 2.5;
                div
                    position=absolute
                    top=0
                    left=calc(50% - slider_top_width / 2.0)
                    width=(slider_top_width)
                    height=3
                    border-radius=30
                    background=#fff
                {}
            }
        }
    }
}

/// Renders the play/pause button with the appropriate icon.
///
/// Displays a pause icon when playing, or a play icon when paused.
fn player_play_button(playing: bool) -> Containers {
    container! {
        button
            #player-play-button
            width=(TRANSPORT_BUTTON_SIZE)
            height=(TRANSPORT_BUTTON_SIZE)
            margin-x=5
            direction=row
            justify-content=center
            align-items=center
            background=(BACKGROUND)
            border-radius=100%
            fx-click=(Action::TogglePlayback)
        {
            @let icon_size = 16;
            image
                width=(icon_size)
                height=(icon_size)
                src=(
                    if playing {
                        public_img!("pause-button-white.svg")
                    } else {
                        public_img!("play-button-white.svg")
                    }
                );
        }
    }
}

/// Renders the play/pause button based on current playback state.
///
/// Extracts the playing state from the application state and renders the appropriate button.
fn player_play_button_from_state(state: &State) -> Containers {
    state.player.playback.as_ref().map_or_else(
        || player_play_button(false),
        |playback| player_play_button(playback.playing),
    )
}

/// Renders what's playing: its artwork (opening the now playing page), its
/// title, its subtitle (a track's artist, a video's channel), and what it
/// plays from (a track's album, a video's channel), each linking to its page.
fn player_current_item(host: &str, item: &ApiMediaItem, size: u16) -> Containers {
    let title_url = media::item_page_url(item);
    let subtitle_url = media::subtitle_page_url(item);

    container! {
        div
            #player-current-playing
            width=(if_responsive(NARROW).then::<Number>(Number::IntegerPercent(100)).or_else(i32::from(PLAYING_WIDTH)))
            direction=row
            align-items=center
            overflow-x=hidden
            overflow-y=hidden
        {
            anchor
                href=(now_playing::NOW_PLAYING_URL)
                direction=row
                width=(size)
                height=(size)
                margin-x=12
            {
                (media::artwork_img(host, item, size))
            }
            // Takes the room beside the artwork and no more, so its lines
            // are cut short there rather than squeezing the artwork
            div flex=1 justify-content=center gap=2 white-space=preserve overflow-x=hidden {
                div font-weight=600 {
                    (one_line(&media::inline_link(item.title(), title_url.as_deref())))
                }
                div color=(MUTED_TEXT) font-size=13 {
                    (one_line(&media::inline_link(item.subtitle().unwrap_or_default(), subtitle_url.as_deref())))
                    @if let Some((name, url)) = media::playing_from(item) {
                        // Two lines are all a phone's player bar has room for
                        div hidden=(if_responsive(NARROW).then::<bool>(true)) {
                            (one_line(&container! { "Playing from: " anchor href=(url) { (name) } }))
                        }
                    }
                }
            }
        }
    }
}

/// `content` on one line, cut short with "…" when it's longer than the
/// room it has.
fn one_line(content: &Containers) -> Containers {
    container! {
        div overflow-x=hidden white-space=preserve text-overflow=ellipsis { (content) }
    }
}

/// What's playing, when there's a connection to play it from.
fn current_item(state: &State) -> Option<(&str, &ApiMediaItem)> {
    let connection = state.connection.as_ref()?;
    let item = state
        .player
        .playback
        .as_ref()
        .and_then(state::PlaybackState::current_item)?;
    Some((&connection.api_url, item))
}

/// Renders what's playing from application state.
fn player_current_item_from_state(state: &State, size: u16) -> Containers {
    if let Some((host, item)) = current_item(state) {
        return player_current_item(host, item, size);
    }

    container! {
        div #player-current-playing flex=1 direction=row {}
    }
}

/// The most characters of a chapter's title the progress line shows, so it
/// stays on one line under the player's controls.
const MAX_CHAPTER_CHARS: usize = 40;

/// `text` cut to at most `max` characters, ending in "…" when it's cut.
#[must_use]
pub fn shortened(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let kept = text.chars().take(max.saturating_sub(1)).collect::<String>();
    format!("{}…", kept.trim_end())
}

/// Renders the current playback progress indicator.
///
/// Displays the current seek position and `item`'s duration in a formatted
/// time display, the chapter a video is in, and says so while the item is
/// `loading`.
fn player_current_progress(progress: f64, item: &ApiMediaItem, loading: bool) -> Containers {
    let chapter = item
        .as_video()
        .and_then(|video| video.chapter_at(progress))
        .map(|chapter| shortened(&chapter.title, MAX_CHAPTER_CHARS));

    container! {
        div #player-current-progress {
            (progress.into_formatted()) " / " (item.duration().into_formatted())
            @if let Some(chapter) = chapter {
                span #player-current-chapter color=#ccc { " · " (chapter) }
            }
            @if loading {
                span color=#aaa { " · Loading…" }
            }
        }
    }
}

/// Renders the current playback progress from application state.
///
/// Extracts the current seek position and the current item from state and
/// displays them.
#[must_use]
pub fn player_current_progress_from_state(state: &State) -> Containers {
    if let Some(playback) = &state.player.playback
        && let Some(item) = playback.current_item()
    {
        return player_current_progress(playback.seek, item, is_loading(state));
    }

    container! {
        div #player-current-progress {}
    }
}

/// Renders UI updates when a playback session changes.
///
/// Returns partial DOM updates for the current item, play/pause button,
/// progress indicator, and volume slider based on what changed in the session.
#[must_use]
pub fn session_updated(
    state: &State,
    update: &ApiUpdateSession,
    session: &ApiSession,
) -> Containers {
    let mut partials = vec![];

    if update.position.is_some() || update.playlist.is_some() {
        log::debug!("session_updated: position or playlist updated");
        let item = session
            .playlist
            .items
            .get(usize::from(session.position.unwrap_or(0)));

        if let Some(connection) = &state.connection {
            log::debug!("session_updated: rendering current playing");
            partials.extend(item.map_or_else(
                || container! { div #player-current-playing flex=1 direction=row {} },
                |item| player_current_item(&connection.api_url, item, CURRENT_ALBUM_SIZE),
            ));
        }

        partials.extend(play_queue::play_queue_content(state));
    }
    let sets_playing = update.sets_playing();
    if let Some(playing) = sets_playing {
        log::debug!("session_updated: rendering play button");
        partials.extend(player_play_button(playing));
    }
    if update.seek.is_some() || sets_playing.is_some() || update.buffering.is_some() {
        // The state's item, which knows a video's chapters even when the
        // queue doesn't
        let item = state
            .player
            .playback
            .as_ref()
            .filter(|playback| playback.session_id == session.session_id)
            .and_then(state::PlaybackState::current_item)
            .or_else(|| {
                session
                    .playlist
                    .items
                    .get(usize::from(session.position.unwrap_or(0)))
            });

        if let Some(item) = item {
            log::debug!("session_updated: rendering current progress");
            let seek = update.seek.or(session.seek).unwrap_or_default();
            partials.extend(player_current_progress(seek, item, is_loading(state)));
        } else {
            partials.extend(container! { div #player-current-progress {} });
        }
    }
    if let Some(repeat) = update.repeat {
        partials.extend(repeat_button(repeat));
    }
    if let Some(shuffle) = &update.shuffle {
        partials.extend(shuffle_button(shuffle.is_on()));
    }

    if let Some(volume) = update.volume {
        log::debug!("session_updated: rendering volume");
        partials.extend(mute_button(FOOTER_ICON_SIZE, volume));
        partials.extend(volume_slider_value(FOOTER_ICON_SIZE, volume));
    }

    partials
}

/// Renders the player once there's no session: nothing playing, and nothing
/// queued.
#[must_use]
pub fn player_emptied(state: &State) -> Containers {
    let playback = state.player.playback.as_ref();
    let volume = playback.map_or(1.0, |x| x.volume);

    [
        player_current_item_from_state(state, CURRENT_ALBUM_SIZE),
        player_play_button_from_state(state),
        player_current_progress_from_state(state),
        repeat_button(playback.map_or_default(|x| x.repeat)),
        shuffle_button(playback.is_some_and(|x| x.shuffle)),
        mute_button(FOOTER_ICON_SIZE, volume),
        volume_slider_value(FOOTER_ICON_SIZE, volume),
        play_queue::play_queue_content(state),
        now_playing::now_playing_track(state),
        lyrics::lyrics_slot(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Renders the footer section containing the player controls.
#[must_use]
pub fn footer(state: &State) -> Containers {
    container! {
        footer height=(FOOTER_HEIGHT) background=(DARK_BACKGROUND) {
            (player(state))
        }
    }
}

/// Renders the main content area wrapper.
///
/// Wraps the provided slot content in a scrollable main element.
#[must_use]
pub fn main(slot: &Containers) -> Containers {
    container! {
        main .main-content overflow-y=auto flex=1 {
            (narrow_header())
            (slot)
        }
    }
}

/// Renders `status` in place of content the server couldn't provide yet, and
/// asks `url` for that content again shortly, so it comes in by itself once
/// the server is back.
#[must_use]
pub fn retry_when_ready(status: &moosicbox_app_models::ConnectionStatus, url: &str) -> Containers {
    container! {
        div hx-get=(url) hx-trigger="load delay:2s" { (connection_status_content(status)) }
    }
}

/// Returns intentional UI content for a connection lifecycle state that is not ready.
#[must_use]
pub fn connection_status_content(
    status: &moosicbox_app_models::ConnectionStatus,
) -> hyperchad::template::Containers {
    use moosicbox_app_models::ConnectionStatus;

    let message = match status {
        ConnectionStatus::Unconfigured => "Configure a server connection in Settings".to_string(),
        ConnectionStatus::StartingBackend => "Starting bundled server…".to_string(),
        ConnectionStatus::Connecting => "Connecting to server…".to_string(),
        ConnectionStatus::Ready => "Server connection is ready".to_string(),
        ConnectionStatus::Reconnecting { .. } => "Reconnecting to server…".to_string(),
        ConnectionStatus::AuthenticationRequired => "Server authentication required".to_string(),
        ConnectionStatus::ProfileMissing { profile, .. } => {
            format!("The server doesn't have a profile named \"{profile}\" yet")
        }
        ConnectionStatus::Failed { .. } => "Unable to connect to server".to_string(),
        ConnectionStatus::ShuttingDown => "Shutting down…".to_string(),
    };
    container! { (message) }
}

/// Renders the home page: the connection status until the server is ready,
/// and the most recently added albums.
#[must_use]
pub fn home(state: &State) -> Containers {
    let content = container! {
        div padding-x=30 padding-y=15 gap=15 {
            // Gapless, so the prompt takes no room until it's shown
            div {
                (home_status(
                    &state.connection_status,
                    state.connection.as_ref().map(|connection| connection.name.as_str()),
                    true,
                ))
                (profile::profile_prompt_loader())
            }
            h1 { "Recently Played" }
            (album_shelf(RECENTLY_PLAYED_ID, &recently_played_loader(false)))
            h1 { "Recently Added" }
            (album_shelf(RECENTLY_ADDED_ID, &recently_added_loader(false)))
        }
    };

    page(state, &content)
}

/// DOM element ID for the home page's connection status.
pub const HOME_STATUS_ID: &str = "home-status";

/// Renders the home page's connection status, with a way into setup.
///
/// The status shows until the server is ready, and the way into setup shows
/// when no server is configured. A `server` that can't be reached is named,
/// with a way to the built-in server when the app has one. The home page
/// can be rendered ahead of time, so with `refresh` the status reloads
/// itself once the page loads.
#[must_use]
pub fn home_status(
    status: &moosicbox_app_models::ConnectionStatus,
    server: Option<&str>,
    refresh: bool,
) -> Containers {
    use moosicbox_app_models::ConnectionStatus;

    // A missing profile shows the profile prompt instead
    let content = container! {
        @match (status, server) {
            (ConnectionStatus::Failed { .. }, Some(server)) => {
                div direction=row gap=10 align-items=center color=#aaa {
                    (format!("Can't reach {server}"))
                    (use_built_in_server_loader())
                }
            }
            (ConnectionStatus::Ready | ConnectionStatus::ProfileMissing { .. }, _) => {}
            _ => {
                div color=#aaa { (connection_status_content(status)) }
            }
        }
        @if matches!(status, ConnectionStatus::Unconfigured) {
            div direction=row {
                anchor
                    href="/setup"
                    border-radius=5
                    background=#fff
                    color=#000
                    padding-x=15
                    padding-y=8
                {
                    "Set up MoosicBox"
                }
            }
        }
    };

    if refresh {
        container! {
            div id=(HOME_STATUS_ID) gap=10 hx-get="/home/status" hx-trigger="load" { (content) }
        }
    } else {
        container! { div id=(HOME_STATUS_ID) gap=10 { (content) } }
    }
}

/// Renders a grid of album cards on the home page.
fn album_shelf(id: &str, albums: &Containers) -> Containers {
    container! {
        div
            id=(id)
            direction=row
            overflow-x=(LayoutOverflow::Wrap { grid: true })
            grid-cell-size=(ALBUM_ART_SIZE)
            gap=15
        {
            (albums)
        }
    }
}

/// DOM element ID for the home page's recently played albums.
pub const RECENTLY_PLAYED_ID: &str = "recently-played";

/// DOM element ID for the home page's recently added albums.
pub const RECENTLY_ADDED_ID: &str = "recently-added";

/// Renders the loader that replaces itself with the recently played albums.
/// A `retry` loader waits a couple of seconds first, for a server that
/// isn't ready yet.
#[must_use]
pub fn recently_played_loader(retry: bool) -> Containers {
    home_loader("/home/recently-played", retry)
}

/// Renders the loader that replaces itself with the recently added albums.
/// A `retry` loader waits a couple of seconds first, for a server that
/// isn't ready yet.
#[must_use]
pub fn recently_added_loader(retry: bool) -> Containers {
    home_loader("/home/recently-added", retry)
}

/// Renders a loader that replaces itself with the albums at `route`.
fn home_loader(route: &str, retry: bool) -> Containers {
    let url = format!("{route}?size={ALBUM_ART_SIZE}");

    container! {
        div hx-get=(url) hx-trigger=(if retry { "load delay:2s" } else { "load" }) {}
    }
}

/// Renders the downloads page.
#[must_use]
pub fn downloads(state: &State) -> Containers {
    page(
        state,
        &container! {
            "downloads"
        },
    )
}

/// Renders a complete page with the application layout.
///
/// Wraps the provided content in the full page structure including navigation,
/// footer, and global UI elements.
///
/// # Panics
///
/// * If the `API_SOURCES` `RwLock` is poisoned
#[must_use]
pub fn page(state: &State, slot: &Containers) -> Containers {
    app_layout(
        state,
        &container! {
            section
                .navigation-bar-and-main-content
                direction=row
                height=calc(100% - FOOTER_HEIGHT)
            {
                (sidebar_navigation(state))
                (main(&slot))
            }
            (footer(state))
            (play_queue(state))
        },
    )
}

/// Renders a page that shows the player itself, like the now playing
/// page: the navigation and the content, without the player bar.
///
/// # Panics
///
/// * If the `API_SOURCES` `RwLock` is poisoned
#[must_use]
pub fn player_page(state: &State, slot: &Containers) -> Containers {
    app_layout(
        state,
        &container! {
            section .navigation-bar-and-main-content direction=row height=100% {
                (sidebar_navigation(state))
                (main(&slot))
            }
        },
    )
}

/// DOM element ID of the application's root, which every page has.
pub const APP_ID: &str = "root";

/// Renders the application's root around `content`, with the dialogs and
/// panels every page can open.
///
/// # Panics
///
/// * If the `API_SOURCES` `RwLock` is poisoned
fn app_layout(state: &State, content: &Containers) -> Containers {
    let api_sources = API_SOURCES
        .read()
        .unwrap()
        .iter()
        .cloned()
        .collect::<Vec<_>>();

    container! {
        div
            id=(APP_ID)
            .dark
            width=100%
            height=100%
            position=relative
            color=#fff
            font-family="Inter, system-ui, sans-serif"
            font-size=14
        {
            (content)
            (audio_zones())
            (playback_sessions())
            (playback_quality::playback_quality_modal())
            (schedules::sleep_timer_modal())
            (signal_path::signal_path_popover_shell())
            (signal_path::signal_path_modal())
            (dialog_slot())
            (scan_status(None))
            (search(state, &api_sources, false, false))
            // Over the content and search, as a drawer opens
            (navigation_drawer(state))
            // Last, so a toast shows above everything, search included
            (working_slot())
            (toast_slot())
        }
    }
}

/// DOM element ID for the audio zones modal.
/// DOM element ID for where playback goes, shown in the player bar.
pub const PLAYING_ON_ID: &str = "playing-on";

/// Renders where playback goes, `label`, beside the outputs button, or a
/// prompt to choose when there's nowhere to play.
#[must_use]
pub fn playing_on(label: Option<&str>) -> Containers {
    container! {
        div id=(PLAYING_ON_ID) color=#aaa max-width=200 overflow-x=hidden white-space=preserve text-overflow=ellipsis {
            @match label {
                Some(label) => { (label) }
                None => "Choose where to play",
            }
        }
    }
}

/// Renders the player bar's empty slot for where playback goes.
///
/// Until the server is ready to say, the connection becoming ready fills it
/// in, rather than the slot asking again and again while there's no server.
#[must_use]
pub fn playing_on_pending() -> Containers {
    container! {
        div id=(PLAYING_ON_ID) color=#aaa {}
    }
}

pub static AUDIO_ZONES_ID: &str = "audio-zones";
/// DOM element ID for the audio zones modal content.
pub static AUDIO_ZONES_CONTENT_ID: &str = "audio-zones-content";

/// Renders the audio zones modal dialog.
///
/// Displays a modal that loads audio zone content via `HyperChad`.
#[must_use]
pub fn audio_zones() -> Containers {
    modal(
        AUDIO_ZONES_ID,
        &container! {
            h1 { "Audio Zones" }
            button hx-post="/audio-zones" { "New" }
        },
        &container! {
            div id=(AUDIO_ZONES_CONTENT_ID) hx-get="/audio-zones" hx-trigger="load" {
                "Loading..."
            }
        },
    )
}

/// DOM element ID for the playback sessions modal.
pub static PLAYBACK_SESSIONS_ID: &str = "playback-sessions";
/// DOM element ID for the playback sessions modal content.
pub static PLAYBACK_SESSIONS_CONTENT_ID: &str = "playback-sessions-content";
/// DOM element ID for the play queue panel.
pub static PLAY_QUEUE_ID: &str = "play-queue";
/// DOM element ID for the player bar button that opens the playback sessions.
pub static PLAYBACK_SESSIONS_BUTTON_ID: &str = "playback-sessions-button";
/// DOM element ID for the player bar button that opens the play queue.
pub static PLAY_QUEUE_BUTTON_ID: &str = "play-queue-button";

/// Renders the playback sessions modal dialog.
///
/// Displays a modal that loads playback session content via `HyperChad`.
#[must_use]
pub fn playback_sessions() -> Containers {
    modal(
        PLAYBACK_SESSIONS_ID,
        &container! {
            div direction=row align-items=center gap=16 {
                h1 { "Playback Sessions" }
                button
                    hx-post="/playback-sessions"
                    border-radius=5
                    background=#26292b
                    border="1, #3a3d40"
                    padding-x=10
                    padding-y=5
                {
                    "New"
                }
            }
        },
        &container! {
            div id=(PLAYBACK_SESSIONS_CONTENT_ID) hx-get="/playback-sessions" hx-trigger="load" {
                "Loading..."
            }
        },
    )
}

/// What a button does when clicked.
pub enum OnClick {
    /// Runs an action: one of the app's, or a page effect like scrolling.
    Action(hyperchad::actions::ActionEffect),
    /// Loads a route, which answers with fragments to swap in.
    Get(String),
    /// Posts to a route, which answers with fragments to swap in, if any.
    Post(String),
}

impl From<Action> for OnClick {
    fn from(action: Action) -> Self {
        Self::Action(action.into_action_effect())
    }
}

impl From<ActionType> for OnClick {
    fn from(action: ActionType) -> Self {
        Self::Action(action.into())
    }
}

/// Renders a white button with an icon and a label, like an album's Play
/// button.
#[must_use]
pub fn action_button(label: &str, icon: &str, on_click: impl Into<OnClick>) -> Containers {
    let icon_size = 14;
    let content = container! {
        image width=(icon_size) height=(icon_size) src=(icon);
        (label)
    };

    // Labels stay on one line: a row of buttons wraps whole buttons
    match on_click.into() {
        OnClick::Action(action) => container! {
            button
                direction=row
                min-width=110
                white-space=preserve
                padding-x=16
                height=38
                background=#fff
                color=#000
                border-radius=5
                justify-content=center
                align-items=center
                gap=8
                fx-click=(action)
            {
                (content)
            }
        },
        OnClick::Get(route) => container! {
            button
                direction=row
                min-width=110
                white-space=preserve
                padding-x=16
                height=38
                background=#fff
                color=#000
                border-radius=5
                justify-content=center
                align-items=center
                gap=8
                hx-get=(route)
            {
                (content)
            }
        },
        OnClick::Post(route) => container! {
            button
                direction=row
                min-width=110
                white-space=preserve
                padding-x=16
                height=38
                background=#fff
                color=#000
                border-radius=5
                justify-content=center
                align-items=center
                gap=8
                hx-post=(route)
            {
                (content)
            }
        },
    }
}

/// Renders a white link with an icon and a label, looking like an
/// [`action_button`], like a video's "Downloaded" that opens the downloads.
#[must_use]
pub fn action_link(label: &str, icon: &str, href: &str) -> Containers {
    let icon_size = 14;

    container! {
        anchor
            href=(href)
            direction=row
            min-width=110
            white-space=preserve
            padding-x=16
            height=38
            background=#fff
            color=#000
            border-radius=5
            justify-content=center
            align-items=center
            gap=8
        {
            image width=(icon_size) height=(icon_size) src=(icon);
            (label)
        }
    }
}

/// The screen pixel densities cover art is offered at. Screens denser than
/// 1x get the 2x art.
const COVER_DENSITIES: [f32; 2] = [1.0, 2.0];

/// Renders a lazily loaded square of cover art `size` pixels wide.
///
/// `url` gives the art's URL at a pixel size, so each screen loads the art
/// at its own pixel density. The default album artwork shows until the art
/// loads, and in its place if it fails to. With no `url` there is no art and
/// the default artwork shows on its own.
#[must_use]
pub fn cover_img(size: u16, url: Option<impl Fn(u16) -> String>) -> Containers {
    image_box(size, size, url.map(|url| move |pixels, _| url(pixels)))
}

/// Renders lazily loaded artwork filling a `width` x `height` box, like a
/// video's wide thumbnail (see [`cover_img`] for a square one).
///
/// `url` gives the art's URL at a pixel width and height (in the box's
/// proportions), so each screen loads the art at its own pixel density.
/// The default album artwork shows until the art loads, in its place if it
/// fails to, and on its own without a `url`.
#[must_use]
pub fn image_box(width: u16, height: u16, url: Option<impl Fn(u16, u16) -> String>) -> Containers {
    let placeholder = public_img!("album.svg");
    let Some(url) = url else {
        return container! {
            image loading=(ImageLoading::Lazy) src=(placeholder) width=(width) height=(height);
        };
    };
    // The height for a pixel width, keeping the box's proportions
    let sized = move |pixels: u32| {
        let pixel_height = u64::from(pixels) * u64::from(height) / u64::from(width.max(1));
        url(
            u16::try_from(pixels).unwrap_or(u16::MAX),
            u16::try_from(pixel_height).unwrap_or(u16::MAX),
        )
    };
    // Renderers that don't read srcset load this, a little larger than the
    // box so it stays sharp on denser screens
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let fallback_width = (f64::from(width) * 1.33).round() as u32;
    let source_set = SourceSet::densities(u32::from(width), COVER_DENSITIES, &sized);

    container! {
        image
            loading=(ImageLoading::Lazy)
            src=(sized(fallback_width))
            srcset=(source_set)
            placeholder=(placeholder)
            width=(width)
            height=(height);
    }
}

/// Renders `cover`, a `size` square like an album's cover, with buttons over
/// it while hovered: one that runs `play`, and one that runs `more`, which
/// opens a menu.
#[must_use]
pub fn cover_with_controls(
    size: u16,
    cover: &Containers,
    play: Action,
    more: Action,
) -> Containers {
    artwork_with_controls(size, size, cover, play, more)
}

/// Renders `artwork` filling a `width` x `height` box (an album's square
/// cover, a video's wide thumbnail), with buttons over it while hovered: one
/// that runs `play`, and one that runs `more`, which opens a menu.
#[must_use]
pub fn artwork_with_controls(
    width: u16,
    height: u16,
    artwork: &Containers,
    play: Action,
    more: Action,
) -> Containers {
    let side = width.min(height);
    let button_size = side / 4;

    container! {
        div
            width=(width)
            height=(height)
            position=relative
            fx-hover=fx { show_last_child() }
        {
            (artwork)
            div
                width=(width)
                height=(height)
                position=absolute
                visibility=hidden
            {
                button
                    direction=row
                    position=absolute
                    bottom=5%
                    left=5%
                    width=(button_size)
                    height=(button_size)
                    justify-content=center
                    align-items=center
                    background=#fff
                    border-radius=(button_size)
                    fx-click=(play)
                {
                    @let icon_size = side / 10;
                    image
                        width=(icon_size)
                        height=(icon_size)
                        src=(public_img!("play-button.svg"));
                }
                button
                    direction=row
                    position=absolute
                    bottom=5%
                    right=5%
                    width=(button_size)
                    height=(button_size)
                    justify-content=center
                    align-items=center
                    background=#fff
                    border-radius=(button_size)
                    fx-click=(more)
                {
                    @let icon_size = side / 7;
                    image
                        width=(icon_size)
                        height=(icon_size)
                        src=(public_img!("more-options.svg"));
                }
            }
        }
    }
}

/// Wraps `item` so it can be dragged onto another draggable item, which runs
/// that item's `on_drop` with the dragged item's `id` as the event value.
#[must_use]
pub fn draggable(id: &str, on_drop: &Action, item: &Containers) -> Containers {
    container! {
        div id=(id) fx-drop=fx { invoke(on_drop, get_event_value()) } {
            (item)
        }
    }
}

/// Renders a link back to a parent page, like the albums list from an album.
#[must_use]
pub fn back_link(href: &str, label: &str) -> Containers {
    container! {
        anchor href=(href) direction=row gap=5 align-items=center color=#aaa {
            image width=12 height=12 src=(public_img!("chevron-left-white.svg"));
            (label)
        }
    }
}

/// Renders a tab that links to `href`, highlighted when it's the `active`
/// one.
#[must_use]
pub fn tab_link(href: &str, label: &str, active: bool) -> Containers {
    container! {
        anchor
            href=(href)
            background=(if active { "#333" } else { "#282828" })
            padding=10
            cursor=pointer
            border-top-radius=10
        {
            (label)
        }
    }
}

/// Renders the banner asking to sign in to `YouTube` again when `state` says
/// its sign-in stopped working.
#[cfg(feature = "youtube")]
fn youtube_reconnect_banner(state: &State, sidebar: bool) -> Containers {
    if sidebar {
        youtube::youtube_reconnect_banner(state.youtube_reconnect)
    } else {
        youtube::drawer_youtube_reconnect_banner(state.youtube_reconnect)
    }
}

/// No banner without `YouTube`.
#[cfg(not(feature = "youtube"))]
const fn youtube_reconnect_banner(_state: &State, _sidebar: bool) -> Containers {
    vec![]
}

/// DOM element ID for the scan status banner.
pub const SCAN_STATUS_ID: &str = "scan-status";

/// How a library scan is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanProgress {
    /// Tracks scanned so far.
    pub scanned: usize,
    /// Tracks found to scan.
    pub total: usize,
    /// Files and folders left out because the library can't have them, once
    /// the scan has finished.
    pub skipped: usize,
    /// Files and folders that couldn't be read, once the scan has finished.
    pub failed: usize,
    /// Whether the scan has finished.
    pub finished: bool,
}

/// Renders the scan status banner: hidden with no scan, showing progress
/// while one runs, and showing the result for a few seconds once it ends.
#[must_use]
pub fn scan_status(progress: Option<ScanProgress>) -> Containers {
    match progress {
        None => container! { div id=(SCAN_STATUS_ID) visibility=hidden {} },
        Some(ScanProgress {
            scanned,
            total,
            finished: false,
            ..
        }) => notice(
            SCAN_STATUS_ID,
            &format!("Scanning: {scanned} of {total} tracks"),
            10,
            false,
        ),
        Some(ScanProgress {
            scanned,
            skipped,
            failed,
            finished: true,
            ..
        }) => {
            use std::fmt::Write as _;

            let mut message = format!("Scan finished: {scanned} tracks");
            if failed > 0 {
                let _ = write!(message, ", {failed} couldn't be read");
            }
            if skipped > 0 {
                let _ = write!(message, ", {skipped} skipped");
            }
            if failed + skipped > 0 {
                message.push_str(". See the scan settings");
            }
            notice(SCAN_STATUS_ID, &message, 10, true)
        }
    }
}

/// Renders a notice floating at the top of the app, `top` pixels down,
/// fading out after a few seconds when `fade` is set.
fn notice(id: &str, message: &str, top: u16, fade: bool) -> Containers {
    notice_of(id, &container! { (message) }, top, fade)
}

/// Renders a notice of `content` floating at the top of the app (see
/// [`notice`]).
fn notice_of(id: &str, content: &Containers, top: u16, fade: bool) -> Containers {
    let banner = container! {
        div
            position=fixed
            top=(top)
            left=calc(50% - 175)
            width=350
            padding=10
            border-radius=10
            background=(DARK_BACKGROUND)
            border="2, #222"
            text-align=center
        {
            (content)
        }
    };

    if fade {
        container! {
            div id=(id) visibility=hidden fx-immediate=fx { show_self().delay_off(5000) } {
                (banner)
            }
        }
    } else {
        container! { div id=(id) { (banner) } }
    }
}

/// DOM element ID for the error toast.
pub const TOAST_ID: &str = "toast";

/// Renders the empty toast slot.
#[must_use]
pub fn toast_slot() -> Containers {
    container! { div id=(TOAST_ID) visibility=hidden {} }
}

/// Renders a toast telling the user something went wrong, which fades out
/// after a few seconds.
#[must_use]
pub fn toast(message: &str) -> Containers {
    notice(TOAST_ID, message, 60, true)
}

/// Renders a toast saying `message` with a link to `href` labelled `label`,
/// like "Downloading “X” · View downloads", which fades out after a few
/// seconds.
#[must_use]
pub fn toast_with_link(message: &str, label: &str, href: &str) -> Containers {
    notice_of(
        TOAST_ID,
        &container! {
            div direction=row justify-content=center gap=6 {
                span { (message) }
                span color=#888 { "\u{b7}" }
                anchor href=(href) font-weight=bold { (label) }
            }
        },
        60,
        true,
    )
}

/// DOM element ID for the notice that an action is still working.
pub const WORKING_ID: &str = "working";

/// Renders the empty slot of the notice that an action is still working.
/// Rendering it again takes the notice away.
#[must_use]
pub fn working_slot() -> Containers {
    container! { div id=(WORKING_ID) visibility=hidden {} }
}

/// Renders the notice that an action is still working, which stays until the
/// slot is emptied.
#[must_use]
pub fn working(message: &str) -> Containers {
    notice(WORKING_ID, message, 110, false)
}

/// DOM element ID of the page's dialog slot, which routes and actions fill
/// with a dialog to show it.
pub const DIALOG_ID: &str = "dialog";

/// Renders the empty, hidden dialog slot. Rendering it again closes any
/// dialog shown in it.
#[must_use]
pub fn dialog_slot() -> Containers {
    container! {
        div id=(DIALOG_ID) visibility=hidden {}
    }
}

/// One of a dialog's choices.
pub enum DialogChoice<'a> {
    /// Runs an action, which is responsible for closing the dialog.
    Action(&'a str, Action),
    /// Sends a `DELETE` to a route, whose response closes the dialog.
    Delete(&'a str, String),
    /// Sends a `DELETE` to a route, then goes to the page at the last path
    /// once it succeeds.
    DeleteThenGo(&'a str, String, &'a str),
    /// Sends a `POST` to a route, whose response closes the dialog.
    Post(&'a str, String),
    /// Loads a route, whose response replaces the dialog, like another
    /// dialog that asks something further.
    Get(&'a str, String),
    /// Closes the dialog without doing anything.
    Dismiss(&'a str),
}

/// Renders a confirmation dialog into the dialog slot, already open.
#[must_use]
pub fn confirm_dialog(message: &str, choices: Vec<DialogChoice<'_>>) -> Containers {
    dialog(&container! {
        h2 { (message) }
        (dialog_choices(choices))
    })
}

/// Renders a confirmation dialog into the dialog slot, already open: the
/// `question`, with `details` explaining what each choice does.
#[must_use]
pub fn confirm_dialog_with_details(
    question: &str,
    details: &str,
    choices: Vec<DialogChoice<'_>>,
) -> Containers {
    dialog(&container! {
        h2 { (question) }
        div color=#aaa max-width=450 { (details) }
        (dialog_choices(choices))
    })
}

/// Renders a dialog's choices in a row.
fn dialog_choices(choices: Vec<DialogChoice<'_>>) -> Containers {
    container! {
        div direction=row gap=10 justify-content=end {
            @for choice in choices {
                (dialog_button(choice))
            }
        }
    }
}

/// Renders a dialog with `content` into the dialog slot, already open. The
/// Escape key closes it.
#[must_use]
pub fn dialog(content: &Containers) -> Containers {
    container! {
        div
            id=(DIALOG_ID)
            position=fixed
            width=100%
            height=100%
            align-items=center
            justify-content=center
            fx-global-key-down=fx {
                if get_event_value() == Key::Escape {
                    element_by_id(DIALOG_ID).hide();
                }
            }
        {
            div
                gap=20
                padding=30
                border-radius=15
                background=(DARK_BACKGROUND)
                border="2, #222"
            {
                (content)
            }
        }
    }
}

/// Builds the URL of a dialog that confirms deleting `url` with `message`.
#[must_use]
pub fn confirm_delete_url(message: &str, url: &str) -> String {
    format!(
        "/confirm-delete?message={}&url={}",
        albums::encode_query_value(message),
        albums::encode_query_value(url),
    )
}

/// Renders one of a dialog's choices.
pub(crate) fn dialog_button(choice: DialogChoice<'_>) -> Containers {
    match choice {
        DialogChoice::Action(label, action) => container! {
            button
                border-radius=5
                background=#26292b
                border="1, #3a3d40"
                padding-x=15
                padding-y=8
                fx-click=(action)
            {
                (label)
            }
        },
        DialogChoice::Delete(label, url) => container! {
            button
                border-radius=5
                background=#511
                border="2, #722"
                padding-x=15
                padding-y=8
                hx-delete=(url)
            {
                (label)
            }
        },
        DialogChoice::DeleteThenGo(label, url, then) => container! {
            button
                border-radius=5
                background=#511
                border="2, #722"
                padding-x=15
                padding-y=8
                hx-delete=(url)
                fx-http-success=fx { navigate(then) }
            {
                (label)
            }
        },
        DialogChoice::Post(label, url) => container! {
            button
                border-radius=5
                background=#26292b
                border="1, #3a3d40"
                padding-x=15
                padding-y=8
                hx-post=(url)
            {
                (label)
            }
        },
        DialogChoice::Get(label, url) => container! {
            button
                border-radius=5
                background=#26292b
                border="1, #3a3d40"
                padding-x=15
                padding-y=8
                hx-get=(url)
            {
                (label)
            }
        },
        DialogChoice::Dismiss(label) => container! {
            button
                border-radius=5
                background=#26292b
                border="1, #3a3d40"
                padding-x=15
                padding-y=8
                fx-click=fx { element_by_id(DIALOG_ID).hide() }
            {
                (label)
            }
        },
    }
}

/// Renders a reusable modal dialog component.
///
/// Creates a centered modal overlay that closes from its close button, a click
/// outside it, or the Escape key.
#[must_use]
pub fn modal(id: &str, header: &Containers, content: &Containers) -> Containers {
    container! {
        div
            id=(id)
            visibility=hidden
            direction=row
            position=fixed
            width=100%
            height=100%
            align-items=center
            fx-global-key-down=fx {
                if get_event_value() == Key::Escape {
                    element_by_id(id).hide();
                }
            }
        {
            div
                flex=1
                background=(DARK_BACKGROUND)
                margin-x=vw20
                min-height=calc(min(vh(90), 300))
                max-height=vh90
                border-radius=15
                fx-click-outside=fx {
                    // Clicks in a dialog opened from this modal stay in it
                    let dialog = element_by_id(DIALOG_ID);
                    if dialog.visibility() == hidden() {
                        element_by_id(id).hide();
                    }
                }
                overflow-y=auto
            {
                div
                    direction=row
                    background=(DARK_BACKGROUND)
                    padding-x=30
                    padding-top=20
                    border-top-radius=15
                    justify-content=space-between
                    position=sticky
                    top=0
                {
                    div direction=row { (header) }
                    div direction=row justify-content=end {
                        @let icon_size = 20;
                        button
                            width=(icon_size)
                            height=(icon_size)
                            fx-click=fx { element_by_id(id).toggle_visibility() }
                        {
                            image
                                width=(icon_size)
                                height=(icon_size)
                                src=(public_img!("cross-white.svg"));
                        }
                    }
                }
                div
                    padding-x=30
                    padding-bottom=20
                {
                    (content)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// What play and queue actions carry.
    mod action_videos {
        use moosicbox_music_models::{ApiSource, id::Id};
        use moosicbox_video_models::{ChannelRef, Chapter, Thumbnail, api::ApiVideo};
        use pretty_assertions::assert_eq;

        use crate::{Action, ActionVideos};

        fn video() -> ApiVideo {
            ApiVideo {
                video_id: Id::String("v1".into()),
                title: "A video".into(),
                duration: 90.0,
                channel: Some(
                    ChannelRef::new("UC1", "A channel")
                        .with_thumbnails(vec![Thumbnail::new("https://yt3/avatar")]),
                ),
                description: Some("A long description".into()),
                thumbnails: vec![
                    Thumbnail::new("https://i/small.jpg").with_size(120, 90),
                    Thumbnail::new("https://i/best.jpg").with_size(1280, 720),
                    Thumbnail::new("https://i/medium.jpg").with_size(320, 180),
                ],
                keywords: vec!["tag".into()],
                chapters: vec![Chapter {
                    title: "Intro".into(),
                    start: 0.0,
                    thumbnails: vec![Thumbnail::new("https://i/chapter.jpg")],
                }],
                view_count: Some(3),
                api_source: ApiSource::library(),
                ..ApiVideo::default()
            }
        }

        #[test]
        fn play_actions_carry_videos_without_what_playing_doesnt_use() {
            let action = Action::PlayVideos {
                videos: (&video()).into(),
            };
            let json = action.to_string();
            for unused in [
                "long description",
                "tag",
                "avatar",
                "chapter.jpg",
                "small.jpg",
                "medium.jpg",
                "best.jpg",
            ] {
                assert!(!json.contains(unused), "{unused}: {json}");
            }
            let Action::PlayVideos {
                videos: ActionVideos::Videos { videos },
            } = Action::try_from(json.as_str()).unwrap()
            else {
                panic!("not a play action: {json}");
            };
            assert_eq!(
                videos,
                vec![ApiVideo {
                    channel: Some(ChannelRef::new("UC1", "A channel")),
                    description: None,
                    thumbnails: vec![Thumbnail::new("").with_size(1280, 720)],
                    keywords: vec![],
                    chapters: vec![Chapter::new("Intro", 0.0)],
                    ..video()
                }]
            );
        }

        #[test]
        fn carried_videos_keep_their_artwork() {
            use moosicbox_media_models::{ArtworkRef, Playable as _};

            let ActionVideos::Videos { videos } = ActionVideos::of([&video()]) else {
                panic!("not the videos themselves");
            };
            assert_eq!(
                videos[0].artwork(),
                Some(ArtworkRef::video(
                    Id::String("v1".into()),
                    ApiSource::library()
                ))
            );

            let bare = ApiVideo {
                thumbnails: vec![],
                ..video()
            };
            let ActionVideos::Videos { videos } = ActionVideos::of([&bare]) else {
                panic!("not the videos themselves");
            };
            assert_eq!(videos[0].artwork(), None, "no artwork to show");
        }

        #[test]
        fn queue_actions_can_carry_only_ids() {
            let source = ApiSource::library();
            let action = Action::QueueVideos {
                videos: ActionVideos::ids(vec![Id::Number(4), Id::Number(2)], source.clone()),
                next: true,
            };
            let json = action.to_string();
            assert!(json.contains("\"kind\":\"IDS\""), "{json}");
            let Action::QueueVideos {
                videos:
                    ActionVideos::Ids {
                        video_ids,
                        api_source,
                    },
                next: true,
            } = Action::try_from(json.as_str()).unwrap()
            else {
                panic!("not a queue action: {json}");
            };
            assert_eq!(video_ids, [Id::Number(4), Id::Number(2)]);
            assert_eq!(api_source, source);
        }
    }

    #[test]
    fn presentation_tokens_are_explicit_and_keep_desktop_defaults() {
        assert_eq!(super::FOOTER_HEIGHT, 128);
        assert_eq!(super::ALBUM_ART_SIZE, 200);
        assert_eq!(super::CURRENT_ALBUM_SIZE, 56);
    }

    fn cover_image(cover: &super::Containers) -> &hyperchad::transformer::Element {
        assert_eq!(cover.len(), 1);
        &cover[0].element
    }

    #[test]
    fn cover_img_offers_each_density_with_the_default_artwork_as_placeholder() {
        let cover = super::cover_img(200, Some(|pixels| format!("/cover/{pixels}")));

        let hyperchad::transformer::Element::Image {
            source,
            source_set,
            placeholder,
            ..
        } = cover_image(&cover)
        else {
            panic!("expected an image");
        };
        assert_eq!(source.as_deref(), Some("/cover/266"));
        assert_eq!(source_set.as_deref(), Some("/cover/200 1x, /cover/400 2x"));
        assert_eq!(placeholder.as_deref(), Some(public_img!("album.svg")));
    }

    #[test]
    fn cover_img_without_art_shows_the_default_artwork() {
        let cover = super::cover_img(200, None::<fn(u16) -> String>);

        let hyperchad::transformer::Element::Image {
            source,
            source_set,
            placeholder,
            ..
        } = cover_image(&cover)
        else {
            panic!("expected an image");
        };
        assert_eq!(source.as_deref(), Some(public_img!("album.svg")));
        assert_eq!(*source_set, None);
        assert_eq!(*placeholder, None);
    }

    use super::*;
    use moosicbox_music_models::id::Id;

    #[test]
    fn the_player_bar_shows_a_playing_videos_thumbnail_from_the_server() {
        let video = moosicbox_video_models::api::ApiVideo {
            video_id: Id::String("v1".into()),
            title: "A Video".into(),
            thumbnails: vec![moosicbox_video_models::Thumbnail::new(
                "https://i.example/v1.jpg",
            )],
            api_source: moosicbox_music_models::ApiSource::library(),
            ..Default::default()
        };
        let html = player_current_item("http://host", &video.into(), CURRENT_ALBUM_SIZE)
            .iter()
            .map(ToString::to_string)
            .collect::<String>();

        for size in ["56x56", "112x112"] {
            assert!(
                html.contains(&format!(
                    "http://host/files/videos/v1/{size}?source=Library"
                )),
                "{size}: {html}"
            );
        }
        assert!(!html.contains("i.example"), "{html}");
    }

    /// A state playing `item` alone at `seek` seconds, in session 1.
    fn playing(item: ApiMediaItem, seek: f64) -> State {
        State {
            player: state::PlayerState {
                playback: Some(state::PlaybackState {
                    session_id: 1,
                    playing: true,
                    position: 0,
                    seek,
                    volume: 1.0,
                    items: vec![item],
                    repeat: RepeatMode::Off,
                    shuffle: false,
                    buffering: false,
                }),
            },
            ..State::default()
        }
    }

    fn chaptered_video() -> moosicbox_video_models::api::ApiVideo {
        moosicbox_video_models::api::ApiVideo {
            video_id: Id::String("v1".into()),
            title: "A Video".into(),
            duration: 600.0,
            chapters: vec![
                moosicbox_video_models::Chapter::new("Intro", 0.0),
                moosicbox_video_models::Chapter::new("The middle", 120.0),
            ],
            api_source: moosicbox_music_models::ApiSource::library(),
            ..Default::default()
        }
    }

    fn markup(containers: &Containers) -> String {
        containers.iter().map(ToString::to_string).collect()
    }

    /// What's playing keeps its room in the player bar but no more, so a
    /// long title can't push the controls out of the window.
    #[test]
    fn whats_playing_keeps_its_room_and_no_more() {
        let item = player_current_item(
            "http://host",
            &moosicbox_video_models::api::ApiVideo {
                title: "A video whose title goes on and on and on, as YouTube titles do".into(),
                ..chaptered_video()
            }
            .into(),
            CURRENT_ALBUM_SIZE,
        );
        // On a phone it takes the room the fewer controls there leave
        assert_eq!(
            item[0].width,
            Some(Number::Integer(i64::from(PLAYING_WIDTH)))
        );
        let html = markup(&item);
        assert!(html.contains("sx-overflow-x=\"hidden\""), "{html}");
        assert!(html.contains("A video whose title goes on"), "{html}");
        // Each line (its title and its channel's) is cut short with an
        // ellipsis rather than mid-letter
        assert_eq!(
            html.matches("sx-text-overflow=\"ellipsis\"").count(),
            2,
            "{html}"
        );
    }

    #[test]
    fn the_progress_line_names_a_videos_current_chapter() {
        let at = |seek| {
            markup(&player_current_progress_from_state(&playing(
                chaptered_video().into(),
                seek,
            )))
        };
        assert!(at(30.0).contains("Intro"), "{}", at(30.0));
        assert!(at(130.0).contains("The middle"), "{}", at(130.0));
        assert!(at(130.0).contains("2:10 / 10:00"), "{}", at(130.0));
        assert!(at(130.0).contains("player-current-chapter"));

        // Without chapters, or for a track, just the times
        let plain = moosicbox_video_models::api::ApiVideo {
            chapters: vec![],
            ..chaptered_video()
        };
        let html = markup(&player_current_progress_from_state(&playing(
            plain.into(),
            130.0,
        )));
        assert!(!html.contains("player-current-chapter"), "{html}");
        let html = markup(&player_current_progress_from_state(&playing(
            moosicbox_music_models::api::ApiTrack {
                duration: 200.0,
                ..Default::default()
            }
            .into(),
            10.0,
        )));
        assert!(html.contains("0:10 / 3:20"), "{html}");
        assert!(!html.contains("player-current-chapter"), "{html}");
    }

    #[test]
    fn a_seek_updates_the_chapter_from_the_states_item() {
        // The session's queue doesn't know the video's chapters; the state does
        let bare = moosicbox_video_models::api::ApiVideo {
            chapters: vec![],
            ..chaptered_video()
        };
        let session = ApiSession {
            session_id: 1,
            position: Some(0),
            seek: Some(125.0),
            playlist: moosicbox_session_models::ApiSessionPlaylist {
                session_playlist_id: 1,
                items: vec![bare.into()],
            },
            ..Default::default()
        };
        let update = ApiUpdateSession {
            session_id: 1,
            seek: Some(125.0),
            ..Default::default()
        };
        let html = markup(&session_updated(
            &playing(chaptered_video().into(), 125.0),
            &update,
            &session,
        ));
        assert!(html.contains("The middle"), "{html}");
    }

    #[test]
    fn starting_or_stopping_a_session_shows_in_the_play_button() {
        let play_button = |update: &ApiUpdateSession| {
            markup(&session_updated(
                &State::default(),
                update,
                &ApiSession::default(),
            ))
        };
        let started = play_button(&ApiUpdateSession {
            play: Some(true),
            ..Default::default()
        });
        assert!(started.contains("pause-button"), "{started}");
        let stopped = play_button(&ApiUpdateSession {
            stop: Some(true),
            ..Default::default()
        });
        assert!(stopped.contains("play-button-white.svg"), "{stopped}");
    }

    #[test]
    fn long_text_is_shortened_with_an_ellipsis() {
        assert_eq!(shortened("Intro", 40), "Intro");
        assert_eq!(shortened("abcdefgh", 5), "abcd…");
        assert_eq!(shortened("abc defgh", 5), "abc…");
        assert_eq!(shortened("ééééé", 5), "ééééé");
    }

    #[test]
    fn shared_ui_has_no_backend_specific_configuration() {
        // Keep presentation decisions out of this package, including Cargo
        // feature variants that would unify across renderers in one build.
        fn audit(directory: &std::path::Path) {
            for entry in std::fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    audit(&path);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    for backend in ["terminal", "bmux", "egui", "fltk", "html"] {
                        let feature = format!("feature = \"{backend}\"");
                        assert!(
                            !source.contains(&feature),
                            "backend-specific UI feature in {}: {backend}",
                            path.display(),
                        );
                    }
                }
            }
        }
        audit(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"));
        let manifest = include_str!("../Cargo.toml");
        assert!(!manifest.contains(concat!("terminal", " =")));
    }

    #[test]
    fn test_connection_status_content_covers_every_status() {
        let statuses = [
            state::ConnectionStatus::Unconfigured,
            state::ConnectionStatus::StartingBackend,
            state::ConnectionStatus::Connecting,
            state::ConnectionStatus::Ready,
            state::ConnectionStatus::Reconnecting { attempt: 2 },
            state::ConnectionStatus::AuthenticationRequired,
            state::ConnectionStatus::ProfileMissing {
                profile: "master".to_string(),
                available: vec![],
            },
            state::ConnectionStatus::Failed {
                message: "failed".to_string(),
            },
            state::ConnectionStatus::ShuttingDown,
        ];

        for status in statuses {
            assert_ne!(connection_status_content(&status).len(), 0);
        }
    }

    #[test]
    fn home_asks_to_configure_a_server_only_when_none_is() {
        let unconfigured = markup(&home_status(
            &state::ConnectionStatus::Unconfigured,
            None,
            false,
        ));
        assert!(
            unconfigured.contains("Configure a server connection in Settings"),
            "{unconfigured}"
        );

        let failed = state::ConnectionStatus::Failed {
            message: "refused".to_string(),
        };
        let unreachable = markup(&home_status(&failed, Some("Home"), false));
        assert!(unreachable.contains("Can't reach Home"), "{unreachable}");
        // It offers the built-in server, when the app has one
        assert!(unreachable.contains(BUILT_IN_SERVER_ROUTE), "{unreachable}");
        assert!(!unreachable.contains("Configure"), "{unreachable}");
    }

    #[test]
    fn a_failed_connection_offers_the_built_in_server_when_there_is_one() {
        let failed = state::ConnectionStatus::Failed {
            message: "refused".to_string(),
        };
        let indicator = markup(&connection_indicator(&failed));
        assert!(indicator.contains("/connection/reconnect"), "{indicator}");
        assert!(indicator.contains(BUILT_IN_SERVER_ROUTE), "{indicator}");

        let ready = markup(&connection_indicator(&state::ConnectionStatus::Ready));
        assert!(!ready.contains(BUILT_IN_SERVER_ROUTE), "{ready}");

        assert!(markup(&use_built_in_server(true)).contains("Use built-in server"));
        assert!(!markup(&use_built_in_server(false)).contains("Use built-in server"));
    }

    mod action_serialization_tests {
        use super::*;

        #[test_log::test]
        fn test_play_video_from_roundtrip() {
            let action = Action::PlayVideoFrom {
                videos: ActionVideos::ids(vec![Id::String("v1".into())], ApiSource::library()),
                start: 83.0,
            };
            let parsed = Action::try_from(action.to_string().as_str()).unwrap();
            let Action::PlayVideoFrom { videos, start } = parsed else {
                panic!("not PlayVideoFrom: {parsed:?}");
            };
            assert!((start - 83.0).abs() < f64::EPSILON);
            assert_eq!(
                videos,
                ActionVideos::ids(vec![Id::String("v1".into())], ApiSource::library())
            );
        }

        #[test_log::test]
        fn action_videos_name_their_first_video() {
            let ids = ActionVideos::ids(
                vec![Id::String("a".into()), Id::String("b".into())],
                ApiSource::library(),
            );
            assert_eq!(
                ids.first(),
                Some(moosicbox_media_models::MediaRef::video(
                    Id::String("a".into()),
                    ApiSource::library()
                ))
            );
            let video = moosicbox_video_models::api::ApiVideo {
                video_id: Id::String("c".into()),
                api_source: ApiSource::library(),
                ..Default::default()
            };
            assert_eq!(
                ActionVideos::from(&video).first(),
                Some(moosicbox_media_models::MediaRef::video(
                    Id::String("c".into()),
                    ApiSource::library()
                ))
            );
            assert_eq!(
                ActionVideos::ids(vec![], ApiSource::library()).first(),
                None
            );
        }

        #[test_log::test]
        fn test_toggle_playback_roundtrip() {
            let action = Action::TogglePlayback;
            let json = action.to_string();
            let parsed: Action = json.as_str().try_into().unwrap();
            assert!(matches!(parsed, Action::TogglePlayback));
        }

        #[test_log::test]
        fn test_queue_actions_roundtrip() {
            for action in [
                Action::PlayQueuePosition {
                    position: 3,
                    item: MediaRef::track(7, ApiSource::library()),
                },
                Action::RemoveFromQueue {
                    position: 5,
                    item: MediaRef::video("abc".to_string(), ApiSource::library()),
                },
                Action::MoveInQueue {
                    from: 5,
                    to: 6,
                    item: MediaRef::track(7, ApiSource::library()),
                },
                Action::ClearQueue,
                Action::ShuffleQueue,
                Action::ToggleShuffle,
                Action::CycleRepeat,
                Action::ToggleMute,
                Action::PlayOnChosenTarget,
                Action::PlayOnSessionTarget,
            ] {
                let json = action.to_string();
                let parsed: Action = json.as_str().try_into().unwrap();
                assert_eq!(parsed.to_string(), json);
            }
        }

        #[test_log::test]
        fn test_previous_track_roundtrip() {
            let action = Action::PreviousTrack;
            let json = action.to_string();
            let parsed: Action = json.as_str().try_into().unwrap();
            assert!(matches!(parsed, Action::PreviousTrack));
        }

        #[test_log::test]
        fn test_next_track_roundtrip() {
            let action = Action::NextTrack;
            let json = action.to_string();
            let parsed: Action = json.as_str().try_into().unwrap();
            assert!(matches!(parsed, Action::NextTrack));
        }

        #[test_log::test]
        fn test_set_volume_roundtrip() {
            let action = Action::SetVolume;
            let json = action.to_string();
            let parsed: Action = json.as_str().try_into().unwrap();
            assert!(matches!(parsed, Action::SetVolume));
        }

        #[test_log::test]
        fn test_refresh_visualization_roundtrip() {
            let action = Action::RefreshVisualization;
            let json = action.to_string();
            let parsed: Action = json.as_str().try_into().unwrap();
            assert!(matches!(parsed, Action::RefreshVisualization));
        }

        #[test_log::test]
        fn test_seek_current_track_percent_roundtrip() {
            let action = Action::SeekCurrentTrackPercent;
            let json = action.to_string();
            let parsed: Action = json.as_str().try_into().unwrap();
            assert!(matches!(parsed, Action::SeekCurrentTrackPercent));
        }

        #[test_log::test]
        fn test_play_album_roundtrip() {
            let action = Action::PlayAlbum {
                album_id: Id::Number(123),
                api_source: ApiSource::library(),
                version_source: Some(TrackApiSource::Local),
                sample_rate: Some(44100),
                bit_depth: Some(16),
            };
            let json = action.to_string();
            let parsed: Action = json.as_str().try_into().unwrap();

            match parsed {
                Action::PlayAlbum {
                    album_id,
                    api_source,
                    version_source,
                    sample_rate,
                    bit_depth,
                } => {
                    assert_eq!(album_id, Id::Number(123));
                    assert!(api_source.is_library());
                    assert!(matches!(version_source, Some(TrackApiSource::Local)));
                    assert_eq!(sample_rate, Some(44100));
                    assert_eq!(bit_depth, Some(16));
                }
                _ => panic!("Expected PlayAlbum action"),
            }
        }

        #[test_log::test]
        fn test_add_album_to_queue_roundtrip() {
            let action = Action::AddAlbumToQueue {
                album_id: Id::String("abc-123".to_string()),
                api_source: ApiSource::library(),
                version_source: None,
                sample_rate: None,
                bit_depth: None,
            };
            let json = action.to_string();
            let parsed: Action = json.as_str().try_into().unwrap();

            match parsed {
                Action::AddAlbumToQueue {
                    album_id,
                    api_source,
                    version_source,
                    sample_rate,
                    bit_depth,
                } => {
                    assert_eq!(album_id, Id::String("abc-123".to_string()));
                    assert!(api_source.is_library());
                    assert!(version_source.is_none());
                    assert!(sample_rate.is_none());
                    assert!(bit_depth.is_none());
                }
                _ => panic!("Expected AddAlbumToQueue action"),
            }
        }

        #[test_log::test]
        fn test_play_album_starting_at_track_id_roundtrip() {
            let action = Action::PlayAlbumStartingAtTrackId {
                album_id: Id::Number(456),
                start_track_id: Id::Number(789),
                api_source: ApiSource::library(),
                version_source: Some(TrackApiSource::Local),
                sample_rate: Some(96000),
                bit_depth: Some(24),
            };
            let json = action.to_string();
            let parsed: Action = json.as_str().try_into().unwrap();

            match parsed {
                Action::PlayAlbumStartingAtTrackId {
                    album_id,
                    start_track_id,
                    api_source,
                    version_source,
                    sample_rate,
                    bit_depth,
                } => {
                    assert_eq!(album_id, Id::Number(456));
                    assert_eq!(start_track_id, Id::Number(789));
                    assert!(api_source.is_library());
                    assert!(matches!(version_source, Some(TrackApiSource::Local)));
                    assert_eq!(sample_rate, Some(96000));
                    assert_eq!(bit_depth, Some(24));
                }
                _ => panic!("Expected PlayAlbumStartingAtTrackId action"),
            }
        }

        #[test_log::test]
        fn test_play_tracks_roundtrip() {
            let action = Action::PlayTracks {
                track_ids: vec![Id::Number(1), Id::Number(2), Id::Number(3)],
                api_source: ApiSource::library(),
            };
            let json = action.to_string();
            let parsed: Action = json.as_str().try_into().unwrap();

            match parsed {
                Action::PlayTracks {
                    track_ids,
                    api_source,
                } => {
                    assert_eq!(track_ids.len(), 3);
                    assert_eq!(track_ids[0], Id::Number(1));
                    assert_eq!(track_ids[1], Id::Number(2));
                    assert_eq!(track_ids[2], Id::Number(3));
                    assert!(api_source.is_library());
                }
                _ => panic!("Expected PlayTracks action"),
            }
        }

        #[test_log::test]
        fn test_invalid_json_returns_error() {
            let result: Result<Action, _> = "not valid json".try_into();
            assert!(result.is_err());
        }

        #[test_log::test]
        fn test_unknown_action_type_returns_error() {
            let result: Result<Action, _> = r#"{"type":"UnknownAction"}"#.try_into();
            assert!(result.is_err());
        }

        #[test_log::test]
        fn test_try_from_string_reference() {
            let json = r#"{"type":"TogglePlayback"}"#.to_string();
            let parsed: Action = (&json).try_into().unwrap();
            assert!(matches!(parsed, Action::TogglePlayback));
        }

        #[test_log::test]
        fn test_try_from_owned_string() {
            let json = r#"{"type":"NextTrack"}"#.to_string();
            let parsed: Action = json.try_into().unwrap();
            assert!(matches!(parsed, Action::NextTrack));
        }
    }
}
