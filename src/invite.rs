//! Invites: a token an admin signs once and anyone entitled to it can redeem
//! to join a private room.
//!
//! An invite is a consumable credential. It names the room, the admin who
//! issued it and that admin's key, a random 16-byte id, optionally the one
//! key allowed to redeem it, and optionally an expiry. The issuer signs all
//! of that, so the daemon needs to remember nothing at issue time: the token
//! carries its own proof, and the daemon checks it when it is redeemed.
//!
//! - **Bearer** (no audience): whoever presents it first gets in.
//! - **Key-bound** (an audience key): only the holder of that key can redeem
//!   it; anyone else who copies the token gets nothing.
//! - **Expiring** (`expires_ms`, Unix milliseconds): refused after that time.
//!
//! Redeeming is a signed room operation (see
//! [`SignedOp::Redeem`](crate::signed::SignedOp::Redeem)): the redeemer signs
//! the token together with the room and its own counter, so a token that
//! leaks in transit cannot be replayed under another name, and the daemon
//! marks its id spent so it works once.
//!
//! The text form is `mci1.` followed by the base64url (no padding) of the
//! binary token, safe to paste anywhere.
//!
//! A **v2** invite (`mci2.`, binary version 2) also carries the [`HomeId`] of
//! the daemon it is for, inside the issuer's signature (domain
//! `mentischat-invite/v2\0`). A client that redeems it pins that home id for
//! the server from the invite itself, not on first use, and the daemon refuses
//! an invite made for another home. `mci1.` tokens are still accepted.

use std::fmt;
use std::str::FromStr;

use crate::signed::{HomeId, Keypair, PublicKey, Signature};

/// The prefix of the text form.
pub const TOKEN_PREFIX: &str = "mci1.";
/// The prefix of the text form of a v2 invite, which names a home.
pub const TOKEN_PREFIX_V2: &str = "mci2.";
/// Bytes of an invite id.
pub const ID_LEN: usize = 16;
/// The version byte of the binary form.
const VERSION: u8 = 1;
/// Domain tag of the issuer's signature, so it is valid for nothing else.
const DOMAIN: &[u8] = b"mentischat-invite/v1\0";
/// The issuer's domain tag for a v2 invite.
const DOMAIN_V2: &[u8] = b"mentischat-invite/v2\0";
/// The version byte of the binary v2 form.
const VERSION_V2: u8 = 2;
/// The longest room or issuer name (a name is at most 63 characters).
const MAX_NAME: usize = 63;

/// Why a token is not usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteError {
    /// The text is not a well-formed token.
    Malformed,
    /// The issuer's signature does not verify.
    BadSignature,
    /// The token's expiry has passed.
    Expired,
    /// The token is bound to a different key.
    WrongKey,
}

impl fmt::Display for InviteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "not a well-formed invite",
            Self::BadSignature => "the invite's signature does not verify",
            Self::Expired => "the invite has expired",
            Self::WrongKey => "the invite is for another key",
        })
    }
}

impl std::error::Error for InviteError {}

/// What an admin vouches for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    /// The room the invite admits to, as written (compared folded).
    pub room: String,
    /// The admin who issued it.
    pub issuer: String,
    /// The issuer's key; the signature is checked against it.
    pub issuer_key: PublicKey,
    /// Random, unique per invite: what the daemon marks spent.
    pub id: [u8; ID_LEN],
    /// The only key that may redeem it, or anyone when `None`.
    pub audience: Option<PublicKey>,
    /// Unix milliseconds after which it is refused, or never when `None`.
    pub expires_ms: Option<u64>,
    /// The daemon the invite is for (a v2 invite), or `None` for a v1 one.
    pub home: Option<HomeId>,
}

/// An [`Invite`] with its issuer's signature: the token itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedInvite {
    /// The signed claims.
    pub invite: Invite,
    /// The issuer's signature over [`Invite::payload`].
    pub signature: Signature,
}

fn put_name(out: &mut Vec<u8>, name: &str) {
    out.push(name.len() as u8);
    out.extend_from_slice(name.as_bytes());
}

impl Invite {
    /// The claims in binary, without the signature: version, room, issuer,
    /// issuer key, id, audience (a flag then the key), expiry (0 for none).
    fn encode_claims(&self) -> Vec<u8> {
        let mut out =
            Vec::with_capacity(1 + 2 + self.room.len() + self.issuer.len() + 32 + 16 + 33 + 8);
        match &self.home {
            None => out.push(VERSION),
            Some(home) => {
                out.push(VERSION_V2);
                out.extend_from_slice(home.as_bytes());
            }
        }
        put_name(&mut out, &self.room);
        put_name(&mut out, &self.issuer);
        out.extend_from_slice(self.issuer_key.as_bytes());
        out.extend_from_slice(&self.id);
        match &self.audience {
            None => out.push(0),
            Some(key) => {
                out.push(1);
                out.extend_from_slice(key.as_bytes());
            }
        }
        out.extend_from_slice(&self.expires_ms.unwrap_or(0).to_be_bytes());
        out
    }

    /// The bytes the issuer signs: the domain tag, then the claims, with the
    /// room and issuer names folded so case never matters.
    pub fn payload(&self) -> Vec<u8> {
        let folded = Self {
            room: self.room.to_ascii_lowercase(),
            issuer: self.issuer.to_ascii_lowercase(),
            ..self.clone()
        };
        let mut out = if self.home.is_some() {
            DOMAIN_V2
        } else {
            DOMAIN
        }
        .to_vec();
        out.extend_from_slice(&folded.encode_claims());
        out
    }

    /// Sign these claims as the issuer.
    pub fn sign(self, keys: &Keypair) -> SignedInvite {
        let signature = keys.sign(&self.payload());
        SignedInvite {
            invite: self,
            signature,
        }
    }
}

impl SignedInvite {
    /// Check the issuer's signature, that the invite has not expired at
    /// `now_ms`, and that `redeemer` may use it.
    ///
    /// # Errors
    ///
    /// [`InviteError::BadSignature`], [`InviteError::Expired`] or
    /// [`InviteError::WrongKey`], in that order.
    pub fn check(&self, now_ms: u64, redeemer: &PublicKey) -> Result<(), InviteError> {
        self.verify()?;
        if self.invite.expires_ms.is_some_and(|at| now_ms >= at) {
            return Err(InviteError::Expired);
        }
        match &self.invite.audience {
            Some(only) if only != redeemer => Err(InviteError::WrongKey),
            _ => Ok(()),
        }
    }

    /// Check only the issuer's signature: all a journal replay needs, since
    /// an accepted redemption was already in time and for the right key.
    ///
    /// # Errors
    ///
    /// [`InviteError::BadSignature`].
    pub fn verify(&self) -> Result<(), InviteError> {
        self.invite
            .issuer_key
            .verify(&self.invite.payload(), &self.signature)
            .map_err(|_| InviteError::BadSignature)
    }

    /// The binary token: the claims, then the 64-byte signature.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.invite.encode_claims();
        out.extend_from_slice(self.signature.as_bytes());
        out
    }

    /// Parse the binary token. Names are kept as written.
    ///
    /// # Errors
    ///
    /// [`InviteError::Malformed`] for a wrong version, a short or long
    /// buffer, a bad name or key.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, InviteError> {
        let mut r = Reader(bytes);
        let home = match r.take(1)? {
            [VERSION] => None,
            [VERSION_V2] => Some(HomeId::from_bytes(r.array::<32>()?)),
            _ => return Err(InviteError::Malformed),
        };
        let room = r.name()?;
        let issuer = r.name()?;
        let issuer_key = r.key()?;
        let id = r.array::<ID_LEN>()?;
        let audience = match r.take(1)? {
            [0] => None,
            [1] => Some(r.key()?),
            _ => return Err(InviteError::Malformed),
        };
        let expires = u64::from_be_bytes(r.array::<8>()?);
        let signature = Signature::from_bytes(r.array::<64>()?);
        if !r.0.is_empty() {
            return Err(InviteError::Malformed);
        }
        Ok(Self {
            invite: Invite {
                room,
                issuer,
                issuer_key,
                id,
                audience,
                expires_ms: (expires != 0).then_some(expires),
                home,
            },
            signature,
        })
    }

    /// The text form, `mci1.` and the base64url of the binary token.
    pub fn to_token(&self) -> String {
        let mut out = String::from(if self.invite.home.is_some() {
            TOKEN_PREFIX_V2
        } else {
            TOKEN_PREFIX
        });
        out.push_str(&base64url_encode(&self.to_bytes()));
        out
    }
}

impl fmt::Display for SignedInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_token())
    }
}

impl SignedInvite {
    /// Whether `text` starts like an invite token (`mci1.` or `mci2.`), as
    /// opposed to a raw invite id; says nothing about whether it parses.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::invite::SignedInvite;
    ///
    /// assert!(SignedInvite::has_token_prefix("mci1.abc"));
    /// assert!(SignedInvite::has_token_prefix(" mci2.abc"));
    /// assert!(!SignedInvite::has_token_prefix("00112233445566778899aabbccddeeff"));
    /// ```
    pub fn has_token_prefix(text: &str) -> bool {
        let text = text.trim();
        text.starts_with(TOKEN_PREFIX) || text.starts_with(TOKEN_PREFIX_V2)
    }
}

impl FromStr for SignedInvite {
    type Err = InviteError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let (body, v2) = match s.strip_prefix(TOKEN_PREFIX_V2) {
            Some(body) => (body, true),
            None => (
                s.strip_prefix(TOKEN_PREFIX).ok_or(InviteError::Malformed)?,
                false,
            ),
        };
        let token = Self::from_bytes(&base64url_decode(body).ok_or(InviteError::Malformed)?)?;
        // The prefix and the version byte must agree, so each token has one text.
        if token.invite.home.is_some() != v2 {
            return Err(InviteError::Malformed);
        }
        Ok(token)
    }
}

/// A cursor over the token bytes.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], InviteError> {
        if self.0.len() < n {
            return Err(InviteError::Malformed);
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], InviteError> {
        self.take(N)?.try_into().map_err(|_| InviteError::Malformed)
    }

    fn key(&mut self) -> Result<PublicKey, InviteError> {
        PublicKey::from_bytes(self.array::<32>()?).map_err(|_| InviteError::Malformed)
    }

    fn name(&mut self) -> Result<String, InviteError> {
        let len = usize::from(self.take(1)?[0]);
        if len == 0 || len > MAX_NAME {
            return Err(InviteError::Malformed);
        }
        String::from_utf8(self.take(len)?.to_vec()).map_err(|_| InviteError::Malformed)
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        // Equivalent mutant: `|` and `^` are identical because `n << 8` and `u32::from(*b)` have disjoint bits.
        let n = chunk.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
        }
    }
    out
}

/// Decode unpadded base64url; `None` for a bad character, a length that is
/// 1 mod 4, or leftover bits that are not zero (so each token has one text).
fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for chunk in text.as_bytes().chunks(4) {
        let mut n = 0u32;
        for &c in chunk {
            let v = ALPHABET.iter().position(|&a| a == c)? as u32;
            // Equivalent mutant: `|` and `^` are identical because `n << 6` and 6-bit `v` have disjoint bits.
            n = n << 6 | v;
        }
        n <<= 6 * (4 - chunk.len());
        let bytes = n.to_be_bytes();
        let produced = chunk.len() - 1;
        out.extend_from_slice(&bytes[1..1 + produced]);
        if bytes[1 + produced..].iter().any(|b| *b != 0) {
            return None;
        }
    }
    Some(out)
}

/// 16 random bytes for a new invite id, from the operating system.
///
/// # Errors
///
/// An I/O error if `/dev/urandom` cannot be read.
pub fn random_id() -> std::io::Result<[u8; ID_LEN]> {
    use std::io::Read;
    let mut id = [0u8; ID_LEN];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut id)?;
    Ok(id)
}
