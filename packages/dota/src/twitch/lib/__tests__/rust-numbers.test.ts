import { describe, expect, it } from 'vitest'

import cases from '../../../../../dota-rs/data/numbers.json' with { type: 'json' }

// JSON has no NaN, so the shared file uses null.
describe('numbers shared with the Rust service', () => {
  it.each(cases.parsed)('reads "$text"', ({ number, text }) => {
    expect(Number(text)).toBe(number ?? Number.NaN)
  })

  it.each(cases.thousands)('prints $text', ({ number, text }) => {
    expect(number.toLocaleString()).toBe(text)
  })
})
