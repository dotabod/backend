import type { Cards } from './types/index'

export const PROFILE_CARD_CACHE_TTL_MS = 10 * 60 * 1000

type CachedCard = Pick<Cards, 'createdAt' | 'rank_tier'> & Partial<Pick<Cards, 'lifetime_games'>>

export const shouldRefreshCard = function shouldRefreshCard(
  card: CachedCard | undefined,
  forceRefresh: boolean,
  now = Date.now()
): boolean {
  if (forceRefresh || !card) {
    return true
  }
  if (!Number.isFinite(card.rank_tier) || !Number.isFinite(card.lifetime_games)) {
    return true
  }

  const createdAt = new Date(card.createdAt).getTime()
  return !Number.isFinite(createdAt) || now - createdAt >= PROFILE_CARD_CACHE_TTL_MS
}

// Order by completion time so expiration and capacity eviction only visit the
// oldest entries. Overlapping requests for a card share one bounded GC lookup.
export class ProfileCardCache {
  private readonly cards = new Map<number, { card: Cards; expiresAt: number }>()
  private readonly pending = new Map<number, Promise<Cards>>()
  private readonly capacity: number

  constructor(capacity = 5000) {
    this.capacity = capacity
  }

  async get(account: number, fetchCard: () => Promise<Cards>): Promise<Cards> {
    const cached = this.cards.get(account)
    if (cached && cached.expiresAt > Date.now()) {
      return cached.card
    }
    const existing = this.pending.get(account)
    if (existing) {
      return await existing
    }

    const request = fetchCard()
    this.pending.set(account, request)
    try {
      const card = await request
      const now = Date.now()
      this.cards.delete(account)
      for (const [id, entry] of this.cards) {
        if (entry.expiresAt > now && this.cards.size < this.capacity) {
          break
        }
        this.cards.delete(id)
      }
      this.cards.set(account, { card, expiresAt: now + PROFILE_CARD_CACHE_TTL_MS })
      return card
    } finally {
      this.pending.delete(account)
    }
  }
}
