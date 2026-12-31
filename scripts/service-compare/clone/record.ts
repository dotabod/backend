import { once } from 'node:events'
import { createWriteStream } from 'node:fs'

import { z } from 'zod'

import { asText, rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import type { Entry } from '../recorder.js'
import { DATA } from './data.js'
import type { Stack } from './stack.js'
import type { Streamers } from './streamers.js'

const DATABASE_TIME =
  /^(?<day>\d{4}-\d\d-\d\d)[T ](?<time>\d\d:\d\d:\d\d(?:\.\d+)?)(?:\+00(?::00)?)?$/u
/** Writes every time as the services do. Some columns have no zone and are in UTC. */
const withZone = (value: Json): Json => {
  const parts = DATABASE_TIME.exec(asText(value))?.groups
  return parts === undefined ? value : `${parts.day}T${parts.time}Z`
}

const writeSchema = z.array(
  z.object({
    at: z.number(),
    new: rowSchema.nullable(),
    old: rowSchema.nullable(),
    op: z.string(),
    tab: z.string(),
  })
)
const KEPT = new Set(['key', 'matchId', 'userId'])

type Add = (entry: Pick<Entry, 'channel' | 'data' | 'name' | 'owner'>, at?: number) => void

/** Everything written to PostgreSQL, from the log that a trigger of the clone keeps. */
const addWrites = async ({ rows }: Stack, begin: number, add: Add): Promise<void> => {
  const query = `select extract(epoch from at) * 1000 as at, tab, op, old, new from clone.audit
    where at >= to_timestamp(${begin / 1000}) order by id`
  for (const { at, new: after, old, op, tab } of writeSchema.parse(await rows(query))) {
    const row = after ?? old ?? {}
    const isKept = (column: string): boolean =>
      KEPT.has(column) || JSON.stringify(old?.[column]) !== JSON.stringify(after?.[column])
    const shown = Object.entries(after ?? row).filter(([column]) => isKept(column))
    const data = { row: Object.fromEntries(shown.map(([key, value]) => [key, withZone(value)])) }
    const owner = asText((tab === 'users' ? row.id : (row.userId ?? row.user_id)) ?? '')
    add({ channel: 'database', data, name: `${op} ${tab}`, owner }, at)
  }
}

const addRedis = async ({ redis }: Stack, streamers: Streamers, add: Add): Promise<void> => {
  const read = async (key: string): Promise<Row> => {
    const type = await redis.type(key)
    const expires = (await redis.ttl(key)) > 0
    if (type === 'string') {
      return { expires, value: await redis.get(key) }
    }
    const isJson = type === 'ReJSON-RL'
    return { expires, value: isJson ? asText(await redis.sendCommand(['JSON.GET', key])) : type }
  }
  const keys = await redis.keys('*')
  const entries = await Promise.all(
    keys.toSorted().map(async (key): Promise<[string, Row]> => [key, await read(key)])
  )
  for (const [key, data] of entries) {
    const owner = key.split(':').find((part) => streamers.has(part)) ?? ''
    add({ channel: 'redis', data, name: key, owner })
  }
}

const COLLECTIONS = ['cards', 'delayedGames', 'notablePlayers', 'commandstats']
const idSchema = z.object({
  account_id: z.number().optional(),
  match: z.object({ match_id: z.string() }).optional(),
})

const addMongo = async ({ mongo }: Stack, begin: number, add: Add): Promise<void> => {
  const recent = { createdAt: { $gte: new Date(begin - 600_000) } }
  const lists = await Promise.all(
    COLLECTIONS.map(async (name) => ({
      documents: await mongo
        .collection(name)
        .find(name === 'commandstats' ? {} : recent)
        .project({ _id: 0, createdAt: 0 })
        .toArray(),
      name,
    }))
  )
  for (const { documents, name } of lists) {
    for (const document of documents) {
      const { account_id: account, match } = idSchema.parse(document)
      const id = account ?? match?.match_id ?? ''
      // MongoDB has types of its own, which only become plain values as text.
      const text = JSON.stringify(document)
      const data = z.json().parse(JSON.parse(text))
      add({ channel: 'mongo', data, name: `${name} ${id}`, owner: '' })
    }
  }
}

/** Saves what the services did since the begin, and what they left in their databases. */
export const saveRecording = async (
  stack: Stack,
  streamers: Streamers,
  replies: Map<string, Map<string, number>>,
  { begin, name }: { begin: number; name: string }
): Promise<number> => {
  const entries = stack.fakes.recorder.entries.filter(({ at }) => at >= begin)
  const add: Add = (entry, at) => {
    const time = at === undefined ? null : at - begin
    const step = at === undefined ? 'end' : 'replay'
    entries.push({ ...entry, at: at ?? begin, startedAt: begin, step, time })
  }
  for (const [owner, counts] of replies) {
    const data = Object.fromEntries([...counts].toSorted(([a], [b]) => a.localeCompare(b)))
    add({ channel: 'http', data, name: 'replies', owner })
  }
  await addWrites(stack, begin, add)
  await addRedis(stack, streamers, add)
  await addMongo(stack, begin, add)
  entries.sort((left, right) => left.at - right.at)
  const file = createWriteStream(`${DATA}/out/${name}.jsonl`)
  for (const entry of entries) {
    file.write(`${JSON.stringify(entry)}\n`)
  }
  file.end()
  await once(file, 'finish')
  return entries.length
}
