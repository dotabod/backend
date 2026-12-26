import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { genericSubscribe as GenericSubscribe } from '../subscribe-chat-messages-for-user.ts'
import { fetchState, resetState, state } from './shared-mocks.ts'

vi.stubEnv('TWITCH_BOT_PROVIDERID', '999')
const { genericSubscribe } = await vi.importActual<{ genericSubscribe: typeof GenericSubscribe }>(
  '../subscribe-chat-messages-for-user'
)
const { rateLimiter } = await import('../utils/rate-limiter-core')
const headersSpy = vi.spyOn(await import('@dotabod/shared-utils'), 'getTwitchHeaders')

const unauthorized = { json: { message: 'Invalid OAuth token' }, status: 401 }
const created = { json: { data: [{ id: 's1', status: 'enabled' }] }, status: 202 }
let now = Date.now()

const subscribe = async (id: string): Promise<boolean> =>
  await genericSubscribe('conduit-1', id, 'stream.online')
const countRefreshes = (): number =>
  headersSpy.mock.calls.filter(([, forceRefresh]) => forceRefresh === true).length

describe('genericSubscribe authorization failures', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    // Start past the token refresh cooldown left by the previous test.
    now += 120_000
    vi.setSystemTime(now)
    headersSpy.mockClear()
    resetState()
    fetchState.calls = []
    return () => {
      vi.useRealTimers()
    }
  })

  it('retries a 401 once and lets queued requests finish', async () => {
    fetchState.queue = [unauthorized, created, created]

    await expect(Promise.all([subscribe('1'), subscribe('2')])).resolves.toStrictEqual([true, true])

    expect(fetchState.calls).toHaveLength(3)
    expect(countRefreshes()).toBe(1)
    expect(rateLimiter.queueLength).toBe(0)
  })

  it('fails without revoking the broadcaster after a second 401', async () => {
    fetchState.queue = [unauthorized, unauthorized]

    await expect(subscribe('1')).rejects.toThrow('Authentication failed after token refresh')

    expect(fetchState.calls).toHaveLength(2)
    expect(vi.getTimerCount()).toBe(0)
  })

  it('shares one token refresh between requests that fail together', async () => {
    fetchState.queue = Array.from({ length: 7 }, () => unauthorized)

    const results = await Promise.allSettled(['1', '2', '3'].map(subscribe))
    await expect(subscribe('4')).rejects.toThrow('Authentication failed after token refresh')

    expect(results.every((result) => result.status === 'rejected')).toBeTruthy()
    // Three requests tried twice. The fourth already had the new token.
    expect(fetchState.calls).toHaveLength(7)
    expect(countRefreshes()).toBe(1)
  })

  it('still revokes the broadcaster when a 403 reports missing authorization', async () => {
    fetchState.queue = [
      { json: { message: 'subscription missing proper authorization' }, status: 403 },
    ]

    await expect(subscribe('1')).rejects.toThrow('Subscription failed with status 403')

    expect(fetchState.calls).toHaveLength(1)
    expect(vi.getTimerCount()).toBe(1)
    expect(state.logError).toStrictEqual([])
  })
})
