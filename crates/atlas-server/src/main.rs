//! Atlas node binary (milestones 1.6 + 2.11/2.12 shell; execution wired in
//! B10).
//!
//! Thin shell over the `atlas-server` library crate: load and validate
//! config (`--config <path>`, defaults ← `atlas.toml` ← `ATLAS_*` env),
//! initialize logging, open the node (catalog load + startup reconciliation
//! per ADR-0009, milestone 2.14 session side), then serve ATLP on the
//! configured address with the real parse → resolve → execute → stream
//! path ([`atlas_server::NodeExecutor`]) until the process is terminated
//! (Ctrl-C / SIGINT uses the OS default disposition). The library API is
//! what tests and the harness embed.

use std::path::PathBuf;

use atlas_server::{
    NodeExecutor, config::Config, listener::Server, logging::init_logging, session::SqlExecutor,
};
use std::net::SocketAddr;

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

    // Fail fast before binding: an unreconcilable data dir must not accept
    // sessions (startup reconciliation per ADR-0009).
    let node = match NodeExecutor::open(&cfg.data_dir) {
        Ok(node) => node,
        Err(e) => {
            tracing::error!(error = %e, "failed to open node state");
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let addr = SocketAddr::new(cfg.bind_addr, cfg.bind_port);
    // The executor closure shares the node state with every accepted
    // session; `node` itself may drop after this move of its Arc.
    let executor: SqlExecutor = node.sql_executor();

    let server = match Server::bind(addr, cfg.max_frame_len, cfg.max_chunk_len, executor) {
        Ok(server) => server,
        Err(e) => {
            tracing::error!(error = %e, "failed to start listener");
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    tracing::info!(
        atlas_version = env!("CARGO_PKG_VERSION"),
        addr = %server.local_addr(),
        node_id = %cfg.node_id,
        data_dir = %cfg.data_dir.display(),
        max_frame_len = cfg.max_frame_len,
        max_chunk_len = cfg.max_chunk_len,
        "atlas-server listening (real execution wired; autocommit durability per 2.14)"
    );

    // Keep the node handle alive for the process lifetime (its Arc is shared
    // by every session, so this is belt-and-braces clarity, not necessity).
    std::mem::forget(node);

    // Park forever: sessions run on their own threads and Ctrl-C terminates
    // via the OS default SIGINT disposition. Embedders (harness, tests) drive
    // `Server` directly instead of running this binary.
    loop {
        std::thread::park();
    }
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
