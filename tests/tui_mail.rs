//! Operator mail through the terminal boundary and the signed bus.
mod common;

use common::{bind_key, fresh_bus, name};
use mentischat::bus::{MAX_BATCH, MAX_BODY_BYTES};
use mentischat::dashboard::operator::Operator;
use mentischat::signed::direct_payload;
use mentischat::tui::{execute_mail_action, MailAction, MailOutcome, MailPane};
use ratatui::{
    backend::TestBackend,
    crossterm::event::{KeyCode, KeyModifiers},
    Terminal,
};
use serde_json::json;

fn render(pane: &mut MailPane, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| pane.draw(f, f.area())).unwrap();
    let buf = terminal.backend().buffer();
    (0..h)
        .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn key(pane: &mut MailPane, code: KeyCode) -> bool {
    pane.on_key(code, KeyModifiers::NONE)
}

/// A real signed exchange checks sender bindings, reads waiting mail, and
/// preserves cursor order when the conversation outgrows one history page.
#[tokio::test]
async fn signed_mail_pages_and_replies_are_shared_with_the_operator() {
    let (_dir, bus) = fresh_bus("tui_mail");
    let op = Operator::open(name("Operator"), None).unwrap();
    bus.register(&name("Vega")).await.unwrap();
    let keys = bind_key(&bus, "Vega", 11).await;
    let send = MailAction::Send {
        to: "Vega".into(),
        body: "hello".into(),
    };
    assert!(matches!(
        execute_mail_action(&bus, &op, send).await.unwrap(),
        MailOutcome::Sent { notified: false }
    ));
    for counter in 1..=MAX_BATCH as u64 {
        let body = format!("reply {counter}");
        let sig = keys.sign(&direct_payload("Vega", "Operator", counter, &body));
        bus.send_signed(&name("Vega"), op.name(), body, counter, &sig)
            .await
            .unwrap();
    }
    let page = |before| execute_mail_action(&bus, &op, MailAction::Read { before });
    let MailOutcome::Page(latest) = page(None).await.unwrap() else {
        panic!("expected mail")
    };
    let replies = latest["messages"].as_array().unwrap();
    assert_eq!(replies.len(), MAX_BATCH as usize);
    assert!(replies
        .iter()
        .all(|m| m["verified"] == true && m["from"] == "Vega"));
    assert!(bus
        .check_inbox(op.name(), 0)
        .await
        .unwrap()
        .messages
        .is_empty());
    let cursor = latest["next"].as_i64().unwrap();
    let MailOutcome::Page(first) = page(Some(cursor)).await.unwrap() else {
        panic!("expected mail")
    };
    assert_eq!(first["messages"][0]["text"], "hello");
    assert_eq!(first["messages"][0]["verified"], true);
    assert_eq!(first["messages"][0]["to"], "Vega");
    for to in ["bad name", "Nobody"] {
        assert!(execute_mail_action(
            &bus,
            &op,
            MailAction::Send {
                to: to.into(),
                body: "x".into()
            }
        )
        .await
        .is_err());
    }
}

/// A rejected send retains the exact Unicode draft. Pasting a newline never
/// submits a message or invokes other dashboard actions.
#[test]
fn mail_composer_preserves_drafts_and_reports_delivery() {
    let mut pane = MailPane::default();
    let mut tries = 0;
    pane.set_handler(move |act| match act {
        MailAction::Read { .. } => Ok(MailOutcome::Page(json!({"agent":"Operator","messages":[]}))),
        MailAction::Send { to, body } => {
            assert_eq!(to, "Vega");
            assert_eq!(body, "qé\nsecond");
            tries += 1;
            if tries == 1 {
                Err("retry me".to_owned())
            } else {
                Ok(MailOutcome::Sent { notified: true })
            }
        }
    });
    pane.open(None);
    pane.paste("Vega");
    assert!(!key(&mut pane, KeyCode::Enter));
    key(&mut pane, KeyCode::Char('q'));
    pane.paste("é\r\nsecond!");
    key(&mut pane, KeyCode::Backspace);
    key(&mut pane, KeyCode::Enter);
    pane.refresh();
    let frame = render(&mut pane, 100, 28);
    assert!(
        frame.contains("retry me") && frame.contains("second"),
        "{frame}"
    );
    key(&mut pane, KeyCode::Enter);
    let frame = render(&mut pane, 100, 28);
    assert!(
        frame.contains("notified") && !frame.contains("second"),
        "{frame}"
    );
    assert!(key(&mut pane, KeyCode::Esc));
}

/// Pager navigates both directions and does not refresh over older pages.
/// Signature labels and terminal sanitization protect the display.
#[test]
fn pages_frozen_while_reading_are_safe_to_render() {
    let mut pane = MailPane::default();
    pane.set_handler(|action| match action {
        MailAction::Read { before: None } => Ok(MailOutcome::Page(json!({
            "messages": [{"signed":true, "verified":true, "text":"latest"}],
            "next": 7
        }))),
        MailAction::Read { before: Some(7) } => Ok(MailOutcome::Page(json!({
            "messages": [
                {"signed":true, "verified":false, "text":"old\u{1b}text\u{202e}"},
                {"signed":false, "encrypted":true, "text":"hidden"}
            ]
        }))),
        _ => panic!("unexpected dispatch"),
    });
    pane.open(Some("Vega".into()));
    let frame = render(&mut pane, 100, 28);
    assert!(frame.contains("verified") && frame.contains("latest"));
    key(&mut pane, KeyCode::PageUp);
    pane.refresh();
    let frame = render(&mut pane, 100, 28);
    for word in ["bad signature", "old?text?", "unsigned", "ciphertext"] {
        assert!(frame.contains(word), "{frame}");
    }
    assert!(!frame.contains("hidden"));
    key(&mut pane, KeyCode::PageDown);
    assert!(render(&mut pane, 100, 28).contains("latest"));
    pane.paste(&"x".repeat(MAX_BODY_BYTES + 1));
    assert!(render(&mut pane, 100, 28).contains("bytes"));
    for w in [1, 4, 15] {
        render(&mut pane, w, 4);
    }
}

/// Selecting an agent before opening mail pins the recipient, even if the
/// roster changes while a message is being composed.
#[test]
fn dashboard_pins_selected_recipient_and_routes_paste_and_escape() {
    use mentischat::bus::{AgentOverview, Overview};
    use mentischat::tui::{Dashboard, Info};
    let roster = |name: &str| Overview {
        agents: vec![AgentOverview {
            name: name.into(),
            ..Default::default()
        }],
        agents_total: 1,
        you: None,
        messages_sent: 0,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let mut dash = Dashboard::new(Info {
        version: "test".into(),
        url: "local".into(),
    })
    .with_mail_handler(move |act| match act {
        MailAction::Read { .. } => Ok(MailOutcome::Page(json!({"messages":[]}))),
        MailAction::Send { to, body } => {
            tx.send((to, body)).unwrap();
            Ok(MailOutcome::Sent { notified: false })
        }
    });
    let none = KeyModifiers::NONE;
    dash.update(vec![], roster("Vega"));
    assert!(!dash.on_key(KeyCode::Tab, none));
    assert!(!dash.on_key(KeyCode::Char('M'), KeyModifiers::SHIFT));
    dash.update(vec![], roster("Nova"));
    dash.on_paste("Hello");
    assert!(!dash.on_key(KeyCode::Char('j'), KeyModifiers::CONTROL));
    assert!(!dash.on_key(KeyCode::Char('q'), none));
    assert!(rx.try_recv().is_err());
    assert!(!dash.on_key(KeyCode::Enter, none));
    assert_eq!(rx.try_recv().unwrap(), ("Vega".into(), "Hello\nq".into()));
    assert!(!dash.on_key(KeyCode::Esc, none));
    assert!(!dash.on_key(KeyCode::Char('q'), none));
    assert!(dash.on_key(KeyCode::Char('y'), none));
}
