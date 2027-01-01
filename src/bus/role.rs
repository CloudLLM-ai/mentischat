//! Roster roles are independent of room administration. Only the operator
//! appoints Chiefs of Staff. A Chief can sign assignments for other agents.

use serde::Serialize;

use super::model::AgentRole;
use super::model::KeyProof;
use super::ownership::{ownership, Ownership};
use super::state::Agent;
use super::{persist, Bus, MailErr};
use crate::names::AgentName;
use crate::signed::{set_role_payload_for, set_target_role_payload_for};

/// What a role change left stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleOutcome {
    /// The name, as registered.
    pub agent: String,
    /// The role now stored, or `None` for a plain member.
    pub role: Option<AgentRole>,
    /// Warnings attached to the role change, such as a failed roster write
    /// (`role_not_committed`, where a crash before reconciliation can undo the
    /// change) or a system room at capacity (`system_room_full`, where the
    /// role applies but the agent could not yet be seated).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Bus {
    // Resolve the signing key and its authority under one roster lock.
    pub(crate) fn backup_signer(
        &self,
        name: &AgentName,
    ) -> Option<(crate::signed::PublicKey, bool)> {
        let state = self.open().ok()?;
        let caller = state.agent(name.as_str(), &name.folded()).ok()?;
        let st = caller.inner.lock();
        let key = st.key?;
        let operator = state.is_operator(&caller, key);
        (operator || st.role == AgentRole::ChiefOfStaff).then_some((key, operator))
    }

    /// Try both rows of a signed assignment even if the first fails. Report
    /// the failed write even if another thread immediately clears the debt.
    pub(super) fn save_role(&self, key: &str, warnings: &mut Vec<String>) {
        if self.try_persist_agent_by_key(key).is_err() {
            warnings.push(format!("role_not_committed: role applied in memory but the roster entry for {key} could not be saved. A crash may undo the change."));
        }
    }

    /// Set `name`'s own role to `role`, with `proof` when its registration
    /// bound a key: a signature by that key over
    /// [`set_role_payload`](crate::signed::set_role_payload) for `role` at a
    /// counter above every one the key has used. A keyless name needs no
    /// proof and ignores one.
    ///
    /// # Errors
    ///
    /// `unregistered`; `proof_required` for a key-bound name without a proof;
    /// `invalid_signature` (also when the proof was made for another role) or
    /// `stale_counter`; `operator_only`; `chief_required` when an agent that
    /// is not already a Leader or a Chief of Staff names itself a Leader (only
    /// the operator or a Chief of Staff makes one); `role_protected`;
    /// `key_required` for a Leader without a bound key; `storage_unavailable`
    /// if the registry cannot record the change; `shutting_down`.
    pub async fn set_role(
        &self,
        name: &AgentName,
        role: AgentRole,
        proof: Option<KeyProof>,
    ) -> Result<RoleOutcome, MailErr> {
        self.set_role_for(name, None, role, proof).await
    }

    /// Change the caller's role or assign a Leader or Member by signed request.
    ///
    /// # Errors
    ///
    /// As for [Self::set_role], plus `operator_only` for appointments,
    /// `chief_required` for unauthorized assignments (including naming
    /// oneself a Leader) and `role_protected`
    /// for the operator or another Chief of Staff.
    pub async fn set_role_for(
        &self,
        name: &AgentName,
        target: Option<&AgentName>,
        role: AgentRole,
        proof: Option<KeyProof>,
    ) -> Result<RoleOutcome, MailErr> {
        let _gate = self.send_gate.enter();
        let state = self.open()?;
        #[cfg(test)]
        super::read_gate::checkpoint();
        if role == AgentRole::ChiefOfStaff {
            return Err(MailErr::OperatorOnly);
        }
        // Serialize with appointments, reclaims and roster replacements. No
        // role can change between checking authority and writing the result.
        let holds = state.holds.lock();
        let key = name.folded();
        let caller = state.agent(name.as_str(), &key)?;
        let bound = {
            let st = caller.inner.lock();
            st.key.map(|k| (k, st.key_counter))
        };
        let word = role.to_string();
        let owned = ownership(self, name, bound, proof, |b, n, c| match target {
            Some(t) => set_target_role_payload_for(b, n, c, &word, t.as_str()),
            None => set_role_payload_for(b, n, c, &word),
        })?;
        if owned == Ownership::Unproven || (target.is_some() && owned == Ownership::Keyless) {
            return Err(MailErr::ProofRequired {
                agent: caller.name.to_string(),
            });
        }
        let recipient = target.unwrap_or(name);
        let dest = recipient.folded();
        if self.is_operator(recipient) {
            return Err(MailErr::RoleProtected);
        }
        let agent = if dest == key {
            // Only the operator or a Chief of Staff makes a Leader: an agent
            // may keep the role or step down to it from Chief, never take it.
            if role == AgentRole::Lead && !may_keep_lead(caller.inner.lock().role) {
                return Err(MailErr::ChiefRequired);
            }
            caller.clone()
        } else {
            if caller.inner.lock().role != AgentRole::ChiefOfStaff {
                return Err(MailErr::ChiefRequired);
            }
            let other = state.agent(recipient.as_str(), &dest)?;
            if other.inner.lock().role == AgentRole::ChiefOfStaff {
                return Err(MailErr::RoleProtected);
            }
            other
        };
        require_appointment_key(&agent, role)?;
        if let Ownership::Proven(counter) = owned {
            let mut st = caller.inner.lock();
            if st.key != bound.map(|(k, _)| k) {
                return Err(MailErr::InvalidSignature);
            }
            if counter <= st.key_counter {
                return Err(MailErr::StaleCounter {
                    room: String::new(),
                    last: st.key_counter,
                });
            }
            st.key_counter = counter;
            drop(st);
            if let Some(ring) = &state.keyring {
                persist(ring.raise_counter(&key, counter));
            }
        }
        let mut outcome = store_role(state, &agent, role)?;
        drop(holds);
        if dest != key {
            self.save_role(&key, &mut outcome.warnings);
        }
        self.save_role(&dest, &mut outcome.warnings);
        outcome.warnings.extend(self.sync_system_agent(recipient));
        Ok(outcome)
    }

    /// Set `name`'s role to `role` as the daemon's operator: no proof, any
    /// agent. The change is seen by the dashboards at once and reports a warning
    /// if the roster write fails.
    ///
    /// # Errors
    ///
    /// `unregistered`; `role_protected` for the operator; `key_required` when
    /// appointing a Leader or Chief without a bound key; `storage_unavailable`
    /// if the registry cannot record the change; `shutting_down`.
    pub async fn operator_set_role(
        &self,
        name: &AgentName,
        role: AgentRole,
    ) -> Result<RoleOutcome, MailErr> {
        let _gate = self.send_gate.enter();
        let state = self.open()?;
        #[cfg(test)]
        super::read_gate::checkpoint();
        let holds = state.holds.lock();
        let key = name.folded();
        if self.is_operator(name) {
            return Err(MailErr::RoleProtected);
        }
        let agent = state.agent(name.as_str(), &key)?;
        require_appointment_key(&agent, role)?;
        let mut outcome = store_role(state, &agent, role)?;
        drop(holds);
        self.save_role(&key, &mut outcome.warnings);
        outcome.warnings.extend(self.sync_system_agent(name));
        Ok(outcome)
    }
}

/// Whether an agent holding `current` may name itself a Leader: only when it
/// already is one, or is a Chief of Staff stepping down. Anyone else needs
/// the operator or a Chief of Staff to make it one.
pub(super) fn may_keep_lead(current: AgentRole) -> bool {
    matches!(current, AgentRole::Lead | AgentRole::ChiefOfStaff)
}

/// Check the recipient under the holds lock before consuming a proof.
/// A future first key binding must never inherit an appointment.
fn require_appointment_key(agent: &Agent, role: AgentRole) -> Result<(), MailErr> {
    if role != AgentRole::Member && agent.inner.lock().key.is_none() {
        return Err(MailErr::KeyRequired {
            agent: agent.name.to_string(),
        });
    }
    Ok(())
}

/// Called under the roster's holds lock.
fn store_role(
    state: &super::state::State,
    agent: &Agent,
    role: AgentRole,
) -> Result<RoleOutcome, MailErr> {
    let public = agent.inner.lock().key;
    if let (Some(ring), Some(public)) = (&state.keyring, public) {
        ring.set_role(&agent.name.to_ascii_lowercase(), public, role)
            .map_err(|_| MailErr::StorageUnavailable {
                fault: super::StoreFault::Write,
            })?;
    }
    agent.inner.lock().role = role;
    Ok(RoleOutcome {
        agent: agent.name.to_string(),
        role: role.listed(),
        warnings: Vec::new(),
    })
}
