import { z } from 'zod'

import { readFileInContainer } from '../docker.js'
import type { Json, Row } from '../json.js'
import { rowSchema } from '../json.js'
import type { Scenario, Stage } from '../stage.js'
import { until } from '../world.js'
import type { Suite } from './index.js'

const PORT = 5035
const HEALTH_FILE = '/app/src/steam/volumes/gc-health.json'
const NOT_CONNECTED_CALLS: [string, ...Json[]][] = [
  ['getCards', [1, 2], false],
  ['getCard', 1],
  ['getPlayerSummaries', [1, 2]],
  ['getUserSteamServer', 1],
  ['getRealTimeStats', { match_id: '1', steam_server_id: '2', token: 'user' }],
  ['getMatchMinimalDetails', { match_id: 1 }],
]

const connectDota = async (stage: Stage) => await stage.connect('client', PORT)

const readHealth = async ({ world }: Stage): Promise<Row> =>
  rowSchema.parse(JSON.parse(await readFileInContainer(world.name, HEALTH_FILE)))

const scenarios: Scenario[] = [
  {
    name: 'calls without a Steam connection',
    run: async (stage) => {
      const client = await connectDota(stage)
      for (const [event, ...args] of NOT_CONNECTED_CALLS) {
        // oxlint-disable-next-line no-await-in-loop -- The order of the calls is part of the test.
        await stage.step(event, async () => {
          const { promise, resolve } = Promise.withResolvers<Json[]>()
          client.emit(event, ...args, (...reply: Json[]) => {
            resolve(reply)
          })
          const reply = await promise
          stage.record('client', `${event} reply`, reply)
        })
      }
      await stage.step('version', async () => {
        const version = z.json().parse(await client.emitWithAck('getVersion'))
        stage.record('client', 'version', version)
      })
      await stage.step('unknown event', () => {
        client.emit('nonsense', { a: 1 })
      })
    },
  },
  {
    name: 'two clients',
    run: async (stage) => {
      const first = await connectDota(stage)
      const second = await stage.connect('second client', PORT)
      await stage.step('one leaves', () => {
        first.disconnect()
      })
      await stage.step('the other still gets answers', async () => {
        const version = z.json().parse(await second.emitWithAck('getVersion'))
        stage.record('second client', 'version', version)
      })
    },
  },
  {
    alone: true,
    name: 'health file',
    run: async (stage) => {
      await stage.step('at start', async () => {
        stage.record('file', 'health', await readHealth(stage))
      })
      const { updatedAt } = await readHealth(stage)
      await stage.step(
        'refreshed',
        async () => {
          await until(
            'a newer health file',
            async () => {
              const health = await readHealth(stage)
              return health.updatedAt === updatedAt ? null : true
            },
            { every: 500 }
          )
          stage.record('file', 'health', await readHealth(stage))
        },
        { isTimed: false }
      )
    },
  },
  {
    alone: true,
    name: 'watchdog',
    run: async (stage) => {
      await stage.step(
        'gives up after three minutes without Steam',
        async () => {
          const startedAt = Date.now()
          await until(
            'the service to stop',
            async () => {
              const { Running } = await stage.world.state()
              return Running ? null : true
            },
            { every: 500, timeout: 230_000 }
          )
          const { ExitCode } = await stage.world.state()
          const seconds = (Date.now() - startedAt) / 1000
          stage.record('process', 'exit', {
            code: ExitCode,
            inTime: seconds > 165 && seconds < 215,
          })
        },
        { isTimed: false }
      )
    },
    slow: true,
    stops: true,
  },
]

export const steam: Suite = {
  isReady: async (host) => {
    const response = await fetch(`http://${host}:${PORT}/socket.io/?EIO=4&transport=polling`)
    return response.ok
  },
  isSettled: () => true,
  scenarios,
  seed: () => {
    // The service does not use the database.
  },
}
