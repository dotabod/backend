import type { Fakes } from '../fakes/index.js'
import { HERO, item, PLAYER, STATE, steam64 } from '../game.js'
import { asText, rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import type { Scenario, Stage } from '../stage.js'
import type { World } from '../world.js'
import { ago, channelOf } from './accounts.js'
import {
  connectOverlay,
  inTurn,
  numbersOf,
  post,
  say,
  seedStreamer,
  SPOKEN,
  startGame,
} from './dota-stage.js'

const HEROES = [74, 1, 2, 3, 4, 5, 6, 7, 8, 9]
const MINUTE_MS = 60_000

/** Reads texts that are separated by bars. */
const readList = (list: string): string[] => list.split('|').map((text) => text.trim())

/** Commands that only answer. The state of the channel decides what they say. */
const QUESTIONS =
  readList(`!aghs | !aghs 2 | !aghs blue | !aghs invoker | !apm | !avg | !commands | !d2pt |
  !d2pt 3 | !delay | !dotabod | !dotabuff | !dotabuff 2 | !friends | !geo | !gm |
  !gpm | !gpm 2 | !hero | !hero pudge | !hero 2 | !hero nonsense | !innate |
  !innate 2 | !items | !items 2 | !lg | !lgs | !locale | !match | !mmr |
  !mmr boss | !mmr @nobody | !np | !opendota | !opendota 2 | !ping | !profile |
  !profile 2 | !ranked | !recent | !rosh | !set | !shard | !shard 2 | !smurfs |
  !song | !specs | !stats | !stats 2 | !steam | !streamers | !td | !unresolved |
  !version | !wp | !wl | !xpm | !xpm 2 | !only | !nonsense | hello | !`)

type Enter = (stage: Stage) => Promise<void>

interface State {
  mmr?: number | null
  /** Brings the channel into the state. */
  enter?: Enter
  name: string
  prepare?: (world: World, owner: string) => Promise<void>
  seed?: (fakes: Fakes, owner: string) => void
  settings?: Row
  tier?: string
  user?: Row
}

const enterMatch =
  (changes: Row = {}) =>
  async (stage: Stage): Promise<void> => {
    const game = startGame(stage.owner)
    await stage.step(
      'match',
      async () => {
        const map = { clock_time: 1200, game_state: STATE.playing, game_time: 1290 }
        const player = { commands_issued: 5000, gold_from_creep_kills: 3000, gpm: 512, xpm: 640 }
        const slots = {
          slot0: item('blink'),
          slot1: item('ultimate_scepter'),
          slot2: item('boots'),
        }
        await post(stage, game.enter({ items: slots, map, player }))
        await post(stage, game.next())
        await post(stage, game.next(changes))
      },
      SPOKEN
    )
  }

const teams = (describe: (slot: number) => Row): Row => {
  const side = (from: number) =>
    Object.fromEntries([0, 1, 2, 3, 4].map((at) => [`player${from + at}`, describe(from + at)]))
  return { team2: side(0), team3: side(5) }
}

/** Ten players as Dota sends them to a spectator. */
const enterSpectating = async (stage: Stage): Promise<void> => {
  const { accounts, matchId } = numbersOf(stage.owner)
  const slots = { slot0: item('blink'), slot1: { name: 'empty' }, teleport0: item('tpscroll') }
  await stage.step(
    'spectating',
    async () => {
      const packet = {
        auth: { token: channelOf(stage.owner).userId },
        hero: teams((slot) => ({
          ...HERO,
          id: HEROES[slot],
          level: 12,
          selected_unit: slot === 6,
        })),
        items: teams(() => slots),
        map: {
          clock_time: 900,
          customgamename: '',
          dire_score: 10,
          game_state: STATE.playing,
          game_time: 990,
          matchid: matchId,
          paused: false,
          radiant_score: 11,
          win_team: 'none',
        },
        player: teams((slot) => ({
          ...PLAYER,
          accountid: String(accounts[slot]),
          gpm: 400 + slot,
          kills: slot,
          net_worth: 9000 + slot,
          steamid: steam64(accounts[slot]),
          team_name: slot < 5 ? 'radiant' : 'dire',
          xpm: 500 + slot,
        })),
        provider: { appid: 570, name: 'Dota 2', timestamp: 1, version: 47 },
      }
      await post(stage, packet)
      await post(stage, packet)
    },
    { wait: 1000 }
  )
}

const history = ({ database }: Fakes, owner: string): void => {
  const { userId } = channelOf(owner)
  const { steam32 } = numbersOf(owner)
  const rows: Row[] = [
    { hero_name: 'npc_dota_hero_pudge', lobby_type: 7, won: true },
    { hero_name: 'npc_dota_hero_pudge', lobby_type: 7, won: false },
    { hero_name: 'npc_dota_hero_axe', is_party: true, lobby_type: 7, won: true },
    { hero_name: 'npc_dota_hero_invoker', is_doubledown: true, lobby_type: 0, won: true },
    { hero_name: 'npc_dota_hero_lina', lobby_type: null, radiant_score: 3, won: null },
  ]
  for (const [index, row] of rows.entries()) {
    const kda = { assists: index, deaths: 2, duration: 1800, kills: 7 }
    const start = (index + 1) * 8 * MINUTE_MS
    database.seed('matches', {
      created_at: ago(start),
      dire_score: 20,
      kda,
      matchId: `70000${numbersOf(owner).chatter}${index}`,
      myTeam: 'radiant',
      radiant_score: 30,
      steam32Id: steam32,
      updated_at: ago(start - 5 * MINUTE_MS),
      userId,
      ...row,
    })
  }
  const adjustment = { delta: 2, lobby_type: 7, user_id: userId, won: true }
  database.seed('win_loss_adjustments', { ...adjustment, id: numbersOf(owner).steam32 })
}

const storeGame =
  (part: 'players' | 'teams') =>
  async ({ mongo }: World, owner: string): Promise<void> => {
    const { accounts, matchId } = numbersOf(owner)
    const serverId = `9000${matchId}`
    const match = { game_mode: 22, lobby_type: 7, match_id: matchId, server_steam_id: serverId }
    const players = accounts.map((accountid, slot) => ({ accountid, heroid: HEROES[slot] }))
    const team = (from: number) => ({
      players: players.slice(from, from + 5).map((player, index) => ({
        ...player,
        playerid: from + index,
        team_slot: index,
      })),
    })
    const roster = part === 'players' ? { players } : { teams: [team(0), team(5)] }
    const createdAt = new Date()
    const game = { average_mmr: 5123, createdAt, match, spectators: 321, ...roster }
    await mongo?.collection('delayedGames').insertOne(game)
    await mongo?.collection('notablePlayers').insertMany([
      { account_id: accounts[1], channel: null, country_code: 'UA', name: 'Famous' },
      { account_id: accounts[2], channel: channelOf(owner).id, name: 'Local hero' },
      { account_id: accounts[3], channel: 'other channel', name: 'Hidden' },
    ])
  }

/** The accounts in each match that Steam has live numbers for. */
const stats = new Map<string, number[]>()

const serveStats = ({ steam }: Fakes, owner: string): void => {
  const { accounts, matchId: ownMatch } = numbersOf(owner)
  stats.set(ownMatch, accounts)
  steam.answers.set('getRealTimeStats', ([request]) => {
    const matchId = asText(rowSchema.safeParse(request).data?.match_id ?? '')
    const known = stats.get(matchId)
    if (known === undefined) {
      return ['Match not found', null]
    }
    const team = (from: number) => ({
      players: known.slice(from, from + 5).map((accountid, index) => ({
        accountid,
        assists_count: 3,
        death_count: index,
        denies_count: 4,
        gold: 900,
        heroid: HEROES[from + index],
        kill_count: from,
        level: 11,
        lh_count: 120,
        net_worth: 9500,
        playerid: from + index,
        team_slot: index,
      })),
    })
    return [null, { match: { match_id: matchId }, teams: [team(0), team(5)] } satisfies Json]
  })
}

const visionHero = (slot: number): Row => ({
  hero_id: HEROES[slot],
  hero_localized_name: `Hero ${slot}`,
  hero_name: 'npc_dota_hero_any',
  match_score: 0.9 - slot / 100,
  player_id: slot,
  player_name: `Name ${slot}`,
  position: slot,
  rank: 100 + slot,
  team: slot < 5 ? 'Radiant' : 'Dire',
  variant: 'base',
})

const serveVision =
  (body: Row) =>
  ({ upstreams }: Fakes, owner: string): void => {
    const { matchId } = numbersOf(owner)
    const reply = { body: { match_id: matchId, ...body }, status: 200 }
    // The first answer is the one of a proxy during a restart.
    upstreams.visionMatches.set(matchId, [{ status: 502 }, reply])
  }

const nothing: Enter = async () => {
  // The channel is in this state from the start.
}

const states: State[] = [
  { name: 'offline', user: { stream_online: false } },
  { name: 'online without a game', seed: history, settings: { streamDelay: 5000 } },
  {
    enter: enterMatch(),
    name: 'in a match',
    seed: history,
    settings: { commandLastFm: true, lastFmUsername: 'listener', wlStatsDays: 7 },
  },
  {
    enter: enterMatch(),
    name: 'in a match that Steam broadcasts',
    prepare: storeGame('players'),
    seed: serveStats,
  },
  {
    enter: enterMatch(),
    name: 'in a match with known teams',
    prepare: storeGame('teams'),
    settings: { streamersNpSuffix: true },
  },
  {
    enter: enterMatch(),
    mmr: 9000,
    name: 'in a match seen by Vision',
    seed: serveVision({ heroes: HEROES.map((_, slot) => visionHero(slot)) }),
  },
  {
    enter: enterMatch(),
    mmr: 9000,
    name: 'in a match with names only',
    seed: serveVision({ draft_player_order: ['One', null, 'Two', ' '], heroes_status: 'waiting' }),
  },
  {
    enter: enterMatch(),
    mmr: 9000,
    name: 'in a match without clips',
    settings: { disableAutoClipping: true },
  },
  { enter: enterSpectating, name: 'spectating' },
  {
    enter: enterMatch({ map: { customgamename: 'overthrow' } }),
    name: 'in a custom game',
  },
  {
    enter: enterMatch({ map: { customgamename: 'hero_demo', matchid: '0' } }),
    name: 'in a hero demo',
  },
  { mmr: null, name: 'without a Steam account' },
  {
    enter: enterMatch(),
    mmr: null,
    name: 'with a Steam account of someone else',
    seed: ({ database }, owner) => {
      const { steam32 } = numbersOf(owner)
      const account = { mmr: 100, steam32Id: steam32, userId: 'someone else' }
      database.seed('users', { id: 'someone else', name: 'someone' })
      database.seed('steam_accounts', account)
    },
  },
  { enter: enterMatch(), name: 'without a subscription', seed: history, tier: 'FREE' },
  { enter: enterMatch(), name: 'in Russian', seed: history, user: { locale: 'ru-RU' } },
  { enter: enterMatch(), name: 'in Portuguese', seed: history, user: { locale: 'pt-BR' } },
]

const questions = states.map(({ enter = nothing, name, prepare, seed, ...streamer }): Scenario => ({
  isStateless: true,
  name: `commands ${name}`,
  prepare,
  run: async (stage) => {
    await connectOverlay(stage)
    await enter(stage)
    await inTurn(
      QUESTIONS.map((question) => async () => {
        await say(stage, question)
      })
    )
  },
  seed: (fakes, owner) => {
    seedStreamer(fakes, owner, streamer)
    seed?.(fakes, owner)
    const song = { '#text': 'Rock &amp; Roll &#39;Band&#39;' }
    const now = { '@attr': { nowplaying: 'true' }, album: { '#text': '' }, artist: song }
    fakes.upstreams.tracks.set('listener', { recenttracks: { track: [{ ...now, name: 'Song' }] } })
  },
}))

/** Sends commands that change something, each in its own step. */
const orders = (
  name: string,
  texts: string[],
  streamer = {},
  enter: Enter = nothing
): Scenario => ({
  name,
  run: async (stage) => {
    await connectOverlay(stage)
    await enter(stage)
    await inTurn(
      texts.map((text) => async () => {
        await say(stage, text, text.startsWith('!test') ? 'admin' : 'mod')
      })
    )
  },
  seed: (fakes, owner) => {
    seedStreamer(fakes, owner, streamer)
    history(fakes, owner)
  },
})

const RANK_ONLY = { enabled: true, minimumRank: 'Legend', minimumRankTier: 50 }

const changes: Scenario[] = [
  orders(
    'commands for settings',
    readList(`!mute | !ping | !unmute | !setdelay 10 | !setdelay | !setdelay x |
  !setdelay 9999 | !beta | !beta | !only legend | !only | !only nothing |
  !only off | !only | !refresh | !modsonly | !modsonly | !pleb`)
  ),
  orders(
    'commands for the record',
    readList(`!setmmr 5000 | !setmmr | !setmmr 99999 | !setmmr 5100 1 | !mmr | !fixparty |
  !fixparty | !fixdbl | !fixdbl | !wl | !resetwl | !wl | !lgs`)
  ),
  orders('commands to leave and return', ['!toggle', '!ping', '!toggle', '!ping', '!disable']),
  orders('commands for the stream status', ['!offline', '!offline', '!online', '!online']),
  orders(
    'commands for players',
    readList(`!np add | !np add 77 Some One | !np remove | !np remove 77 | !np remove 77 |
  !test reset | !match`),
    {},
    enterMatch()
  ),
  {
    // Whispers of all channels share one slow queue.
    alone: true,
    isStateless: true,
    name: 'commands of the developers',
    run: async (stage) => {
      await enterMatch()(stage)
      await inTurn(
        readList(
          `!test user | !test subscription | !test cards | !test card 5 | !test 2m | !test logs
          | !test server | !test nonsense | !test reset`
        ).map((text) => async () => {
          await say(stage, text)
          await stage.settle(700)
        })
      )
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner)
    },
  },
  {
    name: 'permissions and waiting times',
    run: async (stage) => {
      await say(stage, '!refresh', 'viewer')
      await say(stage, '!refresh', 'subscriber')
      await say(stage, '!refresh', 'broadcaster')
      await say(stage, '!ping', 'viewer')
      await say(stage, '!ping', 'viewer')
      await say(stage, '!PING', 'mod')
      await say(stage, '!test user', 'broadcaster')
      await stage.step('after fifteen seconds', async () => {
        await stage.settle(15_200)
        await say(stage, '!ping', 'viewer')
      })
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner)
    },
  },
  {
    name: 'one viewer in a subscriber chat',
    run: async (stage) => {
      await say(stage, '!pleb', 'mod')
      await say(stage, 'hello', 'subscriber')
      await say(stage, 'hello', 'viewer')
      await say(stage, 'hello again', 'viewer')
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner)
      fakes.twitch.subscriberMode.add(channelOf(owner).id)
    },
  },
  {
    name: 'chat for ranked viewers only',
    run: async (stage) => {
      await say(stage, 'hello', 'viewer')
      await say(stage, '!ping', 'viewer')
      await say(stage, 'hello', 'mod')
      await say(stage, 'hello')
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner, { settings: { rankOnly: RANK_ONLY } })
    },
  },
  {
    name: 'channel nobody knows',
    run: async (stage) => {
      await say(stage, '!ping', 'viewer')
      await say(stage, '!ping', 'viewer')
      await say(stage, 'hello', 'viewer')
    },
  },
  {
    name: 'turned off commands',
    run: async (stage) => {
      await inTurn(
        ['!np', '!mmr', '!wl', '!ping', '!song'].map((text) => async () => {
          await say(stage, text, 'viewer')
        })
      )
    },
    seed: (fakes, owner) => {
      const settings = { commandMmr: false, commandNP: 'false', commandWL: 0 }
      seedStreamer(fakes, owner, { settings })
    },
  },
]

export const commands: Scenario[] = [...questions, ...changes]
