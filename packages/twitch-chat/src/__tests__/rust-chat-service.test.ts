/// <reference lib="es2024.promise" />
// Runs the whole Rust program between the real Socket.IO client, as dota uses it, and the real
// Socket.IO server, as twitch-events uses it. CI builds the program in the Rust job, which then
// runs this file with RUST_CHAT_SERVICE set.
import { spawn } from 'node:child_process'
import type { ChildProcess } from 'node:child_process'
import { once } from 'node:events'
import { createServer } from 'node:http'
import type { IncomingMessage, Server as HttpServer, ServerResponse } from 'node:http'
import { text as readText } from 'node:stream/consumers'

import { Server } from 'socket.io'
import { io } from 'socket.io-client'
import type { Socket } from 'socket.io-client'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import { WebSocketServer } from 'ws'
import type { WebSocket } from 'ws'

const binary = process.env.RUST_CHAT_SERVICE ?? ''
const SERVICE_URL = 'http://127.0.0.1:5005'
const WEB_PORT = 5101
const EVENTSUB_PORT = 5102
const env = {
  COMMIT_HASH: 'abc123',
  DB_SECRET: 'secret',
  DB_URL: `http://127.0.0.1:${WEB_PORT}`,
  EVENTSUB_URL: `ws://127.0.0.1:${EVENTSUB_PORT}`,
  HOST_TWITCH_EVENTS: '127.0.0.1',
  TWITCH_API_URL: `http://127.0.0.1:${WEB_PORT}/helix`,
  TWITCH_AUTH_URL: `http://127.0.0.1:${WEB_PORT}/auth`,
  TWITCH_BOT_PROVIDERID: '999',
  TWITCH_CLIENT_ID: 'client',
  TWITCH_CLIENT_SECRET: 'secret',
}
const answers = new Map([
  ['/auth/token', '{"access_token":"app","expires_in":5000000}'],
  ['/helix/chat/messages', '{"data":[{"is_sent":true,"message_id":"1"}]}'],
  ['/rest/v1/accounts', '[{"requires_refresh":false,"userId":"user"}]'],
])
const requests: { body: string; path: string }[] = []
const received: unknown[][] = []
let web: HttpServer
let events: Server
let eventsub: WebSocketServer
let twitch: WebSocket
let dota: Socket
let service: ChildProcess

const answer = async function answer(
  request: IncomingMessage,
  response: ServerResponse
): Promise<void> {
  const [path] = (request.url ?? '').split('?')
  requests.push({ body: await readText(request), path })
  response.statusCode = path.endsWith('/shards') ? 202 : 200
  response.end(answers.get(path) ?? '{"data":[],"errors":[]}')
}

describe.skipIf(binary === '')('rust chat service', () => {
  beforeAll(async () => {
    // Already trying to connect when the port opens.
    dota = io(SERVICE_URL, { reconnectionDelay: 5, reconnectionDelayMax: 5 })
    dota.on('msg', (...args: unknown[]) => {
      received.push(args)
    })
    dota.emit('say', '1', 'early', null)

    web = createServer((request, response) => {
      void answer(request, response)
    }).listen(WEB_PORT)
    events = new Server(5015)
    events.on('connection', (socket) => {
      socket.on('getConduitData', () => {
        socket.emit('conduitData', { conduitId: 'conduit' })
      })
    })
    const connection = Promise.withResolvers<WebSocket>()
    eventsub = new WebSocketServer({ port: EVENTSUB_PORT })
    eventsub.on('connection', connection.resolve)
    service = spawn(binary, { env, stdio: ['ignore', 'ignore', 'inherit'] })
    twitch = await connection.promise
    const session = { id: 'session', keepalive_timeout_seconds: 30 }
    const metadata = { message_id: '1', message_type: 'session_welcome' }
    twitch.send(JSON.stringify({ metadata, payload: { session } }))
  })

  afterAll(async () => {
    dota.close()
    service.kill('SIGKILL')
    eventsub.close()
    web.close()
    await events.close()
  })

  it('delivers what dota sent before the service was up', async () => {
    const message = { broadcaster_id: '1', message: 'early', sender_id: '999' }
    await vi.waitFor(() => {
      expect(requests).toContainEqual({
        body: JSON.stringify(message),
        path: '/helix/chat/messages',
      })
    })
  })

  it('points the conduit at its session', async () => {
    const shard = { id: 0, transport: { method: 'websocket', session_id: 'session' } }
    await vi.waitFor(() => {
      expect(requests).toContainEqual({
        body: JSON.stringify({ conduit_id: 'conduit', shards: [shard] }),
        path: '/helix/eventsub/conduits/shards',
      })
    })
  })

  it('relays chat to the JavaScript client', async () => {
    const event = {
      badges: [{ id: '1', info: '', set_id: 'moderator' }],
      broadcaster_user_id: '1',
      broadcaster_user_login: 'streamer',
      chatter_user_id: '2',
      chatter_user_login: 'viewer',
      message: { text: '!mmr "ё" 😀' },
      message_id: 'message',
      reply: null,
      source_message_id: null,
    }
    const type = 'channel.chat.message'
    const notification = { message_id: '2', message_type: 'notification', subscription_type: type }
    const payload = { event, subscription: { type } }
    twitch.send(JSON.stringify({ metadata: notification, payload }))
    const userInfo = { isBroadcaster: false, isMod: true, isSubscriber: false, userId: '2' }
    const metadata = {
      channelId: '1',
      commandMessageId: 'message',
      messageId: 'message',
      userInfo,
    }
    await vi.waitFor(() => {
      expect(received).toStrictEqual([['streamer', 'viewer', '!mmr "ё" 😀', metadata]])
    })
  })

  it.each(['websocket', 'polling'])('acknowledges its version over %s', async (transport) => {
    const socket = io(SERVICE_URL, { forceNew: true, transports: [transport] })
    const version = Promise.withResolvers<unknown[]>()
    socket.emit('getVersion', (...args: unknown[]) => {
      version.resolve(args)
    })

    await expect(version.promise).resolves.toStrictEqual(['abc123'])
    socket.close()
  })

  it('allows any site', async () => {
    const poll = `${SERVICE_URL}/socket.io/?EIO=4&transport=polling`
    const response = await fetch(poll, { headers: { Origin: 'https://example.com' } })
    expect(response.headers.get('access-control-allow-origin')).toBe('*')
  })

  it('fails without the ID of the bot', async () => {
    const broken = spawn(binary, { env: { ...env, TWITCH_BOT_PROVIDERID: '' }, stdio: 'ignore' })
    await expect(once(broken, 'exit')).resolves.toStrictEqual([1, null])
  })

  it('stops at once when asked to', async () => {
    const exit = once(service, 'exit')
    service.kill('SIGTERM')
    await expect(exit).resolves.toStrictEqual([0, null])
  })
})
