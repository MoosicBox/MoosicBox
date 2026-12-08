//! `InnerTube` models → `moosicbox_video_models` catalog types, with the
//! `Youtube` API source and string ids.

use moosicbox_date_utils::chrono::{DateTime, NaiveDateTime, Timelike as _, Utc};
use moosicbox_music_models::{ApiSources, id::Id};
use moosicbox_video_models::{
    Channel, ChannelRef, Video, VideoPage, VideoPlaylist, VideoSource, best_thumbnail,
};
use moosicbox_youtube_models::innertube::{
    LiveStatus, VideoDetails, WatchPage, YtChannel, YtChannelRef, YtPlaylist, YtVideo,
};

use crate::{API_SOURCE, innertube::parse::parse_relative_date};

fn sources(id: &str) -> ApiSources {
    ApiSources::default().with_source(API_SOURCE.clone(), Id::String(id.to_string()))
}

/// Now (`switchy_time`), in UTC, to the second: what relative publish
/// times count from, which are no more precise than that.
fn now() -> NaiveDateTime {
    let now = DateTime::<Utc>::from(switchy_time::now()).naive_utc();
    now.with_nanosecond(0).unwrap_or(now)
}

/// A channel reference, with the avatar shown beside the item.
#[must_use]
pub fn channel_ref(channel: &YtChannelRef) -> ChannelRef {
    ChannelRef::new(Id::String(channel.id.clone()), channel.name.clone())
        .with_thumbnails(channel.thumbnails.clone())
}

/// A video from a list, its relative publish text dated counting from now
/// (see [`video_at`]).
#[must_use]
pub fn video(video: &YtVideo) -> Video {
    video_at(video, now())
}

/// A video from a list, its publish date approximate counting from `now`.
///
/// Lists only word the publish time relatively ("3 weeks ago"), so
/// [`Video::published_at`] is the date that works out to, and
/// [`Video::published_text`] keeps the words; [`video_details`] and
/// [`watch_video`] have the exact date.
#[must_use]
pub fn video_at(video: &YtVideo, now: NaiveDateTime) -> Video {
    #[allow(clippy::cast_precision_loss)]
    let duration = video.duration_secs.unwrap_or(0) as f64;
    Video {
        id: Id::String(video.id.clone()),
        title: video.title.clone(),
        duration,
        channel: video.channel.as_ref().map(channel_ref),
        published_at: video
            .published_text
            .as_deref()
            .and_then(|text| parse_relative_date(text, now)),
        description: video.description.clone(),
        thumbnails: video.thumbnails.clone(),
        view_count: video.view_count,
        is_live: video.live == LiveStatus::Live,
        source: VideoSource::Api(API_SOURCE.clone()),
        api_source: API_SOURCE.clone(),
        sources: sources(&video.id),
        published_text: video.published_text.clone(),
        like_count: None,
        is_upcoming: video.live == LiveStatus::Upcoming,
        is_short: video.is_short,
        members_only: video.members_only,
        keywords: vec![],
        category: None,
        chapters: vec![],
    }
}

/// A video from the `player` endpoint's metadata: its exact publish time,
/// likes, tags, and category.
#[must_use]
pub fn video_details(details: &VideoDetails) -> Video {
    let video = video(&details.video);
    Video {
        published_at: details.published_at.or(video.published_at),
        like_count: details.like_count,
        keywords: details.keywords.clone(),
        category: details.category.clone(),
        ..video
    }
}

/// A video from a watch page: its publish date, likes, chapters, and its
/// channel's avatar.
#[must_use]
pub fn watch_video(page: &WatchPage) -> Video {
    let video = video(&page.video);
    Video {
        published_at: page.published_at.or(video.published_at),
        like_count: page.like_count,
        chapters: page.chapters.clone(),
        ..video
    }
}

/// A video's page from its watch page and, when it could be had, its
/// `player` metadata.
///
/// The watch page has the chapters, likes, channel (with its avatar and
/// subscribers), and related videos; the metadata the duration, thumbnails,
/// exact view count and publish time, tags, and category, which a watch page
/// lacks.
#[must_use]
pub fn video_page(page: &WatchPage, details: Option<&VideoDetails>) -> VideoPage {
    let watched = watch_video(page);
    let video = match details {
        Some(details) => {
            let detailed = video_details(details);
            Video {
                title: if watched.title.is_empty() {
                    detailed.title
                } else {
                    watched.title
                },
                channel: watched.channel.or(detailed.channel),
                description: watched.description.or(detailed.description),
                like_count: watched.like_count.or(detailed.like_count),
                published_text: watched.published_text,
                chapters: watched.chapters,
                is_live: watched.is_live || detailed.is_live,
                ..detailed
            }
        }
        None => watched,
    };
    VideoPage {
        video,
        channel_subscriber_count: page.channel_subscriber_count,
        related: page.related.items.iter().map(self::video).collect(),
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
        video_count: channel.video_count,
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
            thumbnails: vec![Thumbnail::new("https://yt3/avatar").with_size(68, 68)],
        }
    }

    fn at(date: &str) -> NaiveDateTime {
        moosicbox_date_utils::chrono::parse_date_time(date).unwrap()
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
        let converted = video_at(&caminandes(), at("2026-12-07T12:00:00Z"));
        assert_eq!(converted.id, Id::String("SkVqJ1SGeL0".into()));
        assert!((converted.duration - 150.0).abs() < f64::EPSILON);
        assert_eq!(
            converted.channel,
            Some(
                ChannelRef::new("UCSMOQeBJ2RAnuFungnQOxLg", "Blender")
                    .with_thumbnails(vec![Thumbnail::new("https://yt3/avatar").with_size(68, 68)])
            )
        );
        // "10 years ago", counting 365 days a year
        assert_eq!(converted.published_at, Some(at("2016-12-09T12:00:00Z")));
        assert_eq!(converted.published_text.as_deref(), Some("10 years ago"));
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
    fn list_flags_carry_over() {
        let converted = video(&YtVideo {
            is_short: true,
            members_only: true,
            live: LiveStatus::Upcoming,
            published_text: Some("Scheduled for 12/31/26, 8:00 PM".into()),
            ..caminandes()
        });
        assert!(converted.is_short);
        assert!(converted.members_only);
        assert!(converted.is_upcoming);
        assert!(!converted.is_live);
        // A schedule isn't a publish time.
        assert_eq!(converted.published_at, None);
        assert_eq!(
            converted.published_text.as_deref(),
            Some("Scheduled for 12/31/26, 8:00 PM")
        );
        assert_eq!(video(&YtVideo::default()).published_at, None);
        // Counting from now, to the second.
        let published = video(&caminandes()).published_at.unwrap();
        assert_eq!(published.nanosecond(), 0);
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
            like_count: None,
            chapters: vec![],
            related: ItemsPage::default(),
            playlist: None,
        };
        assert_eq!(watch_video(&page).published_at, Some(date));
    }

    fn details() -> VideoDetails {
        VideoDetails {
            video: YtVideo {
                title: "From the player".into(),
                channel: Some(YtChannelRef {
                    thumbnails: vec![],
                    ..blender()
                }),
                description: Some("Player description".into()),
                published_text: None,
                view_count: Some(1_086_200),
                ..caminandes()
            },
            published_at: Some(at("2016-01-30T00:05:27Z")),
            live_start: None,
            keywords: vec!["llama".into(), "blender".into()],
            category: Some("Film & Animation".into()),
            available_countries: vec![],
            is_family_safe: true,
            is_live_content: false,
            visibility: Visibility::Public,
            like_count: Some(13_000),
        }
    }

    fn watch_page() -> WatchPage {
        WatchPage {
            video: YtVideo {
                duration_secs: None,
                thumbnails: vec![],
                published_text: Some("10 years ago".into()),
                ..caminandes()
            },
            published_at: Some(at("2016-01-29T00:00:00Z")),
            channel_subscriber_count: Some(1_260_000),
            like_count: Some(13_345),
            chapters: vec![
                moosicbox_video_models::Chapter::new("Intro", 0.0),
                moosicbox_video_models::Chapter::new("Llamas", 42.0),
            ],
            related: ItemsPage::new(
                vec![YtVideo {
                    id: "related1234".into(),
                    title: "Related".into(),
                    ..YtVideo::default()
                }],
                Some("token".into()),
            ),
            playlist: None,
        }
    }

    #[test]
    fn details_add_likes_tags_and_category() {
        let converted = video_details(&details());
        assert_eq!(converted.like_count, Some(13_000));
        assert_eq!(converted.keywords, ["llama", "blender"]);
        assert_eq!(converted.category.as_deref(), Some("Film & Animation"));
    }

    #[test]
    fn a_video_page_merges_the_watch_page_with_the_players_metadata() {
        let page = video_page(&watch_page(), Some(&details()));
        let video = &page.video;
        // From the watch page
        assert_eq!(video.title, "Caminandes 3: Llamigos");
        assert_eq!(video.description.as_deref(), Some("Koro"));
        assert_eq!(video.like_count, Some(13_345));
        assert_eq!(
            video.channel.as_ref().unwrap().thumbnails,
            blender().thumbnails,
            "the watch page's channel has its avatar"
        );
        assert_eq!(
            video
                .chapters
                .iter()
                .map(|x| x.title.as_str())
                .collect::<Vec<_>>(),
            ["Intro", "Llamas"]
        );
        assert_eq!(video.published_text.as_deref(), Some("10 years ago"));
        assert_eq!(page.channel_subscriber_count, Some(1_260_000));
        assert_eq!(page.related.len(), 1);
        assert_eq!(page.related[0].id, Id::String("related1234".into()));
        // From the player
        assert!((video.duration - 150.0).abs() < f64::EPSILON);
        assert_eq!(video.thumbnails.len(), 1);
        assert_eq!(video.view_count, Some(1_086_200));
        assert_eq!(video.published_at, Some(at("2016-01-30T00:05:27Z")));
        assert_eq!(video.keywords, ["llama", "blender"]);
        assert_eq!(video.category.as_deref(), Some("Film & Animation"));
    }

    #[test]
    fn a_video_page_without_the_players_metadata_is_the_watch_page() {
        let page = video_page(&watch_page(), None);
        assert_eq!(page.video.like_count, Some(13_345));
        assert_eq!(page.video.published_at, Some(at("2016-01-29T00:00:00Z")));
        assert!(page.video.duration.abs() < f64::EPSILON);
        assert_eq!(page.video.keywords, Vec::<String>::new());
        assert_eq!(page.video.chapters.len(), 2);

        // The player's title fills in a watch page without one.
        let untitled = WatchPage {
            video: YtVideo {
                title: String::new(),
                ..watch_page().video
            },
            ..watch_page()
        };
        assert_eq!(
            video_page(&untitled, Some(&details())).video.title,
            "From the player"
        );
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
            video_count: Some(145),
            ..YtChannel::default()
        });
        assert_eq!(converted.video_count, Some(145));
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
