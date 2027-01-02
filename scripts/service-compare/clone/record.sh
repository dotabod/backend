#!/bin/bash
# Records production traffic and copies the databases, for run.sh. Production is only read, and
# nothing is stored there. The files hold tokens and chat, so keep them out of the repository.
#   record.sh <minutes>
# Needs `ssh oracle` with sudo. Run it on the machine that replays, never on the server.
set -euo pipefail
export MSYS_NO_PATHCONV=1
minutes=${1:?how many minutes}
here=$(cd "$(dirname "$0")" && pwd)
data=${CLONE_DATA:-$HOME/.cache/dotabod-clone}
# A recording is worth keeping, because the same packets show whether a change made a difference.
[ ! -e "$data/packets.jsonl.zst" ] || {
  echo "$data already holds a recording. Set CLONE_DATA and CLONE_VOLUME to make another one." >&2
  exit 1
}
mkdir -p "$data/snap" "$data/out"
cd "$data"
db=supabase-db-kk4wckkck0ogo0c8ookwsks0
dota=i8gccg8
server() { ssh -o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=30 oracle "$@"; }
psql="sudo -n docker exec -i $db psql -U postgres -d postgres -X -q -tA"
docker build -q -t dotabod-clone-tools - <"$here/tools.Dockerfile" >/dev/null

# capture <file> <filter>: dumpcap only listens. zstd keeps the traffic to this machine small.
capture() {
  server "pid=\$(sudo -n docker inspect -f '{{.State.Pid}}' $dota); sudo -n nsenter -t \"\$pid\" -n \
    timeout $((minutes * 60 + 40)) dumpcap -q -P -i eth0 -f '$2' -B 32 -a duration:$((minutes * 60)) -w - 2>/dev/null \
    | nice zstd -q -3 -T1" >"$1"
}
# Only what games send, and separately what the services tell each other.
capture traffic.pcap.zst 'tcp dst port 5120' & jobs=($!)
capture internal.pcap.zst 'tcp and (port 5005 or port 5015 or port 5035)' & jobs+=($!)
sleep 20

# Within a few seconds of each other, so that they fit together.
snapshot() { server "sudo -n docker exec -i -w /app $dota node --disable-warning=ExperimentalWarning --input-type=module-typescript - $1 | nice zstd -q -3 -T1" <"$here/snapshot.ts"; }
server "$psql | nice zstd -q -3 -T1" <"$here/export.sql" >data.sql.zst & copies=($!)
snapshot redis >snap/redis.jsonl.zst & copies+=($!)
snapshot mongo >snap/mongo.jsonl.zst & copies+=($!)
for job in "${copies[@]}"; do wait "$job"; done
date -u +%s >from.txt
snapshot dump >dump.jsonl.zst
# The triggers call a webhook and hold its password, so they stay out.
server "sudo -n docker exec $db pg_dump -U postgres -d postgres --schema-only -n public --no-owner" |
  docker run --rm -i --network none node:24-bookworm-slim node -e '
    const parts = require("fs").readFileSync(0, "utf8").split(/(?=^--\n-- Name: )/m)
    const isWebhook = (part) => /plain_http_request|received_displayname|requires_refresh_changed/.test(part)
    process.stdout.write(parts.filter((part) => !isWebhook(part)).join("").replace(/^\\(un)?restrict .*$/gm, ""))' >schema.sql
server "sudo -n docker inspect -f '{{range .Config.Env}}{{println .}}{{end}}' $dota" | sed -n 's/^TWITCH_BOT_PROVIDERID=//p' >bot-id.txt

# Which streams went on or off, once a minute.
: >online-changes.txt
while kill -0 "${jobs[0]}" 2>/dev/null; do
  server "$psql" >>online-changes.txt <<'SQL' || true
set default_transaction_read_only = on;
select 'user|' || now() || '|' || id || '|' || stream_online || '|' || coalesce(stream_start_date::text, '')
from users where updated_at > (now() at time zone 'utc') - interval '75 seconds';
SQL
  sleep 55
done
for job in "${jobs[@]}"; do wait "$job"; done

server "c=\$(sudo -n docker ps --format '{{.Names}}' | grep '^db-jw4o88'); sudo -n docker exec -i \$c psql -p 5439 -U postgres -d clip_processor -X -q -tA" >vision.jsonl <<'SQL'
set default_transaction_read_only = on;
select json_build_object('match_id', match_id, 'results', results - 'saved_image_path') from (
  select distinct on (match_id) match_id, results from clip_results
  where match_id is not null and processed_at > (now() at time zone 'utc') - interval '5 hours'
  order by match_id, coalesce((results->>'is_draft')::boolean, false), processed_at desc) t;
SQL
bash "$here/load.sh"
bash "$here/decode.sh"
echo "ready in $data, replay with --from $(cat from.txt)"
