import { logger, supabase } from '@dotabod/shared-utils'
import { t } from 'i18next'
import { Long } from 'mongodb'

import { getWL, LOBBY_TYPE_RANKED, MULTIPLIER_PARTY, MULTIPLIER_SOLO } from '../db/get-wl'
import { redisClient } from '../db/redis-instance'
import { DBSettings, getValueOrDefault } from '../settings'
import { notablePlayers } from '../steam/notableplayers'
import { steamSocket } from '../steam/ws'
import { closeTwitchBet } from '../twitch/lib/close-twitch-bet'
import { isPredictionAlreadyActiveError, openTwitchBet } from '../twitch/lib/open-twitch-bet'
import { refundTwitchBet } from '../twitch/lib/refund-twitch-bets'
import { DotaGcTeam, EMatchOutcome } from '../types'
import type {
  BlockType,
  MatchClosingDetailsResponse,
  MatchMinimalDetailsResponse,
  SocketClient,
} from '../types'
import { getRedisNumberValue, is8500Plus, steamID64toSteamID32 } from '../utils/index'
import { maybeSendRoshAegisEvent } from './events/gsi-events/maybe-send-rosh-aegis-event'
import { clearPlayingHeroSlotCache } from './events/gsi-events/newdata'
import { sendExtensionPubSubBroadcastMessageIfChanged } from './events/gsi-events/send-extension-pub-sub-broadcast-message-if-changed'
import { DataBroadcaster, sendInitialData } from './events/minimap/data-broadcaster'
import type { DataBroadcasterInterface } from './events/minimap/data-broadcaster-types'
import { minimapParser } from './events/minimap/parser'
import { getStreamDelay } from './get-stream-delay'
import { setGSIHandlerConstructor } from './gsi-handler-factory'
import type { GSIHandlerType } from './gsi-handler-types'
import {
  buildClosingScores,
  buildUnresolvedSnapshot,
  mergeInGameSnapshotTick,
} from './lib/build-unresolved-snapshot'
import type { InGameSnapshot } from './lib/build-unresolved-snapshot'
import { blockTypes, pickSates } from './lib/consts'
import { delayedQueue } from './lib/delayed-queue'
import getHero, { isKnownHero } from './lib/get-hero'
import { getHeroById } from './lib/heroes'
import { isArcade } from './lib/is-arcade'
import { isSpectator } from './lib/is-spectator'
import { getStreamersInMatch, MatchDataService } from './lib/matchData'
import { getRankDetail } from './lib/ranks'
import {
  formatUnresolvedMatch,
  REMINDER_FLAG_TTL_S,
  reminderSentFlagKey,
} from './lib/unresolved-matches'
import { updateMmr } from './lib/update-mmr'
import { NeutralItemTimer } from './neutral-item-timer'
import { say } from './say'
import { server } from './server'
import { getWinLossRoom } from './win-loss-socket'

// Delay before the "other streamers in match" announce, giving co-players' openBets time to insert
// their own `matches` rows (players load into a game at slightly different times).
const STREAMERS_ANNOUNCE_DELAY_MS = 90_000
const MULTI_ACCOUNT_REVALIDATION_COOLDOWN_MS = 30_000
const BADGE_REFRESH_MS = 60_000
const BADGE_RETRY_MS = 10_000

interface BadgeRequest {
  steam32Id: number | null
  mmr: number
  refreshAt: number
}

type Team = 'radiant' | 'dire'

function parseTeam(team: string | null): Team | null {
  return team === 'radiant' || team === 'dire' ? team : null
}

// Finally, we have a user and a GSI client
interface MMR {
  scores: {
    radiant_score: number | null
    dire_score: number | null
    kda: {
      kills: number | null
      deaths: number | null
      assists: number | null
    }
  }
  gameMode: number
  increase: boolean
  lobbyType: number
  matchId: string | number
  isParty?: boolean
  heroSlot?: number | null
  heroName?: string | null
  myTeam?: Team | null
}

export const emitMinimapBlockerStatus = function emitMinimapBlockerStatus(client: SocketClient) {
  if (!client.stream_online || !client.beta_tester || !client.gsi) {
    return
  }

  const enabled = getValueOrDefault(
    DBSettings['minimap-blocker'],
    client.settings,
    client.subscription
  )
  if (!enabled) {
    return
  }

  const parsedData = minimapParser.parse(client.gsi)
  sendInitialData(client.token)
  server.io.to(client.token).emit('STATUS', parsedData.status)
}

/** Returns false when the keys may still be in Redis. */
export const deleteRedisData = async function deleteRedisData(
  client: SocketClient
): Promise<boolean> {
  const { steam32Id, token } = client

  try {
    const matchId = (await redisClient.client.get(`${token}:matchId`)) ?? client.gsi?.map?.matchid

    // Clear in-memory cache for playingHeroSlot
    clearPlayingHeroSlotCache(token)

    await redisClient.client
      .multi()
      .del(`${matchId}:${token}:lobbyType`)
      .del(`${matchId}:${token}:gameMode`)
      .del(`${matchId}:${token}:steamServerId`)
      .del(`${steam32Id}:medal`)
      .del(`${token}:aegis`)
      .del(`${token}:matchId`)
      .del(`${token}:heroRecords`)
      .del(`${token}:passiveMidas`)
      .del(`${token}:passiveTp`)
      .del(`${token}:playingHero`)
      .del(`${token}:playingHeroSlot`)
      .del(`${token}:playingTeam`)
      .del(`${token}:roshan`)
      .del(`${token}:treadtoggle`)
      .del(`${token}:pendingManualResolution`)
      .exec()
    return true
  } catch (error) {
    logger.error('err deleteRedisData', { error })
    return false
  }
}

// That means the user opened OBS and connected to Dota 2 GSI
class GSIHandler implements GSIHandlerType {
  client: SocketClient

  // Server could reboot and lose these in memory
  // But that's okay they will get reset based on current match state

  blockCache: BlockType | undefined
  readonly seenEventKeys = new Set<string>()
  bountyHeroNames: string[] = []
  noTpChatter: {
    taskId?: string
    lastRemindedDate?: Date
  } = {}
  bountyTaskId?: string
  killstreakTaskId?: string
  openTheBetTaskId?: string

  endingBets = false
  openingBets = false
  creatingSteamAccount = false
  checkingEarlyDCWinner = false
  multiAccountRevalidatedAt?: number
  treadsData = { manaAtLastToggle: 0, manaSaved: 0, treadToggles: 0 }
  disabled = false

  // Last fresh in-game stats, kept up to date on every GSI tick while the
  // streamer is actively playing. By the time an early DC fires, the live GSI
  // packet has usually shed these values (hero/player blocks empty, scores
  // back to 0), so we fall back to this cache for the unresolved-match
  // snapshot. Keyed by matchId so a new game can't reuse stale numbers.
  private lastInGameSnapshot: InGameSnapshot | null = null

  // Redis tracks a closed match until its delayed cleanup. If an outage makes that
  // fail, a later packet must not close the match and change MMR again.
  private closedMatchId: string | null = null

  private badgeRequest: BadgeRequest | null = null

  // Offline accounts need a handler for recovery, but no per-match helpers.
  private broadcaster?: DataBroadcasterInterface
  private itemTimer?: NeutralItemTimer

  get mapBlocker(): DataBroadcasterInterface {
    this.broadcaster ??= new DataBroadcaster(this.client.token)
    return this.broadcaster
  }

  get neutralItemTimer(): NeutralItemTimer {
    this.itemTimer ??= new NeutralItemTimer(this)
    return this.itemTimer
  }

  constructor(dotaClient: SocketClient) {
    this.client = dotaClient

    const isBotDisabled = getValueOrDefault(
      DBSettings.commandDisable,
      this.client.settings,
      this.client.subscription
    )
    if (isBotDisabled) {
      this.disable()
      return
    }

    if (!this.client.stream_online && !this.disabled) {
      this.disable()
      return
    }

    if (this.client.stream_online && this.disabled) {
      this.enable()
    }

    this.emitBadgeUpdate()
    this.emitWLUpdate()
  }

  public enable() {
    this.disabled = false
  }

  public disable() {
    this.disabled = true
  }

  public getMmr() {
    return this.client.mmr
  }

  public getToken() {
    return this.client.token
  }

  public getSteam32() {
    return this.client.steam32Id
  }

  public getChannelId(): string {
    return this.client.Account?.providerAccountId ?? ''
  }

  public addSecondsToNow(seconds: number) {
    return new Date(Date.now() + seconds * 1000)
  }

  private resetPlayerData() {
    this.seenEventKeys.clear()
    this.treadsData = { manaAtLastToggle: 0, manaSaved: 0, treadToggles: 0 }
    this.creatingSteamAccount = false
    this.checkingEarlyDCWinner = false
    this.lastInGameSnapshot = null
  }

  private async suppressUnresolvedReminder(matchId: string | number) {
    if (!this.client.token) {
      return
    }
    try {
      await redisClient.client.setEx(
        reminderSentFlagKey(this.client.token, matchId.toString()),
        REMINDER_FLAG_TTL_S,
        '1'
      )
    } catch (error) {
      logger.error('[BETS] Error suppressing unresolved reminder', { error, matchId })
    }
  }

  private captureInGameSnapshot() {
    const matchId = this.client.gsi?.map?.matchid
    if (matchId === null || matchId === undefined || matchId.length === 0 || matchId === '0') {
      return
    }

    this.lastInGameSnapshot = mergeInGameSnapshotTick({
      gsi: this.client.gsi,
      matchId,
      prev: this.lastInGameSnapshot,
    })
  }

  private resetBetData() {
    // Bet stuff should be closed by endBets()
    // This should mean an entire match is over
    this.endingBets = false
    this.openingBets = false
  }

  private emitClientResetEvents() {
    server.io.to(this.client.token).emit('aegis-picked-up', {})
    server.io.to(this.client.token).emit('roshan-killed', {})
  }

  private clearAllTimeouts() {
    if (this.bountyTaskId !== undefined && this.bountyTaskId.length > 0) {
      delayedQueue.removeTask(this.bountyTaskId)
      this.bountyTaskId = undefined
    }

    if (this.killstreakTaskId !== undefined && this.killstreakTaskId.length > 0) {
      delayedQueue.removeTask(this.killstreakTaskId)
      this.killstreakTaskId = undefined
    }

    if (this.noTpChatter.taskId !== undefined && this.noTpChatter.taskId.length > 0) {
      delayedQueue.removeTask(this.noTpChatter.taskId)
      this.noTpChatter.taskId = undefined
    }

    // Cancel any pending openTheBet stream-delay task so a reset on the
    // current match doesn't fire openTwitchBet against stale captured args
    // (would open an orphan prediction the next match then can't supersede —
    // Twitch only allows one active prediction per channel).
    if (this.openTheBetTaskId !== undefined && this.openTheBetTaskId.length > 0) {
      delayedQueue.removeTask(this.openTheBetTaskId)
      this.openTheBetTaskId = undefined
    }
  }

  public async resetClientState() {
    // Forgetting the match while Redis still tracks it would let it be closed
    // twice. openBets resets again when the next match starts.
    if (!(await deleteRedisData(this.client))) {
      return
    }
    this.blockCache = undefined
    this.mapBlocker.resetData()
    this.resetPlayerData()
    this.resetBetData()
    this.emitClientResetEvents()
    this.neutralItemTimer.reset()
    this.clearAllTimeouts()

    // Reset multiAccount property to ensure it's cleared when state is reset
    this.client.multiAccount = undefined
    this.multiAccountRevalidatedAt = undefined
  }

  emitWLUpdate(allowOffline = false) {
    if (!allowOffline && !this.client.stream_online) {
      return
    }

    const mmrEnabled = getValueOrDefault(
      DBSettings['mmr-tracker'],
      this.client.settings,
      this.client.subscription
    )
    getWL({
      channelId: this.getChannelId(),
      lng: this.client.locale,
      mmrEnabled,
      settings: this.client.settings,
      streamStartDate: this.client.stream_start_date,
      subscription: this.client.subscription,
      userId: this.client.token,
    })
      .then(({ record, statsDays, statsDaysTotal }) => {
        if (this.client.stream_online) {
          server.io.to(this.client.token).emit('update-wl', record, statsDays, statsDaysTotal)
        }
        const twitchId = this.getChannelId()
        if (twitchId) {
          server.io
            .to(getWinLossRoom(twitchId))
            .emit('update-wl', record, statsDays, statsDaysTotal)
        }
      })
      .catch(() => {
        // Stream not live
        // console.error('[MMR] emitWLUpdate Error getting WL', {e: e?.message || e})
      })
  }
  async emitNotablePlayers() {
    if (!this.client.stream_online) {
      return
    }

    const roster = await new MatchDataService(this.client).resolveRoster()

    const enableCountries = getValueOrDefault(
      DBSettings.notablePlayersOverlayFlagsCmd,
      this.client.settings,
      this.client.subscription
    )
    const notablePlayersEnabled = getValueOrDefault(
      DBSettings.notablePlayersOverlay,
      this.client.settings,
      this.client.subscription
    )
    if (!notablePlayersEnabled) {
      return
    }

    notablePlayers({
      currentMatchId: this.client.gsi?.map?.matchid,
      enableFlags: enableCountries,
      locale: this.client.locale,
      players: roster.players,
      rosterSource: roster.source,
      steam32Id: this.getSteam32(),
      twitchChannelId: this.getChannelId(),
    })
      .then((response) => {
        if (response.playerList.length) {
          server.io.to(this.client.token).emit('notable-players', response.playerList)

          delayedQueue.addTask(60 * 2000, () => {
            server.io.to(this.client.token).emit('notable-players', null)
          })
        }
      })
      .catch(() => {
        // stream not live
      })
  }

  async emitStreamersInMatch(matchId = this.client.gsi?.map?.matchid) {
    if (!this.client.stream_online) {
      return
    }
    if (matchId === null || matchId === undefined || matchId.length === 0 || matchId === '0') {
      return
    }

    const announceEnabled = getValueOrDefault(
      DBSettings.streamersAnnounce,
      this.client.settings,
      this.client.subscription
    )
    if (!announceEnabled) {
      return
    }

    // Announce at most once per match (guards rejoins and any duplicate scheduling).
    const announcedKey = `${this.client.token}:streamersAnnounced`
    if ((await redisClient.client.get(announcedKey)) === matchId) {
      return
    }

    const count = await getStreamersInMatch({
      client: this.client,
      excludeUserId: this.client.token,
      matchId,
    })
    if (count <= 0) {
      return
    }

    await redisClient.client.set(announcedKey, matchId)
    say(this.client, t('streamersInMatchAnnounce', { count, lng: this.client.locale }), {
      key: DBSettings.streamersAnnounce,
    })
  }

  private async storeLeaderboardStanding() {
    const response = await getRankDetail(this.getMmr(), this.getSteam32(), { skipCache: true })
    const { steam32Id } = this.client
    if (steam32Id === null || steam32Id === 0 || response === null) {
      return
    }
    // A failed lookup keeps the stored standing instead of wiping it
    if (!('standing' in response) || response.lookupFailed === true) {
      return
    }
    await supabase
      .from('steam_accounts')
      .update({ leaderboard_rank: response.standing, updated_at: new Date().toISOString() })
      .eq('steam32Id', steam32Id)
  }

  // Explicit refreshes (including a new overlay connection) always send a medal.
  emitBadgeUpdate() {
    const request = {
      mmr: this.getMmr(),
      refreshAt: Date.now() + BADGE_REFRESH_MS,
      steam32Id: this.getSteam32(),
    }
    this.badgeRequest = request
    void this.sendBadgeUpdate(request)
  }

  private async sendBadgeUpdate(request: BadgeRequest): Promise<void> {
    // During startup no overlay can be connected yet. Each one asks for its medal on connecting.
    if (!server.isReady) {
      return
    }
    try {
      const detail = await getRankDetail(request.mmr, request.steam32Id)
      if (this.badgeRequest !== request) {
        return
      }
      if (detail !== null && 'lookupFailed' in detail && detail.lookupFailed === true) {
        request.refreshAt = Date.now() + BADGE_RETRY_MS
      }
      server.io.to(this.client.token).emit('update-medal', detail)
    } catch (error) {
      request.refreshAt = Date.now() + BADGE_RETRY_MS
      if (redisClient.isDown) {
        return
      }
      logger.error('[MMR] emitBadgeUpdate Error getting rank detail', {
        e: error instanceof Error ? error.message : error,
      })
    }
  }

  private useLinkedAccount({ steam32Id, mmr }: SocketClient['SteamAccount'][number]): void {
    const previous = this.badgeRequest
    const recovering = this.client.multiAccount !== undefined
    this.client.steam32Id = steam32Id
    this.client.mmr = mmr
    if (recovering) {
      delete this.client.multiAccount
      delete this.multiAccountRevalidatedAt
    }

    // newdata runs on every tick. Only identical packet-driven requests can wait.
    if (
      recovering ||
      previous?.steam32Id !== steam32Id ||
      previous.mmr !== mmr ||
      Date.now() >= previous.refreshAt
    ) {
      this.emitBadgeUpdate()
    }
  }

  // Make sure user has a steam32Id saved in the database
  // This runs on every newdata event
  // the user may have a steam account saved, but not this one for this match
  // so add to their list of steam accounts
  async updateSteam32Id() {
    const steamId = this.client.gsi?.player?.steamid
    if (
      this.creatingSteamAccount ||
      steamId === null ||
      steamId === undefined ||
      steamId.length === 0
    ) {
      return
    }

    // Set a flag to prevent concurrent calls
    this.creatingSteamAccount = true
    let steam32Id: number | null | undefined

    try {
      steam32Id = steamID64toSteamID32(steamId)
      if (steam32Id === null || steam32Id === undefined || steam32Id === 0) {
        this.creatingSteamAccount = false
        return
      }

      // User already has a steam32Id and its saved to the `steam_accounts` table
      const foundAct = this.client.SteamAccount.find((act) => act.steam32Id === steam32Id)
      if (foundAct) {
        this.useLinkedAccount(foundAct)
        return
      }

      const isMultiAccount = this.client.multiAccount === steam32Id
      if (
        isMultiAccount &&
        this.multiAccountRevalidatedAt !== undefined &&
        Date.now() - this.multiAccountRevalidatedAt < MULTI_ACCOUNT_REVALIDATION_COOLDOWN_MS
      ) {
        return
      }

      // Continue to create this act in db
      // Default to the mmr from `users` table for this brand new steam account
      // this.getMmr() should return mmr from `user` table on new accounts without steam acts
      const mmr = this.client.SteamAccount.length ? 0 : this.getMmr()

      this.creatingSteamAccount = true
      const { data: res, error } = await supabase
        .from('steam_accounts')
        .select('id, userId, mmr, connectedUserIds')
        .eq('steam32Id', steam32Id)
        .maybeSingle()

      if (error) {
        if (isMultiAccount) {
          this.multiAccountRevalidatedAt = Date.now()
        }
        logger.error('Error in updateSteam32Id', { error, name: this.client.name })
        return
      }

      if (res?.id !== null && res?.id !== undefined && res.id.length > 0) {
        await this.handleExistingAccount(res, steam32Id)
      } else {
        const created = await this.createNewSteamAccount(mmr, steam32Id)
        if (!created) {
          this.client.multiAccount = steam32Id
          this.multiAccountRevalidatedAt = Date.now()
        }
      }

      this.creatingSteamAccount = false
    } catch (error) {
      if (steam32Id !== null && steam32Id !== undefined && steam32Id !== 0) {
        this.client.multiAccount = steam32Id
        this.multiAccountRevalidatedAt = Date.now()
      }
      logger.error('Error in updateSteam32Id', { error, name: this.client.name })
    } finally {
      // Ensure flag is reset even if an error occurs
      this.creatingSteamAccount = false
    }
  }

  async handleExistingAccount(
    res: {
      id: string
      userId: string
      mmr: number
      connectedUserIds: string[] | null
    },
    steam32Id: number
  ) {
    if (res.userId === this.client.token) {
      await supabase
        .from('users')
        .update({ mmr: 0, steam32Id: null, updated_at: new Date().toISOString() })
        .eq('id', this.client.token)

      Object.assign(this.client, { mmr: res.mmr, steam32Id })
      this.client.multiAccount = undefined
      this.multiAccountRevalidatedAt = undefined

      // Update local SteamAccount list if not present
      if (!this.client.SteamAccount.find((act) => act.steam32Id === steam32Id)) {
        this.client.SteamAccount.push({
          leaderboard_rank: null,
          mmr: res.mmr,
          name:
            this.client.gsi?.player?.name !== null &&
            this.client.gsi?.player?.name !== undefined &&
            this.client.gsi.player.name.length > 0
              ? this.client.gsi.player.name
              : null,
          steam32Id,
        })
      }
    } else {
      this.client.multiAccount = steam32Id
      this.multiAccountRevalidatedAt = Date.now()
      const uniqueUserIds = [...new Set([...(res?.connectedUserIds ?? []), this.client.token])]
      await supabase
        .from('steam_accounts')
        .update({
          connectedUserIds: uniqueUserIds,
          updated_at: new Date().toISOString(),
        })
        .eq('id', res.id)
    }
  }

  async createNewSteamAccount(mmr: number, steam32Id: number) {
    logger.info('[STEAM32ID] Adding steam32Id', { name: this.client.name })

    const playerName = this.client.gsi?.player?.name
    const name =
      playerName !== null && playerName !== undefined && playerName.length > 0 ? playerName : null
    const { error } = await supabase.from('steam_accounts').insert({
      mmr,
      name,
      steam32Id,
      userId: this.client.token,
    })

    if (error) {
      logger.error('Error creating steam account', { error, name: this.client.name, steam32Id })
      return false
    }

    await supabase
      .from('users')
      .update({ mmr: 0, steam32Id: null, updated_at: new Date().toISOString() })
      .eq('id', this.client.token)

    this.client.SteamAccount.push({
      leaderboard_rank: null,
      mmr,
      name,
      steam32Id,
    })

    Object.assign(this.client, { mmr, multiAccount: undefined, steam32Id })
    this.multiAccountRevalidatedAt = undefined
    this.emitBadgeUpdate()
    return true
  }

  async updateMMR({
    scores,
    myTeam,
    increase,
    gameMode,
    heroName,
    lobbyType,
    matchId,
    isParty,
    heroSlot,
  }: MMR) {
    const ranked = lobbyType === LOBBY_TYPE_RANKED

    const extraInfo = {
      increase,
      isParty,
      lobbyType,
      matchId,
      name: this.client.name,
      ranked,
      steam32Id: this.client.steam32Id,
    }

    logger.debug('[MMR Update] Begin updating mmr', extraInfo)

    // This also updates WL for the unranked matches
    await supabase
      .from('matches')
      .update({
        dire_score: scores.dire_score,
        game_mode: gameMode,
        hero_name: heroName,
        hero_slot: heroSlot,
        is_party: isParty,
        kda: scores.kda,
        lobby_type: lobbyType,
        myTeam: myTeam ?? '',
        radiant_score: scores.radiant_score,
        updated_at: new Date().toISOString(),
        won: increase,
      })
      .match({ matchId: `${matchId}`, userId: this.client.token })

    logger.debug('[DATABASE] Updated bet with winnings', extraInfo)
    this.emitWLUpdate()

    if (!ranked) {
      logger.info('[MMR] Not ranked game, wont update mmr', extraInfo)
      return
    }

    const mmrSize = isParty === true ? MULTIPLIER_PARTY : MULTIPLIER_SOLO
    const newMMR = this.getMmr() + (increase ? mmrSize : -mmrSize)
    if (this.client.steam32Id !== null && this.client.steam32Id !== 0) {
      const mmrEnabled = getValueOrDefault(
        DBSettings['mmr-tracker'],
        this.client.settings,
        this.client.subscription
      )
      if (mmrEnabled) {
        logger.debug('[MMR] Found steam32Id, updating mmr', extraInfo)
        await updateMmr({
          channel: this.client.name,
          currentMmr: this.getMmr(),
          newMmr: newMMR,
          steam32Id: this.client.steam32Id,
        })
      }
    } else {
      logger.info('[MMR] Did not find steam32Id, wont update mmr', extraInfo)
    }
  }

  private validateOpenBetsPreconditions(
    client: SocketClient
  ): { heroName: string; matchId: string; myTeam: string } | null {
    if (this.openingBets) {
      return null
    }

    const { gsi } = client
    if (!gsi) {
      return null
    }

    const { hero, map, player } = gsi
    // Why open if not playing?
    if (player?.activity !== 'playing') {
      return null
    }

    // Why open if won?
    if (map?.win_team !== 'none') {
      return null
    }

    // We at least want the hero name so it can go in the twitch bet title
    const heroName = hero?.name
    if (heroName === null || heroName === undefined || heroName.length === 0) {
      return null
    }

    // It's not a live game, so we don't want to open bets nor save it to DB
    const matchId = map.matchid
    if (!matchId || matchId === '0') {
      return null
    }

    return {
      heroName,
      matchId,
      // team_name is set on player at this point because activity === 'playing'
      // (checked above). Capture it for the same reason as matchId/heroName so
      // the matches row records the team the streamer was actually on.
      myTeam: player.team_name ?? '',
    }
  }

  private async expirePendingManualResolution(
    client: SocketClient,
    oldMatchId: string,
    newMatchId: string
  ) {
    const pendingResolution = await redisClient.client.get(
      `${client.token}:pendingManualResolution`
    )
    if (pendingResolution === null || pendingResolution.length === 0) {
      return
    }

    try {
      const { matchId: pendingMatchId } = JSON.parse(pendingResolution)
      if (pendingMatchId !== oldMatchId) {
        return
      }

      logger.info('[BETS] Expiring pending manual resolution - new match joined', {
        name: client.name,
        newMatchId,
        oldMatchId,
      })

      const betsEnabled = getValueOrDefault(DBSettings.bets, client.settings, client.subscription)
      if (!betsEnabled) {
        return
      }

      const predictionResponse = await supabase
        .from('matches')
        .select('predictionId')
        .eq('matchId', oldMatchId)
        .eq('userId', client.token)
        .is('won', null)
        .single()
      const predictionId = predictionResponse.data?.predictionId
      if (predictionId === null || predictionId === undefined || predictionId.length === 0) {
        return
      }

      await refundTwitchBet(this.getChannelId(), predictionId)

      const tellChatBets = getValueOrDefault(
        DBSettings.tellChatBets,
        client.settings,
        client.subscription
      )
      if (tellChatBets && client.stream_online) {
        say(
          client,
          t('bets.manualResolutionExpired', {
            emote: 'FeelsBadMan',
            lng: client.locale,
          })
        )
      }
    } catch (error) {
      logger.error('[BETS] Error handling pending manual resolution expiration', { error })
    }
  }

  // TODO: CRON Job
  // 1 Find bets that are open and don't equal this match id and close them
  // 2 Next, check if the prediction is still open
  // 3 If it is, steam dota2 api result of match
  // 4 Then, tell twitch to close bets based on win result
  async openBets(client: SocketClient, matchLookup?: Promise<string | null>) {
    // Snapshot validated matchid + hero name now; openTheBet runs after the
    // stream delay and `client.gsi` can be cleared by then (e.g. draft abandon
    // + requeue triggers resetClientState). Without the snapshot, openTheBet
    // would insert a `matches` row with an empty matchId and open a Twitch
    // prediction titled "Will we win with ".
    const context = this.validateOpenBetsPreconditions(client)
    if (context === null) {
      return
    }

    const {
      heroName: validatedHeroName,
      matchId: validatedMatchId,
      myTeam: validatedMyTeam,
    } = context

    const matchId =
      (await (matchLookup ?? redisClient.client.get(`${client.token}:matchId`))) ?? undefined

    if (matchId !== undefined && matchId.length > 0 && matchId !== validatedMatchId) {
      await this.expirePendingManualResolution(client, matchId, validatedMatchId)

      // We have the wrong matchid, reset vars and start over
      logger.info('[BETS] openBets resetClientState because stuck on old match id', {
        gsiMatchId: validatedMatchId,
        name: client.name,
        playingMatchId: matchId,
        steam32Id: client.steam32Id,
        steamFromGSI: client.gsi?.player?.steamid,
        token: client.token,
      })
      await this.resetClientState()
      return
    }

    // The bet was already made
    if (Number(matchId) >= 0) {
      return
    }

    logger.info('[BETS] Begin opening bets', {
      hero: validatedHeroName,
      matchId: validatedMatchId,
      name: client.name,
      playingMatchId: matchId,
    })

    this.openingBets = true

    const { data: bet } = await supabase
      .from('matches')
      .select('matchId, myTeam, id')
      .eq('matchId', validatedMatchId)
      .eq('userId', client.token)
      .is('won', null)

    const existingBet = bet?.[0]
    try {
      // Saving to redis so we don't have to query the db again. matchId goes last
      // because it marks the bet as made.
      const playingTeam = existingBet?.myTeam ?? validatedMyTeam
      await redisClient.client.set(`${client.token}:playingTeam`, playingTeam)
      await redisClient.client.set(`${client.token}:playingHero`, validatedHeroName)
      await redisClient.client.set(`${client.token}:matchId`, validatedMatchId)
    } catch (error) {
      logger.error('Error while saving data to Redis:', {
        client: client.name,
        error,
        matchId: validatedMatchId,
        token: client.token,
      })
      // A bet that Redis doesn't know about could be opened twice. Try the next packet.
      this.openingBets = false
      return
    }

    // Check if this bet for this match id already exists, dont continue if it does
    const existingBetId = existingBet?.id
    if (existingBetId !== null && existingBetId !== undefined && existingBetId.length > 0) {
      logger.info('[BETS] Found a bet in the database', { id: existingBetId })
      this.openingBets = false
      return
    }

    if (!client.stream_online) {
      logger.info('[BETS] Not opening bets bc stream is offline for', {
        name: client.name,
      })
      this.openingBets = false
      return
    }

    if (!client.token) {
      this.openingBets = false
      return
    }

    this.openTheBetTaskId = delayedQueue.addTask(
      getStreamDelay(client.settings, client.subscription),
      async () => {
        await this.openTheBet(validatedMatchId, validatedHeroName, validatedMyTeam)
      }
    )
  }

  // Rollback the per-match Redis state openBets wrote at lines 721-725 before
  // queueing this task. Called on every openTheBet bail path so closeBets /
  // checkEarlyDCWinner / hero.name.ts don't read a `${token}:matchId` that
  // points at a non-existent matches row.
  private async abortOpenBets() {
    this.openingBets = false
    try {
      await redisClient.client
        .multi()
        .del(`${this.client.token}:matchId`)
        .del(`${this.client.token}:playingTeam`)
        .del(`${this.client.token}:playingHero`)
        .exec()
    } catch (error) {
      logger.error('[BETS] Error clearing redis on openTheBet abort', { error })
    }
  }

  openTheBet = async (matchId: string, heroName: string, myTeam = '') => {
    const { client } = this

    // Task is now executing — clear the id so a subsequent reset doesn't try
    // to remove a task that already ran (or worse, remove a freshly-scheduled
    // openTheBet for the next match that has the same id slot).
    this.openTheBetTaskId = undefined

    // Defense in depth: the only call site (openBets) captures these from
    // validated GSI before queueing this callback. An empty matchId means
    // something bypassed that path — refuse to insert a `matches` row that
    // !unresolved would later render as "(Unknown, ...)" with no way to
    // !won/!lost it.
    if (!matchId || !heroName) {
      await this.abortOpenBets()
      return
    }

    // Defense in depth: getHero returns null only for empty/too-short strings
    // (< 3 chars). For brand-new heroes not yet in dotaconstants, getHero
    // returns a fallback entry (title-cased slug or "Unknown Hero") so bets,
    // match tracking, and chat commands keep working normally until constants
    // refresh.
    const hero = getHero(heroName)
    if (!hero) {
      logger.error('[BETS] Captured heroName did not resolve via getHero', {
        channel: client.name,
        heroName,
        matchId,
      })
      await this.abortOpenBets()
      return
    }
    if (!isKnownHero(heroName)) {
      logger.warn('[BETS] Hero not found in dotaconstants; using fallback display name', {
        channel: client.name,
        fallbackName: hero.localized_name,
        heroName,
        matchId,
      })
    }
    let betId: undefined | string
    let predictionAlreadyActive = false
    let predictionOpenFailed = false

    const betsEnabled = getValueOrDefault(DBSettings.bets, client.settings, client.subscription)

    try {
      if (betsEnabled) {
        const bet = await openTwitchBet({
          client,
          heroName: hero?.localized_name,
        })

        betId = bet?.id
      }
    } catch (error) {
      if (isPredictionAlreadyActiveError(error)) {
        predictionAlreadyActive = true
        logger.info('[BETS] Twitch prediction already active; tracking match only', {
          channel: client.name,
          matchId,
        })
      } else {
        predictionOpenFailed = true
        logger.error('[BETS] Error opening twitch bet', {
          channel: client.name,
          e: error instanceof Error ? error.message : error,
          matchId,
        })
      }
    }
    this.openingBets = false

    // matchId, heroName, and myTeam are snapshotted in openBets so the insert
    // is stable even if GSI cleared during the stream delay. hero_name can
    // still be overwritten later (closeBets/updateMmr writes the GC value at
    // match-end; hero.name.ts mid-game-swap handler also updates it).
    await supabase.from('matches').insert({
      hero_name: heroName,
      matchId,
      myTeam,
      predictionId: betId ?? null,
      steam32Id: client.steam32Id,
      userId: client.token,
    })

    if (getValueOrDefault(DBSettings.streamersAnnounce, client.settings, client.subscription)) {
      const announceMatchId = matchId
      delayedQueue.addTask(STREAMERS_ANNOUNCE_DELAY_MS, async () => {
        await this.emitStreamersInMatch(announceMatchId)
      })
    }

    if (betsEnabled && !predictionAlreadyActive && !predictionOpenFailed) {
      say(client, t('bets.open', { emote: 'peepoGamble', lng: client.locale }), {
        delay: false,
        key: DBSettings.tellChatBets,
      })

      logger.info('[BETS] open bets', {
        event: 'open_bets',
        matchId,
        player_team: client.gsi?.player?.team_name,
        user: client.token,
      })
    }
  }

  async closeBets(winningTeam: Team | null = null, gcData?: MatchClosingDetailsResponse) {
    if (this.endingBets) {
      return
    }
    this.endingBets = true

    try {
      const match = gcData?.matches?.[0]
      const longMatchId = match?.match_id
        ? (() => {
            const id = new Long(match.match_id.low, match.match_id.high).toString()
            const numId = Number(id)
            return !Number.isNaN(numId) && numId > 1 ? id : undefined
          })()
        : undefined
      const matchId = (await redisClient.client.get(`${this.client.token}:matchId`)) ?? longMatchId
      const player = match?.players?.find(
        (player) => player.account_id === Number(this.client.gsi?.player?.accountid)
      )
      const gcTeam =
        player?.team_number === DotaGcTeam.DOTA_GC_TEAM_GOOD_GUYS
          ? 'radiant'
          : player?.team_number === DotaGcTeam.DOTA_GC_TEAM_BAD_GUYS
            ? 'dire'
            : null
      const myTeam: Team | null =
        typeof player?.team_number === 'number'
          ? (gcTeam ?? null)
          : (parseTeam(await redisClient.client.get(`${this.client.token}:playingTeam`)) ??
            (this.client.gsi?.player?.team_name === 'radiant' ||
            this.client.gsi?.player?.team_name === 'dire'
              ? this.client.gsi?.player?.team_name
              : null))

      if (this.openingBets || matchId === null || matchId === undefined || matchId.length === 0) {
        logger.debug('[BETS] Not closing bets', {
          endingBets: this.endingBets,
          name: this.client.name,
          openingBets: this.openingBets,
          playingMatchId: matchId,
        })

        if (matchId === null || matchId === undefined || matchId.length === 0) {
          await this.resetClientState()
        }
        return
      }

      const betsEnabled = getValueOrDefault(
        DBSettings.bets,
        this.client.settings,
        this.client.subscription
      )
      const heroSlot =
        player?.player_slot ?? (await getRedisNumberValue(`${this.client.token}:playingHeroSlot`))
      const heroName =
        getHeroById(player?.hero_id)?.key ??
        (await redisClient.client.get(`${this.client.token}:playingHero`))

      const localWinner = this.resolveWinner(winningTeam, matchId)

      // An early without waiting for ancient to blow up
      // We have to check every few seconds with an api to see if the match is over
      if (!localWinner) {
        void this.checkEarlyDCWinner(matchId)
        return
      }

      const scores = buildClosingScores({
        gcMatch: match,
        gcPlayer: player,
        gsi: this.client.gsi,
      })
      const won = myTeam === localWinner
      logger.info('[BETS] end bets won data', {
        channel: this.client.name,
        localWinner,
        myTeam,
        playingMatchId: matchId,
        won,
      })

      // Both or one undefined
      if (!myTeam) {
        // Very rare case, but it can happen. Once every 7 days
        logger.error('[BETS] trying to end bets but did not find localWinner or myTeam', {
          channel: this.client.name,
          matchId,
        })
        return
      }

      logger.debug('[BETS] Running end bets to award mmr and close predictions', {
        matchId,
        name: this.client.name,
      })

      const channel = this.client.name

      // Pretty rare case, 26 times in 7 days. Usually when they test Dotabod in a custom lobby
      // Custom lobbies create a match ID but don't report any stats
      if (
        (this.client.gsi?.map?.dire_score === null ||
          this.client.gsi?.map?.dire_score === undefined ||
          this.client.gsi.map.dire_score === 0) &&
        (this.client.gsi?.map?.radiant_score === null ||
          this.client.gsi?.map?.radiant_score === undefined ||
          this.client.gsi.map.radiant_score === 0) &&
        // After an early DC the live GSI can already be the next match, still at 0-0
        this.client.gsi?.map?.matchid === matchId
      ) {
        logger.info('This is likely a no stats recorded match', {
          matchId,
          name: this.client.name,
        })

        if (this.client.stream_online) {
          say(
            this.client,
            t('bets.notScored', {
              emote: 'D:',
              key: DBSettings.tellChatBets,
              lng: this.client.locale,
              matchId,
            })
          )
          const predictionResponse = await supabase
            .from('matches')
            .select('predictionId')
            .eq('matchId', matchId)
            .eq('userId', this.client.token)
            .is('won', null)
            .single()
          if (
            predictionResponse.data?.predictionId !== null &&
            predictionResponse.data?.predictionId !== undefined &&
            predictionResponse.data.predictionId.length > 0
          ) {
            const oldBetId = await refundTwitchBet(
              this.getChannelId(),
              predictionResponse.data.predictionId
            )
            if (oldBetId !== null && oldBetId !== undefined && oldBetId.length > 0) {
              await supabase
                .from('matches')
                .update({ predictionId: null, updated_at: new Date().toISOString() })
                .eq('predictionId', oldBetId)
            }
          }
        }
        // No-stats match can never be resolved with !won/!lost; don't nag for it.
        await this.suppressUnresolvedReminder(matchId)
        await this.resetClientState()
        return
      }

      // 0 is a correct lobby type meaning unranked
      // https://github.com/dotabod/backend/issues/373#issuecomment-2366822786
      // Default to ranked if we don't have valid data
      const playingLobbyType = await getRedisNumberValue(
        `${matchId}:${this.client.token}:lobbyType`
      )
      const playingGameMode = await getRedisNumberValue(`${matchId}:${this.client.token}:gameMode`)

      // Use the lobby type from Redis if it exists (including 0)
      // Otherwise default to ranked
      const localLobbyType = playingLobbyType ?? LOBBY_TYPE_RANKED

      const isParty = getValueOrDefault(DBSettings.onlyParty, this.client.settings)

      if (this.closedMatchId === matchId) {
        return
      }
      this.closedMatchId = matchId

      await this.updateMMR({
        // 22 is game mode for normal game non turbo
        gameMode: playingGameMode ?? 22,
        heroName,
        heroSlot,
        increase: won,
        isParty,
        lobbyType: localLobbyType,
        matchId,
        myTeam,
        scores,
      })

      await this.storeLeaderboardStanding()

      const TreadToggleData = this.treadsData
      const toggleHandler = async () => {
        const treadToggleData = await this.readTreadToggles<typeof TreadToggleData>()

        if (
          treadToggleData?.treadToggles !== null &&
          treadToggleData?.treadToggles !== undefined &&
          treadToggleData.treadToggles > 0 &&
          this.client.stream_online
        ) {
          say(
            this.client,
            t('treadToggle', {
              count: treadToggleData.treadToggles,
              lng: this.client.locale,
              manaCount: treadToggleData.manaSaved,
              matchId,
            })
          )
        }
      }

      void toggleHandler()

      let predictionId: string | null = null
      if (betsEnabled) {
        try {
          const predictionResponse = await supabase
            .from('matches')
            .select('predictionId')
            .eq('matchId', matchId.toString())
            .eq('userId', this.client.token)
            .single()

          if (
            !predictionResponse.error &&
            typeof predictionResponse.data?.predictionId === 'string' &&
            predictionResponse.data.predictionId.length > 0
          ) {
            predictionId = predictionResponse.data.predictionId
          } else {
            logger.info('[BETS] Skipping Twitch closure because predictionId is unavailable', {
              channel,
              error: predictionResponse.error?.message,
              matchId,
            })
          }
        } catch (error) {
          logger.info('[BETS] Skipping Twitch closure because predictionId is unreadable', {
            channel,
            error: error instanceof Error ? error.message : error,
            matchId,
          })
        }
      }

      delayedQueue.addTask(getStreamDelay(this.client.settings, this.client.subscription), () => {
        const message = won
          ? t('bets.won', { emote: 'Happi', lng: this.client.locale })
          : t('bets.lost', { emote: 'Happi', lng: this.client.locale })

        say(this.client, message, { chattersKey: 'matchOutcome', delay: false })

        if (
          !betsEnabled ||
          predictionId === null ||
          predictionId === undefined ||
          predictionId.length === 0
        ) {
          logger.debug('Bets are not enabled or no prediction was opened, stopping here', {
            name: this.client.name,
          })
          this.resetClientState().catch(() => {
            //
          })
          return
        }

        closeTwitchBet(
          won,
          this.getChannelId(),
          matchId,
          this.client.settings,
          this.client.subscription
        )
          .then(() => {
            logger.info('[BETS] end bets', {
              didWin: won,
              event: 'end_bets',
              matchId,
              name: this.client.name,
              player_team: myTeam,
              winning_team: localWinner,
            })
          })
          .catch((error: unknown) => {
            logger.error('[BETS] Error closing twitch bet', {
              channel,
              e: error instanceof Error ? error.message : error,
              matchId,
            })
          })
          .finally(() => {
            this.resetClientState().catch((error) => {
              logger.error('Error resetting client state', { error })
            })
          })
      })
    } catch (error) {
      logger.error('Error closing bets', { error, name: this.client.name })
    } finally {
      this.endingBets = false
    }
  }

  // map:win_team comes from the `previously` diff, and Dota drops that diff from the packet
  // after a timed-out POST. When the win_team flip lands there, the event never fires, but
  // the post-game packet still carries the winner for this match.
  private resolveWinner(winningTeam: Team | null, matchId: string): Team | null {
    const map = this.client.gsi?.map
    return winningTeam ?? (map?.matchid === matchId ? parseTeam(map.win_team ?? null) : null)
  }

  // Post-game still reports the match id, but the match is over, so the GC has to be asked
  private isBackInMatch(matchId: string | number): boolean {
    const map = this.client.gsi?.map
    return map?.matchid === matchId && map.game_state !== 'DOTA_GAMERULES_STATE_POST_GAME'
  }

  // The callers below run unawaited, so a failed command must not escape them.
  private async readTreadToggles<T>(): Promise<T | null> {
    try {
      return await redisClient.getJson<T>(`${this.client.token}:treadtoggle`)
    } catch (error) {
      logger.error('err toggleHandler', { error })
      return null
    }
  }

  // Without this flag !won and !lost still resolve the most recent match.
  private async flagManualResolution(matchId: string | number): Promise<void> {
    try {
      await redisClient.client.set(
        `${this.client.token}:pendingManualResolution`,
        JSON.stringify({ matchId, timestamp: Date.now() })
      )
    } catch (error) {
      logger.error('[BETS] Error flagging manual resolution', { error, matchId })
    }
  }

  // The block event was already sent, so this runs once per match end. If Redis
  // can't answer, forget the event so that the next packet tries again.
  private async readMatchIdToClose(previousBlock: BlockType | undefined): Promise<string | null> {
    try {
      return await redisClient.client.get(`${this.client.token}:matchId`)
    } catch {
      this.blockCache = previousBlock
      return null
    }
  }

  private async unblockAll(state?: string): Promise<void> {
    const previousBlock = this.blockCache
    logger.debug('[BETS] Close bets because unblocked all', {
      blockCache: previousBlock,
      name: this.client.name,
      state,
    })

    this.emitBlockEvent({ blockType: null, state })
    // Closing needs Redis. If it can't answer, come back here on the next packet
    // instead of losing the match end.
    try {
      await redisClient.client.get(`${this.client.token}:matchId`)
    } catch {
      this.blockCache = previousBlock
      return
    }
    await sendExtensionPubSubBroadcastMessageIfChanged(this, null).catch((error) => {
      logger.error('err sendExtensionPubSubBroadcastMessageIfChanged', { error })
    })
    await this.closeBets()
  }

  private async checkEarlyDCWinner(matchId: string | number) {
    // Prevent multiple concurrent early DC winner checks
    if (this.checkingEarlyDCWinner) {
      logger.info('[BETS] Already checking early DC winner, skipping duplicate call', {
        matchId,
        name: this.client.name,
      })
      return
    }

    this.checkingEarlyDCWinner = true

    // Check if the bet for this match is already closed in the database
    const { data: matchData, error } = await supabase
      .from('matches')
      .select('won')
      .is('won', null)
      .eq('matchId', matchId.toString())
      .eq('userId', this.client.token)
      .single()

    if (error !== null || matchData === null || matchData === undefined) {
      logger.info('[BETS] Match already closed or not found, skipping early DC winner check', {
        error: error?.message,
        matchId,
        name: this.client.name,
      })
      this.checkingEarlyDCWinner = false
      return
    }

    logger.info('[BETS] Streamer exited the match before it ended with a winner', {
      endingBets: this.endingBets,
      matchId,
      name: this.client.name,
      openingBets: this.openingBets,
    })

    // Persist a snapshot so unresolved-match messages can show hero / KDA /
    // score / length. The live packet that triggered the DC has usually shed
    // these values (hero/player empty, scores back to 0), so the merge prefers
    // the cached last-in-game snapshot for this match.
    const cached =
      this.lastInGameSnapshot?.matchId === matchId.toString() ? this.lastInGameSnapshot : null
    const snapshotMatch = buildUnresolvedSnapshot({
      cached,
      gsi: this.client.gsi,
      matchId: matchId.toString(),
      now: new Date(),
    })
    // Only write while still unresolved and only if no snapshot exists yet, so a
    // concurrent resolution can't be clobbered and re-entry can't reset updated_at
    // (the reminder's 10-minute anchor). hero_name is set at bet-open and again
    // on hero swap — only overwrite it when we actually have one.
    const kdaForDb = {
      assists: snapshotMatch.kda?.assists ?? null,
      deaths: snapshotMatch.kda?.deaths ?? null,
      duration: snapshotMatch.kda?.duration ?? null,
      kills: snapshotMatch.kda?.kills ?? null,
    }
    await supabase
      .from('matches')
      .update({
        ...(snapshotMatch.hero_name !== null &&
        snapshotMatch.hero_name !== undefined &&
        snapshotMatch.hero_name.length > 0
          ? { hero_name: snapshotMatch.hero_name }
          : {}),
        dire_score: snapshotMatch.dire_score,
        kda: kdaForDb,
        radiant_score: snapshotMatch.radiant_score,
        updated_at: snapshotMatch.updated_at,
      })
      .match({ matchId: matchId.toString(), userId: this.client.token })
      .is('won', null)
      .is('kda', null)

    // Check if player is high MMR (8500+)
    const isHighMmr = is8500Plus(this.client)

    if (isHighMmr) {
      // For high MMR players, skip automatic retries and prompt for manual resolution
      logger.info('[BETS] High MMR player detected, prompting for manual resolution', {
        matchId,
        mmr: this.getMmr(),
        name: this.client.name,
      })

      // Set pending manual resolution flag in Redis
      await this.flagManualResolution(matchId)

      // Send chat message to notify mods
      const tellChatBets = getValueOrDefault(
        DBSettings.tellChatBets,
        this.client.settings,
        this.client.subscription
      )
      if (tellChatBets && this.client.stream_online) {
        say(
          this.client,
          t('bets.manualResolution', {
            details: formatUnresolvedMatch(snapshotMatch),
            emote: 'PauseChamp',
            lng: this.client.locale,
            matchId,
          })
        )
      }

      this.checkingEarlyDCWinner = false
      return
    }

    // Set up retry parameters for lower MMR players
    // Try up to 5 times
    const MAX_RETRIES = 5
    // 30 seconds between retries (total 2.5 minutes)
    const RETRY_DELAY = 30_000
    let retryCount = 0

    const attemptFetchMatchData = async (): Promise<void> => {
      // Check if they rejoined the match they disconnected from
      if (this.isBackInMatch(matchId)) {
        logger.info('[BETS] Streamer rejoined the match, skipping early DC winner check', {
          matchId,
          name: this.client.name,
        })
        // Let the next exit from this match start a fresh check
        this.checkingEarlyDCWinner = false
        return
      }

      // Check if the bet for this match is already closed in the database
      const { data: matchNotEnded, error } = await supabase
        .from('matches')
        .select('won')
        // Null means there is a winner of this match
        .is('won', null)
        .eq('matchId', matchId.toString())
        .eq('userId', this.client.token)
        .single()

      if (matchNotEnded === null || matchNotEnded === undefined || error !== null) {
        logger.info('[BETS] Match already ended, skipping early DC winner check', {
          matchId,
          name: this.client.name,
        })
        return
      }

      if (retryCount >= MAX_RETRIES) {
        // Handle exhausting all retries - prompt for manual resolution instead of refunding
        if (this.client.stream_online) {
          logger.info(
            'Exceeded maximum retries for early DC match check, prompting for manual resolution',
            {
              matchId,
              name: this.client.name,
            }
          )

          // Set pending manual resolution flag in Redis
          await this.flagManualResolution(matchId)

          // Send chat message to notify mods
          const tellChatBets = getValueOrDefault(
            DBSettings.tellChatBets,
            this.client.settings,
            this.client.subscription
          )
          if (tellChatBets) {
            say(
              this.client,
              t('bets.manualResolution', {
                details: formatUnresolvedMatch(snapshotMatch),
                emote: 'PauseChamp',
                lng: this.client.locale,
                matchId,
              })
            )
          }
        }

        // Reset the flag since we've exhausted retries
        this.checkingEarlyDCWinner = false
        return
      }

      try {
        // Request match data from Steam socket
        const getMatchDetailsPromise = new Promise<MatchMinimalDetailsResponse>(
          (resolve, reject) => {
            steamSocket.emit(
              'getMatchMinimalDetails',
              { match_id: Number(matchId) },
              (err: unknown, response: MatchMinimalDetailsResponse) => {
                if (err !== null && err !== undefined) {
                  reject(err)
                } else {
                  resolve(response)
                }
              }
            )
          }
        )

        const response = await getMatchDetailsPromise
        const matchData = response?.matches?.[0]

        // Check if we got a valid response with match outcome
        if (
          matchData !== undefined &&
          typeof matchData.match_outcome === 'number' &&
          [
            EMatchOutcome.k_EMatchOutcome_RadVictory,
            EMatchOutcome.k_EMatchOutcome_DireVictory,
          ].includes(matchData.match_outcome)
        ) {
          logger.info('Successfully retrieved match result for early DC', {
            matchId,
            matchOutcome: matchData.match_outcome,
            name: this.client.name,
          })

          // Determine winner based on match outcome
          // k_EMatchOutcome_RadVictory = 2, k_EMatchOutcome_DireVictory = 3
          const winningTeam =
            matchData.match_outcome === EMatchOutcome.k_EMatchOutcome_RadVictory
              ? 'radiant'
              : 'dire'

          // Reset flag before calling closeBets to prevent duplicate calls from closeBets
          this.checkingEarlyDCWinner = false
          await this.closeBets(winningTeam, response)
        } else if (
          matchData !== undefined &&
          typeof matchData.match_outcome === 'number' &&
          matchData.match_outcome > EMatchOutcome.k_EMatchOutcome_DireVictory
        ) {
          // Not scored
          logger.info('Match not scored, skipping early DC winner check', {
            matchId,
            matchOutcome: matchData.match_outcome,
            name: this.client.name,
          })

          // Reset flag before calling closeBets to prevent duplicate calls from closeBets
          this.checkingEarlyDCWinner = false
          logger.info('This is likely a no stats recorded match', {
            matchId,
            name: this.client.name,
          })

          if (this.client.stream_online) {
            say(
              this.client,
              t('bets.notScored', {
                emote: 'D:',
                key: DBSettings.tellChatBets,
                lng: this.client.locale,
                matchId,
              })
            )
            const predictionResponse = await supabase
              .from('matches')
              .select('predictionId')
              .eq('matchId', matchId.toString())
              .eq('userId', this.client.token)
              .is('won', null)
              .single()
            if (
              predictionResponse.data?.predictionId !== null &&
              predictionResponse.data?.predictionId !== undefined &&
              predictionResponse.data.predictionId.length > 0
            ) {
              const oldBetId = await refundTwitchBet(
                this.getChannelId(),
                predictionResponse.data.predictionId
              )
              if (oldBetId !== null && oldBetId !== undefined && oldBetId.length > 0) {
                await supabase
                  .from('matches')
                  .update({ predictionId: null, updated_at: new Date().toISOString() })
                  .eq('predictionId', oldBetId)
              }
            }
          }
          // No-stats match can never be resolved with !won/!lost; don't nag for it.
          await this.suppressUnresolvedReminder(matchId)
          await this.resetClientState()
          return
        } else {
          // Invalid response, retry after delay
          retryCount += 1
          logger.info('Invalid match data response, scheduling retry', {
            matchId,
            maxRetries: MAX_RETRIES,
            name: this.client.name,
            response,
            retryCount,
          })

          setTimeout(attemptFetchMatchData, RETRY_DELAY)
        }
      } catch (error) {
        // Error occurred, retry after delay
        retryCount += 1
        logger.warn('Error in early DC match check, scheduling retry', {
          error,
          matchId,
          maxRetries: MAX_RETRIES,
          name: this.client.name,
          retryCount,
        })

        setTimeout(attemptFetchMatchData, RETRY_DELAY)
      }
    }

    try {
      // Start the first attempt
      await attemptFetchMatchData()
    } catch (error) {
      // If any uncaught error occurs, reset the flag
      logger.error('Uncaught error in checkEarlyDCWinner', {
        error,
        matchId,
        name: this.client.name,
      })
      this.checkingEarlyDCWinner = false
    }
  }

  private emitBlockEvent({ blockType, state }: { state?: string; blockType: BlockType }) {
    if (this.blockCache === blockType) {
      return
    }

    this.blockCache = blockType

    // Check if client token exists before emitting
    if (!this.client?.token) {
      logger.warn('Cannot emit block event - client token is missing', {
        blockType,
        state,
      })
      return
    }

    server.io.to(this.client.token).emit('block', {
      matchId: this.client.gsi?.map?.matchid,
      state,
      team: this.client.gsi?.player?.team_name,
      type: blockType,
    })
  }

  /*
        // hero banned
        if hero.id === -1 && previously.hero.id > 0 && previously.hero.name === ''

        // picked, enemy cant see yet
        if hero.id > 0 && hero.name === ''

        // picked, enemy can see now
        if hero.id > 0 && hero.name && hero.name.length
    */
  async setupOBSBlockers(state?: string) {
    try {
      if (isSpectator(this.client.gsi) || isArcade(this.client.gsi)) {
        const blockType = isSpectator(this.client.gsi) ? 'spectator' : 'arcade'
        if (this.blockCache === blockType) {
          return
        }

        this.emitBadgeUpdate()
        this.emitWLUpdate()
        this.emitBlockEvent({ blockType, state })

        if (blockType === 'spectator') {
          await this.emitNotablePlayers()
        }
        return
      }

      // TODO: if the game is matchid 0 also dont show these? ie bot match. hero demo are type 'arcade'

      const heroName: string | undefined = this.client.gsi?.hero?.name
      const heroPicked = (this.client.gsi?.hero?.id ?? 0) > 0
      const heroLockedIn = heroName?.startsWith('npc_') === true
      const heroNotLockedIn = heroName === ''
      const pickingPhase = pickSates.includes(state ?? '')

      // Picked hero, but enemy can't see yet
      if (pickingPhase && heroPicked && heroNotLockedIn) {
        // invasive hero blocking overlay that hides all picked hero info
        this.emitBlockEvent({ blockType: 'strategy', state })
        return
      }

      // Picked hero, enemy can see it now
      if (pickingPhase && heroPicked && heroLockedIn) {
        // less invasive strategy that shows our hero but hides teammates
        this.emitBlockEvent({ blockType: 'strategy-2', state })
        return
      }

      // Check what needs to be blocked
      const matchingBlocker = blockTypes.find((blocker) => blocker.states.includes(state ?? ''))
      const hasValidBlocker = !!matchingBlocker
      const isMainScreenState = [
        'DOTA_GAMERULES_STATE_INIT',
        'DOTA_GAMERULES_STATE_POST_GAME',
      ].includes(state ?? '')

      // Refresh the unresolved-match cache on every GSI tick while playing —
      // not only on the state transition into 'playing'. Capturing once at
      // game-start leaves the cache frozen at 0/0/0, 0-0, ~0s, which is what
      // showed up in chat after early DCs.
      if (matchingBlocker?.type === 'playing') {
        this.captureInGameSnapshot()
      }

      const emittedBlockType =
        isMainScreenState && matchingBlocker?.type === 'empty' ? null : matchingBlocker?.type

      if (matchingBlocker !== undefined && this.blockCache !== emittedBlockType) {
        const previousBlock = this.blockCache
        this.emitBlockEvent({ blockType: emittedBlockType ?? null, state })

        // POST_GAME and INIT are valid no-block states, but they are also the final reliable
        // signals for clients that leave before GSI sends a packet without map data. Start the
        // normal match resolution path here so Redis state cannot survive until the next match.
        if (isMainScreenState && matchingBlocker.type === 'empty') {
          const trackedMatchId = await this.readMatchIdToClose(previousBlock)
          if (trackedMatchId !== null && trackedMatchId.length > 0) {
            await this.closeBets()
          }
        }

        if (matchingBlocker.type === 'playing') {
          emitMinimapBlockerStatus(this.client)
          this.emitBadgeUpdate()
          this.emitWLUpdate()

          try {
            await maybeSendRoshAegisEvent(this.client.token, this.client)
          } catch (error) {
            logger.error('err maybeSendRoshAegisEvent', { error })
          }
        }
      }

      // No blocker changes, don't emit any socket message
      if (!hasValidBlocker && !this.blockCache) {
        return
      }

      // Unblock all, we are disconnected from the match
      if (!hasValidBlocker && this.blockCache) {
        await this.unblockAll(state)
        return
      }
    } catch (error) {
      logger.error('Error in setupOBSBlockers', {
        error,
        name: this.client?.name,
        state,
      })
    }
  }
}

// Register the GSIHandler constructor with the factory
setGSIHandlerConstructor((client: SocketClient) => new GSIHandler(client))
