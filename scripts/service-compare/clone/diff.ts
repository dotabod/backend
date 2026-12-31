// Compares what run.ts saved: diff.ts <original> <original again> <port> [--notes file]
// A kind of difference that the original also has with itself can be chance, so the first column
// counts those. The details go to out/<port>-differences.txt.
import { readFileSync, writeFileSync } from 'node:fs'
import { parseArgs } from 'node:util'

import { z } from 'zod'

import { compareRecordings } from '../compare.js'
import type { Difference } from '../compare.js'
import type { Entry } from '../recorder.js'
import { DATA } from './data.js'

const KINDS_SHOWN = 60

const { positionals, values } = parseArgs({
  allowPositionals: true,
  options: { notes: { type: 'string' } },
})

const readRows = <T>(path: string, schema: z.ZodType<T>): T[] =>
  readFileSync(`${DATA}/${path}`, 'utf-8')
    .split('\n')
    .filter((line) => line !== '')
    .map((line) => schema.parse(JSON.parse(line)))

const noteSchema = z.object({ name: z.string(), token: z.string() })
const notes = values.notes === undefined ? [] : readRows(values.notes, noteSchema)
/** What each streamer goes through, by token. */
const names = new Map(notes.map(({ name, token }) => [token, name]))

const entrySchema = z.object({
  at: z.number(),
  channel: z.string(),
  data: z.json(),
  name: z.string(),
  owner: z.string(),
  startedAt: z.number(),
  step: z.string(),
  time: z.number().nullable(),
})
interface Run {
  entries: Entry[]
  name: string
}
const readRun = (name: string): Run => {
  const entries = readRows(`out/${name}.jsonl`, entrySchema)
  const named = entries.map((entry) => ({ ...entry, owner: names.get(entry.owner) ?? entry.owner }))
  return { entries: named, name }
}

const count = (list: string[]): Map<string, number> =>
  new Map([...Map.groupBy(list, (kind) => kind)].map(([kind, found]) => [kind, found.length]))

const dataSchema = z.object({
  body: z.object({ status: z.string(), winning_outcome_id: z.string() }).partial().optional(),
  row: z
    .object({ matchId: z.string(), mmr: z.number(), won: z.boolean().nullable() })
    .partial()
    .optional(),
})
const COUNTED = new Set(['INSERT matches', 'PATCH predictions', 'POST predictions'])

/** Matches, predictions and MMR of every streamer, which matter more than anything else. */
const readOutcomes = (entries: Entry[]): Map<string, string> => {
  const outcomes = new Map<string, string>()
  for (const { data, name, owner, step } of entries) {
    const { body, row } = dataSchema.safeParse(data).data ?? {}
    const isResult = name === 'UPDATE matches' && (row?.won ?? null) !== null
    const isMmr = name === 'UPDATE steam_accounts' && row?.mmr !== undefined
    if (step === 'replay' && (COUNTED.has(name) || isResult || isMmr)) {
      const outcome = [name, row?.matchId, row?.won, row?.mmr, body?.status]
      const line = JSON.stringify([...outcome, body?.winning_outcome_id])
      outcomes.set(owner, `${outcomes.get(owner) ?? ''}${line}\n`)
    }
  }
  return outcomes
}

/** What a difference is about, without the values and IDs in it. */
const kindOf = (place: string, detail: string): string => {
  const channel = place.split(' › ').slice(2)
  const text = detail
    .replaceAll(/[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}/gu, '<id>')
    .replaceAll(/\d+(?:\.\d+)?/gu, '#')
  return `${channel.join(' › ')}: ${text.slice(0, 90)}`
}
const listKinds = (differences: Difference[]) =>
  differences.flatMap(({ details, place }) =>
    details.map((detail) => ({ detail, kind: kindOf(place, detail), place }))
  )

const [original, again, port] = positionals.map(readRun)

const IN_ONE_LINE = new Set(['mongo', 'redis'])
const totals = [original, again, port].map(({ entries }) =>
  count(
    entries.map(({ channel, name }) =>
      IN_ONE_LINE.has(channel) ? channel : `${channel} ${name.replaceAll(/\d{3,}/gu, '#')}`
    )
  )
)
console.log(`what\t${positionals.join('\t')}`)
for (const kind of [...new Set(totals.flatMap((total) => [...total.keys()]))].toSorted()) {
  console.log([kind, ...totals.map((total) => total.get(kind) ?? 0)].join('\t'))
}

const expected = readOutcomes(original.entries)
for (const { entries, name } of [again, port]) {
  const found = readOutcomes(entries)
  const owners = [...new Set([...expected.keys(), ...found.keys()])]
  const others = owners.filter((owner) => expected.get(owner) !== found.get(owner))
  const same = owners.length - others.length
  console.log(`\n${name}: same matches, predictions and MMR for ${same} of ${owners.length}`)
  console.log(others.map((owner) => `  other: ${owner}`).join('\n'))
}

const chance = count(
  listKinds(compareRecordings(original.entries, again.entries)).map(({ kind }) => kind)
)
const differences = listKinds(compareRecordings(original.entries, port.entries))
console.log(`\n${original.name} with itself, and with ${port.name}`)
const kinds = [...count(differences.map(({ kind }) => kind))].toSorted(([, a], [, b]) => b - a)
for (const [kind, times] of kinds.slice(0, KINDS_SHOWN)) {
  console.log(`${chance.get(kind) ?? 0}\t${times}\t${kind}`)
}
const lines = differences.map(({ detail, kind, place }) => {
  const mark = chance.has(kind) ? 'can be chance' : 'only the port'
  return `${mark}: ${place}\n    ${detail}\n`
})
writeFileSync(`${DATA}/out/${port.name}-differences.txt`, lines.join(''))
