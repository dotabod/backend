import type { Packet, SocketClient } from '../../types'
import { isPlayingMatch } from './is-playing-match'

// Dota sends something at least every 30 seconds, plus jitter. After this the match may be gone.
export const FOLLOW_MATCH_FOR_MS = 45_000

const isRunningMatch = function isRunningMatch(gsi: Packet): boolean {
  const { matchid = '', win_team: winner = 'none' } = gsi.map ?? {}
  return isPlayingMatch(gsi) && Number(matchid) > 0 && winner === 'none'
}

/**
 * Whether a packet comes from another PC than the match that dota follows. Streamers use one
 * token on all their PCs, and two games that take turns would each reset the other's match.
 */
export const isFromAnotherGame = function isFromAnotherGame(
  client: Pick<SocketClient, 'gsi' | 'gsiUpdatedAt' | 'multiAccount'>,
  packet: Packet,
  now = Date.now()
): boolean {
  const { gsi, gsiUpdatedAt = 0, multiAccount = 0 } = client
  // An account of another user must not hold back the streamer's own game.
  if (gsi === undefined || multiAccount !== 0 || now - gsiUpdatedAt > FOLLOW_MATCH_FOR_MS) {
    return false
  }
  const followed = gsi.player?.steamid ?? ''
  // Without a player, the packet that leaves a match still lists the account it had before.
  const sender = packet.player?.steamid ?? packet.previously?.player?.steamid
  return followed !== '' && sender !== followed && isRunningMatch(gsi)
}
