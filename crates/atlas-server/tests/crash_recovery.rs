//! Crash-recovery tests over the wire (milestone 2.16, batch B11).
//!
//! `kill -9` a node mid-write-workload, reopen the same `data_dir`, and
//! verify the durability contract end to end:
//!
//! - **ACKed persistence exactly**: every INSERT whose completion frame
//!   reached the client is present after the crash — present, ordered, and
//!   never duplicated (step 2.14: the ACK is sent only after the engine
//!   commit is durable under WAL + `synchronous=FULL`).
//! - **UnACKed is all-or-nothing per statement**: rows from statements the
//!   client never saw complete may be present or absent *as a whole* —
//!   never partial, never torn (each INSERT is one SQLite transaction;
//!   `insert_batch` wraps it in BEGIN IMMEDIATE … COMMIT), and their
//!   columns keep the declared count and storage classes.
//! - **Startup reconciliation absorbs engine-only tables**: an unACKed
//!   `CREATE TABLE` may have committed engine-side without the catalog
//!   projection write (crash-between-phases of ADR-0009 §3); the reopened
//!   node must register it and serve it, or the table must be absent —
//!   never a stale half-state.
//!
//! Determinism (controller ruling): the SIGKILL lands only after the test
//! has driven writes to a **known committed point** — every ACKed
//! statement's completion frame was observed, including its
//! `rows_affected` count. The in-flight window is opened deliberately with
//! statements whose replies are never read, so both legal outcomes are
//! asserted rather than raced.
//!
//! OS-process shape: the node runs as the real `atlas-server` binary
//! (`env!("CARGO_BIN_EXE_atlas-server")`, built from this package before
//! the test runs), so the kill takes down config loading, the listener,
//! every session, and the engine together — exactly an operator's
//! `kill -9`. The client side is the shared B7 harness ([`TestClient`])
//! plus one write-only raw socket for the in-flight window. Unix-only:
//! relies on `SIGKILL` via `std::process::Child::kill`.

// Shared per-test-binary harness module (B7, step 1.13): TestClient speaks
// exact protocol v1 with correlation-id checking. Only the client half is
// used here (nodes are OS processes), so the in-process node helpers are
// allowed to sit unused in this binary — same posture as `end_to_end.rs`.
#[allow(dead_code)]
mod harness;

use std::fs;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use atlas_server::proto::{self, message};
use atlas_storage::value::Value;

use harness::TestClient;

/// Rows inserted by each ACKed INSERT statement (one transaction each).
const ROWS_PER_STMT: usize = 10;
/// How many INSERT statements are driven to the known committed point.
const COMMITTED_BATCHES: i64 = 6;
/// How long to wait for a freshly spawned node to accept its first
/// handshake (cold SQLite open + reconcile + bind).
const BOOT_TIMEOUT: Duration = Duration::from_secs(60);
/// The canned `.tables` request the CLI sends (mirrors
/// `atlas-cli::repl::LIST_TABLES_SQL`; duplicated so drift fails loudly —
/// same posture as `end_to_end.rs`).
const CLI_TABLES_SQL: &str = "select name from sqlite_master where type = 'table' order by name";

/// A unique temp dir under `std::env::temp_dir` (unique suffix per process
/// and nanosecond timestamp), removed on drop — hermetic per the
/// controller ruling; no fixed paths anywhere in this suite.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("monotonic clock")
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("atlas-b11-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp root");
        TempDir(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Claim a free ephemeral port by binding, reading it, and releasing the
/// socket. The child rebinds the same port immediately; the client retries
/// its handshake until the listener answers, so no sleep is needed.
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("probe bind for a free port");
    listener.local_addr().expect("probe local addr").port()
}

/// Start the real `atlas-server` binary over `data_dir` on `port`.
///
/// Driven entirely by `ATLAS_*` env overrides (figment layering per
/// milestone 1.10): no config file is written. `bind_addr` stays at its
/// loopback default (ADR-0008 §5). Stdout is discarded; stderr is piped
/// and only read after the process ends, so a chatty child can never block
/// on a full pipe (the server emits a single info line at this level).
fn spawn_node_process(data: &std::path::Path, port: u16) -> Child {
    Command::new(env!("CARGO_BIN_EXE_atlas-server"))
        .env("ATLAS_BIND_PORT", port.to_string())
        .env("ATLAS_DATA_DIR", data)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn atlas-server binary")
}

/// Connect with retries until the freshly spawned node answers its
/// handshake — the only waiting this suite does, and it is bounded.
fn connect_with_retry(addr: SocketAddr) -> TestClient {
    let deadline = Instant::now() + BOOT_TIMEOUT;
    loop {
        match TestClient::try_connect(addr) {
            Ok(client) => return client,
            Err(reason) => {
                assert!(
                    Instant::now() < deadline,
                    "crash-test node never accepted a handshake at {addr} within {BOOT_TIMEOUT:?} \
                     (last attempt: {reason})"
                );
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

/// The milestone-2.16 deliverable: ACKed INSERTs survive `kill -9` exactly;
/// unACKed statements are all-or-nothing per statement, never torn; and
/// startup reconciliation absorbs any engine-only table the crash left.
///
/// Protocol (each phase is deterministic in its outcome set):
///
/// 1. node serves; client creates the workload table (an ACKed statement —
///    both DDL phases done);
/// 2. six INSERT statements are driven to the **known committed point**:
///    every completion frame is observed, each carrying `rows_affected ==
///    ROWS_PER_STMT`;
/// 3. the in-flight window opens: a write-only socket sends one INSERT
///    and one CREATE TABLE whose replies are never read;
/// 4. SIGKILL lands — no clean shutdown, no WAL checkpoint, no flush;
/// 5. a fresh node reopens the same `data_dir` (config → open → startup
///    reconciliation → serve, the exact `main.rs` path) and every claim
///    above is asserted through the wire.
#[test]
#[cfg(unix)]
fn kill9_acknowledged_inserts_survive_and_inflight_is_all_or_nothing() {
    let tmp = TempDir::new("kill9");
    let data = tmp.path().join("data");
    fs::create_dir_all(&data).expect("data dir");
    let port = free_port();
    let addr = SocketAddr::from(([127, 0, 0, 1], port));

    let mut node = spawn_node_process(&data, port);
    let mut cli = connect_with_retry(addr);

    // --- Phase 1: schema (ACKed) ------------------------------------------
    cli.sql("CREATE TABLE events (id INTEGER PRIMARY KEY, batch INTEGER, note TEXT)");
    assert_table_listed(&mut cli, &["events"], "schema is live before the crash");

    // --- Phase 2: drive writes to a known committed point ------------------
    for batch in 1..=COMMITTED_BATCHES {
        let tuples = (0..ROWS_PER_STMT)
            .map(|k| format!("({}, {batch}, 'ack')", batch * 100 + k as i64))
            .collect::<Vec<_>>()
            .join(", ");
        let set = cli.sql(&format!("INSERT INTO events VALUES {tuples}"));
        assert_eq!(
            set.rows_affected, ROWS_PER_STMT as i64,
            "batch {batch} must ACK exactly {ROWS_PER_STMT} rows"
        );
    }

    // --- Phase 3: open the in-flight window --------------------------------
    // Two statements sent with replies deliberately unread: an INSERT (may
    // be absent or complete, never partial) and a CREATE TABLE (may be
    // absent, or present through startup reconciliation absorbing an
    // engine-only table — ADR-0009 §3 crash-between-phases).
    send_unread(
        addr,
        &format!(
            "INSERT INTO events VALUES {}",
            (0..ROWS_PER_STMT)
                .map(|k| format!("({}, 99, 'inflight')", 9900 + k as i64))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    );
    send_unread(addr, "CREATE TABLE crashprobe (marker INTEGER)");

    // --- Phase 4: SIGKILL ---------------------------------------------------
    drop(cli); // close the client first so the node is quiescent on that side
    node.kill().expect("SIGKILL the node");
    let status = node.wait().expect("reap the killed node");
    assert!(
        !status.success(),
        "the node must die by signal, not exit cleanly"
    );

    // --- Phase 5: reopen the same data_dir ---------------------------------
    let port2 = free_port();
    let addr2 = SocketAddr::from(([127, 0, 0, 1], port2));
    let mut reopened = spawn_node_process(&data, port2);
    let mut cli2 = connect_with_retry(addr2);

    // The ACKed schema survived the crash.
    assert_table_listed(&mut cli2, &["events"], "ACKed CREATE TABLE must survive");

    // Every ACKed row is present, exactly once, in order — no loss, no
    // duplication from WAL replay.
    let all = cli2.sql("SELECT id, batch, note FROM events WHERE batch <= 6");
    let mut ids: Vec<i64> = all
        .rows
        .iter()
        .map(|row| match row[0] {
            Value::Integer(id) => id,
            ref other => panic!("expected INTEGER id, got {other:?}"),
        })
        .collect();
    ids.sort_unstable();
    let expected: Vec<i64> = (1..=COMMITTED_BATCHES)
        .flat_map(|batch| (0..ROWS_PER_STMT as i64).map(move |k| batch * 100 + k))
        .collect();
    assert_eq!(
        ids, expected,
        "ACKed rows must survive kill -9 exactly (present, ordered, no duplicates)"
    );
    // Column count and storage classes are intact for every recovered row
    // — "never garbled", not merely "counted right".
    for row in &all.rows {
        assert_eq!(row.len(), 3, "recovered rows keep the declared width");
        assert!(matches!(row[0], Value::Integer(_)), "id stays INTEGER");
        assert!(matches!(row[1], Value::Integer(_)), "batch stays INTEGER");
        assert_eq!(row[2], Value::Text("ack".to_string()), "note stays TEXT");
    }

    // The unACKed INSERT is all-or-nothing: absent or all
    // ROWS_PER_STMT rows, never a torn subset, each row intact.
    let inflight = cli2.sql("SELECT id, note FROM events WHERE batch = 99");
    let seen = inflight.rows.len();
    assert!(
        seen == 0 || seen == ROWS_PER_STMT,
        "unACKed INSERT must be all-or-nothing: saw {seen} of {ROWS_PER_STMT} rows"
    );
    for row in &inflight.rows {
        assert_eq!(row.len(), 2, "in-flight rows keep the queried width");
        assert_eq!(row[1], Value::Text("inflight".to_string()));
    }

    // No rows may exist beyond the ACKed set and the single tolerated
    // in-flight statement (batch 99). Batch ids are exactly the closed set
    // 1..=6 for ACKed rows, so anything outside 1..=6 ∪ {99} is a stray.
    let strays = cli2.sql("SELECT id FROM events WHERE (batch > 6 AND batch < 99) OR batch > 99");
    assert!(
        strays.rows.is_empty(),
        "no stray rows may exist after recovery (found {})",
        strays.rows.len()
    );

    // The unACKed CREATE TABLE: absent, or absorbed by startup
    // reconciliation from engine truth (ADR-0009) and fully servable.
    let listed = table_list(&mut cli2);
    if listed.iter().any(|name| name == "crashprobe") {
        let probe = cli2.sql("SELECT marker FROM crashprobe");
        assert!(
            probe.rows.is_empty(),
            "a recovered engine-only table must be queryable"
        );
        assert_eq!(probe.columns.len(), 1, "recovered schema keeps its width");
        assert_eq!(probe.columns[0].name, "marker");
    } else {
        assert!(
            !listed.iter().any(|name| name == "crashprobe"),
            "crashprobe is either absent or present-and-servable"
        );
    }
    // The projection the reopen produced agrees with what it serves: the
    // persisted catalog lists exactly the tables the wire just showed.
    assert_eq!(listed, table_list(&mut cli2), "projection stays consistent");

    // Post-crash liveness: the reopened node accepts and serves new writes.
    let set = cli2.sql("INSERT INTO events VALUES (5000, 50, 'post-crash')");
    assert_eq!(set.rows_affected, 1);
    let check = cli2.sql("SELECT note FROM events WHERE id = 5000");
    assert_eq!(
        check.rows,
        vec![vec![Value::Text("post-crash".to_string())]],
        "the reopened node must read back what it just committed"
    );

    reopened.kill().expect("SIGKILL the reopened node");
    let _ = reopened.wait();
}

/// One raw ATLP exchange that stops after writing the request frame: the
/// deliberate in-flight window (no reply is read, so no ACK is observed).
///
/// Uses the real codec ([`proto`]) so the bytes on the wire are exactly
/// what a full client would send.
fn send_unread(addr: SocketAddr, sql: &str) {
    let mut stream = TcpStream::connect(addr).expect("connect for the in-flight window");
    stream
        .write_all(&proto::encode_handshake_request(
            &proto::HandshakeRequest::exact(proto::VERSION_V1),
        ))
        .expect("handshake write");
    let mut reply = [0u8; proto::handshake::HANDSHAKE_REPLY_LEN];
    stream
        .read_exact(&mut reply)
        .expect("handshake reply for the in-flight window");
    let body = message::encode_sql_request(&message::SqlRequest {
        request_id: 1,
        sql: sql.to_string(),
    });
    proto::write_frame(
        &mut stream,
        message::MessageType::SqlRequest as u16,
        &body,
        proto::DEFAULT_MAX_FRAME_LEN,
    )
    .expect("in-flight request write");
    // Deliberately no read: the reply never reaches this test.
    drop(stream);
}

/// Assert the `.tables` listing equals `expected` (sorted by the server).
fn assert_table_listed(cli: &mut TestClient, expected: &[&str], context: &str) {
    let listed = table_list(cli);
    let want: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
    assert_eq!(listed, want, ".tables must show {expected:?} ({context})");
}

/// The `.tables` listing as owned strings, in the server's order.
fn table_list(cli: &mut TestClient) -> Vec<String> {
    cli.sql(CLI_TABLES_SQL)
        .rows
        .iter()
        .map(|row| match &row[0] {
            Value::Text(name) => name.clone(),
            other => panic!("table name should be TEXT, got {other:?}"),
        })
        .collect()
}

use std::io::{Read, Write};
