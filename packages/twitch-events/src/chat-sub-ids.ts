import type { TwitchEventSubResponse } from './interfaces.js'
import type { TwitchEventTypes } from './twitch-event-types.js'

type SubscriptionId = TwitchEventSubResponse['data'][number]['id']
type EventSubscriptions = Partial<Record<keyof TwitchEventTypes, SubscriptionId>>

// Reconciliation checks presence and revocation needs the exact ID. Status is
// validated and counted at ingestion, but no later operation reads it.
export const eventSubMap = new Map<string, EventSubscriptions>()

export const recordSubscription = function recordSubscription(
  broadcasterId: string,
  type: keyof TwitchEventTypes,
  id: SubscriptionId
): void {
  let subscriptions = eventSubMap.get(broadcasterId)
  if (subscriptions === undefined) {
    subscriptions = {}
    eventSubMap.set(broadcasterId, subscriptions)
  }
  subscriptions[type] = id
}
