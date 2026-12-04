use std::process::Command;

fn main() {
    // `MOOSICBOX_GIT_HASH` names the commit instead, for builds that must not
    // depend on it, such as the visual tests' screenshots of Settings
    println!("cargo:rerun-if-env-changed=MOOSICBOX_GIT_HASH");
    // Declaring any rerun condition replaces Cargo's default of rerunning
    // when the package changes, so state it too
    println!("cargo:rerun-if-changed=.");

    // A build outside a git checkout, such as from a published crate, has no
    // commit to show, so it's left empty rather than failing the build
    let git_hash = std::env::var("MOOSICBOX_GIT_HASH").ok().unwrap_or_else(|| {
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|hash| hash.trim().to_string())
            .unwrap_or_default()
    });
    println!("cargo:rustc-env=GIT_HASH={git_hash}");
}
