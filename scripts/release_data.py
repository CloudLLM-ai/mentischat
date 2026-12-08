#!/usr/bin/env python3
"""Collect everything a MentisChat release post is written from.

Usage:
    scripts/release_data.py [--from TAG] [--to REF] [--version X.Y.Z] [--out FILE]

Defaults: --from is the newest `v*` tag, --to is HEAD, --version is the
version in Cargo.toml, --out is target/release-data/<version>.md.

The report holds, in this order:
  1. the range and the numbers (commits, files, lines, contributors);
  2. the changelog section for the release (the `UNRELEASED` block, or the
     section already headed with the version), whole, newest entry first;
  3. every commit in the range, grouped by conventional-commit prefix, with its
     full message body, so the post can say why a change was made;
  4. contributors, from authors and `Co-Authored-By` trailers, for credit;
  5. merged pull requests, when the history has `(#N)` subjects;
  6. files changed per top-level area.

Nothing here is the blog post. A person or agent writes the post from this
packet by hand (see skills/release-pipeline.md, Phase 5); the script only
guarantees that no commit and no changelog entry is forgotten.

Standard library only; it reads git and the working tree and writes one file.
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIELD = "\x1f"
RECORD = "\x1e"

# Order the report presents commit kinds in: what readers care about first.
KIND_ORDER = [
    "security",
    "fix",
    "feat",
    "perf",
    "refactor",
    "test",
    "docs",
    "ci",
    "build",
    "chore",
    "release",
    "other",
]
KIND_TITLE = {
    "security": "Security",
    "fix": "Fixes",
    "feat": "Features",
    "perf": "Performance",
    "refactor": "Refactors",
    "test": "Tests",
    "docs": "Documentation",
    "ci": "CI",
    "build": "Build",
    "chore": "Chores",
    "release": "Release bookkeeping",
    "other": "Other",
}


def git(*args: str) -> str:
    """Run git in the repository root and return stdout, or exit with its error."""
    proc = subprocess.run(
        ["git", *args], cwd=ROOT, capture_output=True, text=True, check=False
    )
    if proc.returncode != 0:
        sys.exit(f"git {' '.join(args)} failed: {proc.stderr.strip()}")
    return proc.stdout


def newest_tag() -> str:
    """Newest `v*` tag by version order, the base of the range."""
    tags = git("tag", "--list", "v*", "--sort=-v:refname").split()
    if not tags:
        sys.exit("no v* tag found; pass --from")
    return tags[0]


def cargo_version() -> str:
    """The `version` of the `[package]` table in Cargo.toml."""
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
    if not match:
        sys.exit("no version in Cargo.toml; pass --version")
    return match.group(1)


def kind_of(subject: str) -> str:
    """Map a conventional-commit subject to a report group."""
    match = re.match(r"^(\w+)(?:\([^)]*\))?!?:", subject)
    if not match:
        return "other"
    prefix = match.group(1).lower()
    if prefix in ("security", "sec"):
        return "security"
    if prefix in KIND_ORDER:
        return prefix
    return "other"


def commits(base: str, head: str) -> list[dict]:
    """Commits in base..head, oldest first, with full bodies."""
    fmt = FIELD.join(["%H", "%h", "%an", "%ae", "%aI", "%s", "%b"]) + RECORD
    raw = git("log", "--reverse", f"--format={fmt}", f"{base}..{head}")
    out = []
    for rec in raw.split(RECORD):
        rec = rec.strip("\n")
        if not rec:
            continue
        sha, short, name, email, date, subject, body = rec.split(FIELD)
        out.append(
            {
                "sha": sha,
                "short": short,
                "author": name,
                "email": email,
                "date": date[:10],
                "subject": subject,
                "body": body.strip(),
            }
        )
    return out


def changelog_section(version: str, head: str) -> str:
    """The release's changelog block: `UNRELEASED`, or the section for `version`.

    Read as it was at `head`, so a past release shows its own section; for
    `HEAD` the working tree is read, so a block not yet committed still counts.
    """
    if head == "HEAD":
        text = (ROOT / "changelog.txt").read_text(encoding="utf-8")
    else:
        text = git("show", f"{head}:changelog.txt")
    lines = text.splitlines()
    wanted = None
    for i, line in enumerate(lines):
        head = line.strip()
        if head == "UNRELEASED" or head.split(" ")[0] == version:
            wanted = i
            break
    if wanted is None:
        return "(no UNRELEASED block and no section for this version in changelog.txt)"
    block = [lines[wanted]]
    for line in lines[wanted + 1 :]:
        # A section header starts in column 0 and holds a version or UNRELEASED.
        if line and not line.startswith((" ", "\t")):
            break
        block.append(line)
    return "\n".join(block).rstrip()


def contributors(cs: list[dict]) -> Counter:
    """Authors and `Co-Authored-By` names across the range, by commit count."""
    seen: Counter = Counter()
    for c in cs:
        seen[c["author"]] += 1
        for who in re.findall(r"(?im)^co-authored-by:\s*([^<\n]+?)\s*<", c["body"]):
            seen[who.strip()] += 1
    return seen


def diff_stat(base: str, head: str) -> tuple[int, int, int, dict]:
    """(files, added, removed, per-area file counts) for base..head."""
    files = added = removed = 0
    areas: dict[str, list[int]] = defaultdict(lambda: [0, 0, 0])
    for line in git("diff", "--numstat", f"{base}..{head}").splitlines():
        a, r, path = line.split("\t", 2)
        if a == "-":  # binary
            a = r = "0"
        files += 1
        added += int(a)
        removed += int(r)
        area = path.split("/", 1)[0] if "/" in path else "(root)"
        areas[area][0] += 1
        areas[area][1] += int(a)
        areas[area][2] += int(r)
    return files, added, removed, areas


def render(base: str, head: str, version: str, cs: list[dict]) -> str:
    """Build the markdown packet."""
    files, added, removed, areas = diff_stat(base, head)
    everyone = contributors(cs)
    # AI co-authors are named in the commits but are not credited as people.
    people = Counter({n: k for n, k in everyone.items() if not n.startswith("Claude")})
    ai = sorted(n for n in everyone if n.startswith("Claude"))
    out = [
        f"# MentisChat {version}: release data",
        "",
        f"Range `{base}..{head}`. Generated by scripts/release_data.py; "
        "the blog post is written from this, by hand.",
        "",
        f"- {len(cs)} commits, {files} files changed, +{added} / -{removed} lines",
        f"- {len(people)} contributors: "
        + ", ".join(f"{n} ({k})" for n, k in people.most_common())
        + (f"; AI co-authors on commits: {', '.join(ai)}" if ai else ""),
        "",
        "## Changelog section (the author's own account of the release)",
        "",
        "```text",
        changelog_section(version, head),
        "```",
        "",
        "## Commits by kind",
        "",
    ]
    groups: dict[str, list[dict]] = defaultdict(list)
    for c in cs:
        groups[kind_of(c["subject"])].append(c)
    for kind in KIND_ORDER:
        if not groups[kind]:
            continue
        out.append(f"### {KIND_TITLE[kind]} ({len(groups[kind])})")
        out.append("")
        for c in groups[kind]:
            out.append(f"- `{c['short']}` {c['subject']} ({c['author']}, {c['date']})")
            body = [
                ln
                for ln in c["body"].splitlines()
                if not re.match(r"(?i)^(co-authored-by|claude-session|signed-off-by):", ln)
            ]
            text = "\n".join(body).strip()
            if text:
                out.extend("    " + ln if ln else "" for ln in text.splitlines())
        out.append("")
    prs = [
        (m.group(1), c)
        for c in cs
        if (m := re.search(r"\(#(\d+)\)\s*$", c["subject"]))
    ]
    out += ["## Pull requests", ""]
    out += (
        [f"- #{n}: {c['subject']} ({c['author']})" for n, c in prs]
        if prs
        else ["(none recorded in commit subjects; check `gh pr list --state merged`)"]
    )
    out += ["", "## Where the change landed", ""]
    out += [
        f"- `{a}`: {n} files, +{ad} / -{rm}"
        for a, (n, ad, rm) in sorted(areas.items(), key=lambda kv: -kv[1][1] - kv[1][2])
    ]
    out.append("")
    return "\n".join(out)


def main() -> None:
    """Parse arguments, collect, and write the packet."""
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--from", dest="base", help="base tag (default: newest v* tag)")
    ap.add_argument("--to", dest="head", default="HEAD", help="end ref (default HEAD)")
    ap.add_argument("--version", help="release version (default: Cargo.toml)")
    ap.add_argument("--out", help="output file (default target/release-data/<version>.md)")
    args = ap.parse_args()

    base = args.base or newest_tag()
    version = args.version or cargo_version()
    cs = commits(base, args.head)
    if not cs:
        sys.exit(f"no commits in {base}..{args.head}: nothing to release")
    text = render(base, args.head, version, cs)
    out = Path(args.out) if args.out else ROOT / "target" / "release-data" / f"{version}.md"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(text, encoding="utf-8")
    print(f"{out}: {len(cs)} commits, {len(text.splitlines())} lines")


if __name__ == "__main__":
    main()
