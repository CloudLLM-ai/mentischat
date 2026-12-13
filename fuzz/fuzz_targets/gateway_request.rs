//! The HTTP gateway's request body: `gateway::decode` against a reference
//! reading of JSON-RPC. Text that is not JSON is `NotJson`; JSON that is not
//! an object with a string `method` is `NotARequest`; anything else decodes
//! with its `id` (absent for a notification), `method` and `params` intact.
//! A tool call is found only on `tools/call` with a string `params.name`, and
//! the agent a call acts as is its `agent` argument (or `from`) only when that
//! is a valid agent name.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mentischat::client::gateway::{acting_name, decode, Malformed};
use mentischat::names::AgentName;
use serde_json::Value;

fuzz_target!(|data: &[u8]| {
    let parsed: Option<Value> = serde_json::from_slice(data).ok();
    let decoded = decode(data);
    let object = parsed.as_ref().and_then(Value::as_object);
    let method = object.and_then(|o| o.get("method")).and_then(Value::as_str);

    match decoded {
        Err(Malformed::NotJson) => assert!(parsed.is_none(), "valid JSON read as not JSON"),
        Err(Malformed::NotARequest) => {
            assert!(parsed.is_some(), "invalid JSON read as not a request");
            assert!(method.is_none(), "a request with a method was refused");
        }
        Ok(request) => {
            let object = object.expect("only a JSON object is a request");
            assert_eq!(Some(request.method.as_str()), method);
            assert_eq!(request.id.as_ref(), object.get("id"));
            assert_eq!(
                request.params,
                object.get("params").cloned().unwrap_or(Value::Null)
            );
            let name = request.params.get("name").and_then(Value::as_str);
            match request.tool_call() {
                Some(call) => {
                    assert_eq!(request.method, "tools/call");
                    assert_eq!(Some(call.tool), name);
                    if let Some(agent) = acting_name(call.args) {
                        assert!(AgentName::parse(agent).is_ok(), "an invalid name was used");
                        let named = |key: &str| call.args.get(key).and_then(Value::as_str);
                        assert!(named("agent") == Some(agent) || named("from") == Some(agent));
                        if let Some(first) = named("agent").filter(|a| AgentName::parse(a).is_ok()) {
                            assert_eq!(agent, first, "agent wins over from");
                        }
                    }
                }
                None => assert!(request.method != "tools/call" || name.is_none()),
            }
        }
    }
    for err in [Malformed::NotJson, Malformed::NotARequest] {
        assert!(err.code() == -32700 || err.code() == -32600);
    }
});
