import type { Fakes } from '../fakes/index.js'
import type { Scenario, Snapshot } from '../stage.js'
import type { Service } from '../versions.js'
import type { World } from '../world.js'
import { dota } from './dota.js'
import { steam } from './steam.js'
import { twitchChat } from './twitch-chat.js'
import { twitchEvents } from './twitch-events.js'
import { vision } from './vision.js'

export interface Suite {
  /** For services that need much CPU. */
  groupsAtOnce?: number
  memoryMb?: number
  isReady: (host: string) => Promise<boolean>
  /** Whether the service has made its connections. */
  isSettled: (fakes: Fakes) => boolean
  scenarios: Scenario[]
  /** Fills Redis and MongoDB before the service starts. */
  prepare?: (world: World) => Promise<void>
  /** Data that every scenario needs. */
  seed: (fakes: Fakes) => void
  snapshot?: Snapshot
}

export const suites = new Map<Service, Suite>([
  ['dota', dota],
  ['steam', steam],
  ['twitch-chat', twitchChat],
  ['twitch-events', twitchEvents],
  ['vision', vision],
])
