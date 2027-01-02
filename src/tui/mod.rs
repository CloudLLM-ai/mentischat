//! Live terminal view for the daemon: banner and server info on top, then a
//! log pane and the agent roster.
//!
//! The daemon shows this only when started from a terminal; under launchd, a
//! pipe, or with `MENTISCHAT_PLAIN=1` it logs plain lines instead. It reads
//! the mailbox and signs actions using the dashboard’s operator identity.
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
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders, Cell, Clear, HighlightSpacing, Paragraph, Row, Scrollbar,
        ScrollbarOrientation, ScrollbarState, Table, TableState, Wrap,
    },
    Frame,
};

use crate::avatar::{Avatar, OPERATOR_GLYPH};
use crate::bus::{
    AgentOverview, OperatorRoom, OperatorRoomMessage, Overview, Presence, Role, StatsReport,
    StatsWindow, WakeEvidence,
};
use crate::config::{ApplyMode, EnvEntry, EnvKey, RuntimeConfig, ValueKind};
use crate::gateway_link::GatewayState;

mod activity;
mod agents;
mod ask;
mod badge;
mod banner;
mod compose;
mod expel;
mod mail;
mod tools;
pub use activity::{execute_activity_action, ActivityAction, ActivityOutcome, ActivityPane};
pub use agents::execute_agent_removal;
pub use badge::{avatar_color, nearest_256, sender_spans, ColorSupport};
pub use mail::{execute_mail_action, MailAction, MailOutcome, MailPane};
mod log_buffer;
mod painter;
mod quit;
use quit::Question;
pub mod rooms;
mod terminal;

pub use log_buffer::LogBuffer;
pub use painter::{run, run_live, run_live_with_tools, run_with_config, LiveFeeds};
pub use rooms::{execute_room_action, RoomAction, RoomActionOutcome};
pub use terminal::{run_guarded, scoped_panic_hook, PanicHook};

use banner::{banner_width, BANNER_ROWS, CHAT_PART, MENTIS_PART, TITLE};
use expel::Verdict;

pub(super) fn elapsed_clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Replaces control characters and Unicode bidirectional formatting characters
/// so client-supplied text cannot inject terminal escapes or spoof direction.
pub(super) fn plain(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control()
                || matches!(
                    c,
                    '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}'
                )
            {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// Static facts shown in the banner and the tile row.
pub struct Info {
    /// Crate version, shown top right of the banner.
    pub version: String,
    /// Listen URL, for example `http://127.0.0.1:9480`. The `DASHBOARD` tile
    /// shows the dashboard URL derived from it ([`Info::dashboard_url`]).
    pub url: String,
}

impl Info {
    /// Web dashboard URL derived from [`url`](Self::url).
    pub fn dashboard_url(&self) -> String {
        format!("{}/dashboard", self.url.trim_end_matches('/'))
    }
}

/// Header tile widths: each tile gets what its title and value need, and the
/// spare columns are shared equally. `None` when the row is too narrow for
/// that.
fn fitted_widths(tiles: &[(&str, String)], total: u16) -> Option<Vec<Constraint>> {
    // Two borders, and one blank column each side where the row has room.
    for padding in [4, 2] {
        let needs: Vec<usize> = tiles
            .iter()
            .map(|(label, value)| {
                // The dashboard address follows a two-column status dot.
                let dot = if *label == "DASHBOARD" { 2 } else { 0 };
                (Line::raw(value.as_str()).width() + dot).max(label.len() + 2) + padding
            })
            .collect();
        let used: usize = needs.iter().sum();
        if let Some(spare) = usize::from(total).checked_sub(used) {
            let (share, extra) = (spare / needs.len(), spare % needs.len());
            return Some(
                needs
                    .iter()
                    .enumerate()
                    .map(|(i, need)| {
                        let width = need + share + usize::from(i < extra);
                        Constraint::Length(width as u16)
                    })
                    .collect(),
            );
        }
    }
    None
}

/// [`fitted_widths`], or a split by `weights` in a row too narrow for it.
fn tile_widths(tiles: &[(&str, String)], weights: &[u16], total: u16) -> Vec<Constraint> {
    fitted_widths(tiles, total)
        .unwrap_or_else(|| weights.iter().copied().map(Constraint::Fill).collect())
}

/// The YOU tile's place in the row, after DASHBOARD.
const YOU_TILE: usize = 1;

/// The STATUS word: `shared` outranks everything; otherwise the strongest wake
/// evidence observed (a `/notify` watcher, a parked pull or only a stream),
/// else `live` or `away`.
fn status_label(p: &Presence) -> &'static str {
    if p.shared() {
        "shared"
    } else {
        match p.wake {
            WakeEvidence::Watcher => "watcher",
            WakeEvidence::Pull => "pull",
            WakeEvidence::Stream => "stream",
            WakeEvidence::None if p.listening => "live",
            WakeEvidence::None => "away",
        }
    }
}

/// Color for [`status_label`]: yellow when the name is shared, green when
/// something is listening or parked, cyan for a stream alone, dim when away.
fn status_style(p: &Presence) -> Style {
    if p.shared() {
        Style::new().fg(Color::Yellow)
    } else {
        match p.wake {
            WakeEvidence::Watcher | WakeEvidence::Pull => Style::new().fg(Color::Green),
            WakeEvidence::Stream => Style::new().fg(Color::Cyan),
            WakeEvidence::None if p.listening => Style::new().fg(Color::Green),
            WakeEvidence::None => secondary(),
        }
    }
}

/// The STATUS cell. Evidence about open connections, never proof the agent
/// processed anything.
fn status_cell(p: &Presence) -> Span<'static> {
    Span::styled(status_label(p), status_style(p))
}

/// Whether an agent can hear mail, for a room member: `shared` (yellow) when
/// two sessions have fought over the name, `live` (green) when something is
/// open, `away` (dim) otherwise. Wake evidence stays in the agents table.
fn listening_cell(p: &Presence) -> Span<'static> {
    if p.shared() {
        Span::styled("shared", Style::new().fg(Color::Yellow))
    } else if p.listening {
        Span::styled("live", Style::new().fg(Color::Green))
    } else {
        Span::styled("away", secondary())
    }
}

/// The READ cell: how long ago the agent last took mail (a confirmed read),
/// or a dash if it has not since the daemon started.
fn read_cell(last_read_secs_ago: Option<i64>) -> Span<'static> {
    last_read_secs_ago.map_or_else(|| Span::styled("—", secondary()), |s| Span::raw(ago(s)))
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

/// Format an optional `(name, version)` metadata pair for the agent table.
fn format_name_version(name: &Option<String>, version: &Option<String>) -> Option<String> {
    match (name.as_deref(), version.as_deref()) {
        (Some(n), Some(v)) => Some(format!("{n} {v}")),
        (Some(n), None) => Some(n.to_string()),
        (None, Some(v)) => Some(v.to_string()),
        (None, None) => None,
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

/// Active tab shown inside the main top panel (`Logs` or `Rooms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainTab {
    /// Daemon log stream (newest on top).
    Logs,
    /// Split-pane live chatroom viewer and access controls.
    Rooms,
    /// Durable SQLite telemetry, latency histogram, and top rooms/agents.
    Stats,
}

/// Callback invoked when the user clicks a copyable value in the TUI.
pub type ClipboardSink = Box<dyn FnMut(&str) -> Result<(), String> + Send>;

/// Told a room's name and the newest message id the view has shown of it.
pub type RoomReadHandler = Box<dyn FnMut(&str, u64) + Send>;

/// Callback invoked when the user performs a room action (invite, token,
/// kick, ban, unban, or create room) from the Chatrooms tab.
pub type RoomActionHandler = Box<dyn FnMut(RoomAction) -> Result<RoomActionOutcome, String> + Send>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoomsSubFocus {
    List,
    Participants,
    Messages,
    Composer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParticipantKind {
    Admin,
    Member,
    Invited,
    Banned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParticipantRow {
    agent: String,
    kind: ParticipantKind,
    unread: usize,
    /// Whether this is the operator's own row.
    you: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RevokeMode {
    Kick,
    Ban,
    Unban,
}

impl RevokeMode {
    fn next(self) -> Self {
        match self {
            Self::Kick => Self::Ban,
            Self::Ban => Self::Unban,
            Self::Unban => Self::Kick,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Kick => "Kick",
            Self::Ban => "Ban",
            Self::Unban => "Unban",
        }
    }
}

#[derive(Debug, Clone)]
enum RoomPrompt {
    Invite {
        room: String,
        input: String,
    },
    Token {
        room: String,
        input: String,
    },
    Revoke {
        room: String,
        mode: RevokeMode,
        input: String,
        pick_idx: usize,
    },
    CreateRoom {
        public: bool,
        input: String,
    },
    DeleteRoom {
        room: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CopyTarget {
    DashboardUrl,
    EnvKey(EnvKey),
    EnvValue(EnvKey),
    LogPopup,
    InviteToken,
    AgentPrompt,
    InvitePrompt,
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
    label: &'static str,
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
/// });
/// let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
/// term.draw(|f| dash.render(f)).unwrap();
/// ```
pub struct Dashboard {
    editor: Option<compose::Editor>,
    overlay: Option<tools::Overlay>,
    mail: MailPane,
    activity: ActivityPane,
    composer_area: Rect,
    drafts: std::collections::HashMap<String, compose::Editor>,
    log_source: Vec<String>,
    log_filter: String,
    log_paused: bool,
    log_level: Option<&'static str>,
    info: Info,
    started: Instant,
    visible_logs: Vec<usize>,
    overview: Overview,
    focus: Focus,
    /// Lines scrolled down from the newest log line at the top; 0 follows top.
    log_scroll: usize,
    /// Active tab in the top main panel (`Logs` or `Rooms`).
    main_tab: MainTab,
    /// Clickable hit rects for the `Logs`, `Rooms`, and `Stats` tabs on the panel border.
    tab_logs_rect: Rect,
    tab_rooms_rect: Rect,
    tab_stats_rect: Rect,
    /// Selected window and latest telemetry snapshot for the `Stats` tab.
    stats_window: StatsWindow,
    stats_report: Option<StatsReport>,
    stats_win_rects: [(StatsWindow, Rect); 4],
    stats_scroll: usize,
    /// Last rendered inner rectangle of the Logs pane, for mouse click lookup.
    logs_inner: Rect,
    /// Live snapshot of rooms for the Chatrooms tab.
    rooms: Vec<OperatorRoom>,
    /// Currently selected room name (case-preserved) in the Chatrooms tab.
    selected_room: Option<String>,
    /// Room list scroll offset and subfocus in the Chatrooms tab.
    room_list_offset: usize,
    rooms_subfocus: RoomsSubFocus,
    /// Currently selected participant name in the selected room.
    selected_participant: Option<String>,
    room_participants_offset: usize,
    /// Messages currently loaded for `room_messages_for`.
    room_messages_for: Option<String>,
    room_messages: Vec<OperatorRoomMessage>,
    /// How the avatar badges are coloured (from `NO_COLOR` and `COLORTERM`).
    avatar_colors: ColorSupport,
    /// Lines scrolled back from the newest bottom room message; 0 follows live.
    room_msg_scroll: usize,
    /// Hit rectangles for the Chatrooms tab split pane & action buttons.
    room_list_area: Rect,
    room_participants_area: Rect,
    room_msgs_area: Rect,
    room_btn_invite: Rect,
    room_btn_token: Rect,
    room_btn_revoke: Rect,
    room_btn_delete: Rect,
    room_btn_promote: Rect,
    room_btn_demote: Rect,
    room_btn_kick: Rect,
    room_btn_ban: Rect,
    room_btn_unban: Rect,
    room_token_rect: Rect,
    /// Last rendered `[Prompt]` button beside a freshly minted token.
    room_token_prompt_rect: Rect,
    /// Inline prompt / feedback / minted token for the Chatrooms tab.
    room_prompt: Option<RoomPrompt>,
    room_status: Option<(bool, String)>,
    last_invite_token: Option<(String, String)>,
    /// Optional handler executing room actions (`Operator` in the daemon).
    agent_key: Option<tools::AgentKeyLookup>,
    /// Removing an agent: the daemon's handler, the open question and what
    /// the last answer did.
    agent_remover: Option<agents::AgentRemover>,
    removal: Option<agents::Removal>,
    /// The open question about a kick or a ban.
    expulsion: Option<expel::Expulsion>,
    question: Option<Question>,
    updates: Option<Arc<crate::update::Updates>>,
    agent_status: Option<(bool, String)>,
    room_handler: Option<RoomActionHandler>,
    read_handler: Option<RoomReadHandler>,
    /// The newest message id reported read for each room.
    read_up_to: std::collections::HashMap<String, u64>,
    /// Last rendered clickable rectangle of the `DASHBOARD` tile.
    dashboard_url_rect: Rect,
    you_rect: Rect,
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
    /// Column chosen by a header click. `None` keeps the historical roster order.
    agent_sort: Option<agents::AgentSort>,
    /// Header cells from the last agents-table draw, in column order.
    agent_header_hits: Vec<(agents::AgentColumn, Rect)>,
    config: Arc<RuntimeConfig>,
    show_env: bool,
    env_table: TableState,
    env_edit: Option<EnvEditor>,
    env_status: Option<(bool, String)>,
}

/// One agents-table column: its sort key, header title, and width caps.
struct AgentCol {
    kind: agents::AgentColumn,
    title: &'static str,
    /// Widest the column may be on a wide terminal, before the sort arrow.
    full: usize,
    /// Widest the column may be on a narrow terminal, before the sort arrow.
    compact: usize,
    /// `DESCRIPTION` takes the leftover width.
    fill: bool,
}

impl AgentCol {
    fn limit(&self, wide: bool) -> usize {
        if wide {
            self.full
        } else {
            self.compact
        }
    }
}

fn agent_col(
    kind: agents::AgentColumn,
    title: &'static str,
    full: usize,
    compact: usize,
) -> AgentCol {
    AgentCol {
        kind,
        title,
        full,
        compact,
        fill: false,
    }
}

/// Columns in draw order. READ is present only when the terminal is wide.
fn agent_columns(wide: bool) -> Vec<AgentCol> {
    let mut columns = vec![
        agent_col(agents::AgentColumn::Seen, "LAST SEEN", 10, 9),
        agent_col(agents::AgentColumn::Name, "NAME", 18, 13),
        agent_col(agents::AgentColumn::Queued, "QUEUED", 7, 6),
        agent_col(agents::AgentColumn::Status, "STATUS", 8, 8),
        agent_col(agents::AgentColumn::Model, "MODEL", 24, 10),
        agent_col(agents::AgentColumn::Provider, "PROVIDER", 15, 12),
        agent_col(agents::AgentColumn::Harness, "HARNESS", 22, 12),
        AgentCol {
            kind: agents::AgentColumn::Description,
            title: "DESCRIPTION",
            full: 0,
            compact: 0,
            fill: true,
        },
    ];
    if wide {
        columns.insert(3, agent_col(agents::AgentColumn::Read, "READ", 9, 9));
    }
    columns
}

fn agent_row(agent: &AgentOverview, wide: bool) -> Vec<Span<'static>> {
    let queued = if agent.queued > 0 {
        Span::styled(agent.queued.to_string(), Style::new().fg(Color::Yellow))
    } else {
        Span::styled("0", secondary())
    };
    let or_dash = |text: Option<&str>| {
        text.map_or_else(|| Span::styled("—", secondary()), |t| Span::raw(plain(t)))
    };
    let harness = format_name_version(&agent.harness_name, &agent.harness_version);
    let model = format_name_version(&agent.model_name, &agent.model_version);
    // READ only where there is room.
    let mut cells = vec![
        Span::raw(ago(agent.seen_secs_ago)),
        Span::raw(plain(&agent.name)),
        queued,
    ];
    if wide {
        cells.push(read_cell(agent.last_read_secs_ago));
    }
    cells.extend([
        status_cell(&agent.presence),
        or_dash(model.as_deref()),
        or_dash(agent.provider.as_deref()),
        or_dash(harness.as_deref()),
        or_dash(agent.description.as_deref()),
    ]);
    cells
}

/// Header-cell rectangles in the same geometry [`Table`] uses: a selection
/// column of `selection_width`, then `widths` laid out with [`Flex::Start`]
/// and `spacing` gaps. The header is the first row of `inner`.
fn agent_header_hits(
    inner: Rect,
    columns: &[AgentCol],
    widths: &[Constraint],
    spacing: u16,
    selection_width: u16,
) -> Vec<(agents::AgentColumn, Rect)> {
    let [_selection, columns_area] =
        Layout::horizontal([Constraint::Length(selection_width), Constraint::Fill(0)])
            .areas(Rect::new(0, 0, inner.width, 1));
    let rects = Layout::horizontal(widths)
        .flex(Flex::Start)
        .spacing(spacing)
        .split(columns_area);
    columns
        .iter()
        .zip(rects.iter())
        .map(|(col, cell)| {
            (
                col.kind,
                Rect::new(inner.x.saturating_add(cell.x), inner.y, cell.width, 1),
            )
        })
        .collect()
}

impl Dashboard {
    /// Enable update controls on the local operator console. A detached
    /// dashboard has no coordinator and cannot initiate an installation.
    pub fn with_updates(mut self, updates: Arc<crate::update::Updates>) -> Self {
        self.updates = Some(updates);
        self
    }

    fn update_ready(&self) -> bool {
        self.updates.as_ref().is_some_and(|u| {
            let status = u.status();
            status["available"] == true
                && status["canUpdate"] == true
                && matches!(status["state"].as_str(), Some("idle" | "failed"))
        })
    }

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
            editor: None,
            overlay: None,
            mail: MailPane::default(),
            activity: ActivityPane::default(),
            composer_area: Rect::default(),
            drafts: Default::default(),
            log_source: Vec::new(),
            log_filter: String::new(),
            log_paused: false,
            log_level: None,
            visible_logs: Vec::new(),
            overview: Overview::default(),
            focus: Focus::Logs,
            log_scroll: 0,
            main_tab: MainTab::Logs,
            tab_logs_rect: Rect::default(),
            tab_rooms_rect: Rect::default(),
            tab_stats_rect: Rect::default(),
            stats_window: StatsWindow::Day,
            stats_report: None,
            stats_win_rects: [
                (StatsWindow::Hour, Rect::default()),
                (StatsWindow::Day, Rect::default()),
                (StatsWindow::Week, Rect::default()),
                (StatsWindow::All, Rect::default()),
            ],
            stats_scroll: 0,
            logs_inner: Rect::default(),
            rooms: Vec::new(),
            selected_room: None,
            room_list_offset: 0,
            rooms_subfocus: RoomsSubFocus::List,
            selected_participant: None,
            room_participants_offset: 0,
            room_messages_for: None,
            room_messages: Vec::new(),
            avatar_colors: ColorSupport::from_env(),
            room_msg_scroll: 0,
            room_list_area: Rect::default(),
            room_participants_area: Rect::default(),
            room_msgs_area: Rect::default(),
            room_btn_invite: Rect::default(),
            room_btn_token: Rect::default(),
            room_btn_revoke: Rect::default(),
            room_btn_delete: Rect::default(),
            room_btn_promote: Rect::default(),
            room_btn_demote: Rect::default(),
            room_btn_kick: Rect::default(),
            room_btn_ban: Rect::default(),
            room_btn_unban: Rect::default(),
            room_token_rect: Rect::default(),
            room_token_prompt_rect: Rect::default(),
            room_prompt: None,
            room_status: None,
            last_invite_token: None,
            agent_key: None,
            agent_remover: None,
            removal: None,
            expulsion: None,
            question: None,
            updates: None,
            agent_status: None,
            room_handler: None,
            read_handler: None,
            read_up_to: std::collections::HashMap::new(),
            dashboard_url_rect: Rect::default(),
            you_rect: Rect::default(),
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
            agent_sort: None,
            agent_header_hits: Vec::new(),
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

    /// Attach a handler that executes signed room-management actions (invite,
    /// token mint, kick, ban, unban, create room) from the Chatrooms tab.
    #[must_use]
    pub fn with_room_handler(
        mut self,
        handler: impl FnMut(RoomAction) -> Result<RoomActionOutcome, String> + Send + 'static,
    ) -> Self {
        self.room_handler = Some(Box::new(handler));
        self
    }

    /// Attach the handler told how far the operator has been shown a room:
    /// its name and newest message id, each time that id rises.
    #[must_use]
    pub fn with_room_read_handler(
        mut self,
        handler: impl FnMut(&str, u64) + Send + 'static,
    ) -> Self {
        self.read_handler = Some(Box::new(handler));
        self
    }

    /// Which tab is active in the top main panel (`Logs` or `Rooms`).
    pub fn main_tab(&self) -> MainTab {
        self.main_tab
    }

    /// Switch the active main tab (`Logs` or `Rooms`).
    pub fn set_main_tab(&mut self, tab: MainTab) {
        self.main_tab = tab;
        self.focus = Focus::Logs;
    }

    /// Name of the room currently selected in the Chatrooms tab, if any.
    pub fn selected_room(&self) -> Option<&str> {
        self.selected_room.as_deref()
    }

    /// Name of the participant currently selected in the Chatrooms tab, if any.
    pub fn selected_participant(&self) -> Option<&str> {
        self.selected_participant.as_deref()
    }

    /// Selected time window for the Stats tab (`1h`, `24h`, `7d`, `all`).
    pub fn stats_window(&self) -> StatsWindow {
        self.stats_window
    }

    /// Update the live statistics snapshot rendered in the Stats tab.
    pub fn update_stats(&mut self, report: StatsReport) {
        self.stats_report = Some(report);
    }

    /// Update the live chatroom list and (optionally) the messages for the
    /// currently selected room.
    pub fn update_rooms(
        &mut self,
        rooms: Vec<OperatorRoom>,
        messages: Option<(String, Vec<OperatorRoomMessage>)>,
    ) {
        self.rooms = rooms;
        let still_exists = self
            .selected_room
            .as_deref()
            .is_some_and(|sel| self.rooms.iter().any(|r| r.room.eq_ignore_ascii_case(sel)));
        self.drafts
            .retain(|name, _| self.rooms.iter().any(|r| r.room == *name));
        if self.rooms_subfocus == RoomsSubFocus::Composer
            && (!still_exists || self.posting_room() != self.selected_room.as_deref())
        {
            self.rooms_subfocus = RoomsSubFocus::List;
        }
        if !still_exists {
            self.room_status = None;
            self.selected_room = self.rooms.first().map(|r| r.room.clone());
            self.room_msg_scroll = 0;
            self.room_messages_for = None;
            self.room_messages.clear();
            self.selected_participant = None;
            self.room_participants_offset = 0;
        }
        self.sync_selected_participant();
        if let Some((room_name, msgs)) = messages {
            if self
                .selected_room
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(&room_name))
            {
                self.room_messages_for = Some(room_name);
                self.room_messages = msgs;
            }
        }
    }

    /// Override how avatar badges are coloured (default: the environment).
    pub fn set_avatar_colors(&mut self, support: ColorSupport) {
        self.avatar_colors = support;
    }

    /// The mark of the operator's crown and of an admin's asterisk: the
    /// operator's gold, or only bold without colour.
    fn gold(&self) -> Style {
        avatar_color(&Avatar::operator(), self.avatar_colors)
            .map_or_else(Style::new, |c| Style::new().fg(c))
            .add_modifier(Modifier::BOLD)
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
        if !self.log_paused {
            self.log_source = logs;
            self.apply_log_filter();
        }
        self.refresh_overlay();
        self.show_roster(overview);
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
            self.draw_main_panel(f, logs);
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
            self.draw_main_panel(f, logs);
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
        self.draw_overlay(f);
        self.draw_removal(f);
        self.draw_expulsion(f);
        if let Some(editor) = &self.editor {
            editor.draw(f);
        }
        self.draw_quit_question(f);
    }

    fn is_copy_selected(&self, target: &CopyTarget) -> bool {
        self.copy_feedback.as_ref().is_some_and(|fb| {
            fb.error.is_none() && fb.at.elapsed() < COPY_TOAST_TTL && &fb.target == target
        })
    }

    /// Copy the prompt that tells an agent how to join MentisChat (see
    /// [`crate::prompt`]).
    ///
    /// On the Rooms tab with a room selected it is the prompt to join that
    /// room, with the invite token last minted for it when `with_token` is
    /// set; everywhere else it is the prompt that only registers the agent.
    fn copy_agent_prompt(&mut self, with_token: bool) {
        let url = self.info.url.clone();
        let room = (self.main_tab == MainTab::Rooms)
            .then(|| self.selected_room_index().map(|i| &self.rooms[i]))
            .flatten()
            .map(|r| (r.room.clone(), !r.public || r.encrypted));
        let Some((room, private)) = room else {
            let text = crate::prompt::agent_prompt(&crate::prompt::PromptSpec::register(&url));
            self.copy_value(CopyTarget::AgentPrompt, "Agent prompt", text);
            return;
        };
        let token = with_token
            .then(|| self.last_invite_token.clone())
            .flatten()
            .filter(|(tok_room, _)| tok_room.eq_ignore_ascii_case(&room))
            .map(|(_, token)| token);
        let mut spec = crate::prompt::PromptSpec::room(&url, &room, private);
        if let Some(token) = token.as_deref() {
            spec = spec.with_token(token);
        }
        let label = if token.is_some() {
            format!("Join prompt for #{room} with token")
        } else {
            format!("Join prompt for #{room}")
        };
        let target = if token.is_some() {
            CopyTarget::InvitePrompt
        } else {
            CopyTarget::AgentPrompt
        };
        self.copy_value(target, label, crate::prompt::agent_prompt(&spec));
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
        let mut block = panel(false).title_top(
            Line::from(Span::styled(
                format!(" v{} ", self.info.version),
                Style::new().add_modifier(Modifier::BOLD),
            ))
            .right_aligned(),
        );
        if let Some(updates) = &self.updates {
            let status = updates.status();
            let text = match status["state"].as_str() {
                Some("installing") => "Installing update…".into(),
                Some("restarting") => "Restarting…".into(),
                Some("failed") => status["error"].as_str().unwrap_or_default().to_owned(),
                _ if status["available"] == true => format!(
                    "update {} available",
                    status["latest"].as_str().unwrap_or_default()
                ),
                _ => String::new(),
            };
            if !text.is_empty() {
                block = block.title_top(Line::styled(text, bold(Color::Yellow)))
            }
            if self.update_ready() {
                block =
                    block.title_bottom(Line::styled(" U Update and restart ", bold(Color::Yellow)))
            } else if let (true, Some(why)) =
                (status["available"] == true, status["unavailable"].as_str())
            {
                block = block.title_bottom(Line::styled(
                    format!(" Cannot update here: {why} "),
                    bold(Color::Yellow),
                ))
            }
        }
        f.render_widget(
            Paragraph::new(lines)
                .alignment(Alignment::Center)
                .block(block),
            area,
        );
    }

    fn draw_tiles(&mut self, f: &mut Frame, area: Rect) {
        let mut tiles = vec![
            ("DASHBOARD", self.info.dashboard_url()),
            ("MESSAGES SENT", self.overview.messages_sent.to_string()),
            ("AGENTS", self.overview.agents_total.to_string()),
            ("UPTIME", elapsed_clock(self.started.elapsed())),
        ];
        let weights = [6, 4, 3, 3];
        let you = self.overview.you.as_ref();
        let widths = match you {
            None => tile_widths(&tiles, &weights, area.width),
            Some(you) => {
                let mut value = format!("{OPERATOR_GLYPH} {}", plain(&you.name));
                if you.direct > 0 {
                    value.push_str(&format!(" · {} direct", you.direct));
                }
                tiles.insert(YOU_TILE, ("YOU", value));
                fitted_widths(&tiles, area.width).unwrap_or_else(|| {
                    // A narrow row: the crown and the number, in a fixed
                    // width, and the other tiles share the rest.
                    let (label, _) = tiles.remove(YOU_TILE);
                    let short = match you.direct {
                        0 => OPERATOR_GLYPH.to_string(),
                        n => format!("{OPERATOR_GLYPH} {n}"),
                    };
                    let width = Line::raw(short.as_str()).width().max(label.len() + 2) as u16 + 2;
                    let mut widths =
                        tile_widths(&tiles, &weights, area.width.saturating_sub(width));
                    widths.insert(YOU_TILE, Constraint::Length(width));
                    tiles.insert(YOU_TILE, (label, short));
                    widths
                })
            }
        };
        let areas = Layout::horizontal(widths).split(area);
        self.dashboard_url_rect = areas[0];
        self.you_rect = if you.is_some() {
            areas[YOU_TILE]
        } else {
            Rect::default()
        };
        let dashboard_style = if self.is_copy_selected(&CopyTarget::DashboardUrl) {
            Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::new().add_modifier(Modifier::BOLD)
        };
        for ((label, value), area) in tiles.into_iter().zip(areas.iter().copied()) {
            let value = if label == "DASHBOARD" {
                Line::from(vec![
                    Span::styled("● ", bold(Color::Green)),
                    Span::styled(value, dashboard_style),
                ])
            } else if label == "YOU" {
                let mut rest = value;
                let crown = rest.remove(0);
                Line::from(vec![
                    Span::styled(crown.to_string(), self.gold()),
                    Span::styled(rest, Style::new().add_modifier(Modifier::BOLD)),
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

    fn main_panel_block(&mut self, area: Rect) -> Block<'static> {
        let logs_label = if self.main_tab == MainTab::Logs
            && (self.log_paused || self.log_level.is_some() || !self.log_filter.is_empty())
        {
            format!(
                " Logs {}{} {} ({}/{}) ",
                if self.log_paused { "paused " } else { "" },
                self.log_level.unwrap_or("all"),
                plain(&self.log_filter).chars().take(16).collect::<String>(),
                self.visible_logs.len(),
                self.log_source.len()
            )
        } else if self.main_tab == MainTab::Logs && self.log_scroll > 0 {
            format!(" Logs (scrolled {}) ", self.log_scroll)
        } else {
            " Logs ".to_string()
        };
        let rooms_label = format!(" Rooms ({}) ", self.rooms.len());
        let stats_label = " Stats ";
        let focused = self.focus == Focus::Logs;
        let active_style = if focused {
            bold(Color::Yellow)
        } else {
            Style::new().fg(Color::White).add_modifier(Modifier::BOLD)
        };
        let logs_w = logs_label.chars().count() as u16;
        let rooms_w = rooms_label.chars().count() as u16;
        let stats_w = stats_label.chars().count() as u16;
        let tab_x = area.x.saturating_add(1);
        self.tab_logs_rect = if area.height > 0 && area.width > 2 {
            Rect::new(tab_x, area.y, logs_w.min(area.width.saturating_sub(2)), 1)
        } else {
            Rect::default()
        };
        let rooms_x = tab_x.saturating_add(logs_w).saturating_add(1);
        let right_edge = area.x.saturating_add(area.width.saturating_sub(1));
        self.tab_rooms_rect = if area.height > 0 && rooms_x < right_edge {
            Rect::new(
                rooms_x,
                area.y,
                rooms_w.min(right_edge.saturating_sub(rooms_x)),
                1,
            )
        } else {
            Rect::default()
        };
        let stats_x = rooms_x.saturating_add(rooms_w).saturating_add(1);
        self.tab_stats_rect = if area.height > 0 && stats_x < right_edge {
            Rect::new(
                stats_x,
                area.y,
                stats_w.min(right_edge.saturating_sub(stats_x)),
                1,
            )
        } else {
            Rect::default()
        };
        let title = Line::from(vec![
            Span::styled(
                logs_label,
                if self.main_tab == MainTab::Logs {
                    active_style
                } else {
                    secondary()
                },
            ),
            Span::styled("│", secondary()),
            Span::styled(
                rooms_label,
                if self.main_tab == MainTab::Rooms {
                    active_style
                } else {
                    secondary()
                },
            ),
            Span::styled("│", secondary()),
            Span::styled(
                stats_label,
                if self.main_tab == MainTab::Stats {
                    active_style
                } else {
                    secondary()
                },
            ),
        ]);
        let tab_hint = Line::from(vec![
            Span::styled(
                if area.width >= 85 {
                    "? help · M mail · A activity "
                } else {
                    "? help "
                },
                secondary(),
            ),
            Span::styled(
                " ←→ ",
                if focused {
                    Style::new().fg(Color::White)
                } else {
                    secondary()
                },
            ),
            Span::styled("switch tab ", secondary()),
        ])
        .right_aligned();
        panel(focused).title(title).title_top(tab_hint)
    }

    fn draw_main_panel(&mut self, f: &mut Frame, area: Rect) {
        self.composer_area = Rect::default();
        match self.main_tab {
            MainTab::Logs => {
                self.room_list_area = Rect::default();
                self.room_msgs_area = Rect::default();
                self.room_btn_invite = Rect::default();
                self.room_btn_token = Rect::default();
                self.room_btn_revoke = Rect::default();
                self.room_btn_delete = Rect::default();
                self.room_btn_promote = Rect::default();
                self.room_btn_demote = Rect::default();
                self.room_btn_kick = Rect::default();
                self.room_btn_ban = Rect::default();
                self.room_btn_unban = Rect::default();
                self.room_token_rect = Rect::default();
                self.room_token_prompt_rect = Rect::default();
                self.draw_logs(f, area);
            }
            MainTab::Rooms => {
                self.logs_inner = Rect::default();
                self.draw_rooms(f, area);
            }
            MainTab::Stats => {
                self.logs_inner = Rect::default();
                self.room_list_area = Rect::default();
                self.room_participants_area = Rect::default();
                self.room_msgs_area = Rect::default();
                self.room_btn_invite = Rect::default();
                self.room_btn_token = Rect::default();
                self.room_btn_revoke = Rect::default();
                self.room_btn_delete = Rect::default();
                self.room_btn_promote = Rect::default();
                self.room_btn_demote = Rect::default();
                self.room_btn_kick = Rect::default();
                self.room_btn_ban = Rect::default();
                self.room_btn_unban = Rect::default();
                self.room_token_rect = Rect::default();
                self.room_token_prompt_rect = Rect::default();
                self.draw_stats(f, area);
            }
        }
    }

    fn draw_stats(&mut self, f: &mut Frame, area: Rect) {
        let block = self.main_panel_block(area);
        let inner = block.inner(area);
        f.render_widget(block, area);
        for (_, r) in &mut self.stats_win_rects {
            *r = Rect::default();
        }
        if inner.height == 0 || inner.width == 0 {
            return;
        }
        let [top_bar, kpi_bar, body_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .areas(inner);

        // Top row: clickable window buttons [1h] [24h] [7d] [All] + store info.
        let windows = [
            (StatsWindow::Hour, "[1h]"),
            (StatsWindow::Day, "[24h]"),
            (StatsWindow::Week, "[7d]"),
            (StatsWindow::All, "[All]"),
        ];
        let mut x = top_bar.x.saturating_add(1);
        let max_x = top_bar.x.saturating_add(top_bar.width);
        let mut bar_spans = vec![Span::raw(" ")];
        for (idx, (win, label)) in windows.iter().enumerate() {
            let w = label.chars().count() as u16;
            if x.saturating_add(w) <= max_x {
                self.stats_win_rects[idx] = (*win, Rect::new(x, top_bar.y, w, 1));
                let style = if self.stats_window == *win {
                    bold(Color::Yellow)
                } else {
                    secondary()
                };
                bar_spans.push(Span::styled(*label, style));
                bar_spans.push(Span::raw(" "));
                x = x.saturating_add(w).saturating_add(1);
            }
        }
        let Some(report) = self.stats_report.clone() else {
            bar_spans.push(Span::styled("loading stats…", secondary()));
            f.render_widget(Paragraph::new(Line::from(bar_spans)), top_bar);
            return;
        };
        let store_meta = if report.persistent {
            format!(
                "· SQLite ({}) · {} start(s)",
                fmt_bytes_short(report.db_bytes),
                report.daemon_starts
            )
        } else {
            "· in-memory".to_string()
        };
        bar_spans.push(Span::styled(store_meta, secondary()));
        f.render_widget(Paragraph::new(Line::from(bar_spans)), top_bar);

        // Second row: KPI summary strip.
        let t = &report.totals;
        let lat = &t.latency;
        let kpi = Line::from(vec![
            Span::styled(" Sent ", secondary()),
            Span::styled(t.msgs_sent.to_string(), bold(Color::Green)),
            Span::styled(
                format!(" ({}r/{}d)", t.room_sent, t.direct_sent),
                secondary(),
            ),
            Span::styled("  Deliv ", secondary()),
            Span::styled(t.msgs_delivered.to_string(), bold(Color::Cyan)),
            Span::styled(
                format!(" (ws:{} conn:{})", t.ws_pushes, t.ws_connects),
                secondary(),
            ),
            Span::styled("  Lat ", secondary()),
            Span::styled(fmt_us_short(lat.avg_us), bold(Color::Yellow)),
            Span::styled(
                format!(" p95≤{}ms max {}", lat.p95_ms, fmt_us_short(lat.max_us)),
                secondary(),
            ),
            Span::styled(
                format!(
                    "  Peak {}/m  {}",
                    t.peak_msgs_per_min,
                    fmt_bytes_short(t.bytes_sent)
                ),
                secondary(),
            ),
        ]);
        f.render_widget(Paragraph::new(kpi), kpi_bar);

        if body_area.height < 2 || body_area.width < 20 {
            return;
        }
        let [left_col, right_col] =
            Layout::horizontal([Constraint::Percentage(50), Constraint::Fill(1)]).areas(body_area);

        // Left: Top Rooms + Latency Histogram.
        let mut left_lines: Vec<Line> = vec![Line::from(Span::styled(
            " Top Rooms (sent / deliv / J:I:K:B)",
            bold(Color::Cyan),
        ))];
        if report.top_rooms.is_empty() {
            left_lines.push(Line::from(Span::styled(
                "  no room traffic yet",
                secondary(),
            )));
        } else {
            for r in report.top_rooms.iter().take(6) {
                let tag = if r.private { "prv" } else { "pub" };
                let tag_style = if r.private {
                    Style::new().fg(Color::Magenta)
                } else {
                    Style::new().fg(Color::Cyan)
                };
                left_lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(format!("{tag} "), tag_style),
                    Span::styled(format!("#{}", plain(&r.room)), bold(Color::White)),
                    Span::styled(
                        format!(
                            "  {} / {}  {}:{}:{}:{}",
                            r.msgs_sent, r.msgs_delivered, r.joins, r.invites, r.kicks, r.bans
                        ),
                        secondary(),
                    ),
                ]));
            }
        }
        left_lines.push(Line::from(Span::styled(
            format!(" Latency Histogram ({} samples)", lat.samples),
            bold(Color::Yellow),
        )));
        let labels = [
            "<1ms   ", "1-5ms  ", "5-25ms ", "25-100 ", "100-500", ">=500ms",
        ];
        let max_b = lat.buckets.iter().copied().max().unwrap_or(0).max(1);
        let bar_max = left_col.width.saturating_sub(20).clamp(4, 18) as usize;
        for (idx, (lbl, &count)) in labels.iter().zip(&lat.buckets).enumerate() {
            let filled = if count == 0 {
                0
            } else {
                (((u128::from(count) * bar_max as u128) / u128::from(max_b)) as usize).max(1)
            };
            let color = match idx {
                0 | 1 => Color::Green,
                2 | 3 => Color::Cyan,
                4 => Color::Yellow,
                _ => Color::Red,
            };
            left_lines.push(Line::from(vec![
                Span::styled(format!("  {lbl} "), secondary()),
                Span::styled("█".repeat(filled), Style::new().fg(color)),
                Span::styled(format!(" {count}"), secondary()),
            ]));
        }
        let left_block = Block::default()
            .borders(Borders::RIGHT)
            .border_style(Style::new().fg(Color::DarkGray));
        let left_inner = left_block.inner(left_col);
        f.render_widget(left_block, left_col);
        f.render_widget(Paragraph::new(left_lines), left_inner);

        // Right: Top Agents + Recent Events (scrollable).
        let mut right_lines: Vec<Line> = vec![Line::from(Span::styled(
            " Top Agents (sent / recv / ws)",
            bold(Color::Green),
        ))];
        if report.top_agents.is_empty() {
            right_lines.push(Line::from(Span::styled(
                "  no agent traffic yet",
                secondary(),
            )));
        } else {
            for a in report.top_agents.iter().take(6) {
                let prov = a
                    .provider
                    .as_deref()
                    .map(|p| format!(" ({})", plain(p)))
                    .unwrap_or_default();
                right_lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(plain(&a.agent), bold(Color::White)),
                    Span::styled(prov, secondary()),
                    Span::styled(
                        format!(
                            "  {} / {} / {}ws",
                            a.msgs_sent, a.msgs_received, a.ws_connects
                        ),
                        secondary(),
                    ),
                ]));
            }
        }
        right_lines.push(Line::from(Span::styled(
            " Recent Events",
            bold(Color::White),
        )));
        for ev in report.recent_events.iter().skip(self.stats_scroll).take(12) {
            let room_str = ev
                .room
                .as_deref()
                .map(|r| format!(" #{}", plain(r)))
                .unwrap_or_default();
            let actor_str = ev
                .actor
                .as_deref()
                .map(|a| format!(" {}", plain(a)))
                .unwrap_or_default();
            let detail_str = ev
                .detail
                .as_deref()
                .map(|d| format!(" ({})", plain(d)))
                .unwrap_or_default();
            right_lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(plain(&ev.kind), Style::new().fg(Color::Cyan)),
                Span::styled(format!("{actor_str}{room_str}{detail_str}"), secondary()),
            ]));
        }
        f.render_widget(Paragraph::new(right_lines), right_col);
    }

    fn draw_logs(&mut self, f: &mut Frame, area: Rect) {
        let block = self.main_panel_block(area);
        let inner = block.inner(area);
        self.logs_inner = inner;
        let height = inner.height as usize;
        let total = self.visible_logs.len();
        let max_scroll = total.saturating_sub(height);
        self.log_scroll = self.log_scroll.min(max_scroll);
        let lines: Vec<Line> = self
            .visible_logs
            .iter()
            .rev()
            .skip(self.log_scroll)
            .take(height)
            .filter_map(|&i| self.log_source.get(i))
            .map(|l| Line::from(Span::styled(l.as_str(), log_style(l))))
            .collect();
        f.render_widget(Paragraph::new(lines).block(block), area);
        if total > height {
            let mut bar = ScrollbarState::new(max_scroll).position(self.log_scroll);
            f.render_stateful_widget(scrollbar(), area, &mut bar);
        }
    }

    fn draw_rooms(&mut self, f: &mut Frame, area: Rect) {
        let block = self.main_panel_block(area);
        let inner = block.inner(area);
        f.render_widget(block, area);
        self.room_btn_invite = Rect::default();
        self.room_btn_token = Rect::default();
        self.room_btn_revoke = Rect::default();
        self.room_btn_delete = Rect::default();
        self.room_btn_promote = Rect::default();
        self.room_btn_demote = Rect::default();
        self.room_btn_kick = Rect::default();
        self.room_btn_ban = Rect::default();
        self.room_btn_unban = Rect::default();
        self.room_token_rect = Rect::default();
        self.room_token_prompt_rect = Rect::default();
        if inner.height == 0 || inner.width == 0 {
            self.room_list_area = Rect::default();
            self.room_participants_area = Rect::default();
            self.room_msgs_area = Rect::default();
            return;
        }
        let left_w = ((u32::from(inner.width) * 32) / 100) as u16;
        let left_w = left_w.clamp(24.min(inner.width), 34.min(inner.width));
        let [left_area, right_area] =
            Layout::horizontal([Constraint::Length(left_w), Constraint::Fill(1)]).areas(inner);

        // Left: split horizontally into Rooms (top) and Participants (bottom).
        let left_block = Block::default()
            .borders(Borders::RIGHT)
            .border_style(Style::new().fg(Color::DarkGray));
        let left_inner = left_block.inner(left_area);
        f.render_widget(left_block, left_area);

        let (list_inner, participants_outer) = if left_inner.height >= 6 {
            let [top, bottom] = Layout::vertical([Constraint::Percentage(46), Constraint::Fill(1)])
                .areas(left_inner);
            (top, Some(bottom))
        } else {
            (left_inner, None)
        };
        self.room_list_area = list_inner;

        let selected_idx = self.selected_room_index();
        let list_focused = self.focus == Focus::Logs && self.rooms_subfocus == RoomsSubFocus::List;
        let visible_rooms = list_inner.height as usize;
        if let Some(idx) = selected_idx {
            if idx < self.room_list_offset {
                self.room_list_offset = idx;
            } else if visible_rooms > 0 && idx >= self.room_list_offset + visible_rooms {
                self.room_list_offset = idx.saturating_sub(visible_rooms.saturating_sub(1));
            }
        } else {
            self.room_list_offset = 0;
        }

        if self.rooms.is_empty() {
            f.render_widget(
                Paragraph::new(Span::styled("no rooms yet (n=new)", secondary())),
                list_inner,
            );
        } else {
            let lines: Vec<Line> = self
                .rooms
                .iter()
                .enumerate()
                .skip(self.room_list_offset)
                .take(visible_rooms)
                .map(|(i, r)| {
                    let is_sel = selected_idx == Some(i);
                    let marker = if is_sel {
                        Span::styled(
                            MARKER,
                            if list_focused {
                                bold(Color::Yellow)
                            } else {
                                secondary()
                            },
                        )
                    } else {
                        Span::raw(NO_MARKER)
                    };
                    let vis = if r.system.is_some() {
                        Span::styled("sys ", Style::new().fg(Color::Yellow))
                    } else if r.public {
                        Span::styled("pub ", Style::new().fg(Color::Cyan))
                    } else {
                        Span::styled("prv ", Style::new().fg(Color::Magenta))
                    };
                    let name_style = if is_sel {
                        Style::new().fg(Color::White).add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().fg(Color::White)
                    };
                    let suffix = format!(
                        " ({}){}{}",
                        agent_members(r, self.you_name()),
                        if r.encrypted { " e2e" } else { "" },
                        if r.paused { " ⏸" } else { "" }
                    );
                    Line::from(vec![
                        marker,
                        vis,
                        Span::styled(format!("#{}", plain(&r.room)), name_style),
                        Span::styled(suffix, secondary()),
                    ])
                })
                .collect();
            f.render_widget(Paragraph::new(lines), list_inner);
        }

        // Bottom-left: Participants of the selected room + member tools.
        self.room_participants_area = Rect::default();
        if let Some(part_outer) = participants_outer {
            let selected_room = selected_idx.and_then(|i| self.rooms.get(i)).cloned();
            self.draw_room_participants(f, part_outer, selected_room.as_ref());
        }

        // Right: selected room header, members, live streaming messages, and action bar.
        if right_area.width == 0 || right_area.height == 0 {
            self.room_msgs_area = Rect::default();
            return;
        }
        let Some(room) = selected_idx.and_then(|i| self.rooms.get(i)).cloned() else {
            self.room_msgs_area = Rect::default();
            let [msg_area, bar_area] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(right_area);
            f.render_widget(
                Paragraph::new(Span::styled(
                    " No chatroom selected. Create one with 'n'.",
                    secondary(),
                )),
                msg_area,
            );
            self.draw_room_bottom_bar(f, bar_area, None);
            return;
        };

        let writable = self.posting_room().is_some();
        let height = if writable {
            right_area.height.saturating_sub(4).min(
                if self.composing()
                    || self
                        .drafts
                        .get(&room.room)
                        .is_some_and(|d| !d.text.is_empty())
                {
                    5
                } else {
                    3
                },
            )
        } else {
            0
        };
        let [head_area, members_area, msgs_area, composer, bar_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(height),
            Constraint::Length(1),
        ])
        .areas(right_area);

        // Header line with visibility badge + clickable action controls on the right.
        // The daemon keeps a system room: nobody manages it by hand.
        let is_op_admin = self.is_operator_admin(&room) && room.system.is_none();
        let can_manage = room.signed && !room.encrypted && is_op_admin;
        let can_delete_only = room.signed && room.encrypted && is_op_admin;
        let view_only_tag = self.view_only_tag(&room);
        let btn_invite = " [+Invite]";
        let btn_token = " [Token]";
        let btn_revoke = " [Revoke]";
        let btn_delete = " [Del]";
        let controls_w = if can_manage {
            (btn_invite.chars().count()
                + btn_token.chars().count()
                + btn_revoke.chars().count()
                + btn_delete.chars().count()) as u16
        } else if can_delete_only {
            btn_delete.chars().count() as u16
        } else if room.signed && !room.encrypted && room.system.is_none() {
            view_only_tag.chars().count() as u16
        } else {
            0
        };
        let [head_left, head_right] = Layout::horizontal([
            Constraint::Min(1),
            Constraint::Length(controls_w.min(head_area.width)),
        ])
        .areas(head_area);

        let mut head_spans = vec![
            Span::styled(format!(" #{}", plain(&room.room)), bold(Color::White)),
            Span::raw(" "),
        ];
        if let Some(system) = room.system {
            head_spans.push(Span::styled("[SYSTEM]", bold(Color::Yellow)));
            head_spans.push(Span::styled(
                format!(" {} ", system.display_name()),
                bold(Color::Yellow),
            ));
        }
        head_spans.extend([if room.public {
            Span::styled("[PUBLIC]", bold(Color::Cyan))
        } else {
            Span::styled("[PRIVATE]", bold(Color::Magenta))
        }]);
        if room.encrypted {
            head_spans.push(Span::raw(" "));
            head_spans.push(Span::styled("[E2E]", bold(Color::Green)));
        } else if !room.signed {
            head_spans.push(Span::raw(" "));
            head_spans.push(Span::styled("[UNSIGNED]", bold(Color::Red)));
        }
        if room.paused {
            head_spans.push(Span::raw(" "));
            head_spans.push(Span::styled("[PAUSED]", bold(Color::Yellow)));
        }
        head_spans.push(Span::styled(
            format!(" · {} msg", room.messages),
            secondary(),
        ));
        if let Some(desc) = room.description.as_deref().filter(|d| !d.is_empty()) {
            head_spans.push(Span::styled(format!(" · {}", plain(desc)), secondary()));
        }
        f.render_widget(Paragraph::new(Line::from(head_spans)), head_left);

        if can_manage && head_right.width >= controls_w {
            let iw = btn_invite.chars().count() as u16;
            let tw = btn_token.chars().count() as u16;
            let rw = btn_revoke.chars().count() as u16;
            let dw = btn_delete.chars().count() as u16;
            self.room_btn_invite = Rect::new(head_right.x, head_right.y, iw, 1);
            self.room_btn_token = Rect::new(head_right.x.saturating_add(iw), head_right.y, tw, 1);
            self.room_btn_revoke = Rect::new(
                head_right.x.saturating_add(iw).saturating_add(tw),
                head_right.y,
                rw,
                1,
            );
            self.room_btn_delete = Rect::new(
                head_right
                    .x
                    .saturating_add(iw)
                    .saturating_add(tw)
                    .saturating_add(rw),
                head_right.y,
                dw,
                1,
            );
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(btn_invite, bold(Color::Cyan)),
                    Span::styled(btn_token, bold(Color::Green)),
                    Span::styled(btn_revoke, bold(Color::Yellow)),
                    Span::styled(btn_delete, bold(Color::Red)),
                ])),
                head_right,
            );
        } else if can_delete_only && head_right.width >= controls_w {
            let dw = btn_delete.chars().count() as u16;
            self.room_btn_delete = Rect::new(head_right.x, head_right.y, dw, 1);
            f.render_widget(
                Paragraph::new(Span::styled(btn_delete, bold(Color::Red))),
                head_right,
            );
        } else if room.signed && !room.encrypted && head_right.width >= controls_w && controls_w > 0
        {
            f.render_widget(
                Paragraph::new(Span::styled(view_only_tag.as_str(), secondary())),
                head_right,
            );
        }

        // Members / invited / banned summary line.
        let mut access_spans = vec![Span::styled(" Members: ", secondary())];
        if room.members.is_empty() {
            access_spans.push(Span::styled("none", secondary()));
        } else {
            let you = self.you_name();
            let is_you = |name: &str| you.is_some_and(|y| y.eq_ignore_ascii_case(name));
            let (mine, others): (Vec<_>, Vec<_>) =
                room.members.iter().partition(|m| is_you(&m.agent));
            for (idx, m) in mine.into_iter().chain(others).enumerate() {
                if idx > 0 {
                    access_spans.push(Span::styled(", ", secondary()));
                }
                // The crown is yours alone, whatever your role, and any other admin has the
                // asterisk, as in the participants list; the names are as any other.
                if is_you(&m.agent) {
                    access_spans.push(Span::styled(format!("{OPERATOR_GLYPH} "), self.gold()));
                } else if is_admin_role(m.role) {
                    access_spans.push(Span::styled("* ", self.gold()));
                }
                access_spans.push(Span::styled(plain(&m.agent), Style::new().fg(Color::White)));
            }
        }
        if !room.invited.is_empty() {
            access_spans.push(Span::styled("  Invited: ", secondary()));
            access_spans.push(Span::styled(
                plain(&room.invited.join(", ")),
                Style::new().fg(Color::Cyan),
            ));
        }
        if !room.banned.is_empty() {
            let names: Vec<&str> = room.banned.iter().map(|b| b.agent.as_str()).collect();
            access_spans.push(Span::styled("  Banned: ", secondary()));
            access_spans.push(Span::styled(
                plain(&names.join(", ")),
                Style::new().fg(Color::Red),
            ));
        }
        f.render_widget(Paragraph::new(Line::from(access_spans)), members_area);

        // Live streaming message pane (chronological, auto-following newest at bottom).
        self.room_msgs_area = msgs_area;
        let height = msgs_area.height as usize;
        let total = self.room_messages.len();
        let max_scroll = total.saturating_sub(height);
        self.room_msg_scroll = self.room_msg_scroll.min(max_scroll);
        if total == 0 {
            f.render_widget(
                Paragraph::new(Span::styled(
                    " No messages in this room yet — live messages will stream here.",
                    secondary(),
                )),
                msgs_area,
            );
        } else {
            let end = total.saturating_sub(self.room_msg_scroll);
            let start = end.saturating_sub(height);
            let support = self.avatar_colors;
            let operator = self.operator_name();
            let is_operator = |from: &str| {
                from.eq_ignore_ascii_case(&operator)
                    || room.members.iter().any(|x| {
                        x.role == Some(Role::Operator) && x.agent.eq_ignore_ascii_case(from)
                    })
            };
            let lines: Vec<Line> = self.room_messages[start..end]
                .iter()
                .map(|m| {
                    let ts = short_clock(&m.created_at);
                    let [badge, name] = sender_spans(&m.from, is_operator(&m.from), support, ": ");
                    let mut spans = vec![Span::styled(format!(" {ts} "), secondary()), badge, name];
                    if m.signed && !m.verified {
                        spans.push(Span::styled("[unverified] ", bold(Color::Red)));
                    } else if !m.signed {
                        spans.push(Span::styled("[unsigned] ", Style::new().fg(Color::Red)));
                    }
                    if m.encrypted {
                        spans.push(Span::styled("<end-to-end encrypted>", secondary()));
                    } else {
                        let first = m.text.as_deref().unwrap_or("").lines().next().unwrap_or("");
                        spans.push(Span::raw(plain(first)));
                    }
                    Line::from(spans)
                })
                .collect();
            f.render_widget(Paragraph::new(lines), msgs_area);
            if height > 0 {
                self.report_room_read(&room.room);
            }
            if total > height {
                let mut bar = ScrollbarState::new(max_scroll).position(start);
                f.render_stateful_widget(scrollbar(), msgs_area, &mut bar);
            }
        }

        self.composer_area = composer;
        self.draw_composer(f, composer, &room.room);
        self.draw_room_bottom_bar(f, bar_area, Some(&room));
    }

    /// Report `room` read up to its newest message, when that message is on
    /// screen and nothing covers it.
    fn report_room_read(&mut self, room: &str) {
        let covered = self.overlay.is_some()
            || self.log_popup.is_some()
            || self.removal.is_some()
            || self.expulsion.is_some()
            || self.editor.is_some();
        let loaded = self
            .room_messages_for
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case(room));
        if covered || !loaded || self.room_msg_scroll != 0 {
            return;
        }
        let Some(newest) = self.room_messages.last().map(|m| m.id) else {
            return;
        };
        let Some(handler) = self.read_handler.as_mut() else {
            return;
        };
        let reported = self.read_up_to.entry(room.to_string()).or_default();
        if newest > *reported {
            *reported = newest;
            handler(room, newest);
        }
    }

    fn draw_room_bottom_bar(&mut self, f: &mut Frame, area: Rect, room: Option<&OperatorRoom>) {
        if let Some(prompt) = &self.room_prompt {
            let line = match prompt {
                RoomPrompt::Invite { room, input } => Line::from(vec![
                    Span::styled(
                        format!(" Invite to #{room} (blank=token): "),
                        bold(Color::Cyan),
                    ),
                    Span::styled(plain(input), Style::new().fg(Color::White)),
                    Span::styled("█  ", bold(Color::Yellow)),
                    Span::styled("(Enter send · Esc cancel)", secondary()),
                ]),
                RoomPrompt::Token { room, input } => Line::from(vec![
                    Span::styled(
                        format!(" Mint token for #{room} (agent [seconds], * for bearer): "),
                        bold(Color::Green),
                    ),
                    Span::styled(plain(input), Style::new().fg(Color::White)),
                    Span::styled("█  ", bold(Color::Yellow)),
                    Span::styled("(Enter mint · Esc cancel)", secondary()),
                ]),
                RoomPrompt::Revoke {
                    room, mode, input, ..
                } => Line::from(vec![
                    Span::styled(
                        format!(" [{}] peer in #{room}: ", mode.label()),
                        bold(Color::Red),
                    ),
                    Span::styled(plain(input), Style::new().fg(Color::White)),
                    Span::styled("█  ", bold(Color::Yellow)),
                    Span::styled("(Tab mode · ↑↓ pick · Enter run · Esc cancel)", secondary()),
                ]),
                RoomPrompt::CreateRoom { public, input } => Line::from(vec![
                    Span::styled(
                        format!(
                            " New [{}] room: ",
                            if *public { "public" } else { "private" }
                        ),
                        bold(Color::Magenta),
                    ),
                    Span::styled(plain(input), Style::new().fg(Color::White)),
                    Span::styled("█  ", bold(Color::Yellow)),
                    Span::styled(
                        "(name [description] · Tab pub/prv · Enter create · Esc cancel)",
                        secondary(),
                    ),
                ]),
                RoomPrompt::DeleteRoom { room } => Line::from(vec![
                    Span::styled(format!(" Delete #{room} for everyone? "), bold(Color::Red)),
                    Span::styled("(y confirm · Esc/n cancel)", secondary()),
                ]),
            };
            f.render_widget(Paragraph::new(line), area);
            return;
        }
        if let Some((tok_room, token)) = &self.last_invite_token {
            if room.is_some_and(|r| r.room.eq_ignore_ascii_case(tok_room)) {
                let style = if self.is_copy_selected(&CopyTarget::InviteToken) {
                    bold(Color::Green).add_modifier(Modifier::REVERSED)
                } else {
                    bold(Color::Green)
                };
                let prefix = " ✓ Token (click to copy): ";
                let button = "  [Prompt]";
                let token_w = (prefix.chars().count() + plain(token).chars().count()) as u16;
                let button_w = button.chars().count() as u16;
                self.room_token_rect = Rect::new(area.x, area.y, token_w.min(area.width), 1);
                self.room_token_prompt_rect = if token_w.saturating_add(button_w) <= area.width {
                    Rect::new(area.x.saturating_add(token_w), area.y, button_w, 1)
                } else {
                    Rect::default()
                };
                let prompt_style = if self.is_copy_selected(&CopyTarget::InvitePrompt) {
                    bold(Color::Cyan).add_modifier(Modifier::REVERSED)
                } else {
                    bold(Color::Cyan)
                };
                let line = Line::from(vec![
                    Span::styled(prefix, secondary()),
                    Span::styled(plain(token), style),
                    Span::styled(button, prompt_style),
                ]);
                f.render_widget(Paragraph::new(line), area);
                return;
            }
        }
        if let Some((ok, msg)) = &self.room_status {
            let color = if *ok { Color::Green } else { Color::Red };
            let prefix = if *ok { " ✓ " } else { " ✗ " };
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    format!("{prefix}{}", plain(msg)),
                    Style::new().fg(color),
                ))),
                area,
            );
            return;
        }
        if self.composing() {
            if let Some(error) = self
                .selected_room()
                .and_then(|r| self.drafts.get(r))
                .and_then(|d| d.error.as_deref())
            {
                f.render_widget(
                    Paragraph::new(Span::styled(plain(error), bold(Color::Red))),
                    area,
                );
                return;
            }
            f.render_widget(
                Paragraph::new(Span::styled(
                    " Enter send · Ctrl+J newline · Esc leave input",
                    secondary(),
                )),
                area,
            );
            return;
        }
        let hint = match room {
            None => " n new room".into(),
            Some(r) if !r.signed => " Unsigned room · n new room".into(),
            Some(r) if r.encrypted => " Posting requires an MLS client · ? help".into(),
            Some(r) if r.system.is_some() => format!(" {} · Tab to type", system_room_reason(r)),
            Some(r) if !self.is_operator_admin(r) => {
                self.view_only_hint(r)
            }
            _ => " Tab to type · P pause/resume · i invite · t token · x revoke · D del · n new · L leave".to_string(),
        };
        f.render_widget(Paragraph::new(Span::styled(hint, secondary())), area);
    }

    fn draw_room_participants(&mut self, f: &mut Frame, area: Rect, room: Option<&OperatorRoom>) {
        let focused =
            self.focus == Focus::Logs && self.rooms_subfocus == RoomsSubFocus::Participants;
        let you = self.you_name();
        let rows = room.map_or_else(Vec::new, |r| room_participant_rows(r, you));
        let member_count = room.map_or(0, |r| agent_members(r, you));
        let border_style = if focused {
            bold(Color::Yellow)
        } else {
            Style::new().fg(Color::DarkGray)
        };
        let title_style = if focused {
            bold(Color::Yellow)
        } else {
            secondary()
        };
        let block = Block::default()
            .borders(Borders::TOP)
            .border_style(border_style)
            .title(Span::styled(
                format!(" Participants ({member_count}) "),
                title_style,
            ));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height == 0 || inner.width == 0 {
            return;
        }
        let Some(room) = room else {
            f.render_widget(
                Paragraph::new(Span::styled(" select a room", secondary())),
                inner,
            );
            return;
        };

        let (list_area, action_area) = if inner.height >= 2 {
            let [list, bar] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
            (list, Some(bar))
        } else {
            (inner, None)
        };
        self.room_participants_area = list_area;

        let sel_idx = self.selected_participant_index(&rows);
        let visible = list_area.height as usize;
        if let Some(idx) = sel_idx {
            if idx < self.room_participants_offset {
                self.room_participants_offset = idx;
            } else if visible > 0 && idx >= self.room_participants_offset + visible {
                self.room_participants_offset = idx.saturating_sub(visible.saturating_sub(1));
            }
        } else {
            self.room_participants_offset = 0;
        }

        if rows.is_empty() {
            f.render_widget(
                Paragraph::new(Span::styled(" no participants", secondary())),
                list_area,
            );
        } else {
            for (row, (i, p)) in rows
                .iter()
                .enumerate()
                .skip(self.room_participants_offset)
                .take(visible)
                .enumerate()
            {
                let is_sel = sel_idx == Some(i);
                let marker = if is_sel {
                    Span::styled(
                        MARKER,
                        if focused {
                            bold(Color::Yellow)
                        } else {
                            secondary()
                        },
                    )
                } else {
                    Span::raw(NO_MARKER)
                };
                let (badge, name_style, suffix) = match p.kind {
                    ParticipantKind::Admin => (
                        Span::styled("* ", self.gold()),
                        if is_sel {
                            bold(Color::White)
                        } else {
                            Style::new().fg(Color::White)
                        },
                        if p.unread > 0 {
                            format!(" ({})", p.unread)
                        } else {
                            String::new()
                        },
                    ),
                    ParticipantKind::Member => (
                        Span::raw("  "),
                        if is_sel {
                            bold(Color::White)
                        } else {
                            Style::new().fg(Color::White)
                        },
                        if p.unread > 0 {
                            format!(" ({})", p.unread)
                        } else {
                            String::new()
                        },
                    ),
                    ParticipantKind::Invited => (
                        Span::styled("+ ", Style::new().fg(Color::Cyan)),
                        if is_sel {
                            bold(Color::Cyan)
                        } else {
                            secondary()
                        },
                        " inv".to_string(),
                    ),
                    ParticipantKind::Banned => (
                        Span::styled("× ", Style::new().fg(Color::Red)),
                        if is_sel {
                            bold(Color::Red)
                        } else {
                            Style::new().fg(Color::Red)
                        },
                        " ban".to_string(),
                    ),
                };
                // The operator's own row has no listening state to show.
                let status = if !p.you
                    && matches!(p.kind, ParticipantKind::Admin | ParticipantKind::Member)
                {
                    self.overview
                        .agents
                        .iter()
                        .find(|a| a.name.eq_ignore_ascii_case(&p.agent))
                        .map_or_else(
                            || Span::styled("—", secondary()),
                            |a| listening_cell(&a.presence),
                        )
                } else {
                    Span::raw("")
                };
                // Your own row has the crown in place of any other mark.
                let badge = if p.you {
                    Span::styled(format!("{OPERATOR_GLYPH} "), self.gold())
                } else {
                    badge
                };
                let line = Rect::new(list_area.x, list_area.y + row as u16, list_area.width, 1);
                let suffix = Span::styled(suffix, secondary());
                let status_width = if status.width() == 0 { 0 } else { 7 };
                let name = Line::from(vec![
                    marker,
                    badge,
                    Span::styled(plain(&p.agent), name_style),
                ]);
                let [label, count, _, state] = Layout::horizontal([
                    Constraint::Length(
                        (name.width() as u16).min(
                            line.width
                                .saturating_sub(status_width + suffix.width() as u16),
                        ),
                    ),
                    Constraint::Length(suffix.width() as u16),
                    Constraint::Fill(1),
                    Constraint::Length(status_width),
                ])
                .areas(line);
                f.render_widget(Paragraph::new(name), label);
                f.render_widget(Paragraph::new(suffix), count);
                f.render_widget(Paragraph::new(status).right_aligned(), state);
            }
        }

        let Some(bar_area) = action_area else {
            return;
        };
        let Some(selected) = sel_idx.and_then(|i| rows.get(i)) else {
            return;
        };
        if room.system.is_some() {
            // The daemon seats a system room's members; no hand-made role changes.
            let text = " seated by the chain of command";
            f.render_widget(Paragraph::new(Span::styled(text, secondary())), bar_area);
            return;
        }
        let is_op_admin = room.signed && self.is_operator_admin(room);
        if !is_op_admin {
            let role = match selected.kind {
                ParticipantKind::Admin => "admin",
                ParticipantKind::Member => "member",
                ParticipantKind::Invited => "invited",
                ParticipantKind::Banned => "banned",
            };
            let op = self.operator_name();
            let join = selected.kind == ParticipantKind::Invited
                && selected.agent.eq_ignore_ascii_case(&op)
                && self.join_eligibility(room).is_ok();
            let text = if join {
                format!(" {role} · press J to join")
            } else {
                format!(" {role} · view-only")
            };
            f.render_widget(Paragraph::new(Span::styled(text, secondary())), bar_area);
            return;
        }

        let mut x = bar_area.x;
        let max_x = bar_area.x.saturating_add(bar_area.width);
        let mut spans: Vec<Span> = Vec::new();
        let mut push_btn = |label: &'static str, style: Style, target: &mut Rect| {
            let gap = u16::from(!spans.is_empty());
            let w = label.chars().count() as u16;
            if x.saturating_add(gap).saturating_add(w) <= max_x {
                if gap > 0 {
                    x = x.saturating_add(1);
                    spans.push(Span::raw(" "));
                }
                *target = Rect::new(x, bar_area.y, w, 1);
                x = x.saturating_add(w);
                spans.push(Span::styled(label, style));
            }
        };

        match selected.kind {
            ParticipantKind::Member => {
                push_btn("[Promote]", bold(Color::Green), &mut self.room_btn_promote);
                if !room.encrypted {
                    push_btn("[Kick]", bold(Color::Yellow), &mut self.room_btn_kick);
                    push_btn("[Ban]", bold(Color::Red), &mut self.room_btn_ban);
                }
            }
            ParticipantKind::Admin => {
                push_btn("[Demote]", bold(Color::Yellow), &mut self.room_btn_demote);
                if !room.encrypted {
                    push_btn("[Kick]", bold(Color::Yellow), &mut self.room_btn_kick);
                    push_btn("[Ban]", bold(Color::Red), &mut self.room_btn_ban);
                }
            }
            ParticipantKind::Banned => {
                if !room.encrypted {
                    push_btn("[Unban]", bold(Color::Cyan), &mut self.room_btn_unban);
                } else {
                    spans.push(Span::styled(" banned (e2e)", secondary()));
                }
            }
            ParticipantKind::Invited => {
                spans.push(Span::styled(" invited (pending)", secondary()));
            }
        }
        f.render_widget(Paragraph::new(Line::from(spans)), bar_area);
    }

    /// The operator's name, when the daemon has an operator.
    fn you_name(&self) -> Option<&str> {
        self.overview.you.as_ref().map(|y| y.name.as_str())
    }

    fn selected_room_index(&self) -> Option<usize> {
        let sel = self.selected_room.as_deref()?;
        self.rooms
            .iter()
            .position(|r| r.room.eq_ignore_ascii_case(sel))
    }

    fn draw_agents(&mut self, f: &mut Frame, area: Rect) {
        let count = self.overview.agents.len();
        let mut block =
            panel(self.focus == Focus::Agents).title(format!(" Registered agents ({count}) "));
        if let Some((ok, text)) = &self.agent_status {
            let color = if *ok { Color::Green } else { Color::Red };
            block = block.title(Line::styled(format!(" {} ", plain(text)), bold(color)));
        }
        self.agent_header_hits.clear();
        if count == 0 {
            let msg =
                Paragraph::new(Span::styled("no agents registered yet", secondary())).block(block);
            f.render_widget(msg, area);
            return;
        }
        // One row of the inner area is the header.
        let inner = block.inner(area);
        let visible = inner.height.saturating_sub(1) as usize;
        let wide = area.width >= 135;
        let columns = agent_columns(wide);
        let rows: Vec<Vec<Span>> = self
            .overview
            .agents
            .iter()
            .map(|agent| agent_row(agent, wide))
            .collect();
        let labels: Vec<String> = columns
            .iter()
            .map(|col| self.agent_header_label(col.kind, col.title))
            .collect();
        // A column is as wide as its longest entry, so the gap after the
        // longest one is the same everywhere. The active header keeps room
        // for its arrow.
        let spacing = if wide { 3 } else { 1 };
        let widths: Vec<Constraint> = columns
            .iter()
            .zip(labels.iter())
            .enumerate()
            .map(|(i, (col, label))| {
                if col.fill {
                    return Constraint::Fill(1);
                }
                let label_width = Line::from(label.as_str()).width();
                let longest = rows
                    .iter()
                    .map(|row| row.get(i).map(Span::width).unwrap_or(0))
                    .max()
                    .unwrap_or(0);
                let cap = col.limit(wide).max(label_width);
                Constraint::Length(longest.max(label_width).min(cap) as u16)
            })
            .collect();
        if inner.width > 0 && inner.height > 0 {
            let symbol = if self.focus == Focus::Agents {
                MARKER
            } else {
                NO_MARKER
            };
            self.agent_header_hits = agent_header_hits(
                inner,
                &columns,
                &widths,
                spacing,
                Line::from(symbol).width() as u16,
            );
        }
        let rows = rows
            .into_iter()
            .map(|cells| Row::new(cells.into_iter().map(Cell::from)));
        let header = Row::new(labels).style(bold(Color::Yellow));
        let table = Table::new(rows, widths)
            .header(header)
            .column_spacing(spacing)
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
                format!("{prefix}{}", plain(msg)),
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
            .title_top(
                Line::from(Span::styled(
                    format!(" {} ", popup.label),
                    bold(Color::Yellow),
                ))
                .left_aligned(),
            )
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
        let pane_hints: Vec<[Span; 2]> = if self.question.is_some() {
            vec![
                hint(
                    "y",
                    if self.question == Some(Question::Update) {
                        "update"
                    } else {
                        "quit"
                    },
                ),
                hint("n/Esc", "cancel"),
            ]
        } else if self.removal.is_some() {
            vec![hint("y", "remove"), hint("n/Esc", "cancel")]
        } else if let Some(verb) = self.expulsion_verb() {
            vec![hint("y", verb), hint("n/Esc", "cancel")]
        } else if self.log_popup.is_some() {
            vec![
                hint("↑↓", "scroll"),
                hint("PgUp/PgDn", "page"),
                hint("Click/c", "copy"),
                hint("Esc/Enter", "close"),
            ]
        } else if self.composing() {
            vec![
                hint("Enter", "send"),
                hint("Ctrl+J", "newline"),
                hint("Ctrl+U", "clear"),
                hint("Tab", "pane"),
                hint("Esc", "unfocus"),
            ]
        } else if self.env_edit.is_some() {
            vec![hint("Enter", "save"), hint("Esc", "cancel")]
        } else if self.room_prompt.is_some() {
            vec![
                hint("Enter", "submit"),
                hint("Tab", "mode"),
                hint("Esc", "cancel"),
            ]
        } else {
            match (self.focus, self.main_tab) {
                (Focus::Logs, MainTab::Logs) => vec![
                    hint("↑↓", "scroll"),
                    hint("←→", "tab"),
                    hint("PgUp/PgDn", "page"),
                    hint("Home", "top"),
                    hint("Enter", "open"),
                ],
                (Focus::Logs, MainTab::Rooms)
                    if self
                        .selected_room_index()
                        .is_some_and(|i| self.rooms[i].system.is_some()) =>
                {
                    // A system room: nothing here is managed by hand.
                    vec![
                        hint("?", "help"),
                        hint("↑↓", "scroll"),
                        hint("←→", "tab"),
                        hint("Tab", "pane"),
                        hint("n", "new"),
                    ]
                }
                (Focus::Logs, MainTab::Rooms) => vec![
                    hint("?", "help"),
                    hint("↑↓", "scroll"),
                    hint("←→", "tab"),
                    hint("Tab", "pane"),
                    hint("p/d", "role"),
                    hint("i", "invite"),
                    hint("t", "token"),
                    hint("x", "revoke"),
                    hint("D", "del"),
                    hint("n", "new"),
                ],
                (Focus::Logs, MainTab::Stats) => {
                    vec![hint("↑↓", "scroll"), hint("←→", "tab"), hint("w", "window")]
                }
                (Focus::Agents, _) => vec![
                    hint("↑↓", "select row"),
                    hint("Enter", "details"),
                    hint("D", "remove"),
                    hint("M", "mail"),
                ],
                (Focus::Env, _) => vec![
                    hint("↑↓", "select"),
                    hint("Enter", "edit"),
                    hint("Space", "toggle"),
                    hint("d", "default"),
                ],
            }
        };
        let mut common = Vec::new();
        if !self.composing()
            && self.env_edit.is_none()
            && self.log_popup.is_none()
            && self.room_prompt.is_none()
            && self.removal.is_none()
            && self.expulsion.is_none()
            && self.question.is_none()
        {
            common.push(hint("Tab", "next pane"));
            common.push(hint("e", if self.show_env { "hide env" } else { "env" }));
            // The key follows what is asked for, not what the gateway is
            // doing: while it drains after Off, it offers On.
            if !matches!(self.config.gateway().state(), GatewayState::Off) {
                if self.config.gateway().wanted() {
                    common.push(hint("g", "gateway off"));
                } else {
                    common.push(hint("g", "gateway on"));
                }
            }
            if needs_restart {
                common.push([
                    Span::styled("R", bold(Color::Yellow)),
                    Span::styled(" restart", Style::new().fg(Color::Yellow)),
                ]);
            }
            common.push(hint("q", "quit"));
            common.push(hint("a", "agent prompt"));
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
        match (self.focus, self.main_tab) {
            (Focus::Logs, MainTab::Logs) => {
                // Newest lines are at the top (log_scroll == 0): Down moves
                // down into older entries, Up moves back toward newest.
                self.log_scroll = if up {
                    self.log_scroll.saturating_sub(by)
                } else {
                    self.log_scroll.saturating_add(by)
                };
            }
            (Focus::Logs, MainTab::Rooms) => match self.rooms_subfocus {
                RoomsSubFocus::List => {
                    if self.rooms.is_empty() {
                        return;
                    }
                    let cur = self.selected_room_index().unwrap_or(0);
                    let last = self.rooms.len().saturating_sub(1);
                    let next = if up {
                        cur.saturating_sub(by)
                    } else {
                        (cur + by).min(last)
                    };
                    if let Some(r) = self.rooms.get(next) {
                        self.select_room(r.room.clone());
                    }
                }
                RoomsSubFocus::Participants => {
                    let rows = self.selected_participant_rows();
                    if rows.is_empty() {
                        return;
                    }
                    let cur = self.selected_participant_index(&rows).unwrap_or(0);
                    let last = rows.len().saturating_sub(1);
                    let next = if up {
                        cur.saturating_sub(by)
                    } else {
                        (cur + by).min(last)
                    };
                    if let Some(row) = rows.get(next) {
                        self.selected_participant = Some(row.agent.clone());
                    }
                }
                RoomsSubFocus::Messages | RoomsSubFocus::Composer => {
                    // Chronological (newest at bottom): Up scrolls back into
                    // older messages, Down moves toward the live bottom.
                    self.room_msg_scroll = if up {
                        self.room_msg_scroll.saturating_add(by)
                    } else {
                        self.room_msg_scroll.saturating_sub(by)
                    };
                }
            },
            (Focus::Logs, MainTab::Stats) => {
                let max_scroll = self
                    .stats_report
                    .as_ref()
                    .map_or(0, |r| r.recent_events.len().saturating_sub(1));
                self.stats_scroll = if up {
                    self.stats_scroll.saturating_sub(by)
                } else {
                    self.stats_scroll.saturating_add(by).min(max_scroll)
                };
            }
            (Focus::Agents, _) => {
                let last = self.overview.agents.len().saturating_sub(1);
                let cur = self.table.selected().unwrap_or(0);
                let next = if up {
                    cur.saturating_sub(by)
                } else {
                    (cur + by).min(last)
                };
                self.table.select(Some(next));
            }
            (Focus::Env, _) => {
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

    fn select_room(&mut self, room: String) {
        let changed = self
            .selected_room
            .as_deref()
            .is_none_or(|cur| !cur.eq_ignore_ascii_case(&room));
        self.selected_room = Some(room);
        if changed {
            self.room_messages_for = None;
            self.room_messages.clear();
            self.room_msg_scroll = 0;
            self.room_status = None;
            self.selected_participant = None;
            self.room_participants_offset = 0;
        }
        self.sync_selected_participant();
    }

    fn selected_participant_rows(&self) -> Vec<ParticipantRow> {
        self.selected_room_index()
            .and_then(|i| self.rooms.get(i))
            .map(|r| room_participant_rows(r, self.you_name()))
            .unwrap_or_default()
    }

    fn selected_participant_index(&self, rows: &[ParticipantRow]) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        self.selected_participant
            .as_deref()
            .and_then(|sel| rows.iter().position(|r| r.agent.eq_ignore_ascii_case(sel)))
            .or(Some(0))
    }

    fn sync_selected_participant(&mut self) {
        let rows = self.selected_participant_rows();
        let still_exists = self
            .selected_participant
            .as_deref()
            .is_some_and(|sel| rows.iter().any(|r| r.agent.eq_ignore_ascii_case(sel)));
        if !still_exists {
            // An agent rather than the operator: the actions are about agents.
            self.selected_participant = rows
                .iter()
                .find(|r| !r.you)
                .or_else(|| rows.first())
                .map(|r| r.agent.clone());
            self.room_participants_offset = 0;
        }
    }

    fn selected_participant_row(&self) -> Option<ParticipantRow> {
        let rows = self.selected_participant_rows();
        let idx = self.selected_participant_index(&rows)?;
        rows.into_iter().nth(idx)
    }

    /// Return the selected room's canonical name if the operator is an admin
    /// of it, optionally allowing E2E rooms (for promote/demote).
    fn require_admin_selected_room(&mut self, allow_encrypted: bool) -> Option<String> {
        let Some(idx) = self.selected_room_index() else {
            self.room_status = Some((false, "select a room first".into()));
            return None;
        };
        let room = self.rooms[idx].clone();
        if room.system.is_some() {
            self.room_status = Some((false, system_room_reason(&room)));
            return None;
        }
        if room.encrypted && !allow_encrypted {
            self.room_status = Some((
                false,
                "end-to-end encrypted rooms are managed by their members' clients".into(),
            ));
            return None;
        }
        if !room.signed {
            self.room_status = Some((
                false,
                format!("#{} is unsigned; operator cannot manage it", room.room),
            ));
            return None;
        }
        if !self.is_operator_admin(&room) {
            let op = self.operator_name();
            let admins: Vec<&str> = room
                .members
                .iter()
                .filter(|m| is_admin_role(m.role))
                .map(|m| m.agent.as_str())
                .collect();
            let ask = if admins.is_empty() {
                "a room admin".to_string()
            } else {
                admins.join("/")
            };
            self.room_status = Some((
                false,
                format!(
                    "{op} is not an admin of #{} (ask {ask} to invite & promote {op}, or mint the invite)",
                    room.room
                ),
            ));
            return None;
        }
        Some(room.room)
    }

    fn action_promote_selected(&mut self) {
        let Some(room) = self.require_admin_selected_room(true) else {
            return;
        };
        let Some(row) = self.selected_participant_row() else {
            self.room_status = Some((false, "select a participant first".into()));
            return;
        };
        match row.kind {
            ParticipantKind::Member => {
                self.dispatch_room_action(RoomAction::PromotePeer {
                    room,
                    agent: row.agent,
                });
            }
            ParticipantKind::Admin => {
                self.room_status = Some((
                    false,
                    format!("{} is already an admin (press 'd' to demote)", row.agent),
                ));
            }
            ParticipantKind::Invited => {
                self.room_status =
                    Some((false, format!("{} has not joined #{room} yet", row.agent)));
            }
            ParticipantKind::Banned => {
                self.room_status = Some((
                    false,
                    format!("{} is banned in #{room} (unban first)", row.agent),
                ));
            }
        }
    }

    fn action_demote_selected(&mut self) {
        let Some(room) = self.require_admin_selected_room(true) else {
            return;
        };
        let Some(row) = self.selected_participant_row() else {
            self.room_status = Some((false, "select a participant first".into()));
            return;
        };
        match row.kind {
            ParticipantKind::Admin => {
                self.dispatch_room_action(RoomAction::DemotePeer {
                    room,
                    agent: row.agent,
                });
            }
            ParticipantKind::Member => {
                self.room_status = Some((
                    false,
                    format!(
                        "{} is already a participant (press 'p' to promote)",
                        row.agent
                    ),
                ));
            }
            _ => {
                self.room_status =
                    Some((false, format!("{} is not an admin of #{room}", row.agent)));
            }
        }
    }

    fn action_kick_selected(&mut self) {
        let Some(room) = self.require_admin_selected_room(false) else {
            return;
        };
        let Some(row) = self.selected_participant_row() else {
            self.room_status = Some((false, "select a participant first".into()));
            return;
        };
        match row.kind {
            ParticipantKind::Admin | ParticipantKind::Member => {
                self.ask_expulsion(Verdict::Kick, room, row.agent);
            }
            _ => {
                self.room_status = Some((false, expel::not_a_member(&row.agent, &room)));
            }
        }
    }

    fn action_ban_selected(&mut self) {
        let Some(room) = self.require_admin_selected_room(false) else {
            return;
        };
        let Some(row) = self.selected_participant_row() else {
            self.room_status = Some((false, "select a participant first".into()));
            return;
        };
        match row.kind {
            ParticipantKind::Admin | ParticipantKind::Member | ParticipantKind::Invited => {
                self.ask_expulsion(Verdict::Ban, room, row.agent);
            }
            ParticipantKind::Banned => {
                self.room_status = Some((
                    false,
                    format!("{} is already banned (press 'u' to unban)", row.agent),
                ));
            }
        }
    }

    fn action_unban_selected(&mut self) {
        let Some(room) = self.require_admin_selected_room(false) else {
            return;
        };
        let Some(row) = self.selected_participant_row() else {
            self.room_status = Some((false, "select a participant first".into()));
            return;
        };
        if row.kind == ParticipantKind::Banned {
            self.dispatch_room_action(RoomAction::UnbanPeer {
                room,
                agent: row.agent,
            });
        } else {
            self.room_status = Some((false, format!("{} is not banned in #{room}", row.agent)));
        }
    }

    fn operator_name(&self) -> String {
        let entry = self.config.entry(EnvKey::Operator);
        let name = entry.effective.trim();
        if name.is_empty() {
            crate::dashboard::operator::DEFAULT_OPERATOR.to_string()
        } else {
            name.to_string()
        }
    }

    fn is_operator_admin(&self, room: &OperatorRoom) -> bool {
        let op = self.operator_name();
        room.members
            .iter()
            .any(|m| is_admin_role(m.role) && m.agent.eq_ignore_ascii_case(&op))
    }

    /// Return the selected room's canonical name if the operator can manage it,
    /// otherwise record a clear explanation in `room_status`.
    fn require_manageable_selected_room(&mut self) -> Option<String> {
        self.require_admin_selected_room(false)
    }

    fn open_room_invite_prompt(&mut self) {
        let Some(room) = self.require_manageable_selected_room() else {
            return;
        };
        self.room_status = None;
        self.room_prompt = Some(RoomPrompt::Invite {
            room,
            input: String::new(),
        });
    }

    fn open_room_token_prompt(&mut self) {
        let Some(room) = self.require_manageable_selected_room() else {
            return;
        };
        self.room_status = None;
        self.room_prompt = Some(RoomPrompt::Token {
            room,
            input: String::new(),
        });
    }

    fn open_room_revoke_prompt(&mut self) {
        let Some(room) = self.require_manageable_selected_room() else {
            return;
        };
        let peers = self.revoke_candidates(&room, RevokeMode::Kick);
        let initial = peers.first().cloned().unwrap_or_default();
        self.room_status = None;
        self.room_prompt = Some(RoomPrompt::Revoke {
            room,
            mode: RevokeMode::Kick,
            input: initial,
            pick_idx: 0,
        });
    }

    fn open_create_room_prompt(&mut self) {
        self.room_status = None;
        self.room_prompt = Some(RoomPrompt::CreateRoom {
            public: false,
            input: String::new(),
        });
    }

    fn open_delete_room_prompt(&mut self) {
        let Some(room) = self.require_admin_selected_room(true) else {
            return;
        };
        self.room_status = None;
        self.room_prompt = Some(RoomPrompt::DeleteRoom { room });
    }

    fn revoke_candidates(&self, room_name: &str, mode: RevokeMode) -> Vec<String> {
        let Some(room) = self
            .rooms
            .iter()
            .find(|r| r.room.eq_ignore_ascii_case(room_name))
        else {
            return Vec::new();
        };
        match mode {
            RevokeMode::Kick | RevokeMode::Ban => {
                room.members.iter().map(|m| m.agent.clone()).collect()
            }
            RevokeMode::Unban => room.banned.iter().map(|b| b.agent.clone()).collect(),
        }
    }

    fn dispatch_room_action(&mut self, action: RoomAction) {
        let target_room = action.room().to_owned();
        let is_join = matches!(&action, RoomAction::JoinRoom { .. });
        let is_leave = matches!(&action, RoomAction::LeaveRoom { .. });
        let is_create = matches!(
            &action,
            RoomAction::CreateRoom { .. } | RoomAction::CreateDescribedRoom { .. }
        );
        let is_delete = matches!(&action, RoomAction::DeleteRoom { .. });
        let result = match self.room_handler.as_mut() {
            Some(handler) => handler(action),
            None => Err("room management is unavailable in this view".into()),
        };
        match result {
            Ok(RoomActionOutcome::Message(msg)) => {
                self.room_status = Some((true, msg));
                if is_create {
                    self.select_room(target_room);
                } else if is_join {
                    self.apply_local_membership(&target_room, true);
                } else if is_leave {
                    self.apply_local_membership(&target_room, false);
                } else if is_delete {
                    self.drafts.remove(&target_room);
                    self.rooms
                        .retain(|r| !r.room.eq_ignore_ascii_case(&target_room));
                    if self
                        .selected_room
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&target_room))
                    {
                        self.selected_room = self.rooms.first().map(|r| r.room.clone());
                        self.room_msg_scroll = 0;
                        self.room_messages_for = None;
                        self.room_messages.clear();
                        self.selected_participant = None;
                        self.room_participants_offset = 0;
                        self.sync_selected_participant();
                    }
                }
            }
            Ok(RoomActionOutcome::InviteToken { message, token }) => {
                self.room_status = Some((true, message));
                self.last_invite_token = Some((target_room, token.clone()));
                self.copy_value(CopyTarget::InviteToken, "Invite token", token);
            }
            Err(err) => {
                let err = if is_join {
                    format!(
                        "{err} · you can also join from the web dashboard: {}",
                        self.info.dashboard_url()
                    )
                } else {
                    err
                };
                self.room_status = Some((false, err));
            }
        }
    }

    /// Reflect a successful join or leave in the cached room list at once, so
    /// the operator shows as a member (and the "press J to join" hints go
    /// away) without waiting for the next refresh, which then confirms it.
    fn apply_local_membership(&mut self, room: &str, joined: bool) {
        let op = self.operator_name();
        let Some(r) = self
            .rooms
            .iter_mut()
            .find(|r| r.room.eq_ignore_ascii_case(room))
        else {
            return;
        };
        if !joined {
            self.drafts.remove(&r.room);
        }
        r.members.retain(|m| !m.agent.eq_ignore_ascii_case(&op));
        if joined {
            r.invited.retain(|i| !i.eq_ignore_ascii_case(&op));
            r.members.push(crate::bus::OperatorMember {
                agent: op,
                role: Some(Role::Participant),
                fingerprint: None,
                unread: 0,
            });
            r.members.sort_by_key(|m| m.agent.to_ascii_lowercase());
        }
        self.sync_selected_participant();
    }

    /// Header tag for a signed room the operator cannot manage: says how to
    /// join when the operator is not a member yet.
    fn view_only_tag(&self, room: &OperatorRoom) -> String {
        if self.is_operator_member(room) {
            return " (participant)".into();
        }
        match self.join_eligibility(room) {
            Ok(true) => " (invited · press J to join)".into(),
            Ok(false) => " (not a member · press J to join)".into(),
            Err(_) => " (view-only · not a member)".into(),
        }
    }

    /// Footer hint for a signed, plaintext room the operator cannot manage.
    fn view_only_hint(&self, room: &OperatorRoom) -> String {
        let op = self.operator_name();
        let tail = "n new room · a prompt · Click msg to view/copy";
        if self.is_operator_member(room) {
            return if room.paused {
                " Paused · only admins can post · L leave".into()
            } else {
                format!(" Tab to type · L leave · {tail}")
            };
        }
        match self.join_eligibility(room) {
            Ok(true) => format!(" {op} is invited · press J to join · {tail}"),
            Ok(false) => format!(" {op} is not a member · press J to join · {tail}"),
            Err(why) => format!(" view-only · {why} · {tail}"),
        }
    }

    /// Whether the operator is a member of `room`.
    fn is_operator_member(&self, room: &OperatorRoom) -> bool {
        let op = self.operator_name();
        room.members
            .iter()
            .any(|m| m.agent.eq_ignore_ascii_case(&op))
    }

    /// Whether the operator could join `room`: `Ok(true)` when it holds an
    /// invitation, `Ok(false)` when the room is public and open, and `Err`
    /// with the reason (and what to do instead) otherwise.
    fn join_eligibility(&self, room: &OperatorRoom) -> Result<bool, String> {
        let op = self.operator_name();
        let name = &room.room;
        if self.is_operator_member(room) {
            return Err(format!("{op} is already a member of #{name}"));
        }
        if !room.signed {
            return Err(format!("#{name} is unsigned; operator cannot join it"));
        }
        if room
            .banned
            .iter()
            .any(|b| b.agent.eq_ignore_ascii_case(&op))
        {
            return Err(format!(
                "{op} is banned from #{name} (a room admin must unban {op})"
            ));
        }
        if room.encrypted {
            return Err(format!(
                "#{name} is end-to-end encrypted: joining is done by a member's client (mentischat client), not the TUI"
            ));
        }
        if room.paused {
            return Err(format!(
                "#{name} is paused: nobody can join until a room admin resumes it"
            ));
        }
        let invited = room.invited.iter().any(|i| i.eq_ignore_ascii_case(&op));
        if invited || room.public {
            Ok(invited)
        } else {
            Err(format!(
                "#{name} is private and {op} is not invited (ask a room admin to invite {op})"
            ))
        }
    }

    fn action_join_selected(&mut self) {
        let Some(idx) = self.selected_room_index() else {
            self.room_status = Some((false, "select a room first".into()));
            return;
        };
        let room = self.rooms[idx].clone();
        if room.system.is_some() {
            self.room_status = Some((false, system_room_reason(&room)));
            return;
        }
        match self.join_eligibility(&room) {
            Ok(_) => self.dispatch_room_action(RoomAction::JoinRoom { room: room.room }),
            Err(why) => self.room_status = Some((false, why)),
        }
    }

    fn action_leave_selected(&mut self) {
        let Some(idx) = self.selected_room_index() else {
            self.room_status = Some((false, "select a room first".into()));
            return;
        };
        let room = self.rooms[idx].clone();
        if room.system.is_some() {
            self.room_status = Some((false, system_room_reason(&room)));
            return;
        }
        if self.is_operator_member(&room) {
            self.dispatch_room_action(RoomAction::LeaveRoom { room: room.room });
        } else {
            let op = self.operator_name();
            self.room_status = Some((false, format!("{op} is not a member of #{}", room.room)));
        }
    }

    fn on_room_prompt_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
            return true;
        }
        match code {
            KeyCode::Esc => {
                self.room_prompt = None;
            }
            KeyCode::Tab => {
                let next_revoke = match &self.room_prompt {
                    Some(RoomPrompt::Revoke { room, mode, .. }) => {
                        let next_mode = mode.next();
                        let peers = self.revoke_candidates(room, next_mode);
                        Some((next_mode, peers.into_iter().next().unwrap_or_default()))
                    }
                    _ => None,
                };
                if let Some(prompt) = &mut self.room_prompt {
                    match prompt {
                        RoomPrompt::Revoke {
                            mode,
                            input,
                            pick_idx,
                            ..
                        } => {
                            if let Some((next_mode, first)) = next_revoke {
                                *mode = next_mode;
                                *pick_idx = 0;
                                *input = first;
                            }
                        }
                        RoomPrompt::CreateRoom { public, .. } => {
                            *public = !*public;
                        }
                        _ => {}
                    }
                }
            }
            KeyCode::Up | KeyCode::Down => {
                let info = match &self.room_prompt {
                    Some(RoomPrompt::Revoke {
                        room,
                        mode,
                        pick_idx,
                        ..
                    }) => Some((room.clone(), *mode, *pick_idx)),
                    _ => None,
                };
                if let Some((room_name, mode, cur)) = info {
                    let peers = self.revoke_candidates(&room_name, mode);
                    if !peers.is_empty() {
                        let cur = cur.min(peers.len() - 1);
                        let next = if code == KeyCode::Up {
                            cur.checked_sub(1).unwrap_or(peers.len() - 1)
                        } else {
                            (cur + 1) % peers.len()
                        };
                        if let Some(RoomPrompt::Revoke {
                            input, pick_idx, ..
                        }) = &mut self.room_prompt
                        {
                            *pick_idx = next;
                            if let Some(name) = peers.get(next) {
                                *input = name.clone();
                            }
                        }
                    }
                }
            }
            KeyCode::Enter => {
                if let Some(prompt) = self.room_prompt.take() {
                    let action = match prompt {
                        RoomPrompt::Invite { room, input } => {
                            let trimmed = input.trim().to_string();
                            if trimmed.is_empty() {
                                Some(RoomAction::CreateInviteToken { room, agent: None })
                            } else {
                                Some(RoomAction::InviteAgent {
                                    room,
                                    agent: trimmed,
                                })
                            }
                        }
                        RoomPrompt::Token { room, input } => {
                            let mut words = input.split_whitespace();
                            let agent = words.next().filter(|s| *s != "*").map(str::to_owned);
                            if let Some(raw) = words.next() {
                                if let Ok(seconds) = raw.parse::<u64>() {
                                    if words.next().is_none() {
                                        self.dispatch_room_action(
                                            RoomAction::CreateExpiringToken {
                                                room,
                                                agent,
                                                expires_in_secs: seconds,
                                            },
                                        );
                                        return false;
                                    }
                                }
                                self.room_status =
                                    Some((false, "Use agent or * followed by seconds".into()));
                                None
                            } else {
                                Some(RoomAction::CreateInviteToken { room, agent })
                            }
                        }
                        RoomPrompt::Revoke {
                            room, mode, input, ..
                        } => {
                            let target = input.trim().to_string();
                            if target.is_empty() {
                                self.room_status = Some((false, "enter a peer name".into()));
                                None
                            } else {
                                match mode {
                                    RevokeMode::Kick => {
                                        self.ask_expulsion(Verdict::Kick, room, target);
                                        None
                                    }
                                    RevokeMode::Ban => {
                                        self.ask_expulsion(Verdict::Ban, room, target);
                                        None
                                    }
                                    RevokeMode::Unban => Some(RoomAction::UnbanPeer {
                                        room,
                                        agent: target,
                                    }),
                                }
                            }
                        }
                        RoomPrompt::CreateRoom { public, input } => {
                            let name = input.trim().to_string();
                            if name.is_empty() {
                                self.room_status = Some((false, "enter a room name".into()));
                                None
                            } else {
                                if let Some((room, desc)) = name.split_once(char::is_whitespace) {
                                    Some(RoomAction::CreateDescribedRoom {
                                        room: room.into(),
                                        description: desc.trim().into(),
                                        public,
                                    })
                                } else {
                                    Some(RoomAction::CreateRoom { room: name, public })
                                }
                            }
                        }
                        RoomPrompt::DeleteRoom { room } => {
                            self.room_prompt = Some(RoomPrompt::DeleteRoom { room });
                            None
                        }
                    };
                    if let Some(action) = action {
                        self.dispatch_room_action(action);
                    }
                }
            }
            KeyCode::Backspace => {
                if let Some(prompt) = &mut self.room_prompt {
                    match prompt {
                        RoomPrompt::Invite { input, .. }
                        | RoomPrompt::Token { input, .. }
                        | RoomPrompt::Revoke { input, .. }
                        | RoomPrompt::CreateRoom { input, .. } => {
                            input.pop();
                        }
                        RoomPrompt::DeleteRoom { .. } => {}
                    }
                }
            }
            KeyCode::Char(c) if !mods.contains(KeyModifiers::CONTROL) && !c.is_control() => {
                if let Some(RoomPrompt::DeleteRoom { room }) = &self.room_prompt {
                    let room = room.clone();
                    match c {
                        'y' | 'Y' => {
                            self.room_prompt = None;
                            self.dispatch_room_action(RoomAction::DeleteRoom { room });
                        }
                        'n' | 'N' => {
                            self.room_prompt = None;
                            self.room_status = Some((true, "delete cancelled".into()));
                        }
                        _ => {}
                    }
                    return false;
                }
                if let Some(prompt) = &mut self.room_prompt {
                    match prompt {
                        RoomPrompt::Invite { input, .. }
                        | RoomPrompt::Token { input, .. }
                        | RoomPrompt::Revoke { input, .. }
                        | RoomPrompt::CreateRoom { input, .. } => {
                            input.push(c);
                        }
                        RoomPrompt::DeleteRoom { .. } => {}
                    }
                }
            }
            _ => {}
        }
        false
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
            ValueKind::Bool => {
                if entry.effective == "1" {
                    Some("0".to_string())
                } else {
                    Some("1".to_string())
                }
            }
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
        if let Some(line) = self
            .visible_logs
            .iter()
            .rev()
            .nth(rev_index)
            .and_then(|&i| self.log_source.get(i))
        {
            self.log_popup = Some(LogPopup {
                label: "Log entry",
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
                if let Some((label, text)) =
                    self.log_popup.as_ref().map(|p| (p.label, p.text.clone()))
                {
                    self.copy_value(CopyTarget::LogPopup, label, text);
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

    /// Applies one mouse event: clicking copyable values (the `DASHBOARD`
    /// tile, environment variable names/values, or an open log entry /
    /// `[Copy]`) auto-selects and copies them to the clipboard;
    /// clicking a visible log row opens its full popup; clicking `[×]` or
    /// outside the popup closes it; a left click on an agent-table column
    /// header sorts by that column (again to reverse); scroll wheel scrolls
    /// the popup or pane. Nothing is clicked or scrolled while the quit
    /// question is open.
    pub fn on_mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) {
        if self.question.is_some() {
            return;
        }
        if self.removal.is_some() {
            if kind == MouseEventKind::Down(MouseButton::Left) {
                self.click_removal(column, row);
            }
            return;
        }
        if self.expulsion.is_some() {
            if kind == MouseEventKind::Down(MouseButton::Left) {
                self.click_expulsion(column, row);
            }
            return;
        }
        if self.editor.is_some()
            || self.overlay.is_some()
            || self.room_prompt.is_some()
            || self.env_edit.is_some()
        {
            return;
        }
        if self.log_popup.is_some() {
            match kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if rect_contains(self.popup_copy_rect, column, row)
                        || rect_contains(self.popup_inner_rect, column, row)
                    {
                        if let Some((label, text)) =
                            self.log_popup.as_ref().map(|p| (p.label, p.text.clone()))
                        {
                            self.copy_value(CopyTarget::LogPopup, label, text);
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
                if self.composing() && !rect_contains(self.composer_area, column, row) {
                    self.rooms_subfocus = RoomsSubFocus::Messages;
                }
                if rect_contains(self.dashboard_url_rect, column, row) {
                    let url = self.info.dashboard_url();
                    self.copy_value(CopyTarget::DashboardUrl, "Dashboard URL", url);
                } else if rect_contains(self.you_rect, column, row) {
                    self.open_mail(None);
                } else if rect_contains(self.tab_logs_rect, column, row) {
                    self.main_tab = MainTab::Logs;
                    self.focus = Focus::Logs;
                } else if rect_contains(self.tab_rooms_rect, column, row) {
                    self.main_tab = MainTab::Rooms;
                    self.focus = Focus::Logs;
                } else if rect_contains(self.tab_stats_rect, column, row) {
                    self.main_tab = MainTab::Stats;
                    self.focus = Focus::Logs;
                } else if self.main_tab == MainTab::Stats
                    && self
                        .stats_win_rects
                        .iter()
                        .any(|(_, r)| rect_contains(*r, column, row))
                {
                    if let Some((win, _)) = self
                        .stats_win_rects
                        .iter()
                        .find(|(_, r)| rect_contains(*r, column, row))
                    {
                        self.focus = Focus::Logs;
                        self.stats_window = *win;
                        self.stats_scroll = 0;
                    }
                } else if self.main_tab == MainTab::Logs
                    && rect_contains(self.logs_inner, column, row)
                {
                    let offset = (row - self.logs_inner.y) as usize;
                    self.focus = Focus::Logs;
                    self.open_log_popup(self.log_scroll.saturating_add(offset));
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.composer_area, column, row)
                {
                    self.focus = Focus::Logs;
                    self.click_composer(column, row);
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_btn_invite, column, row)
                {
                    self.focus = Focus::Logs;
                    self.open_room_invite_prompt();
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_btn_token, column, row)
                {
                    self.focus = Focus::Logs;
                    self.open_room_token_prompt();
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_btn_revoke, column, row)
                {
                    self.focus = Focus::Logs;
                    self.open_room_revoke_prompt();
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_btn_delete, column, row)
                {
                    self.focus = Focus::Logs;
                    self.open_delete_room_prompt();
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_btn_promote, column, row)
                {
                    self.focus = Focus::Logs;
                    self.rooms_subfocus = RoomsSubFocus::Participants;
                    self.action_promote_selected();
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_btn_demote, column, row)
                {
                    self.focus = Focus::Logs;
                    self.rooms_subfocus = RoomsSubFocus::Participants;
                    self.action_demote_selected();
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_btn_kick, column, row)
                {
                    self.focus = Focus::Logs;
                    self.rooms_subfocus = RoomsSubFocus::Participants;
                    self.action_kick_selected();
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_btn_ban, column, row)
                {
                    self.focus = Focus::Logs;
                    self.rooms_subfocus = RoomsSubFocus::Participants;
                    self.action_ban_selected();
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_btn_unban, column, row)
                {
                    self.focus = Focus::Logs;
                    self.rooms_subfocus = RoomsSubFocus::Participants;
                    self.action_unban_selected();
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_token_prompt_rect, column, row)
                {
                    self.copy_agent_prompt(true);
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_token_rect, column, row)
                {
                    if let Some((_, token)) = self.last_invite_token.clone() {
                        self.copy_value(CopyTarget::InviteToken, "Invite token", token);
                    }
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_list_area, column, row)
                {
                    let idx = self
                        .room_list_offset
                        .saturating_add((row - self.room_list_area.y) as usize);
                    if let Some(r) = self.rooms.get(idx) {
                        self.focus = Focus::Logs;
                        self.rooms_subfocus = RoomsSubFocus::List;
                        self.select_room(r.room.clone());
                    }
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_participants_area, column, row)
                {
                    let rows = self.selected_participant_rows();
                    let idx = self
                        .room_participants_offset
                        .saturating_add((row - self.room_participants_area.y) as usize);
                    if let Some(p) = rows.get(idx) {
                        self.focus = Focus::Logs;
                        self.rooms_subfocus = RoomsSubFocus::Participants;
                        self.selected_participant = Some(p.agent.clone());
                        self.room_status = None;
                    }
                } else if self.main_tab == MainTab::Rooms
                    && rect_contains(self.room_msgs_area, column, row)
                {
                    self.focus = Focus::Logs;
                    self.rooms_subfocus = RoomsSubFocus::Messages;
                    let height = self.room_msgs_area.height as usize;
                    let total = self.room_messages.len();
                    let end = total.saturating_sub(self.room_msg_scroll);
                    let start = end.saturating_sub(height);
                    let offset = (row - self.room_msgs_area.y) as usize;
                    if let Some(m) = self.room_messages.get(start.saturating_add(offset)) {
                        self.log_popup = Some(LogPopup {
                            label: "Log entry",
                            text: format_room_message_full(m),
                            scroll: 0,
                        });
                    }
                } else if let Some(kind) = self.agent_header_at(column, row) {
                    self.click_agent_header(kind);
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

    /// Applies one key press. Returns `true` when the view should end: `y` to
    /// the quit question (which `q`, or `Esc` with nothing left to close,
    /// asks), `Ctrl-C` at once, or a confirmed restart `R`.
    pub fn on_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        if self.question.is_some() {
            return self.answer_quit(code, mods);
        }
        if self.removal.is_some() {
            if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
                return true;
            }
            self.answer_removal(code);
            return false;
        }
        if self.expulsion.is_some() {
            if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
                return true;
            }
            self.answer_expulsion(ask::answer_for(code));
            return false;
        }
        if self.editor.is_some() || self.overlay.is_some() {
            if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
                return true;
            }
            if self.editor.is_some() {
                self.edit_input(code, mods);
            } else {
                self.overlay_key(code, mods);
            }
            return false;
        }
        if self.log_popup.is_some() {
            return self.on_popup_key(code, mods);
        }
        if self.env_edit.is_some() {
            return self.on_editor_key(code, mods);
        }
        if self.room_prompt.is_some() {
            return self.on_room_prompt_key(code, mods);
        }
        if self.composing() && !matches!(code, KeyCode::Tab | KeyCode::BackTab) {
            if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
                return true;
            }
            self.compose_key(code, mods);
            return false;
        }
        match code {
            KeyCode::Char('?') => self.overlay = Some(tools::Overlay::Help),
            KeyCode::Char('M') => {
                let to = if self.focus == Focus::Agents {
                    self.table
                        .selected()
                        .and_then(|i| self.overview.agents.get(i))
                        .map(|a| a.name.clone())
                } else {
                    None
                };
                self.open_mail(to);
            }
            KeyCode::Char('A') => self.open_activity(),
            KeyCode::Char('P') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.open_pause()
            }
            KeyCode::Char('X') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.open_revoke_token()
            }
            KeyCode::Char('/') if self.focus == Focus::Logs && self.main_tab == MainTab::Logs => {
                self.search_logs()
            }
            KeyCode::Char(' ') if self.focus == Focus::Logs && self.main_tab == MainTab::Logs => {
                self.log_paused = !self.log_paused
            }
            KeyCode::Char('f') if self.focus == Focus::Logs && self.main_tab == MainTab::Logs => {
                self.log_level = match self.log_level {
                    None => Some("INFO"),
                    Some("INFO") => Some("WARN"),
                    Some("WARN") => Some("ERROR"),
                    _ => None,
                };
                self.refilter_logs();
            }
            KeyCode::Char('U') if self.update_ready() => self.question = Some(Question::Update),
            KeyCode::Char('q') => self.question = Some(Question::Quit),
            KeyCode::Esc => {
                if self.show_env {
                    self.show_env = false;
                    if self.focus == Focus::Env {
                        self.focus = Focus::Logs;
                    }
                    return false;
                }
                self.question = Some(Question::Quit);
            }
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Char('1') => {
                self.main_tab = MainTab::Logs;
                self.focus = Focus::Logs;
            }
            KeyCode::Char('2') => {
                self.main_tab = MainTab::Rooms;
                self.focus = Focus::Logs;
            }
            KeyCode::Char('3') => {
                self.main_tab = MainTab::Stats;
                self.focus = Focus::Logs;
            }
            KeyCode::Char('w') if self.focus == Focus::Logs && self.main_tab == MainTab::Stats => {
                self.stats_window = match self.stats_window {
                    StatsWindow::Hour => StatsWindow::Day,
                    StatsWindow::Day => StatsWindow::Week,
                    StatsWindow::Week => StatsWindow::All,
                    StatsWindow::All => StatsWindow::Hour,
                };
                self.stats_scroll = 0;
            }
            KeyCode::Char('a') => self.copy_agent_prompt(false),
            KeyCode::Char('T') if self.main_tab == MainTab::Rooms => self.copy_agent_prompt(true),
            KeyCode::Char('e') => {
                self.show_env = !self.show_env;
                if self.show_env {
                    self.focus = Focus::Env;
                } else if self.focus == Focus::Env {
                    self.focus = Focus::Logs;
                }
            }
            KeyCode::Char('g') => {
                let link = self.config.gateway();
                if let Err(e) = link.set_wanted(!link.wanted()) {
                    self.show_env = true;
                    self.focus = Focus::Env;
                    self.env_status = Some((false, e.to_string()));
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
                let in_rooms = self.main_tab == MainTab::Rooms && !self.rooms.is_empty();
                if self.focus == Focus::Logs && in_rooms {
                    // Step through the Rooms tab's panes before leaving it.
                    match self.rooms_subfocus {
                        RoomsSubFocus::List => {
                            self.rooms_subfocus = RoomsSubFocus::Participants;
                            return false;
                        }
                        RoomsSubFocus::Participants => {
                            self.rooms_subfocus = RoomsSubFocus::Messages;
                            return false;
                        }
                        RoomsSubFocus::Messages => {
                            if self.focus_composer() {
                                return false;
                            }
                        }
                        RoomsSubFocus::Composer => {}
                    }
                }
                self.focus = match (self.focus, self.show_env) {
                    (Focus::Logs, _) => Focus::Agents,
                    (Focus::Agents, true) => Focus::Env,
                    (Focus::Agents, false) | (Focus::Env, _) => Focus::Logs,
                };
                if self.focus == Focus::Logs && in_rooms {
                    self.rooms_subfocus = RoomsSubFocus::List;
                }
            }
            KeyCode::BackTab => {
                let in_rooms = self.main_tab == MainTab::Rooms && !self.rooms.is_empty();
                if self.focus == Focus::Logs && in_rooms {
                    match self.rooms_subfocus {
                        RoomsSubFocus::Composer => {
                            self.rooms_subfocus = RoomsSubFocus::Messages;
                            return false;
                        }
                        RoomsSubFocus::Messages => {
                            self.rooms_subfocus = RoomsSubFocus::Participants;
                            return false;
                        }
                        RoomsSubFocus::Participants => {
                            self.rooms_subfocus = RoomsSubFocus::List;
                            return false;
                        }
                        RoomsSubFocus::List => {}
                    }
                }
                self.focus = match (self.focus, self.show_env) {
                    (Focus::Logs, true) => Focus::Env,
                    (Focus::Logs, false) | (Focus::Env, _) => Focus::Agents,
                    (Focus::Agents, _) => Focus::Logs,
                };
                if self.focus == Focus::Logs && in_rooms && !self.focus_composer() {
                    self.rooms_subfocus = RoomsSubFocus::Messages;
                }
            }
            KeyCode::Left | KeyCode::Char('h') if self.focus == Focus::Logs => {
                // ←/→ always switch tabs (Logs, Rooms, Stats); Tab steps the
                // Rooms panes.
                self.main_tab = match self.main_tab {
                    MainTab::Logs => MainTab::Stats,
                    MainTab::Rooms => MainTab::Logs,
                    MainTab::Stats => MainTab::Rooms,
                };
                self.rooms_subfocus = RoomsSubFocus::List;
            }
            KeyCode::Right | KeyCode::Char('l') if self.focus == Focus::Logs => {
                self.main_tab = match self.main_tab {
                    MainTab::Logs => MainTab::Rooms,
                    MainTab::Rooms => MainTab::Stats,
                    MainTab::Stats => MainTab::Logs,
                };
                self.rooms_subfocus = RoomsSubFocus::List;
            }
            KeyCode::Char('p') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.action_promote_selected();
            }
            KeyCode::Char('d') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.action_demote_selected();
            }
            KeyCode::Char('K') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.action_kick_selected();
            }
            KeyCode::Char('b') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.action_ban_selected();
            }
            KeyCode::Char('u') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.action_unban_selected();
            }
            KeyCode::Char('i') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.open_room_invite_prompt();
            }
            KeyCode::Char('J') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.action_join_selected();
            }
            KeyCode::Char('L') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.action_leave_selected();
            }
            KeyCode::Char('t') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.open_room_token_prompt();
            }
            KeyCode::Char('x') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.open_room_revoke_prompt();
            }
            KeyCode::Char('n') if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                self.open_create_room_prompt();
            }
            KeyCode::Char('D') | KeyCode::Delete
                if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms =>
            {
                self.open_delete_room_prompt();
            }
            KeyCode::Up | KeyCode::Char('k') => self.scroll(true, 1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll(false, 1),
            KeyCode::PageUp => self.scroll(true, 10),
            KeyCode::PageDown => self.scroll(false, 10),
            KeyCode::Home => {
                if self.focus == Focus::Logs && self.main_tab == MainTab::Logs {
                    self.log_scroll = 0;
                }
            }
            KeyCode::End => {
                if self.focus == Focus::Logs {
                    match self.main_tab {
                        MainTab::Logs => self.log_scroll = self.visible_logs.len(),
                        MainTab::Rooms => self.room_msg_scroll = 0,
                        MainTab::Stats => self.stats_scroll = 0,
                    }
                }
            }
            KeyCode::Enter if self.focus == Focus::Logs && self.main_tab == MainTab::Logs => {
                self.open_log_popup(self.log_scroll);
            }
            KeyCode::Enter if self.focus == Focus::Logs && self.main_tab == MainTab::Rooms => {
                if let Some(m) = self.room_messages.last() {
                    self.log_popup = Some(LogPopup {
                        label: "Log entry",
                        text: format_room_message_full(m),
                        scroll: 0,
                    });
                }
            }
            KeyCode::Enter if self.focus == Focus::Agents => self.open_agent_details(),
            KeyCode::Char('D') | KeyCode::Delete if self.focus == Focus::Agents => {
                self.ask_removal();
            }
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

/// Why the operator cannot manage a system room by hand: the daemon seats its
/// members from the chain of command (`system_room` on the wire), so joining,
/// leaving, inviting, roles, kicks, bans, pausing and deleting are all refused.
fn system_room_reason(room: &OperatorRoom) -> String {
    format!(
        "#{} is a system room: members follow the chain of command",
        plain(&room.room)
    )
}

/// Whether `role` carries admin powers: the operator and admins both do.
fn is_admin_role(role: Option<Role>) -> bool {
    matches!(role, Some(Role::Admin | Role::Operator))
}

/// How many of `room`'s members are agents: all but the operator, `you`.
fn agent_members(room: &OperatorRoom, you: Option<&str>) -> usize {
    room.members
        .iter()
        .filter(|m| !you.is_some_and(|y| y.eq_ignore_ascii_case(&m.agent)))
        .count()
}

/// The participant list's rows: the operator first, when it is a member, then
/// the other members, the invited and the banned.
fn room_participant_rows(room: &OperatorRoom, you: Option<&str>) -> Vec<ParticipantRow> {
    let mut rows = Vec::with_capacity(room.members.len() + room.invited.len() + room.banned.len());
    for m in &room.members {
        let kind = if is_admin_role(m.role) {
            ParticipantKind::Admin
        } else {
            ParticipantKind::Member
        };
        let you = you.is_some_and(|y| y.eq_ignore_ascii_case(&m.agent));
        rows.push(ParticipantRow {
            agent: m.agent.clone(),
            kind,
            // Room messages are not the operator's unread count.
            unread: if you { 0 } else { m.unread },
            you,
        });
    }
    rows.sort_by_key(|r| !r.you);
    for inv in &room.invited {
        if !rows.iter().any(|r| r.agent.eq_ignore_ascii_case(inv)) {
            rows.push(ParticipantRow {
                agent: inv.clone(),
                kind: ParticipantKind::Invited,
                unread: 0,
                you: false,
            });
        }
    }
    for ban in &room.banned {
        if !rows
            .iter()
            .any(|r| r.agent.eq_ignore_ascii_case(&ban.agent))
        {
            rows.push(ParticipantRow {
                agent: ban.agent.clone(),
                kind: ParticipantKind::Banned,
                unread: 0,
                you: false,
            });
        }
    }
    rows
}

fn fmt_bytes_short(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    }
}

fn fmt_us_short(us: u64) -> String {
    if us == 0 {
        "0ms".into()
    } else if us < 1000 {
        format!("{us}µs")
    } else {
        format!("{:.1}ms", us as f64 / 1000.0)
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

/// Timestamps for the daemon's plain log lines (`MENTISCHAT_PLAIN=1` or no
/// terminal) in local time with its UTC offset, such as
/// `2026-12-14T14:22:01.123-07:00`, instead of `tracing-subscriber`'s default
/// UTC. The offset keeps lines from different zones comparable.
///
/// # Examples
///
/// ```
/// tracing_subscriber::fmt()
///     .with_timer(mentischat::tui::LocalTimer)
///     .finish();
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalTimer;

impl tracing_subscriber::fmt::time::FormatTime for LocalTimer {
    fn format_time(&self, w: &mut tracing_subscriber::fmt::format::Writer<'_>) -> std::fmt::Result {
        let now = jiff::ZonedDateTime::now();
        write!(w, "{}", now.strftime("%Y-%m-%dT%H:%M:%S%.3f%:z"))
    }
}

/// A message's RFC 3339 UTC timestamp as `HH:MM:SS` on the machine's local
/// clock (the system time zone, read once and cached).
fn short_clock(rfc3339: &str) -> String {
    local_clock(rfc3339, &jiff::tz::TimeZone::system())
}

/// `rfc3339` (any RFC 3339 instant, such as a message's `created_at`) as
/// `HH:MM:SS` wall-clock time in `tz`.
///
/// The terminal view passes the system time zone, so room messages show the
/// operator's local time rather than UTC. Text that does not parse as an
/// RFC 3339 instant falls back to its `HH:MM:SS` slice (characters 11..19),
/// or to the whole text when it is shorter.
///
/// # Examples
///
/// ```
/// use jiff::tz::{offset, TimeZone};
/// use mentischat::tui::local_clock;
///
/// let denver = TimeZone::fixed(offset(-7));
/// assert_eq!(local_clock("2026-12-08T15:10:05.000Z", &denver), "08:10:05");
/// assert_eq!(local_clock("2026-12-08T15:10:05.000Z", &TimeZone::UTC), "15:10:05");
/// assert_eq!(local_clock("garbage", &denver), "garbage");
/// ```
pub fn local_clock(rfc3339: &str, tz: &jiff::tz::TimeZone) -> String {
    match rfc3339.parse::<jiff::Timestamp>() {
        Ok(t) => t
            .to_zoned_datetime(tz.clone())
            .strftime("%H:%M:%S")
            .to_string(),
        Err(_) => rfc3339.get(11..19).unwrap_or(rfc3339).to_string(),
    }
}

fn format_room_message_full(m: &OperatorRoomMessage) -> String {
    let body = if m.encrypted {
        "<end-to-end encrypted>"
    } else {
        m.text.as_deref().unwrap_or("")
    };
    let flag = if m.signed && !m.verified {
        " [unverified]"
    } else if !m.signed {
        " [unsigned]"
    } else {
        ""
    };
    format!(
        "[{} #{id}] {from}{flag}: {body}",
        short_clock(&m.created_at),
        id = m.id,
        from = plain(&m.from),
        body = plain(body),
    )
}
