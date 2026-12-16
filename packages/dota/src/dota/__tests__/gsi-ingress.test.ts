import { once } from 'node:events'
import { createServer, IncomingMessage, ServerResponse } from 'node:http'
import { Socket } from 'node:net'

import cors from 'cors'
import express from 'express'
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { z } from 'zod'

import { createGsiListener, GSI_BODY_LIMIT } from '../gsi-ingress.js'
import { replyGsi } from '../gsi-response.js'
import type { AuthenticatedGsiPacket } from '../validate-token.js'

const origin = 'https://dotabod.com'
const json = { 'Content-Type': 'application/json' }
const packets = vi.fn<(body: AuthenticatedGsiPacket) => void>()
const fallback = express()
fallback.disable('x-powered-by')
fallback.use(cors({ origin: [origin] }))
fallback.use(express.json({ limit: GSI_BODY_LIMIT }))
fallback.post('/', (_req, res) => {
  res.setHeader('X-Fallback', 'yes')
  replyGsi(res, 'offline')
})
fallback.get('/', (_req, res) => {
  res.send('healthy')
})
const listen = createGsiListener(
  (req, res) => {
    fallback(req, res)
  },
  (_req, res, body) => {
    packets(body)
    replyGsi(res, 'ok')
  }
)
const server = createServer(listen)
let url: string

const makePost = function makePost(length: number): IncomingMessage {
  const req = new IncomingMessage(new Socket())
  req.url = '/'
  req.method = 'POST'
  req.headers = { 'content-length': String(length), 'content-type': 'application/json' }
  return req
}

describe(createGsiListener, () => {
  beforeAll(async () => {
    await once(server.listen(0, '127.0.0.1'), 'listening')
    const { port } = z.object({ port: z.number() }).parse(server.address())
    url = `http://127.0.0.1:${port}/`
  })

  beforeEach(() => {
    packets.mockClear()
  })

  afterAll(async () => {
    const closed = once(server, 'close')
    server.close()
    await closed
  })

  it('parses a BOM and preserves the exact response on a real POST', async () => {
    const body = { auth: { token: 'test' }, player: { name: 'Борис' } }
    const result = await fetch(url, {
      body: `\uFEFF${JSON.stringify(body)}`,
      headers: json,
      method: 'POST',
    })

    expect(packets).toHaveBeenCalledExactlyOnceWith(body)
    expect(result.status).toBe(200)
    expect(Object.fromEntries(result.headers)).toMatchObject({
      'content-length': '15',
      'content-type': 'application/json; charset=utf-8',
      vary: 'Origin',
    })
    expect(result.headers.has('x-powered-by')).toBeFalsy()
    await expect(result.text()).resolves.toBe('{"status":"ok"}')
  })

  it('decodes fragmented UTF-8 once and releases the data listener before dispatch', () => {
    const body = { auth: { token: 'test' }, player: { name: '👋' } }
    const bytes = Buffer.from(JSON.stringify(body))
    const boundary = bytes.indexOf('👋') + 1
    const req = makePost(bytes.length)
    listen(req, new ServerResponse(req))
    req.emit('data', bytes.subarray(0, boundary))
    req.emit('data', bytes.subarray(boundary))
    req.complete = true
    req.emit('end')

    expect(packets).toHaveBeenCalledExactlyOnceWith(body)
    expect(req.listenerCount('data')).toBe(0)
    req.destroy()
  })

  it('does not dispatch a truncated request even when the prefix is valid JSON', () => {
    const req = makePost(5)
    listen(req, new ServerResponse(req))
    req.emit('data', Buffer.from('{}'))
    req.emit('error', new Error('aborted'))
    req.emit('end')

    expect(packets).not.toHaveBeenCalled()
    expect(req.listenerCount('data')).toBe(0)
    req.destroy()
  })

  it.each(['null', '42', '"test"', '{"auth":{"token":"private"}'])(
    'rejects invalid or scalar JSON (%s)',
    async (body) => {
      const result = await fetch(url, { body, headers: json, method: 'POST' })

      expect(result.status).toBe(400)
      await expect(result.text()).resolves.not.toContain('private')
      expect(packets).not.toHaveBeenCalled()
    }
  )

  it('keeps CORS and the normal parser for browser requests', async () => {
    const result = await fetch(url, {
      body: '{}',
      headers: { ...json, Origin: origin },
      method: 'POST',
    })

    expect(result.headers.get('access-control-allow-origin')).toBe(origin)
    expect(result.headers.get('x-fallback')).toBe('yes')
    expect(result.headers.get('content-length')).toBe('26')
    await expect(result.text()).resolves.toBe('{"error":"Stream offline"}')
    expect(packets).not.toHaveBeenCalled()
  })

  it('accepts a request at the exact byte limit', async () => {
    const body = '{"auth":{"token":"test"}}'.padEnd(GSI_BODY_LIMIT)
    const result = await fetch(url, { body, headers: json, method: 'POST' })

    expect(result.status).toBe(200)
    expect(packets).toHaveBeenCalledExactlyOnceWith({ auth: { token: 'test' } })
    await expect(result.text()).resolves.toBe('{"status":"ok"}')
  })

  it('leaves health checks and size errors to Express', async () => {
    const result = await fetch(url)
    const oversized = await fetch(url, {
      body: ' '.repeat(GSI_BODY_LIMIT + 1),
      headers: json,
      method: 'POST',
    })

    await expect(result.text()).resolves.toBe('healthy')
    expect(oversized.status).toBe(413)
    expect(packets).not.toHaveBeenCalled()
  })

  it.each([
    { 'content-encoding': 'gzip' },
    { 'transfer-encoding': 'chunked' },
    { 'content-type': 'application/json; charset=utf-8' },
    { 'content-type': 'application/x-www-form-urlencoded' },
    { 'content-length': '0' },
    { 'content-length': String(GSI_BODY_LIMIT + 1) },
  ])('delegates %j without touching the stream', (headers) => {
    const delegate = vi.fn<() => void>()
    const req = makePost(2)
    Object.assign(req.headers, headers)
    const res = new ServerResponse(req)
    createGsiListener(delegate, vi.fn<() => void>())(req, res)

    expect(delegate).toHaveBeenCalledExactlyOnceWith(req, res)
    expect(req.listenerCount('data')).toBe(0)
    req.destroy()
  })
})
