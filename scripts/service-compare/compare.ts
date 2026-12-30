import { z } from 'zod'

import { asText, rowSchema } from './json.js'
import type { Json, Row } from './json.js'
import type { Entry } from './recorder.js'

/** Services that check their timers once a second can be this far apart. */
const TIME_TOLERANCE_MS = 1700
/** Requests closer together than this may have been sent at the same time. */
const SEQUENCE_GAP_MS = 100
/** dota looks at its delayed messages once a second, so close ones can change places. */
const QUEUE_GAP_MS = 1100
/** Channels where one connection keeps events of the same name in order. */
const SOCKETS = new Set(['client', 'overlay', 'steam', 'twitch-chat', 'twitch-events'])
const ISO_TIME = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|\+00:00)$/u
const RANDOM_ID = /[\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12}/gu
const MONGO_ID = /^[\da-f]{24}$/u

const listSchema = z.array(z.json())
const parseJson = (text: string): Json | null => {
  if (!/^[[{]/u.test(text)) {
    return null
  }
  try {
    return z.json().parse(JSON.parse(text))
  } catch {
    return null
  }
}

/** Milliseconds since 1970 if the value is a time between 2020 and 2040. */
const readTime = (value: Json): number | null => {
  if (value instanceof Object || value === null) {
    return null
  }
  const text = String(value)
  let time = ISO_TIME.test(text) ? Date.parse(text) : Number(text)
  // The JWT and Twitch count in seconds. Numeric text can be an ID, so it is no time.
  if (time > 1.6e9 && time < 2.2e9) {
    time *= 1000
  }
  if (time < 1.6e12 || time > 2.2e12) {
    return null
  }
  return z.string().safeParse(value).success && !ISO_TIME.test(text) ? null : time
}

/** How far apart two versions of these numbers of Vision may be. */
const TOLERANCES = new Map([
  ['average_similarity', 0.0005],
  ['match_score', 0.0005],
  ['confidence', 0.1],
  // Rounded measurements, which can round apart.
  ['kilobytes', 1],
  ['waitSeconds', 1],
])
/** The similarities by team colour are scores too, under the number of each slot. */
const toleranceOf = (path: string, key: string): number =>
  TOLERANCES.get(path.endsWith('color_similarities') ? 'average_similarity' : key) ?? -1
/** Whole seconds until a moment, which can turn over between two versions. */
const COUNTDOWNS = new Set(['expireS', 'maxS', 'minS'])
const BACKGROUND_SETTING = /_(?:first|last)_seen_at$/u

interface Side {
  at: number
  startedAt: number
  value: Json
}

const show = (value: Json | undefined): string => {
  const text = value === undefined ? 'nothing' : JSON.stringify(value)
  return text.length > 300 ? `${text.slice(0, 300)}…` : text
}

const keysOf = (value: Json): Row | null => {
  const list = listSchema.safeParse(value)
  return list.success
    ? Object.fromEntries(list.data.entries())
    : (rowSchema.safeParse(value).data ?? null)
}

/** Lists what differs. Times count relative to the moment they were seen. */
const findDifferences = (left: Side, right: Side, path = ''): string[] => {
  if (left.value === right.value) {
    return []
  }
  const times = [readTime(left.value), readTime(right.value)]
  if (times[0] !== null && times[1] !== null) {
    const difference = times[1] - right.at - (times[0] - left.at)
    // Rows from before the start keep their time, however long the service took to start.
    const sinceStart = times[1] - right.startedAt - (times[0] - left.startedAt)
    return Math.min(Math.abs(difference), Math.abs(sinceStart)) <= TIME_TOLERANCE_MS
      ? []
      : [`${path}: the time differs by ${Math.round(difference / 100) / 10} s`]
  }
  const texts = z.tuple([z.string(), z.string()]).safeParse([left.value, right.value])
  if (texts.success) {
    const [leftText, rightText] = texts.data
    const parsed = [parseJson(leftText), parseJson(rightText)]
    if (parsed[0] !== null && parsed[1] !== null) {
      return findDifferences(
        { ...left, value: parsed[0] },
        { ...right, value: parsed[1] },
        `${path} (as JSON)`
      )
    }
    if (MONGO_ID.test(leftText) && MONGO_ID.test(rightText)) {
      return []
    }
    if (leftText.replaceAll(RANDOM_ID, '') === rightText.replaceAll(RANDOM_ID, '')) {
      return []
    }
  }
  const leftRow = keysOf(left.value)
  const rightRow = keysOf(right.value)
  const sameKind = Array.isArray(left.value) === Array.isArray(right.value)
  if (leftRow === null || rightRow === null || !sameKind) {
    return [`${path}: ${show(left.value)} became ${show(right.value)}`]
  }
  return [...new Set([...Object.keys(leftRow), ...Object.keys(rightRow)])].flatMap((key) => {
    const place = path === '' ? key : `${path}.${key}`
    const seconds = Math.abs(Number(leftRow[key]) - Number(rightRow[key]))
    if ((COUNTDOWNS.has(key) && seconds <= 1) || seconds <= toleranceOf(path, key)) {
      return []
    }
    if (!Object.hasOwn(leftRow, key) || !Object.hasOwn(rightRow, key)) {
      return [`${place}: ${show(leftRow[key])} became ${show(rightRow[key])}`]
    }
    return findDifferences(
      { ...left, value: leftRow[key] },
      { ...right, value: rightRow[key] },
      place
    )
  })
}

export interface Difference {
  details: string[]
  /** Scenario, step and channel. */
  place: string
}

const entryDifferences = (left: Entry, right: Entry): string[] => {
  if (left.name !== right.name) {
    return [`${left.name} became ${right.name}`]
  }
  const differences = findDifferences(
    { at: left.at, startedAt: left.startedAt, value: left.data },
    { at: right.at, startedAt: right.startedAt, value: right.data }
  )
  const later = left.time === null || right.time === null ? 0 : right.time - left.time
  return Math.abs(later) <= TIME_TOLERANCE_MS
    ? differences
    : [...differences, `came ${Math.round(later / 100) / 10} s later`]
}

const describe = (entry: Entry): string => `${entry.name} ${show(entry.data)}`

/** A message by dota that answers no command, and so may have waited in its queue. */
const isQueued = ({ channel, data, name }: Entry): boolean =>
  channel === 'twitch-chat' && name === 'say' && Array.isArray(data) && data.length < 4

interface Match {
  left: Entry
  right: Entry
  rightIndex: number
}

/** Finds two outputs that both versions sent, but the other way around. */
const findSwap = (matches: Match[]): string | null => {
  for (const [index, first] of matches.entries()) {
    const second = matches.slice(index + 1).find((later) => {
      if (later.rightIndex > first.rightIndex) {
        return false
      }
      const isDelayed = isQueued(first.left) || isQueued(later.left)
      const isSameStream =
        !isDelayed && first.left.name === later.left.name && SOCKETS.has(first.left.channel)
      const gap = Math.min(later.left.at - first.left.at, first.right.at - later.right.at)
      return isSameStream || gap > (isDelayed ? QUEUE_GAP_MS : SEQUENCE_GAP_MS)
    })
    if (second !== undefined) {
      return `other order: ${describe(second.left)} came before ${describe(first.left)}`
    }
  }
  return null
}

const compareStreams = (left: Entry[], right: Entry[], ordered: boolean): string[] => {
  const free = new Set(right.keys())
  const unmatched: Entry[] = []
  const matches: Match[] = []
  for (const entry of left) {
    const index = [...free].find(
      (candidate) => entryDifferences(entry, right[candidate]).length === 0
    )
    if (index === undefined) {
      unmatched.push(entry)
    } else {
      free.delete(index)
      matches.push({ left: entry, right: right[index], rightIndex: index })
    }
  }
  const details: string[] = []
  // What is left over is most likely the same entry with other contents.
  const extra = [...free].map((index) => right[index])
  for (const entry of unmatched) {
    const index = extra.findIndex(({ name }) => name === entry.name)
    if (index === -1) {
      details.push(`missing: ${describe(entry)}`)
    } else {
      const [other] = extra.splice(index, 1)
      details.push(`${entry.name}: ${entryDifferences(entry, other).join('\n      ')}`)
    }
  }
  details.push(...extra.map((entry) => `extra: ${describe(entry)}`))
  const swap = ordered ? findSwap(matches) : null
  return swap === null ? details : [...details, swap]
}

/** The step of writes that a shared timer makes for all streamers together. */
const ANY_TIME = 'any time'

const isBackground = ({ channel, data }: Entry): boolean => {
  const { row } = rowSchema.safeParse(data).data ?? {}
  const key = rowSchema.safeParse(row).data?.key ?? ''
  return channel === 'database' && BACKGROUND_SETTING.test(asText(key))
}

const groupEntries = (entries: Entry[]): Map<string, Entry[]> => {
  const moved = entries.map((entry) =>
    isBackground(entry) ? { ...entry, step: ANY_TIME, time: null } : entry
  )
  // Writes to different tables, and entries without a scenario, have no order between them.
  return Map.groupBy(moved, ({ channel, name, owner, step }) =>
    [owner === '' ? 'shared' : owner, step, channel === 'database' ? name : channel].join(' › ')
  )
}

/** Requests that repeat for as long as a run lasts. The first of each kind counts. */
const REPEATING = new Set(['heartbeat', 'steam-api'])

const dropRepeats = (entries: Entry[]): Entry[] => {
  const seen = new Set<string>()
  return entries.filter((entry) => {
    if (!REPEATING.has(entry.channel) || entry.owner !== '') {
      return true
    }
    const isNew = !seen.has(entry.name)
    seen.add(entry.name)
    return isNew
  })
}

/** Compares what two versions did in the same scenarios. */
export const compareRecordings = (left: Entry[], right: Entry[]): Difference[] => {
  const leftGroups = groupEntries(dropRepeats(left))
  const rightGroups = groupEntries(dropRepeats(right))
  return [...new Set([...leftGroups.keys(), ...rightGroups.keys()])].flatMap((place) => {
    const details = compareStreams(
      leftGroups.get(place) ?? [],
      rightGroups.get(place) ?? [],
      !place.startsWith('shared') && !place.includes(ANY_TIME)
    )
    return details.length === 0 ? [] : [{ details, place }]
  })
}
