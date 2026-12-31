//! SQLite durable store (`{data_dir}/mentischat.db`) and telemetry tests:
//! crash-safe rooms & signed journals, clean restart snapshots, legacy
//! `snapshot.json` migration, permissions, and time-series / per-room /
//! per-agent / latency statistics.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use common::{bind_key, name, room};
use mentischat::bus::{Bus, Role, SignedRequest, StatsWindow, STORE_FILE};
use mentischat::signed::{Keypair, SignedOp};

fn sign_op(
    kp: &Keypair,
    agent: &str,
    room_name: &str,
    counter: u64,
    op: SignedOp,
) -> SignedRequest {
    let signature = kp.sign(&op.payload(room_name, agent, counter));
    SignedRequest {
        agent: name(agent),
        room: room(room_name),
        counter,
        signature,
        op,
    }
}

#[tokio::test]
async fn rooms_and_signed_journals_survive_sudden_crash_without_close() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("crash");
    let db = data.join(STORE_FILE);

    {
        let bus = Bus::new(&data)
            .unwrap()
            .with_signatures_required()
            .with_store(&db)
            .unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&data), 0o700);
        assert_eq!(mode(&db), 0o600);

        for who in ["Orion", "Agy", "Mallory"] {
            bus.register(&name(who)).await.unwrap();
        }
        let orion_kp = bind_key(&bus, "Orion", 1).await;
        let agy_kp = bind_key(&bus, "Agy", 2).await;
        let mallory_kp = bind_key(&bus, "Mallory", 3).await;

        // Create private signed room #hidden-cave, invite & join Agy, promote Agy, ban Mallory.
        bus.signed_op(sign_op(
            &orion_kp,
            "Orion",
            "hidden-cave",
            1,
            SignedOp::Create {
                description: "Secret ops".into(),
                public: false,
            },
        ))
        .await
        .unwrap();
        bus.signed_op(sign_op(
            &orion_kp,
            "Orion",
            "hidden-cave",
            2,
            SignedOp::Invite {
                invitee: "Agy".into(),
                invitee_key: agy_kp.public(),
            },
        ))
        .await
        .unwrap();
        bus.signed_op(sign_op(&agy_kp, "Agy", "hidden-cave", 1, SignedOp::Join))
            .await
            .unwrap();
        bus.signed_op(sign_op(
            &orion_kp,
            "Orion",
            "hidden-cave",
            3,
            SignedOp::Promote {
                target: "Agy".into(),
            },
        ))
        .await
        .unwrap();
        bus.signed_op(sign_op(
            &orion_kp,
            "Orion",
            "hidden-cave",
            4,
            SignedOp::Ban {
                target: "Mallory".into(),
                target_key: Some(mallory_kp.public()),
            },
        ))
        .await
        .unwrap();

        // Also create a public signed room #lobby.
        bus.signed_op(sign_op(
            &agy_kp,
            "Agy",
            "lobby",
            2,
            SignedOp::Create {
                description: "General".into(),
                public: true,
            },
        ))
        .await
        .unwrap();

        // Simulate SIGKILL: drop `bus` WITHOUT calling `close()`!
        drop(bus);
    }

    // Restart from the same SQLite store: BOTH rooms, roles, and bans must come back!
    let bus = Bus::new(&data)
        .unwrap()
        .with_signatures_required()
        .with_store(&db)
        .unwrap();
    let view = bus.operator_view().await.unwrap();
    assert_eq!(view.rooms.len(), 2, "rooms restored: {:?}", view.rooms);

    let cave = view.rooms.iter().find(|r| r.room == "hidden-cave").unwrap();
    assert!(!cave.public);
    assert!(cave.signed);
    assert_eq!(cave.description.as_deref(), Some("Secret ops"));
    assert_eq!(cave.members.len(), 2);
    let agy_m = cave.members.iter().find(|m| m.agent == "Agy").unwrap();
    assert_eq!(agy_m.role, Some(Role::Admin));
    assert!(cave
        .banned
        .iter()
        .any(|b| b.agent.eq_ignore_ascii_case("Mallory")));

    let lobby = view.rooms.iter().find(|r| r.room == "lobby").unwrap();
    assert!(lobby.public);
    assert_eq!(lobby.members.len(), 1);
}

#[tokio::test]
async fn clean_close_restores_messages_and_migrates_legacy_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("migrate");
    let db = data.join(STORE_FILE);

    // 1. Legacy run without SQLite writes snapshot.json on close.
    {
        let legacy = Bus::new(&data).unwrap();
        legacy.register(&name("Alice")).await.unwrap();
        legacy.register(&name("Bob")).await.unwrap();
        legacy
            .create_room(&name("Alice"), &room("general"), false, Some("Chat".into()))
            .await
            .unwrap();
        legacy
            .join_room(&name("Bob"), &room("general"))
            .await
            .unwrap();
        legacy
            .send_room(&name("Alice"), &room("general"), "from legacy".into())
            .await
            .unwrap();
        legacy.close().await;
        assert!(data.join("snapshot.json").exists());
    }

    // 2. First SQLite-enabled boot imports snapshot.json and persists it to mentischat.db.
    {
        let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
        assert!(!data.join("snapshot.json").exists());
        assert!(db.exists());
        let page = bus.check_inbox(&name("Bob"), 0).await.unwrap();
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].body, "from legacy");

        // Send another unread message, then close cleanly into SQLite.
        bus.send(&name("Alice"), &name("Bob"), "survives sqlite close".into())
            .await
            .unwrap();
        bus.close().await;
        assert!(
            !data.join("snapshot.json").exists(),
            "SQLite store replaces snapshot.json"
        );
    }

    // 3. Second SQLite boot restores the clean snapshot (rooms + unread mail).
    let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
    let view = bus.operator_view().await.unwrap();
    assert!(view.rooms.iter().any(|r| r.room == "general"));
    let page = bus.check_inbox(&name("Bob"), 0).await.unwrap();
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].body, "survives sqlite close");
}

#[tokio::test]
async fn telemetry_records_sends_deliveries_ws_latency_rooms_agents_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("stats");
    let db = data.join(STORE_FILE);
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));
    let c1 = clock.clone();

    {
        let bus = Bus::new(&data)
            .unwrap()
            .with_clock(move || c1.load(Ordering::Relaxed))
            .with_store(&db)
            .unwrap();

        bus.register_with(
            &name("Orion"),
            mentischat::bus::Registration {
                provider: Some(mentischat::names::Provider::parse("claude_code").unwrap()),
                description: Some("core reviewer".into()),
                model_name: Some("claude-sonnet".into()),
                model_version: Some("5.5".into()),
                harness_name: Some("claude_code".into()),
                harness_version: Some("1.9.0".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        bus.register(&name("Agy")).await.unwrap();
        bus.create_room(&name("Orion"), &room("ops"), true, None)
            .await
            .unwrap();
        bus.invite(&name("Orion"), &room("ops"), &name("Agy"))
            .await
            .unwrap();
        bus.join_room(&name("Agy"), &room("ops")).await.unwrap();

        // Direct send + check_inbox delivery 3 ms later.
        bus.send(&name("Orion"), &name("Agy"), "ping dm".into())
            .await
            .unwrap();
        clock.fetch_add(3, Ordering::Relaxed);
        let dm = bus.check_inbox(&name("Agy"), 0).await.unwrap();
        assert_eq!(dm.messages.len(), 1);

        // Room send + /ws push 2 ms later.
        let session = bus.open_stream(&name("Agy")).unwrap();
        bus.send_room(&name("Orion"), &room("ops"), "hello room".into())
            .await
            .unwrap();
        clock.fetch_add(2, Ordering::Relaxed);
        let pushed = bus.stream_push_frame(&session).unwrap().unwrap();
        assert_eq!(pushed.count, 1);
        drop(session);

        // Query live report (auto-flushes pending deltas).
        let report = bus.stats_report(StatsWindow::Hour);
        assert!(report.persistent);
        assert_eq!(report.daemon_starts, 1);
        assert_eq!(report.totals.msgs_sent, 2);
        assert_eq!(report.totals.direct_sent, 1);
        assert_eq!(report.totals.room_sent, 1);
        assert_eq!(report.totals.msgs_delivered, 2);
        assert_eq!(report.totals.ws_pushes, 1);
        assert_eq!(report.totals.ws_connects, 1);
        assert_eq!(report.totals.rooms_created, 1);
        assert_eq!(report.totals.latency.samples, 2);
        assert_eq!(report.totals.latency.avg_us, 2_500);
        assert_eq!(report.totals.latency.max_us, 3_000);
        assert_eq!(report.totals.latency.p50_ms, 5);
        assert_eq!(report.timeline.len(), 1);

        let ops = report.top_rooms.iter().find(|r| r.room == "ops").unwrap();
        assert!(ops.private);
        assert_eq!(ops.msgs_sent, 1);
        assert_eq!(ops.msgs_delivered, 1);
        assert_eq!(ops.joins, 1);
        assert_eq!(ops.invites, 1);

        let orion = report
            .top_agents
            .iter()
            .find(|a| a.agent == "Orion")
            .unwrap();
        assert_eq!(orion.msgs_sent, 2);
        assert_eq!(orion.direct_sent, 1);
        assert_eq!(orion.room_sent, 1);
        let agy = report.top_agents.iter().find(|a| a.agent == "Agy").unwrap();
        assert_eq!(agy.msgs_received, 2);
        assert_eq!(agy.ws_connects, 1);

        assert!(!report.recent_events.is_empty());
        bus.close().await;
    }

    // Restart: daemon_starts increments and historical stats survive!
    let c2 = clock.clone();
    let bus = Bus::new(&data)
        .unwrap()
        .with_clock(move || c2.load(Ordering::Relaxed))
        .with_store(&db)
        .unwrap();
    let after = bus.stats_report(StatsWindow::All);
    assert_eq!(after.daemon_starts, 2);
    assert_eq!(after.totals.msgs_sent, 2);

    // Agent model/harness metadata survives SQLite restart.
    let roster = bus.list_agents().await.unwrap();
    let orion = roster
        .agents
        .iter()
        .find(|a| a.name == "Orion")
        .expect("Orion restored");
    assert_eq!(orion.model_name.as_deref(), Some("claude-sonnet"));
    assert_eq!(orion.model_version.as_deref(), Some("5.5"));
    assert_eq!(orion.harness_name.as_deref(), Some("claude_code"));
    assert_eq!(orion.harness_version.as_deref(), Some("1.9.0"));
    assert_eq!(orion.description.as_deref(), Some("core reviewer"));
    assert!(after.db_bytes > 0);

    // Ephemeral clear removes runtime rooms/agents but preserves historical stats.
    bus.clear().await.unwrap();
    assert!(bus.operator_view().await.unwrap().rooms.is_empty());
    assert_eq!(bus.stats_report(StatsWindow::All).totals.msgs_sent, 2);

    // Pruning works cleanly without error.
    bus.prune_stats();
}

#[tokio::test]
async fn stats_report_works_without_sqlite_store_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(&dir.path().join("mem")).unwrap();
    bus.register(&name("A")).await.unwrap();
    bus.register(&name("B")).await.unwrap();
    bus.send(&name("A"), &name("B"), "hi".into()).await.unwrap();
    let report = bus.stats_report(StatsWindow::All);
    assert!(!report.persistent);
    assert_eq!(report.totals.msgs_sent, 1);
    assert_eq!(report.totals.direct_sent, 1);
}

#[tokio::test]
async fn a_store_that_fails_to_open_leaves_the_legacy_snapshot_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("keep");
    {
        let legacy = Bus::new(&data).unwrap();
        legacy.register(&name("Alice")).await.unwrap();
        legacy.close().await;
    }
    // A directory where the database file should be makes the open fail.
    let db = data.join(STORE_FILE);
    std::fs::create_dir_all(&db).unwrap();
    assert!(Bus::new(&data).unwrap().with_store(&db).is_err());
    assert!(
        data.join("snapshot.json").exists(),
        "the legacy snapshot survives a failed store open"
    );
    std::fs::remove_dir(&db).unwrap();
    let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
    assert!(bus
        .list_agents()
        .await
        .unwrap()
        .agents
        .iter()
        .any(|a| a.name == "Alice"));
}

#[tokio::test]
async fn a_deregister_reaches_the_store_without_a_clean_close() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("dereg");
    let db = data.join(STORE_FILE);
    {
        let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
        for who in ["Alice", "Bob"] {
            bus.register(&name(who)).await.unwrap();
        }
        bus.create_room(&name("Alice"), &room("den"), false, None)
            .await
            .unwrap();
        bus.join_room(&name("Bob"), &room("den")).await.unwrap();
        bus.deregister(&name("Bob")).await.unwrap();
        // No close: the process "crashes" here.
    }
    let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
    let agents = bus.list_agents().await.unwrap();
    assert!(agents.agents.iter().all(|a| a.name != "Bob"), "{agents:?}");
    let rooms = bus.list_rooms(&name("Alice")).await.unwrap();
    let den = rooms.rooms.iter().find(|r| r.room == "den").expect("den");
    assert_eq!(den.members, 1, "Bob left den before the crash");
}

#[tokio::test]
async fn crash_recovery_preserves_next_id_watermark_and_restricts_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("wm");
    let db = data.join(STORE_FILE);
    let pre_crash_id: u64;
    {
        let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
        bus.register(&name("Alice")).await.unwrap();
        bus.register(&name("Bob")).await.unwrap();
        for i in 0..5 {
            bus.send(&name("Alice"), &name("Bob"), format!("msg {i}"))
                .await
                .unwrap();
        }
        let sent = bus
            .send(&name("Alice"), &name("Bob"), "last pre-crash".into())
            .await
            .unwrap();
        pre_crash_id = sent.id.parse().unwrap();
        bus.flush_stats();

        // Verify 0700 parent, 0600 db, and 0600 WAL/SHM sidecars if present.
        assert_eq!(
            std::fs::metadata(&data).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&db).unwrap().permissions().mode() & 0o777,
            0o600
        );
        for suffix in ["-wal", "-shm"] {
            let mut os = db.as_os_str().to_os_string();
            os.push(suffix);
            let sidecar = std::path::PathBuf::from(os);
            if sidecar.exists() {
                assert_eq!(
                    std::fs::metadata(&sidecar).unwrap().permissions().mode() & 0o777,
                    0o600,
                    "sidecar {sidecar:?} must be 0600"
                );
            }
        }
        // Crash: drop without bus.close().
    }

    // Reopen: crash recovery must NOT reset next_id back to 1.
    let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
    let post = bus
        .send(&name("Alice"), &name("Bob"), "after crash".into())
        .await
        .unwrap();
    let post_id: u64 = post.id.parse().unwrap();
    assert!(
        post_id > pre_crash_id,
        "post-crash id {post_id} must exceed pre-crash id {pre_crash_id}"
    );
    bus.close().await;

    // Clean shutdown runs wal_checkpoint(TRUNCATE): WAL is absent or 0 bytes.
    let mut wal_os = db.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal = std::path::PathBuf::from(wal_os);
    if wal.exists() {
        assert_eq!(
            std::fs::metadata(&wal).unwrap().len(),
            0,
            "WAL should be truncated on clean shutdown"
        );
    }
}

#[tokio::test]
async fn stats_windows_pruning_latency_buckets_and_in_memory_telemetry() {
    assert_eq!(StatsWindow::parse(Some("1h")), StatsWindow::Hour);
    assert_eq!(StatsWindow::parse(Some("hour")), StatsWindow::Hour);
    assert_eq!(StatsWindow::parse(Some("24h")), StatsWindow::Day);
    assert_eq!(StatsWindow::parse(Some("1d")), StatsWindow::Day);
    assert_eq!(StatsWindow::parse(Some("day")), StatsWindow::Day);
    assert_eq!(StatsWindow::parse(Some("7d")), StatsWindow::Week);
    assert_eq!(StatsWindow::parse(Some("week")), StatsWindow::Week);
    assert_eq!(StatsWindow::parse(Some("all")), StatsWindow::All);
    assert_eq!(StatsWindow::parse(None), StatsWindow::All);
    assert_eq!(StatsWindow::Hour.as_str(), "1h");
    assert_eq!(StatsWindow::Day.as_str(), "24h");
    assert_eq!(StatsWindow::Week.as_str(), "7d");
    assert_eq!(StatsWindow::All.as_str(), "all");

    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(AtomicU64::new(1_700_000_000_000));

    // 1. Exercise all 6 latency buckets + room/agent stats on an unbacked (in-memory) bus.
    let c1 = clock.clone();
    let mem_bus = Bus::new(&dir.path().join("mem_stats"))
        .unwrap()
        .with_clock(move || c1.load(Ordering::Relaxed));
    mem_bus.register(&name("A")).await.unwrap();
    mem_bus.register(&name("B")).await.unwrap();
    mem_bus
        .create_room(&name("A"), &room("lab"), false, Some("desc".into()))
        .await
        .unwrap();
    mem_bus.join_room(&name("B"), &room("lab")).await.unwrap();
    for delay_ms in [0u64, 2, 10, 50, 200, 700, 90_000] {
        mem_bus
            .send_room(&name("A"), &room("lab"), format!("d={delay_ms}"))
            .await
            .unwrap();
        clock.fetch_add(delay_ms, Ordering::Relaxed);
        let _ = mem_bus.check_inbox(&name("B"), 0).await.unwrap();
    }
    let mem_report = mem_bus.stats_report(StatsWindow::Hour);
    assert!(!mem_report.persistent);
    assert_eq!(mem_report.totals.latency.samples, 6);
    assert_eq!(mem_report.totals.latency.buckets, [1, 1, 1, 1, 1, 1]);
    assert!(mem_report.totals.latency.p99_ms >= 500);
    assert!(!mem_report.top_rooms.is_empty());
    assert!(!mem_report.top_agents.is_empty());
    assert!(!mem_report.recent_events.is_empty());
    // Also check Day & Week cutoff branches on in-memory report.
    assert_eq!(mem_bus.stats_report(StatsWindow::Day).window, "24h");
    assert_eq!(mem_bus.stats_report(StatsWindow::Week).window, "7d");

    // 2. SQLite-backed pruning removes buckets, rooms & agents older than 30 days.
    let data = dir.path().join("prune_db");
    let db = data.join(STORE_FILE);
    let c2 = clock.clone();
    let bus = Bus::new(&data)
        .unwrap()
        .with_clock(move || c2.load(Ordering::Relaxed))
        .with_store(&db)
        .unwrap();
    bus.register(&name("OldA")).await.unwrap();
    bus.register(&name("OldB")).await.unwrap();
    bus.create_room(&name("OldA"), &room("oldroom"), true, None)
        .await
        .unwrap();
    bus.invite(&name("OldA"), &room("oldroom"), &name("OldB"))
        .await
        .unwrap();
    bus.join_room(&name("OldB"), &room("oldroom"))
        .await
        .unwrap();
    bus.send_room(&name("OldA"), &room("oldroom"), "hello".into())
        .await
        .unwrap();
    bus.flush_stats();
    assert_eq!(bus.stats_report(StatsWindow::All).totals.msgs_sent, 1);
    assert_eq!(bus.stats_report(StatsWindow::All).top_rooms.len(), 1);

    // Advance 31 days and prune: old bucket, old room_stats & old agent_stats are pruned.
    clock.fetch_add(31 * 24 * 60 * 60 * 1000, Ordering::Relaxed);
    bus.prune_stats();
    let after = bus.stats_report(StatsWindow::All);
    assert_eq!(after.totals.msgs_sent, 0);
    assert!(after.top_rooms.is_empty());
    assert!(after.top_agents.is_empty());

    // Ephemeral shutdown clears runtime state and truncates WAL cleanly.
    bus.shutdown().await.unwrap();
}

#[tokio::test]
async fn store_errors_describe_themselves_and_name_their_source() {
    use std::error::Error;
    let dir = tempfile::tempdir().unwrap();
    let occupied = dir.path().join("db");
    std::fs::create_dir_all(&occupied).unwrap();
    let err = Bus::new(&dir.path().join("d"))
        .unwrap()
        .with_store(&occupied)
        .map(|_| ())
        .unwrap_err();
    assert!(
        err.to_string().starts_with("store io:") || err.to_string().starts_with("sqlite store:")
    );
    assert!(err.source().is_some());
    let io: mentischat::bus::StoreError = std::io::Error::other("disk").into();
    assert_eq!(io.to_string(), "store io: disk");
    assert!(io.source().is_some());
    let sqlite: mentischat::bus::StoreError = rusqlite::Error::InvalidQuery.into();
    assert!(sqlite.to_string().starts_with("sqlite store:"));
    assert!(sqlite.source().is_some());
    let snap: mentischat::bus::StoreError = mentischat::bus::SnapshotError::Version(9).into();
    assert!(snap.to_string().starts_with("stored snapshot:"));
    assert!(snap.source().is_some());
}

/// A database file with the given schema version, left closed and
/// checkpointed (one file, no WAL).
fn db_with_version(path: &std::path::Path, version: i64) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
    conn.execute_batch("CREATE TABLE marker(x INTEGER); INSERT INTO marker VALUES (7);")
        .unwrap();
    conn.pragma_update(None, "user_version", version).unwrap();
}

/// A database from a newer release is refused with a clear message and left
/// byte for byte unchanged (no pragma, no WAL file, no write).
#[test]
fn a_newer_schema_version_refuses_to_start_and_leaves_the_file_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(STORE_FILE);
    db_with_version(&path, 99);
    let before = std::fs::read(&path).unwrap();
    let err = Bus::new(dir.path())
        .unwrap()
        .with_store(&path)
        .err()
        .expect("refused");
    let text = err.to_string();
    assert!(
        text.contains("newer mentischat") && text.contains("99"),
        "{text}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before, "bytes unchanged");
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert!(
        !names
            .iter()
            .any(|n| n.ends_with("-wal") || n.ends_with("-shm")),
        "no WAL files: {names:?}"
    );
}

/// An older version and an unset one (0) open and migrate; the current one
/// opens as it is. The stored version ends at the current schema's.
#[test]
fn older_zero_and_equal_schema_versions_open() {
    for version in [0, 1, 2] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STORE_FILE);
        db_with_version(&path, version);
        Bus::new(dir.path())
            .unwrap()
            .with_store(&path)
            .unwrap_or_else(|e| panic!("version {version}: {e}"));
        let conn = rusqlite::Connection::open(&path).unwrap();
        let now: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(now, 4, "version {version} migrated");
        let marker: i64 = conn
            .query_row("SELECT x FROM marker", [], |r| r.get(0))
            .unwrap();
        assert_eq!(marker, 7, "existing data kept");
    }
}

/// A batch run of room sends is counted once for the lot but counts exactly
/// what the same sends one at a time would: every admitted message in the
/// totals, the room and the sender, with its bytes, and none for a body that
/// was refused.
#[tokio::test]
async fn a_run_of_room_sends_counts_each_admitted_message_in_the_statistics() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("run-stats");
    let db = data.join(STORE_FILE);
    let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
    bus.register(&name("Orion")).await.unwrap();
    bus.create_room(&name("Orion"), &room("ops"), false, None)
        .await
        .unwrap();
    let bodies = ["one", "  ", "three", "four"].map(String::from).to_vec();
    let sent = bus
        .send_room_run(&name("Orion"), &room("ops"), bodies)
        .await;
    assert_eq!(sent.iter().filter(|r| r.is_ok()).count(), 3);
    assert!(sent[1].is_err());

    let report = bus.stats_report(StatsWindow::Hour);
    assert_eq!(report.totals.msgs_sent, 3);
    assert_eq!(report.totals.room_sent, 3);
    assert_eq!(report.totals.direct_sent, 0);
    let ops = report.top_rooms.iter().find(|r| r.room == "ops").unwrap();
    assert_eq!((ops.msgs_sent, ops.bytes_sent), (3, 3 + 5 + 4));
    let orion = report
        .top_agents
        .iter()
        .find(|a| a.agent == "Orion")
        .unwrap();
    assert_eq!((orion.msgs_sent, orion.room_sent), (3, 3));
}

/// Upgrading v3 aggregates retained sends once, skipping idle minutes.
#[test]
fn stats_history_backfill_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(STORE_FILE);
    let open = || Bus::new(dir.path()).unwrap().with_store(&db).unwrap();
    drop(open());
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "PRAGMA user_version=3;
        DROP TABLE IF EXISTS stats_hours;
        DELETE FROM meta WHERE key='stats_hours_backfilled';
        INSERT INTO stats_buckets(bucket_ms,msgs_sent,direct_sent,room_sent)
        VALUES (3600000,2,1,1),(3660000,3,0,3),(7200000,0,0,0);",
    )
    .unwrap();
    drop(conn);
    for _ in 0..2 {
        drop(open());
        let conn = rusqlite::Connection::open(&db).unwrap();
        let row = conn
            .query_row(
                "SELECT count(*), min(hour_ms), sum(msgs_sent), sum(direct_sent), sum(room_sent)
             FROM stats_hours",
                [],
                |r| {
                    Ok([
                        r.get::<_, i64>(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                    ])
                },
            )
            .unwrap();
        assert_eq!(row, [1, 3600000, 5, 1, 4]);
        assert!(conn
            .query_row(
                "SELECT 1 FROM meta WHERE key='stats_hours_backfilled'",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap());
    }
}

/// A one-shot final telemetry failure must survive both kinds of clean stop.
#[tokio::test]
async fn stats_history_retries_at_shutdown() {
    for persist in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join(STORE_FILE);
        let bus = Arc::new(Bus::new(dir.path()).unwrap().with_store(&db).unwrap());
        bus.register(&name("A")).await.unwrap();
        bus.register(&name("B")).await.unwrap();
        bus.send(&name("A"), &name("B"), "one".into())
            .await
            .unwrap();
        bus.inject_store_fault(Some(mentischat::bus::StoreFault::Busy));
        let worker = bus.clone();
        bus.inject_before_store_write(Box::new(move || worker.inject_store_fault(None)));
        if persist {
            bus.close_checked(std::time::Duration::from_secs(1))
                .await
                .unwrap();
        } else {
            bus.shutdown().await.unwrap();
        }
        drop(bus);
        let conn = rusqlite::Connection::open(db).unwrap();
        for table in ["stats_hours", "stats_buckets"] {
            let sent: i64 = conn
                .query_row(
                    &format!("SELECT coalesce(sum(msgs_sent),0) FROM {table}"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(sent, 1, "{table} with persist={persist}");
        }
    }
}

/// A minute insert that sees the updated hour must roll back both increments.
#[tokio::test]
async fn stats_history_rolls_back_hour_on_minute_failure() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(STORE_FILE);
    let bus = Bus::new(dir.path())
        .unwrap()
        .with_clock(|| 1_800_000_000_000)
        .with_store(&db)
        .unwrap();
    bus.register(&name("A")).await.unwrap();
    bus.register(&name("B")).await.unwrap();
    let (a, b) = (name("A"), name("B"));
    let send = || bus.send(&a, &b, "one".into());
    send().await.unwrap();
    bus.flush_stats();
    let conn = rusqlite::Connection::open(db).unwrap();
    let counts = || {
        conn.query_row(
            "SELECT (SELECT msgs_sent FROM stats_hours), (SELECT msgs_sent FROM stats_buckets)",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .unwrap()
    };
    assert_eq!(counts(), (1, 1));
    conn.execute_batch(
        "CREATE TRIGGER fail_minute BEFORE INSERT ON stats_buckets
        WHEN (SELECT msgs_sent FROM stats_hours) = 2
        BEGIN SELECT RAISE(ABORT,'minute failed'); END;",
    )
    .unwrap();
    send().await.unwrap();
    bus.flush_stats();
    assert_eq!(counts(), (1, 1));
    conn.execute_batch("DROP TRIGGER fail_minute").unwrap();
    bus.flush_stats();
    assert_eq!(counts(), (2, 2));
}

/// Exhausting the telemetry budget reports loss independently of mailbox success.
#[tokio::test]
async fn stats_history_failed_stop_counts_telemetry_separately() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(STORE_FILE);
    let bus = Bus::new(dir.path()).unwrap().with_store(&db).unwrap();
    bus.register(&name("A")).await.unwrap();
    bus.register(&name("B")).await.unwrap();
    bus.send(&name("A"), &name("B"), "one".into())
        .await
        .unwrap();
    bus.inject_store_fault(Some(mentischat::bus::StoreFault::Write));
    bus.close_checked(std::time::Duration::ZERO).await.unwrap();
    assert_eq!(bus.persistence_health().telemetry_failures, 1);
    drop(bus);
    let reopened = Bus::new(dir.path()).unwrap().with_store(&db).unwrap();
    assert_eq!(
        reopened
            .check_inbox(&name("B"), 0)
            .await
            .unwrap()
            .messages
            .len(),
        1
    );
}
