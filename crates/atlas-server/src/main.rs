//! Atlas node binary (milestone 1.6 skeleton).
//!
//! Thin shell over the `atlas-server` library crate; prints the node name
//! and version and exits. Real startup — config load (1.10), tracing
//! subscriber (1.11), listener + session loop (2.11/2.12) — lands in
//! B2/B5/B10.

fn main() {
    println!("{} {}", atlas_server::NAME, env!("CARGO_PKG_VERSION"));
}
