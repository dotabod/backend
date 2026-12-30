"""Send the same GSI load to the Node and Rust dota packet paths on one machine."""

import asyncio
import os
from pathlib import Path
import statistics

from compare_resources import drive_dota, line

PACKAGES = Path(__file__).resolve().parents[2] / "packages"
COMMANDS = {
    "node": (PACKAGES / "dota", [
        "node", "--expose-gc", "--experimental-test-module-mocks", "--import", "tsx",
        "--max-semi-space-size=32", "src/__tests__/resource-workload.ts", "dota",
    ]),
    "rust": (PACKAGES / "dota-rs", ["target/release/examples/resource_workload"]),
}


async def measure(name, check_delay):
    cwd, command = COMMANDS[name]
    child = await asyncio.create_subprocess_exec(
        *command, cwd=cwd, stdout=asyncio.subprocess.PIPE, env={**os.environ, "NODE_ENV": "test"},
    )
    try:
        await asyncio.wait_for(drive_dota(child, check_delay), timeout=90)
        result = await line(child)
        assert await asyncio.wait_for(child.wait(), timeout=10) == 0
        assert result["output"] == 6000, result
        return result
    finally:
        if child.returncode is None:
            child.kill()
            await child.wait()


async def main():
    results = {name: [] for name in COMMANDS}
    for i in range(4):
        for name in (list(results) if i % 2 == 0 else reversed(results)):
            row = await measure(name, i == 0)
            print(i + 1, name, row, flush=True)
            results[name].append(row)

    def median(name, metric):
        return statistics.median(row[metric] for row in results[name])

    rows = ["| Median of four rounds | Node | Rust | Reduction |", "|---|---:|---:|---:|"]
    for metric, label, scale in (("cpu", "CPU µs per packet", 1), ("rss", "RSS MiB", 2**20)):
        node, rust = (median(name, metric) / scale for name in ("node", "rust"))
        rows.append(f"| {label} | {node:.2f} | {rust:.2f} | {100 * (1 - rust / node):.1f}% |")
    table = "\n".join(rows)
    print(table)
    with open(os.environ.get("GITHUB_STEP_SUMMARY", os.devnull), "a", encoding="utf-8") as summary:
        print(table, file=summary)


if __name__ == "__main__":
    asyncio.run(main())
