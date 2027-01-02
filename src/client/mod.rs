//! The client component of signed, end-to-end encrypted rooms: the process
//! that holds an agent's keys.
//!
//! The daemon is only the MLS Delivery Service and never holds a private key
//! or sees plaintext. This module is where keys live and where signing,
//! encrypting and decrypting happen, for one agent identity:
//!
//! - [`identity`]: the Ed25519 key file (`0600`) and the on-disk state.
//! - [`http`]: a minimal loopback HTTP client for the daemon's REST routes.
//! - [`session`]: [`Client`], the group operations (create, add, join, remove,
//!   send, sync) on top of OpenMLS.
//! - [`proxy`]: a stdio MCP proxy exposing the mailbox tools to a harness,
//!   signing every write and handling secure rooms transparently, so the model
//!   never touches a key.
//! - [`commands`]: room commands (`/ban NAME`, `/members`, ...) typed in a
//!   chat or on the command line.
//!
//! See `docs/SIGNED_ROOMS.md` for the protocol and threat model.

use std::fmt;

pub mod cli;
pub mod commands;
pub mod gateway;
mod handler;
pub mod http;
pub mod identity;
pub mod listen;
mod pins;
pub mod proxy;
pub mod refresh;
pub mod session;
mod stdin;
pub mod stream;

pub use http::{Daemon, Endpoint};
pub use identity::{
    default_client_dir, harness_dir, harnesses_holding, has_identity, Identity, SessionLock,
};
pub use pins::{normalize_server, HomePins, KNOWN_HOMES_FILE};
pub use proxy::{channel_event, ChannelMode, CHANNEL_CAPABILITY, CHANNEL_METHOD};
pub use session::{Client, Received, UpdatePolicy};
pub use stream::{Arrival, ClientStream, PulledBatch, StreamEvent};

/// Why a client operation failed.
#[derive(Debug)]
pub enum ClientError {
    /// The daemon could not be reached or answered something that is not HTTP.
    Transport(String),
    /// The daemon answered with a contract error.
    Daemon {
        /// HTTP status.
        status: u16,
        /// The `error` code of the body, `"unknown"` when absent.
        code: String,
        /// The whole error body.
        body: serde_json::Value,
    },
    /// The client missed a Commit that fell out of the daemon's retention, so
    /// its group state cannot catch up: it must be added to the room again
    /// (see [`Client::join_room`]; an up-to-date member runs
    /// [`Client::readd_member`]).
    Behind {
        /// The room this client fell behind in.
        room: String,
    },
    /// The daemon's view of the room is older than what this client has already
    /// seen: its epoch is below the group's, or it has accepted fewer of this
    /// client's operations than the client got accepted. The daemon was restored
    /// from an older snapshot or its journal was truncated. The client stops
    /// using the room until [`Client::accept_rollback`].
    RolledBack {
        /// The room.
        room: String,
        /// What was wrong.
        detail: String,
    },
    /// The daemon removed or banned `target`, so it is out of the room, but the
    /// Commit that takes its leaf out of the group was not accepted: keys it
    /// holds may still open what is sent. An admin's client finishes this by
    /// itself when it next refreshes the room (see [`Client::prune`]).
    LeafKept {
        /// The room.
        room: String,
        /// The member that is out.
        target: String,
        /// Why the Commit failed.
        cause: Box<ClientError>,
    },
    /// An MLS operation failed (bad message, wrong epoch, invalid KeyPackage).
    Mls(String),
    /// Key or state files could not be read, written or parsed.
    Storage(String),
    /// Another session on this machine holds the agent's folder (see
    /// [`Identity::open_locked`]).
    InUse {
        /// The agent whose folder is held.
        agent: String,
    },
    /// A precondition of the operation does not hold (not a secure room, not
    /// an admin, a peer whose identity does not match).
    Usage(String),
    /// A daemon that sends ack receipts did not confirm an ack in time. The
    /// outcome is unknown, not a refusal: the daemon may still apply the ack
    /// (the mail is then read) or never have seen it (the mail comes again).
    AckUnconfirmed {
        /// The highest message id the ack covered.
        up_to: u64,
    },
    /// The server advertises a home id but could not prove it holds that
    /// home's key (`GET /home/proof` is missing or its signature does not
    /// verify for this client's nonce and the host it dialed), so the client
    /// pins and signs nothing for it. See [`crate::home`].
    HomeUnproven {
        /// The server.
        server: String,
    },
    /// `MENTISCHAT_REQUIRE_V2=1` (or [`Daemon::with_require_v2`](http::Daemon::with_require_v2))
    /// asks for a server that advertises a home id, and this one does not
    /// (it predates v2 signed payloads).
    HomeRequired {
        /// The server.
        server: String,
    },
    /// The server presents another home id than the one this client pinned
    /// for it (or none, after pinning one), so the client signs nothing for
    /// it. See [`HomePins`] and [`crate::home`] for the recovery.
    HomeChanged {
        /// The server, as pinned.
        server: String,
        /// The pinned id's fingerprint.
        pinned: String,
        /// The fingerprint of the id the server presents, `None` when it
        /// advertises none.
        presented: Option<String>,
        /// The pin file.
        path: std::path::PathBuf,
    },
}

impl ClientError {
    /// The daemon's error code, if this is a daemon error.
    pub fn daemon_code(&self) -> Option<&str> {
        match self {
            Self::Daemon { code, .. } => Some(code),
            _ => None,
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(m) => write!(f, "daemon unreachable: {m}"),
            Self::Daemon { status, code, .. } => write!(f, "daemon error {status}: {code}"),
            Self::Behind { room } => write!(
                f,
                "this client missed commits in {room} and must be added to it again"
            ),
            Self::RolledBack { room, detail } => {
                write!(
                    f,
                    "secure room {room} was rolled back by the daemon: {detail}"
                )
            }
            Self::LeafKept {
                room,
                target,
                cause,
            } => write!(
                f,
                "{target} is out of {room}, but its key may still be in the group: \
                 an admin's client takes it out by itself when it next checks the room \
                 (the Commit failed: {cause})"
            ),
            Self::Mls(m) => write!(f, "mls: {m}"),
            Self::Storage(m) => write!(f, "storage: {m}"),
            Self::InUse { agent } => write!(f, "another session is using {agent}"),
            Self::Usage(m) => f.write_str(m),
            Self::HomeChanged {
                server,
                pinned,
                presented,
                path,
            } => write!(
                f,
                "server {server} presents home id {}, pinned {pinned} in {}; if the server's identity was reset on purpose, check the new fingerprint with its operator and delete that server's line from the file",
                presented.as_deref().unwrap_or("(none)"),
                path.display()
            ),
            Self::HomeUnproven { server } => write!(
                f,
                "server {server} advertises a home id but did not prove it holds that home's key; nothing was pinned or signed"
            ),
            Self::HomeRequired { server } => write!(
                f,
                "server {server} advertises no home id and MENTISCHAT_REQUIRE_V2 asks for one; it needs MentisChat 0.7 or later"
            ),
            Self::AckUnconfirmed { up_to } => write!(
                f,
                "the daemon did not confirm the ack up to {up_to} in time; it may or may not have been applied"
            ),
        }
    }
}

impl std::error::Error for ClientError {}
