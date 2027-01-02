//! Shared backup operations. Dashboard routes are mounted inside the PIN
//! session middleware. All other requests carry the standard HTTP signature.
use super::{private, verify_in, write_archive, TlsFiles, LIMIT, MIN_PASSPHRASE};
use crate::{bus::Bus, config::RuntimeConfig};
use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

/// `DELETE` on this path dismisses the notice of a restore that did not install.
const DISMISS_PATH: &str = "/backups/failed-restore";

/// Who made an archive. Retention counts each class on its own, so a Chief's
/// archives can never push out the operator's.
#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Creator {
    /// The operator, the dashboard or the CLI. Also what an older sidecar means.
    #[default]
    Operator,
    /// A Chief of Staff through the signed API.
    Chief,
}

/// Marker the dashboard adds to a request that arrived from this machine on the
/// local listener. Without it, key-bearing archives, restore and delete are
/// refused (see `MENTISCHAT_REMOTE_BACKUP_ADMIN`).
#[derive(Clone, Copy)]
pub(crate) struct LocalDashboard;

/// Environment switch that lets a remote dashboard session create or download
/// key-bearing archives, restore and delete. Off by default.
pub(crate) const REMOTE_ADMIN_ENV: &str = "MENTISCHAT_REMOTE_BACKUP_ADMIN";

fn remote_admin_enabled() -> bool {
    std::env::var(REMOTE_ADMIN_ENV).is_ok_and(|v| v == "1")
}

/// Shortest gap between two archives made by the same Chief.
const CHIEF_CREATE_GAP: Duration = Duration::from_secs(60);

pub(crate) struct Manager {
    dir: PathBuf,
    serial: parking_lot::Mutex<()>,
    pub(crate) nonces: parking_lot::Mutex<HashMap<[u8; 16], (u64, String)>>,
    last_create: parking_lot::Mutex<HashMap<String, Instant>>,
    keep: usize,
}

#[derive(Deserialize, Serialize)]
struct Summary {
    #[serde(default)]
    creator: Creator,
    /// True for the copy taken just before a restore.
    #[serde(default)]
    safety: bool,
    name: String,
    time: String,
    size: u64,
    includes_keys: bool,
    encrypted: bool,
    schema: u32,
    version: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Options {
    name: Option<String>,
    include_keys: bool,
    passphrase: Option<String>,
}

enum Error {
    Forbidden,
    /// A dashboard session that is not on this machine.
    LocalOnly,
    Invalid,
    WeakPassphrase,
    Limited,
    Missing,
    Storage,
}
impl Error {
    fn code(&self) -> &'static str {
        match self {
            Self::Forbidden => "backup_forbidden",
            Self::LocalOnly => "local_only",
            Self::Invalid => "backup_invalid",
            Self::WeakPassphrase => "passphrase_too_short",
            Self::Limited => "backup_rate_limited",
            Self::Missing => "backup_not_found",
            Self::Storage => "backup_unavailable",
        }
    }
}
type Result<T> = std::result::Result<T, Error>;
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Storage
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Forbidden | Self::LocalOnly => StatusCode::FORBIDDEN,
            Self::Invalid | Self::WeakPassphrase => StatusCode::BAD_REQUEST,
            Self::Limited => StatusCode::TOO_MANY_REQUESTS,
            Self::Missing => StatusCode::NOT_FOUND,
            Self::Storage => StatusCode::SERVICE_UNAVAILABLE,
        };
        let message = match self {
            Self::LocalOnly => {
                Some("key archives, restore and delete are only available on this machine")
            }
            Self::WeakPassphrase => Some("the backup passphrase needs at least 12 characters"),
            _ => None,
        };
        (status, Json(json!({"error":self.code(),"message":message}))).into_response()
    }
}

impl Manager {
    pub(crate) fn new(dir: &Path) -> Self {
        let manager = Self {
            dir: dir.to_owned(),
            serial: Default::default(),
            nonces: Default::default(),
            last_create: Default::default(),
            keep: std::env::var("MENTISCHAT_BACKUP_KEEP")
                .ok()
                .and_then(|s| s.parse().ok())
                .filter(|n| *n > 0)
                .unwrap_or(7),
        };
        if let Some(failed) = manager.failed_restore() {
            tracing::error!(
                target: "mentischat::backup::audit",
                action = "restore",
                outcome = "restore_failed",
                at = %failed.time,
                cause = %failed.cause,
                "the last restore did not complete"
            );
        }
        manager
    }
    /// The restore that did not install; none for a bus without a data folder.
    fn failed_restore(&self) -> Option<super::FailedRestore> {
        (!self.dir.as_os_str().is_empty())
            .then(|| super::failed_restore(&self.dir))
            .flatten()
    }
    fn folder(&self) -> PathBuf {
        self.dir.join("backups")
    }
    fn path(&self, name: &str) -> Result<PathBuf> {
        if name.len() > 128
            || !name.ends_with(".mentischat")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
        {
            return Err(Error::Invalid);
        }
        Ok(self.folder().join(name))
    }
    fn summary(&self, name: &str) -> Result<Summary> {
        let path = self.path(name)?;
        let file = private::open_secret(&path.with_extension("json"))?.ok_or(Error::Missing)?;
        let item: Summary = serde_json::from_reader(file.take(4096)).map_err(|_| Error::Storage)?;
        if item.name != name || !super::regular(&path).map_err(|_| Error::Storage)? {
            return Err(Error::Missing);
        }
        Ok(item)
    }
    /// Private scratch folder inside the data folder for verify and upload
    /// temporary files, so decrypted keys never reach a shared temp folder.
    fn scratch(&self) -> Result<PathBuf> {
        let dir = self.dir.join("backup-tmp");
        private::ensure_private_dir(&dir).map_err(|_| Error::Storage)?;
        Ok(dir)
    }
    /// Every archive with a readable sidecar, newest first. A corrupt sidecar is
    /// logged and skipped so one bad file cannot hide the rest.
    fn list_all(&self) -> Result<Vec<Summary>> {
        let mut items = Vec::new();
        for entry in fs::read_dir(self.folder())? {
            let name = entry?.file_name();
            let Some(name) = name
                .to_str()
                .filter(|s| s.starts_with("mentischat-") && s.ends_with(".mentischat"))
            else {
                continue;
            };
            match self.summary(name) {
                Ok(item) => items.push(item),
                Err(Error::Missing) => {}
                Err(_) => {
                    tracing::warn!(target: "mentischat::backup", archive = name, "skipping archive with an unreadable sidecar")
                }
            }
        }
        // Newest first by creation time, so old and new style names interleave correctly.
        items.sort_unstable_by(|a, b| (&b.time, &b.name).cmp(&(&a.time, &a.name)));
        Ok(items)
    }
    fn list(&self, operator: bool) -> Result<Vec<Summary>> {
        let mut items = self.list_all()?;
        items.retain(|item| operator || !item.includes_keys);
        Ok(items)
    }
    /// Archives whose sidecar is missing (a crash between the two writes, or a
    /// file copied in by hand) are never offered or restored from here. They
    /// are kept, never deleted: the daemon cannot tell a leftover from a copy
    /// someone meant to keep, so each creation logs them for the operator.
    fn warn_orphans(&self) {
        let Ok(entries) = fs::read_dir(self.folder()) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name
                .to_str()
                .filter(|s| s.starts_with("mentischat-") && s.ends_with(".mentischat"))
            else {
                continue;
            };
            let sidecar = entry.path().with_extension("json");
            if sidecar.symlink_metadata().is_err() {
                tracing::warn!(target: "mentischat::backup", archive = name, "archive without a sidecar is kept but not listed; restore it with `mentischat restore` or remove it by hand");
            }
        }
    }
    /// Keep the newest `keep` data archives per creator class. Key-bearing
    /// archives and the newest pre-restore safety copy are never removed.
    fn prune(&self) {
        self.warn_orphans();
        let Ok(all) = self.list_all() else { return };
        let newest_safety = all.iter().find(|i| i.safety).map(|i| i.name.clone());
        for class in [Creator::Operator, Creator::Chief] {
            let victims = all
                .iter()
                .filter(|i| {
                    i.creator == class
                        && !i.includes_keys
                        && newest_safety.as_deref() != Some(i.name.as_str())
                })
                .skip(self.keep);
            for old in victims {
                if self.delete(&old.name).is_err() {
                    tracing::warn!(target: "mentischat::backup", archive = old.name, "could not prune archive");
                }
            }
        }
    }
    /// A Chief may start one archive per minute; the operator is not limited.
    fn admit_create(&self, who: &str, creator: Creator) -> Result<()> {
        if creator == Creator::Operator {
            return Ok(());
        }
        let mut last = self.last_create.lock();
        let now = Instant::now();
        last.retain(|_, at| now.duration_since(*at) < CHIEF_CREATE_GAP);
        if last.contains_key(who) {
            return Err(Error::Limited);
        }
        last.insert(who.to_owned(), now);
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<()> {
        let path = self.path(name)?;
        fs::remove_file(&path)?;
        fs::remove_file(path.with_extension("json"))?;
        Ok(())
    }
    fn create(&self, pass: Option<&[u8]>, creator: Creator, safety: bool) -> Result<Summary> {
        // Readable and sortable: the UTC second plus six random hex digits.
        let random =
            crate::signed::hex_encode(&crate::invite::random_id().map_err(|_| Error::Storage)?);
        let name = format!(
            "mentischat-{}-{}.mentischat",
            super::timestamp(),
            &random[..6]
        );
        let path = self.path(&name)?;
        let tls = match (
            std::env::var_os("MENTISCHAT_TLS_CERT"),
            std::env::var_os("MENTISCHAT_TLS_KEY"),
        ) {
            (Some(cert), Some(key)) => Some(TlsFiles {
                cert: cert.into(),
                key: key.into(),
            }),
            _ => None,
        };
        let (_, manifest) = write_archive(&self.dir, Some(&path), pass, tls.as_ref())
            .map_err(|_| Error::Storage)?;
        let item = Summary {
            creator,
            safety,
            name,
            time: manifest.created_at,
            size: path.metadata()?.len(),
            includes_keys: manifest.includes_keys,
            encrypted: manifest.encrypted,
            schema: manifest.store_schema_version,
            version: manifest.mentischat_version,
        };
        let bytes = serde_json::to_vec(&item).map_err(|_| Error::Storage)?;
        if let Err(e) = private::write_private_file(&path.with_extension("json"), &bytes) {
            let _ = fs::remove_file(path);
            return Err(e.into());
        }
        self.prune();
        Ok(item)
    }
}

#[derive(Clone)]
struct Context {
    bus: Arc<Bus>,
    dashboard: bool,
}

pub(crate) fn routes<S: Clone + Send + Sync + 'static>(
    bus: Arc<Bus>,
    dashboard: bool,
) -> Router<S> {
    Router::new()
        .route("/backups", get(handle).post(handle))
        .route("/backups/{name}", get(handle).delete(handle))
        .route(
            if dashboard {
                "/backups/restore"
            } else {
                "/restore"
            },
            post(handle),
        )
        .with_state(Context { bus, dashboard })
}

/// One structured audit line per backup operation: who, what, which archive,
/// whether it held keys and how it ended. Never the passphrase.
struct Trail {
    actor: String,
    action: &'static str,
    name: Option<String>,
    includes_keys: Option<bool>,
}

impl Trail {
    fn log(&self, outcome: &str) {
        tracing::info!(
            target: "mentischat::backup::audit",
            actor = %self.actor,
            action = self.action,
            archive = self.name.as_deref().unwrap_or("-"),
            includes_keys = ?self.includes_keys,
            outcome,
            "backup"
        );
    }
    /// An accepted restore is only staged: the daemon installs it after it
    /// has stopped.
    fn finish<T>(&self, result: &Result<T>) {
        let done = if self.action == "restore" {
            "staged"
        } else {
            "ok"
        };
        self.log(result.as_ref().map_or_else(|e| e.code(), |_| done));
    }
}

fn action_for(parts: &axum::http::request::Parts, restore: bool) -> &'static str {
    if restore {
        "restore"
    } else if parts.method == Method::DELETE && parts.uri.path().ends_with(DISMISS_PATH) {
        "dismiss"
    } else if parts.method == Method::DELETE {
        "delete"
    } else if parts.method == Method::POST {
        "create"
    } else if parts.uri.path().ends_with("/backups") {
        "list"
    } else {
        "download"
    }
}

async fn handle(State(ctx): State<Context>, req: Request) -> Result<Response> {
    let (parts, body) = req.into_parts();
    let restore = parts.method == Method::POST && parts.uri.path().ends_with("/restore");
    let upload = restore
        && parts
            .headers
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v == "application/octet-stream");
    let mut data = Zeroizing::new(Vec::new());
    let mut stream = body.into_data_stream();
    if !upload {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| Error::Invalid)?;
            if data.len() + chunk.len() > 16384 {
                return Err(Error::Invalid);
            }
            data.extend_from_slice(&chunk);
        }
    }
    let digest = if upload && !ctx.dashboard {
        parts
            .headers
            .get("x-backup-sha256")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| crate::signed::hex_decode::<32>(v).ok())
            .ok_or(Error::Invalid)?
    } else {
        Sha256::digest(&*data).into()
    };
    let (actor, operator) = if ctx.dashboard {
        ("dashboard".to_owned(), true)
    } else {
        let signer = crate::remote::backup_operator(&ctx.bus, &parts, &digest).ok_or_else(|| {
            tracing::warn!(target: "mentischat::backup::audit", outcome = "backup_forbidden", "backup request without a valid operator or Chief signature");
            Error::Forbidden
        })?;
        (signer.name, signer.operator)
    };
    let mut trail = Trail {
        actor,
        action: action_for(&parts, restore),
        name: parts
            .uri
            .path()
            .rsplit('/')
            .next()
            .filter(|n| n.ends_with(".mentischat"))
            .map(str::to_owned),
        includes_keys: None,
    };
    if !operator && (restore || parts.method == Method::DELETE) {
        trail.log("backup_forbidden");
        return Err(Error::Forbidden);
    }
    // A remote dashboard session may list and make or fetch data-only archives,
    // but nothing that can take keys off the machine or replace the store.
    let local = !ctx.dashboard
        || parts.extensions.get::<LocalDashboard>().is_some()
        || remote_admin_enabled();
    if !local && (restore || parts.method == Method::DELETE) {
        trail.log("local_only");
        return Err(Error::LocalOnly);
    }
    let temp = if upload {
        let scratch = ctx.bus.backups.scratch()?;
        let declared = parts
            .headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        super::ensure_space(&scratch, declared.saturating_mul(4)).map_err(|_| Error::Storage)?;
        let spooled = receive_upload(
            stream,
            &mut data,
            (!ctx.dashboard).then_some(digest),
            &scratch,
        )
        .await;
        if let Err(e) = &spooled {
            trail.log(e.code());
        }
        Some(spooled?)
    } else {
        None
    };
    let mut options: Options = if data.is_empty() {
        Options::default()
    } else {
        match serde_json::from_slice(&data) {
            Ok(o) => o,
            Err(_) => {
                trail.log("backup_invalid");
                return Err(Error::Invalid);
            }
        }
    };
    let pass = options.passphrase.take().map(Zeroizing::new);
    let cfg = parts.extensions.get::<Arc<RuntimeConfig>>().cloned();
    let response = tokio::task::spawn_blocking(move || {
        let result = perform(
            &ctx,
            &parts,
            Request2 {
                cfg,
                temp,
                options,
                pass,
                operator,
                local,
                restore,
            },
            &mut trail,
        );
        if trail.action != "download" || parts.uri.query().is_none_or(|q| q == "offset=0") {
            trail.finish(&result);
        }
        result
    })
    .await
    .map_err(|_| Error::Storage)??;
    Ok(([(header::CACHE_CONTROL, "no-store")], response).into_response())
}

/// What `perform` needs beyond the request head.
struct Request2 {
    cfg: Option<Arc<RuntimeConfig>>,
    temp: Option<NamedTempFile>,
    options: Options,
    pass: Option<Zeroizing<String>>,
    operator: bool,
    local: bool,
    restore: bool,
}

fn perform(
    ctx: &Context,
    parts: &axum::http::request::Parts,
    input: Request2,
    trail: &mut Trail,
) -> Result<Response> {
    let Request2 {
        cfg,
        temp,
        options,
        pass,
        operator,
        local,
        restore,
    } = input;
    let pass = pass.as_ref().map(|p| p.as_bytes());
    let manager = &ctx.bus.backups;
    let _guard = manager.serial.lock();
    if cfg
        .as_ref()
        .is_some_and(|c| !c.persist() || c.restart_requested())
    {
        return Err(Error::Storage);
    }
    if manager.dir.as_os_str().is_empty() {
        return Err(Error::Storage);
    }
    private::ensure_private_dir(&manager.folder())?;
    if restore {
        return perform_restore(ctx, cfg, temp, options, pass, trail);
    }
    if parts.method == Method::POST {
        return perform_create(ctx, options, pass, operator, local, trail);
    }
    if parts.uri.path() == "/backups" {
        let failed = manager.failed_restore().filter(|_| operator);
        return Ok(
            Json(json!({"backups":manager.list(operator)?,"failed_restore":failed}))
                .into_response(),
        );
    }
    if parts.method == Method::DELETE && parts.uri.path() == DISMISS_PATH {
        super::dismiss_failed_restore(&manager.dir)?;
        return Ok(Json(json!({"dismissed":true})).into_response());
    }
    let name = parts.uri.path().rsplit('/').next().ok_or(Error::Invalid)?;
    let item = manager.summary(name)?;
    trail.name = Some(name.to_owned());
    trail.includes_keys = Some(item.includes_keys);
    if !operator && item.includes_keys {
        return Err(Error::Forbidden);
    }
    if item.includes_keys && !local {
        return Err(Error::LocalOnly);
    }
    if parts.method == Method::DELETE {
        manager.delete(name)?;
        return Ok(Json(json!({"deleted":name})).into_response());
    }
    let mut file = private::open_secret(&manager.path(name)?)?.ok_or(Error::Missing)?;
    if file.metadata()?.len() != item.size {
        return Err(Error::Invalid);
    }
    if !operator {
        let mut prefix = [0; 4];
        file.read_exact(&mut prefix)?;
        if prefix != *b"PK\x03\x04" {
            return Err(Error::Forbidden);
        }
        file.rewind()?;
    }
    if let Some(query) = parts.uri.query() {
        let offset = query
            .strip_prefix("offset=")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|n| *n <= item.size)
            .ok_or(Error::Invalid)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut bytes = Vec::new();
        file.take(32768).read_to_end(&mut bytes)?;
        return Ok(Json(
            json!({"hex":crate::signed::hex_encode(&bytes),"offset":offset,"size":item.size}),
        )
        .into_response());
    }
    download(file, item)
}

fn perform_create(
    ctx: &Context,
    options: Options,
    pass: Option<&[u8]>,
    operator: bool,
    local: bool,
    trail: &mut Trail,
) -> Result<Response> {
    let manager = &ctx.bus.backups;
    trail.includes_keys = Some(options.include_keys);
    if options.include_keys && !operator {
        return Err(Error::Forbidden);
    }
    if options.include_keys && !local {
        return Err(Error::LocalOnly);
    }
    if options.include_keys != pass.is_some()
        || pass.is_some_and(<[u8]>::is_empty)
        || options.name.is_some()
    {
        return Err(Error::Invalid);
    }
    if pass.is_some_and(|p| p.len() < MIN_PASSPHRASE) {
        return Err(Error::WeakPassphrase);
    }
    let creator = if operator {
        Creator::Operator
    } else {
        Creator::Chief
    };
    manager.admit_create(&trail.actor, creator)?;
    ctx.bus.flush_journal().map_err(|_| Error::Storage)?;
    let item = manager.create(pass, creator, false)?;
    trail.name = Some(item.name.clone());
    Ok(Json(item).into_response())
}

fn perform_restore(
    ctx: &Context,
    cfg: Option<Arc<RuntimeConfig>>,
    temp: Option<NamedTempFile>,
    options: Options,
    pass: Option<&[u8]>,
    trail: &mut Trail,
) -> Result<Response> {
    let manager = &ctx.bus.backups;
    let path = match (temp.as_ref(), options.name) {
        (Some(file), None) => file.path().to_owned(),
        (None, Some(name)) => {
            manager.summary(&name)?;
            let path = manager.path(&name)?;
            trail.name = Some(name);
            path
        }
        _ => return Err(Error::Invalid),
    };
    let scratch = manager.scratch()?;
    let checked = verify_in(&path, pass, Some(&scratch)).map_err(|_| Error::Invalid)?;
    trail.includes_keys = Some(checked.includes_keys());
    let cfg = cfg.ok_or(Error::Storage)?;
    if !cfg.can_restart() || cfg.needs_restart() {
        return Err(Error::Storage);
    }
    ctx.bus.flush_journal().map_err(|_| Error::Storage)?;
    let saved = manager.create(None, Creator::Operator, true)?;
    let staged = checked.stage(&manager.dir).map_err(|_| Error::Storage)?;
    let mut pending = cfg.restore.lock();
    cfg.request_restart(false).map_err(|_| Error::Storage)?;
    *pending = Some(staged);
    drop(pending);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        cfg.trigger_shutdown();
    });
    Ok(
        Json(json!({"restarting":true,"before":saved,"boot_id":crate::rest::boot_id()}))
            .into_response(),
    )
}

fn download(file: File, item: Summary) -> Result<Response> {
    let chunks = stream::try_unfold(tokio::fs::File::from_std(file), |mut f| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0; 65536];
        let n = f.read(&mut buf).await?;
        buf.truncate(n);
        Ok::<_, std::io::Error>((n > 0).then_some((buf, f)))
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, item.size)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", item.name),
        )
        .body(Body::from_stream(chunks))
        .map_err(|_| Error::Storage)
}

async fn receive_upload(
    mut stream: axum::body::BodyDataStream,
    data: &mut Vec<u8>,
    digest: Option<[u8; 32]>,
    scratch: &Path,
) -> Result<NamedTempFile> {
    // A JSON options line followed by the archive. Hash the complete
    // signed body while spooling, then verify before taking any action.
    let file = NamedTempFile::new_in(scratch)?;
    let mut writer = tokio::fs::File::from_std(file.reopen()?);
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut header = true;
    while let Some(chunk) = stream.next().await {
        use tokio::io::AsyncWriteExt;
        let chunk = chunk.map_err(|_| Error::Invalid)?;
        total += chunk.len() as u64;
        if total > LIMIT + 16384 {
            return Err(Error::Invalid);
        }
        hash.update(&chunk);
        let mut rest = &chunk[..];
        if header {
            let n = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
            if data.len() + n > 16384 {
                return Err(Error::Invalid);
            }
            data.extend_from_slice(&rest[..n]);
            if n == rest.len() {
                continue;
            }
            header = false;
            rest = &rest[n + 1..];
        }
        writer.write_all(rest).await?;
    }
    tokio::io::AsyncWriteExt::flush(&mut writer).await?;
    writer.sync_all().await?;
    if header || digest.is_some_and(|d| hash.finalize()[..] != d) {
        return Err(Error::Invalid);
    }
    Ok(file)
}
