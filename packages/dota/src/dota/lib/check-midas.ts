import { t } from 'i18next'

import { redisClient } from '../../db/redis-instance'
import type { SocketClient } from '../../types'
import { say } from '../say'
import { findItem } from './find-item'

interface PassiveMidasData {
  firstNoticedPassive: number
  told: number
}

export const checkPassiveMidas = async function checkPassiveMidas(client: SocketClient) {
  if (client.stream_online) {
    const isMidasPassive = await checkMidasIterator(client)
    if (typeof isMidasPassive === 'number') {
      say(
        client,
        t('midasUsed', {
          emote: 'Madge',
          lng: client.locale,
          seconds: isMidasPassive,
        }),
        { chattersKey: 'midas' }
      )
    } else if (isMidasPassive) {
      say(client, t('chatters.midas', { emote: 'massivePIDAS', lng: client.locale }), {
        chattersKey: 'midas',
      })
    }
  }
}

const checkMidasIterator = async function checkMidasIterator(client: SocketClient) {
  const { token, gsi: data } = client

  const midasItem = findItem({ data, itemName: 'item_hand_of_midas', searchStashAlso: true })

  // Check if player has a midas. findItem returns `Item[] | false`, so an
  // optional-chain shortcut here would skip narrowing on the `false` arm.
  if (midasItem === false || midasItem.length === 0) {
    return false
  }

  const passiveMidasData = (await redisClient.getJson<PassiveMidasData>(
    `${token}:passiveMidas`
  )) ?? {
    firstNoticedPassive: 0,
    told: 0,
  }

  const midasCharges = Number(midasItem[0].charges)
  const currentTime = Date.now()
  const passiveMidasThreshold = 10_000

  // Hand of Midas has 2 charges since patch 7.38. Both charges full means player is not using it.
  if (midasCharges === 2 && !passiveMidasData.told && !passiveMidasData.firstNoticedPassive) {
    await redisClient.setJson(`${token}:passiveMidas`, {
      ...passiveMidasData,
      firstNoticedPassive: currentTime,
    })
    return false
  }
  if (
    midasCharges === 2 &&
    currentTime - passiveMidasData.firstNoticedPassive > passiveMidasThreshold &&
    !passiveMidasData.told
  ) {
    await redisClient.setJson(`${token}:passiveMidas`, {
      ...passiveMidasData,
      told: currentTime,
    })
    return true
  }
  if (midasCharges !== 2 && passiveMidasData.told) {
    const secondsToUse = Math.round(
      (Date.now() - passiveMidasData.told + passiveMidasThreshold) / 1000
    )
    // Reset passive midas data
    await resetPassiveTime(token)
    return secondsToUse
  }
  if (midasCharges !== 2) {
    // Reset passive midas data
    await resetPassiveTime(token)
    return false
  }

  return false
}

const resetPassiveTime = async function resetPassiveTime(token: string) {
  // Reset the passive midas data in Redis
  await redisClient.client.json.set(`${token}:passiveMidas`, '$', {
    firstNoticedPassive: 0,
    told: 0,
  })
}
