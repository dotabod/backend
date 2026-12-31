---
name: dotabod-service-ports
description: Change, add, compare or benchmark the Rust and Blood ports of Dotabod's services (packages/*-rs, packages/blood, scripts/service-compare). Use for parity with the Node or Python original, replay differences, benchmark or memory results, ARM versus x86 output, or before calling a port finished or cutting over to one.
---

# Service ports

Commands for replay and benchmark are in [scripts/service-compare/README.md](../../../scripts/service-compare/README.md). Build and test with [the local CI skill](../dotabod-local-ci/SKILL.md). Run none of the `docker` or `run.sh` commands here on the production host.

**Keep ports off real services.** They default to the real addresses. The comparison harness cuts off the network; a service you start by hand can reach them. Give it `--network none`, or a network made with `docker network create --internal`. Never give a Steam port the production account: a second login kicks the live service.

## Porting rules

- The Node service, or `packages/clip-processor-py` for Vision, is the specification. Keep its behavior, including harmless bugs. Fix only clearly harmful ones, and list every difference.
- Where results must be equal, share recorded case files. `rust-*.test.ts` checks those in `packages/common-rs/data` and `packages/dota-rs/data` against Node; Rust and Blood tests read the same files. `packages/blood/common/data` holds copies of `scrub.json` and `extension-token.json`: update both.
- Vision cases are recorded from Python, in containers: `packages/clip-processor-py/tests/port_cases/record.py` and `service_cases.py` (both take `--check`), and `packages/blood/vision/data/record.py` and `record_media.py`. Their docstrings give the commands.
- Recorded files stay byte for byte as recorded. Add a new folder of them to `ignorePatterns` in `oxfmt.config.ts`, or `format:check` fails.
- Production is ARM. Run Python Vision on x86 with `OPENCV_IPP=disabled`, or it reads some rank badges differently. ARM OpenCV also rounds a cubic resize differently, so check Vision changes on `linux/arm64` too.

## Before calling a port finished

1. All local CI jobs pass, including `blood`.
2. Build the images: `bash scripts/service-compare/run.sh images <service> <node or python> rust blood`. `docker images` can show an old age for a rebuilt image. The date of the program's `COPY` layer in `docker history <image>` is reliable.
3. Replay each version with `--slow` and read every difference.
4. Read the code for what replays cannot see (below).
5. Run `bench`, and check its saturated rows (below).

## Reading replays

- A comparison with Node exits 1 when there are intended differences. Most so far: the port sends once what Node sends twice, words an error differently, or reports its first Redis state differently. Still read each place.
- After a change, keep the old log and look only for new places:

  ```sh
  places() { grep -vE '^    |outputs recorded|differences between' "$1" | sort; }
  comm -23 <(places new.log) <(places old.log)
  ```

  Logs can go in `scripts/service-compare/results/`, which Git ignores.
- `--only` matches the scenario name without the ` (slow)` that `--list` adds, and runs slow ones it matches.
- `No complete comparison` means a scenario did not run. One of six replays started together once failed with `fetch failed`; the cause is unknown. Up to four at once ran clean. Rerun before investigating.

## What replays cannot see

No test or replay showed any of these:

- **A missing time limit.** A download that stalled would have held its worker for good. Compare the limit of every network call with the original's.
- **A backlog without a limit.** Work that goes on after the reply piles up when a client sends as fast as it is answered. Client libraries may queue without limit. See `packages/dota-rs/src/backlog.rs` for the bound: it holds the reply back while 100 packets are unfinished, for at most a second.
- **A limit that drops work without a word.** The Rust Socket.IO server keeps 128 packets for each client and drops the rest; the only sign is an error from `ack.send` or `emit`, which the ports ignore. With 200 open calls, Rust Steam left 72 unanswered. Set `max_buffer_size(dotabod_common::MAX_WAITING)` on every server that answers many requests. Look up the queue limits of a library before ignoring its send errors.
- **Memory errors in C.** A stream that changed resolution made the decoder read outside the smaller frame. Reading the code did not find it. Test C with mixed sizes and damaged files under sanitizers: use the image `dotabod-ci-rust` of the local CI (`docker images dotabod-ci-rust` shows its tag), which has GCC and the libraries, in a `--privileged` container, and start the program with `setarch -R`. Without it, AddressSanitizer can loop forever at startup.
- **Unsafe use of a library from two threads**, such as writing a Tesseract setting that belongs to the whole process. ThreadSanitizer showed it.
- **Wasteful defaults.** One FFmpeg decoder thread per processor took 171 MiB for a 1080p clip, one thread 62 MiB. One thread is slower when more cores are free.
- **Unclean disconnects.** A test that accepts any disconnect misses a WebSocket closed without answering the server's close message.

## Benchmarks

- Nothing else may run. Stop agents and builds, check `docker ps`, and measure one service after another. With three versions and five rounds, dota and twitch-chat took about 15 minutes each on a 24-thread PC.
- Say which processor the numbers are from. Emulated ARM gave the same output, but slowed Node far more than compiled programs (about 12 times against 3 in a quick test), so never measure under it. Real ARM is Apple Silicon or the GitHub runner. Ask before using either.
- On macOS, images and replays work with Colima and the checkout under the home folder. Its Bash is 3.2, where `set -u` treats an empty array as unset: write `${list[@]+"${list[@]}"}`, and test edited scripts in the `bash:3.2` image.

**A benchmark that stops making progress is a finding.** Do not only restart it. A round takes about a minute for dota, Steam and the Twitch services. Look at the `dotabod-compare-*` containers before you stop anything:

- `docker inspect -f '{{.State.Running}} {{.State.ExitCode}} {{.State.OOMKilled}}' <service container>`. Rust dota had run out of memory.
- If it runs but is idle, calls were lost. Rust Steam still answered new calls. A small client with 100, 200 and 400 open calls showed the loss from 200 on.

`bench.ts` now ends a round with an error when the service stops, leaves a unit unanswered or takes over 20 minutes. Before that, both cases waited forever.

**Saturated rows are a check, not only a number.** CPU well below 100%, with memory after saturation far above memory at production load, means work is piling up inside the service. Do not take it to mean that the load was too small, even when the throughput says "at least". Rust dota did this: about 4,300 posts/s with half the CPU idle and memory at the 1 GiB limit, while Node did 13,500. With the bounded backlog, and before the allocator change below, it stayed near 71 MiB and used the whole CPU.

**A service with idle CPU and little memory may be waiting for the harness.** Its fakes and clients share one Node process. Rust twitch-events stopped at 212 units/s with 9% CPU because the fake database scanned every account: it used the first `eq` filter of a query, and Rust sends `provider` before the ID. The fake now uses the filter that matches the fewest rows. To check the harness, run the `docker run` line of `run.sh bench` with `node --cpu-prof --cpu-prof-dir=/app/scripts/service-compare/results/prof` and one round. If it is busy all the time during saturation, look at which function takes the time, and compare with a version that is not held back.

### Profile a flooded Rust service

Parsing dota packets spent over half its time allocating and copying. `mimalloc` cut CPU per post under load from about 70 to 40 µs for about 21 MiB more memory (A/B of one commit, x86, 3 rounds). Measure before adding it elsewhere.

These steps worked from a throwaway script and are rewritten here; this form has not been run.

1. Build with line tables into a volume:

   ```sh
   export MSYS_NO_PATHCONV=1
   repo=$(git rev-parse --show-toplevel)  # a main checkout; a worktree cannot be cloned alone
   docker run --rm -v "$repo:/repo:ro" -v dotabod-prof:/target rust:1.100-bookworm bash -c '
     set -e; git config --global --add safe.directory "*"; git clone -q /repo /src; cd /src
     CARGO_TARGET_DIR=/target CARGO_PROFILE_RELEASE_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_STRIP=none \
       cargo build --release --locked -p dotabod-dota --bin dotabod-dota'
   ```

2. Write `scripts/service-compare/results/prof.json`:

   ```json
   {
     "rustprof": {
       "image": "dotabod-compare/rust-dota",
       "command": ["/out/release/dotabod-dota"],
       "volumes": ["dotabod-prof:/out:ro"],
       "binary": "/out/release/dotabod-dota"
     }
   }
   ```

3. Start a container with `perf`, then the benchmark:

   ```sh
   printf 'FROM debian:bookworm\nRUN apt-get update && apt-get install -y linux-perf binutils\n' | docker build -t dotabod-perf -
   docker run -d --rm --name dotabod-perf-run --privileged --pid host -v dotabod-prof:/out:ro dotabod-perf sleep 900
   bash scripts/service-compare/run.sh bench dota rustprof --versions scripts/service-compare/results/prof.json --rounds 1
   ```

4. While it runs, use `docker exec dotabod-perf-run sh -c '...'`. The image has no `pgrep`; find the service with `grep -la '^/out/release/dotabod-dota' /proc/[0-9]*/cmdline`. Wait 30 s to get past the warm-up. Saturation has started when fields 14 and 15 of `/proc/<pid>/stat` together grow by about 100 a second. Then run `perf record -e cpu-clock -F 1999 -g --call-graph dwarf -p <pid> -o /tmp/p.data -- sleep 2` and `perf report -i /tmp/p.data --stdio --no-children`.
5. Remove the container, the `dotabod-prof` volume and `prof.json`.

## Blood

- Blood is for the comparison only. It must still do the same work as the original, or the numbers mean nothing.
- To check uncommitted code, use the image that the local CI builds:

  ```sh
  export MSYS_NO_PATHCONV=1
  image=$(docker images --format '{{.Repository}}:{{.Tag}}' dotabod-ci-blood | head -1)
  docker run --rm -v "$(git rev-parse --show-toplevel):/src:ro" -v dotabod-blood-cache:/root/.cache/blood "$image" \
    bash -c 'cp -r /src/packages /work && cd /work/blood && blood pkg fetch && blood check && blood lint; blood test'
  ```

- Run `blood check`, `blood lint`, `blood test` and also `blood build <service>.main`. The build can refuse code that `check` accepts, with a false "already-moved slot" error. Seen with `fork` in a loop of a generic function, an `all` block with six tasks, and a closure around a closure in a loop. Restructure the code.
- With one CPU, `std.tasks.par_map` runs blocking items one after another (ten 300 ms waits took 3 s). Use `fork` in a `scope`, `all { }` or `common.work.Pool`; the first two took 0.3 s.
- It speaks TLS 1.3 only, so a server limited to 1.2 is unreachable, and a silent probe hides that.

## Not proven

- No Rust or Blood port has run in production.
- Neither Steam port has logged in to real Steam. Before a cutover, try it with a separate account that owns Dota 2, an empty volume and a local MongoDB: password with Steam Guard, restart with the saved token, dropped network, player cards and a live match. For the cutover, back up the volume and stop Node completely before starting the port on it; both use the same token file. Roll back in the reverse order.
- Vision ports were compared on made-up screens only. Compare them with Python on real clips before use.

## Pushing

GitHub push protection has taken public Steam icon addresses in `packages/dota-rs/data/cosmetics.jsonl` and `packages/blood/dota/cosmetics_table.blood` for tokens. Read every flagged line, and ask the user before bypassing the block. It lists five at a time, so push again until none are left.
