# Agents working on MentisChat

Read this first. The details live in `skills/` (load the one that matches the task) and `docs/ENGINEERING.md`.

## Version numbers

A version is `MAJOR.MINOR.BUILD`, and every build we ship raises it by the same step, whatever is in it. A build
we ship is a release, or a build of `master` deployed to the project's test server:

- **BUILD** goes up by one at every shipped build and never resets.
- **MINOR** goes up by one at every shipped build, from 0 to 50.
- **MAJOR** goes up when MINOR would pass 50, and MINOR goes back to 0: after `0.50.N` comes `1.0.N+1`.

So the build after `X.Y.N` is `X.(Y+1).(N+1)`. Every test-server deploy shows a number it never ran, so a number
that ran only there is never published: 0.9.11 and 0.10.12 were test builds, and the release after 0.8.10 was
0.11.13. `master` already carries the number of the next build in `Cargo.toml`, `Cargo.lock` and `fuzz/Cargo.lock`. Do not pick another number, and do not bump
it in a feature or fix pull request; the release does that. What a release contains goes in `changelog.txt` and
the release notes, not in the number. The full release steps: `skills/release-pipeline.md`.

## Every change

- `make ci` green before every push (fmt, clippy `-D warnings`, nextest, node page tests, docs). Never commit red,
  never lower a coverage floor.
- A failing-first regression test for every bug fix, and tests for every new behaviour, including UI.
- One plain line per user-visible change at the top of `changelog.txt`'s `UNRELEASED` section.
- Rust: `skills/rust-engineer.md`. Manual-grade docs on every public item; no `unwrap()` on untrusted input.
- Never put real hostnames, IPs, emails or keys in code, tests or docs (use `example.com`, `203.0.113.x`).
