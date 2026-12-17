#!/usr/bin/env python3
"""Local project directory and signed task coordinator for MentisChat."""
import argparse
import contextlib
import fcntl
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import uuid
from urllib.parse import urlsplit

DEFAULT = Path.home() / ".cloudllm/mentischat/directory.json"
ROOT = Path(__file__).resolve().parents[1]
PREFIX = {"openai": "GPT-", "anthropic": "Claude-", "google": "Gemini-", "service": ""}
ROUTE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,62}")
SERVER = "http://127.0.0.1:9480"


def validate(data):
    server = urlsplit(data.get("server", SERVER))
    if server.scheme != "http" or server.hostname != "127.0.0.1" or not server.port or server.netloc != f"127.0.0.1:{server.port}" or server.path or server.query or server.fragment:
        raise ValueError("use http://127.0.0.1:PORT")
    names, threads = {}, set()
    for agent in data["agents"]:
        route = agent["route"]
        if not ROUTE.fullmatch(route) or not re.fullmatch("[A-Z0-9]{4,12}", agent["id"]):
            raise ValueError("invalid route or ID")
        if agent["display"] != PREFIX[agent["provider"]] + route or not agent["project"].strip() or not agent["role"].strip():
            raise ValueError("invalid project, role or display")
        for field in ("id", "display", "route"):
            key = agent[field].lower()
            if names.setdefault(key, agent) is not agent:
                raise ValueError(f"ambiguous identifier: {key}")
        if "publicKey" in agent and not re.fullmatch("[0-9a-f]{64}", agent["publicKey"]):
            raise ValueError("invalid public key")
        if "thread" in agent:
            thread = str(uuid.UUID(agent["thread"]))
            if thread in threads or agent["provider"] != "openai" or not agent.get("publicKey"):
                raise ValueError("thread requires a unique pinned Codex identity")
            threads.add(thread)
    return data


def resolve(data, name):
    for a in data["agents"]:
        if name.lower() in (a[k].lower() for k in ("route", "id", "display")):
            return a
    raise ValueError(f"unknown agent {name}")


def add(data, route, project, provider, role, cwd):
    while True:
        ident = "".join(secrets.choice("ABCDEFGHJKLMNPQRSTUVWXYZ23456789") for _ in range(6))
        if all(ident != a["id"] for a in data["agents"]):
            break
    data["agents"].append(dict(id=ident, route=route, project=project, provider=provider,
                               display=PREFIX[provider]+route, role=role, cwd=str(Path(cwd).resolve())))
    validate(data)


def get(data, path):
    conn = http.client.HTTPConnection(urlsplit(data.get("server", SERVER)).netloc, timeout=5)
    try:
        conn.request("GET", path)
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError(f"{path}: HTTP {response.status}")
        return json.load(response)
    finally:
        conn.close()


def roster(data):
    rows, path = {}, "/agents"
    while True:
        page = get(data, path)
        for row in page["agents"]:
            rows[row["name"].lower()] = row
        cursor = page.get("next")
        if not cursor:
            return rows
        if not ROUTE.fullmatch(cursor) or path == "/agents?after=" + cursor:
            raise ValueError("invalid roster cursor")
        path = "/agents?after=" + cursor


def identity(data, a, row, enroll=False):
    if not row:
        return "absent"
    if a["provider"] != "service" and row.get("provider") != a["provider"]:
        return "provider mismatch"
    key = get(data, f"/agents/{a['route']}/key").get("publicKey")
    if not key:
        return "unsigned"
    if enroll:
        a.setdefault("publicKey", key)
    if not a.get("publicKey"):
        return "unpinned"
    if key != a["publicKey"]:
        return "key changed"
    return "listening" if row.get("presence", {}).get("listening") else "offline"


def status(data):
    rows = roster(data)
    for a in data["agents"]:
        row = rows.get(a["route"].lower())
        print(f"{a['project']:18} {a['role']:15} {a['display']:23} {a['id']}  "
              f"{identity(data,a,row):18} queued={(row or {}).get('queued','-')}")


def select(data, project, role=None, provider=None, agent=None, allow_offline=False):
    rows = roster(data)
    target = resolve(data, agent) if agent else None
    candidates = []
    for a in data["agents"]:
        if a["project"].casefold() != project.casefold() or a["provider"] == "service" or a["role"] == "orchestrator":
            continue
        if (role and role != a["role"]) or (provider and provider != a["provider"]) or (target and target != a):
            continue
        row = rows.get(a["route"].lower())
        state = identity(data, a, row)
        if state == "listening" or (allow_offline and state == "offline"):
            candidates.append((state != "listening", a["role"] != "lead", row.get("queued", 0), a["id"], a))
    if not candidates:
        raise ValueError(f"{project}: no matching trusted listener. Check status and enrollment.")
    return min(candidates)[-1]


def save(path, data):
    validate(data)
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as f:
        json.dump(data, f, indent=2)
        f.write("\n")
    os.replace(f.name, path)


@contextlib.contextmanager
def locked(path):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with path.with_suffix(".lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield


def parser():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--directory", type=Path, default=os.environ.get("MENTISCHAT_DIRECTORY", DEFAULT))
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("init")
    sub.add_parser("status")
    new = sub.add_parser("add")
    new.add_argument("project")
    new.add_argument("provider", choices=PREFIX)
    new.add_argument("route")
    new.add_argument("--role", default="worker")
    new.add_argument("--cwd", default=".")
    sub.add_parser("pin").add_argument("agent")
    bind = sub.add_parser("bind")
    bind.add_argument("agent")
    bind.add_argument("--thread", default=os.getenv("CODEX_THREAD_ID"))
    start = sub.add_parser("astra")
    start.add_argument("prompt", nargs="?", default="")
    return p, sub


def start_astra(data, path, prompt):
    a = resolve(data, "Astra")
    if a["role"] != "orchestrator" or a["provider"] != "openai":
        raise ValueError("expected Astra orchestrator")
    os.environ["MENTISCHAT_DIRECTORY"] = str(path)
    args = ["codex"]
    if a.get("thread"):
        args += ["resume", a["thread"]]
    args += ["--model", "gpt-6.3-astra"]
    intro = (ROOT / "skills/astra.md").read_text()
    os.chdir(a["cwd"])
    os.execvp("codex", args + [intro + "\nUser request:\n" + prompt])


def main():
    os.umask(0o077)
    p, sub = parser()
    args = p.parse_args()
    path = args.directory.expanduser().resolve()
    with locked(path):
        if args.cmd == "init":
            if path.exists():
                raise ValueError("directory already exists")
            data = {"server": SERVER, "agents": []}
            add(data, "Astra", "Fleet", "openai", "orchestrator", ROOT)
            save(path, data)
            return
        data = validate(json.loads(path.read_text()))
        if args.cmd == "add":
            add(data, args.route, args.project, args.provider, args.role, args.cwd)
            save(path, data)
        elif args.cmd in ("pin", "bind"):
            a = resolve(data, args.agent)
            state = identity(data, a, roster(data).get(a["route"].lower()), enroll=True)
            if state not in ("offline","listening"):
                raise ValueError(state)
            if args.cmd == "bind":
                if not args.thread or a.get("thread",args.thread) != args.thread:
                    raise ValueError("missing or conflicting Codex thread")
                a["thread"] = str(uuid.UUID(args.thread))
            save(path, data)
        elif args.cmd == "status":
            status(data)
        elif args.cmd == "astra":
            start_astra(data, path, args.prompt)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, subprocess.SubprocessError, http.client.HTTPException) as error:
        sys.exit(str(error))
