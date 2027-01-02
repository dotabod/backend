# Dotabod backend agent guidance

This repository contains the Dotabod backend monorepo, including shared packages and the Dota, Steam, Twitch chat, and Twitch events services.

## Commands

- For targeted formatting use an existing `node_modules/.bin/oxfmt --config oxfmt.config.ts <edited files>`. In an unprepared worktree, `pnpm exec` can install the entire workspace and rewrite shared Git hooks. Leave formatting to CI if the binary is absent; the pre-commit hook then skips it.
- For HubSpot activity since a cutoff, use the [read-only activity check](.agents/skills/hubspot-discord-support/SKILL.md#check-for-new-tickets-or-customer-replies). The support sweep skips messages staff already answered.
- GitHub CI workflow: `.github/workflows/ci.yml`
- Manually dispatch CI for a pushed branch: `gh workflow run ci.yml --ref <branch>`
- Watch the dispatched run: `gh run watch --exit-status`
- Production deployment: master CI runs checks, publishes changed service images, then calls `.github/workflows/deploy.yml`. That release also covers Vision (`packages/clip-processor-py`), which Coolify builds from the tested commit. Read [the Coolify deployment skill](.agents/skills/dotabod-coolify-deploy/SKILL.md) for inspection, release verification, retries, and rollback. A successful image build alone is not a deployment.
- Before changing, comparing or benchmarking a Rust or Blood port, read [the service ports skill](.agents/skills/dotabod-service-ports/SKILL.md). Passing tests and replays alone do not show that a port is finished.

## On the Windows PC

- `python` and `python3` are Microsoft Store placeholders that only print an error. Run Python with uv, in UTF-8 mode so names with accents print: `PYTHONUTF8=1 uv run --no-project python script.py`. Add `--with <package>` for a library.
- CI jobs and benchmarks run on this PC, in Docker containers, with [the local CI skill](.agents/skills/dotabod-local-ci/SKILL.md). The production-host policy below does not apply here.
- Do not start GitHub runs by hand (`gh workflow run`) from this PC without asking. Remote CI must still pass before a merge to `master`; a pull request starts it by itself.

## Production-host resource policy

This policy applies everywhere except the Windows PC above (`uname -s` in Git Bash begins with `MINGW` there). On any other machine without production services, such as a Mac for ARM measurements, ask the user first. The production host, the Linux machine that runs the `coolify` container, shares this checkout with the live services, so builds and repository-wide checks must run only on GitHub-hosted runners.

- Never run `pnpm install`, `pnpm run build:all`, package builds, `pnpm test`, `pnpm run quality`, `pnpm run check`, full-project lint/typecheck, coverage, generators, development servers, Docker builds, or service runners on this host.
- Do not substitute a similar local build, test, runtime, coverage, or static-analysis command. If GitHub Actions is unavailable, report verification as blocked.
- Local work is limited to inspection, editing, targeted formatting, `git diff --check`, and other negligible-cost operations.
- Commit with `--no-verify` if an older checkout still has resource-intensive hooks.
- For pre-merge verification, push a feature branch, dispatch `ci.yml` for that branch, and wait for a successful conclusion. Do not merge or push the change to `master` until remote CI passes.

## Code Style

- TypeScript: Use strict types with explicit return types for exported functions
- Formatting: 2-space indentation, 100 char line width, single quotes
- Imports: Use ESM module syntax with explicit file extensions
- Error handling: Use try/catch for async operations, with Winston for logging
- Testing: Files end with `.test.ts` or in `__tests__` directories

## Project Structure

- Monorepo with packages in `packages/` and microservices in `services/`
- `packages/*-rs` and `packages/blood` are Rust and Blood ports of the services. `scripts/deploy/runtimes.json` sets which version of each service is released. A guard on the production host puts Node back when a Rust version misbehaves, see [the Coolify skill](.agents/skills/dotabod-coolify-deploy/SKILL.md#rust-versions-and-their-guard). Vision is released in Python only. A behavior change in one of those can fail the `rust-*.test.ts` files, which compare it with the case files that the ports are tested against.
- Avoid circular dependencies (see CIRCULAR-DEPS.md)
- Docker Compose is used for development and production environments

## Single-replica constraint (no horizontal scaling / rolling overlap)

Each service must run as **exactly one replica**. They are stateful singletons and running two at once breaks things: `dota` holds per-token game state in memory and fires non-idempotent side effects with no cross-instance coordination (no socket.io Redis adapter, so overlay emits only reach the process the overlay's socket is on; no Redis lock around bet open/close, so two instances can create duplicate Twitch predictions; `map.game_state` can double-create clips). `steam` logs into one Steam account (a 2nd login mutually kicks the Dota GC session). `twitch-chat` registers an EventSub conduit shard per instance (two → duplicate chat messages). `twitch-events` is the singleton conduit manager. This also rules out Coolify _rolling_ deploys (which briefly run old+new together); deploys are a hard cutover, which is fine — each service recovers in single-digit seconds and the GSI/socket/webhook paths all self-heal via retry/reconnect. To ever scale `dota` past one replica you'd first need a socket.io Redis adapter + a cross-instance bet lock (covering both `GSIHandler` and `events/gsi-events/hero.name.ts`).

## Dota CPU and memory investigations

1. Confirm the target with `git remote -v`, `git status -sb` and the running image revision. On the Docker host use the commands below. If Coolify is remote, run them through `ssh -o BatchMode=yes oracle` with authorized access. A Tailscale login challenge can prevent SSH even when the host is reachable.

   ```sh
   sudo -n docker inspect -f '{{.State.StartedAt}} {{.RestartCount}} {{.Config.Image}} {{index .Config.Labels "org.opencontainers.image.revision"}}' i8gccg8
   sudo -n docker logs --since 30m i8gccg8 2>&1 | grep -F '[DOTA] Retention telemetry' | tail -6
   curl -fsS --max-time 10 https://gsi.dotabod.com/
   ```

2. Save the baseline before a hard cutover removes the container. Use the five-minute samples closest to uptime 300 and 900 seconds on each revision. Compute `ΔprocessCpuMicros / ΔgsiPosts` within each process. Require an increasing uptime, positive post count delta and no restart or profiling during the window. This includes background CPU. Compare post rate, fresh handlers and bytes/s too. In New Relic query `ContainerSample` for the same UTC intervals, filtered by `label.coolify.resourceName` equal to `dota`. Average `cpuPercent`, `networkRxBytesPerSecond` and `memoryUsageBytes`. Keep container memory, Node RSS and used heap separate.
3. Compare heap minima across several GC cycles at similar loads. Track old space alongside new space, code space, external bytes, timers, handlers, pending packets and event keys. New objects and compiled code can raise a single sample. A restart resets the counters and cannot establish that growth stopped. For suspected socket retention, replay accepted and rejected connections on a hosted runner. With Socket.IO 4.8, count closed transports still in `io.sockets._preConnectSockets` after clients close. This private field is version-specific. Pre-connect `disconnect()` left rejected handshakes pending. Every middleware path must finish once via `next()` or `next(error)`, including malformed input, lookup errors and exhausted retries.
4. Benchmark on GitHub-hosted `ubuntu-24.04-arm` with the deployed Node version, heap flags and locked dependency versions. Use synthetic JSON and a separate process to send keep-alive requests over loopback. For GSI, mount Socket.IO on both servers. Warm each path with 1,100 requests, then alternate order across four rounds of 6,000 posts at concurrency 32. Take the median of server-side `process.cpuUsage(start)` user plus system microseconds per request. Check status, headers, body, event order, delayed replies and stream transitions. Force GC only in isolated experiments. Measure real traffic with aggregate counts and lengths. Keep tokens, packet bodies, profiles and credentials out of Git and CI logs.
5. For release and verification use the [Coolify skill](.agents/skills/dotabod-coolify-deploy/SKILL.md). Recheck errors, GSI post counts, socket counts and health after deployment. Report the duration observed and separate microbenchmarks from production results.

### Reproduce the Dota resource checks

For each revision, save only the Winston `[DOTA] Retention telemetry` lines in log order from one unprofiled process. Keep them outside Git and CI. Include the first 15 minutes before a cutover removes the old logs. On an analysis machine, run the offline comparison from the repository root.

```sh
python3 .github/scripts/compare_resources.py dota-window "$BASE_LOG" "$CANDIDATE_LOG"
```

The report uses the nearest samples within 30 seconds of minutes 5 and 15. It rejects counter resets, missing endpoints, nonpositive deltas and inferred start times that differ by more than five seconds. A negative reduction means CPU per post increased. Use the reported UTC bounds for the container queries above. Verify revision, restart count and profiler state separately. The log fields alone cannot establish them.

Dispatch `gh workflow run ci.yml --ref <review-branch>` for the hosted regressions in `.github/scripts/test_dota_resources.py`. The handshake test connects real loopback clients to the Dota middleware, including a client that closes during lookup. It checks transport, active socket and pending handshake counts after each close. The telemetry tests use synthetic logs. Add `-f compare_resources=true` for the separate [ARM workloads](ResourceComparison.md).

### GSI parsing and replies

- Sample the actual POST mix before changing the parser. On an authorized Docker host with `nsenter` and `tshark`, this bounded example prints aggregate framing counts only. Use the request-line filter for Origin. The deployed tshark rejected `-e http.origin` and the downstream counter still printed zero. Check the pipeline exit status and nonzero volume before interpreting counts.

  ```sh
  set -o pipefail
  pid=$(sudo -n docker inspect -f '{{.State.Pid}}' i8gccg8)
  sudo -n nsenter -t "$pid" -n timeout 40 tshark -n -i eth0 -a duration:26 \
    -f 'tcp port 5120' -d tcp.port==5120,http -o tcp.desegment_tcp_streams:TRUE \
    -o http.desegment_body:TRUE -Y 'http.request.method=="POST" && http.request.uri=="/" && !(http.request.line matches "(?i)^origin:")' \
    -T fields -E occurrence=f -e http.content_type -e http.content_length \
    -e http.content_encoding -e http.transfer_encoding |
    awk -F '\t' '{n++} $1=="application/json" && $2>0 && $2<=1048576 && !$3 && !$4 {eligible++} END {print "origin-free posts",n+0,"plain JSON",eligible+0}'
  ```

- Time JSON parsing, decoding and the full HTTP round trip separately. In Node 24 ARM trials, switching to response buffers did not reduce CPU. Static headers and strings with a bounded reader for plain JSON did. Compare variants within one runner because absolute times varied across hosted machines. Recheck after runtime changes. Keep Express as the fallback before consuming the stream. Test fragmented UTF-8, BOM, scalar and malformed JSON, the 1 MiB limit, CORS and aborted requests.
- The GSI client waits for the reply before starting its next timer. Check the three-second hold for offline and invalid packets separately from throughput tests. Missing and empty tokens are seeded in the negative cache. Returning early for those can increase traffic. To check retention in isolation, send 500 requests with 145 live, 255 offline and 100 invalid. Keep all 255 offline packets for recovery, check that 355 replies are pending at 1.85 seconds and verify completion after three seconds. Compare heap above idle while pending and again after draining. Avoid attaching raw bytes or discarded packets to delayed responses. Keep authentication after a complete JSON parse.

## CPU profile capture (Coolify)

Each service runs on Coolify with `node --cpu-prof` gated by the `CPU_PROF` env var. Coolify app UUIDs: dota `i8gccg8`, twitch-events `zwg4g4c`, twitch-chat `zwgkg48`, steam `wsgwk8s`.

To capture: in Coolify → `<service>` app → set env `CPU_PROF=1` → Restart → let it serve traffic ~5 min → Stop (SIGTERM triggers `process.exit(0)`, node flushes). This workspace normally runs directly on `oracle`, so retrieve locally first:

```sh
profiles=/var/lib/docker/volumes/i8gccg8-profiles/_data
sudo -n find "$profiles" -maxdepth 1 -name 'CPU.*.cpuprofile' -ls
# Set file to the single basename matching the capture interval.
umask 077
sudo -n cat "$profiles/${file:?select a profile first}" > "${TMPDIR:-/tmp}/$file"
```

Only when the current host does not run the `coolify` container, run the same listing remotely and retrieve the selected profile with `ssh oracle "sudo -n cat '$profiles/$file'" > "${TMPDIR:-/tmp}/$file"` using the same variables and private umask. Concatenating multiple profiles produces invalid JSON. If Coolify is local but the volume is missing, treat that as a local deployment/profile problem.

Open in Chrome DevTools → Performance → Load profile. Source maps resolve frames to `src/...`. Set `CPU_PROF=` back to empty + Restart when done. Obtain release authorization before interrupting a singleton.

For an authorized, non-restarting Node Inspector sample, first test the probe in an isolated runner container. Check the expected revision, Node PID and that no inspector is active. Use container loopback only, a bounded capture (65 seconds at 1,500 µs worked for CPU), an automatic shutdown deadline and cleanup on error. Never publish port 9229 or force production GC. After detaching, verify `sudo -n docker exec i8gccg8 sh -c '! grep -qE ":240D .* 0A " /proc/net/tcp /proc/net/tcp6'` and `sudo -n docker top i8gccg8`. Wait out any pending close timer before attaching again. A second sample timed out when an earlier probe still had a scheduled close. Rechecking health and retrying alone after the deadline worked.

Check duration, active sample count and self time. Attribute inclusive samples once per stack per category. Socket.IO wraps ordinary HTTP requests, so separate those stacks from socket events. A `replyGsi` stack ending in `writeUtf8String` measures socket writes even when the JSON response is already serialized.

**Monitoring — why no in-container New Relic APM agent:** The Node APM agent (loaded via `-r newrelic`) burned excessive CPU for little benefit — dota alone sat at ~40% container CPU emitting ~540k APM datapoints/30min — so it was removed in 2026-05. Observability now comes entirely from the Oracle host `newrelic-infra` agent: `nri-docker` emits `ContainerSample` (CPU/mem/restart, faceted by `label.coolify.resourceName`) and host fluent-bit forwards container logs to NR with a `container_name` attribute. Tradeoff: we lost APM-only HTTP signals (response time, apdex, throughput, transaction error rate) with no host equivalent — backend alerts/dashboards were migrated to `ContainerSample`/`Log` queries accordingly. Do NOT re-add the `newrelic` package or `-r newrelic` to the services.

**Error reporting:** `logger.error` in the Node services and `logging` errors in the Vision service go to Sentry when `SENTRY_DSN` is set on the Coolify app. Log a caught error as `logger.error('What failed', { error })` with a fixed message, because issues group by it. Never name another field `message`: Winston appends it to the log message, so its text, such as a player's chat line, ends up in the Sentry title. `console.error` and `logger.warn` stay in the container logs. User IDs double as overlay and GSI tokens, so only the fields in `SAFE_FIELDS` (`packages/shared-utils/src/error-reporter.ts`) leave the host, and message text is scrubbed. Each message is sent at most once a minute per process. Use `exitAfterReporting(code)` in place of `process.exit` after logging a fatal error. The reporter uses `@sentry/core`, since `@sentry/node` adds about 45 MB of memory and patches HTTP.

For rollback use the [verified master release procedure](.agents/skills/dotabod-coolify-deploy/SKILL.md#retry-or-roll-back). The mutable `master` tag cannot identify an earlier release.

## Vision roster pipeline (`!np` / `!gm`)

Chat rosters are assembled from up to **three Twitch clips**, each read by a different detector and each carrying different data. Most "wrong roster" bugs are really "which clip landed?".

| clip     | fires at                | endpoint          | contains                   |
| -------- | ----------------------- | ----------------- | -------------------------- |
| draft    | `PLAYER_DRAFT` +46s     | `/detect_draft`   | names only, **no heroes**  |
| strategy | `STRATEGY_TIME` +43.75s | `/detect`         | **names + ranks + heroes** |
| in-game  | `GAME_IN_PROGRESS` +60s | `/detect_in_game` | heroes only, **no names**  |

Only the **strategy/loadout panel** carries names + ranks + heroes together — miss it and nothing downstream recovers names. Scheduling: `packages/dota/src/dota/events/gsi-events/map.game_state.ts`.

Non-obvious constraints, all verified against production data — re-deriving them costs hours:

- **The draft name strip is not in slot order.** Three verified alignments give three different permutations; only draft index 0 (Radiant captain) is stable. Draft↔roster merging must go through the fuzzy _name_ matcher (`_align_players_with_draft`), never a positional join. An in-game result with `draft_alignment.mapping == {}` is correct behaviour, not a bug — the in-game top bar shows no names to match on.
- **In-game hero confidence runs low** (mean ~0.66; only ~20% of slots reach the 0.75 `HERO_CONFIDENCE_THRESHOLD`), and no clean cutoff exists — a measured _wrong_ read scored 0.416 while a _correct_ one scored 0.386. Don't add score gates; anchor on GSI, which knows the streamer's own hero exactly (`correctSelfHeroWithGsi` in `VisionResolver.ts`).
- Draft requests succeed with names in `draft_player_order`. Older workers marked successful drafts as failed, so check `clip_results` for historical rows.
- `- GLOBAL_DELAY` at the `scheduleClip` sites intentionally cancels the `+ GLOBAL_DELAY` inside `getStreamDelay()` — that 7s is for chat, not clips.

For queue failures, dispatch `gh workflow run ci.yml --ref <review-branch>`. The Vision queue result tests check which fields each phase requires. The queue worker step runs `tests/test_api_server.py` to verify that drafts with names complete, cached drafts are reused, and temporary Twitch 404s are retried until the retry budget runs out.

Debugging tools live in `scripts/clip-debug/` (`query_match.sh` for a match's full clip history, `scan_clip.py` to see what a clip's frames actually contain plus the `STRATEGY TIME` countdown that tells you where it landed). The **`dota-vision-roster-debug` skill** has the full workflow, the DB/API recipes, and a list of plausible-sounding fixes that measurement has already disproved — read it before changing clip timing or alignment code.

## Quality tooling

Use standalone tools: Oxfmt, Oxlint with Ultracite anti-slop presets, TypeScript 7, Knip, Vitest 5, and tsdown. Put focused regression coverage in the change, and execute it with local CI on the Windows PC or through GitHub Actions, never on the production host. Before PR readiness, require the GitHub `CI` workflow to pass its quality, test, and full-build steps. The quality gate intentionally treats warnings as errors. Keep rules enabled and fix the source instead of adding broad ignores or suppressions.

When hosted CI reports Oxlint `NEW` and `STALE` fingerprints, fix the new diagnostics in source first. The report shows at most 20 of each. Rerun on the hosted runner, match each remaining stale diagnostic by file, rule, labels and context, then remove only the obsolete entries from `scripts/quality/oxlint-baseline.json`. Verify the diff has no new allowances or policy changes and rerun CI. Editing or removing a test mock can retire several fingerprints. Never bootstrap a new baseline to pass a feature branch.
