# Remote workers: a worker on another machine

A worker does not have to run on the board's machine. This guide puts the board behind HTTPS and joins a worker from another machine with a one-time code, so its token never crosses a chat, a terminal or a log. The aim is basic, good-enough network security for a small team (design decision 17 in [design-decisions.md](design-decisions.md)).

## 1. Put the board behind HTTPS

The board itself keeps serving plain HTTP on its own machine. Something in front of it terminates TLS. Pick one:

- **Docker Compose with Caddy** (below): automatic HTTPS for a public name, or Caddy's own certificate authority on a LAN.
- **A private network such as Tailscale**: the tailnet encrypts the traffic, so no profile is needed. The board URL is then `http://` to a tailnet address, which the clients refuse unless you pass `--insecure` (or set `BOARD_INSECURE=1`), since they cannot tell a tailnet from any other network. Prefer Tailscale's own HTTPS (`tailscale serve`) to keep `https://`.
- **Another TLS proxy** (nginx, Traefik, a cloud load balancer): see [Any other proxy](#any-other-proxy).

### Docker Compose: `--profile remote`

On the board's machine:

```sh
# A LAN: Caddy's own certificate authority, for the address workers use.
MAGENT_SITE=192.168.1.20 docker compose --profile remote up -d

# A public name whose ports 80 and 443 reach this machine: Let's Encrypt.
MAGENT_SITE=board.example.com MAGENT_TLS=you@example.com docker compose --profile remote up -d
```

PowerShell:

```powershell
$env:MAGENT_SITE = '192.168.1.20'; docker compose --profile remote up -d
```

This adds the `caddy` service (`docker/Caddyfile`), which publishes ports 443 and 80 on every interface of the machine and proxies to the board. The board's own port is published on this machine's loopback only, for the web UI at `http://127.0.0.1:7700/ui`. `MAGENT_HTTPS_PORT` and `MAGENT_HTTP_PORT` move them if 443 or 80 is taken; the workers then add the port to the URL.

With `MAGENT_TLS=internal` (the default), Caddy creates its own certificate authority on first start. The board serves its public root at `GET /tls/root.pem` and shows its fingerprint with every invite, so each worker can pin it.

Caddy overwrites `X-Forwarded-For` and `X-Forwarded-Proto` on every request (`header_up` in `docker/Caddyfile`), and the board trusts those two headers from Caddy's fixed address on the `edge` network only (`BOARD_TRUSTED_PROXIES` in `compose.yaml`).

## 2. Invite the worker

On the board's machine, with the admin token:

```sh
docker compose exec board sh -c 'BOARD_TOKEN="$(cat /var/lib/magent/admin.token)" \
  board worker invite laptop-agent --kind agent --owner gautier --can release-notes.draft \
  --join-url https://192.168.1.20'
```

Outside Compose, run `board worker invite` with the admin token as for any registry command. An admin person can also invite from the web UI: *Invite a worker* in the Workers tab shows the same `board worker join` command with the code.

Leave out `--kind` and `--owner` to invite a worker that is already registered, such as one moving to a new machine: its current token keeps working until the join replaces it.

The answer is a join code, never a token:

```text
invited laptop-agent (agent, owner gautier); the code works once, until 2026-12-11T14:05:00Z
On the worker's machine, run:
  board worker join --url https://192.168.1.20 --code mgj_... --fingerprint 3f9a...
```

The code works once, for 15 minutes, and the board keeps only its hash. A newer invite for the same worker replaces it. Pass it to the person who runs the worker however you like: it is useless once used or expired.

## 3. Join from the worker's machine

```sh
board worker join --url https://192.168.1.20 --code mgj_... --fingerprint 3f9a...
```

The join:

1. Fetches the board's certificate authority, checks it has the fingerprint the invite showed, and refuses if not (someone may be in the way). Without `--fingerprint`, it trusts the operating system's roots, which is right for a public name; if those do not trust the board, it says the authority's fingerprint and stops without using the code.
2. Trades the code for the worker's token, which the board issues by rotating the worker's token (`worker_token_rotated`, recorded as the worker's own).
3. Writes the token to `~/.magent/<worker>.token` (or `--token-file`), readable only by you on Linux and macOS; on Windows the file takes the access of your profile folder. The token is never printed.
4. Saves the pinned authority beside it, as `~/.magent/<worker>.ca.pem`.

It then prints the settings to run the worker with:

| Setting | For |
|---|---|
| `BOARD_URL=https://192.168.1.20` | every client |
| `BOARD_TOKEN_FILE=~/.magent/laptop-agent.token` | the board CLI and the Node workers, instead of `BOARD_TOKEN` |
| `BOARD_CA_CERT=~/.magent/laptop-agent.ca.pem` | the board CLI (`--ca-cert`) |
| `NODE_EXTRA_CA_CERTS=~/.magent/laptop-agent.ca.pem` | the release-notes worker, the GitHub intake and the MCP server |

With a public certificate, only the first two are needed.

## What the board and the clients refuse

- **Plain HTTP beyond this machine.** The board CLI, the release-notes worker, the GitHub intake and the MCP server refuse an `http://` board URL whose host is not `localhost` or a loopback address, unless `--insecure` or `BOARD_INSECURE=1` is set. Compose sets it for the demo and the MCP server, whose `http://board:7700` never leaves the machine.
- **Guessing join codes.** `POST /join` takes 5 tries a minute per address, whatever their outcome; the sixth gets 429 with `Retry-After`. A used, replaced, expired or made-up code gets the same 401 `join.invalid_code`.
- **Guessing tokens.** An address that sends 5 unknown tokens in a minute, to any route or to the web UI's sign-in, gets 429 on every request that carries a token until the minute is up. Requests from loopback are not counted, so a misconfigured worker on the board's machine does not lock out the others.
- **A lost machine.** `board worker disable <id>`, or *Disable* in the web UI's Workers tab for an admin person, revokes its token, ends its web UI sessions and puts its claims back in the queue. A code still waiting for it no longer works.

The limits are per client address and kept in memory, so a restart forgets them. Behind a proxy the board can only tell clients apart if the proxy names them: on Docker Desktop, connections that come through a published port may all appear to come from one address, so the limits then apply to all remote clients together.

## See what a worker did

```sh
board worker tasks laptop-agent
```

lists the tasks the worker holds now and the ones it held before, newest first, with how each claim ended: `approved`, `rejected` (with the feedback), `applied`, `awaiting_approval`, `released`, `expired` or `cancelled`. It reads `GET /workers/{id}/tasks`, which folds them from the event log.

## Any other proxy

`board serve` needs two settings when a proxy terminates TLS in front of it:

- `--trusted-proxy <address or network>` (`BOARD_TRUSTED_PROXIES`): the proxy's own address as the board sees it. Only requests from there may name the client in `X-Forwarded-For`; the board takes the last address in it.
- `--tls-root <file>` (`BOARD_TLS_ROOT`), only if the proxy uses its own certificate authority: the authority's public certificate, as PEM.

The proxy **must overwrite, not append to or pass on**, two headers on every request:

- `X-Forwarded-Proto`: the board marks the web UI's session cookie `Secure` when it says `https`. A proxy that passes on a client's value lets a client on plain HTTP get a cookie that the browser then sends in the clear.
- `X-Forwarded-For`: the board takes the last address in it as the client's, for the rate limits. A proxy that appends keeps the client's own entries in front, which the board ignores; one that passes the header on untouched lets a client pick its address and dodge the limits.

In nginx that is `proxy_set_header X-Forwarded-Proto $scheme;` and `proxy_set_header X-Forwarded-For $remote_addr;` (not `$proxy_add_x_forwarded_for`). Keep the board's own port reachable from the proxy only: anything that reaches it directly bypasses TLS.
