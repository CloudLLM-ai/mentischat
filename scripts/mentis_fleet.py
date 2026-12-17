#!/usr/bin/env python3
"""Local project directory and signed task coordinator for MentisChat."""
import argparse
import hashlib
import sqlite3
import select as select_io
import time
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


class Proxy:
    """One signed client per operation. Only this client may pull Astra mail."""
    def __init__(self, data, binary="mentischat", harness="fleet"):
        if os.getenv("MENTISCHAT_SERVER"):
            raise ValueError("unset MENTISCHAT_SERVER for local fleet")
        self.proc = subprocess.Popen([binary, "client", "run", "--harness", harness, "--addr",
                                      urlsplit(data.get("server", SERVER)).netloc],
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.serial = 0

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.proc.stdin.close()
        try:
            self.proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        self.proc.stdout.close()

    def call(self, name, **args):
        self.serial += 1
        req = dict(jsonrpc="2.0", id=self.serial, method="tools/call",
                   params=dict(name=name, arguments=args))
        print(json.dumps(req), file=self.proc.stdin, flush=True)
        if not select_io.select([self.proc.stdout], [], [], 45)[0]:
            raise ValueError("proxy timeout, check history before retry")
        reply = json.loads(self.proc.stdout.readline())
        if reply.get("id") != self.serial or "result" not in reply:
            raise ValueError(f"{name}: {reply.get('error')}")
        result = reply["result"]
        text = result["content"][0]["text"]
        if result.get("isError"):
            raise ValueError(f"{name}: {text}")
        return json.loads(text)


def register(proxy, data, path):
    a = resolve(data, "Astra")
    if a["role"] != "orchestrator" or a["provider"] != "openai":
        raise ValueError("invalid Astra identity")
    proxy.call("register", agent="Astra", provider="openai", harness_name="codex",
               model_name="GPT-6.3-Astra", description="Project coordinator")
    state = identity(data, a, roster(data).get("astra"), enroll=True)
    if state not in ("listening","offline"):
        raise ValueError(state)
    save(path, data)


def ledger(path):
    db = sqlite3.connect(path.with_suffix(".sqlite3"))
    db.row_factory = sqlite3.Row
    db.execute("""CREATE TABLE IF NOT EXISTS task (
        id TEXT PRIMARY KEY, project TEXT, route TEXT, pin TEXT, request TEXT,
        deadline INTEGER, state TEXT, result TEXT, receipt TEXT)""")
    db.execute("CREATE TABLE IF NOT EXISTS mail (digest TEXT PRIMARY KEY, message TEXT)")
    db.execute("CREATE TABLE IF NOT EXISTS relay (id TEXT PRIMARY KEY, response TEXT)")
    return db


def answer(db,ticket,text):
    with db:
        changed = db.execute("UPDATE relay SET response=? WHERE id=? AND response IS NULL",
                             (text,ticket)).rowcount
        if not changed:
            raise ValueError("unknown or already answered ticket")


def relay(db, data, args):
    a = resolve(data,"Astra")
    if a["role"] != "orchestrator" or not a.get("thread"):
        raise ValueError("open mentis-fleet astra and enroll the coordinator first")
    active = os.getenv("CODEX_THREAD_ID")
    if args.cmd == "answer":
        if active != a["thread"]:
            raise ValueError("only the bound Astra thread may answer")
        answer(db,args.ticket,args.text)
        return
    if args.cmd == "result":
        row = db.execute("SELECT response FROM relay WHERE id=?", (args.ticket,)).fetchone()
        if not row:
            raise ValueError("unknown ticket")
        print(json.dumps({"ticket":args.ticket,"response":row["response"]}))
        return
    if a["thread"] == active:
        raise ValueError("already in Astra, dispatch by project instead")
    if identity(data,a,roster(data).get("astra")) not in ("offline","listening"):
        raise ValueError("Astra is absent or the key changed")
    ticket = secrets.token_hex(8)
    with db:
        db.execute("INSERT INTO relay VALUES(?,NULL)",(ticket,))
    print(f"Astra ticket {ticket}",flush=True)
    prompt = (f"Local operator request {ticket}. After responding, return the same answer "
              f"to this terminal via astra_fleet answer with ticket {ticket} if available, or via mentis-fleet answer {ticket} followed by one safely "
              "quoted argument. Retain native approvals. User request follows.\n"+args.request)
    result = subprocess.run(["codex","queue","--thread",a["thread"],"--message",prompt,"--resume"],
                            capture_output=True, text=True, timeout=45)
    if result.returncode or re.search("warn|fail|error",result.stdout+result.stderr,re.I):
        raise ValueError("queue or resume uncertain, check Astra before retrying")
    print(f"Queued. Retrieve with mentis-fleet result {ticket}")


def dispatch(db, proxy, a, request, seconds):
    tid = secrets.token_hex(8)
    deadline = int(time.time()) + seconds
    body = (f"Waiting for your reply\nTASK {tid} {request}\nDeadline UTC {time.strftime('%FT%TZ', time.gmtime(deadline))}. "
            f"Stay within existing permissions. Reply directly to Astra with 'No reply needed' "
            f"then a newline then ACK {tid}, followed in a separate message with the same marker "
            f"and DONE {tid} <result> or BLOCKED {tid} <reason>.")
    with db:
        db.execute("INSERT INTO task VALUES(?,?,?,?,?,?,'uncertain',NULL,NULL)",
                   (tid,a["project"],a["route"],a["publicKey"],request,deadline))
    receipt = proxy.call("send_message", **{"from":"Astra","to":a["route"],"body":body})
    with db:
        db.execute("UPDATE task SET state='sent', receipt=? WHERE id=?", (json.dumps(receipt),tid))
    return dict(id=tid,project=a["project"],agent=a["id"],notified=receipt.get("notified"))


def record(db, data, msg):
    raw = json.dumps(msg,sort_keys=True)
    digest = hashlib.sha256(raw.encode()).hexdigest()
    sender = msg.get("from","")
    if (sender.lower() == "chatgpt-voice" and msg.get("verified") is True
            and not msg.get("room") and (msg.get("to") or "").lower() == "astra"):
        with db:
            fresh = db.execute("INSERT OR IGNORE INTO mail VALUES(?,?)", (digest,raw)).rowcount
        if fresh:
            try:
                voice = resolve(data,sender)
                if (voice["route"] == "ChatGPT-Voice" and voice["role"] == "voice"
                        and identity(data,voice,roster(data).get("chatgpt-voice")) in ("offline","listening")):
                    return {"untrustedVoiceStatusRequest":msg["body"],"messageId":msg.get("id")}
            except (OSError,ValueError,http.client.HTTPException):
                pass
        return {"unmatched":msg.get("id"),"from":sender}
    match = re.fullmatch(r"No reply needed\s+(ACK|DONE|BLOCKED) ([a-f0-9]{16})(?:\s+(.+))?",
                         msg.get("body","").strip(), re.S)
    if not match or msg.get("verified") is not True or msg.get("room") or (msg.get("to") or "").lower() != "astra":
        with db:
            db.execute("INSERT OR IGNORE INTO mail VALUES(?,?)", (digest,raw))
        return {"unmatched":msg.get("id"),"from":sender}
    event,tid,body = match.groups()
    row = db.execute("SELECT * FROM task WHERE id=?", (tid,)).fetchone()
    accepted = False
    if row and sender.lower() == row["route"].lower() and (event=="ACK" or body):
        try:
            a = resolve(data,sender)
            accepted = (a["route"] == row["route"] and a.get("publicKey") == row["pin"]
                        and get(data,f"/agents/{sender}/key").get("publicKey") == row["pin"])
        except (ValueError, OSError, http.client.HTTPException):
            pass
    with db:
        db.execute("INSERT OR IGNORE INTO mail VALUES(?,?)", (digest,raw))
        if not accepted:
            return {"unmatched":msg.get("id"),"from":sender}
        if row["state"] not in ("DONE","BLOCKED"):
            db.execute("UPDATE task SET state=?,result=? WHERE id=?", (event,body,tid))
        return dict(db.execute("SELECT id,project,state,result FROM task WHERE id=?", (tid,)).fetchone())


def run_tasks(args, path, data):
    with contextlib.closing(ledger(path)) as db:
        if args.cmd == "tasks":
            for row in db.execute("SELECT id,project,route,state,deadline,result FROM task ORDER BY rowid DESC LIMIT 100"):
                print(json.dumps(dict(row,overdue=row["deadline"] < time.time() and row["state"] not in ("DONE","BLOCKED"))))
            return
        if args.cmd == "mail":
            for row in db.execute("SELECT message FROM mail ORDER BY rowid DESC LIMIT 100"):
                print(row[0])
            return
        active = os.getenv("CODEX_THREAD_ID")
        bound = resolve(data,"Astra").get("thread")
        if active and bound and active != bound:
            raise ValueError("use mentis-fleet ask from other Codex threads")
        with Proxy(data) as proxy:
            register(proxy,data,path)
            if args.cmd == "enroll":
                if args.bind:
                    a = resolve(data,"Astra")
                    thread = str(uuid.UUID(os.environ.get("CODEX_THREAD_ID","")))
                    if a.setdefault("thread",thread) != thread:
                        raise ValueError("Astra already bound to a different thread")
                    save(path,data)
                return
            if args.cmd == "dispatch":
                worker = select(data,args.project,args.role,args.provider,args.agent,args.allow_offline)
                print(json.dumps(dispatch(db,proxy,worker,args.request,args.seconds)))
                return
            if args.cmd == "voice-reply":
                voice = resolve(data,"ChatGPT-Voice")
                if (voice["route"] != "ChatGPT-Voice" or voice["role"] != "voice"
                        or identity(data,voice,roster(data).get("chatgpt-voice")) not in ("offline","listening")):
                    raise ValueError("voice identity not trusted")
                print(json.dumps(proxy.call("send_message",to="ChatGPT-Voice",body="No reply needed\n"+args.text)))
                return
            for page in range(20):
                result = proxy.call("check_inbox", agent="Astra", wait_ms=0 if page else args.wait*1000)
                for msg in result["messages"]:
                    print(json.dumps(record(db,data,msg)))
                if not result.get("remaining"):
                    return
            raise ValueError("page limit reached, collect again")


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
    sub.add_parser("ask").add_argument("request")
    sub.add_parser("result").add_argument("ticket")
    answer = sub.add_parser("answer")
    answer.add_argument("ticket")
    answer.add_argument("text")
    start = sub.add_parser("astra")
    start.add_argument("prompt", nargs="?", default="")
    sub.add_parser("enroll").add_argument("--bind", action="store_true")
    sub.add_parser("collect").add_argument("--wait",type=int,default=0,choices=range(31))
    sub.add_parser("tasks")
    sub.add_parser("mail")
    sub.add_parser("voice-reply").add_argument("text")
    send = sub.add_parser("dispatch")
    send.add_argument("project")
    send.add_argument("request")
    send.add_argument("--provider",choices=PREFIX)
    send.add_argument("--agent")
    send.add_argument("--role")
    send.add_argument("--allow-offline",action="store_true")
    send.add_argument("--seconds",type=int,default=300)
    return p, sub


def start_astra(data, path, prompt):
    a = resolve(data, "Astra")
    if a["role"] != "orchestrator" or a["provider"] != "openai":
        raise ValueError("expected Astra orchestrator")
    os.environ["MENTISCHAT_DIRECTORY"] = str(path)
    args = ["codex"]
    if a.get("thread"):
        tool_args = [str(ROOT/"scripts/fleet_mcp.py"),str(path),a["thread"]]
        args += ["resume", a["thread"],
                 "-c", "mcp_servers.astra_fleet.command="+json.dumps(sys.executable),
                 "-c", "mcp_servers.astra_fleet.args="+json.dumps(tool_args)]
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
        elif args.cmd in ("ask","answer","result"):
            with contextlib.closing(ledger(path)) as db:
                relay(db,data,args)
        elif args.cmd == "astra":
            start_astra(data, path, args.prompt)
        else:
            run_tasks(args,path,data)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, sqlite3.Error, subprocess.SubprocessError, http.client.HTTPException) as error:
        sys.exit(str(error))
