import { findUserByName } from '../dota/lib/connected-streamers'
import { DBSettings, getValueOrDefault } from '../settings'
import { twitchChat } from '../steam/ws'
import { createReplySender } from './lib/reply-sender.js'
import { suggestionContext } from './lib/suggestion-context'

export { commandMessageIdContext } from './lib/reply-sender.js'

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

const resolveAccount = function resolveAccount(
  channel: string,
  bypassDisableCheck: boolean
): string | undefined {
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
        return undefined
      }
    }

    return providerAccountId
  }
  return undefined
}
const { say, sayChatReplies: sendParts } = createReplySender(resolveAccount, (...args) => {
  twitchChat.emit(...args)
})

// Chat client object
export const chatClient = {
  say,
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

export const sayChatReplies = function sayChatReplies(
  channel: string,
  replies: string[],
  replyParentId?: string
): void {
  sendParts(channel, replies, replyParentId, chatClient.say)
}
