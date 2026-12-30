import type { Server } from 'node:http'
import { createServer } from 'node:http'

import { z } from 'zod'

import type { Json } from '../json.js'
import { SocketServer } from '../packages.js'
import type { Recorder } from '../recorder.js'

export type Answer = (args: Json[]) => Json[] | null

type Acknowledge = (...args: Json[]) => void

const argsSchema = z.array(z.unknown())
const acknowledgeSchema = z.custom<Acknowledge>(
  (value) => value instanceof Object && 'call' in value
)

/** Every text and number in the arguments, because any of them can be an ID. */
const collectIds = (value: Json): string[] =>
  value instanceof Object ? Object.values(value).flatMap(collectIds) : [String(value)]

/** A Socket.IO server in the place of another service. It records and answers what it gets. */
export const serveSocket = (name: string, recorder: Recorder, answers: Map<string, Answer>) => {
  const http: Server = createServer()
  const server = new SocketServer(http, { transports: ['websocket', 'polling'] })
  let connections = 0

  server.on('connection', (socket) => {
    connections += 1
    socket.onAny((event: string, ...given) => {
      const args = argsSchema.parse(given)
      const acknowledge = acknowledgeSchema.safeParse(args.at(-1)).data
      const values = z.array(z.json()).parse(acknowledge === undefined ? args : args.slice(0, -1))
      if (event !== 'getVersion') {
        recorder.add(name, event, values, collectIds(values))
      }
      const answer = answers.get(event)?.(values) ?? null
      if (acknowledge !== undefined && answer !== null) {
        acknowledge(...answer)
      }
    })
  })

  return {
    connections: (): number => connections,
    emit: (event: string, ...args: Json[]): void => {
      server.emit(event, ...args)
    },
    http,
    isConnected: (): boolean => server.engine.clientsCount > 0,
    server,
  }
}
