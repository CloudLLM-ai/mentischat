//! Live activity, privacy and retention actions from the terminal.

mod common;

use std::sync::{Arc, Mutex};

use common::{name, register, traffic_bus};
use mentischat::bus::{Activity, ActivityKind, SweepOutcome, TrafficLog};
use mentischat::tui::{execute_activity_action, ActivityAction, ActivityOutcome, ActivityPane};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use ratatui::Terminal;

fn render(pane: &mut ActivityPane, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| pane.draw(f, f.area())).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect()
}

fn key(pane: &mut ActivityPane, code: KeyCode) -> bool {
    pane.on_key(code, KeyModifiers::NONE)
}

/// The same daemon feed powers the terminal and dashboard. Polling activity
/// leaves mail unread and never returns previews under metadata-only logging.
#[tokio::test]
async fn watching_the_bus_preserves_mail_and_observe_policy() {
    let (_dir, bus) = traffic_bus(TrafficLog::Metadata);
    register(&bus, &["Alice", "Bob"]).await;
    let poll = |after| execute_activity_action(&bus, ActivityAction::Poll { after: Some(after) });
    poll(0).await.unwrap();
    bus.send(&name("Alice"), &name("Bob"), "secret".into())
        .await
        .unwrap();
    let ActivityOutcome::Feed { events, previews } = poll(0).await.unwrap() else {
        panic!("expected activity")
    };
    assert!(!previews);
    assert_eq!(events.len(), 1);
    assert!(events[0].preview.is_none());
    assert_eq!(bus.stats().await.unwrap().unread, 1);
    let after = events[0].seq;
    bus.set_traffic_log(TrafficLog::WithPreviews);
    bus.check_inbox(&name("Bob"), 0).await.unwrap();
    bus.send(&name("Bob"), &name("Alice"), "visible".into())
        .await
        .unwrap();
    let ActivityOutcome::Feed { events, previews } = poll(after).await.unwrap() else {
        panic!("expected activity")
    };
    assert!(previews);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, ActivityKind::Read);
    assert_eq!(events[1].preview.as_deref(), Some("visible"));
    assert_eq!(
        execute_activity_action(&bus, ActivityAction::Sweep)
            .await
            .unwrap(),
        ActivityOutcome::Swept(SweepOutcome::default())
    );
}

fn event(seq: u64, kind: ActivityKind) -> Activity {
    Activity {
        seq,
        kind,
        id: seq,
        at: "2026-12-15T00:24:00Z".into(),
        from: "Alice".into(),
        room: Some("Rust".into()),
        to: None,
        reader: (kind == ActivityKind::Read).then(|| "Bob".into()),
        bytes: 42,
        signed: true,
        encrypted: false,
        preview: (kind == ActivityKind::Sent).then(|| "hello\u{202e}there".into()),
    }
}

/// Filters apply to visible fields only. Pausing preserves the cursor,
/// clearing affects only the local list, and no control codes are rendered.
#[test]
fn activity_can_be_filtered_paused_and_cleared() {
    let mut pane = ActivityPane::default();
    let mut calls = 0;
    pane.set_handler(move |action| {
        let ActivityAction::Poll { after } = action else {
            panic!("unexpected sweep")
        };
        let events = match calls {
            0 => {
                assert_eq!(after, Some(0));
                vec![event(1, ActivityKind::Sent)]
            }
            1 => {
                assert_eq!(after, None);
                vec![]
            }
            2 => {
                assert_eq!(after, Some(1));
                vec![event(2, ActivityKind::Read)]
            }
            _ => {
                assert_eq!(after, Some(2));
                vec![]
            }
        };
        calls += 1;
        Ok(ActivityOutcome::Feed {
            events,
            previews: true,
        })
    });
    pane.open();
    assert!(render(&mut pane, 120, 28).contains("hello?there"));
    key(&mut pane, KeyCode::Char(' '));
    pane.refresh();
    assert!(render(&mut pane, 120, 28).contains("Paused"));
    key(&mut pane, KeyCode::Char(' '));
    assert!(render(&mut pane, 120, 28).contains("Bob"));
    key(&mut pane, KeyCode::Tab);
    assert!(!render(&mut pane, 120, 28).contains("Bob"));
    key(&mut pane, KeyCode::Tab);
    assert!(!render(&mut pane, 120, 28).contains("hello"));
    key(&mut pane, KeyCode::Tab);
    for c in "/HeLLo".chars() {
        key(&mut pane, KeyCode::Char(c));
    }
    key(&mut pane, KeyCode::Enter);
    assert!(!render(&mut pane, 120, 28).contains("Bob"));
    key(&mut pane, KeyCode::Char('v'));
    assert!(!render(&mut pane, 120, 28).contains("Alice"));
    key(&mut pane, KeyCode::Char('/'));
    pane.paste("#rUsT\r\n");
    pane.paste("reject\nthis");
    key(&mut pane, KeyCode::Enter);
    let text = render(&mut pane, 120, 28);
    assert!(text.contains("Alice") && text.contains("Bob") && !text.contains("hello"));
    key(&mut pane, KeyCode::Char('c'));
    pane.refresh();
    assert!(!render(&mut pane, 120, 28).contains("Alice"));
    render(&mut pane, 1, 1);
    assert!(key(&mut pane, KeyCode::Esc));
}

/// A sweep requires an explicit confirmation and cannot be triggered while
/// typing a filter, including a literal 'S' or 'y'.
#[test]
fn only_confirmed_sweeps_reach_the_bus() {
    let mut pane = ActivityPane::default();
    let swept = Arc::new(Mutex::new(0));
    let recorded = swept.clone();
    pane.set_handler(move |action| match action {
        ActivityAction::Poll { .. } => Ok(ActivityOutcome::Feed {
            events: vec![],
            previews: false,
        }),
        ActivityAction::Sweep => {
            *recorded.lock().unwrap() += 1;
            Ok(ActivityOutcome::Swept(SweepOutcome {
                expired_read: 2,
                discarded: 1,
                dropped_agents: vec!["X".into()],
            }))
        }
    });
    pane.open();
    for c in "/Sy".chars() {
        key(&mut pane, KeyCode::Char(c));
    }
    assert!(!key(&mut pane, KeyCode::Esc));
    key(&mut pane, KeyCode::Char('S'));
    pane.paste("y");
    assert!(render(&mut pane, 120, 28).contains("idle agents"));
    assert!(!key(&mut pane, KeyCode::Esc));
    key(&mut pane, KeyCode::Char('y'));
    assert_eq!(*swept.lock().unwrap(), 0);
    key(&mut pane, KeyCode::Char('S'));
    key(&mut pane, KeyCode::Char('y'));
    pane.refresh();
    assert_eq!(*swept.lock().unwrap(), 1);
    assert!(render(&mut pane, 120, 28).contains("2 read"));
}

/// Disabling Observe purges already displayed text even while paused, and
/// encrypted events never show preview text even if a callback supplies it.
#[test]
fn hidden_previews_stay_private_across_a_policy_change() {
    let mut pane = ActivityPane::default();
    let mut polls = 0;
    pane.set_handler(move |_| {
        polls += 1;
        let events = if polls == 1 {
            let mut encrypted = event(2, ActivityKind::Sent);
            encrypted.encrypted = true;
            encrypted.preview = Some("plaintext".into());
            vec![event(1, ActivityKind::Sent), encrypted]
        } else {
            vec![]
        };
        Ok(ActivityOutcome::Feed {
            events,
            previews: polls != 2,
        })
    });
    pane.open();
    let text = render(&mut pane, 120, 28);
    assert!(text.contains("encrypted") && !text.contains("plaintext"));
    assert!(text.contains("hello"));
    key(&mut pane, KeyCode::Char(' '));
    pane.refresh();
    assert!(!render(&mut pane, 120, 28).contains("hello"));
    key(&mut pane, KeyCode::Char(' '));
    assert!(!render(&mut pane, 120, 28).contains("hello"));
}

/// The dashboard polls only while its activity overlay is visible and does
/// not route overlay keystrokes into the log view.
#[test]
fn the_dashboard_watches_only_while_activity_is_open() {
    use mentischat::tui::{Dashboard, Info};

    let calls = Arc::new(Mutex::new(0));
    let observed = calls.clone();
    let mut dash = Dashboard::new(Info {
        version: "test".into(),
        url: "http://127.0.0.1:9480".into(),
    })
    .with_activity_handler(move |_| {
        *observed.lock().unwrap() += 1;
        Ok(ActivityOutcome::Feed {
            events: vec![],
            previews: false,
        })
    });
    dash.update(vec![], Default::default());
    assert_eq!(*calls.lock().unwrap(), 0);
    assert!(!dash.on_key(KeyCode::Char('A'), KeyModifiers::NONE));
    let opened = *calls.lock().unwrap();
    assert!(opened > 0);
    dash.update(vec![], Default::default());
    let refreshed = *calls.lock().unwrap();
    assert!(refreshed > opened);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal.draw(|f| dash.render(f)).unwrap();
    let contents: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(contents.contains("Activity"));
    assert!(!dash.on_key(KeyCode::Esc, KeyModifiers::NONE));
    dash.update(vec![], Default::default());
    assert_eq!(*calls.lock().unwrap(), refreshed);
}
