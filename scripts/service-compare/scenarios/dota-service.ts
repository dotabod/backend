import { z } from 'zod'

import { resumeContainer, stopContainer } from '../docker.js'
import type { Fakes } from '../fakes/index.js'
import { STATE } from '../game.js'
import type { Json, Row } from '../json.js'
import type { Scenario, Stage } from '../stage.js'
import { until } from '../world.js'
import { ago, channelOf } from './accounts.js'
import {
  change,
  connectOverlay,
  inTurn,
  numbersOf,
  PORT,
  post,
  say,
  seedStreamer,
  SPOKEN,
  startGame,
} from './dota-stage.js'

const PLAYING = { map: { clock_time: 600, game_state: STATE.playing, game_time: 690 } }
const SETTINGS = 'settings'
const STEAM = 'steam_accounts'
const SUBSCRIPTIONS = 'subscriptions'
const USERS = 'users'
const WIN_LOSS = 'request-wl'

const enter = async (stage: Stage) => {
  const game = startGame(stage.owner)
  await stage.step(
    'match',
    async () => {
      await post(stage, game.enter(PLAYING))
      await post(stage, game.next())
      await post(stage, game.next())
    },
    SPOKEN
  )
  return game
}

const live = (
  name: string,
  run: (stage: Stage) => Promise<void>,
  seed: (fakes: Fakes, owner: string) => void = (fakes, owner) => {
    seedStreamer(fakes, owner)
  }
): Scenario => ({
  name,
  run: async (stage) => {
    await connectOverlay(stage)
    await run(stage)
  },
  seed,
})

const add = ({ fakes, owner }: Stage, table: string, values: Row): void => {
  fakes.database.insert(table, { userId: channelOf(owner).userId, ...values })
}

const changes: Scenario[] = [
  live('changed settings', async (stage) => {
    await stage.step('new and changed', () => {
      add(stage, SETTINGS, { key: 'minimapRight', value: true })
      change(stage, SETTINGS, { value: false }, 'minimapRight')
      add(stage, SETTINGS, { key: 'gsi_first_seen_at_other', value: true })
    })
    await stage.step('win and loss window', () => {
      add(stage, SETTINGS, { key: 'wlStatsDays', value: 30 })
    })
    await stage.step('turned off', () => {
      add(stage, SETTINGS, { key: 'commandDisable', value: true })
    })
    await say(stage, '!ping')
    await stage.step('turned on', () => {
      change(stage, SETTINGS, { value: false }, 'commandDisable')
    })
    await say(stage, '!ping')
  }),
  live('changed profile', async (stage) => {
    await stage.step('name, language and MMR', () => {
      change(stage, USERS, { locale: 'de-DE', mmr: 3100 })
    })
    await say(stage, '!ping')
    await stage.step('offline', () => {
      change(stage, USERS, { stream_online: false })
    })
    await stage.step('online with messages waiting', () => {
      const { database } = stage.fakes
      const message = { message: 'Hello {username}', sendAt: ago(1000) }
      const { userId } = channelOf(stage.owner)
      database.seed('ScheduledMessage', { ...message, id: `scheduled-${userId}`, userId })
      change(stage, USERS, { stream_online: true, stream_start_date: new Date().toISOString() })
    })
  }),
  live('banned streamer', async (stage) => {
    const game = await enter(stage)
    await stage.step('ban', () => {
      change(stage, USERS, { banned_at: new Date().toISOString() })
    })
    await stage.step('packet and command', async () => {
      await post(stage, game.next())
      await say(stage, '!ping')
    })
    await stage.step('ban lifted', async () => {
      change(stage, USERS, { banned_at: null })
      await stage.settle()
      await post(stage, game.next())
    })
  }),
  live('signed out streamer', async (stage) => {
    const game = await enter(stage)
    await stage.step('new token', () => {
      change(stage, 'accounts', { access_token: 'newer', scope: 'channel:bot' })
    })
    await stage.step('signed out', async () => {
      change(stage, 'accounts', { requires_refresh: true })
      await stage.settle()
      await post(stage, game.next())
    })
    await stage.step('signed in', async () => {
      change(stage, 'accounts', { requires_refresh: false })
      await stage.settle()
      await post(stage, game.next())
    })
  }),
  live('changed Steam accounts', async (stage) => {
    await stage.step('new MMR and rank', () => {
      change(stage, STEAM, { leaderboard_rank: 900, mmr: 9100 })
    })
    await stage.step('second account', () => {
      const { accounts } = numbersOf(stage.owner)
      add(stage, STEAM, { mmr: 1, name: 'Second', steam32Id: accounts[1] })
    })
    await say(stage, '!mmr')
    await stage.step('deleted', () => {
      const { database } = stage.fakes
      const { userId } = channelOf(stage.owner)
      for (const row of database.rows(STEAM)) {
        if (row.userId === userId) {
          database.delete(STEAM, row)
        }
      }
    })
  }),
  live('changed subscription', async (stage) => {
    const { userId } = channelOf(stage.owner)
    await stage.step('canceled', () => {
      change(stage, SUBSCRIPTIONS, { status: 'CANCELED' })
    })
    await say(stage, '!d2pt')
    await stage.step('active again', () => {
      change(stage, SUBSCRIPTIONS, { status: 'ACTIVE' })
    })
    await say(stage, '!d2pt')
    await stage.step('gifts', () => {
      const id = `gift-${userId}`
      const { database } = stage.fakes
      database.seed(SUBSCRIPTIONS, { id, isGift: true, status: null, userId })
      stage.fakes.recorder.own(stage.owner, [id])
      const gift = { giftMessage: ' GG ', giftQuantity: 3, senderName: 'Friend' }
      database.insert('gift_subscriptions', { ...gift, subscriptionId: id })
      database.insert('gift_subscriptions', {
        giftType: 'lifetime',
        senderName: '',
        subscriptionId: id,
      })
    })
  }),
  live('polls and predictions', async (stage) => {
    const { id } = channelOf(stage.owner)
    await stage.step('events', () => {
      const poll = { choices: [{ title: 'Yes', totalVotes: 1 }], title: 'Win?' }
      stage.fakes.chat.emit('event', 'subscribeToChannelPollBeginEvents', id, poll)
      stage.fakes.chat.emit('event', 'subscribeToChannelPredictionEndEvents', id, poll)
      stage.fakes.chat.emit('event', 'subscribeToChannelPollBeginEvents', '1', poll)
    })
  }),
]

const askWinLoss = async (
  stage: Stage,
  socket: Awaited<ReturnType<Stage['connect']>>,
  request: Json
): Promise<void> => {
  const reply = z.json().parse(await socket.timeout(5000).emitWithAck(WIN_LOSS, request))
  stage.record('client', 'win and loss', reply)
}

const sockets: Scenario[] = [
  live('kinds of clients', async (stage) => {
    const { id, userId } = channelOf(stage.owner)
    await stage.step('refused', async () => {
      await stage.connect('unknown', PORT, { auth: { token: 'stranger' } })
      await stage.connect('empty', PORT, { auth: { token: '' } })
      await stage.connect('without token', PORT)
      await stage.connect('profile of nobody', PORT, {
        auth: { client: 'profile-wl', twitchId: '404' },
      })
    })
    await stage.step('setup page', async () => {
      const page = await stage.connect('setup page', PORT, {
        auth: { client: 'setup-diagnostic', token: userId },
      })
      await stage.settle()
      page.disconnect()
    })
    await stage.step('settings page', async () => {
      const page = await stage.connect('settings page', PORT, {
        auth: { client: 'win-loss', token: userId },
      })
      const requests: Json[] = [{}, { statsDays: 7 }, { statsDays: 0 }, { statsDays: null }]
      const dates: Json[] = [{ statsStartDate: '2026-12-01' }, { statsStartDate: '2026-02-31' }, 5]
      await inTurn(
        [...requests, ...dates].map((request) => async () => {
          await askWinLoss(stage, page, request)
        })
      )
    })
    await stage.step('profile page', async () => {
      const page = await stage.connect('profile page', PORT, {
        auth: { client: 'profile-wl', twitchId: id },
      })
      await askWinLoss(stage, page, {})
      await askWinLoss(stage, page, { statsDays: 7 })
      add(stage, SETTINGS, { key: 'wlStatsDays', value: 5 })
    })
  }),
  live('stale game', async (stage) => {
    await enter(stage)
    await stage.step(
      'nothing for 75 seconds',
      () => {
        // The time that passes is what matters.
      },
      { isTimed: false, wait: 92_000 }
    )
  }),
]
sockets[1].slow = true

const alone: Scenario[] = [
  {
    alone: true,
    name: 'Redis outage',
    run: async (stage) => {
      await connectOverlay(stage)
      const game = await enter(stage)
      const { redis, redisName } = stage.world
      await stage.step('down', async () => {
        await stopContainer(redisName, 0)
        await stage.settle(500)
        await post(stage, game.next())
        await post(stage, game.next({ player: { kills: 1 } }))
        await say(stage, '!ping')
        await stage.request('/')
      })
      await stage.step(
        'back without its data',
        async () => {
          await resumeContainer(redisName)
          await until('Redis', () => (redis?.isReady === true ? true : null))
          await stage.settle(2000)
          await post(stage, game.next())
          await post(stage, game.next())
        },
        SPOKEN
      )
      await stage.step(
        'won',
        async () => {
          await post(stage, game.next({ map: { radiant_score: 9, win_team: 'radiant' } }))
        },
        SPOKEN
      )
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner)
    },
  },
  {
    alone: true,
    name: 'restart during a match',
    run: async (stage) => {
      const game = await enter(stage)
      await stage.step('unknown token', async () => {
        await post(stage, { auth: { token: 'nobody' } })
      })
      await stage.step('restart', async () => {
        await stage.world.restart(async () => {
          const response = await fetch(`http://${stage.world.address}/`)
          return response.ok
        })
        await stage.settle(1000)
      })
      await stage.step(
        'goes on',
        async () => {
          await connectOverlay(stage)
          await post(stage, { auth: { token: 'nobody' } })
          await post(stage, game.next())
          await post(stage, game.next())
        },
        SPOKEN
      )
      await stage.step(
        'won',
        async () => {
          await post(stage, game.next({ map: { radiant_score: 9, win_team: 'radiant' } }))
        },
        SPOKEN
      )
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner)
    },
  },
  {
    alone: true,
    name: 'database outage',
    run: async (stage) => {
      const game = startGame(stage.owner)
      stage.fakes.failDatabase({ body: { code: '57P01', message: 'shutting down' }, status: 400 })
      await stage.step('first packet', async () => {
        await post(stage, game.enter(PLAYING))
      })
      await stage.step('database back', async () => {
        stage.fakes.failDatabase(null)
        await post(stage, game.next())
      })
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner)
    },
  },
  {
    alone: true,
    name: 'number of connections',
    run: async (stage) => {
      await connectOverlay(stage)
      await say(stage, '!count')
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner)
    },
  },
  {
    alone: true,
    name: 'periodic checks',
    run: async (stage) => {
      await connectOverlay(stage)
      await stage.step(
        'five minutes',
        () => {
          const newer = { patch_name: '7.41', patch_number: '7.41', patch_timestamp: 1_999_999_999 }
          stage.fakes.upstreams.patches.push(newer)
        },
        { wait: 312_000 }
      )
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner)
      const { userId } = channelOf(owner)
      const match = { created_at: ago(1_800_000), updated_at: ago(900_000), userId }
      const hero = { hero_name: 'npc_dota_hero_invoker', myTeam: 'radiant' }
      const own = { ...match, ...hero, steam32Id: numbersOf(owner).steam32 }
      fakes.database.seed('matches', { ...own, matchId: '6000000001' })
      fakes.database.seed('matches', { ...own, lobby_type: 7, matchId: '6000000002', won: true })
      fakes.recorder.own(owner, ['6000000001', '6000000002'])
      fakes.steam.answers.set('getMatchMinimalDetails', ([request]) => {
        const isSecond = JSON.stringify(request).includes('6000000002')
        const { steam32 } = numbersOf(owner)
        const player = { account_id: steam32, hero_id: 74, team_number: 0 }
        const scores = { dire_score: 40, game_mode: 22, lobby_type: 7, radiant_score: 12 }
        const second = { ...scores, match_id: 6_000_000_002, match_outcome: 3, players: [player] }
        return [null, { matches: isSecond ? [second] : [] }]
      })
    },
    slow: true,
  },
]

export const service: Scenario[] = [...changes, ...sockets, ...alone]
