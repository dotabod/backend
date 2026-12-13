import { AsyncLocalStorage } from 'node:async_hooks'
import { randomUUID } from 'node:crypto'

import { findUserByName } from '../dota/lib/connected-streamers'
import { DBSettings, getValueOrDefault } from '../settings'
import { twitchChat } from '../steam/ws'
import { TWITCH_REPLY_LIMIT } from './lib/chat-replies.js'
import { suggestionContext } from './lib/suggestion-context'

// A command and any unthreaded continuations share this ID. The reply
// target can instead be the parent of the command in a Twitch thread.
export const commandMessageIdContext = new AsyncLocalStorage<string>()

// Rate limiting constants
const MAX_WHISPERS_PER_SECOND = 3
const MAX_WHISPERS_PER_MINUTE = 100

// Rate limiting counters and queue
let whispersInLastSecond = 0
let whispersInLastMinute = 0
const whisperQueue: { channel: string; text: string }[] = []
let processingQueue = false

const processQueue = async () => {
  if (processingQueue || whisperQueue.length === 0) {
    return
  }
  processingQueue = true

  while (whisperQueue.length > 0) {
    if (
      whispersInLastSecond < MAX_WHISPERS_PER_SECOND &&
      whispersInLastMinute < MAX_WHISPERS_PER_MINUTE
    ) {
      const { channel, text } = whisperQueue.shift()!
      sendWhisper(channel, text)

      // Wait for rate limit period before processing next message
      await new Promise((resolve) => setTimeout(resolve, 1000 / MAX_WHISPERS_PER_SECOND))
    } else {
      // Wait until we're under the rate limit again
      await new Promise((resolve) => setTimeout(resolve, 1000))
    }
  }

  processingQueue = false
}

const sendWhisper = (channel: string, text: string) => {
  const MAX_WHISPER_LENGTH = 10_000
  const chunks = text.match(new RegExp(`.{1,${MAX_WHISPER_LENGTH}}`, 'ug')) ?? []

  chunks.forEach((chunk) => {
    twitchChat.emit('whisper', channel, chunk)
  })

  whispersInLastSecond += 1
  whispersInLastMinute += 1

  setTimeout(() => (whispersInLastSecond -= 1), 1000)
  setTimeout(() => (whispersInLastMinute -= 1), 60_000)
}

const withSuggestion = function withSuggestion(text: string): string {
  // Consume a pending command-suggestion suffix from the active command
  // context. A hint is optional: never truncate an answer or carry it
  // over to a continuation just to fit the suggestion.
  const ctx = suggestionContext.getStore()

  if (ctx?.suffix !== null && ctx?.suffix !== undefined && ctx.suffix.length > 0) {
    const suggested = `${text} · ${ctx.suffix}`
    if (suggested.length <= TWITCH_REPLY_LIMIT) {
      ctx.suffix = null
      return suggested
    }
    ctx.suffix = null
  }

  return text
}

// Chat client object
export const chatClient = {
  say: (
    channel: string,
    text: string,
    reply_parent_message_id?: string,
    bypassDisableCheck = false,
    partIndex = 0
  ): void => {
    const user = findUserByName(channel.toLowerCase().replace('#', ''))
    const hasNewestScopes = user?.Account?.scope?.includes('channel:bot')
    const providerAccountId = user?.Account?.providerAccountId

    if (
      user !== null &&
      hasNewestScopes === true &&
      providerAccountId !== undefined &&
      providerAccountId.length > 0
    ) {
      if (!bypassDisableCheck) {
        const isDisabled = getValueOrDefault(
          DBSettings.commandDisable,
          user.settings,
          user.subscription
        )
        if (isDisabled) {
          return
        }
      }

      const finalText = withSuggestion(text)
      const commandMessageId = commandMessageIdContext.getStore()
      if (commandMessageId !== undefined && commandMessageId.length > 0) {
        twitchChat.emit(
          'say',
          providerAccountId,
          finalText,
          reply_parent_message_id,
          commandMessageId,
          partIndex
        )
      } else {
        twitchChat.emit('say', providerAccountId, finalText, reply_parent_message_id)
      }
    }
  },
  // Like `say`, but drops any pending command-suggestion suffix first. For
  // "nothing to show" replies (e.g. the auto-clipping-disabled note) where a
  // trailing "Also try !x" would point viewers at an equally-dataless sibling.
  sayWithoutSuggestion: (channel: string, text: string, reply_parent_message_id?: string): void => {
    const ctx = suggestionContext.getStore()
    if (ctx) {
      ctx.suffix = null
    }
    chatClient.say(channel, text, reply_parent_message_id)
  },
  whisper: (channel: string, text: string | undefined) => {
    whisperQueue.push({
      channel,
      text: text !== undefined && text.length > 0 ? text : 'Empty whisper message, monka',
    })
    void processQueue()
  },
}

// Only the first line should ping the viewer. A split translation has no
// command to reply to, but its lines still need a common delivery order.
export const sayChatReplies = function sayChatReplies(
  channel: string,
  replies: string[],
  replyParentId?: string
): void {
  const send = () => {
    for (const [index, reply] of replies.entries()) {
      chatClient.say(channel, reply, index === 0 ? replyParentId : undefined, false, index)
    }
  }
  if (replies.length > 1 && (commandMessageIdContext.getStore() ?? '') === '') {
    commandMessageIdContext.run(`batch:${randomUUID()}`, send)
  } else {
    send()
  }
}
