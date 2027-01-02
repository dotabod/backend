import { describe, expect, it } from 'vitest'

import cases from '../../common-rs/data/scrub.json' with { type: 'json' }
import { scrubText } from '../src/error-reporter'

// The Rust port is tested against the same expected text.
describe('scrubbing shared with the Rust services', () => {
  it.each(cases)('%j becomes %j', (text, expected) => {
    expect(scrubText(text)).toBe(expected)
  })
})
