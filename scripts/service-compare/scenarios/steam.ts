import { z } from 'zod'

import { readFileInContainer } from '../docker.js'
import type { Fakes } from '../fakes/index.js'
import { STEAM_SESSION } from '../fakes/steam.js'
import type { Json, Row } from '../json.js'
import { rowSchema } from '../json.js'
import type { Scenario, Snapshot, Stage } from '../stage.js'
import { until } from '../world.js'
import type { Suite } from './index.js'

const PORT = 5035
const SERVER_ID = '90200000000000777'
const LATE_SERVER_ID = '90200000000000888'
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

type Client = Awaited<ReturnType<typeof connectDota>>

const ask = async (stage: Stage, client: Client, event: string, ...args: Json[]): Promise<void> => {
  const { promise, resolve } = Promise.withResolvers<Json[]>()
  client.emit(event, ...args, (...reply: Json[]) => {
    resolve(reply)
  })
  stage.record('client', `${event} reply`, await promise)
}

const waitForSteam = async (stage: Stage, client: Client): Promise<void> => {
  await until('the coordinator', async () => {
    const { promise, resolve } = Promise.withResolvers<Json>()
    client.emit('getPlayerSummaries', [], (error: Json) => {
      resolve(error)
    })
    return (await promise) === null ? true : null
  })
  await stage.settle(5500)
}

/** Lets the service log in to a local fake, which knows every player and some live matches. */
export const seedSteam = (fakes: Fakes, owner: string): void => {
  const { recorder, steamNetwork, upstreams } = fakes
  recorder.own(owner, [STEAM_SESSION, SERVER_ID, LATE_SERVER_ID])
  upstreams.steamDirectory = steamNetwork.directory
  steamNetwork.answers.set('CMsgClientToGCGetProfileCard', ({ account_id }) => ({
    account_id,
    badge_points: 5,
    leaderboard_rank: Number(account_id) % 2 === 0 ? 0 : 321,
    lifetime_games: 1234,
    rank_tier: 64,
  }))
  steamNetwork.answers.set('CMsgClientToGCMatchesMinimalRequest', ({ match_ids }) => {
    const players = [
      { account_id: 5, assists: 3, deaths: 2, hero_id: 74, kills: 1, team_number: 1 },
    ]
    const scores = { dire_score: 30, game_mode: 22, lobby_type: 7, radiant_score: 20 }
    const [matchId] = Array.isArray(match_ids) ? match_ids : []
    const match = {
      ...scores,
      duration: 1800,
      match_id: matchId,
      match_outcome: 2,
      players,
      start_time: 1,
    }
    return { last_match: true, matches: [match] }
  })
  steamNetwork.answers.set('CMsgClientToGCFindTopSourceTVGames', ({ start_game }) => {
    const start = Number(start_game)
    const games = Array.from({ length: 10 }, (_, index) => {
      const id = start + index
      const players = Array.from({ length: 10 }, (_player, slot) => ({
        account_id: 100 * id + slot,
        hero_id: slot + 1,
      }))
      // Neighboring pages repeat a game, because the list moves while it is read.
      const lobby = String(26_000_000_000_000_000n + BigInt(id - (index === 0 && id > 0 ? 1 : 0)))
      const game = {
        average_mmr: 8000 + id,
        game_mode: 22,
        lobby_id: lobby,
        lobby_type: 7,
        players,
      }
      const server = String(90_200_000_000_000_000n + BigInt(id))
      return {
        ...game,
        match_id: String(8_200_000_000 + id),
        server_steam_id: server,
        spectators: id,
      }
    })
    const page = { game_list: games, game_list_index: 0, hero_id: 0, league_id: 0, num_games: 10 }
    return { ...page, search_key: '', specific_games: false, start_game: start }
  })
}

const realtimeGame = (withHeroes: boolean): Json => ({
  match: { game_mode: 22, lobby_type: 7, match_id: '0', server_steam_id: '0' },
  teams: [0, 1].map((team) => ({
    players: [4, 3, 2, 1, 0].map((slot) => ({
      accountid: 700 + 5 * team + slot,
      heroid: withHeroes ? 1 + 5 * team + slot : 0,
      kill_count: slot,
      name: `Player ${slot}`,
      playerid: 5 * team + slot,
      team_slot: slot,
    })),
  })),
})

const connected = (
  name: string,
  run: (stage: Stage, client: Client) => Promise<void>,
  more: Partial<Scenario> = {}
): Scenario => ({
  alone: true,
  name,
  run: async (stage) => {
    const client = await connectDota(stage)
    await waitForSteam(stage, client)
    await run(stage, client)
  },
  seed: seedSteam,
  ...more,
})

const withSteam: Scenario[] = [
  connected(
    'profile cards',
    async (stage, client) => {
      await stage.step('one', async () => {
        await ask(stage, client, 'getCard', 11)
        await ask(stage, client, 'getCard', 11)
        await Promise.all([ask(stage, client, 'getCard', 12), ask(stage, client, 'getCard', 12)])
      })
      await stage.step('several', async () => {
        await ask(stage, client, 'getCards', [11, 13, 14, 15, 0], false)
        await ask(stage, client, 'getCards', [13, 14], false)
      })
      await stage.step('forced', async () => {
        await ask(stage, client, 'getCards', [13, 14], true)
      })
      await stage.step('coordinator does not answer', async () => {
        stage.fakes.steamNetwork.answers.delete('CMsgClientToGCGetProfileCard')
        await ask(stage, client, 'getCard', 99)
      })
    },
    {
      prepare: async ({ mongo }) => {
        const card = { leaderboard_rank: 0, lifetime_games: 10, rank_tier: 35 }
        await mongo?.collection('cards').insertMany([
          { ...card, account_id: 14, createdAt: new Date() },
          { ...card, account_id: 15, createdAt: new Date(Date.now() - 86_400_000) },
        ])
      },
    }
  ),
  connected('player summaries', async (stage, client) => {
    await stage.step('first', async () => {
      await ask(stage, client, 'getPlayerSummaries', [21, 22, 22, 0, -1, 1.5])
    })
    await stage.step('from memory', async () => {
      await ask(stage, client, 'getPlayerSummaries', [22, 21])
      await ask(stage, client, 'getPlayerSummaries', [21, 23])
    })
  }),
  connected('matches', async (stage, client) => {
    const { realtimeStats } = stage.fakes.upstreams
    realtimeStats.set(SERVER_ID, [{ body: realtimeGame(true), status: 200 }])
    realtimeStats.set(LATE_SERVER_ID, [
      { status: 400 },
      { body: realtimeGame(false), status: 200 },
      { body: realtimeGame(true), status: 200 },
    ])
    await stage.step('result', async () => {
      await ask(stage, client, 'getMatchMinimalDetails', { match_id: 8_123_456_789 })
    })
    await stage.step('live numbers', async () => {
      const request = { match_id: '8123', steam_server_id: SERVER_ID, token: 'user' }
      await Promise.all([
        ask(stage, client, 'getRealTimeStats', request),
        ask(stage, client, 'getRealTimeStats', request),
      ])
      await ask(stage, client, 'getRealTimeStats', request)
      await ask(stage, client, 'getRealTimeStats', { ...request, forceRefetchAll: true })
      await ask(stage, client, 'getRealTimeStats', { match_id: '1', steam_server_id: '' })
    })
    await stage.step(
      'heroes known later',
      async () => {
        const request = { match_id: '8124', steam_server_id: LATE_SERVER_ID, token: 'user' }
        await ask(stage, client, 'getRealTimeStats', { ...request, refetchCards: true })
      },
      { wait: 7000 }
    )
    await stage.step('server of a friend', async () => {
      stage.fakes.steamNetwork.answers.set('CMsgSpectateFriendGame', () => ({
        server_steamid: SERVER_ID,
        watch_live_result: 0,
      }))
      await ask(stage, client, 'getUserSteamServer', 11)
    })
  }),
  {
    alone: true,
    name: 'coordinator away',
    run: async (stage) => {
      const client = await connectDota(stage)
      const { entries } = stage.fakes.recorder
      await until('the login', () => (entries.some(({ name }) => name === 'log on') ? true : null))
      await stage.step(
        'logged in to Steam only',
        async () => {
          await ask(stage, client, 'getCard', 41)
        },
        { isTimed: false, wait: 5000 }
      )
      await stage.step(
        'coordinator back',
        async () => {
          stage.fakes.steamNetwork.setCoordinator(true)
          await waitForSteam(stage, client)
          await ask(stage, client, 'getCard', 41)
        },
        { isTimed: false }
      )
    },
    seed: (fakes, owner) => {
      seedSteam(fakes, owner)
      fakes.steamNetwork.setCoordinator(false)
    },
  },
  connected('lost connection', async (stage, client) => {
    await stage.step(
      'closed by Steam',
      async () => {
        stage.fakes.steamNetwork.disconnect()
        await stage.settle(200)
        await ask(stage, client, 'getCard', 31)
      },
      { wait: 8000 }
    )
    await stage.step('back', async () => {
      await waitForSteam(stage, client)
      await ask(stage, client, 'getCard', 31)
    })
  }),
]

const scenarios: Scenario[] = [
  ...withSteam,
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

const snapshot: Snapshot = async ({ mongo }) => {
  const read = async (name: string): Promise<Json[]> => {
    const rows = await mongo?.collection(name).find().toArray()
    // Every row has a random ID, and the order in which they were written says little.
    const texts = (rows ?? []).map((row) => {
      const kept = Object.entries(row).filter(([column]) => column !== '_id')
      return JSON.stringify(Object.fromEntries(kept))
    })
    return texts.toSorted().map((text) => z.json().parse(JSON.parse(text)))
  }
  return {
    cards: await read('cards'),
    games: await read('delayedGames'),
  }
}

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
  snapshot,
}
