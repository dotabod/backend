import { moderateText } from '@dotabod/profanity-filter'
import { logger } from '@dotabod/shared-utils'
import { DeepLClient } from 'deepl-node'
import type { TargetLanguageCode } from 'deepl-node'
import { franc } from 'franc'

import { DBSettings, getValueOrDefault } from '../../../settings'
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
import {
  formatTranslatedInGameChatMessages,
  formatTranslatedSpeakerLabel,
  resolveTranslatedHeroName,
} from './translation-message-format'

const disableTranslation = false
const authKey = process.env.DEEPL_KEY ?? ''
const deeplClient = new DeepLClient(authKey)

// Unsupported locales have no DeepL target. Use the SDK's language codes.
const DEEPL_LANGUAGE_MAP = new Map<string, TargetLanguageCode>([
  ['cs-CZ', 'cs'],
  ['da-DK', 'da'],
  ['de-DE', 'de'],
  ['el-GR', 'el'],
  ['en', 'en-US'],
  ['en-US', 'en-US'],
  ['es-ES', 'es'],
  ['fi-FI', 'fi'],
  ['fr-FR', 'fr'],
  ['hu-HU', 'hu'],
  ['it-IT', 'it'],
  ['ja-JP', 'ja'],
  ['ko-KR', 'ko'],
  ['nl-NL', 'nl'],
  ['no-NO', 'nb'],
  ['pl-PL', 'pl'],
  ['pt-BR', 'pt-BR'],
  ['pt-PT', 'pt-PT'],
  ['ro-RO', 'ro'],
  ['ru-RU', 'ru'],
  ['sv-SE', 'sv'],
  ['tr-TR', 'tr'],
  ['uk-UA', 'uk'],
  ['zh-CN', 'zh'],
  ['zh-TW', 'zh'],
])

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
const disableChatterMessage = true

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
interface TranslationMessage {
  message: string
  speakerLabel: string
}

const translationBuffers = new Map<string, TranslationMessage[]>()

const detectNonLatinCharacters = function detectNonLatinCharacters(message: string): boolean {
  const hasCyrillic = /[\u0400-\u04FF]/u.test(message)
  const hasArabic = /[\u0600-\u06FF]/u.test(message)
  const hasChinese = /[\u4E00-\u9FFF]/u.test(message)
  const hasJapanese = /[\u3040-\u309F\u30A0-\u30FF]/u.test(message)
  const hasKorean = /[\uAC00-\uD7AF\u1100-\u11FF]/u.test(message)
  return hasCyrillic || hasArabic || hasChinese || hasJapanese || hasKorean
}

const isLikelyEnglish = function isLikelyEnglish(message: string): boolean {
  const englishWords =
    /\b(the|and|or|but|in|on|at|to|for|of|with|by|an|a|is|are|was|were|be|been|being|have|has|had|do|does|did|will|would|could|should|may|might|must|can|shall|this|that|these|those|here|there|where|when|why|how|what|who|which|all|some|any|every|most|many|much|few|little|no|not|yes|ok|okay|hi|hello|hey|bye|good|bad|big|small|long|short|hot|cold|new|old|high|low|right|wrong|true|false|first|last|next|now|then|soon|later|before|after|up|down|in|out|on|off|over|under|above|below|left|right|front|back|inside|outside|open|close|full|empty|fast|slow|easy|hard|quick|quickly|slowly|carefully|well|badly|better|best|worse|worst|more|most|less|least|many|much|few|little|some|any|every|all|no|none|nothing|something|anything|everything|everyone|someone|anyone|noone)\b/giu

  const wordCount = message.split(/\s+/u).length
  const englishWordMatches = (message.match(englishWords) ?? []).length
  const englishRatio = wordCount > 0 ? englishWordMatches / wordCount : 0
  const hasNonLatinChars = detectNonLatinCharacters(message)

  return !hasNonLatinChars && englishRatio > 0.3 && /^[a-zA-Z\s\d.,!?\-'"()]+$/u.test(message)
}

const normalizeText = function normalizeText(text: string): string {
  return (
    text
      // Remove punctuation
      .replaceAll(/[^\w\s]/gu, '')
      // Normalize spaces
      .replaceAll(/\s+/gu, ' ')
      .toLowerCase()
      .trim()
  )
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
    const detectedLang = franc(item.message, { minLength: 3 })
    const isEnglish = detectedLang === 'eng' || detectedLang === 'sco'

    if (!isEnglish && !isLikelyEnglish(item.message) && detectedLang !== 'und') {
      try {
        const { text } = await deeplClient.translateText(item.message, null, typedLanguage)
        const moderatedTranslation = await moderateText(text)

        // Skip if translation is identical or too short
        const normalizedOriginal = normalizeText(item.message)
        const normalizedTranslation = normalizeText(text)
        if (normalizedTranslation === normalizedOriginal || normalizedTranslation.length < 3) {
          return null
        }

        return {
          speakerLabel: item.speakerLabel,
          translation: moderatedTranslation,
        }
      } catch (error) {
        logger.error('[Translate] Error:', { error, message: item.message })
        return null
      }
    }
    return null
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

const shouldCountChatting = function shouldCountChatting(
  { client }: GSIHandlerType,
  playerId: number
): boolean {
  if (disableChatterMessage || client.gsi?.player?.player_slot !== playerId) {
    return false
  }

  return getValueOrDefault(
    DBSettings.chatters,
    client.settings,
    client.subscription,
    'chattingSpamEmote'
  ).chattingSpamEmote.enabled
}

const getTranslationOptions = function getTranslationOptions({ client }: GSIHandlerType) {
  if (disableTranslation || authKey.length === 0) {
    return null
  }

  const { settings, subscription } = client
  const translateInChat = getValueOrDefault(DBSettings.autoTranslate, settings, subscription)
  const translateOnOverlay = getValueOrDefault(
    DBSettings.translateOnOverlay,
    settings,
    subscription
  )
  if (!translateInChat && !translateOnOverlay) {
    return null
  }

  const language = DEEPL_LANGUAGE_MAP.get(
    getValueOrDefault(DBSettings.translationLanguage, settings, subscription)
  )
  if (language === undefined) {
    return null
  }
  return { language, translateInChat, translateOnOverlay }
}

eventHandler.registerEvent(`event:${DotaEventTypes.ChatMessage}`, {
  handler: async (dotaClient, event: ChatMessageEvent) => {
    if (!dotaClient.client.stream_online) {
      return
    }
    if (!isPlayingMatch(dotaClient.client.gsi)) {
      return
    }

    const countChatting = shouldCountChatting(dotaClient, event.player_id)
    const translation = getTranslationOptions(dotaClient)
    if (!countChatting && translation === null) {
      return
    }

    const message = await moderateText(event.message?.trim())
    if (message === null || message === undefined || message.length === 0 || message === '***') {
      return
    }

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
    const item = { message, speakerLabel }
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
