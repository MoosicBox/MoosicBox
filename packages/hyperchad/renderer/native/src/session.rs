//! One app window for a platform host: the native host, its route worker, live
//! updates and the wake pipe the platform's toolkit watches.
//!
//! A platform host (Android, iOS) supplies text measurement and the bridge to its
//! toolkit; everything else about running an app is here.

use std::sync::Arc;

use hyperchad_renderer::Content;
use hyperchad_renderer_native_protocol::codec;
use hyperchad_router::live::{LiveMessage, LiveSource};
use hyperchad_router::{Origin, RequestInfo, RouteRequest, Router};
use hyperchad_transformer::layout::calc::{Calculator, CalculatorDefaults};
use hyperchad_transformer::layout::font::FontMetrics;

use crate::document::ViewOrigin;
use crate::host::{HostEffect, NativeHost};
use crate::runtime::{DocumentCommand, DocumentHandle};
use crate::wake::WakePipe;

/// The browser's text and heading defaults, in logical points: what mobile
/// platforms lay pages out with.
pub const MOBILE_CALCULATOR_DEFAULTS: CalculatorDefaults = CalculatorDefaults {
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

/// What an app gives its platform host.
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

/// A bundled app's handler for its custom actions (`ActionType::Custom`).
///
/// It runs in the app's own process and returns true if it handled the action;
/// actions it doesn't handle go to the toolkit as `action:<name>` effects.
///
/// Called on the thread that runs frames, so it must not block (send the
/// action to the app's own tasks instead).
pub type ActionHandler =
    Arc<dyn Fn(&str, Option<&hyperchad_actions::logic::Value>) -> bool + Send + Sync>;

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
pub struct Session<M: FontMetrics> {
    host: NativeHost<Calculator<M>>,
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
    /// The app's own handler for custom actions.
    action_handler: Option<ActionHandler>,
    /// The app's own images, for the toolkit.
    images: crate::images::AppImages,
    /// Events the app emits ([`SessionRenderer::emit_event`]) for the next frame.
    events: (flume::Sender<AppEvent>, flume::Receiver<AppEvent>),
    // Runs the route worker, the first navigation and pushed pages.
    _runtime: switchy_async::runtime::Runtime,
}

/// A remote app's images: its server's, as a browser resolves an image's
/// relative URL against the page's, fetched through `origin` (with the
/// session's cookies: the server may only show an image to who may see it).
/// The toolkit loads them off its main thread; this blocks that thread on the
/// session's runtime.
fn remote_images(
    origin: Arc<dyn Origin>,
    runtime: switchy_async::runtime::Handle,
) -> crate::images::AssetSource {
    Arc::new(move |path| {
        let path = if path.starts_with('/') {
            path.to_owned()
        } else {
            format!("/{path}")
        };
        match runtime
            .block_on(origin.request(RouteRequest::from_path(&path, RequestInfo::default())))
        {
            Ok(Some(Content::Raw { data, content_type })) if !content_type.starts_with("text/") => {
                Some(data.to_vec())
            }
            Ok(_) => None,
            Err(error) => {
                log::warn!("hyperchad: image {path}: {error}");
                None
            }
        }
    })
}

/// The lasting state the live source's connection events describe.
const LIVE_CONNECTION_STATE: &str = "shared-state-connection";

fn submit_view(handle: &DocumentHandle, content: Content) {
    if let Content::View(view) = content
        && let Err(error) = handle.submit(DocumentCommand::Apply {
            view: *view,
            origin: ViewOrigin::Navigation,
        })
    {
        log::error!("hyperchad: dropped a page: {error}");
    }
}

impl<M: FontMetrics> Session<M> {
    /// Starts `app`, laying pages out with `calculator`.
    ///
    /// # Errors
    ///
    /// * If the wake pipe, route coordinator or async runtime cannot be created
    pub fn new(app: AppConfig, calculator: Calculator<M>) -> Result<Self, String> {
        let wake = WakePipe::new().map_err(|error| format!("wake pipe: {error}"))?;
        let (mut host, worker) =
            NativeHost::new(calculator, app.initial_route.clone(), wake.waker())
                .map_err(|error| format!("route coordinator: {error}"))?;
        host.set_background(app.background);
        for (name, trigger) in app.responsive_triggers.clone() {
            host.add_responsive_trigger(name, trigger);
        }
        let remote = matches!(app.routes, AppRoutes::Remote(_));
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
                Ok(None) => log::warn!("hyperchad: {initial} produced no page"),
                Err(error) => log::error!("hyperchad: {initial}: {error}"),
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
        let images = crate::images::AppImages::default();
        if remote {
            images.set_source(remote_images(routes.clone(), runtime.handle()));
        }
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
            action_handler: None,
            images,
            events: flume::unbounded(),
            _runtime: runtime,
        })
    }

    /// Handles the app's custom actions in its own process ([`ActionHandler`]).
    pub fn set_action_handler(&mut self, handler: ActionHandler) {
        self.action_handler = Some(handler);
    }

    /// Reads the app's own images (those not on the web) from `source`.
    pub fn set_asset_source(&self, source: crate::images::AssetSource) {
        self.images.set_source(source);
    }

    /// The app's own images, for the toolkit to load without waiting for frames.
    #[must_use]
    pub fn images(&self) -> crate::images::AppImages {
        self.images.clone()
    }

    /// Gives elements the app's default styles, before the first frame.
    pub fn set_element_defaults(&mut self, defaults: hyperchad_renderer::ElementDefaults) {
        self.host.set_element_defaults(defaults);
    }

    /// Sets the value the UI state `key` starts with.
    pub fn set_initial_ui_state(&self, key: &str, value: &str) {
        self.host.set_initial_ui_state(key, value);
    }

    /// A renderer for what a bundled app pushes on its own: pages and partial
    /// updates, canvas updates and events, as the app's `Renderer` on other
    /// platforms. Its setup methods do nothing: the session has its settings.
    #[must_use]
    pub fn renderer(&self) -> SessionRenderer {
        SessionRenderer {
            handle: self.host.handle(),
            events: self.events.0.clone(),
            wake: self.wake.waker(),
        }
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
            match message {
                // Whether the source is connected holds until it changes, so a
                // page that arrives later shows it too.
                LiveMessage::Connected | LiveMessage::Disconnected => {
                    self.host
                        .dispatch_sticky_global(LIVE_CONNECTION_STATE, name, value);
                }
                LiveMessage::Event { .. } => self.host.dispatch_global(name, value),
            }
        }
        while let Ok((name, value)) = self.events.1.try_recv() {
            self.host.dispatch_global(&name, value.as_deref());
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
            log::warn!("hyperchad: {diagnostic}");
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
        let action_handler = self.action_handler.clone();
        let mut effects: Vec<String> = self
            .host
            .take_effects()
            .into_iter()
            .filter_map(|effect| match effect {
                HostEffect::OpenExternal(url) => Some(format!("open:{url}")),
                HostEffect::Custom(name, value) => {
                    let handled = action_handler
                        .as_ref()
                        .is_some_and(|handler| handler(&name, value.as_ref()));
                    (!handled).then(|| format!("action:{name}"))
                }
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

/// An event the app emits: its name and value.
type AppEvent = (String, Option<String>);

/// What a bundled app pushes to its session ([`Session::renderer`]).
#[derive(Clone)]
pub struct SessionRenderer {
    handle: DocumentHandle,
    events: flume::Sender<(String, Option<String>)>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

fn boxed(error: impl std::fmt::Display) -> Box<dyn std::error::Error + Send> {
    Box::new(std::io::Error::other(error.to_string()))
}

/// The toolkit runs the window; there is nothing to run here.
struct NoRunner;

impl hyperchad_renderer::RenderRunner for NoRunner {
    fn run(&mut self) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        Ok(())
    }
}

impl hyperchad_renderer::ToRenderRunner for SessionRenderer {
    fn to_runner(
        self,
        _handle: hyperchad_renderer::Handle,
    ) -> Result<Box<dyn hyperchad_renderer::RenderRunner>, Box<dyn std::error::Error + Send>> {
        Ok(Box::new(NoRunner))
    }
}

#[async_trait::async_trait]
impl hyperchad_renderer::Renderer for SessionRenderer {
    async fn init(
        &mut self,
        _width: f32,
        _height: f32,
        _x: Option<i32>,
        _y: Option<i32>,
        _background: Option<hyperchad_renderer::Color>,
        _title: Option<&str>,
        _description: Option<&str>,
        _viewport: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        Ok(())
    }

    fn add_responsive_trigger(
        &mut self,
        _name: String,
        _trigger: hyperchad_transformer::ResponsiveTrigger,
    ) {
    }

    fn set_element_defaults(&mut self, _defaults: hyperchad_renderer::ElementDefaults) {}

    async fn emit_event(
        &self,
        event_name: String,
        event_value: Option<String>,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        self.events.send((event_name, event_value)).map_err(boxed)?;
        (self.wake)();
        Ok(())
    }

    async fn render(
        &self,
        view: hyperchad_renderer::View,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        self.handle
            .submit_async(DocumentCommand::Apply {
                view,
                origin: ViewOrigin::Navigation,
            })
            .await
            .map_err(boxed)
    }

    async fn render_canvas(
        &self,
        update: hyperchad_renderer::canvas::CanvasUpdate,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        self.handle
            .submit_async(DocumentCommand::Canvas(
                crate::runtime::CanvasCommand::Update(update),
            ))
            .await
            .map_err(boxed)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use hyperchad_renderer::View;
    use hyperchad_renderer_native_protocol::{Content as NodeContent, Input, scene::Scene};
    use hyperchad_transformer::layout::font::{
        FontMetricsBounds, FontMetricsRow, TextMeasureError, TextMeasureRequest,
    };

    use super::*;

    #[derive(Clone, Copy)]
    struct Fixed;

    impl FontMetrics for Fixed {
        fn measure_text(
            &self,
            request: &TextMeasureRequest<'_>,
        ) -> Result<FontMetricsBounds, TextMeasureError> {
            #[allow(clippy::cast_precision_loss)]
            let width = request.text.chars().count() as f32 * 8.0;
            Ok(FontMetricsBounds {
                rows: vec![FontMetricsRow {
                    width,
                    height: 16.0,
                }],
            })
        }
    }

    /// 8-point-wide characters, wrapping at spaces to the requested width, as
    /// a platform's text layout does.
    #[derive(Clone, Copy)]
    struct Wrapping;

    impl FontMetrics for Wrapping {
        fn measure_text(
            &self,
            request: &TextMeasureRequest<'_>,
        ) -> Result<FontMetricsBounds, TextMeasureError> {
            #[allow(clippy::cast_precision_loss)]
            let width = |text: &str| text.chars().count() as f32 * 8.0;
            let mut rows = Vec::new();
            let mut line = String::new();
            for word in request.text.split(' ') {
                let next = if line.is_empty() {
                    word.to_owned()
                } else {
                    format!("{line} {word}")
                };
                if !line.is_empty() && width(&next) > request.wrap_width {
                    rows.push(FontMetricsRow {
                        width: width(&line),
                        height: 16.0,
                    });
                    line = word.to_owned();
                } else {
                    line = next;
                }
            }
            rows.push(FontMetricsRow {
                width: width(&line),
                height: 16.0,
            });
            Ok(FontMetricsBounds { rows })
        }
    }

    fn page(html: &str) -> Content {
        Content::View(Box::new(View {
            primary: Some(html.parse().unwrap()),
            ..View::default()
        }))
    }

    /// Runs frames, as a toolkit's frame thread does, until `done` holds.
    fn frames_until<M: FontMetrics>(
        session: &mut Session<M>,
        scene: &mut Scene,
        done: impl Fn(&Scene) -> bool,
    ) {
        let started = Instant::now();
        let mut now = 0;
        while !done(scene) {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "timed out; scene has {} nodes",
                scene.nodes().len()
            );
            now += 16;
            if let Some(bytes) = session.frame(now) {
                scene.apply(&codec::decode_frame(&bytes).unwrap()).unwrap();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn texts(scene: &Scene) -> Vec<String> {
        scene
            .nodes()
            .values()
            .filter_map(|node| match &node.data.content {
                NodeContent::Text(text) => Some(text.content.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn sections_loaded_after_the_page_fit_its_width() {
        // A settings page's sections load after it (`hx-trigger="load"`): a
        // long label beside a button must wrap within the window, as it does
        // when the row is part of the first page.
        let row = r#"<div id="row" sx-dir="row" sx-gap="10"><div>Show all of this computer's audio outputs, including aliases of the same device</div><button sx-padding-x="10">Off</button></div>"#;
        let router = Router::new()
            .with_route("/", |_: RouteRequest| async {
                page(r#"<div sx-dir="row" sx-height="600"><div sx-hidden="true" sx-width="300"></div><main sx-overflow-y="auto" sx-flex="1"><div sx-padding="20" sx-gap="10"><section hx-get="/section" hx-trigger="load"><div id="placeholder"></div></section><section sx-gap="10"><div>Forget your server connections and this app's settings, and set the app up again. Nothing on your servers changes.</div></section><div sx-height="2000"></div></div></main></div>"#)
            })
            .with_route("/section", move |_: RouteRequest| async move {
                Content::View(Box::new(View {
                    primary: Some(row.parse().unwrap()),
                    ..View::default()
                }))
            });
        let mut session = Session::new(
            AppConfig {
                routes: AppRoutes::Bundled(router),
                initial_route: "/".to_owned(),
                background: None,
                live: None,
                responsive_triggers: std::collections::BTreeMap::new(),
            },
            Calculator::new(Wrapping, MOBILE_CALCULATOR_DEFAULTS),
        )
        .unwrap();
        session
            .input_queue()
            .push(&codec::encode_input(&Input::Resize {
                width: 400.0,
                height: 600.0,
                scale: 2.0,
            }))
            .unwrap();
        let mut scene = Scene::new();
        frames_until(&mut session, &mut scene, |scene| {
            texts(scene).contains(&"Off".to_owned())
        });
        // Scrolling relays the page out; it must keep fitting the window.
        let main = *scene
            .nodes()
            .iter()
            .find(|(_, node)| node.data.scroll.is_some())
            .map(|(id, _)| id)
            .expect("the scrolling main area");
        for step in 1..=5_u16 {
            session
                .input_queue()
                .push(&codec::encode_input(&Input::Scroll {
                    id: main,
                    x: 0.0,
                    y: f32::from(step) * 10.0,
                }))
                .unwrap();
            for frame in 0..5 {
                if let Some(bytes) = session.frame(10_000 + u64::from(step) * 100 + frame) {
                    scene.apply(&codec::decode_frame(&bytes).unwrap()).unwrap();
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        let right = scene
            .nodes()
            .keys()
            .filter_map(|id| scene.window_rect(*id))
            .map(|rect| rect.x + rect.width)
            .fold(0.0_f32, f32::max);
        assert!(
            right <= 400.0,
            "a node ends at {right}, past the 400-wide window"
        );
    }

    #[test]
    fn pages_the_app_pushes_through_its_renderer_are_shown() {
        let router = Router::new().with_route("/", |_: RouteRequest| async {
            page("<div><span>first</span></div>")
        });
        let mut session = Session::new(
            AppConfig {
                routes: AppRoutes::Bundled(router),
                initial_route: "/".to_owned(),
                background: None,
                live: None,
                responsive_triggers: std::collections::BTreeMap::new(),
            },
            Calculator::new(Fixed, MOBILE_CALCULATOR_DEFAULTS),
        )
        .unwrap();
        session
            .input_queue()
            .push(&codec::encode_input(&Input::Resize {
                width: 400.0,
                height: 300.0,
                scale: 2.0,
            }))
            .unwrap();
        let mut scene = Scene::new();
        frames_until(&mut session, &mut scene, |scene| texts(scene) == ["first"]);

        let renderer = session.renderer();
        let Content::View(view) = page("<div><span>pushed</span></div>") else {
            unreachable!()
        };
        switchy_async::runtime::Builder::new()
            .build()
            .unwrap()
            .block_on(hyperchad_renderer::Renderer::render(&renderer, *view))
            .unwrap();
        frames_until(&mut session, &mut scene, |scene| texts(scene) == ["pushed"]);
    }

    #[test]
    fn a_bundled_app_shows_its_first_page_and_goes_back_from_the_next() {
        let router = Router::new()
            .with_route("/", |_: RouteRequest| async {
                page(r#"<div><a href="/next">go</a></div>"#)
            })
            .with_route("/next", |_: RouteRequest| async {
                page("<div><span>next page</span></div>")
            });
        let mut session = Session::new(
            AppConfig {
                routes: AppRoutes::Bundled(router),
                initial_route: "/".to_owned(),
                background: None,
                live: None,
                responsive_triggers: std::collections::BTreeMap::new(),
            },
            Calculator::new(Fixed, MOBILE_CALCULATOR_DEFAULTS),
        )
        .unwrap();
        // Input arrives through the queue, from the toolkit's UI thread.
        let inputs = session.input_queue();
        inputs
            .push(&codec::encode_input(&Input::Resize {
                width: 400.0,
                height: 300.0,
                scale: 2.0,
            }))
            .unwrap();
        let mut scene = Scene::new();
        frames_until(&mut session, &mut scene, |scene| texts(scene) == ["go"]);
        assert_eq!(session.take_effects(), ["back:0"]);

        let link = *scene
            .nodes()
            .iter()
            .find(|(_, node)| {
                matches!(
                    node.data.content,
                    NodeContent::Control(hyperchad_renderer_native_protocol::Control::Link { .. })
                )
            })
            .unwrap()
            .0;
        inputs
            .push(&codec::encode_input(&Input::Activated { id: link }))
            .unwrap();
        frames_until(&mut session, &mut scene, |scene| {
            texts(scene) == ["next page"]
        });
        assert_eq!(session.take_effects(), ["back:1"]);

        inputs.push(&codec::encode_input(&Input::Back)).unwrap();
        frames_until(&mut session, &mut scene, |scene| texts(scene) == ["go"]);
        assert_eq!(session.take_effects(), ["back:0"]);
    }
}
