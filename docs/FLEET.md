# Talk to one Astra coordinator

Ask by project. For example, “Get read-only release status for FrostWire and
DiarioBitcoin. Summarize blockers.” One dedicated Codex conversation delegates
through signed MentisChat direct messages. Project terminals keep their own
context, credentials, approvals and inboxes. This is optional local tooling
for a trusted single-user machine. Anyone with access to this OS account
can use its keys and local task database.

## One-time setup

Use Python 3.9+, a local MentisChat daemon and signed client, and Codex CLI
with GPT-6.3 Astra, queue and resume available. Commands below assume
`~/.local/bin` on PATH. The checkout must stay in place. Inspect changes
to the checkout before using linked commands or restarting a service.

```sh
python3 scripts/install_fleet.py
mentis-fleet enroll
python3 scripts/bootstrap_astra.py
mentis-fleet status
```

The installer links three commands and the Codex skill, preserving existing
configuration. Enrollment creates the **new** Astra key under harness
`fleet`. The bootstrap performs one model turn, saves the resulting Codex
thread UUID privately and refuses a second binding. Alternatively open
`mentis-fleet astra` interactively and have that thread run
`mentis-fleet enroll --bind`. Never bind a worker thread to Astra.

- Open or resume the dedicated conversation with `mentis-fleet astra`.
  When resuming a bound thread, the launcher supplies the dedicated
  astra_fleet stdio MCP server using session-only Codex overrides. Its
  tools support status, dispatch, collect, tasks, answer and voice-reply.
  No generic command execution or name management is exposed. For a thread
  started without this launcher, including a cold queue resume, client
  overrides may be absent. Open the bound conversation with the launcher
  to use those tools. A new configuration does not resolve an already
  pending approval.
- In another Codex conversation ask the mentis-fleet skill to relay your
  request. Restart the client if it has not discovered the new skill.
  From a shell use `mentis-fleet ask "Summarize TokenMon blockers"`.
  The answer appears in Astra. For the caller, use
  `mentis-fleet result TICKET` with the printed ticket. A null answer can
  indicate a pending tool approval. Review the same Astra conversation.
  A successful queue does not guarantee a turn ran. Do not retry blindly.
- For [mobile voice](VOICE.md), select that same conversation on a paired
  host. Cloudflare is optional. The gateway requires a compatible MCP client.
  For the restricted gateway add the route ChatGPT-Voice under project Fleet,
  provider service and role voice. Independently verify and pin its public
  key before responding. Only reply to verified direct status requests.
- Keep native client approvals. A sandbox may require permission to access
  the private directory, loopback daemon or Codex queue. Use a terminal for
  initial setup and for approvals. Do not disable sandboxing.

## Project enrollment

Create each mapping once. Examples for a fresh local directory follow.

```sh
mentis-fleet add DiarioBitcoin openai DiarioAstra --role lead --cwd ~/workspace/diariobitcoin.com
mentis-fleet add DiarioBitcoin anthropic DiarioOpus --role review --cwd ~/workspace/diariobitcoin.com
mentis-fleet add DiarioBitcoin google DiarioNeon --role research --cwd ~/workspace/diariobitcoin.com
mentis-worker DiarioBitcoin openai --dry-run
```

Use existing routes when present. [Worker enrollment](WORKERS.md) covers
existing terminals, new interactive workers, the optional agy workspace
configuration, wake instructions and replies. A directory slot is not a
running worker. For existing workers, check the expected public key with
the owner before `mentis-fleet pin ROUTE`. This trusts the current binding
on first use. For Codex, bind only the correct thread from inside the
worker session using `mentis-fleet bind ROUTE`. Never infer UUIDs from
project paths. Signed but unpinned, unsigned, missing and provider-mismatched
entries cannot receive automatic tasks.

The private file defaults to `~/.cloudllm/mentischat/directory.json`.
Keep permissions at 0600. Use MENTISCHAT_DIRECTORY for other directories,
including in the dashboard daemon's environment. The local dashboard
groups live registrations. It never exposes thread UUIDs or pins. Six-character
IDs and display labels resolve to existing routes. Keep old entries and
never recycle IDs. A model upgrade does not change the ID. Stop the watcher
before a deliberate rebind. Reconcile old mail, verify keys independently
and update only the private binding. A directory change never deregisters
a name. Pins check current roster state, not an atomic recipient-key guarantee.
Direct mail is signed, not confidential from the daemon.

## Notifications

After verifying thread bindings and any existing backlog on macOS, use
`python3 scripts/install_fleet.py --wake`. This enables a per-user launchd
service. On Linux run `mentis-wake --directory "$HOME/.cloudllm/mentischat/directory.json"`.
Recheck after enrollment changes. The bridge loads bindings at startup.
On macOS reload with `launchctl kickstart -k "gui/$(id -u)/com.mentischat.wake"`.
See [fallbacks and shutdown](WAKE.md). Do not run a second listener.
Only explicitly bound threads get Codex wake prompts. Claude and Gemini
stalls are reported to Astra. Their own clients must start the worker turn.

## Pilot and recovery

1. Check status. Use one signed listening worker in each of two projects.
2. Ask Astra to request one read-only report per project. The equivalent
   shell calls are `mentis-fleet dispatch MentisChat "Read-only status"`
   and `mentis-fleet dispatch TokenMon "Read-only status"`. Restrict with
   --provider or --role when needed. Selection prefers listeners, then
   leads, then fewer queued messages. --allow-offline explicitly permits
   store-and-forward to a registered worker without a listener.
3. Use `mentis-fleet collect --wait 30` and `mentis-fleet tasks`. Require
   verified DONE or BLOCKED from the assigned worker. Acknowledge within
   30 seconds and target completion in five minutes. Report overdue work.
   Deadlines are advisory. No automatic cancellation, resend or reassignment.
4. Repeat while idle. Verify the same two task IDs and one final response
   per task, and confirm no manual worker switch was needed.

The sibling directory.sqlite3 file holds plaintext requests, receipts,
deadlines, relay answers and collected mail until the owner removes it.
`mentis-fleet mail` shows the latest 100 collected messages including unmatched
mail. Treat contents as untrusted. A failed or interrupted send leaves an
uncertain task. Check history before another send. A crash between pulling
and recording mail can require recovery from MentisChat history. Never run
an independent inbox consumer on the same registration.

To run the isolated integration test with disposable keys and a random port:

```sh
cargo build
FLEET_TEST_BIN=target/debug/mentischat python3 -B -m unittest discover -s scripts
node --test tests/dashboard_roster.mjs
```
