import { describe, expect, it } from 'vitest'

import rustSettings from '../../../../dota-rs/data/settings.json' with { type: 'json' }
import { defaultSettings } from '../../settings.ts'
import { getRequiredTier } from '../subscription.ts'

// The Rust port reads its defaults and free features from this file.
describe('settings shared with the Rust service', () => {
  it('has the same defaults', () => {
    expect(rustSettings.defaults).toStrictEqual(defaultSettings)
  })

  it('has the same free features', () => {
    const features = [
      ...Object.keys(defaultSettings),
      ...Object.keys(defaultSettings.chatters).map((key) => `chatters.${key}`),
    ]
    const free = features.filter((feature) => getRequiredTier(feature) === 'FREE')

    expect(new Set(rustSettings.freeFeatures)).toStrictEqual(new Set(free))
  })
})
