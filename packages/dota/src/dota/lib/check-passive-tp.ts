import { t } from 'i18next'

import type { Packet, SocketClient } from '../../types.js'
import type { say } from '../say.js'
import { isPlayingMatch } from './is-playing-match.js'

const PASSIVE_THRESHOLD_MS = 30_000

interface PassiveTpData {
  firstNoticedPassive: number
  told: number
}

// Only this singleton starts a missing-scroll timer. Remember a confirmed
// idle state while the same player keeps the scroll. The first tick after
// restart or a match change must still recover any pending reminder.
const idleScrolls = new WeakMap<SocketClient, { matchId: string; token: string }>()

const hasScroll = function hasScroll(client: SocketClient): boolean {
  const tp = client.gsi?.items?.teleport0
  return tp !== undefined && tp.name !== 'empty'
}

const alreadyIdle = function alreadyIdle(client: SocketClient): boolean {
  const idle = idleScrolls.get(client)
  if (idle === undefined) {
    return false
  }
  if (
    idle.matchId === client.gsi?.map?.matchid &&
    idle.token === client.token &&
    hasScroll(client)
  ) {
    return true
  }
  idleScrolls.delete(client)
  return false
}

const rememberIdle = function rememberIdle(client: SocketClient, packet: Packet | undefined): void {
  const matchId = packet?.map?.matchid
  if (matchId !== undefined && matchId.length > 0 && packet === client.gsi) {
    idleScrolls.set(client, { matchId, token: client.token })
  }
}

interface ScrollStore {
  getJson: (key: string) => Promise<PassiveTpData | null>
  setJson: (key: string, data: PassiveTpData) => Promise<string | null>
}

const reportScroll = function reportScroll(
  client: SocketClient,
  told: number,
  send: typeof say
): void {
  const seconds = Math.round((Date.now() - told + PASSIVE_THRESHOLD_MS) / 1000)
  const key = client.gsi?.hero?.alive === false ? 'chatters.tpFromDeath' : 'chatters.tpFound'
  send(
    client,
    t(key, {
      channel: `@${client.name}`,
      emote: 'Okayeg 👍',
      lng: client.locale,
      seconds,
    }),
    { chattersKey: 'noTp' }
  )
}

export const checkPassiveTp = async function checkPassiveTp(
  client: SocketClient,
  store: ScrollStore,
  send: typeof say
): Promise<void> {
  if (
    !isPlayingMatch(client.gsi) ||
    !client.stream_online ||
    Number(client.gsi?.map?.clock_time) <= 30
  ) {
    return
  }
  if (alreadyIdle(client)) {
    return
  }

  const packet = client.gsi
  const key = `${client.token}:passiveTp`
  const { firstNoticedPassive, told } = (await store.getJson(key)) ?? {
    firstNoticedPassive: 0,
    told: 0,
  }
  if (hasScroll(client)) {
    if (told !== 0) {
      reportScroll(client, told, send)
    }
    if (firstNoticedPassive !== 0 || told !== 0) {
      await store.setJson(key, { firstNoticedPassive: 0, told: 0 })
    } else {
      rememberIdle(client, packet)
    }
    return
  }

  if (told !== 0) {
    return
  }
  const now = Date.now()
  if (firstNoticedPassive === 0) {
    await store.setJson(key, { firstNoticedPassive: now, told: 0 })
  } else if (now - firstNoticedPassive > PASSIVE_THRESHOLD_MS) {
    await store.setJson(key, { firstNoticedPassive, told: now })
    send(
      client,
      t('chatters.noTp', {
        channel: `@${client.name}`,
        emote: 'HECANT',
        lng: client.locale,
      }),
      { chattersKey: 'noTp' }
    )
  }
}
