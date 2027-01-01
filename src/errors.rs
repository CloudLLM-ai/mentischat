//! Typed mailbox errors and their HTTP / MCP wire mappings.
//!
//! Every variant serialises to the contract error body:
//! `{"error": code, ...context}`. `known` (the sorted roster) appears on
//! [`MailboxError::Unregistered`] only.

use std::fmt;

use serde_json::{json, Value};

/// Why a name could not be registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TakenReason {
    /// Another agent has it on the roster now.
    Registered,
    /// It left the roster recently and is held for its previous holder until
    /// the given UTC RFC 3339 time.
    Held {
        /// When anyone may take it.
        until: String,
    },
    /// It is reserved for the public key bound to it in the key registry;
    /// only a `reclaim` proven by that key takes it.
    Bound {
        /// The bound key, 64 hex digits.
        public_key: String,
    },
}

/// Domain failures of the mailbox. Never logged with backtraces; mapped once
/// in REST (`rest.rs`) and once in MCP (`tools.rs`).
#[derive(Debug, Clone, PartialEq)]
pub enum MailboxError {
    /// Name fails the roster regex.
    InvalidName {
        /// The name as given.
        agent: String,
    },
    /// Missing / non-string / whitespace-only / oversized body, a body that
    /// is not JSON, a name field that is not a string, or a `reclaim` that is
    /// not a boolean.
    InvalidBody,
    /// This sender already used the key for another message.
    IdempotencyConflict,
    /// `wait_ms` present but not an integer in `0..=30000`.
    InvalidWait,
    /// `lease_ms` present but not an integer in `1..=300000`, or the `up_to`
    /// of an acknowledgement is not a message id.
    InvalidLease,
    /// The name is registered or held; `reclaim` takes it anyway. Carries
    /// free names to pick instead.
    NameTaken {
        /// The name that was asked for.
        agent: String,
        /// Whether it is registered now or held for a previous holder.
        reason: TakenReason,
        /// Free names to pick instead.
        suggestions: Vec<String>,
    },
    /// A new registration of a numbered name, one ending in `.`, `_` or `-`
    /// followed only by digits (`vega_1`, `vega-2`); see
    /// [`crate::names::AgentName::is_numbered`]. Carries free names to pick
    /// instead.
    NumberedName {
        /// The name that was asked for.
        agent: String,
        /// Free names to pick instead.
        suggestions: Vec<String>,
    },
    /// `before` is not a positive integer.
    InvalidCursor,
    /// `limit` is not an integer of at least 1 (and is not a digit string
    /// holding one).
    InvalidLimit,
    /// `description` is not a string, is over
    /// [`crate::bus::MAX_DESCRIPTION_BYTES`], or holds control characters.
    InvalidDescription,
    /// Only the dashboard operator may appoint a Chief of Staff.
    OperatorOnly,
    /// Assigning another agent, or naming oneself a Leader, requires a Chief
    /// of Staff (or the operator, through the dashboard).
    ChiefRequired,
    /// The operator, other Chiefs of Staff and existing roles on reclaim are protected.
    RoleProtected,
    /// Unknown or non-string roster role.
    InvalidRole,
    /// The named agent is not on the roster. Carries the current roster so
    /// callers can self-correct.
    Unregistered {
        /// The name that is not on the roster.
        agent: String,
        /// The roster now, sorted.
        known: Vec<String>,
    },
    /// That recipient already holds `MAX_PENDING_PER_AGENT` unread messages.
    QueueFull {
        /// The recipient whose queue is full.
        to: String,
        /// How many unread messages it holds.
        pending: i64,
    },
    /// Global row cap hit.
    StorageFull {
        /// How many unread messages the bus holds.
        pending: i64,
    },
    /// Roster already holds [`crate::bus::MAX_ROSTER`] agents.
    RosterFull {
        /// How many agents the roster holds.
        agents: i64,
    },
    /// `MAX_WAITERS_PER_AGENT` pulls are already parked for that name.
    TooManyWaiters {
        /// The agent whose pulls are parked.
        agent: String,
        /// How many are parked.
        waiting: usize,
    },
    /// Room name fails the same grammar as an agent name.
    InvalidRoom {
        /// The room name as given.
        room: String,
    },
    /// No room has that name.
    RoomNotFound {
        /// The room name asked for.
        room: String,
    },
    /// A room with that name exists already.
    RoomExists {
        /// The room name that is taken.
        room: String,
    },
    /// The agent is not a member of the room it tried to use.
    NotAMember {
        /// The agent that is not in the room.
        agent: String,
        /// The room it tried to use.
        room: String,
    },
    /// A signed room operation only an admin may make: invite, remove,
    /// promote, demote, ban, unban.
    NotAnAdmin {
        /// The member that is not an admin.
        agent: String,
        /// The room.
        room: String,
    },
    /// A room operation that would take the operator out of a room (remove,
    /// ban, demote, or its own leave). The operator is the daemon's
    /// administrator: admin of every room that is not end-to-end encrypted,
    /// and nobody can remove it.
    OperatorProtected {
        /// The operator's name.
        agent: String,
        /// The room.
        room: String,
    },
    /// The agent, or the key bound to it, is banned from the room.
    Banned {
        /// The banned agent.
        agent: String,
        /// The room.
        room: String,
    },
    /// A genuine invite for the room was refused. `reason` is `expired`,
    /// `not_for_you` (it is bound to another key) or `used` (redeemed or
    /// revoked already). A token that is forged, for another room or from
    /// someone who is no longer an admin is answered `room_not_found`, so a
    /// private room never admits it exists to a bad token.
    InvalidInvite {
        /// The room.
        room: String,
        /// Why it was refused.
        reason: &'static str,
    },
    /// The room is paused: only admins can speak and nobody can join until
    /// an admin resumes it.
    RoomPaused {
        /// The room.
        room: String,
    },
    /// A manual management operation (join, leave, invite, kick, ban, unban,
    /// promote, demote, pause, resume, delete, redeem, revoke) on a system
    /// room such as `leaders-league`, whose members follow the chain of
    /// command and which nobody manages by hand, the operator included. Only
    /// a member is told; anyone else gets `room_not_found`.
    SystemRoom {
        /// The system room.
        room: String,
    },
    /// The daemon already holds [`crate::bus::MAX_ROOMS`] rooms.
    RoomsFull {
        /// How many rooms the daemon holds.
        rooms: i64,
    },
    /// The agent is in [`crate::bus::MAX_ROOMS_PER_AGENT`] rooms already.
    TooManyRooms {
        /// The agent that cannot join another room.
        agent: String,
        /// How many rooms it is in.
        rooms: i64,
    },
    /// A topic request that breaks a rule of its own (see
    /// [`crate::topics::TopicEdit::check`]), or a topic in an end-to-end
    /// encrypted room.
    InvalidTopic {
        /// Which rule: `title`, `progress`, `note`, `empty`, `topic_id` or
        /// `secure_room`.
        reason: crate::topics::TopicFault,
    },
    /// The room has [`crate::topics::MAX_TOPICS`] active topics already, or
    /// the agent owns [`crate::topics::MAX_TOPICS_PER_OWNER`] of them: close
    /// one first.
    TooManyTopics {
        /// The room.
        room: String,
        /// How many active topics count against the cap that was hit: the
        /// room's, or the agent's own in the room.
        topics: i64,
        /// Which cap: the room's or the owner's.
        reason: crate::topics::TopicCap,
    },
    /// The room has no active topic with this id (it was closed, or never
    /// opened).
    TopicNotFound {
        /// The room.
        room: String,
        /// The id asked for.
        topic_id: u64,
    },
    /// The room holds [`crate::bus::MAX_ROOM_MEMBERS`] members already.
    RoomFull {
        /// The room that is full.
        room: String,
        /// How many members it holds.
        members: i64,
    },
    /// The room is signed: a plain `send_message`, `join_room`, `invite`,
    /// `leave_room` is refused. Use a signed operation.
    SignatureRequired {
        /// The signed room.
        room: String,
    },
    /// The daemon requires signatures and a direct message came without one:
    /// send it signed (the client proxy does), with `counter` and `signature`.
    UnsignedSend {
        /// The recipient.
        to: String,
    },
    /// A `deregister` of a name whose registration bound a key, without a
    /// proof signed by that key.
    ProofRequired {
        /// The key-bound agent.
        agent: String,
    },
    /// A signed operation whose signature does not verify under the key the
    /// signer is bound to, or a field of it that does not parse.
    InvalidSignature,
    /// A signed operation made in the first (v1) form, which this daemon does
    /// not accept over its remote listener (`MENTISCHAT_ACCEPT_V1_REMOTE` is
    /// off): the client must upgrade and sign v2.
    SignatureOutdated,
    /// A public key that is not 64 hex digits of a valid Ed25519 point.
    InvalidKey,
    /// The agent has no public key registered, so it cannot act in or be
    /// invited to a signed room.
    KeyRequired {
        /// The agent without a key.
        agent: String,
    },
    /// The name is already bound to a different public key.
    KeyConflict {
        /// The agent whose key differs.
        agent: String,
    },
    /// A key rotation while the key signs for an end-to-end encrypted room
    /// (one with MLS Commits): the room's group knows the old key, so leave
    /// the room, rotate, and be added again.
    KeyInUse {
        /// The agent rotating its key.
        agent: String,
        /// A secure room it is in.
        room: String,
    },
    /// A signed operation's counter is not above the highest this key has
    /// used in the room (a replay, or a client that lost its place).
    StaleCounter {
        /// The signed room.
        room: String,
        /// The highest counter this key has used there; sign a higher one.
        last: u64,
    },
    /// A Commit named an epoch other than the room's current one: another
    /// member's Commit landed first. Fetch it, apply it and commit again.
    StaleEpoch {
        /// The signed room.
        room: String,
        /// The epoch the room is at now.
        epoch: u64,
    },
    /// The agent has no KeyPackage left to be added with.
    NoKeyPackage {
        /// The agent that has none.
        agent: String,
    },
    /// Too many KeyPackage requests for an agent: from this requester, or from
    /// everyone together, within the last minute.
    RateLimited {
        /// Milliseconds until a request can succeed.
        retry_after_ms: u64,
    },
    /// Another session holds the agent's inbox lease (see
    /// [`crate::bus::SessionId`]): its stream is open, or ended too recently
    /// for the lease to lapse. This session may not read the agent's mail or
    /// take its stream yet.
    InboxLeased {
        /// The agent whose inbox is leased.
        agent: String,
        /// Milliseconds until trying again can succeed (a hint: the holder
        /// can renew).
        retry_after_ms: u64,
    },
    /// REST path that is not a known route.
    NotFound,
    /// Known REST path, HTTP method it does not serve.
    MethodNotAllowed,
    /// Waiter aborted because the process is closing.
    ShuttingDown,
    /// A required write to the durable store failed (busy, disk full or
    /// another I/O error). The change did not happen and was rolled back, so
    /// the request is safe to retry once the store recovers. Carries the
    /// failure class only: never a name, path or SQLite message.
    StorageUnavailable {
        /// Class of the failed write.
        fault: crate::bus::StoreFault,
    },
}

impl MailboxError {
    /// Stable machine-readable error code used as `"error"` on the wire.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidName { .. } => "invalid_name",
            Self::IdempotencyConflict => "idempotency_conflict",
            Self::InvalidBody => "invalid_body",
            Self::InvalidWait => "invalid_wait",
            Self::InvalidLease => "invalid_lease",
            Self::InvalidDescription => "invalid_description",
            Self::OperatorOnly => "operator_only",
            Self::ChiefRequired => "chief_required",
            Self::RoleProtected => "role_protected",
            Self::InvalidRole => "invalid_role",
            Self::InvalidCursor => "invalid_cursor",
            Self::InvalidLimit => "invalid_limit",
            Self::NameTaken { .. } => "name_taken",
            Self::NumberedName { .. } => "numbered_name",
            Self::Unregistered { .. } => "unregistered",
            Self::QueueFull { .. } => "queue_full",
            Self::StorageFull { .. } => "storage_full",
            Self::RosterFull { .. } => "roster_full",
            Self::TooManyWaiters { .. } => "too_many_waiters",
            Self::InvalidRoom { .. } => "invalid_room",
            Self::RoomNotFound { .. } => "room_not_found",
            Self::RoomExists { .. } => "room_exists",
            Self::NotAMember { .. } => "not_a_member",
            Self::NotAnAdmin { .. } => "not_an_admin",
            Self::OperatorProtected { .. } => "operator_protected",
            Self::Banned { .. } => "banned",
            Self::InvalidInvite { .. } => "invalid_invite",
            Self::RoomPaused { .. } => "room_paused",
            Self::SystemRoom { .. } => "system_room",
            Self::RoomsFull { .. } => "rooms_full",
            Self::TooManyRooms { .. } => "too_many_rooms",
            Self::RoomFull { .. } => "room_full",
            Self::InvalidTopic { .. } => "invalid_topic",
            Self::TooManyTopics { .. } => "too_many_topics",
            Self::TopicNotFound { .. } => "topic_not_found",
            Self::SignatureRequired { .. } | Self::UnsignedSend { .. } => "signature_required",
            Self::ProofRequired { .. } => "proof_required",
            Self::InvalidSignature => "invalid_signature",
            Self::SignatureOutdated => "signature_outdated",
            Self::InvalidKey => "invalid_key",
            Self::KeyRequired { .. } => "key_required",
            Self::KeyConflict { .. } => "key_conflict",
            Self::KeyInUse { .. } => "key_in_use",
            Self::StaleCounter { .. } => "stale_counter",
            Self::StaleEpoch { .. } => "stale_epoch",
            Self::NoKeyPackage { .. } => "no_key_package",
            Self::RateLimited { .. } => "rate_limited",
            Self::InboxLeased { .. } => "inbox_leased",
            Self::NotFound => "not_found",
            Self::MethodNotAllowed => "method_not_allowed",
            Self::ShuttingDown => "shutting_down",
            Self::StorageUnavailable { .. } => "storage_unavailable",
        }
    }

    /// HTTP status for the REST surface.
    pub fn http_status(&self) -> axum::http::StatusCode {
        use axum::http::StatusCode;
        match self {
            Self::InvalidName { .. }
            | Self::NumberedName { .. }
            | Self::InvalidRoom { .. }
            | Self::InvalidBody
            | Self::InvalidWait
            | Self::InvalidLease
            | Self::InvalidDescription
            | Self::InvalidRole
            | Self::InvalidCursor
            | Self::InvalidKey
            | Self::InvalidTopic { .. }
            | Self::InvalidLimit => StatusCode::BAD_REQUEST,
            Self::SignatureRequired { .. }
            | Self::UnsignedSend { .. }
            | Self::ProofRequired { .. }
            | Self::InvalidSignature
            | Self::SignatureOutdated => StatusCode::UNAUTHORIZED,
            Self::Unregistered { .. }
            | Self::RoomNotFound { .. }
            | Self::NoKeyPackage { .. }
            | Self::TopicNotFound { .. }
            | Self::NotFound => StatusCode::NOT_FOUND,
            Self::OperatorOnly
            | Self::ChiefRequired
            | Self::RoleProtected
            | Self::NotAMember { .. }
            | Self::NotAnAdmin { .. }
            | Self::OperatorProtected { .. }
            | Self::Banned { .. }
            | Self::InvalidInvite { .. }
            | Self::SystemRoom { .. }
            | Self::RoomPaused { .. } => StatusCode::FORBIDDEN,
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::QueueFull { .. }
            | Self::TooManyWaiters { .. }
            | Self::RosterFull { .. }
            | Self::RoomExists { .. }
            | Self::RoomsFull { .. }
            | Self::TooManyRooms { .. }
            | Self::RoomFull { .. }
            | Self::TooManyTopics { .. }
            | Self::KeyRequired { .. }
            | Self::KeyConflict { .. }
            | Self::KeyInUse { .. }
            | Self::IdempotencyConflict
            | Self::StaleCounter { .. }
            | Self::StaleEpoch { .. }
            | Self::InboxLeased { .. }
            | Self::NameTaken { .. } => StatusCode::CONFLICT,
            Self::StorageFull { .. } => StatusCode::INSUFFICIENT_STORAGE,
            Self::ShuttingDown | Self::StorageUnavailable { .. } => StatusCode::SERVICE_UNAVAILABLE,
            Self::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
        }
    }

    /// Serialise to the contract error body object.
    pub fn to_json(&self) -> Value {
        match self {
            Self::InvalidName { agent } => json!({ "error": self.code(), "agent": agent }),
            Self::OperatorOnly
            | Self::ChiefRequired
            | Self::RoleProtected
            | Self::IdempotencyConflict
            | Self::InvalidBody
            | Self::InvalidWait
            | Self::InvalidLease
            | Self::InvalidDescription
            | Self::InvalidRole
            | Self::InvalidCursor
            | Self::InvalidSignature
            | Self::SignatureOutdated
            | Self::InvalidKey
            | Self::InvalidLimit => json!({ "error": self.code() }),
            Self::NameTaken {
                agent,
                reason,
                suggestions,
            } => {
                let mut body = json!({
                    "error": self.code(),
                    "agent": agent,
                    "suggestions": suggestions,
                });
                match reason {
                    TakenReason::Registered => body["reason"] = json!("registered"),
                    TakenReason::Held { until } => {
                        body["reason"] = json!("held");
                        body["heldUntil"] = json!(until);
                    }
                    TakenReason::Bound { public_key } => {
                        body["reason"] = json!("bound");
                        body["publicKey"] = json!(public_key);
                    }
                }
                body
            }
            Self::NumberedName { agent, suggestions } => {
                json!({ "error": self.code(), "agent": agent, "suggestions": suggestions })
            }
            Self::Unregistered { agent, known } => {
                json!({ "error": self.code(), "agent": agent, "known": known })
            }
            Self::QueueFull { to, pending } => {
                json!({ "error": self.code(), "to": to, "pending": pending })
            }
            Self::StorageFull { pending } => json!({ "error": self.code(), "pending": pending }),
            Self::RosterFull { agents } => json!({ "error": self.code(), "agents": agents }),
            Self::TooManyWaiters { agent, waiting } => {
                json!({ "error": self.code(), "agent": agent, "waiting": waiting })
            }
            Self::KeyRequired { agent }
            | Self::KeyConflict { agent }
            | Self::ProofRequired { agent } => {
                json!({ "error": self.code(), "agent": agent })
            }
            Self::UnsignedSend { to } => json!({ "error": self.code(), "to": to }),
            Self::RateLimited { retry_after_ms } => {
                json!({ "error": self.code(), "retryAfterMs": retry_after_ms })
            }
            Self::InboxLeased {
                agent,
                retry_after_ms,
            } => json!({ "error": self.code(), "agent": agent, "retryAfterMs": retry_after_ms }),
            Self::NoKeyPackage { agent } => json!({ "error": self.code(), "agent": agent }),
            Self::StaleEpoch { room, epoch } => {
                json!({ "error": self.code(), "room": room, "epoch": epoch })
            }
            Self::StaleCounter { room, last } => {
                json!({ "error": self.code(), "room": room, "last": last })
            }
            Self::InvalidRoom { room }
            | Self::SignatureRequired { room }
            | Self::RoomNotFound { room }
            | Self::RoomExists { room }
            | Self::SystemRoom { room }
            | Self::RoomPaused { room } => json!({ "error": self.code(), "room": room }),
            Self::NotAMember { agent, room }
            | Self::KeyInUse { agent, room }
            | Self::NotAnAdmin { agent, room }
            | Self::OperatorProtected { agent, room }
            | Self::Banned { agent, room } => {
                json!({ "error": self.code(), "agent": agent, "room": room })
            }
            Self::InvalidInvite { room, reason } => {
                json!({ "error": self.code(), "room": room, "reason": reason })
            }
            Self::RoomsFull { rooms } => json!({ "error": self.code(), "rooms": rooms }),
            Self::TooManyRooms { agent, rooms } => {
                json!({ "error": self.code(), "agent": agent, "rooms": rooms })
            }
            Self::RoomFull { room, members } => {
                json!({ "error": self.code(), "room": room, "members": members })
            }
            Self::InvalidTopic { reason } => {
                json!({ "error": self.code(), "reason": reason.as_str() })
            }
            Self::TooManyTopics {
                room,
                topics,
                reason,
            } => {
                json!({ "error": self.code(), "room": room, "topics": topics, "reason": reason.as_str() })
            }
            Self::TopicNotFound { room, topic_id } => {
                json!({ "error": self.code(), "room": room, "topicId": topic_id })
            }
            Self::NotFound | Self::MethodNotAllowed => json!({ "error": self.code() }),
            Self::ShuttingDown => json!({ "error": self.code() }),
            Self::StorageUnavailable { fault } => {
                json!({ "error": self.code(), "reason": fault.as_str() })
            }
        }
    }

    /// Compact JSON string form, ready to embed in an MCP
    /// `isError: true` content block.
    pub fn to_json_string(&self) -> String {
        self.to_json().to_string()
    }
}

impl fmt::Display for MailboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code())
    }
}

impl std::error::Error for MailboxError {}
