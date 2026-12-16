import type { IncomingMessage, RequestListener, ServerResponse } from 'node:http'

import { z } from 'zod'

import { replyGsi } from './gsi-response.js'
import type { AuthenticatedGsiPacket } from './validate-token.js'

export const GSI_BODY_LIMIT = 1024 * 1024

type PacketHandler = (
  req: IncomingMessage,
  res: ServerResponse,
  packet: AuthenticatedGsiPacket
) => void

// This is the same shallow wire contract as express.json({ strict: true }).
// Preserve optional and unknown game fields. Token validation follows on both paths.
const packetEnvelope = z.custom<AuthenticatedGsiPacket>((value) => value instanceof Object)

const parsePacket = function parsePacket(bytes: Buffer): AuthenticatedGsiPacket | undefined {
  const text = bytes.toString('utf-8')
  try {
    const value: unknown = JSON.parse(text.startsWith('\uFEFF') ? text.slice(1) : text)
    return packetEnvelope.safeParse(value).data
  } catch {
    // SyntaxError can contain part of the packet, including the auth token.
    return undefined
  }
}

const readPacket = function readPacket(
  req: IncomingMessage,
  res: ServerResponse,
  length: number,
  handle: PacketHandler
): void {
  let first: Buffer | null = null
  let rest: Buffer[] | null = null
  let received = 0
  const collect = (chunk: Buffer) => {
    // Node frames the request using Content-Length. Most packets fit in one
    // chunk. For split packets decode once so split UTF-8 characters survive.
    received += chunk.length
    if (received > length) {
      req.destroy()
      return
    }
    if (first === null) {
      first = chunk
    } else {
      rest ??= [first]
      rest.push(chunk)
    }
  }
  const discard = () => {
    req.off('data', collect)
    first = null
    rest = null
  }
  req.once('error', discard)
  req.once('end', () => {
    const bytes = rest === null ? first : Buffer.concat(rest, received)
    const packet =
      req.complete && received === length && bytes !== null ? parsePacket(bytes) : undefined
    // The response can stay open for seconds. Release the raw body before auth.
    discard()
    req.off('error', discard)
    if (packet === undefined) {
      replyGsi(res, 'malformed')
      return
    }
    handle(req, res, packet)
  })
  req.on('data', collect)
}

export const createGsiListener = function createGsiListener(
  fallback: RequestListener,
  handle: PacketHandler
): RequestListener {
  return (req, res) => {
    if (req.method !== 'POST' || req.url !== '/') {
      fallback(req, res)
      return
    }
    const { headers } = req
    const length = Number(headers['content-length'])
    // Delegate before reading a byte. Express owns CORS, compression, alternate
    // encodings, chunked requests, size errors and every other route.
    if (
      headers.origin !== undefined ||
      headers['content-type'] !== 'application/json' ||
      headers['content-encoding'] !== undefined ||
      headers['transfer-encoding'] !== undefined
    ) {
      fallback(req, res)
      return
    }
    if (!Number.isSafeInteger(length) || length <= 0 || length > GSI_BODY_LIMIT) {
      fallback(req, res)
      return
    }
    readPacket(req, res, length, handle)
  }
}
