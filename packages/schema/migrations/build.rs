//! Re-embeds the migrations when they change: `include_dir!` doesn't tell Cargo which
//! files it reads, so a new migration would otherwise be left out of an existing build.

fn main() {
    println!("cargo:rerun-if-changed=server");
    println!("cargo:rerun-if-changed=tunnel");
}
