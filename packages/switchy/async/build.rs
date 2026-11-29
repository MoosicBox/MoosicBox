//! Selects the backend from the enabled features: the simulator over everything, then Tokio
//! (a build where something still needs Tokio's runtime runs on it), then the native runtime.

fn feature(name: &str) -> bool {
    std::env::var_os(format!(
        "CARGO_FEATURE_{}",
        name.to_uppercase().replace('-', "_")
    ))
    .is_some()
}

fn main() {
    println!("cargo::rustc-check-cfg=cfg(switchy_native)");
    println!("cargo::rustc-check-cfg=cfg(switchy_owned)");
    println!("cargo::rustc-check-cfg=cfg(switchy_tokio)");
    let simulator = feature("simulator");
    let tokio = feature("tokio") && !simulator;
    let native = feature("native") && !tokio && !simulator;
    if native {
        println!("cargo::rustc-cfg=switchy_native");
    }
    if tokio {
        println!("cargo::rustc-cfg=switchy_tokio");
    }
    if simulator || native {
        println!("cargo::rustc-cfg=switchy_owned");
    }
}
