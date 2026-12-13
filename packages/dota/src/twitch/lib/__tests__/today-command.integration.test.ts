import { t } from 'i18next'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { commandHandler, makeMessage, resetState, state } from './setup-mocks.ts'

// !today reads getTodayHeroStats, which terminates its supabase query on
// `.order()` and resolves to `state.recentList` (see setupMocks).
interface TodayMatch {
  matchId: string
  hero_name: string | null
  won: boolean
}

const setMatches = (matches: TodayMatch[]) => {
  state.recentList = matches
}

const match = (hero_name: string, won: boolean, matchId = '1'): TodayMatch => ({
  hero_name,
  matchId,
  won,
})

beforeEach(() => {
  resetState()
  commandHandler.cooldowns.clear()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('!today', () => {
  it('queries from the current stream start date', async () => {
    vi.useFakeTimers()
    vi.setSystemTime(new Date('2026-09-04T18:45:00.000Z'))

    await commandHandler.handleMessage(
      makeMessage({
        clientOverrides: { stream_start_date: new Date('2026-09-04T15:00:00.000Z') },
        content: '!today',
      })
    )

    expect(state.gteCalls).toContainEqual({
      column: 'created_at',
      value: '2026-09-04T15:00:00.000Z',
    })
  })

  it('reports noGames when no resolved matches exist today', async () => {
    setMatches([])
    await commandHandler.handleMessage(makeMessage({ content: '!today' }))
    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(t('today.noGames', { lng: 'en' }))
  })

  it('collapses to a single hero line when only one hero played', async () => {
    setMatches([match('npc_dota_hero_lina', false)])
    await commandHandler.handleMessage(makeMessage({ content: '!today' }))

    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(
      t('today.single', { heroName: 'Lina', lng: 'en', losses: 1, wins: 0 })
    )
    // The redundant summary (e.g. "0W 1L (1 game)") must not be appended.
    expect(state.chatSayCalls[0].message).not.toContain('·')
    expect(state.chatSayCalls[0].message).not.toContain('game')
  })

  it('collapses to one line for a single hero across multiple games', async () => {
    setMatches([
      match('npc_dota_hero_lina', true),
      match('npc_dota_hero_lina', false),
      match('npc_dota_hero_lina', true),
    ])
    await commandHandler.handleMessage(makeMessage({ content: '!today' }))

    expect(state.chatSayCalls).toHaveLength(1)
    expect(state.chatSayCalls[0].message).toBe(
      t('today.single', { heroName: 'Lina', lng: 'en', losses: 1, wins: 2 })
    )
  })

  it('shows the per-hero breakdown plus an aggregate summary for multiple heroes', async () => {
    setMatches([
      match('npc_dota_hero_lina', true),
      match('npc_dota_hero_pudge', false),
      match('npc_dota_hero_lina', false),
      match('npc_dota_hero_lina', true),
    ])
    await commandHandler.handleMessage(makeMessage({ content: '!today' }))

    expect(state.chatSayCalls).toHaveLength(1)
    const summary = t('today.summary', { count: 4, lng: 'en', losses: 2, total: 4, wins: 2 })
    expect(state.chatSayCalls[0].message).toBe(`Lina 2W 1L | Pudge 1L · ${summary}`)
  })

  it('keeps the totals intact when the hero list alone fits in one reply', async () => {
    // 27 distinct heroes occupy 483 units before the separator and totals.
    const ids = Array.from({ length: 27 }, (_, index) => String(index + 1).padStart(2, '0'))
    setMatches(ids.map((id) => match(`npc_dota_hero_test_hero_${id}`, true, id)))
    await commandHandler.handleMessage(makeMessage({ content: '!today' }))

    const withoutParent = state.chatSayCalls.at(1)?.messageId
    expect(withoutParent).toBeUndefined()
    expect(state.chatSayCalls).toStrictEqual([
      {
        channel: '#streamer',
        message: ids
          .slice(0, -1)
          .map((id) => `Test Hero ${id} 1W`)
          .join(' | '),
        messageId: 'msg-1',
      },
      {
        channel: '#streamer',
        message: 'Test Hero 27 1W · 27W 0L (27 games)',
        messageId: withoutParent,
      },
    ])
  })

  it('clips an oversized final fallback name before the score and totals', async () => {
    setMatches([
      match('npc_dota_hero_lina', true),
      match(`npc_dota_hero_${'x'.repeat(600)}`, false),
    ])
    await commandHandler.handleMessage(makeMessage({ content: '!today' }))

    const suffix = '… 1L · 1W 1L (2 games)'
    expect(state.chatSayCalls.map(({ message }) => message)).toStrictEqual([
      'Lina 1W',
      `X${'x'.repeat(497 - suffix.length)}${suffix}`,
    ])
  })

  it('keeps the localized result for one oversized fallback name', async () => {
    setMatches([match(`npc_dota_hero_${'x'.repeat(600)}`, true)])
    await commandHandler.handleMessage(makeMessage({ content: '!today' }))
    expect(state.chatSayCalls[0].message).toHaveLength(498)
    expect(state.chatSayCalls[0].message.endsWith('… 1-0 today')).toBeTruthy()
  })
})
