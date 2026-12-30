// Plays many Dota clients in a thread of its own, so that neither they nor the fakes wait for
// each other.
import { once } from 'node:events'
import { createConnection } from 'node:net'
import type { Socket } from 'node:net'
import { parentPort, workerData } from 'node:worker_threads'

import { z } from 'zod'

import { EMPTY, Game, item, STATE } from '../game.js'
import type { Row } from '../json.js'
import type { Work } from './load.js'

const PACKETS_PER_CLIENT = 24

const playerSchema = z.object({ matchId: z.string(), steam32: z.number(), token: z.string() })
export const clientsSchema = z.object({
  host: z.string(),
  invalid: z.array(playerSchema),
  live: z.array(playerSchema),
  offline: z.array(playerSchema),
  port: z.number(),
})
export const orderSchema = z.object({
  /** Posts per second of each kind, or null to send live packets without a pause. */
  rates: z.object({ invalid: z.number(), live: z.number(), offline: z.number() }).nullable(),
  seconds: z.number(),
})
type Player = z.infer<typeof playerSchema>

const { host, invalid, live, offline, port } = clientsSchema.parse(workerData)

/** One connection that sends a request, waits for the reply and only then sends the next. */
class Client {
  private finish: (() => void) | null = null
  private readonly expected: string
  private next = 0
  private readonly requests: Buffer[]
  private socket: Socket

  /** `expected` is part of the reply that a service gives when it handled the packet. */
  constructor(requests: Buffer[], expected: string) {
    this.expected = expected
    this.requests = requests
    this.socket = this.open()
  }

  private open(): Socket {
    const socket = createConnection({ host, noDelay: true, port })
    let received = ''
    socket.on('data', (data) => {
      received += data.toString('latin1')
      const end = received.indexOf('\r\n\r\n')
      const length = Number(/content-length: (?<length>\d+)/iu.exec(received)?.groups?.length)
      if (end !== -1 && received.length >= end + 4 + length) {
        if (!received.includes(this.expected)) {
          throw new Error(`Expected ${this.expected} in the reply ${received}`)
        }
        received = ''
        const { finish } = this
        this.finish = null
        finish?.()
      }
    })
    // Servers close connections that were idle for some seconds. The next packet opens another.
    socket.on('error', () => {
      socket.destroy()
    })
    return socket
  }

  async connected(): Promise<void> {
    await once(this.socket, 'connect')
  }

  /** Sends the next packet, unless the reply to the last one is still on its way. */
  async send(): Promise<number | null> {
    if (this.finish !== null) {
      return null
    }
    const { promise, resolve } = Promise.withResolvers<null>()
    this.finish = () => {
      resolve(null)
    }
    const startedAt = performance.now()
    if (this.socket.destroyed || this.socket.readableEnded) {
      this.socket = this.open()
    }
    this.socket.write(this.requests[this.next])
    this.next = (this.next + 1) % this.requests.length
    await promise
    return performance.now() - startedAt
  }
}

const buildRequest = (packet: Row): Buffer => {
  const body = Buffer.from(JSON.stringify(packet))
  const head = `POST / HTTP/1.1\r\nHost: dota\r\nContent-Type: application/json\r\nContent-Length: ${body.length}\r\n\r\n`
  return Buffer.concat([Buffer.from(head), body])
}

/** A stretch of a match: the hero walks, farms, spends mana and sometimes kills. */
const playMatch = (player: Player): Buffer[] => {
  const game = new Game(player)
  const wearables = Object.fromEntries(
    Array.from({ length: 16 }, (_, index) => [`wearable${index}`, 5000 + index])
  )
  const items = {
    slot0: item('blink'),
    slot1: item('magic_wand', { charges: 9 }),
    slot2: item('boots'),
    slot3: item('ultimate_scepter'),
    slot4: EMPTY,
  }
  const start = { clock_time: 400, game_state: STATE.playing, game_time: 490 }
  game.enter({ items, map: start, wearables })
  return Array.from({ length: PACKETS_PER_CLIENT }, (_, index) => {
    const kills = Math.floor(index / 8)
    const hero = {
      health: 900 - index,
      mana: 600 - 7 * index,
      xpos: 100 * index,
      ypos: -50 * index,
    }
    const gold = { gold: 1200 + 13 * index, gold_reliable: 300, gold_unreliable: 900 + 13 * index }
    const stats = { commands_issued: 900 + 9 * index, gpm: 480 + index, xpm: 610 + index }
    const score = { kill_streak: kills, kills, last_hits: 60 + index }
    const map = { radiant_score: kills }
    return buildRequest(game.next({ hero, map, player: { ...gold, ...stats, ...score } }))
  })
}

const groups = {
  invalid: invalid.map((player) => new Client(playMatch(player), 'Invalid token')),
  live: live.map((player) => new Client(playMatch(player), '"status":"ok"')),
  offline: offline.map((player) => new Client(playMatch(player), 'Stream offline')),
}
const everyone = Object.values(groups).flat()

const work = async ({ rates, seconds }: z.infer<typeof orderSchema>): Promise<Work> => {
  const latencies: number[] = []
  let units = 0
  const until = performance.now() + seconds * 1000
  const send = async (client: Client, isMeasured: boolean): Promise<void> => {
    const latency = await client.send()
    // Replies to discarded packets are held back for three seconds on purpose.
    if (latency !== null) {
      units += 1
      if (isMeasured) {
        latencies.push(latency)
      }
    }
  }
  const repeat = async (client: Client): Promise<void> => {
    if (performance.now() < until) {
      await send(client, true)
      await repeat(client)
    }
  }
  if (rates === null) {
    await Promise.all(groups.live.map(repeat))
    return { latencies, units }
  }
  const timers = (['invalid', 'live', 'offline'] as const).flatMap((kind) => {
    const clients = groups[kind]
    const period = (1000 * clients.length) / rates[kind]
    return clients.map((client, index) => {
      const post = (): void => {
        void send(client, kind === 'live')
      }
      const first = setTimeout(
        () => {
          post()
          timers.push(setInterval(post, period))
        },
        (period * index) / clients.length
      )
      return first
    })
  })
  const { promise, resolve } = Promise.withResolvers<null>()
  setTimeout(resolve, seconds * 1000, null)
  await promise
  for (const timer of timers) {
    clearTimeout(timer)
  }
  return { latencies, units }
}

parentPort?.on('message', (message) => {
  const answer = async (): Promise<void> => {
    const result = await work(orderSchema.parse(message))
    parentPort?.postMessage(result, [])
  }
  void answer()
})
await Promise.all(
  everyone.map(async (client) => {
    await client.connected()
  })
)
const [sample] = live
const bytes = Math.round(
  playMatch(sample).reduce((sum, request) => sum + request.length, 0) / PACKETS_PER_CLIENT
)
parentPort?.postMessage({ bytes }, [])
