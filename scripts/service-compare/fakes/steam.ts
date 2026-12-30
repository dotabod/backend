import type { Server } from 'node:http'
import { createRequire } from 'node:module'

import { z } from 'zod'

import { rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import { WebSocketServer } from '../packages.js'
import type { Recorder } from '../recorder.js'
import type { Reply } from './http.js'

const PROTOBUF = 0x80_00_00_00
const DOTA = 570
/** Message numbers of Steam and of the Dota game coordinator. */
const STEAM = { fromGc: 5453, logOn: 5514, loggedOn: 751, persona: 766, personas: 815, toGc: 5452 }
const GC = {
  card: 7534,
  cardReply: 7535,
  hello: 4006,
  matches: 8063,
  matchesReply: 8064,
  sourceTv: 8009,
  sourceTvReply: 8010,
  spectate: 7073,
  spectateReply: 7074,
  welcome: 4004,
}
const SESSION = 7
/** Recorded entries belong to the scenario that owns this ID. */
export const STEAM_SESSION = 'steam-session'
export const BOT_STEAM_ID = '76561198000000001'

const load = createRequire(new URL('../../../packages/steam/package.json', import.meta.url))

interface SteamType {
  decode: (data: Uint8Array) => Fields
  encode: (fields: Fields) => { finish: () => Uint8Array }
}
type Field = Fields | Fields[] | FieldValue
type FieldValue = Json | Uint8Array
/** A decoded message. Its 64-bit numbers are objects and its bytes are buffers. */
interface Fields {
  [name: string]: Field
}
interface DotaType {
  new (fields: Row): { toBuffer: () => Buffer }
  decode: (data: Uint8Array) => Fields
}

// The library builds each message type when it is first asked for.
const steamType = z.custom<() => SteamType>((value) => value instanceof Object && 'call' in value)
const steamSchema = z
  .object({
    CMsgClientLogonResponse: steamType,
    CMsgClientPersonaState: steamType,
    CMsgClientRequestFriendData: steamType,
    CMsgGCClient: steamType,
    CMsgProtoBufHeader: steamType,
  })
  .parse({ ...load('steam-user/protobufs/generated/_load.js') })
const dotaTypes = z.record(z.string(), z.custom<DotaType>())
let dota: z.infer<typeof dotaTypes> | null = null
/** Building the message types takes a moment, so it waits until something connects. */
const readDotaTypes = (): z.infer<typeof dotaTypes> => {
  dota ??= dotaTypes.parse(
    z.object({ schema: z.looseObject({}) }).parse({ ...load('dota2') }).schema
  )
  return dota
}

const longSchema = z.object({ high: z.number(), low: z.number() })
/** Turns the 64-bit numbers of a message into text, because JSON cannot hold them. */
const plain = (fields: Fields): Row => {
  const text = JSON.stringify(fields, (_key, field: Json) => {
    const long = longSchema.safeParse(field).data
    return long === undefined
      ? field
      : (
          BigInt.asUintN(32, BigInt(long.high)) * 4_294_967_296n +
          BigInt.asUintN(32, BigInt(long.low))
        ).toString()
  })
  return rowSchema.parse(JSON.parse(text))
}

const frame = (message: number, header: Row, body: Uint8Array): Buffer => {
  const head = steamSchema.CMsgProtoBufHeader().encode(header).finish()
  const start = Buffer.alloc(8)
  start.writeUInt32LE(message + PROTOBUF, 0)
  start.writeUInt32LE(head.length, 4)
  return Buffer.concat([start, head, body])
}

const unframe = (data: Buffer) => {
  const end = 8 + data.readUInt32LE(4)
  return {
    body: data.subarray(end),
    header: plain(steamSchema.CMsgProtoBufHeader().decode(data.subarray(8, end))),
    message: data.readUInt32LE(0) % PROTOBUF,
  }
}

export type GcAnswer = (request: Row) => Row | null

/** A Steam connection manager that accepts any login, and the Dota coordinator behind it. */
export const serveSteam = (server: Server, recorder: Recorder, endpoint: string) => {
  const sockets = new WebSocketServer({ noServer: true })
  /** What the coordinator answers. Requests without an answer stay open. */
  const answers = new Map<string, GcAnswer>()
  let isCoordinatorUp = true

  const requests = new Map([
    [GC.card, ['CMsgClientToGCGetProfileCard', GC.cardReply, 'CMsgDOTAProfileCard']],
    [
      GC.matches,
      [
        'CMsgClientToGCMatchesMinimalRequest',
        GC.matchesReply,
        'CMsgClientToGCMatchesMinimalResponse',
      ],
    ],
    [
      GC.sourceTv,
      [
        'CMsgClientToGCFindTopSourceTVGames',
        GC.sourceTvReply,
        'CMsgGCToClientFindTopSourceTVGamesResponse',
      ],
    ],
    [GC.spectate, ['CMsgSpectateFriendGame', GC.spectateReply, 'CMsgSpectateFriendGameResponse']],
  ] as const)

  sockets.on('connection', (socket) => {
    const send = (message: number, body: Uint8Array): void => {
      const header = { client_sessionid: SESSION, steamid: BOT_STEAM_ID }
      socket.send(frame(message, header, body))
    }
    const sendFromGc = (message: number, body: Uint8Array, job?: Json): void => {
      const header: Row = job === undefined ? {} : { jobid_target: job }
      const payload = frame(message, header, body)
      const fields = { appid: DOTA, msgtype: message + PROTOBUF, payload }
      send(STEAM.fromGc, steamSchema.CMsgGCClient().encode(fields).finish())
    }
    const answerGc = (data: Buffer): void => {
      const { payload } = steamSchema.CMsgGCClient().decode(data)
      if (!(payload instanceof Uint8Array)) {
        return
      }
      const types = readDotaTypes()
      const { body, header, message } = unframe(Buffer.from(payload))
      if (!isCoordinatorUp) {
        return
      }
      if (message === GC.hello) {
        sendFromGc(GC.welcome, new types.CMsgClientWelcome({ version: 1 }).toBuffer())
        return
      }
      const known = requests.get(message)
      if (known === undefined) {
        return
      }
      const [requestType, reply, replyType] = known
      const request = plain(types[requestType].decode(body))
      recorder.add('steam', requestType, request, [STEAM_SESSION])
      const answer = answers.get(requestType)?.(request) ?? null
      if (answer !== null) {
        // SourceTV pages are not tied to their request.
        const job = message === GC.sourceTv ? undefined : header.jobid_source
        sendFromGc(reply, new types[replyType](answer).toBuffer(), job)
      }
    }

    socket.on('message', (data: Buffer) => {
      const { body, message } = unframe(data)
      if (message === STEAM.logOn) {
        recorder.add('steam', 'log on', null, [STEAM_SESSION])
        const beat = { heartbeat_seconds: 30, legacy_out_of_game_heartbeat_seconds: 30 }
        const response = { ...beat, cell_id: 1, client_supplied_steamid: BOT_STEAM_ID, eresult: 1 }
        send(STEAM.loggedOn, steamSchema.CMsgClientLogonResponse().encode(response).finish())
      } else if (message === STEAM.personas) {
        const { friends } = plain(steamSchema.CMsgClientRequestFriendData().decode(body))
        recorder.add('steam', 'personas', friends, [STEAM_SESSION])
        const wanted = z.array(z.string()).parse(friends)
        const named = wanted.map((friendid) => ({
          friendid,
          persona_state: 1,
          player_name: ` Persona ${friendid.slice(-3)} `,
        }))
        const state = { friends: named, status_flags: 2 }
        send(STEAM.persona, steamSchema.CMsgClientPersonaState().encode(state).finish())
      } else if (message === STEAM.toGc) {
        answerGc(body)
      }
    })
  })

  server.on('upgrade', (request, connection, head) => {
    if (request.url?.startsWith('/cmsocket') === true) {
      sockets.handleUpgrade(request, connection, head, (socket) => {
        sockets.emit('connection', socket, request)
      })
    }
  })

  const list = ['endpoint', 'legacy_endpoint'].map((key) => `"${key}" "${endpoint}"`).join('\n')
  const entry = `"0"\n{\n${list}\n"type" "websockets"\n"dc" "local"\n"realm" "steamglobal"\n"load" "1"\n"wtd_load" "1"\n}`
  const directory: Reply = {
    status: 200,
    text: `"response"\n{\n"serverlist"\n{\n${entry}\n}\n"success" "1"\n"message" ""\n}`,
  }

  return {
    answers,
    /** The list of servers that makes a client connect here. */
    directory,
    disconnect: (): void => {
      for (const socket of sockets.clients) {
        socket.terminate()
      }
    },
    setCoordinator: (isUp: boolean): void => {
      isCoordinatorUp = isUp
    },
  }
}
