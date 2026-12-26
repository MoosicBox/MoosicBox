//! Music API implementation for local library access.
//!
//! This crate provides a [`MusicApi`] implementation that operates against a local library
//! database, allowing access to artists, albums, tracks, and search functionality without
//! requiring external music services.
//!
//! # Main Types
//!
//! * [`LibraryMusicApi`] - Main API implementation for local library operations
//! * [`profiles::LibraryMusicApiProfiles`] - Manager for multiple library profiles
//!
//! # Example
//!
//! ```rust
//! # use moosicbox_library_music_api::LibraryMusicApi;
//! # use switchy_database::profiles::LibraryDatabase;
//! # fn example(db: LibraryDatabase) {
//! let api = LibraryMusicApi::new(db);
//! // Use the api for music operations...
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::sync::Arc;

use async_trait::async_trait;
use moosicbox_files::get_content_length;
use moosicbox_library::{
    LibraryAlbumTracksError, LibraryFavoriteAlbumsError, add_favorite_album, add_favorite_artist,
    add_favorite_track, album, album_from_source, album_tracks, album_versions, artist,
    artist_albums,
    db::{self, SetTrackSize, get_artist_by_album_id},
    favorite_albums, favorite_artists, favorite_tracks,
    models::{LibraryAlbum, LibraryAlbumType, LibraryArtist, LibraryTrack},
    remove_favorite_album, remove_favorite_artist, remove_favorite_track, search, track,
};
use moosicbox_menu_models::AlbumVersion;
use moosicbox_music_api::{
    MusicApi, TrackOrId,
    models::{
        AlbumOrder, AlbumOrderDirection, AlbumsRequest, ArtistOrder, ArtistOrderDirection,
        AudioCodec, ImageCoverSize, ImageCoverSource, MediaQualityRequest, MediaStreamSource,
        Playable as _, StreamFormat, TrackOrder, TrackOrderDirection,
        search::api::ApiSearchResultsResponse,
    },
};
use moosicbox_music_models::{
    Album, AlbumType, ApiSource, Artist, LIBRARY_API_SOURCE, PlaybackQuality, Track, id::Id,
    lyrics::Lyrics,
};
use moosicbox_os_interop::path::to_native_path;
use moosicbox_paging::{Page, PagingResponse, PagingResult};
use moosicbox_scan::ScanOrigin;
use switchy_async::sync::Mutex;
use switchy_database::profiles::LibraryDatabase;

/// What a library file holds: the container its extension names, with the audio
/// properties the scan recorded on the track.
///
/// The extension is what the file is (an `.aac` file is ADTS, not MP4). When it names no
/// container, the track's own format is used, and failing that the format is unknown,
/// for the decoder to probe.
fn library_stream_format(track: &Track, path: &str) -> StreamFormat {
    let scanned = track.stream_format();
    let Some(mut format) = std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .and_then(StreamFormat::from_extension)
    else {
        return scanned.unwrap_or_else(StreamFormat::unknown_audio);
    };
    if let Some(audio) = scanned.and_then(|scanned| scanned.audio) {
        let codec = format.audio_codec().unwrap_or_default();
        if codec == AudioCodec::Unknown || codec == audio.codec {
            format.audio = Some(audio);
        }
    }
    format
}

/// Profile management for library music API instances.
///
/// This module provides functionality for managing multiple library music API instances
/// across different profiles, allowing applications to work with multiple library databases
/// simultaneously. See [`profiles::LibraryMusicApiProfiles`] for the profile manager.
pub mod profiles;

/// Music API implementation for local library access.
///
/// Provides music API operations against a local library database.
#[derive(Clone)]
pub struct LibraryMusicApi {
    db: LibraryDatabase,
}

impl From<&LibraryMusicApi> for LibraryDatabase {
    /// Converts a reference to `LibraryMusicApi` into a cloned `LibraryDatabase`.
    fn from(value: &LibraryMusicApi) -> Self {
        value.db.clone()
    }
}

impl From<LibraryMusicApi> for LibraryDatabase {
    /// Converts `LibraryMusicApi` into its underlying `LibraryDatabase`.
    fn from(value: LibraryMusicApi) -> Self {
        value.db
    }
}

impl From<LibraryDatabase> for LibraryMusicApi {
    /// Creates a `LibraryMusicApi` from a `LibraryDatabase`.
    fn from(value: LibraryDatabase) -> Self {
        Self { db: value }
    }
}

impl LibraryMusicApi {
    /// Creates a new `LibraryMusicApi` instance.
    #[must_use]
    pub const fn new(db: LibraryDatabase) -> Self {
        Self { db }
    }

    /// Retrieves a library artist by ID.
    ///
    /// # Errors
    ///
    /// * If failed to get the library artist
    pub async fn library_artist(
        &self,
        artist_id: &Id,
    ) -> Result<Option<LibraryArtist>, moosicbox_music_api::Error> {
        Ok(Some(artist(&self.db, artist_id).await.map_err(|e| {
            moosicbox_music_api::Error::Other(Box::new(e))
        })?))
    }

    /// Retrieves the artist associated with a library album.
    ///
    /// # Errors
    ///
    /// * If failed to get the library album artist
    pub async fn library_album_artist(
        &self,
        album_id: &Id,
    ) -> Result<Option<LibraryArtist>, moosicbox_music_api::Error> {
        get_artist_by_album_id(
            &self.db,
            album_id
                .try_into()
                .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?,
        )
        .await
        .map_err(|e| moosicbox_music_api::Error::Other(e.into()))
    }

    /// Retrieves a library album by ID and API source.
    ///
    /// # Errors
    ///
    /// * If failed to get the library album from source
    pub async fn library_album_from_source(
        &self,
        album_id: &Id,
        source: &ApiSource,
    ) -> Result<Option<LibraryAlbum>, moosicbox_music_api::Error> {
        album_from_source(&self.db, album_id, source)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// Retrieves a library album by ID.
    ///
    /// # Errors
    ///
    /// * If failed to get the library album
    pub async fn library_album(
        &self,
        album_id: &Id,
    ) -> Result<Option<LibraryAlbum>, moosicbox_music_api::Error> {
        album(&self.db, album_id)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// Retrieves all versions of a library album.
    ///
    /// # Errors
    ///
    /// * If failed to get the library album versions
    pub async fn library_album_versions(
        &self,
        album_id: &Id,
    ) -> Result<Vec<AlbumVersion>, LibraryAlbumTracksError> {
        album_versions(&self.db, album_id).await
    }

    /// Retrieves library albums based on the provided request parameters.
    ///
    /// # Errors
    ///
    /// * If failed to get the library albums
    pub async fn library_albums(
        &self,
        request: &AlbumsRequest,
    ) -> PagingResult<LibraryAlbum, LibraryFavoriteAlbumsError> {
        favorite_albums(&self.db, request).await
    }

    /// Retrieves a library track by ID.
    ///
    /// # Errors
    ///
    /// * If failed to get the library track
    pub async fn library_track(
        &self,
        track_id: &Id,
    ) -> Result<Option<LibraryTrack>, moosicbox_music_api::Error> {
        track(&self.db, track_id)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(e.into()))
    }

    /// Retrieves tracks from a library album with pagination support.
    ///
    /// # Errors
    ///
    /// * If failed to get the library album tracks
    pub async fn library_album_tracks(
        &self,
        album_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
        _order: Option<TrackOrder>,
        _order_direction: Option<TrackOrderDirection>,
    ) -> PagingResult<LibraryTrack, LibraryAlbumTracksError> {
        album_tracks(&self.db, album_id, offset, limit).await
    }
}

#[async_trait]
impl MusicApi for LibraryMusicApi {
    /// Returns the API source identifier for this library implementation.
    fn source(&self) -> &ApiSource {
        &LIBRARY_API_SOURCE
    }

    /// Retrieves a paginated list of favorite artists.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If failed to fetch artists from the library
    async fn artists(
        &self,
        offset: Option<u32>,
        limit: Option<u32>,
        order: Option<ArtistOrder>,
        order_direction: Option<ArtistOrderDirection>,
    ) -> PagingResult<Artist, moosicbox_music_api::Error> {
        Ok(favorite_artists(
            &self.db,
            offset,
            limit,
            order.map(Into::into),
            order_direction.map(Into::into),
            db::Hidden::Exclude,
        )
        .await
        .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
        .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
        .inner_into())
    }

    /// Retrieves a library artist by ID.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If failed to fetch the artist from the library
    async fn artist(&self, artist_id: &Id) -> Result<Option<Artist>, moosicbox_music_api::Error> {
        Ok(self
            .library_artist(artist_id)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
            .map(Into::into))
    }

    /// Adds an artist to the favorite artists list.
    ///
    /// # Errors
    ///
    /// * If database update fails
    async fn add_artist(&self, artist_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        add_favorite_artist(&self.db, artist_id)
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// Removes an artist from the favorite artists list.
    ///
    /// # Errors
    ///
    /// * If database update fails
    async fn remove_artist(&self, artist_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        remove_favorite_artist(&self.db, artist_id)
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// Retrieves the artist associated with an album.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If failed to fetch the album artist from the library
    async fn album_artist(
        &self,
        album_id: &Id,
    ) -> Result<Option<Artist>, moosicbox_music_api::Error> {
        Ok(self.library_album_artist(album_id).await?.map(Into::into))
    }

    /// Gets the cover image source for an artist.
    ///
    /// Returns the local file path to the artist's cover image if available.
    ///
    /// # Errors
    ///
    /// * This implementation does not return errors
    async fn artist_cover_source(
        &self,
        artist: &Artist,
        _size: ImageCoverSize,
    ) -> Result<Option<ImageCoverSource>, moosicbox_music_api::Error> {
        Ok(artist.cover.clone().map(ImageCoverSource::LocalFilePath))
    }

    /// Retrieves a paginated list of favorite albums based on the request parameters.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If failed to fetch albums from the library
    /// * If failed to convert library albums to API albums
    async fn albums(
        &self,
        request: &AlbumsRequest,
    ) -> PagingResult<Album, moosicbox_music_api::Error> {
        Ok(self
            .library_albums(request)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
            .inner_try_into_map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?)
    }

    /// Retrieves a library album by ID.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If failed to fetch the album from the library
    /// * If failed to convert library album to API album
    async fn album(&self, album_id: &Id) -> Result<Option<Album>, moosicbox_music_api::Error> {
        Ok(self
            .library_album(album_id)
            .await?
            .map(TryInto::try_into)
            .transpose()
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?)
    }

    /// Retrieves paginated album versions for a specific album.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If failed to fetch album versions from the library
    ///
    /// # Panics
    ///
    /// * Will panic if the number of album versions exceeds `u32::MAX`
    async fn album_versions(
        &self,
        album_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> PagingResult<AlbumVersion, moosicbox_music_api::Error> {
        let offset = offset.unwrap_or(0);
        let limit = limit.unwrap_or(50);

        let value = self
            .library_album_versions(album_id)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?;

        let total = u32::try_from(value.len()).unwrap();
        let items = value
            .into_iter()
            .skip(offset as usize)
            .take(std::cmp::min(total - offset, limit) as usize)
            .collect();

        let page = PagingResponse::new(
            Page::WithTotal {
                items,
                offset,
                limit,
                total,
            },
            {
                let api = self.clone();
                let album_id = album_id.clone();

                move |offset, limit| {
                    let api = api.clone();
                    let album_id = album_id.clone();
                    Box::pin(async move {
                        api.album_versions(&album_id, Some(offset), Some(limit))
                            .await
                    })
                }
            },
        );

        Ok(page)
    }

    /// Retrieves albums by a specific artist with optional filtering and pagination.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If failed to fetch artist albums from the library
    /// * If failed to convert library albums to API albums
    ///
    /// # Panics
    ///
    /// * Will panic if any page in the paging response doesn't have a total
    async fn artist_albums(
        &self,
        artist_id: &Id,
        album_type: Option<AlbumType>,
        offset: Option<u32>,
        limit: Option<u32>,
        _order: Option<AlbumOrder>,
        _order_direction: Option<AlbumOrderDirection>,
    ) -> PagingResult<Album, moosicbox_music_api::Error> {
        let offset = offset.unwrap_or(0);

        Ok(if let Some(album_type) = album_type {
            artist_albums(
                &self.db,
                artist_id,
                Some(offset),
                limit,
                Some(album_type.into()),
            )
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
            .inner_try_into_map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
        } else {
            let pages = futures::future::join_all(
                vec![
                    LibraryAlbumType::Lp,
                    LibraryAlbumType::EpsAndSingles,
                    LibraryAlbumType::Compilations,
                ]
                .into_iter()
                .map(|album_type| {
                    artist_albums(&self.db, artist_id, Some(offset), limit, Some(album_type))
                }),
            )
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?;

            let total = pages.iter().map(|page| page.total().unwrap()).sum();
            let limit = limit.unwrap_or(total);

            let db = self.db.clone();
            let artist_id = artist_id.clone();

            PagingResponse {
                page: Page::WithTotal {
                    items: pages
                        .into_iter()
                        .flat_map(PagingResponse::into_items)
                        .collect::<Vec<_>>(),
                    offset,
                    limit,
                    total,
                },
                fetch: Arc::new(Mutex::new(Box::new(move |offset, limit| {
                    let db = db.clone();
                    let artist_id = artist_id.clone();

                    Box::pin(async move {
                        artist_albums(&db, &artist_id, Some(offset), Some(limit), None).await
                    })
                }))),
            }
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
            .inner_try_into_map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
        })
    }

    /// Adds an album to the favorite albums list.
    ///
    /// # Errors
    ///
    /// * If database update fails
    async fn add_album(&self, album_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        add_favorite_album(&self.db, album_id)
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// Removes an album from the favorite albums list.
    ///
    /// # Errors
    ///
    /// * If database update fails
    async fn remove_album(&self, album_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        remove_favorite_album(&self.db, album_id)
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// Gets the cover image source for an album.
    ///
    /// Returns the local file path to the album's artwork image if available.
    ///
    /// # Errors
    ///
    /// * This implementation does not return errors
    async fn album_cover_source(
        &self,
        album: &Album,
        _size: ImageCoverSize,
    ) -> Result<Option<ImageCoverSource>, moosicbox_music_api::Error> {
        Ok(album.artwork.clone().map(ImageCoverSource::LocalFilePath))
    }

    /// Retrieves a paginated list of favorite tracks.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If failed to fetch tracks from the library
    async fn tracks(
        &self,
        track_ids: Option<&[Id]>,
        offset: Option<u32>,
        limit: Option<u32>,
        order: Option<TrackOrder>,
        order_direction: Option<TrackOrderDirection>,
    ) -> PagingResult<Track, moosicbox_music_api::Error> {
        Ok(favorite_tracks(
            &self.db,
            track_ids,
            offset,
            limit,
            order.map(Into::into),
            order_direction.map(Into::into),
            db::Hidden::Exclude,
        )
        .await
        .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
        .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
        .inner_into())
    }

    /// Retrieves tracks from an album with pagination support.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If failed to fetch album tracks from the library
    async fn album_tracks(
        &self,
        album_id: &Id,
        offset: Option<u32>,
        limit: Option<u32>,
        order: Option<TrackOrder>,
        order_direction: Option<TrackOrderDirection>,
    ) -> PagingResult<Track, moosicbox_music_api::Error> {
        Ok(self
            .library_album_tracks(album_id, offset, limit, order, order_direction)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
            .inner_into())
    }

    /// Retrieves a library track by ID.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If failed to fetch the track from the library
    async fn track(&self, track_id: &Id) -> Result<Option<Track>, moosicbox_music_api::Error> {
        Ok(self
            .library_track(track_id)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
            .map(Into::into))
    }

    /// Adds a track to the favorite tracks list.
    ///
    /// # Errors
    ///
    /// * If database update fails
    async fn add_track(&self, track_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        add_favorite_track(&self.db, track_id)
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// Removes a track from the favorite tracks list.
    ///
    /// # Errors
    ///
    /// * If database update fails
    async fn remove_track(&self, track_id: &Id) -> Result<(), moosicbox_music_api::Error> {
        remove_favorite_track(&self.db, track_id)
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// The track's file. A library file has one quality, so `quality` is ignored.
    ///
    /// # Errors
    ///
    /// * If failed to fetch the track from the library
    async fn media_source(
        &self,
        track: TrackOrId,
        _quality: MediaQualityRequest,
    ) -> Result<Option<MediaStreamSource>, moosicbox_music_api::Error> {
        let Some(track) = track.track(self).await? else {
            return Ok(None);
        };
        let Some(file) = &track.file else {
            return Ok(None);
        };
        let path = to_native_path(file);

        Ok(Some(MediaStreamSource::LocalFilePath {
            format: library_stream_format(&track, &path),
            media: track.media_ref(),
            path,
        }))
    }

    /// The exact size of a track in bytes at the specified quality, if known.
    ///
    /// The source's own size is read (and cached) from the file or the remote server. A
    /// transcode's size is known exactly only for a fixed byte layout or a completed shared
    /// run; otherwise it is `None`, and nothing is encoded to measure it.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If track ID conversion fails
    /// * If the file's metadata cannot be read
    /// * If failed to get content length from remote URL
    async fn media_size(
        &self,
        track: TrackOrId,
        source: &MediaStreamSource,
        quality: PlaybackQuality,
    ) -> Result<Option<u64>, moosicbox_music_api::Error> {
        log::debug!(
            "track_size: track_id={} source={source:?} quality={quality:?}",
            track.id()
        );

        if !source.format().passes_through(&quality) {
            // A transcode's size is exact only when its byte layout is fixed or a completed
            // run of it is cached; nothing is encoded just to measure it (K4). Sizes cached
            // by the legacy encoders are not used: the bytes served now differ.
            if let Some(len) = moosicbox_files::files::shared_run::SharedRuns::global()
                .complete_len(source, quality)
            {
                return Ok(Some(len));
            }
            return Ok(
                moosicbox_files::files::track_stream::range_profile(source, quality)
                    .await
                    .map(|profile| profile.len()),
            );
        }

        if let Some(size) = db::get_track_size(&self.db, track.id(), &quality)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
        {
            return Ok(Some(size));
        }

        let bytes = match source {
            MediaStreamSource::LocalFilePath { path, .. } => switchy_fs::unsync::metadata(path)
                .await
                .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
                .len(),
            MediaStreamSource::RemoteUrl { url, .. } => {
                if let Some(bytes) = get_content_length(url, None, None)
                    .await
                    .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?
                {
                    bytes
                } else {
                    return Ok(None);
                }
            }
            // Several resources, whose total isn't known until they're read
            MediaStreamSource::Segmented { .. } => return Ok(None),
        };

        db::set_track_size(
            &self.db,
            SetTrackSize {
                track_id: track
                    .id()
                    .try_into()
                    .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?,
                quality,
                bytes: Some(Some(bytes)),
                // What a scan read stays
                bit_depth: None,
                audio_bitrate: None,
                overall_bitrate: None,
                sample_rate: None,
                channels: None,
            },
        )
        .await
        .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?;

        Ok(Some(bytes))
    }

    /// Reads a track's lyrics from an `.lrc` file next to its audio file, or
    /// from the file's tags.
    ///
    /// # Errors
    ///
    /// * If database query fails
    /// * If reading the lyrics stops unexpectedly
    async fn track_lyrics(
        &self,
        track_id: &Id,
    ) -> Result<Option<Lyrics>, moosicbox_music_api::Error> {
        let source = self
            .media_source(
                TrackOrId::Id(track_id.clone()),
                MediaQualityRequest::default(),
            )
            .await?;
        let Some(MediaStreamSource::LocalFilePath { path, .. }) = source else {
            return Ok(None);
        };

        switchy_async::runtime::Handle::current()
            .spawn_blocking_with_name("library: track_lyrics", move || {
                moosicbox_scan::lyrics::read_lyrics(std::path::Path::new(&path))
            })
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// Indicates whether this API implementation supports search functionality.
    fn supports_search(&self) -> bool {
        true
    }

    /// Searches the library for artists, albums, and tracks matching the query.
    ///
    /// # Errors
    ///
    /// * If database search query fails
    async fn search(
        &self,
        query: &str,
        offset: Option<u32>,
        limit: Option<u32>,
    ) -> Result<ApiSearchResultsResponse, moosicbox_music_api::Error> {
        let results = search(query, offset, limit, None)
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?;

        Ok(results)
    }

    /// Indicates whether this API implementation supports library scanning.
    fn supports_scan(&self) -> bool {
        true
    }

    /// Enables library scanning for local files.
    ///
    /// # Errors
    ///
    /// * If database update fails
    async fn enable_scan(&self) -> Result<(), moosicbox_music_api::Error> {
        moosicbox_scan::enable_scan_origin(&self.db, &ScanOrigin::Local)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// Checks whether library scanning is enabled.
    ///
    /// # Errors
    ///
    /// * If database query fails
    async fn scan_enabled(&self) -> Result<bool, moosicbox_music_api::Error> {
        moosicbox_scan::is_scan_origin_enabled(&self.db, &ScanOrigin::Local)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }

    /// Initiates a scan of the local library.
    ///
    /// # Errors
    ///
    /// * If scanner initialization fails
    /// * If scan operation fails
    async fn scan(&self) -> Result<(), moosicbox_music_api::Error> {
        let scanner =
            moosicbox_scan::Scanner::from_origin(&self.db, moosicbox_scan::ScanOrigin::Local)
                .await
                .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))?;

        // A file that can't be scanned is in the scan's report, not an error
        scanner
            .scan_all_local(&self.db)
            .await
            .map_err(|e| moosicbox_music_api::Error::Other(Box::new(e)))
    }
}
