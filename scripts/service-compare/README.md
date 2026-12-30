# Service comparison

Runs the Node, Rust or Blood version of a service in a container and compares them: whether they do the same, and what they cost. A service gets no source changes. Its container has a network without a way out, where local fakes stand in for Supabase, Twitch, Steam, DeepL, OpenAI, Vision, Last.fm and the other services. All credentials are made up. Redis and MongoDB are real and start empty.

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

`binary` is only used to report the size. Only Node needs `redirect`, which loads [redirect.ts](redirect.ts) to send its fixed addresses to the fakes and refuses all others. Other versions read the variables in [world.ts](world.ts), such as `TWITCH_API_URL`.

## Replay

Each scenario acts in steps: a game packet, a chat message, a database change, a lost connection. The fakes record every request, socket event, database write and HTTP reply, and what is left in Redis or MongoDB. The two recordings must be equal, apart from:

- random IDs, and the row IDs of MongoDB
- times, which must be the same distance from the step to within 1.7 seconds
- the order of requests that were sent within 0.1 seconds, and of dota's delayed chat messages, which it sends once a second

A group of scenarios with differences runs a second time. Differences that come back are real and make the command fail. The others are printed with "only once", because on a busy machine two things that happen together can change places. Look at them too: they can also be a race in one of the versions.

Compare Node with itself to check a new scenario. It must report no differences.

## Benchmark

Each round starts a new container with 1 CPU and 1 GiB, brings it into the state of production, warms it up, and then measures idle time, production load and saturation. The order of the versions alternates. CPU time comes from the control group and memory from `/proc`, both outside the service.

| Service | One unit | Production load |
| --- | --- | --- |
| dota | One GSI post of 4.7 KB. 4400 known users, 225 live, 320 overlays | 88 a second, measured |
| twitch-chat | One chat message that is passed on to dota | 50 a second, estimated |
| twitch-events | One renamed user next to nine changes without effect. Reads 48,400 subscriptions at startup | 2 a second, estimated |
| steam | One call by dota, next to the poll for live games every 30 seconds | 5 a second, estimated |

Things to know when reading the numbers:

- Dota's mix of posts is an estimate: 68% live, 23% offline and 9% with a bad token. Latency covers the live ones, because the others are held back for three seconds on purpose.
- "At least" marks a throughput where the service still had time left, so the load was the limit.
- Compare only versions from one run. Do not run anything else on the machine at the same time.
- Production is ARM. The workflow `service-compare.yml` runs the same commands on `ubuntu-24.04-arm`. Start it for a branch with `gh workflow run ci.yml --ref <branch> -f compare_services=true`. A later run of `ci.yml` for the same branch cancels it.
