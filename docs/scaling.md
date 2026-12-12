# Workers that start when the queue needs them (Docker Compose)

Under `--profile scale`, Compose runs a scaler beside the board: it reads the queue, and starts and stops worker containers for the board's pools, within the limits people set on each pool ([design decision 19](design-decisions.md#19-an-autoscaler-starts-workers-from-pools-that-people-set)). `--profile mcp` runs it too, because the two workers the MCP server's `create_plan` needs are pools now.

```sh
docker compose --profile scale up -d
docker compose --profile scale ps        # board, socket-proxy, scaler
docker ps --filter label=org.magent.scope=magent   # the workers it started
docker compose --profile scale down      # stops the workers first, then the rest
```

The v1.2.1 images on GHCR predate the scaler. Until v1.3.0 is published, build this clone's: `MAGENT_TAG=dev docker compose --profile scale up -d --build`.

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

## Limits on this machine

The scaler starts what the queue wants, within each pool's `max` and what the provider has room for. To cap what all the containers together may use, mount a `scale.yaml` into the scaler (at `/magent/scale.yaml`, its working folder) with a `docker` block:

```yaml
providers:
  docker:
    max_instances: 4
    cpus: 2
    memory: 4G
```

Each container gets its pool's `resources` as Docker limits (half a CPU and 512 MiB unless the pool says).
