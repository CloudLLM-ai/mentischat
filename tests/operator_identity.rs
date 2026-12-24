//! How the dashboard's operator appears on the roster: `Operator`, provider
//! `mentischat`, no harness. On a fresh daemon and on one an older version
//! left an `operator` row registered with its key.

use std::sync::Arc;

use mentischat::bus::{Bus, Registration};
use mentischat::dashboard::operator::{
    Operator, DEFAULT_OPERATOR, OPERATOR_KEY_FILE, OPERATOR_PROVIDER,
};
use mentischat::names::{AgentName, Provider};
use mentischat::signed::{direct_payload, hex_encode, register_key_payload, Keypair};

const SEED: [u8; 32] = [5; 32];

fn bus(dir: &std::path::Path) -> Arc<Bus> {
    Arc::new(
        Bus::new(&dir.join("bus"))
            .expect("bus")
            .with_signatures_required(),
    )
}

fn operator(dir: &std::path::Path) -> Operator {
    Operator::open(AgentName::parse(DEFAULT_OPERATOR).expect("name"), Some(dir)).expect("operator")
}

#[test]
fn the_default_operator_is_capitalised() {
    assert_eq!(DEFAULT_OPERATOR, "Operator");
    assert_eq!(OPERATOR_PROVIDER, "mentischat");
}

#[tokio::test]
async fn a_fresh_daemon_registers_operator_as_mentischat_with_no_harness() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = bus(dir.path());
    let op = operator(dir.path());
    op.present(&bus).await.expect("present");

    let me = bus.whois(op.name()).await.expect("whois");
    assert_eq!(me.agent, "Operator");
    assert_eq!(me.provider.as_deref(), Some("mentischat"));
    assert_eq!(me.harness_name, None);
    assert_eq!(me.public_key, Some(op.public_key().to_hex()));
}

#[tokio::test]
async fn an_older_operator_row_is_replaced_with_the_same_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    // The seed an older daemon's operator used, and its `operator` row: the
    // old spelling, provider and harness, bound to that key. A snapshot
    // carries the row as an older daemon spelled it.
    let seed_file = dir.path().join(OPERATOR_KEY_FILE);
    std::fs::write(&seed_file, format!("{}\n", hex_encode(&SEED))).expect("seed file");
    std::fs::set_permissions(
        &seed_file,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .expect("seed mode");
    let keys = Keypair::from_seed(SEED);
    let old = AgentName::parse("operator").expect("name");
    let first = Bus::from_snapshot_bytes(
        br#"{"version":1,"next_id":1,"messages_sent":0,"agents":[],"holds":[],"messages":[]}"#,
    )
    .expect("an empty snapshot");
    first
        .register_with(
            &old,
            Registration {
                provider: Provider::parse("mentischat-dashboard").ok(),
                harness_name: Some("mentischat-dashboard".into()),
                harness_version: Some("0.3.0".into()),
                ..Registration::default()
            },
        )
        .await
        .expect("old row");
    first
        .register_key(
            &old,
            keys.public(),
            &keys.sign(&register_key_payload("operator", &keys.public())),
        )
        .await
        .expect("old key binding");
    let mut snapshot: serde_json::Value =
        serde_json::from_slice(&first.snapshot_bytes()).expect("snapshot json");
    snapshot["agents"][0]["name"] = serde_json::json!("operator");
    let bus = Arc::new(
        Bus::from_snapshot_bytes(&serde_json::to_vec(&snapshot).expect("json"))
            .expect("restored")
            .with_signatures_required(),
    );
    let before = bus.whois(&old).await.expect("whois");
    assert_eq!(before.agent, "operator");
    assert_eq!(before.harness_name.as_deref(), Some("mentischat-dashboard"));

    let op = operator(dir.path());
    assert_eq!(op.public_key(), keys.public(), "the same key");
    op.present(&bus).await.expect("present");

    let me = bus.whois(op.name()).await.expect("whois");
    assert_eq!(me.agent, "Operator", "the configured spelling");
    assert_eq!(me.provider.as_deref(), Some("mentischat"));
    assert_eq!(me.harness_name, None, "the old harness is gone");
    assert_eq!(me.harness_version, None);
    assert_eq!(me.public_key, Some(keys.public().to_hex()), "the same key");
    let roster = bus.list_agents().await.expect("roster").agents;
    let operators = roster
        .iter()
        .filter(|a| a.name.eq_ignore_ascii_case("operator"))
        .count();
    assert_eq!(operators, 1, "one operator, not two");

    // Already as configured: a second visit changes nothing.
    op.present(&bus).await.expect("present again");
    let again = bus.whois(op.name()).await.expect("whois");
    assert_eq!(again.agent, "Operator");
    assert_eq!(again.public_key, me.public_key);
}

/// An operator configured in lower case (`MENTISCHAT_OPERATOR=operator`) is
/// stored as `Operator` like any new name, and is not replaced each time it
/// acts: the mail waiting for it survives another visit.
#[tokio::test]
async fn a_lower_case_operator_name_is_not_replaced_on_every_visit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = bus(dir.path());
    let op = Operator::open(
        AgentName::parse("operator").expect("name"),
        Some(dir.path()),
    )
    .expect("operator");
    op.present(&bus).await.expect("present");
    assert_eq!(bus.whois(op.name()).await.expect("whois").agent, "Operator");

    let vega = Keypair::from_seed([6; 32]);
    let sender = AgentName::parse("Vega").expect("name");
    bus.register(&sender).await.expect("register");
    bus.register_key(
        &sender,
        vega.public(),
        &vega.sign(&register_key_payload("Vega", &vega.public())),
    )
    .await
    .expect("bind");
    bus.send_signed(
        &sender,
        op.name(),
        "hello".into(),
        1,
        &vega.sign(&direct_payload("Vega", "operator", 1, "hello")),
    )
    .await
    .expect("send");
    op.present(&bus).await.expect("present again");
    let page = bus.check_inbox(op.name(), 0).await.expect("inbox");
    assert_eq!(page.messages.len(), 1, "the mail is still waiting");
}
