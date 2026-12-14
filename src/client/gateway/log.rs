//! The gateway's request log: one line per request on stderr.
//!
//! A line records the HTTP method, the JSON-RPC method, the tool, the agent
//! the call acts as, the app's `clientInfo`, whether the
//! `Cf-Access-Jwt-Assertion` and `Authorization` headers were present (never
//! their values), the email of the Access token that let a request in, why
//! Access refused a request (a fixed word), the `User-Agent`, the status
//! and how the call ended (`is_error`, the tool's error code, the JSON-RPC
//! error code). Message bodies, tokens and header values of the auth headers
//! are never logged.

use axum::http::{HeaderMap, Method, StatusCode};
use serde_json::Value;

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
    /// The email claim of the Access token that let the request in.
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

/// Write the line for one request to stderr.
pub(super) fn emit(method: &Method, headers: &HeaderMap, line: &Line, status: StatusCode) {
    let text = |v: &Option<String>| field(v.as_deref());
    eprintln!(
        "{time} http={method} rpc={rpc} tool={tool} agent={agent} client_name={client_name} client_version={client_version} protocol={protocol} \
         is_error={is_error} tool_error={tool_error} rpc_error={rpc_error} \
         cf_access_jwt={jwt} authorization={auth} email={email} denied={denied} user_agent={ua} status={status}",
        time = crate::bus::now_rfc3339(),
        rpc = text(&line.rpc_method),
        tool = text(&line.tool),
        agent = text(&line.agent),
        client_name = text(&line.client_name),
        client_version = text(&line.client_version),
        protocol = text(&line.protocol),
        is_error = line
            .is_error
            .map_or_else(|| "-".to_string(), |b| b.to_string()),
        tool_error = text(&line.tool_error),
        rpc_error = line
            .rpc_error
            .map_or_else(|| "-".to_string(), |c| c.to_string()),
        jwt = headers.contains_key("cf-access-jwt-assertion"),
        auth = headers.contains_key(axum::http::header::AUTHORIZATION),
        email = text(&line.email),
        denied = line.denied.unwrap_or("-"),
        ua = field(header(headers, "user-agent").as_deref()),
        status = status.as_u16(),
    );
}
