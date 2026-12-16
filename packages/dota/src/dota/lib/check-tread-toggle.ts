import type RedisClient from '../../db/redis-client.js'
import { DBSettings, getValueOrDefault } from '../../settings.js'
import type { GSIHandlerType } from '../gsi-handler-types.js'
import { findItem } from './find-item.js'

// resetClientState replaces treadsData. A failed write must only retry for
// the same match, without retaining a disconnected handler.
const unsaved = new WeakSet<GSIHandlerType['treadsData']>()

export const calculateManaSaved = async function calculateManaSaved(
  dotaClient: GSIHandlerType,
  store: Pick<RedisClient, 'setJson'>
): Promise<void> {
  const { client, treadsData } = dotaClient
  const data = client.gsi
  const hero = data?.hero
  if (
    hero?.mana === undefined ||
    hero.mana === 0 ||
    hero.max_mana === undefined ||
    hero.max_mana === 0
  ) {
    return
  }

  // Ordinary ticks cannot change the counters. Avoid resolving settings,
  // scanning the inventory and writing the same JSON back to Redis.
  const change = hero.max_mana - (data?.previously?.hero?.max_mana ?? 0)
  if (Math.abs(change) !== 120 && !unsaved.has(treadsData)) {
    return
  }

  const { powerTreads } = getValueOrDefault(
    DBSettings.chatters,
    client.settings,
    client.subscription,
    'powerTreads'
  )
  if (
    !powerTreads.enabled ||
    findItem({ data, itemName: 'item_power_treads', searchStashAlso: false }) === false
  ) {
    return
  }

  if (change === 120) {
    treadsData.manaAtLastToggle = hero.mana
  } else if (change === -120) {
    const mana = treadsData.manaAtLastToggle - hero.mana - 120
    if (mana > 0) {
      treadsData.treadToggles += 1
      treadsData.manaSaved += mana
    }
  }

  unsaved.delete(treadsData)
  try {
    const saved = await store.setJson(`${client.token}:treadtoggle`, { treadsData })
    if (saved === null) {
      unsaved.add(treadsData)
    }
  } catch (error) {
    unsaved.add(treadsData)
    throw error
  }
}
