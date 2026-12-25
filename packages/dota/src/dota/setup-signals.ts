import { logger, supabase } from '@dotabod/shared-utils'

import { SETUP_SIGNAL_KEYS } from './setup-signal-keys'
import type { SetupSignalKey } from './setup-signal-keys'

// Bounded LRU-ish dedupe. Capped per-process so a long uptime with many users
// can't grow these unboundedly. On eviction the next packet pays one redundant
// idempotent upsert — harmless. Sized for ~10k active users per pod.
const CACHE_MAX = 10_000

// The overlay heartbeat arrives every 60s, so 175s lets every third one through
// despite timer jitter (a write every ~180s, or 240s after one missed heartbeat).
// Must stay below the 5-minute freshness window in the frontend's diagnose-setup.ts.
const LAST_SEEN_WRITE_INTERVAL_MS = 175_000

class BoundedSet {
  private readonly set = new Set<string>()
  has(key: string) {
    return this.set.has(key)
  }
  add(key: string) {
    if (this.set.size >= CACHE_MAX) {
      const oldest = this.set.values().next().value
      if (oldest !== undefined) {
        this.set.delete(oldest)
      }
    }
    this.set.add(key)
  }
}

const gsiSeenCache = new BoundedSet()
const overlaySeenCache = new BoundedSet()
const lastSeenWrites = new Map<string, number>()

const recordFirstSeen = async function recordFirstSeen(userId: string, key: SetupSignalKey) {
  const now = new Date().toISOString()
  const { error } = await supabase
    .from('settings')
    .upsert(
      { key, updated_at: now, userId, value: true },
      { ignoreDuplicates: true, onConflict: 'userId, key' }
    )
  if (error) {
    logger.info('[setup-signals] upsert failed', { error, key, userId })
  }
}

const recordFirstSeenSafely = async function recordFirstSeenSafely(
  userId: string,
  key: SetupSignalKey
): Promise<void> {
  try {
    await recordFirstSeen(userId, key)
  } catch (error) {
    logger.info('[setup-signals] first-seen recording failed', { error, key, userId })
  }
}

// Keep the activity timestamp from the packet, not the flush. First-seen
// verification still goes out immediately and uses a different conflict policy.
interface ActivityRow {
  key: SetupSignalKey
  updated_at: string
  userId: string
  value: boolean
}

const pendingActivity = new Map<string, ActivityRow>()
let flushTimer: NodeJS.Timeout | null = null

const writeActivity = async function writeActivity(rows: ActivityRow[]): Promise<void> {
  try {
    const { error } = await supabase.from('settings').upsert(rows.length === 1 ? rows[0] : rows, {
      ignoreDuplicates: false,
      onConflict: 'userId, key',
    })
    if (error) {
      // A deleted account can reject the whole transaction. Isolate bad rows
      // on data/constraint errors only, never fan out on a network outage.
      if (rows.length > 1 && (error.code.startsWith('23') || error.code.startsWith('22'))) {
        await Promise.all(
          rows.map(async (row) => {
            await writeActivity([row])
          })
        )
        return
      }
      logger.info('[setup-signals] last-seen upsert failed', { count: rows.length, error })
    }
  } catch (error) {
    logger.info('[setup-signals] last-seen recording failed', { count: rows.length, error })
  }
}

const flushActivity = function flushActivity(): void {
  if (flushTimer !== null) {
    clearTimeout(flushTimer)
    flushTimer = null
  }
  const rows = [...pendingActivity.values()]
  pendingActivity.clear()
  void writeActivity(rows)
}

// Cache populates before the upsert resolves: on the GSI hot path (5/sec/user) we'd
// rather accept one missed signal on transient failure than let duplicate writes pile up.
const recordOnce = function recordOnce(userId: string, cache: BoundedSet, key: SetupSignalKey) {
  if (!userId || cache.has(userId)) {
    return
  }
  cache.add(userId)
  void recordFirstSeenSafely(userId, key)
}

const recordThrottled = function recordThrottled(userId: string, key: SetupSignalKey) {
  if (!userId) {
    return
  }
  const cacheKey = `${key}:${userId}`
  const now = Date.now()
  const previous = lastSeenWrites.get(cacheKey)
  if (previous !== undefined && now - previous < LAST_SEEN_WRITE_INTERVAL_MS) {
    return
  }

  if (lastSeenWrites.size >= CACHE_MAX * 2) {
    const oldest = lastSeenWrites.keys().next().value
    if (oldest !== undefined) {
      lastSeenWrites.delete(oldest)
    }
  }
  lastSeenWrites.set(cacheKey, now)
  pendingActivity.set(cacheKey, {
    key,
    updated_at: new Date(now).toISOString(),
    userId,
    value: true,
  })
  if (pendingActivity.size >= 50) {
    flushActivity()
  } else {
    flushTimer ??= setTimeout(flushActivity, 1000)
  }
}

export const recordGsiFirstSeen = function recordGsiFirstSeen(userId: string): void {
  recordOnce(userId, gsiSeenCache, SETUP_SIGNAL_KEYS.gsi)
}

export const recordOverlayFirstSeen = function recordOverlayFirstSeen(userId: string): void {
  recordOnce(userId, overlaySeenCache, SETUP_SIGNAL_KEYS.overlay)
}

export const recordGsiActivity = function recordGsiActivity(userId: string): void {
  recordGsiFirstSeen(userId)
  recordThrottled(userId, SETUP_SIGNAL_KEYS.gsiLastSeen)
}

export const recordOverlaySocketActivity = function recordOverlaySocketActivity(
  userId: string
): void {
  recordOverlayFirstSeen(userId)
  recordThrottled(userId, SETUP_SIGNAL_KEYS.overlaySocketLastSeen)
}
