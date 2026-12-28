//! The identity of a daemon: its home id, and where a request came from.
//!
//! Every daemon owns a dedicated Ed25519 key, `home.key` in its data
//! folder (64 hex digits, mode `0600`, created on first start). It is not
//! the operator's key and signs nothing today: its public half is the
//! daemon's [`HomeId`], which a v2 signed payload names
//! (see [`signed`](crate::signed)), so a signature made for one daemon
//! verifies at that daemon only.
//!
//! The daemon also keeps `homes.log` beside it: one line per home id this
//! data folder has ever used (public values, not secrets). Stored
//! signatures that name an earlier home still verify when it is read back,
//! so a regenerated `home.key` does not drop the key bindings the folder
//! holds.
//!
//! # Losing `home.key`
//!
//! A client pins the home id of each server it uses
//! (see [`client::HomePins`](crate::client::HomePins)). If `home.key` is
//! lost and the daemon makes a new one, pinned clients refuse the server
//! with a clear error. To recover, an operator restores `home.key` from a
//! backup of the data folder (same file, same id: clients notice nothing).
//! If the old key is gone for good, each client deliberately re-pins by
//! deleting the line for that server from its `known_homes` file after
//! checking the new fingerprint with the operator.
//!
//! # Migration
//!
//! A daemon that has a home advertises `signed_v2` in
//! [`FEATURES`](crate::FEATURES) and accepts both forms of payload (see
//! [`settings`](crate::config) `MENTISCHAT_ACCEPT_V1_REMOTE` for the remote
//! listener). A reader that predates v2 shows v2-signed mail as
//! `verified: false` until it is upgraded; bodies are unaffected.

use std::io::{self, Read};
use std::path::Path;

use crate::signed::{HomeId, Keypair};

/// The name of the home key file in a data folder.
pub const HOME_KEY_FILE: &str = "home.key";

/// The name of the file listing every home id a data folder has used.
pub const HOMES_LOG_FILE: &str = "homes.log";

/// A daemon's home key.
///
/// # Examples
///
/// ```
/// use mentischat::home::Home;
///
/// let dir = tempfile::tempdir()?;
/// let home = Home::open(dir.path())?;
/// // The same folder gives the same identity; a new folder a new one.
/// assert_eq!(Home::open(dir.path())?.id(), home.id());
/// assert_ne!(Home::open(tempfile::tempdir()?.path())?.id(), home.id());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct Home {
    keys: Keypair,
}

impl std::fmt::Debug for Home {
    /// Never prints the seed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Home({})", self.id())
    }
}

impl Home {
    /// Load `dir`'s `home.key`, or create a fresh one (and the folder), and
    /// record its id in `homes.log`.
    ///
    /// # Errors
    ///
    /// The I/O error from reading or writing; `InvalidData` when the file
    /// does not hold 64 hex digits; and the error [`private`](crate::private)
    /// gives for a folder or file another account could read, or a link.
    pub fn open(dir: &Path) -> io::Result<Self> {
        crate::private::ensure_private_dir(dir)?;
        let path = dir.join(HOME_KEY_FILE);
        let seed = match crate::private::open_secret(&path)? {
            Some(mut file) => {
                let mut text = String::new();
                file.read_to_string(&mut text)?;
                crate::signed::hex_decode::<32>(text.trim()).map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("{path:?}: {e}"))
                })?
            }
            None => {
                let seed = random_seed()?;
                crate::private::write_private_file(
                    &path,
                    format!("{}\n", crate::signed::hex_encode(&seed)).as_bytes(),
                )?;
                seed
            }
        };
        let home = Self {
            keys: Keypair::from_seed(seed),
        };
        remember_home(dir, home.id())?;
        Ok(home)
    }

    /// The home id: the public half of the key.
    pub fn id(&self) -> HomeId {
        HomeId::from(self.keys.public())
    }
}

/// 32 bytes from the operating system's generator.
fn random_seed() -> io::Result<[u8; 32]> {
    let mut seed = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut seed)?;
    Ok(seed)
}

/// Every home id `dir` has used, oldest first; lines that are not home ids
/// are skipped, and a folder with no log has none.
///
/// # Examples
///
/// ```
/// use mentischat::home::{known_homes, Home};
///
/// let dir = tempfile::tempdir()?;
/// assert!(known_homes(dir.path()).is_empty());
/// let home = Home::open(dir.path())?;
/// assert_eq!(known_homes(dir.path()), vec![home.id()]);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn known_homes(dir: &Path) -> Vec<HomeId> {
    std::fs::read_to_string(dir.join(HOMES_LOG_FILE))
        .map(|text| {
            text.lines()
                .filter_map(|line| line.trim().parse::<HomeId>().ok())
                .collect()
        })
        .unwrap_or_default()
}

/// Add `id` to `dir`'s `homes.log` unless it is there, creating the folder
/// (private) if need be.
///
/// # Errors
///
/// The I/O error from writing the log.
pub fn remember_home(dir: &Path, id: HomeId) -> io::Result<()> {
    let known = known_homes(dir);
    if known.contains(&id) {
        return Ok(());
    }
    crate::private::ensure_private_dir(dir)?;
    let text: String = known
        .iter()
        .chain([&id])
        .map(|h| format!("{h}\n"))
        .collect();
    crate::private::write_private_file(&dir.join(HOMES_LOG_FILE), text.as_bytes())
}

/// Where a request reached the daemon: the Unix socket, loopback and
/// in-process callers are [`Local`](Self::Local); the remote listener's are
/// [`Remote`](Self::Remote).
///
/// The remote guard runs each request inside [`Origin::scope`], and the
/// socket tasks of `/ws` and `/notify` re-enter it; the bus reads
/// [`Origin::current`] when it checks a signature. No scope means local, so
/// library and local paths are unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The local machine.
    Local,
    /// The remote listener.
    Remote,
}

tokio::task_local! {
    static ORIGIN: Origin;
}

impl Origin {
    /// The origin of the request being served on this task.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::home::Origin;
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// assert_eq!(Origin::current(), Origin::Local);
    /// Origin::Remote.scope(async { assert_eq!(Origin::current(), Origin::Remote) }).await;
    /// # }
    /// ```
    pub fn current() -> Self {
        ORIGIN.try_get().unwrap_or(Self::Local)
    }

    /// Run `fut` with this as the current origin.
    pub async fn scope<F: std::future::Future>(self, fut: F) -> F::Output {
        ORIGIN.scope(self, fut).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// `home.key` is created `0600`, never printed, and stable across opens.
    #[test]
    fn test_home_key_is_private_and_stable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = Home::open(dir.path()).expect("open");
        let mode = std::fs::metadata(dir.path().join(HOME_KEY_FILE))
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(Home::open(dir.path()).expect("reopen").id(), home.id());
        assert!(!format!("{home:?}").contains(
            std::fs::read_to_string(dir.path().join(HOME_KEY_FILE))
                .expect("read")
                .trim()
        ));
    }

    /// A key file another account can read is refused, and one that is not hex is invalid data.
    #[test]
    fn test_home_key_rejects_loose_or_malformed_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        Home::open(dir.path()).expect("open");
        let path = dir.path().join(HOME_KEY_FILE);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(Home::open(dir.path()).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        std::fs::write(&path, "not hex\n").expect("write");
        let err = Home::open(dir.path()).expect_err("malformed");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    /// A regenerated key keeps the earlier id in `homes.log`, newest last.
    #[test]
    fn test_homes_log_keeps_earlier_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = Home::open(dir.path()).expect("open").id();
        std::fs::remove_file(dir.path().join(HOME_KEY_FILE)).expect("remove");
        let second = Home::open(dir.path()).expect("regenerate").id();
        assert_ne!(first, second);
        assert_eq!(known_homes(dir.path()), vec![first, second]);
    }
}
