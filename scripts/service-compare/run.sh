#!/bin/bash
# Compares versions of the services in containers. See README.md.
#   run.sh images [service|all] [version...]   build images, by default those of Node and Python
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
  [ "$services" != all ] || services="dota steam twitch-chat twitch-events vision"
  shift || true
  [ $# -gt 0 ] || set -- node python
  build() { docker build --quiet --build-arg DOTABOD_ENV=production --build-arg COMMIT_HASH=compare "$@"; }
  build_version() {
    local tag=dotabod-compare/$1-$2
    # Node has no Vision service, and only Vision has a Python one.
    case $1-$2 in
    node-vision) return 0 ;;
    python-*) return 0 ;; # The Vision image is built below, for the clips.
    rust-vision)
      build -f "$root/packages/vision-rs/Dockerfile" -t "$tag" "$root"
      return
      ;;
    blood-vision)
      build -f "$root/packages/blood/vision/Dockerfile" -t "$tag" "$root"
      return
      ;;
    esac
    case $1 in
    node) build -f "$root/packages/Dockerfile" --build-arg "BUILD_CONTEXT=packages/$2" -t "$tag" "$root" ;;
    rust) build -f "$root/packages/Dockerfile.rust" --build-arg "SERVICE=$2" -t "$tag" "$root" ;;
    blood)
      # Only dota reads its translations from files.
      locales=()
      [ "$2" != dota ] || locales=(--build-context "locales=$root/packages/dota/locales")
      # Bash 3.2 of macOS takes an empty list for an unset variable.
      build --build-arg "SERVICE=$2" ${locales[@]+"${locales[@]}"} -t "$tag" "$root/packages/blood"
      ;;
    *) echo "No image for version $1" >&2; return 2 ;;
    esac
  }
  jobs=()
  build -f "$root/packages/Dockerfile" --target base -t dotabod-compare/harness "$root" & jobs+=($!)
  images="mongo:8 redis/redis-stack-server:latest"
  if [[ " $services " == *" vision "* ]]; then
    images="$images postgres:14"
    # The clips are made with the Python image, whichever version is compared.
    (
      build -f "$root/packages/clip-processor-py/Dockerfile" -t dotabod-compare/python-vision \
        "$root/packages/clip-processor-py"
      build -t dotabod-compare/vision-media "$folder/vision"
    ) & jobs+=($!)
  fi
  for version in $(printf '%s\n' "$@" | sort -u); do
    for service in $services; do build_version "$version" "$service" & jobs+=($!); done
  done
  for image in $images; do
    docker pull --quiet "$image" & jobs+=($!)
  done
  for job in "${jobs[@]}"; do wait "$job"; done
  ;;
replay | bench)
  # The harness starts the other containers, and reads their memory use from /proc. SYS_PTRACE
  # also allows that for a service that does not run as root.
  exec docker run --rm --name "dotabod-compare-$command-$$" --cpus 4 --memory 4g --pid host --cap-add SYS_PTRACE \
    -v /var/run/docker.sock:/var/run/docker.sock -v "$folder:/app/scripts/service-compare" \
    dotabod-compare/harness node --disable-warning=ExperimentalWarning --import tsx \
    "scripts/service-compare/$command.ts" "$@"
  ;;
*)
  echo "Unknown command $command" >&2
  exit 2
  ;;
esac
