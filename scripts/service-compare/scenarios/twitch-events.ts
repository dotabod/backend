import { setTimeout as sleep } from 'node:timers/promises'

import { z } from 'zod'

import type { Fakes } from '../fakes/index.js'
import { twitchError } from '../fakes/twitch.js'
import type { Row } from '../json.js'
import type { Scenario, Stage } from '../stage.js'
import { BOT_ID, until } from '../world.js'
import { ago, channelOf, seedBot, seedChannel } from './accounts.js'
import type { Channel } from './accounts.js'
import type { Suite } from './index.js'

const CHAT = 'channel.chat.message'
const CHANNEL_BOT = 'channel:bot'
const ONLINE = 'stream.online'
const TYPES = [
  CHAT,
  'stream.offline',
  ONLINE,
  'user.update',
  'channel.prediction.begin',
  'channel.prediction.progress',
  'channel.prediction.lock',
  'channel.prediction.end',
  'channel.poll.begin',
  'channel.poll.progress',
  'channel.poll.end',
]
const SUBSCRIBE = 'POST eventsub/subscriptions'
const SCAN = 'GET eventsub/subscriptions'
const ADD_MODERATOR = 'POST moderation/moderators'
const EXISTS = twitchError(409, 'subscription already exists')
const DISABLED = { key: 'commandDisable', value: true }

const nothing = (): void => {
  // The time that passes is what matters.
}

const subscription = ({ id }: Channel, type: string, more: Row = {}): Row => ({
  condition:
    type === 'user.update' ? { user_id: id } : { broadcaster_user_id: id, user_id: BOT_ID },
  cost: 0,
  created_at: ago(1000),
  id: `existing-${type}-${id}`,
  status: 'enabled',
  transport: { conduit_id: 'conduit-000000000001', method: 'conduit' },
  type,
  version: '1',
  ...more,
})

const seedSubscribed = (fakes: Fakes, owner: string, types = TYPES): Channel => {
  const channel = seedChannel(fakes, owner)
  fakes.twitch.subscriptions.push(...types.map((type) => subscription(channel, type)))
  return channel
}

/** Scenarios whose whole effect happens while the service starts. */
const atStart = (
  name: string,
  seed: (fakes: Fakes, owner: string) => void,
  more: { alone?: boolean; wait?: number } = {}
): Scenario => ({
  alone: more.alone,
  name,
  run: async (stage) => {
    await stage.settle(more.wait)
  },
  seed: (fakes) => {
    seed(fakes, name)
  },
})

const connectChat = async (stage: Stage) => await stage.connect('client', 5015)

const setAccount = ({ fakes, owner }: Stage, values: Row): void => {
  const { userId } = channelOf(owner)
  for (const row of fakes.database.rows('accounts')) {
    if (row.userId === userId) {
      fakes.database.update('accounts', row, values)
    }
  }
}

const setUser = ({ fakes, owner }: Stage, values: Row): void => {
  const { userId } = channelOf(owner)
  for (const row of fakes.database.rows('users')) {
    if (row.id === userId) {
      fakes.database.update('users', row, values)
    }
  }
}

const planAll = (fakes: Fakes, owner: string, replies: Parameters<Fakes['twitch']['plan']>[2]) => {
  fakes.twitch.plan(SUBSCRIBE, channelOf(owner).id, replies)
}

const startup: Scenario[] = [
  atStart('new channel', (fakes, owner) => {
    seedChannel(fakes, owner)
  }),
  atStart('complete channel', (fakes, owner) => {
    seedSubscribed(fakes, owner)
  }),
  atStart('channel with gaps', (fakes, owner) => {
    seedSubscribed(fakes, owner, TYPES.slice(1, 6))
  }),
  atStart('obsolete subscriptions', (fakes, owner) => {
    const channel = seedSubscribed(fakes, owner, TYPES.slice(3))
    fakes.recorder.own(owner, ['old-webhook', 'no-channel'])
    fakes.twitch.subscriptions.push(
      subscription(channel, ONLINE, {
        id: 'old-webhook',
        transport: { callback: 'https://old.invalid', method: 'webhook' },
      }),
      subscription(channel, ONLINE, { condition: {}, id: 'no-channel' }),
      subscription(channel, 'stream.offline', { status: 'conduit_deleted' }),
      subscription(channel, 'channel.new.type', { status: 'new_status' }),
      subscription(channel, CHAT, { status: 'authorization_revoked' }),
      subscription(channel, 'user.authorization.grant', { condition: { client_id: 'client-id' } })
    )
  }),
  atStart('signed out channel', (fakes, owner) => {
    seedChannel(fakes, owner, { account: { requires_refresh: true } })
  }),
  atStart('channel without bot scope', (fakes, owner) => {
    seedChannel(fakes, owner, { account: { scope: 'chat:read' } })
  }),
  atStart('channel without moderator scope', (fakes, owner) => {
    seedChannel(fakes, owner, { account: { scope: CHANNEL_BOT } })
  }),
  atStart('channel without refresh state', (fakes, owner) => {
    seedChannel(fakes, owner, { account: { requires_refresh: null } })
  }),
  atStart('bot banned in channel', (fakes, owner) => {
    const { id } = seedChannel(fakes, owner)
    const refused = twitchError(400, 'The user is banned in this channel.')
    fakes.twitch.plan(ADD_MODERATOR, id, [
      { ...refused, body: { error: 'Bad Request', message: 'user is banned', status: 400 } },
    ])
  }),
  atStart('bot banned in channel before', (fakes, owner) => {
    const { id, userId } = seedChannel(fakes, owner)
    fakes.twitch.plan(ADD_MODERATOR, id, [twitchError(400, 'user is banned')])
    const setting = { ...DISABLED, disable_reason: 'BOT_BANNED', userId }
    fakes.database.seed('settings', setting)
  }),
  atStart('bot already moderator', (fakes, owner) => {
    const { id } = seedChannel(fakes, owner)
    fakes.twitch.plan(ADD_MODERATOR, id, [twitchError(400, 'user is already a mod')])
  }),
  atStart('existing on Twitch', (fakes, owner) => {
    seedChannel(fakes, owner)
    const conflict = EXISTS
    planAll(fakes, owner, [conflict, conflict])
  }),
  atStart(
    'missing permission',
    (fakes, owner) => {
      seedSubscribed(fakes, owner, TYPES.slice(2))
      const refusal = twitchError(403, 'subscription missing proper authorization')
      planAll(fakes, owner, [refusal])
    },
    { wait: 4000 }
  ),
  atStart(
    'missing permission while disabled',
    (fakes, owner) => {
      const { userId } = seedChannel(fakes, owner)
      fakes.database.seed('settings', { ...DISABLED, userId })
      const refusal = twitchError(403, 'subscription missing proper authorization')
      planAll(fakes, owner, [refusal])
    },
    { wait: 4000 }
  ),
  atStart(
    'other refusal',
    (fakes, owner) => {
      seedChannel(fakes, owner)
      planAll(fakes, owner, [
        twitchError(403, 'not today'),
        twitchError(400, 'bad request'),
        { status: 500 },
      ])
    },
    { wait: 4000 }
  ),
  atStart(
    'rate limited channel',
    (fakes, owner) => {
      seedChannel(fakes, owner)
      const limited = twitchError(429, 'Too Many Requests')
      planAll(fakes, owner, [limited, limited])
    },
    { alone: true, wait: 5000 }
  ),
  atStart(
    'always rate limited channel',
    (fakes, owner) => {
      seedChannel(fakes, owner)
      const limited = twitchError(429, 'Too Many Requests')
      const replies = Array.from({ length: 14 }, () => limited)
      planAll(fakes, owner, replies)
    },
    { alone: true, wait: 14_000 }
  ),
]

const liveChanges: Scenario[] = [
  {
    name: 'new account',
    run: async (stage) => {
      const { database, recorder, twitch } = stage.fakes
      const { id, name, userId } = channelOf(stage.owner)
      recorder.own(stage.owner, [id, userId])
      twitch.live.set(id, ago(60_000))
      await stage.step('insert', () => {
        database.seed('users', { id: userId, name })
        const token = { access_token: 'a', refresh_token: 'r', scope: CHANNEL_BOT }
        database.insert('accounts', { ...token, providerAccountId: id, userId })
      })
      await stage.step('account of another provider', () => {
        database.insert('accounts', {
          provider: 'discord',
          providerAccountId: '5',
          userId,
        })
      })
    },
  },
  {
    name: 'account without user row',
    run: async (stage) => {
      const { database, recorder } = stage.fakes
      const { id, userId } = channelOf(stage.owner)
      recorder.own(stage.owner, [id, userId])
      await stage.step(
        'insert',
        () => {
          const token = { access_token: 'a', refresh_token: 'r', scope: CHANNEL_BOT }
          const row = { ...token, providerAccountId: id, userId }
          database.insert('accounts', row)
        },
        { wait: 1500 }
      )
    },
  },
  {
    name: 'signed in again',
    run: async (stage) => {
      await stage.step('sign in', () => {
        setAccount(stage, { access_token: 'newer', requires_refresh: false })
      })
      await stage.step('another update', () => {
        setAccount(stage, { access_token: 'newest' })
      })
    },
    seed: (fakes, owner) => {
      const { userId } = seedChannel(fakes, owner, {
        account: { requires_refresh: true },
      })
      const disabled = { disable_reason: 'TOKEN_REVOKED', ...DISABLED }
      fakes.database.seed('settings', { ...disabled, userId })
      const notice = { reason: 'TOKEN_REVOKED', setting_key: 'commandDisable', user_id: userId }
      fakes.database.seed('disable_notifications', notice)
    },
  },
  {
    name: 'signed in while disabled',
    run: async (stage) => {
      await stage.step('sign in', () => {
        setAccount(stage, { requires_refresh: false })
      })
    },
    seed: (fakes, owner) => {
      const { userId } = seedChannel(fakes, owner, {
        account: { requires_refresh: true },
      })
      const disabled = { disable_reason: 'MANUAL_DISABLE', ...DISABLED }
      fakes.database.seed('settings', { ...disabled, userId })
    },
  },
  {
    name: 'signed in without permission',
    run: async (stage) => {
      planAll(stage.fakes, stage.owner, [twitchError(403, 'missing scope')])
      await stage.step(
        'sign in',
        () => {
          setAccount(stage, { requires_refresh: false })
        },
        { wait: 4000 }
      )
    },
    seed: (fakes, owner) => {
      const { userId } = seedChannel(fakes, owner, {
        account: { requires_refresh: true },
      })
      const disabled = { disable_reason: 'TOKEN_REVOKED', ...DISABLED }
      fakes.database.seed('settings', { ...disabled, userId })
    },
  },
  {
    name: 'renamed',
    run: async (stage) => {
      await stage.step('new name', () => {
        setUser(stage, { name: 'newname' })
      })
      await stage.step('other column', () => {
        setUser(stage, { mmr: 5 })
      })
    },
    seed: (fakes, owner) => {
      seedSubscribed(fakes, owner)
    },
  },
  {
    name: 'banned',
    run: async (stage) => {
      await stage.step('ban', () => {
        setUser(stage, { banned_at: new Date().toISOString() })
      })
      await stage.step('rename while banned', () => {
        setUser(stage, { name: 'other' })
      })
      await stage.step('sign in while banned', () => {
        setAccount(stage, { requires_refresh: true })
        setAccount(stage, { requires_refresh: false })
      })
    },
    seed: (fakes, owner) => {
      seedSubscribed(fakes, owner)
    },
  },
  {
    name: 'deleted',
    run: async (stage) => {
      const { database } = stage.fakes
      await stage.step('delete', () => {
        for (const row of database.rows('accounts')) {
          if (row.providerAccountId === channelOf(stage.owner).id) {
            database.delete('accounts', row)
          }
        }
      })
    },
    seed: (fakes, owner) => {
      seedSubscribed(fakes, owner)
    },
  },
]

const sockets: Scenario[] = [
  {
    name: 'chat service requests',
    run: async (stage) => {
      const { id } = channelOf(stage.owner)
      const client = await connectChat(stage)
      await stage.step('version', async () => {
        const version = z.string().parse(await client.emitWithAck('getVersion'))
        stage.record('client', 'version', version)
      })
      await stage.step('conduit', () => {
        client.emit('getConduitData', { forceRefresh: false })
      })
      await stage.step('conduit without options', () => {
        client.emit('getConduitData')
      })
      await stage.step('fresh conduit', () => {
        client.emit('getConduitData', { forceRefresh: true })
      })
      await stage.step('grant', () => {
        client.emit('grant', id)
      })
      await stage.step('enable', () => {
        client.emit('enable', id)
      })
      await stage.step('resubscribe', () => {
        client.emit('resubscribe', id)
      })
      await stage.step(
        'unknown channel',
        () => {
          client.emit('enable', '999')
        },
        { wait: 1500 }
      )
      await stage.step('empty channel', () => {
        client.emit('resubscribe', '')
      })
    },
    seed: (fakes, owner) => {
      seedSubscribed(fakes, owner)
      fakes.recorder.own(owner, ['999'])
    },
  },
  {
    name: 'revoked over the socket',
    run: async (stage) => {
      const { id } = channelOf(stage.owner)
      const client = await connectChat(stage)
      await stage.step(
        'three times within three seconds',
        async () => {
          client.emit('revoke', id)
          client.emit('revoke', id)
          client.emit('revoke', id)
          await sleep(1000)
          client.emit('revoke', id)
        },
        { wait: 3500 }
      )
      await stage.step('sign in again', () => {
        setAccount(stage, { requires_refresh: false })
      })
    },
    seed: (fakes, owner) => {
      const { userId } = seedSubscribed(fakes, owner)
      fakes.database.seed('settings', { key: 'bets', userId, value: true })
    },
  },
]

const alone: Scenario[] = [
  {
    alone: true,
    name: 'health page',
    run: async (stage) => {
      await stage.step('without a client', async () => {
        await stage.request('/webhook')
      })
      await stage.step('with a client', async () => {
        const client = await connectChat(stage)
        await stage.request('/WEBHOOK/?a=1')
        await stage.request('/webhook', { method: 'HEAD' })
        await stage.request('/webhook', { method: 'OPTIONS' })
        await stage.request('/webhook', { method: 'POST' })
        await stage.request('/webhooks')
        await stage.request('/')
        client.disconnect()
      })
      await stage.step('after the client left', async () => {
        await stage.request('/webhook')
      })
    },
  },
  {
    alone: true,
    name: 'expired app token',
    run: async (stage) => {
      await stage.settle(2000)
    },
    seed: (fakes, owner) => {
      seedChannel(fakes, owner)
      const expired = twitchError(401, 'Invalid OAuth token')
      planAll(fakes, owner, [expired])
      seedChannel(fakes, 'expired app token twice')
      planAll(fakes, 'expired app token twice', [expired, expired])
      fakes.twitch.plan(SUBSCRIBE, 'client-id', [expired])
    },
  },
  {
    alone: true,
    name: 'scan with failing pages',
    run: async (stage) => {
      await stage.settle(9000)
    },
    seed: (fakes, owner) => {
      fakes.twitch.pageSize = 4
      seedSubscribed(fakes, owner)
      seedChannel(fakes, 'scan with failing pages, second channel')
      const reset = String(Math.ceil(Date.now() / 1000) + 5)
      fakes.twitch.plan(SCAN, '', [
        { status: 500 },
        twitchError(401, 'Invalid OAuth token'),
        { headers: { 'Ratelimit-Remaining': '10', 'Ratelimit-Reset': reset }, status: 429 },
      ])
    },
  },
  {
    alone: true,
    name: 'used up rate limit',
    run: async (stage) => {
      await stage.settle(7000)
    },
    seed: (fakes, owner) => {
      seedChannel(fakes, owner)
      const headers = {
        'Ratelimit-Limit': '800',
        'Ratelimit-Remaining': '0',
        'Ratelimit-Reset': String(Math.ceil(Date.now() / 1000) + 5),
      }
      const data = [{ id: 'limited', status: 'enabled' }]
      planAll(fakes, owner, [{ body: { data }, headers, status: 202 }])
    },
  },
  {
    alone: true,
    name: 'banned bot',
    run: async (stage) => {
      await stage.settle(1000)
      await stage.step('unbanned', () => {
        const { database } = stage.fakes
        for (const row of database.rows('accounts')) {
          if (row.providerAccountId === BOT_ID) {
            database.update('accounts', row, { requires_refresh: false })
          }
        }
      })
      await stage.step('enable', async () => {
        const client = await connectChat(stage)
        client.emit('enable', channelOf(stage.owner).id)
      })
    },
    seed: (fakes, owner) => {
      seedChannel(fakes, owner)
      for (const row of fakes.database.rows('accounts')) {
        if (row.providerAccountId === BOT_ID) {
          row.requires_refresh = true
        }
      }
    },
  },
  {
    alone: true,
    name: 'no conduit yet',
    run: async (stage) => {
      await stage.settle()
      await stage.step('conduit', async () => {
        const client = await connectChat(stage)
        client.emit('getConduitData')
      })
    },
    seed: (fakes, owner) => {
      fakes.twitch.conduits = []
      seedChannel(fakes, owner)
    },
  },
  {
    alone: true,
    name: 'lost database events',
    run: async (stage) => {
      await stage.step('connection lost', () => {
        stage.fakes.realtime.drop()
      })
      const { realtime } = stage.fakes
      await stage.step('rejoined', async () => {
        await until('a new join', () => (realtime.joinCount() > 1 ? true : null))
      })
      await stage.step('rename', () => {
        setUser(stage, { displayName: 'Other' })
      })
    },
    seed: (fakes, owner) => {
      seedSubscribed(fakes, owner)
    },
  },
  {
    alone: true,
    name: 'periodic health check',
    run: async (stage) => {
      const { fakes } = stage
      await stage.step('after startup', () => {
        // Seeded rows cause no event, as if Realtime had lost them.
        seedChannel(fakes, 'missed account')
        const { id } = seedChannel(fakes, 'missed account that exists')
        const conflict = EXISTS
        fakes.twitch.plan(SUBSCRIBE, id, [conflict])
      })
      await stage.step('health check', nothing, { wait: 301_000 })
    },
    seed: (fakes, owner) => {
      seedSubscribed(fakes, owner)
    },
    slow: true,
  },
  {
    alone: true,
    name: 'database outage at startup',
    run: async (stage) => {
      await stage.step('down', nothing, { wait: 122_000 })
      await stage.step('up again', () => {
        stage.fakes.failDatabase(null)
      })
      await stage.step('health check', nothing, { wait: 181_000 })
    },
    seed: (fakes, owner) => {
      seedChannel(fakes, owner)
      fakes.failDatabase({ body: { message: 'no connection' }, status: 503 })
    },
    slow: true,
  },
]

export const twitchEvents: Suite = {
  isReady: async (host) => {
    const response = await fetch(`http://${host}:5011/webhook`)
    return response.ok
  },
  isSettled: ({ realtime }) => realtime.joinCount() > 0,
  scenarios: [...startup, ...liveChanges, ...sockets, ...alone],
  seed: seedBot,
}
