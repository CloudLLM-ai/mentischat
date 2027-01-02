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
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const MANIFEST: &str = "mentischat.manifest.json";
const KEYS_FILE: &str = "keys.jsonl";
const DATA: [&str; 3] = [STORE_FILE, KEYS_FILE, HOMES_LOG_FILE];
const PRIVATE: [&str; 5] = [
    HOME_KEY_FILE,
    "operator.key",
    "dashboard.pin",
    "server-cert.pem",
    "server-key.pem",
];
const MAGIC: &[u8] = b"MCBACK01";
const STREAM_V2: &[u8] = b"MCBACK02";
const STREAM_V3: &[u8] = b"MCBACK03";
/// Shortest passphrase accepted when creating an encrypted archive. Reading an
/// older archive never applies it, so an existing short passphrase still opens.
pub const MIN_PASSPHRASE: usize = 12;

/// Argon2id cost stored in the header of every new (`MCBACK03`) archive so the
/// cost can be raised later without breaking old archives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Kdf {
    memory_kib: u32,
    passes: u32,
    lanes: u32,
}

impl Kdf {
    /// The cost new archives are written with: 64 MiB, three passes.
    const CURRENT: Self = Self {
        memory_kib: 64 * 1024,
        passes: 3,
        lanes: 1,
    };
    /// What `MCBACK01` and `MCBACK02` archives were written with (the Argon2 defaults).
    const LEGACY: Self = Self {
        memory_kib: 19 * 1024,
        passes: 2,
        lanes: 1,
    };
    /// Ceiling accepted from a header, so a hostile archive cannot demand
    /// gigabytes of memory before authentication.
    const MAX_MEMORY_KIB: u32 = 256 * 1024;

    fn to_bytes(self) -> [u8; 12] {
        let mut out = [0; 12];
        out[..4].copy_from_slice(&self.memory_kib.to_le_bytes());
        out[4..8].copy_from_slice(&self.passes.to_le_bytes());
        out[8..].copy_from_slice(&self.lanes.to_le_bytes());
        out
    }

    fn from_bytes(bytes: &[u8; 12]) -> Result<Self> {
        let word =
            |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        let kdf = Self {
            memory_kib: word(0),
            passes: word(4),
            lanes: word(8),
        };
        if kdf.memory_kib < 8 * kdf.lanes.max(1)
            || kdf.memory_kib > Self::MAX_MEMORY_KIB
            || !(1..=10).contains(&kdf.passes)
            || !(1..=4).contains(&kdf.lanes)
        {
            return Err("unsupported key derivation cost".into());
        }
        Ok(kdf)
    }
}
const CHUNK: usize = 1024 * 1024;
const LIMIT: u64 = 2 * 1024 * 1024 * 1024;
const LEGACY_LIMIT: u64 = 256 * 1024 * 1024;

pub(crate) mod api;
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

fn copy_entry(mut source: impl Read, mut out: impl Write, limit: u64, name: &str) -> Result<Entry> {
    let mut buf = Zeroizing::new(vec![0; 65536]);
    let mut hash = Sha256::new();
    let mut size = 0;
    loop {
        let n = source.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > limit {
            return Err("backup size limit exceeded".into());
        }
        hash.update(&buf[..n]);
        out.write_all(&buf[..n])?;
    }
    Ok(Entry {
        path: name.into(),
        size,
        sha256: crate::signed::hex_encode(&hash.finalize()),
    })
}

// Fixed-size authenticated records. The final flag in the associated data
// binds EOF, and the record index in the nonce binds order. The salt and
// nonce prefix are freshly sampled for each archive. `MCBACK03` also carries
// the Argon2 cost after the nonce prefix; `MCBACK02` used the legacy cost.
fn records(mut input: File, mut output: File, pass: &[u8], stream: Option<&[u8]>) -> Result<File> {
    let encrypt = stream.is_none();
    let magic = stream.unwrap_or(STREAM_V3);
    let mut header = [0; 32];
    let kdf = if encrypt {
        if pass.len() < MIN_PASSPHRASE {
            return Err("backup passphrase must be at least 12 characters".into());
        }
        File::open("/dev/urandom")?.read_exact(&mut header)?;
        output.write_all(magic)?;
        output.write_all(&header)?;
        output.write_all(&Kdf::CURRENT.to_bytes())?;
        Kdf::CURRENT
    } else {
        input.read_exact(&mut header)?;
        if magic == STREAM_V3 {
            let mut params = [0; 12];
            input.read_exact(&mut params)?;
            Kdf::from_bytes(&params)?
        } else {
            Kdf::LEGACY
        }
    };
    let key = cipher(pass, &header[..16], kdf)?;
    let last_aad = [magic, b"-final"].concat();
    let mut nonce = [0; 24];
    nonce[..16].copy_from_slice(&header[16..]);
    let mut left = input
        .metadata()?
        .len()
        .checked_sub(input.stream_position()?)
        .ok_or("truncated archive")?;
    let mut index = 0u64;
    let mut buf = Zeroizing::new(Vec::with_capacity(CHUNK + 16));
    while left > 0 {
        let n = left.min(if encrypt { CHUNK } else { CHUNK + 16 } as u64);
        left -= n;
        buf.resize(n as usize, 0);
        input.read_exact(&mut buf)?;
        nonce[16..].copy_from_slice(&index.to_le_bytes());
        let aad = if left == 0 { &last_aad[..] } else { magic };
        let nonce = XNonce::from_slice(&nonce);
        if encrypt {
            key.encrypt_in_place(nonce, aad, &mut *buf)
        } else {
            key.decrypt_in_place(nonce, aad, &mut *buf)
        }
        .map_err(|_| "backup authentication failed")?;
        output.write_all(&buf)?;
        index += 1;
    }
    output.rewind()?;
    Ok(output)
}

fn cipher(pass: &[u8], salt: &[u8], kdf: Kdf) -> Result<XChaCha20Poly1305> {
    if pass.is_empty() {
        return Err("empty backup passphrase".into());
    }
    let params = argon2::Params::new(kdf.memory_kib, kdf.passes, kdf.lanes, Some(32))
        .map_err(|_| "unsupported key derivation cost")?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params)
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
    Ok(write_archive(dir, output, pass, tls)?.0)
}

fn write_archive(
    dir: &Path,
    output: Option<&Path>,
    pass: Option<&[u8]>,
    tls: Option<&TlsFiles>,
) -> Result<(PathBuf, Manifest)> {
    if let (Some(_), Some(pair)) = (pass, tls) {
        let client = dir.canonicalize()?.join("client");
        for path in [&pair.key, &pair.cert] {
            if path.canonicalize()?.starts_with(&client) {
                return Err("refusing TLS input from the client folder".into());
            }
        }
    }
    if pass.is_some_and(|p| p.len() < MIN_PASSPHRASE) {
        return Err("backup passphrase must be at least 12 characters".into());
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
    // A busy writer must delay the snapshot, not fail it.
    source.busy_timeout(std::time::Duration::from_secs(5))?;
    source.execute(
        "VACUUM INTO ?1",
        [snapshot.path().to_str().ok_or("invalid snapshot path")?],
    )?;
    drop(source);
    let mut files = Vec::new();
    let tmp = NamedTempFile::new_in(out.parent().unwrap_or(Path::new(".")))?;
    let mut zip = ZipWriter::new(if pass.is_some() {
        tempfile::tempfile_in(dir)?
    } else {
        tmp.reopen()?
    });
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut home_id = None;
    let mut version = 0;
    // Reserve space for the directory, manifest and encrypted record tags.
    let mut remaining = LIMIT - META_LIMIT * 2;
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
        let mut file = if name == HOME_KEY_FILE {
            private::open_secret(&path)?.ok_or("missing home key")?
        } else {
            File::open(path)?
        };
        if name == HOME_KEY_FILE {
            let bytes = Zeroizing::new(bounded(&mut file, 1024)?);
            file.rewind()?;
            let seed = hex_decode::<32>(std::str::from_utf8(&bytes)?.trim())
                .map_err(|_| "invalid home key")?;
            home_id = Some(HomeId::from(Keypair::from_seed(seed).public()).to_string());
            if pass.is_none() {
                continue;
            }
        }
        if name == STORE_FILE {
            version = read_schema(&mut file)?;
        }
        zip.start_file(name, options)?;
        let entry = copy_entry(file, &mut zip, remaining, name)?;
        remaining -= entry.size;
        files.push(entry);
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
    let mut file = zip.finish()?;
    if let Some(pass) = pass {
        file.rewind()?;
        records(file, tmp.reopen()?, pass, None)?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(&out)?;
    Ok((out, manifest))
}

fn read_schema(file: &mut File) -> Result<u32> {
    let mut header = [0; 100];
    file.rewind()?;
    file.read_exact(&mut header)?;
    file.rewind()?;
    schema(&header)
}

/// A checked archive. Restore consumes these verified bytes, so replacing
/// the source file during the confirmation prompt cannot change the result.
pub struct Verified {
    manifest: Manifest,
    files: BTreeMap<String, File>,
}

/// Stream and verify an archive using private temporary files without touching the restore folder.
/// Only the version-one stored ZIP entries and canonical names are accepted.
///
/// # Errors
/// Rejects bad authentication, unsupported versions, malformed paths,
/// duplicate or unlisted entries, oversized input and checksum mismatches.
pub fn verify(path: &Path, pass: Option<&[u8]>) -> Result<Verified> {
    verify_in(path, pass, None)
}

/// Bytes of free space on the volume holding `dir`, or `None` when the system
/// cannot say. Uses POSIX `df` because the standard library has no such call.
pub(crate) fn free_space(dir: &Path) -> Option<u64> {
    let out = std::process::Command::new("df")
        .args(["-Pk"])
        .arg(dir)
        .output()
        .ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let kib: u64 = text
        .lines()
        .nth(1)?
        .split_whitespace()
        .nth(3)?
        .parse()
        .ok()?;
    kib.checked_mul(1024)
}

/// Refuse early when `dir` cannot hold `needed` bytes. An unknown answer passes.
pub(crate) fn ensure_space(dir: &Path, needed: u64) -> Result<()> {
    match free_space(dir) {
        Some(free) if free < needed => Err("not enough free disk space for this backup".into()),
        _ => Ok(()),
    }
}

fn scratch_file(scratch: Option<&Path>) -> Result<File> {
    Ok(match scratch {
        Some(dir) => tempfile::tempfile_in(dir)?,
        None => tempfile::tempfile()?,
    })
}

/// [`verify`] with every temporary file (decrypted archive, extracted
/// entries) created in `scratch`, a private folder on the data volume, so
/// decrypted keys never land in a shared or memory-backed temp folder. Checks
/// free space first: the decrypted copy and the extracted files need about
/// twice the archive size.
pub(crate) fn verify_in(
    path: &Path,
    pass: Option<&[u8]>,
    scratch: Option<&Path>,
) -> Result<Verified> {
    if let Some(dir) = scratch {
        let len = path.metadata()?.len();
        ensure_space(dir, len.saturating_mul(2).saturating_add(META_LIMIT))?;
    }
    if !regular(path)? {
        return Err("archive not found".into());
    }
    let mut file = File::open(path)?;
    if file.metadata()?.len() > LIMIT {
        return Err("backup size limit exceeded".into());
    }
    let mut magic = [0; 8];
    file.read_exact(&mut magic)?;
    let encrypted = magic == STREAM_V2 || magic == STREAM_V3 || magic == MAGIC;
    if magic == STREAM_V2 || magic == STREAM_V3 {
        file = records(
            file,
            scratch_file(scratch)?,
            pass.ok_or("passphrase required")?,
            Some(&magic),
        )?;
    } else if magic == MAGIC {
        file.rewind()?;
        let mut bytes = Zeroizing::new(bounded(file, LEGACY_LIMIT)?);
        if bytes.len() < 48 {
            return Err("truncated encrypted archive".into());
        }
        let cipher = cipher(
            pass.ok_or("a backup passphrase is required")?,
            &bytes[8..24],
            Kdf::LEGACY,
        )?;
        let nonce = XNonce::clone_from_slice(&bytes[24..48]);
        bytes.drain(..48);
        cipher
            .decrypt_in_place(&nonce, MAGIC, &mut *bytes)
            .map_err(|_| "incorrect passphrase or damaged archive")?;
        file = scratch_file(scratch)?;
        file.write_all(&bytes)?;
    }
    // The writer emits a single-disk ZIP without a comment or ZIP64.
    // Bound directory allocation before asking the ZIP reader to index it.
    let mut end = [0; 22];
    file.seek(SeekFrom::End(-22))?;
    file.read_exact(&mut end)?;
    file.rewind()?;
    if &end[..4] != b"PK\x05\x06"
        || end[20..] != [0, 0]
        || u16::from_le_bytes([end[10], end[11]]) as usize > DATA.len() + PRIVATE.len() + 1
        || u32::from_le_bytes(end[12..16].try_into()?) as u64 > META_LIMIT
    {
        return Err("invalid or oversized ZIP directory".into());
    }
    let mut zip = ZipArchive::new(file)?;
    if zip.len() > DATA.len() + PRIVATE.len() + 1 {
        return Err("too many files".into());
    }
    zip.validate_header_consistency()?;
    let mut files = BTreeMap::new();
    let mut checks = BTreeMap::new();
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
        let mut content = scratch_file(scratch)?;
        let check = copy_entry(entry, &mut content, size, &name)?;
        content.rewind()?;
        checks.insert(name.clone(), check);
        if content.metadata()?.len() != size {
            return Err("entry size mismatch".into());
        }
        files.insert(name, content);
    }
    let manifest: Manifest =
        serde_json::from_reader(files.remove(MANIFEST).ok_or("missing manifest")?)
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
        let content = checks.get(&entry.path).ok_or("missing backup entry")?;
        if !seen.insert(&entry.path) || entry.size != content.size || entry.sha256 != content.sha256
        {
            return Err("backup checksum or file list mismatch".into());
        }
    }
    if let Some(registry) = files.get_mut(KEYS_FILE) {
        let bound = crate::bus::registry_roles_are_bound(&mut *registry)
            .map_err(|_| "invalid key registry")?;
        registry.rewind()?;
        if !bound {
            return Err("key registry appoints a role for a key it never binds".into());
        }
    }
    if read_schema(files.get_mut(STORE_FILE).ok_or("missing database")?)?
        != manifest.store_schema_version
    {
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
    /// A failed install rolls the replacements back in reverse order.
    pub fn restore(self, dir: &Path, overwrite: bool) -> Result<usize> {
        self.stage(dir)?.install(overwrite)
    }

    // Prepare on the destination filesystem while the daemon can still
    // answer a failure. None of these temporary names are live store paths.
    pub(crate) fn stage(self, dir: &Path) -> Result<StagedRestore> {
        private::ensure_private_dir(dir)?;
        let mut files = Vec::new();
        for (name, mut content) in self.files {
            let path = dir.join(name);
            regular(&path)?;
            let mut tmp = NamedTempFile::new_in(dir)?;
            io::copy(&mut content, &mut tmp)?;
            tmp.as_file().sync_all()?;
            files.push((tmp, path));
        }
        Ok(StagedRestore {
            dir: dir.to_owned(),
            files,
        })
    }
}

/// Why a restore did not install, kept in the data folder until it is
/// dismissed or a later restore installs.
const FAILED_RESTORE_FILE: &str = "restore-failed.json";
/// The most of the record that is read: a cause may name long paths.
const RECORD_LIMIT: u64 = 64 * 1024;

/// The restore that a daemon restart could not install.
#[derive(Deserialize, Serialize)]
pub(crate) struct FailedRestore {
    pub(crate) time: String,
    pub(crate) cause: String,
}

/// The failed restore recorded in `dir` and not yet dismissed. A record that
/// cannot be read still means that a restore failed, so it is reported as one,
/// at the time the record was last written.
pub(crate) fn failed_restore(dir: &Path) -> Option<FailedRestore> {
    let path = dir.join(FAILED_RESTORE_FILE);
    let read = || -> Result<Option<FailedRestore>> {
        let Some(file) = private::open_secret(&path)? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_reader(file.take(RECORD_LIMIT))?))
    };
    read().unwrap_or_else(|error| {
        let written = path
            .symlink_metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| jiff::Timestamp::try_from(at).ok())
            .unwrap_or_else(jiff::Timestamp::now);
        Some(FailedRestore {
            time: written.to_string(),
            cause: format!("{FAILED_RESTORE_FILE} could not be read: {error}"),
        })
    })
}

/// Forget the recorded failed restore. Succeeds when there is none.
pub(crate) fn dismiss_failed_restore(dir: &Path) -> io::Result<()> {
    match std::fs::remove_file(dir.join(FAILED_RESTORE_FILE)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Checked replacements staged on the data volume. Dropping this value
/// without installing leaves the active store untouched.
pub struct StagedRestore {
    dir: PathBuf,
    files: Vec<(NamedTempFile, PathBuf)>,
}

impl StagedRestore {
    /// Install after shutdown. With overwrite, retain a recovery copy of
    /// each existing destination. Otherwise skip existing destinations.
    ///
    /// # Errors
    /// Fails on a busy database, unsafe path or failed disk operation.
    /// A failed replacement triggers rollback of earlier replacements.
    pub fn install(self, overwrite: bool) -> Result<usize> {
        let dir = &self.dir;
        let lock = lock_file(dir)?;
        lock.try_lock()
            .map_err(|_| format!("a daemon is running on {}", dir.display()))?;
        check_stopped(dir)?;
        let stamp = format!(
            "{}-{}",
            timestamp(),
            jiff::Timestamp::now().subsec_nanosecond()
        );
        let mut staged = Vec::new();
        for (tmp, path) in self.files {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("invalid staged name")?;
            let exists = regular(&path)?;
            if exists && !overwrite {
                continue;
            }
            let original = if exists {
                let mut copy = NamedTempFile::new_in(dir)?;
                io::copy(&mut File::open(&path)?, &mut copy)?;
                copy.as_file().sync_all()?;
                let saved = dir.join(format!("{name}.pre-restore-{stamp}"));
                copy.persist_noclobber(&saved)?;
                Some(saved)
            } else {
                None
            };
            staged.push((tmp, path, original));
        }
        let count = install_files(dir, staged)?;
        if let Err(e) = dismiss_failed_restore(dir) {
            tracing::warn!(target: "mentischat::backup", "the notice of an earlier failed restore stays: {e}");
        }
        Ok(count)
    }

    /// [`install`](Self::install) over the existing files, for a daemon that
    /// restarts to apply a restore. The restore is recorded in the data folder
    /// before anything is replaced, so the daemon that starts next can log it
    /// and list it with the backups if it failed or never finished. A good
    /// install removes the record.
    ///
    /// # Errors
    /// As [`install`](Self::install), and when the restore cannot be recorded,
    /// in which case nothing is replaced.
    pub fn install_for_restart(self) -> Result<usize> {
        self.install_recorded(private::write_private_file)
    }

    fn install_recorded(
        self,
        mut write: impl FnMut(&Path, &[u8]) -> io::Result<()>,
    ) -> Result<usize> {
        let path = self.dir.join(FAILED_RESTORE_FILE);
        let mut record = |cause: String| -> io::Result<()> {
            let failed = FailedRestore {
                time: jiff::Timestamp::now().to_string(),
                cause,
            };
            write(&path, &serde_json::to_vec(&failed)?)
        };
        // A full disk or a process that dies in the middle of the install
        // still leaves this first record.
        if let Err(e) = record("the restore did not finish".into()) {
            tracing::error!(target: "mentischat::backup::audit", action = "restore", outcome = "restore_failed", cause = %e, "nothing was installed: the restore could not be recorded");
            return Err(e.into());
        }
        let installed = self.install(true);
        match &installed {
            Ok(_) => {
                tracing::info!(target: "mentischat::backup::audit", action = "restore", outcome = "ok", "backup");
            }
            Err(error) => {
                if let Err(e) = record(error.to_string()) {
                    tracing::error!(target: "mentischat::backup", "the cause of the failed restore could not be recorded: {e}");
                }
            }
        }
        installed
    }
}

type Replacement = (NamedTempFile, PathBuf, Option<PathBuf>);

fn install_files(dir: &Path, staged: Vec<Replacement>) -> Result<usize> {
    let count = staged.len();
    let mut installed = Vec::new();
    let install = || -> Result<()> {
        for (tmp, path, original) in staged {
            if original.is_some() {
                tmp.persist(&path)?;
            } else {
                tmp.persist_noclobber(&path)?;
            }
            installed.push((path, original));
        }
        File::open(dir)?.sync_all()?;
        Ok(())
    };
    if let Err(error) = install() {
        let mut failed = false;
        for (path, original) in installed.into_iter().rev() {
            let result = match original {
                Some(saved) => std::fs::rename(saved, path),
                None => std::fs::remove_file(path),
            };
            failed |= result.is_err();
        }
        File::open(dir)?.sync_all()?;
        if failed {
            return Err("restore rollback incomplete, inspect pre-restore copies".into());
        }
        return Err(error);
    }
    Ok(count)
}

// Deliberately collide at the final rename. The public restore operation
// preflights all destinations, so this late failure needs a private test.
#[cfg(test)]
#[test]
fn late_collision_rolls_back_new_and_overwritten_destinations() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = |name: &str| dir.path().join(name);
    let temp = || NamedTempFile::new_in(dir.path()).expect("stage");
    std::fs::write(path("original"), b"old").expect("old");
    std::fs::copy(path("original"), path("copy")).expect("copy");
    std::fs::write(path("collision"), b"other").expect("collision");
    let changes = vec![
        (temp(), path("original"), Some(path("copy"))),
        (temp(), path("new"), None),
        (temp(), path("collision"), None),
    ];
    assert!(install_files(dir.path(), changes).is_err());
    assert_eq!(std::fs::read(path("original")).expect("rollback"), b"old");
    assert!(!path("new").exists());
    assert_eq!(
        std::fs::read(path("collision")).expect("unchanged"),
        b"other"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restore_is_on_record_before_it_replaces_anything() {
        let dir = tempfile::tempdir().unwrap();
        private::ensure_private_dir(dir.path()).unwrap();
        let live = dir.path().join(KEYS_FILE);
        std::fs::write(&live, "old").unwrap();
        let staged = || {
            let mut file = NamedTempFile::new_in(dir.path()).unwrap();
            file.write_all(b"new").unwrap();
            StagedRestore {
                dir: dir.path().to_owned(),
                files: vec![(file, live.clone())],
            }
        };
        let full = || io::Error::other("disk full");

        // The restore cannot be recorded: nothing is installed.
        let refused = staged().install_recorded(|_, _| Err(full()));
        assert!(refused.unwrap_err().to_string().contains("disk full"));
        assert_eq!(std::fs::read(&live).unwrap(), b"old");

        // The cause cannot be recorded: the first record stands.
        let held = daemon_lock(dir.path()).unwrap();
        let mut writes = 0;
        let failed = staged().install_recorded(|path, bytes| {
            writes += 1;
            if writes > 1 {
                return Err(full());
            }
            assert_eq!(std::fs::read(&live)?, b"old", "nothing is replaced yet");
            private::write_private_file(path, bytes)
        });
        assert!(failed.is_err());
        assert_eq!(writes, 2);
        assert_eq!(
            failed_restore(dir.path()).unwrap().cause,
            "the restore did not finish"
        );

        // A good install removes the record.
        drop(held);
        staged().install_for_restart().unwrap();
        assert!(failed_restore(dir.path()).is_none());
        assert_eq!(std::fs::read(&live).unwrap(), b"new");
    }

    /// A header's key-derivation cost is bounded, so a hostile archive cannot
    /// demand gigabytes of memory or hours of work before authentication.
    #[test]
    fn kdf_header_costs_are_bounded_and_roundtrip() {
        assert_eq!(
            Kdf::from_bytes(&Kdf::CURRENT.to_bytes()).unwrap(),
            Kdf::CURRENT
        );
        let with = |m: u32, t: u32, p: u32| {
            Kdf {
                memory_kib: m,
                passes: t,
                lanes: p,
            }
            .to_bytes()
        };
        assert!(Kdf::from_bytes(&with(Kdf::MAX_MEMORY_KIB + 1, 3, 1)).is_err());
        assert!(Kdf::from_bytes(&with(65536, 0, 1)).is_err());
        assert!(Kdf::from_bytes(&with(65536, 11, 1)).is_err());
        assert!(Kdf::from_bytes(&with(65536, 3, 0)).is_err());
        assert!(Kdf::from_bytes(&with(65536, 3, 5)).is_err());
        assert!(Kdf::from_bytes(&with(1, 3, 1)).is_err());
    }

    /// The free-space precheck refuses an impossible request and lets a
    /// trivial one through.
    #[test]
    fn ensure_space_refuses_more_than_the_volume_holds() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ensure_space(dir.path(), 1).is_ok());
        if free_space(dir.path()).is_some() {
            assert!(ensure_space(dir.path(), u64::MAX).is_err());
        }
    }

    /// Verification writes its temporary files only in the scratch folder it is
    /// given: a scratch folder that does not exist makes it fail, where a
    /// fallback to the system temp folder would have succeeded.
    #[test]
    fn verify_in_uses_only_the_scratch_folder() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.mentischat");
        std::fs::write(&file, b"PK\x05\x06").unwrap();
        let missing = dir.path().join("absent");
        let err = verify_in(&file, None, Some(&missing))
            .err()
            .expect("no scratch folder");
        assert!(!err.to_string().is_empty());
    }
}
