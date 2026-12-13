import { AsyncLocalStorage } from 'node:async_hooks'
import { randomUUID } from 'node:crypto'

import { TWITCH_REPLY_LIMIT } from './chat-replies.js'
import { suggestionContext } from './suggestion-context.js'

export const commandMessageIdContext = new AsyncLocalStorage<string>()
export type ReplyEmitter = (
  event: 'say',
  account: string,
  message: string,
  parent: string | undefined,
  command?: string,
  position?: number
) => void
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

export const createReplySender = function createReplySender(
  resolve: (channel: string, bypass: boolean) => string | undefined,
  emit: ReplyEmitter
) {
  const say = (
    channel: string,
    text: string,
    replyParentId?: string,
    bypassDisableCheck = false,
    partIndex = 0
  ): void => {
    const providerAccountId = resolve(channel, bypassDisableCheck)
    if (providerAccountId !== undefined) {
      const finalText = withSuggestion(text)
      const commandMessageId = commandMessageIdContext.getStore()
      if (commandMessageId !== undefined && commandMessageId.length > 0) {
        emit('say', providerAccountId, finalText, replyParentId, commandMessageId, partIndex)
      } else {
        emit('say', providerAccountId, finalText, replyParentId)
      }
    }
  }
  // Only the first line should ping the viewer. A split translation has no
  // command to reply to, but its lines still need a common delivery order.
  const sayChatReplies = function sayChatReplies(
    channel: string,
    replies: string[],
    replyParentId?: string,
    sendLine = say
  ): void {
    const send = () => {
      for (const [index, reply] of replies.entries()) {
        sendLine(channel, reply, index === 0 ? replyParentId : undefined, false, index)
      }
    }
    if (replies.length > 1 && (commandMessageIdContext.getStore() ?? '') === '') {
      commandMessageIdContext.run(`batch:${randomUUID()}`, send)
    } else {
      send()
    }
  }

  return { say, sayChatReplies }
}
