import { setTimeout as delay } from 'node:timers/promises'

import { getTwitchHeaders, logger } from '@dotabod/shared-utils'
import { z } from 'zod'

import { conflictingTypes, eventSubMap, recordSubscription, subscriptionScan } from './chat-sub-ids'
import { TWITCH_EVENT_TYPE_NAMES } from './twitch-event-types'
import { rateLimiter } from './utils/rate-limiter-core'

interface FetchProgress {
  lastLogTime: number
  pageCount: number
}

interface ProgressMetadata {
  broadcasters: number
  cleanup: number
  pages: number
  percent: string
  processed: number
  rateLimit: {
    queueLength: number
    remaining: number
  }
  timeElapsed: string
  timeEstimate?: string
  total: number | 'unknown'
}

// One subscription with a status or type Twitch added later must not fail the
// whole page, because then no scan could ever complete.
const subscriptionPageSchema = z.object({
  data: z.array(
    z.object({
      condition: z.object({
        broadcaster_user_id: z.string().optional(),
        client_id: z.string().optional(),
        user_id: z.string().optional(),
      }),
      id: z.string(),
      status: z.string(),
      transport: z.object({ method: z.string() }),
      type: z.union([z.enum(TWITCH_EVENT_TYPE_NAMES), z.string().transform(() => null)]),
    })
  ),
  pagination: z.object({ cursor: z.string().optional() }).optional(),
  total: z.number().optional(),
})

type SubscriptionPage = z.infer<typeof subscriptionPageSchema>
type Subscription = SubscriptionPage['data'][number]

const AUTH_GRANT = 'user.authorization.grant'
const AUTH_REVOKE = 'user.authorization.revoke'
const MAX_PAGE_ATTEMPTS = 6
const PAGE_TIMEOUT_MS = 30_000
const MAX_RETRY_DELAY_MS = 120_000

export type WaitForRetry = (delayMs: number) => Promise<void>

export const subsToCleanup: string[] = []
let fetchedCount = 0
let startTime = 0
let totalSubscriptions = 0
const uniqueBroadcasters = new Set<string>()
const statusCounts = new Map<string, number>()

const resetMetrics = function resetMetrics(): void {
  fetchedCount = 0
  startTime = Date.now()
  totalSubscriptions = 0
  uniqueBroadcasters.clear()
  statusCounts.clear()
  subsToCleanup.length = 0
}

class PageRequestError extends Error {
  readonly retryAt: number
  readonly status: number

  constructor(response: Response) {
    super(`Subscription page request failed with status ${response.status}`)
    this.name = 'PageRequestError'
    this.status = response.status
    this.retryAt =
      response.status === 429 ? Number(response.headers.get('Ratelimit-Reset') ?? 0) * 1000 : 0
  }
}

const requestPage = async function requestPage(
  cursor: string | undefined,
  refreshToken: boolean
): Promise<SubscriptionPage> {
  return await rateLimiter.schedule(async () => {
    const headers = await getTwitchHeaders(undefined, refreshToken)
    const url = new URL('https://api.twitch.tv/helix/eventsub/subscriptions')
    if (cursor !== undefined && cursor.length > 0) {
      url.searchParams.append('after', cursor)
    }

    const response = await fetch(url.toString(), {
      headers,
      method: 'GET',
      signal: AbortSignal.timeout(PAGE_TIMEOUT_MS),
    })
    rateLimiter.updateLimits(response.headers)
    if (!response.ok) {
      throw new PageRequestError(response)
    }
    return subscriptionPageSchema.parse(await response.json())
  })
}

// Back off outside the limiter slot so other requests can run in the meantime.
const fetchPage = async function fetchPage(
  cursor: string | undefined,
  waitForRetry: WaitForRetry,
  attempt = 1,
  refreshToken = false
): Promise<SubscriptionPage> {
  try {
    return await requestPage(cursor, refreshToken)
  } catch (error) {
    if (attempt >= MAX_PAGE_ATTEMPTS) {
      throw error
    }
    const requestError = error instanceof PageRequestError ? error : undefined
    const untilReset = (requestError?.retryAt ?? 0) - Date.now()
    const delayMs = Math.min(Math.max(1000 * 2 ** (attempt - 1), untilReset), MAX_RETRY_DELAY_MS)
    logger.warn('[TWITCHEVENTS] Subscription page failed, retrying', {
      attempt,
      delayMs,
      error: error instanceof Error ? error.message : String(error),
    })
    await waitForRetry(delayMs)
    return await fetchPage(cursor, waitForRetry, attempt + 1, requestError?.status === 401)
  }
}

const storeSubscription = function storeSubscription(subscription: Subscription): void {
  const { status, type } = subscription
  if (type === null || type === AUTH_GRANT || type === AUTH_REVOKE) {
    return
  }

  const broadcasterId = subscription.condition.broadcaster_user_id ?? subscription.condition.user_id
  if (
    broadcasterId === undefined ||
    broadcasterId.length === 0 ||
    subscription.transport.method === 'webhook'
  ) {
    subsToCleanup.push(subscription.id)
    return
  }

  statusCounts.set(status, (statusCounts.get(status) ?? 0) + 1)
  // Its conduit is gone, so it can never deliver again. Leave it out of the map
  // so that it gets created on the current conduit.
  if (status === 'conduit_deleted') {
    return
  }

  uniqueBroadcasters.add(broadcasterId)
  recordSubscription(broadcasterId, type, subscription.id)
  fetchedCount += 1
}

const storePage = function storePage(page: SubscriptionPage): string | undefined {
  if (page.total !== undefined && totalSubscriptions === 0) {
    totalSubscriptions = page.total
  }
  for (const subscription of page.data) {
    storeSubscription(subscription)
  }
  return page.pagination?.cursor
}

const logProgress = function logProgress(progress: FetchProgress): number {
  const now = Date.now()
  if (fetchedCount % 1000 !== 0 && now - progress.lastLogTime <= 5000) {
    return progress.lastLogTime
  }

  const elapsedSeconds = (now - startTime) / 1000
  const percent =
    totalSubscriptions > 0 ? `${Math.round((fetchedCount / totalSubscriptions) * 100)}%` : '?'
  const metadata: ProgressMetadata = {
    broadcasters: uniqueBroadcasters.size,
    cleanup: subsToCleanup.length,
    pages: progress.pageCount,
    percent,
    processed: fetchedCount,
    rateLimit: {
      queueLength: rateLimiter.queueLength,
      remaining: rateLimiter.rateLimitStatus.remaining,
    },
    timeElapsed: `${Math.round(elapsedSeconds / 60)}m ${Math.round(elapsedSeconds % 60)}s`,
    total: totalSubscriptions > 0 ? totalSubscriptions : 'unknown',
  }
  if (totalSubscriptions > 0 && fetchedCount > 0) {
    const estimatedTotalSeconds = elapsedSeconds / (fetchedCount / totalSubscriptions)
    const remainingSeconds = Math.max(0, estimatedTotalSeconds - elapsedSeconds)
    metadata.timeEstimate = `~${Math.round(remainingSeconds / 60)} minutes remaining`
  }
  logger.info('[TWITCHEVENTS] Subscription fetch progress', metadata)
  return now
}

const fetchPages = async function fetchPages(
  cursor: string | undefined,
  progress: FetchProgress,
  waitForRetry: WaitForRetry
): Promise<number> {
  // Keep only the cursor across the next await. Holding the page here pins
  // every parsed subscription until the last request completes.
  const nextCursor = storePage(await fetchPage(cursor, waitForRetry))
  const nextProgress = {
    lastLogTime: progress.lastLogTime,
    pageCount: progress.pageCount + 1,
  }
  nextProgress.lastLogTime = logProgress(nextProgress)

  return nextCursor === undefined || nextCursor.length === 0
    ? nextProgress.pageCount
    : await fetchPages(nextCursor, nextProgress, waitForRetry)
}

const logSummary = function logSummary(pageCount: number): void {
  const totalSeconds = (Date.now() - startTime) / 1000
  logger.info('[TWITCHEVENTS] Finished loading subscriptions', {
    rateLimit: {
      queueLength: rateLimiter.queueLength,
      remaining: rateLimiter.rateLimitStatus.remaining,
    },
    statusBreakdown: Object.fromEntries(statusCounts),
    timing: {
      averageRate: `${Math.round(fetchedCount / totalSeconds)} subs/sec`,
      pagesProcessed: pageCount,
      totalTime: `${Math.floor(totalSeconds / 60)}m ${Math.round(totalSeconds % 60)}s`,
    },
    total: {
      broadcasters: uniqueBroadcasters.size,
      cleanupNeeded: subsToCleanup.length,
      subscriptions: fetchedCount,
    },
  })
}

export const fetchExistingSubscriptions = async function fetchExistingSubscriptions(
  waitForRetry: WaitForRetry = delay
): Promise<void> {
  resetMetrics()
  logger.info('[TWITCHEVENTS] Fetching existing subscriptions')
  try {
    const progress = { lastLogTime: Date.now(), pageCount: 0 }
    const pageCount = await fetchPages(undefined, progress, waitForRetry)
    subscriptionScan.complete = true
    subscriptionScan.consecutiveFailures = 0
    conflictingTypes.clear()
    logSummary(pageCount)
  } catch (error) {
    subscriptionScan.consecutiveFailures += 1
    throw error
  } finally {
    uniqueBroadcasters.clear()
  }
}

let activeScan: Promise<void> | null = null

const runScan = async function runScan(waitForRetry?: WaitForRetry): Promise<void> {
  try {
    await fetchExistingSubscriptions(waitForRetry)
  } finally {
    activeScan = null
  }
}

// Scans until one completes. Callers that overlap share the scan in progress.
export const ensureSubscriptionsLoaded = async function ensureSubscriptionsLoaded(
  waitForRetry?: WaitForRetry
): Promise<void> {
  // An empty list is more likely a bad response than an account with no subscriptions.
  if (subscriptionScan.complete && eventSubMap.size > 0) {
    return
  }
  activeScan ??= runScan(waitForRetry)
  await activeScan
}
