//! The dashboard's own agent: the identity every room action taken from the
//! dashboard is signed with.
//!
//! The daemon still holds no agent's key. This is a key of its own, for an
//! agent of its own (`Operator` unless `MENTISCHAT_OPERATOR` names another),
//! and it obeys the room rules like any agent: it is admin of the rooms it
//! creates, and in a room an agent created it can manage only after an admin
//! promotes it. Every operation it signs is journaled and verified exactly as
//! a client's would be.
//!
//! The 32-byte seed lives in `<data dir>/operator.key` (64 hex digits, `0600`)
//! and survives restarts, so the operator keeps its name binding in the key
//! registry. Without a data directory (a library bus) it is random per
//! process. The operator registers lazily, on the first action, and is a
//! [resident](crate::bus::Bus::keep_resident): the idle sweep never drops it.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::bus::{
    Bus, KeyProof, Registration, SignedOutcome, SignedRequest, Unseated, MAX_BODY_BYTES, MAX_PAGE,
};
use crate::errors::MailboxError;
use crate::invite::{random_id, Invite, SignedInvite};
use crate::names::{AgentName, Provider, RoomName};
use crate::signed::{
    deregister_payload_for, direct_payload_for, hex_decode, hex_encode, reclaim_payload_for,
    register_key_payload_for, Keypair, PublicKey, SignedOp,
};

/// The operator's name when `MENTISCHAT_OPERATOR` is unset.
pub const DEFAULT_OPERATOR: &str = "Operator";
/// The provider the operator registers with: the stored form of "MentisChat".
pub const OPERATOR_PROVIDER: &str = "mentischat";
/// How long the operator's keeper waits for a wake-up before it looks for
/// rooms that need an `adopt` anyway (space that opened in a full room).
pub const KEEPER_PERIOD: Duration = Duration::from_secs(30);
/// The seed file under the data directory.
pub const OPERATOR_KEY_FILE: &str = "operator.key";

/// An agent that did not get a message sent to several, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DirectFailure {
    /// The agent.
    pub agent: String,
    /// The daemon's error code (`queue_full`, `unregistered`, ...).
    pub code: String,
}

/// What sending one message to several agents did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DirectReport {
    /// The agents whose inbox took the message.
    pub sent: Vec<String>,
    /// The agents that did not get it.
    pub failed: Vec<DirectFailure>,
}

/// The dashboard's signing identity.
pub struct Operator {
    name: AgentName,
    keys: Keypair,
    /// The last counter signed; strictly increasing, and serializes actions.
    last_counter: tokio::sync::Mutex<u64>,
}

impl std::fmt::Debug for Operator {
    /// Never prints the seed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Operator({} {})", self.name, self.keys.public())
    }
}

/// 32 bytes from the operating system's generator.
fn random_seed() -> std::io::Result<[u8; 32]> {
    let mut seed = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut seed)?;
    Ok(seed)
}

/// Microseconds since the Unix epoch.
fn micros_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
}

impl Operator {
    /// The operator `name` with the seed in `dir/operator.key`, created
    /// (`0600`) when missing; with no `dir`, a random key for this process.
    ///
    /// # Errors
    ///
    /// An I/O error when the file cannot be read or written,
    /// `PermissionDenied` when the folder or the seed is not private and ours
    /// (a link, another user's, readable by others: see
    /// [`private`](crate::private)), or `InvalidData` when it does not hold 64
    /// hex digits.
    pub fn open(name: AgentName, dir: Option<&Path>) -> std::io::Result<Self> {
        let seed = match dir {
            None => random_seed()?,
            Some(dir) => {
                // Before anything is read: the folder is private and owned by
                // us, and a seed another account could read is not trusted.
                crate::private::ensure_private_dir(dir)?;
                let path = dir.join(OPERATOR_KEY_FILE);
                match crate::private::open_secret(&path)? {
                    Some(mut file) => {
                        let mut text = String::new();
                        file.read_to_string(&mut text)?;
                        hex_decode::<32>(text.trim()).map_err(|e| {
                            std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                format!("{path:?}: {e}"),
                            )
                        })?
                    }
                    None => {
                        let seed = random_seed()?;
                        crate::private::write_private_file(
                            &path,
                            format!("{}\n", hex_encode(&seed)).as_bytes(),
                        )?;
                        seed
                    }
                }
            }
        };
        Ok(Self {
            name,
            keys: Keypair::from_seed(seed),
            last_counter: tokio::sync::Mutex::new(micros_now()),
        })
    }

    /// The operator's name.
    pub fn name(&self) -> &AgentName {
        &self.name
    }

    /// The operator's public key.
    pub fn public_key(&self) -> PublicKey {
        self.keys.public()
    }

    /// Put the operator on the roster with its key bound, if it is not
    /// already: reclaim the name with a proof when the key registry holds it,
    /// register it otherwise, then bind the key. Marks it resident.
    ///
    /// A name already bound to the operator's key but registered with another
    /// spelling (`operator` for `Operator`), provider or harness is
    /// deregistered with the key's proof and registered again as configured.
    /// That deletes the mail waiting for it and takes it out of its rooms, as
    /// any deregister does.
    async fn ensure(&self, bus: &Bus, counter: &mut u64) -> Result<(), MailboxError> {
        let renewed = self.ensure_registered(bus, counter).await?;
        // The bus learns who its operator is the first time the operator is
        // confirmed on the roster under its key, and the operator then
        // signs its own `adopt` for every room that needs one; a
        // registration that was redone took it out of its rooms, so that
        // adopts again. The operator is never seated by the daemon itself.
        // A name held by another key (or an operator the bus already has
        // under another key) fails here and leaves nobody with its powers.
        match bus.set_operator(&self.name, self.keys.public()) {
            Ok(first) => {
                if first || renewed {
                    self.adopt_all(bus, counter).await;
                }
            }
            // The bus already has another operator: this is an ordinary agent
            // (a second identity in an embedding or a test). The daemon itself
            // checks that its own operator won (see `Bus::is_operator`).
            Err(_) if !bus.is_operator(&self.name) => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }

    /// Sign and apply the operator's `adopt` for every room that needs it and
    /// can take it now. A room that refuses is left for the next round (it is
    /// reported by [`Bus::operator_coverage`]). Returns how many were seated.
    async fn adopt_all(&self, bus: &Bus, counter: &mut u64) -> usize {
        self.found_system_rooms(bus, counter).await;
        let mut seated = 0;
        for name in bus.operator_pending() {
            let Ok(room) = RoomName::parse(&name) else {
                continue;
            };
            match self.submit(bus, &room, SignedOp::Adopt, counter).await {
                Ok(_) => seated += 1,
                Err(e) => tracing::debug!(room = %name, error = %e, "operator adopt refused"),
            }
        }
        seated
    }

    /// Found every system room the daemon lacks (the Leaders-League Stadium
    /// on a fresh data folder, or one that was lost), as the operator's own
    /// signed, private `create`, then make every system room's members follow
    /// the roster's roles. A no-op for an agent that is not the daemon's
    /// operator and once the rooms exist.
    async fn found_system_rooms(&self, bus: &Bus, counter: &mut u64) {
        if !bus.is_operator(&self.name) {
            return;
        }
        for which in bus.missing_system_rooms() {
            let create = SignedOp::Create {
                description: which.description().to_string(),
                public: false,
            };
            if let Err(e) = self
                .submit_as(bus, &which.room_name(), create, counter, true)
                .await
            {
                tracing::error!(room = which.as_str(), error = %e, "the operator could not found a system room");
            }
        }
        bus.sync_system_rooms();
    }

    /// Seat the operator in every room that needs it and can take it now:
    /// one signed `adopt` per room, signed by the operator's own key. The
    /// keeper ([`spawn_keeper`](Self::spawn_keeper)) does this as rooms appear;
    /// call it to do it at once. Returns how many rooms it seated.
    ///
    /// # Errors
    ///
    /// As [`present`](Self::present).
    pub async fn adopt_pending(&self, bus: &Bus) -> Result<usize, MailboxError> {
        let mut counter = self.last_counter.lock().await;
        self.ensure(bus, &mut counter).await?;
        Ok(self.adopt_all(bus, &mut counter).await)
    }

    /// Start the task that keeps the operator seated: it adopts every room
    /// that needs it, then waits for a new room (or for space to open in a
    /// full one) and, at the latest, [`KEEPER_PERIOD`], and does it again.
    /// Dropping the returned handle does not stop it; abort it to.
    pub fn spawn_keeper(
        self: &std::sync::Arc<Self>,
        bus: std::sync::Arc<Bus>,
    ) -> tokio::task::JoinHandle<()> {
        let operator = self.clone();
        tokio::spawn(async move {
            loop {
                let _ = operator.adopt_pending(&bus).await;
                let _ = tokio::time::timeout(KEEPER_PERIOD, bus.operator_wake()).await;
            }
        })
    }

    /// [`ensure`](Self::ensure)'s registration half. True when the operator
    /// was (re)registered, which leaves it in no room.
    async fn ensure_registered(&self, bus: &Bus, counter: &mut u64) -> Result<bool, MailboxError> {
        bus.keep_resident(&self.name);
        let mine = self.keys.public();
        let registered = match bus.agent_key(&self.name).await {
            Ok(Some(bound)) if bound.public_key == mine.to_hex() => {
                if self.registered_as_configured(bus).await? {
                    return Ok(false);
                }
                *counter = micros_now().max(*counter + 1);
                let proof = KeyProof {
                    counter: *counter,
                    signature: self.keys.sign(&deregister_payload_for(
                        bus.binding(),
                        self.name.as_str(),
                        *counter,
                    )),
                };
                bus.deregister_with(&self.name, Some(proof)).await?;
                bus.keep_resident(&self.name);
                false
            }
            Ok(Some(_)) => {
                return Err(MailboxError::KeyConflict {
                    agent: self.name.to_string(),
                })
            }
            Ok(None) => true,
            Err(MailboxError::Unregistered { .. }) => false,
            Err(e) => return Err(e),
        };
        if !registered {
            *counter = micros_now().max(*counter + 1);
            let opts = Registration {
                description: Some("the operator, acting from the dashboard".into()),
                provider: Provider::parse(OPERATOR_PROVIDER).ok(),
                reclaim: true,
                proof: Some(KeyProof {
                    counter: *counter,
                    signature: self.keys.sign(&reclaim_payload_for(
                        bus.binding(),
                        self.name.as_str(),
                        *counter,
                    )),
                }),
                ..Registration::default()
            };
            bus.register_with(&self.name, opts).await?;
            if bus.agent_key(&self.name).await?.is_some() {
                return Ok(true);
            }
        }
        let proof = self.keys.sign(&register_key_payload_for(
            bus.binding(),
            self.name.as_str(),
            &mine,
        ));
        bus.register_key(&self.name, mine, &proof).await?;
        Ok(true)
    }

    /// Whether the roster entry for the operator's name has the spelling a
    /// new registration of it gets, the operator's provider and no harness.
    async fn registered_as_configured(&self, bus: &Bus) -> Result<bool, MailboxError> {
        let entry = bus.whois(&self.name).await?;
        Ok(entry.agent == self.name.capitalised()
            && entry.provider.as_deref() == Some(OPERATOR_PROVIDER)
            && entry.harness_name.is_none())
    }

    /// Sign and apply one room operation as the operator, retrying once with
    /// a higher counter if the room has seen a higher one (after a restart
    /// with a clock that went back).
    ///
    /// # Errors
    ///
    /// Whatever [`Bus::signed_op`] fails with; `key_conflict` when another
    /// key holds the operator's name.
    pub async fn act(
        &self,
        bus: &Bus,
        room: &RoomName,
        op: SignedOp,
    ) -> Result<SignedOutcome, MailboxError> {
        let mut counter = self.last_counter.lock().await;
        self.ensure(bus, &mut counter).await?;
        if !matches!(op, SignedOp::Adopt) {
            self.adopt_if_needed(bus, room, &mut counter).await;
        }
        self.submit(bus, room, op, &mut counter).await
    }

    /// A room made since the operator last looked: take its seat first, so an
    /// action in it works at once. A no-op for an agent that is not the
    /// daemon's operator, and for a room that does not need it.
    async fn adopt_if_needed(&self, bus: &Bus, room: &RoomName, counter: &mut u64) {
        if bus.is_operator(&self.name) && bus.operator_needs_adopt(room) {
            let _ = self.submit(bus, room, SignedOp::Adopt, counter).await;
        }
    }

    /// Sign `op` for `room` with a fresh counter and apply it, retrying once
    /// with a higher counter if the room has seen a higher one.
    async fn submit(
        &self,
        bus: &Bus,
        room: &RoomName,
        op: SignedOp,
        counter: &mut u64,
    ) -> Result<SignedOutcome, MailboxError> {
        self.submit_as(bus, room, op, counter, false).await
    }

    /// [`submit`](Self::submit), as the founding of a system room when
    /// `founding` (the one creation of a reserved name the bus admits).
    async fn submit_as(
        &self,
        bus: &Bus,
        room: &RoomName,
        op: SignedOp,
        counter: &mut u64,
        founding: bool,
    ) -> Result<SignedOutcome, MailboxError> {
        for attempt in 0..2 {
            *counter = micros_now().max(*counter + 1);
            let request = SignedRequest {
                agent: self.name.clone(),
                room: room.clone(),
                counter: *counter,
                signature: self.keys.sign(&op.payload_for(
                    bus.binding(),
                    room.as_str(),
                    self.name.as_str(),
                    *counter,
                )),
                op: op.clone(),
            };
            let applied = if founding {
                bus.signed_op_founding(request).await
            } else {
                bus.signed_op(request).await
            };
            match applied {
                Err(MailboxError::StaleCounter { last, .. }) if attempt == 0 => {
                    *counter = (*counter).max(last);
                }
                other => return other,
            }
        }
        unreachable!("the second attempt returns")
    }

    /// Send `body` to `to` as a signed direct message.
    ///
    /// # Errors
    ///
    /// Whatever [`Bus::send_signed`] fails with.
    pub async fn direct(
        &self,
        bus: &Bus,
        to: &AgentName,
        body: &str,
    ) -> Result<crate::bus::SendReceipt, MailboxError> {
        let mut counter = self.last_counter.lock().await;
        self.ensure(bus, &mut counter).await?;
        for attempt in 0..2 {
            *counter = micros_now().max(*counter + 1);
            let signature = self.keys.sign(&direct_payload_for(
                bus.binding(),
                self.name.as_str(),
                to.as_str(),
                *counter,
                body,
            ));
            match bus
                .send_signed(&self.name, to, body.to_string(), *counter, &signature)
                .await
            {
                Err(MailboxError::StaleCounter { last, .. }) if attempt == 0 => {
                    *counter = (*counter).max(last);
                }
                other => return other,
            }
        }
        unreachable!("the second attempt returns")
    }

    /// Send `body` as a signed direct message to every agent on the roster now,
    /// however many there are, except the operator. Unlike
    /// [`broadcast`](Self::broadcast), which posts to rooms, each agent gets it
    /// once, in a room or not.
    ///
    /// # Errors
    ///
    /// As [`direct_each`](Self::direct_each).
    pub async fn direct_all(&self, bus: &Bus, body: &str) -> Result<DirectReport, MailboxError> {
        let mut names = Vec::new();
        let mut after = None;
        loop {
            let page = bus.list_agents_page(after.as_ref(), MAX_PAGE).await?;
            for agent in &page.agents {
                names.push(AgentName::parse(&agent.name)?);
            }
            match page.next {
                Some(next) => after = Some(AgentName::parse(&next)?),
                None => break,
            }
        }
        names.retain(|name| !name.as_str().eq_ignore_ascii_case(self.name.as_str()));
        self.direct_each(bus, &names, body).await
    }

    /// Send `body` to each of `names` as a signed direct message of its own.
    /// An agent that cannot take it (its inbox is full, it left the roster
    /// meanwhile) is reported and does not stop the rest.
    ///
    /// # Errors
    ///
    /// `invalid_body` for an empty or oversized `body`; otherwise as
    /// [`present`](Self::present). An error means that nothing was sent.
    pub async fn direct_each(
        &self,
        bus: &Bus,
        names: &[AgentName],
        body: &str,
    ) -> Result<DirectReport, MailboxError> {
        if body.trim().is_empty() || body.len() > MAX_BODY_BYTES {
            return Err(MailboxError::InvalidBody);
        }
        self.present(bus).await?;
        let mut report = DirectReport::default();
        for name in names {
            match self.direct(bus, name, body).await {
                Ok(_) => report.sent.push(name.to_string()),
                Err(e) => report.failed.push(DirectFailure {
                    agent: name.to_string(),
                    code: e.code().to_string(),
                }),
            }
        }
        Ok(report)
    }

    /// Sign an invite to `room` as the operator, who must be one of its
    /// admins. The daemon keeps nothing at issue time: the token carries its
    /// own proof and is checked when someone redeems it.
    ///
    /// `audience` limits it to the holder of that key; `ttl` makes it expire
    /// that long from now.
    ///
    /// # Errors
    ///
    /// As [`act`](Self::act), plus `not_a_member` or `not_an_admin` when the
    /// operator is not an admin of the room, and `invalid_body` when the
    /// system cannot supply random bytes.
    pub async fn issue_invite(
        &self,
        bus: &Bus,
        room: &RoomName,
        audience: Option<PublicKey>,
        ttl: Option<Duration>,
    ) -> Result<SignedInvite, MailboxError> {
        if crate::bus::SystemRoom::of(room).is_some() {
            return Err(MailboxError::SystemRoom {
                room: room.to_string(),
            });
        }
        let mut counter = self.last_counter.lock().await;
        self.ensure(bus, &mut counter).await?;
        self.adopt_if_needed(bus, room, &mut counter).await;
        let info = match bus.signed_room_info(&self.name, room).await {
            Ok(info) => info,
            // `signed_room_info` hides private rooms from non-members behind
            // `room_not_found`. The operator already knows every existing room,
            // so when the room is actually present, report `not_an_admin`.
            Err(MailboxError::RoomNotFound { .. })
                if matches!(bus.room_encrypted(room), Ok(Some(_))) =>
            {
                return Err(MailboxError::NotAnAdmin {
                    agent: self.name.to_string(),
                    room: room.to_string(),
                });
            }
            Err(e) => return Err(e),
        };
        if !info
            .admins
            .iter()
            .any(|a| a.eq_ignore_ascii_case(self.name.as_str()))
        {
            return Err(MailboxError::NotAnAdmin {
                agent: self.name.to_string(),
                room: room.to_string(),
            });
        }
        let expires_ms = ttl.map(|t| micros_now() / 1000 + t.as_millis() as u64);
        Ok(Invite {
            room: info.room,
            issuer: self.name.to_string(),
            issuer_key: self.keys.public(),
            id: random_id().map_err(|_| MailboxError::InvalidBody)?,
            audience,
            expires_ms,
            home: bus.home(),
        }
        .sign(&self.keys))
    }

    /// Post `text` to every room the operator is in that is not end-to-end
    /// encrypted, each as an ordinary signed message by the operator: the
    /// `/broadcast` command. Rooms are visited in name order, each once. A
    /// room that refuses (a full byte budget, a rate limit) is reported in
    /// the result and does not stop the rest; encrypted rooms are listed as
    /// skipped and get nothing.
    ///
    /// # Errors
    ///
    /// `invalid_body` for an empty or oversized `text`, before anything is
    /// sent; otherwise as [`present`](Self::present).
    pub async fn broadcast(
        &self,
        bus: &Bus,
        text: &str,
    ) -> Result<crate::broadcast::Report, MailboxError> {
        if text.trim().is_empty() || crate::broadcast::is_reserved(text) {
            return Err(MailboxError::InvalidBody);
        }
        // Seat the operator wherever a room has space for it now, so a room
        // that was full when it was created is not left out for good.
        self.adopt_pending(bus).await?;
        let mut report = crate::broadcast::Report::default();
        for entry in bus.operator_rooms(&self.name) {
            if entry.encrypted {
                report.skipped_secure.push(entry.room);
                continue;
            }
            if !entry.signed {
                report.unseated.push(crate::broadcast::Failure {
                    room: entry.room,
                    code: Unseated::Unsigned.code().into(),
                });
                continue;
            }
            let Ok(room) = RoomName::parse(&entry.room) else {
                continue;
            };
            let body = SignedOp::Send {
                body: text.to_string(),
            };
            match self.act(bus, &room, body).await {
                Ok(_) => report.sent.push(entry.room),
                Err(MailboxError::InvalidBody) => return Err(MailboxError::InvalidBody),
                Err(e) => report.failed.push(crate::broadcast::Failure {
                    room: entry.room,
                    code: e.code().to_string(),
                }),
            }
        }
        for gap in bus.operator_coverage() {
            match gap.reason {
                Unseated::Secure => report.skipped_secure.push(gap.room),
                reason => report.unseated.push(crate::broadcast::Failure {
                    room: gap.room,
                    code: reason.code().into(),
                }),
            }
        }
        // A room is reported once: a room that took the message or failed is
        // not also "not reached" because of a gap seen a moment later.
        let reported: std::collections::HashSet<String> = report
            .sent
            .iter()
            .cloned()
            .chain(report.failed.iter().map(|f| f.room.clone()))
            .collect();
        report.unseated.retain(|f| !reported.contains(&f.room));
        report.skipped_secure.sort_unstable();
        report.skipped_secure.dedup();
        report.sent.sort_unstable();
        report.sent.dedup();
        for list in [&mut report.failed, &mut report.unseated] {
            list.sort_unstable_by(|a, b| (&a.room, &a.code).cmp(&(&b.room, &b.code)));
            list.dedup();
        }
        Ok(report)
    }

    /// Make sure the operator is registered (for reads that need a roster
    /// name, such as its inbox).
    ///
    /// # Errors
    ///
    /// As [`act`](Self::act).
    pub async fn present(&self, bus: &Bus) -> Result<(), MailboxError> {
        let mut counter = self.last_counter.lock().await;
        self.ensure(bus, &mut counter).await
    }
}
