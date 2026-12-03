//! Audio outputs for `MoosicBox`: the devices audio can play to.
//!
//! [`device`] finds output devices and opens pipeline sinks playing to them (CPAL with the
//! `cpal` feature). [`scan_outputs`] records what is available so the server and app can
//! list outputs ([`outputs`], [`default_output`]) and open one by id ([`device`]).
//!
//! # Example
//!
//! ```rust,no_run
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use moosicbox_audio_output::{default_output, open_device, scan_outputs};
//!
//! scan_outputs().await?;
//! if let Some(output) = default_output().await {
//!     println!("default output: {} ({})", output.name, output.id);
//!     // A pipeline sink playing to it.
//!     let _sink = open_device(&output.id).await.map(|device| device.open());
//! }
//! # Ok(())
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod device;

#[cfg(feature = "api")]
/// HTTP API endpoints for listing audio outputs.
pub mod api;

use std::sync::{
    LazyLock,
    atomic::{AtomicBool, Ordering},
};

use switchy_async::sync::Mutex;
use thiserror::Error;

pub use device::{Device, DeviceInfo};
pub use moosicbox_audio_pipeline::models::{ChannelLayout, SampleFormat, StreamSpec};

/// An output audio can play to, as listed to users.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioOutputInfo {
    /// A stable identifier (`cpal:<device name>` for local devices, `upnp:<udn>` for
    /// renderers).
    pub id: String,
    /// The output's name.
    pub name: String,
    /// The format the output prefers.
    pub spec: StreamSpec,
}

impl From<&DeviceInfo> for AudioOutputInfo {
    fn from(info: &DeviceInfo) -> Self {
        Self {
            id: info.id.clone(),
            name: info.name.clone(),
            spec: info.default_spec,
        }
    }
}

#[derive(Default)]
struct Scanned {
    devices: Vec<Device>,
    default: Option<String>,
}

static SCANNED: LazyLock<Mutex<Scanned>> = LazyLock::new(|| Mutex::new(Scanned::default()));

/// Whether scans keep every output a backend lists, including aliases.
static SHOW_ALL_OUTPUTS: AtomicBool = AtomicBool::new(false);

/// Sets whether [`scan_outputs`] keeps every output the audio backends list,
/// including ALSA's plugin aliases and null sink, instead of the outputs
/// people play to. Takes effect on the next scan.
pub fn set_show_all_outputs(show_all: bool) {
    SHOW_ALL_OUTPUTS.store(show_all, Ordering::SeqCst);
}

/// Whether [`scan_outputs`] keeps every output; see [`set_show_all_outputs`].
#[must_use]
pub fn show_all_outputs() -> bool {
    SHOW_ALL_OUTPUTS.load(Ordering::SeqCst)
}

/// Descriptions of ALSA's plugin devices and null sink: routes through or
/// around the same hardware, not separate outputs to choose between.
const ALIAS_DESCRIPTIONS: &[&str] = &[
    "discard all samples",
    "direct sample mixing device",
    "direct sample snooping device",
    "direct hardware device without any conversions",
    "hardware device with all software conversions",
    "front output",
    "surround output",
    "iec958 (s/pdif) digital audio output",
    "rate converter plugin",
    "plugin for channel upmix",
    "plugin for channel downmix",
    "plugin using speex dsp",
    "plugin using samplerate library",
    "plugin using libavcodec",
];

/// Whether an output named `name` is one people play to, rather than an
/// alias of another output.
#[must_use]
pub fn is_everyday_output(name: &str) -> bool {
    let name = name.to_lowercase();
    !ALIAS_DESCRIPTIONS
        .iter()
        .any(|alias| name.starts_with(alias))
}

/// The devices to keep from a scan: the default first, then the rest,
/// without aliases unless `show_all`, and without repeats.
#[cfg_attr(not(feature = "cpal"), allow(dead_code))]
fn curate(devices: Vec<Device>, default: Option<Device>, show_all: bool) -> Vec<Device> {
    let mut curated: Vec<Device> = Vec::with_capacity(devices.len() + 1);
    for device in default.into_iter().chain(devices) {
        let keep = show_all || is_everyday_output(&device.info.name);
        if keep && !curated.iter().any(|kept| kept.info.id == device.info.id) {
            curated.push(device);
        }
    }
    curated
}

/// Errors scanning for outputs.
#[derive(Debug, Error)]
pub enum AudioOutputScannerError {
    /// The blocking scan task failed.
    #[error(transparent)]
    Join(#[from] switchy_async::task::JoinError),
}

/// Scans for output devices, replacing what an earlier scan found.
///
/// # Errors
///
/// * [`AudioOutputScannerError::Join`] if the blocking scan task fails
pub async fn scan_outputs() -> Result<(), AudioOutputScannerError> {
    let scanned = switchy_async::runtime::Handle::current()
        .spawn_blocking_with_name("audio_output: scan devices", || {
            let start = switchy_time::now();
            // The default may not be among the listed devices (on PipeWire
            // it's a separate "Default Audio Device"), so it's added first
            #[cfg(feature = "cpal")]
            let (devices, default) = {
                let default = device::default_device();
                let id = default.as_ref().map(|device| device.info.id.clone());
                (
                    curate(device::scan_devices(), default, show_all_outputs()),
                    id,
                )
            };
            // No device backend in this build.
            #[cfg(not(feature = "cpal"))]
            let (devices, default) = (Vec::<Device>::new(), None);
            for device in &devices {
                log::debug!("output device: {} ({})", device.info.name, device.info.id);
            }
            log::debug!(
                "took {}ms to scan outputs",
                switchy_time::now()
                    .duration_since(start)
                    .map_or(0, |elapsed| elapsed.as_millis())
            );
            Scanned { devices, default }
        })
        .await?;
    *SCANNED.lock().await = scanned;
    Ok(())
}

/// The outputs the last [`scan_outputs`] found.
pub async fn outputs() -> Vec<AudioOutputInfo> {
    SCANNED
        .lock()
        .await
        .devices
        .iter()
        .map(|device| AudioOutputInfo::from(&device.info))
        .collect()
}

/// The system's default output, if the last [`scan_outputs`] found one (else the first
/// output found).
pub async fn default_output() -> Option<AudioOutputInfo> {
    let scanned = SCANNED.lock().await;
    scanned
        .default
        .as_ref()
        .and_then(|id| scanned.devices.iter().find(|device| device.info.id == *id))
        .or_else(|| scanned.devices.first())
        .map(|device| AudioOutputInfo::from(&device.info))
}

/// The device with output `id`, to open a sink playing to it.
pub async fn open_device(id: &str) -> Option<Device> {
    SCANNED
        .lock()
        .await
        .devices
        .iter()
        .find(|device| device.info.id == id)
        .cloned()
}

#[cfg(test)]
mod curate_tests {
    use std::sync::Arc;

    use moosicbox_audio_pipeline::models::{ChannelLayout, SampleFormat, StreamSpec};

    use super::{Device, DeviceInfo, curate, is_everyday_output};

    fn device(name: &str) -> Device {
        let spec = StreamSpec::new(48_000, ChannelLayout::from_count(2), SampleFormat::F32);
        Device::new(
            DeviceInfo {
                id: format!("cpal:{name}"),
                name: name.into(),
                supported: vec![spec],
                default_spec: spec,
            },
            Arc::new(|_| {
                Err(moosicbox_audio_pipeline::PipelineError::new(
                    moosicbox_audio_pipeline::ErrorKind::Device,
                    "test device",
                ))
            }),
        )
    }

    fn names(devices: &[Device]) -> Vec<&str> {
        devices
            .iter()
            .map(|device| device.info.name.as_str())
            .collect()
    }

    #[test]
    fn aliases_are_not_everyday_outputs() {
        assert!(!is_everyday_output(
            "Discard all samples (playback) or generate zero samples (capture)"
        ));
        assert!(!is_everyday_output("Direct sample mixing device"));
        assert!(!is_everyday_output("IEC958 (S/PDIF) Digital Audio Output"));
        assert!(is_everyday_output("PipeWire Sound Server"));
        assert!(is_everyday_output("MacBook Pro Speakers"));
    }

    #[test]
    fn the_default_comes_first_and_aliases_are_hidden_unless_asked() {
        let scanned = || {
            vec![
                device("Discard all samples (playback) or generate zero samples (capture)"),
                device("PipeWire Sound Server"),
                device("Default Audio Device"),
            ]
        };

        let curated = curate(scanned(), Some(device("Default Audio Device")), false);
        assert_eq!(
            names(&curated),
            ["Default Audio Device", "PipeWire Sound Server"]
        );

        let everything = curate(scanned(), Some(device("Default Audio Device")), true);
        assert_eq!(everything.len(), 3, "show all keeps aliases, once each");
        assert_eq!(everything[0].info.name, "Default Audio Device");
    }
}
