import {
  botStatus,
  getTwitchHeaders,
  logger,
  updateConduitShard as sharedUpdateConduitShard,
} from '@dotabod/shared-utils'

import type { TwitchEventTypes } from './event-handlers/events'
import { offlineEvent } from './event-handlers/offline-event'
import { onlineEvent } from './event-handlers/online-event'
import { transformBetData } from './event-handlers/transform-bet-data'
import { transformPollData } from './event-handlers/transform-poll-data'
import { updateUserEvent } from './event-handlers/update-user-event'
import { EventsubSocket, isEventsubConnected } from './event-sub-socket'
import { twitchEvent } from './events'
import { handleChatMessage } from './handle-chat'
import { acceptRevocation, expireRevocations } from './revocation-window.js'
import { emitEvent, hasDotabodSocket } from './utils/socket-manager'

const _headers = await getTwitchHeaders()

// Create a socket client to connect to the twitch-events service
const eventsSocket = twitchEvent

// Self-heal guard. initializeSocket() fetches the conduit over the eventsSocket
// connection to twitch-events, so it can only succeed once that link is up.
// Historically init ran only at startup + one 30s retry, so if twitch-events
// was down/crash-looping during both attempts, EventSub stayed dead until a
// manual restart (2026-05-29). Driving (re)init off the 'connect' event means
// EventSub re-establishes on its own the moment twitch-events comes back.
let eventSubInitInFlight = false

// The one live EventsubSocket. initializeSocket() disposes this before creating
// its replacement so re-init paths can never accumulate sockets.
let currentSocket: EventsubSocket | null = null

export const ensureEventSubInitialized = async function ensureEventSubInitialized(
  reason: string
): Promise<void> {
  if (eventSubInitInFlight) {
    return
  }
  // A plain socket.io reconnect while EventSub is already live needs no re-init.
  if (isEventsubConnected()) {
    return
  }
  eventSubInitInFlight = true
  try {
    logger.info('[TWITCHCHAT] Ensuring EventSub is initialized', { reason })
    await initializeSocket()
  } catch (error) {
    logger.error('[TWITCHCHAT] EventSub initialization failed', {
      error: error instanceof Error ? error.message : String(error),
      reason,
    })
  } finally {
    eventSubInitInFlight = false
  }
}

// Every twitch-events deploy drops this link for a few seconds and socket.io reconnects by
// itself. Report it once per outage, and only when it lasts.
const LINK_OUTAGE_REPORT_MS = 60_000
let linkDownSince: number | null = null
let linkOutageReported = false

eventsSocket.on('connect', () => {
  linkDownSince = null
  linkOutageReported = false
  logger.info('[TWITCHCHAT] Connected to twitch-events service')
  // Recover EventSub whenever we (re)gain the link to twitch-events.
  void ensureEventSubInitialized('eventsSocket connect')
})

eventsSocket.on('connect_error', (error) => {
  linkDownSince ??= Date.now()
  const shouldReport = !linkOutageReported && Date.now() - linkDownSince >= LINK_OUTAGE_REPORT_MS
  linkOutageReported ||= shouldReport
  const log = shouldReport ? logger.error : logger.warn
  log('[TWITCHCHAT] Failed to connect to twitch-events service', { error: error.message })
})

eventsSocket.on('disconnect', (reason) => {
  logger.info('[TWITCHCHAT] Disconnected from twitch-events service', { reason })
})

// Watchdog: the connect-driven self-heal above can miss a recovery when the link
// to twitch-events flaps mid-init. If the socket drops while getConduitId() is
// waiting, eventSubInitInFlight stays true; the reconnect's
// ensureEventSubInitialized() then bails on that guard, and by the time the
// stale attempt times out and clears the guard there's no 'connect' event left
// to retrigger init — EventSub stays dead until a manual restart (seen
// 2026-06-09). This interval reconciles that state unconditionally: link up but
// EventSub down with no init in flight means we wedged, so re-init.
const recentRevocations = new Map<string, number>()
const EVENTSUB_WATCHDOG_MS = 30_000
setInterval(() => {
  expireRevocations(recentRevocations, Date.now())
  if (eventsSocket.connected && !isEventsubConnected() && !eventSubInitInFlight) {
    logger.warn('[TWITCHCHAT] Watchdog: twitch-events link up but EventSub down, re-initializing')
    void ensureEventSubInitialized('watchdog')
  }
}, EVENTSUB_WATCHDOG_MS)

// Function to fetch conduit ID via socket.io
const getConduitId = async function getConduitId(forceRefresh = false): Promise<string> {
  return await new Promise((resolve, reject) => {
    // Remove both listeners on any settle so repeated watchdog-driven retries
    // (while twitch-events is down) don't leak handlers / trip MaxListeners.
    const cleanup = () => {
      clearTimeout(timeout)
      eventsSocket.off('conduitData', onData)
      eventsSocket.off('conduitError', onError)
    }

    const onData = (data: { conduitId?: string }) => {
      cleanup()
      if (data.conduitId !== undefined && data.conduitId.length > 0) {
        logger.info('[TWITCHCHAT] Received conduit ID', {
          conduitId: `${data.conduitId.slice(0, 8)}...`,
        })
        resolve(data.conduitId)
      } else {
        reject(new Error('Invalid conduit data received'))
      }
    }

    const onError = (error: { error?: string }) => {
      cleanup()
      logger.error('[TWITCHCHAT] Error getting conduit ID', { error })
      reject(new Error(error.error ?? 'Unknown error getting conduit ID'))
    }

    const timeout = setTimeout(() => {
      cleanup()
      reject(new Error('Timeout waiting for conduit data'))
    }, 15_000)

    eventsSocket.on('conduitData', onData)
    eventsSocket.on('conduitError', onError)

    // Request the conduit data
    logger.info('[TWITCHCHAT] Requesting conduit data', { forceRefresh })
    eventsSocket.emit('getConduitData', { forceRefresh })
  })
}

const updateConduitShard = async function updateConduitShard(
  session_id: string,
  conduitId: string,
  retryCount = 0
): Promise<void> {
  try {
    const success = await sharedUpdateConduitShard(session_id, conduitId, retryCount)
    if (!success && retryCount < 5) {
      // If shared implementation failed but we still have retries left,
      // try getting a fresh conduit and retrying
      logger.info('[TWITCHCHAT] Shared conduit update failed, fetching fresh conduit')
      const freshConduitId = await getConduitId(true)
      return updateConduitShard(session_id, freshConduitId, retryCount + 1)
    }
  } catch (error) {
    logger.error('[TWITCHCHAT] Error updating conduit shard', { error })

    if (retryCount < 5) {
      const delay = Math.min(1000 * 2 ** retryCount, 30_000)
      logger.info(
        `[TWITCHCHAT] Retrying shard update after error in ${delay}ms, attempt ${retryCount + 1}`
      )

      await new Promise((resolve) => setTimeout(resolve, delay))
      await updateConduitShard(session_id, conduitId, retryCount + 1)
      return
    }
  }
}

const legacyEventHandlerNames: Partial<Record<keyof TwitchEventTypes, string>> = {
  'channel.poll.begin': 'subscribeToChannelPollBeginEvents',
  'channel.poll.end': 'subscribeToChannelPollEndEvents',
  'channel.poll.progress': 'subscribeToChannelPollProgressEvents',
  'channel.prediction.begin': 'subscribeToChannelPredictionBeginEvents',
  'channel.prediction.end': 'subscribeToChannelPredictionEndEvents',
  'channel.prediction.lock': 'subscribeToChannelPredictionLockEvents',
  'channel.prediction.progress': 'subscribeToChannelPredictionProgressEvents',
}

const handleObsEvents = (type: keyof TwitchEventTypes, broadcasterId: string, data: unknown) => {
  if (hasDotabodSocket()) {
    const name = legacyEventHandlerNames[type] ?? type
    emitEvent(name, broadcasterId, data)
  }
}

// Helper function to extract broadcaster ID and transform event data
const createEventHandler =
  <T, R>(type: keyof TwitchEventTypes, transform: (event: T) => R) =>
  ({
    payload: {
      subscription: {
        condition: { broadcaster_user_id },
      },
      event,
    },
  }: {
    payload: {
      subscription: {
        condition: { broadcaster_user_id: string }
      }
      event: T
    }
  }) => {
    const transformed = transform(event)
    handleObsEvents(type, broadcaster_user_id, transformed)
  }

const grantEvent = function grantEvent(data: {
  payload: {
    subscription: {
      id: string
      type: string
      version: string
      status: string
      cost: number
      condition: {
        client_id: string
      }
      transport: {
        method: string
        callback?: string
      }
      created_at: string
    }
    event: {
      client_id: string
      user_id: string
      user_login: string | null
      user_name: string | null
    }
  }
}) {
  const userId = data.payload?.event?.user_id
  if (userId === process.env.TWITCH_BOT_PROVIDERID) {
    logger.info('Bot was granted!')
    botStatus.isBanned = false
  }

  if (userId) {
    logger.info('Authorization granted for user', {
      payload: data.payload,
      twitchId: data.payload?.event?.user_id,
      userId,
      username: data.payload?.event?.user_login,
    })
    twitchEvent.emit('grant', userId)
  }
}

const revokeEvent = function revokeEvent(data: {
  payload: {
    subscription: {
      id: string
      type: string
      version: string
      status: string
      cost: number
      condition: {
        client_id: string
      }
      transport: {
        method: string
        callback?: string
      }
      created_at: string
    }
    event: {
      client_id: string
      user_id: string
      user_login: string | null
      user_name: string | null
    }
  }
}) {
  const userId = data.payload?.event?.user_id
  if (userId) {
    logger.info('Revocation for user.authorization.revoke', { payload: data.payload, userId })
    if (userId === process.env.TWITCH_BOT_PROVIDERID) {
      logger.info('Bot was revoked in user.authorization.revoke!')
      botStatus.isBanned = true
    }
    twitchEvent.emit('revoke', userId)
  }
}

// EventSub payloads aren't modeled centrally (TwitchEventTypes only carries versions),
// so preserve each handler's own payload type while checking the registry keys.
const eventHandlers = {
  'channel.chat.message': handleChatMessage,
  'channel.poll.begin': createEventHandler('channel.poll.begin', transformPollData),
  'channel.poll.end': createEventHandler('channel.poll.end', transformPollData),
  'channel.poll.progress': createEventHandler('channel.poll.progress', transformPollData),
  'channel.prediction.begin': createEventHandler('channel.prediction.begin', transformBetData),
  'channel.prediction.end': createEventHandler('channel.prediction.end', transformBetData),
  'channel.prediction.lock': createEventHandler('channel.prediction.lock', transformBetData),
  'channel.prediction.progress': createEventHandler(
    'channel.prediction.progress',
    transformBetData
  ),
  'stream.offline': offlineEvent,
  'stream.online': onlineEvent,
  'user.authorization.grant': grantEvent,
  'user.authorization.revoke': revokeEvent,
  'user.update': updateUserEvent,
} satisfies Partial<Record<keyof TwitchEventTypes, (...args: never[]) => unknown>>

// Initialize WebSocket and handle events
const initializeSocket = async function initializeSocket() {
  try {
    // Get the conduit ID from the twitch-events service
    const conduitId = await getConduitId()
    logger.info('[TWITCHCHAT] Using conduit ID from twitch-events service', {
      conduitId: `${conduitId.slice(0, 8)}...`,
    })

    // Exactly one live EventsubSocket at a time. Every re-init path (startup,
    // eventsSocket reconnect, watchdog, session_silenced) used to leak the
    // previous socket; thousands accumulated over ~10 days of uptime, each
    // reconnect-looping, and their combined connection rate got the bot 429'd by
    // Twitch (connection storm, 2026-06-19). Disposing the prior socket here —
    // only once we have a fresh conduit and are about to replace it — makes
    // every re-init idempotent. (If getConduitId() throws above we keep the
    // existing socket rather than tearing down a working connection.)
    currentSocket?.dispose()

    const mySocket = new EventsubSocket({
      // Ensure auto reconnect is enabled
      disableAutoReconnect: false,
    })
    currentSocket = mySocket

    mySocket.on('connected', async (session_id: string) => {
      logger.info('[TWITCHCHAT] Socket connected (initial)', {
        conduitId: `${conduitId.slice(0, 8)}...`,
        sessionId: session_id,
      })
      await updateConduitShard(session_id, conduitId)
    })

    mySocket.on('reconnected', async (session_id: string) => {
      logger.info('[TWITCHCHAT] Socket reconnected', {
        conduitId: `${conduitId.slice(0, 8)}...`,
        sessionId: session_id,
      })
      await updateConduitShard(session_id, conduitId)
    })

    mySocket.on('close', (close: { code: number; reason?: string }) => {
      logger.info('[TWITCHCHAT] EventSub close event surfaced', {
        code: close?.code,
        reason: close?.reason,
      })
    })

    // Safety net: when Twitch goes silent the socket disables its own reconnect
    // (so it can't fight its replacement over the single conduit shard) and we
    // do one guarded re-init here. ensureEventSubInitialized's in-flight guard,
    // plus the dispose-on-reinit above, mean repeated silences can't pile up
    // sockets the way the old direct initializeSocket() call did.
    mySocket.on('session_silenced', () => {
      logger.warn('[TWITCHCHAT] session_silenced — re-initializing in 5s')
      setTimeout(() => {
        void ensureEventSubInitialized('session_silenced')
      }, 5000)
    })

    recentRevocations.clear()

    mySocket.on(
      'revocation',
      ({
        payload,
      }: {
        payload: {
          subscription: {
            condition: {
              broadcaster_user_id?: string
              user_id?: string
            }
            cost: number
            created_at: string
            id: string
            status: string
            transport: {
              conduit_id: string
              method: string
            }
            type: string
            version: number
          }
          event?: {
            user_id: string
          }
        }
      }) => {
        // Twitch sent 8k revocations for the bot when the bot got banned
        // The user_id was the bot
        // The broadcaster_user_id was the streamer

        const broadcasterUserId = payload.subscription?.condition?.broadcaster_user_id
        const eventUserId = payload.event?.user_id
        const conditionUserId = payload.subscription?.condition?.user_id
        const userId =
          broadcasterUserId !== undefined && broadcasterUserId.length > 0
            ? broadcasterUserId
            : eventUserId !== undefined && eventUserId.length > 0
              ? eventUserId
              : conditionUserId

        if (userId === undefined || userId.length === 0) {
          logger.info('No user_id or broadcaster_user_id found in revocation event', { payload })
          return
        }

        if (
          payload.subscription.type === 'channel.chat.message' &&
          payload.subscription?.condition?.user_id === process.env.TWITCH_BOT_PROVIDERID &&
          payload.subscription.condition.broadcaster_user_id === process.env.TWITCH_BOT_PROVIDERID
        ) {
          logger.info('Bot was banned by Twitch! Checked the in-memory bot status')
          botStatus.isBanned = true
          twitchEvent.emit('revoke', process.env.TWITCH_BOT_PROVIDERID)
          return
        }

        if (!acceptRevocation(recentRevocations, userId, Date.now())) {
          return
        }

        if (payload.subscription.type === 'channel.chat.message') {
          botStatus.isBanned = true
          logger.info('Bot was banned by Twitch! isOnlyChatMessage')
        } else {
          logger.info('Revocation with multiple types or non-chat type', {
            payload,
            types: [payload.subscription.type],
            userId,
          })
          twitchEvent.emit('revoke', userId)
        }
      }
    )

    Object.entries(eventHandlers).forEach(([event, handler]) => {
      mySocket.on(event, handler)
    })
  } catch (error) {
    logger.error('Exception when initializing socket', { error })
  }
}
