import type { Server } from 'node:http'

import type { Row } from '../json.js'
import { WebSocketServer } from '../packages.js'
import type { Recorder } from '../recorder.js'

/** The EventSub websocket that Twitch sends chat and stream events through. */
export const serveEventSub = (server: Server, recorder: Recorder, address: string) => {
  const sockets = new WebSocketServer({ noServer: true })
  let sessions = 0
  let messages = 0
  let refusals = 0
  let silent = false

  const send = (type: string, payload: Row, metadata: Row = {}): void => {
    messages += 1
    const message = JSON.stringify({
      metadata: {
        message_id: `event-${messages}`,
        message_timestamp: new Date().toISOString(),
        message_type: type,
        ...metadata,
      },
      payload,
    })
    // Twitch uses the newest connection.
    const current = [...sockets.clients].at(-1)
    current?.send(message)
  }

  sockets.on('connection', (socket, request) => {
    sessions += 1
    const id = `session-${sessions}`
    recorder.add('eventsub', 'connect', { path: request.url ?? '' })
    if (request.url?.includes('reconnect=') === true) {
      for (const old of sockets.clients) {
        if (old !== socket) {
          old.close(4004)
        }
      }
    }
    const time = new Date().toISOString()
    const details = { connected_at: time, reconnect_url: null, status: 'connected' }
    socket.send(
      JSON.stringify({
        metadata: { message_id: id, message_timestamp: time, message_type: 'session_welcome' },
        payload: { session: { ...details, id, keepalive_timeout_seconds: 10 } },
      })
    )
    socket.on('close', (code) => {
      recorder.add('eventsub', 'close', { code })
    })
  })

  const keepalive = setInterval(() => {
    if (!silent) {
      send('session_keepalive', {})
    }
  }, 5000)
  keepalive.unref()

  server.on('upgrade', (request, connection, head) => {
    if (request.url?.startsWith('/eventsub') !== true) {
      return
    }
    if (refusals > 0) {
      refusals -= 1
      recorder.add('eventsub', 'refused', {})
      connection.end('HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n')
      return
    }
    sockets.handleUpgrade(request, connection, head, (socket) => {
      sockets.emit('connection', socket, request)
    })
  })

  return {
    close: (code: number): void => {
      for (const socket of sockets.clients) {
        socket.close(code)
      }
    },
    connected: (): boolean => sockets.clients.size > 0,
    notify: (type: string, condition: Row, event: Row | null): void => {
      const subscription = { condition, id: 'subscription', status: 'enabled', type, version: '1' }
      const metadata = { subscription_type: type, subscription_version: '1' }
      send('notification', { event, subscription }, metadata)
    },
    reconnect: (): void => {
      const session = { id: `session-${sessions}`, keepalive_timeout_seconds: null }
      const url = `${address}?reconnect=${sessions}`
      send('session_reconnect', {
        session: { ...session, reconnect_url: url, status: 'reconnecting' },
      })
    },
    /** Refuses this many connections with status 429. */
    refuse: (count: number): void => {
      refusals = count
    },
    revoke: (type: string, condition: Row): void => {
      const subscription = { condition, id: 'subscription', type, version: '1' }
      send('revocation', { subscription: { ...subscription, status: 'authorization_revoked' } })
    },
    sessions: (): number => sessions,
    silence: (value: boolean): void => {
      silent = value
    },
  }
}
