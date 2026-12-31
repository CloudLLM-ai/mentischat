//! The kick and ban questions: what asks them, what answers them, which agent
//! an answer reaches, and that nothing behind them takes input while one is
//! open.

use std::sync::{Arc, Mutex};

use mentischat::bus::{AgentOverview, Ban, OperatorMember, OperatorRoom, Overview, Role};
use mentischat::tui::{Dashboard, Focus, Info, MainTab, RoomAction, RoomActionOutcome};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::Terminal;

const NONE: KeyModifiers = KeyModifiers::NONE;

type Sent = Arc<Mutex<Vec<RoomAction>>>;

fn member(agent: &str, role: Role) -> OperatorMember {
    OperatorMember {
        agent: agent.into(),
        role: Some(role),
        fingerprint: None,
        unread: 0,
    }
}

fn room(name: &str, members: Vec<OperatorMember>) -> OperatorRoom {
    OperatorRoom {
        system: None,
        room: name.into(),
        description: None,
        public: false,
        signed: true,
        encrypted: false,
        observed_mls: false,
        members,
        invited: vec![],
        banned: vec![],
        messages: 0,
        newest: 0,
        paused: false,
    }
}

/// `#ops`, which the operator runs: Vega and Lyra are members, Orion is invited
/// and Mallory is banned. The operator is only a participant of `#guest`.
fn rooms() -> Vec<OperatorRoom> {
    let mut ops = room(
        "ops",
        vec![
            member("operator", Role::Admin),
            member("Vega", Role::Participant),
            member("Lyra", Role::Participant),
        ],
    );
    ops.invited = vec!["Orion".into()];
    ops.banned = vec![Ban {
        agent: "Mallory".into(),
        public_key: None,
    }];
    let guest = room(
        "guest",
        vec![
            member("operator", Role::Participant),
            member("Vega", Role::Admin),
        ],
    );
    vec![ops, guest]
}

/// The Rooms tab on `#ops` with the participants focused and Vega selected.
fn dashboard() -> (Dashboard, Sent) {
    dashboard_on(rooms())
}

fn dashboard_on(rooms: Vec<OperatorRoom>) -> (Dashboard, Sent) {
    let sent: Sent = Arc::default();
    let record = sent.clone();
    let mut dash = Dashboard::new(Info {
        version: "9.9.9".into(),
        url: "http://127.0.0.1:9480".into(),
    })
    .with_room_handler(move |action| {
        record.lock().unwrap().push(action);
        Ok(RoomActionOutcome::Message("done".into()))
    });
    dash.update(
        Vec::new(),
        Overview {
            agents_total: 1,
            agents: vec![AgentOverview {
                name: "Vega".into(),
                ..AgentOverview::default()
            }],
            messages_sent: 0,
            you: None,
        },
    );
    dash.update_rooms(rooms, None);
    dash.set_main_tab(MainTab::Rooms);
    dash.on_key(KeyCode::Tab, NONE);
    dash.on_key(KeyCode::Down, NONE);
    (dash, sent)
}

fn painted(dash: &mut Dashboard, w: u16, h: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| dash.render(f)).unwrap();
    term.backend().buffer().clone()
}

fn rows(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

/// What the question's box says, its rows joined by spaces.
fn boxed(buf: &Buffer) -> String {
    let (left, top) = (0..buf.area.height)
        .find_map(|y| {
            let row = rows(buf).swap_remove(usize::from(y));
            let byte = row.find("┌ Kick from").or_else(|| row.find("┌ Ban from"))?;
            Some((row[..byte].chars().count() as u16, y))
        })
        .expect("no question is drawn");
    let right = (left + 1..buf.area.width)
        .find(|&x| buf[(x, top)].symbol() == "┐")
        .expect("the box has no right corner");
    (top + 1..buf.area.height)
        .take_while(|&y| buf[(left, y)].symbol() == "│")
        .map(|y| {
            let row: String = (left + 1..right).map(|x| buf[(x, y)].symbol()).collect();
            row.trim().to_owned()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn screen(dash: &mut Dashboard) -> String {
    rows(&painted(dash, 120, 36)).join("\n")
}

/// Column and row of the first `needle`; every cell here is one column wide.
fn find(dash: &mut Dashboard, needle: &str) -> (u16, u16) {
    for (y, row) in rows(&painted(dash, 120, 36)).iter().enumerate() {
        if let Some(byte) = row.find(needle) {
            return (row[..byte].chars().count() as u16, y as u16);
        }
    }
    panic!("missing {needle:?}");
}

fn click(dash: &mut Dashboard, needle: &str) {
    let (x, y) = find(dash, needle);
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x + 1, y);
}

fn type_text(dash: &mut Dashboard, text: &str) {
    for c in text.chars() {
        dash.on_key(KeyCode::Char(c), NONE);
    }
}

/// Open the `x` prompt, set its mode (`Tab` presses) and submit `name`.
fn submit_peer(dash: &mut Dashboard, tabs: usize, name: &str) {
    dash.on_key(KeyCode::Char('x'), NONE);
    for _ in 0..tabs {
        dash.on_key(KeyCode::Tab, NONE);
    }
    for _ in 0..80 {
        dash.on_key(KeyCode::Backspace, NONE);
    }
    type_text(dash, name);
    dash.on_key(KeyCode::Enter, NONE);
}

const KICK_MODE: usize = 0;
const BAN_MODE: usize = 1;

fn kick(agent: &str) -> RoomAction {
    RoomAction::KickPeer {
        room: "ops".into(),
        agent: agent.into(),
    }
}

fn ban(agent: &str) -> RoomAction {
    RoomAction::BanPeer {
        room: "ops".into(),
        agent: agent.into(),
    }
}

fn taken(sent: &Sent) -> Vec<RoomAction> {
    sent.lock().unwrap().drain(..).collect()
}

fn asked(dash: &mut Dashboard) -> bool {
    screen(dash).contains("[n] Cancel")
}

/// One way of asking, and the action a yes to it sends.
type Way = (&'static str, fn(&mut Dashboard), fn() -> RoomAction);

fn ways() -> [Way; 6] {
    [
        (
            "K",
            |d| {
                d.on_key(KeyCode::Char('K'), KeyModifiers::SHIFT);
            },
            || kick("Vega"),
        ),
        (
            "b",
            |d| {
                d.on_key(KeyCode::Char('b'), NONE);
            },
            || ban("Vega"),
        ),
        ("[Kick]", |d| click(d, "[Kick]"), || kick("Vega")),
        ("[Ban]", |d| click(d, "[Ban]"), || ban("Vega")),
        (
            "x then Kick",
            |d| submit_peer(d, KICK_MODE, "Lyra"),
            || kick("Lyra"),
        ),
        (
            "x then Ban",
            |d| submit_peer(d, BAN_MODE, "Lyra"),
            || ban("Lyra"),
        ),
    ]
}

#[test]
fn every_way_of_kicking_or_banning_asks_and_yes_sends_it_once() {
    for (way, ask, action) in ways() {
        for yes in [Some('y'), Some('Y'), None] {
            let (mut dash, sent) = dashboard();
            ask(&mut dash);
            assert!(asked(&mut dash), "{way}");
            assert_eq!(taken(&sent), [], "{way} sent before the answer");

            let at = find(&mut dash, "[y] ");
            match yes {
                Some(c) => {
                    dash.on_key(KeyCode::Char(c), NONE);
                }
                None => click(&mut dash, "[y] "),
            }
            assert_eq!(taken(&sent), [action()], "{way} {yes:?}");
            assert!(!asked(&mut dash), "{way}");

            dash.on_key(KeyCode::Char('y'), NONE);
            dash.on_mouse(MouseEventKind::Down(MouseButton::Left), at.0 + 1, at.1);
            assert_eq!(taken(&sent), [], "{way} acted twice");
        }
    }
}

#[test]
fn no_closes_it_and_sends_nothing() {
    for (way, ask, _) in ways() {
        for no in [
            Some(KeyCode::Char('n')),
            Some(KeyCode::Char('N')),
            Some(KeyCode::Esc),
            None,
        ] {
            let (mut dash, sent) = dashboard();
            ask(&mut dash);
            match no {
                Some(key) => {
                    assert!(!dash.on_key(key, NONE), "{way} {no:?}");
                }
                None => click(&mut dash, "[n] Cancel"),
            }
            assert!(!asked(&mut dash), "{way} {no:?}");
            dash.on_key(KeyCode::Char('y'), NONE);
            assert_eq!(taken(&sent), [], "{way} {no:?}");
        }
    }
}

#[test]
fn other_keys_and_enter_do_nothing_and_ctrl_c_stops_the_view() {
    let (mut dash, sent) = dashboard();
    dash.on_key(KeyCode::Char('K'), KeyModifiers::SHIFT);
    for key in [
        KeyCode::Enter,
        KeyCode::Char('q'),
        KeyCode::Char('x'),
        KeyCode::Char('b'),
        KeyCode::Char('?'),
        KeyCode::Char('e'),
        KeyCode::Char('1'),
        KeyCode::Tab,
        KeyCode::Down,
    ] {
        assert!(!dash.on_key(key, NONE), "{key:?}");
        assert!(asked(&mut dash), "{key:?}");
    }
    assert_eq!(dash.main_tab(), MainTab::Rooms);
    assert_eq!(taken(&sent), []);
    assert!(dash.on_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(taken(&sent), []);
}

#[test]
fn clicks_scroll_and_paste_behind_it_are_ignored() {
    let (mut dash, sent) = dashboard();
    let logs_tab = find(&mut dash, " Logs ");
    let (bx, by) = find(&mut dash, "[Ban]");
    dash.on_key(KeyCode::Char('K'), KeyModifiers::SHIFT);
    let before = screen(&mut dash);

    for (x, y) in [logs_tab, (bx + 1, by), (0, 0)] {
        dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    }
    for kind in [MouseEventKind::ScrollUp, MouseEventKind::ScrollDown] {
        dash.on_mouse(kind, 60, 18);
    }
    dash.on_paste("y");

    assert_eq!(screen(&mut dash), before);
    assert_eq!(dash.main_tab(), MainTab::Rooms);
    assert_eq!(dash.focus(), Focus::Logs);
    assert_eq!(taken(&sent), []);
}

/// The room list and selection change while the question is open.
#[test]
fn the_answer_reaches_the_room_and_agent_that_were_asked_about() {
    let (mut dash, sent) = dashboard();
    dash.on_key(KeyCode::Char('K'), KeyModifiers::SHIFT);

    // Vega's row is gone, so another row is selected.
    let mut changed = rooms();
    changed[0].members.retain(|m| m.agent != "Vega");
    dash.update_rooms(changed, None);
    dash.on_key(KeyCode::Char('y'), NONE);
    assert_eq!(taken(&sent), [kick("Vega")]);

    // The room itself is gone, so another room is selected.
    let (mut dash, sent) = dashboard();
    dash.on_key(KeyCode::Char('b'), NONE);
    dash.update_rooms(rooms().split_off(1), None);
    assert_eq!(dash.selected_room(), Some("guest"));
    dash.on_key(KeyCode::Char('y'), NONE);
    assert_eq!(taken(&sent), [ban("Vega")]);
}

#[test]
fn a_refusal_answers_at_once_without_a_question() {
    let refused = |dash: &mut Dashboard, sent: &Sent, why: &str| {
        let text = screen(dash);
        assert!(text.contains(why), "{why}: {text}");
        assert!(!text.contains("[n] Cancel"), "{why}: {text}");
        dash.on_key(KeyCode::Char('y'), NONE);
        assert_eq!(taken(sent), [], "{why}");
    };

    // Not a member: the selected row is invited, or banned.
    let (mut dash, sent) = dashboard();
    dash.on_key(KeyCode::Down, NONE); // Lyra
    dash.on_key(KeyCode::Down, NONE); // Orion, invited
    dash.on_key(KeyCode::Char('K'), KeyModifiers::SHIFT);
    refused(&mut dash, &sent, "Orion is not a current member of #ops");

    // Already banned.
    let (mut dash, sent) = dashboard();
    for _ in 0..3 {
        dash.on_key(KeyCode::Down, NONE); // Mallory
    }
    dash.on_key(KeyCode::Char('b'), NONE);
    refused(&mut dash, &sent, "Mallory is already banned");

    // Not an admin of the room.
    let (mut dash, sent) = dashboard_on(rooms().split_off(1));
    for key in ['K', 'b'] {
        dash.on_key(KeyCode::Char(key), NONE);
        refused(&mut dash, &sent, "admin");
    }

    // The operator, from its own row and by name.
    let why = "is the operator: nobody can remove, ban or demote it in #ops";
    for key in ['K', 'b'] {
        let (mut dash, sent) = dashboard();
        dash.on_key(KeyCode::Up, NONE); // the operator
        dash.on_key(KeyCode::Char(key), NONE);
        refused(&mut dash, &sent, why);
    }
    for tabs in [KICK_MODE, BAN_MODE] {
        let (mut dash, sent) = dashboard();
        submit_peer(&mut dash, tabs, "Operator");
        refused(&mut dash, &sent, why);
    }

    // Nothing selected: with no room there is nobody to ask about.
    let (mut dash, sent) = dashboard_on(vec![]);
    for key in ['K', 'b'] {
        dash.on_key(KeyCode::Char(key), NONE);
        assert!(!asked(&mut dash), "{key}");
        dash.on_key(KeyCode::Char('y'), NONE);
        assert_eq!(taken(&sent), [], "{key}");
    }

    // An empty name, a name that is not one, and a stranger to kick.
    for (tabs, name, why) in [
        (KICK_MODE, "", "enter a peer name"),
        (BAN_MODE, "  ", "enter a peer name"),
        (KICK_MODE, "not a name", "invalid"),
        (BAN_MODE, "not a name", "invalid"),
        (
            KICK_MODE,
            "Nobody",
            "Nobody is not a current member of #ops",
        ),
    ] {
        let (mut dash, sent) = dashboard();
        submit_peer(&mut dash, tabs, name);
        refused(&mut dash, &sent, why);
    }
}

/// The words say what will happen to this agent, whatever the case it was
/// typed in.
#[test]
fn the_question_says_what_happens_to_the_agent_it_names() {
    for (tabs, name, question, effect, action) in [
        (
            KICK_MODE,
            "vega",
            "Kick vega from the room ops?",
            "vega leaves the room and the room is told.",
            kick("vega"),
        ),
        (
            KICK_MODE,
            "orion",
            "Kick orion from the room ops?",
            "orion has not joined. Its invitation to the room ops is",
            kick("orion"),
        ),
        (
            BAN_MODE,
            "VEGA",
            "Ban VEGA from the room ops?",
            "VEGA leaves the room and cannot join it again until it is",
            ban("VEGA"),
        ),
        (
            BAN_MODE,
            "Orion",
            "Ban Orion from the room ops?",
            "Orion cannot join the room ops until it is unbanned.",
            ban("Orion"),
        ),
        (
            BAN_MODE,
            "Stranger",
            "Ban Stranger from the room ops?",
            "Stranger cannot join the room ops until it is unbanned.",
            ban("Stranger"),
        ),
    ] {
        let (mut dash, sent) = dashboard();
        submit_peer(&mut dash, tabs, name);
        let text = screen(&mut dash);
        assert!(text.contains(question), "{question}: {text}");
        assert!(text.contains(effect), "{effect}: {text}");
        dash.on_key(KeyCode::Char('y'), NONE);
        assert_eq!(taken(&sent), [action]);
    }
}

#[test]
fn the_footer_names_the_answers_while_it_is_open() {
    for (key, hint) in [('K', "y kick"), ('b', "y ban")] {
        let (mut dash, _) = dashboard();
        dash.on_key(KeyCode::Char(key), NONE);
        let footer = rows(&painted(&mut dash, 120, 36)).pop().unwrap();
        assert!(footer.contains(hint), "{footer}");
        assert!(footer.contains("n/Esc cancel"), "{footer}");
        assert!(!footer.contains("quit"), "{footer}");
    }
}

/// The longest names a room and an agent can have stay whole at 80x24.
#[test]
fn it_is_drawn_whole_at_80x24_and_120x36_and_survives_a_tiny_screen() {
    let agent = format!("A{}", "g".repeat(62));
    let long_room = format!("r{}", "m".repeat(62));
    let long = room(
        &long_room,
        vec![
            member("operator", Role::Admin),
            member(&agent, Role::Participant),
        ],
    );
    for key in ['K', 'b'] {
        let (mut dash, sent) = dashboard_on(vec![long.clone()]);
        dash.on_key(KeyCode::Char(key), NONE);
        for (w, h) in [(80, 24), (120, 36)] {
            let buf = painted(&mut dash, w, h);
            let text = boxed(&buf);
            assert!(
                text.contains(&format!("from the room {long_room}?")),
                "{w}x{h}: {text}"
            );
            assert!(text.contains("[y] "), "{w}x{h}: {text}");
            let last = if key == 'K' {
                "is private."
            } else {
                "is unbanned."
            };
            assert!(text.contains(last), "{w}x{h}: {text}");
        }
        for (w, h) in [(1, 1), (2, 3), (10, 4), (20, 6), (40, 10)] {
            painted(&mut dash, w, h);
        }
        dash.on_key(KeyCode::Char('n'), NONE);
        assert_eq!(taken(&sent), []);
    }
}
