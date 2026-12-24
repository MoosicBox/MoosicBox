//! Selects the backend from the enabled features, in this order of precedence:
//!
//! 1. `simulator`: over everything (simulations stay deterministic whatever else is linked).
//! 2. `tokio`: a build where something still needs Tokio's runtime runs on it.
//! 3. `injected`: an image with no runtime of its own (a plugin loaded as a dynamic library)
//!    runs on the executor its host installs (`switchy_async::injected::install`), even when
//!    `native` is enabled too (crates enable `native` as their floor).
//! 4. `native`: switchy's own runtime.
//!
//! With none of them, `sync` is still there, less the channels whose timed receives need a clock
//! (`mpsc` and `mpmc`): its primitives only use wakers. So a library that needs a lock selects no
//! backend, which stays the application's choice.
//!
//! So Tokio hosts and simulations are unchanged by a dependency that enables `injected`, but a
//! host on `native` is not: if a crate it links enables `injected` (directly, or by feature
//! unification with a package built in the same cargo invocation, which shares one build of
//! this crate), it runs on the injected backend too, where nothing installs an executor.
//! Building its runtime then fails (`Builder::build` returns an error saying so), and spawning,
//! sleeping or reading the clock panics, naming `switchy_async::injected::install`. Build such a
//! host in a cargo invocation of its own, without packages that enable `injected`.

fn feature(name: &str) -> bool {
    std::env::var_os(format!(
        "CARGO_FEATURE_{}",
        name.to_uppercase().replace('-', "_")
    ))
    .is_some()
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(switchy_injected)");
    println!("cargo::rustc-check-cfg=cfg(switchy_native)");
    println!("cargo::rustc-check-cfg=cfg(switchy_owned)");
    println!("cargo::rustc-check-cfg=cfg(switchy_tokio)");
    let simulator = feature("simulator");
    let tokio = feature("tokio") && !simulator;
    let injected = feature("injected") && !tokio && !simulator;
    let native = feature("native") && !injected && !tokio && !simulator;
    if injected {
        println!("cargo::rustc-cfg=switchy_injected");
    }
    if native {
        println!("cargo::rustc-cfg=switchy_native");
    }
    // Under the simulator (or the injected backend) with `native` too, the native sockets,
    // processes and signals are still built, so code that links (but never runs) them compiles,
    // as with Tokio's. Outside a native runtime they fail with "no reactor running".
    println!("cargo::rustc-check-cfg=cfg(switchy_native_built)");
    if feature("native") && !tokio {
        println!("cargo::rustc-cfg=switchy_native_built");
    }
    if tokio {
        println!("cargo::rustc-cfg=switchy_tokio");
    }
    if simulator || native || injected {
        println!("cargo::rustc-cfg=switchy_owned");
    }
    println!("cargo::rustc-check-cfg=cfg(switchy_sync_only)");
    if feature("sync") && !(simulator || tokio || injected || native) {
        println!("cargo::rustc-cfg=switchy_sync_only");
    }
}
