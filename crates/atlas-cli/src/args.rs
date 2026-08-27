//! Command-line arguments for the `atlas` binary (milestone 2.13, batch B8).
//!
//! Defaults follow the server's posture ([ADR-0008](../../../docs/adr/0008-protocol-completions.md)
//! §5): loopback target, plus a provisional client-side default port
//! ([`DEFAULT_PORT`]) — the server itself still binds `bind_port = 0`
//! (ephemeral) by default per B2 config, so a real deployment names its port
//! on one side or the other explicitly.
//!
//! **Port 0 does not apply client-side:** it is the *server-side* ephemeral
//! convention (milestone 1.10). The client needs a concrete destination, so
//! clap's value parser rejects `--port 0` at parse time.

use crate::client::ConnectOptions;
use crate::error::{Error, Result};
use clap::Parser;
use std::net::{SocketAddr, ToSocketAddrs};

/// Provisional client-side default TCP port (B8).
///
/// Nothing upstream pins an Atlas well-known port yet; when the server-side
/// default stops being ephemeral this constant should move to shared config.
pub const DEFAULT_PORT: u16 = 4529;

/// Default connect host: loopback per ADR-0008 §5.
pub const DEFAULT_HOST: &str = "127.0.0.1";

/// Arguments accepted by the `atlas` SQL shell binary.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "atlas",
    version,
    about = "Atlas SQL shell — connect to a node, run statements, render results",
    long_about = "Atlas SQL shell (v0, batch B8 / milestone 2.13).\n\n\
        Connects over the ATLP wire protocol and runs one statement per \
        submission: input accumulates until a line ends with ';' (a bare \
        Enter on an empty line discards pending input). Dot-commands: \
        .tables lists tables, .quit / .exit leave the shell."
)]
pub struct Cli {
    /// Host to connect to (loopback by default per ADR-0008 §5). Accepts
    /// hostnames, resolved via the system resolver.
    #[arg(long, default_value = DEFAULT_HOST)]
    pub host: String,

    /// TCP port of the Atlas node. Port 0 is rejected here — it is the
    /// server-side ephemeral-bind convention and never a valid client
    /// destination.
    #[arg(
        long,
        default_value_t = DEFAULT_PORT,
        value_parser = clap::value_parser!(u16).range(1..)
    )]
    pub port: u16,
}

impl Cli {
    /// Resolve the arguments into protocol connect options.
    ///
    /// Fails with [`Error::ConnectionFailed`] when the host cannot be
    /// resolved to any socket address.
    pub fn connect_options(&self) -> Result<(SocketAddr, ConnectOptions)> {
        let resolved = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|e| Error::ConnectionFailed(format!("cannot resolve {}: {e}", self.host)))?
            .next()
            .ok_or_else(|| {
                Error::ConnectionFailed(format!("{} resolves to no addresses", self.host))
            })?;
        Ok((resolved, ConnectOptions::v1(resolved)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loopback + [`DEFAULT_PORT`] are the documented defaults.
    #[test]
    fn defaults_are_loopback_and_provisional_port() {
        let cli = Cli::parse_from(["atlas"]);
        assert_eq!(cli.host, DEFAULT_HOST);
        assert_eq!(cli.port, DEFAULT_PORT);
    }

    /// Explicit --host/--port override both defaults.
    #[test]
    fn overrides_replace_defaults() {
        let cli = Cli::parse_from(["atlas", "--host", "db.example.internal", "--port", "7001"]);
        assert_eq!(cli.host, "db.example.internal");
        assert_eq!(cli.port, 7001);
    }

    /// Port 0 is a server-side convention only; clap rejects it at parse
    /// time before any connection attempt.
    #[test]
    fn zero_port_fails_at_parse_time() {
        let result = Cli::try_parse_from(["atlas", "--port", "0"]);
        assert!(result.is_err(), "--port 0 must be rejected");
    }

    #[test]
    fn connect_options_resolve_loopback() {
        let cli = Cli::parse_from(["atlas", "--port", "4529"]);
        let (addr, _opts) = cli.connect_options().unwrap();
        assert_eq!(addr.to_string(), "127.0.0.1:4529");
    }
}
