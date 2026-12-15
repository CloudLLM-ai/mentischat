//! Direct mail as the daemon's operator. The web and terminal views share the
//! same signing key, read cursor and per-sender signature verification.

use ratatui::{
    crossterm::event::{KeyCode, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::Clear,
    Frame,
};
use serde_json::Value;

use super::{bold, centered_popup, panel, plain, secondary, short_clock};
use crate::bus::{Bus, MAX_BODY_BYTES};
use crate::dashboard::{operator::Operator, operator_mail};
use crate::names::{AgentName, MAX_NAME_LEN};

/// A request from the direct mail overlay.
#[derive(Clone, PartialEq, Eq)]
pub enum MailAction {
    /// Collect waiting mail and read a page of direct history.
    Read {
        /// The preceding page's continuation cursor, or `None` for the latest.
        before: Option<i64>,
    },
    /// Sign and send one direct message.
    Send {
        /// The recipient's roster name.
        to: String,
        /// The exact message to sign.
        body: String,
    },
}

/// The result of a successful operator mail request.
pub enum MailOutcome {
    /// The same verified history page as `/dashboard/api/mail`.
    Page(Value),
    /// The daemon accepted a message.
    Sent {
        /// A listener was present. This does not imply that the mail was read.
        notified: bool,
    },
}

/// Execute an action using the same identity and verification as the dashboard.
/// Reading marks waiting mail as read. Only call it while viewing mail.
///
/// # Errors
///
/// Reports recipient validation, registration and delivery failures to the operator.
pub async fn execute_mail_action(
    bus: &Bus,
    operator: &Operator,
    action: MailAction,
) -> Result<MailOutcome, String> {
    match action {
        MailAction::Read { before } => operator_mail(bus, operator, before)
            .await
            .map(MailOutcome::Page)
            .map_err(|e| e.to_string()),
        MailAction::Send { to, body } => {
            let name = AgentName::parse(&to).map_err(|e| e.to_string())?;
            operator
                .direct(bus, &name, &body)
                .await
                .map(|r| MailOutcome::Sent {
                    notified: r.notified.unwrap_or(false),
                })
                .map_err(|e| e.to_string())
        }
    }
}

type MailHandler = Box<dyn FnMut(MailAction) -> Result<MailOutcome, String> + Send>;

/// Keyboard-driven mail overlay. Install a handler before opening it.
#[derive(Default)]
pub struct MailPane {
    handler: Option<MailHandler>,
    to: String,
    body: String,
    editing_body: bool,
    page: Value,
    // Store cursors only. The displayed page is fetched afresh when going back.
    cursors: Vec<i64>,
    scroll: usize,
    status: Option<(bool, String)>,
    read_error: Option<String>,
}

impl MailPane {
    /// Set the callback for reading and sending mail.
    pub fn set_handler(
        &mut self,
        handler: impl FnMut(MailAction) -> Result<MailOutcome, String> + Send + 'static,
    ) {
        self.handler = Some(Box::new(handler));
    }

    /// Start at the newest page, optionally addressing a selected agent.
    pub fn open(&mut self, to: Option<String>) {
        self.clear();
        self.to = to.unwrap_or_default();
        self.editing_body = !self.to.is_empty();
        self.refresh();
    }

    fn clear(&mut self) {
        *self = Self {
            handler: self.handler.take(),
            ..Self::default()
        };
    }

    fn dispatch(&mut self, action: MailAction) -> Result<MailOutcome, String> {
        let handler = self
            .handler
            .as_mut()
            .ok_or("Operator mail is unavailable")?;
        handler(action)
    }

    /// Refresh live mail while following the newest page. Reading older
    /// messages pauses polling so incoming mail cannot displace them.
    pub fn refresh(&mut self) {
        if self.cursors.is_empty() && self.scroll == 0 {
            self.load(None);
        }
    }

    fn load(&mut self, before: Option<i64>) -> bool {
        match self.dispatch(MailAction::Read { before }) {
            Ok(MailOutcome::Page(page)) => {
                self.page = page;
                self.scroll = 0;
                self.read_error = None;
                true
            }
            Err(e) => {
                self.read_error = Some(e);
                false
            }
            Ok(MailOutcome::Sent { .. }) => false,
        }
    }

    fn older(&mut self) {
        if let Some(next) = self.page["next"].as_i64() {
            if self.load(Some(next)) {
                self.cursors.push(next);
            }
        }
    }

    fn newer(&mut self) {
        if let Some(cursor) = self.cursors.pop() {
            if !self.load(self.cursors.last().copied()) {
                self.cursors.push(cursor);
            }
        }
    }

    fn send(&mut self) {
        let to = self.to.trim().to_owned();
        if let Err(error) = AgentName::parse(&to) {
            self.editing_body = false;
            self.status = Some((false, error.to_string()));
            return;
        }
        if self.body.trim().is_empty() {
            self.status = Some((false, "Enter a message".to_owned()));
            return;
        }
        let action = MailAction::Send {
            to: to.clone(),
            body: self.body.clone(),
        };
        match self.dispatch(action) {
            Ok(MailOutcome::Sent { notified }) => {
                let delivery = if notified {
                    "listener notified"
                } else {
                    "queued"
                };
                self.status = Some((true, format!("Sent to {to} · {delivery}")));
                self.body.clear();
                self.cursors.clear();
                self.scroll = 0;
                self.refresh();
            }
            Err(e) => self.status = Some((false, e)),
            Ok(MailOutcome::Page(_)) => {}
        }
    }

    fn field(&mut self) -> &mut String {
        if self.editing_body {
            &mut self.body
        } else {
            &mut self.to
        }
    }

    /// Paste text as a single edit. A newline in pasted text never sends mail.
    /// An oversized paste is rejected rather than silently truncated.
    pub fn paste(&mut self, text: &str) {
        let max = if self.editing_body {
            MAX_BODY_BYTES
        } else {
            MAX_NAME_LEN
        };
        if text.len() > max.saturating_sub(self.field().len()) {
            self.status = Some((false, format!("Limit: {max} bytes")));
            return;
        }
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if !self.editing_body && text.contains('\n') {
            self.status = Some((false, "Enter one recipient".to_owned()));
            return;
        }
        self.field().push_str(&text);
        self.status = None;
    }

    /// Handle one key. Returns true on Escape to dismiss the overlay.
    pub fn on_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        match code {
            KeyCode::Esc => {
                self.clear();
                return true;
            }
            KeyCode::Tab | KeyCode::BackTab => self.editing_body = !self.editing_body,
            KeyCode::Enter if !self.editing_body => self.editing_body = true,
            KeyCode::Enter if mods.contains(KeyModifiers::SHIFT) => self.paste("\n"),
            KeyCode::Char('j') if self.editing_body && mods.contains(KeyModifiers::CONTROL) => {
                self.paste("\n");
            }
            KeyCode::Enter => self.send(),
            KeyCode::Up => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageUp => self.older(),
            KeyCode::PageDown => self.newer(),
            KeyCode::End => {
                self.cursors.clear();
                self.scroll = 0;
                self.refresh();
            }
            KeyCode::Backspace => {
                self.field().pop();
                self.status = None;
            }
            KeyCode::Char(c)
                if !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !c.is_control() =>
            {
                self.paste(c.encode_utf8(&mut [0; 4]))
            }
            _ => {}
        }
        false
    }

    /// Render a centered mail overlay, following the latest messages at the bottom.
    pub fn draw(&mut self, f: &mut Frame, area: Rect) {
        let area = centered_popup(area);
        f.render_widget(Clear, area);
        let agent = plain(self.page["agent"].as_str().unwrap_or("Operator"));
        let page = self.cursors.len() + 1;
        let block = panel(true).title(format!(" Direct mail · {agent} · page {page} "));
        let inner = block.inner(area);
        f.render_widget(block, area);
        let [log, recipient, message, feedback, help] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        self.draw_history(f, log);
        draw_field(f, recipient, "To", &self.to, !self.editing_body);
        draw_field(f, message, "Message", &self.body, self.editing_body);
        let mut note = Line::default();
        if let Some((ok, text)) = &self.status {
            note.push_span(Span::styled(
                plain(text),
                bold(if *ok { Color::Green } else { Color::Red }),
            ));
        }
        if let Some(error) = &self.read_error {
            if self.status.is_some() {
                note.push_span(" · ");
            }
            note.push_span(Span::styled(
                format!("Read failed: {}", plain(error)),
                bold(Color::Red),
            ));
        }
        if note.spans.is_empty() {
            note.push_span(Span::styled(
                "↑↓ scroll · PgUp/PgDn pages · End live",
                secondary(),
            ));
        }
        f.render_widget(note, feedback);
        let hint = "Tab field · Enter send · Ctrl+J newline · Esc close";
        f.render_widget(Span::styled(hint, secondary()), help);
    }

    fn draw_history(&mut self, f: &mut Frame, area: Rect) {
        let mut lines = Vec::new();
        if let Some(messages) = self.page["messages"].as_array() {
            for m in messages {
                lines.push(header(m));
                let body = if m["encrypted"] == true {
                    "ciphertext"
                } else {
                    m["text"].as_str().unwrap_or_default()
                };
                for line in body.split('\n') {
                    wrap_line(&mut lines, &plain(line), usize::from(area.width));
                }
            }
        }
        if lines.is_empty() {
            lines.push(Line::styled("No direct mail yet", secondary()));
        }
        let height = usize::from(area.height);
        self.scroll = self.scroll.min(lines.len().saturating_sub(height));
        let end = lines.len() - self.scroll;
        for (line, row) in lines[end.saturating_sub(height)..end]
            .iter()
            .zip(area.rows())
        {
            f.render_widget(line, row);
        }
    }
}

fn header(m: &Value) -> Line<'static> {
    let (flag, color) = if m["signed"] != true {
        ("unsigned", Color::Red)
    } else if m["verified"] == true {
        ("verified", Color::Green)
    } else {
        ("bad signature", Color::Red)
    };
    let field = |name: &str| m[name].as_str().unwrap_or_default();
    Line::from(vec![
        Span::styled(format!("[{flag}] "), bold(color)),
        Span::styled(
            format!("{} → {} ", plain(field("from")), plain(field("to"))),
            bold(Color::Cyan),
        ),
        Span::styled(plain(&short_clock(field("createdAt"))), secondary()),
    ])
}

// Split by terminal cells, keeping multi-codepoint graphemes together. Count
// the rendered rows so Up/Down can reach either end of a long message.
fn wrap_line(out: &mut Vec<Line<'static>>, text: &str, width: usize) {
    let mut row = String::new();
    let mut used = 0;
    for g in Span::raw(text).styled_graphemes(Style::default()) {
        let cells = Span::raw(g.symbol).width();
        if used + cells > width && !row.is_empty() {
            out.push(Line::from(std::mem::take(&mut row)));
            used = 0;
        }
        row.push_str(g.symbol);
        used += cells;
    }
    out.push(Line::from(row));
}

fn draw_field(f: &mut Frame, area: Rect, label: &str, value: &str, active: bool) {
    let prefix = format!("{label}: ");
    let text = plain(&value.replace('\n', "↵"));
    let cursor = if active { "▏" } else { "" };
    let available = usize::from(area.width).saturating_sub(prefix.len() + usize::from(active));
    let span = Span::raw(text.as_str());
    let mut width = span.width();
    let mut start = 0;
    for g in span.styled_graphemes(Style::default()) {
        if width <= available {
            break;
        }
        width = width.saturating_sub(Span::raw(g.symbol).width());
        start += g.symbol.len();
    }
    let label_style = if active {
        bold(Color::Yellow)
    } else {
        secondary()
    };
    f.render_widget(
        Line::from(vec![
            Span::styled(prefix, label_style),
            Span::raw(&text[start..]),
            Span::styled(cursor, label_style),
        ]),
        area,
    );
}
