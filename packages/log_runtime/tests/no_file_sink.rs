#![cfg(feature = "init")]

use moosicbox_log_runtime::LogRuntimePaths;
use moosicbox_log_runtime::init::{InitConfig, init};
use std::fs;

// Separate test executable: initialization installs a process-global subscriber.
#[test]
fn init_without_file_sink_never_touches_the_runtime_directories() {
    let dir = tempfile::tempdir().unwrap();
    // A file where a parent directory would have to be: the directories can't be
    // created, like on Android where the app's working directory is the read-only `/`.
    let blocker = dir.path().join("blocker");
    fs::write(&blocker, b"").unwrap();
    let paths = LogRuntimePaths {
        state_dir: blocker.join("state"),
        log_dir: blocker.join("state").join("logs"),
    };
    let mut cfg = InitConfig::new(&paths);
    cfg.sinks.stderr = false;
    cfg.env_filter = Some("info".into());

    let handle = init(cfg).unwrap();
    tracing::info!("written nowhere");
    drop(handle);

    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    assert!(blocker.is_file());
}
