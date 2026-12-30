import type { Fakes } from '../fakes/index.js'
import type { Row } from '../json.js'
import { BOT_ID } from '../world.js'

const HOUR_MS = 3_600_000
const SCOPES = [
  'channel:bot',
  'channel:manage:broadcast',
  'channel:manage:moderators',
  'channel:manage:predictions',
  'channel:read:predictions',
  'clips:edit',
]
const BOT_SCOPES = [
  'moderator:manage:banned_users',
  'moderator:manage:chat_settings',
  'moderator:read:followers',
  'user:manage:whispers',
]

export const ago = (milliseconds: number): string =>
  new Date(Date.now() - milliseconds).toISOString()

const tokens = (id: string): Row => ({
  access_token: `access-${id}`,
  expires_at: Math.floor(Date.now() / 1000) + 10_000_000,
  expires_in: 10_000_000,
  obtainment_timestamp: ago(HOUR_MS),
  refresh_token: `refresh-${id}`,
})

export const seedBot = ({ database }: Fakes, account: Row = {}): void => {
  database.seed('users', { id: 'bot', name: 'dotabod' })
  database.seed('accounts', {
    ...tokens(BOT_ID),
    providerAccountId: BOT_ID,
    scope: BOT_SCOPES.join(' '),
    userId: 'bot',
    ...account,
  })
}

export interface Channel {
  /** Twitch ID of the streamer. */
  id: string
  name: string
  /** Also the overlay and GSI token. */
  userId: string
}

let channels = 0
const known = new Map<string, Channel>()

/** The channel of a scenario. The same name gives the same channel in every run. */
export const channelOf = (owner: string): Channel => {
  const existing = known.get(owner)
  if (existing !== undefined) {
    return existing
  }
  channels += 1
  const channel = {
    id: String(100_000 + channels),
    name: owner.replaceAll(/\W/gu, '_'),
    userId: `user-${owner}`,
  }
  known.set(owner, channel)
  return channel
}

/** Adds a streamer to the database and gives everything about them to the scenario. */
export const seedChannel = (
  { database, recorder }: Fakes,
  owner: string,
  { account = {}, user = {} }: { account?: Row; user?: Row } = {}
): Channel => {
  const channel = channelOf(owner)
  const { id, name, userId } = channel
  recorder.own(owner, [id, userId, `refresh-${id}`])
  database.seed('users', { displayName: name, id: userId, name, ...user })
  database.seed('accounts', {
    ...tokens(id),
    providerAccountId: id,
    scope: SCOPES.join(' '),
    userId,
    ...account,
  })
  return channel
}
