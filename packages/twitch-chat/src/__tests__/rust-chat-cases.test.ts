import { beforeEach, describe, expect, it } from 'vitest'
import { z } from 'zod'

import data from '../../../twitch-chat-rs/data/cases.json' with { type: 'json' }
import english from '../../locales/en/translation.json' with { type: 'json' }
import { isBlockingDropReason } from '../drop-reasons.ts'
import { transformBetData } from '../event-handlers/transform-bet-data.ts'
import { transformPollData } from '../event-handlers/transform-poll-data.ts'
import { resetState, sendTwitchChatMessage, state } from './shared-mocks.ts'

// A part that is a number stands for that many times the letter x.
const expand = (parts: string[]): string =>
  parts.map((part) => (/^\d+$/u.test(part) ? 'x'.repeat(Number(part)) : part)).join('')

// The Rust port is tested against the same cases.
describe('chat rules shared with the Rust service', () => {
  beforeEach(() => {
    resetState()
  })

  it.each(data.fit)('fits a message with $name', async ({ first, message, retry }) => {
    const dropReason = { code: 'msg_duplicate', message: '' }
    const body = { data: [{ drop_reason: dropReason, is_sent: false, message_id: '' }] }
    state.fetchImpl = async () => await Promise.resolve({ ok: true, rawBody: JSON.stringify(body) })
    await sendTwitchChatMessage({
      broadcaster_id: '1',
      message: expand(message),
      sender_id: '2',
    })

    const sent = state.fetchCalls.map(({ options }) => {
      const request = z.string().parse(options?.body)
      return z.looseObject({ message: z.string() }).parse(JSON.parse(request)).message
    })

    expect(sent).toStrictEqual([expand(first), expand(retry)])
  })

  it.each(data.polls)('reads a poll %#', ({ data: poll, expected }) => {
    expect(JSON.stringify(transformPollData(poll))).toBe(JSON.stringify(expected))
  })

  it.each(data.predictions)('reads a prediction %#', ({ data: prediction, expected }) => {
    expect(JSON.stringify(transformBetData(prediction))).toBe(JSON.stringify(expected))
  })

  it('knows which refusals are lasting', () => {
    expect(data.blocking.filter((code) => !isBlockingDropReason(code))).toStrictEqual([])
    expect(data.passing.filter((code) => isBlockingDropReason(code))).toStrictEqual([])
  })

  it('announces a restart with the same words', () => {
    expect(english.rebooting.replaceAll('{{emote}}', 'PauseChamp')).toBe(data.rebooting)
  })
})
