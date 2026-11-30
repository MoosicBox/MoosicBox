/// Records step `i` of `name`.
fn record(log: &Mutex<Vec<String>>, name: &str, i: usize) {
    log.lock().unwrap().push(format!("{name}{i}"));
}
