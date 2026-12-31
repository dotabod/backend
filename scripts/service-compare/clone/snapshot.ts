// Runs inside the dota container of production and only reads: snapshot.ts redis | mongo | dump
import { createRequire } from 'node:module'
import { Readable } from 'node:stream'
import { pipeline } from 'node:stream/promises'

import { z } from 'zod'

import type { Db, MongoClient as MongoClientType } from '../library-types.js'
import type { createRedis } from '../packages.js'

const load = createRequire('/app/package.json')
const { createClient } = z
  .object({ createClient: z.custom<typeof createRedis>() })
  .parse({ ...load('redis') })
interface Extended {
  stringify: (value: { c: string; doc: object }, options: { relaxed: boolean }) => string
}
const { BSON, MongoClient } = z
  .object({
    BSON: z.object({ EJSON: z.custom<Extended>() }),
    MongoClient: z.custom<typeof MongoClientType>(),
  })
  .parse({ ...load('mongodb') })

const { HOST_REDIS = '', MONGO_URL = '' } = process.env
const COLLECTIONS = new Map([
  ['dump', ['dump']],
  ['mongo', ['medals', 'heroes', 'gameModes', 'notablePlayers', 'delayedGames']],
])
/** How to read the types of keys that dota uses. */
const COMMANDS = new Map([
  ['ReJSON-RL', (key: string) => ['JSON.GET', key]],
  ['string', (key: string) => ['GET', key]],
  ['zset', (key: string) => ['ZRANGE', key, '0', '-1', 'WITHSCORES']],
])

const readRedis = async function* readRedis(): AsyncGenerator<string> {
  const redis = createClient({ url: `redis://${HOST_REDIS}:6379` })
  await redis.connect()
  const read = async (key: string): Promise<string> => {
    const type = await redis.type(key)
    const command = COMMANDS.get(type)
    if (command === undefined) {
      return ''
    }
    const [ttl, value] = await Promise.all([
      redis.pTTL(key),
      redis.sendCommand<string | string[]>(command(key)),
    ])
    return `${JSON.stringify([key, type, ttl, value])}\n`
  }
  for await (const key of redis.scanIterator({ COUNT: 500 })) {
    yield await read(key)
  }
  await redis.disconnect()
}

const readCollection = async function* readCollection(
  mongo: Db,
  name: string
): AsyncGenerator<string> {
  for await (const doc of mongo.collection(name).find()) {
    yield `${BSON.EJSON.stringify({ c: name, doc }, { relaxed: false })}\n`
  }
}

const readMongo = async function* readMongo(names: string[]): AsyncGenerator<string> {
  const client = await MongoClient.connect(MONGO_URL)
  for (const name of names) {
    yield* readCollection(client.db(), name)
  }
  await client.close()
}

const names = COLLECTIONS.get(process.argv[2])
const lines = names === undefined ? readRedis() : readMongo(names)
await pipeline(Readable.from(lines), process.stdout, { end: false })
