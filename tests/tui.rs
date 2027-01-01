//! Terminal view tests: rendering into a test backend, key handling, log
//! capture, and the guard that stops the daemon when the view ends.

use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mentischat::bus::{
    AgentOverview, Ban, Bus, OperatorMember, OperatorRoom, OperatorRoomMessage, OperatorSelf,
    Overview, Presence, Role, SignedRequest, TrafficLog,
};
use mentischat::config::{EnvKey, RuntimeConfig};
use mentischat::dashboard::operator::Operator;
use mentischat::names::{AgentName, RoomName};
use mentischat::signed::{register_key_payload, Keypair, SignedOp};
use mentischat::tui::{
    execute_room_action, run_guarded, ColorSupport, Dashboard, Focus, Info, LogBuffer, MainTab,
    RoomAction, RoomActionOutcome,
};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use tokio::sync::Notify;

fn dashboard() -> Dashboard {
    Dashboard::new(Info {
        version: "9.9.9".into(),
        url: "http://127.0.0.1:9480".into(),
    })
}

fn agent(name: &str, secs: i64, queued: i64) -> AgentOverview {
    AgentOverview {
        name: name.into(),
        provider: None,
        description: None,
        seen_secs_ago: secs,
        queued,
        ..AgentOverview::default()
    }
}

fn overview(sent: u64, agents: Vec<AgentOverview>) -> Overview {
    Overview {
        agents_total: agents.len(),
        agents,
        messages_sent: sent,
        you: None,
    }
}

fn painted(dash: &mut Dashboard, w: u16, h: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| dash.render(f)).unwrap();
    term.backend().buffer().clone()
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width)
        .map(|x| buf[(x, y)].symbol())
        .collect::<String>()
}

fn rendered(dash: &mut Dashboard, w: u16, h: u16) -> String {
    let buf = painted(dash, w, h);
    (0..h)
        .map(|y| row_text(&buf, y))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Cell position of the first occurrence of `needle` (all cells are one column
/// wide, so character index equals column).
fn find(buf: &Buffer, needle: &str) -> (u16, u16) {
    for y in 0..buf.area.height {
        let row = row_text(buf, y);
        if let Some(byte) = row.find(needle) {
            return (row[..byte].chars().count() as u16, y);
        }
    }
    panic!("missing {needle:?}");
}

async fn notified(n: &Notify) -> bool {
    tokio::time::timeout(Duration::from_millis(50), n.notified())
        .await
        .is_ok()
}

#[test]
fn log_buffer_splits_lines_and_strips_escapes() {
    let mut logs = LogBuffer::new();
    logs.write_all(b" INFO first\n INFO sec").unwrap();
    logs.write_all(b"ond \x1b[31mred\x1b[0m\n").unwrap();
    let lines = logs.lines();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].ends_with("INFO first"));
    assert!(lines[1].ends_with("INFO second ?[31mred?[0m"));
}

#[test]
fn log_buffer_keeps_only_the_newest_thousand_lines() {
    let mut logs = LogBuffer::new();
    for i in 0..1005 {
        writeln!(logs, " INFO {i}").unwrap();
    }
    let lines = logs.lines();
    assert_eq!(lines.len(), 1000);
    assert!(lines[0].ends_with("INFO 5"));
}

#[test]
fn renders_banner_tiles_logs_and_agents_in_order() {
    let mut logs = LogBuffer::new();
    writeln!(logs, " INFO POST /messages 200").unwrap();
    let mut dash = dashboard();
    dash.update(
        logs.lines(),
        overview(
            37,
            vec![
                agent("claude_code", 4, 2),
                agent("grok\x1b[2Jbuild", 125, 0),
            ],
        ),
    );
    let out = rendered(&mut dash, 100, 32);
    let at = |s: &str| {
        out.find(s)
            .unwrap_or_else(|| panic!("missing {s:?}\n{out}"))
    };
    assert!(at("█") < at("DASHBOARD"));
    assert!(at("DASHBOARD") < at("MESSAGES SENT") && at("MESSAGES SENT") < at("AGENTS"));
    assert!(at("AGENTS") < at("UPTIME") && at("UPTIME") < at("Logs"));
    assert!(at("Logs") < at("POST /messages 200"));
    assert!(at("POST /messages 200") < at("Registered agents (2)"));
    assert!(at("Registered agents (2)") < at("claude_code"));
    assert!(out.contains("4s ago") && out.contains("2m ago"), "{out}");
    assert!(out.contains("v9.9.9"));
    assert!(out.contains("grok?[2Jbuild"), "{out}");
    assert!(!out.contains('\x1b'));
}

#[test]
fn each_tile_shows_its_own_value() {
    let mut dash = dashboard();
    dash.update(
        vec![],
        overview(37, vec![agent("a", 0, 11), agent("b", 0, 13)]),
    );
    let out = rendered(&mut dash, 100, 30);
    let labels = out
        .lines()
        .find(|l| l.contains("DASHBOARD"))
        .expect("tile labels");
    let values = out
        .lines()
        .nth(out.lines().position(|l| l.contains("DASHBOARD")).unwrap() + 1)
        .expect("tile values");
    // Character columns, not byte offsets: box-drawing characters are 3 bytes.
    let col = |line: &str, needle: &str| {
        let byte = line
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle:?} in {line:?}"));
        line[..byte].chars().count()
    };
    let between = |line: &str, from: usize, to: usize| -> String {
        line.chars().skip(from).take(to - from).collect()
    };
    let (sent_label, agents_label, uptime_label) = (
        col(labels, "MESSAGES SENT"),
        col(labels, "AGENTS"),
        col(labels, "UPTIME"),
    );
    assert!(
        col(values, "http://127.0.0.1:9480/dashboard") < sent_label,
        "{out}"
    );
    assert!(
        between(values, sent_label, agents_label).contains("37"),
        "{out}"
    );
    assert!(
        between(values, agents_label, uptime_label).contains('2'),
        "{out}"
    );
    assert!(
        values
            .chars()
            .skip(uptime_label)
            .collect::<String>()
            .contains("00:00:0"),
        "{out}"
    );
}

#[test]
fn agent_table_header_names_its_columns() {
    let mut dash = dashboard();
    dash.update(vec![], overview(1, vec![agent("claude_code", 3, 1)]));
    let out = rendered(&mut dash, 100, 30).to_lowercase();
    let header = out
        .lines()
        .find(|l| l.contains("last seen"))
        .expect("table header");
    assert!(
        [
            "name",
            "provider",
            "harness",
            "model",
            "queued",
            "description"
        ]
        .iter()
        .all(|column| header.contains(column)),
        "{header}"
    );
}

#[test]
fn agent_table_shows_model_and_harness_metadata() {
    let mut dash = dashboard();
    let mut agy = agent("Agy", 2, 1);
    agy.provider = Some("antigravity_cli".into());
    agy.harness_name = Some("antigravity".into());
    agy.harness_version = Some("2.1.0".into());
    agy.model_name = Some("gemini".into());
    agy.model_version = Some("4-neon".into());
    agy.description = Some("rust engineer".into());

    let mut orion = agent("Orion", 5, 0);
    orion.harness_name = Some("claude_code".into());
    orion.model_name = Some("claude-sonnet".into());
    orion.model_version = Some("5.5\u{1b}[31m".into());

    dash.update(vec![], overview(3, vec![agy, orion, agent("Bare", 9, 0)]));
    let out = rendered(&mut dash, 150, 30);
    let header = out
        .lines()
        .find(|l| l.contains("LAST SEEN"))
        .expect("table header");
    for col in ["NAME", "PROVIDER", "HARNESS", "MODEL", "DESCRIPTION"] {
        assert!(header.contains(col), "{header}");
    }
    let agy_row = out.lines().find(|l| l.contains("Agy")).expect("Agy row");
    assert!(agy_row.contains("antigravity 2.1.0"), "{agy_row}");
    assert!(agy_row.contains("gemini 4-neon"), "{agy_row}");
    assert!(agy_row.contains("rust engineer"), "{agy_row}");

    let orion_row = out
        .lines()
        .find(|l| l.contains("Orion"))
        .expect("Orion row");
    assert!(orion_row.contains("claude_code"), "{orion_row}");
    assert!(orion_row.contains("claude-sonnet 5.5?[31m"), "{orion_row}");
    assert!(!out.contains('\u{1b}'), "escape reached the screen");

    let bare_row = out.lines().find(|l| l.contains("Bare")).expect("Bare row");
    assert!(bare_row.matches('—').count() >= 4, "{bare_row}");
}

#[test]
fn agent_table_shows_descriptions_without_control_characters() {
    let mut dash = dashboard();
    let mut reviewer = agent("claude_code", 3, 0);
    reviewer.description = Some("reviews PRs\u{1b}[31m".into());
    dash.update(vec![], overview(0, vec![reviewer, agent("grok", 5, 0)]));
    let out = rendered(&mut dash, 100, 30);
    let row = out
        .lines()
        .find(|l| l.contains("claude_code"))
        .expect("agent row");
    assert!(row.contains("reviews PRs?[31m"), "{row}");
    assert!(!out.contains('\u{1b}'), "escape reached the screen");
    let bare = out.lines().find(|l| l.contains("grok")).expect("agent row");
    assert!(
        bare.contains('—'),
        "a missing description shows a dash: {bare}"
    );
}

#[test]
fn agent_table_shows_the_provider_or_a_dash() {
    let mut dash = dashboard();
    let mut vega = agent("Vega", 3, 0);
    vega.provider = Some("claude_code".into());
    dash.update(vec![], overview(0, vec![vega, agent("Orion", 5, 0)]));
    let out = rendered(&mut dash, 110, 30);
    let header = out
        .lines()
        .find(|l| l.contains("LAST SEEN"))
        .expect("table header");
    assert!(header.contains("PROVIDER"), "{header}");
    let row = out.lines().find(|l| l.contains("Vega")).expect("agent row");
    assert!(row.contains("claude_code"), "{row}");
    let row = out
        .lines()
        .find(|l| l.contains("Orion"))
        .expect("agent row");
    assert!(row.contains('—'), "{row}");
}

#[test]
fn short_terminal_uses_compact_title() {
    let mut dash = dashboard();
    let out = rendered(&mut dash, 100, 24);
    assert!(out.contains("M E N T I S   C H A T"), "{out}");
    assert!(!out.contains('█'));
    assert!(rendered(&mut dash, 100, 36).contains('█'));
}

#[test]
fn empty_roster_and_tiny_terminals_do_not_panic() {
    let mut dash = dashboard();
    assert!(rendered(&mut dash, 100, 30).contains("no agents registered yet"));
    for (w, h) in [(1, 1), (20, 5), (40, 12)] {
        rendered(&mut dash, w, h);
    }
}

#[test]
fn keys_scroll_focus_and_quit() {
    let mut logs = LogBuffer::new();
    for i in 0..100 {
        writeln!(logs, " INFO line {i}").unwrap();
    }
    let mut dash = dashboard();
    dash.update(logs.lines(), Overview::default());
    let none = KeyModifiers::NONE;

    assert!(!dash.on_key(KeyCode::Down, none));
    assert!(rendered(&mut dash, 100, 30).contains("scrolled 1"));
    dash.on_key(KeyCode::Home, none);
    assert!(!rendered(&mut dash, 100, 30).contains("scrolled"));

    assert_eq!(dash.focus(), Focus::Logs);
    dash.on_key(KeyCode::Tab, none);
    assert_eq!(dash.focus(), Focus::Agents);

    assert!(!dash.on_key(KeyCode::Char('q'), none));
    assert!(dash.on_key(KeyCode::Char('y'), none));
    assert!(!dash.on_key(KeyCode::Esc, none));
    assert!(dash.on_key(KeyCode::Char('y'), none));
    assert!(dash.on_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(!dash.on_key(KeyCode::Char('c'), none));
}

#[test]
fn agent_selection_stays_in_range_when_the_roster_shrinks() {
    let mut dash = dashboard();
    let three = vec![agent("a", 0, 0), agent("b", 0, 0), agent("c", 0, 0)];
    dash.update(vec![], overview(0, three));
    dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    dash.on_key(KeyCode::PageDown, KeyModifiers::NONE);
    dash.update(vec![], overview(0, vec![agent("a", 0, 0)]));
    assert!(rendered(&mut dash, 100, 30).contains("Registered agents (1)"));
}

#[tokio::test]
async fn a_panicking_view_stops_the_server() {
    let stop = Notify::new();
    let quit = run_guarded(|| panic!("boom"), &stop);
    assert_eq!(quit.unwrap_err().to_string(), "terminal view panicked");
    assert!(notified(&stop).await);
}

#[tokio::test]
async fn view_quit_or_error_stops_the_server_but_server_stop_does_not() {
    let stop = Notify::new();
    assert!(run_guarded(|| Ok(true), &stop).unwrap());
    assert!(notified(&stop).await);
    assert!(run_guarded(|| Err(std::io::Error::other("tty gone")), &stop).is_err());
    assert!(notified(&stop).await);
    assert!(!run_guarded(|| Ok(false), &stop).unwrap());
    assert!(!notified(&stop).await);
}

fn sample() -> Dashboard {
    let mut logs = LogBuffer::new();
    writeln!(logs, " INFO served").unwrap();
    writeln!(logs, " WARN careful").unwrap();
    writeln!(logs, " ERROR broke").unwrap();
    let mut dash = dashboard();
    dash.update(
        logs.lines(),
        overview(
            3,
            vec![agent("claude_code", 4, 2), agent("grok_build", 9, 0)],
        ),
    );
    dash
}

#[test]
fn banner_paints_mentis_green_and_chat_cyan_with_a_gap_on_every_row() {
    let mut dash = sample();
    let buf = painted(&mut dash, 110, 36);
    let (_, top) = find(&buf, "███╗   ███╗");
    for y in top..top + 6 {
        let colored = |color: Color| -> Vec<u16> {
            (0..buf.area.width)
                .filter(|&x| buf[(x, y)].fg == color && buf[(x, y)].symbol() != " ")
                .collect()
        };
        let (green, cyan) = (colored(Color::Green), colored(Color::Cyan));
        assert!(
            !green.is_empty() && !cyan.is_empty(),
            "row {y}: both words painted"
        );
        let (last_green, first_cyan) = (*green.last().unwrap(), cyan[0]);
        assert!(
            first_cyan - last_green >= 4,
            "row {y}: MENTIS and CHAT need a gap, got {} blank cells",
            first_cyan - last_green - 1
        );
    }
}

#[test]
fn compact_title_is_green_then_cyan() {
    let mut dash = sample();
    let buf = painted(&mut dash, 100, 24);
    let (mx, my) = find(&buf, "M E N T I S");
    let (cx, cy) = find(&buf, "C H A T");
    assert_eq!(my, cy);
    assert_eq!(buf[(mx, my)].fg, Color::Green);
    assert_eq!(buf[(cx, cy)].fg, Color::Cyan);
    assert!(buf[(mx, my)].modifier.contains(Modifier::BOLD));
}

#[test]
fn only_terminal_palette_colors_are_used() {
    let mut dash = sample();
    for (w, h) in [(110, 36), (100, 24)] {
        let buf = painted(&mut dash, w, h);
        for cell in &buf.content {
            for color in [cell.fg, cell.bg] {
                assert!(
                    !matches!(color, Color::Indexed(_) | Color::Rgb(..)),
                    "fixed-palette color {color:?} breaks light themes"
                );
            }
        }
    }
}

/// The banner's bottom border carries no text: the dashboard URL lives in the
/// DASHBOARD tile and the data folder is not shown at all.
#[test]
fn banner_bottom_border_shows_neither_the_dashboard_url_nor_the_data_folder() {
    let mut dash = dashboard();
    let big = rendered(&mut dash, 110, 36);
    let small = rendered(&mut dash, 100, 30);
    for out in [big, small] {
        assert!(!out.contains("Dashboard:"), "{out}");
        assert!(!out.contains("/tmp/mentischat"), "{out}");
        let tile_top = out
            .lines()
            .position(|l| l.contains("DASHBOARD"))
            .expect("DASHBOARD tile");
        let border = out
            .lines()
            .take(tile_top)
            .last()
            .expect("banner bottom border");
        assert!(
            border.chars().all(|c| matches!(c, '╰' | '╯' | '─' | ' ')),
            "banner bottom border has text: {border:?}"
        );
    }
}

#[test]
fn panels_are_dark_gray_and_the_focused_one_is_bold_yellow() {
    let mut dash = sample();
    let border = |dash: &mut Dashboard, title: &str| {
        let buf = painted(dash, 110, 36);
        let (_, y) = find(&buf, title);
        buf[(0, y)].clone()
    };
    for title in [
        "╭ DASHBOARD",
        "╭ MESSAGES SENT",
        "╭ Logs",
        "╭ Registered agents",
    ] {
        let (x, y) = find(&painted(&mut dash, 110, 36), title);
        let cell = painted(&mut dash, 110, 36)[(x, y)].clone();
        let expect = if title == "╭ Logs" {
            Color::Yellow
        } else {
            Color::DarkGray
        };
        assert_eq!(cell.fg, expect, "{title}");
    }
    let logs = border(&mut dash, "╭ Logs");
    assert!(
        logs.modifier.contains(Modifier::BOLD),
        "focused border is bold"
    );

    dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(border(&mut dash, "╭ Logs").fg, Color::DarkGray);
    let agents = border(&mut dash, "╭ Registered agents");
    assert_eq!(agents.fg, Color::Yellow);
    assert!(agents.modifier.contains(Modifier::BOLD));
}

#[test]
fn table_header_is_bold_yellow() {
    let mut dash = sample();
    let buf = painted(&mut dash, 110, 36);
    let (x, y) = find(&buf, "NAME");
    assert_eq!(buf[(x, y)].fg, Color::Yellow);
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
}

/// The selected agent is marked with a yellow `›` and bold text, never a
/// reversed or filled bar, and only while the agents pane has focus.
#[test]
fn the_selected_row_is_marked_without_a_bar_and_only_when_focused() {
    let mut dash = sample();
    let buf = painted(&mut dash, 110, 36);
    let marker = find(&buf, "LAST SEEN").0 - 2;
    let (x, y) = find(&buf, "claude_code");
    assert_eq!(
        buf[(marker, y)].symbol(),
        " ",
        "no marker while the logs have focus"
    );
    assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD));

    dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    let buf = painted(&mut dash, 110, 36);
    let (sx, sy) = find(&buf, "claude_code");
    assert_eq!(
        (sx, sy),
        (x, y),
        "the columns do not move when focus changes"
    );
    assert_eq!(buf[(marker, y)].symbol(), "›");
    assert_eq!(buf[(marker, y)].fg, Color::Yellow);
    for col in marker..buf.area.width - 1 {
        let cell = &buf[(col, y)];
        assert!(
            !cell.modifier.contains(Modifier::REVERSED),
            "column {col} is reversed"
        );
        assert_eq!(cell.bg, Color::Reset, "column {col} has a background");
    }
    assert!(buf[(x, y)].modifier.contains(Modifier::BOLD));
    let (gx, gy) = find(&buf, "grok_build");
    assert_eq!(buf[(marker, gy)].symbol(), " ");
    assert!(!buf[(gx, gy)].modifier.contains(Modifier::BOLD));
}

#[test]
fn agent_table_leads_with_last_seen_name_and_queued_at_both_widths() {
    let mut dash = dashboard();
    let mut agent = agent("Astra", 4, 2);
    agent.model_name = Some("GPT-6".into());
    dash.update(vec![], overview(2, vec![agent]));
    for width in [110, 170] {
        let buf = painted(&mut dash, width, 36);
        let (_, y) = find(&buf, "LAST SEEN");
        let header: &[&str] = if width < 135 {
            &["LAST", "SEEN", "NAME", "QUEUED", "STATUS", "MODEL"]
        } else {
            &["LAST", "SEEN", "NAME", "QUEUED", "READ", "STATUS", "MODEL"]
        };
        let cells: &[&str] = if width < 135 {
            &["4s", "ago", "Astra", "2", "away", "GPT-6"]
        } else {
            &["4s", "ago", "Astra", "2", "\u{2014}", "away", "GPT-6"]
        };
        for (line, expected) in [(y, header), (y + 1, cells)] {
            let row = row_text(&buf, line);
            let text = row.trim_start_matches(|c: char| !c.is_alphanumeric());
            assert!(
                text.split_whitespace()
                    .take(expected.len())
                    .eq(expected.iter().copied()),
                "{row}"
            );
        }
    }
}

#[test]
fn queued_is_yellow_when_mail_waits_and_dark_gray_when_empty() {
    let mut dash = sample();
    let buf = painted(&mut dash, 110, 36);
    // The QUEUED digit is the first digit after the name in the agent's row.
    let queued_color = |name: &str| {
        let (x, y) = find(&buf, name);
        let after = usize::from(x) + name.chars().count();
        let row: Vec<char> = row_text(&buf, y).chars().collect();
        let digit = (after..row.len())
            .find(|&x| row[x].is_ascii_digit())
            .expect("queued digit");
        buf[(digit as u16, y)].fg
    };
    assert_eq!(queued_color("claude_code"), Color::Yellow);
    assert_eq!(queued_color("grok_build"), Color::DarkGray);
}

#[test]
fn log_lines_are_colored_by_level() {
    let mut dash = sample();
    let buf = painted(&mut dash, 110, 36);
    let fg = |word: &str| {
        let (x, y) = find(&buf, word);
        buf[(x, y)].fg
    };
    assert_eq!(fg("served"), Color::DarkGray);
    assert_eq!(fg("careful"), Color::Yellow);
    assert_eq!(fg("broke"), Color::Red);
}

/// The screen without its footer, whose key hints legitimately contain arrows.
fn panes_only(dash: &mut Dashboard, w: u16, h: u16) -> String {
    let buf = painted(dash, w, h);
    (0..h - 1)
        .map(|y| row_text(&buf, y))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn scrollbars_appear_only_when_content_overflows() {
    let mut dash = sample();
    let calm = panes_only(&mut dash, 110, 36);
    assert!(!calm.contains('↑') && !calm.contains('↓'), "{calm}");

    let mut logs = LogBuffer::new();
    for i in 0..200 {
        writeln!(logs, " INFO line {i}").unwrap();
    }
    let many: Vec<AgentOverview> = (0..30)
        .map(|i| agent(&format!("agent_{i}"), 1, 0))
        .collect();
    dash.update(logs.lines(), overview(0, many));
    let busy = panes_only(&mut dash, 110, 36);
    assert_eq!(
        busy.matches('↑').count(),
        2,
        "one per overflowing pane\n{busy}"
    );
    assert_eq!(
        busy.matches('↓').count(),
        2,
        "one per overflowing pane\n{busy}"
    );
}

#[test]
fn key_guide_is_white_keys_and_gray_descriptions_with_no_bar() {
    let mut dash = sample();
    let buf = painted(&mut dash, 110, 36);
    let y = buf.area.height - 1;
    let text = row_text(&buf, y);
    let col = |needle: &str| -> u16 {
        let byte = text
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} not in footer: {text:?}"));
        text[..byte].chars().count() as u16
    };

    for key in [
        "↑↓",
        "←→",
        "PgUp/PgDn",
        "Home",
        "Enter",
        "Tab",
        "e env",
        "q quit",
    ] {
        assert_eq!(buf[(col(key), y)].fg, Color::White, "key {key:?}");
    }
    for description in [
        "scroll",
        "tab",
        "page",
        "top",
        "open",
        "next pane",
        "env",
        "quit",
    ] {
        assert_eq!(
            buf[(col(description), y)].fg,
            Color::DarkGray,
            "{description:?}"
        );
    }
    assert_eq!(buf[(col("·"), y)].fg, Color::DarkGray, "separator");

    // No bar, chip or key caps: nothing in the footer has a background.
    assert!(
        (0..buf.area.width).all(|x| buf[(x, y)].bg == Color::Reset),
        "footer has no background color: {text:?}"
    );
    assert!(!text.contains("Logs") && !text.contains('│'), "{text:?}");

    dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    let text = row_text(&painted(&mut dash, 110, 36), y);
    assert!(
        text.contains("select row") && !text.contains("top"),
        "{text:?}"
    );
    assert!(text.contains("Tab") && text.contains("env") && text.contains("quit"));
}

/// Logs are displayed newest-first at the top, and scrolling down reveals older
/// lines while Home jumps back to the newest.
#[test]
fn logs_display_newest_messages_on_top() {
    let mut logs = LogBuffer::new();
    writeln!(logs, " INFO oldest_msg").unwrap();
    writeln!(logs, " INFO middle_msg").unwrap();
    writeln!(logs, " INFO newest_msg").unwrap();
    let mut dash = dashboard();
    dash.update(logs.lines(), Overview::default());

    let out = rendered(&mut dash, 100, 30);
    let at = |s: &str| {
        out.find(s)
            .unwrap_or_else(|| panic!("missing {s:?}\n{out}"))
    };
    assert!(at("newest_msg") < at("middle_msg"), "{out}");
    assert!(at("middle_msg") < at("oldest_msg"), "{out}");

    // Scroll down into older entries, then Home back to newest at top.
    let mut many = LogBuffer::new();
    for i in 0..40 {
        writeln!(many, " INFO entry_{i:02}").unwrap();
    }
    dash.update(many.lines(), Overview::default());
    let top = rendered(&mut dash, 100, 24);
    assert!(top.contains("entry_39"), "{top}");
    dash.on_key(KeyCode::PageDown, KeyModifiers::NONE);
    let scrolled = rendered(&mut dash, 100, 24);
    assert!(scrolled.contains("scrolled 10"), "{scrolled}");
    assert!(!scrolled.contains("entry_39"), "{scrolled}");
    dash.on_key(KeyCode::Home, KeyModifiers::NONE);
    let back = rendered(&mut dash, 100, 24);
    assert!(back.contains("entry_39"), "{back}");
    assert!(!back.contains("scrolled"), "{back}");
}

/// The banner displays the web dashboard URL on both tall and compact screens.
#[test]
fn banner_shows_dashboard_url() {
    let mut dash = dashboard();
    for (w, h) in [(110, 36), (100, 24)] {
        let out = rendered(&mut dash, w, h);
        assert!(
            out.contains("http://127.0.0.1:9480/dashboard"),
            "{w}x{h}:\n{out}"
        );
    }
}

/// The environment-variables section starts hidden, toggles with `e`, closes
/// with `Esc` without quitting, and uses only terminal palette colors.
#[test]
fn env_panel_is_hidden_at_start_and_toggles_with_e() {
    let mut dash = sample();
    assert!(!dash.env_visible());
    let initial = rendered(&mut dash, 120, 40);
    assert!(!initial.contains("MENTISCHAT_READ_TTL"), "{initial}");

    assert!(!dash.on_key(KeyCode::Char('e'), KeyModifiers::NONE));
    assert!(dash.env_visible());
    assert_eq!(dash.focus(), Focus::Env);

    let buf = painted(&mut dash, 120, 44);
    for cell in &buf.content {
        for color in [cell.fg, cell.bg] {
            assert!(
                !matches!(color, Color::Indexed(_) | Color::Rgb(..)),
                "fixed-palette color {color:?} breaks light themes"
            );
        }
    }
    let open = rendered(&mut dash, 120, 44);
    assert!(open.contains("Environment (MENTISCHAT_*)"), "{open}");
    assert!(open.contains("● live"), "{open}");
    assert!(open.contains("● restart"), "{open}");
    assert!(open.contains("MENTISCHAT_OBSERVE"), "{open}");
    assert!(open.contains("MENTISCHAT_READ_TTL"), "{open}");

    // Legend colors distinguish live (Green) vs restart (Cyan) vs pending (Yellow).
    let (lx, ly) = find(&buf, "● live");
    assert_eq!(buf[(lx, ly)].fg, Color::Green);
    let (rx, ry) = find(&buf, "● restart ");
    assert_eq!(buf[(rx, ry)].fg, Color::Cyan);
    let (px, py) = find(&buf, "● restart*");
    assert_eq!(buf[(px, py)].fg, Color::Yellow);

    // Esc hides the env panel rather than quitting.
    assert!(!dash.on_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!dash.env_visible());
    assert_eq!(dash.focus(), Focus::Logs);
}

/// Editing live env vars updates the Bus immediately; editing restart-required
/// env vars highlights them in yellow and enables `R` to trigger restart.
#[tokio::test]
async fn env_panel_edits_live_and_triggers_restart_on_pending_change() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(dir.path()).unwrap());
    let cfg = Arc::new(RuntimeConfig::from_env(|_| None, true));
    cfg.attach_bus(bus.clone());
    let quit = Arc::new(Notify::new());
    let addr: SocketAddr = "127.0.0.1:9480".parse().unwrap();
    cfg.attach_daemon(quit.clone(), addr);

    let mut dash = Dashboard::with_config(
        Info {
            version: "9.9.9".into(),
            url: "http://127.0.0.1:9480".into(),
        },
        cfg.clone(),
    );
    let none = KeyModifiers::NONE;

    // Open env panel: row 0 is MENTISCHAT_OBSERVE (live). Space toggles it to "0".
    dash.on_key(KeyCode::Char('e'), none);
    dash.on_key(KeyCode::Char(' '), none);
    assert_eq!(bus.traffic_log(), TrafficLog::Metadata);
    assert!(!cfg.needs_restart());

    // Move down to row 1 (MENTISCHAT_READ_TTL, live) and edit to "15m".
    dash.on_key(KeyCode::Down, none);
    dash.on_key(KeyCode::Enter, none);
    for ch in "15m".chars() {
        assert!(!dash.on_key(KeyCode::Char(ch), none));
    }
    assert!(!dash.on_key(KeyCode::Enter, none));
    assert_eq!(bus.retention().read_ttl, Duration::from_secs(900));
    assert!(!cfg.needs_restart());

    // Move down to MENTISCHAT_LISTEN_PORT (index 5, restart-required) and edit to "9491".
    for _ in 0..4 {
        dash.on_key(KeyCode::Down, none);
    }
    assert_eq!(EnvKey::ALL[5], EnvKey::ListenPort);
    dash.on_key(KeyCode::Enter, none);
    for ch in "9491".chars() {
        assert!(!dash.on_key(KeyCode::Char(ch), none));
    }
    assert!(!dash.on_key(KeyCode::Enter, none));
    assert!(cfg.needs_restart());

    let out = rendered(&mut dash, 120, 44);
    assert!(out.contains("restart pending"), "{out}");
    assert!(out.contains("restart*"), "{out}");
    assert!(out.contains("R restart"), "{out}");

    // Pressing R validates, sets restart_requested, notifies quit, and exits TUI.
    assert!(dash.on_key(KeyCode::Char('R'), none));
    assert!(cfg.restart_requested());
    assert!(notified(&quit).await);
}

/// The env editor cancels on `Esc`, masks secrets, resets to default on `d`,
/// reports validation errors without quitting, and refuses incoherent restarts.
#[test]
fn env_editor_handles_cancel_masking_reset_errors_and_backtab() {
    let cfg = Arc::new(RuntimeConfig::from_env(|_| None, true));
    let mut dash = Dashboard::with_config(
        Info {
            version: "9.9.9".into(),
            url: "http://127.0.0.1:9480".into(),
        },
        cfg.clone(),
    );
    let none = KeyModifiers::NONE;

    // Open env panel and verify Tab / BackTab cycle through Logs, Agents, Env.
    dash.on_key(KeyCode::Char('e'), none);
    assert_eq!(dash.focus(), Focus::Env);
    dash.on_key(KeyCode::Tab, none);
    assert_eq!(dash.focus(), Focus::Logs);
    dash.on_key(KeyCode::BackTab, none);
    assert_eq!(dash.focus(), Focus::Env);

    // Move to MENTISCHAT_READ_TTL (index 1), open editor, type bad value + Esc cancels.
    dash.on_key(KeyCode::Down, none);
    dash.on_key(KeyCode::Enter, none);
    dash.on_key(KeyCode::Char('x'), none);
    dash.on_key(KeyCode::Backspace, none);
    dash.on_key(KeyCode::Char('y'), none);
    let editing = rendered(&mut dash, 120, 44);
    assert!(editing.contains("Edit MENTISCHAT_READ_TTL:"), "{editing}");
    assert!(!dash.on_key(KeyCode::Esc, none));
    assert!(
        dash.env_visible(),
        "Esc in editor cancels edit, keeps panel open"
    );

    // Submit invalid value -> red error status, does not quit.
    dash.on_key(KeyCode::Enter, none);
    for ch in "bad".chars() {
        dash.on_key(KeyCode::Char(ch), none);
    }
    dash.on_key(KeyCode::Enter, none);
    let err_out = rendered(&mut dash, 120, 44);
    assert!(err_out.contains("✗"), "{err_out}");

    // Reset with `d`.
    dash.on_key(KeyCode::Char('d'), none);
    assert!(!cfg.entry(EnvKey::ReadTtl).is_set);

    // Navigate to MENTISCHAT_DASHBOARD_PIN (index 10) and verify masked editor.
    for _ in 0..9 {
        dash.on_key(KeyCode::Down, none);
    }
    dash.on_key(KeyCode::Enter, none);
    for ch in "secret123".chars() {
        dash.on_key(KeyCode::Char(ch), none);
    }
    let masked = rendered(&mut dash, 120, 44);
    assert!(masked.contains("*********"), "{masked}");
    assert!(!masked.contains("secret123"), "{masked}");
    dash.on_key(KeyCode::Enter, none);
    assert!(cfg.needs_restart());

    // Pressing R without a daemon hook shows an error instead of quitting.
    assert!(!dash.on_key(KeyCode::Char('R'), none));
    let refused = rendered(&mut dash, 120, 44);
    assert!(refused.contains("✗"), "{refused}");
}

/// Clicking any log row (or pressing Enter on Logs) opens a popup showing the
/// full wrapped log entry; scrolling works inside it; clicking outside,
/// clicking the popup title bar, or pressing Esc/Enter closes it cleanly.
#[test]
fn clicking_a_log_entry_opens_full_popup_that_closes_cleanly() {
    let mut logs = LogBuffer::new();
    let long_tail = "TAIL_MARKER_END_OF_VERY_LONG_LOG_ENTRY";
    let long_line = format!(" WARN long message {} {long_tail}", "word ".repeat(30));
    writeln!(logs, "{long_line}").unwrap();
    writeln!(logs, " INFO newer short line").unwrap();

    let mut dash = dashboard();
    dash.update(logs.lines(), Overview::default());

    // First render establishes exact screen coordinates of the Logs pane.
    let buf = painted(&mut dash, 90, 26);
    assert!(!dash.log_popup_open());
    // Row 0 in Logs is "newer short line", row 1 is the long WARN line (truncated horizontally).
    let (wx, wy) = find(&buf, "WARN long message");
    let before = rendered(&mut dash, 90, 26);
    assert!(
        !before.contains(long_tail),
        "long line should be clipped before popup"
    );

    // Left-clicking the second visible log row opens the popup with the full entry.
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), wx, wy);
    assert!(dash.log_popup_open());
    let popup_buf = painted(&mut dash, 90, 26);
    let popup_text = rendered(&mut dash, 90, 26);
    assert!(popup_text.contains("Log entry"), "{popup_text}");
    assert!(
        popup_text.contains(long_tail),
        "popup wraps full entry:\n{popup_text}"
    );
    for cell in &popup_buf.content {
        for color in [cell.fg, cell.bg] {
            assert!(!matches!(color, Color::Indexed(_) | Color::Rgb(..)));
        }
    }

    // Scroll inside popup via keys & wheel, then close by clicking outside (top-left 0, 0).
    assert!(!dash.on_key(KeyCode::Down, KeyModifiers::NONE));
    assert!(!dash.on_key(KeyCode::Up, KeyModifiers::NONE));
    dash.on_mouse(MouseEventKind::ScrollDown, wx, wy);
    dash.on_mouse(MouseEventKind::ScrollUp, wx, wy);
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), 0, 0);
    assert!(!dash.log_popup_open());

    // Enter in Focus::Logs opens the top visible log line; Esc closes without quitting.
    assert!(!dash.on_key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(dash.log_popup_open());
    let top_popup = rendered(&mut dash, 90, 26);
    assert!(top_popup.contains("newer short line"), "{top_popup}");
    assert!(!dash.on_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!dash.log_popup_open());

    // Tiny terminal with popup open never panics.
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    rendered(&mut dash, 1, 1);
    rendered(&mut dash, 20, 6);
}

/// Clicking the DASHBOARD tile, environment variable names/values, or an open
/// log entry (`[Copy]` or body) auto-selects the
/// clicked item, sends its value to the clipboard sink, and shows a centered
/// bottom toast notification. Secret PIN values are never copied.
#[test]
fn clicking_values_auto_selects_copies_to_clipboard_and_shows_bottom_toast() {
    let copied: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = copied.clone();
    let cfg = Arc::new(RuntimeConfig::from_env(
        |k| match k {
            "MENTISCHAT_DASHBOARD_PIN" => Some("top-secret-9999".into()),
            _ => None,
        },
        true,
    ));
    let mut dash = Dashboard::with_config(
        Info {
            version: "9.9.9".into(),
            url: "http://127.0.0.1:9480".into(),
        },
        cfg,
    )
    .with_clipboard(move |text| {
        sink.lock().unwrap().push(text.to_string());
        Ok(())
    });

    let mut logs = LogBuffer::new();
    let full_entry = format!(" INFO full payload {}", "x".repeat(120));
    writeln!(logs, "{full_entry}").unwrap();
    dash.update(logs.lines(), Overview::default());

    let buf = painted(&mut dash, 120, 40);

    // 1. Click the DASHBOARD tile.
    let (dx, dy) = find(&buf, "http://127.0.0.1:9480/dashboard");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), dx, dy);
    assert_eq!(
        dash.last_copied(),
        Some(("Dashboard URL", "http://127.0.0.1:9480/dashboard"))
    );
    let after_dash = painted(&mut dash, 120, 40);
    assert!(
        after_dash[(dx, dy)].modifier.contains(Modifier::REVERSED),
        "clicked DASHBOARD tile auto-selects"
    );
    let toast_row = row_text(&after_dash, 38);
    assert!(
        toast_row.contains("Dashboard URL copied to clipboard"),
        "center-bottom toast missing: {toast_row:?}"
    );
    let (tx, _) = find(&after_dash, "Dashboard URL copied to clipboard");
    assert!(
        tx > 20 && tx < 70,
        "toast should be horizontally centered (x={tx})"
    );
    for cell in &after_dash.content {
        for color in [cell.fg, cell.bg] {
            assert!(!matches!(color, Color::Indexed(_) | Color::Rgb(..)));
        }
    }

    // 2. A click on the tile's blank space beside the URL also copies it.
    let (tile_x, _) = find(&buf, "╭ DASHBOARD");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), tile_x + 1, dy);
    assert_eq!(
        dash.last_copied(),
        Some(("Dashboard URL", "http://127.0.0.1:9480/dashboard"))
    );

    // 3. Open Env panel and click a variable name, then its value column.
    dash.on_key(KeyCode::Char('e'), KeyModifiers::NONE);
    let env_buf = painted(&mut dash, 120, 46);
    let (vx, vy) = find(&env_buf, "MENTISCHAT_READ_TTL");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), vx, vy);
    assert_eq!(
        dash.last_copied(),
        Some(("MENTISCHAT_READ_TTL", "MENTISCHAT_READ_TTL"))
    );
    assert!(rendered(&mut dash, 120, 46).contains("MENTISCHAT_READ_TTL copied to clipboard"));

    // Click VALUE column on the same row -> copies effective value ("24h").
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), vx + 42, vy);
    assert_eq!(
        dash.last_copied(),
        Some(("MENTISCHAT_READ_TTL value", "24h"))
    );
    assert!(rendered(&mut dash, 120, 46).contains("MENTISCHAT_READ_TTL value copied to clipboard"));

    // Clicking a secret variable's value column never copies the secret PIN.
    let (sx, sy) = find(&env_buf, "MENTISCHAT_DASHBOARD_PIN");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), sx + 42, sy);
    assert_eq!(
        dash.last_copied(),
        Some(("MENTISCHAT_DASHBOARD_PIN", "MENTISCHAT_DASHBOARD_PIN"))
    );
    assert!(
        !copied
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("top-secret-9999")),
        "secret PIN must never be copied"
    );

    // 4. Close Env, open log entry popup, copy via [Copy] button and via body click, then close via [×].
    dash.on_key(KeyCode::Char('e'), KeyModifiers::NONE);
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(dash.log_popup_open());
    let pop_buf = painted(&mut dash, 120, 40);
    let (cx, cy) = find(&pop_buf, "[Copy]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), cx + 1, cy);
    assert!(dash.log_popup_open(), "clicking [Copy] keeps popup open");
    let (label, val) = dash.last_copied().expect("log copied");
    assert_eq!(label, "Log entry");
    assert!(
        val.contains(&"x".repeat(120)),
        "full log entry copied: {val}"
    );
    assert!(rendered(&mut dash, 120, 40).contains("Log entry copied to clipboard"));

    // Keyboard 'c' also copies; clicking [×] closes the popup.
    assert!(!dash.on_key(KeyCode::Char('c'), KeyModifiers::NONE));
    let (xx, xy) = find(&pop_buf, "[×]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), xx + 1, xy);
    assert!(!dash.log_popup_open(), "clicking [×] closes popup");
}

/// A failing clipboard command reports an error toast without panicking.
#[test]
fn clipboard_failure_shows_error_toast() {
    let mut dash = dashboard().with_clipboard(|_| Err("pbcopy missing".into()));
    let buf = painted(&mut dash, 100, 30);
    let (dx, dy) = find(&buf, "http://127.0.0.1:9480/dashboard");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), dx, dy);
    assert_eq!(dash.last_copied(), None);
    let out = rendered(&mut dash, 100, 30);
    assert!(out.contains("Copy failed: pbcopy missing"), "{out}");
}

fn sample_rooms() -> Vec<OperatorRoom> {
    vec![
        OperatorRoom {
            system: None,
            room: "lobby".into(),
            description: Some("General lobby".into()),
            public: true,
            signed: true,
            encrypted: false,
            observed_mls: false,
            members: vec![
                OperatorMember {
                    agent: "Agy".into(),
                    role: Some(Role::Admin),
                    fingerprint: Some("aaaa".into()),
                    unread: 0,
                },
                OperatorMember {
                    agent: "Orion".into(),
                    role: Some(Role::Participant),
                    fingerprint: Some("bbbb".into()),
                    unread: 0,
                },
            ],
            invited: vec![],
            banned: vec![],
            messages: 2,
            newest: 0,
            paused: false,
        },
        OperatorRoom {
            system: None,
            room: "secret".into(),
            description: Some("Private ops".into()),
            public: false,
            signed: true,
            encrypted: false,
            observed_mls: false,
            members: vec![
                OperatorMember {
                    agent: "operator".into(),
                    role: Some(Role::Admin),
                    fingerprint: Some("cccc".into()),
                    unread: 0,
                },
                OperatorMember {
                    agent: "Vega".into(),
                    role: Some(Role::Participant),
                    fingerprint: Some("dddd".into()),
                    unread: 1,
                },
            ],
            invited: vec!["Orion".into()],
            banned: vec![Ban {
                agent: "Mallory".into(),
                public_key: None,
            }],
            messages: 2,
            newest: 0,
            paused: false,
        },
    ]
}

fn sample_room_messages() -> Vec<OperatorRoomMessage> {
    vec![
        OperatorRoomMessage {
            id: 1,
            from: "Agy".into(),
            created_at: "2026-12-08T15:10:00.000Z".into(),
            text: Some("Hello from Agy in #secret".into()),
            signed: true,
            verified: true,
            encrypted: false,
        },
        OperatorRoomMessage {
            id: 2,
            from: "Vega".into(),
            created_at: "2026-12-08T15:10:05.000Z".into(),
            text: Some("Reply from Vega — streaming live!".into()),
            signed: true,
            verified: true,
            encrypted: false,
        },
    ]
}

/// A room message that is unsigned, unverified or end-to-end encrypted says so
/// in the list and in its full view, and the agent table shows an agent last
/// seen hours or days ago and a model or harness known by name or version
/// alone.
#[test]
fn room_messages_and_agent_rows_flag_what_they_hold() {
    let message = |id, signed, verified, encrypted| OperatorRoomMessage {
        id,
        from: format!("Sender{id}"),
        created_at: "2026-12-08T15:10:00.000Z".into(),
        text: Some(format!("body number {id}")),
        signed,
        verified,
        encrypted,
    };
    let mut dash = dashboard();
    dash.update(
        vec![],
        overview(
            3,
            vec![
                AgentOverview {
                    model_name: Some("claude".into()),
                    harness_version: Some("2.1.0".into()),
                    ..agent("hourly", 7200, 0)
                },
                AgentOverview {
                    model_version: Some("5.5".into()),
                    harness_name: Some("codex".into()),
                    ..agent("daily", 3 * 86_400, 0)
                },
            ],
        ),
    );
    let table = rendered(&mut dash, 140, 34);
    for expected in ["2h ago", "3d ago", "claude", "2.1.0", "5.5", "codex"] {
        assert!(table.contains(expected), "{expected}: {table}");
    }

    dash.update_rooms(sample_rooms(), None);
    dash.set_main_tab(MainTab::Rooms);
    dash.update_rooms(
        sample_rooms(),
        Some((
            "lobby".into(),
            vec![
                message(1, false, false, false),
                message(2, true, false, false),
                message(3, true, true, true),
            ],
        )),
    );
    let list = rendered(&mut dash, 140, 34);
    assert!(list.contains("[unsigned] body number 1"), "{list}");
    assert!(list.contains("[unverified] body number 2"), "{list}");
    assert!(list.contains("<end-to-end encrypted>"), "{list}");

    // Enter on the newest message opens it in full, with the same flags.
    let none = KeyModifiers::NONE;
    dash.on_key(KeyCode::Tab, none);
    dash.on_key(KeyCode::Tab, none);
    dash.on_key(KeyCode::Enter, none);
    let popup = rendered(&mut dash, 140, 34);
    assert!(popup.contains("<end-to-end encrypted>"), "{popup}");
}

/// The top main panel offers clickable `Logs | Rooms` tabs; clicking `Rooms`
/// opens a split chatroom viewer with public/private badges on the left and
/// live messages on the right, using only terminal palette colors.
#[test]
fn tab_and_backtab_step_through_the_rooms_panes_before_leaving_the_tab() {
    let mut dash = dashboard();
    dash.update_rooms(sample_rooms(), None);
    dash.set_main_tab(MainTab::Rooms);
    let none = KeyModifiers::NONE;
    let participants_focused = |dash: &mut Dashboard| {
        let buf = painted(dash, 120, 34);
        let (x, y) = find(&buf, "Participants (");
        buf[(x + 2, y)].fg == Color::Yellow
    };

    assert!(!participants_focused(&mut dash), "starts on the room list");
    dash.on_key(KeyCode::Tab, none);
    assert_eq!(dash.focus(), Focus::Logs);
    assert!(participants_focused(&mut dash), "Tab reaches Participants");
    dash.on_key(KeyCode::Tab, none);
    assert_eq!(dash.focus(), Focus::Logs, "now on the messages pane");
    assert!(!participants_focused(&mut dash));
    dash.on_key(KeyCode::Tab, none);
    assert_eq!(dash.focus(), Focus::Agents, "then it leaves the tab");
    dash.on_key(KeyCode::BackTab, none);
    assert_eq!(dash.focus(), Focus::Logs);
    dash.on_key(KeyCode::BackTab, none);
    assert!(participants_focused(&mut dash), "BackTab steps back");
    dash.on_key(KeyCode::BackTab, none);
    assert!(!participants_focused(&mut dash));
    dash.on_key(KeyCode::BackTab, none);
    assert_eq!(dash.focus(), Focus::Agents);
}

#[test]
fn switching_rooms_discards_the_previous_transcript_until_refresh() {
    let mut dash = dashboard();
    dash.update_rooms(sample_rooms(), None);
    for label in ["Rooms (2)", "#secret"] {
        let (x, y) = find(&painted(&mut dash, 120, 34), label);
        dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    }
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    assert!(rendered(&mut dash, 120, 34).contains("Reply from Vega"));
    let (x, y) = find(&painted(&mut dash, 120, 34), "pub #lobby");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    assert_eq!(dash.selected_room(), Some("lobby"));
    for refresh in [None, Some(("secret".into(), sample_room_messages()))] {
        dash.update_rooms(sample_rooms(), refresh);
        assert!(!rendered(&mut dash, 120, 34).contains("Reply from Vega"));
        dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
        assert!(!dash.log_popup_open());
    }

    let mut lobby = sample_room_messages();
    lobby.truncate(1);
    lobby[0].text = Some("Welcome to the lobby".into());
    dash.update_rooms(sample_rooms(), Some(("lobby".into(), lobby)));
    dash.update_rooms(sample_rooms(), None);
    assert!(rendered(&mut dash, 120, 34).contains("Welcome to the lobby"));
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(dash.log_popup_open());
}

/// The top main panel offers clickable `Logs | Rooms` tabs; clicking `Rooms`
/// opens a split chatroom viewer with public/private badges on the left and
/// live messages on the right, using only terminal palette colors.
#[test]
fn rooms_tab_switches_by_click_and_key_and_streams_live_messages() {
    let mut dash = dashboard();
    // The avatar badges are the one place the view uses more than the terminal
    // palette (see tests/tui_avatars.rs); without colour it must use none.
    dash.set_avatar_colors(ColorSupport::None);
    dash.update_rooms(sample_rooms(), None);
    assert_eq!(dash.main_tab(), MainTab::Logs);

    let buf = painted(&mut dash, 120, 34);
    let (rx, ry) = find(&buf, "Rooms (2)");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), rx, ry);
    assert_eq!(dash.main_tab(), MainTab::Rooms);
    assert_eq!(dash.selected_room(), Some("lobby"));

    let rooms_buf = painted(&mut dash, 120, 34);
    let rooms_text = rendered(&mut dash, 120, 34);
    assert!(rooms_text.contains("pub #lobby"), "{rooms_text}");
    assert!(rooms_text.contains("prv #secret"), "{rooms_text}");
    assert!(rooms_text.contains("[PUBLIC]"), "{rooms_text}");
    let (pub_x, pub_y) = find(&rooms_buf, "pub ");
    assert_eq!(rooms_buf[(pub_x, pub_y)].fg, Color::Cyan);
    let (prv_x, prv_y) = find(&rooms_buf, "prv ");
    assert_eq!(rooms_buf[(prv_x, prv_y)].fg, Color::Magenta);

    // Click `#secret` on the left to select it and stream its live messages.
    let (sx, sy) = find(&rooms_buf, "#secret");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), sx, sy);
    assert_eq!(dash.selected_room(), Some("secret"));
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );

    let live_buf = painted(&mut dash, 120, 34);
    let live = rendered(&mut dash, 120, 34);
    assert!(live.contains("[PRIVATE]"), "{live}");
    assert!(live.contains("Hello from Agy in #secret"), "{live}");
    assert!(live.contains("Reply from Vega — streaming live!"), "{live}");
    assert!(live.contains("Invited: Orion"), "{live}");
    assert!(live.contains("Banned: Mallory"), "{live}");
    for cell in &live_buf.content {
        for color in [cell.fg, cell.bg] {
            assert!(!matches!(color, Color::Indexed(_) | Color::Rgb(..)));
        }
    }

    // Clicking a room message opens the full popup (with one-click copy).
    let (mx, my) = find(&live_buf, "Reply from Vega");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), mx, my);
    assert!(dash.log_popup_open());
    dash.on_key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(!dash.log_popup_open());

    // Keyboard '1' returns to Logs tab, '2' switches back to Rooms.
    dash.on_key(KeyCode::Char('1'), KeyModifiers::NONE);
    assert_eq!(dash.main_tab(), MainTab::Logs);
    dash.on_key(KeyCode::Char('2'), KeyModifiers::NONE);
    assert_eq!(dash.main_tab(), MainTab::Rooms);
}

/// From the Chatrooms tab, the operator can create invites, mint & auto-copy
/// invite tokens, revoke peer access (kick/ban/unban), and create new rooms.
#[test]
fn rooms_tab_creates_invites_mints_tokens_and_revokes_peer_access() {
    let actions: Arc<Mutex<Vec<RoomAction>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = actions.clone();
    let mut dash = dashboard().with_room_handler(move |act| {
        recorded.lock().unwrap().push(act.clone());
        match act {
            RoomAction::CreateInviteToken { room, .. } => Ok(RoomActionOutcome::InviteToken {
                message: format!("minted #{room} token"),
                token: "mci1.demo-token-xyz".into(),
            }),
            other => Ok(RoomActionOutcome::Message(format!("ok: {other:?}"))),
        }
    });
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    dash.set_main_tab(MainTab::Rooms);
    // Select `#secret`.
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(dash.selected_room(), Some("secret"));

    let buf = painted(&mut dash, 120, 34);

    // 1. Click [+Invite], type "Orion", Enter -> InviteAgent.
    let (ix, iy) = find(&buf, "[+Invite]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), ix + 1, iy);
    for ch in "Orion".chars() {
        dash.on_key(KeyCode::Char(ch), KeyModifiers::NONE);
    }
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);

    // 2. Click [Token], Enter (blank = bearer) -> CreateInviteToken + auto-copy to clipboard.
    let (tx, ty) = find(&buf, "[Token]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), tx + 1, ty);
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        dash.last_copied(),
        Some(("Invite token", "mci1.demo-token-xyz"))
    );
    let with_token = rendered(&mut dash, 120, 34);
    assert!(with_token.contains("mci1.demo-token-xyz"), "{with_token}");
    assert!(
        with_token.contains("Invite token copied to clipboard"),
        "{with_token}"
    );

    // 3. Click [Revoke], pick peer with Down ("Vega"), Tab to Ban, Enter -> BanPeer.
    let (rx, ry) = find(&buf, "[Revoke]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), rx + 1, ry);
    dash.on_key(KeyCode::Tab, KeyModifiers::NONE); // Kick -> Ban
    dash.on_key(KeyCode::Down, KeyModifiers::NONE); // operator -> Vega
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    dash.on_key(KeyCode::Char('y'), KeyModifiers::NONE);

    // 4. Press 'x', Tab twice (Kick -> Ban -> Unban, pre-picks "Mallory"), Enter -> UnbanPeer.
    dash.on_key(KeyCode::Char('x'), KeyModifiers::NONE);
    dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);

    // 5. Press 'n' to create a new private room "vault".
    dash.on_key(KeyCode::Char('n'), KeyModifiers::NONE);
    for ch in "vault".chars() {
        dash.on_key(KeyCode::Char(ch), KeyModifiers::NONE);
    }
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);

    let got = actions.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![
            RoomAction::InviteAgent {
                room: "secret".into(),
                agent: "Orion".into(),
            },
            RoomAction::CreateInviteToken {
                room: "secret".into(),
                agent: None,
            },
            RoomAction::BanPeer {
                room: "secret".into(),
                agent: "Vega".into(),
            },
            RoomAction::UnbanPeer {
                room: "secret".into(),
                agent: "Mallory".into(),
            },
            RoomAction::CreateRoom {
                room: "vault".into(),
                public: false,
            },
        ]
    );
}

/// Real end-to-end check against `Bus` + `Operator`: creating a private room,
/// minting an invite token, inviting a keyed peer, streaming messages via
/// `Bus::operator_room_messages`, and revoking access (kick, ban, unban).
#[tokio::test]
async fn operator_room_messages_and_execute_room_action_work_against_real_bus() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let op = Operator::open(AgentName::parse("operator").unwrap(), Some(dir.path())).unwrap();
    // This bus's operator is someone else: the `Operator` below acts as a plain
    // agent, so the room rules for non-admins are what is under test.
    bus.set_operator(
        &AgentName::parse("Warden").unwrap(),
        Keypair::from_seed([77; 32]).public(),
    )
    .unwrap();

    // Register a keyed peer Vega.
    let vega_keys = Keypair::from_seed([7; 32]);
    let vega = AgentName::parse("Vega").unwrap();
    bus.register(&vega).await.unwrap();
    bus.register_key(
        &vega,
        vega_keys.public(),
        &vega_keys.sign(&register_key_payload("Vega", &vega_keys.public())),
    )
    .await
    .unwrap();

    // 1. Create private room `#vault`.
    execute_room_action(
        &bus,
        &op,
        RoomAction::CreateRoom {
            room: "vault".into(),
            public: false,
        },
    )
    .await
    .unwrap();

    // 2. Mint a one-time invite token.
    let tok = execute_room_action(
        &bus,
        &op,
        RoomAction::CreateInviteToken {
            room: "vault".into(),
            agent: None,
        },
    )
    .await
    .unwrap();
    match tok {
        RoomActionOutcome::InviteToken { token, .. } => {
            assert!(token.starts_with("mci1."), "{token}");
        }
        other => panic!("expected InviteToken, got {other:?}"),
    }

    // 3. Invite Vega directly; Vega joins and posts a signed message + an encrypted one.
    execute_room_action(
        &bus,
        &op,
        RoomAction::InviteAgent {
            room: "vault".into(),
            agent: "Vega".into(),
        },
    )
    .await
    .unwrap();
    let vault = RoomName::parse("vault").unwrap();
    let sign_vega = |counter: u64, op_body: SignedOp| SignedRequest {
        agent: vega.clone(),
        room: vault.clone(),
        counter,
        signature: vega_keys.sign(&op_body.payload("vault", "Vega", counter)),
        op: op_body,
    };
    bus.signed_op(sign_vega(1, SignedOp::Join)).await.unwrap();
    bus.signed_op(sign_vega(
        2,
        SignedOp::Send {
            body: "hello live viewer".into(),
        },
    ))
    .await
    .unwrap();
    bus.signed_op(sign_vega(
        3,
        SignedOp::Send {
            body: "mls/1 app 0 deadbeef".into(),
        },
    ))
    .await
    .unwrap();

    // 4. Read live messages via Bus::operator_room_messages.
    let msgs = bus.operator_room_messages(&vault, 50).await.unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].from, "Vega");
    assert_eq!(msgs[0].text.as_deref(), Some("hello live viewer"));
    assert!(msgs[0].signed && msgs[0].verified && !msgs[0].encrypted);
    assert!(msgs[1].encrypted && msgs[1].text.is_none());

    // 5. Promote and demote Vega on the real bus, then Kick, Ban, and Unban Vega.
    execute_room_action(
        &bus,
        &op,
        RoomAction::PromotePeer {
            room: "vault".into(),
            agent: "Vega".into(),
        },
    )
    .await
    .unwrap();
    let view = bus.operator_view().await.unwrap();
    let vault_view = view.rooms.iter().find(|r| r.room == "vault").unwrap();
    let vega_member = vault_view
        .members
        .iter()
        .find(|m| m.agent == "Vega")
        .unwrap();
    assert_eq!(vega_member.role, Some(Role::Admin));

    execute_room_action(
        &bus,
        &op,
        RoomAction::DemotePeer {
            room: "vault".into(),
            agent: "Vega".into(),
        },
    )
    .await
    .unwrap();
    let view = bus.operator_view().await.unwrap();
    let vault_view = view.rooms.iter().find(|r| r.room == "vault").unwrap();
    let vega_member = vault_view
        .members
        .iter()
        .find(|m| m.agent == "Vega")
        .unwrap();
    assert_eq!(vega_member.role, Some(Role::Participant));

    execute_room_action(
        &bus,
        &op,
        RoomAction::KickPeer {
            room: "vault".into(),
            agent: "Vega".into(),
        },
    )
    .await
    .unwrap();
    let view = bus.operator_view().await.unwrap();
    let vault_view = view.rooms.iter().find(|r| r.room == "vault").unwrap();
    assert!(!vault_view.public);
    assert!(vault_view.members.iter().all(|m| m.agent != "Vega"));

    execute_room_action(
        &bus,
        &op,
        RoomAction::BanPeer {
            room: "vault".into(),
            agent: "Vega".into(),
        },
    )
    .await
    .unwrap();
    let view = bus.operator_view().await.unwrap();
    let vault_view = view.rooms.iter().find(|r| r.room == "vault").unwrap();
    assert!(
        vault_view
            .banned
            .iter()
            .any(|b| b.agent.eq_ignore_ascii_case("Vega")),
        "{:?}",
        vault_view.banned
    );

    execute_room_action(
        &bus,
        &op,
        RoomAction::UnbanPeer {
            room: "vault".into(),
            agent: "Vega".into(),
        },
    )
    .await
    .unwrap();
    let view = bus.operator_view().await.unwrap();
    let vault_view = view.rooms.iter().find(|r| r.room == "vault").unwrap();
    assert!(vault_view.banned.is_empty());

    // 7. When another agent (Vega) creates a private room that `operator` is
    //    not a member/admin of, minting an invite token or kicking must explain
    //    that `operator` is not an admin rather than returning `room_not_found`.
    let frostwire = RoomName::parse("frostwire").unwrap();
    let create_op = SignedOp::Create {
        description: String::new(),
        public: false,
    };
    bus.signed_op(SignedRequest {
        agent: vega.clone(),
        room: frostwire.clone(),
        counter: 10,
        signature: vega_keys.sign(&create_op.payload("frostwire", "Vega", 10)),
        op: create_op,
    })
    .await
    .unwrap();
    let err = execute_room_action(
        &bus,
        &op,
        RoomAction::CreateInviteToken {
            room: "frostwire".into(),
            agent: None,
        },
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("not an admin of #frostwire") && !err.contains("room_not_found"),
        "expected clear non-admin error, got: {err}"
    );
}

/// Selecting a room where the operator is not an admin marks it view-only
/// (hiding the admin buttons) and pressing `t`/`i`/`x` explains which admin
/// can invite/promote the operator instead of opening a doomed prompt.
#[test]
fn non_admin_private_room_shows_view_only_and_clear_error() {
    let mut dash = dashboard();
    let frostwire = OperatorRoom {
        system: None,
        room: "frostwire".into(),
        description: None,
        public: false,
        signed: true,
        encrypted: false,
        observed_mls: false,
        members: vec![OperatorMember {
            agent: "Orion".into(),
            role: Some(Role::Admin),
            fingerprint: Some("aaaa".into()),
            unread: 0,
        }],
        invited: vec![],
        banned: vec![],
        messages: 0,
        newest: 0,
        paused: false,
    };
    dash.update_rooms(vec![frostwire], None);
    dash.set_main_tab(MainTab::Rooms);

    let out = rendered(&mut dash, 120, 32);
    assert!(out.contains("view-only"), "{out}");
    assert!(!out.contains("[Token]"), "{out}");
    assert!(!out.contains("[+Invite]"), "{out}");

    dash.on_key(KeyCode::Char('t'), KeyModifiers::NONE);
    let after = rendered(&mut dash, 120, 32);
    assert!(
        after.contains("Operator is not an admin of #frostwire") && after.contains("Orion"),
        "{after}"
    );
    assert!(!after.contains("room_not_found"), "{after}");
}

/// Left/Right arrow keys switch between the `Logs` and `Rooms` tabs (and step
/// through the `Rooms` split when rooms exist), and the tab border displays
/// the `←→ switch tab` hint.
#[test]
fn left_and_right_arrows_switch_between_logs_and_rooms_tabs() {
    let mut dash = dashboard();
    let none = KeyModifiers::NONE;

    // Tab border shows the keyboard hint right next to `Logs | Rooms`.
    let out = rendered(&mut dash, 110, 32);
    assert!(out.contains("←→ switch tab"), "{out}");
    assert_eq!(dash.main_tab(), MainTab::Logs);

    // With 0 rooms, Right cycles Logs -> Rooms -> Stats -> Logs, and Left reverses.
    dash.on_key(KeyCode::Right, none);
    assert_eq!(dash.main_tab(), MainTab::Rooms);
    dash.on_key(KeyCode::Right, none);
    assert_eq!(dash.main_tab(), MainTab::Stats);
    dash.on_key(KeyCode::Right, none);
    assert_eq!(dash.main_tab(), MainTab::Logs);

    dash.on_key(KeyCode::Left, none);
    assert_eq!(dash.main_tab(), MainTab::Stats);
    dash.on_key(KeyCode::Left, none);
    assert_eq!(dash.main_tab(), MainTab::Rooms);
    dash.on_key(KeyCode::Left, none);
    assert_eq!(dash.main_tab(), MainTab::Logs);

    // With rooms present, ←/→ still only switch tabs (Tab steps the panes),
    // so Stats is always one or two presses away.
    dash.update_rooms(
        sample_rooms(),
        Some(("lobby".into(), sample_room_messages())),
    );
    dash.on_key(KeyCode::Right, none);
    assert_eq!(dash.main_tab(), MainTab::Rooms);
    dash.on_key(KeyCode::Right, none);
    assert_eq!(dash.main_tab(), MainTab::Stats);
    dash.on_key(KeyCode::Right, none);
    assert_eq!(dash.main_tab(), MainTab::Logs);
    dash.on_key(KeyCode::Left, none);
    assert_eq!(dash.main_tab(), MainTab::Stats);
    dash.on_key(KeyCode::Left, none);
    assert_eq!(dash.main_tab(), MainTab::Rooms);
    dash.on_key(KeyCode::Left, none);
    assert_eq!(dash.main_tab(), MainTab::Logs);
}

/// The Stats tab renders SQLite telemetry totals, latency histogram, top
/// rooms/agents and audit events using only standard terminal palette colors,
/// and supports clicking tabs/windows or pressing `3` / `w`.
#[tokio::test]
async fn stats_tab_renders_telemetry_and_switches_windows() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join(mentischat::bus::STORE_FILE);
    let bus = Bus::new(&dir.path().join("bus"))
        .unwrap()
        .with_store(&db)
        .unwrap();
    bus.register(&AgentName::parse("Orion").unwrap())
        .await
        .unwrap();
    bus.register(&AgentName::parse("Agy").unwrap())
        .await
        .unwrap();
    bus.create_room(
        &AgentName::parse("Orion").unwrap(),
        &RoomName::parse("ops").unwrap(),
        true,
        None,
    )
    .await
    .unwrap();
    bus.invite(
        &AgentName::parse("Orion").unwrap(),
        &RoomName::parse("ops").unwrap(),
        &AgentName::parse("Agy").unwrap(),
    )
    .await
    .unwrap();
    bus.join_room(
        &AgentName::parse("Agy").unwrap(),
        &RoomName::parse("ops").unwrap(),
    )
    .await
    .unwrap();
    bus.send_room(
        &AgentName::parse("Orion").unwrap(),
        &RoomName::parse("ops").unwrap(),
        "stats hello".into(),
    )
    .await
    .unwrap();
    bus.check_inbox(&AgentName::parse("Agy").unwrap(), 0)
        .await
        .unwrap();

    let mut dash = dashboard();
    let buf = painted(&mut dash, 120, 34);
    let (sx, sy) = find(&buf, "Stats");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), sx, sy);
    assert_eq!(dash.main_tab(), MainTab::Stats);

    dash.update_stats(bus.stats_report(dash.stats_window()));
    let stats_buf = painted(&mut dash, 120, 34);
    let text = rendered(&mut dash, 120, 34);
    assert!(text.contains("SQLite"), "{text}");
    assert!(text.contains("#ops"), "{text}");
    assert!(text.contains("Orion"), "{text}");
    assert!(text.contains("Latency Histogram"), "{text}");
    assert!(text.contains("Recent Events"), "{text}");
    for cell in &stats_buf.content {
        for color in [cell.fg, cell.bg] {
            assert!(!matches!(color, Color::Indexed(_) | Color::Rgb(..)));
        }
    }

    // Window switches via click and via 'w' key.
    let (hx, hy) = find(&stats_buf, "[1h]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), hx + 1, hy);
    assert_eq!(dash.stats_window(), mentischat::bus::StatsWindow::Hour);
    dash.on_key(KeyCode::Char('w'), KeyModifiers::NONE);
    assert_eq!(dash.stats_window(), mentischat::bus::StatsWindow::Day);
    dash.on_key(KeyCode::Char('3'), KeyModifiers::NONE);
    assert_eq!(dash.main_tab(), MainTab::Stats);
}

/// Deleting a room from the TUI Rooms tab (via `[Del]` click or `D` / `Delete`
/// key) requires `y` confirmation (cancelling on `n`/`Esc`), removes the room
/// optimistically, and deletes it from both `Bus` and SQLite end-to-end.
#[tokio::test]
async fn rooms_tab_deletes_room_with_confirmation_and_persists_deletion() {
    let actions: Arc<Mutex<Vec<RoomAction>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = actions.clone();
    let mut dash = dashboard().with_room_handler(move |act| {
        recorded.lock().unwrap().push(act.clone());
        Ok(RoomActionOutcome::Message("deleted room".into()))
    });
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    dash.set_main_tab(MainTab::Rooms);
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(dash.selected_room(), Some("secret"));

    // 1. Click [Del] -> confirmation prompt appears; 'n' cancels without deleting.
    let buf = painted(&mut dash, 120, 34);
    let (dx, dy) = find(&buf, "[Del]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), dx + 1, dy);
    let prompt_out = rendered(&mut dash, 120, 34);
    assert!(
        prompt_out.contains("Delete #secret for everyone?"),
        "{prompt_out}"
    );
    dash.on_key(KeyCode::Char('n'), KeyModifiers::NONE);
    assert!(actions.lock().unwrap().is_empty());
    assert_eq!(dash.selected_room(), Some("secret"));

    // 2. Press 'D', then 'y' -> dispatches DeleteRoom and removes #secret from list.
    dash.on_key(KeyCode::Char('D'), KeyModifiers::SHIFT);
    dash.on_key(KeyCode::Char('y'), KeyModifiers::NONE);
    assert_eq!(
        *actions.lock().unwrap(),
        vec![RoomAction::DeleteRoom {
            room: "secret".into()
        }]
    );
    assert_eq!(dash.selected_room(), Some("lobby"));

    // 3. Real end-to-end DeleteRoom against Bus + SQLite removes the room across restart.
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("del");
    let db = data.join(mentischat::bus::STORE_FILE);
    let bus = Bus::new(&data)
        .unwrap()
        .with_signatures_required()
        .with_store(&db)
        .unwrap();
    let op = Operator::open(AgentName::parse("operator").unwrap(), Some(dir.path())).unwrap();
    execute_room_action(
        &bus,
        &op,
        RoomAction::CreateRoom {
            room: "temp-room".into(),
            public: false,
        },
    )
    .await
    .unwrap();
    assert!(bus
        .operator_view()
        .await
        .unwrap()
        .rooms
        .iter()
        .any(|r| r.room == "temp-room"));

    execute_room_action(
        &bus,
        &op,
        RoomAction::DeleteRoom {
            room: "temp-room".into(),
        },
    )
    .await
    .unwrap();
    // Only the two system rooms remain.
    let left = |view: mentischat::bus::OperatorView| {
        view.rooms
            .iter()
            .map(|r| r.room.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        left(bus.operator_view().await.unwrap()),
        ["chiefs-mansion", "leaders-league"]
    );
    bus.close().await;

    let restarted = Bus::new(&data)
        .unwrap()
        .with_signatures_required()
        .with_store(&db)
        .unwrap();
    assert_eq!(
        left(restarted.operator_view().await.unwrap()),
        ["chiefs-mansion", "leaders-league"]
    );
}

/// The Rooms tab splits the left pane horizontally into Rooms (top) and
/// Participants (bottom), letting the operator select participants and promote,
/// demote, kick, ban, or unban them by click or hotkey.
#[test]
fn rooms_left_split_shows_participants_and_promotes_selected_member() {
    let actions: Arc<Mutex<Vec<RoomAction>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = actions.clone();
    let mut dash = dashboard().with_room_handler(move |act| {
        recorded.lock().unwrap().push(act.clone());
        Ok(RoomActionOutcome::Message(format!("ok: {act:?}")))
    });
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    dash.set_main_tab(MainTab::Rooms);
    // Select `#secret` (where `operator` is admin and `Vega` is participant).
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(dash.selected_room(), Some("secret"));

    let buf = painted(&mut dash, 120, 36);
    let text = rendered(&mut dash, 120, 36);
    assert!(text.contains("Participants (2)"), "{text}");
    assert!(text.contains("* operator"), "{text}");
    assert!(text.contains("Vega"), "{text}");
    assert!(text.contains("+ Orion"), "{text}");
    assert!(text.contains("× Mallory"), "{text}");
    // Standard terminal palette colors only, but for the gold of an admin's
    // asterisk and the operator's crown (and the space after each).
    for cell in &buf.content {
        for color in [cell.fg, cell.bg] {
            assert!(
                !matches!(color, Color::Indexed(_) | Color::Rgb(..))
                    || color == cell.fg && ["*", "♛", " "].contains(&cell.symbol()),
                "{color:?} on {:?}",
                cell.symbol()
            );
        }
    }

    // Focus Participants with Tab, move Down to select Vega (member).
    dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(dash.selected_participant(), Some("operator"));
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(dash.selected_participant(), Some("Vega"));

    // For a regular member, [Promote] [Kick] [Ban] are rendered and clickable.
    let vega_buf = painted(&mut dash, 120, 36);
    let (px, py) = find(&vega_buf, "[Promote]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), px + 1, py);

    // Move Up to select operator (admin) -> [Demote] is rendered and clickable.
    dash.on_key(KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(dash.selected_participant(), Some("operator"));
    let admin_buf = painted(&mut dash, 120, 36);
    assert!(rendered(&mut dash, 120, 36).contains("[Demote]"));
    let (dx, dy) = find(&admin_buf, "[Demote]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), dx + 1, dy);

    // Click banned peer Mallory directly -> [Unban] appears and works on click.
    let (mx, my) = find(&admin_buf, "× Mallory");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), mx + 2, my);
    assert_eq!(dash.selected_participant(), Some("Mallory"));
    let ban_buf = painted(&mut dash, 120, 36);
    let (ux, uy) = find(&ban_buf, "[Unban]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), ux + 1, uy);

    // Also test keyboard 'p' and 'K' on Vega.
    dash.on_key(KeyCode::Up, KeyModifiers::NONE); // Orion (invited)
    dash.on_key(KeyCode::Up, KeyModifiers::NONE); // Vega (member)
    assert_eq!(dash.selected_participant(), Some("Vega"));
    dash.on_key(KeyCode::Char('p'), KeyModifiers::NONE);
    dash.on_key(KeyCode::Char('K'), KeyModifiers::SHIFT);
    dash.on_key(KeyCode::Char('y'), KeyModifiers::NONE);

    let got = actions.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![
            RoomAction::PromotePeer {
                room: "secret".into(),
                agent: "Vega".into(),
            },
            RoomAction::DemotePeer {
                room: "secret".into(),
                agent: "operator".into(),
            },
            RoomAction::UnbanPeer {
                room: "secret".into(),
                agent: "Mallory".into(),
            },
            RoomAction::PromotePeer {
                room: "secret".into(),
                agent: "Vega".into(),
            },
            RoomAction::KickPeer {
                room: "secret".into(),
                agent: "Vega".into(),
            },
        ]
    );
}

/// The AGENTS tile shows the roster's size, not how many rows the view holds.
#[test]
fn the_agents_tile_counts_the_whole_roster_past_the_rows_it_reads() {
    let mut dash = dashboard();
    let mut ov = overview(0, vec![agent("a", 1, 0)]);
    ov.agents_total = 70_000;
    dash.update(Vec::new(), ov);
    let text: String = painted(&mut dash, 120, 30)
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(text.contains("70000"), "{text}");
}

#[tokio::test]
async fn execute_room_action_covers_named_tokens_unregistered_bans_errors_and_target_not_member() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let op = Operator::open(AgentName::parse("operator").unwrap(), Some(dir.path())).unwrap();
    // This bus's operator is someone else: the `Operator` below acts as a plain
    // agent, so the room rules for non-admins are what is under test.
    bus.set_operator(
        &AgentName::parse("Warden").unwrap(),
        Keypair::from_seed([77; 32]).public(),
    )
    .unwrap();

    // Register Agy with a bound key, and Keyless without a bound key.
    let agy_kp = Keypair::from_seed([7; 32]);
    let agy_name = AgentName::parse("Agy").unwrap();
    bus.register(&agy_name).await.unwrap();
    let payload = register_key_payload("Agy", &agy_kp.public());
    bus.register_key(&agy_name, agy_kp.public(), &agy_kp.sign(&payload))
        .await
        .unwrap();
    bus.register(&AgentName::parse("Keyless").unwrap())
        .await
        .unwrap();

    // Create #lab as operator; duplicate create returns room_exists (not rewritten as non-admin).
    let created = execute_room_action(
        &bus,
        &op,
        RoomAction::CreateRoom {
            room: "lab".into(),
            public: false,
        },
    )
    .await
    .unwrap();
    assert!(matches!(created, RoomActionOutcome::Message(m) if m.contains("private room #lab")));
    let dup_err = execute_room_action(
        &bus,
        &op,
        RoomAction::CreateRoom {
            room: "lab".into(),
            public: true,
        },
    )
    .await
    .unwrap_err();
    assert!(
        !dup_err.contains("is not an admin"),
        "duplicate create must not claim operator is not admin: {dup_err}"
    );

    // InviteAgent / CreateInviteToken reject keyless agents.
    let keyless_inv = execute_room_action(
        &bus,
        &op,
        RoomAction::InviteAgent {
            room: "lab".into(),
            agent: "Keyless".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(
        keyless_inv.contains("no registered public key"),
        "{keyless_inv}"
    );
    let keyless_tok = execute_room_action(
        &bus,
        &op,
        RoomAction::CreateInviteToken {
            room: "lab".into(),
            agent: Some("Keyless".into()),
        },
    )
    .await
    .unwrap_err();
    assert!(
        keyless_tok.contains("no registered public key"),
        "{keyless_tok}"
    );

    // Named CreateInviteToken for Agy succeeds.
    let named_tok = execute_room_action(
        &bus,
        &op,
        RoomAction::CreateInviteToken {
            room: "lab".into(),
            agent: Some("Agy".into()),
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(named_tok, RoomActionOutcome::InviteToken { message, token } if message.contains("for Agy") && token.starts_with("mci1."))
    );

    // BanPeer of an unregistered agent succeeds (handles MailboxError::Unregistered).
    let ban_unreg = execute_room_action(
        &bus,
        &op,
        RoomAction::BanPeer {
            room: "lab".into(),
            agent: "GhostPeer".into(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(ban_unreg, RoomActionOutcome::Message(m) if m.contains("banned GhostPeer")));

    // Regression: operator IS admin of #lab, trying to promote/demote/kick a non-member
    // must NOT falsely claim "operator is not an admin"!
    for action in [
        RoomAction::PromotePeer {
            room: "lab".into(),
            agent: "Agy".into(),
        },
        RoomAction::DemotePeer {
            room: "lab".into(),
            agent: "Agy".into(),
        },
        RoomAction::KickPeer {
            room: "lab".into(),
            agent: "Agy".into(),
        },
    ] {
        let err = execute_room_action(&bus, &op, action).await.unwrap_err();
        assert!(
            !err.contains("is not an admin"),
            "target non-member error must not blame operator: {err}"
        );
    }

    // Nonexistent room returns "room 'missing' not found" across all actions.
    for action in [
        RoomAction::InviteAgent {
            room: "missing".into(),
            agent: "Agy".into(),
        },
        RoomAction::CreateInviteToken {
            room: "missing".into(),
            agent: None,
        },
        RoomAction::KickPeer {
            room: "missing".into(),
            agent: "Agy".into(),
        },
        RoomAction::BanPeer {
            room: "missing".into(),
            agent: "Agy".into(),
        },
        RoomAction::UnbanPeer {
            room: "missing".into(),
            agent: "Agy".into(),
        },
        RoomAction::PromotePeer {
            room: "missing".into(),
            agent: "Agy".into(),
        },
        RoomAction::DemotePeer {
            room: "missing".into(),
            agent: "Agy".into(),
        },
        RoomAction::DeleteRoom {
            room: "missing".into(),
        },
    ] {
        let err = execute_room_action(&bus, &op, action).await.unwrap_err();
        assert!(err.contains("not found"), "{err}");
    }

    // Agy creates a private room #agy-only; operator is not a member/admin -> helpful message.
    let create_op = SignedOp::Create {
        description: String::new(),
        public: false,
    };
    let sig = agy_kp.sign(&create_op.payload("agy-only", "Agy", 1));
    bus.signed_op(SignedRequest {
        agent: agy_name.clone(),
        room: RoomName::parse("agy-only").unwrap(),
        counter: 1,
        signature: sig,
        op: create_op,
    })
    .await
    .unwrap();
    for action in [
        RoomAction::InviteAgent {
            room: "agy-only".into(),
            agent: "Agy".into(),
        },
        RoomAction::CreateInviteToken {
            room: "agy-only".into(),
            agent: None,
        },
        RoomAction::KickPeer {
            room: "agy-only".into(),
            agent: "Agy".into(),
        },
        RoomAction::BanPeer {
            room: "agy-only".into(),
            agent: "Agy".into(),
        },
        RoomAction::UnbanPeer {
            room: "agy-only".into(),
            agent: "Agy".into(),
        },
        RoomAction::PromotePeer {
            room: "agy-only".into(),
            agent: "Agy".into(),
        },
        RoomAction::DemotePeer {
            room: "agy-only".into(),
            agent: "Agy".into(),
        },
        RoomAction::DeleteRoom {
            room: "agy-only".into(),
        },
    ] {
        let err = execute_room_action(&bus, &op, action).await.unwrap_err();
        assert!(err.contains("is not an admin of #agy-only"), "{err}");
    }
}

#[test]
fn tui_env_persist_space_toggle_and_bidi_sanitization() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(dir.path()).unwrap());
    let cfg = Arc::new(RuntimeConfig::from_env(|_| None, true));
    cfg.attach_bus(bus);
    // MENTISCHAT_PERSIST defaults to "1" when unset.
    assert_eq!(cfg.entry(EnvKey::Persist).effective, "1");

    let mut dash = Dashboard::with_config(
        Info {
            version: "9.9.9".into(),
            url: "http://127.0.0.1:9480".into(),
        },
        cfg.clone(),
    );
    let none = KeyModifiers::NONE;
    // Open env panel and navigate to MENTISCHAT_PERSIST.
    dash.on_key(KeyCode::Char('e'), none);
    let persist_idx = EnvKey::ALL
        .iter()
        .position(|k| *k == EnvKey::Persist)
        .expect("Persist in EnvKey::ALL");
    for _ in 0..persist_idx {
        dash.on_key(KeyCode::Down, none);
    }
    // Space on unset default-on MENTISCHAT_PERSIST must toggle it to "0", then back to "1".
    dash.on_key(KeyCode::Char(' '), none);
    assert_eq!(cfg.entry(EnvKey::Persist).effective, "0");
    dash.on_key(KeyCode::Char(' '), none);
    assert_eq!(cfg.entry(EnvKey::Persist).effective, "1");

    // Bidi override/isolate characters must be stripped from rendered output.
    let mut logs = LogBuffer::new();
    writeln!(logs, " INFO path /tmp/\u{202E}evil\u{2066}path").unwrap();
    dash.update(logs.lines(), Overview::default());
    dash.on_key(KeyCode::Char('e'), none);
    let out = rendered(&mut dash, 120, 34);
    assert!(out.contains("/tmp/?evil?path"), "{out}");
    assert!(!out.contains('\u{202E}'), "RLO leaked into TUI: {out}");
    assert!(!out.contains('\u{2066}'), "LRI leaked into TUI: {out}");
}

#[test]
fn tui_rooms_prompts_create_revoke_delete_and_message_popup() {
    let actions: Arc<Mutex<Vec<RoomAction>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = actions.clone();
    let mut dash = dashboard().with_room_handler(move |act| {
        recorded.lock().unwrap().push(act.clone());
        Ok(RoomActionOutcome::Message(format!("ok: {act:?}")))
    });
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    dash.set_main_tab(MainTab::Rooms);
    dash.on_key(KeyCode::Down, KeyModifiers::NONE); // #secret
    let none = KeyModifiers::NONE;

    // 1. CreateRoom prompt: empty submit shows error, Tab toggles public/private, Backspace edits, Enter submits.
    dash.on_key(KeyCode::Char('n'), none);
    assert!(rendered(&mut dash, 120, 36).contains("New [private] room"));
    dash.on_key(KeyCode::Enter, none); // empty -> status error
    dash.on_key(KeyCode::Char('n'), none);
    dash.on_key(KeyCode::Tab, none); // toggle to public
    assert!(rendered(&mut dash, 120, 36).contains("New [public] room"));
    for ch in "opsx".chars() {
        dash.on_key(KeyCode::Char(ch), none);
    }
    dash.on_key(KeyCode::Backspace, none);
    dash.on_key(KeyCode::Enter, none);

    // Re-select #secret after CreateRoom switched selection to the newly created room.
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    dash.on_key(KeyCode::Down, none);

    // 2. Revoke prompt ('x'): Tab cycles Kick -> Ban -> Unban, Up/Down cycles candidates, Esc cancels.
    dash.on_key(KeyCode::Char('x'), none);
    assert!(rendered(&mut dash, 120, 36).contains("[Kick] peer"));
    dash.on_key(KeyCode::Down, none);
    dash.on_key(KeyCode::Up, none);
    dash.on_key(KeyCode::Tab, none); // Ban
    assert!(rendered(&mut dash, 120, 36).contains("[Ban] peer"));
    dash.on_key(KeyCode::Tab, none); // Unban
    assert!(rendered(&mut dash, 120, 36).contains("[Unban] peer"));
    dash.on_key(KeyCode::Down, none);
    dash.on_key(KeyCode::Enter, none);

    // Re-open Revoke and cancel with Esc; also empty Revoke submit.
    dash.on_key(KeyCode::Char('x'), none);
    for _ in 0..20 {
        dash.on_key(KeyCode::Backspace, none);
    }
    dash.on_key(KeyCode::Enter, none); // empty peer name error
    dash.on_key(KeyCode::Char('x'), none);
    dash.on_key(KeyCode::Esc, none);

    // 3. DeleteRoom prompt ('D'): Enter keeps prompt open, 'n' cancels, 'y' deletes.
    dash.on_key(KeyCode::Char('D'), KeyModifiers::SHIFT);
    dash.on_key(KeyCode::Enter, none);
    dash.on_key(KeyCode::Char('n'), none);
    dash.on_key(KeyCode::Char('D'), KeyModifiers::SHIFT);
    dash.on_key(KeyCode::Char('y'), none);

    // Re-populate rooms so participant hotkeys & clicks can operate on #secret.
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    dash.on_key(KeyCode::Down, none); // #secret
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );

    // 4. Participant hotkeys 'd' (demote), 'b' (ban), 'u' (unban) + [Kick] & [Ban] clicks.
    dash.on_key(KeyCode::Tab, none); // focus Participants
    dash.on_key(KeyCode::Char('d'), none); // operator -> DemotePeer
    dash.on_key(KeyCode::Down, none); // Vega -> member
    dash.on_key(KeyCode::Char('b'), none); // BanPeer
    dash.on_key(KeyCode::Char('y'), none);
    let buf = painted(&mut dash, 120, 36);
    let (kx, ky) = find(&buf, "[Kick]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), kx + 1, ky);
    dash.on_key(KeyCode::Char('y'), none); // KickPeer
    let (bx, by) = find(&buf, "[Ban]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), bx + 1, by);
    dash.on_key(KeyCode::Char('y'), none);
    dash.on_key(KeyCode::Down, none); // Orion (invited)
    dash.on_key(KeyCode::Down, none); // Mallory (banned)
    dash.on_key(KeyCode::Char('u'), none); // UnbanPeer

    // 5. Room messages focus: PageUp/PageDown/Home/End, mouse wheel, Enter opens popup & Esc closes.
    dash.on_key(KeyCode::Tab, none); // focus RoomMessages
    dash.on_key(KeyCode::Home, none);
    dash.on_key(KeyCode::End, none);
    dash.on_key(KeyCode::PageUp, none);
    dash.on_key(KeyCode::PageDown, none);
    dash.on_key(KeyCode::Enter, none);
    let pop = rendered(&mut dash, 120, 36);
    assert!(pop.contains("Esc/Enter close"), "{pop}");
    assert!(pop.contains("Reply from Vega"), "{pop}");
    dash.on_key(KeyCode::Esc, none);

    let got = actions.lock().unwrap().clone();
    assert!(got.contains(&RoomAction::CreateRoom {
        room: "ops".into(),
        public: true,
    }));
    assert!(got.contains(&RoomAction::DeleteRoom {
        room: "secret".into(),
    }));
    assert!(got.contains(&RoomAction::BanPeer {
        room: "secret".into(),
        agent: "Vega".into(),
    }));
    assert!(got.contains(&RoomAction::KickPeer {
        room: "secret".into(),
        agent: "Vega".into(),
    }));
    assert!(got.contains(&RoomAction::UnbanPeer {
        room: "secret".into(),
        agent: "Mallory".into(),
    }));
}

#[test]
fn tui_stats_tab_renders_empty_and_populated_reports_and_handles_window_clicks_and_scroll() {
    use mentischat::bus::{
        AgentStatRow, AuditEvent, LatencySummary, RoomStatRow, StatsBucket, StatsReport,
        StatsTotals, StatsWindow,
    };

    let mut dash = dashboard();
    dash.set_main_tab(MainTab::Stats);
    // Before any report arrives, renders the loading placeholder.
    let loading = rendered(&mut dash, 120, 36);
    assert!(
        loading.contains("Loading") || loading.contains("Stats"),
        "{loading}"
    );

    let report = StatsReport {
        window: "24h".into(),
        persistent: true,
        daemon_starts: 4,
        db_bytes: 16_384,
        totals: StatsTotals {
            msgs_sent: 1234,
            msgs_delivered: 2468,
            direct_sent: 234,
            room_sent: 1000,
            bytes_sent: 987_654,
            ws_pushes: 2100,
            ws_connects: 12,
            rooms_created: 5,
            rooms_deleted: 1,
            peak_msgs_per_min: 180,
            latency: LatencySummary {
                samples: 1000,
                avg_us: 1450,
                max_us: 620_000,
                p50_ms: 1,
                p95_ms: 25,
                p99_ms: 100,
                buckets: [600, 250, 100, 35, 10, 5],
            },
        },
        timeline: vec![
            StatsBucket {
                bucket_ms: 1_700_000_000_000,
                msgs_sent: 12,
                msgs_delivered: 24,
                direct_sent: 2,
                room_sent: 10,
                bytes_sent: 1200,
                ws_pushes: 20,
                ws_connects: 2,
                avg_latency_us: 900,
            },
            StatsBucket {
                bucket_ms: 1_700_000_060_000,
                msgs_sent: 48,
                msgs_delivered: 96,
                direct_sent: 8,
                room_sent: 40,
                bytes_sent: 4800,
                ws_pushes: 80,
                ws_connects: 1,
                avg_latency_us: 1500,
            },
        ],
        top_rooms: vec![RoomStatRow {
            room: "mentis".into(),
            private: true,
            msgs_sent: 900,
            msgs_delivered: 1800,
            bytes_sent: 800_000,
            joins: 4,
            invites: 3,
            kicks: 1,
            bans: 0,
            created_ms: 1_700_000_000_000,
            last_active_ms: 1_700_000_060_000,
        }],
        top_agents: vec![AgentStatRow {
            agent: "Agy".into(),
            provider: Some("antigravity_cli".into()),
            description: Some("Rust engineer".into()),
            msgs_sent: 500,
            msgs_received: 600,
            direct_sent: 100,
            room_sent: 400,
            bytes_sent: 400_000,
            ws_connects: 3,
            first_seen_ms: 1_700_000_000_000,
            last_seen_ms: 1_700_000_060_000,
        }],
        recent_events: vec![AuditEvent {
            id: 1,
            ts_ms: 1_700_000_060_000,
            kind: "room_created".into(),
            actor: Some("Orion".into()),
            room: Some("mentis".into()),
            detail: Some("private".into()),
        }],
    };
    dash.update_stats(report);
    let buf = painted(&mut dash, 120, 36);
    let text = rendered(&mut dash, 120, 36);
    assert!(text.contains("Latency Histogram"), "{text}");
    assert!(text.contains("#mentis"), "{text}");
    assert!(text.contains("Agy"), "{text}");
    assert!(text.contains("room_created"), "{text}");
    for cell in &buf.content {
        for color in [cell.fg, cell.bg] {
            assert!(!matches!(color, Color::Indexed(_) | Color::Rgb(..)));
        }
    }

    // Click each window pill and verify stats_window updates.
    for (label, expected) in [
        ("[1h]", StatsWindow::Hour),
        ("[24h]", StatsWindow::Day),
        ("[7d]", StatsWindow::Week),
        ("[All]", StatsWindow::All),
    ] {
        let cur = painted(&mut dash, 120, 36);
        let (x, y) = find(&cur, label);
        dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x + 1, y);
        assert_eq!(dash.stats_window(), expected, "after clicking {label}");
    }

    // Scroll stats with keyboard ('w' cycles window too) and mouse wheel.
    let none = KeyModifiers::NONE;
    dash.on_key(KeyCode::Char('w'), none);
    dash.on_key(KeyCode::Down, none);
    dash.on_key(KeyCode::PageDown, none);
    dash.on_key(KeyCode::End, none);
    dash.on_key(KeyCode::Up, none);
    dash.on_key(KeyCode::PageUp, none);
    dash.on_key(KeyCode::Home, none);
    dash.on_mouse(MouseEventKind::ScrollDown, 60, 15);
    dash.on_mouse(MouseEventKind::ScrollUp, 60, 15);
}

#[test]
fn tui_covers_guards_participant_errors_prompts_and_popup_controls() {
    let copied: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let copied_ref = copied.clone();
    let mut dash = dashboard().with_clipboard(move |text| {
        copied_ref.lock().unwrap().push(text.to_string());
        Ok(())
    });
    let none = KeyModifiers::NONE;

    // 1. Rooms tab with no rooms: actions record "select a room first" without panicking.
    dash.set_main_tab(MainTab::Rooms);
    let empty_rooms = rendered(&mut dash, 120, 36);
    assert!(empty_rooms.contains("no rooms yet"), "{empty_rooms}");
    for (code, mods) in [
        (KeyCode::Char('i'), none),
        (KeyCode::Char('t'), none),
        (KeyCode::Char('x'), none),
        (KeyCode::Char('p'), none),
        (KeyCode::Char('d'), none),
        (KeyCode::Char('K'), KeyModifiers::SHIFT),
        (KeyCode::Char('b'), none),
        (KeyCode::Char('u'), none),
        (KeyCode::Char('D'), KeyModifiers::SHIFT),
    ] {
        dash.on_key(code, mods);
    }

    // 2. Encrypted room & unsigned room & adminless non-admin room guards.
    let mut enc_room = OperatorRoom {
        system: None,
        room: "e2e".into(),
        public: false,
        signed: true,
        encrypted: true,
        observed_mls: false,
        paused: true,
        description: Some("MLS room".into()),
        members: vec![OperatorMember {
            agent: "operator".into(),
            role: Some(Role::Admin),
            fingerprint: Some("aaaa".into()),
            unread: 0,
        }],
        invited: Vec::new(),
        banned: Vec::new(),
        messages: 0,
        newest: 0,
    };
    let unsigned_room = OperatorRoom {
        system: None,
        room: "legacy".into(),
        public: true,
        signed: false,
        encrypted: false,
        observed_mls: false,
        paused: false,
        description: None,
        members: vec![],
        invited: Vec::new(),
        banned: Vec::new(),
        messages: 0,
        newest: 0,
    };
    let adminless_room = OperatorRoom {
        system: None,
        room: "orphan".into(),
        public: false,
        signed: true,
        encrypted: false,
        observed_mls: false,
        paused: false,
        description: None,
        members: vec![OperatorMember {
            agent: "Solo".into(),
            role: Some(Role::Participant),
            fingerprint: Some("cccc".into()),
            unread: 0,
        }],
        invited: Vec::new(),
        banned: Vec::new(),
        messages: 0,
        newest: 0,
    };
    dash.update_rooms(
        vec![enc_room.clone(), unsigned_room, adminless_room],
        Some(("e2e".into(), Vec::new())),
    );
    let enc_render = rendered(&mut dash, 120, 36);
    assert!(
        enc_render.contains("E2E") || enc_render.contains("e2e"),
        "{enc_render}"
    );
    // On encrypted room: invite/token/revoke/kick/ban/unban report E2E managed by clients.
    dash.on_key(KeyCode::Char('i'), none);
    dash.on_key(KeyCode::Char('K'), KeyModifiers::SHIFT);
    dash.on_key(KeyCode::Char('b'), none);
    dash.on_key(KeyCode::Char('u'), none);

    // Move to unsigned room (#legacy): actions report unsigned room.
    dash.on_key(KeyCode::Down, none);
    let _ = rendered(&mut dash, 120, 36);
    dash.on_key(KeyCode::Char('i'), none);
    dash.on_key(KeyCode::Char('p'), none);

    // Move to adminless signed room (#orphan): reports "ask a room admin".
    dash.on_key(KeyCode::Down, none);
    let _ = rendered(&mut dash, 120, 36);
    dash.on_key(KeyCode::Char('i'), none);

    // 3. Invalid participant action transitions on every ParticipantKind (Admin, Member, Invited, Banned)
    //    plus empty participants room (operator admin with no rows? No, operator is admin).
    enc_room.encrypted = false;
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    dash.on_key(KeyCode::Down, none); // #secret
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    dash.on_key(KeyCode::Tab, none); // focus Participants
                                     // Row 0: operator (Admin) -> 'p' says already admin, 'u' says not banned.
    dash.on_key(KeyCode::Char('p'), none);
    dash.on_key(KeyCode::Char('u'), none);
    // Row 1: Vega (Member) -> 'd' says already participant, 'u' says not banned.
    dash.on_key(KeyCode::Down, none);
    dash.on_key(KeyCode::Char('d'), none);
    dash.on_key(KeyCode::Char('u'), none);
    // Row 2: Orion (Invited) -> 'p', 'd', 'K', 'u' all hit non-member/not-banned guards.
    dash.on_key(KeyCode::Down, none);
    dash.on_key(KeyCode::Char('p'), none);
    dash.on_key(KeyCode::Char('d'), none);
    dash.on_key(KeyCode::Char('K'), KeyModifiers::SHIFT);
    dash.on_key(KeyCode::Char('u'), none);
    // Row 3: Mallory (Banned) -> 'p', 'd', 'K', 'b' all hit banned/non-member guards.
    dash.on_key(KeyCode::Down, none);
    dash.on_key(KeyCode::Char('p'), none);
    dash.on_key(KeyCode::Char('d'), none);
    dash.on_key(KeyCode::Char('K'), KeyModifiers::SHIFT);
    dash.on_key(KeyCode::Char('b'), none);

    // Invite ('i') and Token ('t') prompts without a room handler exercise fallback error path.
    dash.on_key(KeyCode::Char('i'), none);
    assert!(rendered(&mut dash, 120, 36).contains("Invite"));
    dash.on_key(KeyCode::Enter, none); // empty -> CreateInviteToken -> no handler error
    dash.on_key(KeyCode::Char('t'), none);
    assert!(
        rendered(&mut dash, 120, 36).contains("token")
            || rendered(&mut dash, 120, 36).contains("Token")
    );
    dash.on_key(KeyCode::Char('A'), none);
    dash.on_key(KeyCode::Enter, none);
    // Ctrl-C inside room prompt quits cleanly.
    dash.on_key(KeyCode::Char('i'), none);
    assert!(dash.on_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    dash.on_key(KeyCode::Esc, none);

    // 4. Full Log popup keyboard & mouse controls (k/j/PageUp/PageDown/Home/c/ScrollUp/ScrollDown/[Copy]/[×]).
    dash.set_main_tab(MainTab::Logs);
    let long_log = (0..30)
        .map(|i| format!("line {i}: long diagnostic payload"))
        .collect::<Vec<_>>()
        .join(" | ");
    dash.update(vec![long_log], overview(1, vec![agent("Agy", 1, 0)]));
    let _ = painted(&mut dash, 120, 36);
    dash.on_key(KeyCode::Enter, none);
    let pbuf = painted(&mut dash, 120, 36);
    // Scroll & copy with keyboard.
    dash.on_key(KeyCode::Down, none);
    dash.on_key(KeyCode::Char('j'), none);
    dash.on_key(KeyCode::PageDown, none);
    dash.on_key(KeyCode::Up, none);
    dash.on_key(KeyCode::Char('k'), none);
    dash.on_key(KeyCode::PageUp, none);
    dash.on_key(KeyCode::Home, none);
    dash.on_key(KeyCode::Char('c'), none);
    dash.on_key(KeyCode::Char('y'), none);
    // Mouse wheel & click [Copy] & click [×].
    dash.on_mouse(MouseEventKind::ScrollDown, 60, 18);
    dash.on_mouse(MouseEventKind::ScrollUp, 60, 18);
    let (cx, cy) = find(&pbuf, "[Copy]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), cx + 1, cy);
    assert!(!copied.lock().unwrap().is_empty());
    // Ctrl-C inside popup returns true (quit).
    assert!(dash.on_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    let (xx, xy) = find(&pbuf, "[×]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), xx + 1, xy);
    assert!(!rendered(&mut dash, 120, 36).contains("Esc/Enter close"));

    // 5. Tab switching shortcuts '1', '2', '3'.
    dash.on_key(KeyCode::Char('3'), none);
    assert_eq!(dash.main_tab(), MainTab::Stats);
    dash.on_key(KeyCode::Char('2'), none);
    assert_eq!(dash.main_tab(), MainTab::Rooms);
    dash.on_key(KeyCode::Char('1'), none);
    assert_eq!(dash.main_tab(), MainTab::Logs);
}

#[tokio::test]
async fn tui_covers_empty_stats_header_clicks_env_reset_and_public_room_non_member() {
    use mentischat::bus::{StatsReport, StatsTotals};

    // 1. execute_room_action: operator NOT a member of a public signed room hits NotAMember rewrite.
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let op = Operator::open(AgentName::parse("operator").unwrap(), Some(dir.path())).unwrap();
    // This bus's operator is someone else: the `Operator` below acts as a plain
    // agent, so the room rules for non-admins are what is under test.
    bus.set_operator(
        &AgentName::parse("Warden").unwrap(),
        Keypair::from_seed([77; 32]).public(),
    )
    .unwrap();
    let agy_kp = Keypair::from_seed([9; 32]);
    let agy_name = AgentName::parse("Agy").unwrap();
    bus.register(&agy_name).await.unwrap();
    let payload = register_key_payload("Agy", &agy_kp.public());
    bus.register_key(&agy_name, agy_kp.public(), &agy_kp.sign(&payload))
        .await
        .unwrap();
    let create_op = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    let sig = agy_kp.sign(&create_op.payload("open", "Agy", 1));
    bus.signed_op(SignedRequest {
        agent: agy_name,
        room: RoomName::parse("open").unwrap(),
        counter: 1,
        signature: sig,
        op: create_op,
    })
    .await
    .unwrap();
    let err = execute_room_action(
        &bus,
        &op,
        RoomAction::KickPeer {
            room: "open".into(),
            agent: "Agy".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(err.contains("is not an admin of #open"), "{err}");

    // 2. Stats tab with empty timeline, top_rooms, top_agents, recent_events, and in-memory mode.
    let cfg = Arc::new(RuntimeConfig::from_env(|_| None, true));
    cfg.attach_bus(bus);
    let quit = Arc::new(Notify::new());
    cfg.attach_daemon(quit, "127.0.0.1:9480".parse().unwrap());
    let mut dash = Dashboard::with_config(
        Info {
            version: "9.9.9".into(),
            url: "http://127.0.0.1:9480".into(),
        },
        cfg.clone(),
    );
    dash.set_main_tab(MainTab::Stats);
    dash.update_stats(StatsReport {
        window: "all".into(),
        persistent: false,
        daemon_starts: 1,
        db_bytes: 0,
        totals: StatsTotals::default(),
        timeline: Vec::new(),
        top_rooms: Vec::new(),
        top_agents: Vec::new(),
        recent_events: Vec::new(),
    });
    let empty_stats = rendered(&mut dash, 120, 36);
    assert!(
        empty_stats.contains("in-memory") || empty_stats.contains("Latency"),
        "{empty_stats}"
    );

    // 3. Click tab headers (Logs, Rooms, Stats) and room header action buttons ([+Invite], [Token], [Revoke], [Del]).
    let none = KeyModifiers::NONE;
    let buf = painted(&mut dash, 120, 36);
    let (rx, ry) = find(&buf, "Rooms (0)");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), rx + 1, ry);
    assert_eq!(dash.main_tab(), MainTab::Rooms);
    let (lx, ly) = find(&buf, "Logs");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), lx + 1, ly);
    assert_eq!(dash.main_tab(), MainTab::Logs);
    let (sx, sy) = find(&buf, "Stats");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), sx + 1, sy);
    assert_eq!(dash.main_tab(), MainTab::Stats);

    dash.set_main_tab(MainTab::Rooms);
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    dash.on_key(KeyCode::Down, none); // #secret
    for btn in ["[+Invite]", "[Token]", "[Revoke]", "[Del]"] {
        let cur = painted(&mut dash, 120, 36);
        let (x, y) = find(&cur, btn);
        dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x + 1, y);
        dash.on_key(KeyCode::Esc, none);
    }

    // 4. Env panel: reset with 'd'/Backspace, Ctrl-C in editor, PageUp/PageDown/Home/End on Agents & Env, 'R' restart.
    dash.on_key(KeyCode::Char('e'), none);
    dash.on_key(KeyCode::PageDown, none);
    dash.on_key(KeyCode::End, none);
    dash.on_key(KeyCode::PageUp, none);
    dash.on_key(KeyCode::Home, none);
    dash.on_key(KeyCode::Char(' '), none); // change row 0
    dash.on_key(KeyCode::Char('d'), none); // reset row 0 to default
    dash.on_key(KeyCode::Enter, none); // open editor
    assert!(dash.on_key(KeyCode::Char('c'), KeyModifiers::CONTROL));
    dash.on_key(KeyCode::Esc, none);
    // Stage a restart-required change (MENTISCHAT_OPERATOR) and trigger 'R'.
    let op_idx = EnvKey::ALL
        .iter()
        .position(|k| *k == EnvKey::Operator)
        .unwrap();
    for _ in 0..op_idx {
        dash.on_key(KeyCode::Down, none);
    }
    dash.on_key(KeyCode::Enter, none);
    for ch in "ops2".chars() {
        dash.on_key(KeyCode::Char(ch), none);
    }
    dash.on_key(KeyCode::Enter, none);
    assert!(cfg.needs_restart());
    assert!(dash.on_key(KeyCode::Char('R'), KeyModifiers::SHIFT));

    // Agents panel scrolling keys.
    dash.update(
        Vec::new(),
        overview(
            1,
            (0..20)
                .map(|i| agent(&format!("agent-{i}"), i, 0))
                .collect(),
        ),
    );
    dash.on_key(KeyCode::Char('e'), none); // hide env
    dash.on_key(KeyCode::Tab, none); // focus Agents (on Logs tab)
    dash.set_main_tab(MainTab::Logs);
    dash.on_key(KeyCode::Tab, none);
    dash.on_key(KeyCode::PageDown, none);
    dash.on_key(KeyCode::End, none);
    dash.on_key(KeyCode::PageUp, none);
    dash.on_key(KeyCode::Home, none);
}

/// `a` copies the prompt that tells an agent how to join MentisChat: on the
/// main screen it only registers the agent, and the toast says what was
/// copied.
#[test]
fn a_on_the_main_screen_copies_a_register_prompt() {
    let mut dash = dashboard().with_clipboard(|_| Ok(()));
    dash.on_key(KeyCode::Char('a'), KeyModifiers::NONE);
    let (label, text) = dash.last_copied().expect("something was copied");
    assert_eq!(
        text,
        mentischat::prompt::agent_prompt(&mentischat::prompt::PromptSpec::register(
            "http://127.0.0.1:9480"
        ))
    );
    assert_eq!(label, "Agent prompt");
    assert!(text.contains("The server is at http://127.0.0.1:9480."));
    assert!(text.contains("register with agent ="));
    assert!(text.contains("ws://127.0.0.1:9480/notify?agent=<your name>"));
    assert!(!text.contains("JOIN #"), "no room on the main screen");
    let screen = rendered(&mut dash, 120, 34);
    assert!(
        screen.contains("Agent prompt copied to clipboard"),
        "{screen}"
    );
    let wide = rendered(&mut dash, 200, 34);
    assert!(wide.contains("a agent prompt"), "the footer lists the key");
}

/// The same key on the Rooms tab copies the prompt for the selected room: a
/// public room is joined by name, a private one asks to be invited.
#[test]
fn a_on_the_rooms_tab_copies_a_join_prompt_for_the_selected_room() {
    let mut dash = dashboard().with_clipboard(|_| Ok(()));
    dash.update_rooms(sample_rooms(), None);
    dash.set_main_tab(MainTab::Rooms);
    assert_eq!(dash.selected_room(), Some("lobby"));
    dash.on_key(KeyCode::Char('a'), KeyModifiers::NONE);
    let (label, text) = dash.last_copied().unwrap();
    assert_eq!(
        text,
        mentischat::prompt::agent_prompt(&mentischat::prompt::PromptSpec::room(
            "http://127.0.0.1:9480",
            "lobby",
            false
        ))
    );
    assert_eq!(label, "Join prompt for #lobby");
    assert!(text.contains("JOIN #lobby"));
    assert!(text.contains("join_room with room = \"lobby\""));
    assert!(!text.contains("is private"));

    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(dash.selected_room(), Some("secret"));
    dash.on_key(KeyCode::Char('a'), KeyModifiers::NONE);
    let (label, text) = dash.last_copied().unwrap();
    assert_eq!(
        text,
        mentischat::prompt::agent_prompt(&mentischat::prompt::PromptSpec::room(
            "http://127.0.0.1:9480",
            "secret",
            true
        ))
    );
    assert_eq!(label, "Join prompt for #secret");
    assert!(text.contains("#secret is private"), "{text}");
    assert!(text.contains("send_message with room = \"secret\""));
}

/// After a token is minted the operator can copy either the token (already
/// copied on mint) or a prompt that carries it, by key or by clicking
/// `[Prompt]`. A token is only ever put in the prompt of its own room.
#[test]
fn a_minted_token_can_be_copied_inside_a_join_prompt() {
    let token = "mci1.demo-token-xyz";
    let mut dash = dashboard()
        .with_clipboard(|_| Ok(()))
        .with_room_handler(move |act| match act {
            RoomAction::CreateInviteToken { room, .. } => Ok(RoomActionOutcome::InviteToken {
                message: format!("minted #{room} token"),
                token: token.into(),
            }),
            other => Ok(RoomActionOutcome::Message(format!("ok: {other:?}"))),
        });
    dash.update_rooms(
        sample_rooms(),
        Some(("secret".into(), sample_room_messages())),
    );
    dash.set_main_tab(MainTab::Rooms);
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    dash.on_key(KeyCode::Char('t'), KeyModifiers::NONE);
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(dash.last_copied(), Some(("Invite token", token)));

    // `a` is the prompt without the token: it does not spend one.
    dash.on_key(KeyCode::Char('a'), KeyModifiers::NONE);
    let (_, plain) = dash.last_copied().unwrap();
    assert!(!plain.contains(token));

    // `T` is the prompt with it, and the token appears once, as the thing to
    // redeem.
    dash.on_key(KeyCode::Char('T'), KeyModifiers::NONE);
    let (label, text) = dash.last_copied().unwrap();
    assert_eq!(
        text,
        mentischat::prompt::agent_prompt(
            &mentischat::prompt::PromptSpec::room("http://127.0.0.1:9480", "secret", true)
                .with_token(token)
        )
    );
    assert_eq!(label, "Join prompt for #secret with token");
    assert!(text.contains(&format!("join_room with invite = \"{token}\"")));
    assert_eq!(text.matches(token).count(), 1);
    assert!(text.contains("one-time credential"));

    // Clicking `[Prompt]` on the token line does the same.
    dash.on_key(KeyCode::Char('a'), KeyModifiers::NONE);
    let buf = painted(&mut dash, 140, 34);
    let (px, py) = find(&buf, "[Prompt]");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), px + 1, py);
    let (label, text) = dash.last_copied().unwrap();
    assert_eq!(label, "Join prompt for #secret with token");
    assert!(text.contains(token));
    // Clicking the token itself still copies just the token.
    let (tx, ty) = find(&buf, token);
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), tx + 1, ty);
    assert_eq!(dash.last_copied(), Some(("Invite token", token)));

    // The token belongs to #secret: another room's prompt never carries it.
    dash.on_key(KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(dash.selected_room(), Some("lobby"));
    dash.on_key(KeyCode::Char('T'), KeyModifiers::NONE);
    let (label, text) = dash.last_copied().unwrap();
    assert_eq!(label, "Join prompt for #lobby");
    assert!(!text.contains(token));
}

/// A signed, plaintext room where `Orion` is the only admin, for the join
/// tests below; the operator (`operator`) is neither a member nor an admin.
fn join_room(name: &str, public: bool) -> OperatorRoom {
    OperatorRoom {
        system: None,
        room: name.into(),
        description: None,
        public,
        signed: true,
        encrypted: false,
        observed_mls: false,
        members: vec![OperatorMember {
            agent: "Orion".into(),
            role: Some(Role::Admin),
            fingerprint: Some("aaaa".into()),
            unread: 0,
        }],
        invited: vec![],
        banned: vec![],
        messages: 0,
        newest: 0,
        paused: false,
    }
}

/// A dashboard on the Rooms tab holding `rooms`, whose room handler records
/// every action and answers with `reply`.
fn join_dash(
    rooms: Vec<OperatorRoom>,
    reply: Result<String, String>,
) -> (Dashboard, Arc<std::sync::Mutex<Vec<RoomAction>>>) {
    let actions: Arc<std::sync::Mutex<Vec<RoomAction>>> = Arc::default();
    let recorded = actions.clone();
    let mut dash = dashboard().with_room_handler(move |act| {
        recorded.lock().unwrap().push(act);
        reply.clone().map(RoomActionOutcome::Message)
    });
    dash.update_rooms(rooms, None);
    dash.set_main_tab(MainTab::Rooms);
    (dash, actions)
}

/// An invited operator is told how to join, `J` sends `JoinRoom`, and on
/// success it shows as a member with the join hints gone.
#[test]
fn test_j_joins_an_invited_room_and_clears_the_join_hints() {
    let mut room = join_room("frostwire", false);
    room.invited = vec!["operator".into()];
    let (mut dash, actions) = join_dash(vec![room], Ok("joined #frostwire as operator".into()));

    let before = rendered(&mut dash, 140, 32);
    assert!(before.contains("press J to join"), "{before}");

    dash.on_key(KeyCode::Char('J'), KeyModifiers::NONE);
    assert_eq!(
        *actions.lock().unwrap(),
        vec![RoomAction::JoinRoom {
            room: "frostwire".into()
        }]
    );
    let after = rendered(&mut dash, 140, 32);
    assert!(after.contains("joined #frostwire as operator"), "{after}");
    assert!(!after.contains("Invited: operator"), "{after}");
    assert!(!after.contains("press J to join"), "{after}");
    assert!(after.contains("operator"), "{after}");
}

/// A public room the operator is not in can be joined with `J` too, and says so.
#[test]
fn test_j_joins_a_public_room_and_hint_mentions_it() {
    let (mut dash, actions) = join_dash(
        vec![join_room("lounge", true)],
        Ok("joined #lounge as operator".into()),
    );
    assert!(rendered(&mut dash, 140, 32).contains("press J to join"));
    dash.on_key(KeyCode::Char('J'), KeyModifiers::NONE);
    assert_eq!(actions.lock().unwrap().len(), 1);
}

/// Rooms the operator cannot join explain why and never reach the handler.
#[test]
fn test_j_explains_why_a_room_cannot_be_joined() {
    let mut paused = join_room("paused", true);
    paused.paused = true;
    let mut e2e = join_room("vault", false);
    e2e.encrypted = true;
    let mut banned = join_room("banned", true);
    banned.banned = vec![Ban {
        agent: "operator".into(),
        public_key: None,
    }];
    let private = join_room("closed", false);
    let mut member = join_room("home", true);
    member.members.push(OperatorMember {
        agent: "operator".into(),
        role: Some(Role::Participant),
        fingerprint: None,
        unread: 0,
    });
    let cases = [
        (paused, "paused: nobody can join"),
        (e2e, "end-to-end encrypted"),
        (banned, "banned from #banned"),
        (private, "not invited"),
        (member, "already a member of #home"),
    ];
    for (room, expect) in cases {
        let name = room.room.clone();
        let (mut dash, actions) = join_dash(vec![room], Ok("unused".into()));
        dash.on_key(KeyCode::Char('J'), KeyModifiers::NONE);
        let out = rendered(&mut dash, 160, 32);
        assert!(out.contains(expect), "#{name}: {out}");
        assert!(
            actions.lock().unwrap().is_empty(),
            "#{name} reached handler"
        );
    }
}

/// A join the daemon refuses shows its error and points at the web dashboard.
#[test]
fn test_failed_join_points_to_the_web_dashboard() {
    let mut room = join_room("frostwire", true);
    room.invited = vec!["operator".into()];
    let (mut dash, _) = join_dash(vec![room], Err("operator agent is unavailable".into()));
    dash.on_key(KeyCode::Char('J'), KeyModifiers::NONE);
    let out = rendered(&mut dash, 200, 32);
    assert!(out.contains("operator agent is unavailable"), "{out}");
    assert!(out.contains("web dashboard"), "{out}");
    assert!(out.contains("/dashboard"), "{out}");
}

/// `L` leaves a joined room, and refuses (without a request) in one the
/// operator is not in.
#[test]
fn test_l_leaves_a_joined_room_and_refuses_otherwise() {
    let (mut dash, actions) = join_dash(vec![join_room("lounge", true)], Ok("left #lounge".into()));
    dash.on_key(KeyCode::Char('L'), KeyModifiers::NONE);
    assert!(actions.lock().unwrap().is_empty());
    assert!(rendered(&mut dash, 140, 32).contains("Operator is not a member of #lounge"));

    let (mut dash, actions) = join_dash(sample_rooms(), Ok("left #secret".into()));
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(dash.selected_room(), Some("secret"));
    dash.on_key(KeyCode::Char('L'), KeyModifiers::NONE);
    assert_eq!(
        *actions.lock().unwrap(),
        vec![RoomAction::LeaveRoom {
            room: "secret".into()
        }]
    );
}

/// The operator accepts an admin's invitation through the real signed path.
#[tokio::test]
async fn test_join_and_leave_room_actions_run_on_a_real_bus() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let op = Operator::open(AgentName::parse("operator").unwrap(), Some(dir.path())).unwrap();
    // This bus's operator is someone else: the `Operator` below acts as a plain
    // agent, so the room rules for non-admins are what is under test.
    bus.set_operator(
        &AgentName::parse("Warden").unwrap(),
        Keypair::from_seed([77; 32]).public(),
    )
    .unwrap();
    let admin_keys = Keypair::from_seed([9; 32]);
    let admin = AgentName::parse("Orion").unwrap();
    bus.register(&admin).await.unwrap();
    bus.register_key(
        &admin,
        admin_keys.public(),
        &admin_keys.sign(&register_key_payload("Orion", &admin_keys.public())),
    )
    .await
    .unwrap();
    let room = RoomName::parse("den").unwrap();
    let sign = |counter: u64, op_body: SignedOp| SignedRequest {
        agent: admin.clone(),
        room: room.clone(),
        counter,
        signature: admin_keys.sign(&op_body.payload("den", "Orion", counter)),
        op: op_body,
    };
    bus.signed_op(sign(
        1,
        SignedOp::Create {
            description: String::new(),
            public: false,
        },
    ))
    .await
    .unwrap();

    // Not invited: refused, and the message says how to get in.
    let refused = execute_room_action(&bus, &op, RoomAction::JoinRoom { room: "den".into() })
        .await
        .unwrap_err();
    assert!(refused.contains("not invited"), "{refused}");

    let op_key = bus
        .agent_key(&AgentName::parse("operator").unwrap())
        .await
        .unwrap();
    let op_key = op_key.map(|b| b.public_key.parse().unwrap());
    bus.signed_op(sign(
        2,
        SignedOp::Invite {
            invitee: "operator".into(),
            invitee_key: op_key.expect("operator key is bound on first act"),
        },
    ))
    .await
    .unwrap();
    let joined = execute_room_action(&bus, &op, RoomAction::JoinRoom { room: "den".into() })
        .await
        .unwrap();
    assert_eq!(
        joined,
        RoomActionOutcome::Message("joined #den as operator".into())
    );
    let view = bus.operator_view().await.unwrap();
    let den = view.rooms.iter().find(|r| r.room == "den").unwrap();
    assert!(den
        .members
        .iter()
        .any(|m| m.agent.eq_ignore_ascii_case("operator")));
    assert!(den.invited.is_empty());

    execute_room_action(&bus, &op, RoomAction::LeaveRoom { room: "den".into() })
        .await
        .unwrap();
    let view = bus.operator_view().await.unwrap();
    let den = view.rooms.iter().find(|r| r.room == "den").unwrap();
    assert!(!den
        .members
        .iter()
        .any(|m| m.agent.eq_ignore_ascii_case("operator")));
}

/// The agents table says who is listening: `live` for an agent with a stream,
/// watcher or parked pull open, `away` for one with nothing open (its mail
/// waits), and `shared` for a name two sessions are fighting over, whether
/// or not it is listening right now.
#[test]
fn test_the_agents_table_says_who_is_listening() {
    use mentischat::bus::Presence;
    let mut dash = dashboard();
    let mut live = agent("Live", 2, 0);
    live.presence = Presence {
        listening: true,
        streams: 1,
        ..Presence::default()
    };
    let away = agent("Gone", 3000, 7);
    let mut shared = agent("Twin", 1, 0);
    shared.presence = Presence {
        listening: true,
        streams: 1,
        takeovers: 3,
        ..Presence::default()
    };
    dash.update(vec![], overview(0, vec![live, away, shared]));
    let out = rendered(&mut dash, 150, 30);
    let header = out
        .lines()
        .find(|l| l.contains("LAST SEEN"))
        .expect("table header");
    assert!(header.contains("STATUS"), "{header}");
    let row = |name: &str| {
        out.lines()
            .find(|l| l.contains(name))
            .unwrap_or_else(|| panic!("{name} row"))
            .to_string()
    };
    assert!(row("Live").contains("live"), "{}", row("Live"));
    assert!(row("Gone").contains("away"), "{}", row("Gone"));
    assert!(row("Twin").contains("shared"), "{}", row("Twin"));
    assert!(!row("Live").contains("shared") && !row("Live").contains("away"));
}

/// The agents table keeps wake evidence and confirmed reads apart from
/// listening: STATUS says `stream` for a stream-only agent and `watcher` for
/// one with a watcher, and READ shows the last confirmed read or a dash.
#[test]
fn test_the_agents_table_shows_wake_evidence_and_last_read() {
    use mentischat::bus::{Presence, WakeEvidence};
    let mut dash = dashboard();
    let mut s = agent("Proxy", 2, 3);
    s.presence = Presence {
        listening: true,
        streams: 1,
        wake: WakeEvidence::Stream,
        ..Presence::default()
    };
    let mut w = agent("Watched", 2, 0);
    w.presence = Presence {
        listening: true,
        watchers: 1,
        wake: WakeEvidence::Watcher,
        ..Presence::default()
    };
    w.last_read_secs_ago = Some(125);
    dash.update(vec![], overview(0, vec![s, w]));
    let out = rendered(&mut dash, 170, 30);
    let header = out
        .lines()
        .find(|l| l.contains("LAST SEEN"))
        .expect("header");
    assert!(
        header.contains("STATUS") && header.contains("READ"),
        "{header}"
    );
    let row = |n: &str| out.lines().find(|l| l.contains(n)).unwrap().to_string();
    assert!(row("Proxy").contains("stream"), "{}", row("Proxy"));
    assert!(!row("Proxy").contains("watcher"), "{}", row("Proxy"));
    assert!(row("Watched").contains("watcher"), "{}", row("Watched"));
    assert!(row("Watched").contains("2m ago"), "{}", row("Watched"));
}

/// Regression: room messages in the terminal view showed the UTC clock
/// (characters 11..19 of `created_at`), so an operator in Denver saw London
/// time. `local_clock` converts to the given zone; the view passes the system
/// zone. Unparseable text keeps the old slice fallback.
#[test]
fn room_message_clock_is_local_time_not_utc() {
    use jiff::tz::{offset, TimeZone};
    use mentischat::tui::local_clock;

    let at = "2026-12-08T15:10:05.000Z";
    assert_eq!(local_clock(at, &TimeZone::fixed(offset(-7))), "08:10:05");
    assert_eq!(local_clock(at, &TimeZone::fixed(offset(9))), "00:10:05");
    assert_eq!(local_clock(at, &TimeZone::UTC), "15:10:05");
    assert_eq!(
        local_clock("2026-12-08T15:10:05.000+02:00", &TimeZone::UTC),
        "13:10:05"
    );
    assert_eq!(
        local_clock("not a time at all!!", &TimeZone::UTC),
        "at all!!"
    );
    assert_eq!(local_clock("short", &TimeZone::UTC), "short");
}

/// Plain log lines carry a local timestamp with its UTC offset.
#[test]
fn local_timer_writes_an_offset_timestamp() {
    use tracing_subscriber::fmt::{format::Writer, time::FormatTime};

    let mut out = String::new();
    mentischat::tui::LocalTimer
        .format_time(&mut Writer::new(&mut out))
        .unwrap();
    // 2026-12-14T14:22:01.123-07:00
    assert_eq!(out.len(), 29, "{out}");
    assert!(matches!(&out[23..24], "+" | "-"), "{out}");
    assert_eq!(&out[26..27], ":", "{out}");
}

#[test]
fn participant_can_compose_without_triggering_dashboard_shortcuts() {
    let mut room = join_room("lounge", true);
    room.members.push(OperatorMember {
        agent: "Operator".into(),
        role: Some(Role::Participant),
        fingerprint: None,
        unread: 0,
    });
    let (mut dash, actions) = join_dash(vec![room], Ok("sent".into()));
    assert!(rendered(&mut dash, 120, 32).contains("Click or Tab to type"));
    for _ in 0..3 {
        dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    }
    for c in "quiet 🚀".chars() {
        assert!(!dash.on_key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert!(rendered(&mut dash, 100, 25).contains("quiet 🚀"));
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        *actions.lock().unwrap(),
        vec![RoomAction::SendMessage {
            room: "lounge".into(),
            text: "quiet 🚀".into()
        }]
    );
}

#[test]
fn mouse_composer_posts_verified_multiline_message_on_real_bus() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(
        Bus::new(&dir.path().join("bus"))
            .unwrap()
            .with_signatures_required(),
    );
    let op = Operator::open(AgentName::parse("operator").unwrap(), Some(dir.path())).unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let handle = rt.handle().clone();
    let sender = bus.clone();
    let mut dash = dashboard().with_room_handler(move |action| {
        handle.block_on(execute_room_action(&sender, &op, action))
    });
    dash.set_main_tab(MainTab::Rooms);
    dash.on_key(KeyCode::Char('n'), KeyModifiers::NONE);
    dash.on_paste("lounge Talking to agents");
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    // The daemon's own `leaders-league` is in the view too; this test is about the new room.
    let rooms: Vec<_> = rt
        .block_on(bus.operator_view())
        .unwrap()
        .rooms
        .into_iter()
        .filter(|r| r.room == "lounge")
        .collect();
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].description.as_deref(), Some("Talking to agents"));
    dash.update_rooms(rooms, None);
    let (x, y) = find(&painted(&mut dash, 140, 36), "Click or Tab to type");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    dash.on_paste("qD\r\nhello 🌎!");
    dash.on_key(KeyCode::Left, KeyModifiers::NONE);
    dash.on_key(KeyCode::Backspace, KeyModifiers::NONE);
    dash.on_paste("世界");
    let room = RoomName::parse("lounge").unwrap();
    assert!(rt
        .block_on(bus.operator_room_messages(&room, 10))
        .unwrap()
        .is_empty());
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    let messages = rt.block_on(bus.operator_room_messages(&room, 10)).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].from, "Operator");
    assert!(messages[0].verified && messages[0].signed);
    assert_eq!(messages[0].text.as_deref(), Some("qD\nhello 世界!"));
}

#[test]
fn failed_send_keeps_draft_and_refresh_cannot_redirect_it() {
    let (mut dash, actions) = join_dash(
        vec![sample_rooms()[1].clone()],
        Err("delivery failed".into()),
    );
    for _ in 0..3 {
        dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    }
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(actions.lock().unwrap().is_empty());
    dash.on_paste("private draft");
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    let screen = rendered(&mut dash, 140, 32);
    assert!(
        screen.contains("delivery failed") && screen.contains("private draft"),
        "{screen}"
    );
    let mut other = sample_rooms()[1].clone();
    other.room = "other".into();
    dash.update_rooms(vec![other], None);
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(actions.lock().unwrap().len(), 1);
    dash.on_key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(!rendered(&mut dash, 140, 32).contains("private draft"));
}

#[test]
fn blocked_rooms_never_dispatch_plaintext() {
    let mut paused = sample_rooms()[1].clone();
    paused.members[0].role = Some(Role::Participant);
    paused.paused = true;
    let mut encrypted = sample_rooms()[1].clone();
    encrypted.encrypted = true;
    let mut unsigned = sample_rooms()[1].clone();
    unsigned.signed = false;
    for room in [paused, encrypted, unsigned, sample_rooms()[0].clone()] {
        let (mut dash, actions) = join_dash(vec![room], Ok("ok".into()));
        assert!(!rendered(&mut dash, 140, 32).contains("Click or Tab to type"));
        for _ in 0..3 {
            dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
        }
        dash.on_paste("secret");
        dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
        assert!(actions.lock().unwrap().is_empty());
    }
}

#[test]
fn admin_prompts_dispatch_pause_expiring_token_and_revocation() {
    let (mut dash, actions) = join_dash(vec![sample_rooms()[1].clone()], Ok("ok".into()));
    for (key, input) in [('P', "maintenance"), ('t', "* 120"), ('X', "token-id")] {
        dash.on_key(KeyCode::Char(key), KeyModifiers::NONE);
        dash.on_paste(input);
        dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    }
    assert_eq!(
        *actions.lock().unwrap(),
        vec![
            RoomAction::PauseRoom {
                room: "secret".into(),
                reason: "maintenance".into()
            },
            RoomAction::CreateExpiringToken {
                room: "secret".into(),
                agent: None,
                expires_in_secs: 120
            },
            RoomAction::RevokeToken {
                room: "secret".into(),
                token: "token-id".into()
            },
        ]
    );
}

#[test]
fn log_filters_keep_the_paused_snapshot_and_help_consumes_shortcuts() {
    let mut dash = dashboard();
    dash.update(
        vec![
            "now WARN apples".into(),
            "now INFO Apples".into(),
            "now INFO pears".into(),
        ],
        Overview::default(),
    );
    for c in ['?', 'q', ' ', 'f', '/'] {
        assert!(!dash.on_key(KeyCode::Char(c), KeyModifiers::NONE));
    }
    dash.on_paste("APPLE");
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    dash.update(vec![], Overview::default());
    let screen = rendered(&mut dash, 140, 32);
    assert!(
        screen.contains("INFO Apples")
            && !screen.contains("pears")
            && !screen.contains("WARN apples"),
        "{screen}"
    );
}

#[test]
fn agent_details_show_registered_and_room_keys_separately() {
    let mut dash = dashboard().with_agent_key_lookup(|_| Some("roster-key".into()));
    dash.update(vec![], overview(0, vec![agent("Orion", 1, 0)]));
    dash.update_rooms(sample_rooms(), None);
    dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    let screen = rendered(&mut dash, 140, 40);
    for label in ["Agent details", "roster-key", "#lobby", "bbbb"] {
        assert!(screen.contains(label), "{screen}");
    }
}

/// The tile row leaves the gateway to the Logs pane and the web dashboard, so
/// the YOU tile keeps the name and count beside a serving gateway.
#[tokio::test]
async fn no_tile_shows_the_gateway_in_any_state() {
    use mentischat::gateway_link::{GatewayState, RetryReason};
    use std::time::SystemTime;

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(dir.path()).unwrap());
    let cfg = Arc::new(RuntimeConfig::from_env(|_| None, true));
    cfg.attach_bus(bus);
    let mut dash = Dashboard::with_config(
        Info {
            version: "9.9.9".into(),
            url: "http://127.0.0.1:9480".into(),
        },
        cfg.clone(),
    );
    dash.update(vec![], with_you("Boss", 3, vec![]));

    let addr: SocketAddr = "127.0.0.1:9482".parse().unwrap();
    for state in [
        GatewayState::Off,
        GatewayState::Starting,
        GatewayState::Serving { addr },
        GatewayState::Stopped,
        GatewayState::retrying(
            RetryReason::BindFailed,
            "bind 127.0.0.1:9482: Address already in use",
            SystemTime::now() + Duration::from_secs(20),
        ),
    ] {
        cfg.gateway().publish(state.clone());
        let out = rendered(&mut dash, 120, 40);
        assert!(!out.contains("HTTP GATEWAY"), "{state:?}: {out}");
        assert!(!out.contains("127.0.0.1:9482"), "{state:?}: {out}");
        assert!(out.contains("♛ Boss · 3 direct"), "{state:?}: {out}");
    }
}

/// While a switch takes effect the gateway may still be doing what it was:
/// the hint and the key follow what is asked for.
#[tokio::test]
async fn the_g_key_follows_what_is_asked_for_while_a_switch_takes_effect() {
    use mentischat::gateway_link::GatewayState;

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(dir.path()).unwrap());
    let cfg = Arc::new(RuntimeConfig::from_env(|_| None, true));
    cfg.attach_bus(bus);
    let mut dash = Dashboard::with_config(
        Info {
            version: "9.9.9".into(),
            url: "http://127.0.0.1:9480".into(),
        },
        cfg.clone(),
    );
    let none = KeyModifiers::NONE;
    let addr: SocketAddr = "127.0.0.1:9482".parse().unwrap();
    cfg.gateway().publish(GatewayState::Serving { addr });
    cfg.gateway().set_wanted(true).unwrap();
    let out = rendered(&mut dash, 160, 40);
    assert!(out.contains("g gateway off"), "{out}");

    // Off while a call drains: still serving, no longer wanted. The hint
    // offers On.
    dash.on_key(KeyCode::Char('g'), none);
    assert!(!cfg.gateway().wanted());
    let out = rendered(&mut dash, 160, 40);
    assert!(out.contains("g gateway on"), "{out}");

    // The next key reverses it, though the gateway still shows serving.
    dash.on_key(KeyCode::Char('g'), none);
    assert!(cfg.gateway().wanted());
    let out = rendered(&mut dash, 160, 40);
    assert!(out.contains("g gateway off"), "{out}");

    // Stopped and asked to start: the key still offers Off.
    cfg.gateway().publish(GatewayState::Stopped);
    let out = rendered(&mut dash, 160, 40);
    assert!(out.contains("g gateway off"), "{out}");
}

/// `g` switches the gateway off and on, and says why it cannot when no
/// gateway is configured; the hint names what the key does now.
#[tokio::test]
async fn the_g_key_switches_the_gateway() {
    use mentischat::gateway_link::GatewayState;

    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(dir.path()).unwrap());
    let cfg = Arc::new(RuntimeConfig::from_env(|_| None, true));
    cfg.attach_bus(bus);
    let mut dash = Dashboard::with_config(
        Info {
            version: "9.9.9".into(),
            url: "http://127.0.0.1:9480".into(),
        },
        cfg.clone(),
    );
    let none = KeyModifiers::NONE;

    // Not configured: no hint, and the key says why.
    let out = rendered(&mut dash, 160, 40);
    assert!(
        !out.contains("gateway off") && !out.contains("gateway on"),
        "{out}"
    );
    dash.on_key(KeyCode::Char('g'), none);
    let out = rendered(&mut dash, 160, 40);
    assert!(out.contains("MENTISCHAT_GATEWAY_ADDR"), "{out}");

    // Configured and serving: the key asks for off, the hint then offers on.
    let addr: SocketAddr = "127.0.0.1:9482".parse().unwrap();
    cfg.gateway().publish(GatewayState::Serving { addr });
    cfg.gateway().set_wanted(true).unwrap();
    let out = rendered(&mut dash, 160, 40);
    assert!(out.contains("g gateway off"), "{out}");
    dash.on_key(KeyCode::Char('g'), none);
    assert!(!cfg.gateway().wanted());
    cfg.gateway().publish(GatewayState::Stopped);
    let out = rendered(&mut dash, 160, 40);
    assert!(out.contains("g gateway on"), "{out}");
    dash.on_key(KeyCode::Char('g'), none);
    assert!(cfg.gateway().wanted());
}

#[test]
fn participants_follow_live_presence_without_losing_unread_counts() {
    let mut dash = dashboard();
    dash.set_main_tab(MainTab::Rooms);
    let mut room = sample_rooms()[1].clone();
    room.members[1].agent = "VegaWithAVeryLongName".into();
    dash.update_rooms(vec![room], None);
    let mut vega = agent("VegaWithAVeryLongName", 600, 0);
    for (listening, takeovers, expected) in
        [(true, 0, "live"), (false, 0, "away"), (true, 1, "shared")]
    {
        vega.presence.listening = listening;
        vega.presence.takeovers = takeovers;
        dash.update(
            vec![],
            overview(0, vec![vega.clone(), agent("Operator", 0, 0)]),
        );
        let buf = painted(&mut dash, 90, 40);
        // The list's rows are below the Members line, which marks the same name.
        let (_, members) = find(&buf, "Members: ");
        let y = (members + 1..40)
            .find(|&y| row_text(&buf, y).contains("* operator"))
            .expect("the leader's row");
        let row = row_text(&buf, y + 1);
        assert!(row.contains("(1)") && row.contains(expected), "{row}");
        assert!(row_text(&buf, y).contains("away"));
    }
}

#[test]
fn inline_room_draft_wraps_and_survives_tab_and_resize_without_inserting_newlines() {
    let (mut dash, actions) = join_dash(vec![sample_rooms()[1].clone()], Ok("sent".into()));
    let none = KeyModifiers::NONE;
    for _ in 0..3 {
        dash.on_key(KeyCode::Tab, none);
    }
    let text = format!("start{}end", "x".repeat(68));
    dash.on_paste(&text);
    let buf = painted(&mut dash, 90, 40);
    let (_, top) = find(&buf, "startxxx");
    let (_, bottom) = find(&buf, "xxxend");
    assert!(bottom > top);
    dash.on_key(KeyCode::Tab, none);
    assert_eq!(dash.focus(), Focus::Agents);
    dash.on_key(KeyCode::BackTab, KeyModifiers::SHIFT);
    assert!(rendered(&mut dash, 148, 40).contains(&text));
    dash.on_key(KeyCode::Enter, none);
    dash.on_key(KeyCode::Char('m'), none);
    dash.on_key(KeyCode::Char('j'), KeyModifiers::CONTROL);
    dash.on_paste("q?AD");
    dash.on_key(KeyCode::Enter, none);
    assert_eq!(
        *actions.lock().unwrap(),
        vec![
            RoomAction::SendMessage {
                room: "secret".into(),
                text
            },
            RoomAction::SendMessage {
                room: "secret".into(),
                text: "m\nq?AD".into()
            },
        ]
    );
}

#[test]
fn inline_room_drafts_stay_with_their_room_and_support_mouse_and_arrow_edits() {
    let first = sample_rooms()[1].clone();
    let mut second = first.clone();
    second.room = "second".into();
    let (mut dash, actions) = join_dash(vec![first, second], Ok("sent".into()));
    let none = KeyModifiers::NONE;
    let click = MouseEventKind::Down(MouseButton::Left);
    let (x, y) = find(&painted(&mut dash, 120, 40), "Click or Tab to type");
    dash.on_mouse(click, x, y);
    dash.on_paste("first line\nsecond line");
    let (x, y) = find(&painted(&mut dash, 120, 40), "second line");
    dash.on_mouse(click, x + 2, y);
    dash.on_key(KeyCode::Up, none);
    dash.on_paste("!");
    let (x, y) = find(&painted(&mut dash, 120, 40), "#second");
    dash.on_mouse(click, x, y);
    assert!(!rendered(&mut dash, 120, 40).contains("fi!rst"));
    dash.on_key(KeyCode::Up, none);
    let (x, y) = find(&painted(&mut dash, 120, 40), "fi!rst line");
    dash.on_mouse(click, x, y);
    dash.on_key(KeyCode::Enter, none);
    assert_eq!(
        *actions.lock().unwrap(),
        vec![RoomAction::SendMessage {
            room: "secret".into(),
            text: "fi!rst line\nsecond line".into()
        }]
    );
}

#[test]
fn oversized_paste_cannot_submit_a_partial_room_draft() {
    let (mut dash, actions) = join_dash(vec![sample_rooms()[1].clone()], Ok("sent".into()));
    let none = KeyModifiers::NONE;
    for _ in 0..3 {
        dash.on_key(KeyCode::Tab, none);
    }
    dash.on_paste("partial");
    dash.on_paste(&"x".repeat(mentischat::bus::MAX_BODY_BYTES));
    assert!(rendered(&mut dash, 130, 38).contains("Nothing inserted"));
    dash.on_key(KeyCode::Enter, none);
    assert!(actions.lock().unwrap().is_empty());
    dash.on_key(KeyCode::Char('u'), KeyModifiers::CONTROL);
    dash.on_paste("new draft");
    dash.on_key(KeyCode::Esc, none);
    assert!(rendered(&mut dash, 130, 38).contains("new draft"));
    dash.on_key(KeyCode::Tab, none);
    dash.on_key(KeyCode::Enter, none);
    assert_eq!(
        *actions.lock().unwrap(),
        vec![RoomAction::SendMessage {
            room: "secret".into(),
            text: "new draft".into()
        }]
    );
}

fn focus_agents(dash: &mut Dashboard) {
    while dash.focus() != Focus::Agents {
        dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    }
}

fn press(dash: &mut Dashboard, c: char) {
    assert!(!dash.on_key(KeyCode::Char(c), KeyModifiers::NONE));
}

#[test]
fn the_agents_table_lists_the_most_recently_seen_first() {
    let mut dash = dashboard();
    dash.update(
        vec![],
        overview(
            0,
            vec![
                agent("Ancient", 90_000, 0),
                agent("Fresh", 2, 0),
                agent("Middle", 600, 0),
            ],
        ),
    );
    let text = rendered(&mut dash, 120, 40);
    let at = |n: &str| text.find(n).unwrap_or_else(|| panic!("{n} in {text}"));
    assert!(at("Fresh") < at("Middle") && at("Middle") < at("Ancient"));
}

/// Rows move every second now, so the marker follows the agent: a removal
/// confirmed a moment later must not land on whoever took its row.
#[test]
fn the_marker_stays_on_its_agent_when_the_rows_move() {
    let mut dash = dashboard();
    dash.update(
        vec![],
        overview(0, vec![agent("Vega", 1, 0), agent("Orion", 50, 0)]),
    );
    focus_agents(&mut dash);
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(dash.selected_agent(), Some("Orion"));
    dash.update(
        vec![],
        overview(0, vec![agent("Vega", 60, 0), agent("Orion", 0, 0)]),
    );
    assert_eq!(dash.selected_agent(), Some("Orion"));
    // Outside the table nobody is choosing, and the top is what matters.
    dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    dash.update(
        vec![],
        overview(0, vec![agent("Vega", 0, 0), agent("Orion", 9, 0)]),
    );
    assert_eq!(dash.selected_agent(), Some("Vega"));
}

#[test]
fn removing_an_agent_asks_first_and_names_what_goes() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let mut dash = dashboard().with_agent_remover(move |name, idle| {
        seen.lock()
            .unwrap()
            .push((name.to_string(), idle.as_secs()));
        Ok(format!("removed {name}, 3 messages deleted"))
    });
    let gone = AgentOverview {
        provider: Some("anthropic".into()),
        harness_name: Some("claude_code".into()),
        model_name: Some("claude-opus".into()),
        ..agent("Orion", 7_200, 3)
    };
    let roster = overview(0, vec![agent("Vega", 1, 0), gone]);
    dash.update(vec![], roster.clone());
    focus_agents(&mut dash);
    assert!(rendered(&mut dash, 120, 40).contains("D remove"));
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);

    press(&mut dash, 'D');
    let text = rendered(&mut dash, 120, 40);
    for part in [
        "Are you sure you want to remove Orion?",
        "anthropic",
        "claude_code",
        "claude-opus",
        "2h",
        "3 messages waiting",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    // Neither Enter nor a cancel removes anything, and q does not quit.
    dash.on_key(KeyCode::Enter, KeyModifiers::NONE);
    press(&mut dash, 'q');
    press(&mut dash, 'n');
    assert!(!rendered(&mut dash, 120, 40).contains("Are you sure"));
    assert!(calls.lock().unwrap().is_empty());

    // The question is about the agent it named, even if the rows move.
    press(&mut dash, 'D');
    dash.update(
        vec![],
        overview(0, vec![agent("Zed", 0, 0), agent("Vega", 1, 0)]),
    );
    press(&mut dash, 'y');
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "Orion");
    assert!((7_199..7_230).contains(&calls[0].1), "{calls:?}");
    assert!(rendered(&mut dash, 120, 40).contains("removed Orion, 3 messages deleted"));
}

#[test]
fn the_removal_question_can_be_answered_with_the_mouse() {
    let mut dash = dashboard().with_agent_remover(|_, _| Err("Orion was just seen".into()));
    dash.update(vec![], overview(0, vec![agent("Orion", 7_200, 0)]));
    focus_agents(&mut dash);
    for (button, kept) in [("[n] Cancel", false), ("[y] Remove", true)] {
        press(&mut dash, 'D');
        let buf = painted(&mut dash, 100, 30);
        let (x, y) = (0..30)
            .find_map(|y| {
                let row = row_text(&buf, y);
                let at = row.find(button)?;
                Some((row[..at].chars().count() as u16, y))
            })
            .expect("button");
        dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x + 1, y);
        let text = rendered(&mut dash, 100, 30);
        assert!(!text.contains("Are you sure"));
        assert_eq!(text.contains("Orion was just seen"), kept);
    }
    // A tiny terminal still draws it.
    press(&mut dash, 'D');
    painted(&mut dash, 12, 4);
}

#[test]
fn a_connected_agent_is_not_offered_for_removal() {
    let mut dash = dashboard();
    let here = AgentOverview {
        presence: Presence {
            listening: true,
            ..Presence::default()
        },
        ..agent("Vega", 4_000, 0)
    };
    dash.update(vec![], overview(0, vec![here]));
    focus_agents(&mut dash);
    press(&mut dash, 'D');
    let text = rendered(&mut dash, 120, 40);
    assert!(text.contains("Vega is connected") && !text.contains("Are you sure"));
}

/// Header tiles are sized to what they show, so the dashboard address is whole
/// at a width where a fixed split cut it off.
#[test]
fn header_tiles_fit_their_content() {
    let mut dash = dashboard();
    dash.update(vec![], overview(1609, vec![agent("a", 0, 0)]));
    for width in [80, 100, 136, 200] {
        let out = rendered(&mut dash, width, 30);
        assert!(
            out.contains("http://127.0.0.1:9480/dashboard"),
            "{width}: {out}"
        );
    }
}

/// Columns are sized to their longest entry, so on a wide terminal three
/// blanks follow the longest one in every column.
#[test]
fn agent_table_columns_are_evenly_spaced() {
    let mut dash = dashboard();
    let mut a = agent("Longername", 40, 0);
    a.model_name = Some("claude-sonnet".into());
    a.harness_name = Some("claude_code".into());
    dash.update(vec![], overview(0, vec![a, agent("b", 4, 0)]));
    let out = rendered(&mut dash, 150, 30);
    let header = out
        .lines()
        .find(|l| l.contains("LAST SEEN"))
        .expect("table header");
    let expected =
        "NAME         QUEUED   READ   STATUS   MODEL           PROVIDER   HARNESS       DESCRIPTION";
    assert!(header.contains(expected), "{header}");
}

fn with_you(name: &str, direct: i64, agents: Vec<AgentOverview>) -> Overview {
    Overview {
        you: Some(OperatorSelf {
            name: name.into(),
            direct,
        }),
        ..overview(7, agents)
    }
}

/// The operator has a YOU tile after DASHBOARD, with its direct mail when there
/// is some, and a click on it opens Mail.
#[test]
fn the_you_tile_shows_direct_mail_and_opens_it() {
    let mut dash = dashboard();
    dash.update(vec![], overview(7, vec![agent("Vega", 1, 0)]));
    assert!(!rendered(&mut dash, 160, 30).contains(" YOU "));

    dash.update(vec![], with_you("Boss", 0, vec![agent("Vega", 1, 0)]));
    let screen = rendered(&mut dash, 160, 30);
    assert!(
        screen.contains("♛ Boss") && !screen.contains("direct"),
        "{screen}"
    );

    dash.update(vec![], with_you("Boss", 3, vec![agent("Vega", 1, 0)]));
    let buf = painted(&mut dash, 160, 30);
    let screen = rendered(&mut dash, 160, 30);
    assert!(screen.contains("♛ Boss · 3 direct"), "{screen}");
    let (title, row) = find(&buf, " YOU ");
    assert!(find(&buf, " DASHBOARD ").0 < title && title < find(&buf, " MESSAGES SENT ").0);

    assert!(!screen.contains("Operator mail"), "{screen}");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), title + 1, row + 1);
    let screen = rendered(&mut dash, 160, 30);
    assert!(screen.contains("Operator mail"), "{screen}");
}

/// A narrow row keeps the crown and the number, and the other tiles stay.
#[test]
fn a_narrow_row_keeps_the_crown_and_the_number() {
    let mut dash = dashboard();
    dash.update(vec![], with_you("Boss", 22, vec![]));
    let screen = rendered(&mut dash, 80, 24);
    assert!(
        screen.contains(" YOU ") && screen.contains("♛ 22"),
        "{screen}"
    );
    assert!(!screen.contains("Boss"), "{screen}");
    for title in [" DASHBOARD ", " AGENTS ", " UPTIME"] {
        assert!(screen.contains(title), "{title}: {screen}");
    }
}

/// In a room the operator is listed first as "You", is not counted, shows no
/// unread number, and is not the row the actions start on.
#[test]
fn a_room_lists_the_operator_first_as_you_and_does_not_count_it() {
    let member = |agent: &str, role, unread| OperatorMember {
        agent: agent.into(),
        role: Some(role),
        fingerprint: None,
        unread,
    };
    let mut rooms = sample_rooms();
    rooms[0].members = vec![
        member("Alpha", Role::Participant, 4),
        member("Boss", Role::Operator, 19),
    ];
    let mut dash = dashboard();
    dash.update(vec![], with_you("Boss", 0, vec![agent("Alpha", 1, 0)]));
    dash.update_rooms(rooms, None);
    dash.set_main_tab(MainTab::Rooms);
    let screen = rendered(&mut dash, 160, 40);
    assert!(screen.contains("Participants (1)"), "{screen}");
    // The row and the Members line: the crown and the name, and no asterisk.
    let you = screen.find("♛ Boss").expect(&screen);
    assert!(you < screen.find("Alpha (4)").expect(&screen), "{screen}");
    assert!(
        screen.contains("Members: ♛ Boss, Alpha") && !screen.contains("19"),
        "{screen}"
    );
    assert!(
        !screen.contains("You (") && !screen.contains("Boss*"),
        "{screen}"
    );
    assert_eq!(dash.selected_participant(), Some("Alpha"));
}

/// The crown is yours alone: a member holding the operator's role who is not
/// you, as an earlier operator's seat does, has the asterisk in both places.
#[test]
fn another_member_with_the_operators_role_has_the_asterisk_not_the_crown() {
    let member = |agent: &str, role| OperatorMember {
        agent: agent.into(),
        role: Some(role),
        fingerprint: None,
        unread: 0,
    };
    let mut rooms = sample_rooms();
    rooms.remove(0);
    rooms[0].members = vec![
        member("Former", Role::Operator),
        member("Boss", Role::Operator),
    ];
    let mut dash = dashboard();
    dash.update(vec![], with_you("Boss", 0, vec![agent("Former", 0, 0)]));
    dash.update_rooms(rooms, None);
    dash.set_main_tab(MainTab::Rooms);
    let screen = rendered(&mut dash, 160, 34);
    assert!(screen.contains("Members: ♛ Boss, * Former"), "{screen}");
    let list = &screen[screen.find("Participants (1)").expect(&screen)..];
    assert!(
        list.contains("♛ Boss") && list.contains("* Former"),
        "{screen}"
    );
    assert!(
        !list.contains("♛ Former") && !list.contains("* Boss"),
        "{screen}"
    );
}

/// A room is reported read up to its newest message once, when that message
/// is on screen: not while something covers it or the tab is elsewhere.
#[test]
fn a_room_on_screen_is_reported_read_up_to_its_newest_message() {
    let reported = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&reported);
    let mut dash = dashboard().with_room_read_handler(move |room, up_to| {
        sink.lock().unwrap().push((room.to_string(), up_to));
    });
    let messages = |newest: u64| {
        let mut all = sample_room_messages();
        all.truncate(1);
        all[0].id = newest;
        Some(("lobby".to_string(), all))
    };
    let taken = || std::mem::take(&mut *reported.lock().unwrap());

    dash.update_rooms(sample_rooms(), None);
    dash.set_main_tab(MainTab::Rooms);
    let (x, y) = find(&painted(&mut dash, 120, 34), "pub #lobby");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    // Fetched is not yet shown.
    dash.update_rooms(sample_rooms(), messages(4));
    assert_eq!(taken(), []);
    rendered(&mut dash, 120, 34);
    rendered(&mut dash, 120, 34);
    assert_eq!(taken(), [("lobby".to_string(), 4)]);

    // Help covers the transcript.
    dash.on_key(KeyCode::Char('?'), KeyModifiers::NONE);
    dash.update_rooms(sample_rooms(), messages(7));
    rendered(&mut dash, 120, 34);
    assert_eq!(taken(), []);
    dash.on_key(KeyCode::Esc, KeyModifiers::NONE);

    dash.set_main_tab(MainTab::Logs);
    rendered(&mut dash, 120, 34);
    assert_eq!(taken(), []);

    dash.set_main_tab(MainTab::Rooms);
    rendered(&mut dash, 120, 34);
    assert_eq!(taken(), [("lobby".to_string(), 7)]);
}

/// Marks stand before the names, in the list and on the Members line: your
/// crown, whatever your role, and a leader's asterisk, both the operator's
/// gold, the names white.
#[test]
fn marks_stand_before_white_names_and_only_the_marks_are_gold() {
    let gold = Color::Rgb(0xff, 0xd2, 0x4a);
    let cases = [
        ("operator", Role::Admin),
        ("operator", Role::Participant),
        ("Boss", Role::Operator),
    ];
    for (you, yours) in cases {
        let mut rooms = sample_rooms();
        rooms.remove(0);
        let room = &mut rooms[0];
        let member = |agent: &str, role| OperatorMember {
            agent: agent.into(),
            role: Some(role),
            fingerprint: None,
            unread: 0,
        };
        room.members = vec![
            member("Agy", Role::Admin),
            member(you, yours),
            member("Vega", Role::Participant),
        ];
        let mut dash = dashboard();
        dash.set_avatar_colors(ColorSupport::TrueColor);
        dash.update(vec![], with_you(you, 0, vec![agent("Agy", 1, 0)]));
        dash.update_rooms(rooms, None);
        dash.set_main_tab(MainTab::Rooms);

        // The header's crown is the same gold.
        let header = painted(&mut dash, 160, 34);
        assert_eq!(header[find(&header, &format!("♛ {you}"))].fg, gold);

        let mut seen_selected = Vec::new();
        // Tab to the participant list, then step down past every agent.
        dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
        for _ in 0..3 {
            let buf = painted(&mut dash, 160, 34);
            let (_, members_y) = find(&buf, "Members: ");
            let line = row_text(&buf, members_y);
            let marked = format!("Members: ♛ {you}, * Agy, Vega");
            assert!(line.contains(&marked), "{line}");
            assert!(!line.contains('('), "{line}");
            let column = |needle: &str| line[..line.find(needle).unwrap()].chars().count() as u16;

            // The Members line.
            for name in [you, "Agy", "Vega"] {
                let cell = &buf[(column(name), members_y)];
                assert_eq!(cell.fg, Color::White, "{name} on the Members line");
                assert!(!cell.modifier.contains(Modifier::BOLD), "{name}");
            }
            for name in [you, "Agy"] {
                assert_eq!(buf[(column(name) - 2, members_y)].fg, gold, "{name}");
            }

            // The participant list, below the Members line.
            let row = |needle: &str| {
                (members_y + 1..34)
                    .find_map(|y| {
                        let text = row_text(&buf, y);
                        text.find(needle)
                            .map(|at| (text[..at].chars().count() as u16, y))
                    })
                    .unwrap_or_else(|| panic!("no {needle:?} row"))
            };
            for (mark, name) in [("♛", you), ("*", "Agy"), (" ", "Vega")] {
                let (x, y) = row(name);
                let cell = &buf[(x, y)];
                assert_eq!(cell.fg, Color::White, "{name} in the list");
                let selected = buf[(x - 4, y)].symbol() == "›";
                assert_eq!(cell.modifier.contains(Modifier::BOLD), selected, "{name}");
                if selected {
                    seen_selected.push(name);
                }
                let badge = &buf[(x - 2, y)];
                assert_eq!(badge.symbol(), mark, "{name}");
                if mark != " " {
                    assert_eq!(badge.fg, gold, "{name}");
                }
                // Nothing follows the name.
                assert_eq!(buf[(x + name.len() as u16, y)].symbol(), " ", "{name}");
            }
            dash.on_key(KeyCode::Down, KeyModifiers::NONE);
        }
        seen_selected.sort_unstable();
        seen_selected.dedup();
        // Your own row is never the selected one.
        assert_eq!(
            seen_selected,
            ["Agy", "Vega"],
            "both agents were checked selected"
        );

        // With NO_COLOR the marks stay, in no colour.
        dash.set_avatar_colors(ColorSupport::None);
        let buf = painted(&mut dash, 160, 34);
        let (x, y) = find(&buf, &format!("Members: ♛ {you}, * Agy"));
        assert_eq!(buf[(x + "Members: ".len() as u16, y)].fg, Color::Reset);
    }
}
