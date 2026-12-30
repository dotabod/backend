/// <reference lib="es2024.promise" />
// Connects the real Socket.IO client, as twitch-chat and dota use it, to the Rust server. CI
// builds the server in the Rust job, which then runs this file with RUST_EVENTS_SERVER set.
import { spawn } from 'node:child_process'
import type { ChildProcess } from 'node:child_process'
import { once } from 'node:events'

import { io } from 'socket.io-client'
import type { Socket } from 'socket.io-client'
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'

const binary = process.env.RUST_EVENTS_SERVER ?? ''
const sockets: Socket[] = []
let server: ChildProcess
let url: string

const connect = function connect(transport: string): Socket {
  const socket = io(url, { forceNew: true, transports: [transport] })
  sockets.push(socket)
  return socket
}

describe.skipIf(binary === '')('rust events server', () => {
  beforeAll(async () => {
    const env = { ...process.env, COMMIT_HASH: 'abc123' }
    server = spawn(binary, { env, stdio: ['ignore', 'pipe', 'inherit'] })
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
    'answers a client that asks for the conduit before it is connected over %s',
    async (transport) => {
      const socket = connect(transport)
      const answer = Promise.withResolvers<unknown>()
      socket.on('conduitData', answer.resolve)
      socket.emit('getConduitData', { forceRefresh: false })

      await expect(answer.promise).resolves.toStrictEqual({ conduitId: 'conduit-1' })
    }
  )

  it('acknowledges the version with one argument', async () => {
    const answer = Promise.withResolvers<unknown[]>()
    connect('websocket').emit('getVersion', (...args: unknown[]) => {
      answer.resolve(args)
    })

    await expect(answer.promise).resolves.toStrictEqual(['abc123'])
  })

  it('allows any site', async () => {
    const poll = `${url}/socket.io/?EIO=4&transport=polling`
    const response = await fetch(poll, { headers: { Origin: 'https://example.com' } })

    expect(response.headers.get('access-control-allow-origin')).toBe('*')
  })
})
