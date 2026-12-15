//! The gateway's request log: one `tracing` event per request.
//!
//! A line records the HTTP method, the JSON-RPC method, the tool, the agent
//! the call acts as, the app's `clientInfo`, whether the
//! `Cf-Access-Jwt-Assertion` and `Authorization` headers were present (never
//! their values), a caller id for the Access token that let a request in, why
//! Access refused a request (a fixed word), the `User-Agent`, the status
//! and how the call ended (`is_error`, the tool's error code, the JSON-RPC
//! error code). The caller id is a short keyed hash of the token's email,
//! with a key kept in the gateway's folder: one person has one id in every
//! line of an install, and the address is not in the log. The address is
//! logged beside it only when the operator sets
//! [`crate::GATEWAY_LOG_EMAIL_VAR`]. Message bodies, tokens and header values
//! of the auth headers are never logged.

use std::path::Path;

use axum::http::{HeaderMap, Method, StatusCode};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::client::identity::{
    fresh_seed, make_private_dir, refuse_loose_permissions, write_private,
};
use crate::client::ClientError;
use crate::signed::{hex_decode, hex_encode};

/// The file in the gateway's folder holding the key of the caller ids: 64 hex
/// digits, mode 0600. It is not a key folder, so it takes no name's slot.
const CALLER_KEY_FILE: &str = "caller-id.key";

/// The hex digits of a caller id: 48 bits of the keyed hash.
const CALLER_ID_DIGITS: usize = 12;

/// How the log names the callers of one gateway.
pub(super) struct Callers {
    key: [u8; 32],
    email_logged: bool,
}

impl Callers {
    /// The caller naming of the gateway whose folder is `dir`, creating its
    /// key on first use. `email_logged` asks for the address beside the id.
    ///
    /// # Errors
    ///
    /// [`ClientError::Storage`] when the key file cannot be read or written,
    /// is not 64 hex digits, or is open to other users.
    pub(super) fn load(dir: &Path, email_logged: bool) -> Result<Self, ClientError> {
        make_private_dir(dir)?;
        let path = dir.join(CALLER_KEY_FILE);
        let key = match std::fs::read_to_string(&path) {
            Ok(text) => {
                refuse_loose_permissions(&path)?;
                hex_decode::<32>(text.trim())
                    .map_err(|e| ClientError::Storage(format!("{}: {e}", path.display())))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = fresh_seed()?;
                write_private(&path, format!("{}\n", hex_encode(&key)).as_bytes())?;
                key
            }
            Err(e) => return Err(ClientError::Storage(format!("{}: {e}", path.display()))),
        };
        Ok(Self { key, email_logged })
    }

    /// The id of the person with `email`: the first [`CALLER_ID_DIGITS`] hex
    /// digits of SHA-256 over the key and the lower-cased address. A token
    /// with no email, a service token, has none.
    fn id(&self, email: Option<&str>) -> String {
        let Some(email) = email else {
            return "-".to_string();
        };
        let mut hash = Sha256::new();
        hash.update(self.key);
        hash.update(email.to_ascii_lowercase().as_bytes());
        let digits = hex_encode(&hash.finalize());
        digits[..CALLER_ID_DIGITS].to_string()
    }
}

/// The longest a logged value is, in characters.
const MAX_VALUE: usize = 128;

/// What one log line records about a request.
#[derive(Default)]
pub(super) struct Line {
    pub(super) rpc_method: Option<String>,
    pub(super) tool: Option<String>,
    pub(super) agent: Option<String>,
    pub(super) client_name: Option<String>,
    pub(super) client_version: Option<String>,
    pub(super) protocol: Option<String>,
    /// The email claim of the Access token that let the request in. It is
    /// logged only as a [`Callers`] id, and as itself when the operator asks.
    pub(super) email: Option<String>,
    /// A fixed word for why Access refused the request.
    pub(super) denied: Option<&'static str>,
    /// For `tools/call`: whether the result was `isError`.
    pub(super) is_error: Option<bool>,
    /// The `error` code of an `isError` result, never its message.
    pub(super) tool_error: Option<String>,
    /// The JSON-RPC error code of an error reply.
    pub(super) rpc_error: Option<i64>,
}

impl Line {
    /// Note how a reply ended, without its body.
    pub(super) fn note_outcome(&mut self, reply: &Value) {
        self.rpc_error = reply
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_i64);
        if self.tool.is_none() {
            return;
        }
        let Some(result) = reply.get("result") else {
            return;
        };
        let is_error = result.get("isError").and_then(Value::as_bool) == Some(true);
        self.is_error = Some(is_error);
        if is_error {
            self.tool_error = result
                .get("content")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
                .and_then(|t| serde_json::from_str::<Value>(t).ok())
                .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string));
        }
    }
}

/// A header's text, when it is there and is text.
pub(super) fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// `value` made safe for one log line: escaped, and cut at [`MAX_VALUE`]
/// characters. A missing value is `-`.
pub(super) fn field(value: Option<&str>) -> String {
    let Some(value) = value else {
        return "-".to_string();
    };
    let cut: String = value.chars().take(MAX_VALUE).collect();
    let escaped = cut.escape_debug().to_string();
    if value.chars().count() > MAX_VALUE {
        format!("{escaped}...")
    } else {
        escaped
    }
}

/// Log the line for one request.
pub(super) fn emit(
    method: &Method,
    headers: &HeaderMap,
    line: &Line,
    callers: &Callers,
    status: StatusCode,
) {
    let text = |v: &Option<String>| field(v.as_deref());
    let email = callers.email_logged.then(|| field(line.email.as_deref()));
    tracing::info!(
        http = %method,
        rpc = %text(&line.rpc_method),
        tool = %text(&line.tool),
        agent = %text(&line.agent),
        client_name = %text(&line.client_name),
        client_version = %text(&line.client_version),
        protocol = %text(&line.protocol),
        is_error = %line
            .is_error
            .map_or_else(|| "-".to_string(), |b| b.to_string()),
        tool_error = %text(&line.tool_error),
        rpc_error = %line
            .rpc_error
            .map_or_else(|| "-".to_string(), |c| c.to_string()),
        cf_access_jwt = headers.contains_key("cf-access-jwt-assertion"),
        authorization = headers.contains_key(axum::http::header::AUTHORIZATION),
        caller = %callers.id(line.email.as_deref()),
        email = email.as_deref().map(tracing::field::display),
        denied = %line.denied.unwrap_or("-"),
        user_agent = %field(header(headers, "user-agent").as_deref()),
        status = status.as_u16(),
        "gateway request"
    );
}
