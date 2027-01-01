//! The key registry: which public key owns which name, kept on disk.
//!
//! Mail lives only in memory, but identity does not: an agent's name, once
//! bound to an Ed25519 public key (`PUT /agents/{agent}/key`), stays reserved
//! for that key across idle expiry, crashes and restarts. Only a deregister
//! signed by the key releases it. A name in the registry that is not on the
//! roster comes back only through a `reclaim` proven by its key, which binds
//! the key to the new registration at once.
//!
//! The registry is opt-in for the library ([`Bus::with_key_registry`]) and
//! always on in the daemon, at `{MENTISCHAT_DIR}/keys.jsonl`. It holds public
//! data only: names, public keys and the proofs of possession that bound them.
//!
//! # File format
//!
//! One JSON object per line, appended and `fsync`ed before the change it
//! records takes effect, in a `0600` file inside a `0700` directory:
//!
//! ```text
//! {"bind":{"agent":"Vega","key":"<64 hex>","proof":"<128 hex>"}}
//! {"counter":{"agent":"vega","counter":1731300000000000}}
//! {"release":{"agent":"vega"}}
//! {"rotate":{"agent":"vega","old_key":"<64 hex>","new_key":"<64 hex>","counter":1731300000000001,"signature":"<128 hex>","proof":"<128 hex>"}}
//! ```
//!
//! - `bind` records the name as registered and the signature over
//!   [`register_key_payload`] that bound the key. On load the proof is checked
//!   again, so an edited file cannot bind a key nobody holds; a record that
//!   fails is dropped and counted.
//! - `counter` raises the highest counter the key has signed for its name
//!   (reclaims, deregisters, KeyPackages), so a captured proof cannot be
//!   replayed after a restart.
//! - `role` records an appointment or demotion against the current key.
//! - `release` frees the name but keeps an appointment for a signed return.
//! - `rotate` replaces the key: `signature` is the old key's, over
//!   [`rotate_key_payload`], and `proof` the new key's, over
//!   [`register_key_payload`]. On load both are checked again and the old key
//!   must be the one bound. The chain of rotations behind a name's key (the
//!   last 64) is its lineage: a ban of an old key follows the agent to the keys
//!   it rotated to, so compaction writes the first key's `bind` and every
//!   `rotate` after it, and each link is verified again on load.
//!
//! On open the log is compacted: rewritten, atomically (the replacement is
//! written, synced and opened before it is renamed, and the directory is
//! synced), with a `bind`, its `rotate` lines and one `counter` line per live
//! binding. If that cannot be done the registry refuses every `bind` and
//! `rotate` until a later attempt succeeds, rather than acknowledging changes
//! it cannot keep. Binding is rare (once per identity),
//! so every write is an append plus `fsync` and never touches the message
//! path. What a writer of the file can still do is delete or roll back
//! records, the same power as editing the snapshot; it cannot forge a binding.
//!
//! [`Bus::with_key_registry`]: super::Bus::with_key_registry

use super::AgentRole;
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::signed::{
    register_key_payload_for, rotate_key_payload_for, verify_stored, HomeId, PublicKey, Signature,
};

/// The registry's file name under the daemon's data directory.
pub const KEY_REGISTRY_FILE: &str = "keys.jsonl";

/// One binding: the name as registered, its key, the proof that bound it, and
/// the highest counter the key has signed for the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Bound {
    pub key: PublicKey,
    pub proof: Signature,
    pub counter: u64,
    /// Absent for bindings predating durable appointments.
    pub role: Option<AgentRole>,
}

/// What [`Bus::with_key_registry`](super::Bus::with_key_registry) found in an
/// existing registry file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyRegistryLoad {
    /// Bindings restored.
    pub bound: usize,
    /// Lines dropped: unparsable, or a `bind` whose proof does not verify.
    pub dropped: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Record {
    Bind {
        agent: String,
        key: String,
        proof: String,
    },
    Counter {
        agent: String,
        counter: u64,
    },
    Role {
        agent: String,
        key: String,
        role: String,
    },
    Release {
        agent: String,
        #[serde(default)]
        counter: u64,
    },
    Rotate {
        agent: String,
        old_key: String,
        new_key: String,
        counter: u64,
        signature: String,
        proof: String,
    },
}

/// A key rotation as the registry records it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Rotation {
    /// The key being replaced.
    pub old: PublicKey,
    /// The key replacing it.
    pub new: PublicKey,
    /// The signer's counter.
    pub counter: u64,
    /// The old key's signature over [`rotate_key_payload`].
    pub signature: Signature,
    /// The new key's signature over [`register_key_payload`].
    pub proof: Signature,
}

impl Rotation {
    /// Whether both signatures hold for `name`, as v1 or as v2 for any of
    /// `homes` (the homes the daemon has used: see [`crate::home`]).
    pub(super) fn verifies(&self, name: &str, homes: &[HomeId]) -> bool {
        verify_stored(&self.old, &self.signature, homes, |b| {
            rotate_key_payload_for(b, name, self.counter, &self.new)
        }) && verify_stored(&self.new, &self.proof, homes, |b| {
            register_key_payload_for(b, name, &self.new)
        })
    }
}

/// How many past rotations of one name the registry keeps as lineage.
const MAX_LINEAGE: usize = 64;

/// The verified rotations that led one name to its current key: the proof that
/// bound the first key, and each rotation after it, oldest first. Compaction
/// writes it back as a `bind` and `rotate` lines, so every link is checked
/// again on load.
#[derive(Debug, Clone)]
struct Chain {
    base_proof: Signature,
    links: Vec<Rotation>,
}

/// Where appends go.
enum Sink {
    /// Staged: bindings live in memory until [`KeyRing::commit_staged`]
    /// writes them.
    Staged,
    /// Open for appending.
    Open(fs::File),
    /// Writing the registry failed (compaction, reopen or an append): nothing
    /// is acknowledged until a retry succeeds, so a change is never reported
    /// durable that is not.
    Failed,
}

/// Everything the registry guards, under one lock (one lock order, so
/// concurrent callers cannot deadlock).
struct Inner {
    /// Folded name -> (name as registered, binding).
    entries: HashMap<String, (String, Bound)>,
    /// Released names are free. Only a fresh proof can reclaim their appointment.
    released: HashMap<String, Bound>,
    /// Folded name -> the verified rotations behind its current key.
    lineage: HashMap<String, Chain>,
    sink: Sink,
    /// The homes stored signatures may name.
    homes: Vec<HomeId>,
}

/// The on-disk key registry, with its bindings in memory for lookups.
pub(super) struct KeyRing {
    inner: Mutex<Inner>,
    /// Where the registry lives.
    path: std::path::PathBuf,
    /// While set, every write fails without touching the file: the fault a
    /// full or read-only disk would cause, for tests of the callers' error
    /// handling (see [`KeyRing::inject_fault`]). Built only for tests.
    #[cfg(any(test, feature = "test-faults"))]
    fault: std::sync::atomic::AtomicBool,
}

fn fold(name: &str) -> String {
    name.to_ascii_lowercase()
}

fn unavailable() -> io::Error {
    io::Error::other("the key registry is not durable: its last write failed")
}

impl KeyRing {
    /// Open the registry at `path`, creating its directory (`0700`) and file
    /// (`0600`) if missing, replaying and verifying what is there, and
    /// compacting it.
    ///
    /// # Errors
    ///
    /// Any filesystem error creating, reading or rewriting the file.
    pub fn open(path: &Path, homes: Vec<HomeId>) -> io::Result<(Self, KeyRegistryLoad)> {
        let (ring, load) = Self::open_staged(path, homes)?;
        ring.commit_staged()?;
        Ok((ring, load))
    }

    /// Read the registry at `path` without writing anything: a binding made
    /// now lives in memory, and the file is created or compacted by
    /// [`commit_staged`](Self::commit_staged). The daemon stages the registry
    /// so a refused start leaves the file as it was.
    ///
    /// # Errors
    ///
    /// As [`open`](Self::open), for what is read.
    pub fn open_staged(path: &Path, homes: Vec<HomeId>) -> io::Result<(Self, KeyRegistryLoad)> {
        if let Some(dir) = path.parent() {
            crate::private::ensure_private_dir(dir)?;
        }
        let mut inner = Inner {
            entries: HashMap::new(),
            released: HashMap::new(),
            lineage: HashMap::new(),
            sink: Sink::Staged,
            homes,
        };
        let mut load = KeyRegistryLoad::default();
        if let Some(file) = crate::private::open_secret(path)? {
            for line in io::BufReader::new(file).lines() {
                let line = line?;
                if line.trim().is_empty() {
                    continue;
                }
                if !apply(&mut inner, &line) {
                    load.dropped += 1;
                }
            }
        }
        load.bound = inner.entries.len();
        Ok((
            Self {
                inner: Mutex::new(inner),
                path: path.to_path_buf(),
                #[cfg(any(test, feature = "test-faults"))]
                fault: std::sync::atomic::AtomicBool::new(false),
            },
            load,
        ))
    }

    /// Write the registry: compact it to what is bound now (which includes
    /// every binding made while it was staged) and open it for appending.
    /// The replacement is written, synced and opened before it is renamed
    /// over the old file, and the directory is synced after, so a crash leaves
    /// the old log or the new one and a failure leaves no half-state. Does
    /// nothing when the registry is already open for appending. After a
    /// failure it may be called again.
    ///
    /// # Errors
    ///
    /// Any filesystem error compacting or opening the file. The registry then
    /// refuses every change (`bind`, `rotate`) until a later call succeeds.
    pub fn commit_staged(&self) -> io::Result<()> {
        let mut inner = self.inner.lock();
        self.commit_locked(&mut inner)
    }

    fn commit_locked(&self, inner: &mut Inner) -> io::Result<()> {
        if matches!(inner.sink, Sink::Open(_)) {
            return Ok(());
        }
        match compact(&self.path, inner) {
            Ok(file) => {
                inner.sink = Sink::Open(file);
                Ok(())
            }
            Err(e) => {
                inner.sink = Sink::Failed;
                Err(e)
            }
        }
    }

    /// The binding for the folded name `key`, if any.
    pub fn get(&self, key: &str) -> Option<Bound> {
        self.inner.lock().entries.get(key).map(|(_, b)| *b)
    }

    /// The last appointed key for a freed name, if any.
    pub fn released(&self, key: &str) -> Option<Bound> {
        self.inner.lock().released.get(key).copied()
    }

    /// Caller holds the roster lock, so a role cannot race a replacement.
    pub fn set_role(&self, key: &str, public: PublicKey, role: AgentRole) -> io::Result<()> {
        let mut inner = self.inner.lock();
        let Some((_, bound)) = inner.entries.get(key).filter(|(_, b)| b.key == public) else {
            return Err(unavailable());
        };
        if bound.role == Some(role) {
            return Ok(());
        }
        self.append(
            &mut inner,
            &Record::Role {
                agent: key.to_string(),
                key: public.to_hex(),
                role: role.to_string(),
            },
        )?;
        if let Some((_, bound)) = inner.entries.get_mut(key) {
            bound.role = Some(role);
        }
        Ok(())
    }

    /// The name as it was bound, for the folded name `key`, if any.
    pub fn spelling(&self, key: &str) -> Option<String> {
        self.inner
            .lock()
            .entries
            .get(key)
            .map(|(name, _)| name.clone())
    }

    /// Whether the folded name `key` is reserved by a binding.
    pub fn contains(&self, key: &str) -> bool {
        self.inner.lock().entries.contains_key(key)
    }

    /// Every key that a verified chain of rotations replaced on the way to
    /// `key`, as the key of any bound name: the keys whose bans follow it.
    pub fn predecessors_of(&self, key: PublicKey) -> Vec<PublicKey> {
        let inner = self.inner.lock();
        inner
            .entries
            .iter()
            .filter(|(_, (_, b))| b.key == key)
            .filter_map(|(folded, _)| inner.lineage.get(folded))
            .flat_map(|chain| chain.links.iter().map(|l| l.old))
            .collect()
    }

    /// The verified rotations that lead the folded name `folded` from `key`
    /// to the key it is bound to now, oldest first: empty when `key` is the
    /// current key, `None` when `key` is not in the name's lineage (so nothing
    /// proves it is the same identity).
    pub fn rotations_since(&self, folded: &str, key: PublicKey) -> Option<Vec<Rotation>> {
        let inner = self.inner.lock();
        let (_, bound) = inner.entries.get(folded)?;
        if bound.key == key {
            return Some(Vec::new());
        }
        let chain = inner.lineage.get(folded)?;
        let at = chain.links.iter().position(|l| l.old == key)?;
        Some(chain.links[at..].to_vec())
    }

    /// Record `key` as bound to `name` by `proof`, durably, then in memory,
    /// as one step under the registry's lock, so two binds of one name
    /// cannot both win. `Ok(false)` when the name is already bound to a
    /// different key (nothing changes); a name already bound to `key` is left
    /// as it is.
    ///
    /// # Errors
    ///
    /// The registry is not durable or the append or `fsync` failed; nothing
    /// changes, in memory either.
    pub fn bind(&self, name: &str, key: PublicKey, proof: Signature) -> io::Result<bool> {
        let folded = fold(name);
        let mut inner = self.inner.lock();
        match inner.entries.get(&folded) {
            Some((_, b)) if b.key == key => return Ok(true),
            Some(_) => return Ok(false),
            None => {}
        }
        self.append(
            &mut inner,
            &Record::Bind {
                agent: name.to_string(),
                key: key.to_hex(),
                proof: proof.to_hex(),
            },
        )?;
        install_binding(&mut inner, name.to_string(), key, proof);
        Ok(true)
    }

    /// Raise the counter of the folded name `key` to `counter`, durably, if
    /// it is bound and the counter is higher.
    pub fn raise_counter(&self, key: &str, counter: u64) -> io::Result<()> {
        let mut inner = self.inner.lock();
        if !inner
            .entries
            .get(key)
            .is_some_and(|(_, b)| counter > b.counter)
        {
            return Ok(());
        }
        self.append(
            &mut inner,
            &Record::Counter {
                agent: key.to_string(),
                counter,
            },
        )?;
        if let Some((_, b)) = inner.entries.get_mut(key) {
            b.counter = b.counter.max(counter);
        }
        Ok(())
    }

    /// Replace the key bound to `name` with `rotation.new`, durably, if
    /// `rotation.old` is the one bound now. `Ok(false)` when it is not, or the
    /// counter is not above the binding's. The rotation joins the name's
    /// lineage (the last [`MAX_LINEAGE`] of them), which the ban check reads.
    ///
    /// # Errors
    ///
    /// The registry is not durable or the append or `fsync` failed; nothing
    /// changes.
    pub fn rotate(&self, name: &str, rotation: Rotation) -> io::Result<bool> {
        let folded = fold(name);
        let mut inner = self.inner.lock();
        let (base, role) = match inner.entries.get(&folded) {
            Some((_, b)) if b.key == rotation.old && rotation.counter > b.counter => {
                (b.proof, b.role)
            }
            _ => return Ok(false),
        };
        self.append(
            &mut inner,
            &Record::Rotate {
                agent: name.to_string(),
                old_key: rotation.old.to_hex(),
                new_key: rotation.new.to_hex(),
                counter: rotation.counter,
                signature: rotation.signature.to_hex(),
                proof: rotation.proof.to_hex(),
            },
        )?;
        extend_chain(&mut inner, &folded, base, rotation);
        inner.entries.insert(
            folded,
            (
                name.to_string(),
                Bound {
                    key: rotation.new,
                    proof: rotation.proof,
                    counter: rotation.counter,
                    role,
                },
            ),
        );
        Ok(true)
    }

    /// Make every later write fail (`true`) or work again (`false`), leaving
    /// the file and the bindings untouched. For tests.
    #[cfg(any(test, feature = "test-faults"))]
    pub fn inject_fault(&self, on: bool) {
        self.fault.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Delete the binding of the folded name `key`, durably.
    pub fn release(&self, key: &str, counter: u64) -> io::Result<()> {
        let mut inner = self.inner.lock();
        if !inner.entries.contains_key(key) {
            return Ok(());
        }
        self.append(
            &mut inner,
            &Record::Release {
                agent: key.to_string(),
                counter,
            },
        )?;
        release_binding(&mut inner, key, counter);
        Ok(())
    }

    /// Append `record` and sync it. Staged, the change waits in memory for the
    /// commit. After a failure the write is first retried whole (compaction
    /// and reopen); if that cannot succeed the error is returned and the
    /// caller changes nothing. A failed append poisons the handle, since it
    /// may have left half a line behind.
    fn append(&self, inner: &mut Inner, record: &Record) -> io::Result<()> {
        #[cfg(any(test, feature = "test-faults"))]
        if self.fault.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(io::Error::other("injected key registry write fault"));
        }
        let mut line = serde_json::to_vec(record).map_err(io::Error::other)?;
        line.push(b'\n');
        if matches!(inner.sink, Sink::Failed) {
            self.commit_locked(inner)?;
        }
        match &mut inner.sink {
            Sink::Staged => Ok(()),
            Sink::Failed => Err(unavailable()),
            Sink::Open(file) => {
                let written = file.write_all(&line).and_then(|()| file.sync_data());
                if written.is_err() {
                    inner.sink = Sink::Failed;
                }
                written
            }
        }
    }
}

/// Add `rotation` to the chain of `folded`, whose current key had `proof`.
fn extend_chain(inner: &mut Inner, folded: &str, proof: Signature, rotation: Rotation) {
    let chain = inner.lineage.entry(folded.to_string()).or_insert(Chain {
        base_proof: proof,
        links: Vec::new(),
    });
    chain.links.push(rotation);
    if chain.links.len() > MAX_LINEAGE {
        let dropped = chain.links.remove(0);
        // The first remaining link's old key is bound by the dropped link's
        // proof: the chain restarts from there.
        chain.base_proof = dropped.proof;
    }
}

fn install_binding(inner: &mut Inner, agent: String, key: PublicKey, proof: Signature) {
    let folded = fold(&agent);
    if let Some((_, b)) = inner.entries.get(&folded).filter(|(_, b)| b.key == key) {
        let bound = Bound { proof, ..*b };
        inner.entries.insert(folded, (agent, bound));
        return;
    }
    inner.lineage.remove(&folded);
    let mut bound = Bound {
        key,
        proof,
        counter: 0,
        role: None,
    };
    if inner.released.get(&folded).is_some_and(|b| b.key == key) {
        if let Some(previous) = inner.released.remove(&folded) {
            bound.counter = previous.counter;
            bound.role = previous.role;
        }
    }
    inner.entries.insert(folded, (agent, bound));
}

fn release_binding(inner: &mut Inner, key: &str, counter: u64) -> bool {
    inner.lineage.remove(key);
    let Some((_, mut bound)) = inner.entries.remove(key) else {
        return false;
    };
    if bound.role.and_then(AgentRole::listed).is_some() {
        bound.counter = bound.counter.max(counter);
        inner.released.insert(key.to_string(), bound);
    }
    true
}

/// Whether every `role` record in a registry file names a key that an earlier
/// `bind` or `rotate` record of the same agent installed. A restore refuses
/// a file that appoints a role for a key it never binds, since the archive's
/// manifest digest does not authenticate a plaintext archive.
///
/// # Errors
/// Fails on a read error or a record line over 64 KiB.
pub(crate) fn roles_are_bound(reader: impl std::io::Read) -> std::io::Result<bool> {
    use std::io::{BufRead, Read};
    const MAX_LINE: u64 = 64 * 1024;
    let mut reader = std::io::BufReader::new(reader);
    let mut known = std::collections::HashSet::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = (&mut reader)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(true);
        }
        if line.len() as u64 > MAX_LINE {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        match serde_json::from_slice::<Record>(&line) {
            Ok(Record::Bind { agent, key, .. }) => {
                known.insert((fold(&agent), key));
            }
            Ok(Record::Rotate { agent, new_key, .. }) => {
                known.insert((fold(&agent), new_key));
            }
            Ok(Record::Role { agent, key, .. })
                if !known.contains(&(fold(&agent), key.clone())) =>
            {
                return Ok(false);
            }
            _ => {}
        }
    }
}

/// Apply one log line to `inner`; `false` when it is dropped.
fn apply(inner: &mut Inner, line: &str) -> bool {
    let Ok(record) = serde_json::from_str::<Record>(line) else {
        return false;
    };
    match record {
        Record::Bind { agent, key, proof } => {
            let (Ok(key), Ok(proof)) = (key.parse::<PublicKey>(), proof.parse::<Signature>())
            else {
                return false;
            };
            if crate::names::AgentName::parse(&agent).is_err()
                || !verify_stored(&key, &proof, &inner.homes, |b| {
                    register_key_payload_for(b, &agent, &key)
                })
            {
                return false;
            }
            install_binding(inner, agent, key, proof);
            true
        }
        Record::Counter { agent, counter } => match inner.entries.get_mut(&fold(&agent)) {
            Some((_, b)) => {
                b.counter = b.counter.max(counter);
                true
            }
            None => false,
        },
        Record::Role { agent, key, role } => {
            let Some((_, bound)) = inner.entries.get_mut(&fold(&agent)) else {
                return false;
            };
            let Ok(role) = role.parse() else {
                return false;
            };
            if bound.key.to_hex() != key {
                return false;
            }
            bound.role = Some(role);
            true
        }
        Record::Release { agent, counter } => release_binding(inner, &fold(&agent), counter),
        Record::Rotate {
            agent,
            old_key,
            new_key,
            counter,
            signature,
            proof,
        } => {
            let parsed = (
                old_key.parse::<PublicKey>(),
                new_key.parse::<PublicKey>(),
                signature.parse::<Signature>(),
                proof.parse::<Signature>(),
            );
            let (Ok(old), Ok(new), Ok(signature), Ok(proof)) = parsed else {
                return false;
            };
            let rotation = Rotation {
                old,
                new,
                counter,
                signature,
                proof,
            };
            let folded = fold(&agent);
            let base = match inner.entries.get(&folded) {
                Some((_, b))
                    if b.key == old
                        && counter > b.counter
                        && rotation.verifies(&agent, &inner.homes) =>
                {
                    b.proof
                }
                _ => return false,
            };
            extend_chain(inner, &folded, base, rotation);
            if let Some((_, b)) = inner.entries.get_mut(&folded) {
                *b = Bound {
                    key: new,
                    role: b.role,
                    proof,
                    counter,
                };
            }
            true
        }
    }
}

/// Write the replacement for `path` (one `bind` per binding, the `rotate`
/// lines of its lineage after it, and a `counter` line), sync it, keep it open
/// for appending, rename it over `path` and sync the directory. Returns the
/// handle; on any failure the temporary file is removed and `path` is as it
/// was.
fn compact(path: &Path, inner: &Inner) -> io::Result<fs::File> {
    let (tmp, mut out) = crate::private::create_unique_tmp(path)?;
    let done = write_entries(&mut out, inner)
        .and_then(|()| out.sync_all())
        .and_then(|()| fs::rename(&tmp, path))
        .and_then(|()| {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            match path.parent() {
                Some(dir) => fs::File::open(dir)?.sync_all(),
                None => Ok(()),
            }
        });
    match done {
        Ok(()) => Ok(out),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn write_entries(out: &mut fs::File, inner: &Inner) -> io::Result<()> {
    // Replay the original binding proof before its appointment and release.
    for (agent, b) in &inner.released {
        write_record(
            out,
            &Record::Bind {
                agent: agent.clone(),
                key: b.key.to_hex(),
                proof: b.proof.to_hex(),
            },
        )?;
        write_role(out, agent, b)?;
        write_record(
            out,
            &Record::Release {
                agent: agent.clone(),
                counter: b.counter,
            },
        )?;
    }
    let mut names: Vec<&String> = inner.entries.keys().collect();
    names.sort();
    for folded in names {
        let (agent, b) = &inner.entries[folded];
        let mut records = Vec::new();
        match inner.lineage.get(folded) {
            Some(chain) if !chain.links.is_empty() => {
                records.push(Record::Bind {
                    agent: agent.clone(),
                    key: chain.links[0].old.to_hex(),
                    proof: chain.base_proof.to_hex(),
                });
                for l in &chain.links {
                    records.push(Record::Rotate {
                        agent: agent.clone(),
                        old_key: l.old.to_hex(),
                        new_key: l.new.to_hex(),
                        counter: l.counter,
                        signature: l.signature.to_hex(),
                        proof: l.proof.to_hex(),
                    });
                }
            }
            _ => records.push(Record::Bind {
                agent: agent.clone(),
                key: b.key.to_hex(),
                proof: b.proof.to_hex(),
            }),
        }
        if b.counter > 0 {
            records.push(Record::Counter {
                agent: folded.clone(),
                counter: b.counter,
            });
        }
        for record in records {
            write_record(out, &record)?;
        }
        write_role(out, agent, b)?;
    }
    Ok(())
}

fn write_role(out: &mut fs::File, agent: &str, b: &Bound) -> io::Result<()> {
    if let Some(role) = b.role {
        write_record(
            out,
            &Record::Role {
                agent: agent.to_string(),
                key: b.key.to_hex(),
                role: role.to_string(),
            },
        )?;
    }
    Ok(())
}

fn write_record(out: &mut fs::File, record: &Record) -> io::Result<()> {
    let mut line = serde_json::to_vec(record).map_err(io::Error::other)?;
    line.push(b'\n');
    out.write_all(&line)
}
