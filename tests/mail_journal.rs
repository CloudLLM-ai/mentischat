//! The opt-in durable mail journal (#44): crash recovery, acknowledged mail
//! staying read, idempotent retries, retention, migration of a clean-shutdown
//! snapshot, and the commit policies. A "crash" is a bus that is forgotten
//! without `close`, so nothing flushes or checkpoints on its way out.

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use common::name;
use mentischat::bus::{
    Bus, JournalConfig, JournalSync, PersistenceStatus, Retention, StoreFault, STORE_FILE,
};

const START_MS: u64 = 1_000_000;

fn clock() -> Arc<AtomicU64> {
    Arc::new(AtomicU64::new(START_MS))
}

fn retention() -> Retention {
    Retention {
        read_ttl: Duration::from_secs(3_600),
        agent_ttl: Duration::from_secs(100 * 24 * 3_600),
        name_hold: Duration::ZERO,
    }
}

fn open_with(dir: &Path, now: &Arc<AtomicU64>, config: JournalConfig) -> Bus {
    let now = now.clone();
    Bus::with_retention(dir, retention())
        .unwrap()
        .with_clock(move || now.load(Ordering::Relaxed))
        .with_store(&dir.join(STORE_FILE))
        .unwrap()
        .with_journal(config)
        .unwrap()
}

fn open(dir: &Path, now: &Arc<AtomicU64>) -> Bus {
    open_with(dir, now, JournalConfig::default())
}

/// Stop the bus as `kill -9` would: no `close`, no flush, no checkpoint.
fn crash(bus: Bus) {
    std::mem::forget(bus);
}

async fn bodies(bus: &Bus, who: &str) -> Vec<String> {
    let page = bus.check_inbox(&name(who), 0).await.unwrap();
    page.messages.into_iter().map(|m| m.body).collect()
}

/// Every unread body, page after page (`bodies` is one page of at most 8).
async fn all_bodies(bus: &Bus, who: &str, expected: usize) -> Vec<String> {
    let mut all = Vec::new();
    loop {
        let page = bodies(bus, who).await;
        if page.is_empty() {
            return all;
        }
        all.extend(page);
        assert!(
            all.len() <= expected,
            "recovered more mail than was accepted"
        );
    }
}

/// What each of the three senders racing a close sends at most: together they
/// stay under the 1024 unread messages one recipient holds.
const SENDS_EACH: usize = 300;

/// Mail committed before a crash comes back unread, in order, with the ids it
/// had; mail still queued at the crash is the window the sync policy allows.
#[tokio::test]
async fn flushed_mail_survives_a_crash_and_the_queued_window_is_lost() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let a = bus
        .send(&name("Ann"), &name("Bob"), "one".into())
        .await
        .unwrap();
    let b = bus
        .send(&name("Ann"), &name("Bob"), "two".into())
        .await
        .unwrap();
    assert_eq!(bus.flush_journal().unwrap(), 2);
    bus.send(&name("Ann"), &name("Bob"), "queued".into())
        .await
        .unwrap();
    crash(bus);

    let bus = open(dir.path(), &now);
    let page = bus.check_inbox(&name("Bob"), 0).await.unwrap();
    let got: Vec<_> = page
        .messages
        .iter()
        .map(|m| (m.id.clone(), m.body.clone()))
        .collect();
    assert_eq!(
        got,
        vec![
            (a.id.clone(), "one".to_string()),
            (b.id.clone(), "two".to_string())
        ]
    );
    assert_eq!(bus.journal_stats().unwrap().replayed, 2);
}

/// Acknowledged mail stays read: a pull that was committed is not delivered
/// again after a crash, and `history` still shows it as read.
#[tokio::test]
async fn acknowledged_mail_stays_read_after_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "hello".into())
        .await
        .unwrap();
    assert_eq!(bodies(&bus, "Bob").await, ["hello"]);
    bus.flush_journal().unwrap();
    crash(bus);

    let bus = open(dir.path(), &now);
    assert!(bodies(&bus, "Bob").await.is_empty());
    let history = bus.history(&name("Bob"), None, None).await.unwrap();
    assert_eq!(history.messages.len(), 1);
    assert!(history.messages[0].read_at.is_some());
}

/// A read mark still queued at the crash is the at-least-once window: the
/// message comes back unread under the same id, so a client can drop the
/// copy it already has.
#[tokio::test]
async fn an_unflushed_acknowledgement_redelivers_the_same_id() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let sent = bus
        .send(&name("Ann"), &name("Bob"), "again".into())
        .await
        .unwrap();
    bus.flush_journal().unwrap();
    let first = bus.check_inbox(&name("Bob"), 0).await.unwrap();
    assert_eq!(first.messages[0].id, sent.id);
    crash(bus);

    let bus = open(dir.path(), &now);
    let second = bus.check_inbox(&name("Bob"), 0).await.unwrap();
    assert_eq!(second.messages.len(), 1);
    assert_eq!(second.messages[0].id, sent.id);
}

/// Over a stream, mail that was pushed (leased) but not acknowledged is
/// unread after a crash, and mail that was acknowledged stays read.
#[tokio::test]
async fn stream_acks_are_the_cursor_and_unacked_leases_return_unread() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let first = bus
        .send(&name("Ann"), &name("Bob"), "acked".into())
        .await
        .unwrap();
    let second = bus
        .send(&name("Ann"), &name("Bob"), "leased".into())
        .await
        .unwrap();
    bus.flush_journal().unwrap();
    let stream = bus.open_stream(&name("Bob")).unwrap();
    let push = bus.stream_push(&stream).unwrap().expect("pushed");
    assert_eq!(push.messages.len(), 2);
    bus.stream_ack(&stream, first.id.parse().unwrap()).unwrap();
    bus.flush_journal().unwrap();
    crash(bus);

    let bus = open(dir.path(), &now);
    let page = bus.check_inbox(&name("Bob"), 0).await.unwrap();
    let ids: Vec<_> = page.messages.iter().map(|m| m.id.clone()).collect();
    assert_eq!(ids, vec![second.id]);
}

/// A commit that fails keeps its ops queued, degrades health and counts the
/// failure; the retry commits once, and replaying it any number of times
/// yields the same single message.
#[tokio::test]
async fn a_failed_commit_is_retried_idempotently() {
    for fault in [StoreFault::Busy, StoreFault::DiskFull, StoreFault::Write] {
        let dir = tempfile::tempdir().unwrap();
        let now = clock();
        let bus = open(dir.path(), &now);
        bus.register(&name("Ann")).await.unwrap();
        bus.register(&name("Bob")).await.unwrap();
        bus.send(&name("Ann"), &name("Bob"), "once".into())
            .await
            .unwrap();

        bus.inject_store_fault(Some(fault));
        assert_eq!(bus.flush_journal(), Err(fault));
        let health = bus.persistence_health();
        assert_eq!(health.status, PersistenceStatus::Degraded, "{fault:?}");
        assert_eq!(bus.journal_stats().unwrap().failed_commits, 1);
        assert_eq!(bus.journal_stats().unwrap().pending_ops, 1);
        assert_eq!(bus.journal_rows().unwrap(), 0);

        bus.inject_store_fault(None);
        assert_eq!(bus.flush_journal().unwrap(), 1);
        assert_eq!(bus.flush_journal().unwrap(), 0);
        assert_eq!(bus.persistence_health().status, PersistenceStatus::Healthy);
        assert_eq!(bus.journal_rows().unwrap(), 1);
        crash(bus);

        for _ in 0..2 {
            let bus = open(dir.path(), &now);
            assert_eq!(bus.journal_rows().unwrap(), 1);
            let stats = bus.stats().await.unwrap();
            assert_eq!((stats.unread, stats.read), (1, 0), "{fault:?}");
            crash(bus);
        }
    }
}

/// `reconcile_persistence` flushes a journal that failed, like any other
/// dirty entity.
#[tokio::test]
async fn reconcile_commits_a_failed_journal() {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path(), &clock());
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "x".into())
        .await
        .unwrap();
    bus.inject_store_fault(Some(StoreFault::Write));
    assert!(bus.flush_journal().is_err());
    bus.inject_store_fault(None);
    assert_eq!(
        bus.reconcile_persistence().status,
        PersistenceStatus::Healthy
    );
    assert_eq!(bus.journal_rows().unwrap(), 1);
}

/// Ids are never reused: after a crash the counter resumes past every
/// journaled id, even when the id watermark flush had not run.
#[tokio::test]
async fn ids_keep_increasing_across_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let before = bus
        .send(&name("Ann"), &name("Bob"), "a".into())
        .await
        .unwrap();
    bus.flush_journal().unwrap();
    crash(bus);

    let bus = open(dir.path(), &now);
    let after = bus
        .send(&name("Ann"), &name("Bob"), "b".into())
        .await
        .unwrap();
    assert!(after.id.parse::<u64>().unwrap() > before.id.parse::<u64>().unwrap());
}

/// Bodies come back byte for byte, whatever they hold: an end-to-end
/// encrypted or signed message is an opaque string to the bus.
#[tokio::test]
async fn opaque_payloads_replay_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let payloads = [
        "mc1:7b22636970686572223a22\u{0}zz".replace('\u{0}', ""),
        "  leading and trailing  ".to_string(),
        "line\nbreak \"quoted\" \\ back \u{1F512} \u{202E}rtl".to_string(),
        "e".repeat(8 * 1024),
    ];
    for p in &payloads {
        bus.send(&name("Ann"), &name("Bob"), p.clone())
            .await
            .unwrap();
    }
    bus.flush_journal().unwrap();
    crash(bus);

    let bus = open(dir.path(), &now);
    assert_eq!(bodies(&bus, "Bob").await, payloads);
}

/// Deregistering an agent deletes its journaled mail, so a later holder of
/// the name never receives it.
#[tokio::test]
async fn a_deregistered_agents_mail_is_not_replayed_to_the_next_holder() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "for the old bob".into())
        .await
        .unwrap();
    bus.flush_journal().unwrap();
    bus.deregister(&name("Bob")).await.unwrap();
    now.fetch_add(10, Ordering::Relaxed);
    bus.register(&name("Bob")).await.unwrap();
    bus.flush_journal().unwrap();
    assert_eq!(bus.journal_rows().unwrap(), 0);
    crash(bus);

    let bus = open(dir.path(), &now);
    assert!(bodies(&bus, "Bob").await.is_empty());
}

/// Even when the delete was still queued at the crash, mail older than the
/// recipient's current registration is dropped at replay.
#[tokio::test]
async fn replay_drops_mail_older_than_the_recipients_registration() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "stale".into())
        .await
        .unwrap();
    bus.flush_journal().unwrap();
    bus.deregister(&name("Bob")).await.unwrap(); // forget stays queued
    now.fetch_add(10, Ordering::Relaxed);
    bus.register(&name("Bob")).await.unwrap();
    crash(bus);

    let bus = open(dir.path(), &now);
    assert!(bodies(&bus, "Bob").await.is_empty());
    assert_eq!(bus.journal_rows().unwrap(), 0);
}

/// A sweep compacts acknowledged rows past the read TTL and never touches
/// unread mail.
#[tokio::test]
async fn compaction_removes_expired_read_rows_and_keeps_unread() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "read me".into())
        .await
        .unwrap();
    assert_eq!(bodies(&bus, "Bob").await, ["read me"]);
    bus.send(&name("Ann"), &name("Bob"), "unread".into())
        .await
        .unwrap();
    bus.flush_journal().unwrap();
    assert_eq!(bus.journal_rows().unwrap(), 2);

    let ttl = retention().read_ttl;
    let later = UNIX_EPOCH + Duration::from_millis(START_MS) + ttl + Duration::from_secs(1);
    bus.sweep_at(later).await.unwrap();
    bus.flush_journal().unwrap();
    assert_eq!(bus.journal_rows().unwrap(), 1);
    crash(bus);

    // The cut-off is relative to the open clock, so replay keeps what is left.
    let bus = open(dir.path(), &now);
    assert_eq!(bodies(&bus, "Bob").await, ["unread"]);
}

/// A clean shutdown's snapshot migrates into the journal: nothing is lost
/// opening a snapshot with the journal on, and a crash right after still
/// finds all of it, read marks included.
#[tokio::test]
async fn a_clean_shutdown_snapshot_migrates_into_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let nowc = now.clone();
    let plain = Bus::with_retention(dir.path(), retention())
        .unwrap()
        .with_clock(move || nowc.load(Ordering::Relaxed))
        .with_store(&dir.path().join(STORE_FILE))
        .unwrap();
    plain.register(&name("Ann")).await.unwrap();
    plain.register(&name("Bob")).await.unwrap();
    plain
        .send(&name("Ann"), &name("Bob"), "read".into())
        .await
        .unwrap();
    assert_eq!(bodies(&plain, "Bob").await, ["read"]);
    plain
        .send(&name("Ann"), &name("Bob"), "unread".into())
        .await
        .unwrap();
    plain.close().await;
    drop(plain);

    let bus = open(dir.path(), &now);
    assert_eq!(bus.journal_rows().unwrap(), 2);
    crash(bus);

    let bus = open(dir.path(), &now);
    let history = bus.history(&name("Bob"), None, None).await.unwrap();
    assert_eq!(history.messages.len(), 1);
    assert!(history.messages[0].read_at.is_some());
    assert_eq!(bodies(&bus, "Bob").await, ["unread"]);
}

/// After a clean close with the journal on, the snapshot wins and the
/// journal agrees with it.
#[tokio::test]
async fn a_clean_close_with_the_journal_restores_the_same_mail() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "kept".into())
        .await
        .unwrap();
    bus.close().await;
    drop(bus);

    let bus = open(dir.path(), &now);
    assert_eq!(bus.journal_rows().unwrap(), 1);
    assert_eq!(bodies(&bus, "Bob").await, ["kept"]);
}

/// `JournalSync::Full` commits before `send` returns, with no flush call.
#[tokio::test]
async fn full_sync_commits_on_every_send_and_ack() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let config = JournalConfig {
        sync: JournalSync::Full,
        ..JournalConfig::default()
    };
    let bus = open_with(dir.path(), &now, config);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "now".into())
        .await
        .unwrap();
    assert_eq!(bus.journal_rows().unwrap(), 1);
    assert_eq!(bodies(&bus, "Bob").await, ["now"]);
    crash(bus);

    let bus = open_with(dir.path(), &now, config);
    assert!(bodies(&bus, "Bob").await.is_empty());
    assert_eq!(
        bus.history(&name("Bob"), None, None)
            .await
            .unwrap()
            .messages
            .len(),
        1
    );
}

/// A full batch flushes inline, one transaction for the batch.
#[tokio::test]
async fn a_full_batch_commits_in_one_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let config = JournalConfig {
        batch_max_ops: 4,
        ..JournalConfig::default()
    };
    let bus = open_with(dir.path(), &clock(), config);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    for i in 0..3 {
        bus.send(&name("Ann"), &name("Bob"), format!("m{i}"))
            .await
            .unwrap();
    }
    assert_eq!(bus.journal_stats().unwrap().commits, 0);
    bus.send(&name("Ann"), &name("Bob"), "m3".into())
        .await
        .unwrap();
    let stats = bus.journal_stats().unwrap();
    assert_eq!(
        (stats.commits, stats.committed_ops, stats.pending_ops),
        (1, 4, 0)
    );
    assert_eq!(bus.journal_rows().unwrap(), 4);
}

/// A queue that hits its cap drops ops instead of growing, counts them, and
/// the next flush rewrites the journal from live memory so nothing is
/// missing after a crash.
#[tokio::test]
async fn a_full_queue_drops_ops_and_resyncs_from_memory() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let config = JournalConfig {
        batch_max_ops: 10_000,
        max_pending_ops: 10_000,
        ..JournalConfig::default()
    };
    // The cap is clamped to at least one batch, so a tiny cap needs a tiny batch.
    let tiny = JournalConfig {
        batch_max_ops: 2,
        max_pending_ops: 2,
        ..config
    };
    let bus = open_with(dir.path(), &now, tiny);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.inject_store_fault(Some(StoreFault::Write));
    for i in 0..6 {
        bus.send(&name("Ann"), &name("Bob"), format!("m{i}"))
            .await
            .unwrap();
    }
    let stats = bus.journal_stats().unwrap();
    assert!(stats.pending_ops <= 2, "the queue never outgrows its cap");
    assert!(stats.dropped_ops > 0);
    bus.inject_store_fault(None);
    bus.flush_journal().unwrap();
    assert_eq!(bus.journal_stats().unwrap().resyncs, 1);
    assert_eq!(bus.journal_rows().unwrap(), 6);
    crash(bus);

    let bus = open_with(dir.path(), &now, tiny);
    assert_eq!(bodies(&bus, "Bob").await.len(), 6);
}

/// Two concurrent senders and a puller on a multi-thread runtime: every
/// message is delivered once, and after a crash the journal holds exactly
/// the acknowledged state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_senders_and_pulls_leave_a_consistent_journal() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let config = JournalConfig {
        batch_max_ops: 16,
        ..JournalConfig::default()
    };
    let bus = Arc::new(open_with(dir.path(), &now, config));
    for n in ["Ann", "Cy", "Bob"] {
        bus.register(&name(n)).await.unwrap();
    }
    let mut tasks = Vec::new();
    for sender in ["Ann", "Cy"] {
        let bus = bus.clone();
        tasks.push(tokio::spawn(async move {
            for i in 0..50 {
                bus.send(&name(sender), &name("Bob"), format!("{sender}-{i}"))
                    .await
                    .unwrap();
            }
        }));
    }
    let puller = {
        let bus = bus.clone();
        tokio::spawn(async move {
            let mut got = Vec::new();
            for _ in 0..40 {
                got.extend(bodies(&bus, "Bob").await);
                tokio::task::yield_now().await;
            }
            got
        })
    };
    for t in tasks {
        t.await.unwrap();
    }
    let mut delivered = puller.await.unwrap();
    bus.flush_journal().unwrap();
    let bus = Arc::try_unwrap(bus).ok().expect("sole owner");
    crash(bus);

    let bus = open_with(dir.path(), &now, config);
    loop {
        let page = bodies(&bus, "Bob").await;
        if page.is_empty() {
            break;
        }
        delivered.extend(page);
    }
    delivered.sort();
    let mut want: Vec<String> = ["Ann", "Cy"]
        .iter()
        .flat_map(|s| (0..50).map(move |i| format!("{s}-{i}")))
        .collect();
    want.sort();
    assert_eq!(delivered, want, "each message is delivered exactly once");
}

/// The sync policy names round-trip and anything else is rejected.
#[test]
fn journal_sync_names_round_trip_and_reject_others() {
    for sync in [JournalSync::Off, JournalSync::Normal, JournalSync::Full] {
        assert_eq!(sync.to_string().parse::<JournalSync>(), Ok(sync));
    }
    assert!("fast".parse::<JournalSync>().is_err());
    assert!("FULL".parse::<JournalSync>().is_err());
}

/// The journal sits on the SQLite store; without one it refuses to open.
#[test]
fn a_journal_without_a_store_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    assert!(bus.with_journal(JournalConfig::default()).is_err());
}

/// With no journal the new calls are inert.
#[tokio::test]
async fn without_a_journal_flush_and_stats_do_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    assert_eq!(bus.flush_journal(), Ok(0));
    assert!(bus.journal_stats().is_none());
    assert!(bus.journal_flush_interval().is_none());
}

/// Opens `dir` the way the daemon does: store and journal in one call.
fn open_journaled_store(
    dir: &Path,
    now: &Arc<AtomicU64>,
) -> Result<Bus, mentischat::bus::StoreError> {
    let now = now.clone();
    Bus::with_retention(dir, retention())
        .unwrap()
        .with_clock(move || now.load(Ordering::Relaxed))
        .with_journaled_store(&dir.join(STORE_FILE), JournalConfig::default())
}

/// After a clean stop of a run without the journal, the snapshot is kept until the journal rewrite commits
/// (and deleted in that same transaction), so a failed rewrite at the next
/// start loses nothing: the unread mail is still there on the start after.
#[tokio::test]
async fn a_failed_journal_rewrite_at_start_keeps_the_clean_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    // A run without the journal: the mail reaches disk only in the snapshot.
    let bus = {
        let now = now.clone();
        Bus::with_retention(dir.path(), retention())
            .unwrap()
            .with_clock(move || now.load(Ordering::Relaxed))
            .with_store(&dir.path().join(STORE_FILE))
            .unwrap()
    };
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "keep me".into())
        .await
        .unwrap();
    bus.close().await;
    drop(bus);

    let db = rusqlite::Connection::open(dir.path().join(STORE_FILE)).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_journal BEFORE INSERT ON mail_journal
         BEGIN SELECT RAISE(FAIL, 'planted'); END;",
    )
    .unwrap();
    assert!(
        open_journaled_store(dir.path(), &now).is_err(),
        "the rewrite must fail"
    );
    db.execute_batch("DROP TRIGGER fail_journal;").unwrap();
    drop(db);

    let bus = open_journaled_store(dir.path(), &now).unwrap();
    assert_eq!(bodies(&bus, "Bob").await, ["keep me"]);
}

/// A run with the journal off wipes the rows an earlier run left: nothing
/// keeps them current, so after a crash a later run with the journal on would
/// replay read mail as unread.
#[tokio::test]
async fn a_run_with_the_journal_off_wipes_stale_journal_rows() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "old".into())
        .await
        .unwrap();
    bus.flush_journal().unwrap();
    assert_eq!(bus.journal_rows().unwrap(), 1);
    crash(bus);

    let off = {
        let now = now.clone();
        Bus::with_retention(dir.path(), retention())
            .unwrap()
            .with_clock(move || now.load(Ordering::Relaxed))
            .with_store(&dir.path().join(STORE_FILE))
            .unwrap()
            .with_journal_off()
            .unwrap()
    };
    assert_eq!(off.journal_rows().unwrap(), 0);
    crash(off);

    let bus = open(dir.path(), &now);
    assert!(bodies(&bus, "Bob").await.is_empty());
}

/// Read mail the byte budget prunes from memory leaves the journal too: two
/// agents trading large bodies in a loop must not fill the disk with rows the
/// bus no longer holds.
#[tokio::test]
async fn mail_pruned_from_memory_is_deleted_from_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let budget = 3 * (1_000 + mentischat::bus::MESSAGE_OVERHEAD_BYTES);
    let bus = {
        let now = now.clone();
        Bus::with_retention(dir.path(), retention())
            .unwrap()
            .with_clock(move || now.load(Ordering::Relaxed))
            .with_byte_budget(budget)
            .with_journaled_store(&dir.path().join(STORE_FILE), JournalConfig::default())
            .unwrap()
    };
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    for _ in 0..40 {
        bus.send(&name("Ann"), &name("Bob"), "x".repeat(1_000))
            .await
            .unwrap();
        assert_eq!(bodies(&bus, "Bob").await.len(), 1);
        // Committed before the next send, as the daemon's timer does.
        bus.flush_journal().unwrap();
    }
    assert!(
        bus.journal_rows().unwrap() <= 3,
        "rows: {}",
        bus.journal_rows().unwrap()
    );
}

/// A commit that keeps failing cannot pin an unbounded amount of message body
/// in the queue: past `max_pending_bytes` the queue is dropped, and once the
/// store recovers the journal is rewritten from live memory.
#[tokio::test]
async fn the_pending_queue_is_bounded_in_bytes_too() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let config = JournalConfig {
        batch_max_ops: 10_000,
        max_pending_ops: 10_000,
        max_pending_bytes: 150_000,
        ..JournalConfig::default()
    };
    let bus = open_with(dir.path(), &now, config);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.inject_store_fault(Some(StoreFault::Write));
    for _ in 0..10 {
        bus.send(&name("Ann"), &name("Bob"), "x".repeat(50_000))
            .await
            .unwrap();
        // Two 50 KB bodies fit; the third overflows and empties the queue.
        assert!(bus.journal_stats().unwrap().pending_ops <= 2);
    }
    assert!(bus.journal_stats().unwrap().dropped_ops > 0);
    bus.inject_store_fault(None);
    bus.flush_journal().unwrap();
    assert_eq!(bus.journal_stats().unwrap().resyncs, 1);
    assert_eq!(bus.journal_rows().unwrap(), 10);
}

/// A sender's signed-send counter survives a crash even after the mail row
/// was read and compacted away: the delivered envelope cannot be replayed.
#[tokio::test]
async fn the_signed_direct_counter_never_goes_backwards_across_a_crash() {
    use mentischat::signed::{direct_payload, register_key_payload, Keypair};
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    let k = Keypair::from_seed([7; 32]);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let sig = k.sign(&register_key_payload("Ann", &k.public()));
    bus.register_key(&name("Ann"), k.public(), &sig)
        .await
        .unwrap();
    let sig = k.sign(&direct_payload("Ann", "Bob", 5, "hi"));
    bus.send_signed(&name("Ann"), &name("Bob"), "hi".into(), 5, &sig)
        .await
        .unwrap();
    assert_eq!(bodies(&bus, "Bob").await.len(), 1);
    now.fetch_add(2 * 3_600 * 1_000, Ordering::Relaxed);
    bus.sweep().await.unwrap();
    bus.flush_journal().unwrap();
    assert_eq!(bus.journal_rows().unwrap(), 0, "the row was compacted");
    crash(bus);

    let bus = open(dir.path(), &now);
    let err = bus
        .send_signed(&name("Ann"), &name("Bob"), "hi".into(), 5, &sig)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "stale_counter");
}

/// Under `full` sync a send is promised to be on disk: when the commit fails
/// the send fails `storage_unavailable` and the mail is not delivered; once
/// the store recovers the same send works. `normal` keeps accepting.
#[tokio::test]
async fn a_failed_commit_fails_the_send_under_full_sync_only() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let full = JournalConfig {
        sync: JournalSync::Full,
        ..JournalConfig::default()
    };
    let bus = open_with(dir.path(), &now, full);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.inject_store_fault(Some(StoreFault::Write));
    let err = bus
        .send(&name("Ann"), &name("Bob"), "lost".into())
        .await
        .unwrap_err();
    assert_eq!(err.code(), "storage_unavailable");
    assert!(bodies(&bus, "Bob").await.is_empty(), "not delivered");
    bus.inject_store_fault(None);
    bus.send(&name("Ann"), &name("Bob"), "kept".into())
        .await
        .unwrap();
    assert_eq!(bodies(&bus, "Bob").await, ["kept"]);

    let dir = tempfile::tempdir().unwrap();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.inject_store_fault(Some(StoreFault::Write));
    bus.send(&name("Ann"), &name("Bob"), "queued".into())
        .await
        .unwrap();
}

/// Exercise a multi-page recovery even when close wins every race below.
#[tokio::test]
async fn a_clean_close_preserves_more_than_one_inbox_page() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    let mut accepted = Vec::new();
    for i in 0..=mentischat::bus::MAX_BATCH {
        let body = format!("before-close-{i}");
        bus.send(&name("Ann"), &name("Bob"), body.clone())
            .await
            .unwrap();
        accepted.push(body);
    }
    bus.close().await;
    drop(bus);
    let bus = open(dir.path(), &now);
    assert_eq!(all_bodies(&bus, "Bob", accepted.len()).await, accepted);
}

/// Every send that returned `Ok` while the bus was closing is in what close
/// wrote: a send that passed its `closed` check cannot enqueue its mail after
/// close's final flush and snapshot. Senders race `close` over many rounds;
/// after a restart the recipient holds exactly the accepted bodies.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_accepted_send_survives_a_concurrent_close() {
    for round in 0..40u64 {
        let dir = tempfile::tempdir().unwrap();
        let now = clock();
        let bus = Arc::new(open(dir.path(), &now));
        bus.register(&name("Ann")).await.unwrap();
        bus.register(&name("Bob")).await.unwrap();
        let senders: Vec<_> = (0..3)
            .map(|t| {
                let bus = bus.clone();
                tokio::spawn(async move {
                    let mut accepted = Vec::new();
                    for i in 0..SENDS_EACH {
                        let body = format!("{t}-{i}");
                        match bus.send(&name("Ann"), &name("Bob"), body.clone()).await {
                            Ok(_) => accepted.push(body),
                            Err(_) => return accepted,
                        }
                        tokio::task::yield_now().await;
                    }
                    accepted
                })
            })
            .collect();
        // From "before the first send" to "senders in full flow".
        tokio::time::sleep(Duration::from_micros(round * 50)).await;
        bus.close().await;
        let mut accepted = Vec::new();
        for s in senders {
            accepted.extend(s.await.unwrap());
        }
        drop(bus);
        let bus = open(dir.path(), &now);
        let mut held = all_bodies(&bus, "Bob", accepted.len()).await;
        held.sort();
        accepted.sort();
        assert_eq!(held, accepted, "round {round}");
    }
}

/// Room sends are gated by close too: every plain room message accepted while
/// the bus was closing is in the clean-shutdown snapshot, so after a restart
/// the other member still holds exactly the accepted bodies.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_accepted_room_send_survives_a_concurrent_close() {
    let lab = common::room("lab");
    for round in 0..40u64 {
        let dir = tempfile::tempdir().unwrap();
        let now = clock();
        let bus = Arc::new(open(dir.path(), &now));
        bus.register(&name("Ann")).await.unwrap();
        bus.register(&name("Bob")).await.unwrap();
        bus.create_room(&name("Ann"), &lab, false, None)
            .await
            .unwrap();
        bus.join_room(&name("Bob"), &lab).await.unwrap();
        let senders: Vec<_> = (0..3)
            .map(|t| {
                let (bus, lab) = (bus.clone(), lab.clone());
                tokio::spawn(async move {
                    let mut accepted = Vec::new();
                    for i in 0..SENDS_EACH {
                        let body = format!("{t}-{i}");
                        match bus.send_room(&name("Ann"), &lab, body.clone()).await {
                            Ok(_) => accepted.push(body),
                            Err(_) => return accepted,
                        }
                        tokio::task::yield_now().await;
                    }
                    accepted
                })
            })
            .collect();
        // From "before the first send" to "senders in full flow".
        tokio::time::sleep(Duration::from_micros(round * 50)).await;
        bus.close().await;
        let mut accepted = Vec::new();
        for s in senders {
            accepted.extend(s.await.unwrap());
        }
        drop(bus);
        let bus = open(dir.path(), &now);
        let mut held = all_bodies(&bus, "Bob", accepted.len()).await;
        held.sort();
        accepted.sort();
        assert_eq!(held, accepted, "round {round}");
    }
}

/// A crash between the compaction sweep and its flush: the sweep expired the
/// read mail in memory and queued the row delete, and the process dies before
/// the flush. The rows are still on disk at restart; the mail must not come
/// back as unread, unread mail beside it must, and the next sweep and flush
/// finish the compaction.
#[tokio::test]
async fn a_crash_between_the_compaction_sweep_and_its_flush_resurrects_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open(dir.path(), &now);
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.send(&name("Ann"), &name("Bob"), "old and read".into())
        .await
        .unwrap();
    assert_eq!(bodies(&bus, "Bob").await.len(), 1);
    bus.send(&name("Ann"), &name("Bob"), "still unread".into())
        .await
        .unwrap();
    bus.flush_journal().unwrap();
    assert_eq!(bus.journal_rows().unwrap(), 2);

    // The read TTL passes; the unread mail is fresh enough to be kept.
    now.fetch_add(2 * 3_600 * 1_000, Ordering::Relaxed);
    bus.sweep().await.unwrap();
    assert!(
        bus.journal_stats().unwrap().pending_ops > 0,
        "the compaction is queued, not yet committed"
    );
    assert_eq!(bus.journal_rows().unwrap(), 2, "rows still on disk");
    crash(bus);

    let bus = open(dir.path(), &now);
    assert_eq!(bodies(&bus, "Bob").await, ["still unread"]);
    bus.sweep().await.unwrap();
    bus.flush_journal().unwrap();
    // Only the mail just read is left; the expired row is gone.
    assert_eq!(bus.journal_rows().unwrap(), 1, "the next sweep compacts");
}

/// A later room write must never turn a lease into an acknowledgement.
/// Force a queue overflow too, so recovery exercises the live-state rewrite.
#[tokio::test]
async fn room_resync_keeps_only_the_acknowledged_stream_prefix_read() {
    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open_with(
        dir.path(),
        &now,
        JournalConfig {
            max_pending_ops: 1,
            ..JournalConfig::default()
        },
    );
    let lab = common::room("lab");
    bus.register(&name("Ann")).await.unwrap();
    bus.register(&name("Bob")).await.unwrap();
    bus.create_room(&name("Ann"), &lab, false, None)
        .await
        .unwrap();
    bus.join_room(&name("Bob"), &lab).await.unwrap();
    let first = bus
        .send_room(&name("Ann"), &lab, "acked".into())
        .await
        .unwrap();
    bus.send_room(&name("Ann"), &lab, "leased".into())
        .await
        .unwrap();
    bus.flush_journal().unwrap();
    let stream = bus.open_stream(&name("Bob")).unwrap();
    assert_eq!(bus.stream_push(&stream).unwrap().unwrap().messages.len(), 2);
    bus.stream_ack(&stream, first.id.parse().unwrap()).unwrap();
    bus.send_room(&name("Ann"), &lab, "later".into())
        .await
        .unwrap();
    bus.inject_store_fault(Some(StoreFault::Busy));
    assert_eq!(bus.flush_journal(), Err(StoreFault::Busy));
    bus.inject_store_fault(None);
    bus.flush_journal().unwrap();
    crash(bus);

    let bus = open(dir.path(), &now);
    assert_eq!(bodies(&bus, "Bob").await, ["leased", "later"]);
}

/// A sender's counter must outlive its last retained envelope. A failed
/// batch commit reports only the otherwise successful sends as unavailable.
#[tokio::test]
async fn signed_room_batches_keep_counters_after_eviction() {
    use mentischat::bus::SignedRequest;
    use mentischat::signed::{register_key_payload, Keypair, SignedOp};

    let dir = tempfile::tempdir().unwrap();
    let now = clock();
    let bus = open_with(
        dir.path(),
        &now,
        JournalConfig {
            sync: JournalSync::Full,
            ..JournalConfig::default()
        },
    )
    .with_room_capacity(1);
    let ann = Keypair::from_seed([1; 32]);
    let bob = Keypair::from_seed([2; 32]);
    for (who, key) in [("Ann", &ann), ("Bob", &bob)] {
        bus.register(&name(who)).await.unwrap();
        let proof = key.sign(&register_key_payload(who, &key.public()));
        bus.register_key(&name(who), key.public(), &proof)
            .await
            .unwrap();
    }
    let request = |who: &str, key: &Keypair, counter, op: SignedOp| SignedRequest {
        agent: name(who),
        room: common::room("lab"),
        counter,
        signature: key.sign(&op.payload("lab", who, counter)),
        op,
    };
    bus.signed_op(request(
        "Ann",
        &ann,
        1,
        SignedOp::Create {
            description: String::new(),
            public: true,
        },
    ))
    .await
    .unwrap();
    bus.signed_op(request("Bob", &bob, 1, SignedOp::Join))
        .await
        .unwrap();
    let post = |counter| {
        request(
            "Ann",
            &ann,
            counter,
            SignedOp::Send {
                body: "batch".into(),
            },
        )
    };
    bus.inject_store_fault(Some(StoreFault::Write));
    let results = bus.signed_ops(vec![post(2), post(2), post(3)]).await;
    let errors: Vec<_> = results
        .iter()
        .map(|r| r.as_ref().unwrap_err().code())
        .collect();
    assert_eq!(
        errors,
        [
            "storage_unavailable",
            "stale_counter",
            "storage_unavailable"
        ]
    );
    bus.inject_store_fault(None);
    bus.signed_op(request(
        "Bob",
        &bob,
        2,
        SignedOp::Send {
            body: "last".into(),
        },
    ))
    .await
    .unwrap();
    crash(bus);

    let bus = open(dir.path(), &now);
    assert_eq!(
        bus.signed_op(post(3)).await.unwrap_err().code(),
        "stale_counter"
    );
    assert!(bodies(&bus, "Bob").await.is_empty());
    assert_eq!(bodies(&bus, "Ann").await.len(), 1);
}
