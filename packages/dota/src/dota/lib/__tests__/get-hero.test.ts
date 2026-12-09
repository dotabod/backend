import { describe, expect, it } from 'vitest'

import handleGetHero, { isKnownHero } from '../get-hero.ts'

describe(handleGetHero, () => {
  it('returns the dotaconstants entry for known heroes', () => {
    expect(handleGetHero('npc_dota_hero_antimage')?.localized_name).toBe('Anti-Mage')
    expect(isKnownHero('npc_dota_hero_antimage')).toBeTruthy()
  })

  it('falls back to a title-cased name for unseen npc_dota_hero_* slugs', () => {
    expect(handleGetHero('npc_dota_hero_future_champ')).toStrictEqual({
      alias: [],
      id: 0,
      localized_name: 'Future Champ',
    })
    expect(isKnownHero('npc_dota_hero_future_champ')).toBeFalsy()
  })

  it('falls back to Unknown Hero for non-canonical hero strings', () => {
    expect(handleGetHero('custom_mod_hero')).toStrictEqual({
      alias: [],
      id: 0,
      localized_name: 'Unknown Hero',
    })
  })

  it('returns null for empty or too-short inputs', () => {
    expect(handleGetHero('')).toBeNull()
    expect(handleGetHero('ab')).toBeNull()
    expect(handleGetHero()).toBeNull()
  })
})
