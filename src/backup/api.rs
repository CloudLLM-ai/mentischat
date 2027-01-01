//! Shared backup operations. Dashboard routes are mounted inside the PIN
//! session middleware. All other requests carry the standard HTTP signature.
use super::{private, verify, write_archive, TlsFiles, LIMIT};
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
};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

pub(crate) struct Manager {
    dir: PathBuf,
    serial: parking_lot::Mutex<()>,
    pub(crate) nonces: parking_lot::Mutex<HashMap<[u8; 16], u64>>,
    keep: usize,
}

#[derive(Deserialize, Serialize)]
struct Summary {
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
    Invalid,
    Missing,
    Storage,
}
type Result<T> = std::result::Result<T, Error>;
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Storage
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (status, code) = match self {
            Self::Forbidden => (StatusCode::FORBIDDEN, "backup_forbidden"),
            Self::Invalid => (StatusCode::BAD_REQUEST, "backup_invalid"),
            Self::Missing => (StatusCode::NOT_FOUND, "backup_not_found"),
            Self::Storage => (StatusCode::SERVICE_UNAVAILABLE, "backup_unavailable"),
        };
        (status, Json(json!({"error":code}))).into_response()
    }
}

impl Manager {
    pub(crate) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            serial: Default::default(),
            nonces: Default::default(),
            keep: std::env::var("MENTISCHAT_BACKUP_KEEP")
                .ok()
                .and_then(|s| s.parse().ok())
                .filter(|n| *n > 0)
                .unwrap_or(7),
        }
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
    fn list(&self, operator: bool) -> Result<Vec<Summary>> {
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
                Ok(item) if operator || !item.includes_keys => items.push(item),
                Ok(_) | Err(Error::Missing) => {}
                Err(e) => return Err(e),
            }
        }
        items.sort_unstable_by(|a, b| b.name.cmp(&a.name));
        Ok(items)
    }
    fn delete(&self, name: &str) -> Result<()> {
        let path = self.path(name)?;
        fs::remove_file(&path)?;
        fs::remove_file(path.with_extension("json"))?;
        Ok(())
    }
    fn create(&self, pass: Option<&[u8]>, operator: bool) -> Result<Summary> {
        let name = format!(
            "mentischat-{}-{}.mentischat",
            jiff::Timestamp::now().as_nanosecond(),
            crate::signed::hex_encode(&crate::invite::random_id()?)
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
        // No Chief can evict an operator's recovery keys by filling the data queue.
        for old in self.list(operator)?.into_iter().skip(self.keep) {
            self.delete(&old.name)?;
        }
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
    let operator = if ctx.dashboard {
        true
    } else {
        crate::remote::backup_operator(&ctx.bus, &parts, &digest).ok_or(Error::Forbidden)?
    };
    if !operator && (restore || parts.method == Method::DELETE) {
        return Err(Error::Forbidden);
    }
    let temp = if upload {
        Some(receive_upload(stream, &mut data, (!ctx.dashboard).then_some(digest)).await?)
    } else {
        None
    };
    let mut options: Options = if data.is_empty() {
        Options::default()
    } else {
        serde_json::from_slice(&data).map_err(|_| Error::Invalid)?
    };
    let pass = options.passphrase.take().map(Zeroizing::new);
    let cfg = parts.extensions.get::<Arc<RuntimeConfig>>().cloned();
    let response = tokio::task::spawn_blocking(move || {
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
            let path = match (temp.as_ref(), options.name) {
                (Some(file), None) => file.path().to_owned(),
                (None, Some(name)) => {
                    manager.summary(&name)?;
                    manager.path(&name)?
                }
                _ => return Err(Error::Invalid),
            };
            let checked = verify(&path, pass).map_err(|_| Error::Invalid)?;
            let cfg = cfg.ok_or(Error::Storage)?;
            if !cfg.can_restart() || cfg.needs_restart() {
                return Err(Error::Storage);
            }
            ctx.bus.flush_journal().map_err(|_| Error::Storage)?;
            let saved = manager.create(None, true)?;
            let staged = checked.stage(&manager.dir).map_err(|_| Error::Storage)?;
            let mut pending = cfg.restore.lock();
            cfg.request_restart(false).map_err(|_| Error::Storage)?;
            *pending = Some(staged);
            drop(pending);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                cfg.trigger_shutdown();
            });
            return Ok(Json(json!({"restarting":true,"before":saved})).into_response());
        }
        if parts.method == Method::POST {
            if options.include_keys && !operator {
                return Err(Error::Forbidden);
            }
            if options.include_keys != pass.is_some()
                || pass.is_some_and(<[u8]>::is_empty)
                || options.name.is_some()
            {
                return Err(Error::Invalid);
            }
            ctx.bus.flush_journal().map_err(|_| Error::Storage)?;
            return Ok(Json(manager.create(pass, operator)?).into_response());
        }
        if parts.uri.path() == "/backups" {
            return Ok(Json(json!({"backups":manager.list(operator)?})).into_response());
        }
        let name = parts.uri.path().rsplit('/').next().ok_or(Error::Invalid)?;
        let item = manager.summary(name)?;
        if !operator && item.includes_keys {
            return Err(Error::Forbidden);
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
    })
    .await
    .map_err(|_| Error::Storage)??;
    Ok(([(header::CACHE_CONTROL, "no-store")], response).into_response())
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
) -> Result<NamedTempFile> {
    // A JSON options line followed by the archive. Hash the complete
    // signed body while spooling, then verify before taking any action.
    let file = NamedTempFile::new()?;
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
