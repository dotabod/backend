import { readFileSync } from 'node:fs'

import COSMETICS from 'dotaconstants/build/cosmetics.json' with { type: 'json' }
import { describe, expect, it } from 'vitest'
import { z } from 'zod'

import { ChatMessageType } from '../../../types.ts'

const readLines = (name: string): string[] =>
  readFileSync(new URL(`../../../../../dota-rs/data/${name}`, import.meta.url), 'utf-8')
    .trim()
    .split('\n')

describe('game data shared with the Rust service', () => {
  // The service looks items up by halving the list, so the order matters too.
  it('has the same cosmetics, sorted by ID', () => {
    // JavaScript lists keys that are numbers in ascending order.
    const items = Object.entries(COSMETICS).map(([id, item]) => ({
      defindex: Number(id),
      ...item,
    }))

    const rustItems = readLines('cosmetics.jsonl').map((line) => z.json().parse(JSON.parse(line)))

    expect(rustItems).toStrictEqual(items)
  })

  it('knows the same announcements', () => {
    expect(new Set(readLines('announcements.txt'))).toStrictEqual(
      new Set(Object.values(ChatMessageType))
    )
  })
})
