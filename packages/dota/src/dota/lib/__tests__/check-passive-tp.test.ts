import { beforeEach, describe, expect, it, vi } from 'vitest'

import { createPacketStub, createSocketClientStub } from '../../../__tests__/shared-mocks.js'
import { checkPassiveTp } from '../check-passive-tp.js'

const { getJson, say, setJson } = vi.hoisted(() => ({
  getJson: vi.fn<() => Promise<{ firstNoticedPassive: number; told: number } | null>>(),
  say: vi.fn<() => void>(),
  setJson: vi.fn<(key: string, data: unknown) => Promise<string>>(),
}))

vi.mock('../../../db/redis-instance.js', () => ({ redisClient: { getJson, setJson } }))
vi.mock('../../say.js', () => ({ say }))

const packet = (matchid: string, name = 'item_tpscroll') =>
  createPacketStub({
    items: { teleport0: { name } },
    map: { clock_time: 61, matchid },
    player: { activity: 'playing' },
  })
const activeClient = () => createSocketClientStub({ gsi: packet('123'), stream_online: true })

describe(checkPassiveTp, () => {
  beforeEach(() => {
    getJson.mockReset().mockResolvedValue(null)
    setJson.mockReset().mockResolvedValue('OK')
    say.mockClear()
  })

  it('reads once per idle match and checks again when the scroll disappears', async () => {
    const client = activeClient()
    await checkPassiveTp(client)
    client.gsi = packet('123')
    await checkPassiveTp(client)
    expect(getJson).toHaveBeenCalledTimes(1)
    client.gsi = packet('456')
    await checkPassiveTp(client)
    client.gsi = packet('456', 'empty')
    await checkPassiveTp(client)
    expect(getJson).toHaveBeenCalledTimes(3)
    expect(setJson).toHaveBeenCalledOnce()
  })

  it('recovers pending reminders on reconnect and resets them before caching idle state', async () => {
    await checkPassiveTp(activeClient())
    getJson.mockResolvedValueOnce({ firstNoticedPassive: 1, told: Date.now() })
    const restored = activeClient()
    await checkPassiveTp(restored)
    expect(say).toHaveBeenCalledOnce()
    expect(setJson).toHaveBeenCalledWith('test-token:passiveTp', {
      firstNoticedPassive: 0,
      told: 0,
    })
    await checkPassiveTp(restored)
    expect(getJson).toHaveBeenCalledTimes(3)
  })

  it('does not treat a failed or superseded read as a confirmed idle state', async () => {
    const client = activeClient()
    getJson.mockRejectedValueOnce(new Error('offline'))
    await expect(checkPassiveTp(client)).rejects.toThrow('offline')
    const read = checkPassiveTp(client)
    client.gsi = packet('123')
    await read
    await checkPassiveTp(client)
    expect(getJson).toHaveBeenCalledTimes(3)
  })
})
