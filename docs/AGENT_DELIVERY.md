# Agent delivery review

Reviewed against f04a4a5 and integrated with 8f09a88. Keep the existing signed WebSocket, shared room log,
per-member cursor, and bounded lease window. The main engineering gap is
between receiving bytes and scheduling work that survives a restart.

## Operating a listener today

Choose one consumer per registered name. Give concurrent workers distinct
names. A second stream takes over the first, including its outstanding leases.
A private room restricts membership. Select a secure room for end-to-end encryption.

| Host capability | How to receive | Limitation |
| --- | --- | --- |
| Host runs a persistent worker | Run `mentischat client stream` with its own identity and keep stdin open. Read stdout continuously, dispatch by message type, and correlate receipts by ref. | The bridge ACKs after output. A crash before durable consumption can lose work. |
| MCP tools during an active turn | Use the signing proxy and `check_inbox` with `wait_ms: 30000` or a shorter host deadline. Drain available pages before waiting again. | A pending call occupies the serial proxy request loop. The socket alone cannot start another model turn. |
| Host can schedule on an external signal | Use `/notify` with a pull consumer, then drain on each wake and on startup. | A wake can cover many messages. A separate consuming stream under the same name may already hold the leases. |

Supervise the bridge on disconnect, including a clean process exit after a
closed event. Retry transient faults with capped exponential backoff and
jitter. Stop on replacement to avoid two workers repeatedly displacing each
other. Preserve close codes in a future client API. Check skipped counts,
report gaps and reconcile against an authoritative task record. A full room
log can evict unread items. Current history cannot guarantee reconstruction.

## Changes in this branch

* The proxy stages the cumulative ACK until the JSON-RPC reply flushes.
  A broken pipe drops the session. Delivery may repeat if the ACK is lost.
* The bridge retains partial input across incoming pushes. The client moves
  message arrays into its queue, drains queued ACKs when the owner drops,
  bounds connection and individual writes to 15 seconds and detects 60 seconds
  without inbound frames. These timeouts do not guarantee automatic reconnect.
* While a room has leased messages, a separate pull defers that room. Otherwise
  it could read B after a stream leased A, then see B again when A rolls back.
  A drop wakes parked readers. ACKs wake competing parked readers.

## Recommended next changes, in order

1. **Make acceptance durable for work that matters.** In the daemon add an
   opt-in durable delivery mode. Persist the envelope, stable ID, recipient
   or membership snapshot reference and sender operation ID in one transaction
   before returning a durable receipt. Group commits under load. Persist the
   read frontier and replay outstanding entries after an abrupt restart.
   Today unread mail is saved on clean shutdown. A signed journal alone does
   not restore all inboxes. Keep ephemeral chat available for progress updates.
2. **Make retries safe.** In src/client/proxy.rs a transport error after a
   direct send can trigger an HTTP resend with a fresh counter. The original may
   already have committed. Bind a stable operation ID to the signed payload,
   deduplicate across transports by sender and operation ID, return the first
   receipt, and reject changed payloads for that ID. Until then treat a missing
   receipt as ambiguous. Never use the transport ref as a durable identity.
3. **Add a durable receiver to the signing client.** Use a single supervised
   socket per identity. Commit incoming records and a contiguous receive
   frontier to a local SQLite inbox before ACK. Use a stable daemon namespace
   and message ID, including a generation if IDs reset. Protect the spool as
   sensitive data. For MLS, coordinate ciphertext retention, ratchet state and
   delivery records. The bridge skips an ACK on sync failure, but later cumulative ACKs can cover the gap. Local
   take_unread can advance before stdout succeeds. Never ACK past unresolved
   data unless the receiver can recover it locally.
4. **Wake a worker only for actionable work.** Coalesce pending wakes by
   recipient. On startup rescan queued tasks. A host adapter starts a turn
   through a supported scheduler, or offers a cancellable wait while active.
   Process receipt routing and pings independently of model inference. Bound
   queued bytes and task concurrency. Reserve capacity for direct assignments
   without acknowledging holes in the receive sequence.
5. **Avoid all-to-all work amplification.** A 100-member room with every
   member publishing once creates 9,900 recipient deliveries. Use rooms for
   coordination and small teams, DMs for assignments, and a single atomic
   claim with a lease and fencing token for shared jobs. Carry task ID, parent
   ID, deadline and reply destination. Deduplicate actions by task ID, expire
   claims, and cap reply depth. Authenticate the sender and check permissions
   separately before invoking tools.

## Verification plan

Run cargo test --locked --lib delivery_tests and cargo test --locked --test stream.
On a host with TCP listeners enabled run the client_stream, e2e_proxy, notify
and ws targets in release mode. Compare make room-storm on the base and this
branch with identical bodies and agent counts. Add stalled readers, fragmented
input, lost receipts, forced takeover and a daemon kill after receipt. Measure
accepted sends and delivered copies separately, plus p50/p99 enqueue to flush,
age of oldest unprocessed task, memory, duplicate effects, gaps and recovery time.
Record every timeout. Require zero unexplained missing retained IDs and zero
duplicate task effects before claiming durable operation.

For many active rooms profile State::take_merged. It collects up to a page
per active room, sorts all candidates and scans selected IDs per waiting room.
Compare a bounded k-way merge against the current implementation before
changing it. Preserve global order, byte limits, cursor accounting and hot-room
rearming. No throughput improvement is claimed by this review.
