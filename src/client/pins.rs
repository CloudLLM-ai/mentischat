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

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::ClientError;
use crate::signed::{Binding, HomeId};

/// The name of the pin file in the client folder.
pub const KNOWN_HOMES_FILE: &str = "known_homes";

/// The pin key of `server`: scheme and host in lowercase, the port only when
/// it is not the scheme's default, no path, query or trailing slash. A string
/// that is not a URL is only lowercased and stripped of trailing slashes.
///
/// # Examples
///
/// ```
/// use mentischat::client::normalize_server;
///
/// assert_eq!(normalize_server("HTTPS://Chat.Example.com:443/"), "https://chat.example.com");
/// assert_eq!(normalize_server("https://chat.example.com"), "https://chat.example.com");
/// assert_eq!(normalize_server("https://chat.example.com:9481/"), "https://chat.example.com:9481");
/// assert_eq!(normalize_server("http://127.0.0.1:80"), "http://127.0.0.1");
/// ```
pub fn normalize_server(server: &str) -> String {
    match reqwest::Url::parse(server.trim()) {
        Ok(url) if url.host_str().is_some() => {
            let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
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
    /// # Errors
    ///
    /// [`ClientError::Storage`] when the file exists and cannot be read.
    pub fn pinned(&self, server: &str) -> Result<Option<HomeId>, ClientError> {
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(ClientError::Storage(format!(
                    "{}: {e}",
                    self.path.display()
                )))
            }
        };
        let server = normalize_server(server);
        Ok(text.lines().find_map(|line| {
            let (name, id) = line.split_once(' ')?;
            (normalize_server(name) == server)
                .then(|| id.trim().parse().ok())
                .flatten()
        }))
    }

    /// Decide how to sign for `server`, which advertises `advertised`: pin it
    /// on first contact and sign v2; sign v2 while the pin matches; sign v1
    /// for a server that never advertised a home.
    ///
    /// # Errors
    ///
    /// [`ClientError::HomeChanged`] when the server presents another id than
    /// the pinned one, or none; [`ClientError::Storage`] when the file cannot
    /// be read or written.
    pub fn check(&self, server: &str, advertised: Option<HomeId>) -> Result<Binding, ClientError> {
        let server = normalize_server(server);
        match (self.pinned(&server)?, advertised) {
            (Some(pinned), Some(shown)) if pinned == shown => Ok(Binding::V2(shown)),
            (Some(pinned), shown) => Err(ClientError::HomeChanged {
                server,
                pinned: pinned.fingerprint(),
                presented: shown.map(|h| h.fingerprint()),
                path: self.path.clone(),
            }),
            (None, Some(shown)) => {
                self.pin(&server, shown)?;
                Ok(Binding::V2(shown))
            }
            (None, None) => Ok(Binding::V1),
        }
    }

    /// Append the pin with one `O_APPEND` write.
    fn pin(&self, server: &str, home: HomeId) -> Result<(), ClientError> {
        let io = |e: std::io::Error| ClientError::Storage(format!("{}: {e}", self.path.display()));
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)
            .map_err(io)?;
        file.write_all(format!("{server} {home}\n").as_bytes())
            .map_err(io)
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

    /// A malformed pin line is skipped, not trusted.
    #[test]
    fn test_pinned_skips_malformed_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pins = HomePins::new(dir.path());
        std::fs::write(pins.path(), "http://a:1 nothex\njunk\n").expect("write");
        assert_eq!(pins.pinned("http://a:1").expect("read"), None);
    }
}
