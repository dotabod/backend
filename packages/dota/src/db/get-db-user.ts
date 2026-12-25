import { logger, supabase } from '@dotabod/shared-utils'

import { createGSIHandler } from '../dota/gsi-handler-factory'
import findUser, { findUserByTwitchId } from '../dota/lib/connected-streamers'
import {
  gsiHandlers,
  invalidTokens,
  lookingupToken,
  twitchIdToToken,
  twitchNameToToken,
} from '../dota/lib/consts'
import type { SocketClient } from '../types'
import { isSubscriptionActive } from '../types/subscription'
import type { SubscriptionRow } from '../types/subscription'

interface UserLookup {
  reason: string
  result: SocketClient | null | undefined
}

/** Block a token after a query error, for as long as the error justifies. */
const blockFailedLookup = function blockFailedLookup(
  lookupToken: string,
  error: { code: string },
  logFailure: () => void
): void {
  if (error.code === 'PGRST116') {
    // Genuine "0 rows": providerAccountId and users.id are both unique, so >1
    // rows can't surface as PGRST116. Safe to persist for 24h.
    invalidTokens.add(lookupToken)
    return
  }
  // Transient DB error — log for observability but only cache in-memory so the
  // token works again soon after the database recovers.
  logFailure()
  invalidTokens.addEphemeral(lookupToken)
}

const resolveUserId = async function resolveUserId(
  lookupToken: string,
  token: string | undefined,
  providerAccountId: string | undefined
): Promise<{ reason: string; userId: string | null }> {
  if (!lookupToken) {
    invalidTokens.add(lookupToken)
    return { reason: 'No lookup token provided', userId: null }
  }

  let userId = token === undefined || token.length === 0 ? null : token
  if (providerAccountId !== undefined && providerAccountId.length > 0) {
    const { data, error } = await supabase
      .from('accounts')
      .select('userId')
      .eq('provider', 'twitch')
      .eq('providerAccountId', providerAccountId)
      .single()
    userId = data?.userId ?? null

    if (error) {
      blockFailedLookup(lookupToken, error, () => {
        logger.error('[USER] accounts lookup failed', { error, lookupToken, providerAccountId })
      })
      return {
        reason: `Error looking up userId by providerAccountId: ${error.message}`,
        userId: null,
      }
    }
  }

  if (userId === null || userId.length === 0) {
    invalidTokens.add(lookupToken)
    return { reason: 'No userId found', userId: null }
  }

  return { reason: 'userId found', userId }
}

const queryUser = async function queryUser(userId: string) {
  return await supabase
    .from('users')
    .select(
      `
    id,
    name,
    mmr,
    steam32Id,
    stream_online,
    stream_start_date,
    beta_tester,
    locale,
    banned_at,
    subscriptions (
      id,
      tier,
      status,
      isGift
    ),
    Account:accounts (
      refresh_token,
      scope,
      expires_at,
      requires_refresh,
      expires_in,
      obtainment_timestamp,
      access_token,
      providerAccountId
    ),
    SteamAccount:steam_accounts (
      mmr,
      connectedUserIds,
      steam32Id,
      name,
      leaderboard_rank
    ),
    settings (
      key,
      value
    )
  `
    )
    .eq('id', userId)
    .single()
}

type UserRow = NonNullable<Awaited<ReturnType<typeof queryUser>>['data']>
type AccountRow = Omit<
  NonNullable<SocketClient['Account']>,
  'obtainment_timestamp' | 'requires_refresh'
> & {
  obtainment_timestamp: string | null
  requires_refresh: boolean | null
}

const buildClient = function buildClient(user: UserRow, Account: AccountRow): SocketClient {
  let subscription: SocketClient['subscription'] | undefined
  if (Array.isArray(user.subscriptions) && user.subscriptions.length > 0) {
    const activeSubscription =
      user.subscriptions.find((sub: SubscriptionRow) => isSubscriptionActive(sub)) ??
      user.subscriptions[0]
    subscription = {
      ...activeSubscription,
    }
  }

  return {
    ...user,
    Account: {
      ...Account,
      obtainment_timestamp:
        Account.obtainment_timestamp === null ||
        Account.obtainment_timestamp === undefined ||
        Account.obtainment_timestamp === ''
          ? null
          : new Date(Account.obtainment_timestamp),
      requires_refresh: Account.requires_refresh ?? false,
    },
    mmr: user.mmr || user.SteamAccount[0]?.mmr || 0,
    steam32Id:
      user.steam32Id === null || user.steam32Id === undefined || user.steam32Id === 0
        ? (user.SteamAccount[0]?.steam32Id ?? 0)
        : user.steam32Id,
    stream_start_date:
      user.stream_start_date === null ||
      user.stream_start_date === undefined ||
      user.stream_start_date.length === 0
        ? null
        : new Date(user.stream_start_date),
    subscription,
    token: user.id,
  }
}

const fetchDBUser = async function fetchDBUser(
  lookupToken: string,
  token: string | undefined,
  providerAccountId: string | undefined
): Promise<UserLookup> {
  const { reason, userId } = await resolveUserId(lookupToken, token, providerAccountId)
  if (userId === null) {
    return { reason, result: null }
  }

  const { data: user, error: userError } = await queryUser(userId)

  // Handle errors
  if (userError) {
    blockFailedLookup(lookupToken, userError, () => {
      logger.error('[USER] users lookup failed', { error: userError, lookupToken })
    })
    return { reason: `Error fetching user from supabase: ${userError.message}`, result: null }
  }

  if (!user?.id) {
    logger.info('Invalid token', { token: lookupToken })
    invalidTokens.add(lookupToken)
    return { reason: 'No user or user.id found', result: null }
  }

  // Hard gate: banned user. Persist in invalidTokens so subsequent GSI POSTs
  // short-circuit at the top of getDBUser without re-hitting the DB. The
  // dota watcher's UPDATE:users handler adds to invalidTokens on the
  // null→set banned_at transition so a live ban is effective immediately.
  if (user.banned_at !== null && user.banned_at !== undefined && user.banned_at.length > 0) {
    invalidTokens.add(lookupToken)
    return { reason: 'User is banned', result: null }
  }

  // If they require a refresh, don't cache them
  const [Account] = [user.Account].flat()
  if (Account?.requires_refresh === true) {
    invalidTokens.add(lookupToken)
    return { reason: 'Account requires refresh', result: null }
  }

  const client = findUser(user.id)
  if (client) {
    return { reason: 'Client found by user.id', result: client }
  }

  if (Account === null || Account === undefined) {
    logger.info('Invalid token missing Account??', { token: lookupToken })
    invalidTokens.add(lookupToken)
    return { reason: 'No Account found', result: undefined }
  }

  const userInfo = buildClient(user, Account)
  const gsiHandler = gsiHandlers.get(userInfo.token) ?? createGSIHandler(userInfo)
  gsiHandlers.set(userInfo.token, gsiHandler)

  twitchIdToToken.set(Account.providerAccountId, userInfo.token)
  twitchNameToToken.set(userInfo.name.toLowerCase(), userInfo.token)
  invalidTokens.delete(userInfo.token)

  return { reason: 'User successfully retrieved', result: userInfo }
}

/**
 * The only place that decides how long a failed lookup blocks a token: confirmed
 * invalid users for 24h (persisted), database errors for 5 minutes in memory.
 * Callers must not add to invalidTokens because a result is empty.
 */
export default async function getDBUser({
  token,
  twitchId: providerAccountId,
  ip: _ip,
}: {
  token?: string
  twitchId?: string
  ip?: string
} = {}): Promise<UserLookup> {
  const lookupToken = token ?? providerAccountId ?? ''

  if (invalidTokens.has(lookupToken)) {
    return { reason: 'Token is in invalidTokens set', result: null }
  }

  const client = findUser(token) ?? findUserByTwitchId(providerAccountId)
  if (client) {
    lookingupToken.delete(lookupToken)
    return { reason: 'Client found by token or twitchId', result: client }
  }

  if (lookingupToken.has(lookupToken)) {
    return { reason: 'Token is currently being looked up', result: null }
  }

  lookingupToken.set(lookupToken, true)
  try {
    return await fetchDBUser(lookupToken, token, providerAccountId)
  } catch (error) {
    // A throw says nothing about whether the token is valid.
    logger.error('[USER] user lookup threw', { error, lookupToken })
    invalidTokens.addEphemeral(lookupToken)
    return { reason: 'User lookup threw', result: null }
  } finally {
    lookingupToken.delete(lookupToken)
  }
}
