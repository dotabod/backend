import type { Fakes } from '../fakes/index.js'
import { EMPTY, item, STATE, steam64 } from '../game.js'
import type { Game } from '../game.js'
import { asText, rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import type { Scenario, Stage } from '../stage.js'
import { channelOf } from './accounts.js'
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

const MINUTE = 60
const INVOKER = 'npc_dota_hero_invoker'
const MINIMAL_DETAILS = 'getMatchMinimalDetails'

const midas = (charges: number): Row => item('hand_of_midas', { charges })

type Send = (packet: Row) => Promise<void>
interface Setup {
  mmr?: number
  settings?: Row
  slow?: boolean
  tier?: string
}

/** A scenario with an overlay and a game. `send` posts one packet. */
const playing = (
  name: string,
  run: (stage: Stage, game: Game, send: Send) => Promise<void>,
  { slow, ...setup }: Setup = {}
): Scenario => ({
  name,
  run: async (stage) => {
    await connectOverlay(stage)
    await run(stage, startGame(stage.owner), async (packet) => {
      await post(stage, packet)
    })
  },
  seed: (fakes, owner) => {
    seedStreamer(fakes, owner, setup)
  },
  slow,
})

const clock = (seconds: number, more: Row = {}): Row => ({
  map: { clock_time: seconds, game_state: STATE.playing, game_time: seconds + 90, ...more },
})

/** Enters a running match and waits until the bet is open. */
const enter = async (stage: Stage, game: Game, send: Send, at = 300, more: Row = {}) => {
  await stage.step(
    'entered',
    async () => {
      await send(game.enter({ ...clock(at), ...more }))
      await send(game.next())
      await send(game.next())
    },
    SPOKEN
  )
}

const UNKNOWN_MATCH: Json = { last_match: true, matches: [] }

const answerDetails = (
  { steam }: Fakes,
  answers: Map<string, Json>,
  fallback: Json = UNKNOWN_MATCH
): void => {
  steam.answers.set(MINIMAL_DETAILS, ([request]) => {
    const matchId = asText(rowSchema.safeParse(request).data?.match_id ?? '')
    return [null, answers.get(matchId) ?? fallback]
  })
}

const details = new Map<string, Json>()
/** Sets what Steam knows about the match of a scenario. */
const setResult = (fakes: Fakes, owner: string, outcome: number, more: Row = {}): void => {
  const { accounts, matchId } = numbersOf(owner)
  const number = BigInt(matchId)
  const players = accounts.map((account, slot) => ({
    account_id: account,
    assists: slot,
    deaths: 3,
    hero_id: slot === 0 ? 74 : slot,
    kills: 10 - slot,
    player_slot: slot < 5 ? slot : 123 + slot,
    team_number: slot < 5 ? 0 : 1,
  }))
  const match = {
    dire_score: 21,
    game_mode: 22,
    lobby_type: 7,
    match_id: {
      high: Number(number / 4_294_967_296n),
      low: Number(BigInt.asIntN(32, number)),
      unsigned: true,
    },
    match_outcome: outcome,
    players,
    radiant_score: 33,
    ...more,
  }
  details.set(matchId, { last_match: true, matches: [match] })
  answerDetails(fakes, details)
}

const event = (type: string, time: number, more: Row = {}): Row => ({
  event_type: type,
  game_time: time,
  ...more,
})

const results: Scenario[] = [
  playing('won match', async (stage, game, send) => {
    await stage.step('picking', async () => {
      await send(game.next())
      await send(game.next({ hero: { id: 74, name: '' } }))
      await send(game.next({ hero: { id: 74, name: INVOKER } }))
    })
    await stage.step('strategy time', async () => {
      const wearables = { wearable0: 5867, wearable1: 23_683, wearable2: 98 }
      await send(game.next({ map: { game_state: STATE.strategy }, wearables }))
    })
    await stage.step(
      'loaded',
      async () => {
        await send(game.enter({ map: { clock_time: -60, game_state: STATE.preGame } }))
        await send(game.next())
        await send(game.next())
      },
      SPOKEN
    )
    await stage.step('horn', async () => {
      await send(game.next(clock(0)))
      await send(game.next({ player: { last_hits: 3 } }))
    })
    await stage.step(
      'scores',
      async () => {
        const player = { assists: 9, deaths: 2, kills: 11 }
        await send(game.next({ ...clock(1500, { dire_score: 12, radiant_score: 30 }), player }))
        await send(game.next({ map: { game_state: STATE.postGame, win_team: 'radiant' } }))
      },
      SPOKEN
    )
    await stage.step('left', async () => {
      await send(game.leave())
    })
  }),
  playing(
    'lost match on the other team',
    async (stage, game, send) => {
      await enter(stage, game, send, 900, { player: { team_name: 'dire' } })
      await stage.step(
        'lost',
        async () => {
          await send(game.next({ map: { dire_score: 5, radiant_score: 40 } }))
          await send(game.next({ map: { win_team: 'radiant' } }))
        },
        SPOKEN
      )
    },
    { settings: { onlyParty: true } }
  ),
  {
    name: 'new Steam account',
    run: async (stage) => {
      await connectOverlay(stage)
      const game = startGame(stage.owner)
      const send = async (packet: Row): Promise<void> => {
        await post(stage, packet)
      }
      await enter(stage, game, send)
      await say(stage, '!mmr')
      const [, second] = numbersOf(stage.owner).accounts
      await stage.step('second account', async () => {
        const account = { accountid: String(second), steamid: steam64(second) }
        await send(game.next({ player: account }))
        await send(game.next())
      })
      await say(stage, '!mmr')
    },
    seed: (fakes, owner) => {
      seedStreamer(fakes, owner, { mmr: null, user: { mmr: 2500 } })
    },
  },
  playing('match without scores', async (stage, game, send) => {
    await enter(stage, game, send)
    await stage.step(
      'ended at 0-0',
      async () => {
        await send(game.next({ map: { win_team: 'dire' } }))
      },
      SPOKEN
    )
  }),
  playing('winner missing from the changes', async (stage, game, send) => {
    await enter(stage, game, send)
    await stage.step(
      'full packet without changes',
      async () => {
        await send(game.next({ map: { dire_score: 9, radiant_score: 8 } }))
        const packet = game.next({ map: { game_state: STATE.postGame, win_team: 'dire' } })
        delete packet.added
        delete packet.previously
        await send(packet)
      },
      SPOKEN
    )
  }),
  playing('hero swap', async (stage, game, send) => {
    await enter(stage, game, send, -30)
    await stage.step(
      'swapped',
      async () => {
        await send(game.next({ hero: { id: 1, name: 'npc_dota_hero_antimage' } }))
      },
      { wait: 16_000 }
    )
  }),
  playing('next match without an end', async (stage, game, send) => {
    await enter(stage, game, send)
    await stage.step(
      'other match',
      async () => {
        const map = { clock_time: -20, matchid: '7999999999' }
        await send(game.next({ map }))
        await send(game.next())
        await send(game.next())
      },
      SPOKEN
    )
  }),
  playing(
    'bets turned off',
    async (stage, game, send) => {
      await enter(stage, game, send)
      await stage.step(
        'won',
        async () => {
          await send(game.next({ map: { radiant_score: 10, win_team: 'radiant' } }))
        },
        SPOKEN
      )
    },
    { settings: { bets: false, 'mmr-tracker': false } }
  ),
  playing(
    'own bet texts and a stream delay',
    async (stage, game, send) => {
      await stage.step(
        'entered',
        async () => {
          await send(game.enter(clock(10)))
          await send(game.next())
          await send(game.next())
        },
        { wait: 11_500 }
      )
    },
    {
      settings: {
        // The dashboard stores some durations as text.
        betsInfo: { duration: '90', no: 'Never', title: 'Can [heroname] do it?', yes: 'Sure' },
        streamDelay: 3000,
      },
    }
  ),
  playing(
    'bet title that moderation flags',
    async (stage, game, send) => {
      stage.fakes.upstreams.flagged.add('zebracorn')
      await enter(stage, game, send)
    },
    { settings: { betsInfo: { duration: 90, no: 'No', title: 'Zoo zebracorn day', yes: 'Yes' } } }
  ),
  playing('prediction refused', async (stage, game, send) => {
    const { id } = channelOf(stage.owner)
    const message = 'channel points not enabled'
    stage.fakes.twitch.plan('POST predictions', id, [{ body: { message }, status: 403 }])
    await enter(stage, game, send)
  }),
  playing('prediction already open', async (stage, game, send) => {
    const { id } = channelOf(stage.owner)
    const message = 'prediction event already active, only one allowed at a time'
    stage.fakes.twitch.plan('POST predictions', id, [{ body: { message }, status: 400 }])
    await enter(stage, game, send)
  }),
]

const exits: Scenario[] = [
  playing('early exit with a result', async (stage, game, send) => {
    setResult(stage.fakes, stage.owner, 3)
    await enter(stage, game, send)
    await stage.step(
      'left',
      async () => {
        const player = { deaths: 4, kills: 3 }
        await send(game.next({ map: { dire_score: 9, radiant_score: 4 }, player }))
        await send(game.leave())
      },
      SPOKEN
    )
  }),
  playing('early exit from an unscored match', async (stage, game, send) => {
    setResult(stage.fakes, stage.owner, 65)
    await enter(stage, game, send)
    await stage.step(
      'left',
      async () => {
        await send(game.next({ map: { dire_score: 1 } }))
        await send(game.leave())
      },
      SPOKEN
    )
  }),
  playing('early exit and return', async (stage, game, send) => {
    answerDetails(stage.fakes, details)
    await enter(stage, game, send)
    await stage.step('left', async () => {
      await send(game.next({ map: { dire_score: 1 } }))
      await send(game.leave())
    })
    const again = startGame(stage.owner)
    await stage.step(
      'back and won',
      async () => {
        await send(again.enter(clock(400, { radiant_score: 20 })))
        await send(again.next())
        await send(again.next({ map: { win_team: 'radiant' } }))
      },
      SPOKEN
    )
  }),
  playing(
    'early exit of a high MMR player',
    async (stage, game, send) => {
      setResult(stage.fakes, stage.owner, 2)
      await enter(stage, game, send)
      await stage.step(
        'left',
        async () => {
          await send(game.next({ map: { dire_score: 11, radiant_score: 14 } }))
          await send(game.leave())
        },
        SPOKEN
      )
      await say(stage, '!unresolved')
      await stage.step(
        'resolved by a moderator',
        async () => {
          await say(stage, '!won', 'mod')
        },
        SPOKEN
      )
      await say(stage, '!won')
      await say(stage, '!lost')
      await say(stage, `!lost ${numbersOf(stage.owner).matchId}`)
      await say(stage, '!won 1')
      await say(stage, '!won text')
      await say(stage, '!recent')
    },
    { mmr: 9000 }
  ),
  playing(
    'early exit without a result',
    async (stage, game, send) => {
      answerDetails(stage.fakes, details)
      await enter(stage, game, send)
      await stage.step(
        'five attempts',
        async () => {
          await send(game.next({ map: { dire_score: 1 } }))
          await send(game.leave())
        },
        { wait: 160_000 }
      )
    },
    { slow: true }
  ),
]

const events: Scenario[] = [
  playing('Roshan and Aegis', async (stage, game, send) => {
    await enter(stage, game, send, 1200)
    const roshan = event('roshan_killed', 1300, { killed_by_team: 'dire', killer_player_id: 7 })
    await stage.step(
      'Roshan',
      async () => {
        await send(game.next({ ...clock(1210), events: [roshan] }))
        await send(game.next({ events: [roshan] }))
      },
      SPOKEN
    )
    await say(stage, '!rosh')
    const aegis = event('aegis_picked_up', 1305, { player_id: 0, snatched: false })
    await stage.step(
      'Aegis',
      async () => {
        await send(game.next({ events: [roshan, aegis] }))
      },
      SPOKEN
    )
    await say(stage, '!aegis')
    await stage.step('overlay connects during the timers', async () => {
      const auth = { token: channelOf(stage.owner).userId }
      await stage.connect('second overlay', 5120, { auth })
    })
    await stage.step('dies with it', async () => {
      await send(game.next({ hero: { alive: false, respawn_seconds: 40 } }))
      await send(game.next({ hero: { alive: true, respawn_seconds: 0 } }))
    })
    await stage.step(
      'taken by an enemy and denied',
      async () => {
        const again = event('roshan_killed', 1400, { killed_by_team: 'dire', killer_player_id: 7 })
        const snatched = event('aegis_picked_up', 1401, { player_id: 6, snatched: true })
        const denied = event('aegis_denied', 1402, { player_id: 3 })
        await send(game.next({ events: [again, snatched, denied] }))
      },
      SPOKEN
    )
    await stage.step('the holder is killed', async () => {
      await send(game.next({ player: { kill_list: { victimid_6: 1 }, kills: 1 } }))
    })
  }),
  playing('tips and bounties', async (stage, game, send) => {
    await enter(stage, game, send, 5)
    await stage.step(
      'tips',
      async () => {
        const tip = (time: number, from: number, to: number) =>
          event('tip', time, { receiver_player_id: to, sender_player_id: from, tip_amount: 50 })
        await send(game.next({ events: [tip(101, 0, 6), tip(102, 6, 0), tip(103, 2, 3)] }))
      },
      SPOKEN
    )
    await stage.step(
      'bounties',
      async () => {
        const bounty = (time: number, player: number, team: string) =>
          event('bounty_rune_pickup', time, {
            bounty_value: 40,
            player_id: player,
            team,
            team_gold: 200,
          })
        const runes = [bounty(110, 0, 'radiant'), bounty(111, 0, 'radiant')]
        await send(game.next({ events: [...runes, bounty(112, 7, 'dire')] }))
      },
      { wait: 25_000 }
    )
  }),
  playing('other events', async (stage, game, send) => {
    await enter(stage, game, send)
    const generic = (time: number, type: string, more: Row = {}) =>
      event('generic_event', time, { data: JSON.stringify({ type, ...more }) })
    await stage.step(
      'smoke of a teammate',
      async () => {
        const smoke = { playerid1: 3 }
        await send(game.next({ events: [generic(500, 'CHAT_MESSAGE_SMOKE_ACTIVATED', smoke)] }))
      },
      { wait: 12_500 }
    )
    await stage.step(
      'other smokes',
      async () => {
        const own = generic(600, 'CHAT_MESSAGE_SMOKE_ACTIVATED', { playerid1: 0 })
        const enemy = generic(601, 'CHAT_MESSAGE_SMOKE_ACTIVATED', { playerid1: 8 })
        const nothing = generic(602, 'CHAT_MESSAGE_TOWER_KILL')
        const broken = event('generic_event', 603, { data: '{' })
        const unknown = event('new_event', 604)
        await send(game.next({ events: [own, enemy, nothing, broken, unknown] }))
        await send(game.next({ hero: { smoked: true } }))
      },
      SPOKEN
    )
    await stage.step(
      'paused',
      async () => {
        await send(game.next({ map: { paused: true } }))
        await send(game.next({ map: { paused: false } }))
      },
      SPOKEN
    )
  }),
  playing('kills and deaths', async (stage, game, send) => {
    await enter(stage, game, send)
    await stage.step(
      'first blood with a full wand',
      async () => {
        const wand = item('magic_wand', { charges: 17 })
        const items = { slot0: wand, slot1: item('faerie_fire'), slot2: item('cheese') }
        await send(game.next({ items }))
        await send(game.next({ map: { dire_score: 1 }, player: { deaths: 1 } }))
      },
      SPOKEN
    )
    await stage.step(
      'streak',
      async () => {
        await inTurn(
          [1, 2, 3, 4, 5].map((kills) => async () => {
            await send(game.next({ player: { kill_streak: kills, kills } }))
          })
        )
      },
      { wait: 25_000 }
    )
    await stage.step(
      'streak lost',
      async () => {
        await send(game.next({ player: { deaths: 2, kill_streak: 0 } }))
      },
      SPOKEN
    )
  }),
  playing('Midas reminder', async (stage, game, send) => {
    await enter(stage, game, send)
    await stage.step('unused', async () => {
      await send(game.next({ items: { slot0: midas(2) } }))
      await send(game.next())
    })
    await stage.step(
      'after ten seconds',
      async () => {
        await stage.settle(10_500)
        await send(game.next())
      },
      SPOKEN
    )
    await stage.step(
      'used',
      async () => {
        await send(game.next({ items: { slot0: midas(1) } }))
      },
      SPOKEN
    )
  }),
  playing('scroll reminder', async (stage, game, send) => {
    await enter(stage, game, send)
    await stage.step('no scroll', async () => {
      await send(game.next({ items: { teleport0: EMPTY } }))
    })
    await stage.step(
      'after thirty seconds',
      async () => {
        await stage.settle(30_500)
        await send(game.next())
        await send(game.next())
      },
      SPOKEN
    )
    await stage.step(
      'bought',
      async () => {
        await send(game.next({ items: { teleport0: item('tpscroll', { charges: 1 }) } }))
      },
      SPOKEN
    )
  }),
  playing(
    'treads and neutral items',
    async (stage, game, send) => {
      await enter(stage, game, send, 14 * MINUTE)
      await stage.step('treads', async () => {
        await send(game.next({ items: { slot0: item('power_treads') } }))
        await send(game.next({ hero: { mana: 400, max_mana: 423 } }))
        await send(game.next({ hero: { mana: 200, max_mana: 303 } }))
      })
      await stage.step(
        'second tier',
        async () => {
          await send(game.next(clock(15 * MINUTE)))
          await send(game.next(clock(15 * MINUTE + 1)))
        },
        SPOKEN
      )
      await stage.step(
        'won',
        async () => {
          await send(game.next({ map: { radiant_score: 9, win_team: 'radiant' } }))
        },
        SPOKEN
      )
    },
    { settings: { chatters: { neutralItems: { enabled: true } } } }
  ),
  playing(
    'chat in the game',
    async (stage, game, send) => {
      await enter(stage, game, send)
      const line = (time: number, player: number, message: string) =>
        event('chat_message', time, { channel_type: 11, message, player_id: player })
      await stage.step(
        'several languages',
        async () => {
          const foreign = [line(500, 1, 'привет как дела'), line(501, 1, 'идем мид')]
          const english = line(502, 2, 'where are you going guys')
          const spanish = line(503, 7, 'vamos a la línea del medio ahora')
          await send(game.next({ events: [...foreign, english, spanish, line(504, 3, 'gg')] }))
        },
        { wait: 6000 }
      )
    },
    { settings: { autoTranslate: true, translateOnOverlay: true, translationLanguage: 'en' } }
  ),
  playing(
    'free tier',
    async (stage, game, send) => {
      await enter(stage, game, send, 1200)
      await stage.step(
        'Roshan and a win',
        async () => {
          const roshan = event('roshan_killed', 1300, { killed_by_team: 'dire' })
          await send(game.next({ events: [roshan] }))
          await send(game.next({ map: { radiant_score: 9, win_team: 'radiant' } }))
        },
        SPOKEN
      )
    },
    { tier: 'FREE' }
  ),
  playing(
    'clips of a high MMR player',
    async (stage, game, send) => {
      await stage.step('draft', async () => {
        await send(game.next({ map: { game_state: STATE.draft } }))
      })
      await stage.step(
        'strategy time and clips',
        async () => {
          const map = { game_state: STATE.strategy }
          await send(game.next({ hero: { id: 74, name: INVOKER }, map }))
          await send(game.enter({ map: { clock_time: 1, game_state: STATE.playing } }))
        },
        { wait: 90_000 }
      )
    },
    { mmr: 9000, slow: true }
  ),
]

export const matches: Scenario[] = [...results, ...exits, ...events]
