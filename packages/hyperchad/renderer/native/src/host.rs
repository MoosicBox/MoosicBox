//! The core loop a platform toolkit drives: protocol inputs in, frames out.
//!
//! [`NativeHost`] owns the document, lays it out with the app's calculator, routes
//! input through the shared event router and action runtime, completes route and
//! form requests, and describes the result as [`Frame`]s. A platform host (Android,
//! iOS, ...) feeds it [`Input`]s from its toolkit, calls [`NativeHost::frame`] when
//! woken, applies the frames to its views and runs the [`RouteWorker`] against the
//! app's origin. Nothing here draws or blocks.

use std::collections::BTreeMap;
use std::sync::Arc;

use emath::{Pos2, Rect, Vec2, vec2};
use hyperchad_renderer::View;
use hyperchad_renderer_native_protocol::{
    Frame, Input, NodeId, Patch, PointerButton as WireButton, PointerPhase,
};
use hyperchad_transformer::{
    Container, Element, OverrideEnv, ResponsiveTrigger,
    element_defaults::ElementDefaults,
    layout::Calc,
    models::{Route, Selector, SwapStrategy},
};

use crate::action_runtime::{ActionEffects, ActionRuntime};
use crate::document::{Document, ElementKey, ElementStamp, ViewOrigin};
use crate::events::{
    EventRouter, EventValue, InputEvent, KeyboardEvent, Modifiers, PointerButton, PointerEvent,
    UiEvent, WidgetEvent, WidgetEventKind,
};
use crate::forms::{FormEntry, FormSubmission, FormValue};
use crate::geometry::{GeometrySnapshot, GeometryViewport};
use crate::routing::{
    Link, NativeOutcome, PreparedCompletion, RequestContext, RouteWorker, Routing, RoutingError,
    Trigger,
};
use crate::runtime::{
    CanvasCommand, CommandOutcome, DocumentCommand, DocumentHandle, DocumentInbox,
};
use crate::scene::SceneBuilder;

/// The largest request body a form may send.
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
/// Commands drained per frame, so a flood never stalls the UI thread.
const COMMANDS_PER_FRAME: usize = 256;
/// Diagnostics kept until the platform host takes them.
const MAX_DIAGNOSTICS: usize = 128;

/// What a toolkit should do outside the app after a frame.
#[derive(Clone, Debug)]
pub enum HostEffect {
    /// Open a web link in the platform's browser.
    OpenExternal(String),
    /// A custom action the app's host handles, with its value.
    Custom(String, Option<hyperchad_actions::logic::Value>),
}

/// The runtime behind one window, driven by a platform toolkit.
pub struct NativeHost<C> {
    calculator: C,
    document: Document,
    handle: DocumentHandle,
    inbox: DocumentInbox,
    events: EventRouter,
    actions: ActionRuntime,
    routing: Routing,
    route_boundary: Option<PreparedCompletion>,
    pending_completion: Option<DocumentCommand>,
    triggers: BTreeMap<String, ResponsiveTrigger>,
    element_defaults: ElementDefaults,
    background: Option<hyperchad_color::Color>,
    title: Option<String>,
    size: Option<Vec2>,
    scroll: BTreeMap<ElementKey, Vec2>,
    roots: Vec<Container>,
    paths: BTreeMap<Vec<usize>, ElementKey>,
    geometry: Option<GeometrySnapshot<ElementKey>>,
    scene_geometry: Option<GeometrySnapshot<ElementKey>>,
    revision: u64,
    scene: SceneBuilder,
    values: BTreeMap<ElementKey, String>,
    checked: BTreeMap<ElementKey, bool>,
    current_url: String,
    history: Vec<String>,
    history_index: usize,
    /// A page the platform asked for before the first page arrived (a deep
    /// link that launched the app), opened once it has.
    pending_open: Option<String>,
    layout_dirty: bool,
    geometry_dirty: bool,
    ui_state_revision: u64,
    routed: Vec<UiEvent>,
    /// The document revision the event router last reconciled with.
    events_revision: Option<u64>,
    last_release: Option<u64>,
    extra_patches: Vec<Patch>,
    /// Scrollers a swap replaced whose offsets were carried to their
    /// replacements; the toolkit is told once they're in the scene.
    carried_scroll: Vec<ElementKey>,
    /// Global events that describe a lasting state (such as whether the live
    /// connection is up), by the state they describe; delivered again whenever
    /// the document changes, so a page that arrives later shows that state too.
    sticky: BTreeMap<String, (String, Option<String>)>,
    /// The document revision the lasting states were last delivered to.
    sticky_revision: Option<u64>,
    effects: Vec<HostEffect>,
    diagnostics: Vec<String>,
}

impl<C: Calc> NativeHost<C> {
    /// A host with an empty document, laying out with `calculator`. `wake` is
    /// called from any thread when the host has work for its next frame.
    ///
    /// Returns the [`RouteWorker`] the platform host runs against the app's origin.
    ///
    /// # Errors
    ///
    /// * If the route coordinator cannot be created
    pub fn new(
        calculator: C,
        current_url: impl Into<String>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<(Self, RouteWorker), RoutingError> {
        let (handle, inbox) = crate::runtime::document_channel();
        let document_wake = wake.clone();
        handle.wake().attach(move || document_wake());
        let (mut routing, worker) = Routing::new(64, MAX_REQUEST_BYTES, wake)?;
        routing.external_policy = crate::routing::ExternalPolicy::HttpAndHttps;
        let current_url = current_url.into();
        Ok((
            Self {
                calculator,
                document: Document::new(),
                handle,
                inbox,
                events: EventRouter::new(),
                actions: ActionRuntime::new(),
                routing,
                route_boundary: None,
                pending_completion: None,
                triggers: BTreeMap::new(),
                element_defaults: ElementDefaults::default(),
                background: None,
                title: None,
                size: None,
                scroll: BTreeMap::new(),
                roots: Vec::new(),
                paths: BTreeMap::new(),
                geometry: None,
                scene_geometry: None,
                revision: 0,
                scene: SceneBuilder::new(),
                values: BTreeMap::new(),
                checked: BTreeMap::new(),
                history: vec![current_url.clone()],
                current_url,
                history_index: 0,
                pending_open: None,
                layout_dirty: true,
                geometry_dirty: false,
                ui_state_revision: 0,
                routed: Vec::new(),
                events_revision: None,
                last_release: None,
                extra_patches: Vec::new(),
                carried_scroll: Vec::new(),
                sticky: BTreeMap::new(),
                sticky_revision: None,
                effects: Vec::new(),
                diagnostics: Vec::new(),
            },
            worker,
        ))
    }

    /// Where producers (the app's renderer facade) submit views from any thread.
    #[must_use]
    pub fn handle(&self) -> DocumentHandle {
        self.handle.clone()
    }

    /// Stamps the app's navigations on `clock`, so the newest page wins.
    pub fn set_navigation_clock(&mut self, clock: hyperchad_renderer::NavigationClock) {
        self.routing.navigation_clock = clock;
    }

    /// Registers a breakpoint styles can depend on.
    pub fn add_responsive_trigger(&mut self, name: String, trigger: ResponsiveTrigger) {
        self.triggers.insert(name, trigger);
        self.layout_dirty = true;
    }

    /// Sets the app's element defaults.
    pub fn set_element_defaults(&mut self, defaults: ElementDefaults) {
        self.element_defaults = defaults;
        self.layout_dirty = true;
    }

    /// Gives a UI state its starting value.
    pub fn set_initial_ui_state(&self, key: &str, value: &str) {
        self.actions.ui_states().set(key, value);
    }

    /// Sets the window background.
    pub const fn set_background(&mut self, background: Option<hyperchad_color::Color>) {
        self.background = background;
    }

    /// The document as last applied.
    #[must_use]
    pub const fn document(&self) -> &Document {
        &self.document
    }

    /// The path the app last navigated to.
    #[must_use]
    pub fn current_url(&self) -> &str {
        &self.current_url
    }

    /// Whether [`Input::Back`] has a page to return to. On the first page the
    /// platform's own back applies instead (on Android, leaving the app).
    #[must_use]
    pub const fn can_go_back(&self) -> bool {
        self.history_index > 0
    }

    /// The shared-state channels the page follows: every element's
    /// `data-shared-state-channel`, as the web runtime collects them.
    #[must_use]
    pub fn shared_state_channels(&self) -> std::collections::BTreeSet<String> {
        self.document
            .keys()
            .into_iter()
            .filter_map(|key| self.document.get(key))
            .filter_map(|node| node.data.get("shared-state-channel").cloned())
            .collect()
    }

    /// Delivers a global event (`fx-global-<name>` actions), such as a live
    /// update from a shared-state channel, with its value.
    pub fn dispatch_global(&mut self, name: &str, value: Option<&str>) {
        self.route_input(InputEvent::Named {
            name: name.to_owned(),
            value: value.map_or(EventValue::Null, |value| {
                EventValue::String(value.to_owned())
            }),
        });
    }

    /// Delivers a global event that describes a lasting state, as
    /// [`Self::dispatch_global`] does, and delivers it again whenever the
    /// document changes until another event for the same `state` replaces it.
    ///
    /// A page that arrives after the state changed then still shows it.
    pub fn dispatch_sticky_global(&mut self, state: &str, name: &str, value: Option<&str>) {
        self.sticky.insert(
            state.to_owned(),
            (name.to_owned(), value.map(str::to_owned)),
        );
        self.dispatch_global(name, value);
    }

    /// What the toolkit should do outside the app, in order.
    pub fn take_effects(&mut self) -> Vec<HostEffect> {
        std::mem::take(&mut self.effects)
    }

    /// Problems since the last call, oldest first.
    pub fn take_diagnostics(&mut self) -> Vec<String> {
        std::mem::take(&mut self.diagnostics)
    }

    fn diagnose(&mut self, message: impl Into<String>) {
        let message = message.into();
        log::warn!("hyperchad native host: {message}");
        if self.diagnostics.len() == MAX_DIAGNOSTICS {
            self.diagnostics.remove(0);
        }
        self.diagnostics.push(message);
    }

    fn key(&self, id: NodeId) -> Option<ElementKey> {
        self.scene.key(id)
    }

    /// Applies one input from the toolkit.
    pub fn input(&mut self, input: Input) {
        match input {
            Input::Resize { width, height, .. } => {
                self.size = Some(vec2(width.max(0.0), height.max(0.0)));
                self.layout_dirty = true;
            }
            Input::Pointer {
                gesture,
                phase,
                x,
                y,
                button,
                touch,
                modifiers,
            } => self.pointer(gesture, phase, Pos2::new(x, y), button, touch, modifiers),
            Input::Scroll { id, x, y } => {
                if let Some(key) = self.key(id) {
                    self.scroll.insert(key, vec2(x, y));
                    self.geometry_dirty = true;
                }
            }
            Input::Key {
                key,
                code,
                pressed,
                repeat,
                modifiers,
            } => self.route_input(InputEvent::Key(KeyboardEvent {
                key,
                code,
                pressed,
                repeat,
                modifiers: native_modifiers(modifiers),
                composing: false,
                editing_consumed: false,
            })),
            Input::TextChanged { id, value } => {
                if let Some(key) = self.key(id) {
                    self.values.insert(key, value.clone());
                    self.widget(key, WidgetEventKind::Change(EventValue::String(value)));
                }
            }
            Input::TextCommitted { .. } | Input::Lifecycle(_) => {}
            Input::Toggled { id, checked } => {
                if let Some(key) = self.key(id) {
                    self.checked.insert(key, checked);
                    self.widget(key, WidgetEventKind::Change(EventValue::Bool(checked)));
                }
            }
            Input::Selected { id, index } => {
                if let Some(key) = self.key(id)
                    && let Some(value) = self.option_value(key, index)
                {
                    self.values.insert(key, value.clone());
                    self.widget(key, WidgetEventKind::Change(EventValue::String(value)));
                }
            }
            Input::Activated { id } => {
                if let Some(key) = self.key(id) {
                    self.activate(key);
                }
            }
            Input::Focused { id } => {
                let key = id.and_then(|id| self.key(id));
                self.actions.sync_focus(key);
                if let Some(geometry) = &self.geometry {
                    match self
                        .events
                        .focus(&self.document, geometry, key, key.is_some())
                    {
                        Ok(()) => {}
                        // A toolkit keeps focus on a field inside something
                        // that just closed; the focus has no target, as when
                        // nothing is focused.
                        Err(crate::events::EventError::IneligibleTarget) => {
                            log::debug!("hyperchad native host: focus on a hidden node");
                        }
                        Err(error) => self.diagnose(error.to_string()),
                    }
                }
            }
            Input::Back => self.traverse(-1),
            Input::Open { url } => self.open(url),
            Input::ResetRequested => self.scene.reset(),
            Input::Submit { id } => {
                if let Some(key) = self.key(id) {
                    self.submit_implicitly(key);
                }
            }
        }
    }

    fn pointer(
        &mut self,
        gesture: u64,
        phase: PointerPhase,
        position: Pos2,
        button: WireButton,
        touch: bool,
        modifiers: hyperchad_renderer_native_protocol::Modifiers,
    ) {
        let event = match phase {
            PointerPhase::Move => InputEvent::PointerMoved(position),
            PointerPhase::Cancel => {
                self.events.abandon_press(gesture);
                InputEvent::PointerCancelled
            }
            PointerPhase::Down | PointerPhase::Up => {
                let pressed = phase == PointerPhase::Down;
                self.last_release = (!pressed).then_some(gesture);
                InputEvent::Pointer(PointerEvent {
                    gesture,
                    position,
                    button: match button {
                        WireButton::Primary => PointerButton::Primary,
                        WireButton::Secondary => PointerButton::Secondary,
                        WireButton::Middle => PointerButton::Middle,
                    },
                    pressed,
                    modifiers: native_modifiers(modifiers),
                    native_widget: None,
                    touch,
                })
            }
        };
        self.route_input(event);
        // A finger has no hover: once it lifts, nothing stays hovered, as a
        // touch-up is followed by the pointer leaving.
        if touch && matches!(phase, PointerPhase::Up | PointerPhase::Cancel) {
            self.route_input(InputEvent::PointerDeparted);
        }
    }

    fn route_input(&mut self, event: InputEvent) {
        if self.geometry.is_none() {
            return;
        }
        // Admitting a request between frames changes the document; the router
        // must see that change before it routes anything against it.
        if self.events_revision != Some(self.document.revision()) {
            self.events_revision = Some(self.document.revision());
            match self.events.reconcile(&self.document) {
                Ok(events) => self.routed.extend(events),
                Err(error) => {
                    let message = error.to_string();
                    self.diagnose(message);
                    return;
                }
            }
            let Some(geometry) = &self.geometry else {
                return;
            };
            match self.events.refresh_geometry(&self.document, geometry) {
                Ok(events) => self.routed.extend(events),
                Err(error) => {
                    let message = error.to_string();
                    self.diagnose(message);
                    return;
                }
            }
        }
        let Some(geometry) = &self.geometry else {
            return;
        };
        match self.events.route(&self.document, geometry, event) {
            Ok(events) => self.routed.extend(events),
            Err(error) => self.diagnose(error.to_string()),
        }
    }

    fn widget(&mut self, key: ElementKey, kind: WidgetEventKind) {
        if let Some(source) = self.document.stamp(key) {
            self.route_input(InputEvent::Widget(WidgetEvent { source, kind }));
        }
    }

    fn option_value(&self, key: ElementKey, index: u32) -> Option<String> {
        let node = self.document.get(key)?;
        node.children
            .iter()
            .filter_map(|child| match &child.element {
                Element::Option { value, .. } => {
                    Some(value.clone().unwrap_or_else(|| text_of(child)))
                }
                _ => None,
            })
            .nth(index as usize)
    }

    /// A tap or accessibility activation of a node: its click actions, then its
    /// route, link or form submission.
    fn activate(&mut self, key: ElementKey) {
        // A tap's release already routed its click actions; only an activation
        // without a pointer (accessibility, keyboard) routes them here.
        if self.last_release.take().is_none() {
            self.widget(key, WidgetEventKind::Activate { gesture: None });
        }
        let key = self.activation_target(key);
        let (Some(source), Some(node)) =
            (self.document.stamp(key), self.document.get(key).cloned())
        else {
            return;
        };
        if let Some(route) = &node.route {
            let revealed =
                matches!(route, Route::Get { .. }) && route.trigger_event() == Some("revealed");
            if revealed {
                self.routing.retry_revealed(source);
            }
            match RequestContext::route(source, route, if revealed { "revealed" } else { "click" })
            {
                Ok(Some(request)) => self.admit(request),
                Ok(None) => {}
                Err(error) => self.diagnose(error.to_string()),
            }
            return;
        }
        match &node.element {
            Element::Anchor {
                href: Some(href),
                target,
            } => {
                let href = href.clone();
                let target = target.clone();
                self.follow(source, &href, target.as_ref());
            }
            Element::Button { r#type } if r#type.as_deref() != Some("button") => {
                self.submit_form(key, Some(source));
            }
            _ => {}
        }
    }

    /// What activating `key` activates: `key` itself, or, as a click bubbles
    /// in a browser, the nearest ancestor that does something when clicked (a
    /// link, a route, a submit button), such as the link around an album's
    /// cover when its hover overlay is tapped. A node with click actions of
    /// its own handles the click itself.
    fn activation_target(&self, key: ElementKey) -> ElementKey {
        let acts = |key: ElementKey| {
            self.document.get(key).is_some_and(|node| {
                node.route.as_ref().is_some_and(crate::scene::tap_fires)
                    || matches!(node.element, Element::Anchor { href: Some(_), .. })
                    || matches!(&node.element, Element::Button { r#type } if r#type.as_deref() != Some("button"))
            })
        };
        let clicks = |key: ElementKey| {
            self.document.get(key).is_some_and(|node| {
                node.actions
                    .iter()
                    .any(|action| action.trigger == hyperchad_actions::ActionTrigger::Click)
            })
        };
        let mut current = key;
        while !acts(current) && !clicks(current) {
            match self.document.parent(current) {
                Some(parent) => current = parent,
                None => return key,
            }
        }
        if acts(current) { current } else { key }
    }

    fn follow(
        &mut self,
        source: ElementStamp,
        url: &str,
        target: Option<&hyperchad_transformer::models::LinkTarget>,
    ) {
        match self.routing.follow(url, target) {
            Ok(Link::Local(url)) => {
                match RequestContext::get(source, &url, Selector::SelfTarget, SwapStrategy::This) {
                    Ok(mut request) => {
                        request.trigger = Trigger::Navigation;
                        "navigation".clone_into(&mut request.scope);
                        self.admit(request);
                    }
                    Err(error) => self.diagnose(error.to_string()),
                }
            }
            Ok(Link::External(url)) => self.effects.push(HostEffect::OpenExternal(url)),
            Err(error) => self.diagnose(error.to_string()),
        }
    }

    /// Goes to `url` from the page shown, as following a link on it does; before
    /// the first page arrives, once it has.
    fn open(&mut self, url: String) {
        match self
            .document
            .root_keys()
            .first()
            .and_then(|key| self.document.stamp(*key))
        {
            Some(source) => self.follow(source, &url, None),
            None => self.pending_open = Some(url),
        }
    }

    /// Steps back (or forward) through the pages the user navigated to.
    fn traverse(&mut self, step: isize) {
        let Some(index) = self.history_index.checked_add_signed(step) else {
            return;
        };
        let Some(url) = self.history.get(index).cloned() else {
            return;
        };
        let Some(source) = self
            .document
            .root_keys()
            .first()
            .and_then(|key| self.document.stamp(*key))
        else {
            return;
        };
        self.history_index = index;
        match RequestContext::get(source, &url, Selector::SelfTarget, SwapStrategy::This) {
            Ok(mut request) => {
                request.trigger = Trigger::Navigation;
                "history".clone_into(&mut request.scope);
                self.admit(request);
            }
            Err(error) => self.diagnose(error.to_string()),
        }
    }

    /// Enter in a form's text field, as a browser handles it: the form's default
    /// button (its first submit button) is clicked, or a form without one is
    /// submitted.
    fn submit_implicitly(&mut self, field: ElementKey) {
        let mut form = Some(field);
        while let Some(key) = form {
            if matches!(
                self.document.get(key).map(|node| &node.element),
                Some(Element::Form { .. })
            ) {
                break;
            }
            form = self.document.parent(key);
        }
        let Some(form) = form else {
            return;
        };
        let mut pending = vec![form];
        let mut default_button = None;
        while let Some(key) = pending.pop() {
            if let Some(Element::Button { r#type }) =
                self.document.get(key).map(|node| &node.element)
                && r#type.as_deref() != Some("button")
            {
                default_button = Some(key);
                break;
            }
            // Depth first, in document order.
            pending.extend(self.document.children(key).into_iter().rev());
        }
        match default_button {
            Some(button) => {
                // A synthetic click: no pointer release routed its actions.
                self.last_release = None;
                self.activate(button);
            }
            None => self.submit_form(field, None),
        }
    }

    fn submit_form(&mut self, from: ElementKey, submitter: Option<ElementStamp>) {
        let mut form = Some(from);
        while let Some(key) = form {
            if matches!(
                self.document.get(key).map(|node| &node.element),
                Some(Element::Form { .. })
            ) {
                break;
            }
            form = self.document.parent(key);
        }
        let Some(form) = form else {
            return;
        };
        let (Some(stamp), Some(node)) = (self.document.stamp(form), self.document.get(form)) else {
            return;
        };
        let Element::Form {
            action,
            method,
            multipart,
        } = &node.element
        else {
            return;
        };
        let mut entries = Vec::new();
        self.collect_entries(form, &mut entries);
        // A form without its own route navigates to its response, as a browser does.
        let navigates = node.route.is_none();
        let submission = FormSubmission {
            form: stamp,
            submitter,
            action: action.clone(),
            method: method.clone(),
            multipart: *multipart,
            route: node.route.clone(),
            entries,
        };
        match RequestContext::form_submission(submission, &self.current_url, MAX_REQUEST_BYTES) {
            Ok(requests) => {
                for mut request in requests {
                    if navigates {
                        request.trigger = Trigger::Navigation;
                        "navigation".clone_into(&mut request.scope);
                    }
                    self.admit(request);
                }
            }
            Err(error) => self.diagnose(error.to_string()),
        }
    }

    /// The named values of a form's controls, in document order.
    fn collect_entries(&self, key: ElementKey, entries: &mut Vec<FormEntry>) {
        let Some(node) = self.document.get(key) else {
            return;
        };
        let text = |name: &Option<String>, value: Option<String>| {
            name.as_ref().map(|name| FormEntry {
                name: name.clone(),
                value: FormValue::Text(value.unwrap_or_default()),
            })
        };
        let entry = match &node.element {
            Element::Input { input, name, .. } => match input {
                hyperchad_transformer::Input::Text { value, .. }
                | hyperchad_transformer::Input::Password { value, .. }
                | hyperchad_transformer::Input::Hidden { value } => text(
                    name,
                    self.values.get(&key).cloned().or_else(|| value.clone()),
                ),
                hyperchad_transformer::Input::Checkbox { checked } => self
                    .checked
                    .get(&key)
                    .copied()
                    .or(*checked)
                    .unwrap_or(false)
                    .then(|| text(name, Some("on".to_owned())))
                    .flatten(),
                hyperchad_transformer::Input::File => None,
            },
            Element::Textarea { value, name, .. } => text(
                name,
                Some(
                    self.values
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| value.clone()),
                ),
            ),
            Element::Select { name, selected, .. } => text(
                name,
                self.values.get(&key).cloned().or_else(|| selected.clone()),
            ),
            _ => None,
        };
        entries.extend(entry);
        for child in self.document.children(key) {
            self.collect_entries(child, entries);
        }
    }

    fn admit(&mut self, request: RequestContext) {
        let source = request.source;
        match self.routing.prepare(&mut self.document, request) {
            Ok(id) => {
                if let Some(event) = self.routing.before_event(id) {
                    self.route_input(event);
                }
                let _ = self.routing.start(id);
            }
            Err(RoutingError::AlreadyLoaded) => {}
            Err(error) => {
                self.routing.automatic_admission_failed(source);
                self.diagnose(error.to_string());
            }
        }
    }

    fn drain(&mut self) -> bool {
        let limit = if self.route_boundary.is_some() {
            0
        } else {
            COMMANDS_PER_FRAME
        };
        let canvases = self.scene.canvases_mut();
        let mut drawn = false;
        let batch = self
            .inbox
            .drain(&mut self.document, limit, |document, command| {
                let (stamp, update) = match command {
                    CanvasCommand::Update(update) => (None, update),
                    CanvasCommand::Stamped { stamp, update } => (Some(stamp), update),
                };
                let key = document
                    .select(&Selector::Id(update.target.clone()), None)
                    .first()
                    .copied()
                    .ok_or_else(|| format!("no canvas #{}", update.target))?;
                let current = document
                    .stamp(key)
                    .ok_or_else(|| format!("no canvas #{}", update.target))?;
                if stamp.is_some_and(|stamp| stamp != current) {
                    return Err(format!("canvas #{} was replaced", update.target));
                }
                canvases.apply(&update);
                drawn = true;
                Ok(current)
            });
        let mut changed = drawn;
        for result in batch.results {
            match result {
                CommandOutcome::Document(Ok(mutation)) => {
                    if let Some(title) = &mutation.title {
                        self.title = Some(title.clone());
                    }
                    changed = true;
                }
                CommandOutcome::Document(Err(
                    error @ crate::document::DocumentError::StaleNavigation,
                )) => log::debug!("document: {error}"),
                CommandOutcome::Document(Err(error)) => self.diagnose(error.to_string()),
                CommandOutcome::RouteCompletion(prepared) => self.route_boundary = Some(prepared),
                CommandOutcome::Canvas(result) => {
                    if let Err(error) = result {
                        self.diagnose(error);
                    }
                }
            }
        }
        changed
    }

    fn viewport(&self) -> Option<GeometryViewport> {
        self.size.map(|size| GeometryViewport {
            rect: Rect::from_min_size(Pos2::ZERO, size),
            zoom: 1.0,
        })
    }

    fn project(&mut self) {
        let Some(viewport) = self.viewport() else {
            return;
        };
        let size = viewport.rect.size();
        let ui_states = self.actions.ui_states().values();
        let env = OverrideEnv {
            triggers: &self.triggers,
            width: size.x,
            height: size.y,
            ui_state: &ui_states,
        };
        let element_defaults = &self.element_defaults;
        let mut roots = self.actions.projected_roots_with(&self.document, |node| {
            node.apply_overrides(&env);
            element_defaults.apply_to_node(node);
        });
        hide_dropdown_options(&mut roots);
        // The page itself scrolls when it is taller than the window, as a
        // browser's viewport does, unless the app chose its overflow.
        for root in &mut roots {
            if root.overflow_y == hyperchad_transformer::models::LayoutOverflow::Expand {
                root.overflow_y = hyperchad_transformer::models::LayoutOverflow::Auto;
            }
        }
        let paths = key_paths(&self.document);
        for root in &mut roots {
            if let Err(error) = calculate_layout(&self.calculator, root, viewport) {
                self.diagnose(format!("layout failed: {error}"));
                return;
            }
        }
        self.roots = roots;
        self.paths = paths;
        self.layout_dirty = false;
        self.rebuild_geometry();
    }

    fn rebuild_geometry(&mut self) {
        let Some(viewport) = self.viewport() else {
            return;
        };
        self.geometry_dirty = false;
        let paths = &self.paths;
        let mut build = |scroll: &BTreeMap<ElementKey, Vec2>| {
            self.revision += 1;
            GeometrySnapshot::build_roots(
                &self.roots,
                viewport,
                self.revision,
                scroll,
                |path, _| paths.get(path).copied(),
            )
        };
        let unscrolled = build(&BTreeMap::new());
        let scrolled = if self.scroll.is_empty() {
            unscrolled.clone()
        } else {
            build(&self.scroll)
        };
        match (unscrolled, scrolled) {
            (Ok(unscrolled), Ok(scrolled)) => {
                self.scene_geometry = Some(unscrolled);
                self.geometry = Some(scrolled);
            }
            (Err(error), _) | (_, Err(error)) => {
                self.diagnose(format!("geometry projection failed: {error}"));
            }
        }
    }

    fn poll_route_boundary(&mut self) {
        let Some(prepared) = self.route_boundary.take() else {
            return;
        };
        self.routing.reconcile(&mut self.document);
        for event in self.routing.terminal_events(&self.document, &prepared) {
            self.route_input(event);
        }
        let has_primary = prepared.has_primary();
        let scrolled = self.scroll_locations();
        let Some(completion) = self.routing.complete(&mut self.document, prepared) else {
            return;
        };
        match completion.outcome {
            Ok(NativeOutcome::Applied(mutation)) => {
                if let Some(title) = &mutation.title {
                    self.title = Some(title.clone());
                }
                if has_primary && completion.context.trigger == Trigger::Navigation {
                    let url = completion.context.url();
                    if completion.context.scope != "history" {
                        self.history.truncate(self.history_index + 1);
                        self.history.push(url);
                        self.history_index = self.history.len() - 1;
                    }
                    self.current_url.clone_from(&completion.context.path);
                    self.scroll.clear();
                    #[cfg(feature = "app")]
                    hyperchad_platform::page_shown(&completion.context.url());
                } else {
                    self.carry_scroll(scrolled);
                }
                self.layout_dirty = true;
            }
            Ok(NativeOutcome::Redirected(mut metadata)) => match metadata.navigation.take() {
                Some(hyperchad_renderer::ResponseNavigation::Internal(path)) => {
                    if let Some(source) = self
                        .document
                        .root_keys()
                        .first()
                        .and_then(|key| self.document.stamp(*key))
                    {
                        self.follow(source, &path, None);
                    }
                }
                Some(hyperchad_renderer::ResponseNavigation::External(url)) => {
                    self.effects.push(HostEffect::OpenExternal(url));
                }
                None => {}
            },
            Ok(NativeOutcome::Metadata(_) | NativeOutcome::NoContent) => {}
            Err(error @ (RoutingError::Cancelled | RoutingError::Stale)) => {
                log::debug!("route {}: dropped ({error})", completion.context.path);
            }
            Err(error) => self.diagnose(error.to_string()),
        }
    }

    fn enqueue_completions(&mut self) {
        for _ in 0..64 {
            let Some(command) = self.pending_completion.take().or_else(|| {
                self.routing
                    .try_take()
                    .map(DocumentCommand::RouteCompletion)
            }) else {
                break;
            };
            match self.handle.submit(command) {
                Ok(()) => {}
                Err(flume::TrySendError::Full(command)) => {
                    self.pending_completion = Some(command);
                    break;
                }
                Err(flume::TrySendError::Disconnected(_)) => break,
            }
        }
    }

    fn apply_effects(&mut self, effects: ActionEffects, source: ElementStamp) {
        if effects.rebuild {
            self.layout_dirty = true;
        }
        for url in effects.navigation {
            self.follow(source, &url, None);
        }
        for (name, value) in effects.custom {
            self.effects.push(HostEffect::Custom(name, value));
        }
        for (key, focused) in effects.focus {
            let id = self.scene.id(key);
            self.extra_patches.push(Patch::Focus {
                id: if focused { id } else { None },
            });
        }
        for key in effects.scroll_into_view {
            self.scroll_into_view(key);
        }
        for diagnostic in effects.diagnostics {
            self.diagnose(diagnostic);
        }
        for (level, message) in effects.logs {
            log::info!("hyperchad action ({level:?}): {message}");
        }
    }

    /// Where each scrolled element is, in terms a swap's replacement keeps:
    /// the nearest element with an ID (or the root), then child positions.
    fn scroll_locations(&self) -> Vec<(Option<String>, Vec<usize>, Vec2)> {
        self.scroll
            .iter()
            .filter_map(|(&key, &offset)| {
                let mut path = Vec::new();
                let mut current = key;
                let anchor = loop {
                    if let Some(id) = &self.document.get(current)?.str_id {
                        break Some(id.clone());
                    }
                    let siblings = self.document.parent(current).map_or_else(
                        || self.document.root_keys(),
                        |parent| self.document.children(parent),
                    );
                    path.push(siblings.iter().position(|sibling| *sibling == current)?);
                    match self.document.parent(current) {
                        Some(parent) => current = parent,
                        None => break None,
                    }
                };
                path.reverse();
                Some((anchor, path, offset))
            })
            .collect()
    }

    /// Keeps the offsets of scrollers a swap replaced with ones in the same
    /// place, as a browser does when it morphs new content into the page: a
    /// zoomed board stays where it was scrolled after each move.
    fn carry_scroll(&mut self, scrolled: Vec<(Option<String>, Vec<usize>, Vec2)>) {
        let scrolls = |overflow| {
            matches!(
                overflow,
                hyperchad_transformer::models::LayoutOverflow::Auto
                    | hyperchad_transformer::models::LayoutOverflow::Scroll
            )
        };
        self.scroll
            .retain(|key, _| self.document.get(*key).is_some());
        for (anchor, path, offset) in scrolled {
            let mut steps = path.into_iter();
            let start = match anchor {
                Some(id) => self
                    .document
                    .select(&Selector::Id(id), None)
                    .first()
                    .copied(),
                None => steps
                    .next()
                    .and_then(|index| self.document.root_keys().get(index).copied()),
            };
            let found = steps.try_fold(start, |current, index| {
                Some(current.and_then(|key| self.document.children(key).get(index).copied()))
            });
            if let Some(Some(key)) = found
                && let Some(element) = self.document.get(key)
                && (scrolls(element.overflow_x) || scrolls(element.overflow_y))
                && !self.scroll.contains_key(&key)
            {
                self.scroll.insert(key, offset);
                self.carried_scroll.push(key);
            }
        }
    }

    /// Scrolls the nearest scroll container so `key` is visible.
    fn scroll_into_view(&mut self, key: ElementKey) {
        let Some(geometry) = &self.scene_geometry else {
            return;
        };
        let Some(target) = geometry.node(key) else {
            return;
        };
        let mut ancestor = self.document.parent(key);
        while let Some(container) = ancestor {
            if let Some(node) = geometry.node(container)
                && node.scroll_max != Vec2::ZERO
            {
                let offset = (target.border_box.min - node.padding_box.min)
                    .clamp(Vec2::ZERO, node.scroll_max);
                self.scroll.insert(container, offset);
                self.geometry_dirty = true;
                if let Some(id) = self.scene.id(container) {
                    self.extra_patches.push(Patch::SetScroll {
                        id,
                        x: offset.x,
                        y: offset.y,
                    });
                }
                return;
            }
            ancestor = self.document.parent(container);
        }
    }

    /// Runs everything due and returns the frame that brings the toolkit up to
    /// date, if anything changed. `now_ms` is a monotonic host clock.
    pub fn frame(&mut self, now_ms: u64) -> Option<Frame> {
        let drained = self.drain();
        if drained && let Some(url) = self.pending_open.take() {
            self.open(url);
        }
        if drained {
            self.layout_dirty = true;
        }
        // A route completion changes the document too (a link, a post, a
        // refresh); the event router must see every change before geometry
        // refreshes against it.
        if drained || self.events_revision != Some(self.document.revision()) {
            self.events_revision = Some(self.document.revision());
            match self.events.reconcile(&self.document) {
                Ok(events) => self.routed.extend(events),
                Err(error) => self.diagnose(error.to_string()),
            }
        }
        let ui_states = self.actions.ui_states().revision();
        if ui_states != self.ui_state_revision {
            self.ui_state_revision = ui_states;
            self.layout_dirty = true;
        }
        if self.layout_dirty {
            self.project();
        } else if self.geometry_dirty {
            self.rebuild_geometry();
        }
        let mut errors = Vec::new();
        if let Some(geometry) = &self.geometry {
            if let Err(error) = self.actions.refresh(&self.document, geometry) {
                errors.push(error);
            }
            match self.events.refresh_geometry(&self.document, geometry) {
                Ok(events) => self.routed.extend(events),
                Err(error) => errors.push(error.to_string()),
            }
        }
        for error in errors {
            self.diagnose(error);
        }
        self.routing.reconcile(&mut self.document);
        if let (Some(geometry), Some(viewport)) = (&self.geometry, self.viewport()) {
            let requests =
                self.routing
                    .automatic_requests(&self.document, geometry, viewport.rect, now_ms);
            for request in requests {
                self.admit(request);
            }
        }
        let _ = self.routing.expire(&mut self.document, now_ms);
        if self.geometry.is_some() {
            self.poll_route_boundary();
        }
        self.events.end_input_batch();
        self.run_routed(now_ms);
        if let Err(error) = self.actions.tick(now_ms) {
            self.diagnose(error);
        }
        let effects = self.actions.take_effects();
        if let Some(source) = self
            .document
            .root_keys()
            .first()
            .and_then(|key| self.document.stamp(*key))
        {
            self.apply_effects(effects, source);
        }
        self.enqueue_completions();
        // Action styles and completed routes change the layout this same frame.
        if self.layout_dirty {
            self.project();
        }
        // Once a changed document is laid out (whether a command, a navigation
        // or a swap changed it), its new elements see the lasting states too,
        // in this same frame.
        if self.replay_sticky() {
            self.events.end_input_batch();
            self.run_routed(now_ms);
            let ui_states = self.actions.ui_states().revision();
            if ui_states != self.ui_state_revision {
                self.ui_state_revision = ui_states;
                self.layout_dirty = true;
            }
            if self.layout_dirty {
                self.project();
            }
        }
        let geometry = self.scene_geometry.as_ref()?;
        let paths = &self.paths;
        let tree = self.scene.build(
            &self.roots,
            geometry,
            |path| paths.get(path).copied(),
            self.background,
            self.title.clone(),
        );
        self.push_scroll_patches(&tree);
        let extra = std::mem::take(&mut self.extra_patches);
        match self.scene.frame(tree) {
            Some(mut frame) => {
                frame.patches.extend(extra);
                Some(frame)
            }
            None if extra.is_empty() => None,
            None => Some(self.scene.patch_frame(extra)),
        }
    }

    /// Runs the actions of the events routed so far.
    fn run_routed(&mut self, now_ms: u64) {
        for event in std::mem::take(&mut self.routed) {
            if let Err(error) = self.actions.dispatch(&self.document, &event, now_ms) {
                self.diagnose(error);
            }
            let effects = self.actions.take_effects();
            self.apply_effects(effects, event.source);
        }
    }

    /// Delivers the lasting states to a document that changed since they were
    /// last delivered; true if it did.
    fn replay_sticky(&mut self) -> bool {
        if self.sticky.is_empty()
            || self.geometry.is_none()
            || self.sticky_revision == Some(self.document.revision())
        {
            return false;
        }
        self.sticky_revision = Some(self.document.revision());
        let sticky = self.sticky.clone();
        for (name, value) in sticky.values() {
            self.dispatch_global(name, value.as_deref());
        }
        true
    }

    /// The scroll offsets the toolkit's views need after a build: carried
    /// ones, and the host's for scrollers shown in another element's view.
    fn push_scroll_patches(&mut self, tree: &crate::scene::SceneTree) {
        for key in std::mem::take(&mut self.carried_scroll) {
            if let (Some(id), Some(offset)) = (self.scene.id(key), self.scroll.get(&key)) {
                self.extra_patches.push(Patch::SetScroll {
                    id,
                    x: offset.x,
                    y: offset.y,
                });
            }
        }
        // A scroller shown in another element's view starts where the host has
        // it (the top, unless a swap carried its offset), not where that
        // view was scrolled.
        for id in self.scene.reused() {
            if let (true, Some(key)) = (tree.scrolls(*id), self.scene.key(*id)) {
                let offset = self.scroll.get(&key).copied().unwrap_or_default();
                self.extra_patches.push(Patch::SetScroll {
                    id: *id,
                    x: offset.x,
                    y: offset.y,
                });
            }
        }
    }

    /// When the host next has timed work (delays, timeouts, held presses), on
    /// the clock passed to [`Self::frame`].
    #[must_use]
    pub fn next_deadline(&self) -> Option<u64> {
        [self.actions.next_deadline(), self.routing.automatic_wake()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Applies `view` as a navigation, as the app's initial page is applied.
    ///
    /// # Errors
    ///
    /// * If the mailbox is full or closed
    pub fn navigate_to(&self, view: View) -> Result<(), String> {
        self.handle
            .submit(DocumentCommand::Apply {
                view,
                origin: ViewOrigin::Navigation,
            })
            .map_err(|error| error.to_string())
    }
}

const fn native_modifiers(modifiers: hyperchad_renderer_native_protocol::Modifiers) -> Modifiers {
    Modifiers {
        alt: modifiers.alt,
        ctrl: modifiers.ctrl,
        shift: modifiers.shift,
        mac_cmd: false,
        command: modifiers.command,
    }
}

fn text_of(node: &Container) -> String {
    match &node.element {
        Element::Raw { value } | Element::Text { value } => value.clone(),
        _ => node.children.iter().map(text_of).collect(),
    }
}

/// Seeds the root from the viewport and runs one calculator pass.
fn calculate_layout(
    calculator: &impl Calc,
    tree: &mut Container,
    viewport: GeometryViewport,
) -> Result<bool, String> {
    let size = viewport.logical_size().map_err(|error| error.to_string())?;
    tree.calculated_x = Some(0.0);
    tree.calculated_y = Some(0.0);
    tree.calculated_width = Some(size.x);
    tree.calculated_height = Some(size.y);
    calculator.try_calc(tree).map_err(|error| error.to_string())
}

/// A select's options are part of its native control, never laid out as boxes.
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

/// Every element's path of child indices from the roots.
fn key_paths(document: &Document) -> BTreeMap<Vec<usize>, ElementKey> {
    fn collect(
        document: &Document,
        key: ElementKey,
        path: &mut Vec<usize>,
        paths: &mut BTreeMap<Vec<usize>, ElementKey>,
    ) {
        paths.insert(path.clone(), key);
        for (index, child) in document.children(key).into_iter().enumerate() {
            path.push(index);
            collect(document, child, path, paths);
            path.pop();
        }
    }
    let mut paths = BTreeMap::new();
    for (index, key) in document.root_keys().into_iter().enumerate() {
        collect(document, key, &mut vec![index], &mut paths);
    }
    paths
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::task::{Context, Waker};

    use hyperchad_renderer_native_protocol::{Content, Control, scene::Scene};
    use hyperchad_router::{RouteRequest, Router};
    use hyperchad_transformer::layout::{
        calc::{Calculator, CalculatorDefaults},
        font::{
            FontMetrics, FontMetricsBounds, FontMetricsRow, TextMeasureError, TextMeasureRequest,
        },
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

    const fn defaults() -> CalculatorDefaults {
        CalculatorDefaults {
            font_size: 14.0,
            font_margin_top: 0.0,
            font_margin_bottom: 0.0,
            h1_font_size: 28.0,
            h1_font_margin_top: 0.0,
            h1_font_margin_bottom: 0.0,
            h2_font_size: 21.0,
            h2_font_margin_top: 0.0,
            h2_font_margin_bottom: 0.0,
            h3_font_size: 18.0,
            h3_font_margin_top: 0.0,
            h3_font_margin_bottom: 0.0,
            h4_font_size: 14.0,
            h4_font_margin_top: 0.0,
            h4_font_margin_bottom: 0.0,
            h5_font_size: 12.0,
            h5_font_margin_top: 0.0,
            h5_font_margin_bottom: 0.0,
            h6_font_size: 10.0,
            h6_font_margin_top: 0.0,
            h6_font_margin_bottom: 0.0,
            plain_headings: false,
            plain_lists: false,
        }
    }

    fn page(html: &str) -> View {
        View {
            primary: Some(html.parse().unwrap()),
            ..View::default()
        }
    }

    /// A host driven like a toolkit drives it, with a reference scene as its views.
    struct Harness {
        host: NativeHost<Calculator<Fixed>>,
        worker: std::pin::Pin<Box<dyn Future<Output = ()>>>,
        scene: Scene,
        now: u64,
        /// Every frame sent, encoded, for the parity corpus.
        frames: Vec<Vec<u8>>,
    }

    impl Harness {
        fn new(router: Router, html: &str) -> Self {
            Self::with_view(router, page(html))
        }

        fn with_view(router: Router, view: View) -> Self {
            let (host, worker) =
                NativeHost::new(Calculator::new(Fixed, defaults()), "/", Arc::new(|| {})).unwrap();
            host.navigate_to(view).unwrap();
            let mut harness = Self {
                host,
                worker: Box::pin(worker.run(router)),
                scene: Scene::new(),
                now: 0,
                frames: Vec::new(),
            };
            harness.host.input(Input::Resize {
                width: 400.0,
                height: 300.0,
                scale: 2.0,
            });
            harness.settle();
            harness
        }

        /// Runs frames and the route worker until nothing changes.
        fn settle(&mut self) {
            for _ in 0..16 {
                let _ = self
                    .worker
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()));
                self.now += 16;
                if let Some(frame) = self.host.frame(self.now) {
                    self.scene.apply(&frame).unwrap();
                    self.frames
                        .push(hyperchad_renderer_native_protocol::codec::encode_frame(
                            &frame,
                        ));
                }
            }
        }

        fn texts(&self) -> Vec<String> {
            self.scene
                .nodes()
                .values()
                .filter_map(|node| match &node.data.content {
                    Content::Text(text) => Some(text.content.clone()),
                    _ => None,
                })
                .collect()
        }

        fn find(&self, matches: impl Fn(&Content) -> bool) -> NodeId {
            *self
                .scene
                .nodes()
                .iter()
                .find(|(_, node)| matches(&node.data.content))
                .map(|(id, _)| id)
                .expect("node not found")
        }
    }

    #[test]
    fn the_first_page_reaches_the_toolkit() {
        let harness = Harness::new(Router::new(), "<div><span>hello</span></div>");
        assert_eq!(harness.texts(), ["hello"]);
    }

    #[test]
    fn tapping_a_link_navigates_through_the_origin_and_back_returns() {
        let router = Router::new()
            .with_route("/next", |_: RouteRequest| async {
                page("<div><span>next page</span></div>")
            })
            .with_route("/", |_: RouteRequest| async {
                page(r#"<div><a href="/next">go</a></div>"#)
            });
        let mut harness = Harness::new(router, r#"<div><a href="/next">go</a></div>"#);
        let link =
            harness.find(|content| matches!(content, Content::Control(Control::Link { .. })));
        harness.host.input(Input::Activated { id: link });
        harness.settle();
        assert_eq!(harness.texts(), ["next page"]);
        assert_eq!(harness.host.current_url(), "/next");

        assert!(harness.host.can_go_back());
        harness.host.input(Input::Back);
        harness.settle();
        assert_eq!(harness.texts(), ["go"]);
        assert!(!harness.host.can_go_back());
    }

    #[test]
    fn tapping_inside_a_link_follows_it() {
        // An album's cover: a tap on what's drawn inside the link (its hover
        // overlay, its text) follows the link, as the click bubbles in a
        // browser.
        let router = Router::new().with_route("/next", |_: RouteRequest| async {
            page("<div><span>next page</span></div>")
        });
        let mut harness = Harness::new(
            router,
            r#"<div><a href="/next"><div><span>cover</span></div></a></div>"#,
        );
        let cover = harness
            .find(|content| matches!(content, Content::Text(text) if text.content == "cover"));
        harness.host.input(Input::Activated { id: cover });
        harness.settle();
        assert_eq!(harness.texts(), ["next page"]);
    }

    #[test]
    fn a_link_the_platform_hands_the_app_opens_its_page() {
        // A deep link: the app goes to the page, query and all, as if a link
        // on the page shown had been followed.
        let router =
            Router::new().with_route("/auth/callback", |request: RouteRequest| async move {
                let code = request.query.get("code").cloned().unwrap_or_default();
                page(&format!("<div><span>signed in {code}</span></div>"))
            });
        let mut harness = Harness::new(router, "<div><span>sign in</span></div>");
        harness.host.input(Input::Open {
            url: "/auth/callback?code=4%2F0".to_owned(),
        });
        harness.settle();
        assert_eq!(harness.texts(), ["signed in 4/0"]);
    }

    #[test]
    fn a_link_that_launches_the_app_opens_once_its_first_page_arrives() {
        let router = Router::new().with_route("/auth/callback", |_: RouteRequest| async {
            page("<div><span>signed in</span></div>")
        });
        let (mut host, worker) =
            NativeHost::new(Calculator::new(Fixed, defaults()), "/", Arc::new(|| {})).unwrap();
        // Before any page: the platform launched the app with the link.
        host.input(Input::Open {
            url: "/auth/callback".to_owned(),
        });
        host.navigate_to(page("<div><span>home</span></div>"))
            .unwrap();
        let mut harness = Harness {
            host,
            worker: Box::pin(worker.run(router)),
            scene: Scene::new(),
            now: 0,
            frames: Vec::new(),
        };
        harness.host.input(Input::Resize {
            width: 400.0,
            height: 300.0,
            scale: 2.0,
        });
        harness.settle();
        assert_eq!(harness.texts(), ["signed in"]);
    }

    #[test]
    fn a_box_loading_itself_is_not_tappable() {
        // A list that loads its items when shown: a tap on it is a tap on
        // what's inside, not a reload, so it doesn't take taps itself.
        let router = Router::new().with_route("/more", |_: RouteRequest| async {
            page("<div><span>loaded</span></div>")
        });
        let harness = Harness::new(
            router,
            r#"<div><div hx-get="/more" hx-trigger="load" sx-height="50"><span>loading</span></div><button hx-get="/more">retry</button></div>"#,
        );
        let tappable = harness
            .scene
            .nodes()
            .values()
            .filter(|node| node.data.interactive)
            .count();
        // Only the button, whose route a click fires.
        assert_eq!(tappable, 1);
    }

    #[test]
    fn tapping_a_cover_with_hover_controls_follows_its_link() {
        // An album card: a link around a cover whose controls show on hover.
        // A tap (touch down and up, then the toolkit's activation of the
        // hovered box) follows the link.
        let show = hyperchad_actions::ActionType::show_last_child()
            .to_string()
            .replace('"', "&quot;");
        let play = hyperchad_actions::ActionType::set_background_self("#ffffff")
            .to_string()
            .replace('"', "&quot;");
        let html = format!(
            r##"<div><a href="/next"><div id="cover" sx-width="100" sx-height="100" sx-position="relative" fx-hover="{show}"><div sx-width="100" sx-height="100" sx-background="#000000"></div><div sx-width="100" sx-height="100" sx-position="absolute" sx-visibility="hidden"><button sx-position="absolute" sx-width="20" sx-height="20" fx-click="{play}"></button></div></div></a></div>"##
        );
        let router = Router::new().with_route("/next", |_: RouteRequest| async {
            page("<div><span>next page</span></div>")
        });
        let mut harness = Harness::new(router, &html);
        let cover = *harness
            .scene
            .nodes()
            .iter()
            .find(|(_, node)| {
                node.data.interactive
                    && (node.rect.width - 100.0).abs() < f32::EPSILON
                    && node.data.style.background.is_none()
            })
            .map(|(id, _)| id)
            .expect("the cover's hover box");
        for phase in [PointerPhase::Down, PointerPhase::Up] {
            harness.host.input(Input::Pointer {
                gesture: 1,
                phase,
                x: 60.0,
                y: 60.0,
                button: hyperchad_renderer_native_protocol::PointerButton::Primary,
                touch: true,
                modifiers: hyperchad_renderer_native_protocol::Modifiers::default(),
            });
        }
        harness.host.input(Input::Activated { id: cover });
        harness.settle();
        assert_eq!(harness.texts(), ["next page"]);
    }

    #[test]
    fn a_tapped_submit_button_with_click_actions_still_submits_its_form() {
        // A game's rack tile: a form's submit button that flashes when tapped
        // (as a browser runs a click's handlers, then submits).
        let flash = hyperchad_actions::ActionType::set_background_self("#ffffff")
            .to_string()
            .replace('"', "&quot;");
        let hover = hyperchad_actions::ActionType::set_background_self("#eeeeee")
            .to_string()
            .replace('"', "&quot;");
        let picked = Arc::new(Mutex::new(false));
        let seen = picked.clone();
        let router = Router::new().with_route("/pick", move |_: RouteRequest| {
            *seen.lock().unwrap() = true;
            async { page("<div id=\"app\"><span>picked</span></div>") }
        });
        let html = format!(
            r##"<div id="app"><form hx-post="/pick" hx-target="#app"><button type="submit" sx-width="40" sx-height="40" sx-background="#ffcc00" fx-hover="{hover}" fx-click="{flash}">D</button></form></div>"##
        );
        let mut harness = Harness::new(router, &html);
        let button =
            harness.find(|content| matches!(content, Content::Control(Control::Button { .. })));
        for phase in [PointerPhase::Down, PointerPhase::Up] {
            harness.host.input(Input::Pointer {
                gesture: 1,
                phase,
                x: 20.0,
                y: 20.0,
                button: hyperchad_renderer_native_protocol::PointerButton::Primary,
                touch: true,
                modifiers: hyperchad_renderer_native_protocol::Modifiers::default(),
            });
        }
        harness.host.input(Input::Activated { id: button });
        harness.settle();
        assert!(*picked.lock().unwrap());
    }

    #[test]
    fn a_scroller_a_swap_replaces_keeps_its_offset() {
        // A zoomed board: scrolled, then replaced by the page a move returns.
        let board = r##"<div id="app"><form hx-post="/move" hx-target="#app"><button type="submit" sx-width="40" sx-height="40">Play</button></form><div sx-height="100" sx-overflow-y="auto"><div sx-height="400"></div></div></div>"##;
        let router =
            Router::new().with_route("/move", move |_: RouteRequest| async move { page(board) });
        let mut harness = Harness::new(router, board);
        let scroller = |harness: &Harness| {
            harness
                .scene
                .nodes()
                .iter()
                .find(|(_, node)| node.data.scroll.is_some())
                .map(|(id, _)| *id)
                .expect("a scroll container")
        };
        let before = scroller(&harness);
        harness.host.input(Input::Scroll {
            id: before,
            x: 0.0,
            y: 60.0,
        });
        harness.settle();
        let button =
            harness.find(|content| matches!(content, Content::Control(Control::Button { .. })));
        harness.host.input(Input::Activated { id: button });
        harness.settle();
        // The new page's scroller is shown in the old one's view, as it was.
        let after = scroller(&harness);
        assert_eq!(after, before, "the new scroller reuses the old one's view");
        assert_eq!(harness.scene.nodes()[&after].scroll, (0.0, 60.0));
    }

    /// The patches of the frames `harness` sent since it had sent `since`.
    fn patches_since(harness: &Harness, since: usize) -> Vec<Patch> {
        harness.frames[since..]
            .iter()
            .flat_map(|bytes| {
                hyperchad_renderer_native_protocol::codec::decode_frame(bytes)
                    .unwrap()
                    .patches
            })
            .collect()
    }

    #[test]
    fn a_swap_to_a_nearly_identical_page_updates_only_what_changed() {
        // A move answers with the whole page again, every element new to the
        // document; the toolkit's views stay, and only the score changes.
        let page_with = |score: u32| {
            format!(
                r##"<div id="app"><form hx-post="/move" hx-target="#app"><button type="submit" sx-width="40" sx-height="40">Play</button></form><div>Score {score}</div><div><div>A</div><div>B</div><div>C</div></div></div>"##
            )
        };
        let next = page_with(2);
        let router = Router::new().with_route("/move", move |_: RouteRequest| {
            let next = next.clone();
            async move { page(&next) }
        });
        let mut harness = Harness::new(router, &page_with(1));
        let before = harness.scene.nodes().len();
        let sent = harness.frames.len();
        let button =
            harness.find(|content| matches!(content, Content::Control(Control::Button { .. })));
        harness.host.input(Input::Activated { id: button });
        harness.settle();
        assert!(harness.texts().contains(&"Score 2".to_owned()));
        let patches = patches_since(&harness, sent);
        let rebuilt = patches
            .iter()
            .filter(|patch| matches!(patch, Patch::Insert { .. } | Patch::Remove { .. }))
            .count();
        assert_eq!(
            rebuilt, 0,
            "rebuilt {rebuilt} of {before} views: {patches:?}"
        );
        let updated = patches
            .iter()
            .filter(|patch| matches!(patch, Patch::Update { .. }))
            .count();
        assert_eq!(updated, 1, "{patches:?}");
    }

    #[test]
    fn a_scroller_shown_in_another_pages_view_starts_at_the_top() {
        let first = r#"<div><a href="/next">Next</a><div sx-height="100" sx-overflow-y="auto"><div sx-height="400"></div></div></div>"#;
        let second = r#"<div><a href="/">Back</a><div sx-height="100" sx-overflow-y="auto"><div sx-height="500"></div></div></div>"#;
        let router =
            Router::new().with_route("/next", move |_: RouteRequest| async move { page(second) });
        let mut harness = Harness::new(router, first);
        let scroller = |harness: &Harness| {
            harness
                .scene
                .nodes()
                .iter()
                .find(|(_, node)| node.data.scroll.is_some())
                .map(|(id, _)| *id)
                .expect("a scroll container")
        };
        let before = scroller(&harness);
        harness.host.input(Input::Scroll {
            id: before,
            x: 0.0,
            y: 60.0,
        });
        harness.settle();
        let sent = harness.frames.len();
        let link =
            harness.find(|content| matches!(content, Content::Control(Control::Link { .. })));
        harness.host.input(Input::Activated { id: link });
        harness.settle();
        assert!(harness.texts().contains(&"Back".to_owned()));
        let after = scroller(&harness);
        assert_eq!(after, before, "the new page's scroller reuses the view");
        // The view, scrolled by the user, is told to go back to the top.
        assert!(
            patches_since(&harness, sent).contains(&Patch::SetScroll {
                id: after,
                x: 0.0,
                y: 0.0
            }),
            "{:?}",
            patches_since(&harness, sent)
        );
    }

    #[test]
    fn a_field_never_shows_in_another_fields_view() {
        let first =
            r#"<div><a href="/next">Next</a><input type="text" name="a" value="one" /></div>"#;
        let second = r#"<div><a href="/">Back</a><input type="text" name="b" value="two" /></div>"#;
        let router =
            Router::new().with_route("/next", move |_: RouteRequest| async move { page(second) });
        let mut harness = Harness::new(router, first);
        let field = |harness: &Harness| {
            harness.find(|content| matches!(content, Content::Control(Control::TextField { .. })))
        };
        let before = field(&harness);
        let link =
            harness.find(|content| matches!(content, Content::Control(Control::Link { .. })));
        harness.host.input(Input::Activated { id: link });
        harness.settle();
        assert!(harness.texts().contains(&"Back".to_owned()));
        assert_ne!(field(&harness), before);
    }

    #[test]
    fn what_the_app_draws_on_a_canvas_reaches_the_toolkit() {
        use hyperchad_renderer::canvas::{CanvasAction, CanvasUpdate, Pos};
        use hyperchad_renderer_native_protocol::CanvasOp;

        let mut harness = Harness::new(
            Router::new(),
            r#"<div><canvas id="viz" sx-width="100" sx-height="20"></canvas></div>"#,
        );
        let canvas = harness.find(|content| matches!(content, Content::Canvas(_)));
        assert_eq!(
            harness.scene.nodes()[&canvas].data.content,
            Content::Canvas(Vec::new())
        );

        harness
            .host
            .handle
            .submit(DocumentCommand::Canvas(CanvasCommand::Update(
                CanvasUpdate {
                    target: "viz".to_owned(),
                    canvas_actions: vec![
                        CanvasAction::Clear,
                        CanvasAction::FillRect(Pos(1.0, 2.0), Pos(3.0, 4.0)),
                    ],
                },
            )))
            .unwrap();
        harness.settle();
        assert_eq!(
            harness.scene.nodes()[&canvas].data.content,
            Content::Canvas(vec![CanvasOp::FillRect([1.0, 2.0], [3.0, 4.0])])
        );
    }

    #[test]
    fn a_submitted_form_sends_the_values_the_user_typed() {
        let received = Arc::new(Mutex::new(None));
        let seen = received.clone();
        let router = Router::new().with_route("/search", move |request: RouteRequest| {
            *seen.lock().unwrap() = Some(request.query);
            async { page("<div><span>results</span></div>") }
        });
        let mut harness = Harness::new(
            router,
            r#"<form action="/search" method="get"><input type="text" name="q" value="" /><button type="submit">Search</button></form>"#,
        );
        let field =
            harness.find(|content| matches!(content, Content::Control(Control::TextField { .. })));
        let button =
            harness.find(|content| matches!(content, Content::Control(Control::Button { .. })));
        harness.host.input(Input::TextChanged {
            id: field,
            value: "scrabble".into(),
        });
        harness.host.input(Input::Activated { id: button });
        harness.settle();
        assert_eq!(
            received
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|query| query.get("q").cloned()),
            Some("scrabble".to_owned())
        );
        // The response replaced the page; it was not swapped into the form.
        assert_eq!(harness.texts(), ["results"]);
        assert_eq!(harness.host.current_url(), "/search");
    }

    #[test]
    fn return_in_a_field_submits_its_form_through_the_default_button() {
        let received = Arc::new(Mutex::new(None));
        let seen = received.clone();
        let router = Router::new().with_route("/search", move |request: RouteRequest| {
            *seen.lock().unwrap() = Some(request.query);
            async { page("<div><span>results</span></div>") }
        });
        let mut harness = Harness::new(
            router,
            r#"<form action="/search" method="get"><input type="text" name="q" value="" /><button type="button">Clear</button><button type="submit">Search</button></form>"#,
        );
        let field =
            harness.find(|content| matches!(content, Content::Control(Control::TextField { .. })));
        harness.host.input(Input::TextChanged {
            id: field,
            value: "tiles".into(),
        });
        harness.host.input(Input::Submit { id: field });
        harness.settle();
        let query = received
            .lock()
            .unwrap()
            .clone()
            .expect("the form was submitted");
        assert_eq!(query.get("q").map(String::as_str), Some("tiles"));
        assert_eq!(harness.texts(), ["results"]);
    }

    fn titled(title: &str, html: &str) -> View {
        View {
            primary: Some(html.parse().unwrap()),
            title: Some(title.to_owned()),
            ..View::default()
        }
    }

    /// Writes (with `HYPERCHAD_PROTOCOL_BLESS`) or checks the parity corpus
    /// `name`: the harness's frames, each a little-endian `u32` length and its
    /// bytes, and the dump of the scene they build. Every toolkit's scene model
    /// replays the frames to the same dump.
    fn corpus(name: &str, harness: &Harness) -> Vec<hyperchad_renderer_native_protocol::Frame> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/protocol/fixtures/corpus");
        let mut frames = Vec::new();
        for frame in &harness.frames {
            frames.extend_from_slice(&u32::try_from(frame.len()).unwrap().to_le_bytes());
            frames.extend_from_slice(frame);
        }
        let dump = harness.scene.dump();
        let (frames_path, dump_path) = (
            format!("{dir}/{name}.frames"),
            format!("{dir}/{name}.scene"),
        );
        if std::env::var_os("HYPERCHAD_PROTOCOL_BLESS").is_some() {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(&frames_path, &frames).unwrap();
            std::fs::write(&dump_path, &dump).unwrap();
        }
        assert_eq!(
            std::fs::read(&frames_path).unwrap(),
            frames,
            "{frames_path} (bless to update)"
        );
        assert_eq!(
            std::fs::read_to_string(&dump_path).unwrap(),
            dump,
            "{dump_path} (bless to update)"
        );
        // A fresh scene replaying the frames reaches the same dump.
        let mut replay = Scene::new();
        let decoded: Vec<_> = harness
            .frames
            .iter()
            .map(|bytes| hyperchad_renderer_native_protocol::codec::decode_frame(bytes).unwrap())
            .collect();
        for frame in &decoded {
            replay.apply(frame).unwrap();
        }
        assert_eq!(replay.dump(), dump);
        decoded
    }

    fn link_to(harness: &Harness, href: &str) -> NodeId {
        harness.find(
            |content| matches!(content, Content::Control(Control::Link { href: h }) if h == href),
        )
    }

    fn corpus_navigation() -> Vec<hyperchad_renderer_native_protocol::Frame> {
        let home = r##"<div sx-background="#f3f4f6" sx-padding="8" sx-gap="8"><div sx-background="#ffffff" sx-border-radius="8" sx-padding="8"><span sx-color="#111827">Native views</span><span>Laid out in Rust.</span></div><a href="/list">A long list</a></div>"##;
        let rows = (1..=20).fold(String::new(), |mut rows, row| {
            use std::fmt::Write as _;
            let _ = write!(rows, r#"<div sx-height="20"><span>Row {row}</span></div>"#);
            rows
        });
        let list_page = format!(
            r##"<div sx-background="#ffffff"><div id="rows" sx-height="120" sx-overflow-y="auto">{rows}</div><a href="/">Back home</a></div>"##
        );
        let router = Router::new()
            .with_route("/list", move |_: RouteRequest| {
                let list = list_page.clone();
                async move { titled("A long list", &list) }
            })
            .with_route(
                "/",
                move |_: RouteRequest| async move { titled("Home", home) },
            );
        let mut harness = Harness::new(router, home);
        let link = link_to(&harness, "/list");
        harness.host.input(Input::Activated { id: link });
        harness.settle();
        let rows = harness
            .scene
            .nodes()
            .iter()
            .find(|(_, node)| node.data.scroll.is_some())
            .map(|(id, _)| *id)
            .expect("a scroll container");
        harness.host.input(Input::Scroll {
            id: rows,
            x: 0.0,
            y: 60.0,
        });
        harness.settle();
        harness.host.input(Input::Back);
        harness.settle();
        corpus("navigation", &harness)
    }

    fn corpus_forms() -> Vec<hyperchad_renderer_native_protocol::Frame> {
        let form = r#"<form action="/result" method="get" sx-gap="4"><input type="text" name="word" value="" placeholder="Type a word" /><input type="checkbox" name="double" /><button type="submit">Submit</button></form>"#;
        let router = Router::new().with_route("/result", |request: RouteRequest| async move {
            let word = request.query.get("word").cloned().unwrap_or_default();
            let kind = request.query.get("kind").cloned().unwrap_or_default();
            let double = request.query.contains_key("double");
            titled(
                "Submitted",
                &format!("<div><span>{word}</span><span>{kind}</span><span>{double}</span></div>"),
            )
        });
        // HTML strings have no `select`: build it and put it before the button.
        let option = |value: &str, label: &str| hyperchad_transformer::Container {
            element: Element::Option {
                value: Some(value.into()),
                disabled: None,
            },
            children: vec![hyperchad_transformer::Container {
                element: Element::Raw {
                    value: label.into(),
                },
                ..hyperchad_transformer::Container::default()
            }],
            ..hyperchad_transformer::Container::default()
        };
        let select = hyperchad_transformer::Container {
            element: Element::Select {
                name: Some("kind".into()),
                selected: Some("word".into()),
                multiple: None,
                disabled: None,
                autofocus: None,
            },
            children: vec![option("word", "Word"), option("phrase", "Phrase")],
            ..hyperchad_transformer::Container::default()
        };
        let mut view = page(form);
        let primary = view.primary.as_mut().unwrap();
        let form_node = if matches!(primary.element, Element::Form { .. }) {
            primary
        } else {
            &mut primary.children[0]
        };
        let button = form_node.children.len() - 1;
        form_node.children.insert(button, select);
        let mut harness = Harness::with_view(router, view);
        let field =
            harness.find(|content| matches!(content, Content::Control(Control::TextField { .. })));
        let checkbox =
            harness.find(|content| matches!(content, Content::Control(Control::Checkbox { .. })));
        let select =
            harness.find(|content| matches!(content, Content::Control(Control::Select { .. })));
        harness.host.input(Input::Focused { id: Some(field) });
        harness.host.input(Input::TextChanged {
            id: field,
            value: "scrabble".into(),
        });
        harness.settle();
        harness.host.input(Input::Toggled {
            id: checkbox,
            checked: true,
        });
        harness.host.input(Input::Selected {
            id: select,
            index: 1,
        });
        harness.settle();
        harness.host.input(Input::Submit { id: field });
        harness.settle();
        corpus("forms", &harness)
    }

    fn corpus_updates() -> Vec<hyperchad_renderer_native_protocol::Frame> {
        fn action(action: &hyperchad_actions::ActionType) -> String {
            action.to_string().replace('"', "&quot;")
        }
        let item = |id: &str, text: &str| {
            format!(r#"<div id="{id}" sx-height="24"><span>{text}</span></div>"#)
        };
        let toggle = action(&hyperchad_actions::ActionType::Multi(vec![
            hyperchad_actions::ActionType::toggle_display_by_id("extra"),
            hyperchad_actions::ActionType::set_background_self("#22c55e"),
        ]));
        let focus = action(&hyperchad_actions::ActionType::focus_by_id("name"));
        let scroll = action(&hyperchad_actions::ActionType::scroll_into_view_by_id(
            "last",
        ));
        let rows = (1..=10).fold(String::new(), |mut rows, row| {
            use std::fmt::Write as _;
            let id = if row == 10 { r#" id="last""# } else { "" };
            let _ = write!(
                rows,
                r#"<div{id} sx-height="20"><span>Row {row}</span></div>"#
            );
            rows
        });
        let html = format!(
            r##"<div sx-background="#fff7ed" sx-gap="4"><div id="toggle" sx-height="24" sx-background="#ef4444" fx-click="{toggle}"><span>Toggle</span></div><div id="extra" sx-height="40"><span>Extra</span></div><input type="text" id="name" name="name" value="" /><div id="focuser" sx-height="24" fx-click="{focus}"><span>Focus</span></div><div id="rows" sx-height="60" sx-overflow-y="auto">{rows}</div><div id="scroller" sx-height="24" fx-click="{scroll}"><span>Scroll</span></div><div id="list">{}{}{}</div><div id="shuffle" sx-height="24" hx-get="/shuffled" hx-target="#list" hx-swap="children"><span>Shuffle</span></div></div>"##,
            item("a", "Apple"),
            item("b", "Banana"),
            item("c", "Cherry")
        );
        let shuffled = format!(
            "{}{}{}",
            item("c", "Cherry"),
            item("a", "Apricot"),
            item("d", "Date")
        );
        let router = Router::new().with_route("/shuffled", move |_: RouteRequest| {
            let shuffled = shuffled.clone();
            async move { page(&shuffled) }
        });
        let mut harness = Harness::new(router, &html);
        let by_text = |harness: &Harness, label: &str| -> NodeId {
            // The interactive box around a label.
            let text = harness
                .find(|content| matches!(content, Content::Text(text) if text.content == label));
            let mut id = text;
            loop {
                let node = harness.scene.node(id).unwrap();
                if node.data.interactive {
                    return id;
                }
                id = node.parent.expect("an interactive ancestor");
            }
        };
        for label in ["Toggle", "Focus", "Scroll", "Shuffle"] {
            let id = by_text(&harness, label);
            harness.host.input(Input::Activated { id });
            harness.settle();
        }
        corpus("updates", &harness)
    }

    /// The corpora every toolkit's scene model replays (see `Scene::dump`), and
    /// that between them they use every kind of patch.
    #[test]
    fn parity_corpus() {
        let mut kinds = std::collections::BTreeSet::new();
        for frames in [corpus_navigation(), corpus_forms(), corpus_updates()] {
            for frame in frames {
                for patch in frame.patches {
                    kinds.insert(match patch {
                        hyperchad_renderer_native_protocol::Patch::Insert { .. } => "insert",
                        hyperchad_renderer_native_protocol::Patch::Remove { .. } => "remove",
                        hyperchad_renderer_native_protocol::Patch::Move { .. } => "move",
                        hyperchad_renderer_native_protocol::Patch::Update { .. } => "update",
                        hyperchad_renderer_native_protocol::Patch::SetRect { .. } => "set-rect",
                        hyperchad_renderer_native_protocol::Patch::SetScroll { .. } => "set-scroll",
                        hyperchad_renderer_native_protocol::Patch::SetBackground { .. } => {
                            "set-background"
                        }
                        hyperchad_renderer_native_protocol::Patch::SetTitle { .. } => "set-title",
                        hyperchad_renderer_native_protocol::Patch::Focus { .. } => "focus",
                    });
                }
            }
        }
        eprintln!("CORPUS KINDS {kinds:?}");
        assert_eq!(
            kinds.into_iter().collect::<Vec<_>>(),
            [
                "focus",
                "insert",
                "move",
                "remove",
                "set-background",
                "set-rect",
                "set-scroll",
                "set-title",
                "update"
            ]
        );
    }

    #[test]
    fn web_links_leave_the_app_as_effects() {
        let mut harness = Harness::new(
            Router::new(),
            r#"<div><a href="https://example.com/">out</a></div>"#,
        );
        let link =
            harness.find(|content| matches!(content, Content::Control(Control::Link { .. })));
        harness.host.input(Input::Activated { id: link });
        harness.settle();
        assert!(matches!(
            harness.host.take_effects().as_slice(),
            [HostEffect::OpenExternal(url)] if url == "https://example.com/"
        ));
    }

    #[test]
    fn the_page_names_its_live_channels_and_global_events_route() {
        let mut harness = Harness::new(
            Router::new(),
            r#"<div data-shared-state-channel="game:7"><span>before</span><div id="live" fx-global-shared-state-event="hide-self"></div></div>"#,
        );
        assert_eq!(
            harness.host.shared_state_channels(),
            std::collections::BTreeSet::from(["game:7".to_owned()])
        );
        harness
            .host
            .dispatch_global("shared-state-event", Some(r#"{"revision":2}"#));
        harness.settle();
        assert_eq!(harness.host.take_diagnostics(), Vec::<String>::new());
    }

    #[test]
    fn a_lasting_state_shows_on_pages_that_arrive_after_it_changed() {
        // A page whose hidden indicator shows on `shared-state-connected`, as a
        // page's `fx-global-shared-state-connected` does.
        let status_page = || {
            let mut view = page(
                r#"<div><span>page</span><span id="online" sx-hidden="true">online</span></div>"#,
            );
            let root = view.primary.as_mut().unwrap();
            let indicator = root.find_element_by_str_id_mut("online").unwrap();
            indicator.actions.push(hyperchad_actions::Action {
                trigger: hyperchad_actions::ActionTrigger::Event(
                    "shared-state-connected".to_owned(),
                ),
                effect: hyperchad_actions::ActionType::display_by_id("online").into(),
            });
            view
        };
        let online = |harness: &Harness| harness.texts().contains(&"online".to_owned());
        for sticky in [true, false] {
            let mut harness = Harness::with_view(Router::new(), status_page());
            assert!(!online(&harness));
            if sticky {
                harness.host.dispatch_sticky_global(
                    "shared-state-connection",
                    "shared-state-connected",
                    None,
                );
            } else {
                harness.host.dispatch_global("shared-state-connected", None);
            }
            harness.settle();
            assert!(online(&harness));

            // A new page, rendered with the indicator hidden.
            harness.host.navigate_to(status_page()).unwrap();
            harness.settle();
            assert_eq!(harness.host.take_diagnostics(), Vec::<String>::new());
            assert_eq!(online(&harness), sticky, "sticky: {sticky}");
        }
    }

    /// A page whose hidden indicator shows on `shared-state-connected`, as a
    /// page's `fx-global-shared-state-connected` does; its action also names
    /// elements the page doesn't have.
    fn status_page() -> View {
        let mut view = page(
            r#"<div><div id="refresh" sx-hidden="true"><span>r</span></div><span>game</span><span id="online" sx-hidden="true">online</span></div>"#,
        );
        let root = view.primary.as_mut().unwrap();
        // Reloads the page on a live update, as a game page does.
        root.find_element_by_str_id_mut("refresh")
            .unwrap()
            .actions
            .push(hyperchad_actions::Action {
                trigger: hyperchad_actions::ActionTrigger::Event("shared-state-event".to_owned()),
                effect: hyperchad_actions::ActionType::Navigate {
                    url: "/game".to_owned(),
                }
                .into(),
            });
        let indicator = root.find_element_by_str_id_mut("online").unwrap();
        indicator.actions.push(hyperchad_actions::Action {
            trigger: hyperchad_actions::ActionTrigger::Event("shared-state-connected".to_owned()),
            effect: hyperchad_actions::ActionType::Multi(vec![
                hyperchad_actions::ActionType::no_display_by_id("missing"),
                hyperchad_actions::ActionType::display_by_id("online"),
            ])
            .into(),
        });
        view
    }

    #[test]
    fn a_routed_page_is_ready_for_events_once_it_arrives() {
        let router = Router::new().with_route("/game", |_: RouteRequest| async { status_page() });
        let mut harness = Harness::new(router, "<div><span>home</span></div>");
        harness.host.input(Input::Open {
            url: "/game".to_owned(),
        });
        harness.settle();
        assert_eq!(harness.host.take_diagnostics(), Vec::<String>::new());
        harness.host.dispatch_global("shared-state-connected", None);
        harness.settle();
        assert_eq!(harness.host.take_diagnostics(), Vec::<String>::new());
        assert!(harness.texts().contains(&"online".to_owned()));
    }

    #[test]
    fn a_lasting_state_stays_shown_when_a_live_update_reloads_the_page() {
        let router = Router::new().with_route("/game", |_: RouteRequest| async { status_page() });
        let mut harness = Harness::with_view(router, status_page());
        harness.host.dispatch_sticky_global(
            "shared-state-connection",
            "shared-state-connected",
            None,
        );
        harness.settle();
        assert!(harness.texts().contains(&"online".to_owned()));
        for _ in 0..2 {
            harness
                .host
                .dispatch_global("shared-state-event", Some("{}"));
            harness.settle();
            assert_eq!(harness.host.take_diagnostics(), Vec::<String>::new());
            assert!(
                harness.texts().contains(&"online".to_owned()),
                "{:?}",
                harness.texts()
            );
        }
    }

    #[test]
    fn a_lasting_state_from_another_page_shows_on_a_routed_one() {
        let router = Router::new().with_route("/game", |_: RouteRequest| async { status_page() });
        let mut harness = Harness::new(router, "<div><span>home</span></div>");
        harness.host.dispatch_sticky_global(
            "shared-state-connection",
            "shared-state-connected",
            None,
        );
        harness.settle();
        // Opened through the router, as links, posts and refreshes are.
        harness.host.input(Input::Open {
            url: "/game".to_owned(),
        });
        harness.settle();
        assert_eq!(harness.host.take_diagnostics(), Vec::<String>::new());
        assert!(harness.texts().contains(&"game".to_owned()));
        assert!(
            harness.texts().contains(&"online".to_owned()),
            "{:?}",
            harness.texts()
        );
    }

    #[test]
    fn hover_ends_when_a_finger_lifts_but_not_when_a_mouse_releases() {
        let hover = hyperchad_actions::ActionType::set_background_self("#ffffff")
            .to_string()
            .replace('"', "&quot;");
        let html = format!(
            r##"<div sx-width="100" sx-height="100" sx-background="#000000" fx-hover="{hover}"></div>"##
        );
        let html = html.as_str();
        for (touch, stays) in [(true, false), (false, true)] {
            let mut harness = Harness::new(Router::new(), html);
            let before = harness.scene.nodes().clone();
            for (gesture_phase, x) in [(PointerPhase::Down, 10.0), (PointerPhase::Up, 10.0)] {
                harness.host.input(Input::Pointer {
                    gesture: 1,
                    phase: gesture_phase,
                    x,
                    y: 10.0,
                    button: hyperchad_renderer_native_protocol::PointerButton::Primary,
                    touch,
                    modifiers: hyperchad_renderer_native_protocol::Modifiers::default(),
                });
            }
            harness.settle();
            assert_eq!(harness.host.take_diagnostics(), Vec::<String>::new());
            assert_eq!(harness.scene.nodes() != &before, stays, "touch: {touch}");
        }
    }

    #[test]
    fn a_reset_request_rebuilds_the_toolkit_tree() {
        let mut harness = Harness::new(Router::new(), "<div><span>kept</span></div>");
        harness.host.input(Input::ResetRequested);
        harness.now += 16;
        let frame = harness.host.frame(harness.now).expect("a reset frame");
        assert!(frame.reset);
        let mut fresh = Scene::new();
        fresh.apply(&frame).unwrap();
        assert_eq!(fresh.nodes(), harness.scene.nodes());
    }
}
