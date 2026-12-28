//! The bus's home identity: which payload forms it accepts from where.
//!
//! A bus with a home id accepts v2 payloads for that home only and
//! advertises `signed_v2`. v1 payloads (which name no daemon) are accepted
//! from local callers, and from the remote listener while
//! [`Bus::with_accept_v1_remote`] is on. A bus without a home (a library
//! bus) accepts v1 only.

use std::collections::HashSet;

use parking_lot::Mutex;

use super::{Bus, MailErr};
use crate::home::Origin;
use crate::signed::{verify_bound, Binding, BindingError, HomeId, PublicKey, Signature};

/// The home id and the v1 policy of a bus.
pub(super) struct HomePolicy {
    /// This daemon's id, once [`Bus::with_home`] gave it.
    id: Option<HomeId>,
    /// Whether v1 payloads are accepted from the remote listener.
    accept_v1_remote: bool,
    /// Agents already warned about for sending v1 over the remote listener.
    warned: Mutex<HashSet<String>>,
}

impl Default for HomePolicy {
    fn default() -> Self {
        Self {
            id: None,
            accept_v1_remote: true,
            warned: Mutex::new(HashSet::new()),
        }
    }
}

impl Bus {
    /// Give this bus the home id `home`: v2 payloads for it are accepted
    /// (any other home's are not), and [`signed_v2`](Self::signed_v2) is true.
    ///
    /// Records `home` in the data folder's `homes.log` (best effort; the
    /// daemon's [`Home`](crate::home::Home) already did), so what the bus
    /// stored and restores later still verifies.
    pub fn with_home(mut self, home: HomeId) -> Self {
        let _ = crate::home::remember_home(&self.data_dir, home);
        self.home.id = Some(home);
        self
    }

    /// Every home id signatures this bus stored may name: those in the data
    /// folder's `homes.log`, and its own.
    pub(super) fn known_homes(&self) -> Vec<HomeId> {
        let mut homes = crate::home::known_homes(&self.data_dir);
        if let Some(home) = self.home.id.filter(|h| !homes.contains(h)) {
            homes.push(home);
        }
        homes
    }

    /// Whether v1 payloads are accepted from the remote listener (the
    /// default, for existing remote agents until they upgrade). Off, such a
    /// request fails `signature_outdated`. Local callers are never affected.
    pub fn with_accept_v1_remote(mut self, accept: bool) -> Self {
        self.home.accept_v1_remote = accept;
        self
    }

    /// This daemon's home id, if it has one.
    pub fn home(&self) -> Option<HomeId> {
        self.home.id
    }

    /// The payload form in-process signers (the dashboard's operator) use:
    /// v2 for this daemon's home when it has one, v1 otherwise.
    pub fn binding(&self) -> Binding {
        Binding::from_home(self.home.id)
    }

    /// Whether this daemon accepts v2 payloads (it has a home id).
    pub fn signed_v2(&self) -> bool {
        self.home.id.is_some()
    }

    /// Check a request signature by `key` for `agent` over the payload
    /// `build` makes: v2 for this home first, then v1 where the request's
    /// [`Origin`] allows it. Warns once per agent about v1 over the remote
    /// listener.
    ///
    /// # Errors
    ///
    /// `invalid_signature`; `signature_outdated` for a v1 signature the
    /// origin does not accept.
    pub(super) fn verify_request(
        &self,
        agent: &str,
        key: &PublicKey,
        signature: &Signature,
        build: impl Fn(Binding) -> Vec<u8>,
    ) -> Result<Binding, MailErr> {
        let remote = Origin::current() == Origin::Remote;
        let allow_v1 = !remote || self.home.accept_v1_remote;
        let binding =
            verify_bound(key, signature, self.home.id, allow_v1, build).map_err(|e| match e {
                BindingError::Bad => MailErr::InvalidSignature,
                BindingError::V1Refused => MailErr::SignatureOutdated,
            })?;
        if remote
            && binding == Binding::V1
            && self.home.warned.lock().insert(agent.to_ascii_lowercase())
        {
            tracing::warn!(
                agent,
                "v1 signed payload over the remote listener is deprecated; upgrade the client \
                 (MENTISCHAT_ACCEPT_V1_REMOTE will default to off)"
            );
        }
        Ok(binding)
    }
}
