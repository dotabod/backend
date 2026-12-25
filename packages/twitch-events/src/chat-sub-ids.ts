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

// Until a scan reads every page, a type missing from eventSubMap may still exist
// on Twitch, so its absence is not a reason to create it.
export const subscriptionScan = { complete: false, consecutiveFailures: 0 }

// Types Twitch answered 409 for. The ID is only in the error message text, which
// Twitch says not to depend on, so they stay out of eventSubMap. Repairs made
// without a complete scan use this to ask only once.
export const conflictingTypes = new Map<string, Set<keyof TwitchEventTypes>>()

export const recordConflict = function recordConflict(
  broadcasterId: string,
  type: keyof TwitchEventTypes
): void {
  const types = conflictingTypes.get(broadcasterId) ?? new Set()
  conflictingTypes.set(broadcasterId, types.add(type))
}
