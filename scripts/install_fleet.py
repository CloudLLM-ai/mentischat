#!/usr/bin/env python3
"""Link local commands and the Codex skill. Never modify existing user files."""
from pathlib import Path
import argparse
import json
import plistlib
import shutil
import os
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def install(home):
    links = {
        home/".local/bin/mentis-fleet": ROOT/"scripts/mentis_fleet.py",
        home/".local/bin/mentis-worker": ROOT/"scripts/mentis_worker.py",
        home/".local/bin/mentis-wake": ROOT/"scripts/mentis_wake.py",
        home/".codex/skills/mentis-fleet": ROOT/"skills/mentis-fleet",
    }
    for dest, src in links.items():
        if os.path.lexists(dest) and dest.resolve() != src:
            raise ValueError(f"already exists: {dest}")
    for dest, src in links.items():
        dest.parent.mkdir(parents=True, exist_ok=True)
        if not dest.exists():
            dest.symlink_to(src)
    directory = home/".cloudllm/mentischat/directory.json"
    if not directory.exists():
        subprocess.run([sys.executable, str(ROOT/"scripts/mentis_fleet.py"),
                        "--directory",str(directory),"init"],check=True)
    print("Fleet directory:",directory)


def launchd_path(codex, current):
    """PATH for the job: codex's folder first (its npm launcher runs
    `#!/usr/bin/env node`, and launchd's own PATH has no node), then the
    caller's PATH, then the system folders."""
    parts = [str(Path(codex).resolve().parent), str(Path(codex).parent)]
    parts += [p for p in current.split(":") if p]
    parts += ["/usr/bin","/bin","/usr/sbin","/sbin"]
    seen = []
    for part in parts:
        if part not in seen:
            seen.append(part)
    return ":".join(seen)


def render_job(template, values):
    """Fill every __PLACEHOLDER__ in the launchd template's arguments and
    environment; refuse a template that still has one afterwards."""
    job = plistlib.loads(template)
    def fill(text):
        for key,value in values.items():
            text = text.replace(key,value)
        return text
    job["ProgramArguments"] = [fill(arg) for arg in job["ProgramArguments"]]
    env = job.get("EnvironmentVariables",{})
    job["EnvironmentVariables"] = {k:fill(v) for k,v in env.items()}
    left = [v for v in job["ProgramArguments"]+list(job["EnvironmentVariables"].values())
            if "__" in v and v.split("__")[1].isupper()]
    if left:
        raise ValueError(f"template placeholders left unfilled: {left}")
    return job


def wake(home):
    """Install the opt-in per-user macOS watcher. Do not replace other jobs."""
    if sys.platform != "darwin":
        raise ValueError("use mentis-wake directly on non-macOS systems")
    import mentis_fleet
    import mentis_wake
    directory = home/".cloudllm/mentischat/directory.json"
    data = mentis_fleet.validate(json.loads(directory.read_text()))
    mentis_wake.bindings(data)
    codex = shutil.which("codex")
    if not codex:
        raise ValueError("codex missing from PATH")
    template = ROOT/"launchd/com.mentischat.wake.plist"
    log = home/"Library/Logs/mentischat/wake.log"
    log.parent.mkdir(parents=True,exist_ok=True)
    job = render_job(template.read_bytes(), {
        "__PYTHON__":sys.executable, "__DIRECTORY__":str(directory),
        "__ROOT__":str(ROOT), "__CODEX__":codex, "__LOG__":str(log),
        "__PATH__":launchd_path(codex, os.environ.get("PATH","")),
    })
    dest = home/"Library/LaunchAgents"/template.name
    dest.parent.mkdir(parents=True,exist_ok=True)
    if dest.exists():
        if dest.is_symlink() or plistlib.loads(dest.read_bytes()) != job:
            raise ValueError(f"refusing to replace {dest}")
    else:
        with dest.open("xb") as out:
            plistlib.dump(job,out)
    domain = f"gui/{os.getuid()}"
    service = domain+"/"+job["Label"]
    found = subprocess.run(["launchctl","print",service],capture_output=True)
    if found.returncode:
        subprocess.run(["launchctl","bootstrap",domain,str(dest)],check=True)
    print("Loaded",service)


if __name__ == "__main__":
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wake",action="store_true",help="also load the macOS agent for bound threads")
    args = parser.parse_args()
    install(Path.home())
    if args.wake:
        wake(Path.home())
