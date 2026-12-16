import { afterEach, beforeEach, describe, expect, it } from 'vitest'

import {
  clearSubscriptions,
  resetState,
  seedSubscriptions,
  state,
  subscribeToEvents,
} from './shared-mocks.ts'

const originalClientId = process.env.TWITCH_CLIENT_ID

describe(subscribeToEvents, () => {
  beforeEach(() => {
    resetState()
    clearSubscriptions()
    process.env.TWITCH_CLIENT_ID = 'client-1'
  })

  afterEach(() => {
    process.env.TWITCH_CLIENT_ID = originalClientId
  })

  it('bails out when no conduit ID is available', async () => {
    state.conduitId = ''
    state.accountIds = ['111']
    await subscribeToEvents()
    expect(state.subscribeCalls).toHaveLength(0)
  })

  it('bails out when there are no accounts to subscribe', async () => {
    state.accountIds = []
    await subscribeToEvents()
    expect(state.subscribeCalls).toHaveLength(0)
  })

  it('bails out when the Twitch client ID is unavailable', async () => {
    delete process.env.TWITCH_CLIENT_ID
    state.accountIds = ['111']
    await subscribeToEvents()
    expect(state.subscribeCalls).toHaveLength(0)
  })

  it('counts complete channels and repairs gaps across full and partial chunks', async () => {
    state.accountIds = Array.from({ length: 67 }, (_, index) => String(index + 1))
    const required = [
      'channel.chat.message',
      'stream.offline',
      'stream.online',
      'user.update',
      'channel.prediction.begin',
      'channel.prediction.progress',
      'channel.prediction.lock',
      'channel.prediction.end',
      'channel.poll.begin',
      'channel.poll.progress',
      'channel.poll.end',
    ] as const
    for (const id of state.accountIds) {
      seedSubscriptions(id, id === '31' || id === '67' ? required.slice(0, -1) : required)
    }
    await subscribeToEvents()
    expect(state.subscribeCalls.map(({ type, userId }) => [userId, type])).toStrictEqual([
      ['31', 'channel.poll.end'],
      ['67', 'channel.poll.end'],
    ])
    expect(state.logInfo.at(-1)).toMatchObject({
      message: '[TWITCHEVENTS] Subscription process completed',
      meta: { errorCount: 0, success: 67, total: 67 },
    })
  })

  it('subscribes every account to all required event types', async () => {
    state.accountIds = ['111', '222']
    await subscribeToEvents()
    // 11 required types per account, no existing subs.
    expect(state.subscribeCalls).toHaveLength(22)
    const accounts = new Set(state.subscribeCalls.map((c) => c.userId))
    expect(accounts).toStrictEqual(new Set(['111', '222']))
  })
})
