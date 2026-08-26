//! B10 end-to-end tests: the real executor behind a real listener.
//!
//! Every test drives the same code path the CLI drives — TCP connect, ATLP
//! versioned handshake, [`SqlRequest`] frames with correlation ids (contract
//! C4 / ADR-0008 §1) — against an in-process node built exactly like
//! `main.rs` builds one: [`NodeExecutor::open`] over a data dir, its
//! [`sql_executor`](atlas_server::NodeExecutor::sql_executor) handed to
//! [`Server::bind`]. No CLI binary is spawned; protocol-level equivalence
//! is the DoD's loopback requirement.
//!
//! Coverage: create → insert ×N → select where end to end, `.tables`
//! serving, restart durability (2.14), coded error paths per subsystem,
//! oversized-row streaming invariant, and startup reconciliation repairing
//! crash-between-phases drift in both directions.

// Shared per-test-binary harness module (1.13). Most helpers here serve
// other test binaries (harness_smoke); this binary uses TestClient directly
// and speaks raw frames for error assertions.
#[allow(dead_code)]
mod harness;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;

use atlas_catalog::persist as catalog_persist;
use atlas_server::proto::{self, message};
use atlas_server::{NodeExecutor, Server};
use atlas_storage::value::Value;
use tempfile::TempDir;

use harness::TestClient;

/// Spawns a node exactly the way `main.rs` does over `data_dir`, with the
/// real executor, and returns the bound server (ephemeral port).
fn spawn_node(data_dir: &Path, max_chunk_len: u32) -> Server {
    let node = NodeExecutor::open(data_dir).expect("node opens");
    Server::bind(
        "127.0.0.1:0".parse().expect("loopback addr"),
        proto::DEFAULT_MAX_FRAME_LEN,
        max_chunk_len,
        node.sql_executor(),
    )
    .expect("server binds")
}

/// A raw ATLP client that reports server error frames instead of panicking,
/// so tests can assert on registered `(domain, subcode)` pairs.
struct RawClient {
    stream: TcpStream,
    next_request_id: u64,
}

impl RawClient {
    /// Connect + exact-v1 handshake.
    fn connect(addr: SocketAddr) -> Self {
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream
            .write_all(&proto::encode_handshake_request(
                &proto::HandshakeRequest::exact(proto::VERSION_V1),
            ))
            .expect("handshake write");
        let mut reply = [0u8; proto::handshake::HANDSHAKE_REPLY_LEN];
        stream.read_exact(&mut reply).expect("handshake reply");
        assert_eq!(u16::from_be_bytes([reply[0], reply[1]]), proto::VERSION_V1);
        Self {
            stream,
            next_request_id: 1,
        }
    }

    /// One SQL exchange: Ok(result set) or Err(the wire error frame).
    fn sql(&mut self, sql: &str) -> Result<message::ResultSet, message::ErrorResponse> {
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
            proto::DEFAULT_MAX_FRAME_LEN,
        )
        .expect("request write");

        let mut columns = Vec::new();
        let mut rows = Vec::new();
        loop {
            let frame = proto::read_frame(&mut self.stream, proto::DEFAULT_MAX_FRAME_LEN)
                .expect("reply read")
                .expect("stream open mid-reply");
            match message::MessageType::from_wire(frame.message_type) {
                Some(message::MessageType::ResultSchema) => {
                    let schema = message::decode_result_schema(&frame.body).unwrap();
                    assert_eq!(schema.request_id, request_id);
                    columns = schema.columns;
                }
                Some(message::MessageType::RowsChunk) => {
                    let chunk = message::decode_rows_chunk(&frame.body).unwrap();
                    assert_eq!(chunk.request_id, request_id);
                    rows.extend(chunk.rows);
                }
                Some(message::MessageType::QueryComplete) => {
                    let done = message::decode_query_complete(&frame.body).unwrap();
                    assert_eq!(done.request_id, request_id);
                    return Ok(message::ResultSet {
                        columns,
                        rows,
                        rows_affected: done.rows_affected,
                    });
                }
                Some(message::MessageType::ErrorResponse) => {
                    let err = message::decode_error_response(&frame.body).unwrap();
                    assert_eq!(err.request_id, request_id);
                    return Err(err);
                }
                _ => continue, // skip unknown types (ADR-0002)
            }
        }
    }
}

/// The canonical `.tables` text the B8 CLI sends (`repl::LIST_TABLES_SQL`);
/// duplicated here so drift between client and server matcher fails loudly.
const CLI_TABLES_SQL: &str = "select name from sqlite_master where type = 'table' order by name";

/// DoD: CLI-path end to end — CREATE TABLE → INSERT → SELECT … WHERE works,
/// `.tables` serves the catalog listing, DDL lands in the persisted catalog,
/// and committed rows survive a full node restart on the same data dir.
///
/// Drives the B7-style [`TestClient`] loopback (connection + handshake +
/// SqlRequest — the exact wire path the CLI drives) for the happy flow.
#[test]
fn cli_path_create_insert_select_where_with_restart_durability() {
    let dir = TempDir::new().unwrap();

    // ---- Session 1 against the fresh node ---------------------------------
    let server = spawn_node(dir.path(), proto::DEFAULT_CHUNK_LEN);
    let mut cli = TestClient::connect(server.local_addr());

    // CREATE TABLE: engine-first DDL, empty result, ack after durable apply.
    let created =
        cli.sql("CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT NOT NULL, score REAL)");
    assert!(created.columns.is_empty());

    // INSERT ×2 (multi-row VALUES, then a column-list variant); row counts
    // asserted through the completion frame below via the raw exchange.
    cli.sql("INSERT INTO people VALUES (1, 'alice', 2.5), (2, 'bob', 0.5)");
    cli.sql("INSERT INTO people (id, name) VALUES (3, 'carol')");

    // SELECT … WHERE through scan→filter→project (ADR-0006 Atlas path).
    // SQLite three-valued logic: carol's NULL score does not satisfy
    // `score > 1.0`, so only alice's row matches.
    let selected = cli.sql("SELECT id, name, score FROM people WHERE score > 1.0");
    assert_eq!(
        selected
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        ["id", "name", "score"]
    );
    assert_eq!(selected.columns[0].decl_type.as_deref(), Some("INTEGER"));
    assert_eq!(
        selected.rows,
        vec![vec![
            Value::Integer(1),
            Value::Text("alice".to_string()),
            Value::Real(2.5)
        ]]
    );
    // Carol is present with her NULL score under a different filter.
    let carol = cli.sql("SELECT id, name, score FROM people WHERE id = 3");
    assert_eq!(
        carol.rows,
        vec![vec![
            Value::Integer(3),
            Value::Text("carol".to_string()),
            Value::Null
        ]]
    );

    // `.tables`: the canned CLI request serves the catalog projection.
    let tables = cli.sql(CLI_TABLES_SQL);
    assert_eq!(tables.rows, vec![vec![Value::Text("people".to_string())]]);
    drop(cli);

    // Completion-frame mutation counts + engine-first duplicate codes need
    // error visibility: same session semantics over the raw client.
    let server = spawn_node(dir.path(), proto::DEFAULT_CHUNK_LEN);
    let mut raw = RawClient::connect(server.local_addr());
    let inserted = raw
        .sql("INSERT INTO people VALUES (4, 'dave', 9.0)")
        .expect("insert acks");
    assert_eq!(inserted.rows_affected, 1);
    let dup = raw
        .sql("CREATE TABLE people (id INT)")
        .expect_err("duplicate rejected");
    assert_eq!(dup.code_pair(), (0x0300, 0x000C));
    raw.sql("CREATE TABLE IF NOT EXISTS people (id INT)")
        .expect("IF NOT EXISTS succeeds");
    drop(raw);
    server.shutdown().expect("clean shutdown");

    // ---- Restart on the same data dir --------------------------------------
    // DDL reached the persisted projection while the first node was up.
    let catalog = catalog_persist::load(dir.path()).unwrap();
    let people = catalog
        .database("main")
        .expect("main recorded in catalog")
        .table("people")
        .expect("people projected into catalog");
    assert_eq!(people.list_columns(), vec!["id", "name", "score"]);

    let server = spawn_node(dir.path(), proto::DEFAULT_CHUNK_LEN);
    let mut cli = TestClient::connect(server.local_addr());

    // Committed rows survive the restart (durability half of 2.14): every
    // row inserted before shutdown — including dave from the raw-client
    // exchange — is still there.
    let selected = cli.sql("SELECT id, name FROM people WHERE id >= 2");
    let mut got = selected.rows.clone();
    got.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    assert_eq!(
        got,
        vec![
            vec![Value::Integer(2), Value::Text("bob".to_string())],
            vec![Value::Integer(3), Value::Text("carol".to_string())],
            vec![Value::Integer(4), Value::Text("dave".to_string())],
        ]
    );
    let tables = cli.sql(CLI_TABLES_SQL);
    assert_eq!(tables.rows, vec![vec![Value::Text("people".to_string())]]);

    server.shutdown().expect("clean shutdown");
}

/// Error requests surface their subsystem's registered code pair and never
/// kill the session (B10 error discipline).
#[test]
fn error_requests_carry_registered_pairs_and_session_survives() {
    let dir = TempDir::new().unwrap();
    let server = spawn_node(dir.path(), proto::DEFAULT_CHUNK_LEN);
    let mut cli = RawClient::connect(server.local_addr());
    cli.sql("CREATE TABLE people (id INT, name TEXT)")
        .expect("setup");

    // Parse error (input still lexes) → SQL front-end domain.
    let err = cli.sql("SELECT * FROM").expect_err("malformed input");
    assert_eq!(err.code_pair(), (0x0200, 0x0002));

    // Unsupported construct → SQL front-end domain.
    let err = cli
        .sql("SELECT DISTINCT id FROM people")
        .expect_err("unsupported");
    assert_eq!(err.code_pair(), (0x0200, 0x0003));

    // Unknown INSERT target table/column → catalog domain (C5).
    let err = cli
        .sql("INSERT INTO nobody VALUES (1)")
        .expect_err("unknown table");
    assert_eq!(err.code_pair(), (0x0400, 0x0005));
    let err = cli
        .sql("INSERT INTO people (ghost) VALUES (1)")
        .expect_err("unknown column");
    assert_eq!(err.code_pair(), (0x0400, 0x0006));

    // Unknown SELECT source → storage error wrapped by the executor seam.
    let err = cli.sql("SELECT * FROM ghost").expect_err("unknown source");
    assert_eq!(err.code_pair(), (0x0200, 0x000B));

    // The session still serves normal traffic afterwards.
    let ok = cli
        .sql("SELECT id FROM people WHERE id = 1")
        .expect("session alive");
    assert!(ok.rows.is_empty());
    assert_eq!(ok.columns[0].name, "id");

    server.shutdown().expect("clean shutdown");
}

/// A row too large for any single chunk fails with a clear WireEncode error
/// answered as an ErrorResponse — and the session keeps working (B5
/// invariant enforced end to end).
#[test]
fn oversized_row_gets_wire_encode_error_and_session_survives() {
    let dir = TempDir::new().unwrap();
    // Tiny chunk budget so a few-KB text row cannot fit any frame body.
    let server = spawn_node(dir.path(), 512);
    let mut cli = RawClient::connect(server.local_addr());

    cli.sql("CREATE TABLE big (payload TEXT)").expect("create");
    cli.sql("CREATE TABLE tiny (n INT)").expect("create");
    cli.sql("INSERT INTO big VALUES ('ok')")
        .expect("small insert");

    let huge = "x".repeat(4096);
    cli.sql(&format!("INSERT INTO big VALUES ('{huge}')"))
        .expect("large insert accepted pre-select");
    cli.sql("INSERT INTO tiny VALUES (1)").expect("tiny insert");

    let err = cli
        .sql("SELECT payload FROM big")
        .expect_err("oversized row cannot stream");
    assert_eq!(err.code_pair(), (0x0100, 0x000A)); // WireEncode
    assert!(err.message.contains("max_chunk_len"), "{}", err.message);

    // Same connection still serves requests within budget.
    let ok = cli
        .sql("SELECT n FROM tiny")
        .expect("session alive after error");
    assert_eq!(ok.rows, vec![vec![Value::Integer(1)]]);

    server.shutdown().expect("clean shutdown");
}

/// Crash-between-phases repair, catalog-ahead direction: the engine lost a
/// table the projection still lists (partition directory removed offline);
/// startup reconciliation drops the stale row.
#[test]
fn reconciliation_drops_stale_projection_rows_at_startup() {
    let dir = TempDir::new().unwrap();
    let server = spawn_node(dir.path(), proto::DEFAULT_CHUNK_LEN);
    let mut cli = RawClient::connect(server.local_addr());
    cli.sql("CREATE TABLE kv (k TEXT)").expect("create");
    cli.sql("INSERT INTO kv VALUES ('a')").expect("insert");
    drop(cli);
    server.shutdown().expect("clean shutdown");

    // Engine loses the partition while the node is down.
    std::fs::remove_dir_all(dir.path().join("main").join("kv")).unwrap();

    let server = spawn_node(dir.path(), proto::DEFAULT_CHUNK_LEN);
    let mut cli = RawClient::connect(server.local_addr());

    let err = cli.sql("SELECT * FROM kv").expect_err("stale row dropped");
    assert_eq!(err.code_pair(), (0x0200, 0x000B));

    let tables = cli.sql(CLI_TABLES_SQL).expect(".tables works");
    assert!(tables.rows.is_empty(), "projection matches engine truth");

    server.shutdown().expect("clean shutdown");
}

/// Crash-between-phases repair, engine-ahead direction: the catalog file is
/// lost while partitions survive; startup reconciliation re-registers the
/// engine tables and the data remains queryable.
#[test]
fn reconciliation_registers_engine_only_tables_at_startup() {
    let dir = TempDir::new().unwrap();
    let server = spawn_node(dir.path(), proto::DEFAULT_CHUNK_LEN);
    let mut cli = RawClient::connect(server.local_addr());
    cli.sql("CREATE TABLE kv (k TEXT, v INT)").expect("create");
    cli.sql("INSERT INTO kv VALUES ('a', 1)").expect("insert");
    drop(cli);
    server.shutdown().expect("clean shutdown");

    // Catalog projection lost; engine files remain.
    std::fs::remove_file(dir.path().join(catalog_persist::CATALOG_FILE)).unwrap();

    let server = spawn_node(dir.path(), proto::DEFAULT_CHUNK_LEN);
    let mut cli = RawClient::connect(server.local_addr());

    let selected = cli
        .sql("SELECT k, v FROM kv WHERE v > 0")
        .expect("engine truth restored into service");
    assert_eq!(
        selected.rows,
        vec![vec![Value::Text("a".to_string()), Value::Integer(1)]]
    );

    let tables = cli.sql(CLI_TABLES_SQL).expect(".tables works");
    assert_eq!(tables.rows, vec![vec![Value::Text("kv".to_string())]]);

    // The repaired projection was persisted.
    let catalog = catalog_persist::load(dir.path()).unwrap();
    assert!(catalog.database("main").unwrap().table("kv").is_ok());

    server.shutdown().expect("clean shutdown");
}
