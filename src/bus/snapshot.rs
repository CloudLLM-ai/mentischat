//! The snapshot format: the whole mailbox as JSON. The daemon stores it in the
//! SQLite `state_snapshot` row on a clean stop (`MENTISCHAT_PERSIST=1`, the
//! default) and reads it, then deletes the row, at the next start. A
//! `{data_dir}/snapshot.json` written by an earlier build is a legacy file: it
//! is imported once and removed, and the library API
//! ([`Bus::with_retention`]) still reads and writes it when no store is
//! attached. It is created `0600` inside a `0700` directory.
//!
//! A crash leaves no snapshot: rooms and agents come back from their tables,
//! and direct mail only with the journal (`MENTISCHAT_JOURNAL=1`). With
//! `MENTISCHAT_PERSIST=0` nothing is ever written.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::clock::Clock;
use super::journal::MailRec;
use super::log::{json_len, Msg, Target};
use super::rooms::{Member, Room, RoomState};
use super::signed_persist::{replay_with, verified_retained, Replayed, SignedRec, MAX_JOURNAL};
use super::state::{convo_key, Agent, AgentMeta, HeldKey, Hold, Key, State};
use super::{
    Bus, Retention, MAX_PENDING_PER_AGENT, MAX_ROOMS, MAX_ROOMS_PER_AGENT, MAX_ROOM_MEMBERS,
    MAX_ROSTER, MAX_TOTAL_MESSAGES,
};
use crate::names::{AgentName, Provider, RoomName};
use crate::signed::{hex_decode_vec, hex_encode, register_key_payload_for, PublicKey, Signature};

/// File name of the snapshot inside the data directory.
const SNAPSHOT_FILE: &str = "snapshot.json";
/// Layout version written to and required of a snapshot.
pub(super) const VERSION: u32 = 1;

/// Failure modes of writing, reading or deleting the snapshot.
#[derive(Debug)]
pub enum SnapshotError {
    /// Filesystem error creating the directory, or reading, writing or
    /// deleting the file.
    Io(io::Error),
    /// The file is not a snapshot this build can read.
    Corrupt(serde_json::Error),
    /// The file was written by a build with a different layout.
    Version(u32),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "data dir: {e}"),
            Self::Corrupt(e) => write!(
                f,
                "{SNAPSHOT_FILE} is not readable ({e}); delete it to start empty"
            ),
            Self::Version(v) => write!(
                f,
                "{SNAPSHOT_FILE} has layout version {v}, expected {VERSION}; delete it to start empty"
            ),
        }
    }
}

impl std::error::Error for SnapshotError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Corrupt(e) => Some(e),
            Self::Version(_) => None,
        }
    }
}

/// Delete the snapshot under `data_dir`, if there is one, so the next start
/// is empty.
///
/// # Errors
///
/// Any filesystem error other than a missing file.
pub fn remove_snapshot(data_dir: &Path) -> Result<(), SnapshotError> {
    match fs::remove_file(path(data_dir)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(SnapshotError::Io(e)),
        _ => Ok(()),
    }
}

pub(super) fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(SNAPSHOT_FILE)
}

/// The mailbox as it is written to disk.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub(super) version: u32,
    pub(super) next_id: u64,
    pub(super) messages_sent: u64,
    pub(super) agents: Vec<AgentRec>,
    pub(super) holds: Vec<HoldRec>,
    /// Live messages, oldest first.
    pub(super) messages: Vec<MsgRec>,
    /// Rooms with their retained messages and members' cursors. Absent in a
    /// snapshot from before rooms.
    #[serde(default)]
    pub(super) rooms: Vec<RoomRec>,
    /// Every key that has ever been the daemon's operator, hex, oldest first.
    /// Read before the rooms are replayed.
    #[serde(default)]
    pub(super) operator_keys: Vec<String>,
    /// Rooms set aside whole because their journal outgrew its cap (a bus
    /// with no store keeps them here). Their names stay reserved.
    #[serde(default)]
    pub(super) set_aside: Vec<serde_json::Value>,
}

impl Snapshot {
    /// Unread direct messages in the snapshot.
    pub(super) fn unread_direct(&self) -> usize {
        self.messages.iter().filter(|m| m.read_ms == 0).count()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RoomRec {
    pub(super) name: String,
    pub(super) private: bool,
    pub(super) description: Option<String>,
    members: Vec<MemberRec>,
    /// Folded names invited and not yet joined.
    invited: Vec<String>,
    /// Retained messages, oldest first; `to` and `read_ms` are unused.
    pub(super) messages: Vec<MsgRec>,
    /// Present for a signed room: the signed records it is rebuilt from.
    #[serde(default)]
    pub(super) signed: Option<SignedRec>,
    /// The room's active topics; absent from snapshots from before topics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    topics: Vec<crate::topics::Topic>,
    /// The id the room's next topic gets, so a restart never hands out an id
    /// again; absent (0) from snapshots from before topics.
    #[serde(default, skip_serializing_if = "is_zero")]
    next_topic_id: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A room's topics as saved on their own (the `room_topics` table), so a
/// topic change writes this small record and not the whole room. It wins
/// over the topics in the room's own record when a crash leaves both.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct TopicsRec {
    /// The room's active topics.
    #[serde(default)]
    pub(super) topics: Vec<crate::topics::Topic>,
    /// The id the room's next topic gets.
    #[serde(default)]
    pub(super) next_topic_id: u64,
}

impl RoomRec {
    /// The topics this record holds.
    pub(super) fn topics_rec(&self) -> TopicsRec {
        TopicsRec {
            topics: self.topics.clone(),
            next_topic_id: self.next_topic_id,
        }
    }

    /// Take `saved` as this record's topics: they were written later.
    pub(super) fn set_topics(&mut self, saved: TopicsRec) {
        self.topics = saved.topics;
        self.next_topic_id = self.next_topic_id.max(saved.next_topic_id);
    }
}

/// The topics of a live room as [`TopicsRec`]; `None` once it is retired.
pub(super) fn topics_rec(room: &Room) -> Option<TopicsRec> {
    let st = room.inner.lock();
    (!st.retired).then(|| TopicsRec {
        topics: st.topics.list.clone(),
        next_topic_id: st.topics.next_id,
    })
}

#[derive(Debug, Serialize, Deserialize)]
struct MemberRec {
    name: String,
    cursor: u64,
    skipped: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AgentRec {
    pub(super) name: String,
    pub(super) provider: Option<String>,
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) model_name: Option<String>,
    #[serde(default)]
    pub(super) model_version: Option<String>,
    #[serde(default)]
    pub(super) harness_name: Option<String>,
    #[serde(default)]
    pub(super) harness_version: Option<String>,
    /// `"lead"` or `"chief_of_staff"`; absent for a plain member and in snapshots from
    /// before roles. An unknown word is read as a plain member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) role: Option<String>,
    registered_ms: u64,
    last_seen_ms: u64,
    /// The Ed25519 key bound to the name, with its proof of possession; verified
    /// again on restore. Absent from snapshots from before signed rooms.
    #[serde(default)]
    key: Option<KeyRec>,
    #[serde(default)]
    key_counter: u64,
    /// Highest counter the agent signed a direct message with, so a captured
    /// signed message cannot be sent again after a restart.
    #[serde(default)]
    direct_counter: u64,
    /// Ordinary KeyPackages on offer, hex. Opaque; clients validate them on use.
    #[serde(default)]
    key_packages: Vec<String>,
    #[serde(default)]
    last_resort: Option<String>,
}

/// A bound key and the signature that proved its holder asked for the binding.
#[derive(Debug, Serialize, Deserialize)]
struct KeyRec {
    public_key: String,
    signature: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct HoldRec {
    /// Folded name.
    key: String,
    until_ms: u64,
    registered_ms: u64,
    /// The key the registration that left had bound, with its proof of
    /// possession; verified again on restore. Absent when it had none, and
    /// from snapshots from before reclaim proofs.
    #[serde(default)]
    bound: Option<KeyRec>,
    #[serde(default)]
    key_counter: u64,
    #[serde(default)]
    role: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct MsgRec {
    #[serde(skip)]
    pub(super) retry: Option<Arc<super::retry::Record>>,
    id: u64,
    from: String,
    to: String,
    body: String,
    created_ms: u64,
    read_ms: u64,
}

/// Write `snapshot` to `{data_dir}/snapshot.json`, creating the directory
/// `0700` and the file `0600`. Goes through a temporary file and a rename, so
/// a failure never leaves half a snapshot.
pub(super) fn save(data_dir: &Path, snapshot: &Snapshot) -> Result<(), SnapshotError> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    fs::create_dir_all(data_dir).map_err(SnapshotError::Io)?;
    fs::set_permissions(data_dir, fs::Permissions::from_mode(0o700)).map_err(SnapshotError::Io)?;
    save_with(
        data_dir,
        snapshot,
        |tmp| {
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(tmp)
        },
        fs::File::sync_all,
    )
}

fn save_with<W: Write>(
    data_dir: &Path,
    snapshot: &Snapshot,
    open_tmp: impl FnOnce(&Path) -> io::Result<W>,
    sync: impl FnOnce(&W) -> io::Result<()>,
) -> Result<(), SnapshotError> {
    let tmp = data_dir.join(format!("{SNAPSHOT_FILE}.tmp"));
    let file = open_tmp(&tmp).map_err(SnapshotError::Io)?;
    let mut out = BufWriter::new(file);
    let written = serde_json::to_writer(&mut out, snapshot)
        .map_err(|e| SnapshotError::Io(io::Error::other(e)))
        .and_then(|()| out.flush().map_err(SnapshotError::Io));
    let file = match written {
        Ok(()) => match out.into_inner() {
            Ok(file) => file,
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(SnapshotError::Io(e.into_error()));
            }
        },
        Err(err) => {
            drop(out);
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
    };
    if let Err(err) = sync(&file) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(SnapshotError::Io(err));
    }
    drop(file);
    fs::rename(&tmp, path(data_dir)).map_err(SnapshotError::Io)
}

/// Read the snapshot under `data_dir` and delete the file; `None` when there
/// is none. A snapshot that cannot be read is left in place and reported.
pub(super) fn restore(data_dir: &Path) -> Result<Option<State>, SnapshotError> {
    let bytes = match fs::read(path(data_dir)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(SnapshotError::Io(e)),
    };
    let snapshot = parse(&bytes)?;
    // The file stays until the state it holds has a new home: removing it
    // here would lose everything if the SQLite store then failed to open.
    Ok(Some(rebuild(snapshot, &crate::home::known_homes(data_dir))))
}

/// Decode snapshot JSON, refusing another layout version.
pub(super) fn parse(bytes: &[u8]) -> Result<Snapshot, SnapshotError> {
    let snapshot: Snapshot = serde_json::from_slice(bytes).map_err(SnapshotError::Corrupt)?;
    if snapshot.version != VERSION {
        return Err(SnapshotError::Version(snapshot.version));
    }
    // The saved operator keys are trust anchors: one that does not parse is a
    // damaged snapshot, not a key to leave out (leaving it out would make
    // every room that depends on it fail verification and be lost).
    for (index, key) in snapshot.operator_keys.iter().enumerate() {
        if key.parse::<PublicKey>().is_err() {
            return Err(SnapshotError::Corrupt(serde::de::Error::custom(format!(
                "operator_keys[{index}] is not a public key"
            ))));
        }
    }
    Ok(snapshot)
}

pub(super) fn agent_rec(a: &Agent) -> AgentRec {
    let st = a.inner.lock();
    AgentRec {
        name: a.name.to_string(),
        provider: st.provider.clone(),
        description: st.description.clone(),
        model_name: st.model_name.clone(),
        model_version: st.model_version.clone(),
        harness_name: st.harness_name.clone(),
        harness_version: st.harness_version.clone(),
        role: st.role.listed().map(|r| r.to_string()),
        registered_ms: st.registered_ms,
        last_seen_ms: st.last_seen_ms,
        key: st.key.zip(st.key_proof).map(|(k, p)| KeyRec {
            public_key: k.to_hex(),
            signature: p.to_hex(),
        }),
        key_counter: st.key_counter,
        direct_counter: st.direct_counter,
        key_packages: st.key_packages.iter().map(|p| hex_encode(p)).collect(),
        last_resort: st.last_resort.as_deref().map(hex_encode),
    }
}

/// Everything in `state` worth keeping.
pub(super) fn capture(state: &State) -> Snapshot {
    capture_checked(state).0
}

/// [`capture`], and the names of the live rooms it could not save: a signed
/// room whose journal outgrew its cap is not serializable. A save that went
/// ahead without them would replace the durable copy with nothing, and one
/// that substituted an older copy could bring back a member who left since,
/// so the caller must not replace durable state when the list is not empty.
pub(super) fn capture_checked(state: &State) -> (Snapshot, Vec<String>) {
    let mut rooms = Vec::new();
    let mut unsaved = Vec::new();
    for room in state.rooms.values_where(|_| true) {
        match room_rec(&room) {
            Some(rec) => rooms.push(rec),
            None => {
                let retired = room.inner.lock().retired;
                if !retired {
                    unsaved.push(room.name.to_string());
                }
            }
        }
    }
    let convos = state.convos.values_where(|_| true);
    let mut messages: Vec<MsgRec> = convos
        .iter()
        .flat_map(|convo| {
            let log = convo.log.lock();
            log.live().map(msg_rec).collect::<Vec<_>>()
        })
        .collect();
    messages.sort_unstable_by_key(|m| m.id);
    let holds = state.holds.lock();
    let snapshot = Snapshot {
        version: VERSION,
        next_id: state.next_id.0.load(Relaxed),
        messages_sent: state.messages_sent(),
        agents: state.agents_sorted().iter().map(|a| agent_rec(a)).collect(),
        holds: holds
            .iter()
            .map(|(key, h)| HoldRec {
                key: key.clone(),
                until_ms: h.until_ms,
                registered_ms: h.registered_ms,
                bound: h.key.map(|k| KeyRec {
                    public_key: k.key.to_hex(),
                    signature: k.proof.to_hex(),
                }),
                key_counter: h.key.map_or(0, |k| k.counter),
                role: h.key.and_then(|k| k.role).map(|r| r.to_string()),
            })
            .collect(),
        messages,
        rooms,
        operator_keys: state
            .operator_keys
            .read()
            .iter()
            .map(|k| k.to_hex())
            .collect(),
        set_aside: state.set_aside.lock().clone(),
    };
    (snapshot, unsaved)
}

pub(super) fn room_rec(room: &Room) -> Option<RoomRec> {
    let st = room.inner.lock();
    // A signed room is saved as the signed records it is rebuilt from (and
    // verified against) on restore; one whose journal outgrew its cap is not
    // saved at all rather than saved incompletely.
    let signed = match st.signed.as_ref() {
        Some(state) => Some(state.to_rec()?),
        None => None,
    };
    (!st.retired).then(|| rec_of(room, st, signed))
}

/// The whole live room as a record, journal overflow or not: what is set
/// aside in the quarantine when the room can no longer be saved, so the
/// history and every message accepted so far are kept.
pub(super) fn room_rec_unchecked(room: &Room) -> RoomRec {
    let st = room.inner.lock();
    let signed = st.signed.as_ref().map(|s| s.to_rec_unchecked());
    rec_of(room, st, signed)
}

fn rec_of(
    room: &Room,
    st: parking_lot::MutexGuard<'_, RoomState>,
    signed: Option<SignedRec>,
) -> RoomRec {
    // Pin immutable text and sample mutable fields alongside the cursors.
    // A concurrent trim after unlock cannot change this snapshot.
    let messages: Vec<_> = st
        .log
        .iter()
        .map(|m| (m.clone(), pending_retry(m), m.read_at_ms().unwrap_or(0)))
        .collect();
    let mut rec = RoomRec {
        signed,
        name: room.name.to_string(),
        private: room.private,
        description: room.description.clone(),
        members: st
            .members
            .values()
            .map(|m| MemberRec {
                name: m.name.to_string(),
                cursor: m.acknowledged,
                skipped: st.backlog(m).1,
            })
            .collect(),
        invited: st.invited.iter().cloned().collect(),
        messages: Vec::new(),
        topics: st.topics.list.clone(),
        next_topic_id: st.topics.next_id,
    };
    drop(st);
    rec.messages = messages
        .into_iter()
        .map(|(m, retry, read_ms)| copy_msg(&m, retry, read_ms))
        .collect();
    rec
}

fn pending_retry(m: &Msg) -> Option<Arc<super::retry::Record>> {
    m.retry.upgrade().filter(|r| r.committed.get().is_none())
}

fn msg_rec(m: &Arc<Msg>) -> MsgRec {
    copy_msg(m, pending_retry(m), m.read_at_ms().unwrap_or(0))
}

fn copy_msg(m: &Msg, retry: Option<Arc<super::retry::Record>>, read_ms: u64) -> MsgRec {
    #[cfg(test)]
    if let Some(room) = tests::DRAIN_ON_COPY.take() {
        room.inner
            .try_lock()
            .expect("room held during body copy")
            .log
            .clear();
    }
    MsgRec {
        retry,
        id: m.id,
        from: m.from.to_string(),
        to: m.to.to_string(),
        body: m.body.to_string(),
        created_ms: m.created_ms,
        read_ms,
    }
}

/// The id no message of a snapshot may reach. Ids from it up would leave no
/// room to number what comes next, so such messages are dropped.
const ID_LIMIT: u64 = u64::MAX / 2;

/// What a restore has dropped so far, and the message ids it kept.
///
/// Message ids come from one counter, so a direct message and a room message
/// never share one and every id is below the next one handed out. A snapshot
/// is only trusted to be ours, not to hold that, so ids are claimed here: the
/// first claim of an id wins and later ones are dropped, whichever list they
/// are in.
#[derive(Default)]
struct Restore {
    /// Entries dropped for being invalid, repeated or over a cap.
    skipped: usize,
    /// Ids claimed by kept messages and by direct messages still to be
    /// filed.
    ids: HashSet<u64>,
}

impl Restore {
    /// True the first time `id` is claimed, and only for an id the engine
    /// could have issued.
    fn claim(&mut self, id: u64) -> bool {
        id < ID_LIMIT && self.ids.insert(id)
    }

    /// The id to hand out next: past everything claimed, and past the
    /// counter the snapshot recorded.
    fn next_id(&self, recorded: u64) -> u64 {
        let top = self.ids.iter().copied().max().map_or(0, |m| m + 1);
        recorded.min(ID_LIMIT).max(top)
    }
}

/// A [`State`] holding what `snapshot` described. The file is trusted to be
/// ours but not to be sane: names are validated, messages sorted by id and
/// deduplicated across direct mail and rooms, and every rule a live daemon
/// enforces (roster, rooms, per-agent and per-room limits, the unread and
/// total message counts, the byte budget, body, provider and description
/// validity) is applied again, skipping what does not fit and logging one
/// warning. Mail addressed to an agent that is not on the roster is dropped:
/// it would have been discarded with the agent.
pub(super) fn rebuild(snapshot: Snapshot, homes: &[crate::signed::HomeId]) -> State {
    let mut state = State::new();
    state.homes = homes.to_vec();
    let mut restore = Restore::default();
    state.sent_by_gone.store(snapshot.messages_sent, Relaxed);
    // Before any room is replayed: a past operator's `adopt` must verify.
    *state.operator_keys.write() = snapshot
        .operator_keys
        .iter()
        .filter_map(|k| k.parse().ok())
        .collect();
    for rec in snapshot.set_aside {
        if let Some(name) = rec.get("name").and_then(|n| n.as_str()) {
            state
                .quarantined_names
                .lock()
                .insert(Key::fold(name).as_str().to_string());
        }
        state.set_aside.lock().push(rec);
    }
    restore.skipped += restore_agents(&state, snapshot.agents);
    restore_holds(&state, snapshot.holds);
    let mut messages = snapshot.messages;
    sort_dedupe(&mut messages);
    messages.retain(|m| restore.claim(m.id));
    for rec in snapshot.rooms {
        restore.skipped += restore_room(&state, &mut restore.ids, rec);
    }
    restore_direct(&state, &mut restore, messages);
    state
        .next_id
        .0
        .store(restore.next_id(snapshot.next_id), Relaxed);
    if restore.skipped > 0 {
        tracing::warn!(
            skipped = restore.skipped,
            "the snapshot held entries this build does not allow (limits, names, duplicate ids); they were dropped"
        );
    }
    state
}

/// Keep the held names, up to [`MAX_ROSTER`] of them. A held key comes back
/// only if its proof of possession verifies again for the held name. A hold whose key does not verify is
/// dropped, as if the snapshot had omitted it, rather than restored without
/// its key, which would let anyone reclaim the name for the rest of the hold.
fn restore_holds(state: &State, holds: Vec<HoldRec>) {
    let mut held = state.holds.lock();
    for rec in holds.into_iter().take(MAX_ROSTER as usize) {
        let key = match rec.bound {
            None => None,
            Some(bound) => match verified_key(&rec.key, &bound, &state.homes) {
                Some((key, proof)) => Some(HeldKey {
                    key,
                    proof,
                    counter: rec.key_counter,
                    role: rec.role.and_then(|r| r.parse().ok()),
                }),
                None => continue,
            },
        };
        held.insert(
            rec.key,
            Hold {
                until_ms: rec.until_ms,
                registered_ms: rec.registered_ms,
                key,
            },
        );
    }
}

/// The key and proof in `rec`, if the proof binds that key to `name`.
fn verified_key(
    name: &str,
    rec: &KeyRec,
    homes: &[crate::signed::HomeId],
) -> Option<(PublicKey, Signature)> {
    let key = rec.public_key.parse::<PublicKey>().ok()?;
    let proof = rec.signature.parse::<Signature>().ok()?;
    crate::signed::verify_stored(&key, &proof, homes, |b| {
        register_key_payload_for(b, name, &key)
    })
    .then_some((key, proof))
}

/// File the direct messages, then queue each recipient's read ones in the
/// order they were read.
///
/// Returns the ids of the messages it dropped.
fn restore_direct(state: &State, restore: &mut Restore, messages: Vec<MsgRec>) -> Vec<u64> {
    let mut names: HashMap<String, Arc<str>> = HashMap::new();
    let mut read = Vec::new();
    let mut dropped = Vec::new();
    for rec in messages {
        let id = rec.id;
        if !restore_message(state, &mut names, &mut read, rec) {
            restore.skipped += 1;
            dropped.push(id);
        }
    }
    read.sort_by_key(|(_, m): &(String, Arc<Msg>)| m.read_at_ms());
    for (key, msg) in read {
        if let Some(agent) = state.roster.get(&key) {
            let mut st = agent.inner.lock();
            st.read.push_back(msg);
            agent.publish_oldest_read(&st);
            if !agent.indexed.swap(true, Relaxed) {
                state.readers.insert(key.clone(), agent.clone());
            }
        }
    }
    dropped
}

/// Every direct message in `state`, live ones only, oldest id first, as the
/// journal stores them.
pub(super) fn direct_mail(state: &State) -> Vec<MailRec> {
    let mut mail: Vec<MailRec> = state
        .convos
        .values_where(|_| true)
        .iter()
        .flat_map(|convo| {
            let log = convo.log.lock();
            log.live().map(|m| MailRec::of(m)).collect::<Vec<_>>()
        })
        .collect();
    mail.sort_unstable_by_key(|m| m.id);
    mail
}

/// File journaled mail into `state` as a restart after a crash: each message
/// goes where `State::send` put it, read or unread as it was acknowledged,
/// under every limit a live daemon enforces. Mail for an agent that is not
/// on the roster, or sent before its current registration began (a
/// deregistered holder's mail whose delete was still queued at the crash),
/// is dropped; so is an id a room already holds. The id counter moves past
/// every journaled id. Returns the ids dropped, for the caller to forget.
pub(super) fn replay_mail(state: &State, recs: Vec<MailRec>) -> (usize, Vec<u64>) {
    let mut taken: HashSet<u64> = state
        .rooms
        .values_where(|_| true)
        .iter()
        .flat_map(|room| {
            let st = room.inner.lock();
            st.log.iter().map(|m| m.id).collect::<Vec<_>>()
        })
        .collect();
    let total = recs.len();
    let mut dropped = Vec::new();
    let mut messages = Vec::with_capacity(total);
    let mut top = 0;
    for rec in recs {
        top = top.max(rec.id.saturating_add(1)).min(ID_LIMIT);
        let current = state
            .roster
            .get(&rec.to.to_ascii_lowercase())
            .is_some_and(|a| rec.created_ms >= a.inner.lock().registered_ms);
        if !current || !taken.insert(rec.id) {
            dropped.push(rec.id);
            continue;
        }
        messages.push(MsgRec {
            retry: None,
            id: rec.id,
            from: rec.from,
            to: rec.to,
            body: rec.body,
            created_ms: rec.created_ms,
            read_ms: rec.read_ms,
        });
    }
    let mut restore = Restore::default();
    sort_dedupe(&mut messages);
    dropped.extend(restore_direct(state, &mut restore, messages));
    state.next_id.0.fetch_max(top, Relaxed);
    (total - dropped.len(), dropped)
}

/// Order messages by id and keep one of each id.
fn sort_dedupe(messages: &mut Vec<MsgRec>) {
    messages.sort_by_key(|m| m.id);
    messages.dedup_by_key(|m| m.id);
}

/// Put the snapshot's agents on the roster, up to [`MAX_ROSTER`], skipping
/// invalid or repeated names. A provider or description that would not be
/// accepted at registration is dropped, keeping the agent. Returns how many
/// entries were skipped.
fn restore_agents(state: &State, agents: Vec<AgentRec>) -> usize {
    let mut skipped = 0;
    for rec in agents {
        let key = rec.name.to_ascii_lowercase();
        if AgentName::parse(&rec.name).is_err()
            || state.roster.get(&key).is_some()
            || state.roster.len() >= MAX_ROSTER as usize
        {
            skipped += 1;
            continue;
        }
        let (key_rec, key_counter, packages, last_resort) =
            (rec.key, rec.key_counter, rec.key_packages, rec.last_resort);
        let direct_counter = rec.direct_counter;
        let provider = rec.provider.map(|p| Provider::parse(&p));
        let description = rec.description.map(super::validate_description);
        let model_name = rec.model_name.map(super::validate_metadata);
        let model_version = rec.model_version.map(super::validate_metadata);
        let harness_name = rec.harness_name.map(super::validate_metadata);
        let harness_version = rec.harness_version.map(super::validate_metadata);
        skipped += usize::from(matches!(provider, Some(Err(_))));
        skipped += usize::from(matches!(description, Some(Err(_))));
        skipped += usize::from(matches!(model_name, Some(Err(_))));
        skipped += usize::from(matches!(model_version, Some(Err(_))));
        skipped += usize::from(matches!(harness_name, Some(Err(_))));
        skipped += usize::from(matches!(harness_version, Some(Err(_))));
        let gen = state.next_gen.fetch_add(1, Relaxed);
        let agent = Agent::new(
            rec.name.into(),
            gen,
            AgentMeta {
                provider: provider
                    .and_then(Result::ok)
                    .map(|p| p.as_str().to_string()),
                description: description.and_then(Result::ok).filter(|d| !d.is_empty()),
                model_name: model_name.and_then(Result::ok).filter(|s| !s.is_empty()),
                model_version: model_version.and_then(Result::ok).filter(|s| !s.is_empty()),
                harness_name: harness_name.and_then(Result::ok).filter(|s| !s.is_empty()),
                harness_version: harness_version
                    .and_then(Result::ok)
                    .filter(|s| !s.is_empty()),
                role: rec.role.and_then(|r| r.parse().ok()).unwrap_or_default(),
            },
            rec.registered_ms,
            rec.last_seen_ms,
        );
        skipped += restore_keys(
            &agent,
            key_rec,
            key_counter,
            packages,
            last_resort,
            &state.homes,
        );
        agent.inner.lock().direct_counter = direct_counter;
        state.add_agent(key, Arc::new(agent));
    }
    skipped
}

/// Restore an agent's bound key (only if its proof of possession verifies
/// again), its KeyPackage counter and the KeyPackages on offer (those within
/// the size and count caps). Returns how many entries were dropped.
fn restore_keys(
    agent: &Agent,
    key: Option<KeyRec>,
    key_counter: u64,
    packages: Vec<String>,
    last_resort: Option<String>,
    homes: &[crate::signed::HomeId],
) -> usize {
    let mut skipped = 0;
    let mut st = agent.inner.lock();
    if let Some(rec) = key {
        match verified_key(&agent.name, &rec, homes) {
            Some((k, proof)) => {
                st.key = Some(k);
                st.key_proof = Some(proof);
                st.key_counter = key_counter;
            }
            None => skipped += 1,
        }
    }
    let decode = |hex: &str| {
        hex_decode_vec(hex)
            .ok()
            .filter(|p| !p.is_empty() && p.len() <= super::MAX_KEY_PACKAGE_BYTES)
    };
    if st.key.is_some() {
        let all = packages.len();
        st.key_packages = packages
            .iter()
            .filter_map(|p| decode(p))
            .take(super::MAX_KEY_PACKAGES)
            .collect();
        skipped += usize::from(st.key_packages.len() < all);
        st.last_resort = last_resort.as_deref().and_then(decode);
    }
    skipped
}

/// File one snapshot message where `State::send` would have, as read or
/// unread as it was. Read ones are collected into `read`, with their
/// recipient's key, for the caller to queue in read order. False when it was
/// dropped: unknown or invalid names, a body a send would refuse, or a cap
/// reached.
fn restore_message(
    state: &State,
    names: &mut HashMap<String, Arc<str>>,
    read: &mut Vec<(String, Arc<Msg>)>,
    rec: MsgRec,
) -> bool {
    let (from_key, to_key) = (rec.from.to_ascii_lowercase(), rec.to.to_ascii_lowercase());
    let Some(recipient) = state.roster.get(&to_key) else {
        return false;
    };
    if AgentName::parse(&rec.from).is_err() || super::validate_body(&rec.body).is_err() {
        return false;
    }
    let unread = rec.read_ms == 0;
    let cost = rec.body.len() + super::MESSAGE_OVERHEAD_BYTES;
    if state.total.0.load(Relaxed) >= MAX_TOTAL_MESSAGES as usize
        || (unread
            && (state.unread.0.load(Relaxed) >= MAX_TOTAL_MESSAGES as usize
                || recipient.inner.lock().unread.len() >= MAX_PENDING_PER_AGENT as usize))
        || !state.try_reserve_bytes(cost)
    {
        return false;
    }
    let from: Arc<str> = state.roster.get(&from_key).map_or_else(
        || {
            names
                .entry(from_key.clone())
                .or_insert(rec.from.into())
                .clone()
        },
        |a| a.name.clone(),
    );
    let body: Box<str> = rec.body.into();
    let body_len = json_len(&body);
    let msg = Arc::new(Msg::new(
        rec.id,
        from,
        Target {
            to: recipient.name.clone(),
            to_gen: recipient.gen,
            room: None,
        },
        body,
        body_len,
        rec.created_ms,
    ));
    msg.read_ms.store(rec.read_ms, Relaxed);
    state
        .convos
        .get_or_insert_with(
            convo_key(&Key::fold(&from_key), &Key::fold(&to_key)).as_str(),
            Arc::default,
        )
        .log
        .lock()
        .push(msg.clone());
    state.total.0.fetch_add(1, Relaxed);
    if unread {
        state.unread.0.fetch_add(1, Relaxed);
        recipient.inner.lock().unread.push_back(msg);
    } else {
        read.push((to_key, msg));
    }
    true
}

/// What a room's retained messages restored to.
struct RoomLog {
    log: VecDeque<Arc<Msg>>,
    /// Bytes charged to the budget for `log`, to give back if the room is
    /// not kept.
    reserved: usize,
    skipped: usize,
}

/// Rebuild one room: its retained messages, its members that are still on
/// the roster (each told where to look) and the unread counts those and the
/// saved cursors imply, then its invitations. Returns how many entries it
/// dropped for being invalid or over a cap (the whole room counts as one).
fn restore_room(state: &State, ids: &mut HashSet<u64>, rec: RoomRec) -> usize {
    let mut rec = rec;
    let Ok(room_name) = RoomName::parse(&rec.name) else {
        return set_aside(state, rec, "the room's name is not valid");
    };
    let key = room_name.folded();
    if state.rooms.get(&key).is_some() {
        return set_aside(state, rec, "another room already holds this name");
    }
    if state.quarantined_names.lock().contains(&key) {
        // Never displaces nor shadows: the name belongs to a room that was
        // set aside as unsavable, and this record is kept whole as well.
        return set_aside(state, rec, "this name is reserved by a room set aside");
    }
    if state.rooms.len() >= MAX_ROOMS {
        return set_aside(state, rec, "the daemon is at its room limit");
    }
    // A signed room is rebuilt by replaying and re-verifying its signed
    // records; one that does not verify is rejected whole, here, before it
    // claims anything.
    let system = super::SystemRoom::of(&room_name);
    if system.is_some() && rec.signed.is_none() {
        return set_aside(state, rec, "a system room must be signed");
    }
    // A system room's members are not in its journal: compute which retained
    // messages the roster and key registry vouch for without mutating `rec`
    // yet, so any room set aside below keeps its original record intact.
    let vouched = match (system, &rec.signed) {
        (Some(_), Some(_)) => Some(vouch_retained(state, &key, &rec)),
        _ => None,
    };
    let replayed = match &rec.signed {
        None => None,
        Some(saved) => {
            let retained: Vec<(&str, &str)> = match &vouched {
                Some((verdicts, _)) => rec
                    .messages
                    .iter()
                    .zip(verdicts.iter())
                    .filter(|(_, keep)| keep.is_some())
                    .map(|(m, _)| (m.from.as_str(), m.body.as_str()))
                    .collect(),
                None => rec
                    .messages
                    .iter()
                    .map(|m| (m.from.as_str(), m.body.as_str()))
                    .collect(),
            };
            let operators = state.operator_keys.read().clone();
            let extra = vouched
                .as_ref()
                .map(|(_, keys)| keys.clone())
                .unwrap_or_default();
            match replay_with(&key, saved, &retained, &operators, &state.homes, &extra) {
                Ok(mut replayed) => {
                    if let Some(which) = system {
                        if replayed.state.secure {
                            return set_aside(
                                state,
                                rec,
                                "a system room cannot be end-to-end encrypted",
                            );
                        }
                        if replayed.public || replayed.state.public {
                            return set_aside(state, rec, "a system room must be private");
                        }
                        // Replay verified the first record as a signed create.
                        // Later adoption cannot make a legacy room a system room.
                        let founder = saved
                            .journal
                            .first()
                            .and_then(|r| r.key.parse::<PublicKey>().ok());
                        if !founder.is_some_and(|key| operators.contains(&key)) {
                            return set_aside(
                                state,
                                rec,
                                "a system room must be founded by an operator",
                            );
                        }
                        if replayed.state.epoch != 0 {
                            return set_aside(state, rec, "a system room cannot have MLS commits");
                        }
                        let saved: Vec<String> =
                            rec.members.iter().map(|m| m.name.clone()).collect();
                        state.reseat_restored_system(&mut replayed.state, which, &saved);
                        // Only a saved member still on the roster will survive
                        // restore_members. Check before filtering any history.
                        let seated = saved.iter().any(|name| {
                            let folded = name.to_ascii_lowercase();
                            state
                                .roster
                                .get(&folded)
                                .and_then(|agent| agent.inner.lock().key)
                                .is_some_and(|key| replayed.state.is_adopted(&folded, key))
                        });
                        if !seated {
                            return set_aside(
                                state,
                                rec,
                                "a system room must retain an operator seat",
                            );
                        }
                        if let Some((verdicts, _)) = &vouched {
                            let mut kept = verdicts.iter();
                            rec.messages
                                .retain(|_| kept.next().is_some_and(Option::is_some));
                        }
                    }
                    Some(replayed)
                }
                Err(why) => {
                    tracing::error!(room = %rec.name, why, "a signed room failed verification; it is set aside, not restored");
                    state.quarantine.lock().push((rec, why.to_string()));
                    return 1;
                }
            }
        }
    };
    // A signed room the restore must add records to (a `drop` for each seat or
    // invitation whose holder is gone) can overflow its journal if it is an
    // old, full one. The whole record is kept for the quarantine before it is
    // consumed below; a long journal is the only case that can overflow.
    let spare = (rec
        .signed
        .as_ref()
        .is_some_and(|s| s.journal.len() + 1 >= MAX_JOURNAL / 2))
    .then(|| serde_json::to_string(&rec).ok())
    .flatten();
    // A room that lists members of whom none is on the roster is a damaged
    // roster, not a room that ended: a room that ends on purpose is deleted
    // (its row goes), and a signed room whose journal left no seat at all
    // shows it ended. Neither is restored, and the first is kept whole.
    let listed = !rec.members.is_empty();
    let roster_has_a_member = rec
        .members
        .iter()
        .any(|m| state.roster.get(&m.name.to_ascii_lowercase()).is_some());
    let ended_on_purpose = replayed.as_ref().is_some_and(|r| r.state.pins.is_empty());
    if listed && !roster_has_a_member && !ended_on_purpose {
        return set_aside(state, rec, "none of the room's members is on the roster");
    }
    // A signed room whose journal still seats someone but whose saved members
    // include none of the seats (an empty or damaged member list) is not a room
    // that ended: it is kept whole and set aside, never restored empty and
    // then deleted by the next save. A seat held under a key the agent no
    // longer has (a rotation a crash cut short) is kept here and put right by
    // the registry reconciliation, which moves it or drops it with a record.
    let usable = |pins: &HashMap<String, PublicKey>| {
        rec.members
            .iter()
            .any(|m| pins.contains_key(&m.name.to_ascii_lowercase()))
    };
    if replayed
        .as_ref()
        .is_some_and(|r| !r.state.pins.is_empty() && !usable(&r.state.pins))
    {
        return set_aside(
            state,
            rec,
            "the room's seats are held by nobody that can be restored",
        );
    }
    let saved_members = match &replayed {
        Some(r) => rec
            .members
            .into_iter()
            .filter(|m| r.state.pins.contains_key(&m.name.to_ascii_lowercase()))
            .collect(),
        None => rec.members,
    };
    let topics = super::topics::RoomTopics::restored(rec.topics, rec.next_topic_id);
    let name: Arc<str> = room_name.as_str().into();
    let RoomLog {
        log,
        reserved,
        mut skipped,
    } = restore_room_log(state, ids, &name, rec.messages);
    let mut st = RoomState {
        appended: log.len() as u64,
        log,
        topics,
        ..RoomState::default()
    };
    let joined = restore_members(state, &mut st, saved_members, &mut skipped);
    if st.members.is_empty() {
        state.release_bytes(reserved);
        return skipped + 1;
    }
    let mut trimmed = false;
    let signed = replayed.map(|r| {
        let public = r.public;
        let (description, changed) = seat_signed(state, &mut st, r);
        trimmed = changed;
        (description, public)
    });
    if st.signed.as_ref().is_some_and(|s| s.overflow) {
        // The trimming the restore owes this room does not fit in its
        // journal: it is set aside whole rather than restored with seats
        // that left, or lost.
        state.release_bytes(reserved);
        let raw = spare.and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok());
        return match raw {
            Some(rec) => keep_unsavable(state, &key, rec),
            None => skipped + 1,
        };
    }
    if signed.is_none() {
        restore_invites(&mut st, rec.invited);
    }
    st.publish_oldest();
    let invited: Vec<String> = st.invited.iter().cloned().collect();
    // A signed room's visibility comes from its verified `create`, not the file.
    let private = match &signed {
        Some((_, public)) => !public,
        None => rec.private,
    };
    let signed = signed.map(|(description, _)| description);
    let description = match signed {
        Some(description) => description,
        None => rec.description,
    };
    let room = Arc::new(Room {
        name,
        private,
        description,
        system,
        oldest: st.oldest.clone(),
        inner: parking_lot::Mutex::new(st),
    });
    for agent in joined {
        agent.inner.lock().rooms.push(room.clone());
    }
    note_invitations(state, &key, &invited);
    if trimmed {
        state.restore_dirty.lock().push(key.clone());
    }
    if state.rooms.try_insert(&key, room).is_ok() {
        if !private {
            state.public_names.write().insert(key);
        }
        skipped
    } else {
        state.release_bytes(reserved);
        skipped + 1
    }
}

/// Determine which retained messages of a system room the roster and key
/// registry vouch for (see [`verified_retained`]); returns per-message
/// verdicts and the set of vouched keys without mutating `rec`.
fn vouch_retained(
    state: &State,
    key: &str,
    rec: &RoomRec,
) -> (Vec<Option<PublicKey>>, HashSet<PublicKey>) {
    let retained: Vec<(&str, &str)> = rec
        .messages
        .iter()
        .map(|m| (m.from.as_str(), m.body.as_str()))
        .collect();
    let verdicts = verified_retained(key, &retained, &state.homes, |from, k| {
        state.trusts_sender_key(from, k)
    });
    let keys: HashSet<PublicKey> = verdicts.iter().flatten().copied().collect();
    (verdicts, keys)
}

/// Install a replayed signed room's state in `st`, trimmed to what is really
/// here: only members that were seated keep their pinned key (the rest left
/// the roster, as `leave_all_rooms` would have had them leave, and with them
/// their roles), only invitees still on the roster keep their invitation and
/// Welcome. Returns the room's description, and whether the trimming added
/// records to the journal (the stored room is then out of date).
fn seat_signed(state: &State, st: &mut RoomState, replayed: Replayed) -> (Option<String>, bool) {
    let Replayed {
        state: mut signed,
        description,
        ..
    } = replayed;
    let journaled = signed.journal.len();
    let gone: Vec<String> = signed
        .pins
        .keys()
        .filter(|name| !st.members.contains_key(name.as_str()))
        .cloned()
        .collect();
    // What the restore trims is journaled as the daemon's own `drop` records,
    // so the next replay trims at the same point and the live room and its
    // journal agree about what holds a seat.
    let mut gone = gone;
    gone.sort_unstable();
    for name in gone {
        signed.unseat(&name);
        if !signed.system {
            signed.record(&crate::bus::signed_persist::OpRec::dropped(&name));
        }
    }
    let mut stale: Vec<String> = signed
        .invitations
        .keys()
        .filter(|name| state.roster.get(name).is_none() || st.members.contains_key(name.as_str()))
        .cloned()
        .collect();
    stale.sort_unstable();
    for name in stale {
        signed.invitations.remove(&name);
        signed.welcomes.remove(&name);
        if !signed.system && state.roster.get(&name).is_none() {
            signed.record(&crate::bus::signed_persist::OpRec::dropped(&name));
        }
    }
    let (pins, invitations) = (&signed.pins, &signed.invitations);
    signed
        .welcomes
        .retain(|name, _| pins.contains_key(name) || invitations.contains_key(name));
    st.invited = signed.invitations.keys().cloned().collect();
    let trimmed = signed.journal.len() != journaled;
    st.signed = Some(signed);
    (description, trimmed)
}

/// A room's retained messages: the newest [`State::room_capacity`] of the
/// valid ones whose id is free, oldest first, as many as the byte budget
/// takes.
/// A verified room whose restore-time trimming does not fit its journal: kept
/// whole exactly like a live room that overflowed (see `Bus::quarantine_overflowed`),
/// in the list the file snapshot carries and the store takes, and its name
/// reserved, so nothing can start a second history under it. The original
/// record is what is kept, not the trimmed one.
fn keep_unsavable(state: &State, key: &str, rec: serde_json::Value) -> usize {
    tracing::error!(room = %key, "a room's journal has no space for the records the restore must add (a seat or invitation whose holder left); it is set aside whole and its name reserved");
    state.quarantined_names.lock().insert(key.to_string());
    state.set_aside.lock().push(rec);
    1
}

/// Keep a room that could not be restored, whole, for the store's
/// quarantine (written before anything deletes it), and count it as skipped.
fn set_aside(state: &State, rec: RoomRec, why: &str) -> usize {
    tracing::error!(room = %rec.name, why, "a room could not be restored; it is set aside, not deleted");
    state.quarantine.lock().push((rec, why.to_string()));
    1
}

fn restore_room_log(
    state: &State,
    ids: &mut HashSet<u64>,
    room: &Arc<str>,
    messages: Vec<MsgRec>,
) -> RoomLog {
    let mut messages = messages;
    sort_dedupe(&mut messages);
    let total = messages.len();
    messages.retain(|m| {
        AgentName::parse(&m.from).is_ok()
            && super::validate_body(&m.body).is_ok()
            && m.id < ID_LIMIT
            && ids.insert(m.id)
    });
    let excess = messages.len().saturating_sub(state.room_capacity);
    let mut out = RoomLog {
        log: VecDeque::new(),
        reserved: 0,
        skipped: total - messages.len() + excess,
    };
    for m in messages.into_iter().skip(excess) {
        let cost = m.body.len() + super::MESSAGE_OVERHEAD_BYTES;
        if !state.try_reserve_bytes(cost) {
            out.skipped += 1;
            continue;
        }
        out.reserved += cost;
        let body: Box<str> = m.body.into();
        let body_len = json_len(&body);
        let target = Target {
            to: state.no_agent.clone(),
            to_gen: 0,
            room: Some(room.clone()),
        };
        out.log.push_back(Arc::new(Msg::new(
            m.id,
            m.from.into(),
            target,
            body,
            body_len,
            m.created_ms,
        )));
    }
    out
}

/// Seat the saved members that are still on the roster, up to the room's and
/// each agent's caps, with the unread count their cursor implies. Returns
/// the agents seated; adds the entries it dropped to `skipped`.
fn restore_members(
    state: &State,
    st: &mut RoomState,
    members: Vec<MemberRec>,
    skipped: &mut usize,
) -> Vec<Arc<Agent>> {
    let mut joined = Vec::new();
    for m in members {
        let Some(agent) = state.roster.get(&m.name.to_ascii_lowercase()) else {
            continue;
        };
        let key = Key::fold(&agent.name).as_str().to_string();
        // A restore applies what was accepted when it was saved: it never
        // trims a seat to the per-agent cap (the cap is for admission, and
        // dropping a seat here would leave the journal's pin without a
        // member). An agent already over the cap is logged and may not join
        // more rooms until it leaves some.
        if st.members.contains_key(&key) || st.members.len() >= MAX_ROOM_MEMBERS {
            *skipped += 1;
            continue;
        }
        if agent.inner.lock().rooms.len() >= MAX_ROOMS_PER_AGENT {
            tracing::warn!(
                agent = %agent.name,
                "restored an agent into more rooms than the per-agent cap; no more joins until it leaves some"
            );
        }
        let unread = st
            .log
            .iter()
            .filter(|msg| msg.id > m.cursor && !msg.from.eq_ignore_ascii_case(&agent.name))
            .count();
        let own_ids: VecDeque<u64> = st
            .log
            .iter()
            .filter(|msg| msg.from.eq_ignore_ascii_case(&agent.name))
            .map(|msg| msg.id)
            .collect();
        let own = own_ids.len() as u64;
        st.members.insert(
            key,
            Member {
                gen: super::rooms::next_member_gen(),
                name: agent.name.clone(),
                signal: agent.signal.clone(),
                cursor: m.cursor,
                acknowledged: m.cursor,
                own,
                own_ids,
                // The backlog the cursor implies plus what it had already
                // lost: the rest of the room's past is settled.
                settled: (st.appended - own).saturating_sub(unread as u64 + m.skipped),
            },
        );
        joined.push(agent);
    }
    joined
}

/// Keep the invitations that are valid names, folded as the live daemon
/// stores them, for agents who are not already in, up to what the room has
/// space for.
fn restore_invites(st: &mut RoomState, invited: Vec<String>) {
    let room_for_invites = MAX_ROOM_MEMBERS - st.members.len();
    let folded: Vec<String> = invited
        .iter()
        .filter_map(|who| AgentName::parse(who).ok())
        .map(|who| who.folded())
        .filter(|who| !st.members.contains_key(who))
        .collect();
    st.invited = folded.into_iter().take(room_for_invites).collect();
}

/// Tell each invited agent still on the roster that `room` is waiting.
fn note_invitations(state: &State, room: &str, invited: &[String]) {
    for who in invited {
        if let Some(agent) = state.roster.get(who) {
            let mut st = agent.inner.lock();
            if st.invited_to.len() < MAX_ROOMS_PER_AGENT {
                st.invited_to.insert(room.to_string());
            }
        }
    }
}

impl Bus {
    /// A mailbox holding what the snapshot `bytes` (the JSON `close` writes
    /// to `snapshot.json`) describe, with the default [`Retention`]. The
    /// same restore as [`Bus::new`] runs, so what a build would not allow is
    /// dropped rather than trusted; nothing is read from or deleted on disk.
    ///
    /// The bus has no data directory: [`close`](Self::close) logs a failure
    /// to write instead of saving. Use [`snapshot_bytes`](Self::snapshot_bytes)
    /// to take the contents back out.
    ///
    /// # Errors
    ///
    /// [`SnapshotError::Corrupt`] when `bytes` are not a snapshot,
    /// [`SnapshotError::Version`] when it has another layout.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::bus::Bus;
    ///
    /// let bus = Bus::from_snapshot_bytes(
    ///     br#"{"version":1,"next_id":1,"messages_sent":0,"agents":[],"holds":[],"messages":[]}"#,
    /// )
    /// .unwrap();
    /// let again = Bus::from_snapshot_bytes(&bus.snapshot_bytes()).unwrap();
    /// assert_eq!(bus.snapshot_bytes().len(), again.snapshot_bytes().len());
    /// assert!(Bus::from_snapshot_bytes(b"not json").is_err());
    /// ```
    pub fn from_snapshot_bytes(bytes: &[u8]) -> Result<Self, SnapshotError> {
        let state = rebuild(parse(bytes)?, &[]);
        Ok(Self {
            state,
            retention: parking_lot::RwLock::new(Retention::default()),
            retention_changed: tokio::sync::Notify::new(),
            backups: crate::backup::api::Manager::new(std::path::Path::new("")),
            data_dir: PathBuf::new(),
            clock: Clock::System,
            traffic: super::traffic::Traffic::default(),
            store: None,
            telemetry: super::db::Telemetry::default(),
            persist_health: super::health::PersistTracker::default(),
            journal: None,
            send_gate: super::gate::Gate::default(),
            restored_from_snapshot: false,
            legacy_snapshot: false,
            joined: std::sync::OnceLock::new(),
            welcome: crate::welcome::WelcomeStats::default(),
            startup: parking_lot::Mutex::new(super::Startup::Done),
            home: super::home::HomePolicy::default(),
        })
    }

    /// The mailbox as snapshot JSON, as [`close`](Self::close) would write
    /// it, without closing the bus. Live traffic running at the same time
    /// may or may not be in it.
    pub fn snapshot_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&capture(&self.state)).expect("a snapshot serializes to JSON")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{Bus, SignedRequest};
    use crate::names::{AgentName, RoomName};
    use crate::signed::{register_key_payload, Keypair, SignedOp};

    thread_local! {
        pub(super) static DRAIN_ON_COPY: std::cell::Cell<Option<Arc<Room>>> = const { std::cell::Cell::new(None) };
    }

    #[tokio::test]
    async fn room_copy_releases_lock_and_keeps_captured_messages() {
        for checked in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let bus = Bus::new(dir.path()).unwrap();
            let who = AgentName::parse("alice").unwrap();
            let name = RoomName::parse("den").unwrap();
            bus.register(&who).await.unwrap();
            bus.create_room(&who, &name, false, None).await.unwrap();
            let room = bus.open().unwrap().rooms.get("den").unwrap();
            for body in ["first", "second"] {
                bus.send_room(&who, &name, body.into()).await.unwrap();
            }
            let ids: Vec<_> = room.inner.lock().log.iter().map(|m| m.id).collect();
            DRAIN_ON_COPY.set(Some(room.clone()));
            let rec = if checked {
                room_rec(&room).unwrap()
            } else {
                room_rec_unchecked(&room)
            };
            assert!(room.inner.lock().log.is_empty());
            assert_eq!(rec.messages.iter().map(|m| m.id).collect::<Vec<_>>(), ids);
            assert_eq!(rec.messages[0].body, "first");
            assert_eq!(rec.messages[1].body, "second");
        }
    }

    /// A bus over `dir` (with a store when `stored`) holding the signed room
    /// `den` founded by alice.
    async fn bus_with_den(dir: &std::path::Path, stored: bool) -> Bus {
        let bus = Bus::new(dir).unwrap();
        let bus = if stored {
            bus.with_store(&dir.join(crate::bus::STORE_FILE)).unwrap()
        } else {
            bus
        };
        let alice = AgentName::parse("alice").unwrap();
        bus.register(&alice).await.unwrap();
        let keys = Keypair::from_seed([1; 32]);
        let key = keys.public();
        let sig = keys.sign(&register_key_payload("alice", &key));
        bus.register_key(&alice, key, &sig).await.unwrap();
        let op = SignedOp::Create {
            description: String::new(),
            public: false,
        };
        let signature = keys.sign(&op.payload("den", "alice", 1));
        bus.signed_op(SignedRequest {
            agent: alice,
            room: RoomName::parse("den").unwrap(),
            counter: 1,
            op,
            signature,
        })
        .await
        .unwrap();
        bus
    }

    fn force_overflow(bus: &Bus) {
        let state = bus.open().unwrap();
        let room = state.rooms.get("den").expect("den exists");
        room.inner.lock().signed.as_mut().unwrap().overflow = true;
    }

    /// A live room that cannot be serialized is reported, not left out.
    #[tokio::test]
    async fn test_capture_reports_the_rooms_it_cannot_save() {
        let dir = tempfile::tempdir().unwrap();
        let bus = bus_with_den(dir.path(), false).await;
        let state = bus.open().unwrap();
        assert!(capture_checked(state).1.is_empty());
        force_overflow(&bus);
        let (snapshot, unsaved) = capture_checked(bus.open().unwrap());
        assert_eq!(unsaved, ["den"]);
        assert!(snapshot.rooms.is_empty());
    }

    /// A clean stop with an unserializable room sets that room aside whole in
    /// the quarantine (its stale stored row is not left behind to restore a
    /// member who left) and saves everything else as usual: the room is not
    /// live after a restart, and it is in the quarantine table.
    #[tokio::test]
    async fn test_a_clean_stop_with_an_unsaveable_room_sets_it_aside() {
        let dir = tempfile::tempdir().unwrap();
        let bus = bus_with_den(dir.path(), true).await;
        force_overflow(&bus);
        bus.close_checked(std::time::Duration::ZERO)
            .await
            .expect("the rest of the state is saved");
        let conn = rusqlite::Connection::open(dir.path().join(crate::bus::STORE_FILE)).unwrap();
        let live: i64 = conn
            .query_row("SELECT count(*) FROM rooms", [], |r| r.get(0))
            .unwrap();
        let aside: i64 = conn
            .query_row(
                "SELECT count(*) FROM quarantined_rooms WHERE name = 'den'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((live, aside), (0, 1), "no stale row; one quarantined copy");
        let snapshots: i64 = conn
            .query_row("SELECT count(*) FROM state_snapshot", [], |r| r.get(0))
            .unwrap();
        assert_eq!(snapshots, 1, "the replacement snapshot was written");
        let back = Bus::new(dir.path())
            .unwrap()
            .with_store(&dir.path().join(crate::bus::STORE_FILE))
            .unwrap();
        let alice = AgentName::parse("alice").unwrap();
        assert!(back
            .signed_room_info(&alice, &RoomName::parse("den").unwrap())
            .await
            .is_err());
        assert_eq!(back.quarantined_rooms(), 1);
    }

    /// Opens a second connection to the store and installs a trigger that
    /// makes every insert into the quarantine fail, as a full disk would.
    fn break_quarantine(dir: &std::path::Path) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open(dir.join(crate::bus::STORE_FILE)).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER no_quarantine BEFORE INSERT ON quarantined_rooms
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();
        conn
    }

    fn quarantine_rows(dir: &std::path::Path) -> i64 {
        rusqlite::Connection::open(dir.join(crate::bus::STORE_FILE))
            .unwrap()
            .query_row("SELECT count(*) FROM quarantined_rooms", [], |r| r.get(0))
            .unwrap()
    }

    /// A quarantine write that fails every time fails the stop, with no unread
    /// mail at all: the room stays live and dirty, the durable row and the old
    /// state are kept, and nothing is archived.
    #[tokio::test]
    async fn test_a_quarantine_that_never_commits_fails_the_stop() {
        let dir = tempfile::tempdir().unwrap();
        let bus = bus_with_den(dir.path(), true).await;
        let _trigger = break_quarantine(dir.path());
        force_overflow(&bus);
        let state = bus.open().unwrap();
        let err = bus
            .close_checked(std::time::Duration::ZERO)
            .await
            .expect_err("a room that could not be set aside fails the stop");
        assert_eq!((err.unsaved_unread, err.unsaved_rooms), (0, 1));
        assert_eq!(quarantine_rows(dir.path()), 0);
        let live: i64 = rusqlite::Connection::open(dir.path().join(crate::bus::STORE_FILE))
            .unwrap()
            .query_row("SELECT count(*) FROM rooms", [], |r| r.get(0))
            .unwrap();
        assert_eq!(live, 1, "the durable row is kept");
        assert!(state.rooms.get("den").is_some(), "still live");
        assert!(bus.persistence_health().dirty_entities > 0);
    }

    /// A transient failure is retried within the shutdown budget: the room is
    /// archived whole and the stop succeeds.
    #[tokio::test]
    async fn test_a_transient_quarantine_failure_is_retried_at_stop() {
        let dir = tempfile::tempdir().unwrap();
        let bus = bus_with_den(dir.path(), true).await;
        let trigger = break_quarantine(dir.path());
        force_overflow(&bus);
        let healer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            trigger.execute_batch("DROP TRIGGER no_quarantine").unwrap();
        });
        bus.close_checked(std::time::Duration::from_secs(20))
            .await
            .expect("the retry commits once the failure clears");
        healer.join().unwrap();
        assert_eq!(quarantine_rows(dir.path()), 1);
        assert_eq!(bus.persistence_health().dirty_entities, 0);
        let body: String = rusqlite::Connection::open(dir.path().join(crate::bus::STORE_FILE))
            .unwrap()
            .query_row("SELECT record_json FROM quarantined_rooms", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(body.contains("\"den\""), "the whole room is archived");
    }

    /// A room set aside takes back the reverse link of every pending invitee
    /// too (a bounded set that a dead name would otherwise occupy).
    #[tokio::test]
    async fn test_retiring_a_room_clears_its_pending_invitees_links() {
        let dir = tempfile::tempdir().unwrap();
        let bus = bus_with_den(dir.path(), true).await;
        let carol = AgentName::parse("carol").unwrap();
        bus.register(&carol).await.unwrap();
        let state = bus.open().unwrap();
        let room = state.rooms.get("den").expect("den exists");
        room.inner.lock().invited.insert("carol".into());
        state
            .agent("carol", "carol")
            .unwrap()
            .inner
            .lock()
            .invited_to
            .insert("den".into());
        state.retire_unsavable(&room);
        let carol = state.agent("carol", "carol").unwrap();
        assert!(!carol.inner.lock().invited_to.contains("den"));
    }

    /// A locked database cannot stretch a stop past its budget: the wait for
    /// the lock is the short shutdown one from the first attempt on, and the
    /// stop fails (it does not hang) when the room cannot be set aside.
    #[tokio::test]
    async fn test_a_locked_database_does_not_stretch_a_zero_budget_stop() {
        let dir = tempfile::tempdir().unwrap();
        let bus = bus_with_den(dir.path(), true).await;
        force_overflow(&bus);
        let holder = rusqlite::Connection::open(dir.path().join(crate::bus::STORE_FILE)).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let started = std::time::Instant::now();
        let err = bus
            .close_checked(std::time::Duration::ZERO)
            .await
            .expect_err("the room could not be set aside");
        assert_eq!(err.unsaved_rooms, 1);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "took {:?}",
            started.elapsed()
        );
        holder.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn test_save_propagates_final_buffered_write_error_without_promotion() {
        struct FailFinalWrite;
        impl Write for FailFinalWrite {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("simulated full disk on final flush"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let bus = Bus::new(dir.path()).unwrap();
        let snap = capture(bus.open().unwrap());
        let good = path(dir.path());
        fs::write(&good, b"previous-good-snapshot").unwrap();
        let err = save_with(
            dir.path(),
            &snap,
            |tmp| {
                // Create an empty tmp file so rename would succeed if the error were swallowed.
                fs::write(tmp, b"").unwrap();
                Ok(FailFinalWrite)
            },
            |_| Ok(()),
        );
        assert!(
            err.is_err(),
            "final buffered write error must be propagated"
        );
        assert_eq!(
            fs::read(&good).unwrap(),
            b"previous-good-snapshot",
            "existing good snapshot must not be overwritten"
        );
        assert!(
            !dir.path().join(format!("{SNAPSHOT_FILE}.tmp")).exists(),
            "failed temp file is cleaned up"
        );
    }

    #[tokio::test]
    async fn test_file_close_checked_reports_unsaved_unread_and_retries() {
        let dir = tempfile::tempdir().unwrap();
        let bus = Bus::new(dir.path()).unwrap();
        let alice = AgentName::parse("alice").unwrap();
        let bob = AgentName::parse("bob").unwrap();
        bus.register(&alice).await.unwrap();
        bus.register(&bob).await.unwrap();
        bus.send(&alice, &bob, "important".into()).await.unwrap();
        let tmp = dir.path().join(format!("{SNAPSHOT_FILE}.tmp"));
        fs::create_dir(&tmp).unwrap();

        let err = bus
            .close_checked(std::time::Duration::ZERO)
            .await
            .expect_err("failed file snapshot with unread mail must return CloseError");
        assert_eq!((err.unsaved_unread, err.unsaved_rooms), (1, 0));

        // Zero unread direct mail still closes cleanly when the file save fails.
        let dir_empty = tempfile::tempdir().unwrap();
        let bus_empty = Bus::new(dir_empty.path()).unwrap();
        fs::create_dir(dir_empty.path().join(format!("{SNAPSHOT_FILE}.tmp"))).unwrap();
        bus_empty
            .close_checked(std::time::Duration::ZERO)
            .await
            .expect("zero unread mail closes Ok even if file save fails");

        // Removing the obstacle within the retry budget allows close_checked to succeed.
        let dir2 = tempfile::tempdir().unwrap();
        let bus2 = Bus::new(dir2.path()).unwrap();
        bus2.register(&alice).await.unwrap();
        bus2.register(&bob).await.unwrap();
        bus2.send(&alice, &bob, "retry-me".into()).await.unwrap();
        let tmp2 = dir2.path().join(format!("{SNAPSHOT_FILE}.tmp"));
        fs::create_dir(&tmp2).unwrap();
        let clearer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            let _ = fs::remove_dir(&tmp2);
        });
        bus2.close_checked(std::time::Duration::from_secs(3))
            .await
            .expect("retry budget should succeed once obstacle clears");
        clearer.join().unwrap();
        assert!(path(dir2.path()).exists());
    }
}
