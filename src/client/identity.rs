//! The agent's Ed25519 identity and the client's on-disk state.
//!
//! Layout under the client directory (default `~/.cloudllm/mentischat/client`,
//! `MENTISCHAT_CLIENT_DIR` overrides), kept apart from the daemon's data
//! directory so a daemon wipe never deletes an identity:
//!
//! ```text
//! <dir>/<agent>/identity.key   64 hex digits: the 32-byte Ed25519 seed, 0600
//! <dir>/<agent>/state.json     MLS storage and the room plaintext log, 0600
//! <dir>/<agent>/session.lock   held by the session using the agent, 0600
//! <dir>/.harness/<harness>/<agent>/...   the same files, for a harness's agents
//! ```
//!
//! A harness's agents live in [`harness_dir`]. Its `.harness` folder starts
//! with a dot, which no agent name does, so it never meets an agent's folder.
//!
//! The directory is `0700`. Files are written to a temporary name with
//! `0600` and renamed over the old one, so a crash never leaves a half-written
//! key or state file, and no moment exists at which another user could read
//! one.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use openmls_traits::random::OpenMlsRand;

use super::ClientError;
use crate::signed::{hex_decode, hex_encode, Keypair, PublicKey};

/// The client directory: `MENTISCHAT_CLIENT_DIR`, else
/// `$HOME/.cloudllm/mentischat/client`.
///
/// # Errors
///
/// [`ClientError::Storage`] when neither the variable nor `HOME` is set.
pub fn default_client_dir() -> Result<PathBuf, ClientError> {
    match std::env::var_os("MENTISCHAT_CLIENT_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => Ok(PathBuf::from(dir)),
        None => std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(".cloudllm/mentischat/client"))
            .ok_or_else(|| ClientError::Storage("HOME is not set".into())),
    }
}

/// The folder under a client directory that holds the harnesses' key
/// folders. No agent name starts with a dot, so no agent's folder is this one.
pub const HARNESS_FOLDER: &str = ".harness";

/// The key folder of `harness` under the client directory `client_dir`:
/// `<client_dir>/.harness/<harness>`, lowercased like agent folders. It holds
/// one folder per agent, laid out as the client directory's own.
///
/// # Examples
///
/// ```
/// use mentischat::client::harness_dir;
/// use std::path::Path;
///
/// assert_eq!(
///     harness_dir(Path::new("/keys"), "Claude_Code"),
///     Path::new("/keys/.harness/claude_code")
/// );
/// ```
pub fn harness_dir(client_dir: &Path, harness: &str) -> PathBuf {
    client_dir
        .join(HARNESS_FOLDER)
        .join(harness.to_ascii_lowercase())
}

/// Whether `agent` has a key under `client_dir`.
///
/// # Examples
///
/// ```
/// use mentischat::client::{has_identity, Identity};
///
/// let dir = tempfile::tempdir()?;
/// assert!(!has_identity(dir.path(), "Vega"));
/// Identity::open(dir.path(), "Vega")?;
/// assert!(has_identity(dir.path(), "vega"));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn has_identity(client_dir: &Path, agent: &str) -> bool {
    client_dir
        .join(agent.to_ascii_lowercase())
        .join("identity.key")
        .exists()
}

/// The harnesses under `client_dir` that hold a key for `agent`, by folder
/// name, sorted.
///
/// # Examples
///
/// ```
/// use mentischat::client::{harness_dir, harnesses_holding, Identity};
///
/// let dir = tempfile::tempdir()?;
/// Identity::open(&harness_dir(dir.path(), "grok"), "Vega")?;
/// assert_eq!(harnesses_holding(dir.path(), "Vega"), ["grok"]);
/// assert!(harnesses_holding(dir.path(), "Orion").is_empty());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn harnesses_holding(client_dir: &Path, agent: &str) -> Vec<String> {
    let Ok(entries) = fs::read_dir(client_dir.join(HARNESS_FOLDER)) else {
        return Vec::new();
    };
    let mut found: Vec<String> = entries
        .flatten()
        .filter(|e| has_identity(&e.path(), agent))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    found.sort();
    found
}

/// One agent's signing identity, loaded from or created in its key file.
pub struct Identity {
    agent: String,
    seed: [u8; 32],
    keys: Keypair,
    dir: PathBuf,
}

impl std::fmt::Debug for Identity {
    /// Never prints the seed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Identity({} {})", self.agent, self.keys.public())
    }
}

impl Identity {
    /// Load `agent`'s identity under `client_dir`, creating a fresh random one
    /// (and the directory) if none exists.
    ///
    /// # Errors
    ///
    /// [`ClientError::Storage`] when a file cannot be read, written, or holds
    /// something other than 64 hex digits, or its permissions admit others.
    pub fn open(client_dir: &Path, agent: &str) -> Result<Self, ClientError> {
        let dir = client_dir.join(agent.to_ascii_lowercase());
        make_private_dir(&dir)?;
        let path = dir.join("identity.key");
        let seed = match fs::read_to_string(&path) {
            Ok(text) => {
                refuse_loose_permissions(&path)?;
                hex_decode::<32>(text.trim())
                    .map_err(|e| ClientError::Storage(format!("{}: {e}", path.display())))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let seed = fresh_seed()?;
                write_private(&path, format!("{}\n", hex_encode(&seed)).as_bytes())?;
                seed
            }
            Err(e) => return Err(ClientError::Storage(format!("{}: {e}", path.display()))),
        };
        Ok(Self {
            agent: agent.to_string(),
            keys: Keypair::from_seed(seed),
            seed,
            dir,
        })
    }

    /// Lock `agent`'s folder under `client_dir` for this session, then load or
    /// create its identity as [`open`](Self::open) does.
    ///
    /// The lock comes first, so two sessions starting at once cannot both
    /// create a key for the same agent. It is held until the returned
    /// [`SessionLock`] is dropped, or the process ends, and records whether
    /// this call created the key ([`SessionLock::created_key`]).
    ///
    /// # Errors
    ///
    /// [`ClientError::InUse`] when another session holds the folder, and
    /// [`ClientError::Storage`] as for [`open`](Self::open) or when the lock
    /// file cannot be opened.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::client::{ClientError, Identity};
    ///
    /// let dir = tempfile::tempdir()?;
    /// let (identity, lock) = Identity::open_locked(dir.path(), "Vega")?;
    /// assert!(matches!(
    ///     Identity::open_locked(dir.path(), "vega"),
    ///     Err(ClientError::InUse { .. })
    /// ));
    /// drop(lock);
    /// let (again, _lock) = Identity::open_locked(dir.path(), "Vega")?;
    /// assert_eq!(again.public(), identity.public());
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn open_locked(client_dir: &Path, agent: &str) -> Result<(Self, SessionLock), ClientError> {
        let dir = client_dir.join(agent.to_ascii_lowercase());
        make_private_dir(&dir)?;
        let mut lock = SessionLock::take(&dir, agent)?;
        lock.created = !has_identity(client_dir, agent);
        Ok((Self::open(client_dir, agent)?, lock))
    }

    /// Adopt an existing Ed25519 key as `agent`'s identity under `client_dir`,
    /// so the agent is the same key in MentisChat as it already is elsewhere.
    ///
    /// `seed_file` is a seed file in the format MentisDB's `mentisdb key
    /// generate` writes and `--private-key-file` reads, which is also this
    /// client's own `identity.key` format: the 32-byte seed as 64 hex digits
    /// and a newline. Both derive the key the RFC 8032 way, so the imported
    /// identity has exactly the public key MentisDB registered for that seed.
    ///
    /// The seed is copied into `<client_dir>/<agent>/identity.key` (`0600`, in
    /// a `0700` directory, written atomically) and is never printed or
    /// returned; only the public key is.
    ///
    /// When `expected` is given, the import is refused unless the seed's
    /// public key is exactly that key. Pass the public key the agent has
    /// registered in MentisDB, so a wrong file cannot be adopted by mistake.
    ///
    /// Importing the key the agent already has is a no-op. Importing a
    /// *different* key over an existing identity is refused: the identity's
    /// rooms and its name binding on the daemon belong to the old key, and
    /// replacing it would strand them.
    ///
    /// # Errors
    ///
    /// - [`ClientError::Storage`] when `seed_file` cannot be read, is
    ///   accessible to other users (`chmod 600` it), or does not hold 64 hex
    ///   digits; or when the identity cannot be written.
    /// - [`ClientError::Usage`] when the seed's public key is not `expected`,
    ///   or `agent` already has a different key.
    pub fn import(
        client_dir: &Path,
        agent: &str,
        seed_file: &Path,
        expected: Option<&PublicKey>,
    ) -> Result<Self, ClientError> {
        let storage = |e: String| ClientError::Storage(format!("{}: {e}", seed_file.display()));
        let text = fs::read_to_string(seed_file).map_err(|e| storage(e.to_string()))?;
        refuse_loose_permissions(seed_file)?;
        let seed = hex_decode::<32>(text.trim()).map_err(|e| storage(e.to_string()))?;
        let keys = Keypair::from_seed(seed);
        if let Some(want) = expected {
            if keys.public() != *want {
                return Err(ClientError::Usage(format!(
                    "{} holds the key {}, not the expected {}; nothing was imported",
                    seed_file.display(),
                    keys.public(),
                    want
                )));
            }
        }
        let dir = client_dir.join(agent.to_ascii_lowercase());
        let path = dir.join("identity.key");
        if path.exists() {
            let current = Self::open(client_dir, agent)?;
            if current.public() == keys.public() {
                return Ok(current);
            }
            return Err(ClientError::Usage(format!(
                "{agent} already has the key {}; importing {} would strand its rooms and \
                 name binding, so nothing was changed. Use another agent name, or move \
                 {} away first if the old key is truly abandoned",
                current.public(),
                keys.public(),
                dir.display()
            )));
        }
        make_private_dir(&dir)?;
        write_private(&path, format!("{}\n", hex_encode(&seed)).as_bytes())?;
        Ok(Self {
            agent: agent.to_string(),
            keys,
            seed,
            dir,
        })
    }

    /// Begin replacing this identity's key: a fresh random key written beside
    /// the current one as `identity.key.next` (`0600`), returned as an
    /// identity that is not yet in use. [`finish_rotation`](Self::finish_rotation)
    /// makes it the key once the daemon has accepted it; until then the
    /// current key stays.
    ///
    /// A `.next` left by a rotation that crashed half way is returned as it
    /// is, so the caller can find out whether the daemon took it.
    ///
    /// # Errors
    ///
    /// [`ClientError::Storage`] when the file cannot be read or written.
    pub fn stage_rotation(&self) -> Result<Self, ClientError> {
        let path = self.next_path();
        let seed = match fs::read_to_string(&path) {
            Ok(text) => {
                refuse_loose_permissions(&path)?;
                hex_decode::<32>(text.trim())
                    .map_err(|e| ClientError::Storage(format!("{}: {e}", path.display())))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let seed = fresh_seed()?;
                write_private(&path, format!("{}\n", hex_encode(&seed)).as_bytes())?;
                seed
            }
            Err(e) => return Err(ClientError::Storage(format!("{}: {e}", path.display()))),
        };
        Ok(Self {
            agent: self.agent.clone(),
            keys: Keypair::from_seed(seed),
            seed,
            dir: self.dir.clone(),
        })
    }

    /// Make the staged key ([`stage_rotation`](Self::stage_rotation)) this
    /// identity's key: `identity.key.next` is renamed over `identity.key`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Storage`] when the rename fails.
    pub fn finish_rotation(&mut self, next: Self) -> Result<(), ClientError> {
        let path = self.dir.join("identity.key");
        fs::rename(self.next_path(), &path)
            .map_err(|e| ClientError::Storage(format!("{}: {e}", path.display())))?;
        *self = next;
        Ok(())
    }

    /// Drop a staged key the daemon did not take.
    pub fn abandon_rotation(&self) {
        let _ = fs::remove_file(self.next_path());
    }

    fn next_path(&self) -> PathBuf {
        self.dir.join("identity.key.next")
    }

    /// The agent name this identity acts as.
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// The public key, 32 raw bytes as MentisDB's `public_key_bytes`.
    pub fn public(&self) -> PublicKey {
        self.keys.public()
    }

    /// The signing half, for the client's own use.
    pub fn keypair(&self) -> &Keypair {
        &self.keys
    }

    /// The raw 32-byte seed, for importing the same key into the MLS
    /// credential. Never send it anywhere.
    pub(super) fn seed(&self) -> &[u8; 32] {
        &self.seed
    }

    /// The directory holding this agent's files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// An exclusive hold on one agent's folder for the life of a session, taken
/// by [`Identity::open_locked`]. Dropping it releases the folder; so does the
/// process ending, however it ends.
#[derive(Debug)]
pub struct SessionLock {
    _file: fs::File,
    created: bool,
}

impl SessionLock {
    /// Whether [`Identity::open_locked`] created the agent's key, under this
    /// lock, rather than loading one that existed.
    pub fn created_key(&self) -> bool {
        self.created
    }

    fn take(dir: &Path, agent: &str) -> Result<Self, ClientError> {
        let path = dir.join("session.lock");
        let io = |e: std::io::Error| ClientError::Storage(format!("{}: {e}", path.display()));
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(io)?;
        match file.try_lock() {
            Ok(()) => Ok(Self {
                _file: file,
                created: false,
            }),
            Err(fs::TryLockError::WouldBlock) => Err(ClientError::InUse {
                agent: agent.to_string(),
            }),
            Err(fs::TryLockError::Error(e)) => Err(io(e)),
        }
    }
}

/// A random 32-byte seed from the OS, through the same provider OpenMLS uses.
pub(super) fn fresh_seed() -> Result<[u8; 32], ClientError> {
    openmls_rust_crypto::RustCrypto::default()
        .random_array::<32>()
        .map_err(|e| ClientError::Storage(format!("no randomness: {e:?}")))
}

pub(super) fn make_private_dir(dir: &Path) -> Result<(), ClientError> {
    let io = |e: std::io::Error| ClientError::Storage(format!("{}: {e}", dir.display()));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(io)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io)
}

/// A key file readable by group or others is a leaked key: refuse it.
pub(super) fn refuse_loose_permissions(path: &Path) -> Result<(), ClientError> {
    let mode = fs::metadata(path)
        .map_err(|e| ClientError::Storage(format!("{}: {e}", path.display())))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        return Err(ClientError::Storage(format!(
            "{} is accessible to other users (mode {:o}); chmod 600 it",
            path.display(),
            mode & 0o777
        )));
    }
    Ok(())
}

/// Write `bytes` to `path` atomically with mode `0600`.
pub(super) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), ClientError> {
    let io = |e: std::io::Error| ClientError::Storage(format!("{}: {e}", path.display()));
    let tmp = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.sync_all().map_err(io)?;
    fs::rename(&tmp, path).map_err(io)
}
