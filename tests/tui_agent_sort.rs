//! Clicking an agent-table column header sorts that column.
//!
//! Ascending (▲) is the first direction: A to Z for text, smallest first for
//! queued mail, and most recent first for LAST SEEN and READ (a missing read
//! is older than any read). A second click reverses (▼). The name breaks ties
//! and does not flip with the column. Until a header is clicked the roster
//! keeps its historical order.

use mentischat::bus::{AgentOverview, Overview, Presence, WakeEvidence};
use mentischat::tui::{Dashboard, Focus, Info};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::Terminal;

const HEIGHT: u16 = 40;

fn dashboard() -> Dashboard {
    Dashboard::new(Info {
        version: "9.9.9".into(),
        url: "http://127.0.0.1:9480".into(),
    })
}

fn overview(agents: Vec<AgentOverview>) -> Overview {
    Overview {
        agents_total: agents.len(),
        agents,
        messages_sent: 0,
        you: None,
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "one fixture row covers identity, times, and the text columns"
)]
fn agent(
    name: &str,
    seen: i64,
    queued: i64,
    read: Option<i64>,
    wake: WakeEvidence,
    listening: bool,
    model: &str,
    provider: &str,
    harness: &str,
    description: &str,
) -> AgentOverview {
    AgentOverview {
        name: name.into(),
        provider: Some(provider.into()),
        description: Some(description.into()),
        model_name: Some(model.into()),
        harness_name: Some(harness.into()),
        seen_secs_ago: seen,
        queued,
        last_read_secs_ago: read,
        presence: Presence {
            listening,
            wake,
            ..Presence::default()
        },
        ..AgentOverview::default()
    }
}

fn roster() -> Vec<AgentOverview> {
    vec![
        agent(
            "Alpha",
            100,
            0,
            None,
            WakeEvidence::Watcher,
            true,
            "zeta",
            "openai",
            "claude",
            "zzz",
        ),
        agent(
            "Bravo",
            50,
            9,
            Some(5),
            WakeEvidence::Stream,
            true,
            "alpha",
            "anthropic",
            "grok",
            "mmm",
        ),
        agent(
            "Cedar",
            10,
            5,
            Some(30),
            WakeEvidence::None,
            false,
            "mu",
            "google",
            "codex",
            "aaa",
        ),
    ]
}

fn painted(dash: &mut Dashboard, w: u16) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(w, HEIGHT)).unwrap();
    term.draw(|f| dash.render(f)).unwrap();
    term.backend().buffer().clone()
}

fn row_text(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn rendered(dash: &mut Dashboard, w: u16) -> String {
    let buf = painted(dash, w);
    (0..HEIGHT)
        .map(|y| row_text(&buf, y))
        .collect::<Vec<_>>()
        .join("\n")
}

fn find(buf: &Buffer, needle: &str) -> (u16, u16) {
    for y in 0..buf.area.height {
        let row = row_text(buf, y);
        if let Some(byte) = row.find(needle) {
            return (row[..byte].chars().count() as u16, y);
        }
    }
    panic!("missing {needle:?}");
}

fn header_line(text: &str) -> String {
    text.lines()
        .find(|line| line.contains("LAST SEEN"))
        .unwrap_or_else(|| panic!("no header in {text}"))
        .to_string()
}

/// Top-to-bottom order of the named agents in the painted table.
fn order_of(text: &str, names: &[&str]) -> Vec<String> {
    let mut found: Vec<(usize, &str)> = names
        .iter()
        .map(|name| {
            let at = text
                .find(name)
                .unwrap_or_else(|| panic!("{name} missing in {text}"));
            (at, *name)
        })
        .collect();
    found.sort_by_key(|(at, _)| *at);
    found
        .into_iter()
        .map(|(_, name)| name.to_string())
        .collect()
}

fn click(dash: &mut Dashboard, w: u16, needle: &str) -> (u16, u16) {
    let buf = painted(dash, w);
    let (x, y) = find(&buf, needle);
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    (x, y)
}

fn focus_agents(dash: &mut Dashboard) {
    while dash.focus() != Focus::Agents {
        dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    }
}

/// Columns and the order a first click (▲) then a second click (▼) must produce.
/// READ exists only when the terminal is wide enough to draw it.
fn columns(
    wide: bool,
) -> Vec<(
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
)> {
    let mut cols = vec![
        (
            "NAME",
            &["Alpha", "Bravo", "Cedar"][..],
            &["Cedar", "Bravo", "Alpha"][..],
        ),
        (
            "QUEUED",
            &["Alpha", "Cedar", "Bravo"],
            &["Bravo", "Cedar", "Alpha"],
        ),
        (
            "STATUS",
            &["Cedar", "Bravo", "Alpha"],
            &["Alpha", "Bravo", "Cedar"],
        ),
        (
            "MODEL",
            &["Bravo", "Cedar", "Alpha"],
            &["Alpha", "Cedar", "Bravo"],
        ),
        (
            "PROVIDER",
            &["Bravo", "Cedar", "Alpha"],
            &["Alpha", "Cedar", "Bravo"],
        ),
        (
            "HARNESS",
            &["Alpha", "Cedar", "Bravo"],
            &["Bravo", "Cedar", "Alpha"],
        ),
        (
            "DESCRIPTION",
            &["Cedar", "Bravo", "Alpha"],
            &["Alpha", "Bravo", "Cedar"],
        ),
        // Most recent first, then oldest first.
        (
            "LAST SEEN",
            &["Cedar", "Bravo", "Alpha"],
            &["Alpha", "Bravo", "Cedar"],
        ),
    ];
    if wide {
        // Most recent read first; a missing read sorts as never (oldest).
        cols.insert(
            2,
            (
                "READ",
                &["Bravo", "Cedar", "Alpha"],
                &["Alpha", "Cedar", "Bravo"],
            ),
        );
    }
    cols
}

#[test]
fn clicking_each_agent_header_sorts_by_it_and_a_second_click_reverses() {
    let names = ["Alpha", "Bravo", "Cedar"];
    for width in [110, 160] {
        let wide = width >= 135;
        let mut dash = dashboard();
        dash.update(vec![], overview(roster()));
        let text = rendered(&mut dash, width);
        let header = header_line(&text);
        assert!(
            !header.contains('▲') && !header.contains('▼'),
            "no arrow until a header is clicked: {header}"
        );
        assert_eq!(
            order_of(&text, &names),
            ["Cedar", "Bravo", "Alpha"],
            "default is most recently seen first at {width}"
        );
        if wide {
            assert!(header.contains("READ"), "{header}");
        } else {
            assert!(!header.contains("READ"), "{header}");
        }

        for (title, asc, desc) in columns(wide) {
            let (x, y) = if title == "NAME" {
                // The padding cell past the letters is still that column.
                let buf = painted(&mut dash, width);
                let (x, y) = find(&buf, "NAME");
                dash.on_mouse(MouseEventKind::Down(MouseButton::Left), x + 4, y);
                (x, y)
            } else {
                click(&mut dash, width, title)
            };
            let text = rendered(&mut dash, width);
            let header = header_line(&text);
            assert_eq!(order_of(&text, &names), *asc, "{title} ▲ at {width}");
            assert!(
                header.contains(&format!("{title} ▲")),
                "{title} at ({x},{y}) width {width}: {header}"
            );
            assert_eq!(header.matches('▲').count(), 1, "{header}");
            assert!(!header.contains('▼'), "{header}");

            // The arrow itself is inside the header hit rect.
            click(&mut dash, width, "▲");
            let text = rendered(&mut dash, width);
            let header = header_line(&text);
            assert_eq!(order_of(&text, &names), *desc, "{title} ▼ at {width}");
            assert!(header.contains(&format!("{title} ▼")), "{header}");
            assert_eq!(header.matches('▼').count(), 1, "{header}");
            assert!(!header.contains('▲'), "{header}");
        }
    }
}

#[test]
fn equal_column_values_break_the_tie_by_name_in_either_direction() {
    let mut dash = dashboard();
    dash.update(
        vec![],
        overview(vec![
            agent(
                "Zed",
                1,
                3,
                None,
                WakeEvidence::None,
                false,
                "m",
                "p",
                "h",
                "d",
            ),
            agent(
                "Amy",
                50,
                3,
                None,
                WakeEvidence::None,
                true,
                "m",
                "p",
                "h",
                "d",
            ),
        ]),
    );
    click(&mut dash, 120, "QUEUED");
    let text = rendered(&mut dash, 120);
    assert!(header_line(&text).contains("QUEUED ▲"), "{text}");
    assert!(
        order_of(&text, &["Amy", "Zed"]) == ["Amy", "Zed"],
        "tie breaks by name, not by who was seen: {text}"
    );
    click(&mut dash, 120, "QUEUED");
    let text = rendered(&mut dash, 120);
    assert!(header_line(&text).contains("QUEUED ▼"), "{text}");
    assert_eq!(
        order_of(&text, &["Amy", "Zed"]),
        ["Amy", "Zed"],
        "the name tie-break stays ascending: {text}"
    );
}

/// `Dashboard::update` refreshes through `show_roster`. The chosen column
/// survives that, and the marker stays on the agent when the table has focus.
#[test]
fn the_sort_survives_a_roster_refresh_and_the_marker_follows_the_agent() {
    let mut dash = dashboard();
    dash.update(vec![], overview(roster()));
    click(&mut dash, 160, "QUEUED");
    focus_agents(&mut dash);
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    dash.on_key(KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(dash.selected_agent(), Some("Bravo"));

    // Queued order becomes Bravo, Alpha, Cedar. A fresh default sort (most
    // recently seen) would be Alpha, Cedar, Bravo instead.
    dash.update(
        vec![],
        overview(vec![
            agent(
                "Alpha",
                0,
                5,
                None,
                WakeEvidence::Watcher,
                true,
                "zeta",
                "openai",
                "claude",
                "zzz",
            ),
            agent(
                "Bravo",
                900,
                0,
                Some(5),
                WakeEvidence::Stream,
                true,
                "alpha",
                "anthropic",
                "grok",
                "mmm",
            ),
            agent(
                "Cedar",
                1,
                9,
                Some(30),
                WakeEvidence::None,
                false,
                "mu",
                "google",
                "codex",
                "aaa",
            ),
        ]),
    );
    let text = rendered(&mut dash, 160);
    assert_eq!(
        order_of(&text, &["Alpha", "Bravo", "Cedar"]),
        ["Bravo", "Alpha", "Cedar"]
    );
    assert!(header_line(&text).contains("QUEUED ▲"), "{text}");
    assert_eq!(dash.selected_agent(), Some("Bravo"));

    // Outside the table the top row is what matters, still under the same sort.
    dash.on_key(KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(dash.focus(), Focus::Logs);
    dash.update(
        vec![],
        overview(vec![
            agent(
                "Alpha",
                0,
                4,
                None,
                WakeEvidence::None,
                false,
                "zeta",
                "openai",
                "claude",
                "zzz",
            ),
            agent(
                "Bravo",
                1,
                8,
                None,
                WakeEvidence::None,
                false,
                "alpha",
                "anthropic",
                "grok",
                "mmm",
            ),
            agent(
                "Cedar",
                900,
                1,
                None,
                WakeEvidence::None,
                false,
                "mu",
                "google",
                "codex",
                "aaa",
            ),
        ]),
    );
    let text = rendered(&mut dash, 160);
    assert_eq!(
        order_of(&text, &["Alpha", "Bravo", "Cedar"]),
        ["Cedar", "Alpha", "Bravo"]
    );
    assert_eq!(dash.selected_agent(), Some("Cedar"));
    assert!(header_line(&text).contains("QUEUED ▲"));
}

#[test]
fn a_click_outside_the_agent_header_does_what_it_did_before() {
    let copied = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = copied.clone();
    let mut dash = dashboard().with_clipboard(move |text| {
        sink.lock().unwrap().push(text.to_string());
        Ok(())
    });
    let mut logs = mentischat::tui::LogBuffer::new();
    use std::io::Write;
    writeln!(logs, " INFO sortable-log-marker").unwrap();
    dash.update(logs.lines(), overview(roster()));
    click(&mut dash, 120, "NAME");
    let before = rendered(&mut dash, 120);
    assert_eq!(
        order_of(&before, &["Alpha", "Bravo", "Cedar"]),
        ["Alpha", "Bravo", "Cedar"]
    );

    // A data row is not a header.
    click(&mut dash, 120, "Bravo");
    // The gap before the next header is not a header either.
    let buf = painted(&mut dash, 120);
    let (qx, qy) = find(&buf, "QUEUED");
    assert_eq!(buf[(qx - 1, qy)].symbol(), " ");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), qx - 1, qy);
    // Right-click and the scroll wheel do not change the column.
    let (nx, ny) = find(&buf, "NAME");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Right), nx, ny);
    dash.on_mouse(MouseEventKind::ScrollDown, nx, ny);
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), 0, 0);

    let text = rendered(&mut dash, 120);
    assert_eq!(
        order_of(&text, &["Alpha", "Bravo", "Cedar"]),
        ["Alpha", "Bravo", "Cedar"]
    );
    assert!(header_line(&text).contains("NAME ▲"), "{text}");
    assert_eq!(dash.last_copied(), None);
    assert!(!dash.log_popup_open());

    // The dashboard tile still copies, and a log row still opens.
    let buf = painted(&mut dash, 120);
    let (dx, dy) = find(&buf, "http://127.0.0.1:9480/dashboard");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), dx, dy);
    assert_eq!(
        dash.last_copied(),
        Some(("Dashboard URL", "http://127.0.0.1:9480/dashboard"))
    );
    let buf = painted(&mut dash, 120);
    let (lx, ly) = find(&buf, "sortable-log-marker");
    dash.on_mouse(MouseEventKind::Down(MouseButton::Left), lx, ly);
    assert!(dash.log_popup_open());
    // The popup covers the table. Closing it is what a click outside used to
    // do, and the sort is still the one the header click chose.
    assert!(!dash.on_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!dash.log_popup_open());
    let text = rendered(&mut dash, 120);
    assert!(header_line(&text).contains("NAME ▲"), "{text}");
    assert_eq!(
        order_of(&text, &["Alpha", "Bravo", "Cedar"]),
        ["Alpha", "Bravo", "Cedar"]
    );
    assert_eq!(
        copied.lock().unwrap().as_slice(),
        ["http://127.0.0.1:9480/dashboard"]
    );
}
