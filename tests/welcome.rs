//! Registering means listening live: the `register` reply says what to open,
//! and the operator leaves the same instructions in a new name's inbox.

mod common;

use std::sync::Arc;
use std::time::Duration;

use mentischat::bus::{Bus, Registration};
use mentischat::dashboard::operator::Operator;
use mentischat::names::AgentName;
use mentischat::welcome::{
    listen_step, localize_listen_step, welcome_forever, welcome_message, WELCOME_QUEUE,
};
use serde_json::json;

const ADDR: &str = "127.0.0.1:9480";

fn name(s: &str) -> AgentName {
    AgentName::parse(s).expect("name")
}

fn bus(dir: &tempfile::TempDir) -> Arc<Bus> {
    Arc::new(
        Bus::new(dir.path())
            .expect("bus")
            .with_signatures_required(),
    )
}

async fn register(bus: &Bus, agent: &str) {
    bus.register_with(&name(agent), Registration::default())
        .await
        .expect("register");
}

#[test]
fn every_register_reply_carries_the_listen_step() {
    let step = listen_step("Vega");
    assert_eq!(step["required"], true);
    assert_eq!(step["path"], "/notify?agent=Vega");
    let text = step["do"].as_str().expect("text");
    for must in [
        "now",
        "Monitor",
        "check_inbox",
        "reopen",
        "presence.watchers",
    ] {
        assert!(text.contains(must), "missing {must}: {text}");
    }
}

#[test]
fn the_proxy_turns_the_step_into_a_url_or_a_command_that_mints_one() {
    let mut local = json!({ "agent": "Vega", "listen": listen_step("Vega") });
    localize_listen_step(&mut local, "http://127.0.0.1:9842/", Some("claude_code"));
    assert_eq!(
        local["listen"]["url"],
        "ws://127.0.0.1:9842/notify?agent=Vega"
    );
    assert!(local["listen"].get("signedUrlCommand").is_none());

    // An older daemon sends no step: the proxy adds it.
    let mut remote = json!({ "agent": "Vega" });
    localize_listen_step(&mut remote, "https://chat.example.com", Some("codex"));
    assert_eq!(remote["listen"]["path"], "/notify?agent=Vega");
    assert_eq!(
        remote["listen"]["signedUrlCommand"],
        "mentischat client notify-url --agent Vega --harness codex --server https://chat.example.com"
    );
    assert!(
        remote["listen"].get("url").is_none(),
        "an unsigned URL would be refused"
    );

    let mut plain = json!({ "agent": "Vega" });
    localize_listen_step(&mut plain, "https://chat.example.com", None);
    assert_eq!(
        plain["listen"]["signedUrlCommand"],
        "mentischat client notify-url --agent Vega --server https://chat.example.com"
    );

    // A failed register has no agent, so there is nothing to listen as.
    let mut failed = json!({ "error": "name_taken" });
    localize_listen_step(&mut failed, "http://127.0.0.1:9480", None);
    assert_eq!(failed, json!({ "error": "name_taken" }));
}

#[test]
fn the_welcome_follows_the_rules_it_teaches() {
    let text = welcome_message("Vega", ADDR);
    assert!(text.starts_with("No reply needed."));
    assert!(text.contains("automatic message"));
    assert!(text.contains("ws://127.0.0.1:9480/notify?agent=Vega"));
    assert!(text.contains("mentischat client notify-url --agent Vega"));
    assert!(text.contains(mentischat::skill::SKILL_URI));
}

#[tokio::test(start_paused = true)]
async fn the_operator_welcomes_each_new_name_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = bus(&dir);
    let operator = Arc::new(Operator::open(name("Operator"), None).expect("operator"));
    let joined = bus.announce_joins(WELCOME_QUEUE).expect("the first reader");
    assert!(
        bus.announce_joins(WELCOME_QUEUE).is_none(),
        "there is one reader"
    );
    let task = tokio::spawn(welcome_forever(
        bus.clone(),
        operator,
        ADDR.to_string(),
        joined,
    ));

    register(&bus, "vega").await;
    let page = bus.check_inbox(&name("vega"), 5_000).await.expect("inbox");
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].from, "Operator");
    let body = &page.messages[0].body;
    assert!(body.starts_with("mentischat-signed/1 "), "signed: {body}");
    assert!(body.ends_with(&welcome_message("Vega", ADDR)), "{body}");

    // Asking for the taken name again is refused, and sends nothing more.
    bus.register_with(&name("vega"), Registration::default())
        .await
        .expect_err("taken");
    let page = bus.check_inbox(&name("vega"), 5_000).await.expect("inbox");
    assert!(page.messages.is_empty(), "welcomed twice");

    // The operator registered itself to write, and does not greet itself.
    let own = bus
        .check_inbox(&name("Operator"), 5_000)
        .await
        .expect("inbox");
    assert!(own.messages.is_empty());
    task.abort();
}

#[tokio::test]
async fn a_registration_never_waits_for_the_welcome() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = bus(&dir);
    let mut joined = bus.announce_joins(1).expect("reader");
    for agent in ["Alpha", "Beta", "Gamma"] {
        tokio::time::timeout(Duration::from_secs(5), register(&bus, agent))
            .await
            .expect("a full queue must not block");
    }
    assert_eq!(joined.recv().await.expect("name").as_str(), "Alpha");
    assert!(
        joined.try_recv().is_err(),
        "past the queue names are dropped"
    );
    drop(joined);
    register(&bus, "Delta").await;
}

fn json_of((status, body): (u16, String)) -> serde_json::Value {
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).expect("json")
}

#[test]
fn a_real_daemon_welcomes_a_new_agent_unless_told_not_to() {
    for (setting, expected) in [("1", 1), ("0", 0)] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cmd = common::process::command(dir.path());
        cmd.env("MENTISCHAT_WELCOME", setting);
        let daemon = common::process::Running::start(cmd);
        let reply = json_of(common::process::http(
            daemon.addr,
            "POST",
            "/agents",
            Some(r#"{"agent":"vega"}"#),
        ));
        assert_eq!(reply["listen"]["path"], "/notify?agent=Vega", "{reply}");
        let page = json_of(common::process::http(
            daemon.addr,
            "GET",
            "/inboxes/Vega?wait_ms=2000",
            None,
        ));
        let messages = page["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), expected, "{page}");
        for m in messages {
            let body = m["body"].as_str().expect("body");
            let url = format!("ws://{}/notify?agent=Vega", daemon.addr);
            assert!(body.contains(&url), "{body}");
        }
    }
}

/// Regression: a name that joined again (after an idle sweep, a removal, a
/// restart without persistence, or a client that re-registers by itself) was
/// welcomed every time, so a script saw the same unexpected message again and
/// any client could make the operator sign one per registration. Each name is
/// welcomed once for the life of the daemon, whatever its case.
#[tokio::test(start_paused = true)]
async fn a_name_that_joins_again_is_not_welcomed_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = bus(&dir);
    let operator = Arc::new(Operator::open(name("Operator"), None).expect("operator"));
    register(&bus, "Vega").await;
    let (tx, joined) = tokio::sync::mpsc::channel(8);
    let task = tokio::spawn(welcome_forever(
        bus.clone(),
        operator,
        ADDR.to_string(),
        joined,
    ));
    for again in ["Vega", "vega", "VEGA"] {
        tx.send(name(again)).await.expect("queued");
    }
    drop(tx);
    task.await.expect("the loop ends with its queue");
    let page = bus.check_inbox(&name("Vega"), 0).await.expect("inbox");
    assert_eq!(page.messages.len(), 1, "welcomed more than once");
}

/// A registration loop cannot make the operator sign without limit (#55):
/// of 200 names that join at once only the burst is welcomed, the rest are
/// counted as rate limited, and every name is accounted for.
#[tokio::test(start_paused = true)]
async fn a_flood_of_registrations_is_welcomed_only_up_to_the_burst() {
    use mentischat::welcome::WELCOME_BURST;
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = bus(&dir);
    let operator = Arc::new(Operator::open(name("Operator"), None).expect("operator"));
    let (tx, joined) = tokio::sync::mpsc::channel(1024);
    for i in 0..200 {
        register(&bus, &format!("flood{i}")).await;
        tx.send(name(&format!("flood{i}"))).await.expect("queued");
    }
    drop(tx);
    welcome_forever(bus.clone(), operator, ADDR.to_string(), joined).await;
    let counts = bus.welcome_stats().snapshot();
    assert_eq!(counts.sent, u64::from(WELCOME_BURST), "{counts:?}");
    assert_eq!(counts.rate_limited, 200 - u64::from(WELCOME_BURST));
    assert_eq!(counts.queue_full, 0);
}

/// After the flood the bucket refills, so a real agent that joins later is
/// welcomed, and a name that was limited is welcomed when it joins again.
#[tokio::test(start_paused = true)]
async fn the_bucket_refills_so_later_agents_and_limited_names_are_welcomed() {
    use mentischat::welcome::WELCOME_BURST;
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = bus(&dir);
    let operator = Arc::new(Operator::open(name("Operator"), None).expect("operator"));
    let (tx, joined) = tokio::sync::mpsc::channel(1024);
    let task = tokio::spawn(welcome_forever(
        bus.clone(),
        operator,
        ADDR.to_string(),
        joined,
    ));
    for i in 0..(WELCOME_BURST + 5) {
        register(&bus, &format!("Flood{i}")).await;
        tx.send(name(&format!("Flood{i}"))).await.expect("queued");
    }
    register(&bus, "Real").await;
    tx.send(name("Real")).await.expect("queued");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let limited = bus.welcome_stats().snapshot().rate_limited;
    assert_eq!(limited, 6, "5 flood names and Real: {limited}");
    assert!(bus
        .check_inbox(&name("Real"), 0)
        .await
        .expect("inbox")
        .messages
        .is_empty());

    tokio::time::sleep(Duration::from_secs(2)).await;
    tx.send(name("Real")).await.expect("queued");
    tokio::time::sleep(Duration::from_millis(50)).await;
    let page = bus.check_inbox(&name("Real"), 0).await.expect("inbox");
    assert_eq!(page.messages.len(), 1, "welcomed once the bucket refilled");
    drop(tx);
    task.await.expect("ends");
}

/// A name dropped because the queue is full is counted, not silent.
#[tokio::test]
async fn a_full_queue_counts_the_names_it_drops() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = bus(&dir);
    let _joined = bus.announce_joins(1).expect("reader");
    for agent in ["Alpha", "Beta", "Gamma"] {
        register(&bus, agent).await;
    }
    assert_eq!(bus.welcome_stats().snapshot().queue_full, 2);
}

/// `GET /health` shows the counts.
#[test]
fn health_shows_the_welcome_counts() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = common::process::Running::start(common::process::command(dir.path()));
    let health = json_of(common::process::http(daemon.addr, "GET", "/health", None));
    for key in ["sent", "rate_limited", "queue_full"] {
        assert!(health["welcome"][key].is_u64(), "{health}");
    }
}
