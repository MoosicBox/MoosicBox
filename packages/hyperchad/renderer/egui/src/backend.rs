//! The native frame core: UI-owned document, bounded mailbox and one geometry projection.
//!
//! [`EguiRenderer`] and [`EguiRenderRunner`] are re-exported from the crate root.

use std::collections::BTreeMap;

use eframe::egui::{self, Response};
use hyperchad_transformer::{Container, OverrideEnv};

use crate::{
    document::{Document, ElementKey, ElementStamp, MutationSummary},
    geometry::{GeometrySnapshot, GeometryViewport, NodeGeometry},
    layout::{EguiCalc, calculate_layout},
    runtime::{DocumentHandle, DocumentInbox, document_channel},
};

/// Select from this crate's renderer features, independent of dependency feature
/// unification. Glow is always compiled, so it is the renderer unless `wgpu` is
/// enabled, matching eframe's default preference for Wgpu.
const fn native_renderer() -> eframe::Renderer {
    #[cfg(feature = "wgpu")]
    {
        eframe::Renderer::Wgpu
    }
    #[cfg(not(feature = "wgpu"))]
    {
        eframe::Renderer::Glow
    }
}

/// Persistent native facts only; widgets remain the sole text/IME editors.
#[derive(Default)]
struct NativeKeyboardState {
    composing: bool,
}

impl NativeKeyboardState {
    const fn observe(&mut self, event: &egui::Event) {
        match event {
            egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                self.composing = !text.is_empty();
            }
            egui::Event::Ime(egui::ImeEvent::Commit(_)) | egui::Event::WindowFocused(false) => {
                self.composing = false;
            }
            _ => {}
        }
    }

    /// A composition can't outlive the input method. When no text field holds
    /// it (egui's `PlatformOutput::ime` is `None`), the integration disables
    /// the IME and the composition ends, often with no terminal event: a field
    /// that loses focus mid-composition keeps its preedit text, and X11's XIM
    /// sends neither a commit nor an empty preedit. Without this, every later
    /// key press would count as composing and reach no listener.
    const fn release(&mut self, ime_allowed: bool) {
        if !ime_allowed {
            self.composing = false;
        }
    }

    fn key(
        &self,
        event: &egui::Event,
        editing_consumed: bool,
    ) -> Option<crate::events::KeyboardEvent> {
        let egui::Event::Key {
            key,
            physical_key,
            pressed,
            repeat,
            modifiers,
        } = event
        else {
            return None;
        };
        Some(crate::events::KeyboardEvent {
            key: logical_key(*key, *modifiers),
            code: physical_key.and_then(physical_code).map(str::to_owned),
            pressed: *pressed,
            repeat: *repeat,
            modifiers: native_modifiers(*modifiers),
            composing: self.composing,
            editing_consumed,
        })
    }
}

/// The native runtime's modifier state for egui's.
const fn native_modifiers(modifiers: egui::Modifiers) -> crate::events::Modifiers {
    crate::events::Modifiers {
        alt: modifiers.alt,
        ctrl: modifiers.ctrl,
        shift: modifiers.shift,
        mac_cmd: modifiers.mac_cmd,
        command: modifiers.command,
    }
}

/// The native runtime's pointer button for egui's.
const fn native_pointer_button(button: egui::PointerButton) -> crate::events::PointerButton {
    match button {
        egui::PointerButton::Primary => crate::events::PointerButton::Primary,
        egui::PointerButton::Secondary => crate::events::PointerButton::Secondary,
        egui::PointerButton::Middle => crate::events::PointerButton::Middle,
        egui::PointerButton::Extra1 => crate::events::PointerButton::Extra1,
        egui::PointerButton::Extra2 => crate::events::PointerButton::Extra2,
    }
}

/// The browser's `KeyboardEvent.key` for an egui key, so authored comparisons
/// such as `get_event_value() == Key::Slash` see the same names as in HTML.
/// egui keys are case-insensitive: Shift selects the uppercase letter, the way
/// `event.key` reports it.
fn logical_key(key: egui::Key, modifiers: egui::Modifiers) -> String {
    use egui::Key;
    let name = match key {
        Key::ArrowDown => "ArrowDown",
        Key::ArrowUp => "ArrowUp",
        Key::ArrowLeft => "ArrowLeft",
        Key::ArrowRight => "ArrowRight",
        Key::Space => " ",
        Key::Colon => ":",
        Key::Comma => ",",
        Key::Backslash => "\\",
        Key::Slash => "/",
        Key::Pipe => "|",
        Key::Questionmark => "?",
        Key::Exclamationmark => "!",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::OpenCurlyBracket => "{",
        Key::CloseCurlyBracket => "}",
        Key::Backtick => "`",
        Key::Minus => "-",
        Key::Period => ".",
        Key::Plus => "+",
        Key::Equals => "=",
        Key::Semicolon => ";",
        Key::Quote => "'",
        key => {
            let name = key.name();
            // Letters are the only single-character names egui reports in uppercase.
            let letter = name.len() == 1 && name.as_bytes()[0].is_ascii_uppercase();
            return if letter && !modifiers.shift {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
        }
    };
    name.to_owned()
}

/// egui collapses numpad/main-row digits, Enter and punctuation. Do not invent
/// DOM physical codes for those ambiguous variants or infer from the logical key.
const fn physical_code(key: egui::Key) -> Option<&'static str> {
    use egui::Key;
    Some(match key {
        Key::A => "KeyA",
        Key::B => "KeyB",
        Key::C => "KeyC",
        Key::D => "KeyD",
        Key::E => "KeyE",
        Key::F => "KeyF",
        Key::G => "KeyG",
        Key::H => "KeyH",
        Key::I => "KeyI",
        Key::J => "KeyJ",
        Key::K => "KeyK",
        Key::L => "KeyL",
        Key::M => "KeyM",
        Key::N => "KeyN",
        Key::O => "KeyO",
        Key::P => "KeyP",
        Key::Q => "KeyQ",
        Key::R => "KeyR",
        Key::S => "KeyS",
        Key::T => "KeyT",
        Key::U => "KeyU",
        Key::V => "KeyV",
        Key::W => "KeyW",
        Key::X => "KeyX",
        Key::Y => "KeyY",
        Key::Z => "KeyZ",
        Key::ArrowDown => "ArrowDown",
        Key::ArrowUp => "ArrowUp",
        Key::ArrowLeft => "ArrowLeft",
        Key::ArrowRight => "ArrowRight",
        Key::Escape => "Escape",
        Key::Tab => "Tab",
        Key::Backspace => "Backspace",
        Key::Space => "Space",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        _ => return None,
    })
}

/// Keep native widget hit testing identical to `HyperChad`'s exact geometry.
/// Call before the first egui frame so nearest-widget picking never expands bounds.
pub fn configure_exact_hit_testing(ctx: &egui::Context) {
    ctx.global_style_mut(|style| style.interaction.interact_radius = 0.0);
}

#[cfg(test)]
mod exact_hit_policy_tests {
    use eframe::egui;
    #[test]
    fn outside_press_release_does_not_activate_or_change_value() {
        let ctx = egui::Context::default();
        super::configure_exact_hit_testing(&ctx);
        let bounds = egui::Rect::from_min_size(egui::pos2(40.0, 40.0), egui::vec2(16.0, 16.0));
        let outside = bounds.max + egui::vec2(1.0, 1.0);
        assert!(!bounds.contains(outside));
        let mut checked = false;
        for pressed in [None, Some(true), Some(false)] {
            let mut events = vec![egui::Event::PointerMoved(outside)];
            if let Some(pressed) = pressed {
                events.push(egui::Event::PointerButton {
                    pos: outside,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::default(),
                });
            }
            let _ = {
                let mut output = ctx.run_pass(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        ctx.root_ui(|ui| {
                            egui::CentralPanel::default().show(ui, |ui| {
                                ui.spacing_mut().interact_size = egui::Vec2::ZERO;
                                ui.spacing_mut().icon_width = 16.0;
                                let response =
                                    ui.put(bounds, egui::Checkbox::new(&mut checked, ""));
                                assert!(!response.clicked());
                                assert!(!response.hovered());
                                assert!(!response.changed());
                            })
                        });
                    },
                );
                output.textures_delta.clear();
                output
            };
            assert!(!checked);
        }
    }
}

/// Real widget response and optional changed value for persistent event dispatch.
pub struct NodeOutput {
    pub response: Response,
    pub value: Option<String>,
}

/// Widget/resource boundary. Document mutation is deferred until after traversal.
pub trait FramePainter {
    /// Retire removed generations and reconcile retained resource/widget state.
    /// # Errors
    /// * Returns resource or retained state reconciliation failures.
    fn reconcile(
        &mut self,
        document: &Document,
        mutations: &[MutationSummary],
    ) -> Result<(), String>;
    /// Prepare inherited node state even when this parent is fully clipped.
    /// Runs in document preorder when the layout or the calculated styles
    /// change, not when only positions do: see [`Self::place_node`].
    /// # Errors
    /// * Returns inherited state preparation failures.
    fn prepare_node(
        &mut self,
        _stamp: ElementStamp,
        _authored: &Container,
        _calculated: &Container,
        _geometry: &NodeGeometry<ElementKey>,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Update the position-dependent part of a prepared node's state (clip
    /// shapes, line ends, which images load eagerly). Runs in document
    /// preorder whenever the geometry changes, after any `prepare_node`, so a
    /// scroll-only frame redoes only this.
    /// # Errors
    /// * Returns placement failures.
    fn place_node(
        &mut self,
        _stamp: ElementStamp,
        _authored: &Container,
        _calculated: &Container,
        _geometry: &NodeGeometry<ElementKey>,
    ) -> Result<(), String> {
        Ok(())
    }
    /// Paint one projected node. Must not lay out its `HyperChad` children.
    /// # Errors
    /// * Returns widget or resource preparation failures.
    fn paint_node(
        &mut self,
        ui: &mut egui::Ui,
        stamp: ElementStamp,
        authored: &Container,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> Result<Option<NodeOutput>, String>;
    /// Current-generation resource jobs still outstanding.
    fn pending_resources(&self) -> usize;
    /// How many times what the canvases show changed, which no document
    /// revision tells.
    #[cfg(feature = "feedback")]
    fn canvas_revision(&self) -> u64 {
        0
    }
    /// Project retained widget state into fresh calculated roots before layout.
    /// # Errors
    /// * Returns invalid retained widget state errors.
    fn prepare_layout(
        &mut self,
        _document: &Document,
        _roots: &mut [Container],
    ) -> Result<(), String> {
        Ok(())
    }
    /// The app's element defaults, installed before the first frame and
    /// whenever they change; painters drop the native chrome they mark plain.
    fn set_element_defaults(
        &mut self,
        _defaults: &hyperchad_transformer::element_defaults::ElementDefaults,
    ) {
    }
    /// Participation policy shared by paint, events and accessibility.
    fn allows_node(&self, _key: ElementKey) -> bool {
        true
    }
    /// Apply canvas updates at their exact position in the document mailbox.
    /// # Errors
    /// * Returns invalid canvas commands or unavailable canvas adapter errors.
    fn apply_canvas(
        &mut self,
        _document: &Document,
        _command: crate::canvas::CanvasCommand,
    ) -> Result<ElementStamp, String> {
        Err("canvas adapter not installed".to_owned())
    }
    /// Focus an authoritative native control.
    /// # Errors
    /// * Unsupported or unmounted control.
    fn focus(&mut self, _ctx: &egui::Context, _stamp: ElementStamp) -> Result<(), String> {
        Err("native focus adapter unavailable".to_owned())
    }
    /// Blur an authoritative native control.
    /// # Errors
    /// * Unsupported or unmounted control.
    fn blur(&mut self, _ctx: &egui::Context, _stamp: ElementStamp) -> Result<(), String> {
        Err("native blur adapter unavailable".to_owned())
    }
    /// Select all characters in an authoritative native editor.
    /// # Errors
    /// * Unsupported or unmounted editor.
    fn select_all(&mut self, _ctx: &egui::Context, _stamp: ElementStamp) -> Result<(), String> {
        Err("native selection adapter unavailable".to_owned())
    }
    /// Lossless native changes, especially select arrays and file lists.
    fn take_changes(&mut self) -> Vec<(ElementStamp, crate::events::EventValue)> {
        Vec::new()
    }
    /// Whether layout input supplied by [`Self::prepare_layout`] changed since
    /// the last call (say, a decoded image's natural size): the document must
    /// be laid out again.
    fn take_layout_invalidation(&mut self) -> bool {
        false
    }
}

/// Interaction evidence retained until the event lane consumes this frame.
pub struct NodeInteraction {
    pub stamp: ElementStamp,
    pub output: NodeOutput,
}

/// Cloneable renderer facade. The UI bootstrap can be taken exactly once across
/// all clones, while pre-init views remain queued in the shared document mailbox.
type HostFactory<C> =
    dyn Fn(BackendFrame<C>, &egui::Context) -> Result<Box<dyn eframe::App>, String> + Send + Sync;

#[derive(Clone, Default)]
struct WindowConfiguration {
    size: Option<(f32, f32)>,
    position: Option<(i32, i32)>,
    background: Option<hyperchad_renderer::Color>,
    title: Option<String>,
}

pub struct EguiRenderer<C> {
    terminal_error: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    host_factory: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<HostFactory<C>>>>>,
    window: std::sync::Arc<std::sync::Mutex<WindowConfiguration>>,
    input_sender: flume::Sender<crate::events::InputEvent>,
    responsive: ResponsiveTriggers,
    /// UI states, kept by the frame's action runtime.
    ui_states: crate::action_runtime::UiStates,
    /// The App runtime from `to_runner`, which runs route handlers.
    runtime: RuntimeSlot,
    context: std::sync::Arc<std::sync::Mutex<Option<egui::Context>>>,
    handle: DocumentHandle,
    bootstrap: std::sync::Arc<std::sync::Mutex<Option<BackendFrame<C>>>>,
    response_receiver: std::sync::Arc<
        std::sync::Mutex<Option<flume::Receiver<hyperchad_renderer::ResponseMetadata>>>,
    >,
    shutdown: flume::Receiver<()>,
    navigation: flume::Receiver<String>,
    pub(crate) navigation_sender: flume::Sender<String>,
    context_setup: Option<ContextSetup>,
    pub(crate) request_action: flume::Sender<(String, Option<hyperchad_actions::logic::Value>)>,
    pub(crate) on_resize: flume::Sender<(f32, f32)>,
    pub(crate) router: hyperchad_router::Router,
    pub(crate) client_info: std::sync::Arc<hyperchad_router::ClientInfo>,
}

type RuntimeSlot = std::sync::Arc<std::sync::Mutex<Option<hyperchad_renderer::Handle>>>;

type ContextSetup = std::sync::Arc<dyn Fn(&egui::Context) -> Result<(), String> + Send + Sync>;

impl<C> Clone for EguiRenderer<C> {
    fn clone(&self) -> Self {
        Self {
            context_setup: self.context_setup.clone(),
            terminal_error: self.terminal_error.clone(),
            host_factory: self.host_factory.clone(),
            window: self.window.clone(),
            input_sender: self.input_sender.clone(),
            responsive: self.responsive.clone(),
            ui_states: self.ui_states.clone(),
            runtime: self.runtime.clone(),
            context: self.context.clone(),
            handle: self.handle.clone(),
            bootstrap: self.bootstrap.clone(),
            response_receiver: self.response_receiver.clone(),
            shutdown: self.shutdown.clone(),
            navigation: self.navigation.clone(),
            navigation_sender: self.navigation_sender.clone(),
            request_action: self.request_action.clone(),
            on_resize: self.on_resize.clone(),
            router: self.router.clone(),
            client_info: self.client_info.clone(),
        }
    }
}

impl<C: EguiCalc + Clone + Send + Sync + 'static> EguiRenderer<C> {
    #[must_use]
    pub fn new(
        router: hyperchad_router::Router,
        request_action: flume::Sender<(String, Option<hyperchad_actions::logic::Value>)>,
        on_resize: flume::Sender<(f32, f32)>,
        client_info: std::sync::Arc<hyperchad_router::ClientInfo>,
        calculator: C,
    ) -> Self {
        let (handle, mut frame) = BackendFrame::new(calculator);
        let responsive = frame.responsive.clone();
        let ui_states = frame.ui_states().clone();
        let terminal_error = std::sync::Arc::new(std::sync::Mutex::new(None));
        frame.terminal_error = terminal_error.clone();
        let (shutdown_sender, shutdown) = flume::bounded(1);
        frame.shutdown_sender = Some(shutdown_sender);
        let (response_sender, response_receiver) = flume::bounded(64);
        frame.response_sender = Some(response_sender);
        let (input_sender, input_receiver) = flume::bounded(256);
        frame.input_receiver = Some(input_receiver);
        let (navigation_sender, navigation) = flume::unbounded();
        let navigation_output = navigation_sender.clone();
        let custom_output = request_action.clone();
        let resize_output = on_resize.clone();
        let host_router = router.clone();
        let runtime = RuntimeSlot::default();
        let host_runtime = runtime.clone();
        let factory: std::sync::Arc<HostFactory<C>> = std::sync::Arc::new(move |frame, _ctx| {
            let runtime = host_runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            Ok(Box::new(NativeHost {
                app: crate::feedback::FeedbackApp::from_frame(frame)
                    .with_native_capture_from_env()
                    .with_router(host_router.clone(), "/".to_owned())
                    .with_route_runtime(runtime),
                navigation: navigation_output.clone(),
                custom: custom_output.clone(),
                resize: resize_output.clone(),
                size: None,
            }))
        });
        Self {
            context_setup: None,
            terminal_error,
            host_factory: std::sync::Arc::new(std::sync::Mutex::new(Some(factory))),
            window: std::sync::Arc::default(),
            input_sender,
            responsive,
            ui_states,
            runtime,
            context: std::sync::Arc::default(),
            handle,
            bootstrap: std::sync::Arc::new(std::sync::Mutex::new(Some(frame))),
            response_receiver: std::sync::Arc::new(std::sync::Mutex::new(Some(response_receiver))),
            shutdown,
            navigation,
            navigation_sender,
            request_action,
            on_resize,
            router,
            client_info,
        }
    }

    /// Transfer the bounded response stream once across all facade clones.
    /// App is the sole redirect consumer; cookies remain rejected before commit.
    /// # Errors
    /// * The receiver was already taken or its lock was poisoned.
    pub fn take_response_receiver(
        &self,
    ) -> Result<flume::Receiver<hyperchad_renderer::ResponseMetadata>, String> {
        self.response_receiver
            .lock()
            .map_err(|error| error.to_string())?
            .take()
            .ok_or_else(|| "response receiver already taken".to_owned())
    }

    /// Configure caller-owned immutable resources before the first pass.
    /// Runs once at native creation, before calculator context initialization and
    /// painter registry retrieval. The default host is retained; callback errors
    /// abort startup. Do not replace fonts after this callback returns.
    #[must_use]
    pub fn with_context_setup(
        mut self,
        setup: impl Fn(&egui::Context) -> Result<(), String> + Send + Sync + 'static,
    ) -> Self {
        self.context_setup = Some(std::sync::Arc::new(setup));
        self
    }

    /// Install the real `WidgetPainter`/event/action/resource native host before taking the runner.
    ///
    /// # Errors
    /// * Returns an error if the shared factory lock is poisoned.
    pub fn install_host(
        &self,
        factory: impl Fn(BackendFrame<C>, &egui::Context) -> Result<Box<dyn eframe::App>, String>
        + Send
        + Sync
        + 'static,
    ) -> Result<(), String> {
        *self
            .host_factory
            .lock()
            .map_err(|error| error.to_string())? = Some(std::sync::Arc::new(factory));
        Ok(())
    }

    /// Enqueue complete views including fragments/deletes/response metadata.
    ///
    /// # Errors
    /// * Returns the owned command if the UI mailbox has been dropped.
    #[allow(
        clippy::result_large_err,
        reason = "preserve the caller's owned bounded mailbox command on rejection"
    )]
    pub fn submit(
        &self,
        view: hyperchad_renderer::View,
        origin: crate::document::ViewOrigin,
    ) -> Result<(), flume::TrySendError<crate::runtime::DocumentCommand>> {
        self.handle
            .submit(crate::runtime::DocumentCommand::Apply { view, origin })
    }

    /// Transfer exclusive frame ownership to native or feedback host, once only.
    ///
    /// # Errors
    /// * Returns an error if another clone already took the bootstrap or lock poisoned.
    pub fn take_frame(&self, ctx: &egui::Context) -> Result<BackendFrame<C>, String> {
        configure_exact_hit_testing(ctx);
        let frame = self
            .bootstrap
            .lock()
            .map_err(|error| error.to_string())?
            .take()
            .ok_or_else(|| "renderer UI bootstrap already taken".to_owned())?;
        *self.context.lock().map_err(|error| error.to_string())? = Some(ctx.clone());
        let ctx = ctx.clone();
        self.handle.wake().attach(move || ctx.request_repaint());
        Ok(frame)
    }

    /// Wake the UI thread, if it has started, to drain producer queues.
    fn request_repaint(&self) {
        if let Some(ctx) = &*self
            .context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            ctx.request_repaint();
        }
    }

    /// Next external `http`/`https` link the user followed, for the host to open
    /// in the system browser. `None` once the native window has closed.
    pub async fn wait_for_navigation(&self) -> Option<String> {
        use futures_util::future::{Either, select};
        match select(
            Box::pin(self.shutdown.recv_async()),
            Box::pin(self.navigation.recv_async()),
        )
        .await
        {
            Either::Left(_) => None,
            Either::Right((result, _)) => result.ok(),
        }
    }
}

struct NativeHost<C: EguiCalc + Clone + Send + Sync> {
    app: crate::feedback::FeedbackApp<C>,
    navigation: flume::Sender<String>,
    custom: flume::Sender<(String, Option<hyperchad_actions::logic::Value>)>,
    resize: flume::Sender<(f32, f32)>,
    size: Option<egui::Vec2>,
}
impl<C: EguiCalc + Clone + Send + Sync + 'static> eframe::App for NativeHost<C> {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = &ui.ctx().clone();
        #[cfg(feature = "feedback")]
        self.app.native_frame(ui, frame);
        #[cfg(not(feature = "feedback"))]
        {
            let _ = frame;
            self.app.frame_with_ui(ctx, Some(ui));
        }
        self.app.flush_responses(ctx);
        for url in self.app.drain_navigation() {
            if let Err(error) = self.navigation.send(url) {
                log::error!("navigation output: {error}");
            }
        }
        for action in self.app.drain_actions() {
            if let Err(error) = self.custom.send(action) {
                log::error!("custom action output: {error}");
            }
        }
        let size = ctx.content_rect().size();
        if self.size != Some(size) {
            self.size = Some(size);
            let _ = self.resize.send((size.x, size.y));
        }
    }
}

pub struct EguiRenderRunner<C> {
    renderer: EguiRenderer<C>,
}

impl<C: EguiCalc + Clone + Send + Sync + 'static> hyperchad_renderer::ToRenderRunner
    for EguiRenderer<C>
{
    /// Route handlers run on `handle`, the App's runtime, like its other work.
    fn to_runner(
        self,
        handle: hyperchad_renderer::Handle,
    ) -> Result<Box<dyn hyperchad_renderer::RenderRunner>, Box<dyn std::error::Error + Send>> {
        *self
            .runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
        Ok(Box::new(EguiRenderRunner { renderer: self }))
    }
}

impl<C: EguiCalc + Clone + Send + Sync + 'static> hyperchad_renderer::RenderRunner
    for EguiRenderRunner<C>
{
    fn run(&mut self) -> Result<(), Box<dyn std::error::Error + Send>> {
        let error = |message: String| -> Box<dyn std::error::Error + Send> {
            Box::new(std::io::Error::other(message))
        };
        let config = self
            .renderer
            .window
            .lock()
            .map_err(|e| error(e.to_string()))?
            .clone();
        let size = config.size.ok_or_else(|| {
            error("renderer must be initialized before native startup".to_owned())
        })?;
        let factory = self
            .renderer
            .host_factory
            .lock()
            .map_err(|e| error(e.to_string()))?
            .clone()
            .ok_or_else(|| {
                error("native WidgetPainter/event/resource host not installed".to_owned())
            })?;
        let mut viewport =
            egui::ViewportBuilder::default().with_inner_size(egui::vec2(size.0, size.1));
        if let Some((x, y)) = config.position {
            #[allow(clippy::cast_precision_loss)]
            {
                viewport = viewport.with_position([x as f32, y as f32]);
            }
        }
        let renderer = &self.renderer;
        #[allow(unused_mut)]
        let mut options = eframe::NativeOptions {
            viewport,
            renderer: native_renderer(),
            ..Default::default()
        };
        // On Android the window is the activity the app's `android_main` got.
        #[cfg(all(feature = "android", target_os = "android"))]
        {
            options.android_app = crate::android::app();
        }
        eframe::run_native(
            config.title.as_deref().unwrap_or("HyperChad"),
            options,
            Box::new(move |cc| {
                #[cfg(all(feature = "android", target_os = "android"))]
                crate::android::follow_keyboard(&cc.egui_ctx);
                #[cfg(feature = "feedback")]
                log_native_platform(cc);
                #[cfg(all(feature = "feedback", feature = "wgpu"))]
                if let Some(state) = &cc.wgpu_render_state {
                    let info = state.adapter.get_info();
                    log::info!("HyperChad native renderer=Wgpu adapter={:?} device_type={:?} backend={:?} driver={:?}", info.name, info.device_type, info.backend, info.driver);
                }
                #[cfg(all(feature = "feedback", not(feature = "wgpu")))]
                if cc.gl.is_some() {
                    log::info!("HyperChad native renderer=Glow");
                }
                if let Some(setup) = &renderer.context_setup {
                    setup(&cc.egui_ctx).map_err(std::io::Error::other)?;
                }
                let mut frame = renderer
                    .take_frame(&cc.egui_ctx)
                    .map_err(std::io::Error::other)?;
                frame.set_background(config.background);
                factory(frame, &cc.egui_ctx).map_err(|message| {
                    Box::new(std::io::Error::other(message))
                        as Box<dyn std::error::Error + Send + Sync>
                })
            }),
        )
        .map_err(|e| error(e.to_string()))?;
        let terminal_error = self
            .renderer
            .terminal_error
            .lock()
            .map_err(|e| error(e.to_string()))?
            .take();
        terminal_error.map_or(Ok(()), |message| Err(error(message)))
    }
}

#[async_trait::async_trait]
impl<C: EguiCalc + Clone + Send + Sync + 'static> hyperchad_renderer::Renderer for EguiRenderer<C> {
    async fn init(
        &mut self,
        width: f32,
        height: f32,
        x: Option<i32>,
        y: Option<i32>,
        background: Option<hyperchad_renderer::Color>,
        title: Option<&str>,
        _description: Option<&str>,
        _viewport: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error + Send>> {
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err(Box::new(std::io::Error::other(
                "invalid native viewport dimensions",
            )));
        }
        let mut config = self.window.lock().map_err(|e| {
            Box::new(std::io::Error::other(e.to_string())) as Box<dyn std::error::Error + Send>
        })?;
        config.size = Some((width, height));
        config.position = x.zip(y);
        config.title = title.map(str::to_owned);
        config.background = background;
        drop(config);
        Ok(())
    }
    fn add_responsive_trigger(
        &mut self,
        name: String,
        trigger: hyperchad_transformer::ResponsiveTrigger,
    ) {
        self.responsive.insert(name, trigger);
    }
    /// Elements get the app's default styles from the first frame; set them
    /// before the window runs (the app builder does).
    fn set_element_defaults(&mut self, defaults: hyperchad_renderer::ElementDefaults) {
        if let Some(frame) = self
            .bootstrap
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            frame.set_element_defaults(defaults);
        } else {
            log::warn!("Element defaults set after the window started are ignored");
        }
    }
    /// Seeds the UI state `key`; once the window runs, the next frame
    /// restyles what depends on it.
    fn set_initial_ui_state(&mut self, key: String, value: String) {
        if self.ui_states.set(&key, &value) {
            self.request_repaint();
        }
    }
    /// Waits for room in the bounded input queue rather than dropping the
    /// event, waking the UI first so a full queue drains.
    async fn emit_event(
        &self,
        event_name: String,
        event_value: Option<String>,
    ) -> Result<(), Box<dyn std::error::Error + Send>> {
        self.request_repaint();
        self.input_sender
            .send_async(crate::events::InputEvent::Named {
                name: event_name,
                value: event_value.map_or(
                    crate::events::EventValue::Null,
                    crate::events::EventValue::String,
                ),
            })
            .await
            .map_err(|e| {
                Box::new(std::io::Error::other(e.to_string())) as Box<dyn std::error::Error + Send>
            })?;
        self.request_repaint();
        Ok(())
    }
    async fn render(
        &self,
        view: hyperchad_renderer::View,
    ) -> Result<(), Box<dyn std::error::Error + Send>> {
        if !view.response.cookies.is_empty() {
            return Err(Box::new(std::io::Error::other(
                "native cookies require a real host store",
            )));
        }
        self.handle
            .submit_async(crate::runtime::DocumentCommand::Apply {
                view,
                origin: crate::document::ViewOrigin::Navigation,
            })
            .await
            .map_err(|e| {
                Box::new(std::io::Error::other(e.to_string())) as Box<dyn std::error::Error + Send>
            })
    }
    /// Waits for room in the document mailbox, like `render`, so no canvas
    /// update is lost when the queue is full.
    async fn render_canvas(
        &self,
        update: hyperchad_renderer::canvas::CanvasUpdate,
    ) -> Result<(), Box<dyn std::error::Error + Send>> {
        self.handle
            .submit_async(crate::runtime::DocumentCommand::Canvas(
                crate::canvas::CanvasCommand::Update(update),
            ))
            .await
            .map_err(|error| {
                Box::new(std::io::Error::other(error.to_string()))
                    as Box<dyn std::error::Error + Send>
            })
    }
}

/// Logs which windowing platform winit chose (`Wayland`, `Xlib`, `AppKit`, ...),
/// so native acceptance can prove what it ran on rather than assume it.
#[cfg(feature = "feedback")]
fn log_native_platform(cc: &eframe::CreationContext<'_>) {
    use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    let window = cc.window_handle().map(|handle| match handle.as_raw() {
        RawWindowHandle::Wayland(_) => "Wayland",
        RawWindowHandle::Xlib(_) => "Xlib",
        RawWindowHandle::Xcb(_) => "Xcb",
        RawWindowHandle::AppKit(_) => "AppKit",
        RawWindowHandle::Win32(_) => "Win32",
        _ => "other",
    });
    let display = cc.display_handle().map(|handle| match handle.as_raw() {
        RawDisplayHandle::Wayland(_) => "Wayland",
        RawDisplayHandle::Xlib(_) => "Xlib",
        RawDisplayHandle::Xcb(_) => "Xcb",
        RawDisplayHandle::AppKit(_) => "AppKit",
        RawDisplayHandle::Windows(_) => "Windows",
        _ => "other",
    });
    log::info!("HyperChad native platform window={window:?} display={display:?}");
}

/// Responsive triggers registered through `Renderer::add_responsive_trigger`,
/// shared by every renderer clone and read by the UI-owned frame before layout.
#[derive(Clone, Default)]
pub struct ResponsiveTriggers(std::sync::Arc<std::sync::Mutex<(u64, TriggerMap)>>);

type TriggerMap = BTreeMap<String, hyperchad_transformer::ResponsiveTrigger>;

impl ResponsiveTriggers {
    /// Register or replace a trigger; the next frame lays the document out again.
    pub fn insert(&self, name: String, trigger: hyperchad_transformer::ResponsiveTrigger) {
        let mut triggers = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        triggers.0 = triggers.0.wrapping_add(1);
        triggers.1.insert(name, trigger);
    }

    /// The triggers and their revision, unless `seen` is already current.
    fn changed_since(&self, seen: u64) -> Option<(u64, TriggerMap)> {
        let triggers = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (triggers.0 != seen).then(|| triggers.clone())
    }
}

/// Most recent diagnostics kept for readiness checks and observation once logged.
pub const MAX_RETAINED_DIAGNOSTICS: usize = 128;

/// UI-thread-only state; no document or calculated tree is shared with producers.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent invalidation flags, each cleared by its own pass"
)]
pub struct BackendFrame<C> {
    terminal_error: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    command_handle: DocumentHandle,
    pub(crate) route_boundary: Option<crate::routing::PreparedCompletion>,
    pending_mutations: Vec<MutationSummary>,
    shutdown_sender: Option<flume::Sender<()>>,
    document: Document,
    inbox: DocumentInbox,
    calculator: C,
    initialized: bool,
    revision: u64,
    roots: Vec<Container>,
    /// Document paths of `roots`, from the same successful projection.
    projected_paths: BTreeMap<Vec<usize>, ElementKey>,
    /// `projected_paths` by key.
    projected_keys: BTreeMap<ElementKey, Vec<usize>>,
    /// Action style overrides that `roots` carry: those that can change
    /// layout, and backgrounds, which only need a repaint.
    projected_overrides: crate::action_runtime::StyleOverrides,
    geometry: Option<GeometrySnapshot<ElementKey>>,
    stale_geometry: Option<GeometrySnapshot<ElementKey>>,
    scroll: BTreeMap<ElementKey, egui::Vec2>,
    viewport: Option<GeometryViewport>,
    backlog: bool,
    input_receiver: Option<flume::Receiver<crate::events::InputEvent>>,
    actions: crate::action_runtime::ActionRuntime,
    pub navigation_effects: Vec<(ElementStamp, String)>,
    pub action_effects: Vec<crate::action_runtime::ActionEffects>,
    action_dirty: bool,
    /// Action styles changed; the next frame relayouts only if they can
    /// change layout, and otherwise restyles the calculated roots in place.
    style_dirty: bool,
    /// Scroll offsets changed outside a frame's own input; the next frame
    /// rebuilds the geometry (not the layout).
    scroll_dirty: bool,
    /// Layout generation `prepare_node` last ran for.
    prepared: Option<u64>,
    /// Geometry identity `place_node` last ran for.
    placed: Option<u64>,
    /// The page title last sent to the window, from an applied view.
    title: Option<String>,
    /// Bumped whenever `roots` are laid out again.
    layout_generation: u64,
    pointer_gesture: u64,
    active_gestures: BTreeMap<u8, (u64, Option<ElementKey>)>,
    /// Buttons pressed over an egui popup (a dropdown's list): the popup
    /// handles them, and the page underneath sees neither press nor release.
    popup_presses: std::collections::BTreeSet<u8>,
    events: crate::events::EventRouter,
    keyboard: NativeKeyboardState,
    pub routed_events: Vec<crate::events::UiEvent>,
    /// Already-normalized inputs from the platform adapter, in native order.
    pub pending_inputs: Vec<crate::events::InputEvent>,
    /// Failures this frame and recent ones, newest last. `publish_diagnostics`
    /// logs each once and keeps only the latest [`MAX_RETAINED_DIAGNOSTICS`].
    pub diagnostics: Vec<String>,
    /// Leading `diagnostics` entries already written to the log.
    published_diagnostics: usize,
    pub interactions: Vec<NodeInteraction>,
    /// Response effects are retained for the host; unsupported effects also diagnose.
    response_sender: Option<flume::Sender<hyperchad_renderer::ResponseMetadata>>,
    pub response_effects: Vec<hyperchad_renderer::ResponseMetadata>,
    /// Window background from `init`, painted beneath the document.
    background: Option<egui::Color32>,
    /// Scrollbar thumb being dragged: container, axis and grab offset.
    scroll_grab: Option<(ElementKey, usize, f32)>,
    /// Offsets set by scrollbars while painting, applied on the next frame.
    pending_scroll: Vec<(ElementKey, usize, f32)>,
    /// Touch panning (drag-to-scroll).
    touch_scroll: crate::scrollbar::TouchScroll,
    /// Registered responsive triggers, and the copy (with its revision) that
    /// the current projection resolved.
    responsive: ResponsiveTriggers,
    triggers: (u64, TriggerMap),
    /// The copy of the action runtime's UI states (with its revision) that
    /// the current projection resolved.
    ui_state: (u64, crate::action_runtime::UiStateMap),
    /// The app's element defaults, and whether the painter has them yet.
    element_defaults: hyperchad_transformer::element_defaults::ElementDefaults,
    element_defaults_installed: bool,
}

impl<C: EguiCalc + Clone> BackendFrame<C> {
    /// Create a single UI owner and its cloneable pre-init command producer.
    #[must_use]
    pub fn new(calculator: C) -> (DocumentHandle, Self) {
        let (handle, inbox) = document_channel();
        (
            handle.clone(),
            Self {
                terminal_error: std::sync::Arc::default(),
                command_handle: handle,
                route_boundary: None,
                pending_mutations: Vec::new(),
                shutdown_sender: None,
                document: Document::new(),
                inbox,
                calculator,
                initialized: false,
                revision: 0,
                roots: Vec::new(),
                projected_paths: BTreeMap::new(),
                projected_keys: BTreeMap::new(),
                projected_overrides: crate::action_runtime::StyleOverrides::default(),
                geometry: None,
                stale_geometry: None,
                scroll: BTreeMap::new(),
                viewport: None,
                backlog: false,
                input_receiver: None,
                actions: crate::action_runtime::ActionRuntime::new(),
                navigation_effects: Vec::new(),
                action_effects: Vec::new(),
                action_dirty: false,
                style_dirty: false,
                scroll_dirty: false,
                prepared: None,
                placed: None,
                title: None,
                layout_generation: 0,
                pointer_gesture: 0,
                active_gestures: BTreeMap::new(),
                popup_presses: std::collections::BTreeSet::new(),
                events: crate::events::EventRouter::new(),
                keyboard: NativeKeyboardState::default(),
                routed_events: Vec::new(),
                pending_inputs: Vec::new(),
                diagnostics: Vec::new(),
                published_diagnostics: 0,
                interactions: Vec::new(),
                response_sender: None,
                response_effects: Vec::new(),
                background: None,
                scroll_grab: None,
                pending_scroll: Vec::new(),
                touch_scroll: crate::scrollbar::TouchScroll::default(),
                responsive: ResponsiveTriggers::default(),
                triggers: (0, BTreeMap::new()),
                ui_state: (0, BTreeMap::new()),
                element_defaults: hyperchad_transformer::element_defaults::ElementDefaults::new(),
                element_defaults_installed: false,
            },
        )
    }

    /// Gives elements the app's default styles (see
    /// `Renderer::set_element_defaults`); the painter gets them on the next frame.
    pub fn set_element_defaults(
        &mut self,
        defaults: hyperchad_transformer::element_defaults::ElementDefaults,
    ) {
        self.calculator = self.calculator.clone().with_element_defaults(&defaults);
        self.element_defaults = defaults;
        self.element_defaults_installed = false;
    }

    /// Persist a terminal native-host failure for the runner to return after UI exit.
    pub fn fail_native_host(&mut self, ctx: &egui::Context, message: String) {
        if let Ok(mut error) = self.terminal_error.lock() {
            *error = Some(message);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Nonblocking response delivery. Overflow or a missing App consumer is fatal,
    /// closes this native viewport and drops the sole sender, never silently loses effects.
    pub fn flush_responses(&mut self, ctx: &egui::Context) {
        for response in std::mem::take(&mut self.response_effects) {
            if let Some(sender) = &self.response_sender {
                if let Err(error) = sender.try_send(response) {
                    self.diagnostics
                        .push(format!("fatal response delivery: {error}"));
                    self.response_sender = None;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    break;
                }
            } else {
                self.diagnostics
                    .push("response metadata requires installed App consumer".to_owned());
            }
        }
    }

    pub fn handle(&self) -> DocumentHandle {
        self.command_handle.clone()
    }

    /// Reconcile a route mutation on the next projection before later mailbox work.
    pub fn retain_route_mutation(&mut self, mutation: MutationSummary) {
        self.pending_mutations.push(mutation);
        self.invalidate_document();
    }

    /// UI-host lifecycle access. Call only outside node traversal.
    pub const fn document_mut(&mut self) -> &mut Document {
        &mut self.document
    }

    #[cfg(test)]
    pub(crate) fn reset_event_router_for_test(&mut self) {
        self.events = crate::events::EventRouter::new();
    }

    /// Invalidate after a ticket completion applied authored changes.
    pub fn invalidate_document(&mut self) {
        self.viewport = None;
        // Kept only to paint if the next projection fails; never used for routing.
        if let Some(geometry) = self.geometry.take() {
            self.stale_geometry = Some(geometry);
        }
    }

    /// Dispatch lifecycle before/terminal events synchronously before host I/O or swaps.
    ///
    /// # Errors
    /// * Missing geometry, invalid event target, or action handler failure.
    pub fn dispatch_host_event(
        &mut self,
        ctx: &egui::Context,
        input: crate::events::InputEvent,
    ) -> Result<(), String> {
        let snapshot = self
            .geometry
            .as_ref()
            .ok_or_else(|| "host lifecycle requires projected geometry".to_owned())?;
        let events = self
            .events
            .route(&self.document, snapshot, input)
            .map_err(|error| error.to_string())?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let now_ms = ctx.input(|input| (input.time.max(0.0) * 1000.0) as u64);
        for event in events {
            self.actions.dispatch(&self.document, &event, now_ms)?;
            let mut effects = self.actions.take_effects();
            self.navigation_effects
                .extend(effects.navigation.drain(..).map(|url| (event.source, url)));
            self.style_dirty |= effects.rebuild;
            self.action_effects.push(effects);
            self.routed_events.push(event);
        }
        let effects = self.actions.take_effects();
        self.style_dirty |= effects.rebuild;
        self.action_effects.push(effects);
        Ok(())
    }

    /// Clear accumulated diagnostics after the host has observed them.
    pub fn take_diagnostics(&mut self) -> Vec<String> {
        self.published_diagnostics = 0;
        std::mem::take(&mut self.diagnostics)
    }

    /// Write diagnostics not yet logged to the `log` crate, then drop all but the
    /// latest [`MAX_RETAINED_DIAGNOSTICS`] so a recurring failure cannot grow the
    /// buffer without bound. The native host calls this once per frame.
    pub fn publish_diagnostics(&mut self) {
        let published = self.published_diagnostics.min(self.diagnostics.len());
        for diagnostic in &self.diagnostics[published..] {
            log::error!("hyperchad egui: {diagnostic}");
        }
        let excess = self
            .diagnostics
            .len()
            .saturating_sub(MAX_RETAINED_DIAGNOSTICS);
        self.diagnostics.drain(..excess);
        self.published_diagnostics = self.diagnostics.len();
    }

    /// Sets the window background (from `Renderer::init`) painted beneath the
    /// document, like the HTML renderer's body background.
    pub fn set_background(&mut self, background: Option<hyperchad_renderer::Color>) {
        self.background = background.map(|color| {
            egui::Color32::from_rgba_unmultiplied(
                color.r,
                color.g,
                color.b,
                color.a.unwrap_or(u8::MAX),
            )
        });
    }

    /// The page title the applied views last set, if any.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    #[must_use]
    pub const fn document(&self) -> &Document {
        &self.document
    }

    #[cfg(feature = "feedback")]
    pub(crate) const fn observation_revision(&self) -> u64 {
        self.revision
    }

    #[cfg(feature = "feedback")]
    pub(crate) fn observation_visible(&self, key: ElementKey, painter: &impl FramePainter) -> bool {
        if !painter.allows_node(key) {
            return false;
        }
        let Some(path) = self
            .projected_paths
            .iter()
            .find_map(|(path, current)| (*current == key).then_some(path))
        else {
            return false;
        };
        let mut opacity = 1.0;
        for length in 1..=path.len() {
            let Some(container) = at_path(&self.roots, &path[..length]) else {
                return false;
            };
            opacity *= container.calculated_opacity.unwrap_or(1.0).clamp(0.0, 1.0);
        }
        opacity.is_finite() && opacity > 0.0
    }

    pub const fn geometry(&self) -> Option<&GeometrySnapshot<ElementKey>> {
        self.geometry.as_ref()
    }

    /// The responsive triggers this frame resolves, shared with the renderer.
    #[must_use]
    pub fn responsive_triggers(&self) -> ResponsiveTriggers {
        self.responsive.clone()
    }

    /// The UI states this frame resolves, shared with the renderer and
    /// changed by actions; they last across documents.
    #[must_use]
    pub const fn ui_states(&self) -> &crate::action_runtime::UiStates {
        self.actions.ui_states()
    }

    /// Calculates and projects the current document.
    ///
    /// A layout or projection error never blanks the window: it is logged and
    /// reported, and the last good roots and geometry stay on screen. Nodes the
    /// document has since removed are dropped from that geometry so routing never
    /// targets them. The next document, action or viewport change retries.
    fn project(&mut self, painter: &mut impl FramePainter, viewport: GeometryViewport) {
        let element_defaults = &self.element_defaults;
        let size = viewport.logical_size().unwrap_or_default();
        let env = OverrideEnv {
            triggers: &self.triggers.1,
            width: size.x,
            height: size.y,
            ui_state: &self.ui_state.1,
        };
        // Action styles apply after these, so they outrank UI states, which
        // outrank breakpoints.
        let mut roots = self.actions.projected_roots_with(&self.document, |node| {
            node.apply_overrides(&env);
            element_defaults.apply_to_node(node);
        });
        hide_dropdown_options(&mut roots);
        let overrides = self.actions.style_overrides();
        self.action_dirty = false;
        self.style_dirty = false;
        if let Err(error) = painter.prepare_layout(&self.document, &mut roots) {
            self.diagnostics.push(error);
        }
        let paths = key_paths(&self.document);
        let projected = roots
            .iter_mut()
            .try_for_each(|root| {
                calculate_layout(&self.calculator, root, viewport)
                    .map(|_| ())
                    .map_err(|error| format!("layout failed: {error}"))
            })
            .and_then(|()| {
                let revision = self
                    .revision
                    .checked_add(1)
                    .ok_or_else(|| "frame revision exhausted".to_owned())?;
                GeometrySnapshot::build_roots(
                    &roots,
                    viewport,
                    revision,
                    &self.scroll,
                    |path, _| paths.get(path).copied(),
                )
                .map_err(|error| format!("geometry projection failed: {error}"))
            });
        match projected {
            Ok(snapshot) => {
                self.revision = snapshot.revision;
                self.geometry = Some(snapshot);
                self.stale_geometry = None;
                self.roots = roots;
                self.layout_generation = self.layout_generation.wrapping_add(1);
                self.projected_keys = paths
                    .iter()
                    .map(|(path, key)| (*key, path.clone()))
                    .collect();
                self.projected_paths = paths;
                self.projected_overrides = overrides;
            }
            Err(message) => {
                if self.geometry.is_none() {
                    self.geometry = self.stale_geometry.take();
                }
                let retained = self.geometry.is_some();
                log::error!(
                    "HyperChad egui: {message}; {}",
                    if retained {
                        "keeping the last good frame"
                    } else {
                        "nothing to paint yet"
                    }
                );
                if let Some(snapshot) = &mut self.geometry {
                    snapshot.retain(|key| self.document.get(key).is_some());
                }
                self.diagnostics.push(message);
            }
        }
        self.viewport = Some(viewport);
    }

    /// Rebuilds the geometry of the current calculated roots, for new scroll
    /// offsets: scrolling moves boxes but never changes the layout.
    fn rebuild_geometry(&mut self, viewport: GeometryViewport) {
        let paths = &self.projected_paths;
        let rebuilt = self
            .revision
            .checked_add(1)
            .ok_or_else(|| "frame revision exhausted".to_owned())
            .and_then(|revision| {
                GeometrySnapshot::build_roots(
                    &self.roots,
                    viewport,
                    revision,
                    &self.scroll,
                    |path, _| paths.get(path).copied(),
                )
                .map_err(|error| format!("geometry projection failed: {error}"))
            });
        match rebuilt {
            Ok(snapshot) => {
                self.revision = snapshot.revision;
                self.geometry = Some(snapshot);
            }
            Err(message) => self.diagnostics.push(message),
        }
    }

    /// Applies changed action backgrounds to the calculated roots in place:
    /// a background never changes layout or geometry, only paint.
    fn restyle(&mut self, overrides: crate::action_runtime::StyleOverrides) {
        let size = self
            .viewport
            .and_then(|viewport| viewport.logical_size().ok())
            .unwrap_or_default();
        let previous = std::mem::take(&mut self.projected_overrides.backgrounds);
        for key in previous.keys().chain(overrides.backgrounds.keys()) {
            if previous.get(key) == overrides.backgrounds.get(key) {
                continue;
            }
            let background = overrides.backgrounds.get(key).copied().or_else(|| {
                // Without an override the node shows its own (responsive or
                // UI-state) style.
                self.document.get(*key).map(|node| {
                    let mut node = node.clone_without_children();
                    node.apply_overrides(&OverrideEnv {
                        triggers: &self.triggers.1,
                        width: size.x,
                        height: size.y,
                        ui_state: &self.ui_state.1,
                    });
                    self.element_defaults.apply_to_node(&mut node);
                    node.background
                })
            });
            if let (Some(background), Some(node)) = (
                background,
                self.projected_keys
                    .get(key)
                    .and_then(|path| at_path_mut(&mut self.roots, path)),
            ) {
                node.background = background;
            }
        }
        self.projected_overrides = overrides;
    }

    /// Apply queued mutations, calculate owned clones and paint projected geometry.
    /// No network operation, blocking receive, or callback-side document mutation.
    /// # Panics
    /// * The process exhausts its monotonic pointer gesture counter.
    #[allow(
        clippy::too_many_lines,
        reason = "one ordered UI transaction; split only after the integration contract settles"
    )]
    pub fn frame(&mut self, ctx: &egui::Context, painter: &mut impl FramePainter) {
        self.frame_with_ui(ctx, painter, None);
    }

    #[allow(clippy::too_many_lines)] // One ordered layout, paint, and input transaction.
    pub(crate) fn frame_with_ui(
        &mut self,
        ctx: &egui::Context,
        painter: &mut impl FramePainter,
        root_ui: Option<&mut egui::Ui>,
    ) {
        if !std::mem::replace(&mut self.element_defaults_installed, true) {
            painter.set_element_defaults(&self.element_defaults);
        }
        // Snapshot before TextEdit can consume/reorder IME input. Never mutate the
        // widget stream: editing and committed text remain egui's responsibility.
        let raw_events = ctx.input(|input| input.events.clone());
        if let Some(receiver) = &self.input_receiver {
            self.pending_inputs.extend(receiver.try_iter().take(256));
            if !receiver.is_empty() {
                ctx.request_repaint();
            }
        }
        self.interactions.clear();
        if let Some(background) = self.background {
            ctx.layer_painter(egui::LayerId::background()).rect_filled(
                ctx.content_rect(),
                0.0,
                background,
            );
        }
        self.routed_events.clear();
        if !self.initialized {
            // Measurement and paint must use the same faces from the first layout.
            if !crate::text_layout::FontRegistry::for_context(ctx).is_active(ctx) {
                ctx.request_repaint();
                return;
            }
            egui_extras::install_image_loaders(ctx);
            self.calculator = self.calculator.clone().with_context(ctx.clone());
            self.initialized = true;
        }
        let batch = self.inbox.drain(
            &mut self.document,
            if self.route_boundary.is_some() {
                0
            } else {
                256
            },
            |document, command| painter.apply_canvas(document, command),
        );
        self.backlog = batch.has_more;
        if self.backlog {
            ctx.request_repaint();
        }
        let mut mutations = std::mem::take(&mut self.pending_mutations);
        for result in batch.results {
            match result {
                crate::runtime::CommandOutcome::Document(Ok(mutation)) => {
                    for diagnostic in &mutation.diagnostics {
                        // Pushed updates are asynchronous: they can arrive before
                        // the page that holds their target, or after it changed.
                        // Like vanilla-js and bmux, such a part is skipped.
                        if *diagnostic == crate::document::Diagnostic::MissingTarget {
                            log::debug!("document: skipped an update whose target is absent");
                        } else {
                            self.diagnostics.push(format!("document: {diagnostic:?}"));
                        }
                    }
                    if !mutation.response.cookies.is_empty() {
                        self.diagnostics.push(
                            "cookie-bearing mailbox response requires a real host store".to_owned(),
                        );
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    } else if mutation.response != hyperchad_renderer::ResponseMetadata::default() {
                        self.response_effects.push(mutation.response.clone());
                    }
                    mutations.push(mutation);
                }
                // A page from a navigation that a newer one overtook is dropped.
                crate::runtime::CommandOutcome::Document(Err(
                    error @ crate::document::DocumentError::StaleNavigation,
                )) => log::debug!("document: {error}"),
                crate::runtime::CommandOutcome::Document(Err(error)) => {
                    self.diagnostics.push(error.to_string());
                }
                crate::runtime::CommandOutcome::RouteCompletion(prepared) => {
                    self.route_boundary = Some(prepared);
                }
                crate::runtime::CommandOutcome::Canvas(Ok(_)) => {}
                crate::runtime::CommandOutcome::Canvas(Err(error)) => self.diagnostics.push(error),
            }
        }
        // The latest applied view that names a title sets the window's.
        let title = mutations
            .iter()
            .rev()
            .find_map(|mutation| mutation.title.as_ref());
        if let Some(title) = title
            && self.title.as_ref() != Some(title)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = Some(title.clone());
        }
        match self.events.reconcile(&self.document) {
            Ok(events) => self.routed_events.extend(events),
            Err(error) => self.diagnostics.push(error.to_string()),
        }
        if let Err(error) = painter.reconcile(&self.document, &mutations) {
            self.diagnostics.push(error);
        }
        let viewport = GeometryViewport {
            rect: ctx.content_rect(),
            zoom: 1.0,
        };
        let layout_input_changed = painter.take_layout_invalidation();
        let triggers_changed = self
            .responsive
            .changed_since(self.triggers.0)
            .map(|triggers| self.triggers = triggers)
            .is_some();
        // A UI state changed by an action or the renderer restyles (and lays
        // out again) everything that depends on it.
        let ui_state_changed = self
            .actions
            .ui_states()
            .changed_since(self.ui_state.0)
            .map(|ui_state| self.ui_state = ui_state)
            .is_some();
        if std::mem::take(&mut self.style_dirty) {
            let overrides = self.actions.style_overrides();
            if overrides.layout == self.projected_overrides.layout {
                self.restyle(overrides);
            } else {
                self.action_dirty = true;
            }
        }
        let projection_dirty = triggers_changed
            || ui_state_changed
            || self.viewport.as_ref().is_none_or(|old| {
                old.rect != viewport.rect || old.zoom.to_bits() != viewport.zoom.to_bits()
            })
            || self.action_dirty
            || layout_input_changed
            || mutations.iter().any(|mutation| mutation.layout_dirty);
        let mut wheel_changed = false;
        // A mailbox/action/viewport change invalidates the old hit targets and
        // scroll limits. Never apply this frame's wheel to that stale projection.
        if !projection_dirty && let Some(snapshot) = &self.geometry {
            let mut cursor_position = ctx.input(|input| input.pointer.hover_pos());
            for event in &raw_events {
                match *event {
                    egui::Event::PointerMoved(position) => cursor_position = Some(position),
                    egui::Event::MouseWheel { unit, delta, .. } => {
                        if let Some(point) = cursor_position {
                            let delta = match unit {
                                egui::MouseWheelUnit::Point => delta,
                                egui::MouseWheelUnit::Line => delta * 24.0,
                                egui::MouseWheelUnit::Page => delta * viewport.rect.size(),
                            };
                            wheel_changed |= scroll_wheel(
                                &self.document,
                                snapshot,
                                &mut self.scroll,
                                point,
                                delta,
                            );
                        }
                    }
                    egui::Event::Touch { .. } => {
                        if let Some((point, delta)) = self.touch_scroll.event(event) {
                            wheel_changed |= scroll_wheel(
                                &self.document,
                                snapshot,
                                &mut self.scroll,
                                point,
                                delta,
                            );
                        }
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } if !modifiers.ctrl && !modifiers.alt && !modifiers.command => {
                        wheel_changed |= scroll_key(
                            &self.document,
                            snapshot,
                            &mut self.scroll,
                            (self.events.focused(), cursor_position),
                            key,
                        );
                    }
                    _ => {}
                }
            }
        }
        // A touch press that turned into a pan scrolls instead of clicking.
        if self.touch_scroll.panning()
            && let Some((gesture, _)) = self
                .active_gestures
                .get(&(egui::PointerButton::Primary as u8))
        {
            self.events.abandon_press(*gesture);
        }
        for (container, axis, offset) in std::mem::take(&mut self.pending_scroll) {
            if let Some(node) = self.geometry.as_ref().and_then(|g| g.node(container)) {
                let current = self.scroll.entry(container).or_insert(node.scroll_offset);
                if (current[axis] - offset).abs() > f32::EPSILON {
                    current[axis] = offset;
                    wheel_changed = true;
                }
            }
        }
        if projection_dirty {
            self.project(painter, viewport);
        } else if wheel_changed || self.scroll_dirty {
            self.rebuild_geometry(viewport);
        }
        self.scroll_dirty = false;
        let Some(snapshot) = &self.geometry else {
            return;
        };
        if let Err(error) = self.actions.refresh(&self.document, snapshot) {
            self.diagnostics.push(error);
        }
        match self.events.refresh_geometry(&self.document, snapshot) {
            Ok(events) => self.routed_events.extend(events),
            Err(error) => self.diagnostics.push(error.to_string()),
        }
        let paths = &self.projected_paths;
        // Resolve inheritance in document preorder, independent of stacking.
        // Inherited state changes only with the layout (an in-place restyle
        // changes backgrounds, which nothing inherits); positions change with
        // every scroll, and only `place_node` reruns for them.
        let prepared = self.layout_generation;
        let prepare = self.prepared != Some(prepared);
        let place = prepare || self.placed != Some(snapshot.identity());
        for (path, key) in paths.iter().filter(|_| place) {
            let (Some(geometry), Some(stamp), Some(authored), Some(calculated)) = (
                snapshot.node(*key),
                self.document.stamp(*key),
                self.document.get(*key),
                at_path(&self.roots, path),
            ) else {
                continue;
            };
            if !painter.allows_node(*key) {
                continue;
            }
            if prepare
                && let Err(error) = painter.prepare_node(stamp, authored, calculated, geometry)
            {
                self.diagnostics.push(error);
            }
            if let Err(error) = painter.place_node(stamp, authored, calculated, geometry) {
                self.diagnostics.push(error);
            }
        }
        self.prepared = Some(prepared);
        self.placed = Some(snapshot.identity());
        let paths_by_key = &self.projected_keys;
        let scrollbars = crate::scrollbar::paint_slots(snapshot);
        // Presses on a scrollbar belong to it, not to the content beneath.
        let scrollbar_hits: Vec<egui::Rect> = scrollbars
            .values()
            .flatten()
            .filter_map(|(container, bar)| {
                Some(bar.track.intersect(snapshot.node(*container)?.paint_clip))
            })
            .collect();
        let mut scroll_requests = Vec::new();
        let mut paint = |ui: &mut egui::Ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::new())
                .show(ui, |ui| {
                    for geometry in snapshot.paint_order() {
                        let key = geometry.key;
                        'node: {
                            let Some(path) = paths_by_key.get(&key) else {
                                break 'node;
                            };
                            let (Some(stamp), Some(authored), Some(calculated)) = (
                                self.document.stamp(key),
                                self.document.get(key),
                                at_path(&self.roots, path),
                            ) else {
                                break 'node;
                            };
                            if !painter.allows_node(key) || geometry.visible_bounds().is_none() {
                                break 'node;
                            }
                            // Widgets read their authored style: give them
                            // the app's element defaults too
                            let defaulted;
                            let authored = if self.element_defaults.changes_nodes()
                                && hyperchad_transformer::element_defaults::ElementKind::of(
                                    &authored.element,
                                )
                                .is_some()
                            {
                                let mut node = authored.clone_without_children();
                                self.element_defaults.apply_to_node(&mut node);
                                defaulted = node;
                                &defaulted
                            } else {
                                authored
                            };
                            let mut builder = egui::UiBuilder::new()
                                .id_salt(key)
                                .max_rect(geometry.border_box);
                            if let Some(parent) = self.document.parent(key) {
                                builder = builder.accessibility_parent(egui::Id::unique(parent));
                            }
                            ui.scope_builder(builder, |ui| {
                                ui.set_clip_rect(geometry.paint_clip);
                                match painter.paint_node(ui, stamp, authored, calculated, geometry)
                                {
                                    Ok(Some(output)) => {
                                        self.interactions.push(NodeInteraction { stamp, output });
                                    }
                                    Ok(None) => {}
                                    Err(error) => self.diagnostics.push(error),
                                }
                            });
                        }
                        // Scrollbars cover everything their container scrolls.
                        for (container, bar) in scrollbars.get(&key).into_iter().flatten() {
                            if let Some(node) = snapshot.node(*container) {
                                scroll_requests.extend(paint_scrollbar(
                                    ui,
                                    node,
                                    bar,
                                    &mut self.scroll_grab,
                                ));
                            }
                        }
                    }
                })
        };
        if let Some(ui) = root_ui {
            paint(ui);
        } else {
            ctx.root_ui(paint);
        }
        if !scroll_requests.is_empty() {
            self.pending_scroll = scroll_requests;
            ctx.request_repaint();
        }
        // Feed normalized platform facts and authoritative native widget facts to
        // G's persistent router. H consumes routed_events after this traversal.
        let mut released_gestures = BTreeMap::new();
        if let Some(interaction) = self
            .interactions
            .iter()
            .find(|interaction| interaction.output.response.has_focus())
        {
            let editing = self
                .document
                .get(interaction.stamp.key)
                .is_some_and(|node| {
                    matches!(
                        node.element,
                        hyperchad_transformer::Element::Input { .. }
                            | hyperchad_transformer::Element::Textarea { .. }
                    )
                });
            if let Err(error) = self.events.focus(
                &self.document,
                snapshot,
                Some(interaction.stamp.key),
                editing,
            ) {
                self.diagnostics.push(error.to_string());
            }
        }
        // Whether a finger is down: its presses long-press and pan, not drag.
        let mut touching = self.touch_scroll.touching();
        for event in raw_events {
            use crate::events::{InputEvent, PointerEvent};
            self.keyboard.observe(&event);
            match event {
                egui::Event::Touch { phase, .. } => {
                    touching = phase == egui::TouchPhase::Start
                        || (touching && phase == egui::TouchPhase::Move);
                }
                egui::Event::PointerMoved(position) => {
                    self.pending_inputs.push(InputEvent::PointerMoved(position));
                }
                egui::Event::PointerGone => self.pending_inputs.push(InputEvent::PointerDeparted),
                egui::Event::Key {
                    key,
                    physical_key,
                    pressed,
                    repeat,
                    modifiers,
                } => {
                    let native_event = egui::Event::Key {
                        key,
                        physical_key,
                        pressed,
                        repeat,
                        modifiers,
                    };
                    let editing_consumed = self.interactions.iter().any(|interaction| {
                        interaction.output.response.has_focus()
                            && self
                                .document
                                .get(interaction.stamp.key)
                                .is_some_and(|node| {
                                    matches!(
                                        node.element,
                                        hyperchad_transformer::Element::Input { .. }
                                            | hyperchad_transformer::Element::Textarea { .. }
                                    )
                                })
                    }) && (matches!(
                        key,
                        egui::Key::ArrowLeft
                            | egui::Key::ArrowRight
                            | egui::Key::ArrowUp
                            | egui::Key::ArrowDown
                            | egui::Key::Home
                            | egui::Key::End
                            | egui::Key::Backspace
                            | egui::Key::Delete
                            | egui::Key::Space
                    ) || ((modifiers.command || modifiers.ctrl)
                        && matches!(
                            key,
                            egui::Key::A
                                | egui::Key::C
                                | egui::Key::V
                                | egui::Key::X
                                | egui::Key::Y
                                | egui::Key::Z
                        )));
                    if let Some(keyboard) = self.keyboard.key(&native_event, editing_consumed) {
                        self.pending_inputs.push(InputEvent::Key(keyboard));
                    }
                }
                egui::Event::WindowFocused(focus) => {
                    self.pending_inputs.push(InputEvent::WindowFocus(focus));
                }
                egui::Event::PointerButton { pos, .. }
                    if scrollbar_hits.iter().any(|bar| bar.contains(pos)) => {}
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    ..
                } if if pressed {
                    over_popup(ctx, pos) && self.popup_presses.insert(button as u8)
                } else {
                    self.popup_presses.remove(&(button as u8))
                } => {}
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                } => {
                    let hit_widget = native_hit_owner(snapshot, pos, &self.interactions, |key| {
                        painter.allows_node(key)
                    });
                    let (gesture, native_widget) = if pressed {
                        self.pointer_gesture = self
                            .pointer_gesture
                            .checked_add(1)
                            .expect("pointer gesture exhausted");
                        let entry = (self.pointer_gesture, hit_widget);
                        self.active_gestures.insert(button as u8, entry);
                        entry
                    } else {
                        self.active_gestures
                            .remove(&(button as u8))
                            .unwrap_or((self.pointer_gesture, None))
                    };
                    if !pressed
                        && button == egui::PointerButton::Primary
                        && let Some(owner) = native_widget
                    {
                        released_gestures.insert(owner, gesture);
                    }
                    self.pending_inputs.push(InputEvent::Pointer(PointerEvent {
                        gesture,
                        position: pos,
                        button: native_pointer_button(button),
                        pressed,
                        modifiers: native_modifiers(modifiers),
                        native_widget,
                        touch: touching,
                    }));
                }
                _ => {}
            }
        }
        // This frame's keys were classified above; from the next frame on, no
        // composition survives a frame in which no text field held the IME.
        self.keyboard
            .release(ctx.output(|output| output.ime.is_some()));
        for input in std::mem::take(&mut self.pending_inputs) {
            match self.events.route(&self.document, snapshot, input) {
                Ok(events) => self.routed_events.extend(events),
                Err(error) => self.diagnostics.push(error.to_string()),
            }
        }
        for interaction in &self.interactions {
            use crate::events::{EventValue, InputEvent, WidgetEvent, WidgetEventKind};
            let mut facts = vec![WidgetEventKind::Focus {
                focused: interaction.output.response.has_focus(),
                editing: matches!(
                    self.document
                        .get(interaction.stamp.key)
                        .map(|node| &node.element),
                    Some(
                        hyperchad_transformer::Element::Input { .. }
                            | hyperchad_transformer::Element::Textarea { .. }
                    )
                ),
            }];
            if interaction.output.response.clicked() {
                facts.push(WidgetEventKind::Activate {
                    gesture: released_gestures.get(&interaction.stamp.key).copied(),
                });
            }
            let value = interaction.output.value.clone().map(EventValue::String);
            if let Some(value) = value {
                facts.push(WidgetEventKind::Change(value));
            }
            for kind in facts {
                match self.events.route(
                    &self.document,
                    snapshot,
                    InputEvent::Widget(WidgetEvent {
                        source: interaction.stamp,
                        kind,
                    }),
                ) {
                    Ok(events) => self.routed_events.extend(events),
                    Err(error) => self.diagnostics.push(error.to_string()),
                }
            }
        }
        for (source, value) in painter.take_changes() {
            use crate::events::{InputEvent, WidgetEvent, WidgetEventKind};
            match self.events.route(
                &self.document,
                snapshot,
                InputEvent::Widget(WidgetEvent {
                    source,
                    kind: WidgetEventKind::Change(value),
                }),
            ) {
                Ok(events) => self.routed_events.extend(events),
                Err(error) => self.diagnostics.push(error.to_string()),
            }
        }
        self.events.end_input_batch();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let now_ms = ctx.input(|input| (input.time.max(0.0) * 1000.0) as u64);
        match self
            .events
            .held_mouse_down(&self.document, snapshot, now_ms)
        {
            Ok((events, next)) => {
                self.routed_events.extend(events);
                if let Some(next) = next {
                    ctx.request_repaint_after(std::time::Duration::from_millis(
                        next.saturating_sub(now_ms),
                    ));
                }
            }
            Err(error) => self.diagnostics.push(error.to_string()),
        }
        if let Some(preview) = self.events.drag_preview(snapshot) {
            paint_drag_preview(ctx, snapshot, preview);
        }
        self.actions.sync_focus(
            self.interactions
                .iter()
                .find(|interaction| interaction.output.response.has_focus())
                .map(|interaction| interaction.stamp.key),
        );
        for event in &self.routed_events {
            if let Err(error) = self.actions.dispatch(&self.document, event, now_ms) {
                self.diagnostics.push(error);
            }
            let mut effects = self.actions.take_effects();
            self.navigation_effects
                .extend(effects.navigation.drain(..).map(|url| (event.source, url)));
            self.style_dirty |= effects.rebuild;
            self.action_effects.push(effects);
        }
        if let Err(error) = self.actions.tick(now_ms) {
            self.diagnostics.push(error);
        }
        let effects = self.actions.take_effects();
        self.style_dirty |= effects.rebuild;
        self.diagnostics.extend(effects.diagnostics.iter().cloned());
        self.action_effects.push(effects);
        for effects in &self.action_effects {
            for (key, focused) in &effects.focus {
                let result = match self.document.stamp(*key) {
                    Some(stamp) if *focused => painter.focus(ctx, stamp),
                    Some(stamp) => painter.blur(ctx, stamp),
                    None => Err("focus effect target is no longer mounted".to_owned()),
                };
                if let Err(error) = result {
                    self.diagnostics.push(error);
                }
            }
            for key in &effects.select_input {
                let result = self
                    .document
                    .stamp(*key)
                    .ok_or_else(|| "selection target is no longer mounted".to_owned())
                    .and_then(|stamp| painter.select_all(ctx, stamp));
                if let Err(error) = result {
                    self.diagnostics.push(error);
                }
            }
        }
        let scroll_targets: Vec<_> = self
            .action_effects
            .iter_mut()
            .flat_map(|effects| std::mem::take(&mut effects.scroll_into_view))
            .collect();
        for key in scroll_targets {
            if scroll_into_view(&self.document, snapshot, &mut self.scroll, key) {
                // Rebuild the geometry with the new offsets on the next frame.
                self.scroll_dirty = true;
            }
        }
        self.actions.sync_focus(
            self.interactions
                .iter()
                .find(|interaction| interaction.output.response.has_focus())
                .map(|interaction| interaction.stamp.key),
        );
        if self.action_dirty
            || self.style_dirty
            || self.scroll_dirty
            || self.actions.ui_states().revision() != self.ui_state.0
        {
            ctx.request_repaint();
        }
        if let Some(deadline) = self.actions.next_deadline() {
            ctx.request_repaint_after(std::time::Duration::from_millis(
                deadline.saturating_sub(now_ms),
            ));
        }
    }

    /// Required resource membership from current calculated participation and clipping.
    #[must_use]
    pub fn scene_images(&self, painter: &impl FramePainter) -> Vec<ElementStamp> {
        let Some(snapshot) = &self.geometry else {
            return Vec::new();
        };
        self.projected_paths
            .iter()
            .filter_map(|(path, key)| {
                let node = at_path(&self.roots, path)?;
                if !matches!(node.element, hyperchad_transformer::Element::Image { .. })
                    || !painter.allows_node(*key)
                    || snapshot.node(*key)?.visible_bounds().is_none()
                {
                    return None;
                }
                let mut opacity = 1.0;
                for length in 1..=path.len() {
                    opacity *= at_path(&self.roots, &path[..length])?
                        .calculated_opacity
                        .unwrap_or(1.0);
                }
                (opacity.is_finite() && opacity > 0.0)
                    .then(|| self.document.stamp(*key))
                    .flatten()
            })
            .collect()
    }

    /// Current geometry exists and every admitted mailbox item preceding it settled.
    #[must_use]
    pub const fn projection_ready(&self) -> bool {
        !self.backlog && self.geometry.is_some() && self.route_boundary.is_none()
    }

    #[must_use]
    pub fn ready(&self, painter: &impl FramePainter) -> bool {
        !self.backlog && self.geometry.is_some() && painter.pending_resources() == 0
    }
}

/// A dropdown's options open in its popup: they take no room in the page.
fn hide_dropdown_options(nodes: &mut [Container]) {
    for node in nodes {
        if crate::geometry::is_dropdown(node) {
            for option in &mut node.children {
                option.hidden = Some(true);
            }
        } else {
            hide_dropdown_options(&mut node.children);
        }
    }
}

/// Whether `pos` is over an egui popup, such as a dropdown's open list,
/// which takes the pointer from the page beneath it.
fn over_popup(ctx: &egui::Context, pos: egui::Pos2) -> bool {
    ctx.layer_id_at(pos)
        .is_some_and(|layer| matches!(layer.order, egui::Order::Foreground | egui::Order::Tooltip))
}

/// Paints an element being dragged: its outline follows the pointer over a
/// faint fill, the element it would drop on is outlined, and the cursor grabs.
fn paint_drag_preview(
    ctx: &egui::Context,
    snapshot: &GeometrySnapshot<ElementKey>,
    preview: crate::events::DragPreview,
) {
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::unique("hyperchad-drag-preview"),
    ));
    let accent = egui::Color32::from_rgb(0x8a, 0xaa, 0xff);
    if let Some(target) = preview.target.and_then(|key| snapshot.node(key)) {
        painter.rect_stroke(
            target.border_box.intersect(target.paint_clip),
            4.0,
            egui::Stroke::new(2.0, accent),
            egui::StrokeKind::Inside,
        );
    }
    painter.rect(
        preview.rect,
        4.0,
        egui::Color32::from_white_alpha(24),
        egui::Stroke::new(1.5, egui::Color32::from_white_alpha(160)),
        egui::StrokeKind::Inside,
    );
    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
}

fn native_hit_owner(
    snapshot: &GeometrySnapshot<ElementKey>,
    point: egui::Pos2,
    interactions: &[NodeInteraction],
    allows: impl Fn(ElementKey) -> bool,
) -> Option<ElementKey> {
    let mut key = snapshot.hit_test(point, |_| true);
    while let Some(current) = key {
        if allows(current)
            && interactions.iter().any(|interaction| {
                interaction.stamp.key == current
                    && interaction.output.response.enabled()
                    && interaction.output.response.sense.interactive()
            })
        {
            return Some(current);
        }
        key = snapshot.node(current)?.parent;
    }
    None
}

/// Consume screen-space wheel movement from the deepest clipped hit outward.
/// Each axis chains independently; fixed descendants start at their own DOM ancestors.
fn scroll_wheel(
    document: &Document,
    snapshot: &GeometrySnapshot<ElementKey>,
    offsets: &mut BTreeMap<ElementKey, egui::Vec2>,
    point: egui::Pos2,
    delta: egui::Vec2,
) -> bool {
    use hyperchad_transformer::models::LayoutOverflow;
    let mut remaining = delta;
    let mut current = snapshot.hit_test(point, |_| true);
    let mut changed = false;
    while let Some(key) = current {
        let Some(node) = snapshot.node(key) else {
            break;
        };
        current = node.parent;
        let Some(authored) = document.get(key) else {
            continue;
        };
        let zoom = node.transform.scale;
        let old = offsets
            .get(&key)
            .copied()
            .unwrap_or(node.scroll_offset)
            .clamp(egui::Vec2::ZERO, node.scroll_max);
        let mut next = old;
        for (axis, overflow) in [authored.overflow_x, authored.overflow_y]
            .into_iter()
            .enumerate()
        {
            if matches!(overflow, LayoutOverflow::Auto | LayoutOverflow::Scroll) {
                next[axis] = (old[axis] - remaining[axis] / zoom).clamp(0.0, node.scroll_max[axis]);
                remaining[axis] = (next[axis] - old[axis]).mul_add(zoom, remaining[axis]);
            }
        }
        if next != old {
            offsets.insert(key, next);
            changed = true;
        }
    }
    changed
}

/// Scroll every scrollable ancestor so `key` comes into view, innermost first:
/// its top aligns with the top of each scroll port (the browser's default
/// `scrollIntoView()`), and horizontally it scrolls the least distance needed.
/// Returns whether any offset changed.
fn scroll_into_view(
    document: &Document,
    snapshot: &GeometrySnapshot<ElementKey>,
    offsets: &mut BTreeMap<ElementKey, egui::Vec2>,
    key: ElementKey,
) -> bool {
    use hyperchad_transformer::models::LayoutOverflow;
    let scrolls = |overflow| matches!(overflow, LayoutOverflow::Auto | LayoutOverflow::Scroll);
    let Some(node) = snapshot.node(key) else {
        return false;
    };
    let mut target = node.border_box;
    let mut current = node.parent;
    let mut changed = false;
    while let Some(ancestor) = current.and_then(|key| snapshot.node(key)) {
        current = ancestor.parent;
        let Some(authored) = document.get(ancestor.key) else {
            continue;
        };
        let zoom = ancestor.transform.scale;
        let port = ancestor.padding_box;
        let old = offsets
            .get(&ancestor.key)
            .copied()
            .unwrap_or(ancestor.scroll_offset)
            .clamp(egui::Vec2::ZERO, ancestor.scroll_max);
        let mut next = old;
        if scrolls(authored.overflow_y) {
            next.y = old.y + (target.top() - port.top()) / zoom;
        }
        if scrolls(authored.overflow_x) {
            let before = target.left() - port.left();
            let after = target.right() - port.right();
            if before < 0.0 {
                next.x = old.x + before / zoom;
            } else if after > 0.0 {
                next.x = old.x + after.min(before) / zoom;
            }
        }
        let next = next.clamp(egui::Vec2::ZERO, ancestor.scroll_max);
        if next != old {
            offsets.insert(ancestor.key, next);
            target = target.translate(-(next - old) * zoom);
            changed = true;
        }
    }
    changed
}

/// Scrolls with a navigation key, from the focused node (unless it edits
/// text or is a native control) or else the hovered node.
fn scroll_key(
    document: &Document,
    snapshot: &GeometrySnapshot<ElementKey>,
    offsets: &mut BTreeMap<ElementKey, egui::Vec2>,
    (focused, pointer): (Option<ElementKey>, Option<egui::Pos2>),
    key: egui::Key,
) -> bool {
    use hyperchad_transformer::Element;
    if focused
        .and_then(|key| document.get(key))
        .is_some_and(|node| {
            matches!(
                node.element,
                Element::Input { .. } | Element::Textarea { .. } | Element::Select { .. }
            )
        })
    {
        return false;
    }
    let start = focused
        .filter(|key| snapshot.node(*key).is_some())
        .or_else(|| pointer.and_then(|point| snapshot.hit_test(point, |_| true)));
    let Some(start) = start else {
        return false;
    };
    let Some((container, offset)) = crate::scrollbar::key_scroll(snapshot, offsets, start, key)
    else {
        return false;
    };
    offsets.insert(container, offset);
    true
}

/// Paints one scrollbar and handles its pointer input. Returns the new
/// offset `(container, axis, offset)` for a thumb drag or a track click.
fn paint_scrollbar(
    ui: &egui::Ui,
    node: &crate::geometry::NodeGeometry<ElementKey>,
    bar: &crate::scrollbar::Scrollbar,
    grab: &mut Option<(ElementKey, usize, f32)>,
) -> Option<(ElementKey, usize, f32)> {
    let axis = bar.axis;
    let response = ui.interact(
        bar.track.intersect(node.paint_clip),
        egui::Id::unique(("hyperchad-scrollbar", node.key, axis)),
        egui::Sense::click_and_drag(),
    );
    let dragging = grab.is_some_and(|(key, grabbed, _)| key == node.key && grabbed == axis);
    bar.paint(
        &ui.painter().with_clip_rect(node.paint_clip),
        response.hovered() || dragging,
    );
    let pointer = response.interact_pointer_pos()?;
    if response.drag_started() {
        // Grab where the press happened, not where the drag was recognized.
        let origin = ui
            .input(|input| input.pointer.press_origin())
            .unwrap_or(pointer);
        *grab = bar
            .thumb
            .contains(origin)
            .then(|| (node.key, axis, origin[axis] - bar.thumb.min[axis]));
    }
    if response.drag_stopped() {
        *grab = None;
    }
    if response.dragged()
        && let Some((_, _, offset)) =
            grab.filter(|(key, grabbed, _)| *key == node.key && *grabbed == axis)
    {
        return Some((
            node.key,
            axis,
            bar.offset_for_thumb_start(node, pointer[axis] - offset),
        ));
    }
    if response.clicked() && !bar.thumb.contains(pointer) {
        return Some((node.key, axis, bar.offset_for_track_click(node, pointer)));
    }
    None
}

fn key_paths(document: &Document) -> BTreeMap<Vec<usize>, ElementKey> {
    fn collect(
        document: &Document,
        key: ElementKey,
        path: &[usize],
        paths: &mut BTreeMap<Vec<usize>, ElementKey>,
    ) {
        paths.insert(path.to_vec(), key);
        for (index, child) in document.children(key).into_iter().enumerate() {
            let mut child_path = path.to_vec();
            child_path.push(index);
            collect(document, child, &child_path, paths);
        }
    }
    let mut paths = BTreeMap::new();
    for (index, key) in document.root_keys().into_iter().enumerate() {
        collect(document, key, &[index], &mut paths);
    }
    paths
}

fn at_path_mut<'a>(roots: &'a mut [Container], path: &[usize]) -> Option<&'a mut Container> {
    let (first, rest) = path.split_first()?;
    let mut node = roots.get_mut(*first)?;
    for index in rest {
        node = node.children.get_mut(*index)?;
    }
    Some(node)
}

fn at_path<'a>(roots: &'a [Container], path: &[usize]) -> Option<&'a Container> {
    let (root, children) = path.split_first()?;
    let mut node = roots.get(*root)?;
    for index in children {
        node = node.children.get(*index)?;
    }
    Some(node)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::ViewOrigin;
    use crate::runtime::DocumentCommand;

    #[test]
    #[cfg(not(feature = "wgpu"))]
    fn native_renderer_selects_glow_without_wgpu() {
        assert_eq!(native_renderer(), eframe::Renderer::Glow);
    }

    #[test]
    #[cfg(feature = "wgpu")]
    fn native_renderer_prefers_wgpu_over_the_always_compiled_glow() {
        assert_eq!(native_renderer(), eframe::Renderer::Wgpu);
    }

    #[test]
    fn wheel_offsets_chain_at_inner_limit_and_respect_clip() {
        use hyperchad_transformer::models::LayoutOverflow;
        fn node(id: usize, y: f32, height: f32) -> Container {
            Container {
                id,
                calculated_x: Some(0.0),
                calculated_y: Some(y),
                calculated_width: Some(100.0),
                calculated_height: Some(height),
                ..Container::default()
            }
        }
        let mut root = node(1, 0.0, 100.0);
        root.overflow_y = LayoutOverflow::Scroll;
        let mut inner = node(2, 0.0, 80.0);
        inner.overflow_y = LayoutOverflow::Scroll;
        inner.children.push(node(3, 0.0, 200.0));
        root.children = vec![inner, node(4, 300.0, 20.0)];
        let mut document = Document::new();
        document
            .apply_view(
                hyperchad_renderer::View {
                    primary: Some(root.clone()),
                    ..Default::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        let paths = key_paths(&document);
        let viewport = GeometryViewport {
            rect: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 100.0)),
            zoom: 1.0,
        };
        let snapshot =
            GeometrySnapshot::build_roots(&[root], viewport, 0, &BTreeMap::new(), |path, _| {
                paths.get(path).copied()
            })
            .unwrap();
        let root_key = paths[&vec![0]];
        let inner_key = paths[&vec![0, 0]];
        let mut offsets = BTreeMap::new();
        assert!(!scroll_wheel(
            &document,
            &snapshot,
            &mut offsets,
            egui::pos2(150.0, 50.0),
            egui::vec2(0.0, -200.0)
        ));
        assert!(scroll_wheel(
            &document,
            &snapshot,
            &mut offsets,
            egui::pos2(20.0, 20.0),
            egui::vec2(0.0, -150.0)
        ));
        assert_eq!(offsets[&inner_key], egui::vec2(0.0, 120.0));
        assert_eq!(offsets[&root_key], egui::vec2(0.0, 30.0));
        assert!(scroll_wheel(
            &document,
            &snapshot,
            &mut offsets,
            egui::pos2(20.0, 20.0),
            egui::vec2(0.0, 150.0)
        ));
        assert_eq!(offsets[&inner_key], egui::Vec2::ZERO);
        assert_eq!(offsets[&root_key], egui::Vec2::ZERO);
    }

    #[test]
    fn facade_render_backpressures_before_first_frame() {
        use hyperchad_renderer::Renderer;
        use std::future::Future;
        let (custom, _) = flume::unbounded();
        let (resize, _) = flume::unbounded();
        let renderer = EguiRenderer::new(
            hyperchad_router::Router::new(),
            custom,
            resize,
            std::sync::Arc::new(hyperchad_router::ClientInfo::default()),
            Calc,
        );
        for _ in 0..256 {
            renderer
                .submit(hyperchad_renderer::View::default(), ViewOrigin::Navigation)
                .unwrap();
        }
        let mut pending = std::pin::pin!(renderer.render(hyperchad_renderer::View::default()));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(pending.as_mut().poll(&mut context).is_pending());
        let mut frame = renderer.take_frame(&egui::Context::default()).unwrap();
        let _ = frame.inbox.drain(&mut frame.document, 1, |_, _| {
            Err("unexpected canvas".to_owned())
        });
        assert!(matches!(
            pending.as_mut().poll(&mut context),
            std::task::Poll::Ready(Ok(()))
        ));
    }

    #[test]
    fn full_queues_delay_events_and_canvas_updates_instead_of_dropping_them() {
        use hyperchad_renderer::{
            Renderer,
            canvas::{CanvasAction, CanvasUpdate},
        };
        use std::future::Future;
        let (custom, _) = flume::unbounded();
        let (resize, _) = flume::unbounded();
        let renderer = EguiRenderer::new(
            hyperchad_router::Router::new(),
            custom,
            resize,
            std::sync::Arc::new(hyperchad_router::ClientInfo::default()),
            Calc,
        );
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let mut frame = renderer.take_frame(&egui::Context::default()).unwrap();

        // Fill the document mailbox; the canvas update waits for a slot.
        for _ in 0..crate::runtime::DEFAULT_DOCUMENT_CAPACITY {
            renderer
                .submit(hyperchad_renderer::View::default(), ViewOrigin::Navigation)
                .unwrap();
        }
        let mut canvas = std::pin::pin!(renderer.render_canvas(CanvasUpdate {
            target: "chart".into(),
            canvas_actions: vec![CanvasAction::Clear],
        }));
        assert!(canvas.as_mut().poll(&mut context).is_pending());
        let mut applied = Vec::new();
        let _ = frame.inbox.drain(&mut frame.document, 1, |_, _| {
            Err("unexpected canvas".to_owned())
        });
        assert!(matches!(
            canvas.as_mut().poll(&mut context),
            std::task::Poll::Ready(Ok(()))
        ));
        let _ = frame
            .inbox
            .drain(&mut frame.document, usize::MAX, |_, command| {
                applied.push(command);
                Err("recorded".to_owned())
            });
        assert_eq!(applied.len(), 1, "the delayed canvas update is delivered");

        // Fill the input queue; the named event waits for a slot.
        let receiver = frame.input_receiver.take().unwrap();
        let capacity = receiver.capacity().unwrap();
        for index in 0..capacity {
            assert!(matches!(
                std::pin::pin!(renderer.emit_event(format!("fill-{index}"), None))
                    .poll(&mut context),
                std::task::Poll::Ready(Ok(()))
            ));
        }
        let mut event = std::pin::pin!(renderer.emit_event("last".into(), Some("value".into())));
        assert!(event.as_mut().poll(&mut context).is_pending());
        assert!(receiver.try_recv().is_ok());
        assert!(matches!(
            event.as_mut().poll(&mut context),
            std::task::Poll::Ready(Ok(()))
        ));
        let last = receiver.try_iter().last();
        assert!(matches!(
            last,
            Some(crate::events::InputEvent::Named { name, .. }) if name == "last"
        ));
    }

    #[test]
    fn native_shutdown_closes_waiters_despite_live_facade_clones() {
        use std::future::Future;
        let (custom, _) = flume::unbounded();
        let (resize, _) = flume::unbounded();
        let renderer = EguiRenderer::new(
            hyperchad_router::Router::new(),
            custom,
            resize,
            std::sync::Arc::new(hyperchad_router::ClientInfo::default()),
            Calc,
        );
        let retained = renderer.clone();
        let receiver = renderer.take_response_receiver().unwrap();
        assert!(retained.take_response_receiver().is_err());
        let frame = renderer.take_frame(&egui::Context::default()).unwrap();
        let mut waiter = std::pin::pin!(retained.wait_for_navigation());
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        assert!(waiter.as_mut().poll(&mut context).is_pending());
        drop(frame);
        assert_eq!(
            waiter.as_mut().poll(&mut context),
            std::task::Poll::Ready(None)
        );
        assert!(receiver.is_disconnected());
    }

    #[test]
    fn metadata_delivery_is_bounded_and_shutdown_disconnects() {
        let (_, mut frame) = BackendFrame::new(Calc);
        let (sender, receiver) = flume::bounded(1);
        frame.response_sender = Some(sender);
        frame
            .response_effects
            .push(hyperchad_renderer::ResponseMetadata::default());
        let ctx = egui::Context::default();
        frame.flush_responses(&ctx);
        assert_eq!(receiver.len(), 1);
        frame
            .response_effects
            .push(hyperchad_renderer::ResponseMetadata::default());
        frame.flush_responses(&ctx);
        assert!(frame.response_sender.is_none());
        assert!(
            frame
                .diagnostics
                .iter()
                .any(|error| error.contains("fatal response delivery"))
        );
        assert!(receiver.try_recv().is_ok());
        assert_eq!(receiver.try_recv(), Err(flume::TryRecvError::Disconnected));
    }

    #[derive(Clone)]
    struct Calc;
    impl hyperchad_transformer::layout::Calc for Calc {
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
    impl EguiCalc for Calc {
        fn with_context(self, _: egui::Context) -> Self {
            self
        }
    }
    struct Probe;
    impl FramePainter for Probe {
        fn reconcile(&mut self, _: &Document, _: &[MutationSummary]) -> Result<(), String> {
            Ok(())
        }
        fn pending_resources(&self) -> usize {
            0
        }
        fn paint_node(
            &mut self,
            _: &mut egui::Ui,
            _: ElementStamp,
            _: &Container,
            _: &Container,
            _: &NodeGeometry<ElementKey>,
        ) -> Result<Option<NodeOutput>, String> {
            Ok(None)
        }
    }

    fn native_key(logical: egui::Key, physical: Option<egui::Key>) -> egui::Event {
        egui::Event::Key {
            key: logical,
            physical_key: physical,
            pressed: true,
            repeat: true,
            modifiers: egui::Modifiers {
                alt: true,
                ..egui::Modifiers::NONE
            },
        }
    }

    #[test]
    fn native_keyboard_preserves_distinct_physical_identity_without_guessing_location() {
        let keyboard = NativeKeyboardState::default();
        let key = keyboard
            .key(&native_key(egui::Key::A, Some(egui::Key::Q)), false)
            .unwrap();
        assert_eq!(key.key, "a");
        assert_eq!(key.code.as_deref(), Some("KeyQ"));
        assert!(key.repeat && key.modifiers.alt);
        assert!(
            keyboard
                .key(&native_key(egui::Key::A, None), false)
                .unwrap()
                .code
                .is_none()
        );
        for physical in [egui::Key::Num1, egui::Key::Enter, egui::Key::Slash] {
            assert!(
                keyboard
                    .key(&native_key(egui::Key::A, Some(physical)), false)
                    .unwrap()
                    .code
                    .is_none()
            );
        }
    }

    #[test]
    fn published_diagnostics_are_logged_once_and_bounded() {
        let (_handle, mut frame) = BackendFrame::new(Calc);
        for index in 0..super::MAX_RETAINED_DIAGNOSTICS + 10 {
            frame.diagnostics.push(format!("failure {index}"));
        }
        frame.publish_diagnostics();
        assert_eq!(frame.diagnostics.len(), super::MAX_RETAINED_DIAGNOSTICS);
        assert_eq!(frame.diagnostics[0], "failure 10");
        assert_eq!(frame.published_diagnostics, super::MAX_RETAINED_DIAGNOSTICS);
        frame.diagnostics.push("later".into());
        frame.publish_diagnostics();
        assert_eq!(frame.diagnostics.len(), super::MAX_RETAINED_DIAGNOSTICS);
        assert_eq!(frame.diagnostics.last().map(String::as_str), Some("later"));
        assert_eq!(
            frame.take_diagnostics().len(),
            super::MAX_RETAINED_DIAGNOSTICS
        );
        assert_eq!(frame.published_diagnostics, 0);
    }

    #[test]
    fn native_logical_keys_use_browser_key_names() {
        let keyboard = NativeKeyboardState::default();
        let name = |key, modifiers| {
            keyboard
                .key(
                    &egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    },
                    false,
                )
                .unwrap()
                .key
        };
        let plain = egui::Modifiers::NONE;
        for (key, expected) in [
            (egui::Key::Space, " "),
            (egui::Key::Slash, "/"),
            (egui::Key::Escape, "Escape"),
            (egui::Key::Enter, "Enter"),
            (egui::Key::ArrowLeft, "ArrowLeft"),
            (egui::Key::PageDown, "PageDown"),
            (egui::Key::K, "k"),
            (egui::Key::Num7, "7"),
            (egui::Key::Questionmark, "?"),
            (egui::Key::Backslash, "\\"),
            (egui::Key::F5, "F5"),
        ] {
            assert_eq!(name(key, plain), expected, "{key:?}");
        }
        assert_eq!(name(egui::Key::K, egui::Modifiers::SHIFT), "K");
        assert_eq!(name(egui::Key::Slash, egui::Modifiers::SHIFT), "/");
    }

    #[test]
    fn native_keyboard_composition_observes_event_order_and_persists_between_batches() {
        let mut keyboard = NativeKeyboardState::default();
        let key = native_key(egui::Key::Enter, None);
        let batch = [
            key.clone(),
            egui::Event::Ime(egui::ImeEvent::Preedit {
                text: "候補".into(),
                active_range_chars: None,
            }),
            key.clone(),
            egui::Event::Ime(egui::ImeEvent::Preedit {
                text: "候補".into(),
                active_range_chars: None,
            }),
            key.clone(),
        ];
        let mut states = Vec::new();
        for event in &batch {
            keyboard.observe(event);
            if let Some(key) = keyboard.key(event, false) {
                states.push(key.composing);
            }
        }
        assert_eq!(states, [false, true, true]);
        // A new frame/batch without IME updates must retain composition state.
        assert!(keyboard.key(&key, false).unwrap().composing);
        for terminal in [
            egui::Event::Ime(egui::ImeEvent::Commit("確定".into())),
            egui::Event::Ime(egui::ImeEvent::Preedit {
                text: String::new(),
                active_range_chars: None,
            }),
            egui::Event::WindowFocused(false),
        ] {
            keyboard.observe(&terminal);
            assert!(!keyboard.key(&key, false).unwrap().composing);
            keyboard.observe(&egui::Event::Ime(egui::ImeEvent::Preedit {
                text: "候補".into(),
                active_range_chars: None,
            }));
            assert!(keyboard.key(&key, false).unwrap().composing);
        }
    }

    /// Consumes IME events like egui's `TextEdit` and, while `ime` is set,
    /// holds the platform IME the way a focused text field does.
    struct Consuming {
        ime: bool,
    }

    impl FramePainter for Consuming {
        fn reconcile(&mut self, _: &Document, _: &[MutationSummary]) -> Result<(), String> {
            Ok(())
        }
        fn pending_resources(&self) -> usize {
            0
        }
        fn paint_node(
            &mut self,
            ui: &mut egui::Ui,
            _: ElementStamp,
            _: &Container,
            _: &Container,
            _: &NodeGeometry<ElementKey>,
        ) -> Result<Option<NodeOutput>, String> {
            // Match egui TextEdit's right to consume IME events. The production
            // adapter must already have its independent observation snapshot.
            ui.input_mut(|input| {
                input
                    .events
                    .retain(|event| !matches!(event, egui::Event::Ime(_)));
            });
            if self.ime {
                let rect = ui.max_rect();
                ui.ctx().output_mut(|output| {
                    output.ime = Some(egui::output::IMEOutput {
                        purpose: egui::IMEPurpose::Normal,
                        rect,
                        cursor_rect: rect,
                        should_interrupt_composition: false,
                    });
                });
            }
            Ok(None)
        }
    }

    fn ime_frame() -> BackendFrame<Calc> {
        let (handle, frame) = BackendFrame::new(Calc);
        handle
            .submit(DocumentCommand::Apply {
                view: hyperchad_renderer::View::from(Container {
                    id: 1,
                    calculated_x: Some(0.0),
                    calculated_y: Some(0.0),
                    calculated_width: Some(60.0),
                    calculated_height: Some(60.0),
                    ..Container::default()
                }),
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        frame
    }

    fn ime_pass(
        ctx: &egui::Context,
        frame: &mut BackendFrame<Calc>,
        painter: &mut Consuming,
        events: Vec<egui::Event>,
    ) {
        let mut input = overlap_input(None);
        input.events = events;
        let mut output = ctx.run_pass(input, |ctx| frame.frame(ctx, painter));
        output.textures_delta.clear();
    }

    #[test]
    fn native_composition_ends_once_no_text_field_holds_the_ime() {
        let mut frame = ime_frame();
        let ctx = egui::Context::default();
        let mut painter = Consuming { ime: true };
        let preedit = egui::Event::Ime(egui::ImeEvent::Preedit {
            text: "é".into(),
            active_range_chars: None,
        });
        ime_pass(&ctx, &mut frame, &mut painter, vec![preedit]);
        assert!(frame.keyboard.composing);
        // The field loses focus mid-composition: it keeps the preedit text and
        // the platform (X11 XIM) ends the composition without any IME event.
        painter.ime = false;
        let key = native_key(egui::Key::Escape, None);
        ime_pass(&ctx, &mut frame, &mut painter, vec![key.clone()]);
        assert!(!frame.keyboard.composing);
        assert!(!frame.keyboard.key(&key, false).unwrap().composing);
        // Frames without a field holding the IME stay out of composition.
        ime_pass(&ctx, &mut frame, &mut painter, Vec::new());
        assert!(!frame.keyboard.composing);
    }

    #[test]
    fn native_frame_uses_prepaint_snapshot_when_widget_consumes_ime_events() {
        let mut frame = ime_frame();
        let ctx = egui::Context::default();
        let mut painter = Consuming { ime: true };
        let mut input = overlap_input(None);
        input.events = vec![
            egui::Event::Ime(egui::ImeEvent::Preedit {
                text: "候補".into(),
                active_range_chars: None,
            }),
            native_key(egui::Key::Enter, None),
        ];
        let _ = {
            let mut output = ctx.run_pass(input, |ctx| {
                frame.frame(ctx, &mut painter);
                assert!(!ctx.input(|input| {
                    input
                        .events
                        .iter()
                        .any(|event| matches!(event, egui::Event::Ime(_)))
                }));
            });
            output.textures_delta.clear();
            output
        };
        assert!(frame.keyboard.composing);
        let _ = {
            let mut output =
                ctx.run_pass(overlap_input(None), |ctx| frame.frame(ctx, &mut painter));
            output.textures_delta.clear();
            output
        };
        assert!(frame.keyboard.composing);
        let mut input = overlap_input(None);
        input.events = vec![egui::Event::Ime(egui::ImeEvent::Commit("確定".into()))];
        let _ = {
            let mut output = ctx.run_pass(input, |ctx| frame.frame(ctx, &mut painter));
            output.textures_delta.clear();
            output
        };
        assert!(!frame.keyboard.composing);
    }

    fn overlap_input(pressed: Option<bool>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(100.0, 100.0),
            )),
            events: pressed.map_or_else(Vec::new, |pressed| {
                vec![
                    egui::Event::PointerMoved(egui::pos2(20.0, 20.0)),
                    egui::Event::PointerButton {
                        pos: egui::pos2(20.0, 20.0),
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]
            }),
            ..Default::default()
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)] // Full native pointer/scroll sequence.
    fn sticky_paint_order_matches_overlap_click_owner_after_preorder_preparation() {
        use hyperchad_transformer::models::Position;
        #[derive(Default)]
        struct Recording {
            prepared: Vec<usize>,
            painted: Vec<usize>,
        }
        impl FramePainter for Recording {
            fn reconcile(&mut self, _: &Document, _: &[MutationSummary]) -> Result<(), String> {
                self.prepared.clear();
                self.painted.clear();
                Ok(())
            }
            fn pending_resources(&self) -> usize {
                0
            }
            fn prepare_node(
                &mut self,
                _: ElementStamp,
                authored: &Container,
                _: &Container,
                _: &NodeGeometry<ElementKey>,
            ) -> Result<(), String> {
                self.prepared.push(authored.id);
                Ok(())
            }
            fn paint_node(
                &mut self,
                ui: &mut egui::Ui,
                stamp: ElementStamp,
                authored: &Container,
                _: &Container,
                geometry: &NodeGeometry<ElementKey>,
            ) -> Result<Option<NodeOutput>, String> {
                self.painted.push(authored.id);
                Ok(Some(NodeOutput {
                    response: ui.interact(
                        geometry.border_box,
                        egui::Id::unique(stamp.key),
                        egui::Sense::click(),
                    ),
                    value: None,
                }))
            }
        }
        let node = |id| Container {
            id,
            calculated_x: Some(0.0),
            calculated_y: Some(0.0),
            calculated_width: Some(60.0),
            calculated_height: Some(60.0),
            ..Container::default()
        };
        let mut sticky = node(2);
        sticky.position = Some(Position::Sticky);
        sticky.top = Some(0.into());
        sticky.children.push(node(3));
        let root = Container {
            id: 1,
            children: vec![sticky, node(4)],
            ..Container::default()
        };
        let (handle, mut frame) = BackendFrame::new(Calc);
        handle
            .submit(DocumentCommand::Apply {
                view: hyperchad_renderer::View::from(root),
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let ctx = egui::Context::default();
        let mut painter = Recording::default();
        let _ = {
            let mut output =
                ctx.run_pass(overlap_input(None), |ctx| frame.frame(ctx, &mut painter));
            output.textures_delta.clear();
            output
        };
        assert_eq!(painter.prepared, vec![1, 2, 3, 4]);
        assert_eq!(painter.painted, vec![1, 4, 2, 3]);
        let _ = {
            let mut output = ctx.run_pass(overlap_input(Some(true)), |ctx| {
                frame.frame(ctx, &mut painter);
            });
            output.textures_delta.clear();
            output
        };
        let _ = {
            let mut output = ctx.run_pass(overlap_input(Some(false)), |ctx| {
                frame.frame(ctx, &mut painter);
            });
            output.textures_delta.clear();
            output
        };
        let clicked: Vec<_> = frame
            .interactions
            .iter()
            .filter(|x| x.output.response.clicked())
            .map(|x| frame.document.get(x.stamp.key).unwrap().id)
            .collect();
        assert_eq!(clicked, vec![3]);
        let hit = frame
            .geometry
            .as_ref()
            .unwrap()
            .hit_test(egui::pos2(20.0, 20.0), |_| true)
            .unwrap();
        assert_eq!(frame.document.get(hit).unwrap().id, 3);
    }

    #[test]
    fn invalidated_projection_does_not_consume_wheel_using_old_scroll_limits() {
        use hyperchad_transformer::models::LayoutOverflow;
        let (handle, mut frame) = BackendFrame::new(Calc);
        let root = Container {
            id: 1,
            calculated_width: Some(100.0),
            calculated_height: Some(100.0),
            overflow_y: LayoutOverflow::Scroll,
            children: vec![Container {
                id: 2,
                calculated_x: Some(0.0),
                calculated_y: Some(0.0),
                calculated_width: Some(100.0),
                calculated_height: Some(400.0),
                ..Container::default()
            }],
            ..Container::default()
        };
        handle
            .submit(DocumentCommand::Apply {
                view: hyperchad_renderer::View {
                    primary: Some(root),
                    ..Default::default()
                },
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let ctx = egui::Context::default();
        let mut painter = Probe;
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
                    frame.frame(ctx, &mut painter);
                },
            );
            output.textures_delta.clear();
            output
        };
        assert!(
            frame
                .geometry
                .as_ref()
                .unwrap()
                .paint_order()
                .any(|node| node.scroll_max.y > 0.0)
        );
        frame.action_dirty = true;
        let input = || egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(egui::pos2(20.0, 20.0)),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    delta: egui::vec2(0.0, -30.0),
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        let _ = {
            let mut output = ctx.run_pass(input(), |ctx| frame.frame(ctx, &mut painter));
            output.textures_delta.clear();
            output
        };
        assert_eq!(frame.scroll, BTreeMap::new());
        let _ = {
            let mut output = ctx.run_pass(input(), |ctx| frame.frame(ctx, &mut painter));
            output.textures_delta.clear();
            output
        };
        assert!(frame.scroll.values().any(|offset| offset.y > 0.0));
    }

    #[test]
    fn preinit_mailbox_budget_and_backlog_are_observable() {
        let (handle, inbox) = crate::runtime::document_channel_with_capacity(
            std::num::NonZeroUsize::new(512).unwrap(),
        );
        let mut frame = BackendFrame::new(Calc).1;
        frame.inbox = inbox;
        for _ in 0..257 {
            handle
                .submit(DocumentCommand::Apply {
                    view: hyperchad_renderer::View::default(),
                    origin: ViewOrigin::Navigation,
                })
                .unwrap();
        }
        let ctx = egui::Context::default();
        let mut painter = Probe;
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                frame.frame(ctx, &mut painter);
            });
            output.textures_delta.clear();
            output
        };
        assert!(frame.backlog);
        assert!(!frame.ready(&painter));
        let _ = {
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                frame.frame(ctx, &mut painter);
            });
            output.textures_delta.clear();
            output
        };
        assert!(!frame.backlog);
    }

    #[test]
    fn duplicate_source_ids_keep_distinct_path_keys() {
        let (handle, mut frame) = BackendFrame::new(Calc);
        let root = Container {
            id: 7,
            children: vec![Container {
                id: 7,
                ..Container::default()
            }],
            ..Container::default()
        };
        handle
            .submit(DocumentCommand::Apply {
                view: hyperchad_renderer::View {
                    primary: Some(root),
                    ..Default::default()
                },
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let _ = frame.inbox.drain(&mut frame.document, 256, |_, _| {
            Err("unexpected canvas".to_owned())
        });
        let paths = key_paths(&frame.document);
        assert_eq!(paths.len(), 2);
        assert_ne!(paths[&vec![0]], paths[&vec![0, 0]]);
    }

    /// Fails every calculation while its flag is set.
    #[derive(Clone)]
    struct FlakyCalc(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl hyperchad_transformer::layout::Calc for FlakyCalc {
        fn try_calc(
            &self,
            _: &mut Container,
        ) -> Result<bool, hyperchad_transformer::layout::LayoutError> {
            if self.0.load(std::sync::atomic::Ordering::SeqCst) {
                Err(hyperchad_transformer::layout::LayoutError {
                    path: vec![0],
                    kind: hyperchad_transformer::layout::LayoutErrorKind::InvalidGeometry,
                })
            } else {
                Ok(false)
            }
        }
        fn calc(&self, _: &mut Container) -> bool {
            false
        }
    }
    impl EguiCalc for FlakyCalc {
        fn with_context(self, _: egui::Context) -> Self {
            self
        }
    }

    #[derive(Default)]
    struct CountingProbe(Vec<usize>);
    impl FramePainter for CountingProbe {
        fn reconcile(&mut self, _: &Document, _: &[MutationSummary]) -> Result<(), String> {
            Ok(())
        }
        fn pending_resources(&self) -> usize {
            0
        }
        fn paint_node(
            &mut self,
            _: &mut egui::Ui,
            _: ElementStamp,
            _: &Container,
            calculated: &Container,
            _: &NodeGeometry<ElementKey>,
        ) -> Result<Option<NodeOutput>, String> {
            self.0.push(calculated.id);
            Ok(None)
        }
    }

    fn sized_view(ids: &[usize]) -> hyperchad_renderer::View {
        hyperchad_renderer::View {
            primary: Some(Container {
                id: 1,
                calculated_width: Some(100.0),
                calculated_height: Some(100.0),
                children: ids
                    .iter()
                    .map(|&id| Container {
                        id,
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_width: Some(10.0),
                        calculated_height: Some(10.0),
                        ..Container::default()
                    })
                    .collect(),
                ..Container::default()
            }),
            ..Default::default()
        }
    }

    fn run_frame(
        ctx: &egui::Context,
        frame: &mut BackendFrame<FlakyCalc>,
        painter: &mut CountingProbe,
    ) {
        painter.0.clear();
        let mut output = ctx.run_pass(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(100.0, 100.0),
                )),
                ..Default::default()
            },
            |ctx| frame.frame(ctx, painter),
        );
        output.textures_delta.clear();
    }

    #[test]
    fn layout_failure_keeps_painting_the_last_good_frame() {
        let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (handle, mut frame) = BackendFrame::new(FlakyCalc(fail.clone()));
        handle
            .submit(DocumentCommand::Apply {
                view: sized_view(&[2, 3]),
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let ctx = egui::Context::default();
        let mut painter = CountingProbe::default();
        run_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(painter.0, vec![1, 2, 3]);
        let revision = frame.revision;

        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        frame.action_dirty = true;
        run_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(
            painter.0,
            vec![1, 2, 3],
            "the last good frame is still painted"
        );
        assert_eq!(frame.revision, revision);
        assert!(frame.geometry.is_some());
        assert!(
            frame
                .take_diagnostics()
                .iter()
                .any(|message| message.starts_with("layout failed"))
        );
        // The failure is reported once, not recalculated and repeated every frame.
        run_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(painter.0, vec![1, 2, 3]);
        assert_eq!(frame.take_diagnostics(), Vec::<String>::new());

        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        frame.action_dirty = true;
        run_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(painter.0, vec![1, 2, 3]);
        assert!(frame.revision > revision);
    }

    #[test]
    fn layout_failure_after_a_document_change_drops_removed_nodes() {
        let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (handle, mut frame) = BackendFrame::new(FlakyCalc(fail.clone()));
        handle
            .submit(DocumentCommand::Apply {
                view: sized_view(&[2, 3]),
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let ctx = egui::Context::default();
        let mut painter = CountingProbe::default();
        run_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(painter.0, vec![1, 2, 3]);

        fail.store(true, std::sync::atomic::Ordering::SeqCst);
        handle
            .submit(DocumentCommand::Apply {
                view: sized_view(&[4]),
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        frame.invalidate_document();
        run_frame(&ctx, &mut frame, &mut painter);
        let geometry = frame.geometry.as_ref().expect("last good geometry is kept");
        assert!(
            geometry
                .paint_order()
                .all(|node| frame.document.get(node.key).is_some()),
            "no removed node stays routable"
        );
        assert!(!painter.0.contains(&4), "nothing is painted without layout");
        assert!(
            frame
                .take_diagnostics()
                .iter()
                .any(|message| message.starts_with("layout failed"))
        );
    }

    /// Counts `prepare_node` and `place_node` calls.
    #[derive(Default)]
    struct PrepareProbe(usize, usize);
    impl FramePainter for PrepareProbe {
        fn reconcile(&mut self, _: &Document, _: &[MutationSummary]) -> Result<(), String> {
            Ok(())
        }
        fn pending_resources(&self) -> usize {
            0
        }
        fn prepare_node(
            &mut self,
            _: ElementStamp,
            _: &Container,
            _: &Container,
            _: &NodeGeometry<ElementKey>,
        ) -> Result<(), String> {
            self.0 += 1;
            Ok(())
        }
        fn place_node(
            &mut self,
            _: ElementStamp,
            _: &Container,
            _: &Container,
            _: &NodeGeometry<ElementKey>,
        ) -> Result<(), String> {
            self.1 += 1;
            Ok(())
        }
        fn paint_node(
            &mut self,
            _: &mut egui::Ui,
            _: ElementStamp,
            _: &Container,
            _: &Container,
            _: &NodeGeometry<ElementKey>,
        ) -> Result<Option<NodeOutput>, String> {
            Ok(None)
        }
    }

    #[test]
    fn idle_frames_reuse_prepared_nodes_until_the_document_changes() {
        let (handle, mut frame) = BackendFrame::new(Calc);
        handle
            .submit(DocumentCommand::Apply {
                view: sized_view(&[2, 3]),
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let ctx = egui::Context::default();
        let mut painter = PrepareProbe::default();
        let run = |frame: &mut BackendFrame<Calc>, painter: &mut PrepareProbe| {
            painter.0 = 0;
            let mut output = ctx.run_pass(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(100.0, 100.0),
                    )),
                    ..Default::default()
                },
                |ctx| frame.frame(ctx, painter),
            );
            output.textures_delta.clear();
            painter.0
        };
        assert_eq!(run(&mut frame, &mut painter), 3);
        assert_eq!(
            run(&mut frame, &mut painter),
            0,
            "an idle frame prepares nothing"
        );
        handle
            .submit(DocumentCommand::Apply {
                view: sized_view(&[4]),
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        assert_eq!(run(&mut frame, &mut painter), 2);
        assert_eq!(run(&mut frame, &mut painter), 0);
    }

    /// Counts layout passes.
    #[derive(Clone, Default)]
    struct CountingCalc(std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl hyperchad_transformer::layout::Calc for CountingCalc {
        fn try_calc(
            &self,
            _: &mut Container,
        ) -> Result<bool, hyperchad_transformer::layout::LayoutError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(false)
        }
        fn calc(&self, _: &mut Container) -> bool {
            false
        }
    }
    impl EguiCalc for CountingCalc {
        fn with_context(self, _: egui::Context) -> Self {
            self
        }
    }

    #[test]
    fn wheel_scrolling_rebuilds_geometry_without_layout() {
        use hyperchad_transformer::models::LayoutOverflow;
        let calc = CountingCalc::default();
        let (handle, mut frame) = BackendFrame::new(calc.clone());
        let mut view = sized_view(&[2]);
        let root = view.primary.as_mut().unwrap();
        root.overflow_y = LayoutOverflow::Scroll;
        root.children[0].calculated_height = Some(300.0);
        handle
            .submit(DocumentCommand::Apply {
                view,
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let ctx = egui::Context::default();
        let mut painter = PrepareProbe::default();
        let run = |frame: &mut BackendFrame<CountingCalc>,
                   events: Vec<egui::Event>,
                   painter: &mut PrepareProbe| {
            let mut output = ctx.run_pass(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(100.0, 100.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| frame.frame(ctx, painter),
            );
            output.textures_delta.clear();
        };
        let point = egui::pos2(50.0, 50.0);
        run(
            &mut frame,
            vec![egui::Event::PointerMoved(point)],
            &mut painter,
        );
        let layouts = calc.0.load(std::sync::atomic::Ordering::SeqCst);
        let child = frame.document.keys()[1];
        let top = |frame: &BackendFrame<CountingCalc>| {
            frame
                .geometry
                .as_ref()
                .unwrap()
                .node(child)
                .unwrap()
                .border_box
                .top()
        };
        let before = top(&frame);
        painter = PrepareProbe::default();
        run(
            &mut frame,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                delta: egui::vec2(0.0, -40.0),
                modifiers: egui::Modifiers::NONE,
            }],
            &mut painter,
        );
        assert_eq!(
            (painter.0, painter.1),
            (0, 2),
            "scrolling only placed the moved nodes again"
        );
        assert!(
            (before - top(&frame) - 40.0).abs() < 0.01,
            "the content scrolled"
        );
        assert_eq!(
            calc.0.load(std::sync::atomic::Ordering::SeqCst),
            layouts,
            "scrolling ran no layout"
        );
    }

    #[test]
    fn hover_backgrounds_restyle_without_layout_but_display_relayouts() {
        use hyperchad_actions::{Action, ActionTrigger, ActionType, ElementTarget, StyleAction};
        let hover = |action| Action {
            trigger: ActionTrigger::Hover,
            effect: ActionType::Style {
                target: ElementTarget::SelfTarget,
                action,
            }
            .into(),
        };
        let calc = CountingCalc::default();
        let (handle, mut frame) = BackendFrame::new(calc.clone());
        let mut view = sized_view(&[2, 3]);
        let root = view.primary.as_mut().unwrap();
        root.children[0].actions = vec![hover(StyleAction::SetBackground(Some("#ff0000".into())))];
        root.children[1].calculated_x = Some(50.0);
        root.children[1].actions = vec![hover(StyleAction::SetDisplay(false))];
        handle
            .submit(DocumentCommand::Apply {
                view,
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let ctx = egui::Context::default();
        let mut painter = PrepareProbe::default();
        let mut time = 0.0;
        let mut run = |frame: &mut BackendFrame<CountingCalc>, events: Vec<egui::Event>| {
            time += 0.1;
            let mut output = ctx.run_pass(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(100.0, 100.0),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| frame.frame(ctx, &mut painter),
            );
            output.textures_delta.clear();
        };
        let layouts = || calc.0.load(std::sync::atomic::Ordering::SeqCst);
        let background = |frame: &BackendFrame<CountingCalc>| frame.roots[0].children[0].background;

        run(&mut frame, vec![]);
        let settled = layouts();
        run(
            &mut frame,
            vec![egui::Event::PointerMoved(egui::pos2(5.0, 5.0))],
        );
        run(&mut frame, vec![]);
        assert_eq!(
            background(&frame),
            Some(hyperchad_color::Color::from_hex("#ff0000"))
        );
        run(
            &mut frame,
            vec![egui::Event::PointerMoved(egui::pos2(30.0, 80.0))],
        );
        run(&mut frame, vec![]);
        assert_eq!(
            background(&frame),
            None,
            "leaving restores the authored background"
        );
        assert_eq!(layouts(), settled, "background hovers ran no layout");

        run(
            &mut frame,
            vec![egui::Event::PointerMoved(egui::pos2(55.0, 5.0))],
        );
        run(&mut frame, vec![]);
        assert!(layouts() > settled, "a display change lays out again");
        assert_eq!(frame.roots[0].children[1].hidden, Some(true));
    }

    #[test]
    fn applied_view_titles_set_the_window_title_and_none_keeps_it() {
        let (handle, mut frame) = BackendFrame::new(Calc);
        let ctx = egui::Context::default();
        let mut painter = PrepareProbe::default();
        let mut apply = |frame: &mut BackendFrame<Calc>, view: hyperchad_renderer::View| {
            handle
                .submit(DocumentCommand::Apply {
                    view,
                    origin: ViewOrigin::Navigation,
                })
                .unwrap();
            let mut output = ctx.run_pass(egui::RawInput::default(), |ctx| {
                frame.frame(ctx, &mut painter);
            });
            output.textures_delta.clear();
            output
                .viewport_output
                .remove(&egui::ViewportId::ROOT)
                .map_or_default(|output| output.commands)
                .into_iter()
                .filter_map(|command| match command {
                    egui::ViewportCommand::Title(title) => Some(title),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let titled = |ids: &[usize], title: &str| sized_view(ids).with_title(title);
        assert_eq!(apply(&mut frame, titled(&[2], "Albums")), ["Albums"]);
        assert_eq!(frame.title(), Some("Albums"));
        // No title, or the same one, leaves the window alone.
        assert_eq!(apply(&mut frame, sized_view(&[3])), Vec::<String>::new());
        assert_eq!(
            apply(&mut frame, titled(&[4], "Albums")),
            Vec::<String>::new()
        );
        assert_eq!(frame.title(), Some("Albums"));
        // A partial update may retitle the page as well.
        let partial = hyperchad_renderer::View::builder()
            .with_title("Album")
            .build();
        assert_eq!(apply(&mut frame, partial), ["Album"]);
        // A page the document drops does not retitle the window.
        let mut newer = titled(&[5], "Artists");
        newer.sequence = Some(hyperchad_renderer::NavigationSequence(2));
        assert_eq!(apply(&mut frame, newer), ["Artists"]);
        let mut stale = titled(&[6], "Settings");
        stale.sequence = Some(hyperchad_renderer::NavigationSequence(1));
        assert_eq!(apply(&mut frame, stale), Vec::<String>::new());
        assert_eq!(frame.title(), Some("Artists"));
    }

    #[test]
    fn init_background_is_painted_beneath_the_document() {
        let (handle, mut frame) = BackendFrame::new(Calc);
        frame.set_background(Some(hyperchad_renderer::Color {
            r: 10,
            g: 20,
            b: 30,
            a: None,
        }));
        let ctx = egui::Context::default();
        let mut painter = Probe;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 80.0));
        let mut run = |frame: &mut BackendFrame<Calc>| {
            let mut output = ctx.run_pass(
                egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| frame.frame(ctx, &mut painter),
            );
            output.textures_delta.clear();
            output.shapes
        };
        let background = |shapes: &[egui::epaint::ClippedShape]| {
            shapes.first().and_then(|shape| match &shape.shape {
                egui::Shape::Rect(rect) => Some((rect.rect, rect.fill)),
                _ => None,
            })
        };
        let expected = Some((screen, egui::Color32::from_rgb(10, 20, 30)));
        // Before any document, and under a laid-out document.
        assert_eq!(background(&run(&mut frame)), expected);
        handle
            .submit(DocumentCommand::Apply {
                view: sized_view(&[2]),
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        assert_eq!(background(&run(&mut frame)), expected);
        assert!(frame.geometry.is_some());
    }

    /// Records the first child's `hidden` as each layout pass sees it.
    #[derive(Clone, Default)]
    struct HiddenProbeCalc(std::sync::Arc<std::sync::Mutex<Vec<Option<bool>>>>);
    impl hyperchad_transformer::layout::Calc for HiddenProbeCalc {
        fn try_calc(
            &self,
            tree: &mut Container,
        ) -> Result<bool, hyperchad_transformer::layout::LayoutError> {
            self.0
                .lock()
                .unwrap()
                .push(tree.children.first().and_then(|child| child.hidden));
            Ok(false)
        }
        fn calc(&self, _: &mut Container) -> bool {
            false
        }
    }
    impl EguiCalc for HiddenProbeCalc {
        fn with_context(self, _: egui::Context) -> Self {
            self
        }
    }

    #[test]
    fn responsive_overrides_follow_the_viewport_before_layout() {
        use hyperchad_transformer::{
            ConfigOverride, Number, OverrideCondition, OverrideItem, ResponsiveTrigger,
        };
        let calc = HiddenProbeCalc::default();
        let (handle, mut frame) = BackendFrame::new(calc.clone());
        let mut view = sized_view(&[2]);
        view.primary.as_mut().unwrap().children[0].overrides = vec![ConfigOverride {
            condition: OverrideCondition::ResponsiveTarget {
                name: "narrow".into(),
            },
            overrides: vec![OverrideItem::Hidden(true)],
            default: Some(OverrideItem::Hidden(false)),
        }];
        handle
            .submit(DocumentCommand::Apply {
                view,
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let ctx = egui::Context::default();
        let mut painter = Probe;
        let mut run = |frame: &mut BackendFrame<HiddenProbeCalc>, width: f32| {
            let mut output = ctx.run_pass(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 100.0),
                    )),
                    ..Default::default()
                },
                |ctx| frame.frame(ctx, &mut painter),
            );
            output.textures_delta.clear();
        };
        let seen = |calc: &HiddenProbeCalc| calc.0.lock().unwrap().last().copied().flatten();

        // An unregistered trigger never matches: its default applies.
        run(&mut frame, 100.0);
        assert_eq!(seen(&calc), Some(false));

        // Registering a trigger lays the document out again.
        frame.responsive_triggers().insert(
            "narrow".into(),
            ResponsiveTrigger::MaxWidth(Number::Integer(150)),
        );
        run(&mut frame, 100.0);
        assert_eq!(seen(&calc), Some(true));

        // Resizing past the breakpoint re-resolves before the next layout.
        run(&mut frame, 200.0);
        assert_eq!(seen(&calc), Some(false));
        run(&mut frame, 120.0);
        assert_eq!(seen(&calc), Some(true));

        // The authored document keeps its own value.
        let key = frame.document.keys()[1];
        assert_eq!(frame.document.get(key).unwrap().hidden, None);
    }

    /// Runs one 100×100 frame.
    fn run_probe_frame(
        ctx: &egui::Context,
        frame: &mut BackendFrame<HiddenProbeCalc>,
        painter: &mut Probe,
    ) {
        let mut output = ctx.run_pass(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(100.0, 100.0),
                )),
                ..Default::default()
            },
            |ctx| frame.frame(ctx, painter),
        );
        output.textures_delta.clear();
    }

    fn ui_state_override(value: &str, hidden: bool) -> hyperchad_transformer::ConfigOverride {
        hyperchad_transformer::ConfigOverride {
            condition: hyperchad_transformer::OverrideCondition::UiState {
                key: "sidebar".into(),
                value: value.into(),
            },
            overrides: vec![hyperchad_transformer::OverrideItem::Hidden(hidden)],
            default: None,
        }
    }

    #[test]
    fn ui_states_restyle_without_a_new_document_outrank_breakpoints_and_last_across_pages() {
        use hyperchad_transformer::{
            ConfigOverride, Number, OverrideCondition, OverrideItem, ResponsiveTrigger,
        };
        let calc = HiddenProbeCalc::default();
        let (handle, mut frame) = BackendFrame::new(calc.clone());
        // The UI state's condition comes first, so only its precedence (not
        // the order they're written in) can make it outrank the breakpoint.
        let navigate = |ids: &[usize]| {
            let mut view = sized_view(ids);
            view.primary.as_mut().unwrap().children[0].overrides = vec![
                ui_state_override("collapsed", true),
                ConfigOverride {
                    condition: OverrideCondition::ResponsiveTarget {
                        name: "narrow".into(),
                    },
                    overrides: vec![OverrideItem::Hidden(false)],
                    default: None,
                },
            ];
            handle
                .submit(DocumentCommand::Apply {
                    view,
                    origin: ViewOrigin::Navigation,
                })
                .unwrap();
        };
        navigate(&[2]);
        let ctx = egui::Context::default();
        let mut painter = Probe;
        let seen = |calc: &HiddenProbeCalc| calc.0.lock().unwrap().last().copied().flatten();
        let layouts = |calc: &HiddenProbeCalc| calc.0.lock().unwrap().len();

        // An unset state never matches.
        run_probe_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(seen(&calc), None);

        // Setting it lays the same document out again with its style.
        let before = layouts(&calc);
        assert!(frame.ui_states().set("sidebar", "collapsed"));
        run_probe_frame(&ctx, &mut frame, &mut painter);
        assert!(layouts(&calc) > before);
        assert_eq!(seen(&calc), Some(true));

        // Setting the value it already has changes nothing.
        assert!(!frame.ui_states().set("sidebar", "collapsed"));
        let before = layouts(&calc);
        run_probe_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(layouts(&calc), before);

        // A matching breakpoint doesn't outrank the UI state...
        frame.responsive_triggers().insert(
            "narrow".into(),
            ResponsiveTrigger::MaxWidth(Number::Integer(150)),
        );
        run_probe_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(seen(&calc), Some(true));

        // ...but applies once the state no longer matches.
        frame.ui_states().set("sidebar", "expanded");
        run_probe_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(seen(&calc), Some(false));

        // The state lasts across navigation to a new document.
        frame.ui_states().set("sidebar", "collapsed");
        navigate(&[3]);
        run_probe_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(seen(&calc), Some(true));
        assert_eq!(
            frame.ui_states().get("sidebar").as_deref(),
            Some("collapsed")
        );

        // The authored document keeps its own value.
        let key = frame.document.keys()[1];
        assert_eq!(frame.document.get(key).unwrap().hidden, None);
    }

    #[test]
    fn action_styles_outrank_ui_states_in_the_frame() {
        use hyperchad_actions::{ActionTrigger, ActionType};
        let calc = HiddenProbeCalc::default();
        let (handle, mut frame) = BackendFrame::new(calc.clone());
        let mut view = sized_view(&[2]);
        let root = view.primary.as_mut().unwrap();
        root.actions = vec![hyperchad_actions::Action {
            trigger: ActionTrigger::Click,
            effect: ActionType::display_by_id("a").into(),
        }];
        root.children[0].str_id = Some("a".into());
        root.children[0].overrides = vec![ui_state_override("collapsed", true)];
        handle
            .submit(DocumentCommand::Apply {
                view,
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        frame.ui_states().set("sidebar", "collapsed");
        let ctx = egui::Context::default();
        let mut painter = Probe;
        let seen = |calc: &HiddenProbeCalc| calc.0.lock().unwrap().last().copied().flatten();
        run_probe_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(seen(&calc), Some(true));

        let source = frame.document.stamp(frame.document.root_keys()[0]).unwrap();
        // The frame's own clock, which actions must not run behind.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let now_ms = ctx.input(|input| (input.time.max(0.0) * 1000.0) as u64);
        frame
            .actions
            .dispatch(
                &frame.document,
                &crate::events::UiEvent {
                    sequence: 1,
                    source,
                    action_index: 0,
                    trigger: ActionTrigger::Click,
                    phase: crate::events::EventPhase::Fire,
                    value: crate::events::EventValue::Null,
                    keyboard: None,
                    pointer: None,
                },
                now_ms,
            )
            .unwrap();
        frame.style_dirty |= frame.actions.take_effects().rebuild;
        run_probe_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(seen(&calc), Some(false));
    }

    #[test]
    fn initial_ui_state_seeds_the_frame_and_shares_its_store() {
        use hyperchad_renderer::Renderer;
        let (custom, _) = flume::unbounded();
        let (resize, _) = flume::unbounded();
        let mut renderer = EguiRenderer::new(
            hyperchad_router::Router::new(),
            custom,
            resize,
            std::sync::Arc::new(hyperchad_router::ClientInfo::default()),
            Calc,
        );
        renderer.set_initial_ui_state("sidebar".into(), "collapsed".into());
        let frame = renderer.take_frame(&egui::Context::default()).unwrap();
        assert_eq!(
            frame.ui_states().get("sidebar").as_deref(),
            Some("collapsed")
        );
        // The renderer and the running frame share one store.
        let revision = frame.ui_states().revision();
        renderer.set_initial_ui_state("drawer".into(), "open".into());
        assert_eq!(frame.ui_states().get("drawer").as_deref(), Some("open"));
        assert_ne!(frame.ui_states().revision(), revision);
    }

    #[test]
    fn first_layout_failure_reports_and_paints_nothing() {
        let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (handle, mut frame) = BackendFrame::new(FlakyCalc(fail));
        handle
            .submit(DocumentCommand::Apply {
                view: sized_view(&[2]),
                origin: ViewOrigin::Navigation,
            })
            .unwrap();
        let ctx = egui::Context::default();
        let mut painter = CountingProbe::default();
        run_frame(&ctx, &mut frame, &mut painter);
        assert_eq!(painter.0, Vec::<usize>::new());
        assert!(frame.geometry.is_none());
        assert_eq!(frame.take_diagnostics().len(), 1);
    }
}
