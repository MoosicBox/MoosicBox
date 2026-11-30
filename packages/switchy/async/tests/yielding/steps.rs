use std::sync::{Arc, Mutex};

/// Records `name` and awaits a ready future, `count` times.
pub async fn steps(log: Arc<Mutex<Vec<String>>>, name: &'static str, count: usize) {
    for i in 0..count {
        record(&log, name, i);
        std::future::ready(()).await;
    }
}

// Named relative to this file, as rustc resolves it, though `inject_yields_mod!` re-emits this
// module from `tests/inject_yields.rs`.
include!("record.rs");
