import { beforeEach, describe, expect, it, vi } from 'vitest'

import { createPacketStub, createSocketClientStub } from '../../../__tests__/shared-mocks.js'
import { checkPassiveTp as checkScroll } from '../check-passive-tp.js'

type Store = Parameters<typeof checkScroll>[1]
const getJson = vi.fn<Store['getJson']>()
const setJson = vi.fn<Store['setJson']>()
const say = vi.fn<Parameters<typeof checkScroll>[2]>()
const store = { getJson, setJson }

const packet = (matchid: string, name = 'item_tpscroll') =>
  createPacketStub({
    items: { teleport0: { name } },
    map: { clock_time: 61, matchid },
    player: { activity: 'playing' },
  })
const activeClient = () => createSocketClientStub({ gsi: packet('123'), stream_online: true })

const checkPassiveTp = async (client: ReturnType<typeof activeClient>) => {
  await checkScroll(client, store, say)
}

describe(checkScroll, () => {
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
    expect(getJson).toHaveBeenCalledOnce()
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

  it('warns once on a long absence and silently resets a short one', async () => {
    const client = activeClient()
    client.gsi = packet('123', 'empty')
    const firstNoticedPassive = Date.now() - 31_000
    getJson.mockResolvedValueOnce({ firstNoticedPassive, told: 0 })
    await checkPassiveTp(client)
    getJson.mockResolvedValueOnce({ firstNoticedPassive, told: Date.now() })
    await checkPassiveTp(client)
    expect(say).toHaveBeenCalledOnce()
    client.gsi = packet('123')
    getJson.mockResolvedValueOnce({ firstNoticedPassive: Date.now(), told: 0 })
    await checkPassiveTp(client)
    expect(setJson).toHaveBeenLastCalledWith('test-token:passiveTp', {
      firstNoticedPassive: 0,
      told: 0,
    })
    expect(say).toHaveBeenCalledOnce()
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
