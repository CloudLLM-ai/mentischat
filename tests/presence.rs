//! Who is listening: the roster says, per agent, whether a stream, a notify
//! watcher or a parked `check_inbox` is open, and whether two sessions are
//! fighting over one name. An agent that registered and went away is not
//! listening, however recently it was seen.

mod common;

use std::time::Duration;

use common::{fresh_bus, name, register};
use mentischat::bus::{Bus, Presence};

async fn presence_of(bus: &Bus, who: &str) -> Presence {
    bus.list_agents()
        .await
        .unwrap()
        .agents
        .into_iter()
        .find(|a| a.name.eq_ignore_ascii_case(who))
        .unwrap_or_else(|| panic!("{who} is not on the roster"))
        .presence
}

/// A registered agent with nothing open is away: its mail waits.
#[tokio::test]
async fn test_a_registered_agent_with_nothing_open_is_not_listening() {
    let (_d, bus) = fresh_bus("p1");
    register(&bus, &["a"]).await;
    let p = presence_of(&bus, "a").await;
    assert_eq!(p, Presence::default());
    assert!(!p.listening && !p.shared());
}

/// A stream, a notify watcher and a parked pull each make the agent
/// listening, are counted separately, and stop counting when they end.
#[tokio::test]
async fn test_each_way_of_listening_is_counted_and_ends_with_its_handle() {
    let (_d, bus) = fresh_bus("p2");
    register(&bus, &["a", "b"]).await;

    let stream = bus.open_stream(&name("a")).unwrap();
    let p = presence_of(&bus, "a").await;
    assert!(p.listening);
    assert_eq!((p.streams, p.watchers, p.pulls), (1, 0, 0));

    let watcher = bus.open_notify(&name("a")).unwrap();
    let p = presence_of(&bus, "a").await;
    assert_eq!((p.streams, p.watchers, p.pulls), (1, 1, 0));

    let b = bus.clone();
    let pull = tokio::spawn(async move { b.check_inbox(&name("b"), 30_000).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let p = presence_of(&bus, "b").await;
    assert_eq!(
        (p.streams, p.watchers, p.pulls),
        (0, 0, 1),
        "a pull is not a stream"
    );
    assert!(p.listening);
    bus.send(&name("a"), &name("b"), "wake".into())
        .await
        .unwrap();
    pull.await.unwrap().unwrap();
    assert!(!presence_of(&bus, "b").await.listening, "the pull ended");

    drop(watcher);
    drop(stream);
    assert_eq!(presence_of(&bus, "a").await, Presence::default());
}

/// A stream opened while another is open is a takeover: two sessions share
/// the name. One that reconnects after its stream closed is not.
#[tokio::test]
async fn test_a_takeover_marks_the_name_shared_but_a_reconnect_does_not() {
    let (_d, bus) = fresh_bus("p3");
    register(&bus, &["a", "b"]).await;

    let first = bus.open_stream(&name("a")).unwrap();
    drop(first);
    let second = bus.open_stream(&name("a")).unwrap();
    assert!(!presence_of(&bus, "a").await.shared(), "a reconnect");
    assert_eq!(presence_of(&bus, "a").await.takeovers, 0);

    let third = bus.open_stream(&name("a")).unwrap();
    let p = presence_of(&bus, "a").await;
    assert!(p.shared(), "a second session cut the first");
    assert_eq!(p.takeovers, 1);
    drop((second, third));
    assert!(!presence_of(&bus, "a").await.listening);
    assert_eq!(presence_of(&bus, "a").await.takeovers, 1, "it only goes up");
    assert_eq!(presence_of(&bus, "b").await.takeovers, 0, "per agent");
}

/// The wire shape: `presence` is an additive object on a roster entry.
#[tokio::test]
async fn test_list_agents_json_carries_presence_as_an_additive_object() {
    let (_d, bus) = fresh_bus("p4");
    register(&bus, &["a"]).await;
    let _stream = bus.open_stream(&name("a")).unwrap();
    let v = serde_json::to_value(bus.list_agents().await.unwrap()).unwrap();
    let p = &v["agents"][0]["presence"];
    assert_eq!(p["listening"], true);
    assert_eq!(p["streams"], 1);
    assert_eq!(p["watchers"], 0);
    assert_eq!(p["pulls"], 0);
    assert_eq!(p["takeovers"], 0);
    assert!(v["agents"][0]["queued"].is_number(), "older fields stay");
}

/// `whois` and the operator's view (the dashboard) report the same presence
/// as the roster.
#[tokio::test]
async fn test_whois_and_the_operator_view_report_presence() {
    let (_d, bus) = fresh_bus("p5");
    register(&bus, &["a"]).await;
    assert!(!bus.whois(&name("a")).await.unwrap().presence.listening);
    let _watcher = bus.open_notify(&name("a")).unwrap();
    assert_eq!(bus.whois(&name("a")).await.unwrap().presence.watchers, 1);
    let view = bus.operator_view().await.unwrap();
    let a = view.agents.iter().find(|x| x.name == "A").expect("a");
    assert!(a.presence.listening);
    let json = serde_json::to_value(&view.agents[0]).unwrap();
    assert!(json["presence"]["listening"].is_boolean());
}
