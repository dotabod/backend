import type { IncomingHttpHeaders } from 'node:http'

import { logger } from '@dotabod/shared-utils'
import { z } from 'zod'

import getDBUser from '../db/get-db-user'
import type { Packet, SocketClient } from '../types'
import { replyGsi } from './gsi-response.js'
import type { GsiResponse } from './gsi-response.js'
import { gsiHandlers, invalidTokens, lookingupToken, pendingCheckAuth } from './lib/consts'
import { isFromAnotherGame } from './lib/is-from-another-game'
import { recordGsiActivity } from './setup-signals'

export interface AuthenticatedGsiPacket extends Packet {
  auth?: {
    token?: string
  }
}

export interface ValidateTokenRequest {
  body: AuthenticatedGsiPacket
  headers: IncomingHttpHeaders
  socket: {
    remoteAddress?: string
  }
}

const tokenSchema = z.string().min(1)

// Dota's GSI client never has two POSTs in flight, and its throttle and heartbeat
// timers start only once a 2xx arrives. Holding the reply to packets we discard
// slows offline streamers and dead cfg files from ~1 packet/s to one every few
// seconds. Stay under the 5s `timeout` every shipped cfg uses, or the client
// gives up on the request instead of waiting.
export const DISCARDED_REPLY_DELAY_MS = 3000

const replyDiscarded = function replyDiscarded(
  res: GsiResponse,
  reply: 'invalid' | 'offline'
): void {
  setTimeout(replyGsi, DISCARDED_REPLY_DELAY_MS, res, reply)
}

const admitPacket = function admitPacket(
  client: SocketClient,
  body: AuthenticatedGsiPacket,
  res: GsiResponse
): boolean {
  // The setup wizard needs activity even while the stream is offline.
  recordGsiActivity(client.token)
  if (!client.stream_online) {
    // Keep the latest complete packet for immediate recovery on stream start.
    client.pendingGsi = body
    client.pendingGsiUpdatedAt = Date.now()
    replyDiscarded(res, 'offline')
    return false
  }

  if (isFromAnotherGame(client, body)) {
    replyGsi(res, 'ok')
    return false
  }

  client.gsi = body
  client.gsiUpdatedAt = Date.now()
  client.pendingGsi = undefined
  client.pendingGsiUpdatedAt = undefined
  return true
}

const forwardedAddress = function forwardedAddress(req: ValidateTokenRequest): string | undefined {
  const forwardedFor = req.headers['x-forwarded-for']
  return Array.isArray(forwardedFor) ? forwardedFor[0] : (forwardedFor ?? req.socket.remoteAddress)
}

export const validateTokenRequest = async function validateTokenRequest(
  req: ValidateTokenRequest,
  res: GsiResponse
): Promise<boolean> {
  // The cache seeds missing/empty values too, so these still get the delayed reply.
  const suppliedToken = req.body.auth?.token
  if (invalidTokens.has(suppliedToken)) {
    replyDiscarded(res, 'invalid')
    return false
  }

  const parsedToken = tokenSchema.safeParse(suppliedToken)
  if (!parsedToken.success) {
    logger.info('[GSI], Dropping message, no valid auth token', {
      forwardedIp: forwardedAddress(req),
    })
    replyGsi(res, 'missing')
    return false
  }

  const token = parsedToken.data
  // A ban or an in-flight refresh takes precedence over any cached handler.
  if (pendingCheckAuth.has(token) || lookingupToken.has(token)) {
    replyGsi(res, 'pending')
    return false
  }

  const cached = gsiHandlers.get(token)?.client
  const needsLookup = cached?.token !== token
  try {
    if (!needsLookup) {
      return admitPacket(cached, req.body, res)
    }
    pendingCheckAuth.set(token, true)
    const { result: client } = await getDBUser({ ip: forwardedAddress(req), token })
    if (client?.token !== undefined && client.token.length > 0) {
      return admitPacket(client, req.body, res)
    }

    // getDBUser already blocked the token for as long as the failure warrants.
    replyDiscarded(res, 'invalid')
    return false
  } catch (error) {
    logger.info('[GSI] Error checking auth', {
      error: error instanceof Error ? error.name : 'unknown',
    })
    // An unexpected error is not proof of a bad token, so never persist it.
    invalidTokens.addEphemeral(token)
    replyDiscarded(res, 'invalid')
    return false
  } finally {
    if (needsLookup) {
      pendingCheckAuth.delete(token)
    }
  }
}
