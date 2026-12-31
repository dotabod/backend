# Service comparison

Runs the original, Rust or Blood version of a service in a container and compares them: whether they do the same, and what they cost. The original is Node, and Python for Vision. A service gets no source changes. Its container has a network without a way out, where local fakes stand in for Supabase, Twitch, Steam, DeepL, OpenAI, Vision, Last.fm and the other services. All credentials are made up. Redis, MongoDB and PostgreSQL are real and start empty.

Nothing in this folder is part of a production image.

## Commands

Only Docker and Bash are needed. On Windows use Git Bash.

```sh
cd scripts/service-compare
bash run.sh images all node rust blood         # once, and after changes to a service
bash run.sh images dota rust                   # only this service and version
bash run.sh replay twitch-chat node rust       # compare the behavior of two versions
bash run.sh replay dota node rust --only Roshan --show
bash run.sh bench dota node rust --rounds 5    # compare the cost of any number of versions
bash run.sh images vision python rust          # Vision: python in place of node
bash run.sh replay vision python rust
```

Node has no Vision service and only Vision has a Python one, so those pairs build nothing. Asking for `vision` always builds the Python image too, because the clips are made with it.

```sh
bash run.sh images all node python rust blood  # everything
```

| Option of `replay` |  |
| --- | --- |
| `--only text` | Scenarios with this in their name. `shared` runs all that can share one service. |
| `--slow` | Also those that wait minutes for a timer. |
| `--show` | Print everything the first version did. |
| `--logs folder` | Keep the log of every service, in a folder inside this one. |
| `--list` | Print the names of the scenarios. |
| `--versions file` | Read more versions from this file. |

`bench` takes `--rounds`, `--versions` and `--json file`. Paths are relative to the root of the repository.

## Adding a version

`versions.json` holds the images that `run.sh images` builds. To compare something else, such as a program from a build volume, write a file like this one and pass it with `--versions`. Its entries replace those with the same name. `{service}` becomes the name of the service.

```json
{
  "rust": {
    "image": "gcr.io/distroless/cc-debian12",
    "command": ["/out/dotabod-{service}"],
    "volumes": ["my-build-volume:/out:ro"],
    "binary": "/out/dotabod-{service}"
  }
}
```

`binary` is only used to report the size. Only Node and Python need `redirect`. It loads [redirect.ts](redirect.ts) or [redirect.py](redirect.py) to send their fixed addresses to the fakes and refuses all others. Other versions read the variables in [world.ts](world.ts), such as `TWITCH_API_URL`.

`run.sh images vision rust` builds `packages/vision-rs/Dockerfile` and `run.sh images vision blood` builds `packages/blood/vision/Dockerfile`, both with the repository root as context. Such a version listens on port 5000 and reads `DATABASE_URL`, `TWITCH_GQL_URL`, `TWITCH_USHER_URL` and the `HERO_*_URL` variables.

## Replay

Each scenario acts in steps: a game packet, a chat message, a database change, a lost connection. The fakes record every request, socket event, database write and HTTP reply, and what is left in Redis, MongoDB or PostgreSQL. The two recordings must be equal, apart from:

- random IDs, and the row IDs of MongoDB
- times, which must be the same distance from the step to within 1.7 seconds
- the order of requests that were sent within 0.1 seconds, and of dota's delayed chat messages, which it sends once a second

A group of scenarios with differences runs a second time. Differences that come back are real and make the command fail. The others are printed with "only once", because on a busy machine two things that happen together can change places. Look at them too: they can also be a race in one of the versions.

Compare the original with itself to check a new scenario. It must report no differences.

## Real traffic on a copy of production

[clone/](clone) replays recorded packets into all four services together, with the databases of production in PostgreSQL, PostgREST, Realtime, Redis and MongoDB. Twitch, Steam, Vision, DeepL and OpenAI are still the fakes, and the network has no way out.

```sh
cd scripts/service-compare/clone
bash record.sh 45                     # record and copy, on the machine that replays
bash run.sh 130 a:node b:node c:rust -- --from $(cat ~/.cache/dotabod-clone/from.txt) --minutes 20 --internal internal.jsonl
bash compare.sh a b c
```

- `record.sh` only reads. It needs `ssh oracle`. Tokens, email addresses, payment IDs and passwords are replaced on the server, and the webhook triggers stay out. The rest is real: names, chat, and user IDs, which are also overlay tokens. Everything goes to `~/.cache/dotabod-clone` (`CLONE_DATA`), never into the repository. Never share it.
- Keep a recording: replaying the same packets shows what a change did. `record.sh` does not overwrite one. For another, set `CLONE_DATA` to a new folder and `CLONE_VOLUME` to a new name, also for `run.sh`.
- If the Docker volume is gone, `bash load.sh` builds it again from the files in about a minute. The services come from `run.sh images` one folder up. Build those again after changing a service.
- Run the original twice. What differs between those two runs is chance. A run can start dota later (`b:node:400`, in milliseconds), which shows what depends on the moment of a timer.
- `a:node:0:rust@60` changes all services from Node to Rust after 60 seconds, as a release does.
- The first number of `run.sh` is how many seconds later the packets begin. Three runs need about 100. It stops with an error if that was too short.
- Each run takes about 2 GB of memory and 1.3 GB of disk. Seven at once ran well on a PC with 24 threads.

`make.sh` writes packets of its own. Pass their files to `run.sh` and `compare.sh`:

```sh
from=$(cat ~/.cache/dotabod-clone/from.txt)
bash make.sh scenarios "$from"        # recorded matches, bent into 40 situations that are rare
bash make.sh saved "$from"            # the matches in MongoDB's collection `dump`
bash run.sh 100 a:node b:node c:rust -- --from "$from" --minutes 6 --packets scenarios.jsonl --acts scenarios-acts.jsonl
bash compare.sh a b c --notes scenarios-notes.jsonl
```

## Vision

The clips are made from drawn screens with `ffmpeg` when the image `dotabod-compare/vision-media` is built ([vision/media.py](vision/media.py)), with made-up heroes, names and portraits. The screens come from the tests of the ports in `packages/clip-processor-py/tests/port_cases`, so no file of Valve or Twitch is needed.

Python runs with `OPENCV_IPP=disabled`. Production is ARM, where OpenCV has no IPP, and with it an x86 machine reads some rank badges differently than production does.

Replies, requests to the fakes and database rows are compared. In addition to the list above:

- Match scores and colour similarities may differ by 0.0005 and OCR confidence by 0.1.
- The methods in an `Allow` header are sorted, because Flask lists them in a random order.
- Times, the names of temporary files, tracebacks and what `/metrics` says about the process are left out. Waits that are estimated from how long earlier clips took are only compared where no clip was processed.
- Images are compared by their size and, to within 1 KiB, their length.
- Scenarios compare no delays, because versions work at different speeds.

## Benchmark

Each round starts a new container with 1 CPU and 1 GiB (Vision 2 GiB), brings it into the state of production, warms it up, and then measures idle time, production load and saturation. The order of the versions alternates. CPU time comes from the control group and memory from `/proc`, both outside the service.

| Service | One unit | Production load |
| --- | --- | --- |
| dota | One GSI post of 4.7 KB. 4400 known users, 225 live, 320 overlays | 88 a second, measured |
| twitch-chat | One chat message that is passed on to dota | 50 a second, estimated |
| twitch-events | One renamed user next to nine changes without effect. Reads 48,400 subscriptions at startup | 2 a second, estimated |
| steam | One call by dota, next to the poll for live games every 30 seconds | 5 a second, estimated |
| vision | One clip: a draft, a strategy screen or a running game | About 480 a day |

The strategy clip is a minute of 1080p60 at 8 Mbit a second, like a real one. The other two are short, because Vision only downloads their start. Vision has seconds of work a few times an hour, so there is no steady load. It measures a minute of idle time, then five clips of each kind one at a time, then the 24 clips of 8 matches queued at once. CPU time is that of the whole container, and memory is the PSS of every process in it, so `tesseract` counts.

The rate comes from the production logs of 2026-12-23 to 2026-12-30: 3,379 processed requests in seven days, at most 38 in one hour. Nearly half were running games. `dota` sends up to three clips for each match of a streamer it considers 8500+ MMR with auto clipping on: the draft 46 s into `PLAYER_DRAFT` (only game modes that have one), the strategy screen 43.75 s into `STRATEGY_TIME`, and the running game 60 s into it (with `VISION_IN_GAME_ENABLED`).

Things to know when reading the numbers:

- Dota's mix of posts is an estimate: 68% live, 23% offline and 9% with a bad token. Latency covers the live ones, because the others are held back for three seconds on purpose.
- "At least" marks a throughput where the service still had time left, so the load was the limit.
- Compare only versions from one run. Do not run anything else on the machine at the same time.
- Production is ARM. The workflow `service-compare.yml` runs the same commands on `ubuntu-24.04-arm`. Start it for a branch with `gh workflow run ci.yml --ref <branch> -f compare_services=true`. A later run of `ci.yml` for the same branch cancels it. The Vision jobs for `rust` and `blood` need their Dockerfiles.
