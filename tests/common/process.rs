//! Running the built `mentischat` binary as a child process, for the suites
//! that test the daemon as users meet it (`daemon_process.rs`, `soak.rs`).
//!
//! Every daemon binds `127.0.0.1` through `MENTISCHAT_LISTEN_PORT` (port 0 by
//! default: never the real 9480, which may belong to a running daemon) and
//! reports the address it got on its "serving" log line.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

pub const BIN: &str = env!("CARGO_BIN_EXE_mentischat");
pub const STARTUP: Duration = Duration::from_secs(30);
/// How many fresh ports [`Running::start_on_free_port`] tries.
pub const PORT_ATTEMPTS: usize = 8;

/// A loopback port nothing listens on right now. Another process may take it
/// before the caller binds it: see [`Running::start_on_free_port`].
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind a probe port")
        .local_addr()
        .expect("probe address")
        .port()
}

/// A command for the daemon with the test environment: plain logs without
/// colour, a private data directory, an OS-chosen port, no inherited knobs.
pub fn command(data_dir: &Path) -> Command {
    isolated_command(Command::new(BIN), data_dir)
}

/// Apply the same isolation to a child running the test build of the daemon.
pub fn isolated_command(mut cmd: Command, data_dir: &Path) -> Command {
    for var in [
        "MENTISCHAT_PERSIST",
        "MENTISCHAT_TAKEOVER_COOLDOWN_MS",
        "MENTISCHAT_SHUTDOWN_SAVE_RETRY_MS",
        "MENTISCHAT_READ_TTL",
        "MENTISCHAT_AGENT_TTL",
        "MENTISCHAT_NAME_HOLD",
        "MENTISCHAT_OBSERVE",
        "MENTISCHAT_UNSIGNED",
        "MENTISCHAT_ACCEPT_V1_REMOTE",
        "MENTISCHAT_PUBLIC_HOST",
        "MENTISCHAT_JOURNAL",
        "MENTISCHAT_JOURNAL_BATCH",
        "MENTISCHAT_JOURNAL_FLUSH_MS",
        "MENTISCHAT_JOURNAL_SYNC",
        "MENTISCHAT_GATEWAY_ADDR",
        "MENTISCHAT_ACCESS_TEAM",
        "MENTISCHAT_ACCESS_AUD",
        "MENTISCHAT_SOCKET",
        "MENTISCHAT_RING_MB",
        // The shared ring would go there, outside the test's folder.
        "XDG_RUNTIME_DIR",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("MENTISCHAT_PLAIN", "1")
        .env("NO_COLOR", "1")
        .env("MENTISCHAT_DIR", data_dir)
        .env("MENTISCHAT_LISTEN_PORT", "0")
        // Tests count mail; the one for the welcome turns it on.
        .env("MENTISCHAT_WELCOME", "0")
        .stdin(Stdio::null());
    cmd
}

/// A running daemon: its child process, the address it reported, the lines it
/// logged before it reported it, and the channel carrying the later ones.
pub struct Running {
    pub child: Child,
    pub addr: SocketAddr,
    startup_log: Vec<String>,
    lines: Receiver<String>,
}

impl Running {
    /// Start the daemon from `cmd` and wait for its "serving" line.
    ///
    /// # Panics
    ///
    /// When the daemon exits or stays silent before it reports serving; use
    /// [`Running::try_start`] where that is an expected outcome.
    pub fn start(cmd: Command) -> Self {
        Self::try_start(cmd).unwrap_or_else(|why| panic!("{why}"))
    }

    /// [`Running::start`] that reports a daemon which never served (it exited,
    /// for example on a port that is taken) instead of panicking.
    pub fn try_start(mut cmd: Command) -> Result<Self, String> {
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mentischat");
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        // Owned by a `Running` from here on, so `Drop` reaps it on any panic.
        let mut running = Self {
            child,
            addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            startup_log: Vec::new(),
            lines,
        };
        let deadline = Instant::now() + STARTUP;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = running
                .lines
                .recv_timeout(left)
                .map_err(|why| format!("the daemon never logged that it is serving: {why:?}"))?;
            let served = served_addr(&line);
            running.startup_log.push(line);
            if let Some(addr) = served {
                running.addr = addr;
                return Ok(running);
            }
        }
    }

    /// Start a daemon on a port probed in advance (`configure` sets everything
    /// but the port), retrying on a fresh port when another process took the
    /// probed one between the probe and the bind. Returns the daemon and its port.
    ///
    /// # Panics
    ///
    /// When every attempt fails.
    pub fn start_on_free_port(dir: &Path, configure: impl Fn(&mut Command)) -> (Self, u16) {
        let mut last = String::new();
        for _ in 0..PORT_ATTEMPTS {
            let port = free_port();
            let mut cmd = command(dir);
            configure(&mut cmd);
            cmd.env("MENTISCHAT_LISTEN_PORT", port.to_string());
            match Self::try_start(cmd) {
                Ok(daemon) => return (daemon, port),
                Err(why) => last = why,
            }
        }
        panic!("no free port after {PORT_ATTEMPTS} attempts: {last}");
    }

    /// Send SIGTERM and wait for the process to exit.
    pub fn terminate(mut self) -> ExitStatus {
        self.stop()
    }

    /// [`terminate`](Self::terminate), and every line it logged that was not
    /// read yet, up to its exit.
    pub fn terminate_with_log(mut self) -> (ExitStatus, Vec<String>) {
        let status = self.stop();
        let mut log = self.drain_log();
        // The reader thread ends when the daemon's stdout closes; a process
        // that inherited the pipe keeps it open, and the test says so.
        let deadline = Instant::now() + STARTUP;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => log.push(line),
                Err(mpsc::RecvTimeoutError::Disconnected) => return (status, log),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!("the daemon's stdout stayed open for 30s after it exited")
                }
            }
        }
    }

    fn stop(&mut self) -> ExitStatus {
        let status = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .expect("run kill");
        assert!(status.success(), "kill -TERM failed");
        wait_exit(&mut self.child)
    }

    /// Every line logged since the last call (and, the first time, at startup).
    pub fn drain_log(&mut self) -> Vec<String> {
        let mut lines = std::mem::take(&mut self.startup_log);
        lines.extend(self.lines.try_iter());
        lines
    }

    /// Block until a logged line (at startup or later) contains `needle`, and
    /// return that line.
    pub fn wait_for_log(&self, needle: &str) -> String {
        if let Some(line) = self.startup_log.iter().find(|l| l.contains(needle)) {
            return line.clone();
        }
        let deadline = Instant::now() + STARTUP;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("the daemon never logged '{needle}'"));
            if line.contains(needle) {
                return line;
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The `addr=` field of the daemon's "serving MCP" line, if `line` is that line.
pub fn served_addr(line: &str) -> Option<SocketAddr> {
    if !line.contains("serving MCP") {
        return None;
    }
    let rest = line.split("addr=").nth(1)?;
    rest.split_whitespace().next()?.parse().ok()
}

/// Wait for `child` to exit and return its exit status, stdout and stderr, for
/// at most `within`. A child still running then is killed and reaped, and the
/// test fails naming `what`.
pub fn output_within(
    mut child: Child,
    what: &str,
    within: Duration,
) -> (ExitStatus, String, String) {
    fn collect(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut pipe) = pipe {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                text = String::from_utf8_lossy(&bytes).into_owned();
            }
            text
        })
    }
    let (stdout, stderr) = (collect(child.stdout.take()), collect(child.stderr.take()));
    let deadline = Instant::now() + within;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{what} did not exit in {within:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    (status, stdout.join().unwrap(), stderr.join().unwrap())
}

/// Wait for `child` to exit on its own, failing the test after [`STARTUP`].
pub fn wait_exit(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + STARTUP;
    loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            return status;
        }
        assert!(Instant::now() < deadline, "the daemon did not exit in time");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// One HTTP/1.1 request with `Connection: close`: `(status, body)`.
///
/// # Panics
///
/// On any I/O failure; use [`try_http`] where the daemon may be down.
pub fn http(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
    try_http(addr, method, path, body).expect("the daemon answers")
}

/// [`http`] that reports a refused connection or a broken reply as an error.
pub fn try_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> std::io::Result<(u16, String)> {
    try_http_with(addr, method, path, &[], body)
}

/// [`http`] with extra request headers.
///
/// # Panics
///
/// On any I/O failure.
pub fn http_with(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String) {
    try_http_with(addr, method, path, headers, body).expect("the daemon answers")
}

/// Sign in to the dashboard with `pin`; returns the session's `Cookie` value.
///
/// # Panics
///
/// On any I/O failure, and when the PIN is refused.
pub fn dashboard_login(addr: SocketAddr, pin: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.set_read_timeout(Some(STARTUP)).expect("timeout");
    let form = format!("pin={pin}");
    write!(
        stream,
        "POST /dashboard/login HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{form}",
        form.len()
    )
    .expect("send the PIN");
    let mut reply = String::new();
    stream.read_to_string(&mut reply).expect("the reply");
    reply
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        .and_then(|(_, value)| value.trim().split(';').next())
        .unwrap_or_else(|| panic!("no session: {reply}"))
        .to_owned()
}

fn try_http_with(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> std::io::Result<(u16, String)> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(STARTUP))?;
    let body = body.unwrap_or("");
    let extra: String = headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    let sent = write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // A server that refuses a request before reading its body may reset the
    // connection after it has answered; the answer is still the result.
    let mut bytes = Vec::new();
    let read = stream.read_to_end(&mut bytes);
    if bytes.is_empty() {
        sent?;
        read?;
    }
    let raw = String::from_utf8_lossy(&bytes).into_owned();
    let malformed = || std::io::Error::new(std::io::ErrorKind::InvalidData, "malformed reply");
    let (head, body) = raw.split_once("\r\n\r\n").ok_or_else(malformed)?;
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(malformed)?;
    Ok((status, body.to_string()))
}
