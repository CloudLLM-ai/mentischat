//! The interactive painter: takes over a real terminal and draws the dashboard
//! until the user quits. It is the one part of the crate that cannot run in CI
//! (it needs a TTY), so it is kept apart from the logic around it, which
//! [`super::terminal`] holds and tests cover. The coverage gate excludes
//! exactly this file; see docs/ENGINEERING.md.

use std::{
    io::{self, Write},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use ratatui::crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyEventKind,
    },
    execute,
};

use super::rooms::{RoomAction, RoomActionOutcome};
use super::terminal::{forward, scoped_panic_hook, PanicHook};
use super::{Dashboard, Info, LogBuffer, MainTab};
use crate::bus::{OperatorRoom, OperatorRoomMessage, Overview, StatsReport, StatsWindow};
use crate::config::RuntimeConfig;

const REFRESH: Duration = Duration::from_millis(500);
const ROOMS_REFRESH: Duration = Duration::from_millis(250);
const POLL: Duration = Duration::from_millis(120);

/// Runs the terminal view until the user quits or `running` is cleared.
///
/// `overview` is polled every 500 ms for the tiles and agent table; when it
/// returns `None` (the mailbox is shutting down) the previous values stay on
/// screen.
/// Takes over the terminal (raw mode, alternate screen) and restores it before
/// returning, including on error.
///
/// Returns `Ok(true)` if the user asked to quit and `Ok(false)` if `running`
/// was cleared first.
///
/// # Errors
///
/// Any terminal I/O failure.
pub fn run(
    overview: impl FnMut() -> Option<Overview>,
    logs: &LogBuffer,
    info: Info,
    running: &AtomicBool,
) -> io::Result<bool> {
    run_with_config(
        overview,
        logs,
        info,
        running,
        Arc::new(RuntimeConfig::from_env(|_| None, true)),
    )
}

struct MouseCapture;

impl MouseCapture {
    fn enter() -> Self {
        let _ = execute!(io::stdout(), EnableMouseCapture, EnableBracketedPaste);
        Self
    }
}

impl Drop for MouseCapture {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
    }
}

fn copy_to_system_clipboard(text: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        run_clipboard_helper("pbcopy", &[], text)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let helpers: &[(&str, &[&str])] = &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ];
        let mut last_err = String::from("no clipboard command found");
        for (prog, args) in helpers {
            match run_clipboard_helper(prog, args, text) {
                Ok(()) => return Ok(()),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }
}

fn run_clipboard_helper(program: &str, args: &[&str], text: &str) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("{program}: {e}"))?;
    }
    let status = child.wait().map_err(|e| format!("{program}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} exited with {status}"))
    }
}

/// Snapshot of live chatrooms and the currently selected room's messages.
pub type LiveRoomsSnapshot = (
    Vec<OperatorRoom>,
    Option<(String, Vec<OperatorRoomMessage>)>,
);

/// Callbacks supplying live daemon state and executing signed room actions for
/// [`run_live`].
pub struct LiveFeeds<O, R, S, A> {
    /// Returns the latest roster and message overview.
    pub overview: O,
    /// Returns live chatrooms and the currently selected room's messages.
    pub live_rooms: R,
    /// Returns a statistics report for the requested window.
    pub live_stats: S,
    /// Executes a signed operator room action from the Rooms tab.
    pub on_room_action: A,
}

/// Like [`run`], backed by a shared [`RuntimeConfig`] so environment edits
/// take effect live or trigger a daemon restart.
///
/// # Errors
///
/// Any terminal I/O failure.
pub fn run_with_config(
    overview: impl FnMut() -> Option<Overview>,
    logs: &LogBuffer,
    info: Info,
    running: &AtomicBool,
    config: Arc<RuntimeConfig>,
) -> io::Result<bool> {
    run_live(
        LiveFeeds {
            overview,
            live_rooms: |_: Option<&str>| None,
            live_stats: |_| None,
            on_room_action: |_| Err("room management is unavailable in this view".into()),
        },
        logs,
        info,
        running,
        config,
    )
}

/// Full interactive terminal view with live chatroom streaming, SQLite stats,
/// and signed operator room actions.
///
/// # Errors
///
/// Any terminal I/O failure.
pub fn run_live<O, R, S, A>(
    feeds: LiveFeeds<O, R, S, A>,
    logs: &LogBuffer,
    info: Info,
    running: &AtomicBool,
    config: Arc<RuntimeConfig>,
) -> io::Result<bool>
where
    O: FnMut() -> Option<Overview>,
    R: FnMut(Option<&str>) -> Option<LiveRoomsSnapshot>,
    S: FnMut(StatsWindow) -> Option<StatsReport>,
    A: FnMut(RoomAction) -> Result<RoomActionOutcome, String> + Send + 'static,
{
    run_live_with_tools(feeds, logs, info, running, config, |dash| dash)
}

/// Run the interactive view with additional daemon-backed operator tools.
/// The installer receives the view before the first frame.
///
/// # Errors
///
/// Returns terminal I/O failures.
pub fn run_live_with_tools<O, R, S, A>(
    mut feeds: LiveFeeds<O, R, S, A>,
    logs: &LogBuffer,
    info: Info,
    running: &AtomicBool,
    config: Arc<RuntimeConfig>,
    install: impl FnOnce(Dashboard) -> Dashboard,
) -> io::Result<bool>
where
    O: FnMut() -> Option<Overview>,
    R: FnMut(Option<&str>) -> Option<LiveRoomsSnapshot>,
    S: FnMut(StatsWindow) -> Option<StatsReport>,
    A: FnMut(RoomAction) -> Result<RoomActionOutcome, String> + Send + 'static,
{
    let mut dash = install(
        Dashboard::with_config(info, config)
            .with_clipboard(copy_to_system_clipboard)
            .with_room_handler(feeds.on_room_action),
    );
    // ratatui's hook restores the terminal on a panic on *any* thread; the
    // view keeps drawing after a request handler panics, so scope it to this
    // thread and give every other thread the hook that was there before.
    let previous: Arc<PanicHook> = Arc::from(std::panic::take_hook());
    std::panic::set_hook(forward(previous.clone()));
    let mut terminal = ratatui::init();
    let _mouse = MouseCapture::enter();
    std::panic::set_hook(scoped_panic_hook(
        std::thread::current().id(),
        std::panic::take_hook(),
        previous.clone(),
    ));
    let result = (|| {
        let mut latest = Overview::default();
        let mut last_refresh: Option<Instant> = None;
        while running.load(Ordering::Relaxed) {
            let cadence = if dash.main_tab() == MainTab::Rooms {
                ROOMS_REFRESH
            } else {
                REFRESH
            };
            if last_refresh.is_none_or(|t| t.elapsed() >= cadence) {
                if let Some(fresh) = (feeds.overview)() {
                    latest = fresh;
                }
                dash.update(logs.lines(), latest.clone());
                let sel = dash.selected_room().map(str::to_string);
                if let Some((rooms, msgs)) = (feeds.live_rooms)(sel.as_deref()) {
                    dash.update_rooms(rooms, msgs);
                }
                if dash.main_tab() == MainTab::Stats {
                    if let Some(report) = (feeds.live_stats)(dash.stats_window()) {
                        dash.update_stats(report);
                    }
                }
                last_refresh = Some(Instant::now());
            }
            terminal.draw(|f| dash.render(f))?;
            if event::poll(POLL)? {
                let prev_tab = dash.main_tab();
                let prev_room = dash.selected_room().map(str::to_string);
                let prev_win = dash.stats_window();
                let mut needs_refresh = false;
                match event::read()? {
                    Event::Key(k) if k.kind == KeyEventKind::Press => {
                        if dash.on_key(k.code, k.modifiers) {
                            return Ok(true);
                        }
                        if k.code == ratatui::crossterm::event::KeyCode::Enter {
                            needs_refresh = true;
                        }
                    }
                    Event::Paste(text) => dash.on_paste(&text),
                    Event::Mouse(m) => dash.on_mouse(m.kind, m.column, m.row),
                    _ => {}
                }
                if needs_refresh
                    || dash.main_tab() != prev_tab
                    || dash.selected_room().map(str::to_string) != prev_room
                    || dash.stats_window() != prev_win
                {
                    last_refresh = None;
                }
            }
        }
        Ok(false)
    })();
    drop(_mouse);
    ratatui::restore();
    std::panic::set_hook(forward(previous));
    result
}
