import { DeepLClient } from 'deepl-node'
import type { TextResult } from 'deepl-node'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import {
  events,
  gsiHandlers,
  gsiState,
  installGsiMocks,
  makeGsiHandler,
  registerHandler,
  resetGsiState,
} from './gsi-mocks.ts'

vi.stubEnv('DEEPL_KEY', 'test-key')
await import('../event.chat_message.ts')
const { logger } = await import('@dotabod/shared-utils')

const chat = (playerId: number, message: string) => {
  const event = { channel_type: 11, message, player_id: playerId }
  events.emit('event:chat_message', event, 'token-gsi-1')
}

const translated = (text: string): TextResult => ({
  billedCharacters: text.length,
  detectedSourceLang: 'ru',
  text,
})

describe('event:chat_message', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    resetGsiState()
    gsiHandlers.clear()
    installGsiMocks()
    const handler = makeGsiHandler()
    handler.client.settings = [{ key: 'translateOnOverlay', value: true }]
    registerHandler(handler)
    gsiState.matchPlayers = [{ accountid: 1, heroid: 14, playerid: 2 }]
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
  })

  it('translates split lines once and gives the next message its context', async () => {
    const translateText = vi
      .spyOn(DeepLClient.prototype, 'translateText')
      .mockResolvedValueOnce(translated("Let's take Roshan and finish"))
      .mockResolvedValueOnce(translated('They took it'))

    chat(2, 'го рошу')
    chat(3, 'gg')
    chat(2, 'и закончим')
    await vi.advanceTimersByTimeAsync(6000)
    chat(2, 'забрали')
    await vi.advanceTimersByTimeAsync(6000)

    expect(translateText.mock.calls.map(([text]) => text)).toStrictEqual([
      'давай рошу и закончим',
      'забрали',
    ])
    expect(translateText.mock.lastCall?.[3]?.context).toMatch(
      /\nHeroes in this match: Pudge\.\nго рошу и закончим\ngg$/u
    )
    expect(gsiState.ioEmitCalls.map(({ payload }) => payload)).toMatchObject([
      { message: "Pudge: Let's take Roshan and finish" },
      { message: 'Pudge: They took it' },
    ])
  })

  it('keeps the chat text out of the log title when a translation fails', async () => {
    const error = new Error('DeepL is down')
    vi.spyOn(DeepLClient.prototype, 'translateText').mockRejectedValue(error)
    const logError = vi.spyOn(logger, 'error')

    chat(2, 'забрали')
    await vi.advanceTimersByTimeAsync(6000)

    // Winston would add a field named `message` to the title.
    expect(logError.mock.calls).toStrictEqual([['[Translate] Error:', { error, text: 'забрали' }]])
  })
})
