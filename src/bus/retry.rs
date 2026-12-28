//! Per-registration send receipts. The async sender lock is outermost, before
//! the send gate. Only keyed sends take it. Journal writers use the immutable
//! record attached before publication and never take the sender lock.
use super::{log::Msg, Bus, MailErr, Reach, SendReceipt, SignedOutcome, SignedRequest};
use crate::{
    names::{AgentName, RoomName},
    signed::{Signature, SignedOp},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{Arc, OnceLock},
};

pub(super) const CAP: usize = 128;
pub(super) const WINDOW_MS: u64 = 300_000;
pub(super) type Cache = VecDeque<Arc<Record>>;

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Record {
    /// Once committed a later room refresh need not write this row again.
    #[serde(skip)]
    pub committed: OnceLock<()>,
    pub created: u64,
    pub id: u64,
    key: [u8; 32],
    digest: [u8; 32],
    pub receipt: SendReceipt,
}

impl Record {
    pub fn remember(self: Arc<Self>, cache: &mut Cache) {
        cache.retain(|r| r.key != self.key);
        if cache.len() >= CAP {
            cache.pop_front();
        }
        cache.push_back(self);
    }
}

/// One request. Attach its receipt under the conversation or room lock so
/// even an earlier queued read or room refresh commits the pair together.
pub(super) struct Attempt {
    key: [u8; 32],
    digest: [u8; 32],
    journaled: bool,
    result: OnceLock<Arc<Record>>,
    /// Set when a failed Full commit could not take the message back because
    /// the recipient already leased it: the post stays delivered.
    delivered: OnceLock<()>,
}

impl Attempt {
    /// Note that the message stays delivered although its commit failed.
    pub fn keep_delivered(&self) {
        let _ = self.delivered.set(());
    }

    pub fn stamp(&self, msg: &mut Msg, reach: Reach) {
        let record = Arc::new(Record {
            committed: OnceLock::new(),
            id: msg.id,
            created: msg.created_ms,
            key: self.key,
            digest: self.digest,
            receipt: SendReceipt::new(msg, reach),
        });
        if !self.journaled {
            let _ = record.committed.set(());
        }
        msg.retry = Arc::downgrade(&record);
        let _ = self.result.set(record);
    }
}

pub(crate) enum Destination<'a> {
    Direct(&'a AgentName),
    Room(&'a RoomName),
}

impl Bus {
    /// Serialize lookup through acceptance, including a Full commit. A
    /// repeat can read its receipt even after the recipient has gone away.
    pub(crate) async fn keyed_send(
        &self,
        from: &AgentName,
        dest: Destination<'_>,
        body: String,
        proof: Option<(u64, Signature)>,
        key: &str,
    ) -> Result<SendReceipt, MailErr> {
        let (_, agent) = self.active(from)?;
        let (room, target) = match dest {
            Destination::Direct(to) => (false, to.folded()),
            Destination::Room(room) => (true, room.folded()),
        };
        let attempt = Attempt {
            key: Sha256::digest(key.as_bytes()).into(),
            digest: Sha256::new()
                .chain_update([room as u8, proof.is_some() as u8])
                .chain_update(target.as_bytes())
                .chain_update([0])
                .chain_update(body.as_bytes())
                .finalize()
                .into(),
            journaled: self.journal.is_some(),
            result: OnceLock::new(),
            delivered: OnceLock::new(),
        };
        let mut cache = agent.receipts.lock().await;
        if !Arc::ptr_eq(&agent, &self.active(from)?.1) {
            return Err(self.state.unregistered(from.as_str()));
        }
        let now = self.now_ms();
        cache.retain(|r| now.saturating_sub(r.created) < WINDOW_MS);
        if let Some(record) = cache.iter().find(|r| r.key == attempt.key) {
            // A stale counter may retrieve a receipt but never authorize a
            // write. Check the current binding even for an exact replay.
            if let Some((counter, signature)) = proof {
                let public = agent.inner.lock().key.ok_or_else(|| MailErr::KeyRequired {
                    agent: from.to_string(),
                })?;
                self.verify_request(from.as_str(), &public, &signature, |b| match dest {
                    Destination::Direct(to) => crate::signed::direct_payload_for(
                        b,
                        from.as_str(),
                        to.as_str(),
                        counter,
                        &body,
                    ),
                    Destination::Room(room) => SignedOp::Send { body: body.clone() }.payload_for(
                        b,
                        room.as_str(),
                        from.as_str(),
                        counter,
                    ),
                })?;
            }
            if record.digest != attempt.digest {
                return Err(MailErr::IdempotencyConflict);
            }
            // A failed Full write leaves room mail visible. Retry the
            // commit before promising durability, without posting again.
            if record.committed.get().is_none()
                && self
                    .journal
                    .as_ref()
                    .is_some_and(|j| j.config.sync == super::JournalSync::Full)
            {
                match dest {
                    Destination::Room(room) => self.journal_room(room, Some(record.clone()))?,
                    // The direct message is still queued: finish its commit.
                    Destination::Direct(_) => {
                        self.flush_journal()
                            .map_err(|fault| MailErr::StorageUnavailable { fault })?;
                    }
                }
            }
            let mut receipt = record.receipt.clone();
            receipt.repeat = true;
            return Ok(receipt);
        }
        let result = match (dest, proof) {
            (Destination::Direct(to), None) => self.send_inner(from, to, body, Some(&attempt)),
            (Destination::Direct(to), Some((counter, sig))) => {
                self.send_signed_inner(from, to, body, counter, &sig, Some(&attempt))
            }
            (Destination::Room(room), None) => {
                self.send_room_inner(from, room, body, Some(&attempt))
            }
            (Destination::Room(room), Some((counter, signature))) => {
                let req = SignedRequest {
                    agent: from.clone(),
                    room: room.clone(),
                    counter,
                    signature,
                    op: SignedOp::Send { body },
                };
                self.signed_op_inner(req, Some(&attempt))
                    .and_then(|out| match out {
                        SignedOutcome::Sent(receipt) => Ok(receipt),
                        _ => Err(MailErr::InvalidBody),
                    })
            }
        };
        // Full can retract a direct message. A room post, or a direct one the
        // recipient already leased, remains visible even on disk failure, so
        // retrying must still suppress delivery.
        if result.is_ok() || room || attempt.delivered.get().is_some() {
            if let Some(record) = attempt.result.into_inner() {
                record.remember(&mut cache);
            }
        }
        result
    }
}
