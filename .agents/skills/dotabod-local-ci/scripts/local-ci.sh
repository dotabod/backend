#!/bin/bash
# Runs the jobs of ci.yml, and the Blood tests, for one commit, each in its own container.
# Only for a machine without production services, see AGENTS.md.
#   bash local-ci.sh                        every job for HEAD
#   ONLY="test overlay" bash local-ci.sh    only these jobs
#   REV=<branch or commit> bash local-ci.sh another commit
# Only committed files are tested. Run one copy at a time: runs share the cache volumes.
set -o pipefail
# Keeps Git Bash on Windows from rewriting the paths below.
export MSYS_NO_PATHCONV=1

path() { if command -v cygpath >/dev/null; then cygpath -m "$1"; else printf '%s\n' "$1"; fi; }
tools=$(path "$(cd "$(dirname "$0")" && pwd)")
root=$(git -C "$tools" rev-parse --show-toplevel) || exit 1
# The shared Git folder, not the checkout: a worktree alone has no history to clone in a container.
repo=$(git -C "$root" rev-parse --path-format=absolute --git-common-dir) || exit 1
sha=$(git -C "$root" rev-parse --verify "${REV:-HEAD}^{commit}") || exit 1
id="${sha:0:8}-$(date +%s)"
out=$(mktemp -d)
echo "testing $sha"

jobs="test overlay clippy fmt format-knip lint typecheck build unit1 unit2 scripts python blood"
has() { git -C "$root" cat-file -e "$sha:$1" 2>/dev/null; }
wanted() { [ -z "${ONLY:-}" ] || [[ " $ONLY " == *" $1 "* ]]; }
any_wanted() {
  local job
  for job in "$@"; do wanted "$job" && return 0; done
  return 1
}
# A tag that changes with these files of the commit, without their tests.
key() { git -C "$root" ls-tree -r "$sha" -- "$@" | grep -vE '/(tests|__tests__)/' | sha256sum | cut -c1-12; }

safe="set -eo pipefail; git config --global --add safe.directory '*'"
# For a new container, and for an image that already has a copy in /work.
fresh="$safe; git init -q /work; cd /work; git fetch -q /repo $sha; git checkout -q $sha"
again="$safe; cd /work; git fetch -q /repo $sha; git checkout -q $sha"

# build <image> <docker build options>: builds an image from a Dockerfile on standard input.
build() {
  docker image inspect "$1" >/dev/null 2>&1 && return
  local image=$1 log="$out/build-${1%%:*}"
  shift
  docker build -t "$image" "$@" - >"$log" 2>&1 || { echo "building $image failed:"; tail -n 30 "$log"; return 1; }
  echo "built $image"
}

# prepare <image> <base> <cache volume> <commands>: an image with the commit and its dependencies.
prepare() {
  docker image inspect "$1" >/dev/null 2>&1 && return
  local container="dotabod-ci-prep-${1%%:*}-$id" log="$out/prepare-${1%%:*}"
  if docker run --name "$container" --cpus 6 --memory 5g -v "$repo:/repo:ro" -v "$3" "$2" \
    bash -c "$fresh; $4" >"$log" 2>&1 && docker commit "$container" "$1" >/dev/null; then
    docker rm "$container" >/dev/null
    echo "prepared $1"
  else
    echo "preparing $1 failed, see container $container:"
    tail -n 30 "$log"
    return 1
  fi
}

node=dotabod-ci-node:$(key package.json pnpm-lock.yaml pnpm-workspace.yaml patches tsconfig.json \
  tsdown.config.ts packages/shared-utils packages/profanity-filter packages/dota/package.json \
  packages/steam/package.json packages/twitch-chat/package.json packages/twitch-events/package.json)
python=dotabod-ci-python:$(key packages/clip-processor-py/requirements.txt)
rust=dotabod-ci-rust:$(sha256sum <"$tools/rust.Dockerfile" | cut -c1-12)
toolchain=dotabod-ci-blood-toolchain:$(key packages/blood/Dockerfile)
blood=dotabod-ci-blood:$(key packages/blood/Dockerfile)-$(sha256sum <"$tools/blood.Dockerfile" | cut -c1-12)

pids=()
if any_wanted overlay format-knip lint typecheck build unit1 unit2 scripts; then
  prepare "$node" node:24-bookworm dotabod-ci-pnpm-quality:/cache \
    "npm install -g pnpm@11.2.2; pnpm config set store-dir /cache/store; pnpm config set package-import-method copy; pnpm install --frozen-lockfile --filter @dotabod/shared-utils --filter @dotabod/profanity-filter; pnpm --filter @dotabod/shared-utils --filter @dotabod/profanity-filter run build; pnpm install --frozen-lockfile" &
  pids+=($!)
fi
if wanted python; then
  prepare "$python" python:3.12-bookworm dotabod-ci-pip:/root/.cache/pip \
    "apt-get update -qq; apt-get install -y -qq libgl1; cd packages/clip-processor-py; python -m pip install -q -c requirements.txt pytest==9.0.3 requests beautifulsoup4 Pillow numpy opencv-python flask psutil psycopg2-binary sentry-sdk" &
  pids+=($!)
fi
if has Cargo.toml && any_wanted test clippy fmt; then
  build "$rust" <"$tools/rust.Dockerfile" &
  pids+=($!)
fi
if has packages/blood/workspace.blood && wanted blood; then
  # The toolchain version and checksums are the ones in packages/blood/Dockerfile.
  (build "$toolchain" --target toolchain < <(git -C "$root" show "$sha:packages/blood/Dockerfile") &&
    build "$blood" --build-arg "TOOLCHAIN=$toolchain" <"$tools/blood.Dockerfile") &
  pids+=($!)
fi
ready=0
for pid in "${pids[@]}"; do wait "$pid" || ready=1; done
[ "$ready" = 0 ] || exit 1

net=
cleanup() {
  [ -z "$net" ] && return
  docker stop "$net-pg" >/dev/null 2>&1
  docker network rm "$net" >/dev/null 2>&1
}
trap cleanup EXIT
# The database tests of Rust Vision need PostgreSQL.
postgres=()
if has packages/vision-rs/Cargo.toml && wanted test; then
  net="dotabod-ci-$id"
  docker network create "$net" >/dev/null || exit 1
  docker run -d --rm --name "$net-pg" --network "$net" -e POSTGRES_PASSWORD=postgres postgres:14 >/dev/null || exit 1
  postgres=(--network "$net" -e "POSTGRES_TEST_URL=postgresql://postgres:postgres@$net-pg:5432/postgres")
fi

# run <job> <image> <cpus> <memory> <commands> [docker run options]
run() {
  local job=$1 image=$2 cpus=$3 memory=$4 commands=$5 start=$SECONDS
  shift 5
  wanted "$job" || return 0
  docker run --rm --name "dotabod-ci-$id-$job" --cpus "$cpus" --memory "$memory" -e CI=true \
    -e VITEST_MAX_WORKERS=4 -v "$repo:/repo:ro" "$@" "$image" bash -c "$commands" >"$out/$job" 2>&1
  echo $? >"$out/$job.code"
  echo $((SECONDS - start)) >"$out/$job.time"
}

cargo=(-v dotabod-ci-cargo:/usr/local/cargo/registry)
if has Cargo.toml; then
  (
    # Old programs would let a test pass that the commit no longer builds.
    run test "$rust" 6 6g "$fresh; rm -rf target/debug/examples target/debug/dotabod-*; bash -s </tools/rust-tests.sh; git diff --exit-code Cargo.lock" \
      "${cargo[@]}" "${postgres[@]}" -v "$tools:/tools:ro" -v dotabod-ci-target-test:/work/target
    run overlay "$node" 2 3g "$again; for program in examples/overlay_server examples/socket_probe examples/events_server dotabod-twitch-chat examples/steam_server; do test -x /t/debug/\$program || { echo \"no \$program: run the test job first\"; exit 1; }; done; pnpm exec vitest run rust-overlay rust-socket-client rust-events-server rust-chat-service rust-steam-server" \
      -v dotabod-ci-target-test:/t:ro -e RUST_OVERLAY_SERVER=/t/debug/examples/overlay_server \
      -e RUST_SOCKET_PROBE=/t/debug/examples/socket_probe -e RUST_EVENTS_SERVER=/t/debug/examples/events_server \
      -e RUST_CHAT_SERVICE=/t/debug/dotabod-twitch-chat -e RUST_STEAM_SERVER=/t/debug/examples/steam_server
  ) &
  run clippy "$rust" 3 4g "$fresh; cargo clippy --workspace --all-targets -- -D warnings" \
    "${cargo[@]}" -v dotabod-ci-target-clippy:/work/target &
  run fmt "$rust" 1 1g "$fresh; cargo fmt --all --check" "${cargo[@]}" &
fi
run format-knip "$node" 2 3g "$again; pnpm run format:check; pnpm run knip" &
run lint "$node" 3 5g "$again; pnpm run lint" &
run typecheck "$node" 2 4g "$again; pnpm run typecheck:all" &
run build "$node" 3 4g "$again; pnpm run build:all" &
run unit1 "$node" 3 4g "$again; pnpm exec vitest run --shard=1/2" &
run unit2 "$node" 3 4g "$again; pnpm exec vitest run --shard=2/2" &
run scripts "$node" 1 2g "$again; python3 -m unittest discover -s .github/scripts -p 'test_*.py' -v" &
run python "$python" 1 3g "$again; (cd packages/clip-processor-py && python -m unittest discover -s tests -p 'test_queue_result.py' -v); python -m unittest discover -s scripts/deploy -p 'test_*.py' -v; cd packages/clip-processor-py; python -m pytest tests/test_clip_utils.py tests/test_dota_heroes.py tests/test_dota_hero_detection.py tests/test_in_game_detection.py tests/test_stream_utils.py tests/test_api_server.py tests/test_error_reporting.py tests/test_hero_confidence.py tests/test_postgresql_client.py" &
if has packages/blood/workspace.blood; then
  run blood "$blood" 4 5g "$fresh; cd packages/blood; blood pkg fetch >/dev/null; blood check; blood lint || echo \"blood lint exited \$?, read the log\"; blood test" \
    -v dotabod-ci-blood-cache:/root/.cache/blood &
fi
wait

failed=0 ran=0
for job in $jobs; do
  [ -f "$out/$job.code" ] || continue
  ran=$((ran + 1))
  code=$(cat "$out/$job.code")
  echo "=== $job exit $code ($(cat "$out/$job.time") s)"
  log=$(sed 's/\x1b\[[0-9;]*m//g' "$out/$job")
  if [ "$code" = 0 ]; then
    echo "$log" | grep -E '^test result: ok. [1-9]|Tests |Test Files|^Ran |passed in|^ok|^blood lint exited'
  else
    failed=1
    echo "$log" | grep -vE 'Compiling|Checking |Download|info:' | tail -45
  fi
done
echo "logs: $out"
[ "$ran" -gt 0 ] || { echo "no job ran"; exit 1; }
exit $failed
