//! Inbox lease: which *session* may read an agent's mail.
//!
//! An agent is its signing key and its name; that never changes. A session is
//! one running process acting as the agent, named by an ephemeral
//! [`SessionId`] it makes up for itself (it is not a secret and proves
//! nothing: it only tells two sessions of one name apart). At most one
//! session holds the agent's inbox lease:
//!
//! - A stream opened with a session id makes that session the holder, for as
//!   long as the stream lives and for [`LEASE_GRACE_MS`] after it ends, so a
//!   session that reconnects keeps its place.
//! - While the lease is valid, a pull (HTTP `check_inbox`) or a stream open by
//!   any *other* session fails `inbox_leased`, so a displaced session cannot
//!   drain mail meant for the holder. A pull by a session that names itself
//!   also takes a free lease, so two HTTP-only sessions fence each other
//!   too.
//! - A newer session may take over a live stream, but not within
//!   [`TAKEOVER_COOLDOWN_MS`] of the holder having taken it: two sessions on
//!   one name change hands at most once per cooldown instead of cutting each
//!   other off forever.
//! - Callers that name no session (old clients, scripts) hold and are held by
//!   the anonymous session: they behave as before when no named session is
//!   around.
//!
//! All of it is decided under the agent's lock, on the bus clock.

use std::fmt;
use std::sync::Arc;

use crate::errors::MailboxError;

/// How long a lease outlives its stream (or the last pull of a session that
/// holds it without one).
pub const LEASE_GRACE_MS: u64 = 15_000;

/// How long a session that took a live stream keeps it against another
/// session's takeover.
pub const TAKEOVER_COOLDOWN_MS: u64 = 5_000;

/// Shortest and longest session id.
const ID_LEN: std::ops::RangeInclusive<usize> = 8..=64;

/// An ephemeral id for one running session of an agent: 8 to 64 characters of
/// letters, digits, `_` and `-`. Make a new one for every process; it is never
/// a key and is not secret.
///
/// # Examples
///
/// ```
/// use mentischat::bus::SessionId;
///
/// assert!(SessionId::parse("3f9c2a7be1d04c55").is_ok());
/// assert!(SessionId::parse("short").is_err());
/// assert!(SessionId::parse("has space in it").is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionId(Arc<str>);

impl SessionId {
    /// Parse a session id.
    ///
    /// # Errors
    ///
    /// `invalid_body` when it is not 8 to 64 characters of `[A-Za-z0-9_-]`.
    pub fn parse(raw: &str) -> Result<Self, MailboxError> {
        let ok = ID_LEN.contains(&raw.len())
            && raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if ok {
            Ok(Self(Arc::from(raw)))
        } else {
            Err(MailboxError::InvalidBody)
        }
    }

    /// A fresh random id (128 bits, hex) for a new session.
    ///
    /// # Errors
    ///
    /// An I/O error if the system's random source cannot be read.
    pub fn generate() -> std::io::Result<Self> {
        let bytes = crate::invite::random_id()?;
        Ok(Self(Arc::from(crate::signed::hex_encode(&bytes))))
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for SessionId {
    type Err = MailboxError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Who holds the lease and since when.
#[derive(Debug, Clone)]
struct Holder {
    /// `None` is the anonymous session.
    session: Option<SessionId>,
    /// When this session became the holder (not renewed by its own activity).
    since_ms: u64,
    /// Whether the holder's stream is open.
    live: bool,
    /// Last time the holder was active: its stream ended or it pulled.
    touched_ms: u64,
}

/// An agent's inbox lease, kept in its state under its lock.
#[derive(Debug, Default)]
pub(super) struct Lease {
    holder: Option<Holder>,
}

/// The two times of the lease; [`LEASE_GRACE_MS`] and
/// [`TAKEOVER_COOLDOWN_MS`] unless a [`Bus`](super::Bus) is built
/// [`with_lease_timing`](super::Bus::with_lease_timing).
///
/// A zero `takeover_cooldown_ms` lets any session take a live stream at once
/// (the behaviour before sessions existed, for a test or an operator who
/// wants it); a zero `grace_ms` ends a lease with its stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseTiming {
    /// How long a lease outlives its stream.
    pub grace_ms: u64,
    /// How long a session that took a live stream keeps it against another
    /// session's takeover.
    pub takeover_cooldown_ms: u64,
}

impl Default for LeaseTiming {
    fn default() -> Self {
        Self {
            grace_ms: LEASE_GRACE_MS,
            takeover_cooldown_ms: TAKEOVER_COOLDOWN_MS,
        }
    }
}

impl Lease {
    /// The holder, if its lease is still valid at `now`.
    fn valid(&self, now: u64, t: LeaseTiming) -> Option<&Holder> {
        self.holder
            .as_ref()
            .filter(|h| h.live || now < h.touched_ms.saturating_add(t.grace_ms))
    }

    /// A pull by `who` at `now`. `Err(retry_after_ms)` when another session
    /// holds the lease; otherwise a named session becomes (or stays) the
    /// holder and the lease is renewed.
    pub(super) fn pull(
        &mut self,
        who: Option<&SessionId>,
        now: u64,
        t: LeaseTiming,
    ) -> Result<(), u64> {
        if let Some(h) = self.valid(now, t) {
            if h.session.as_ref() != who {
                return Err(if h.live {
                    t.takeover_cooldown_ms.max(1)
                } else {
                    h.touched_ms
                        .saturating_add(t.grace_ms)
                        .saturating_sub(now)
                        .max(1)
                });
            }
        }
        if let Some(who) = who {
            let same = self
                .holder
                .as_ref()
                .filter(|h| h.session.as_ref() == Some(who));
            let (since_ms, live) = same.map_or((now, false), |h| (h.since_ms, h.live));
            self.holder = Some(Holder {
                session: Some(who.clone()),
                since_ms,
                live,
                touched_ms: now,
            });
        }
        Ok(())
    }

    /// A stream opened by `who` at `now`. `Err(retry_after_ms)` when another
    /// session took a live stream less than [`TAKEOVER_COOLDOWN_MS`] ago.
    pub(super) fn open(
        &mut self,
        who: Option<&SessionId>,
        now: u64,
        t: LeaseTiming,
    ) -> Result<(), u64> {
        let kept_since = self.can_open(who, now, t)?;
        self.holder = Some(Holder {
            session: who.cloned(),
            since_ms: kept_since.unwrap_or(now),
            live: true,
            touched_ms: now,
        });
        Ok(())
    }

    /// Whether [`open`](Self::open) would succeed, changing nothing: `Ok`
    /// carries the hold time to keep when `who` already holds the lease.
    pub(super) fn can_open(
        &self,
        who: Option<&SessionId>,
        now: u64,
        t: LeaseTiming,
    ) -> Result<Option<u64>, u64> {
        match self.valid(now, t) {
            Some(h) if h.session.as_ref() == who => Ok(Some(h.since_ms)),
            Some(h) if h.live && now < h.since_ms.saturating_add(t.takeover_cooldown_ms) => {
                Err(h.since_ms.saturating_add(t.takeover_cooldown_ms) - now)
            }
            _ => Ok(None),
        }
    }

    /// The holder's stream ended at `now`; the lease lapses after the grace.
    pub(super) fn close(&mut self, now: u64) {
        if let Some(h) = self.holder.as_mut() {
            h.live = false;
            h.touched_ms = now;
        }
    }

    /// Drop the lease at once, as when the agent rotates its key.
    pub(super) fn clear(&mut self) {
        self.holder = None;
    }
}

/// The `inbox_leased` error for `agent`.
pub(super) fn leased(agent: &str, retry_after_ms: u64) -> MailboxError {
    MailboxError::InboxLeased {
        agent: agent.to_string(),
        retry_after_ms,
    }
}
