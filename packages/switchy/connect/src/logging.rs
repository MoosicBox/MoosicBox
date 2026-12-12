//! Logging links' events as structured `switchy_log` records (the
//! `switchy_log` feature).
//!
//! A [`LinkLog`] writes each [`LinkEvent`] at its
//! [`log_level`](LinkEvent::log_level), as an event whose message is the
//! caller's prefix and the event's [`name`](LinkEvent::name)
//! (`myapp.link.switched`), with a `link` field (the link's
//! [`stable_id`](crate::Link::stable_id)) and the event's own fields, the
//! same as its `Display` form shows them: numbers and booleans as such, the
//! rest as text. The target is the caller's too, so its filters and its
//! log's layout stay its own.
//!
//! ```no_run
//! # fn run(link: &switchy_connect::Link) {
//! use switchy_connect::logging::LinkLog;
//!
//! let log = LinkLog::new().with_target("myapp::links").with_prefix("myapp.link");
//! // Log every event the link records, until it closes, on a task of its own.
//! drop(switchy_async::task::spawn(log.follow(link)));
//! # }
//! ```

use std::borrow::Cow;
use std::fmt;
use std::future::Future;

use switchy_log::field::{Field, Fields, Value, Visit};
use switchy_log::{Kind, Level, Metadata};

use crate::describe::FieldValue;
use crate::link::{Link, LinkEvent};

/// The target records have unless [`LinkLog::with_target`] names another.
pub const DEFAULT_TARGET: &str = "switchy_connect::link";

/// The message prefix records have unless [`LinkLog::with_prefix`] names
/// another.
pub const DEFAULT_PREFIX: &str = "link";

/// Where and how links' events are logged: the records' target and the
/// prefix of their messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkLog {
    target: Cow<'static, str>,
    prefix: Cow<'static, str>,
}

impl Default for LinkLog {
    fn default() -> Self {
        Self {
            target: Cow::Borrowed(DEFAULT_TARGET),
            prefix: Cow::Borrowed(DEFAULT_PREFIX),
        }
    }
}

impl LinkLog {
    /// Records under [`DEFAULT_TARGET`], with messages prefixed
    /// [`DEFAULT_PREFIX`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// These records under `target` (also their module path; they have no
    /// file or line).
    #[must_use]
    pub fn with_target(mut self, target: impl Into<Cow<'static, str>>) -> Self {
        self.target = target.into();
        self
    }

    /// These records' messages prefixed `prefix` and a dot (`prefix.switched`);
    /// an empty prefix leaves the event's name alone.
    #[must_use]
    pub fn with_prefix(mut self, prefix: impl Into<Cow<'static, str>>) -> Self {
        self.prefix = prefix.into();
        self
    }

    /// Records' target.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Records' message prefix.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Log `event` of link `link` (its stable id).
    pub fn event(&self, link: u64, event: &LinkEvent) {
        self.emit(event.log_level(), event.name(), link, || event.fields());
    }

    /// Log that a reader of link `link`'s events fell behind and missed
    /// `missed` of them (debug, `events_missed`, with a `missed` field).
    pub fn missed(&self, link: u64, missed: u64) {
        self.emit(log::Level::Debug, "events_missed", link, || {
            vec![("missed", FieldValue::Number(missed))]
        });
    }

    /// Log every event `link` records from now ([`Link::observer`]), and
    /// any it misses ([`Self::missed`]), until it closes: a future to spawn
    /// on whichever task the caller runs such work on.
    pub fn follow(&self, link: &Link) -> impl Future<Output = ()> + Send + 'static {
        let log = self.clone();
        let id = link.stable_id();
        let mut recorded = link.observer().subscribe();
        async move {
            // The record closes once the link closes.
            while let Some(event) = recorded.next().await {
                match event {
                    Ok(observed) => log.event(id, &observed.event),
                    Err(missed) => log.missed(id, missed.count),
                }
            }
        }
    }

    fn emit(
        &self,
        level: log::Level,
        name: &str,
        link: u64,
        fields: impl FnOnce() -> crate::describe::Fields,
    ) {
        let level = match level {
            log::Level::Error => Level::ERROR,
            log::Level::Warn => Level::WARN,
            log::Level::Info => Level::INFO,
            log::Level::Debug => Level::DEBUG,
            log::Level::Trace => Level::TRACE,
        };
        if !switchy_log::level_enabled(level) {
            return;
        }
        let fields = fields();
        let names: Vec<&'static str> = ["message", "link"]
            .into_iter()
            .chain(fields.iter().map(|(name, _)| *name))
            .collect();
        let metadata = Metadata::new(
            "link event",
            &self.target,
            level,
            Some(&self.target),
            None,
            None,
            &names,
            Kind::Event,
        );
        if !switchy_log::dispatch::enabled(&metadata) {
            return;
        }
        let message = Message {
            prefix: &self.prefix,
            name,
        };
        let mut values: Vec<&dyn Value> = Vec::with_capacity(names.len());
        values.push(&message);
        values.push(&link);
        values.extend(fields.iter().map(|(_, value)| value as &dyn Value));
        switchy_log::dispatch::event(&metadata, &Record(&names, &values));
    }
}

/// A record's fields: `names[i]` holds `values[i]`.
struct Record<'a>(&'a [&'static str], &'a [&'a dyn Value]);

impl Fields for Record<'_> {
    fn record(&self, visitor: &mut dyn Visit) {
        for (name, value) in self.0.iter().zip(self.1) {
            value.record(&Field::new(name), visitor);
        }
    }
}

/// `prefix.name`, recorded as a formatted message is.
struct Message<'a> {
    prefix: &'a str,
    name: &'a str,
}

impl fmt::Debug for Message<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.prefix.is_empty() {
            formatter.write_str(self.name)
        } else {
            write!(formatter, "{}.{}", self.prefix, self.name)
        }
    }
}

impl Value for Message<'_> {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        visitor.record_debug(field, self);
    }
}

/// Numbers and booleans as such; text as a `Display` field (`%value`) is.
impl Value for FieldValue {
    fn record(&self, field: &Field, visitor: &mut dyn Visit) {
        match self {
            Self::Number(number) => visitor.record_u64(field, *number),
            Self::Bool(value) => visitor.record_bool(field, *value),
            Self::Text(text) => visitor.record_debug(field, &format_args!("{text}")),
        }
    }
}
