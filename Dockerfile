# syntax=docker/dockerfile:1
# The images of the Compose Quickstart (week 4, T4.1), from one file:
#
#   board  the `board` binary, with the web UI inside, and the policies;
#          runs `board serve`
#   demo   both TypeScript packages built, git, and the `board` binary;
#          runs scripts/demo.sh against the board service, or, as Compose's
#          `scaler` service, `board scale` with the docker provider, which
#          starts the plan and classifier workers on this same image
#   mcp    the MCP server (week 5), serving Streamable HTTP on port 7800
#
# A version tag publishes them to GHCR (.github/workflows/images.yml), so a
# clean clone pulls them instead of compiling Rust. compose.yaml keeps
# `build:` as the fallback:
#
#   docker build --target board -t ghcr.io/asosunag/magent-board .
#   docker build --target demo  -t ghcr.io/asosunag/magent-demo .
#   docker build --target mcp   -t ghcr.io/asosunag/magent-mcp .
#
# Both run as uid 1000, so the demo can read the admin token the board
# writes, readable by its owner only, to their shared volume.

ARG RUST_VERSION=1
ARG NODE_VERSION=22

# ---- the web UI, built ----------------------------------------------------
# Static files the board binary embeds and serves at /ui (week 6, design
# decision 13), so the board image stays one process.
FROM node:${NODE_VERSION}-bookworm-slim AS web-build
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web ./
RUN npm run build

# ---- the release binary --------------------------------------------------
FROM rust:${RUST_VERSION}-bookworm AS rust-build
WORKDIR /src
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY crates crates
COPY --from=web-build /web/dist web/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p magent-cli \
    && cp target/release/board /usr/local/bin/board

# ---- board: a small runtime image ----------------------------------------
FROM debian:bookworm-slim AS board
LABEL org.opencontainers.image.source="https://github.com/AsoSunag/MAgent" \
      org.opencontainers.image.description="MAgent's board: the task API and the lease sweeper over one SQLite file" \
      org.opencontainers.image.licenses="MIT"
RUN useradd --uid 1000 --user-group --home-dir /var/lib/magent --create-home --shell /usr/sbin/nologin magent
COPY --from=rust-build /usr/local/bin/board /usr/local/bin/board
COPY policies /etc/magent/policies
# Compose's pools (week 7, day 5): the plan and classifier workers, started
# by the scaler with the docker provider. They seed a board that lacks them;
# a pool only runs while a scaler that may scale it runs.
COPY docker/pools /etc/magent/pools
COPY --chmod=755 docker/board-entrypoint.sh /usr/local/bin/board-entrypoint.sh
USER magent
WORKDIR /var/lib/magent
VOLUME /var/lib/magent
EXPOSE 7700
HEALTHCHECK --interval=2s --timeout=5s --start-period=30s --retries=3 \
    CMD ["board", "health"]
# `board` with these arguments; it also points the board at Compose's
# Jaeger under `--profile otel` (docker/board-entrypoint.sh).
ENTRYPOINT ["/usr/local/bin/board-entrypoint.sh"]
CMD ["serve", "--addr", "0.0.0.0:7700", "--db", "/var/lib/magent/board.sqlite", \
     "--policies", "/etc/magent/policies", "--pools", "/etc/magent/pools", \
     "--admin-token-file", "/var/lib/magent/admin.token"]

# ---- the TypeScript packages, built --------------------------------------
FROM node:${NODE_VERSION}-bookworm-slim AS node-build
WORKDIR /magent
COPY workers/release-notes-agent/package.json workers/release-notes-agent/package-lock.json workers/release-notes-agent/
COPY connectors/github-intake/package.json connectors/github-intake/package-lock.json connectors/github-intake/
RUN cd workers/release-notes-agent && npm ci --no-audit --no-fund \
    && cd ../../connectors/github-intake && npm ci --no-audit --no-fund
COPY workers/release-notes-agent workers/release-notes-agent
COPY connectors/github-intake connectors/github-intake
RUN for package in workers/release-notes-agent connectors/github-intake; do \
      (cd "$package" && npm run build && npm prune --omit=dev --no-audit --no-fund) || exit 1; \
    done

# ---- demo: the workers, the demo script and the board client -------------
FROM node:${NODE_VERSION}-bookworm-slim AS demo
LABEL org.opencontainers.image.source="https://github.com/AsoSunag/MAgent" \
      org.opencontainers.image.description="MAgent's release-notes demo: the workers, the GitHub intake and scripts/demo.sh" \
      org.opencontainers.image.licenses="MIT"
# git for the workers, which read the mounted clone. The clone belongs to
# whoever cloned it on the host, so git is told to trust any owner.
RUN apt-get update \
    && apt-get install -y --no-install-recommends git ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && git config --system --add safe.directory '*'
WORKDIR /magent
COPY --from=node-build /magent/workers workers
COPY --from=node-build /magent/connectors connectors
COPY --from=rust-build /usr/local/bin/board target/release/board
COPY --chmod=755 scripts/demo.sh docker/demo-entrypoint.sh \
    docker/scaler-entrypoint.sh docker/instance-entrypoint.sh scripts/
# demo.sh keeps the workers' tokens and logs in .magent/, a volume in Compose.
# /repo, the drafter's working directory, holds only a .git file that points
# git at the clone's .git, which Compose mounts at /clone/.git. The git
# directory, its config included, is then outside the drafter's reach.
RUN mkdir -p .magent/demo && chown -R node:node .magent \
    && mkdir /repo && printf 'gitdir: /clone/.git\n' > /repo/.git
USER node
ENTRYPOINT ["/magent/scripts/demo-entrypoint.sh"]

# ---- the MCP server, built -----------------------------------------------
FROM node:${NODE_VERSION}-bookworm-slim AS mcp-build
WORKDIR /magent/connectors/mcp
COPY connectors/mcp/package.json connectors/mcp/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY connectors/mcp ./
RUN npm run build && npm prune --omit=dev --no-audit --no-fund

# ---- mcp: Claude's way onto the board, over Streamable HTTP --------------
# Serves http://<host>:7800/mcp. It holds no token: each client sends its
# copilot worker's token as `Authorization: Bearer <token>`. BOARD_URL
# names the board; compose.yaml sets it to the board service.
FROM node:${NODE_VERSION}-bookworm-slim AS mcp
LABEL org.opencontainers.image.source="https://github.com/AsoSunag/MAgent" \
      org.opencontainers.image.description="MAgent's MCP server: Claude Code and Claude Desktop work the board as a person's copilot, over Streamable HTTP" \
      org.opencontainers.image.licenses="MIT"
ENV NODE_ENV=production
WORKDIR /magent/mcp
COPY --from=mcp-build /magent/connectors/mcp/package.json ./
COPY --from=mcp-build /magent/connectors/mcp/node_modules node_modules
COPY --from=mcp-build /magent/connectors/mcp/dist dist
USER node
EXPOSE 7800
HEALTHCHECK --interval=5s --timeout=5s --start-period=10s --retries=3 \
    CMD ["node", "-e", "fetch('http://127.0.0.1:7800/health').then((r) => process.exit(r.ok ? 0 : 1), () => process.exit(1))"]
ENTRYPOINT ["node", "/magent/mcp/dist/main.js"]
CMD ["--http", "--host", "0.0.0.0", "--port", "7800"]
