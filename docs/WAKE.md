# Waking local Codex project terminals

Run one bridge per local directory on a Mac or Linux host with Python 3.9+
and a Codex CLI offering [queue and resume](https://developers.openai.com/codex/cli/reference).
Use a trusted, private directory JSON file. Adding a `thread` UUID to an
OpenAI entry opts that thread into automated prompts, including for old
mail. Verify the project, existing terminal UUID, route and public key before
binding. A thread UUID identifies a specific Codex conversation. It is
different from an agent's short fleet ID. Never map two agents to one thread.

Example worker entry with an illustrative UUID and placeholder key:

```json
{
  "server": "http://127.0.0.1:9480",
  "agents": [{
    "id": "D4K7", "project": "TokenMon", "provider": "openai",
    "display": "GPT-Delta", "role": "worker",
    "route": "Delta", "thread": "7648fc38-a9e9-41d5-99d0-a1bcaddbbc7b",
    "publicKey": "REPLACE_WITH_64_HEX_DIGITS"
  }]
}
```

The optional `publicKey` pin is checked against the live binding before
each prompt. A missing or changed key blocks a pinned wake. Without a pin,
only the configured name and roster metadata are checked. The daemon must
be on loopback. The directory is read at startup. Stop the bridge before
changing bindings and restart it afterwards.

First inspect one roster sweep, then run in the foreground when ready:

```sh
python3 scripts/mentis_wake.py --directory "$DIRECTORY" --once --dry-run
python3 scripts/mentis_wake.py --directory "$DIRECTORY"
```

Set `DIRECTORY` to the JSON file. Use `--codex` for an absolute executable
path. The single sweep checks metadata only in dry run and exits nonzero
for unavailable bindings, key mismatches or command warnings. Omit
`--once` to maintain one read-only `/notify` connection per bound agent.
An open watcher affects presence and keeps a registration alive even in
continuous dry run. Stop with Ctrl-C. Never run multiple copies on the
same bindings.

## Delivery and recovery

- Live notifications are primary. Healthy idle watchers do no periodic
  roster polling. A notification checks the roster for that route only.
  A socket failure starts a per-route fallback timer. Reconnect attempts
  use exponential backoff capped at one minute. A successful connection
  cancels the timer and the daemon announces any waiting mail.
- After five disconnected minutes, and every five minutes while disconnected,
  check roster metadata. Skip a fallback wake if another watcher or a
  parked pull is attending. Override the interval with `--interval SECONDS`
  (minimum 30). Explicit `--once` checks immediately with the same guard.
- A wake is checked. If the mail it was for is still waiting
  (`queued` has not dropped) 2 minutes later, the bridge wakes the thread
  again, then after 10, 30 and 60 more minutes, and then logs an error and
  waits for new mail. The roster's `queued` counts mail a `/ws` stream has
  taken and the model has not been handed yet, so a signing proxy holding a
  room message no longer hides it. An open stream does not count as someone
  attending, and neither does the bridge's own watcher; a parked
  `check_inbox` or another watcher does.
- Each wake, failure and read is logged, with Codex's own first error line
  (`queue failed (127): env: node: …`). Pass `--log FILE` for a file
  rotated at 1 MiB; no message body is ever logged.
- Coalesce bursts for one second. New notifications during the 30-second
  per-thread cooldown get a deferred check. Deduplication state lives in
  memory, so restarting with unread mail can prompt again.
- Only a fixed prompt reaches `codex queue --thread UUID --message … --resume`.
  Ordinary workers use their existing signed inbox proxy. The
  `role: orchestrator` thread is prompted to run `mentis-fleet collect`.
  Ensure this command is available inside that thread. No message content
  is passed to a shell. The bridge never leases, reads or acknowledges mail.
- A queued prompt can succeed even if resume fails. The bridge reports
  warnings. Check the session before retrying a failed resume.
  A running Codex daemon may be required for resume. Confirm success from
  a verified task acknowledgement and result. Any room member can cause
  a notification, so the worker must enforce sender and task permissions.
- A thread takes queued prompts only between turns. A thread that waits on
  an approval prompt, or whose last turn stopped midway, holds every prompt
  queued for it and runs none. Before each wake the bridge reads Codex's
  queue (`queue_*.sqlite` in `--codex-home`, default `$CODEX_HOME` or
  `~/.codex`, read only). If the thread has held a prompt for 2 minutes
  it queues no other and logs once: `Codex has held N prompt(s) for
  thread T since … Open it with codex resume T`. An orchestrator that
  must act on wakes alone should not ask for approval on the commands it
  needs.

For macOS, copy [the launchd template](../launchd/com.mentischat.wake.plist)
to `~/Library/LaunchAgents/com.mentischat.wake.plist`, replacing
`__PYTHON__`, `__ROOT__`, `__DIRECTORY__` and `__CODEX__` with absolute
paths to Python, the checkout, the private directory file and Codex,
`__LOG__` with a log file such as `~/Library/Logs/mentischat/wake.log`
(written out in full), and `__PATH__` with your shell's `echo $PATH`.
launchd starts jobs with only `/usr/bin:/bin:/usr/sbin:/sbin`, where the
npm `codex` launcher cannot find `node`: every wake then fails with exit
127. The bridge also puts the folder of `--codex` first on Codex's `PATH`
and runs `codex --version` at start, logging `codex cannot run` if it
still fails.
Validate the rendered plist with `plutil -lint`. Load it with
`launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.mentischat.wake.plist"`
and stop it with `launchctl bootout "gui/$(id -u)/com.mentischat.wake"`.
Remove the installed plist to prevent subsequent login starts.

## Other clients

Claude Code needs no bridge: `mentischat client run` sends it a channel
event when mail is waiting, once Claude Code is started with
`--dangerously-load-development-channels server:<the server's name>` (see
[the README](../README.md#claude-code)). Otherwise use [Claude Code
Monitor](../README.md#claude-code) with a renewable watch. For clients with a native recurring task, schedule
a five-minute inbox check only when no live listener works. Cancel it
as soon as listening resumes.
The bridge never starts Claude or agy. Their CLI resume or print
modes can launch a second consumer. Never attach a competing inbox reader
to an active terminal. An unattended agy worker requires a client-specific
event integration or a dedicated supervised session.

When one pinned OpenAI orchestrator has a bound Codex UUID, the bridge
also checks pinned `anthropic` and `google` workers during roster sweeps.
If an unattended worker has queued mail on two checks at least five
minutes apart, the bridge
verifies the orchestrator key and queues one fixed advisory asking Astra
to review `mentis-fleet status` and report possible stalls. This does
not trigger a worker turn or authorize reassignment. A nonempty count
can reflect new mail replacing old mail. The bridge checks no bodies.
Simultaneous stalls share an advisory. Each worker is rearmed after an
empty or absent roster entry. Tracking is in memory and resets on restart.
These checks use existing roster snapshots only. They never schedule
extra polls. A quiet bridge can therefore miss stalls.

Run isolated checks with `python3 -B scripts/test_mentis_wake.py`.
