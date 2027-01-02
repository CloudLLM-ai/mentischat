//! [`Client`]: one agent's signed, end-to-end encrypted rooms.
//!
//! Each secure room is an MLS group (RFC 9420, ciphersuite
//! `MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519`) whose members' signature
//! keys are their mentischat Ed25519 identities. The daemon relays opaque
//! bytes in the room's log:
//!
//! ```text
//! mls/1 commit <epoch> <hex>   a Commit made in <epoch>; one per epoch
//! mls/1 app    <epoch> <hex>   an application message
//! ```
//!
//! and hands each invitee its Welcome out of band (`welcome` op). Every
//! message is also an ordinary signed send, so the daemon can refuse
//! non-members and replays without understanding any of it.
//!
//! Reads go through the room's retained history, not `check_inbox`: history
//! does not consume anything, so a client that dies mid-sync repeats the sync
//! instead of losing a Commit and falling out of the group.

use std::collections::{BTreeMap, HashMap};

use openmls::prelude::tls_codec::{Deserialize as TlsDeserialize, Serialize as TlsSerialize};
use openmls::prelude::*;
use openmls::treesync::LeafNodeParameters;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::types::SignatureScheme;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::http::query_escape;
use super::identity::write_private;
use super::{ClientError, Daemon, Identity};
use crate::bus::AgentRole;
use crate::invite::{random_id, Invite, SignedInvite};
use crate::signed::{
    deregister_payload_for, hex_decode_vec, hex_encode, key_packages_payload_for,
    reclaim_payload_for, register_key_payload_for, set_role_payload_for,
    set_target_role_payload_for, Binding, PublicKey, Signature, SignedOp,
};

/// The one ciphersuite: X25519 HPKE, AES-128-GCM, SHA-256, Ed25519.
const SUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;
/// Past epochs a member can still decrypt from, for an application message
/// that raced a Commit in the log.
const PAST_EPOCHS: usize = 3;
/// Plaintext messages kept per room for `history`.
const KEPT_MESSAGES: usize = 1024;
/// How many times a Commit that lost the epoch race is re-made.
const COMMIT_RETRIES: usize = 4;
/// KeyPackages the client keeps on offer.
pub const KEY_PACKAGE_STOCK: usize = 8;

/// When the client refreshes its own key in a room with an MLS self-update
/// (an empty Commit that replaces the member's leaf key and ratchets the group
/// secret), which is what restores confidentiality after a compromise of its
/// state: whoever stole an old key can read nothing sent after the next update.
///
/// A room is due when the client has sent `messages` messages, or `interval`
/// has passed, since its last update, and right after it joins (a joining
/// member may have been added with a reused last-resort KeyPackage). A zero
/// value disables that trigger.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use mentischat::client::UpdatePolicy;
///
/// let policy = UpdatePolicy::default();
/// assert_eq!(policy.messages, 100);
/// assert_eq!(policy.interval, Duration::from_secs(30 * 60));
/// assert!(!UpdatePolicy { messages: 0, interval: Duration::ZERO }.enabled());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdatePolicy {
    /// Update after this many sent messages; 0 for never by count.
    pub messages: u64,
    /// Update after this long; zero for never by time.
    pub interval: std::time::Duration,
}

impl Default for UpdatePolicy {
    /// Every 100 messages or 30 minutes.
    fn default() -> Self {
        Self {
            messages: 100,
            interval: std::time::Duration::from_secs(30 * 60),
        }
    }
}

impl UpdatePolicy {
    /// Whether either trigger is on.
    pub fn enabled(&self) -> bool {
        self.messages > 0 || !self.interval.is_zero()
    }
}

/// A message the client decrypted, as the harness sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Received {
    /// The daemon's message id.
    pub id: u64,
    /// The sender, as authenticated by its MLS credential.
    pub from: String,
    /// The room.
    pub room: String,
    /// The plaintext.
    pub body: String,
    /// UTC RFC 3339 time the daemon accepted it.
    pub created_at: String,
}

/// What the client keeps about one room besides the MLS group.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct RoomLog {
    /// A Commit this client needs fell out of retention: it must be re-added.
    behind: bool,
    /// The Commit this client has posted and not yet had an answer for. The
    /// group holds it as pending until the room's history settles it.
    unanswered: Option<Unanswered>,
    /// The epoch the daemon wants the next Commit to name, counted along the
    /// history; unknown until a Commit has been read. A Commit nobody can use
    /// advances it and not the group's MLS epoch.
    next_wire: Option<u64>,
    /// The daemon's count at the first sync since joining. A Commit below it
    /// was posted before then, and skipping it is not reported.
    joined_at: Option<u64>,
    /// Members, none of them believed alone, seen ahead of the group since it
    /// last moved, each with the key it signed with.
    ahead: BTreeMap<String, String>,
    /// For each member a Commit added, that Commit's message id.
    added: BTreeMap<String, u64>,
    /// The daemon showed an older room than this client had seen; the room is
    /// not used until the user accepts it.
    rolled_back: bool,
    /// Highest MLS epoch this client has held in this room.
    max_epoch: u64,
    /// Highest counter the daemon accepted from this client in this room.
    counter_floor: u64,
    /// A fresh self-update is due as soon as possible (just joined).
    update_due: bool,
    /// Messages this client has sent since its last self-update.
    sent_since_update: u64,
    /// Unix milliseconds of the last self-update, or of joining; 0 = unset.
    last_update_ms: u64,
    /// Unix milliseconds a re-add was last requested, to throttle requests.
    readd_requested_ms: u64,
    /// Highest daemon message id already processed.
    last_id: u64,
    /// This client created the room. Kept so saved state still loads; roles
    /// come from the daemon (`admins`).
    owner: bool,
    /// A Commit removed this client, or it left: the group is dead.
    ended: bool,
    /// Decrypted messages, oldest first, with whether the harness has them.
    entries: Vec<Entry>,
}

/// A Commit posted with its outcome unknown: the epoch it named and the digest
/// of its wire body, which finds it in the history.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Unanswered {
    epoch: u64,
    digest: [u8; 32],
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    message: Received,
    delivered: bool,
}

/// MLS generates new ciphertext on each encryption. Keep the exact wire
/// body for explicit retries, including after a lost response and restart.
#[derive(Debug, Serialize, Deserialize)]
struct EncryptedSend {
    key: [u8; 32],
    digest: [u8; 32],
    created_ms: u64,
    body: String,
}

/// The persisted state: OpenMLS's key-value storage and the room logs.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    retries: Vec<EncryptedSend>,
    storage: Vec<(String, String)>,
    rooms: BTreeMap<String, RoomLog>,
}

/// One agent's keys, MLS groups and view of the daemon.
pub struct Client {
    retries: Vec<EncryptedSend>,
    identity: Identity,
    daemon: Daemon,
    provider: OpenMlsRustCrypto,
    signer: SignatureKeyPair,
    credential: CredentialWithKey,
    rooms: BTreeMap<String, RoomLog>,
    last_counter: u64,
    /// The epoch each room's daemon last reported.
    daemon_epochs: BTreeMap<String, u64>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Client({:?})", self.identity)
    }
}

fn mls<E: std::fmt::Display>(what: &'static str) -> impl FnOnce(E) -> ClientError {
    move |e| ClientError::Mls(format!("{what}: {e}"))
}

type StorageValues = HashMap<Vec<u8>, Vec<u8>>;

/// The id of the message a receipt is for; 0 when it names none.
fn message_id(receipt: &Value) -> u64 {
    receipt["id"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

fn body_digest(body: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(body.as_bytes()).into()
}

fn folded(room: &str) -> String {
    room.to_ascii_lowercase()
}

fn micros_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
}

/// One key per logical call, shared by counter retries and REST fallback.
pub(super) fn send_key(args: &Value) -> Result<String, ClientError> {
    crate::tools::idempotency_key(args)
        .map(|k| k.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned))
        .map_err(|e| ClientError::Daemon {
            status: 400,
            code: e.code().into(),
            body: e.to_json(),
        })
}

impl Client {
    /// Open `identity`'s client against `daemon`, restoring its MLS state from
    /// `state.json` if there is one.
    ///
    /// # Errors
    ///
    /// [`ClientError::Storage`] when the state file cannot be read or parsed.
    pub fn open(identity: Identity, daemon: Daemon) -> Result<Self, ClientError> {
        let provider = OpenMlsRustCrypto::default();
        let path = identity.dir().join("state.json");
        let saved: Saved = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| ClientError::Storage(format!("{}: {e}", path.display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(ClientError::Storage(format!("{}: {e}", path.display()))),
        };
        {
            let mut values = provider
                .storage()
                .values
                .write()
                .map_err(|_| ClientError::Storage("storage lock poisoned".into()))?;
            for (k, v) in saved.storage {
                let (Ok(k), Ok(v)) = (hex_decode_vec(&k), hex_decode_vec(&v)) else {
                    return Err(ClientError::Storage(format!("{}: bad hex", path.display())));
                };
                values.insert(k, v);
            }
        }
        let public = identity.public();
        let signer = SignatureKeyPair::from_raw(
            SignatureScheme::ED25519,
            identity.seed().to_vec(),
            public.as_bytes().to_vec(),
        );
        let credential = CredentialWithKey {
            credential: BasicCredential::new(identity.agent().as_bytes().to_vec()).into(),
            signature_key: public.as_bytes().to_vec().into(),
        };
        let dir = identity.dir();
        daemon.attach_pins(super::HomePins::new(dir.parent().unwrap_or(dir)));
        Ok(Self {
            identity,
            daemon,
            provider,
            signer,
            credential,
            retries: saved.retries,
            rooms: saved.rooms,
            last_counter: micros_now(),
            daemon_epochs: BTreeMap::new(),
        })
    }

    /// How this client signs for its daemon: v2, bound to the daemon's home
    /// id, when it advertises one and proves it holds that home's key; v1
    /// otherwise. See [`Daemon::binding`] for the proof, the pin in
    /// `known_homes` (see [`HomePins`](super::HomePins)) and the errors.
    ///
    /// # Errors
    ///
    /// As [`Daemon::binding`].
    pub async fn binding(&self) -> Result<Binding, ClientError> {
        self.daemon.binding().await
    }

    /// The agent name.
    pub fn agent(&self) -> &str {
        self.identity.agent()
    }

    /// The agent's public key.
    pub fn public_key(&self) -> PublicKey {
        self.identity.public()
    }

    /// Whether this client is an admin of `room`, as the daemon says (and so
    /// may remove members, and answers re-add requests from members that fell
    /// behind).
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`].
    pub async fn is_admin(&self, room: &str) -> Result<bool, ClientError> {
        let info = self.room_info(room).await?;
        let admin = admins(&info).any(|a| a.eq_ignore_ascii_case(self.agent()));
        Ok(admin)
    }

    /// True at most once per `every` for `room`: whether a re-add request
    /// should be sent now. Records the request time.
    pub fn readd_due(&mut self, room: &str, every: std::time::Duration) -> bool {
        let now = micros_now() / 1000;
        let Some(log) = self.rooms.get_mut(&folded(room)) else {
            return false;
        };
        if now.saturating_sub(log.readd_requested_ms) < every.as_millis() as u64 {
            return false;
        }
        log.readd_requested_ms = now;
        self.persist().is_ok()
    }

    /// An admin of the room other than this client, as the daemon lists them:
    /// the one to ask for a re-add. `None` when this client is the only one.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`].
    pub async fn admin_name(&self, room: &str) -> Result<Option<String>, ClientError> {
        let info = self.room_info(room).await?;
        let other = admins(&info)
            .find(|a| !a.eq_ignore_ascii_case(self.agent()))
            .map(str::to_string);
        Ok(other)
    }

    /// Whether `room` is one of this client's secure rooms.
    pub fn is_secure(&self, room: &str) -> bool {
        self.rooms.contains_key(&folded(room))
    }

    /// The names of the secure rooms this client has state for.
    pub fn secure_rooms(&self) -> Vec<String> {
        self.rooms.keys().cloned().collect()
    }

    /// The secure rooms whose group is still live (not left or removed from):
    /// the groups that know this client's key.
    pub fn live_secure_rooms(&self) -> Vec<String> {
        let mut rooms: Vec<String> = self
            .rooms
            .iter()
            .filter(|(_, log)| !log.ended)
            .map(|(room, _)| room.clone())
            .collect();
        rooms.sort();
        rooms
    }

    fn persist(&self) -> Result<(), ClientError> {
        let values = self
            .provider
            .storage()
            .values
            .read()
            .map_err(|_| ClientError::Storage("storage lock poisoned".into()))?;
        let saved = serde_json::json!({
            "storage": values.iter().map(|(k, v)| (hex_encode(k), hex_encode(v))).collect::<Vec<_>>(),
            "rooms": self.rooms,
            "retries":self.retries,
        });
        write_private(
            &self.identity.dir().join("state.json"),
            saved.to_string().as_bytes(),
        )
    }

    /// A counter above every one this client has used: microseconds since the
    /// epoch, forced strictly increasing, so it needs no state of its own.
    fn next_counter(&mut self) -> u64 {
        self.last_counter = micros_now().max(self.last_counter + 1);
        self.last_counter
    }

    // ---- daemon plumbing ----

    /// Register the name on the roster. `reclaim` takes it back if held.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`], e.g. `name_taken`.
    pub async fn register(&self, reclaim: bool) -> Result<Value, ClientError> {
        let body = json!({ "agent": self.agent(), "reclaim": reclaim });
        self.daemon.call("POST", "/agents", Some(&body)).await
    }

    /// Take this identity's name back with `reclaim` and a proof signed by its
    /// key, through `POST /agents`: how an agent whose registration is still
    /// on the roster, or held, gets it back after a restart. `args` are the
    /// register tool's arguments (`provider`, `description`); `agent`,
    /// `reclaim`, `counter` and `signature` are set here.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`]: `name_taken` when the name is registered with
    /// no key bound, `invalid_signature` when it is bound (or, while held,
    /// was bound) to another key.
    pub async fn reclaim(&mut self, args: &Value) -> Result<Value, ClientError> {
        let agent = self.agent().to_string();
        let fields: Vec<(String, Value)> = args
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.call_proven(reclaim_payload_for, |counter, signature| {
            let body: serde_json::Map<String, Value> = fields
                .iter()
                .cloned()
                .chain([
                    ("agent".to_string(), json!(agent)),
                    ("reclaim".to_string(), json!(true)),
                    ("counter".to_string(), json!(counter)),
                    ("signature".to_string(), json!(signature.to_hex())),
                ])
                .collect();
            ("POST", "/agents".to_string(), Some(body.into()))
        })
        .await
    }

    /// Only the operator or a Chief of Staff grants `lead`. Sign a change
    /// to keep a role or step down to `lead` or `member` through
    /// `PUT /agents/{agent}/role`, with a proof signed by its key over the
    /// role asked for ([`set_role_payload_for`]): the daemon refuses a
    /// signature made for another role. Returns the daemon's reply,
    /// `{ "agent", "role" }`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`]: `chief_required`, `invalid_role`, `unregistered`, or
    /// `invalid_signature` when the name is bound to another key.
    pub async fn set_role(&mut self, role: AgentRole) -> Result<Value, ClientError> {
        self.set_role_for(role, None).await
    }

    /// Sign a role change with this identity, optionally for another agent.
    ///
    /// # Errors
    ///
    /// Returns the daemon's refusal if the caller lacks authority or the target is protected.
    pub async fn set_role_for(
        &mut self,
        role: AgentRole,
        target: Option<&str>,
    ) -> Result<Value, ClientError> {
        let agent = query_escape(self.agent());
        let word = role.to_string();
        let payload = |binding: Binding, name: &str, counter: u64| match target {
            None => set_role_payload_for(binding, name, counter, &word),
            Some(t) => set_target_role_payload_for(binding, name, counter, &word, t),
        };
        self.call_proven(payload, |counter, signature| {
            let mut body = json!({
                "role": word,
                "counter": counter,
                "signature": signature.to_hex(),
            });
            if let Some(t) = target {
                body["target"] = json!(t);
            }
            ("PUT", format!("/agents/{agent}/role"), Some(body))
        })
        .await
    }

    /// Take this identity's name off the roster with a proof signed by its
    /// key, through `DELETE /agents/{agent}`: a name bound to a key leaves
    /// only so. The daemon ignores the proof for a keyless name.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`]: `unregistered`, or `invalid_signature` when
    /// the name is bound to another key.
    pub async fn deregister(&mut self) -> Result<Value, ClientError> {
        let agent = query_escape(self.agent());
        self.call_proven(deregister_payload_for, |counter, signature| {
            let path = format!(
                "/agents/{agent}?counter={counter}&signature={}",
                signature.to_hex()
            );
            ("DELETE", path, None)
        })
        .await
    }

    /// Sign `payload` for this identity's name at a fresh counter and send
    /// the request `request` builds from the counter and signature. Retries
    /// once with a higher counter if the daemon says the counter fell behind.
    async fn call_proven(
        &mut self,
        payload: impl Fn(Binding, &str, u64) -> Vec<u8>,
        request: impl Fn(u64, &Signature) -> (&'static str, String, Option<Value>),
    ) -> Result<Value, ClientError> {
        let binding = self.binding().await?;
        for attempt in 0..2 {
            let counter = self.next_counter();
            let signature = self
                .identity
                .keypair()
                .sign(&payload(binding, self.agent(), counter));
            let (method, path, body) = request(counter, &signature);
            match self.daemon.call(method, &path, body.as_ref()).await {
                Err(ClientError::Daemon { code, body, .. })
                    if code == "stale_counter" && attempt == 0 =>
                {
                    let last = body.get("last").and_then(Value::as_u64).unwrap_or(0);
                    self.last_counter = self.last_counter.max(last);
                }
                other => return other,
            }
        }
        Err(ClientError::Usage("counter retry exhausted".into()))
    }

    /// Bind this identity's key to the name and make sure
    /// [`KEY_PACKAGE_STOCK`] KeyPackages are on offer. Idempotent.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`key_conflict` when the name is bound to
    /// another key), or an MLS failure building KeyPackages.
    pub async fn enroll(&mut self) -> Result<(), ClientError> {
        self.bind_key().await?;
        self.publish_key_packages(KEY_PACKAGE_STOCK).await
    }

    /// Bind this identity's key to the name (the first step of
    /// [`enroll`](Self::enroll)). Idempotent. Kept separate so a caller can
    /// tell a failed binding from a later enrollment step that failed once
    /// the name was already bound.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] when the daemon answered with a refusal
    /// (`key_conflict`: bound to another key), [`ClientError::Transport`]
    /// when the outcome is unknown.
    pub async fn bind_key(&mut self) -> Result<(), ClientError> {
        let key = self.identity.public();
        let binding = self.binding().await?;
        let sig =
            self.identity
                .keypair()
                .sign(&register_key_payload_for(binding, self.agent(), &key));
        let body = json!({ "public_key": key.to_hex(), "signature": sig.to_hex() });
        let path = format!("/agents/{}/key", self.agent());
        self.daemon.call("PUT", &path, Some(&body)).await?;
        Ok(())
    }

    /// Publish the standing stock of KeyPackages (the second step of
    /// [`enroll`](Self::enroll)); needs the key to be bound already.
    ///
    /// # Errors
    ///
    /// As [`publish_key_packages`](Self::publish_key_packages).
    pub async fn publish_stock(&mut self) -> Result<(), ClientError> {
        self.publish_key_packages(KEY_PACKAGE_STOCK).await
    }

    /// Generate and publish `n` fresh KeyPackages.
    ///
    /// # Errors
    ///
    /// An MLS failure, or [`ClientError::Daemon`].
    pub async fn publish_key_packages(&mut self, n: usize) -> Result<(), ClientError> {
        let packages = (0..n)
            .map(|_| {
                let bundle = KeyPackage::builder()
                    .build(SUITE, &self.provider, &self.signer, self.credential.clone())
                    .map_err(mls("key package"))?;
                bundle
                    .key_package()
                    .tls_serialize_detached()
                    .map_err(mls("serialize key package"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let last_resort = KeyPackage::builder()
            .mark_as_last_resort()
            .leaf_node_capabilities(Capabilities::new(
                None,
                None,
                Some(&[ExtensionType::LastResort]),
                None,
                None,
            ))
            .build(SUITE, &self.provider, &self.signer, self.credential.clone())
            .map_err(mls("last-resort key package"))?
            .key_package()
            .tls_serialize_detached()
            .map_err(mls("serialize key package"))?;
        let counter = self.next_counter();
        let binding = self.binding().await?;
        let sig = self.identity.keypair().sign(&key_packages_payload_for(
            binding,
            self.agent(),
            counter,
            &packages,
            Some(&last_resort),
        ));
        let body = json!({
            "counter": counter,
            "key_packages": packages.iter().map(|p| hex_encode(p)).collect::<Vec<_>>(),
            "last_resort": hex_encode(&last_resort),
            "signature": sig.to_hex(),
        });
        let path = format!("/agents/{}/keypackages", self.agent());
        self.daemon.call("PUT", &path, Some(&body)).await?;
        self.persist()
    }

    /// Sign and submit one operation, retrying once with a higher counter if
    /// the daemon says this client's counter fell behind.
    async fn post_op(&mut self, room: &str, op: SignedOp) -> Result<Value, ClientError> {
        self.post_keyed(room, op, None).await
    }

    async fn post_keyed(
        &mut self,
        room: &str,
        op: SignedOp,
        key: Option<&str>,
    ) -> Result<Value, ClientError> {
        for attempt in 0..2 {
            let binding = self.binding().await?;
            let counter = self.next_counter();
            let payload = op.payload_for(binding, room, self.agent(), counter);
            let sig = self.identity.keypair().sign(&payload);
            let mut body = json!({
                "op": op.kind().as_str(), "agent": self.agent(), "room": room,
                "counter": counter, "signature": sig.to_hex(),
            });
            if let Some(key) = key {
                body["idempotency_key"] = json!(key);
            }
            match &op {
                SignedOp::Create {
                    description,
                    public,
                } => {
                    body["description"] = json!(description);
                    body["public"] = json!(public);
                }
                SignedOp::CreateSecure { description } => {
                    body["description"] = json!(description);
                    body["public"] = json!(false);
                    body["secure"] = json!(true);
                }
                SignedOp::Invite {
                    invitee,
                    invitee_key,
                } => {
                    body["invitee"] = json!(invitee);
                    body["invitee_key"] = json!(invitee_key.to_hex());
                }
                SignedOp::Remove { target }
                | SignedOp::Promote { target }
                | SignedOp::Demote { target }
                | SignedOp::Unban { target } => body["target"] = json!(target),
                SignedOp::Ban { target, target_key } => {
                    body["target"] = json!(target);
                    body["target_key"] = json!(target_key.map(|k| k.to_hex()));
                }
                SignedOp::Send { body: text } => body["body"] = json!(text),
                SignedOp::Welcome { target, welcome } => {
                    body["target"] = json!(target);
                    body["welcome"] = json!(hex_encode(welcome));
                }
                SignedOp::Redeem { token } => body["token"] = json!(token.to_token()),
                SignedOp::RevokeInvite { id } => body["id"] = json!(hex_encode(id)),
                SignedOp::Join
                | SignedOp::Leave
                | SignedOp::Adopt
                | SignedOp::Pause
                | SignedOp::Resume
                | SignedOp::DeleteRoom => {}
            }
            match self.daemon.call("POST", "/signed/ops", Some(&body)).await {
                Err(ClientError::Daemon { code, body, .. })
                    if code == "stale_counter" && attempt == 0 =>
                {
                    let last = body.get("last").and_then(Value::as_u64).unwrap_or(0);
                    self.last_counter = self.last_counter.max(last);
                }
                other => {
                    if other.as_ref().is_ok_and(|v| v["repeat"] != true) {
                        if let Some(log) = self.rooms.get_mut(&folded(room)) {
                            log.counter_floor = log.counter_floor.max(counter);
                        }
                    }
                    return other;
                }
            }
        }
        Err(ClientError::Usage("counter retry exhausted".into()))
    }

    /// The members of `room` and whether `name` is its only admin.
    pub(super) async fn members_and_lone_admin(
        &self,
        room: &str,
        name: &str,
    ) -> Result<(Vec<String>, bool), ClientError> {
        let info = self.room_info(room).await?;
        let members = info["members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["agent"].as_str().map(str::to_string))
            .collect();
        let lone = info["admins"].as_array().is_some_and(|a| {
            a.len() == 1 && a[0].as_str().is_some_and(|a| a.eq_ignore_ascii_case(name))
        });
        Ok((members, lone))
    }

    async fn room_info(&self, room: &str) -> Result<Value, ClientError> {
        let path = format!(
            "/signed/rooms/{}?agent={}",
            query_escape(room),
            query_escape(self.agent())
        );
        self.daemon.call("GET", &path, None).await
    }

    // ---- groups ----

    fn group(&self, room: &str) -> Result<MlsGroup, ClientError> {
        let id = GroupId::from_slice(folded(room).as_bytes());
        MlsGroup::load(self.provider.storage(), &id)
            .map_err(mls("load group"))?
            .ok_or_else(|| ClientError::Usage(format!("no secure room {room} on this client")))
    }

    fn live_group(&self, room: &str) -> Result<MlsGroup, ClientError> {
        if self.rooms.get(&folded(room)).is_some_and(|l| l.rolled_back) {
            return Err(self.rolled_back_error(room, "flagged earlier"));
        }
        let group = self.group(room)?;
        if group.is_active() {
            Ok(group)
        } else {
            Err(ClientError::Usage(format!(
                "this client is no longer in secure room {room}"
            )))
        }
    }

    /// Create the secure room `room` (signed, private, end-to-end encrypted)
    /// with this client as its first member and admin.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`room_exists`, `key_required`), or an MLS failure.
    pub async fn create_room(&mut self, room: &str, description: &str) -> Result<(), ClientError> {
        // Signed as an encrypted room's founding: the daemon's operator never
        // takes a seat in it, whatever any member sends afterwards.
        let op = SignedOp::CreateSecure {
            description: description.to_string(),
        };
        self.post_op(room, op).await?;
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(SUITE)
            .use_ratchet_tree_extension(true)
            .max_past_epochs(PAST_EPOCHS)
            .build();
        MlsGroup::new_with_group_id(
            &self.provider,
            &self.signer,
            &config,
            GroupId::from_slice(folded(room).as_bytes()),
            self.credential.clone(),
        )
        .map_err(mls("create group"))?;
        self.rooms.insert(
            folded(room),
            RoomLog {
                owner: true,
                next_wire: Some(0),
                joined_at: Some(0),
                ..RoomLog::default()
            },
        );
        self.persist()
    }

    /// Add `target` to the room: invite it, fetch one of its KeyPackages,
    /// check it is really `target`'s key, commit, and leave it a Welcome. The
    /// target then calls [`join_room`](Self::join_room).
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`no_key_package`, `key_required`, `stale_epoch`
    /// after several races), [`ClientError::Mls`], or
    /// [`ClientError::Usage`] when the KeyPackage's identity or key is not the
    /// target's registered one.
    pub async fn add_member(&mut self, room: &str, target: &str) -> Result<(), ClientError> {
        self.live_group(room)?;
        let target_key = self.registered_key(target).await?;
        let invite = SignedOp::Invite {
            invitee: target.to_string(),
            invitee_key: target_key,
        };
        self.post_op(room, invite).await?;
        // A leaf held by a target that has not joined is from an add whose
        // Welcome it never got: take it out first. A member keeps its leaf.
        if !self.lists_member(room, target).await? {
            self.commit_removal(room, target).await?;
        }
        self.commit_add(room, target, &target_key, None).await
    }

    /// Whether the daemon lists `target` as having joined `room`.
    async fn lists_member(&self, room: &str, target: &str) -> Result<bool, ClientError> {
        let info = self.room_info(room).await?;
        Ok(info["members"].as_array().into_iter().flatten().any(|m| {
            m["agent"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(target))
        }))
    }

    /// Take a KeyPackage for `target`, Commit its addition and leave it the
    /// Welcome. The daemon must already list `target` as invited or as a member.
    async fn commit_add(
        &mut self,
        room: &str,
        target: &str,
        target_key: &PublicKey,
        answering: Option<u64>,
    ) -> Result<(), ClientError> {
        let package = self.take_key_package(target, target_key).await?;
        let mut welcome = None;
        for _ in 0..COMMIT_RETRIES {
            self.sync(room).await?;
            if self.added_since(room, target, answering) {
                return Ok(());
            }
            let mut group = self.live_group(room)?;
            let (commit, w, _) = group
                .add_members(&self.provider, &self.signer, std::slice::from_ref(&package))
                .map_err(mls("add member"))?;
            if let Some(id) = self.send_commit(room, &mut group, commit).await? {
                if let Some(log) = self.rooms.get_mut(&folded(room)) {
                    log.added.insert(folded(target), id);
                }
                welcome = Some(w.to_bytes().map_err(mls("serialize welcome"))?);
                break;
            }
        }
        let welcome = welcome.ok_or_else(|| ClientError::Daemon {
            status: 409,
            code: "stale_epoch".into(),
            body: json!({ "error": "stale_epoch" }),
        })?;
        let op = SignedOp::Welcome {
            target: target.to_string(),
            welcome,
        };
        self.post_op(room, op).await?;
        self.persist()
    }

    /// Add a member that is already in the room back into its MLS group: the
    /// recovery for a client that fell behind (see [`ClientError::Behind`]).
    /// Commits the removal of the member's old leaf if it has one, then adds it
    /// again from a fresh KeyPackage and leaves it a Welcome, which it picks up
    /// with [`join_room`](Self::join_room). Any member may do it; the proxy has
    /// an admin do it on request.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when `target` is not a member of the daemon's room;
    /// otherwise the errors of [`add_member`](Self::add_member).
    pub async fn readd_member(&mut self, room: &str, target: &str) -> Result<(), ClientError> {
        self.live_group(room)?;
        if !self.lists_member(room, target).await? {
            return Err(ClientError::Usage(format!(
                "{target} is not a member of {room}"
            )));
        }
        let target_key = self.registered_key(target).await?;
        self.commit_removal(room, target).await?;
        self.commit_add(room, target, &target_key, None).await
    }

    /// [`readd_member`](Self::readd_member) for a member that asked in the
    /// message `asked`, unless it has been added since. Several members may
    /// be asked at once, so each looks again before every Commit.
    ///
    /// # Errors
    ///
    /// As [`readd_member`](Self::readd_member).
    pub async fn answer_readd(
        &mut self,
        room: &str,
        target: &str,
        asked: u64,
    ) -> Result<(), ClientError> {
        self.sync(room).await?;
        if self.added_since(room, target, Some(asked)) || !self.lists_member(room, target).await? {
            return Ok(());
        }
        let target_key = self.registered_key(target).await?;
        self.remove_leaf(room, target, Some(asked)).await?;
        self.commit_add(room, target, &target_key, Some(asked))
            .await
    }

    /// Whether a Commit read or made here added `target` after the message
    /// `asked`; never when nothing was asked.
    fn added_since(&self, room: &str, target: &str, asked: Option<u64>) -> bool {
        asked.is_some_and(|asked| {
            self.rooms
                .get(&folded(room))
                .and_then(|l| l.added.get(&folded(target)))
                .is_some_and(|added| *added > asked)
        })
    }

    /// Refresh this client's own key in the group with an MLS self-update, an
    /// empty Commit: after it, a key stolen before cannot decrypt anything sent
    /// later (post-compromise security).
    ///
    /// # Errors
    ///
    /// The MLS and daemon errors of [`add_member`](Self::add_member).
    pub async fn self_update(&mut self, room: &str) -> Result<(), ClientError> {
        for _ in 0..COMMIT_RETRIES {
            self.sync(room).await?;
            let mut group = self.live_group(room)?;
            let bundle = group
                .self_update(&self.provider, &self.signer, LeafNodeParameters::default())
                .map_err(mls("self update"))?;
            let (commit, _, _) = bundle.into_contents();
            if self.send_commit(room, &mut group, commit).await?.is_some() {
                if let Some(log) = self.rooms.get_mut(&folded(room)) {
                    log.sent_since_update = 0;
                    log.update_due = false;
                    log.last_update_ms = micros_now() / 1000;
                }
                return self.persist();
            }
        }
        Err(ClientError::Daemon {
            status: 409,
            code: "stale_epoch".into(),
            body: json!({ "error": "stale_epoch" }),
        })
    }

    /// Run [`self_update`](Self::self_update) if `policy` says the room is due.
    /// Returns whether it did.
    ///
    /// # Errors
    ///
    /// As [`self_update`](Self::self_update); nothing when not due.
    pub async fn maybe_self_update(
        &mut self,
        room: &str,
        policy: &UpdatePolicy,
    ) -> Result<bool, ClientError> {
        let now_ms = micros_now() / 1000;
        let Some(log) = self.rooms.get_mut(&folded(room)) else {
            return Ok(false);
        };
        if log.ended || log.behind || !policy.enabled() {
            return Ok(false);
        }
        if log.last_update_ms == 0 {
            log.last_update_ms = now_ms;
        }
        let by_count = policy.messages > 0 && log.sent_since_update >= policy.messages;
        let by_time = !policy.interval.is_zero()
            && now_ms.saturating_sub(log.last_update_ms) >= policy.interval.as_millis() as u64;
        if !(log.update_due || by_count || by_time) {
            return Ok(false);
        }
        self.self_update(room).await?;
        Ok(true)
    }

    /// Send `commit` for `group` as a signed Commit message. On success the
    /// pending Commit is merged and `true` returned; if another member's Commit
    /// won the epoch (`stale_epoch`) the pending Commit is discarded and `false`
    /// returned, for the caller to re-sync and try again.
    async fn send_commit(
        &mut self,
        room: &str,
        group: &mut MlsGroup,
        commit: MlsMessageOut,
    ) -> Result<Option<u64>, ClientError> {
        // The daemon's count, which runs ahead of the group's after a Commit
        // nobody could use. Before any was read, its last answer stands in.
        let name = folded(room);
        let wire = self
            .rooms
            .get(&name)
            .and_then(|l| l.next_wire)
            .or_else(|| self.daemon_epochs.get(&name).copied())
            .unwrap_or_else(|| group.epoch().as_u64());
        let bytes = commit.to_bytes().map_err(mls("serialize commit"))?;
        let body = format!("mls/1 commit {wire} {}", hex_encode(&bytes));
        // Saved before it is sent, so a lost reply can be settled even after
        // a restart.
        let digest = body_digest(&body);
        self.set_unanswered(
            room,
            Some(Unanswered {
                epoch: wire,
                digest,
            }),
        )?;
        match self.post_op(room, SignedOp::Send { body }).await {
            Ok(receipt) => {
                group
                    .merge_pending_commit(&self.provider)
                    .map_err(mls("merge own commit"))?;
                self.moved_on(room, wire);
                self.set_unanswered(room, None)?;
                Ok(Some(message_id(&receipt)))
            }
            // No answer, or the server failed with the request in hand: the
            // daemon may have taken the Commit.
            Err(e @ ClientError::Transport(_)) => Err(e),
            Err(e @ ClientError::Daemon { status, .. }) if status >= 500 => Err(e),
            Err(e) => {
                self.drop_unanswered(room, group)?;
                match e {
                    ClientError::Daemon { code, .. } if code == "stale_epoch" => Ok(None),
                    e => Err(e),
                }
            }
        }
    }

    /// The group moved to a new epoch with the Commit that named `wire`.
    fn moved_on(&mut self, room: &str, wire: u64) {
        if let Some(log) = self.rooms.get_mut(&folded(room)) {
            log.next_wire = Some(wire + 1);
            log.ahead.clear();
        }
    }

    fn set_unanswered(
        &mut self,
        room: &str,
        unanswered: Option<Unanswered>,
    ) -> Result<(), ClientError> {
        if let Some(log) = self.rooms.get_mut(&folded(room)) {
            log.unanswered = unanswered;
        }
        self.persist()
    }

    fn unanswered(&self, room: &str) -> Option<Unanswered> {
        self.rooms.get(&folded(room))?.unanswered
    }

    /// What the history read so far leaves open. Commits the daemon had
    /// counted before it was fetched and that it no longer holds leave this
    /// client behind. An unanswered Commit is dropped if the daemon is still at
    /// the epoch it named: it never arrived.
    async fn settle(&mut self, room: &str) -> Result<(), ClientError> {
        let name = folded(room);
        let seen = self.daemon_epochs.get(&name).copied().unwrap_or(0);
        // With no Commit read, the count stands at the join.
        let read_short = self
            .rooms
            .get(&name)
            .and_then(|l| l.next_wire.or(l.joined_at))
            .is_some_and(|next| next < seen);
        let unanswered = self.unanswered(room);
        if read_short || unanswered.is_some_and(|u| u.epoch < seen) {
            if let Some(log) = self.rooms.get_mut(&name) {
                log.behind = true;
            }
            self.persist()?;
            return Err(ClientError::Behind {
                room: room.to_string(),
            });
        }
        let Some(unanswered) = unanswered else {
            return Ok(());
        };
        let info = self.room_info(room).await?;
        if info["epoch"].as_u64().unwrap_or(0) <= unanswered.epoch {
            self.drop_unanswered(room, &mut self.live_group(room)?)?;
        }
        Ok(())
    }

    fn drop_unanswered(&mut self, room: &str, group: &mut MlsGroup) -> Result<(), ClientError> {
        group
            .clear_pending_commit(self.provider.storage())
            .map_err(mls("discard commit"))?;
        self.set_unanswered(room, None)
    }

    async fn registered_key(&self, agent: &str) -> Result<PublicKey, ClientError> {
        let v = self
            .daemon
            .call("GET", &format!("/agents/{}/key", query_escape(agent)), None)
            .await?;
        v.get("publicKey")
            .and_then(Value::as_str)
            .and_then(|k| k.parse().ok())
            .ok_or_else(|| ClientError::Usage(format!("{agent} has no key bound")))
    }

    /// Take one of `agent`'s KeyPackages and check that its credential names
    /// `agent` and its signature key is `expected`, the key the daemon has
    /// bound to that name.
    async fn take_key_package(
        &self,
        agent: &str,
        expected: &PublicKey,
    ) -> Result<KeyPackage, ClientError> {
        let path = format!("/agents/{}/keypackages/take", query_escape(agent));
        let body = json!({ "requester": self.agent() });
        let v = self.daemon.call("POST", &path, Some(&body)).await?;
        let bytes = v
            .get("keyPackage")
            .and_then(Value::as_str)
            .and_then(|h| hex_decode_vec(h).ok())
            .ok_or_else(|| ClientError::Usage("daemon sent no key package".into()))?;
        let package = KeyPackageIn::tls_deserialize_exact(bytes)
            .map_err(mls("parse key package"))?
            .validate(self.provider.crypto(), ProtocolVersion::Mls10)
            .map_err(mls("validate key package"))?;
        let leaf = package.leaf_node();
        let named = leaf.credential().serialized_content();
        if !named.eq_ignore_ascii_case(agent.as_bytes())
            || leaf.signature_key().as_slice() != expected.as_bytes()
        {
            return Err(ClientError::Usage(format!(
                "key package is not {agent}'s registered identity"
            )));
        }
        Ok(package)
    }

    /// Join a room this client was invited to: fetch its Welcome, join the MLS
    /// group, and tell the daemon with a signed `join`. A rejected Welcome
    /// preserves the previous group and the local key package.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`room_not_found` when not invited),
    /// [`ClientError::Usage`] when no Welcome is waiting or the room is active,
    /// [`ClientError::RolledBack`] for an older epoch, [`ClientError::Mls`] for
    /// an invalid or misaddressed Welcome, or a storage or transport error.
    pub async fn join_room(&mut self, room: &str) -> Result<(), ClientError> {
        let path = format!(
            "/signed/rooms/{}/welcome?agent={}",
            query_escape(room),
            query_escape(self.agent())
        );
        let v = self.daemon.call("GET", &path, None).await?;
        let bytes = v
            .get("welcome")
            .and_then(Value::as_str)
            .and_then(|h| hex_decode_vec(h).ok())
            .ok_or_else(|| ClientError::Usage(format!("no welcome waiting in {room} yet")))?;
        let welcome = match MlsMessageIn::tls_deserialize_exact(bytes)
            .map_err(mls("parse welcome"))?
            .extract()
        {
            MlsMessageBodyIn::Welcome(welcome) => welcome,
            _ => return Err(ClientError::Mls("not a welcome".into())),
        };
        let name = folded(room);
        let previous = self.rooms.get(&name);
        if previous.is_some_and(|log| !log.behind && !log.ended) {
            return Err(ClientError::Usage(format!(
                "already in secure room {room}; nothing to rejoin"
            )));
        }

        // Even staging consumes a one-time key package. Work in a private
        // copy until validation and installation have both succeeded.
        let candidate = OpenMlsRustCrypto::default();
        let storage_error = || ClientError::Storage("storage lock poisoned".into());
        *candidate
            .storage()
            .values
            .write()
            .map_err(|_| storage_error())? = self
            .provider
            .storage()
            .values
            .read()
            .map_err(|_| storage_error())?
            .clone();
        let config = MlsGroupJoinConfig::builder()
            .use_ratchet_tree_extension(true)
            .max_past_epochs(PAST_EPOCHS)
            .build();
        let builder = StagedWelcome::build_from_welcome(&candidate, &config, welcome)
            .map_err(mls("process welcome"))?;
        let builder = if previous.is_some() {
            builder.replace_old_group()
        } else {
            builder
        };
        let staged = builder.build().map_err(mls("stage welcome"))?;
        let context = staged.group_context();
        if context.group_id().as_slice() != name.as_bytes() {
            return Err(ClientError::Mls("welcome is for another room".into()));
        }
        let joined_epoch = context.epoch().as_u64();
        if let Some(log) = self.rooms.get_mut(&name) {
            if joined_epoch < log.max_epoch {
                log.rolled_back = true;
                let detail = format!(
                    "welcome is for epoch {joined_epoch}, this client held {}",
                    log.max_epoch
                );
                self.persist()?;
                return Err(self.rolled_back_error(room, &detail));
            }
            if let Some(mut old) = MlsGroup::load(candidate.storage(), context.group_id())
                .map_err(mls("load old group"))?
            {
                old.delete(candidate.storage())
                    .map_err(mls("drop old group"))?;
            }
        }
        staged.into_group(&candidate).map_err(mls("join group"))?;
        self.provider = candidate;
        let log = self.rooms.entry(name).or_default();
        log.max_epoch = joined_epoch;
        log.ended = false;
        log.behind = false;
        log.next_wire = None;
        log.joined_at = None;
        log.unanswered = None;
        log.ahead.clear();
        log.update_due = true;
        self.persist()?;
        self.post_op(room, SignedOp::Join).await?;
        // Read now, so that a Commit posted from here on is reported if it is
        // skipped; failing that, the first sync reads it.
        let epoch = self.room_info(room).await.ok();
        if let Some(log) = self.rooms.get_mut(&folded(room)) {
            log.joined_at = epoch.and_then(|i| i["epoch"].as_u64());
        }
        self.persist()
    }

    /// Remove `target` from the room (admins only): take it out of the
    /// daemon's membership, then Commit its removal from the MLS group, so it
    /// cannot read what follows.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when this client is not an admin;
    /// [`ClientError::LeafKept`] when `target` is out and the Commit failed;
    /// the daemon and MLS errors of [`add_member`](Self::add_member).
    pub async fn remove_member(&mut self, room: &str, target: &str) -> Result<(), ClientError> {
        if !self.is_admin(room).await? {
            return Err(ClientError::Usage(
                "only the room's admins remove members".into(),
            ));
        }
        // The daemon first: an admin whose group is stuck can still put a
        // member out, and `prune` takes the leaf out later.
        let op = SignedOp::Remove {
            target: target.to_string(),
        };
        match self.post_op(room, op).await {
            Ok(_) => self.take_leaf_out(room, target).await,
            // Already gone from the daemon, as after leaving: the leaf goes.
            Err(e) if e.daemon_code() == Some("not_a_member") => {
                self.commit_removal(room, target).await?;
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    /// Commit `target`'s removal from the MLS group only, leaving the daemon's
    /// membership alone ([`remove_member`](Self::remove_member) does both, in
    /// that order). A target not in the group is already done.
    ///
    /// # Errors
    ///
    /// The MLS and daemon errors of [`add_member`](Self::add_member).
    pub async fn commit_removal(&mut self, room: &str, target: &str) -> Result<(), ClientError> {
        self.remove_leaf(room, target, None).await
    }

    async fn remove_leaf(
        &mut self,
        room: &str,
        target: &str,
        answering: Option<u64>,
    ) -> Result<(), ClientError> {
        for _ in 0..COMMIT_RETRIES {
            self.sync(room).await?;
            if self.added_since(room, target, answering) {
                return Ok(());
            }
            let mut group = self.live_group(room)?;
            let Some(index) = group
                .members()
                .find(|m| {
                    m.credential
                        .serialized_content()
                        .eq_ignore_ascii_case(target.as_bytes())
                })
                .map(|m| m.index)
            else {
                return Ok(());
            };
            let (commit, _, _) = group
                .remove_members(&self.provider, &self.signer, &[index])
                .map_err(mls("remove member"))?;
            if self.send_commit(room, &mut group, commit).await?.is_some() {
                return self.persist();
            }
        }
        Err(ClientError::Daemon {
            status: 409,
            code: "stale_epoch".into(),
            body: json!({ "error": "stale_epoch" }),
        })
    }

    /// Admins only: remove from the MLS group every member the daemon no longer
    /// lists (members that left, were removed or banned, or were dropped), so
    /// they lose access to what follows. Invitees that have not joined yet are
    /// kept.
    ///
    /// # Errors
    ///
    /// As [`remove_member`](Self::remove_member).
    pub async fn prune(&mut self, room: &str) -> Result<Vec<String>, ClientError> {
        if !self.is_admin(room).await? {
            return Ok(Vec::new());
        }
        self.sync(room).await?;
        let info = self.room_info(room).await?;
        let listed: Vec<String> = ["members", "invited"]
            .iter()
            .flat_map(|k| info[*k].as_array().into_iter().flatten())
            .filter_map(|m| m.get("agent").or(Some(m)).and_then(Value::as_str))
            .map(str::to_ascii_lowercase)
            .collect();
        let group = self.live_group(room)?;
        let stale: Vec<String> = group
            .members()
            .filter_map(|m| String::from_utf8(m.credential.serialized_content().to_vec()).ok())
            .filter(|n| {
                !n.eq_ignore_ascii_case(self.agent()) && !listed.contains(&n.to_ascii_lowercase())
            })
            .collect();
        for name in &stale {
            self.commit_removal(room, name).await?;
        }
        Ok(stale)
    }

    /// Advance the monotonic counter past a daemon-reported watermark.
    pub(crate) fn bump_counter(&mut self, last: u64) {
        self.last_counter = self.last_counter.max(last);
    }

    /// Sign a direct message payload for delivery over `/ws`.
    pub(crate) async fn sign_direct_frame(
        &mut self,
        to: &str,
        body: &str,
    ) -> Result<(u64, String), ClientError> {
        let binding = self.binding().await?;
        let counter = self.next_counter();
        let sig = self
            .identity
            .keypair()
            .sign(&crate::signed::direct_payload_for(
                binding,
                self.agent(),
                to,
                counter,
                body,
            ));
        Ok((counter, sig.to_hex()))
    }

    /// Sign a plain signed-room send payload for delivery over `/ws`.
    pub(crate) async fn sign_room_send_frame(
        &mut self,
        room: &str,
        text: &str,
    ) -> Result<(u64, String), ClientError> {
        let binding = self.binding().await?;
        let counter = self.next_counter();
        let op = SignedOp::Send {
            body: text.to_string(),
        };
        let sig =
            self.identity
                .keypair()
                .sign(&op.payload_for(binding, room, self.agent(), counter));
        Ok((counter, sig.to_hex()))
    }

    /// Post a direct message already signed at `counter` over REST: the
    /// retry of a `/ws` send whose outcome is unknown. The daemon accepts a
    /// counter once, so a send that did land answers `stale_counter` and is
    /// reported as delivered instead of being delivered twice.
    pub(crate) async fn replay_direct(
        &mut self,
        to: &str,
        body: &str,
        key: &str,
        (counter, signature): (u64, &str),
    ) -> Result<Value, ClientError> {
        let request = json!({
            "from": self.agent(), "to": to, "body": body,
            "idempotency_key":key, "counter": counter, "signature": signature,
        });
        let sent = self.daemon.call("POST", "/messages", Some(&request)).await;
        already_delivered(sent)
    }

    /// Like [`replay_direct`](Self::replay_direct) for a signed room message.
    pub(crate) async fn replay_room_send(
        &mut self,
        room: &str,
        text: &str,
        key: &str,
        (counter, signature): (u64, &str),
    ) -> Result<Value, ClientError> {
        let body = json!({
            "op": "send", "agent": self.agent(), "room": room, "body": text,
            "idempotency_key":key, "counter": counter, "signature": signature,
        });
        let sent = self.daemon.call("POST", "/signed/ops", Some(&body)).await;
        already_delivered(sent)
    }

    /// Send `body` to the agent `to` as a signed direct message.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`unregistered`, `queue_full`, ...).
    pub async fn send_direct(&mut self, to: &str, body: &str) -> Result<Value, ClientError> {
        self.send_direct_keyed(to, body, &uuid::Uuid::new_v4().to_string())
            .await
    }

    pub(super) async fn send_direct_keyed(
        &mut self,
        to: &str,
        body: &str,
        key: &str,
    ) -> Result<Value, ClientError> {
        for attempt in 0..2 {
            let binding = self.binding().await?;
            let counter = self.next_counter();
            let sig = self
                .identity
                .keypair()
                .sign(&crate::signed::direct_payload_for(
                    binding,
                    self.agent(),
                    to,
                    counter,
                    body,
                ));
            let request = json!({
                "from": self.agent(), "to": to, "body": body, "idempotency_key":key,
                "counter": counter, "signature": sig.to_hex(),
            });
            match self.daemon.call("POST", "/messages", Some(&request)).await {
                Err(ClientError::Daemon { code, body, .. })
                    if code == "stale_counter" && attempt == 0 =>
                {
                    let last = body.get("last").and_then(Value::as_u64).unwrap_or(0);
                    self.last_counter = self.last_counter.max(last);
                }
                other => return other,
            }
        }
        Err(ClientError::Transport("counter kept falling behind".into()))
    }

    /// Create the signed room `room` that is not end-to-end encrypted: every
    /// operation and message is signed, bodies are plain text to the daemon.
    /// `public` lists it and lets any agent with a key join.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`room_exists`, `key_required`).
    pub async fn create_signed_room(
        &mut self,
        room: &str,
        description: &str,
        public: bool,
    ) -> Result<Value, ClientError> {
        let op = SignedOp::Create {
            description: description.to_string(),
            public,
        };
        self.post_op(room, op).await
    }

    /// Sign the operator's `adopt` for `room`: take the seat the daemon's
    /// operator has in every signed room that is not end-to-end encrypted. The
    /// daemon accepts it only from the key it knows as its operator (the
    /// dashboard's own agent signs it itself); this is for a client that holds
    /// that key, such as a test or an embedding that runs the operator.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`not_an_admin` when this is not the operator,
    /// `not_a_member` in an encrypted room, `room_full`, `storage_full`).
    pub async fn adopt_signed(&mut self, room: &str) -> Result<Value, ClientError> {
        self.post_op(room, SignedOp::Adopt).await
    }

    /// Invite `invitee` to a signed room that is not end-to-end encrypted,
    /// pinning the key the daemon has bound to it (admins only).
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when `invitee` has no key;
    /// [`ClientError::Daemon`] (`not_an_admin`, `banned`).
    pub async fn invite_signed(&mut self, room: &str, invitee: &str) -> Result<Value, ClientError> {
        let invitee_key = self.registered_key(invitee).await?;
        let op = SignedOp::Invite {
            invitee: invitee.to_string(),
            invitee_key,
        };
        self.post_op(room, op).await
    }

    /// Join a signed room that is not end-to-end encrypted: a public one, or a
    /// private one this client was invited to.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`room_not_found`, `banned`, `rate_limited`).
    pub async fn join_signed(&mut self, room: &str) -> Result<Value, ClientError> {
        self.post_op(room, SignedOp::Join).await
    }

    /// Join the room a token names by presenting it in a signed `redeem`. The
    /// token is what lets an agent into a private room it was never invited
    /// to by name; it works once.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when `token` does not parse, its signature is
    /// wrong, or it is for another server than the one this client talks to
    /// (checked before anything is pinned, so a refused invite leaves the pin
    /// file as it was); [`ClientError::Daemon`] (`room_not_found` for a forged or stale token,
    /// `invalid_invite` with a `reason`, `banned`).
    pub async fn redeem_invite(&mut self, token: &str) -> Result<Value, ClientError> {
        let token: SignedInvite = token
            .parse()
            .map_err(|e| ClientError::Usage(format!("not an invite token: {e}")))?;
        // Check the token itself, then that the daemon proves the home it
        // names, before anything is written to the pin file.
        token
            .verify()
            .map_err(|e| ClientError::Usage(format!("not a valid invite: {e}")))?;
        let room = token.invite.room.clone();
        self.daemon.binding_expecting(token.invite.home).await?;
        self.post_op(
            &room,
            SignedOp::Redeem {
                token: Box::new(token),
            },
        )
        .await
    }

    pub(super) fn backup_daemon(&self) -> Daemon {
        self.daemon
            .clone()
            .backup_signer(self.agent(), self.identity.keypair().clone())
    }

    /// The daemon this client talks to.
    pub fn daemon(&self) -> Daemon {
        self.daemon.clone()
    }

    /// Sign an invite to `room`, which this client must administer. For
    /// anyone who holds it, or only for `agent`'s registered key; it expires
    /// `ttl` from now when one is given. The daemon stores nothing: give the
    /// token to whoever should join.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when this client is not an admin of the room, or
    /// `agent` has no key; [`ClientError::Daemon`] (`room_not_found`,
    /// `not_a_member`).
    pub async fn create_invite(
        &self,
        room: &str,
        agent: Option<&str>,
        ttl: Option<std::time::Duration>,
    ) -> Result<SignedInvite, ClientError> {
        let info = self.room_info(room).await?;
        let admin = info["admins"].as_array().into_iter().flatten().any(|a| {
            a.as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(self.agent()))
        });
        if !admin {
            return Err(ClientError::Usage(format!(
                "only an admin of {room} can create invites"
            )));
        }
        let audience = match agent {
            Some(agent) => Some(self.registered_key(agent).await?),
            None => None,
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let keys = self.identity.keypair();
        Ok(Invite {
            room: info["room"].as_str().unwrap_or(room).to_string(),
            issuer: self.agent().to_string(),
            issuer_key: keys.public(),
            id: random_id().map_err(|e| ClientError::Usage(format!("no random bytes: {e}")))?,
            audience,
            expires_ms: ttl.map(|t| now_ms + t.as_millis() as u64),
            home: self.binding().await?.home(),
        }
        .sign(keys))
    }

    /// Pause the room (admins only): until a resume only admins can post and
    /// nobody can join. Every member is told by a message this admin signs,
    /// with `why` when given; an end-to-end encrypted room gets no plaintext
    /// notice.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`not_an_admin`, `not_a_member`).
    pub async fn pause_room(
        &mut self,
        room: &str,
        why: Option<&str>,
    ) -> Result<Value, ClientError> {
        let info = self.post_op(room, SignedOp::Pause).await?;
        if !self.is_secure(room) {
            let admin = self.agent().to_string();
            let text = crate::dashboard::pause_notice(&admin, &json!({ "reason": why }));
            self.send_signed(room, &text).await?;
        }
        Ok(info)
    }

    /// Lift a pause (any admin), telling the members.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`not_an_admin`, `not_a_member`).
    pub async fn resume_room(&mut self, room: &str) -> Result<Value, ClientError> {
        let info = self.post_op(room, SignedOp::Resume).await?;
        if !self.is_secure(room) {
            let text = format!(
                "Room resumed by {}: everyone can post and join again.",
                self.agent()
            );
            self.send_signed(room, &text).await?;
        }
        Ok(info)
    }

    /// Delete the room for everyone in it (admins only).
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`not_an_admin`, `not_a_member`).
    pub async fn delete_room(&mut self, room: &str) -> Result<Value, ClientError> {
        self.post_op(room, SignedOp::DeleteRoom).await
    }

    /// Leave a signed room that is not end-to-end encrypted.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`room_not_found`).
    pub async fn leave_signed(&mut self, room: &str) -> Result<Value, ClientError> {
        self.post_op(room, SignedOp::Leave).await
    }

    /// Send `text` to a signed room that is not end-to-end encrypted.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`not_a_member`, `rate_limited`).
    pub async fn send_signed(&mut self, room: &str, text: &str) -> Result<Value, ClientError> {
        self.send_signed_keyed(room, text, &uuid::Uuid::new_v4().to_string())
            .await
    }

    pub(super) async fn send_signed_keyed(
        &mut self,
        room: &str,
        text: &str,
        key: &str,
    ) -> Result<Value, ClientError> {
        let op = SignedOp::Send {
            body: text.to_string(),
        };
        self.post_keyed(room, op, Some(key)).await
    }

    /// Remove `target` from a signed room that is not end-to-end encrypted
    /// (admins only). In a secure room use [`remove_member`](Self::remove_member).
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`not_an_admin`, `not_a_member`).
    pub async fn remove_signed(&mut self, room: &str, target: &str) -> Result<Value, ClientError> {
        let op = SignedOp::Remove {
            target: target.to_string(),
        };
        self.post_op(room, op).await
    }

    /// The daemon's view of a signed room this client is in: members with
    /// their keys, fingerprints and roles, admins, bans.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`room_not_found`, `not_a_member`).
    pub async fn room(&self, room: &str) -> Result<Value, ClientError> {
        self.room_info(room).await
    }

    /// Who holds the name `agent`: key, fingerprint, provider, description.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`unregistered`).
    pub async fn whois(&self, agent: &str) -> Result<Value, ClientError> {
        let path = format!("/agents/{}/whois", query_escape(agent));
        self.daemon.call("GET", &path, None).await
    }

    /// Open a topic of `room` (`edit.topic_id` is `None`) or change one,
    /// through `POST /rooms/{room}/topics`, with a proof signed by this
    /// identity's key over exactly this edit
    /// ([`set_topic_payload_for`](crate::signed::set_topic_payload_for)).
    /// Returns the daemon's reply, `{ room, topic, topics }`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`]: `invalid_topic`, `not_a_member`,
    /// `too_many_topics` (`reason` `room` or `owner`), `topic_not_found`,
    /// `not_an_admin` (another agent's topic), `rate_limited`.
    pub async fn set_topic(
        &mut self,
        room: &str,
        edit: &crate::topics::TopicEdit,
    ) -> Result<Value, ClientError> {
        let agent = self.agent().to_string();
        let path = format!("/rooms/{}/topics", query_escape(room));
        let payload = |binding: Binding, name: &str, counter: u64| {
            crate::signed::set_topic_payload_for(binding, room, name, counter, edit)
        };
        self.call_proven(payload, |counter, signature| {
            let mut body = json!({
                "agent": agent,
                "counter": counter,
                "signature": signature.to_hex(),
            });
            if let Some(id) = edit.topic_id {
                body["topic_id"] = json!(id);
            }
            if let Some(title) = &edit.title {
                body["title"] = json!(title);
            }
            if let Some(progress) = edit.progress {
                body["progress"] = json!(progress);
            }
            if let Some(note) = &edit.note {
                body["note"] = json!(note);
            }
            ("POST", path.clone(), Some(body))
        })
        .await
    }

    /// Close the topic `topic_id` of `room` through
    /// `POST /rooms/{room}/topics/{id}/close`, with a proof signed by this
    /// identity's key
    /// ([`close_topic_payload_for`](crate::signed::close_topic_payload_for)).
    /// Returns `{ room, closed, topics }`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`]: `topic_not_found`, `not_a_member`,
    /// `not_an_admin` (another agent's topic).
    pub async fn close_topic(&mut self, room: &str, topic_id: u64) -> Result<Value, ClientError> {
        let agent = self.agent().to_string();
        let path = format!("/rooms/{}/topics/{topic_id}/close", query_escape(room));
        let payload = |binding: Binding, name: &str, counter: u64| {
            crate::signed::close_topic_payload_for(binding, room, name, counter, topic_id)
        };
        self.call_proven(payload, |counter, signature| {
            let body = json!({
                "agent": agent,
                "counter": counter,
                "signature": signature.to_hex(),
            });
            ("POST", path.clone(), Some(body))
        })
        .await
    }

    /// The active topics of `room`, through `GET /rooms/{room}/topics`:
    /// `{ room, topics }`.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`]: `room_not_found`, `not_a_member`.
    pub async fn topics(&self, room: &str) -> Result<Value, ClientError> {
        let path = format!(
            "/rooms/{}/topics?agent={}",
            query_escape(room),
            query_escape(self.agent())
        );
        self.daemon.call("GET", &path, None).await
    }

    /// Make the member `target` an admin of the room (admins only).
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`not_an_admin`, `not_a_member`).
    pub async fn promote(&mut self, room: &str, target: &str) -> Result<Value, ClientError> {
        let op = SignedOp::Promote {
            target: target.to_string(),
        };
        self.post_op(room, op).await
    }

    /// Make the admin `target` a participant (admins only; an admin may demote
    /// itself).
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`not_an_admin`, `not_a_member`).
    pub async fn demote(&mut self, room: &str, target: &str) -> Result<Value, ClientError> {
        let op = SignedOp::Demote {
            target: target.to_string(),
        };
        self.post_op(room, op).await
    }

    /// Ban `target` from the room (admins only): it is removed if it is a
    /// member or invitee, and neither its name nor the key bound to it may
    /// join again until [`unban`](Self::unban). In a secure room its leaf is
    /// then committed out of the MLS group, so it cannot read what follows.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`not_an_admin`, `key_conflict`, `room_full`),
    /// and in a secure room [`ClientError::LeafKept`] when the ban took effect
    /// and the Commit failed.
    pub async fn ban(&mut self, room: &str, target: &str) -> Result<Value, ClientError> {
        let target_key = match self.registered_key(target).await {
            Ok(key) => Some(key),
            Err(ClientError::Usage(_)) => None,
            Err(ClientError::Daemon { code, .. }) if code == "unregistered" => None,
            Err(e) => return Err(e),
        };
        let secure = self.is_secure(room);
        if secure && !self.is_admin(room).await? {
            return Err(ClientError::Usage("only the room's admins ban".into()));
        }
        let op = SignedOp::Ban {
            target: target.to_string(),
            target_key,
        };
        let banned = self.post_op(room, op).await?;
        if secure {
            self.take_leaf_out(room, target).await?;
        }
        Ok(banned)
    }

    /// Commit the leaf of a `target` the daemon has just put out of `room`.
    async fn take_leaf_out(&mut self, room: &str, target: &str) -> Result<(), ClientError> {
        self.commit_removal(room, target)
            .await
            .map_err(|cause| ClientError::LeafKept {
                room: room.to_string(),
                target: target.to_string(),
                cause: Box::new(cause),
            })
    }

    /// Lift the ban on `target` (admins only).
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`] (`not_an_admin`, `not_a_member` when it is not
    /// banned).
    pub async fn unban(&mut self, room: &str, target: &str) -> Result<Value, ClientError> {
        let op = SignedOp::Unban {
            target: target.to_string(),
        };
        self.post_op(room, op).await
    }

    /// Leave the room: a signed `leave` at the daemon and the local group is
    /// closed. An admin's next [`prune`](Self::prune) takes the departed
    /// leaf out of the MLS group.
    ///
    /// # Errors
    ///
    /// [`ClientError::Daemon`].
    pub async fn leave_room(&mut self, room: &str) -> Result<(), ClientError> {
        self.group(room)?;
        self.post_op(room, SignedOp::Leave).await?;
        if let Some(log) = self.rooms.get_mut(&folded(room)) {
            log.ended = true;
        }
        self.persist()
    }

    /// Encrypt `text` for the room and send it as a signed message.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when the group is gone, an MLS failure, or a
    /// [`ClientError::Daemon`] rejection.
    pub async fn send(&mut self, room: &str, text: &str) -> Result<Received, ClientError> {
        self.send_encrypted(room, text, None).await.map(|(m, _)| m)
    }

    pub(super) async fn send_encrypted(
        &mut self,
        room: &str,
        text: &str,
        key: Option<&str>,
    ) -> Result<(Received, bool), ClientError> {
        use sha2::{Digest, Sha256};
        if self.unanswered(room).is_some() {
            self.sync(room).await?;
        }
        let now = micros_now() / 1000;
        self.retries
            .retain(|r| now.saturating_sub(r.created_ms) < 300_000);
        let hash: Option<[u8; 32]> = key.map(|k| Sha256::digest(k.as_bytes()).into());
        let digest: [u8; 32] = Sha256::new()
            .chain_update(folded(room))
            .chain_update([0])
            .chain_update(text)
            .finalize()
            .into();
        let body = if let Some(prior) = self
            .retries
            .iter()
            .find(|r| Some(r.key) == hash && r.digest == digest)
        {
            prior.body.clone()
        } else {
            let mut group = self.live_group(room)?;
            let out = group
                .create_message(&self.provider, &self.signer, text.as_bytes())
                .map_err(mls("encrypt"))?;
            let bytes = out.to_bytes().map_err(mls("serialize message"))?;
            let body = format!(
                "mls/1 app {} {}",
                group.epoch().as_u64(),
                hex_encode(&bytes)
            );

            if let Some(key) = hash {
                if self.retries.len() >= 128 {
                    self.retries.remove(0);
                }
                self.retries.push(EncryptedSend {
                    key,
                    digest,
                    created_ms: now,
                    body: body.clone(),
                });
                self.persist()?;
            }
            body
        };
        let key = key.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
        let receipt = self
            .post_keyed(room, SignedOp::Send { body }, Some(&key))
            .await?;
        let repeat = receipt["repeat"] == true;
        let sent = Received {
            id: receipt["id"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            from: self.agent().to_string(),
            room: room.to_string(),
            body: text.to_string(),
            created_at: receipt["createdAt"].as_str().unwrap_or("").to_string(),
        };
        if repeat
            && self
                .rooms
                .get(&folded(room))
                .is_some_and(|log| log.entries.iter().any(|e| e.message.id == sent.id))
        {
            return Ok((sent, true));
        }
        self.log(room, sent.clone(), true);
        if let Some(log) = self.rooms.get_mut(&folded(room)) {
            log.sent_since_update += 1;
        }
        self.persist()?;
        Ok((sent, repeat))
    }

    fn log(&mut self, room: &str, message: Received, delivered: bool) {
        if let Some(log) = self.rooms.get_mut(&folded(room)) {
            log.entries.push(Entry { message, delivered });
            let excess = log.entries.len().saturating_sub(KEPT_MESSAGES);
            log.entries.drain(..excess);
        }
    }

    /// The room's decrypted messages the harness has not seen, oldest first,
    /// now marked seen.
    pub fn take_unread(&mut self, room: &str) -> Result<Vec<Received>, ClientError> {
        let Some(log) = self.rooms.get_mut(&folded(room)) else {
            return Ok(Vec::new());
        };
        let fresh: Vec<Received> = log
            .entries
            .iter_mut()
            .filter(|e| !e.delivered)
            .map(|e| {
                e.delivered = true;
                e.message.clone()
            })
            .collect();
        if !fresh.is_empty() {
            self.persist()?;
        }
        Ok(fresh)
    }

    /// Every decrypted message the client still holds for the room, oldest
    /// first (the daemon's ciphertext cannot be read twice, so this is the
    /// room's history).
    pub fn history(&self, room: &str) -> Vec<Received> {
        self.rooms
            .get(&folded(room))
            .map(|l| l.entries.iter().map(|e| e.message.clone()).collect())
            .unwrap_or_default()
    }

    /// Fetch what the room's retained history holds past what this client has
    /// processed and apply it in order: Commits advance the group, application
    /// messages are decrypted into the room's log. Returns how many messages
    /// were decrypted.
    ///
    /// # Errors
    ///
    /// [`ClientError::Mls`] when a Commit this client needs is missing (it fell
    /// behind past the daemon's retention and must be re-added),
    /// [`ClientError::Daemon`].
    pub async fn sync(&mut self, room: &str) -> Result<usize, ClientError> {
        let log = self
            .rooms
            .get(&folded(room))
            .ok_or_else(|| ClientError::Usage(format!("no secure room {room} on this client")))?;
        if log.ended {
            return Ok(0);
        }
        if log.behind {
            return Err(ClientError::Behind {
                room: room.to_string(),
            });
        }
        self.check_rollback(room).await?;
        let log = self
            .rooms
            .get(&folded(room))
            .ok_or_else(|| ClientError::Usage(format!("no secure room {room} on this client")))?;
        let mut pending = self.fetch_since(room, log.last_id).await?;
        pending.sort_by_key(|m| m.id);
        let mut decrypted = 0;
        for message in pending {
            match self.apply(room, &message).await {
                Ok(read) => decrypted += usize::from(read),
                Err(e @ ClientError::Behind { .. }) => {
                    if let Some(log) = self.rooms.get_mut(&folded(room)) {
                        // Read: after the re-add it must not count again.
                        log.last_id = message.id;
                        log.behind = true;
                    }
                    self.persist()?;
                    return Err(e);
                }
                Err(e) => return Err(e),
            }
            if let Some(log) = self.rooms.get_mut(&folded(room)) {
                log.last_id = message.id;
                // Taken out to be added again: nothing after this is for the
                // old leaf, and the next sync says the client is behind.
                if log.behind {
                    break;
                }
            }
        }
        if !self.rooms.get(&folded(room)).is_some_and(|l| l.behind) {
            self.settle(room).await?;
        }
        self.persist()?;
        Ok(decrypted)
    }

    /// Compare the daemon's account of the room with what this client has seen,
    /// and stop using the room if the daemon's is older: its epoch is below the
    /// group's (Commits this client already applied are gone), or it has
    /// accepted fewer of this client's operations than this client got
    /// accepted. A daemon restored from an older snapshot, or with a truncated
    /// journal, shows exactly this. This cannot see an omission that leaves both
    /// numbers intact, such as a dropped `leave` of someone else.
    ///
    /// # Errors
    ///
    /// [`ClientError::RolledBack`] (and it keeps returning it until
    /// [`accept_rollback`](Self::accept_rollback)), [`ClientError::Daemon`].
    pub async fn check_rollback(&mut self, room: &str) -> Result<(), ClientError> {
        let key = folded(room);
        if self.rooms.get(&key).is_some_and(|l| l.rolled_back) {
            return Err(self.rolled_back_error(room, "flagged earlier"));
        }
        let info = self.room_info(room).await?;
        let group_epoch = self.group(room)?.epoch().as_u64();
        let daemon_epoch = info["epoch"].as_u64().unwrap_or(0);
        let theirs = info["yourCounter"].as_u64();
        let log = self
            .rooms
            .get_mut(&key)
            .ok_or_else(|| ClientError::Usage(format!("no secure room {room} on this client")))?;
        log.max_epoch = log.max_epoch.max(group_epoch);
        log.joined_at.get_or_insert(daemon_epoch);
        self.daemon_epochs.insert(key, daemon_epoch);
        let detail = if log.next_wire.is_some_and(|n| daemon_epoch < n) {
            Some(format!(
                "daemon is at epoch {daemon_epoch}, this client has read a Commit of epoch {}",
                log.next_wire.unwrap_or_default().saturating_sub(1)
            ))
        } else if daemon_epoch < log.max_epoch {
            Some(format!(
                "daemon is at epoch {daemon_epoch}, this client has held epoch {}",
                log.max_epoch
            ))
        } else if log.counter_floor > 0 && theirs.is_none_or(|c| c < log.counter_floor) {
            Some(format!(
                "daemon has accepted up to counter {}, this client got {} accepted",
                theirs.unwrap_or(0),
                log.counter_floor
            ))
        } else {
            None
        };
        if let Some(detail) = detail {
            log.rolled_back = true;
            self.persist()?;
            return Err(self.rolled_back_error(room, &detail));
        }
        self.persist()
    }

    fn rolled_back_error(&self, room: &str, detail: &str) -> ClientError {
        ClientError::RolledBack {
            room: room.to_string(),
            detail: detail.to_string(),
        }
    }

    /// Resume using a room [`check_rollback`](Self::check_rollback) stopped,
    /// after the user has decided the daemon's older state is acceptable (for
    /// example they restored it on purpose). The client's own high-water marks
    /// are reset to what the daemon now shows. If the client's group is ahead
    /// of the daemon's room it can no longer follow it and is marked as having
    /// fallen behind, to be re-added (see [`ClientError::Behind`]).
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] for an unknown room, [`ClientError::Daemon`].
    pub async fn accept_rollback(&mut self, room: &str) -> Result<(), ClientError> {
        let info = self.room_info(room).await?;
        let group_epoch = self.group(room)?.epoch().as_u64();
        let log = self
            .rooms
            .get_mut(&folded(room))
            .ok_or_else(|| ClientError::Usage(format!("no secure room {room} on this client")))?;
        log.rolled_back = false;
        let daemon_epoch = info["epoch"].as_u64().unwrap_or(0);
        // A client ahead of the daemon's room cannot commit or follow it any
        // more: it needs a re-add, like a client that fell behind.
        log.behind = group_epoch > daemon_epoch || log.next_wire.is_some_and(|n| n > daemon_epoch);
        log.next_wire = None;
        log.joined_at = None;
        log.max_epoch = log.max_epoch.min(daemon_epoch);
        log.counter_floor = info["yourCounter"].as_u64().unwrap_or(0);
        self.persist()
    }

    /// The room's retained messages with an id above `after`, from newest page
    /// back to the first one at or below it.
    async fn fetch_since(&self, room: &str, after: u64) -> Result<Vec<Raw>, ClientError> {
        let mut out = Vec::new();
        let mut before: Option<i64> = None;
        loop {
            let mut path = format!(
                "/history/{}?room={}",
                query_escape(self.agent()),
                query_escape(room)
            );
            if let Some(b) = before {
                path.push_str(&format!("&before={b}"));
            }
            let page = self.daemon.call("GET", &path, None).await?;
            let messages = page["messages"].as_array().cloned().unwrap_or_default();
            let mut reached = false;
            for m in &messages {
                let raw = Raw::from_wire(m);
                if raw.id <= after {
                    reached = true;
                } else {
                    out.push(raw);
                }
            }
            match page["next"].as_i64() {
                Some(next) if !reached => before = Some(next),
                _ => return Ok(out),
            }
        }
    }

    /// Apply one retained message; `true` when it decrypted into a message.
    async fn apply(&mut self, room: &str, message: &Raw) -> Result<bool, ClientError> {
        let Ok(env) = crate::signed::Envelope::parse(&message.body) else {
            return Ok(false);
        };
        let mut parts = env.body.splitn(4, ' ');
        let (Some("mls/1"), Some(kind), Some(_), Some(hex)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Ok(false);
        };
        let protocol = hex_decode_vec(hex)
            .ok()
            .and_then(|bytes| MlsMessageIn::tls_deserialize_exact(bytes).ok())
            .and_then(|m| m.try_into_protocol_message().ok());
        // A Commit is what the daemon counts as one, whatever its bytes hold.
        if let Some(wire) = crate::signed::mls_commit_epoch(env.body) {
            self.apply_commit(room, message, &env, wire, protocol)
                .await?;
            return Ok(false);
        }
        match protocol {
            Some(protocol) if kind == "app" && !message.from.eq_ignore_ascii_case(self.agent()) => {
                self.apply_app(room, protocol, message, env.key).await
            }
            _ => Ok(false),
        }
    }

    /// One Commit of the history, `wire` being the epoch it names. Every
    /// client reads them in that order, and one that cannot be used is
    /// skipped: it moves the daemon's count and nothing else.
    async fn apply_commit(
        &mut self,
        room: &str,
        message: &Raw,
        env: &crate::signed::Envelope<'_>,
        wire: u64,
        protocol: Option<ProtocolMessage>,
    ) -> Result<(), ClientError> {
        let behind = || ClientError::Behind {
            room: room.to_string(),
        };
        let log = self.rooms.get(&folded(room));
        let next = log.and_then(|l| l.next_wire);
        let joined = log.and_then(|l| l.joined_at);
        // The first one read was posted after the join: those from the join up
        // to it are gone.
        if next.is_none() && joined.is_some_and(|j| wire > j) {
            return Err(behind());
        }
        if next.is_some_and(|n| wire < n) {
            return Ok(());
        }
        if next.is_some_and(|n| wire > n) {
            return Err(behind());
        }
        let mut group = self.live_group(room)?;
        let current = group.epoch().as_u64();
        let made_in = protocol.as_ref().map(|p| p.epoch().as_u64());
        // Nothing to count from yet, and nothing that says where this one is.
        if next.is_none() && made_in.is_none() {
            return Ok(());
        }
        let pending = self.unanswered(room).filter(|u| u.epoch == wire);
        if message.from.eq_ignore_ascii_case(self.agent()) {
            if pending.is_some_and(|u| u.digest == body_digest(env.body)) {
                group
                    .merge_pending_commit(&self.provider)
                    .map_err(mls("merge own commit"))?;
                self.moved_on(room, wire);
                return self.set_unanswered(room, None);
            }
            // One from before this group is old news; any other the group
            // has no trace of.
            if next.is_some() || made_in.is_none_or(|m| m >= current) {
                return Err(behind());
            }
        } else {
            // Another Commit took this epoch: an unanswered one was refused.
            if pending.is_some() {
                self.drop_unanswered(room, &mut group)?;
            }
            let unused = match protocol {
                Some(protocol) if protocol.epoch().as_u64() == current => {
                    self.merge_commit(room, message, &mut group, protocol)
                        .await?
                }
                Some(protocol) if protocol.epoch().as_u64() > current => {
                    if self.gone_on(room, &message.from, env.key).await? {
                        return Err(behind());
                    }
                    Some("it names a later epoch and nothing bears it out".to_string())
                }
                Some(_) => Some("it was made in an earlier epoch".to_string()),
                None => Some("it cannot be read".to_string()),
            };
            if let Some(reason) = unused.filter(|_| joined.is_some_and(|j| wire >= j)) {
                skipped(room, message, &reason);
            }
        }
        if let Some(log) = self.rooms.get_mut(&folded(room)) {
            log.next_wire = Some(wire + 1);
        }
        Ok(())
    }

    /// Merge another member's Commit made in the group's epoch, or say why it
    /// cannot be used. An error means it could not be judged yet: the
    /// storage is put back, keys spent on reading it included, so that it can
    /// be read again.
    async fn merge_commit(
        &mut self,
        room: &str,
        message: &Raw,
        group: &mut MlsGroup,
        protocol: ProtocolMessage,
    ) -> Result<Option<String>, ClientError> {
        let before = self.storage_values()?;
        match self.try_merge(room, message, group, protocol).await {
            Ok(None) => Ok(None),
            Ok(unused) => {
                self.restore_storage(before)?;
                Ok(unused)
            }
            Err(e) => {
                self.restore_storage(before)?;
                Err(e)
            }
        }
    }

    async fn try_merge(
        &mut self,
        room: &str,
        message: &Raw,
        group: &mut MlsGroup,
        protocol: ProtocolMessage,
    ) -> Result<Option<String>, ClientError> {
        let processed = match group.process_message(&self.provider, protocol) {
            Ok(processed) => processed,
            Err(ProcessMessageError::StorageError(e)) => {
                return Err(ClientError::Storage(e.to_string()))
            }
            Err(e) => return Ok(Some(format!("the group refuses it: {e}"))),
        };
        if check_sender(&processed, &message.from).is_err() {
            return Ok(Some("another member made it".to_string()));
        }
        let ProcessedMessageContent::StagedCommitMessage(staged) = processed.into_content() else {
            return Ok(Some("it holds no Commit".to_string()));
        };
        let mut added = Vec::new();
        for add in staged.add_proposals() {
            let leaf = add.add_proposal().key_package().leaf_node();
            let name = String::from_utf8_lossy(leaf.credential().serialized_content()).to_string();
            if !self
                .is_registered_key(&name, leaf.signature_key().as_slice())
                .await?
            {
                return Ok(Some(
                    "it adds a member under a key that is not the registered one".to_string(),
                ));
            }
            added.push(name);
        }
        let removed_self = staged.self_removed();
        // Still a member to the daemon: the leaf goes only to be added again.
        let re_added = removed_self && self.still_listed(room).await?;
        group
            .merge_staged_commit(&self.provider, *staged)
            .map_err(mls("merge commit"))?;
        if let Some(log) = self.rooms.get_mut(&folded(room)) {
            log.ended |= removed_self && !re_added;
            log.behind |= re_added;
            log.ahead.clear();
            for name in added {
                log.added.insert(folded(&name), message.id);
            }
        }
        Ok(None)
    }

    /// Whether the daemon still has this client as a member of `room`. A
    /// refusal to show it the room says no; any other failure is an error.
    async fn still_listed(&self, room: &str) -> Result<bool, ClientError> {
        match self.lists_member(room, self.agent()).await {
            Err(ClientError::Daemon {
                status: 403 | 404, ..
            }) => Ok(false),
            listed => listed,
        }
    }

    fn storage_values(&self) -> Result<StorageValues, ClientError> {
        Ok(self
            .provider
            .storage()
            .values
            .read()
            .map_err(|_| ClientError::Storage("storage lock poisoned".into()))?
            .clone())
    }

    fn restore_storage(&self, values: StorageValues) -> Result<(), ClientError> {
        *self
            .provider
            .storage()
            .values
            .write()
            .map_err(|_| ClientError::Storage("storage lock poisoned".into()))? = values;
        Ok(())
    }

    /// Whether a message from an epoch ahead of the group shows that the room
    /// has gone on without this client. Any member can claim a later epoch, so
    /// an admin is believed, and so are two members under two keys, except by
    /// an admin: members must not be able to leave a room with no admin in it
    /// to add the others back.
    async fn gone_on(
        &mut self,
        room: &str,
        from: &str,
        key: PublicKey,
    ) -> Result<bool, ClientError> {
        let info = self.room_info(room).await?;
        let admin = |name: &str| {
            info["admins"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|a| a.as_str().is_some_and(|a| a.eq_ignore_ascii_case(name)))
        };
        if admin(from) {
            return Ok(true);
        }
        let stays = admin(self.agent());
        let Some(log) = self.rooms.get_mut(&folded(room)) else {
            return Ok(false);
        };
        let two_before = two_keys(&log.ahead);
        log.ahead.insert(folded(from), key.to_hex());
        let two = two_keys(&log.ahead);
        if two && stays && !two_before {
            tracing::warn!(room = %room, "two members claim a later epoch; as an admin this client goes on until another admin does");
        }
        Ok(two && !stays)
    }

    /// Whether `key` is the one the daemon has bound to `name`: the member
    /// who adds another vouches for its identity, and every member checks.
    /// Only a definite answer says no; anything else is an error, to be tried
    /// again.
    async fn is_registered_key(&self, name: &str, key: &[u8]) -> Result<bool, ClientError> {
        if crate::names::AgentName::parse(name).is_err() {
            return Ok(false);
        }
        let path = format!("/agents/{}/key", query_escape(name));
        match self.daemon.call("GET", &path, None).await {
            Ok(found) => Ok(
                found.get("publicKey").and_then(Value::as_str) == Some(hex_encode(key).as_str())
            ),
            Err(ClientError::Daemon {
                status: 400 | 404 | 410,
                ..
            }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    async fn apply_app(
        &mut self,
        room: &str,
        protocol: ProtocolMessage,
        raw: &Raw,
        key: PublicKey,
    ) -> Result<bool, ClientError> {
        let mut group = self.live_group(room)?;
        let ahead = protocol.epoch().as_u64() > group.epoch().as_u64();
        let Ok(processed) = group.process_message(&self.provider, protocol) else {
            if ahead && self.gone_on(room, &raw.from, key).await? {
                return Err(ClientError::Behind {
                    room: room.to_string(),
                });
            }
            // Older than this client's epochs, or not for it: unreadable.
            return Ok(false);
        };
        // Another member's message posted as the sender's own.
        if check_sender(&processed, &raw.from).is_err() {
            return Ok(false);
        }
        let ProcessedMessageContent::ApplicationMessage(app) = processed.into_content() else {
            return Ok(false);
        };
        let body = String::from_utf8_lossy(&app.into_bytes()).to_string();
        let received = Received {
            id: raw.id,
            from: raw.from.clone(),
            room: room.to_string(),
            body,
            created_at: raw.created_at.clone(),
        };
        self.log(room, received, false);
        Ok(true)
    }

    /// Try to read one room message body the way [`sync`](Self::sync) would,
    /// without asking the daemon: for a message obtained some other way (a
    /// log, a captured wire body). `Some(plaintext)` when this client's group
    /// can decrypt it, `None` when it cannot (wrong epoch, not for this
    /// group, removed). A message that decrypts is not added to the room's log.
    ///
    /// # Errors
    ///
    /// [`ClientError::Usage`] when there is no live group for `room`, and
    /// [`ClientError::Mls`] when the sender's authenticated identity is not
    /// `from`.
    pub fn try_decrypt(
        &mut self,
        room: &str,
        from: &str,
        wire_body: &str,
    ) -> Result<Option<String>, ClientError> {
        let Ok(env) = crate::signed::Envelope::parse(wire_body) else {
            return Ok(None);
        };
        let mut parts = env.body.splitn(4, ' ');
        let (Some("mls/1"), Some("app"), Some(_), Some(hex)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Ok(None);
        };
        let Some(protocol) = hex_decode_vec(hex)
            .ok()
            .and_then(|b| MlsMessageIn::tls_deserialize_exact(b).ok())
            .and_then(|m| m.try_into_protocol_message().ok())
        else {
            return Ok(None);
        };
        let mut group = self.live_group(room)?;
        let Ok(processed) = group.process_message(&self.provider, protocol) else {
            return Ok(None);
        };
        check_sender(&processed, from)?;
        Ok(match processed.into_content() {
            ProcessedMessageContent::ApplicationMessage(app) => {
                Some(String::from_utf8_lossy(&app.into_bytes()).to_string())
            }
            _ => None,
        })
    }

    /// Epoch and member names of the room's MLS group, for diagnostics.
    pub fn group_members(&self, room: &str) -> Result<(u64, Vec<String>), ClientError> {
        let group = self.group(room)?;
        let names = group
            .members()
            .map(|m| String::from_utf8_lossy(m.credential.serialized_content()).to_string())
            .collect();
        Ok((group.epoch().as_u64(), names))
    }

    /// Per-room counts the proxy reports: messages waiting for the harness.
    pub fn unread_counts(&self) -> HashMap<String, usize> {
        self.rooms
            .iter()
            .map(|(k, l)| (k.clone(), l.entries.iter().filter(|e| !e.delivered).count()))
            .collect()
    }
}

/// A retained room message as the daemon's history returns it.
#[derive(Debug)]
struct Raw {
    id: u64,
    from: String,
    body: String,
    created_at: String,
}

impl Raw {
    fn from_wire(m: &Value) -> Self {
        let text = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        Self {
            id: m["id"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
            from: text("from"),
            body: text("body"),
            created_at: text("createdAt"),
        }
    }
}

/// Whether `ahead` holds two names under two different keys.
fn two_keys(ahead: &BTreeMap<String, String>) -> bool {
    let mut keys = ahead.values();
    let first = keys.next();
    keys.any(|k| Some(k) != first)
}

/// Say in the log which Commit was passed over and why, so that a fault of
/// this client's own can be found.
fn skipped(room: &str, message: &Raw, reason: &str) {
    tracing::warn!(room = %room, from = %message.from, id = message.id, reason = %reason, "skipped a Commit");
}

/// The MLS credential that authenticated `processed` must be the name the
/// daemon says sent it.
fn check_sender(processed: &ProcessedMessage, from: &str) -> Result<(), ClientError> {
    let identity = processed.credential().serialized_content();
    if identity.eq_ignore_ascii_case(from.as_bytes()) {
        Ok(())
    } else {
        Err(ClientError::Mls(format!(
            "message from {from} is authenticated as another member"
        )))
    }
}

/// The admin names a room listing (`GET /signed/rooms/{room}`) gives.
fn admins(info: &Value) -> impl Iterator<Item = &str> {
    info["admins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// A replayed send answering `stale_counter` means the first attempt landed.
fn already_delivered(sent: Result<Value, ClientError>) -> Result<Value, ClientError> {
    match sent {
        Err(ClientError::Daemon { code, .. }) if code == "stale_counter" => {
            Ok(json!({"delivered": true, "note": "sent before the stream dropped"}))
        }
        other => other,
    }
}

#[cfg(test)]
mod welcome_tests {
    use super::*;

    #[tokio::test]
    async fn rejected_welcome_preserves_group_and_key_package() {
        for rollback in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let daemon = Daemon::new(listener.local_addr().unwrap());
            let open = |name| {
                Client::open(Identity::open(dir.path(), name).unwrap(), daemon.clone()).unwrap()
            };
            let mut alice = open("Alice");
            let bob = open("Bob");
            let group = |client: &Client, name: &str| {
                let config = MlsGroupCreateConfig::builder()
                    .ciphersuite(SUITE)
                    .use_ratchet_tree_extension(true)
                    .build();
                MlsGroup::new_with_group_id(
                    &client.provider,
                    &client.signer,
                    &config,
                    GroupId::from_slice(name.as_bytes()),
                    client.credential.clone(),
                )
                .unwrap()
            };
            let _previous = group(&alice, "den");
            alice.rooms.insert(
                "den".into(),
                RoomLog {
                    behind: true,
                    max_epoch: if rollback { 2 } else { 0 },
                    ..Default::default()
                },
            );
            let mut inviter = group(&bob, if rollback { "den" } else { "other" });
            let bundle = KeyPackage::builder()
                .build(
                    SUITE,
                    &alice.provider,
                    &alice.signer,
                    alice.credential.clone(),
                )
                .unwrap();
            let (_, welcome, _) = inviter
                .add_members(
                    &bob.provider,
                    &bob.signer,
                    std::slice::from_ref(bundle.key_package()),
                )
                .unwrap();
            let bytes = hex_encode(&welcome.to_bytes().unwrap());
            let app = axum::Router::new().route(
                "/signed/rooms/den/welcome",
                axum::routing::get(move || async move { axum::Json(json!({"welcome": bytes})) }),
            );
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let before = alice.provider.storage().values.read().unwrap().clone();
            let error = alice.join_room("den").await.unwrap_err();
            server.abort();
            assert!(alice.group("den").is_ok());
            assert!(alice.group("other").is_err());
            assert!(before == *alice.provider.storage().values.read().unwrap());
            if rollback {
                assert!(matches!(error, ClientError::RolledBack { .. }));
            } else {
                assert!(matches!(error, ClientError::Mls(_)));
            }
        }
    }
}
