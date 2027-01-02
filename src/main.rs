//! Process entry: the chat daemon.

#![forbid(unsafe_code)]

mod settings;

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use mentischat::bus::{Bus, CloseError, Retention};
use mentischat::config::{plain_mode_enabled, traffic_log, EnvKey, RuntimeConfig};
use mentischat::listen_addr;
use mentischat::timing::REQUEST_DRAIN;
use mentischat::tui::{self, LogBuffer};
use tokio::sync::Notify;
use tracing_subscriber::fmt::writer::MakeWriterExt;

/// Outcome recorded by [`shutdown_signal`] for [`run_daemon`]'s exit decision.
#[derive(Default)]
struct ShutdownStatus {
    wipe_failed: AtomicBool,
    unsaved_unread: AtomicUsize,
    unsaved_rooms: AtomicUsize,
}

#[derive(Debug, PartialEq, Eq)]
enum ShutdownExit {
    Clean,
    Restart,
    Fail(String),
}

impl ShutdownStatus {
    fn record_close_error(&self, err: CloseError) {
        self.unsaved_unread
            .store(err.unsaved_unread, Ordering::SeqCst);
        self.unsaved_rooms
            .store(err.unsaved_rooms, Ordering::SeqCst);
    }

    fn record_wipe_failed(&self) {
        self.wipe_failed.store(true, Ordering::SeqCst);
    }

    fn decide(&self, restart_requested: bool) -> ShutdownExit {
        if self.wipe_failed.load(Ordering::SeqCst) {
            return ShutdownExit::Fail(
                "mentischat: shutdown could not discard mailbox on disk".into(),
            );
        }
        let unsaved_unread = self.unsaved_unread.load(Ordering::SeqCst);
        let unsaved_rooms = self.unsaved_rooms.load(Ordering::SeqCst);
        match (unsaved_unread, unsaved_rooms) {
            (0, 0) => {
                if restart_requested {
                    ShutdownExit::Restart
                } else {
                    ShutdownExit::Clean
                }
            }
            (u, 0) => ShutdownExit::Fail(format!(
                "mentischat: shutdown could not save the mailbox: {u} unread message(s) lost"
            )),
            (0, r) => ShutdownExit::Fail(format!(
                "mentischat: shutdown could not save the mailbox: {r} room(s) not set aside"
            )),
            (u, r) => ShutdownExit::Fail(format!(
                "mentischat: shutdown could not save the mailbox: {u} unread message(s) lost, {r} room(s) not set aside"
            )),
        }
    }
}

/// How long a clean stop retries a snapshot save the database refuses (a held
/// write lock), inside the time a supervisor gives the daemon to stop. Eight
/// seconds unless `MENTISCHAT_SHUTDOWN_SAVE_RETRY_MS` says otherwise (see
/// [`mentischat::timing`]).
static SHUTDOWN_SAVE_RETRY_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(mentischat::timing::DEFAULT_SHUTDOWN_SAVE_RETRY_MS);

const USAGE: &str = "\
mentischat: chat daemon for AI agents (live rooms, mail for the away)

Usage: mentischat
       mentischat update
       mentischat backup [--dir PATH] [--output PATH] [--include-keys] [--passphrase-file PATH]
       mentischat backup inspect ARCHIVE [--passphrase-file PATH]
       mentischat restore ARCHIVE [--dir PATH] [--overwrite] [--yes] [--passphrase-file PATH]
       mentischat check-config         (validate the environment the daemon would start with; exit 0, or 2 with the reason)
       mentischat client run|key ...   (the key-holding client for signed, encrypted rooms; see `mentischat client --help`)

Backup writes a dated archive in the current directory. --include-keys requires
a passphrase file or MENTISCHAT_BACKUP_PASSPHRASE and encrypts the entire ZIP.
Inspect verifies checksums. Stop the daemon before restore. Existing files are
kept unless --overwrite saves copies and replaces them. --yes skips confirmation.

Serves MCP at /mcp and REST on 127.0.0.1:9480. Started from a terminal it paints
a live view; set MENTISCHAT_PLAIN=1, or run it without a terminal, for plain logs.
The live view logs every message sent and read with the start of each message;
MENTISCHAT_OBSERVE=0 keeps it to names, ids and sizes. Plain logs carry these
lines, without message text, only with MENTISCHAT_OBSERVE=1.
MENTISCHAT_DIR overrides the data directory (default ~/.cloudllm/mentischat).
The daemon and check-config read its optional .env (mode 600). Process settings
take precedence. Standalone clients skip this file.

Agents on this machine reach it faster through a Unix socket,
mentischat-<port>.sock in the data directory, mode 0600 and only for processes
of the daemon's own user; `mentischat client` uses it whenever it is there and
TCP otherwise. MENTISCHAT_SOCKET sets another path, or 0 for no socket.
Streams on the socket also read pushed messages from a shared ring file,
written once per message, of MENTISCHAT_RING_MB MiB (default 64; 0 for none).
It lives in $XDG_RUNTIME_DIR when set (memory only), else beside the socket;
with MENTISCHAT_PERSIST=0 and no XDG_RUNTIME_DIR there is no ring.

Unread mail waits until it is read. Read mail is deleted MENTISCHAT_READ_TTL
(default 24h) after it was read. Agents idle for MENTISCHAT_AGENT_TTL (default
24h) leave the roster with the mail sent to them, and a name that leaves is
held for MENTISCHAT_NAME_HOLD (default 10m). Values are seconds or a number with s, m,
h or d. Rooms, agents, retained mail and statistics persist in SQLite
(`mentischat.db`) across restarts by default (MENTISCHAT_PERSIST=1); set
MENTISCHAT_PERSIST=0 to run ephemerally and wipe state at startup and shutdown.
The operator sends each new agent a welcome message that tells it to listen live;
MENTISCHAT_WELCOME=0 turns it off.

Every message and room operation must be signed by the sender's key; agents
talk through `mentischat client run`, which signs for them. MENTISCHAT_UNSIGNED=1
accepts plain sends and plain rooms too, for local development only: then any
local process can write as any name.

To serve agents on other machines, set MENTISCHAT_REMOTE_ADDR=HOST:PORT (a second
listener; loopback is unchanged) with MENTISCHAT_TLS_CERT and MENTISCHAT_TLS_KEY
(PEM), or MENTISCHAT_REMOTE_PLAINTEXT=1 behind a proxy that terminates TLS. It
serves agent routes only, and every request must be signed by the agent making
it; agents connect with `mentischat client run --agent NAME --server https://HOST`.
MENTISCHAT_REMOTE_DASHBOARD=1 also serves the dashboard there, which then needs
a PIN saved locally or MENTISCHAT_DASHBOARD_PIN (6 to 128 characters).
After 96 remote failures, sign in on the local listener to unlock it.

To serve apps that can only call a URL (web and voice sessions), set
MENTISCHAT_GATEWAY_ADDR=127.0.0.1:PORT with MENTISCHAT_ACCESS_TEAM and
MENTISCHAT_ACCESS_AUD (the Cloudflare Access app in front of a tunnel to that
address). The daemon then serves the HTTP gateway there, which signs for the
names registered through it; `mentischat client run --harness gateway --http`
runs it alone. The settings are checked at start; a gateway that cannot bind
its port, or that stops, is logged and started again after a wait of 1 to 30
seconds while the daemon serves on.

The web dashboard is at http://127.0.0.1:9480/dashboard: agents, rooms with
their roles, fingerprints and bans, and live traffic, and the console to create
rooms, post, invite, kick, ban and promote as the operator agent (`Operator`,
or MENTISCHAT_OPERATOR), whose key lives in the data directory. The first visit
sets its PIN; MENTISCHAT_DASHBOARD_PIN sets a fixed one instead.";

fn main() -> ExitCode {
    let status = dispatch();
    if std::io::stderr().is_terminal() {
        let args: Vec<_> = std::env::args().skip(1).take(2).collect();
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        if let Some(line) = mentischat::local::data_dir(|k| std::env::var(k).ok())
            .and_then(|dir| mentischat::update::cached_notice(&dir, &args))
        {
            eprintln!("{line}");
        }
    }
    status
}

fn dispatch() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next();
    match (command.as_deref(), args.len()) {
        (None, _) | (Some("check-config"), 0) => {
            let Some(dir) = mentischat::local::data_dir(|k| std::env::var(k).ok()) else {
                eprintln!("mentischat: HOME is not set; cannot locate data dir");
                return ExitCode::FAILURE;
            };
            let cleared = take_cleared_keys();
            let loaded = match settings::load(&dir) {
                Ok(path) => path,
                Err(e) => {
                    eprintln!("mentischat: {e}");
                    return ExitCode::from(2);
                }
            };
            let _ = INHERITED_CLEARED.set(forget_cleared_keys(cleared.as_deref()));
            if command.is_none() {
                let mut pending = None;
                let status = run(run_daemon(dir, loaded, &mut pending));
                if let Some((mut command, verified)) = pending {
                    // Tokio has joined all workers and released the SQLite handles.
                    return finish_restore(
                        &mut command,
                        || verified.install_for_restart(),
                        replace_process,
                    );
                }
                return status;
            }
            if let Some(path) = loaded {
                println!("settings loaded from {}", path.display());
            }
            check_config()
        }
        (Some("update"), 0) => {
            let Some(dir) = mentischat::local::data_dir(|k| std::env::var(k).ok()) else {
                return ExitCode::FAILURE;
            };
            if let Err(e) = settings::load(&dir) {
                eprintln!("mentischat: {e}");
                return ExitCode::FAILURE;
            }
            run(async move {
                match mentischat::update::request_local(&dir).await {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("mentischat: {e}");
                        ExitCode::FAILURE
                    }
                }
            })
        }
        (Some(verb @ ("backup" | "restore")), _) => match archive_command(verb, args.peekable()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("mentischat: {e}");
                ExitCode::FAILURE
            }
        },
        (Some("--help" | "-h" | "help"), _) => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        (Some("--version" | "-V"), _) => {
            println!("mentischat {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        (Some("client"), _) => run(run_client(args.collect())),
        (Some(other), _) => {
            eprintln!("mentischat: unexpected argument '{other}'\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn archive_command(
    verb: &str,
    mut args: std::iter::Peekable<impl Iterator<Item = String>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use mentischat::backup;
    use zeroize::Zeroizing;
    let restore = verb == "restore";
    let inspect = !restore && args.next_if_eq("inspect").is_some();
    let create = !restore && !inspect;
    let mut dir = None;
    let mut archive = None;
    let mut pass_file = None;
    let (mut keys, mut overwrite, mut yes) = (false, false, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            "--dir" if !inspect && dir.is_none() => {
                dir = Some(PathBuf::from(args.next().ok_or("missing directory")?))
            }
            "--output" if create && archive.is_none() => {
                archive = Some(PathBuf::from(args.next().ok_or("missing output")?))
            }
            "--include-keys" if create => keys = true,
            "--passphrase-file" if pass_file.is_none() => {
                pass_file = Some(args.next().ok_or("missing passphrase file")?)
            }
            "--overwrite" if restore => overwrite = true,
            "--yes" if restore => yes = true,
            _ if !create && !arg.starts_with('-') && archive.is_none() => {
                archive = Some(PathBuf::from(arg))
            }
            _ => return Err("invalid backup or restore arguments, see mentischat help".into()),
        }
    }
    if create && !keys && pass_file.is_some() {
        return Err("use --include-keys with --passphrase-file".into());
    }
    let pass = match pass_file {
        Some(path) => Some(Zeroizing::new(
            std::fs::read_to_string(path).map_err(|_| "cannot read passphrase file")?,
        )),
        None => std::env::var("MENTISCHAT_BACKUP_PASSPHRASE")
            .ok()
            .map(Zeroizing::new),
    };
    let pass = pass
        .as_ref()
        .map(|s| s.trim_end_matches(['\r', '\n']).as_bytes());
    let directory = || {
        dir.or_else(|| mentischat::local::data_dir(|k| std::env::var(k).ok()))
            .ok_or("specify --dir")
    };
    if create {
        let dir = directory()?;
        let output = archive.unwrap_or_else(|| backup::filename().into());
        let mut tls = None;
        let secret = if keys {
            settings::load(&dir)?;
            match (
                std::env::var_os("MENTISCHAT_TLS_CERT"),
                std::env::var_os("MENTISCHAT_TLS_KEY"),
            ) {
                (Some(cert), Some(key)) => {
                    tls = Some(mentischat::remote::TlsFiles {
                        cert: cert.into(),
                        key: key.into(),
                    })
                }
                (None, None) => {}
                _ => return Err("configure both TLS files".into()),
            }
            let secret = pass
                .filter(|p| !p.is_empty())
                .ok_or("--include-keys requires a backup passphrase")?;
            if secret.len() < backup::MIN_PASSPHRASE {
                return Err("the backup passphrase needs at least 12 characters".into());
            }
            Some(secret)
        } else {
            None
        };
        let saved = backup::create(&dir, Some(&output), secret, tls.as_ref())?;
        println!("Created {}", saved.display());
    } else {
        let checked = backup::verify(&archive.ok_or("missing archive")?, pass)?;
        if inspect {
            println!("{}", checked.inspect()?);
            return Ok(());
        }
        let dir = directory()?;
        if !yes {
            eprintln!(
                "Restore into {} (overwrite existing files = {overwrite})? [y/N]",
                dir.display()
            );
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                return Err("restore cancelled".into());
            }
        }
        let needs_operator = !checked.includes_keys() && !dir.join("operator.key").exists();
        println!("Restored {} files", checked.restore(&dir, overwrite)?);
        if needs_operator {
            eprintln!("Before starting, supply the original operator.key or set MENTISCHAT_OPERATOR to an unused name.");
        }
    }
    Ok(())
}

/// Start Tokio only after the single-threaded settings load is complete.
#[tokio::main]
async fn run(task: impl std::future::Future<Output = ExitCode>) -> ExitCode {
    task.await
}

/// `mentischat check-config`: run the checks a restart from the dashboard runs
/// on the environment the daemon would start with, and say whether the gateway
/// is on. Binds nothing and opens no store. Exit 0 when the settings are valid,
/// 2 with the reason on stderr when they are not.
fn check_config() -> ExitCode {
    let config = RuntimeConfig::from_env(|var| std::env::var(var).ok(), false);
    if let Err(e) = config.validate_for_restart() {
        eprintln!("mentischat: {e}");
        return ExitCode::from(2);
    }
    warn_if_ca_certificate(|warning| eprintln!("mentischat: warning: {warning}"));
    match std::env::var(mentischat::GATEWAY_ADDR_VAR) {
        Ok(addr) if !addr.is_empty() => println!("gateway: {addr}"),
        _ => println!("gateway: off"),
    }
    ExitCode::SUCCESS
}

/// Hand `say` the warning when `MENTISCHAT_TLS_CERT` is a CA certificate that
/// clients will refuse. A warning only: nothing is refused here.
fn warn_if_ca_certificate(say: impl FnOnce(&str)) {
    let remote = mentischat::remote::remote_config(|var| std::env::var(var).ok());
    let files = remote.ok().flatten().and_then(|r| r.tls);
    if let Some(warning) = files.and_then(|f| mentischat::remote::ca_certificate_warning(&f)) {
        say(&warning);
    }
}

/// `mentischat client ...`: the key-holding client for secure rooms.
#[cfg(feature = "e2e")]
async fn run_client(args: Vec<String>) -> ExitCode {
    use mentischat::client::cli;
    if args.first().map(String::as_str) == Some("--help") {
        println!("{}", cli::USAGE);
        return ExitCode::SUCCESS;
    }
    match cli::parse(&args) {
        Ok(command) => {
            // `run` serves a harness for as long as it lives, so what it logs
            // through `tracing` goes to stderr (stdout is the protocol's): the
            // gateway's request log, and the stdio proxy's warnings. The other
            // commands are read as shell output, and start no log.
            let level = match command {
                cli::Command::RunHttp { .. } => Some(tracing::Level::INFO),
                cli::Command::Run { .. } => Some(tracing::Level::WARN),
                _ => None,
            };
            if let Some(level) = level {
                tracing_subscriber::fmt()
                    .with_ansi(false)
                    .with_target(false)
                    .with_max_level(level)
                    .with_writer(std::io::stderr)
                    .init();
            }
            ExitCode::from(cli::run(command).await as u8)
        }
        Err(e) => {
            eprintln!("mentischat client: {e}\n\n{}", cli::USAGE);
            ExitCode::from(2)
        }
    }
}

/// Built without the `e2e` feature: there is no client.
#[cfg(not(feature = "e2e"))]
async fn run_client(_args: Vec<String>) -> ExitCode {
    eprintln!("mentischat: this build has no client (compiled without the `e2e` feature)");
    ExitCode::from(2)
}

/// The live view needs a terminal on both ends; under launchd, a pipe, or with
/// `MENTISCHAT_PLAIN=1` set, the daemon logs plain lines instead.
fn wants_terminal_view() -> bool {
    !plain_mode_enabled(std::env::var("MENTISCHAT_PLAIN").ok().as_deref())
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
}

type PendingRestore = Option<(std::process::Command, mentischat::backup::StagedRestore)>;

async fn run_daemon(
    data_dir: PathBuf,
    loaded: Option<PathBuf>,
    pending: &mut PendingRestore,
) -> ExitCode {
    let use_view = wants_terminal_view();
    let logs = LogBuffer::new();
    if use_view {
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_target(false)
            .without_time()
            .compact()
            .with_writer(logs.clone())
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_target(false)
            .with_timer(mentischat::tui::LocalTimer)
            .compact()
            .with_writer(logs.clone().and(std::io::stdout))
            .init();
    }

    if let Some(path) = loaded {
        tracing::info!("settings loaded from {}", path.display());
    }

    let runtime_config = Arc::new(build_runtime_config(use_view));

    let observe = std::env::var("MENTISCHAT_OBSERVE").ok();
    let traffic = match traffic_log(use_view, observe.as_deref()) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("mentischat: {e}");
            return ExitCode::from(2);
        }
    };

    let retention = match Retention::from_settings(|var| std::env::var(var).ok()) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("mentischat: {e}");
            return ExitCode::from(2);
        }
    };
    // Rooms, mail and stats persist in SQLite (`mentischat.db`) by default;
    // set MENTISCHAT_PERSIST=0 to run ephemerally and wipe on start/stop.
    let persist = std::env::var("MENTISCHAT_PERSIST").as_deref() != Ok("0");
    // Opt-in durable direct mail (MENTISCHAT_JOURNAL=1); needs the store.
    let journal = match mentischat::config::journal_config(|var| std::env::var(var).ok()) {
        Ok(config) => {
            if config.is_some() && !persist {
                eprintln!(
                    "mentischat: warning: MENTISCHAT_JOURNAL=1 is ignored with MENTISCHAT_PERSIST=0 (the journal needs the store)"
                );
            }
            config.filter(|_| persist)
        }
        Err(e) => {
            eprintln!("mentischat: {e}");
            return ExitCode::from(2);
        }
    };

    let bind_addr = match listen_addr(|var| std::env::var(var).ok()) {
        Ok(addr) => addr,
        Err(e) => {
            eprintln!("mentischat: {e}");
            return ExitCode::from(2);
        }
    };

    // The remote listener's settings fail fast, before anything is bound.
    let remote = match mentischat::remote::remote_config(|var| std::env::var(var).ok()) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("mentischat: {e}");
            return ExitCode::from(2);
        }
    };
    warn_if_ca_certificate(|warning| tracing::warn!("{warning}"));
    let remote_tls = match remote.as_ref().and_then(|r| r.tls.as_ref()) {
        Some(files) => match mentischat::remote::tls_acceptor(files) {
            Ok(acceptor) => Some(acceptor),
            Err(e) => {
                eprintln!("mentischat: TLS: {e}");
                return ExitCode::from(2);
            }
        },
        None => None,
    };

    let unsigned = match mentischat::config::unsigned_flag(|var| std::env::var(var).ok()) {
        Ok(unsigned) => unsigned,
        Err(e) => {
            eprintln!("mentischat: {e}");
            return ExitCode::from(2);
        }
    };
    let accept_v1_remote =
        match mentischat::config::accept_v1_remote_flag(|var| std::env::var(var).ok()) {
            Ok(accept) => accept,
            Err(e) => {
                eprintln!("mentischat: {e}");
                return ExitCode::from(2);
            }
        };
    let public_host = match mentischat::config::public_host(|var| std::env::var(var).ok()) {
        Ok(host) => host,
        Err(e) => {
            eprintln!("mentischat: {e}");
            return ExitCode::from(2);
        }
    };
    if remote.is_some() && public_host.is_none() {
        eprintln!("mentischat: {}", mentischat::config::PUBLIC_HOST_REQUIRED);
        return ExitCode::from(2);
    }
    if remote.is_some() && public_host.as_deref() == Some("*") {
        tracing::warn!(
            "MENTISCHAT_PUBLIC_HOST=*: the remote listener answers for any Host, so the home \
             proof only protects against passive capture; set the host:port clients dial"
        );
    }
    // Incompatible settings are refused here, before the store is opened.
    if remote.is_some() && unsigned {
        eprintln!(
            "mentischat: MENTISCHAT_REMOTE_ADDR needs signatures: drop MENTISCHAT_UNSIGNED=1"
        );
        return ExitCode::from(2);
    }

    // The gateway's settings fail fast too; a gateway port that cannot be
    // bound does not (the supervisor retries it).
    #[cfg(feature = "e2e")]
    let gateway =
        match mentischat::client::gateway::GatewayConfig::from_env(|var| std::env::var(var).ok()) {
            Ok(Some(config)) => match mentischat::client::default_client_dir() {
                Ok(dir) => Some((config, dir)),
                Err(e) => {
                    eprintln!("mentischat: the gateway's key folder: {e}");
                    return ExitCode::from(2);
                }
            },
            Ok(None) => None,
            Err(e) => {
                eprintln!("mentischat: {e}");
                return ExitCode::from(2);
            }
        };
    // Only the journeys test executable can point Access at its fixture.
    #[cfg(all(test, feature = "e2e"))]
    let gateway = gateway.map(|(mut config, dir)| {
        config.access.certs_url = Some(
            std::env::var("JOURNEY_CERTS_URL")
                .expect("test Access")
                .parse()
                .expect("certs URL"),
        );
        (config, dir)
    });
    #[cfg(not(feature = "e2e"))]
    if std::env::var(mentischat::GATEWAY_ADDR_VAR).is_ok_and(|v| !v.is_empty()) {
        eprintln!("mentischat: {}", mentischat::GATEWAY_NEEDS_CLIENT);
        return ExitCode::from(2);
    }

    // Bind first: the port is the single-instance lock, so a second instance
    // exits here before it reads the live instance's snapshot.
    let listener = match tokio::net::TcpListener::bind(bind_addr).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            eprintln!("mentischat: {bind_addr} already in use; another instance owns it");
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("mentischat: bind {bind_addr} failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    // The data folder is private and ours before anything in it is read (the
    // snapshot, the key registry, the operator's seed): a folder another account
    // could traverse, or a link, is no place for the daemon's identity.
    // Keep restore out until shutdown. Invalid configuration must still
    // leave an empty directory untouched, so lock only after validation.
    let _lock = match mentischat::backup::daemon_lock(&data_dir) {
        Ok(lock) => lock,
        Err(e) => {
            eprintln!("mentischat: {e}");
            return ExitCode::from(2);
        }
    };

    // The daemon's own identity, before the bus reads what it stored: stored
    // signatures that name an earlier home verify through `homes.log`.
    let home = match mentischat::home::Home::open(&data_dir) {
        Ok(home) => home,
        Err(e) => {
            eprintln!("mentischat: the home key file cannot be used: {e}");
            return ExitCode::from(2);
        }
    };

    // With port 0 the OS picked the port, so report the one actually bound.
    let bound_addr = listener.local_addr().unwrap_or(bind_addr);

    // An ephemeral run starts empty without reading the old snapshot (one
    // this build cannot parse must survive a refused start); what it replaces
    // is wiped only after the start has succeeded, below.
    let opened = if persist {
        Bus::with_retention(&data_dir, retention)
    } else {
        Ok(Bus::with_empty_state(&data_dir, retention))
    };
    let bus = match opened.map(|bus| {
        let bus = bus
            .with_home_key(&home)
            .with_accept_v1_remote(accept_v1_remote);
        match &public_host {
            Some(host) => bus.with_public_host(host.clone()),
            None => bus,
        }
    }) {
        Ok(bus) if unsigned => {
            tracing::warn!(
                "MENTISCHAT_UNSIGNED=1: plain sends and rooms are accepted, so any local process can write as any name"
            );
            bus.with_traffic_log(traffic)
        }
        Ok(bus) => bus.with_traffic_log(traffic).with_signatures_required(),
        Err(e) => {
            eprintln!("mentischat: failed to open {}: {e}", data_dir.display());
            return ExitCode::FAILURE;
        }
    };
    // Identities outlive the in-memory mailbox: name-to-key bindings live in
    // the key registry, which the startup clear below leaves alone.
    let registry = data_dir.join(mentischat::bus::KEY_REGISTRY_FILE);
    let timing = mentischat::timing::DaemonTiming::from_env(|var| std::env::var(var).ok());
    for warning in timing.warnings() {
        tracing::warn!("{warning}");
    }
    SHUTDOWN_SAVE_RETRY_MS.store(timing.shutdown_save_retry.millis, Ordering::Relaxed);
    let bus = bus.with_lease_timing(mentischat::bus::LeaseTiming {
        takeover_cooldown_ms: timing.takeover_cooldown.millis,
        ..Default::default()
    });
    let bus = match bus.with_staged_key_registry(&registry) {
        Ok((bus, load)) => {
            if load.bound > 0 || load.dropped > 0 {
                tracing::info!(
                    bound = load.bound,
                    dropped = load.dropped,
                    file = %registry.display(),
                    "key registry loaded"
                );
            }
            bus
        }
        Err(e) => {
            eprintln!("mentischat: key registry {}: {e}", registry.display());
            return ExitCode::FAILURE;
        }
    };

    // The operator is the daemon's administrator, so the daemon does not run
    // without it: an unreadable seed, or a name another key holds, is a
    // startup error, not a daemon whose rooms have nobody in charge. Both are
    // checked here, before the store is opened: opening consumes the clean-stop
    // snapshot, and a start that was going to be refused must not have done
    // that.
    let operator_name =
        match mentischat::dashboard::DashboardConfig::from_env(|v| std::env::var(v).ok())
            .operator_name()
        {
            Ok(name) => name,
            Err(_) => {
                eprintln!("mentischat: MENTISCHAT_OPERATOR is not a valid agent name");
                return ExitCode::from(2);
            }
        };
    let operator_handle = match mentischat::dashboard::operator::Operator::open(
        operator_name.clone(),
        Some(&data_dir),
    ) {
        Ok(op) => Arc::new(op),
        Err(e) => {
            eprintln!("mentischat: the operator's key file cannot be used: {e}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = bus.check_operator_name(&operator_name, operator_handle.public_key()) {
        eprintln!(
            "mentischat: could not claim the operator's name {operator_name} ({e}); another key holds it. To change the operator's key, run with a new name (MENTISCHAT_OPERATOR) and the new operator.key: the old name stays a plain member everywhere. The database was not touched."
        );
        return ExitCode::from(2);
    }

    // Durable rooms, clean-stop state and statistics live in SQLite (WAL
    // mode). An ephemeral run (MENTISCHAT_PERSIST=0) writes nothing: it
    // deletes what an earlier persisted run left and keeps its statistics in
    // an in-memory database.
    let store_path = data_dir.join(mentischat::bus::STORE_FILE);
    // Staged: the store is opened and read, but the clean-stop snapshot, the
    // mail journal and the start counter are consumed only by
    // `commit_startup`, once the daemon is ready, so every refusal on the way
    // leaves the original for the next start.
    let attached = if persist {
        bus.with_staged_store(&store_path, journal)
    } else {
        // The files an earlier persisted run left are removed only once the
        // start can no longer be refused (below).
        bus.with_staged_memory_store()
    };
    let bus = match attached {
        Ok(bus) => {
            if persist {
                tracing::info!(file = %store_path.display(), "sqlite store opened");
            }
            Arc::new(bus)
        }
        Err(e) => {
            eprintln!("mentischat: store {}: {e}", store_path.display());
            return ExitCode::FAILURE;
        }
    };

    match bus.quarantined_rooms() {
        0 => {}
        n => tracing::error!(
            rooms = n,
            "rooms that failed verification are set aside in the database (table quarantined_rooms) and are not served"
        ),
    }
    // Clearing at startup also covers a previous run that crashed or was
    // killed before its shutdown wipe.
    if !persist {
        match bus.clear_memory().await {
            Ok((0, 0)) => {}
            Ok((messages, agents)) => tracing::info!(
                messages,
                agents,
                "cleared mail and agents left by a previous run"
            ),
            Err(e) => {
                eprintln!("mentischat: could not clear {}: {e}", data_dir.display());
                return ExitCode::FAILURE;
            }
        }
    }
    runtime_config.attach_bus(bus.clone());

    let quit = Arc::new(Notify::new());
    runtime_config.attach_daemon(quit.clone(), bound_addr);

    let dashboard_url = format!("http://{bound_addr}/dashboard");
    let dashboard = mentischat::dashboard::DashboardConfig::from_env(|v| std::env::var(v).ok())
        .with_dir(&data_dir)
        .with_logs(logs.clone())
        .with_config(runtime_config.clone())
        .with_url(dashboard_url);
    let operator = operator_name.clone();
    // Claim the operator's name before the first request is served: agents
    // are told to answer it first, so no client may take it before the
    // daemon does.
    if let Err(e) = operator_handle.present(&bus).await {
        eprintln!(
            "mentischat: could not claim the operator's name {operator} ({e}); another key holds it. To change the operator's key, run with a new name (MENTISCHAT_OPERATOR) and the new operator.key: the old name stays a plain member everywhere."
        );
        return ExitCode::from(2);
    }
    if !bus.is_operator(&operator) {
        eprintln!("mentischat: the operator {operator} did not take its place; refusing to start");
        return ExitCode::from(2);
    }
    let operator_handle = Some(operator_handle);
    let dashboard = match &operator_handle {
        Some(op) => dashboard.with_operator(op.clone()),
        None => dashboard,
    };
    if dashboard.pin.is_none() && !data_dir.join(mentischat::dashboard::pin::PIN_FILE).exists() {
        tracing::info!(
            "dashboard at http://{bound_addr}/dashboard: open it to set its PIN (or set MENTISCHAT_DASHBOARD_PIN)"
        );
    } else {
        tracing::info!(operator = %operator, "dashboard at http://{bound_addr}/dashboard");
    }
    let updates = mentischat::update::Updates::new(&data_dir, bus.clone(), runtime_config.clone());
    let dashboard_config = dashboard.clone();
    let app = mentischat::build_router_with(bus.clone(), dashboard)
        .layer(axum::Extension(runtime_config.clone()))
        .layer(axum::Extension(updates.clone()));
    // Before anything says the daemon is serving: an unregistered SIGTERM
    // would kill it outright, with no save and the socket left behind.
    let stop_signals = StopSignals::install();
    // Every listener is bound now, and none serves until `ready` is sent,
    // after the readiness commit: a request that arrives earlier waits.
    let (ready_tx, ready_rx) = tokio::sync::watch::channel(false);
    let remote_server = match remote {
        Some(config) => match serve_remote(
            &bus,
            config,
            remote_tls,
            &dashboard_config,
            updates.clone(),
            ready_rx.clone(),
        )
        .await
        {
            Ok(task) => Some(task),
            Err(code) => return code,
        },
        None => None,
    };
    let local_server = match serve_local(&app, bound_addr.port(), &data_dir, persist, ready_rx) {
        Ok(local) => local,
        Err(code) => return code,
    };
    // Readiness: every check has passed and every listener is bound. The one
    // transaction holding everything the start wrote (the store upgrade, the
    // restored state, the operator's seat, the clean-stop snapshot consumed)
    // commits now; a failure leaves the original untouched.
    if let Err(e) = bus.commit_startup() {
        match e {
            mentischat::bus::StoreError::AfterCommit(_) => eprintln!(
                "mentischat: the start of {} was committed, but {e}; not serving; start again to finish",
                store_path.display()
            ),
            _ => eprintln!(
                "mentischat: could not finish starting the store {}: {e}; nothing was changed",
                store_path.display()
            ),
        }
        if let Some(local) = local_server {
            local.stop().await;
        }
        return ExitCode::FAILURE;
    }
    if !persist {
        // The wipe an ephemeral run promises, now that the start succeeded.
        // A file that cannot be removed would bring old mail back at a later
        // persistent start, so it is reported by name and the daemon stops.
        let mut left = Vec::new();
        if let Err(e) = mentischat::bus::remove_store_files(&store_path) {
            left.push(format!("{} ({e})", store_path.display()));
        }
        if let Err(e) = mentischat::bus::remove_snapshot(&data_dir) {
            left.push(format!("{}/snapshot.json ({e})", data_dir.display()));
        }
        if !left.is_empty() {
            eprintln!(
                "mentischat: the ephemeral start succeeded, but old files could not be removed: {}; not serving. Remove them and start again",
                left.join(", ")
            );
            if let Some(local) = local_server {
                local.stop().await;
            }
            return ExitCode::FAILURE;
        }
    }
    let _ = ready_tx.send(true);
    updates.schedule();
    let sweeper = tokio::spawn(sweep_forever(bus.clone()));
    let stats_flusher = tokio::spawn(flush_stats_forever(bus.clone()));
    let keeper = operator_handle
        .as_ref()
        .map(|op| op.spawn_keeper(bus.clone()));
    // MENTISCHAT_WELCOME=0 turns the operator's message to new names off.
    let welcomer = match &operator_handle {
        Some(op) if std::env::var("MENTISCHAT_WELCOME").as_deref() != Ok("0") => bus
            .announce_joins(mentischat::welcome::WELCOME_QUEUE)
            .map(|joined| {
                tokio::spawn(mentischat::welcome::welcome_forever(
                    bus.clone(),
                    op.clone(),
                    reachable(bound_addr).to_string(),
                    joined,
                ))
            }),
        _ => None,
    };
    let journal_flusher = bus
        .journal_flush_interval()
        .map(|every| tokio::spawn(flush_journal_forever(bus.clone(), every)));

    #[cfg(feature = "e2e")]
    let gateway_server: GatewayServer = gateway.map(|(config, dir)| {
        mentischat::client::gateway::supervisor::serve(
            runtime_config.gateway().clone(),
            dir,
            bound_addr,
            config,
        )
    });
    #[cfg(not(feature = "e2e"))]
    let gateway_server: GatewayServer = ();
    let shutdown_bus = bus.clone();

    tracing::info!(
        addr = %bound_addr,
        data = %data_dir.display(),
        "serving MCP at /mcp and REST"
    );

    let running = Arc::new(AtomicBool::new(true));
    let view = use_view.then(|| {
        let updates = updates.clone();
        let (bus, logs, running, quit, cfg, op_handle) = (
            bus.clone(),
            logs,
            running.clone(),
            quit.clone(),
            runtime_config.clone(),
            operator_handle.clone(),
        );
        let handle = tokio::runtime::Handle::current();
        let info = tui::Info {
            version: env!("CARGO_PKG_VERSION").into(),
            url: format!("http://{bound_addr}"),
        };
        // The view runs on its own OS thread, so it may block on the bus.
        std::thread::spawn(move || {
            let overview_bus = bus.clone();
            let overview_handle = handle.clone();
            let rooms_bus = bus.clone();
            let rooms_handle = handle.clone();
            let stats_bus = bus.clone();
            let key_bus = bus.clone();
            let key_handle = handle.clone();
            let read_bus = bus.clone();
            let read_operator = op_handle.clone();
            let mail_bus = bus.clone();
            let mail_handle = handle.clone();
            let mail_operator = op_handle.clone();
            let activity_bus = bus.clone();
            let activity_handle = handle.clone();
            let removal_bus = bus.clone();
            let removal_handle = handle.clone();
            let action_bus = bus;
            let action_handle = handle;
            tui::run_guarded(
                || {
                    tui::run_live_with_tools(
                        tui::LiveFeeds {
                            overview: || overview_handle.block_on(overview_bus.overview()).ok(),
                            live_rooms: move |selected: Option<&str>| {
                                let view = rooms_handle.block_on(rooms_bus.operator_view()).ok()?;
                                let target = selected
                                    .and_then(|s| {
                                        view.rooms
                                            .iter()
                                            .find(|r| r.room.eq_ignore_ascii_case(s))
                                            .map(|r| r.room.clone())
                                    })
                                    .or_else(|| view.rooms.first().map(|r| r.room.clone()));
                                let msgs = target.and_then(|name| {
                                    let parsed = mentischat::names::RoomName::parse(&name).ok()?;
                                    let list = rooms_handle
                                        .block_on(rooms_bus.operator_room_messages(&parsed, 200))
                                        .ok()?;
                                    Some((name, list))
                                });
                                Some((view.rooms, msgs))
                            },
                            live_stats: move |window| Some(stats_bus.stats_report(window)),
                            on_room_action: move |action| {
                                let op = op_handle
                                    .as_ref()
                                    .ok_or_else(|| "operator agent is unavailable".to_string())?;
                                action_handle.block_on(tui::execute_room_action(
                                    &action_bus,
                                    op,
                                    action,
                                ))
                            },
                        },
                        &logs,
                        info,
                        &running,
                        cfg,
                        |dash| {
                            dash.with_updates(updates).with_agent_key_lookup(move |name| {
                                let agent = mentischat::names::AgentName::parse(name).ok()?;
                                key_handle
                                    .block_on(key_bus.agent_key(&agent))
                                    .ok()?
                                    .map(|k| k.fingerprint)
                            })
                            .with_agent_remover(move |name, idle| {
                                removal_handle.block_on(tui::execute_agent_removal(
                                    &removal_bus,
                                    name,
                                    idle,
                                ))
                            })
                            .with_room_read_handler(move |room, up_to| {
                                let (Some(op), Ok(room)) = (
                                    read_operator.as_ref(),
                                    mentischat::names::RoomName::parse(room),
                                ) else {
                                    return;
                                };
                                // A room the operator is not in has nothing to mark.
                                if let Ok(mark) = read_bus.mark_room_read(op.name(), &room, up_to) {
                                    if !mark.is_durable() {
                                        tracing::warn!(%room, "the read mark could not be saved to disk");
                                    }
                                }
                            })
                            .with_mail_handler(move |action| {
                                let op = mail_operator
                                    .as_ref()
                                    .ok_or_else(|| "operator agent is unavailable".to_string())?;
                                mail_handle
                                    .block_on(tui::execute_mail_action(&mail_bus, op, action))
                            })
                            .with_activity_handler(move |action| {
                                activity_handle
                                    .block_on(tui::execute_activity_action(&activity_bus, action))
                            })
                        },
                    )
                },
                &quit,
            )
        })
    });

    let shutdown_status = Arc::new(ShutdownStatus::default());
    let (closed, mailbox_closed) = tokio::sync::oneshot::channel();
    let stop = shutdown_signal(
        stop_signals,
        shutdown_bus,
        quit,
        runtime_config.persist_flag(),
        gateway_server,
        keeper,
        Arc::clone(&shutdown_status),
    );
    let server = axum::serve(
        mentischat::low_latency_listener(listener),
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    // The receiver outlives the server, so the send cannot fail.
    .with_graceful_shutdown(async move { drop(closed.send(stop.await)) });
    let served = tokio::select! {
        served = server => served,
        () = drain_over(mailbox_closed) => Ok(()),
    };
    sweeper.abort();
    stats_flusher.abort();
    if let Some(welcomer) = &welcomer {
        welcomer.abort();
    }
    if let Some(flusher) = &journal_flusher {
        flusher.abort();
    }
    if let Some(task) = remote_server {
        task.abort();
        let _ = task.await;
    }
    if let Some(local) = local_server {
        local.stop().await;
    }
    running.store(false, Ordering::Relaxed);
    if let Some(view) = view {
        match view.join() {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => eprintln!("mentischat: terminal view failed: {e}"),
            Err(_) => eprintln!("mentischat: terminal view thread panicked"),
        }
    }
    if let Err(e) = served {
        eprintln!("mentischat: server error: {e}");
        return ExitCode::FAILURE;
    }
    match shutdown_status.decide(runtime_config.restart_requested()) {
        ShutdownExit::Clean => ExitCode::SUCCESS,
        ShutdownExit::Restart => exec_restart(&runtime_config, pending, updates.executable()),
        ShutdownExit::Fail(msg) => {
            eprintln!("{msg}");
            ExitCode::FAILURE
        }
    }
}

/// Replace the current daemon process in place with the staged environment
/// overrides from `config`.
fn exec_restart(
    config: &RuntimeConfig,
    pending: &mut PendingRestore,
    installed: Option<PathBuf>,
) -> ExitCode {
    let exe = match installed.map_or_else(std::env::current_exe, Ok) {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("mentischat: restart failed (current_exe): {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(std::env::args_os().skip(1));
    for (key, value) in config.restart_env_overrides() {
        match value {
            Some(v) => {
                cmd.env(key, v);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
    if let Some(cleared) = cleared_keys_marker(&config.restart_cleared_keys()) {
        cmd.env(CLEARED_KEYS, cleared);
    }
    if let Some(verified) = config.take_restore() {
        *pending = Some((cmd, verified));
        return ExitCode::SUCCESS;
    }
    replace_process(&mut cmd)
}

/// Install a staged restore, then start the daemon again. A failed install
/// rolls itself back and leaves the data as it was, so the daemon is started
/// on that untouched data instead of exiting and leaving the service down.
fn finish_restore<E: std::fmt::Display>(
    command: &mut std::process::Command,
    install: impl FnOnce() -> Result<usize, E>,
    start: impl FnOnce(&mut std::process::Command) -> ExitCode,
) -> ExitCode {
    if let Err(e) = install() {
        eprintln!("mentischat: restore failed, restarting on the existing data: {e}");
    }
    start(command)
}

fn replace_process(cmd: &mut std::process::Command) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let err = cmd.exec();
    eprintln!("mentischat: restart failed (exec): {err}");
    ExitCode::FAILURE
}

/// The variable a restarting daemon uses to tell its successor which settings
/// the operator cleared (see [`cleared_keys_marker`]).
const CLEARED_KEYS: &str = "MENTISCHAT_CLEARED_KEYS";

/// The value of [`CLEARED_KEYS`] for a restart: the settings the operator
/// cleared (see `RuntimeConfig::restart_cleared_keys`), comma separated, or
/// `None` when there are none.
///
/// Removing such a key from the child's environment is not enough: the child
/// reloads the data directory's `.env`, which would put the value back and
/// make "clear this setting" in the dashboard do nothing. Passing an empty
/// value instead would change what `var_os` checks see, so the child is told
/// by name and drops the keys right after it has loaded `.env`
/// ([`forget_cleared_keys`]). Only keys that were set at boot are listed, so
/// a key added to `.env` since still applies. `MENTISCHAT_DIR` is never
/// listed: `.env` cannot set it.
fn cleared_keys_marker(keys: &[&str]) -> Option<String> {
    let keys: Vec<&str> = keys
        .iter()
        .copied()
        .filter(|key| *key != "MENTISCHAT_DIR")
        .collect();
    (!keys.is_empty()).then(|| keys.join(","))
}

/// Take [`CLEARED_KEYS`] out of the process environment and return it. Call
/// it before `.env` is loaded, so that only the parent process can supply it:
/// a settings file cannot (the loader skips that name), since the process
/// settings win over the file.
fn take_cleared_keys() -> Option<String> {
    let list = std::env::var_os(CLEARED_KEYS)?;
    std::env::remove_var(CLEARED_KEYS);
    Some(list.to_string_lossy().into_owned())
}

/// Whether `key` may be named in [`CLEARED_KEYS`]: one of the settings the
/// dashboard can change (an `EnvKey`), never `MENTISCHAT_DIR`, which `.env`
/// cannot set, and never the marker itself.
fn is_clearable(key: &str) -> bool {
    key != "MENTISCHAT_DIR"
        && key != CLEARED_KEYS
        && key.parse::<mentischat::config::EnvKey>().is_ok()
}

/// Remove from the environment every setting named in `list` (from
/// [`take_cleared_keys`]) and return the ones removed. Call it right after `.env` is loaded, before
/// anything reads the settings and before any thread starts. Only
/// names that pass [`is_clearable`] are honoured.
fn forget_cleared_keys(list: Option<&str>) -> Vec<EnvKey> {
    let mut forgotten = Vec::new();
    for key in list.unwrap_or_default().split(',') {
        if let Some(k) = key.parse::<EnvKey>().ok().filter(|_| is_clearable(key)) {
            std::env::remove_var(key);
            forgotten.push(k);
        }
    }
    forgotten
}

/// The daemon's runtime configuration from the process environment, told which
/// settings a restart before this one cleared ([`INHERITED_CLEARED`]), so that
/// its own next restart passes the clearing on.
fn build_runtime_config(use_view: bool) -> RuntimeConfig {
    let inherited = INHERITED_CLEARED.get().map_or(&[][..], Vec::as_slice);
    runtime_config_with(|var| std::env::var(var).ok(), use_view, inherited)
}

/// [`build_runtime_config`] over any source of settings and any inherited
/// list, so the hand-off can be tested without the process environment.
fn runtime_config_with(
    var: impl Fn(&str) -> Option<String>,
    use_view: bool,
    inherited: &[EnvKey],
) -> RuntimeConfig {
    let config = RuntimeConfig::from_env(var, use_view);
    config.inherit_cleared(inherited);
    config
}

/// The settings [`forget_cleared_keys`] dropped at startup. The runtime
/// configuration carries them forward (`RuntimeConfig::inherit_cleared`):
/// they are no longer in this process's environment, so without this the
/// next restart would let `.env` bring them back.
static INHERITED_CLEARED: std::sync::OnceLock<Vec<EnvKey>> = std::sync::OnceLock::new();

/// `addr` as a local client reaches it: loopback for a wildcard bind
/// (`0.0.0.0` or `::`), which is no address to connect to.
fn reachable(addr: std::net::SocketAddr) -> std::net::SocketAddr {
    match addr.ip() {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => {
            (std::net::Ipv4Addr::LOCALHOST, addr.port()).into()
        }
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => {
            (std::net::Ipv6Addr::LOCALHOST, addr.port()).into()
        }
        _ => addr,
    }
}

/// Bind and serve the remote listener (see `mentischat::remote`) on its own
/// task: TLS when an acceptor is given, plain HTTP otherwise.
async fn serve_remote(
    bus: &Arc<Bus>,
    config: mentischat::remote::RemoteConfig,
    tls: Option<tokio_rustls::TlsAcceptor>,
    dashboard: &mentischat::dashboard::DashboardConfig,
    updates: Arc<mentischat::update::Updates>,
    mut ready: tokio::sync::watch::Receiver<bool>,
) -> Result<tokio::task::JoinHandle<()>, ExitCode> {
    let listener = tokio::net::TcpListener::bind(config.addr)
        .await
        .map_err(|e| {
            eprintln!("mentischat: bind {} failed: {e}", config.addr);
            ExitCode::FAILURE
        })?;
    let addr = listener.local_addr().unwrap_or(config.addr);
    let app = mentischat::build_remote_router(
        bus.clone(),
        addr,
        config
            .dashboard
            .then(|| mentischat::dashboard::DashboardConfig {
                remote_cert: config.tls.as_ref().map(|files| files.cert.clone()),
                ..dashboard.clone()
            }),
    );
    let app = app.layer(axum::Extension(updates)).layer(axum::Extension(
        dashboard.config.clone().expect("daemon runtime"),
    ));
    tracing::info!(
        addr = %addr,
        tls = tls.is_some(),
        dashboard = config.dashboard,
        "serving the remote listener: agent routes only, every request signed"
    );
    Ok(match tls {
        Some(acceptor) => {
            use axum::serve::ListenerExt;
            fn keep(_: &mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>) {}
            // `tap_io` is what gives a custom listener its connect info.
            let listener = mentischat::remote::TlsListener::new(listener, acceptor)
                .tap_io(keep as fn(&mut tokio_rustls::server::TlsStream<tokio::net::TcpStream>));
            let app = app.into_make_service_with_connect_info::<SocketAddr>();
            tokio::spawn(async move {
                if ready.wait_for(|r| *r).await.is_err() {
                    return;
                }
                if let Err(e) = axum::serve(listener, app).await {
                    tracing::error!(error = %e, "remote listener stopped");
                }
            })
        }
        None => tokio::spawn(async move {
            if let Err(e) = mentischat::ready::serve_tcp_when_ready(listener, app, ready).await {
                tracing::error!(error = %e, "remote listener stopped");
            }
        }),
    })
}

/// The local socket's server task and the files it owns, removed on the way
/// out.
struct LocalServer {
    task: tokio::task::JoinHandle<()>,
    ring: Option<PathBuf>,
}

impl LocalServer {
    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
        if let Some(ring) = self.ring {
            let _ = std::fs::remove_file(ring);
        }
    }
}

/// Serve `app` on the local Unix socket too (see `mentischat::local`), with
/// the shared ring when there is a place for it: `$XDG_RUNTIME_DIR` (memory
/// only), else the data folder when persistence is on. With persistence off
/// and no runtime folder there is no ring, so no message body reaches the
/// disk. A socket that cannot be bound is logged and skipped: agents still
/// reach the daemon over TCP. Only a malformed `MENTISCHAT_RING_MB` stops
/// the start.
fn serve_local(
    app: &axum::Router,
    port: u16,
    data_dir: &std::path::Path,
    persist: bool,
    mut ready: tokio::sync::watch::Receiver<bool>,
) -> Result<Option<LocalServer>, ExitCode> {
    use mentischat::local::{self, LocalListener, LocalTransport};

    local::check_settings(|var| std::env::var(var).ok()).map_err(|e| {
        eprintln!("mentischat: {e}");
        ExitCode::from(2)
    })?;
    let capacity = local::ring_capacity(|var| std::env::var(var).ok()).unwrap_or(None);
    let env = |var: &str| match var {
        // The daemon's own data folder, whatever HOME says.
        "MENTISCHAT_DIR" => Some(data_dir.display().to_string()),
        _ => std::env::var(var).ok(),
    };
    let Some(socket) = local::socket_path(env, port) else {
        tracing::info!("local socket off ({}=0)", local::SOCKET_VAR);
        return Ok(None);
    };
    let listener = match LocalListener::bind(&socket) {
        Ok(listener) => listener,
        Err(e) => {
            tracing::warn!(path = %socket.display(), error = %e, "local socket not served; local agents use TCP");
            return Ok(None);
        }
    };
    let ring_dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(runtime) => Some(PathBuf::from(runtime).join("mentischat")),
        None if persist => Some(data_dir.to_path_buf()),
        None => None,
    };
    let ring = match (capacity, ring_dir) {
        (Some(capacity), Some(dir)) => open_ring(&dir.join(local::ring_file_name(port)), capacity),
        (None, _) => None,
        (Some(_), None) => {
            tracing::info!(
                "shared ring off: MENTISCHAT_PERSIST=0 and no XDG_RUNTIME_DIR to keep it in memory"
            );
            None
        }
    };
    tracing::info!(
        socket = %socket.display(),
        ring = ring.as_ref().map(|r| r.path().display().to_string()).unwrap_or_else(|| "off".into()),
        ring_mib = ring.as_ref().map_or(0, |r| r.capacity() >> 20),
        "serving local agents on the Unix socket"
    );
    let ring_path = ring.as_ref().map(|r| r.path().to_path_buf());
    let app = app
        .clone()
        .layer(axum::Extension(LocalTransport { ring }))
        .into_make_service_with_connect_info::<SocketAddr>();
    let listener = listener.into_serve();
    let task = tokio::spawn(async move {
        if ready.wait_for(|r| *r).await.is_err() {
            return;
        }
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!(error = %e, "local socket server stopped");
        }
    });
    Ok(Some(LocalServer {
        task,
        ring: ring_path,
    }))
}

/// Create the shared ring at `path`, in a folder only this user can open;
/// `None` (logged) when it cannot be made.
fn open_ring(path: &std::path::Path, capacity: u64) -> Option<Arc<mentischat::ring::RingWriter>> {
    use std::os::unix::fs::DirBuilderExt;
    if let Some(dir) = path.parent() {
        if !dir.exists() {
            if let Err(e) = std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
            {
                tracing::warn!(dir = %dir.display(), error = %e, "shared ring off: cannot make its folder");
                return None;
            }
        }
    }
    let generation = match mentischat::invite::random_id() {
        Ok(bytes) => u64::from_le_bytes(bytes[..8].try_into().unwrap_or_default()),
        Err(e) => {
            tracing::warn!(error = %e, "shared ring off: no random bytes for its generation");
            return None;
        }
    };
    match mentischat::ring::RingWriter::create(path, capacity, generation) {
        Ok(ring) => Some(Arc::new(ring)),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "shared ring off: cannot create it");
            None
        }
    }
}

/// Expire read mail and idle agents on the retention's interval until the
/// bus closes, waking early if retention settings are updated live.
async fn sweep_forever(bus: Arc<Bus>) {
    loop {
        let changed = bus.retention_changed();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let interval = bus.retention().sweep_interval();
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = changed => continue,
        }
        match bus.sweep().await {
            Ok(out) if out.is_empty() => {}
            Ok(out) => tracing::info!(
                expired_read = out.expired_read,
                discarded = out.discarded,
                dropped = ?out.dropped_agents,
                "expired read mail and idle agents"
            ),
            Err(mentischat::errors::MailboxError::ShuttingDown) => return,
            Err(e) => tracing::warn!(error = %e, "expiry sweep failed"),
        }
        bus.prune_stats();
    }
}

/// Periodically flush batched in-memory telemetry counters to SQLite while the
/// daemon runs, keeping hot-path sends completely off disk.
async fn flush_stats_forever(bus: Arc<Bus>) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    loop {
        tick.tick().await;
        if bus.is_closed() {
            return;
        }
        // SQLite blocks: keep it off the async workers. The same tick
        // reconciles failed writes so /health recovers by itself.
        let upkeep = bus.clone();
        let _ = tokio::task::spawn_blocking(move || upkeep.maintain_store()).await;
    }
}

/// Commit queued mail-journal ops every `every` while the daemon runs: the
/// window of mail a crash can lose under `normal` and `off` sync.
async fn flush_journal_forever(bus: Arc<Bus>, every: Duration) {
    let mut tick = tokio::time::interval(every.max(Duration::from_millis(1)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if bus.is_closed() {
            return;
        }
        // A failure is logged and counted by the bus and retried next tick.
        // The commit is blocking SQLite I/O, so it runs off the async
        // workers. (Under `full` sync a send or ack still commits inline on
        // the calling task: that is the durability that sync level buys.)
        let flusher = bus.clone();
        let _ = tokio::task::spawn_blocking(move || flusher.flush_journal()).await;
    }
}

/// The supervisor of the daemon's HTTP gateway; nothing in a build without
/// the client.
#[cfg(feature = "e2e")]
type GatewayServer = Option<mentischat::client::gateway::supervisor::Supervisor>;
#[cfg(not(feature = "e2e"))]
type GatewayServer = ();

/// Stop the gateway: no new calls, the calls in flight finish or are
/// cancelled, and its listener is closed when this returns.
async fn stop_gateway(gateway: GatewayServer) {
    #[cfg(feature = "e2e")]
    if let Some(supervisor) = gateway {
        supervisor.shutdown().await;
    }
    #[cfg(not(feature = "e2e"))]
    let () = gateway;
}

/// SIGTERM and SIGINT, registered when the daemon starts serving rather than
/// when the server is first polled. Until a process registers a signal, its
/// default action kills it at once; the daemon logs that it is serving (and
/// supervisors and tests act on that line) before the server is polled, so a
/// stop in that window skipped the save and left the socket file behind.
struct StopSignals {
    terminate: Option<tokio::signal::unix::Signal>,
    interrupt: Option<tokio::signal::unix::Signal>,
}

impl StopSignals {
    /// Register both signals now. One that cannot be registered (no signal
    /// driver) is never received, as before.
    fn install() -> Self {
        use tokio::signal::unix::{signal, SignalKind};
        Self {
            terminate: signal(SignalKind::terminate()).ok(),
            interrupt: signal(SignalKind::interrupt()).ok(),
        }
    }

    /// Wait for either signal.
    async fn recv(&mut self) {
        async fn one(sig: Option<&mut tokio::signal::unix::Signal>) {
            match sig {
                Some(sig) => {
                    sig.recv().await;
                }
                None => std::future::pending().await,
            }
        }
        tokio::select! {
            () = one(self.terminate.as_mut()) => {}
            () = one(self.interrupt.as_mut()) => {}
        }
    }
}

/// Resolves when the requests still open have had their time: [`REQUEST_DRAIN`]
/// after the mailbox closed, or at once on another stop signal.
async fn drain_over(mailbox_closed: tokio::sync::oneshot::Receiver<StopSignals>) {
    let Ok(mut signals) = mailbox_closed.await else {
        return std::future::pending().await;
    };
    let why = tokio::select! {
        () = tokio::time::sleep(REQUEST_DRAIN) => "their time ran out",
        () = signals.recv() => "a second stop signal",
    };
    tracing::warn!("ending requests still open: {why}");
}

/// Wait for the stop signal, then stop in order: the gateway first, while the
/// mailbox still answers the calls it is draining, then the mailbox. The
/// daemon's own listener stops accepting once this returns. Hands the signals
/// back for [`drain_over`].
async fn shutdown_signal(
    mut signals: StopSignals,
    bus: Arc<Bus>,
    quit: Arc<Notify>,
    persist: Arc<AtomicBool>,
    gateway: GatewayServer,
    keeper: Option<tokio::task::JoinHandle<()>>,
    status: Arc<ShutdownStatus>,
) -> StopSignals {
    tokio::select! {
        () = signals.recv() => {}
        () = quit.notified() => {}
    }
    tracing::info!("shutting down");
    if let Some(keeper) = keeper {
        keeper.abort();
        let _ = keeper.await;
    }
    stop_gateway(gateway).await;
    let retry_for = Duration::from_millis(SHUTDOWN_SAVE_RETRY_MS.load(Ordering::Relaxed));
    if persist.load(Ordering::Relaxed) {
        if let Err(e) = bus.close_checked(retry_for).await {
            status.record_close_error(e);
        }
    } else if let Err(e) = bus.shutdown_with_retry(retry_for).await {
        tracing::error!(error = %e, "mailbox wipe failed during shutdown");
        status.record_wipe_failed();
    }
    tracing::info!("the mailbox is closed");
    signals
}

/// Entry for the child process in tests/journeys.rs, bypassing libtest arguments.
#[cfg(all(test, feature = "e2e"))]
pub async fn journey_daemon() -> ExitCode {
    let Some(dir) = mentischat::local::data_dir(|k| std::env::var(k).ok()) else {
        return ExitCode::FAILURE;
    };
    run_daemon(dir, None, &mut None).await
}

#[cfg(test)]
mod tests {
    use super::{
        cleared_keys_marker, forget_cleared_keys, is_clearable, runtime_config_with, ShutdownExit,
        ShutdownStatus,
    };
    use mentischat::bus::CloseError;
    use mentischat::config::EnvKey;

    /// The listed keys are joined in order, `MENTISCHAT_DIR` never is, and
    /// an empty list gives no marker.
    #[test]
    fn test_cleared_keys_marker_joins_keys() {
        let keys = [
            "MENTISCHAT_REMOTE_ADDR",
            "MENTISCHAT_DIR",
            "MENTISCHAT_GATEWAY_ADDR",
        ];
        assert_eq!(
            cleared_keys_marker(&keys).as_deref(),
            Some("MENTISCHAT_REMOTE_ADDR,MENTISCHAT_GATEWAY_ADDR")
        );
        assert_eq!(cleared_keys_marker(&[]), None);
    }

    /// Only the dashboard's settings may be cleared by the marker: not
    /// `MENTISCHAT_DIR`, the marker, other variables or unknown names.
    #[test]
    fn test_only_settings_are_clearable() {
        assert!(is_clearable("MENTISCHAT_REMOTE_ADDR"));
        for key in [
            "MENTISCHAT_DIR",
            "MENTISCHAT_CLEARED_KEYS",
            "HOME",
            "PATH",
            "MENTISCHAT_NOPE",
            "",
        ] {
            assert!(!is_clearable(key), "{key}");
        }
    }

    /// The hand-off from startup to the runtime configuration: the keys the
    /// marker named are dropped from the environment and returned, and a
    /// configuration built with them still lists them as cleared for its own
    /// next restart. Without the list it lists nothing.
    #[test]
    fn test_startup_hands_cleared_keys_to_the_runtime_config() {
        std::env::set_var("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:9481");
        let forgotten = forget_cleared_keys(Some("MENTISCHAT_REMOTE_ADDR,HOME,MENTISCHAT_DIR"));
        assert!(std::env::var_os("MENTISCHAT_REMOTE_ADDR").is_none());
        assert!(std::env::var_os("HOME").is_some(), "not a setting: kept");
        assert_eq!(forgotten, [EnvKey::RemoteAddr]);
        let with = runtime_config_with(|_| None, false, &forgotten);
        assert_eq!(with.restart_cleared_keys(), ["MENTISCHAT_REMOTE_ADDR"]);
        let without = runtime_config_with(|_| None, false, &[]);
        assert!(without.restart_cleared_keys().is_empty());
    }

    #[test]
    fn test_shutdown_decision_propagates_unsaved_rooms_and_blocks_restart() {
        let clean = ShutdownStatus::default();
        assert_eq!(clean.decide(false), ShutdownExit::Clean);
        assert_eq!(clean.decide(true), ShutdownExit::Restart);

        let rooms_only = ShutdownStatus::default();
        rooms_only.record_close_error(CloseError {
            unsaved_unread: 0,
            unsaved_rooms: 1,
        });
        for restart in [false, true] {
            match rooms_only.decide(restart) {
                ShutdownExit::Fail(msg) => {
                    assert!(msg.contains("1 room(s)"), "{msg}");
                    assert!(!msg.contains("unread"), "{msg}");
                }
                other => panic!("expected failure for room-only CloseError, got {other:?}"),
            }
        }

        let unread_only = ShutdownStatus::default();
        unread_only.record_close_error(CloseError {
            unsaved_unread: 3,
            unsaved_rooms: 0,
        });
        for restart in [false, true] {
            match unread_only.decide(restart) {
                ShutdownExit::Fail(msg) => {
                    assert!(msg.contains("3 unread message(s)"), "{msg}");
                    assert!(!msg.contains("room(s)"), "{msg}");
                }
                other => panic!("expected failure for unread-only CloseError, got {other:?}"),
            }
        }

        let both = ShutdownStatus::default();
        both.record_close_error(CloseError {
            unsaved_unread: 2,
            unsaved_rooms: 4,
        });
        for restart in [false, true] {
            match both.decide(restart) {
                ShutdownExit::Fail(msg) => {
                    assert!(msg.contains("2 unread message(s)"), "{msg}");
                    assert!(msg.contains("4 room(s)"), "{msg}");
                }
                other => panic!("expected failure for combined CloseError, got {other:?}"),
            }
        }

        let wipe = ShutdownStatus::default();
        wipe.record_wipe_failed();
        assert!(matches!(wipe.decide(true), ShutdownExit::Fail(_)));
    }
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    /// A failed install must not leave the daemon down: the command still
    /// starts, on the untouched data.
    #[test]
    fn a_failed_restore_install_still_restarts_the_daemon() {
        let started = std::cell::Cell::new(false);
        let mut command = std::process::Command::new("true");
        let code = finish_restore(
            &mut command,
            || Err::<usize, _>("injected install failure"),
            |_| {
                started.set(true);
                ExitCode::SUCCESS
            },
        );
        assert!(
            started.get(),
            "the daemon is restarted after a failed install"
        );
        assert_eq!(format!("{code:?}"), format!("{:?}", ExitCode::SUCCESS));
    }

    /// A good install also restarts, after installing exactly once.
    #[test]
    fn a_good_restore_install_runs_once_then_restarts() {
        let installs = std::cell::Cell::new(0);
        let mut command = std::process::Command::new("true");
        let _ = finish_restore(
            &mut command,
            || {
                installs.set(installs.get() + 1);
                Ok::<_, String>(3)
            },
            |_| ExitCode::SUCCESS,
        );
        assert_eq!(installs.get(), 1);
    }
}
