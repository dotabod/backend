import './command-loader'
import { getTwitchAPI, logger } from '@dotabod/shared-utils'
import {
  EventSubChannelPollBeginEvent,
  EventSubChannelPollEndEvent,
  EventSubChannelPollProgressEvent,
  EventSubChannelPredictionBeginEvent,
  EventSubChannelPredictionEndEvent,
  EventSubChannelPredictionLockEvent,
  EventSubChannelPredictionProgressEvent,
} from '@twurple/eventsub-base'
import { t } from 'i18next'
import { io as socketIo } from 'socket.io-client'
import type { Socket } from 'socket.io-client'

import getDBUser from '../db/get-db-user'
import findUser, { getTokenFromTwitchId } from '../dota/lib/connected-streamers'
import { plebMode } from '../dota/lib/consts'
import { getDotabodRankProfile, getRankTitle } from '../dota/lib/ranks'
import { server } from '../dota/server'
import { DBSettings, getValueOrDefault } from '../settings'
import { twitchChat } from '../steam/ws'
import { chatClient, commandMessageIdContext } from './chat-client'
import { checkAltAccount } from './check-alt-account'
import commandHandler from './lib/command-handler'

const chatPermission = function chatPermission(info: {
  isBroadcaster: boolean
  isMod: boolean
  isSubscriber: boolean
}): number {
  if (info.isBroadcaster) {
    return 3
  }
  if (info.isMod) {
    return 2
  }
  return info.isSubscriber ? 1 : 0
}

// Map to track the last time a rank warning message was sent to a channel
const lastRankWarningTimestamps: Record<string, number> = {}
// 30 seconds
const RANK_WARNING_COOLDOWN_MS = 30_000

const warnForRank = function warnForRank(
  channel: string,
  user: string,
  userRankTier: number,
  rankOnlySettings: { minimumRank?: string | null; minimumRankTier: number },
  locale: string | null | undefined
): void {
  // Send a warning message, but with rate limiting PER CHANNEL
  const now = Date.now()
  const lastWarningTime = lastRankWarningTimestamps[channel] || 0

  if (now - lastWarningTime > RANK_WARNING_COOLDOWN_MS) {
    const requiredRank =
      (rankOnlySettings.minimumRank ?? '') === ''
        ? getRankTitle(rankOnlySettings.minimumRankTier)
        : rankOnlySettings.minimumRank
    const userRank = getRankTitle(userRankTier)

    chatClient.say(
      channel,
      t('rankOnlyMode', {
        lng: (locale ?? '') === '' ? 'en' : locale,
        name: user,
        requiredRank,
        url: 'dotabod.com/verify',
        userRank: userRank || 'Uncalibrated',
      })
    )

    lastRankWarningTimestamps[channel] = now
  }
}
const shouldSkipCommand = function shouldSkipCommand(disabled: boolean, text: string): boolean {
  const [word] = text.split(' ')
  const toggleCommand = commandHandler.commands.get('toggle')
  return disabled && word !== '!toggle' && toggleCommand?.aliases?.includes(word.slice(1)) !== true
}
let disableAltAccountCheck = true

logger.info("Starting 'twitch' package")

twitchChat.on('connect', () => {
  logger.info('We alive on dotabod chat server!')
})

twitchChat.on('disconnect', (reason, details) => {
  logger.warn('Disconnected from dotabod chat server', { details, reason })
})

// Function to check if a user meets the rank requirement
const getUserRankTier = async function getUserRankTier(twitchUsername: string): Promise<number> {
  try {
    const profile = await getDotabodRankProfile(twitchUsername)
    return profile?.rank_tier ?? 0
  } catch {
    return 0
  }
}

const lastMissingUserMessageTimestamps: Record<string, number> = {}

const warnMissingUser = function warnMissingUser(
  channel: string,
  channelId: string,
  user: string,
  text: string,
  reason: string
): void {
  const now = Date.now()
  const lastMessageTime = lastMissingUserMessageTimestamps[channel] ?? 0
  const RATE_LIMIT_MS = 10_000
  const shouldSendMessage = now - lastMessageTime > RATE_LIMIT_MS

  if (shouldSendMessage && text.startsWith('!')) {
    logger.info('[TWITCH] Missing user', { channel, channelId, reason, user })
    chatClient.say(channel, t('missingUser', { lng: 'en' }))
    lastMissingUserMessageTimestamps[channel] = now
  }
}
twitchChat.on(
  'msg',
  async (
    channel: string,
    user: string,
    text: string,
    {
      channelId,
      commandMessageId,
      userInfo,
      messageId,
    }: {
      channelId: string
      commandMessageId?: string
      userInfo: {
        isMod: boolean
        isBroadcaster: boolean
        isSubscriber: boolean
        userId: string
      }
      messageId: string
    }
  ) => {
    if (!channelId) {
      logger.error('No channelId', { channel, text, user })
      return
    }

    // Skip rank check for mods and broadcasters
    const isStaff = userInfo.isMod || userInfo.isBroadcaster

    // So we can get the users settings cuz some commands are disabled
    // This runs every command, but its cached so no hit on db
    const { result: client, reason } = await getDBUser({ twitchId: channelId })
    if (!client) {
      warnMissingUser(channel, channelId, user, text, reason)
      return
    }

    delete lastMissingUserMessageTimestamps[channel]

    if (text === '!altcheck' && (userInfo.userId === '32474777' || isStaff)) {
      disableAltAccountCheck = !disableAltAccountCheck
      return
    }

    // Looks up the chatter's followage date, and their Twitch account creation date, and if its within 10 days of each other, sends a message replying to them
    // Only check this for now
    const shouldCheckAltAccount = !disableAltAccountCheck && channelId === '40754777'
    if (shouldCheckAltAccount) {
      await checkAltAccount(channel, user, channelId, userInfo, messageId, client)
    }

    // Check if rankOnly mode is enabled
    const rankOnlySettings = getValueOrDefault(
      DBSettings.rankOnly,
      client.settings,
      client.subscription
    )

    // If rankOnly is enabled and the user isn't staff, check their rank
    if (rankOnlySettings.enabled && !isStaff) {
      // Check the user's rank
      const userRankTier = await getUserRankTier(user)

      // If they don't meet the rank requirement, delete the message
      if (userRankTier < rankOnlySettings.minimumRankTier) {
        try {
          const api = await getTwitchAPI(process.env.TWITCH_BOT_PROVIDERID)

          // Do this as the bot which should be a moderator in the channel
          await api.asUser(process.env.TWITCH_BOT_PROVIDERID!, async (ctx) => {
            const requiredRank =
              rankOnlySettings.minimumRank || getRankTitle(rankOnlySettings.minimumRankTier)
            await ctx.moderation.banUser(channelId, {
              duration: 30,
              reason: t('rankOnlyMode', {
                lng: client.locale || 'en',
                name: user,
                requiredRank,
                url: 'dotabod.com/verify',
              }),
              user: userInfo.userId,
            })
          })
        } catch (error) {
          logger.error('[TWITCH] Failed to delete message or timeout user', {
            channel,
            error,
            messageId,
            user,
          })
        }

        warnForRank(channel, user, userRankTier, rankOnlySettings, client.locale)
        return
      }
    }

    // Letting one pleb in
    if (plebMode.has(channelId) && !isStaff && !userInfo.isSubscriber) {
      plebMode.delete(channelId)
      const api = await getTwitchAPI(process.env.TWITCH_BOT_PROVIDERID)
      await api.asUser(process.env.TWITCH_BOT_PROVIDERID!, async (ctx) => {
        await ctx.chat.updateSettings(channelId, {
          emoteOnlyModeEnabled: false,
          subscriberOnlyModeEnabled: true,
        })
      })
      chatClient.say(
        channel,
        t('pleb', { context: 'off', emote: 'EZ Clap', lng: 'en', name: user })
      )
      return
    }

    if (!text.startsWith('!')) {
      return
    }

    const isBotDisabled = getValueOrDefault(
      DBSettings.commandDisable,
      client.settings,
      client.subscription
    )
    if (shouldSkipCommand(isBotDisabled, text)) {
      logger.debug('Bot is disabled', { channel, text, user })
      return
    }

    // Handle the incoming message using the command handler
    // to address v7 twurple removing #, but my db having # for command stats
    // add a hashtag to the beginning of the channel name if its not there already
    const channelName = channel.startsWith('#') ? channel : `#${channel}`
    const permission = chatPermission(userInfo)
    await commandMessageIdContext.run(commandMessageId ?? messageId, async () => {
      await commandHandler.handleMessage({
        channel: { client, id: channelId, name: channelName, settings: client.settings },
        content: text,
        user: { messageId, name: user, permission, userId: userInfo.userId },
      })
    })
  }
)

const events = {
  subscribeToChannelPollBeginEvents: EventSubChannelPollBeginEvent,
  subscribeToChannelPollEndEvents: EventSubChannelPollEndEvent,
  subscribeToChannelPollProgressEvents: EventSubChannelPollProgressEvent,
  subscribeToChannelPredictionBeginEvents: EventSubChannelPredictionBeginEvent,
  subscribeToChannelPredictionEndEvents: EventSubChannelPredictionEndEvent,
  subscribeToChannelPredictionLockEvents: EventSubChannelPredictionLockEvent,
  subscribeToChannelPredictionProgressEvents: EventSubChannelPredictionProgressEvent,
}

twitchChat.on('event', (eventName: keyof typeof events, broadcasterId: string, data: unknown) => {
  // Can start doing something with the events

  const token = getTokenFromTwitchId(broadcasterId)
  if (token === null || token.length === 0) {
    return
  }

  const client = findUser(token)
  if (!client) {
    return
  }

  const isEnabled = getValueOrDefault(DBSettings.livePolls, client.settings, client.subscription)
  if (!isEnabled) {
    return
  }

  server.io.to(token).emit('channelPollOrBet', data, eventName)
})

export const twitchEvent: Socket = socketIo(`ws://${process.env.HOST_TWITCH_EVENTS}:5015`)
twitchEvent.on('connect', () => {
  logger.info('We alive on dotabod twitch events server!')
})
