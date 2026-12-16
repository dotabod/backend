import type { ApiClient } from '@twurple/api'

import { logger } from '../logger'
import { getAuthProvider } from './get-auth-provider'
import { getTwitchTokens } from './get-twitch-tokens'

// Singleton instance of the API client
let apiClient: ApiClient | null = null

const loadUserTokens = async (lookupTwitchId: string): Promise<void> => {
  // Get tokens for the user
  const tokens = await getTwitchTokens(lookupTwitchId)

  // Check if tokens exist
  const accessToken = tokens?.access_token
  const refreshToken = tokens?.refresh_token

  if (
    accessToken === undefined ||
    accessToken.length === 0 ||
    refreshToken === undefined ||
    refreshToken.length === 0
  ) {
    logger.info('[TWITCH] Missing tokens', { lookupTwitchId })
    throw new Error('Missing Twitch tokens')
  }

  // Rows written by the dashboard sign-in have a null obtainment_timestamp
  const obtainedAt = tokens?.obtainment_timestamp ?? ''

  // Create token data object
  const tokenData = {
    accessToken,
    expiresIn: tokens?.expires_in ?? 0,
    obtainmentTimestamp: obtainedAt.length > 0 ? new Date(obtainedAt).getTime() : Date.now(),
    refreshToken,
    scope: tokens?.scope?.split(' ') ?? [],
  }

  // Add user to the auth provider
  getAuthProvider().addUser(lookupTwitchId, tokenData)
}

/**
 * Gets or creates a Twitch API client for the specified user
 * @param twitchId The Twitch user ID to get tokens for
 * @returns Twitch API client instance
 */
export const getTwitchAPI = async (
  twitchId?: string,
  options?: { reloadTokens: boolean }
): Promise<ApiClient> => {
  const authProvider = getAuthProvider()
  const lookupTwitchId = twitchId ?? process.env.TWITCH_BOT_PROVIDERID
  if (lookupTwitchId === undefined || lookupTwitchId.length === 0) {
    throw new Error('Missing Twitch user ID')
  }

  // Check if user is already in the auth provider
  try {
    // addUser replaces credentials in place. Removing the user before the
    // database read would leave concurrent requests without an auth context.
    if (options?.reloadTokens === true || !authProvider.hasUser(lookupTwitchId)) {
      await loadUserTokens(lookupTwitchId)
    }
  } catch (error) {
    if (options?.reloadTokens === true) {
      throw error
    }
    logger.error('[TWITCH] Error adding user to auth provider', { error, lookupTwitchId, twitchId })
  }

  // Normal chat delivery and subscription scans only need HTTP headers.
  // Load the SDK on the first API call, then recheck after the shared import.
  if (apiClient === null) {
    const { ApiClient: TwitchClient } = await import('@twurple/api')
    if (apiClient === null) {
      apiClient = new TwitchClient({ authProvider })
      logger.info('[TWITCH] Created new API client', { twitchId: lookupTwitchId })
    }
  }

  // Return the API client
  return apiClient
}
