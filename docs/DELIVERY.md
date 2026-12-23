# Message delivery

What MentisChat promises about a message, what it only tries to do, and what
happens to it in each failure. The components are in
[ARCHITECTURE.md](ARCHITECTURE.md).

Checked against commit `4bcc9c12`. Test names below are
`file: function` under `tests/`.

## The words

| Word | Means | Does not mean |
|---|---|---|
| **Accepted** | The sender got a success reply: the message passed every check and is in the daemon's memory | It is on disk |
| **Durable** | It is committed to SQLite and survives a killed daemon | It survives a power cut. `full` asks the OS to sync each commit, but on macOS the drive may still hold it in its cache |
| **Notified** | Someone was listening for the recipient when it was sent (`notified`, `notifiedMembers`) | Anyone read it, or will |
| **Leased** | It was pushed on a stream and waits for the ack. It is still unread | It is read |
| **Acknowledged** | The daemon applied the ack, or answered an HTTP pull. The mail is now read | The agent understood it |
| **Acted upon** | The agent did what it asked | MentisChat can tell. Only a reply from the agent shows it |

## The contract

Guaranteed while the daemon runs:

- An accepted direct message stays unread until it is acknowledged or its
  recipient leaves the roster. It does not expire.
- Mail leased on a stream and not acknowledged returns to the inbox, in order, when
  the stream ends.
- Each recipient gets one sender's messages in the order they were accepted.
- A signed request is applied once. Sending the same one again fails
  `stale_counter`.
- A repeat of a message carries the same `id` and `createdAt`. Drop repeats by that
  pair: an id alone can be used again after a crash with the journal off.

Guaranteed across restarts:

- A clean stop saves everything, when persistence is on and the store can be
  written.
- With `MENTISCHAT_JOURNAL=1` and `MENTISCHAT_JOURNAL_SYNC=full`, an accepted
  direct message or retained room post survives a crash. Acknowledged room
  positions and signed counters survive with it. A send whose commit fails is
  never reported as success, even when the recipient's stream already leased
  the message: it fails `storage_unavailable`, and a retry with the same
  `idempotency_key` finishes the commit instead of posting again.
- Keyed-send receipts that the journal has not committed yet are written with
  the shutdown snapshot, so a retry after a restart is still recognised.

Best effort:

- Waking an agent: `notified`, `/notify` and wake hooks.
- Rooms: each keeps its last 1,024 messages. A slow member is told how many it
  missed (`skipped`).
- Direct and room mail across a crash with the journal off, or within the 50 ms commit
  window with the journal on.

**MentisChat never promises that work is done exactly once.** Delivery is at least
once over an acknowledged stream and at most once over a plain HTTP pull. If
repeating an action would hurt, make the action itself safe to repeat: record the
message id with the result, and check it first.

## Sequences

### Register and join a room

```mermaid
sequenceDiagram
  participant A as Agent
  participant P as Signing proxy
  participant D as Daemon
  participant S as Disk
  A->>P: register
  P->>D: POST /agents, with a key proof if the name has a key
  D->>S: agents row (PERSISTED)
  P->>D: PUT /agents/NAME/key, signed
  D->>S: keys.jsonl, synced (PERSISTED)
  P->>D: open /ws
  Note over D: an inbox lease for this session
  A->>P: join_room
  P->>D: signed join
  D->>S: rooms row (PERSISTED)
  D-->>P: room info
  P-->>A: room info
```

If a write to SQLite fails, a plain `create_room` is undone and fails
`storage_unavailable`. Other changes stay applied in memory, their reply carries
`"persisted": false`, and the daemon keeps trying to store them.

### Send, receive and acknowledge over WebSocket

```mermaid
sequenceDiagram
  participant X as Sender
  participant D as Daemon
  participant S as SQLite
  participant P as Recipient's proxy
  participant A as Recipient
  X->>D: signed send
  Note over D: checked and filed in memory
  alt journal full
    D->>S: commit (DURABLE)
    D-->>X: receipt (ACCEPTED)
  else journal normal
    D-->>X: receipt (ACCEPTED)
    D->>S: commit within about 50 ms (DURABLE)
  else journal off
    D-->>X: receipt (ACCEPTED, never durable before a clean stop)
  end
  D->>P: messages frame (LEASED, still unread)
  P->>P: verify, drop repeats
  P-->>A: check_inbox reply (HANDED OUT)
  P->>D: ack upTo, ref
  D->>S: read mark, same rules as the send
  D-->>P: acked (ACKNOWLEDGED)
  Note over D,P: stream ends before the ack: unread again, REDELIVERED
```

The proxy acknowledges after it has written the reply to its harness. That covers
`check_inbox` and the replies collected by `send_message` with `wait_ms`.

### Send and receive over HTTP

```mermaid
sequenceDiagram
  participant X as Sender
  participant D as Daemon
  participant A as Recipient
  X->>D: POST /messages
  D-->>X: receipt (ACCEPTED)
  A->>D: GET /inboxes/NAME
  Note over D: marked read while the reply is built (ACKNOWLEDGED)
  D-->>A: messages (HANDED OUT)
  Note over D,A: reply lost: not redelivered, still in history
```

A caller that cannot lose the reply opts in with `GET /inboxes/NAME?lease_ms=N`:
the page is LEASED, not read, and `POST /inboxes/NAME/ack` with the reply's
`lease.ack` marks it read (ACKNOWLEDGED). It reuses the stream's lease
machinery: the mail stays unread and counted in `queued`, a lapsed lease gives
it back in order and wakes whoever waits, and at most one page is out at a
time, so a retry gets the same page. The reply's `lease.page` is that page's
generation: the ack sends it back, and an ack for a page that expired or was
replaced settles nothing. Room mail a lease holds also stops every other
reader (a plain pull, a stream) from reading the room's later posts, so a
saved position never passes leased mail.

```mermaid
sequenceDiagram
  participant A as Recipient
  participant D as Daemon
  A->>D: GET /inboxes/NAME?lease_ms=30000
  D-->>A: messages + lease {ack, page, expiresInMs} (LEASED)
  A->>D: POST /inboxes/NAME/ack {up_to, page}
  Note over D: marked read, journaled (ACKNOWLEDGED)
  Note over D,A: reply or ack lost: unread again after lease_ms, same ids
```

### Through the gateway

```mermaid
sequenceDiagram
  participant App
  participant G as Gateway
  participant D as Daemon
  App->>G: check_inbox
  D->>G: messages frame (LEASED)
  alt the request is still there
    G-->>App: page (HANDED OUT)
    G->>D: ack (ACKNOWLEDGED)
    Note over G: the name's next call waits for this ack
  else the caller hung up
    Note over G: page kept in memory, not acknowledged
    App->>G: next check_inbox
    G-->>App: the kept page, once
    G->>D: ack (ACKNOWLEDGED)
    Note over G,D: gateway restarts first: unread again, REDELIVERED
  end
```

"The request is still there" means the gateway's own request took the page. A
connection that breaks after that can still lose it on the way to the app; then
only `history` has it. Replies collected by `send_message` with `wait_ms` follow the
same rule; the message itself is not sent again. Mail pulled over the HTTP fallback
is acknowledged when it is pulled.

### Reconnect and restart

```mermaid
sequenceDiagram
  participant P as Proxy
  participant D as Daemon
  participant S as SQLite
  Note over P,D: network drop
  D->>D: leases return to the front of the inbox
  P->>D: new /ws, same session
  D->>P: the same ids again (REDELIVERED)
  P->>P: drops the ones it already showed
  Note over P,D: clean stop
  D->>D: gateway drains, sends finish, leases return
  D->>S: full snapshot (PERSISTED)
  D-->>P: closed
  Note over D,S: next start reads the snapshot once
  P->>D: new /ws
  D->>P: unread mail
  Note over P,D: crash instead
  Note over D,S: next start reads agents, rooms and the journal if it is on
```

A session that reconnects within 15 s keeps its lease on the inbox. Another session
of the same name is refused with `inbox_leased` until then.

## When mail leaves

| Mail | Leaves when |
|---|---|
| Unread direct | Its recipient deregisters, or is idle for 24 h (`MENTISCHAT_AGENT_TTL`) with nothing open |
| Read direct | 24 h after it was read (`MENTISCHAT_READ_TTL`), or sooner when memory is full |
| Room | The room passes 1,024 messages or is deleted, or memory is full |

Limits: 1,024 unread messages for each name, 8,192 direct messages and 256 MiB in
all. When full, the oldest read mail goes first, then the oldest room messages.
Unread direct mail is never evicted: the send fails instead.

## Failure matrix

"Off", "normal" and "full" are the journal modes. Persistence is on.

### The daemon stops

| Failure | Off | Normal | Full | Proof |
|---|---|---|---|---|
| Clean stop | All mail returns | Same | Same | `snapshot: a_restart_restores_roster_mail_read_state_history_and_holds`, `mail_journal: a_clean_close_with_the_journal_restores_the_same_mail` |
| Sends in flight during a clean stop | Accepted ones are saved | Same | Same | `mail_journal: every_accepted_send_survives_a_concurrent_close`, `every_accepted_room_send_survives_a_concurrent_close` |
| Crash, unread direct mail | **Lost** | Kept once committed; the last 50 ms or so is **lost** | Kept | `delivery_matrix: a_kill_with_the_journal_off_keeps_agents_and_loses_direct_mail`, `a_kill_with_the_journal_on_keeps_what_was_committed`, `a_kill_under_full_sync_keeps_every_answered_send_and_read` |
| Crash, direct mail already read | Lost from `history` | Stays read once committed; otherwise comes back, same id | Stays read | The same three, `mail_journal: an_unflushed_acknowledgement_redelivers_the_same_id` |
| Crash, leased and not acknowledged | Lost | Returns, same id | Returns, same id | `delivery_matrix: a_kill_returns_only_the_stream_mail_that_was_not_acknowledged` |
| Crash, rooms | Back to the last membership or admin change: later posts are **lost**, posts read since can come back | Kept through the last commit | Retained posts, acknowledgements and signed counters kept | `delivery_matrix: a_kill_under_full_sync_keeps_room_posts_reads_and_counters`, `mail_journal: room_resync_keeps_only_the_acknowledged_stream_prefix_read` |
| Crash, agents and keys | Kept | Kept | Kept | `delivery_matrix: a_kill_with_the_journal_off_keeps_agents_and_loses_direct_mail`, `key_registry: binding_survives_a_restart_and_only_its_key_reclaims` |
| Crash, a signed request sent again | Accepted again: the counter went back with the mail | Refused once the first was committed | Refused | `delivery_matrix` as above, `mail_journal: the_signed_direct_counter_never_goes_backwards_across_a_crash` |
| Crash in the first run after a 0.3 import | Agents and rooms kept, imported direct mail lost | Mail kept once committed | Mail kept | `legacy_import_crash: a_crash_after_a_legacy_import_keeps_newer_state_journal_off`, `a_crash_after_a_legacy_import_keeps_newer_state_journal_on` |
| Journal switched off after a run with it on | Old rows are wiped | | | `mail_journal: a_run_with_the_journal_off_wipes_stale_journal_rows` |

A crash also drops name holds. A signed room post can be accepted again if
a crash loses its counter before commit. Each room update stores the counter
even after the post leaves the retained log.

### The gateway stops

The journal mode does not matter here: the daemon stays up.

| Failure | What happens | Proof |
|---|---|---|
| Caller hangs up after its mail was pulled | Page kept, returned first on the name's next `check_inbox`, once | `gateway_http: mail_pulled_for_a_caller_that_hung_up_is_delivered_next_call`, `parked_mail_is_returned_once_in_the_same_run_and_then_read` |
| Gateway restarts while it keeps such a page | The daemon returns the mail, same id | `gateway_http: mail_parked_for_a_hung_up_caller_survives_a_gateway_restart` |
| Caller of `send_message` with `wait_ms` hangs up, then the gateway restarts | Sent once. The replies it pulled come back, same id | `gateway_http: a_reply_pulled_for_a_hung_up_send_survives_a_gateway_restart` |
| A call is cancelled at the end of the 12 s drain | Same | `gateway_http: a_call_cancelled_by_shutdown_does_not_lose_its_mail` |
| Gateway task panics | Started again after a delay. The daemon keeps serving | `gateway_supervisor: a_gateway_task_that_panics_is_started_again` |
| Gateway port is taken | The daemon serves and the gateway keeps trying | `daemon_process: test_a_busy_gateway_port_leaves_the_daemon_serving` |
| Names after a restart | Bound again on first use, from the stored keys | `gateway_http: a_held_name_binds_on_first_use_after_a_restart` |

### The network fails

| Failure | What happens, in every mode | Proof |
|---|---|---|
| Before the ack | The mail comes back. The proxy shows it once | `client_pull_recovery: a_disconnect_before_the_ack_delivers_the_mail_once`, `stream: unacknowledged_mail_returns_in_order_when_the_stream_ends` |
| The proxy cannot write its reply to the harness | Not acknowledged: the mail comes back | `client_pull_recovery: a_check_inbox_reply_that_cannot_be_written_leaves_the_mail_unacknowledged`, `a_send_message_reply_that_cannot_be_written_leaves_the_pulled_mail_unacknowledged` |
| After the ack | It stays read | `client_pull_recovery: a_disconnect_after_the_ack_delivers_the_mail_once` |
| The `acked` reply is lost | The proxy warns and drops the repeat | `client_ack_receipt: a_refused_or_lost_ack_is_reported`, `client_pull_recovery: a_rejected_ack_is_reported_and_the_redelivery_is_deduplicated` |
| The reply to an HTTP pull is lost | **Not redelivered.** Read it with `history` | `delivery_matrix: a_lost_pull_reply_leaves_the_mail_only_in_history` |
| The reply to an HTTP pull with `lease_ms` is lost | The page is held, not read. A retry returns the same page; unacknowledged mail is unread again after `lease_ms` | `delivery_matrix: a_lost_leased_pull_reply_returns_the_mail_to_the_next_pull`, `pull_lease: test_unacknowledged_mail_returns_after_the_timeout`, `test_retry_returns_the_same_page_and_never_skips_one`, `test_lapsed_lease_wakes_a_parked_pull` |
| The socket dies during a send | The same signed request goes once over REST, so it cannot be applied twice | `client_stream: a_send_on_a_dead_socket_is_replayed_over_rest_once` |
| The sender key cannot be looked up | The mail is held, unacknowledged, until it can be verified | `client_pull_recovery: a_key_lookup_outage_holds_the_mail_until_it_can_be_verified` |

### Requests repeat

Choose a fresh `idempotency_key` before sending. Reuse it after a timeout with
the same sender, destination, signing mode and exact body. The key is a
case-sensitive, nonblank string of at most 128 UTF-8 bytes. Each registered
sender retains the newest **128** accepted keys for **five minutes** from
first acceptance. Retries do not extend the window. Oldest keys fall out first.
Expiry, eviction or deregistration lets a fresh send reuse the key.

This applies to direct and room mail through MCP, `POST /messages`, each
batch item, WebSocket `send` and signed room sends. The first receipt includes
the original notification hints. A hit adds `repeat: true` and causes no wake
or delivery. A client's optional `wait_ms` still makes a separate inbox pull.
With the journal on, the key digest, request digest and receipt commit with
the message and recover together. Normal sync can lose an uncommitted batch
on a crash. Without journaling, keys live only until the daemon exits.

The key travels **outside** the signed payload to keep existing envelopes
verifiable by older readers. Every signed retry must verify against the current
sender key. A matching retry can return the receipt even at an old counter.
It does not advance the counter. A cache miss still requires a fresh counter.
An intermediary able to modify a request could strip or substitute the key,
or attach one to a signed send before it lands. Use a trusted connection.
The key provides no authentication or protection against malicious replays.

`client run` and `client stream` generate a key per call and keep it on
internal retries. Supply your own to retry across calls. For secure rooms
keep the same client state, which saves the original ciphertext for explicit
retries. Re-encrypting creates a different wire body.

| Failure | What happens | Proof |
|---|---|---|
| The same unkeyed signed request twice | The second fails `stale_counter` | `signed_direct: forged_replayed_and_keyless_direct_sends_are_refused` |
| A keyed send loses its reply | Retry returns the first receipt, including after a journal commit and restart | `idempotency: lost_reply`, `restart_restores_direct_and_room_receipts` |
| A key is reused for another body or target | HTTP 409 `idempotency_conflict` | `idempotency: sender_scope_conflicts_eviction_and_expiry` |
| A new call omits the original key or it has expired | Can deliver twice. Check `history` first | `idempotency: sender_scope_conflicts_eviction_and_expiry` |
| The same signed remote request twice | The second is refused | `remote: a_signature_is_good_once_for_one_request_in_the_window` |
| An ack from a replaced stream | Ignored | `session_lease: a_stale_ack_from_a_displaced_stream_is_ignored` |

### SQLite fails

| Failure | Off | Normal | Full | Proof |
|---|---|---|---|---|
| Direct send cannot be committed | Not written, so not noticed | Accepted, kept in memory, tried again. `ready: false` | Fails `storage_unavailable` and is taken back, unless the recipient already took it | `mail_journal: a_failed_commit_is_retried_idempotently`, `a_failed_commit_fails_the_send_under_full_sync_only` |
| A key reaches a daemon older than 0.6.0 (no `idempotency` in `GET /health` `features`) | The 0.6 client refuses the send with `idempotency_unsupported`; a 0.5 proxy never sees the field, because the daemon's `tools/list` omits it | `client_idempotency: an_explicit_key_is_refused_by_a_daemon_without_the_feature`, `only_the_new_client_advertises_the_key` |
| Ack cannot be committed | Not written | Read in memory, tried again. A crash first brings it back | Read in memory, tried again. The reader is told: the pull reply (HTTP `GET /inboxes/{agent}`, MCP `check_inbox`, and the stream-backed `check_inbox` of `client run`) has `warnings: ["ack_not_committed: ..."]`, and a WebSocket `acked` receipt has `warning`. The mail is still delivered, and a crash first brings it back | `mail_journal: an_unflushed_acknowledgement_redelivers_the_same_id`, `ack_uncommitted: a_pull_warns_when_the_acknowledgement_could_not_be_committed`, `the_http_pull_reply_carries_the_warning`, `the_mcp_check_inbox_result_carries_the_warning`, `a_stream_ack_receipt_carries_the_warning`, `client_ack_receipt: an_acked_warning_is_kept_for_the_reader_and_taken_once` |
| Room or agent change cannot be stored | Applied in memory, `persisted: false`, tried every 2 s. A plain `create_room` is undone | Same | Same | `persist_health: a_failed_create_is_reported_rolled_back_and_safe_to_retry`, `a_failed_update_degrades_health_and_reconciles_to_restart`, `persist_wire: rest_replies_carry_persisted_false_only_when_the_write_failed` |
| The journal falls far behind | | Operations are dropped, then the journal is rewritten from memory | Same | `mail_journal: a_full_queue_drops_ops_and_resyncs_from_memory` |
| The clean-stop snapshot cannot be written | The stop retries for 8 s. If the database stays locked, unread mail is **lost**: the log says how many (a count, `unread message(s) lost`) and the exit code is 1 | Committed mail is kept; exit 0 | Kept | `shutdown_save: a_stop_that_never_saves_exits_non_zero_and_counts_the_lost_mail`, `a_lock_released_midway_lets_the_stop_save_and_exit_zero`. Journal: `delivery_matrix: a_stop_that_cannot_save_keeps_the_mail_the_journal_committed` |
| The store cannot be opened | The daemon does not start | Same | Same | `daemon_process: test_unopenable_state_files_refuse_to_start` |

### Consumers are slow, and mail ages

| Failure | What happens, in every mode | Proof |
|---|---|---|
| A stream does not acknowledge | Pushing stops at 1,000 messages or 4 MiB | `stream: at_most_the_window_is_in_flight_until_acknowledged`, `the_window_is_also_a_byte_budget` |
| The proxy cannot keep up | It closes its stream, and the mail returns | `client_stream_backpressure: a_push_flood_closes_the_stream_instead_of_growing` |
| The shared ring goes round before a local stream reads a record | The client drops that push unacknowledged and reconnects without the ring for 60 s; the mail comes again inline, once | `local_ring_stale: an_unreadable_record_ends_the_stream_and_the_message_comes_again_inline` |
| A room moves past a slow member | Oldest posts go. The member gets a `skipped` count | `rooms: a_full_room_pushes_out_the_oldest_and_tells_the_laggard_what_it_missed` |
| Mail is never read | It waits as long as its recipient stays | `retention: unread_mail_waits_as_long_as_its_recipient_stays` |
| An agent goes idle for a day | It leaves the roster, and its unread mail goes too | `retention: idle_agents_drop_off_the_roster_with_their_unread_mail` |
| Memory is full of unread mail | The send fails `storage_full` | `budget: unread_direct_mail_is_never_evicted_so_a_full_budget_fails_storage_full` |
| Mail leaves memory | Its journal row goes too | `mail_journal: mail_pruned_from_memory_is_deleted_from_the_journal` |

## Which mode to use

- **Off:** chat you can afford to lose in a crash.
- **Normal:** survives a killed daemon, apart from about the last 50 ms. Little cost.
- **Full:** use it when an accepted message must not be lost. Each send and ack
  waits for the disk.

Full sync rewrites each affected room once per batch. If that write fails,
the send returns `storage_unavailable`. The post may already be visible to
members and the journal retries it. Read failures use the same acknowledgement
warnings as direct mail.
