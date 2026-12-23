import type { TargetLanguageCode } from 'deepl-node'

import { DBSettings, getValueOrDefault } from '../../../settings.js'
import type { ChatMessageEvent, SocketClient } from '../../../types.js'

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

const shouldCountChatting = function shouldCountChatting(
  client: SocketClient,
  playerId: number
): boolean {
  if (client.gsi?.player?.player_slot !== playerId) {
    return false
  }

  return getValueOrDefault(
    DBSettings.chatters,
    client.settings,
    client.subscription,
    'chattingSpamEmote'
  ).chattingSpamEmote.enabled
}

const getTranslationOptions = function getTranslationOptions(client: SocketClient) {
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

interface ChatFeatures {
  chatting: boolean
  translation: boolean
}

export interface PreparedMessage {
  countChatting: boolean
  message: string
  translation: ReturnType<typeof getTranslationOptions>
}

// Moderate only messages that an enabled feature can consume. Keep the check
// ahead of counting words, resolving a roster or passing any text to DeepL.
export const prepareChatMessage = async function prepareChatMessage(
  client: SocketClient,
  event: Pick<ChatMessageEvent, 'message' | 'player_id'>,
  features: ChatFeatures,
  moderate: (message: string | undefined) => Promise<string | undefined>
): Promise<PreparedMessage | null> {
  const countChatting = features.chatting && shouldCountChatting(client, event.player_id)
  const translation = features.translation ? getTranslationOptions(client) : null
  if (!countChatting && translation === null) {
    return null
  }

  const message = await moderate(event.message?.trim())
  if (message === undefined || message.length === 0 || message === '***') {
    return null
  }
  return { countChatting, message, translation }
}
