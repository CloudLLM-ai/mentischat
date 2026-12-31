//! Persistence of signed rooms: the signed records themselves, replayed and
//! re-verified on restore.
//!
//! A signed room's state (members, pinned keys, admins, bans, invitations, pending
//! Welcomes, epoch) is not saved as such. What is saved is the **journal**, the
//! signed operations that built it, each with the signer's key and signature,
//! plus the counter watermarks. On restore the journal is replayed from an empty
//! room through the same rules the live daemon applies, and every signature is
//! checked again, so a snapshot edited on disk cannot add a member, change an
//! admin, lift a ban, move an epoch or raise a pinned key: the first record that does not
//! verify or does not follow from the ones before rejects that room (and only
//! that room).
//!
//! The journal holds the membership operations, the Commit sends (which carry
//! the epoch chain; the epoch is rebuilt by counting them from 0) and the latest
//! Welcome per invitee. Ordinary messages are not journaled; their envelopes
//! are in the room's retained log, and each is re-verified too. Counter
//! watermarks are saved and restored as the maximum of what was saved and what
//! the verified records show, so a replay cannot be reopened by lowering one
//! number in the file unless every message that raised it has also left the
//! retained log (the residual risk, noted in `docs/SIGNED_ROOMS.md`).
//!
//! A room whose journal outgrows [`MAX_JOURNAL`] records is not saved at all,
//! the same fail-closed rule as before persistence existed: it ends with the
//! process rather than coming back partly.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::signed::{SignedState, MAX_WATERMARKS};
use super::{validate_description, MAX_BODY_BYTES, MAX_ROOM_MEMBERS};
use crate::names::AgentName;
use crate::signed::{
    hex_decode, hex_decode_vec, hex_encode, mls_commit_epoch, verify_stored, Envelope, HomeId,
    OpKind, PublicKey, Signature, SignedOp,
};

/// The `kind` of [`OpRec::dropped`].
const DROPPED: &str = "drop";
/// The `kind` of [`OpRec::rotated`].
const ROTATED: &str = "rotate_key";
/// Kinds a development build wrote as unsigned grants to the operator. They
/// are ignored when read and never grant anything: the operator's place in a
/// room is its own signed `adopt`.
const OBSOLETE_KINDS: [&str; 2] = ["operator", "operator_revoked"];

/// Most journal records a signed room keeps; past it the room is not saved.
pub(super) const MAX_JOURNAL: usize = 8192;

/// Journal slots kept back from every record that is not the operator's
/// `adopt`: an adopt seats the daemon's administrator, and it is journaled at
/// most once per operator key and room (a repeat is refused as a no-op), so a
/// handful of slots always remain for it.
pub(super) const ADOPT_TAIL: usize = 32;
/// Most Welcome bytes a room holds (see `signed.rs`).
const MAX_ROOM_WELCOME_BYTES: usize = 1024 * 1024;

/// One signed operation as saved: who, under which key, at which counter, with
/// which signature, and the operation's own fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct OpRec {
    /// The signer's roster name.
    pub agent: String,
    /// The signer's public key, hex.
    pub key: String,
    /// The signed counter.
    pub counter: u64,
    /// The signature, hex.
    pub signature: String,
    /// The operation: `create`, `invite`, `join`, `leave`, `remove`,
    /// `promote`, `demote`, `ban`, `unban`, `pause`, `resume`, `welcome` or `send` (a Commit); or
    /// `adopt` (the operator's seat), or the daemon's own unsigned record
    /// `drop` (`target` left the roster).
    pub kind: String,
    pub description: Option<String>,
    /// `create`: set, and true, for a public room.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
    /// `create`: set, and true, for an end-to-end encrypted room.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure: Option<bool>,
    pub invitee: Option<String>,
    pub invitee_key: Option<String>,
    pub target: Option<String>,
    /// `ban`: the key banned with the name, hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_key: Option<String>,
    /// A Welcome, hex.
    pub welcome: Option<String>,
    /// A Commit message body.
    pub body: Option<String>,
    /// `redeem`: the invite token presented, in its text form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// `revoke_invite`: the invite's id, hex.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_id: Option<String>,
}

impl OpRec {
    /// The record of `op` signed by `agent` (key `key`) at `counter`.
    pub(super) fn new(
        agent: &str,
        key: &PublicKey,
        counter: u64,
        signature: &Signature,
        op: &SignedOp,
    ) -> Self {
        let mut rec = Self {
            agent: agent.to_string(),
            key: key.to_hex(),
            counter,
            signature: signature.to_hex(),
            kind: op.kind().as_str().to_string(),
            description: None,
            public: None,
            secure: None,
            invitee: None,
            invitee_key: None,
            target: None,
            target_key: None,
            welcome: None,
            body: None,
            token: None,
            invite_id: None,
        };
        match op {
            SignedOp::Create {
                description,
                public,
            } => {
                rec.description = Some(description.clone());
                rec.public = public.then_some(true);
            }
            SignedOp::Invite {
                invitee,
                invitee_key,
            } => {
                rec.invitee = Some(invitee.clone());
                rec.invitee_key = Some(invitee_key.to_hex());
            }
            SignedOp::CreateSecure { description } => {
                rec.description = Some(description.clone());
                rec.secure = Some(true);
            }
            SignedOp::Join
            | SignedOp::Leave
            | SignedOp::Adopt
            | SignedOp::Pause
            | SignedOp::Resume
            | SignedOp::DeleteRoom => {}
            SignedOp::Remove { target }
            | SignedOp::Promote { target }
            | SignedOp::Demote { target }
            | SignedOp::Unban { target } => rec.target = Some(target.clone()),
            SignedOp::Ban { target, target_key } => {
                rec.target = Some(target.clone());
                rec.target_key = target_key.map(|k| k.to_hex());
            }
            SignedOp::Welcome { target, welcome } => {
                rec.target = Some(target.clone());
                rec.welcome = Some(hex_encode(welcome));
            }
            SignedOp::Send { body } => rec.body = Some(body.clone()),
            SignedOp::Redeem { token } => rec.token = Some(token.to_token()),
            SignedOp::RevokeInvite { id } => rec.invite_id = Some(hex_encode(id)),
        }
        rec
    }

    /// The daemon's record that the member `name` (folded) left the room
    /// because it left the roster. Unsigned: it can only take a member out,
    /// which someone able to edit the snapshot can do anyway by dropping the
    /// member from it.
    pub(super) fn dropped(name: &str) -> Self {
        Self {
            agent: String::new(),
            key: String::new(),
            counter: 0,
            signature: String::new(),
            kind: DROPPED.to_string(),
            description: None,
            public: None,
            secure: None,
            invitee: None,
            invitee_key: None,
            target: Some(name.to_string()),
            target_key: None,
            welcome: None,
            body: None,
            token: None,
            invite_id: None,
        }
    }

    /// The record that the member, invitee or banned name `agent` replaced
    /// its key: `key` is the old key and `target_key` the new one, and the
    /// signature is the old key's over
    /// [`rotate_key_payload`](crate::signed::rotate_key_payload), which does
    /// not name a room, so one rotation is journaled in every room it touches.
    pub(super) fn rotated(agent: &str, rotation: &super::keyring::Rotation) -> Self {
        Self {
            agent: agent.to_string(),
            key: rotation.old.to_hex(),
            counter: rotation.counter,
            signature: rotation.signature.to_hex(),
            kind: ROTATED.to_string(),
            description: None,
            public: None,
            secure: None,
            invitee: None,
            invitee_key: None,
            target: None,
            target_key: Some(rotation.new.to_hex()),
            welcome: None,
            body: None,
            token: None,
            invite_id: None,
        }
    }

    /// Whether every optional field set on this record belongs to `kind`.
    ///
    /// [`OpRec::new`] sets only the fields its operation signs, so a record
    /// carrying another one was not written by this daemon. It is refused
    /// rather than ignored: a stray field is not covered by the signature, and
    /// a journal that verifies should have exactly the bytes that were signed.
    fn has_only_fields_of(&self, kind: OpKind) -> bool {
        let targeted = matches!(
            kind,
            OpKind::Remove
                | OpKind::Promote
                | OpKind::Demote
                | OpKind::Ban
                | OpKind::Unban
                | OpKind::Welcome
        );
        let allowed = |field: bool, set: bool| field || !set;
        allowed(kind == OpKind::Create, self.description.is_some())
            && allowed(kind == OpKind::Create, self.public.is_some())
            && allowed(kind == OpKind::Create, self.secure.is_some())
            && self.secure != Some(false)
            && !(self.secure == Some(true) && self.public.is_some())
            && allowed(kind == OpKind::Invite, self.invitee.is_some())
            && allowed(kind == OpKind::Invite, self.invitee_key.is_some())
            && allowed(targeted, self.target.is_some())
            && allowed(kind == OpKind::Ban, self.target_key.is_some())
            && allowed(kind == OpKind::Welcome, self.welcome.is_some())
            && allowed(kind == OpKind::Send, self.body.is_some())
            && allowed(kind == OpKind::Redeem, self.token.is_some())
            && allowed(kind == OpKind::RevokeInvite, self.invite_id.is_some())
            // Only `Some(true)` is ever written: a private room has no flag.
            && self.public != Some(false)
    }

    /// The operation, key and signature this record holds, or `None` when a
    /// field is missing or malformed.
    fn decode(&self) -> Option<(SignedOp, PublicKey, Signature)> {
        let key = self.key.parse().ok()?;
        let signature = self.signature.parse().ok()?;
        let kind: OpKind = self.kind.parse().ok()?;
        let text = |f: &Option<String>| f.clone();
        if !self.has_only_fields_of(kind) {
            return None;
        }
        let op = match kind {
            OpKind::Create if self.secure == Some(true) => SignedOp::CreateSecure {
                description: text(&self.description)?,
            },
            OpKind::Create => SignedOp::Create {
                description: text(&self.description)?,
                public: self.public == Some(true),
            },
            OpKind::Adopt => SignedOp::Adopt,
            OpKind::Invite => SignedOp::Invite {
                invitee: text(&self.invitee)?,
                invitee_key: self.invitee_key.as_deref()?.parse().ok()?,
            },
            OpKind::Join => SignedOp::Join,
            OpKind::Pause => SignedOp::Pause,
            OpKind::Resume => SignedOp::Resume,
            OpKind::Leave => SignedOp::Leave,
            OpKind::Remove => SignedOp::Remove {
                target: text(&self.target)?,
            },
            OpKind::Promote => SignedOp::Promote {
                target: text(&self.target)?,
            },
            OpKind::Demote => SignedOp::Demote {
                target: text(&self.target)?,
            },
            OpKind::Ban => SignedOp::Ban {
                target: text(&self.target)?,
                target_key: match &self.target_key {
                    None => None,
                    Some(k) => Some(k.parse().ok()?),
                },
            },
            OpKind::Unban => SignedOp::Unban {
                target: text(&self.target)?,
            },
            OpKind::Welcome => SignedOp::Welcome {
                target: text(&self.target)?,
                welcome: hex_decode_vec(self.welcome.as_deref()?).ok()?,
            },
            OpKind::Send => SignedOp::Send {
                body: text(&self.body)?,
            },
            OpKind::Redeem => SignedOp::Redeem {
                token: Box::new(self.token.as_deref()?.parse().ok()?),
            },
            OpKind::RevokeInvite => SignedOp::RevokeInvite {
                id: hex_decode(self.invite_id.as_deref()?).ok()?,
            },
            OpKind::RegisterKey
            | OpKind::PublishKeyPackages
            | OpKind::Reclaim
            | OpKind::Deregister
            | OpKind::SetRole
            | OpKind::SetTopic
            | OpKind::CloseTopic
            | OpKind::RotateKey
            | OpKind::DeleteRoom
            | OpKind::Direct => return None,
        };
        Some((op, key, signature))
    }
}

/// A signed room as saved.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SignedRec {
    /// The signed operations that built the room, in order.
    pub journal: Vec<OpRec>,
    /// Highest counter each key has signed, `(key hex, counter)`.
    pub watermarks: Vec<(String, u64)>,
}

/// A signed room rebuilt from its record.
pub(super) struct Replayed {
    /// The rebuilt state; the caller trims it to the members it seats.
    pub state: SignedState,
    /// The description the room was created with.
    pub description: Option<String>,
    /// Whether the room is public.
    pub public: bool,
}

impl SignedState {
    /// The record to save, or `None` when the journal overflowed.
    pub(super) fn to_rec(&self) -> Option<SignedRec> {
        if self.overflow {
            return None;
        }
        Some(self.to_rec_unchecked())
    }

    /// The journal as it is, overflow or not: for the copy of a room that
    /// can no longer be saved and is set aside whole, never restored.
    pub(super) fn to_rec_unchecked(&self) -> SignedRec {
        let mut watermarks: Vec<(String, u64)> = self
            .watermarks
            .iter()
            .map(|(k, c)| (k.to_hex(), *c))
            .collect();
        watermarks.sort_unstable();
        SignedRec {
            journal: self.journal.clone(),
            watermarks,
        }
    }

    /// Append `entry` to the journal, or mark the room too long to save.
    pub(super) fn record(&mut self, entry: &OpRec) {
        if self.journal.len() >= MAX_JOURNAL {
            self.overflow = true;
        } else {
            self.journal.push(entry.clone());
        }
    }

    /// The counter the room was founded with, from its first record.
    pub(super) fn founded_at(&self) -> Option<u64> {
        self.journal
            .first()
            .filter(|r| r.kind == "create")
            .map(|r| r.counter)
    }

    /// Drop the journaled Welcomes for `target` (folded): they are superseded or
    /// consumed, and the state they would rebuild is gone.
    pub(super) fn forget_welcomes(&mut self, target: &str) {
        self.journal.retain(|r| {
            !(r.kind == "welcome"
                && r.target
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case(target)))
        });
    }
}

/// Rebuild the room `room` from `rec`, verifying everything, or say why it
/// cannot be trusted. `retained` is the room's retained messages as
/// `(sender, body)`; each must be a validly signed envelope by a key the
/// journal knows.
pub(super) fn replay(
    room: &str,
    rec: &SignedRec,
    retained: &[(&str, &str)],
    operators: &[PublicKey],
    homes: &[HomeId],
) -> Result<Replayed, &'static str> {
    replay_with(room, rec, retained, operators, homes, &HashSet::new())
}

/// [`replay`] where the retained messages may also be signed by `extra`: keys
/// the journal does not name. A system room's members are seated from the
/// roster, not from records, so their keys are vouched for by the caller (see
/// [`verified_retained`]).
pub(super) fn replay_with(
    room: &str,
    rec: &SignedRec,
    retained: &[(&str, &str)],
    operators: &[PublicKey],
    homes: &[HomeId],
    extra: &HashSet<PublicKey>,
) -> Result<Replayed, &'static str> {
    if rec.journal.len() > MAX_JOURNAL {
        return Err("journal too long");
    }
    let mut state = SignedState::empty();
    state.replaying = true;
    let mut description = None;
    let mut seen_keys: HashSet<PublicKey> = HashSet::new();
    for (index, record) in rec.journal.iter().enumerate() {
        if OBSOLETE_KINDS.contains(&record.kind.as_str()) {
            // An unsigned grant from a development build: it grants nothing.
            if index == 0 {
                return Err("first record is not create");
            }
            continue;
        }
        if [DROPPED, ROTATED].contains(&record.kind.as_str()) {
            if index == 0 {
                return Err("first record is not create");
            }
            match record.kind.as_str() {
                DROPPED => replay_dropped(&mut state, record)?,
                _ => {
                    let new = replay_rotated(&mut state, record, homes)?;
                    seen_keys.insert(new);
                }
            }
            state.journal.push(record.clone());
            if state.pins.len() + state.invitations.len() > MAX_ROOM_MEMBERS {
                return Err("room over its limits");
            }
            continue;
        }
        let (op, key, signature) = record.decode().ok_or("malformed record")?;
        let agent = AgentName::parse(&record.agent).map_err(|_| "bad agent name")?;
        if !verify_stored(&key, &signature, homes, |b| {
            op.payload_for(b, room, agent.as_str(), record.counter)
        }) {
            return Err("signature does not verify");
        }
        if state
            .watermarks
            .get(&key)
            .is_some_and(|&last| record.counter <= last)
        {
            return Err("counter does not increase");
        }
        let name = agent.folded();
        if let SignedOp::Create { description: d, .. } | SignedOp::CreateSecure { description: d } =
            &op
        {
            if index != 0 {
                return Err("create is not first");
            }
            description = Some(validate_description(d.clone()).map_err(|_| "bad description")?)
                .filter(|d| !d.is_empty());
            state.public = matches!(op, SignedOp::Create { public: true, .. });
            state.secure = matches!(op, SignedOp::CreateSecure { .. });
            state.seat(&name, key);
            if !state.secure && operators.contains(&key) {
                // A room an operator key founded is that operator's own.
                state.mark_adopted(&name, key);
            }
            state.admins.insert(name);
        } else if index == 0 {
            return Err("first record is not create");
        } else {
            apply(&mut state, room, &name, &op, key, operators)?;
        }
        state.watermarks.insert(key, record.counter);
        seen_keys.insert(key);
        state.journal.push(record.clone());
        if state.watermarks.len() > MAX_WATERMARKS
            || state.pins.len() + state.invitations.len() > MAX_ROOM_MEMBERS
        {
            return Err("room over its limits");
        }
    }
    if state.pins.is_empty() {
        return Err("room has no members");
    }
    seen_keys.extend(extra.iter().copied());
    verify_retained(room, retained, &seen_keys, homes, &mut state)?;
    merge_saved_watermarks(&mut state, &rec.watermarks)?;
    state.replaying = false;
    let public = state.public;
    Ok(Replayed {
        state,
        description,
        public,
    })
}

/// A [`OpRec::rotated`] record: the old key's signature must hold, and the old
/// key must be pinned for the agent as a member or invitee, or banned with its
/// name; each of those moves to the new key. Counters are the agent's own
/// sequence, not the room's, so no watermark moves. Returns the new key.
fn replay_rotated(
    state: &mut SignedState,
    record: &OpRec,
    homes: &[HomeId],
) -> Result<PublicKey, &'static str> {
    let clean = record.description.is_none()
        && record.public.is_none()
        && record.invitee.is_none()
        && record.invitee_key.is_none()
        && record.target.is_none()
        && record.welcome.is_none()
        && record.body.is_none();
    let parsed = (
        AgentName::parse(&record.agent),
        record.key.parse::<PublicKey>(),
        record.target_key.as_deref().map(str::parse::<PublicKey>),
        record.signature.parse::<Signature>(),
    );
    let (Ok(agent), Ok(old), Some(Ok(new)), Ok(signature)) = parsed else {
        return Err("malformed rotate record");
    };
    if !clean {
        return Err("malformed rotate record");
    }
    if !verify_stored(&old, &signature, homes, |b| {
        crate::signed::rotate_key_payload_for(b, agent.as_str(), record.counter, &new)
    }) {
        return Err("signature does not verify");
    }
    let name = agent.folded();
    let mut moved = false;
    if state.pins.get(&name) == Some(&old) {
        state.pins.insert(name.clone(), new);
        moved = true;
    }
    if state.invitations.get(&name) == Some(&old) {
        state.invitations.insert(name.clone(), new);
        moved = true;
    }
    if let Some(banned) = state.banned.get_mut(&name).filter(|k| **k == Some(old)) {
        *banned = Some(new);
        moved = true;
    }
    if moved {
        // The new key gets its watermark, as live (a seat's key must be able
        // to sign its next record).
        state.watermarks.entry(new).or_insert(0);
        Ok(new)
    } else {
        Err("rotate of a key the room does not hold")
    }
}

/// A [`OpRec::dropped`] record: it carries a member name and nothing else, and
/// takes that member out.
fn replay_dropped(state: &mut SignedState, record: &OpRec) -> Result<(), &'static str> {
    let clean = record.agent.is_empty()
        && record.key.is_empty()
        && record.signature.is_empty()
        && record.counter == 0
        && record.description.is_none()
        && record.public.is_none()
        && record.invitee.is_none()
        && record.invitee_key.is_none()
        && record.target_key.is_none()
        && record.welcome.is_none()
        && record.body.is_none();
    let target = record
        .target
        .as_deref()
        .and_then(|t| AgentName::parse(t).ok())
        .map(|t| t.folded())
        .filter(|_| clean)
        .ok_or("malformed drop record")?;
    if state.pins.contains_key(&target) {
        state.unseat(&target);
        return Ok(());
    }
    // Or a pending invitation that went with its invitee (left the roster).
    if state.invitations.remove(&target).is_some() {
        state.welcomes.remove(&target);
        return Ok(());
    }
    Err("drop of a non-member")
}

/// The rules of each operation after the first, as the live daemon applies them.
fn apply(
    state: &mut SignedState,
    room: &str,
    name: &str,
    op: &SignedOp,
    key: PublicKey,
    operators: &[PublicKey],
) -> Result<(), &'static str> {
    let pinned = state.pins.get(name) == Some(&key);
    match op {
        SignedOp::Create { .. } | SignedOp::CreateSecure { .. } => Err("second create"),
        SignedOp::Adopt => {
            if !operators.contains(&key) {
                return Err("adopt by a key that was never the operator");
            }
            state.adopt(name, key).map_err(|_| "adopt not allowed")
        }
        SignedOp::Invite {
            invitee,
            invitee_key,
        } => {
            let invitee = AgentName::parse(invitee)
                .map_err(|_| "bad invitee")?
                .folded();
            if !pinned || !state.is_admin(name) || state.pins.contains_key(&invitee) {
                return Err("invite by a non-admin or of a member");
            }
            if state.is_banned(&invitee, Some(*invitee_key)) {
                return Err("invite of a banned agent");
            }
            state.invitations.insert(invitee, *invitee_key);
            Ok(())
        }
        SignedOp::Join => {
            let invitation = state.invitations.get(name).copied();
            let admitted = match invitation {
                Some(pinned) => pinned == key,
                None => state.public,
            };
            if state.pins.contains_key(name) || !admitted || state.is_banned(name, Some(key)) {
                return Err("join without a matching invitation");
            }
            state.invitations.remove(name);
            state.welcomes.remove(name);
            state.seat(name, key);
            Ok(())
        }
        SignedOp::Redeem { token } => {
            // The room's total is checked after every record, net of the
            // invitation this redeem spends: the live rule, `admits_seat`.
            state
                .token_admits(room, token, name, key, &[])
                .map_err(|_| "redeem of an invite that does not admit")?;
            state.redeem(token, name, key);
            Ok(())
        }
        SignedOp::RevokeInvite { id } => {
            if !pinned || !state.is_admin(name) {
                return Err("revoke by a non-admin");
            }
            state.spent.insert(*id);
            Ok(())
        }
        SignedOp::Leave => {
            if !pinned {
                return Err("leave by a non-member");
            }
            state.unseat(name);
            Ok(())
        }
        SignedOp::Remove { .. }
        | SignedOp::Promote { .. }
        | SignedOp::Demote { .. }
        | SignedOp::Ban { .. }
        | SignedOp::Unban { .. } => {
            if !pinned {
                return Err("admin operation by a non-member");
            }
            state
                .manage(name, op)
                .map(|_| ())
                .map_err(|_| "admin operation not allowed")
        }
        SignedOp::Welcome { target, welcome } => {
            let target = AgentName::parse(target).map_err(|_| "bad target")?.folded();
            let known = state.pins.contains_key(&target) || state.invitations.contains_key(&target);
            if !pinned || !known || welcome.is_empty() {
                return Err("welcome not allowed");
            }
            state.welcomes.insert(target, welcome.clone());
            let held: usize = state.welcomes.values().map(Vec::len).sum();
            if held > MAX_ROOM_WELCOME_BYTES {
                return Err("welcomes over their limit");
            }
            Ok(())
        }
        SignedOp::Pause | SignedOp::Resume => {
            if !pinned || !state.is_admin(name) {
                return Err("pause or resume by a non-admin");
            }
            state.paused = matches!(op, SignedOp::Pause);
            Ok(())
        }
        SignedOp::DeleteRoom => Err("a deleted room has no journal"),
        SignedOp::Send { body } => {
            let epoch = mls_commit_epoch(body);
            if !pinned || epoch != Some(state.epoch) || body.len() > MAX_BODY_BYTES {
                return Err("commit out of chain");
            }
            state.epoch += 1;
            Ok(())
        }
    }
}

/// Every retained message must be an envelope whose signature verifies for
/// its sender and room, made by a key that appears in the journal; its counter
/// raises the key's watermark.
fn verify_retained(
    room: &str,
    retained: &[(&str, &str)],
    known: &HashSet<PublicKey>,
    homes: &[HomeId],
    state: &mut SignedState,
) -> Result<(), &'static str> {
    for (from, body) in retained {
        let env = Envelope::parse(body).map_err(|_| "retained message is not an envelope")?;
        if !known.contains(&env.key) {
            return Err("retained message by an unknown key");
        }
        if !verify_stored(&env.key, &env.signature, homes, |b| {
            crate::signed::send_payload_for(b, room, from, env.counter, env.body)
        }) {
            return Err("retained message signature does not verify");
        }
        let mark = state.watermarks.entry(env.key).or_insert(env.counter);
        *mark = (*mark).max(env.counter);
    }
    Ok(())
}

/// The retained messages of a system room that can be kept: each an envelope
/// whose signature verifies for its sender and room, under a key `trusts`
/// says the sender holds or held (the roster and key registry decide, since a
/// system room's journal names no member). Returns, per message, the key it
/// is signed with when it is kept. A message that is not kept is dropped by
/// the caller rather than failing the room: a departed member's history can
/// outlive the key that vouches for it.
pub(super) fn verified_retained(
    room: &str,
    retained: &[(&str, &str)],
    homes: &[HomeId],
    trusts: impl Fn(&str, &PublicKey) -> bool,
) -> Vec<Option<PublicKey>> {
    retained
        .iter()
        .map(|(from, body)| {
            let env = Envelope::parse(body).ok()?;
            let signed = verify_stored(&env.key, &env.signature, homes, |b| {
                crate::signed::send_payload_for(b, room, from, env.counter, env.body)
            });
            (signed && trusts(from, &env.key)).then_some(env.key)
        })
        .collect()
}

/// Fold the saved watermarks in, never lowering what the records proved.
fn merge_saved_watermarks(
    state: &mut SignedState,
    saved: &[(String, u64)],
) -> Result<(), &'static str> {
    let mut merged: HashMap<PublicKey, u64> = HashMap::new();
    for (key, counter) in saved {
        let key: PublicKey = key.parse().map_err(|_| "bad watermark key")?;
        merged.insert(key, *counter);
    }
    for (key, counter) in merged {
        let mark = state.watermarks.entry(key).or_insert(counter);
        *mark = (*mark).max(counter);
    }
    if state.watermarks.len() > MAX_WATERMARKS {
        return Err("too many watermarks");
    }
    Ok(())
}

/// What [`verify_signed_record`] rebuilt from a signed room's records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordSummary {
    /// Folded names of the members the records leave in the room, sorted.
    pub members: Vec<String>,
    /// Folded names of the admins among them, sorted.
    pub admins: Vec<String>,
    /// Whether the room is public.
    pub public: bool,
    /// Folded names banned, sorted.
    pub banned: Vec<String>,
    /// The epoch the Commit chain reaches.
    pub epoch: u64,
    /// Folded names invited and not yet joined, sorted.
    pub invited: Vec<String>,
    /// How many journal records were replayed.
    pub records: usize,
}

/// The JSON [`verify_signed_record`] reads.
#[derive(Deserialize)]
struct RecordInput {
    journal: Vec<OpRec>,
    #[serde(default)]
    watermarks: Vec<(String, u64)>,
    /// The room's retained messages, `[sender, body]`.
    #[serde(default)]
    retained: Vec<(String, String)>,
}

/// Verify a signed room's saved records, as restore does, without a bus: the
/// replay of a room's journal with every signature, counter and the Commit
/// chain checked, and its retained envelopes verified.
///
/// `json` is `{"journal": [...], "watermarks": [[key hex, counter], ...],
/// "retained": [[sender, body], ...]}`, the shape of a snapshot's `signed`
/// section with the room's retained messages; the last two are optional. This
/// is the entry point the fuzz target `signed_journal` drives: it parses
/// untrusted bytes and must answer with a summary or a reason, never panic.
///
/// # Errors
///
/// A short reason when the JSON is not that shape, or a record does not verify
/// or does not follow from those before it.
///
/// # Examples
///
/// ```
/// use mentischat::bus::verify_signed_record;
///
/// // A room with no records has no members, so it cannot be restored.
/// assert!(verify_signed_record("den", br#"{"journal":[]}"#).is_err());
/// assert!(verify_signed_record("den", b"not json").is_err());
/// ```
pub fn verify_signed_record(room: &str, json: &[u8]) -> Result<RecordSummary, &'static str> {
    verify_signed_record_with(room, json, &[])
}

/// [`verify_signed_record`] for a daemon that has had operators: an `adopt`
/// record verifies only when its key is one of `operators`, the keys that have
/// ever been the operator.
///
/// # Errors
///
/// As [`verify_signed_record`].
pub fn verify_signed_record_with(
    room: &str,
    json: &[u8],
    operators: &[PublicKey],
) -> Result<RecordSummary, &'static str> {
    verify_signed_record_in(room, json, operators, &[])
}

/// [`verify_signed_record_with`] for records signed in the v2 form too: a
/// signature may name any of `homes` (the daemon's `homes.log`, see
/// [`crate::home`]).
///
/// # Errors
///
/// As [`verify_signed_record`].
pub fn verify_signed_record_in(
    room: &str,
    json: &[u8],
    operators: &[PublicKey],
    homes: &[HomeId],
) -> Result<RecordSummary, &'static str> {
    let input: RecordInput = serde_json::from_slice(json).map_err(|_| "not a signed record")?;
    let rec = SignedRec {
        journal: input.journal,
        watermarks: input.watermarks,
    };
    let retained: Vec<(&str, &str)> = input
        .retained
        .iter()
        .map(|(f, b)| (f.as_str(), b.as_str()))
        .collect();
    let replayed = replay(
        &room.to_ascii_lowercase(),
        &rec,
        &retained,
        operators,
        homes,
    )?;
    let state = replayed.state;
    let mut members: Vec<String> = state.pins.keys().cloned().collect();
    members.sort_unstable();
    let mut invited: Vec<String> = state.invitations.keys().cloned().collect();
    invited.sort_unstable();
    let admins = members
        .iter()
        .filter(|m| state.is_admin(m))
        .cloned()
        .collect();
    Ok(RecordSummary {
        admins,
        public: state.public,
        banned: state.banned.keys().cloned().collect(),
        members,
        epoch: state.epoch,
        invited,
        records: rec.journal.len(),
    })
}
