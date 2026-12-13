//! Decoding of one gateway request body: the JSON-RPC envelope and, for a
//! tool call, the tool, its arguments and the agent it acts as.
//!
//! The body comes from the network, so [`decode`] checks only the shape the
//! gateway relies on and leaves the content of `params` to the handlers.

use serde_json::Value;

use crate::names::AgentName;

/// Largest request body the gateway reads, in bytes.
pub const MAX_BODY: usize = 1 << 20;

/// Why a body is not a request the gateway can answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Malformed {
    /// Not JSON: JSON-RPC error `-32700`.
    NotJson,
    /// JSON, but not an object with a string `method`: JSON-RPC error
    /// `-32600`.
    NotARequest,
}

impl Malformed {
    /// The JSON-RPC error code for this refusal.
    pub fn code(self) -> i64 {
        match self {
            Self::NotJson => -32700,
            Self::NotARequest => -32600,
        }
    }

    /// The JSON-RPC error message for this refusal.
    pub fn message(self) -> &'static str {
        match self {
            Self::NotJson => "parse error",
            Self::NotARequest => "invalid request",
        }
    }
}

/// One decoded JSON-RPC request or notification.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// The request's `id`, echoed on the reply. `None` for a notification,
    /// which has no reply.
    pub id: Option<Value>,
    /// The JSON-RPC method.
    pub method: String,
    /// The request's `params`, `null` when it has none.
    pub params: Value,
}

/// A `tools/call` request: the tool and its arguments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolCall<'a> {
    /// The tool's name.
    pub tool: &'a str,
    /// The call's `arguments` object, or `null` when it has none.
    pub args: &'a Value,
}

/// Decode a request body.
///
/// # Errors
///
/// [`Malformed::NotJson`] for text that is not JSON, and
/// [`Malformed::NotARequest`] for JSON that is not an object with a string
/// `method` (a batch array, a reply, a bare value).
///
/// # Examples
///
/// ```
/// use mentischat::client::gateway::{decode, Malformed};
///
/// let request = decode(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#).unwrap();
/// assert_eq!(request.method, "ping");
/// assert!(request.id.is_some());
/// assert_eq!(decode(b"[]"), Err(Malformed::NotARequest));
/// assert_eq!(decode(b"{"), Err(Malformed::NotJson));
/// ```
pub fn decode(body: &[u8]) -> Result<Request, Malformed> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Err(Malformed::NotJson);
    };
    let Value::Object(mut object) = value else {
        return Err(Malformed::NotARequest);
    };
    let Some(Value::String(method)) = object.remove("method") else {
        return Err(Malformed::NotARequest);
    };
    Ok(Request {
        id: object.remove("id"),
        method,
        params: object.remove("params").unwrap_or(Value::Null),
    })
}

impl Request {
    /// The tool call this request makes, when it is a `tools/call` with a
    /// string tool name.
    pub fn tool_call(&self) -> Option<ToolCall<'_>> {
        if self.method != "tools/call" {
            return None;
        }
        let tool = self.params.get("name")?.as_str()?;
        let args = self.params.get("arguments").unwrap_or(&Value::Null);
        Some(ToolCall { tool, args })
    }

    /// The `clientInfo.name` an `initialize` request carries.
    pub fn client_name(&self) -> Option<&str> {
        if self.method != "initialize" {
            return None;
        }
        self.params.get("clientInfo")?.get("name")?.as_str()
    }
}

/// The agent a tool call acts as: its `agent` argument, or `from` for a send,
/// when that is a valid agent name.
///
/// # Examples
///
/// ```
/// use mentischat::client::gateway::acting_name;
/// use serde_json::json;
///
/// assert_eq!(acting_name(&json!({ "agent": "Vega" })), Some("Vega"));
/// assert_eq!(acting_name(&json!({ "from": "Vega", "to": "Orion" })), Some("Vega"));
/// assert_eq!(acting_name(&json!({ "agent": "not a name" })), None);
/// assert_eq!(acting_name(&json!(null)), None);
/// ```
pub fn acting_name(args: &Value) -> Option<&str> {
    ["agent", "from"].iter().find_map(|key| {
        args.get(*key)
            .and_then(Value::as_str)
            .filter(|name| AgentName::parse(name).is_ok())
    })
}
