//! What a call site is (its target, level, location and field names) and whether it is on.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::dispatch;
use crate::level::Level;

/// Whether a call site describes an event or a span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A moment: something happened.
    Event,
    /// A period: events inside it carry its fields.
    Span,
}

/// A call site's static description.
#[derive(Debug)]
pub struct Metadata<'a> {
    name: &'static str,
    target: &'a str,
    level: Level,
    module_path: Option<&'a str>,
    file: Option<&'a str>,
    line: Option<u32>,
    fields: &'a [&'static str],
    kind: Kind,
}

impl<'a> Metadata<'a> {
    /// Describes a call site.
    #[must_use]
    #[allow(clippy::too_many_arguments)] // One per property, as the macros fill them in.
    pub const fn new(
        name: &'static str,
        target: &'a str,
        level: Level,
        module_path: Option<&'a str>,
        file: Option<&'a str>,
        line: Option<u32>,
        fields: &'a [&'static str],
        kind: Kind,
    ) -> Self {
        Self {
            name,
            target,
            level,
            module_path,
            file,
            line,
            fields,
            kind,
        }
    }

    /// The span's name, or `"event <file>:<line>"` for an event.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// What the record is about: the module path unless the call site names another.
    #[must_use]
    pub const fn target(&self) -> &'a str {
        self.target
    }

    /// How important the record is.
    #[must_use]
    pub const fn level(&self) -> Level {
        self.level
    }

    /// The module the call site is in.
    #[must_use]
    pub const fn module_path(&self) -> Option<&'a str> {
        self.module_path
    }

    /// The source file the call site is in.
    #[must_use]
    pub const fn file(&self) -> Option<&'a str> {
        self.file
    }

    /// The line the call site is on.
    #[must_use]
    pub const fn line(&self) -> Option<u32> {
        self.line
    }

    /// The names of the call site's fields, in order (an event's message is `"message"`).
    #[must_use]
    pub const fn fields(&self) -> &'a [&'static str] {
        self.fields
    }

    /// Whether the call site declares a field named `name`.
    #[must_use]
    pub fn has_field(&self, name: &str) -> bool {
        self.fields.contains(&name)
    }

    /// Event or span.
    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// Whether this describes an event.
    #[must_use]
    pub const fn is_event(&self) -> bool {
        matches!(self.kind, Kind::Event)
    }

    /// Whether this describes a span.
    #[must_use]
    pub const fn is_span(&self) -> bool {
        matches!(self.kind, Kind::Span)
    }
}

/// How a subscriber feels about a call site, decided once per call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interest {
    /// Never enabled: the call site does nothing.
    Never,
    /// Ask the subscriber each time ([`Subscriber::enabled`](crate::Subscriber::enabled)).
    Sometimes,
    /// Always enabled.
    Always,
}

impl Interest {
    const fn bits(self) -> u8 {
        match self {
            Self::Never => NEVER,
            Self::Sometimes => SOMETIMES,
            Self::Always => ALWAYS,
        }
    }
}

const UNDECIDED: u8 = 0;
const NEVER: u8 = 1;
const SOMETIMES: u8 = 2;
const ALWAYS: u8 = 3;
const INTEREST: u8 = 3;
/// On [`CALLSITES`], so the call site is reset when the subscriber changes.
const REGISTERED: u8 = 4;

/// Every call site that has decided its interest at least once.
static CALLSITES: Mutex<Vec<&'static Callsite>> = Mutex::new(Vec::new());

/// Makes every call site decide its interest again (the subscriber changed).
pub fn forget_interest() {
    for callsite in CALLSITES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
    {
        callsite.state.store(REGISTERED, Ordering::SeqCst);
    }
}

/// A macro call site: its metadata and the subscriber's cached [`Interest`] in it.
pub struct Callsite {
    metadata: &'static Metadata<'static>,
    /// `REGISTERED` and one of `UNDECIDED`, `NEVER`, `SOMETIMES`, `ALWAYS`.
    state: AtomicU8,
}

impl Callsite {
    /// A call site, undecided.
    #[must_use]
    pub const fn new(metadata: &'static Metadata<'static>) -> Self {
        Self {
            metadata,
            state: AtomicU8::new(UNDECIDED),
        }
    }

    /// The call site's metadata.
    #[must_use]
    pub const fn metadata(&self) -> &'static Metadata<'static> {
        self.metadata
    }

    /// Whether the current subscriber wants this call site's records now.
    #[inline]
    #[must_use]
    pub fn is_enabled(&'static self) -> bool {
        match self.state.load(Ordering::Relaxed) & INTEREST {
            ALWAYS => true,
            NEVER => false,
            SOMETIMES => dispatch::enabled(self.metadata),
            _ => self.decide(),
        }
    }

    #[cold]
    #[inline(never)]
    fn decide(&'static self) -> bool {
        if self.state.load(Ordering::SeqCst) & REGISTERED == 0 {
            let mut callsites = CALLSITES.lock().unwrap_or_else(PoisonError::into_inner);
            if self.state.fetch_or(REGISTERED, Ordering::SeqCst) & REGISTERED == 0 {
                callsites.push(self);
            }
        }
        loop {
            let (generation, interest) = dispatch::interest(self.metadata);
            if let Some(generation) = generation {
                self.state
                    .store(REGISTERED | interest.bits(), Ordering::SeqCst);
                // A subscriber installed meanwhile may have reset the state first.
                if dispatch::generation() != generation {
                    continue;
                }
            }
            return match interest {
                Interest::Never => false,
                Interest::Always => true,
                Interest::Sometimes => dispatch::enabled(self.metadata),
            };
        }
    }
}
