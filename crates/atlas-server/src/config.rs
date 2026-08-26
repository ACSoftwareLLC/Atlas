//! Node configuration loading and validation (milestone 1.10).
//!
//! Config layering is **defaults ← file ← environment** per
//! [`CLAUDE.md`](../../../CLAUDE.md) and batch B2. The file defaults to
//! `atlas.toml` in the current working directory, or may be overridden via
//! `--config <path>` on the binary.
//!
//! Environment overrides use the `ATLAS_` prefix (e.g. `ATLAS_BIND_PORT`).

use crate::Error;
use figment::{
    Figment,
    providers::{Env, Format, Serialized, Toml},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
};

/// Server configuration (milestone 1.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// Address to bind the server listener to.
    pub bind_addr: IpAddr,
    /// TCP port to bind. `0` means ephemeral (test harness uses this).
    pub bind_port: u16,
    /// Directory for node-local state.
    pub data_dir: PathBuf,
    /// Stable node identifier.
    pub node_id: String,
    /// Initial peer seed list (empty means standalone).
    pub peers: Vec<String>,
    /// Logging configuration (milestone 1.11).
    pub log: LogConfig,
    /// Maximum ATLP frame length in bytes; enforced before allocation per
    /// ADR-0008 §3 (default 16 MiB).
    pub max_frame_len: u32,
    /// Maximum chunk payload in bytes for streamed transfers per ADR-0008
    /// §4 (default 1 MiB).
    pub max_chunk_len: u32,
}

/// Logging configuration (milestone 1.11).
///
/// Environment variable overrides (via Figment `Env::prefixed("ATLAS_")` with
/// `__` nesting) use these names:
///
/// - `ATLAS_LOG__LEVEL`
/// - `ATLAS_LOG__JSON`
/// - `ATLAS_LOG__MODULES__<KEY>` (e.g. `ATLAS_LOG__MODULES__atlas_server=debug`)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogConfig {
    /// Global default filter directive, e.g. `info`.
    pub level: String,
    /// If true, emit structured JSON logs.
    pub json: bool,
    /// Per-module filter directives, e.g. `{ "atlas_server": "debug" }`.
    ///
    /// These map entries are translated into `EnvFilter` directives like
    /// `atlas_server=debug`.
    #[serde(default)]
    pub modules: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
            bind_port: 0,
            data_dir: PathBuf::from("./atlas-data"),
            node_id: "node-1".to_string(),
            peers: Vec::new(),
            log: LogConfig::default(),
            max_frame_len: crate::proto::DEFAULT_MAX_FRAME_LEN,
            max_chunk_len: crate::proto::DEFAULT_CHUNK_LEN,
        }
    }
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            json: false,
            modules: BTreeMap::new(),
        }
    }
}

impl Config {
    /// Load config from defaults, optional TOML file, and `ATLAS_*` env vars.
    pub fn load(config_path: Option<&Path>) -> crate::Result<Self> {
        let figment = Self::figment(config_path);
        let config: Self = figment
            .extract()
            .map_err(|e| Error::Config(format!("failed to load config: {e}")))?;
        config.validate()?;
        Ok(config)
    }

    fn figment(config_path: Option<&Path>) -> Figment {
        let mut figment = Figment::from(Serialized::defaults(Config::default()));

        let path = config_path.unwrap_or_else(|| Path::new("atlas.toml"));
        // File is optional: absence should not be an error.
        figment = figment.merge(Toml::file(path));

        // Environment overrides. Supports nested keys via `__`, e.g.
        // `ATLAS_LOG__LEVEL=debug`.
        figment.merge(Env::prefixed("ATLAS_").split("__").global())
    }

    /// Fail-fast validation for config (milestone 1.10).
    pub fn validate(&self) -> crate::Result<()> {
        if self.data_dir.as_os_str().is_empty() {
            return Err(Error::Config("data_dir must be non-empty".to_string()));
        }

        validate_node_id(&self.node_id)?;

        // Ensure log level strings are parseable.
        let _ = self
            .log
            .level
            .parse::<tracing_subscriber::filter::Directive>()
            .map_err(|e| Error::Config(format!("log.level is invalid: {e}")))?;

        for (module, level) in &self.log.modules {
            if module.trim().is_empty() {
                return Err(Error::Config(
                    "log.modules contains an empty module name".to_string(),
                ));
            }
            let directive = format!("{module}={level}");
            let _ = directive
                .parse::<tracing_subscriber::filter::Directive>()
                .map_err(|e| {
                    Error::Config(format!("log.modules entry '{directive}' is invalid: {e}"))
                })?;
        }

        // `bind_port` is a u16 already; `0` is explicitly allowed.
        // Protocol limits (ADR-0008 §3/§4) must be positive and ordered so a
        // chunk always fits inside one frame.
        if self.max_frame_len == 0 {
            return Err(Error::Config("max_frame_len must be non-zero".to_string()));
        }
        if self.max_chunk_len == 0 {
            return Err(Error::Config("max_chunk_len must be non-zero".to_string()));
        }
        if self.max_chunk_len > self.max_frame_len {
            return Err(Error::Config(format!(
                "max_chunk_len {} exceeds max_frame_len {}",
                self.max_chunk_len, self.max_frame_len
            )));
        }
        Ok(())
    }
}

fn validate_node_id(node_id: &str) -> crate::Result<()> {
    if node_id.is_empty() {
        return Err(Error::Config("node_id must be non-empty".to_string()));
    }
    // Keep this strict and stable: ASCII alnum plus `-` and `_`.
    let valid = node_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid {
        return Err(Error::Config(
            "node_id must match [A-Za-z0-9_-]+".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    #[test]
    fn bind_port_zero_is_allowed() {
        let cfg = Config {
            bind_port: 0,
            ..Config::default()
        };
        cfg.validate().unwrap();
    }

    /// Protocol-limit defaults follow ADR-0008 §3/§4.
    #[test]
    fn protocol_limit_defaults_match_adr_0008() {
        let cfg = Config::default();
        cfg.validate().unwrap();
        assert_eq!(cfg.max_frame_len, 16 * 1024 * 1024);
        assert_eq!(cfg.max_chunk_len, 1024 * 1024);
    }

    #[test]
    fn zero_or_inverted_protocol_limits_are_rejected() {
        let zero_frame = Config {
            max_frame_len: 0,
            ..Config::default()
        };
        assert!(matches!(zero_frame.validate(), Err(Error::Config(_))));

        let zero_chunk = Config {
            max_chunk_len: 0,
            ..Config::default()
        };
        assert!(matches!(zero_chunk.validate(), Err(Error::Config(_))));

        let inverted = Config {
            max_frame_len: 1024,
            max_chunk_len: 2048,
            ..Config::default()
        };
        assert!(matches!(inverted.validate(), Err(Error::Config(_))));
    }

    #[test]
    fn invalid_node_id_is_rejected() {
        let cfg = Config {
            node_id: "bad id".to_string(),
            ..Config::default()
        };
        let err = cfg.validate().unwrap_err();
        assert!(matches!(err, Error::Config(_)));
        assert_eq!(err.code().0, crate::error::DOMAIN);
    }

    #[test]
    fn override_order_defaults_then_file_then_env() {
        let dir = temp_dir();
        let path = dir.path().join("atlas.toml");
        fs::write(
            &path,
            r#"
                bind_port = 1111
                node_id = "from-file"

                [log]
                level = "warn"
            "#,
        )
        .unwrap();

        // This test proves the Figment merge ordering (defaults → file → “env”),
        // but it intentionally does NOT exercise Figment's real environment
        // provider wiring (`Env::prefixed("ATLAS_")`). We avoid mutating the
        // process environment because the workspace forbids `unsafe_code`, and
        // Rust 2024 makes `std::env::set_var` unsafe.
        //
        // Instead we simulate the env layer deterministically using a
        // `Serialized` provider.
        let figment = Figment::from(Serialized::defaults(Config::default()))
            .merge(Toml::file(&path))
            .merge(Serialized::defaults(Config {
                bind_port: 2222,
                log: LogConfig {
                    level: "debug".to_string(),
                    ..LogConfig::default()
                },
                ..Config::default()
            }));

        let cfg: Config = figment.extract().unwrap();
        assert_eq!(cfg.bind_port, 2222);
        assert_eq!(cfg.log.level, "debug");
    }

    #[test]
    fn missing_toml_file_is_not_an_error() {
        let dir = temp_dir();
        let missing = dir.path().join("missing.toml");
        let cfg = Config::load(Some(&missing)).unwrap();
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn toml_file_overrides_defaults() {
        let dir = temp_dir();
        let path = dir.path().join("atlas.toml");
        fs::write(
            &path,
            r#"
                bind_port = 3333
                node_id = "from-file"
            "#,
        )
        .unwrap();

        let cfg = Config::load(Some(&path)).unwrap();
        assert_eq!(cfg.bind_port, 3333);
        assert_eq!(cfg.node_id, "from-file");
    }

    #[test]
    fn figment_builder_includes_atlas_env_provider() {
        // Smoke test: ensure `Config::figment(None)` includes the real Figment
        // environment provider layer (wiring via `Env::prefixed("ATLAS_")`).
        //
        // We don't assert full env parsing here because mutating the process
        // environment is `unsafe` on Rust 2024 and forbidden by workspace policy.
        let figment = Config::figment(None);

        let has_atlas_env = figment.metadata().any(|md| md.name.contains("ATLAS_"));

        assert!(
            has_atlas_env,
            "expected Config::figment(None) to include an Env provider for ATLAS_"
        );
    }
}
