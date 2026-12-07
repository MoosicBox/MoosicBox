//! `InnerTube` models → `moosicbox_video_models` catalog types, with the
//! `Youtube` API source and string ids.

use moosicbox_music_models::{ApiSources, id::Id};
use moosicbox_video_models::{
    Channel, ChannelRef, Video, VideoPlaylist, VideoSource, best_thumbnail,
};
use moosicbox_youtube_models::innertube::{
    LiveStatus, VideoDetails, WatchPage, YtChannel, YtChannelRef, YtPlaylist, YtVideo,
};

use crate::API_SOURCE;

fn sources(id: &str) -> ApiSources {
    ApiSources::default().with_source(API_SOURCE.clone(), Id::String(id.to_string()))
}

/// A channel reference.
#[must_use]
pub fn channel_ref(channel: &YtChannelRef) -> ChannelRef {
    ChannelRef {
        id: Id::String(channel.id.clone()),
        name: channel.name.clone(),
    }
}

/// A video from a list. Lists only word the publish time relatively, so
/// [`Video::published_at`] is `None`; [`video_details`] and [`watch_video`]
/// have the date.
#[must_use]
pub fn video(video: &YtVideo) -> Video {
    #[allow(clippy::cast_precision_loss)]
    let duration = video.duration_secs.unwrap_or(0) as f64;
    Video {
        id: Id::String(video.id.clone()),
        title: video.title.clone(),
        duration,
        channel: video.channel.as_ref().map(channel_ref),
        published_at: None,
        description: video.description.clone(),
        thumbnails: video.thumbnails.clone(),
        view_count: video.view_count,
        is_live: video.live == LiveStatus::Live,
        source: VideoSource::Api(API_SOURCE.clone()),
        api_source: API_SOURCE.clone(),
        sources: sources(&video.id),
    }
}

/// A video from the `player` endpoint's metadata, with its publish date.
#[must_use]
pub fn video_details(details: &VideoDetails) -> Video {
    Video {
        published_at: details.published_at,
        ..video(&details.video)
    }
}

/// A video from a watch page, with its publish date.
#[must_use]
pub fn watch_video(page: &WatchPage) -> Video {
    Video {
        published_at: page.published_at,
        ..video(&page.video)
    }
}

/// A channel.
#[must_use]
pub fn channel(channel: &YtChannel) -> Channel {
    Channel {
        id: Id::String(channel.id.clone()),
        title: channel.title.clone(),
        handle: channel.handle.clone(),
        description: channel.description.clone(),
        thumbnails: channel.thumbnails.clone(),
        banner: best_thumbnail(&channel.banner).cloned(),
        subscriber_count: channel.subscriber_count,
        source: VideoSource::Api(API_SOURCE.clone()),
        api_source: API_SOURCE.clone(),
        sources: sources(&channel.id),
    }
}

/// A playlist.
#[must_use]
pub fn playlist(playlist: &YtPlaylist) -> VideoPlaylist {
    VideoPlaylist {
        id: Id::String(playlist.id.clone()),
        title: playlist.title.clone(),
        description: playlist.description.clone(),
        owner: playlist.owner.as_ref().map(channel_ref),
        item_count: playlist.video_count,
        thumbnails: playlist.thumbnails.clone(),
        source: VideoSource::Api(API_SOURCE.clone()),
        api_source: API_SOURCE.clone(),
        sources: sources(&playlist.id),
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_date_utils::chrono::NaiveDate;
    use moosicbox_video_models::Thumbnail;
    use moosicbox_youtube_models::innertube::{ItemsPage, PlaylistKind, Visibility};
    use pretty_assertions::assert_eq;

    use super::*;

    fn blender() -> YtChannelRef {
        YtChannelRef {
            id: "UCSMOQeBJ2RAnuFungnQOxLg".into(),
            name: "Blender".into(),
            handle: Some("@BlenderOfficial".into()),
        }
    }

    fn caminandes() -> YtVideo {
        YtVideo {
            id: "SkVqJ1SGeL0".into(),
            title: "Caminandes 3: Llamigos".into(),
            channel: Some(blender()),
            duration_secs: Some(150),
            thumbnails: vec![Thumbnail::new("https://i/1.jpg").with_size(1, 1)],
            view_count: Some(1_086_112),
            published_text: Some("10 years ago".into()),
            description: Some("Koro".into()),
            ..YtVideo::default()
        }
    }

    #[test]
    fn videos_carry_the_youtube_source_and_string_ids() {
        let converted = video(&caminandes());
        assert_eq!(converted.id, Id::String("SkVqJ1SGeL0".into()));
        assert!((converted.duration - 150.0).abs() < f64::EPSILON);
        assert_eq!(
            converted.channel,
            Some(ChannelRef {
                id: Id::String("UCSMOQeBJ2RAnuFungnQOxLg".into()),
                name: "Blender".into()
            })
        );
        assert_eq!(converted.published_at, None);
        assert_eq!(converted.view_count, Some(1_086_112));
        assert!(!converted.is_live);
        assert_eq!(converted.source, VideoSource::Api(API_SOURCE.clone()));
        assert_eq!(converted.api_source, *API_SOURCE);
        assert_eq!(
            converted.sources,
            ApiSources::default().with_source(API_SOURCE.clone(), Id::String("SkVqJ1SGeL0".into()))
        );
    }

    #[test]
    fn live_videos_have_no_duration() {
        let converted = video(&YtVideo {
            live: LiveStatus::Live,
            duration_secs: None,
            ..caminandes()
        });
        assert!(converted.is_live);
        assert!(converted.duration.abs() < f64::EPSILON);
    }

    #[test]
    fn details_and_watch_pages_add_the_publish_date() {
        let date = NaiveDate::from_ymd_opt(2016, 1, 30)
            .unwrap()
            .and_hms_opt(0, 5, 27)
            .unwrap();
        let details = VideoDetails {
            video: caminandes(),
            published_at: Some(date),
            live_start: None,
            keywords: vec![],
            category: None,
            available_countries: vec![],
            is_family_safe: true,
            is_live_content: false,
            visibility: Visibility::Public,
            like_count: None,
        };
        assert_eq!(video_details(&details).published_at, Some(date));

        let page = WatchPage {
            video: caminandes(),
            published_at: Some(date),
            channel_subscriber_count: None,
            related: ItemsPage::default(),
            playlist: None,
        };
        assert_eq!(watch_video(&page).published_at, Some(date));
    }

    #[test]
    fn channels_take_the_largest_banner() {
        let converted = channel(&YtChannel {
            id: "UC1".into(),
            title: "One".into(),
            handle: Some("@one".into()),
            banner: vec![
                Thumbnail::new("small").with_size(10, 2),
                Thumbnail::new("large").with_size(100, 20),
            ],
            subscriber_count: Some(5),
            ..YtChannel::default()
        });
        assert_eq!(converted.id, Id::String("UC1".into()));
        assert_eq!(converted.handle.as_deref(), Some("@one"));
        assert_eq!(
            converted.banner,
            Some(Thumbnail::new("large").with_size(100, 20))
        );
        assert_eq!(converted.subscriber_count, Some(5));
        assert_eq!(converted.api_source, *API_SOURCE);
    }

    #[test]
    fn playlists_keep_owner_and_count() {
        let converted = playlist(&YtPlaylist {
            id: "PL1".into(),
            title: "List".into(),
            kind: PlaylistKind::Playlist,
            owner: Some(blender()),
            video_count: Some(17),
            thumbnails: vec![],
            description: Some("d".into()),
        });
        assert_eq!(converted.id, Id::String("PL1".into()));
        assert_eq!(converted.owner.unwrap().name, "Blender");
        assert_eq!(converted.item_count, Some(17));
        assert_eq!(converted.description.as_deref(), Some("d"));
        assert_eq!(converted.source, VideoSource::Api(API_SOURCE.clone()));
    }
}
