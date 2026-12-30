/// <reference lib="es2024.promise" />
// Sends the requests that the Rust service is tested with to the real server, so both keep
// giving the same replies. Supabase is replaced at the HTTP level.
import { request } from 'node:http'
import type { IncomingMessage } from 'node:http'
import { text as readText } from 'node:stream/consumers'

import axios from 'axios'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'

import cases from '../../../../dota-rs/data/http_replies.json' with { type: 'json' }
import { createSocketClientStub } from '../../__tests__/shared-mocks'

// Read while shared-utils loads, which is before the lines below run.
vi.hoisted(() => {
  process.env.TWITCH_CLIENT_ID = 'test'
  process.env.TWITCH_CLIENT_SECRET = 'test'
})
vi.stubEnv('DEEPL_KEY', 'unused')
vi.stubGlobal('fetch', async (input: string | URL | Request, init?: RequestInit) => {
  const { url } = new Request(input, init)
  return await Promise.resolve(
    url.includes('userId=eq.known')
      ? Response.json({ providerAccountId: '7' })
      : Response.json({ code: 'PGRST116', message: 'no rows' }, { status: 406 })
  )
})
vi.spyOn(axios, 'get').mockResolvedValue({ data: { patches: [] } })

const { steamSocket, twitchChat, twitchEvents } = await import('../../steam/ws')
const { twitchEvent } = await import('../../twitch/index')
await import('../gsi-handler')
const { createGSIHandler } = await import('../gsi-handler-factory')
const { gsiHandlers } = await import('../lib/consts')
const { default: GSIServer } = await import('../gsi-server')

// These describe the connection, not the reply.
const CONNECTION_HEADERS = new Set(['connection', 'date', 'keep-alive'])
// A name would wait behind the lookups of the other services, which are not running.
const SERVER = { agent: false, host: '127.0.0.1', port: 5120 }
const { io } = new GSIServer()

const send = async function send(testCase: (typeof cases)[number]) {
  const { base64, body = '', headers, method, path, times = 1 } = testCase
  const content =
    base64 === undefined ? Buffer.from(body.repeat(times)) : Buffer.from(base64, 'base64')
  const answered = Promise.withResolvers<IncomingMessage>()
  const options = { ...SERVER, headers: { ...headers }, method, path }
  const outgoing = request(options, answered.resolve)
  outgoing.once('error', answered.reject)
  if (method === 'POST') {
    outgoing.setHeader('content-length', content.length)
  }
  outgoing.end(content)
  const response = await answered.promise
  const reply = Object.fromEntries(
    Object.entries(response.headers).filter(([name]) => !CONNECTION_HEADERS.has(name))
  )
  return { reply, status: response.statusCode, text: await readText(response) }
}

describe('replies shared with the Rust service', () => {
  beforeAll(() => {
    for (const socket of [steamSocket, twitchChat, twitchEvents, twitchEvent]) {
      socket.disconnect()
    }
    const client = createSocketClientStub({ stream_online: true, token: 'live' })
    gsiHandlers.set(client.token, createGSIHandler(client))
  })

  afterAll(async () => {
    await io.close()
  })

  it.each(cases)('$name', async (testCase) => {
    const { reply, status, text } = await send(testCase)

    expect({ reply, status }).toStrictEqual({ reply: testCase.reply, status: testCase.status })
    expect(text).toBe(testCase.text ?? text)
  })
})
