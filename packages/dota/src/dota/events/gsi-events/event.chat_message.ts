import { moderateText } from '@dotabod/profanity-filter'
import { logger } from '@dotabod/shared-utils'
import { DeepLClient } from 'deepl-node'
import type { TargetLanguageCode } from 'deepl-node'

import { chatClient, sayChatReplies } from '../../../twitch/chat-client'
import { DotaEventTypes } from '../../../types'
import type { ChatMessageEvent } from '../../../types'
import { is8500Plus } from '../../../utils/index'
import type { GSIHandlerType } from '../../gsi-handler-types'
import { getHeroNameOrColor } from '../../lib/heroes'
import { isPlayingMatch } from '../../lib/is-playing-match'
import { MatchDataService } from '../../lib/matchData'
import { server } from '../../server'
import eventHandler from '../event-handler'
import { prepareChatMessage } from './prepare-chat-message.js'
import { translateChatMessage } from './translate-chat-message.js'
import type { ChatTranslationRequest } from './translate-chat-message.js'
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

// Buffer for translation messages
interface TranslationMessage extends ChatTranslationRequest {
  speakerLabel: string
}

const translationBuffers = new Map<string, TranslationMessage[]>()

// Earlier chat tells DeepL what a short reply like "took it" refers to
const RECENT_MESSAGE_LIMIT = 5
// 60 seconds
const RECENT_MESSAGE_WINDOW = 60_000
// Weak keys drop a streamer's chat along with their handler
const recentMessages = new WeakMap<GSIHandlerType, { text: string; timestamp: number }[]>()

const takeRecentMessages = function takeRecentMessages(
  dotaClient: GSIHandlerType,
  message: string
): string[] {
  const timestamp = Date.now()
  const recent = (recentMessages.get(dotaClient) ?? []).filter(
    (item) => timestamp - item.timestamp < RECENT_MESSAGE_WINDOW
  )
  recentMessages.set(
    dotaClient,
    [...recent, { text: message, timestamp }].slice(-RECENT_MESSAGE_LIMIT)
  )
  return recent.map((item) => item.text)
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

const translateBatch = async function translateBatch(
  buffer: TranslationMessage[],
  dotaClient: GSIHandlerType,
  translateInChat: boolean,
  translateOnOverlay: boolean,
  typedLanguage: TargetLanguageCode
) {
  if (buffer.length === 0) {
    return
  }

  // Translate all messages in parallel
  const translationPromises = buffer.map(async (item) => {
    try {
      const text = await translateChatMessage(
        item,
        typedLanguage,
        async (...args) => await deeplClient.translateText(...args)
      )
      if (text === null) {
        return null
      }
      return { speakerLabel: item.speakerLabel, translation: await moderateText(text) }
    } catch (error) {
      logger.error('[Translate] Error:', { error, message: item.message })
      return null
    }
  })

  const translations = await Promise.all(translationPromises)
  const validTranslations = translations.filter((t) => t !== null)

  if (validTranslations.length === 0) {
    return
  }

  // Group translations by hero and merge messages from same hero
  const heroMessages = new Map<string, string[]>()
  for (const translation of validTranslations) {
    if (
      translation.translation !== null &&
      translation.translation !== undefined &&
      translation.translation.length > 0
    ) {
      if (!heroMessages.has(translation.speakerLabel)) {
        heroMessages.set(translation.speakerLabel, [])
      }
      heroMessages.get(translation.speakerLabel)!.push(translation.translation)
    }
  }

  // Format the merged message
  const mergedParts: string[] = []
  for (const [heroName, messages] of heroMessages) {
    if (messages.length === 1) {
      mergedParts.push(`${heroName}: ${messages[0]}`)
    } else {
      // Multiple messages from same hero - join with commas
      mergedParts.push(`${heroName}: ${messages.join(', ')}`)
    }
  }

  const mergedMessage = mergedParts.join(' | ')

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

    // Get hero name
    const roster = await new MatchDataService(dotaClient.client).resolveRoster()
    const { players } = roster
    let playerIdIndex = players.findIndex((p) => p.slot === event.player_id)
    const foundInMatchPlayers = playerIdIndex !== -1
    if (!foundInMatchPlayers) {
      playerIdIndex = event.player_id
    }
    const heroName = getHeroNameOrColor(players[playerIdIndex]?.heroId ?? 0, playerIdIndex)
    const displayHeroName = resolveTranslatedHeroName({
      foundInMatchPlayers,
      heroName,
      isHighMmr: is8500Plus(dotaClient.client),
      locale: dotaClient.client.locale,
      playerId: event.player_id,
    })
    const speakerLabel = formatTranslatedSpeakerLabel(
      displayHeroName,
      event.player_id,
      dotaClient.client.locale
    )

    // Resolve the roster before taking a buffer. A failed lookup must not leave
    // an entry without a timer, and a slow lookup can outlive the previous batch.
    const clientKey = dotaClient.client.name
    const buffer = translationBuffers.get(clientKey)
    const item = {
      message,
      recentMessages: takeRecentMessages(dotaClient, message),
      speakerLabel,
    }
    if (buffer) {
      buffer.push(item)
      return
    }

    const batch = [item]
    translationBuffers.set(clientKey, batch)
    setTimeout(() => {
      // Messages arriving while DeepL is in flight belong to the next batch.
      translationBuffers.delete(clientKey)
      void processTranslationBuffer(
        batch,
        dotaClient,
        translation.translateInChat,
        translation.translateOnOverlay,
        translation.language
      )
    }, TRANSLATION_DEBOUNCE_TIME)
  },
})
