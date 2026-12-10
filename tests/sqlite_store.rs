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
