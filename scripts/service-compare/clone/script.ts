import { writeFileSync } from 'node:fs'

import { z } from 'zod'

import { describeChanges, steam64 } from '../game.js'
import { rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import { DATA } from './data.js'
import type { Packet } from './data.js'

const targetSchema = z.object({
  /** Has 8500 MMR or a place on the leaderboard with any account. */
  high: z.boolean(),
  mmr: z.number(),
  name: z.string(),
  steam: z.number(),
  token: z.string(),
})
/** An account of the clone that the bot works for. */
export type Target = z.infer<typeof targetSchema>
export const targetsSchema = z.array(targetSchema)

export interface Frame {
  /** Seconds since the start. */
  at: number
  /** What a packet says about the game, without the list of changes. */
  state: Row
}

export interface PlayOptions {
  /** Says which packets have no list of changes, as happens after a lost reply. */
  isBare?: (index: number) => boolean
}

export const MENU: Row = { events: [], player: {} }

export const row = (value: Json | undefined): Row => rowSchema.safeParse(value).data ?? {}

/** The object that a line of JSON holds. */
export const parseRow = (text: string): Row => rowSchema.parse(JSON.parse(text))

/** A player's packet, and not one from the menu or a spectator. */
export const isOwn = (state: Row): boolean => row(state.player).accountid !== undefined

/** The same state with other values in one part, such as `map`. */
export const edit = (state: Row, part: string, changes: Row): Row => ({
  ...state,
  [part]: { ...row(state[part]), ...changes },
})

/** Makes a state look as if this streamer had played it, in this match if there is one. */
export const retarget = (
  state: Row,
  { name, steam }: Pick<Target, 'name' | 'steam'>,
  matchId?: string
): Row => {
  const own = { accountid: String(steam), name, steamid: steam64(steam) }
  const played = isOwn(state) ? edit(state, 'player', own) : state
  const isInMatch = matchId !== undefined && state.map !== undefined
  return isInMatch ? edit(played, 'map', { matchid: matchId }) : played
}

const write = (path: string, list: Json[]): void => {
  const lines = list.map((entry) => `${JSON.stringify(entry)}\n`)
  writeFileSync(`${DATA}/${path}.jsonl`, lines.join(''))
}

/** Packets and other steps for run.ts, with times in seconds since the start. */
export class Script {
  private readonly acts: (Row & { at: number })[] = []
  private readonly notes: Row[] = []
  private readonly packets: Packet[] = []
  private readonly start: number

  constructor(start: number) {
    this.start = start
  }

  act(at: number, what: string, more: Row = {}): void {
    this.acts.push({ at: this.start + at, do: what, ...more })
  }

  sql(at: number, statement: string): void {
    this.act(at, 'sql', { sql: statement })
  }

  chat(at: number, { token }: Target, text: string, role = 'mod'): void {
    this.act(at, 'chat', { role, text, token })
  }

  set(at: number, { token }: Target, key: string, value: Json): void {
    const text = JSON.stringify(value).replaceAll("'", "''")
    this.sql(
      at,
      `insert into settings (key, value, "userId", updated_at)
        values ('${key}', '${text}'::jsonb, '${token}', now())
        on conflict ("userId", key) do update set value = excluded.value, updated_at = now()`
    )
  }

  /** Gives a streamer the paid features before the start, as a purchase would. */
  givePro({ token }: Target): void {
    this.sql(
      -20,
      `insert into subscriptions
        (id, "userId", tier, status, "transactionType", created_at, updated_at)
        values ('clone-${token}', '${token}', 'PRO', 'ACTIVE', 'RECURRING', now(), now())
        on conflict do nothing`
    )
  }

  /** Sends states in order, each with the changes since the one before. */
  play({ token }: Target, frames: Frame[], { isBare }: PlayOptions = {}): void {
    let before: Row = {}
    for (const [index, { at, state }] of frames.entries()) {
      const rest = Object.fromEntries(Object.entries(state).filter(([key]) => key !== 'events'))
      const changes = Object.entries(describeChanges(before, rest)).filter(
        ([, change]: [string, Row]) => Object.keys(change).length > 0
      )
      const isFirst = index === 0
      before = rest
      const time = Math.floor(this.start + at)
      const body = {
        ...state,
        ...(isFirst || isBare?.(index) === true ? null : Object.fromEntries(changes)),
        auth: { token },
        provider: { appid: 570, name: 'Dota 2', timestamp: time, version: 47 },
      }
      this.packets.push([this.start + at, token, JSON.stringify(body)])
    }
  }

  /** Says what a streamer goes through, for diff.ts. */
  note({ token }: Target, name: string): void {
    this.notes.push({ name, token })
  }

  save(name: string): void {
    this.packets.sort(([left], [right]) => left - right)
    this.acts.sort((left, right) => left.at - right.at)
    write(name, this.packets)
    write(`${name}-acts`, this.acts)
    write(`${name}-notes`, this.notes)
    const seconds = (this.packets.at(-1)?.[0] ?? this.start) - this.start
    const counts = [this.notes, this.packets, this.acts].map(({ length }) => length)
    const [matches, packets, steps] = counts
    console.log(
      `${name}: ${matches} matches, ${packets} packets, ${steps} other steps, ${Math.round(seconds)} s`
    )
  }
}
