import { once } from 'node:events'
import { createServer } from 'node:http'
import { setImmediate } from 'node:timers/promises'

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { z } from 'zod'

import { ErrorReporter, scrubText } from '../src/error-reporter'
import { createAppLogger } from '../src/logger-impl'

const userId = 'cm3x9k2p10000abcd1234efgh'
const bodies: string[] = []
const server = createServer((request, response) => {
  let body = ''
  request.on('data', (chunk: Buffer) => {
    body += chunk.toString()
  })
  request.on('end', () => {
    bodies.push(body)
    response.end('{}')
  })
})

const flush = async (logger: ReturnType<typeof createAppLogger>): Promise<string[]> => {
  // Winston hands lines to its transports through a stream.
  await setImmediate()
  await Promise.all(
    logger.transports.map(async (transport) => {
      if (transport instanceof ErrorReporter) {
        await transport.flush(2000)
      }
    })
  )
  return bodies
}

const exceptionEvent = z.object({
  exception: z.object({
    values: z.array(
      z.object({
        stacktrace: z.object({ frames: z.array(z.object({ filename: z.string().optional() })) }),
        type: z.string(),
        value: z.string(),
      })
    ),
  }),
  fingerprint: z.array(z.string()),
})

// An envelope is three lines of JSON: its header, the item header and the event.
const parseExceptionEvent = (envelope = '') =>
  exceptionEvent.parse(JSON.parse(envelope.split('\n').at(-1) ?? ''))

describe('error reporting', () => {
  beforeEach(async () => {
    bodies.length = 0
    vi.spyOn(console, 'log').mockReturnValue()
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    const { port } = z.object({ port: z.number() }).parse(server.address())
    vi.stubEnv('SENTRY_DSN', `http://public@127.0.0.1:${port}/1`)
    vi.stubEnv('SERVICE_CONTEXT', 'packages/dota')
    vi.stubEnv('COMMIT_HASH', 'abc123')
  })

  afterEach(async () => {
    vi.unstubAllEnvs()
    vi.restoreAllMocks()
    server.closeAllConnections()
    server.close()
    await once(server, 'close')
  })

  it('sends nothing without a DSN', () => {
    vi.stubEnv('SENTRY_DSN', '')

    expect(createAppLogger().transports).toHaveLength(1)
  })

  it('reports the logged error with its service, release and safe fields', async () => {
    const logger = createAppLogger()
    logger.error('Failed to open bet', {
      error: new Error('Twitch said no'),
      matchId: '8123456789',
    })
    const [event] = await flush(logger)

    expect(event).toContain('"value":"Twitch said no"')
    expect(event).toContain('"operation":"Failed to open bet"')
    expect(event).toContain('"service":"dota"')
    expect(event).toContain('"release":"abc123"')
    expect(event).toContain('"matchId":"8123456789"')
  })

  it('finds an error passed as the second argument', async () => {
    const logger = createAppLogger()
    logger.error('could not whisper', new Error('socket closed'))
    const [event] = await flush(logger)

    expect(event).toContain('"value":"socket closed"')
  })

  it('sends only the message when no error is attached', async () => {
    const logger = createAppLogger()
    logger.error('Failed to connect')
    const [event] = await flush(logger)

    expect(event).toContain('"message":"Failed to connect"')
    expect(event).toContain('"fingerprint":["dota","Failed to connect"]')
    expect(event).not.toContain('"exception"')
    expect(event).not.toContain('"stacktrace"')
  })

  it('keeps the type and stack of a logged error and its cause', async () => {
    const logger = createAppLogger()
    const cause = new RangeError('socket closed')
    logger.error('Failed to open bet', { error: new TypeError('Twitch said no', { cause }) })
    const [envelope] = await flush(logger)
    const { exception, fingerprint } = parseExceptionEvent(envelope)

    expect(fingerprint).toStrictEqual(['{{ default }}', 'dota', 'Failed to open bet'])
    expect(exception.values.map(({ type, value }) => `${type}: ${value}`)).toStrictEqual([
      'RangeError: socket closed',
      'TypeError: Twitch said no',
    ])
    for (const { stacktrace } of exception.values) {
      expect(stacktrace.frames.at(-1)?.filename).toContain('error-reporter.test.ts')
    }
  })

  it('keeps tokens and account IDs on the host', async () => {
    const logger = createAppLogger()
    logger.error(`Error sending message to user ${userId}`, {
      error: new Error(`user ${userId} rejected`, { cause: new Error('Bearer abc.def') }),
      token: userId,
      twitchId: '123456789',
      user: { email: 'streamer@example.com' },
    })
    logger.error('Database rejected', {
      error: { code: '23505', details: `Key (${userId})`, message: 'duplicate key' },
    })
    const sent = await flush(logger)
    const events = sent.join('\n')

    expect(events).toContain('23505')
    for (const secret of [userId, 'abc.def', '123456789', 'streamer@example.com']) {
      expect(events).not.toContain(secret)
    }
  })

  it('reports a repeating failure once and counts the rest', async () => {
    const now = vi.spyOn(Date, 'now')
    const logger = createAppLogger()
    for (let attempt = 0; attempt < 50; attempt += 1) {
      logger.error('Supabase is down')
    }
    await expect(flush(logger)).resolves.toHaveLength(1)

    now.mockReturnValue(performance.timeOrigin + performance.now() + 61_000)
    logger.error('Supabase is down')
    const events = await flush(logger)

    expect(events).toHaveLength(2)
    expect(events[1]).toContain('"skipped":49')
  })

  it('ignores warnings', async () => {
    const logger = createAppLogger()
    logger.warn('Retrying')

    await expect(flush(logger)).resolves.toHaveLength(0)
  })
})

describe(scrubText, () => {
  it('keeps the readable part of a message', () => {
    expect(scrubText('GET https://api.twitch.tv/users?id=1 returned 401')).toBe(
      'GET https://api.twitch.tv/users returned 401'
    )
  })
})
