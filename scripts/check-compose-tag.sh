#!/usr/bin/env sh
# Checks that every MAgent image in compose.yaml defaults to the given
# version: `image: ghcr.io/asosunag/magent-<name>:${MAGENT_TAG:-<version>}`,
# and the scaler's MAGENT_DOCKER_IMAGE, the image its instances run.
# images.yml runs it before publishing a tag, so a release cannot ship a
# Quickstart that pins one image to the new version and another to the old.
#
#   scripts/check-compose-tag.sh 1.1.0 [compose.yaml]
set -eu
version="${1:?usage: check-compose-tag.sh <version> [compose file]}"
file="${2:-compose.yaml}"

images=$(grep -nE '(image|MAGENT_DOCKER_IMAGE): *ghcr\.io/asosunag/magent-' "$file" || true)
if [ -z "$images" ]; then
  echo "::error file=$file::no ghcr.io/asosunag/magent-* image lines found"
  exit 1
fi

expected=":\${MAGENT_TAG:-${version}}"
status=0
# One line per image: "<line number>:<text>".
echo "$images" | {
  while IFS= read -r entry; do
    line="${entry%%:*}"
    text="${entry#*:}"
    case "$text" in
      *"$expected") ;;
      *)
        echo "::error file=$file,line=$line::image tag default is not ${version}: ${text#"${text%%[! ]*}"}"
        status=1
        ;;
    esac
  done
  exit "$status"
}
