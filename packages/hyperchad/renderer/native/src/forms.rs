//! Captured form data: what a submission sends and which value events fire.
//!
//! Toolkits own the controls; they report values through these types so routing
//! never depends on a widget library.

use std::sync::Arc;

use hyperchad_transformer::models::Route;

use crate::document::ElementStamp;

/// Selected file data. Deliberately does not implement Debug (names/bytes are private).
#[derive(Clone)]
pub struct FormFile {
    pub name: String,
    pub media_type: Option<String>,
    pub bytes: Arc<[u8]>,
}

/// One successful control value. Never log this type: it can contain passwords.
#[derive(Clone)]
pub enum FormValue {
    Text(String),
    File(FormFile),
}

/// Ordered entry, not a map: empty and repeated names are meaningful.
#[derive(Clone)]
pub struct FormEntry {
    pub name: String,
    pub value: FormValue,
}

/// Complete routing input, captured before any asynchronous work.
/// No HTTP encoding or transport is performed in the widget lane.
#[derive(Clone)]
pub struct FormSubmission {
    pub form: ElementStamp,
    pub submitter: Option<ElementStamp>,
    pub action: Option<String>,
    pub method: Option<String>,
    pub multipart: bool,
    /// The form's own `hx-post`/`hx-get`/... route, with its target and swap.
    pub route: Option<Route>,
    pub entries: Vec<FormEntry>,
}

/// A control's value event, which `hx-trigger="input"` and `"change"` routes fire on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueEvent {
    /// The value changed: every keystroke, toggle, selection or file choice.
    Input,
    /// The value was committed: a text field losing focus (or Enter) with a
    /// different value than it last committed, or any toggle, selection or
    /// file choice.
    Change,
}

impl ValueEvent {
    /// The `hx-trigger` event name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Change => "change",
        }
    }
}
