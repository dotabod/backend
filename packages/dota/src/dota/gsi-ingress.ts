import type { IncomingMessage, RequestListener, ServerResponse } from 'node:http'

import { replyGsi } from './gsi-response.js'
import type { AuthenticatedGsiPacket } from './validate-token.js'

export const GSI_BODY_LIMIT = 1024 * 1024

type PacketHandler = (
  req: IncomingMessage,
  res: ServerResponse,
  packet: AuthenticatedGsiPacket
) => void

const parsePacket = function parsePacket(bytes: Buffer): AuthenticatedGsiPacket | undefined {
  const text = bytes.toString('utf8')
  try {
    // Match express.json's UTF-8 BOM handling and strict object/array policy.
    const value: unknown = JSON.parse(text.charCodeAt(0) === 0xfeff ? text.slice(1) : text)
    if (value !== null && typeof value === 'object') {
      // SAFETY: Same wire type as the Express route. Authentication still runs on every packet.
      return value as AuthenticatedGsiPacket
    }
  } catch {
    // SyntaxError can contain part of the packet, including the auth token.
    return undefined
  }
  return undefined
}

const readPacket = function readPacket(
  req: IncomingMessage,
  res: ServerResponse,
  length: number,
  handle: PacketHandler
): void {
  let first: Buffer | undefined
  let rest: Buffer[] | undefined
  let received = 0
  const collect = (chunk: Buffer) => {
    // Node frames the request using Content-Length. Most packets fit in one
    // chunk. For split packets decode once so split UTF-8 characters survive.
    received += chunk.length
    if (received > length) {
      req.destroy()
      return
    }
    if (first === undefined) {
      first = chunk
    } else {
      rest ??= [first]
      rest.push(chunk)
    }
  }
  const discard = () => {
    req.off('data', collect)
    first = undefined
    rest = undefined
  }
  req.once('error', discard)
  req.once('end', () => {
    const bytes = rest === undefined ? first : Buffer.concat(rest, received)
    const packet =
      req.complete && received === length && bytes !== undefined ? parsePacket(bytes) : undefined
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
    const { headers } = req
    const length = Number(headers['content-length'])
    // Delegate before reading a byte. Express owns CORS, compression, alternate
    // encodings, chunked requests, size errors and every other route.
    if (
      req.method !== 'POST' ||
      req.url !== '/' ||
      headers.origin !== undefined ||
      headers['content-type'] !== 'application/json' ||
      headers['content-encoding'] !== undefined ||
      headers['transfer-encoding'] !== undefined ||
      !Number.isSafeInteger(length) ||
      length <= 0 ||
      length > GSI_BODY_LIMIT
    ) {
      fallback(req, res)
      return
    }
    readPacket(req, res, length, handle)
  }
}
