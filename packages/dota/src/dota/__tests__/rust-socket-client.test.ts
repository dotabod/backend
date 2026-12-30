/// <reference lib="es2024.promise" />
// Runs the Rust client against the real Socket.IO server, which the Steam and Twitch services
// use. The Rust job in CI builds the client and sets RUST_SOCKET_PROBE.
import { spawn } from 'node:child_process'
import type { ChildProcess } from 'node:child_process'

import { Server } from 'socket.io'
import type { Socket } from 'socket.io'
import { afterEach, beforeEach, describe, expect, it } from 'vitest'

const binary = process.env.RUST_SOCKET_PROBE ?? ''
const PORT = 20_000 + (process.pid % 20_000)
let io: Server
let probe: ChildProcess

const connection = async function connection(): Promise<Socket> {
  const result = Promise.withResolvers<Socket>()
  io.once('connection', result.resolve)
  return await result.promise
}

const received = async function received(socket: Socket, event: string): Promise<unknown[]> {
  const result = Promise.withResolvers<unknown[]>()
  socket.once(event, (...args: unknown[]) => {
    result.resolve(args)
  })
  return await result.promise
}

describe.skipIf(binary === '')('rust socket client', () => {
  beforeEach(() => {
    io = new Server(PORT, { pingInterval: 100, pingTimeout: 100 })
    probe = spawn(binary, [`ws://127.0.0.1:${PORT}`], { stdio: 'inherit' })
  })

  afterEach(async () => {
    probe.kill()
    await io.close()
  })

  it('delivers messages from before the connection and echoes events', async () => {
    const socket = await connection()

    await expect(received(socket, 'early')).resolves.toStrictEqual(['Борис'])

    const echo = received(socket, 'echo')
    socket.emit('msg', 'channel', { mod: true }, null)

    await expect(echo).resolves.toStrictEqual(['msg', 'channel', { mod: true }, null])
  })

  it('reads answers, errors and silence', async () => {
    const socket = await connection()
    socket.on(
      'question',
      (
        kind: string,
        reply: (error: string | null, data?: { item?: Buffer; rank: number }) => void
      ) => {
        if (kind === 'good') {
          reply(null, { rank: 5 })
        } else if (kind === 'bytes') {
          reply(null, { item: Buffer.from('ab-c'), rank: 5 })
        } else if (kind === 'bad') {
          reply('Steam not connected')
        }
      }
    )
    const ask = async (kind: string) => {
      const answer = received(socket, 'answer')
      socket.emit('ask', kind)
      return await answer
    }

    await expect(ask('good')).resolves.toStrictEqual([{ rank: 5 }])
    await expect(ask('bytes')).resolves.toMatchObject([{ rank: 5 }])
    await expect(ask('bad')).resolves.toStrictEqual([{ error: 'Steam not connected' }])
    await expect(ask('silent')).resolves.toStrictEqual([{ error: 'timed out' }])
  })

  it('answers pings and reconnects after a drop', async () => {
    const first = await connection()
    // Longer than the server waits for a pong.
    const echo = received(first, 'echo')
    setTimeout(() => {
      first.emit('still-here')
    }, 500)

    await expect(echo).resolves.toStrictEqual(['still-here'])

    const next = connection()
    first.disconnect(true)
    const second = await next
    const again = received(second, 'echo')
    second.emit('back')

    await expect(again).resolves.toStrictEqual(['back'])
  })
})
