//! The views show the operator as the person, apart from the agents, while the
//! roster keeps it as a name like any other.

use mentischat::bus::Bus;
use mentischat::names::{AgentName, RoomName};
use mentischat::signed::Keypair;

fn name(raw: &str) -> AgentName {
    AgentName::parse(raw).unwrap()
}

/// The overview and the operator's view leave the operator, under a custom
/// name, out of the agents and their counts, and give its direct mail alone.
#[tokio::test]
async fn the_views_show_the_operator_apart_from_the_agents() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap();
    let (boss, vega) = (name("Boss"), name("Vega"));
    bus.register(&boss).await.unwrap();
    bus.register(&vega).await.unwrap();
    let room = RoomName::parse("lobby").unwrap();
    bus.create_room(&vega, &room, false, None).await.unwrap();
    bus.join_room(&boss, &room).await.unwrap();
    bus.send(&vega, &boss, "direct".into()).await.unwrap();
    bus.send_room(&vega, &room, "to the room".into())
        .await
        .unwrap();
    bus.send(&boss, &vega, "reply".into()).await.unwrap();

    // With no operator, every name is an agent.
    let overview = bus.overview().await.unwrap();
    assert_eq!((overview.agents.len(), overview.agents_total), (2, 2));
    assert_eq!(overview.you, None);

    bus.set_operator(&boss, Keypair::from_seed([9; 32]).public())
        .unwrap();
    let overview = bus.overview().await.unwrap();
    let names: Vec<&str> = overview.agents.iter().map(|a| a.name.as_str()).collect();
    assert_eq!((names, overview.agents_total), (vec!["Vega"], 1));
    let you = overview.you.unwrap();
    assert_eq!((you.name.as_str(), you.direct), ("Boss", 1));

    let view = bus.operator_view().await.unwrap();
    assert_eq!((view.agents.len(), view.agents_total), (1, 1));
    assert_eq!(view.you.unwrap().direct, 1);
    // The total is direct mail for agents: Vega's one, not the operator's.
    assert_eq!(view.unread, 1);
    assert_eq!((view.agents[0].queued, view.agents[0].direct), (1, 1));

    // The roster itself is as before: agents still see the operator.
    let roster = bus.list_agents().await.unwrap();
    let listed = roster.agents.iter().find(|a| a.name == "Boss").unwrap();
    assert_eq!(listed.queued, 2);
}
