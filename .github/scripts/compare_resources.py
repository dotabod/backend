"""Compare isolated service paths on the same hosted ARM runner, without production I/O."""

import asyncio
import json
import os
from pathlib import Path
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time


ROOT = Path(__file__).resolve().parents[3]
SCRIPTS = Path(__file__).resolve().parent
UNITS = {
    "dota": "GSI POST",
    "steam": "100-game poll",
    "twitch-chat": "loopback message",
    "twitch-events": "subscription ingested",
    "clip-processor-py": "10-name panel",
}


# Keep tsx, the fixture and all service entry points out of this process.
# Anonymous resident memory excludes the shared file mappings in Node's RSS.
IMPORTS = {
    "dota": ["@dotabod/shared-utils", "express", "socket.io", "socket.io-client", "mongodb",
             "redis", "i18next", "zod"],
    "steam": ["socket.io", "socket.io-client", "mongodb", "steam-user", "dota2", "winston"],
    "twitch-chat": ["@dotabod/shared-utils", "socket.io", "socket.io-client", "ws", "zod"],
    "twitch-events": ["@dotabod/shared-utils", "express", "socket.io", "p-limit", "zod"],
    "clip-processor-py": ["flask", "psycopg2", "dota_hero_detection"],
}

NODE_IMPORTS = r"""
import { readFileSync, readdirSync } from 'node:fs'
function sample() {
  globalThis.gc()
  return Number(/^RssAnon:\s+(\d+)/m.exec(readFileSync('/proc/self/status', 'utf8'))[1])
}
const clean = sample()
const start = process.cpuUsage()
for (const dependency of process.argv.slice(1)) await import(dependency)
if (process.env.CHAT_LOCALES === 'preload') {
  const { use } = await import('i18next')
  const { default: backend } = await import('i18next-fs-backend')
  const i18n = use(backend)
  await i18n.init({
    backend: { loadPath: './locales/{{lng}}/{{ns}}.json' },
    defaultNS: 'translation', fallbackLng: 'en', initAsync: false, lng: 'en',
    preload: readdirSync('./locales', { withFileTypes: true })
      .filter(entry => entry.isDirectory()).map(entry => entry.name)
  })
  if (i18n.t('rebooting', { emote: 'PauseChamp' }) !== process.env.EXPECTED_REPLY)
    throw new Error('Unexpected offline message')
} else if (process.env.CHAT_LOCALES === 'english') {
  const { default: english } = await import('./locales/en/translation.json', { with: { type: 'json' } })
  if (english.rebooting.replaceAll('{{emote}}', 'PauseChamp') !== process.env.EXPECTED_REPLY)
    throw new Error('Unexpected offline message')
}
const cpu = process.cpuUsage(start)
console.log(JSON.stringify([clean, sample(), cpu.user + cpu.system]))
"""

PYTHON_IMPORTS = """
import gc, sys, time
def sample():
    gc.collect()
    with open('/proc/self/status') as f:
        return int(next(row for row in f if row.startswith('RssAnon:')).split()[1])
clean = sample()
start = time.process_time_ns()
for dependency in sys.argv[1:]:
    __import__(dependency)
micros = (time.process_time_ns() - start) / 1000
print([clean, sample(), micros])
"""


def import_cost(revision, service):
    package = ROOT / revision / "packages" / service
    env = {**os.environ, "NODE_ENV": "test", "PYTHONPATH": ".:src"}
    if service == "twitch-chat":
        manifest = json.loads((package / "package.json").read_text())
        env["CHAT_LOCALES"] = "preload" if "i18next" in manifest["dependencies"] else "english"
        env["EXPECTED_REPLY"] = "Servers are rebooting...Try again soon PauseChamp"
    deps = IMPORTS[service]
    if service == "clip-processor-py":
        command = [sys.executable, "-c", PYTHON_IMPORTS]
    else:
        command = ["node", "--expose-gc", "--input-type=module"]
        if service == "dota":
            command.append("--max-semi-space-size=32")
        command.extend(["-e", NODE_IMPORTS])
    run = subprocess.run([*command, *deps], cwd=package, stdout=subprocess.PIPE,
                         text=True, check=True, timeout=60, env=env)
    clean, loaded, micros = json.loads(run.stdout.splitlines()[-1])
    return {"clean": clean * 1024, "loaded": loaded * 1024, "imports": micros}


async def line(child):
    raw = await asyncio.wait_for(child.stdout.readline(), timeout=120)
    if not raw:
        raise RuntimeError(f"Worker stopped before reporting, exit {await child.wait()}")
    return json.loads(raw)


def request(index):
    packet = {
        "auth": {"token": str(index)},
        "hero": {"alive": True, "name": "hero"},
        "previously": {"hero": {"alive": False}},
        "player": {"activity": "playing", "team_name": "radiant"},
        "map": {"matchid": "1", "clock_time": index, "win_team": "none"},
        "items": {f"slot{i}": {"name": "item", "cooldown": i} for i in range(15)},
        "abilities": {f"ability{i}": {"name": "spell", "level": i} for i in range(6)},
    }
    data = json.dumps(packet).encode()
    return (b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n"
            + f"Content-Length: {len(data)}\r\n\r\n".encode() + data)


async def exchange(reader, writer, message):
    writer.write(message)
    await writer.drain()
    status, *lines = (await reader.readuntil(b"\r\n\r\n")).split(b"\r\n")
    assert status.startswith(b"HTTP/1.1 200 "), status
    headers = dict(row.lower().split(b": ", 1) for row in lines if row)
    body = await reader.readexactly(int(headers[b"content-length"]))
    if message.startswith(b"POST"):
        assert headers[b"content-type"] == b"application/json; charset=utf-8"
        assert headers[b"vary"] == b"origin"
    return body


async def drive_dota(child, check_delay):
    port = await line(child)
    packets = [request(i) for i in range(500)]

    async def posts(index, count):
        reader, writer = await asyncio.open_connection("127.0.0.1", port)
        try:
            for _ in range(count):
                start = time.monotonic()
                response = await exchange(reader, writer, packets[index])
                if index < 145:
                    assert response == b'{"status":"ok"}'
                else:
                    assert time.monotonic() - start >= 2.99
                    assert response == (b'{"error":"Stream offline"}' if index < 400
                                        else b'{"error":"Invalid token, skipping auth check"}')
        finally:
            writer.close()
            await writer.wait_closed()

    async def burst(count):
        await asyncio.gather(*(posts(i, len(range(i, count, 32))) for i in range(32)))

    reader, writer = await asyncio.open_connection("127.0.0.1", port)

    def control(phase):
        return f"GET /{phase} HTTP/1.1\r\nHost: localhost\r\n\r\n".encode()

    await burst(1100)
    await exchange(reader, writer, control("start"))
    await burst(6000)
    await exchange(reader, writer, control("stop"))
    # Do the retention experiment after measuring throughput so the first
    # round starts with the same warmup and client population as the others.
    if check_delay:
        tasks = [asyncio.create_task(posts(i, 1)) for i in range(500)]
        _, pending = await asyncio.wait(tasks, timeout=1.85)
        assert len(pending) == 355, len(pending)
        await exchange(reader, writer, control("pending"))
        await asyncio.gather(*tasks)
    await exchange(reader, writer, control("finish"))
    writer.close()
    await writer.wait_closed()


async def measure(revision, service, first):
    package = ROOT / revision / "packages" / service
    if service == "clip-processor-py":
        command = [sys.executable, str(SCRIPTS / "vision_workload.py")]
    else:
        fixture = package / "src/__tests__/resource-workload.ts"
        if revision == "base" and first:
            shutil.copyfile(ROOT / "candidate" / fixture.relative_to(ROOT / revision), fixture)
            shutil.copyfile(SCRIPTS / "resource-sample.ts",
                            ROOT / revision / ".github/scripts/resource-sample.ts")
        command = ["node", "--expose-gc", "--experimental-test-module-mocks", "--import", "tsx"]
        if service == "dota":
            command.append("--max-semi-space-size=32")
        command.extend([str(fixture), service])

    child = await asyncio.create_subprocess_exec(
        *command, cwd=package, stdout=asyncio.subprocess.PIPE,
        env={**os.environ, "NODE_ENV": "test", "PYTHONPATH": ".:src", "OMP_THREAD_LIMIT": "1"},
    )
    try:
        if service == "dota":
            await asyncio.wait_for(drive_dota(child, first), timeout=90)
        result = await line(child)
        assert await asyncio.wait_for(child.wait(), timeout=10) == 0
        return result
    finally:
        if child.returncode is None:
            child.kill()
            await child.wait()


def probe_cpu(revision):
    package = ROOT / revision / "packages" / "steam"
    # Use a fresh working directory so probes can only see synthetic state.
    command = ["/bin/sh", "-c", '. "$1"', "probe", str(package / "healthcheck.sh")]
    if not (package / "healthcheck.sh").is_file():
        command = ["/bin/sh", "-c", 'exec node "$1"', "probe", str(package / "healthcheck.mjs")]
    env = {**os.environ, "SERVICE_CONTEXT": "packages/steam"}
    with tempfile.TemporaryDirectory() as cwd:
        path = Path(cwd) / "src/steam/volumes/gc-health.json"
        path.parent.mkdir(parents=True)
        snapshot = {"gcReady": True, "updatedAt": time.time_ns() // 1_000_000}
        path.write_text(json.dumps(snapshot, separators=(",", ":")))
        subprocess.run(command, cwd=cwd, env=env, check=True, timeout=5)
        start = resource.getrusage(resource.RUSAGE_CHILDREN)
        for _ in range(15):
            subprocess.run(command, cwd=cwd, env=env, check=True, timeout=5)
        end = resource.getrusage(resource.RUSAGE_CHILDREN)
    return (end.ru_utime + end.ru_stime - start.ru_utime - start.ru_stime) * 1e6 / 15


async def compare(service):
    results = {"base": [], "candidate": []}
    reference = None
    for i in range(4):
        for revision in (list(results) if i % 2 == 0 else reversed(results)):
            row = await measure(revision, service, i == 0)
            row.update(import_cost(revision, service))
            if service == "steam":
                row["probe"] = probe_cpu(revision)
            output = row.pop("output")
            if reference is None:
                reference = output
            assert output == reference, f"{service} changed synthetic output"
            print(service, i + 1, revision, row, flush=True)
            results[revision].append(row)

    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as report:
        print(f"### {service} · isolated {UNITS[service]}\n", file=report)
        print("Medians of four alternating rounds. These exclude live upstream work.\n", file=report)
        print(f"Startup samples use a separate process with {', '.join(IMPORTS[service])}"
              + (" and offline reply initialization" if service == "twitch-chat" else "")
              + ". They exclude application connections and the workload harness.\n", file=report)
        print("| Measurement | Base | Candidate | Reduction |\n|---|---:|---:|---:|", file=report)
        metrics = {"cpu": "CPU µs per unit", "rss": "RSS MiB after work"}
        if service != "clip-processor-py":
            metrics.update(heap="Heap MiB after GC", retained="Heap growth MiB after warmup")
        if service == "steam":
            metrics["probe"] = "CPU µs per health check"
        if service == "dota":
            metrics.update(pending="Extra heap MiB at 1.85 s (first round)",
                           drained="Extra heap MiB after replies (first round)")
        metrics.update(clean="Startup anonymous RSS MiB", loaded="After imports anonymous RSS MiB",
                       imports="Import CPU µs")
        for metric, label in metrics.items():
            def value(row):
                if metric in ("cpu", "probe", "imports"):
                    return row[metric]
                if metric == "retained":
                    return (row["heap"] - row["idle"]) / 2**20
                return row[metric] / 2**20

            def median(rows):
                if metric in ("pending", "drained"):
                    return value(rows[0])
                return statistics.median(map(value, rows))

            before, after = map(median, results.values())
            change = f"{100 * (1 - after / before):.1f}%" if before > 0 and after >= 0 else "—"
            print(f"| {label} | {before:.3f} | {after:.3f} | {change} |", file=report)


if __name__ == "__main__":
    asyncio.run(compare(sys.argv[1]))
