#!/bin/bash
# Compares versions of the services in containers. See README.md.
#   run.sh images [service|all] [version...]   build images, by default those of Node
#   run.sh replay <service> <version> <version> [--only text] [--slow] [--show] [--logs folder]
#   run.sh bench <service> <version>... [--rounds 3] [--json file]
set -euo pipefail
# Keeps Git Bash on Windows from rewriting the paths below.
export MSYS_NO_PATHCONV=1
folder=$(cd "$(dirname "$0")" && pwd)
command -v cygpath >/dev/null && folder=$(cygpath -m "$folder")
root=$folder/../..
command=${1:?images, replay or bench}
shift

case $command in
images)
  services=${1:-all}
  [ "$services" != all ] || services="dota steam twitch-chat twitch-events"
  shift || true
  [ $# -gt 0 ] || set -- node
  build() { docker build --quiet --build-arg DOTABOD_ENV=production --build-arg COMMIT_HASH=compare "$@"; }
  build_version() {
    local tag=dotabod-compare/$1-$2
    case $1 in
    node) build -f "$root/packages/Dockerfile" --build-arg "BUILD_CONTEXT=packages/$2" -t "$tag" "$root" ;;
    rust) build -f "$root/packages/Dockerfile.rust" --build-arg "SERVICE=$2" -t "$tag" "$root" ;;
    blood)
      # Only dota reads its translations from files.
      locales=()
      [ "$2" != dota ] || locales=(--build-context "locales=$root/packages/dota/locales")
      build --build-arg "SERVICE=$2" "${locales[@]}" -t "$tag" "$root/packages/blood"
      ;;
    *) echo "No image for version $1" >&2; return 2 ;;
    esac
  }
  jobs=()
  build -f "$root/packages/Dockerfile" --target base -t dotabod-compare/harness "$root" & jobs+=($!)
  for version in $(printf '%s\n' "$@" | sort -u); do
    for service in $services; do build_version "$version" "$service" & jobs+=($!); done
  done
  for image in mongo:8 redis/redis-stack-server:latest; do
    docker pull --quiet "$image" & jobs+=($!)
  done
  for job in "${jobs[@]}"; do wait "$job"; done
  ;;
replay | bench)
  # The harness starts the other containers, and reads their memory use from /proc.
  exec docker run --rm --name "dotabod-compare-$command-$$" --cpus 4 --memory 4g --pid host \
    -v /var/run/docker.sock:/var/run/docker.sock -v "$folder:/app/scripts/service-compare" \
    dotabod-compare/harness node --disable-warning=ExperimentalWarning --import tsx \
    "scripts/service-compare/$command.ts" "$@"
  ;;
*)
  echo "Unknown command $command" >&2
  exit 2
  ;;
esac
