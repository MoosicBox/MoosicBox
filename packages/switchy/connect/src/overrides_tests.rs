//! Overrides of route policies and resumable stream configurations.

use std::time::Duration;

use pretty_assertions::assert_eq;

use crate::policy::{MeterSettings, RoutePolicy, RoutePolicyOverrides};

/// Everything of a policy but its criteria (closures do not compare).
fn timing(
    policy: &RoutePolicy,
) -> (
    f64,
    Duration,
    Duration,
    Option<Duration>,
    Duration,
    MeterSettings,
) {
    (
        policy.min_improvement,
        policy.settle,
        policy.interval,
        policy.drain,
        policy.reconnect_window,
        policy.meter,
    )
}

#[test_log::test]
fn no_overrides_keep_the_policy() {
    let overrides = RoutePolicyOverrides::default();
    assert!(overrides.is_empty());
    let policy = overrides.apply(RoutePolicy::default());
    assert_eq!(timing(&policy), timing(&RoutePolicy::default()));
    assert_eq!(
        format!("{:?}", policy.criteria),
        format!("{:?}", RoutePolicy::default().criteria)
    );
    assert_eq!(
        overrides.apply_meter(MeterSettings::default()),
        MeterSettings::default()
    );
}

#[test_log::test]
fn overrides_set_only_what_they_name() {
    let overrides = RoutePolicyOverrides {
        interval: Some(Duration::from_millis(250)),
        plateau_band: Some(0.35),
        ..RoutePolicyOverrides::default()
    };
    assert!(!overrides.is_empty());
    let policy = overrides.apply(RoutePolicy::default());
    let defaults = RoutePolicy::default();
    assert_eq!(policy.interval, Duration::from_millis(250));
    assert!((policy.meter.plateau_band - 0.35).abs() < f64::EPSILON);
    assert_eq!(
        timing(&policy),
        timing(&RoutePolicy {
            interval: Duration::from_millis(250),
            meter: MeterSettings {
                plateau_band: 0.35,
                ..defaults.meter
            },
            ..defaults
        })
    );
}

#[test_log::test]
fn every_override_applies() {
    let overrides = RoutePolicyOverrides {
        interval: Some(Duration::from_millis(100)),
        settle: Some(Duration::ZERO),
        min_improvement: Some(0.5),
        drain: Some(Duration::from_secs(9)),
        reconnect_window: Some(Duration::from_secs(7)),
        plateau_intervals: Some(5),
        plateau_span: Some(2),
        plateau_band: Some(0.1),
        rtt_rise: Some(3.0),
        min_queue_delay: Some(Duration::from_millis(40)),
        min_waiting_rate: Some(1234),
        throttle_hold: Some(Duration::from_secs(2)),
        max_throttle_hold: Some(Duration::from_secs(20)),
    };
    let policy = overrides.apply(RoutePolicy {
        drain: None,
        ..RoutePolicy::default()
    });
    assert_eq!(
        timing(&policy),
        (
            0.5,
            Duration::ZERO,
            Duration::from_millis(100),
            Some(Duration::from_secs(9)),
            Duration::from_secs(7),
            MeterSettings {
                plateau_intervals: 5,
                plateau_span: 2,
                plateau_band: 0.1,
                rtt_rise: 3.0,
                min_queue_delay: Duration::from_millis(40),
                min_waiting_rate: 1234,
                throttle_hold: Duration::from_secs(2),
                max_throttle_hold: Duration::from_secs(20),
            }
        )
    );
}

/// A shorter plateau shortens the span to fit, and a longer hold raises
/// the longest hold, unless either is set too.
#[test_log::test]
fn meter_overrides_keep_dependent_settings_consistent() {
    let defaults = MeterSettings {
        plateau_intervals: 8,
        plateau_span: 4,
        throttle_hold: Duration::from_secs(60),
        max_throttle_hold: Duration::from_secs(600),
        ..MeterSettings::default()
    };
    let meter = RoutePolicyOverrides {
        plateau_intervals: Some(3),
        throttle_hold: Some(Duration::from_secs(3_600)),
        ..RoutePolicyOverrides::default()
    }
    .apply_meter(defaults);
    assert_eq!(meter.plateau_span, 3);
    assert_eq!(meter.max_throttle_hold, Duration::from_secs(3_600));

    let meter = RoutePolicyOverrides {
        plateau_intervals: Some(3),
        plateau_span: Some(1),
        throttle_hold: Some(Duration::from_secs(5)),
        ..RoutePolicyOverrides::default()
    }
    .apply_meter(defaults);
    assert_eq!(meter.plateau_span, 1);
    // A shorter hold leaves the longest alone.
    assert_eq!(meter.max_throttle_hold, Duration::from_secs(600));
}

#[cfg(feature = "serde")]
mod serde_overrides {
    use std::time::Duration;

    use pretty_assertions::assert_eq;

    use crate::policy::RoutePolicyOverrides;

    #[test_log::test]
    fn round_trip_with_durations_in_milliseconds() {
        let overrides = RoutePolicyOverrides {
            interval: Some(Duration::from_millis(250)),
            settle: Some(Duration::ZERO),
            plateau_intervals: Some(3),
            plateau_band: Some(0.3),
            throttle_hold: Some(Duration::from_secs(30)),
            ..RoutePolicyOverrides::default()
        };
        let json = serde_json::to_value(overrides).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "interval_ms": 250,
                "settle_ms": 0,
                "plateau_intervals": 3,
                "plateau_band": 0.3,
                "throttle_hold_ms": 30_000,
            })
        );
        let back: RoutePolicyOverrides = serde_json::from_value(json).unwrap();
        assert_eq!(back, overrides);

        let text = toml::to_string(&overrides).unwrap();
        assert_eq!(
            toml::from_str::<RoutePolicyOverrides>(&text).unwrap(),
            overrides
        );
    }

    #[test_log::test]
    fn every_field_is_optional_and_unknown_ones_are_refused() {
        assert_eq!(
            serde_json::from_str::<RoutePolicyOverrides>("{}").unwrap(),
            RoutePolicyOverrides::default()
        );
        assert_eq!(
            serde_json::to_value(RoutePolicyOverrides::default()).unwrap(),
            serde_json::json!({})
        );
        let parsed: RoutePolicyOverrides = toml::from_str(
            "interval_ms = 250\nsettle_ms = 250\nplateau_intervals = 3\nthrottle_hold_ms = 5000\n\
             min_improvement = 0.5\ndrain_ms = 1\nreconnect_window_ms = 2\nplateau_span = 1\n\
             rtt_rise = 2.5\nmin_queue_delay_ms = 3\nmin_waiting_rate = 4\nmax_throttle_hold_ms = 6000\n\
             plateau_band = 0.2",
        )
        .unwrap();
        assert_eq!(
            parsed,
            RoutePolicyOverrides {
                interval: Some(Duration::from_millis(250)),
                settle: Some(Duration::from_millis(250)),
                min_improvement: Some(0.5),
                drain: Some(Duration::from_millis(1)),
                reconnect_window: Some(Duration::from_millis(2)),
                plateau_intervals: Some(3),
                plateau_span: Some(1),
                plateau_band: Some(0.2),
                rtt_rise: Some(2.5),
                min_queue_delay: Some(Duration::from_millis(3)),
                min_waiting_rate: Some(4),
                throttle_hold: Some(Duration::from_secs(5)),
                max_throttle_hold: Some(Duration::from_secs(6)),
            }
        );
        for wrong in ["bogus = 1", "interval = 250", "interval_ms = -1"] {
            assert!(
                toml::from_str::<RoutePolicyOverrides>(wrong).is_err(),
                "accepted {wrong}"
            );
        }
    }
}

#[cfg(feature = "resume")]
mod resume_overrides {
    use std::time::Duration;

    use pretty_assertions::assert_eq;

    use crate::resume::{KindOverrides, ResumeConfig, ResumeOverrides, StreamKind};

    fn config() -> ResumeConfig {
        ResumeConfig::default()
            .with_tag(*b"TST1")
            .with_kinds(vec![
                StreamKind::new(0, "interactive").with_window(1024),
                StreamKind::new(1, "bulk").with_accept(Some(2)),
            ])
            .with_default_kind(0)
    }

    #[test_log::test]
    fn no_overrides_keep_the_config() {
        let overrides = ResumeOverrides::default();
        assert!(overrides.is_empty());
        assert_eq!(overrides.apply(config()), config());
        // An empty kind entry overrides nothing either.
        let empty = overrides.with_kind("bulk", KindOverrides::default());
        assert!(empty.is_empty());
        assert_eq!(empty.apply(config()), config());
    }

    #[test_log::test]
    fn overrides_set_only_what_they_name_by_kind_name() {
        let overrides = ResumeOverrides {
            resume_window: Some(Duration::from_secs(5)),
            stream_credit: Some(40),
            ..ResumeOverrides::default()
        }
        .with_kind(
            "bulk",
            KindOverrides {
                window: Some(4096),
                accept: None,
            },
        )
        .with_kind(
            "missing",
            KindOverrides {
                accept: Some(1),
                ..KindOverrides::default()
            },
        );
        assert_eq!(overrides.unknown_kinds(&config()), ["missing"]);
        let tuned = overrides.apply(config());
        let mut expected = config()
            .with_resume_window(Duration::from_secs(5))
            .with_stream_credit(Some(40));
        expected.kinds[1].window = 4096;
        assert_eq!(tuned, expected);
        // The wire identity stays.
        assert_eq!(tuned.tag, *b"TST1");
        assert_eq!(tuned.default_kind, 0);
    }

    #[test_log::test]
    fn every_override_applies() {
        let overrides = ResumeOverrides {
            link_budget: Some(1),
            resume_window: Some(Duration::from_millis(2)),
            handshake_timeout: Some(Duration::from_millis(3)),
            stream_credit: Some(4),
            reserved_streams: Some(5),
            kinds: std::collections::BTreeMap::new(),
        }
        .with_kind(
            "interactive",
            KindOverrides {
                window: Some(6),
                accept: Some(7),
            },
        );
        let tuned = overrides.apply(config());
        assert_eq!(
            (
                tuned.link_budget,
                tuned.resume_window,
                tuned.handshake_timeout,
                tuned.stream_credit,
                tuned.reserved_streams,
                tuned.kinds[0].window,
                tuned.kinds[0].accept,
            ),
            (
                1,
                Duration::from_millis(2),
                Duration::from_millis(3),
                Some(4),
                Some(5),
                6,
                Some(7)
            )
        );
        assert_eq!(tuned.kinds[1], config().kinds[1]);
    }

    #[cfg(feature = "serde")]
    #[test_log::test]
    fn round_trip_and_read_from_toml() {
        let overrides = ResumeOverrides {
            link_budget: Some(4 * 1024 * 1024),
            resume_window: Some(Duration::from_secs(10)),
            ..ResumeOverrides::default()
        }
        .with_kind(
            "bulk",
            KindOverrides {
                window: Some(524_288),
                accept: Some(4),
            },
        );
        let json = serde_json::to_value(&overrides).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "link_budget": 4_194_304,
                "resume_window_ms": 10_000,
                "kinds": {"bulk": {"window": 524_288, "accept": 4}},
            })
        );
        assert_eq!(
            serde_json::from_value::<ResumeOverrides>(json).unwrap(),
            overrides
        );
        let parsed: ResumeOverrides = toml::from_str(
            "link_budget = 4194304\nresume_window_ms = 10000\n\n[kinds.bulk]\nwindow = 524288\naccept = 4\n",
        )
        .unwrap();
        assert_eq!(parsed, overrides);
        assert_eq!(
            toml::from_str::<ResumeOverrides>(&toml::to_string(&overrides).unwrap()).unwrap(),
            overrides
        );
        assert_eq!(
            toml::from_str::<ResumeOverrides>("").unwrap(),
            ResumeOverrides::default()
        );
        for wrong in ["tag = 'ABCD'", "[kinds.bulk]\nid = 3"] {
            assert!(
                toml::from_str::<ResumeOverrides>(wrong).is_err(),
                "accepted {wrong}"
            );
        }
    }
}
