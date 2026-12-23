import { logger } from '@dotabod/shared-utils/logger'

import { SourceTvCollector } from './source-tv-collector.js'
import type { SourceTvGame } from './source-tv-collector.js'
import type { SteamMatchDetails } from './types/steam-match-details.js'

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
