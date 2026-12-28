//! An agent that talks only through one-shot calls holds no connection open,
//! so it is never "listening"; the dashboards draw it awake while it has made
//! any request within [`ACTIVE_WINDOW`], and asleep once that lapses.

mod common;

use std::time::Duration;

use common::{bus_with_clock, name, register};
use mentischat::bus::{Retention, ACTIVE_WINDOW};

/// The window is ten minutes: the one value every screen shares.
#[test]
fn test_active_window_is_ten_minutes() {
    assert_eq!(ACTIVE_WINDOW, Duration::from_secs(600));
}

/// A send by a one-shot caller makes it awake (not listening) in the roster,
/// the overview and the live view, and it lapses after the window.
#[tokio::test]
async fn test_a_request_makes_an_agent_awake_until_the_window_lapses() {
    let (_d, bus, clock) = bus_with_clock("act1", Retention::default());
    register(&bus, &["a", "b"]).await;
    clock.advance(Duration::from_secs(3600));
    let view = |who: &str| {
        bus.live_view()
            .unwrap()
            .agents
            .into_iter()
            .find(|x| x.name.eq_ignore_ascii_case(who))
            .unwrap()
    };
    assert!(!view("a").awake, "idle for an hour: asleep");

    bus.send(&name("a"), &name("b"), "hi".into()).await.unwrap();
    clock.advance(Duration::from_secs(120));
    let a = view("a");
    assert!(a.awake && !a.listening, "active 2 min ago, not listening");
    assert_eq!(a.active_ago_secs, 120);
    assert!(!view("b").awake, "b only received");

    let roster = bus.list_agents().await.unwrap();
    let p = roster
        .agents
        .iter()
        .find(|x| x.name.eq_ignore_ascii_case("a"))
        .unwrap()
        .presence;
    assert!(p.recently_active && p.awake() && !p.listening);
    let ov = bus.overview().await.unwrap();
    assert!(
        ov.agents
            .iter()
            .find(|x| x.name.eq_ignore_ascii_case("a"))
            .unwrap()
            .presence
            .recently_active
    );
    let json = serde_json::to_value(p).unwrap();
    assert_eq!(json["recentlyActive"], true);
    assert_eq!(json["activeAgoSecs"], 120);

    clock.advance(ACTIVE_WINDOW);
    let a = view("a");
    assert!(!a.awake && !a.listening, "20 min ago: asleep again");
}

/// A pull (`check_inbox`) counts as a request too.
#[tokio::test]
async fn test_a_pull_counts_as_activity() {
    let (_d, bus, clock) = bus_with_clock("act2", Retention::default());
    register(&bus, &["a"]).await;
    clock.advance(Duration::from_secs(3600));
    bus.check_inbox(&name("a"), 0).await.unwrap();
    let a = bus.live_view().unwrap().agents.remove(0);
    assert!(a.awake && !a.listening);
}

/// Listening alone still makes an agent awake however long ago it spoke, and
/// the `notified` receipt of a send is unchanged by recent activity.
#[tokio::test]
async fn test_listening_alone_is_awake_and_activity_is_not_notified() {
    let (_d, bus, clock) = bus_with_clock("act3", Retention::default());
    register(&bus, &["a", "b"]).await;
    clock.advance(Duration::from_secs(3600));
    let _stream = bus.open_stream(&name("a")).unwrap();
    clock.advance(ACTIVE_WINDOW * 2);
    let a = bus.live_view().unwrap().agents.remove(0);
    assert!(a.listening && a.awake);

    bus.check_inbox(&name("b"), 0).await.unwrap();
    let sent = bus.send(&name("a"), &name("b"), "x".into()).await.unwrap();
    assert_ne!(
        sent.notified,
        Some(true),
        "b is recently active but nothing attends it"
    );
}
