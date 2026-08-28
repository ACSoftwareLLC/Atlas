//! Test harness v0 (milestone step 1.13, batch B7).
//!
//! Spawns N placeholder Atlas nodes on localhost for integration tests:
//! each node is an **in-process** [`atlas_server::Server`] built from a
//! [`Config`] with `bind_port = 0`, so the OS hands out distinct ephemeral
//! ports and parallel nextest runs cannot collide (DoD of B7 /
//! `docs/BATCHES.md` §Wave 2). Loopback binding follows ADR-0008 §5; the
//! real bound address is discovered through [`Server::local_addr`] exactly
//! as B5 exposes it.
//!
//! Deliberate v0 scope (per the batch ruling):
//!
//! - Nodes run **in-process**: the accept loop and every session already
//!   run on their own std threads ([`Server::bind`], milestone 2.12), so
//!   spawning OS processes would add flakiness without coverage. OS-process
//!   nodes arrive with B11's crash tests (milestone 2.17).
//! - The harness never installs a tracing subscriber: tracing events compile
//!   to no-ops without one, which keeps test output quiet by default while
//!   still honoring any subscriber an embedding test process installs.
//! - Every node gets a fresh private [`tempfile::TempDir`] as its data dir,
//!   removed deterministically on drop.
//!
//! Failure style: setup/query helpers **panic** with node-scoped context
//! instead of returning `Result`. These helpers exercise environment and
//! protocol invariants (bind, handshake, framing); a failure there means the
//! test cannot proceed meaningfully. `Error` is `#[non_exhaustive]`, so this
//! out-of-crate harness could not construct crate errors anyway.
//!
//! The module compiles once per test binary via `mod harness;`; it is not a
//! standalone test target and adds no crate to the workspace (a shared
//! tests-support crate is deferred until CLI/harness sharing demands it).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use atlas_server::{EchoExecutor, Server, SqlExecutor, config::Config, proto, proto::message};
use atlas_storage::value::Value;

/// Upper bound for the wait-until-listening probe after [`Server::bind`]
/// returns (the socket is bound already; this only waits for accept readiness).
const LISTEN_TIMEOUT: Duration = Duration::from_secs(5);

/// Upper bound for asserting a port is released after shutdown. The accept
/// thread has been joined by then; retries only absorb kernel backlog lag.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

/// Connect timeout for individual listener probes.
const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// Pause between listener probes.
const PROBE_RETRY_INTERVAL: Duration = Duration::from_millis(20);

/// Monotonic counter for unique diagnostic node ids within the process.
static NODE_SEQ: AtomicUsize = AtomicUsize::new(1);

/// One running placeholder node: its [`Server`], discovered address, private
/// temp data dir, and deterministic cleanup (milestone 1.13).
///
/// Dropping the handle stops the listener (shutdown flag set, accept thread
/// joined), asserts the port is released, and removes the temp dir. Field
/// order matters: `_data_dir` is declared last so the directory tree is only
/// removed *after* the server above it has shut down.
pub struct NodeHandle {
    /// `None` once shutdown ran (explicitly or through [`Drop`]).
    server: Option<Server>,
    /// The address actually bound (ephemeral port resolved).
    addr: SocketAddr,
    /// Diagnostic id handed to the config; appears in panic messages.
    node_id: String,
    /// Private data directory, removed on drop (declared last on purpose).
    _data_dir: tempfile::TempDir,
}

impl NodeHandle {
    /// The ephemeral port this node's listener actually bound.
    ///
    /// Resolved from [`Server::local_addr`] at spawn time, never the `0`
    /// from config (milestone 1.10 convention: `bind_port = 0` is a request
    /// for an ephemeral port, not the port itself).
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The full address this node's listener bound.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The diagnostic node id assigned (or chosen) at spawn time.
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// Path of the node's private temporary data directory (removed on drop).
    pub fn data_dir(&self) -> &Path {
        self._data_dir.path()
    }

    /// Open a [`TestClient`] connected to this node.
    ///
    /// Performs the ATLP versioned handshake immediately; panics with node
    /// context if the connection or handshake fails (see the module-level
    /// failure-style note).
    pub fn client(&self) -> TestClient {
        TestClient::connect(self.addr)
    }

    /// Deterministic shutdown: set the flag, join the accept thread, assert
    /// the port is released, then remove the temp data dir.
    pub fn shutdown(mut self) {
        self.stop();
    }

    /// Shared shutdown body used by both [`Self::shutdown`] and [`Drop`].
    fn stop(&mut self) {
        if let Some(server) = self.server.take()
            && let Err(e) = server.shutdown()
        {
            // A panicked accept thread must surface — but never double-
            // panic during unwind, which would abort the test binary and
            // mask the original failure.
            if !thread::panicking() {
                panic!(
                    "node {}: accept thread failed to shut down: {e}",
                    self.node_id
                );
            }
        }
        if !thread::panicking() {
            assert_port_released(self.addr);
        }
    }
}

impl Drop for NodeHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawn one placeholder node in-process and wait until it accepts.
///
/// Builds the default [`Config`] (loopback bind per ADR-0008 §5, ephemeral
/// port, stub executor as in `main.rs`), applies `overrides` to it, then
/// binds and returns a ready [`NodeHandle`].
///
/// Harness policy enforced here:
///
/// - `bind_port` must remain `0` after overrides — fixed ports would break
///   the no-collisions-under-parallel-runs DoD.
/// - `data_dir` always points at a fresh private temp dir regardless of
///   overrides (the v0 stub executor touches no disk; later batches that
///   need pinned dirs should construct their own `Server`).
/// - A left-at-default `node_id` is replaced with a unique one purely for
///   diagnostics; explicit ids are honored verbatim.
pub fn start_node(overrides: impl FnOnce(&mut Config)) -> NodeHandle {
    let mut cfg = Config::default();
    overrides(&mut cfg);

    assert_eq!(
        cfg.bind_port, 0,
        "test harness requires bind_port = 0 (ephemeral) so parallel runs cannot collide"
    );
    cfg.validate()
        .unwrap_or_else(|e| panic!("harness config rejected: {e}"));

    let data_dir = tempfile::tempdir()
        .unwrap_or_else(|e| panic!("harness: failed to create temp data dir: {e}"));
    cfg.data_dir = data_dir.path().to_path_buf();

    if cfg.node_id == Config::default().node_id {
        cfg.node_id = format!("node-{}", NODE_SEQ.fetch_add(1, Ordering::Relaxed));
    }
    let node_id = cfg.node_id.clone();

    let requested = SocketAddr::new(cfg.bind_addr, cfg.bind_port);
    let executor: SqlExecutor = Box::new(|sql| Ok(EchoExecutor::execute(sql)));
    let server = Server::bind(requested, cfg.max_frame_len, cfg.max_chunk_len, executor)
        .unwrap_or_else(|e| panic!("node {node_id}: failed to bind {requested}: {e}"));

    // The authoritative bound address comes from the B5 port-discovery API:
    // with bind_port = 0 the OS picked the real ephemeral port.
    let addr = server.local_addr();
    assert_ne!(addr.port(), 0, "ephemeral bind must resolve a real port");

    let handle = NodeHandle {
        server: Some(server),
        addr,
        node_id,
        _data_dir: data_dir,
    };
    wait_until_listening(handle.addr(), &handle.node_id);
    handle
}

/// Convenience wrapper: spawn with default config (loopback, ephemeral port).
pub fn start_default_node() -> NodeHandle {
    start_node(|_| ())
}

/// Assert `addr` refuses connections, retrying briefly to absorb kernel
/// backlog lag between listener close and RST delivery (milestone 2.12
/// semantics: after `Server::shutdown` joins the accept loop, nothing
/// accepts; the OS just needs a moment to reflect that).
///
/// Public because tests that consume handles via [`NodeHandle::shutdown`]
/// or plain drops reuse the same release assertion the harness itself runs.
pub fn assert_port_released(addr: SocketAddr) {
    let deadline = Instant::now() + RELEASE_TIMEOUT;
    loop {
        match TcpStream::connect_timeout(&addr, PROBE_CONNECT_TIMEOUT) {
            Err(_) => return,
            Ok(probe) => drop(probe),
        }
        assert!(
            Instant::now() < deadline,
            "port {} still accepting connections {RELEASE_TIMEOUT:?} after shutdown",
            addr.port()
        );
        thread::sleep(PROBE_RETRY_INTERVAL);
    }
}

/// Retry-connect until the freshly bound listener answers, proving accept
/// readiness before any test traffic starts.
fn wait_until_listening(addr: SocketAddr, node_id: &str) {
    let deadline = Instant::now() + LISTEN_TIMEOUT;
    loop {
        if TcpStream::connect_timeout(&addr, PROBE_CONNECT_TIMEOUT).is_ok() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "node {node_id}: listener at {addr} not accepting within {LISTEN_TIMEOUT:?}"
        );
        thread::sleep(PROBE_RETRY_INTERVAL);
    }
}

/// A minimal ATLP client over TCP for integration tests (contract C4).
///
/// Speaks exact protocol version 1 (ADR-0002): connects, performs the
/// versioned handshake, then exchanges [`SqlRequest`]/result-stream frames
/// with correlation-id checking per ADR-0008 §1. Unknown reply types are
/// skipped rather than fatal, mirroring the forward-compatibility rule of
/// ADR-0002 (skip unknown non-request types).
///
/// Frame caps mirror the session defaults (`proto::DEFAULT_MAX_FRAME_LEN`);
/// the v0 stub payloads are tiny, so no chunked-send support exists here.
pub struct TestClient {
    stream: TcpStream,
    negotiated_version: u16,
    max_frame_len: u32,
    next_request_id: u64,
}

impl TestClient {
    /// Connect to `addr` and perform the ATLP handshake, reporting failure
    /// as `Err(reason)` instead of panicking.
    ///
    /// The crash-recovery suite (B11) uses this to retry its handshake
    /// against a freshly spawned node until it is ready — a bounded loop,
    /// never a sleep.
    pub fn try_connect(addr: SocketAddr) -> std::result::Result<TestClient, String> {
        let mut stream = TcpStream::connect(addr).map_err(|e| format!("connect to {addr}: {e}"))?;

        let request =
            proto::encode_handshake_request(&proto::HandshakeRequest::exact(proto::VERSION_V1));
        stream
            .write_all(&request)
            .map_err(|e| format!("handshake write to {addr}: {e}"))?;

        let mut reply = [0u8; proto::handshake::HANDSHAKE_REPLY_LEN];
        stream
            .read_exact(&mut reply)
            .map_err(|e| format!("handshake reply from {addr}: {e}"))?;
        let negotiated_version = u16::from_be_bytes([reply[0], reply[1]]);
        if negotiated_version != proto::VERSION_V1 {
            return Err(format!(
                "server at {addr} negotiated version {negotiated_version}, expected {}",
                proto::VERSION_V1
            ));
        }

        Ok(TestClient {
            stream,
            negotiated_version,
            max_frame_len: proto::DEFAULT_MAX_FRAME_LEN,
            next_request_id: 1,
        })
    }

    /// Connect to `addr` and perform the ATLP handshake.
    ///
    /// Panics on connect or handshake failure, including a negotiated
    /// version other than the requested one (the harness speaks exactly v1).
    pub fn connect(addr: SocketAddr) -> TestClient {
        Self::try_connect(addr).unwrap_or_else(|reason| panic!("TestClient::connect: {reason}"))
    }

    /// The protocol version negotiated during the handshake.
    pub fn protocol_version(&self) -> u16 {
        self.negotiated_version
    }

    /// Execute `sql` against the node and collect the full result.
    ///
    /// Sends one [`SqlRequest`] with a client-unique correlation id, then
    /// reads frames until [`QueryComplete`], assembling schema + row chunks
    /// into a [`message::ResultSet`] (ADR-0002 streaming order). Panics on
    /// transport failures, correlation mismatches, or an [`ErrorResponse`],
    /// embedding the wire error's `(domain, subcode)` pair and message.
    pub fn sql(&mut self, sql: &str) -> message::ResultSet {
        self.sql_checked(sql)
            .unwrap_or_else(|e| panic!("sql {sql:?} failed {e:?}"))
    }

    /// [`Self::sql`] without the panic: `Err` carries the server's
    /// [`message::ErrorResponse`] verbatim so callers can assert on
    /// registered `(domain, subcode)` pairs (B11 taxonomy walk).
    ///
    /// Panics only on transport/correlation failures — an error *frame* is
    /// a legitimate reply.
    pub fn sql_checked(
        &mut self,
        sql: &str,
    ) -> std::result::Result<message::ResultSet, message::ErrorResponse> {
        let request_id = self.next_request_id;
        self.next_request_id += 1;

        let body = message::encode_sql_request(&message::SqlRequest {
            request_id,
            sql: sql.to_string(),
        });
        proto::write_frame(
            &mut self.stream,
            message::MessageType::SqlRequest as u16,
            &body,
            self.max_frame_len,
        )
        .unwrap_or_else(|e| panic!("sql request {request_id}: frame write failed: {e}"));

        let mut columns: Vec<message::ColumnDesc> = Vec::new();
        let mut rows: Vec<Vec<Value>> = Vec::new();
        loop {
            let frame = proto::read_frame(&mut self.stream, self.max_frame_len)
                .unwrap_or_else(|e| panic!("sql request {request_id}: reply read failed: {e}"))
                .unwrap_or_else(|| {
                    panic!("sql request {request_id}: server closed the stream mid-reply")
                });

            match message::MessageType::from_wire(frame.message_type) {
                Some(message::MessageType::ResultSchema) => {
                    let schema = message::decode_result_schema(&frame.body)
                        .unwrap_or_else(|e| panic!("schema decode: {e}"));
                    assert_eq!(
                        schema.request_id, request_id,
                        "correlation id mismatch on ResultSchema"
                    );
                    columns = schema.columns;
                }
                Some(message::MessageType::RowsChunk) => {
                    let chunk = message::decode_rows_chunk(&frame.body)
                        .unwrap_or_else(|e| panic!("rows chunk decode: {e}"));
                    assert_eq!(
                        chunk.request_id, request_id,
                        "correlation id mismatch on RowsChunk"
                    );
                    rows.extend(chunk.rows);
                }
                Some(message::MessageType::QueryComplete) => {
                    let done = message::decode_query_complete(&frame.body)
                        .unwrap_or_else(|e| panic!("completion decode: {e}"));
                    assert_eq!(
                        done.request_id, request_id,
                        "correlation id mismatch on QueryComplete"
                    );
                    // The harness reports query results only; mutation
                    // counts stay observable through the completion frame
                    // at call sites that need them.
                    return Ok(message::ResultSet {
                        columns,
                        rows,
                        rows_affected: done.rows_affected,
                        last_insert_rowid: 0,
                    });
                }
                Some(message::MessageType::ErrorResponse) => {
                    let err = message::decode_error_response(&frame.body)
                        .unwrap_or_else(|e| panic!("error frame decode: {e}"));
                    assert_eq!(
                        err.request_id, request_id,
                        "correlation id mismatch on ErrorResponse"
                    );
                    return Err(err);
                }
                // ADR-0002 skip-unknown: ignore reply types this build does
                // not know; they are non-request streams by construction.
                _ => continue,
            }
        }
    }
}
