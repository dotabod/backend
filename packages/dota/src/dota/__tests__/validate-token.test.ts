import { beforeEach, describe, expect, it, vi } from 'vitest'

import {
  createGsiHandlerStub,
  createPacketStub,
  createSocketClientStub,
} from '../../__tests__/shared-mocks'
import type { Packet } from '../../types'
import type { GsiResponse } from '../gsi-response.js'
import type { ValidateTokenRequest } from '../validate-token'

const getDBUserMock = vi.fn()
const recordGsiActivityMock = vi.fn()

vi.doMock('@dotabod/shared-utils', () => ({
  logger: { info: vi.fn() },
}))

vi.doMock(import('../../db/get-db-user'), () => ({
  default: getDBUserMock,
}))

vi.doMock(import('../setup-signals'), () => ({
  recordGsiActivity: recordGsiActivityMock,
}))

const { gsiHandlers, invalidTokens, lookingupToken, pendingCheckAuth } =
  await import('../lib/consts')
const { DISCARDED_REPLY_DELAY_MS, validateTokenRequest: validateToken } =
  await import('../validate-token')

const makeRequest = function makeRequest(token = 'token-1'): ValidateTokenRequest {
  return {
    body: {
      ...createPacketStub({ player: { activity: 'playing' } }),
      auth: { token },
    },
    headers: {},
    socket: { remoteAddress: '127.0.0.1' },
  }
}

interface ResponseHarness {
  response: GsiResponse
  statusCalls: number[]
  bodies: string[]
}

const makeResponse = function makeResponse(): ResponseHarness {
  const statusCalls: number[] = []
  const bodies: string[] = []
  const response: GsiResponse = {
    end(value) {
      bodies.push(value)
    },
    writeHead(code) {
      statusCalls.push(code)
    },
  }
  return { bodies, response, statusCalls }
}

interface TestClient {
  gsi?: Packet
  gsiUpdatedAt?: number
  pendingGsi?: Packet
  pendingGsiUpdatedAt?: number
  stream_online: boolean
  token: string
}

const makeClient = function makeClient(token = 'token-1', streamOnline = true): TestClient {
  return {
    stream_online: streamOnline,
    token,
  }
}

describe('validateToken cleanup', () => {
  beforeEach(() => {
    getDBUserMock.mockReset()
    recordGsiActivityMock.mockReset()
    gsiHandlers.clear()
    invalidTokens.clear()
    lookingupToken.clear()
    pendingCheckAuth.clear()
  })

  it('answers a second game of the streamer without using its packet', async () => {
    const client = createSocketClientStub({ stream_online: true, token: 'token-1' })
    gsiHandlers.set(client.token, createGsiHandlerStub(client))
    const send = async (steamid: string, matchid: string) => {
      const map = { customgamename: '', matchid, win_team: 'none' }
      const packet = createPacketStub({ map, player: { activity: 'playing', steamid } })
      const body = { ...packet, auth: { token: client.token } }
      const { bodies, response } = makeResponse()
      const admitted = await validateToken({ ...makeRequest(), body }, response)
      return { admitted, bodies, body }
    }

    const first = await send('76561197960265729', '101')
    const second = await send('76561197960265730', '102')

    expect([first.admitted, second.admitted]).toStrictEqual([true, false])
    expect(second.bodies).toStrictEqual(['{"status":"ok"}'])
    expect(client.gsi).toBe(first.body)
  })

  it('uses the cached client for both offline and live packets without a lookup', async () => {
    vi.useFakeTimers()
    try {
      const client = createSocketClientStub({ token: 'token-1' })
      gsiHandlers.set(client.token, createGsiHandlerStub(client))
      const offline = makeRequest()
      const first = makeResponse()
      const admittedOffline = await validateToken(offline, first.response)
      expect([admittedOffline, client.pendingGsiUpdatedAt]).toStrictEqual([false, Date.now()])
      expect(client.pendingGsi).toBe(offline.body)
      vi.advanceTimersByTime(DISCARDED_REPLY_DELAY_MS - 1)
      const earlyReplies = first.bodies.length

      client.stream_online = true
      const live = makeRequest()
      const second = makeResponse()
      const admittedLive = await validateToken(live, second.response)
      expect(client.gsi).toBe(live.body)
      expect([
        admittedLive,
        client.gsiUpdatedAt,
        client.pendingGsi,
        client.pendingGsiUpdatedAt,
        second.bodies,
      ]).toStrictEqual([true, Date.now(), undefined, undefined, []])
      vi.advanceTimersByTime(1)
      expect([earlyReplies, first.bodies]).toStrictEqual([0, ['{"error":"Stream offline"}']])
    } finally {
      vi.useRealTimers()
    }
  })

  it('records setup activity without a lookup or pending entry for cached clients', async () => {
    const client = createSocketClientStub({ stream_online: true, token: 'token-1' })
    gsiHandlers.set(client.token, createGsiHandlerStub(client))
    await validateToken(makeRequest(), makeResponse().response)
    expect(recordGsiActivityMock).toHaveBeenCalledExactlyOnceWith(client.token)
    expect(getDBUserMock).not.toHaveBeenCalled()
    expect(pendingCheckAuth.size).toBe(0)
  })

  it('handles a failed setup signal on the cached path like a failed lookup', async () => {
    vi.useFakeTimers()
    try {
      const client = createSocketClientStub({ stream_online: true, token: 'token-1' })
      gsiHandlers.set(client.token, createGsiHandlerStub(client))
      recordGsiActivityMock.mockImplementationOnce(() => {
        throw new Error('signal failed')
      })
      const { response, bodies } = makeResponse()
      await expect(validateToken(makeRequest(), response)).resolves.toBeFalsy()
      expect(bodies).toStrictEqual([])
      vi.advanceTimersByTime(DISCARDED_REPLY_DELAY_MS)
      expect(bodies).toStrictEqual(['{"error":"Invalid token, skipping auth check"}'])
      expect(pendingCheckAuth.has(client.token)).toBeFalsy()
      expect(getDBUserMock).not.toHaveBeenCalled()
    } finally {
      vi.useRealTimers()
    }
  })

  it.each([lookingupToken, pendingCheckAuth])(
    'honors pending guard %# even with a cached handler',
    async (pending) => {
      const client = createSocketClientStub({ stream_online: true, token: 'token-1' })
      gsiHandlers.set(client.token, createGsiHandlerStub(client))
      pending.set(client.token, true)
      const { response, bodies } = makeResponse()
      await expect(validateToken(makeRequest(), response)).resolves.toBeFalsy()
      expect(bodies).toStrictEqual([
        '{"error":"Still validating token, skipping requests until auth"}',
      ])
      expect(pending.has(client.token)).toBeTruthy()
      expect(recordGsiActivityMock).not.toHaveBeenCalled()
      expect(getDBUserMock).not.toHaveBeenCalled()
    }
  )

  it('preserves the delayed invalid response for a missing token', async () => {
    vi.useFakeTimers()
    const request = makeRequest()
    delete request.body.auth
    const { response, bodies } = makeResponse()

    await expect(validateToken(request, response)).resolves.toBeFalsy()
    expect(bodies).toStrictEqual([])
    vi.advanceTimersByTime(DISCARDED_REPLY_DELAY_MS)
    expect(bodies).toStrictEqual(['{"error":"Invalid token, skipping auth check"}'])
    expect(getDBUserMock).not.toHaveBeenCalled()
    vi.useRealTimers()
  })

  it('rejects non-string tokens before caching or looking up a user', async () => {
    const request = makeRequest()
    Object.assign(request.body, { auth: { token: 123 } })
    const { response, bodies } = makeResponse()

    const live = await validateToken(request, response)

    expect(bodies).toStrictEqual(['{"error":"Invalid request! No token provided."}'])
    expect(getDBUserMock).not.toHaveBeenCalled()
    expect(live).toBeFalsy()
    expect(pendingCheckAuth.size).toBe(0)
  })

  it('releases pending auth after a successful online lookup and assigns GSI', async () => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-09-02T12:00:00.000Z'))
    const request = makeRequest()
    const { response, bodies } = makeResponse()
    const client = makeClient()
    getDBUserMock.mockResolvedValue({ result: client })

    const live = await validateToken(request, response)

    expect(client.gsi).toBe(request.body)
    expect([client.gsiUpdatedAt, client.pendingGsi, client.pendingGsiUpdatedAt]).toStrictEqual([
      Date.now(),
      undefined,
      undefined,
    ])
    expect(recordGsiActivityMock).toHaveBeenCalledWith('token-1')
    expect([live, bodies, pendingCheckAuth.has('token-1')]).toStrictEqual([true, [], false])
    vi.useRealTimers()
  })

  it('caches the latest GSI while offline without dispatching game events', async () => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-09-02T12:00:00.000Z'))
    const request = makeRequest()
    const { response, statusCalls, bodies } = makeResponse()
    const client = makeClient('token-1', false)
    getDBUserMock.mockResolvedValue({ result: client })

    const live = await validateToken(request, response)
    const receivedAt = Date.now()
    vi.advanceTimersByTime(DISCARDED_REPLY_DELAY_MS)

    expect(statusCalls).toStrictEqual([200])
    expect(bodies).toStrictEqual(['{"error":"Stream offline"}'])
    expect(client.pendingGsi).toBe(request.body)
    expect([client.pendingGsiUpdatedAt, client.gsi, client.gsiUpdatedAt]).toStrictEqual([
      receivedAt,
      undefined,
      undefined,
    ])
    expect([live, pendingCheckAuth.has('token-1')]).toStrictEqual([false, false])
    vi.useRealTimers()
  })

  it('leaves blocking a failed lookup to getDBUser and releases pending auth', async () => {
    vi.useFakeTimers()
    const request = makeRequest()
    const { response, statusCalls, bodies } = makeResponse()
    getDBUserMock.mockResolvedValue({ result: null })

    await validateToken(request, response)
    vi.advanceTimersByTime(DISCARDED_REPLY_DELAY_MS)

    expect(statusCalls).toStrictEqual([200])
    expect(bodies).toStrictEqual(['{"error":"Invalid token, skipping auth check"}'])
    expect(invalidTokens.has('token-1')).toBeFalsy()
    expect(pendingCheckAuth.has('token-1')).toBeFalsy()
    vi.useRealTimers()
  })

  it('caches a rejected lookup and releases pending auth', async () => {
    vi.useFakeTimers()
    const request = makeRequest()
    const { response, statusCalls, bodies } = makeResponse()
    getDBUserMock.mockRejectedValue(new Error('lookup failed'))

    await validateToken(request, response)
    vi.advanceTimersByTime(DISCARDED_REPLY_DELAY_MS)

    expect(statusCalls).toStrictEqual([200])
    expect(bodies).toStrictEqual(['{"error":"Invalid token, skipping auth check"}'])
    expect(invalidTokens.has('token-1')).toBeTruthy()
    expect(pendingCheckAuth.has('token-1')).toBeFalsy()
    vi.useRealTimers()
  })

  it('holds the reply to a discarded packet so the GSI client waits before sending again', async () => {
    vi.useFakeTimers()
    const client = createSocketClientStub({ stream_online: true, token: 'token-1' })
    gsiHandlers.set(client.token, createGsiHandlerStub(client))
    invalidTokens.add('token-1')
    const { response, bodies } = makeResponse()

    await validateToken(makeRequest(), response)
    vi.advanceTimersByTime(DISCARDED_REPLY_DELAY_MS - 1)
    const repliesBeforeDelay = [...bodies]
    vi.advanceTimersByTime(1)

    expect(repliesBeforeDelay).toStrictEqual([])
    expect(bodies).toStrictEqual(['{"error":"Invalid token, skipping auth check"}'])
    expect(getDBUserMock).not.toHaveBeenCalled()
    vi.useRealTimers()
  })

  it('rejects a concurrent request while retaining the lock until the first lookup finishes', async () => {
    const lookupGate: { release?: () => void } = {}
    getDBUserMock.mockImplementation(async () => {
      await new Promise<void>((resolve) => {
        lookupGate.release = resolve
      })
      return { result: makeClient() }
    })
    const firstRequest = makeRequest()
    const firstResponse = makeResponse()

    const firstValidation = validateToken(firstRequest, firstResponse.response)
    expect(pendingCheckAuth.has('token-1')).toBeTruthy()

    const secondResponse = makeResponse()
    await validateToken(makeRequest(), secondResponse.response)

    expect(getDBUserMock).toHaveBeenCalledOnce()
    expect([secondResponse.statusCalls, secondResponse.bodies]).toStrictEqual([
      [200],
      ['{"error":"Still validating token, skipping requests until auth"}'],
    ])
    expect(pendingCheckAuth.has('token-1')).toBeTruthy()

    const releaseLookup = lookupGate.release
    if (releaseLookup === undefined) {
      throw new Error('lookup did not start')
    }
    releaseLookup()
    const admitted = await firstValidation
    expect([admitted, pendingCheckAuth.has('token-1')]).toStrictEqual([true, false])
  })
})
