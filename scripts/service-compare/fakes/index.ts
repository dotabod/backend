import { once } from 'node:events'
import type { Server } from 'node:http'

import { asText } from '../json.js'
import type { Row } from '../json.js'
import { Recorder } from '../recorder.js'
import { Database } from './database.js'
import { serveEventSub } from './eventsub.js'
import { serveJson } from './http.js'
import type { Call, Reply } from './http.js'
import { answerRest } from './postgrest.js'
import { serveRealtime } from './realtime.js'
import { serveSocket } from './sockets.js'
import type { Answer } from './sockets.js'
import { serveSteam } from './steam.js'
import { Twitch } from './twitch.js'
import { Upstreams } from './upstreams.js'
import { VisionUpstreams } from './vision.js'

const HTTP_PORT = 8080
const VERSION = 'compare'

const listen = async (server: Server, port: number, address: string): Promise<void> => {
  server.listen(port, address)
  await once(server, 'listening')
}

const idsOf = (row: Row): string[] =>
  [row.userId, row.user_id, row.id, row.providerAccountId].map((id) => asText(id ?? ''))

/** Starts every fake on one address. Services reach them under the name `fakes`. */
export const startFakes = async (address: string) => {
  const recorder = new Recorder()
  const database = new Database()
  const twitch = new Twitch(recorder)
  const upstreams = new Upstreams(recorder)
  const vision = new VisionUpstreams(recorder)
  /** While set, every database request gets this reply. */
  let databaseOutage: Reply | null = null

  database.onChange(({ kind, old, record, set, table }) => {
    const row = kind === 'DELETE' ? old : record
    recorder.add('database', `${kind} ${table}`, { row, set }, idsOf(row))
  })

  const answer = (call: Call): Reply | null => {
    if (call.path.startsWith('/rest/v1/')) {
      return databaseOutage ?? answerRest(database, call)
    }
    if (call.path.startsWith('/helix/')) {
      return twitch.answer(call)
    }
    if (call.path.startsWith('/oauth2/')) {
      return twitch.answerAuth(call)
    }
    if (call.path.startsWith('/push/')) {
      const { msg, status } = Object.fromEntries(call.query)
      recorder.add('heartbeat', call.path, { msg, status })
      return { body: { ok: true }, status: 200 }
    }
    return vision.answer(call, `http://fakes:${HTTP_PORT}`) ?? upstreams.answer(call)
  }

  const failures: string[] = []
  const http = serveJson(answer, (failure) => {
    failures.push(failure)
  })
  const realtime = serveRealtime(http, database)
  const eventsub = serveEventSub(http, recorder, `ws://fakes:${HTTP_PORT}/eventsub`)
  const steamNetwork = serveSteam(http, recorder, `fakes:${HTTP_PORT}`)
  const version: [string, Answer] = ['getVersion', () => [VERSION]]
  const chat = serveSocket('twitch-chat', recorder, new Map([version]))
  const eventAnswers = new Map([version])
  const events = serveSocket('twitch-events', recorder, eventAnswers)
  eventAnswers.set('getConduitData', () => {
    events.emit('conduitData', { conduitId: asText(twitch.conduits[0].id) })
    return null
  })
  const steamAnswers = new Map([version])
  const steam = serveSocket('steam', recorder, steamAnswers)

  await Promise.all([
    listen(http, HTTP_PORT, address),
    listen(chat.http, 5005, address),
    listen(events.http, 5015, address),
    listen(steam.http, 5035, address),
  ])

  return {
    chat,
    close: (): void => {
      for (const { http: server, server: sockets } of [chat, events, steam]) {
        sockets.disconnectSockets(true)
        server.close()
      }
      realtime.drop()
      eventsub.close(1000)
      steamNetwork.disconnect()
      http.close()
      http.closeAllConnections()
    },
    database,
    events,
    eventsub,
    failDatabase: (reply: Reply | null): void => {
      databaseOutage = reply
    },
    /** Requests that a fake could not answer. Any of them makes a comparison worthless. */
    failures,
    realtime,
    recorder,
    /** Replies of the steam service by event name. */
    steam: Object.assign(steam, { answers: steamAnswers }),
    steamNetwork,
    twitch,
    upstreams,
    vision,
  }
}

export type Fakes = Awaited<ReturnType<typeof startFakes>>
