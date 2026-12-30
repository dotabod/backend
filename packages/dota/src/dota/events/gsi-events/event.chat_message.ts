import { moderateText } from '@dotabod/profanity-filter'
import { logger } from '@dotabod/shared-utils'
import { DeepLClient } from 'deepl-node'

import { chatClient, sayChatReplies } from '../../../twitch/chat-client'
import { DotaEventTypes } from '../../../types'
import type { ChatMessageEvent } from '../../../types'
import { is8500Plus } from '../../../utils/index'
import type { GSIHandlerType } from '../../gsi-handler-types'
import { getHeroById, getHeroNameOrColor } from '../../lib/heroes'
import { isPlayingMatch } from '../../lib/is-playing-match'
import { MatchDataService } from '../../lib/matchData'
import type { RosterPlayer } from '../../lib/matchData/types'
import { server } from '../../server'
import eventHandler from '../event-handler'
import { prepareChatMessage } from './prepare-chat-message.js'
import type { PreparedMessage } from './prepare-chat-message.js'
import { mergeChatLines, translateChatMessage } from './translate-chat-message.js'
import type { ChatLine } from './translate-chat-message.js'
import {
  formatTranslatedInGameChatMessages,
  formatTranslatedSpeakerLabel,
  resolveTranslatedHeroName,
} from './translation-message-format'

const authKey = process.env.DEEPL_KEY ?? ''
const deeplClient = new DeepLClient(authKey)

// Chatting detection constants
// Minimum words to consider as "chatting"
const CHATTING_WORD_THRESHOLD = 10
// Minimum messages within time window
const CHATTING_MESSAGE_THRESHOLD = 3
// 5 seconds in milliseconds
const CHATTING_TIME_WINDOW = 5000
// 30 seconds cooldown between "Chatting" messages
const CHATTING_COOLDOWN = 30_000
// Disable chatting detection for now
const chatFeatures = { chatting: false, translation: authKey.length > 0 }

// Track messages per player for chatting detection
interface PlayerMessage {
  timestamp: number
  wordCount: number
}

const playerMessages = new Map<string, PlayerMessage[]>()
const lastChattingMessage = new Map<string, number>()

// Debounce constants for translation
// 5 seconds
const TRANSLATION_DEBOUNCE_TIME = 5000

// Lines waiting for translation
const translationBuffers = new Map<string, ChatLine[]>()

// Earlier chat tells DeepL what a short reply like "took it" refers to
// 60 seconds
const RECENT_MESSAGE_WINDOW = 60_000
// Weak keys drop a streamer's chat along with their handler
const chatHistory = new WeakMap<GSIHandlerType, { text: string; timestamp: number }[]>()

const mergeWithHistory = function mergeWithHistory(
  dotaClient: GSIHandlerType,
  lines: ChatLine[]
): ReturnType<typeof mergeChatLines> {
  const timestamp = Date.now()
  const recent = (chatHistory.get(dotaClient) ?? []).filter(
    (item) => timestamp - item.timestamp < RECENT_MESSAGE_WINDOW
  )
  const messages = mergeChatLines(
    lines,
    recent.map((item) => item.text)
  )
  chatHistory.set(dotaClient, [
    ...recent,
    ...messages.map((item) => ({ text: item.message, timestamp })),
  ])
  return messages
}

const shouldTriggerChattingAlert = function shouldTriggerChattingAlert(
  clientName: string,
  playerId: number,
  wordCount: number
): number {
  const compositeKey = `${clientName}-${playerId}`
  const now = Date.now()
  const messages = playerMessages.get(compositeKey) ?? []

  // Clean old messages outside the time window
  const recentMessages = messages.filter((msg) => now - msg.timestamp < CHATTING_TIME_WINDOW)
  recentMessages.push({ timestamp: now, wordCount })

  // Update stored messages
  playerMessages.set(compositeKey, recentMessages)

  // Check if we've sent a "Chatting" message recently
  const lastMessageTime = lastChattingMessage.get(compositeKey) ?? 0
  if (now - lastMessageTime < CHATTING_COOLDOWN) {
    return 0
  }

  // Check thresholds and calculate severity
  const messageCount = recentMessages.length
  const totalWords = recentMessages.reduce((sum, msg) => sum + msg.wordCount, 0)

  // Calculate severity based on message count and word count
  const messageSeverity = Math.floor(messageCount / CHATTING_MESSAGE_THRESHOLD)
  const wordSeverity = Math.floor(totalWords / CHATTING_WORD_THRESHOLD)
  const totalSeverity = messageSeverity + wordSeverity

  // Return number of "Chatting" messages to send (max 8)
  return Math.min(8, Math.max(0, totalSeverity))
}

const sendChattingAlert = function sendChattingAlert(
  dotaClient: GSIHandlerType,
  playerId: number,
  count: number
): void {
  const compositeKey = `${dotaClient.client.name}-${playerId}`
  const now = Date.now()
  lastChattingMessage.set(compositeKey, now)

  // Send "Chatting" multiple times based on severity
  for (let i = 0; i < count; i += 1) {
    chatClient.say(dotaClient.client.name, 'Chatting')
  }
}

const getSpeakerLabel = function getSpeakerLabel(
  { client }: GSIHandlerType,
  players: RosterPlayer[],
  playerId: number
): string {
  const rosterIndex = players.findIndex((p) => p.slot === playerId)
  const foundInMatchPlayers = rosterIndex !== -1
  const playerIdIndex = foundInMatchPlayers ? rosterIndex : playerId
  const displayHeroName = resolveTranslatedHeroName({
    foundInMatchPlayers,
    heroName: getHeroNameOrColor(players[playerIdIndex]?.heroId ?? 0, playerIdIndex),
    isHighMmr: is8500Plus(client),
    locale: client.locale,
    playerId,
  })
  return formatTranslatedSpeakerLabel(displayHeroName, playerId, client.locale)
}

const translateBatch = async function translateBatch(
  lines: ChatLine[],
  dotaClient: GSIHandlerType,
  { language, translateInChat, translateOnOverlay }: NonNullable<PreparedMessage['translation']>
): Promise<void> {
  const messages = mergeWithHistory(dotaClient, lines)
  const { players } = await new MatchDataService(dotaClient.client).resolveRoster()
  const heroNames = players.flatMap(
    (player) => getHeroById(player.heroId ?? 0)?.localized_name ?? []
  )

  const translations = await Promise.all(
    messages.map(async ({ message, playerId, recentMessages }) => {
      try {
        const text = await translateChatMessage(
          { heroNames, message, recentMessages },
          language,
          async (...args) => await deeplClient.translateText(...args)
        )
        const translation = await moderateText(text ?? undefined)
        if (translation === undefined || translation.length === 0) {
          return null
        }
        return `${getSpeakerLabel(dotaClient, players, playerId)}: ${translation}`
      } catch (error) {
        // Winston adds a field named `message` to the title, which is sent to Sentry.
        logger.error('[Translate] Error:', { error, text: message })
        return null
      }
    })
  )

  const mergedMessage = translations.filter((part) => part !== null).join(' | ')
  if (mergedMessage.length === 0) {
    return
  }

  if (translateOnOverlay) {
    server.io.to(dotaClient.client.token).emit('chatMessage', {
      message: mergedMessage,
      timestamp: Date.now(),
    })
  }

  if (translateInChat) {
    const translatedChatMessages = formatTranslatedInGameChatMessages(
      mergedMessage,
      dotaClient.client.locale
    )
    sayChatReplies(dotaClient.client.name, translatedChatMessages)
  }
}

const processTranslationBuffer = async function processTranslationBuffer(
  ...args: Parameters<typeof translateBatch>
): Promise<void> {
  try {
    await translateBatch(...args)
  } catch (error) {
    logger.error('[Translate] Failed to send translation batch', { error })
  }
}

eventHandler.registerEvent(`event:${DotaEventTypes.ChatMessage}`, {
  handler: async (dotaClient, event: ChatMessageEvent) => {
    if (!dotaClient.client.stream_online) {
      return
    }
    if (!isPlayingMatch(dotaClient.client.gsi)) {
      return
    }

    const prepared = await prepareChatMessage(dotaClient.client, event, chatFeatures, moderateText)
    if (prepared === null) {
      return
    }
    const { countChatting, message, translation } = prepared

    if (countChatting) {
      const severity = shouldTriggerChattingAlert(
        dotaClient.client.name,
        event.player_id,
        message.split(/\s+/u).length
      )
      if (severity > 0) {
        sendChattingAlert(dotaClient, event.player_id, severity)
      }
    }

    if (translation === null) {
      return
    }

    const clientKey = dotaClient.client.name
    const line = { playerId: event.player_id, text: message }
    const buffer = translationBuffers.get(clientKey)
    if (buffer) {
      buffer.push(line)
      return
    }

    const batch = [line]
    translationBuffers.set(clientKey, batch)
    setTimeout(() => {
      // Messages arriving while DeepL is in flight belong to the next batch.
      translationBuffers.delete(clientKey)
      void processTranslationBuffer(batch, dotaClient, translation)
    }, TRANSLATION_DEBOUNCE_TIME)
  },
})
