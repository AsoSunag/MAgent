#!/usr/bin/env python3
"""A MAgent provider in about 35 lines (docs/providers.md): one local process per slot."""
import json, os, signal, subprocess, sys
from pathlib import Path

req = json.load(sys.stdin)
home = Path(req["state_dir"]) / "local"
home.mkdir(parents=True, exist_ok=True)
pids = {f.stem: int(f.read_text()) for f in home.glob("*.pid")}
def alive(pid):
    try: return pid > 0 and os.kill(pid, 0) is None
    except OSError: return False
def entry(me): pool, slot = me.rsplit("-", 1); return {"instance": me, "pool": pool, "slot": int(slot)}

if req["call"] == "describe":
    most = int(req["config"].get("max_instances", 2))
    free = max(most - sum(map(alive, pids.values())), 0)
    out = {"name": "local", "capacity": {"instances": most}, "free": {"instances": free},
           "fits": {pool: free for pool in req["pools"]}}
elif req["call"] == "start":
    me = f"{req['pool']}-{req['slot']}"
    if not alive(pids.get(me, 0)):
        env = dict(os.environ, **req["start"].get("env", {}), BOARD_URL=req["board_url"],
                   BOARD_TOKEN_FILE=str(home / f"{me}.token"))
        subprocess.run(["board", "worker", "join"], env={**env, "BOARD_JOIN_CODE": req["join_code"]},
                       stdout=sys.stderr, check=True)  # the instance's token goes to its file
        log = open(home / f"{me}.log", "wb")  # never this provider's stdout, which is its answer
        child = subprocess.Popen(req["start"]["command"], env=env, stdin=subprocess.DEVNULL,
                                 stdout=log, stderr=log, start_new_session=True)
        (home / f"{me}.pid").write_text(str(child.pid))
    out = {"instance": me}
elif req["call"] == "stop":
    if alive(pid := pids.get(req["instance"], 0)): os.killpg(pid, signal.SIGTERM)
    for end in (".pid", ".token"): (home / (req["instance"] + end)).unlink(missing_ok=True)
    out = {"stopped": True}
else:  # list
    out = {"instances": [{**entry(me), "state": "running" if alive(pid) else "exited"}
                         for me, pid in pids.items() if req.get("pool") in (None, entry(me)["pool"])]}
print(json.dumps(out))
