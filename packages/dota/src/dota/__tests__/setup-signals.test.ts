import { beforeEach, describe, expect, it, vi } from 'vitest'

const upsert = vi.hoisted(() => vi.fn())

vi.mock('@dotabod/shared-utils', () => ({
  logger: { info: vi.fn() },
  supabase: {
    from: vi.fn(() => ({ upsert })),
  },
}))

const { recordGsiActivity, recordOverlaySocketActivity } = await import('../setup-signals')

describe('setup activity signals', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-09-04T12:00:00.000Z'))
    upsert.mockReset()
    upsert.mockResolvedValue({ error: null })
  })

  it('records first-seen and last-seen when GSI activity first arrives', async () => {
    recordGsiActivity('gsi-user')
    await vi.runAllTimersAsync()

    expect(upsert).toHaveBeenCalledWith(
      expect.objectContaining({ key: 'gsi_first_seen_at', userId: 'gsi-user' }),
      expect.objectContaining({ ignoreDuplicates: true })
    )
    expect(upsert).toHaveBeenCalledWith(
      expect.objectContaining({ key: 'gsi_last_seen_at', userId: 'gsi-user' }),
      expect.objectContaining({ ignoreDuplicates: false })
    )
  })

  it('throttles repeated last-seen writes for the same GSI user', async () => {
    recordGsiActivity('throttled-gsi-user')
    recordGsiActivity('throttled-gsi-user')
    await vi.runAllTimersAsync()

    expect(upsert).toHaveBeenCalledTimes(2)
  })

  it('groups last-seen writes across users and preserves the observation time', async () => {
    recordGsiActivity('gsi-batch')
    await vi.advanceTimersByTimeAsync(500)
    recordOverlaySocketActivity('overlay-batch')
    recordGsiActivity('gsi-batch')
    expect(upsert).toHaveBeenCalledTimes(2)
    await vi.advanceTimersByTimeAsync(500)
    expect(upsert).toHaveBeenLastCalledWith(
      [
        {
          key: 'gsi_last_seen_at',
          updated_at: '2026-09-04T12:00:00.000Z',
          userId: 'gsi-batch',
          value: true,
        },
        {
          key: 'overlay_socket_last_seen_at',
          updated_at: '2026-09-04T12:00:00.500Z',
          userId: 'overlay-batch',
          value: true,
        },
      ],
      { ignoreDuplicates: false, onConflict: 'userId, key' }
    )
  })

  it('bounds bursts and clears the pending timer on an early flush', async () => {
    for (let i = 0; i < 50; i += 1) {
      recordGsiActivity(`burst-${i}`)
    }
    await vi.runAllTimersAsync()
    expect(upsert).toHaveBeenCalledTimes(51)
    expect(upsert.mock.calls.at(-1)?.[0]).toHaveLength(50)
  })

  it.each([
    ['23503', 5],
    ['503', 3],
  ] as const)(
    'isolates bad rows without multiplying requests during an outage (%s)',
    async (code, expected) => {
      recordGsiActivity(`one-${code}`)
      recordGsiActivity(`two-${code}`)
      upsert.mockResolvedValueOnce({ error: { code } })
      await vi.runAllTimersAsync()
      expect(upsert).toHaveBeenCalledTimes(expected)
    }
  )

  it('refreshes the overlay socket timestamp after the throttle window', async () => {
    recordOverlaySocketActivity('overlay-user')
    await vi.runAllTimersAsync()
    vi.setSystemTime(new Date('2026-09-04T12:01:01.000Z'))
    recordOverlaySocketActivity('overlay-user')
    await vi.runAllTimersAsync()

    const lastSeenWrites = upsert.mock.calls.filter(
      ([row]) => row.key === 'overlay_socket_last_seen_at'
    )
    expect(lastSeenWrites).toHaveLength(2)
  })
})
