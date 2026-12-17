---
name: mentis-fleet
description: Relay project requests to the user's sole Astra orchestrator from a Codex terminal. Use when asked to talk to Astra, coordinate project agents or get multi-project status through MentisChat.
---

Run `mentis-fleet status` for project availability. If you are the dedicated
Astra session, follow its coordinator instructions. Otherwise forward the user's
request verbatim to `mentis-fleet ask "request"` as one safely quoted argument.
Do not put credentials in the queue. Report any resume warning without retrying.
Keep one Astra thread. Do not register yourself as Astra, collect Astra's mail,
start a duplicate coordinator or take over a worker. Use `mentis-fleet tasks`
for reported results and clearly distinguish old tasks from new requests.
With no bound thread, direct the user to open `mentis-fleet astra` in a shell.
Agent names and IDs are internal. Address projects by name.

Track the ticket printed by ask. Check `mentis-fleet result TICKET` after the
turn has had time to run. A null response is pending. Report the answer to
the user in this conversation. Never send a second request just because the
first result is pending. Do not use the answer command outside Astra.
