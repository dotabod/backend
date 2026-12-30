import { z } from 'zod'

import type { Reply } from '../fakes/http.js'
import { twitchError } from '../fakes/twitch.js'
import type { Json, Row } from '../json.js'
import type { Scenario, Stage } from '../stage.js'
import { BOT_ID, until } from '../world.js'
import { channelOf, seedBot, seedChannel } from './accounts.js'
import type { Suite } from './index.js'

const PORT = 5005
const SEND = 'POST chat/messages'
const COMMAND = '!np'
const CHAT = 'channel.chat.message'
const QUESTION = 'Win?'
const YES = 'Yes'
const ONLINE = 'stream.online'
const OFFLINE = 'stream.offline'
const PARENT = 'parent-1'
const POLL_END = 'channel.poll.end'
const PREDICTION_END = 'channel.prediction.end'
const REVOKE = 'user.authorization.revoke'
const UPDATE = 'user.update'
const LONG = 'All work and no play makes a very long reply. '.repeat(14).trim()
const LINK = 'dota2protracker.com/hero/Axe'

const sent: Reply = { body: { data: [{ is_sent: true, message_id: 'accepted' }] }, status: 200 }
const dropped = (code: string): Reply => ({
  body: {
    data: [{ drop_reason: { code, message: 'Not sent.' }, is_sent: false, message_id: '' }],
  },
  status: 200,
})

/** Connects in the place of dota and records what belongs to this scenario. */
const connectDota = async (stage: Stage) =>
  await stage.connect('client', PORT, { only: channelOf(stage.owner).id })
type Dota = Awaited<ReturnType<typeof connectDota>>

const notify = ({ fakes, owner }: Stage, type: string, event: Row | null): void => {
  const { id } = channelOf(owner)
  fakes.eventsub.notify(type, { broadcaster_user_id: id, user_id: BOT_ID }, event)
}

const badge = (name: string): Row => ({ id: '1', info: '', set_id: name })

const chat = (stage: Stage, text: string, more: Row = {}): void => {
  const { id, name } = channelOf(stage.owner)
  notify(stage, CHAT, {
    badges: [],
    broadcaster_user_id: id,
    broadcaster_user_login: name,
    broadcaster_user_name: name,
    chatter_user_id: '555',
    chatter_user_login: 'viewer',
    chatter_user_name: 'Viewer',
    color: '',
    message: { fragments: [], text },
    message_id: `chat-${id}-${text}`,
    message_type: 'text',
    reply: null,
    source_message_id: null,
    ...more,
  })
}

/** A scenario where dota is connected and asks for messages to be sent. */
const speaking = (
  name: string,
  run: (stage: Stage, say: (...args: Json[]) => void, dota: Dota) => Promise<void>
): Scenario => ({
  name,
  run: async (stage) => {
    const dota = await connectDota(stage)
    const { id } = channelOf(stage.owner)
    const say = (...args: Json[]): void => {
      dota.emit('say', id, ...args)
    }
    await run(stage, say, dota)
  },
  seed: (fakes, owner) => {
    seedChannel(fakes, owner)
  },
})

const plan = ({ fakes, owner }: Stage, ...replies: Reply[]): void => {
  fakes.twitch.plan(SEND, channelOf(owner).id, replies)
}

const incoming: Scenario[] = [
  speaking('chat messages', async (stage) => {
    await stage.step('ordinary', () => {
      chat(stage, 'hello there')
      chat(stage, 'Привет 👋 ͏')
      chat(stage, '')
    })
    await stage.step('commands', () => {
      chat(stage, COMMAND)
      chat(stage, '@dotabod !np add 1 name')
      chat(stage, '@dotabod   hello')
      chat(stage, 'see @dotabod !np')
      chat(stage, '@!np')
    })
    await stage.step('replies', () => {
      chat(stage, '!lg', { reply: { parent_message_id: 'parent' } })
      chat(stage, '!gm', { reply: { parent_message_id: '' } })
      chat(stage, '!wl', { reply: {} })
    })
    await stage.step('badges', () => {
      chat(stage, 'moderator', { badges: [badge('moderator')] })
      chat(stage, 'lead moderator', { badges: [badge('lead_moderator'), badge('subscriber')] })
      chat(stage, 'other badge', { badges: [badge('premium'), badge('vip')] })
      chat(stage, 'broadcaster', { chatter_user_id: channelOf(stage.owner).id })
    })
    await stage.step('ignored', () => {
      chat(stage, 'from a shared chat', { source_message_id: 'other' })
      notify(stage, CHAT, null)
      notify(stage, 'channel.follow', { user_id: '1' })
    })
  }),
  speaking('polls and predictions', async (stage) => {
    const time = new Date(Date.now() + 60_000).toISOString()
    await stage.step('polls', () => {
      const choices = [{ bits_votes: 0, channel_points_votes: 0, id: '1', title: YES, votes: 3 }]
      const poll = { choices: [...choices, { id: '2', title: 'No' }], id: 'poll', title: QUESTION }
      notify(stage, 'channel.poll.begin', { ...poll, ends_at: time, started_at: time })
      notify(stage, 'channel.poll.progress', { ...poll, ends_at: time })
      notify(stage, POLL_END, { ...poll, ended_at: time, status: 'completed' })
      notify(stage, POLL_END, poll)
    })
    await stage.step('predictions', () => {
      const top = { channel_points_used: 5, channel_points_won: null, user_name: 'Rich' }
      const outcomes: Row[] = [
        { channel_points: 10, id: '1', title: YES, top_predictors: [top], users: 2 },
        { id: '2', title: 'No' },
      ]
      const prediction = { id: 'prediction', outcomes, title: QUESTION }
      notify(stage, 'channel.prediction.begin', { ...prediction, locks_at: time })
      notify(stage, 'channel.prediction.progress', { ...prediction, locks_at: time })
      notify(stage, 'channel.prediction.lock', { ...prediction, locked_at: time })
      notify(stage, PREDICTION_END, { ...prediction, ended_at: time })
      notify(stage, PREDICTION_END, { id: 'prediction', title: 'No outcomes' })
    })
  }),
  speaking('stream status', async (stage) => {
    const { id } = channelOf(stage.owner)
    const online = { broadcaster_user_id: id, started_at: new Date().toISOString(), type: 'live' }
    await stage.step('online', () => {
      notify(stage, ONLINE, online)
    })
    await stage.step(
      'offline right after online',
      () => {
        notify(stage, OFFLINE, { broadcaster_user_id: id })
      },
      { wait: 10_500 }
    )
    await stage.step(
      'offline',
      () => {
        notify(stage, OFFLINE, { broadcaster_user_id: id })
      },
      { wait: 10_500 }
    )
  }),
  speaking('account updates', async (stage) => {
    const { id } = channelOf(stage.owner)
    await stage.step('new name and address', () => {
      const names = { user_login: 'renamed', user_name: 'Renamed' }
      notify(stage, UPDATE, { ...names, email: 'new@example.com', user_id: id })
    })
    await stage.step('empty address', () => {
      const names = { user_login: 'again', user_name: 'Again' }
      notify(stage, UPDATE, { ...names, email: '', user_id: id })
    })
    await stage.step('unknown channel', () => {
      notify(stage, UPDATE, { user_id: '999', user_login: 'nobody', user_name: 'Nobody' })
      notify(stage, ONLINE, { broadcaster_user_id: '999', started_at: '2026-01-01' })
    })
    await stage.step('grant and revoke', () => {
      const client = { client_id: 'client-id', user_id: id }
      notify(stage, 'user.authorization.grant', { ...client, user_login: null, user_name: null })
      notify(stage, REVOKE, { ...client, user_login: null, user_name: null })
      notify(stage, REVOKE, { client_id: 'client-id', user_id: '' })
    })
  }),
  speaking('revoked subscriptions', async (stage) => {
    const { id } = channelOf(stage.owner)
    const { eventsub } = stage.fakes
    await stage.step('several at once', () => {
      eventsub.revoke(ONLINE, { broadcaster_user_id: id })
      eventsub.revoke(OFFLINE, { broadcaster_user_id: id })
      eventsub.revoke(UPDATE, { user_id: id })
      eventsub.revoke(UPDATE, {})
    })
    await stage.step(
      'after three seconds',
      () => {
        // The window has passed.
      },
      { wait: 3200 }
    )
    await stage.step('again', () => {
      eventsub.revoke(UPDATE, { user_id: id })
    })
  }),
]

const outgoing: Scenario[] = [
  speaking('sent messages', async (stage, say, dota) => {
    await stage.step('plain', () => {
      say('Good luck')
      say('')
      say('Good luck')
    })
    await stage.step('reply', () => {
      say('An answer', PARENT)
      say('An answer', PARENT)
      say('An answer', 'parent-2')
      say('Another answer', PARENT)
    })
    await stage.step('parts of one command', () => {
      say('first', 'parent-3', 'command-1', 0)
      say('second', null, 'command-1', 1)
      say('second', null, 'command-1', 2)
      say('second', null, 'command-1', 2)
      say('second', null, 'command-2', 2)
    })
    await stage.step('version', async () => {
      const version = z.json().parse(await dota.emitWithAck('getVersion'))
      stage.record('client', 'version', version)
    })
    await stage.step(
      'the same reply after five seconds',
      () => {
        // The window has passed.
      },
      { wait: 5200 }
    )
    await stage.step('again', () => {
      say('An answer', PARENT)
    })
  }),
  speaking('long messages', async (stage, say) => {
    await stage.step('cut', () => {
      say(LONG)
      say(`${LONG} ${LINK}`)
      say(`${LONG} · https://dotabod.com/a?b=c`)
      say(`${LONG} → ${LINK} · Also try !aghs`)
      say(`${LONG.slice(0, 480)} · Also try !shard`)
      say(`${'a'.repeat(498)}😀${'b'.repeat(20)}`)
      say(`${'я'.repeat(499)}é${'ß'.repeat(3)}`)
      say('x'.repeat(500))
      say(`https://${'long'.repeat(130)}.com`)
    })
    await stage.step('rejected as a duplicate', () => {
      plan(stage, dropped('msg_duplicate'), dropped('msg_duplicate'), sent)
      say(`${LONG} ${LINK}`)
      say('Short')
    })
  }),
  speaking('rejected messages', async (stage, say) => {
    await stage.step('duplicate twice', () => {
      plan(stage, dropped('msg_duplicate'), dropped('msg_duplicate'))
      say('Twice', PARENT)
    })
    await stage.step('after a failure the same reply may be sent', () => {
      say('Twice', PARENT)
    })
    await stage.step('without effect on the channel', () => {
      plan(stage, dropped('automod_held'), dropped('slow_mode'), dropped('ODD code!'))
      say('One')
      say('Two')
      say('Three')
    })
    await stage.step('failed requests', () => {
      plan(
        stage,
        twitchError(429, 'Too Many Requests'),
        { status: 500 },
        twitchError(401, 'Invalid token'),
        { body: 'text', status: 200 },
        { body: { data: [] }, status: 200 },
        { body: { data: [{ is_sent: true, message_id: ' ' }] }, status: 200 },
        { body: { data: [{ is_sent: false }] }, status: 200 }
      )
      for (const text of ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h']) {
        say(text, text)
      }
    })
  }),
  speaking('slow requests', async (stage, say) => {
    await stage.step(
      'parts wait for the one before',
      () => {
        plan(stage, { ...dropped('msg_duplicate'), delay: 700 }, { ...sent, delay: 700 })
        say('part one', PARENT, 'command-1', 0)
        say('part two', null, 'command-1', 1)
        say('part one', PARENT, 'command-1', 0)
      },
      { wait: 1600 }
    )
    await stage.step(
      'an unanswered request is given up',
      () => {
        plan(stage, { ...sent, delay: 40_000 })
        say('stuck', 'parent-2', 'command-2', 0)
        say('next', null, 'command-2', 1)
      },
      { wait: 15_500 }
    )
  }),
  ...[
    'followers_only_mode',
    'user_warned',
    'banned_phone_alias',
    'emote_only_mode',
    'subs_only_mode',
  ].map((code) =>
    speaking(`channel that blocks with ${code}`, async (stage, say, dota) => {
      const { userId } = channelOf(stage.owner)
      await stage.step('blocked', () => {
        plan(stage, dropped(code))
        say('Hello')
      })
      // Nothing shows when the service has dropped this message, so leave it time.
      await stage.step(
        'silent afterwards',
        () => {
          say('Still there?')
        },
        { wait: 1500 }
      )
      await stage.step('enabled again', () => {
        dota.emit('clear-disable-cache', { userId })
        say('Back')
      })
    })
  ),
  speaking('blocked while two messages wait', async (stage, say) => {
    await stage.step('blocked', () => {
      const blocked = { ...dropped('subs_only_mode'), delay: 400 }
      plan(stage, blocked, blocked, { ...dropped('msg_duplicate'), delay: 900 })
      say('one')
      say('two')
      say('three')
    })
  }),
  speaking('disable that cannot be stored', async (stage, say, dota) => {
    await stage.step('unknown account', () => {
      stage.fakes.recorder.own(stage.owner, ['998'])
      stage.fakes.twitch.plan(SEND, '998', [dropped('user_warned')])
      dota.emit('say', '998', 'Hello')
    })
    await stage.step('the channel is not blocked', () => {
      dota.emit('say', '998', 'Again')
      say('Unaffected')
    })
  }),
  speaking('whispers', async (stage, _say, dota) => {
    const { id } = channelOf(stage.owner)
    stage.fakes.recorder.own(stage.owner, [BOT_ID])
    await stage.step('one', () => {
      dota.emit('whisper', id, 'psst')
    })
  }),
]

const alone = (
  name: string,
  run: (stage: Stage) => Promise<void>,
  seed: Scenario['seed'] = (fakes, owner) => {
    seedChannel(fakes, owner)
  }
): Scenario => ({ alone: true, name, run, seed })

const waitForSession = async ({ fakes }: Stage, count: number): Promise<void> => {
  await until(
    `EventSub session ${count}`,
    () => (fakes.eventsub.sessions() >= count && fakes.eventsub.connected() ? true : null),
    { timeout: 45_000 }
  )
}

const connections: Scenario[] = [
  alone('while dota is away', async (stage) => {
    await stage.step('messages', () => {
      chat(stage, 'hello')
      chat(stage, COMMAND)
      chat(stage, '!ping')
      chat(stage, '!ping')
      chat(stage, '@dotabod !ping')
      chat(stage, '!ping now')
      notify(stage, 'channel.poll.begin', { choices: [], title: 'Nobody listens' })
    })
    await stage.step('back', async () => {
      await connectDota(stage)
      chat(stage, '!ping')
    })
  }),
  alone('dota reconnects', async (stage) => {
    const first = await connectDota(stage)
    await stage.step('first', () => {
      chat(stage, 'one')
    })
    await stage.step('gone', async () => {
      first.disconnect()
      await stage.settle()
      chat(stage, '!ping')
    })
    await stage.step('second and third', async () => {
      await connectDota(stage)
      await stage.connect('second client', PORT)
      chat(stage, 'two')
    })
  }),
  alone('EventSub closes', async (stage) => {
    await connectDota(stage)
    const { eventsub } = stage.fakes
    for (const [index, code] of [4003, 4004, 4000, 1001].entries()) {
      // oxlint-disable-next-line no-await-in-loop -- Every close needs the connection before it.
      await stage.step(`code ${code}`, async () => {
        eventsub.close(code)
        await waitForSession(stage, index + 2)
        chat(stage, `after ${code}`)
      })
    }
  }),
  alone('EventSub moves to another server', async (stage) => {
    await connectDota(stage)
    await stage.step('handover', async () => {
      stage.fakes.eventsub.reconnect()
      await waitForSession(stage, 2)
    })
    await stage.step('messages', () => {
      chat(stage, 'after the move')
    })
  }),
  alone('EventSub refuses connections', async (stage) => {
    await connectDota(stage)
    const startedAt = Date.now()
    await stage.step(
      'cool down',
      async () => {
        stage.fakes.eventsub.refuse(1)
        stage.fakes.eventsub.close(4000)
        await waitForSession(stage, 2)
      },
      { isTimed: false }
    )
    const seconds = (Date.now() - startedAt) / 1000
    stage.record('timing', 'waited 15 to 30 seconds', seconds > 14.9 && seconds < 31.5)
    await stage.step('messages', () => {
      chat(stage, 'after the wait')
    })
  }),
  alone('EventSub goes silent', async (stage) => {
    await connectDota(stage)
    await stage.step('silence', async () => {
      stage.fakes.eventsub.silence(true)
      await waitForSession(stage, 2)
      stage.fakes.eventsub.silence(false)
    })
    await stage.step('messages', () => {
      chat(stage, 'after the silence')
    })
  }),
  alone(
    'conduit cannot be updated at first',
    async (stage) => {
      await connectDota(stage)
      await stage.settle(4000)
      await stage.step('messages', () => {
        chat(stage, 'hello')
      })
    },
    (fakes, owner) => {
      seedChannel(fakes, owner)
      fakes.twitch.plan('PATCH eventsub/conduits/shards', '', [
        twitchError(401, 'Invalid OAuth token'),
        { status: 500 },
      ])
    }
  ),
  alone('twitch-events restarts', async (stage) => {
    await connectDota(stage)
    await stage.step(
      'link lost',
      () => {
        stage.fakes.events.server.disconnectSockets(true)
      },
      { wait: 7000 }
    )
    await stage.step('messages', () => {
      const event = { client_id: 'client-id', user_id: channelOf(stage.owner).id }
      notify(stage, REVOKE, event)
      chat(stage, 'still working')
    })
  }),
  alone(
    'banned bot',
    async (stage) => {
      const dota = await connectDota(stage)
      const { id } = channelOf(stage.owner)
      await stage.step('silent', () => {
        dota.emit('say', id, 'Hello')
        chat(stage, COMMAND)
      })
      await stage.step('granted again', async () => {
        notify(stage, 'user.authorization.grant', { client_id: 'client-id', user_id: BOT_ID })
        await stage.settle()
        dota.emit('say', id, 'Hello again')
      })
    },
    (fakes, owner) => {
      seedChannel(fakes, owner)
      for (const row of fakes.database.rows('accounts')) {
        if (row.providerAccountId === BOT_ID) {
          row.requires_refresh = true
        }
      }
    }
  ),
  alone('bot gets banned', async (stage) => {
    const dota = await connectDota(stage)
    const { id } = channelOf(stage.owner)
    await stage.step('before', () => {
      dota.emit('say', id, 'Hello')
    })
    await stage.step('chat subscription revoked', async () => {
      const condition = { broadcaster_user_id: id, user_id: BOT_ID }
      stage.fakes.eventsub.revoke(CHAT, condition)
      await stage.settle()
      dota.emit('say', id, 'Anyone?')
    })
    await stage.step('own chat subscription revoked', () => {
      stage.fakes.recorder.own(stage.owner, [BOT_ID])
      const condition = { broadcaster_user_id: BOT_ID, user_id: BOT_ID }
      stage.fakes.eventsub.revoke(CHAT, condition)
    })
  }),
  alone('database outage', async (stage) => {
    const dota = await connectDota(stage)
    const { id } = channelOf(stage.owner)
    await stage.step('disable cannot be stored', async () => {
      stage.fakes.twitch.plan(SEND, id, [dropped('subs_only_mode')])
      stage.fakes.failDatabase({ body: { message: 'no connection' }, status: 400 })
      dota.emit('say', id, 'Hello')
      await stage.settle()
      stage.fakes.failDatabase(null)
    })
    await stage.step('not blocked', () => {
      dota.emit('say', id, 'Hello again')
    })
  }),
]

export const twitchChat: Suite = {
  isReady: async (host) => {
    const response = await fetch(`http://${host}:${PORT}/socket.io/?EIO=4&transport=polling`)
    return response.ok
  },
  isSettled: ({ eventsub }) => eventsub.connected(),
  scenarios: [...incoming, ...outgoing, ...connections],
  seed: seedBot,
}
