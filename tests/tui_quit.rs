//! The quit question: what asks it, what answers it, and that nothing behind
//! it takes input while it is open.

use std::io::Write;

use mentischat::bus::{AgentOverview, Overview};
use mentischat::tui::{Dashboard, Focus, Info, LogBuffer, MainTab};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::Terminal;

const NONE: KeyModifiers = KeyModifiers::NONE;
const QUESTION: &str = "Stop mentischat?";

fn dashboard() -> Dashboard {
    let mut dash = Dashboard::new(Info {
        version: "9.9.9".into(),
        url: "http://127.0.0.1:9480".into(),
    });
    let mut logs = LogBuffer::new();
    for i in 0..100 {
        writeln!(logs, " INFO line {i}").unwrap();
    }
    let vega = AgentOverview {
        name: "Vega".into(),
        ..AgentOverview::default()
    };
    dash.update(
        logs.lines(),
        Overview {
            agents_total: 1,
            agents: vec![vega],
            messages_sent: 0,
            you: None,
        },
    );
    dash
}

fn rows(dash: &mut Dashboard, w: u16, h: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| dash.render(f)).unwrap();
    let buf = term.backend().buffer();
    (0..h)
        .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

fn screen(dash: &mut Dashboard, w: u16, h: u16) -> String {
    rows(dash, w, h).join("\n")
}

fn asked(dash: &mut Dashboard) -> bool {
    screen(dash, 120, 30).contains(QUESTION)
}

/// Column and row of the first `needle`; every cell here is one column wide.
fn find(dash: &mut Dashboard, needle: &str) -> (u16, u16) {
    for (y, row) in rows(dash, 120, 30).iter().enumerate() {
        if let Some(byte) = row.find(needle) {
            return (row[..byte].chars().count() as u16, y as u16);
        }
    }
    panic!("missing {needle:?}");
}

#[test]
fn q_and_the_last_esc_ask_and_y_stops() {
    for ask in [KeyCode::Char('q'), KeyCode::Esc] {
        for yes in [KeyCode::Char('y'), KeyCode::Char('Y')] {
            let mut dash = dashboard();
            assert!(!asked(&mut dash));
            assert!(!dash.on_key(ask, NONE));
            assert!(asked(&mut dash));
            assert!(dash.on_key(yes, NONE));
        }
    }
}

#[test]
fn n_enter_and_esc_go_back() {
    for no in [
        KeyCode::Char('n'),
        KeyCode::Char('N'),
        KeyCode::Enter,
        KeyCode::Esc,
    ] {
        let mut dash = dashboard();
        dash.on_key(KeyCode::Char('q'), NONE);
        assert!(!dash.on_key(no, NONE), "{no:?}");
        assert!(!asked(&mut dash), "{no:?}");
        assert!(!dash.on_key(KeyCode::Char('q'), NONE));
        assert!(asked(&mut dash), "asks again after {no:?}");
    }
}

#[test]
fn other_keys_do_nothing_while_it_is_open() {
    let mut dash = dashboard();
    dash.on_key(KeyCode::Char('q'), NONE);
    for key in [
        KeyCode::Char('q'),
        KeyCode::Char('x'),
        KeyCode::Char('?'),
        KeyCode::Char('e'),
        KeyCode::Char('2'),
        KeyCode::Char('R'),
        KeyCode::Tab,
        KeyCode::Down,
    ] {
        assert!(!dash.on_key(key, NONE), "{key:?}");
        assert!(asked(&mut dash), "{key:?}");
    }
    dash.on_key(KeyCode::Esc, NONE);
    assert_eq!(dash.focus(), Focus::Logs);
    assert_eq!(dash.main_tab(), MainTab::Logs);
    let after = screen(&mut dash, 120, 30);
    assert!(!after.contains("scrolled") && !after.contains("Operator shortcuts"));
}

#[test]
fn ctrl_c_stops_at_once_with_the_question_open_or_not() {
    assert!(dashboard().on_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    let mut dash = dashboard();
    dash.on_key(KeyCode::Char('q'), NONE);
    assert!(dash.on_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
}

#[test]
fn esc_closes_what_is_open_before_it_asks() {
    let mut dash = dashboard();
    dash.on_key(KeyCode::Char('e'), NONE);
    assert!(!dash.on_key(KeyCode::Esc, NONE));
    assert!(!asked(&mut dash));
    assert!(!dash.on_key(KeyCode::Esc, NONE));
    assert!(asked(&mut dash));
}

#[test]
fn clicks_and_the_wheel_do_not_reach_the_view_behind() {
    let mut dash = dashboard();
    let tab = find(&mut dash, "Rooms");
    let line = find(&mut dash, "INFO line 99");
    dash.on_key(KeyCode::Char('q'), NONE);
    for (column, row) in [tab, line] {
        dash.on_mouse(MouseEventKind::Down(MouseButton::Left), column, row);
    }
    dash.on_mouse(MouseEventKind::ScrollUp, line.0, line.1);
    dash.on_mouse(MouseEventKind::ScrollDown, line.0, line.1);
    dash.on_key(KeyCode::Char('n'), NONE);
    assert_eq!(dash.main_tab(), MainTab::Logs);
    let after = screen(&mut dash, 120, 30);
    assert!(!after.contains("scrolled") && !after.contains("[Copy]"));
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), tab.0, tab.1);
    assert_eq!(
        dash.main_tab(),
        MainTab::Rooms,
        "the click works once closed"
    );
}

#[test]
fn the_box_is_drawn_whole_from_wide_to_narrow() {
    let mut dash = dashboard();
    dash.on_key(KeyCode::Char('q'), NONE);
    for (w, h) in [(120, 30), (80, 24), (30, 12)] {
        let seen = screen(&mut dash, w, h);
        for part in [
            " Quit ",
            QUESTION,
            "The daemon",
            "disconnected.",
            "[y/N]",
            "╔",
            "╝",
        ] {
            assert!(seen.contains(part), "{part:?} at {w}x{h}\n{seen}");
        }
    }
    for (w, h) in [(1, 1), (6, 3), (20, 4), (47, 6)] {
        screen(&mut dash, w, h);
    }
}
