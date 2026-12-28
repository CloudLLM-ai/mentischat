//! Changing an agent's [`AgentRole`] after it registered: by the agent itself
//! ([`Bus::set_role`]) and by the daemon's operator
//! ([`Bus::operator_set_role`]).
//!
//! The agent proves the change the way it proves a `deregister`: a signature
//! by the key bound to its name, over a payload that carries the role asked
//! for ([`set_role_payload`]), at a counter above every one the key has used.
//! A name with no key bound cannot be proven, so it may change its own role
//! unproven, as it may register again. The operator needs no proof: it may
//! change anyone's. Room admins may not change an agent's role: it belongs to
//! the agent, not to a room.

use serde::Serialize;

use super::model::AgentRole;
use super::model::KeyProof;
use super::ownership::{ownership, Ownership};
use super::state::Key;
use super::{persist, Bus, MailErr};
use crate::names::AgentName;
use crate::signed::set_role_payload_for;

/// What a role change left stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleOutcome {
    /// The name, as registered.
    pub agent: String,
    /// The role now stored: `lead`, or `None` for a plain member.
    pub role: Option<AgentRole>,
}

impl Bus {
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
    /// `stale_counter`; `shutting_down`.
    pub async fn set_role(
        &self,
        name: &AgentName,
        role: AgentRole,
        proof: Option<KeyProof>,
    ) -> Result<RoleOutcome, MailErr> {
        let state = self.open()?;
        let key = name.folded();
        let agent = state
            .roster
            .get(&key)
            .ok_or_else(|| state.unregistered(name.as_str()))?;
        let bound = {
            let st = agent.inner.lock();
            st.key.map(|k| (k, st.key_counter))
        };
        let word = role.to_string();
        let owned = ownership(self, name, bound, proof, |b, n, c| {
            set_role_payload_for(b, n, c, &word)
        })?;
        match owned {
            Ownership::Unproven => {
                return Err(MailErr::ProofRequired {
                    agent: agent.name.to_string(),
                })
            }
            Ownership::Keyless => {}
            Ownership::Proven(counter) => {
                let mut st = agent.inner.lock();
                // A KeyPackage publish may have raised the counter since the
                // proof was checked.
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
        }
        Ok(self.store_role(&key, role))
    }

    /// Set `name`'s role to `role` as the daemon's operator: no proof, any
    /// agent. The change is seen by the dashboards at once and kept across a
    /// restart.
    ///
    /// # Errors
    ///
    /// `unregistered`; `shutting_down`.
    pub async fn operator_set_role(
        &self,
        name: &AgentName,
        role: AgentRole,
    ) -> Result<RoleOutcome, MailErr> {
        let state = self.open()?;
        let key = Key::fold(name.as_str());
        state
            .roster
            .get(key.as_str())
            .ok_or_else(|| state.unregistered(name.as_str()))?;
        Ok(self.store_role(key.as_str(), role))
    }

    /// Write `role` on the registration under `key` and persist it.
    fn store_role(&self, key: &str, role: AgentRole) -> RoleOutcome {
        let outcome = self.state.roster.get(key).map(|agent| {
            agent.inner.lock().role = role;
            RoleOutcome {
                agent: agent.name.to_string(),
                role: role.listed(),
            }
        });
        self.persist_agent_by_key(key);
        outcome.unwrap_or(RoleOutcome {
            agent: key.to_string(),
            role: None,
        })
    }
}
