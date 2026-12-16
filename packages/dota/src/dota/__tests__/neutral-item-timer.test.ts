import { describe, expect, it } from 'vitest'

import { isNeutralItemWindow, NEUTRAL_ITEM_TIER_TIMES } from '../neutral-item-timer'

/**
 * Tests confirming neutral item tier availability times are valid
 * for Dota 2 patch 7.41 (Tier 1 now starts at 0:00).
 * Turbo times are exactly half of normal times.
 */
describe('Neutral Item Tier Times (patch 7.41)', () => {
  it('has exactly 5 tiers', () => {
    expect(NEUTRAL_ITEM_TIER_TIMES).toHaveLength(5)
  })

  it('tiers are numbered 1 through 5', () => {
    const tierNumbers = NEUTRAL_ITEM_TIER_TIMES.map((t) => t.tier)
    expect(tierNumbers).toStrictEqual([1, 2, 3, 4, 5])
  })

  it('Tier 1 spawns at 0 minutes in normal mode', () => {
    const tier1 = NEUTRAL_ITEM_TIER_TIMES.find((t) => t.tier === 1)
    expect(tier1?.normalTime).toBe(0)
  })

  it('Tier 2 spawns at 15 minutes in normal mode', () => {
    const tier2 = NEUTRAL_ITEM_TIER_TIMES.find((t) => t.tier === 2)
    expect(tier2?.normalTime).toBe(15)
  })

  it('Tier 3 spawns at 25 minutes in normal mode', () => {
    const tier3 = NEUTRAL_ITEM_TIER_TIMES.find((t) => t.tier === 3)
    expect(tier3?.normalTime).toBe(25)
  })

  it('Tier 4 spawns at 35 minutes in normal mode', () => {
    const tier4 = NEUTRAL_ITEM_TIER_TIMES.find((t) => t.tier === 4)
    expect(tier4?.normalTime).toBe(35)
  })

  it('Tier 5 spawns at 60 minutes in normal mode', () => {
    const tier5 = NEUTRAL_ITEM_TIER_TIMES.find((t) => t.tier === 5)
    expect(tier5?.normalTime).toBe(60)
  })

  it('turbo times are exactly half of normal times for all tiers', () => {
    for (const tier of NEUTRAL_ITEM_TIER_TIMES) {
      expect(tier.turboTime).toBe(tier.normalTime / 2)
    }
  })

  it('Tier 1 spawns at 0 minutes in turbo mode', () => {
    const tier1 = NEUTRAL_ITEM_TIER_TIMES.find((t) => t.tier === 1)
    expect(tier1?.turboTime).toBe(0)
  })

  it('Tier 5 spawns at 30 minutes in turbo mode', () => {
    const tier5 = NEUTRAL_ITEM_TIER_TIMES.find((t) => t.tier === 5)
    expect(tier5?.turboTime).toBe(30)
  })

  it('normal times are in ascending order', () => {
    const times = NEUTRAL_ITEM_TIER_TIMES.map((t) => t.normalTime)
    const sorted = [...times].sort((a, b) => a - b)
    expect(times).toStrictEqual(sorted)
  })
})

describe(isNeutralItemWindow, () => {
  it('keeps every second of the normal and Turbo windows, including the three-second grace period', () => {
    const expected = new Set<number>()
    for (const tier of NEUTRAL_ITEM_TIER_TIMES) {
      for (const offset of [0, 1, 2, 3]) {
        expected.add(tier.normalTime * 60 + offset)
        expected.add(tier.turboTime * 60 + offset)
      }
    }
    const seconds = Array.from({ length: 3660 }, (_, i) => i)
    expect(seconds.filter(isNeutralItemWindow)).toStrictEqual(
      seconds.filter((second) => expected.has(second))
    )
  })
})
