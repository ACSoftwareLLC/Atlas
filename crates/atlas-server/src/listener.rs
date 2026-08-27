//! TCP listener and server shell (milestone 2.12).
//!
//! Binds per [`crate::config::Config`] (loopback default per ADR-0008 §5;
//! `bind_port = 0` yields an ephemeral port whose real address is exposed
//! through [`Server::local_addr`] for the test harness), then accepts
//! connections until [`Server::shutdown`] or drop.
//!
//! **Concurrency ruling:** std::net plus one OS thread per inbound
//! connection. ADR-0010 permits an async runtime for the shell but does not
//! require one; plain threads are the simplest compliant choice for v0 and
//! keep the whole crate runtime-free. The codec ([`crate::proto`]) stays
//! pure byte-level I/O either way.
//!
//! Shutdown is cooperative: the flag is checked between accepts and between
//! frames, so a frame already received always finishes before its connection
//! closes.

use crate::{
    Error, Result,
    session::{self, SqlExecutor},
};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// How long the accept loop parks between polls of the nonblocking listener.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// A running node listener: bound socket, accept thread, shared shutdown
/// flag (milestone 2.12).
pub struct Server {
    shutdown: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    local_addr: SocketAddr,
}

impl Server {
    /// Bind `addr` and start the accept loop on a dedicated thread.
    ///
    /// `executor` is the pluggable SQL seam (`NodeExecutor` in production
    /// since B10; `EchoExecutor` remains for protocol tests).
    /// `max_frame_len`/`max_chunk_len` come from config and are enforced per
    /// connection (ADR-0008 §3/§4).
    pub fn bind(
        addr: SocketAddr,
        max_frame_len: u32,
        max_chunk_len: u32,
        executor: SqlExecutor,
    ) -> Result<Self> {
        let listener = TcpListener::bind(addr).map_err(|source| Error::BindFailed {
            addr: addr.to_string(),
            source,
        })?;
        listener
            .set_nonblocking(true)
            .map_err(|e| Error::Session(format!("failed to set listener nonblocking: {e}")))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| Error::Session(format!("failed to read listener address: {e}")))?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);
        let accept_thread = thread::Builder::new()
            .name("atlas-accept".to_string())
            .spawn(move || {
                accept_loop(
                    listener,
                    thread_shutdown,
                    max_frame_len,
                    max_chunk_len,
                    Arc::new(executor),
                );
            })
            .map_err(|e| Error::Session(format!("failed to spawn accept thread: {e}")))?;

        Ok(Self {
            shutdown,
            accept_thread: Some(accept_thread),
            local_addr,
        })
    }

    /// The address the listener actually bound — resolves the ephemeral port
    /// when configured with `bind_port = 0`.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Request graceful shutdown and wait for the accept loop to exit.
    ///
    /// Already-established sessions finish their current frame and close
    /// cooperatively; this call only joins the accept thread.
    pub fn shutdown(mut self) -> Result<()> {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.accept_thread.take() {
            handle
                .join()
                .map_err(|_| Error::Shutdown("accept thread panicked".to_string()))?;
        }
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Dropping without an explicit shutdown still stops the accept loop
        // promptly; the thread detaches after observing the flag.
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

fn accept_loop(
    listener: TcpListener,
    shutdown: Arc<AtomicBool>,
    max_frame_len: u32,
    max_chunk_len: u32,
    executor: Arc<SqlExecutor>,
) {
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, peer)) => {
                tracing::debug!(%peer, "connection accepted");
                let shutdown = Arc::clone(&shutdown);
                let executor = Arc::clone(&executor);
                let _ = thread::Builder::new()
                    .name("atlas-session".to_string())
                    .spawn(move || {
                        serve_connection(stream, shutdown, max_frame_len, max_chunk_len, executor);
                    });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL_INTERVAL);
            }
            Err(source) => {
                // Transient accept failures must not kill the listener; log
                // and back off briefly.
                tracing::warn!(error = %source, "accept failed");
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn serve_connection(
    mut stream: TcpStream,
    shutdown: Arc<AtomicBool>,
    max_frame_len: u32,
    max_chunk_len: u32,
    executor: Arc<SqlExecutor>,
) {
    stream
        .set_nodelay(true)
        .map_err(|e| Error::Session(format!("failed to set TCP_NODELAY: {e}")))
        .and_then(|_| {
            session::run_session(
                &mut stream,
                &shutdown,
                max_frame_len,
                max_chunk_len,
                executor.as_ref(),
            )
        })
        .unwrap_or_else(|e| tracing::debug!(error = %e, "session ended"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto;
    use crate::proto::message;
    use crate::session::EchoExecutor;
    use atlas_storage::value::Value;
    use std::io::{Read, Write};
    use std::sync::mpsc;

    fn stub_executor() -> SqlExecutor {
        Box::new(|sql| Ok(EchoExecutor::execute(sql)))
    }

    /// Handshake as a client would, returning the negotiated version.
    fn handshake(stream: &mut TcpStream, min: u16, max: u16) -> proto::HandshakeResponse {
        stream
            .write_all(&proto::encode_handshake_request(&proto::HandshakeRequest {
                min_version: min,
                max_version: max,
                capabilities: 0,
            }))
            .expect("handshake write");
        let mut preamble = [0u8; 6];
        stream.read_exact(&mut preamble).expect("handshake reply");
        let version = u16::from_be_bytes([preamble[0], preamble[1]]);
        assert_eq!(version, proto::VERSION_V1, "v1 server negotiates v1");
        proto::HandshakeResponse::Accepted {
            version,
            capabilities: u32::from_be_bytes([preamble[2], preamble[3], preamble[4], preamble[5]]),
        }
    }

    fn send_sql(stream: &mut TcpStream, request_id: u64, sql: &str) {
        let body = message::encode_sql_request(&message::SqlRequest {
            request_id,
            sql: sql.to_string(),
        });
        proto::write_frame(
            stream,
            message::MessageType::SqlRequest as u16,
            &body,
            proto::DEFAULT_MAX_FRAME_LEN,
        )
        .expect("frame write");
    }

    /// Read exactly one reply frame from the client side.
    fn read_reply(stream: &mut TcpStream) -> proto::Frame {
        proto::read_frame(stream, proto::DEFAULT_MAX_FRAME_LEN)
            .expect("reply read")
            .expect("stream should not be closed")
    }

    fn spawn_server(executor: SqlExecutor) -> Server {
        Server::bind(
            "127.0.0.1:0".parse().expect("loopback addr"),
            proto::DEFAULT_MAX_FRAME_LEN,
            proto::DEFAULT_CHUNK_LEN,
            executor,
        )
        .expect("bind")
    }

    /// DoD: two concurrent loopback sessions against the stub over a real
    /// ephemeral port, interleaved, each with correct correlation ids.
    #[test]
    fn two_loopback_sessions_run_concurrently_against_stub() {
        let server = spawn_server(stub_executor());
        let addr = server.local_addr();

        let mut s1 = TcpStream::connect(addr).expect("connect 1");
        let mut s2 = TcpStream::connect(addr).expect("connect 2");
        handshake(&mut s1, proto::VERSION_V1, proto::VERSION_V1);
        handshake(&mut s2, proto::VERSION_V1, proto::VERSION_V1);

        send_sql(&mut s1, 101, "select 'one'");
        send_sql(&mut s2, 202, "select 'two'");
        // Interleave reads so both sessions are demonstrably live at once.
        let r2 = read_reply(&mut s2);
        let r1 = read_reply(&mut s1);
        assert_eq!(r2.message_type, message::MessageType::ResultSchema as u16);
        assert_eq!(r1.message_type, message::MessageType::ResultSchema as u16);

        // Drain both streams to their completion frames and check echoes.
        for (stream, id, needle) in [
            (&mut s1, 101u64, "select 'one'"),
            (&mut s2, 202, "select 'two'"),
        ] {
            let rows = read_reply(stream);
            let done = read_reply(stream);
            assert_eq!(
                done.message_type,
                message::MessageType::QueryComplete as u16
            );
            let complete = message::decode_query_complete(&done.body).unwrap();
            assert_eq!(complete.request_id, id);
            let chunk = message::decode_rows_chunk(&rows.body).unwrap();
            assert_eq!(
                chunk.rows,
                vec![vec![Value::Text(needle.to_string())]],
                "stub echoes {needle}"
            );
        }

        server.shutdown().expect("clean shutdown");
    }

    /// DoD: handshake version mismatch — server answers with a clean
    /// unsupported-version error frame carrying its supported range, then
    /// closes.
    #[test]
    fn handshake_version_mismatch_gets_error_frame_then_close() {
        let server = spawn_server(stub_executor());
        let addr = server.local_addr();

        let mut stream = TcpStream::connect(addr).expect("connect");
        stream
            .write_all(&proto::encode_handshake_request(&proto::HandshakeRequest {
                min_version: 9,
                max_version: 10,
                capabilities: 0,
            }))
            .expect("handshake write");

        let err_frame = proto::read_frame(&mut stream, proto::DEFAULT_MAX_FRAME_LEN)
            .expect("error frame readable")
            .expect("server sends error frame before closing");
        assert_eq!(
            err_frame.message_type,
            message::MessageType::ErrorResponse as u16
        );
        let err = message::decode_error_response(&err_frame.body).unwrap();
        assert_eq!(err.domain, crate::error::DOMAIN);
        assert_eq!(err.subcode, 0x0005); // Handshake
        assert!(err.message.contains("9..=10"), "{}", err.message);
        assert!(err.message.contains("1..=1"), "{}", err.message);

        // Server closes after the rejection: next read hits EOF.
        let mut eof = [0u8; 1];
        let n = stream.read(&mut eof).expect("eof read");
        assert_eq!(n, 0, "connection should be closed");

        server.shutdown().expect("clean shutdown");
    }

    /// A client below the server range is likewise refused (older client ↔
    /// newer server direction of ADR-0002's compatibility rule).
    #[test]
    fn handshake_version_mismatch_refuses_older_client_too() {
        let server = spawn_server(stub_executor());
        let mut stream = TcpStream::connect(server.local_addr()).expect("connect");
        stream
            .write_all(&proto::encode_handshake_request(&proto::HandshakeRequest {
                min_version: 0,
                max_version: 0,
                capabilities: 0,
            }))
            .expect("handshake write");
        let err_frame = proto::read_frame(&mut stream, proto::DEFAULT_MAX_FRAME_LEN)
            .expect("readable")
            .expect("error frame");
        let err = message::decode_error_response(&err_frame.body).unwrap();
        assert_eq!(err.subcode, 0x0005);
        server.shutdown().expect("clean shutdown");
    }

    /// An unknown request type mid-session gets the unsupported-request
    /// error echoing the correlation id, and the session keeps working
    /// afterwards (ADR-0008 §2).
    #[test]
    fn unknown_type_is_answered_and_session_survives() {
        let server = spawn_server(stub_executor());
        let addr = server.local_addr();

        let mut stream = TcpStream::connect(addr).expect("connect");
        handshake(&mut stream, proto::VERSION_V1, proto::VERSION_V1);

        let mut body = Vec::new();
        body.extend_from_slice(&55u64.to_be_bytes());
        body.extend_from_slice(b"mystery");
        proto::write_frame(&mut stream, 0xBEEF, &body, proto::DEFAULT_MAX_FRAME_LEN)
            .expect("unknown frame write");

        let reply = read_reply(&mut stream);
        assert_eq!(
            reply.message_type,
            message::MessageType::ErrorResponse as u16
        );
        let err = message::decode_error_response(&reply.body).unwrap();
        assert_eq!(err.request_id, 55);
        assert_eq!(err.code_pair(), (crate::error::DOMAIN, 0x0009));

        // The same connection still serves normal traffic afterwards.
        send_sql(&mut stream, 56, "still alive");
        let schema = read_reply(&mut stream);
        assert_eq!(
            schema.message_type,
            message::MessageType::ResultSchema as u16
        );

        server.shutdown().expect("clean shutdown");
    }

    /// A length field beyond the session cap is a protocol error: the server
    /// tears the connection down instead of allocating (ADR-0008 §3).
    #[test]
    fn over_cap_length_tears_down_connection() {
        let server = Server::bind(
            "127.0.0.1:0".parse().unwrap(),
            64, // tiny cap to make the test cheap
            proto::DEFAULT_CHUNK_LEN,
            stub_executor(),
        )
        .unwrap();
        let mut stream = TcpStream::connect(server.local_addr()).unwrap();
        handshake(&mut stream, proto::VERSION_V1, proto::VERSION_V1);

        let hostile: [u8; 4] = 65u32.to_be_bytes(); // just past cap 64
        stream.write_all(&hostile).expect("write hostile length");

        let mut eof = [0u8; 1];
        let n = stream.read(&mut eof).expect("eof read");
        assert_eq!(n, 0, "server must close on cap violation");

        server.shutdown().expect("clean shutdown");
    }

    /// DoD: shutdown — the accept loop exits (new connections eventually
    /// refused), and a frame already received completes before its session
    /// closes, even when the flag is raised mid-execution.
    #[test]
    fn shutdown_stops_accepts_and_in_flight_frame_completes() {
        // Gate executor: signals entry, then blocks until released.
        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        // SqlExecutor is Send + Sync, so the release receiver travels behind
        // a Mutex (Receiver alone is not Sync).
        let release_rx = std::sync::Mutex::new(release_rx);
        let gated: SqlExecutor = Box::new(move |_sql| {
            entered_tx.send(()).expect("gate signal");
            release_rx
                .lock()
                .expect("gate lock")
                .recv()
                .expect("gate release");
            Ok(EchoExecutor::execute("gated"))
        });

        let server = spawn_server(gated);
        let addr = server.local_addr();
        let mut stream = TcpStream::connect(addr).expect("connect");
        handshake(&mut stream, proto::VERSION_V1, proto::VERSION_V1);
        send_sql(&mut stream, 7, "in flight");

        // Wait until the executor holds the frame before raising the flag.
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("executor reached");

        server.shutdown().expect("shutdown while frame in flight");

        // Release the gate; the in-flight frame must still complete.
        release_tx.send(()).expect("release");
        let schema = read_reply(&mut stream);
        assert_eq!(
            schema.message_type,
            message::MessageType::ResultSchema as u16
        );
        let _rows = read_reply(&mut stream);
        let done = read_reply(&mut stream);
        let complete = message::decode_query_complete(&done.body).unwrap();
        assert_eq!(complete.request_id, 7);

        // The accept loop has exited: connects fail once the OS backlog
        // drains. Retry against a deadline rather than assuming timing.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut refused = false;
        while std::time::Instant::now() < deadline {
            match TcpStream::connect(addr) {
                Ok(probe) => {
                    // Backlog may still hold the connection briefly; close
                    // and retry.
                    drop(probe);
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    refused = true;
                    break;
                }
            }
        }
        assert!(refused, "listener should refuse connections after shutdown");
    }

    /// The real bound address is discoverable when configured with port 0
    /// (harness requirement, milestone 1.10 convention).
    #[test]
    fn ephemeral_bind_exposes_real_address() {
        let server = spawn_server(stub_executor());
        assert_ne!(server.local_addr().port(), 0);
        server.shutdown().unwrap();
    }
}
