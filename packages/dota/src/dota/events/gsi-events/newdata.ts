import { commandDisable, logger } from '@dotabod/shared-utils'
import { t } from 'i18next'
import { z } from 'zod'

import { redisClient } from '../../../db/redis-instance'
import { DBSettings, ENABLE_SPECTATE_FRIEND_GAME, getValueOrDefault } from '../../../settings'
import MongoDBSingleton from '../../../steam/mongo-db-singleton'
import { requestSteam } from '../../../steam/request.js'
import { steamSocket } from '../../../steam/ws'
// Import commandHandler here
import commandHandler from '../../../twitch/lib/command-handler'
import { findSpectatorIdx } from '../../../twitch/lib/find-gsi-by-account-id'
import { ChatMessageType, validEventTypes } from '../../../types'
import type {
  Abilities,
  Ability,
  DelayedGames,
  Hero,
  Item,
  Items,
  Packet,
  SocketClient,
} from '../../../types'
import CustomError from '../../../utils/custom-error'
import { getRedisNumberValue, is8500Plus } from '../../../utils/index'
import { consumeMultiAccountRecovery, events } from '../../global-event-emitter'
import type { GSIHandlerType } from '../../gsi-handler-types'
import { checkPassiveMidas } from '../../lib/check-midas'
import { checkPassiveTp } from '../../lib/check-passive-tp'
import { calculateManaSaved } from '../../lib/check-tread-toggle'
import { draftStartByMatchId } from '../../lib/consts'
import { DelayedCommands } from '../../lib/delayed-commands'
import { getSpectatorPlayers } from '../../lib/get-spectator-players'
import { isPlayingMatch } from '../../lib/is-playing-match'
import { isSpectator } from '../../lib/is-spectator'
import { MatchDataService } from '../../lib/matchData'
import { say } from '../../say'
import eventHandler from '../event-handler'
// minimap overlay is unused in prod — disabled to skip per-tick parse; revive by uncommenting
// import { minimapParser } from '../minimap/parser'
import { selectNewEvents } from './select-new-events'
import { sendExtensionPubSubBroadcastMessageIfChanged } from './send-extension-pub-sub-broadcast-message-if-changed'
import { shouldLogUnknownGsiEvent } from './unknown-event-diagnostics'

const chatterMatchFound = async function chatterMatchFound(client: SocketClient) {
  if (!client.stream_online) {
    return
  }

  try {
    const commands = DelayedCommands.filter((cmd) =>
      getValueOrDefault(cmd.key, client.settings, client.subscription)
    )

    if (commands.length > 0) {
      say(
        client,
        t('matchFound', {
          commandList: commands.map((c) => c.command).join(' · '),
          lng: client.locale,
        }),
        {
          chattersKey: 'commandsReady',
          delay: false,
        }
      )
    }

    // Send auto commands if enabled
    const autoCommands = getValueOrDefault(
      DBSettings.autoCommandsOnMatchStart,
      client.settings,
      client.subscription
    )

    logger.info('[AUTO_COMMANDS] Processing auto commands', {
      autoCommands,
      hasCommands: autoCommands.length > 0,
      token: client.token,
    })

    if (autoCommands.length > 0) {
      for (const commandKey of autoCommands) {
        // Find the command in DelayedCommands that matches this key
        const commandInfo = DelayedCommands.find((cmd) => cmd.key === commandKey)

        if (commandInfo !== undefined) {
          logger.info('[AUTO_COMMANDS] Executing auto command', {
            command: commandInfo.command,
            commandKey,
            token: client.token,
          })

          // Simulate a command message
          await commandHandler
            .handleMessage({
              channel: {
                client,
                id: client.Account?.providerAccountId ?? '',
                name: client.name.startsWith('#') ? client.name : `#${client.name}`,
                settings: client.settings,
              },
              content: commandInfo.command,
              user: {
                messageId: '',
                name: client.name,
                // Broadcaster permission
                permission: 3,
                userId: client.Account?.providerAccountId ?? '',
              },
            })
            .catch((error: unknown) => {
              logger.error('[AUTO_COMMANDS] Error executing auto command', {
                command: commandInfo.command,
                commandKey,
                error,
              })
            })

          logger.info('[AUTO_COMMANDS] Successfully executed auto command', {
            command: commandInfo.command,
            commandKey,
          })

          // Small delay between commands to prevent rate limiting
          await new Promise((resolve) => setTimeout(resolve, 100))
        } else {
          logger.warn('[AUTO_COMMANDS] Command not found in DelayedCommands', {
            commandKey,
            token: client.token,
          })
        }
      }
    }
  } catch (error) {
    logger.error('[AUTO_COMMANDS] Error sending auto commands', { error })
  }
}

// Use Sets for tracking lookups to avoid duplicates
const steamServerLookupMap = new Set<string>()
const steamDelayDataLookupMap = new Set<string>()

// Debounce map to limit how often we call saveMatchData per client
const saveMatchDataDebounceMap = new Map<string, { lastExecuted: number; inProgress: boolean }>()
// Debounce interval in milliseconds
// 5 seconds
const DEBOUNCE_INTERVAL = 5000

// Cache results in memory for quick lookup
const matchDataCache = new Map<
  string,
  {
    steamServerId: string | null
    lobbyType: string | null
    timestamp: number
  }
>()
const chatMessageTypesSet = new Set<string>(Object.values(ChatMessageType))
// Cache expiration time in milliseconds
// 1 minute
const CACHE_EXPIRATION = 60_000

const hasCachedMatchData = function hasCachedMatchData(cacheKey: string): boolean {
  const cached = matchDataCache.get(cacheKey)
  if (!cached) {
    return false
  }
  if (Date.now() - cached.timestamp >= CACHE_EXPIRATION) {
    matchDataCache.delete(cacheKey)
    return false
  }
  return (
    cached.steamServerId !== null && cached.steamServerId.length > 0 && cached.lobbyType !== null
  )
}

const lookupSteamServer = async function lookupSteamServer(
  client: SocketClient,
  matchId: string,
  cacheKey: string
): Promise<void> {
  steamServerLookupMap.add(matchId)

  try {
    const steamServerId = await requestSteam(
      'getUserSteamServer',
      [client.steam32Id],
      z.string().min(1),
      10_000
    )
    await redisClient.client.set(`${matchId}:${client.token}:steamServerId`, steamServerId)
    matchDataCache.set(cacheKey, { lobbyType: null, steamServerId, timestamp: Date.now() })
  } catch {
    // Spectating is best effort. A later tick may retry.
  } finally {
    // Always remove from the map, even if there was an error
    steamServerLookupMap.delete(matchId)
  }
}

const lookupLobbyType = async function lookupLobbyType(
  client: SocketClient,
  matchId: string,
  cacheKey: string,
  currentSteamServerId: string
): Promise<void> {
  // Fix: Check if we're already looking up this match to prevent race conditions
  if (steamDelayDataLookupMap.has(matchId)) {
    return
  }

  steamDelayDataLookupMap.add(matchId)

  try {
    const getDelayedDataPromise = new Promise<DelayedGames>((resolve, reject) => {
      const timeoutId = setTimeout(() => {
        reject(new CustomError(t('matchData8500', { emote: 'PoroSad', lng: client.locale })))
        // 10 second timeout
      }, 10_000)

      steamSocket.emit(
        'getRealTimeStats',
        {
          match_id: matchId,
          refetchCards: true,
          steam_server_id: currentSteamServerId,
          token: client.token,
        },
        (err: unknown, data: DelayedGames) => {
          clearTimeout(timeoutId)
          if (err !== null && err !== undefined) {
            reject(err)
          } else {
            resolve(data)
          }
        }
      )
    })

    const delayedData = await getDelayedDataPromise

    if (delayedData.match.lobby_type !== undefined) {
      await Promise.all([
        redisClient.client.set(
          `${matchId}:${client.token}:lobbyType`,
          delayedData.match.lobby_type
        ),
        redisClient.client.set(`${matchId}:${client.token}:gameMode`, delayedData.match.game_mode),
      ])

      // Update cache with complete data
      matchDataCache.set(cacheKey, {
        lobbyType: String(delayedData.match.lobby_type),
        steamServerId: currentSteamServerId,
        timestamp: Date.now(),
      })
    }
  } catch (error) {
    if (!(error instanceof CustomError)) {
      logger.error('Error getting delayed match data', { error, matchId })
    }
  } finally {
    // Always remove from the map, even if there was an error
    steamDelayDataLookupMap.delete(matchId)
  }
}

const refreshMatchData = async function refreshMatchData(
  client: SocketClient,
  matchId: string,
  cacheKey: string,
  now: number
): Promise<void> {
  const res = await redisClient.client
    .multi()
    .get(`${matchId}:${client.token}:steamServerId`)
    .get(`${matchId}:${client.token}:lobbyType`)
    .exec()

  const [steamServerId, lobbyType] = res

  const serverId = steamServerId === null || steamServerId === '' ? null : String(steamServerId)
  matchDataCache.set(cacheKey, {
    lobbyType: lobbyType === null || lobbyType === '' ? null : String(lobbyType),
    steamServerId: serverId,
    timestamp: now,
  })
  if (lobbyType !== null) {
    return
  }

  // The gated friend lookup is the only writer of the ordinary-pub steamServerId.
  // With it off, a second GET cannot add anything to the transaction above.
  // SourceTV commands use the server ID from delayedGames independently.
  if (serverId === null) {
    if (!ENABLE_SPECTATE_FRIEND_GAME || steamServerLookupMap.has(matchId) || is8500Plus(client)) {
      return
    }
    await lookupSteamServer(client, matchId, cacheKey)
  }

  const currentServer = serverId ?? matchDataCache.get(cacheKey)?.steamServerId
  if (currentServer !== undefined && currentServer !== null && !is8500Plus(client)) {
    await lookupLobbyType(client, matchId, cacheKey, currentServer)
  }
}

// Runs every gametick
const saveMatchData = async function saveMatchData(
  client: SocketClient,
  matchLookup: Promise<string | null> = redisClient.client.get(`${client.token}:matchId`)
) {
  // The match ID is stored when the hero is selected.
  const matchId = await matchLookup
  if (
    matchId === null ||
    matchId.length === 0 ||
    Number(matchId) === 0 ||
    Number.isNaN(Number(matchId))
  ) {
    return
  }

  if (client.steam32Id === null || client.steam32Id === 0) {
    return
  }

  // Check for account sharing before proceeding with match data processing
  const accountSharingDetected = await checkAccountSharing(client, matchId)
  if (accountSharingDetected) {
    // If account sharing is detected, stop processing for this client
    return
  }

  const cacheKey = `${matchId}:${client.token}`

  if (hasCachedMatchData(cacheKey)) {
    return
  }

  // Implement debounce logic
  const debounceKey = client.token
  const now = Date.now()
  const debounceData = saveMatchDataDebounceMap.get(debounceKey)

  // If this client's function is already in progress or ran recently, skip this execution
  if (debounceData) {
    if (debounceData.inProgress || now - debounceData.lastExecuted < DEBOUNCE_INTERVAL) {
      return
    }
  }

  // Mark this execution as in progress
  saveMatchDataDebounceMap.set(debounceKey, { inProgress: true, lastExecuted: now })

  try {
    await refreshMatchData(client, matchId, cacheKey, now)
  } finally {
    // Update the debounce map to mark execution as complete
    const currentDebounce = saveMatchDataDebounceMap.get(debounceKey)
    if (currentDebounce) {
      currentDebounce.inProgress = false
    }
  }
}

// Implement a cleanup function to periodically clear expired cache entries
const cleanupMatchDataCache = function cleanupMatchDataCache() {
  const now = Date.now()
  for (const [key, value] of matchDataCache.entries()) {
    if (now - value.timestamp > CACHE_EXPIRATION) {
      matchDataCache.delete(key)
    }
  }
  // Reuse this sweep instead of retaining a five-minute timer for each lookup.
  for (const [token, entry] of saveMatchDataDebounceMap) {
    if (!entry.inProgress && now - entry.lastExecuted >= DEBOUNCE_INTERVAL) {
      saveMatchDataDebounceMap.delete(token)
    }
  }
  // Run cleanup every minute
  setTimeout(cleanupMatchDataCache, 60_000)
}

// Start the cleanup process
cleanupMatchDataCache()

// Cache to prevent excessive account sharing logging
const accountSharingLogCache = new Map<string, number>()
// 5 minutes
const ACCOUNT_SHARING_LOG_INTERVAL = 300_000

export const __resetAccountSharingLogCacheForTests =
  function __resetAccountSharingLogCacheForTests(): void {
    accountSharingLogCache.clear()
  }

// Cleanup function for account sharing log cache
const cleanupAccountSharingLogCache = function cleanupAccountSharingLogCache() {
  const now = Date.now()
  for (const [key, timestamp] of accountSharingLogCache.entries()) {
    if (now - timestamp > ACCOUNT_SHARING_LOG_INTERVAL * 2) {
      accountSharingLogCache.delete(key)
    }
  }
  // Run cleanup every 10 minutes
  setTimeout(cleanupAccountSharingLogCache, 600_000)
}

// Start the account sharing log cache cleanup process
cleanupAccountSharingLogCache()

// Account sharing detection - blocks processing for multiple Steam accounts per token
export const checkAccountSharing = async function checkAccountSharing(
  client: SocketClient,
  matchId: string
): Promise<boolean> {
  if (client.steam32Id === null || client.steam32Id === 0 || matchId.length === 0) {
    return false
  }

  const { steam32Id } = client
  const currentToken = client.token
  const currentTime = Date.now()

  // Redis key to track active Steam accounts for this token
  const redisKey = `token:${currentToken}:activeSteam32Ids`

  try {
    // Get existing active Steam accounts for this token
    const existingSteamIds = await redisClient.client.get(redisKey)
    let activeSteamIds: string[] = []

    if (existingSteamIds !== null && existingSteamIds.length > 0) {
      activeSteamIds = JSON.parse(existingSteamIds)
    }

    // Add current Steam ID if not already present
    if (!activeSteamIds.includes(steam32Id.toString())) {
      activeSteamIds.push(steam32Id.toString())

      // Update Redis with new list
      await redisClient.client.setEx(
        redisKey,
        // Expire after 1 minute of inactivity
        60,
        JSON.stringify(activeSteamIds)
      )
    }

    // Check if multiple Steam accounts are active for this token
    if (activeSteamIds.length > 1) {
      const isFirstAccount = activeSteamIds[0] === steam32Id.toString()

      if (isFirstAccount) {
        // This is the first/primary Steam account - allow processing
        return false
      }

      // Switching between the streamer's own linked accounts is not sharing
      const ownSteamIds = new Set(client.SteamAccount.map((act) => act.steam32Id.toString()))
      if (activeSteamIds.every((id) => ownSteamIds.has(id))) {
        return false
      }

      const playerName = client.gsi?.player?.name
      const accountName =
        playerName === undefined || playerName.length === 0 ? 'Unknown' : playerName
      // This is an additional Steam account - block processing
      logger.warn(
        '[ACCOUNT_SHARING] Multiple Steam accounts detected for token - blocking additional account',
        {
          accountName,
          allActiveSteamIds: activeSteamIds,
          blockedSteam32Id: steam32Id,
          primarySteam32Id: activeSteamIds[0],
          token: currentToken,
        }
      )

      // Rate limit the database log and chat warning to prevent spam
      const logCacheKey = `${currentToken}:${steam32Id}`
      const lastLogged = accountSharingLogCache.get(logCacheKey)

      if (
        lastLogged === undefined ||
        lastLogged === 0 ||
        currentTime - lastLogged > ACCOUNT_SHARING_LOG_INTERVAL
      ) {
        accountSharingLogCache.set(logCacheKey, currentTime)

        await commandDisable.recordNotification(currentToken, 'ACCOUNT_SHARING', {
          account_name: accountName,
          all_active_steam_ids: activeSteamIds,
          block_reason: 'Multiple Steam accounts sending GSI data to same token',
          blocked_steam32_id: steam32Id.toString(),
          conflict_detected_at: new Date(currentTime).toISOString(),
          current_match_id: matchId,
          primary_steam32_id: activeSteamIds[0],
        })

        // Send warning message to blocked account
        say(
          client,
          t('accountSharing.blocked', {
            accountName,
            lng: client.locale,
          })
        )
      }

      // Block processing for this Steam account
      return true
    }

    // No blocking needed
    return false
  } catch (error) {
    logger.error('[ACCOUNT_SHARING] Error checking account sharing', {
      error: error instanceof Error ? error.message : String(error),
      matchId,
      steam32Id,
      token: currentToken,
    })
    // Allow processing on error
    return false
  }
}

// Track the last time we saved data for each match
const lastSaveTimeByMatch = new Map<string, number>()
// 1 minute in milliseconds
const SAVE_INTERVAL = 60_000

// In-memory cache for playingHeroSlot to reduce Redis calls
// Key: token, Value: hero slot number (or null if not set)
const playingHeroSlotCache = new Map<string, number | null>()

export const clearPlayingHeroSlotCache = function clearPlayingHeroSlotCache(token: string): void {
  playingHeroSlotCache.delete(token)
}

const _saveMatchDataDump = async (dotaClient: GSIHandlerType) => {
  if (!isPlayingMatch(dotaClient.client.gsi)) {
    return
  }

  const matchId = dotaClient.client.gsi?.map?.matchid
  if (matchId === undefined || matchId.length === 0) {
    return
  }

  const now = Date.now()
  const lastSaveTime = lastSaveTimeByMatch.get(matchId) ?? 0
  const winTeam = dotaClient.client.gsi?.map?.win_team

  // Only save if it's been at least 1 minute since the last save for this match
  // OR if the win_team is not "none" (meaning the game has ended)
  if (now - lastSaveTime < SAVE_INTERVAL && winTeam === 'none') {
    return
  }

  // Preserves the legacy snake_case shape because the `dump` collection may be read by
  // external analytics tooling outside this repo. Inline-mapped at this single boundary
  // point; convert to RosterPlayer shape once external consumers are confirmed migrated.
  const roster = await new MatchDataService(dotaClient.client).resolveRoster()
  const matchPlayers = roster.players.map((p) => ({
    accountid: p.accountId ?? 0,
    heroid: p.heroId ?? undefined,
    playerid: p.slot,
    ...(p.rank === null ? {} : { rank: p.rank }),
    ...(p.playerName === null ? {} : { player_name: p.playerName }),
  }))

  const keysToSave = [
    'map',
    'player',
    'minimap',
    'hero',
    'abilities',
    'items',
    'buildings',
    'draft',
    'events',
  ] as const
  const dumpData: Record<string, unknown> = {}
  for (const key of keysToSave) {
    const packetValue = dotaClient.client.gsi?.[key]
    if (packetValue !== undefined) {
      dumpData[key] = packetValue
    }
  }

  const mongo = MongoDBSingleton
  const db = await mongo.connect()
  try {
    // save to new mongodb collection, database: match, collection: dump
    await db.collection('dump').insertOne({
      data: dumpData,
      matchId,
      matchPlayers,
      status: winTeam,
      timestamp: now,
    })

    // Update the last save time for this match
    lastSaveTimeByMatch.set(matchId, now)
  } finally {
    await mongo.close()
  }
}

const _maybeSendTooltipData = async (dotaClient: GSIHandlerType) => {
  if (!dotaClient.client.beta_tester || !dotaClient.client.stream_online) {
    return
  }

  let hero: Hero | undefined
  let items: Items | undefined
  let abilities: Abilities | undefined

  if (isSpectator(dotaClient.client.gsi)) {
    const spectatorPlayers = getSpectatorPlayers(dotaClient.client.gsi)
    const selectedPlayer = spectatorPlayers.find((a) => 'selected' in a && a.selected === true)

    const { playerN, teamN } =
      findSpectatorIdx(dotaClient.client.gsi, selectedPlayer?.accountid) ?? {}

    // @ts-expect-error we can iterate by team2 and team3
    items = dotaClient.client.gsi?.items?.[teamN]?.[playerN]
    // @ts-expect-error we can iterate by team2 and team3
    hero = dotaClient.client.gsi?.hero?.[teamN]?.[playerN]
  } else {
    hero = dotaClient.client.gsi?.hero
    items = dotaClient.client.gsi?.items
    abilities = dotaClient.client.gsi?.abilities
  }

  if (hero === undefined || items === undefined || abilities === undefined) {
    return
  }

  const inv = Object.values(items ?? {})
  const backpackItems: Item[] = inv.slice(0, 9)
  const roster = await new MatchDataService(dotaClient.client).resolveRoster()

  const messageToSend = {
    abilities: Object.values(abilities).map((ability: Ability) => ability.name),
    hero: hero.id,
    heroes: roster.players.map((p) => p.heroId),
    items: backpackItems.map((item) => item.name),
    neutral: items?.neutral0?.name,
  }
  await sendExtensionPubSubBroadcastMessageIfChanged(dotaClient, messageToSend)
}

const recordPlayingHeroSlot = async function recordPlayingHeroSlot(
  client: SocketClient,
  purchaser: number
): Promise<void> {
  // Save the slot before chatting. Until that works every packet comes back
  // here, and would announce the match again.
  await redisClient.client.set(`${client.token}:playingHeroSlot`, purchaser)
  if (playingHeroSlotCache.get(client.token) !== null) {
    return
  }
  playingHeroSlotCache.set(client.token, purchaser)

  await Promise.all([
    saveMatchData(client),
    // The first inventory is a per-match signal, independent of MMR or spectating.
    client.steam32Id !== null && client.steam32Id !== 0
      ? chatterMatchFound(client)
      : Promise.resolve(),
  ])
}

const recoverDraftStart = function recoverDraftStart(client: SocketClient, data: Packet): void {
  // Workaround: Add draft start map check, since its not handled in previously/added
  // Its the first time gsi sends map data for a match, so we need to handle it here in newdata
  const currentMatchId = client.gsi?.map?.matchid ?? ''
  if (
    isPlayingMatch(client.gsi, false) &&
    data.map?.game_state === 'DOTA_GAMERULES_STATE_PLAYER_DRAFT' &&
    currentMatchId.length > 0 &&
    !draftStartByMatchId.has(currentMatchId)
  ) {
    draftStartByMatchId.add(currentMatchId)
    events.emit('map:game_state', 'DOTA_GAMERULES_STATE_PLAYER_DRAFT', client.token)
  }
}

const handleNewEvents = function handleNewEvents(data: Packet, dotaClient: GSIHandlerType) {
  // Deduped against already-seen events, oldest first.
  const newEvents = selectNewEvents(dotaClient.seenEventKeys, data.events)

  if (newEvents.length > 0) {
    // Emit events and log if necessary
    newEvents.forEach((event) => {
      const rawData = event.data
      let dataType: string | undefined
      let dataWasJsonParsed = false

      if (typeof rawData === 'string') {
        try {
          const parsedData = JSON.parse(rawData) as { type?: unknown }
          if (typeof parsedData?.type === 'string') {
            dataType = parsedData.type
          }
          dataWasJsonParsed = true
        } catch {
          // Ignore malformed data payloads
        }
      }

      const shouldLogUnknownEventType = !validEventTypes.has(event.event_type)
      const shouldLogUnknownChatMessageType =
        typeof dataType === 'string' && !chatMessageTypesSet.has(dataType)
      const unknownDiagnosticKeys = [
        shouldLogUnknownEventType ? `event:${event.event_type}` : null,
        shouldLogUnknownChatMessageType ? `message:${dataType}` : null,
      ].filter((key): key is string => key !== null)
      const shouldLogDiagnostic = unknownDiagnosticKeys
        .map((key) => shouldLogUnknownGsiEvent(key))
        .some(Boolean)

      events.emit(`event:${event.event_type}`, event, dotaClient.client.token)
      if (shouldLogDiagnostic) {
        logger.info('[NEWEVENT]', {
          dataWasJsonParsed,
          event,
          unknownDiagnosticKeys,
        })
      }
    })
  }
}

const hasWinner = function hasWinner(packet: Packet | undefined): boolean {
  const team = packet?.map?.win_team
  return team !== undefined && team.length > 0 && team !== 'none'
}

// Catch all
eventHandler.registerEvent('newdata', {
  allowMultiAccount: true,
  handler: async (dotaClient, data: Packet) => {
    const recoveryAttemptedBeforeDispatch = consumeMultiAccountRecovery(data)
    const wasMultiAccountBlocked =
      dotaClient.client.multiAccount !== undefined && dotaClient.client.multiAccount !== 0
    if (wasMultiAccountBlocked && !recoveryAttemptedBeforeDispatch) {
      await dotaClient.updateSteam32Id()
    }
    if (dotaClient.client.multiAccount !== undefined && dotaClient.client.multiAccount !== 0) {
      return
    }

    // New users who don't have a steam account saved yet
    // This needs to run first so we have client.steamid on multiple acts
    const updateSteam32IdPromise =
      wasMultiAccountBlocked || recoveryAttemptedBeforeDispatch
        ? Promise.resolve()
        : dotaClient.updateSteam32Id()

    // In case they connect to a game in progress and we missed the start event
    const setupOBSBlockersPromise = dotaClient.setupOBSBlockers(data.map?.game_state ?? '')

    recoverDraftStart(dotaClient.client, data)

    if (!isPlayingMatch(dotaClient.client.gsi)) {
      await Promise.all([updateSteam32IdPromise, setupOBSBlockersPromise])
      return
    }

    // Everything below here requires an ongoing match, not a finished match
    if (hasWinner(dotaClient.client.gsi)) {
      return
    }

    // minimap overlay is unused in prod — disabled to skip per-tick parse; revive by uncommenting
    // only if they're in a match ^ and they're a beta tester
    // if (dotaClient.client.beta_tester && dotaClient.client.stream_online) {
    //   const enabled = getValueOrDefault(
    //     DBSettings['minimap-blocker'],
    //     dotaClient.client.settings,
    //     dotaClient.client.subscription,
    //   )
    //   if (enabled) minimapParser.init(data, dotaClient.mapBlocker)
    // }
    // Can't just !dotaClient.heroSlot because it can be 0
    const purchaser = dotaClient.client.gsi?.items?.teleport0?.purchaser

    // Use in-memory cache first to avoid Redis call on every tick
    let playingHeroSlot = playingHeroSlotCache.get(dotaClient.client.token)
    if (playingHeroSlot === undefined) {
      // Not in cache, check Redis
      playingHeroSlot = await getRedisNumberValue(`${dotaClient.client.token}:playingHeroSlot`)
      // Cache the result (including null)
      playingHeroSlotCache.set(dotaClient.client.token, playingHeroSlot)
    }

    if (playingHeroSlot === null && typeof purchaser === 'number') {
      await recordPlayingHeroSlot(dotaClient.client, purchaser)
      return
    }

    const calculateManaSavedPromise = calculateManaSaved(dotaClient, redisClient)

    // Both consumers need the same Redis snapshot. Never reuse it across ticks:
    // a bet can open or be reset between any two packets.
    const matchLookup = redisClient.client.get(`${dotaClient.client.token}:matchId`)
    const saveMatchDataPromise = saveMatchData(dotaClient.client, matchLookup)
    handleNewEvents(data, dotaClient)
    const openBetsPromise = dotaClient.openBets(dotaClient.client, matchLookup)
    const checkPassiveMidasPromise = checkPassiveMidas(dotaClient.client)
    const checkPassiveTpPromise = checkPassiveTp(dotaClient.client, redisClient, say)
    const checkNeutralItemsPromise = dotaClient.neutralItemTimer.checkNeutralItems()

    // Isolate failures without allocating a second filtered array on every tick.
    await Promise.allSettled([
      updateSteam32IdPromise,
      setupOBSBlockersPromise,
      saveMatchDataPromise,
      openBetsPromise,
      calculateManaSavedPromise,
      checkPassiveMidasPromise,
      checkPassiveTpPromise,
      checkNeutralItemsPromise,
    ])
  },
})
