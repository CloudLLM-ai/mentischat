//! Portable, bounded operator backups. Snapshot creation and verification are
//! blocking work. A server should run them off the async runtime's workers.
//! Only fixed daemon filenames ever cross the archive boundary.
use crate::{
    bus::STORE_FILE,
    home::{HOMES_LOG_FILE, HOME_KEY_FILE},
    private,
    remote::TlsFiles,
    signed::{hex_decode, HomeId, Keypair},
};
use argon2::Argon2;
use chacha20poly1305::{aead::AeadInPlace, KeyInit, XChaCha20Poly1305, XNonce};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Cursor, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const MANIFEST: &str = "mentischat.manifest.json";
const DATA: [&str; 3] = [STORE_FILE, "keys.jsonl", HOMES_LOG_FILE];
const PRIVATE: [&str; 5] = [
    HOME_KEY_FILE,
    "operator.key",
    "dashboard.pin",
    "server-cert.pem",
    "server-key.pem",
];
const MAGIC: &[u8] = b"MCBACK01";
const LIMIT: u64 = 256 * 1024 * 1024;
const META_LIMIT: u64 = 64 * 1024;
// Keep in step with the store's private SCHEMA_VERSION in bus/db.rs.
const SCHEMA: u32 = 4;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format_version: u32,
    mentischat_version: String,
    store_schema_version: u32,
    home_id: String,
    created_at: String,
    includes_keys: bool,
    encrypted: bool,
    files: Vec<Entry>,
}

/// Hold this handle for the daemon's lifetime. A stale file carries no lock.
///
/// # Errors
/// Fails if the data folder or lock is unsafe or restore is in progress.
pub fn daemon_lock(dir: &Path) -> Result<File> {
    let lock = lock_file(dir)?;
    lock.try_lock_shared().map_err(|_| "restore in progress")?;
    Ok(lock)
}

fn lock_file(dir: &Path) -> Result<File> {
    private::ensure_private_dir(dir)?;
    let path = dir.join("daemon.lock");
    match File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(file) => Ok(file),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            private::open_secret(&path)?.ok_or_else(|| "lock file disappeared".into())
        }
        Err(e) => Err(e.into()),
    }
}

fn regular(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => Err("expected a regular file, not a link or directory".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn bounded(reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("backup size limit exceeded".into());
    }
    Ok(bytes)
}

fn schema(bytes: &[u8]) -> Result<u32> {
    if !bytes.starts_with(b"SQLite format 3\0") || bytes.len() < 100 {
        return Err("invalid SQLite snapshot".into());
    }
    let version = u32::from_be_bytes(bytes[60..64].try_into()?);
    if version > SCHEMA {
        return Err("newer store schema, upgrade MentisChat first".into());
    }
    Ok(version)
}

fn checksum(bytes: &[u8]) -> String {
    crate::signed::hex_encode(&Sha256::digest(bytes))
}

fn cipher(pass: &[u8], salt: &[u8]) -> Result<XChaCha20Poly1305> {
    if pass.is_empty() {
        return Err("empty backup passphrase".into());
    }
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::default()
        .hash_password_into(pass, salt, key.as_mut())
        .map_err(|_| "passphrase derivation failed")?;
    Ok(XChaCha20Poly1305::new((&*key).into()))
}

fn timestamp() -> String {
    jiff::Timestamp::now()
        .strftime("%Y-%m-%d-%H-%M-%S")
        .to_string()
}

/// Default UTC archive name. Creation refuses collisions within one second.
pub fn filename() -> String {
    format!("mentischat-{}.mentischat", timestamp())
}

/// Create a new archive, defaulting to a private `backups` folder under
/// `dir` when `output` is absent. Supply a nonempty passphrase only when
/// explicitly including private keys. Configured TLS files are stored under
/// fixed names so a restore can never write to an external path.
///
/// # Errors
/// Returns an error for unsafe files, missing identity or store, a snapshot
/// over the size limit, encryption failure or an existing destination.
pub fn create(
    dir: &Path,
    output: Option<&Path>,
    pass: Option<&[u8]>,
    tls: Option<&TlsFiles>,
) -> Result<PathBuf> {
    if let (Some(_), Some(pair)) = (pass, tls) {
        let client = dir.canonicalize()?.join("client");
        for path in [&pair.key, &pair.cert] {
            if path.canonicalize()?.starts_with(&client) {
                return Err("refusing TLS input from the client folder".into());
            }
        }
    }
    let _lock = daemon_lock(dir)?;
    let out = match output {
        Some(p) => p.to_owned(),
        None => {
            let folder = dir.join("backups");
            private::ensure_private_dir(&folder)?;
            folder.join(filename())
        }
    };
    let db = dir.join(STORE_FILE);
    if !regular(&db)? {
        return Err("missing mentischat.db".into());
    }
    let snapshot = NamedTempFile::new_in(dir)?;
    let source = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.execute(
        "VACUUM INTO ?1",
        [snapshot.path().to_str().ok_or("invalid snapshot path")?],
    )?;
    drop(source);
    let mut files = Vec::new();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut home_id = None;
    let mut version = 0;
    let mut remaining = LIMIT - META_LIMIT;
    for name in DATA.into_iter().chain(PRIVATE) {
        if PRIVATE.contains(&name) && pass.is_none() && name != HOME_KEY_FILE {
            continue;
        }
        let path = match (name, tls) {
            ("server-cert.pem", Some(t)) => t.cert.clone(),
            ("server-key.pem", Some(t)) => t.key.clone(),
            (STORE_FILE, _) => snapshot.path().to_owned(),
            _ => dir.join(name),
        };
        if !regular(&path)? {
            if name == HOME_KEY_FILE || (tls.is_some() && name.ends_with(".pem")) {
                return Err("missing identity or configured TLS file".into());
            }
            continue;
        }
        let file = if name == HOME_KEY_FILE {
            private::open_secret(&path)?.ok_or("missing home key")?
        } else {
            File::open(path)?
        };
        let bytes = Zeroizing::new(bounded(file, remaining)?);
        if name == HOME_KEY_FILE {
            let seed = hex_decode::<32>(std::str::from_utf8(&bytes)?.trim())
                .map_err(|_| "invalid home key")?;
            home_id = Some(HomeId::from(Keypair::from_seed(seed).public()).to_string());
            if pass.is_none() {
                continue;
            }
        }
        if name == STORE_FILE {
            version = schema(&bytes)?
        }
        remaining -= bytes.len() as u64;
        files.push(Entry {
            path: name.into(),
            size: bytes.len() as u64,
            sha256: checksum(&bytes),
        });
        zip.start_file(name, options)?;
        zip.write_all(&bytes)?;
    }
    let manifest = Manifest {
        format_version: 1,
        mentischat_version: env!("CARGO_PKG_VERSION").into(),
        store_schema_version: version,
        home_id: home_id.ok_or("missing identity")?,
        created_at: jiff::Timestamp::now().to_string(),
        includes_keys: pass.is_some(),
        encrypted: pass.is_some(),
        files,
    };
    zip.start_file(MANIFEST, options)?;
    serde_json::to_writer_pretty(&mut zip, &manifest)?;
    let mut bytes = Zeroizing::new(zip.finish()?.into_inner());
    let mut tmp = NamedTempFile::new_in(out.parent().unwrap_or(Path::new(".")))?;
    if let Some(pass) = pass {
        let mut random = [0u8; 40];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let (salt, nonce) = random.split_at(16);
        cipher(pass, salt)?
            .encrypt_in_place(XNonce::from_slice(nonce), MAGIC, &mut *bytes)
            .map_err(|_| "encryption failed")?;
        tmp.write_all(MAGIC)?;
        tmp.write_all(&random)?;
    }
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(&out)?;
    Ok(out)
}

/// A checked archive. Restore consumes these verified bytes, so replacing
/// the source file during the confirmation prompt cannot change the result.
pub struct Verified {
    manifest: Manifest,
    files: BTreeMap<String, Zeroizing<Vec<u8>>>,
}

/// Read and verify an archive in memory without touching the restore folder.
/// Only the version-one stored ZIP entries and canonical names are accepted.
///
/// # Errors
/// Rejects bad authentication, unsupported versions, malformed paths,
/// duplicate or unlisted entries, oversized input and checksum mismatches.
pub fn verify(path: &Path, pass: Option<&[u8]>) -> Result<Verified> {
    if !regular(path)? {
        return Err("archive not found".into());
    }
    let mut bytes = Zeroizing::new(bounded(File::open(path)?, LIMIT)?);
    let encrypted = bytes.starts_with(MAGIC);
    if encrypted {
        if bytes.len() < 48 {
            return Err("truncated encrypted archive".into());
        }
        let cipher = cipher(
            pass.ok_or("a backup passphrase is required")?,
            &bytes[8..24],
        )?;
        let nonce = XNonce::clone_from_slice(&bytes[24..48]);
        bytes.drain(..48);
        cipher
            .decrypt_in_place(&nonce, MAGIC, &mut *bytes)
            .map_err(|_| "incorrect passphrase or damaged archive")?;
    }
    // The writer emits a single-disk ZIP without a comment or ZIP64.
    // Bound directory allocation before asking the ZIP reader to index it.
    let end = bytes.last_chunk::<22>().ok_or("truncated ZIP")?;
    if &end[..4] != b"PK\x05\x06"
        || end[20..] != [0, 0]
        || u16::from_le_bytes([end[10], end[11]]) as usize > DATA.len() + PRIVATE.len() + 1
        || u32::from_le_bytes(end[12..16].try_into()?) as u64 > META_LIMIT
    {
        return Err("invalid or oversized ZIP directory".into());
    }
    let mut zip = ZipArchive::new(Cursor::new(bytes.as_slice()))?;
    if zip.len() > DATA.len() + PRIVATE.len() + 1 {
        return Err("too many files".into());
    }
    zip.validate_header_consistency()?;
    let mut files = BTreeMap::new();
    let mut remaining = LIMIT;
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        let name = std::str::from_utf8(entry.name_raw())?.to_owned();
        if !(name == MANIFEST
            || DATA.contains(&name.as_str())
            || (encrypted && PRIVATE.contains(&name.as_str())))
            || !entry.is_file()
            || entry.is_symlink()
            || files.contains_key(&name)
            || entry.compression() != zip::CompressionMethod::Stored
        {
            return Err("invalid backup entry".into());
        }
        let size = entry.size();
        if size > remaining || (name == MANIFEST && size > META_LIMIT) {
            return Err("backup size limit exceeded".into());
        }
        remaining -= size;
        let content = Zeroizing::new(bounded(entry, size)?);
        if content.len() as u64 != size {
            return Err("entry size mismatch".into());
        }
        files.insert(name, content);
    }
    let manifest: Manifest =
        serde_json::from_slice(&files.remove(MANIFEST).ok_or("missing manifest")?)
            .map_err(|_| "invalid backup manifest")?;
    if manifest.store_schema_version > SCHEMA {
        return Err("newer store schema, upgrade MentisChat first".into());
    }
    if manifest.format_version != 1
        || manifest.encrypted != encrypted
        || manifest.includes_keys != encrypted
        || encrypted != files.contains_key(HOME_KEY_FILE)
        || manifest.files.len() != files.len()
    {
        return Err("inconsistent backup manifest".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for entry in &manifest.files {
        let content = files.get(&entry.path).ok_or("missing backup entry")?;
        if !seen.insert(&entry.path)
            || entry.size != content.len() as u64
            || entry.sha256 != checksum(content)
        {
            return Err("backup checksum or file list mismatch".into());
        }
    }
    if schema(files.get(STORE_FILE).ok_or("missing database")?)? != manifest.store_schema_version {
        return Err("store schema mismatch".into());
    }
    Ok(Verified { manifest, files })
}

fn check_stopped(dir: &Path) -> Result<()> {
    let path = dir.join(STORE_FILE);
    let exists = regular(&path)?;
    let sides = [
        "mentischat.db-wal",
        "mentischat.db-shm",
        "mentischat.db-journal",
    ];
    for name in sides {
        regular(&dir.join(name))?;
    }
    if exists {
        // WAL readers can coexist with BEGIN EXCLUSIVE alone. Exclusive
        // locking mode also requires ownership of the shared-memory file.
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.busy_timeout(std::time::Duration::ZERO)?;
        db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; ROLLBACK;")
            .map_err(|_| "cannot lock database, a daemon may be running")?;
    }
    for name in sides {
        if regular(&dir.join(name))? {
            return Err(
                "unresolved SQLite sidecar, stop the daemon and checkpoint before restoring".into(),
            );
        }
    }
    Ok(())
}

impl Verified {
    /// Whether the archive contains private identity files.
    pub fn includes_keys(&self) -> bool {
        self.manifest.includes_keys
    }

    /// Render the checked manifest including paths, sizes and SHA-256 digests.
    ///
    /// # Errors
    /// Returns the JSON serialization error if encoding fails.
    pub fn inspect(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&self.manifest)?)
    }

    /// Install checked files in a stopped data folder. Existing files are
    /// skipped by default. With overwrite, save all originals alongside
    /// their replacements before installing any file. Returns files written.
    ///
    /// # Errors
    /// Refuses a busy store, unsafe paths and failed pre-restore copies.
    /// Installation uses atomic per-file renames, not a multi-file transaction.
    pub fn restore(self, dir: &Path, overwrite: bool) -> Result<usize> {
        let lock = lock_file(dir)?;
        lock.try_lock()
            .map_err(|_| format!("a daemon is running on {}", dir.display()))?;
        check_stopped(dir)?;
        let stamp = timestamp();
        let mut staged = Vec::new();
        for (name, content) in self.files {
            let path = dir.join(&name);
            let exists = regular(&path)?;
            if exists && !overwrite {
                continue;
            }
            let mut tmp = NamedTempFile::new_in(dir)?;
            tmp.write_all(&content)?;
            tmp.as_file().sync_all()?;
            if exists {
                let mut copy = NamedTempFile::new_in(dir)?;
                io::copy(&mut File::open(&path)?, &mut copy)?;
                copy.as_file().sync_all()?;
                copy.persist_noclobber(dir.join(format!("{name}.pre-restore-{stamp}")))?;
            }
            staged.push((tmp, path, exists));
        }
        let count = staged.len();
        for (tmp, path, exists) in staged {
            if exists {
                tmp.persist(path)?;
            } else {
                tmp.persist_noclobber(path)?;
            }
        }
        File::open(dir)?.sync_all()?;
        Ok(count)
    }
}
