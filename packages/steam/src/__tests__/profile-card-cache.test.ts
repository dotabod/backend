import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { PROFILE_CARD_CACHE_TTL_MS, ProfileCardCache } from '../card-cache.js'
import { withTimeout } from '../utils/with-timeout.js'

const card = {
  account_id: 42,
  createdAt: new Date(0),
  leaderboard_rank: 250,
  lifetime_games: 1234,
  rank_tier: 80,
}

describe('Steam request lifetimes', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('shares concurrent reads, retries failures and expires at the TTL', async () => {
    const cache = new ProfileCardCache()
    const fetchCard = vi
      .fn<() => Promise<typeof card>>()
      .mockRejectedValueOnce(new Error('offline'))
      .mockResolvedValue(card)
    await expect(cache.get(42, fetchCard)).rejects.toThrow('offline')
    const reads = await Promise.all([cache.get(42, fetchCard), cache.get(42, fetchCard)])
    expect(reads).toStrictEqual([card, card])
    vi.advanceTimersByTime(PROFILE_CARD_CACHE_TTL_MS - 1)
    await expect(cache.get(42, fetchCard)).resolves.toBe(card)
    expect(fetchCard).toHaveBeenCalledTimes(2)
    vi.advanceTimersByTime(1)
    await expect(cache.get(42, fetchCard)).resolves.toBe(card)
    expect(fetchCard).toHaveBeenCalledTimes(3)
  })

  it('evicts by completion order when requests finish out of order', async () => {
    const cache = new ProfileCardCache(2)
    const slow = Promise.withResolvers<typeof card>()
    const first = cache.get(42, vi.fn<() => Promise<typeof card>>().mockReturnValue(slow.promise))
    const other = vi.fn<() => Promise<typeof card>>().mockResolvedValue({ ...card, account_id: 43 })
    await cache.get(43, other)
    slow.resolve(card)
    await first
    await cache.get(
      44,
      vi.fn<() => Promise<typeof card>>().mockResolvedValue({ ...card, account_id: 44 })
    )
    const reload = vi.fn<() => Promise<typeof card>>().mockResolvedValue(card)
    await expect(cache.get(42, reload)).resolves.toBe(card)
    expect(reload).not.toHaveBeenCalled()
    await cache.get(43, other)
    expect(other).toHaveBeenCalledTimes(2)
  })

  it('clears completed request timers and still times out a stalled request', async () => {
    await expect(withTimeout(Promise.resolve(card))).resolves.toBe(card)
    await expect(withTimeout(Promise.reject(new Error('offline')))).rejects.toThrow('offline')
    expect(vi.getTimerCount()).toBe(0)
    const request = withTimeout(Promise.withResolvers<never>().promise)
    const assertion = expect(request).rejects.toThrow('Operation timed out')
    await vi.advanceTimersByTimeAsync(30_000)
    await assertion
    expect(vi.getTimerCount()).toBe(0)
  })
})
