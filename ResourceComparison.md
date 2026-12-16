# Service resource comparison

The target is 80% less CPU and 80% less working memory **for each service** at the same load. These results establish savings in individual paths. No service has demonstrated both targets end to end.

## MacBook measurements

The comparison used `999f5d4f` as the baseline on Apple Silicon with Node 24.22.1, pnpm 11.2.2, Python 3.12 and Tesseract 5.5.5. Each row shows medians of four rounds, alternating revision order and starting a fresh process each time. Lower is better. Small changes can be noise.

| Workload | CPU per unit, before → after | CPU saved | RSS after work, MiB | RSS saved |
| --- | --: | --: | --: | --: |
| Dota, one GSI POST | 49.612 → 46.623 µs | 6.0% | 182.32 → 180.77 | 0.8% |
| Steam, one 100-game SourceTV poll | 260.227 → 242.992 µs | 6.6% | 283.21 → 241.51 | 14.7% |
| Twitch Chat, one loopback message | 14.309 → 13.716 µs | 4.1% | 118.74 → 111.73 | 5.9% |
| Twitch Events, one subscription ingested | 2.288 → 2.018 µs | 11.8% | 274.96 → 187.65 | 31.8% |
| Vision, one ten-name strategy panel | 1,061.94 → 152.44 ms | 85.6% | 90.15 → 84.15 | 6.7% |

CPU includes user and system time. The Chat process includes both loopback endpoints. The Vision CPU measurement includes Tesseract. The main RSS column measures the resident process after work, including the runtime and test harness. Vision's OCR children have exited by then. Sampling Python and its children about every 10 ms gave a combined peak of **136.02 → 129.20 MiB (5.0% lower)**. Sampling can miss brief peaks and summing RSS can count shared pages twice.

### What changed and what the tests cover

- **Dota** reuses authenticated handlers after checking bans and pending lookups, allocates match helpers on demand and avoids storing event payloads in a separate weak map. The driver checks 6,000 live posts after 1,100 warmup posts, at concurrency 32. A separate 500-request burst checks 355 delayed replies and recovery of all 255 offline packets. Real downstream match processing, databases and overlays are outside this measurement.
- **Steam** projects pages as they arrive and defers building protobuf reflection graphs until first use. Import-only RSS fell from 273.32 to 187.32 MiB. Login and gameplay can load additional graphs. The separate 90-second watchdog check took 33.17 → 5.68 ms CPU per invocation (82.9% lower). That saving applies only when the probe runs. Recheck the version-specific SDK patch on upgrades.
- **Twitch Chat** uses the Socket.IO room as the subscriber list and bundles the English offline reply. The loopback test checks ordering, ordinary messages, commands and badge metadata across 10,000 deliveries after warmup.
- **Twitch Events** keeps each subscription ID, releases each fetched page before fetching the next and skips redundant work for fully subscribed channels. The scan verifies 146,419 IDs across 14,099 broadcasters. Added heap after forced GC in the isolated process fell from 16.27 to 10.67 MiB (34.4% lower).
- **Vision** batches name crops by language, preserves single-slot fallback and avoids redundant recognition on rescans. The comparison checks identical output on a synthetic panel with real Tesseract. Clip downloads, decoding, portrait matching and real multilingual accuracy need separate evaluation.

### Reproduction

Use a development machine with two disposable copies named `base` and `candidate` under the same parent. The harness copies fixtures into `base`. Leave service credentials unset. Use the pinned tools above, a clean Python environment, GNU `date` on PATH and the English and Russian Tesseract trained data. Run from the parent directory.

```sh
set -e
for tree in base candidate; do
  (
    cd "$tree"
    pnpm install --frozen-lockfile --filter @dotabod/shared-utils --filter @dotabod/profanity-filter
    pnpm --filter @dotabod/shared-utils --filter @dotabod/profanity-filter run build
    pnpm install --frozen-lockfile
  )
done
python -m pip install -r candidate/packages/clip-processor-py/requirements.txt
for service in dota steam twitch-chat twitch-events clip-processor-py; do
  python candidate/.github/scripts/compare_resources.py "$service"
done
```

The driver appends to `resources.md` or the path in `GITHUB_STEP_SUMMARY`. Run with Python assertions enabled. Startup measurements use a separate process with selected imports, reporting total RSS on macOS and anonymous RSS on Linux. Compare each pair on one machine.

## Next architecture experiment

Start with a standalone native Twitch Chat implementation. It has a small external contract and a demanding memory target. Measure the resident cost of a connected, authenticated relay before porting the rest. Replay both implementations offline against the same scripted Twitch and Socket.IO peers. Compare every received and sent message, ordering, moderation, duplicate handling, reconnects, failed sends, whispers and health transitions. Reject any implementation that saves resources by dropping work or increasing delivery latency.

If this approach meets both targets under equivalent traffic, test these changes independently.

- Keep Twitch Events as the sole conduit manager. Store canonical subscription UUIDs in packed columns with a lossless fallback for other IDs. Verify exact revocation, repair and replay behavior.
- Move Dota ingestion and per-token state together. Keep one authority for match transitions, predictions, clips and overlay messages. Replay every tick including one-shot events, retries, reconnects and delayed replies.
- Generate Steam wire codecs ahead of time. Verify 64-bit fields, authentication, reconnects and Game Coordinator recovery against recorded synthetic exchanges. Keep a single login.
- Separate Vision's queue controller from on-demand decoding and OCR. Reuse loaded assets across active work and measure child startup, memory, queue delay and accuracy through a complete clip cycle.

For acceptance, compare matched traffic and uptime windows on the target platform, including idle and busy periods. Track CPU time, working memory, throughput, tail latency, error rates and output equivalence. Include subprocesses and any costs moved into other services. Keep one live instance per service. No quotas, reduced concurrency or skipped messages count toward the target.
