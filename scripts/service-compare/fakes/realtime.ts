import type { Server } from 'node:http'

import { z } from 'zod'

import type { Json } from '../json.js'
import { WebSocketServer } from '../packages.js'
import type { Change, Database } from './database.js'

const messageSchema = z.object({
  event: z.string(),
  join_ref: z.string().nullish(),
  payload: z.json(),
  ref: z.string().nullish(),
  topic: z.string(),
})
const joinSchema = z.object({
  config: z.object({
    postgres_changes: z
      .array(z.object({ event: z.string(), schema: z.string(), table: z.string() }))
      .default([]),
  }),
})
type Message = z.infer<typeof messageSchema>

// Version 2 of the protocol sends the same fields as a list.
const listSchema = z.tuple([
  z.string().nullable(),
  z.string().nullable(),
  z.string(),
  z.string(),
  z.json(),
])

const readFrame = (text: string): Message => {
  const list = listSchema.safeParse(JSON.parse(text))
  if (!list.success) {
    return messageSchema.parse(JSON.parse(text))
  }
  const [joinRef, ref, topic, event, payload] = list.data
  return { event, join_ref: joinRef, payload, ref, topic }
}

const writeFrame = (message: Message, listed: boolean): string => {
  const { event, payload, topic } = message
  const joinRef = message.join_ref ?? null
  const ref = message.ref ?? null
  const frame: Json = listed
    ? [joinRef, ref, topic, event, payload]
    : { event, join_ref: joinRef, payload, ref, topic }
  return JSON.stringify(frame)
}

interface Subscription {
  event: string
  id: number
  schema: string
  table: string
}

const describeChange = (change: Change, subscriptions: Subscription[]): Json | null => {
  const { kind, old, record, table } = change
  const ids = subscriptions
    .filter((wanted) => wanted.table === table && ['*', kind].includes(wanted.event))
    .map(({ id }) => id)
  const data = {
    columns: [],
    commit_timestamp: new Date().toISOString(),
    errors: null,
    old_record: old,
    record,
    schema: 'public',
    table,
    type: kind,
  }
  return ids.length === 0 ? null : { data, ids }
}

/** Sends database changes over the Phoenix channel protocol, as Supabase Realtime does. */
export const serveRealtime = (server: Server, database: Database) => {
  const sockets = new WebSocketServer({ noServer: true })
  const channels = new Map<string, (change: Change) => void>()
  let connections = 0
  let joins = 0

  database.onChange((change) => {
    for (const publish of channels.values()) {
      publish(change)
    }
  })

  sockets.on('connection', (socket, request) => {
    const listed = request.url?.includes('vsn=1.0.0') !== true
    connections += 1
    const connection = `${connections} `
    const send = (message: Message) => {
      socket.send(writeFrame(message, listed))
    }
    socket.on('close', () => {
      for (const key of channels.keys()) {
        if (key.startsWith(connection)) {
          channels.delete(key)
        }
      }
    })
    socket.on('message', (data: Buffer) => {
      const message = readFrame(data.toString())
      const { payload, topic } = message
      const reply = (response: Json) => {
        send({ ...message, event: 'phx_reply', payload: { response, status: 'ok' } })
      }
      if (message.event !== 'phx_join') {
        if (message.event === 'phx_leave') {
          channels.delete(connection + topic)
        }
        reply({})
        return
      }
      const { config } = joinSchema.parse(payload)
      const wanted = config.postgres_changes.map((change, index) => ({ ...change, id: index + 1 }))
      channels.set(connection + topic, (change) => {
        const described = describeChange(change, wanted)
        if (described !== null) {
          send({ event: 'postgres_changes', payload: described, topic })
        }
      })
      joins += 1
      reply({ postgres_changes: wanted })
    })
  })

  server.on('upgrade', (request, connection, head) => {
    if (request.url?.startsWith('/realtime/v1/websocket') === true) {
      sockets.handleUpgrade(request, connection, head, (socket) => {
        sockets.emit('connection', socket, request)
      })
    }
  })

  return {
    /** Drops every connection, as a restart of the server would. */
    drop: (): void => {
      for (const socket of sockets.clients) {
        socket.terminate()
      }
    },
    joinCount: (): number => joins,
  }
}
