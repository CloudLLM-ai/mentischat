//! Room-management actions executed from the TUI's Chatrooms tab.
//!
//! Actions run through the daemon's signed [`Operator`] identity (the same
//! `<data dir>/operator.key` used by the web dashboard), obeying every signed
//! room rule: the operator can manage rooms it created or rooms where an admin
//! promoted it.

use crate::bus::Bus;
use crate::dashboard::operator::Operator;
use crate::errors::MailboxError;
use crate::names::{AgentName, RoomName};
use crate::signed::{PublicKey, SignedOp};

/// A room-management command initiated from the TUI Chatrooms tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomAction {
    /// Invite a registered, keyed agent by name (`SignedOp::Invite`).
    InviteAgent {
        /// Target room name.
        room: String,
        /// Registered agent name to invite.
        agent: String,
    },
    /// Mint a one-time `mci1.…` invite token for a room (bearer when `agent`
    /// is `None`, or bound to `agent`'s public key when `Some`).
    CreateInviteToken {
        /// Target room name.
        room: String,
        /// Optional agent name to bind the token to.
        agent: Option<String>,
    },
    /// Kick a peer from a room (`SignedOp::Remove`).
    KickPeer {
        /// Target room name.
        room: String,
        /// Peer to remove.
        agent: String,
    },
    /// Ban a peer (and its bound key, if any) from a room (`SignedOp::Ban`).
    BanPeer {
        /// Target room name.
        room: String,
        /// Peer to ban.
        agent: String,
    },
    /// Unban a peer from a room (`SignedOp::Unban`).
    UnbanPeer {
        /// Target room name.
        room: String,
        /// Peer to unban.
        agent: String,
    },
    /// Promote a member to room admin (`SignedOp::Promote`).
    PromotePeer {
        /// Target room name.
        room: String,
        /// Member to promote.
        agent: String,
    },
    /// Demote a room admin back to participant (`SignedOp::Demote`).
    DemotePeer {
        /// Target room name.
        room: String,
        /// Admin to demote.
        agent: String,
    },
    /// Create a new signed room with the operator as its admin.
    CreateRoom {
        /// New room name.
        room: String,
        /// True for a public room; false for a private invite-only room.
        public: bool,
    },
    /// Delete a signed room for everyone (`SignedOp::DeleteRoom`, admins only).
    DeleteRoom {
        /// Room to delete.
        room: String,
    },
    /// Join a room as the operator (`SignedOp::Join`): accepts an invitation,
    /// or joins a public room. The same signed op the web dashboard sends.
    JoinRoom {
        /// Room to join.
        room: String,
    },
    /// Leave a room as the operator (`SignedOp::Leave`).
    LeaveRoom {
        /// Room to leave.
        room: String,
    },
}

/// Result of a successful [`RoomAction`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomActionOutcome {
    /// Operator-facing confirmation message.
    Message(String),
    /// A one-time invite token was minted; the TUI copies `token` to the
    /// clipboard automatically.
    InviteToken {
        /// Operator-facing summary.
        message: String,
        /// The `mci1.…` invite token string.
        token: String,
    },
}

async fn bound_key(bus: &Bus, agent: &AgentName) -> Result<Option<PublicKey>, MailboxError> {
    Ok(bus
        .agent_key(agent)
        .await?
        .and_then(|b| b.public_key.parse().ok()))
}

fn format_room_error(operator: &Operator, room: &str, err: MailboxError) -> String {
    match err {
        // Every non-create action checks `bus.room_encrypted` first, so a
        // subsequent `RoomNotFound` comes from private-room existence hiding
        // when the operator is not a member of that room. Only rewrite
        // `NotAMember` when the operator itself is missing, not a target peer.
        MailboxError::NotAnAdmin { .. } | MailboxError::RoomNotFound { .. } => format!(
            "{} is not an admin of #{room} (ask a room admin to invite & promote {}, or have them mint the invite)",
            operator.name(),
            operator.name()
        ),
        MailboxError::NotAMember { ref agent, .. }
            if agent.eq_ignore_ascii_case(operator.name().as_str()) =>
        {
            format!(
                "{} is not an admin of #{room} (ask a room admin to invite & promote {}, or have them mint the invite)",
                operator.name(),
                operator.name()
            )
        }
        other => other.to_string(),
    }
}

/// Sign and apply `action` on `bus` as `operator`.
///
/// # Errors
///
/// Returns an operator-facing error string when the room or agent name is
/// invalid, the room is end-to-end encrypted, the target lacks a bound key, or
/// the operator is not an admin of the room.
pub async fn execute_room_action(
    bus: &Bus,
    operator: &Operator,
    action: RoomAction,
) -> Result<RoomActionOutcome, String> {
    match action {
        RoomAction::CreateRoom { room, public } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            let op = SignedOp::Create {
                description: String::new(),
                public,
            };
            operator
                .act(bus, &room, op)
                .await
                .map_err(|e| format_room_error(operator, room.as_str(), e))?;
            let kind = if public { "public" } else { "private" };
            Ok(RoomActionOutcome::Message(format!(
                "created {kind} room #{room} (you are admin)"
            )))
        }
        RoomAction::InviteAgent { room, agent } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_not_encrypted(bus, &room)?;
            let invitee = AgentName::parse(&agent).map_err(|e| e.to_string())?;
            let invitee_key = bound_key(bus, &invitee)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("{invitee} has no registered public key"))?;
            operator
                .act(
                    bus,
                    &room,
                    SignedOp::Invite {
                        invitee: invitee.to_string(),
                        invitee_key,
                    },
                )
                .await
                .map_err(|e| format_room_error(operator, room.as_str(), e))?;
            Ok(RoomActionOutcome::Message(format!(
                "invited {invitee} to #{room}"
            )))
        }
        RoomAction::CreateInviteToken { room, agent } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_not_encrypted(bus, &room)?;
            let audience = match agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(name) => {
                    let target = AgentName::parse(name).map_err(|e| e.to_string())?;
                    let key = bound_key(bus, &target)
                        .await
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| format!("{target} has no registered public key"))?;
                    Some((target.to_string(), key))
                }
                None => None,
            };
            let signed = operator
                .issue_invite(bus, &room, audience.as_ref().map(|(_, k)| *k), None)
                .await
                .map_err(|e| format_room_error(operator, room.as_str(), e))?;
            let token = signed.to_token();
            let who = match audience {
                Some((name, _)) => format!("for {name}"),
                None => "bearer (one-time)".to_string(),
            };
            Ok(RoomActionOutcome::InviteToken {
                message: format!("minted #{room} invite token ({who})"),
                token,
            })
        }
        RoomAction::KickPeer { room, agent } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_not_encrypted(bus, &room)?;
            let target = AgentName::parse(&agent).map_err(|e| e.to_string())?;
            operator
                .act(
                    bus,
                    &room,
                    SignedOp::Remove {
                        target: target.to_string(),
                    },
                )
                .await
                .map_err(|e| format_room_error(operator, room.as_str(), e))?;
            Ok(RoomActionOutcome::Message(format!(
                "revoked access: kicked {target} from #{room}"
            )))
        }
        RoomAction::BanPeer { room, agent } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_not_encrypted(bus, &room)?;
            let target = AgentName::parse(&agent).map_err(|e| e.to_string())?;
            let target_key = match bound_key(bus, &target).await {
                Ok(key) => key,
                Err(MailboxError::Unregistered { .. }) => None,
                Err(e) => return Err(e.to_string()),
            };
            operator
                .act(
                    bus,
                    &room,
                    SignedOp::Ban {
                        target: target.to_string(),
                        target_key,
                    },
                )
                .await
                .map_err(|e| format_room_error(operator, room.as_str(), e))?;
            Ok(RoomActionOutcome::Message(format!(
                "revoked access: banned {target} from #{room}"
            )))
        }
        RoomAction::UnbanPeer { room, agent } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_not_encrypted(bus, &room)?;
            let target = AgentName::parse(&agent).map_err(|e| e.to_string())?;
            operator
                .act(
                    bus,
                    &room,
                    SignedOp::Unban {
                        target: target.to_string(),
                    },
                )
                .await
                .map_err(|e| format_room_error(operator, room.as_str(), e))?;
            Ok(RoomActionOutcome::Message(format!(
                "unbanned {target} in #{room}"
            )))
        }
        RoomAction::PromotePeer { room, agent } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_room_exists(bus, &room)?;
            let target = AgentName::parse(&agent).map_err(|e| e.to_string())?;
            operator
                .act(
                    bus,
                    &room,
                    SignedOp::Promote {
                        target: target.to_string(),
                    },
                )
                .await
                .map_err(|e| format_room_error(operator, room.as_str(), e))?;
            Ok(RoomActionOutcome::Message(format!(
                "promoted {target} to admin in #{room}"
            )))
        }
        RoomAction::DemotePeer { room, agent } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_room_exists(bus, &room)?;
            let target = AgentName::parse(&agent).map_err(|e| e.to_string())?;
            operator
                .act(
                    bus,
                    &room,
                    SignedOp::Demote {
                        target: target.to_string(),
                    },
                )
                .await
                .map_err(|e| format_room_error(operator, room.as_str(), e))?;
            Ok(RoomActionOutcome::Message(format!(
                "demoted {target} in #{room}"
            )))
        }
        RoomAction::JoinRoom { room } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_not_encrypted_for_join(bus, &room)?;
            operator
                .act(bus, &room, SignedOp::Join)
                .await
                .map_err(|e| format_join_error(operator, room.as_str(), e))?;
            Ok(RoomActionOutcome::Message(format!(
                "joined #{room} as {}",
                operator.name()
            )))
        }
        RoomAction::LeaveRoom { room } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_room_exists(bus, &room)?;
            operator
                .act(bus, &room, SignedOp::Leave)
                .await
                .map_err(|e| e.to_string())?;
            Ok(RoomActionOutcome::Message(format!(
                "left #{room} ({} is no longer a member)",
                operator.name()
            )))
        }
        RoomAction::DeleteRoom { room } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_room_exists(bus, &room)?;
            operator
                .act(bus, &room, SignedOp::DeleteRoom)
                .await
                .map_err(|e| format_room_error(operator, room.as_str(), e))?;
            Ok(RoomActionOutcome::Message(format!("deleted room #{room}")))
        }
    }
}

fn check_not_encrypted_for_join(bus: &Bus, room: &RoomName) -> Result<(), String> {
    match bus.room_encrypted(room).map_err(|e| e.to_string())? {
        Some(true) => Err(format!(
            "#{room} is end-to-end encrypted: joining is done by a member's client (mentischat client), not the TUI"
        )),
        Some(false) => Ok(()),
        None => Err(format!("room '{room}' not found")),
    }
}

/// Explain a refused join in terms of what the operator can do next, rather
/// than the admin-centric message the management actions use.
fn format_join_error(operator: &Operator, room: &str, err: MailboxError) -> String {
    match err {
        MailboxError::RoomNotFound { .. } => format!(
            "#{room} is private and {} is not invited (ask a room admin to invite {})",
            operator.name(),
            operator.name()
        ),
        other => other.to_string(),
    }
}

fn check_room_exists(bus: &Bus, room: &RoomName) -> Result<(), String> {
    match bus.room_encrypted(room).map_err(|e| e.to_string())? {
        Some(_) => Ok(()),
        None => Err(format!("room '{room}' not found")),
    }
}

fn check_not_encrypted(bus: &Bus, room: &RoomName) -> Result<(), String> {
    match bus.room_encrypted(room).map_err(|e| e.to_string())? {
        Some(true) => {
            Err("end-to-end encrypted rooms are managed by their members' clients".to_string())
        }
        Some(false) => Ok(()),
        None => Err(format!("room '{room}' not found")),
    }
}
