import { item, STATE } from '../game.js'
import type { Row } from '../json.js'
import type { Scenario } from '../stage.js'
import { channelOf } from './accounts.js'
import {
  change,
  connectOverlay,
  inTurn,
  post,
  seedStreamer,
  SPOKEN,
  startGame,
} from './dota-stage.js'

const ORIGIN = 'https://dotabod.com'
const JSON_HEADERS = { 'Content-Type': 'application/json' }

export const intake: Scenario[] = [
  {
    name: 'offline streamer',
    run: async (stage) => {
      const game = startGame(stage.owner)
      await connectOverlay(stage)
      const playing = { map: { clock_time: 100, game_state: STATE.playing } }
      await stage.step('packet while offline', async () => {
        await post(stage, game.enter(playing))
      })
      await stage.step('goes online', () => {
        const values = { stream_online: true, stream_start_date: new Date().toISOString() }
        change(stage, 'users', values)
      })
      await stage.step(
        'packet while online',
        async () => {
          await post(stage, game.next({ items: { slot0: item('blink') } }))
          await post(stage, game.next())
        },
        SPOKEN
      )
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner, { user: { stream_online: false } })
    },
  },
  {
    name: 'refused packets',
    run: async (stage) => {
      const send = async (body: string, more: Record<string, string> = {}) =>
        await stage.request('/', { body, headers: { ...JSON_HEADERS, ...more }, method: 'POST' })
      await stage.step('unknown token', async () => {
        await post(stage, { auth: { token: 'nobody' }, map: {} })
        await post(stage, { auth: { token: 'nobody' }, map: {} })
      })
      await stage.step('no token', async () => {
        await Promise.all([
          post(stage, {}),
          post(stage, { auth: {} }),
          post(stage, { auth: { token: '' } }),
          post(stage, { auth: { token: 7 } }),
          post(stage, []),
        ])
      })
      await stage.step('malformed', async () => {
        await inTurn([
          async () => await send('{'),
          async () => await send('7'),
          async () => await send('null'),
          async () => await send(''),
          async () => await send(`{"a":"${'x'.repeat(1_048_600)}"}`),
        ])
      })
      await stage.step('through the slower path', async () => {
        await inTurn([
          async () => await send('{', { Origin: ORIGIN }),
          async () => await send('{}', { Origin: ORIGIN }),
          async () => await send('{}', { Origin: 'https://other.example' }),
          async () => await send('a=1', { 'Content-Type': 'application/x-www-form-urlencoded' }),
          async () => await send('{}', { 'Content-Type': 'application/json; charset=utf-8' }),
          async () => await send('text', { 'Content-Type': 'text/plain' }),
        ])
      })
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner)
    },
  },
  {
    name: 'pages',
    run: async (stage) => {
      const { id, userId } = channelOf(stage.owner)
      const resubscribe = async (body: Row) =>
        await stage.request('/resubscribe', {
          body: JSON.stringify(body),
          headers: JSON_HEADERS,
          method: 'POST',
        })
      await stage.step('status', async () => {
        await stage.request('/')
        await stage.request('/', { headers: { Origin: ORIGIN } })
        await stage.request('/missing')
        await stage.request('/diagnostics/payload')
      })
      await stage.step('tooltips without a game', async () => {
        await stage.request('/tooltips/abc')
        await stage.request('/tooltips/999999')
        await stage.request(`/tooltips/${id}`)
      })
      await stage.step('tooltips in a game', async () => {
        const game = startGame(stage.owner)
        const playing = { map: { clock_time: 100, game_state: STATE.playing } }
        await post(stage, game.enter(playing))
        await stage.request(`/tooltips/${id}`)
      })
      await stage.step('resubscribe', async () => {
        await resubscribe({})
        await resubscribe({ token: 'nobody' })
        await resubscribe({ token: userId })
        await resubscribe({ token: userId })
      })
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner)
    },
  },
]
