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
