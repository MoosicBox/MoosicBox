//! UPnP/DLNA device discovery and control library.
//!
//! This crate provides functionality for discovering and controlling UPnP/DLNA devices
//! on the local network. It supports device scanning, media playback control, volume
//! management, and event subscriptions for `UPnP` `AVTransport` and `RenderingControl` services.
//!
//! # Features
//!
//! * `api` - Actix-web API endpoints for `UPnP` operations
//! * `listener` - Event listener service for monitoring `UPnP` device state changes
//! * `player` - `UPnP` player implementation for media playback
//! * `openapi` - OpenAPI/utoipa schema support
//! * `simulator` - Simulated `UPnP` devices for testing
//!
//! # Examples
//!
//! Scanning for `UPnP` devices on the network:
//!
//! ```rust,no_run
//! # use switchy_upnp::{scan_devices, devices};
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Scan the network for UPnP devices
//! scan_devices().await?;
//!
//! // Get the list of discovered devices
//! let upnp_devices = devices().await;
//! for device in upnp_devices {
//!     println!("Found device: {} ({})", device.name, device.udn);
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Controlling playback on a `UPnP` device:
//!
//! ```rust,no_run
//! # use switchy_upnp::{get_device_and_service, play, pause, set_volume};
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! # let device_udn = "uuid:device-id";
//! # let service_id = "urn:upnp-org:serviceId:AVTransport";
//! // Get device and AVTransport service
//! let (device, service) = get_device_and_service(device_udn, service_id)?;
//! let url = device.url();
//!
//! // Start playback
//! play(&service, url, 0, 1.0).await?;
//!
//! // Pause playback
//! pause(&service, url, 0).await?;
//!
//! // Set volume to 50%
//! # let rendering_control_service = service;
//! set_volume(&rendering_control_service, url, 0, "Master", 50).await?;
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions, clippy::struct_field_names)]

#[cfg(feature = "api")]
pub mod api;

pub mod models;

mod request;
mod scanner;

use async_recursion::async_recursion;
use futures::prelude::*;
use itertools::Itertools;
use models::{UpnpDevice, UpnpService};
pub use rupnp::{Device, DeviceSpec, Service, http::Uri, ssdp::SearchTarget};
use scanner::UpnpScanner;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
    time::Duration,
};
use switchy_async::{sync::Mutex, time::Instant};
use thiserror::Error;

mod cache {
    //! Internal cache for storing discovered `UPnP` devices and their services.
    //!
    //! This module maintains mappings of devices by both URL and UDN (Unique Device Name)
    //! to enable fast lookups during `UPnP` operations.

    use std::{
        collections::BTreeMap,
        sync::{LazyLock, RwLock},
    };

    use rupnp::{Device, Service};

    use crate::ScanError;

    /// Mapping of a device and its associated services.
    #[derive(Debug, Clone)]
    struct DeviceMapping {
        device: Device,
        services: BTreeMap<String, Service>,
    }

    static DEVICE_URL_MAPPINGS: LazyLock<RwLock<BTreeMap<String, DeviceMapping>>> =
        LazyLock::new(|| RwLock::new(BTreeMap::new()));

    static DEVICE_MAPPINGS: LazyLock<RwLock<BTreeMap<String, DeviceMapping>>> =
        LazyLock::new(|| RwLock::new(BTreeMap::new()));

    /// Retrieves a cached device by its URL.
    ///
    /// # Errors
    ///
    /// * If no device with the specified URL is found in the cache
    pub fn get_device_from_url(url: &str) -> Result<Device, ScanError> {
        Ok(DEVICE_MAPPINGS
            .read()
            .unwrap()
            .get(url)
            .ok_or_else(|| ScanError::DeviceUrlNotFound {
                device_url: url.to_string(),
            })?
            .device
            .clone())
    }

    /// Retrieves a cached device by its UDN.
    ///
    /// # Errors
    ///
    /// * If no device with the specified UDN is found in the cache
    pub fn get_device(udn: &str) -> Result<Device, ScanError> {
        Ok(DEVICE_MAPPINGS
            .read()
            .unwrap()
            .get(udn)
            .ok_or_else(|| ScanError::DeviceUdnNotFound {
                device_udn: udn.to_string(),
            })?
            .device
            .clone())
    }

    /// Inserts a device into the cache, indexed by both URL and UDN.
    ///
    /// A device that is known at another URL has moved, and isn't found there any more.
    pub fn insert_device(device: Device) {
        let url = device.url().to_string();
        crate::request::forget_endpoints(device.url());
        DEVICE_URL_MAPPINGS
            .write()
            .unwrap()
            .retain(|known, mapping| *known == url || mapping.device.udn() != device.udn());
        DEVICE_URL_MAPPINGS.write().unwrap().insert(
            device.url().to_string(),
            DeviceMapping {
                device: device.clone(),
                services: BTreeMap::new(),
            },
        );
        DEVICE_MAPPINGS.write().unwrap().insert(
            device.udn().to_owned(),
            DeviceMapping {
                device,
                services: BTreeMap::new(),
            },
        );
    }

    /// Retrieves a cached service by device UDN and service ID.
    ///
    /// # Errors
    ///
    /// * If no device with the specified UDN is found in the cache
    /// * If no service with the specified service ID is found on the device
    pub fn get_service(device_udn: &str, service_id: &str) -> Result<Service, ScanError> {
        Ok(DEVICE_MAPPINGS
            .read()
            .unwrap()
            .get(device_udn)
            .ok_or_else(|| ScanError::DeviceUdnNotFound {
                device_udn: device_udn.to_string(),
            })?
            .services
            .get(service_id)
            .ok_or_else(|| ScanError::ServiceIdNotFound {
                service_id: service_id.to_string(),
            })?
            .clone())
    }

    /// Retrieves a cached device and service by device UDN and service ID.
    ///
    /// # Errors
    ///
    /// * If no device with the specified UDN is found in the cache
    /// * If no service with the specified service ID is found on the device
    pub fn get_device_and_service(
        device_udn: &str,
        service_id: &str,
    ) -> Result<(Device, Service), ScanError> {
        let devices = DEVICE_MAPPINGS.read().unwrap();
        let device = devices
            .get(device_udn)
            .ok_or_else(|| ScanError::DeviceUdnNotFound {
                device_udn: device_udn.to_string(),
            })?;
        let resp = (
            device.device.clone(),
            device
                .services
                .get(service_id)
                .ok_or_else(|| ScanError::ServiceIdNotFound {
                    service_id: service_id.to_string(),
                })?
                .clone(),
        );
        drop(devices);

        Ok(resp)
    }

    /// Retrieves a cached device and service by device URL and service ID.
    ///
    /// # Errors
    ///
    /// * If no device with the specified URL is found in the cache
    /// * If no service with the specified service ID is found on the device
    pub fn get_device_and_service_from_url(
        device_url: &str,
        service_id: &str,
    ) -> Result<(Device, Service), ScanError> {
        let devices = DEVICE_URL_MAPPINGS.read().unwrap();
        let device = devices
            .get(device_url)
            .ok_or_else(|| ScanError::DeviceUrlNotFound {
                device_url: device_url.to_string(),
            })?;
        let resp = (
            device.device.clone(),
            device
                .services
                .get(service_id)
                .ok_or_else(|| ScanError::ServiceIdNotFound {
                    service_id: service_id.to_string(),
                })?
                .clone(),
        );
        drop(devices);

        Ok(resp)
    }

    /// Inserts a service into the cache for a specific device.
    ///
    /// The service is added to both the URL-indexed and UDN-indexed device mappings.
    pub fn insert_service(device: &Device, service: &Service) {
        if let Some(device_mapping) = DEVICE_URL_MAPPINGS
            .write()
            .as_mut()
            .unwrap()
            .get_mut(device.url().to_string().as_str())
        {
            device_mapping
                .services
                .insert(service.service_id().to_owned(), service.clone());
        }
        if let Some(device_mapping) = DEVICE_MAPPINGS
            .write()
            .as_mut()
            .unwrap()
            .get_mut(device.udn())
        {
            device_mapping
                .services
                .insert(service.service_id().to_owned(), service.clone());
        }
    }
}

/// Retrieves a cached `UPnP` device by its unique device name (UDN).
///
/// # Errors
///
/// * If a `Device` is not found with the given `udn`
pub fn get_device(udn: &str) -> Result<Device, ScanError> {
    cache::get_device(udn)
}

/// Retrieves a cached `UPnP` service by device UDN and service ID.
///
/// # Errors
///
/// * If a `Service` is not found with the given `device_udn` and `service_id`
pub fn get_service(device_udn: &str, service_id: &str) -> Result<Service, ScanError> {
    cache::get_service(device_udn, service_id)
}

/// Retrieves a cached `UPnP` device and service by device UDN and service ID.
///
/// # Errors
///
/// * If a `Device` or `Service` is not found with the given `device_udn` and `service_id`
pub fn get_device_and_service(
    device_udn: &str,
    service_id: &str,
) -> Result<(Device, Service), ScanError> {
    cache::get_device_and_service(device_udn, service_id)
}

/// Retrieves a cached `UPnP` device by its URL.
///
/// # Errors
///
/// * If a `Device` is not found with the given `url`
pub fn get_device_from_url(url: &str) -> Result<Device, ScanError> {
    cache::get_device_from_url(url)
}

/// Retrieves a cached `UPnP` device and service by device URL and service ID.
///
/// # Errors
///
/// * If a `Device` or `Service` is not found with the given `device_url` and `service_id`
pub fn get_device_and_service_from_url(
    device_url: &str,
    service_id: &str,
) -> Result<(Device, Service), ScanError> {
    cache::get_device_and_service_from_url(device_url, service_id)
}

/// Errors that can occur when executing `UPnP` actions.
#[derive(Debug, Error)]
pub enum ActionError {
    /// Error parsing XML response from `UPnP` device.
    #[error(transparent)]
    Roxml(#[from] roxmltree::Error),
    /// Error from the underlying `UPnP` library.
    #[error(transparent)]
    Rupnp(#[from] rupnp::Error),
    /// Required property missing from `UPnP` action response.
    #[error("Missing property \"{0}\"")]
    MissingProperty(String),
    /// The device refused the action, with this `UPnP` error code.
    #[error("The device answered with the error code {0}")]
    Fault(String),
}

/// Errors that can occur when scanning for `UPnP` devices and services.
#[derive(Debug, Error)]
pub enum ScanError {
    /// `RenderingControl` service not found on the device.
    #[error("Failed to find `RenderingControl` service")]
    RenderingControlNotFound,
    /// `MediaRenderer` service not found on the device.
    #[error("Failed to find MediaRenderer service")]
    MediaRendererNotFound,
    /// `UPnP` device with the specified UDN not found in cache.
    #[error("Failed to find UPnP Device device_udn={device_udn}")]
    DeviceUdnNotFound {
        /// The device UDN that was not found.
        device_udn: String,
    },
    /// `UPnP` device with the specified URL not found in cache.
    #[error("Failed to find UPnP Device device_url={device_url}")]
    DeviceUrlNotFound {
        /// The device URL that was not found.
        device_url: String,
    },
    /// `UPnP` service with the specified service ID not found on the device.
    #[error("Failed to find UPnP Service service_id={service_id}")]
    ServiceIdNotFound {
        /// The service ID that was not found.
        service_id: String,
    },
    /// Error from the underlying `UPnP` library.
    #[error(transparent)]
    Rupnp(#[from] rupnp::Error),
}

/// Reads a `UPnP` duration (`H+:MM:SS`, optionally with a fraction of a second such as
/// `0:03:31.000`) as whole seconds.
///
/// Returns `None` for anything else: an empty text, `NOT_IMPLEMENTED`, or a length too long
/// to count.
#[must_use]
pub fn str_to_duration(duration: &str) -> Option<u32> {
    let duration = duration.trim();
    let (whole, fraction) = duration.split_once('.').unwrap_or((duration, ""));
    // A fraction is digits (`.500`) or a ratio (`.1/2`)
    if !fraction.bytes().all(|x| x.is_ascii_digit() || x == b'/') {
        return None;
    }

    let mut components = 0;
    let mut seconds = 0_u32;
    for component in whole.split(':') {
        if !component.bytes().all(|x| x.is_ascii_digit()) {
            return None;
        }
        seconds = seconds
            .checked_mul(60)?
            .checked_add(component.parse::<u32>().ok()?)?;
        components += 1;
    }

    // Some renderers leave the hours out
    matches!(components, 2 | 3).then_some(seconds)
}

/// The text a device answered for `key`, unless it's empty or `NOT_IMPLEMENTED`.
fn known_text(values: &BTreeMap<String, String>, key: &str) -> Option<String> {
    values
        .get(key)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("NOT_IMPLEMENTED"))
        .map(ToOwned::to_owned)
}

/// The number a device answered for `key`, unless it's not one or the largest `i4`, which
/// `UPnP` has for a counter that's not implemented.
fn known_count(values: &BTreeMap<String, String>, key: &str) -> Option<u32> {
    known_text(values, key)?
        .parse()
        .ok()
        .filter(|count| *count != i32::MAX.unsigned_abs())
}

/// The duration a device answered for `key`, if it's one.
fn known_duration(values: &BTreeMap<String, String>, key: &str) -> Option<u32> {
    str_to_duration(values.get(key)?)
}

/// The metadata a device answered for `key`, if it's readable `DIDL-Lite`.
fn known_metadata(values: &BTreeMap<String, String>, key: &str) -> Option<TrackMetadata> {
    parse_track_metadata(&known_text(values, key)?)
        .inspect_err(|e| log::debug!("Unreadable {key}: {e:?}"))
        .ok()
}

/// Converts a duration in seconds to a string in the format "HH:MM:SS".
#[must_use]
pub fn duration_to_string(duration: u32) -> String {
    format!(
        "{:0>2}:{:0>2}:{:0>2}",
        (duration / 60) / 60,
        (duration / 60) % 60,
        duration % 60
    )
}

static DIDL_LITE_NS: &str = "urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/";
static UPNP_NS: &str = "urn:schemas-upnp-org:metadata-1-0/upnp/";
static DC_NS: &str = "http://purl.org/dc/elements/1.1/";
static SEC_NS: &str = "http://www.sec.co.kr/";

/// What a renderer shows for the item it plays: the `DIDL-Lite` metadata
/// [`set_av_transport_uri`] sends with its URI.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DidlItem {
    /// The item's title (`dc:title`).
    pub title: Option<String>,
    /// Who made it (`dc:creator`).
    pub creator: Option<String>,
    /// Its artist (`upnp:artist`).
    pub artist: Option<String>,
    /// Its album (`upnp:album`).
    pub album: Option<String>,
    /// Its number on its album (`upnp:originalTrackNumber`).
    pub original_track_number: Option<u32>,
    /// Its length in seconds (the resource's `duration`).
    pub duration: Option<u32>,
    /// Where its artwork is (`upnp:albumArtURI`).
    pub album_art_uri: Option<String>,
}

/// Removes extraneous whitespace from an XML document.
fn compress_xml(xml: &str) -> String {
    static BRACKET_WHITESPACE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r">\s+<").expect("Invalid Regex"));
    static BETWEEN_WHITESPACE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\s{2,}").expect("Invalid Regex"));

    BETWEEN_WHITESPACE
        .replace_all(
            BRACKET_WHITESPACE.replace_all(xml.trim(), "><").as_ref(),
            " ",
        )
        .to_string()
        .replace(['\r', '\n'], "")
        .replace("\" >", "\">")
}

/// The `DIDL-Lite` document describing `item`, served at `transport_uri`.
///
/// It is served as `mime_type` (a bare subtype such as `flac` means `audio/flac`) with the
/// DLNA `features` (the fourth field of its `protocolInfo`, `*` when unknown) and `size` in
/// bytes, if known.
#[must_use]
pub fn didl_metadata(
    item: &DidlItem,
    transport_uri: &str,
    mime_type: &str,
    features: Option<&str>,
    size: Option<u64>,
) -> String {
    let escape = |value: &str| xml::escape::escape_str_attribute(value).to_string();
    let element = |name: &str, value: Option<&str>| {
        value.map_or_else(String::new, |value| {
            format!("<{name}>{}</{name}>", escape(value))
        })
    };
    let mime_type = if mime_type.contains('/') {
        mime_type.to_string()
    } else {
        format!("audio/{mime_type}")
    };
    let features = features.unwrap_or("*");

    let metadata = format!(
        r#"
        <DIDL-Lite
            xmlns="{DIDL_LITE_NS}"
            xmlns:dc="{DC_NS}"
            xmlns:sec="{SEC_NS}"
            xmlns:upnp="{UPNP_NS}">
            <item id="0" parentID="-1" restricted="false">
                <upnp:class>object.item.audioItem.musicTrack</upnp:class>
                {title}
                {creator}
                {artist}
                {album}
                {original_track_number}
                {album_art_uri}
                <res{duration}{size} protocolInfo="http-get:*:{mime_type}:{features}">{transport_uri}</res>
            </item>
        </DIDL-Lite>
        "#,
        title = element("dc:title", item.title.as_deref()),
        creator = element("dc:creator", item.creator.as_deref()),
        artist = element("upnp:artist", item.artist.as_deref()),
        album = element("upnp:album", item.album.as_deref()),
        original_track_number = item.original_track_number.map_or_else(String::new, |x| {
            format!("<upnp:originalTrackNumber>{x}</upnp:originalTrackNumber>")
        }),
        album_art_uri = element("upnp:albumArtURI", item.album_art_uri.as_deref()),
        duration = item.duration.map_or_else(String::new, |x| format!(
            " duration=\"{}\"",
            duration_to_string(x)
        )),
        size = size.map_or_else(String::new, |x| format!(" size=\"{x}\"")),
        transport_uri = escape(transport_uri),
    );

    compress_xml(&metadata)
}

/// Sets the AV transport URI for a `UPnP` device, with the `DIDL-Lite` metadata of
/// `item` (see [`didl_metadata`]).
///
/// # Errors
///
/// * If the action failed to execute
///
/// # Examples
///
/// ```rust,no_run
/// # use switchy_upnp::{DidlItem, get_device_and_service, set_av_transport_uri};
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// # let device_udn = "uuid:device-id";
/// let (device, service) =
///     get_device_and_service(device_udn, "urn:upnp-org:serviceId:AVTransport")?;
/// set_av_transport_uri(
///     &service,
///     device.url(),
///     0,
///     "https://example.com/track.flac",
///     "audio/flac",
///     Some("DLNA.ORG_OP=11"),
///     &DidlItem {
///         title: Some("Track Title".to_string()),
///         artist: Some("Artist".to_string()),
///         album: Some("Album".to_string()),
///         original_track_number: Some(1),
///         duration: Some(211),
///         ..DidlItem::default()
///     },
///     None,
/// )
/// .await?;
/// # Ok(())
/// # }
/// ```
#[allow(clippy::too_many_arguments)]
pub async fn set_av_transport_uri(
    service: &Service,
    device_url: &Uri,
    instance_id: u32,
    transport_uri: &str,
    mime_type: &str,
    features: Option<&str>,
    item: &DidlItem,
    size: Option<u64>,
) -> Result<BTreeMap<String, String>, ActionError> {
    let metadata = didl_metadata(item, transport_uri, mime_type, features, size);
    let metadata = xml::escape::escape_str_attribute(&metadata).to_string();
    let transport_uri = xml::escape::escape_str_attribute(transport_uri);

    let args = format!(
        r"
        <InstanceID>{instance_id}</InstanceID>
        <CurrentURI>{transport_uri}</CurrentURI>
        <CurrentURIMetaData>{metadata}</CurrentURIMetaData>
        "
    );
    let args = compress_xml(&args);
    log::debug!("set_av_transport_uri args={args}");

    request::act(service, device_url, "SetAVTransportURI", &args).await
}

/// Parsed track metadata from `UPnP` `DIDL-Lite` XML.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TrackMetadata {
    /// List of track metadata items parsed from the XML.
    items: Vec<TrackMetadataItem>,
}

/// A single track metadata item from `UPnP` `DIDL-Lite` XML.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TrackMetadataItem {
    /// `UPnP` class of the item (e.g., "object.item.audioItem.musicTrack").
    upnp_class: Option<String>,
    /// Artist name from `UPnP` metadata.
    upnp_artist: Option<String>,
    /// Album name from `UPnP` metadata.
    upnp_album: Option<String>,
    /// Original track number from `UPnP` metadata.
    upnp_original_track_number: Option<String>,
    /// Track title from Dublin Core metadata.
    dc_title: Option<String>,
    /// Creator name from Dublin Core metadata.
    dc_creator: Option<String>,
    /// Resource information for the track.
    res: TrackMetadataItemResource,
}

/// Resource information for a track metadata item.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TrackMetadataItemResource {
    /// Duration of the track in seconds.
    duration: Option<u32>,
    /// Protocol information describing the resource format.
    protocol_info: Option<String>,
    /// URI of the media resource.
    source: String,
}

// "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:sec=\"http://www.sec.co.kr/\" xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">
//     <item id=\"0\" parentID=\"-1\" restricted=\"false\">
//         <upnp:class>object.item.audioItem.musicTrack</upnp:class>
//         <dc:title>Friday</dc:title>
//         <dc:creator>Rebecca Black</dc:creator>
//         <upnp:artist>Rebecca Black</upnp:artist>
//         <upnp:album>Friday</upnp:album>
//         <upnp:originalTrackNumber>1</upnp:originalTrackNumber>
//         <res duration=\"00:03:31\" protocolInfo=\"http-get:*:audio/flac:*\">http://192.168.254.137:8001/track?trackId=12911&amp;source=LIBRARY</res>
//     </item>
// </DIDL-Lite>"
fn parse_track_metadata(track_metadata: &str) -> Result<TrackMetadata, ActionError> {
    let doc = roxmltree::Document::parse(track_metadata)?;

    let items = doc
        .descendants()
        .filter(|x| x.tag_name().name().to_lowercase() == "item")
        .map(|x| {
            let upnp_class = x.descendants().find(|x| {
                x.tag_name().namespace().is_some_and(|n| n == UPNP_NS)
                    && x.tag_name().name().to_lowercase() == "class"
            });
            let upnp_artist = x.descendants().find(|x| {
                x.tag_name().namespace().is_some_and(|n| n == UPNP_NS)
                    && x.tag_name().name().to_lowercase() == "artist"
            });
            let upnp_album = x.descendants().find(|x| {
                x.tag_name().namespace().is_some_and(|n| n == UPNP_NS)
                    && x.tag_name().name().to_lowercase() == "album"
            });
            let upnp_original_track_number = x.descendants().find(|x| {
                x.tag_name().namespace().is_some_and(|n| n == UPNP_NS)
                    && x.tag_name().name().to_lowercase() == "originaltracknumber"
            });
            let dc_title = x.descendants().find(|x| {
                x.tag_name().namespace().is_some_and(|n| n == DC_NS)
                    && x.tag_name().name().to_lowercase() == "title"
            });
            let dc_creator = x.descendants().find(|x| {
                x.tag_name().namespace().is_some_and(|n| n == DC_NS)
                    && x.tag_name().name().to_lowercase() == "creator"
            });
            let res = x
                .descendants()
                .find(|x| {
                    x.tag_name().namespace().is_some_and(|n| n == DIDL_LITE_NS)
                        && x.tag_name().name().to_lowercase() == "res"
                })
                .ok_or_else(|| ActionError::MissingProperty("Missing res".into()))?;
            Ok(TrackMetadataItem {
                upnp_class: upnp_class.and_then(|x| x.text()).map(ToOwned::to_owned),
                upnp_artist: upnp_artist.and_then(|x| x.text()).map(ToOwned::to_owned),
                upnp_album: upnp_album.and_then(|x| x.text()).map(ToOwned::to_owned),
                upnp_original_track_number: upnp_original_track_number
                    .and_then(|x| x.text())
                    .map(ToOwned::to_owned),
                dc_title: dc_title.and_then(|x| x.text()).map(ToOwned::to_owned),
                dc_creator: dc_creator.and_then(|x| x.text()).map(ToOwned::to_owned),
                res: TrackMetadataItemResource {
                    duration: res.attribute("duration").and_then(str_to_duration),
                    protocol_info: res.attribute("protocolInfo").map(ToOwned::to_owned),
                    source: res
                        .text()
                        .ok_or_else(|| ActionError::MissingProperty("Missing res value".into()))?
                        .to_owned(),
                },
            })
        })
        .collect::<Result<Vec<_>, ActionError>>();

    Ok(TrackMetadata { items: items? })
}

/// What a `UPnP` `AVTransport` service is doing (its `TransportState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportState {
    /// Nothing plays.
    Stopped,
    /// The media plays.
    Playing,
    /// Between states, such as loading or buffering the media.
    Transitioning,
    /// The media is paused.
    PausedPlayback,
    /// Nothing is loaded.
    NoMediaPresent,
}

impl TransportState {
    /// Reads a `TransportState`. Returns `None` for one that's not known here, such as a
    /// recording or vendor-defined one.
    #[must_use]
    pub fn parse(state: &str) -> Option<Self> {
        Some(match state.trim().to_ascii_uppercase().as_str() {
            "STOPPED" => Self::Stopped,
            "PLAYING" => Self::Playing,
            "TRANSITIONING" => Self::Transitioning,
            "PAUSED_PLAYBACK" => Self::PausedPlayback,
            "NO_MEDIA_PRESENT" => Self::NoMediaPresent,
            _ => return None,
        })
    }

    /// Whether nothing plays and nothing is about to.
    #[must_use]
    pub const fn is_stopped(self) -> bool {
        matches!(self, Self::Stopped | Self::NoMediaPresent)
    }
}

/// `UPnP` `AVTransport` service transport information. What the device doesn't tell is `None`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TransportInfo {
    /// Current transport status (e.g., "OK", "`ERROR_OCCURRED`").
    pub current_transport_status: Option<String>,
    /// Current transport state (e.g., "PLAYING", "`PAUSED_PLAYBACK`", "STOPPED").
    pub current_transport_state: Option<String>,
    /// Current playback speed (typically "1" for normal speed).
    pub current_speed: Option<String>,
}

impl TransportInfo {
    /// The transport state, if it's a known one.
    #[must_use]
    pub fn state(&self) -> Option<TransportState> {
        TransportState::parse(self.current_transport_state.as_deref()?)
    }

    /// Whether the device says that playing its media failed.
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.current_transport_status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("ERROR_OCCURRED"))
    }
}

impl From<&BTreeMap<String, String>> for TransportInfo {
    fn from(values: &BTreeMap<String, String>) -> Self {
        Self {
            current_transport_status: known_text(values, "CurrentTransportStatus"),
            current_transport_state: known_text(values, "CurrentTransportState"),
            current_speed: known_text(values, "CurrentSpeed"),
        }
    }
}

/// Retrieves transport information from a `UPnP` `AVTransport` service.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn get_transport_info(
    service: &Service,
    url: &Uri,
    instance_id: u32,
) -> Result<TransportInfo, ActionError> {
    let map = request::act(
        service,
        url,
        "GetTransportInfo",
        &format!("<InstanceID>{instance_id}</InstanceID>"),
    )
    .await?;

    Ok((&map).into())
}

/// `UPnP` `AVTransport` service position information. What the device doesn't tell is `None`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct PositionInfo {
    /// Current track number in the playlist (1-based).
    pub track: Option<u32>,
    /// Relative playback position in seconds within the current track.
    pub rel_time: Option<u32>,
    /// Absolute playback position in seconds across the entire playlist.
    pub abs_time: Option<u32>,
    /// URI of the current track.
    pub track_uri: Option<String>,
    /// Metadata for the current track.
    pub track_metadata: Option<TrackMetadata>,
    /// Relative counter value.
    pub rel_count: Option<u32>,
    /// Absolute counter value.
    pub abs_count: Option<u32>,
    /// Total duration of the current track in seconds.
    pub track_duration: Option<u32>,
}

impl PositionInfo {
    /// The position in the current track in seconds: `RelTime`, or `AbsTime` when the
    /// device fills only that one (it may leave the other at zero).
    #[must_use]
    pub fn position(&self) -> Option<u32> {
        let reported = [self.rel_time, self.abs_time];
        reported
            .into_iter()
            .flatten()
            .find(|time| *time > 0)
            .or_else(|| reported.into_iter().flatten().next())
    }
}

impl From<&BTreeMap<String, String>> for PositionInfo {
    fn from(values: &BTreeMap<String, String>) -> Self {
        Self {
            track: known_count(values, "Track"),
            rel_time: known_duration(values, "RelTime"),
            abs_time: known_duration(values, "AbsTime"),
            track_uri: known_text(values, "TrackURI"),
            track_metadata: known_metadata(values, "TrackMetaData"),
            rel_count: known_count(values, "RelCount"),
            abs_count: known_count(values, "AbsCount"),
            track_duration: known_duration(values, "TrackDuration"),
        }
    }
}

/// Retrieves position information from a `UPnP` `AVTransport` service.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn get_position_info(
    service: &Service,
    url: &Uri,
    instance_id: u32,
) -> Result<PositionInfo, ActionError> {
    let map = request::act(
        service,
        url,
        "GetPositionInfo",
        &format!("<InstanceID>{instance_id}</InstanceID>"),
    )
    .await?;

    Ok((&map).into())
}

/// Seeks to a specific position in the current media on a `UPnP` `AVTransport` service.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn seek(
    service: &Service,
    url: &Uri,
    instance_id: u32,
    unit: &str,
    target: u32,
) -> Result<BTreeMap<String, String>, ActionError> {
    let target_str = duration_to_string(target);
    log::trace!("seek: seeking to target={target_str} instance_id={instance_id} unit={unit}");

    request::act(
        service,
        url,
        "Seek",
        &format!(
            r"
                <InstanceID>{instance_id}</InstanceID>
                <Unit>{unit}</Unit>
                <Target>{target_str}</Target>
                "
        ),
    )
    .await
}

/// Retrieves the volume from a `UPnP` `RenderingControl` service.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn get_volume(
    service: &Service,
    url: &Uri,
    instance_id: u32,
    channel: &str,
) -> Result<BTreeMap<String, String>, ActionError> {
    request::act(
        service,
        url,
        "GetVolume",
        &format!("<InstanceID>{instance_id}</InstanceID><Channel>{channel}</Channel>"),
    )
    .await
}

/// Sets the volume on a `UPnP` `RenderingControl` service.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn set_volume(
    service: &Service,
    url: &Uri,
    instance_id: u32,
    channel: &str,
    volume: u16,
) -> Result<BTreeMap<String, String>, ActionError> {
    request::act(service, url,
            "SetVolume",
            &format!("<InstanceID>{instance_id}</InstanceID><Channel>{channel}</Channel><DesiredVolume>{volume}</DesiredVolume>"),
        ).await
}

/// The volumes a `UPnP` `RenderingControl` service accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeRange {
    /// The volume at which it's silent.
    pub minimum: u16,
    /// The loudest volume.
    pub maximum: u16,
    /// The distance between two volumes.
    pub step: u16,
}

impl Default for VolumeRange {
    /// Percent, which most devices use.
    fn default() -> Self {
        Self {
            minimum: 0,
            maximum: 100,
            step: 1,
        }
    }
}

impl VolumeRange {
    /// The range from the texts a device describes it with. Returns `None` if they aren't
    /// one.
    fn parse(minimum: &str, maximum: &str, step: Option<&str>) -> Option<Self> {
        let minimum = minimum.trim().parse().ok()?;
        let maximum = maximum.trim().parse().ok()?;
        (minimum < maximum).then(|| Self {
            minimum,
            maximum,
            step: step
                .and_then(|step| step.trim().parse().ok())
                .filter(|step| *step > 0)
                .unwrap_or(1),
        })
    }

    /// The device's volume for `level`, from 0.0 (silent) to 1.0 (the loudest).
    #[must_use]
    pub fn volume(&self, level: f64) -> u16 {
        let level = if level.is_finite() {
            level.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let span = f64::from(self.maximum.saturating_sub(self.minimum));
        let step = f64::from(self.step.max(1));
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let above = ((level * span / step).round() * step).min(span) as u16;
        self.minimum.saturating_add(above)
    }

    /// The level of the device's `volume`, from 0.0 (silent) to 1.0 (the loudest): what
    /// [`Self::volume`] gives the volume for.
    #[must_use]
    pub fn level(&self, volume: u16) -> f64 {
        let span = f64::from(self.maximum.saturating_sub(self.minimum).max(1));
        (f64::from(volume.saturating_sub(self.minimum)) / span).min(1.0)
    }
}

/// Retrieves the range of volumes a `UPnP` `RenderingControl` service accepts, from its
/// description. A service whose description gives none has the default range.
///
/// # Errors
///
/// * If the service's description, or the range in it, can't be read
pub async fn get_volume_range(service: &Service, url: &Uri) -> Result<VolumeRange, ActionError> {
    let Some(range) = request::allowed_range(service, url, "Volume").await? else {
        return Ok(VolumeRange::default());
    };
    VolumeRange::parse(&range.minimum, &range.maximum, range.step.as_deref())
        .ok_or_else(|| ActionError::MissingProperty("allowedValueRange".to_string()))
}

/// Retrieves the volume a `UPnP` `RenderingControl` service is at, in its own
/// [`VolumeRange`]. Returns `None` if it doesn't tell one.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn get_current_volume(
    service: &Service,
    url: &Uri,
    instance_id: u32,
    channel: &str,
) -> Result<Option<u16>, ActionError> {
    let values = get_volume(service, url, instance_id, channel).await?;
    Ok(known_count(&values, "CurrentVolume").and_then(|volume| volume.try_into().ok()))
}

/// Sets how a `UPnP` `AVTransport` service plays its media, such as `NORMAL`, which is once,
/// or `REPEAT_ONE`.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn set_play_mode(
    service: &Service,
    url: &Uri,
    instance_id: u32,
    mode: &str,
) -> Result<BTreeMap<String, String>, ActionError> {
    request::act(
        service,
        url,
        "SetPlayMode",
        &format!("<InstanceID>{instance_id}</InstanceID><NewPlayMode>{mode}</NewPlayMode>"),
    )
    .await
}

/// The instances of a `UPnP` device's services that belong to one of its connections.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConnectionInstances {
    /// The `AVTransport` instance.
    pub av_transport: Option<u32>,
    /// The `RenderingControl` instance.
    pub rendering_control: Option<u32>,
}

/// Retrieves the service instances of a `UPnP` device's current connection from its
/// `ConnectionManager` service: its first connection, or 0, the one of a device that doesn't
/// manage connections.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn get_connection_instances(
    service: &Service,
    url: &Uri,
) -> Result<ConnectionInstances, ActionError> {
    let connection_id = request::act(service, url, "GetCurrentConnectionIDs", "")
        .await
        .ok()
        .and_then(|values| {
            known_text(&values, "ConnectionIDs")?
                .split(',')
                .find_map(|id| id.trim().parse::<u32>().ok())
        })
        .unwrap_or(0);

    let values = request::act(
        service,
        url,
        "GetCurrentConnectionInfo",
        &format!("<ConnectionID>{connection_id}</ConnectionID>"),
    )
    .await?;

    Ok(ConnectionInstances {
        av_transport: known_count(&values, "AVTransportID"),
        rendering_control: known_count(&values, "RcsID"),
    })
}

/// The first service of `device` (or of a device within it) that has the type `service_type`,
/// such as `RenderingControl`, in any version.
#[must_use]
pub fn find_service<'a>(device: &'a DeviceSpec, service_type: &str) -> Option<&'a Service> {
    device
        .services_iter()
        .find(|service| service.service_type().typ() == service_type)
}

/// `UPnP` `AVTransport` service media information. What the device doesn't tell is `None`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MediaInfo {
    /// Total duration of the media in seconds.
    media_duration: Option<u32>,
    /// Recording medium type.
    record_medium: Option<String>,
    /// Write status of the media.
    write_status: Option<String>,
    /// Metadata for the current media URI.
    current_uri_metadata: Option<TrackMetadata>,
    /// Number of tracks in the current playlist.
    nr_tracks: Option<u32>,
    /// Playback medium type (e.g., "NETWORK", "NONE").
    play_medium: Option<String>,
    /// URI of the current media.
    current_uri: Option<String>,
}

impl From<&BTreeMap<String, String>> for MediaInfo {
    fn from(values: &BTreeMap<String, String>) -> Self {
        Self {
            media_duration: known_duration(values, "MediaDuration"),
            record_medium: known_text(values, "RecordMedium"),
            write_status: known_text(values, "WriteStatus"),
            current_uri_metadata: known_metadata(values, "CurrentURIMetaData"),
            nr_tracks: known_count(values, "NrTracks"),
            play_medium: known_text(values, "PlayMedium"),
            current_uri: known_text(values, "CurrentURI"),
        }
    }
}

/// Retrieves media information from a `UPnP` `AVTransport` service.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn get_media_info(
    service: &Service,
    url: &Uri,
    instance_id: u32,
) -> Result<MediaInfo, ActionError> {
    let map = request::act(
        service,
        url,
        "GetMediaInfo",
        &format!("<InstanceID>{instance_id}</InstanceID>"),
    )
    .await?;

    Ok((&map).into())
}

/// Retrieves the URI a `UPnP` `AVTransport` service is currently set to play.
///
/// Reads `CurrentURI` from `GetMediaInfo`, falling back to `TrackURI` from
/// `GetPositionInfo` when the renderer leaves it empty or can't answer. Only the URI is
/// read, so renderers whose metadata isn't DIDL-Lite (another app's stream) still answer.
///
/// Returns `None` when the renderer has no URI loaded.
///
/// # Errors
///
/// * If both actions failed to execute
pub async fn get_current_uri(
    service: &Service,
    url: &Uri,
    instance_id: u32,
) -> Result<Option<String>, ActionError> {
    let args = format!("<InstanceID>{instance_id}</InstanceID>");

    let media_error = match request::act(service, url, "GetMediaInfo", &args).await {
        Ok(map) => {
            if let Some(uri) = known_text(&map, "CurrentURI") {
                return Ok(Some(uri));
            }
            None
        }
        Err(e) => Some(e),
    };

    match request::act(service, url, "GetPositionInfo", &args).await {
        Ok(map) => Ok(known_text(&map, "TrackURI")),
        Err(e) => Err(media_error.unwrap_or(e)),
    }
}

/// Subscribes to events from a `UPnP` service.
///
/// # Errors
///
/// * If the subscription failed to execute
pub async fn subscribe_events(
    service: &Service,
    url: &Uri,
) -> Result<
    (
        String,
        impl Stream<Item = Result<BTreeMap<String, String>, rupnp::Error>> + use<>,
    ),
    ScanError,
> {
    let (url, stream) = service.subscribe(url, 300).await?;

    Ok((url, stream.map(|x| x.map(|x| x.into_iter().collect()))))
}

/// Starts playback on a `UPnP` `AVTransport` service.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn play(
    service: &Service,
    url: &Uri,
    instance_id: u32,
    speed: f64,
) -> Result<BTreeMap<String, String>, ActionError> {
    request::act(
        service,
        url,
        "Play",
        &format!("<InstanceID>{instance_id}</InstanceID><Speed>{speed}</Speed>"),
    )
    .await
}

/// Pauses playback on a `UPnP` `AVTransport` service.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn pause(
    service: &Service,
    url: &Uri,
    instance_id: u32,
) -> Result<BTreeMap<String, String>, ActionError> {
    request::act(
        service,
        url,
        "Pause",
        &format!("<InstanceID>{instance_id}</InstanceID>"),
    )
    .await
}

/// Stops playback on a `UPnP` `AVTransport` service.
///
/// # Errors
///
/// * If the action failed to execute
pub async fn stop(
    service: &Service,
    url: &Uri,
    instance_id: u32,
) -> Result<BTreeMap<String, String>, ActionError> {
    request::act(
        service,
        url,
        "Stop",
        &format!("<InstanceID>{instance_id}</InstanceID>"),
    )
    .await
}

/// Scans and retrieves information about a `UPnP` service.
///
/// # Errors
///
/// * If failed to scan for `UPnP` services
pub async fn scan_service(
    url: Option<&Uri>,
    service: &Service,
    path: Option<&str>,
) -> Result<UpnpService, ScanError> {
    let path = path.unwrap_or_default();

    log::debug!(
        "\n\
        {path}Scanning service:\n\t\
        {path}service_type={}\n\t\
        {path}service_id={}\n\t\
        ",
        service.service_type(),
        service.service_id(),
    );

    log::trace!(
        "service '{}' scpd={}",
        service.service_id(),
        if let Some(url) = url {
            format!("{:?}", service.scpd(url).await.ok())
        } else {
            "N/A".to_string()
        }
    );

    Ok(service.into())
}

/// Scans a `UPnP` device and its sub-devices, returning information about all discovered devices.
///
/// # Errors
///
/// * If failed to scan for `UPnP` devices
#[async_recursion]
pub async fn scan_device(
    device: Option<Device>,
    spec: &DeviceSpec,
    path: Option<&str>,
) -> Result<Vec<UpnpDevice>, ScanError> {
    let path = path.unwrap_or_default();

    log::debug!(
        "\n\
        {path}Scanning device: {}\n\t\
        {path}url={:?}\n\t\
        {path}manufacturer={}\n\t\
        {path}manufacturer_url={}\n\t\
        {path}model_name={}\n\t\
        {path}model_description={}\n\t\
        {path}model_number={}\n\t\
        {path}model_url={}\n\t\
        {path}serial_number={}\n\t\
        {path}udn={}\n\t\
        {path}upc={}\
        ",
        spec.friendly_name(),
        device.as_ref().map(rupnp::Device::url),
        spec.manufacturer(),
        spec.manufacturer_url().unwrap_or("N/A"),
        spec.model_name(),
        spec.model_description().unwrap_or("N/A"),
        spec.model_number().unwrap_or("N/A"),
        spec.model_url().unwrap_or("N/A"),
        spec.serial_number().unwrap_or("N/A"),
        spec.udn(),
        spec.upc().unwrap_or("N/A"),
    );

    let upnp_device: UpnpDevice = spec.into();
    let mut upnp_services = vec![];

    let services = spec.services();

    if services.is_empty() {
        log::debug!("no services for {}", spec.friendly_name());
    } else {
        let path = format!("{path}\t");
        for service in services {
            if let Some(device) = &device {
                cache::insert_service(device, service);
            }
            upnp_services.push(
                scan_service(
                    device.as_ref().map(rupnp::Device::url),
                    service,
                    Some(&path),
                )
                .await?,
            );
        }
    }

    let mut upnp_devices = vec![upnp_device.with_services(upnp_services)];

    let sub_devices = spec.devices();

    if sub_devices.is_empty() {
        log::debug!("no sub-devices for {}", spec.friendly_name());
    } else {
        let path = format!("{path}\t");
        for sub in sub_devices {
            // FIXME: should somehow insert sub-devices into the cache
            upnp_devices.extend_from_slice(&scan_device(None, sub, Some(&path)).await?);
        }
    }

    Ok(upnp_devices)
}

static UPNP_DEVICE_SCANNER: LazyLock<Arc<Mutex<UpnpDeviceScanner>>> =
    LazyLock::new(|| Arc::new(Mutex::new(UpnpDeviceScanner::new())));

static SCANNER: LazyLock<Box<dyn UpnpScanner>> = LazyLock::new(|| {
    #[cfg(feature = "simulator")]
    {
        Box::new(scanner::simulator::SimulatorScanner)
    }

    #[cfg(not(feature = "simulator"))]
    {
        Box::new(scanner::RupnpScanner)
    }
});

/// Scans the network for `UPnP` devices and caches them.
///
/// # Errors
///
/// * If failed to scan for `UPnP` devices
pub async fn scan_devices() -> Result<(), UpnpDeviceScannerError> {
    UPNP_DEVICE_SCANNER.lock().await.scan().await
}

/// Scans the network for `UPnP` devices again, for those that were switched on or moved to
/// another address since the last scan. Devices that don't answer this time stay known.
///
/// Right after another scan this does nothing.
///
/// # Errors
///
/// * If failed to scan for `UPnP` devices
pub async fn rescan_devices() -> Result<(), UpnpDeviceScannerError> {
    UPNP_DEVICE_SCANNER.lock().await.rescan().await
}

/// Returns the list of cached `UPnP` devices from the last scan.
#[must_use]
pub async fn devices() -> Vec<UpnpDevice> {
    UPNP_DEVICE_SCANNER.lock().await.devices.clone()
}

/// How long after a scan another one isn't worth it.
const RESCAN_INTERVAL: Duration = Duration::from_secs(10);

/// Scanner for discovering `UPnP` devices on the network.
#[derive(Default)]
pub struct UpnpDeviceScanner {
    /// When the last scan ended.
    scanned_at: Option<Instant>,
    /// List of discovered `UPnP` devices from the most recent scan.
    pub devices: Vec<UpnpDevice>,
}

/// Errors that can occur when scanning for `UPnP` devices.
#[allow(dead_code)]
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Error)]
pub enum UpnpDeviceScannerError {
    /// No audio outputs are available.
    #[error("No outputs available")]
    NoOutputs,
    /// Error from the underlying `UPnP` library.
    #[error(transparent)]
    Rupnp(#[from] rupnp::Error),
    /// Error scanning for `UPnP` devices or services.
    #[error(transparent)]
    Scan(#[from] ScanError),
}

impl UpnpDeviceScanner {
    /// Creates a new `UPnP` device scanner.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Scans the network for `UPnP` devices and populates the device list.
    ///
    /// This method discovers devices on the local network, caches them, and stores
    /// their information in the scanner's device list. If devices have already been
    /// found, this method returns immediately without performing another scan: see
    /// [`Self::rescan`].
    ///
    /// # Errors
    ///
    /// * If failed to scan for `UPnP` devices
    pub async fn scan(&mut self) -> Result<(), UpnpDeviceScannerError> {
        if !self.devices.is_empty() {
            return Ok(());
        }
        self.discover().await
    }

    /// Scans the network for `UPnP` devices also when some have already been found, unless
    /// it was only just scanned.
    ///
    /// Devices that don't answer this time stay in the device list.
    ///
    /// # Errors
    ///
    /// * If failed to scan for `UPnP` devices
    pub async fn rescan(&mut self) -> Result<(), UpnpDeviceScannerError> {
        if self
            .scanned_at
            .is_some_and(|at| at.elapsed() < RESCAN_INTERVAL)
        {
            return Ok(());
        }
        self.discover().await
    }

    async fn discover(&mut self) -> Result<(), UpnpDeviceScannerError> {
        let search_target = SearchTarget::RootDevice;
        let devices = SCANNER
            .discover(&search_target, Duration::from_secs(3))
            .await?;
        pin_utils::pin_mut!(devices);

        let mut upnp_devices = vec![];

        loop {
            match devices.try_next().await {
                Ok(Some(device)) => {
                    cache::insert_device(device.clone());
                    let spec: &DeviceSpec = &device;
                    upnp_devices
                        .extend_from_slice(&scan_device(Some(device.clone()), spec, None).await?);
                }
                Ok(None) => {
                    break;
                }
                Err(e) => {
                    log::error!("Received error device response: {e:?}");
                }
            }
        }

        if upnp_devices.is_empty() {
            log::debug!("No `UPnP` devices discovered");
        }

        self.devices = upnp_devices
            .into_iter()
            .chain(std::mem::take(&mut self.devices))
            .unique_by(|x| x.udn.clone())
            .collect::<Vec<_>>();
        self.scanned_at = Some(Instant::now());

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn test_str_to_duration_valid_formats() {
        assert_eq!(str_to_duration("00:00:00"), Some(0));
        assert_eq!(str_to_duration("00:00:01"), Some(1));
        assert_eq!(str_to_duration("00:01:00"), Some(60));
        assert_eq!(str_to_duration("01:00:00"), Some(3600));
        assert_eq!(str_to_duration("00:03:31"), Some(211));
        assert_eq!(str_to_duration("01:30:45"), Some(5445));
        assert_eq!(str_to_duration("10:15:20"), Some(36_920));
    }

    #[test_log::test]
    fn durations_devices_answer_never_panic() {
        for known in ["0:03:31.000", "0:03:31.1/2", " 00:03:31\n", "03:31"] {
            assert_eq!(str_to_duration(known), Some(211), "{known:?}");
        }
        for unknown in [
            "",
            " ",
            ":",
            "::",
            "NOT_IMPLEMENTED",
            "END_OF_MEDIA",
            "211",
            "-0:00:01",
            "+1:00:00",
            "0:0a:00",
            "0:00:00:00",
            "0:03:31.abc",
            "99999999999:00:00",
            "4294967295:59:59",
            "0:03:\u{663}\u{661}",
        ] {
            assert_eq!(str_to_duration(unknown), None, "{unknown:?}");
        }
    }

    fn answer(values: &[(&str, &str)]) -> BTreeMap<String, String> {
        values
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    #[test_log::test]
    fn what_a_device_does_not_tell_is_none() {
        let not_implemented = answer(&[
            ("Track", "NOT_IMPLEMENTED"),
            ("TrackDuration", "NOT_IMPLEMENTED"),
            ("TrackMetaData", "NOT_IMPLEMENTED"),
            ("TrackURI", ""),
            ("RelTime", "NOT_IMPLEMENTED"),
            ("AbsTime", ""),
            ("RelCount", "2147483647"),
            ("AbsCount", "-1"),
        ]);
        for values in [&answer(&[]), &not_implemented] {
            let info = PositionInfo::from(values);
            assert_eq!(info.track, None);
            assert_eq!(info.track_duration, None);
            assert!(info.track_metadata.is_none());
            assert_eq!(info.track_uri, None);
            assert_eq!((info.rel_time, info.abs_time), (None, None));
            assert_eq!((info.rel_count, info.abs_count), (None, None));
            assert_eq!(info.position(), None);
        }
        // Metadata that isn't DIDL-Lite doesn't take the rest of the answer with it
        let info = PositionInfo::from(&answer(&[
            ("TrackMetaData", "<unclosed"),
            ("RelTime", "0:00:10"),
        ]));
        assert!(info.track_metadata.is_none());
        assert_eq!(info.position(), Some(10));

        let info = TransportInfo::from(&answer(&[("CurrentTransportState", "PLAYING")]));
        assert_eq!(info.state(), Some(TransportState::Playing));
        assert!(!info.is_error());
        assert_eq!(TransportInfo::from(&answer(&[])).state(), None);
        assert_eq!(TransportState::parse("VENDOR_DEFINED"), None);

        let info = MediaInfo::from(&not_implemented);
        assert_eq!(info.media_duration, None);
        assert_eq!(info.nr_tracks, None);
    }

    #[test_log::test]
    fn the_position_is_whichever_time_the_device_fills() {
        let position = |rel: &str, abs: &str| {
            PositionInfo::from(&answer(&[("RelTime", rel), ("AbsTime", abs)])).position()
        };
        assert_eq!(position("0:00:10", "NOT_IMPLEMENTED"), Some(10));
        assert_eq!(position("0:00:10", "0:00:00"), Some(10));
        assert_eq!(position("NOT_IMPLEMENTED", "0:00:10"), Some(10));
        assert_eq!(position("0:00:00", "0:00:10"), Some(10));
        assert_eq!(position("0:00:10", "0:10:10"), Some(10));
        assert_eq!(position("0:00:00", "NOT_IMPLEMENTED"), Some(0));
    }

    #[test_log::test]
    fn a_level_maps_to_the_devices_volumes() {
        let percent = VolumeRange::default();
        assert_eq!(percent.volume(0.0), 0);
        assert_eq!(percent.volume(0.5), 50);
        assert_eq!(percent.volume(1.0), 100);
        assert_eq!(percent.volume(7.0), 100);
        assert_eq!(percent.volume(-1.0), 0);
        assert_eq!(percent.volume(f64::NAN), 0);

        let range = VolumeRange::parse("10", "50", Some("5")).unwrap();
        assert_eq!(range.volume(0.0), 10);
        assert_eq!(range.volume(0.5), 30);
        assert_eq!(range.volume(0.55), 30);
        assert_eq!(range.volume(1.0), 50);
        // A step that doesn't divide the range stays within it
        let range = VolumeRange::parse("0", "10", Some("4")).unwrap();
        assert_eq!(range.volume(1.0), 10);

        // Back again: what a device tells is never changed by the way
        for range in [
            percent,
            range,
            VolumeRange::parse("10", "50", Some("5")).unwrap(),
        ] {
            for volume in (range.minimum..=range.maximum).step_by(range.step.into()) {
                assert_eq!(range.volume(range.level(volume)), volume, "{range:?}");
            }
        }
        assert!(percent.level(0).abs() < f64::EPSILON);
        assert!((percent.level(300) - 1.0).abs() < f64::EPSILON);

        assert_eq!(VolumeRange::parse("0", "", None), None);
        assert_eq!(VolumeRange::parse("5", "5", None), None);
        assert_eq!(VolumeRange::parse("0", "100", Some("0")).unwrap().step, 1);
    }

    #[test_log::test]
    fn test_duration_to_string_various_durations() {
        assert_eq!(duration_to_string(0), "00:00:00");
        assert_eq!(duration_to_string(1), "00:00:01");
        assert_eq!(duration_to_string(60), "00:01:00");
        assert_eq!(duration_to_string(3600), "01:00:00");
        assert_eq!(duration_to_string(211), "00:03:31");
        assert_eq!(duration_to_string(5445), "01:30:45");
        assert_eq!(duration_to_string(36_920), "10:15:20");
    }

    #[test_log::test]
    fn test_duration_roundtrip_conversion() {
        let test_cases = vec![
            "00:00:00", "00:00:30", "00:05:45", "01:23:45", "10:00:00", "23:59:59",
        ];

        for original in test_cases {
            let seconds = str_to_duration(original).unwrap();
            let converted = duration_to_string(seconds);
            assert_eq!(
                original, converted,
                "Roundtrip conversion failed for {original}"
            );
        }
    }

    #[test_log::test]
    fn didl_metadata_describes_the_item_and_its_resource() {
        let item = DidlItem {
            title: Some("Rock & Roll".to_string()),
            creator: Some("The Channel".to_string()),
            artist: Some("The Channel".to_string()),
            album: None,
            original_track_number: None,
            duration: Some(125),
            album_art_uri: Some("https://img.example/a.jpg?w=1&h=2".to_string()),
        };

        let didl = didl_metadata(
            &item,
            "http://server/files/media?type=VIDEO&id=abc",
            "flac",
            None,
            Some(1234),
        );

        assert!(
            didl.contains("<dc:title>Rock &amp; Roll</dc:title>"),
            "{didl}"
        );
        assert!(
            didl.contains("<upnp:artist>The Channel</upnp:artist>"),
            "{didl}"
        );
        // What it doesn't have is left out
        assert!(!didl.contains("upnp:album>"), "{didl}");
        assert!(!didl.contains("originalTrackNumber"), "{didl}");
        assert!(
            didl.contains(
                "<upnp:albumArtURI>https://img.example/a.jpg?w=1&amp;h=2</upnp:albumArtURI>"
            ),
            "{didl}"
        );
        assert!(
            didl.contains(
                r#"<res duration="00:02:05" size="1234" protocolInfo="http-get:*:audio/flac:*">http://server/files/media?type=VIDEO&amp;id=abc</res>"#
            ),
            "{didl}"
        );
        // And it reads back
        let parsed = parse_track_metadata(&didl).unwrap();
        assert_eq!(parsed.items.len(), 1);
    }

    #[test_log::test]
    fn test_parse_track_metadata_complete() {
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:sec="http://www.sec.co.kr/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/">
            <item id="0" parentID="-1" restricted="false">
                <upnp:class>object.item.audioItem.musicTrack</upnp:class>
                <dc:title>Friday</dc:title>
                <dc:creator>Rebecca Black</dc:creator>
                <upnp:artist>Rebecca Black</upnp:artist>
                <upnp:album>Friday</upnp:album>
                <upnp:originalTrackNumber>1</upnp:originalTrackNumber>
                <res duration="00:03:31" protocolInfo="http-get:*:audio/flac:*">http://192.168.1.1:8001/track?trackId=123</res>
            </item>
        </DIDL-Lite>"#;

        let result = parse_track_metadata(xml).expect("Failed to parse metadata");
        assert_eq!(result.items.len(), 1);

        let item = &result.items[0];
        assert_eq!(
            item.upnp_class.as_deref(),
            Some("object.item.audioItem.musicTrack")
        );
        assert_eq!(item.dc_title.as_deref(), Some("Friday"));
        assert_eq!(item.dc_creator.as_deref(), Some("Rebecca Black"));
        assert_eq!(item.upnp_artist.as_deref(), Some("Rebecca Black"));
        assert_eq!(item.upnp_album.as_deref(), Some("Friday"));
        assert_eq!(item.upnp_original_track_number.as_deref(), Some("1"));
        assert_eq!(item.res.duration, Some(211));
        assert_eq!(
            item.res.protocol_info.as_deref(),
            Some("http-get:*:audio/flac:*")
        );
        assert_eq!(item.res.source, "http://192.168.1.1:8001/track?trackId=123");
    }

    #[test_log::test]
    fn test_parse_track_metadata_minimal() {
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/">
            <item id="0" parentID="-1" restricted="false">
                <res>http://example.com/track.mp3</res>
            </item>
        </DIDL-Lite>"#;

        let result = parse_track_metadata(xml).expect("Failed to parse minimal metadata");
        assert_eq!(result.items.len(), 1);

        let item = &result.items[0];
        assert!(item.upnp_class.is_none());
        assert!(item.dc_title.is_none());
        assert!(item.dc_creator.is_none());
        assert!(item.upnp_artist.is_none());
        assert!(item.upnp_album.is_none());
        assert!(item.upnp_original_track_number.is_none());
        assert!(item.res.duration.is_none());
        assert!(item.res.protocol_info.is_none());
        assert_eq!(item.res.source, "http://example.com/track.mp3");
    }

    #[test_log::test]
    fn test_parse_track_metadata_multiple_items() {
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/">
            <item id="0" parentID="-1" restricted="false">
                <dc:title>Track 1</dc:title>
                <res>http://example.com/track1.mp3</res>
            </item>
            <item id="1" parentID="-1" restricted="false">
                <dc:title>Track 2</dc:title>
                <res>http://example.com/track2.mp3</res>
            </item>
        </DIDL-Lite>"#;

        let result = parse_track_metadata(xml).expect("Failed to parse multiple items");
        assert_eq!(result.items.len(), 2);
        assert_eq!(result.items[0].dc_title.as_deref(), Some("Track 1"));
        assert_eq!(result.items[1].dc_title.as_deref(), Some("Track 2"));
    }

    #[test_log::test]
    fn test_parse_track_metadata_missing_res_element() {
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/">
            <item id="0" parentID="-1" restricted="false">
            </item>
        </DIDL-Lite>"#;

        let result = parse_track_metadata(xml);
        assert!(
            result.is_err(),
            "Expected error when res element is missing"
        );
        match result {
            Err(ActionError::MissingProperty(_)) => {}
            _ => panic!("Expected MissingProperty error"),
        }
    }

    #[test_log::test]
    fn test_parse_track_metadata_empty_document() {
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/"></DIDL-Lite>"#;

        let result = parse_track_metadata(xml).expect("Failed to parse empty document");
        assert_eq!(result.items.len(), 0);
    }

    #[test_log::test]
    fn test_parse_track_metadata_with_xml_escaping() {
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/">
            <item id="0" parentID="-1" restricted="false">
                <dc:title>Track &amp; Title</dc:title>
                <res>http://example.com/track?id=1&amp;format=mp3</res>
            </item>
        </DIDL-Lite>"#;

        let result = parse_track_metadata(xml).expect("Failed to parse escaped XML");
        assert_eq!(result.items.len(), 1);
        assert_eq!(result.items[0].dc_title.as_deref(), Some("Track & Title"));
        assert_eq!(
            result.items[0].res.source,
            "http://example.com/track?id=1&format=mp3"
        );
    }

    #[test_log::test]
    fn test_parse_track_metadata_res_element_without_text_content() {
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/">
            <item id="0" parentID="-1" restricted="false">
                <res protocolInfo="http-get:*:audio/mp3:*"></res>
            </item>
        </DIDL-Lite>"#;

        let result = parse_track_metadata(xml);
        assert!(
            result.is_err(),
            "Expected error when res element has no text content"
        );
        match result {
            Err(ActionError::MissingProperty(msg)) => {
                assert!(
                    msg.contains("res"),
                    "Error message should mention res: {msg}"
                );
            }
            _ => panic!("Expected MissingProperty error"),
        }
    }

    #[test_log::test]
    fn test_parse_track_metadata_case_insensitive_tag_names() {
        // UPnP specs don't guarantee case consistency, test that we handle different cases
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/" xmlns:dc="http://purl.org/dc/elements/1.1/">
            <ITEM id="0" parentID="-1" restricted="false">
                <upnp:CLASS>object.item.audioItem.musicTrack</upnp:CLASS>
                <dc:TITLE>Uppercase Tags</dc:TITLE>
                <RES>http://example.com/track.mp3</RES>
            </ITEM>
        </DIDL-Lite>"#;

        let result = parse_track_metadata(xml).expect("Failed to parse uppercase tags");
        assert_eq!(result.items.len(), 1);
        assert_eq!(
            result.items[0].upnp_class.as_deref(),
            Some("object.item.audioItem.musicTrack")
        );
        assert_eq!(result.items[0].dc_title.as_deref(), Some("Uppercase Tags"));
    }

    #[test_log::test]
    fn test_parse_track_metadata_invalid_xml() {
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/">
            <item id="0" parentID="-1" restricted="false">
                <res>http://example.com/track.mp3
            </item>"#; // Missing closing tags

        let result = parse_track_metadata(xml);
        assert!(result.is_err(), "Expected error when XML is invalid");
        assert!(
            matches!(result, Err(ActionError::Roxml(_))),
            "Expected Roxml error variant"
        );
    }

    #[test_log::test]
    fn test_parse_track_metadata_duration_parsing() {
        // Tests various duration formats in metadata res elements
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/">
            <item id="0" parentID="-1" restricted="false">
                <res duration="01:30:45">http://example.com/long_track.mp3</res>
            </item>
        </DIDL-Lite>"#;

        let result = parse_track_metadata(xml).expect("Failed to parse metadata with duration");
        assert_eq!(result.items.len(), 1);
        // 1:30:45 = 1*3600 + 30*60 + 45 = 3600 + 1800 + 45 = 5445 seconds
        assert_eq!(result.items[0].res.duration, Some(5445));
    }

    #[test_log::test]
    fn test_parse_track_metadata_with_special_characters_in_url() {
        // Tests URL with query parameters and special characters (common in streaming APIs)
        let xml = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/">
            <item id="0" parentID="-1" restricted="false">
                <res>http://192.168.1.100:8001/track?trackId=12911&amp;source=LIBRARY&amp;quality=HIGH</res>
            </item>
        </DIDL-Lite>"#;

        let result = parse_track_metadata(xml).expect("Failed to parse metadata with special URL");
        assert_eq!(result.items.len(), 1);
        assert_eq!(
            result.items[0].res.source,
            "http://192.168.1.100:8001/track?trackId=12911&source=LIBRARY&quality=HIGH"
        );
    }

    #[test_log::test]
    fn test_str_to_duration_boundary_values() {
        // Test boundary between time units
        assert_eq!(str_to_duration("00:00:59"), Some(59));
        assert_eq!(str_to_duration("00:59:59"), Some(3599));
        assert_eq!(str_to_duration("23:59:59"), Some(86399));
        // Test with leading zeros
        assert_eq!(str_to_duration("00:00:09"), Some(9));
        assert_eq!(str_to_duration("00:09:00"), Some(540));
        assert_eq!(str_to_duration("09:00:00"), Some(32400));
    }

    #[test_log::test]
    fn test_duration_to_string_boundary_values() {
        // Test boundary between time units
        assert_eq!(duration_to_string(59), "00:00:59");
        assert_eq!(duration_to_string(3599), "00:59:59");
        assert_eq!(duration_to_string(86399), "23:59:59");
        // Test large values beyond 24 hours
        assert_eq!(duration_to_string(90000), "25:00:00");
        assert_eq!(duration_to_string(360_000), "100:00:00");
    }

    mod cache_tests {
        use super::*;

        #[test_log::test]
        fn test_cache_device_not_found_by_udn() {
            let result = cache::get_device("uuid:nonexistent-device");
            assert!(result.is_err());
            match result {
                Err(ScanError::DeviceUdnNotFound { device_udn }) => {
                    assert_eq!(device_udn, "uuid:nonexistent-device");
                }
                _ => panic!("Expected DeviceUdnNotFound error"),
            }
        }

        #[test_log::test]
        fn test_cache_device_not_found_by_url() {
            let result = cache::get_device_from_url("http://192.168.1.100:1234/device");
            assert!(result.is_err());
            match result {
                Err(ScanError::DeviceUrlNotFound { device_url }) => {
                    assert_eq!(device_url, "http://192.168.1.100:1234/device");
                }
                _ => panic!("Expected DeviceUrlNotFound error"),
            }
        }

        #[test_log::test]
        fn test_cache_service_not_found() {
            let result = cache::get_service(
                "uuid:nonexistent-device",
                "urn:upnp-org:serviceId:AVTransport",
            );
            assert!(result.is_err());
            match result {
                Err(ScanError::DeviceUdnNotFound { device_udn }) => {
                    assert_eq!(device_udn, "uuid:nonexistent-device");
                }
                _ => panic!("Expected DeviceUdnNotFound error"),
            }
        }

        #[test_log::test]
        fn test_public_get_device_not_found() {
            let result = get_device("uuid:nonexistent");
            assert!(result.is_err());
        }

        #[test_log::test]
        fn test_public_get_service_not_found() {
            let result = get_service("uuid:nonexistent", "urn:upnp-org:serviceId:AVTransport");
            assert!(result.is_err());
        }

        #[test_log::test]
        fn test_public_get_device_and_service_not_found() {
            let result =
                get_device_and_service("uuid:nonexistent", "urn:upnp-org:serviceId:AVTransport");
            assert!(result.is_err());
        }

        #[test_log::test]
        fn test_public_get_device_from_url_not_found() {
            let result = get_device_from_url("http://192.168.1.100:1234/device");
            assert!(result.is_err());
        }

        #[test_log::test]
        fn test_public_get_device_and_service_from_url_not_found() {
            let result = get_device_and_service_from_url(
                "http://192.168.1.100:1234/device",
                "urn:upnp-org:serviceId:AVTransport",
            );
            assert!(result.is_err());
        }
    }

    mod upnp_device_scanner_tests {
        use super::*;

        fn scanner_with_a_device() -> UpnpDeviceScanner {
            UpnpDeviceScanner {
                scanned_at: None,
                devices: vec![UpnpDevice {
                    name: "Test Device".to_string(),
                    udn: "uuid:test-123".to_string(),
                    volume: None,
                    services: vec![],
                }],
            }
        }

        #[test_log::test(switchy_async::test)]
        async fn test_scanner_returns_early_when_devices_already_found() {
            let mut scanner = scanner_with_a_device();
            scanner.scan().await.unwrap();
            assert_eq!(scanner.devices.len(), 1);
            assert_eq!(scanner.devices[0].udn, "uuid:test-123");
            assert!(scanner.scanned_at.is_none());
        }

        #[test_log::test(switchy_async::test)]
        async fn test_scanner_rescans_and_keeps_devices_that_do_not_answer() {
            // The simulator finds none
            let mut scanner = scanner_with_a_device();
            scanner.rescan().await.unwrap();
            assert_eq!(scanner.devices.len(), 1);
            let scanned_at = scanner.scanned_at;
            assert!(scanned_at.is_some());

            // Not again right after it
            scanner.rescan().await.unwrap();
            assert_eq!(scanner.scanned_at, scanned_at);
        }

        #[test_log::test(switchy_async::test)]
        async fn test_scanner_scan_completes_with_empty_device_list() {
            // Tests the scan path when no devices are found (simulator returns empty stream)
            let mut scanner = UpnpDeviceScanner::new();
            assert!(scanner.devices.is_empty());
            scanner.scan().await.unwrap();
            assert!(scanner.scanned_at.is_some());
            assert!(scanner.devices.is_empty());
        }
    }
}
