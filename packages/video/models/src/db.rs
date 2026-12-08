//! Conversions from `switchy_database` values and rows.
//!
//! Library rows use these columns (the library migrations create the tables):
//!
//! * `videos`: `id`, `title`, `duration`, `channel_id`, `channel_title`,
//!   `published_at`, `description`, `thumbnails`, `view_count`, `is_live`, `source`,
//!   `api_sources`
//! * `channels`: `id`, `title`, `handle`, `description`, `thumbnails`, `banner`,
//!   `subscriber_count`, `source`, `api_sources`
//! * `video_playlists`: `id`, `title`, `description`, `owner_channel_id`,
//!   `owner_channel_title`, `item_count`, `thumbnails`, `source`, `api_sources`
//!
//! `thumbnails` is a JSON array of [`Thumbnail`]s, `banner` one JSON [`Thumbnail`], and
//! `api_sources` the JSON [`ApiSources`] every library table caches. `source` is
//! `LOCAL` or `API:<source id>`. A row's id is a library id, so its `api_source` is the
//! library.

use moosicbox_json_utils::{MissingValue, ParseError, ToValueType, database::ToValue as _};
use moosicbox_music_models::{ApiSource, ApiSources, id::Id};
use switchy_database::{AsId, DatabaseValue, Row};

use crate::{Channel, ChannelRef, Thumbnail, Video, VideoPlaylist, VideoSource};

impl MissingValue<VideoSource> for &Row {}
impl ToValueType<VideoSource> for DatabaseValue {
    /// Reads `LOCAL` or `API:<source id>`.
    ///
    /// # Errors
    ///
    /// * If the value is not a string
    /// * If the string is not a valid video source
    fn to_value_type(self) -> Result<VideoSource, ParseError> {
        self.as_str()
            .ok_or_else(|| ParseError::ConvertType("VideoSource".into()))?
            .parse()
            .map_err(|e: crate::ParseVideoSourceError| ParseError::ConvertType(e.to_string()))
    }
}

impl From<&VideoSource> for DatabaseValue {
    fn from(value: &VideoSource) -> Self {
        Self::String(value.to_string())
    }
}

impl From<VideoSource> for DatabaseValue {
    fn from(value: VideoSource) -> Self {
        (&value).into()
    }
}

impl AsId for VideoSource {
    fn as_id(&self) -> DatabaseValue {
        self.into()
    }
}

/// A nullable JSON column, parsed as `T`.
fn json_column<T: serde::de::DeserializeOwned>(
    row: &Row,
    column: &str,
) -> Result<Option<T>, ParseError> {
    row.to_value::<Option<String>>(column)?
        .map(|json| {
            serde_json::from_str(&json).map_err(|e| ParseError::Parse(format!("{column}: {e}")))
        })
        .transpose()
}

fn thumbnails(row: &Row) -> Result<Vec<Thumbnail>, ParseError> {
    Ok(json_column(row, "thumbnails")?.unwrap_or_default())
}

fn api_sources(row: &Row) -> Result<ApiSources, ParseError> {
    Ok(row
        .to_value::<Option<ApiSources>>("api_sources")?
        .unwrap_or_default())
}

/// A channel reference from an id column and a name column.
fn channel_ref(row: &Row, id: &str, name: &str) -> Result<Option<ChannelRef>, ParseError> {
    row.to_value::<Option<Id>>(id)?
        .map(|id| -> Result<_, ParseError> {
            Ok(ChannelRef::new(
                id,
                row.to_value::<Option<String>>(name)?.unwrap_or_default(),
            ))
        })
        .transpose()
}

impl MissingValue<Video> for &Row {}
impl ToValueType<Video> for &Row {
    /// Reads a `videos` row.
    ///
    /// # Errors
    ///
    /// * If `id`, `title`, `duration`, `is_live`, or `source` is missing or invalid
    /// * If an optional column has the wrong type
    /// * If `thumbnails` or `api_sources` is not valid JSON of its type
    fn to_value_type(self) -> Result<Video, ParseError> {
        Ok(Video {
            id: self.to_value("id")?,
            title: self.to_value("title")?,
            duration: self.to_value("duration")?,
            channel: channel_ref(self, "channel_id", "channel_title")?,
            published_at: self.to_value("published_at")?,
            description: self.to_value("description")?,
            thumbnails: thumbnails(self)?,
            view_count: self.to_value("view_count")?,
            is_live: self.to_value("is_live")?,
            source: self.to_value("source")?,
            api_source: ApiSource::library(),
            sources: api_sources(self)?,
            // A source's metadata the library doesn't store: its relative
            // publish text, likes, flags, tags, and chapters.
            ..Video::default()
        })
    }
}

impl MissingValue<Channel> for &Row {}
impl ToValueType<Channel> for &Row {
    /// Reads a `channels` row.
    ///
    /// # Errors
    ///
    /// * If `id`, `title`, or `source` is missing or invalid
    /// * If an optional column has the wrong type
    /// * If `thumbnails`, `banner`, or `api_sources` is not valid JSON of its type
    fn to_value_type(self) -> Result<Channel, ParseError> {
        Ok(Channel {
            id: self.to_value("id")?,
            title: self.to_value("title")?,
            handle: self.to_value("handle")?,
            description: self.to_value("description")?,
            thumbnails: thumbnails(self)?,
            banner: json_column(self, "banner")?,
            subscriber_count: self.to_value("subscriber_count")?,
            source: self.to_value("source")?,
            api_source: ApiSource::library(),
            sources: api_sources(self)?,
            video_count: None,
        })
    }
}

impl MissingValue<VideoPlaylist> for &Row {}
impl ToValueType<VideoPlaylist> for &Row {
    /// Reads a `video_playlists` row.
    ///
    /// # Errors
    ///
    /// * If `id`, `title`, or `source` is missing or invalid
    /// * If an optional column has the wrong type
    /// * If `thumbnails` or `api_sources` is not valid JSON of its type
    fn to_value_type(self) -> Result<VideoPlaylist, ParseError> {
        Ok(VideoPlaylist {
            id: self.to_value("id")?,
            title: self.to_value("title")?,
            description: self.to_value("description")?,
            owner: channel_ref(self, "owner_channel_id", "owner_channel_title")?,
            item_count: self.to_value("item_count")?,
            thumbnails: thumbnails(self)?,
            source: self.to_value("source")?,
            api_source: ApiSource::library(),
            sources: api_sources(self)?,
        })
    }
}

impl AsId for Video {
    fn as_id(&self) -> DatabaseValue {
        id_value(&self.id)
    }
}

impl AsId for Channel {
    fn as_id(&self) -> DatabaseValue {
        id_value(&self.id)
    }
}

impl AsId for VideoPlaylist {
    fn as_id(&self) -> DatabaseValue {
        id_value(&self.id)
    }
}

fn id_value(id: &Id) -> DatabaseValue {
    match id {
        Id::String(id) => DatabaseValue::String(id.clone()),
        #[allow(clippy::cast_possible_wrap)]
        Id::Number(id) => DatabaseValue::Int64(*id as i64),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use moosicbox_date_utils::chrono::parse_date_time;
    use moosicbox_music_models::{ApiSource, ApiSources, id::Id};
    use pretty_assertions::assert_eq;
    use switchy_database::{Database, DatabaseValue, Row};

    use super::*;

    fn youtube() -> ApiSource {
        ApiSource::register("VideoDbYouTube", "YouTube")
    }

    async fn db() -> Arc<Box<dyn Database>> {
        let db = switchy_database_connection::init_sqlite_rusqlite(None).unwrap();
        db.exec_raw(
            "CREATE TABLE videos (
                id INTEGER PRIMARY KEY NOT NULL,
                title TEXT NOT NULL,
                duration REAL NOT NULL,
                channel_id TEXT,
                channel_title TEXT,
                published_at TEXT,
                description TEXT,
                thumbnails TEXT,
                view_count INTEGER,
                is_live INTEGER NOT NULL DEFAULT 0,
                source TEXT NOT NULL,
                api_sources TEXT NOT NULL DEFAULT '[]'
            )",
        )
        .await
        .unwrap();
        db.exec_raw(
            "CREATE TABLE channels (
                id INTEGER PRIMARY KEY NOT NULL,
                title TEXT NOT NULL,
                handle TEXT,
                description TEXT,
                thumbnails TEXT,
                banner TEXT,
                subscriber_count INTEGER,
                source TEXT NOT NULL,
                api_sources TEXT NOT NULL DEFAULT '[]'
            )",
        )
        .await
        .unwrap();
        db.exec_raw(
            "CREATE TABLE video_playlists (
                id INTEGER PRIMARY KEY NOT NULL,
                title TEXT NOT NULL,
                description TEXT,
                owner_channel_id TEXT,
                owner_channel_title TEXT,
                item_count INTEGER,
                thumbnails TEXT,
                source TEXT NOT NULL,
                api_sources TEXT NOT NULL DEFAULT '[]'
            )",
        )
        .await
        .unwrap();
        Arc::new(db)
    }

    async fn rows(db: &dyn Database, table: &str) -> Vec<Row> {
        db.select(table)
            .sort("id", switchy_database::query::SortDirection::Asc)
            .execute(db)
            .await
            .unwrap()
    }

    #[test_log::test(switchy_async::test)]
    async fn video_rows_read_every_column() {
        let source = youtube();
        let db = db().await;
        db.exec_raw(
            "INSERT INTO videos (id, title, duration, channel_id, channel_title, published_at,
                description, thumbnails, view_count, is_live, source, api_sources)
             VALUES (1, 'A Video', 212.5, 'UC1', 'A Channel', '2009-10-25T06:57:33', 'About',
                '[{\"url\":\"t\",\"width\":120,\"height\":90}]', 99, 1, 'API:VideoDbYouTube',
                '[{\"source\":\"VideoDbYouTube\",\"id\":\"abc\"}]')",
        )
        .await
        .unwrap();
        db.exec_raw(
            "INSERT INTO videos (id, title, duration, source) VALUES (2, 'Bare', 3, 'LOCAL')",
        )
        .await
        .unwrap();

        let videos = rows(&**db, "videos")
            .await
            .iter()
            .map(ToValueType::to_value_type)
            .collect::<Result<Vec<Video>, _>>()
            .unwrap();
        assert_eq!(
            videos,
            [
                Video {
                    id: Id::Number(1),
                    title: "A Video".into(),
                    duration: 212.5,
                    channel: Some(ChannelRef::new("UC1", "A Channel")),
                    published_at: Some(parse_date_time("2009-10-25T06:57:33").unwrap()),
                    description: Some("About".into()),
                    thumbnails: vec![Thumbnail::new("t").with_size(120, 90)],
                    view_count: Some(99),
                    is_live: true,
                    source: VideoSource::Api(source.clone()),
                    api_source: ApiSource::library(),
                    sources: ApiSources::default().with_source(source, Id::String("abc".into())),
                    ..Video::default()
                },
                Video {
                    id: Id::Number(2),
                    title: "Bare".into(),
                    duration: 3.0,
                    source: VideoSource::Local,
                    api_source: ApiSource::library(),
                    ..Video::default()
                },
            ]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn channel_and_playlist_rows_read_every_column() {
        let source = youtube();
        let db = db().await;
        db.exec_raw(
            "INSERT INTO channels (id, title, handle, description, thumbnails, banner,
                subscriber_count, source)
             VALUES (5, 'A Channel', '@a', 'd', '[{\"url\":\"a\",\"width\":null,\"height\":null}]',
                '{\"url\":\"b\",\"width\":2560,\"height\":424}', 7, 'API:VideoDbYouTube')",
        )
        .await
        .unwrap();
        db.exec_raw(
            "INSERT INTO video_playlists (id, title, owner_channel_id, item_count, source)
             VALUES (6, 'A Playlist', 'UC1', 3, 'LOCAL')",
        )
        .await
        .unwrap();

        let channel: Channel = rows(&**db, "channels").await[0].to_value_type().unwrap();
        assert_eq!(
            channel,
            Channel {
                id: Id::Number(5),
                title: "A Channel".into(),
                handle: Some("@a".into()),
                description: Some("d".into()),
                thumbnails: vec![Thumbnail::new("a")],
                banner: Some(Thumbnail::new("b").with_size(2560, 424)),
                subscriber_count: Some(7),
                source: VideoSource::Api(source),
                api_source: ApiSource::library(),
                sources: ApiSources::default(),
                video_count: None,
            }
        );

        let playlist: VideoPlaylist = rows(&**db, "video_playlists").await[0]
            .to_value_type()
            .unwrap();
        assert_eq!(
            playlist,
            VideoPlaylist {
                id: Id::Number(6),
                title: "A Playlist".into(),
                description: None,
                // A missing title column value leaves the name empty.
                owner: Some(ChannelRef::new("UC1", "")),
                item_count: Some(3),
                thumbnails: vec![],
                source: VideoSource::Local,
                api_source: ApiSource::library(),
                sources: ApiSources::default(),
            }
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn invalid_rows_are_errors() {
        let db = db().await;
        db.exec_raw(
            "INSERT INTO videos (id, title, duration, source) VALUES (1, 'x', 1, 'API:Nope')",
        )
        .await
        .unwrap();
        db.exec_raw(
            "INSERT INTO videos (id, title, duration, source, thumbnails) VALUES (2, 'x', 1, 'LOCAL', 'not json')",
        )
        .await
        .unwrap();
        db.exec_raw(
            "INSERT INTO videos (id, title, duration, source, api_sources) VALUES (3, 'x', 1, 'LOCAL', '{')",
        )
        .await
        .unwrap();
        db.exec_raw(
            "INSERT INTO channels (id, title, source, banner) VALUES (4, 'x', 'LOCAL', '[]')",
        )
        .await
        .unwrap();

        let rows_ = rows(&**db, "videos").await;
        let source = ToValueType::<Video>::to_value_type(&rows_[0]).unwrap_err();
        assert!(source.to_string().contains("API:Nope"), "{source}");
        let thumbnails = ToValueType::<Video>::to_value_type(&rows_[1]).unwrap_err();
        assert!(
            matches!(&thumbnails, ParseError::Parse(e) if e.starts_with("thumbnails:")),
            "{thumbnails}"
        );
        assert!(ToValueType::<Video>::to_value_type(&rows_[2]).is_err());
        let banner =
            ToValueType::<Channel>::to_value_type(&rows(&**db, "channels").await[0]).unwrap_err();
        assert!(
            matches!(&banner, ParseError::Parse(e) if e.starts_with("banner:")),
            "{banner}"
        );

        // A row without the required columns.
        let empty = Row { columns: vec![] };
        assert!(ToValueType::<Video>::to_value_type(&empty).is_err());
        assert!(ToValueType::<Channel>::to_value_type(&empty).is_err());
        assert!(ToValueType::<VideoPlaylist>::to_value_type(&empty).is_err());
    }

    #[test_log::test]
    fn video_sources_and_ids_are_database_values() {
        let source = youtube();
        assert_eq!(
            DatabaseValue::from(VideoSource::Api(source.clone())),
            DatabaseValue::String("API:VideoDbYouTube".into())
        );
        assert_eq!(
            VideoSource::Local.as_id(),
            DatabaseValue::String("LOCAL".into())
        );
        assert_eq!(
            ToValueType::<VideoSource>::to_value_type(DatabaseValue::String(
                "API:VideoDbYouTube".into()
            ))
            .unwrap(),
            VideoSource::Api(source)
        );
        assert_eq!(
            ToValueType::<VideoSource>::to_value_type(DatabaseValue::Int64(1)),
            Err(ParseError::ConvertType("VideoSource".into()))
        );
        assert_eq!(
            Video {
                id: Id::Number(3),
                ..Video::default()
            }
            .as_id(),
            DatabaseValue::Int64(3)
        );
        assert_eq!(
            Channel {
                id: Id::String("UC1".into()),
                ..Channel::default()
            }
            .as_id(),
            DatabaseValue::String("UC1".into())
        );
        assert_eq!(
            VideoPlaylist {
                id: Id::Number(4),
                ..VideoPlaylist::default()
            }
            .as_id(),
            DatabaseValue::Int64(4)
        );
    }
}
