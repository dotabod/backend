import { once } from 'node:events'
import { Worker } from 'node:worker_threads'

import { z } from 'zod'

import type { Fakes } from '../fakes/index.js'
import { connectSocket } from '../packages.js'
import { ago, seedChannel } from '../scenarios/accounts.js'
import { PORT } from '../scenarios/dota-stage.js'
import { until } from '../world.js'
import type { World } from '../world.js'
import type { Load, Work } from './load.js'

// Production: about 4400 known users, 225 of them live, 320 sockets and 88 posts a second.
const KNOWN = 4400
const LIVE = 225
const SOCKETS = 320
const THREADS = 2
// The mix of posts is an estimate. Clients that are offline or have a bad token get their reply
// after three seconds, which limits how often they post.
const SHARES = { invalid: 0.09, live: 0.68, offline: 0.23 }
const CLIENTS = { invalid: 32, live: 120, offline: 80 }

const answerSchema = z.tuple([z.object({ latencies: z.array(z.number()), units: z.number() })])

const users = Array.from({ length: KNOWN }, (_, index) => {
  const owner = `load ${index}`
  return { matchId: String(8_100_000_000 + index), owner, steam32: 2_000_000 + index }
})

const seed = (fakes: Fakes): void => {
  for (const [index, { owner, steam32 }] of users.entries()) {
    const isLive = index < LIVE
    const user = { stream_online: isLive, stream_start_date: isLive ? ago(3_600_000) : null }
    const { userId } = seedChannel(fakes, owner, { user })
    const account = { leaderboard_rank: null, mmr: 3000 + (index % 3000), name: 'Main' }
    fakes.database.seed('steam_accounts', { ...account, steam32Id: steam32, userId })
    fakes.database.seed('subscriptions', { tier: 'PRO', userId })
    // Without a stream delay all bets are open before anything is measured.
    const settings = { chatter: true, minimapRight: index % 2 === 0, streamDelay: 0 }
    for (const [key, value] of Object.entries(settings)) {
      fakes.database.seed('settings', { key, userId, value })
    }
  }
}

const take = (from: number, count: number, thread: number, prefix = 'user-') =>
  users
    .slice(from, from + count)
    .filter((_, index) => index % THREADS === thread)
    .map(({ matchId, owner, steam32 }) => ({ matchId, steam32, token: `${prefix}${owner}` }))

const connect: Load['connect'] = async ({ address, host }: World) => {
  // A lookup by channel makes the service remember a user, as everyday use does over time.
  const waiting = users.map(({ owner }) => owner)
  const lookUp = async (): Promise<void> => {
    const owner = waiting.pop()
    if (owner !== undefined) {
      const id = 100_000 + 1 + users.findIndex((user) => user.owner === owner)
      const response = await fetch(`http://${address}/tooltips/${id}`)
      await response.arrayBuffer()
      await lookUp()
    }
  }
  await Promise.all(Array.from({ length: 16 }, lookUp))

  const sockets = users.slice(0, SOCKETS).map(({ owner }) =>
    connectSocket(`http://${host}:${PORT}`, {
      auth: { token: `user-${owner}` },
      forceNew: true,
      transports: ['websocket'],
    })
  )
  await until('the overlays to connect', () =>
    sockets.every(({ connected }) => connected) ? true : null
  )

  const workers = Array.from({ length: THREADS }, (_, thread) => {
    const clients = {
      host,
      invalid: take(0, CLIENTS.invalid, thread, 'nobody-'),
      live: take(0, CLIENTS.live, thread),
      offline: take(LIVE, CLIENTS.offline, thread),
      port: PORT,
    }
    const worker = new Worker(new URL('dota-worker.ts', import.meta.url), { workerData: clients })
    worker.on('error', (error) => {
      throw error
    })
    return worker
  })
  await Promise.all(
    workers.map(async (worker) => {
      await once(worker, 'message')
    })
  )

  const order = async (rate: number | null, seconds: number): Promise<Work> => {
    const each = (rate ?? 0) / THREADS
    const rates = {
      invalid: each * SHARES.invalid,
      live: each * SHARES.live,
      offline: each * SHARES.offline,
    }
    const results = await Promise.all(
      workers.map(async (worker) => {
        worker.postMessage({ rates: rate === null ? null : rates, seconds }, [])
        const [result] = answerSchema.parse(await once(worker, 'message'))
        return result
      })
    )
    return {
      latencies: results.flatMap(({ latencies }) => latencies),
      units: results.reduce((sum, { units }) => sum + units, 0),
    }
  }

  return {
    close: async () => {
      for (const socket of sockets) {
        socket.disconnect()
      }
      await Promise.all(workers.map(async (worker) => await worker.terminate()))
    },
    pace: order,
    saturate: async (seconds) => await order(null, seconds),
  }
}

export const dotaLoad: Load = { connect, rate: 88, seed, unit: 'GSI post' }
