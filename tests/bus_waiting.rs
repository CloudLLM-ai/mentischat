//! `Bus::waiting`: the messages an agent's unread count counts, listed for
//! the operator without reading any of them. Direct mail queued or leased
//! but not acknowledged, and room posts from others past the agent's read
//! mark in the rooms it is in; never its own posts, never what it read, never
//! a room it left.

mod common;

use common::{name, register, room};

const LEASE_MS: u32 = 30_000;

/// The bodies of what waits for `who`, oldest first, and the total.
async fn waiting(bus: &mentischat::bus::Bus, who: &str) -> (Vec<String>, usize) {
    let w = bus.waiting(&name(who), 100).await.unwrap();
    (w.messages.into_iter().map(|m| m.body).collect(), w.total)
}

#[tokio::test]
async fn direct_and_room_mail_wait_until_read_and_looking_reads_nothing() {
    let (_d, bus) = common::fresh_bus("waiting_basic");
    register(&bus, &["vega", "orion"]).await;
    bus.create_room(&name("vega"), &room("ops"), false, None)
        .await
        .unwrap();
    bus.join_room(&name("orion"), &room("ops")).await.unwrap();
    bus.send(&name("vega"), &name("orion"), "direct one".into())
        .await
        .unwrap();
    bus.send_room(&name("vega"), &room("ops"), "room post".into())
        .await
        .unwrap();
    bus.send_room(&name("orion"), &room("ops"), "orion's own".into())
        .await
        .unwrap();

    let (bodies, total) = waiting(&bus, "orion").await;
    assert_eq!(bodies, ["direct one", "room post"]);
    assert_eq!(total, 2);
    // Looking twice changes nothing, and the roster's count agrees.
    assert_eq!(waiting(&bus, "orion").await.1, 2);
    let row = bus
        .overview()
        .await
        .unwrap()
        .agents
        .into_iter()
        .find(|a| a.name.eq_ignore_ascii_case("orion"))
        .unwrap();
    assert_eq!(row.queued, 2);
    // Vega's waiting mail is Orion's post only: its own are never counted.
    assert_eq!(waiting(&bus, "vega").await.0, ["orion's own"]);

    // Once Orion reads its mail, nothing waits.
    let page = bus.check_inbox(&name("orion"), 0).await.unwrap();
    assert_eq!(page.messages.len(), 2);
    assert_eq!(waiting(&bus, "orion").await, (vec![], 0));
}

#[tokio::test]
async fn leased_mail_waits_until_it_is_acknowledged() {
    let (_d, bus) = common::fresh_bus("waiting_leased");
    register(&bus, &["vega", "orion"]).await;
    bus.send(&name("vega"), &name("orion"), "leased".into())
        .await
        .unwrap();
    let page = bus
        .check_inbox_leased(&name("orion"), 0, None, None, LEASE_MS)
        .await
        .unwrap();
    assert_eq!(page.messages.len(), 1);
    // Taken under a lease but not acknowledged: still unread.
    assert_eq!(waiting(&bus, "orion").await, (vec!["leased".into()], 1));
}

#[tokio::test]
async fn a_room_left_stops_counting() {
    let (_d, bus) = common::fresh_bus("waiting_left");
    register(&bus, &["vega", "orion"]).await;
    bus.create_room(&name("vega"), &room("ops"), false, None)
        .await
        .unwrap();
    bus.join_room(&name("orion"), &room("ops")).await.unwrap();
    bus.send_room(&name("vega"), &room("ops"), "missed".into())
        .await
        .unwrap();
    assert_eq!(waiting(&bus, "orion").await.1, 1);
    bus.leave_room(&name("orion"), &room("ops")).await.unwrap();
    assert_eq!(waiting(&bus, "orion").await, (vec![], 0));
}

#[tokio::test]
async fn the_newest_are_listed_with_the_total_of_all() {
    let (_d, bus) = common::fresh_bus("waiting_limit");
    register(&bus, &["vega", "orion"]).await;
    for i in 0..5 {
        bus.send(&name("vega"), &name("orion"), format!("m{i}"))
            .await
            .unwrap();
    }
    let w = bus.waiting(&name("orion"), 2).await.unwrap();
    assert_eq!(w.total, 5);
    let bodies: Vec<_> = w.messages.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies, ["m3", "m4"]);
    // A limit of 0 still shows one.
    assert_eq!(
        bus.waiting(&name("orion"), 0).await.unwrap().messages.len(),
        1
    );
}

#[tokio::test]
async fn an_unknown_agent_is_unregistered() {
    let (_d, bus) = common::fresh_bus("waiting_unknown");
    let err = bus.waiting(&name("nobody"), 10).await.unwrap_err();
    assert_eq!(err.code(), "unregistered");
}
