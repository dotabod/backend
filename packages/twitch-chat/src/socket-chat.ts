import { checkBotStatus, commandDisable, logger, supabase } from '@dotabod/shared-utils'
import type { DisableReasonMetadata } from '@dotabod/shared-utils'

import { withChatTimeout } from './chat-timeout.js'
import { DISABLE_CACHE_EXPIRY, disableUserCache } from './disable-cache'
import { isBlockingDropReason } from './drop-reasons'
import { getChatReplyState, sendTwitchChatMessage } from './handle-chat'
import type { SendChatMessageParams } from './handle-chat'

const disableUser = async function disableUser(
  providerAccountId: string,
  dropReasonCode: string
): Promise<void> {
  const { data: user, error } = await withChatTimeout(() =>
    supabase.from('accounts').select('userId').eq('providerAccountId', providerAccountId).single()
  )

  const userId = user?.userId
  if (error || userId === undefined || userId === null || userId.length === 0) {
    logger.error('Cannot disable chat after blocking rejection: no user found', { dropReasonCode })
    return
  }

  // Check if we've already disabled this user recently to prevent duplicate calls
  const cacheKey = `${userId}:${dropReasonCode}`
  const cached = disableUserCache.get(cacheKey)
  const now = Date.now()

  if (cached && now - cached.timestamp < DISABLE_CACHE_EXPIRY) {
    logger.info('[DISABLE_CACHE] Skipping duplicate disable call', {
      cachedAt: new Date(cached.timestamp).toISOString(),
      dropReason: dropReasonCode,
    })
    return
  }

  // Add to cache to prevent duplicates
  const reservation = {
    dropReason: dropReasonCode,
    providerAccountId,
    timestamp: now,
  }
  disableUserCache.set(cacheKey, reservation)

  // Clean up expired cache entries
  for (const [key, value] of disableUserCache.entries()) {
    if (now - value.timestamp >= DISABLE_CACHE_EXPIRY) {
      disableUserCache.delete(key)
    }
  }

  // Store only the allowlisted blocking code. Twitch's free-form message
  // can echo chat content.
  const description = dropReasonCode.replaceAll('_', ' ')
  let metadata: DisableReasonMetadata = {
    drop_reason: dropReasonCode,
    drop_reason_message: description,
  }

  // Add specific details based on drop reason code
  switch (dropReasonCode) {
    case 'followers_only_mode': {
      metadata = {
        ...metadata,
        additional_info: 'Bot is not a moderator and channel has followers-only mode enabled',
        permission_required: 'moderator',
      }
      break
    }
    case 'user_warned': {
      metadata = {
        ...metadata,
        additional_info:
          'Bot account is currently warned and cannot send messages until warning is acknowledged',
        warning_status: 'active',
      }
      break
    }
    default: {
      metadata = {
        ...metadata,
        additional_info: `Chat message blocked due to: ${description}`,
      }
      break
    }
  }

  try {
    await withChatTimeout(async () => {
      await commandDisable.disable(userId, 'CHAT_PERMISSION_DENIED', metadata, {
        throwOnError: true,
      })
    })
  } catch {
    // A re-enable followed by another disable may already own this key.
    if (disableUserCache.get(cacheKey) === reservation) {
      disableUserCache.delete(cacheKey)
    }
    logger.error('Could not confirm chat disable after blocking rejection', { dropReasonCode })
    return
  }

  if (disableUserCache.get(cacheKey) === reservation) {
    logger.info('Disabled chat after blocking rejection', { dropReasonCode })
  }
}

const deliver = async function deliver(
  request: SendChatMessageParams,
  commandMessageId?: string,
  partIndex = 0
): Promise<void> {
  let stage = 'bot_status'
  try {
    if (await withChatTimeout(async () => await checkBotStatus())) {
      logger.info('Twitch chat delivery skipped', { reason: 'bot_banned' })
      return
    }

    stage = 'delivery'
    const response = await sendTwitchChatMessage(request, commandMessageId, partIndex)
    const [result] = response.data
    const code = result.drop_reason?.code
    if (!result.is_sent && code !== undefined && isBlockingDropReason(code)) {
      stage = 'disable'
      await disableUser(request.broadcaster_id, code)
    }
  } catch {
    logger.error('Twitch chat handler failed', { stage })
  }
}

// Socket.IO preserves event order, but does not await async listeners. Only
// continuations of the same command need to wait for its prior POST and retry.
interface CommandQueue {
  pending: Set<string>
  tail: Promise<void>
}

const commandQueues = new Map<string, CommandQueue>()

export const sendSocketChat = async function sendSocketChat(
  request: SendChatMessageParams,
  commandMessageId?: string,
  partIndex = 0
): Promise<void> {
  if (commandMessageId === undefined || commandMessageId.length === 0) {
    await deliver(request)
    return
  }

  const key = JSON.stringify([request.broadcaster_id, commandMessageId])
  const queue = commandQueues.get(key) ?? { pending: new Set<string>(), tail: Promise.resolve() }
  // Coalesce a replay on arrival. Waiting until its turn would turn it into
  // another POST if the first copy failed (including HTTP 429).
  const { key: part, recentlySent } = getChatReplyState(request, commandMessageId, partIndex)
  if (recentlySent || queue.pending.has(part)) {
    logger.info('Twitch chat delivery skipped', {
      reason: recentlySent ? 'reply_already_sent' : 'reply_in_flight',
    })
    return
  }
  queue.pending.add(part)
  const previous = queue.tail
  const sendNext = async () => {
    await previous
    await deliver(request, commandMessageId, partIndex)
  }
  queue.tail = sendNext()
  commandQueues.set(key, queue)
  try {
    await queue.tail
  } finally {
    queue.pending.delete(part)
    if (queue.pending.size === 0) {
      commandQueues.delete(key)
    }
  }
}
