#!/usr/bin/env python3
"""Stdio-only tools for a dedicated, already bound local coordinator."""
import contextlib
import io
import json
import os
from pathlib import Path
import sys

import mentis_fleet as fleet

TOOLS = {
    "status": ("Read project availability and local labels.", {}),
    "dispatch": ("Send one signed request to a trusted project listener.",
                 {"project":str,"request":str,"provider":str,"role":str}),
    "collect": ("Pull and record only Astra's signed inbox. Wait up to 30 seconds.", {"wait":int}),
    "tasks": ("Show up to 100 recent task states and replies.", {}),
    "voice-reply": ("Send a status response only to the pinned voice gateway.", {"text":str}),
    "answer": ("Return a terminal answer for a pending local ticket.", {"ticket":str,"text":str}),
}
OPTIONAL = {"role","provider","wait"}


def tools():
    return [dict(name=name,description=desc,inputSchema={
        "type":"object","additionalProperties":False,
        "properties":{k:{"type":"integer" if v is int else "string"} for k,v in spec.items()},
        "required":[k for k in spec if k not in OPTIONAL]})
        for name,(desc,spec) in TOOLS.items()]


def call(path, thread, name, fields):
    if name not in TOOLS or not isinstance(fields,dict):
        raise ValueError("unknown tool or invalid arguments")
    spec = TOOLS[name][1]
    if (set(fields)-set(spec) or set(spec)-OPTIONAL-set(fields)
            or any(type(v) is not spec[k] for k,v in fields.items())):
        raise ValueError("invalid arguments")
    if not 0 <= fields.get("wait",0) <= 30:
        raise ValueError("wait out of range")
    with fleet.locked(path):
        data = fleet.validate(json.loads(path.read_text()))
        a = fleet.resolve(data,"Astra")
        if not thread or a.get("thread") != thread or a["role"] != "orchestrator":
            raise ValueError("Astra binding changed")
        args = fleet.argparse.Namespace(cmd=name,role=None,provider=None,agent=None,
                                        allow_offline=False,seconds=300,wait=0)
        vars(args).update(fields)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            if name == "status":
                fleet.status(data)
            elif name == "answer":
                with contextlib.closing(fleet.ledger(path)) as db:
                    fleet.answer(db,args.ticket,args.text)
            else:
                fleet.run_tasks(args,path,data)
        return out.getvalue() or ("Answer recorded" if name=="answer" else "No entries")


def respond(path,thread,req):
    if "id" not in req:
        return None
    reply = dict(jsonrpc="2.0",id=req["id"])
    method = req.get("method")
    params = req.get("params",{})
    if method=="initialize":
        reply["result"] = dict(protocolVersion=params.get("protocolVersion","2025-06-18"),
                               capabilities={"tools":{}},serverInfo={"name":"astra_fleet","version":"1"})
    elif method=="tools/list":
        reply["result"] = {"tools":tools()}
    elif method=="ping":
        reply["result"] = {}
    elif method=="tools/call":
        try:
            text = call(path,thread,params["name"],params.get("arguments",{}))
            failed = False
        except (ValueError, TypeError, KeyError, OSError, fleet.sqlite3.Error,
                fleet.subprocess.SubprocessError, fleet.http.client.HTTPException) as err:
            text, failed = str(err), True
        reply["result"] = {"content":[{"type":"text","text":text}],"isError":failed}
    else:
        reply["error"] = {"code":-32601,"message":"Unknown method"}
    return reply


if __name__ == "__main__":
    os.umask(0o077)
    for line in sys.stdin:
        try:
            response = respond(Path(sys.argv[1]),sys.argv[2],json.loads(line))
        except (ValueError,TypeError,AttributeError):
            response = {"jsonrpc":"2.0","id":None,"error":{"code":-32600,"message":"Invalid request"}}
        if response is not None:
            print(json.dumps(response),flush=True)
