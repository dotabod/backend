import { describe, expect, it } from 'vitest'

import { compareRecordings } from './compare.js'
import type { Json } from './json.js'
import type { Entry } from './recorder.js'

const START = Date.parse('2026-12-30T12:00:00Z')

const entry = (time: number, name: string, data: Json, more: Partial<Entry> = {}): Entry => ({
  at: START + time,
  channel: 'overlay',
  data,
  name,
  owner: 'match',
  startedAt: START - 5000,
  step: 'won',
  time,
  ...more,
})

const later = (entries: Entry[], milliseconds: number): Entry[] =>
  entries.map((one) => ({
    ...one,
    at: one.at + milliseconds,
    startedAt: one.startedAt + milliseconds,
  }))

const differencesBetween = (left: Entry[], right: Entry[]): string[] =>
  compareRecordings(left, right).flatMap(({ details }) => details)

describe(compareRecordings, () => {
  it('accepts the same outputs at another time of day', () => {
    const first = [entry(0, 'block', { type: null }), entry(500, 'medal', { mmr: 4000 })]
    expect(compareRecordings(first, later(first, 3_600_000))).toHaveLength(0)
  })

  it('finds changed, missing and additional outputs', () => {
    const first = [entry(0, 'block', { type: 'playing' }), entry(5, 'medal', { mmr: 4000 })]
    const second = [entry(0, 'block', { type: 'picks' }), entry(5, 'wl', [])]
    expect(differencesBetween(first, second)).toStrictEqual([
      'block: type: "playing" became "picks"',
      'missing: medal {"mmr":4000}',
      'extra: wl []',
    ])
  })

  it('compares times relative to when they were seen', () => {
    const at = (time: number, end: number): Entry =>
      entry(time, 'roshan', { maxDate: new Date(START + end).toISOString() })
    const first = at(0, 60_000)
    expect(differencesBetween([first], later([at(0, 65_000)], 5000))).toHaveLength(0)
    expect(differencesBetween([first], [at(0, 90_000)])).toStrictEqual([
      'roshan: maxDate: the time differs by 30 s',
    ])
  })

  it('accepts older rows when one version takes longer to start', () => {
    const row = { created_at: new Date(START - 60_000).toISOString() }
    const slower = { ...entry(0, 'UPDATE users', row), at: START + 4000 }
    expect(differencesBetween([entry(0, 'UPDATE users', row)], [slower])).toHaveLength(0)
  })

  it('does not mistake an ID for a time', () => {
    const first = [entry(0, 'say', { id: '1798631884206' })]
    const second = [entry(0, 'say', { id: '1798631884207' })]
    expect(differencesBetween(first, second)).toHaveLength(1)
  })

  it('finds an output that comes too late', () => {
    const first = [entry(0, 'say', 'Bets open')]
    const second = [entry(4000, 'say', 'Bets open')]
    expect(differencesBetween(first, second)).toStrictEqual(['say: came 4 s later'])
  })

  it('ignores random IDs but not the text around them', () => {
    const batch = (text: string, id: string) => [entry(0, 'say', `${text}:${id}`)]
    const first = batch('batch', '0e7c1a3e-9a63-4b0c-8a5e-0f5f1f0d9c11')
    const id = '5b2f8f0e-1c0d-4d6f-9b1a-7c3e2d1f0a99'
    expect(differencesBetween(first, batch('batch', id))).toHaveLength(0)
    expect(differencesBetween(first, batch('other', id))).toHaveLength(1)
  })

  it('allows the scores of Vision to differ a little', () => {
    const read = (score: number, confidence: number) => [
      entry(0, 'GET /detect', { color_similarities: { 0: score }, confidence, match_score: score }),
    ]
    expect(differencesBetween(read(0.9, 80), read(0.9004, 80.1))).toHaveLength(0)
    expect(differencesBetween(read(0.9, 80), read(0.901, 80.2)).join(' ')).toMatch(
      /color_similarities[^]*confidence[^]*match_score/u
    )
  })

  it('ignores the row IDs of MongoDB', () => {
    const first = [entry(0, 'card', { _id: '6b34f9a1d800385d9f894b89', rank: 1 })]
    const second = [entry(0, 'card', { _id: '6b34f9a1090e169f4ef742d2', rank: 1 })]
    expect(differencesBetween(first, second)).toHaveLength(0)
  })

  it('finds events of one kind that changed places on a socket', () => {
    const first = [entry(0, 'block', 1), entry(1, 'block', 2)]
    const second = [entry(0, 'block', 2), entry(1, 'block', 1)]
    expect(differencesBetween(first, second)).toStrictEqual([
      'other order: block 2 came before block 1',
    ])
  })

  it('accepts requests that were sent at the same time in another order', () => {
    const helix = { channel: 'helix' }
    const first = [entry(0, 'GET users', 1, helix), entry(2, 'GET streams', 1, helix)]
    const second = [entry(0, 'GET streams', 1, helix), entry(2, 'GET users', 1, helix)]
    expect(differencesBetween(first, second)).toHaveLength(0)
  })
})
