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

use std::sync::LazyLock;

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
            #[cfg(feature = "cpal")]
            let (devices, default) = (
                device::scan_devices(),
                device::default_device().map(|device| device.info.id),
            );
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
