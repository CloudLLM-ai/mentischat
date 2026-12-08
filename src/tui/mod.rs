//! Live terminal view for the daemon: banner and server info on top, then a
//! log pane and the agent roster.
//!
//! The daemon shows this only when started from a terminal; under launchd, a
//! pipe, or with `MENTISCHAT_PLAIN=1` it logs plain lines instead. It reads
//! the mailbox through [`crate::bus::Bus::overview`] and never writes to it.
//! Log lines carry names, ids and byte counts, including a line for each
//! message sent and read with the start of each unsigned body; with
//! `MENTISCHAT_OBSERVE=0` the bodies are left out.
//!
//! Colors come from the terminal's own palette so the view reads on dark and
//! light backgrounds.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ratatui::{
    crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind},
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Cell, Clear, HighlightSpacing, Paragraph, Row, Scrollbar,
        ScrollbarOrientation, ScrollbarState, Table, TableState, Wrap,
    },
    Frame,
};

use crate::bus::Overview;
use crate::config::{ApplyMode, EnvEntry, EnvKey, RuntimeConfig, ValueKind};

mod banner;
mod log_buffer;
mod painter;
mod terminal;

pub use log_buffer::LogBuffer;
pub use painter::{run, run_with_config};
pub use terminal::{run_guarded, scoped_panic_hook, PanicHook};

use banner::{banner_width, BANNER_ROWS, CHAT_PART, MENTIS_PART, TITLE};

pub(super) fn elapsed_clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Replaces control characters so client-supplied text cannot inject terminal
/// escapes.
pub(super) fn plain(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// Static facts shown in the banner.
pub struct Info {
    /// Crate version, shown top right of the banner.
    pub version: String,
    /// Listen URL, for example `http://127.0.0.1:9480`.
    pub url: String,
    /// Data directory (where `snapshot.json` goes under `MENTISCHAT_PERSIST=1`),
    /// shown bottom right.
    pub data_path: String,
}

impl Info {
    /// Web dashboard URL derived from [`url`](Self::url).
    pub fn dashboard_url(&self) -> String {
        format!("{}/dashboard", self.url.trim_end_matches('/'))
    }
}

fn ago(secs: i64) -> String {
    let s = secs.max(0) as u64;
    match s {
        0..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86_399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

/// Which pane the arrow keys scroll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The log pane; scrolling moves through history (newest on top).
    Logs,
    /// The agent table; scrolling moves the row highlight.
    Agents,
    /// The collapsible environment-variable panel.
    Env,
}

/// Colors come from the terminal's own 8-color palette, never a fixed-palette
/// index or RGB value, so the view stays readable on dark and light themes.
/// The selected agent row: bold text and a yellow marker, with no background,
/// so no row is ever filled with a bright bar.
const HIGHLIGHT: Style = Style::new().add_modifier(Modifier::BOLD);

/// Drawn before the selected row while the agents pane has focus; the same
/// width of blanks otherwise, so the columns do not move when focus changes.
const MARKER: &str = "› ";
const NO_MARKER: &str = "  ";

fn bold(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

/// A rounded panel: dark gray at rest, bold yellow while it has focus.
fn panel(focused: bool) -> Block<'static> {
    let border = if focused {
        bold(Color::Yellow)
    } else {
        Style::new().fg(Color::DarkGray)
    };
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border)
}

fn secondary() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn log_style(line: &str) -> Style {
    let level = line.split_whitespace().nth(1).unwrap_or("");
    match level {
        "ERROR" => Style::new().fg(Color::Red),
        "WARN" => Style::new().fg(Color::Yellow),
        _ => secondary(),
    }
}

fn scrollbar() -> Scrollbar<'static> {
    Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(Some("↑"))
        .end_symbol(Some("↓"))
}

/// How long a copy highlight and center-bottom toast stay on screen.
const COPY_TOAST_TTL: Duration = Duration::from_secs(3);

/// Width of the VARIABLE column in the Environment table (plus 2-col marker).
const ENV_VAR_COL_END: u16 = 30;

/// Callback invoked when the user clicks a copyable value in the TUI.
pub type ClipboardSink = Box<dyn FnMut(&str) -> Result<(), String> + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum CopyTarget {
    DashboardUrl,
    ListenUrl,
    DataPath,
    EnvKey(EnvKey),
    EnvValue(EnvKey),
    LogPopup,
}

#[derive(Debug, Clone)]
struct CopyFeedback {
    target: CopyTarget,
    label: String,
    value: String,
    error: Option<String>,
    at: Instant,
}

#[derive(Debug, Clone)]
struct EnvEditor {
    key: EnvKey,
    input: String,
    secret: bool,
}

#[derive(Debug, Clone)]
struct LogPopup {
    text: String,
    scroll: u16,
}

/// The screen state: what to draw and which pane has focus. It owns no I/O,
/// so it can be driven by [`run`] on a real terminal or rendered into a test
/// backend.
///
/// # Examples
///
/// ```
/// use mentischat::tui::{Dashboard, Info};
/// use ratatui::{backend::TestBackend, Terminal};
///
/// let mut dash = Dashboard::new(Info {
///     version: "0.1.0".into(),
///     url: "http://127.0.0.1:9480".into(),
///     data_path: "/tmp/mentischat".into(),
/// });
/// let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
/// term.draw(|f| dash.render(f)).unwrap();
/// ```
pub struct Dashboard {
    info: Info,
    started: Instant,
    logs: Vec<String>,
    overview: Overview,
    focus: Focus,
    /// Lines scrolled down from the newest log line at the top; 0 follows top.
    log_scroll: usize,
    /// Last rendered inner rectangle of the Logs pane, for mouse click lookup.
    logs_inner: Rect,
    /// Last rendered clickable rectangles for banner and tile values.
    dashboard_url_rect: Rect,
    data_path_rect: Rect,
    listen_url_rect: Rect,
    /// Last rendered Environment table rectangle and top-row offset.
    env_table_area: Rect,
    env_table_offset: usize,
    /// Full log entry popup opened by clicking a log row or pressing Enter.
    log_popup: Option<LogPopup>,
    /// Last rendered outer/inner/button rectangles of the log popup.
    popup_area: Option<Rect>,
    popup_inner_rect: Rect,
    popup_copy_rect: Rect,
    popup_close_rect: Rect,
    /// Optional host clipboard sink (wired by `painter`; tests leave `None` or inject a spy).
    clipboard: Option<ClipboardSink>,
    /// Most recent copy highlight and center-bottom toast notification.
    copy_feedback: Option<CopyFeedback>,
    table: TableState,
    config: Arc<RuntimeConfig>,
    show_env: bool,
    env_table: TableState,
    env_edit: Option<EnvEditor>,
    env_status: Option<(bool, String)>,
}

impl Dashboard {
    /// A view with no logs or agents yet, focused on the log pane, using a
    /// default [`RuntimeConfig`].
    pub fn new(info: Info) -> Self {
        Self::with_config(info, Arc::new(RuntimeConfig::from_env(|_| None, true)))
    }

    /// A view backed by `config` so environment changes take effect live or
    /// stage a daemon restart.
    pub fn with_config(info: Info, config: Arc<RuntimeConfig>) -> Self {
        let mut env_table = TableState::default();
        env_table.select(Some(0));
        Self {
            info,
            started: Instant::now(),
            logs: Vec::new(),
            overview: Overview::default(),
            focus: Focus::Logs,
            log_scroll: 0,
            logs_inner: Rect::default(),
            dashboard_url_rect: Rect::default(),
            data_path_rect: Rect::default(),
            listen_url_rect: Rect::default(),
            env_table_area: Rect::default(),
            env_table_offset: 0,
            log_popup: None,
            popup_area: None,
            popup_inner_rect: Rect::default(),
            popup_copy_rect: Rect::default(),
            popup_close_rect: Rect::default(),
            clipboard: None,
            copy_feedback: None,
            table: TableState::default(),
            config,
            show_env: false,
            env_table,
            env_edit: None,
            env_status: None,
        }
    }

    /// Attach a clipboard sink called whenever the user clicks a copyable
    /// value.
    #[must_use]
    pub fn with_clipboard(
        mut self,
        sink: impl FnMut(&str) -> Result<(), String> + Send + 'static,
    ) -> Self {
        self.clipboard = Some(Box::new(sink));
        self
    }

    /// Label and value of the last successful click-to-copy action, if any.
    pub fn last_copied(&self) -> Option<(&str, &str)> {
        self.copy_feedback
            .as_ref()
            .filter(|fb| fb.error.is_none())
            .map(|fb| (fb.label.as_str(), fb.value.as_str()))
    }

    /// Whether the environment-variables panel is currently visible.
    pub fn env_visible(&self) -> bool {
        self.show_env
    }

    /// Whether the full log-entry popup is currently open.
    pub fn log_popup_open(&self) -> bool {
        self.log_popup.is_some()
    }

    /// Replaces the displayed logs, roster and sent-message count, keeping the
    /// selected row in range.
    pub fn update(&mut self, logs: Vec<String>, overview: Overview) {
        self.logs = logs;
        self.overview = overview;
        let sel = self.table.selected().unwrap_or(0);
        self.table
            .select(Some(sel.min(self.overview.agents.len().saturating_sub(1))));
    }

    /// The pane the arrow keys currently scroll.
    pub fn focus(&self) -> Focus {
        self.focus
    }

    /// Draws one frame. Layout adapts to the terminal size: the block-letter
    /// banner needs 31 rows and enough width, otherwise a one-line title is
    /// used.
    pub fn render(&mut self, f: &mut Frame) {
        let big = f.area().height >= 31 && f.area().width >= banner_width() + 4;
        if self.show_env {
            let [banner, tiles, logs, agents, env, footer] = Layout::vertical([
                Constraint::Length(if big { BANNER_ROWS as u16 + 2 } else { 3 }),
                Constraint::Length(3),
                Constraint::Fill(2),
                Constraint::Fill(1),
                Constraint::Fill(3),
                Constraint::Length(1),
            ])
            .areas(f.area());
            self.draw_banner(f, banner, big);
            self.draw_tiles(f, tiles);
            self.draw_logs(f, logs);
            self.draw_agents(f, agents);
            self.draw_env(f, env);
            self.draw_hints(f, footer);
        } else {
            let [banner, tiles, logs, agents, footer] = Layout::vertical([
                Constraint::Length(if big { BANNER_ROWS as u16 + 2 } else { 3 }),
                Constraint::Length(3),
                Constraint::Fill(3),
                Constraint::Fill(2),
                Constraint::Length(1),
            ])
            .areas(f.area());
            self.draw_banner(f, banner, big);
            self.draw_tiles(f, tiles);
            self.draw_logs(f, logs);
            self.draw_agents(f, agents);
            self.env_table_area = Rect::default();
            self.draw_hints(f, footer);
        }
        if self.log_popup.is_some() {
            self.draw_log_popup(f, f.area());
        } else {
            self.popup_area = None;
            self.popup_inner_rect = Rect::default();
            self.popup_copy_rect = Rect::default();
            self.popup_close_rect = Rect::default();
        }
        self.draw_copy_toast(f, f.area());
    }

    fn is_copy_selected(&self, target: &CopyTarget) -> bool {
        self.copy_feedback.as_ref().is_some_and(|fb| {
            fb.error.is_none() && fb.at.elapsed() < COPY_TOAST_TTL && &fb.target == target
        })
    }

    fn copy_value(&mut self, target: CopyTarget, label: impl Into<String>, value: String) {
        let label = label.into();
        let error = match self.clipboard.as_mut() {
            Some(sink) => sink(&value).err(),
            None => None,
        };
        self.copy_feedback = Some(CopyFeedback {
            target,
            label,
            value,
            error,
            at: Instant::now(),
        });
    }

    fn draw_banner(&mut self, f: &mut Frame, area: Rect, big: bool) {
        let lines: Vec<Line> = if big {
            MENTIS_PART
                .iter()
                .zip(CHAT_PART)
                .map(|(mentis, chat)| {
                    Line::from(vec![
                        Span::styled(*mentis, Style::new().fg(Color::Green)),
                        Span::styled(chat, Style::new().fg(Color::Cyan)),
                    ])
                })
                .collect()
        } else {
            let spaced = |word: &str| word.chars().map(String::from).collect::<Vec<_>>().join(" ");
            let (mentis, chat) = TITLE.split_once(' ').unwrap_or((TITLE, ""));
            vec![Line::from(vec![
                Span::styled(spaced(mentis), bold(Color::Green)),
                Span::raw("   "),
                Span::styled(spaced(chat), bold(Color::Cyan)),
            ])]
        };
        let dash_url = self.info.dashboard_url();
        let dash_style = if self.is_copy_selected(&CopyTarget::DashboardUrl) {
            bold(Color::Cyan).add_modifier(Modifier::REVERSED)
        } else {
            bold(Color::Cyan)
        };
        let path_style = if self.is_copy_selected(&CopyTarget::DataPath) {
            Style::new()
                .fg(Color::White)
                .add_modifier(Modifier::REVERSED)
        } else {
            secondary()
        };

        let bottom_y = area.y.saturating_add(area.height.saturating_sub(1));
        let inner_w = area.width.saturating_sub(2);
        let dash_prefix = " Dashboard: ";
        let dash_text_w = (dash_prefix.chars().count() + dash_url.chars().count() + 1) as u16;
        let dash_w = dash_text_w.min(inner_w);
        self.dashboard_url_rect = if area.height > 0 && dash_w > 0 {
            Rect::new(area.x.saturating_add(1), bottom_y, dash_w, 1)
        } else {
            Rect::default()
        };

        let path_text_w = (self.info.data_path.chars().count() + 2) as u16;
        let path_w = path_text_w.min(inner_w);
        let path_x = area
            .x
            .saturating_add(area.width.saturating_sub(1))
            .saturating_sub(path_w);
        let dash_end = self
            .dashboard_url_rect
            .x
            .saturating_add(self.dashboard_url_rect.width);
        self.data_path_rect = if area.height > 0 && path_w > 0 && path_x >= dash_end {
            Rect::new(path_x, bottom_y, path_w, 1)
        } else {
            Rect::default()
        };

        let block = panel(false)
            .title_top(
                Line::from(Span::styled(
                    format!(" v{} ", self.info.version),
                    Style::new().add_modifier(Modifier::BOLD),
                ))
                .right_aligned(),
            )
            .title_bottom(
                Line::from(vec![
                    Span::styled(dash_prefix, secondary()),
                    Span::styled(format!("{dash_url} "), dash_style),
                ])
                .left_aligned(),
            )
            .title_bottom(
                Line::from(Span::styled(
                    format!(" {} ", self.info.data_path),
                    path_style,
                ))
                .right_aligned(),
            );
        f.render_widget(
            Paragraph::new(lines)
                .alignment(Alignment::Center)
                .block(block),
            area,
        );
    }

    fn draw_tiles(&mut self, f: &mut Frame, area: Rect) {
        let tiles = [
            ("LISTEN", self.info.url.clone()),
            ("MESSAGES SENT", self.overview.messages_sent.to_string()),
            ("AGENTS", self.overview.agents_total.to_string()),
            ("UPTIME", elapsed_clock(self.started.elapsed())),
        ];
        let areas: [Rect; 4] = Layout::horizontal([
            Constraint::Fill(5),
            Constraint::Fill(4),
            Constraint::Fill(3),
            Constraint::Fill(3),
        ])
        .areas(area);
        self.listen_url_rect = areas[0];
        let listen_style = if self.is_copy_selected(&CopyTarget::ListenUrl) {
            Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::new().add_modifier(Modifier::BOLD)
        };
        for ((label, value), area) in tiles.into_iter().zip(areas) {
            let value = if label == "LISTEN" {
                Line::from(vec![
                    Span::styled("● ", bold(Color::Green)),
                    Span::styled(value, listen_style),
                ])
            } else {
                Line::from(Span::styled(
                    value,
                    Style::new().add_modifier(Modifier::BOLD),
                ))
            };
            f.render_widget(
                Paragraph::new(value)
                    .alignment(Alignment::Center)
                    .block(panel(false).title(format!(" {label} "))),
                area,
            );
        }
    }

    fn draw_logs(&mut self, f: &mut Frame, area: Rect) {
        let title = if self.log_scroll == 0 {
            " Logs ".to_string()
        } else {
            format!(" Logs (scrolled {}) ", self.log_scroll)
        };
        let block = panel(self.focus == Focus::Logs).title(title);
        let inner = block.inner(area);
        self.logs_inner = inner;
        let height = inner.height as usize;
        let total = self.logs.len();
        let max_scroll = total.saturating_sub(height);
        self.log_scroll = self.log_scroll.min(max_scroll);
        let lines: Vec<Line> = self
            .logs
            .iter()
            .rev()
            .skip(self.log_scroll)
            .take(height)
            .map(|l| Line::from(Span::styled(l.clone(), log_style(l))))
            .collect();
        f.render_widget(Paragraph::new(lines).block(block), area);
        if total > height {
            let mut bar = ScrollbarState::new(max_scroll).position(self.log_scroll);
            f.render_stateful_widget(scrollbar(), area, &mut bar);
        }
    }

    fn draw_agents(&mut self, f: &mut Frame, area: Rect) {
        let count = self.overview.agents.len();
        let block =
            panel(self.focus == Focus::Agents).title(format!(" Registered agents ({count}) "));
        if count == 0 {
            let msg =
                Paragraph::new(Span::styled("no agents registered yet", secondary())).block(block);
            f.render_widget(msg, area);
            return;
        }
        // One row of the inner area is the header.
        let visible = block.inner(area).height.saturating_sub(1) as usize;
        let rows = self.overview.agents.iter().map(|a| {
            let queued = if a.queued > 0 {
                Span::styled(a.queued.to_string(), Style::new().fg(Color::Yellow))
            } else {
                Span::styled("0", secondary())
            };
            let or_dash = |text: &Option<String>| {
                text.as_deref()
                    .map_or_else(|| Span::styled("—", secondary()), |t| Span::raw(plain(t)))
            };
            Row::new([
                Cell::from(plain(&a.name)),
                Cell::from(or_dash(&a.provider)),
                Cell::from(ago(a.seen_secs_ago)),
                Cell::from(queued),
                Cell::from(or_dash(&a.description)),
            ])
        });
        let header = Row::new(["NAME", "PROVIDER", "LAST SEEN", "QUEUED", "DESCRIPTION"])
            .style(bold(Color::Yellow));
        let table = Table::new(
            rows,
            [
                Constraint::Length(24),
                Constraint::Length(16),
                Constraint::Length(12),
                Constraint::Length(8),
                Constraint::Fill(1),
            ],
        )
        .header(header)
        .block(block)
        .highlight_spacing(HighlightSpacing::Always);
        let table = if self.focus == Focus::Agents {
            table
                .row_highlight_style(HIGHLIGHT)
                .highlight_symbol(Line::styled(MARKER, bold(Color::Yellow)))
        } else {
            table.highlight_symbol(NO_MARKER)
        };
        f.render_stateful_widget(table, area, &mut self.table);
        if count > visible {
            let mut bar = ScrollbarState::new(count - visible)
                .position(self.table.selected().unwrap_or(0).min(count - visible));
            f.render_stateful_widget(scrollbar(), area, &mut bar);
        }
    }

    fn draw_env(&mut self, f: &mut Frame, area: Rect) {
        let entries = self.config.entries();
        let needs_restart = self.config.needs_restart();
        let title = if needs_restart {
            " Environment (restart pending — press R to restart) ".to_string()
        } else {
            " Environment (MENTISCHAT_*) ".to_string()
        };
        let block = panel(self.focus == Focus::Env).title(title);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height == 0 || inner.width == 0 {
            return;
        }
        let [legend_area, table_area, status_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(inner);

        let legend = Line::from(vec![
            Span::styled("● live", bold(Color::Green)),
            Span::styled(" takes effect immediately   ", secondary()),
            Span::styled("● restart", bold(Color::Cyan)),
            Span::styled(" requires restart   ", secondary()),
            Span::styled("● restart*", bold(Color::Yellow)),
            Span::styled(" changed (restart pending)", secondary()),
        ]);
        f.render_widget(Paragraph::new(legend), legend_area);

        let count = entries.len();
        let selected = self
            .env_table
            .selected()
            .unwrap_or(0)
            .min(count.saturating_sub(1));
        self.env_table.select(Some(selected));

        let rows = entries.iter().enumerate().map(|(idx, entry)| {
            let key_enum = EnvKey::ALL.get(idx).copied();
            let style = env_row_style(entry);
            let key_style =
                if key_enum.is_some_and(|k| self.is_copy_selected(&CopyTarget::EnvKey(k))) {
                    style.add_modifier(Modifier::REVERSED)
                } else {
                    style
                };
            let val_selected =
                key_enum.is_some_and(|k| self.is_copy_selected(&CopyTarget::EnvValue(k)));
            let mode_label = match (entry.apply_mode, entry.pending_restart) {
                (ApplyMode::Live, _) => "live",
                (ApplyMode::Restart, false) => "restart",
                (ApplyMode::Restart, true) => "restart*",
            };
            let value_span = match &entry.current {
                Some(v) => Span::styled(
                    plain(v),
                    if val_selected {
                        style.add_modifier(Modifier::REVERSED)
                    } else {
                        style
                    },
                ),
                None => Span::styled(
                    "(default)",
                    if val_selected {
                        secondary().add_modifier(Modifier::REVERSED)
                    } else {
                        secondary()
                    },
                ),
            };
            Row::new([
                Cell::from(Span::styled(entry.key.clone(), key_style)),
                Cell::from(Span::styled(mode_label, style)),
                Cell::from(value_span),
                Cell::from(Span::styled(entry.default.clone(), secondary())),
            ])
        });
        let header = Row::new(["VARIABLE", "APPLY", "VALUE", "DEFAULT"]).style(bold(Color::Yellow));
        let table = Table::new(
            rows,
            [
                Constraint::Length(28),
                Constraint::Length(10),
                Constraint::Fill(1),
                Constraint::Fill(1),
            ],
        )
        .header(header)
        .highlight_spacing(HighlightSpacing::Always);
        let table = if self.focus == Focus::Env {
            table
                .row_highlight_style(HIGHLIGHT)
                .highlight_symbol(Line::styled(MARKER, bold(Color::Yellow)))
        } else {
            table.highlight_symbol(NO_MARKER)
        };
        f.render_stateful_widget(table, table_area, &mut self.env_table);
        self.env_table_area = table_area;
        self.env_table_offset = self.env_table.offset();

        let visible = table_area.height.saturating_sub(1) as usize;
        if count > visible && visible > 0 {
            let mut bar =
                ScrollbarState::new(count - visible).position(selected.min(count - visible));
            f.render_stateful_widget(scrollbar(), table_area, &mut bar);
        }

        let status_line = if let Some(ed) = &self.env_edit {
            let shown = if ed.secret {
                "*".repeat(ed.input.chars().count())
            } else {
                plain(&ed.input)
            };
            Line::from(vec![
                Span::styled(format!("Edit {}: ", ed.key), bold(Color::Yellow)),
                Span::styled(shown, Style::new().fg(Color::White)),
                Span::styled("█  ", bold(Color::Yellow)),
                Span::styled("(Enter save · empty=default · Esc cancel)", secondary()),
            ])
        } else if let Some((ok, msg)) = &self.env_status {
            let color = if *ok { Color::Green } else { Color::Red };
            let prefix = if *ok { "✓ " } else { "✗ " };
            Line::from(Span::styled(
                format!("{prefix}{msg}"),
                Style::new().fg(color),
            ))
        } else if let Some(entry) = entries.get(selected) {
            Line::from(Span::styled(entry.description.clone(), secondary()))
        } else {
            Line::default()
        };
        f.render_widget(Paragraph::new(status_line), status_area);
    }

    fn draw_log_popup(&mut self, f: &mut Frame, area: Rect) {
        let Some(popup) = &self.log_popup else {
            return;
        };
        let popup_rect = centered_popup(area);
        self.popup_area = Some(popup_rect);
        f.render_widget(Clear, popup_rect);

        let copy_label = " [Copy] ";
        let close_label = "[×] ";
        let controls_w = (copy_label.chars().count() + close_label.chars().count()) as u16;
        let close_w = close_label.chars().count() as u16;
        let copy_w = copy_label.chars().count() as u16;
        let right_edge = popup_rect
            .x
            .saturating_add(popup_rect.width.saturating_sub(1));
        self.popup_close_rect =
            Rect::new(right_edge.saturating_sub(close_w), popup_rect.y, close_w, 1);
        self.popup_copy_rect = Rect::new(
            right_edge.saturating_sub(controls_w),
            popup_rect.y,
            copy_w,
            1,
        );

        let copied = self.is_copy_selected(&CopyTarget::LogPopup);
        let copy_btn_style = if copied {
            bold(Color::Green).add_modifier(Modifier::REVERSED)
        } else {
            bold(Color::Cyan)
        };
        let block = panel(true)
            .title_top(Line::from(Span::styled(" Log entry ", bold(Color::Yellow))).left_aligned())
            .title_top(
                Line::from(vec![
                    Span::styled(copy_label, copy_btn_style),
                    Span::styled(close_label, bold(Color::Yellow)),
                ])
                .right_aligned(),
            );
        self.popup_inner_rect = block.inner(popup_rect);
        let style = if copied {
            popup_log_style(&popup.text).add_modifier(Modifier::REVERSED)
        } else {
            popup_log_style(&popup.text)
        };
        let body = Paragraph::new(popup.text.as_str())
            .style(style)
            .wrap(Wrap { trim: false })
            .scroll((popup.scroll, 0))
            .block(block);
        f.render_widget(body, popup_rect);
    }

    fn draw_copy_toast(&self, f: &mut Frame, area: Rect) {
        let Some(fb) = &self.copy_feedback else {
            return;
        };
        if fb.at.elapsed() >= COPY_TOAST_TTL || area.width == 0 || area.height == 0 {
            return;
        }
        let (text, style) = match &fb.error {
            None => (
                format!(" ✓ {} copied to clipboard ", fb.label),
                bold(Color::Green).add_modifier(Modifier::REVERSED),
            ),
            Some(err) => (
                format!(" ✗ Copy failed: {} ", plain(err)),
                bold(Color::Red).add_modifier(Modifier::REVERSED),
            ),
        };
        let width = (text.chars().count() as u16).min(area.width);
        let x = area.x.saturating_add(area.width.saturating_sub(width) / 2);
        let y = if area.height >= 3 {
            area.y.saturating_add(area.height.saturating_sub(2))
        } else {
            area.y.saturating_add(area.height.saturating_sub(1))
        };
        let toast_rect = Rect::new(x, y, width, 1);
        f.render_widget(Clear, toast_rect);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(text, style))).alignment(Alignment::Center),
            toast_rect,
        );
    }

    /// The footer: the focused pane's keys in white, each followed by its
    /// description in gray, with no bar behind them.
    fn draw_hints(&self, f: &mut Frame, area: Rect) {
        let key = Style::new().fg(Color::White);
        let sep = Span::styled("  ·  ", secondary());
        let hint = |keys: &'static str, what: &'static str| {
            [
                Span::styled(keys, key),
                Span::styled(format!(" {what}"), secondary()),
            ]
        };
        let needs_restart = self.config.needs_restart();
        let pane_hints: Vec<[Span; 2]> = if self.log_popup.is_some() {
            vec![
                hint("↑↓", "scroll"),
                hint("PgUp/PgDn", "page"),
                hint("Click/c", "copy"),
                hint("Esc/Enter", "close"),
            ]
        } else if self.env_edit.is_some() {
            vec![hint("Enter", "save"), hint("Esc", "cancel")]
        } else {
            match self.focus {
                Focus::Logs => vec![
                    hint("↑↓", "scroll"),
                    hint("PgUp/PgDn", "page"),
                    hint("Home", "top"),
                    hint("Click/Enter", "open"),
                ],
                Focus::Agents => vec![hint("↑↓", "select row")],
                Focus::Env => vec![
                    hint("↑↓", "select"),
                    hint("Enter", "edit"),
                    hint("Space", "toggle"),
                    hint("d", "default"),
                ],
            }
        };
        let mut common = Vec::new();
        if self.env_edit.is_none() && self.log_popup.is_none() {
            common.push(hint("Tab", "next pane"));
            common.push(hint("e", if self.show_env { "hide env" } else { "env" }));
            if needs_restart {
                common.push([
                    Span::styled("R", bold(Color::Yellow)),
                    Span::styled(" restart", Style::new().fg(Color::Yellow)),
                ]);
            }
            common.push(hint("q", "quit"));
        }
        let mut spans = Vec::new();
        for pair in pane_hints.into_iter().chain(common) {
            if !spans.is_empty() {
                spans.push(sep.clone());
            }
            spans.extend(pair);
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn scroll(&mut self, up: bool, by: usize) {
        match self.focus {
            Focus::Logs => {
                // Newest lines are at the top (log_scroll == 0): Down moves
                // down into older entries, Up moves back toward newest.
                self.log_scroll = if up {
                    self.log_scroll.saturating_sub(by)
                } else {
                    self.log_scroll.saturating_add(by)
                };
            }
            Focus::Agents => {
                let last = self.overview.agents.len().saturating_sub(1);
                let cur = self.table.selected().unwrap_or(0);
                let next = if up {
                    cur.saturating_sub(by)
                } else {
                    (cur + by).min(last)
                };
                self.table.select(Some(next));
            }
            Focus::Env => {
                let last = EnvKey::ALL.len().saturating_sub(1);
                let cur = self.env_table.selected().unwrap_or(0);
                let next = if up {
                    cur.saturating_sub(by)
                } else {
                    (cur + by).min(last)
                };
                self.env_table.select(Some(next));
                self.env_status = None;
            }
        }
    }

    fn selected_env_key(&self) -> Option<EnvKey> {
        let idx = self.env_table.selected().unwrap_or(0);
        EnvKey::ALL.get(idx).copied()
    }

    fn apply_env_update(&mut self, key: EnvKey, value: Option<String>) {
        match self.config.set(key, value) {
            Ok(entry) => {
                let msg = match (entry.apply_mode, entry.pending_restart) {
                    (ApplyMode::Live, _) => {
                        format!("{} = {} (applied live)", entry.key, entry.effective)
                    }
                    (ApplyMode::Restart, true) => {
                        format!("{} = {} (press R to restart)", entry.key, entry.effective)
                    }
                    (ApplyMode::Restart, false) => {
                        format!("{} = {} (matches boot)", entry.key, entry.effective)
                    }
                };
                self.env_status = Some((true, msg));
            }
            Err(e) => {
                self.env_status = Some((false, e.to_string()));
            }
        }
    }

    fn cycle_selected_env(&mut self) {
        let Some(key) = self.selected_env_key() else {
            return;
        };
        let entry = self.config.entry(key);
        let next = match key.value_kind() {
            ValueKind::Bool => match entry.current.as_deref() {
                None | Some("0") => Some("1".to_string()),
                Some("1") => Some("0".to_string()),
                Some(_) => None,
            },
            ValueKind::Observe => match entry.current.as_deref() {
                None => Some("0".to_string()),
                Some("0") => Some("1".to_string()),
                Some(_) => None,
            },
            _ => return,
        };
        self.apply_env_update(key, next);
    }

    fn open_env_editor(&mut self) {
        let Some(key) = self.selected_env_key() else {
            return;
        };
        let entry = self.config.entry(key);
        let initial = if entry.secret {
            String::new()
        } else {
            entry.current.unwrap_or_default()
        };
        self.env_status = None;
        self.env_edit = Some(EnvEditor {
            key,
            input: initial,
            secret: entry.secret,
        });
    }

    fn on_editor_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
            return true;
        }
        match code {
            KeyCode::Esc => {
                self.env_edit = None;
            }
            KeyCode::Enter => {
                if let Some(ed) = self.env_edit.take() {
                    let val = (!ed.input.trim().is_empty()).then_some(ed.input);
                    self.apply_env_update(ed.key, val);
                }
            }
            KeyCode::Backspace => {
                if let Some(ed) = &mut self.env_edit {
                    ed.input.pop();
                }
            }
            KeyCode::Char(c) if !mods.contains(KeyModifiers::CONTROL) && !c.is_control() => {
                if let Some(ed) = &mut self.env_edit {
                    ed.input.push(c);
                }
            }
            _ => {}
        }
        false
    }

    fn open_log_popup(&mut self, rev_index: usize) {
        if let Some(line) = self.logs.iter().rev().nth(rev_index) {
            self.log_popup = Some(LogPopup {
                text: line.clone(),
                scroll: 0,
            });
        }
    }

    fn on_popup_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
            return true;
        }
        match code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Char('q') => {
                self.log_popup = None;
            }
            KeyCode::Char('c') | KeyCode::Char('y') => {
                if let Some(text) = self.log_popup.as_ref().map(|p| p.text.clone()) {
                    self.copy_value(CopyTarget::LogPopup, "Log entry", text);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(p) = &mut self.log_popup {
                    p.scroll = p.scroll.saturating_sub(1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(p) = &mut self.log_popup {
                    p.scroll = p.scroll.saturating_add(1);
                }
            }
            KeyCode::PageUp => {
                if let Some(p) = &mut self.log_popup {
                    p.scroll = p.scroll.saturating_sub(10);
                }
            }
            KeyCode::PageDown => {
                if let Some(p) = &mut self.log_popup {
                    p.scroll = p.scroll.saturating_add(10);
                }
            }
            KeyCode::Home => {
                if let Some(p) = &mut self.log_popup {
                    p.scroll = 0;
                }
            }
            _ => {}
        }
        false
    }

    /// Applies one mouse event: clicking copyable values (Dashboard URL,
    /// Listen URL, Data folder, environment variable names/values, or an open
    /// log entry / `[Copy]`) auto-selects and copies them to the clipboard;
    /// clicking a visible log row opens its full popup; clicking `[×]` or
    /// outside the popup closes it; scroll wheel scrolls the popup or pane.
    pub fn on_mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) {
        if self.log_popup.is_some() {
            match kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if rect_contains(self.popup_copy_rect, column, row)
                        || rect_contains(self.popup_inner_rect, column, row)
                    {
                        if let Some(text) = self.log_popup.as_ref().map(|p| p.text.clone()) {
                            self.copy_value(CopyTarget::LogPopup, "Log entry", text);
                        }
                    } else if rect_contains(self.popup_close_rect, column, row)
                        || !self
                            .popup_area
                            .is_some_and(|rect| rect_contains(rect, column, row))
                    {
                        self.log_popup = None;
                    }
                }
                MouseEventKind::ScrollUp => {
                    if let Some(p) = &mut self.log_popup {
                        p.scroll = p.scroll.saturating_sub(3);
                    }
                }
                MouseEventKind::ScrollDown => {
                    if let Some(p) = &mut self.log_popup {
                        p.scroll = p.scroll.saturating_add(3);
                    }
                }
                _ => {}
            }
            return;
        }
        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if rect_contains(self.dashboard_url_rect, column, row) {
                    let url = self.info.dashboard_url();
                    self.copy_value(CopyTarget::DashboardUrl, "Dashboard URL", url);
                } else if rect_contains(self.data_path_rect, column, row) {
                    let path = self.info.data_path.clone();
                    self.copy_value(CopyTarget::DataPath, "Data folder", path);
                } else if rect_contains(self.listen_url_rect, column, row) {
                    let url = self.info.url.clone();
                    self.copy_value(CopyTarget::ListenUrl, "Listen URL", url);
                } else if rect_contains(self.logs_inner, column, row) {
                    let offset = (row - self.logs_inner.y) as usize;
                    self.focus = Focus::Logs;
                    self.open_log_popup(self.log_scroll.saturating_add(offset));
                } else if self.show_env
                    && rect_contains(self.env_table_area, column, row)
                    && row > self.env_table_area.y
                {
                    let idx = self
                        .env_table_offset
                        .saturating_add((row - self.env_table_area.y - 1) as usize);
                    if let Some(&key) = EnvKey::ALL.get(idx) {
                        self.focus = Focus::Env;
                        self.env_table.select(Some(idx));
                        self.env_status = None;
                        let on_var_col =
                            column < self.env_table_area.x.saturating_add(ENV_VAR_COL_END);
                        if on_var_col || key.is_secret() {
                            self.copy_value(
                                CopyTarget::EnvKey(key),
                                key.as_str(),
                                key.as_str().to_string(),
                            );
                        } else {
                            let entry = self.config.entry(key);
                            self.copy_value(
                                CopyTarget::EnvValue(key),
                                format!("{} value", key.as_str()),
                                entry.effective,
                            );
                        }
                    }
                }
            }
            MouseEventKind::ScrollUp => self.scroll(true, 3),
            MouseEventKind::ScrollDown => self.scroll(false, 3),
            _ => {}
        }
    }

    /// Applies one key press. Returns `true` when the user asked to quit
    /// (`q`, `Esc` when no overlay is open, `Ctrl-C`, or confirmed restart `R`).
    pub fn on_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        if self.log_popup.is_some() {
            return self.on_popup_key(code, mods);
        }
        if self.env_edit.is_some() {
            return self.on_editor_key(code, mods);
        }
        match code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc => {
                if self.show_env {
                    self.show_env = false;
                    if self.focus == Focus::Env {
                        self.focus = Focus::Logs;
                    }
                    return false;
                }
                return true;
            }
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Char('e') => {
                self.show_env = !self.show_env;
                if self.show_env {
                    self.focus = Focus::Env;
                } else if self.focus == Focus::Env {
                    self.focus = Focus::Logs;
                }
            }
            KeyCode::Char('R') if self.config.needs_restart() => {
                match self.config.request_restart(true) {
                    Ok(_) => return true,
                    Err(e) => {
                        self.show_env = true;
                        self.focus = Focus::Env;
                        self.env_status = Some((false, e.to_string()));
                    }
                }
            }
            KeyCode::Tab => {
                self.focus = match (self.focus, self.show_env) {
                    (Focus::Logs, _) => Focus::Agents,
                    (Focus::Agents, true) => Focus::Env,
                    (Focus::Agents, false) | (Focus::Env, _) => Focus::Logs,
                };
            }
            KeyCode::BackTab => {
                self.focus = match (self.focus, self.show_env) {
                    (Focus::Logs, true) => Focus::Env,
                    (Focus::Logs, false) | (Focus::Env, _) => Focus::Agents,
                    (Focus::Agents, _) => Focus::Logs,
                };
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll(true, 1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll(false, 1),
            KeyCode::PageUp => self.scroll(true, 10),
            KeyCode::PageDown => self.scroll(false, 10),
            KeyCode::Home => {
                if self.focus == Focus::Logs {
                    self.log_scroll = 0;
                }
            }
            KeyCode::End => {
                if self.focus == Focus::Logs {
                    self.log_scroll = self.logs.len();
                }
            }
            KeyCode::Enter if self.focus == Focus::Logs => self.open_log_popup(self.log_scroll),
            KeyCode::Enter if self.focus == Focus::Env => self.open_env_editor(),
            KeyCode::Char(' ') if self.focus == Focus::Env => self.cycle_selected_env(),
            KeyCode::Char('d') | KeyCode::Backspace if self.focus == Focus::Env => {
                if let Some(key) = self.selected_env_key() {
                    self.apply_env_update(key, None);
                }
            }
            _ => {}
        }
        false
    }
}

fn env_row_style(entry: &EnvEntry) -> Style {
    match (entry.apply_mode, entry.pending_restart) {
        (ApplyMode::Live, _) => Style::new().fg(Color::Green),
        (ApplyMode::Restart, false) => Style::new().fg(Color::Cyan),
        (ApplyMode::Restart, true) => bold(Color::Yellow),
    }
}

fn popup_log_style(line: &str) -> Style {
    let level = line.split_whitespace().nth(1).unwrap_or("");
    match level {
        "ERROR" => Style::new().fg(Color::Red),
        "WARN" => Style::new().fg(Color::Yellow),
        _ => Style::new().fg(Color::White),
    }
}

fn rect_contains(rect: Rect, column: u16, row: u16) -> bool {
    column >= rect.x
        && column < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn centered_popup(area: Rect) -> Rect {
    let width = ((u32::from(area.width) * 85) / 100) as u16;
    let width = width.clamp(24.min(area.width), area.width);
    let height = ((u32::from(area.height) * 60) / 100) as u16;
    let height = height.clamp(7.min(area.height), area.height);
    let x = area.x.saturating_add(area.width.saturating_sub(width) / 2);
    let y = area
        .y
        .saturating_add(area.height.saturating_sub(height) / 2);
    Rect::new(x, y, width, height)
}
