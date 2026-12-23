import './events/gsi-event-loader'
import { lstatSync, readdirSync } from 'node:fs'
import path, { join } from 'node:path'

import { exitAfterReporting, logger } from '@dotabod/shared-utils'
import chokidar from 'chokidar'
import i18next from 'i18next'
import FsBackend from 'i18next-fs-backend'
import type { FsBackendOptions } from 'i18next-fs-backend'

import RedisClient from '../db/redis-client'
import SetupSupabase from '../db/watcher'
import GSIServer from './gsi-server'
import { rearmPersistedClips } from './lib/clip-schedule'
import { hydrateInvalidTokens } from './lib/invalid-tokens'
import { startDotaRetentionTelemetry } from './retention-telemetry'
import { server } from './server'

logger.info("Starting 'dota' package")

const setupTranslations = async () => {
  await i18next.use(FsBackend).init<FsBackendOptions>({
    backend: {
      loadPath: join('./locales/{{lng}}/{{ns}}.json'),
    },
    defaultNS: 'translation',
    fallbackLng: 'en',
    initAsync: false,
    lng: 'en',
    preload: readdirSync(join('./locales')).filter((fileName: string) => {
      const joinedPath = join(join('./locales'), fileName)
      const isDirectory = lstatSync(joinedPath).isDirectory()
      return isDirectory
    }),
    returnEmptyString: false,
    returnNull: false,
  })

  chokidar
    .watch('/app/packages/dota/locales/**/*.json', {
      ignoreInitial: true,
      interval: 5000,
      usePolling: true,
    })
    .on('all', (_event, filePath) => {
      logger.info('chokidar updated', { _event, filePath })
      const parsedPath = path.parse(filePath)
      const ns = parsedPath.name
      const lng = path.basename(parsedPath.dir)
      i18next
        .reloadResources([lng], [ns])
        .then(() => {
          logger.info('Translation reloaded', { filePath })
        })
        .catch((error) => {
          logger.info('Translation error on reloading', { error })
        })
    })

  logger.info('Loaded translations')
}

const setupSupabaseWatcher = () => {
  const supabaseWatcher = new SetupSupabase()
  supabaseWatcher.init()
  logger.info('Supabase watcher started')
}

const setupRedisClient = async () => {
  const redisClient = RedisClient.getInstance()
  logger.info('Redis client created')
  await redisClient.connectClient()
  logger.info('Redis client connected')
  await redisClient.connectSubscriber()
  logger.info('Redis subscriber connected')

  // Re-arm clip tasks that a restart dropped from the in-memory DelayedQueue.
  await rearmPersistedClips()

  // Seed the in-memory invalidTokens cache from Redis so deploys don't re-spam
  // logs for the same population of stale GSI / Twitch tokens.
  await hydrateInvalidTokens()
}

const initServer = () => {
  const gsiServer = new GSIServer()
  gsiServer.init()
  logger.info('GSIServer started')
  server.setServer(gsiServer)
  return gsiServer
}

const main = async () => {
  logger.info('Starting on', { env: process.env.DOTABOD_ENV })
  try {
    // Run all setup functions in parallel
    const results = await Promise.allSettled([
      setupRedisClient(),
      setupTranslations(),
      Promise.resolve(setupSupabaseWatcher()),
    ])

    // Check which promises failed
    results.forEach((result, index) => {
      if (result.status === 'rejected') {
        const setupFunctions = ['Redis', 'Translations', 'Supabase']
        logger.error(`${setupFunctions[index]} setup failed`, {
          reason: result.reason,
        })
      }
    })
  } catch (error) {
    logger.error('Error in setup', { error })
  }

  const gsiServer = initServer()
  startDotaRetentionTelemetry()
  return gsiServer
}

const logAndExit = (err: unknown) => {
  logger.error('Unhandled error occurred. Exiting...', { error: err })
  console.log(err)
  void exitAfterReporting(1)
}

// Add event listeners to catch uncaught exceptions and unhandled rejections
process.on('uncaughtException', logAndExit)
process.on('unhandledRejection', logAndExit)

// Start the initialization but don't export the promise
main().catch(logAndExit)
