//! The production frame host, and window-independent frame feedback built on it.
//!
//! This is an opt-in inspection seam, not a second renderer. Headless callers
//! supply `RawInput` through `Context::run`; native callers can request a real
//! framebuffer screenshot via [`CaptureOptions`].

use std::{collections::BTreeMap, path::PathBuf};

use eframe::egui;
use hyperchad_actions::logic::Value;
use hyperchad_transformer::Container;

use crate::{
    backend::BackendFrame,
    canvas::CanvasAdapter,
    layout::EguiCalc,
    resources::{ImageResources, ResourceLimits, ResourceWorker},
    widgets::{WidgetPainter, forms::FormsAdapter},
};

type ProductionPainter = WidgetPainter<FormsAdapter, ImageResources, CanvasAdapter>;

/// Largest request body and query a route, form or control value may send.
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

#[cfg(feature = "feedback")]
#[derive(PartialEq, Eq)]
enum ObservationBootstrap {
    Uninitialized,
    Initialized,
}

/// Explicit native capture contract. No capture occurs unless configured.
#[derive(Clone, Debug)]
pub struct CaptureOptions {
    /// PNG output path. Parent directories are created on capture.
    pub output: PathBuf,
    /// Optional readiness marker written only after required geometry stabilizes.
    pub ready: Option<PathBuf>,
    /// Element string IDs that must have finite, positive, visible geometry.
    pub required_ids: Vec<String>,
    /// Maximum rendered frames before capture completion must be observed.
    pub max_frames: u64,
    /// Close the native viewport after capture success or failure.
    pub close: bool,
}

/// The native application's frame host: headless feedback runs this same frame.
pub struct FeedbackApp<C: EguiCalc + Clone + Send + Sync> {
    handle: Option<crate::runtime::DocumentHandle>,
    pending_route_admission: Option<crate::runtime::DocumentCommand>,
    routing: Option<crate::routing::Routing>,
    resource_router: Option<hyperchad_router::Router>,
    /// Where route and form requests are answered, and the clock their pages are
    /// stamped on.
    origin: Option<(
        std::sync::Arc<dyn hyperchad_router::Origin>,
        hyperchad_renderer::NavigationClock,
    )>,
    /// Runtime that runs route handlers; without one they get a private thread.
    route_runtime: Option<hyperchad_renderer::Handle>,
    current_url: String,
    history: History,
    app: BackendFrame<C>,
    painter: ProductionPainter,
    completions: std::sync::Arc<std::sync::Mutex<Vec<crate::resources::LoadCompletion>>>,
    worker: ResourceWorker,
    action_outputs: Vec<(String, Option<Value>)>,
    navigation_outputs: Vec<String>,
    /// `input`/`change` routes waiting out their `delay:`, with their deadline in ms.
    delayed_values: BTreeMap<crate::document::ElementKey, (crate::widgets::forms::ValueEvent, u64)>,
    file_service: Option<crate::widgets::forms::NativeFileService>,
    previous_scene: Option<crate::resources::SceneResourceReadiness>,
    resources_ready: bool,
    initialized: bool,
    previous_geometry: BTreeMap<String, egui::Rect>,
    /// Document revision and geometry identity `previous_geometry` came from.
    geometry_identity: Option<(u64, u64)>,
    /// Images the scene needs, with the revision and identity they came from.
    scene_images: (Option<(u64, u64)>, Vec<crate::document::ElementStamp>),
    stable: bool,
    capture: Option<NativeCapture>,
    #[cfg(feature = "feedback")]
    interaction: Option<crate::interaction::Interaction>,
    #[cfg(feature = "feedback")]
    interaction_capture: Option<crate::interaction::CaptureRequest>,
    #[cfg(feature = "feedback")]
    interaction_screenshot:
        std::sync::Arc<std::sync::Mutex<Option<crate::interaction::ScreenshotCompletion>>>,
    #[cfg(feature = "feedback")]
    interaction_initialized: ObservationBootstrap,
    #[cfg(feature = "feedback")]
    interaction_frame: u64,
}

impl<C: EguiCalc + Clone + Send + Sync + 'static> FeedbackApp<C> {
    /// Queue a real production view and retain observable output channels.
    #[must_use]
    /// # Panics
    /// * The fixed positive queue capacity is rejected by the resource adapter.
    pub fn new(view: Container, calculator: C) -> Self {
        let (handle, app) = BackendFrame::new(calculator);
        handle
            .submit(crate::runtime::DocumentCommand::Apply {
                view: hyperchad_renderer::View {
                    primary: Some(view),
                    ..Default::default()
                },
                origin: crate::document::ViewOrigin::Navigation,
            })
            .expect("new feedback mailbox has capacity");
        let mut app = Self::from_frame(app);
        app.handle = Some(handle);
        app
    }

    /// Install the same UI-owned frame used by the native renderer facade.
    #[must_use]
    pub fn from_frame(app: BackendFrame<C>) -> Self {
        let (resources, worker) = ImageResources::new(ResourceLimits::default());
        let painter = WidgetPainter::new(FormsAdapter::new(), resources, CanvasAdapter::new());
        Self {
            handle: None,
            pending_route_admission: None,
            routing: None,
            resource_router: None,
            origin: None,
            route_runtime: None,
            current_url: "/".to_owned(),
            history: History::default(),
            app,
            completions: std::sync::Arc::default(),
            painter,
            worker,
            action_outputs: Vec::new(),
            navigation_outputs: Vec::new(),
            delayed_values: BTreeMap::new(),
            file_service: None,
            previous_scene: None,
            resources_ready: false,
            initialized: false,
            previous_geometry: BTreeMap::new(),
            geometry_identity: None,
            scene_images: (None, Vec::new()),
            stable: false,
            capture: None,
            #[cfg(feature = "feedback")]
            interaction: None,
            #[cfg(feature = "feedback")]
            interaction_capture: None,
            #[cfg(feature = "feedback")]
            interaction_screenshot: std::sync::Arc::default(),
            #[cfg(feature = "feedback")]
            interaction_initialized: ObservationBootstrap::Uninitialized,
            #[cfg(feature = "feedback")]
            interaction_frame: 0,
        }
    }

    /// Enable environment opt-in only when constructing the native production host.
    pub(crate) fn with_native_capture_from_env(mut self) -> Self {
        self.capture = NativeCapture::from_env();
        self
    }

    /// Attach the real application router; handlers execute on a background runtime.
    ///
    /// This is a bundled app: the router answers every request in process.
    #[must_use]
    pub fn with_router(mut self, router: hyperchad_router::Router, current_url: String) -> Self {
        self.resource_router = Some(router.clone());
        let clock = router.navigation_clock().clone();
        self.origin = Some((std::sync::Arc::new(router), clock));
        self.current_url = current_url;
        self
    }

    /// Answer route and form requests from `origin` instead of a local router,
    /// stamping the pages they produce on `clock`.
    #[must_use]
    pub fn with_origin(
        mut self,
        origin: std::sync::Arc<dyn hyperchad_router::Origin>,
        clock: hyperchad_renderer::NavigationClock,
        current_url: String,
    ) -> Self {
        self.origin = Some((origin, clock));
        self.current_url = current_url;
        self
    }

    /// Run route handlers on `runtime` (the App's) instead of a private thread.
    #[must_use]
    pub fn with_route_runtime(mut self, runtime: Option<hyperchad_renderer::Handle>) -> Self {
        self.route_runtime = runtime;
        self
    }

    /// Deliver metadata to the single application consumer without blocking UI paint.
    pub fn flush_responses(&mut self, ctx: &egui::Context) {
        self.app.flush_responses(ctx);
    }

    /// Observe surfaced production failures; tests must not treat missing paint as success.
    pub fn take_diagnostics(&mut self) -> Vec<String> {
        self.app.take_diagnostics()
    }

    /// Admit a test/native update on the same ordered document/canvas mailbox.
    /// Submit one bounded UI command without waiting.
    /// # Errors
    /// * Queue saturation or disconnected renderer.
    pub fn submit(&self, command: crate::runtime::DocumentCommand) -> Result<(), String> {
        self.handle
            .as_ref()
            .ok_or_else(|| "host owns document producer".to_owned())?
            .submit(command)
            .map_err(|error| error.to_string())
    }

    /// Enable native screenshot feedback. Returns `self` for native app setup.
    #[must_use]
    pub fn with_capture(mut self, options: CaptureOptions) -> Self {
        self.capture = Some(NativeCapture::new(options));
        self
    }

    /// Execute the production frame inside an active egui pass.
    ///
    /// Uses the same default bundled fonts, image loaders and calculator context
    /// initialization as the native application. Does not start a window, worker,
    /// or runtime.
    /// # Panics
    /// * The fixed file-service capacity is rejected during initialization.
    pub fn frame(&mut self, ctx: &egui::Context) {
        self.frame_with_ui(ctx, None);
    }

    /// Render within an already-borrowed egui root UI, such as `eframe::App::ui`.
    pub fn frame_ui(&mut self, ui: &mut egui::Ui) {
        self.frame_with_ui(&ui.ctx().clone(), Some(ui));
    }

    pub(crate) fn frame_with_ui(&mut self, ctx: &egui::Context, root_ui: Option<&mut egui::Ui>) {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        if self.routing.is_none()
            && let Some((origin, clock)) = self.origin.take()
        {
            let wake_context = ctx.clone();
            match crate::routing::Routing::new(
                64,
                MAX_REQUEST_BYTES,
                std::sync::Arc::new(move || wake_context.request_repaint()),
            ) {
                Ok((mut routing, worker)) => {
                    // Web links leave the app: they are handed to the host, which
                    // opens them in the system browser instead of the App router.
                    routing.external_policy = crate::routing::ExternalPolicy::HttpAndHttps;
                    // Pages the App renders are stamped on the origin's clock.
                    routing.navigation_clock = clock;
                    self.routing = Some(routing);
                    if let Some(runtime) = &self.route_runtime {
                        runtime.spawn(worker.run(origin));
                    } else {
                        std::thread::spawn(move || {
                            match switchy_async::runtime::Builder::new().build() {
                                Ok(runtime) => runtime.block_on(worker.run(origin)),
                                Err(error) => log::error!("route worker startup: {error}"),
                            }
                        });
                    }
                }
                Err(error) => self.app.diagnostics.push(error.to_string()),
            }
        }
        self.traverse_history(ctx);
        self.enqueue_routes(ctx);
        if self.file_service.is_none() {
            let service = crate::widgets::forms::NativeFileService::new(ctx.clone());
            service.attach(self.painter.forms_mut());
            self.file_service = Some(service);
        }
        if let Some(service) = &mut self.file_service {
            for error in service.poll(self.painter.forms_mut()) {
                self.app
                    .diagnostics
                    .push(format!("file service: {error:?}"));
            }
        }
        self.initialized = true;
        let completed = std::mem::take(&mut *self.completions.lock().unwrap());
        for completion in completed {
            if let Err(completion) = self.worker.complete(completion, ctx) {
                self.completions.lock().unwrap().push(*completion);
            }
        }
        self.painter
            .resources_mut()
            .install_completions(self.app.document(), ctx);
        self.app.frame_with_ui(ctx, &mut self.painter, root_ui);
        // Use the current geometry before any completion mutates the document.
        self.automatic_routes(ctx);
        self.poll_routes(ctx);
        if let Some(service) = &mut self.file_service {
            for error in service.dispatch(self.painter.forms_mut()) {
                self.app
                    .diagnostics
                    .push(format!("file service: {error:?}"));
            }
        }
        self.route_widget_outputs(ctx);
        self.drain_action_effects();
        for (source, url) in std::mem::take(&mut self.app.navigation_effects) {
            self.navigate(ctx, source, &url);
        }
        let links: Vec<_> = self
            .app
            .interactions
            .iter()
            .filter_map(|interaction| {
                if !interaction.output.response.clicked() {
                    return None;
                }
                match &self.app.document().get(interaction.stamp.key)?.element {
                    hyperchad_transformer::Element::Anchor {
                        href: Some(href),
                        target,
                    } => Some((interaction.stamp, href.clone(), target.clone())),
                    _ => None,
                }
            })
            .collect();
        for (source, href, target) in links {
            self.follow(ctx, source, &href, target.as_ref());
        }
        let scene_stable = self.update_scene_readiness();
        service_resource_requests(
            &self.worker,
            &self.completions,
            ctx,
            self.resource_router.as_ref(),
        );
        self.update_stability(ctx, scene_stable);
        self.update_capture(ctx);
        self.app.publish_diagnostics();
    }

    /// Stable once two frames in a row show the same rectangles (and scene).
    /// Rectangles that changed this frame schedule the frame that confirms them:
    /// a single relayout (one window resize, say) must not leave readiness
    /// waiting for unrelated input.
    fn update_stability(&mut self, ctx: &egui::Context, scene_stable: bool) {
        let identity = self
            .app
            .geometry()
            .map(|geometry| (self.app.document().revision(), geometry.identity()));
        if identity.is_some() && identity == self.geometry_identity {
            // The same tree and boxes as last frame: the same rectangles.
            self.stable = scene_stable && !self.previous_geometry.is_empty();
        } else {
            let geometry = self.geometry();
            let unchanged = geometry == self.previous_geometry;
            self.stable = scene_stable && !geometry.is_empty() && unchanged;
            if !unchanged {
                ctx.request_repaint();
            }
            self.previous_geometry = geometry;
            self.geometry_identity = identity;
        }
    }

    /// Log `Log` actions and collect custom actions for the host.
    fn drain_action_effects(&mut self) {
        for effects in std::mem::take(&mut self.app.action_effects) {
            for (level, message) in &effects.logs {
                log::log!(log_level(*level), "hyperchad action: {message}");
            }
            self.action_outputs.extend(effects.custom);
            if !effects.navigation.is_empty() {
                self.app
                    .diagnostics
                    .push("deferred navigation requires source-stamped H effects".to_owned());
            }
        }
    }

    #[cfg(feature = "feedback")]
    fn observation_state(
        &mut self,
        ctx: &egui::Context,
        window_id: u64,
    ) -> crate::interaction::State {
        use crate::interaction::{Pending, State};
        let (nodes, focused_key) = self.observation_nodes(ctx);
        let document = self.app.document();
        let size = ctx.content_rect().size() * ctx.pixels_per_point();
        State {
            version: 1,
            nonce: String::new(),
            pid: std::process::id(),
            window_id,
            revision: self.app.observation_revision(),
            canvas_revision: crate::backend::FramePainter::canvas_revision(&self.painter),
            frame: self.interaction_frame,
            route: self.current_url.clone(),
            ready: self.stable
                && self.resources_ready
                && self.app.projection_ready()
                && !ctx.has_pending_images()
                && self.pending_route_admission.is_none(),
            diagnostics: self.app.diagnostics.clone(),
            tolerated_diagnostics: Vec::new(),
            pending: Pending {
                routes: document.pending_requests()
                    + usize::from(self.pending_route_admission.is_some()),
                resources: self.previous_scene.as_ref().map_or(1, |scene| {
                    scene.pending.len() + scene.unobserved.len() + scene.stale.len()
                }),
            },
            client_pixels: [observation_dimension(size.x), observation_dimension(size.y)],
            focused_key,
            nodes,
        }
    }

    /// The semantic tree the interaction protocol publishes, in document order.
    ///
    /// Headless layout snapshots use this; keys and parents are the protocol's
    /// generation-qualified keys and rectangles are clipped physical pixels.
    #[cfg(feature = "feedback")]
    #[must_use]
    pub fn semantic_nodes(
        &mut self,
        ctx: &egui::Context,
    ) -> Vec<(String, crate::interaction::Node)> {
        let (mut nodes, _) = self.observation_nodes(ctx);
        let document = self.app.document();
        document
            .keys()
            .into_iter()
            .filter_map(|key| {
                let stamp = document.stamp(key)?;
                let node_key = format!("{:?}:{}", stamp.key, stamp.generation);
                nodes.remove(&node_key).map(|node| (node_key, node))
            })
            .collect()
    }

    #[cfg(feature = "feedback")]
    fn observation_nodes(
        &mut self,
        ctx: &egui::Context,
    ) -> (BTreeMap<String, crate::interaction::Node>, Option<String>) {
        use crate::interaction::Node;
        use hyperchad_transformer::Element;
        let document = self.app.document();
        let identity = |key| {
            document
                .stamp(key)
                .map(|stamp| format!("{:?}:{}", stamp.key, stamp.generation))
        };
        let ppp = ctx.pixels_per_point();
        let mut focused_key = None;
        let mut nodes = BTreeMap::new();
        for key in document.keys() {
            let Some(stamp) = document.stamp(key) else {
                continue;
            };
            let Some(container) = document.get(key) else {
                continue;
            };
            let Some(node_key) = identity(key) else {
                continue;
            };
            let geometry = self.app.geometry().and_then(|snapshot| snapshot.node(key));
            let rect = geometry
                .and_then(crate::geometry::NodeGeometry::visible_bounds)
                .filter(|_| self.app.observation_visible(key, &self.painter))
                .map(|rect| rect.intersect(ctx.content_rect()))
                .filter(egui::Rect::is_positive);
            let control_focus = self
                .painter
                .forms_mut()
                .focus_id(stamp)
                .is_ok_and(|id| ctx.memory(|memory| memory.has_focus(id)));
            let response_focus = self
                .app
                .interactions
                .iter()
                .any(|output| output.stamp == stamp && output.output.response.has_focus());
            if rect.is_some() && (control_focus || response_focus) {
                focused_key = Some(node_key.clone());
            }
            let value = observation_value(self.painter.forms_mut(), stamp, container);
            let (name, disabled) = observation_control_metadata(container);
            nodes.insert(
                node_key,
                Node {
                    generation: stamp.generation,
                    parent: document.parent(key).and_then(identity),
                    id: container.str_id.clone(),
                    tag: container.element.tag_display_str().to_ascii_lowercase(),
                    name,
                    href: if let Element::Anchor { href, .. } = &container.element {
                        href.clone()
                    } else {
                        None
                    },
                    src: if let Element::Image { source, .. } = &container.element {
                        source.clone()
                    } else {
                        None
                    },
                    text: observation_text(container),
                    visible: rect.is_some(),
                    enabled: !disabled,
                    rect_pixels: rect.map(|rect| {
                        [
                            rect.min.x * ppp,
                            rect.min.y * ppp,
                            rect.width() * ppp,
                            rect.height() * ppp,
                        ]
                    }),
                    value,
                    scroll_pixels: geometry.map_or([0.0; 2], |geometry| {
                        [
                            geometry.scroll_offset.x * ppp,
                            geometry.scroll_offset.y * ppp,
                        ]
                    }),
                    scroll_max_pixels: geometry.map_or([0.0; 2], |geometry| {
                        [geometry.scroll_max.x * ppp, geometry.scroll_max.y * ppp]
                    }),
                },
            );
        }
        (nodes, focused_key)
    }

    /// Render and observe one native frame; screenshot authority belongs to this exact frame.
    #[cfg(feature = "feedback")]
    pub(crate) fn native_frame(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let ctx = &ui.ctx().clone();
        if let Err(error) = self.native_interaction_frame(ui, frame) {
            self.app.diagnostics.push(error.clone());
            log::error!("native interaction failed: {error}");
            self.app.fail_native_host(ctx, error);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    #[cfg(feature = "feedback")]
    fn native_interaction_frame(
        &mut self,
        ui: &mut egui::Ui,
        frame: &eframe::Frame,
    ) -> Result<(), String> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let ctx = &ui.ctx().clone();
        if self.interaction_initialized == ObservationBootstrap::Uninitialized {
            self.interaction_initialized = ObservationBootstrap::Initialized;
            let wake = ctx.clone();
            self.interaction =
                crate::interaction::Interaction::from_env(std::sync::Arc::new(move || {
                    wake.request_repaint();
                }))?;
            if self.interaction.is_some() && self.capture.is_some() {
                return Err("simple screenshot and interaction capture cannot run together".into());
            }
        }
        if let (Some(interaction), Some(request)) =
            (&mut self.interaction, &self.interaction_capture)
        {
            let event = self.interaction_screenshot.lock().unwrap().take();
            if let Some(event) = event
                && interaction.complete_screenshot(request, &event)?
            {
                self.interaction_capture = None;
            }
        }
        self.frame_with_ui(ctx, Some(ui));
        self.interaction_frame = self
            .interaction_frame
            .checked_add(1)
            .ok_or("interaction frame exhausted")?;
        if self.interaction.is_none() {
            return Ok(());
        }
        // An Xlib window is a C `unsigned long`: 32 bits on Windows, where the
        // conversion is not a no-op.
        #[allow(clippy::useless_conversion)]
        let window_id = match frame
            .window_handle()
            .map_err(|error| error.to_string())?
            .as_raw()
        {
            RawWindowHandle::Xlib(handle) => u64::from(handle.window),
            RawWindowHandle::Xcb(handle) => u64::from(handle.window.get()),
            // Wayland has no global window IDs; the surface proxy identifies this
            // window for the life of the process, which is all the protocol checks.
            RawWindowHandle::Wayland(handle) => handle.surface.as_ptr() as usize as u64,
            _ => return Err("native interaction requires an X11 or Wayland window".into()),
        };
        let state = self.observation_state(ctx, window_id);
        let interaction = self.interaction.as_mut().ok_or("interaction disappeared")?;
        if let Some(request) = interaction.poll(state)? {
            ctx.send_viewport_cmd(request.screenshot_command(ctx.viewport_id(), {
                let completed = self.interaction_screenshot.clone();
                let ctx = ctx.clone();
                move |image| {
                    *completed.lock().unwrap() = Some(image);
                    ctx.request_repaint();
                }
            }));
            self.interaction_capture = Some(request);
        }
        if interaction.needs_frame() {
            ctx.request_repaint();
        }
        if interaction.finished() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        Ok(())
    }

    fn update_scene_readiness(&mut self) -> bool {
        // Membership follows the tree and its boxes; reuse it until they change.
        let identity = self
            .app
            .geometry()
            .map(|geometry| (self.app.document().revision(), geometry.identity()));
        if identity.is_none() || identity != self.scene_images.0 {
            self.scene_images = (identity, self.app.scene_images(&self.painter));
        }
        let required_images = &self.scene_images.1;
        let scene = self
            .painter
            .resources_mut()
            .scene_readiness(self.app.document(), required_images);
        let stable = self.previous_scene.as_ref() == Some(&scene);
        self.resources_ready = scene.is_ready();
        self.previous_scene = Some(scene);
        stable
    }

    fn update_capture(&mut self, ctx: &egui::Context) {
        if let Some(mut capture) = self.capture.take() {
            let ready = self.ready(ctx, &capture.options.required_ids);
            capture.blocked_details = Some(format!(
                "stable={} frame_ready={} pending_images={} resources_ready={} route_admission_pending={} required_ids={:?} diagnostics={:?} scene={:?} all_document_resources={:?}",
                self.stable,
                self.app.projection_ready(),
                ctx.has_pending_images(),
                self.resources_ready,
                self.pending_route_admission.is_some(),
                capture.options.required_ids,
                self.app.diagnostics,
                self.previous_scene,
                self.painter.resources_mut().snapshot()
            ));
            capture.frame(ctx, ready, &self.previous_geometry);
            if let Some(Err(error)) = &capture.result {
                self.app.fail_native_host(ctx, error.clone());
            }
            self.capture = Some(capture);
        }
    }

    /// Back/forward through the committed navigations, like a browser's mouse
    /// back/forward buttons and Alt+Left/Right.
    /// Alt+Left/Right are left to a focused text editor, which moves by word.
    fn traverse_history(&mut self, ctx: &egui::Context) {
        let editing = ctx.egui_wants_keyboard_input();
        let steps = ctx.input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::PointerButton {
                        button: egui::PointerButton::Extra1,
                        pressed: true,
                        ..
                    } => Some(-1),
                    egui::Event::PointerButton {
                        button: egui::PointerButton::Extra2,
                        pressed: true,
                        ..
                    } => Some(1),
                    egui::Event::Key {
                        key: key @ (egui::Key::ArrowLeft | egui::Key::ArrowRight),
                        pressed: true,
                        modifiers,
                        ..
                    } if modifiers.alt && !modifiers.ctrl && !modifiers.command && !editing => {
                        Some(if *key == egui::Key::ArrowLeft { -1 } else { 1 })
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
        // Android's back gesture, from the activity.
        #[cfg(all(feature = "android", target_os = "android"))]
        let steps = {
            let mut steps = steps;
            steps.extend(std::iter::repeat_n(
                -1,
                crate::android::take_back_requests(),
            ));
            steps
        };
        for step in steps {
            let Some((index, url)) = self.history.step(step) else {
                continue;
            };
            let document = self.app.document();
            let Some(source) = document
                .root_keys()
                .first()
                .and_then(|key| document.stamp(*key))
            else {
                continue;
            };
            match crate::routing::RequestContext::get(
                source,
                &url,
                hyperchad_transformer::models::Selector::SelfTarget,
                hyperchad_transformer::models::SwapStrategy::This,
            ) {
                Ok(mut request) => {
                    request.trigger = crate::routing::Trigger::Navigation;
                    HISTORY_SCOPE.clone_into(&mut request.scope);
                    self.history.pending = Some(index);
                    self.admit_route(ctx, request);
                }
                Err(error) => self.app.diagnostics.push(error.to_string()),
            }
        }
        // Links the app was opened with, once it has a page to open them from.
        #[cfg(all(feature = "android", target_os = "android"))]
        for url in crate::android::take_open_requests() {
            let source = {
                let document = self.app.document();
                document
                    .root_keys()
                    .first()
                    .and_then(|key| document.stamp(*key))
            };
            match source {
                Some(source) => self.navigate(ctx, source, &url),
                None => crate::android::defer_open(url),
            }
        }
        #[cfg(all(feature = "android", target_os = "android"))]
        crate::android::set_can_go_back(self.history.step(-1).is_some());
    }

    fn navigate(&mut self, ctx: &egui::Context, source: crate::document::ElementStamp, url: &str) {
        self.follow(ctx, source, url, None);
    }

    /// Follows a link with its `target` ([`crate::routing::Routing::follow`]).
    fn follow(
        &mut self,
        ctx: &egui::Context,
        source: crate::document::ElementStamp,
        url: &str,
        target: Option<&hyperchad_transformer::models::LinkTarget>,
    ) {
        let Some(routing) = &self.routing else {
            self.app
                .diagnostics
                .push("navigation requires installed router".to_owned());
            return;
        };
        match routing.follow(url, target) {
            Ok(crate::routing::Link::Local(url)) => match crate::routing::RequestContext::get(
                source,
                &url,
                hyperchad_transformer::models::Selector::SelfTarget,
                hyperchad_transformer::models::SwapStrategy::This,
            ) {
                Ok(mut request) => {
                    request.trigger = crate::routing::Trigger::Navigation;
                    "navigation".clone_into(&mut request.scope);
                    self.admit_route(ctx, request);
                }
                Err(error) => self.app.diagnostics.push(error.to_string()),
            },
            Ok(crate::routing::Link::External(url)) => {
                self.navigation_outputs.push(url);
            }
            Err(error) => self.app.diagnostics.push(error.to_string()),
        }
    }

    fn admit_route(&mut self, ctx: &egui::Context, request: crate::routing::RequestContext) {
        let Some(mut routing) = self.routing.take() else {
            self.app
                .diagnostics
                .push("route request requires installed application router".to_owned());
            return;
        };
        let source = request.source;
        match routing.prepare(self.app.document_mut(), request) {
            Ok(id) => {
                let before = routing.before_event(id);
                if let Some(event) = before {
                    if let Err(error) = self.app.dispatch_host_event(ctx, event) {
                        self.app.diagnostics.push(error);
                        routing.cancel(self.app.document_mut(), id);
                    } else {
                        let _ = routing.start(id);
                    }
                } else {
                    let _ = routing.start(id);
                }
            }
            Err(crate::routing::RoutingError::AlreadyLoaded) => {}
            Err(error) => {
                routing.automatic_admission_failed(source);
                self.app.diagnostics.push(error.to_string());
            }
        }
        self.routing = Some(routing);
    }

    fn automatic_routes(&mut self, ctx: &egui::Context) {
        let Some(mut routing) = self.routing.take() else {
            return;
        };
        routing.reconcile(self.app.document_mut());
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let now = ctx.input(|input| (input.time.max(0.0) * 1000.0) as u64);
        let requests = self.app.geometry().map_or_else(Vec::new, |geometry| {
            routing.automatic_requests(self.app.document(), geometry, ctx.content_rect(), now)
        });
        let timeout = routing.expire(self.app.document_mut(), now);
        for wake in [routing.automatic_wake(), timeout].into_iter().flatten() {
            ctx.request_repaint_after(std::time::Duration::from_millis(wake.saturating_sub(now)));
        }
        self.routing = Some(routing);
        for request in requests {
            self.admit_route(ctx, request);
        }
    }

    fn enqueue_routes(&mut self, ctx: &egui::Context) {
        let Some(routing) = &mut self.routing else {
            return;
        };
        for _ in 0..64 {
            let command = self.pending_route_admission.take().or_else(|| {
                routing
                    .try_take()
                    .map(crate::runtime::DocumentCommand::RouteCompletion)
            });
            let Some(command) = command else {
                break;
            };
            match self.app.handle().submit(command) {
                Ok(()) => {}
                Err(flume::TrySendError::Full(command)) => {
                    self.pending_route_admission = Some(command);
                    ctx.request_repaint();
                    break;
                }
                Err(flume::TrySendError::Disconnected(_)) => {
                    self.app
                        .diagnostics
                        .push("route completion mailbox disconnected".to_owned());
                    break;
                }
            }
        }
    }

    fn poll_routes(&mut self, ctx: &egui::Context) {
        if self.app.geometry().is_none() {
            return;
        }
        let Some(prepared) = self.app.route_boundary.take() else {
            return;
        };
        let Some(mut routing) = self.routing.take() else {
            self.app
                .diagnostics
                .push("route boundary has no installed routing owner".to_owned());
            return;
        };
        routing.reconcile(self.app.document_mut());
        let mut redirect = None;
        {
            for event in routing.terminal_events(self.app.document(), &prepared) {
                if let Err(error) = self.app.dispatch_host_event(ctx, event) {
                    self.app.diagnostics.push(error);
                    routing.cancel_prepared(self.app.document_mut(), &prepared);
                    // Consume the cancelled completion exactly once to retire its
                    // coordinator slot/ticket, never its response or metadata.
                    let _ = routing.complete(self.app.document_mut(), prepared);
                    self.routing = Some(routing);
                    return;
                }
            }
            let has_primary = prepared.has_primary();
            if let Some(completion) = routing.complete(self.app.document_mut(), prepared) {
                match completion.outcome {
                    Ok(crate::routing::NativeOutcome::Applied(mutation)) => {
                        if has_primary
                            && completion.context.trigger == crate::routing::Trigger::Navigation
                        {
                            self.history.commit(
                                &self.current_url,
                                completion.context.url(),
                                completion.context.scope == HISTORY_SCOPE,
                            );
                            self.current_url.clone_from(&completion.context.path);
                        }
                        if mutation.response != hyperchad_renderer::ResponseMetadata::default() {
                            self.app.response_effects.push(mutation.response.clone());
                        }
                        self.app.retain_route_mutation(mutation);
                        ctx.request_repaint();
                    }
                    Ok(crate::routing::NativeOutcome::Redirected(mut metadata)) => {
                        // Follow the redirect here, so a newer navigation cancels it
                        // like any other instead of racing it through the App.
                        match metadata.navigation.take() {
                            Some(hyperchad_renderer::ResponseNavigation::Internal(path)) => {
                                redirect = Some(path);
                            }
                            Some(hyperchad_renderer::ResponseNavigation::External(url)) => {
                                self.navigation_outputs.push(url);
                            }
                            None => {}
                        }
                        if metadata != hyperchad_renderer::ResponseMetadata::default() {
                            self.app.response_effects.push(metadata);
                        }
                    }
                    Ok(crate::routing::NativeOutcome::Metadata(metadata)) => {
                        self.app.response_effects.push(metadata);
                    }
                    Ok(crate::routing::NativeOutcome::NoContent) => {}
                    // A request cancelled or superseded (its source left the
                    // page, or a newer one replaced it) is dropped, as htmx
                    // and vanilla-js abort it silently.
                    Err(
                        error @ (crate::routing::RoutingError::Cancelled
                        | crate::routing::RoutingError::Stale),
                    ) => log::debug!("route {}: dropped ({error})", completion.context.path),
                    Err(error) => self.app.diagnostics.push(error.to_string()),
                }
            }
        }
        self.routing = Some(routing);
        let document = self.app.document();
        if let Some(path) = redirect
            && let Some(source) = document
                .root_keys()
                .first()
                .and_then(|key| document.stamp(*key))
        {
            self.navigate(ctx, source, &path);
        }
    }

    /// Requests for `hx-trigger="input"`/`"change"` routes, carrying the control's
    /// value. A `delay:` waits until the value has settled: each new event
    /// restarts the wait, as htmx does.
    fn value_routes(&mut self, ctx: &egui::Context) -> Vec<crate::routing::RequestContext> {
        use hyperchad_transformer::models::RouteTrigger;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let now = ctx.input(|input| (input.time.max(0.0) * 1000.0) as u64);
        let mut due = Vec::new();
        for (source, event) in self.painter.forms_mut().take_value_events() {
            let Some(trigger) = self
                .app
                .document()
                .get(source.key)
                .and_then(|node| node.route.as_ref())
                .and_then(hyperchad_transformer::models::Route::trigger)
                .map(RouteTrigger::parse)
            else {
                continue;
            };
            if trigger.event != event.name() {
                continue;
            }
            match trigger.delay {
                Some(delay) => {
                    let delay = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
                    self.delayed_values
                        .insert(source.key, (event, now.saturating_add(delay)));
                }
                None => due.push((source.key, event)),
            }
        }
        self.delayed_values.retain(|key, (event, deadline)| {
            let waiting = *deadline > now;
            if !waiting {
                due.push((*key, *event));
            }
            waiting
        });
        if let Some(deadline) = self.delayed_values.values().map(|(_, at)| *at).min() {
            ctx.request_repaint_after(std::time::Duration::from_millis(deadline - now));
        }
        let mut requests = Vec::new();
        for (key, event) in due {
            // The control may have been re-rendered while its value settled.
            let document = self.app.document();
            let (Some(source), Some(route)) = (
                document.stamp(key),
                document.get(key).and_then(|node| node.route.as_ref()),
            ) else {
                continue;
            };
            let request = crate::routing::RequestContext::route(source, route, event.name())
                .and_then(|request| {
                    let entries = self
                        .painter
                        .forms_mut()
                        .control_entries(source)
                        .unwrap_or_default();
                    request
                        .map(|request| request.with_entries(entries, MAX_REQUEST_BYTES))
                        .transpose()
                });
            match request {
                Ok(Some(request)) => requests.push(request),
                Ok(None) => {}
                Err(error) => self.app.diagnostics.push(error.to_string()),
            }
        }
        requests
    }

    fn route_widget_outputs(&mut self, ctx: &egui::Context) {
        let clicked: Vec<_> = self
            .app
            .interactions
            .iter()
            .filter(|interaction| interaction.output.response.clicked())
            .map(|interaction| interaction.stamp)
            .collect();
        let mut requests = Vec::new();
        for source in clicked {
            if let Some(node) = self.app.document().get(source.key).cloned() {
                // A routed button sends only its own route, never also its form,
                // like vanilla-js's preventDefault on hx-* buttons.
                if node.route.is_none()
                    && matches!(node.element, hyperchad_transformer::Element::Button { .. })
                    && let Err(error) = self
                        .painter
                        .forms_mut()
                        .activate_button(self.app.document(), source)
                {
                    self.app.diagnostics.push(error);
                }
                if let Some(route) = &node.route {
                    let revealed =
                        matches!(route, hyperchad_transformer::models::Route::Get { .. })
                            && route.trigger_event() == Some("revealed");
                    if revealed && let Some(routing) = &mut self.routing {
                        routing.retry_revealed(source);
                    }
                    match crate::routing::RequestContext::route(
                        source,
                        route,
                        if revealed { "revealed" } else { "click" },
                    ) {
                        Ok(Some(request)) => requests.push(request),
                        Ok(None) => {}
                        Err(error) => self.app.diagnostics.push(error.to_string()),
                    }
                }
            }
        }
        requests.extend(self.value_routes(ctx));
        for action in self.painter.forms_mut().take_actions() {
            match action {
                crate::widgets::forms::FormAction::Submit(submission) => {
                    // A form without its own route navigates to its response,
                    // as a browser does.
                    let navigates = submission.route.is_none();
                    match crate::routing::RequestContext::form_submission(
                        submission,
                        &self.current_url,
                        MAX_REQUEST_BYTES,
                    ) {
                        Ok(submitted) => {
                            requests.extend(submitted.into_iter().map(|mut request| {
                                if navigates {
                                    request.trigger = crate::routing::Trigger::Navigation;
                                    "navigation".clone_into(&mut request.scope);
                                }
                                request
                            }));
                        }
                        Err(error) => self.app.diagnostics.push(error.to_string()),
                    }
                }
                crate::widgets::forms::FormAction::Reset { form, .. } => {
                    if let Err(error) = self.painter.forms_mut().reset_form(form.key) {
                        self.app.diagnostics.push(error);
                    }
                }
            }
        }
        for request in requests {
            self.admit_route(ctx, request);
        }
    }

    /// Snapshot of production widget response rectangles keyed by HTML IDs.
    ///
    /// # Panics
    /// * Panics if the production geometry lock is poisoned.
    #[must_use]
    pub fn geometry(&self) -> BTreeMap<String, egui::Rect> {
        let mut result = BTreeMap::new();
        if let Some(snapshot) = self.app.geometry() {
            for key in self.app.document().keys() {
                if let (Some(id), Some(geometry)) = (
                    self.app
                        .document()
                        .get(key)
                        .and_then(|node| node.str_id.as_ref()),
                    snapshot.node(key),
                ) && let Some(bounds) = geometry.visible_bounds()
                {
                    result.insert(id.clone(), bounds);
                }
            }
        }
        result
    }

    /// True after two matching geometry frames, required widgets and assets ready.
    #[must_use]
    pub fn ready(&self, ctx: &egui::Context, required_ids: &[String]) -> bool {
        self.app.diagnostics.is_empty()
            && self.stable
            && !ctx.has_pending_images()
            && self.app.projection_ready()
            && self.resources_ready
            && !required_ids.is_empty()
            && required_ids.iter().all(|id| {
                self.previous_geometry.get(id).is_some_and(|rect| {
                    rect.is_finite()
                        && rect.is_positive()
                        && ctx.content_rect().contains_rect(*rect)
                })
            })
    }

    /// Drain production custom actions, including their evaluated values.
    #[must_use]
    pub fn drain_actions(&mut self) -> Vec<(String, Option<Value>)> {
        std::mem::take(&mut self.action_outputs)
    }

    /// Drain validated external `http`/`https` URLs the user followed. Local
    /// navigation goes through the route coordinator; the host opens these.
    #[must_use]
    pub fn drain_navigation(&mut self) -> Vec<String> {
        std::mem::take(&mut self.navigation_outputs)
    }

    /// Native capture result, including surfaced filesystem/timeout errors.
    #[allow(clippy::must_use_candidate)] // Option is already must_use.
    pub fn capture_result(&self) -> Option<&Result<PathBuf, String>> {
        self.capture
            .as_ref()
            .and_then(|capture| capture.result.as_ref())
    }
}

/// Route scope of back/forward navigations, so committing one moves through
/// the history instead of adding to it.
const HISTORY_SCOPE: &str = "history";

/// Most navigations kept for back/forward; the oldest are forgotten first.
const MAX_HISTORY: usize = 64;

/// Committed navigation URLs (with their queries) and the current position.
#[derive(Debug, Default)]
struct History {
    entries: Vec<String>,
    index: usize,
    /// Target index of a back/forward navigation in flight. Repeated steps
    /// move on from it, so pressing back twice goes back two entries.
    pending: Option<usize>,
}

impl History {
    /// The entry `step` away from the current (or in-flight) position.
    fn step(&self, step: isize) -> Option<(usize, String)> {
        let index = self
            .pending
            .unwrap_or(self.index)
            .checked_add_signed(step)?;
        Some((index, self.entries.get(index)?.clone()))
    }

    /// Record a committed navigation to `url`. A back/forward navigation moves
    /// to its entry; any other drops the forward entries and appends `url`.
    fn commit(&mut self, previous: &str, url: String, traversal: bool) {
        if self.entries.is_empty() {
            self.entries.push(previous.to_owned());
        }
        if traversal && let Some(index) = self.pending.take() {
            self.index = index.min(self.entries.len() - 1);
            return;
        }
        self.pending = None;
        self.entries.truncate(self.index + 1);
        if self.entries.last() != Some(&url) {
            self.entries.push(url);
        }
        if self.entries.len() > MAX_HISTORY {
            self.entries.remove(0);
        }
        self.index = self.entries.len() - 1;
    }
}

/// Shared native screenshot state machine, also used by the production app.
pub(crate) struct NativeCapture {
    blocked_details: Option<String>,
    options: CaptureOptions,
    frames: u64,
    requested: bool,
    screenshot: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<egui::ColorImage>>>>,
    result: Option<Result<PathBuf, String>>,
}

impl NativeCapture {
    fn new(options: CaptureOptions) -> Self {
        Self {
            blocked_details: None,
            options,
            frames: 0,
            requested: false,
            screenshot: std::sync::Arc::default(),
            result: None,
        }
    }

    pub(crate) fn from_env() -> Option<Self> {
        let output = std::env::var_os("HYPERCHAD_EGUI_SCREENSHOT")?;
        Some(Self::new(CaptureOptions {
            output: output.into(),
            ready: std::env::var_os("HYPERCHAD_EGUI_READY").map(Into::into),
            required_ids: std::env::var("HYPERCHAD_EGUI_REQUIRED_IDS")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect(),
            max_frames: 120,
            close: std::env::var("HYPERCHAD_EGUI_SCREENSHOT_EXIT").as_deref() == Ok("1"),
        }))
    }

    pub(crate) fn frame(
        &mut self,
        ctx: &egui::Context,
        ready: bool,
        geometry: &BTreeMap<String, egui::Rect>,
    ) {
        self.frames += 1;
        let options = &self.options;
        if self.frames == 1 {
            let paths = std::iter::once(&options.output).chain(options.ready.iter());
            if paths
                .clone()
                .any(|path| std::fs::symlink_metadata(path).is_ok())
            {
                self.result = Some(Err(
                    "capture output or readiness marker already exists".to_owned()
                ));
            }
            if options.required_ids.is_empty() {
                self.result = Some(Err(
                    "capture requires HYPERCHAD_EGUI_REQUIRED_IDS semantic IDs".to_owned(),
                ));
            }
        }
        if self.result.is_some() && self.frames > 1 {
            if options.close {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        if self.result.is_some() {
            // Validation failed before requesting any framebuffer.
        } else if self.requested {
            let screenshot = self.screenshot.lock().unwrap().take();
            if let Some(image) = screenshot {
                self.result = Some(
                    save_capture(&image, &options.output)
                        .map(|()| options.output.clone())
                        .map_err(|error| error.to_string()),
                );
            }
        } else if ready {
            let ready_result = options.ready.as_ref().map_or(Ok(()), |path| {
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(path, b"ready\n")
            });
            match ready_result {
                Ok(()) => {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                        egui::ScreenshotCallback::new({
                            let screenshot = self.screenshot.clone();
                            let ctx = ctx.clone();
                            move |image| {
                                *screenshot.lock().unwrap() = Some(image);
                                ctx.request_repaint();
                            }
                        }),
                    ));
                    self.requested = true;
                }
                Err(error) => self.result = Some(Err(format!("readiness marker: {error}"))),
            }
        }
        if self.result.is_none() && self.frames >= options.max_frames {
            self.result = Some(Err(format!(
                "capture timed out after {} frames (requested={}, geometry={:?}, readiness={:?})",
                self.frames, self.requested, geometry, self.blocked_details
            )));
        }
        if let Some(result) = &self.result {
            if let Err(error) = result {
                if self.requested
                    && let Some(path) = &options.ready
                {
                    let _ = std::fs::remove_file(path);
                }
                let error_path = options.output.with_extension("error.txt");
                if let Some(parent) = error_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(write_error) = std::fs::write(&error_path, error) {
                    eprintln!("capture failure: {error}; error artifact: {write_error}");
                }
            }
            if options.close {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else {
            ctx.request_repaint();
        }
    }
}

impl<C: EguiCalc + Clone + Send + Sync + 'static> eframe::App for FeedbackApp<C> {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        #[cfg(not(feature = "feedback"))]
        let ctx = &ui.ctx().clone();
        #[cfg(feature = "feedback")]
        self.native_frame(ui, frame);
        #[cfg(not(feature = "feedback"))]
        {
            let _ = frame;
            self.frame_with_ui(ctx, Some(ui));
        }
        // eframe emits its own scopes but never marks frame boundaries.
        #[cfg(feature = "profiling")]
        profiling::finish_frame!();
    }
}

#[cfg(feature = "feedback")]
fn observation_control_metadata(container: &Container) -> (Option<String>, bool) {
    use hyperchad_transformer::Element;
    let name = match &container.element {
        Element::Input { name, .. }
        | Element::Select { name, .. }
        | Element::Textarea { name, .. } => name.clone(),
        _ => None,
    };
    let disabled = matches!(
        &container.element,
        Element::Select {
            disabled: Some(true),
            ..
        }
    ) || container
        .data
        .get("disabled")
        .is_some_and(|value| value != "false");
    (name, disabled)
}

#[cfg(feature = "feedback")]
fn observation_dimension(value: f32) -> u32 {
    // Invalid dimensions become zero and are rejected by protocol validation.
    // Parsing the bounded integral representation avoids saturating float casts.
    if !value.is_finite() || !(1.0..=16384.0).contains(&value) {
        return 0;
    }
    format!("{value:.0}").parse().unwrap_or(0)
}

#[cfg(feature = "feedback")]
fn observation_value(
    forms: &FormsAdapter,
    stamp: crate::document::ElementStamp,
    container: &Container,
) -> crate::interaction::ExportValue {
    use hyperchad_transformer::{Element, Input};
    let secret = matches!(
        &container.element,
        Element::Input {
            input: Input::Password { .. } | Input::Hidden { .. } | Input::File,
            ..
        }
    );
    crate::interaction::ExportValue::read(secret, || match forms.current_value(stamp).ok()? {
        crate::events::EventValue::String(value) => Some(value),
        crate::events::EventValue::Bool(value) => Some(value.to_string()),
        crate::events::EventValue::Array(values) => {
            let strings: Vec<_> = values
                .into_iter()
                .filter_map(|value| {
                    if let crate::events::EventValue::String(value) = value {
                        Some(value)
                    } else {
                        None
                    }
                })
                .collect();
            serde_json::to_string(&strings).ok()
        }
        _ => None,
    })
}

#[cfg(feature = "feedback")]
fn observation_text(container: &Container) -> String {
    use hyperchad_transformer::Element;
    // Never serialize controls or their authored values to derive accessible text.
    match &container.element {
        Element::Input { .. } | Element::Select { .. } | Element::Textarea { .. } => String::new(),
        Element::Raw { value } | Element::Text { value } => value.clone(),
        _ => container
            .children
            .iter()
            .map(observation_text)
            .collect::<Vec<_>>()
            .join(" "),
    }
}

async fn load_router_resource(
    router: &hyperchad_router::Router,
    source: &str,
    maximum: usize,
) -> Result<Vec<u8>, String> {
    if !source.starts_with('/') || source.starts_with("//") {
        return Err("asset URL must be an application-local path".to_owned());
    }
    // The query is the route's, not part of its path
    let request =
        hyperchad_router::RouteRequest::from_path(source, hyperchad_router::RequestInfo::default());
    match router
        .navigate(request)
        .await
        .map_err(|error| error.to_string())?
    {
        Some(hyperchad_renderer::Content::Raw { data, .. }) if data.len() <= maximum => {
            Ok(data.to_vec())
        }
        Some(hyperchad_renderer::Content::Raw { .. }) => {
            Err("encoded application image exceeds budget".to_owned())
        }
        _ => Err("application image route did not return raw bytes".to_owned()),
    }
}

fn load_application_resource(
    request: &crate::resources::LoadRequest,
    router: Option<&hyperchad_router::Router>,
) -> Result<Vec<u8>, String> {
    switchy_async::runtime::Builder::new()
        .build()
        .map_err(|error| error.to_string())
        .and_then(|runtime| {
            runtime.block_on(async {
                switchy_async::time::timeout(std::time::Duration::from_secs(30), async {
                    if request.is_cancelled() {
                        return Err("image request cancelled".to_owned());
                    }
                    let router = router.ok_or_else(|| {
                        "application image URL requires installed Router".to_owned()
                    })?;
                    let bytes =
                        load_router_resource(router, &request.source, request.max_encoded_bytes)
                            .await?;
                    if request.is_cancelled() {
                        return Err("image request cancelled".to_owned());
                    }
                    Ok(bytes)
                })
                .await
                .map_err(|_| "application image route timed out".to_owned())?
            })
        })
}

fn service_resource_requests(
    worker: &ResourceWorker,
    completions: &std::sync::Arc<std::sync::Mutex<Vec<crate::resources::LoadCompletion>>>,
    ctx: &egui::Context,
    router: Option<&hyperchad_router::Router>,
) {
    while let Some(request) = worker.try_request() {
        let router = router.cloned();
        let completions = completions.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            use std::io::Read;
            let path = request
                .source
                .strip_prefix("file://")
                .unwrap_or(&request.source);
            let result = if request.source.starts_with('/') {
                load_application_resource(&request, router.as_ref())
            } else if path.starts_with("http://") || path.starts_with("https://") {
                let runtime = switchy_async::runtime::Builder::new().build();
                match runtime {
                    Ok(runtime) => runtime.block_on(async {
                        switchy_async::time::timeout(std::time::Duration::from_secs(30), async {
                            use futures_util::StreamExt;
                            let response = switchy_http::Client::new()
                                .get(path)
                                .send()
                                .await
                                .map_err(|error| error.to_string())?;
                            if !response.status().is_success() {
                                return Err(format!("image HTTP status {}", response.status()));
                            }
                            let mut stream = std::pin::pin!(response.bytes_stream());
                            let mut bytes = Vec::new();
                            while let Some(chunk) = stream.next().await {
                                if request.is_cancelled() {
                                    return Err("image request cancelled".to_owned());
                                }
                                let chunk = chunk.map_err(|error| error.to_string())?;
                                if bytes.len().saturating_add(chunk.len())
                                    > request.max_encoded_bytes
                                {
                                    return Err("encoded image exceeds budget".to_owned());
                                }
                                bytes.extend_from_slice(&chunk);
                            }
                            Ok(bytes)
                        })
                        .await
                        .map_err(|_| "image fetch timed out".to_owned())?
                    }),
                    Err(error) => Err(error.to_string()),
                }
            } else if path.contains("://") {
                Err("unsupported image URL scheme".to_owned())
            } else {
                std::fs::File::open(path)
                    .map_err(|error| error.to_string())
                    .and_then(|file| {
                        let limit = u64::try_from(request.max_encoded_bytes)
                            .map_err(|error| error.to_string())?;
                        let mut bytes = Vec::new();
                        file.take(limit.saturating_add(1))
                            .read_to_end(&mut bytes)
                            .map_err(|error| error.to_string())?;
                        if bytes.len() > request.max_encoded_bytes {
                            return Err("encoded image exceeds budget".to_owned());
                        }
                        Ok(bytes)
                    })
            };
            if request.is_cancelled() {
                return;
            }
            let completion = match result {
                Ok(bytes) => request.decode(&bytes),
                Err(error) => request.fail(error),
            };
            completions.lock().unwrap().push(completion);
            ctx.request_repaint();
        });
    }
}

fn save_capture(image: &egui::ColorImage, path: &std::path::Path) -> Result<(), image::ImageError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let bytes: Vec<u8> = image
        .pixels
        .iter()
        .flat_map(egui::Color32::to_array)
        .collect();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let width = u32::try_from(image.size[0]).map_err(std::io::Error::other)?;
    let height = u32::try_from(image.size[1]).map_err(std::io::Error::other)?;
    let buffer = image::RgbaImage::from_raw(width, height, bytes)
        .ok_or_else(|| std::io::Error::other("invalid screenshot dimensions"))?;
    let result =
        image::DynamicImage::ImageRgba8(buffer).write_to(&mut file, image::ImageFormat::Png);
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

const fn log_level(level: hyperchad_actions::handler::LogLevel) -> log::Level {
    use hyperchad_actions::handler::LogLevel;
    match level {
        LogLevel::Error => log::Level::Error,
        LogLevel::Warn => log::Level::Warn,
        LogLevel::Info => log::Level::Info,
        LogLevel::Debug => log::Level::Debug,
        LogLevel::Trace => log::Level::Trace,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct NoLayout;
    impl hyperchad_transformer::layout::Calc for NoLayout {
        fn try_calc(
            &self,
            _: &mut Container,
        ) -> Result<bool, hyperchad_transformer::layout::LayoutError> {
            Ok(false)
        }
        fn calc(&self, _: &mut Container) -> bool {
            false
        }
    }
    impl EguiCalc for NoLayout {
        fn with_context(self, _: egui::Context) -> Self {
            self
        }
    }

    #[test]
    fn frame_admits_hidden_load_after_geometry_without_revealing_distant_nodes() {
        use crate::routing::Routing;
        use hyperchad_transformer::models::{Route, Selector, SwapStrategy};
        use std::future::Future;
        let route = |trigger: &str| {
            Some(Route::Get {
                route: "/generic-fragment".into(),
                trigger: Some(trigger.into()),
                target: Selector::SelfTarget,
                strategy: SwapStrategy::This,
            })
        };
        let root = Container {
            id: 1,
            calculated_width: Some(400.0),
            calculated_height: Some(1200.0),
            children: vec![
                Container {
                    id: 2,
                    hidden: Some(true),
                    route: route("load"),
                    ..Container::default()
                },
                Container {
                    id: 3,
                    calculated_x: Some(0.0),
                    calculated_y: Some(1000.0),
                    calculated_width: Some(100.0),
                    calculated_height: Some(20.0),
                    route: route("revealed"),
                    ..Container::default()
                },
            ],
            ..Container::default()
        };
        let mut host = FeedbackApp::new(root, NoLayout);
        let (routing, worker) = Routing::new(8, 65536, std::sync::Arc::new(|| {})).unwrap();
        host.routing = Some(routing);
        let ctx = egui::Context::default();
        for _ in 0..2 {
            let _ = {
                let mut output = ctx.run_pass(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(400.0, 300.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| host.frame(ctx),
                );
                output.textures_delta.clear();
                output
            };
        }
        assert!(
            host.app.diagnostics.is_empty(),
            "{:?}",
            host.app.diagnostics
        );
        // The FIFO worker receives exactly the hidden load. If the second frame
        // duplicated it or the offscreen sentinel drained, the handler count grows.
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = seen.clone();
        let router = hyperchad_router::Router::new().with_route("/generic-fragment", move |_| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { hyperchad_renderer::View::default() }
        });
        let mut work = std::pin::pin!(worker.run(router));
        assert!(
            work.as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn scene_image_membership_excludes_hidden_clipped_and_transparent_but_not_missing_source() {
        use hyperchad_transformer::models::Visibility;
        fn image(id: usize, x: f32) -> Container {
            Container {
                id,
                calculated_x: Some(x),
                calculated_y: Some(0.0),
                calculated_width: Some(20.0),
                calculated_height: Some(20.0),
                element: hyperchad_transformer::Element::Image {
                    source: None,
                    alt: None,
                    fit: None,
                    source_set: None,
                    sizes: None,
                    loading: None,
                    placeholder: None,
                },
                ..Container::default()
            }
        }
        let mut hidden = image(3, 0.0);
        hidden.visibility = Some(Visibility::Hidden);
        let mut transparent = Container {
            id: 4,
            calculated_x: Some(0.0),
            calculated_y: Some(0.0),
            calculated_width: Some(30.0),
            calculated_height: Some(30.0),
            calculated_opacity: Some(0.0),
            children: vec![image(5, 0.0)],
            ..Container::default()
        };
        transparent.opacity = Some(0.0.into());
        let root = Container {
            id: 1,
            str_id: Some("root".to_owned()),
            calculated_width: Some(100.0),
            calculated_height: Some(100.0),
            children: vec![image(2, 0.0), hidden, transparent, image(6, 200.0)],
            ..Container::default()
        };
        let ctx = egui::Context::default();
        let mut host = FeedbackApp::new(root, NoLayout);
        let _ = {
            let mut output = ctx.run_pass(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(100.0, 100.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    host.frame(ctx);
                },
            );
            output.textures_delta.clear();
            output
        };
        let members = host.app.scene_images(&host.painter);
        assert_eq!(members.len(), 1);
        assert_eq!(host.app.document().get(members[0].key).unwrap().id, 2);
        let scene = host.previous_scene.as_ref().unwrap();
        assert!(!scene.is_ready());
        assert_eq!(scene.failed.len(), 1, "visible missing source is a failure");
        assert_eq!(
            host.painter.resources_mut().snapshot().entries.len(),
            4,
            "excluded entries remain observable"
        );
    }

    #[cfg(feature = "feedback")]
    #[test]
    fn observation_reports_current_generation_and_redacts_password_before_export() {
        use hyperchad_transformer::{Element, Input};
        let root = Container {
            id: 1,
            calculated_width: Some(100.0),
            calculated_height: Some(100.0),
            children: vec![Container {
                id: 2,
                str_id: Some("password".into()),
                element: Element::Input {
                    input: Input::Password {
                        value: Some("DO_NOT_EXPORT".into()),
                        placeholder: None,
                    },
                    name: Some("password".into()),
                    autofocus: None,
                },
                calculated_width: Some(80.0),
                calculated_height: Some(20.0),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut host = FeedbackApp::new(root, NoLayout);
        let ctx = egui::Context::default();
        let _ = {
            let mut output = ctx.run_pass(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(100.0, 100.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    host.frame(ctx);
                    let state = host.observation_state(ctx, 123);
                    assert_eq!(state.window_id, 123);
                    let password = state
                        .nodes
                        .values()
                        .find(|node| node.id.as_deref() == Some("password"))
                        .unwrap();
                    assert_eq!(password.value, crate::interaction::ExportValue::default());
                    assert!(password.parent.is_some());
                    assert!(
                        !serde_json::to_string(&state)
                            .unwrap()
                            .contains("DO_NOT_EXPORT")
                    );
                },
            );
            output.textures_delta.clear();
            output
        };
    }

    #[cfg(feature = "feedback")]
    #[test]
    fn observation_snapshot_preserves_raw_text_and_nested_literal_unicode() {
        use hyperchad_transformer::Element;
        let leaf = |id, element| Container {
            id,
            str_id: Some(format!("text-{id}")),
            element,
            calculated_width: Some(80.0),
            calculated_height: Some(20.0),
            ..Default::default()
        };
        let root = Container {
            id: 1,
            str_id: Some("root".into()),
            calculated_width: Some(100.0),
            calculated_height: Some(100.0),
            children: vec![
                leaf(
                    2,
                    Element::Raw {
                        value: "Raw <>& café".into(),
                    },
                ),
                Container {
                    id: 3,
                    str_id: Some("nested".into()),
                    children: vec![leaf(
                        4,
                        Element::Text {
                            value: "Text <>& 音楽 🎵".into(),
                        },
                    )],
                    calculated_width: Some(80.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut host = FeedbackApp::new(root, NoLayout);
        let ctx = egui::Context::default();
        let _ = {
            let mut output = ctx.run_pass(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(100.0, 100.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    host.frame(ctx);
                    let state = host.observation_state(ctx, 123);
                    let text = |id| {
                        state
                            .nodes
                            .values()
                            .find(|node| node.id.as_deref() == Some(id))
                            .unwrap()
                            .text
                            .as_str()
                    };
                    assert_eq!(text("text-2"), "Raw <>& café");
                    assert_eq!(text("text-4"), "Text <>& 音楽 🎵");
                    assert_eq!(text("nested"), "Text <>& 音楽 🎵");
                    assert_eq!(text("root"), "Raw <>& café Text <>& 音楽 🎵");
                },
            );
            output.textures_delta.clear();
            output
        };
    }

    #[test]
    fn raw_asset_routes_get_the_query_of_their_url() {
        let router = hyperchad_router::Router::new().with_route("/qr", |req| async move {
            hyperchad_renderer::Content::Raw {
                data: req
                    .query
                    .get("text")
                    .cloned()
                    .unwrap_or_default()
                    .into_bytes()
                    .into(),
                content_type: "image/svg+xml".to_owned(),
            }
        });
        let runtime = switchy_async::runtime::Builder::new().build().unwrap();
        runtime.block_on(async {
            assert_eq!(
                load_router_resource(&router, "/qr?text=a%20b", 64)
                    .await
                    .unwrap(),
                b"a b"
            );
        });
    }

    #[test]
    fn registered_raw_asset_routes_resolve_without_filesystem_fallback() {
        let router = hyperchad_router::Router::new()
            .with_route("/public/img/test.svg", |_| async {
                hyperchad_renderer::Content::Raw {
                    data: b"<svg/>".as_slice().into(),
                    content_type: "image/svg+xml".to_owned(),
                }
            })
            .with_route("/not-image", |_| async {
                hyperchad_renderer::View::default()
            });
        let runtime = switchy_async::runtime::Builder::new().build().unwrap();
        runtime.block_on(async {
            assert_eq!(
                load_router_resource(&router, "/public/img/test.svg", 64)
                    .await
                    .unwrap(),
                b"<svg/>"
            );
            assert!(
                load_router_resource(&router, "/public/img/test.svg", 1)
                    .await
                    .is_err()
            );
            assert!(
                load_router_resource(&router, "/not-image", 64)
                    .await
                    .is_err()
            );
            assert!(
                load_router_resource(&router, "/unregistered", 64)
                    .await
                    .is_err()
            );
            assert!(
                load_router_resource(&router, "//external/image", 64)
                    .await
                    .is_err()
            );
        });
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "explicit end-to-end FIFO setup and assertions kept together for auditability"
    )]
    fn canvas_commands_surround_completion_at_real_mailbox_boundary() {
        use crate::{
            canvas::CanvasCommand,
            routing::{RequestContext, Routing},
            runtime::DocumentCommand,
        };
        use hyperchad_renderer::{
            View,
            canvas::{CanvasAction, CanvasUpdate},
        };
        use hyperchad_transformer::models::{Selector, SwapStrategy};
        use std::future::Future;
        let ctx = egui::Context::default();
        let canvas = Container {
            id: 2,
            str_id: Some("drawing".to_owned()),
            calculated_x: Some(0.0),
            calculated_y: Some(0.0),
            element: hyperchad_transformer::Element::Canvas,
            calculated_width: Some(32.0),
            calculated_height: Some(32.0),
            ..Container::default()
        };
        let mut host = FeedbackApp::new(
            Container {
                id: 1,
                children: vec![canvas.clone()],
                calculated_width: Some(100.0),
                calculated_height: Some(100.0),
                ..Container::default()
            },
            NoLayout,
        );
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        let source = host
            .app
            .document()
            .stamp(host.app.document().root_keys()[0])
            .unwrap();
        let canvas_key = host
            .app
            .document()
            .select(&Selector::Id("drawing".into()), None)[0];
        let canvas_stamp = host.app.document().stamp(canvas_key).unwrap();
        let (mut routing, worker) = Routing::new(8, 65536, std::sync::Arc::new(|| {})).unwrap();
        routing
            .submit(
                host.app.document_mut(),
                RequestContext::get(
                    source,
                    "/replace",
                    Selector::Id("drawing".into()),
                    SwapStrategy::This,
                )
                .unwrap(),
            )
            .unwrap();
        let router = hyperchad_router::Router::new().with_route("/replace", move |_| {
            let canvas = canvas.clone();
            async move {
                View::from(Container {
                    id: 3,
                    children: vec![canvas],
                    ..Container::default()
                })
            }
        });
        let mut work = std::pin::pin!(worker.run(router));
        assert!(
            work.as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        let prepared = routing.try_take().unwrap();
        host.routing = Some(routing);
        let update = || {
            DocumentCommand::Canvas(CanvasCommand::Stamped {
                stamp: canvas_stamp,
                update: CanvasUpdate {
                    target: "drawing".to_owned(),
                    canvas_actions: vec![CanvasAction::Clear],
                },
            })
        };
        let handle = host.app.handle();
        handle.submit(update()).unwrap();
        handle
            .submit(DocumentCommand::RouteCompletion(prepared))
            .unwrap();
        handle.submit(update()).unwrap();
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        assert!(
            host.app.diagnostics.is_empty(),
            "preceding canvas accepted: {:?}",
            host.app.diagnostics
        );
        assert!(!host.app.document().is_current(canvas_stamp));
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        assert_eq!(
            host.app.diagnostics.len(),
            1,
            "only following stale canvas rejected: {:?}",
            host.app.diagnostics
        );
        assert!(host.app.diagnostics[0].contains("stale"));
    }

    fn complete_navigation_for_test(
        view: hyperchad_renderer::View,
        stale: bool,
        failed: bool,
    ) -> FeedbackApp<NoLayout> {
        use crate::routing::{RequestContext, Routing, Trigger};
        use hyperchad_transformer::models::{Selector, SwapStrategy};
        use std::future::Future;
        let ctx = egui::Context::default();
        let mut host = FeedbackApp::new(
            Container {
                id: 1,
                ..Default::default()
            },
            NoLayout,
        );
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| host.frame(ctx));
            output.textures_delta.clear();
            output
        };
        let source = host
            .app
            .document()
            .stamp(host.app.document().root_keys()[0])
            .unwrap();
        let (mut routing, worker) = Routing::new(2, 1024, std::sync::Arc::new(|| {})).unwrap();
        let mut request = RequestContext::get(
            source,
            "/settings",
            Selector::SelfTarget,
            SwapStrategy::This,
        )
        .unwrap();
        request.trigger = Trigger::Navigation;
        routing.submit(host.app.document_mut(), request).unwrap();
        let router = hyperchad_router::Router::new().with_route(
            if failed { "/other" } else { "/settings" },
            move |_| {
                let view = view.clone();
                async move { view }
            },
        );
        let mut work = std::pin::pin!(worker.run(router));
        assert!(
            work.as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        host.app.route_boundary = routing.try_take();
        assert!(host.app.route_boundary.is_some());
        if stale {
            host.app
                .document_mut()
                .apply_view(
                    hyperchad_renderer::View::from(Container {
                        id: 8,
                        ..Default::default()
                    }),
                    crate::document::ViewOrigin::Navigation,
                )
                .unwrap();
        }
        host.routing = Some(routing);
        host.poll_routes(&ctx);
        host
    }

    #[test]
    fn history_steps_from_the_pending_entry_and_truncates_forward_entries() {
        let mut history = History::default();
        assert_eq!(history.step(-1), None);
        history.commit("/", "/a".into(), false);
        history.commit("/a", "/b?page=2".into(), false);
        assert_eq!(history.entries, ["/", "/a", "/b?page=2"]);
        assert_eq!(history.step(1), None);

        // Two backs before the first completes go back two entries.
        let (index, url) = history.step(-1).unwrap();
        assert_eq!(url, "/a");
        history.pending = Some(index);
        let (index, url) = history.step(-1).unwrap();
        assert_eq!(url, "/");
        history.pending = Some(index);
        history.commit("/b", "/".into(), true);
        assert_eq!(history.index, 0);
        assert_eq!(history.step(1).unwrap().1, "/a");

        // A new navigation from there drops the forward entries.
        history.commit("/", "/c".into(), false);
        assert_eq!(history.entries, ["/", "/c"]);
        assert_eq!(history.step(1), None);

        for index in 0..MAX_HISTORY {
            history.commit("/", format!("/{index}"), false);
        }
        assert_eq!(history.entries.len(), MAX_HISTORY);
        assert_eq!(history.index, MAX_HISTORY - 1);
    }

    #[test]
    fn navigation_route_changes_only_after_primary_commit() {
        let view = hyperchad_renderer::View::from(Container {
            id: 9,
            ..Default::default()
        });
        let committed = complete_navigation_for_test(view.clone(), false, false);
        assert_eq!(committed.current_url, "/settings");
        assert_eq!(
            committed
                .app
                .document()
                .get(committed.app.document().root_keys()[0])
                .unwrap()
                .id,
            9
        );
        let stale = complete_navigation_for_test(view, true, false);
        assert_eq!(stale.current_url, "/");
        let failed = complete_navigation_for_test(hyperchad_renderer::View::default(), false, true);
        assert_eq!(failed.current_url, "/");
        assert_ne!(failed.app.diagnostics.len(), 0);
        let fragment_only =
            complete_navigation_for_test(hyperchad_renderer::View::default(), false, false);
        assert_eq!(fragment_only.current_url, "/");
    }

    #[test]
    fn composite_navigation_commits_primary_despite_missing_fragment_diagnostic() {
        let view = hyperchad_renderer::View {
            primary: Some(Container {
                id: 9,
                str_id: Some("new-target".into()),
                ..Default::default()
            }),
            fragments: vec![hyperchad_renderer::ReplaceContainer {
                selector: hyperchad_transformer::models::Selector::Id("new-target".into()),
                container: Container {
                    id: 10,
                    ..Default::default()
                },
            }],
            ..Default::default()
        };
        let host = complete_navigation_for_test(view, false, false);
        assert_eq!(host.current_url, "/settings");
    }

    #[test]
    fn terminal_dispatch_failure_cancels_response_and_consumes_boundary_once() {
        use crate::routing::{RequestContext, Routing};
        use hyperchad_transformer::models::{Selector, SwapStrategy};
        use std::future::Future;
        let ctx = egui::Context::default();
        let mut host = FeedbackApp::new(
            Container {
                id: 1,
                calculated_width: Some(100.0),
                calculated_height: Some(100.0),
                ..Container::default()
            },
            NoLayout,
        );
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| host.frame(ctx));
            output.textures_delta.clear();
            output
        };
        let source = host
            .app
            .document()
            .stamp(host.app.document().root_keys()[0])
            .unwrap();
        let (mut routing, worker) = Routing::new(1, 65536, std::sync::Arc::new(|| {})).unwrap();
        routing
            .submit(
                host.app.document_mut(),
                RequestContext::get(source, "/result", Selector::SelfTarget, SwapStrategy::This)
                    .unwrap(),
            )
            .unwrap();
        let router = hyperchad_router::Router::new().with_route("/result", |_| async {
            hyperchad_renderer::View::from(Container {
                id: 9,
                ..Container::default()
            })
        });
        let mut work = std::pin::pin!(worker.run(router));
        assert!(
            work.as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        host.app.route_boundary = routing.try_take();
        host.routing = Some(routing);
        host.app.reset_event_router_for_test();
        host.poll_routes(&ctx);
        assert!(host.app.route_boundary.is_none());
        assert_eq!(
            host.app
                .document()
                .get(host.app.document().root_keys()[0])
                .unwrap()
                .id,
            1
        );
        assert_eq!(
            host.app.response_effects,
            [] as [hyperchad_renderer::ResponseMetadata; 0]
        );
        assert_ne!(host.app.diagnostics, [] as [String; 0]);
        let count = host.app.diagnostics.len();
        host.poll_routes(&ctx);
        assert_eq!(host.app.diagnostics.len(), count);
        let source = host
            .app
            .document()
            .stamp(host.app.document().root_keys()[0])
            .unwrap();
        let mut routing = host.routing.take().unwrap();
        assert!(
            routing
                .prepare(
                    host.app.document_mut(),
                    RequestContext::get(
                        source,
                        "/result",
                        Selector::SelfTarget,
                        SwapStrategy::This
                    )
                    .unwrap()
                )
                .is_ok()
        );
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "explicit replacement and ticket lifecycle regression kept in admission order"
    )]
    fn partial_replacement_before_completion_emits_abort_not_success() {
        use crate::{
            document::ViewOrigin,
            routing::{RequestContext, Routing},
            runtime::DocumentCommand,
        };
        use hyperchad_actions::{Action, ActionTrigger, ActionType};
        use hyperchad_renderer::View;
        use hyperchad_transformer::models::{Selector, SwapStrategy};
        use std::future::Future;
        let ctx = egui::Context::default();
        let target = Container {
            id: 2,
            str_id: Some("target".to_owned()),
            calculated_x: Some(0.0),
            calculated_y: Some(0.0),
            calculated_width: Some(20.0),
            calculated_height: Some(20.0),
            ..Container::default()
        };
        let mut host = FeedbackApp::new(
            Container {
                id: 1,
                children: vec![
                    target,
                    Container {
                        id: 5,
                        str_id: Some("request-source".to_owned()),
                        calculated_x: Some(30.0),
                        calculated_y: Some(0.0),
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        actions: [
                            (ActionTrigger::HttpRequestAbort, "abort"),
                            (ActionTrigger::HttpRequestSuccess, "success"),
                            (ActionTrigger::HttpAfterRequest, "after"),
                        ]
                        .into_iter()
                        .map(|(trigger, name)| Action {
                            trigger,
                            effect: ActionType::Custom {
                                action: name.to_owned(),
                            }
                            .into(),
                        })
                        .collect(),
                        ..Container::default()
                    },
                ],
                actions: [
                    (ActionTrigger::HttpRequestAbort, "abort"),
                    (ActionTrigger::HttpRequestSuccess, "success"),
                    (ActionTrigger::HttpAfterRequest, "after"),
                ]
                .into_iter()
                .map(|(trigger, name)| Action {
                    trigger,
                    effect: ActionType::Custom {
                        action: name.to_owned(),
                    }
                    .into(),
                })
                .collect(),
                calculated_width: Some(100.0),
                calculated_height: Some(100.0),
                ..Container::default()
            },
            NoLayout,
        );
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        let source = host
            .app
            .document()
            .stamp(
                host.app
                    .document()
                    .select(&Selector::Id("request-source".into()), None)[0],
            )
            .unwrap();
        let (mut routing, worker) = Routing::new(8, 65536, std::sync::Arc::new(|| {})).unwrap();
        routing
            .submit(
                host.app.document_mut(),
                RequestContext::get(
                    source,
                    "/late",
                    Selector::Id("target".into()),
                    SwapStrategy::This,
                )
                .unwrap(),
            )
            .unwrap();
        let router = hyperchad_router::Router::new().with_route("/late", |_| async {
            View::from(Container {
                id: 4,
                str_id: Some("late".into()),
                ..Container::default()
            })
        });
        let mut work = std::pin::pin!(worker.run(router));
        assert!(
            work.as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        let prepared = routing.try_take().unwrap();
        host.routing = Some(routing);
        let handle = host.app.handle();
        handle
            .submit(DocumentCommand::Apply {
                view: View::from(Container {
                    id: 6,
                    children: vec![Container {
                        id: 3,
                        str_id: Some("replacement".into()),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        ..Container::default()
                    }],
                    ..Container::default()
                }),
                origin: ViewOrigin::Element {
                    source: source.key,
                    target: Selector::Id("target".into()),
                    strategy: SwapStrategy::This,
                },
            })
            .unwrap();
        handle
            .submit(DocumentCommand::RouteCompletion(prepared))
            .unwrap();
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        assert_eq!(
            host.drain_actions(),
            vec![("after".to_owned(), None), ("abort".to_owned(), None)],
            "diagnostics={:?}, source_current={}",
            host.app.diagnostics,
            host.app.document().is_current(source)
        );
        assert_eq!(
            host.app
                .document()
                .select(&Selector::Id("replacement".into()), None)
                .len(),
            1
        );
        assert_eq!(
            host.app
                .document()
                .select(&Selector::Id("late".into()), None),
            []
        );
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        assert_eq!(host.drain_actions(), []);
    }

    #[test]
    fn explicit_capture_configuration_does_not_leak_into_headless_hosts() {
        let plain = FeedbackApp::new(Container::default(), NoLayout);
        assert!(plain.capture.is_none());
        let configured = plain.with_capture(CaptureOptions {
            output: PathBuf::from("explicit.png"),
            ready: Some(PathBuf::from("explicit.ready")),
            required_ids: vec!["root".to_owned()],
            max_frames: 7,
            close: false,
        });
        let capture = configured.capture.as_ref().unwrap();
        assert_eq!(capture.options.output, PathBuf::from("explicit.png"));
        assert_eq!(capture.options.max_frames, 7);
        assert!(!capture.options.close);
        assert!(
            FeedbackApp::new(Container::default(), NoLayout)
                .capture
                .is_none()
        );
    }

    #[test]
    fn fifo_completion_cannot_overtake_admitted_navigation() {
        use crate::{
            document::ViewOrigin,
            routing::{RequestContext, Routing},
            runtime::DocumentCommand,
        };
        use hyperchad_transformer::models::{Selector, SwapStrategy};
        use std::future::Future;
        let ctx = egui::Context::default();
        let root = Container {
            id: 1,
            str_id: Some("old".to_owned()),
            calculated_width: Some(100.0),
            calculated_height: Some(100.0),
            ..Container::default()
        };
        let mut host = FeedbackApp::new(root, NoLayout);
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        let source = host
            .app
            .document()
            .stamp(host.app.document().root_keys()[0])
            .unwrap();
        let (mut routing, worker) = Routing::new(8, 65536, std::sync::Arc::new(|| {})).unwrap();
        routing
            .submit(
                host.app.document_mut(),
                RequestContext::get(source, "/result", Selector::SelfTarget, SwapStrategy::This)
                    .unwrap(),
            )
            .unwrap();
        let router = hyperchad_router::Router::new().with_route("/result", |_| async {
            hyperchad_renderer::View::from(Container {
                id: 3,
                str_id: Some("must-not-apply".to_owned()),
                ..Container::default()
            })
        });
        let mut work = std::pin::pin!(worker.run(router));
        assert!(
            work.as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        host.routing = Some(routing);
        host.app
            .handle()
            .submit(DocumentCommand::Apply {
                view: hyperchad_renderer::View::from(Container {
                    id: 2,
                    str_id: Some("new-navigation".to_owned()),
                    calculated_width: Some(100.0),
                    calculated_height: Some(100.0),
                    ..Container::default()
                }),
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        assert_eq!(
            host.app.document().roots()[0].str_id.as_deref(),
            Some("new-navigation")
        );
        assert!(host.app.route_boundary.is_none());
        assert!(
            host.app
                .diagnostics
                .iter()
                .all(|message| !message.contains("geometry")),
            "{:?}",
            host.app.diagnostics
        );
    }

    #[test]
    fn two_ready_completions_yield_separate_projected_frames() {
        use crate::routing::{RequestContext, Routing};
        use hyperchad_actions::{Action, ActionTrigger, ActionType};
        use hyperchad_transformer::models::{Selector, SwapStrategy};
        use std::future::Future;
        let ctx = egui::Context::default();
        let mut host = FeedbackApp::new(
            Container {
                id: 1,
                actions: [
                    ActionTrigger::HttpAfterRequest,
                    ActionTrigger::HttpRequestSuccess,
                ]
                .into_iter()
                .map(|trigger| Action {
                    trigger,
                    effect: ActionType::Custom {
                        action: "terminal".to_owned(),
                    }
                    .into(),
                })
                .collect(),
                calculated_width: Some(100.0),
                calculated_height: Some(100.0),
                ..Container::default()
            },
            NoLayout,
        );
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        let source = host
            .app
            .document()
            .stamp(host.app.document().root_keys()[0])
            .unwrap();
        let (mut routing, worker) = Routing::new(8, 65536, std::sync::Arc::new(|| {})).unwrap();
        for scope in ["first", "second"] {
            let mut request =
                RequestContext::get(source, "/result", Selector::SelfTarget, SwapStrategy::None)
                    .unwrap();
            request.scope = scope.to_owned();
            routing.submit(host.app.document_mut(), request).unwrap();
        }
        let router = hyperchad_router::Router::new().with_route("/result", |_| async {
            hyperchad_renderer::View {
                primary: None,
                ..Default::default()
            }
        });
        let mut work = std::pin::pin!(worker.run(router));
        assert!(
            work.as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
        host.routing = Some(routing);
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        assert!(host.app.route_boundary.is_none());
        assert!(
            host.app.geometry().is_none(),
            "first mutation invalidates projection"
        );
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        assert!(host.app.route_boundary.is_none());
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                host.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        assert_eq!(
            host.drain_actions(),
            vec![("terminal".to_owned(), None); 4],
            "two terminal phases exactly once for each completion"
        );
        assert!(host.app.geometry().is_some());
        assert!(
            host.app.diagnostics.is_empty(),
            "{:?}",
            host.app.diagnostics
        );
    }

    #[test]
    fn integrated_native_focus_selection_and_blur_use_forms_identity() {
        use crate::backend::FramePainter;
        let ctx = egui::Context::default();
        let node = Container {
            str_id: Some("editor".to_owned()),
            element: hyperchad_transformer::Element::Input {
                input: hyperchad_transformer::Input::Text {
                    value: Some("Aλ界".to_owned()),
                    placeholder: None,
                },
                name: None,
                autofocus: None,
            },
            calculated_width: Some(200.0),
            calculated_height: Some(32.0),
            ..Container::default()
        };
        let mut app = FeedbackApp::new(node, NoLayout);
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320.0, 100.0),
            )),
            focused: true,
            ..Default::default()
        };
        let _ = {
            let mut output = ctx.run_pass(input(), |ctx| {
                app.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        let key = app.app.document().root_keys()[0];
        let stamp = app.app.document().stamp(key).unwrap();
        let id = app.painter.forms_mut().focus_id(stamp).unwrap();
        FramePainter::focus(&mut app.painter, &ctx, stamp).unwrap();
        FramePainter::select_all(&mut app.painter, &ctx, stamp).unwrap();
        assert_eq!(ctx.memory(egui::Memory::focused), Some(id));
        let state = egui::text_edit::TextEditState::load(&ctx, id).unwrap();
        let range = state.cursor.char_range().unwrap();
        assert_eq!(range.sorted_cursors()[0].index, egui::text::CharIndex(0));
        assert_eq!(range.sorted_cursors()[1].index, egui::text::CharIndex(3));
        let _ = {
            let mut output = ctx.run_pass(input(), |ctx| {
                app.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        assert_eq!(ctx.memory(egui::Memory::focused), Some(id));
        FramePainter::blur(&mut app.painter, &ctx, stamp).unwrap();
        assert_ne!(ctx.memory(egui::Memory::focused), Some(id));
        let _ = {
            let mut output = ctx.run_pass(input(), |ctx| {
                app.frame(ctx);
            });
            output.textures_delta.clear();
            output
        };
        assert_ne!(ctx.memory(egui::Memory::focused), Some(id));
    }

    #[test]
    fn production_image_jobs_and_required_geometry_gate_readiness() {
        let ctx = egui::Context::default();
        let mut app = FeedbackApp::new(Container::default(), NoLayout);
        app.stable = true;
        app.previous_geometry.insert(
            "required".to_owned(),
            egui::Rect::from_min_size(egui::pos2(1.0, 1.0), egui::vec2(10.0, 10.0)),
        );
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                assert!(!app.ready(ctx, &["absent".to_owned()]));
                assert!(!app.ready(ctx, &[]));
                // Cache readiness is covered by K's generation-checked resource tests.
                app.resources_ready = false;
                assert!(!app.ready(ctx, &["required".to_owned()]));
                app.resources_ready = true;
                assert!(!app.ready(ctx, &["required".to_owned()])); // no calculated snapshot installed
            });
            output.textures_delta.clear();
            output
        };
    }
}
