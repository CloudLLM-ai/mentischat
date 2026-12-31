//! The terminal view's Rooms tab and system rooms: the Leaders-League Stadium
//! wears a `[SYSTEM]` badge and its name, offers no management controls, and
//! every management key says why instead of sending a request the daemon
//! would refuse (`system_room`).
use std::sync::{Arc, Mutex};

use mentischat::bus::{OperatorMember, OperatorRoom, Role, SystemRoom};
use mentischat::tui::{Dashboard, Info, MainTab, RoomAction, RoomActionOutcome};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::Terminal;

fn member(agent: &str, role: Role) -> OperatorMember {
    OperatorMember {
        agent: agent.into(),
        role: Some(role),
        fingerprint: Some("aaaa".into()),
        unread: 0,
    }
}

fn room(name: &str, system: Option<SystemRoom>) -> OperatorRoom {
    OperatorRoom {
        system,
        room: name.into(),
        description: system.map(|s| s.description().to_string()),
        public: system.is_none(),
        signed: true,
        encrypted: false,
        observed_mls: false,
        // The operator holds the league's seat as its admin, as the daemon founds it.
        members: vec![
            member("operator", Role::Admin),
            member("Vega", Role::Participant),
        ],
        invited: vec![],
        banned: vec![],
        messages: 0,
        newest: 0,
        paused: false,
    }
}

/// A dashboard on the Rooms tab with `#leaders-league` selected (it sorts first),
/// recording every room action it would send.
fn league_dash() -> (Dashboard, Arc<Mutex<Vec<RoomAction>>>) {
    let actions: Arc<Mutex<Vec<RoomAction>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = actions.clone();
    let mut dash = Dashboard::new(Info {
        version: "9.9.9".into(),
        url: "http://127.0.0.1:9480".into(),
    })
    .with_room_handler(move |act| {
        recorded.lock().unwrap().push(act.clone());
        Ok(RoomActionOutcome::Message("ok".into()))
    });
    dash.update_rooms(
        vec![
            room("leaders-league", Some(SystemRoom::LeadersLeague)),
            room("lobby", None),
        ],
        None,
    );
    dash.set_main_tab(MainTab::Rooms);
    assert_eq!(dash.selected_room(), Some("leaders-league"));
    (dash, actions)
}

fn rendered(dash: &mut Dashboard) -> String {
    let mut term = Terminal::new(TestBackend::new(140, 36)).unwrap();
    term.draw(|f| dash.render(f)).unwrap();
    let buf = term.backend().buffer().clone();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_league_wears_a_system_badge_and_offers_no_management_controls() {
    let (mut dash, _) = league_dash();
    let screen = rendered(&mut dash);
    assert!(screen.contains("[SYSTEM]"), "{screen}");
    assert!(screen.contains("Leaders-League Stadium"), "{screen}");
    assert!(
        screen.contains("sys #leaders-league"),
        "the list tags it: {screen}"
    );
    assert!(!screen.contains("[+Invite]"), "{screen}");
    assert!(!screen.contains("[Del]"), "{screen}");
    assert!(
        screen.contains("members follow the chain of command"),
        "the footer says why: {screen}"
    );
    for gone in [
        "[Demote]", "[Kick]", "[Ban]", "i invite", "x revoke", "D del",
    ] {
        assert!(!screen.contains(gone), "{gone} still offered: {screen}");
    }
    assert!(
        screen.contains("seated by the chain of command"),
        "{screen}"
    );
}

#[test]
fn every_management_key_on_the_league_says_why_and_sends_nothing() {
    for key in [
        'i', 't', 'x', 'X', 'D', 'P', 'L', 'J', 'p', 'd', 'K', 'b', 'u',
    ] {
        let (mut dash, actions) = league_dash();
        dash.on_key(KeyCode::Char(key), KeyModifiers::NONE);
        // Whatever prompt might have opened, confirming it must not send anything either.
        dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
        assert!(
            actions.lock().unwrap().is_empty(),
            "{key}: sent {:?}",
            actions.lock().unwrap()
        );
        let screen = rendered(&mut dash);
        assert!(
            screen.contains("is a system room"),
            "{key}: no reason shown: {screen}"
        );
    }
}

#[test]
fn an_ordinary_room_keeps_its_controls() {
    let (mut dash, actions) = league_dash();
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(dash.selected_room(), Some("lobby"));
    let screen = rendered(&mut dash);
    assert!(screen.contains("[+Invite]"), "{screen}");
    assert!(!screen.contains("[SYSTEM]"), "{screen}");
    dash.on_key(KeyCode::Char('L'), KeyModifiers::NONE);
    assert!(matches!(
        actions.lock().unwrap().as_slice(),
        [RoomAction::LeaveRoom { .. }]
    ));
}
