import { beforeEach, describe, expect, it, vi } from 'vitest'

import { createPacketStub } from '../../__tests__/shared-mocks'
import { GSI_STALE_AFTER_MS } from '../../dota/lib/get-current-match-id.js'
import { expirePendingGsi, handleStreamStatusTransition } from '../handle-stream-status-transition'

const createIo = () => {
  const emit = vi.fn((_event: string, ..._args: unknown[]) => {})
  const to = vi.fn((_room: string) => ({ emit }))

  return {
    emit,
    io: { to },
    to,
  }
}

type TransitionClient = Parameters<typeof handleStreamStatusTransition>[0]['client']

const createClient = (streamOnline: boolean): TransitionClient => ({
  gsi: createPacketStub({ map: { matchid: '7777777777' } }),
  gsiUpdatedAt: 123,
  name: 'tester',
  stream_online: streamOnline,
  token: 'token-1',
})

describe(expirePendingGsi, () => {
  it('expires offline packets only after the promotion window and leaves live data alone', () => {
    const client = createClient(false)
    const live = client.gsi
    const pending = createPacketStub()
    client.pendingGsi = pending
    client.pendingGsiUpdatedAt = 100
    expirePendingGsi(client, 100 + GSI_STALE_AFTER_MS)
    expect(client.pendingGsi).toBe(pending)
    expirePendingGsi(client, 101 + GSI_STALE_AFTER_MS)
    expect(client.pendingGsi).toBeUndefined()
    expect(client.pendingGsiUpdatedAt).toBeUndefined()
    expect(client.gsi).toBe(live)
    expect(client.gsiUpdatedAt).toBe(123)
  })
})

describe(handleStreamStatusTransition, () => {
  const logger = {
    error: vi.fn(() => {}),
  }

  beforeEach(() => {
    logger.error.mockClear()
  })

  it('emits refresh-settings when a stream goes offline', () => {
    const { emit, io, to } = createIo()
    const disable = vi.fn(() => {})
    const client = createClient(false)

    const result = handleStreamStatusTransition({
      client,
      connectedUser: { disable },
      io,
      logger,
      oldStreamOnline: true,
    })

    expect(result).toStrictEqual({ cameOnline: false, changed: true, wentOffline: true })
    expect(to).toHaveBeenCalledWith('token-1')
    expect(emit).toHaveBeenCalledWith('refresh-settings', 'mutate')
    expect(client.gsi).toBeUndefined()
    expect(client.gsiUpdatedAt).toBeUndefined()
    expect(disable).toHaveBeenCalledOnce()
  })

  it('emits refresh-settings and enables the GSI handler when a stream comes online', () => {
    const { emit, io, to } = createIo()
    const enable = vi.fn(() => {})

    const result = handleStreamStatusTransition({
      client: createClient(true),
      connectedUser: { enable },
      io,
      logger,
      oldStreamOnline: false,
    })

    expect(result).toStrictEqual({ cameOnline: true, changed: true, wentOffline: false })
    expect(to).toHaveBeenCalledWith('token-1')
    expect(emit).toHaveBeenCalledWith('refresh-settings', 'mutate')
    expect(enable).toHaveBeenCalledOnce()
  })

  it('promotes a recently buffered offline GSI packet when the stream comes online', () => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-09-02T12:00:00.000Z'))
    const { io } = createIo()
    const pendingGsi = createPacketStub({ map: { matchid: '8888888888' } })
    const client = {
      ...createClient(true),
      gsi: undefined,
      gsiUpdatedAt: undefined,
      pendingGsi,
      pendingGsiUpdatedAt: Date.now() - 30_000,
    }

    handleStreamStatusTransition({
      client,
      connectedUser: null,
      io,
      logger,
      oldStreamOnline: false,
    })

    expect(client.gsi).toBe(pendingGsi)
    expect(client.gsiUpdatedAt).toBe(Date.now() - 30_000)
    expect(client.pendingGsi).toBeUndefined()
    expect(client.pendingGsiUpdatedAt).toBeUndefined()
    vi.useRealTimers()
  })

  it('still emits refresh-settings when a stream comes online without a GSI handler', () => {
    const { emit, io } = createIo()

    handleStreamStatusTransition({
      client: createClient(true),
      connectedUser: null,
      io,
      logger,
      oldStreamOnline: false,
    })

    expect(emit).toHaveBeenCalledWith('refresh-settings', 'mutate')
  })

  it('does not let enable failures block the refresh-settings emit', () => {
    const { emit, io } = createIo()
    const enable = vi.fn(() => {
      throw new Error('enable failed')
    })

    expect(() =>
      handleStreamStatusTransition({
        client: createClient(true),
        connectedUser: { enable },
        io,
        logger,
        oldStreamOnline: false,
      })
    ).not.toThrow()

    expect(emit).toHaveBeenCalledWith('refresh-settings', 'mutate')
    expect(logger.error).toHaveBeenCalledOnce()
  })
})
