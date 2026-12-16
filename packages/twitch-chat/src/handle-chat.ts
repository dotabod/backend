import { checkBotStatus, getTwitchHeaders, logger } from '@dotabod/shared-utils'
import { z } from 'zod'

import english from '../locales/en/translation.json' with { type: 'json' }
import { withChatTimeout } from './chat-timeout.js'
import { isBroadcasterBeingDisabled } from './disable-cache'
import { emitChatMessage, hasDotabodSocket } from './utils/socket-manager'

// Hold a reply through both attempts. Only successful sends start the five-second window.
const pendingReplies = new Set<string>()
const messageDedupeCache = new Map<string, number>()
const DEDUPE_WINDOW_MS = 5000
const TWITCH_CHAT_MESSAGE_LIMIT = 500
const DUPLICATE_DISAMBIGUATOR = ' \u034F'
// Hero links, cosmetics links and URLs embedded in translations, optionally followed by a hint.
const TRAILING_LINK = / (?:[·→] )?(?:https?:\/\/\S+|[\w.-]+\.[a-z]{2,}(?:[/?#]\S*)?)$/iu

const nonEmptyTextOr = function nonEmptyTextOr(
  value: string | null | undefined,
  fallback: string
): string {
  return value === null || value === undefined || value.length === 0 ? fallback : value
}

const fitTwitchChatMessage = function fitTwitchChatMessage(
  message: string,
  maxLength = TWITCH_CHAT_MESSAGE_LIMIT
): string {
  if (message.length <= maxLength) {
    return message
  }

  // Older callers can append commandSuggestion even when it won't fit.
  // Strip only that template, never the answer after an earlier URL or " · ".
  const hint = / · Also try ![\w-]+$/u.exec(message)?.[0] ?? ''
  const answer = hint ? message.slice(0, -hint.length) : message
  if (answer.length <= maxLength) {
    return answer
  }
  const link = TRAILING_LINK.exec(answer)?.[0] ?? ''
  const suffix = link && link.length + hint.length < maxLength ? link + hint : link
  const trailingLink = suffix.length < maxLength ? suffix : ''
  let end = maxLength - trailingLink.length - 1
  // A code point above U+FFFF at the last retained unit straddles the cut.
  if ((answer.codePointAt(end - 1) ?? 0) > 0xff_ff) {
    end -= 1
  }

  return `${answer.slice(0, end)}…${trailingLink}`
}

const makeDistinctTwitchChatMessage = function makeDistinctTwitchChatMessage(
  message: string
): string {
  const maxLength = TWITCH_CHAT_MESSAGE_LIMIT - DUPLICATE_DISAMBIGUATOR.length
  return `${fitTwitchChatMessage(message, maxLength)}${DUPLICATE_DISAMBIGUATOR}`
}

// Test seam: clears the module-level dedupe cache so suites don't leak state.
export const clearDedupeCache = function clearDedupeCache(): void {
  pendingReplies.clear()
  messageDedupeCache.clear()
}

// Clean up expired cache entries periodically
setInterval(() => {
  const now = Date.now()
  for (const [key, timestamp] of messageDedupeCache.entries()) {
    if (now - timestamp > DEDUPE_WINDOW_MS) {
      messageDedupeCache.delete(key)
    }
  }
  // Clean up every 30 seconds
}, 30_000)

const extractUserInfo = function extractUserInfo(
  badges: {
    [key: string]: string
  }[],
  broadcasterUserId: string,
  chatterUserId: string
): {
  isMod: boolean
  isBroadcaster: boolean
  isSubscriber: boolean
  userId: string
} {
  let isMod = false
  let isSubscriber = false
  for (const badge of badges) {
    if (badge.set_id === 'moderator' || badge.set_id === 'lead_moderator') {
      isMod = true
    } else if (badge.set_id === 'subscriber') {
      isSubscriber = true
    }
  }
  return {
    isBroadcaster: broadcasterUserId === chatterUserId,
    isMod,
    isSubscriber,
    userId: chatterUserId,
  }
}

/**
 * Drop reason for failed chat messages
 */
interface ChatMessageDropReason {
  /** Code indicating why message was dropped */
  code: string
  /** Human readable explanation for why message was dropped */
  message: string
}

/**
 * Response from sending a chat message
 */
interface TwitchChatMessageResponse {
  data: {
    /** Unique ID of the sent message */
    message_id: string
    /** Whether message was successfully sent */
    is_sent: boolean
    /** Details if message was dropped */
    drop_reason?: ChatMessageDropReason
  }[]
}

/**
 * Parameters for sending a chat message
 */
export interface SendChatMessageParams {
  /** ID of the broadcaster whose chat room to send to */
  broadcaster_id: string
  /** ID of user sending the message (must match access token) */
  sender_id: string
  /** Message text to send (max 500 chars, can include emote names without colons) */
  message: string
  /** Optional ID of message being replied to */
  reply_parent_message_id?: string | null
}

const droppedMessage = function droppedMessage(
  code: string,
  message: string
): TwitchChatMessageResponse {
  return { data: [{ drop_reason: { code, message }, is_sent: false, message_id: '' }] }
}

const chatResponseSchema = z.object({
  data: z
    .array(
      z.object({
        drop_reason: z
          .object({ code: z.string().min(1), message: z.string().default('') })
          .nullish(),
        is_sent: z.boolean(),
        message_id: z.string().default(''),
      })
    )
    .min(1),
})
const deliverySkipped = 'Twitch chat delivery skipped'

const readChatResponse = async function readChatResponse(
  response: Response
): Promise<TwitchChatMessageResponse> {
  if (!response.ok) {
    const rateLimited = response.status === 429
    const reason = rateLimited ? 'Rate limited' : 'Failed to send chat message'
    // The caller can inspect the HTTP detail. Never log this body: it can echo the reply.
    const detail = await response.text().catch(() => '')
    const summary = `${reason}: ${response.status} ${response.statusText}`
    return droppedMessage(
      rateLimited ? 'rate_limited' : 'send_error',
      detail.length > 0 ? `${summary} - ${detail}` : summary
    )
  }

  const result = chatResponseSchema.safeParse(await response.json())
  const first = result.data?.data[0]
  if (
    first === undefined ||
    (first.is_sent ? first.message_id.trim().length === 0 : !first.drop_reason)
  ) {
    return droppedMessage('invalid_response', 'Twitch did not report a delivery outcome')
  }
  const { drop_reason: dropReason, ...delivery } = first
  return { data: [dropReason ? { ...delivery, drop_reason: dropReason } : delivery] }
}

const skipDisabled = function skipDisabled(attempts: number): TwitchChatMessageResponse {
  logger.info(deliverySkipped, { attempts, reason: 'user_being_disabled' })
  return droppedMessage('user_being_disabled', 'Broadcaster is being disabled')
}

interface DeliveryDetails {
  attempts: number
  http_status?: number
  input_length: number
  message_length: number
  stage: string
  threaded: boolean
}

const deliverChatMessage = async function deliverChatMessage(
  requestBody: SendChatMessageParams,
  originalMessage: string
): Promise<TwitchChatMessageResponse> {
  const details: DeliveryDetails = {
    attempts: 0,
    input_length: originalMessage.length,
    message_length: requestBody.message.length,
    stage: 'headers',
    threaded: requestBody.reply_parent_message_id !== undefined,
  }

  try {
    const headers = await withChatTimeout(async () => await getTwitchHeaders(requestBody.sender_id))
    if (isBroadcasterBeingDisabled(requestBody.broadcaster_id)) {
      return skipDisabled(0)
    }
    const post = async (message: string): Promise<TwitchChatMessageResponse> => {
      details.attempts += 1
      details.message_length = message.length
      details.stage = 'request'
      delete details.http_status
      return await withChatTimeout(async (signal) => {
        const response = await fetch('https://api.twitch.tv/helix/chat/messages', {
          body: JSON.stringify({ ...requestBody, message }),
          headers: { ...headers, 'Content-Type': 'application/json' },
          method: 'POST',
          signal,
        })
        signal.throwIfAborted()
        details.stage = 'response'
        details.http_status = response.status
        return await readChatResponse(response)
      })
    }

    let result = await post(requestBody.message)
    const [first] = result.data
    if (!first.is_sent && first.drop_reason?.code === 'msg_duplicate') {
      // A different message can trigger a channel disable while the POST is pending.
      if (isBroadcasterBeingDisabled(requestBody.broadcaster_id)) {
        return skipDisabled(details.attempts)
      }
      result = await post(makeDistinctTwitchChatMessage(originalMessage))
    }

    const [outcome] = result.data
    if (!outcome.is_sent) {
      const code = outcome.drop_reason?.code
      logger.warn('Twitch chat delivery rejected', {
        ...details,
        reason: code !== undefined && /^[a-z][a-z0-9_]{0,63}$/u.test(code) ? code : 'unknown',
      })
    } else if (details.attempts > 1 || originalMessage.length > TWITCH_CHAT_MESSAGE_LIMIT) {
      logger.info('Twitch chat delivered after fitting or retry', details)
    }
    return result
  } catch (error) {
    // Request exceptions and JSON parse errors can include untrusted message text.
    const timedOut = error instanceof Error && error.name === 'TimeoutError'
    const summary = timedOut ? 'Twitch chat delivery timed out' : 'Twitch chat delivery failed'
    logger.error(summary, details)
    return droppedMessage('send_error', error instanceof Error ? error.message : 'Unknown error')
  }
}

// The socket queue and sender must identify the same rendered reply. Check
// the five-second window on arrival as well as when a queued line can send.
export const getChatReplyState = function getChatReplyState(
  params: SendChatMessageParams,
  commandMessageId?: string,
  partIndex = 0
) {
  const parent = params.reply_parent_message_id ?? ''
  const requestBody = {
    broadcaster_id: params.broadcaster_id,
    message: fitTwitchChatMessage(params.message),
    reply_parent_message_id: parent.length > 0 ? parent : undefined,
    sender_id: params.sender_id,
  }
  // Neither the command ID nor the position belongs in the Helix body.
  const key = JSON.stringify([commandMessageId, partIndex, requestBody])
  const lastSent = messageDedupeCache.get(key)
  const recentlySent = lastSent !== undefined && Date.now() - lastSent < DEDUPE_WINDOW_MS
  return { key, recentlySent, requestBody }
}

export const sendTwitchChatMessage = async function sendTwitchChatMessage(
  params: SendChatMessageParams,
  commandMessageId?: string,
  partIndex = 0
): Promise<TwitchChatMessageResponse> {
  if (isBroadcasterBeingDisabled(params.broadcaster_id)) {
    return skipDisabled(0)
  }

  const { key, recentlySent, requestBody } = getChatReplyState(params, commandMessageId, partIndex)
  // Unthreaded continuations still belong to a command. Identical standalone
  // announcements without either identifier can be separate events.
  if (requestBody.reply_parent_message_id === undefined && (commandMessageId ?? '') === '') {
    return await deliverChatMessage(requestBody, params.message)
  }

  const pending = pendingReplies.has(key)
  if (pending || recentlySent) {
    logger.info(deliverySkipped, {
      reason: pending ? 'reply_in_flight' : 'reply_already_sent',
    })
    return droppedMessage('duplicate_message', 'Reply already pending or delivered')
  }

  pendingReplies.add(key)
  try {
    const result = await deliverChatMessage(requestBody, params.message)
    if (result.data[0].is_sent) {
      messageDedupeCache.set(key, Date.now())
    }
    return result
  } finally {
    pendingReplies.delete(key)
  }
}

interface ChatMessageNotification {
  payload: {
    subscription?: unknown
    event?: {
      chatter_user_login: string
      chatter_user_id: string
      message: { text: string }
      message_id: string
      broadcaster_user_id: string
      broadcaster_user_login: string
      badges: { [key: string]: string }[]
      reply?: { parent_message_id?: string } | null
      source_message_id: string | null
    }
  }
}

const dotabodOfflineHandler = async function dotabodOfflineHandler(
  text: string,
  channelId: string,
  replyParentId: string,
  commandMessageId: string
): Promise<void> {
  if (text !== '!ping') {
    return
  }

  try {
    if (await withChatTimeout(async () => await checkBotStatus())) {
      logger.info(deliverySkipped, { reason: 'bot_banned' })
      return
    }
    await sendTwitchChatMessage(
      {
        broadcaster_id: channelId,
        message: english.rebooting.replaceAll('{{emote}}', 'PauseChamp'),
        reply_parent_message_id: replyParentId,
        sender_id: process.env.TWITCH_BOT_PROVIDERID ?? '',
      },
      commandMessageId
    )
  } catch {
    logger.error('Could not send rebooting message')
  }
}

export const handleChatMessage = async function handleChatMessage(
  message: ChatMessageNotification
): Promise<void> {
  if (!('subscription' in message.payload && 'event' in message.payload)) {
    return
  }

  const { event } = message.payload
  if (!event) {
    return
  }
  const {
    chatter_user_login,
    chatter_user_id,
    message: { text },
    message_id,
    broadcaster_user_id: channelId,
    badges,
    reply,
    broadcaster_user_login,
  } = event

  if (event.source_message_id !== null) {
    // Ignore
    return
  }

  let messageText = text

  // If its a reply and has a command, remove the reply text from the message
  if (messageText.startsWith('@') && messageText.includes('!')) {
    // Remove the first word from the message (usually starting with @)
    messageText = messageText.replace(/^[^ ]+/u, '').trim()
  }

  const replyMessageId = nonEmptyTextOr(reply?.parent_message_id, message_id)

  if (hasDotabodSocket()) {
    emitChatMessage(broadcaster_user_login, chatter_user_login, messageText, {
      channelId,
      commandMessageId: message_id,
      messageId: replyMessageId,
      userInfo: extractUserInfo(badges, channelId, chatter_user_id),
    })
    return
  }

  await dotabodOfflineHandler(messageText, channelId, replyMessageId, message_id)
}
