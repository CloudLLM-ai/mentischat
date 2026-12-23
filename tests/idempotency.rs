//! Lost send replies and journal recovery (#49).
mod common;
use common::name;
use mentischat::{bus::Bus, tools::send_message};
use serde_json::json;

#[tokio::test]
async fn lost_reply() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let req = json!({"from":"Ann","to":"Bob","body":"hello","idempotency_key":"one"});
    let mut first = send_message(&bus, &req).await.unwrap();
    let retry = send_message(&bus, &req).await.unwrap();
    assert_eq!(
        bus.check_inbox(&name("Bob"), 0)
            .await
            .unwrap()
            .messages
            .len(),
        1
    );
    first["repeat"] = json!(true);
    assert_eq!(retry, first);
}

use common::room;
use mentischat::bus::{JournalConfig, JournalSync, STORE_FILE};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

#[tokio::test]
async fn restart_restores_direct_and_room_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        Bus::new(dir.path())
            .unwrap()
            .with_store(&dir.path().join(STORE_FILE))
            .unwrap()
            .with_journal(JournalConfig {
                sync: JournalSync::Full,
                ..Default::default()
            })
            .unwrap()
    };
    let bus = open();
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.create_room(&name("Ann"), &room("lobby"), false, None)
        .await
        .unwrap();
    bus.join_room(&name("Bob"), &room("lobby")).await.unwrap();
    let requests = [
        json!({"from":"Ann","to":"Bob","body":"hello","idempotency_key":"one"}),
        json!({"from":"Ann","room":"lobby","body":"world","idempotency_key":"two"}),
    ];
    let mut receipts = Vec::new();
    for req in &requests {
        receipts.push(send_message(&bus, req).await.unwrap());
    }
    drop(bus); // No close or snapshot.
    let bus = open();
    for (req, mut first) in requests.iter().zip(receipts) {
        first["repeat"] = json!(true);
        assert_eq!(send_message(&bus, req).await.unwrap(), first);
    }
    assert_eq!(
        bus.check_inbox(&name("Bob"), 0)
            .await
            .unwrap()
            .messages
            .len(),
        2
    );
}

#[tokio::test]
async fn sender_scope_conflicts_eviction_and_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let now = Arc::new(AtomicU64::new(1_000_000));
    let clock = now.clone();
    let bus = Bus::new(dir.path())
        .unwrap()
        .with_clock(move || clock.load(Ordering::Relaxed));
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let req = json!({"from":"Ann","to":"Bob","body":"hello","idempotency_key":"one"});
    let first = send_message(&bus, &req).await.unwrap();
    let mut changed = req.clone();
    changed["from"] = json!("ann");
    changed["body"] = json!("different");
    assert_eq!(
        send_message(&bus, &changed).await.unwrap_err().code(),
        "idempotency_conflict"
    );
    changed["from"] = json!("Bob");
    changed["to"] = json!("Ann");
    send_message(&bus, &changed).await.unwrap();
    now.fetch_add(299_999, Ordering::Relaxed);
    assert_eq!(send_message(&bus, &req).await.unwrap()["repeat"], true);
    now.fetch_add(1, Ordering::Relaxed);
    let second = send_message(&bus, &req).await.unwrap();
    assert_ne!(second["id"], first["id"]);
    for i in 0..128 {
        let mut another = req.clone();
        another["idempotency_key"] = json!(i.to_string());
        send_message(&bus, &another).await.unwrap();
    }
    assert_ne!(send_message(&bus, &req).await.unwrap()["id"], second["id"]);
}

#[tokio::test]
async fn signed_retries_verify_before_lookup() {
    use mentischat::signed::{direct_payload, register_key_payload, Keypair};
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let k = Keypair::from_seed([7; 32]);
    bus.register_key(
        &name("Ann"),
        k.public(),
        &k.sign(&register_key_payload("Ann", &k.public())),
    )
    .await
    .unwrap();
    let request = |n| json!({"from":"Ann","to":"Bob","body":"hello","idempotency_key":"one","counter":n,"signature":k.sign(&direct_payload("Ann","Bob",n,"hello")).to_hex()});
    let first = send_message(&bus, &request(1)).await.unwrap();
    for n in [1, 2] {
        let retry = send_message(&bus, &request(n)).await.unwrap();
        assert_eq!(retry["id"], first["id"]);
        assert_eq!(retry["repeat"], true);
    }
    let mut forged = request(1);
    forged["counter"] = json!(3);
    assert_eq!(
        send_message(&bus, &forged).await.unwrap_err().code(),
        "invalid_signature"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_retries_have_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(dir.path()).unwrap());
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let mut sends = tokio::task::JoinSet::new();
    for _ in 0..32 {
        let bus = bus.clone();
        sends.spawn(async move {
            send_message(
                &bus,
                &json!({"from":"Ann","to":"Bob","body":"once","idempotency_key":"one"}),
            )
            .await
            .unwrap()
        });
    }
    let mut originals = 0;
    while let Some(result) = sends.join_next().await {
        if result.unwrap()["repeat"] != true {
            originals += 1;
        }
    }
    assert_eq!(originals, 1);
    assert_eq!(
        bus.check_inbox(&name("Bob"), 0)
            .await
            .unwrap()
            .messages
            .len(),
        1
    );
}

#[tokio::test]
async fn full_sync_retracts_direct_but_retries_room_commit() {
    use mentischat::bus::StoreFault;
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path())
        .unwrap()
        .with_journaled_store(
            &dir.path().join(STORE_FILE),
            JournalConfig {
                sync: JournalSync::Full,
                ..Default::default()
            },
        )
        .unwrap();
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.create_room(&name("Ann"), &room("lobby"), false, None)
        .await
        .unwrap();
    bus.join_room(&name("Bob"), &room("lobby")).await.unwrap();
    let direct = json!({"from":"Ann","to":"Bob","body":"hello","idempotency_key":"one"});
    let post = json!({"from":"Ann","room":"lobby","body":"world","idempotency_key":"two"});
    bus.inject_store_fault(Some(StoreFault::Write));
    for request in [&direct, &post, &post] {
        assert_eq!(
            send_message(&bus, request).await.unwrap_err().code(),
            "storage_unavailable"
        );
    }
    bus.inject_store_fault(None);
    assert_eq!(send_message(&bus, &post).await.unwrap()["repeat"], true);
    assert!(send_message(&bus, &direct).await.unwrap()["repeat"].is_null());
    assert_eq!(
        bus.check_inbox(&name("Bob"), 0)
            .await
            .unwrap()
            .messages
            .len(),
        2
    );
}
