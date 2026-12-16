import type { Long } from 'mongodb'

import type { SteamMatchDetails } from './types/steam-match-details.js'

export type SourceTvGame = Pick<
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
export class SourceTvCollector {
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
