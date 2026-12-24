//! How the roster spells a name: a new name is stored with its first letter
//! uppercased, a name that already exists keeps the spelling it has, and two
//! spellings of one name stay one name.

use mentischat::bus::{Bus, KeyProof, Registration, KEY_REGISTRY_FILE};
use mentischat::errors::MailboxError;
use mentischat::names::AgentName;
use mentischat::signed::{deregister_payload, reclaim_payload, register_key_payload, Keypair};
use serde_json::{json, Value};

fn name(s: &str) -> AgentName {
    AgentName::parse(s).expect("a valid name")
}

/// A bus with nothing on its roster and no data directory.
fn empty_bus() -> Bus {
    Bus::from_snapshot_bytes(
        br#"{"version":1,"next_id":1,"messages_sent":0,"agents":[],"holds":[],"messages":[]}"#,
    )
    .expect("an empty snapshot")
}

fn keys(byte: u8) -> Keypair {
    Keypair::from_seed([byte; 32])
}

fn reclaiming(agent: &str, k: &Keypair, counter: u64) -> Registration {
    Registration {
        reclaim: true,
        proof: Some(KeyProof {
            counter,
            signature: k.sign(&reclaim_payload(agent, counter)),
        }),
        ..Registration::default()
    }
}

async fn spelled(bus: &Bus) -> Vec<String> {
    bus.list_agents()
        .await
        .expect("roster")
        .agents
        .into_iter()
        .map(|a| a.name)
        .collect()
}

/// A bus whose roster holds `lower` (spelled as given, with `key` bound), as a
/// daemon that stored names as registered would have left it.
async fn bus_with_old_row(lower: &str, key: &Keypair) -> Bus {
    let first = empty_bus();
    let registered = name(lower);
    first.register(&registered).await.expect("register");
    first
        .register_key(
            &registered,
            key.public(),
            &key.sign(&register_key_payload(lower, &key.public())),
        )
        .await
        .expect("bind");
    let mut snapshot: Value = serde_json::from_slice(&first.snapshot_bytes()).expect("json");
    for agent in snapshot["agents"].as_array_mut().expect("agents") {
        agent["name"] = json!(lower);
    }
    Bus::from_snapshot_bytes(&serde_json::to_vec(&snapshot).expect("json")).expect("restored")
}

#[tokio::test]
async fn a_new_name_is_stored_with_a_capital_first_letter() {
    let bus = empty_bus();
    for (given, stored) in [
        ("vega", "Vega"),
        ("claude-voice", "Claude-voice"),
        ("xAI", "XAI"),
        ("7up", "7up"),
        ("Orion", "Orion"),
    ] {
        let out = bus
            .register_with(&name(given), Registration::default())
            .await
            .expect("register");
        assert_eq!(out.agent, stored, "the reply carries the stored spelling");
    }
    let mut roster = spelled(&bus).await;
    roster.sort();
    assert_eq!(roster, ["7up", "Claude-voice", "Orion", "Vega", "XAI"]);
}

#[tokio::test]
async fn a_name_and_its_capitalised_form_are_one_name() {
    let bus = empty_bus();
    bus.register(&name("vega")).await.expect("register");
    bus.register(&name("orion")).await.expect("register");
    // A second registration under another spelling is the same name.
    for again in ["Vega", "vega", "VEGA"] {
        let err = bus.register(&name(again)).await.expect_err("taken");
        assert!(matches!(err, MailboxError::NameTaken { .. }), "{err:?}");
    }
    // Mail to either spelling lands in the one inbox.
    bus.send(&name("orion"), &name("vega"), "hello".into())
        .await
        .expect("send");
    let page = bus.check_inbox(&name("VEGA"), 0).await.expect("inbox");
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].from, "Orion");
    assert_eq!(bus.whois(&name("vEGA")).await.expect("whois").agent, "Vega");
}

#[tokio::test]
async fn an_existing_lower_case_name_keeps_its_spelling_on_reclaim() {
    let vega = keys(3);
    let bus = bus_with_old_row("vega", &vega).await;
    assert_eq!(spelled(&bus).await, ["vega"]);
    let out = bus
        .register_with(&name("Vega"), reclaiming("Vega", &vega, 10))
        .await
        .expect("a proven reclaim");
    assert_eq!(out.agent, "vega", "the stored spelling, not the caller's");
    assert_eq!(spelled(&bus).await, ["vega"]);
    // A plain register of it is refused, as for any registered name.
    let err = bus.register(&name("Vega")).await.expect_err("taken");
    assert!(matches!(err, MailboxError::NameTaken { .. }), "{err:?}");
}

#[tokio::test]
async fn a_name_bound_in_the_key_registry_keeps_the_spelling_it_was_bound_with() {
    let dir = tempfile::tempdir().expect("tempdir");
    let vega = keys(4);
    let path = dir.path().join(KEY_REGISTRY_FILE);
    let bind = json!({ "bind": {
        "agent": "vega",
        "key": vega.public().to_hex(),
        "proof": vega.sign(&register_key_payload("vega", &vega.public())).to_hex(),
    }});
    std::fs::write(&path, format!("{bind}\n")).expect("registry");
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .expect("registry mode");
    let bus = Bus::new(dir.path())
        .expect("bus")
        .with_key_registry(&path)
        .expect("registry")
        .0;
    // Not on the roster: the registry alone holds the name.
    assert!(spelled(&bus).await.is_empty());
    let out = bus
        .register_with(&name("Vega"), reclaiming("Vega", &vega, 10))
        .await
        .expect("a proven reclaim");
    assert_eq!(out.agent, "vega");
}

#[tokio::test]
async fn a_released_name_takes_the_spelling_of_its_next_registration() {
    let bus = empty_bus();
    let vega = keys(5);
    let first = name("vega");
    bus.register(&first).await.expect("register");
    bus.register_key(
        &first,
        vega.public(),
        &vega.sign(&register_key_payload("vega", &vega.public())),
    )
    .await
    .expect("bind");
    let proof = KeyProof {
        counter: 5,
        signature: vega.sign(&deregister_payload("vega", 5)),
    };
    bus.deregister_with(&first, Some(proof))
        .await
        .expect("deregister");
    let out = bus
        .register_with(&name("vega"), reclaiming("vega", &vega, 6))
        .await
        .expect("reclaim in the hold");
    assert_eq!(out.agent, "Vega", "a new registration, so capitalised");
}

/// Open a bus over `data` with the SQLite store, register `vega` and `orion`,
/// then stop it cleanly or drop it as a crash would. `Orion` is then rewritten
/// in the database as an older version stored it, in lower case: its row, and
/// the restart snapshot a clean stop leaves.
async fn restart_fixture(data: &std::path::Path, clean: bool) {
    use mentischat::bus::STORE_FILE;
    let db = data.join(STORE_FILE);
    {
        let bus = Bus::new(data).expect("bus").with_store(&db).expect("store");
        bus.register(&name("vega")).await.expect("register");
        bus.register(&name("orion")).await.expect("register");
        assert_eq!(
            bus.whois(&name("orion")).await.expect("whois").agent,
            "Orion"
        );
        if clean {
            bus.close().await;
        }
    }
    let conn = rusqlite::Connection::open(&db).expect("open the database");
    let rows = conn
        .execute(
            "UPDATE agents SET name = 'orion', record_json = json_set(record_json, '$.name', 'orion') \
             WHERE name_folded = 'orion'",
            [],
        )
        .expect("rewrite the row");
    assert_eq!(rows, 1);
    if clean {
        let snapshots = conn
            .execute(
                "UPDATE state_snapshot SET payload = replace(payload, '\"name\":\"Orion\"', '\"name\":\"orion\"')",
                [],
            )
            .expect("rewrite the snapshot");
        assert_eq!(snapshots, 1, "a clean stop leaves a restart snapshot");
    }
}

async fn both_spellings_after_a_restart(data: &std::path::Path) {
    use mentischat::bus::STORE_FILE;
    let bus = Bus::new(data)
        .expect("bus")
        .with_store(&data.join(STORE_FILE))
        .expect("store");
    let mut roster = spelled(&bus).await;
    roster.sort();
    assert_eq!(roster, ["Vega", "orion"], "each keeps its spelling");
    assert_eq!(bus.whois(&name("VEGA")).await.expect("whois").agent, "Vega");
    assert_eq!(
        bus.whois(&name("Orion")).await.expect("whois").agent,
        "orion"
    );
    let err = bus.register(&name("ORION")).await.expect_err("taken");
    assert!(matches!(err, MailboxError::NameTaken { .. }), "{err:?}");
    bus.close().await;
}

/// Spellings survive a clean stop and restart over a real data directory: a
/// name registered now is stored capitalised, a row an older version stored in
/// lower case keeps its spelling, and either is found by any spelling.
#[tokio::test]
async fn both_spellings_survive_a_clean_restart_over_the_sqlite_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data = dir.path().join("data");
    restart_fixture(&data, true).await;
    both_spellings_after_a_restart(&data).await;
}

/// The same after a crash, which restores from the agent rows.
#[tokio::test]
async fn both_spellings_survive_a_crash_over_the_sqlite_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data = dir.path().join("data");
    restart_fixture(&data, false).await;
    both_spellings_after_a_restart(&data).await;
}
