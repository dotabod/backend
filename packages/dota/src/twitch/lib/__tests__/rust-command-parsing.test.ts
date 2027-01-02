import { describe, expect, it } from 'vitest'

import cases from '../../../../../dota-rs/data/command_parsing.json' with { type: 'json' }
import { commandHandler, makeMessage } from './setup-mocks.ts'

// The Rust port is tested against the same cases.
describe('command parsing shared with the Rust service', () => {
  it.each(cases)('parses $text', ({ text, words }) => {
    expect(commandHandler.parseMessage(makeMessage({ content: text }))).toStrictEqual(words)
  })
})
