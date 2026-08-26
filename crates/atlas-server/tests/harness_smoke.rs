//! Harness smoke and stress tests for B7 (milestone step 1.13 DoD).
//!
//! DoD (`docs/BATCHES.md` §Wave 2): "harness spawns/stops nodes in a nextest
//! integration test with no port collisions under parallel runs." Ephemeral
//! binding makes collisions impossible by construction; these tests prove it
//! empirically at two widths — 3 nodes (smoke) and 8 nodes spawned from
//! concurrent threads (stress) — under nextest's default parallel execution.
//!
//! All traffic exercises B5's stub executor end to end over real TCP: ATLP
//! handshake, correlated [`SqlRequest`], schema → rows → completion stream.

mod harness;

use std::collections::HashSet;
use std::net::SocketAddr;

use atlas_storage::value::Value;

use harness::{NodeHandle, assert_port_released, start_default_node};

/// Smoke width: spawn 3 placeholder nodes simultaneously, query each through
/// its own client, assert distinct ephemeral ports and clean shutdown.
#[test]
fn harness_spawns_three_nodes_with_distinct_ports_and_clean_shutdown() {
    let nodes: Vec<NodeHandle> = (0..3).map(|_| start_default_node()).collect();

    let ports: HashSet<u16> = nodes.iter().map(NodeHandle::port).collect();
    assert_eq!(
        ports.len(),
        3,
        "ephemeral ports must be distinct: {ports:?}"
    );

    // Each node echoes its own marker back — proves clients reached distinct
    // live listeners rather than one shared socket.
    for (i, node) in nodes.iter().enumerate() {
        let mut client = node.client();
        assert_eq!(client.protocol_version(), atlas_server_proto_version());
        let sql = format!("select 'node-{i}'");
        let set = client.sql(&sql);
        assert_eq!(set.columns.len(), 1);
        assert_eq!(set.columns[0].name, "result");
        assert_eq!(
            set.rows,
            vec![vec![Value::Text(sql)]],
            "node {} echoed the wrong payload",
            node.node_id()
        );
    }

    // Explicit deterministic stop: flag set, thread joined, port released.
    let addrs: Vec<SocketAddr> = nodes.iter().map(NodeHandle::addr).collect();
    for node in nodes {
        node.shutdown();
    }
    for addr in &addrs {
        assert_port_released(*addr);
    }
}

/// Stress width: 8 nodes spawned from concurrent threads — the same race
/// shape nextest parallel test processes produce — then full round-trips and
/// mass cleanup through plain drops.
#[test]
fn eight_nodes_spawned_concurrently_show_no_port_collisions() {
    let nodes: Vec<NodeHandle> = std::thread::scope(|scope| {
        let spawned: Vec<_> = (0..8).map(|_| scope.spawn(start_default_node)).collect();
        spawned
            .into_iter()
            .map(|handle| handle.join().expect("harness node spawn thread panicked"))
            .collect()
    });

    let ports: HashSet<u16> = nodes.iter().map(NodeHandle::port).collect();
    assert_eq!(
        ports.len(),
        8,
        "8 concurrent nodes must hold distinct ports"
    );

    for (i, node) in nodes.iter().enumerate() {
        let mut client = node.client();
        let sql = format!("select 'stress-{i}'");
        let set = client.sql(&sql);
        assert_eq!(set.rows, vec![vec![Value::Text(sql)]]);
    }

    // Drop path this time: every handle cleans up deterministically without
    // an explicit shutdown call.
    let addrs: Vec<SocketAddr> = nodes.iter().map(NodeHandle::addr).collect();
    drop(nodes);
    for addr in &addrs {
        assert_port_released(*addr);
    }
}

/// Deterministic cleanup contract of [`NodeHandle::drop`]: after a handle is
/// dropped the listener port refuses connections and the private temp data
/// directory is gone from disk.
#[test]
fn dropped_node_releases_port_and_removes_temp_dir() {
    let (addr, data_dir);

    {
        let node = start_default_node();
        addr = node.addr();
        data_dir = node.data_dir().to_path_buf();

        let mut client = node.client();
        client.sql("select 'pre-drop'");
        assert!(
            data_dir.exists(),
            "temp data dir should exist while running"
        );
    } // handle dropped here: shutdown flag, join, port release, dir removal

    assert_port_released(addr);
    assert!(
        !data_dir.exists(),
        "temp data dir {data_dir:?} must be removed on drop"
    );
}

/// The negotiated version constant, re-exported for the assertion above so
/// tests read against the codec's own definition rather than a literal.
fn atlas_server_proto_version() -> u16 {
    atlas_server::proto::VERSION_V1
}
