//! How the client reaches the daemon.
//!
//! On this machine, a minimal HTTP/1.1 client: one request per connection
//! (`Connection: close`), JSON in and out, no TLS and no pool. It goes over
//! the daemon's local Unix socket when there is one (see [`crate::local`]),
//! after checking that the daemon runs as this user, and over loopback TCP
//! otherwise: an older daemon, the socket turned off with
//! `MENTISCHAT_SOCKET=0`, or a path the operating system cannot take. The
//! choice is made per request, so a daemon restarted with or without its
//! socket is picked up at once.
//!
//! Against a server on another machine (`--server https://host`), HTTPS
//! through `reqwest`, with each request signed as the agent that makes it (see
//! [`crate::remote`]): the daemon's remote listener trusts nothing else.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixStream};

use super::ClientError;
use crate::signed::Keypair;

/// Longest the client waits for a reply: a blocking pull parks up to 30 s.
const REPLY_LIMIT: Duration = Duration::from_secs(45);
/// Largest reply accepted (a batch of retained messages is well under it).
const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;

/// Where a command's daemon is, as the command line or environment says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// A daemon on this machine's loopback.
    Local(SocketAddr),
    /// A server on another machine.
    Remote {
        /// Its `https://host[:port]` URL.
        url: String,
        /// A PEM certificate authority to trust besides the system's, for a
        /// server with a self-signed or private certificate.
        ca_file: Option<PathBuf>,
    },
}

impl Endpoint {
    /// The [`Daemon`] to talk to.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] for a URL that is not `https://` (or `http://`
    /// to a loopback host), or a CA file that cannot be read.
    pub fn daemon(&self) -> Result<Daemon, ClientError> {
        match self {
            Self::Local(addr) => Ok(Daemon::discover(*addr)),
            Self::Remote { url, ca_file } => Daemon::remote(url, ca_file.as_deref()),
        }
    }
}

/// A daemon: on loopback, or a server elsewhere that wants every request
/// signed.
#[derive(Clone)]
pub struct Daemon {
    kind: Kind,
    signer: Option<Arc<Signer>>,
    /// The local Unix socket to try before TCP; only for a local daemon.
    socket: Option<Arc<Path>>,
}

#[derive(Clone)]
enum Kind {
    Local(SocketAddr),
    Remote(Arc<Remote>),
}

struct Remote {
    /// `https://host[:port]`, no trailing slash.
    base: String,
    /// The `Host` header value, which is what the server checks signatures against.
    host: String,
    /// Optional PEM CA file for TLS verification (also used for `wss://`).
    ca_file: Option<PathBuf>,
    http: reqwest::Client,
}

struct Signer {
    agent: String,
    keys: Keypair,
}

impl std::fmt::Debug for Daemon {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Daemon({})", self.base_url())
    }
}

impl Daemon {
    /// The daemon listening on loopback at `addr`, reached over TCP only.
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            kind: Kind::Local(addr),
            signer: None,
            socket: None,
        }
    }

    /// The daemon at `addr`, reached over its local Unix socket where the
    /// environment says it is ([`crate::local::socket_path`] for `addr`'s
    /// port) and over TCP when it is not there. An `addr` that is not
    /// loopback, `MENTISCHAT_SOCKET=0`, or a path too long for a socket gets
    /// TCP only.
    ///
    /// ```
    /// use mentischat::client::http::Daemon;
    ///
    /// let addr = "127.0.0.1:9480".parse().unwrap();
    /// let daemon = Daemon::new(addr).with_socket("/tmp/mentischat-9480.sock");
    /// assert_eq!(
    ///     daemon.socket_path(),
    ///     Some(std::path::Path::new("/tmp/mentischat-9480.sock"))
    /// );
    /// assert_eq!(Daemon::new(addr).socket_path(), None);
    /// ```
    pub fn discover(addr: SocketAddr) -> Self {
        let daemon = Self::new(addr);
        if !addr.ip().is_loopback() {
            return daemon;
        }
        match crate::local::socket_path(|var| std::env::var(var).ok(), addr.port()) {
            Some(path) if crate::local::fits(&path) => daemon.with_socket(path),
            _ => daemon,
        }
    }

    /// The same local daemon, trying the Unix socket at `path` before TCP.
    /// A remote daemon is returned unchanged.
    pub fn with_socket(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        if matches!(self.kind, Kind::Local(_)) {
            self.socket = Some(Arc::from(path.into().into_boxed_path()));
        }
        self
    }

    /// The local socket this daemon is tried at first, if any.
    pub fn socket_path(&self) -> Option<&Path> {
        self.socket.as_deref()
    }

    /// The default daemon, [`crate::BIND_ADDR`], found as
    /// [`discover`](Self::discover) finds it.
    pub fn local() -> Self {
        Self::discover(crate::BIND_ADDR)
    }

    /// A connection to the local socket, when there is one and its daemon
    /// runs as this user; `None` means "use TCP". A socket answered by
    /// another user's process is logged once and skipped.
    pub(crate) async fn local_socket(&self) -> Option<UnixStream> {
        let path = self.socket.as_deref()?;
        match crate::local::connect(path).await {
            Ok(stream) => Some(stream),
            Err(e) if crate::local::means_absent(&e) => None,
            Err(e) => {
                static WARNED: std::sync::atomic::AtomicBool =
                    std::sync::atomic::AtomicBool::new(false);
                if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    tracing::warn!(path = %path.display(), error = %e, "not using the local socket; falling back to TCP");
                }
                None
            }
        }
    }

    /// How a request reaches this daemon right now: `unix:<path>` when its
    /// local socket answers, else `tcp:<addr>`, or the `https://` URL of a
    /// remote server. It connects to find out, so it reflects the daemon as
    /// it is now.
    pub async fn transport(&self) -> String {
        match &self.kind {
            Kind::Local(addr) => match (self.local_socket().await, self.socket.as_deref()) {
                (Some(_), Some(path)) => format!("unix:{}", path.display()),
                _ => format!("tcp:{addr}"),
            },
            Kind::Remote(r) => r.base.clone(),
        }
    }

    /// A server at `url` (`https://host[:port]`), trusting `ca_file` besides
    /// the system's certificate authorities.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] for a URL that is not `https://`, or `http://`
    /// to a loopback host (anything else would send signed but readable
    /// traffic across the network), or a CA file that cannot be used.
    pub fn remote(url: &str, ca_file: Option<&Path>) -> Result<Self, ClientError> {
        let usage = |m: String| ClientError::Usage(m);
        let parsed = reqwest::Url::parse(url).map_err(|e| usage(format!("--server: {e}")))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| usage("--server has no host".into()))?
            .to_string();
        let loopback = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]");
        match parsed.scheme() {
            "https" => {}
            "http" if loopback => {}
            _ => return Err(usage("--server must be an https:// URL".into())),
        }
        if parsed.path() != "/" || parsed.query().is_some() {
            return Err(usage("--server is a URL with no path".into()));
        }
        let authority = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host,
        };
        let mut builder = reqwest::Client::builder().timeout(REPLY_LIMIT);
        if let Some(path) = ca_file {
            let pem = std::fs::read(path)
                .map_err(|e| usage(format!("--ca-file {}: {e}", path.display())))?;
            let cert = reqwest::Certificate::from_pem(&pem)
                .map_err(|e| usage(format!("--ca-file {}: {e}", path.display())))?;
            builder = builder.add_root_certificate(cert);
        }
        let http = builder
            .build()
            .map_err(|e| ClientError::Transport(e.to_string()))?;
        Ok(Self {
            kind: Kind::Remote(Arc::new(Remote {
                base: format!("{}://{authority}", parsed.scheme()),
                host: authority,
                ca_file: ca_file.map(Path::to_path_buf),
                http,
            })),
            signer: None,
            socket: None,
        })
    }

    /// The same daemon with every request signed as `agent`. Only a remote
    /// server asks for it; on loopback it changes nothing.
    pub fn signing_as(mut self, agent: &str, keys: Keypair) -> Self {
        if matches!(self.kind, Kind::Remote(_)) {
            self.signer = Some(Arc::new(Signer {
                agent: agent.to_string(),
                keys,
            }));
        }
        self
    }

    /// The loopback address, `None` for a remote server.
    pub fn addr(&self) -> Option<SocketAddr> {
        match &self.kind {
            Kind::Local(addr) => Some(*addr),
            Kind::Remote(_) => None,
        }
    }

    /// `http://127.0.0.1:9480` or `https://chat.example.com`: where an agent
    /// is told to present what it was given.
    pub fn base_url(&self) -> String {
        match &self.kind {
            Kind::Local(addr) => format!("http://{addr}"),
            Kind::Remote(r) => r.base.clone(),
        }
    }

    /// Whether this is a server on another machine.
    pub fn is_remote(&self) -> bool {
        matches!(self.kind, Kind::Remote(_))
    }

    /// Optional PEM CA file configured for a remote TLS server.
    pub(crate) fn ca_file(&self) -> Option<&Path> {
        match &self.kind {
            Kind::Local(_) => None,
            Kind::Remote(r) => r.ca_file.as_deref(),
        }
    }

    /// A WebSocket URL for `path` (`/notify` or `/ws`) that carries its own
    /// signature, valid for a minute to connect: for a harness that can open
    /// a URL but not set headers. On loopback it is the plain URL.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when this daemon is remote but not signing.
    pub fn socket_url(&self, path: &str, agent: &str) -> Result<String, ClientError> {
        self.socket_url_as(path, agent, None)
    }

    /// [`socket_url`](Self::socket_url) naming the session (see
    /// [`SessionId`](crate::bus::SessionId)) that opens the socket; it is part
    /// of the signed query on a remote daemon.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when this daemon is remote but not signing.
    pub fn socket_url_as(
        &self,
        path: &str,
        agent: &str,
        session: Option<&str>,
    ) -> Result<String, ClientError> {
        self.socket_url_with(path, agent, session, None)
    }

    /// [`socket_url_as`](Self::socket_url_as) that also asks the daemon for a
    /// `hello` frame naming which of `caps` (comma-separated capability
    /// names, see [`crate::ws`]) it has. `caps` is part of the signed query on
    /// a remote daemon; a daemon that predates it ignores it.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when this daemon is remote but not signing.
    pub fn socket_url_with(
        &self,
        path: &str,
        agent: &str,
        session: Option<&str>,
        caps: Option<&str>,
    ) -> Result<String, ClientError> {
        let mut target = format!("{path}?agent={}", query_escape(agent));
        if let Some(session) = session {
            target.push_str("&session=");
            target.push_str(&query_escape(session));
        }
        if let Some(caps) = caps {
            target.push_str("&caps=");
            target.push_str(&query_escape(caps));
        }
        match (&self.kind, &self.signer) {
            (Kind::Local(addr), _) => Ok(format!("ws://{addr}{target}")),
            (Kind::Remote(r), Some(signer)) => {
                let nonce = crate::invite::random_id()
                    .map_err(|e| ClientError::Transport(format!("no random bytes: {e}")))?;
                let signed =
                    crate::remote::signed_query(&signer.keys, &r.host, &target, (now_ms(), nonce));
                let scheme = if r.base.starts_with("https") {
                    "wss"
                } else {
                    "ws"
                };
                Ok(format!("{scheme}://{}{signed}", r.host))
            }
            (Kind::Remote(_), None) => Err(ClientError::Usage("not signing".into())),
        }
    }

    /// Send `method path` with an optional JSON `body`; the JSON reply on a
    /// 2xx status.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] for a non-2xx status (carrying the contract
    /// error), [`ClientError::Transport`] for anything below HTTP.
    pub async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ClientError> {
        let (status, value) = tokio::time::timeout(REPLY_LIMIT, self.exchange(method, path, body))
            .await
            .map_err(|_| ClientError::Transport("timed out".into()))??;
        if (200..300).contains(&status) {
            return Ok(value);
        }
        let code = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        Err(ClientError::Daemon {
            status,
            code,
            body: value,
        })
    }

    async fn exchange(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), ClientError> {
        let payload = body.map(Value::to_string).unwrap_or_default();
        match &self.kind {
            Kind::Local(addr) => {
                let request = local_request(*addr, method, path, &payload);
                match self.local_socket().await {
                    Some(stream) => exchange_on(stream, &request).await,
                    None => {
                        let tcp = TcpStream::connect(*addr)
                            .await
                            .map_err(|e| ClientError::Transport(e.to_string()))?;
                        exchange_on(tcp, &request).await
                    }
                }
            }
            Kind::Remote(remote) => {
                self.exchange_remote(remote, method, path, payload.into_bytes())
                    .await
            }
        }
    }

    async fn exchange_remote(
        &self,
        remote: &Remote,
        method: &str,
        path: &str,
        payload: Vec<u8>,
    ) -> Result<(u16, Value), ClientError> {
        let transport = |e: reqwest::Error| ClientError::Transport(describe(&e));
        let method = reqwest::Method::from_bytes(method.as_bytes())
            .map_err(|_| ClientError::Usage("bad method".into()))?;
        let mut request = remote
            .http
            .request(method.clone(), format!("{}{path}", remote.base));
        if let Some(signer) = &self.signer {
            let nonce = crate::invite::random_id()
                .map_err(|e| ClientError::Transport(format!("no random bytes: {e}")))?;
            request = request.header(
                reqwest::header::AUTHORIZATION,
                crate::remote::authorization(
                    &signer.agent,
                    &signer.keys,
                    (&remote.host, method.as_str(), path),
                    &payload,
                    (now_ms(), nonce),
                ),
            );
        }
        if !payload.is_empty() {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(payload);
        }
        let response = request.send().await.map_err(transport)?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(transport)?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .map_err(|_| ClientError::Transport("malformed reply: body is not JSON".into()))?
        };
        Ok((status, value))
    }
}

/// A `reqwest` error with its causes (the certificate, the socket), which its
/// own message leaves out.
fn describe(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// One HTTP/1.1 request to the local daemon. The `Host` is the loopback
/// address on either transport, which is what the daemon checks.
fn local_request(addr: SocketAddr, method: &str, path: &str, payload: &str) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    )
}

/// Send `request` on `stream` and read the whole reply (the daemon closes
/// the connection after it).
async fn exchange_on<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    request: &str,
) -> Result<(u16, Value), ClientError> {
    let io = |e: std::io::Error| ClientError::Transport(e.to_string());
    stream.write_all(request.as_bytes()).await.map_err(io)?;
    let mut raw = Vec::new();
    stream
        .take(MAX_REPLY_BYTES as u64)
        .read_to_end(&mut raw)
        .await
        .map_err(io)?;
    parse_reply(&raw)
}

/// Split a raw HTTP/1.1 reply into its status and JSON body (decoding a
/// chunked body, treating an empty one as `null`).
///
/// # Errors
///
/// [`ClientError::Transport`] when the bytes are not a well-formed reply with a
/// JSON body.
///
/// # Examples
///
/// ```
/// use mentischat::client::http::parse_reply;
///
/// let raw = b"HTTP/1.1 200 OK\r\ncontent-length: 7\r\n\r\n{\"a\":1}";
/// let (status, body) = parse_reply(raw).unwrap();
/// assert_eq!((status, body["a"].as_u64()), (200, Some(1)));
/// assert!(parse_reply(b"garbage").is_err());
/// ```
pub fn parse_reply(raw: &[u8]) -> Result<(u16, Value), ClientError> {
    let bad = |what: &str| ClientError::Transport(format!("malformed reply: {what}"));
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| bad("no header end"))?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| bad("header is not UTF-8"))?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| bad("status line"))?;
    let chunked = lines.any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("transfer-encoding") && v.trim().eq_ignore_ascii_case("chunked")
        })
    });
    let body = &raw[split + 4..];
    let body = if chunked {
        dechunk(body).ok_or_else(|| bad("chunked body"))?
    } else {
        body.to_vec()
    };
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).map_err(|_| bad("body is not JSON"))?
    };
    Ok((status, value))
}

/// Decode a chunked transfer-encoded body.
fn dechunk(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = body.windows(2).position(|w| w == b"\r\n")?;
        let size = usize::from_str_radix(
            std::str::from_utf8(&body[..eol])
                .ok()?
                .split(';')
                .next()?
                .trim(),
            16,
        )
        .ok()?;
        body = &body[eol + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(body.get(..size)?);
        body = body.get(size + 2..)?;
    }
}

/// Percent-encode a query value (unreserved characters pass through).
pub fn query_escape(raw: &str) -> String {
    raw.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}
