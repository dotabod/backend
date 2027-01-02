import { STATE } from '../game.js'
import { asText } from '../json.js'
import type { Row } from '../json.js'
import { readPackets } from './data.js'
import { edit, isOwn, MENU, parseRow, retarget, row } from './script.js'
import type { Frame, PlayOptions, Script, Target } from './script.js'

const RADIANT = 'radiant'
const STREAM_DELAY = 'streamDelay'
const NOT_SCORED = 65

/** Seconds kept of each part of a recorded match, because the waits in it are long. */
const LONGEST = new Map([
  [STATE.draft, 8],
  [STATE.picks, 10],
  [STATE.playing, 45],
  [STATE.preGame, 10],
  [STATE.strategy, 6],
])
const TEMPLATES = 40

interface Open {
  frames: Frame[]
  last: number
  match: string
  spent: Map<string, number>
}

const isUseful = ({ frames }: Open): boolean => {
  const parts = new Set(frames.map(({ state }) => row(state.map).game_state))
  return parts.size >= 4 && frames.length >= 18
}

/** Adds a packet to its match. Returns whether this match needs no more. */
const extend = (open: Open, at: number, state: Row): boolean => {
  const part = asText(row(state.map).game_state ?? '')
  const gap = Math.min(at - open.last, 2)
  const spent = (open.spent.get(part) ?? 0) + gap
  open.last = at
  open.spent.set(part, spent)
  if (spent <= (LONGEST.get(part) ?? 4)) {
    const clock = open.frames.at(-1)?.at ?? 0
    open.frames.push({ at: clock + Math.max(gap, 0.1), state })
    return false
  }
  return part === STATE.playing
}

/** Recorded matches from the choice of heroes on, by different players. */
const readTemplates = async (): Promise<Frame[][]> => {
  const open = new Map<string, Open>()
  const done: Frame[][] = []
  for await (const [at, token, body] of readPackets('packets.jsonl.zst')) {
    const fields = Object.entries(parseRow(body))
    const ignored = new Set(['added', 'auth', 'previously', 'provider'])
    const state = Object.fromEntries(fields.filter(([key]) => !ignored.has(key)))
    const match = asText(row(state.map).matchid ?? '')
    const key = token ?? ''
    if (
      isOwn(state) &&
      row(state.map).game_state === STATE.picks &&
      open.get(key)?.match !== match
    ) {
      open.set(key, { frames: [], last: at, match, spent: new Map() })
    }
    const current = open.get(key)
    if (current?.match === match && isOwn(state) && extend(current, at, state)) {
      open.delete(key)
      if (isUseful(current)) {
        done.push(current.frames)
      }
    }
    if (done.length === TEMPLATES) {
      break
    }
  }
  return done
}

interface Options extends PlayOptions {
  bets?: boolean
  /** Without the paid features. */
  isFree?: boolean
  /** A player whose matches Valve does not publish. */
  isHigh?: boolean
}

/** The start of a real match in the name of one streamer. */
interface Scene {
  end: number
  frames: Frame[]
  last: Row
  match: string
  other: string
  script: Script
  target: Target
  team: string
}

type Bend = (scene: Scene) => Frame[]
type Scenario = [name: string, bend: Bend, options?: Options]

const finish = ({ end, last }: Scene, winner: string, scores: Row = {}): Frame[] => {
  const map = { dire_score: 31, radiant_score: 42, ...scores }
  const player = { assists: 9, deaths: 4, kills: 11 }
  const before = edit(edit(last, 'map', map), 'player', player)
  const after = edit(before, 'map', { game_state: STATE.postGame, win_team: winner })
  return [
    { at: end + 1, state: before },
    { at: end + 2, state: after },
    { at: end + 3, state: after },
    { at: end + 9, state: MENU },
  ]
}

const leave = ({ end, last }: Scene): Frame[] => [
  { at: end + 1, state: edit(last, 'map', { dire_score: 12, radiant_score: 9 }) },
  { at: end + 2, state: MENU },
  { at: end + 3, state: MENU },
]

const win: Bend = (scene) => [...scene.frames, ...finish(scene, scene.team)]

/** Plays the same start again as another match, which then ends. */
const playNext = (scene: Scene, after: number, winner: string): Frame[] => {
  const { end, frames, last, target } = scene
  const match = String(Number(scene.match) + 500_000)
  const again = frames.map(({ at, state }) => ({
    at: end + after + at,
    state: retarget(state, target, match),
  }))
  const next = { ...scene, end: again.at(-1)?.at ?? end, last: retarget(last, target, match) }
  return [...again, ...finish(next, winner)]
}

/** Leaves early. Valve knows the outcome from then on, if there is one. */
const leaveWith =
  (outcomeOf: (scene: Scene) => number): Bend =>
  (scene) => {
    scene.script.act(scene.end, 'result', { match: scene.match, outcome: outcomeOf(scene) })
    return [...scene.frames, ...leave(scene)]
  }
const winnerNumber = (team: string): number => (team === RADIANT ? 2 : 3)

const endings: Scenario[] = [
  ['won', win],
  ['lost', (scene) => [...scene.frames, ...finish(scene, scene.other)]],
  ['won on the free tier', win, { isFree: true }],
  ['won with bets off', win, { bets: false }],
  ['won by a high MMR player', win, { isHigh: true }],
  [
    'ended without scores',
    (scene) => [
      ...scene.frames,
      ...finish(scene, scene.other, { dire_score: 0, radiant_score: 0 }),
    ],
  ],
  ['won in packets without changes', win, { isBare: () => true }],
  ['left, and Valve knows the result', leaveWith(({ team }) => winnerNumber(team))],
  ['left, and Valve scored nothing', leaveWith(() => NOT_SCORED)],
  ['left by a high MMR player', leaveWith(({ other }) => winnerNumber(other)), { isHigh: true }],
  [
    'left, no result, settled by a moderator',
    (scene) => {
      const { end, script, target } = scene
      for (const [index, command] of ['!unresolved', '!won', '!wl'].entries()) {
        script.chat(end + 170 + index * 5, target, command)
      }
      return [...scene.frames, ...leave(scene)]
    },
  ],
  [
    'left, came back and won',
    (scene) => {
      const back = [12, 13, 14, 15].map((after) => ({ at: scene.end + after, state: scene.last }))
      const later = { ...scene, end: scene.end + 16 }
      return [...scene.frames, ...leave(scene), ...back, ...finish(later, scene.team)]
    },
  ],
  ['next match without an end', (scene) => [...scene.frames, ...playNext(scene, 4, scene.team)]],
  [
    'won, then lost the next',
    (scene) => {
      scene.script.chat(scene.end + 12, scene.target, '!wl')
      return [...win(scene), ...playNext(scene, 14, scene.other)]
    },
  ],
]

const mixUp = (frames: Frame[]): Frame[] =>
  frames.map(({ at }, index) => {
    const step = new Map([
      [3, 1],
      [4, -1],
    ]).get(index % 5)
    return { at, state: (frames[index + (step ?? 0)] ?? frames[index]).state }
  })

const connections: Scenario[] = [
  [
    'silent for forty seconds',
    (scene) => [
      ...scene.frames,
      { at: scene.end + 41, state: scene.last },
      ...finish({ ...scene, end: scene.end + 42 }, scene.team),
    ],
  ],
  [
    'every packet twice',
    (scene) =>
      win(scene).flatMap(({ at, state }) => [
        { at, state },
        { at: at + 0.02, state },
      ]),
  ],
  ['packets in the wrong order', (scene) => mixUp(win(scene))],
  [
    'a second computer with another account',
    (scene) => {
      const other = { name: 'Someone else', steam: 1_900_000_001 }
      const match = String(Number(scene.match) + 700_000)
      const theirs = scene.frames.map(({ at, state }) => ({
        at: at + 0.5,
        state: retarget(state, other, match),
      }))
      scene.script.play(scene.target, theirs)
      return win(scene)
    },
  ],
  [
    'a new Steam account',
    (scene) => {
      const { end, script, target } = scene
      const fresh = { name: target.name, steam: 1_900_000_002 }
      script.chat(end - 4, target, '!mmr')
      return win(scene).map(({ at, state }) => ({ at, state: retarget(state, fresh) }))
    },
  ],
  [
    'stream ends and returns during the match',
    (scene) => {
      const { end, frames, script, target, team } = scene
      script.act(end - 35, 'offline', { token: target.token })
      script.act(end - 8, 'online', { token: target.token })
      return [...frames, ...finish({ ...scene, end: end + 4 }, team)]
    },
  ],
  [
    'match ends while the stream is offline',
    (scene) => {
      scene.script.act(scene.end - 22, 'offline', { token: scene.target.token })
      return win(scene)
    },
  ],
]

const refuse =
  (status: number, message: string): Bend =>
  (scene) => {
    const reply = { body: { error: 'Error', message, status }, status }
    const plan = { replies: [reply, reply, reply], route: 'POST predictions' }
    scene.script.act(-5, 'plan', { ...plan, token: scene.target.token })
    return win(scene)
  }

/** Something that happens on the website or on Twitch before the match ends. */
const during =
  (happen: (scene: Scene) => void): Bend =>
  (scene) => {
    happen(scene)
    return win(scene)
  }

const accounts: Scenario[] = [
  ['channel points are off', refuse(403, 'channel points not enabled')],
  [
    'a prediction already runs',
    refuse(400, 'prediction event already active, only one allowed at a time'),
  ],
  ['Twitch refuses predictions for a moment', refuse(503, 'Service Unavailable')],
  ['Twitch does not accept the login', refuse(401, 'Invalid OAuth token')],
  [
    'the streamer opened a prediction by hand',
    during(({ end, script, target }) => {
      script.act(end - 1, 'own prediction', { token: target.token })
    }),
  ],
  [
    'settings change',
    during(({ end, script, target }) => {
      script.set(end - 40, target, 'minimapRight', true)
      script.set(end - 35, target, 'commandDisable', true)
      script.chat(end - 30, target, '!ping')
      script.set(end - 25, target, 'commandDisable', false)
      script.chat(end - 20, target, '!ping')
      script.set(end - 15, target, 'wlStatsDays', 30)
      script.chat(end - 10, target, '!wl')
    }),
  ],
  [
    'subscription ends',
    during(({ end, script, target }) => {
      const id = `clone-${target.token}`
      script.sql(end - 20, `update subscriptions set status = 'CANCELED' where id = '${id}'`)
      script.chat(end - 14, target, '!np')
    }),
  ],
  [
    'banned',
    during(({ end, script, target }) => {
      script.sql(end - 20, `update users set banned_at = now() where id = '${target.token}'`)
      script.chat(end - 14, target, '!ping')
    }),
  ],
  [
    'login revoked and renewed',
    during(({ end, script, target }) => {
      for (const [before, isRevoked] of [
        [38, true],
        [25, false],
      ] as const) {
        script.sql(
          end - before,
          `update accounts set requires_refresh = ${isRevoked} where "userId" = '${target.token}'`
        )
        script.chat(end - before + 8, target, '!ping')
      }
    }),
  ],
  [
    'renamed on Twitch',
    during(({ end, script, target }) => {
      script.act(end - 25, 'rename', { name: 'Renamed_Streamer', token: target.token })
      script.chat(end - 15, target, '!wl')
    }),
  ],
]

const event = (type: string, time: number, more: Row = {}): Row => ({
  event_type: type,
  game_time: time,
  ...more,
})
const aegis = (time: number, player: number, snatched: boolean): Row =>
  event('aegis_picked_up', time, { player_id: player, snatched })
const roshan = (time: number, team: string, player: number): Row =>
  event('roshan_killed', time, { killed_by_team: team, killer_player_id: player })
const line = (time: number, player: number, message: string): Row =>
  event('chat_message', time, { channel_type: 11, message, player_id: player })

const item = (name: string, more: Row = {}): Row => ({
  can_cast: true,
  cooldown: 0,
  item_level: 1,
  name: `item_${name}`,
  passive: false,
  purchaser: 0,
  ...more,
})

/** Goes on for some seconds in changed states before the match ends. */
const goOn =
  (seconds: number, change: (scene: Scene) => [after: number, state: Row][]): Bend =>
  (scene) => {
    const changed = change(scene).map(([after, state]) => ({ at: scene.end + after, state }))
    return [
      ...scene.frames,
      ...changed,
      ...finish({ ...scene, end: scene.end + seconds }, scene.team),
    ]
  }

const game: Scenario[] = [
  [
    'Roshan, Aegis and a denied one',
    goOn(20, ({ end, last, script, target }) => {
      script.chat(end + 4, target, '!rosh')
      script.chat(end + 9, target, '!aegis')
      const first = [roshan(1601, 'dire', 7), aegis(1605, 0, false)]
      const denied = event('aegis_denied', 1612, { player_id: 3 })
      const second = [roshan(1610, RADIANT, 2), aegis(1611, 6, true), denied]
      const at = (after: number, events: Row[]): [number, Row] => {
        const clock = { clock_time: 1500 + after, game_time: 1600 + after }
        return [after, { ...edit(last, 'map', clock), events }]
      }
      const [killed] = first
      return [at(1, [killed]), at(2, [killed]), at(5, first), at(12, second), at(13, second)]
    }),
  ],
  [
    'deaths, a streak, a pause and smoke',
    goOn(22, ({ last }) => {
      const kills = [1, 2, 3, 4, 5].map((count): [number, Row] => {
        const player = { kill_list: { victimid_6: count }, kill_streak: count, kills: count }
        return [count, edit(last, 'player', player)]
      })
      const dead = edit(edit(last, 'player', { deaths: 1, kills: 5 }), 'map', { dire_score: 1 })
      return [
        ...kills,
        [7, edit(dead, 'hero', { alive: false, respawn_seconds: 20 })],
        [9, edit(dead, 'map', { paused: true })],
        [12, dead],
        [14, edit(dead, 'hero', { smoked: true })],
      ]
    }),
  ],
  [
    'unused Midas, treads and no scroll',
    goOn(38, ({ last }) => {
      const kit = (charges: number): Row => ({
        slot0: item('hand_of_midas', { charges }),
        slot1: item('power_treads'),
        teleport0: { name: 'empty' },
      })
      const at = (after: number, charges: number, mana: number): [number, Row] => [
        after,
        edit(edit(last, 'items', kit(charges)), 'hero', { mana, max_mana: mana + 120 }),
      ]
      return [
        at(1, 2, 400),
        at(3, 2, 280),
        at(12, 2, 400),
        at(14, 1, 400),
        at(33, 1, 400),
        at(35, 1, 400),
      ]
    }),
  ],
  [
    'chat in many languages',
    goOn(20, ({ last, script, target }) => {
      script.set(-19, target, 'autoTranslate', true)
      script.set(-19, target, 'translateOnOverlay', true)
      script.set(-19, target, 'translationLanguage', 'en')
      const texts = [
        'привет как дела',
        'идем мид',
        'vamos a la línea del medio',
        'gg',
        '哈哈哈 你们好',
      ]
      const flood = Array.from({ length: 12 }, (_, index) =>
        line(1710 + index, 4, `ну почему вы не идете драться ${index} 😀 "\\`)
      )
      const lines = texts.map((text, index) => line(1700 + index, 1 + (index % 7), text))
      return [
        [1, { ...last, events: lines }],
        [9, { ...last, events: flood }],
      ]
    }),
  ],
  [
    'custom game',
    ({ frames }) =>
      frames.map(({ at, state }) => ({
        at,
        state: edit(state, 'map', { customgamename: '/dota_addons/overthrow' }),
      })),
  ],
]

const COMMANDS =
  `aghs|apm|avg|beta|commands|count|d2pt|delay|dotabod|dotabuff|fixdbl|fixparty|friends
geo|gm|gpm|hero|innate|items|lg|lgs|locale|lost|match|mmr|modsonly|modsonly|mute|mute|np|online|only
opendota|ping|pleb|profile|ranked|recent|refresh|rosh|setdelay 5|setmmr 4321|shard|smurfs|song
spectators|stats|steam|streamers|today|toggle|toggle|unresolved|winprobability|wl|won|xpm
items slardar|hero 3|lg nobody|np add 123 Someone|np remove 123|count reset|resetwl`
    .split(/[\n|]/u)
    .map((command) => `!${command}`)

const askEverything = ({ script, target }: Scene, at: number, role: string): void => {
  for (const [index, command] of COMMANDS.entries()) {
    script.chat(at + index * 2, target, command, role)
  }
}
const askInMatch =
  (role: string): Bend =>
  (scene) => {
    askEverything(scene, scene.end + 2, role)
    const packets = Math.ceil((COMMANDS.length * 2) / 5)
    const waiting = Array.from({ length: packets }, (_, index) => ({
      at: scene.end + 5 * (index + 1),
      state: scene.last,
    }))
    return [...scene.frames, ...waiting]
  }

const commands: Scenario[] = [
  ['every command from the broadcaster', askInMatch('broadcaster')],
  ['every command from a viewer', askInMatch('viewer')],
  ['every command to a high MMR player', askInMatch('mod'), { isHigh: true }],
  [
    'every command outside of a match',
    (scene) => {
      askEverything(scene, 2, 'mod')
      return [{ at: 1, state: MENU }]
    },
  ],
]

/** Requests that no game sends. */
const addOddPosts = (script: Script, { token }: Target): void => {
  const auth = { token }
  const bodies: [title: string, body: string][] = [
    ['cut off', '{"auth":{"token":'],
    ['empty', ''],
    ['a list', '[]'],
    ['null', 'null'],
    ['unknown token', JSON.stringify({ auth: { token: 'nobody-knows-this-token' }, player: {} })],
    ['no token', JSON.stringify({ player: {} })],
    ['a number as token', JSON.stringify({ auth: { token: 5 }, player: {} })],
    ['text in place of the map', JSON.stringify({ auth, map: 'text', player: 7 })],
    ['too large', JSON.stringify({ auth, padding: 'x'.repeat(1_200_000) })],
    ['byte order mark', `\u{FEFF}${JSON.stringify({ auth, player: {} })}`],
  ]
  for (const [index, [title, body]] of bodies.entries()) {
    script.act(3 + index / 2, 'post', { body, title })
  }
}

/** Real match starts, each bent into something that is rare in a recording. */
export const playScenarios = async (script: Script, targets: Target[]): Promise<void> => {
  const templates = await readTemplates()
  if (templates.length < 10) {
    throw new Error(`Only ${templates.length} recorded match starts`)
  }
  const usual = targets.filter(({ high }) => !high)
  const best = targets.filter(({ high, mmr }) => high && mmr >= 8500)
  const all = [...endings, ...connections, ...accounts, ...game, ...commands]
  for (const [index, [name, bend, options = {}]] of all.entries()) {
    const target = (options.isHigh === true ? best : usual).shift()
    if (target === undefined) {
      throw new Error('Too few accounts')
    }
    const match = String(9_300_000_000 + index)
    const frames = templates[index % templates.length].map(({ at, state }) => ({
      at: at + (index % 10) * 0.4,
      state: retarget(state, target, match),
    }))
    const { at: end, state: last } = frames.at(-1) ?? { at: 0, state: {} }
    if (options.isFree !== true) {
      script.givePro(target)
      script.set(-19, target, 'bets', options.bets !== false)
      script.set(-19, target, 'commandDisable', false)
      script.set(-19, target, STREAM_DELAY, 0)
    }
    const team = asText(row(last.player).team_name)
    const other = team === RADIANT ? 'dire' : RADIANT
    script.play(target, bend({ end, frames, last, match, other, script, target, team }), options)
    script.note(target, name)
  }
  addOddPosts(script, usual[0])
}
