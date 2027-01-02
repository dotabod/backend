#!/bin/bash
# Compares what three runs saved: compare.sh <original> <original again> <port> [--notes file]
set -euo pipefail
export MSYS_NO_PATHCONV=1
folder=$(cd "$(dirname "$0")/.." && pwd)
data=${CLONE_DATA:-$HOME/.cache/dotabod-clone}
command -v cygpath >/dev/null && data=$(cygpath -m "$data") && folder=$(cygpath -m "$folder")
exec docker run --rm --network none -v "$folder:/app/scripts/service-compare:ro" -v "$data:/clone" dotabod-compare/harness \
  node --disable-warning=ExperimentalWarning --import tsx scripts/service-compare/clone/diff.ts "$@"
