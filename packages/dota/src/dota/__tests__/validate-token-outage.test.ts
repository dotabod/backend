import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { createPacketStub } from '../../__tests__/shared-mocks'
import {
  dbState,
  invalidTokens,
  lookingupToken,
  resetDbState,
  resetUserCaches,
} from '../../db/__tests__/db-mocks.ts'
import type { GsiResponse } from '../gsi-response.js'

// Runs the real getDBUser and invalid token cache, so the block each failure
// ends up with is the one production would apply.
const { supabase } = await import('@dotabod/shared-utils')
const { redisClient } = await import('../../db/redis-instance')
const { default: getDBUser } = await import('../../db/get-db-user')
const { pendingCheckAuth } = await import('../lib/consts')
const { EPHEMERAL_TTL_MS, REDIS_KEY_PREFIX, TTL_MS, TTL_SECONDS } =
  await import('../lib/invalid-tokens')
const { validateTokenRequest } = await import('../validate-token')

const TOKEN = 'user-1'
const setEx = vi.fn<(key: string, ttl: number, value: string) => Promise<string>>()
const response: GsiResponse = { end: () => {}, writeHead: () => {} }

const sendPacket = async function sendPacket(): Promise<boolean> {
  return await validateTokenRequest(
    { body: { ...createPacketStub(), auth: { token: TOKEN } }, headers: {}, socket: {} },
    response
  )
}

const USER_ROW = {
  Account: { providerAccountId: 'twitch-1', requires_refresh: false },
  SteamAccount: [],
  banned_at: null,
  id: TOKEN,
  name: 'Streamer',
  settings: [],
  stream_online: true,
  subscriptions: [],
}

const returnError = function returnError(): void {
  dbState.tableResults.users = {
    data: null,
    error: { code: '08006', message: 'connection failure' },
  }
}

const throwError = function throwError(): void {
  vi.spyOn(supabase, 'from').mockImplementation(() => {
    throw new Error('fetch failed')
  })
}

const recover = function recover(): void {
  vi.restoreAllMocks()
  dbState.tableResults.users = { data: USER_ROW, error: null }
}

describe('token validation during a database outage', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    resetDbState()
    resetUserCaches()
    pendingCheckAuth.clear()
    setEx.mockReset().mockResolvedValue('OK')
    Object.defineProperty(redisClient, 'client', {
      configurable: true,
      value: { del: async () => await Promise.resolve(1), isReady: true, setEx },
      writable: true,
    })
  })

  afterEach(() => {
    vi.restoreAllMocks()
    vi.useRealTimers()
  })

  it.each([
    { fail: returnError, kind: 'returned' },
    { fail: throwError, kind: 'thrown' },
  ])('blocks for 5 minutes without persisting after a $kind error', async ({ fail }) => {
    fail()
    await expect(sendPacket()).resolves.toBeFalsy()
    expect(setEx).not.toHaveBeenCalled()
    expect([lookingupToken.size, pendingCheckAuth.size]).toStrictEqual([0, 0])

    recover()
    vi.advanceTimersByTime(EPHEMERAL_TTL_MS - 1)
    await expect(sendPacket()).resolves.toBeFalsy()
    vi.advanceTimersByTime(1)
    await expect(sendPacket()).resolves.toBeTruthy()
  })

  it.each([
    { fail: returnError, kind: 'returned' },
    { fail: throwError, kind: 'thrown' },
  ])('queries the database once per 5 minutes while errors are $kind', async ({ fail }) => {
    fail()
    const from = vi.spyOn(supabase, 'from')
    await sendPacket()
    await sendPacket()
    await sendPacket()
    expect(from).toHaveBeenCalledOnce()
    vi.advanceTimersByTime(EPHEMERAL_TTL_MS)
    await sendPacket()
    await sendPacket()
    expect(from).toHaveBeenCalledTimes(2)
  })

  it('handles a thrown accounts lookup the same way for Twitch ID callers', async () => {
    throwError()
    await expect(getDBUser({ twitchId: 'twitch-1' })).resolves.toMatchObject({ result: null })
    expect(setEx).not.toHaveBeenCalled()
    expect(lookingupToken.size).toBe(0)

    recover()
    dbState.tableResults.accounts = { data: { userId: TOKEN }, error: null }
    vi.advanceTimersByTime(EPHEMERAL_TTL_MS)
    const { result } = await getDBUser({ twitchId: 'twitch-1' })
    expect(result?.token).toBe(TOKEN)
  })

  it.each([
    {
      kind: 'a missing user',
      result: { data: null, error: { code: 'PGRST116', message: '0 rows' } },
    },
    {
      kind: 'a banned user',
      result: { data: { ...USER_ROW, banned_at: '2026-01-01T00:00:00.000Z' }, error: null },
    },
    {
      kind: 'an account that needs a refresh',
      result: {
        data: { ...USER_ROW, Account: { providerAccountId: 'twitch-1', requires_refresh: true } },
        error: null,
      },
    },
    {
      kind: 'a user without an account',
      result: { data: { ...USER_ROW, Account: [] }, error: null },
    },
  ])('persists a 24-hour block for $kind', async ({ result }) => {
    dbState.tableResults.users = result
    await expect(sendPacket()).resolves.toBeFalsy()
    expect(setEx).toHaveBeenCalledExactlyOnceWith(`${REDIS_KEY_PREFIX}${TOKEN}`, TTL_SECONDS, '1')
    vi.advanceTimersByTime(TTL_MS - 1)
    expect(invalidTokens.has(TOKEN)).toBeTruthy()
    vi.advanceTimersByTime(1)
    expect(invalidTokens.has(TOKEN)).toBeFalsy()
  })
})
