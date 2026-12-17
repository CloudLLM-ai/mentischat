#!/usr/bin/env python3
"""Check the local parts of a Codex mobile setup without starting or pairing anything."""
import argparse
import http.client
import json
import shutil
import subprocess
import sys
from urllib.parse import quote


def get(path):
    # Fixed loopback origin, no redirect handling, no environment proxies.
    conn = http.client.HTTPConnection("127.0.0.1", 9480, timeout=3)
    try:
        conn.request("GET", path)
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError(f"{path} returned HTTP {response.status}")
        return json.loads(response.read(2 ** 20))
    finally:
        conn.close()


def supports(*args):
    if not shutil.which(args[0]):
        return False
    try:
        result = subprocess.run([*args, "--help"], timeout=5,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return result.returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        return False


def check(route):
    capable = supports("codex", "remote-control")
    print("Codex remote-control command:", "available" if capable else "unavailable")
    print("Optional cloudflared client:", "found" if shutil.which("cloudflared") else "absent")
    health = get("/health")
    print("In-process gateway:", health.get("gateway", {}).get("state", "unknown"))
    ready = bool(health.get("ready"))
    print("Local daemon:", "ready" if ready else "unavailable")
    page = get("/agents")
    seen = set()
    while True:
        entries = page["agents"]
        for agent in entries:
            if agent["name"].casefold() == route.casefold():
                print("Orchestrator:", "registered")
                listening = agent.get("presence", {}).get("listening")
                print("Listener:", "connected" if listening else "absent")
                return capable and ready and bool(listening)
        if not entries or not page.get("next"):
            break
        cursor = page["next"]
        if cursor in seen:
            raise ValueError("repeated roster cursor")
        seen.add(cursor)
        page = get("/agents?after=" + quote(cursor, safe=""))
    print("Orchestrator: absent")
    return False


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--route", default="Astra")
    options = parser.parse_args()
    print("Pairing, account eligibility, wake and reply require an end-to-end test.")
    try:
        sys.exit(0 if check(options.route) else 1)
    except (OSError, http.client.HTTPException, ValueError, KeyError, TypeError) as error:
        sys.exit(f"Cannot check local daemon: {error}")
