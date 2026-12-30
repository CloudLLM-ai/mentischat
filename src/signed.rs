//! Ed25519 identities, canonical signed payloads and the message envelope of
//! signed rooms. See `docs/SIGNED_ROOMS.md` for the protocol.
//!
//! Everything here is pure: bytes in, bytes or a typed error out. The bus
//! calls it to verify; the client component calls it to sign. Keys are the
//! raw 32-byte Ed25519 points MentisDB stores as `public_key_bytes`, and
//! signatures the raw 64 bytes, both written as lowercase hex on the wire.
//!
//! # Examples
//!
//! ```
//! use mentischat::signed::{Keypair, SignedOp};
//!
//! let alice = Keypair::from_seed([7; 32]);
//! let op = SignedOp::Send { body: "No reply needed: hi".into() };
//! let payload = op.payload("Ops", "Alice", 1);
//! let signature = alice.sign(&payload);
//! assert!(alice.public().verify(&payload, &signature).is_ok());
//! // Names fold, so the same room under another case signs the same bytes.
//! assert_eq!(payload, op.payload("OPS", "alice", 1));
//! ```

use std::fmt;
use std::str::FromStr;

use ed25519_dalek::{Signature as DalekSignature, Signer, SigningKey, VerifyingKey};

use crate::topics::TopicEdit;

/// Domain separation tag every mentischat signature starts with, so a
/// signature made for another protocol that shares the key (MentisDB signs
/// raw content) is never valid here.
const DOMAIN_PREFIX: &str = "mentischat/";

/// The identity of a daemon (its *home*): the 32-byte Ed25519 public key of
/// the `home.key` in its data folder. A v2 payload names it, so the
/// signature is valid on that daemon only.
///
/// It is written as 64 lowercase hex characters, like a [`PublicKey`]; unlike
/// one it is never used to verify anything here, so any 32 bytes parse.
///
/// # Examples
///
/// ```
/// use mentischat::signed::{HomeId, Keypair};
///
/// let home = HomeId::from(Keypair::from_seed([5; 32]).public());
/// assert_eq!(home.to_hex().parse::<HomeId>(), Ok(home));
/// assert_eq!(home.fingerprint().len(), 39);
/// assert!("abc".parse::<HomeId>().is_err());
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct HomeId([u8; 32]);

impl HomeId {
    /// The home id with these raw bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// [`from_bytes`](Self::from_bytes) in a `const` context.
    pub const fn from_bytes_const(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The raw 32 bytes, as a v2 payload carries them.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Lowercase hex, 64 characters.
    pub fn to_hex(&self) -> String {
        hex_encode(&self.0)
    }

    /// The short fingerprint people compare, computed as for a
    /// [`PublicKey::fingerprint`]: eight groups of four hex digits.
    pub fn fingerprint(&self) -> String {
        fingerprint_of(&self.0)
    }
}

impl From<PublicKey> for HomeId {
    fn from(key: PublicKey) -> Self {
        Self(key.0)
    }
}

impl fmt::Debug for HomeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HomeId({})", self.to_hex())
    }
}

impl fmt::Display for HomeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl FromStr for HomeId {
    type Err = ParseKeyError;

    /// Parse 64 hex digits (either case).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        hex_decode::<32>(s).map(Self)
    }
}

/// Which form of payload a signature covers.
///
/// - [`Binding::V1`]: `mentischat/<op>/v1\0` and the fields. Valid on any
///   daemon that binds the signer's name to the same key.
/// - [`Binding::V2`]: `mentischat/<op>/v2\0`, the 32-byte [`HomeId`] of the
///   daemon the request is for, then exactly the v1 fields. Valid on that
///   daemon only.
///
/// # Examples
///
/// ```
/// use mentischat::signed::{reclaim_payload, reclaim_payload_for, Binding, HomeId};
///
/// let home = HomeId::from_bytes([9; 32]);
/// let v1 = reclaim_payload("Vega", 7);
/// let v2 = reclaim_payload_for(Binding::V2(home), "Vega", 7);
/// assert_eq!(reclaim_payload_for(Binding::V1, "Vega", 7), v1);
/// assert!(v2.starts_with(b"mentischat/reclaim/v2\0"));
/// // After the tag and the home id come exactly the v1 fields.
/// let tag = b"mentischat/reclaim/v1\0".len();
/// assert_eq!(&v2[tag..tag + 32], home.as_bytes());
/// assert_eq!(&v2[tag + 32..], &v1[tag..]);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Binding {
    /// The first form, which names no daemon.
    V1,
    /// Bound to the daemon with this home id.
    V2(HomeId),
}

impl Binding {
    /// The home id a v2 binding names, `None` for v1.
    pub fn home(self) -> Option<HomeId> {
        match self {
            Self::V1 => None,
            Self::V2(home) => Some(home),
        }
    }

    /// The binding a stored record describes: v2 over `home` when it records
    /// one, else v1.
    pub fn from_home(home: Option<HomeId>) -> Self {
        home.map_or(Self::V1, Self::V2)
    }
}

/// Why [`verify_bound`] refused a signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingError {
    /// It verifies neither as v2 for the home nor as v1.
    Bad,
    /// It verifies only as v1, which the caller does not accept here.
    V1Refused,
}

impl fmt::Display for BindingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bad => "Ed25519 signature verification failed",
            Self::V1Refused => "a v1 signed payload, where only v2 is accepted",
        })
    }
}

impl std::error::Error for BindingError {}

/// Check `signature` by `key` over the payload `build` makes: first as v2
/// for `home` (when there is one), then as v1. Returns the binding that held.
///
/// v1 is tried only after v2 fails, so a v2 signature costs one verification.
/// A v1 signature that holds while `allow_v1` is false is
/// [`BindingError::V1Refused`], so the caller can tell an outdated client
/// from a bad signature. A v2 signature for any other home never holds.
///
/// # Errors
///
/// [`BindingError`].
///
/// # Examples
///
/// ```
/// use mentischat::signed::{
///     direct_payload_for, verify_bound, Binding, BindingError, HomeId, Keypair,
/// };
///
/// let keys = Keypair::from_seed([1; 32]);
/// let (a, b) = (HomeId::from_bytes([1; 32]), HomeId::from_bytes([2; 32]));
/// let build = |binding| direct_payload_for(binding, "vega", "orion", 1, "hi");
/// let for_a = keys.sign(&build(Binding::V2(a)));
/// let v1 = keys.sign(&build(Binding::V1));
/// let key = keys.public();
/// assert_eq!(verify_bound(&key, &for_a, Some(a), false, build), Ok(Binding::V2(a)));
/// assert_eq!(verify_bound(&key, &for_a, Some(b), true, build), Err(BindingError::Bad));
/// assert_eq!(verify_bound(&key, &v1, Some(b), true, build), Ok(Binding::V1));
/// assert_eq!(verify_bound(&key, &v1, Some(b), false, build), Err(BindingError::V1Refused));
/// ```
pub fn verify_bound(
    key: &PublicKey,
    signature: &Signature,
    home: Option<HomeId>,
    allow_v1: bool,
    build: impl Fn(Binding) -> Vec<u8>,
) -> Result<Binding, BindingError> {
    if let Some(home) = home {
        if key.verify(&build(Binding::V2(home)), signature).is_ok() {
            return Ok(Binding::V2(home));
        }
    }
    match key.verify(&build(Binding::V1), signature) {
        Ok(()) if allow_v1 => Ok(Binding::V1),
        Ok(()) => Err(BindingError::V1Refused),
        Err(BadSignature) => Err(BindingError::Bad),
    }
}

/// Whether `signature` by `key` is valid over the payload `build` makes as
/// v1, or as v2 for any of `homes`: the check a daemon makes when it reads
/// back what it stored, where the home that signed may be an earlier one.
///
/// # Examples
///
/// ```
/// use mentischat::signed::{reclaim_payload_for, verify_stored, Binding, HomeId, Keypair};
///
/// let keys = Keypair::from_seed([1; 32]);
/// let (a, b) = (HomeId::from_bytes([1; 32]), HomeId::from_bytes([2; 32]));
/// let build = |binding| reclaim_payload_for(binding, "vega", 3);
/// let sig = keys.sign(&build(Binding::V2(a)));
/// assert!(verify_stored(&keys.public(), &sig, &[b, a], build));
/// assert!(!verify_stored(&keys.public(), &sig, &[b], build));
/// assert!(!verify_stored(&keys.public(), &sig, &[], build));
/// ```
pub fn verify_stored(
    key: &PublicKey,
    signature: &Signature,
    homes: &[HomeId],
    build: impl Fn(Binding) -> Vec<u8>,
) -> bool {
    key.verify(&build(Binding::V1), signature).is_ok()
        || homes
            .iter()
            .any(|&home| key.verify(&build(Binding::V2(home)), signature).is_ok())
}

/// First token of a signed-room message body.
pub const ENVELOPE_TAG: &str = "mentischat-signed/1";

/// Why a hex string, key or signature did not parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseKeyError {
    /// Not the expected number of hex characters.
    Length,
    /// A character that is not a lowercase or uppercase hex digit.
    NotHex,
    /// 32 bytes that are not a valid Ed25519 point.
    NotAPoint,
}

impl fmt::Display for ParseKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Length => "wrong length",
            Self::NotHex => "not hexadecimal",
            Self::NotAPoint => "not a valid Ed25519 public key",
        })
    }
}

impl std::error::Error for ParseKeyError {}

/// Lowercase hex of `bytes`.
pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 15)] as char);
    }
    out
}

/// Decode exactly `N` bytes from `2 * N` hex digits (either case).
///
/// # Errors
///
/// [`ParseKeyError::Length`] or [`ParseKeyError::NotHex`].
///
/// # Examples
///
/// ```
/// use mentischat::signed::{hex_decode, hex_encode};
///
/// let bytes: [u8; 4] = hex_decode("00ff10Ab").unwrap();
/// assert_eq!(hex_encode(&bytes), "00ff10ab");
/// assert!(hex_decode::<4>("00ff").is_err());
/// ```
pub fn hex_decode<const N: usize>(s: &str) -> Result<[u8; N], ParseKeyError> {
    let raw = s.as_bytes();
    if raw.len() != N * 2 {
        return Err(ParseKeyError::Length);
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(ParseKeyError::NotHex),
    };
    let mut out = [0u8; N];
    let (pairs, _) = raw.as_chunks::<2>();
    for (slot, [hi, lo]) in out.iter_mut().zip(pairs) {
        // Equivalent mutant: `|` and `^` are identical because the high and low nibbles are disjoint.
        *slot = (digit(*hi)? << 4) | digit(*lo)?;
    }
    Ok(out)
}

/// Decode any even-length hex string (either case) into bytes.
///
/// # Errors
///
/// [`ParseKeyError::Length`] for an odd length, [`ParseKeyError::NotHex`].
///
/// # Examples
///
/// ```
/// use mentischat::signed::hex_decode_vec;
///
/// assert_eq!(hex_decode_vec("00Ff").unwrap(), vec![0, 255]);
/// assert_eq!(hex_decode_vec("").unwrap(), Vec::<u8>::new());
/// assert!(hex_decode_vec("abc").is_err());
/// ```
pub fn hex_decode_vec(s: &str) -> Result<Vec<u8>, ParseKeyError> {
    if !s.len().is_multiple_of(2) {
        return Err(ParseKeyError::Length);
    }
    let digit = |c: u8| match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(ParseKeyError::NotHex),
    };
    let (pairs, _) = s.as_bytes().as_chunks::<2>();
    pairs
        .iter()
        // Equivalent mutant: `|` and `^` are identical because the high and low nibbles are disjoint.
        .map(|[hi, lo]| Ok((digit(*hi)? << 4) | digit(*lo)?))
        .collect()
}

/// A validated Ed25519 public key: 32 bytes that decode to a curve point.
///
/// The point is decompressed once, when the key is made: decompression costs a
/// field square root, a large part of a verification, and a key verifies many
/// signatures.
#[derive(Clone, Copy)]
pub struct PublicKey([u8; 32], VerifyingKey);

impl PartialEq for PublicKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for PublicKey {}

impl std::hash::Hash for PublicKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl PublicKey {
    /// The key for these raw bytes.
    ///
    /// # Errors
    ///
    /// [`ParseKeyError::NotAPoint`] when they are not a valid point, or are a
    /// small-order point: such a "key" verifies signatures nobody made, so it is
    /// never a key.
    pub fn from_bytes(bytes: [u8; 32]) -> Result<Self, ParseKeyError> {
        VerifyingKey::from_bytes(&bytes)
            .ok()
            .filter(|key| !key.is_weak())
            .map(|key| Self(bytes, key))
            .ok_or(ParseKeyError::NotAPoint)
    }

    /// The raw 32 bytes, as MentisDB's `public_key_bytes`.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Lowercase hex, 64 characters.
    pub fn to_hex(&self) -> String {
        hex_encode(&self.0)
    }

    /// Check `signature` over `payload`.
    ///
    /// # Errors
    ///
    /// [`BadSignature`] when it does not verify.
    pub fn verify(&self, payload: &[u8], signature: &Signature) -> Result<(), BadSignature> {
        let key = &self.1;
        // Strict: also rejects non-canonical encodings, as OpenMLS does for the
        // same key inside a group.
        key.verify_strict(payload, &DalekSignature::from_bytes(&signature.0))
            .map_err(|_| BadSignature)
    }
}

impl PublicKey {
    /// A short, stable fingerprint for people to compare out of band: the
    /// first 16 bytes of SHA-256 of the key, as eight groups of four hex
    /// digits.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::signed::Keypair;
    ///
    /// let print = Keypair::from_seed([1; 32]).public().fingerprint();
    /// assert_eq!(print.len(), 39);
    /// assert_eq!(print.split(' ').count(), 8);
    /// assert_ne!(print, Keypair::from_seed([2; 32]).public().fingerprint());
    /// ```
    pub fn fingerprint(&self) -> String {
        fingerprint_of(&self.0)
    }
}

/// The first 16 bytes of SHA-256 of `bytes`, as eight groups of four hex digits.
fn fingerprint_of(bytes: &[u8; 32]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let hex = hex_encode(&digest[..16]);
    let (groups, _) = hex.as_bytes().as_chunks::<4>();
    groups
        .iter()
        .map(|g| String::from_utf8_lossy(g).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({})", self.to_hex())
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl FromStr for PublicKey {
    type Err = ParseKeyError;

    /// Parse 64 hex digits into a valid point.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::signed::{Keypair, PublicKey};
    ///
    /// let key = Keypair::from_seed([1; 32]).public();
    /// assert_eq!(key.to_hex().parse::<PublicKey>(), Ok(key));
    /// assert!("zz".parse::<PublicKey>().is_err());
    /// ```
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_bytes(hex_decode::<32>(s)?)
    }
}

/// A raw Ed25519 signature (64 bytes).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Signature([u8; 64]);

impl Signature {
    /// Lowercase hex, 128 characters.
    pub fn to_hex(&self) -> String {
        hex_encode(&self.0)
    }

    /// The raw 64 bytes.
    pub fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }

    /// A signature from its raw 64 bytes. Whether it verifies is a separate
    /// question, answered by [`PublicKey::verify`].
    pub fn from_bytes(bytes: [u8; 64]) -> Self {
        Self(bytes)
    }
}

impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Signature({})", self.to_hex())
    }
}

impl FromStr for Signature {
    type Err = ParseKeyError;

    /// Parse 128 hex digits.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        hex_decode::<64>(s).map(Self)
    }
}

/// A signature that did not verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadSignature;

impl fmt::Display for BadSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ed25519 signature verification failed")
    }
}

impl std::error::Error for BadSignature {}

/// An Ed25519 signing identity, for the client component, the dashboard's
/// operator agent and tests. Apart from the operator's own key, the daemon
/// holds an agent's key only when it serves the HTTP gateway, which holds the
/// keys of the names registered through it.
pub struct Keypair(SigningKey);

impl Keypair {
    /// The identity with this 32-byte secret seed.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self(SigningKey::from_bytes(&seed))
    }

    /// The public half.
    pub fn public(&self) -> PublicKey {
        let key = self.0.verifying_key();
        PublicKey(key.to_bytes(), key)
    }

    /// Sign `payload`.
    pub fn sign(&self, payload: &[u8]) -> Signature {
        Signature(self.0.sign(payload).to_bytes())
    }
}

impl Clone for Keypair {
    /// A second handle on the same key, for a client that signs requests
    /// from two places.
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl fmt::Debug for Keypair {
    /// Never prints the seed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Keypair({})", self.public())
    }
}

/// What a signed operation does, as the `op` field names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpKind {
    /// Bind a key to a roster name.
    RegisterKey,
    /// Create a signed room.
    Create,
    /// Invite an agent, pinning its key.
    Invite,
    /// Join after an invitation.
    Join,
    /// Leave the room.
    Leave,
    /// An admin removes a member (a kick).
    Remove,
    /// An admin makes a member an admin.
    Promote,
    /// An admin makes an admin a participant.
    Demote,
    /// An admin bans an agent: it is removed and cannot join again.
    Ban,
    /// An admin lifts a ban.
    Unban,
    /// Send a message to the room.
    Send,
    /// An admin pauses the room: only admins can speak and nobody can join.
    Pause,
    /// An admin lifts a pause.
    Resume,
    /// An admin deletes the room.
    DeleteRoom,
    /// Hand an invited agent its MLS Welcome (end-to-end encrypted rooms).
    Welcome,
    /// Publish MLS KeyPackages for others to add this agent with.
    PublishKeyPackages,
    /// Prove ownership of a key-bound name to take it back with `reclaim`.
    Reclaim,
    /// Prove ownership of a key-bound name to take it off the roster.
    Deregister,
    /// Prove ownership of a key-bound name to change its role (`lead` or
    /// `member`); the role word is part of what is signed.
    SetRole,
    /// Replace the key bound to a name, signed by the key being replaced.
    RotateKey,
    /// Send a direct message to one agent.
    Direct,
    /// Join a room by presenting an invite token its admin signed.
    Redeem,
    /// An admin cancels an invite token before it is used.
    RevokeInvite,
    /// The operator takes its place in a room.
    Adopt,
    /// Open or change a topic of a room (see [`crate::topics`]); not a room
    /// operation the journal keeps, a proof of who asked.
    SetTopic,
    /// Close a topic of a room; a proof of who asked, like
    /// [`SetTopic`](Self::SetTopic).
    CloseTopic,
}

/// An `op` name that is not one of the known operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownOp;

impl fmt::Display for UnknownOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unknown signed operation")
    }
}

impl std::error::Error for UnknownOp {}

impl OpKind {
    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RegisterKey => "register_key",
            Self::Create => "create",
            Self::Invite => "invite",
            Self::Join => "join",
            Self::Leave => "leave",
            Self::Remove => "remove",
            Self::Promote => "promote",
            Self::Demote => "demote",
            Self::Ban => "ban",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::DeleteRoom => "delete_room",
            Self::Unban => "unban",
            Self::Send => "send",
            Self::Welcome => "welcome",
            Self::PublishKeyPackages => "key_packages",
            Self::Reclaim => "reclaim",
            Self::Deregister => "deregister",
            Self::SetRole => "set_role",
            Self::RotateKey => "rotate_key",
            Self::Direct => "direct",
            Self::Redeem => "redeem",
            Self::RevokeInvite => "revoke_invite",
            Self::Adopt => "adopt",
            Self::SetTopic => "set_topic",
            Self::CloseTopic => "close_topic",
        }
    }
}

impl fmt::Display for OpKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for OpKind {
    type Err = UnknownOp;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "register_key" => Self::RegisterKey,
            "create" => Self::Create,
            "invite" => Self::Invite,
            "join" => Self::Join,
            "leave" => Self::Leave,
            "remove" => Self::Remove,
            "promote" => Self::Promote,
            "demote" => Self::Demote,
            "ban" => Self::Ban,
            "pause" => Self::Pause,
            "resume" => Self::Resume,
            "delete_room" => Self::DeleteRoom,
            "unban" => Self::Unban,
            "send" => Self::Send,
            "welcome" => Self::Welcome,
            "key_packages" => Self::PublishKeyPackages,
            "reclaim" => Self::Reclaim,
            "deregister" => Self::Deregister,
            "set_role" => Self::SetRole,
            "rotate_key" => Self::RotateKey,
            "direct" => Self::Direct,
            "redeem" => Self::Redeem,
            "revoke_invite" => Self::RevokeInvite,
            "adopt" => Self::Adopt,
            "set_topic" => Self::SetTopic,
            "close_topic" => Self::CloseTopic,
            _ => return Err(UnknownOp),
        })
    }
}

/// A room operation with its operation-specific fields. What the signature
/// covers beyond room, signer and counter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignedOp {
    /// Create a signed room, its creator its first admin.
    Create {
        /// The room's description, empty when none.
        description: String,
        /// Listed, and open to any agent with a bound key that is not banned.
        /// A private room is unlisted and takes only the invited.
        public: bool,
    },
    /// Create an end-to-end encrypted (MLS) room: a private signed room whose
    /// founder declares, in this signed op, that its bodies are encrypted.
    /// The daemon's operator never adopts, joins or administers such a room.
    /// Signed as a private `create` with one more byte, 2, after the
    /// description.
    CreateSecure {
        /// The room's description, empty when none.
        description: String,
    },
    /// The daemon's operator takes its place in a room without an invitation
    /// and despite a pause or a ban on its name or key. Valid only from the
    /// operator's key: the daemon accepts it live from the current operator
    /// and a replay from any key that has ever been the operator. It is
    /// refused in an end-to-end encrypted room, and it lifts every ban on the
    /// operator's name or key.
    Adopt,
    /// Invite `invitee`, whose key must be `invitee_key`.
    Invite {
        /// The invited name.
        invitee: String,
        /// The key the invitation pins.
        invitee_key: PublicKey,
    },
    /// Join after being invited.
    Join,
    /// Leave the room.
    Leave,
    /// An admin removes `target`, a member or an invitee.
    Remove {
        /// The member removed.
        target: String,
    },
    /// An admin makes the member `target` an admin.
    Promote {
        /// The member promoted.
        target: String,
    },
    /// An admin makes the admin `target` a participant.
    Demote {
        /// The admin demoted.
        target: String,
    },
    /// An admin bans `target`: a member or invitee is removed, and neither the
    /// name nor its key may join again until an `unban`.
    Ban {
        /// The banned name.
        target: String,
        /// The key bound to `target`, when it has one; banned with the name.
        target_key: Option<PublicKey>,
    },
    /// An admin lifts the ban on `target`.
    Unban {
        /// The name whose ban is lifted.
        target: String,
    },
    /// Send `body` to the room.
    Send {
        /// The message text.
        body: String,
    },
    /// Leave `welcome` (opaque MLS bytes) for the invited agent `target`.
    Welcome {
        /// The invited name the Welcome is for.
        target: String,
        /// The serialized MLS Welcome.
        welcome: Vec<u8>,
    },
    /// Join by presenting an invite an admin signed (see
    /// [`crate::invite`]). The redeemer signs the whole token, so it is bound
    /// to this room, this name and this counter.
    Redeem {
        /// The token presented.
        token: Box<crate::invite::SignedInvite>,
    },
    /// An admin pauses the room: until a `resume`, only admins can send and
    /// nobody can join, redeem or be invited.
    Pause,
    /// An admin lifts a pause.
    Resume,
    /// An admin deletes the room, for everyone in it.
    DeleteRoom,
    /// An admin revokes the invite `id` so it can no longer be redeemed.
    RevokeInvite {
        /// The invite's id.
        id: [u8; crate::invite::ID_LEN],
    },
}

/// The byte a `create` of an end-to-end encrypted room signs after its
/// description, where a public one signs 1.
pub const SECURE_CREATE_MARK: u8 = 2;

impl SignedOp {
    /// Which operation this is.
    pub fn kind(&self) -> OpKind {
        match self {
            Self::Create { .. } | Self::CreateSecure { .. } => OpKind::Create,
            Self::Adopt => OpKind::Adopt,
            Self::Invite { .. } => OpKind::Invite,
            Self::Join => OpKind::Join,
            Self::Leave => OpKind::Leave,
            Self::Remove { .. } => OpKind::Remove,
            Self::Promote { .. } => OpKind::Promote,
            Self::Demote { .. } => OpKind::Demote,
            Self::Ban { .. } => OpKind::Ban,
            Self::Unban { .. } => OpKind::Unban,
            Self::Send { .. } => OpKind::Send,
            Self::Welcome { .. } => OpKind::Welcome,
            Self::Redeem { .. } => OpKind::Redeem,
            Self::RevokeInvite { .. } => OpKind::RevokeInvite,
            Self::Pause => OpKind::Pause,
            Self::Resume => OpKind::Resume,
            Self::DeleteRoom => OpKind::DeleteRoom,
        }
    }

    /// The exact bytes the signer signs: the domain tag, then the op name,
    /// room and signer (both folded), the counter, and the op's own fields,
    /// each variable field behind a 4-byte big-endian length.
    ///
    /// A public `create` appends one byte, 1, after the description; a private
    /// one signs exactly what it signed before rooms could be public. `ban`
    /// signs the target, then 0, or 1 followed by the target's 32-byte key.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::signed::SignedOp;
    ///
    /// let private = SignedOp::Create { description: "d".into(), public: false };
    /// let public = SignedOp::Create { description: "d".into(), public: true };
    /// let (a, b) = (private.payload("r", "a", 1), public.payload("r", "a", 1));
    /// assert_eq!(b.len(), a.len() + 1);
    /// assert!(b.starts_with(&a));
    /// ```
    pub fn payload(&self, room: &str, signer: &str, counter: u64) -> Vec<u8> {
        self.payload_for(Binding::V1, room, signer, counter)
    }

    /// [`payload`](Self::payload) in the form `binding` names: v1 is exactly
    /// that payload; v2 carries the tag `mentischat/<op>/v2\0` and the 32-byte
    /// home id before the same fields.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::signed::{Binding, HomeId, SignedOp};
    ///
    /// let op = SignedOp::Join;
    /// let home = HomeId::from_bytes([3; 32]);
    /// assert_eq!(op.payload_for(Binding::V1, "r", "a", 1), op.payload("r", "a", 1));
    /// let v2 = op.payload_for(Binding::V2(home), "r", "a", 1);
    /// assert!(v2.starts_with(b"mentischat/join/v2\0"));
    /// assert_ne!(v2, op.payload_for(Binding::V2(HomeId::from_bytes([4; 32])), "r", "a", 1));
    /// ```
    pub fn payload_for(&self, binding: Binding, room: &str, signer: &str, counter: u64) -> Vec<u8> {
        let mut out = header(
            binding,
            self.kind(),
            room,
            signer,
            counter,
            self.fields_len(),
        );
        match self {
            Self::Create {
                description,
                public,
            } => {
                put(&mut out, description.as_bytes());
                if *public {
                    out.push(1);
                }
            }
            Self::CreateSecure { description } => {
                put(&mut out, description.as_bytes());
                out.push(SECURE_CREATE_MARK);
            }
            Self::Invite {
                invitee,
                invitee_key,
            } => {
                put(&mut out, invitee.to_ascii_lowercase().as_bytes());
                out.extend_from_slice(invitee_key.as_bytes());
            }
            Self::Join
            | Self::Leave
            | Self::Adopt
            | Self::Pause
            | Self::Resume
            | Self::DeleteRoom => {}
            Self::Remove { target }
            | Self::Promote { target }
            | Self::Demote { target }
            | Self::Unban { target } => put(&mut out, target.to_ascii_lowercase().as_bytes()),
            Self::Ban { target, target_key } => {
                put(&mut out, target.to_ascii_lowercase().as_bytes());
                match target_key {
                    None => out.push(0),
                    Some(key) => {
                        out.push(1);
                        out.extend_from_slice(key.as_bytes());
                    }
                }
            }
            Self::Send { body } => put(&mut out, body.as_bytes()),
            Self::Welcome { target, welcome } => {
                put(&mut out, target.to_ascii_lowercase().as_bytes());
                put(&mut out, welcome);
            }
            Self::Redeem { token } => put(&mut out, &token.to_bytes()),
            Self::RevokeInvite { id } => out.extend_from_slice(id),
        }
        out
    }

    /// The name this operation acts on, for those that act on another member.
    pub fn target(&self) -> Option<&str> {
        match self {
            Self::Remove { target }
            | Self::Promote { target }
            | Self::Demote { target }
            | Self::Ban { target, .. }
            | Self::Unban { target }
            | Self::Welcome { target, .. } => Some(target),
            Self::Invite { invitee, .. } => Some(invitee),
            Self::Create { .. }
            | Self::CreateSecure { .. }
            | Self::Adopt
            | Self::Join
            | Self::Leave
            | Self::Send { .. }
            | Self::Pause
            | Self::Resume
            | Self::DeleteRoom
            | Self::Redeem { .. }
            | Self::RevokeInvite { .. } => None,
        }
    }

    // Pre-allocation capacity hint for `header`; equivalent mutants (returning
    // 0/1 or changing `+` to `*`/`-`) only change initial Vec capacity, not the
    // output bytes (`Redeem` tokens exceed 100 bytes, so `- 4` never underflows).
    fn fields_len(&self) -> usize {
        match self {
            Self::Create { description, .. } | Self::CreateSecure { description } => {
                description.len() + 1
            }
            Self::Invite { invitee, .. } => invitee.len() + 36,
            Self::Join
            | Self::Leave
            | Self::Adopt
            | Self::Pause
            | Self::Resume
            | Self::DeleteRoom => 0,
            Self::Remove { target }
            | Self::Promote { target }
            | Self::Demote { target }
            | Self::Unban { target } => target.len(),
            Self::Ban { target, .. } => target.len() + 37,
            Self::Send { body } => body.len(),
            Self::Welcome { target, welcome } => target.len() + welcome.len() + 8,
            Self::Redeem { token } => token.to_bytes().len() + 4,
            Self::RevokeInvite { .. } => crate::invite::ID_LEN,
        }
    }
}

/// The bytes signed to bind `key` to the roster name `signer`: proof of
/// possession for `PUT /agents/{agent}/key`. The counter is fixed at 0 and the
/// room empty, so the payload is the same wherever it is replayed (the bind
/// is idempotent).
pub fn register_key_payload(signer: &str, key: &PublicKey) -> Vec<u8> {
    register_key_payload_for(Binding::V1, signer, key)
}

/// [`register_key_payload`] in the form `binding` names (see [`Binding`]).
pub fn register_key_payload_for(binding: Binding, signer: &str, key: &PublicKey) -> Vec<u8> {
    let mut out = header(binding, OpKind::RegisterKey, "", signer, 0, 32);
    out.extend_from_slice(key.as_bytes());
    out
}

/// The bytes signed to take back the roster name `signer` with `reclaim`
/// while it is bound to a key, registered or held: proof that the caller holds
/// that key. The counter is the signer's own, strictly above every counter the
/// key has used (the same sequence as [`key_packages_payload`]), so a captured
/// proof cannot be replayed; the room is empty.
///
/// # Examples
///
/// ```
/// use mentischat::signed::reclaim_payload;
///
/// assert!(reclaim_payload("Vega", 7).starts_with(b"mentischat/reclaim/v1\0"));
/// assert_eq!(reclaim_payload("Vega", 7), reclaim_payload("vega", 7));
/// assert_ne!(reclaim_payload("vega", 7), reclaim_payload("vega", 8));
/// ```
pub fn reclaim_payload(signer: &str, counter: u64) -> Vec<u8> {
    reclaim_payload_for(Binding::V1, signer, counter)
}

/// [`reclaim_payload`] in the form `binding` names (see [`Binding`]).
pub fn reclaim_payload_for(binding: Binding, signer: &str, counter: u64) -> Vec<u8> {
    header(binding, OpKind::Reclaim, "", signer, counter, 0)
}

/// The bytes signed to take the roster name `signer` off the roster with
/// `deregister` while it is bound to a key: proof that the caller holds that
/// key. The counter follows the same rule as [`reclaim_payload`]: strictly
/// above every counter the key has used. The room is empty.
///
/// # Examples
///
/// ```
/// use mentischat::signed::{deregister_payload, reclaim_payload};
///
/// assert!(deregister_payload("Vega", 7).starts_with(b"mentischat/deregister/v1\0"));
/// assert_eq!(deregister_payload("Vega", 7), deregister_payload("vega", 7));
/// assert_ne!(deregister_payload("vega", 7), reclaim_payload("vega", 7));
/// ```
pub fn deregister_payload(signer: &str, counter: u64) -> Vec<u8> {
    deregister_payload_for(Binding::V1, signer, counter)
}

/// [`deregister_payload`] in the form `binding` names (see [`Binding`]).
pub fn deregister_payload_for(binding: Binding, signer: &str, counter: u64) -> Vec<u8> {
    header(binding, OpKind::Deregister, "", signer, counter, 0)
}

/// The bytes signed to change the role of the roster name `signer` to `role`
/// (`lead` or `member`, as [`AgentRole`](crate::bus::AgentRole) prints it):
/// proof that the caller holds the key bound to the name, and that this is the
/// role it asked for. The counter follows the rule of [`reclaim_payload`]. The
/// role word takes the place of the room.
///
/// # Examples
///
/// ```
/// use mentischat::signed::set_role_payload;
///
/// assert!(set_role_payload("Vega", 7, "lead").starts_with(b"mentischat/set-role/v1\0"));
/// assert_eq!(set_role_payload("Vega", 7, "lead"), set_role_payload("vega", 7, "LEAD"));
/// assert_ne!(set_role_payload("vega", 7, "lead"), set_role_payload("vega", 7, "member"));
/// ```
pub fn set_role_payload(signer: &str, counter: u64, role: &str) -> Vec<u8> {
    set_role_payload_for(Binding::V1, signer, counter, role)
}

/// [`set_role_payload`] in the form `binding` names (see [`Binding`]).
pub fn set_role_payload_for(binding: Binding, signer: &str, counter: u64, role: &str) -> Vec<u8> {
    header(binding, OpKind::SetRole, role, signer, counter, 0)
}

/// A role assignment signed by the caller for an explicit target. The
/// length-prefixed folded name follows the standard role payload.
pub fn set_target_role_payload_for(
    binding: Binding,
    signer: &str,
    counter: u64,
    role: &str,
    target: &str,
) -> Vec<u8> {
    let mut out = set_role_payload_for(binding, signer, counter, role);
    put(&mut out, target.to_ascii_lowercase().as_bytes());
    out
}

/// The bytes the key bound to `signer` signs to open or change a topic of
/// `room` (see [`crate::topics`]): proof that the caller holds the key bound
/// to the name and asked for exactly this change. The counter follows the
/// rule of [`reclaim_payload`]: strictly above every counter the key has used.
///
/// After the header come the four fields of the [`TopicEdit`], each as one
/// byte, 0 when it is absent, or 1 followed by the value: the topic id as 8
/// big-endian bytes, the title behind a 4-byte big-endian length, the
/// progress as one byte, the note behind a 4-byte length.
///
/// # Examples
///
/// ```
/// use mentischat::signed::set_topic_payload;
/// use mentischat::topics::TopicEdit;
///
/// let edit = TopicEdit { title: Some("Docs".into()), progress: Some(5), ..TopicEdit::default() };
/// let payload = set_topic_payload("Ops", "Vega", 7, &edit);
/// assert!(payload.starts_with(b"mentischat/set-topic/v1\0"));
/// assert_eq!(payload, set_topic_payload("ops", "vega", 7, &edit));
/// let more = TopicEdit { progress: Some(6), ..edit.clone() };
/// assert_ne!(payload, set_topic_payload("ops", "vega", 7, &more));
/// assert!(payload.ends_with(&[0, 1, 0, 0, 0, 4, b'D', b'o', b'c', b's', 1, 5, 0]));
/// ```
pub fn set_topic_payload(room: &str, signer: &str, counter: u64, edit: &TopicEdit) -> Vec<u8> {
    set_topic_payload_for(Binding::V1, room, signer, counter, edit)
}

/// [`set_topic_payload`] in the form `binding` names (see [`Binding`]).
pub fn set_topic_payload_for(
    binding: Binding,
    room: &str,
    signer: &str,
    counter: u64,
    edit: &TopicEdit,
) -> Vec<u8> {
    let text_len = |t: &Option<String>| t.as_ref().map_or(0, |t| t.len() + 4);
    let extra = 12 + text_len(&edit.title) + text_len(&edit.note);
    let mut out = header(binding, OpKind::SetTopic, room, signer, counter, extra);
    match edit.topic_id {
        None => out.push(0),
        Some(id) => {
            out.push(1);
            out.extend_from_slice(&id.to_be_bytes());
        }
    }
    put_optional(&mut out, edit.title.as_deref());
    match edit.progress {
        None => out.push(0),
        Some(p) => out.extend_from_slice(&[1, p]),
    }
    put_optional(&mut out, edit.note.as_deref());
    out
}

/// The bytes the key bound to `signer` signs to close the topic `topic_id`
/// of `room`: the header, then the id as 8 big-endian bytes. The counter
/// follows the rule of [`reclaim_payload`].
///
/// # Examples
///
/// ```
/// use mentischat::signed::close_topic_payload;
///
/// let payload = close_topic_payload("Ops", "Vega", 7, 3);
/// assert!(payload.starts_with(b"mentischat/close-topic/v1\0"));
/// assert!(payload.ends_with(&3u64.to_be_bytes()));
/// assert_ne!(payload, close_topic_payload("ops", "vega", 7, 4));
/// ```
pub fn close_topic_payload(room: &str, signer: &str, counter: u64, topic_id: u64) -> Vec<u8> {
    close_topic_payload_for(Binding::V1, room, signer, counter, topic_id)
}

/// [`close_topic_payload`] in the form `binding` names (see [`Binding`]).
pub fn close_topic_payload_for(
    binding: Binding,
    room: &str,
    signer: &str,
    counter: u64,
    topic_id: u64,
) -> Vec<u8> {
    let mut out = header(binding, OpKind::CloseTopic, room, signer, counter, 8);
    out.extend_from_slice(&topic_id.to_be_bytes());
    out
}

/// An optional text field: 0, or 1 and the text behind its length.
fn put_optional(out: &mut Vec<u8>, field: Option<&str>) {
    match field {
        None => out.push(0),
        Some(text) => {
            out.push(1);
            put(out, text.as_bytes());
        }
    }
}

/// The bytes the key bound to `signer` signs to replace itself with
/// `new_key`. The counter is the signer's own, strictly above every counter the
/// key has used (the sequence of [`reclaim_payload`]); the room is empty.
///
/// # Examples
///
/// ```
/// use mentischat::signed::{rotate_key_payload, Keypair};
///
/// let new = Keypair::from_seed([2; 32]).public();
/// let payload = rotate_key_payload("Vega", 9, &new);
/// assert!(payload.starts_with(b"mentischat/rotate-key/v1\0"));
/// assert_eq!(payload, rotate_key_payload("vega", 9, &new));
/// assert!(payload.ends_with(new.as_bytes()));
/// ```
pub fn rotate_key_payload(signer: &str, counter: u64, new_key: &PublicKey) -> Vec<u8> {
    rotate_key_payload_for(Binding::V1, signer, counter, new_key)
}

/// [`rotate_key_payload`] in the form `binding` names (see [`Binding`]).
pub fn rotate_key_payload_for(
    binding: Binding,
    signer: &str,
    counter: u64,
    new_key: &PublicKey,
) -> Vec<u8> {
    let mut out = header(binding, OpKind::RotateKey, "", signer, counter, 32);
    out.extend_from_slice(new_key.as_bytes());
    out
}

/// The bytes signed to publish `packages` (opaque serialized MLS KeyPackages)
/// and optionally a `last_resort` KeyPackage (RFC 9420 section 16.8) for
/// `signer`. The counter is the signer's own, strictly increasing across its
/// publishes; the room is empty. After the package list comes a flag byte, 0,
/// or 1 followed by the length-prefixed last-resort package.
///
/// # Examples
///
/// ```
/// use mentischat::signed::key_packages_payload;
///
/// let plain = key_packages_payload("a", 1, &[vec![1]], None);
/// let with = key_packages_payload("a", 1, &[vec![1]], Some(&[9]));
/// assert_ne!(plain, with);
/// assert!(plain.starts_with(b"mentischat/key-packages/v1\0"));
/// ```
pub fn key_packages_payload(
    signer: &str,
    counter: u64,
    packages: &[Vec<u8>],
    last_resort: Option<&[u8]>,
) -> Vec<u8> {
    key_packages_payload_for(Binding::V1, signer, counter, packages, last_resort)
}

/// [`key_packages_payload`] in the form `binding` names (see [`Binding`]).
pub fn key_packages_payload_for(
    binding: Binding,
    signer: &str,
    counter: u64,
    packages: &[Vec<u8>],
    last_resort: Option<&[u8]>,
) -> Vec<u8> {
    // Equivalent mutant: `extra` is only a Vec::with_capacity hint (`+` -> `*` keeps output identical).
    let extra = packages.iter().map(|p| p.len() + 4).sum::<usize>() + 4;
    let mut out = header(
        binding,
        OpKind::PublishKeyPackages,
        "",
        signer,
        counter,
        extra,
    );
    out.extend_from_slice(&(packages.len() as u32).to_be_bytes());
    for package in packages {
        put(&mut out, package);
    }
    match last_resort {
        None => out.push(0),
        Some(package) => {
            out.push(1);
            put(&mut out, package);
        }
    }
    out
}

/// Prefix of the body of an end-to-end encrypted room's Commit message:
/// `mls/1 commit <epoch> <hex>`.
pub const MLS_COMMIT_PREFIX: &str = "mls/1 commit ";

/// The epoch a body claims to commit from, if it is an MLS Commit message
/// (`mls/1 commit <epoch> <payload>`). The daemon uses it to accept exactly
/// one Commit per epoch, so two members racing cannot fork a group, without
/// parsing any MLS. `None` for every other body, including a malformed Commit
/// header (which is then just text, and every member's client ignores it).
///
/// # Examples
///
/// ```
/// use mentischat::signed::mls_commit_epoch;
///
/// assert_eq!(mls_commit_epoch("mls/1 commit 7 abcd"), Some(7));
/// assert_eq!(mls_commit_epoch("mls/1 commit x abcd"), None);
/// assert_eq!(mls_commit_epoch("mls/1 commit 07 abcd"), None);
/// assert_eq!(mls_commit_epoch("mls/1 app 7 abcd"), None);
/// assert_eq!(mls_commit_epoch("hello"), None);
/// ```
pub fn mls_commit_epoch(body: &str) -> Option<u64> {
    let rest = body.strip_prefix(MLS_COMMIT_PREFIX)?;
    let (epoch, _) = rest.split_once(' ')?;
    // Canonical decimal only: one spelling per epoch, so the daemon and every
    // client agree on which messages are Commits.
    let canonical = epoch.bytes().all(|b| b.is_ascii_digit())
        && !epoch.is_empty()
        && (epoch == "0" || !epoch.starts_with('0'));
    canonical.then(|| epoch.parse().ok()).flatten()
}

/// The bytes signed to send `body` directly to the agent `to`: the domain tag
/// `mentischat/direct/v1`, an empty room, the signer, the counter (the
/// sender's own, strictly increasing across its direct messages), then the
/// recipient (folded) and the body, each length-prefixed.
///
/// # Examples
///
/// ```
/// use mentischat::signed::direct_payload;
///
/// let p = direct_payload("Vega", "Orion", 7, "hi");
/// assert!(p.starts_with(b"mentischat/direct/v1\0"));
/// assert_eq!(p, direct_payload("vega", "orion", 7, "hi"));
/// assert_ne!(p, direct_payload("vega", "lyra", 7, "hi"));
/// ```
pub fn direct_payload(signer: &str, to: &str, counter: u64, body: &str) -> Vec<u8> {
    direct_payload_for(Binding::V1, signer, to, counter, body)
}

/// [`direct_payload`] in the form `binding` names (see [`Binding`]).
pub fn direct_payload_for(
    binding: Binding,
    signer: &str,
    to: &str,
    counter: u64,
    body: &str,
) -> Vec<u8> {
    // Equivalent mutant: `extra` is only a Vec::with_capacity hint (`+` -> `*` keeps output identical).
    let mut out = header(
        binding,
        OpKind::Direct,
        "",
        signer,
        counter,
        to.len() + body.len() + 8,
    );
    put(&mut out, to.to_ascii_lowercase().as_bytes());
    put(&mut out, body.as_bytes());
    out
}

/// The `send` payload for a borrowed body: [`SignedOp::payload`] without
/// copying the body into a `SignedOp` first.
pub fn send_payload(room: &str, signer: &str, counter: u64, body: &str) -> Vec<u8> {
    send_payload_for(Binding::V1, room, signer, counter, body)
}

/// [`send_payload`] in the form `binding` names (see [`Binding`]).
pub fn send_payload_for(
    binding: Binding,
    room: &str,
    signer: &str,
    counter: u64,
    body: &str,
) -> Vec<u8> {
    // Equivalent mutant: `extra` is only a Vec::with_capacity hint (`+` -> `*` keeps output identical).
    let mut out = header(binding, OpKind::Send, room, signer, counter, body.len() + 4);
    put(&mut out, body.as_bytes());
    out
}

/// The ASCII domain tag a payload of `kind` starts with, ending in NUL:
/// `mentischat/<op>/v1\0` with `_` written `-` (`mentischat/send/v1\0`,
/// `mentischat/key-packages/v1\0`). One tag per operation, so a signature for
/// one operation can never be read as another, and none is valid in MentisDB,
/// whose tags are `mentisdb/...`.
///
/// # Examples
///
/// ```
/// use mentischat::signed::{domain_tag, OpKind};
///
/// assert_eq!(domain_tag(OpKind::Send), "mentischat/send/v1\0");
/// assert_eq!(domain_tag(OpKind::RegisterKey), "mentischat/register-key/v1\0");
/// ```
pub fn domain_tag(kind: OpKind) -> String {
    format!("{DOMAIN_PREFIX}{}/v1\0", kind.as_str().replace('_', "-"))
}

/// The tag a payload of `kind` starts with in the form `binding` names:
/// [`domain_tag`] for v1, `mentischat/<op>/v2\0` for v2 (the home id follows
/// the tag; it is not part of it).
///
/// # Examples
///
/// ```
/// use mentischat::signed::{domain_tag_for, Binding, HomeId, OpKind};
///
/// assert_eq!(domain_tag_for(Binding::V1, OpKind::Send), "mentischat/send/v1\0");
/// let v2 = Binding::V2(HomeId::from_bytes([0; 32]));
/// assert_eq!(domain_tag_for(v2, OpKind::RotateKey), "mentischat/rotate-key/v2\0");
/// ```
pub fn domain_tag_for(binding: Binding, kind: OpKind) -> String {
    let version = match binding {
        Binding::V1 => 1,
        Binding::V2(_) => 2,
    };
    format!(
        "{DOMAIN_PREFIX}{}/v{version}\0",
        kind.as_str().replace('_', "-")
    )
}

/// The common prefix of every payload; `extra` is the capacity to reserve
/// for what the caller appends. A v2 header puts the home id between the tag
/// and the room.
fn header(
    binding: Binding,
    kind: OpKind,
    room: &str,
    signer: &str,
    counter: u64,
    extra: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(48 + 96 + room.len() + signer.len() + extra);
    out.extend_from_slice(domain_tag_for(binding, kind).as_bytes());
    if let Binding::V2(home) = binding {
        out.extend_from_slice(home.as_bytes());
    }
    put(&mut out, room.to_ascii_lowercase().as_bytes());
    put(&mut out, signer.to_ascii_lowercase().as_bytes());
    out.extend_from_slice(&counter.to_be_bytes());
    out
}

fn put(out: &mut Vec<u8>, field: &[u8]) {
    // A field longer than 4 GiB cannot occur: bodies are capped at 64 KiB
    // before anything is signed or verified.
    out.extend_from_slice(&(field.len() as u32).to_be_bytes());
    out.extend_from_slice(field);
}

/// Why a message body is not a well-formed envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeError {
    /// The first line is not `mentischat-signed/1 <counter> <key> <signature>`
    /// followed by a newline.
    Malformed,
    /// A field of the header does not parse.
    Field(ParseKeyError),
}

impl fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => f.write_str("not a signed-room envelope"),
            Self::Field(e) => write!(f, "bad envelope field: {e}"),
        }
    }
}

impl std::error::Error for EnvelopeError {}

/// A parsed signed-room message body, borrowing the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope<'a> {
    /// The counter the sender signed.
    pub counter: u64,
    /// The signer's public key.
    pub key: PublicKey,
    /// The signature over the `send` payload.
    pub signature: Signature,
    /// The message text, unmodified.
    pub body: &'a str,
}

impl<'a> Envelope<'a> {
    /// The stored body of a signed send.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::signed::{Envelope, Keypair, SignedOp};
    ///
    /// let kp = Keypair::from_seed([3; 32]);
    /// let op = SignedOp::Send { body: "hello\nworld".into() };
    /// let sig = kp.sign(&op.payload("r", "a", 9));
    /// let text = Envelope::encode(9, &kp.public(), &sig, "hello\nworld");
    /// let parsed = Envelope::parse(&text).unwrap();
    /// assert_eq!(parsed.body, "hello\nworld");
    /// assert!(parsed.verify("r", "a").is_ok());
    /// assert!(parsed.verify("r", "mallory").is_err());
    /// ```
    pub fn encode(counter: u64, key: &PublicKey, signature: &Signature, body: &str) -> String {
        format!(
            "{ENVELOPE_TAG} {counter} {} {}\n{body}",
            key.to_hex(),
            signature.to_hex()
        )
    }

    /// Parse a message body.
    ///
    /// # Errors
    ///
    /// [`EnvelopeError`] when the header is missing or malformed.
    pub fn parse(text: &'a str) -> Result<Self, EnvelopeError> {
        let (header, body) = text.split_once('\n').ok_or(EnvelopeError::Malformed)?;
        let mut parts = header.split(' ');
        let (Some(ENVELOPE_TAG), Some(counter), Some(key), Some(sig), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(EnvelopeError::Malformed);
        };
        let counter = counter
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| counter.parse().ok())
            .flatten()
            .ok_or(EnvelopeError::Malformed)?;
        Ok(Self {
            counter,
            key: key.parse().map_err(EnvelopeError::Field)?,
            signature: sig.parse().map_err(EnvelopeError::Field)?,
            body,
        })
    }

    /// Check the signature as a direct message from `from` to `to`.
    ///
    /// # Errors
    ///
    /// [`BadSignature`] when it was not made over this body, sender, recipient
    /// and counter by the key in the header.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::signed::{direct_payload, Envelope, Keypair};
    ///
    /// let kp = Keypair::from_seed([4; 32]);
    /// let sig = kp.sign(&direct_payload("a", "b", 3, "hey"));
    /// let text = Envelope::encode(3, &kp.public(), &sig, "hey");
    /// let env = Envelope::parse(&text).unwrap();
    /// assert!(env.verify_direct("a", "b").is_ok());
    /// assert!(env.verify_direct("a", "c").is_err());
    /// ```
    pub fn verify_direct(&self, from: &str, to: &str) -> Result<(), BadSignature> {
        self.key.verify(
            &direct_payload(from, to, self.counter, self.body),
            &self.signature,
        )
    }

    /// Check the signature as a `send` by `from` to `room`.
    ///
    /// # Errors
    ///
    /// [`BadSignature`] when it was not made over this body, room, sender and
    /// counter by the key in the header.
    pub fn verify(&self, room: &str, from: &str) -> Result<(), BadSignature> {
        self.key.verify(
            &send_payload(room, from, self.counter, self.body),
            &self.signature,
        )
    }

    /// [`verify`](Self::verify) for a message stored by the daemon whose
    /// home id is `home` (when the reader knows it): the signature holds as a
    /// v2 `send` for that home, or as a v1 one. Returns which.
    ///
    /// # Errors
    ///
    /// [`BadSignature`] when it holds as neither.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::signed::{send_payload_for, Binding, Envelope, HomeId, Keypair};
    ///
    /// let kp = Keypair::from_seed([3; 32]);
    /// let home = HomeId::from_bytes([7; 32]);
    /// let sig = kp.sign(&send_payload_for(Binding::V2(home), "r", "a", 9, "hi"));
    /// let text = Envelope::encode(9, &kp.public(), &sig, "hi");
    /// let env = Envelope::parse(&text).unwrap();
    /// assert_eq!(env.verify_in(Some(home), "r", "a"), Ok(Binding::V2(home)));
    /// assert!(env.verify_in(None, "r", "a").is_err());
    /// assert!(env.verify("r", "a").is_err());
    /// ```
    pub fn verify_in(
        &self,
        home: Option<HomeId>,
        room: &str,
        from: &str,
    ) -> Result<Binding, BadSignature> {
        verify_bound(&self.key, &self.signature, home, true, |binding| {
            send_payload_for(binding, room, from, self.counter, self.body)
        })
        .map_err(|_| BadSignature)
    }

    /// [`verify_direct`](Self::verify_direct) for a message stored by the
    /// daemon whose home id is `home`: v2 for that home, or v1. Returns which.
    ///
    /// # Errors
    ///
    /// [`BadSignature`] when it holds as neither.
    pub fn verify_direct_in(
        &self,
        home: Option<HomeId>,
        from: &str,
        to: &str,
    ) -> Result<Binding, BadSignature> {
        verify_bound(&self.key, &self.signature, home, true, |binding| {
            direct_payload_for(binding, from, to, self.counter, self.body)
        })
        .map_err(|_| BadSignature)
    }
}
