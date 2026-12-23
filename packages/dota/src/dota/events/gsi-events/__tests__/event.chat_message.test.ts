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

const translateText = vi.hoisted(() =>
  vi.fn<(text: string, source: string, target: string, options: { context: string }) => unknown>()
)
vi.mock('deepl-node', () => ({
  DeepLClient: class {
    translateText = translateText
  },
}))
vi.stubEnv('DEEPL_KEY', 'test-key')
await import('../event.chat_message.ts')

const chat = (player_id: number, message: string) => {
  events.emit('event:chat_message', { channel_type: 11, message, player_id }, 'token-gsi-1')
}

describe('event:chat_message', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    resetGsiState()
    gsiHandlers.clear()
    installGsiMocks()
    translateText.mockReset()
    const handler = makeGsiHandler()
    handler.client.settings = [{ key: 'translateOnOverlay', value: true }]
    registerHandler(handler)
    gsiState.matchPlayers = [{ accountid: 1, heroid: 14, playerid: 2 }]
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('translates split lines once and gives the next message its context', async () => {
    translateText.mockResolvedValueOnce({ text: "Let's take Roshan and finish" })
    translateText.mockResolvedValueOnce({ text: 'They took it' })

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
    const [, [, , , { context }]] = translateText.mock.calls
    expect(context).toMatch(/\nHeroes in this match: Pudge\.\nго рошу и закончим\ngg$/u)
    expect(gsiState.ioEmitCalls.map(({ payload }) => payload)).toMatchObject([
      { message: "Pudge: Let's take Roshan and finish" },
      { message: 'Pudge: They took it' },
    ])
  })
})
