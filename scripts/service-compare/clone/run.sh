#!/bin/bash
# Replays recorded traffic into several versions at once, each on its own copy of the databases.
#   run.sh <seconds until start> <run>... -- <options of run.ts>
# A run is name:version[:late[:other@second]]. `late` is by how many milliseconds dota starts later.
# With `other@second`, all services change to that version during the replay.
set -euo pipefail
export MSYS_NO_PATHCONV=1
folder=$(cd "$(dirname "$0")/.." && pwd)
data=${CLONE_DATA:-$HOME/.cache/dotabod-clone}
command -v cygpath >/dev/null && folder=$(cygpath -m "$folder") && data=$(cygpath -m "$data")
wait=$1; shift
runs=()
while [ "$1" != -- ]; do runs+=("$1"); shift; done
shift
start=$(( $(date +%s) + wait ))
jobs=()
for run in "${runs[@]}"; do
  IFS=: read -r name version late switch <<<"$run"
  (
    docker volume rm -f "dotabod-clone-$name" >/dev/null
    trap 'docker volume rm -f "dotabod-clone-$name" >/dev/null' EXIT
    docker run --rm --network none -v "${CLONE_VOLUME:-dotabod-clone-db}:/from:ro" -v "dotabod-clone-$name:/to" debian:bookworm-slim cp -a /from/. /to/
    docker run --rm --name "dotabod-clone-$name-harness" --cpus 4 --memory 6g -v /var/run/docker.sock:/var/run/docker.sock \
      -v "$folder:/app/scripts/service-compare" -v "$data:/clone" dotabod-compare/harness \
      node --max-old-space-size=5000 --disable-warning=ExperimentalWarning --import tsx scripts/service-compare/clone/run.ts "$name" "$version" --start "$start" --late "${late:-0}" ${switch:+--switch "$switch"} "$@"
  ) &
  jobs+=($!)
done
status=0
for job in "${jobs[@]}"; do wait "$job" || status=1; done
exit $status
