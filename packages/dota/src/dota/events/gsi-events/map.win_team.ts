import { logger } from '@dotabod/shared-utils'

import { redisClient } from '../../../db/redis-instance'
import { isPlayingMatch } from '../../lib/is-playing-match'
import eventHandler from '../event-handler'

// This won’t get triggered if they click disconnect and don’t wait for the ancient to reach 0
eventHandler.registerEvent('map:win_team', {
  handler: async (dotaClient, winningTeam: 'radiant' | 'dire' | 'none') => {
    // Reconnecting to a running match changes win_team to 'none'. Nobody has won yet, and
    // closing here recorded the match as a loss.
    if (winningTeam === 'none' || !isPlayingMatch(dotaClient.client.gsi)) {
      return
    }

    logger.info('Map win team', {
      activity: dotaClient.client.gsi?.player?.activity,
      channel: dotaClient.client.name,
      winningTeam,
    })

    // After an outage Redis can still hold the previous match. This winner isn't
    // its winner, and openBets clears it on the next packet.
    const matchId = dotaClient.client.gsi?.map?.matchid
    const trackedMatchId = await redisClient.client.get(`${dotaClient.getToken()}:matchId`)
    if (trackedMatchId !== null && trackedMatchId !== matchId) {
      return
    }

    await dotaClient.closeBets(winningTeam)
  },
})
