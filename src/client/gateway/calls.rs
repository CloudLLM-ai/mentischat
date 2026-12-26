//! Tool calls through the gateway: which name a call acts as, binding that
//! name's key, and the rules that make the gateway safer than a local client:
//! the forced harness fields, the wait cap, and no secure rooms.

use std::time::Duration;

use serde_json::{json, Value};
use tokio::time::Instant;

use super::instructions::{missing_name_hint, refused_name_hint};
use super::names::{Entry, Slot};
use super::request::acting_name;
use super::{voice_harness, Gateway, MAX_WAIT_MS};
use crate::client::handler::{bind, call_bound, forward, tool_result, Session};
use crate::client::has_identity;

/// Error codes that mean the name cannot be used; the gateway adds a hint
/// telling the agent to ask the user instead of picking another name.
const NAME_REFUSALS: [&str; 5] = [
    "name_taken",
    "name_in_use",
    "already_registered",
    "register_first",
    "name_limit",
];

/// How often a waiting `check_inbox` looks again; the most a waiter's first
/// message is late by.
const POLL_EVERY: Duration = Duration::from_millis(150);

/// Whether a `check_inbox` or waiting `send_message` result carries messages,
/// one-time skip/malformed counts, or warnings.
fn has_mail(result: &Value) -> bool {
    let page = result["content"][0]["text"]
        .as_str()
        .and_then(|t| serde_json::from_str::<Value>(t).ok());
    page.is_some_and(|p| {
        p["messages"].as_array().is_some_and(|m| !m.is_empty())
            || p["skipped"].as_u64().is_some_and(|n| n > 0)
            || p["malformed"].as_u64().is_some_and(|n| n > 0)
            || p["warnings"].as_array().is_some_and(|w| !w.is_empty())
    })
}

/// A `check_inbox` page's deferred acknowledgement: the cumulative id to
/// acknowledge once the live request has taken the page, and the name's gate,
/// held until then so the next call as the name waits for the ack.
pub(super) struct Ticket {
    entry: std::sync::Arc<Entry>,
    up_to: u64,
    _gate: tokio::sync::OwnedMutexGuard<()>,
}

impl Gateway {
    /// Run one tool call. A `check_inbox` that pulled mail also returns the
    /// [`Ticket`] of its deferred acknowledgement: the caller confirms it
    /// with [`Gateway::confirm`] once the result has been taken, or drops it
    /// (leaving the mail unacknowledged at the daemon) when it was not.
    pub(super) async fn call_ticketed(
        &self,
        tool: &str,
        args: &Value,
        user_agent: Option<&str>,
    ) -> (Value, Option<Ticket>) {
        let args = prepared(args);
        if let Some(refusal) = secure_refusal(tool, &args) {
            return (refusal, None);
        }
        let (result, ticket) = match tool {
            "register" => (self.register(args.clone(), user_agent).await, None),
            // The one tool that takes no acting agent: the daemon's public
            // roster, forwarded as an unbound proxy forwards it. (`list_rooms`
            // shows an agent the private rooms it may see, so it acts as one.)
            "list_agents" => (forward(self.home.daemon(), tool, &args).await, None),
            _ => self.act(tool, &args, user_agent).await,
        };
        (self.with_hint(result, acting_name(&args)), ticket)
    }

    /// Acknowledge the mail a [`Ticket`] covers, then release the name's gate.
    /// The slot is locked only for the ack itself.
    pub(super) async fn confirm(&self, ticket: Ticket) {
        let Ticket {
            entry,
            up_to,
            _gate,
        } = ticket;
        let mut slot = entry.slot.lock().await;
        if let Slot::Bound(bound) = &mut *slot {
            bound.confirm_deferred_ack(up_to).await;
        }
    }

    /// Keep the mail a `check_inbox`, or a `send_message` with `wait_ms`,
    /// pulled for a caller that hung up, so the name's next `check_inbox`
    /// hands it over. (A `send_message` is not sent again: only the replies
    /// it pulled are kept.) Anything else has nothing to keep.
    pub(super) async fn park_undelivered(&self, tool: &str, args: &Value, result: &Value) {
        if !matches!(tool, "check_inbox" | "send_message")
            || result["isError"] == true
            || !has_mail(result)
        {
            return;
        }
        let body = result["content"][0]["text"]
            .as_str()
            .and_then(|t| serde_json::from_str::<Value>(t).ok());
        let (Some(mut body), Some(name)) = (body, acting_name(args)) else {
            return;
        };
        let page = if tool == "send_message" {
            let mut page = json!({
                "agent": name,
                "messages": body["messages"].take(),
                "remaining": body["remaining"].take(),
            });
            for counter in ["skipped", "malformed"] {
                if let Some(n) = body.get(counter).and_then(Value::as_u64).filter(|&n| n > 0) {
                    page[counter] = json!(n);
                }
            }
            if let Some(Value::Array(warnings)) = body.get_mut("warnings").map(Value::take) {
                if !warnings.is_empty() {
                    page["warnings"] = Value::Array(warnings);
                }
            }
            page
        } else {
            body
        };
        let Some(entry) = self.names.get(name) else {
            return;
        };
        let mut slot = entry.slot.lock().await;
        if let Slot::Bound(bound) = &mut *slot {
            bound.park_page(page);
        }
    }

    /// `register`: bind the name (or refresh a bound one), as the proxy does
    /// for a harness, after setting the fields the caller may not choose.
    async fn register(&self, mut args: Value, user_agent: Option<&str>) -> Value {
        set_harness(&mut args, user_agent);
        let Some(name) = acting_name(&args).map(str::to_string) else {
            // No usable name: the daemon refuses it, and no folder is made.
            return forward(self.home.daemon(), "register", &args).await;
        };
        loop {
            let entry = self.names.get_or_insert(&name);
            let mut slot = entry.slot.lock().await;
            match &mut *slot {
                Slot::Retired => continue,
                Slot::Bound(bound) => {
                    // A name already bound is not bound twice; registering it
                    // again signs a reclaim, which refreshes its details.
                    args["reclaim"] = json!(true);
                    let (next, result) = call_bound(bound, &self.policy, "register", &args).await;
                    return self.settle(&entry, &mut slot, next, result);
                }
                Slot::Vacant => {
                    if let Some(refusal) = self.name_limit(&name) {
                        self.retire(&entry, &mut slot);
                        return refusal;
                    }
                    return self.bind_vacant(&entry, &mut slot, &args).await;
                }
            }
        }
    }

    /// Any other tool: run it as the name in its `agent` or `from` argument.
    ///
    /// A `check_inbox` that waits does not hold its name's lock while it
    /// waits (that would queue a `send_message` as the same name behind it for
    /// up to [`MAX_WAIT_MS`]): it checks without waiting, lets go of the lock,
    /// and checks again every [`POLL_EVERY`] until mail comes or the wait is
    /// over.
    async fn act(
        &self,
        tool: &str,
        args: &Value,
        user_agent: Option<&str>,
    ) -> (Value, Option<Ticket>) {
        // Equivalent mutant (`>` -> `>=`): `wait == 0` runs `act_once` once
        // with `wait_ms = 0`, then `left.is_zero()` is true and returns immediately.
        let wait = args
            .get("wait_ms")
            .and_then(crate::tools::uint)
            .filter(|ms| *ms > 0);
        let (true, Some(wait)) = (tool == "check_inbox", wait) else {
            return self.act_once(tool, args, user_agent).await;
        };
        let deadline = Instant::now() + Duration::from_millis(wait);
        let mut now_args = args.clone();
        now_args["wait_ms"] = json!(0);
        loop {
            let (result, ticket) = self.act_once(tool, &now_args, user_agent).await;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || result["isError"] == true || has_mail(&result) {
                return (result, ticket);
            }
            tokio::time::sleep(left.min(POLL_EVERY)).await;
        }
    }

    /// One call as a name, holding the name's lock for the call alone.
    async fn act_once(
        &self,
        tool: &str,
        args: &Value,
        user_agent: Option<&str>,
    ) -> (Value, Option<Ticket>) {
        let Some(name) = acting_name(args).map(str::to_string) else {
            let hint = missing_name_hint(&self.held());
            return (
                tool_result(
                    &json!({
                        "error": "agent_required",
                        "message": "name the agent this call acts as in its agent argument (from for send_message)",
                        "hint": hint,
                    }),
                    true,
                ),
                None,
            );
        };
        loop {
            let entry = match self.names.get(&name) {
                Some(entry) => entry,
                None if has_identity(self.home.dir(), &name) => self.names.get_or_insert(&name),
                None => {
                    return (
                        tool_result(
                            &json!({
                                "error": "register_first",
                                "message": format!("{name} is not bound on this gateway: call register with the name first"),
                            }),
                            true,
                        ),
                        None,
                    )
                }
            };
            // The gate first, then the slot (see `Entry::gate`).
            let gate = entry.gate.clone().lock_owned().await;
            let mut slot = entry.slot.lock().await;
            if matches!(*slot, Slot::Retired) {
                continue;
            }
            if matches!(*slot, Slot::Vacant) {
                // A name whose key this gateway holds but that is not in
                // memory (after a restart): the caller
                // carries on without registering, so take the name back
                // with a signed reclaim.
                let mut reclaim = json!({ "agent": name, "reclaim": true });
                set_harness(&mut reclaim, user_agent);
                let bound = self.bind_vacant(&entry, &mut slot, &reclaim).await;
                if bound["isError"] == true {
                    // The daemon refused the reclaim: the name is registered
                    // with a different key (another client took it).
                    return (
                        add_hint(bound, &refused_name_hint(&name, &self.held())),
                        None,
                    );
                }
            }
            let Slot::Bound(bound) = &mut *slot else {
                continue;
            };
            if tool == "join_room" {
                if let Some(room) = args.get("room").and_then(Value::as_str) {
                    if bound.secure_invite_waiting(room).await {
                        return (secure_refused(), None);
                    }
                }
            }
            let (next, result) = call_bound(bound, &self.policy, tool, args).await;
            let pending = bound
                .take_pending_ack()
                .filter(|_| matches!(tool, "check_inbox" | "send_message"));
            let result = self.settle(&entry, &mut slot, next, result);
            // The gate stays held with the ticket until the ack is confirmed.
            let ticket = pending.map(|up_to| Ticket {
                entry: entry.clone(),
                up_to,
                _gate: gate,
            });
            return (result, ticket);
        }
    }

    /// Bind the vacant `entry` with `register` arguments, filling the slot on
    /// success and retiring the entry on failure.
    async fn bind_vacant(
        &self,
        entry: &std::sync::Arc<Entry>,
        slot: &mut tokio::sync::MutexGuard<'_, Slot>,
        args: &Value,
    ) -> Value {
        let (next, result) = bind(&self.home, args).await;
        match next {
            Some(Session::Bound(mut bound)) => {
                bound.defer_acks();
                **slot = Slot::Bound(bound);
            }
            _ => self.retire(entry, slot),
        }
        result
    }

    /// Take `entry` out of the table.
    fn retire(&self, entry: &std::sync::Arc<Entry>, slot: &mut tokio::sync::MutexGuard<'_, Slot>) {
        **slot = Slot::Retired;
        self.names.remove(entry);
    }

    /// Delete `name`'s key folder: a deregistered name is given up, so it no
    /// longer counts against `--max-names` or gets bound on first use. The
    /// daemon keeps the name held for a while, so it is not free to take at
    /// once. The caller has already retired the entry, which dropped the
    /// folder's session lock.
    fn forget_key(&self, name: &str) {
        let folder = self.home.dir().join(name.to_ascii_lowercase());
        if has_identity(self.home.dir(), name) {
            if let Err(e) = std::fs::remove_dir_all(&folder) {
                tracing::warn!(name = %name, error = %e, "could not delete a deregistered name's key folder");
            }
        }
    }

    /// After a call as a bound name: if it returned the proxy to unbound (the
    /// name was deregistered), the name leaves the table, its lock drops and
    /// its key folder is deleted.
    fn settle(
        &self,
        entry: &std::sync::Arc<Entry>,
        slot: &mut tokio::sync::MutexGuard<'_, Slot>,
        next: Option<Session>,
        result: Value,
    ) -> Value {
        if next.is_some() {
            self.retire(entry, slot);
            self.forget_key(&entry.name);
        }
        result
    }

    /// The refusal for a new name when the folder already holds the most
    /// names allowed, listing the names so the agent can use one.
    fn name_limit(&self, name: &str) -> Option<Value> {
        // The name being registered may already show in the list, as an
        // entry that is mid-bind: it does not count against itself.
        let held: Vec<String> = self
            .held()
            .into_iter()
            .filter(|n| !n.eq_ignore_ascii_case(name))
            .collect();
        if has_identity(self.home.dir(), name) || held.len() < self.max_names {
            return None;
        }
        Some(tool_result(
            &json!({
                "error": "name_limit",
                "message": format!(
                    "this gateway holds {} names, the most it keeps; use one of them instead of {name}",
                    held.len()
                ),
                "names": held,
            }),
            true,
        ))
    }

    /// Add the hint to a name refusal.
    fn with_hint(&self, result: Value, name: Option<&str>) -> Value {
        let refused = result["content"][0]["text"]
            .as_str()
            .and_then(|t| serde_json::from_str::<Value>(t).ok())
            .and_then(|body| body["error"].as_str().map(str::to_string))
            .is_some_and(|code| NAME_REFUSALS.contains(&code.as_str()));
        if result["isError"] != true || !refused {
            return result;
        }
        let hint = refused_name_hint(name.unwrap_or("you asked for"), &self.held());
        add_hint(result, &hint)
    }
}

/// `result`, an error, with `hint` added to its JSON body unless it has one.
fn add_hint(mut result: Value, hint: &str) -> Value {
    let Some(mut body) = result["content"][0]["text"]
        .as_str()
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
    else {
        return result;
    };
    if body.get("hint").is_none() {
        body["hint"] = json!(hint);
        result["content"][0]["text"] = json!(body.to_string());
    }
    result
}

/// Record the app on `args` (a `register` or a reclaim): the harness name
/// comes from the request's `User-Agent`, and the harness version is the
/// empty string, which clears one an earlier registration stored. Whatever
/// the caller sent for either is replaced.
fn set_harness(args: &mut Value, user_agent: Option<&str>) {
    args["harness_name"] = json!(voice_harness(user_agent));
    args["harness_version"] = json!("");
}

/// `args` as an object with the wait capped, so a caller cannot park a call
/// (and its name's lock) for the daemon's full 30 seconds.
fn prepared(args: &Value) -> Value {
    let mut args = if args.is_object() {
        args.clone()
    } else {
        json!({})
    };
    let capped = args
        .get("wait_ms")
        .and_then(crate::tools::uint)
        .map(|ms| ms.min(MAX_WAIT_MS));
    if let Some(ms) = capped {
        args["wait_ms"] = json!(ms);
    }
    args
}

/// The refusal for a call that would make or enter an end-to-end encrypted
/// room: over HTTP its plaintext would pass through the tunnel and the
/// provider.
fn secure_refusal(tool: &str, args: &Value) -> Option<Value> {
    let secure = match args.get("secure") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "true",
        _ => false,
    };
    (tool == "create_room" && secure).then(secure_refused)
}

fn secure_refused() -> Value {
    tool_result(
        &json!({
            "error": "secure_rooms_unavailable",
            "message": "end-to-end encrypted rooms are not available through the gateway: their messages would pass through the tunnel and the app's servers",
        }),
        true,
    )
}
