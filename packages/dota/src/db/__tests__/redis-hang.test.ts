// A server that accepts connections but never answers does not close the socket, so node-redis
// alone would wait for it forever. Kept apart from the other outage tests because it is slow.
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'

import { FakeRedisServer } from './fake-redis-server'

const HOST = `127.1.${1 + (process.pid % 200)}.${2 + (Math.floor(process.pid / 200) % 200)}`
vi.stubEnv('HOST_REDIS', HOST)

const { redisClient } = await import('../redis-instance')
const redis = new FakeRedisServer(HOST)

describe('hanging redis', () => {
  beforeAll(async () => {
    await redis.start()
    await redisClient.connectClient()
    await redisClient.connectSubscriber()
  })

  afterAll(async () => {
    await redisClient.client.disconnect()
    await redisClient.subscriber.disconnect()
    await redis.stop()
  })

  it('rejects waiting commands and replaces the connection', async () => {
    redis.hanging = true
    await expect(redisClient.client.get('key')).rejects.toThrow('Disconnects client')
    redis.hanging = false

    await vi.waitFor(
      () => {
        expect(redisClient.client.isReady && redisClient.subscriber.isReady).toBeTruthy()
      },
      { interval: 100, timeout: 25_000 }
    )
    await expect(redisClient.client.get('key')).resolves.toBeNull()
  }, 60_000)
})
