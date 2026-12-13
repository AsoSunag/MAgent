# Publishing MAgent

The publish gate (week 4, Day 6): the checks the repository passes before it goes public, and the steps that make it public and publish the images. Sections 1 and 2 hold at any time; sections 3 to 5 are done once, by the owner.

## 1. The scans

`scripts/publish-gate.sh` (or `scripts/publish-gate.ps1` on Windows) runs them over the full history, not just the checked-out tree:

1. **gitleaks** over every commit, with `.gitleaks.toml`: gitleaks' default rules, plus an allowlist of the fake secrets the redaction and webhook tests plant on purpose. Each allowlisted value is a literal, so a real secret in the same file still fails.
2. **Local-state files**: no commit ever added `.magent/` (claim contexts hold upload tokens), a `*.sqlite` database (other than the store's test fixtures), a `*.token`, a `.env`, `board.data/`, a scaler's state folder (`board.scale/`, which holds its instances' tokens) or the intake's state files.
3. **Workflows**: none runs on `pull_request_target`, which hands a fork's pull request the repository's secrets.
4. **Terms**: with a terms file, no blob of any commit, no commit message and no author or committer holds one of the terms (case-insensitive, one per line). Put employer and client names and internal vocabulary there, and keep the file outside the repository.

The `publish-gate` and `publish-gate-ps51` CI jobs run scans 1 to 3 on every push. The terms scan needs the private list, so run it locally from a full clone (not `--depth`), with gitleaks installed (`winget install Gitleaks.Gitleaks` on Windows):

```powershell
powershell -ExecutionPolicy Bypass -File scripts\publish-gate.ps1 -Terms $HOME\magent-terms.txt
```

```sh
scripts/publish-gate.sh ~/magent-terms.txt
```

It ends with `publish-gate: passed`, or lists every finding and exits 1. If gitleaks finds a real secret: revoke it first, then rewrite the history while the repository is still private.

Commit authors and committers are published with the history: check that the names and email addresses `git log --all --format='%an <%ae>%n%cn <%ce>' | sort -u` prints are ones you want public.

## 2. Workflows on a public repository

A pull request from a fork runs `pull_request` workflows with a read-only token and no secrets, but `issue_comment`, `pull_request_review` and `workflow_run` runs get the repository's secrets whoever triggered them. So:

- `ci.yml` runs on `push` and `pull_request` only and uses no secret.
- `claude-code-review.yml` runs only on pull requests from this repository's own branches (and on a manual run).
- `claude.yml` answers `@claude` only from the owner, members and collaborators.
- `reviewer-agent.yml` runs only for this repository's own branches, and for comments and reviews by the owner, members, collaborators or `claude[bot]`. It looks up the pull request's head before checkout and stops on a fork's, since it builds and tests the pull request's code with a write token.
- `images.yml` runs only on a pushed version tag, which only the owner can push.

Before the switch, also set **Settings > Actions > General > Fork pull request workflows from outside collaborators** to *Require approval for all outside collaborators*.

## 3. Go public

1. Run the scans (section 1), with the terms file, on an up-to-date `main`.
2. **Settings > General > Danger Zone > Change visibility > Public.**
3. Push the earlier milestone tags, then tag v1 on `main`:

   ```powershell
   git checkout main; git pull
   git push origin v0.2 v0.3
   git tag -a v1.0.0 -m "MAgent v1"
   git push origin v1.0.0
   ```

   For a later release, first bump the image tag default in `compose.yaml` (the `${MAGENT_TAG:-<version>}` defaults) to the new version and merge that: `images.yml` refuses a tag that `compose.yaml` does not pin, so a clone of the tag never runs older images.

   `v0.2` and `v0.3` do not match `v*.*.*`, so only `v1.0.0` runs `images.yml`. It publishes `ghcr.io/asosunag/magent-board` and `ghcr.io/asosunag/magent-demo`, tagged `1.0.0`, `1.0` and `latest`.

## 4. Make the images public

A new GHCR package can start private even when its repository is public. For each of the two packages, open it under **Your profile > Packages**, then **Package settings > Danger Zone > Change visibility > Public**. Check it from a signed-out client:

```sh
docker logout ghcr.io
docker pull ghcr.io/asosunag/magent-board:1.0.0
docker pull ghcr.io/asosunag/magent-demo:1.0.0
```

## 5. Rerun the Quickstart

From a fresh clone of the public repository, in a new folder, follow the README's Quickstart and time it: `docker compose up` should now pull the images instead of building them, and the run should reach Done in under 5 minutes.

## 6. Later releases (v1.1.0 on)

The repository is already public, so a release is a tag and a check:

1. Merge a pull request that sets every image tag default in `compose.yaml` to the new version (`scripts/check-compose-tag.sh 1.3.0` passes), with the release's docs.
2. Tag `main` and push the tag:

   ```powershell
   git checkout main; git pull
   git tag -a v1.3.0 -m "MAgent v1.3.0"
   git push origin v1.3.0
   ```

   `images.yml` publishes `magent-board`, `magent-demo` and `magent-mcp`, each tagged with the version (`1.3.0`), its major.minor (`1.3`) and `latest`. The board image holds the web UI's build, so the UI needs no image of its own, and the demo image is also the image the Compose scaler starts its pools' workers from, so the scaled workers need none either.
3. A package that is new in this release (in v1.1.0, `magent-mcp`; in v1.2.0 and v1.3.0, none) starts private: make it public as in section 4, then check the pull from a signed-out client:

   ```sh
   docker logout ghcr.io
   docker pull ghcr.io/asosunag/magent-mcp:1.1.0
   ```

4. Create the GitHub Release from the tag with the release notes, and follow the release's quickstart from a fresh clone.
