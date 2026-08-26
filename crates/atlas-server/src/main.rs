//! Atlas node binary (milestones 1.6 + 2.11/2.12 shell).
//!
//! Thin shell over the `atlas-server` library crate: load and validate
//! config (`--config <path>`, defaults ← `atlas.toml` ← `ATLAS_*` env),
//! initialize logging, then serve ATLP on the configured address with the
//! B5 stub executor until the process is terminated (Ctrl-C / SIGINT uses
//! the OS default disposition). Real query execution lands in B10; the
//! library API ([`atlas_server::Server`]) is what tests and the harness
//! embed.

use std::path::PathBuf;

use atlas_server::{
    EchoExecutor, config::Config, listener::Server, logging::init_logging, session::SqlExecutor,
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

    let addr = SocketAddr::new(cfg.bind_addr, cfg.bind_port);
    let executor: SqlExecutor = Box::new(|sql| Ok(EchoExecutor::execute(sql)));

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
        "atlas-server listening (B5 stub executor; real execution lands in B10)"
    );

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
