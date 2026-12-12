import { lstatSync, readdirSync } from 'node:fs'
import { join } from 'node:path'

import {
  checkBotStatus,
  checkSupabaseHealth,
  getTwitchAPI,
  logger,
  startHeartbeat,
} from '@dotabod/shared-utils'
import { use } from 'i18next'
import FsBackend from 'i18next-fs-backend'
import type { FsBackendOptions } from 'i18next-fs-backend'

import { ensureEventSubInitialized } from './conduit-setup'
import { clearDisableCache } from './disable-cache'
import { isEventsubConnected } from './event-sub-socket'
import { sendSocketChat } from './socket-chat.js'
import { setupSocketServer } from './utils/socket-manager'

process.on('SIGTERM', () => process.exit(0))
process.on('SIGINT', () => process.exit(0))

const isNonEmptyText = function isNonEmptyText(value: string | null | undefined): value is string {
  return value !== null && value !== undefined && value.length > 0
}

if (!isNonEmptyText(process.env.TWITCH_BOT_PROVIDERID)) {
  throw new Error('TWITCH_BOT_PROVIDERID not set')
}

if (!isNonEmptyText(process.env.TWITCH_BOT_USERNAME)) {
  logger.warn('TWITCH_BOT_USERNAME not set, using "dotabod" as default')
  process.env.TWITCH_BOT_USERNAME = 'dotabod'
}

const startup = async function startup() {
  try {
    // Before the first await, so no connection can arrive ahead of its handlers.
    setupSocketServer((socket) => {
      // dota asks for this when a streamer re-enables the bot
      socket.on('clear-disable-cache', ({ userId }: { userId: string }) => {
        clearDisableCache(userId)
      })

      socket.on(
        'say',
        (
          providerAccountId: string,
          text: string,
          replyParentId?: string,
          commandId?: string,
          partIndex?: number
        ) => {
          void sendSocketChat(
            {
              broadcaster_id: providerAccountId,
              message: text || "I'm sorry, I can't do that",
              reply_parent_message_id: replyParentId,
              sender_id: process.env.TWITCH_BOT_PROVIDERID ?? '',
            },
            commandId,
            partIndex
          )
        }
      )

      socket.on('whisper', async (channel: string, text: string) => {
        try {
          const api = await getTwitchAPI()
          await api.whispers.sendWhisper(process.env.TWITCH_BOT_PROVIDERID!, channel, text)
        } catch (error) {
          logger.error('could not whisper', error)
        }
      })
    })

    const isBanned = await checkBotStatus()
    if (isBanned) {
      logger.error('Bot is banned!')
    }

    await use(FsBackend).init<FsBackendOptions>({
      backend: {
        loadPath: join('./locales/{{lng}}/{{ns}}.json'),
      },
      defaultNS: 'translation',
      fallbackLng: 'en',
      initAsync: false,
      lng: 'en',
      preload: readdirSync(join('./locales')).filter((fileName: string) => {
        const joinedPath = join(join('./locales'), fileName)
        return lstatSync(joinedPath).isDirectory()
      }),
    })

    logger.info('Loaded i18n for chat')

    // Report liveness to the Uptime Kuma push monitor
    startHeartbeat()

    // Report whether the bot's Twitch EventSub connection is live (separate monitor)
    startHeartbeat({
      debounceMs: 90_000,
      getStatus: () => ({
        msg: isEventsubConnected() ? 'connected' : 'eventsub disconnected',
        up: isEventsubConnected(),
      }),
      name: 'eventsub heartbeat',
      url: process.env.KUMA_PUSH_URL_EVENTSUB,
    })

    // Dependency-aware Supabase probe: the liveness ping above stays green even
    // when the container can't reach Supabase, so every account/token lookup
    // can fail silently (as it did in the 2026-05-29 network incident).
    startHeartbeat({
      debounceMs: 90_000,
      getStatus: checkSupabaseHealth,
      name: 'twitch-chat supabase heartbeat',
      url: process.env.KUMA_PUSH_URL_SUPABASE,
    })

    // Initialize Twitch EventSub connection. If twitch-events isn't reachable
    // yet, this attempt fails — but the eventsSocket 'connect' handler in
    // conduitSetup re-runs it whenever the link to twitch-events comes (back) up,
    // so EventSub self-heals instead of staying dead until a manual restart.
    await ensureEventSubInitialized('startup')
  } catch (error) {
    logger.error('Error during startup', error)
    process.exit(1)
  }
}

// Start the service and handle any uncaught errors
startup().catch((error) => {
  logger.error('Fatal error during startup', error)
  process.exit(1)
})
