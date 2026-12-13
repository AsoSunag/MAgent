# Run it on a laptop: workers that start when the queue needs them

This runs the board and its autoscaler in one process on your machine, with no Docker. A pool of classifier workers starts at zero, grows to two when you queue three tasks, and goes back to zero when the work is done ([design decision 19](design-decisions.md#19-an-autoscaler-starts-workers-from-pools-that-people-set)). You need git, Rust (stable) and Node 22.15 or later. No API key: the workers use fake models.

## Build

Windows PowerShell 5.1:

```powershell
git clone https://github.com/AsoSunag/MAgent.git
cd MAgent
cargo build --release -p magent-cli
Set-Location workers\release-notes-agent; npm.cmd ci; npm.cmd run build; Set-Location ..\..
```

sh (Linux, macOS, Git Bash):

```sh
git clone https://github.com/AsoSunag/MAgent.git
cd MAgent
cargo build --release -p magent-cli
(cd workers/release-notes-agent && npm ci && npm run build)
```

The first `cargo build` takes several minutes. To use the web UI as well, build it first (`cd web`, `npm ci`, `npm run build`), since the board embeds it when it compiles; without it, `/ui` says it was not built and everything below still works.

## Start the board and its scaler

From the clone's root:

```powershell
$env:PATH = "$PWD\target\release;$env:PATH"
board up --pools examples\laptop\pools
```

```sh
export PATH="$PWD/target/release:$PATH"
board up --pools examples/laptop/pools
```

`board up` is `board serve` with a scaler beside it. It creates `board.sqlite` in this folder, seeds the task types from `policies/` and the pool from [examples/laptop/pools/classifiers.yaml](../examples/laptop/pools/classifiers.yaml), and prints the admin token once. The pool says what to start (`node workers/release-notes-agent/dist/main.js --role classifier`), the worker it registers as (an `agent` that may claim `classify-task`), and its limits: `min: 0`, `max: 2`, and stop a worker after 30 idle seconds. Nothing runs yet, because nothing is queued.

## Queue work and watch the pool grow

In a second terminal, in the same folder, with the same `PATH` line, register yourself with the admin token and queue three plan steps to classify:

```powershell
$env:PATH = "$PWD\target\release;$env:PATH"
board worker register --token <admin token> --id me --kind human --owner me
$env:BOARD_TOKEN = "<the token it printed>"
foreach ($step in "Fix the flaky login test", "Write the v1.3.0 release notes", "Rename the scaler flag") {
  board task create --type classify-task --input "title=$step" --input-json 'candidates=[{\"type\":\"chore\"},{\"type\":\"release-notes.draft\"}]'
}
board demand
```

```sh
export PATH="$PWD/target/release:$PATH"
board worker register --token <admin token> --id me --kind human --owner me
export BOARD_TOKEN=<the token it printed>
for step in "Fix the flaky login test" "Write the v1.3.0 release notes" "Rename the scaler flag"; do
  board task create --type classify-task --input "title=$step" --input-json 'candidates=[{"type":"chore"},{"type":"release-notes.draft"}]'
done
board demand
```

`board demand` shows what the queue asks of the pool:

```
classify-task: 3 queued, 0 claimed, oldest 0s  pools classifiers
pool classifiers: 3 queued, 3 wanted, 0 running (min 0, max 2), capped by the pool's max at 2
```

Within two seconds the first terminal shows the scaler's step, `scale: classifiers: 0 -> 2 (3 queued, 2 wanted)`. The scaler took slots `classifiers-1` and `classifiers-2`, asked the board for a one-time join code for each, and the `process` provider started one worker per slot, which traded its code for its own token. The scaler never holds a worker's token. Each worker's token and output are in `board.scale/process/classifiers-1/` (git ignores the folder).

## Review, and watch it shrink

The workers claim the three tasks and submit a suggested type for each. `classify-task` is at L2, so each suggestion waits for a person:

```sh
board inbox                 # three results to review, each naming the slot that made it
board approve <task>        # or: board reject <task> --feedback "..."
```

Thirty seconds after its last task, each worker is stopped and its slot disabled, which revokes its token: `scale: classifiers: 2 -> 0 (0 queued, 0 wanted)`. Queue another step and the pool grows again. Press Ctrl-C in the first terminal to stop the board: `board up` stops every worker it started and disables their slots first.

CI runs these steps unattended on every push, in Windows PowerShell 5.1 and in sh (`scripts/laptop-ci.ps1` and `scripts/laptop-ci.sh`).

Each change is in the pool's history, with who made it and why: `board pool show classifiers` lists the `pool_scaled` steps, with the demand the scaler saw at each, and any `pool_capped` and `pool_uncapped` records.

## Make it yours

- **Change the pool's size.** The pool file only seeds a new board; from then on the board's event log holds the pool, and an admin person changes it with a reason: `board pool change classifiers --max 4 --reason "more steps this week" --token <admin token>`, or from the Workers tab once you are an admin person (`board up --admin me`). `board pool export` writes it back to a file.
- **Leave room for your own work.** The `process` provider uses every core but one and half the free memory, and counts half a CPU and 512 MiB per worker unless the pool's `resources` say otherwise. A `scale.yaml` in the folder you run `board up` from lowers that, never raises it, and so do `--cpus`, `--memory` and `--max-instances`:

  ```yaml
  providers:
    process:
      max_instances: 2
      cpus: 2
      memory: 2G
      resources: { unreal: 1 }   # a named resource a pool can ask for, such as one editor licence
  ```

- **Use Claude.** Remove the `MAGENT_FAKE_MODELS` line from the pool file before the first start (or with `board pool change`), and set `ANTHROPIC_API_KEY` in the terminal that runs `board up`: each worker inherits it, and each suggestion is billed to that key.
- **Require labels.** Give the pool's worker labels (`labels: { gpu: "true" }`) and a task a requirement (`board task create … --require gpu=true`): only a matching worker claims it, and demand picks the pool with the fewest labels that can serve it ([decision 18](design-decisions.md#18-workers-carry-labels-tasks-require-them-and-only-admins-set-labels)).
- **Run workers somewhere else.** A pool names its provider, and a provider is a small program: [providers.md](providers.md) shows one in about 35 lines. Under Docker Compose, the `docker` provider runs one container per slot: [scaling.md](scaling.md).
