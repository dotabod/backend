import { beforeEach, describe, expect, it, vi } from 'vitest'

import type { genericSubscribe as GenericSubscribe } from '../subscribe-chat-messages-for-user.ts'
import type { TwitchEventTypes } from '../twitch-event-types.ts'
import { eventSubMap, resetState, runSubscriptionHealthCheck, state } from './shared-mocks.ts'

type SubscriptionType = keyof TwitchEventTypes

const TYPES = [
  'stream.online',
  'stream.offline',
  'user.update',
  'channel.chat.message',
] as const satisfies readonly SubscriptionType[]
const ACCOUNTS = ['1', '2', '3']
// A fake Twitch: one page per account, and 409 for a subscription that exists.
const existing = new Set<string>()
const posts: string[] = []
const requestedPages: number[] = []
const succeed = (): Response | null => null
let failPage: (page: number) => Response | null = succeed

const listPage = function listPage(url: string): Response {
  const page = Number(new URL(url).searchParams.get('after') ?? 0)
  requestedPages.push(page)
  const failure = failPage(page)
  if (failure !== null) {
    return failure
  }
  const id = ACCOUNTS[page]
  return Response.json({
    data: TYPES.filter((type) => existing.has(`${id}:${type}`)).map((type) => ({
      condition: type === 'user.update' ? { user_id: id } : { broadcaster_user_id: id },
      id: `real-${id}-${type}`,
      status: 'enabled',
      transport: { method: 'conduit' },
      type,
    })),
    pagination: page + 1 < ACCOUNTS.length ? { cursor: String(page + 1) } : {},
  })
}

const createSubscription = function createSubscription(body: string): Response {
  const type = /"type":"(?<type>[^"]+)"/u.exec(body)?.groups?.type
  const id = /"(?:broadcaster_user_id|user_id)":"(?<id>\d+)"/u.exec(body)?.groups?.id
  const key = `${id}:${type}`
  posts.push(key)
  if (existing.has(key)) {
    return new Response('', { status: 409 })
  }
  existing.add(key)
  return Response.json({ data: [{ id: `new-${key}`, status: 'enabled' }] }, { status: 202 })
}

vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
  const request = new Request(input, init)
  return request.method === 'POST'
    ? createSubscription(await request.text())
    : listPage(request.url)
})

// The shared harness replaces genericSubscribe. These tests need the real one.
vi.stubEnv('TWITCH_BOT_PROVIDERID', '999')
const { genericSubscribe } = await vi.importActual<{ genericSubscribe: typeof GenericSubscribe }>(
  '../subscribe-chat-messages-for-user'
)
const { conflictingTypes, subscriptionScan } = await import('../chat-sub-ids')
const { ensureSubscriptionsLoaded } = await import('../fetch-existing-subscriptions')

const waits: number[] = []
const waitForRetry = async function waitForRetry(delayMs: number): Promise<void> {
  waits.push(delayMs)
  await Promise.resolve()
}

const unavailable = (): Response => new Response('', { status: 503 })

const failOnce = function failOnce(page: number, fail: () => Response): void {
  let failed = false
  failPage = (requested) => {
    if (failed || requested !== page) {
      return null
    }
    failed = true
    return fail()
  }
}

describe('subscription scan recovery', () => {
  beforeEach(() => {
    resetState()
    state.accountIds = ACCOUNTS
    state.subscribeResult = async (userId, type) =>
      await genericSubscribe('conduit-1', userId, type)
    existing.clear()
    for (const id of ACCOUNTS) {
      for (const type of TYPES) {
        existing.add(`${id}:${type}`)
      }
    }
    eventSubMap.clear()
    conflictingTypes.clear()
    subscriptionScan.complete = false
    subscriptionScan.consecutiveFailures = 0
    posts.length = 0
    requestedPages.length = 0
    waits.length = 0
    failPage = succeed
  })

  it.each([
    ['a server error', unavailable],
    ['an invalid body', () => Response.json({ error: 'nope' })],
    [
      'a dropped connection',
      () => {
        throw new TypeError('fetch failed')
      },
    ],
  ])('retries only the page that hit %s', async (_name, fail) => {
    failOnce(1, fail)

    await ensureSubscriptionsLoaded(waitForRetry)
    await runSubscriptionHealthCheck(waitForRetry)

    expect(requestedPages).toStrictEqual([0, 1, 1, 2])
    expect(waits).toStrictEqual([1000])
    expect(eventSubMap.size).toBe(3)
    expect(posts).toHaveLength(0)
  })

  it('waits for the reset time after a 429', async () => {
    const reset = Math.ceil(Date.now() / 1000) + 40
    failOnce(
      1,
      () => new Response('', { headers: { 'Ratelimit-Reset': String(reset) }, status: 429 })
    )

    await ensureSubscriptionsLoaded(waitForRetry)

    expect(waits).toHaveLength(1)
    expect(waits[0]).toBeGreaterThan(38_000)
    expect(waits[0]).toBeLessThanOrEqual(41_000)
  })

  it('stops retrying a page after six attempts', async () => {
    failPage = unavailable
    await expect(ensureSubscriptionsLoaded(waitForRetry)).rejects.toThrow('status 503')
    expect(waits).toStrictEqual([1000, 2000, 4000, 8000, 16_000])
  })

  it('scans again instead of repairing from a partial scan', async () => {
    existing.delete('3:stream.online')
    failPage = (page) => (page === 1 ? unavailable() : null)
    await expect(ensureSubscriptionsLoaded(waitForRetry)).rejects.toThrow('status 503')
    await expect(runSubscriptionHealthCheck(waitForRetry)).rejects.toThrow('status 503')
    expect(posts).toHaveLength(0)

    failPage = succeed
    await runSubscriptionHealthCheck(waitForRetry)

    expect(posts).toStrictEqual(['3:stream.online'])
    expect(eventSubMap.get('2')?.['stream.online']).toBe('real-2-stream.online')
  })

  it('scans again when the first scan found nothing', async () => {
    failOnce(0, () => Response.json({ data: [], pagination: {}, total: 0 }))
    await ensureSubscriptionsLoaded(waitForRetry)
    expect(eventSubMap.size).toBe(0)

    await runSubscriptionHealthCheck(waitForRetry)

    expect(requestedPages).toStrictEqual([0, 0, 1, 2])
    expect(posts).toHaveLength(0)
  })

  it('shares a scan that is still running', async () => {
    await Promise.all([
      ensureSubscriptionsLoaded(waitForRetry),
      runSubscriptionHealthCheck(waitForRetry),
    ])

    expect(requestedPages).toStrictEqual([0, 1, 2])
    expect(posts).toHaveLength(0)
  })

  it('repairs without a full scan after three failures, asking once per subscription', async () => {
    existing.delete('3:stream.online')
    failPage = (page) => (page === 1 ? unavailable() : null)
    subscriptionScan.consecutiveFailures = 2

    const first = await runSubscriptionHealthCheck(waitForRetry)

    expect(first.fixedSubscriptions).toBe(1)
    expect(posts).toHaveLength(8)
    expect(eventSubMap.get('3')).toStrictEqual({ 'stream.online': 'new-3:stream.online' })

    await runSubscriptionHealthCheck(waitForRetry)
    expect(posts).toHaveLength(8)
  })
})
