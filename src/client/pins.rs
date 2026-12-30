//! The home ids a client has pinned, one per server, like SSH's `known_hosts`.
//!
//! The first time a client talks to a server that advertises a home id
//! (`GET /health` `home` and the `signed_v2` feature) it records the id in
//! `known_homes` in the client folder (mode `0600`), one line per server:
//!
//! ```text
//! <server> <64 hex home id>
//! ```
//!
//! `<server>` is the client's [`Daemon::base_url`](super::Daemon::base_url)
//! in its normal form (see [`normalize_server`]): lowercase scheme and host,
//! no default port, no trailing slash, so spellings of one server share one
//! pin. Later contacts must present the same id: a different one,
//! or none at all after pinning, is [`ClientError::HomeChanged`] and the
//! client signs nothing for that server. See [`crate::home`] for what an
//! operator or a client does after a lost `home.key`.

use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::ClientError;
use crate::signed::{Binding, HomeId};

/// The name of the pin file in the client folder.
pub const KNOWN_HOMES_FILE: &str = "known_homes";

/// The pin key of `server`: scheme and host in lowercase (without a trailing
/// DNS dot), the port only when it is not the scheme's default, no path,
/// query or trailing slash. A string that is not a URL is only lowercased
/// and stripped of trailing slashes.
///
/// # Examples
///
/// ```
/// use mentischat::client::normalize_server;
///
/// assert_eq!(normalize_server("HTTPS://Chat.Example.com:443/"), "https://chat.example.com");
/// assert_eq!(normalize_server("https://chat.example.com."), "https://chat.example.com");
/// assert_eq!(normalize_server("https://chat.example.com"), "https://chat.example.com");
/// assert_eq!(normalize_server("https://chat.example.com:9481/"), "https://chat.example.com:9481");
/// assert_eq!(normalize_server("http://127.0.0.1:80"), "http://127.0.0.1");
/// ```
pub fn normalize_server(server: &str) -> String {
    match reqwest::Url::parse(server.trim()) {
        Ok(url) if url.host_str().is_some() => {
            let host = url
                .host_str()
                .unwrap_or_default()
                .trim_end_matches('.')
                .to_ascii_lowercase();
            let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!("{}://{host}{port}", url.scheme().to_ascii_lowercase())
        }
        _ => server.trim().trim_end_matches('/').to_ascii_lowercase(),
    }
}

/// The pin file of one client folder.
///
/// # Examples
///
/// ```
/// use mentischat::client::HomePins;
/// use mentischat::signed::{Binding, HomeId};
///
/// let dir = tempfile::tempdir()?;
/// let pins = HomePins::new(dir.path());
/// let a = HomeId::from_bytes([1; 32]);
/// // First contact pins; the same id again is fine; another id is refused.
/// assert_eq!(pins.check("https://chat.example:9481", Some(a))?, Binding::V2(a));
/// assert_eq!(pins.check("HTTPS://chat.example:9481", Some(a))?, Binding::V2(a));
/// assert!(pins.check("https://chat.example:9481", Some(HomeId::from_bytes([2; 32]))).is_err());
/// // A server that stops advertising a home is refused too; an unpinned one signs v1.
/// assert!(pins.check("https://chat.example:9481", None).is_err());
/// assert_eq!(pins.check("http://127.0.0.1:1", None)?, Binding::V1);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone)]
pub struct HomePins {
    path: PathBuf,
}

impl HomePins {
    /// The pins of the client folder `client_dir`.
    pub fn new(client_dir: &Path) -> Self {
        Self {
            path: client_dir.join(KNOWN_HOMES_FILE),
        }
    }

    /// The pin file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The home id pinned for `server`, if any (the first line for it wins).
    ///
    /// A line for `server` whose id cannot be read is damaged, and is reported
    /// rather than skipped: ignoring it would let the server be pinned afresh
    /// to whatever it shows next.
    ///
    /// # Errors
    ///
    /// [`ClientError::Storage`] when the file exists and cannot be read, or
    /// holds a damaged record for `server`.
    pub fn pinned(&self, server: &str) -> Result<Option<HomeId>, ClientError> {
        self.pinned_in(&self.read()?, &normalize_server(server))
    }

    /// The whole pin file, empty when it does not exist.
    fn read(&self) -> Result<String, ClientError> {
        let Some(mut file) =
            crate::private::open_secret(&self.path).map_err(|e| self.storage(e))?
        else {
            return Ok(String::new());
        };
        let mut text = String::new();
        file.read_to_string(&mut text)
            .map_err(|e| self.storage(e))?;
        Ok(text)
    }

    fn storage(&self, e: impl std::fmt::Display) -> ClientError {
        ClientError::Storage(format!("{}: {e}", self.path.display()))
    }

    /// The pin for the normalized `server` in `text`.
    fn pinned_in(&self, text: &str, server: &str) -> Result<Option<HomeId>, ClientError> {
        for line in text.lines() {
            let Some((name, id)) = line.split_once(' ') else {
                continue;
            };
            if normalize_server(name) != server {
                continue;
            }
            return match id.trim().parse() {
                Ok(home) => Ok(Some(home)),
                Err(_) => Err(self.storage(format!(
                    "the pin record for {server} is damaged; fix or delete that line to pin it again"
                ))),
            };
        }
        Ok(None)
    }

    /// Decide how to sign for `server`, which advertises `advertised`: pin it
    /// on first contact and sign v2; sign v2 while the pin matches; sign v1
    /// for a server that never advertised a home.
    ///
    /// The first-contact check and the write happen under a lock on
    /// `known_homes.lock`, so clients sharing the folder cannot pin two
    /// different ids for one server: the later one sees the earlier pin.
    ///
    /// # Errors
    ///
    /// [`ClientError::HomeChanged`] when the server presents another id than
    /// the pinned one, or none; [`ClientError::Storage`] when the file cannot
    /// be read or written, or a record for the server is damaged.
    pub fn check(&self, server: &str, advertised: Option<HomeId>) -> Result<Binding, ClientError> {
        let server = normalize_server(server);
        match (self.pinned(&server)?, advertised) {
            (None, Some(shown)) => self.pin_first_contact(&server, shown),
            (pinned, shown) => self.decide(&server, pinned, shown),
        }
    }

    /// The outcome for a server with `pinned` (if any) that shows `shown`.
    fn decide(
        &self,
        server: &str,
        pinned: Option<HomeId>,
        shown: Option<HomeId>,
    ) -> Result<Binding, ClientError> {
        match (pinned, shown) {
            (Some(pinned), Some(shown)) if pinned == shown => Ok(Binding::V2(shown)),
            (Some(pinned), shown) => Err(ClientError::HomeChanged {
                server: server.to_string(),
                pinned: pinned.fingerprint(),
                presented: shown.map(|h| h.fingerprint()),
                path: self.path.clone(),
            }),
            (None, Some(shown)) => Ok(Binding::V2(shown)),
            (None, None) => Ok(Binding::V1),
        }
    }

    /// Under the folder's lock, read the file again and pin `home` unless
    /// another client got there first; then decide against what is pinned.
    fn pin_first_contact(&self, server: &str, home: HomeId) -> Result<Binding, ClientError> {
        if let Some(dir) = self.path.parent() {
            crate::private::ensure_private_dir(dir).map_err(|e| self.storage(e))?;
        }
        let lock = self.lock()?;
        let text = self.read()?;
        let pinned = self.pinned_in(&text, server)?;
        if pinned.is_none() {
            self.publish(&text, server, home)?;
        }
        drop(lock);
        self.decide(server, pinned, Some(home))
    }

    /// The exclusive lock on the folder's pin lock file, released on drop.
    fn lock(&self) -> Result<std::fs::File, ClientError> {
        let lock_path = self.path.with_extension("lock");
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|e| self.storage(e))?;
        file.lock().map_err(|e| self.storage(e))?;
        Ok(file)
    }

    /// Replace the pin file with `text` plus the new line: a unique `0600`
    /// temporary file in the same folder is written and synced, renamed over
    /// the old one, and the folder synced, so a crash leaves the old file or
    /// the new one.
    fn publish(&self, text: &str, server: &str, home: HomeId) -> Result<(), ClientError> {
        let mut next = text.to_string();
        if !next.is_empty() && !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(&format!("{server} {home}\n"));
        crate::private::write_private_file(&self.path, next.as_bytes())
            .map_err(|e| self.storage(e))?;
        if let Some(dir) = self.path.parent() {
            std::fs::File::open(dir)
                .and_then(|d| d.sync_all())
                .map_err(|e| self.storage(e))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// The pin file is created `0600` and holds one `server id` line.
    #[test]
    fn test_pin_file_is_private_and_one_line_per_server() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pins = HomePins::new(dir.path());
        let a = HomeId::from_bytes([1; 32]);
        pins.check("http://a:1", Some(a)).expect("pin");
        pins.check("http://b:1", Some(a)).expect("pin");
        let mode = std::fs::metadata(pins.path())
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let text = std::fs::read_to_string(pins.path()).expect("read");
        assert_eq!(text, format!("http://a:1 {a}\nhttp://b:1 {a}\n"));
    }

    /// A damaged record for the server is reported, never skipped and never
    /// pinned over; unrelated junk lines are left alone and kept.
    #[test]
    fn test_pinned_reports_a_damaged_record_and_ignores_unrelated_junk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pins = HomePins::new(dir.path());
        crate::private::write_private_file(pins.path(), b"http://a:1 nothex\njunk\n")
            .expect("write");
        assert!(matches!(
            pins.pinned("http://a:1"),
            Err(ClientError::Storage(_))
        ));
        let a = HomeId::from_bytes([1; 32]);
        assert!(pins.check("http://a:1", Some(a)).is_err());
        assert_eq!(pins.pinned("http://b:1").expect("other"), None);
        pins.check("http://b:1", Some(a)).expect("pin b");
        let text = std::fs::read_to_string(pins.path()).expect("read");
        assert_eq!(text, format!("http://a:1 nothex\njunk\nhttp://b:1 {a}\n"));
    }

    /// A last line cut short (no newline) does not swallow the next pin.
    #[test]
    fn test_a_torn_last_line_does_not_join_the_next_pin() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pins = HomePins::new(dir.path());
        crate::private::write_private_file(pins.path(), b"http://x:1 ab").expect("write");
        let a = HomeId::from_bytes([1; 32]);
        pins.check("http://b:1", Some(a)).expect("pin");
        assert_eq!(pins.pinned("http://b:1").expect("read"), Some(a));
    }

    /// Clients racing for one folder agree on one pin: exactly one line is
    /// written and every client that succeeds got the same id.
    #[test]
    fn test_racing_first_contacts_pin_one_id_and_one_line() {
        let dir = tempfile::tempdir().expect("tempdir");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let handles: Vec<_> = (0..16u8)
            .map(|n| {
                let (path, barrier) = (dir.path().to_path_buf(), barrier.clone());
                std::thread::spawn(move || {
                    let pins = HomePins::new(&path);
                    barrier.wait();
                    pins.check("http://a:1", Some(HomeId::from_bytes([n; 32])))
                })
            })
            .collect();
        let wins: Vec<Binding> = handles
            .into_iter()
            .filter_map(|h| h.join().expect("thread").ok())
            .collect();
        assert_eq!(wins.len(), 1, "{wins:?}");
        let text = std::fs::read_to_string(HomePins::new(dir.path()).path()).expect("read");
        assert_eq!(text.lines().count(), 1, "{text}");
    }

    /// Trailing DNS dots normalize to the same pin key as the bare host.
    #[test]
    fn test_normalize_server_strips_trailing_dot() {
        assert_eq!(
            normalize_server("https://Chat.Example.com."),
            "https://chat.example.com"
        );
        assert_eq!(
            normalize_server("https://chat.example.com.:9481/"),
            "https://chat.example.com:9481"
        );
    }

    /// Pinning enforces a `0700` folder, never follows a planted `.tmp`
    /// symlink, and refuses a loose or symlinked `known_homes` file.
    #[test]
    fn test_known_homes_uses_private_file_checks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("client");
        let pins = HomePins::new(&sub);
        let a = HomeId::from_bytes([1; 32]);

        // Plant a symlink at the old predictable `.tmp` name; pinning must not follow it.
        std::fs::create_dir_all(&sub).expect("mkdir");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "untouched").expect("victim");
        std::os::unix::fs::symlink(&victim, pins.path().with_extension("tmp")).expect("symlink");

        pins.check("https://chat.example.com", Some(a))
            .expect("pin");
        assert_eq!(std::fs::read_to_string(&victim).expect("read"), "untouched");
        assert_eq!(
            std::fs::metadata(&sub).expect("dir").permissions().mode() & 0o777,
            0o700
        );

        // Loose permissions on `known_homes` are refused.
        std::fs::set_permissions(pins.path(), std::fs::Permissions::from_mode(0o644))
            .expect("chmod");
        assert!(matches!(
            pins.pinned("https://chat.example.com"),
            Err(ClientError::Storage(_))
        ));

        // A symlinked `known_homes` is refused too.
        std::fs::remove_file(pins.path()).expect("rm");
        std::os::unix::fs::symlink(&victim, pins.path()).expect("symlink");
        assert!(matches!(
            pins.pinned("https://chat.example.com"),
            Err(ClientError::Storage(_))
        ));
    }
}
