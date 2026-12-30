//! Room-management actions executed from the TUI's Chatrooms tab.
//!
//! Actions run through the daemon's signed [`Operator`] identity (the same
//! `<data dir>/operator.key` used by the web dashboard), obeying every signed
//! room rule: the operator can manage rooms it created or rooms where an admin
//! promoted it.

use crate::bus::Bus;
use crate::dashboard::{act_with_notice, invite_ttl, operator::Operator};
use crate::errors::MailboxError;
use crate::invite::SignedInvite;
use crate::names::{AgentName, RoomName};
use crate::signed::{hex_decode, PublicKey, SignedOp};

/// A room-management command initiated from the TUI Chatrooms tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomAction {
    /// Send signed chat as the operator. Any member may post unless paused.
    SendMessage {
        /// Destination room.
        room: String,
        /// Plaintext body. The daemon cannot send to an encrypted group.
        text: String,
    },
    /// Pause posting by participants and block new joins (admins only).
    PauseRoom {
        /// Target room.
        room: String,
        /// Optional explanation to members. Leave empty to omit it.
        reason: String,
    },
    /// Allow participants to post and agents to join again (admins only).
    ResumeRoom {
        /// Target room.
        room: String,
    },
    /// Create a room with an operator-provided description.
    CreateDescribedRoom {
        /// New room name.
        room: String,
        /// True for a public room, false for an invite-only room.
        public: bool,
        /// What the room is for.
        description: String,
    },
    /// Issue a single-use token with a limited lifetime.
    CreateExpiringToken {
        /// Target room.
        room: String,
        /// Registered agent whose public key may redeem the token, or any agent.
        agent: Option<String>,
        /// Lifetime in seconds, from one second through 366 days.
        expires_in_secs: u64,
    },
    /// Invalidate a single outstanding invite without removing any member.
    RevokeToken {
        /// Target room.
        room: String,
        /// Signed `mci1.` or `mci2.` invite or its 32-digit hexadecimal invite id.
        token: String,
    },
    /// Invite a registered, keyed agent by name (`SignedOp::Invite`).
    InviteAgent {
        /// Target room name.
        room: String,
        /// Registered agent name to invite.
        agent: String,
    },
    /// Mint a one-time `mci1.…` or `mci2.…` invite token for a room (bearer when `agent`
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

impl RoomAction {
    /// The destination fixed when the operator chose the action.
    pub(super) fn room(&self) -> &str {
        match self {
            Self::SendMessage { room, .. }
            | Self::PauseRoom { room, .. }
            | Self::ResumeRoom { room }
            | Self::CreateDescribedRoom { room, .. }
            | Self::CreateExpiringToken { room, .. }
            | Self::RevokeToken { room, .. }
            | Self::InviteAgent { room, .. }
            | Self::CreateInviteToken { room, .. }
            | Self::KickPeer { room, .. }
            | Self::BanPeer { room, .. }
            | Self::UnbanPeer { room, .. }
            | Self::PromotePeer { room, .. }
            | Self::DemotePeer { room, .. }
            | Self::CreateRoom { room, .. }
            | Self::JoinRoom { room }
            | Self::LeaveRoom { room }
            | Self::DeleteRoom { room } => room,
        }
    }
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
        /// The `mci1.…` or `mci2.…` invite token string.
        token: String,
    },
}

async fn bound_key(bus: &Bus, agent: &AgentName) -> Result<Option<PublicKey>, MailboxError> {
    Ok(bus
        .agent_key(agent)
        .await?
        .and_then(|b| b.public_key.parse().ok()))
}

/// Why the operator cannot be taken out of a room it runs.
pub(super) fn operator_protected(operator: &str, room: &str) -> String {
    format!("{operator} is the operator: nobody can remove, ban or demote it in #{room}")
}

fn format_room_error(operator: &Operator, room: &str, err: MailboxError) -> String {
    match err {
        // Every non-create action checks `bus.room_encrypted` first, so a
        // subsequent `RoomNotFound` comes from private-room existence hiding
        // when the operator is not a member of that room. Only rewrite
        // `NotAMember` when the operator itself is missing, not a target peer.
        MailboxError::OperatorProtected { .. } => {
            operator_protected(operator.name().as_str(), room)
        }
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

async fn create(
    bus: &Bus,
    operator: &Operator,
    room: String,
    public: bool,
    description: String,
) -> Result<RoomActionOutcome, String> {
    let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
    let op = SignedOp::Create {
        description,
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

async fn issue_token(
    bus: &Bus,
    operator: &Operator,
    room: String,
    agent: Option<String>,
    seconds: Option<u64>,
) -> Result<RoomActionOutcome, String> {
    let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
    check_not_encrypted(bus, &room)?;
    let ttl = invite_ttl(seconds)
        .map_err(|_| "invite lifetime must be between 1 second and 366 days".to_string())?;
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
        .issue_invite(bus, &room, audience.as_ref().map(|(_, k)| *k), ttl)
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

async fn change_pause(
    bus: &Bus,
    operator: &Operator,
    room: &str,
    reason: Option<&str>,
) -> Result<RoomActionOutcome, String> {
    let room = RoomName::parse(room).map_err(|e| e.to_string())?;
    check_room_exists(bus, &room)?;
    let (op, verb) = if reason.is_some() {
        (SignedOp::Pause, "paused")
    } else {
        (SignedOp::Resume, "resumed")
    };
    act_with_notice(bus, operator, &room, op, reason)
        .await
        .map_err(|e| format_room_error(operator, room.as_str(), e))?;
    Ok(RoomActionOutcome::Message(format!("{verb} #{room}")))
}

/// Sign and apply `action` on `bus` as `operator`.
///
/// # Errors
///
/// Returns an operator-facing error string when the room or agent name is
/// invalid, the action is unavailable in an encrypted room, or the daemon
/// rejects the operation (including membership and admin checks).
pub async fn execute_room_action(
    bus: &Bus,
    operator: &Operator,
    action: RoomAction,
) -> Result<RoomActionOutcome, String> {
    match action {
        RoomAction::CreateRoom { room, public } => {
            create(bus, operator, room, public, String::new()).await
        }
        RoomAction::CreateDescribedRoom {
            room,
            public,
            description,
        } => create(bus, operator, room, public, description).await,
        RoomAction::SendMessage { text, .. } if crate::broadcast::parse(&text).is_some() => {
            let body = crate::broadcast::parse(&text).unwrap_or_default();
            let report = operator
                .broadcast(bus, body)
                .await
                .map_err(|e| e.to_string())?;
            Ok(RoomActionOutcome::Message(report.summary()))
        }
        RoomAction::SendMessage { room, text } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_not_encrypted(bus, &room)?;
            operator
                .act(bus, &room, SignedOp::Send { body: text })
                .await
                .map_err(|e| e.to_string())?;
            Ok(RoomActionOutcome::Message(format!(
                "sent to #{room} as {}",
                operator.name()
            )))
        }
        RoomAction::PauseRoom { room, reason } => {
            change_pause(bus, operator, &room, Some(&reason)).await
        }
        RoomAction::ResumeRoom { room } => change_pause(bus, operator, &room, None).await,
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
            issue_token(bus, operator, room, agent, None).await
        }
        RoomAction::CreateExpiringToken {
            room,
            agent,
            expires_in_secs,
        } => issue_token(bus, operator, room, agent, Some(expires_in_secs)).await,
        RoomAction::RevokeToken { room, token } => {
            let room = RoomName::parse(&room).map_err(|e| e.to_string())?;
            check_not_encrypted(bus, &room)?;
            let id = revoke_id(&room, &token)?;
            operator
                .act(bus, &room, SignedOp::RevokeInvite { id })
                .await
                .map_err(|e| format_room_error(operator, room.as_str(), e))?;
            Ok(RoomActionOutcome::Message(format!(
                "revoked invite to #{room}"
            )))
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

/// The invite id a Revoke names: a signed `mci1.` or `mci2.` token for `room`
/// (checked for a good issuer signature and the right room), or a 32-digit
/// hexadecimal id.
fn revoke_id(room: &RoomName, token: &str) -> Result<[u8; crate::invite::ID_LEN], String> {
    let token = token.trim();
    if SignedInvite::has_token_prefix(token) {
        let signed = token.parse::<SignedInvite>().map_err(|e| e.to_string())?;
        signed.verify().map_err(|e| e.to_string())?;
        if !signed.invite.room.eq_ignore_ascii_case(room.as_str()) {
            return Err(format!("invite is for a different room than #{room}"));
        }
        return Ok(signed.invite.id);
    }
    hex_decode(token)
        .map_err(|_| "expected an invite token or a 32-digit hex invite id".to_string())
}

#[cfg(test)]
mod revoke_tests {
    use super::*;
    use crate::invite::Invite;
    use crate::signed::{HomeId, Keypair};

    fn invite(room: &str, home: Option<HomeId>) -> (SignedInvite, Keypair) {
        let keys = Keypair::from_seed([7; 32]);
        let invite = Invite {
            id: [9; 16],
            room: room.to_string(),
            issuer: "operator".to_string(),
            issuer_key: keys.public(),
            audience: None,
            expires_ms: None,
            home,
        };
        (invite.sign(&keys), keys)
    }

    /// Revoke accepts a home-bound `mci2.` token as well as `mci1.` and a raw
    /// id, and refuses a token for another room.
    #[test]
    fn test_revoke_accepts_both_token_versions_and_raw_ids() {
        let room = RoomName::parse("ops").expect("room");
        let (v1, _) = invite("ops", None);
        let (v2, _) = invite("ops", Some(HomeId::from_bytes([3; 32])));
        assert!(v2.to_token().starts_with("mci2."));
        assert_eq!(revoke_id(&room, &v1.to_token()).expect("v1"), [9; 16]);
        assert_eq!(revoke_id(&room, &v2.to_token()).expect("v2"), [9; 16]);
        assert_eq!(
            revoke_id(&room, &crate::signed::hex_encode(&[9u8; 16])).expect("raw"),
            [9; 16]
        );
        let (other, _) = invite("other", Some(HomeId::from_bytes([3; 32])));
        assert!(revoke_id(&room, &other.to_token()).is_err());
    }
}
