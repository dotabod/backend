import { t } from 'i18next'

import { splitChatReplies } from '../../../twitch/lib/chat-replies.js'

const MERGED_PART_SEPARATOR = ' | '

export const formatTranslatedSpeakerLabel = function formatTranslatedSpeakerLabel(
  heroName: string,
  playerId: number,
  locale: string
): string {
  const fallbackSpeakerLabels = new Set([
    t('chatTranslation.legacyHeroLabel', {
      lng: locale,
      playerId,
    }),
    `${playerId}`,
  ])
  if (fallbackSpeakerLabels.has(heroName)) {
    // No hero resolved — use a neutral label. Never expose the numeric player_id
    // here: it's 0-indexed (off-by-one from the 1-10 top bar) and reshuffled at
    // 8500+, so "Player 9" would wrongly imply the 9th-slot / Green player.
    return t('chatTranslation.unknownPlayer', { lng: locale })
  }
  // Hero resolved — show only the name. Deliberately omit a "(P9)" player_id
  // suffix: player_id is 0-indexed (off-by-one from the 1-10 top bar) and
  // reshuffled at 8500+, so it would mislead viewers about slot/color.
  return heroName
}

// Decides the speaker name shown for a translated in-game chat line.
// For 8500+ players whose slot wasn't found in the roster, event.player_id is
// reshuffled (verified live) so a heroColors guess would be the wrong player —
// fall back to a neutral "Player N" label instead. Sub-8500 keeps the resolved
// name/color, and we use the player_id string only when nothing else is known.
export const resolveTranslatedHeroName = function resolveTranslatedHeroName(params: {
  heroName: string
  playerId: number
  foundInMatchPlayers: boolean
  isHighMmr: boolean
  locale: string
}): string {
  const { heroName, playerId, foundInMatchPlayers, isHighMmr, locale } = params
  if (!foundInMatchPlayers && isHighMmr) {
    return t('chatTranslation.legacyHeroLabel', { lng: locale, playerId })
  }
  return heroName || String(playerId)
}

export const formatTranslatedInGameChatMessage = function formatTranslatedInGameChatMessage(
  message: string,
  locale: string
): string {
  return t('chatTranslation.message', {
    lng: locale,
    message,
  })
}

export const formatTranslatedInGameChatMessages = function formatTranslatedInGameChatMessages(
  mergedMessage: string,
  locale: string,
  maxLength?: number
): string[] {
  return splitChatReplies(
    mergedMessage.split(MERGED_PART_SEPARATOR),
    MERGED_PART_SEPARATOR,
    (text) => formatTranslatedInGameChatMessage(text, locale),
    maxLength
  )
}
