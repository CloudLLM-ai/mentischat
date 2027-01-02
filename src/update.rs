//! Daemon-owned update checks and operator-triggered installs.
//! Commands only read the private cache. Only the daemon contacts the registry.
use crate::{bus::Bus, config::RuntimeConfig, private};
use axum::{
    extract::{Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::Duration,
};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const CACHE: &str = "update.json";
const MANUAL: &str =
    "Verify your backup, run cargo install mentischat --locked and restart the daemon.";

/// Whether a registry version is stable and strictly ahead in SemVer precedence.
pub fn newer(current: &str, latest: &str) -> bool {
    match (semver::Version::parse(current), stable(latest)) {
        (Ok(a), Some(b)) => b.cmp_precedence(&a).is_gt(),
        _ => false,
    }
}
fn stable(s: &str) -> Option<semver::Version> {
    semver::Version::parse(s).ok().filter(|v| v.pre.is_empty())
}
/// A future timestamp cannot postpone checks indefinitely.
pub fn fresh(age_seconds: i64) -> bool {
    (0..86400).contains(&age_seconds)
}
/// Interpret the optional MENTISCHAT_UPDATE_CHECK setting.
pub fn enabled(setting: Option<&str>) -> bool {
    !setting.is_some_and(|s| s.trim().eq_ignore_ascii_case("off"))
}
fn opted_in() -> bool {
    enabled(std::env::var("MENTISCHAT_UPDATE_CHECK").ok().as_deref())
}

/// Format one interactive notice, excluding streaming and protocol commands.
pub fn notice(tty: bool, args: &[&str], latest: &str) -> Option<String> {
    (tty && !matches!(
        args,
        [] | ["client", "stream" | "run" | "mcp" | "stdio", ..] | ["mcp" | "stdio", ..]
    ) && newer(CURRENT, latest))
    .then(|| {
        format!("mentischat {latest} is available (you have {CURRENT}): run `mentischat update`")
    })
}

/// Read at most one small file for an interactive CLI command.
pub fn cached_notice(dir: &Path, args: &[&str]) -> Option<String> {
    if !opted_in() {
        return None;
    }
    notice(true, args, &read_cache(dir)?.latest?)
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cache {
    latest: Option<String>,
    checked_at: Option<String>,
    attempted_at: Option<i64>,
}
fn read_cache(dir: &Path) -> Option<Cache> {
    let file = private::open_secret(&dir.join(CACHE)).ok()??;
    let mut cache: Cache = serde_json::from_reader(file.take(4096)).ok()?;
    if cache.attempted_at.is_none() {
        cache.attempted_at = cache
            .checked_at
            .as_deref()
            .and_then(|s| s.parse::<jiff::Timestamp>().ok())
            .map(|t| t.as_second());
    }
    Some(cache)
}
fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

async fn fetch() -> Option<String> {
    let mut res = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(format!("mentischat/{CURRENT} (update check)"))
        .build()
        .ok()?
        .get("https://crates.io/api/v1/crates/mentischat")
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = res.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    registry_version(&bytes)
}

/// Extract only the stable version from a registry response. Ignore all
/// other fields, including newer beta releases in the versions list.
pub fn registry_version(bytes: &[u8]) -> Option<String> {
    let data: Value = serde_json::from_slice(bytes).ok()?;
    let version = data["crate"]["max_stable_version"].as_str()?;
    stable(version).map(|v| v.to_string())
}

#[derive(Default, PartialEq, Eq, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    #[default]
    Idle,
    Checking,
    Installing,
    Restarting,
    Failed,
}
#[derive(Default)]
struct Progress {
    cache: Cache,
    phase: Phase,
    error: Option<String>,
    executable: Option<PathBuf>,
    /// Why this daemon could not install a release, when it could not.
    unavailable: Option<String>,
}

/// One shared coordinator per running daemon. All entry points reserve the
/// same phase before spawning work, and only a verified install can restart.
pub struct Updates {
    dir: PathBuf,
    bus: Arc<Bus>,
    config: Arc<RuntimeConfig>,
    runtime: tokio::runtime::Handle,
    progress: Mutex<Progress>,
    installer: fn(&str) -> Command,
    enabled: bool,
}

fn cargo(version: &str) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.args(["install", "mentischat", "--locked", "--version", version]);
    cmd
}

/// `CARGO_HOME`, else `$HOME/.cargo`: where Cargo keeps what it downloads.
fn cargo_home() -> Option<PathBuf> {
    std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))
}
/// Where an update is installed: `CARGO_INSTALL_ROOT`, else Cargo's home.
/// Only an absolute path counts.
fn install_root() -> Option<PathBuf> {
    std::env::var_os("CARGO_INSTALL_ROOT")
        .map(PathBuf::from)
        .or_else(cargo_home)
        .filter(|p| p.is_absolute())
}
/// Whether [`Command::new`] would find `program`.
fn runnable(program: &OsStr) -> bool {
    let executable = |path: PathBuf| {
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if Path::new(program).components().count() > 1 {
        return executable(program.into());
    }
    std::env::var_os("PATH")
        .is_some_and(|dirs| std::env::split_paths(&dirs).any(|dir| executable(dir.join(program))))
}
/// Whether a file can be made in `dir`, or in the nearest folder above it that
/// exists, as Cargo creates the rest. A read-only mount says no too.
fn writable(dir: &Path) -> bool {
    dir.ancestors()
        .find(|d| d.exists())
        .is_some_and(|d| tempfile::tempfile_in(d).is_ok())
}
/// Why an install by `program` could not work here: what a service's sandbox or
/// bare environment often lacks.
fn unavailable(program: &OsStr) -> Option<String> {
    if !runnable(program) {
        return Some(format!(
            "{} is not on the daemon's PATH",
            program.to_string_lossy()
        ));
    }
    let Some(root) = install_root() else {
        return Some("set CARGO_HOME or CARGO_INSTALL_ROOT to an absolute path".into());
    };
    [cargo_home(), Some(root.join("bin"))]
        .into_iter()
        .flatten()
        .find(|dir| !writable(dir))
        .map(|dir| format!("the daemon cannot write to {}", dir.display()))
}

impl Updates {
    /// Attach to a daemon inside its Tokio runtime, honoring the opt-out.
    pub fn new(dir: &Path, bus: Arc<Bus>, config: Arc<RuntimeConfig>) -> Arc<Self> {
        Self::build(dir, bus, config, cargo, opted_in())
    }
    /// Construct an isolated coordinator with an injected command, without
    /// scheduling registry access. Intended for installer contract tests.
    #[doc(hidden)]
    pub fn with_installer(
        dir: &Path,
        bus: Arc<Bus>,
        config: Arc<RuntimeConfig>,
        installer: fn(&str) -> Command,
    ) -> Arc<Self> {
        Self::build(dir, bus, config, installer, true)
    }
    fn build(
        dir: &Path,
        bus: Arc<Bus>,
        config: Arc<RuntimeConfig>,
        installer: fn(&str) -> Command,
        enabled: bool,
    ) -> Arc<Self> {
        let cache = if enabled {
            read_cache(dir).unwrap_or_default()
        } else {
            Cache::default()
        };
        let updates = Self {
            dir: dir.into(),
            bus,
            config,
            runtime: tokio::runtime::Handle::current(),
            progress: Mutex::new(Progress {
                cache,
                ..Default::default()
            }),
            installer,
            enabled,
        };
        if enabled {
            updates.probe();
        }
        Arc::new(updates)
    }
    /// Find out whether an install could work, and keep the answer for
    /// [`status`](Self::status), which does no disk I/O.
    fn probe(&self) {
        let why = unavailable((self.installer)(CURRENT).get_program());
        self.progress.lock().unavailable = why;
    }
    /// Start background checks after readiness. A failed attempt also
    /// consumes the daily allowance, preserving the last successful result.
    pub fn schedule(self: &Arc<Self>) {
        if !self.enabled {
            return;
        }
        let this = self.clone();
        self.runtime.spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            loop {
                this.check(false);
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
    }

    fn save(&self, cache: Cache) -> io::Result<()> {
        private::write_private_file(&self.dir.join(CACHE), &serde_json::to_vec(&cache)?)?;
        self.progress.lock().cache = cache;
        Ok(())
    }
    /// Persist a successful stable registry result. Invalid versions are rejected.
    fn record(&self, version: &str) -> io::Result<()> {
        stable(version).ok_or(io::ErrorKind::InvalidData)?;
        let time = jiff::Timestamp::now();
        self.save(Cache {
            latest: Some(version.into()),
            checked_at: Some(time.to_string()),
            attempted_at: Some(time.as_second()),
        })
    }
    fn check(self: &Arc<Self>, force: bool) -> bool {
        let mut p = self.progress.lock();
        if !self.enabled
            || !matches!(p.phase, Phase::Idle | Phase::Failed)
            || (!force
                && p.cache
                    .attempted_at
                    .is_some_and(|t| fresh(now().saturating_sub(t))))
        {
            return false;
        }
        let previous = p.phase;
        p.phase = Phase::Checking;
        p.cache.attempted_at = Some(now());
        let cache = p.cache.clone();
        drop(p);
        let this = self.clone();
        self.runtime.spawn(async move {
            let writer = this.clone();
            let _ = tokio::task::spawn_blocking(move || {
                writer.probe();
                writer.save(cache)
            })
            .await;
            let latest = fetch().await;
            let writer = this.clone();
            let ok = tokio::task::spawn_blocking(move || {
                latest.is_some_and(|v| writer.record(&v).is_ok())
            })
            .await
            .unwrap_or(false);
            let mut p = this.progress.lock();
            if !force {
                p.phase = previous
            } else if ok {
                p.phase = Phase::Idle;
                p.error = None
            } else {
                p.phase = Phase::Failed;
                p.error = Some("Update check failed. Try again later.".into())
            }
        });
        true
    }
    fn ready(&self) -> bool {
        self.enabled
            && self.config.can_restart()
            && self.config.persist()
            && !self.config.needs_restart()
            && !self.config.restart_requested()
    }
    /// Current dashboard and signed API snapshot, without disk or network I/O.
    pub fn status(&self) -> Value {
        let p = self.progress.lock();
        let latest = p.cache.latest.as_deref().filter(|s| stable(s).is_some());
        json!({
            "current": CURRENT,
            "latest": latest,
            "checkedAt": p.cache.checked_at,
            "available": latest.is_some_and(|v|newer(CURRENT,v)),
            "canUpdate": self.ready() && p.unavailable.is_none(),
            "unavailable": p.unavailable,
            "state": p.phase,
            "error": p.error
        })
    }
    /// Executable selected for a successful update, absent for normal restarts.
    pub fn executable(&self) -> Option<PathBuf> {
        self.progress.lock().executable.clone()
    }

    /// Reserve the install slot for an authenticated operator. Returns false
    /// when busy, disabled, lacking a newer release, or unable to install or
    /// restart.
    pub fn apply(self: &Arc<Self>) -> bool {
        let mut p = self.progress.lock();
        if !self.ready()
            || p.unavailable.is_some()
            || !matches!(p.phase, Phase::Idle | Phase::Failed)
        {
            return false;
        }
        let Some(version) = p.cache.latest.clone().filter(|v| newer(CURRENT, v)) else {
            return false;
        };
        p.phase = Phase::Installing;
        p.error = None;
        drop(p);
        let this = self.clone();
        self.runtime.spawn(async move {
            let worker = this.clone();
            let result = tokio::task::spawn_blocking(move || worker.install(&version))
                .await
                .unwrap_or(Err("Installer worker failed."));
            match result {
                Ok(path) if this.ready() && this.config.request_restart(false).is_ok() => {
                    {
                        let mut p = this.progress.lock();
                        p.executable = Some(path);
                        p.phase = Phase::Restarting;
                    }
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    this.config.trigger_shutdown();
                }
                other => {
                    let reason = other.err().unwrap_or("Restart unavailable.");
                    let mut p = this.progress.lock();
                    p.phase = Phase::Failed;
                    p.error = Some(format!("{reason} {MANUAL}"));
                }
            }
        });
        true
    }
    fn install(&self, version: &str) -> Result<PathBuf, &'static str> {
        self.bus
            .flush_journal()
            .map_err(|_| "Journal flush failed.")?;
        crate::backup::create(&self.dir, None, None, None)
            .map_err(|_| "Automatic backup failed.")?;
        let root = install_root().ok_or("Cannot locate Cargo install root.")?;
        let status = (self.installer)(version)
            .env("CARGO_INSTALL_ROOT", &root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| "Cannot start Cargo. Install Cargo and check PATH.")?;
        if !status.success() {
            return Err("Cargo installation failed.");
        }
        let path = root.join("bin/mentischat");
        let output = Command::new(&path)
            .arg("--version")
            .output()
            .map_err(|_| "Installed executable unavailable.")?;
        if !output.status.success() || output.stdout != format!("mentischat {version}\n").as_bytes()
        {
            return Err("Installed version mismatch.");
        }
        Ok(path)
    }
}

pub(crate) fn routes<S: Clone + Send + Sync + 'static>(
    bus: Arc<Bus>,
    dashboard: bool,
) -> Router<S> {
    let routes = if dashboard {
        Router::new()
            .route("/update", get(handle).post(handle))
            .route("/update/check", post(handle))
    } else {
        Router::new()
            .route("/backups/update/status", get(handle))
            .route("/backups/update/apply", post(handle))
    };
    routes.with_state((bus, dashboard))
}

async fn handle(State((bus, dashboard)): State<(Arc<Bus>, bool)>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 1024).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !dashboard
        && !crate::remote::backup_operator(&bus, &parts, &Sha256::digest(&bytes).into())
            .is_some_and(|signer| signer.operator)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"operator_only"})),
        )
            .into_response();
    }
    let Some(updates) = parts.extensions.get::<Arc<Updates>>() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if parts.method == Method::POST {
        let check = parts.uri.path().ends_with("/check");
        let accepted = if check {
            updates.check(true)
        } else {
            updates.apply()
        };
        if !accepted {
            // A check needs no Cargo, so what an install lacks is not why it
            // was refused.
            let why = if check {
                Value::Null
            } else {
                updates.status()["unavailable"].take()
            };
            return (
                StatusCode::CONFLICT,
                Json(json!({"error":"update_unavailable","message":why})),
            )
                .into_response();
        }
    }
    Json(updates.status()).into_response()
}

/// Ask the running local daemon to install its cached release. The operator
/// signature is bound to this data directory's home and the exact request.
/// No registry request originates in the CLI.
///
/// # Errors
/// Returns a diagnostic when local credentials, daemon or update are unavailable.
pub async fn request_local(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use crate::signed::{Binding, Keypair};
    let addr = crate::listen_addr(|k| std::env::var(k).ok())?;
    let host = addr.to_string();
    let operator =
        crate::dashboard::DashboardConfig::from_env(|k| std::env::var(k).ok()).operator_name()?;
    let mut seed = zeroize::Zeroizing::new(String::new());
    private::open_secret(&dir.join(crate::dashboard::operator::OPERATOR_KEY_FILE))?
        .ok_or("Start the daemon first.")?
        .take(128)
        .read_to_string(&mut seed)?;
    let keys = Keypair::from_seed(crate::signed::hex_decode(seed.trim())?);
    if !dir.join(crate::home::HOME_KEY_FILE).is_file() {
        return Err("Cannot find the running daemon’s home.".into());
    }
    let home = crate::home::Home::open(dir)?.id();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()?;
    let call = |method: Method, path: &'static str| {
        let signature = crate::remote::authorization_for(
            Binding::V2(home),
            operator.as_str(),
            &keys,
            (&host, method.as_str(), path),
            &[],
            (
                jiff::Timestamp::now().as_millisecond() as u64,
                *uuid::Uuid::new_v4().as_bytes(),
            ),
        );
        client
            .request(method, format!("http://{host}{path}"))
            .header("authorization", signature)
            .send()
    };
    let response = call(Method::POST, "/backups/update/apply")
        .await
        .map_err(|_| {
            "Cannot reach the local daemon. Check the listen port and start the daemon first."
        })?;
    if !response.status().is_success() {
        let refused: Value = serde_json::from_slice(&response.bytes().await?).unwrap_or_default();
        return Err(match refused["message"].as_str() {
            Some(why) => format!("Updates are not available here: {why}. See docs/UPDATES.md.").into(),
            None => "Update unavailable. Check the operator, cached release and restart settings in the dashboard.".into(),
        });
    }
    eprintln!("mentischat: backing up and installing the update");
    let mut response = response;
    loop {
        let status: Value = serde_json::from_slice(&response.bytes().await?)?;
        match status["state"].as_str() {
            Some("failed") => {
                return Err(status["error"].as_str().unwrap_or(MANUAL).to_owned().into())
            }
            Some("restarting") => {
                eprintln!("mentischat: restarting");
                return Ok(());
            }
            Some("installing") => {}
            _ if status["current"] == status["latest"] => return Ok(()),
            _ => return Err("Check update status in the dashboard.".into()),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        response = call(Method::GET, "/backups/update/status")
            .await?
            .error_for_status()?;
    }
}
