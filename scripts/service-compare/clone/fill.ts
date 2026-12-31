// Puts the Redis and MongoDB data of the clone into fresh containers.
import { createRequire } from 'node:module'

import { z } from 'zod'

import type { Db } from '../library-types.js'
import type { createRedis } from '../packages.js'
import { readLines } from './data.js'

export type Redis = ReturnType<typeof createRedis>

const ISO = /\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z/gu
const MILLISECONDS = /(?<!\d)1[78]\d{11}(?!\d)/gu

/** Moves every time in a text, so that what was a minute ago then is a minute ago now. */
const shiftText = (text: string, by: number): string =>
  text
    .replaceAll(ISO, (time) => new Date(Date.parse(time) + by).toISOString())
    .replaceAll(MILLISECONDS, (time) => String(Number(time) + by))

/** Name, type, milliseconds to live and value of a key. A sorted set is a list with scores. */
const keySchema = z.tuple([
  z.string(),
  z.enum(['string', 'ReJSON-RL', 'zset']),
  z.number(),
  z.union([z.string(), z.array(z.string())]),
])

export const fillRedis = async (redis: Redis, shift: number): Promise<void> => {
  const commands: string[][] = []
  for await (const line of readLines('snap/redis.jsonl.zst')) {
    // The first line only says when the snapshot was taken.
    const entry = keySchema.safeParse(JSON.parse(line)).data
    if (entry !== undefined) {
      const [key, type, ttl, value] = entry
      const [first, ...rest] = [value].flat().map((text) => shiftText(text, shift))
      if (type === 'zset') {
        const pairs = [first, ...rest]
        const flipped = pairs.map((_, index) => pairs[index % 2 === 0 ? index + 1 : index - 1])
        commands.push(['ZADD', key, ...flipped])
      } else {
        commands.push(type === 'string' ? ['SET', key, first] : ['JSON.SET', key, '$', first])
      }
      if (ttl > 0) {
        commands.push(['PEXPIRE', key, String(ttl)])
      }
    }
  }
  // One connection keeps them in order.
  await Promise.all(commands.map(async (command) => await redis.sendCommand(command)))
}

const load = createRequire(new URL('../../../packages/dota/package.json', import.meta.url))
// EJSON also holds the types that only MongoDB has.
const { BSON } = z
  .object({ BSON: z.object({ EJSON: z.custom<{ parse: (text: string) => object }>() }) })
  .parse({ ...load('mongodb') })
const lineSchema = z.object({ c: z.string(), doc: z.unknown() })
const documentSchema = z.looseObject({ createdAt: z.date().optional() })

const COLLECTIONS = new Set(['delayedGames', 'gameModes', 'heroes', 'medals', 'notablePlayers'])

export const fillMongo = async (mongo: Db, shift: number): Promise<void> => {
  const collections = new Map<string, object[]>()
  for await (const line of readLines('snap/mongo.jsonl.zst')) {
    const { c: name, doc: exported } = lineSchema.parse(BSON.EJSON.parse(line))
    if (COLLECTIONS.has(name)) {
      const doc = documentSchema.parse(exported)
      const { createdAt } = doc
      const list = collections.get(name) ?? []
      const moved = createdAt && { createdAt: new Date(createdAt.getTime() + shift) }
      list.push({ ...doc, ...moved })
      collections.set(name, list)
    }
  }
  await Promise.all(
    [...collections].map(async ([name, documents]) => {
      await mongo.collection(name).insertMany(documents)
    })
  )
  // As in production.
  await mongo
    .collection('cards')
    .createIndexes([{ expireAfterSeconds: 3600, key: { createdAt: -1 } }, { key: { id: 1 } }])
  await mongo
    .collection('delayedGames')
    .createIndexes([{ key: { 'match.match_id': 1 } }, { key: { 'teams.players.accountid': 1 } }])
  await mongo
    .collection('notablePlayers')
    .createIndexes([{ key: { account_id: 1 } }, { key: { channel: 1 } }])
  await mongo
    .collection('commandstats')
    .createIndexes([{ key: { channel: 1, command: 1, date: 1 } }])
}
