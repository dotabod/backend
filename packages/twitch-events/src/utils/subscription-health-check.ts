import { checkBotStatus, fetchConduitId, logger } from '@dotabod/shared-utils'

import { conflictingTypes, eventSubMap, subscriptionScan } from '../chat-sub-ids'
import { ensureSubscriptionsLoaded } from '../fetch-existing-subscriptions'
import type { WaitForRetry } from '../fetch-existing-subscriptions'
import { MissingAuthorizationError } from '../missing-authorization-error'
import { genericSubscribe } from '../subscribe-chat-messages-for-user'
import type { TwitchEventTypes } from '../twitch-event-types'
import { getAccountIds } from '../twitch/lib/get-account-ids'

// The periodic sweep only scans these. Secondary types (predictions, polls)
// are still registered up-front by initUserSubscriptions on signup and on every
// requires_refresh flip; the 5-min reconciliation just doesn't re-check them.
// Empirically the rescan was always a no-op and the user-visible failure
// (predictions not appearing in a stream) self-heals on the next sign-in.
const CRITICAL_SUBSCRIPTION_TYPES = [
  'stream.online',
  'stream.offline',
  'user.update',
  'channel.chat.message',
] as const satisfies readonly (keyof TwitchEventTypes)[]
type CriticalSubscriptionType = (typeof CRITICAL_SUBSCRIPTION_TYPES)[number]
const CHAT_SUBSCRIPTION_TYPE = 'channel.chat.message'
const SCAN_FAILURES_BEFORE_PARTIAL_REPAIR = 3
const PARTIAL_REPAIR_LIMIT_MS = 4 * 60 * 1000

interface HealthCheckContext {
  accountIds: string[]
  conduitId: string
  isBanned: boolean
  lastLogTime: number
  processedCount: number
  repairDeadline: number
  result: HealthCheckResult
  startTime: number
  usersWithMissingCritical: Map<string, CriticalSubscriptionType[]>
}

interface HealthCheckResult {
  totalUsers: number
  usersWithIssues: number
  fixedSubscriptions: number
  criticalFixCount: number
  errorCount: number
  userErrors: Record<string, number>
}

const repairCriticalSubscription = async function repairCriticalSubscription(
  conduitId: string,
  userId: string,
  type: CriticalSubscriptionType,
  result: HealthCheckResult
): Promise<void> {
  try {
    const success = await genericSubscribe(conduitId, userId, type)
    if (success && conflictingTypes.get(userId)?.has(type) === true) {
      // It already existed, so nothing was fixed.
      return
    }
    if (success) {
      result.fixedSubscriptions += 1
      result.criticalFixCount += 1
      logger.warn('[TWITCHEVENTS] Fixed critical missing subscription', { type, userId })
      return
    }

    result.errorCount += 1
    logger.error('[TWITCHEVENTS] Subscription returned false but did not throw', {
      type,
      userId,
    })
  } catch (error) {
    const errorMessage = error instanceof Error ? error.message : String(error)
    result.errorCount += 1
    result.userErrors[errorMessage] = (result.userErrors[errorMessage] ?? 0) + 1
    const log = error instanceof MissingAuthorizationError ? logger.info : logger.error
    log('[TWITCHEVENTS] Failed to fix critical subscription', {
      error: errorMessage,
      type,
      userId,
    })
  }
}

// The normal sweep is all hits. Only allocate work for missing subscriptions.
const queueMissingSubscriptions = function queueMissingSubscriptions(
  context: HealthCheckContext,
  userId: string,
  repairs: Promise<void>[]
): void {
  const existing = eventSubMap.get(userId)
  const conflicts = subscriptionScan.complete ? undefined : conflictingTypes.get(userId)
  let missing: CriticalSubscriptionType[] | undefined
  for (const type of CRITICAL_SUBSCRIPTION_TYPES) {
    if (
      existing?.[type] !== undefined ||
      conflicts?.has(type) === true ||
      (context.isBanned && type === CHAT_SUBSCRIPTION_TYPE)
    ) {
      continue
    }
    missing ??= []
    missing.push(type)
    repairs.push(repairCriticalSubscription(context.conduitId, userId, type, context.result))
  }
  if (missing !== undefined) {
    context.result.usersWithIssues += 1
    if (context.usersWithMissingCritical.size < 10) {
      context.usersWithMissingCritical.set(userId, missing)
    }
  }
}

const logHealthCheckProgress = function logHealthCheckProgress(context: HealthCheckContext) {
  const now = Date.now()
  if (now - context.lastLogTime <= 5000) {
    return
  }

  context.lastLogTime = now
  const percentComplete = Math.round((context.processedCount / context.accountIds.length) * 100)
  const elapsedSec = (now - context.startTime) / 1000
  logger.info('[TWITCHEVENTS] Health check progress', {
    criticalFixed: context.result.criticalFixCount,
    percent: `${percentComplete}%`,
    processed: context.processedCount,
    timeElapsed: `${Math.round(elapsedSec / 60)}m ${Math.round(elapsedSec % 60)}s`,
    total: context.accountIds.length,
    usersWithIssues: context.result.usersWithIssues,
  })
}

const processAccountChunks = async function processAccountChunks(
  context: HealthCheckContext
): Promise<void> {
  const repairs: Promise<void>[] = []
  while (context.processedCount < context.accountIds.length) {
    queueMissingSubscriptions(context, context.accountIds[context.processedCount], repairs)
    context.processedCount += 1
    if (context.processedCount % 25 === 0 || context.processedCount === context.accountIds.length) {
      if (repairs.length > 0) {
        // Keep the existing 25-channel backpressure when repairs are required.
        break
      }
      logHealthCheckProgress(context)
    }
  }
  if (repairs.length > 0) {
    await Promise.all(repairs)
    logHealthCheckProgress(context)
    if (Date.now() < context.repairDeadline) {
      await processAccountChunks(context)
    }
  }
}

// A scan that keeps failing must not leave missing subscriptions unrepaired, so
// after a few failures repair from the partial map. conflictingTypes keeps that
// from asking about the same subscription twice, and the time limit leaves room
// for the next check to try the scan again.
const loadSubscriptionsForRepair = async function loadSubscriptionsForRepair(
  waitForRetry?: WaitForRetry
): Promise<void> {
  try {
    await ensureSubscriptionsLoaded(waitForRetry)
  } catch (error) {
    const { consecutiveFailures } = subscriptionScan
    if (consecutiveFailures < SCAN_FAILURES_BEFORE_PARTIAL_REPAIR) {
      throw error
    }
    logger.warn('[TWITCHEVENTS] Repairing from an incomplete subscription scan', {
      consecutiveFailures,
      error: error instanceof Error ? error.message : String(error),
    })
  }
}

export const runSubscriptionHealthCheck = async function runSubscriptionHealthCheck(
  waitForRetry?: WaitForRetry
): Promise<HealthCheckResult> {
  logger.info('[TWITCHEVENTS] Starting subscription health check')
  const startTime = Date.now()

  // Get conduit ID for creating subscriptions
  const conduitId = await fetchConduitId()

  // Validate conduit ID before proceeding
  if (conduitId === null || conduitId.length === 0) {
    const errorMessage = 'No valid conduit ID available - health check cannot proceed'
    logger.error(`[TWITCHEVENTS] ${errorMessage}`)
    throw new Error(errorMessage)
  }

  // Check if the bot is banned - we'll skip channel.chat.message subscriptions if so
  const isBanned = await checkBotStatus()
  if (isBanned) {
    logger.warn(
      '[TWITCHEVENTS] Bot is currently banned, will skip channel.chat.message subscriptions'
    )
  }

  await loadSubscriptionsForRepair(waitForRetry)

  // Get all user account IDs
  const accountIds = await getAccountIds()

  if (!accountIds.length) {
    const errorMessage = 'No user accounts found - health check cannot proceed'
    logger.error(`[TWITCHEVENTS] ${errorMessage}`)
    throw new Error(errorMessage)
  }

  logger.info(`[TWITCHEVENTS] joining ${accountIds.length} channels`)

  // Track results
  const result: HealthCheckResult = {
    criticalFixCount: 0,
    errorCount: 0,
    fixedSubscriptions: 0,
    totalUsers: accountIds.length,
    userErrors: {},
    usersWithIssues: 0,
  }

  const usersWithMissingCritical = new Map<string, CriticalSubscriptionType[]>()
  await processAccountChunks({
    accountIds,
    conduitId,
    isBanned,
    lastLogTime: Date.now(),
    processedCount: 0,
    repairDeadline: subscriptionScan.complete
      ? Number.POSITIVE_INFINITY
      : Date.now() + PARTIAL_REPAIR_LIMIT_MS,
    result,
    startTime,
    usersWithMissingCritical,
  })

  // Calculate final timing
  const totalTimeSec = (Date.now() - startTime) / 1000
  const minutes = Math.floor(totalTimeSec / 60)
  const seconds = Math.round(totalTimeSec % 60)

  // Create detailed report of users with missing critical subscriptions
  if (usersWithMissingCritical.size > 0) {
    logger.warn('[TWITCHEVENTS] Users with missing critical subscriptions', {
      count: result.usersWithIssues,
      firstTen: [...usersWithMissingCritical.entries()].map(([userId, types]) => ({
        missingTypes: types,
        userId,
      })),
    })
  }

  // Log final summary
  logger.info('[TWITCHEVENTS] Health check completed', {
    errorSummary: Object.keys(result.userErrors).length > 0 ? result.userErrors : 'No errors',
    results: {
      criticalIssuesFixed: result.criticalFixCount,
      errorCount: result.errorCount,
      totalFixed: result.fixedSubscriptions,
      totalUsers: result.totalUsers,
      usersWithIssues: result.usersWithIssues,
    },
    timing: {
      averageTimePerUser: `${(totalTimeSec / accountIds.length).toFixed(3)}s`,
      totalTime: `${minutes}m ${seconds}s`,
    },
  })

  return result
}

// CLI entry-point lives in src/scripts/runSubscriptionHealthCheck.ts so this
// module stays pure ESM. CJS entry-point gates here get inlined into the
// bundled dist/index.js — combined with top-level await elsewhere in the
// bundle (e.g. handleNewUser.ts:5), Node 24 refuses to load the bundle with
// ERR_AMBIGUOUS_MODULE_SYNTAX. The bundlePurity test in __tests__/ guards
// against re-introduction.
