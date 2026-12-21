//! Ordered event routing, independent of action evaluation and network execution.
//!
//! Call `reconcile` after document mutations and `refresh_geometry` after layout or
//! scroll changes. Feed inputs in native order, once. Widgets own activation and
//! editing; mark their pointer input with `native_widget` and report activation
//! separately using the same gesture ID. Raw release routes `Click`/`ClickOutside`;
//! native pointer activation only acknowledges that gesture. Do not report it as
//! an uncorrelated activation. All positions are logical screen points.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::collections::{BTreeMap, BTreeSet};

use emath::{Pos2, Rect, Vec2};
use hyperchad_actions::{Action, ActionTrigger};

use crate::document::{Document, ElementKey, ElementStamp};
use crate::geometry::GeometrySnapshot;

/// Structured event payload. No expressions are evaluated by this module.
#[derive(Clone, Debug, PartialEq)]
pub enum EventValue {
    /// Absent value.
    Null,
    /// Checkbox/toggle state.
    Bool(bool),
    /// Numeric value.
    Number(f64),
    /// Text, including browser-compatible logical key names.
    String(String),
    /// Ordered values.
    Array(Vec<Self>),
    /// Named fields, including request metadata.
    Object(BTreeMap<String, Self>),
}

/// Whether an action starts, fires imperatively, or reverses a hover activation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventPhase {
    /// One-shot action.
    Fire,
    /// Hover entered.
    Enter,
    /// Hover left, or its binding was removed/replaced.
    Leave,
}

/// One selected binding, ready for the shared action runtime.
#[derive(Clone, Debug)]
pub struct UiEvent {
    /// Monotonic input/lifecycle operation sequence; one operation may select many bindings.
    pub sequence: u64,
    /// Content stamp at dispatch (at activation for teardown of removed bindings).
    pub source: ElementStamp,
    /// Index into the source's authored `actions` array.
    pub action_index: usize,
    /// Exact model trigger; no invented bubbling phases.
    pub trigger: ActionTrigger,
    /// Execution or hover reversal.
    pub phase: EventPhase,
    /// Action value; keyboard events use their logical key string.
    pub value: EventValue,
    /// Full keyboard metadata when dispatched from a key.
    pub keyboard: Option<KeyboardEvent>,
    /// Full pointer metadata when dispatched from a pointer.
    pub pointer: Option<PointerEvent>,
}

/// Modifier keys held during an input event.
///
/// `command` is the platform's shortcut modifier: Cmd on Apple platforms and Ctrl
/// elsewhere. `mac_cmd` is the Apple Cmd key itself and is false on other platforms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "Independent modifier keys, each pressed or not"
)]
pub struct Modifiers {
    /// Alt (Option on Apple platforms).
    pub alt: bool,
    /// Control.
    pub ctrl: bool,
    /// Shift.
    pub shift: bool,
    /// The Apple Cmd key.
    pub mac_cmd: bool,
    /// The platform's shortcut modifier.
    pub command: bool,
}

impl Modifiers {
    /// No modifier held.
    pub const NONE: Self = Self {
        alt: false,
        ctrl: false,
        shift: false,
        mac_cmd: false,
        command: false,
    };
    /// Only Alt held.
    pub const ALT: Self = Self {
        alt: true,
        ..Self::NONE
    };
    /// Only Control held.
    pub const CTRL: Self = Self {
        ctrl: true,
        ..Self::NONE
    };
    /// Only Shift held.
    pub const SHIFT: Self = Self {
        shift: true,
        ..Self::NONE
    };
}

/// A pointer button. Touches report `Primary`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    /// The main button: left mouse button, or a touch.
    Primary,
    /// The secondary button, usually right; opens context menus.
    Secondary,
    /// The middle button or wheel press.
    Middle,
    /// The first extra button, usually "back".
    Extra1,
    /// The second extra button, usually "forward".
    Extra2,
}

/// Full normalized keyboard metadata supplied by the native integration.
///
/// Toolkit key enums cannot reconstruct arbitrary Unicode logical keys or native
/// physical codes. The adapter must provide these strings rather than debug-print
/// a toolkit key. Text/IME mutation belongs to the widget, never this router.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "Independent native keyboard facts; retain the normalized widget integration contract"
)]
pub struct KeyboardEvent {
    /// Browser-style logical key (e.g. `ArrowLeft`, `a`, or `é`).
    pub key: String,
    /// Native physical code if available; never guessed from the logical key.
    pub code: Option<String>,
    /// True on keydown, false on keyup. Key-up only reaches global `key-up` listeners.
    pub pressed: bool,
    /// Native key repeat.
    pub repeat: bool,
    /// Modifier state at this event, not end-of-frame state.
    pub modifiers: Modifiers,
    /// Whether an IME composition is active.
    pub composing: bool,
    /// Widget consumed this key for editing; do not leak to ancestor shortcuts.
    pub editing_consumed: bool,
}

/// An ordered pointer button event. Gesture IDs must not be reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointerEvent {
    /// Correlates down/up and native activation; caller-owned monotonically unique ID.
    pub gesture: u64,
    /// Screen position in logical points.
    pub position: Pos2,
    /// Native button (only primary produces `Click`/`ClickOutside`).
    pub button: PointerButton,
    /// Press or release.
    pub pressed: bool,
    /// Event-time modifiers.
    pub modifiers: Modifiers,
    /// Native widget owns command activation. Raw release still routes `Click` once.
    /// Save this owner on press and supply it unchanged on release, even outside.
    pub native_widget: Option<ElementKey>,
    /// A finger, not a mouse: a long press opens the context menu, and the
    /// press never starts a drag (it pans instead).
    pub touch: bool,
}

/// Native-widget facts, emitted once by the widget integration.
#[derive(Clone, Debug)]
pub struct WidgetEvent {
    /// Current widget content stamp, independent of authored IDs.
    pub source: ElementStamp,
    /// Authoritative widget outcome.
    pub kind: WidgetEventKind,
}

/// Widget results, not requests to mutate the widget's editing state.
#[derive(Clone, Debug)]
pub enum WidgetEventKind {
    /// `Some` acknowledges an already-routed pointer click, without emitting another.
    /// `None` routes keyboard/accessibility activation. Acknowledgements must precede
    /// `EventRouter::end_input_batch` and may occur after pointer departure.
    Activate { gesture: Option<u64> },
    /// New native value; the widget owns text/IME editing and commits.
    Change(EventValue),
    /// Synchronize native focus and whether this is a text-editing widget.
    Focus { focused: bool, editing: bool },
}

/// Network lifecycle only. Transport and exactly-once request settlement live elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestPhase {
    /// Before transport starts.
    Before,
    /// After any terminal result.
    After,
    /// Successful response.
    Success,
    /// Failed response/transport.
    Error,
    /// Explicit cancellation.
    Abort,
    /// Deadline exceeded.
    Timeout,
}

/// Single ordered input boundary. No evaluator or transport is embedded here.
#[derive(Clone, Debug)]
pub enum InputEvent {
    /// Pointer position changed; refreshes hover using geometry, not widget rectangles.
    PointerMoved(Pos2),
    /// Pointer down/up.
    Pointer(PointerEvent),
    /// Pointer left the window/surface (including touch-up's `PointerGone`).
    /// Clears hover, but preserves gestures awaiting release/acknowledgement.
    PointerDeparted,
    /// Platform cancellation, not a click or release outside.
    PointerCancelled,
    /// Full native key metadata. Key-up only reaches global `key-up` listeners.
    Key(KeyboardEvent),
    /// Authoritative native activation/change/focus.
    Widget(WidgetEvent),
    /// Global named subscription; payload is preserved structurally.
    Named { name: String, value: EventValue },
    /// Dispatch to source and descendants with matching HTTP triggers, like browser code.
    Request {
        source: ElementStamp,
        phase: RequestPhase,
        value: EventValue,
    },
    /// Losing window focus clears hover, capture, presses and native focus.
    WindowFocus(bool),
}

/// Explicit input/integration contract violations. No guessed fallbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventError {
    /// Call reconcile before routing against changed bindings/document membership.
    UnsynchronizedDocument,
    /// Geometry contains an identity not in this document.
    StaleGeometry,
    /// Source stamp is detached or replaced.
    StaleSource,
    /// Widget/target is absent from visible geometry.
    IneligibleTarget,
    /// Native owner is not on the actual pointer hit path.
    InvalidNativeOwner,
    /// Gesture reused, unmatched release, mismatched button/owner, or duplicate activation.
    InvalidGesture,
    /// Native activation was reported for a gesture owned by raw routing.
    DuplicateActivation,
    /// Pointer coordinates must be finite logical screen points.
    InvalidPosition,
    /// Empty logical key cannot be normalized faithfully.
    MissingLogicalKey,
    /// Sequence overflow rather than silently changing event order.
    SequenceExhausted,
}

impl std::fmt::Display for EventError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "event routing contract violation: {self:?}")
    }
}
impl std::error::Error for EventError {}

/// How often a held primary button repeats `MouseDown`, like vanilla-js's interval.
pub const MOUSE_DOWN_REPEAT_MS: u64 = 16;

/// Abandoned presses remembered until their release.
const MAX_ABANDONED_GESTURES: usize = 16;

/// How far, in points, a press on an `fx-drop` element must move to drag it.
///
/// Further than a toolkit's usual click distance (egui's is 6), so a drag never also activates a
/// native widget it started on.
pub const DRAG_THRESHOLD: f32 = 8.0;

/// How long a still touch takes to open a context menu.
///
/// As a long press does in browsers.
pub const LONG_PRESS_MS: u64 = 500;

/// How far, in points, a long press may wander.
const LONG_PRESS_SLOP: f32 = 10.0;

/// An `fx-drop` element being dragged, or that a press may start dragging.
#[derive(Clone, Debug)]
struct Drag {
    /// The element that moves.
    source: ElementKey,
    /// Its authored ID, the value its drop target's actions get.
    id: Option<String>,
    /// Where the pointer grabbed it, from its border box's top left.
    grab: Vec2,
    /// Whether the pointer has moved past [`DRAG_THRESHOLD`].
    active: bool,
}

/// What the host paints while an element is dragged: its border box follows
/// the pointer, and the element it would drop on is marked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DragPreview {
    /// The dragged element.
    pub source: ElementKey,
    /// Where its border box is drawn, under the pointer.
    pub rect: Rect,
    /// The `fx-drop` element a release would drop it on, if any.
    pub target: Option<ElementKey>,
}

#[derive(Clone, Debug)]
struct Mounted {
    stamp: ElementStamp,
    actions: Vec<Action>,
}

impl Mounted {
    /// Whether it repeats `MouseDown` while held.
    fn holds(&self) -> bool {
        self.actions
            .iter()
            .any(|action| action.trigger == ActionTrigger::MouseDown)
    }
}

#[derive(Clone, Debug)]
struct Gesture {
    pointer: PointerEvent,
    path: Vec<ElementKey>,
    outside: Vec<(ElementKey, usize, Action)>,
    released: bool,
    /// When `MouseDown` last fired while held, and where the pointer was.
    held: Option<(u64, Pos2)>,
    /// When the press was first seen held, for a touch's long press.
    since: Option<u64>,
    /// The `fx-drop` element this press drags, or may start dragging.
    drag: Option<Drag>,
    /// A response replaced the pressed element: held `MouseDown` repeats go
    /// on for its ancestors, but the release clicks nothing.
    clickless: bool,
}

/// UI-thread-owned persistent routing state. Never recreated per frame.
#[derive(Debug, Default)]
pub struct EventRouter {
    sequence: u64,
    mounted: BTreeMap<ElementKey, Mounted>,
    order: Vec<ElementKey>,
    hovered: Vec<ElementKey>,
    position: Option<Pos2>,
    focused: Option<ElementKey>,
    editing: bool,
    capture: Option<ElementKey>,
    gestures: BTreeMap<u64, Gesture>,
    /// Presses whose target a document or layout change removed mid-gesture.
    /// Their release is expected and routes no click.
    abandoned: BTreeSet<u64>,
    last_gesture: Option<u64>,
    sizes: BTreeMap<ElementKey, Vec2>,
    /// Document revision the mounted bindings were last reconciled with.
    reconciled: Option<u64>,
    /// Document revision and geometry identity `validate` last accepted.
    validated: Option<(u64, u64)>,
    /// Document revision and geometry identity `refresh_geometry` last ran for.
    refreshed: Option<(u64, u64)>,
    /// Presses that became a drag or a long press: a native widget they
    /// started on may still report a click, which activates nothing.
    suppressed: BTreeSet<u64>,
}

impl EventRouter {
    /// Construct empty persistent routing state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Focus owner; loss of window focus/removal clears it.
    #[allow(
        clippy::must_use_candidate,
        reason = "Option is already must_use; repository policy forbids redundant function attributes"
    )]
    pub const fn focused(&self) -> Option<ElementKey> {
        self.focused
    }

    /// Whether the current native focus owner edits text.
    #[must_use]
    pub const fn is_editing(&self) -> bool {
        self.editing
    }

    /// Current explicit pointer capture owner. Capture does not change click hit testing.
    #[allow(
        clippy::must_use_candidate,
        reason = "Option is already must_use; repository policy forbids redundant function attributes"
    )]
    pub const fn captured(&self) -> Option<ElementKey> {
        self.capture
    }

    /// Synchronize imperative host focus, validating native eligibility.
    ///
    /// # Errors
    /// * Rejects an unmounted, stale or invisible target.
    pub fn focus(
        &mut self,
        document: &Document,
        geometry: &GeometrySnapshot<ElementKey>,
        target: Option<ElementKey>,
        editing: bool,
    ) -> Result<(), EventError> {
        self.validate(document, geometry)?;
        if let Some(key) = target {
            self.eligible(geometry, key)?;
        }
        self.focused = target;
        self.editing = target.is_some() && editing;
        Ok(())
    }

    /// Set/release explicit pointer capture. Widgets retain authority over dragging.
    ///
    /// # Errors
    /// * Rejects an unmounted, stale or invisible target.
    pub fn capture(
        &mut self,
        document: &Document,
        geometry: &GeometrySnapshot<ElementKey>,
        target: Option<ElementKey>,
    ) -> Result<(), EventError> {
        self.validate(document, geometry)?;
        if let Some(key) = target {
            self.eligible(geometry, key)?;
        }
        self.capture = target;
        Ok(())
    }

    /// Reconcile actual bindings, not subtree generations. Unchanged actions do not
    /// remount when descendants change. Immediate executes once per new/rebound slot.
    /// Teardown Leave envelopes retain the previous activation's stamp.
    ///
    /// # Errors
    /// * Returns `SequenceExhausted` if operation ordering cannot be represented.
    #[allow(
        clippy::too_many_lines,
        reason = "One pass over old and new bindings; splitting it scatters the teardown rules"
    )]
    pub fn reconcile(&mut self, document: &Document) -> Result<Vec<UiEvent>, EventError> {
        self.tick()?;
        if self.reconciled == Some(document.revision()) {
            // Same tree: same bindings, so nothing mounts, unmounts or changes.
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let keys = document.keys();
        let mut next = BTreeMap::new();
        for &key in self.order.iter().rev() {
            let old = &self.mounted[&key];
            let current = document.get(key);
            for (index, action) in old.actions.iter().enumerate() {
                if action.trigger == ActionTrigger::Hover
                    && self.hovered.contains(&key)
                    && current.and_then(|node| node.actions.get(index)) != Some(action)
                {
                    out.push(self.envelope(
                        old.stamp,
                        index,
                        ActionTrigger::Hover,
                        EventPhase::Leave,
                        EventValue::Null,
                    ));
                }
            }
        }
        for &key in &keys {
            let Some(node) = document.get(key) else {
                continue;
            };
            let Some(stamp) = document.stamp(key) else {
                continue;
            };
            for (index, action) in node.actions.iter().enumerate() {
                let unchanged = self
                    .mounted
                    .get(&key)
                    .and_then(|old| old.actions.get(index))
                    == Some(action);
                if !unchanged && action.trigger == ActionTrigger::Immediate {
                    out.push(self.envelope(
                        stamp,
                        index,
                        action.trigger.clone(),
                        EventPhase::Fire,
                        EventValue::Null,
                    ));
                }
                if !unchanged
                    && action.trigger == ActionTrigger::Hover
                    && self.hovered.contains(&key)
                {
                    out.push(self.envelope(
                        stamp,
                        index,
                        ActionTrigger::Hover,
                        EventPhase::Enter,
                        EventValue::Null,
                    ));
                }
            }
            next.insert(
                key,
                Mounted {
                    stamp,
                    actions: node.actions.clone(),
                },
            );
        }
        self.hovered.retain(|key| next.contains_key(key));
        if self.focused.is_some_and(|key| !next.contains_key(&key)) {
            self.focused = None;
            self.editing = false;
        }
        if self.capture.is_some_and(|key| !next.contains_key(&key)) {
            self.capture = None;
        }
        Self::trim_replaced_presses(
            &mut self.gestures,
            |key| next.contains_key(&key),
            |key| next.get(&key).is_some_and(Mounted::holds),
        );
        self.drop_gestures(|gesture| {
            gesture.path.iter().all(|key| next.contains_key(key))
                && gesture
                    .pointer
                    .native_widget
                    .is_none_or(|key| next.contains_key(&key))
        });
        self.sizes.retain(|key, _| next.contains_key(key));
        // Once a binding changes during a gesture it cannot rejoin that gesture,
        // even if another reconciliation later restores identical authored actions.
        for gesture in self.gestures.values_mut() {
            gesture.outside.retain(|(key, index, action)| {
                next.get(key)
                    .and_then(|mounted| mounted.actions.get(*index))
                    == Some(action)
            });
        }
        self.mounted = next;
        self.order = keys;
        self.reconciled = Some(document.revision());
        self.validated = None;
        Ok(out)
    }

    /// Refresh hover and local client-size changes after layout/scroll. Initial size
    /// establishes a baseline; scrolling alone never emits Resize.
    ///
    /// # Errors
    /// * Rejects unsynchronized document membership/bindings or stale geometry.
    /// * Rejects exhausted operation ordering.
    pub fn refresh_geometry(
        &mut self,
        document: &Document,
        geometry: &GeometrySnapshot<ElementKey>,
    ) -> Result<Vec<UiEvent>, EventError> {
        self.validate(document, geometry)?;
        self.tick()?;
        let revisions = (document.revision(), geometry.identity());
        if self.refreshed == Some(revisions) {
            // Same tree and boxes: hover, eligibility and sizes are unchanged.
            return Ok(Vec::new());
        }
        self.refreshed = Some(revisions);
        let mut out = self.hover(geometry, self.position);
        if self
            .focused
            .is_some_and(|key| self.eligible(geometry, key).is_err())
        {
            self.focused = None;
            self.editing = false;
        }
        if self
            .capture
            .is_some_and(|key| self.eligible(geometry, key).is_err())
        {
            self.capture = None;
        }
        let mounted = &self.mounted;
        Self::trim_replaced_presses(
            &mut self.gestures,
            |key| geometry.node(key).is_some(),
            |key| mounted.get(&key).is_some_and(Mounted::holds),
        );
        self.drop_gestures(|gesture| {
            // visibility:hidden is inherited but explicitly visible descendants
            // remain targets. Ancestors need geometry, not their own visibility.
            let target = gesture
                .pointer
                .native_widget
                .or_else(|| gesture.path.first().copied());
            gesture.path.iter().all(|key| geometry.node(*key).is_some())
                && target.is_none_or(|key| geometry.node(key).is_some_and(|node| node.visible))
        });
        for &key in &self.order {
            let Some(node) = geometry.node(key) else {
                self.sizes.remove(&key);
                continue;
            };
            if !node.visible {
                self.sizes.remove(&key);
                continue;
            }
            let size = node.padding_box.size() / node.transform.scale;
            if self.sizes.insert(key, size).is_some_and(|old| old != size) {
                out.extend(self.at(
                    key,
                    &ActionTrigger::Resize,
                    EventPhase::Fire,
                    &EventValue::Null,
                ));
            }
        }
        Ok(out)
    }

    /// Route exactly one normalized input in native order. The returned vector is
    /// already in dispatch order. Feed native widget results once, not as raw clicks.
    ///
    /// `KeyDown` without element focus selects the first root with a handler, in
    /// document order; it never broadcasts to unrelated descendants. Focused keys
    /// use nearest-handler ancestry. Editing-consumed and composing keys are excluded.
    /// Every key press also broadcasts the global `key-down` event, and key releases
    /// `key-up`. Presses without Ctrl/Alt/Meta outside text entry broadcast `shortcut`.
    /// Composing keys reach no listener.
    ///
    /// # Errors
    /// * Rejects stale/unsynchronized sources and geometry.
    /// * Rejects invalid gesture ownership, duplicate activation and missing key names.
    /// * Rejects exhausted operation ordering.
    #[allow(
        clippy::too_many_lines,
        reason = "One dispatch over every input kind, in native order"
    )]
    pub fn route(
        &mut self,
        document: &Document,
        geometry: &GeometrySnapshot<ElementKey>,
        input: InputEvent,
    ) -> Result<Vec<UiEvent>, EventError> {
        self.validate(document, geometry)?;
        self.tick()?;
        match input {
            InputEvent::PointerMoved(position) => {
                if !position.is_finite() {
                    return Err(EventError::InvalidPosition);
                }
                self.position = Some(position);
                self.start_drags(position);
                Ok(self.hover(geometry, Some(position)))
            }
            InputEvent::Pointer(pointer) => self.pointer(document, geometry, pointer),
            InputEvent::PointerDeparted => {
                self.position = None;
                Ok(self.hover(geometry, None))
            }
            InputEvent::PointerCancelled => {
                self.gestures.clear();
                self.capture = None;
                self.position = None;
                Ok(self.hover(geometry, None))
            }
            InputEvent::WindowFocus(focused) => {
                if focused {
                    return Ok(Vec::new());
                }
                self.focused = None;
                self.editing = false;
                self.capture = None;
                self.gestures.clear();
                self.position = None;
                Ok(self.hover(geometry, None))
            }
            InputEvent::Key(key) => {
                if key.key.is_empty() {
                    return Err(EventError::MissingLogicalKey);
                }
                if key.composing {
                    return Ok(Vec::new());
                }
                if key.pressed && key.key == "Escape" && self.cancel_drags() {
                    // Escape cancels a drag, and goes no further, as in browsers.
                    return Ok(Vec::new());
                }
                let value = EventValue::String(key.key.clone());
                if !key.pressed {
                    let mut out = self.broadcast(&ActionTrigger::Event("key-up".into()), &value);
                    for event in &mut out {
                        event.keyboard = Some(key.clone());
                    }
                    return Ok(out);
                }
                let mut out = if key.editing_consumed {
                    Vec::new()
                } else {
                    let path = self.focused.map_or_else(
                        || document.root_keys(),
                        |target| Self::path(geometry, target),
                    );
                    self.nearest(geometry, &path, &ActionTrigger::KeyDown, &value)
                };
                // Global listeners see every key press, typing included, like
                // vanilla-js's document `keydown` listener.
                out.extend(self.broadcast(&ActionTrigger::Event("key-down".into()), &value));
                // Shortcuts are plain key presses outside text entry, so a
                // single-key shortcut such as Space never fires mid-sentence.
                let modified = key.modifiers.ctrl || key.modifiers.alt || key.modifiers.mac_cmd;
                if !modified && !self.typing(document) {
                    out.extend(self.broadcast(&ActionTrigger::Event("shortcut".into()), &value));
                }
                for event in &mut out {
                    event.keyboard = Some(key.clone());
                }
                Ok(out)
            }
            InputEvent::Widget(widget) => self.widget(document, geometry, widget),
            InputEvent::Named { name, value } => {
                Ok(self.broadcast(&ActionTrigger::Event(name), &value))
            }
            InputEvent::Request {
                source,
                phase,
                value,
            } => {
                if !document.is_current(source) {
                    return Err(EventError::StaleSource);
                }
                let trigger = match phase {
                    RequestPhase::Before => ActionTrigger::HttpBeforeRequest,
                    RequestPhase::After => ActionTrigger::HttpAfterRequest,
                    RequestPhase::Success => ActionTrigger::HttpRequestSuccess,
                    RequestPhase::Error => ActionTrigger::HttpRequestError,
                    RequestPhase::Abort => ActionTrigger::HttpRequestAbort,
                    RequestPhase::Timeout => ActionTrigger::HttpRequestTimeout,
                };
                let mut out = Vec::new();
                for &key in &self.order {
                    let mut ancestor = Some(key);
                    while let Some(parent) = ancestor {
                        if parent == source.key {
                            out.extend(self.at(key, &trigger, EventPhase::Fire, &value));
                            break;
                        }
                        ancestor = document.parent(parent);
                    }
                }
                Ok(out)
            }
        }
    }

    /// Whether the focused control takes typed text, matching vanilla-js's
    /// `isTyping`: text fields, text areas and selects, but not checkboxes.
    fn typing(&self, document: &Document) -> bool {
        use hyperchad_transformer::{Element, Input};
        self.focused
            .and_then(|key| document.get(key))
            .is_some_and(|node| match &node.element {
                Element::Textarea { .. } | Element::Select { .. } => true,
                Element::Input { input, .. } => !matches!(input, Input::Checkbox { .. }),
                _ => false,
            })
    }

    fn widget(
        &mut self,
        document: &Document,
        geometry: &GeometrySnapshot<ElementKey>,
        widget: WidgetEvent,
    ) -> Result<Vec<UiEvent>, EventError> {
        if !document.is_current(widget.source) {
            return Err(EventError::StaleSource);
        }
        self.eligible(geometry, widget.source.key)?;
        match widget.kind {
            WidgetEventKind::Focus { focused, editing } => {
                if focused {
                    self.focused = Some(widget.source.key);
                    self.editing = editing;
                } else if self.focused == Some(widget.source.key) {
                    self.focused = None;
                    self.editing = false;
                }
                Ok(Vec::new())
            }
            WidgetEventKind::Change(value) => Ok(self.nearest(
                geometry,
                &Self::path(geometry, widget.source.key),
                &ActionTrigger::Change,
                &value,
            )),
            WidgetEventKind::Activate { gesture: None } => Ok(self.nearest(
                geometry,
                &Self::path(geometry, widget.source.key),
                &ActionTrigger::Click,
                &EventValue::Null,
            )),
            WidgetEventKind::Activate { gesture: Some(id) } if self.suppressed.remove(&id) => {
                // A drag or long press, not a click.
                Ok(Vec::new())
            }
            WidgetEventKind::Activate { gesture: Some(id) } => {
                let gesture = self.gestures.get(&id).ok_or(EventError::InvalidGesture)?;
                if gesture.pointer.native_widget.is_none() {
                    return Err(EventError::DuplicateActivation);
                }
                if !gesture.released
                    || gesture.pointer.native_widget != Some(widget.source.key)
                    || !gesture.path.contains(&widget.source.key)
                {
                    return Err(EventError::InvalidGesture);
                }
                let _acknowledged = self
                    .gestures
                    .remove(&id)
                    .ok_or(EventError::InvalidGesture)?;
                // The release already emitted Click and ClickOutside. Widget command
                // activation is a separate fact, not a second model click.
                Ok(Vec::new())
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "One ordered press/release state machine; splitting it scatters the gesture rules"
    )]
    fn pointer(
        &mut self,
        document: &Document,
        geometry: &GeometrySnapshot<ElementKey>,
        pointer: PointerEvent,
    ) -> Result<Vec<UiEvent>, EventError> {
        if !pointer.position.is_finite() {
            return Err(EventError::InvalidPosition);
        }
        let path = geometry
            .hit_test(pointer.position, |_| true)
            .map_or_else(Vec::new, |key| Self::path(geometry, key));
        if pointer.pressed
            && pointer
                .native_widget
                .is_some_and(|key| !path.contains(&key))
        {
            return Err(EventError::InvalidNativeOwner);
        }
        if pointer.pressed {
            if self
                .last_gesture
                .is_some_and(|last| pointer.gesture <= last)
            {
                return Err(EventError::InvalidGesture);
            }
            let outside = self.outside_snapshot(geometry);
            // Only a mouse drags: a finger pans the page.
            let drag = (pointer.button == PointerButton::Primary && !pointer.touch)
                .then(|| self.with_trigger(geometry, &path, &ActionTrigger::Drop))
                .flatten()
                .and_then(|source| {
                    Some(Drag {
                        source,
                        id: document.get(source)?.str_id.clone(),
                        grab: pointer.position - geometry.node(source)?.border_box.min,
                        active: false,
                    })
                });
            self.gestures.insert(
                pointer.gesture,
                Gesture {
                    pointer,
                    path: path.clone(),
                    outside,
                    released: false,
                    held: None,
                    since: None,
                    drag,
                    clickless: false,
                },
            );
            self.last_gesture = Some(pointer.gesture);
            self.position = Some(pointer.position);
            let mut out = self.hover(geometry, Some(pointer.position));
            out.extend(self.nearest(
                geometry,
                &path,
                &ActionTrigger::MouseDown,
                &EventValue::Null,
            ));
            if pointer.button == PointerButton::Secondary {
                // A right press opens the context menu, like the browser's
                // `contextmenu`, which follows `mousedown`.
                out.extend(self.nearest(
                    geometry,
                    &path,
                    &ActionTrigger::ContextMenu,
                    &EventValue::Null,
                ));
            }
            for event in &mut out {
                event.pointer = Some(pointer);
            }
            return Ok(out);
        }
        if self.abandoned.remove(&pointer.gesture) {
            // The pressed element was replaced (say, by a route response): no click.
            self.capture = None;
            self.position = Some(pointer.position);
            return Ok(self.hover(geometry, Some(pointer.position)));
        }
        if self
            .gestures
            .get(&pointer.gesture)
            .is_some_and(|gesture| gesture.clickless && gesture.pointer.button == pointer.button)
        {
            // The pressed element was replaced while held: no click.
            self.gestures.remove(&pointer.gesture);
            self.capture = None;
            self.position = Some(pointer.position);
            return Ok(self.hover(geometry, Some(pointer.position)));
        }
        let gesture = self
            .gestures
            .get(&pointer.gesture)
            .ok_or(EventError::InvalidGesture)?;
        if gesture.released
            || gesture.pointer.button != pointer.button
            || gesture.pointer.native_widget != pointer.native_widget
        {
            return Err(EventError::InvalidGesture);
        }
        let mut gesture = self
            .gestures
            .remove(&pointer.gesture)
            .ok_or(EventError::InvalidGesture)?;
        self.capture = None;
        self.position = Some(pointer.position);
        let mut out = self.hover(geometry, Some(pointer.position));
        if let Some(drag) = gesture.drag.as_ref().filter(|drag| drag.active) {
            // A drag ends in a drop, never a click: the `fx-drop` element under
            // the pointer, unless it is the dragged one, gets its ID.
            let target = self.with_trigger(geometry, &path, &ActionTrigger::Drop);
            if let (Some(target), Some(id)) = (target, drag.id.as_ref())
                && target != drag.source
                && !id.is_empty()
            {
                let mut drops = self.at(
                    target,
                    &ActionTrigger::Drop,
                    EventPhase::Fire,
                    &EventValue::String(id.clone()),
                );
                for event in &mut drops {
                    event.pointer = Some(pointer);
                }
                out.extend(drops);
            }
            return Ok(out);
        }
        // Browser click uses the nearest common ancestor of press/release targets.
        // Crossing into the viewport background from an element has no such target.
        // Native widgets are authoritative activation targets, never decorative
        // descendants. Outside the owner, retain browser common-ancestor targeting.
        let click_path = pointer
            .native_widget
            .filter(|owner| path.contains(owner))
            .map(|owner| Self::path(geometry, owner))
            .or_else(|| {
                gesture
                    .path
                    .iter()
                    .position(|key| path.contains(key))
                    .map(|index| gesture.path[index..].to_vec())
            });
        let background = gesture.path.is_empty() && path.is_empty();
        if pointer.button != PointerButton::Primary || (click_path.is_none() && !background) {
            return Ok(out);
        }
        gesture.path = click_path.unwrap_or_default();
        gesture.pointer = pointer;
        gesture.released = true;
        out.extend(self.nearest(
            geometry,
            &gesture.path,
            &ActionTrigger::Click,
            &EventValue::Null,
        ));
        out.extend(self.outside(&gesture, geometry));
        if pointer.native_widget.is_some() {
            // Retain only for an optional native command acknowledgement.
            self.gestures.insert(pointer.gesture, gesture);
        }
        for event in &mut out {
            event.pointer = Some(pointer);
        }
        Ok(out)
    }

    /// Repeat `MouseDown` while the primary button stays down, with the live pointer
    /// position, every [`MOUSE_DOWN_REPEAT_MS`] or whenever the pointer moves, so
    /// dragging a seek bar or volume slider follows the pointer, as vanilla-js's
    /// held-button interval does. Call once per frame after routing that frame's
    /// inputs, with monotonic host time. Returns the repeated events and when the
    /// next repeat is due, for the host to wake then.
    ///
    /// # Errors
    /// * Rejects unsynchronized document membership/bindings or stale geometry.
    /// * Rejects exhausted operation ordering.
    pub fn held_mouse_down(
        &mut self,
        document: &Document,
        geometry: &GeometrySnapshot<ElementKey>,
        now_ms: u64,
    ) -> Result<(Vec<UiEvent>, Option<u64>), EventError> {
        self.validate(document, geometry)?;
        let position = self.position;
        let mut repeats = Vec::new();
        let mut long_presses = Vec::new();
        let mut next = None::<u64>;
        for gesture in self.gestures.values_mut() {
            if gesture.released
                || gesture.pointer.button != PointerButton::Primary
                || gesture.drag.as_ref().is_some_and(|drag| drag.active)
            {
                continue;
            }
            let current = position.unwrap_or(gesture.pointer.position);
            if gesture.pointer.touch {
                let since = *gesture.since.get_or_insert(now_ms);
                let due = since.saturating_add(LONG_PRESS_MS);
                if current.distance(gesture.pointer.position) > LONG_PRESS_SLOP {
                    // It moved: a pan, not a long press.
                    gesture.pointer.touch = false;
                } else if now_ms >= due {
                    long_presses.push((
                        gesture.pointer.gesture,
                        gesture.path.clone(),
                        PointerEvent {
                            position: current,
                            ..gesture.pointer
                        },
                    ));
                } else {
                    next = Some(next.map_or(due, |next| next.min(due)));
                }
            }
            match gesture.held {
                // The press itself fired this frame; repeats start from here.
                None => gesture.held = Some((now_ms, current)),
                Some((last, at))
                    if at != current || now_ms >= last.saturating_add(MOUSE_DOWN_REPEAT_MS) =>
                {
                    gesture.held = Some((now_ms, current));
                    repeats.push((
                        gesture.path.clone(),
                        PointerEvent {
                            position: current,
                            ..gesture.pointer
                        },
                    ));
                }
                Some(_) => {}
            }
            if let Some((last, _)) = gesture.held {
                let due = last.saturating_add(MOUSE_DOWN_REPEAT_MS);
                next = Some(next.map_or(due, |next| next.min(due)));
            }
        }
        if repeats.is_empty() && long_presses.is_empty() {
            return Ok((Vec::new(), next));
        }
        self.tick()?;
        let mut out = Vec::new();
        for (id, path, pointer) in long_presses {
            // The long press is the context menu; its release clicks nothing.
            self.abandon_press(id);
            self.suppressed.insert(id);
            let mut events = self.nearest(
                geometry,
                &path,
                &ActionTrigger::ContextMenu,
                &EventValue::Null,
            );
            for event in &mut events {
                event.pointer = Some(pointer);
            }
            out.extend(events);
        }
        for (path, pointer) in repeats {
            let mut events = self.nearest(
                geometry,
                &path,
                &ActionTrigger::MouseDown,
                &EventValue::Null,
            );
            for event in &mut events {
                event.pointer = Some(pointer);
            }
            out.extend(events);
        }
        Ok((out, next))
    }

    /// Keeps a held press going when a response replaced the element it
    /// pressed but not the ancestor holding its `MouseDown` binding (`holds`),
    /// as a browser's held `mousedown` interval runs on for the element that
    /// registered it: dragging a slider whose value bar re-renders. The press
    /// continues from the ancestors that `exist`; its release clicks nothing.
    fn trim_replaced_presses(
        gestures: &mut BTreeMap<u64, Gesture>,
        exists: impl Fn(ElementKey) -> bool,
        holds: impl Fn(ElementKey) -> bool,
    ) {
        for gesture in gestures.values_mut() {
            if gesture.released
                || gesture.pointer.button != PointerButton::Primary
                || gesture.path.iter().all(|key| exists(*key))
                || gesture
                    .pointer
                    .native_widget
                    .is_some_and(|key| !exists(key))
            {
                continue;
            }
            let Some(last_missing) = gesture.path.iter().rposition(|key| !exists(*key)) else {
                continue;
            };
            let surviving = &gesture.path[last_missing + 1..];
            if surviving.iter().any(|key| holds(*key)) {
                gesture.path = surviving.to_vec();
                gesture.clickless = true;
                gesture.drag = None;
            }
        }
    }

    /// Drop gestures whose targets no longer exist. An unreleased press is
    /// remembered so its release, still to come, is not a contract violation.
    fn drop_gestures(&mut self, mut keep: impl FnMut(&Gesture) -> bool) {
        let abandoned = &mut self.abandoned;
        self.gestures.retain(|id, gesture| {
            let kept = keep(gesture);
            if !kept && !gesture.released {
                abandoned.insert(*id);
            }
            kept
        });
        // A release can only be lost with the window's focus; never grow unbounded.
        while abandoned.len() > MAX_ABANDONED_GESTURES {
            abandoned.pop_first();
        }
    }

    /// Cancels the click of an unreleased press, as a browser does when a
    /// touch press turns into a pan: its release still arrives but clicks
    /// nothing, and held `MouseDown` repeats stop.
    pub fn abandon_press(&mut self, gesture: u64) {
        if self
            .gestures
            .get(&gesture)
            .is_some_and(|pressed| !pressed.released)
        {
            self.drop_gestures(|pressed| pressed.pointer.gesture != gesture);
            self.capture = None;
        }
    }

    /// Discard completed native gestures after all widget facts for an input batch.
    /// Unreleased presses survive frames. Call after processing native activation.
    pub fn end_input_batch(&mut self) {
        self.gestures.retain(|_, gesture| !gesture.released);
        // Released drags and long presses had their chance to be acknowledged.
        let (gestures, abandoned) = (&self.gestures, &self.abandoned);
        self.suppressed
            .retain(|id| gestures.contains_key(id) || abandoned.contains(id));
    }

    /// The nearest visible element on `path` with a `trigger` binding: what
    /// a press drags, or where a drag drops.
    fn with_trigger(
        &self,
        geometry: &GeometrySnapshot<ElementKey>,
        path: &[ElementKey],
        trigger: &ActionTrigger,
    ) -> Option<ElementKey> {
        path.iter().copied().find(|key| {
            geometry.node(*key).is_some_and(|node| node.visible)
                && self.mounted.get(key).is_some_and(|mounted| {
                    mounted
                        .actions
                        .iter()
                        .any(|action| &action.trigger == trigger)
                })
        })
    }

    /// Turns presses on `fx-drop` elements into drags once the pointer has
    /// moved [`DRAG_THRESHOLD`] from where they were pressed. A drag cancels
    /// the press's click and its held `MouseDown` repeats.
    fn start_drags(&mut self, position: Pos2) {
        for (id, gesture) in &mut self.gestures {
            if let Some(drag) = gesture.drag.as_mut()
                && !drag.active
                && !gesture.released
                && position.distance(gesture.pointer.position) > DRAG_THRESHOLD
            {
                drag.active = true;
                self.suppressed.insert(*id);
            }
        }
    }

    /// Cancels every drag in progress, returning whether there was one. Their
    /// release drops nothing and clicks nothing.
    fn cancel_drags(&mut self) -> bool {
        let dragging = |gesture: &Gesture| gesture.drag.as_ref().is_some_and(|drag| drag.active);
        if !self.gestures.values().any(dragging) {
            return false;
        }
        self.drop_gestures(|gesture| !dragging(gesture));
        self.capture = None;
        true
    }

    /// What to paint for the drag in progress, if any: the dragged element's
    /// border box under the pointer, and the element it would drop on.
    #[must_use]
    pub fn drag_preview(&self, geometry: &GeometrySnapshot<ElementKey>) -> Option<DragPreview> {
        let position = self.position?;
        let drag = self
            .gestures
            .values()
            .filter(|gesture| !gesture.released)
            .find_map(|gesture| gesture.drag.as_ref().filter(|drag| drag.active))?;
        let source = geometry.node(drag.source)?;
        let path = geometry
            .hit_test(position, |_| true)
            .map_or_else(Vec::new, |key| Self::path(geometry, key));
        Some(DragPreview {
            source: drag.source,
            rect: Rect::from_min_size(position - drag.grab, source.border_box.size()),
            target: self
                .with_trigger(geometry, &path, &ActionTrigger::Drop)
                .filter(|target| *target != drag.source),
        })
    }

    fn outside_snapshot(
        &self,
        geometry: &GeometrySnapshot<ElementKey>,
    ) -> Vec<(ElementKey, usize, Action)> {
        let mut outside = Vec::new();
        for key in &self.order {
            if geometry.node(*key).is_some_and(|node| node.visible) {
                for (index, action) in self.mounted[key].actions.iter().enumerate() {
                    if action.trigger == ActionTrigger::ClickOutside {
                        outside.push((*key, index, action.clone()));
                    }
                }
            }
        }
        outside
    }

    fn outside(&self, gesture: &Gesture, geometry: &GeometrySnapshot<ElementKey>) -> Vec<UiEvent> {
        gesture
            .outside
            .iter()
            .filter_map(|(key, index, binding)| {
                let current = self.mounted.get(key)?;
                // Unrelated subtree generations do not invalidate a binding. A new
                // binding or a listener hidden at press cannot consume its opener.
                (!gesture.path.contains(key)
                    && geometry.node(*key).is_some_and(|node| node.visible)
                    && current.actions.get(*index) == Some(binding))
                .then(|| {
                    self.envelope(
                        current.stamp,
                        *index,
                        ActionTrigger::ClickOutside,
                        EventPhase::Fire,
                        EventValue::Null,
                    )
                })
            })
            .collect()
    }

    fn hover(
        &mut self,
        geometry: &GeometrySnapshot<ElementKey>,
        position: Option<Pos2>,
    ) -> Vec<UiEvent> {
        let mut next = position
            .and_then(|point| geometry.hit_test(point, |_| true))
            .map_or_else(Vec::new, |key| Self::path(geometry, key));
        next.retain(|key| geometry.node(*key).is_some_and(|node| node.visible));
        let mut out = Vec::new();
        for &key in &self.hovered {
            if !next.contains(&key) {
                out.extend(self.at(
                    key,
                    &ActionTrigger::Hover,
                    EventPhase::Leave,
                    &EventValue::Null,
                ));
            }
        }
        for &key in next.iter().rev() {
            if !self.hovered.contains(&key) {
                out.extend(self.at(
                    key,
                    &ActionTrigger::Hover,
                    EventPhase::Enter,
                    &EventValue::Null,
                ));
            }
        }
        self.hovered = next;
        out
    }

    fn path(geometry: &GeometrySnapshot<ElementKey>, target: ElementKey) -> Vec<ElementKey> {
        let mut path = Vec::new();
        let mut current = Some(target);
        // Geometry is constructed as a tree. The guard also avoids hangs if its
        // representation is extended later with malformed foreign parent links.
        while let Some(key) = current {
            if path.contains(&key) {
                break;
            }
            path.push(key);
            current = geometry.node(key).and_then(|node| node.parent);
        }
        path
    }

    fn nearest(
        &self,
        geometry: &GeometrySnapshot<ElementKey>,
        path: &[ElementKey],
        trigger: &ActionTrigger,
        value: &EventValue,
    ) -> Vec<UiEvent> {
        for &key in path {
            if !geometry.node(key).is_some_and(|node| node.visible) {
                continue;
            }
            let events = self.at(key, trigger, EventPhase::Fire, value);
            if !events.is_empty() {
                return events;
            }
        }
        Vec::new()
    }

    fn broadcast(&self, trigger: &ActionTrigger, value: &EventValue) -> Vec<UiEvent> {
        self.order
            .iter()
            .flat_map(|&key| self.at(key, trigger, EventPhase::Fire, value))
            .collect()
    }

    fn at(
        &self,
        key: ElementKey,
        trigger: &ActionTrigger,
        phase: EventPhase,
        value: &EventValue,
    ) -> Vec<UiEvent> {
        self.mounted.get(&key).map_or_else(Vec::new, |mounted| {
            mounted
                .actions
                .iter()
                .enumerate()
                .filter(|(_, action)| &action.trigger == trigger)
                .map(|(index, _)| {
                    self.envelope(mounted.stamp, index, trigger.clone(), phase, value.clone())
                })
                .collect()
        })
    }

    const fn envelope(
        &self,
        source: ElementStamp,
        action_index: usize,
        trigger: ActionTrigger,
        phase: EventPhase,
        value: EventValue,
    ) -> UiEvent {
        UiEvent {
            sequence: self.sequence,
            source,
            action_index,
            trigger,
            phase,
            value,
            keyboard: None,
            pointer: None,
        }
    }

    fn eligible(
        &self,
        geometry: &GeometrySnapshot<ElementKey>,
        key: ElementKey,
    ) -> Result<(), EventError> {
        if !self.mounted.contains_key(&key) {
            return Err(EventError::StaleSource);
        }
        if !geometry.node(key).is_some_and(|node| node.visible) {
            return Err(EventError::IneligibleTarget);
        }
        Ok(())
    }

    /// Checks the mounted bindings and `geometry` against `document`. The
    /// result is cached per document revision and geometry identity, since every input
    /// routed in a frame validates the same pair.
    fn validate(
        &mut self,
        document: &Document,
        geometry: &GeometrySnapshot<ElementKey>,
    ) -> Result<(), EventError> {
        let revisions = (document.revision(), geometry.identity());
        if self.validated == Some(revisions) {
            return Ok(());
        }
        // Reconciling with this very revision synchronized the bindings.
        let synchronized = self.reconciled == Some(document.revision())
            || (document.keys() == self.order
                && self.order.iter().all(|key| {
                    let old = &self.mounted[key];
                    document.stamp(*key) == Some(old.stamp)
                        && document
                            .get(*key)
                            .is_some_and(|node| node.actions == old.actions)
                }));
        if !synchronized {
            return Err(EventError::UnsynchronizedDocument);
        }
        if geometry
            .paint_order()
            .any(|node| document.get(node.key).is_none())
        {
            return Err(EventError::StaleGeometry);
        }
        self.validated = Some(revisions);
        Ok(())
    }

    fn tick(&mut self) -> Result<(), EventError> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(EventError::SequenceExhausted)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::ViewOrigin;
    use crate::geometry::GeometryViewport;
    use emath::{Rect, pos2, vec2};
    use hyperchad_actions::ActionType;
    use hyperchad_renderer::View;
    use hyperchad_transformer::{
        Container,
        models::{LayoutOverflow, Selector, SwapStrategy},
    };

    fn node(
        name: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        triggers: Vec<ActionTrigger>,
        children: Vec<Container>,
    ) -> Container {
        Container {
            // Every node deliberately has the same zero authored numeric ID.
            id: 0,
            str_id: Some(name.into()),
            calculated_x: Some(x),
            calculated_y: Some(y),
            calculated_width: Some(width),
            calculated_height: Some(height),
            actions: triggers
                .into_iter()
                .map(|trigger| Action {
                    trigger,
                    effect: ActionType::NoOp.into(),
                })
                .collect(),
            children,
            ..Container::default()
        }
    }

    fn document(root: Container) -> Document {
        let mut document = Document::new();
        document
            .apply_view(
                View {
                    primary: Some(root),
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        document
    }

    fn key(document: &Document, name: &str) -> ElementKey {
        document.select(&Selector::Id(name.into()), None)[0]
    }

    fn geometry(
        document: &Document,
        scroll: &BTreeMap<ElementKey, Vec2>,
    ) -> GeometrySnapshot<ElementKey> {
        geometry_roots(document, document.roots(), scroll)
    }

    fn geometry_roots(
        document: &Document,
        roots: &[Container],
        scroll: &BTreeMap<ElementKey, Vec2>,
    ) -> GeometrySnapshot<ElementKey> {
        GeometrySnapshot::build_roots(
            roots,
            GeometryViewport {
                rect: Rect::from_min_size(Pos2::ZERO, vec2(300.0, 300.0)),
                zoom: 1.0,
            },
            1,
            scroll,
            |path, _| {
                let mut key = document.root_keys()[path[0]];
                for &index in &path[1..] {
                    key = document.children(key)[index];
                }
                Some(key)
            },
        )
        .unwrap()
    }

    fn pointer(
        gesture: u64,
        pressed: bool,
        x: f32,
        y: f32,
        native_widget: Option<ElementKey>,
    ) -> InputEvent {
        InputEvent::Pointer(PointerEvent {
            gesture,
            position: pos2(x, y),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::default(),
            native_widget,
            touch: false,
        })
    }

    fn setup(document: &Document) -> (EventRouter, GeometrySnapshot<ElementKey>) {
        let geometry = geometry(document, &BTreeMap::new());
        let mut router = EventRouter::new();
        router.reconcile(document).unwrap();
        router.refresh_geometry(document, &geometry).unwrap();
        (router, geometry)
    }

    #[test]
    fn nested_delegation_is_nearest_and_nonlistener_occludes() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            200.0,
            200.0,
            vec![ActionTrigger::Click],
            vec![
                node(
                    "back",
                    0.0,
                    0.0,
                    80.0,
                    80.0,
                    vec![ActionTrigger::Click],
                    vec![],
                ),
                node("front", 0.0, 0.0, 40.0, 40.0, vec![], vec![]),
            ],
        ));
        let (mut router, geometry) = setup(&document);
        router
            .route(&document, &geometry, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        let events = router
            .route(&document, &geometry, pointer(1, false, 10.0, 10.0, None))
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source.key, key(&document, "root"));
        router
            .route(&document, &geometry, pointer(2, true, 60.0, 60.0, None))
            .unwrap();
        let events = router
            .route(&document, &geometry, pointer(2, false, 60.0, 60.0, None))
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source.key, key(&document, "back"));
    }

    #[test]
    fn abandoned_touch_press_releases_without_a_click() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![ActionTrigger::Click],
            vec![],
        ));
        let (mut router, geometry) = setup(&document);
        router
            .route(&document, &geometry, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        // The press turned into a pan.
        router.abandon_press(1);
        router.abandon_press(1);
        let events = router
            .route(&document, &geometry, pointer(1, false, 10.0, 40.0, None))
            .unwrap();
        assert!(events.is_empty());
        // The next tap clicks again.
        router
            .route(&document, &geometry, pointer(2, true, 10.0, 10.0, None))
            .unwrap();
        let events = router
            .route(&document, &geometry, pointer(2, false, 10.0, 10.0, None))
            .unwrap();
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn release_outside_does_not_activate_pressed_element() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![ActionTrigger::Click],
            vec![],
        ));
        let (mut router, geometry) = setup(&document);
        let root = key(&document, "root");
        router
            .route(&document, &geometry, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        router.capture(&document, &geometry, Some(root)).unwrap();
        let events = router
            .route(&document, &geometry, pointer(1, false, 250.0, 250.0, None))
            .unwrap();
        assert!(events.is_empty());
        assert_eq!(router.captured(), None);
    }

    #[test]
    fn native_activation_is_authoritative_and_single_use() {
        let document = document(node(
            "widget",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![
                ActionTrigger::Click,
                ActionTrigger::MouseDown,
                ActionTrigger::Change,
            ],
            vec![],
        ));
        let (mut router, geometry) = setup(&document);
        let widget = key(&document, "widget");
        let down = router
            .route(
                &document,
                &geometry,
                pointer(1, true, 10.0, 10.0, Some(widget)),
            )
            .unwrap();
        assert_eq!(down.len(), 1);
        assert_eq!(down[0].trigger, ActionTrigger::MouseDown);
        let released = router
            .route(
                &document,
                &geometry,
                pointer(1, false, 10.0, 10.0, Some(widget)),
            )
            .unwrap();
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].trigger, ActionTrigger::Click);
        // Touch-up commonly sends PointerGone before the native activation fact.
        router
            .route(&document, &geometry, InputEvent::PointerDeparted)
            .unwrap();
        let activation = InputEvent::Widget(WidgetEvent {
            source: document.stamp(widget).unwrap(),
            kind: WidgetEventKind::Activate { gesture: Some(1) },
        });
        let events = router
            .route(&document, &geometry, activation.clone())
            .unwrap();
        assert!(events.is_empty());
        assert_eq!(
            router.route(&document, &geometry, activation).unwrap_err(),
            EventError::InvalidGesture
        );
        let events = router
            .route(
                &document,
                &geometry,
                InputEvent::Widget(WidgetEvent {
                    source: document.stamp(widget).unwrap(),
                    kind: WidgetEventKind::Change(EventValue::String("é".into())),
                }),
            )
            .unwrap();
        assert_eq!(events[0].value, EventValue::String("é".into()));
    }

    #[test]
    fn hover_enters_ancestors_first_and_leaves_children_first_once() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![ActionTrigger::Hover],
            vec![node(
                "child",
                0.0,
                0.0,
                30.0,
                30.0,
                vec![ActionTrigger::Hover],
                vec![],
            )],
        ));
        let (mut router, geometry) = setup(&document);
        let events = router
            .route(
                &document,
                &geometry,
                InputEvent::PointerMoved(pos2(10.0, 10.0)),
            )
            .unwrap();
        assert_eq!(
            events.iter().map(|e| e.source.key).collect::<Vec<_>>(),
            vec![key(&document, "root"), key(&document, "child")]
        );
        assert!(events.iter().all(|e| e.phase == EventPhase::Enter));
        assert!(
            router
                .refresh_geometry(&document, &geometry)
                .unwrap()
                .is_empty()
        );
        let events = router
            .route(&document, &geometry, InputEvent::WindowFocus(false))
            .unwrap();
        assert_eq!(
            events.iter().map(|e| e.source.key).collect::<Vec<_>>(),
            vec![key(&document, "child"), key(&document, "root")]
        );
        assert!(events.iter().all(|e| e.phase == EventPhase::Leave));
    }

    #[test]
    fn clip_and_nested_scroll_use_projected_geometry() {
        let mut scroller = node(
            "scroll",
            0.0,
            0.0,
            50.0,
            50.0,
            vec![],
            vec![node(
                "child",
                0.0,
                70.0,
                30.0,
                30.0,
                vec![ActionTrigger::Hover],
                vec![],
            )],
        );
        scroller.overflow_y = LayoutOverflow::Scroll;
        let document = document(node("root", 0.0, 0.0, 200.0, 200.0, vec![], vec![scroller]));
        let (mut router, initial) = setup(&document);
        assert!(
            router
                .route(
                    &document,
                    &initial,
                    InputEvent::PointerMoved(pos2(10.0, 40.0))
                )
                .unwrap()
                .is_empty()
        );
        // Child starts outside the ancestor clip. Scrolling projects it under the pointer.
        let projected = geometry(
            &document,
            &BTreeMap::from([(key(&document, "scroll"), vec2(0.0, 50.0))]),
        );
        let events = router.refresh_geometry(&document, &projected).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source.key, key(&document, "child"));
        assert_eq!(events[0].phase, EventPhase::Enter);
        assert!(
            router
                .route(
                    &document,
                    &projected,
                    InputEvent::PointerMoved(pos2(10.0, 80.0))
                )
                .unwrap()
                .iter()
                .all(|e| e.phase == EventPhase::Leave)
        );
    }

    #[test]
    fn new_popup_does_not_consume_opener_gesture() {
        let mut document = document(node(
            "opener",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![ActionTrigger::Click],
            vec![],
        ));
        let (mut router, initial) = setup(&document);
        let opener = key(&document, "opener");
        router
            .route(&document, &initial, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        // MouseDown can mount a popup before release; it is not in the down snapshot.
        document
            .apply_view(
                View {
                    primary: Some(Container {
                        children: vec![node(
                            "popup",
                            150.0,
                            0.0,
                            50.0,
                            50.0,
                            vec![ActionTrigger::ClickOutside],
                            vec![],
                        )],
                        ..Container::default()
                    }),
                    ..View::default()
                },
                ViewOrigin::Element {
                    source: opener,
                    target: Selector::SelfTarget,
                    strategy: SwapStrategy::BeforeEnd,
                },
            )
            .unwrap();
        router.reconcile(&document).unwrap();
        let geometry = geometry(&document, &BTreeMap::new());
        let events = router
            .route(&document, &geometry, pointer(1, false, 10.0, 10.0, None))
            .unwrap();
        assert!(
            events
                .iter()
                .all(|e| e.trigger != ActionTrigger::ClickOutside)
        );
        router
            .route(&document, &geometry, pointer(2, true, 10.0, 10.0, None))
            .unwrap();
        let events = router
            .route(&document, &geometry, pointer(2, false, 10.0, 10.0, None))
            .unwrap();
        assert!(
            events
                .iter()
                .any(|e| e.trigger == ActionTrigger::ClickOutside)
        );
    }

    #[test]
    fn removal_and_window_blur_clear_focus_capture_and_presses() {
        let mut document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![],
            vec![node("child", 0.0, 0.0, 30.0, 30.0, vec![], vec![])],
        ));
        let (mut router, geometry) = setup(&document);
        let child = key(&document, "child");
        router
            .focus(&document, &geometry, Some(child), true)
            .unwrap();
        router.capture(&document, &geometry, Some(child)).unwrap();
        router
            .route(
                &document,
                &geometry,
                pointer(1, true, 10.0, 10.0, Some(child)),
            )
            .unwrap();
        document
            .apply_view(
                View {
                    delete_selectors: vec![Selector::Id("child".into())],
                    ..View::default()
                },
                ViewOrigin::Element {
                    source: child,
                    target: Selector::SelfTarget,
                    strategy: SwapStrategy::None,
                },
            )
            .unwrap();
        router.reconcile(&document).unwrap();
        assert_eq!(router.focused(), None);
        assert_eq!(router.captured(), None);
        assert!(!router.is_editing());
        assert!(router.gestures.is_empty());
        let geometry = self::geometry(&document, &BTreeMap::new());
        let root = key(&document, "root");
        router
            .focus(&document, &geometry, Some(root), false)
            .unwrap();
        router.capture(&document, &geometry, Some(root)).unwrap();
        router
            .route(&document, &geometry, InputEvent::WindowFocus(false))
            .unwrap();
        assert_eq!(router.focused(), None);
        assert_eq!(router.captured(), None);
    }

    #[test]
    fn keys_preserve_repeat_modifiers_and_do_not_escape_editing() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![ActionTrigger::KeyDown],
            vec![node("edit", 0.0, 0.0, 30.0, 30.0, vec![], vec![])],
        ));
        let (mut router, geometry) = setup(&document);
        router
            .focus(&document, &geometry, Some(key(&document, "edit")), true)
            .unwrap();
        let mut keyboard = KeyboardEvent {
            key: "é".into(),
            code: Some("KeyE".into()),
            pressed: true,
            repeat: true,
            modifiers: Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            composing: false,
            editing_consumed: true,
        };
        assert!(
            router
                .route(&document, &geometry, InputEvent::Key(keyboard.clone()))
                .unwrap()
                .is_empty()
        );
        keyboard.editing_consumed = false;
        let events = router
            .route(&document, &geometry, InputEvent::Key(keyboard.clone()))
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].value, EventValue::String("é".into()));
        assert_eq!(events[0].keyboard.as_ref(), Some(&keyboard));
        keyboard.composing = true;
        assert!(
            router
                .route(&document, &geometry, InputEvent::Key(keyboard.clone()))
                .unwrap()
                .is_empty()
        );
        keyboard.composing = false;
        assert_eq!(
            router
                .route(&document, &geometry, InputEvent::Key(keyboard.clone()))
                .unwrap()
                .len(),
            1
        );
        keyboard.pressed = false;
        assert!(
            router
                .route(&document, &geometry, InputEvent::Key(keyboard))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn immediate_named_and_request_lifecycle_account_for_hidden_live_bindings() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![
                ActionTrigger::Immediate,
                ActionTrigger::Event("hello".into()),
            ],
            vec![node(
                "child",
                0.0,
                0.0,
                20.0,
                20.0,
                vec![
                    ActionTrigger::HttpBeforeRequest,
                    ActionTrigger::HttpAfterRequest,
                    ActionTrigger::HttpRequestSuccess,
                    ActionTrigger::HttpRequestError,
                    ActionTrigger::HttpRequestAbort,
                    ActionTrigger::HttpRequestTimeout,
                ],
                vec![],
            )],
        ));
        let geometry = geometry(&document, &BTreeMap::new());
        let mut router = EventRouter::new();
        assert_eq!(router.reconcile(&document).unwrap().len(), 1);
        assert!(router.reconcile(&document).unwrap().is_empty());
        let payload = EventValue::Object(BTreeMap::from([(
            "name".into(),
            EventValue::String("value".into()),
        )]));
        let events = router
            .route(
                &document,
                &geometry,
                InputEvent::Named {
                    name: "hello".into(),
                    value: payload.clone(),
                },
            )
            .unwrap();
        assert_eq!(events[0].value, payload);
        let source = document.stamp(key(&document, "root")).unwrap();
        for phase in [
            RequestPhase::Before,
            RequestPhase::After,
            RequestPhase::Success,
            RequestPhase::Error,
            RequestPhase::Abort,
            RequestPhase::Timeout,
        ] {
            let events = router
                .route(
                    &document,
                    &geometry,
                    InputEvent::Request {
                        source,
                        phase,
                        value: EventValue::Null,
                    },
                )
                .unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].source.key, key(&document, "child"));
        }
    }

    #[test]
    fn resize_uses_local_size_not_scroll_or_position() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![ActionTrigger::Resize],
            vec![],
        ));
        let (mut router, initial) = setup(&document);
        assert!(
            router
                .refresh_geometry(&document, &initial)
                .unwrap()
                .is_empty()
        );
        let mut roots = document.roots().to_vec();
        roots[0].calculated_width = Some(120.0);
        let resized = geometry_roots(&document, &roots, &BTreeMap::new());
        let events = router.refresh_geometry(&document, &resized).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].trigger, ActionTrigger::Resize);
        assert!(
            router
                .refresh_geometry(&document, &resized)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn duplicate_string_and_zero_numeric_ids_never_alias() {
        let document = document(node(
            "same",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![ActionTrigger::Event("test".into())],
            vec![node(
                "same",
                0.0,
                0.0,
                20.0,
                20.0,
                vec![ActionTrigger::Event("test".into())],
                vec![],
            )],
        ));
        let (mut router, geometry) = setup(&document);
        let events = router
            .route(
                &document,
                &geometry,
                InputEvent::Named {
                    name: "test".into(),
                    value: EventValue::Null,
                },
            )
            .unwrap();
        assert_eq!(events.len(), 2);
        assert_ne!(events[0].source.key, events[1].source.key);
        assert_eq!(events[0].sequence, events[1].sequence);
    }

    #[test]
    fn unrelated_mutation_does_not_remount_immediate_and_removal_reverses_hover() {
        let mut document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![ActionTrigger::Immediate, ActionTrigger::Hover],
            vec![node(
                "child",
                0.0,
                0.0,
                20.0,
                20.0,
                vec![ActionTrigger::Hover],
                vec![],
            )],
        ));
        let (mut router, initial) = setup(&document);
        router
            .route(
                &document,
                &initial,
                InputEvent::PointerMoved(pos2(10.0, 10.0)),
            )
            .unwrap();
        let root = key(&document, "root");
        let child = key(&document, "child");
        document
            .apply_view(
                View {
                    delete_selectors: vec![Selector::Id("child".into())],
                    ..View::default()
                },
                ViewOrigin::Element {
                    source: root,
                    target: Selector::SelfTarget,
                    strategy: SwapStrategy::None,
                },
            )
            .unwrap();
        let events = router.reconcile(&document).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source.key, child);
        assert_eq!(events[0].phase, EventPhase::Leave);
        assert!(
            events
                .iter()
                .all(|event| event.trigger != ActionTrigger::Immediate)
        );
    }

    #[test]
    fn nested_scroll_offsets_accumulate_before_hit_testing() {
        let mut inner = node(
            "inner",
            0.0,
            60.0,
            50.0,
            50.0,
            vec![],
            vec![node(
                "target",
                0.0,
                70.0,
                20.0,
                20.0,
                vec![ActionTrigger::Click],
                vec![],
            )],
        );
        inner.overflow_y = LayoutOverflow::Scroll;
        let mut root = node("root", 0.0, 0.0, 100.0, 100.0, vec![], vec![inner]);
        root.overflow_y = LayoutOverflow::Scroll;
        let document = document(root);
        let mut router = EventRouter::new();
        router.reconcile(&document).unwrap();
        let geometry = geometry(
            &document,
            &BTreeMap::from([
                (key(&document, "root"), vec2(0.0, 10.0)),
                (key(&document, "inner"), vec2(0.0, 40.0)),
            ]),
        );
        let target = key(&document, "target");
        let bounds = geometry.node(target).unwrap();
        // Both scroll offsets participate; the child's visible box starts at y=80.
        assert_eq!(bounds.border_box.min.y, 80.0);
        router
            .route(&document, &geometry, pointer(1, true, 10.0, 85.0, None))
            .unwrap();
        let events = router
            .route(&document, &geometry, pointer(1, false, 10.0, 85.0, None))
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source.key, target);
    }

    #[test]
    fn native_release_outside_never_activates_owner() {
        let document = document(node(
            "widget",
            0.0,
            0.0,
            50.0,
            50.0,
            vec![ActionTrigger::Click],
            vec![],
        ));
        let (mut router, geometry) = setup(&document);
        let owner = key(&document, "widget");
        router
            .route(
                &document,
                &geometry,
                pointer(1, true, 10.0, 10.0, Some(owner)),
            )
            .unwrap();
        assert!(
            router
                .route(
                    &document,
                    &geometry,
                    pointer(1, false, 200.0, 200.0, Some(owner))
                )
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            router
                .route(
                    &document,
                    &geometry,
                    InputEvent::Widget(WidgetEvent {
                        source: document.stamp(owner).unwrap(),
                        kind: WidgetEventKind::Activate { gesture: Some(1) }
                    })
                )
                .unwrap_err(),
            EventError::InvalidGesture
        );
    }

    #[test]
    fn decorated_native_owner_routes_once_and_editor_click_closes_outside() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            200.0,
            200.0,
            vec![],
            vec![
                node(
                    "editor",
                    0.0,
                    0.0,
                    80.0,
                    80.0,
                    vec![ActionTrigger::Click],
                    vec![node(
                        "decoration",
                        0.0,
                        0.0,
                        20.0,
                        20.0,
                        vec![ActionTrigger::Click],
                        vec![],
                    )],
                ),
                node(
                    "popup",
                    100.0,
                    0.0,
                    50.0,
                    50.0,
                    vec![ActionTrigger::ClickOutside],
                    vec![],
                ),
            ],
        ));
        let (mut router, geometry) = setup(&document);
        let owner = key(&document, "editor");
        router
            .route(
                &document,
                &geometry,
                pointer(1, true, 10.0, 10.0, Some(owner)),
            )
            .unwrap();
        let events = router
            .route(
                &document,
                &geometry,
                pointer(1, false, 10.0, 10.0, Some(owner)),
            )
            .unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].source.key, owner);
        assert_eq!(events[1].trigger, ActionTrigger::ClickOutside);
        // Editors need not emit command activation. Outside delivery is complete now.
        router.end_input_batch();
        assert!(router.gestures.is_empty());
    }

    #[test]
    fn global_key_down_up_and_shortcut_follow_vanilla_semantics() {
        use hyperchad_transformer::{Element, Input};
        let global = |name: &str| ActionTrigger::Event(name.into());
        let mut field = node("field", 0.0, 0.0, 30.0, 30.0, vec![], vec![]);
        field.element = Element::Input {
            input: Input::Text {
                value: None,
                placeholder: None,
            },
            name: None,
            autofocus: None,
        };
        let mut checkbox = node("checkbox", 40.0, 0.0, 30.0, 30.0, vec![], vec![]);
        checkbox.element = Element::Input {
            input: Input::Checkbox { checked: None },
            name: None,
            autofocus: None,
        };
        let document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![global("key-down"), global("shortcut"), global("key-up")],
            vec![field, checkbox],
        ));
        let (mut router, geometry) = setup(&document);
        let mut keyboard = KeyboardEvent {
            key: " ".into(),
            code: Some("Space".into()),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::default(),
            composing: false,
            editing_consumed: false,
        };
        let route = |router: &mut EventRouter, keyboard: &KeyboardEvent| {
            router
                .route(&document, &geometry, InputEvent::Key(keyboard.clone()))
                .unwrap()
                .into_iter()
                .map(|event| {
                    assert_eq!(event.value, EventValue::String(keyboard.key.clone()));
                    assert_eq!(event.keyboard.as_ref(), Some(keyboard));
                    event.trigger
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            route(&mut router, &keyboard),
            [global("key-down"), global("shortcut")]
        );
        // Ctrl/Alt/Meta chords are not shortcuts, but still global key presses.
        for modifiers in [
            Modifiers::CTRL,
            Modifiers::ALT,
            Modifiers {
                mac_cmd: true,
                ..Modifiers::default()
            },
        ] {
            keyboard.modifiers = modifiers;
            assert_eq!(route(&mut router, &keyboard), [global("key-down")]);
        }
        keyboard.modifiers = Modifiers::SHIFT;
        assert_eq!(
            route(&mut router, &keyboard),
            [global("key-down"), global("shortcut")]
        );
        keyboard.modifiers = Modifiers::default();
        // Typing into a text field (even keys it consumes) is not a shortcut.
        router
            .focus(&document, &geometry, Some(key(&document, "field")), true)
            .unwrap();
        keyboard.editing_consumed = true;
        assert_eq!(route(&mut router, &keyboard), [global("key-down")]);
        // A focused checkbox is not typing.
        router
            .focus(&document, &geometry, Some(key(&document, "checkbox")), true)
            .unwrap();
        keyboard.editing_consumed = false;
        assert_eq!(
            route(&mut router, &keyboard),
            [global("key-down"), global("shortcut")]
        );
        keyboard.pressed = false;
        assert_eq!(route(&mut router, &keyboard), [global("key-up")]);
        keyboard.composing = true;
        assert_eq!(route(&mut router, &keyboard), Vec::<ActionTrigger>::new());
    }

    #[test]
    fn global_escape_works_unfocused_and_from_unconsuming_editor() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![ActionTrigger::KeyDown],
            vec![node("editor", 0.0, 0.0, 30.0, 30.0, vec![], vec![])],
        ));
        let (mut router, geometry) = setup(&document);
        let mut keyboard = KeyboardEvent {
            key: "Escape".into(),
            code: Some("Escape".into()),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::default(),
            composing: false,
            editing_consumed: false,
        };
        let root = key(&document, "root");
        let events = router
            .route(&document, &geometry, InputEvent::Key(keyboard.clone()))
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source.key, root);
        router
            .focus(&document, &geometry, Some(key(&document, "editor")), true)
            .unwrap();
        let events = router
            .route(&document, &geometry, InputEvent::Key(keyboard.clone()))
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source.key, root);
        keyboard.editing_consumed = true;
        assert!(
            router
                .route(&document, &geometry, InputEvent::Key(keyboard))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn popup_becoming_visible_during_gesture_is_not_outside_eligible() {
        let mut document = document(node(
            "root",
            0.0,
            0.0,
            200.0,
            200.0,
            vec![],
            vec![node(
                "popup",
                100.0,
                0.0,
                50.0,
                50.0,
                vec![ActionTrigger::ClickOutside],
                vec![],
            )],
        ));
        let mut roots = document.roots().to_vec();
        roots[0].children[0].visibility = Some(hyperchad_transformer::models::Visibility::Hidden);
        let hidden = geometry_roots(&document, &roots, &BTreeMap::new());
        let mut router = EventRouter::new();
        router.reconcile(&document).unwrap();
        router.refresh_geometry(&document, &hidden).unwrap();
        router
            .route(&document, &hidden, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        let visible = geometry(&document, &BTreeMap::new());
        router.refresh_geometry(&document, &visible).unwrap();
        let events = router
            .route(&document, &visible, pointer(1, false, 10.0, 10.0, None))
            .unwrap();
        assert!(
            events
                .iter()
                .all(|event| event.trigger != ActionTrigger::ClickOutside)
        );
        // An unrelated authored descendant mutation must not suppress the same binding
        // on the next gesture merely because its content stamp changes.
        router
            .route(&document, &visible, pointer(2, true, 10.0, 10.0, None))
            .unwrap();
        let popup = key(&document, "popup");
        document
            .apply_view(
                View {
                    primary: Some(Container {
                        children: vec![node("new", 0.0, 0.0, 10.0, 10.0, vec![], vec![])],
                        ..Container::default()
                    }),
                    ..View::default()
                },
                ViewOrigin::Element {
                    source: popup,
                    target: Selector::SelfTarget,
                    strategy: SwapStrategy::BeforeEnd,
                },
            )
            .unwrap();
        router.reconcile(&document).unwrap();
        let current = geometry(&document, &BTreeMap::new());
        let events = router
            .route(&document, &current, pointer(2, false, 10.0, 10.0, None))
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.trigger == ActionTrigger::ClickOutside)
                .count(),
            1
        );
        assert_eq!(events[0].source, document.stamp(popup).unwrap());
    }

    #[test]
    fn departure_preserves_press_but_cancel_invalidates_it() {
        let document = document(node(
            "widget",
            0.0,
            0.0,
            50.0,
            50.0,
            vec![ActionTrigger::Click, ActionTrigger::Hover],
            vec![],
        ));
        let (mut router, geometry) = setup(&document);
        let owner = key(&document, "widget");
        router
            .route(
                &document,
                &geometry,
                pointer(1, true, 10.0, 10.0, Some(owner)),
            )
            .unwrap();
        let departed = router
            .route(&document, &geometry, InputEvent::PointerDeparted)
            .unwrap();
        assert_eq!(departed.len(), 1);
        assert_eq!(departed[0].phase, EventPhase::Leave);
        let events = router
            .route(
                &document,
                &geometry,
                pointer(1, false, 10.0, 10.0, Some(owner)),
            )
            .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.trigger == ActionTrigger::Click)
                .count(),
            1
        );
        router
            .route(&document, &geometry, InputEvent::PointerCancelled)
            .unwrap();
        assert_eq!(
            router
                .route(
                    &document,
                    &geometry,
                    InputEvent::Widget(WidgetEvent {
                        source: document.stamp(owner).unwrap(),
                        kind: WidgetEventKind::Activate { gesture: Some(1) }
                    })
                )
                .unwrap_err(),
            EventError::InvalidGesture
        );
    }

    fn hidden_parent_fixture() -> Document {
        let mut button = node(
            "button",
            0.0,
            0.0,
            30.0,
            30.0,
            vec![ActionTrigger::Click, ActionTrigger::Hover],
            vec![],
        );
        button.visibility = Some(hyperchad_transformer::models::Visibility::Visible);
        let mut parent = node(
            "parent",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![
                ActionTrigger::Click,
                ActionTrigger::MouseDown,
                ActionTrigger::Hover,
            ],
            vec![button],
        );
        parent.visibility = Some(hyperchad_transformer::models::Visibility::Hidden);
        document(parent)
    }

    #[test]
    fn explicit_visible_button_keeps_multiframe_gesture_under_hidden_parent() {
        let document = hidden_parent_fixture();
        let (mut router, initial) = setup(&document);
        let owner = key(&document, "button");
        let parent = key(&document, "parent");
        assert!(!initial.node(parent).unwrap().visible);
        assert!(initial.node(owner).unwrap().visible);
        let pressed = router
            .route(
                &document,
                &initial,
                pointer(1, true, 10.0, 10.0, Some(owner)),
            )
            .unwrap();
        assert_eq!(pressed.len(), 1);
        assert_eq!(pressed[0].trigger, ActionTrigger::Hover);
        assert_eq!(pressed[0].source.key, owner);
        router.end_input_batch();
        let next_frame = geometry(&document, &BTreeMap::new());
        assert!(
            router
                .refresh_geometry(&document, &next_frame)
                .unwrap()
                .is_empty()
        );
        let released = router
            .route(
                &document,
                &next_frame,
                pointer(1, false, 10.0, 10.0, Some(owner)),
            )
            .unwrap();
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].trigger, ActionTrigger::Click);
        assert_eq!(released[0].source.key, owner);
        let activation = InputEvent::Widget(WidgetEvent {
            source: document.stamp(owner).unwrap(),
            kind: WidgetEventKind::Activate { gesture: Some(1) },
        });
        assert!(
            router
                .route(&document, &next_frame, activation.clone())
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            router
                .route(&document, &next_frame, activation)
                .unwrap_err(),
            EventError::InvalidGesture
        );
        assert_eq!(
            router.focus(&document, &next_frame, Some(parent), false),
            Err(EventError::IneligibleTarget)
        );
    }

    #[test]
    fn held_mouse_down_repeats_with_live_position_until_release() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![],
            vec![node(
                "slider",
                0.0,
                0.0,
                80.0,
                20.0,
                vec![ActionTrigger::MouseDown],
                vec![],
            )],
        ));
        let (mut router, geometry) = setup(&document);
        let slider = key(&document, "slider");
        let held = |router: &mut EventRouter, now| {
            let (events, next) = router.held_mouse_down(&document, &geometry, now).unwrap();
            let positions = events
                .iter()
                .map(|event| {
                    assert_eq!(event.source.key, slider);
                    assert_eq!(event.trigger, ActionTrigger::MouseDown);
                    event.pointer.unwrap().position.x
                })
                .collect::<Vec<_>>();
            (positions, next)
        };
        let pressed = router
            .route(&document, &geometry, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        assert_eq!(pressed.len(), 1);
        // The press fired this frame: repeats start from it.
        assert_eq!(held(&mut router, 100), (vec![], Some(116)));
        assert_eq!(held(&mut router, 110), (vec![], Some(116)));
        router
            .route(
                &document,
                &geometry,
                InputEvent::PointerMoved(pos2(30.0, 10.0)),
            )
            .unwrap();
        assert_eq!(held(&mut router, 111), (vec![30.0], Some(127)));
        assert_eq!(held(&mut router, 127), (vec![30.0], Some(143)));
        // Dragging outside the element still follows the pointer.
        router
            .route(
                &document,
                &geometry,
                InputEvent::PointerMoved(pos2(95.0, 50.0)),
            )
            .unwrap();
        assert_eq!(held(&mut router, 130), (vec![95.0], Some(146)));
        router
            .route(&document, &geometry, pointer(1, false, 95.0, 50.0, None))
            .unwrap();
        router.end_input_batch();
        assert_eq!(held(&mut router, 200), (vec![], None));
    }

    #[test]
    fn release_after_a_response_replaced_the_pressed_element_is_not_an_error() {
        let pressed = |name: &str| {
            node(
                "root",
                0.0,
                0.0,
                100.0,
                100.0,
                vec![],
                vec![node(
                    name,
                    0.0,
                    0.0,
                    50.0,
                    50.0,
                    vec![ActionTrigger::Click],
                    vec![],
                )],
            )
        };
        let mut document = document(pressed("old"));
        let (mut router, geometry) = setup(&document);
        router
            .route(&document, &geometry, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        document
            .apply_view(
                View {
                    primary: Some(pressed("new")),
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        router.reconcile(&document).unwrap();
        let geometry = geometry_roots(&document, document.roots(), &BTreeMap::new());
        router.refresh_geometry(&document, &geometry).unwrap();
        let events = router
            .route(&document, &geometry, pointer(1, false, 10.0, 10.0, None))
            .unwrap();
        assert!(
            events
                .iter()
                .all(|event| event.trigger != ActionTrigger::Click)
        );
    }

    #[test]
    fn hidden_subtree_or_inherited_visibility_still_cancels_multiframe_gesture() {
        let document = hidden_parent_fixture();
        let owner = key(&document, "button");
        for suppress_subtree in [false, true] {
            let (mut router, initial) = setup(&document);
            router
                .route(
                    &document,
                    &initial,
                    pointer(1, true, 10.0, 10.0, Some(owner)),
                )
                .unwrap();
            router.end_input_batch();
            let mut roots = document.roots().to_vec();
            if suppress_subtree {
                // Authored hidden and projected display:none both remove the subtree.
                roots[0].hidden = Some(true);
            } else {
                // Without an explicit visible override the child inherits hidden.
                roots[0].children[0].visibility = None;
            }
            let suppressed = geometry_roots(&document, &roots, &BTreeMap::new());
            assert!(!suppressed.node(owner).is_some_and(|node| node.visible));
            router.refresh_geometry(&document, &suppressed).unwrap();
            assert!(router.gestures.is_empty());
            // The cancelled press's release is expected: it routes no click.
            let release = pointer(1, false, 10.0, 10.0, Some(owner));
            assert!(
                router
                    .route(&document, &suppressed, release.clone())
                    .unwrap()
                    .iter()
                    .all(|event| event.trigger != ActionTrigger::Click)
            );
            assert_eq!(
                router.route(&document, &suppressed, release).unwrap_err(),
                EventError::InvalidGesture
            );
        }
    }

    #[test]
    fn invalid_input_is_explicit_and_cancel_never_clicks() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![ActionTrigger::Click],
            vec![],
        ));
        let (mut router, geometry) = setup(&document);
        assert_eq!(
            router
                .route(&document, &geometry, pointer(9, false, 10.0, 10.0, None))
                .unwrap_err(),
            EventError::InvalidGesture
        );
        router
            .route(&document, &geometry, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        assert!(
            router
                .route(&document, &geometry, InputEvent::PointerCancelled)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            router
                .route(&document, &geometry, pointer(1, false, 10.0, 10.0, None))
                .unwrap_err(),
            EventError::InvalidGesture
        );
        assert_eq!(
            router
                .route(
                    &document,
                    &geometry,
                    InputEvent::PointerMoved(pos2(f32::NAN, 0.0))
                )
                .unwrap_err(),
            EventError::InvalidPosition
        );
    }

    fn press(
        gesture: u64,
        pressed: bool,
        x: f32,
        y: f32,
        button: PointerButton,
        touch: bool,
    ) -> InputEvent {
        InputEvent::Pointer(PointerEvent {
            gesture,
            position: pos2(x, y),
            button,
            pressed,
            modifiers: Modifiers::default(),
            native_widget: None,
            touch,
        })
    }

    const fn moved(x: f32, y: f32) -> InputEvent {
        InputEvent::PointerMoved(pos2(x, y))
    }

    fn fired(events: &[UiEvent]) -> Vec<(ActionTrigger, EventValue)> {
        events
            .iter()
            .filter(|event| event.phase == EventPhase::Fire)
            .map(|event| (event.trigger.clone(), event.value.clone()))
            .collect()
    }

    #[test]
    fn secondary_press_opens_the_topmost_context_menu_with_the_pointer() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            200.0,
            200.0,
            vec![ActionTrigger::ContextMenu],
            vec![node(
                "row",
                0.0,
                0.0,
                100.0,
                40.0,
                vec![ActionTrigger::ContextMenu, ActionTrigger::Click],
                vec![node("label", 0.0, 0.0, 50.0, 20.0, vec![], vec![])],
            )],
        ));
        let (mut router, geometry) = setup(&document);
        let events = router
            .route(
                &document,
                &geometry,
                press(1, true, 10.0, 10.0, PointerButton::Secondary, false),
            )
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].trigger, ActionTrigger::ContextMenu);
        assert_eq!(events[0].source.key, key(&document, "row"));
        assert_eq!(events[0].pointer.unwrap().position, pos2(10.0, 10.0));
        // Its release clicks nothing.
        assert_eq!(
            fired(
                &router
                    .route(
                        &document,
                        &geometry,
                        press(1, false, 10.0, 10.0, PointerButton::Secondary, false)
                    )
                    .unwrap()
            ),
            []
        );
        // A primary press is a click, not a context menu.
        router
            .route(&document, &geometry, pointer(2, true, 10.0, 10.0, None))
            .unwrap();
        assert_eq!(
            fired(
                &router
                    .route(&document, &geometry, pointer(2, false, 10.0, 10.0, None))
                    .unwrap()
            ),
            vec![(ActionTrigger::Click, EventValue::Null)]
        );
    }

    #[test]
    fn a_still_touch_long_press_opens_the_context_menu_instead_of_clicking() {
        let document = document(node(
            "root",
            0.0,
            0.0,
            200.0,
            200.0,
            vec![],
            vec![node(
                "row",
                0.0,
                0.0,
                100.0,
                40.0,
                vec![ActionTrigger::ContextMenu, ActionTrigger::Click],
                vec![],
            )],
        ));
        let (mut router, geometry) = setup(&document);
        let row = key(&document, "row");
        let menus = |events: &[UiEvent]| {
            events
                .iter()
                .filter(|event| event.trigger == ActionTrigger::ContextMenu)
                .map(|event| (event.source.key, event.pointer.unwrap().position))
                .collect::<Vec<_>>()
        };
        router
            .route(
                &document,
                &geometry,
                press(1, true, 10.0, 10.0, PointerButton::Primary, true),
            )
            .unwrap();
        let (events, next) = router.held_mouse_down(&document, &geometry, 100).unwrap();
        assert!(events.is_empty());
        assert_eq!(next, Some(100 + MOUSE_DOWN_REPEAT_MS));
        // A finger's jitter is still a long press.
        router
            .route(&document, &geometry, moved(14.0, 12.0))
            .unwrap();
        let (events, _) = router.held_mouse_down(&document, &geometry, 599).unwrap();
        assert_eq!(menus(&events), []);
        let (events, _) = router
            .held_mouse_down(&document, &geometry, 100 + LONG_PRESS_MS)
            .unwrap();
        assert_eq!(menus(&events), vec![(row, pos2(14.0, 12.0))]);
        // Once only, and the release clicks nothing.
        let (events, _) = router.held_mouse_down(&document, &geometry, 700).unwrap();
        assert!(events.is_empty());
        assert_eq!(
            fired(
                &router
                    .route(
                        &document,
                        &geometry,
                        press(1, false, 14.0, 12.0, PointerButton::Primary, true)
                    )
                    .unwrap()
            ),
            []
        );
        router.end_input_batch();

        // A finger that moves pans: no menu, even when it comes back.
        router
            .route(
                &document,
                &geometry,
                press(2, true, 10.0, 10.0, PointerButton::Primary, true),
            )
            .unwrap();
        router.held_mouse_down(&document, &geometry, 1000).unwrap();
        router
            .route(&document, &geometry, moved(10.0, 30.0))
            .unwrap();
        router.held_mouse_down(&document, &geometry, 1100).unwrap();
        router
            .route(&document, &geometry, moved(10.0, 12.0))
            .unwrap();
        let (events, _) = router.held_mouse_down(&document, &geometry, 2000).unwrap();
        assert_eq!(menus(&events), []);
        router
            .route(
                &document,
                &geometry,
                press(2, false, 10.0, 12.0, PointerButton::Primary, true),
            )
            .unwrap();
        router.end_input_batch();

        // A mouse never long-presses.
        router
            .route(
                &document,
                &geometry,
                press(3, true, 10.0, 10.0, PointerButton::Primary, false),
            )
            .unwrap();
        router.held_mouse_down(&document, &geometry, 3000).unwrap();
        let (events, _) = router.held_mouse_down(&document, &geometry, 4000).unwrap();
        assert_eq!(menus(&events), []);
    }

    fn drop_list() -> Document {
        let item = |name: &str, y: f32| {
            node(
                name,
                0.0,
                y,
                100.0,
                40.0,
                vec![ActionTrigger::Drop, ActionTrigger::Click],
                vec![node(
                    &format!("{name}-label"),
                    0.0,
                    0.0,
                    50.0,
                    20.0,
                    vec![],
                    vec![],
                )],
            )
        };
        document(node(
            "root",
            0.0,
            0.0,
            200.0,
            200.0,
            vec![],
            vec![item("a", 0.0), item("b", 50.0), item("c", 100.0)],
        ))
    }

    #[test]
    fn dragging_one_drop_element_onto_another_runs_its_actions_with_the_id() {
        let document = drop_list();
        let (mut router, geometry) = setup(&document);
        let (a, b) = (key(&document, "a"), key(&document, "b"));
        router
            .route(&document, &geometry, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        // Within the threshold it is still a press.
        router
            .route(&document, &geometry, moved(14.0, 14.0))
            .unwrap();
        assert_eq!(router.drag_preview(&geometry), None);
        router
            .route(&document, &geometry, moved(20.0, 60.0))
            .unwrap();
        let preview = router.drag_preview(&geometry).unwrap();
        assert_eq!(preview.source, a);
        assert_eq!(preview.target, Some(b));
        // The box keeps the point it was grabbed by under the pointer.
        assert_eq!(
            preview.rect,
            Rect::from_min_size(pos2(10.0, 50.0), vec2(100.0, 40.0))
        );
        // No held MouseDown repeats while dragging.
        let (events, _) = router.held_mouse_down(&document, &geometry, 100).unwrap();
        assert!(events.is_empty());
        let events = router
            .route(&document, &geometry, pointer(1, false, 20.0, 60.0, None))
            .unwrap();
        let fires: Vec<_> = events
            .iter()
            .filter(|event| event.phase == EventPhase::Fire)
            .collect();
        assert_eq!(fires.len(), 1, "a drop, and no click");
        assert_eq!(fires[0].trigger, ActionTrigger::Drop);
        assert_eq!(fires[0].source.key, b);
        assert_eq!(fires[0].value, EventValue::String("a".into()));
        router.end_input_batch();
        assert_eq!(router.drag_preview(&geometry), None);
    }

    #[test]
    fn a_drop_on_itself_or_elsewhere_does_nothing_and_a_short_move_clicks() {
        let document = drop_list();
        let (mut router, geometry) = setup(&document);
        // Back onto itself.
        router
            .route(&document, &geometry, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        router
            .route(&document, &geometry, moved(10.0, 60.0))
            .unwrap();
        router
            .route(&document, &geometry, moved(30.0, 20.0))
            .unwrap();
        assert_eq!(router.drag_preview(&geometry).unwrap().target, None);
        assert_eq!(
            fired(
                &router
                    .route(&document, &geometry, pointer(1, false, 30.0, 20.0, None))
                    .unwrap()
            ),
            []
        );
        router.end_input_batch();
        // Off every drop element.
        router
            .route(&document, &geometry, pointer(2, true, 10.0, 10.0, None))
            .unwrap();
        router
            .route(&document, &geometry, moved(150.0, 180.0))
            .unwrap();
        assert_eq!(
            fired(
                &router
                    .route(&document, &geometry, pointer(2, false, 150.0, 180.0, None))
                    .unwrap()
            ),
            []
        );
        router.end_input_batch();
        // A press that barely moves is a click.
        router
            .route(&document, &geometry, pointer(3, true, 10.0, 10.0, None))
            .unwrap();
        router
            .route(&document, &geometry, moved(13.0, 13.0))
            .unwrap();
        assert_eq!(
            fired(
                &router
                    .route(&document, &geometry, pointer(3, false, 13.0, 13.0, None))
                    .unwrap()
            ),
            vec![(ActionTrigger::Click, EventValue::Null)]
        );
        router.end_input_batch();
        // A finger pans instead of dragging.
        router
            .route(
                &document,
                &geometry,
                press(4, true, 10.0, 10.0, PointerButton::Primary, true),
            )
            .unwrap();
        router
            .route(&document, &geometry, moved(10.0, 60.0))
            .unwrap();
        assert_eq!(router.drag_preview(&geometry), None);
    }

    #[test]
    fn escape_cancels_a_drag_and_goes_no_further() {
        let mut root = node(
            "root",
            0.0,
            0.0,
            200.0,
            200.0,
            vec![ActionTrigger::Event("key-down".into())],
            vec![],
        );
        root.children = drop_list().roots()[0].children.clone();
        let document = document(root);
        let (mut router, geometry) = setup(&document);
        let escape = |pressed| {
            InputEvent::Key(KeyboardEvent {
                key: "Escape".into(),
                code: Some("Escape".into()),
                pressed,
                repeat: false,
                modifiers: Modifiers::default(),
                composing: false,
                editing_consumed: false,
            })
        };
        router
            .route(&document, &geometry, pointer(1, true, 10.0, 10.0, None))
            .unwrap();
        router
            .route(&document, &geometry, moved(10.0, 60.0))
            .unwrap();
        assert!(router.drag_preview(&geometry).is_some());
        assert_eq!(
            fired(&router.route(&document, &geometry, escape(true)).unwrap()),
            []
        );
        assert_eq!(router.drag_preview(&geometry), None);
        assert_eq!(
            fired(
                &router
                    .route(&document, &geometry, pointer(1, false, 10.0, 60.0, None))
                    .unwrap()
            ),
            []
        );
        router.end_input_batch();
        // Without a drag, Escape reaches the page.
        assert_eq!(
            fired(&router.route(&document, &geometry, escape(true)).unwrap()),
            vec![(
                ActionTrigger::Event("key-down".into()),
                EventValue::String("Escape".into())
            )]
        );
    }

    #[test]
    fn held_mouse_down_survives_a_response_replacing_the_pressed_child() {
        let bar = |name: &str| node(name, 0.0, 0.0, 10.0, 50.0, vec![], vec![]);
        let mut document = document(node(
            "root",
            0.0,
            0.0,
            100.0,
            100.0,
            vec![],
            vec![node(
                "slider",
                0.0,
                0.0,
                30.0,
                80.0,
                vec![ActionTrigger::MouseDown, ActionTrigger::Click],
                vec![bar("value")],
            )],
        ));
        let (mut router, geometry) = setup(&document);
        let slider = key(&document, "slider");
        router
            .route(&document, &geometry, pointer(1, true, 5.0, 10.0, None))
            .unwrap();
        router.held_mouse_down(&document, &geometry, 100).unwrap();
        // The app answers the first value by re-rendering the bar.
        let value = key(&document, "value");
        document
            .apply_view(
                View {
                    fragments: vec![bar("value").into()],
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        assert_ne!(key(&document, "value"), value);
        router.reconcile(&document).unwrap();
        let geometry = geometry_roots(&document, document.roots(), &BTreeMap::new());
        router.refresh_geometry(&document, &geometry).unwrap();
        router
            .route(&document, &geometry, moved(5.0, 60.0))
            .unwrap();
        let (events, _) = router.held_mouse_down(&document, &geometry, 110).unwrap();
        assert_eq!(events.len(), 1, "the drag goes on");
        assert_eq!(events[0].source.key, slider);
        assert_eq!(events[0].pointer.unwrap().position, pos2(5.0, 60.0));
        // Its release clicks nothing, and is no contract violation.
        assert_eq!(
            fired(
                &router
                    .route(&document, &geometry, pointer(1, false, 5.0, 60.0, None))
                    .unwrap()
            ),
            []
        );
        router.end_input_batch();
        let (events, _) = router.held_mouse_down(&document, &geometry, 200).unwrap();
        assert!(events.is_empty());
    }
}
