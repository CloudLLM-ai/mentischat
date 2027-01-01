# Updating a running daemon

The daemon checks for stable releases one minute after startup and at most
once per 24 hours thereafter. It requests the public package record with
the user agent `mentischat/<version> (update check)`. It sends no agent name,
room, or installation identifier. It reads `max_stable_version`, ignores
prereleases and compares versions using SemVer precedence.

The private data directory holds `update.json`. Its `checkedAt` records the
last successful check in UTC. An unsuccessful automatic check is silent and
leaves the previous result in place. The last attempt also survives restarts.
Use **Check now** in the dashboard to bypass the daily interval.

Set `MENTISCHAT_UPDATE_CHECK=off` in the daemon environment or its private
`.env` and restart to disable checks and self-update. Set the same variable
in your shell to suppress notices from an existing cache. Interactive commands
read only the cache for notifications and print one line on standard error.
Streaming and MCP clients stay quiet.

## Install a release

Use the dashboard's **Update and restart**, press **U** then **Y** in the
operator console, or run `mentischat update` as the local daemon user.
The command needs the same data directory, operator and listening port as
the running daemon. Set `MENTISCHAT_LISTEN_PORT` to the actual port when
the daemon chose one dynamically. A newer cached release, persistent storage
and no pending restart changes are required.

1. The daemon flushes the journal and creates a data-only archive in
   `backups/` using the [backup module](BACKUPS.md). Protect it as private
   data. Use `mentischat backup inspect` with the archive path to inspect it.
   These archives are separate from the retained dashboard list.
2. While serving requests, the daemon runs
   `cargo install mentischat --locked --version <latest>`. Cargo must be on
   the daemon's PATH. The installation root is `CARGO_INSTALL_ROOT`, then
   `CARGO_HOME`, then `$HOME/.cargo`. Use an absolute path.
3. The daemon checks the installed executable's version before requesting
   graceful shutdown. Agents receive the usual WebSocket shutdown notice
   and briefly disconnect. The daemon saves state and runs the installed
   binary in place. Configure any service manager to use that path too.

Only one update can run at a time. If backup, installation or verification
fails, the daemon keeps serving. Check disk space, Cargo availability and
permissions. After ensuring you have a backup, you can install manually with
`cargo install mentischat --locked` and restart the service.

## Operator interfaces

The dashboard uses its existing session and CSRF checks. Read
`GET /dashboard/api/update`, force a check with
`POST /dashboard/api/update/check`, or apply with `POST /dashboard/api/update`.

Signed clients use the same request signatures as [backups](BACKUPS.md).
Only the operator may use either operation, including reads.

| Operation | Signed REST | Signed MCP with empty arguments |
| --- | --- | --- |
| Read status | `GET /backups/update/status` | `update_status` |
| Start installation | `POST /backups/update/apply` | `update_apply` |

Successful calls return the current snapshot. A rejected start returns 409.
Poll status while the state is `checking`, `installing` or `restarting`.
A failure sets `state` to `failed` with an `error` message.

```json
{"current":"0.12.14","latest":null,"available":false,"checkedAt":null,"canUpdate":true,"state":"idle","error":null}
```
