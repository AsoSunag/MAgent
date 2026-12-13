# Workers that start when the queue needs them (Docker Compose)

Under `--profile scale`, Compose runs a scaler beside the board: it reads the queue, and starts and stops worker containers for the board's pools, within the limits people set on each pool ([design decision 19](design-decisions.md#19-an-autoscaler-starts-workers-from-pools-that-people-set)). `--profile mcp` runs it too, because the two workers the MCP server's `create_plan` needs are pools now.

```sh
docker compose --profile scale up -d
docker compose --profile scale ps        # board, socket-proxy, scaler
docker ps --filter label=org.magent.scope=magent   # the workers it started
docker compose --profile scale down      # stops the workers first, then the rest
```

To run workers on this machine without Docker, `board up` does the same with the `process` provider: [laptop.md](laptop.md). To run them anywhere else, write a provider: [providers.md](providers.md).

## What runs

| Service or container | What it does | What it can reach |
|---|---|---|
| `board` | the board, which seeds the pools in `docker/pools/` | the Compose network, and `magent-workers` |
| `scaler` | `board scale` with the `docker` provider and its own `scaler` token, which only scales | the board, and the socket proxy on the internal `docker-api` network |
| `socket-proxy` | [wollomatic/socket-proxy](https://github.com/wollomatic/socket-proxy), the only service with the Docker socket. It answers the scaler alone, and only `GET /containers/json` and `POST` to `/containers/create`, `/containers/{id}/start` and `/containers/{id}/stop`, with no bind mounts | the Docker socket |
| `magent-planners-1-…`, `magent-classifiers-1-…` | one container per slot of a pool, on the demo image | the board, on `magent-workers`; not the proxy |

The two pools, `planners` (works `plan`) and `classifiers` (works `classify-task`), have `min: 1` and `max: 2`, so one of each always runs, as the static `agents` service did before week 7, and a second starts while a queue is long. An admin person changes their size with `board pool change`, the MCP tool `change_pool`, or the Workers tab; each change is a `pool_changed` event with who and why, and each step the scaler takes is a `pool_scaled` event.

## How a worker gets its token

The scaler asks the board to start a slot, which answers a one-time join code. The docker provider creates the slot's container with that code in `BOARD_JOIN_CODE`, and the container's entrypoint (`/magent/scripts/instance-entrypoint.sh`) trades it for the slot's token with `board worker join`, keeps the token in a private folder inside the container, and runs the worker. The scaler and the provider never hold a worker's token, and the code works once, so a copy of it read later with `docker inspect` is spent. Stopping a slot disables its worker, which revokes the token.

## The model key

With an `ANTHROPIC_API_KEY` in `.env`, the scaler passes it to the pools that ask for it in `start.pass_env` (`classifiers` does, `planners` does not), and their workers use real models: each suggestion is billed to that key. Without one, they use keyword fakes.

## Limits

Every limit applies, and the lowest wins. The scaler aims each pool at what its queue asks for (`queued / tasks_per_worker`, rounded up, and at least `min`), held under:

| Limit | What it caps | Who sets it |
|---|---|---|
| `max` | the pool's instances | an admin person, in the pool (`pool_changed`) |
| `max_concurrent` | claims of one task type at once, whoever claims them, so the work the pool may still take | an admin person, in the type's policy: `claim.max_concurrent`, changed with `board policy max-concurrent TYPE N --reason …` (`max_concurrent_changed`) |
| `provider` | what the provider runs and has room for: `scale.yaml` and, for `process`, the machine | the scaler's machine; the scaler reports it each look, and the board keeps it in memory |
| `budget` | the pool's worker-hours per day (`scale.max_worker_hours_per_day`), counted since midnight UTC from when its slots were enabled; once spent, the pool is held at 0 until the next day | an admin person, in the pool |
| `board` | scaled workers over every pool | `board serve --max-scaled N` (`BOARD_MAX_SCALED`), a safety net |

`board demand`, `GET /demand` and the Workers tab show each pool's `asked`, `running` and `size`, each limit as a number of instances, and the one that binds, such as "3 wanted, 1 running, capped by provider capacity at 1". The board records `pool_capped` once when a limit starts holding a pool back (or another one takes over) and `pool_uncapped` once when none does, so the pool's history shows it without an event per look. The board enforces the type limit at claim time, for every worker, and refuses a slot start past the budget or the ceiling with 409 `pool.capped`; the scaler stops only idle instances above the size, so a busy one finishes its task first.

To cap what all the containers together may use, mount a `scale.yaml` into the scaler (at `/magent/scale.yaml`, its working folder) with a `docker` block:

```yaml
providers:
  docker:
    max_instances: 4
    cpus: 2
    memory: 4G
```

Each container gets its pool's `resources` as Docker limits (half a CPU and 512 MiB unless the pool says).

## The scaler is trusted

The socket proxy checks which calls reach Docker (list, create, start and stop containers, with no bind mounts), not what a create asks for. The docker provider is what keeps a container unprivileged: it refuses a pool `start` block that asks for anything but an image, a command, a working folder and environment variables, and creates each container with no capabilities and `no-new-privileges`. A scaler process that someone took over could still ask the proxy for a privileged or host-network container, so treat the scaler like the board: run the image you built or pulled from this repository, and do not give anyone else a shell in it. The instances, which run model-driven code, cannot reach the proxy at all.
