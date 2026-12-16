#!/bin/sh
# Sourced by the existing Docker healthcheck shell. The only writer is
# Steam.writeGcHealth, which emits compact JSON in this exact field order.
# Reject a missing, partial or unready snapshot without launching another V8.
set -eu
# JSON.stringify writes one line without a newline. read sets the value but
# returns false at EOF. A newline would mean this isn't our complete snapshot.
snapshot=''
if IFS= read -r snapshot < ./src/steam/volumes/gc-health.json; then exit 1; fi
prefix='{"gcReady":true,"updatedAt":'
updated=${snapshot#"$prefix"}
updated=${updated%\}}
case "$updated" in
  ''|*[!0-9]*|0*) echo "gc not ready or invalid snapshot" >&2; exit 1 ;;
esac
[ "$snapshot" = "$prefix$updated}" ] && [ "${#updated}" -eq 13 ] || exit 1
now=$(date +%s%3N)
if [ "$((now - updated))" -gt 90000 ]; then
  echo "gc-health stale" >&2
  exit 1
fi
