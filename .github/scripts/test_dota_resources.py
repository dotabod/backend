"""Hosted regressions for Dota telemetry and Socket.IO handshake retention."""

from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parent


def sample(uptime, posts, cpu, *, shift=0):
    stamp = datetime(2026, 1, 1, tzinfo=timezone.utc) + timedelta(seconds=uptime + shift)
    data = {
        "uptimeSeconds": uptime, "gsiPosts": posts, "processCpuMicros": cpu,
        "gsiHandlers": {"freshHandlers": 17},
        "memory": {"rssBytes": 2048, "heapUsedBytes": 512},
        "extra": "private-metadata",
    }
    return (f"[{stamp.isoformat().replace('+00:00', 'Z')}] info: [DOTA] Retention telemetry "
            + json.dumps(data) + "\n")


class DotaTelemetry(unittest.TestCase):
    def compare(self, candidate):
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory) / "base.log"
            after = Path(directory) / "after.log"
            base.write_text(sample(300, 9000, 100_000) + sample(900, 9600, 112_000))
            after.write_text(candidate)
            return subprocess.run(
                [sys.executable, str(SCRIPTS / "compare_resources.py"), "dota-window", base, after],
                capture_output=True, text=True, timeout=10,
            )

    def test_compares_deltas_at_matched_uptime_under_different_load(self):
        result = self.compare(
            "unrelated private-metadata\n" + sample(280, 1, 1) + sample(301.5, 120, 3000)
            + sample(600, 720, 12_000) + sample(901.5, 1320, 21_000) + sample(1200, 2500, 90_000)
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("private-metadata", result.stdout + result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["base"]["cpuMicrosPerPost"], 20)
        self.assertEqual(report["candidate"]["cpuMicrosPerPost"], 15)
        self.assertEqual(report["candidate"]["postsPerSecond"], 2)
        self.assertEqual(report["cpuPerPostReductionPercent"], 25)
        end = report["candidate"]["end"]
        self.assertEqual(end["freshHandlers"], 17)
        self.assertEqual((end["rssBytes"], end["heapUsedBytes"]), (2048, 512))
        self.assertEqual(end["utc"], "2026-01-01T00:15:01.500000+00:00")

    def test_refuses_ambiguous_or_invalid_windows_without_echoing_input(self):
        start, end = sample(300, 10, 100), sample(900, 30, 300)
        for reason, logs in {
            "no warm sample": end,
            "too early": start + sample(869, 30, 300),
            "restarted": start + sample(10, 1, 1) + end,
            "different process": start + sample(900, 30, 300, shift=500),
            "post reset": start + sample(600, 9, 200) + end,
            "CPU reset": start + sample(600, 20, 99) + end,
            "no posts": start + sample(900, 10, 300),
            "no CPU": start + sample(900, 30, 100),
            "bad counter": start + sample(900, True, 300),
            "malformed": start + end.replace('{"uptimeSeconds"', 'private-metadata'),
        }.items():
            with self.subTest(reason=reason):
                result = self.compare(logs)
                self.assertEqual(result.returncode, 2)
                self.assertIn("candidate:", result.stderr)
                self.assertEqual(result.stdout, "")
                self.assertNotIn("private-metadata", result.stderr)


# As in compare_resources.py, run inside the package to resolve its locked dependencies.
# Only the upstream services are fakes. Use the real middleware, namespace and transports.
HANDSHAKES = r"""
import assert from 'node:assert/strict'
import { once } from 'node:events'
import http from 'node:http'
import { mock } from 'node:test'
import { setImmediate } from 'node:timers/promises'
import { io as connect } from 'socket.io-client'

const noop = () => {}
const pending = Promise.withResolvers()
const lookupStarted = Promise.withResolvers()
let attempts = 0
let busyAttempts = 0
async function lookup({ token }) {
  if (token === 'accepted') return { result: { token } }
  if (token === 'aborted') {
    lookupStarted.resolve()
    return pending.promise
  }
  if (token === 'retry') {
    if (++attempts === 1) return { reason: 'Token is currently being looked up' }
    throw new Error('synthetic lookup failure')
  }
  if (token === 'busy') {
    busyAttempts++
    return { reason: 'Token is currently being looked up' }
  }
  return { result: null }
}

mock.module(import.meta.resolve('@dotabod/shared-utils'), { namedExports: {
  getTwitchAPI: assert.fail, logger: { info: noop, error: noop }, supabase: {}
} })
mock.module('./src/db/get-db-user.ts', { defaultExport: lookup })
for (const [path, namedExports] of Object.entries({
  'db/get-wl': { getWL: assert.fail },
  'db/redis-instance': { redisClient: {} },
  'steam/ws': { steamSocket: {} },
  'twitch/index': { twitchEvent: {} },
  'twitch/lib/resolve-match': { closeTwitchBetById: assert.fail },
  'dota/dota-patch-checker': { initDotaPatchChecker: noop },
  'dota/gsi-handler': { emitMinimapBlockerStatus: assert.fail },
  'dota/lib/matchData/index': { MatchDataService: class {} },
  'dota/lib/remind-unresolved-matches': { remindUnresolvedMatches: assert.fail },
  'dota/lib/twitch-utils': { deleteClipsBatch: assert.fail },
  'dota/lib/update-mmr': { updateMmr: assert.fail },
  'dota/lib/verify-recent-matches': { createMatchVerifier: () => assert.fail },
})) mock.module('./src/' + path + '.ts', { namedExports })

const { default: GSIServer } = await import('./src/dota/gsi-server.ts')
const listen = http.Server.prototype.listen
const ready = Promise.withResolvers()
mock.method(http.Server.prototype, 'listen', function () {
  return listen.call(this, 0, '127.0.0.1', () => ready.resolve(this.address().port))
})
// Suppress periodic jobs only while constructing the server.
const intervals = mock.method(globalThis, 'setInterval', noop)
const { io } = new GSIServer()
intervals.mock.restore()
const port = await ready.promise
const handshakes = io.sockets._preConnectSockets
assert.ok(handshakes instanceof Map, 'Recheck the Socket.IO 4.8 namespace internals')

async function replay(token, expected) {
  const transport = once(io.engine, 'connection')
  const client = connect('http://127.0.0.1:' + port, {
    auth: { client: 'setup-diagnostic', token },
    forceNew: true, reconnection: false, transports: ['websocket']
  })
  const outcome = Promise.withResolvers()
  client.once('connect', () => outcome.resolve('connected'))
  client.once('connect_error', error => outcome.resolve(error.message))
  const [engine] = await transport
  const closed = once(engine, 'close')
  try {
    if (token === 'aborted') {
      await lookupStarted.promise
      assert.equal(handshakes.size, 1)
    } else {
      assert.equal(await outcome.promise, expected, 'unexpected outcome: ' + token)
    }
  } finally {
    client.disconnect()
    await closed
  }
  if (token === 'aborted') pending.resolve({ result: null })
  await setImmediate()
  assert.equal(io.engine.clientsCount, 0)
  assert.equal(io.sockets.sockets.size, 0)
  assert.equal(handshakes.size, 0, 'closed handshake retained: ' + token)
}

try {
  await replay('accepted', 'connected')
  await replay(42, 'Invalid token')
  await replay('unknown', 'Invalid token')
  await replay('retry', 'Authentication error')
  assert.equal(attempts, 2)
  await replay('busy', 'Invalid token')
  assert.equal(busyAttempts, 21)
  await replay('aborted')
} finally {
  await io.close()
}
"""


class DotaHandshakes(unittest.TestCase):
    def test_closed_transports_leave_no_pending_handshakes(self):
        subprocess.run(
            ["node", "--experimental-test-module-mocks", "--import", "tsx",
             "--input-type=module", "-e", HANDSHAKES],
            cwd=SCRIPTS.parents[1] / "packages" / "dota",
            env={**os.environ, "NODE_ENV": "test"}, check=True, timeout=20,
        )
