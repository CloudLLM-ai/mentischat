//! `/health` shows the state of the mail journal (#51): its mode, the queue
//! of operations and bytes, dropped operations and the age of the last
//! commit, and never a name or a path.

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use common::name;
use mentischat::bus::{Bus, JournalConfig, JournalSync, StoreFault, STORE_FILE};
use serde_json::Value;

fn open(dir: &Path, now: &Arc<AtomicU64>, config: JournalConfig) -> Bus {
    let now = now.clone();
    Bus::new(dir)
        .unwrap()
        .with_clock(move || now.load(Ordering::Relaxed))
        .with_store(&dir.join(STORE_FILE))
        .unwrap()
        .with_journal(config)
        .unwrap()
}

async fn health(bus: &Arc<Bus>) -> Value {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let req = http::Request::builder()
        .uri("/health")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = mentischat::rest::router(bus.clone())
        .oneshot(req)
        .await
        .unwrap();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

/// With no journal the mode is `off` and nothing is queued.
#[tokio::test]
async fn health_reports_the_journal_off() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(dir.path()).unwrap());
    let body = health(&bus).await;
    assert_eq!(body["journal"]["mode"], "off");
    assert_eq!(body["journal"]["pending_ops"], 0);
    assert_eq!(body["journal"]["last_commit_age_ms"], Value::Null);
}

/// Fill the queue while the store fails: `/health` shows the queued
/// operations and bytes, then the drops once the cap is passed, then a
/// recent commit once the store recovers; no name or path appears.
#[tokio::test]
async fn health_shows_a_filled_queue_drops_and_the_last_commit() {
    let dir = tempfile::tempdir().unwrap();
    let now = Arc::new(AtomicU64::new(1_000_000));
    let config = JournalConfig {
        batch_max_ops: 3,
        max_pending_ops: 3,
        sync: JournalSync::Normal,
        ..JournalConfig::default()
    };
    let bus = Arc::new(open(dir.path(), &now, config));
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();

    let idle = health(&bus).await;
    assert_eq!(idle["journal"]["mode"], "normal");
    assert_eq!(idle["journal"]["pending_ops"], 0);
    assert_eq!(idle["journal"]["pending_bytes"], 0);

    bus.inject_store_fault(Some(StoreFault::Write));
    for _ in 0..2 {
        bus.send(&name("Ann"), &name("Bob"), "x".repeat(1_000))
            .await
            .unwrap();
    }
    let queued = health(&bus).await;
    assert_eq!(queued["journal"]["pending_ops"], 2);
    assert!(queued["journal"]["pending_bytes"].as_u64().unwrap() >= 2_000);
    assert_eq!(queued["journal"]["dropped_ops"], 0);

    for _ in 0..4 {
        bus.send(&name("Ann"), &name("Bob"), "y".to_string())
            .await
            .unwrap();
    }
    let full = health(&bus).await;
    assert!(
        full["journal"]["pending_ops"].as_u64().unwrap() <= 3,
        "{full}"
    );
    assert!(
        full["journal"]["dropped_ops"].as_u64().unwrap() > 0,
        "{full}"
    );

    bus.inject_store_fault(None);
    bus.flush_journal().unwrap();
    let healed = health(&bus).await;
    assert_eq!(healed["journal"]["pending_ops"], 0);
    assert_eq!(healed["journal"]["pending_bytes"], 0);
    assert!(healed["journal"]["last_commit_age_ms"].as_u64().is_some());

    let text = healed.to_string();
    for forbidden in ["Ann", "Bob", "x1", dir.path().to_str().unwrap()] {
        assert!(!text.contains(forbidden), "{forbidden} leaked: {text}");
    }
}

/// The mode follows the sync policy: `full` and `unsynced` are told apart.
#[tokio::test]
async fn health_names_the_sync_policy() {
    for (sync, mode) in [(JournalSync::Full, "full"), (JournalSync::Off, "unsynced")] {
        let dir = tempfile::tempdir().unwrap();
        let now = Arc::new(AtomicU64::new(1_000_000));
        let config = JournalConfig {
            sync,
            ..JournalConfig::default()
        };
        let bus = Arc::new(open(dir.path(), &now, config));
        assert_eq!(health(&bus).await["journal"]["mode"], mode);
    }
}
