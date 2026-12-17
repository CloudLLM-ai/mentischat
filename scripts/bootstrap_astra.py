#!/usr/bin/env python3
"""Create a single resumable coordinator thread without prompting project workers."""
import json
import os
import subprocess
import sys
import uuid
from pathlib import Path

import mentis_fleet as f


def thread_id(output):
    events = [json.loads(line) for line in output.splitlines() if line.strip()]
    ids = [e["thread_id"] for e in events if e.get("type") == "thread.started"]
    if len(ids) != 1 or not any(e.get("type") == "turn.completed" for e in events):
        raise ValueError("no completed Codex thread, inspect the session before retrying")
    return str(uuid.UUID(ids[0]))


def main():
    os.umask(0o077)
    path = Path(os.getenv("MENTISCHAT_DIRECTORY",f.DEFAULT)).expanduser().resolve()
    with f.locked(path):
        data = f.validate(json.loads(path.read_text()))
        a = f.resolve(data,"Astra")
        if a["role"] != "orchestrator" or a.get("thread"):
            raise ValueError("expected an unbound Astra coordinator")
        if f.identity(data,a,f.roster(data).get("astra")) not in ("offline","listening"):
            raise ValueError("enroll and verify the Astra route first")
        intro = (f.ROOT/"skills/astra.md").read_text()
        result = subprocess.run(["codex","exec","--json","--model","gpt-6.3-astra",
                                 "--sandbox","workspace-write","-"],cwd=a["cwd"],text=True,
                                input=intro+"\nThis turn is initialization only. The launcher handles enrollment. "
                                "Do not call tools, send messages or take any action. Reply only 'Astra ready'.",
                                capture_output=True,timeout=120)
        if result.returncode:
            for line in result.stdout.splitlines():
                event = json.loads(line)
                if event.get("type") == "error":
                    print(str(event.get("message",""))[:320],file=sys.stderr)
            raise ValueError("Codex did not complete initialization. No binding saved.")
        a["thread"] = thread_id(result.stdout)
        f.save(path,data)
        print("Astra thread bound. Use mentis-fleet astra to open it.")


if __name__ == "__main__":
    try:
        main()
    except (OSError,ValueError,KeyError,subprocess.SubprocessError) as exc:
        sys.exit(str(exc))
