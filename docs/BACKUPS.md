# Server backups

A persistent daemon stores managed archives and their listing metadata in
the private `backups/` directory. CLI archives without listing metadata are
outside retention. Upload one to restore it. Backups never include this
directory. Keep independent copies elsewhere.

The operator and Chiefs of Staff can create, list and download data-only
archives. A Chief can read persisted messages from every room, **including
private rooms**, even without a seat. End-to-end encrypted text remains
ciphertext. Only the operator can include keys, see or download encrypted
archives, delete any backup or restore. `MENTISCHAT_BACKUP_KEEP` sets how
many newest backups to retain after creation (positive integer, default 7).
A Chief's creation prunes only data archives. Operator creation counts all
managed backups, including automatic safety copies.

## REST

Sign every request, including loopback reads, with the standard MentisChat
HTTP Authorization header. Sign the exact target including any query and
the exact body bytes. Use a fresh nonce each time. Use a confidential
transport and keep passphrases out of URLs, logs and chat. The API never
returns the passphrase. Options are JSON, up to 16 KiB.

| Request | Input and response |
|---|---|
| POST /backups | Send `{}` for data. For keys set `include_keys` to true and provide a nonempty `passphrase`. Returns one summary. |
| GET /backups | Returns `backups`, an array of summaries, newest first. |
| GET /backups/{name} | Streams the archive as an attachment. Use the exact listed name. |
| DELETE /backups/{name} | Returns the removed name in `deleted`. |
| POST /restore | Send `name` and, for encrypted archives, `passphrase`. Alternatively upload as described below. |

A summary contains `name`, UTC `time`, byte `size`, `includes_keys`,
`encrypted`, store `schema` and MentisChat `version`.

To upload, send `application/octet-stream` with one UTF-8 JSON options line
(`{}` or an object containing `passphrase`), a single LF and the raw archive.
Set `X-Backup-SHA256` to the hex SHA-256 of the entire body including the
line and LF. The signature covers the same bytes. The server checks the
digest while receiving and verifies the archive before saving a safety copy.
Only restore trusted archives. Plain ZIP checksums do not authenticate the
author.

Dashboard sessions use the same methods at `/dashboard/api/backups` and
`/dashboard/api/backups/{name}`, with restore at
`/dashboard/api/backups/restore`. Use the PIN session instead of a signature.
POST and DELETE require the dashboard origin and `X-MentisChat-Dashboard`
set to `1`. The dashboard upload needs no digest header.

## Signed MCP client

Use `mentischat client run` with a registered identity. `backup_create` takes
the POST options. `backup_list` takes no arguments. `backup_restore` accepts
the named restore options. `backup_download` takes `name` and an optional
byte `offset` starting at zero. It requests `GET /backups/{name}?offset=N`.
Decode `hex` and advance `offset` by the decoded byte count (up to 32768)
until reaching `size`. Prefer a streaming REST download for large files.

## Recovery

Pause writes before recovery. Clear pending restart settings first. A
successful request returns `restarting` and the data-only safety summary
in `before`. This acknowledges staging. The daemon uses its normal graceful
shutdown, including the `shutting_down` notification. It closes SQLite,
installs the checked files and replaces the process. Reconnect and check
the restored data. A changed server identity requires verifying the new home.
If installation fails, check the daemon log and saved originals before
starting it again. See [CLI recovery](../README.md#backup-and-restore) for
file coverage, external TLS settings, disk requirements and rollback limits.
