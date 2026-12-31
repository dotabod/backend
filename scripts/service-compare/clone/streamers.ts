import { z } from 'zod'

import type { Fakes } from '../fakes/index.js'
import type { Stack } from './stack.js'

export interface Streamer {
  /** Twitch ID. */
  id: string
  isLive: boolean
  login: string
  /** Also the overlay and GSI token. */
  token: string
}
export type Streamers = Map<string, Streamer>

const TYPES = [
  'channel.chat.message',
  'stream.offline',
  'stream.online',
  'user.update',
  'channel.prediction.begin',
  'channel.prediction.progress',
  'channel.prediction.lock',
  'channel.prediction.end',
  'channel.poll.begin',
  'channel.poll.progress',
  'channel.poll.end',
]

const PEOPLE = `select u.id, u.name, coalesce(u."displayName", u.name) as display, u.stream_online as live,
  a."providerAccountId" as twitch, coalesce(a.scope, '') as scope, coalesce(a.requires_refresh, false) as revoked,
  coalesce((select json_agg("steam32Id") from steam_accounts s where s."userId" = u.id), '[]') as steam
  from users u join accounts a on a."userId" = u.id`
const peopleSchema = z.array(
  z.object({
    display: z.string(),
    id: z.string(),
    live: z.boolean(),
    name: z.string(),
    revoked: z.boolean(),
    scope: z.string(),
    steam: z.array(z.number()),
    twitch: z.string(),
  })
)

const PREDICTIONS = `select a."providerAccountId" as twitch, m."predictionId" as id from matches m
  join accounts a on a."userId" = m."userId" where m.won is null and m."predictionId" is not null
  and m.created_at > (now() at time zone 'utc') - interval '3 hours'`
const predictionsSchema = z.array(z.object({ id: z.string(), twitch: z.string() }))

const subscribe = ({ twitch }: Fakes, id: string): void => {
  for (const type of TYPES) {
    twitch.subscriptions.push({
      condition: type === 'user.update' ? { user_id: id } : { broadcaster_user_id: id },
      cost: 0,
      created_at: '2026-12-01T00:00:00Z',
      id: `${type}-${id}`,
      status: 'enabled',
      transport: { conduit_id: 'conduit-000000000001', method: 'conduit' },
      type,
      version: '1',
    })
  }
}

/** Lets the fake Twitch know every account of the clone, and the predictions that are open. */
export const loadStreamers = async ({ fakes, rows }: Stack): Promise<Streamers> => {
  const { recorder, twitch } = fakes
  const streamers: Streamers = new Map()
  for (const person of peopleSchema.parse(await rows(PEOPLE))) {
    const { display, id: token, live, name: login, revoked, scope, steam, twitch: id } = person
    streamers.set(token, { id, isLive: live, login, token })
    recorder.own(token, [token, id, `refresh-${id}`, ...steam.map(String)])
    twitch.names.set(id, { displayName: display, login })
    twitch.scopes.set(`refresh-${id}`, scope.split(' ').filter(Boolean))
    if (!revoked && scope.includes('channel:bot')) {
      subscribe(fakes, id)
    }
  }
  for (const { id, twitch: channel } of predictionsSchema.parse(await rows(PREDICTIONS))) {
    twitch.seedPrediction(channel, id, ['Yes', 'No'])
  }
  return streamers
}
