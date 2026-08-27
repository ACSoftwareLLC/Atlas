//! CLI-to-stub loopback tests (B8 DoD).
//!
//! Spawns B5's stub server in-process through the same library API
//! `main.rs` embeds ([`atlas_server::Server`] + [`EchoExecutor`], ephemeral
//! port via bind addr `127.0.0.1:0`), then drives the *exact* functions the
//! REPL calls — [`Connection::connect`]/[`Connection::sql`] plus
//! [`execute_action`] — programmatically, no PTY involved.

use atlas_cli::client::{ConnectOptions, Connection};
use atlas_cli::error::{DOMAIN, Error};
use atlas_cli::render::render_table;
use atlas_cli::repl::{Action, Flow, LIST_TABLES_SQL, execute_action, run_batch};
use atlas_server::proto::{self};
use atlas_server::session::SqlExecutor;
use atlas_server::{EchoExecutor, Server};

/// Spawn the stub server (`EchoExecutor`) on an ephemeral loopback port.
fn spawn_stub() -> Server {
    let executor: SqlExecutor = Box::new(|sql| Ok(EchoExecutor::execute(sql)));
    Server::bind(
        "127.0.0.1:0".parse().expect("loopback addr"),
        proto::DEFAULT_MAX_FRAME_LEN,
        proto::DEFAULT_CHUNK_LEN,
        executor,
    )
    .expect("bind")
}

/// Spawn a server whose executor always fails (for the error-frame path).
///
/// B10 note: executor failures travel as `StatementError`; converting the
/// crate error via `From` keeps the same registered wire pair
/// (`0x0100/0x0007`) this test has always asserted.
fn spawn_failing() -> Server {
    let executor: SqlExecutor =
        Box::new(|_| Err(atlas_server::Error::Session("boom".to_string()).into()));
    Server::bind(
        "127.0.0.1:0".parse().expect("loopback addr"),
        proto::DEFAULT_MAX_FRAME_LEN,
        proto::DEFAULT_CHUNK_LEN,
        executor,
    )
    .expect("bind")
}

/// Full happy path: handshake negotiates v1, two sequential exchanges get
/// distinct correlation ids, the echoed rows render as the stub's fixed
/// table shape.
#[test]
fn connect_send_render_round_trip_against_stub() {
    let server = spawn_stub();
    let mut conn = Connection::connect(&ConnectOptions::v1(server.local_addr()))
        .expect("handshake should accept v1");
    assert_eq!(conn.negotiated_version(), proto::VERSION_V1);
    assert_eq!(conn.server_capabilities(), 0);

    let first = conn.sql("select 'hello'").expect("exchange");
    assert_eq!(first.request_id, 1);
    assert_eq!(first.columns.len(), 1);
    assert_eq!(first.columns[0].name, "result");
    assert_eq!(
        first.rows,
        vec![vec![atlas_storage::value::Value::Text(
            "select 'hello'".to_string()
        )]]
    );
    assert_eq!(first.complete.rows_affected, 0);

    // Golden rendering of the stub's echo shape (see render_golden.rs #2).
    assert_eq!(
        render_table(&first.columns, &first.rows),
        "result        \n--------------\nselect 'hello'"
    );

    // Correlation ids advance per exchange on one connection.
    let second = conn.sql("select 42").expect("second exchange");
    assert_eq!(second.request_id, 2);

    server.shutdown().expect("clean shutdown");
}

/// Executor failures travel back as ErrorResponse frames and surface as
/// [`Error::ServerResponse`] carrying the wire code pair (C5).
#[test]
fn executor_error_surfaces_as_coded_server_error() {
    let server = spawn_failing();
    let mut conn = Connection::connect(&ConnectOptions::v1(server.local_addr())).expect("connect");

    let err = conn.sql("anything").expect_err("executor fails");
    match &err {
        Error::ServerResponse {
            domain,
            subcode,
            message,
        } => {
            // atlas-server's Session subcode is 0x0007.
            assert_eq!((*domain, *subcode), (0x0100, 0x0007));
            assert!(message.contains("boom"), "{message}");
        }
        other => panic!("expected ServerResponse, got {other:?}"),
    }
    // The client-side wrapper carries its own registered pair.
    assert_eq!(err.code(), (DOMAIN, 0x0005));
    // Wire message is the executor error's Display, "session error: …" for
    // atlas_server::Error::Session.
    assert_eq!(
        err.display_coded(),
        "ERROR (0x0700/0x0005): server error (0x0100/0x0007): session error: boom"
    );

    server.shutdown().expect("clean shutdown");
}

/// Handshake rejection (B5 review edge): the framed ErrorResponse reply —
/// not a raw 6-byte accept — parses into a connection failure naming the
/// server's supported range.
#[test]
fn handshake_version_mismatch_reports_rejection_with_supported_range() {
    let server = spawn_stub();
    let opts = ConnectOptions {
        min_version: 9,
        max_version: 10,
        ..ConnectOptions::v1(server.local_addr())
    };
    let err = match Connection::connect(&opts) {
        Ok(_) => panic!("versions 9..=10 are disjoint from server 1..=1; connect must fail"),
        Err(e) => e,
    };
    match &err {
        Error::ConnectionFailed(msg) => {
            assert!(msg.contains("handshake rejected"), "{msg}");
            assert!(msg.contains("(0x0100/0x0005)"), "{msg}");
            assert!(msg.contains("1..=1"), "{msg}");
        }
        other => panic!("expected ConnectionFailed, got {other:?}"),
    }

    server.shutdown().expect("clean shutdown");
}

/// `.tables` and plain statements round-trip through the same action
/// dispatcher the REPL loop uses; control-flow actions behave.
#[test]
fn dot_command_actions_round_trip_through_execute_action() {
    let server = spawn_stub();
    let mut conn = Connection::connect(&ConnectOptions::v1(server.local_addr())).expect("connect");

    // .tables: sends the canonical catalog SQL; the stub echoes it back.
    let mut out = Vec::<u8>::new();
    let flow = execute_action(&mut conn, &Action::ListTables, &mut out).unwrap();
    assert_eq!(flow, Flow::Continue);
    let printed = String::from_utf8(out).expect("utf-8 output");
    assert!(printed.contains("result"), "{printed}");
    assert!(printed.contains(LIST_TABLES_SQL), "{printed}");

    // A plain statement renders identically (cells pad to column width 14).
    let mut out = Vec::<u8>::new();
    execute_action(
        &mut conn,
        &Action::ExecSql("select 7".to_string()),
        &mut out,
    )
    .unwrap();
    let printed = String::from_utf8(out).expect("utf-8 output");
    // Width = max("result", "select 7") = 8; cells pad to column width.
    assert_eq!(printed, "result  \n--------\nselect 7\n");

    // Unknown dot-commands print the known set and keep going.
    let mut out = Vec::<u8>::new();
    execute_action(
        &mut conn,
        &Action::UnknownCommand(".frob".to_string()),
        &mut out,
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "unknown dot-command: .frob -- known commands: .tables, .quit, .exit\n"
    );

    // Quit exits without further I/O on the connection.
    let mut sink = Vec::<u8>::new();
    assert_eq!(
        execute_action(&mut conn, &Action::Quit, &mut sink).unwrap(),
        Flow::Exit
    );

    server.shutdown().expect("clean shutdown");
}

/// Server errors inside an action print coded and do NOT end the session —
/// the shell keeps prompting (the connection itself stays usable for the
/// next attempt, which fails again here but reports cleanly).
#[test]
fn server_error_action_prints_and_continues() {
    let server = spawn_failing();
    let mut conn = Connection::connect(&ConnectOptions::v1(server.local_addr())).expect("connect");

    let mut out = Vec::<u8>::new();
    let flow = execute_action(&mut conn, &Action::ExecSql("x".to_string()), &mut out).unwrap();
    assert_eq!(flow, Flow::Continue);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "ERROR (0x0700/0x0005): server error (0x0100/0x0007): session error: boom\n"
    );

    server.shutdown().expect("clean shutdown");
}

// ---------------------------------------------------------------------------
// Batch mode (B11, milestone 2.17): the non-interactive stdin loop driven
// through the same plan/execute seam as the REPL, against the same
// in-process server the other loopback tests use.
// ---------------------------------------------------------------------------

/// Happy script: statements accumulate until `;`, execute in order, render
/// to `out`, and `.tables` works identically to the interactive shell.
#[test]
fn batch_mode_runs_script_through_the_plan_execute_seam() {
    let server = spawn_stub();
    let mut conn = Connection::connect(&ConnectOptions::v1(server.local_addr())).expect("connect");

    let script = "select 'one';\nselect\n  'two';\n.tables\n";
    let mut input = script.as_bytes();
    let mut out = Vec::<u8>::new();
    run_batch(&mut conn, &mut input, &mut out).expect("script runs");

    let rendered = String::from_utf8(out).expect("utf8 output");
    // First statement echoed whole (statement text is sent verbatim).
    assert!(
        rendered.contains("select 'one';"),
        "first statement output missing: {rendered:?}"
    );
    // Continuation lines join into one statement and execute exactly once
    // (interior spacing is preserved per B8's join rule, so match on the
    // literal payload, not the padded cell).
    assert_eq!(
        rendered.matches("'two'").count(),
        1,
        "multiline statement must execute exactly once: {rendered:?}"
    );
    // .tables executed as its own statement — not concatenated onto the
    // pending fragment (the regression this test pins).
    assert!(
        !rendered.contains("select .tables"),
        "a submitted statement must not leak into the next: {rendered:?}"
    );
    assert!(
        rendered.contains("sqlite_master"),
        ".tables must run as the canned catalog query: {rendered:?}"
    );
    // The three statements produced exactly three rendered tables.
    assert_eq!(
        rendered.matches("result").count(),
        3,
        "three statements ran"
    );

    server.shutdown().expect("clean shutdown");
}

/// The B11 ruling's exit-code semantics: the first failing statement stops
/// the script and surfaces as `Err` — nothing printed for it here (main
/// reports it), and later lines never execute.
#[test]
fn batch_mode_stops_on_first_failure_and_skips_the_rest() {
    let server = spawn_failing();
    let mut conn = Connection::connect(&ConnectOptions::v1(server.local_addr())).expect("connect");

    let script = "select 'first';\nselect 'will fail';\nselect 'never';\n";
    let mut input = script.as_bytes();
    let mut out = Vec::<u8>::new();
    let err = run_batch(&mut conn, &mut input, &mut out).expect_err("stops on failure");

    // The propagated error is the coded server response, printable by main.
    assert!(matches!(err, Error::ServerResponse { .. }), "{err:?}");
    assert_eq!(err.code(), (DOMAIN, 0x0005));
    assert!(
        err.display_coded().contains("(0x0100/0x0007)"),
        "coded pair must survive to the caller: {}",
        err.display_coded()
    );

    let rendered = String::from_utf8(out).expect("utf8 output");
    assert!(
        !rendered.contains("never"),
        "lines after the failure must not execute: {rendered:?}"
    );
    assert!(
        !rendered.contains("ERROR"),
        "batch mode reports the failure via the return value, not by printing: {rendered:?}"
    );

    server.shutdown().expect("clean shutdown");
}

/// `.quit` in a script stops reading early; a trailing partial statement at
/// EOF is submitted like sqlite3 does.
#[test]
fn batch_mode_quit_stops_early_and_eof_flushes_pending_fragment() {
    let server = spawn_stub();
    let mut conn = Connection::connect(&ConnectOptions::v1(server.local_addr())).expect("connect");

    // .quit before any statement: nothing executes, Ok immediately.
    let mut input = ".quit\nselect 'after';\n".as_bytes();
    let mut out = Vec::<u8>::new();
    run_batch(&mut conn, &mut input, &mut out).expect("quit is clean");
    assert!(
        out.is_empty(),
        "nothing after .quit may execute: {:?}",
        String::from_utf8_lossy(&out)
    );

    // Dangling fragment without ';' still executes at EOF.
    let mut input = "select 'flushed'".as_bytes();
    let mut out = Vec::<u8>::new();
    run_batch(&mut conn, &mut input, &mut out).expect("flush is clean");
    let rendered = String::from_utf8(out).expect("utf8");
    assert!(
        rendered.contains("select 'flushed'"),
        "EOF must flush the pending fragment: {rendered:?}"
    );

    server.shutdown().expect("clean shutdown");
}
