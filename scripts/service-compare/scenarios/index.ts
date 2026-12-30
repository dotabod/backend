import type { Fakes } from '../fakes/index.js'
import type { Scenario, Snapshot } from '../stage.js'
import type { Service } from '../versions.js'
import { steam } from './steam.js'
import { twitchChat } from './twitch-chat.js'
import { twitchEvents } from './twitch-events.js'

export interface Suite {
  isReady: (host: string) => Promise<boolean>
  /** Whether the service has made its connections. */
  isSettled: (fakes: Fakes) => boolean
  scenarios: Scenario[]
  /** Data that every scenario needs. */
  seed: (fakes: Fakes) => void
  snapshot?: Snapshot
}

export const suites = new Map<Service, Suite>([
  ['steam', steam],
  ['twitch-chat', twitchChat],
  ['twitch-events', twitchEvents],
])
