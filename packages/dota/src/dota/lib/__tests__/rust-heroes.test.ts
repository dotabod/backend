import { describe, expect, it } from 'vitest'

import rustHeroes from '../../../../../dota-rs/data/heroes.json' with { type: 'json' }
import { heroes } from '../hero-list.ts'

// Searches return the first match, so the order has to be the same too.
describe('heroes shared with the Rust service', () => {
  it('are the same, in the same order', () => {
    expect(rustHeroes).toStrictEqual(
      Object.entries(heroes).map(([key, hero]) => ({ ...hero, key }))
    )
  })
})
