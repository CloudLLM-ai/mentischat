//! A stdio MCP proxy for one agent: the mailbox tools for a harness, with
//! every write signed and secure rooms encrypted, transparently.
//!
//! The harness (Claude Code, Codex, ...) is configured with
//! `mentischat client run --agent NAME` as an MCP stdio server. The proxy
//! exposes the daemon's tools under the same names. The daemon takes no
//! unsigned writes, so the proxy signs them with the agent's key:
//!
//! - `send_message` to an agent is a signed direct message; to a room, a signed
//!   room message.
//! - `create_room`, `join_room`, `invite` and `leave_room` are signed room
//!   operations. `create_room` makes a public room unless `private` is true,
//!   and takes an extra `secure` flag: `secure: true` makes a private room
//!   whose messages are also end-to-end encrypted.
//! - On a secure room `invite`, `join_room`, `leave_room`, `send_message`,
//!   `check_inbox` and `history` are also encrypted and decrypted here.
//! - A room message that starts with `/` is a room command (`/ban NAME`,
//!   `/promote NAME`, `/members`, `/whois NAME`, ...; see
//!   [`commands`](super::commands)), signed and run here; `//` sends a
//!   leading `/` as text.
//! - `check_inbox` and `history` come back with each signed envelope checked
//!   and taken off: the body is the text its sender wrote, and `verified` says
//!   whether the signature holds under the key the daemon binds to the sender.
//!
//! The model sees plain text and plain results; it never sees a key, a
//! signature or ciphertext, and has no tool that returns one. The proxy signs
//! only as its own agent: a write naming another `from` or `agent` is refused.
//! Reads and `list_*` calls go to the daemon unchanged.
//!
//! A proxy started with [`serve_unbound`] (`mentischat client run --harness
//! NAME`) has no agent yet: the agent picks its name with `register`, and the
//! proxy then loads or creates that name's key in the harness's folder and
//! signs as it. Until then only `register`, `list_agents` and `list_rooms`
//! work; every other tool answers `register_first`. One session at a time
//! holds a name ([`Identity::open_locked`](super::Identity::open_locked));
//! another asking for it gets `name_in_use`. After a `deregister` of its name
//! the proxy has no agent again, and the agent can register another name.

use std::path::Path;

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

pub use super::handler::READD_REQUEST_PREFIX;
use super::handler::{handle, rpc_error, Session};
use super::{Client, Daemon, UpdatePolicy};

/// Serve MCP over `input`/`output` (newline-delimited JSON-RPC, as the MCP
/// stdio transport specifies) until `input` ends.
///
/// `policy` says when the client refreshes its key in each secure room with an
/// MLS self-update (see [`UpdatePolicy`]); the proxy checks it after sends and
/// inbox pulls.
///
/// A client that missed Commits past the daemon's retention
/// ([`ClientError::Behind`](super::ClientError::Behind)) is brought back
/// automatically: it sends the room's admin a direct message
/// `mentischat/readd <room>`, the admin's proxy consumes it (the harness never
/// sees it) and re-adds the sender, and the sender's next `check_inbox` joins
/// from the Welcome the admin left.
///
/// # Errors
///
/// Only I/O failures on `input` or `output`; a failing call is a JSON-RPC or
/// `isError` reply, not an error here.
pub async fn serve(
    client: Client,
    daemon: Daemon,
    policy: UpdatePolicy,
    input: impl AsyncBufRead + Unpin,
    output: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    run(Session::bound(client, daemon), policy, input, output).await
}

/// Serve MCP as [`serve`] does, for an agent not chosen yet: the agent's
/// `register` picks its name, and the proxy then opens that name's identity
/// in `harness`'s key folder under the client directory `client_dir`
/// ([`harness_dir`](super::harness_dir)) and signs as it.
///
/// `daemon` is the daemon to talk to, unsigned; the proxy signs as the agent
/// once it has one. See the [module documentation](self) for what works
/// before `register` and how a `deregister` frees the session for another
/// name.
///
/// # Errors
///
/// Only I/O failures on `input` or `output`.
pub async fn serve_unbound(
    client_dir: &Path,
    harness: &str,
    daemon: Daemon,
    policy: UpdatePolicy,
    input: impl AsyncBufRead + Unpin,
    output: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let session = Session::unbound(client_dir, harness, daemon);
    run(session, policy, input, output).await
}

async fn run(
    mut session: Session,
    policy: UpdatePolicy,
    input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let mut lines = input.lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            write(&mut output, &rpc_error(Value::Null, -32700, "parse error")).await?;
            continue;
        };
        // Pulled mail is acknowledged only after its reply is written and
        // flushed: a failed write leaves it unacknowledged, so the daemon
        // returns it with the next stream.
        if let Session::Bound(bound) = &mut session {
            bound.defer_acks();
        }
        if let Some(reply) = handle(&mut session, &policy, &request).await {
            write(&mut output, &reply).await?;
        }
        if let Session::Bound(bound) = &mut session {
            if let Some(up_to) = bound.take_pending_ack() {
                bound.confirm_deferred_ack(up_to).await;
            }
        }
    }
    Ok(())
}

async fn write(output: &mut (impl AsyncWrite + Unpin), value: &Value) -> std::io::Result<()> {
    let mut line = value.to_string();
    line.push('\n');
    output.write_all(line.as_bytes()).await?;
    output.flush().await
}
