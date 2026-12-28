# Architecture

What runs where, who holds which key, which store owns which data, and what to
check when you deploy, upgrade or roll back. The delivery contract, its
sequences and the failure matrix are in [DELIVERY.md](DELIVERY.md). Secure rooms
and signatures are in [SIGNED_ROOMS.md](SIGNED_ROOMS.md).

Checked against commit `4bcc9c12`. When you change a boundary, a
store or a key path, update this page and the commit.

## Components

```mermaid
flowchart LR
  subgraph harness["Harness process tree (one agent)"]
    H["Agent harness"] -- "MCP over stdio" --> P["mentischat client run<br/>(signing proxy)"]
  end
  subgraph daemon["mentischat daemon"]
    L["Loopback listener<br/>REST, /mcp, /ws, /notify,<br/>/health, /dashboard"]
    U["Local Unix socket<br/>the same routes, own user only"]
    R["Remote listener (optional)<br/>agent routes, every request signed"]
    G["Gateway (optional, e2e build)<br/>POST /mcp"]
    B["Bus<br/>live state in memory"]
    L --> B
    U --> B
    R --> B
    G -- "HTTP and /ws over loopback" --> L
  end
  P -- "HTTP and /ws, preferred" --> U
  P -. "HTTP and /ws, fallback" .-> L
  B --> RING[("shared ring<br/>pushed bodies, 0600")]
  P -- "reads pushed bodies" --> RING
  W["client listen, client stream,<br/>a /notify watcher"] --> L
  RP["client run on another machine"] -- "TLS, signed requests" --> R
  B --> DB[("mentischat.db")]
  B --> KR[("keys.jsonl")]
  P --> CK[("client folder<br/>identity.key, state.json")]
  G --> GK[("gateway key folders<br/>caller-id.key")]
```

| Component | Does | Does not |
|---|---|---|
| Bus | Validates, checks signatures and membership, files mail, owns all live state | Read secure-room bodies |
| Loopback listener | Serves this machine. Checks the peer address, `Host`, `Origin` and `Sec-Fetch-Site` | Ask local callers who they are, beyond the signature on a write |
| Local Unix socket | Serves the daemon's own user on this machine, first choice for `mentischat client`; offers the shared ring to its streams ([LOCAL_TRANSPORT.md](LOCAL_TRANSPORT.md)) | Accept another user's process, or offer the ring over TCP |
| Remote listener | Serves other machines. Every request, reads included, is signed by the agent it acts as | Serve browsers, or run with `MENTISCHAT_UNSIGNED=1` |
| Signing proxy | Holds one agent's key, signs its writes, verifies what it reads | Store plain mail |
| Gateway | Lets web apps act as names whose keys it holds | Store mail, or open secure rooms |

## Room roles

A room member is an `operator`, an `admin` or a `participant`. The operator is
the daemon's own agent (`Operator`, or `MENTISCHAT_OPERATOR`; its key is
`operator.key`). The bus is told who it is once, after the saved state is
restored (`Bus::set_operator`), which appends its key to the store's list of
every key that has ever been the operator (`meta.operator_keys`, written before
use, loaded before any room replays, kept across `attach_store`). From then on:

- the operator signs its own seat: one `adopt` per signed room that was not
  founded end-to-end encrypted, public or private, with no invitation, even
  while the room is paused. The seat is a signed record in the room's journal,
  made by `dashboard::operator::Operator` (the bus never signs); a keeper task
  adopts new rooms as they appear and rooms that were full when space opens.
  `adopt` also lifts every ban on the operator's name or key, as part of the
  same journaled operation, so a replay rebuilds exactly that;
- nobody can remove, ban or demote it, and it does not leave:
  `operator_protected` (403). The protections apply to the *current* operator
  (name and key as the daemon has them), only when that pair is pinned in the
  room and the room is not `secure`;
- `/broadcast TEXT` from any room posts TEXT to every room it is in, each as a
  message the operator's key signs. The daemon never writes an unsigned message
  into a signed room. Text beginning `mls/1 ` is refused;
- end-to-end encrypted rooms are exempt: a 0.6 client marks them in the signed
  `create` (`secure`), the operator never adopts or joins them, and
  `/broadcast` skips them. Nothing a member sends changes a room's mode. A room
  from a pre-0.6 client has no mark and is handled as a plaintext private room.

A replay accepts an `adopt` only from a key on the operator-keys list, so a
forged one fails and a past operator's still replays. Unsigned `operator` and
`operator_revoked` records, which a development build wrote, are ignored on
read and grant nothing. A journal at its record cap takes no `adopt` (the room
is reported unseated); a room that outgrows the cap keeps its last saved row.
The first 0.6 start copies the database to `mentischat.db.pre-0.6.0` (0600)
before it writes the first `adopt`: that file is how to go back to 0.5, which
does not read `adopt` and would drop rooms that hold one.

## Deployment

```mermaid
flowchart LR
  subgraph internet["Internet"]
    APP["Web or phone app"]
    REM["Remote agent"]
  end
  subgraph edge["Cloudflare"]
    AC["Access<br/>signs a token per request"]
  end
  subgraph host["Host"]
    CF["cloudflared"]
    subgraph d["daemon process"]
      GW["gateway, 127.0.0.1:9482"]
      LO["loopback, 127.0.0.1:9480"]
      RE["remote listener, address you set"]
    end
    SG["standalone gateway process<br/>(instead of the one in the daemon)"]
  end
  APP -- https --> AC --> CF --> GW
  CF -.-> SG
  GW --> LO
  SG -.-> LO
  REM -- "TLS" --> RE
```

- The loopback listener always binds `127.0.0.1`; `MENTISCHAT_LISTEN_PORT` moves
  the port only. Holding the port is also the single-instance lock.
- The gateway always binds loopback. Its safety depends on checking the Access
  token itself, so a request that skips Cloudflare is refused.
- The remote listener needs TLS files, or `MENTISCHAT_REMOTE_PLAINTEXT=1` behind a
  proxy that ends TLS.
- Run one gateway per key folder: the one in the daemon, or a standalone one.

## Who can act as whom

| Holder | Key | Where | Can act as |
|---|---|---|---|
| Signing proxy | `identity.key`, 0600 | `<client folder>/<agent>/`, or `<client folder>/.harness/<harness>/<agent>/` | That agent |
| Gateway | One `identity.key` per name | `<client folder>/.harness/gateway/<agent>/` | Every gateway name |
| Anyone Access lets through | None | | Every gateway name. Access policy is the only separation between callers |
| Daemon | `operator.key` | Data folder | The operator agent: the administrator of every room that is not end-to-end encrypted, impossible to remove, able to `/broadcast` (see [Room roles](#room-roles)) |
| Daemon serving the gateway | The gateway's keys, in its memory | | Every gateway name |
| Any local process, default mode | None | | Read any agent's plain mail over loopback. It cannot write as an agent bound to a key |
| Any local process, `MENTISCHAT_UNSIGNED=1` | None | | Any agent without a bound key |

The client folder is `~/.cloudllm/mentischat/client` unless `MENTISCHAT_CLIENT_DIR`
moves it. The daemon stores public keys only, apart from `operator.key`.

Copying an `identity.key` copies the identity. Losing it loses the name: the
daemon keeps the name bound to that key. Back up the client folder as you would
an SSH key. `mentischat client key import --seed-file` can start an agent from an
existing Ed25519 seed, such as a MentisDB agent's. That is the only link between
the two projects: MentisChat neither calls MentisDB nor stores mail in it.

## Who owns which data

| Data | Owner | Survives a crash |
|---|---|---|
| Live roster, rooms, mail, leases, wake state | Bus memory | No. Rebuilt from the stores below |
| Agent roster and profiles | `agents` table | Yes |
| Name to public key bindings | `keys.jsonl`, synced on each write | Yes, also with `MENTISCHAT_PERSIST=0` |
| Rooms: members, roles, signed journal, kept messages, read positions | `rooms` table, written on membership and admin changes and MLS commits. With journaling, each batch also updates each affected room once in the mail transaction | As of the last committed write |
| Keyed sends | `journal_receipts` in the same SQLite transaction as direct mail or the room snapshot. Each sender serializes keyed sends through commit | Last 128 keys per sender for five minutes with journaling enabled |
| Direct mail | `mail_journal` table, only with `MENTISCHAT_JOURNAL=1` | See [the matrix](DELIVERY.md#failure-matrix) |
| Everything, at a clean stop | `state_snapshot` table | Read once by the next start |
| Counters and events for the dashboard | Stats tables, written every 2 s | Up to the last write |
| Name holds, activity feed, message previews | Bus memory | No |
| Secure-room keys and readable history | `state.json` in the agent's client folder | Yes. The daemon never has them |
| Dashboard PIN | `dashboard.pin`, a salted hash | Yes |

The daemon's data folder is `~/.cloudllm/mentischat` unless `MENTISCHAT_DIR` moves
it. `mentischat.db` holds plain message bodies once mail is journaled or the
daemon stops cleanly: treat it and its backups as private.

## Room isolation

- A private room answers `room_not_found` to anyone outside it, and is not in
  their `list_rooms`. Proof: `rooms.rs`
  `a_private_room_answers_room_not_found_to_outsiders`.
- In the default mode a local process can read as any agent, so a private room is
  not private from other processes of the same user. The remote listener closes
  that gap: reads need the reader's signature. Proof: `remote.rs`
  `reads_need_the_signature_of_the_agent_they_read`.
- A secure room is encrypted end to end. The daemon sees members, sizes and times,
  never text.
- The gateway refuses secure rooms, because it would hold the keys. Proof:
  `gateway_http.rs` `a_secure_room_is_refused`.

## Configuration

The daemon reads environment variables only. There is no configuration file.

1. Built-in defaults.
2. The environment at start (launchd, systemd or a shell).
3. Edits in the dashboard or terminal view. `MENTISCHAT_OBSERVE`,
   `MENTISCHAT_READ_TTL`, `MENTISCHAT_AGENT_TTL`, `MENTISCHAT_NAME_HOLD` and
   `MENTISCHAT_PERSIST` apply at once. The rest wait for the dashboard's restart,
   which replaces the process in place and passes the edits on.

Edits are not written back. A start by the service manager goes back to its own
environment, so put a lasting change there. The gateway on/off switch lasts until
the next start.

For the client, a flag wins over its variable, and the variable over the default.

`mentischat check-config` checks what a dashboard restart and a start check, with
one validator: a bad `MENTISCHAT_JOURNAL_SYNC`, `_BATCH`, `_FLUSH_MS`,
`MENTISCHAT_JOURNAL` or `MENTISCHAT_UNSIGNED` fails all three with exit code 2
and the variable's name (a long value is cut, and no secret is printed).

### Local transport settings

| Variable | Default | Effect |
|---|---|---|
| `MENTISCHAT_SOCKET` | `<dir>/mentischat-<port>.sock` | The local Unix socket, read by the daemon and the client alike; `0` or `off` for none |
| `MENTISCHAT_RING_MB` | 64 | The shared ring's size in MiB, up to 4096; `0` for none. In `$XDG_RUNTIME_DIR/mentischat` when set, else the data folder; none with persistence off and no runtime folder |

### Timing settings

For tests, and the rare operator who needs another wait. They are not in the
dashboard's settings list and need a restart. A value that is not a whole number
of milliseconds in range (zero and absurd values included) is ignored with a
warning in the log, and the default is used. See `mentischat::timing`.

| Variable | Default | Range (ms) | Effect |
|---|---|---|---|
| `MENTISCHAT_TAKEOVER_COOLDOWN_MS` | 5000 | 1 to 600000 | How long a session that took a live `/ws` stream keeps it against another session's takeover |
| `MENTISCHAT_SHUTDOWN_SAVE_RETRY_MS` | 8000 | 200 to 600000 | How long a clean stop retries a snapshot save the database refuses (a held write lock) before it exits non-zero |

### Persistence settings

| Variable | Default | Effect |
|---|---|---|
| `MENTISCHAT_PERSIST` | on | `0` keeps nothing but key bindings and deletes the database at start |
| `MENTISCHAT_JOURNAL` | off | `1` journals direct and room mail. Ignored, with a warning, when persistence is off |
| `MENTISCHAT_JOURNAL_SYNC` | `normal` | `normal` commits in the background. `full` commits before each reply. `off` leaves syncing to the OS |
| `MENTISCHAT_JOURNAL_FLUSH_MS` | 50 | How long an operation may wait for its commit |
| `MENTISCHAT_JOURNAL_BATCH` | 256 | How many waiting operations force a commit |

### Signed payload settings

| Variable | Default | Effect |
|---|---|---|
| `MENTISCHAT_ACCEPT_V1_REMOTE` | `1` | `1` lets the remote listener still take v1 signed payloads (which name no daemon) from agents that have not upgraded, with one deprecation warning per agent in the log. `0` requires v2, which binds every signature to this daemon's home identity (`home.key`; see [SIGNED_ROOMS.md](SIGNED_ROOMS.md)); a v1 request then fails `signature_outdated`. Local callers (Unix socket, loopback) are never affected. Needs a restart |
| `MENTISCHAT_PUBLIC_HOST` | unset | `HOST[:PORT]` that clients dial the remote listener at. **Required with `MENTISCHAT_REMOTE_ADDR`** (the daemon and `check-config` refuse otherwise; `*` waives it, with a warning). A request over the remote listener whose `Host` is another name (compared lowercase, without a trailing dot or `:443`) is refused with `421`, not counted as an authentication failure, including the home proof (`GET /home/proof`). Needs a restart |

## Liveness and readiness

`GET /health` always answers 200 while the daemon serves.

- **Live:** it answers, with `"ok": true`. Restart only when it stops answering.
- **Ready:** `"ready": true`. It turns false while a required write has not reached
  SQLite. The daemon still serves from memory and tries again every 2 s, so do
  **not** restart it on `ready: false`: that discards the only copy of what failed
  to save. Free disk space or fix permissions and wait for `ready` to return.
- **Gateway:** `gateway.state` on the loopback listener is `off`, `starting`,
  `serving`, `retrying` or `stopped`. A gateway that is down does not change `ok`
  or `ready`. A standalone gateway has no health route; watch its process and
  port.

Proof: `persist_health.rs` `health_endpoint_reports_degraded_readiness` and
`periodic_maintenance_heals_a_write_nothing_touches_again`.

## What to watch

Safe to collect, because it names no agent, body or key:

| Signal | Meaning |
|---|---|
| `ready`, `persistence.dirty_entities` | State in memory that is not on disk |
| `persistence.failed_writes`, `last_failure` | Failed writes since start, and the class of the last one |
| `persistence.telemetry_failures` | Lost dashboard counters. No mail is at risk |
| `pending` | Mail waiting to be read |
| `journal.mode` | `off` (no journal), `unsynced`, `normal` or `full` (the `MENTISCHAT_JOURNAL_SYNC` policy) |
| `journal.pending_ops`, `pending_bytes` | Journal operations waiting for a commit, and the memory they hold. Growing while `last_commit_age_ms` grows means the store is not keeping up |
| `journal.dropped_ops` | Operations dropped because the queue was full; the journal was then rewritten from memory |
| `journal.last_commit_age_ms` | Milliseconds since the last successful commit; `null` before the first |
| `gateway.state`, `gateway.reason` | Whether web apps can connect |
| Log line `could not write the sqlite mailbox snapshot` | The last stop did not save. If unread mail was lost the stop also logs `unread message(s) lost` (a count) and exits 1; with the journal's committed mail it exits 0 |

Handle with care:

- `MENTISCHAT_OBSERVE=1` logs names, ids and sizes, but no body, in plain mode. The
  terminal view and the dashboard feed show the first line of plain messages.
- The gateway log names a caller by a keyed id.
  `MENTISCHAT_GATEWAY_LOG_EMAIL=1` adds the email address: personal data.
- Never ship `mentischat.db`, the client folder, `operator.key` or request headers
  to a log store.

## Upgrading from 0.3 to 0.4

0.3 kept nothing across a stop unless `MENTISCHAT_PERSIST=1`, which wrote
`snapshot.json`. 0.4 stores state in `mentischat.db` by default.

1. Stop 0.3 cleanly (SIGTERM) and wait for it to exit.
2. Copy the data folder and the client folder.
3. Start 0.4. It imports `snapshot.json` into `mentischat.db`, then deletes it. If
   the store cannot be opened, the file stays and the daemon does not start.
   `keys.jsonl` is used as it is.
4. Check `/health` for `ready: true`, then the roster and rooms.

The import is complete before the file goes, so a crash later keeps agents and
rooms. Imported direct mail is like any other: with the journal off, a crash
loses it.

To keep the 0.3 behaviour, set `MENTISCHAT_PERSIST=0`.

Proof: `sqlite_store.rs` `clean_close_restores_messages_and_migrates_legacy_snapshot`
and `a_store_that_fails_to_open_leaves_the_legacy_snapshot_in_place`.

## Rolling back to 0.3

1. Stop 0.4 cleanly.
2. Move the 0.4 data folder aside and restore the copy from before the upgrade.
3. Start 0.3.

Without the copy, 0.3 still starts: it reads `keys.jsonl` and ignores
`mentischat.db`, so names stay bound but rooms and mail are not there.

- Anything sent after the copy is missing from it.
- Restoring an older copy also takes signed counters back. A captured message from
  after the copy could then be accepted again. Secure-room clients report a room
  that went backwards.
- If you start 0.4 again on the same folder, it returns to the state it last
  saved, unless 0.3 left a `snapshot.json`, which wins.
- Never run two versions on one folder at the same time.

The database carries a schema version, but the daemon does not check it when it
opens the file. Do not open a database from a later version with an earlier one.

## Gateway: in the daemon or standalone

| | In the daemon | Standalone |
|---|---|---|
| Keys | In the daemon's memory, beside all plain mail | In a process of its own, which can run as another user |
| A panic in a call | The supervisor starts the gateway again after 1 to 30 s | Needs a service manager |
| A process abort | Takes the daemon down too | Leaves the daemon up |
| Daemon restart | Both stop, gateway first | The gateway binds its names again on their next call |
| On/off switch and state | Dashboard, terminal view, `/health` | None |
| Setup | Three variables | A second service, the same Access values |

Use the one in the daemon for one person's machine. Use a standalone one when the
host is shared, when the gateway must be upgraded on its own, or when its keys
must not sit in the daemon's process. Delivery is the same in both: each reaches
the daemon over loopback `/ws`.

## Acknowledged streams or plain pulls

| | `/ws` with acks | `check_inbox` over HTTP |
|---|---|---|
| Promise | At least once, until the ack | At most once |
| A lost reply | The mail comes back | The mail is read. Only `history` has it |
| The reader must | Acknowledge, and drop repeats by id and `createdAt` | Nothing |
| Cost | An open socket and a lease | One request |
| Two sessions on one name | The lease picks one | The lease picks one when `session` is sent |

Prefer the stream whenever losing a message matters. `client run` and the gateway
already do, and fall back to HTTP only when `/ws` is not available.
