//! Atlas CLI binary (milestone 2.13, batch B8).
//!
//! Thin shell over the [`atlas_cli`] library: parse arguments
//! ([`atlas_cli::args::Cli`]), connect over the ATLP protocol
//! ([`atlas_cli::client::Connection::connect`], contract C4), then run the
//! reedline REPL until `.quit`/`.exit` or EOF. Failures print in coded
//! `ERROR (domain/subcode): msg` form per contract C5 and exit non-zero.

use atlas_cli::args::Cli;
use atlas_cli::client::Connection;
use atlas_cli::error::Error;
use atlas_cli::repl::{self, ReplConfig};
use clap::Parser;

fn main() {
    let cli = Cli::parse();

    let (_addr, options) = match cli.connect_options() {
        Ok(pair) => pair,
        Err(e) => fail(e),
    };

    let mut conn = match Connection::connect(&options) {
        Ok(conn) => conn,
        Err(e) => fail(e),
    };

    println!(
        "Atlas SQL shell {} -- connected to {} (protocol v{}, server caps {:#010x})",
        env!("CARGO_PKG_VERSION"),
        options.addr,
        conn.negotiated_version(),
        conn.server_capabilities(),
    );
    println!(
        "One statement per submission: end input with ';' to execute; empty Enter discards pending input."
    );
    println!("Dot-commands: .tables  .quit (.exit).");

    if let Err(e) = repl::run(&mut conn, ReplConfig::default()) {
        fail(e);
    }
}

/// Print any failure in its stable coded form and exit non-zero
/// (fail fast, per `CLAUDE.md`).
fn fail(e: Error) -> ! {
    eprintln!("{}", e.display_coded());
    std::process::exit(1);
}
