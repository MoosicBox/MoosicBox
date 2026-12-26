//! The requests to a renderer: each ends in time, and says what went wrong.

use std::{
    future::Future,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use moosicbox_player::PlayerError;
use rupnp::{Device, Service, http::Uri};
use switchy_async::time::{Instant, sleep, timeout};
use switchy_upnp::{
    ActionError, DidlItem, TransportInfo, TransportState, VolumeRange, find_service,
    get_connection_instances, get_current_uri, get_current_volume, get_position_info,
    get_transport_info, get_volume_range, pause, play, seek, set_av_transport_uri, set_play_mode,
    set_volume, stop,
};

use crate::{follow::Observation, volume::KnownVolume};

/// How often a renderer may refuse to pause while it plays. (Some do until they have loaded
/// enough.)
const PAUSE_ATTEMPTS: u32 = 3;

/// How long things may take.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Between two looks at what the renderer does.
    pub poll: Duration,
    /// Between two looks while waiting for it to do something.
    pub settle: Duration,
    /// For the answer to a request.
    pub answer: Duration,
    /// For a change of its state.
    pub transition: Duration,
    /// For a track to begin, and for the answers to loading and playing it: some fetch the
    /// start of it first.
    pub start: Duration,
    /// Without getting anywhere, while it loads or is in a state that isn't known.
    pub stuck: Duration,
    /// At the end of a track, playing or paused, until that's taken to be over: some never
    /// stop by themselves.
    pub stall: Duration,
    /// Without an answer until it's taken to be gone.
    pub lost: Duration,
    /// Paused for this long, it's looked at less often.
    pub rest: Duration,
    /// Between two looks then.
    pub resting_poll: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: Duration::from_secs(1),
            settle: Duration::from_millis(250),
            answer: Duration::from_secs(5),
            transition: Duration::from_secs(10),
            start: Duration::from_secs(15),
            stuck: Duration::from_secs(60),
            stall: Duration::from_secs(5),
            lost: Duration::from_secs(30),
            rest: Duration::from_secs(60),
            resting_poll: Duration::from_secs(10),
        }
    }
}

/// Why a renderer didn't do something. The text names the renderer.
#[derive(Debug, Clone)]
pub enum DeviceError {
    /// It said no.
    Refused(String),
    /// The request didn't get through.
    Unreachable(String),
    /// It didn't answer, or didn't do what it said it would.
    NoAnswer(String),
}

impl DeviceError {
    /// The error of starting a track, which is worth trying again unless that took long
    /// already.
    pub fn starting(self) -> PlayerError {
        match self {
            Self::Refused(message) | Self::Unreachable(message) => PlayerError::Playback(message),
            Self::NoAnswer(message) => PlayerError::Renderer(message),
        }
    }
}

impl std::fmt::Display for DeviceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(message) | Self::Unreachable(message) | Self::NoAnswer(message) => {
                f.write_str(message)
            }
        }
    }
}

impl From<DeviceError> for PlayerError {
    fn from(error: DeviceError) -> Self {
        Self::Renderer(error.to_string())
    }
}

/// The instances of the renderer's services that play for us.
#[derive(Debug, Clone, Copy, Default)]
struct Instances {
    av_transport: u32,
    rendering_control: u32,
}

/// A track for a renderer to load.
#[derive(Debug)]
pub struct Handover {
    pub transport_uri: String,
    pub mime_type: String,
    pub features: String,
    pub didl: DidlItem,
    pub size: Option<u64>,
}

/// A renderer at its address, and the services of it that are used.
#[derive(Debug)]
struct Services {
    device: Device,
    av_transport: Service,
    rendering_control: Option<Service>,
    connection_manager: Option<Service>,
}

impl Services {
    fn new(device: Device, av_transport: Service) -> Arc<Self> {
        Arc::new(Self {
            rendering_control: find_service(&device, "RenderingControl").cloned(),
            connection_manager: find_service(&device, "ConnectionManager").cloned(),
            device,
            av_transport,
        })
    }

    fn url(&self) -> &Uri {
        self.device.url()
    }
}

/// The volumes a renderer takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Volumes {
    Range(VolumeRange),
    /// It describes itself without telling them.
    Untold,
}

/// The volume a renderer is at.
#[derive(Debug, Clone, Copy)]
pub struct Loudness {
    volume: u16,
    range: VolumeRange,
}

impl Loudness {
    /// From 0.0 to 1.0.
    pub fn level(self) -> f64 {
        self.range.level(self.volume)
    }

    /// Whether `level` is this volume, as close as the renderer can get to it.
    pub fn is_at(self, level: f64) -> bool {
        self.range.volume(level) == self.volume
    }
}

/// A renderer. Its clones are the same one.
#[derive(Debug, Clone)]
pub struct Renderer {
    services: Arc<Mutex<Arc<Services>>>,
    pub timing: Timing,
    instances: Arc<Mutex<Option<Instances>>>,
    /// The volumes it takes, once it was asked.
    volumes: Arc<Mutex<Option<Volumes>>>,
    volume: Arc<Mutex<KnownVolume>>,
    /// Whether it doesn't know how to be set to play a track once.
    has_no_play_mode: Arc<AtomicBool>,
}

impl Renderer {
    pub fn new(device: Device, av_transport: Service) -> Self {
        Self {
            services: Arc::new(Mutex::new(Services::new(device, av_transport))),
            timing: Timing::default(),
            instances: Arc::default(),
            volumes: Arc::default(),
            volume: Arc::default(),
            has_no_play_mode: Arc::default(),
        }
    }

    fn services(&self) -> Arc<Services> {
        lock(&self.services).clone()
    }

    pub fn device(&self) -> Device {
        self.services().device.clone()
    }

    /// The renderer is at the address of `device` now. Returns whether that's another one.
    pub fn move_to(&self, device: Device) -> bool {
        if *self.services().url() == *device.url() {
            return false;
        }
        let Some(av_transport) = find_service(&device, "AVTransport").cloned() else {
            return false;
        };
        log::info!("{} moved to {}", device.friendly_name(), device.url());
        *lock(&self.services) = Services::new(device, av_transport);
        *lock(&self.volumes) = None;
        self.forget_instances();
        true
    }

    /// The error that this renderer `complaint`, such as "stopped answering".
    pub fn complaint(&self, complaint: &str) -> String {
        format!("{} {complaint}", self.services().device.friendly_name())
    }

    /// Waits for the answer to a request to do `what`.
    async fn ask<T: Send>(
        &self,
        what: &str,
        request: impl Future<Output = Result<T, ActionError>> + Send,
    ) -> Result<T, DeviceError> {
        self.ask_for(self.timing.answer, what, request).await
    }

    /// Waits up to `within` for the answer to a request to do `what`.
    async fn ask_for<T: Send>(
        &self,
        within: Duration,
        what: &str,
        request: impl Future<Output = Result<T, ActionError>> + Send,
    ) -> Result<T, DeviceError> {
        let services = self.services();
        let name = services.device.friendly_name();
        let error = match timeout(within, request).await {
            Ok(Ok(answer)) => return Ok(answer),
            Ok(Err(error)) => match error {
                ActionError::Rupnp(
                    rupnp::Error::NetworkError(_)
                    | rupnp::Error::NetworkClientError(_)
                    | rupnp::Error::IO(_),
                ) => DeviceError::Unreachable(format!("Couldn't reach {name} to {what}: {error}")),
                error => DeviceError::Refused(format!("{name} refused to {what}: {error}")),
            },
            Err(_) => DeviceError::NoAnswer(format!("{name} didn't answer the request to {what}")),
        };
        log::warn!("{error}");
        Err(error)
    }

    /// Which instances of its services play for us: those of its connection, or else 0.
    ///
    /// It's asked once for each track, also when it doesn't answer: else every request
    /// after it would wait for that again.
    async fn instances(&self) -> Instances {
        let services = self.services();
        let Some(connection_manager) = &services.connection_manager else {
            return Instances::default();
        };
        let known = *lock(&self.instances);
        if let Some(instances) = known {
            return instances;
        }
        let answer = self
            .ask(
                "tell its connection",
                get_connection_instances(connection_manager, services.url()),
            )
            .await;
        let connection = answer.unwrap_or_default();
        let instances = Instances {
            av_transport: connection.av_transport.unwrap_or_default(),
            rendering_control: connection.rendering_control.unwrap_or_default(),
        };
        log::debug!("instances: {instances:?}");
        *lock(&self.instances) = Some(instances);
        instances
    }

    /// Has the instances asked for again: another connection can have others.
    pub fn forget_instances(&self) {
        *lock(&self.instances) = None;
    }

    async fn transport_info(&self) -> Result<TransportInfo, DeviceError> {
        let services = self.services();
        let instance = self.instances().await.av_transport;
        self.ask(
            "tell what it does",
            get_transport_info(&services.av_transport, services.url(), instance),
        )
        .await
    }

    pub async fn state(&self) -> Result<Option<TransportState>, DeviceError> {
        Ok(self.transport_info().await?.state())
    }

    /// The URI it's set to play, if any.
    pub async fn current_uri(&self) -> Result<Option<String>, DeviceError> {
        let services = self.services();
        let instance = self.instances().await.av_transport;
        self.ask(
            "tell what it plays",
            get_current_uri(&services.av_transport, services.url(), instance),
        )
        .await
    }

    /// Looks at what it does.
    pub async fn observe(&self) -> Result<Observation, DeviceError> {
        let transport = self.transport_info().await?;
        let mut observation = Observation {
            state: transport.state(),
            failed: transport.is_error(),
            ..Observation::default()
        };
        if observation.state.is_some_and(TransportState::is_stopped) {
            return Ok(observation);
        }
        let services = self.services();
        let instance = self.instances().await.av_transport;
        // One that can't tell its position still plays
        if let Ok(position) = self
            .ask(
                "tell its position",
                get_position_info(&services.av_transport, services.url(), instance),
            )
            .await
        {
            observation.position = position.position().map(f64::from);
            observation.duration = position.track_duration.map(f64::from);
            observation.uri = position.track_uri;
        }
        Ok(observation)
    }
}

/// Locks `mutex`, also when somebody panicked while they held it.
pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Renderer {
    /// Waits up to `within` for a state that is `reached`. Returns whether it came.
    async fn settle(
        &self,
        within: Duration,
        reached: impl Fn(TransportState) -> bool + Send + Sync,
    ) -> Result<bool, DeviceError> {
        let since = Instant::now();
        loop {
            if self.state().await?.is_some_and(&reached) {
                return Ok(true);
            }
            if since.elapsed() >= within {
                return Ok(false);
            }
            sleep(self.timing.settle).await;
        }
    }

    /// Has it load a track. It must not be playing.
    pub async fn load(&self, track: &Handover) -> Result<(), DeviceError> {
        let services = self.services();
        let instance = self.instances().await.av_transport;
        self.ask_for(
            self.timing.start,
            "load the track",
            set_av_transport_uri(
                &services.av_transport,
                services.url(),
                instance,
                &track.transport_uri,
                &track.mime_type,
                Some(track.features.as_str()),
                &track.didl,
                track.size,
            ),
        )
        .await
        .map(drop)
    }

    /// Has it play a track once, whatever somebody else set. Some can't be told to.
    pub async fn play_once(&self) {
        if self.has_no_play_mode.load(Ordering::SeqCst) {
            return;
        }
        let services = self.services();
        let instance = self.instances().await.av_transport;
        let answer = self
            .ask(
                "play the track only once",
                set_play_mode(&services.av_transport, services.url(), instance, "NORMAL"),
            )
            .await;
        if matches!(
            answer,
            Err(DeviceError::Refused(_) | DeviceError::NoAnswer(_))
        ) {
            self.has_no_play_mode.store(true, Ordering::SeqCst);
        }
    }

    pub async fn play(&self) -> Result<(), DeviceError> {
        let services = self.services();
        let instance = self.instances().await.av_transport;
        self.ask_for(
            self.timing.start,
            "play",
            play(&services.av_transport, services.url(), instance, 1.0),
        )
        .await
        .map(drop)
    }

    /// Has it go on after a pause, and waits until it does.
    pub async fn resume(&self) -> Result<(), DeviceError> {
        let goes_on = |state| {
            matches!(
                state,
                TransportState::Playing | TransportState::Transitioning
            )
        };
        if self.state().await?.is_some_and(goes_on) {
            return Ok(());
        }
        match self.play().await {
            // It may do it all the same
            Ok(()) | Err(DeviceError::NoAnswer(_)) => {}
            Err(error) => return Err(error),
        }
        if self.settle(self.timing.transition, goes_on).await? {
            Ok(())
        } else {
            Err(DeviceError::NoAnswer(self.complaint("didn't go on")))
        }
    }

    /// Stops it, and waits until it is.
    pub async fn stop(&self) -> Result<(), DeviceError> {
        let services = self.services();
        let instance = self.instances().await.av_transport;
        let answer = self
            .ask(
                "stop",
                stop(&services.av_transport, services.url(), instance),
            )
            .await;
        if let Err(error) = answer {
            // Some refuse to when they are already
            return match self.state().await {
                Ok(Some(state)) if state.is_stopped() => Ok(()),
                _ => Err(error),
            };
        }
        if self
            .settle(self.timing.transition, TransportState::is_stopped)
            .await?
        {
            Ok(())
        } else {
            Err(DeviceError::NoAnswer(self.complaint("didn't stop")))
        }
    }

    /// Pauses it, and waits until it is. It's waited for while it still loads (`starting`
    /// says that it was only just told to play).
    pub async fn pause(&self, starting: bool) -> Result<(), DeviceError> {
        let since = Instant::now();
        let mut accepted = false;
        let mut refusals = 0;
        loop {
            match self.state().await? {
                Some(TransportState::PausedPlayback) => return Ok(()),
                // Nothing plays, which is as good
                Some(state) if state.is_stopped() && (accepted || !starting) => return Ok(()),
                // It doesn't tell in a way that is known here
                None if accepted => return Ok(()),
                Some(TransportState::Playing) | None if !accepted => {
                    let services = self.services();
                    let instance = self.instances().await.av_transport;
                    let answer = self
                        .ask(
                            "pause",
                            pause(&services.av_transport, services.url(), instance),
                        )
                        .await;
                    match answer {
                        Ok(_) => accepted = true,
                        Err(DeviceError::Refused(_)) if refusals + 1 < PAUSE_ATTEMPTS => {
                            refusals += 1;
                        }
                        Err(error) => return Err(error),
                    }
                }
                _ => {}
            }
            if since.elapsed() >= self.timing.transition {
                return Err(DeviceError::NoAnswer(self.complaint("didn't pause")));
            }
            sleep(self.timing.settle).await;
        }
    }

    /// Moves it to `position` seconds in the track.
    pub async fn seek(&self, position: f64) -> Result<(), DeviceError> {
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let target = position as u32;
        let services = self.services();
        let instance = self.instances().await.av_transport;
        let request = |unit| {
            self.ask(
                "seek",
                seek(
                    &services.av_transport,
                    services.url(),
                    instance,
                    unit,
                    target,
                ),
            )
        };
        match request("REL_TIME").await {
            // Some only know the other one
            Err(DeviceError::Refused(_)) => request("ABS_TIME").await.map(drop),
            answer => answer.map(drop),
        }
    }

    /// Whether it has a volume that can be told from what is known about it.
    pub fn has_volume(&self) -> bool {
        self.services().rendering_control.is_some() && *lock(&self.volumes) != Some(Volumes::Untold)
    }

    /// The volumes `rendering_control` of it takes, if it tells them. Never guessed: a low
    /// volume of one range can be the loudest of another.
    async fn volume_range(
        &self,
        services: &Services,
        rendering_control: &Service,
    ) -> Result<Volumes, DeviceError> {
        let known = *lock(&self.volumes);
        if let Some(volumes) = known {
            return Ok(volumes);
        }
        let volumes = self
            .ask(
                "describe its volume",
                get_volume_range(rendering_control, services.url()),
            )
            .await?
            .map_or(Volumes::Untold, Volumes::Range);
        *lock(&self.volumes) = Some(volumes);
        Ok(volumes)
    }

    /// Reads the volume it's at. Returns `None` if it doesn't tell that, or how loud it can
    /// get, or if it still tells the one it had before it was told another.
    pub async fn volume(&self) -> Result<Option<Loudness>, DeviceError> {
        let services = self.services();
        let Some(rendering_control) = &services.rendering_control else {
            return Ok(None);
        };
        let Volumes::Range(range) = self.volume_range(&services, rendering_control).await? else {
            return Ok(None);
        };
        let instance = self.instances().await.rendering_control;
        let volume = self
            .ask(
                "tell its volume",
                get_current_volume(rendering_control, services.url(), instance, "Master"),
            )
            .await?;
        Ok(volume
            .filter(|volume| lock(&self.volume).heard(*volume))
            .map(|volume| Loudness { volume, range }))
    }

    /// Sets its volume to `level`, from 0.0 to 1.0.
    pub async fn set_volume(&self, level: f64) -> Result<(), DeviceError> {
        let services = self.services();
        let Some(rendering_control) = &services.rendering_control else {
            return Err(DeviceError::Refused(
                self.complaint("has no volume control"),
            ));
        };
        let volume = match self.volume_range(&services, rendering_control).await? {
            Volumes::Range(range) => range.volume(level),
            // Not even silence, as there'd be no way back from here
            Volumes::Untold => {
                return Err(DeviceError::Refused(self.complaint(
                    "doesn't tell how loud it can get, so its volume can only be changed on it",
                )));
            }
        };
        if lock(&self.volume).is_just_told(volume) {
            return Ok(());
        }
        let instance = self.instances().await.rendering_control;
        self.ask(
            "change its volume",
            set_volume(
                rendering_control,
                services.url(),
                instance,
                "Master",
                volume,
            ),
        )
        .await?;
        lock(&self.volume).told(volume);
        Ok(())
    }
}
