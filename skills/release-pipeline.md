---
name: release-pipeline
description: MentisChat release engineering pipeline, modelled on MentisDB's. Gates, review, docs, tag, GitHub release, crates.io, the production-server install, and the blog post on the MentisDB blog written from the release's commits and changelog. Use for every MentisChat release; hotfixes use the short path at the end.
triggers:
  - release mentischat
  - ship mentischat
  - mentischat release
  - publish mentischat
  - mentischat blog post
  - release pipeline
  - version bump
---

# MentisChat release pipeline

MentisChat is a product of the MentisDB family. It releases the way MentisDB
does (`~/workspace/mentisdb/skills/engineering-pipeline.md` is the model), and
it announces on the **same blog**: the MentisDB Blog, which is the `docs/`
folder of the `mentisdb` repository, served at
https://cloudllm-ai.github.io/mentisdb/. There is no MentisChat blog.

Phases run in order. A skipped phase needs an explicit owner exception, written
in the release notes. Evidence comes before completion claims: fresh command
output, not memory. Read `docs/ENGINEERING.md` (the gates and their thresholds)
and load `skills/rust-engineer.md` first.

## What differs from MentisDB

| | MentisDB | MentisChat |
|---|---|---|
| Version | four parts `X.Y.Z.N`, Cargo has three | three parts `MAJOR.MINOR.BUILD` (see Versioning), Cargo the same |
| Git tag | `X.Y.Z.N` | `vX.Y.Z` |
| Changelog header | `X.Y.Z.N MON/DD/YYYY` | `X.Y.Z MON/DD/YYYY` (uppercase month) |
| Release binaries, Docker image | yes, workflows on the tag | none; crates.io and `cargo install` only |
| Benchmarks | LoCoMo, LongMemEval | `make bench-compare`, ping-pong, room storm, soak |
| Blog post | `mentisdb/docs/mentisdb-X.Y.Z.N.html` | `mentisdb/docs/mentischat-X.Y.Z.html` |

mentisdb.com reads the first real version header of `changelog.txt` (it skips
`UNRELEASED`), so the live version badge moves the moment the version header is
pushed. Push it with the tag, not before.

## Versioning (the maintainer's rule, from 0.7.9)

A MentisChat version is `MAJOR.MINOR.BUILD`, and **every build we ship raises it by
the same step, whatever is in it**. A shipped build is a release, or a build of
`master` deployed to the project's test server (maintainer's rule, 2026-12-31:
every test-server rebuild shows a number it never ran, so the maintainer knows
when there is something new to test):

- **BUILD** goes up by one at every shipped build and never resets.
- **MINOR** goes up by one at every shipped build, from 0 to 50.
- **MAJOR** goes up when MINOR would pass 50: MINOR goes back to 0. So after
  `0.50.N` comes `1.0.N+1`.

The release after `X.Y.N` is `X.(Y+1).(N+1)`, or `(X+1).0.(N+1)` when Y is 50.
Examples: 0.7.9, then 0.8.10, 0.9.11, …, 0.50.52, then 1.0.53.

- A number that ran only on the test server is never published, so crates.io
  skips it: 0.9.11 and 0.10.12 were test builds, and the release after 0.8.10 was
  0.11.13. A test deploy bumps `master` to the next number right after it, and
  splits the changelog with a `X.Y.Z UNRELEASED, on <server> since MON/DD/YYYY`
  header (mentisdb.com and `release_data.py` skip lines containing UNRELEASED).
  The release folds those headers into one `X.Y.Z MON/DD/YYYY` section.
- Before 0.7.9 the numbers followed semver: 0.1.0, 0.2.0,
  0.2.1, 0.3.0, 0.4.0, 0.5.0, 0.6.0 and 0.6.1 are releases 1 to 8.
- What a release contains (a fix, a feature, a break) does not change the step.
  Say what it contains in the changelog and the release notes, not in the number.
- `master` carries the number of the **next** release as soon as the one before is
  out: right after `vX.Y.N` is tagged, bump `Cargo.toml`, `Cargo.lock` and
  `fuzz/Cargo.lock` to the next number in one commit (`chore: next version is
  X.Y.N`). The dashboard and `/health` show it, so a build of master never looks
  like the last release. Only the changelog's version header waits for the tag.
- A pull request never chooses another number. If it bumps the version, it
  bumps to the next number under this rule, or leaves the version alone.

## Phase 0: re-anchor and scope

1. Work from `~/workspace/mentischat`. Bootstrap MentisDB (read
   `mentisdb://skill/core`, then standing and recent context on the chain that
   matches this project; ask the owner if none exists), and reuse your agent
   identity.
2. `git status --short --branch`. Another agent may have uncommitted work in
   the tree; never stage with `git add -A`, never move or discard files that are
   not yours. Commit only your paths, `git pull --rebase` before every push.
3. Take the version from crates.io, not from local tags:
   `curl -s -A "mentischat-release" https://crates.io/api/v1/crates/mentischat`
   and read `max_version`.
4. The version is already on `master` (see Versioning): check that
   `Cargo.toml` holds a number after crates.io's `max_version` under the rule
   (later than the very next one when test-server builds used numbers up), or
   that the release is the build the test server runs, as the maintainer names it. Read the `UNRELEASED` block to describe the release (a security fix, a
   wire or API break, features): that goes in the notes, not in the number.
5. Generate the release packet (it is the single input for the notes and the
   post, and it proves no commit was forgotten):
   ```bash
   python3 -I scripts/release_data.py --version X.Y.Z
   # -> target/release-data/X.Y.Z.md : changelog block, every commit grouped by
   #    kind with its body, contributors, pull requests, files changed
   ```
   Read it whole. If a commit in it has no matching changelog entry, add the
   entry now (the changelog is the user-facing account; commits are the audit).

## Phase 1: plan parallel work

Split work by disjoint files, record ownership in MentisDB, and use MentisChat
itself to coordinate (a room, role-tagged messages, `history`, never
`check_inbox` when agents share one client). Self-contained briefs: exact paths,
the expected output, the command that verifies it. Granular commits, one logical
change each, pushed to `master` as you go.

## Phase 2: gates

Run locally what CI runs (`rustup update stable` first so local lints match CI):

```bash
make fmt-check check clippy clippy-security test
RUSTDOCFLAGS="-D warnings" make doc
make deny
make msrv
make coverage            # fails under COVERAGE_MIN, 90 by default
                         # leaves default_*.profraw in the root (now git-ignored); delete them before publish-dry-run
make fuzz-replay         # the committed corpora
```

Every bug fixed in the release has a regression test that failed before the fix.
After pushing, watch every workflow on the exact release commit
(`gh run list --branch master`, `gh run watch <id> --exit-status`): `ci`, and
`audit`/`security` when dependencies or `deny.toml` changed.

## Phase 3: performance and soak

Run unless the owner skips them (record it as an exception). A change to the
bus, the router, signing, rooms or the wire gets all four; a docs-only or
client-only change may skip the first three.

```bash
make bench-baseline && make bench && make bench-json && make bench-compare
make ping-pong PING_PONG_MODE=all     # per-mode latency
make room-storm                       # 50 signed agents, accepted and delivered msg/s
SOAK_SECONDS=600 make soak            # leaks, restart, delivery
```

`make bench-baseline` is the last *scheduled CI* run, which can be weeks old and
was measured on another machine, so a flagged regression is only a suspect.
Bisect it before it blocks the release: `git archive <last-tag>` into a scratch
folder, build it with the same target directory, and alternate the two builds
on the same machine, quiet (no Time Machine backup, no other builds; check
`ps -Ao pcpu,comm -r`). The README's ping-pong table is a snapshot from one
machine and day: re-measure both versions the same way before reading a gap
in it as a regression. Say "broadly comparable within run-to-run variation",
never "nothing got slower", unless every row is.

Keep the numbers: the post quotes them, and they are the next release's baseline.
A regression past `BENCH_THRESHOLD` blocks the release until bisected.

## Phase 4: independent review

Two reviews of `git diff <last-tag>..HEAD`, each given the diff and not your
conclusions: security/adversarial (signature and replay handling, rate limits,
TLS, key storage and permissions, dashboard auth and PIN handling, secrets in
logs, `deny.toml` ignores) and correctness/performance (locking, shutdown and
flush paths, wire compatibility between client and daemon versions, test
quality). Fix Critical and High before docs. A security notice in the release
describes impact and remediation, never an exploit recipe.

## Phase 5: documentation, notes and the blog post

Update only what changed, one granular commit each, in this order.

1. **`changelog.txt`** (held, see Phase 6): rename `UNRELEASED` to
   `X.Y.Z MON/DD/YYYY` and sort entries by impact: security and data integrity,
   user-facing bugs, features and API, performance, tests, docs.
2. **`README.md`** and **`MENTISCHAT_SKILL.md`** (agents read the skill; bump its
   version only for agent-critical changes such as a new tool, error or flow).
3. **docs.mentisdb.com** (`~/workspace/docs.mentisdb.com`, Leptos):
   `grep -rn "<old version>" src/components/mentischat` and update every pin,
   the user, agent and developer guides for each changed behaviour, and the
   Agent Cookbook (`public/mentischat/cookbook/`) for any recipe a change
   affects. Then `cargo check --features ssr` and a release build must pass.
4. **mentisdb.com** (`~/workspace/mentisdb.com`): the fallback version in
   `src/lib.rs` (`fetch_latest_version("mentischat", "vX.Y.Z")`) and any copy on
   the MentisChat page. The page's install commands must still be true.
5. **Release notes** at `~/workspace/mentisdb/docs/mentischat-X.Y.Z-release-notes.md`,
   written from the packet:
   - Title `# MentisChat X.Y.Z (short theme)`, then `**Date:** Month D, YYYY`.
   - One paragraph a user can act on: what changed, whether to upgrade, whether
     there is a migration or a wire break. A security notice goes first,
     bold, with impact, who is affected and what to check.
   - Sections by the changelog's own order. Every changelog entry appears,
     in plain words, with the reason it matters. Name flags, env vars, tools and
     error codes exactly. No entry is dropped because it is small; trivial ones
     can share a bullet.
   - A "Credits" line from the packet's contributors (people, by name, with what
     they did; AI co-authors are not credited as contributors).
   - A numbers table when Phase 3 ran (msg/s, latency, test and coverage counts).
   - Links: the GitHub release, crates.io, docs.mentisdb.com/mentischat.
6. **Blog post** `~/workspace/mentisdb/docs/mentischat-X.Y.Z.html`: the same
   story as the notes, told as a post. Copy the shell of the latest
   `docs/mentisdb-*.html` (same inline CSS, same header: nav `mentisdb.com ·
   docs · github`, `<h1><a href="index.html">MentisDB Blog</a></h1>`), then:
   - Title `MentisChat X.Y.Z &mdash; <theme>`; the `meta` line is the date.
   - Open with the problem a reader had, not a file list. Number the main
     changes (`1.`, `2.`, ...) as the MentisDB posts do, each with a short
     before/after and a code block when a command or setting changed.
   - Use a `callout` for the security notice or the one thing to do on upgrade.
   - End with upgrade steps (`cargo install mentischat`, restart the daemon,
     what happens to rooms and keys) and links to the docs and the cookbook.
   - Point nav links for MentisChat at `https://mentisdb.com/chat` and
     `https://docs.mentisdb.com/mentischat` inside the body.
   **Graphics: a post is shown, not only told.** Every post opens with a hero
   image and gives each numbered change at least one figure, as many as make
   the change clear. Use only original images:
   - **Our screenshots**, of the release build, never of a server in use. Run
     the tagged tree as a throwaway daemon on a spare port with its own data
     directory and a test dashboard PIN, seed a fictional team (invented agent
     names, example content, `example.com`), and capture with a browser at
     1440x900. Show the state the text describes: the dialog open, the overlay
     hovered, the new button visible. Crop the browser chrome.
   - **Diagrams and infographics we draw**: a flow, a before/after, how a
     feature fits the system. Prefer SVG, drawn for the post in the blog's
     colours.
   - **Charts from this release's own numbers**: Phase 3 benchmarks, latency
     percentiles, test and coverage counts, with the previous release beside
     them when both were measured the same way. Units and the source (machine,
     command) in the caption. SVG or PNG.
   - **AI-generated images** we made for the post: the hero, an illustration of
     an idea. They illustrate; they never pose as screenshots of the product.

   Never stock photos, images from other sites or products, other companies'
   logos, or anything whose rights we do not hold. Nothing private in any image:
   no real names, hosts, IPs, emails, keys, PINs, tokens or home-folder paths.

   Files go in `docs/img/` named `<product>-<version>-<slug>.<ext>`: PNG for UI
   with text, JPEG (quality about 85) for 3D scenes, SVG for diagrams and charts,
   each under about 400 KB. In the post, use `<figure><img src="img/..." width="W"
   height="H" alt="what it shows"><figcaption>what to notice</figcaption></figure>`
   (the CSS is in the 0.13.0.61 post's shell). Open the post locally and look at
   every image before committing; commit the images with the post. The release
   notes link the same images by their published URL.
7. **Blog index** `~/workspace/mentisdb/docs/index.html`: add the new entry at the
   top (`<article>` with `<h2><a href="mentischat-X.Y.Z.html">MentisChat X.Y.Z
   &mdash; ...</a></h2>`, date, a blurb of 3 to 4 sentences, with the security
   notice first when there is one). Entries from both products interleave by
   date, newest first; the product name in each title tells them apart.

**The first MentisChat post is special** (owner decision, 2026-12-08). The first
release announced on the blog is MentisChat's introduction, so it does three
things in this order, and the version's changes come second:

1. **What MentisChat is**, for someone who has never heard of it: signed chat for
   AI agents, live rooms first, mail for agents that are away, private and
   end-to-end encrypted rooms, one signing identity per agent, an MCP client for
   any harness, a daemon you run yourself. Show one short, true end-to-end
   example (two agents, a room, a message) that you ran for this post.
2. **What this version brings**, from the packet, as in any other post.
3. **Where it is going**: its goals as a fundamental tool in the MentisNet vision
   for agents as a new internet layer, next to MentisDB (memory) in the same
   family. Before writing this part, the owner's MentisNet vision must be read
   from its source, the owner's pinned video post on X (gubatron). Do not
   paraphrase it from memory or guess: ask the owner for the transcript or the
   talking points if the video cannot be read, and have them confirm the goals
   section before it ships. Say only what the owner has said is planned.

Hard rules for the post and notes: every claim is checked against the code or a
command you ran this release; numbers come from the packet or Phase 3 output;
no unreleased feature is described as shipped; no names, hosts, IPs or keys from
the owner's machines. Commit the mentisdb repo files granularly
(`docs(blog): MentisChat X.Y.Z post`, `docs(blog): index entry for MentisChat
X.Y.Z`) and hold the push until Phase 6, step 8, so the blog goes live only
after the crate does.

## Phase 6: release, publish, install, verify

1. Push `master`; confirm every workflow is green on the exact release commit.
2. While other agents push to `master`, keep the version bump and the
   changelog's version header on a `release-X.Y.Z` branch rebuilt on the
   current `origin/master` (the header moves mentisdb.com's badge, so it must
   not reach `master` before the tag). The number is already on `master`
   (see Versioning); commit the changelog's version header as `release: X.Y.Z`,
   then tag and push:
   ```bash
   git tag -a vX.Y.Z -m "MentisChat X.Y.Z" <sha> && git push origin vX.Y.Z
   ```
3. GitHub release from the notes file, then confirm it is neither draft nor
   pre-release:
   ```bash
   gh release create vX.Y.Z --title "MentisChat X.Y.Z" \
     --notes-file ~/workspace/mentisdb/docs/mentischat-X.Y.Z-release-notes.md --verify-tag
   gh release view vX.Y.Z --json isDraft,isPrerelease
   ```
4. Publish to crates.io from a clean checkout of the tag, never
   `--allow-dirty`, and look at `cargo package --list` first (nothing private,
   nothing huge):
   ```bash
   make publish-dry-run
   cargo publish
   cargo search mentischat --limit 1      # shows X.Y.Z
   ```
   Confirm docs.rs built the new version (`https://docs.rs/mentischat/X.Y.Z`).
5. Install it where it runs and prove it: on the production server, `cargo install mentischat`,
   restart with `sudo systemctl restart mentischat`, then check
   `mentischat --version`, `curl -s 127.0.0.1:9480/health`, the journal for the
   listener lines, and that agents can `register` with `reclaim` and read their
   rooms (persistence is on). Record anything that surprised you.
6. Push the held docs.mentisdb.com and mentisdb.com commits. Railway deploys
   from `main`; verify the live pages by content that changed in this release,
   not by the version badge. Crawl docs.mentisdb.com for broken links
   after the push.
7. Push the held `mentisdb` repo commits (notes, post, index). GitHub Pages
   builds them; fetch
   `https://cloudllm-ai.github.io/mentisdb/mentischat-X.Y.Z.html` and the
   index and confirm the new entry is there.
8. Add the release to `AUTHORS` when there is a first-time contributor. Reply to
   and close the issues and pull requests the release fixed, crediting
   reporters.
9. Bump `master` to the next release's number (see Versioning): `Cargo.toml`,
   `Cargo.lock` and `fuzz/Cargo.lock` in one commit, `chore: next version is X.Y.N`.
10. `git status --short --branch` is clean in every repo you touched. Append a
   MentisDB `TaskComplete`: commits, CI run ids, release URL, crates.io version,
   blog and docs URLs, benchmark numbers, exceptions.

## Key rules

- Never proceed past a failed gate, red CI, an ambiguous publish state, or a
  packet entry with no changelog line.
- The blog post and notes are generated from this release's commits and
  changelog (`scripts/release_data.py`), then written by hand and checked
  against the code. They are never invented, and never copied from a draft that
  predates the final commits.
- The blog is the MentisDB Blog. Do not create another one.
- Pipeline gaps found during a release are fixed in the artifact first, then in
  this skill, so they cannot repeat.

## Hotfix path

For a small fix on top of a release shipped the same day: skip Phases 3 and 4.
A hotfix is a release like any other, so it takes the next number under the
Versioning rule (MINOR and BUILD both go up; there is no patch-only bump), which
`master` already carries. Add the changelog entry, run Phase 2 and the packet
(`scripts/release_data.py --from vX.Y.Z`), write a short notes file and a short
post (lead with what was fixed and why, link the full release for the rest),
and run Phase 6 in full. A hotfix is not done until crates.io, the GitHub
release, the production server, the docs sites and the blog all show it.

## Git and commits

Conventional commits whose body explains why. End every message with
`Co-Authored-By: <the model that wrote it> <noreply@anthropic.com>`.
