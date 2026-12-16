import type { DotaEvent } from '../../../types'

const eventKey = (event: DotaEvent): string => `${event.game_time}-${event.event_type}`

// Deduplicates incoming GSI events against already-seen events by
// `${game_time}-${event_type}`, returning only the unseen ones in input order.
// Keep just the keys for this match. Record them after filtering so two events with
// the same key in a single packet both fire, as they did with the prior-tick snapshot.
//
// Correctness note for the GSI ingestion pipeline: Dota's `data.events[]` is a
// sliding window — a one-shot event (bounty rune, roshan, aegis, tip, kill) may
// appear in only a single tick's payload. This dedup only prevents re-emitting
// an event already seen on a PRIOR tick; it cannot recover an event from a tick
// that was never processed. Any pipeline change that skips/coalesces ticks must
// still feed every tick's `events[]` through here, or one-shot events are lost.
export const selectNewEvents = function selectNewEvents(
  seen: Set<string>,
  incoming?: readonly DotaEvent[]
): DotaEvent[] {
  if (incoming === undefined || incoming.length === 0) {
    return []
  }
  const fresh = incoming.filter((event) => !seen.has(eventKey(event)))
  for (const event of fresh) {
    seen.add(eventKey(event))
  }
  return fresh
}
