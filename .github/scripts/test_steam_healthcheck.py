"""Exercise the actual Docker probe with isolated watchdog snapshots."""

import json
from pathlib import Path
import subprocess
import tempfile
import unittest


PROBE = Path(__file__).resolve().parents[2] / "packages" / "steam" / "healthcheck.sh"


class SteamHealthCheck(unittest.TestCase):
    def test_watchdog_snapshots(self):
        with tempfile.TemporaryDirectory() as cwd:
            path = Path(cwd) / "src/steam/volumes/gc-health.json"
            path.parent.mkdir(parents=True)

            # Freeze only the shell clock so the exact 90s boundary is deterministic.
            now = 1_800_000_000_000

            def healthy():
                result = subprocess.run(
                    ["/bin/sh", "-c", 'clock=$2; date() { echo "$clock"; }; . "$1"',
                     "probe", str(PROBE), str(now)],
                    cwd=cwd,
                    capture_output=True, check=False,
                )
                return result.returncode == 0

            self.assertFalse(healthy())
            for ready, age, expected in [
                (True, 0, True), (True, 90_000, True),
                (True, 90_001, False), (False, 0, False),
            ]:
                snapshot = {"gcReady": ready, "updatedAt": now - age}
                path.write_text(json.dumps(snapshot, separators=(",", ":")))
                self.assertEqual(healthy(), expected, snapshot)
            ready_prefix = '{"gcReady":true,"updatedAt":' + str(now)
            for body in ("", "{}", str(now), ready_prefix + '}\n{}', ready_prefix):
                path.write_text(body)
                self.assertFalse(healthy(), body)
