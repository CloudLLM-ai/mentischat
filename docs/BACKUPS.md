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
many newest data archives to retain per creator class after creation
(positive integer, default 7): the operator's (with its automatic safety
copies) and each Chief's are counted separately, so a Chief cannot push out
the operator's archives. Key-bearing archives and the newest pre-restore
safety copy are never pruned; delete them yourself. An archive without a
listing file (a crash between the two writes, or a file copied in by hand) is
not listed and never deleted: each creation logs it, so restore it with
`mentischat restore` or remove it yourself. A Chief may start
one archive per minute. New archives are named
`mentischat-YYYY-MM-DD-HH-MM-SS-xxxxxx.mentischat` (UTC).

**Passphrases** need at least 12 characters wherever an archive is created.
New encrypted archives (`MCBACK03`) use Argon2id with 64 MiB and 3 passes,
stored in the header; `MCBACK01` and `MCBACK02` archives still open.

**Only encrypted archives are authenticated.** A plaintext archive's checksums
catch damage, not forgery. Restore refuses a `keys.jsonl` that appoints a
role for a key it never binds, but restore only archives you trust.

**Remote dashboards.** A dashboard session that is not on the daemon's own
machine (the remote listener, or any non-loopback peer) cannot create or
download key-bearing archives, restore or delete; data-only create, list and
download work. Setting `MENTISCHAT_REMOTE_BACKUP_ADMIN=1` lifts this. That
lets anyone holding the dashboard PIN take the server's identity keys and
replace its data, so leave it off unless the remote dashboard is as trusted as
the machine itself. Signed REST and MCP calls by the operator are unaffected.

**Audit.** Each create, list, download, delete and restore logs one line on
the `mentischat::backup::audit` target: actor (`dashboard` or the signer's
name), action, archive, whether it held keys and the outcome. Never the
passphrase. An accepted restore is logged as `staged`; the outcome of the
install follows as `ok` or `restore_failed`. Verification and uploads use a
private `backup-tmp/` folder in the data directory and check free space first.

## REST

Sign every request, including loopback reads, with the standard MentisChat
HTTP Authorization header. Sign the exact target including any query and
the exact body bytes. Use a fresh nonce each time. Use a confidential
transport and keep passphrases out of URLs, logs and chat. The API never
returns the passphrase. Options are JSON, up to 16 KiB.

| Request | Input and response |
|---|---|
| POST /backups | Send `{}` for data. For keys set `include_keys` to true and provide a nonempty `passphrase`. Returns one summary. |
| GET /backups | Returns `backups`, an array of summaries, newest first, and `failed_restore`: for the operator, the UTC `time` and `cause` of a restore that did not install, else `null`. |
| GET /backups/{name} | Streams the archive as an attachment. Use the exact listed name. |
| DELETE /backups/{name} | Returns the removed name in `deleted`. |
| DELETE /backups/failed-restore | Operator only. Dismisses the `failed_restore` notice and returns `dismissed`. |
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
The restore is recorded in `restore-failed.json` before anything is replaced,
and nothing is replaced if that cannot be written. If installation fails or is
cut short, the next start logs `restore_failed` with the cause. The Backups
page and the `failed_restore` field of the backup list show it until the
operator dismisses it (`DELETE /backups/failed-restore`, from a dashboard only
on the daemon's own machine) or a later restore installs. Check the daemon log and saved originals before relying on the data. See [CLI recovery](../README.md#backup-and-restore) for
file coverage, external TLS settings, disk requirements and rollback limits.
