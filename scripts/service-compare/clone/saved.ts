import { STATE } from '../game.js'
import { asText } from '../json.js'
import type { Json, Row } from '../json.js'
import { readLines } from './data.js'
import { edit, isOwn, MENU, parseRow, retarget, row } from './script.js'
import type { Frame, Script, Target } from './script.js'

const PACKETS_PER_MATCH = 70
const ENDS = ['won', 'lost', 'left', 'stopped'] as const

/** MongoDB exports numbers as `{"$numberInt": "5"}`. */
const plain = (value: Json): Json => {
  if (Array.isArray(value)) {
    return value.map(plain)
  }
  if (!(value instanceof Object)) {
    return value
  }
  const number = value.$numberInt ?? value.$numberDouble ?? value.$numberLong
  const children = Object.entries(value).map(([key, child]) => [key, plain(child)] as const)
  return number === undefined ? Object.fromEntries(children) : Number(number)
}

/** The packets in the collection `dump` by match, in order. One was saved about every minute. */
const readSaved = async (): Promise<Map<string, Frame[]>> => {
  const matches = new Map<string, Frame[]>()
  for await (const line of readLines('dump.jsonl.zst')) {
    if (line !== '') {
      const { data, matchId, timestamp } = row(plain(parseRow(line).doc))
      const id = asText(matchId)
      const list = matches.get(id) ?? []
      list.push({ at: Number(timestamp), state: row(data) })
      matches.set(id, list)
    }
  }
  for (const list of matches.values()) {
    list.sort((left, right) => left.at - right.at)
  }
  return matches
}

const idOf = ({ state }: Frame): string => asText(row(state.player).accountid ?? '')

/** Some matches were saved for two streamers. This keeps the one with more packets. */
const keepOnePlayer = (frames: Frame[]): Frame[] => {
  const [main] = [
    ...Map.groupBy(
      frames.filter(({ state }) => isOwn(state)),
      idOf
    ),
  ].toSorted((left, right) => right[1].length - left[1].length)
  const kept = frames.filter((frame) => ['', main?.[0] ?? ''].includes(idOf(frame)))
  const step = Math.ceil(kept.length / PACKETS_PER_MATCH)
  return kept.filter((_, place) => place % step === 0 || place === kept.length - 1)
}

/** Most were not saved to the end, so each gets one of a few endings. */
const addEnd = (script: Script, matchId: string, index: number, frames: Frame[]): Frame[] => {
  const last = frames.at(-1)
  const map = row(last?.state.map)
  const end = ENDS[index % ENDS.length]
  if (last === undefined || map.win_team !== 'none' || end === 'stopped') {
    return []
  }
  const menu = [6, 8].map((after) => ({ at: last.at + after, state: MENU }))
  if (end === 'left') {
    script.act(last.at, 'result', { match: matchId, outcome: index % 8 < 4 ? 2 : 3 })
    return menu
  }
  const own = asText(row(last.state.player).team_name ?? 'radiant')
  const other = own === 'radiant' ? 'dire' : 'radiant'
  const result: Row = { game_state: STATE.postGame, win_team: end === 'won' ? own : other }
  const state = edit(last.state, 'map', result)
  return [{ at: last.at + 2, state }, { at: last.at + 3, state }, ...menu]
}

/** Plays the matches of 2025 again, two seconds a packet, each by an account of the clone. */
export const playSaved = async (script: Script, targets: Target[]): Promise<void> => {
  const matches = [...(await readSaved())].slice(0, targets.length)
  for (const [index, [matchId, saved]] of matches.entries()) {
    const target = targets[index]
    const frames = keepOnePlayer(saved).map(({ state }, place) => ({
      at: (index % 20) * 0.35 + (index % 7) * 0.05 + place * 2,
      // Every tenth plays on an account that the streamer never used.
      state: index % 10 === 9 ? state : retarget(state, target),
    }))
    const all = [...frames, ...addEnd(script, matchId, index, frames)]
    if (index % 3 !== 2) {
      script.givePro(target)
    }
    // Every fifth now and then has no list of changes, and every seventh sends all twice.
    const isBare = (place: number): boolean => index % 5 === 4 && place % 3 === 1
    script.play(target, all, { isBare })
    if (index % 7 === 6) {
      script.play(
        target,
        all.map(({ at, state }) => ({ at: at + 0.2, state })),
        { isBare }
      )
    }
    script.note(target, `saved match ${matchId}`)
  }
}
