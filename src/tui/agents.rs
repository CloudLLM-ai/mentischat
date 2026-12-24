//! The agents table's order, and removing an agent that is gone.
//!
//! Until a header is clicked the roster keeps its historical order: most
//! recently seen, then agents that are listening, then name. A click sorts by
//! that column ascending; a second click on the same header flips the
//! direction. Ascending puts the most recent agent first for last-seen and
//! last-read (a missing read is older than any read), A to Z for text, and
//! the smallest queue first. The name breaks ties and stays A to Z either way.
use std::cmp::{Ordering, Reverse};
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

/// One agent-table column a header click can sort.
///
/// See the module docs for which direction the first click uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AgentColumn {
    /// Seconds since the agent was last seen.
    Seen,
    /// Roster name.
    Name,
    /// Messages waiting.
    Queued,
    /// Seconds since the agent last took mail.
    Read,
    /// The status word drawn in the STATUS cell.
    Status,
    /// Model name and version, as the cell shows them.
    Model,
    /// Provider.
    Provider,
    /// Harness name and version, as the cell shows them.
    Harness,
    /// What the agent said it does.
    Description,
}

/// Ascending or descending. The header arrow is ▲ or ▼.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SortDir {
    /// ▲. Most recent first for time columns.
    Asc,
    /// ▼. The opposite of [`Asc`](Self::Asc).
    Desc,
}

impl SortDir {
    fn flipped(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }

    fn arrow(self) -> &'static str {
        match self {
            Self::Asc => "▲",
            Self::Desc => "▼",
        }
    }
}

/// The column a header click chose, and which way it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct AgentSort {
    column: AgentColumn,
    dir: SortDir,
}

fn cmp_text(a: &str, b: &str) -> Ordering {
    a.to_ascii_lowercase()
        .cmp(&b.to_ascii_lowercase())
        .then_with(|| a.cmp(b))
}

fn cmp_name(a: &AgentOverview, b: &AgentOverview) -> Ordering {
    cmp_text(&a.name, &b.name)
}

/// Age of the last read. An agent that has not read is older than any read.
fn read_age(agent: &AgentOverview) -> i64 {
    agent.last_read_secs_ago.unwrap_or(i64::MAX)
}

fn model_text(agent: &AgentOverview) -> String {
    super::format_name_version(&agent.model_name, &agent.model_version).unwrap_or_default()
}

fn harness_text(agent: &AgentOverview) -> String {
    super::format_name_version(&agent.harness_name, &agent.harness_version).unwrap_or_default()
}

fn column_ord(a: &AgentOverview, b: &AgentOverview, column: AgentColumn) -> Ordering {
    match column {
        AgentColumn::Seen => a.seen_secs_ago.cmp(&b.seen_secs_ago),
        AgentColumn::Name => cmp_name(a, b),
        AgentColumn::Queued => a.queued.cmp(&b.queued),
        AgentColumn::Read => read_age(a).cmp(&read_age(b)),
        AgentColumn::Status => {
            super::status_label(&a.presence).cmp(super::status_label(&b.presence))
        }
        AgentColumn::Model => cmp_text(&model_text(a), &model_text(b)),
        AgentColumn::Provider => cmp_text(
            a.provider.as_deref().unwrap_or(""),
            b.provider.as_deref().unwrap_or(""),
        ),
        AgentColumn::Harness => cmp_text(&harness_text(a), &harness_text(b)),
        AgentColumn::Description => cmp_text(
            a.description.as_deref().unwrap_or(""),
            b.description.as_deref().unwrap_or(""),
        ),
    }
}

fn sort_roster(agents: &mut [AgentOverview], sort: Option<AgentSort>) {
    match sort {
        // Historical order: most recently seen, then who is listening, then name.
        None => agents.sort_by_cached_key(|a| {
            (
                a.seen_secs_ago,
                Reverse(a.presence.listening),
                a.name.to_ascii_lowercase(),
            )
        }),
        Some(AgentSort { column, dir }) => agents.sort_by(|a, b| {
            let primary = column_ord(a, b, column);
            let primary = match dir {
                SortDir::Asc => primary,
                SortDir::Desc => primary.reverse(),
            };
            // The name tie-break does not flip when the column does.
            primary.then_with(|| cmp_name(a, b))
        }),
    }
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

    /// Show `overview` in the operator's chosen column order, or the
    /// historical order when no header has been clicked. While the operator
    /// is in the table the marker stays on the agent it was on, not on its
    /// row; otherwise the table stays at the top.
    pub(super) fn show_roster(&mut self, mut overview: Overview) {
        sort_roster(&mut overview.agents, self.agent_sort);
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

    /// Header text for `column`: the title, plus ▲ or ▼ when it is the active sort.
    pub(super) fn agent_header_label(&self, column: AgentColumn, title: &str) -> String {
        match self.agent_sort {
            Some(sort) if sort.column == column => format!("{title} {}", sort.dir.arrow()),
            _ => title.to_string(),
        }
    }

    /// The column whose header cell contains `(column, row)`, from the last draw.
    pub(super) fn agent_header_at(&self, column: u16, row: u16) -> Option<AgentColumn> {
        self.agent_header_hits
            .iter()
            .find_map(|(kind, rect)| super::rect_contains(*rect, column, row).then_some(*kind))
    }

    /// Sort by `column`. The first click on a column is ascending; a click on
    /// the column that is already sorted flips the direction. The marker
    /// follows the selected agent the same way a roster refresh does.
    pub(super) fn click_agent_header(&mut self, column: AgentColumn) {
        self.agent_sort = Some(match self.agent_sort {
            Some(current) if current.column == column => AgentSort {
                column,
                dir: current.dir.flipped(),
            },
            _ => AgentSort {
                column,
                dir: SortDir::Asc,
            },
        });
        let overview = self.overview.clone();
        self.show_roster(overview);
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
