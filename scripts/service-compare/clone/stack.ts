import { createHmac } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { hostname } from 'node:os'

import { z } from 'zod'

import {
  containerLogs,
  containerState,
  createNetwork,
  execInContainer,
  joinNetwork,
  leaveNetwork,
  removeContainer,
  removeNetwork,
  startContainer,
  stopContainer,
} from '../docker.js'
import type { ContainerOptions } from '../docker.js'
import { startFakes } from '../fakes/index.js'
import type { Fakes } from '../fakes/index.js'
import { rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import type { Db } from '../library-types.js'
import { createRedis, MongoClient, WebSocket } from '../packages.js'
import type { Service } from '../versions.js'
import { readVersion } from '../versions.js'
import { ENVIRONMENT, openWorlds, redirectOptions, until } from '../world.js'
import { DATA } from './data.js'
import { fillMongo, fillRedis } from './fill.js'
import type { Redis } from './fill.js'

// Made up, and only known in this network.
const SECRET = 'clone'.repeat(8)
const IMAGES = {
  database:
    'supabase/postgres@sha256:5831b31b5bf0b9f26106b370fd05c3675880eb5278e16776db453ecb8bc99b75',
  realtime:
    'supabase/realtime@sha256:87e5ad525dec6568372ccc33ea29871f1a3058cc88a3c019e64f109b575f894c',
  rest: 'postgrest/postgrest@sha256:ffef8afee67c1496cf617f21720073295ea5cf8809e8b9b9c1adbb58853f68fe',
}
export const SERVICES = ['dota', 'steam', 'twitch-events', 'twitch-chat'] as const
type CloneService = (typeof SERVICES)[number] & Service

// The gateway of production sends these two paths on, too.
const GATEWAY = `server {
  listen 8000;
  client_max_body_size 20m;
  location /rest/v1/ { proxy_pass http://rest:3000/; proxy_http_version 1.1; proxy_set_header Connection ""; }
  location /realtime/v1/ {
    proxy_pass http://realtime:4000/socket/;
    proxy_http_version 1.1;
    proxy_set_header Host realtime-dev.supabase-realtime;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection "upgrade";
    proxy_read_timeout 3600s;
  }
}`

const encode = (value: Json): string => Buffer.from(JSON.stringify(value)).toString('base64url')
const claims = { exp: 2_000_000_000, iat: 1_700_000_000, iss: 'clone', role: 'service_role' }
const unsigned = `${encode({ alg: 'HS256', typ: 'JWT' })}.${encode(claims)}`
const SERVICE_KEY = `${unsigned}.${createHmac('sha256', SECRET).update(unsigned).digest('base64url')}`

export interface Stack {
  close: () => Promise<void>
  container: (name: string) => string
  fakes: Fakes
  logs: (service: CloneService) => Promise<string>
  mongo: Db
  redis: Redis
  /** Runs SQL as the owner of the database. */
  sql: (statement: string) => Promise<string>
  /** Runs one query and returns its rows. */
  rows: (query: string) => Promise<Row[]>
  /** Starts a service, in this version if it is not the usual one. */
  startService: (service: CloneService, other?: string) => Promise<void>
  /** Stops a service as a release does, and returns what it logged. */
  stopService: (service: CloneService) => Promise<string>
}

/** The databases of the clone, their gateway and the fakes, in a network without a way out. */
export const startStack = async (
  name: string,
  version: string,
  { shift, volume }: { shift: number; volume: string }
): Promise<Stack> => {
  const prefix = `dotabod-clone-${name}`
  const containers: string[] = []
  const closers: (() => Promise<void> | void)[] = []
  const container = (alias: string): string => `${prefix}-${alias}`

  const close = async (): Promise<void> => {
    openWorlds.delete(close)
    await Promise.allSettled(
      closers.map(async (closer) => {
        await closer()
      })
    )
    await Promise.allSettled(containers.map(removeContainer))
    await leaveNetwork(prefix, hostname())
    await removeNetwork(prefix)
  }

  const start = async (
    alias: string,
    options: Omit<ContainerOptions, 'alias' | 'name' | 'network'>
  ): Promise<void> => {
    containers.push(container(alias))
    await startContainer({ alias, name: container(alias), network: prefix, ...options })
  }

  const psql = async (statement: string): Promise<string> => {
    const command = 'psql -h 127.0.0.1 -U supabase_admin -d postgres -XAtq -v ON_ERROR_STOP=1 -c'
    const { code, output } = await execInContainer(container('db'), [
      'env',
      'PGPASSWORD=clone',
      ...command.split(' '),
      statement,
    ])
    if (code !== 0) {
      throw new Error(`The clone refused a statement: ${output.slice(0, 2000)}`)
    }
    return output
  }

  const startDatabase = async (): Promise<void> => {
    await start('db', {
      command: [
        'postgres',
        '-c',
        'config_file=/etc/postgresql/postgresql.conf',
        '-c',
        'log_min_messages=fatal',
        // The copy is thrown away, and waiting for the disk would stall runs beside it.
        '-c',
        'fsync=off',
      ],
      cpus: 4,
      env: { POSTGRES_HOST: '/var/run/postgresql', POSTGRES_PASSWORD: 'clone' },
      image: IMAGES.database,
      memoryMb: 3072,
      volumes: [`${volume}:/var/lib/postgresql/data`],
    })
    await until('the database', async () => {
      try {
        await psql('select 1')
        return true
      } catch {
        return null
      }
    })
    const by = `interval '${shift} milliseconds'`
    const recent = `(select max(created_at) from matches) - interval '2 days'`
    // The triggers stay quiet, so the log of writes begins empty.
    await psql(`set session_replication_role = replica;
      update matches set created_at = created_at + ${by}, updated_at = updated_at + ${by} where created_at > ${recent};
      update users set stream_start_date = stream_start_date + ${by} where stream_online;
      update accounts set obtainment_timestamp = obtainment_timestamp + ${by}, expires_at = expires_at + ${Math.round(shift / 1000)};
      update win_loss_adjustments set created_at = created_at + ${by} where created_at > now() - ${by} - interval '2 days';
      update settings set updated_at = updated_at + ${by} where key like '%last_seen_at'`)
  }

  const startApis = async (): Promise<void> => {
    await start('rest', {
      cpus: 2,
      env: {
        PGRST_DB_ANON_ROLE: 'anon',
        PGRST_DB_EXTRA_SEARCH_PATH: 'public',
        PGRST_DB_MAX_ROWS: '1000',
        PGRST_DB_SCHEMAS: 'public',
        PGRST_DB_URI: 'postgres://authenticator:clone@db:5432/postgres',
        PGRST_JWT_SECRET: SECRET,
      },
      image: IMAGES.rest,
    })
    await start('realtime', {
      cpus: 2,
      env: {
        API_JWT_SECRET: SECRET,
        APP_NAME: 'realtime',
        DB_AFTER_CONNECT_QUERY: 'SET search_path TO _realtime',
        DB_ENC_KEY: 'supabaserealtime',
        DB_HOST: 'db',
        DB_NAME: 'postgres',
        DB_PASSWORD: 'clone',
        DB_PORT: '5432',
        DB_USER: 'supabase_admin',
        DNS_NODES: "''",
        ERL_AFLAGS: '-proto_dist inet_tcp',
        JANITOR_INTERVAL: '60000',
        LOG_LEVEL: 'error',
        METRICS_JWT_SECRET: SECRET,
        PORT: '4000',
        RLIMIT_NOFILE: '10000',
        RUN_JANITOR: 'true',
        SECRET_KEY_BASE: 'clone'.repeat(14),
        SEED_SELF_HOST: 'true',
      },
      image: IMAGES.realtime,
      memoryMb: 2048,
    })
    await start('gateway', {
      files: { '/etc/nginx/conf.d/default.conf': GATEWAY },
      image: 'nginx:alpine',
    })
  }

  const startRedis = async (): Promise<Redis> => {
    const command = ['redis-stack-server', '--save', '', '--appendonly', 'no']
    await start('redis', { command, image: 'redis/redis-stack-server:latest' })
    const redis = createRedis({ url: `redis://${container('redis')}:6379` })
    redis.on('error', () => {
      // It reconnects by itself.
    })
    await redis.connect()
    closers.push(async () => {
      await redis.disconnect()
    })
    await fillRedis(redis, shift)
    return redis
  }

  const startMongo = async (): Promise<Db> => {
    await start('mongo', { image: 'mongo:8', memoryMb: 2048, tmpfs: ['/data/db'] })
    const client = new MongoClient(`mongodb://${container('mongo')}:27017/dotabod`)
    closers.push(async () => {
      await client.close()
    })
    await client.connect()
    await fillMongo(client.db(), shift)
    return client.db()
  }

  // What an earlier run left behind.
  await Promise.allSettled(
    ['db', 'rest', 'realtime', 'gateway', 'redis', 'mongo', ...SERVICES].map(async (alias) => {
      await removeContainer(container(alias))
    })
  )
  try {
    await removeNetwork(prefix)
  } catch {
    // There was none.
  }
  openWorlds.add(close)
  await createNetwork(prefix)
  try {
    const address = await joinNetwork(prefix, hostname(), 'fakes')
    const fakes = await startFakes(address)
    closers.push(fakes.close)
    const [redis, mongo] = await Promise.all([startRedis(), startMongo(), startDatabase()])
    await startApis()
    const headers = { Authorization: `Bearer ${SERVICE_KEY}`, apikey: SERVICE_KEY }
    const api = `http://${container('gateway')}:8000`
    await until('the gateway', async () => {
      try {
        const reply = await fetch(`${api}/rest/v1/users?select=id&limit=1`, { headers })
        return reply.ok ? true : null
      } catch {
        return null
      }
    })
    await until('Realtime', async () => {
      try {
        const reply = await fetch(`http://${container('realtime')}:4000/healthcheck`)
        return reply.ok ? true : null
      } catch {
        return null
      }
    })

    // It restarts its listener after the first start, which would only slow the services down.
    await until(
      'live changes',
      async () => {
        const socket = new WebSocket(
          `${api.replace(/^http/u, 'ws')}/realtime/v1/websocket?apikey=${SERVICE_KEY}&vsn=1.0.0`
        )
        const { promise, resolve } = Promise.withResolvers<boolean>()
        socket.on('open', () => {
          resolve(true)
        })
        socket.on('error', () => {
          resolve(false)
        })
        const isOpen = await promise
        socket.close()
        return isOpen ? true : null
      },
      { every: 500 }
    )

    return {
      close,
      container,
      fakes,
      logs: async (service) => await containerLogs(container(service)),
      mongo,
      redis,
      rows: async (query) => {
        const text = await psql(`select coalesce(json_agg(t), '[]') from (${query}) t`)
        return z.array(rowSchema).parse(JSON.parse(text))
      },
      sql: psql,
      startService: async (service, other = version) => {
        const { command, image, redirect, volumes, env } = readVersion(other, service, [])
        await start(service, {
          command,
          cpus: 2,
          env: {
            ...ENVIRONMENT,
            DB_SECRET: SERVICE_KEY,
            // oxlint-disable-next-line sonarjs/no-clear-text-protocols -- This name only exists in the closed network.
            DB_URL: 'http://gateway:8000',
            HOST_STEAM: 'steam',
            HOST_TWITCH_CHAT: 'twitch-chat',
            HOST_TWITCH_EVENTS: 'twitch-events',
            TWITCH_BOT_PROVIDERID: readFileSync(`${DATA}/bot-id.txt`, 'utf-8').trim(),
            ...env,
            ...(redirect ? { NODE_OPTIONS: redirectOptions() } : null),
          },
          image,
          volumes,
        })
        const { Running } = await containerState(container(service))
        if (!Running) {
          throw new Error(`${service} stopped: ${await containerLogs(container(service))}`)
        }
      },
      stopService: async (service) => {
        await stopContainer(container(service))
        const logs = await containerLogs(container(service))
        await removeContainer(container(service))
        return logs
      },
    }
  } catch (error) {
    await close()
    throw error
  }
}
