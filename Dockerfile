# syntax=docker/dockerfile:1
# The images of the Compose Quickstart (week 4, T4.1), from one file:
#
#   board  the `board` binary and the policies; runs `board serve`
#   demo   both TypeScript packages built, git, and the `board` binary;
#          runs scripts/demo.sh against the board service
#
# A version tag publishes both to GHCR (.github/workflows/images.yml), so a
# clean clone pulls them instead of compiling Rust. compose.yaml keeps
# `build:` as the fallback:
#
#   docker build --target board -t ghcr.io/asosunag/magent-board .
#   docker build --target demo  -t ghcr.io/asosunag/magent-demo .
#
# Both run as uid 1000, so the demo can read the admin token the board
# writes, readable by its owner only, to their shared volume.

ARG RUST_VERSION=1
ARG NODE_VERSION=22

# ---- the release binary --------------------------------------------------
FROM rust:${RUST_VERSION}-bookworm AS rust-build
WORKDIR /src
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY crates crates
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
USER magent
WORKDIR /var/lib/magent
VOLUME /var/lib/magent
EXPOSE 7700
HEALTHCHECK --interval=2s --timeout=5s --start-period=30s --retries=3 \
    CMD ["board", "health"]
ENTRYPOINT ["board"]
CMD ["serve", "--addr", "0.0.0.0:7700", "--db", "/var/lib/magent/board.sqlite", \
     "--policies", "/etc/magent/policies", "--admin-token-file", "/var/lib/magent/admin.token"]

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
COPY --chmod=755 scripts/demo.sh docker/demo-entrypoint.sh scripts/
# demo.sh keeps the workers' tokens and logs in .magent/, a volume in Compose.
# /repo, the drafter's working directory, holds only a .git file that points
# git at the clone's .git, which Compose mounts at /clone/.git. The git
# directory, its config included, is then outside the drafter's reach.
RUN mkdir -p .magent/demo && chown -R node:node .magent \
    && mkdir /repo && printf 'gitdir: /clone/.git\n' > /repo/.git
USER node
ENTRYPOINT ["/magent/scripts/demo-entrypoint.sh"]
