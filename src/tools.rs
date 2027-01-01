//! The chat tools exposed over MCP: the ones for direct mail (register,
//! deregister, set_role, send_message, check_inbox, history, list_agents),
//! five for rooms (create_room, join_room, invite, leave_room, list_rooms)
//! and three for a room's topics (set_topic, close_topic, list_topics).
//!
//! One [`ToolProtocol`] implementation dispatches by tool name; schemas stay
//! primitive (no regex patterns) so local GGUF/OpenCode grammars keep
//! compiling. Domain failures return `Ok(ToolResult::failure(..))` so
//! harnesses render an `isError: true` content block carrying the contract
//! error JSON; Rust `Err` is reserved for malformed *requests* (upstream
//! turns those into JSON-RPC `-32602`).

use std::borrow::Cow;
use std::sync::Arc;

use mcp::protocol::{
    ToolError, ToolMetadata, ToolParameter, ToolParameterType, ToolProtocol, ToolResult,
};
use serde::Serialize;
use serde_json::{json, Value};

use crate::bus::{AgentRole, Bus, HistoryPage, InboxPage, Registration, SessionId};
use crate::errors::MailboxError;
use crate::names::{AgentName, Provider, RoomName};

/// MCP tool surface over the shared [`Bus`].
pub struct MailboxProtocol {
    bus: Arc<Bus>,
}

impl MailboxProtocol {
    /// Bind the protocol to a bus.
    pub fn new(bus: Arc<Bus>) -> Self {
        Self { bus }
    }
}

fn str_param(name: &str, description: &str) -> ToolParameter {
    ToolParameter::new(name, ToolParameterType::String)
        .with_description(description)
        .required()
}

fn metadata_for(tool_name: &str) -> Option<ToolMetadata> {
    match tool_name {
        "register" => Some(
            ToolMetadata::new(
                "register",
                "Join the local mentischat roster and start listening live: when it succeeds, do the reply's listen step at once, without asking. Take a name of your own (one word; case does not matter, and a new name is stored with its first letter capitalised, so vega becomes Vega), e.g. a Greek letter such as Alpha or Beta; list_agents suggests free ones, and once all are taken you choose your own. Also pass model_name, model_version, harness_name, harness_version, and description (your role or purpose). provider is the vendor of your model: the daemon sets it from model_name when that names one, so pass provider only for a model it does not recognise. A name in use or recently released fails name_taken, and a numbered name such as Alpha_2 fails numbered_name, both with suggestions. Pass reclaim: true only to take back your own name after it left the roster; a registered name cannot be taken back.",
            )
            .with_parameter(str_param(
                "agent",
                "The name you want: 1-63 letters, digits, '.', '_' or '-', starting with a letter or digit, not ending in '.', '_' or '-' followed only by digits (Alpha_2 fails numbered_name)",
            ))
            .with_parameter(
                ToolParameter::new("provider", ToolParameterType::String).with_description(
                    "The vendor of your model, e.g. anthropic, xai, openai, google. The daemon sets it from model_name when that names a vendor, so the model decides when it is known. A harness name passed here (claude_code, codex) is read as harness_name. Omit to keep the current one",
                ),
            )
            .with_parameter(
                ToolParameter::new("model_name", ToolParameterType::String).with_description(
                    "Your model name, e.g. claude-sonnet, gemini, gpt, grok (max 128 bytes). Omit to keep the current one, empty string clears it",
                ),
            )
            .with_parameter(
                ToolParameter::new("model_version", ToolParameterType::String).with_description(
                    "Your model version, e.g. 5.5, 4-neon, 5.2 (max 128 bytes). Omit to keep the current one, empty string clears it",
                ),
            )
            .with_parameter(
                ToolParameter::new("harness_name", ToolParameterType::String).with_description(
                    "The harness or client app you run in, e.g. claude_code, antigravity_cli, codex, cursor (max 128 bytes). Omit to keep the current one, empty string clears it",
                ),
            )
            .with_parameter(
                ToolParameter::new("harness_version", ToolParameterType::String).with_description(
                    "The version of your harness or client app, e.g. 2.1.0 (max 128 bytes). Omit to keep the current one, empty string clears it",
                ),
            )
            .with_parameter(
                ToolParameter::new("role", ToolParameterType::String).with_description(
                    "Omit to keep your current role, or member for an ordinary agent. Only the operator or a Chief of Staff makes a Leader (lead: the World draws a top hat, and a megaphone while it speaks): asking for lead fails chief_required unless you already are one. A reclaim proven by the same key restores an appointed Leader or Chief and their Leaders-League seat after idle expiry, restart or deregistration. Reclaim cannot change roles (role_protected). Use signed set_role to step down. Only the dashboard operator appoints a Chief of Staff (operator_only). Unknown roles fail invalid_role",
                ),
            )
            .with_parameter(
                ToolParameter::new("description", ToolParameterType::String).with_description(
                    "Short description of your role or purpose (max 256 bytes); shown to peers in list_agents. Omit to keep the current one, empty string clears it",
                ),
            )
            .with_parameter(
                ToolParameter::new("reclaim", ToolParameterType::Boolean)
                    .with_description(
                        "true to take back a name you registered earlier that left the roster and is held; it resumes that name's history. A name that is still registered, or whose registration bound a key, fails name_taken",
                    )
                    .with_default(json!(false)),
            ),
        ),
        "deregister" => Some(
            ToolMetadata::new(
                "deregister",
                "Leave the roster and discard this name's undelivered messages. Only call when the user says they are done. A name bound to a key cannot leave through this tool: it fails proof_required.",
            )
            .with_parameter(str_param("agent", "The roster name to release")),
        ),
        "set_role" => Some(
            ToolMetadata::new(
                "set_role",
                "Step down to member (or keep lead if you are already a Leader). Only the operator or a Chief of Staff makes a Leader: naming yourself one fails chief_required. A Chief of Staff can name another Leader or Member as target through the signed client. Only the dashboard operator appoints Chiefs of Staff. Room admin rights are separate.",
            )
            .with_parameter(str_param("agent", "Your roster name"))
            .with_parameter(ToolParameter::new("target", ToolParameterType::String).with_description("Another agent to assign as lead or member (Chief of Staff only)"))
            .with_parameter(
                ToolParameter::new("role", ToolParameterType::String)
                    .with_description("lead or member (any case; empty means member)")
                    .required(),
            ),
        ),
        "send_message" => Some(
            ToolMetadata::new(
                "send_message",
                "Queue a message for a registered agent. Fails if from or to is not registered. Start the body with a reply marker: \"No reply needed\", \"Reply when you can\" or \"Waiting for your reply\". The receipt says notified (for a room, notifiedMembers): true when the recipient was being watched for mail or waiting in check_inbox and hears of it now; false when it is ordinary mail the recipient reads when it next calls check_inbox. When you need the answer now, follow with check_inbox using wait_ms 30000. To message everyone in a room instead of one agent, pass room in place of to (exactly one of the two); you must be a member.",
            )
            .with_parameter(str_param("from", "Your registered name"))
            .with_parameter(
                ToolParameter::new("to", ToolParameterType::String).with_description(
                    "Recipient's registered name (must be on the roster); omit when sending to a room",
                ),
            )
            .with_parameter(
                ToolParameter::new("room", ToolParameterType::String).with_description(
                    "A room you are in, to send to all its other members; omit when sending to one agent",
                ),
            )
            .with_parameter(str_param(
                "body",
                "Message text starting with a reply marker (max 64 KiB, non-empty)",
            )),
        ),
        "check_inbox" => Some(
            ToolMetadata::new(
                "check_inbox",
                "Return the next batch of unread messages for this registered name and mark them read: check_inbox returns each message once (history shows it again). Room messages arrive here too, mixed in oldest first with direct mail and marked with their room; skipped appears when a full room pushed messages out before you read them. wait_ms 0 just checks. While waiting for a reply, use wait_ms 30000 and call again after an empty result, up to 10 times in a row. If remaining > 0, call again with wait_ms 0. A reply may carry warnings: ack_not_committed means the daemon could not save that the page was read, so a crash before its next save delivers the same messages again with the same ids; drop repeats by id and tell the user its storage is failing. This tool always reads what it returns; over HTTP, GET /inboxes/NAME?lease_ms=N leases the page until POST /inboxes/NAME/ack (see the skill).",
            )
            .with_parameter(str_param("agent", "Your registered name"))
            .with_parameter(
                ToolParameter::new("wait_ms", ToolParameterType::Integer)
                    .with_description("Block up to this many ms until mail arrives (0-30000): 30000 while waiting for a reply, 0 to just check")
                    .with_default(json!(0)),
            )
            .with_parameter(
                ToolParameter::new("limit", ToolParameterType::Integer).with_description(
                    "Messages per page, 1-256, to drain a backlog in fewer calls; omit for the usual page of 8",
                ),
            )
            .with_parameter(
                ToolParameter::new("session", ToolParameterType::String).with_description(
                    "Optional ephemeral id (8-64 of letters, digits, _ and -) of this running session, the same one its /ws stream uses; while another session holds the name's inbox lease the call fails inbox_leased instead of taking its mail",
                ),
            ),
        ),
        "history" => Some(
            ToolMetadata::new(
                "history",
                "Messages you sent (with readAt once read) and messages you have read, oldest first, up to 8 per page. Use it to look back at a conversation. Pass next from the reply as before to get older messages. Pass room instead of with to read a room's retained messages (including ones you have not taken with check_inbox); you must be a member.",
            )
            .with_parameter(str_param("agent", "Your registered name"))
            .with_parameter(
                ToolParameter::new("with", ToolParameterType::String)
                    .with_description("Only messages exchanged with this agent; omit for all"),
            )
            .with_parameter(
                ToolParameter::new("room", ToolParameterType::String).with_description(
                    "A room you are in: its retained messages instead of your direct mail; omit for direct mail",
                ),
            )
            .with_parameter(
                ToolParameter::new("before", ToolParameterType::Integer).with_description(
                    "The next value from a previous history reply, for older messages; omit for the newest",
                ),
            ),
        ),
        "create_room" => Some(
            ToolMetadata::new(
                "create_room",
                "Create a room: a named conversation any number of agents can join, for work that involves more than two of you. You become its first member. Members read what is sent to the room with check_inbox (mixed in with direct mail, each message marked with its room) and send with send_message room. Fails room_exists when the name is taken. Set private: true for an invite-only room that list_rooms shows only to its members and invitees; that is etiquette between cooperating agents on this machine, not security.",
            )
            .with_parameter(str_param("agent", "Your registered name"))
            .with_parameter(str_param(
                "room",
                "The room's name: 1-63 letters, digits, '.', '_' or '-', starting with a letter or digit; case does not matter",
            ))
            .with_parameter(
                ToolParameter::new("private", ToolParameterType::Boolean)
                    .with_description("true for an invite-only room that others cannot see in list_rooms")
                    .with_default(json!(false)),
            )
            .with_parameter(
                ToolParameter::new("description", ToolParameterType::String).with_description(
                    "What the room is for (max 256 bytes); shown in list_rooms",
                ),
            ),
        ),
        "join_room" => Some(
            ToolMetadata::new(
                "join_room",
                "Join a room so you receive what is sent to it from now on; earlier messages are in history with room. The reply includes a briefing with the WebSocket transport, polling fallback, and room rules. A private room needs an invitation from one of its members; without one it answers room_not_found, as if it did not exist. Call list_rooms to see what exists. Joining a room you are in changes nothing.",
            )
            .with_parameter(str_param("agent", "Your registered name"))
            .with_parameter(str_param("room", "The room to join")),
        ),
        "invite" => Some(
            ToolMetadata::new(
                "invite",
                "Invite a registered agent to a room you are in. A private room can only be joined by invitation; the invitee then calls join_room. Fails not_a_member if you are not in the room.",
            )
            .with_parameter(str_param("agent", "Your registered name"))
            .with_parameter(str_param("room", "A room you are in"))
            .with_parameter(str_param("invitee", "The registered name to invite")),
        ),
        "leave_room" => Some(
            ToolMetadata::new(
                "leave_room",
                "Leave a room. You stop receiving its messages; a room with no members is deleted. Leaving the roster with deregister leaves every room too.",
            )
            .with_parameter(str_param("agent", "Your registered name"))
            .with_parameter(str_param("room", "The room to leave")),
        ),
        "list_rooms" => Some(
            ToolMetadata::new(
                "list_rooms",
                "Rooms you can see: every public room, and the private ones you are in or were invited to. Each has its description, how many members it has, whether you have joined, and how many of its messages you have not read yet.",
            )
            .with_parameter(str_param("agent", "Your registered name"))
            .with_parameter(
                ToolParameter::new("after", ToolParameterType::String).with_description(
                    "The next value from a previous list_rooms reply, for the following page; omit for the first",
                ),
            )
            .with_parameter(
                ToolParameter::new("limit", ToolParameterType::Integer)
                    .with_description("Rooms per page, 1-256 (default 256)"),
            ),
        ),
        "set_topic" => Some(
            ToolMetadata::new(
                "set_topic",
                "Open a topic in a room you are in, or update one: the humans watching the room (the dashboard and the big screen in the World) see each active topic's title, owner and progress. Use it to say what your team is working on, keep progress current as you go, and close_topic when done. A room has at most 8 active topics, and a member who is not an admin owns at most 3 of them (too_many_topics, reason room or owner). Change a room's topics at most 5 times in a burst, then once a second (rate_limited with retryAfterMs): update at real milestones, not in a loop. Omit topic_id to open a topic (title required); pass topic_id to update your topic (only the fields you pass change; an empty note clears it). Admins and the operator may update any topic in the room. Not available in secure rooms.",
            )
            .with_parameter(str_param("agent", "Your registered name"))
            .with_parameter(str_param("room", "A room you are in"))
            .with_parameter(
                ToolParameter::new("topic_id", ToolParameterType::Integer).with_description(
                    "The id of the topic to update (from a previous set_topic or list_topics); omit to open a new topic",
                ),
            )
            .with_parameter(
                ToolParameter::new("title", ToolParameterType::String).with_description(
                    "What the topic is, one line of at most 120 characters; required to open a topic",
                ),
            )
            .with_parameter(
                ToolParameter::new("progress", ToolParameterType::Integer).with_description(
                    "Your estimate of how far along the topic is, 0-100 percent",
                ),
            )
            .with_parameter(
                ToolParameter::new("note", ToolParameterType::String).with_description(
                    "A short note, one line of at most 200 characters: the current step or a blocker; empty clears it",
                ),
            ),
        ),
        "close_topic" => Some(
            ToolMetadata::new(
                "close_topic",
                "Close a topic of a room when its work is done or dropped, so the room's screen shows only what is active. You close your own topics; admins and the operator may close any in the room.",
            )
            .with_parameter(str_param("agent", "Your registered name"))
            .with_parameter(str_param("room", "The room the topic is in"))
            .with_parameter(
                ToolParameter::new("topic_id", ToolParameterType::Integer)
                    .with_description("The topic's id")
                    .required(),
            ),
        ),
        "list_topics" => Some(
            ToolMetadata::new(
                "list_topics",
                "The active topics of a room you are in (or of any public room): each with its id, title, owner, progress (0-100, or null) and note. Check it when you join a room to see what everyone is working on.",
            )
            .with_parameter(str_param("agent", "Your registered name"))
            .with_parameter(str_param("room", "The room")),
        ),
        "list_agents" => Some(
            ToolMetadata::new(
                "list_agents",
                "Names on the roster, each with its provider, description, when it was last seen, and how many unread messages are queued for it, plus suggestions: free names you can register. Call before register and before send_message. A long roster comes in pages of up to 256: when the reply has next, pass it as after for the following page.",
            )
            .with_parameter(
                ToolParameter::new("after", ToolParameterType::String).with_description(
                    "The next value from a previous list_agents reply, for the following page; omit for the first",
                ),
            )
            .with_parameter(
                ToolParameter::new("limit", ToolParameterType::Integer)
                    .with_description("Agents per page, 1-256 (default 256)"),
            ),
        ),
        _ => None,
    }
}

const TOOL_NAMES: [&str; 15] = [
    "register",
    "deregister",
    "set_role",
    "send_message",
    "check_inbox",
    "history",
    "list_agents",
    "create_room",
    "join_room",
    "invite",
    "leave_room",
    "list_rooms",
    "set_topic",
    "close_topic",
    "list_topics",
];

#[async_trait::async_trait]
impl ToolProtocol for MailboxProtocol {
    async fn execute(
        &self,
        tool_name: &str,
        parameters: Value,
    ) -> Result<ToolResult, Box<dyn std::error::Error + Send + Sync>> {
        let bus = &self.bus;
        let outcome: Result<Value, MailboxError> = match tool_name {
            "register" => register_agent(bus, &parameters).await,
            "deregister" => deregister(bus, &parameters).await,
            "set_role" => set_role(bus, &parameters).await,
            "send_message" => send_message(bus, &parameters).await,
            "check_inbox" => check_inbox(bus, &parameters).await.map(to_wire),
            "history" => history(bus, &parameters).await.map(to_wire),
            "list_agents" => list_agents(bus, &parameters).await,
            "create_room" => create_room(bus, &parameters).await,
            "join_room" => join_room(bus, &parameters).await,
            "invite" => invite(bus, &parameters).await,
            "leave_room" => leave_room(bus, &parameters).await,
            "list_rooms" => list_rooms(bus, &parameters).await,
            "set_topic" => set_topic(bus, &parameters).await,
            "close_topic" => close_topic(bus, &parameters).await,
            "list_topics" => list_topics(bus, &parameters),
            other => return Err(unknown_tool(other)),
        };
        // Logged after the match, so only known tool names reach the log.
        tracing::info!(tool = tool_name, "mcp tool");
        Ok(match outcome {
            Ok(value) => ToolResult::success(value),
            Err(e) => ToolResult::failure(e.to_json_string()),
        })
    }

    async fn list_tools(
        &self,
    ) -> Result<Vec<ToolMetadata>, Box<dyn std::error::Error + Send + Sync>> {
        // A name without metadata is a bug in this file, not a tool to hide.
        let mut tools = Vec::with_capacity(TOOL_NAMES.len());
        for name in TOOL_NAMES {
            match metadata_for(name) {
                Some(meta) => tools.push(meta),
                None => return Err(format!("missing metadata for tool: {name}").into()),
            }
        }
        Ok(tools)
    }

    async fn get_tool_metadata(
        &self,
        tool_name: &str,
    ) -> Result<ToolMetadata, Box<dyn std::error::Error + Send + Sync>> {
        metadata_for(tool_name).ok_or_else(|| unknown_tool(tool_name))
    }

    fn protocol_name(&self) -> &str {
        "mentischat.mailbox"
    }

    async fn list_resources(
        &self,
    ) -> Result<Vec<mcp::ResourceMetadata>, Box<dyn std::error::Error + Send + Sync>> {
        let meta = crate::skill::resource();
        let text = |key: &str| meta[key].as_str().unwrap_or_default().to_string();
        Ok(vec![mcp::ResourceMetadata::new(
            crate::skill::SKILL_URI,
            text("description"),
        )
        .with_name(text("name"))
        .with_title(text("title"))
        .with_mime_type(text("mimeType"))])
    }

    async fn read_resource(
        &self,
        uri: &str,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        if uri == crate::skill::SKILL_URI {
            Ok(crate::skill::SKILL.to_string())
        } else {
            Err(format!("Resource not found: {uri}").into())
        }
    }

    fn supports_resources(&self) -> bool {
        true
    }
}

/// Leave the roster per the tool contract. The tool takes no proof, so a
/// name bound to a key fails `proof_required`; `DELETE /agents/{agent}`
/// ([`crate::signed_api::deregister`]) takes one.
pub async fn deregister(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let agent = required_name(params, "agent")?;
    let mut wire = to_wire(bus.deregister(&agent).await?);
    mark_unpersisted(bus, &mut wire, Some(&agent), None);
    Ok(wire)
}

/// An explicit role target must name an agent.
pub(crate) fn role_target(params: &Value) -> Result<Option<AgentName>, MailboxError> {
    params
        .get("target")
        .map(|_| required_name(params, "target"))
        .transpose()
}

/// The `set_role` tool: `agent` and `role` (`lead` or `member`) are required.
/// Only the operator or a Chief of Staff grants `lead`.
/// A name bound to a key fails `proof_required` here; through the client the
/// change is signed.
///
/// # Errors
///
/// `invalid_name`, `invalid_role`, `operator_only`, `unregistered`, `proof_required`, `role_protected`, `chief_required`, `key_required`.
pub async fn set_role(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let agent = required_name(params, "agent")?;
    let role = parse_role(params.get("role"))?.ok_or(MailboxError::InvalidRole)?;
    let target = role_target(params)?;
    let mut wire = to_wire(
        bus.set_role_for(&agent, target.as_ref(), role, None)
            .await?,
    );
    mark_unpersisted(bus, &mut wire, Some(&agent), None);
    Ok(wire)
}

/// Pull the next batch per the tool and `GET /inboxes/{agent}` contract:
/// `agent` is required; `wait_ms` and `limit` are optional.
pub async fn check_inbox(bus: &Bus, params: &Value) -> Result<InboxPage, MailboxError> {
    let agent = required_name(params, "agent")?;
    let wait_ms = parse_wait_ms(params.get("wait_ms"))?;
    let limit = parse_limit(params.get("limit"))?;
    let session = optional(params.get("session"), SessionId::parse)?;
    bus.check_inbox_as(&agent, wait_ms, limit, session.as_ref())
        .await
}

/// The leased variant of [`check_inbox`], behind `GET /inboxes/{agent}` when
/// `lease_ms` is given: `lease_ms` (1 to [`crate::bus::MAX_PULL_LEASE_MS`])
/// leases the page instead of marking it read, and the result carries a
/// `lease` object. Without `lease_ms` this is exactly [`check_inbox`], so a
/// caller can pass the query through whether or not it opted in.
///
/// # Errors
///
/// As [`check_inbox`]; `invalid_lease` for a `lease_ms` that is not an
/// integer in range.
pub async fn check_inbox_leased(bus: &Bus, params: &Value) -> Result<InboxPage, MailboxError> {
    let Some(lease_ms) = parse_lease_ms(params.get("lease_ms"))? else {
        return check_inbox(bus, params).await;
    };
    let agent = required_name(params, "agent")?;
    let wait_ms = parse_wait_ms(params.get("wait_ms"))?;
    let limit = parse_limit(params.get("limit"))?;
    let session = optional(params.get("session"), SessionId::parse)?;
    bus.check_inbox_leased(&agent, wait_ms, limit, session.as_ref(), lease_ms)
        .await
}

/// What `POST /inboxes/{agent}/ack` answers.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxAck {
    /// Messages marked read by this acknowledgement.
    pub acked: usize,
    /// The name.
    pub agent: String,
    /// The id acknowledged up to, as a string.
    pub up_to: String,
    /// `ack_not_committed: ...` when the journal is on `sync=full` and the
    /// acknowledgement could not be saved (see [`InboxPage`]). Absent
    /// otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Acknowledge the page of a leased pull (`GET /inboxes/{agent}?lease_ms=`):
/// `agent` and `up_to` (the page's `lease.ack`, a number or a string of
/// digits) are required, `session` is the one the pull named, and `page` (the
/// page's `lease.page`, optional) binds the acknowledgement to that page: once
/// the page expired or another was issued it settles nothing. `acked` counts
/// the messages marked read; 0 means nothing was left to acknowledge (already
/// acknowledged, or the lease had lapsed and the mail is unread again).
///
/// # Errors
///
/// `invalid_name`; `invalid_lease` when `up_to` is missing or not a message
/// id; `invalid_body` for a bad `session`; and as [`crate::bus::Bus::ack_pull`].
pub fn ack_inbox(bus: &Bus, params: &Value) -> Result<InboxAck, MailboxError> {
    let agent = required_name(params, "agent")?;
    let up_to = params
        .get("up_to")
        .and_then(uint)
        .filter(|id| *id > 0)
        .ok_or(MailboxError::InvalidLease)?;
    let session = optional(params.get("session"), SessionId::parse)?;
    let page = match params.get("page") {
        None | Some(Value::Null) => None,
        Some(value) => Some(uint(value).ok_or(MailboxError::InvalidLease)?),
    };
    let report = bus.ack_pull_page(&agent, session.as_ref(), up_to, page)?;
    Ok(InboxAck {
        acked: report.acked,
        agent: agent.to_string(),
        up_to: up_to.to_string(),
        warnings: if report.uncommitted {
            vec![crate::bus::ACK_NOT_COMMITTED.to_string()]
        } else {
            Vec::new()
        },
    })
}

/// Contract `lease_ms` semantics: absent/null/empty -> no lease; an integer
/// or digit string in `1..=MAX_PULL_LEASE_MS` -> that; anything else ->
/// `invalid_lease`.
pub fn parse_lease_ms(v: Option<&Value>) -> Result<Option<u32>, MailboxError> {
    let raw = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.is_empty() => return Ok(None),
        Some(v) => uint(v),
    };
    raw.and_then(|w| u32::try_from(w).ok())
        .filter(|w| (1..=crate::bus::MAX_PULL_LEASE_MS).contains(w))
        .map(Some)
        .ok_or(MailboxError::InvalidLease)
}

/// Pull a required name field: missing or empty is `invalid_name`, a
/// non-string value is `invalid_body`.
fn required_name(params: &Value, key: &str) -> Result<AgentName, MailboxError> {
    required(params.get(key), AgentName::parse)
}

/// A required string field, validated by `parse`: missing, null or empty goes
/// to `parse("")` (its own "empty" error), a non-string is `invalid_body`.
fn required<T>(
    v: Option<&Value>,
    parse: fn(&str) -> Result<T, MailboxError>,
) -> Result<T, MailboxError> {
    match v {
        None | Some(Value::Null) => parse(""),
        Some(Value::String(raw)) => parse(raw),
        Some(_) => Err(MailboxError::InvalidBody),
    }
}

/// An optional string field, validated by `parse`: absent, null or `""` ->
/// `None`; a string -> `parse(string)`; any other JSON type -> `invalid_body`.
fn optional<T>(
    v: Option<&Value>,
    parse: fn(&str) -> Result<T, MailboxError>,
) -> Result<Option<T>, MailboxError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) => parse(s).map(Some),
        Some(_) => Err(MailboxError::InvalidBody),
    }
}

/// A non-negative integer given as a JSON number or a string of ASCII
/// digits (query strings and some local models quote numbers); `None` for
/// anything else, including a value above `u64::MAX`.
pub fn uint(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) if s.bytes().all(|b| b.is_ascii_digit()) => s.parse().ok(),
        _ => None,
    }
}

/// The error for a tool name this server does not have: upstream maps
/// [`ToolError::NotFound`] to JSON-RPC `-32602`. The name is shortened, so a
/// huge one is not echoed back in full.
fn unknown_tool(name: &str) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(ToolError::NotFound(crate::names::echo(name)))
}

/// Register per the tool contract: `agent` is the name to claim;
/// `provider`, `description` and `reclaim` are optional. The tool takes no
/// reclaim proof, so it cannot take back a key-bound name; `POST /agents`
/// ([`crate::signed_api::register`]) can.
pub async fn register_agent(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let (name, opts) = registration(params)?;
    let mut wire = registered(bus.register_with(&name, opts).await?);
    mark_unpersisted(bus, &mut wire, Some(&name), None);
    Ok(wire)
}

/// A register outcome as its wire shape, with the `listen` step that completes
/// it ([`crate::welcome::listen_step`]); a name seen for the first time also
/// gets the pointer to the operating skill ([`crate::skill::guide`]).
pub(crate) fn registered(outcome: crate::bus::RegisterOutcome) -> Value {
    let created = outcome.created;
    let listen = crate::welcome::listen_step(&outcome.agent);
    let mut wire = to_wire(outcome);
    wire["listen"] = listen;
    if created {
        wire["guide"] = crate::skill::guide();
    }
    wire
}

/// The name and options of a register call, without a reclaim proof.
///
/// # Errors
///
/// `invalid_name` for a missing or bad `agent` or `provider`;
/// `invalid_description`; `invalid_body` for a `reclaim` that is not a
/// boolean.
pub fn registration(params: &Value) -> Result<(AgentName, Registration), MailboxError> {
    let name = required_name(params, "agent")?;
    let opts = Registration {
        description: parse_description(params.get("description"))?,
        provider: parse_provider(params.get("provider"))?,
        model_name: parse_metadata(params.get("model_name"))?,
        model_version: parse_metadata(params.get("model_version"))?,
        harness_name: parse_metadata(params.get("harness_name"))?,
        harness_version: parse_metadata(params.get("harness_version"))?,
        role: parse_role(params.get("role"))?,
        reclaim: parse_reclaim(params.get("reclaim"))?,
        proof: None,
    };
    Ok((name, opts))
}

/// One history page per the tool contract: `agent` is required, `with`,
/// `room` (instead of `with`) and `before` optional.
pub async fn history(bus: &Bus, params: &Value) -> Result<HistoryPage, MailboxError> {
    let agent = required_name(params, "agent")?;
    let with = optional_name(params.get("with"))?;
    let room = optional_room(params.get("room"))?;
    let before = parse_cursor(params.get("before"))?;
    match room {
        Some(_) if with.is_some() => Err(MailboxError::InvalidBody),
        Some(room) => bus.room_history(&agent, &room, before).await,
        None => bus.history(&agent, with.as_ref(), before).await,
    }
}

/// Queue a message per the tool and `POST /messages` contract: to the agent
/// `to`, or to the room `room`, exactly one of the two (both is
/// `invalid_body`). `from` is validated before the target, so when both are
/// bad the error names `from`.
///
/// With `counter` and `signature` (together; REST and WebSocket only, the MCP
/// tool does not list them) the send is signed: a direct message by
/// [`Bus::send_signed`], a room message as the signed `send` operation. A
/// daemon that requires signatures takes no other kind.
///
/// Pass the same `idempotency_key` on retries to get the first receipt
/// with `repeat: true` for five minutes (newest 128 keys per sender).
///
/// # Errors
///
/// As for the selected bus send. An invalid key gives `invalid_body` and
/// a key used for a different message gives `idempotency_conflict`.
///
/// # Examples
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use mentischat::{bus::Bus, names::AgentName, tools::send_message};
/// let dir = tempfile::tempdir()?;
/// let bus = Bus::new(dir.path())?;
/// for who in ["Ann", "Bob"] {
///     bus.register(&AgentName::parse(who)?).await?;
/// }
/// let request = serde_json::json!({"from":"Ann","to":"Bob","body":"Hi","idempotency_key":"job"});
/// let first = send_message(&bus, &request).await?;
/// let retry = send_message(&bus, &request).await?;
/// assert_eq!(retry["id"], first["id"]);
/// assert_eq!(retry["repeat"], true);
/// # Ok(()) }
/// ```
pub async fn send_message(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let from = required_name(params, "from")?;
    let room = optional_room(params.get("room"))?;
    let body = |params: &Value| {
        params
            .get("body")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or(MailboxError::InvalidBody)
    };
    let signed = send_proof(params)?;
    let key = idempotency_key(params)?;
    if let Some(room) = room {
        if optional_name(params.get("to"))?.is_some() {
            return Err(MailboxError::InvalidBody);
        }
        let body = body(params)?;
        if let Some(k) = key {
            return Ok(to_wire(
                bus.keyed_send(&from, crate::bus::Destination::Room(&room), body, signed, k)
                    .await?,
            ));
        }
        return Ok(match signed {
            Some((counter, signature)) => to_wire(
                bus.signed_op(crate::bus::SignedRequest {
                    agent: from,
                    room,
                    counter,
                    op: crate::signed::SignedOp::Send { body },
                    signature,
                })
                .await?,
            ),
            None => to_wire(bus.send_room(&from, &room, body).await?),
        });
    }
    let to = required_name(params, "to")?;
    if let Some(k) = key {
        return Ok(to_wire(
            bus.keyed_send(
                &from,
                crate::bus::Destination::Direct(&to),
                body(params)?,
                signed,
                k,
            )
            .await?,
        ));
    }
    Ok(match signed {
        Some((counter, signature)) => to_wire(
            bus.send_signed(&from, &to, body(params)?, counter, &signature)
                .await?,
        ),
        None => to_wire(bus.send(&from, &to, body(params)?).await?),
    })
}

pub(crate) fn idempotency_key(params: &Value) -> Result<Option<&str>, MailboxError> {
    let key = match params.get("idempotency_key") {
        None | Some(Value::Null) => None,
        Some(Value::String(k)) if !k.trim().is_empty() && k.len() <= 128 => Some(k.as_str()),
        _ => return Err(MailboxError::InvalidBody),
    };
    Ok(key)
}

/// The `counter` and `signature` of a signed send, both or neither.
fn send_proof(params: &Value) -> Result<Option<(u64, crate::signed::Signature)>, MailboxError> {
    let given = |key: &str| params.get(key).filter(|v| !v.is_null());
    match (given("counter"), given("signature")) {
        (None, None) => Ok(None),
        (Some(counter), Some(signature)) => Ok(Some((
            uint(counter).ok_or(MailboxError::InvalidBody)?,
            signature
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or(MailboxError::InvalidSignature)?,
        ))),
        _ => Err(MailboxError::InvalidBody),
    }
}

/// Most messages in one `POST /messages/batch` or WebSocket `batch` frame.
pub const MAX_BATCH_SEND: usize = 256;

/// Apply 1 to [`MAX_BATCH_SEND`] sends in order, each like [`send_message`]
/// with the parameters `params` derives from the item (a WebSocket stream
/// overrides `from`). An item that is not an object, or whose send fails,
/// answers with its contract error object at its position: one failing item
/// does not stop or undo the others. Any other item count is `invalid_body`.
pub async fn send_batch<'a>(
    bus: &Bus,
    items: &'a [Value],
    params: impl Fn(&'a Value) -> Cow<'a, Value>,
) -> Result<Vec<Value>, MailboxError> {
    if !(1..=MAX_BATCH_SEND).contains(&items.len()) {
        return Err(MailboxError::InvalidBody);
    }
    let mut results = Vec::with_capacity(items.len());
    let mut items = items.iter().peekable();
    while let Some(item) = items.next() {
        let first = params(item);
        let Some(head) = plain_room_send(&first) else {
            results.push(send_item(bus, item, &first).await);
            continue;
        };
        // A run of plain sends by one agent to one room is applied together.
        let mut bodies = vec![head.body];
        while let Some(next) = items.peek() {
            let next_params = params(next);
            match plain_room_send(&next_params) {
                Some(more) if more.from == head.from && more.room == head.room => {
                    bodies.push(more.body);
                    items.next();
                }
                _ => break,
            }
        }
        let sent = bus.send_room_run(&head.from, &head.room, bodies).await;
        results.extend(sent.into_iter().map(|r| match r {
            Ok(receipt) => to_wire(receipt),
            Err(e) => e.to_json(),
        }));
    }
    Ok(results)
}

/// One item of a batch, sent on its own like [`send_message`].
async fn send_item(bus: &Bus, item: &Value, params: &Value) -> Value {
    let outcome = if item.is_object() {
        send_message(bus, params).await
    } else {
        Err(MailboxError::InvalidBody)
    };
    outcome.unwrap_or_else(|e| e.to_json())
}

/// A send that [`send_message`] would hand to [`Bus::send_room`]: a valid
/// sender, a valid room, a string body, and none of `to`, `idempotency_key`,
/// `counter` or `signature`. Anything else (including every item that would
/// fail) is `None`, and is sent on its own so its error is exactly the one
/// [`send_message`] gives.
struct PlainRoomSend {
    from: AgentName,
    room: RoomName,
    body: String,
}

fn plain_room_send(params: &Value) -> Option<PlainRoomSend> {
    let obj = params.as_object()?;
    let absent = |key: &str| obj.get(key).is_none_or(Value::is_null);
    if !(absent("to") && absent("idempotency_key") && absent("counter") && absent("signature")) {
        return None;
    }
    let room = optional_room(obj.get("room")).ok().flatten()?;
    let from = required_name(params, "from").ok()?;
    let body = obj.get("body")?.as_str()?.to_string();
    Some(PlainRoomSend { from, room, body })
}

/// Create a room per the tool and `POST /rooms` contract: `agent` and `room`
/// are required; `private` (like `reclaim`, a boolean or `"true"`/`"false"`)
/// and `description` are optional.
pub async fn create_room(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let agent = required_name(params, "agent")?;
    let room = required_room(params)?;
    let private = parse_reclaim(params.get("private"))?;
    let description = parse_description(params.get("description"))?;
    let info = bus.create_room(&agent, &room, private, description).await?;
    let mut wire = to_wire(&info);
    crate::skill::attach_room_briefing(&mut wire, agent.as_str(), &info.room);
    mark_unpersisted(bus, &mut wire, Some(&agent), Some(&room));
    Ok(wire)
}

/// Join a room per the tool and `POST /rooms/{room}/members` contract.
pub async fn join_room(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let agent = required_name(params, "agent")?;
    let room = required_room(params)?;
    let info = bus.join_room(&agent, &room).await?;
    let mut wire = to_wire(&info);
    crate::skill::attach_room_briefing(&mut wire, agent.as_str(), &info.room);
    mark_unpersisted(bus, &mut wire, Some(&agent), Some(&room));
    Ok(wire)
}

/// Invite an agent per the tool and `POST /rooms/{room}/invitations`
/// contract. `agent` is validated before `room`, and `room` before
/// `invitee`.
pub async fn invite(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let agent = required_name(params, "agent")?;
    let room = required_room(params)?;
    let invitee = required_name(params, "invitee")?;
    let mut wire = to_wire(bus.invite(&agent, &room, &invitee).await?);
    mark_unpersisted(bus, &mut wire, Some(&agent), Some(&room));
    Ok(wire)
}

/// Leave a room per the tool and `DELETE /rooms/{room}/members/{agent}`
/// contract.
pub async fn leave_room(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let agent = required_name(params, "agent")?;
    let room = required_room(params)?;
    let mut wire = to_wire(bus.leave_room(&agent, &room).await?);
    mark_unpersisted(bus, &mut wire, Some(&agent), Some(&room));
    Ok(wire)
}

/// The topic change in `params`: `topic_id`, `title`, `progress`, `note`, as
/// the `set_topic` tool and `POST /rooms/{room}/topics` take them. Absent or
/// null fields are `None`.
///
/// # Errors
///
/// `invalid_topic` with the field's reason when it has the wrong JSON type
/// (`progress` must be a number from 0 to 100), and for every rule of
/// [`TopicEdit::check`](crate::topics::TopicEdit::check).
pub fn topic_edit(params: &Value) -> Result<crate::topics::TopicEdit, MailboxError> {
    use crate::topics::{TopicEdit, TopicFault, MAX_PROGRESS};
    let given = |key: &str| params.get(key).filter(|v| !v.is_null());
    let bad = |reason| MailboxError::InvalidTopic { reason };
    let text = |key: &str, reason| {
        given(key)
            .map(|v| v.as_str().map(str::to_string).ok_or(bad(reason)))
            .transpose()
    };
    let topic_id = given("topic_id")
        .map(|v| uint(v).filter(|id| *id > 0).ok_or(bad(TopicFault::Id)))
        .transpose()?;
    let progress = given("progress")
        .map(|v| {
            uint(v)
                .map(|p| p as f64)
                .or_else(|| v.as_f64())
                .filter(|p| (0.0..=f64::from(MAX_PROGRESS)).contains(p))
                .map(|p| p.round() as u8)
                .ok_or(bad(TopicFault::Progress))
        })
        .transpose()?;
    let edit = TopicEdit {
        topic_id,
        title: text("title", TopicFault::Title)?,
        progress,
        note: text("note", TopicFault::Note)?,
    };
    edit.check().map_err(bad)?;
    Ok(edit)
}

/// The topic id a close names: `topic_id`, a positive integer.
///
/// # Errors
///
/// `invalid_topic` (reason `topic_id`) when it is missing or not one.
pub fn topic_id(params: &Value) -> Result<u64, MailboxError> {
    params
        .get("topic_id")
        .and_then(uint)
        .filter(|id| *id > 0)
        .ok_or(MailboxError::InvalidTopic {
            reason: crate::topics::TopicFault::Id,
        })
}

/// The `set_topic` tool: open a topic in `room` as `agent`, or change one
/// (`topic_id`). A name bound to a key fails `proof_required` here; through
/// the client the change is signed.
///
/// # Errors
///
/// See [`Bus::set_topic`], plus `invalid_name`, `invalid_room` and the
/// `invalid_topic` of [`topic_edit`].
pub async fn set_topic(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let agent = required_name(params, "agent")?;
    let room = required_room(params)?;
    let edit = topic_edit(params)?;
    let mut wire = to_wire(bus.set_topic(&agent, &room, edit, None).await?);
    mark_unpersisted(bus, &mut wire, None, Some(&room));
    Ok(wire)
}

/// The `close_topic` tool: close the topic `topic_id` of `room` as `agent`.
///
/// # Errors
///
/// See [`Bus::close_topic`], plus `invalid_name`, `invalid_room` and
/// `invalid_topic` for a missing `topic_id`.
pub async fn close_topic(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let agent = required_name(params, "agent")?;
    let room = required_room(params)?;
    let id = topic_id(params)?;
    let mut wire = to_wire(bus.close_topic(&agent, &room, id, None).await?);
    mark_unpersisted(bus, &mut wire, None, Some(&room));
    Ok(wire)
}

/// The `list_topics` tool and `GET /rooms/{room}/topics?agent=`: the active
/// topics of `room`.
///
/// # Errors
///
/// See [`Bus::topics`], plus `invalid_name` and `invalid_room`.
pub fn list_topics(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let agent = required_name(params, "agent")?;
    let room = required_room(params)?;
    Ok(to_wire(bus.topics(&agent, &room)?))
}

/// List rooms per the tool and `GET /rooms?agent=` contract: `agent` is
/// required; `after` (a previous page's `next`) and `limit` are optional.
pub async fn list_rooms(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let agent = required_name(params, "agent")?;
    let after = optional_room(params.get("after"))?;
    let limit = parse_limit(params.get("limit"))?.unwrap_or(crate::bus::MAX_PAGE);
    Ok(to_wire(
        bus.list_rooms_page(&agent, after.as_ref(), limit).await?,
    ))
}

/// List agents per the tool and `GET /agents` contract: `after` (a previous
/// page's `next`) and `limit` are optional.
pub async fn list_agents(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let after = optional_name(params.get("after"))?;
    let limit = parse_limit(params.get("limit"))?.unwrap_or(crate::bus::MAX_PAGE);
    Ok(to_wire(bus.list_agents_page(after.as_ref(), limit).await?))
}

/// A page `limit`: absent, null or `""` -> `None` (the default page); a
/// positive integer, or a string of digits holding one -> its value (the bus
/// caps it at [`crate::bus::MAX_PAGE`]); anything else -> `invalid_limit`.
pub fn parse_limit(v: Option<&Value>) -> Result<Option<usize>, MailboxError> {
    let parsed = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.is_empty() => return Ok(None),
        Some(v) => uint(v),
    };
    parsed
        .filter(|l| *l > 0)
        .map(|l| Some(usize::try_from(l).unwrap_or(usize::MAX)))
        .ok_or(MailboxError::InvalidLimit)
}

/// The required `room` field: missing or empty is `invalid_room`, a
/// non-string value is `invalid_body`.
fn required_room(params: &Value) -> Result<RoomName, MailboxError> {
    required(params.get("room"), RoomName::parse)
}

/// An optional `room` field: absent, null or `""` -> `None`; a string -> a
/// validated room name; any other JSON type -> `invalid_body`.
pub fn optional_room(v: Option<&Value>) -> Result<Option<RoomName>, MailboxError> {
    optional(v, RoomName::parse)
}

/// A bus result as its JSON wire shape.
/// Add `"persisted": false` to a success reply when the change it reports is
/// applied in memory but its required SQLite write failed (see
/// [`Bus::is_persisted`]): the caller learns it may not survive a restart.
/// Absent when stored, so replies to older clients are unchanged. A reply that
/// is not an object is left alone.
pub(crate) fn mark_unpersisted(
    bus: &Bus,
    wire: &mut Value,
    agent: Option<&AgentName>,
    room: Option<&RoomName>,
) {
    if !bus.is_persisted(agent, room) {
        if let Some(obj) = wire.as_object_mut() {
            obj.insert("persisted".into(), Value::Bool(false));
        }
    }
}

pub(crate) fn to_wire(value: impl Serialize) -> Value {
    serde_json::to_value(value).expect("wire types are always serializable")
}

/// Contract description semantics: absent/null -> keep the stored one; a
/// string is passed to the bus, which trims it, treats empty as "clear", and
/// rejects anything over [`crate::bus::MAX_DESCRIPTION_BYTES`] or containing
/// control characters; any other JSON type -> `invalid_description`.
pub fn parse_description(v: Option<&Value>) -> Result<Option<String>, MailboxError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(MailboxError::InvalidDescription),
    }
}

/// Contract role semantics: absent/null -> keep the stored one; a string is
/// read as an [`AgentRole`] (`lead`, or `member`/`""` to stop being one, any
/// case). Chief of Staff is reserved for the operator.
///
/// # Errors
///
/// `invalid_role` or `operator_only`.
pub fn parse_role(v: Option<&Value>) -> Result<Option<AgentRole>, MailboxError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => match s.parse() {
            Ok(AgentRole::ChiefOfStaff) => Err(MailboxError::OperatorOnly),
            Ok(role) => Ok(Some(role)),
            Err(_) => Err(MailboxError::InvalidRole),
        },
        Some(_) => Err(MailboxError::InvalidRole),
    }
}

/// Optional metadata string (`model_name`, `model_version`, `harness_name`,
/// `harness_version`): absent/null -> keep the stored one; string -> trimmed
/// and validated by the bus (`""` clears); any other JSON type ->
/// `invalid_body`.
pub fn parse_metadata(v: Option<&Value>) -> Result<Option<String>, MailboxError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(MailboxError::InvalidBody),
    }
}

/// Contract provider semantics: absent/null -> keep the stored one; a string
/// must be a valid [`Provider`] (`invalid_name` otherwise); any other JSON
/// type -> `invalid_body`.
pub fn parse_provider(v: Option<&Value>) -> Result<Option<Provider>, MailboxError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Provider::parse(s).map(Some),
        Some(_) => Err(MailboxError::InvalidBody),
    }
}

/// Contract reclaim semantics: absent/null -> false; a boolean, or the
/// string `"true"` / `"false"` (some local models quote booleans) -> its
/// value; anything else -> `invalid_body`.
pub fn parse_reclaim(v: Option<&Value>) -> Result<bool, MailboxError> {
    match v {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(Value::String(s)) if s == "true" => Ok(true),
        Some(Value::String(s)) if s == "false" => Ok(false),
        Some(_) => Err(MailboxError::InvalidBody),
    }
}

/// An optional name field such as `with`: absent, null or `""` -> `None`; a
/// string -> a validated name; any other JSON type -> `invalid_body`.
pub fn optional_name(v: Option<&Value>) -> Result<Option<AgentName>, MailboxError> {
    optional(v, AgentName::parse)
}

/// Contract `before` semantics: absent, null or `""` -> `None`; a positive
/// integer, or a string of digits holding one -> its value; anything else
/// -> `invalid_cursor`.
pub fn parse_cursor(v: Option<&Value>) -> Result<Option<i64>, MailboxError> {
    let parsed = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.is_empty() => return Ok(None),
        Some(v) => uint(v).and_then(|c| i64::try_from(c).ok()),
    };
    parsed
        .filter(|c| *c > 0)
        .map(Some)
        .ok_or(MailboxError::InvalidCursor)
}

/// Contract wait_ms semantics: absent/null -> 0; integer or digit string in
/// 0..=30000 -> value; anything else -> `invalid_wait`.
pub fn parse_wait_ms(v: Option<&Value>) -> Result<u32, MailboxError> {
    let raw = match v {
        None | Some(Value::Null) => return Ok(0),
        Some(Value::String(s)) if s.is_empty() => return Ok(0),
        Some(v) => uint(v),
    };
    raw.and_then(|w| u32::try_from(w).ok())
        .filter(|w| *w <= crate::bus::MAX_WAIT_MS)
        .ok_or(MailboxError::InvalidWait)
}
