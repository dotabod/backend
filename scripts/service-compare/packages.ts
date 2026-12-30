// These scripts live outside the workspace packages, so they borrow the copies the services use.
import { createRequire } from 'node:module'

import { z } from 'zod'

import type {
  MongoClient as MongoClientType,
  WebSocket as WebSocketType,
  WebSocketServer as WebSocketServerType,
} from './library-types.js'

export { createClient as createRedis } from '../../packages/dota/node_modules/redis/dist/index.js'
export { io as connectSocket } from '../../packages/dota/node_modules/socket.io-client/build/esm/index.js'
export { Server as SocketServer } from '../../packages/dota/node_modules/socket.io/dist/index.js'

const loadFrom = (service: string): NodeJS.Require =>
  createRequire(new URL(`../../packages/${service}/package.json`, import.meta.url))

export const { MongoClient } = z
  .object({ MongoClient: z.custom<typeof MongoClientType>() })
  .parse(loadFrom('dota')('mongodb'))
export const { WebSocket, WebSocketServer } = z
  .object({
    WebSocket: z.custom<typeof WebSocketType>(),
    WebSocketServer: z.custom<typeof WebSocketServerType>(),
  })
  .parse({ ...loadFrom('twitch-chat')('ws') })
