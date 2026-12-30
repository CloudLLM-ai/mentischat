//! The operator's one message to every agent: each registered agent gets it
//! once as direct mail, the operator does not, and an agent that cannot take
//! it is reported without stopping the rest.

mod common;

use common::name;
use mentischat::bus::{Bus, MAX_PAGE, MAX_PENDING_PER_AGENT};
use mentischat::dashboard::operator::{DirectFailure, Operator};

fn failure(agent: &str, code: &str) -> DirectFailure {
    DirectFailure {
        agent: agent.into(),
        code: code.into(),
    }
}

/// A roster longer than one page is reached to its end, whatever rooms an
/// agent is in, and nobody gets the message twice.
#[tokio::test]
async fn every_agent_gets_it_once_and_the_operator_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    let op = Operator::open(name("Boss"), Some(dir.path())).unwrap();
    let names: Vec<String> = (0..MAX_PAGE + 10).map(|i| format!("Agent{i}x")).collect();
    for agent in &names {
        bus.register(&name(agent)).await.unwrap();
    }
    for room in ["one", "two", "three"] {
        bus.create_room(&name(&names[0]), &common::room(room), false, None)
            .await
            .unwrap();
    }

    let report = op.direct_all(&bus, "maintenance at noon").await.unwrap();

    assert_eq!((report.sent.len(), report.failed.len()), (names.len(), 0));
    let overview = bus.overview().await.unwrap();
    assert_eq!(overview.agents_total, names.len());
    for agent in overview.agents {
        assert_eq!(agent.queued, 1, "{}", agent.name);
    }
    assert_eq!(overview.you.unwrap().direct, 0);
}

/// A full inbox and an agent that left after the list was read are named with
/// their reason; the agents after them still get the message.
#[tokio::test]
async fn an_agent_that_cannot_take_it_does_not_stop_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    let op = Operator::open(name("Boss"), Some(dir.path())).unwrap();
    common::register(&bus, &["Full", "Gone", "Vega"]).await;
    for _ in 0..MAX_PENDING_PER_AGENT {
        bus.send(&name("Vega"), &name("Full"), "x".into())
            .await
            .unwrap();
    }
    let report = op.direct_all(&bus, "first").await.unwrap();
    assert_eq!(report.sent, ["Gone", "Vega"]);
    assert_eq!(report.failed, [failure("Full", "queue_full")]);

    let listed = ["Full", "Gone", "Vega"].map(name);
    bus.deregister(&name("Gone")).await.unwrap();
    let report = op.direct_each(&bus, &listed, "second").await.unwrap();
    assert_eq!(report.sent, ["Vega"]);
    assert_eq!(
        report.failed,
        [
            failure("Full", "queue_full"),
            failure("Gone", "unregistered")
        ]
    );
}

/// An empty or oversized text is refused as a whole, before anyone gets it.
#[tokio::test]
async fn a_text_nobody_can_take_is_refused_once() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    let op = Operator::open(name("Boss"), Some(dir.path())).unwrap();
    for text in [
        "  \n".to_string(),
        "x".repeat(mentischat::bus::MAX_BODY_BYTES + 1),
    ] {
        let refused = op.direct_all(&bus, &text).await.unwrap_err();
        assert_eq!(refused.code(), "invalid_body");
    }
}
