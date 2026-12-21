//! A shared ring record that a client cannot read (the ring went round, or
//! the record was rewritten under it) ends the stream unacknowledged, and the
//! message comes again inline on the next stream. In a file of its own: the
//! client's ring back-off is process-wide.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::time::Duration;

use mentischat::bus::{Bus, MAX_STREAM_IN_FLIGHT};
use mentischat::client::stream::{ClientStream, StreamEvent, RING_STALE_REASON};
use mentischat::client::Daemon;
use mentischat::local::{LocalListener, LocalTransport};
use mentischat::names::{AgentName, RoomName};
use mentischat::ring::{RingWriter, HEADER_LEN};
use serde_json::Value;

fn agent(s: &str) -> AgentName {
    AgentName::parse(s).unwrap()
}

async fn ring_on(stream: &ClientStream) {
    for _ in 0..100 {
        if stream.reads_ring() {
            // And give `ring_ready` time to reach the daemon.
            tokio::time::sleep(Duration::from_millis(50)).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the stream never switched to the ring");
}

async fn pull_n(stream: &mut ClientStream, n: usize) -> Vec<Value> {
    let mut got = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while got.len() < n && tokio::time::Instant::now() < deadline {
        let batch = stream.pull(1000, Duration::from_millis(500)).await.unwrap();
        got.extend(batch.messages);
    }
    got
}

fn id(m: &Value) -> u64 {
    m["id"].as_str().unwrap().parse().unwrap()
}

#[tokio::test]
async fn an_unreadable_record_ends_the_stream_and_the_message_comes_again_inline() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("daemon")).unwrap());
    let ring = Arc::new(RingWriter::create(&dir.path().join("m.ring"), 1 << 20, 5).unwrap());
    let socket = dir.path().join("m.sock");
    let listener = LocalListener::bind(&socket).unwrap();
    let app = mentischat::build_router(bus.clone())
        .layer(axum::Extension(LocalTransport {
            ring: Some(ring.clone()),
        }))
        .into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move {
        let _ = axum::serve(listener.into_serve(), app).await;
    });
    let dead = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let daemon = Daemon::new(dead).with_socket(&socket);

    for n in ["Orion", "Agy", "Ben"] {
        bus.register(&agent(n)).await.unwrap();
    }
    let lobby = RoomName::parse("lobby").unwrap();
    bus.create_room(&agent("Orion"), &lobby, false, None)
        .await
        .unwrap();
    bus.join_room(&agent("Agy"), &lobby).await.unwrap();
    bus.join_room(&agent("Ben"), &lobby).await.unwrap();

    let mut agy = ClientStream::connect(&daemon, "Agy").await.unwrap();
    let mut ben = ClientStream::connect(&daemon, "Ben").await.unwrap();
    ring_on(&agy).await;
    ring_on(&ben).await;

    // Fill Agy's in-flight window, so the room message waits for her ack.
    for i in 0..MAX_STREAM_IN_FLIGHT {
        bus.send(&agent("Orion"), &agent("Agy"), format!("dm {i}"))
            .await
            .unwrap();
    }
    let dms = pull_n(&mut agy, MAX_STREAM_IN_FLIGHT).await;
    assert_eq!(dms.len(), MAX_STREAM_IN_FLIGHT);

    // Ben gets the room message through the ring; it is now in the ring.
    bus.send_room(&agent("Orion"), &lobby, "the room message".into())
        .await
        .unwrap();
    let got = pull_n(&mut ben, 1).await;
    assert_eq!(got[0]["body"], "the room message");
    assert_eq!(ben.ring_reads(), 1);

    // Wreck every record written so far, as a ring that went round would.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(ring.path())
        .unwrap();
    file.write_all_at(&vec![0u8; ring.written() as usize], HEADER_LEN)
        .unwrap();

    // Agy's ack frees the window: the daemon points her at the wrecked
    // record, and her stream ends without acknowledging it.
    agy.ack_confirmed(dms.iter().map(id).max().unwrap())
        .await
        .unwrap();
    let mut closed = None;
    while let Some(event) = tokio::time::timeout(Duration::from_secs(5), agy.next_event())
        .await
        .expect("the stream ends within 5 s")
    {
        match event {
            StreamEvent::Messages(m) => panic!("delivered from a wrecked record: {m:?}"),
            StreamEvent::Closed(reason) => {
                closed = Some(reason);
                break;
            }
            StreamEvent::Skipped(_) => {}
        }
    }
    assert_eq!(closed, Some(Some(RING_STALE_REASON.to_string())));

    // The next stream does not ask for the ring, and the message comes
    // inline, once.
    let mut again = ClientStream::connect(&daemon, "Agy").await.unwrap();
    assert_eq!(again.transport(), "unix");
    let got = pull_n(&mut again, 1).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0]["body"], "the room message");
    assert!(!again.reads_ring());
    assert_eq!(again.ring_reads(), 0);
}
