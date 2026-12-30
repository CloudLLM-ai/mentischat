//! Parameter parsing for the signed-room REST routes: the same shape as the
//! tool functions in [`crate::tools`], JSON object in, bus call, wire value
//! out. Requests use snake_case keys like the tool parameters (`wait_ms`);
//! responses use camelCase like every other response.
//!
//! Signed operations have no MCP tool on purpose: `tools/list` is part of the
//! wire contract, and a model must not be asked to produce signatures.

use serde_json::Value;

use crate::bus::{Bus, KeyProof, SignedOutcome, SignedRequest};
use crate::errors::MailboxError;
use crate::names::{AgentName, RoomName};
use crate::signed::{hex_decode_vec, OpKind, PublicKey, Signature, SignedOp};
use crate::tools::{registration, to_wire, uint};

/// A required string field; a missing or non-string value is `invalid_body`.
fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str, MailboxError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or(MailboxError::InvalidBody)
}

fn signature(params: &Value) -> Result<Signature, MailboxError> {
    text(params, "signature")?
        .parse()
        .map_err(|_| MailboxError::InvalidSignature)
}

fn public_key(params: &Value, key: &str) -> Result<PublicKey, MailboxError> {
    text(params, key)?
        .parse()
        .map_err(|_| MailboxError::InvalidKey)
}

/// `POST /agents` `{ "agent", "provider"?, "description"?, "reclaim"?,
/// "counter"?, "signature"? }`: the register tool's parameters plus an
/// optional reclaim proof, `counter` and `signature` together (see
/// [`KeyProof`]). The proof is how a client holding a name's key takes
/// the name back; the register tool has no proof parameters, so a model is
/// never asked to sign.
///
/// # Errors
///
/// See [`Bus::register_with`], plus `invalid_name`, `invalid_description`,
/// `invalid_signature` for a signature that does not parse, and
/// `invalid_body` for a bad `reclaim` or `counter`, or one of `counter` and
/// `signature` without the other.
pub async fn register(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let (name, opts) = registration(params)?;
    let opts = crate::bus::Registration {
        proof: key_proof(params)?,
        ..opts
    };
    let mut wire = crate::tools::registered(bus.register_with(&name, opts).await?);
    crate::tools::mark_unpersisted(bus, &mut wire, Some(&name), None);
    Ok(wire)
}

/// `DELETE /agents/{agent}` with `counter` and `signature` (query
/// parameters, together or neither): leave the roster, with the proof a
/// key-bound name needs (see [`Bus::deregister_with`]). The deregister tool
/// has no proof parameters, so over MCP only a keyless name can leave.
///
/// # Errors
///
/// See [`Bus::deregister_with`], plus `invalid_name`, `invalid_signature`
/// for a signature that does not parse, and `invalid_body` for a bad
/// `counter` or one of the two without the other.
pub async fn deregister(bus: &Bus, agent: &str, params: &Value) -> Result<Value, MailboxError> {
    let agent = AgentName::parse(agent)?;
    let proof = key_proof(params)?;
    let mut wire = to_wire(bus.deregister_with(&agent, proof).await?);
    crate::tools::mark_unpersisted(bus, &mut wire, Some(&agent), None);
    Ok(wire)
}

/// `PUT /agents/{agent}/role` takes the caller in the path and a role
/// in the body. An optional target requires the caller's signed assignment.
///
/// # Errors
///
/// See [`Bus::set_role_for`], plus `invalid_name`, `invalid_role` for a missing
/// or unknown role, `invalid_signature` for a signature that does not parse,
/// and `invalid_body` for a bad `counter` or one of the two without the other.
pub async fn set_role(bus: &Bus, agent: &str, params: &Value) -> Result<Value, MailboxError> {
    let agent = AgentName::parse(agent)?;
    let role = crate::tools::parse_role(params.get("role"))?.ok_or(MailboxError::InvalidRole)?;
    let proof = key_proof(params)?;
    let target = crate::tools::role_target(params)?;
    let mut wire = to_wire(
        bus.set_role_for(&agent, target.as_ref(), role, proof)
            .await?,
    );
    crate::tools::mark_unpersisted(bus, &mut wire, Some(&agent), None);
    if target.is_some() {
        crate::tools::mark_unpersisted(bus, &mut wire, target.as_ref(), None);
    }
    Ok(wire)
}

/// `POST /rooms/{room}/topics` `{ "agent", "topic_id"?, "title"?,
/// "progress"?, "note"?, "counter"?, "signature"? }`: open a topic (no
/// `topic_id`) or change one, with the proof a key-bound name needs (a
/// signature over [`set_topic_payload`](crate::signed::set_topic_payload)).
///
/// # Errors
///
/// See [`Bus::set_topic`], plus `invalid_name`, `invalid_room`, the
/// `invalid_topic` of [`crate::tools::topic_edit`], `invalid_signature` for a
/// signature that does not parse, and `invalid_body` for a bad `counter` or
/// one of the two without the other.
pub async fn set_topic(bus: &Bus, room: &str, params: &Value) -> Result<Value, MailboxError> {
    let room = RoomName::parse(room)?;
    let agent = AgentName::parse(text(params, "agent")?)?;
    let edit = crate::tools::topic_edit(params)?;
    let proof = key_proof(params)?;
    let mut wire = to_wire(bus.set_topic(&agent, &room, edit, proof).await?);
    crate::tools::mark_unpersisted(bus, &mut wire, None, Some(&room));
    Ok(wire)
}

/// `POST /rooms/{room}/topics/{id}/close` `{ "agent", "counter"?,
/// "signature"? }`: close a topic, with the proof a key-bound name needs (a
/// signature over [`close_topic_payload`](crate::signed::close_topic_payload)).
///
/// # Errors
///
/// See [`Bus::close_topic`], plus `invalid_name`, `invalid_room`,
/// `invalid_topic` for an id that is not a positive integer,
/// `invalid_signature` and `invalid_body` as for [`set_topic`].
pub async fn close_topic(
    bus: &Bus,
    room: &str,
    topic_id: &str,
    params: &Value,
) -> Result<Value, MailboxError> {
    let room = RoomName::parse(room)?;
    let agent = AgentName::parse(text(params, "agent")?)?;
    let id = crate::tools::topic_id(&serde_json::json!({ "topic_id": topic_id }))?;
    let proof = key_proof(params)?;
    let mut wire = to_wire(bus.close_topic(&agent, &room, id, proof).await?);
    crate::tools::mark_unpersisted(bus, &mut wire, None, Some(&room));
    Ok(wire)
}

/// The key proof in `params`: `counter` and `signature` together, or
/// neither.
fn key_proof(params: &Value) -> Result<Option<KeyProof>, MailboxError> {
    let given = |key: &str| params.get(key).filter(|v| !v.is_null());
    match (given("counter"), given("signature")) {
        (None, None) => Ok(None),
        (Some(counter), Some(_)) => Ok(Some(KeyProof {
            counter: uint(counter).ok_or(MailboxError::InvalidBody)?,
            signature: signature(params)?,
        })),
        _ => Err(MailboxError::InvalidBody),
    }
}

/// `PUT /agents/{agent}/key` `{ "public_key", "signature" }`: bind the key to
/// the roster name (trust on first use).
///
/// # Errors
///
/// See [`Bus::register_key`], plus `invalid_name`, `invalid_key` and
/// `invalid_body` for parameters that do not parse.
pub async fn register_key(bus: &Bus, agent: &str, params: &Value) -> Result<Value, MailboxError> {
    let agent = AgentName::parse(agent)?;
    let key = public_key(params, "public_key")?;
    let binding = bus.register_key(&agent, key, &signature(params)?).await?;
    let mut wire = to_wire(binding);
    crate::tools::mark_unpersisted(bus, &mut wire, Some(&agent), None);
    Ok(wire)
}

/// `GET /agents/{agent}/key`: the bound key, `{ "agent", "publicKey" }`, or
/// `{ "agent", "publicKey": null }` when none is bound.
///
/// # Errors
///
/// `invalid_name`, `unregistered`, `shutting_down`.
pub async fn get_key(bus: &Bus, agent: &str) -> Result<Value, MailboxError> {
    let agent = AgentName::parse(agent)?;
    Ok(match bus.agent_key(&agent).await? {
        Some(binding) => to_wire(binding),
        None => serde_json::json!({ "agent": agent.as_str(), "publicKey": null }),
    })
}

/// `POST /agents/{agent}/key/rotate` `{ "new_key", "counter", "signature",
/// "proof" }`: replace the key bound to the name. `signature` is the current
/// key's, over [`rotate_key_payload`](crate::signed::rotate_key_payload);
/// `proof` is the new key's, over
/// [`register_key_payload`](crate::signed::register_key_payload).
///
/// # Errors
///
/// See [`Bus::rotate_key`], plus `invalid_name`, `invalid_key`,
/// `invalid_signature` and `invalid_body` for parameters that do not parse.
pub async fn rotate_key(bus: &Bus, agent: &str, params: &Value) -> Result<Value, MailboxError> {
    let agent = AgentName::parse(agent)?;
    let new_key = public_key(params, "new_key")?;
    let counter = params
        .get("counter")
        .and_then(uint)
        .ok_or(MailboxError::InvalidBody)?;
    let proof = text(params, "proof")?
        .parse()
        .map_err(|_| MailboxError::InvalidSignature)?;
    let binding = bus
        .rotate_key(&agent, new_key, counter, &signature(params)?, &proof)
        .await?;
    Ok(to_wire(binding))
}

/// `GET /agents/{agent}/whois`: who holds a name, for people checking an
/// identity out of band: the name as registered, its key and fingerprint, its
/// provider and description.
///
/// # Errors
///
/// `invalid_name`, `unregistered`, `shutting_down`.
pub async fn whois(bus: &Bus, agent: &str) -> Result<Value, MailboxError> {
    let agent = AgentName::parse(agent)?;
    Ok(to_wire(bus.whois(&agent).await?))
}

/// Parse the `op` field and the fields it needs into a [`SignedOp`].
fn parse_op(params: &Value) -> Result<SignedOp, MailboxError> {
    let kind: OpKind = text(params, "op")?
        .parse()
        .map_err(|_| MailboxError::InvalidBody)?;
    let own = |key: &str| text(params, key).map(str::to_string);
    Ok(match kind {
        OpKind::RegisterKey
        | OpKind::PublishKeyPackages
        | OpKind::Reclaim
        | OpKind::Deregister
        | OpKind::SetRole
        | OpKind::SetTopic
        | OpKind::CloseTopic
        | OpKind::RotateKey
        | OpKind::Direct => return Err(MailboxError::InvalidBody),
        OpKind::Redeem => SignedOp::Redeem {
            token: Box::new(
                text(params, "token")?
                    .parse()
                    .map_err(|_| MailboxError::InvalidBody)?,
            ),
        },
        OpKind::RevokeInvite => SignedOp::RevokeInvite {
            id: crate::signed::hex_decode(text(params, "id")?)
                .map_err(|_| MailboxError::InvalidBody)?,
        },
        OpKind::Create => {
            let description = match params.get("description") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return Err(MailboxError::InvalidDescription),
            };
            let public = match params.get("public") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(MailboxError::InvalidBody),
            };
            let secure = match params.get("secure") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(MailboxError::InvalidBody),
            };
            match (secure, public) {
                (false, public) => SignedOp::Create {
                    description,
                    public,
                },
                (true, false) => SignedOp::CreateSecure { description },
                // An encrypted room is private by definition.
                (true, true) => return Err(MailboxError::InvalidBody),
            }
        }
        OpKind::Adopt => SignedOp::Adopt,
        OpKind::Invite => SignedOp::Invite {
            invitee: own("invitee")?,
            invitee_key: public_key(params, "invitee_key")?,
        },
        OpKind::Join => SignedOp::Join,
        OpKind::Pause => SignedOp::Pause,
        OpKind::Resume => SignedOp::Resume,
        OpKind::DeleteRoom => SignedOp::DeleteRoom,
        OpKind::Leave => SignedOp::Leave,
        OpKind::Remove => SignedOp::Remove {
            target: own("target")?,
        },
        OpKind::Promote => SignedOp::Promote {
            target: own("target")?,
        },
        OpKind::Demote => SignedOp::Demote {
            target: own("target")?,
        },
        OpKind::Ban => SignedOp::Ban {
            target: own("target")?,
            target_key: match params.get("target_key") {
                None | Some(Value::Null) => None,
                Some(_) => Some(public_key(params, "target_key")?),
            },
        },
        OpKind::Unban => SignedOp::Unban {
            target: own("target")?,
        },
        OpKind::Send => SignedOp::Send { body: own("body")? },
        OpKind::Welcome => SignedOp::Welcome {
            target: own("target")?,
            welcome: hex_decode_vec(text(params, "welcome")?)
                .map_err(|_| MailboxError::InvalidBody)?,
        },
    })
}

/// Whether `op` enters a room (joining, redeeming an invite, or creating it),
/// so the response should include [`crate::skill::room_briefing`].
fn is_room_entry(op: &SignedOp) -> bool {
    matches!(
        op,
        SignedOp::Join
            | SignedOp::Redeem { .. }
            | SignedOp::Create { .. }
            | SignedOp::CreateSecure { .. }
            | SignedOp::Adopt
    )
}

fn signed_outcome_wire(outcome: &SignedOutcome, agent: &str, attach_briefing: bool) -> Value {
    let mut wire = to_wire(outcome);
    if attach_briefing {
        if let SignedOutcome::Room(info) = outcome {
            crate::skill::attach_room_briefing(&mut wire, agent, &info.room);
        }
    }
    wire
}

/// `POST /signed/ops`: one signed room operation. `agent`, `room`, `op`,
/// `counter` and `signature` are required, plus the fields the op signs:
/// `description` and `public` (create, both optional), `invitee` and
/// `invitee_key` (invite), `target` (remove, promote, demote, ban, unban),
/// `target_key` (ban, optional), `body` (send), `token` (redeem: an invite's
/// text form), `id` (revoke_invite: the invite id, 32 hex digits).
///
/// # Errors
///
/// See [`Bus::signed_op`], plus `invalid_name`, `invalid_room`,
/// `invalid_body`, `invalid_key` and `invalid_signature` for parameters that
/// do not parse.
pub async fn signed_op(bus: &Bus, params: &Value) -> Result<Value, MailboxError> {
    let req = signed_request(params)?;
    let agent = req.agent.as_str().to_string();
    let brief = is_room_entry(&req.op);
    let (who, room) = (req.agent.clone(), req.room.clone());
    let outcome = if let Some(key) = crate::tools::idempotency_key(params)? {
        let SignedOp::Send { body } = req.op else {
            return Err(MailboxError::InvalidBody);
        };
        SignedOutcome::Sent(
            bus.keyed_send(
                &who,
                crate::bus::Destination::Room(&room),
                body,
                Some((req.counter, req.signature)),
                key,
            )
            .await?,
        )
    } else {
        bus.signed_op(req).await?
    };
    let mut wire = signed_outcome_wire(&outcome, &agent, brief);
    crate::tools::mark_unpersisted(bus, &mut wire, Some(&who), Some(&room));
    Ok(wire)
}

/// The [`SignedRequest`] in a `POST /signed/ops` object.
fn signed_request(params: &Value) -> Result<SignedRequest, MailboxError> {
    let agent = AgentName::parse(text(params, "agent")?)?;
    let room = RoomName::parse(text(params, "room")?)?;
    let counter = params
        .get("counter")
        .and_then(uint)
        .ok_or(MailboxError::InvalidBody)?;
    Ok(SignedRequest {
        agent,
        room,
        counter,
        op: parse_op(params)?,
        signature: signature(params)?,
    })
}

/// `POST /signed/ops` with an array: 1 to [`MAX_SIGNED_BATCH`] signed
/// operations applied in order, each as [`signed_op`] would. Answers with an
/// array of the same length: each entry is the operation's result, or the
/// error it failed with (an object with `error`), so one bad operation does
/// not fail the rest. Consecutive sends by one agent to one room are applied
/// together (see [`Bus::signed_ops`]).
///
/// # Errors
///
/// `invalid_body` for an empty array or one over [`MAX_SIGNED_BATCH`].
pub async fn signed_ops(bus: &Bus, items: &[Value]) -> Result<Value, MailboxError> {
    if !(1..=MAX_SIGNED_BATCH).contains(&items.len()) {
        return Err(MailboxError::InvalidBody);
    }
    // Preserve order across keyed requests and ordinary operations.
    if items.iter().any(|item| !item["idempotency_key"].is_null()) {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(signed_op(bus, item).await.unwrap_or_else(|e| e.to_json()));
        }
        return Ok(Value::Array(out));
    }
    let mut out = vec![Value::Null; items.len()];
    let (mut good, mut order) = (Vec::new(), Vec::new());
    for (i, item) in items.iter().enumerate() {
        match signed_request(item) {
            Ok(request) => {
                let agent = request.agent.as_str().to_string();
                let brief = is_room_entry(&request.op);
                order.push((i, agent, brief, request.agent.clone(), request.room.clone()));
                good.push(request);
            }
            Err(e) => out[i] = e.to_json(),
        }
    }
    for ((i, agent, brief, who, room), result) in order.into_iter().zip(bus.signed_ops(good).await)
    {
        out[i] = match result {
            Ok(outcome) => {
                let mut wire = signed_outcome_wire(&outcome, &agent, brief);
                crate::tools::mark_unpersisted(bus, &mut wire, Some(&who), Some(&room));
                wire
            }
            Err(e) => e.to_json(),
        };
    }
    Ok(Value::Array(out))
}

/// Most operations one `POST /signed/ops` array may carry.
pub const MAX_SIGNED_BATCH: usize = 256;

/// `PUT /agents/{agent}/keypackages` `{ "counter", "key_packages": [hex], "last_resort"?: hex, "signature" }`:
/// offer MLS KeyPackages (opaque bytes) for others to add the agent with.
///
/// # Errors
///
/// See [`Bus::publish_key_packages`], plus `invalid_name` and `invalid_body`
/// for parameters that do not parse.
pub async fn publish_key_packages(
    bus: &Bus,
    agent: &str,
    params: &Value,
) -> Result<Value, MailboxError> {
    let agent = AgentName::parse(agent)?;
    let counter = params
        .get("counter")
        .and_then(uint)
        .ok_or(MailboxError::InvalidBody)?;
    let packages = params
        .get("key_packages")
        .and_then(Value::as_array)
        .ok_or(MailboxError::InvalidBody)?
        .iter()
        .map(|v| {
            v.as_str()
                .and_then(|s| hex_decode_vec(s).ok())
                .ok_or(MailboxError::InvalidBody)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let last_resort = match params.get("last_resort") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_str()
                .and_then(|s| hex_decode_vec(s).ok())
                .ok_or(MailboxError::InvalidBody)?,
        ),
    };
    let stock = bus
        .publish_key_packages(&agent, counter, packages, last_resort, &signature(params)?)
        .await?;
    Ok(to_wire(stock))
}

/// `POST /agents/{agent}/keypackages/take` `{ "requester" }`: one of the
/// agent's KeyPackages, `{ "agent", "keyPackage": hex, "lastResort": bool }`.
/// An ordinary package is not offered again; the last-resort one is.
///
/// # Errors
///
/// `invalid_name`, `invalid_body` (no `requester`), `unregistered`,
/// `rate_limited`, `no_key_package`, `shutting_down`.
pub async fn take_key_package(
    bus: &Bus,
    agent: &str,
    params: &Value,
) -> Result<Value, MailboxError> {
    let agent = AgentName::parse(agent)?;
    let requester = AgentName::parse(text(params, "requester")?)?;
    let offer = bus.take_key_package(&agent, &requester).await?;
    Ok(serde_json::json!({
        "agent": agent.as_str(),
        "keyPackage": crate::signed::hex_encode(&offer.package),
        "lastResort": offer.last_resort,
    }))
}

/// `GET /signed/rooms/{room}/welcome?agent=`: the MLS Welcome waiting for an
/// invited agent, `{ "room", "welcome": hex | null }`.
///
/// # Errors
///
/// `invalid_name`, `invalid_room`, and see [`Bus::signed_welcome`].
pub async fn signed_welcome(bus: &Bus, room: &str, agent: &str) -> Result<Value, MailboxError> {
    let agent = AgentName::parse(agent)?;
    let room = RoomName::parse(room)?;
    let welcome = bus.signed_welcome(&agent, &room).await?;
    Ok(serde_json::json!({
        "room": room.as_str(),
        "welcome": welcome.map(|w| crate::signed::hex_encode(&w)),
    }))
}

/// `GET /signed/rooms/{room}?agent=`: the members of a signed room with their
/// pinned keys, for a member.
///
/// # Errors
///
/// `invalid_name`, `invalid_room`, and see [`Bus::signed_room_info`].
pub async fn signed_room(bus: &Bus, room: &str, agent: &str) -> Result<Value, MailboxError> {
    let agent = AgentName::parse(agent)?;
    let room = RoomName::parse(room)?;
    Ok(to_wire(bus.signed_room_info(&agent, &room).await?))
}
