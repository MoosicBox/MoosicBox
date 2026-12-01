//! The events, spans and filters whose output `fixtures/*.txt` pins.
//!
//! Shared word for word by `generate_from_tracing.rs` (where `api` is `tracing` 0.1.44, written
//! by `tracing-subscriber` 0.3.23) and by `tests/fixtures.rs` (where `api` is `switchy_log`):
//! both build as a crate named `fixtures`, so default targets (`fixtures::scenarios`) agree.

use super::api;
use std::fmt;

/// A sink: where one configuration's records go, and how they are written.
pub struct Sink {
    pub name: &'static str,
    pub ansi: bool,
    pub target: bool,
    /// The sink's own level filter, on top of the configuration's directives.
    pub level: Option<&'static str>,
}

/// How the sinks are put together.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// The sinks in a list, the directives over them: `registry().with(vec).with(filter)`.
    Listed,
    /// The directives first, then each sink: `registry().with(filter).with(a).with(b)`.
    Layered,
}

pub struct Config {
    pub name: &'static str,
    pub directives: &'static str,
    pub shape: Shape,
    pub sinks: &'static [Sink],
}

const fn sink(name: &'static str, ansi: bool, target: bool, level: Option<&'static str>) -> Sink {
    Sink {
        name,
        ansi,
        target,
        level,
    }
}

/// The configurations BMUX logs with, and a few around them.
pub const CONFIGS: &[Config] = &[
    Config {
        name: "plain",
        directives: "trace",
        shape: Shape::Listed,
        sinks: &[sink("out", false, true, None)],
    },
    Config {
        name: "ansi",
        directives: "trace",
        shape: Shape::Listed,
        sinks: &[sink("out", true, true, None)],
    },
    Config {
        name: "file-only",
        directives: "fixtures=debug",
        shape: Shape::Listed,
        sinks: &[sink("file", false, false, None)],
    },
    Config {
        name: "file-and-stderr",
        directives: "fixtures=trace",
        shape: Shape::Listed,
        sinks: &[
            sink("file", false, false, None),
            sink("stderr", false, true, Some("warn")),
        ],
    },
    Config {
        name: "file-and-terminal",
        directives: "fixtures=info",
        shape: Shape::Listed,
        sinks: &[
            sink("file", false, false, None),
            sink("stderr", true, true, Some("info")),
        ],
    },
    Config {
        name: "terminal-only",
        directives: "fixtures=debug",
        shape: Shape::Listed,
        sinks: &[sink("stderr", true, true, Some("debug"))],
    },
    Config {
        name: "segmented",
        directives: "fixtures=trace",
        shape: Shape::Layered,
        sinks: &[
            sink("file", false, true, None),
            sink("stderr", true, true, Some("debug")),
        ],
    },
    Config {
        name: "segmented-quiet",
        directives: "fixtures=info",
        shape: Shape::Layered,
        sinks: &[
            sink("file", false, true, None),
            sink("stderr", false, true, Some("warn")),
        ],
    },
];

/// The one plain sink the filter probes write to.
pub const PROBE: Sink = sink("out", false, true, None);

/// Directive strings the filter probe runs under (one plain sink each).
pub const DIRECTIVES: &[&str] = &[
    "",
    "trace",
    "info",
    "INFO",
    "Warn",
    "off",
    "3",
    "0",
    "5",
    "fixtures=info",
    "fixtures=debug,info",
    "fixtures",
    "fixtures=",
    "=info",
    "probe=warn",
    "probe.a=trace,probe=error",
    "probe=error,probe.a=trace",
    "probe.a.deep=off,probe=trace",
    "probe=info,probe=debug",
    "probe::module=debug",
    "probe::=trace",
    " probe=warn ",
    "probe=warn,,error",
    "probe=bogus",
    "probe=warn=info",
    "probe=6",
    "probe=-1",
    "pro=info",
    "bmux=info",
    "probe[{key}]=trace",
    "probe[{key}]=trace,probe=warn",
    "[{other}]=info",
    "[holder]=trace",
    "probe[holder]=trace,warn",
    "[holder{selector=7}]=trace",
    "[holder{selector=8}]=trace",
    "[holder{name=\"wanted\"}]=debug",
    "[holder{name=wanted}]=debug",
    "[holder{flag=true}]=trace",
    "[{selector=7}]=debug",
    "[holder]",
    "probe[",
    "probe]=info",
    "[holder{}]=info",
    "probe[holder{selector}]=trace",
    "probe=info,[holder]=error",
    "!bad=info",
    "probe:x=info",
    "probe-x=info,probe_y=debug",
];

/// An error with a chain of sources, for `record_error`.
#[derive(Debug)]
pub struct Failure {
    message: &'static str,
    source: Option<Box<Self>>,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

/// A value whose `Display` pads, to show it is formatted as written.
pub struct Padded;

impl fmt::Display for Padded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad("padded")
    }
}

/// Every event form: messages, field kinds, sigils, names.
pub fn events() {
    api::info!("plain message");
    api::warn!("formatted {} and {:?}", 1, "two");
    let captured = "inline";
    api::info!("captured {captured} {{braces}}");
    api::error!(
        "control \x1b[31m red \x07 bell \x08 bs \x0c ff \u{85} c1 \x7f del \n newline \t tab"
    );
    api::debug!(
        signed = 42_i64,
        unsigned = 7_u64,
        negative = -3_i32,
        byte = 5_u8,
        size = 9_usize,
        wide = 1_u128 << 100,
        wide_negative = -(1_i128 << 100),
        float = 1.5_f64,
        whole = 2.0_f64,
        single = 0.1_f32,
        tiny = 1e-7_f64,
        huge = 1e21_f64,
        not_a_number = f64::NAN,
        infinite = f64::INFINITY,
        flag = true,
        "numbers and flags"
    );
    api::info!(
        literal = "quoted \"str\" \x1b esc",
        owned = String::from("owned\nline"),
        borrowed = &String::from("borrowed"),
        "strings"
    );
    api::info!(
        shown = %"display \x1b text",
        debugged = ?"debug text",
        nested = ?Some(vec![1, 2]),
        padded = %Padded,
        "sigils"
    );
    let local = 5_u32;
    let other = "x";
    let listed = vec!["a", "b"];
    api::info!(local, %other, ?listed, "shorthand");
    api::info!(a.b = 1, a.b.c = "nested", "dotted names");
    api::info!(r#type = "keyword", "raw name");
    api::info!(present = Some(3), absent = None::<i32>, "options");
    api::info!(empty = api::field::Empty, after = 1, "empty field");
    let failure = Failure {
        message: "outer \x1b failure",
        source: Some(Box::new(Failure {
            message: "middle",
            source: Some(Box::new(Failure {
                message: "root cause",
                source: None,
            })),
        })),
    };
    api::warn!(
        error = &failure as &(dyn std::error::Error + 'static),
        "error value"
    );
    let leaf = Failure {
        message: "leaf",
        source: None,
    };
    api::warn!(
        error = &leaf as &(dyn std::error::Error + 'static),
        "error without sources"
    );
    api::warn!(error = %failure, "error displayed");
    api::warn!(error = ?leaf, "error debugged");
    api::info!(target: "custom.target", "custom target");
    api::info!(target: "custom.target", key = 1, "custom target with fields");
    api::info!(only = 1, fields = "here");
    api::info!(message = "message as a field", after = 2);
    api::event!(api::Level::WARN, "event macro");
    api::event!(target: "custom.event", api::Level::ERROR, key = true, "event macro with target");
    api::trace!("trace level");
    api::debug!("debug level");
    api::info!("info level");
    api::warn!("warn level");
    api::error!("error level");
    api::info!(
        log.target = "looks like log",
        kept = 1,
        "log-prefixed field"
    );
}

/// Spans: nesting, records, scopes the sinks filter, and futures.
pub fn spans() {
    let outer = api::info_span!("outer", id = 1, name = "o");
    let outer_entered = outer.enter();
    api::info!("in outer");
    {
        let inner = api::debug_span!("inner", late = api::field::Empty, z = %"two");
        let _inner_entered = inner.enter();
        api::info!(k = 1, "in inner");
        inner.record("late", 5);
        api::info!("after record");
        inner.record("late", "again");
        api::warn!("after second record");
        api::trace!("trace in inner");
    }
    api::info_span!("no_fields").in_scope(|| api::warn!("in no_fields"));
    api::trace_span!("traced", t = 1).in_scope(|| {
        api::warn!("in traced span");
        api::trace!("trace in traced span");
    });
    let unset = api::info_span!("unset", late = api::field::Empty);
    unset.in_scope(|| {
        api::warn!("before record");
        api::Span::current().record("late", api::field::display("shown"));
        api::warn!("after record");
        api::Span::current().record("late", api::field::debug("debugged"));
        api::warn!("after debug record");
    });
    api::info_span!(target: "elsewhere", "filtered_out", q = 1)
        .in_scope(|| api::warn!("inside a span the directives drop"));
    api::warn_span!("warned", a.b = ?[1, 2], r#type = "t")
        .in_scope(|| api::error!("in warned span"));
    let created_outside = api::info_span!("created_in_outer");
    drop(outer_entered);
    api::info!("outer exited");
    created_outside.in_scope(|| api::info!("parent is where it was created"));
    let reentered = api::info_span!("reentered", n = 1);
    let first = reentered.enter();
    let other = api::info_span!("between");
    let between = other.enter();
    let again = reentered.enter();
    api::info!("re-entered");
    drop(again);
    drop(between);
    drop(first);
    {
        use api::Instrument as _;
        let span = api::info_span!("future", step = 1);
        block_on(
            async {
                api::info!("polled in future");
                Yield(false).await;
                api::info!("polled again");
            }
            .instrument(span),
        );
        api::info!("future done");
    }
    api::error_span!("error_level_span").in_scope(|| {
        api::info_span!("child_of_error").in_scope(|| api::info!("two levels"));
    });
}

/// Events that only some directives let through: targets, levels, fields and spans.
pub fn probe() {
    macro_rules! levels {
        ($target:literal) => {
            api::trace!(target: $target, concat!($target, " trace"));
            api::debug!(target: $target, concat!($target, " debug"));
            api::info!(target: $target, concat!($target, " info"));
            api::warn!(target: $target, concat!($target, " warn"));
            api::error!(target: $target, concat!($target, " error"));
        };
    }
    levels!("probe");
    levels!("probe.a");
    levels!("probe.a.deep");
    levels!("probe::module");
    levels!("probex");
    levels!("pro");
    levels!("bmux_cli::runtime");
    levels!("");
    api::debug!(target: "probe", key = 1, "probe debug with key");
    api::trace!(target: "probe", other = 1, "probe trace with other");
    api::info!("default target info");
    api::debug!("default target debug");
    let holder =
        api::info_span!(target: "probe", "holder", selector = 7, name = "wanted", flag = true);
    holder.in_scope(|| {
        levels!("inside");
        api::debug!(target: "probe", "probe debug inside holder");
    });
    let other =
        api::info_span!(target: "probe", "holder", selector = 8, name = "other", flag = false);
    other.in_scope(|| api::debug!(target: "inside", "inside debug in other holder"));
    let late = api::info_span!(target: "probe", "holder", selector = api::field::Empty);
    late.record("selector", 7);
    late.in_scope(|| api::debug!(target: "inside", "inside debug after late record"));
}

/// Polls a future to completion on this thread.
pub fn block_on<F: std::future::Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}

/// Pending once, then ready.
struct Yield(bool);

impl std::future::Future for Yield {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 {
            std::task::Poll::Ready(())
        } else {
            self.0 = true;
            std::task::Poll::Pending
        }
    }
}
