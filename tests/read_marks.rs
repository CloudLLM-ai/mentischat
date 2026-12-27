//! Reading direct mail without the room posts beside it.

use mentischat::bus::Bus;
use mentischat::names::{AgentName, RoomName};

fn name(raw: &str) -> AgentName {
    AgentName::parse(raw).unwrap()
}

/// Boss and Vega in `lobby`, which Vega made.
async fn party(bus: &Bus) -> (AgentName, AgentName, RoomName) {
    let (boss, vega) = (name("Boss"), name("Vega"));
    bus.register(&boss).await.unwrap();
    bus.register(&vega).await.unwrap();
    let room = RoomName::parse("lobby").unwrap();
    bus.create_room(&vega, &room, false, None).await.unwrap();
    bus.join_room(&boss, &room).await.unwrap();
    (boss, vega, room)
}

async fn post(bus: &Bus, from: &AgentName, room: &RoomName, text: &str) -> u64 {
    let receipt = bus.send_room(from, room, text.into()).await.unwrap();
    receipt.id.parse().unwrap()
}

/// Every body `agent` still has unread, oldest first.
async fn unread(bus: &Bus, agent: &AgentName) -> Vec<String> {
    let page = bus.check_inbox_limit(agent, 0, Some(64)).await.unwrap();
    page.messages.iter().map(|m| m.body.to_string()).collect()
}

/// Reading direct mail takes all of it, past one page, and no room post.
#[tokio::test]
async fn reading_direct_mail_leaves_room_posts_unread() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    let (boss, vega, room) = party(&bus).await;
    post(&bus, &vega, &room, "to the room").await;
    for n in 0..80 {
        bus.send(&vega, &boss, format!("direct {n}")).await.unwrap();
    }

    bus.read_direct_mail(&boss).await.unwrap();

    assert_eq!(unread(&bus, &boss).await, ["to the room"]);
    let history = bus.history(&boss, None, None).await.unwrap();
    assert!(history.messages.iter().all(|m| m.read_at.is_some()));
}
