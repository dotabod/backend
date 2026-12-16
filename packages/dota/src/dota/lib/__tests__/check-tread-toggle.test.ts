import { describe, expect, it, vi } from 'vitest'

import {
  PRO_SUB,
  createGsiHandlerStub,
  createPacketStub,
  createSocketClientStub,
} from '../../../__tests__/shared-mocks.js'
import { calculateManaSaved } from '../check-tread-toggle.js'

const packet = function packet(maxMana: number, previous: number, mana: number, slot = 0) {
  const keys = [
    'slot0',
    'slot1',
    'slot2',
    'slot3',
    'slot4',
    'slot5',
    'slot6',
    'slot7',
    'slot8',
    'stash0',
    'stash1',
    'stash2',
    'stash3',
    'stash4',
    'stash5',
    'teleport0',
    'neutral0',
  ]
  return createPacketStub({
    hero: { mana, max_mana: maxMana },
    items: Object.fromEntries(
      keys.map((key, index) => [key, { name: index === slot ? 'item_power_treads' : 'empty' }])
    ),
    previously: { hero: { max_mana: previous } },
  })
}

const setup = function setup(enabled = true) {
  const client = createSocketClientStub({
    settings: [{ key: 'chatters', value: { powerTreads: { enabled } } }],
    subscription: PRO_SUB,
  })
  const handler = createGsiHandlerStub(client)
  const setJson = vi
    .fn<Parameters<typeof calculateManaSaved>[1]['setJson']>()
    .mockResolvedValue('OK')
  const tick = async (gsi: ReturnType<typeof packet>) => {
    client.gsi = gsi
    await calculateManaSaved(handler, { setJson })
  }
  return { handler, setJson, tick }
}

describe(calculateManaSaved, () => {
  it('persists toggles and mana saved without writing on ordinary ticks', async () => {
    const { handler, setJson, tick } = setup()
    await tick(packet(600, 600, 500))
    expect(setJson).not.toHaveBeenCalled()
    await tick(packet(720, 600, 620))
    expect(setJson).toHaveBeenCalledWith('test-token:treadtoggle', {
      treadsData: { manaAtLastToggle: 620, manaSaved: 0, treadToggles: 0 },
    })
    await tick(packet(720, 720, 520))
    await tick(packet(600, 720, 400))
    await tick(packet(600, 600, 401))
    expect(setJson).toHaveBeenCalledTimes(2)
    expect(handler.treadsData).toStrictEqual({
      manaAtLastToggle: 620,
      manaSaved: 100,
      treadToggles: 1,
    })
  })

  it('ignores disabled chatters, backpack treads and zero mana', async () => {
    const disabled = setup(false)
    await disabled.tick(packet(720, 600, 620))
    expect(disabled.setJson).not.toHaveBeenCalled()
    const { setJson, tick } = setup()
    await tick(packet(720, 600, 620, 6))
    await tick(packet(720, 600, 0))
    expect(setJson).not.toHaveBeenCalled()
  })

  it('retries failed writes on the next ordinary tick without recounting the toggle', async () => {
    const { handler, setJson, tick } = setup()
    await tick(packet(720, 600, 620))
    setJson.mockRejectedValueOnce(new Error('redis down')).mockResolvedValueOnce(null)
    await expect(tick(packet(600, 720, 400))).rejects.toThrow('redis down')
    await tick(packet(600, 600, 401))
    await tick(packet(600, 600, 402))
    await tick(packet(600, 600, 403))
    expect(setJson).toHaveBeenCalledTimes(4)
    expect(handler.treadsData.treadToggles).toBe(1)
  })
})
