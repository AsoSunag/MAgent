# Quickstart: MAgent in 5 minutes with Docker Compose

This runs one release-notes run from a clean clone: four agents plan, summarise, draft and translate release notes for a range of this repository's history, you approve each result that waits for a person, sign off, and the run reaches done. You need Docker (Docker Desktop on Windows or macOS) and git; no Rust, no Node and no API key.

## Run it

Windows PowerShell 5.1:

```powershell
git clone https://github.com/AsoSunag/MAgent.git
cd MAgent
docker compose up -d --wait          # the board, with its database in a volume, and the web UI
docker compose run --rm demo         # one release-notes run; answer each question
```

sh (Linux, macOS, Git Bash):

```sh
git clone https://github.com/AsoSunag/MAgent.git
cd MAgent
docker compose up -d --wait
docker compose run --rm demo
```

`docker compose up` pulls two images from GHCR, `magent-board` and `magent-demo`; if it cannot pull them, it builds them from the `Dockerfile`, which compiles Rust and takes several minutes the first time. The demo then registers the workers, creates a run for the range `v0.2..v0.3` of the clone and prints the run's tree as it moves. At each result that waits for a person it shows the result and asks:

- `Approve this result? [Y]es, [n]o (reject with feedback), [s]kip for now`: Enter approves. `n` sends the result back to the agent with your feedback, and the agent tries again.
- `Sign off the release notes: [S]hip or [h]old?`: Enter ships.

When every task is done it prints `board metrics`: for each task type and worker version, how many results were submitted, applied without review, approved and rejected.

## Fake models, or real ones

By default the workers use fake models: no API key, nothing billed, and every result is versioned `<version>+fake`, so `board metrics` never mixes them with real ones. To use Claude, put your key in a file named `.env` at the root of the clone (git ignores it):

```
ANTHROPIC_API_KEY=sk-ant-...
```

The demo reads the key from `.env` only, never from your shell, so a key you exported for something else does not start a paid run. With real models a run costs money, and `--yes` is refused: a person always decides.

## Other ranges and options

Every argument after `demo` goes to `scripts/demo.sh`:

```sh
docker compose run --rm demo --range v0.3..v1.0.0   # another range of tags in the clone
docker compose run --rm demo --yes                  # fake models only: approve everything and ship
docker compose run --rm demo --help
```

The range's tags must exist in the clone (`git tag` lists them). The demo reads the clone's git history read-only (only `.git`, mounted at `/clone/.git` outside the drafter's working directory, so neither your `.env` nor `.git/config` is visible to it), so a tag you add with `git tag v0.4 <commit>` is seen at once.

## Watch it in the web UI

The board serves a web UI at <http://127.0.0.1:7700/ui>, on this machine's loopback only. To review the demo's results there instead of in the terminal, register yourself as a person and sign in with the token it prints (the same command in PowerShell 5.1 and sh):

```sh
docker compose exec board sh -c 'board worker register --token $(cat /var/lib/magent/admin.token) --id me --kind human --owner me --can chore'
```

Use an id other than `gautier`, the person the demo signs off as: the demo rotates that worker's token at every start, which would sign you out. Then run the demo without answering in the terminal (`s` skips a review for now) and approve or reject on the task's page. [web-ui.md](web-ui.md) covers the views, admin people (`MAGENT_ADMINS` in `.env`) and task types. With `docker compose --profile otel up -d`, each task page also links to its run's trace in Jaeger ([tracing.md](tracing.md)).

## Workers on other machines

To let a worker on another machine join this board over HTTPS, start Caddy with it: `docker compose --profile remote up -d`, then follow [remote-workers.md](remote-workers.md).

## Look around, and clean up

```sh
docker compose logs board                                  # the board's log
docker compose exec board cat /var/lib/magent/admin.token  # the admin token, for the board CLI
docker compose exec board board task list --url http://127.0.0.1:7700 --token <admin token>
docker compose down                                        # stop; the board's data stays
docker compose down -v                                     # stop and delete the board's data
```

The board writes its admin token to `/var/lib/magent/admin.token` in its volume (`board serve --admin-token-file`), readable only by the board and demo containers' user, instead of printing it. The token is issued once, on the first start of a new database: after `docker compose down -v` the next start issues a new one. The workers' tokens and logs are kept in a second volume, `demo-state`, between runs.

## How it is timed

The `quickstart` CI job runs these steps on every push from a clean checkout, unattended (`--yes`, fake models), with `scripts/quickstart-ci.sh`, and fails past 5 minutes. The job builds the commit's own images before it starts the clock, tagged `ci` through `MAGENT_TAG`, so it tests that commit rather than the release version `compose.yaml` pins.
