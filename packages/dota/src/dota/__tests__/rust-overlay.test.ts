/// <reference lib="es2024.promise" />
// Connects the real Socket.IO client, as overlays use it, to the Rust server. CI builds the
// server in the Rust job, which then runs this file with RUST_OVERLAY_SERVER set.
import { spawn } from 'node:child_process'
import type { ChildProcess } from 'node:child_process'
import { once } from 'node:events'

import { io } from 'socket.io-client'
import type { Socket } from 'socket.io-client'
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'
import { z } from 'zod'

const binary = process.env.RUST_OVERLAY_SERVER ?? ''
const sockets: Socket[] = []
let server: ChildProcess
let url: string

interface Auth {
  client?: string
  token?: number | string
  twitchId?: string
}

// Resolves with the arguments of the next event.
const received = async function received(socket: Socket, event: string): Promise<unknown[]> {
  const result = Promise.withResolvers<unknown[]>()
  socket.once(event, (...args: unknown[]) => {
    result.resolve(args)
  })
  return await result.promise
}

const heartbeats = async function heartbeats(socket: Socket): Promise<number> {
  const reply: unknown = await socket.emitWithAck('request-wl', {})
  return z.object({ seen: z.number() }).parse(reply).seen
}

const connect = function connect(auth: Auth, transport = 'websocket'): Socket {
  const socket = io(url, { auth, forceNew: true, reconnection: false, transports: [transport] })
  sockets.push(socket)
  return socket
}

describe.skipIf(binary === '')('rust overlay server', () => {
  beforeAll(async () => {
    server = spawn(binary, { stdio: ['ignore', 'pipe', 'inherit'] })
    const { stdout } = server
    if (stdout === null) {
      throw new Error('The server has no output')
    }
    const output: unknown[] = await once(stdout, 'data')
    url = `http://127.0.0.1:${String(output[0]).trim()}`
  })

  afterEach(() => {
    for (const socket of sockets.splice(0)) {
      socket.disconnect()
    }
  })

  afterAll(() => {
    server.kill()
  })

  it.each(['websocket', 'polling'])(
    'sends the state to a new overlay over %s',
    async (transport) => {
      const socket = connect({ token: 'token' }, transport)
      const events = ['block', 'notable-players', 'update-wl']
      const states = await Promise.all(events.map(async (event) => await received(socket, event)))

      expect(states).toStrictEqual([[{ type: 'playing' }], [[]], [[{ win: 1 }], null, 30]])
    }
  )

  it.each<Auth>([{ token: 'unknown' }, { token: 42 }, {}, { client: 'win-loss', twitchId: '7' }])(
    'refuses %j',
    async (auth) => {
      const [error] = await received(connect(auth), 'connect_error')

      expect(error).toHaveProperty('message', 'Invalid token')
    }
  )

  it('answers a dashboard preview but not other periods for a public profile', async () => {
    const preview = connect({ client: 'win-loss', token: 'token' })
    const profile = connect({ client: 'profile-wl', twitchId: '7' })
    const request = { statsDays: 30 }

    await expect(preview.emitWithAck('request-wl', request)).resolves.toMatchObject({ days: 30 })
    await expect(profile.emitWithAck('request-wl', request)).resolves.toStrictEqual({
      error: 'Stats window overrides are only available in settings',
    })
    await expect(profile.emitWithAck('request-wl', null)).resolves.toHaveProperty('seen')
  })

  it('sends records to profiles without giving them the overlay events', async () => {
    const profile = connect({ client: 'profile-wl', twitchId: '7' })
    const names: string[] = []
    profile.onAny((name: string) => {
      names.push(name)
    })
    await received(profile, 'connect')
    const record = received(profile, 'update-wl')
    connect({ token: 'token' })
    await record

    expect(names).toStrictEqual(['update-wl'])
  })

  it('lets the setup wizard probe a connected overlay', async () => {
    const overlay = connect({ token: 'token' })
    await received(overlay, 'block')
    const probe = received(overlay, 'diagnostic-overlay-probe')
    const wizard = connect({ client: 'setup-diagnostic', token: 'token' })

    await expect(received(wizard, 'diagnostic-ready')).resolves.toStrictEqual([{ status: 'ok' }])
    await expect(probe).resolves.toStrictEqual([])
  })

  it('counts overlay heartbeats', async () => {
    const preview = connect({ client: 'win-loss', token: 'token' })
    const overlay = connect({ token: 'token' })
    await received(overlay, 'block')
    const before = await heartbeats(preview)
    overlay.emit('diagnostic-heartbeat')

    await expect.poll(async () => await heartbeats(preview)).toBe(before + 1)
  })

  it('allows only known sites', async () => {
    const poll = `${url}/socket.io/?EIO=4&transport=polling`
    const allowed = await fetch(poll, { headers: { Origin: 'https://dotabod.com' } })
    const other = await fetch(poll, { headers: { Origin: 'https://example.com' } })

    expect(allowed.headers.get('access-control-allow-origin')).toBe('https://dotabod.com')
    expect(other.headers.has('access-control-allow-origin')).toBeFalsy()
  })
})
