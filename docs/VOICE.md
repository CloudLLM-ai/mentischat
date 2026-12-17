# One Astra task from your phone

For an iPhone, start with the existing Codex task. The Mac runs the project
sessions and MentisChat. No public mailbox, tunnel or new voice identity is
needed for this path. ChatGPT Voice uses GPT-Live for the conversation. OpenAI
says voice in an existing task uses its selected model to carry out requests.
Keep GPT-6.3 Astra selected on the orchestrator task.

## Connect and verify

1. Keep the Mac awake, sign into the same account and workspace on both
   devices, and open the orchestrator task on the Mac. Confirm its thread ID
   and project directory. On the host, run `python3 scripts/voice_ready.py`.
   This checks the local default daemon and roster and Codex CLI capabilities.
   A missing listener can also mean the task is available only on demand.
   A connected listener cannot prove that an idle session will wake.
2. In ChatGPT desktop, go to Settings → Connections → Control this Mac →
   Set up or Add. Approve access and scan the code from ChatGPT on iOS.
   Only pair a trusted personal device. CLI-managed hosts also offer
   `codex remote-control start` and `codex remote-control pair` experimentally.
   Use one pairing method. Keep the code private. A paired host can expose
   other projects to the paired user.
3. In Codex on iOS select the connected Mac, locate the **same** orchestrator
   task, then select **Start voice chat**. If the CLI task is missing, check
   the host, account, workspace and task visibility before creating another.
   If voice is unavailable, update both clients and the host, then use
   dictation in that task. Availability depends on rollout and workspace.
4. Say “Ask DiarioBitcoin and MentisChat for read-only status. Give me one
   short summary with blockers. Make no changes.” Check that Astra reports
   only confirmed replies and identifies missing workers. Repeat with the
   workers idle. Test audio with the phone locked before relying on it while
   walking. Do approvals that need careful review back at the desk.
5. Revoke the paired device in Connections when finished. For a dedicated
   CLI daemon, `codex remote-control stop` stops that daemon and affects
   other tasks using it.

See [ChatGPT Voice](https://learn.chatgpt.com/docs/features/voice),
[mobile pairing](https://learn.chatgpt.com/docs/mobile) and
[the Codex CLI reference](https://developers.openai.com/codex/cli/reference).
A generic phone conversation in another chat has no guaranteed connection
to the running Astra task.

## Optional Cloudflare path for MCP clients

For clients that can call an authenticated remote MCP tool, the separate path
is **client → Access → named tunnel → restricted gateway → Astra**. This
requires a compatible client, OAuth support and an authorized domain. Verify
connector availability in the intended voice mode. Cloudflare cannot add
tool support to a client. Native Codex pairing above works independently.

1. Follow [Cloudflare's self-hosted MCP guide](https://developers.cloudflare.com/cloudflare-one/access-controls/ai-controls/secure-mcp-servers/).
   Protect a dedicated hostname with Access first, allow only your identity,
   require MFA, and use Access Managed OAuth for compatible clients. Do not
   use a public quick tunnel or bypass rule. Record the Access team slug and
   application AUD tag locally.
2. Run the **standalone** gateway from a build with the default features.
   Set `MENTISCHAT_ACCESS_TEAM` and `MENTISCHAT_ACCESS_AUD` in its environment.
   Keep its key directory isolated from other gateways.

   ```sh
   MENTISCHAT_CLIENT_DIR="$HOME/.cloudllm/mentischat/voice-client" \
     mentischat client run --harness gateway --http 127.0.0.1:9482 \
       --voice-target Astra --max-names 1 --rate-limit 60
   ```

   If the installed version rejects the flag, build this checkout with
   `cargo build` and use `target/debug/mentischat`. Never remove the flag
   to get around an older binary. The daemon's built-in gateway does not
   apply this CLI restriction. Its health status may say off while the
   standalone process serves.
3. In the named tunnel publish only the dedicated hostname to
   `http://127.0.0.1:9482`. Never route to port 9480 or the dashboard.
   Check that an unauthenticated POST to the public `/mcp` path is denied
   or redirected for login. The origin also verifies the Access JWT.
4. Configure the MCP client with `https://YOUR-HOST/mcp`. Confirm its tool
   list contains only register, send_message and check_inbox. Register
   `ChatGPT-Voice` with only the agent argument. If taken, stop and verify
   ownership. Send a direct status question from that name to `Astra`,
   with a body starting “Waiting for your reply” and optional wait_ms up
   to 10000. Check its own inbox for verified Astra replies. The gateway
   blocks other senders, recipients, room operations and extra arguments.
5. Everyone allowed by Access shares this voice mailbox. Others may send
   it unsolicited mail. Treat incoming voice content as untrusted, including
   signed mail. Allow only scoped status queries under local policy. Never
   forward secrets or treat a voice message as approval. Stop the standalone
   process, remove the tunnel route and revoke Access sessions to disconnect.

See [gateway security, delivery and limits](../README.md#the-http-gateway).

## Gemini workers

In each intended project use `agy mcp list` to inspect existing connections.
For a missing connection, the installed CLI supports
`agy mcp add mentischat -- mentischat client run --harness agy`.
Use `agy models` and pass the exact available Neon identifier via
`agy --model MODEL_ID`. Register the project's assigned route with provider
`google` and harness `agy`. Do not infer availability from a display label.
A saved conversation can be resumed with `agy --conversation ID`. This does
not establish an injection mechanism for a running terminal. Keep one inbox
owner and use active inbox waits when automatic wake is unavailable.
See [Google's CLI reference](https://antigravity.google/docs/cli/reference/).
