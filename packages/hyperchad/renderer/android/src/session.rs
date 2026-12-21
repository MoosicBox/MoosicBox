//! One app window: the native host, its route worker and its wake pipe.

use std::sync::Arc;

use hyperchad_renderer::Content;
use hyperchad_renderer_native::document::ViewOrigin;
use hyperchad_renderer_native::host::{HostEffect, NativeHost};
use hyperchad_renderer_native::runtime::{DocumentCommand, DocumentHandle};
use hyperchad_renderer_native_protocol::codec;
use hyperchad_router::live::{LiveMessage, LiveSource};
use hyperchad_router::{Origin, RequestInfo, RouteRequest, Router};
use hyperchad_transformer::layout::calc::{Calculator, CalculatorDefaults};

use crate::text::AndroidFontMetrics;
use crate::wake::WakePipe;

/// The browser's text and heading defaults, in density-independent pixels.
pub const ANDROID_CALCULATOR_DEFAULTS: CalculatorDefaults = CalculatorDefaults {
    font_size: 16.0,
    font_margin_top: 0.0,
    font_margin_bottom: 0.0,
    h1_font_size: 32.0,
    h1_font_margin_top: 21.44,
    h1_font_margin_bottom: 21.44,
    h2_font_size: 24.0,
    h2_font_margin_top: 19.92,
    h2_font_margin_bottom: 19.92,
    h3_font_size: 18.72,
    h3_font_margin_top: 18.72,
    h3_font_margin_bottom: 18.72,
    h4_font_size: 16.0,
    h4_font_margin_top: 21.28,
    h4_font_margin_bottom: 21.28,
    h5_font_size: 13.28,
    h5_font_margin_top: 22.1776,
    h5_font_margin_bottom: 22.1776,
    h6_font_size: 10.72,
    h6_font_margin_top: 24.9776,
    h6_font_margin_bottom: 24.9776,
    plain_headings: false,
    plain_lists: false,
};

/// Where an app's routes are answered.
pub enum AppRoutes {
    /// In this process: the app is bundled, with no network or server. Pages the
    /// router pushes (`navigate_send`) are shown too.
    Bundled(Router),
    /// By a server: the app is a thin client of `origin` (for example a
    /// `hyperchad_router::remote::RemoteOrigin`).
    Remote(Arc<dyn Origin>),
}

/// What an app gives the Android host.
pub struct AppConfig {
    /// The app's routes.
    pub routes: AppRoutes,
    /// The first page to show.
    pub initial_route: String,
    /// The window background.
    pub background: Option<hyperchad_color::Color>,
    /// Where live updates for the page's shared-state channels come from, such as
    /// the remote origin's server.
    pub live: Option<Arc<dyn LiveSource>>,
    /// The app's breakpoints, for a bundled app (a remote origin's server sends
    /// its own).
    pub responsive_triggers:
        std::collections::BTreeMap<String, hyperchad_transformer::ResponsiveTrigger>,
}

/// Where the toolkit sends input, from any thread, without waiting for a frame
/// in progress: the next frame applies it.
#[derive(Clone)]
pub struct InputQueue {
    sender: flume::Sender<hyperchad_renderer_native_protocol::Input>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl InputQueue {
    /// Queues an encoded input and wakes the toolkit for a frame.
    ///
    /// # Errors
    ///
    /// * If `bytes` is not a valid input message
    pub fn push(&self, bytes: &[u8]) -> Result<(), codec::DecodeError> {
        // The session owns the receiver for as long as anyone holds a queue.
        let _ = self.sender.send(codec::decode_input(bytes)?);
        (self.wake)();
        Ok(())
    }
}

/// One app window driven by a toolkit.
pub struct Session {
    host: NativeHost<Calculator<AndroidFontMetrics>>,
    wake: WakePipe,
    inputs: (
        flume::Sender<hyperchad_renderer_native_protocol::Input>,
        flume::Receiver<hyperchad_renderer_native_protocol::Input>,
    ),
    /// Live messages waiting for the next frame.
    live: Arc<std::sync::Mutex<Vec<LiveMessage>>>,
    /// Tells the live source which channels the page follows.
    channels: Option<flume::Sender<std::collections::BTreeSet<String>>>,
    followed: std::collections::BTreeSet<String>,
    /// Where routes are answered, for the breakpoints it learns.
    origin: Arc<dyn Origin>,
    triggers: std::collections::BTreeMap<String, hyperchad_transformer::ResponsiveTrigger>,
    /// Whether the toolkit was last told the app can go back.
    can_go_back: Option<bool>,
    // Runs the route worker, the first navigation and pushed pages.
    _runtime: switchy_async::runtime::Runtime,
}

fn submit_view(handle: &DocumentHandle, content: Content) {
    if let Content::View(view) = content
        && let Err(error) = handle.submit(DocumentCommand::Apply {
            view: *view,
            origin: ViewOrigin::Navigation,
        })
    {
        log::error!("hyperchad android: dropped a page: {error}");
    }
}

impl Session {
    /// Starts `app`, measuring text with `metrics`.
    ///
    /// # Errors
    ///
    /// * If the wake pipe, route coordinator or async runtime cannot be created
    pub fn new(app: AppConfig, metrics: AndroidFontMetrics) -> Result<Self, String> {
        let wake = WakePipe::new().map_err(|error| format!("wake pipe: {error}"))?;
        let (mut host, worker) = NativeHost::new(
            // Android's scrollbars overlay the content, so they reserve no gutter.
            Calculator::new(metrics, ANDROID_CALCULATOR_DEFAULTS).with_scrollbar_size(0.0),
            app.initial_route.clone(),
            wake.waker(),
        )
        .map_err(|error| format!("route coordinator: {error}"))?;
        host.set_background(app.background);
        for (name, trigger) in app.responsive_triggers.clone() {
            host.add_responsive_trigger(name, trigger);
        }
        let (origin, pushed): (Arc<dyn Origin>, Option<Router>) = match app.routes {
            AppRoutes::Bundled(router) => {
                host.set_navigation_clock(router.navigation_clock().clone());
                (Arc::new(router.clone()), Some(router))
            }
            AppRoutes::Remote(origin) => (origin, None),
        };
        // Its own worker threads run the tasks: the toolkit's thread never blocks on it.
        let runtime = switchy_async::runtime::Builder::new()
            .flavor(switchy_async::RuntimeFlavor::MultiThread)
            .worker_threads(2)
            .build()
            .map_err(|error| format!("async runtime: {error}"))?;
        let routes = origin.clone();
        runtime.spawn(worker.run(origin.clone()));
        // The first page, answered by the origin like any other request.
        let handle = host.handle();
        let first = origin;
        let initial = app.initial_route;
        runtime.spawn(async move {
            match first
                .request(RouteRequest::from_path(&initial, RequestInfo::default()))
                .await
            {
                Ok(Some(content)) => submit_view(&handle, content),
                Ok(None) => log::warn!("hyperchad android: {initial} produced no page"),
                Err(error) => log::error!("hyperchad android: {initial}: {error}"),
            }
        });
        // Pages a bundled app pushes itself, such as after a background change.
        if let Some(router) = pushed {
            let handle = host.handle();
            runtime.spawn(async move {
                while let Some(content) = router.wait_for_navigation().await {
                    submit_view(&handle, content);
                }
            });
        }
        let queue = Arc::new(std::sync::Mutex::new(Vec::new()));
        let channels = app.live.map(|live| {
            let (sender, receiver) = flume::unbounded();
            let queue = queue.clone();
            let waker = wake.waker();
            runtime.spawn(async move {
                let sink = Box::new(move |message| {
                    queue
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(message);
                    waker();
                });
                live.run(receiver, sink).await;
            });
            sender
        });
        Ok(Self {
            host,
            wake,
            inputs: flume::unbounded(),
            live: queue,
            channels,
            followed: std::collections::BTreeSet::new(),
            origin: routes,
            triggers: app.responsive_triggers,
            can_go_back: None,
            _runtime: runtime,
        })
    }

    /// The descriptor the toolkit watches to know when to run a frame.
    #[must_use]
    pub fn wake_fd(&self) -> i32 {
        self.wake.read_fd()
    }

    /// Applies an encoded input from the toolkit.
    ///
    /// # Errors
    ///
    /// * If `bytes` is not a valid input message
    pub fn input(&mut self, bytes: &[u8]) -> Result<(), codec::DecodeError> {
        self.host.input(codec::decode_input(bytes)?);
        Ok(())
    }

    /// A queue for input that doesn't wait for the session: a toolkit that runs
    /// frames on another thread sends its input here.
    #[must_use]
    pub fn input_queue(&self) -> InputQueue {
        InputQueue {
            sender: self.inputs.0.clone(),
            wake: self.wake.waker(),
        }
    }

    /// Runs a frame and returns the encoded frame for the toolkit, if anything
    /// changed. `now_ms` is the toolkit's monotonic frame time.
    pub fn frame(&mut self, now_ms: u64) -> Option<Vec<u8>> {
        self.wake.drain();
        while let Ok(input) = self.inputs.1.try_recv() {
            self.host.input(input);
        }
        let messages = std::mem::take(
            &mut *self
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for message in &messages {
            let (name, value) = message.global_event();
            self.host.dispatch_global(name, value);
        }
        // Breakpoints a remote origin's server sent with its views.
        for (name, trigger) in self.origin.responsive_triggers() {
            if self.triggers.get(&name) != Some(&trigger) {
                self.triggers.insert(name.clone(), trigger.clone());
                self.host.add_responsive_trigger(name, trigger);
            }
        }
        let frame = self.host.frame(now_ms);
        if let Some(channels) = &self.channels {
            let followed = self.host.shared_state_channels();
            if followed != self.followed {
                let _ = channels.send(followed.clone());
                self.followed = followed;
            }
        }
        for diagnostic in self.host.take_diagnostics() {
            log::warn!("hyperchad android: {diagnostic}");
        }
        frame.map(|frame| codec::encode_frame(&frame))
    }

    /// When the toolkit should run a frame even if nothing wakes it.
    #[must_use]
    pub fn next_deadline(&self) -> Option<u64> {
        self.host.next_deadline()
    }

    /// What the toolkit should do outside the app, as `open:<url>` (a web link
    /// for the browser), `action:<name>` (a custom action) and `back:<0|1>`
    /// (whether the app now has a page to go back to) strings.
    pub fn take_effects(&mut self) -> Vec<String> {
        let mut effects: Vec<String> = self
            .host
            .take_effects()
            .into_iter()
            .map(|effect| match effect {
                HostEffect::OpenExternal(url) => format!("open:{url}"),
                HostEffect::Custom(name, _) => format!("action:{name}"),
            })
            .collect();
        let can_go_back = self.host.can_go_back();
        if self.can_go_back != Some(can_go_back) {
            self.can_go_back = Some(can_go_back);
            effects.push(format!("back:{}", u8::from(can_go_back)));
        }
        effects
    }
}

/// The shared reference a JNI handle points to.
pub type SessionHandle = Arc<std::sync::Mutex<Session>>;
