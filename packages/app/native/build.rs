use std::process::Command;

fn main() {
    // A build outside a git checkout, such as from a published crate, has no
    // commit to show, so it's left empty rather than failing the build
    let git_hash = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|hash| hash.trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=GIT_HASH={git_hash}");
}
