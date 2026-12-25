import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { genericSubscribe as GenericSubscribe } from '../subscribe-chat-messages-for-user.ts'
import { fetchState, resetState } from './shared-mocks.ts'

vi.stubEnv('TWITCH_BOT_PROVIDERID', '999')
const { genericSubscribe } = await vi.importActual<{ genericSubscribe: typeof GenericSubscribe }>(
  '../subscribe-chat-messages-for-user'
)
const { rateLimiter } = await import('../utils/rate-limiter-core')

const unauthorized = { json: { message: 'bad token' }, status: 401 }
const created = { json: { data: [{ id: 's1', status: 'enabled' }] }, status: 202 }

describe('genericSubscribe after a 401', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    resetState()
    fetchState.calls = []
    return () => {
      vi.useRealTimers()
    }
  })

  it('retries once and lets queued requests finish', async () => {
    fetchState.queue = [unauthorized, created, created]

    const results = await Promise.all([
      genericSubscribe('conduit-1', '1', 'stream.online'),
      genericSubscribe('conduit-1', '2', 'stream.online'),
    ])

    expect(results).toStrictEqual([true, true])
    expect(fetchState.calls).toHaveLength(3)
    expect(rateLimiter.queueLength).toBe(0)
  })

  it('stops after one refreshed attempt and schedules the revoke', async () => {
    fetchState.queue = [unauthorized, unauthorized]

    await expect(genericSubscribe('conduit-1', '1', 'stream.online')).rejects.toThrow(
      'Authentication failed after token refresh'
    )

    expect(fetchState.calls).toHaveLength(2)
    expect(vi.getTimerCount()).toBe(1)
  })
})
