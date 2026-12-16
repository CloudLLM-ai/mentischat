//! The agents table's order, and removing an agent that is gone.
use std::cmp::Reverse;
use std::time::{Duration, Instant};

use ratatui::{
    crossterm::event::KeyCode,
    layout::{Alignment, Rect},
    style::Color,
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame,
};

use super::{ago, bold, format_name_version, plain, rect_contains, secondary, Dashboard, Focus};
use crate::bus::{AgentOverview, AgentRemoval, Bus, Overview};
use crate::names::AgentName;

/// Removes the named agent if it has been away for at least this long, and
/// says what happened.
pub(super) type AgentRemover = Box<dyn FnMut(&str, Duration) -> Result<String, String> + Send>;

/// The open "are you sure" question. It keeps the agent it was asked about,
/// so a roster that moves underneath cannot change the answer's target.
pub(super) struct Removal {
    agent: AgentOverview,
    asked: Instant,
    yes: Rect,
    no: Rect,
}

/// Remove an agent the operator confirmed, unless it is back.
///
/// `idle` is how long the operator was told it had been away.
///
/// # Errors
///
/// Why nothing was removed, in words for the operator.
pub async fn execute_agent_removal(
    bus: &Bus,
    name: &str,
    idle: Duration,
) -> Result<String, String> {
    let agent = AgentName::parse(name).map_err(|e| e.to_string())?;
    match bus.remove_absent_agent(&agent, idle).await {
        Ok(AgentRemoval::Removed(out)) => Ok(format!(
            "removed {}, {} deleted",
            out.agent,
            messages(out.discarded)
        )),
        Ok(AgentRemoval::Connected) => Err(format!("{name} is connected, so it was kept")),
        Ok(AgentRemoval::SeenSince) => Err(format!("{name} was just seen, so it was kept")),
        Ok(AgentRemoval::Resident) => Err(format!("{name} is this daemon's own agent")),
        Err(e) => Err(e.to_string()),
    }
}

fn messages(n: i64) -> String {
    format!("{n} message{}", if n == 1 { "" } else { "s" })
}

impl Dashboard {
    /// Attach what removes an agent from the roster.
    #[must_use]
    pub fn with_agent_remover(
        mut self,
        remover: impl FnMut(&str, Duration) -> Result<String, String> + Send + 'static,
    ) -> Self {
        self.agent_remover = Some(Box::new(remover));
        self
    }

    /// The agent the table's marker is on.
    pub fn selected_agent(&self) -> Option<&str> {
        let i = self.table.selected()?;
        self.overview.agents.get(i).map(|a| a.name.as_str())
    }

    /// Show `overview` with the most recently seen agents first. While the
    /// operator is in the table the marker stays on the agent it was on, not
    /// on its row; otherwise the table stays at the top.
    pub(super) fn show_roster(&mut self, mut overview: Overview) {
        overview.agents.sort_by_cached_key(|a| {
            (
                a.seen_secs_ago,
                Reverse(a.presence.listening),
                a.name.to_ascii_lowercase(),
            )
        });
        let row = self.table.selected().unwrap_or(0);
        let followed = (self.focus == Focus::Agents)
            .then(|| self.selected_agent())
            .flatten()
            .map(|name| {
                overview
                    .agents
                    .iter()
                    .position(|a| a.name.eq_ignore_ascii_case(name))
                    .unwrap_or(row)
            })
            .unwrap_or(0);
        self.overview = overview;
        self.table.select(Some(
            followed.min(self.overview.agents.len().saturating_sub(1)),
        ));
    }

    /// Ask before removing the selected agent.
    pub(super) fn ask_removal(&mut self) {
        let selected = self.table.selected();
        let Some(agent) = selected.and_then(|i| self.overview.agents.get(i)) else {
            return;
        };
        self.agent_status = None;
        if agent.presence.listening {
            self.agent_status = Some((
                false,
                format!(
                    "{} is connected: only a gone agent can be removed",
                    agent.name
                ),
            ));
            return;
        }
        self.removal = Some(Removal {
            agent: agent.clone(),
            asked: Instant::now(),
            yes: Rect::default(),
            no: Rect::default(),
        });
    }

    pub(super) fn answer_removal(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('y' | 'Y') => self.remove_confirmed(),
            KeyCode::Char('n' | 'N') | KeyCode::Esc => self.removal = None,
            _ => {}
        }
    }

    pub(super) fn click_removal(&mut self, column: u16, row: u16) {
        let Some(ask) = &self.removal else { return };
        if rect_contains(ask.yes, column, row) {
            self.remove_confirmed();
        } else if rect_contains(ask.no, column, row) {
            self.removal = None;
        }
    }

    fn remove_confirmed(&mut self) {
        let Some(ask) = self.removal.take() else {
            return;
        };
        // The roster counts whole seconds, so allow it one.
        let idle = Duration::from_secs(ask.agent.seen_secs_ago.max(0) as u64)
            .saturating_add(ask.asked.elapsed())
            .saturating_sub(Duration::from_secs(1));
        let result = match self.agent_remover.as_mut() {
            Some(remove) => remove(&ask.agent.name, idle),
            None => Err("removing agents is unavailable here".into()),
        };
        self.agent_status = Some(match result {
            Ok(done) => {
                self.overview.agents.retain(|a| a.name != ask.agent.name);
                self.overview.agents_total = self.overview.agents_total.saturating_sub(1);
                let last = self.overview.agents.len().saturating_sub(1);
                let row = self.table.selected().unwrap_or(0);
                self.table.select(Some(row.min(last)));
                (true, done)
            }
            Err(why) => (false, why),
        });
    }

    pub(super) fn draw_removal(&mut self, f: &mut Frame) {
        let Some(ask) = &mut self.removal else { return };
        let a = &ask.agent;
        let or_dash = |t: Option<&str>| plain(t.unwrap_or("—"));
        let field = |label: &'static str, value: String| {
            Line::from(vec![
                Span::styled(format!("  {label:<10}"), secondary()),
                Span::raw(value),
            ])
        };
        let harness = format_name_version(&a.harness_name, &a.harness_version);
        let model = format_name_version(&a.model_name, &a.model_version);
        let text = vec![
            Line::from(format!(
                "Are you sure you want to remove {}?",
                plain(&a.name)
            )),
            Line::default(),
            field("Provider", or_dash(a.provider.as_deref())),
            field("Harness", or_dash(harness.as_deref())),
            field("Model", or_dash(model.as_deref())),
            field("Last seen", ago(a.seen_secs_ago)),
            field("Inbox", format!("{} waiting", messages(a.queued))),
            Line::default(),
            Line::from(
                "Its direct messages are deleted and it leaves its rooms. A name with a key \
                 stays reserved for that key, so its owner can come back.",
            ),
        ];
        let screen = f.area();
        let width = 66.min(screen.width);
        let height = 14.min(screen.height);
        let area = Rect::new(
            screen.x + (screen.width - width) / 2,
            screen.y + (screen.height - height) / 2,
            width,
            height,
        );
        let block = Block::bordered()
            .title(" Remove agent ")
            .border_style(bold(Color::Red));
        let inner = block.inner(area);
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(text).wrap(Wrap { trim: false }).block(block),
            area,
        );
        ask.yes = Rect::default();
        ask.no = Rect::default();
        if inner.height == 0 {
            return;
        }
        let (yes, no) = (" [y] Remove ", " [n] Cancel ");
        let y = inner.y + inner.height - 1;
        let half = inner.width / 2;
        ask.yes = Rect::new(inner.x, y, half, 1);
        ask.no = Rect::new(inner.x + half, y, inner.width - half, 1);
        f.render_widget(
            Paragraph::new(Span::styled(yes, bold(Color::Red))).alignment(Alignment::Center),
            ask.yes,
        );
        f.render_widget(
            Paragraph::new(Span::styled(no, bold(Color::White))).alignment(Alignment::Center),
            ask.no,
        );
    }
}
