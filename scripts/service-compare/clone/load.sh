#!/bin/bash
# Builds the Docker volume dotabod-clone-db from the files that record.sh saved.
set -euo pipefail
export MSYS_NO_PATHCONV=1
here=$(cd "$(dirname "$0")" && pwd)
data=${CLONE_DATA:-$HOME/.cache/dotabod-clone}
command -v cygpath >/dev/null && data=$(cygpath -m "$data") && here=$(cygpath -m "$here")
image=supabase/postgres@sha256:5831b31b5bf0b9f26106b370fd05c3675880eb5278e16776db453ecb8bc99b75
name=dotabod-clone-load
docker build -q -t dotabod-clone-tools - <"$here/tools.Dockerfile" >/dev/null
docker volume rm -f ${CLONE_VOLUME:-dotabod-clone-db} >/dev/null
docker run -d --name $name --network none -e POSTGRES_HOST=/var/run/postgresql -e POSTGRES_PASSWORD=clone \
  -v ${CLONE_VOLUME:-dotabod-clone-db}:/var/lib/postgresql/data "$image" \
  postgres -c config_file=/etc/postgresql/postgresql.conf -c log_min_messages=fatal -c max_wal_size=4GB >/dev/null
trap 'docker rm -f $name >/dev/null' EXIT
# No trigger runs while the data goes in.
sql() {
  docker exec -i -e PGPASSWORD=clone -e PGOPTIONS='-c session_replication_role=replica' $name \
    psql -h localhost -U supabase_admin -d postgres -X -q -tA -v ON_ERROR_STOP=1 "$@"
}
# The first server only sets the database up, and then stops.
until docker logs $name 2>&1 | grep -q 'init process complete' && sql -c 'select 1' >/dev/null 2>&1; do sleep 1; done
sql <"$here/before.sql"
sql <"$data/schema.sql" 2>&1 >/dev/null | grep -v 'already exists' || true
docker run --rm --network none -v "$data:/clone:ro" dotabod-clone-tools zstd -dc /clone/data.sql.zst | grep -v '^-- ' | sql >/dev/null
sql <"$here/after.sql"
# Live accounts that the bot works for, to play the made scenarios on.
sql <"$here/targets.sql" >"$data/targets.json"
docker stop -t 60 $name >/dev/null
