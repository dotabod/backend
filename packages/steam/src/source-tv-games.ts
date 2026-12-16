import type { Long } from 'mongodb'

import type { SteamMatchDetails } from './types/steam-match-details.js'
import { logger } from './utils/logger.js'

interface SourceTvGamesResponse {
  game_list: SteamMatchDetails[]
  league_id: number
  specific_games: boolean
  start_game: number
}

export type SourceTvListener = (data: SourceTvGamesResponse | null) => void

interface SourceTvClient {
  on: (event: 'sourceTVGamesData', listener: SourceTvListener) => void
  removeListener: (event: 'sourceTVGamesData', listener: SourceTvListener) => void
  requestSourceTVGames: (options: { start_game: number }) => void
}

export const hasSourceTvClient = function hasSourceTvClient(
  value: unknown
): value is SourceTvClient {
  if (typeof value !== 'object' || value === null) {
    return false
  }
  if (!('on' in value) || typeof value.on !== 'function') {
    return false
  }
  if (!('removeListener' in value) || typeof value.removeListener !== 'function') {
    return false
  }
  return 'requestSourceTVGames' in value && typeof value.requestSourceTVGames === 'function'
}

type SourceTvGame = Pick<
  SteamMatchDetails,
  'average_mmr' | 'game_mode' | 'lobby_type' | 'spectators'
> & {
  match_id: string
  players: { accountid: number; heroid: number }[]
  server_steam_id: string
}

// Steam's protobufs expose signed high/low words. Match IDs usually fit in a
// safe integer. Keep every bit of server IDs and the sign of the high word.
const decimalId = function decimalId({ high, low }: Long): string {
  const lower = low < 0 ? low + 4_294_967_296 : low
  const value = high * 4_294_967_296 + lower
  if (Number.isSafeInteger(value)) {
    return String(value)
  }
  return String(BigInt(high) * 4_294_967_296n + BigInt(lower))
}

// Project each page immediately so earlier protobuf graphs can be collected
// while the remaining requests are in flight. Both keys span the whole poll.
class SourceTvCollector {
  private readonly lobbies = new Set<string>()
  private readonly matches = new Set<string>()
  readonly games: SourceTvGame[] = []

  append(games: readonly SteamMatchDetails[]): void {
    for (const game of games) {
      const lobby = `${game.lobby_id.high}:${game.lobby_id.low}`
      if (game.players.length === 0 || this.lobbies.has(lobby)) {
        continue
      }
      // Preserve first lobby, then first match, even if this match is already known.
      this.lobbies.add(lobby)
      const matchId = decimalId(game.match_id)
      if (!this.matches.has(matchId)) {
        this.matches.add(matchId)
        this.games.push({
          average_mmr: game.average_mmr,
          game_mode: game.game_mode,
          lobby_type: game.lobby_type,
          match_id: matchId,
          players: game.players.map((player) => ({
            accountid: player.account_id,
            heroid: player.hero_id,
          })),
          server_steam_id: decimalId(game.server_steam_id),
          spectators: game.spectators,
        })
      }
    }
  }
}

const LAST_PAGE = 90

// Responses have no request ID. A second GC ready event must not start a
// competing collector or repeat the first collector's Mongo write.
export class SourceTvPoll {
  private stop: (() => void) | null = null

  cancel(): void {
    this.stop?.()
  }

  async fetch(client: SourceTvClient): Promise<SourceTvGame[]> {
    if (this.stop !== null) {
      return []
    }
    const { promise, reject, resolve } = Promise.withResolvers<SourceTvGame[]>()
    const collector = new SourceTvCollector()
    const onPage: SourceTvListener = (page) => {
      if (page === null) {
        return
      }
      try {
        collector.append(page.game_list)
      } catch (error) {
        // Propagate malformed rows to getGames, outside the GC event emitter.
        reject(error)
        return
      }
      if (page.league_id === 0 && page.start_game === LAST_PAGE) {
        resolve(collector.games)
      }
    }

    // Drop partial results if the final page never arrives.
    this.stop = () => {
      resolve([])
    }
    const timers = [setTimeout(this.stop, 30_000)]
    try {
      client.on('sourceTVGamesData', onPage)
      for (let start = 0; start <= LAST_PAGE; start += 10) {
        timers.push(
          setTimeout(() => {
            try {
              client.requestSourceTVGames({ start_game: start })
            } catch (error) {
              logger.error('Error in Dota2Client.requestSourceTVGames:', error)
            }
          }, 50 * start)
        )
      }
      return await promise
    } finally {
      this.stop = null
      for (const timer of timers) {
        clearTimeout(timer)
      }
      client.removeListener('sourceTVGamesData', onPage)
    }
  }
}
