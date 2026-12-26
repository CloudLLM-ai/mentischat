//! The local Unix socket: how agents on the daemon's own machine reach it
//! without TCP.
//!
//! Next to its loopback TCP port, the daemon listens on a Unix domain socket,
//! by default `mentischat-<port>.sock` in its data folder
//! (`~/.cloudllm/mentischat`, or `MENTISCHAT_DIR`). It serves exactly the same
//! routes there, REST, `/mcp`, `/ws` and `/notify`, and `mentischat client`
//! uses it in preference to TCP whenever it is there, falling back to TCP when
//! it is not (an older daemon, the socket turned off, a path too long for the
//! operating system).
//!
//! Why prefer it:
//!
//! - **Only your own processes get in.** The socket file is mode 0600 in a
//!   0700 folder, and the daemon also asks the kernel which user is on the
//!   other end of each connection ([`peer_uid`]) and drops any connection
//!   that is not its own user. A client checks the same of the daemon before
//!   it sends anything. A loopback port, by contrast, is open to every user on
//!   the machine and to any web page the browser loads.
//! - **No TCP stack in the way.** No ports, no Nagle, no loopback checksums;
//!   in-order delivery with the kernel's flow control, and a closed
//!   connection the moment either process exits.
//! - **The shared ring.** A `/ws` stream that came in over the socket can take
//!   its messages from the shared ring file (see [`crate::ring`]), which only
//!   a same-user client on the same machine can read.
//!
//! # Settings
//!
//! [`SOCKET_VAR`] (`MENTISCHAT_SOCKET`) is read by the daemon and by the
//! client alike: unset or empty means the default path, `0` or `off` turns the
//! socket off, and anything else is the path to use. [`RING_VAR`]
//! (`MENTISCHAT_RING_MB`) sizes the daemon's shared ring in MiB
//! ([`DEFAULT_RING_MB`] when unset); `0` turns it off.
//!
//! # Example
//!
//! ```
//! use mentischat::local::{socket_path, socket_file_name};
//!
//! let env = |var: &str| match var {
//!     "MENTISCHAT_DIR" => Some("/srv/chat".to_string()),
//!     _ => None,
//! };
//! assert_eq!(
//!     socket_path(env, 9480),
//!     Some(std::path::PathBuf::from("/srv/chat").join(socket_file_name(9480)))
//! );
//! let off = |var: &str| (var == "MENTISCHAT_SOCKET").then(|| "0".to_string());
//! assert_eq!(socket_path(off, 9480), None);
//! ```

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::net::{UnixListener, UnixStream};

use crate::ring::RingWriter;

/// The socket setting, for daemon and client: unset for the default path,
/// `0` or `off` for no socket, else a path.
pub const SOCKET_VAR: &str = "MENTISCHAT_SOCKET";

/// The daemon's shared ring size in MiB (default [`DEFAULT_RING_MB`]); `0`
/// turns the ring off.
pub const RING_VAR: &str = "MENTISCHAT_RING_MB";

/// The shared ring's size in MiB when [`RING_VAR`] is unset: 64.
///
/// On by default, so every local agent on `mentischat client` gets the whole
/// local transport without configuration. Measured on macOS with the ring in
/// the data folder (`benches/local.rs`), plain socket pushes were somewhat
/// faster for ordinary messages and the ring faster for large ones read by
/// many members; `MENTISCHAT_RING_MB=0` turns it off. See
/// `docs/LOCAL_TRANSPORT.md`.
pub const DEFAULT_RING_MB: u64 = 64;

/// The largest ring [`RING_VAR`] may ask for, in MiB.
pub const MAX_RING_MB: u64 = crate::ring::MAX_CAPACITY >> 20;

/// The address the router sees for a connection over the socket. It is
/// loopback, so the loopback checks every route already makes pass, and port
/// 0, which no TCP connection has.
pub const LOCAL_PEER: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

/// The longest socket path the operating system takes, in bytes (the size of
/// `sun_path` less its terminating zero).
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
pub const MAX_SOCKET_PATH: usize = 103;
/// The longest socket path the operating system takes, in bytes (the size of
/// `sun_path` less its terminating zero).
#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
pub const MAX_SOCKET_PATH: usize = 107;

/// `mentischat-<port>.sock`: the port is in the name, so daemons on two ports
/// sharing a data folder never take each other's socket, and a client given
/// `--addr` finds the daemon on that port.
pub fn socket_file_name(port: u16) -> String {
    format!("mentischat-{port}.sock")
}

/// `mentischat-<port>.ring`: the shared ring's file name.
pub fn ring_file_name(port: u16) -> String {
    format!("mentischat-{port}.ring")
}

/// The data folder: `MENTISCHAT_DIR`, else `~/.cloudllm/mentischat`; `None`
/// when neither that variable nor `HOME` is set.
pub fn data_dir(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    match var("MENTISCHAT_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => var("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".cloudllm").join("mentischat")),
    }
}

/// Where the socket of the daemon on `port` is, as `var` (the environment)
/// says; `None` when [`SOCKET_VAR`] turns it off or no data folder can be
/// found. The path is not checked against [`MAX_SOCKET_PATH`]; see
/// [`fits`].
pub fn socket_path(var: impl Fn(&str) -> Option<String>, port: u16) -> Option<PathBuf> {
    match var(SOCKET_VAR).as_deref().map(str::trim) {
        Some("0") | Some("off") => None,
        Some(path) if !path.is_empty() => Some(PathBuf::from(path)),
        _ => data_dir(var).map(|dir| dir.join(socket_file_name(port))),
    }
}

/// Whether the operating system can bind or connect to `path`.
///
/// ```
/// use mentischat::local::{fits, MAX_SOCKET_PATH};
///
/// assert!(fits(std::path::Path::new("/tmp/mentischat-9480.sock")));
/// assert!(!fits(&std::path::Path::new("/").join("x".repeat(MAX_SOCKET_PATH))));
/// ```
pub fn fits(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_SOCKET_PATH
}

/// The shared ring's size in bytes as [`RING_VAR`] says: `Ok(None)` when it is
/// `0` (off), the default when unset.
///
/// # Errors
///
/// A message naming the variable for anything but a whole number of MiB from
/// 0 to [`MAX_RING_MB`].
///
/// ```
/// use mentischat::local::ring_capacity;
///
/// assert_eq!(ring_capacity(|_| None), Ok(Some(64 << 20)));
/// assert_eq!(ring_capacity(|_| Some("0".into())), Ok(None));
/// assert_eq!(ring_capacity(|_| Some("2".into())), Ok(Some(2 << 20)));
/// assert!(ring_capacity(|_| Some("lots".into())).is_err());
/// ```
pub fn ring_capacity(var: impl Fn(&str) -> Option<String>) -> Result<Option<u64>, String> {
    let raw = match var(RING_VAR) {
        Some(raw) if !raw.trim().is_empty() => raw,
        _ => return Ok(Some(DEFAULT_RING_MB << 20)),
    };
    match raw.trim().parse::<u64>() {
        Ok(0) => Ok(None),
        Ok(mb) if mb <= MAX_RING_MB => Ok(Some(mb << 20)),
        _ => Err(format!(
            "{RING_VAR} must be a whole number of MiB from 0 (off) to {MAX_RING_MB}, not {raw:?}"
        )),
    }
}

/// Check [`SOCKET_VAR`] and [`RING_VAR`] as the daemon does at start (and
/// the dashboard before a restart): a ring size that is not a number of MiB
/// in range, or a socket path set on purpose that no socket can have. A
/// default path that is too long (a deep data folder) is not an error: the
/// daemon then serves TCP alone.
///
/// # Errors
///
/// A message naming the variable.
///
/// ```
/// use mentischat::local::check_settings;
///
/// assert!(check_settings(|_| None).is_ok());
/// assert!(check_settings(|v| (v == "MENTISCHAT_SOCKET").then(|| "off".into())).is_ok());
/// let deep = format!("/{}/m.sock", "d".repeat(200));
/// assert!(check_settings(|v| (v == "MENTISCHAT_SOCKET").then(|| deep.clone())).is_err());
/// ```
pub fn check_settings(var: impl Fn(&str) -> Option<String>) -> Result<(), String> {
    ring_capacity(&var)?;
    if let Some(set) = var(SOCKET_VAR) {
        let set = set.trim();
        if !matches!(set, "" | "0" | "off") && !fits(Path::new(set)) {
            return Err(format!(
                "{SOCKET_VAR} is longer than the {MAX_SOCKET_PATH} bytes a socket path may be"
            ));
        }
    }
    Ok(())
}

/// This process's effective user id, as the kernel reports it for a socket
/// pair it makes (no `unsafe` call to `geteuid`). Computed once.
///
/// Call it inside a Tokio runtime.
///
/// # Errors
///
/// The error from making the socket pair or asking for its credentials.
pub fn own_uid() -> io::Result<u32> {
    static UID: OnceLock<u32> = OnceLock::new();
    if let Some(uid) = UID.get() {
        return Ok(*uid);
    }
    let (a, _b) = UnixStream::pair()?;
    let uid = a.peer_cred()?.uid();
    Ok(*UID.get_or_init(|| uid))
}

/// The user id of the process on the other end of `stream`.
///
/// # Errors
///
/// The error from asking the kernel.
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    Ok(stream.peer_cred()?.uid())
}

/// Connect to the daemon's socket at `path`, and make sure the daemon on the
/// other end runs as this process's user before anything is sent.
///
/// # Errors
///
/// The connect error (`NotFound` when there is no socket, `ConnectionRefused`
/// when nobody listens on it: both mean "use TCP"), or
/// [`io::ErrorKind::PermissionDenied`] when another user's process answers.
pub async fn connect(path: &Path) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(path).await?;
    let peer = peer_uid(&stream)?;
    let me = own_uid()?;
    if peer != me {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the process listening on {} runs as user {peer}, not {me}",
                path.display()
            ),
        ));
    }
    Ok(stream)
}

/// Whether a [`connect`] error means "no daemon socket here, use TCP" rather
/// than something worth reporting.
pub fn means_absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::AddrNotAvailable
    )
}

/// What the router knows about a request that came in over the local socket;
/// layered on the local listener's router as an [`axum::Extension`].
#[derive(Clone, Debug, Default)]
pub struct LocalTransport {
    /// The shared ring a `/ws` stream on this socket may take messages from.
    pub ring: Option<Arc<RingWriter>>,
}

/// The daemon's listening socket. Accepts only connections from processes of
/// its own user; others are closed at once and logged.
#[derive(Debug)]
pub struct LocalListener {
    inner: UnixListener,
    path: PathBuf,
    uid: u32,
    identity: (u64, u64),
    serving: bool,
}

fn same_socket(path: &Path, id: (u64, u64)) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.file_type().is_socket() && (m.dev(), m.ino()) == id)
}

impl Drop for LocalListener {
    fn drop(&mut self) {
        if self.serving && same_socket(&self.path, self.identity) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl LocalListener {
    /// Bind the socket at `path` with mode 0600.
    ///
    /// The parent folder is created with mode 0700 when missing. Explicit
    /// paths can be shared across TCP ports. Only a socket that refuses a
    /// connection and still has the same file identity may be replaced.
    /// A dropped raw listener leaves its socket for stale recovery. Use
    /// [`Self::into_serve`] for automatic cleanup.
    ///
    /// Call it inside a Tokio runtime.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidInput`] for a path longer than
    /// [`MAX_SOCKET_PATH`], [`io::ErrorKind::AlreadyExists`] when something
    /// other than a socket is at `path`, [`io::ErrorKind::AddrInUse`] for a live
    /// or inconclusive socket probe, else the error from creating the
    /// folder, binding or setting the mode.
    pub fn bind(path: &Path) -> io::Result<Self> {
        if !fits(path) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is longer than the {MAX_SOCKET_PATH} bytes a socket path may be",
                    path.display()
                ),
            ));
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if !parent.exists() {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)?;
            }
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => {
                use futures_util::FutureExt;
                // Poll once. A full backlog must never block startup. Pending,
                // permission failures and other ambiguous results fail closed.
                let refused = matches!(UnixStream::connect(path).now_or_never(),
                    Some(Err(e)) if e.kind() == io::ErrorKind::ConnectionRefused);
                if !refused || !same_socket(path, (meta.dev(), meta.ino())) {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!("{} may be in use", path.display()),
                    ));
                }
                std::fs::remove_file(path)?;
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} exists and is not a socket", path.display()),
                ))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let inner = UnixListener::bind(path)?;
        let meta = std::fs::symlink_metadata(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            inner,
            path: path.to_path_buf(),
            uid: own_uid()?,
            identity: (meta.dev(), meta.ino()),
            serving: false,
        })
    }

    /// Where the socket is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Wrap for [`axum::serve()`], so the router gets [`LOCAL_PEER`] as its
    /// `ConnectInfo<SocketAddr>` like every TCP route expects.
    /// Dropping the wrapper removes the socket if its path still names the
    /// device and inode recorded at bind time. A replacement is left alone.
    pub fn into_serve(mut self) -> LocalServeListener {
        self.serving = true;
        use axum::serve::ListenerExt;
        fn keep(_: &mut UnixStream) {}
        self.tap_io(keep as fn(&mut UnixStream))
    }
}

/// [`LocalListener`] as [`axum::serve()`] takes it; see
/// [`LocalListener::into_serve`].
pub type LocalServeListener = axum::serve::TapIo<LocalListener, fn(&mut UnixStream)>;

impl axum::serve::Listener for LocalListener {
    type Io = UnixStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, _)) => match peer_uid(&stream) {
                    Ok(uid) if uid == self.uid => return (stream, LOCAL_PEER),
                    Ok(uid) => {
                        tracing::warn!(
                            peer_uid = uid,
                            "refused a local socket connection from another user"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "refused a local socket connection whose user is unknown");
                    }
                },
                // Too many open files and the like: back off as axum does for
                // TCP rather than spin.
                Err(e) => {
                    tracing::warn!(error = %e, "local socket accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(LOCAL_PEER)
    }
}

/// Remove a socket at a path exclusively controlled by the caller.
/// Other file types are left alone. This checks only the file type. For
/// daemon shutdown use [`LocalListener::into_serve`] to check ownership.
pub fn remove_socket(path: &Path) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |var| {
            pairs
                .iter()
                .find(|(k, _)| *k == var)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn the_socket_path_follows_the_data_folder_and_the_port() {
        assert_eq!(
            socket_path(env(&[("HOME", "/home/a")]), 9480),
            Some(PathBuf::from(
                "/home/a/.cloudllm/mentischat/mentischat-9480.sock"
            ))
        );
        assert_eq!(
            socket_path(env(&[("HOME", "/home/a"), ("MENTISCHAT_DIR", "/d")]), 1),
            Some(PathBuf::from("/d/mentischat-1.sock"))
        );
        assert_eq!(socket_path(env(&[]), 9480), None);
    }

    #[test]
    fn the_socket_variable_overrides_or_turns_off() {
        let custom = env(&[("HOME", "/h"), ("MENTISCHAT_SOCKET", "/run/x.sock")]);
        assert_eq!(socket_path(custom, 1), Some(PathBuf::from("/run/x.sock")));
        for off in ["0", "off", " off "] {
            let leaked: &'static str = Box::leak(off.to_string().into_boxed_str());
            let pairs: &'static [(&str, &str)] =
                Box::leak(vec![("HOME", "/h"), ("MENTISCHAT_SOCKET", leaked)].into_boxed_slice());
            assert_eq!(socket_path(env(pairs), 1), None, "{off:?}");
        }
        let empty = env(&[("HOME", "/h"), ("MENTISCHAT_SOCKET", "")]);
        assert_eq!(
            socket_path(empty, 1),
            Some(PathBuf::from("/h/.cloudllm/mentischat/mentischat-1.sock"))
        );
    }

    #[test]
    fn ring_sizes_are_bounded() {
        assert!(ring_capacity(|_| Some((MAX_RING_MB + 1).to_string())).is_err());
        assert_eq!(
            ring_capacity(|_| Some(MAX_RING_MB.to_string())),
            Ok(Some(MAX_RING_MB << 20))
        );
        assert!(ring_capacity(|_| Some("-1".into())).is_err());
    }

    #[tokio::test]
    async fn socket_ownership_preserves_a_live_listener() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.sock");
        let _first = LocalListener::bind(&path).unwrap();
        let ino = std::fs::symlink_metadata(&path).unwrap().ino();
        assert_eq!(
            LocalListener::bind(&path).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        assert_eq!(std::fs::symlink_metadata(&path).unwrap().ino(), ino);
        connect(&path).await.unwrap();
    }

    #[tokio::test]
    async fn socket_ownership_cleans_only_the_served_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.sock");
        let first = LocalListener::bind(&path).unwrap().into_serve();
        std::fs::rename(&path, dir.path().join("old.sock")).unwrap();
        let second = LocalListener::bind(&path).unwrap().into_serve();
        drop(first);
        connect(&path).await.unwrap();
        drop(second);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn bind_replaces_a_stale_socket_and_sets_mode_0600() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("m.sock");
        let first = LocalListener::bind(&path).unwrap();
        drop(first);
        assert!(path.exists(), "a dropped listener leaves its socket file");
        let second = LocalListener::bind(&path).unwrap();
        let mode = std::fs::metadata(second.path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let parent = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(parent & 0o777, 0o700);
    }

    #[tokio::test]
    async fn bind_never_removes_a_file_that_is_not_a_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.sock");
        std::fs::write(&path, b"data").unwrap();
        let err = LocalListener::bind(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"data");
        remove_socket(&path);
        assert!(path.exists(), "remove_socket leaves a regular file alone");
    }

    #[tokio::test]
    async fn a_too_long_path_is_refused() {
        let path = Path::new("/tmp").join("x".repeat(MAX_SOCKET_PATH));
        assert_eq!(
            LocalListener::bind(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[tokio::test]
    async fn connect_reaches_a_same_user_listener_and_absent_sockets_mean_tcp() {
        use axum::serve::Listener;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.sock");
        let err = connect(&path).await.unwrap_err();
        assert!(means_absent(&err), "{err:?}");
        let mut listener = LocalListener::bind(&path).unwrap();
        let accept = tokio::spawn(async move { listener.accept().await.1 });
        let stream = connect(&path).await.unwrap();
        assert_eq!(peer_uid(&stream).unwrap(), own_uid().unwrap());
        assert_eq!(accept.await.unwrap(), LOCAL_PEER);
        remove_socket(&path);
        assert!(!path.exists());
    }
}
