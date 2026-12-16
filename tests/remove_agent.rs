//! The operator removes one absent agent: what goes, what stays reserved, and
//! who is refused.

mod common;

use std::time::Duration;

use common::{bus_with_clock, idle_after, name, register};
use mentischat::bus::AgentRemoval;
use mentischat::signed::Keypair;
use mentischat::tui::execute_agent_removal;

const HOUR: Duration = Duration::from_secs(3_600);

#[tokio::test]
async fn an_absent_agent_goes_with_its_mail_and_its_rooms() {
    let (_d, bus, clock) = bus_with_clock("remove", idle_after(86_400));
    register(&bus, &["Vega", "Orion"]).await;
    let ops = common::room("ops");
    bus.create_room(&name("Vega"), &ops, false, None)
        .await
        .unwrap();
    bus.join_room(&name("Orion"), &ops).await.unwrap();
    for body in ["one", "two"] {
        bus.send(&name("Vega"), &name("Orion"), body.into())
            .await
            .unwrap();
    }
    clock.advance(HOUR);

    let removed = bus.remove_absent_agent(&name("orion"), HOUR).await.unwrap();
    let AgentRemoval::Removed(out) = removed else {
        panic!("{removed:?}")
    };
    assert_eq!((out.agent.as_str(), out.discarded), ("Orion", 2));
    let view = bus.operator_view().await.unwrap();
    assert_eq!(view.agents.len(), 1);
    assert_eq!(view.rooms[0].members.len(), 1);
    assert_eq!(view.unread, 0);
    let again = bus.remove_absent_agent(&name("Orion"), HOUR).await;
    assert_eq!(again.unwrap_err().code(), "unregistered");
}

/// The operator has no signature for a name someone else's key holds, so
/// removing it must not free it for a stranger.
#[tokio::test]
async fn a_removed_name_stays_reserved_for_its_key() {
    let dir = tempfile::tempdir().unwrap();
    let clock = common::ManualClock::new();
    let time = clock.clone();
    let (bus, _) = mentischat::bus::Bus::with_retention(dir.path(), idle_after(86_400))
        .unwrap()
        .with_clock(move || time.now_ms())
        .with_key_registry(&dir.path().join("keys.jsonl"))
        .unwrap();
    register(&bus, &["Orion"]).await;
    let orion = name("Orion");
    let owner = common::bind_key(&bus, "Orion", 1).await;
    clock.advance(HOUR);
    assert!(matches!(
        bus.remove_absent_agent(&orion, HOUR).await.unwrap(),
        AgentRemoval::Removed(_)
    ));
    // Past the hold it is still nobody else's.
    clock.advance(Duration::from_secs(86_400));
    let stranger = Keypair::from_seed([2; 32]);
    let theirs = common::proven_reclaim(&stranger, "Orion", 10);
    assert!(bus.register_with(&orion, theirs).await.is_err());
    assert_eq!(bus.register(&orion).await.unwrap_err().code(), "name_taken");
    let owners = common::proven_reclaim(&owner, "Orion", 10);
    assert!(bus.register_with(&orion, owners).await.is_ok());
}

#[tokio::test]
async fn an_agent_that_is_here_is_kept() {
    let (_d, bus, clock) = bus_with_clock("remove-kept", idle_after(86_400));
    register(&bus, &["Back", "Open", "Operator"]).await;
    bus.keep_resident(&name("Operator"));
    clock.advance(HOUR);
    let stream = bus.open_notify(&name("Open")).unwrap();
    // Seen again after the operator was shown an hour.
    bus.check_inbox(&name("Back"), 0).await.unwrap();

    for (agent, why) in [
        ("Back", "just seen"),
        ("Open", "connected"),
        ("Operator", "own agent"),
    ] {
        let refused = execute_agent_removal(&bus, agent, HOUR).await.unwrap_err();
        assert!(refused.contains(why), "{refused}");
    }
    assert_eq!(bus.operator_view().await.unwrap().agents.len(), 3);

    drop(stream);
    clock.advance(HOUR);
    let done = execute_agent_removal(&bus, "Open", HOUR).await.unwrap();
    assert_eq!(done, "removed Open, 0 messages deleted");
}

/// What was removed stays removed after a crash.
#[tokio::test]
async fn a_removal_is_stored_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(mentischat::bus::STORE_FILE);
    let open = || {
        mentischat::bus::Bus::new(dir.path())
            .unwrap()
            .with_store(&path)
            .unwrap()
    };
    let bus = open();
    register(&bus, &["Vega", "Orion"]).await;
    let out = bus
        .remove_absent_agent(&name("Orion"), Duration::ZERO)
        .await;
    assert!(matches!(out.unwrap(), AgentRemoval::Removed(_)));
    drop(bus);
    let left = open().operator_view().await.unwrap().agents;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].name, "Vega");
}
