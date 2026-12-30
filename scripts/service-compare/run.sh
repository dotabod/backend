#!/bin/bash
# Compares versions of the services in containers. See README.md.
#   run.sh images                              build the Node images and the image of this harness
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
  build() { docker build --quiet -f "$root/packages/Dockerfile" "$@" "$root"; }
  jobs=()
  build --target base -t dotabod-compare/harness & jobs+=($!)
  for service in dota steam twitch-chat twitch-events; do
    build --build-arg "BUILD_CONTEXT=packages/$service" --build-arg DOTABOD_ENV=production \
      --build-arg COMMIT_HASH=compare -t "dotabod-compare/node-$service" & jobs+=($!)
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
