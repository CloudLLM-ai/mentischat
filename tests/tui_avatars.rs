//! The room view puts each sender's deterministic avatar badge (a glyph in the
//! avatar colour) before the name, and colours the name the same.

use mentischat::avatar::Avatar;
use mentischat::bus::{OperatorMember, OperatorRoom, OperatorRoomMessage, Role};
use mentischat::tui::{avatar_color, ColorSupport, Dashboard, Info, MainTab};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui::Terminal;

const NAMES: [&str; 7] = [
    "Operator",
    "Vega",
    "claude-Kappa",
    "GPT-5.5",
    "agy_Delta",
    "Rigel",
    "Orion",
];

fn member(agent: &str, role: Role) -> OperatorMember {
    OperatorMember {
        agent: agent.into(),
        role: Some(role),
        fingerprint: None,
        unread: 0,
    }
}

fn message(id: u64, from: &str, text: &str) -> OperatorRoomMessage {
    OperatorRoomMessage {
        id,
        from: from.into(),
        created_at: "2026-12-23T10:00:00Z".into(),
        text: Some(text.into()),
        signed: true,
        verified: true,
        encrypted: false,
    }
}

fn chat(support: ColorSupport) -> Dashboard {
    let mut dash = Dashboard::new(Info {
        version: "9.9.9".into(),
        url: "http://127.0.0.1:9480".into(),
    });
    dash.set_avatar_colors(support);
    let room = OperatorRoom {
        system: None,
        room: "lobby".into(),
        description: None,
        public: true,
        signed: true,
        encrypted: false,
        observed_mls: false,
        members: vec![
            member("Operator", Role::Operator),
            member("Vega", Role::Participant),
        ],
        invited: vec![],
        banned: vec![],
        messages: NAMES.len(),
        newest: 0,
        paused: false,
    };
    let msgs = NAMES
        .iter()
        .enumerate()
        .map(|(i, n)| message(i as u64, n, "hello there"))
        .collect();
    dash.set_main_tab(MainTab::Rooms);
    dash.update_rooms(vec![room], Some(("lobby".into(), msgs)));
    dash
}

fn paint(dash: &mut Dashboard) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(120, 60)).unwrap();
    term.draw(|f| dash.render(f)).unwrap();
    term.backend().buffer().clone()
}

/// Position of the message line for `name`: the cell of its badge glyph.
fn badge_cell(buf: &Buffer, name: &str, glyph: char) -> (u16, u16) {
    let needle = format!("{glyph} {name}: ");
    for y in 0..buf.area.height {
        let row: Vec<&str> = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        let text = row.concat();
        if let Some(byte) = text.find(&needle) {
            return (text[..byte].chars().count() as u16, y);
        }
    }
    panic!("no line `{needle}` in the room view");
}

/// Every message line has its sender's glyph in the exact avatar colour, the
/// name two cells later in the same colour, and the operator gets the crown.
#[test]
fn test_each_message_line_carries_the_avatar_badge_in_truecolor() {
    let buf = paint(&mut chat(ColorSupport::TrueColor));
    for name in NAMES {
        let is_op = name == "Operator";
        let avatar = Avatar::for_member(name, is_op);
        let (x, y) = badge_cell(&buf, name, avatar.glyph());
        let want = avatar_color(&avatar, ColorSupport::TrueColor).unwrap();
        assert!(matches!(want, Color::Rgb(..)));
        assert_eq!(buf[(x, y)].fg, want, "{name} glyph");
        assert_eq!(buf[(x + 2, y)].fg, want, "{name} text");
    }
    assert_eq!(Avatar::for_member("Operator", true).glyph(), '♛');
}

/// A terminal without 24-bit colour gets the nearest 256-colour entry.
#[test]
fn test_ansi256_uses_an_indexed_colour() {
    let buf = paint(&mut chat(ColorSupport::Ansi256));
    let avatar = Avatar::for_name("Vega");
    let (x, y) = badge_cell(&buf, "Vega", avatar.glyph());
    assert!(matches!(buf[(x, y)].fg, Color::Indexed(_)));
}

/// With `NO_COLOR` the glyph is there but carries no colour.
#[test]
fn test_no_color_shows_the_glyph_without_colour() {
    let buf = paint(&mut chat(ColorSupport::None));
    let avatar = Avatar::for_name("Vega");
    let (x, y) = badge_cell(&buf, "Vega", avatar.glyph());
    assert_eq!(buf[(x, y)].fg, Color::Reset);
    assert_eq!(buf[(x + 2, y)].fg, Color::Reset);
}

/// The same name is the same avatar whatever its case.
#[test]
fn test_case_variants_share_one_badge() {
    let mut dash = chat(ColorSupport::TrueColor);
    let room = OperatorRoom {
        system: None,
        room: "lobby".into(),
        description: None,
        public: true,
        signed: true,
        encrypted: false,
        observed_mls: false,
        members: vec![],
        invited: vec![],
        banned: vec![],
        messages: 1,
        newest: 0,
        paused: false,
    };
    dash.update_rooms(
        vec![room],
        Some(("lobby".into(), vec![message(1, "VEGA", "shout")])),
    );
    let buf = paint(&mut dash);
    let (x, y) = badge_cell(&buf, "VEGA", Avatar::for_name("vega").glyph());
    assert_eq!(
        buf[(x, y)].fg,
        avatar_color(&Avatar::for_name("Vega"), ColorSupport::TrueColor).unwrap()
    );
}

/// With `AVATAR_TUI_DUMP=<path>` set, writes the room view as ANSI text for
/// the maintainer to look at (a no-op otherwise).
#[test]
fn test_dump_room_view_when_asked() {
    let Ok(path) = std::env::var("AVATAR_TUI_DUMP") else {
        return;
    };
    let buf = paint(&mut chat(ColorSupport::TrueColor));
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut last = Color::Reset;
        for x in 0..buf.area.width {
            let cell = &buf[(x, y)];
            if cell.fg != last {
                last = cell.fg;
                out.push_str(&match last {
                    Color::Rgb(r, g, b) => format!("\x1b[38;2;{r};{g};{b}m"),
                    _ => "\x1b[0m".into(),
                });
            }
            out.push_str(cell.symbol());
        }
        out.push_str("\x1b[0m\n");
    }
    std::fs::write(path, out).unwrap();
}
