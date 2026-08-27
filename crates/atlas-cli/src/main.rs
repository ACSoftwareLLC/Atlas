//! Atlas CLI binary (milestone 2.13, batch B8; batch mode in B11).
//!
//! Thin shell over the [`atlas_cli`] library: parse arguments
//! ([`atlas_cli::args::Cli`]), connect over the ATLP protocol
//! ([`atlas_cli::client::Connection::connect`], contract C4), then either:
//!
//! - **interactive**: stdin is a terminal → the reedline REPL until
//!   `.quit`/`.exit` or EOF (milestone 2.13, batch B8); or
//! - **batch**: stdin is *not* a terminal (pipe/file, the psql/sqlite3
//!   convention, batch B11) → [`atlas_cli::repl::run_batch`] consumes the
//!   script line by line through the same plan/execute seam, with no line
//!   editor. The first failing statement stops the script and the process
//!   exits non-zero, so `atlas --port N < script.sql` composes in pipes.
//!
//! Failures print in coded `ERROR (domain/subcode): msg` form per contract
//! C5 and exit non-zero.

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

    if stdin_is_interactive() {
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
    } else {
        // Batch mode (B11): no banner, no editor, no history — just the
        // script's own output, so it can be piped or diffed verbatim.
        if let Err(e) = repl::run_batch(
            &mut conn,
            &mut std::io::stdin().lock(),
            &mut std::io::stdout().lock(),
        ) {
            fail(e);
        }
    }
}

/// True when stdin is attached to a terminal, deciding interactive vs.
/// batch mode (psql/sqlite3 convention, B11).
///
/// [`IsTerminal`](std::io::IsTerminal) is the std-native probe (stable
/// since 1.70): no libc binding, no unsafe — the workspace forbids `unsafe_code`, which rules
/// out a raw `isatty(3)` declaration. Non-terminal stdin (pipe, file,
/// here-string) selects batch mode.
fn stdin_is_interactive() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

/// Print any failure in its stable coded form and exit non-zero
/// (fail fast, per `CLAUDE.md`).
fn fail(e: Error) -> ! {
    eprintln!("{}", e.display_coded());
    std::process::exit(1);
}
