//! Atlas node binary (milestone 1.6 skeleton).
//!
//! Thin shell over the `atlas-server` library crate; prints the node name
//! and version and exits. Real startup — config load (1.10), tracing
//! subscriber (1.11), listener + session loop (2.11/2.12) — lands in
//! B2/B5/B10.

use std::path::PathBuf;

use atlas_server::{config::Config, logging::init_logging};

fn main() {
    let config_path = parse_args_for_config();

    let cfg = match Config::load(config_path.as_deref()) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };

    if let Err(e) = init_logging(&cfg.log) {
        eprintln!("{e}");
        std::process::exit(2);
    }

    tracing::info!(
        atlas_version = env!("CARGO_PKG_VERSION"),
        bind_addr = %cfg.bind_addr,
        bind_port = cfg.bind_port,
        data_dir = %cfg.data_dir.display(),
        node_id = %cfg.node_id,
        peers = ?cfg.peers,
        "atlas-server starting (shell only; listener lands in B5)"
    );
}

fn parse_args_for_config() -> Option<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config" {
            return args.next().map(PathBuf::from);
        }
    }
    None
}
