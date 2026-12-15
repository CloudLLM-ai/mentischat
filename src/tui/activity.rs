//! Terminal access to the daemon's bounded traffic feed and expiry sweep.

use std::collections::VecDeque;

use ratatui::{
    crossterm::event::{KeyCode, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::Color,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
    Frame,
};

use super::{bold, centered_popup, panel, plain, short_clock};
use crate::bus::{Activity, ActivityKind, Bus, SweepOutcome, TrafficLog, ACTIVITY_CAPACITY};

/// Requests made from the activity overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityAction {
    /// Fetch the next page or keep recording while the view is paused.
    Poll {
        /// Last event shown, or `None` to keep recording without fetching.
        after: Option<u64>,
    },
    /// Explicitly confirmed expiry sweep under the current retention policy.
    Sweep,
}

/// A reply from the daemon for the terminal operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivityOutcome {
    /// New traffic, oldest first. Reading activity never consumes mail.
    Feed {
        /// At most one full ring of sends and reads.
        events: Vec<Activity>,
        /// Whether the terminal may display message previews.
        previews: bool,
    },
    /// What the manual expiry sweep removed.
    Swept(SweepOutcome),
}

/// Read traffic or run the same expiry sweep as the web dashboard.
///
/// # Errors
///
/// Returns the bus error if it cannot perform the requested sweep.
pub async fn execute_activity_action(
    bus: &Bus,
    action: ActivityAction,
) -> Result<ActivityOutcome, String> {
    match action {
        ActivityAction::Poll { after } => {
            let mut events = match after {
                Some(seq) => bus.activity(seq, ACTIVITY_CAPACITY).0,
                None => {
                    bus.watch_activity();
                    Vec::new()
                }
            };
            let previews = bus.traffic_log() == TrafficLog::WithPreviews;
            if !previews {
                for event in &mut events {
                    event.preview = None;
                }
            }
            Ok(ActivityOutcome::Feed { events, previews })
        }
        ActivityAction::Sweep => bus
            .sweep()
            .await
            .map(ActivityOutcome::Swept)
            .map_err(|e| e.to_string()),
    }
}

const FILTER_BYTES: usize = 256;

type Handler = Box<dyn FnMut(ActivityAction) -> Result<ActivityOutcome, String> + Send>;

#[derive(Default)]
enum Mode {
    #[default]
    Browse,
    Filter(String),
    ConfirmSweep,
}

/// Live operator view of recent sends and reads, newest first.
#[derive(Default)]
pub struct ActivityPane {
    handler: Option<Handler>,
    events: VecDeque<Activity>,
    after: u64,
    paused: bool,
    previews_allowed: bool,
    hide_previews: bool,
    filter: String,
    kind: Option<ActivityKind>,
    offset: usize,
    page: usize,
    mode: Mode,
    status: Option<String>,
}

impl ActivityPane {
    /// Attach the daemon callbacks to this terminal.
    pub fn set_handler(
        &mut self,
        handler: impl FnMut(ActivityAction) -> Result<ActivityOutcome, String> + Send + 'static,
    ) {
        self.handler = Some(Box::new(handler));
    }

    /// Resume traffic collection and show the newest matching events.
    pub fn open(&mut self) {
        self.mode = Mode::Browse;
        self.status = None;
        self.offset = 0;
        self.paused = false;
        self.refresh();
    }

    /// Poll only while the pane is open. Paused views keep recording on
    /// the daemon without moving the local cursor.
    pub fn refresh(&mut self) {
        self.dispatch(ActivityAction::Poll {
            after: (!self.paused).then_some(self.after),
        });
    }

    fn dispatch(&mut self, action: ActivityAction) {
        let Some(handler) = &mut self.handler else {
            self.status = Some("Activity unavailable".into());
            return;
        };
        match handler(action) {
            Ok(ActivityOutcome::Feed { events, previews }) => {
                if !previews {
                    for event in &mut self.events {
                        event.preview = None;
                    }
                }
                self.previews_allowed = previews;
                for event in events {
                    if event.seq <= self.after {
                        continue;
                    }
                    self.after = event.seq;
                    if self.events.len() == ACTIVITY_CAPACITY {
                        self.events.pop_front();
                    }
                    self.events.push_back(event);
                }
            }
            Ok(ActivityOutcome::Swept(result)) => {
                self.status = Some(format!(
                    "Expired {} read · dropped {} idle agents · discarded {} messages",
                    result.expired_read,
                    result.dropped_agents.len(),
                    result.discarded,
                ));
            }
            Err(error) => {
                // Fail closed if the current preview policy is unavailable.
                if matches!(action, ActivityAction::Poll { .. }) {
                    self.previews_allowed = false;
                }
                self.status = Some(plain(&error));
            }
        }
    }

    /// Append a bracketed paste to an active filter only. Pasted keystrokes
    /// cannot open or confirm the expiry sweep.
    pub fn paste(&mut self, text: &str) {
        if let Mode::Filter(input) = &mut self.mode {
            let text = text.trim_end_matches(['\r', '\n']);
            if input.len().saturating_add(text.len()) <= FILTER_BYTES
                && !text.chars().any(char::is_control)
            {
                input.push_str(text);
            }
        }
    }

    /// Handle input within the overlay. Returns true when it should close.
    pub fn on_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        if mods.contains(KeyModifiers::CONTROL) {
            return code == KeyCode::Char('c');
        }
        match &mut self.mode {
            Mode::ConfirmSweep => {
                self.mode = Mode::Browse;
                if matches!(code, KeyCode::Char('y' | 'Y')) {
                    self.dispatch(ActivityAction::Sweep);
                }
            }
            Mode::Filter(input) => match code {
                KeyCode::Esc => self.mode = Mode::Browse,
                KeyCode::Enter => {
                    self.filter = input.trim().to_string();
                    self.mode = Mode::Browse;
                }
                KeyCode::Char(c)
                    if !c.is_control() && input.len() + c.len_utf8() <= FILTER_BYTES =>
                {
                    input.push(c)
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                _ => {}
            },
            Mode::Browse => {
                self.status = None;
                match code {
                    KeyCode::Esc | KeyCode::Char('q') => return true,
                    KeyCode::Char('/') => {
                        self.mode = Mode::Filter(String::new());
                        self.offset = 0;
                    }
                    KeyCode::Char('S') => self.mode = Mode::ConfirmSweep,
                    KeyCode::Char('v') => self.hide_previews = !self.hide_previews,
                    KeyCode::Char(' ') => {
                        self.paused = !self.paused;
                        if !self.paused {
                            self.refresh();
                        }
                    }
                    KeyCode::Tab => {
                        self.offset = 0;
                        self.kind = match self.kind {
                            None => Some(ActivityKind::Sent),
                            Some(ActivityKind::Sent) => Some(ActivityKind::Read),
                            Some(ActivityKind::Read) => None,
                        };
                    }
                    KeyCode::Char('c') => {
                        self.events.clear();
                        self.offset = 0;
                    }
                    KeyCode::Up => self.offset = self.offset.saturating_sub(1),
                    KeyCode::Down => self.offset = self.offset.saturating_add(1),
                    KeyCode::PageUp => self.offset = self.offset.saturating_sub(self.page),
                    KeyCode::PageDown => self.offset = self.offset.saturating_add(self.page),
                    KeyCode::Home => self.offset = 0,
                    KeyCode::End => self.offset = self.events.len(),
                    _ => {}
                }
            }
        }
        false
    }

    fn preview<'a>(&self, event: &'a Activity) -> Option<&'a str> {
        if self.previews_allowed && !self.hide_previews && !event.encrypted {
            event.preview.as_deref()
        } else {
            None
        }
    }

    fn matches(&self, event: &Activity, filter: &str) -> bool {
        if self.kind.is_some_and(|kind| event.kind != kind) {
            return false;
        }
        if filter.is_empty() {
            return true;
        }
        let room = event.room.as_ref().map(|r| format!("#{r}"));
        let partial = filter.chars().nth(1).is_some();
        [
            Some(event.from.as_str()),
            event.to.as_deref(),
            event.reader.as_deref(),
            room.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|v| v.eq_ignore_ascii_case(filter) || partial && v.to_lowercase().contains(filter))
            || partial
                && self
                    .preview(event)
                    .is_some_and(|text| text.to_lowercase().contains(filter))
    }

    fn row(&self, event: &Activity) -> Line<'static> {
        let dest = match &event.room {
            Some(room) => format!("#{}", plain(room)),
            None => plain(event.to.as_deref().unwrap_or_default()),
        };
        let from = plain(&event.from);
        let (kind, color, route) = match event.kind {
            ActivityKind::Sent => ("sent", Color::Cyan, format!("{from} → {dest}")),
            ActivityKind::Read => {
                let by = plain(event.reader.as_deref().unwrap_or_default());
                let route = if event.room.is_some() {
                    format!("{by} ← {from} in {dest}")
                } else {
                    format!("{by} ← {from}")
                };
                ("read", Color::Green, route)
            }
        };
        let badge = if event.encrypted {
            " encrypted"
        } else if !event.signed {
            " unsigned"
        } else {
            ""
        };
        Line::from(vec![
            Span::raw(format!("{} ", plain(&short_clock(&event.at)))),
            Span::styled(kind, bold(color)),
            Span::raw(format!(
                " {route} · #{} · {} B{badge}  ",
                event.id, event.bytes
            )),
            Span::raw(plain(self.preview(event).unwrap_or_default())),
        ])
    }

    /// Paint the feed over the main view, clipping long lines to the terminal.
    pub fn draw(&mut self, f: &mut Frame, area: Rect) {
        let area = centered_popup(area);
        let mode = if self.paused { "Paused" } else { "Live" };
        let kind = match self.kind {
            Some(ActivityKind::Sent) => "Sent",
            Some(ActivityKind::Read) => "Read",
            None => "All",
        };
        let preview = if !self.previews_allowed {
            "Previews disabled"
        } else if self.hide_previews {
            "Text hidden"
        } else {
            "Previews on"
        };
        let block = panel(true).title(format!(" Activity · {mode} · {kind} · {preview} "));
        let inner = block.inner(area);
        f.render_widget(Clear, area);
        f.render_widget(block, area);
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(inner);
        let filter = match &self.mode {
            Mode::Filter(input) => input.as_str(),
            _ => self.filter.as_str(),
        };
        let needle = filter.trim().to_lowercase();
        let matching: Vec<_> = self
            .events
            .iter()
            .rev()
            .filter(|e| self.matches(e, &needle))
            .collect();
        self.page = usize::from(body.height);
        self.offset = self.offset.min(matching.len().saturating_sub(self.page));
        let lines: Vec<_> = matching
            .iter()
            .skip(self.offset)
            .take(self.page)
            .map(|event| self.row(event))
            .collect();
        let filter = match self.mode {
            Mode::Filter(_) => format!("{}█", plain(filter)),
            _ if filter.is_empty() => "all".into(),
            _ => plain(filter),
        };
        f.render_widget(
            Paragraph::new(format!("{} events · Filter: {}", matching.len(), filter)),
            header,
        );
        if lines.is_empty() {
            f.render_widget(Paragraph::new("No matching traffic yet."), body);
        } else {
            f.render_widget(Paragraph::new(lines), body);
        }
        let hint = match &self.mode {
            Mode::ConfirmSweep => "Delete expired mail, idle agents and their mail? y yes · Esc no",
            Mode::Filter(_) => "Enter apply · Esc cancel · empty clears",
            Mode::Browse => self
                .status
                .as_deref()
                .unwrap_or("/ filter  Tab kind  Space pause  v text  c clear  S sweep  Esc"),
        };
        f.render_widget(
            Paragraph::new(Span::styled(hint, bold(Color::Yellow))),
            footer,
        );
    }
}
