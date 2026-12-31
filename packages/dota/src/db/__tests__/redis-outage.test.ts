// A dropped Redis connection used to be an uncaught exception, which exits dota. These tests
// run the real client and packet handlers against an in-process Redis that can go away.
// Supabase is replaced at the HTTP level and Twitch at its API client.
import { setTimeout as sleep } from 'node:timers/promises'
import { setFlagsFromString } from 'node:v8'
import { runInNewContext } from 'node:vm'

import { logger } from '@dotabod/shared-utils'
import { HelixPrediction } from '@twurple/api'
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { z } from 'zod'

import {
  createPacketStub,
  createSocketClientStub,
  createTwitchAccountStub,
  initTestI18n,
  PRO_SUB,
} from '../../__tests__/shared-mocks'
import { FakeRedisServer } from './fake-redis-server'

const HOST = `127.0.${1 + (process.pid % 200)}.${2 + (Math.floor(process.pid / 200) % 200)}`
vi.stubEnv('HOST_REDIS', HOST)
vi.stubEnv('DEEPL_KEY', 'unused')
// Read while shared-utils loads, which is before the lines above run.
vi.hoisted(() => {
  process.env.TWITCH_CLIENT_ID = 'test'
  process.env.TWITCH_CLIENT_SECRET = 'test'
})

const matchSchema = z.object({
  matchId: z.string(),
  predictionId: z.string().nullable(),
  userId: z.string(),
  won: z.boolean().nullable().default(null),
})
const matchUpdateSchema = z.object({ won: z.boolean().optional() })

const matches: z.infer<typeof matchSchema>[] = []
const predictions: string[] = []
const resolutions: string[] = []
const mmrWrites: string[] = []

const answerMatches = async function answerMatches(request: Request, query: URLSearchParams) {
  if (request.method === 'POST') {
    matches.push(matchSchema.parse(await request.json()))
    return new Response(null, { status: 201 })
  }
  const rows = matches.filter(
    (row) =>
      query.get('matchId') === `eq.${row.matchId}` &&
      query.get('userId') === `eq.${row.userId}` &&
      (query.get('won') !== 'is.null' || row.won === null)
  )
  if (request.method === 'PATCH') {
    const { won } = matchUpdateSchema.parse(await request.json())
    for (const row of rows) {
      row.won = won ?? row.won
    }
    return new Response(null, { status: 204 })
  }
  const found = rows.map((row) => ({ ...row, id: `row-${row.matchId}`, myTeam: 'radiant' }))
  if (request.headers.get('accept')?.includes('pgrst.object') !== true) {
    return Response.json(found)
  }
  return found.length === 1
    ? Response.json(found[0])
    : Response.json({ message: 'no rows' }, { status: 406 })
}

vi.stubGlobal('fetch', async (input: string | URL | Request, init?: RequestInit) => {
  const request = new Request(input, init)
  const { pathname, searchParams } = new URL(request.url)
  if (pathname.endsWith('/matches')) {
    return await answerMatches(request, searchParams)
  }
  if (pathname.endsWith('/steam_accounts') && request.method === 'PATCH') {
    const body = await request.text()
    if (body.includes('"mmr"')) {
      mmrWrites.push(body)
    }
  }
  return Response.json([])
})

await initTestI18n()
const { getAuthProvider, getTwitchAPI } = await import('@dotabod/shared-utils')
const { redisClient } = await import('../redis-instance')
const { steamSocket, twitchChat, twitchEvents } = await import('../../steam/ws')
const { chatClient } = await import('../../twitch/chat-client')
const { delayedQueue } = await import('../../dota/lib/delayed-queue')
const { server } = await import('../../dota/server')
server.setServer({
  io: { fetchSockets: async () => await Promise.resolve([]), to: () => ({ emit: () => {} }) },
})
await import('../../dota/gsi-handler')
await import('../../dota/events/gsi-event-loader')
const { createGSIHandler } = await import('../../dota/gsi-handler-factory')
const { gsiHandlers } = await import('../../dota/lib/consts')
const { processLivePacket } = await import('../../dota/global-event-emitter')
const { clearCacheForUser } = await import('../../dota/clear-cache-for-user')

const redis = new FakeRedisServer(HOST)
const response = { destroyed: false, end: () => {}, headersSent: false, writeHead: () => {} }
const tasks = new Map<string, () => void | Promise<void>>()
let taskCount = 0
const logError = vi.spyOn(logger, 'error').mockReturnValue(logger)
const chat = vi.spyOn(chatClient, 'say').mockReturnValue()
const chatLines = (text: string) => chat.mock.calls.filter(([, line]) => line.includes(text))

getAuthProvider().addUser('setup', {
  accessToken: 'access',
  expiresIn: 86_400,
  obtainmentTimestamp: Date.now(),
  refreshToken: 'refresh',
  scope: [],
})
const twitch = await getTwitchAPI('setup')

const outcome = (id: string) => ({
  channel_points: 0,
  color: 'BLUE' as const,
  id,
  title: id,
  top_predictors: null,
  users: 1,
})
const latestPrediction = () =>
  new HelixPrediction({
    broadcaster_id: '1',
    broadcaster_login: 'streamer',
    broadcaster_name: 'streamer',
    created_at: '',
    ended_at: '',
    id: predictions.at(-1) ?? '',
    locked_at: '',
    outcomes: [outcome('won'), outcome('lost')],
    prediction_window: 240,
    status: 'ACTIVE',
    title: 'Will we win?',
    winning_outcome_id: null,
  })

const addStreamer = function addStreamer(token: string, mmr = 3000) {
  const steam32Id = 1000 + gsiHandlers.size
  const channel = `channel-${token}`
  getAuthProvider().addUser(channel, {
    accessToken: 'access',
    expiresIn: 86_400,
    obtainmentTimestamp: Date.now(),
    refreshToken: 'refresh',
    scope: ['channel:manage:predictions', 'channel:manage:broadcast'],
  })
  const handler = createGSIHandler(
    createSocketClientStub({
      Account: createTwitchAccountStub({ providerAccountId: channel }),
      SteamAccount: [{ leaderboard_rank: null, mmr, name: token, steam32Id }],
      mmr,
      name: token,
      steam32Id,
      stream_online: true,
      subscription: PRO_SUB,
      token,
    })
  )
  gsiHandlers.set(token, handler)
  return handler
}

const PLAYING = { game_state: 'DOTA_GAMERULES_STATE_GAME_IN_PROGRESS', win_team: 'none' }
const MENU = { game_state: '', win_team: 'none' }
const WON = { game_state: 'DOTA_GAMERULES_STATE_POST_GAME', win_team: 'radiant' }

let clock = 100
const send = function send(token: string, matchid: string, map = PLAYING, previously = {}) {
  clock += 1
  const packet = Object.assign(
    createPacketStub({
      hero: { alive: true, id: 1, name: 'npc_dota_hero_antimage' },
      items: { teleport0: { name: 'item_tpscroll', purchaser: 3 } },
      map: {
        clock_time: clock,
        customgamename: '',
        dire_score: 4,
        game_time: clock + 90,
        matchid,
        radiant_score: 3,
        ...map,
      },
      player: { activity: 'playing', kill_list: {}, team_name: 'radiant' },
      previously,
    }),
    { auth: { token } }
  )
  const client = gsiHandlers.get(token)?.client
  if (client !== undefined) {
    client.gsi = packet
  }
  void processLivePacket(packet, response)
}

const repeat = async function repeat(times: number, gapMs: number, action: () => void) {
  action()
  await sleep(gapMs)
  if (times > 1) {
    await repeat(times - 1, gapMs, action)
  }
}

const runTasks = async function runTasks() {
  const due = [...tasks.values()]
  tasks.clear()
  await Promise.all(
    due.map(async (task) => {
      await task()
    })
  )
  await sleep(50)
}

// Enough packets for a bet to be opened, with the stream delay skipped.
const play = async function play(token: string, matchid: string, map = PLAYING) {
  await repeat(5, 10, () => {
    send(token, matchid, map)
  })
  await runTasks()
}

const win = async function win(token: string, matchid: string) {
  send(token, matchid, WON, { map: PLAYING })
  await sleep(50)
}

const redisDown = async function redisDown() {
  await redis.stop()
  await vi.waitFor(() => {
    expect(redisClient.client.isReady).toBeFalsy()
  })
}

const redisUp = async function redisUp() {
  await redis.start()
  await vi.waitFor(
    () => {
      expect(redisClient.client.isReady && redisClient.subscriber.isReady).toBeTruthy()
    },
    { timeout: 5000 }
  )
}

const heapMiB = function heapMiB() {
  runInNewContext('gc()')
  return process.memoryUsage().heapUsed / 1024 / 1024
}

// Vitest fails the run if a rejection or an exception escapes from any of these.
describe('redis outage', () => {
  beforeAll(async () => {
    setFlagsFromString('--expose_gc')
    for (const socket of [steamSocket, twitchChat, twitchEvents]) {
      socket.disconnect()
    }
    vi.spyOn(twitch.streams, 'createStreamMarker').mockRejectedValue(new Error('offline'))
    vi.spyOn(twitch.predictions, 'createPrediction').mockImplementation(async () => {
      predictions.push(`prediction-${predictions.length + 1}`)
      return await Promise.resolve(latestPrediction())
    })
    vi.spyOn(twitch.predictions, 'getPredictions').mockImplementation(
      async () => await Promise.resolve({ data: [latestPrediction()] })
    )
    vi.spyOn(twitch.predictions, 'resolvePrediction').mockImplementation(
      async (_channel, id, outcomeId) => {
        resolutions.push(`${id} ${outcomeId}`)
        return await Promise.resolve(latestPrediction())
      }
    )
    vi.spyOn(delayedQueue, 'addTask').mockImplementation((_delay, task, payload) => {
      taskCount += 1
      const id = `task-${taskCount}`
      tasks.set(id, async () => {
        await task(payload)
      })
      return id
    })
    vi.spyOn(delayedQueue, 'removeTask').mockImplementation((id) => tasks.delete(id))
    await redis.start()
    await redisClient.connectClient()
    await redisClient.connectSubscriber()
  })

  beforeEach(() => {
    redis.reject = null
    redis.data.clear()
    gsiHandlers.clear()
    tasks.clear()
    logError.mockClear()
    chat.mockClear()
    for (const list of [matches, predictions, resolutions, mmrWrites]) {
      list.length = 0
    }
  })

  afterAll(async () => {
    await redisClient.client.disconnect()
    await redisClient.subscriber.disconnect()
    await redis.stop()
  })

  it('reconnects after a dropped connection and resumes subscriptions', async () => {
    const received: string[] = []
    await redisClient.subscriber.subscribe('news', (message) => {
      received.push(message)
    })
    const { connections } = redis

    redis.drop()
    await vi.waitFor(() => {
      expect(redis.connections).toBe(connections + 2)
      expect(redisClient.client.isReady && redisClient.subscriber.isReady).toBeTruthy()
    })
    redis.publish('news', 'after the drop')

    await vi.waitFor(() => {
      expect(received).toStrictEqual(['after the drop'])
    })
    expect(logError.mock.calls.map(([message]) => message)).toStrictEqual([
      'Redis connection lost',
      'Redis connection lost',
    ])
  })

  it('keeps memory and logging bounded for a minute of packets', async () => {
    const tokens = Array.from({ length: 145 }, (_, index) => `user-${index}`)
    for (const token of tokens) {
      addStreamer(token)
    }
    const sendAll = () => {
      for (const token of tokens) {
        send(token, '8000000')
      }
    }
    await repeat(20, 5, sendAll)
    await redisDown()
    await repeat(5, 5, sendAll)
    logError.mockClear()
    const before = heapMiB()

    await repeat(60, 5, sendAll)

    expect(heapMiB() - before).toBeLessThan(10)
    expect(logError.mock.calls.length).toBeLessThan(5)
    await redisUp()
  }, 60_000)

  it('opens one bet, after the outage, for a match that starts during it', async () => {
    addStreamer('starter')
    await redisDown()
    await play('starter', '101')
    expect(predictions).toHaveLength(0)

    await redisUp()
    await play('starter', '101')
    await play('starter', '101')

    expect(predictions).toHaveLength(1)
    expect(matches).toMatchObject([{ matchId: '101', won: null }])
    expect(chatLines('Match data found')).toHaveLength(1)
  })

  it('announces each match once when two games of a streamer take turns', async () => {
    addStreamer('double')
    await play('double', '111')
    await play('double', '112')
    await play('double', '111')
    await play('double', '112')

    expect(chatLines('Match data found')).toHaveLength(2)
  })

  it('does not treat a running match as new', async () => {
    addStreamer('runner')
    await play('runner', '102')

    await redisDown()
    await play('runner', '102')
    await redisUp()
    await play('runner', '102')

    expect(predictions).toHaveLength(1)
    expect(resolutions).toHaveLength(0)
    expect(matches).toMatchObject([{ matchId: '102', won: null }])
  })

  it('resolves a match that ended during the outage once Redis returns', async () => {
    addStreamer('finisher')
    await play('finisher', '103')
    await redisDown()
    await win('finisher', '103')
    await play('finisher', '103', WON)
    expect(matches).toMatchObject([{ matchId: '103', won: null }])

    await redisUp()
    await play('finisher', '103', WON)
    await play('finisher', '103', WON)

    expect(matches).toMatchObject([{ matchId: '103', won: true }])
    expect(resolutions).toStrictEqual(['prediction-1 won'])
    expect(mmrWrites).toHaveLength(1)
  })

  it('closes a match that was left for the menu during the outage', async () => {
    addStreamer('leaver')
    await play('leaver', '108')
    // The Twitch extension already has the empty state, so nothing is sent to it.
    redis.data.set('leaver:lastMessage', 'null')
    const ask = vi.spyOn(steamSocket, 'emit')
    await redisDown()
    await play('leaver', '', MENU)
    expect(ask).not.toHaveBeenCalled()

    // A restarted Redis accepts connections before it can answer.
    redis.reject = /leaver/u
    await redisUp()
    await play('leaver', '', MENU)
    expect(ask).not.toHaveBeenCalled()

    redis.reject = null
    await play('leaver', '', MENU)

    // Without a winner in the packet the result comes from the game coordinator.
    expect(ask.mock.calls.map(([event]) => event)).toStrictEqual(['getMatchMinimalDetails'])
  })

  it('does not close a match again when its cleanup failed', async () => {
    addStreamer('cleanup')
    await play('cleanup', '104')
    await win('cleanup', '104')
    await redisDown()
    await runTasks()
    // The overlay reconnects, which sends the block state again.
    const handler = gsiHandlers.get('cleanup')
    if (handler !== undefined) {
      handler.blockCache = 'playing'
    }
    await redisUp()
    await play('cleanup', '104', WON)

    expect(resolutions).toStrictEqual(['prediction-1 won'])
    expect(mmrWrites).toHaveLength(1)
  })

  it('does not give a missed match the result of the next one', async () => {
    addStreamer('misser')
    await play('misser', '105')
    await redisDown()
    await play('misser', '106')
    await redisUp()

    // The first packet after the outage ends the next match.
    await win('misser', '106')
    await runTasks()

    // Left for the periodic check against Valve.
    expect(matches).toMatchObject([{ matchId: '105', won: null }])
    expect(resolutions).toHaveLength(0)
    expect(mmrWrites).toHaveLength(0)
  })

  it('contains rejected commands in work that nothing awaits', async () => {
    const handler = addStreamer('rejected', 9000)
    // Skips the leaderboard lookup, which waits 10 seconds for Steam.
    handler.client.steam32Id = null
    await play('rejected', '107')
    redis.reject = /treadtoggle|pendingManualResolution/u

    // Leaving early at high MMR asks mods for the result.
    await handler.closeBets(null)
    await vi.waitFor(() => {
      expect(chatLines('!won').length + tasks.size).toBeGreaterThan(0)
    })
    await handler.closeBets('radiant')
    await runTasks()

    expect(chatLines('!won')).toHaveLength(1)
    expect(matches).toMatchObject([{ matchId: '107', won: true }])
  })

  it('still removes a cleared user', async () => {
    const { client } = addStreamer('cleared')
    await redisDown()
    await clearCacheForUser(client)
    expect(gsiHandlers.has('cleared')).toBeFalsy()
    await redisUp()
  })
})
