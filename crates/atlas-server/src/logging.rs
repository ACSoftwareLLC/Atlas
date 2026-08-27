//! Tracing/logging initialization (milestone 1.11).

use crate::{Error, Result, config::LogConfig};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

/// Initialize the process-wide tracing subscriber (milestone 1.11).
///
/// Supports plain-text or JSON logs and per-module filtering via
/// `tracing_subscriber::EnvFilter` directives.
pub fn init_logging(cfg: &LogConfig) -> Result<()> {
    let mut filter = EnvFilter::builder()
        .parse(&cfg.level)
        .map_err(|e| Error::Config(format!("log.level is invalid: {e}")))?;

    for (module, level) in &cfg.modules {
        let directive = format!("{module}={level}");
        filter = filter.add_directive(directive.parse().map_err(|e| {
            Error::Config(format!("log.modules entry '{directive}' is invalid: {e}"))
        })?);
    }

    if cfg.json {
        let fmt_layer = fmt::layer().json();
        tracing_subscriber::registry()
            .with(filter)
            .with(fmt_layer)
            .try_init()
            .map_err(|e| Error::Config(format!("failed to init logging: {e}")))?;
    } else {
        let fmt_layer = fmt::layer();
        tracing_subscriber::registry()
            .with(filter)
            .with(fmt_layer)
            .try_init()
            .map_err(|e| Error::Config(format!("failed to init logging: {e}")))?;
    }

    Ok(())
}
