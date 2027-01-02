import { describe, expect, it } from 'vitest'

import rustSkills from '../../../../../dota-rs/data/hero_skills.json' with { type: 'json' }
import rustItems from '../../../../../dota-rs/data/items.json' with { type: 'json' }
import { buildHeroSkills, buildItems } from '../../../scripts/export-rust-game-data.ts'

// After updating dotaconstants, run src/scripts/export-rust-game-data.ts.
describe('game data shared with the Rust service', () => {
  it('has the current skills of every hero', () => {
    expect(rustSkills).toStrictEqual(buildHeroSkills())
  })

  it('has the current items', () => {
    expect(rustItems).toStrictEqual(buildItems())
  })
})
