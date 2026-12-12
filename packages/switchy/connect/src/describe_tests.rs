//! The text routes, decisions, events and reports show as, and logging
//! links' events.

use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_p2p::{CloseReason, Details, RouteInfo, RouteKind};

use crate::link::{LinkEvent, LinkRoute};
use crate::observe::{
    CriterionScore, DecisionOutcome, ResumableKindReport, ResumableReport, RouteDecision,
    ScoredRoute, SwitchReason, ThrottleEvidence, ThrottleSource,
};

fn route(id: u32, backend: &str, kind: RouteKind, remote: &str) -> LinkRoute {
    let info = RouteInfo {
        kind,
        remote: remote.to_string(),
        rtt: None,
        selected: true,
        stats: None,
        details: Details::new(),
    };
    LinkRoute {
        id,
        backend: backend.to_string(),
        route: info.clone(),
        paths: vec![info],
        current: false,
        draining: false,
        throughput: None,
        throttled: false,
    }
}

fn relayed(url: &str) -> RouteKind {
    RouteKind::Relayed {
        relay: url.to_string(),
    }
}

#[test_log::test]
fn routes_show_backend_kind_and_remote() {
    let relay = route(
        1,
        "relays",
        relayed("https://r.example/"),
        "https://r.example/",
    );
    assert_eq!(relay.kind_label(), "relay");
    assert_eq!(relay.to_string(), "relays relay https://r.example/");
    let direct = route(2, "lan", RouteKind::Direct, "192.0.2.7:7443");
    assert_eq!(direct.kind_label(), "direct");
    assert_eq!(direct.to_string(), "lan direct 192.0.2.7:7443");
    let other = route(
        3,
        "pipes",
        RouteKind::Other {
            kind: "unix".to_string(),
        },
        "/run/app.sock",
    );
    assert_eq!(other.kind_label(), "other");
    assert_eq!(other.to_string(), "pipes unix /run/app.sock");
}

#[test_log::test]
fn the_alternate_form_adds_rtt_and_state() {
    let mut relay = route(
        1,
        "relays",
        relayed("https://r.example/"),
        "https://r.example/",
    );
    assert_eq!(format!("{relay:#}"), "relays relay https://r.example/");
    relay.route.rtt = Some(Duration::from_millis(41));
    relay.current = true;
    relay.draining = true;
    relay.throttled = true;
    assert_eq!(
        format!("{relay:#}"),
        "relays relay https://r.example/ rtt 41ms (current) (draining) (throttled)"
    );
}

/// Names a peer chose reach the text with their control characters escaped.
#[test_log::test]
fn peer_chosen_names_are_escaped() {
    let evil = route(
        1,
        "evil\u{1b}]0;owned\u{7}",
        RouteKind::Other {
            kind: "x\u{9b}".to_string(),
        },
        "r\u{1b}[2J",
    );
    let text = evil.to_string();
    assert!(!text.chars().any(char::is_control), "{text:?}");
    assert_eq!(text, "evil\\u{1b}]0;owned\\u{7} x\\u{9b} r\\u{1b}[2J");
}

fn decision(outcome: DecisionOutcome) -> RouteDecision {
    let scored = |route: u32, backend: &str, total: f64| ScoredRoute {
        route,
        backend: backend.to_string(),
        kind: RouteKind::Direct,
        rtt: None,
        throughput: None,
        throttled: false,
        total,
        breakdown: vec![CriterionScore {
            criterion: "latency".to_string(),
            weight: 1.0,
            score: total,
        }],
    };
    RouteDecision {
        at: std::time::SystemTime::UNIX_EPOCH,
        candidates: vec![scored(2, "relays", 5.5), scored(1, "l\u{1b}n", 1.25)],
        current: Some(1),
        best: Some(2),
        chosen: Some(2),
        outcome,
    }
}

#[test_log::test]
fn scores_list_each_candidate_best_first() {
    let decision = decision(DecisionOutcome::Keep);
    assert_eq!(
        decision.scores().to_string(),
        "relays#2=5.500 l\\u{1b}n#1=1.250"
    );
    let none = RouteDecision {
        candidates: Vec::new(),
        ..decision
    };
    assert_eq!(none.scores().to_string(), "");
}

#[test_log::test]
fn resumable_reports_show_each_kind_and_the_budget() {
    let report = ResumableReport {
        buffered: 4096,
        budget: 8_388_608,
        kinds: vec![
            ResumableKindReport {
                id: 0,
                kind: "session".to_string(),
                open: 3,
                opened: 3,
                bytes_sent: 120,
                bytes_received: 4500,
                buffered: 4000,
                held_back: 1,
            },
            ResumableKindReport {
                id: 1,
                kind: "forward".to_string(),
                open: 1,
                opened: 7,
                bytes_sent: 900,
                bytes_received: 31,
                buffered: 96,
                held_back: 0,
            },
        ],
    };
    assert_eq!(
        report.to_string(),
        "session 3 open (3 opened), 120 B sent, 4500 B received; \
         forward 1 open (7 opened), 900 B sent, 31 B received; \
         4096 B unacknowledged of 8388608 B"
    );
    assert_eq!(
        format!("{report:#}"),
        "session 3 open (3 opened), 120 B sent, 4500 B received, 4000 B unacknowledged, 1 held back; \
         forward 1 open (7 opened), 900 B sent, 31 B received, 96 B unacknowledged, 0 held back; \
         4096 B unacknowledged of 8388608 B"
    );
    assert_eq!(
        ResumableReport::default().to_string(),
        "0 B unacknowledged of 0 B"
    );
}

/// One of each event, with what its `Display` form says and its level.
#[allow(clippy::too_many_lines)] // One entry per event.
fn events() -> Vec<(LinkEvent, log::Level, &'static str)> {
    let relay = route(
        1,
        "relays",
        relayed("https://r.example/"),
        "https://r.example/",
    );
    let direct = route(2, "lan", RouteKind::Direct, "192.0.2.7:7443");
    vec![
        (
            LinkEvent::Switched {
                from: None,
                to: relay.clone(),
                reason: SwitchReason::First,
            },
            log::Level::Info,
            "switched from=none to=relays relay https://r.example/ reason=First",
        ),
        (
            LinkEvent::Switched {
                from: Some(relay.clone()),
                to: direct.clone(),
                reason: SwitchReason::Better,
            },
            log::Level::Info,
            "switched from=relays relay https://r.example/ to=lan direct 192.0.2.7:7443 reason=Better",
        ),
        (
            LinkEvent::RouteDraining {
                route: relay.clone(),
            },
            log::Level::Trace,
            "route_draining route=relays relay https://r.example/",
        ),
        (
            LinkEvent::RouteClosed {
                route: relay,
                reason: CloseReason::TimedOut,
            },
            log::Level::Info,
            "route_closed route=relays relay https://r.example/ reason=timed out",
        ),
        (
            LinkEvent::Closed {
                reason: CloseReason::TimedOut,
            },
            log::Level::Info,
            "closed reason=timed out",
        ),
        (
            LinkEvent::RouteRefused {
                backend: "lan".to_string(),
                route: 4,
                reason: "already has a route".to_string(),
            },
            log::Level::Info,
            "route_refused backend=lan reason=already has a route",
        ),
        (
            LinkEvent::RouteAdded {
                route: direct,
                standby: true,
            },
            log::Level::Debug,
            "route_added route=lan direct 192.0.2.7:7443 standby=true",
        ),
        (
            LinkEvent::Decided {
                decision: decision(DecisionOutcome::Keep),
            },
            log::Level::Debug,
            "decided outcome=Keep chosen=Some(2) scores=relays#2=5.500 l\\u{1b}n#1=1.250",
        ),
        (
            LinkEvent::PeerDecided {
                decision: decision(DecisionOutcome::Switch {
                    reason: SwitchReason::Throttled,
                }),
            },
            log::Level::Info,
            "peer_decided outcome=Switch { reason: Throttled } from=Some(1) to=Some(2) \
             scores=relays#2=5.500 l\\u{1b}n#1=1.250",
        ),
        (
            LinkEvent::PeerDecided {
                decision: decision(DecisionOutcome::Keep),
            },
            log::Level::Debug,
            "peer_decided outcome=Keep chosen=Some(2) scores=relays#2=5.500 l\\u{1b}n#1=1.250",
        ),
        (
            LinkEvent::Throttled {
                route: 1,
                evidence: ThrottleEvidence {
                    source: ThrottleSource::Local,
                    rates: vec![16_000, 16_100],
                    rtt: Some(Duration::from_millis(400)),
                    min_rtt: Some(Duration::from_millis(2)),
                    hold: Duration::from_secs(5),
                    strikes: 1,
                },
            },
            log::Level::Info,
            "throttled route=1 evidence=ThrottleEvidence { source: Local, rates: [16000, 16100], \
             rtt: Some(400ms), min_rtt: Some(2ms), hold: 5s, strikes: 1 }",
        ),
        (
            LinkEvent::Unthrottled {
                route: 1,
                source: ThrottleSource::Peer,
            },
            log::Level::Info,
            "unthrottled route=1 source=Peer",
        ),
        (
            LinkEvent::Reconnecting { attempt: 9 },
            log::Level::Trace,
            "reconnecting attempt=9",
        ),
    ]
}

#[test_log::test]
fn events_show_their_name_and_fields_at_their_level() {
    for (event, level, text) in events() {
        assert_eq!(event.to_string(), text);
        assert_eq!(event.log_level(), level, "{text}");
    }
}

/// An event's name is its serialized `type`.
#[cfg(feature = "serde")]
#[test_log::test]
fn event_names_are_their_serialized_types() {
    for (event, ..) in events() {
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], event.name());
    }
}

/// Reports from versions without some of the resumable fields still read.
#[cfg(feature = "serde")]
#[test_log::test]
fn resumable_reports_missing_fields_read_as_zero() {
    let report: ResumableReport = serde_json::from_value(serde_json::json!({
        "budget": 10,
        "kinds": [{"kind": "session", "open": 1}],
    }))
    .unwrap();
    assert_eq!(
        report,
        ResumableReport {
            buffered: 0,
            budget: 10,
            kinds: vec![ResumableKindReport {
                kind: "session".to_string(),
                open: 1,
                ..ResumableKindReport::default()
            }],
        }
    );
}

#[cfg(feature = "switchy_log")]
mod logging {
    use std::fmt::{self, Write as _};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use pretty_assertions::assert_eq;
    use switchy_log::field::{Field, Fields, Visit};
    use switchy_log::span::SpanData;
    use switchy_log::{Event, Interest, LevelFilter, Metadata, Subscriber};

    use crate::link_tests::{connect, pair};
    use crate::logging::{DEFAULT_PREFIX, DEFAULT_TARGET, LinkLog};
    use crate::policy::RoutePolicy;
    use crate::test_backend::{Clock, RouteSpec};

    /// Each record as `LEVEL target: name=kind:value ...`, the kinds
    /// telling numbers, booleans and text apart.
    #[derive(Clone, Default)]
    struct Capture {
        lines: Arc<Mutex<Vec<String>>>,
        max: Option<LevelFilter>,
    }

    struct Line(String);

    impl Line {
        fn push(&mut self, field: &Field, kind: &str, value: &dyn fmt::Display) {
            let _ = write!(self.0, " {field}={kind}:{value}");
        }
    }

    impl Visit for Line {
        fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
            self.push(field, "text", &format!("{value:?}"));
        }
        fn record_u64(&mut self, field: &Field, value: u64) {
            self.push(field, "u64", &value);
        }
        fn record_bool(&mut self, field: &Field, value: bool) {
            self.push(field, "bool", &value);
        }
    }

    impl Subscriber for Capture {
        fn interest(&self, _: &Metadata<'_>) -> Interest {
            Interest::Sometimes
        }
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            self.max.is_none_or(|max| max.admits(metadata.level()))
        }
        fn max_level(&self) -> LevelFilter {
            self.max.unwrap_or(LevelFilter::TRACE)
        }
        fn event(&self, event: &Event<'_>) {
            let metadata = event.metadata();
            let mut line = Line(format!("{} {}:", metadata.level(), metadata.target()));
            event.fields().record(&mut line);
            assert_eq!(metadata.module_path(), Some(metadata.target()));
            self.lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(line.0);
        }
        fn new_span(&self, _: &SpanData, _: &dyn Fields) {}
        fn record(&self, _: &SpanData, _: &dyn Fields) {}
    }

    fn capture(max: Option<LevelFilter>, log: impl FnOnce()) -> Vec<String> {
        let capture = Capture {
            max,
            ..Capture::default()
        };
        let lines = capture.lines.clone();
        switchy_log::with_default(capture, log);
        lines.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    #[test_log::test]
    fn records_have_the_callers_target_prefix_and_typed_fields() {
        let events = super::events();
        let log = LinkLog::new()
            .with_target("app::links")
            .with_prefix("app.link");
        assert_eq!((log.target(), log.prefix()), ("app::links", "app.link"));
        let lines = capture(None, || {
            for (event, ..) in &events {
                log.event(7, event);
            }
            log.missed(7, 3);
        });
        let relay = "relays relay https://r.example/";
        let scores = "relays#2=5.500 l\\u{1b}n#1=1.250";
        assert_eq!(
            lines,
            [
                format!(
                    "INFO app::links: message=text:app.link.switched link=u64:7 from=text:none to=text:{relay} reason=text:First"
                ),
                format!(
                    "INFO app::links: message=text:app.link.switched link=u64:7 from=text:{relay} to=text:lan direct 192.0.2.7:7443 reason=text:Better"
                ),
                format!("TRACE app::links: message=text:app.link.route_draining link=u64:7 route=text:{relay}"),
                format!(
                    "INFO app::links: message=text:app.link.route_closed link=u64:7 route=text:{relay} reason=text:timed out"
                ),
                "INFO app::links: message=text:app.link.closed link=u64:7 reason=text:timed out".to_owned(),
                "INFO app::links: message=text:app.link.route_refused link=u64:7 backend=text:lan reason=text:already has a route".to_owned(),
                "DEBUG app::links: message=text:app.link.route_added link=u64:7 route=text:lan direct 192.0.2.7:7443 standby=bool:true".to_owned(),
                format!(
                    "DEBUG app::links: message=text:app.link.decided link=u64:7 outcome=text:Keep chosen=text:Some(2) scores=text:{scores}"
                ),
                format!(
                    "INFO app::links: message=text:app.link.peer_decided link=u64:7 outcome=text:Switch {{ reason: Throttled }} from=text:Some(1) to=text:Some(2) scores=text:{scores}"
                ),
                format!(
                    "DEBUG app::links: message=text:app.link.peer_decided link=u64:7 outcome=text:Keep chosen=text:Some(2) scores=text:{scores}"
                ),
                "INFO app::links: message=text:app.link.throttled link=u64:7 route=u64:1 evidence=text:ThrottleEvidence { source: Local, rates: [16000, 16100], rtt: Some(400ms), min_rtt: Some(2ms), hold: 5s, strikes: 1 }".to_owned(),
                "INFO app::links: message=text:app.link.unthrottled link=u64:7 route=u64:1 source=text:Peer".to_owned(),
                "TRACE app::links: message=text:app.link.reconnecting link=u64:7 attempt=u64:9".to_owned(),
                "DEBUG app::links: message=text:app.link.events_missed link=u64:7 missed=u64:3".to_owned(),
            ]
        );
    }

    #[test_log::test]
    fn defaults_and_an_empty_prefix() {
        let closed = crate::link::LinkEvent::Closed {
            reason: switchy_p2p::CloseReason::TimedOut,
        };
        let lines = capture(None, || {
            LinkLog::new().event(1, &closed);
            LinkLog::new().with_prefix("").event(2, &closed);
        });
        assert_eq!(
            lines,
            [
                format!(
                    "INFO {DEFAULT_TARGET}: message=text:{DEFAULT_PREFIX}.closed link=u64:1 reason=text:timed out"
                ),
                format!(
                    "INFO {DEFAULT_TARGET}: message=text:closed link=u64:2 reason=text:timed out"
                ),
            ]
        );
    }

    /// The target of [`follow_logs_a_links_events_until_it_closes`]'s records.
    const TARGET: &str = "switchy_connect::describe_tests::follow";

    /// The process's subscriber, keeping the records of `target` only (the
    /// simulator may poll a test's tasks on other threads, which a scoped
    /// subscriber would not see).
    struct Global {
        target: &'static str,
        capture: Capture,
    }

    impl Subscriber for Global {
        fn interest(&self, _: &Metadata<'_>) -> Interest {
            Interest::Sometimes
        }
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            metadata.target() == self.target
        }
        fn max_level(&self) -> LevelFilter {
            LevelFilter::TRACE
        }
        fn event(&self, event: &Event<'_>) {
            self.capture.event(event);
        }
        fn new_span(&self, _: &SpanData, _: &dyn Fields) {}
        fn record(&self, _: &SpanData, _: &dyn Fields) {}
    }

    #[test_log::test(switchy_async::test)]
    async fn follow_logs_a_links_events_until_it_closes() {
        let capture = Capture::default();
        let lines = capture.lines.clone();
        switchy_log::set_global_default(Global {
            target: TARGET,
            capture,
        })
        .expect("only this test installs a global subscriber");

        let _clock = Clock::drive();
        let (a, b) = pair(
            &[("direct", RouteSpec::direct(20))],
            &RoutePolicy::default(),
            &[],
        );
        let (link, _accepted) = connect(&a, &b).await;
        let id = link.stable_id();
        let following =
            switchy_async::task::spawn(LinkLog::new().with_target(TARGET).follow(&link));
        link.close(0, b"done");
        switchy_async::time::timeout(Duration::from_secs(5), following)
            .await
            .expect("follow ends once the link closes")
            .expect("follow runs");
        let lines = lines.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert!(
            lines.iter().any(|line| line.starts_with(&format!(
                "INFO {TARGET}: message=text:link.closed link=u64:{id} reason=text:"
            ))),
            "{lines:#?}"
        );
    }

    /// Records the subscriber does not want are not written.
    #[test_log::test]
    fn records_below_the_subscribers_level_are_left_out() {
        let lines = capture(Some(LevelFilter::INFO), || {
            for (event, ..) in super::events() {
                LinkLog::new().event(1, &event);
            }
            LinkLog::new().missed(1, 1);
        });
        assert_eq!(lines.len(), 8, "{lines:#?}");
        assert!(
            lines.iter().all(|line| line.starts_with("INFO ")),
            "{lines:#?}"
        );
    }
}
