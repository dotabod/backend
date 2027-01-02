#!/bin/bash
# Turns the recorded traffic into packets.jsonl.zst and internal.jsonl, one post or message a line.
set -euo pipefail
export MSYS_NO_PATHCONV=1
folder=$(cd "$(dirname "$0")/.." && pwd)
data=${CLONE_DATA:-$HOME/.cache/dotabod-clone}
command -v cygpath >/dev/null && data=$(cygpath -m "$data") && folder=$(cygpath -m "$folder")
[ -s "$data/traffic.pcap.zst" ] && [ -s "$data/internal.pcap.zst" ] || { echo "No recorded traffic in $data" >&2; exit 1; }
docker build -q -t dotabod-clone-tools - <"$folder/clone/tools.Dockerfile" >/dev/null
tools() { docker run --rm -i --network none -v "$data:/clone" dotabod-clone-tools bash -c "$1"; }
decode() {
  docker run --rm -i --network none -v "$folder:/app/scripts/service-compare:ro" dotabod-compare/harness \
    node --import tsx scripts/service-compare/clone/decode.ts "$1"
}
# tshark ends with an error when the recording stops in the middle of a packet.
tools 'zstd -dcq /clone/traffic.pcap.zst >/tmp/pcap || true
  tshark -r /tmp/pcap -d tcp.port==5120,http -o tcp.desegment_tcp_streams:TRUE -o http.desegment_body:TRUE \
    -Y "http.request.method==POST && http.request.uri==\"/\"" -T fields -e frame.time_epoch -e http.file_data 2>/dev/null || true' |
  decode packets | tools 'zstd -q -f -6 -T4 -o /clone/packets.jsonl.zst' &
tools 'zstd -dcq /clone/internal.pcap.zst >/tmp/pcap || true
  tshark -r /tmp/pcap -Y "tcp.len > 0 && !tcp.analysis.retransmission && !tcp.analysis.spurious_retransmission" \
    -T fields -e tcp.stream -e frame.time_epoch -e tcp.srcport -e tcp.dstport -e tcp.payload 2>/dev/null || true' |
  decode messages >"$data/internal.jsonl" &
wait
