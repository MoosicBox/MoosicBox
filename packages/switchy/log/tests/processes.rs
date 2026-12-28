//! Each process of a simulation run logs through a subscriber of its own.

use std::sync::{Arc, Mutex};

use switchy_log::field::Fields;
use switchy_log::{
    Event, Interest, LevelFilter, Metadata, SpanData, Subscriber, set_global_default,
};
use switchy_simulation::process::Process;

/// Counts the records it gets.
struct Count(Arc<Mutex<Vec<&'static str>>>, &'static str);

impl Subscriber for Count {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn interest(&self, _: &Metadata<'_>) -> Interest {
        Interest::Sometimes
    }

    fn max_level(&self) -> LevelFilter {
        LevelFilter::INFO
    }

    fn new_span(&self, _: &SpanData, _: &dyn Fields) {}

    fn record(&self, _: &SpanData, _: &dyn Fields) {}

    fn event(&self, _: &Event<'_>) {
        self.0.lock().unwrap().push(self.1);
    }
}

#[test]
fn processes_install_and_log_through_their_own() {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let process = |serial| {
        Process::new(
            serial,
            7,
            vec!["program".into()],
            "/bin/program".into(),
            "/home/sim".into(),
        )
    };
    let (one, two, silent) = (process(1), process(2), process(3));
    let log = || switchy_log::info!("hello");

    one.enter(|| {
        assert!(set_global_default(Count(Arc::clone(&heard), "one")).is_ok());
        // As in any process, only once.
        assert!(set_global_default(Count(Arc::clone(&heard), "one again")).is_err());
        log();
    });
    two.enter(|| {
        log();
        assert!(set_global_default(Count(Arc::clone(&heard), "two")).is_ok());
        log();
    });
    silent.enter(log);
    log();
    one.enter(log);
    assert_eq!(*heard.lock().unwrap(), ["one", "two", "one"]);

    // The host's gets what processes without one, and it itself, log.
    assert!(set_global_default(Count(Arc::clone(&heard), "host")).is_ok());
    silent.enter(log);
    two.enter(log);
    log();
    assert_eq!(heard.lock().unwrap()[3..], ["host", "two", "host"]);
}
