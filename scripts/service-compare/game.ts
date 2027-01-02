import { rowSchema } from './json.js'
import type { Json, Row } from './json.js'

const STEAM_ID_BASE = 76_561_197_960_265_728n
const SLOTS = ['slot0', 'slot1', 'slot2', 'slot3', 'slot4', 'slot5', 'slot6', 'slot7', 'slot8']
const STASH = ['stash0', 'stash1', 'stash2', 'stash3', 'stash4', 'stash5']
const LANES = ['bot', 'mid', 'top']

export const STATE = {
  draft: 'DOTA_GAMERULES_STATE_PLAYER_DRAFT',
  init: 'DOTA_GAMERULES_STATE_INIT',
  picks: 'DOTA_GAMERULES_STATE_HERO_SELECTION',
  playing: 'DOTA_GAMERULES_STATE_GAME_IN_PROGRESS',
  postGame: 'DOTA_GAMERULES_STATE_POST_GAME',
  preGame: 'DOTA_GAMERULES_STATE_PRE_GAME',
  strategy: 'DOTA_GAMERULES_STATE_STRATEGY_TIME',
}

export const item = (name: string, more: Row = {}): Row => ({
  can_cast: true,
  cooldown: 0,
  item_level: 1,
  name: `item_${name}`,
  passive: false,
  purchaser: 0,
  ...more,
})
export const EMPTY: Row = { name: 'empty' }

const building = (health: number): Row => ({ health, max_health: health })

const BUILDINGS: Row = {
  dota_goodguys_fort: building(4500),
  dota_goodguys_tower4_bot: building(2600),
  dota_goodguys_tower4_top: building(2600),
  ...Object.fromEntries(
    LANES.flatMap((lane) => [
      [`dota_goodguys_tower1_${lane}`, building(1800)],
      [`dota_goodguys_tower2_${lane}`, building(2500)],
      [`dota_goodguys_tower3_${lane}`, building(2500)],
      [`good_rax_melee_${lane}`, building(2200)],
      [`good_rax_range_${lane}`, building(1300)],
    ])
  ),
}

const ability = (name: string, ultimate = false): Row => ({
  ability_active: true,
  can_cast: true,
  cooldown: 0,
  level: 1,
  name,
  passive: false,
  ultimate,
})

export const HERO: Row = {
  aghanims_scepter: false,
  aghanims_shard: false,
  alive: true,
  attributes_level: 0,
  break: false,
  buyback_cooldown: 0,
  buyback_cost: 253,
  disarmed: false,
  has_debuff: false,
  health: 538,
  health_percent: 100,
  hexed: false,
  id: 74,
  level: 1,
  magicimmune: false,
  mana: 303,
  mana_percent: 100,
  max_health: 538,
  max_mana: 303,
  muted: false,
  name: 'npc_dota_hero_invoker',
  respawn_seconds: 0,
  silenced: false,
  smoked: false,
  stunned: false,
  talent_1: false,
  talent_2: false,
  talent_3: false,
  talent_4: false,
  talent_5: false,
  talent_6: false,
  talent_7: false,
  talent_8: false,
  xp: 0,
  xpos: -6834,
  ypos: -6473,
}

export const PLAYER: Row = {
  activity: 'playing',
  assists: 0,
  commands_issued: 0,
  deaths: 0,
  denies: 0,
  gold: 600,
  gold_from_creep_kills: 0,
  gold_from_hero_kills: 0,
  gold_from_income: 0,
  gold_from_shared: 0,
  gold_reliable: 0,
  gold_unreliable: 600,
  gpm: 0,
  kill_list: {},
  kill_streak: 0,
  kills: 0,
  last_hits: 0,
  name: 'Streamer',
  player_slot: 0,
  team_name: 'radiant',
  team_slot: 0,
  xpm: 0,
}

export const steam64 = (steam32: number): string => (STEAM_ID_BASE + BigInt(steam32)).toString()

const isRow = (value: Json | undefined): value is Row =>
  value instanceof Object && !Array.isArray(value)

const merge = (base: Row, changes: Row): Row => {
  const merged = { ...base }
  for (const [key, value] of Object.entries(changes)) {
    const current = merged[key]
    merged[key] = isRow(current) && isRow(value) ? merge(current, value) : value
  }
  return merged
}

const markAll = (value: Json): Json =>
  isRow(value)
    ? Object.fromEntries(Object.entries(value).map(([key, child]) => [key, markAll(child)]))
    : true

interface Changes {
  added: Row
  previously: Row
}

/** The `previously` and `added` parts that Dota sends with every packet. */
export const describeChanges = (before: Row, after: Row): Changes => {
  const added: Row = {}
  const previously: Row = {}
  for (const [key, now] of Object.entries(after)) {
    const was = before[key]
    if (was === undefined) {
      added[key] = markAll(now)
    } else if (isRow(was) && isRow(now)) {
      const nested = describeChanges(was, now)
      if (Object.keys(nested.added).length > 0) {
        added[key] = nested.added
      }
      if (Object.keys(nested.previously).length > 0) {
        previously[key] = nested.previously
      }
    } else if (JSON.stringify(was) !== JSON.stringify(now)) {
      previously[key] = was
    }
  }
  for (const [key, was] of Object.entries(before)) {
    if (!Object.hasOwn(after, key)) {
      previously[key] = isRow(was) ? true : was
    }
  }
  return { added, previously }
}

export interface GameOptions {
  matchId: string
  steam32: number
  token: string
}

/** The packets one Dota client sends while its player goes through a match. */
export class Game {
  private readonly auth: Row
  private state: Row

  constructor({ matchId, steam32, token }: GameOptions) {
    this.auth = { token }
    this.state = {
      abilities: {},
      buildings: { radiant: {} },
      events: [],
      hero: { id: -1 },
      items: {},
      map: {
        clock_time: -90,
        customgamename: '',
        daytime: true,
        dire_score: 0,
        game_state: STATE.picks,
        game_time: 10,
        matchid: matchId,
        name: 'start',
        nightstalker_night: false,
        paused: false,
        radiant_score: 0,
        ward_purchase_cooldown: 0,
        win_team: 'none',
      },
      player: { ...PLAYER, accountid: String(steam32), steamid: steam64(steam32) },
      wearables: {},
    }
  }

  /** Changes the state and returns the packet that reports it. */
  next(changes: Row = {}, seconds = 1): Row {
    const before = this.state
    const map = rowSchema.parse(before.map ?? {})
    const clock = {
      map: {
        clock_time: Number(map.clock_time ?? 0) + seconds,
        game_time: Number(map.game_time ?? 0) + seconds,
      },
    }
    this.state = merge(merge(before, clock), changes)
    const { added, previously } = describeChanges(before, this.state)
    const timestamp = Math.floor(Date.now() / 1000)
    return {
      ...this.state,
      ...(Object.keys(previously).length > 0 ? { previously } : null),
      ...(Object.keys(added).length > 0 ? { added } : null),
      auth: this.auth,
      provider: { appid: 570, name: 'Dota 2', timestamp, version: 47 },
    }
  }

  /** The hero stands in the fountain with a full set of data, as from the first minute on. */
  enter(changes: Row = {}): Row {
    const entered: Row = {
      abilities: {
        ability0: ability('invoker_quas'),
        ability1: ability('invoker_wex'),
        ability2: ability('invoker_exort'),
        ability3: ability('invoker_empty1'),
        ability4: ability('invoker_empty2'),
        ability5: ability('invoker_invoke', true),
      },
      buildings: { radiant: BUILDINGS },
      hero: HERO,
      items: {
        neutral0: EMPTY,
        ...Object.fromEntries([...SLOTS, ...STASH].map((slot) => [slot, EMPTY])),
        teleport0: item('tpscroll', { charges: 1 }),
      },
    }
    return this.next(merge(entered, changes))
  }

  /** Leaves to the main menu, where packets hold no match. */
  leave(): Row {
    const timestamp = Math.floor(Date.now() / 1000)
    this.state = { player: {} }
    return {
      auth: this.auth,
      player: {},
      previously: { map: true },
      provider: { appid: 570, name: 'Dota 2', timestamp, version: 47 },
    }
  }
}
