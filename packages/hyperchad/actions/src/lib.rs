//! Action system for `HyperChad` UI framework
//!
//! This crate provides a comprehensive action system for building interactive UI behaviors
//! in the `HyperChad` framework. It enables declarative definition of UI actions triggered by
//! events such as clicks, hovers, and HTTP requests.
//!
//! # Main Components
//!
//! * [`Action`] - Combines a trigger event with an effect to execute
//! * [`ActionTrigger`] - Event types that can trigger actions (click, hover, HTTP events, etc.)
//! * [`ActionEffect`] - Wrapper for actions with timing modifiers (throttle, delay)
//! * [`ActionType`] - Concrete action types (style changes, navigation, logging, custom actions)
//! * [`Key`] - Keyboard key representations for key events
//!
//! # Feature Flags
//!
//! * `logic` - Enables conditional logic and dynamic value evaluation in actions
//! * `handler` - Provides action handler implementation for processing actions
//! * `arb` - Adds property-based testing support via `proptest`
//! * `serde` - Enables serialization/deserialization support
//! * `std` (default) - Builds against the standard library. Without it the crate is
//!   `no_std` and only needs `alloc`; `handler` and `arb` need `std`
//!
//! # Example
//!
//! ```rust
//! use hyperchad_actions::{Action, ActionTrigger, ActionType};
//! use hyperchad_transformer_models::Visibility;
//!
//! // Create an action that hides an element when clicked
//! let action = Action {
//!     trigger: ActionTrigger::Click,
//!     effect: ActionType::hide_by_id("my-element").into(),
//! };
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
// Unit tests always link `std`, so they keep its prelude.
#![cfg_attr(not(any(test, feature = "std")), no_std)]

extern crate alloc;

use alloc::{boxed::Box, collections::BTreeMap, string::String, vec, vec::Vec};

use hyperchad_transformer_models::Visibility;

/// Logic and conditional evaluation for actions
#[cfg(feature = "logic")]
pub mod logic;

/// Arbitrary value generation for property-based testing
#[cfg(feature = "arb")]
pub mod arb;

/// Action handler implementation for processing and executing actions
#[cfg(feature = "handler")]
pub mod handler;

/// Domain-specific language (DSL) for defining actions in templates
pub mod dsl;

pub use hyperchad_transformer_models::{ElementTarget, Target};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// Keyboard key representation for key events
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum Key {
    /// Escape key
    Escape,
    /// Tab key
    Tab,
    /// Up arrow key
    ArrowUp,
    /// Down arrow key
    ArrowDown,
    /// Left arrow key
    ArrowLeft,
    /// Right arrow key
    ArrowRight,
    /// Home key
    Home,
    /// End key
    End,
    /// Page Up key
    PageUp,
    /// Page Down key
    PageDown,
    /// Delete key
    Delete,
    /// Backspace key
    Backspace,
    /// Enter key
    Enter,
    /// Space bar
    Space,
    /// Slash key
    Slash,
    /// Insert key
    Insert,
    /// F1 function key
    F1,
    /// F2 function key
    F2,
    /// F3 function key
    F3,
    /// F4 function key
    F4,
    /// F5 function key
    F5,
    /// F6 function key
    F6,
    /// F7 function key
    F7,
    /// F8 function key
    F8,
    /// F9 function key
    F9,
    /// F10 function key
    F10,
    /// F11 function key
    F11,
    /// F12 function key
    F12,
    /// Num Lock key
    NumLock,
    /// Scroll Lock key
    ScrollLock,
    /// Caps Lock key
    CapsLock,
    /// Shift modifier key
    Shift,
    /// Control modifier key
    Control,
    /// Alt modifier key
    Alt,
    /// Meta/Command/Windows modifier key
    Meta,
    /// Letter A key
    A,
    /// Letter B key
    B,
    /// Letter C key
    C,
    /// Letter D key
    D,
    /// Letter E key
    E,
    /// Letter F key
    F,
    /// Letter G key
    G,
    /// Letter H key
    H,
    /// Letter I key
    I,
    /// Letter J key
    J,
    /// Letter K key
    K,
    /// Letter L key
    L,
    /// Letter M key
    M,
    /// Letter N key
    N,
    /// Letter O key
    O,
    /// Letter P key
    P,
    /// Letter Q key
    Q,
    /// Letter R key
    R,
    /// Letter S key
    S,
    /// Letter T key
    T,
    /// Letter U key
    U,
    /// Letter V key
    V,
    /// Letter W key
    W,
    /// Letter X key
    X,
    /// Letter Y key
    Y,
    /// Letter Z key
    Z,
    /// Number 0 key (top row)
    Key0,
    /// Number 1 key (top row)
    Key1,
    /// Number 2 key (top row)
    Key2,
    /// Number 3 key (top row)
    Key3,
    /// Number 4 key (top row)
    Key4,
    /// Number 5 key (top row)
    Key5,
    /// Number 6 key (top row)
    Key6,
    /// Number 7 key (top row)
    Key7,
    /// Number 8 key (top row)
    Key8,
    /// Number 9 key (top row)
    Key9,
    /// Numpad 0 key
    Numpad0,
    /// Numpad 1 key
    Numpad1,
    /// Numpad 2 key
    Numpad2,
    /// Numpad 3 key
    Numpad3,
    /// Numpad 4 key
    Numpad4,
    /// Numpad 5 key
    Numpad5,
    /// Numpad 6 key
    Numpad6,
    /// Numpad 7 key
    Numpad7,
    /// Numpad 8 key
    Numpad8,
    /// Numpad 9 key
    Numpad9,
}

impl Key {
    /// Returns the string representation of the key
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Escape => "Escape",
            Self::Tab => "Tab",
            Self::ArrowUp => "ArrowUp",
            Self::ArrowDown => "ArrowDown",
            Self::ArrowLeft => "ArrowLeft",
            Self::ArrowRight => "ArrowRight",
            Self::Home => "Home",
            Self::End => "End",
            Self::PageUp => "PageUp",
            Self::PageDown => "PageDown",
            Self::Delete => "Delete",
            Self::Backspace => "Backspace",
            Self::Enter => "Enter",
            Self::Space => " ",
            Self::Slash => "/",
            Self::Insert => "Insert",
            Self::F1 => "F1",
            Self::F2 => "F2",
            Self::F3 => "F3",
            Self::F4 => "F4",
            Self::F5 => "F5",
            Self::F6 => "F6",
            Self::F7 => "F7",
            Self::F8 => "F8",
            Self::F9 => "F9",
            Self::F10 => "F10",
            Self::F11 => "F11",
            Self::F12 => "F12",
            Self::NumLock => "NumLock",
            Self::ScrollLock => "ScrollLock",
            Self::CapsLock => "CapsLock",
            Self::Shift => "Shift",
            Self::Control => "Control",
            Self::Alt => "Alt",
            Self::Meta => "Meta",
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
            Self::E => "E",
            Self::F => "F",
            Self::G => "G",
            Self::H => "H",
            Self::I => "I",
            Self::J => "J",
            Self::K => "K",
            Self::L => "L",
            Self::M => "M",
            Self::N => "N",
            Self::O => "O",
            Self::P => "P",
            Self::Q => "Q",
            Self::R => "R",
            Self::S => "S",
            Self::T => "T",
            Self::U => "U",
            Self::V => "V",
            Self::W => "W",
            Self::X => "X",
            Self::Y => "Y",
            Self::Z => "Z",
            Self::Key0 => "Key0",
            Self::Key1 => "Key1",
            Self::Key2 => "Key2",
            Self::Key3 => "Key3",
            Self::Key4 => "Key4",
            Self::Key5 => "Key5",
            Self::Key6 => "Key6",
            Self::Key7 => "Key7",
            Self::Key8 => "Key8",
            Self::Key9 => "Key9",
            Self::Numpad0 => "Numpad0",
            Self::Numpad1 => "Numpad1",
            Self::Numpad2 => "Numpad2",
            Self::Numpad3 => "Numpad3",
            Self::Numpad4 => "Numpad4",
            Self::Numpad5 => "Numpad5",
            Self::Numpad6 => "Numpad6",
            Self::Numpad7 => "Numpad7",
            Self::Numpad8 => "Numpad8",
            Self::Numpad9 => "Numpad9",
        }
    }
}

impl core::fmt::Display for Key {
    /// Formats the key as its string representation
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Context information for HTTP-related action events
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct HttpEventContext {
    /// URL of the HTTP request
    pub url: String,
    /// HTTP method (GET, POST, etc.)
    pub method: String,
    /// HTTP status code if response received
    pub status: Option<u16>,
    /// HTTP response headers if available
    pub headers: Option<BTreeMap<String, String>>,
    /// Request duration in milliseconds
    pub duration_ms: Option<u64>,
    /// Error message if request failed
    pub error: Option<String>,
}

/// Event trigger that determines when an action should execute
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum ActionTrigger {
    /// Triggered on mouse click
    Click,
    /// Triggered when clicking outside the element
    ClickOutside,
    /// Triggered on mouse button down
    MouseDown,
    /// Triggered on a right-click (a long press on touch screens), in place
    /// of the platform's own menu
    ContextMenu,
    /// Makes the element draggable, and triggered when another element with
    /// this trigger is dropped on it. The event value is the dropped
    /// element's ID.
    Drop,
    /// Triggered on key down event
    KeyDown,
    /// Triggered when mouse hovers over element
    Hover,
    /// Triggered when element value changes
    Change,
    /// Triggered when element is resized
    Resize,
    /// Triggered on custom named event
    Event(String),
    /// Triggered immediately when action is registered
    #[default]
    Immediate,
    /// Triggered before HTTP request is sent
    HttpBeforeRequest,
    /// Triggered after HTTP request completes (success or failure)
    HttpAfterRequest,
    /// Triggered when HTTP request succeeds
    HttpRequestSuccess,
    /// Triggered when HTTP request fails with error
    HttpRequestError,
    /// Triggered when HTTP request is aborted
    HttpRequestAbort,
    /// Triggered when HTTP request times out
    HttpRequestTimeout,
}

impl ActionTrigger {
    /// Returns the trigger type name as a string
    #[must_use]
    pub const fn trigger_type(&self) -> &'static str {
        match self {
            Self::Click => "Click",
            Self::ClickOutside => "ClickOutside",
            Self::MouseDown => "MouseDown",
            Self::ContextMenu => "ContextMenu",
            Self::Drop => "Drop",
            Self::KeyDown => "KeyDown",
            Self::Hover => "Hover",
            Self::Change => "Change",
            Self::Resize => "Resize",
            Self::Event(_) => "Event",
            Self::Immediate => "Immediate",
            Self::HttpBeforeRequest => "HttpBeforeRequest",
            Self::HttpAfterRequest => "HttpAfterRequest",
            Self::HttpRequestSuccess => "HttpRequestSuccess",
            Self::HttpRequestError => "HttpRequestError",
            Self::HttpRequestAbort => "HttpRequestAbort",
            Self::HttpRequestTimeout => "HttpRequestTimeout",
        }
    }
}

/// Action that combines a trigger event with an effect
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "type"))]
pub struct Action {
    /// Event that triggers this action
    pub trigger: ActionTrigger,
    /// Effect to execute when triggered
    pub effect: ActionEffect,
}

#[cfg(feature = "serde")]
impl core::fmt::Display for Action {
    /// Formats the action as JSON
    ///
    /// # Panics
    ///
    /// * If serialization fails (should not happen for valid actions)
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&serde_json::to_string(self).unwrap())
    }
}

/// Effect that wraps an action with timing and execution modifiers
#[derive(Clone, Debug, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(tag = "type"))]
pub struct ActionEffect {
    /// The action to execute
    pub action: ActionType,
    /// Milliseconds to delay before turning off the effect
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub delay_off: Option<u64>,
    /// Milliseconds to throttle repeated executions
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub throttle: Option<u64>,
    /// Whether this effect should be unique
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub unique: Option<bool>,
}

impl ActionEffect {
    /// Converts this effect into an `ActionEffect` (identity function for chaining)
    #[must_use]
    pub const fn into_action_effect(self) -> Self {
        self
    }
}

impl From<Vec<Self>> for ActionEffect {
    /// Converts a vector of `ActionEffect`s into a single multi-effect action
    fn from(value: Vec<Self>) -> Self {
        Self {
            action: ActionType::MultiEffect(value),
            ..Default::default()
        }
    }
}

impl From<Vec<ActionType>> for ActionEffect {
    /// Converts a vector of `ActionType`s into a single multi-action effect
    fn from(value: Vec<ActionType>) -> Self {
        Self {
            action: ActionType::Multi(value),
            ..Default::default()
        }
    }
}

impl ActionEffect {
    /// Sets the `delay_off` duration in milliseconds
    #[must_use]
    pub const fn delay_off(mut self, millis: u64) -> Self {
        self.delay_off = Some(millis);
        self
    }

    /// Sets the throttle duration in milliseconds
    #[must_use]
    pub const fn throttle(mut self, millis: u64) -> Self {
        self.throttle = Some(millis);
        self
    }

    /// Marks this effect as unique
    #[must_use]
    pub const fn unique(mut self) -> Self {
        self.unique = Some(true);
        self
    }
}

impl From<ActionType> for ActionEffect {
    /// Converts an `ActionType` into an `ActionEffect` with default timing settings
    fn from(value: ActionType) -> Self {
        Self {
            action: value,
            ..Default::default()
        }
    }
}

impl From<Box<ActionType>> for ActionEffect {
    /// Converts a boxed `ActionType` into an `ActionEffect`
    fn from(value: Box<ActionType>) -> Self {
        (*value).into()
    }
}

#[cfg(feature = "serde")]
impl core::fmt::Display for ActionEffect {
    /// Formats the action effect as JSON
    ///
    /// # Panics
    ///
    /// * If serialization fails (should not happen for valid action effects)
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&serde_json::to_string(self).unwrap())
    }
}

/// Log severity level for logging actions
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum LogLevel {
    /// Error log level for critical issues
    Error,
    /// Warning log level for concerning but non-critical issues
    Warn,
    /// Info log level for informational messages
    Info,
    /// Debug log level for debugging information
    Debug,
    /// Trace log level for detailed tracing information
    Trace,
}

/// Actions on the elements a user interacts with
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum InputActionType {
    /// Select an input element
    Select {
        /// Target element to select
        target: ElementTarget,
    },
    /// Scroll an element into view
    ScrollIntoView {
        /// Target element to scroll to
        target: ElementTarget,
    },
}

/// Types of actions that can be performed on UI elements
#[derive(Clone, Debug, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum ActionType {
    /// No operation action
    #[default]
    NoOp,
    /// Variable assignment
    Let {
        /// Variable name
        name: String,
        /// Value expression
        value: dsl::Expression,
    },
    /// Style modification action
    Style {
        /// Target element
        target: ElementTarget,
        /// Style action to apply
        action: StyleAction,
    },
    /// Changes a UI state: a named value the renderer keeps for the whole
    /// session, across navigation and re-renders, that styles can depend on
    /// (`if_ui_state`), like whether a sidebar is collapsed
    UiState {
        /// The state's name
        key: String,
        /// How it changes
        action: UiStateAction,
    },
    /// Input-related action
    Input(InputActionType),
    /// Navigate to a URL
    Navigate {
        /// URL to navigate to
        url: String,
    },
    /// Log a message
    Log {
        /// Message to log
        message: String,
        /// Log level
        level: LogLevel,
    },
    /// Custom action
    Custom {
        /// Custom action name
        action: String,
    },
    /// Event-triggered action
    Event {
        /// Event name
        name: String,
        /// Action to execute on event
        action: Box<Self>,
    },
    /// Multiple actions executed sequentially
    Multi(Vec<Self>),
    /// Multiple effects executed sequentially
    MultiEffect(Vec<ActionEffect>),
    /// Parameterized action with dynamic value
    #[cfg(feature = "logic")]
    Parameterized {
        /// Action to execute
        action: Box<Self>,
        /// Dynamic value parameter
        value: logic::Value,
    },
    /// Conditional logic action
    #[cfg(feature = "logic")]
    Logic(logic::If),
}

impl ActionType {
    /// Converts this action into an `ActionEffect`
    #[must_use]
    pub fn into_action_effect(self) -> ActionEffect {
        self.into()
    }
}

impl ActionType {
    /// Creates an event-triggered action
    #[must_use]
    pub fn on_event(event: impl Into<String>, action: impl Into<Self>) -> Self {
        Self::Event {
            name: event.into(),
            action: Box::new(action.into()),
        }
    }

    /// Sets focus on an element identified by element ID
    #[must_use]
    pub fn set_focus_by_id(focus: bool, target: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::ById(target.into()),
            action: StyleAction::SetFocus(focus),
        }
    }

    /// Sets focus on an element identified by class name
    #[must_use]
    pub fn set_focus_class(focus: bool, class: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::Class(class.into()),
            action: StyleAction::SetFocus(focus),
        }
    }

    /// Sets focus on a child element identified by class name
    #[must_use]
    pub fn set_focus_child_class(focus: bool, class: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::ChildClass(class.into()),
            action: StyleAction::SetFocus(focus),
        }
    }

    /// Selects an input element identified by element ID
    #[must_use]
    pub fn select_by_id(target: impl Into<Target>) -> Self {
        Self::Input(InputActionType::Select {
            target: ElementTarget::ById(target.into()),
        })
    }

    /// Scrolls the element identified by element ID into view
    #[must_use]
    pub fn scroll_into_view_by_id(target: impl Into<Target>) -> Self {
        Self::Input(InputActionType::ScrollIntoView {
            target: ElementTarget::ById(target.into()),
        })
    }

    /// Scrolls the element identified by class name into view
    #[must_use]
    pub fn scroll_into_view_class(class: impl Into<Target>) -> Self {
        Self::Input(InputActionType::ScrollIntoView {
            target: ElementTarget::Class(class.into()),
        })
    }

    /// Selects an input element identified by class name
    #[must_use]
    pub fn select_class(class: impl Into<Target>) -> Self {
        Self::Input(InputActionType::Select {
            target: ElementTarget::Class(class.into()),
        })
    }

    /// Selects a child input element identified by class name
    #[must_use]
    pub fn select_child_class(class: impl Into<Target>) -> Self {
        Self::Input(InputActionType::Select {
            target: ElementTarget::ChildClass(class.into()),
        })
    }

    /// Sets visibility on an element identified by element ID
    #[must_use]
    pub fn set_visibility_by_id(visibility: Visibility, target: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::ById(target.into()),
            action: StyleAction::SetVisibility(visibility),
        }
    }

    /// Sets visibility on a child element identified by class name
    #[must_use]
    pub fn set_visibility_child_class(visibility: Visibility, class: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::ChildClass(class.into()),
            action: StyleAction::SetVisibility(visibility),
        }
    }

    /// Hides an element identified by element ID
    #[must_use]
    pub fn hide_by_id(target: impl Into<Target>) -> Self {
        Self::set_visibility_by_id(Visibility::Hidden, target)
    }

    /// Shows an element identified by element ID
    #[must_use]
    pub fn show_by_id(target: impl Into<Target>) -> Self {
        Self::set_visibility_by_id(Visibility::Visible, target)
    }

    /// Hides an element identified by class name
    #[must_use]
    pub fn hide_class(class_name: impl Into<Target>) -> Self {
        Self::set_visibility_class(Visibility::Hidden, class_name)
    }

    /// Shows an element identified by class name
    #[must_use]
    pub fn show_class(class_name: impl Into<Target>) -> Self {
        Self::set_visibility_class(Visibility::Visible, class_name)
    }

    /// Focuses an element identified by element ID
    #[must_use]
    pub fn focus_by_id(target: impl Into<Target>) -> Self {
        Self::set_focus_by_id(true, target)
    }

    /// Focuses an element identified by class name
    #[must_use]
    pub fn focus_class(class_name: impl Into<Target>) -> Self {
        Self::set_focus_class(true, class_name)
    }

    /// Sets visibility on an element identified by class name
    #[must_use]
    pub fn set_visibility_class(visibility: Visibility, class_name: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::Class(class_name.into()),
            action: StyleAction::SetVisibility(visibility),
        }
    }

    /// Sets visibility on an element identified by numeric ID
    #[must_use]
    pub const fn set_visibility_id(visibility: Visibility, target: usize) -> Self {
        Self::Style {
            target: ElementTarget::Id(target),
            action: StyleAction::SetVisibility(visibility),
        }
    }

    /// Hides an element identified by numeric ID
    #[must_use]
    pub const fn hide_id(target: usize) -> Self {
        Self::set_visibility_id(Visibility::Hidden, target)
    }

    /// Shows an element identified by numeric ID
    #[must_use]
    pub const fn show_id(target: usize) -> Self {
        Self::set_visibility_id(Visibility::Visible, target)
    }

    /// Sets visibility on the element itself
    #[must_use]
    pub const fn set_visibility_self(visibility: Visibility) -> Self {
        Self::Style {
            target: ElementTarget::SelfTarget,
            action: StyleAction::SetVisibility(visibility),
        }
    }

    /// Sets the UI state `key` to `value` (see [`Self::UiState`])
    #[must_use]
    pub fn set_ui_state(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self::UiState {
            key: key.into(),
            action: UiStateAction::Set(value.into()),
        }
    }

    /// Toggles the UI state `key` between `first` and `second` (see
    /// [`UiStateAction::Toggle`])
    #[must_use]
    pub fn toggle_ui_state(
        key: impl Into<String>,
        first: impl Into<String>,
        second: impl Into<String>,
    ) -> Self {
        Self::UiState {
            key: key.into(),
            action: UiStateAction::Toggle(first.into(), second.into()),
        }
    }

    /// Hides the element itself
    #[must_use]
    pub const fn hide_self() -> Self {
        Self::set_visibility_self(Visibility::Hidden)
    }

    /// Shows the element itself
    #[must_use]
    pub const fn show_self() -> Self {
        Self::set_visibility_self(Visibility::Visible)
    }

    /// Sets visibility on the last child element
    #[must_use]
    pub const fn set_visibility_last_child(visibility: Visibility) -> Self {
        Self::Style {
            target: ElementTarget::LastChild,
            action: StyleAction::SetVisibility(visibility),
        }
    }

    /// Hides the last child element
    #[must_use]
    pub const fn hide_last_child() -> Self {
        Self::set_visibility_last_child(Visibility::Hidden)
    }

    /// Shows the last child element
    #[must_use]
    pub const fn show_last_child() -> Self {
        Self::set_visibility_last_child(Visibility::Visible)
    }

    /// Toggles visibility on an element identified by element ID
    #[cfg(feature = "logic")]
    #[must_use]
    pub fn toggle_visibility_by_id(target: impl Into<Target>) -> Self {
        let target = target.into();
        Self::Logic(crate::logic::If {
            condition: crate::logic::Condition::Eq(
                crate::logic::get_visibility_by_id(&target).into(),
                crate::logic::Value::Visibility(hyperchad_transformer_models::Visibility::Visible),
            ),
            actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::ById(target.clone()),
                    action: crate::StyleAction::SetVisibility(
                        hyperchad_transformer_models::Visibility::Hidden,
                    ),
                },
                ..Default::default()
            }],
            else_actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::ById(target),
                    action: crate::StyleAction::SetVisibility(
                        hyperchad_transformer_models::Visibility::Visible,
                    ),
                },
                ..Default::default()
            }],
        })
    }

    /// Toggles visibility on an element identified by CSS selector
    #[cfg(feature = "logic")]
    #[must_use]
    pub fn toggle_visibility_selector(target: impl Into<Target>) -> Self {
        let target = target.into();
        Self::Logic(crate::logic::If {
            condition: crate::logic::Condition::Eq(
                crate::logic::get_visibility_selector(&target).into(),
                crate::logic::Value::Visibility(hyperchad_transformer_models::Visibility::Visible),
            ),
            actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::Selector(target.clone()),
                    action: crate::StyleAction::SetVisibility(
                        hyperchad_transformer_models::Visibility::Hidden,
                    ),
                },
                ..Default::default()
            }],
            else_actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::Selector(target),
                    action: crate::StyleAction::SetVisibility(
                        hyperchad_transformer_models::Visibility::Visible,
                    ),
                },
                ..Default::default()
            }],
        })
    }

    /// Sets display property on an element identified by element ID
    #[must_use]
    pub fn set_display_by_id(display: bool, target: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::ById(target.into()),
            action: StyleAction::SetDisplay(display),
        }
    }

    /// Sets display property on an element identified by class name
    #[must_use]
    pub fn set_display_class(display: bool, class_name: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::Class(class_name.into()),
            action: StyleAction::SetDisplay(display),
        }
    }

    /// Disables display on an element identified by element ID
    #[must_use]
    pub fn no_display_by_id(target: impl Into<Target>) -> Self {
        Self::set_display_by_id(false, target)
    }

    /// Enables display on an element identified by element ID
    #[must_use]
    pub fn display_by_id(target: impl Into<Target>) -> Self {
        Self::set_display_by_id(true, target)
    }

    /// Disables display on an element identified by class name
    #[must_use]
    pub fn no_display_class(class_name: impl Into<Target>) -> Self {
        Self::set_display_class(false, class_name)
    }

    /// Enables display on an element identified by class name
    #[must_use]
    pub fn display_class(class_name: impl Into<Target>) -> Self {
        Self::set_display_class(true, class_name)
    }

    /// Sets display property on an element identified by numeric ID
    #[must_use]
    pub const fn set_display_id(display: bool, target: usize) -> Self {
        Self::Style {
            target: ElementTarget::Id(target),
            action: StyleAction::SetDisplay(display),
        }
    }

    /// Disables display on an element identified by numeric ID
    #[must_use]
    pub const fn no_display_id(target: usize) -> Self {
        Self::set_display_id(false, target)
    }

    /// Enables display on an element identified by numeric ID
    #[must_use]
    pub const fn display_id(target: usize) -> Self {
        Self::set_display_id(true, target)
    }

    /// Sets display property on the element itself
    #[must_use]
    pub const fn set_display_self(display: bool) -> Self {
        Self::Style {
            target: ElementTarget::SelfTarget,
            action: StyleAction::SetDisplay(display),
        }
    }

    /// Disables display on the element itself
    #[must_use]
    pub const fn no_display_self() -> Self {
        Self::set_display_self(false)
    }

    /// Enables display on the element itself
    #[must_use]
    pub const fn display_self() -> Self {
        Self::set_display_self(true)
    }

    /// Sets display property on the last child element
    #[must_use]
    pub const fn set_display_last_child(display: bool) -> Self {
        Self::Style {
            target: ElementTarget::LastChild,
            action: StyleAction::SetDisplay(display),
        }
    }

    /// Disables display on the last child element
    #[must_use]
    pub const fn no_display_last_child() -> Self {
        Self::set_display_last_child(false)
    }

    /// Enables display on the last child element
    #[must_use]
    pub const fn display_last_child() -> Self {
        Self::set_display_last_child(true)
    }

    /// Sets display property on a child element identified by class name
    #[must_use]
    pub fn set_display_child_class(display: bool, class: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::ChildClass(class.into()),
            action: StyleAction::SetDisplay(display),
        }
    }

    /// Disables display on a child element identified by class name
    #[must_use]
    pub fn no_display_child_class(class: impl Into<Target>) -> Self {
        Self::set_display_child_class(false, class)
    }

    /// Enables display on a child element identified by class name
    #[must_use]
    pub fn display_child_class(class: impl Into<Target>) -> Self {
        Self::set_display_child_class(true, class)
    }

    /// Toggles display property on an element identified by element ID
    #[cfg(feature = "logic")]
    #[must_use]
    pub fn toggle_display_by_id(target: impl Into<Target>) -> Self {
        let target = target.into();
        Self::Logic(crate::logic::If {
            condition: crate::logic::Condition::Eq(
                crate::logic::get_display_by_id(&target).into(),
                crate::logic::Value::Display(true),
            ),
            actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::by_id(&target),
                    action: crate::StyleAction::SetDisplay(false),
                },
                ..Default::default()
            }],
            else_actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::by_id(&target),
                    action: crate::StyleAction::SetDisplay(true),
                },
                ..Default::default()
            }],
        })
    }

    /// Toggles display property on an element identified by class name
    #[cfg(feature = "logic")]
    #[must_use]
    pub fn toggle_display_str_class(target: impl Into<Target>) -> Self {
        let target = target.into();
        Self::Logic(crate::logic::If {
            condition: crate::logic::Condition::Eq(
                crate::logic::get_display_class(&target).into(),
                crate::logic::Value::Display(true),
            ),
            actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::class(&target),
                    action: crate::StyleAction::SetDisplay(false),
                },
                ..Default::default()
            }],
            else_actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::class(&target),
                    action: crate::StyleAction::SetDisplay(true),
                },
                ..Default::default()
            }],
        })
    }

    /// Toggles display property on a child element identified by class name
    #[cfg(feature = "logic")]
    #[must_use]
    pub fn toggle_display_child_class(target: impl Into<Target>) -> Self {
        let target = target.into();
        Self::Logic(crate::logic::If {
            condition: crate::logic::Condition::Eq(
                crate::logic::get_display_child_class(&target).into(),
                crate::logic::Value::Display(true),
            ),
            actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::child_class(&target),
                    action: crate::StyleAction::SetDisplay(false),
                },
                ..Default::default()
            }],
            else_actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::child_class(&target),
                    action: crate::StyleAction::SetDisplay(true),
                },
                ..Default::default()
            }],
        })
    }

    /// Toggles display property on an element identified by numeric ID
    #[cfg(feature = "logic")]
    #[must_use]
    pub fn toggle_display_id(target: usize) -> Self {
        Self::Logic(crate::logic::If {
            condition: crate::logic::Condition::Eq(
                crate::logic::Value::Calc(crate::logic::get_display_id(target)),
                crate::logic::Value::Display(true),
            ),
            actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::Id(target),
                    action: crate::StyleAction::SetDisplay(false),
                },
                delay_off: None,
                throttle: None,
                unique: None,
            }],
            else_actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::Id(target),
                    action: crate::StyleAction::SetDisplay(true),
                },
                delay_off: None,
                throttle: None,
                unique: None,
            }],
        })
    }

    /// Toggles display property on the element itself
    #[cfg(feature = "logic")]
    #[must_use]
    pub fn toggle_display_self() -> Self {
        Self::Logic(crate::logic::If {
            condition: crate::logic::Condition::Eq(
                crate::logic::Value::Calc(crate::logic::get_display_self()),
                crate::logic::Value::Display(true),
            ),
            actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::SelfTarget,
                    action: crate::StyleAction::SetDisplay(false),
                },
                delay_off: None,
                throttle: None,
                unique: None,
            }],
            else_actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::SelfTarget,
                    action: crate::StyleAction::SetDisplay(true),
                },
                delay_off: None,
                throttle: None,
                unique: None,
            }],
        })
    }

    /// Toggles display property on the last child element
    #[cfg(feature = "logic")]
    #[must_use]
    pub fn toggle_display_last_child() -> Self {
        Self::Logic(crate::logic::If {
            condition: crate::logic::Condition::Eq(
                crate::logic::Value::Calc(crate::logic::get_display_last_child()),
                crate::logic::Value::Display(true),
            ),
            actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::LastChild,
                    action: crate::StyleAction::SetDisplay(false),
                },
                delay_off: None,
                throttle: None,
                unique: None,
            }],
            else_actions: vec![crate::ActionEffect {
                action: Self::Style {
                    target: crate::ElementTarget::LastChild,
                    action: crate::StyleAction::SetDisplay(true),
                },
                delay_off: None,
                throttle: None,
                unique: None,
            }],
        })
    }

    /// Sets background on an element identified by element ID
    #[must_use]
    pub fn set_background_by_id(background: impl Into<String>, target: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::ById(target.into()),
            action: StyleAction::SetBackground(Some(background.into())),
        }
    }

    /// Sets background on an element identified by numeric ID
    #[must_use]
    pub fn set_background_id(background: impl Into<String>, target: usize) -> Self {
        Self::Style {
            target: ElementTarget::Id(target),
            action: StyleAction::SetBackground(Some(background.into())),
        }
    }

    /// Sets background on the element itself
    #[must_use]
    pub fn set_background_self(background: impl Into<String>) -> Self {
        Self::Style {
            target: ElementTarget::SelfTarget,
            action: StyleAction::SetBackground(Some(background.into())),
        }
    }

    /// Removes background from the element itself
    #[must_use]
    pub const fn remove_background_self() -> Self {
        Self::Style {
            target: ElementTarget::SelfTarget,
            action: StyleAction::SetBackground(None),
        }
    }

    /// Removes background from an element identified by element ID
    #[must_use]
    pub fn remove_background_by_id(target: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::ById(target.into()),
            action: StyleAction::SetBackground(None),
        }
    }

    /// Removes background from an element identified by numeric ID
    #[must_use]
    pub const fn remove_background_id(target: usize) -> Self {
        Self::Style {
            target: ElementTarget::Id(target),
            action: StyleAction::SetBackground(None),
        }
    }

    /// Removes background from an element identified by class name
    #[must_use]
    pub fn remove_background_class(class_name: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::Class(class_name.into()),
            action: StyleAction::SetBackground(None),
        }
    }

    /// Removes background from a child element identified by class name
    #[must_use]
    pub fn remove_background_child_class(class_name: impl Into<Target>) -> Self {
        Self::Style {
            target: ElementTarget::ChildClass(class_name.into()),
            action: StyleAction::SetBackground(None),
        }
    }

    /// Removes background from the last child element
    #[must_use]
    pub const fn remove_background_last_child() -> Self {
        Self::Style {
            target: ElementTarget::LastChild,
            action: StyleAction::SetBackground(None),
        }
    }

    /// Sets background on the last child element
    #[must_use]
    pub fn set_background_last_child(background: impl Into<String>) -> Self {
        Self::Style {
            target: ElementTarget::LastChild,
            action: StyleAction::SetBackground(Some(background.into())),
        }
    }

    /// Chains this action with another action
    #[must_use]
    pub fn and(self, action: impl Into<Self>) -> Self {
        if let Self::Multi(mut actions) = self {
            actions.push(action.into());
            Self::Multi(actions)
        } else {
            Self::Multi(vec![self, action.into()])
        }
    }

    /// Wraps this action with a throttle delay
    #[must_use]
    pub const fn throttle(self, millis: u64) -> ActionEffect {
        ActionEffect {
            action: self,
            throttle: Some(millis),
            delay_off: None,
            unique: None,
        }
    }

    /// Wraps this action with a `delay_off` duration
    #[must_use]
    pub const fn delay_off(self, millis: u64) -> ActionEffect {
        ActionEffect {
            action: self,
            throttle: None,
            delay_off: Some(millis),
            unique: None,
        }
    }

    /// Marks this action as unique
    #[must_use]
    pub const fn unique(self) -> ActionEffect {
        ActionEffect {
            action: self,
            throttle: None,
            delay_off: None,
            unique: Some(true),
        }
    }
}

#[cfg(feature = "logic")]
impl From<logic::If> for ActionType {
    /// Converts a conditional `If` into a `Logic` action type
    fn from(value: logic::If) -> Self {
        Self::Logic(value)
    }
}

impl From<ActionType> for Action {
    /// Converts an `ActionType` into an `Action` with immediate trigger and default timing
    fn from(value: ActionType) -> Self {
        Self {
            trigger: ActionTrigger::default(),
            effect: ActionEffect {
                action: value,
                delay_off: None,
                throttle: None,
                unique: None,
            },
        }
    }
}

#[cfg(feature = "serde")]
impl core::fmt::Display for ActionType {
    /// Formats the action type as JSON
    ///
    /// # Panics
    ///
    /// * If serialization fails (should not happen for valid action types)
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&serde_json::to_string(self).unwrap())
    }
}

#[cfg(feature = "serde")]
impl core::str::FromStr for ActionType {
    type Err = serde_json::Error;

    /// Parses an `ActionType` from a JSON string
    ///
    /// # Errors
    ///
    /// * If the string is not valid JSON
    /// * If the JSON structure doesn't match `ActionType`
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        serde_json::from_str(value)
    }
}

#[cfg(feature = "serde")]
impl<'a> TryFrom<&'a str> for ActionType {
    type Error = serde_json::Error;

    /// Parses an `ActionType` from a JSON string
    ///
    /// # Errors
    ///
    /// * If the string is not valid JSON
    /// * If the JSON structure doesn't match `ActionType`
    fn try_from(value: &'a str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

/// How a [`ActionType::UiState`] action changes its state
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum UiStateAction {
    /// Sets the state to this value
    Set(String),
    /// Sets the state to the second value when it is the first, and to the
    /// first otherwise
    Toggle(String, String),
}

impl UiStateAction {
    /// The value the state has after this action, from `current`
    #[must_use]
    pub fn apply(&self, current: Option<&str>) -> String {
        match self {
            Self::Set(value) => value.clone(),
            Self::Toggle(first, second) => {
                if current == Some(first.as_str()) {
                    second.clone()
                } else {
                    first.clone()
                }
            }
        }
    }
}

/// Style modification actions for UI elements
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum StyleAction {
    /// Set element visibility (visible or hidden)
    SetVisibility(Visibility),
    /// Set element focus state
    SetFocus(bool),
    /// Set element display property (true = displayed, false = not displayed)
    SetDisplay(bool),
    /// Set element background color (None to remove background)
    SetBackground(Option<String>),
}

#[cfg(feature = "serde")]
impl core::fmt::Display for StyleAction {
    /// Formats the style action as JSON
    ///
    /// # Panics
    ///
    /// * If serialization fails (should not happen for valid style actions)
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&serde_json::to_string(self).unwrap())
    }
}

#[cfg(feature = "serde")]
impl core::str::FromStr for StyleAction {
    type Err = serde_json::Error;

    /// Parses a `StyleAction` from a JSON string
    ///
    /// # Errors
    ///
    /// * If the string is not valid JSON
    /// * If the JSON structure doesn't match `StyleAction`
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        serde_json::from_str(value)
    }
}

#[cfg(feature = "serde")]
impl<'a> TryFrom<&'a str> for StyleAction {
    type Error = serde_json::Error;

    /// Parses a `StyleAction` from a JSON string
    ///
    /// # Errors
    ///
    /// * If the string is not valid JSON
    /// * If the JSON structure doesn't match `StyleAction`
    fn try_from(value: &'a str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

pub mod prelude {
    //! Convenience re-exports for common action APIs.

    pub use crate::{
        Action, ActionEffect, ActionTrigger, ActionType, ElementTarget, LogLevel, StyleAction,
        dsl::*,
    };

    #[cfg(feature = "logic")]
    pub use crate::logic::*;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "serde")]
    #[test_log::test]
    fn test_action_from_str_matches_try_from() {
        let action = ActionType::Navigate {
            url: "/home".to_string(),
        };
        let json = action.to_string();
        assert_eq!(json.parse::<ActionType>().unwrap(), action);
        assert_eq!(ActionType::try_from(json.as_str()).unwrap(), action);
        assert!("invalid".parse::<ActionType>().is_err());

        let style = StyleAction::SetFocus(true);
        let json = style.to_string();
        assert_eq!(json.parse::<StyleAction>().unwrap(), style);
        assert_eq!(StyleAction::try_from(json.as_str()).unwrap(), style);
        assert!("invalid".parse::<StyleAction>().is_err());
    }

    #[test_log::test]
    fn test_action_effect_delay_off() {
        let action = ActionType::NoOp;
        let effect = action.delay_off(1000);

        assert_eq!(effect.delay_off, Some(1000));
        assert_eq!(effect.throttle, None);
        assert_eq!(effect.unique, None);
    }

    #[test_log::test]
    fn test_action_effect_throttle() {
        let action = ActionType::NoOp;
        let effect = action.throttle(500);

        assert_eq!(effect.throttle, Some(500));
        assert_eq!(effect.delay_off, None);
        assert_eq!(effect.unique, None);
    }

    #[test_log::test]
    fn test_action_effect_unique() {
        let action = ActionType::NoOp;
        let effect = action.unique();

        assert_eq!(effect.unique, Some(true));
        assert_eq!(effect.throttle, None);
        assert_eq!(effect.delay_off, None);
    }

    #[test_log::test]
    fn test_action_effect_chaining() {
        let effect = ActionEffect::default()
            .delay_off(1000)
            .throttle(500)
            .unique();

        assert_eq!(effect.delay_off, Some(1000));
        assert_eq!(effect.throttle, Some(500));
        assert_eq!(effect.unique, Some(true));
    }

    #[test_log::test]
    fn test_action_type_hide_by_id() {
        let action = ActionType::hide_by_id("my-element");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::ById(Target::from("my-element")));
                assert_eq!(action, StyleAction::SetVisibility(Visibility::Hidden));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_show_by_id() {
        let action = ActionType::show_by_id("my-element");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::ById(Target::from("my-element")));
                assert_eq!(action, StyleAction::SetVisibility(Visibility::Visible));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_hide_id() {
        let action = ActionType::hide_id(42);

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::Id(42));
                assert_eq!(action, StyleAction::SetVisibility(Visibility::Hidden));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_show_id() {
        let action = ActionType::show_id(42);

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::Id(42));
                assert_eq!(action, StyleAction::SetVisibility(Visibility::Visible));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_hide_self() {
        let action = ActionType::hide_self();

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::SelfTarget);
                assert_eq!(action, StyleAction::SetVisibility(Visibility::Hidden));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_show_self() {
        let action = ActionType::show_self();

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::SelfTarget);
                assert_eq!(action, StyleAction::SetVisibility(Visibility::Visible));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_display_by_id() {
        let action = ActionType::display_by_id("my-element");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::ById(Target::from("my-element")));
                assert_eq!(action, StyleAction::SetDisplay(true));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_no_display_by_id() {
        let action = ActionType::no_display_by_id("my-element");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::ById(Target::from("my-element")));
                assert_eq!(action, StyleAction::SetDisplay(false));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_set_focus() {
        let action = ActionType::set_focus_by_id(true, "my-element");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::ById(Target::from("my-element")));
                assert_eq!(action, StyleAction::SetFocus(true));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_focus_by_id() {
        let action = ActionType::focus_by_id("my-element");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::ById(Target::from("my-element")));
                assert_eq!(action, StyleAction::SetFocus(true));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_set_background() {
        let action = ActionType::set_background_by_id("red", "my-element");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::ById(Target::from("my-element")));
                assert_eq!(action, StyleAction::SetBackground(Some("red".to_string())));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_remove_background() {
        let action = ActionType::remove_background_by_id("my-element");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::ById(Target::from("my-element")));
                assert_eq!(action, StyleAction::SetBackground(None));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_navigate() {
        let action = ActionType::Navigate {
            url: "/home".to_string(),
        };

        match action {
            ActionType::Navigate { url } => {
                assert_eq!(url, "/home");
            }
            _ => panic!("Expected Navigate action"),
        }
    }

    #[test_log::test]
    fn test_action_type_log() {
        let action = ActionType::Log {
            message: "test".to_string(),
            level: LogLevel::Info,
        };

        match action {
            ActionType::Log { message, level } => {
                assert_eq!(message, "test");
                assert_eq!(level, LogLevel::Info);
            }
            _ => panic!("Expected Log action"),
        }
    }

    #[test_log::test]
    #[allow(clippy::similar_names)]
    fn test_action_type_and_chaining() {
        let action1 = ActionType::hide_by_id("element1");
        let action2 = ActionType::show_by_id("element2");
        let chained = action1.and(action2);

        match chained {
            ActionType::Multi(actions) => {
                assert_eq!(actions.len(), 2);
            }
            _ => panic!("Expected Multi action"),
        }
    }

    #[test_log::test]
    #[allow(clippy::similar_names)]
    fn test_action_type_and_chaining_with_existing_multi() {
        let action1 = ActionType::hide_by_id("element1");
        let action2 = ActionType::show_by_id("element2");
        let action3 = ActionType::no_display_by_id("element3");

        let chained = action1.and(action2).and(action3);

        match chained {
            ActionType::Multi(actions) => {
                assert_eq!(actions.len(), 3);
            }
            _ => panic!("Expected Multi action"),
        }
    }

    #[test_log::test]
    fn test_action_type_on_event() {
        let inner_action = ActionType::show_by_id("element");
        let event_action = ActionType::on_event("custom-event", inner_action);

        match event_action {
            ActionType::Event { name, action } => {
                assert_eq!(name, "custom-event");
                match *action {
                    ActionType::Style { .. } => {}
                    _ => panic!("Expected Style action inside Event"),
                }
            }
            _ => panic!("Expected Event action"),
        }
    }

    #[test_log::test]
    fn test_action_type_select_by_id() {
        let action = ActionType::select_by_id("input-field");

        match action {
            ActionType::Input(InputActionType::Select { target }) => {
                assert_eq!(target, ElementTarget::ById(Target::from("input-field")));
            }
            _ => panic!("Expected Input Select action"),
        }
    }

    #[test_log::test]
    fn test_action_effect_from_vec_action_types() {
        let actions = vec![
            ActionType::hide_by_id("element1"),
            ActionType::show_by_id("element2"),
        ];
        let effect: ActionEffect = actions.into();

        match effect.action {
            ActionType::Multi(inner_actions) => {
                assert_eq!(inner_actions.len(), 2);
            }
            _ => panic!("Expected Multi action"),
        }
    }

    #[test_log::test]
    fn test_action_effect_from_vec_action_effects() {
        let effects = vec![
            ActionEffect {
                action: ActionType::hide_by_id("element1"),
                delay_off: Some(100),
                throttle: None,
                unique: None,
            },
            ActionEffect {
                action: ActionType::show_by_id("element2"),
                delay_off: None,
                throttle: Some(200),
                unique: None,
            },
        ];
        let combined: ActionEffect = effects.into();

        match combined.action {
            ActionType::MultiEffect(inner_effects) => {
                assert_eq!(inner_effects.len(), 2);
                assert_eq!(inner_effects[0].delay_off, Some(100));
                assert_eq!(inner_effects[1].throttle, Some(200));
            }
            _ => panic!("Expected MultiEffect action"),
        }
    }

    #[test_log::test]
    fn test_action_from_action_type() {
        let action_type = ActionType::NoOp;
        let action: Action = action_type.into();

        assert_eq!(action.trigger, ActionTrigger::Immediate);
        assert_eq!(action.effect.action, ActionType::NoOp);
    }

    #[test_log::test]
    fn test_http_event_context_creation() {
        let context = HttpEventContext {
            url: "https://example.com".to_string(),
            method: "GET".to_string(),
            status: Some(200),
            headers: Some(BTreeMap::new()),
            duration_ms: Some(150),
            error: None,
        };

        assert_eq!(context.url, "https://example.com");
        assert_eq!(context.method, "GET");
        assert_eq!(context.status, Some(200));
        assert_eq!(context.duration_ms, Some(150));
        assert_eq!(context.error, None);
    }

    #[test_log::test]
    fn test_http_event_context_with_error() {
        let context = HttpEventContext {
            url: "https://example.com".to_string(),
            method: "POST".to_string(),
            status: None,
            headers: None,
            duration_ms: None,
            error: Some("Network timeout".to_string()),
        };

        assert_eq!(context.error, Some("Network timeout".to_string()));
        assert_eq!(context.status, None);
    }

    #[test_log::test]
    fn test_action_type_visibility_class() {
        let action = ActionType::hide_class("my-class");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::Class(Target::from("my-class")));
                assert_eq!(action, StyleAction::SetVisibility(Visibility::Hidden));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_display_class() {
        let action = ActionType::display_class("my-class");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::Class(Target::from("my-class")));
                assert_eq!(action, StyleAction::SetDisplay(true));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_background_last_child() {
        let action = ActionType::set_background_last_child("blue");

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::LastChild);
                assert_eq!(action, StyleAction::SetBackground(Some("blue".to_string())));
            }
            _ => panic!("Expected Style action"),
        }
    }

    #[test_log::test]
    fn test_action_type_remove_background_last_child() {
        let action = ActionType::remove_background_last_child();

        match action {
            ActionType::Style { target, action } => {
                assert_eq!(target, ElementTarget::LastChild);
                assert_eq!(action, StyleAction::SetBackground(None));
            }
            _ => panic!("Expected Style action"),
        }
    }
}
