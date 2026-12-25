import { once } from 'node:events'
import { setTimeout as sleep } from 'node:timers/promises'

import { logger } from '@dotabod/shared-utils'
import type { RedisJSON } from '@redis/json/dist/commands'
import { createClient } from 'redis'

type Connection = ReturnType<typeof createClient>

const PING_INTERVAL_MS = 5000
const REPLY_TIMEOUT_MS = 10_000
// Longer than node-redis's 500ms maximum backoff, so a retry loop that was
// cut off by disconnect() has ended before connect() starts another.
const RESTART_DELAY_MS = 1000

const restart = async function restart(connection: Connection): Promise<void> {
  try {
    await connection.disconnect()
    await sleep(RESTART_DELAY_MS)
    await connection.connect()
  } catch (error) {
    logger.error('Redis reconnect failed', { error })
  }
}

// Without an 'error' listener a dropped connection is an uncaught exception,
// which ends the process. node-redis reconnects and resubscribes by itself, but
// has no reply timeout, so a server that stops answering is disconnected here.
const supervise = function supervise(connection: Connection, name: string): void {
  let down = false
  let deadline: NodeJS.Timeout | null = null

  const stopWaiting = () => {
    if (deadline !== null) {
      clearTimeout(deadline)
      deadline = null
    }
  }
  const expectReplyWithin = (ms: number) => {
    stopWaiting()
    deadline = setTimeout(() => {
      connection.emit('error', new Error('Redis stopped answering'))
      stopWaiting()
      void restart(connection)
    }, ms)
    deadline.unref()
  }
  const onReply = () => {
    if (down) {
      down = false
      logger.info('Redis connection restored', { connection: name })
    }
    expectReplyWithin(PING_INTERVAL_MS + REPLY_TIMEOUT_MS)
  }

  connection.on('connect', () => {
    expectReplyWithin(REPLY_TIMEOUT_MS)
  })
  connection.on('ready', onReply)
  connection.on('ping-interval', onReply)
  connection.on('end', stopWaiting)
  connection.on('error', (error: Error) => {
    // A failed ping leaves the connection ready. Keep its deadline running.
    if (!connection.isReady) {
      stopWaiting()
    }
    // Every retry emits an error. Log the outage once.
    if (!down) {
      down = true
      logger.error('Redis connection lost', { connection: name, error })
    }
  })
}

class RedisClient {
  private static instance: RedisClient | undefined
  public client: ReturnType<typeof createClient>
  public subscriber: ReturnType<typeof createClient>

  private constructor() {
    // Reject commands at once while disconnected instead of queueing them.
    // Don't use commandsQueueMaxLength: overflowing inside a MULTI leaves the
    // connection in the transaction, and later GETs return "QUEUED".
    this.client = createClient({
      disableOfflineQueue: true,
      pingInterval: PING_INTERVAL_MS,
      url: `redis://${process.env.HOST_REDIS}:6379`,
    })
    this.subscriber = this.client.duplicate()
    supervise(this.client, 'client')
    supervise(this.subscriber, 'subscriber')
  }

  /** Commands are being rejected until the connection returns. The outage is already logged. */
  public get isDown(): boolean {
    return !this.client.isReady
  }

  /** Reads a JSON value stored at `key`, typed as `T`. Returns null when the key is absent. */
  public async getJson<T>(key: string): Promise<T | null> {
    const value = await this.client.json.get(key)
    if (value === null || value === undefined) {
      return null
    }
    return value as unknown as T
  }

  /** Stores `value` as JSON at `key`. */
  public async setJson(key: string, value: unknown): Promise<string | null> {
    return await this.client.json.set(key, '$', value as RedisJSON)
  }

  public async connect(
    connection: ReturnType<typeof createClient>
  ): Promise<ReturnType<typeof createClient>> {
    try {
      // Fail on the first error, as startup expects. The client keeps retrying.
      await Promise.all([once(connection, 'ready'), connection.connect()])
      return connection
    } catch (error) {
      logger.error('REDIS CONNECT ERR', { error })
      throw error
    }
  }

  public async connectClient(): Promise<ReturnType<typeof createClient>> {
    return await this.connect(this.client)
  }

  public async connectSubscriber(): Promise<ReturnType<typeof createClient>> {
    return await this.connect(this.subscriber)
  }

  public static getInstance(): RedisClient {
    RedisClient.instance ??= new RedisClient()
    return RedisClient.instance
  }
}

export default RedisClient
