import { logger } from '@dotabod/shared-utils/logger'
// @ts-expect-error no types
import Dota2 from 'dota2'
import type { Long } from 'mongodb'

interface SpectateFriendGameResponse {
  server_steamid: Long
  watch_live_result: number
}
type SpectateFriendGameCallback = (response: SpectateFriendGameResponse, err?: unknown) => void

const onGCSpectateFriendGameResponse = function onGCSpectateFriendGameResponse(
  message: Buffer,
  callback?: SpectateFriendGameCallback
) {
  const response: SpectateFriendGameResponse =
    Dota2.schema.CMsgSpectateFriendGameResponse.decode(message)
  if (callback !== undefined) {
    logger.info('[STEAM] Got user steam server', { response })
    callback(response)
  }
}

export const initSpectatorProtobuff = function initSpectatorProtobuff() {
  Dota2.Dota2Client.prototype.spectateFriendGame = function spectateFriendGame(
    friend: { steam_id: number; live: boolean },
    callback: SpectateFriendGameCallback
  ) {
    const localCallback = callback
    if (this._gcReady !== true) {
      logger.info("[STEAM] GC not ready, please listen for the 'ready' event.")
      return null
    }
    // CMsgSpectateFriendGame
    const payload = new Dota2.schema.CMsgSpectateFriendGame(friend)
    this.sendToGC(
      Dota2.schema.EDOTAGCMsg.k_EMsgGCSpectateFriendGame,
      payload,
      onGCSpectateFriendGameResponse,
      localCallback
    )
  }
  Dota2.Dota2Client.prototype._handlers[
    Dota2.schema.EDOTAGCMsg.k_EMsgGCSpectateFriendGameResponse
  ] = onGCSpectateFriendGameResponse
}
