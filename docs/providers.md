# Writing a provider

A provider is the program the scaler asks to run a pool's workers somewhere: as local processes, as containers, as Kubernetes Jobs, on cloud machines or over SSH. Three are built into the `board` binary (`process`, `docker` and `fake`); any other is a small program you write, in any language, with nothing compiled into the board ([design decision 19](design-decisions.md#19-an-autoscaler-starts-workers-from-pools-that-people-set), point 7). This page gives the protocol, a working provider in about 35 lines of Python, and the rules a provider must keep.

## The protocol

The scaler runs the provider once per request, like a git credential helper: it writes one JSON object on the provider's stdin and reads one JSON object from its stdout. The provider exits 0 with its answer, or non-zero with `{"error": "..."}`. Its stderr goes to the scaler's log. It must answer within 60 seconds plus the stop's grace period.

Every request carries `call`, `config` (the provider's block of `scale.yaml`, as written there) and `state_dir` (a folder the provider may keep its state in, the same for every call).

| `call` | Request also holds | Answer |
|---|---|---|
| `describe` | `pools`: what one instance of each pool needs, such as `{"classifiers": {"cpus": 0.5, "memory": 536870912}}` (memory in bytes; other keys are named resources such as `unreal: 1`) | `name`, `capacity` and `free` (each `{"instances"?, "cpus"?, "memory"?, "named"?}`, a missing field meaning no limit), `fits`: how many more instances of each pool fit now, and optionally `cost_per_hour` and `labels` |
| `start` | `pool`, `slot`, `worker` (the slot's worker id, such as `classifiers-1`), `board_url`, `join_code`, `start` (the pool's `start` block, as the board holds it) and `resources` | `{"instance": "<id>"}` |
| `stop` | `instance`, `grace_seconds` | `{"stopped": true}` |
| `list` | `pool`, or none for every pool | `{"instances": [{"instance", "pool", "slot", "state"}]}`, where `state` is `running` or `exited` |

The scaler calls `describe` before it starts a slot and each time it looks at a pool, and reports what fits to the board, where it becomes the pool's `provider` limit ([scaling.md](scaling.md#limits)). A pool with `fits: 0` is not started. It calls `list` on every look, to find instances that exited (it then stops their slot, which revokes their token) and to rebuild its view after a restart.

## An example in about 35 lines

[examples/providers/magent-provider-local.py](../examples/providers/magent-provider-local.py) runs each slot as a local process, for Linux and macOS. It is the same job as the built-in `process` provider, written as the smallest provider that keeps every rule below:

```python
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
```

What each call does:

- **`describe`** counts its live instances against `max_instances` from its block of `scale.yaml` (2 if unset), and says that many more instances of any pool fit.
- **`start`** is idempotent by slot: if the slot's process still runs, it answers the same instance. Otherwise it runs `board worker join` with the slot's one-time code, which writes the slot's token to a file only this user reads, then starts the pool's `start.command` with `BOARD_URL` and `BOARD_TOKEN_FILE` naming that file, in its own process group, with its output in a log file.
- **`stop`** sends SIGTERM to the instance's process group and forgets it, token included. Stopping an instance that is already gone succeeds.
- **`list`** reports each instance it started, `running` or `exited`.

## Use it

Name the provider in a pool, and tell the scaler how to run it, in `scale.yaml` beside where you run `board up` or `board scale`:

```yaml
# pools/classifiers.yaml (a copy of examples/laptop/pools/classifiers.yaml)
pool: classifiers
provider: local
# ... the rest as in the example pool
```

```yaml
# scale.yaml
providers:
  local:
    command: [python3, examples/providers/magent-provider-local.py]
    max_instances: 1
```

Without a `command`, the scaler runs `magent-provider-NAME` from the `PATH`, so `chmod +x` the file and copy it there as `magent-provider-local` instead. Then follow [laptop.md](laptop.md) with `board up --pools pools`: the pool grows to one instead of two, and `board demand` says it is `capped by provider capacity at 1`. You can also try a call by hand:

```sh
echo '{"call": "describe", "config": {}, "state_dir": "/tmp/p", "pools": {"classifiers": {}}}' \
  | python3 examples/providers/magent-provider-local.py
# {"name": "local", "capacity": {"instances": 2}, "free": {"instances": 2}, "fits": {"classifiers": 2}}
```

CI runs this example against a real board in `the_example_provider_in_the_guide_scales_a_pool` (`crates/magent-cli/tests/scale.rs`): the pool grows to the provider's one instance, the instance joins with its own token, and an idle stop ends the process and revokes the token.

## The rules a provider keeps

1. **The join code is the only secret, and it goes to the instance alone.** The instance trades it for its token, or the provider does so on the instance's behalf and writes the token where only the instance reads it, as here. Never log the code, put it on a command line others can read, or answer it. The scaler never sees a worker's token, and neither does your answer. The code works once and expires after 15 minutes.
2. **Nothing but the answer on stdout.** The scaler reads stdout as one JSON object once the provider exits, so anything else there spoils the answer, including the output of an instance that inherits it. Send the instance's output to a log and your own messages to stderr. (The scaler hands each provider a file for its stdout rather than a pipe, so an instance that keeps the handle open, as every child does on Windows, never holds up the answer.)
3. **`start` and `stop` are idempotent by slot.** The scaler may repeat either after a timeout or a restart. A slot never runs two instances.
4. **`list` tells the truth.** Report an instance that died as `exited`, so its slot is stopped and its token revoked; report every instance you run, so the scaler can rebuild its view after a restart.
5. **Run the pool's `start` block, and nothing it did not ask for.** The block is board state that any token can read, and only an admin person can change it, so it never holds a secret: it names the environment variables or files your provider reads instead, as the docker provider's `pass_env` does. Refuse keys you do not understand, as the docker provider refuses `volumes` or `privileged`.
6. **`fits` is honest.** It is the provider's capacity limit, and the board takes the lowest of every limit. Answering more than fits only moves the failure to `start`.

Going further from the example: on another machine, run the instance over SSH and pass the join code on ssh's stdin, not its command line (`ssh host 'read -r BOARD_JOIN_CODE; export BOARD_JOIN_CODE; board worker join && exec …'`); on Kubernetes, create a Job per slot with the code in a Secret only that Job mounts, labelled with the pool and slot so `list` can find it. The example checks process ids, which a busy machine can reuse; a real provider keeps a firmer handle, such as the start time the `process` provider records.
