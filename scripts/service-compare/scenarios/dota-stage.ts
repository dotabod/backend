import { setTimeout as sleep } from 'node:timers/promises'

import { z } from 'zod'

import type { Fakes } from '../fakes/index.js'
import { Game } from '../game.js'
import { asText } from '../json.js'
import type { Json, Row } from '../json.js'
import type { Socket } from '../library-types.js'
import type { Snapshot, Stage } from '../stage.js'
import type { World } from '../world.js'
import { ago, channelOf, seedChannel } from './accounts.js'

export const PORT = 5120
const HOUR_MS = 3_600_000
/** Chat messages about the game wait seven seconds, and the queue looks once a second. */
export const SPOKEN = { wait: 8500 }

/** Numbers that belong to the channel of a scenario. */
export const numbersOf = (owner: string) => {
  const id = Number(channelOf(owner).id)
  return {
    /** The other nine players in the match, after the streamer. */
    accounts: Array.from({ length: 10 }, (_, slot) =>
      slot === 0 ? 1_000_000 + id : id * 100 + slot
    ),
    chatter: `9${id}`,
    matchId: String(8_000_000_000 + id),
    steam32: 1_000_000 + id,
  }
}

/** Runs actions one after the other. */
export const inTurn = async <T>(acts: (() => Promise<T>)[]): Promise<void> => {
  const [act, ...rest] = acts
  if (act !== undefined) {
    await act()
    await inTurn(rest)
  }
}

export const seedStreamer = (
  fakes: Fakes,
  owner: string,
  {
    mmr = 4000,
    settings = {},
    tier = 'PRO',
    user = {},
  }: {
    /** Null for a streamer without a Steam account. */
    mmr?: number | null
    settings?: Row
    tier?: string
    user?: Row
  } = {}
): void => {
  const { id, userId } = seedChannel(fakes, owner, {
    user: { stream_online: true, stream_start_date: ago(HOUR_MS), ...user },
  })
  const { accounts, chatter, matchId, steam32 } = numbersOf(owner)
  fakes.recorder.own(owner, [matchId, id, chatter, ...accounts.map(String)])
  if (mmr !== null) {
    const account = { leaderboard_rank: null, mmr, name: 'Main', steam32Id: steam32, userId }
    fakes.database.seed('steam_accounts', account)
  }
  if (tier !== 'FREE') {
    fakes.database.seed('subscriptions', { tier, userId })
  }
  for (const [key, value] of Object.entries(settings)) {
    fakes.database.seed('settings', { key, userId, value })
  }
}

export const startGame = (owner: string): Game => {
  const { matchId, steam32 } = numbersOf(owner)
  return new Game({ matchId, steam32, token: channelOf(owner).userId })
}

/** Real clients leave far more time than this between packets. */
const PACKET_GAP_MS = 150

export const post = async (
  stage: Stage,
  packet: Json,
  headers: Record<string, string> = {}
): Promise<void> => {
  await stage.request('/', {
    body: JSON.stringify(packet),
    headers: { 'Content-Type': 'application/json', ...headers },
    method: 'POST',
  })
  await sleep(PACKET_GAP_MS)
}

/** Connects an overlay and waits for everything it gets at the start. */
export const connectOverlay = async (stage: Stage): Promise<Socket> => {
  const auth = { token: channelOf(stage.owner).userId }
  const overlay = await stage.connect('overlay', PORT, { auth })
  await stage.settle()
  return overlay
}

/** Changes the rows that belong to the streamer, as the dashboard would. */
export const change = ({ fakes, owner }: Stage, table: string, values: Row, key?: string): void => {
  const { userId } = channelOf(owner)
  for (const row of fakes.database.rows(table)) {
    const isOwn = (table === 'users' ? row.id : row.userId) === userId
    if (isOwn && (key === undefined || row.key === key)) {
      fakes.database.update(table, row, values)
    }
  }
}

type Role = 'admin' | 'broadcaster' | 'mod' | 'subscriber' | 'viewer'

/** Writes in the chat of the scenario. */
const speak = ({ fakes, owner }: Stage, text: string, role: Role = 'admin'): void => {
  const { id, name } = channelOf(owner)
  const { chatter } = numbersOf(owner)
  const messageId = `message-${id}-${text}`
  fakes.chat.emit('msg', name, role === 'admin' ? 'boss' : role, text, {
    channelId: id,
    commandMessageId: messageId,
    messageId,
    userInfo: {
      isBroadcaster: role === 'broadcaster',
      isMod: role === 'mod',
      isSubscriber: role === 'subscriber',
      userId: chatter,
    },
  })
}

export const say = async (stage: Stage, text: string, role: Role = 'admin'): Promise<void> => {
  await stage.step(`${text} from ${role}`, () => {
    speak(stage, text, role)
  })
}

const readKey = async (redis: NonNullable<World['redis']>, key: string): Promise<Json> => {
  const type = await redis.type(key)
  if (type === 'string') {
    return await redis.get(key)
  }
  if (type === 'ReJSON-RL') {
    return z.json().parse(JSON.parse(asText(await redis.sendCommand(['JSON.GET', key]))))
  }
  return type
}

export const snapshot: Snapshot = async ({ mongo, redis }, owner) => {
  if (redis?.isReady !== true) {
    return {}
  }
  const { id, userId } = channelOf(owner)
  const steam32 = String(numbersOf(owner).steam32)
  const keys = await redis.keys('*')
  const own = keys.filter((key) =>
    key.split(':').some((part) => part === userId || part === steam32)
  )
  const values = await Promise.all(
    own.toSorted().map(async (key): Promise<[string, Json]> => {
      const expires = (await redis.ttl(key)) > 0
      return [key, { expires, value: await readKey(redis, key) }]
    })
  )
  const players = await mongo
    ?.collection('notablePlayers')
    .find({ channel: id })
    .project({ _id: 0, account_id: 1, addedBy: 1, name: 1 })
    .toArray()
  return { ...Object.fromEntries(values), notablePlayers: z.json().parse(players ?? []) }
}
