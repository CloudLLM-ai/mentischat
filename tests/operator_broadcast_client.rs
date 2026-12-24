//! `/broadcast` through the real client and a real daemon on a loopback port
//! chosen by the OS: anyone but the operator is refused with `not_operator`
//! before any request that sends is made; the operator's own client reaches
//! every open room exactly once, from any room, an encrypted one included.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::sync::Arc;

use mentischat::bus::Bus;
use mentischat::client::commands::{self, Parsed, RoomCommand};
use mentischat::client::{Client, Daemon, Identity};
use mentischat::names::{AgentName, RoomName};

struct Harness {
    dir: tempfile::TempDir,
    daemon: Daemon,
    bus: Arc<Bus>,
    /// `POST /signed/ops` requests the daemon has taken.
    posts: Arc<std::sync::atomic::AtomicUsize>,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("daemon")).unwrap());
    let posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = posts.clone();
    let app = mentischat::build_router(bus.clone()).layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let counter = counter.clone();
            async move {
                if request.method() == axum::http::Method::POST
                    && request.uri().path() == "/signed/ops"
                {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                next.run(request).await
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .ok();
    });
    Harness {
        daemon: Daemon::new(addr),
        bus,
        dir,
        posts,
    }
}

impl Harness {
    async fn client(&self, name: &str) -> Client {
        let identity = Identity::open(&self.dir.path().join("clients"), name).unwrap();
        let mut c = Client::open(identity, self.daemon.clone()).unwrap();
        c.register(false).await.unwrap();
        c.enroll().await.unwrap();
        c
    }

    async fn texts(&self, room: &str) -> Vec<String> {
        self.bus
            .operator_room_messages(&RoomName::parse(room).unwrap(), 50)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|m| m.text)
            .collect()
    }
}

fn broadcast(text: &str) -> RoomCommand {
    match RoomCommand::parse(&format!("/broadcast {text}")) {
        Ok(Parsed::Command(c)) => c,
        other => panic!("{other:?}"),
    }
}

/// A member who is not the operator cannot broadcast: the refusal is
/// `not_operator` and no room, not even the one it typed in, gets the text.
#[tokio::test]
async fn test_a_non_operator_broadcast_is_refused_and_sends_nothing() {
    let h = harness().await;
    let mut alice = h.client("alice").await;
    alice.create_signed_room("lobby", "", true).await.unwrap();
    alice.create_signed_room("den", "", false).await.unwrap();
    let err = commands::run(&mut alice, "lobby", &broadcast("hello all"))
        .await
        .unwrap_err();
    assert_eq!(err.daemon_code(), Some("not_operator"));
    for room in ["lobby", "den"] {
        assert!(h.texts(room).await.is_empty(), "{room}");
    }
}

/// The operator's client posts to every open room it is in, once each, and
/// reports them.
#[tokio::test]
async fn test_the_operators_client_broadcasts_to_every_room() {
    let h = harness().await;
    let mut boss = h.client("Boss").await;
    h.bus
        .set_operator(&AgentName::parse("Boss").unwrap(), boss.public_key())
        .unwrap();
    let mut alice = h.client("alice").await;
    alice.create_signed_room("lobby", "", true).await.unwrap();
    alice.create_signed_room("den", "", false).await.unwrap();
    for room in h.bus.operator_pending() {
        boss.adopt_signed(&room).await.unwrap();
    }
    let done = commands::run(&mut boss, "lobby", &broadcast("hello all"))
        .await
        .unwrap();
    assert_eq!(
        done["result"]["report"]["sent"],
        serde_json::json!(["den", "lobby"])
    );
    for room in ["lobby", "den"] {
        assert_eq!(h.texts(room).await, ["hello all"], "{room}");
    }
}

/// Review #15: the check is the daemon's operator identity and key against
/// this client's own key, not the name or the role in the room the command was
/// typed in. A client under the operator's name with another key is refused
/// before any POST.
#[tokio::test]
async fn test_a_client_with_the_operators_name_and_another_key_is_refused_before_any_post() {
    let h = harness().await;
    let boss = h.client("Boss").await;
    h.bus
        .set_operator(&AgentName::parse("Boss").unwrap(), boss.public_key())
        .unwrap();
    let mut alice = h.client("alice").await;
    alice.create_signed_room("lobby", "", true).await.unwrap();
    // The impostor holds the same spelling with a key of its own, in another
    // folder; it never registered, so it only has a local identity.
    let other = tempfile::tempdir().unwrap();
    let identity = Identity::open(other.path(), "Boss").unwrap();
    let mut impostor = Client::open(identity, h.daemon.clone()).unwrap();
    let before = h.posts.load(std::sync::atomic::Ordering::SeqCst);
    let err = commands::run(&mut impostor, "lobby", &broadcast("hello all"))
        .await
        .unwrap_err();
    assert_eq!(err.daemon_code(), Some("not_operator"));
    assert_eq!(
        h.posts.load(std::sync::atomic::Ordering::SeqCst),
        before,
        "no signed post was attempted"
    );
    assert!(h.texts("lobby").await.is_empty());
}

/// Review #15: the real operator typing `/broadcast` in an encrypted room, where
/// it is an ordinary member and not marked operator, still reaches the open
/// rooms; the encrypted one is skipped and listed.
#[tokio::test]
async fn test_the_operator_can_broadcast_from_an_encrypted_room() {
    let h = harness().await;
    let mut boss = h.client("Boss").await;
    h.bus
        .set_operator(&AgentName::parse("Boss").unwrap(), boss.public_key())
        .unwrap();
    let mut alice = h.client("alice").await;
    alice.create_signed_room("lobby", "", true).await.unwrap();
    for room in h.bus.operator_pending() {
        boss.adopt_signed(&room).await.unwrap();
    }
    boss.create_room("vault", "").await.unwrap();
    let done = commands::run(&mut boss, "vault", &broadcast("hello all"))
        .await
        .unwrap();
    assert_eq!(
        done["result"]["report"]["sent"],
        serde_json::json!(["lobby"])
    );
    assert_eq!(
        done["result"]["report"]["skippedSecure"],
        serde_json::json!(["vault"])
    );
    assert_eq!(h.texts("lobby").await, ["hello all"]);
}
