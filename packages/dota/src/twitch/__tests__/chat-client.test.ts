import { beforeEach, describe, expect, it, vi } from 'vitest'

import { suggestionContext } from '../lib/suggestion-context.ts'

const emit = vi.fn()
vi.doMock('../../steam/ws.ts', () => ({ twitchChat: { emit } }))
vi.doMock('../../dota/lib/connected-streamers.ts', () => ({
  findUserByName: () => ({
    Account: { providerAccountId: 'channel-1', scope: ['channel:bot'] },
  }),
}))
vi.doMock('../../settings.ts', () => ({
  DBSettings: { commandDisable: 'commandDisable' },
  getValueOrDefault: () => false,
}))

const { chatClient, commandMessageIdContext, sayChatReplies } = await import('../chat-client.ts')

describe('command suggestions on outgoing Twitch replies', () => {
  beforeEach(() => {
    emit.mockClear()
  })

  it('keeps the command ID on continuations and the parent only on the first line', async () => {
    await commandMessageIdContext.run('command-1', async () => {
      await Promise.resolve()
      sayChatReplies('#streamer', ['Lina 1W', 'Pudge 1L · 1W 1L (2 games)'], 'thread-parent')
    })
    chatClient.say('#streamer', 'announcement')
    expect(emit.mock.calls).toStrictEqual([
      ['say', 'channel-1', 'Lina 1W', 'thread-parent', 'command-1', 0],
      ['say', 'channel-1', 'Pudge 1L · 1W 1L (2 games)', undefined, 'command-1', 1],
      ['say', 'channel-1', 'announcement', undefined],
    ])
  })

  it('orders split translations without grouping unrelated announcements', () => {
    const lines = ['Lina: go mid', 'Pudge: on my way', 'Lina: go mid']
    sayChatReplies('#streamer', lines)
    sayChatReplies('#streamer', lines)
    sayChatReplies('#streamer', ['Lina: gg'])
    const [, , , , first] = emit.mock.calls[0]
    const [, , , , second] = emit.mock.calls[3]
    expect(first).toMatch(/^batch:/u)
    expect(second).toMatch(/^batch:/u)
    expect(first).not.toBe(second)
    expect(emit.mock.calls).toStrictEqual([
      ['say', 'channel-1', lines[0], undefined, first, 0],
      ['say', 'channel-1', lines[1], undefined, first, 1],
      ['say', 'channel-1', lines[2], undefined, first, 2],
      ['say', 'channel-1', lines[0], undefined, second, 0],
      ['say', 'channel-1', lines[1], undefined, second, 1],
      ['say', 'channel-1', lines[2], undefined, second, 2],
      ['say', 'channel-1', 'Lina: gg', undefined],
    ])
  })

  it('keeps a complete suggestion when it fits beside a link even on retry', () => {
    const suffix = 'Also try !shard'
    const text = ' · dota2.com/hero/invoker'.padStart(498 - suffix.length - 3, 'x')
    suggestionContext.run({ suffix }, () => {
      chatClient.say('#streamer', text, 'parent')
    })
    expect(emit.mock.calls).toStrictEqual([['say', 'channel-1', `${text} · ${suffix}`, 'parent']])
  })

  it('omits a hint that would clip the answer and never moves it to a continuation', () => {
    const text = ' · dota2.com/hero/invoker'.padStart(490, 'x')
    suggestionContext.run({ suffix: 'Also try !winprobability' }, () => {
      chatClient.say('#streamer', text, 'parent')
      chatClient.say('#streamer', 'second line')
    })
    expect(emit.mock.calls).toStrictEqual([
      ['say', 'channel-1', text, 'parent'],
      ['say', 'channel-1', 'second line', undefined],
    ])
  })
})
