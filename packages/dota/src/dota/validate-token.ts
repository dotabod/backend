import type { IncomingHttpHeaders } from 'node:http'

import { logger } from '@dotabod/shared-utils'
import { z } from 'zod'

import getDBUser from '../db/get-db-user'
import type { Packet } from '../types'
import { replyGsi } from './gsi-response.js'
import type { GsiResponse } from './gsi-response.js'
import { invalidTokens, lookingupToken, pendingCheckAuth } from './lib/consts'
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

export const validateTokenRequest = async function validateTokenRequest(
  req: ValidateTokenRequest,
  res: GsiResponse
): Promise<boolean> {
  const forwardedFor = req.headers['x-forwarded-for']
  const forwardedIp = Array.isArray(forwardedFor)
    ? forwardedFor[0]
    : (forwardedFor ?? req.socket.remoteAddress)

  // The cache seeds missing/empty values too, so these still get the delayed reply.
  const suppliedToken = req.body.auth?.token
  if (invalidTokens.has(suppliedToken)) {
    replyDiscarded(res, 'invalid')
    return false
  }

  const parsedToken = tokenSchema.safeParse(suppliedToken)
  if (!parsedToken.success) {
    logger.info('[GSI], Dropping message, no valid auth token', { forwardedIp })
    replyGsi(res, 'missing')
    return false
  }
  const token = parsedToken.data

  // lookingupToken comes from the gsi handler, which could be true at the same time
  // so getDBUser was returning null, which means this was sending a new auth error and then
  // no longer doing authentications. i think adding the `lookingupToken` check here fixes that
  if (pendingCheckAuth.has(token) || lookingupToken.has(token)) {
    replyGsi(res, 'pending')
    return false
  }

  pendingCheckAuth.set(token, true)
  try {
    const { result: client } = await getDBUser({ ip: forwardedIp, token })
    if (client?.token !== undefined && client.token.length > 0) {
      // Record first-seen for the setup wizard's Step 2 verify-state, regardless of
      // stream state. This is the signal that the cfg file is installed and Dota 2 is
      // running. Cached + idempotent upsert under the hood.
      recordGsiActivity(client.token)

      if (!client.stream_online) {
        // Buffer offline packets separately from live state. This lets the online transition
        // recover immediately without exposing the previous match through chat or tooltips.
        client.pendingGsi = req.body
        client.pendingGsiUpdatedAt = Date.now()
        replyDiscarded(res, 'offline')
        return false
      }

      client.gsi = req.body
      client.gsiUpdatedAt = Date.now()
      client.pendingGsi = undefined
      client.pendingGsiUpdatedAt = undefined
      return true
    }

    invalidTokens.add(token)
    replyDiscarded(res, 'invalid')
    return false
  } catch (error) {
    logger.info('[GSI] Error checking auth', {
      error: error instanceof Error ? error.name : 'unknown',
    })
    invalidTokens.add(token)
    replyDiscarded(res, 'invalid')
    return false
  } finally {
    pendingCheckAuth.delete(token)
  }
}
