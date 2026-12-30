/// <reference lib="es2024.promise" />
// Connects the real Socket.IO client, as dota uses it, to the Rust server. CI builds the server
// in the Rust job, which then runs this file with RUST_STEAM_SERVER set.
import { spawn } from 'node:child_process'
import type { ChildProcess } from 'node:child_process'
import { once } from 'node:events'

import { io } from 'socket.io-client'
import type { Socket } from 'socket.io-client'
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest'

const binary = process.env.RUST_STEAM_SERVER ?? ''
const sockets: Socket[] = []
let server: ChildProcess
let url: string

const connect = function connect(transport: string): Socket {
  const socket = io(url, { forceNew: true, transports: [transport] })
  sockets.push(socket)
  return socket
}

const ask = async function ask(socket: Socket, ...request: [string, ...unknown[]]) {
  const answer = Promise.withResolvers<unknown[]>()
  socket.emit(...request, (...args: unknown[]) => {
    answer.resolve(args)
  })
  return await answer.promise
}

describe.skipIf(binary === '')('rust steam server', () => {
  beforeAll(async () => {
    server = spawn(binary, { stdio: ['ignore', 'pipe', 'inherit'] })
    const { stdout } = server
    if (stdout === null) {
      throw new Error('The server has no output')
    }
    let output = ''
    while (!/^port \d+$/mu.test(output)) {
      // oxlint-disable-next-line no-await-in-loop -- The log lines come one after the other.
      const chunks: unknown[] = await once(stdout, 'data')
      output += String(chunks[0])
    }
    url = `http://127.0.0.1:${/^port (?<port>\d+)$/mu.exec(output)?.groups?.port ?? ''}`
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
    'sends the bytes and IDs of a card over %s',
    async (transport) => {
      const answer = await ask(connect(transport), 'getCard', 5)

      expect(answer).toMatchObject([
        null,
        {
          rank_tier: 80,
          slots: [
            {
              item: {
                item_id: { high: -1, low: -1, unsigned: true },
                serialized_item: { buffer: Buffer.from([0, 255, 7]), limit: 3 },
              },
              slot_id: 1,
            },
          ],
        },
      ])
    }
  )

  it('puts an error in the first argument', async () => {
    const answer = await ask(connect('websocket'), 'getRealTimeStats', { match_id: '1' })

    expect(answer).toStrictEqual(['Match not found', null])
  })

  it('acknowledges the version with one argument', async () => {
    await expect(ask(connect('websocket'), 'getVersion')).resolves.toStrictEqual(['abc123'])
  })
})
