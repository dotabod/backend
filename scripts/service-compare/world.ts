import { randomBytes } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { stripTypeScriptTypes } from 'node:module'
import { hostname } from 'node:os'
import { setTimeout as sleep } from 'node:timers/promises'

import {
  containerLogs,
  containerState,
  createNetwork,
  joinNetwork,
  leaveNetwork,
  removeContainer,
  removeNetwork,
  resumeContainer,
  startContainer,
  stopContainer,
} from './docker.js'
import type { ContainerOptions } from './docker.js'
import { startFakes } from './fakes/index.js'
import type { Fakes } from './fakes/index.js'
import { BOT_STEAM_ID } from './fakes/steam.js'
import { EXTENSION_SECRET } from './fakes/twitch.js'
import { readMedia } from './fakes/vision.js'
import type { Db } from './library-types.js'
import { createRedis, MongoClient } from './packages.js'
import { DATABASE_URL, POSTGRES_ENV, POSTGRES_IMAGE, postgresClient } from './postgres.js'
import type { Postgres } from './postgres.js'
import type { Service, Version } from './versions.js'

export const BOT_ID = '700000001'

// oxlint-disable-next-line sonarjs/no-clear-text-protocols -- This name only exists in the closed network.
const FAKES = 'http://fakes:8080'
const PORTS = { dota: 5120, steam: 5035, 'twitch-chat': 5005, 'twitch-events': 5011, vision: 5000 }
const HEARTBEATS = ['', '_EVENTSUB', '_GC', '_REDIS', '_STEAM', '_SUPABASE']

// Every address is a container beside the service and every credential is made up.
const ENVIRONMENT = {
  COMMIT_HASH: 'compare',
  DB_SECRET: 'database-secret',
  DB_URL: FAKES,
  DEEPL_KEY: 'deepl-key:fx',
  DEEPL_URL: `${FAKES}/deepl`,
  DOTABOD_ENV: 'production',
  DOTA_PATCH_URL: `${FAKES}/patches`,
  EVENTSUB_URL: `${FAKES.replace('http', 'ws')}/eventsub`,
  HOST_REDIS: 'redis',
  HOST_STEAM: 'fakes',
  HOST_TWITCH_CHAT: 'fakes',
  HOST_TWITCH_EVENTS: 'fakes',
  LASTFM_API_KEY: 'lastfm-key',
  LASTFM_URL: `${FAKES}/lastfm`,
  MONGO_URL: 'mongodb://mongo:27017/dotabod',
  OPENAI_API_KEY: 'openai-key',
  OPENAI_URL: `${FAKES}/openai`,
  STEAM_API_URL: `${FAKES}/steam`,
  STEAM_PASS: 'steam-password',
  // Made up, and only checked by the client itself.
  STEAM_REFRESH_TOKEN: [
    { alg: 'EdDSA', typ: 'JWT' },
    {
      aud: ['client', 'web', 'renew', 'derive'],
      exp: 2_000_000_000,
      iss: 'steam',
      sub: BOT_STEAM_ID,
    },
    {},
  ]
    .map((part) => Buffer.from(JSON.stringify(part)).toString('base64url'))
    .join('.'),
  STEAM_USER: 'steam-user',
  STEAM_WEB_API: 'steam-key',
  TWITCH_API_URL: `${FAKES}/helix`,
  TWITCH_AUTH_URL: `${FAKES}/oauth2`,
  TWITCH_BOT_PROVIDERID: BOT_ID,
  TWITCH_BOT_USERNAME: 'dotabod',
  TWITCH_CLIENT_ID: 'client-id',
  TWITCH_CLIENT_SECRET: 'client-secret',
  TWITCH_EXT_CLIENT_ID: 'extension-id',
  TWITCH_EXT_SECRET: Buffer.from(EXTENSION_SECRET).toString('base64'),
  TWITCH_GQL_URL: `${FAKES}/gql`,
  VISION_API_HOST: 'vision.invalid',
  VISION_API_KEY: 'vision-key',
  VISION_API_URL: `${FAKES}/vision`,
  VISION_IN_GAME_ENABLED: 'true',
  ...Object.fromEntries(
    HEARTBEATS.map((name) => [`KUMA_PUSH_URL${name}`, `${FAKES}/push/kuma${name}`])
  ),
}

/** Only for Vision. Python has no variables for these addresses, so its preload reads them. */
const VISION_ENVIRONMENT = {
  DATABASE_URL,
  HERO_ABILITIES_URL: `${FAKES}/heroes/abilities`,
  HERO_IMAGE_URL: `${FAKES}/heroes/images/`,
  HERO_LIST_FALLBACK_URL: `${FAKES}/heroes/odota`,
  HERO_LIST_LEGACY_URL: `${FAKES}/heroes/spectral`,
  HERO_LIST_URL: `${FAKES}/heroes/valve`,
  HERO_PORTRAIT_URL: `${FAKES}/heroes/portraits/`,
  // Production is ARM, where OpenCV has no IPP. On x86, IPP reads some rank badges differently.
  OPENCV_IPP: 'disabled',
  TWITCH_USHER_URL: `${FAKES}/usher`,
}

/**
 * Puts the preload of the Python service in its way. Production runs on ARM, where OpenCV has
 * no IPP. On x86 IPP changes what the rank reader reads, so it is off here too.
 */
const pythonRedirect = () => ({
  env: { OPENCV_IPP: 'disabled', PYTHONPATH: '/opt/compare:/app:/app/src' },
  files: {
    '/opt/compare/sitecustomize.py': readFileSync(new URL('redirect.py', import.meta.url), 'utf-8'),
  },
})

const redirectOptions = (): string => {
  const source = readFileSync(new URL('redirect.ts', import.meta.url), 'utf-8')
  const script = Buffer.from(stripTypeScriptTypes(source)).toString('base64')
  return `--import=data:text/javascript;base64,${script}`
}

/** Runs a check until it returns a value. */
export const until = async <T>(
  what: string,
  check: () => Promise<T | null> | T | null,
  { every = 20, timeout = 30_000 } = {}
): Promise<T> => {
  const deadline = Date.now() + timeout
  const attempt = async (): Promise<T> => {
    const value = await check()
    if (value !== null) {
      return value
    }
    if (Date.now() >= deadline) {
      throw new Error(`Timed out waiting for ${what}`)
    }
    await sleep(every)
    return await attempt()
  }
  return await attempt()
}

const openWorlds = new Set<() => Promise<void>>()

/** Removes the containers and networks of every world when the process stops early. */
export const closeWorldsOnExit = (): void => {
  const stop = async (): Promise<void> => {
    await Promise.allSettled(
      [...openWorlds].map(async (close) => {
        await close()
      })
    )
    process.exit(1)
  }
  process.once('uncaughtException', (error) => {
    console.error(error)
    void stop()
  })
  for (const signal of ['SIGINT', 'SIGTERM']) {
    process.once(signal, () => {
      void stop()
    })
  }
}

type Redis = ReturnType<typeof createRedis>

export interface World {
  address: string
  close: () => Promise<void>
  fakes: Fakes
  host: string
  logs: () => Promise<string>
  mongo: Db | null
  name: string
  postgres: Postgres | null
  redis: Redis | null
  redisName: string
  /** Stops the service as a new release would, and starts it again. */
  restart: (isReady: () => Promise<boolean>) => Promise<void>
  /** Starts the service and returns how many milliseconds it took to answer. */
  start: (isReady: () => Promise<boolean>) => Promise<number>
  state: () => ReturnType<typeof containerState>
}

export interface WorldOptions {
  cpus?: number
  env?: Record<string, string>
  memoryMb?: number
  seed: (fakes: Fakes) => void
  service: Service
  version: Version
}

/**
 * One running service with its own network, fakes, Redis and MongoDB. The network has no way
 * out, so nothing here can reach a real server.
 */
export const startWorld = async (options: WorldOptions): Promise<World> => {
  const { service, version } = options
  const prefix = `dotabod-compare-${randomBytes(4).toString('hex')}`
  const containers: string[] = []
  const closers: (() => Promise<void> | void)[] = []
  const serviceName = `${prefix}-service`

  const removeAll = async (): Promise<void> => {
    await Promise.allSettled(
      closers.map(async (closer) => {
        await closer()
      })
    )
    await Promise.all(containers.map(removeContainer))
    await leaveNetwork(prefix, hostname())
    await removeNetwork(prefix)
  }
  let closing: Promise<void> | null = null
  // The end of a run and a signal to stop can both ask for this.
  const close = async (): Promise<void> => {
    closing ??= removeAll()
    await closing
    openWorlds.delete(close)
  }

  const start = async (
    alias: string,
    container: Omit<ContainerOptions, 'alias' | 'name' | 'network'>
  ): Promise<void> => {
    const name = `${prefix}-${alias}`
    containers.push(name)
    await startContainer({ alias, name, network: prefix, ...container })
  }

  const startRedis = async (): Promise<Redis> => {
    // Without files, so that a stop loses everything that a real restart could lose.
    const command = ['redis-stack-server', '--save', '', '--appendonly', 'no']
    await start('redis', { command, image: 'redis/redis-stack-server:latest' })
    const redis = createRedis({ url: `redis://${prefix}-redis:6379` })
    // The client reconnects by itself. The scenarios stop the server on purpose.
    redis.on('error', () => {
      // Expected.
    })
    await redis.connect()
    closers.push(async () => {
      await redis.disconnect()
    })
    return redis
  }

  const startMongo = async (): Promise<Db> => {
    await start('mongo', { image: 'mongo:8', tmpfs: ['/data/db'] })
    const mongo = new MongoClient(`mongodb://${prefix}-mongo:27017/dotabod`)
    closers.push(async () => {
      await mongo.close()
    })
    await mongo.connect()
    return mongo.db()
  }

  const startPostgres = async (): Promise<Postgres> => {
    const tmpfs = ['/var/lib/postgresql/data']
    await start('postgres', { env: POSTGRES_ENV, image: POSTGRES_IMAGE, tmpfs })
    const postgres = postgresClient(`${prefix}-postgres`)
    await until('PostgreSQL', async () => {
      try {
        await postgres.execute('SELECT 1')
        return true
      } catch {
        return null
      }
    })
    return postgres
  }

  openWorlds.add(close)
  await createNetwork(prefix)
  try {
    const address = await joinNetwork(prefix, hostname(), 'fakes')
    const fakes = await startFakes(address)
    closers.push(fakes.close)
    if (service === 'vision') {
      fakes.vision.media = await readMedia()
    }
    options.seed(fakes)
    const [redis, mongo, postgres] = await Promise.all([
      service === 'dota' ? startRedis() : null,
      service === 'dota' || service === 'steam' ? startMongo() : null,
      service === 'vision' ? startPostgres() : null,
    ])

    const startService = async (): Promise<void> => {
      const isVision = service === 'vision'
      const python = version.redirect && isVision ? pythonRedirect() : null
      const node = version.redirect && !isVision ? { NODE_OPTIONS: redirectOptions() } : null
      const env = {
        ...ENVIRONMENT,
        ...(isVision ? VISION_ENVIRONMENT : null),
        ...version.env,
        ...options.env,
        ...node,
        ...python?.env,
      }
      const { command, image, volumes } = version
      const { cpus, memoryMb } = options
      const files = python?.files
      await start('service', { command, cpus, env, files, image, memoryMb, volumes })
    }

    const waitUntilReady = async (isReady: () => Promise<boolean>): Promise<void> => {
      await until(`${service} to answer`, async () => {
        try {
          if (await isReady()) {
            return true
          }
        } catch {
          // Not listening yet.
        }
        const { ExitCode, Running } = await containerState(serviceName)
        if (!Running) {
          const logs = await containerLogs(serviceName)
          throw new Error(`${service} stopped with code ${ExitCode}\n${logs}`)
        }
        return null
      })
    }

    return {
      address: `${serviceName}:${PORTS[service]}`,
      close,
      fakes,
      host: serviceName,
      logs: async (): Promise<string> => await containerLogs(serviceName),
      mongo,
      name: serviceName,
      postgres,
      redis,
      redisName: `${prefix}-redis`,
      restart: async (isReady: () => Promise<boolean>): Promise<void> => {
        await stopContainer(serviceName)
        await resumeContainer(serviceName)
        await waitUntilReady(isReady)
      },
      start: async (isReady: () => Promise<boolean>): Promise<number> => {
        await startService()
        await waitUntilReady(isReady)
        const readyAt = Date.now()
        const { StartedAt } = await containerState(serviceName)
        return readyAt - Date.parse(StartedAt)
      },
      state: async () => await containerState(serviceName),
    }
  } catch (error) {
    await close()
    throw error
  }
}
