import { t } from 'i18next'

import { getTodayHeroStats } from '../../db/get-today-hero-stats'
import { DBSettings } from '../../settings'
import { chatClient, sayChatReplies } from '../chat-client'
import { fitChatPart, splitChatReplies } from '../lib/chat-replies.js'
import commandHandler from '../lib/command-handler'
import type { MessageType } from '../lib/command-handler'

// Format a single hero stat: "Hero 3W 1L", "Hero 2W", or "Hero 1L"
const formatHeroStat = function formatHeroStat(
  heroName: string,
  wins: number,
  losses: number
): string {
  if (wins && losses) {
    return `${heroName} ${wins}W ${losses}L`
  }
  if (wins) {
    return `${heroName} ${wins}W`
  }
  return `${heroName} ${losses}L`
}

commandHandler.registerCommand('today', {
  aliases: ['td'],
  dbkey: DBSettings.commandToday,
  handler: async (message: MessageType) => {
    const {
      channel: { name: channel, client },
    } = message

    if (client.steam32Id === null || client.steam32Id === 0) {
      chatClient.say(
        channel,
        client.multiAccount !== undefined && client.multiAccount !== 0
          ? t('multiAccount', {
              lng: client.locale,
              url: 'dotabod.com/dashboard/features',
            })
          : t('unknownSteam', { lng: client.locale }),
        message.user.messageId
      )
      return
    }

    const heroStats = await getTodayHeroStats({
      streamStartDate: client.stream_start_date,
      token: client.token,
    })

    if (!heroStats.length) {
      chatClient.say(channel, t('today.noGames', { lng: client.locale }), message.user.messageId)
      return
    }

    // A single hero makes the summary a verbatim repeat of the breakdown, so collapse to one line
    if (heroStats.length === 1) {
      const [stat] = heroStats
      const formatSingle = (heroName: string) =>
        t('today.single', {
          heroName,
          lng: client.locale,
          losses: stat.losses,
          wins: stat.wins,
        })
      const name = fitChatPart(stat.heroName, formatSingle)
      chatClient.say(channel, formatSingle(name), message.user.messageId)
      return
    }

    // Calculate totals
    const totalWins = heroStats.reduce((sum, stat) => sum + stat.wins, 0)
    const totalLosses = heroStats.reduce((sum, stat) => sum + stat.losses, 0)
    const totalGames = totalWins + totalLosses

    const summaryStr = t('today.summary', {
      count: totalGames,
      lng: client.locale,
      losses: totalLosses,
      total: totalGames,
      wins: totalWins,
    })

    // Reserve both the score and localized summary before trimming a long
    // fallback name. Never let truncation remove the result of the command.
    const formattedStats = heroStats.map(({ heroName, wins, losses }, index) => {
      const summary = index === heroStats.length - 1 ? ` · ${summaryStr}` : ''
      const format = (name: string) => formatHeroStat(name, wins, losses) + summary
      return format(fitChatPart(heroName, format))
    })
    const chunks = splitChatReplies(formattedStats, ' | ')

    sayChatReplies(channel, chunks, message.user.messageId)
  },
})
