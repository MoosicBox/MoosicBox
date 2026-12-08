//! Videos, channels, and video playlists of a video source added to and removed from
//! the library, linked to their ids at the source through `api_sources`, and listed by
//! the library's video API.

use std::sync::Arc;

use async_trait::async_trait;
use moosicbox_date_utils::chrono::parse_date_time;
use moosicbox_library::{
    db::{
        self,
        video::{self as video_db, VideoItemKind},
    },
    video::{self, LibraryVideoApi, LibraryVideoError},
};
use moosicbox_media_api::MediaApis;
use moosicbox_media_api::test_utils::{FakeVideoApi, LibraryChanges};
use moosicbox_music_api_models::{
    AudioQualityTier, MediaOrigin, MediaQualityRequest, MediaRef, MediaStreamSource, StreamFormat,
};
use moosicbox_music_models::{ApiSource, ApiSources, PlaybackQuality, id::Id};
use moosicbox_paging::PagingResult;
use moosicbox_video_api::VideoApi;
use moosicbox_video_models::{
    Channel, ChannelRef, Thumbnail, Video, VideoOrId, VideoPlaylist, VideoSource,
};
use pretty_assertions::assert_eq;
use switchy_database::{profiles::LibraryDatabase, query::SortDirection};

async fn library() -> LibraryDatabase {
    let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
    moosicbox_schema::migrate_library_sqlite(&*db)
        .await
        .unwrap();
    LibraryDatabase::from(Arc::new(db))
}

/// A fresh database on the `PostgreSQL` server `POSTGRES_TEST_URL` names, if it names one.
async fn postgres_library(name: &str) -> Option<LibraryDatabase> {
    use switchy_database_connection::{Credentials, init_postgres_sqlx};

    let url = std::env::var("POSTGRES_TEST_URL").ok()?;
    let admin = Credentials::from_url(&url).unwrap();
    let creds = Credentials::new(
        admin.host().to_string(),
        admin.port(),
        name.to_string(),
        admin.user().to_string(),
        admin.password().map(ToString::to_string),
    );
    let admin = init_postgres_sqlx(admin).await.unwrap();
    admin
        .exec_raw(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await
        .unwrap();
    admin
        .exec_raw(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    let db = init_postgres_sqlx(creds).await.unwrap();
    moosicbox_schema::migrate_library_postgres(&*db)
        .await
        .unwrap();
    Some(LibraryDatabase::from(Arc::new(db)))
}

fn tube() -> ApiSource {
    ApiSource::register("LibraryVideoTube", "Library Video Tube")
}

fn other_source() -> ApiSource {
    ApiSource::register("LibraryVideoOther", "Library Video Other")
}

fn sid(id: &str) -> Id {
    Id::String(id.to_string())
}

fn remote_video(id: &str, title: &str, channel: Option<(&str, &str)>) -> Video {
    Video {
        id: sid(id),
        title: title.to_string(),
        duration: 212.5,
        channel: channel.map(|(id, name)| ChannelRef::new(sid(id), name.to_string())),
        published_at: Some(parse_date_time("2009-10-25T06:57:33").unwrap()),
        description: Some(format!("About {title}")),
        thumbnails: vec![Thumbnail::new(format!("https://i/{id}.jpg")).with_size(480, 360)],
        view_count: Some(1_000_000),
        is_live: false,
        source: VideoSource::Api(tube()),
        api_source: tube(),
        sources: ApiSources::default().with_source(other_source(), sid(&format!("other-{id}"))),
        ..Video::default()
    }
}

fn remote_channel(id: &str, title: &str) -> Channel {
    Channel {
        id: sid(id),
        title: title.to_string(),
        handle: Some(format!("@{title}")),
        description: None,
        thumbnails: vec![Thumbnail::new(format!("https://i/{id}.jpg"))],
        banner: Some(Thumbnail::new("https://i/banner.jpg").with_size(2560, 424)),
        subscriber_count: Some(42),
        source: VideoSource::Api(tube()),
        api_source: tube(),
        sources: ApiSources::default(),
        video_count: None,
    }
}

fn remote_playlist(id: &str, title: &str, owner: Option<(&str, &str)>) -> VideoPlaylist {
    VideoPlaylist {
        id: sid(id),
        title: title.to_string(),
        description: Some("A playlist".into()),
        owner: owner.map(|(id, name)| ChannelRef::new(sid(id), name.to_string())),
        item_count: Some(2),
        thumbnails: vec![],
        source: VideoSource::Api(tube()),
        api_source: tube(),
        sources: ApiSources::default(),
    }
}

/// A source with three videos (two of channel `UC1`, which it knows, and one of
/// `UC2`, which it doesn't), and two playlists.
fn source() -> FakeVideoApi {
    FakeVideoApi::new(tube())
        .with_videos(vec![
            remote_video("v1", "One", Some(("UC1", "Channel One"))),
            remote_video("v2", "Two", Some(("UC2", "Channel Two"))),
            remote_video("v3", "Three", Some(("UC1", "Channel One"))),
            remote_video("v4", "Four", None),
        ])
        .with_channels(vec![remote_channel("UC1", "Channel One")])
        .with_playlist(
            remote_playlist("PL1", "Mix", Some(("UC1", "Channel One"))),
            vec![sid("v2"), sid("v1")],
        )
        .with_playlist(remote_playlist("PL2", "Other Mix", None), vec![sid("v1")])
        .with_library()
}

fn changes(api: &FakeVideoApi) -> LibraryChanges {
    api.changes.lock().unwrap().clone()
}

fn library_id(id: &Id) -> u64 {
    match id {
        Id::Number(id) => *id,
        Id::String(id) => panic!("library ids are numbers, not {id}"),
    }
}

/// The `(entity_type, entity_id, source, source_id)` of every `api_sources` row.
async fn api_sources(db: &LibraryDatabase) -> Vec<(String, u64, String, String)> {
    let mut rows = db
        .select("api_sources")
        .execute(&**db)
        .await
        .unwrap()
        .iter()
        .map(|row| {
            (
                row.get("entity_type")
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string(),
                row.get("entity_id").unwrap().as_u64().unwrap(),
                row.get("source").unwrap().as_str().unwrap().to_string(),
                row.get("source_id").unwrap().as_str().unwrap().to_string(),
            )
        })
        .collect::<Vec<_>>();
    rows.sort();
    rows
}

async fn listed_videos(api: &LibraryVideoApi) -> Vec<String> {
    api.videos(None, None, None)
        .await
        .unwrap()
        .with_rest_of_items_in_batches()
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.title)
        .collect()
}

async fn listed_channels(api: &LibraryVideoApi) -> Vec<String> {
    api.channels(None, None)
        .await
        .unwrap()
        .with_rest_of_items_in_batches()
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.title)
        .collect()
}

/// Adds a remote video, checks it's linked and listed, removes it, and checks it's
/// gone: the spec's scenario, on whichever database `db` is.
async fn add_link_list_remove(db: LibraryDatabase) {
    let remote = source();
    let library = LibraryVideoApi::new(db.clone());

    let added = video::add_video(&remote, &db, &sid("v1")).await.unwrap();
    let video_id = library_id(&added.id);
    let channel_id = library_id(&added.channel.as_ref().unwrap().id);
    assert_eq!(
        added,
        Video {
            id: Id::Number(video_id),
            api_source: ApiSource::library(),
            channel: Some(ChannelRef::new(Id::Number(channel_id), "Channel One")),
            sources: ApiSources::default()
                .with_source(tube(), sid("v1"))
                .with_source(other_source(), sid("other-v1")),
            ..remote_video("v1", "One", None)
        }
    );

    // Linked through api_sources, with the source asked to keep the video only.
    assert_eq!(
        api_sources(&db).await,
        vec![
            (
                "channels".to_string(),
                channel_id,
                "LibraryVideoTube".to_string(),
                "UC1".to_string()
            ),
            (
                "videos".to_string(),
                video_id,
                "LibraryVideoOther".to_string(),
                "other-v1".to_string()
            ),
            (
                "videos".to_string(),
                video_id,
                "LibraryVideoTube".to_string(),
                "v1".to_string()
            ),
        ]
    );
    assert_eq!(
        video_db::get_video_item_id_from_source(&db, VideoItemKind::Video, &tube(), &sid("v1"))
            .await
            .unwrap(),
        Some(video_id)
    );
    assert_eq!(changes(&remote).videos, vec!["add:v1".to_string()]);
    assert_eq!(changes(&remote).channels, Vec::<String>::new());

    // Listed by the library's video API, and looked up by library id.
    assert_eq!(listed_videos(&library).await, vec!["One".to_string()]);
    assert_eq!(
        library.video(&Id::Number(video_id)).await.unwrap(),
        Some(added.clone())
    );
    // Its channel came with it, but isn't one the user saved.
    assert_eq!(listed_channels(&library).await, Vec::<String>::new());
    let channel = library
        .channel(&Id::Number(channel_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        channel,
        Channel {
            id: Id::Number(channel_id),
            api_source: ApiSource::library(),
            sources: ApiSources::default().with_source(tube(), sid("UC1")),
            ..remote_channel("UC1", "Channel One")
        }
    );
    let channel_videos = library
        .channel_videos(&Id::Number(channel_id), None, None)
        .await
        .unwrap();
    assert_eq!(channel_videos.total(), Some(1));
    assert_eq!(channel_videos.page.into_items(), vec![added.clone()]);

    // Adding it again finds the same video.
    let again = video::add_video(&remote, &db, &sid("v1")).await.unwrap();
    assert_eq!(again, added);
    assert_eq!(listed_videos(&library).await, vec!["One".to_string()]);

    // Removing it forgets it here and at the source, and the channel that came
    // with it goes too.
    let removed = video::remove_video(&remote, &db, &sid("v1")).await.unwrap();
    assert_eq!(removed, added);
    assert_eq!(listed_videos(&library).await, Vec::<String>::new());
    assert_eq!(library.video(&Id::Number(video_id)).await.unwrap(), None);
    assert_eq!(
        library.channel(&Id::Number(channel_id)).await.unwrap(),
        None
    );
    assert_eq!(api_sources(&db).await, vec![]);
    assert_eq!(
        changes(&remote).videos,
        vec![
            "add:v1".to_string(),
            "add:v1".to_string(),
            "remove:v1".to_string()
        ]
    );

    // It isn't there to remove again.
    let error = video::remove_video(&remote, &db, &sid("v1"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            LibraryVideoError::NotInLibrary {
                kind: VideoItemKind::Video,
                ..
            }
        ),
        "{error:?}"
    );
}

#[test_log::test(switchy_async::test)]
async fn a_remote_video_is_added_linked_listed_and_removed() {
    add_link_list_remove(library().await).await;
}

#[test_log::test(switchy_async::test)]
async fn a_remote_video_is_added_linked_listed_and_removed_on_postgres() {
    let Some(db) = postgres_library("moosicbox_library_video_library").await else {
        return;
    };
    add_link_list_remove(db).await;
}

#[test_log::test(switchy_async::test)]
async fn adding_what_the_source_does_not_have_adds_nothing() {
    let db = library().await;
    let remote = source();

    for result in [
        video::add_video(&remote, &db, &sid("nope"))
            .await
            .map(|_| ()),
        video::add_channel(&remote, &db, &sid("nope"))
            .await
            .map(|_| ()),
        video::add_video_playlist(&remote, &db, &sid("nope"))
            .await
            .map(|_| ()),
    ] {
        let error = result.unwrap_err();
        assert!(
            matches!(error, LibraryVideoError::NotFound { .. }),
            "{error:?}"
        );
    }
    assert_eq!(api_sources(&db).await, vec![]);
    assert_eq!(changes(&remote), LibraryChanges::default());
    for table in [
        "videos",
        "channels",
        "video_playlists",
        "video_playlist_items",
    ] {
        assert_eq!(
            db.select(table).execute(&*db).await.unwrap().len(),
            0,
            "{table}"
        );
    }

    for result in [
        video::remove_video(&remote, &db, &sid("v1"))
            .await
            .map(|_| ()),
        video::remove_channel(&remote, &db, &sid("UC1"))
            .await
            .map(|_| ()),
        video::remove_video_playlist(&remote, &db, &sid("PL1"))
            .await
            .map(|_| ()),
    ] {
        let error = result.unwrap_err();
        assert!(
            matches!(error, LibraryVideoError::NotInLibrary { .. }),
            "{error:?}"
        );
    }
    assert_eq!(changes(&remote), LibraryChanges::default());
}

#[test_log::test(switchy_async::test)]
async fn a_source_without_a_library_still_adds_to_this_one() {
    let db = library().await;
    let remote = FakeVideoApi::new(tube()).with_videos(vec![remote_video("v1", "One", None)]);

    let added = video::add_video(&remote, &db, &sid("v1")).await.unwrap();
    assert_eq!(added.title, "One");
    assert_eq!(added.channel, None);
    assert_eq!(
        listed_videos(&LibraryVideoApi::new(db.clone())).await,
        vec!["One".to_string()]
    );

    // Its source can't forget it, but the library does.
    video::remove_video(&remote, &db, &sid("v1")).await.unwrap();
    assert_eq!(
        listed_videos(&LibraryVideoApi::new(db.clone())).await,
        Vec::<String>::new()
    );
}

/// A source that fails to keep or forget anything.
struct FailingSource(FakeVideoApi);

#[async_trait]
impl VideoApi for FailingSource {
    fn source(&self) -> &ApiSource {
        self.0.source()
    }

    async fn video(&self, video_id: &Id) -> Result<Option<Video>, moosicbox_video_api::Error> {
        self.0.video(video_id).await
    }

    async fn add_video(&self, _video_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        Err(moosicbox_video_api::Error::Unauthorized)
    }

    async fn remove_video(&self, _video_id: &Id) -> Result<(), moosicbox_video_api::Error> {
        Err(moosicbox_video_api::Error::Unauthorized)
    }

    async fn channel(
        &self,
        channel_id: &Id,
    ) -> Result<Option<Channel>, moosicbox_video_api::Error> {
        self.0.channel(channel_id).await
    }

    async fn channel_videos(
        &self,
        channel_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, moosicbox_video_api::Error> {
        self.0.channel_videos(channel_id, offset, limit).await
    }

    async fn video_playlist(
        &self,
        playlist_id: &Id,
    ) -> Result<Option<VideoPlaylist>, moosicbox_video_api::Error> {
        self.0.video_playlist(playlist_id).await
    }

    async fn video_playlist_items(
        &self,
        playlist_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<Video, moosicbox_video_api::Error> {
        self.0
            .video_playlist_items(playlist_id, offset, limit)
            .await
    }

    async fn video_source(
        &self,
        video: VideoOrId,
        quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, moosicbox_video_api::Error> {
        self.0.video_source(video, quality).await
    }

    async fn video_size(
        &self,
        video: VideoOrId,
        source: &MediaStreamSource,
        quality: PlaybackQuality,
    ) -> Result<Option<u64>, moosicbox_video_api::Error> {
        self.0.video_size(video, source, quality).await
    }
}

#[test_log::test(switchy_async::test)]
async fn a_source_failing_to_keep_a_video_adds_nothing_but_failing_to_forget_it_removes_it() {
    let db = library().await;
    let failing = FailingSource(source());

    let error = video::add_video(&failing, &db, &sid("v1"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            LibraryVideoError::VideoApi(moosicbox_video_api::Error::Unauthorized)
        ),
        "{error:?}"
    );
    assert_eq!(api_sources(&db).await, vec![]);

    // Added through a working source, then removed through the failing one.
    video::add_video(&source(), &db, &sid("v1")).await.unwrap();
    video::remove_video(&failing, &db, &sid("v1"))
        .await
        .unwrap();
    assert_eq!(
        listed_videos(&LibraryVideoApi::new(db.clone())).await,
        Vec::<String>::new()
    );
}

#[test_log::test(switchy_async::test)]
async fn a_playlist_is_added_with_its_videos_in_order_and_removed_with_its_own() {
    a_playlist_is_added_with_its_videos_in_order_and_removed_with_its_own_on(library().await).await;
}

#[test_log::test(switchy_async::test)]
async fn a_playlist_is_added_with_its_videos_in_order_and_removed_with_its_own_on_postgres() {
    let Some(db) = postgres_library("moosicbox_library_video_0").await else {
        return;
    };
    a_playlist_is_added_with_its_videos_in_order_and_removed_with_its_own_on(db).await;
}

async fn a_playlist_is_added_with_its_videos_in_order_and_removed_with_its_own_on(
    db: LibraryDatabase,
) {
    let remote = source();
    let library = LibraryVideoApi::new(db.clone());

    // `v1` is in both playlists; `v2` only in the first, and its channel is one the
    // source doesn't know, so it's added from the video's reference to it.
    let other = video::add_video_playlist(&remote, &db, &sid("PL2"))
        .await
        .unwrap();
    let playlist = video::add_video_playlist(&remote, &db, &sid("PL1"))
        .await
        .unwrap();
    assert_eq!(playlist.title, "Mix");
    assert_eq!(playlist.api_source, ApiSource::library());
    assert_eq!(
        playlist.sources,
        ApiSources::default().with_source(tube(), sid("PL1"))
    );
    let owner = playlist.owner.clone().unwrap();
    assert_eq!(owner.name, "Channel One");
    assert!(
        video_db::is_video_item_saved(&db, VideoItemKind::VideoPlaylist, library_id(&playlist.id))
            .await
            .unwrap(),
        "playlists are always saved"
    );
    assert_eq!(
        changes(&remote).playlists,
        vec!["add:PL2".to_string(), "add:PL1".to_string()]
    );

    let items = library
        .video_playlist_items(&playlist.id, None, None)
        .await
        .unwrap();
    assert_eq!(items.total(), Some(2));
    let items = items.page.into_items();
    assert_eq!(
        items.iter().map(|x| x.title.as_str()).collect::<Vec<_>>(),
        vec!["Two", "One"]
    );
    assert_eq!(
        items[0].channel.as_ref().map(|x| x.name.as_str()),
        Some("Channel Two")
    );
    let second_page = library
        .video_playlist_items(&playlist.id, Some(1), Some(1))
        .await
        .unwrap()
        .page
        .into_items();
    assert_eq!(second_page, vec![items[1].clone()]);

    // Each video was added once, and both channels are in the library, but the user
    // saved none of them.
    assert_eq!(db.select("videos").execute(&*db).await.unwrap().len(), 2);
    assert_eq!(db.select("channels").execute(&*db).await.unwrap().len(), 2);
    assert_eq!(listed_videos(&library).await, Vec::<String>::new());
    assert_eq!(listed_channels(&library).await, Vec::<String>::new());
    let channel_two =
        video_db::get_channel(&db, library_id(&items[0].channel.as_ref().unwrap().id))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(channel_two.handle, None);
    assert_eq!(
        channel_two.sources,
        ApiSources::default().with_source(tube(), sid("UC2"))
    );

    let owned = library
        .channel_playlists(&owner.id, None, None)
        .await
        .unwrap()
        .page
        .into_items();
    assert_eq!(owned, vec![playlist.clone()]);
    assert_eq!(
        library
            .video_playlists(None, None)
            .await
            .unwrap()
            .page
            .into_items()
            .into_iter()
            .map(|x| x.title)
            .collect::<Vec<_>>(),
        vec!["Mix".to_string(), "Other Mix".to_string()]
    );

    // Removing the playlist takes `v2` (only in it) but not `v1` (in the other).
    let removed = video::remove_video_playlist(&remote, &db, &sid("PL1"))
        .await
        .unwrap();
    assert_eq!(removed, playlist);
    assert_eq!(library.video_playlist(&playlist.id).await.unwrap(), None);
    assert_eq!(library.video(&items[0].id).await.unwrap(), None);
    let other_items = library
        .video_playlist_items(&other.id, None, None)
        .await
        .unwrap()
        .page
        .into_items();
    assert_eq!(other_items, vec![items[1].clone()]);
    assert_eq!(
        changes(&remote).playlists,
        vec![
            "add:PL2".to_string(),
            "add:PL1".to_string(),
            "remove:PL1".to_string()
        ]
    );
    // `v2`'s channel went with it; `v1`'s stays for it.
    let sources = api_sources(&db).await;
    assert_eq!(
        sources
            .iter()
            .map(|(kind, _, _, id)| format!("{kind}:{id}"))
            .collect::<Vec<_>>(),
        vec![
            "channels:UC1".to_string(),
            "video_playlists:PL2".to_string(),
            "videos:other-v1".to_string(),
            "videos:v1".to_string(),
        ]
    );

    // Adding a video that's in the library through a playlist saves it, and the
    // source is asked to keep it.
    let one = video::add_video(&remote, &db, &sid("v1")).await.unwrap();
    assert_eq!(one, items[1]);
    assert_eq!(changes(&remote).videos, vec!["add:v1".to_string()]);
    assert_eq!(listed_videos(&library).await, vec!["One".to_string()]);

    // A saved video stays when its playlist goes.
    video::remove_video_playlist(&remote, &db, &sid("PL2"))
        .await
        .unwrap();
    assert_eq!(listed_videos(&library).await, vec!["One".to_string()]);
    assert_eq!(library.video(&one.id).await.unwrap(), Some(one.clone()));

    // Removing a video in a playlist leaves it there, no longer saved.
    let other = video::add_video_playlist(&remote, &db, &sid("PL2"))
        .await
        .unwrap();
    video::remove_video(&remote, &db, &sid("v1")).await.unwrap();
    assert_eq!(listed_videos(&library).await, Vec::<String>::new());
    assert_eq!(
        library
            .video_playlist_items(&other.id, None, None)
            .await
            .unwrap()
            .page
            .into_items(),
        vec![one.clone()]
    );

    // With its last playlist gone, nothing is left.
    video::remove_video_playlist(&remote, &db, &sid("PL2"))
        .await
        .unwrap();
    assert_eq!(api_sources(&db).await, vec![]);
    for table in [
        "videos",
        "channels",
        "video_playlists",
        "video_playlist_items",
    ] {
        assert_eq!(
            db.select(table).execute(&*db).await.unwrap().len(),
            0,
            "{table}"
        );
    }
}

#[test_log::test(switchy_async::test)]
async fn a_channel_is_saved_as_a_subscription_and_stays_for_its_videos() {
    a_channel_is_saved_as_a_subscription_and_stays_for_its_videos_on(library().await).await;
}

#[test_log::test(switchy_async::test)]
async fn a_channel_is_saved_as_a_subscription_and_stays_for_its_videos_on_postgres() {
    let Some(db) = postgres_library("moosicbox_library_video_1").await else {
        return;
    };
    a_channel_is_saved_as_a_subscription_and_stays_for_its_videos_on(db).await;
}

async fn a_channel_is_saved_as_a_subscription_and_stays_for_its_videos_on(db: LibraryDatabase) {
    let remote = source();
    let library = LibraryVideoApi::new(db.clone());

    let video = video::add_video(&remote, &db, &sid("v3")).await.unwrap();
    // The video's channel is already in the library; adding it saves it, and the
    // source subscribes.
    assert_eq!(listed_channels(&library).await, Vec::<String>::new());
    let channel_id = library_id(&video.channel.clone().unwrap().id);
    assert!(
        !video_db::is_video_item_saved(&db, VideoItemKind::Channel, channel_id)
            .await
            .unwrap()
    );
    assert!(
        video_db::is_video_item_saved(&db, VideoItemKind::Video, library_id(&video.id))
            .await
            .unwrap()
    );
    let channel = video::add_channel(&remote, &db, &sid("UC1")).await.unwrap();
    assert_eq!(
        Some(channel.id.clone()),
        video.channel.clone().map(|x| x.id)
    );
    assert!(
        video_db::is_video_item_saved(&db, VideoItemKind::Channel, channel_id)
            .await
            .unwrap()
    );
    assert_eq!(changes(&remote).channels, vec!["add:UC1".to_string()]);
    assert_eq!(
        listed_channels(&library).await,
        vec!["Channel One".to_string()]
    );

    let removed = video::remove_channel(&remote, &db, &sid("UC1"))
        .await
        .unwrap();
    assert_eq!(removed, channel);
    assert_eq!(listed_channels(&library).await, Vec::<String>::new());
    assert_eq!(
        changes(&remote).channels,
        vec!["add:UC1".to_string(), "remove:UC1".to_string()]
    );
    // Its video keeps it, no longer saved.
    assert!(
        !video_db::is_video_item_saved(&db, VideoItemKind::Channel, channel_id)
            .await
            .unwrap()
    );
    assert!(
        !video_db::is_video_item_saved(&db, VideoItemKind::VideoPlaylist, 12_345)
            .await
            .unwrap(),
        "no such playlist"
    );
    assert_eq!(library.video(&video.id).await.unwrap(), Some(video.clone()));
    assert_eq!(
        library.channel(&channel.id).await.unwrap(),
        Some(channel.clone())
    );
    assert_eq!(
        library
            .channel_videos(&channel.id, None, None)
            .await
            .unwrap()
            .page
            .into_items(),
        vec![video.clone()]
    );

    // A channel nothing has goes when it's removed.
    video::add_channel(&remote, &db, &sid("UC1")).await.unwrap();
    video::remove_video(&remote, &db, &sid("v3")).await.unwrap();
    assert_eq!(
        listed_channels(&library).await,
        vec!["Channel One".to_string()]
    );
    video::remove_channel(&remote, &db, &sid("UC1"))
        .await
        .unwrap();
    assert_eq!(library.channel(&channel.id).await.unwrap(), None);
    assert_eq!(api_sources(&db).await, vec![]);

    // A channel the source has no more is added from the video's reference to it.
    let two = video::add_video(&remote, &db, &sid("v2")).await.unwrap();
    let channel_two = library
        .channel(&two.channel.unwrap().id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(channel_two.title, "Channel Two");
    assert_eq!(channel_two.source, VideoSource::Api(tube()));
}

#[test_log::test(switchy_async::test)]
async fn hidden_items_are_left_out_of_listings_and_adding_them_shows_them_again() {
    hidden_items_are_left_out_of_listings_and_adding_them_shows_them_again_on(library().await)
        .await;
}

#[test_log::test(switchy_async::test)]
async fn hidden_items_are_left_out_of_listings_and_adding_them_shows_them_again_on_postgres() {
    let Some(db) = postgres_library("moosicbox_library_video_2").await else {
        return;
    };
    hidden_items_are_left_out_of_listings_and_adding_them_shows_them_again_on(db).await;
}

async fn hidden_items_are_left_out_of_listings_and_adding_them_shows_them_again_on(
    db: LibraryDatabase,
) {
    let remote = source();
    let library = LibraryVideoApi::new(db.clone());

    let one = video::add_video(&remote, &db, &sid("v1")).await.unwrap();
    let three = video::add_video(&remote, &db, &sid("v3")).await.unwrap();
    let channel_id = one.channel.clone().unwrap().id;

    video::set_hidden(&db, VideoItemKind::Video, library_id(&one.id), true)
        .await
        .unwrap();
    assert_eq!(listed_videos(&library).await, vec!["Three".to_string()]);
    assert_eq!(
        library
            .channel_videos(&channel_id, None, None)
            .await
            .unwrap()
            .page
            .into_items(),
        vec![three]
    );
    // Asked for by id, it's still there.
    assert_eq!(library.video(&one.id).await.unwrap(), Some(one.clone()));
    let by_ids = library
        .videos(Some(&[one.id.clone(), sid("not-a-library-id")]), None, None)
        .await
        .unwrap()
        .page
        .into_items();
    assert_eq!(by_ids, vec![one.clone()]);

    // Adding it again by library id or by its source's id shows it again.
    library.add_video(&one.id).await.unwrap();
    assert_eq!(
        listed_videos(&library).await,
        vec!["Three".to_string(), "One".to_string()]
    );
    video::set_hidden(&db, VideoItemKind::Video, library_id(&one.id), true)
        .await
        .unwrap();
    video::add_video(&remote, &db, &sid("v1")).await.unwrap();
    assert_eq!(listed_videos(&library).await.len(), 2);

    video::add_channel(&remote, &db, &sid("UC1")).await.unwrap();
    assert_eq!(
        listed_channels(&library).await,
        vec!["Channel One".to_string()]
    );
    video::set_hidden(&db, VideoItemKind::Channel, library_id(&channel_id), true)
        .await
        .unwrap();
    assert_eq!(listed_channels(&library).await, Vec::<String>::new());
    library.add_channel(&channel_id).await.unwrap();
    assert_eq!(
        listed_channels(&library).await,
        vec!["Channel One".to_string()]
    );

    let error = video::set_hidden(&db, VideoItemKind::VideoPlaylist, 999, true)
        .await
        .unwrap_err();
    assert!(
        matches!(error, LibraryVideoError::NotInLibrary { .. }),
        "{error:?}"
    );
}

#[test_log::test(switchy_async::test)]
async fn the_library_api_pages_by_library_id_and_has_no_streams() {
    the_library_api_pages_by_library_id_and_has_no_streams_on(library().await).await;
}

#[test_log::test(switchy_async::test)]
async fn the_library_api_pages_by_library_id_and_has_no_streams_on_postgres() {
    let Some(db) = postgres_library("moosicbox_library_video_3").await else {
        return;
    };
    the_library_api_pages_by_library_id_and_has_no_streams_on(db).await;
}

async fn the_library_api_pages_by_library_id_and_has_no_streams_on(db: LibraryDatabase) {
    let remote = source();
    let library = LibraryVideoApi::new(db.clone());
    for id in ["v1", "v2", "v3", "v4"] {
        video::add_video(&remote, &db, &sid(id)).await.unwrap();
    }

    assert_eq!(library.source(), &ApiSource::library());
    assert!(library.supports_library());
    assert!(!library.supports_search());

    // Most recently added first, a page at a time.
    let page = library.videos(None, Some(1), Some(2)).await.unwrap();
    assert_eq!(page.total(), Some(4));
    assert!(page.has_more());
    assert_eq!(
        page.page
            .items()
            .iter()
            .map(|x| x.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Three", "Two"]
    );
    let rest = page.rest_of_items().await.unwrap();
    assert_eq!(
        rest.iter().map(|x| x.title.as_str()).collect::<Vec<_>>(),
        vec!["One"]
    );

    // A batch lookup answers in the ids' order (a library id as a number or
    // a string), leaving out the ones the library lacks.
    let all = library
        .videos(None, None, None)
        .await
        .unwrap()
        .page
        .into_items();
    let (first, last) = (all[3].id.clone(), all[0].id.clone());
    let looked_up = library
        .lookup_videos(&[
            first.clone(),
            sid("v1"),
            Id::Number(999),
            sid(&last.to_string()),
            first,
        ])
        .await
        .unwrap();
    assert_eq!(
        looked_up
            .iter()
            .map(|x| x.title.as_str())
            .collect::<Vec<_>>(),
        vec!["One", "Four", "One"]
    );

    // Ids that aren't library ids find nothing.
    assert_eq!(library.video(&sid("v1")).await.unwrap(), None);
    assert_eq!(library.channel(&sid("UC1")).await.unwrap(), None);
    assert_eq!(library.video_playlist(&sid("PL1")).await.unwrap(), None);
    assert_eq!(
        library
            .channel_videos(&sid("UC1"), None, None)
            .await
            .unwrap()
            .total(),
        Some(0)
    );
    assert_eq!(
        library
            .video_playlist_items(&sid("PL1"), None, None)
            .await
            .unwrap()
            .total(),
        Some(0)
    );

    // The library keeps no video files.
    let one = library
        .videos(None, Some(3), Some(1))
        .await
        .unwrap()
        .page
        .into_items();
    assert!(
        library
            .video_source(
                VideoOrId::Video(Box::new(one[0].clone())),
                MediaQualityRequest::audio_only(AudioQualityTier::Highest)
            )
            .await
            .unwrap()
            .is_none()
    );

    // Adding by an id the library doesn't have fails, and removing by library id
    // removes it.
    let error = library.add_video(&Id::Number(999)).await.unwrap_err();
    assert!(
        error.to_string().contains("isn't in the library"),
        "{error}"
    );
    library.remove_video(&one[0].id).await.unwrap();
    assert_eq!(
        library.videos(None, None, None).await.unwrap().total(),
        Some(3)
    );
    let error = library.remove_video(&one[0].id).await.unwrap_err();
    assert!(
        error.to_string().contains("isn't in the library"),
        "{error}"
    );
}

#[test_log::test(switchy_async::test)]
async fn clearing_the_library_deletes_its_videos_channels_and_playlists() {
    clearing_the_library_deletes_its_videos_channels_and_playlists_on(library().await).await;
}

#[test_log::test(switchy_async::test)]
async fn clearing_the_library_deletes_its_videos_channels_and_playlists_on_postgres() {
    let Some(db) = postgres_library("moosicbox_library_video_4").await else {
        return;
    };
    clearing_the_library_deletes_its_videos_channels_and_playlists_on(db).await;
}

async fn clearing_the_library_deletes_its_videos_channels_and_playlists_on(db: LibraryDatabase) {
    let remote = source();
    video::add_video_playlist(&remote, &db, &sid("PL1"))
        .await
        .unwrap();
    db.insert("api_sources")
        .value("entity_type", "albums")
        .value("entity_id", 1)
        .value("source", "Tidal")
        .value("source_id", "123")
        .execute(&*db)
        .await
        .unwrap();

    let cleared = db::clear_library(&db).await.unwrap();
    assert_eq!(cleared.videos, 2);
    assert_eq!(cleared.channels, 2);
    assert_eq!(cleared.video_playlists, 1);
    assert_eq!(api_sources(&db).await, vec![]);
    for table in [
        "videos",
        "channels",
        "video_playlists",
        "video_playlist_items",
    ] {
        assert_eq!(
            db.select(table).execute(&*db).await.unwrap().len(),
            0,
            "{table}"
        );
    }
}

#[test_log::test(switchy_async::test)]
async fn a_library_video_from_another_source_keeps_where_it_comes_from() {
    let db = library().await;
    let remote = source();
    let added = video::add_video(&remote, &db, &sid("v4")).await.unwrap();

    let rows = db
        .select("videos")
        .columns(&["source", "api_sources", "thumbnails"])
        .sort("id", SortDirection::Asc)
        .execute(&*db)
        .await
        .unwrap();
    assert_eq!(
        rows[0].get("source").unwrap().as_str(),
        Some("API:LibraryVideoTube")
    );
    let stored: ApiSources =
        serde_json::from_str(rows[0].get("api_sources").unwrap().as_str().unwrap()).unwrap();
    assert_eq!(stored, added.sources);
    assert_eq!(added.source, VideoSource::Api(tube()));
    assert_eq!(
        added.thumbnails,
        remote_video("v4", "Four", None).thumbnails
    );
}

#[test_log::test(switchy_async::test)]
async fn refreshing_a_playlist_follows_its_source() {
    refreshing_a_playlist_follows_its_source_on(library().await).await;
}

#[test_log::test(switchy_async::test)]
async fn refreshing_a_playlist_follows_its_source_on_postgres() {
    let Some(db) = postgres_library("moosicbox_library_video_refresh").await else {
        return;
    };
    refreshing_a_playlist_follows_its_source_on(db).await;
}

async fn refreshing_a_playlist_follows_its_source_on(db: LibraryDatabase) {
    let library = LibraryVideoApi::new(db.clone());
    let before = source();
    let playlist = video::add_video_playlist(&before, &db, &sid("PL1"))
        .await
        .unwrap();
    video::add_video_playlist(&before, &db, &sid("PL2"))
        .await
        .unwrap();
    // `v2` is only in PL1; `v1` is in both.
    let titles = |videos: Vec<Video>| videos.into_iter().map(|x| x.title).collect::<Vec<_>>();
    let items = |id: Id| {
        let library = library.clone();
        async move {
            library
                .video_playlist_items(&id, None, None)
                .await
                .unwrap()
                .with_rest_of_items_in_batches()
                .await
                .unwrap()
        }
    };
    assert_eq!(titles(items(playlist.id.clone()).await), ["Two", "One"]);

    // The source's PL1 now holds `v3` then `v1`, under a new title and owner-less.
    let after = FakeVideoApi::new(tube())
        .with_videos(vec![
            remote_video("v1", "One", Some(("UC1", "Channel One"))),
            remote_video("v2", "Two", Some(("UC2", "Channel Two"))),
            remote_video("v3", "Three", Some(("UC1", "Channel One"))),
        ])
        .with_channels(vec![remote_channel("UC1", "Channel One")])
        .with_playlist(
            VideoPlaylist {
                item_count: Some(2),
                ..remote_playlist("PL1", "Renamed Mix", None)
            },
            vec![sid("v3"), sid("v1")],
        )
        .with_library();
    let refreshed = video::refresh_video_playlist(&after, &db, &sid("PL1"))
        .await
        .unwrap();
    assert_eq!(refreshed.id, playlist.id);
    assert_eq!(refreshed.title, "Renamed Mix");
    assert_eq!(refreshed.owner, None);
    assert_eq!(refreshed.item_count, Some(2));
    assert_eq!(titles(items(playlist.id.clone()).await), ["Three", "One"]);
    assert_eq!(
        changes(&after),
        LibraryChanges::default(),
        "the source isn't asked to keep anything"
    );

    // `v2` was only in PL1 and not saved, so it went, with its channel.
    let sources = api_sources(&db).await;
    let ids = sources
        .iter()
        .map(|(kind, _, _, id)| format!("{kind}:{id}"))
        .collect::<Vec<_>>();
    assert!(!ids.contains(&"videos:v2".to_string()), "{ids:?}");
    assert!(!ids.contains(&"channels:UC2".to_string()), "{ids:?}");
    assert!(ids.contains(&"videos:v3".to_string()), "{ids:?}");
    assert_eq!(db.select("videos").execute(&*db).await.unwrap().len(), 2);
    assert_eq!(listed_videos(&library).await, Vec::<String>::new());

    // A saved video stays when a refresh drops it.
    video::add_video(&after, &db, &sid("v3")).await.unwrap();
    let emptied = FakeVideoApi::new(tube())
        .with_playlist(remote_playlist("PL1", "Renamed Mix", None), vec![])
        .with_library();
    video::refresh_video_playlist(&emptied, &db, &sid("PL1"))
        .await
        .unwrap();
    assert_eq!(items(playlist.id.clone()).await, vec![]);
    assert_eq!(listed_videos(&library).await, ["Three".to_string()]);

    // Not in the library, gone from the source, or the library itself: errors.
    assert!(matches!(
        video::refresh_video_playlist(&after, &db, &sid("PL9")).await,
        Err(LibraryVideoError::NotInLibrary { .. })
    ));
    assert!(matches!(
        video::refresh_video_playlist(&FakeVideoApi::new(tube()), &db, &sid("PL1")).await,
        Err(LibraryVideoError::NotFound { .. })
    ));
    assert!(matches!(
        video::refresh_video_playlist(&library, &db, &playlist.id).await,
        Err(LibraryVideoError::NotInLibrary { .. })
    ));
}

#[test_log::test(switchy_async::test)]
async fn a_downloaded_video_plays_its_file() {
    a_downloaded_video_plays_its_file_on(library().await).await;
}

#[test_log::test(switchy_async::test)]
async fn a_downloaded_video_plays_its_file_on_postgres() {
    let Some(db) = postgres_library("moosicbox_library_video_6").await else {
        return;
    };
    a_downloaded_video_plays_its_file_on(db).await;
}

async fn a_downloaded_video_plays_its_file_on(db: LibraryDatabase) {
    let remote = source();
    let library = LibraryVideoApi::new(db.clone());
    let one = video::add_video(&remote, &db, &sid("v1")).await.unwrap();
    let two = video::add_video(&remote, &db, &sid("v2")).await.unwrap();
    let Id::Number(one_id) = one.id else {
        panic!("not a library id: {}", one.id);
    };
    let Id::Number(two_id) = two.id else {
        panic!("not a library id: {}", two.id);
    };
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("One_v1.opus");
    std::fs::write(&file, b"OggS and the rest").unwrap();
    let path = file.to_str().unwrap().to_string();
    let quality = MediaQualityRequest::audio_only(AudioQualityTier::Highest);

    // Before the download, the video plays from its source.
    assert_eq!(video_db::get_video_file(&db, one_id).await.unwrap(), None);
    assert!(
        library
            .video_source(VideoOrId::Id(one.id.clone()), quality)
            .await
            .unwrap()
            .is_none()
    );

    assert!(video_db::set_video_file(&db, one_id, &path).await.unwrap());
    assert!(!video_db::set_video_file(&db, 999, &path).await.unwrap());
    assert_eq!(
        video_db::get_video_file(&db, one_id).await.unwrap(),
        Some(path.clone())
    );
    assert_eq!(video_db::get_video_file(&db, two_id).await.unwrap(), None);
    assert_eq!(
        video_db::get_video_files(&db).await.unwrap(),
        vec![path.clone()]
    );

    // The library video is local now, still linked to its id at the source.
    let local = library.video(&one.id).await.unwrap().unwrap();
    assert_eq!(local.source, VideoSource::Local);
    assert_eq!(local.sources, one.sources);
    assert_eq!(
        video_db::get_video_item_id_from_source(&db, VideoItemKind::Video, &tube(), &sid("v1"))
            .await
            .unwrap(),
        Some(one_id)
    );

    let MediaStreamSource::LocalFilePath {
        path: served,
        format,
        media,
    } = library
        .video_source(VideoOrId::Video(Box::new(local.clone())), quality)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("not a local file");
    };
    assert_eq!(served, path);
    assert_eq!(format, StreamFormat::from_extension("opus").unwrap());
    assert_eq!(media, MediaRef::video(one_id, MediaOrigin::Local));
    let source = library
        .video_source(VideoOrId::Id(one.id.clone()), quality)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        library
            .video_size(
                VideoOrId::Id(one.id.clone()),
                &source,
                PlaybackQuality::default()
            )
            .await
            .unwrap(),
        Some(17)
    );

    // Resolving the library video plays its file, not the source's stream.
    let apis = MediaApis::from_apis(
        [],
        [Arc::new(Box::new(library.clone()) as Box<dyn VideoApi>)],
    );
    let resolved = apis
        .resolve_source(&MediaRef::video(one_id, MediaOrigin::Local), quality)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(&resolved, MediaStreamSource::LocalFilePath { path: x, .. } if *x == path),
        "{resolved:?}"
    );

    // It's the download of its source's video, which plays it too, and it's
    // listed with the downloads; the other video isn't downloaded.
    assert_eq!(
        library.downloaded_video(&tube(), &sid("v1")).await.unwrap(),
        Some(local.clone())
    );
    assert_eq!(
        library.downloaded_video(&tube(), &sid("v2")).await.unwrap(),
        None
    );
    assert_eq!(
        library
            .downloaded_video(&ApiSource::library(), &one.id)
            .await
            .unwrap(),
        None,
        "the library's own video isn't a download of itself"
    );
    assert!(library.supports_downloads());
    let downloads = library.downloaded_videos(Some(0), Some(10)).await.unwrap();
    assert_eq!(downloads.total(), Some(1));
    assert_eq!(
        downloads
            .iter()
            .map(|video| video.id.clone())
            .collect::<Vec<_>>(),
        vec![one.id.clone()]
    );
    let apis = MediaApis::from_apis(
        [],
        [
            Arc::new(Box::new(remote.clone()) as Box<dyn VideoApi>),
            Arc::new(Box::new(library.clone()) as Box<dyn VideoApi>),
        ],
    );
    let resolved = apis
        .resolve_source(&MediaRef::video(sid("v1"), tube()), quality)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(&resolved, MediaStreamSource::LocalFilePath { path: x, .. } if *x == path),
        "{resolved:?}"
    );

    // A file of no known format, or one that is gone, is no stream.
    let unknown = directory.path().join("One_v1.part");
    std::fs::write(&unknown, b"?").unwrap();
    video_db::set_video_file(&db, one_id, unknown.to_str().unwrap())
        .await
        .unwrap();
    assert!(
        library
            .video_source(VideoOrId::Id(one.id.clone()), quality)
            .await
            .unwrap()
            .is_none()
    );
    std::fs::remove_file(&file).unwrap();
    video_db::set_video_file(&db, one_id, &path).await.unwrap();
    assert!(
        library
            .video_source(VideoOrId::Id(one.id.clone()), quality)
            .await
            .unwrap()
            .is_none()
    );
    // Its file gone, it's no download to play
    assert_eq!(
        library.downloaded_video(&tube(), &sid("v1")).await.unwrap(),
        None
    );

    // Neither is anything for an id that isn't a library id.
    assert!(
        library
            .video_source(VideoOrId::Id(sid("v1")), quality)
            .await
            .unwrap()
            .is_none()
    );
}
