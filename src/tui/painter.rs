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
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind},
    execute,
};

use super::terminal::{forward, scoped_panic_hook, PanicHook};
use super::{Dashboard, Info, LogBuffer};
use crate::bus::Overview;
use crate::config::RuntimeConfig;

const REFRESH: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(200);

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
        let _ = execute!(io::stdout(), EnableMouseCapture);
        Self
    }
}

impl Drop for MouseCapture {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableMouseCapture);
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

/// Like [`run`], backed by a shared [`RuntimeConfig`] so environment edits
/// take effect live or trigger a daemon restart.
///
/// # Errors
///
/// Any terminal I/O failure.
pub fn run_with_config(
    mut overview: impl FnMut() -> Option<Overview>,
    logs: &LogBuffer,
    info: Info,
    running: &AtomicBool,
    config: Arc<RuntimeConfig>,
) -> io::Result<bool> {
    let mut dash = Dashboard::with_config(info, config).with_clipboard(copy_to_system_clipboard);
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
            if last_refresh.is_none_or(|t| t.elapsed() >= REFRESH) {
                if let Some(fresh) = overview() {
                    latest = fresh;
                }
                dash.update(logs.lines(), latest.clone());
                last_refresh = Some(Instant::now());
            }
            terminal.draw(|f| dash.render(f))?;
            if event::poll(POLL)? {
                match event::read()? {
                    Event::Key(k)
                        if k.kind == KeyEventKind::Press && dash.on_key(k.code, k.modifiers) =>
                    {
                        return Ok(true);
                    }
                    Event::Mouse(m) => dash.on_mouse(m.kind, m.column, m.row),
                    _ => {}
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
