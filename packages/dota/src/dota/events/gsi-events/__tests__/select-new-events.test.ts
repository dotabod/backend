import { describe, expect, it } from 'vitest'

import { DotaEventTypes } from '../../../../types'
import type { DotaEvent } from '../../../../types'
import { selectNewEvents } from '../select-new-events'

// Characterizes the events[] sliding-window dedup that handleNewEvents (newdata.ts)
// relies on. This is the contract any GSI-ingestion rewrite (worker offload /
// multi-process sharding / coalescing) must preserve: every tick's events[] must
// flow through here, and each distinct (game_time,event_type) emits exactly once.

// Minimal DotaEvent — selectNewEvents only reads game_time + event_type.
const ev = (game_time: number, event_type: DotaEventTypes): DotaEvent => ({ event_type, game_time })

const replayTicks = (ticks: DotaEvent[][]): string[] => {
  const seen = new Set<string>()
  return ticks
    .flatMap((tick) => selectNewEvents(seen, tick))
    .map((event) => `${event.game_time}-${event.event_type}`)
}

describe('selectNewEvents — basic selection', () => {
  it('returns all incoming events when nothing has been seen', () => {
    const incoming = [ev(60, DotaEventTypes.BountyPickup), ev(61, DotaEventTypes.RoshanKilled)]
    expect(selectNewEvents(new Set(), incoming)).toStrictEqual(incoming)
  })

  it('keeps same-tick duplicates, retains only one key, and resets for the next match', () => {
    const seen = new Set<string>()
    const tips = [ev(30, DotaEventTypes.Tip), ev(30, DotaEventTypes.Tip)]
    expect(selectNewEvents(seen, tips)).toStrictEqual(tips)
    expect(seen.size).toBe(1)
    expect(selectNewEvents(seen, tips)).toStrictEqual([])
    seen.clear()
    expect(selectNewEvents(seen, tips)).toStrictEqual(tips)
  })

  it('preserves input order', () => {
    const a = ev(10, DotaEventTypes.Tip)
    const b = ev(20, DotaEventTypes.AegisPickedUp)
    const c = ev(30, DotaEventTypes.RoshanKilled)
    expect(selectNewEvents(new Set(), [a, b, c])).toStrictEqual([a, b, c])
  })

  it('returns [] for empty or undefined incoming', () => {
    expect(selectNewEvents(new Set(), [])).toStrictEqual([])
    expect(selectNewEvents(new Set())).toStrictEqual([])
    expect(selectNewEvents(new Set(['1-tip']))).toStrictEqual([])
  })
})

describe('selectNewEvents — chat', () => {
  const chat = (gameTime: number, playerId: number, message: string): DotaEvent => ({
    ...ev(gameTime, DotaEventTypes.ChatMessage),
    message,
    player_id: playerId,
  })

  it('returns lines oldest first, although Dota lists the newest first', () => {
    const lines = [chat(12, 1, 'third'), chat(10, 1, 'second'), chat(10, 1, 'first')]
    expect(selectNewEvents(new Set(), lines).map((line) => line.message)).toStrictEqual([
      'first',
      'second',
      'third',
    ])
  })

  it('keeps later lines from a pause, when game_time stands still', () => {
    const seen = new Set<string>()
    const first = chat(10, 1, 'pause pls')
    const reply = chat(10, 2, 'ok')
    selectNewEvents(seen, [first])
    expect(selectNewEvents(seen, [reply, first])).toStrictEqual([reply])
    expect(selectNewEvents(seen, [reply, first])).toStrictEqual([])
  })
})

describe('selectNewEvents — dedup across ticks (the sliding window)', () => {
  it('does not re-select an event already seen on a prior tick', () => {
    const seen = new Set<string>()
    selectNewEvents(seen, [ev(60, DotaEventTypes.BountyPickup)])
    const incoming = [ev(60, DotaEventTypes.BountyPickup), ev(75, DotaEventTypes.RoshanKilled)]
    // The duplicate bounty (same game_time+type) is filtered; only roshan is new.
    expect(selectNewEvents(seen, incoming)).toStrictEqual([ev(75, DotaEventTypes.RoshanKilled)])
  })

  it('treats same event_type at a different game_time as distinct', () => {
    const seen = new Set<string>()
    selectNewEvents(seen, [ev(60, DotaEventTypes.BountyPickup)])
    const incoming = [ev(180, DotaEventTypes.BountyPickup)]
    expect(selectNewEvents(seen, incoming)).toStrictEqual([ev(180, DotaEventTypes.BountyPickup)])
  })

  it('treats same game_time with a different event_type as distinct', () => {
    const seen = new Set<string>()
    selectNewEvents(seen, [ev(60, DotaEventTypes.BountyPickup)])
    const incoming = [ev(60, DotaEventTypes.AegisPickedUp)]
    expect(selectNewEvents(seen, incoming)).toStrictEqual([ev(60, DotaEventTypes.AegisPickedUp)])
  })

  it('simulates a normal multi-tick stream: each event emits exactly once', () => {
    const bounty = ev(60, DotaEventTypes.BountyPickup)
    const rosh = ev(75, DotaEventTypes.RoshanKilled)
    expect(replayTicks([[bounty], [bounty, rosh], [rosh]])).toStrictEqual([
      '60-bounty_rune_pickup',
      '75-roshan_killed',
    ])
  })

  it('loses a one-shot event that appeared only in a skipped tick', () => {
    const bounty = ev(60, DotaEventTypes.BountyPickup)
    const rosh = ev(120, DotaEventTypes.RoshanKilled)
    expect(replayTicks([[], [rosh]])).toStrictEqual(['120-roshan_killed'])
    expect(replayTicks([[], [bounty], [rosh]])).toStrictEqual([
      '60-bounty_rune_pickup',
      '120-roshan_killed',
    ])
  })
})
