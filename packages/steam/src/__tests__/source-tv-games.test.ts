import { Long } from 'mongodb'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { SourceTvPoll } from '../source-tv-games.js'
import type { SourceTvListener as Listener } from '../source-tv-games.js'
import type { SteamMatchDetails } from '../types/steam-match-details.js'

const game = function game(lobby: number, match: number): SteamMatchDetails {
  return {
    activate_time: 0,
    average_mmr: 9000,
    building_state: 0,
    custom_game_difficulty: 0,
    deactivate_time: 0,
    delay: 0,
    dire_score: 0,
    game_mode: 22,
    game_time: 0,
    last_update_time: 0,
    league_id: 0,
    lobby_id: new Long(1, lobby),
    lobby_type: 7,
    match_id: new Long(match, 2),
    players: [{ account_id: 17, hero_id: 44 }],
    radiant_lead: 0,
    radiant_score: 0,
    series_id: 0,
    server_steam_id: Long.fromString('90071996842377217'),
    sort_score: 0,
    spectators: 5,
    team_name_dire: null,
    team_name_radiant: null,
  }
}

const fakeClient = function fakeClient() {
  const listeners = new Set<Listener>()
  return {
    emit(page: Parameters<Listener>[0]) {
      for (const listener of listeners) {
        listener(page)
      }
    },
    listeners,
    on(_event: string, listener: Listener) {
      listeners.add(listener)
    },
    removeListener(_event: string, listener: Listener) {
      listeners.delete(listener)
    },
    requestSourceTVGames: vi.fn<(args: { start_game: number }) => void>(),
  }
}

describe(SourceTvPoll, () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  it('projects each page and deduplicates full-width lobby and match IDs across pages', async () => {
    const client = fakeClient()
    const pending = new SourceTvPoll().fetch(client)
    const first = game(1, 2)
    client.emit({
      game_list: [{ ...game(1, 1), players: [] }, first],
      league_id: 0,
      specific_games: false,
      start_game: 0,
    })
    // The GC can reuse its objects after the callback returns.
    first.players[0].hero_id = 99
    first.spectators = 999
    client.emit({
      game_list: [game(1, 3), game(2, 2), game(2, 4), game(3, 5)],
      league_id: 0,
      specific_games: false,
      start_game: 90,
    })
    const output = await pending
    expect(output.map((row) => row.match_id)).toStrictEqual(['8589934594', '8589934597'])
    expect(output[0]).toMatchObject({
      players: [{ accountid: 17, heroid: 44 }],
      server_steam_id: '90071996842377217',
      spectators: 5,
    })
  })

  it('preserves signed words across the safe integer boundary', async () => {
    const client = fakeClient()
    const pending = new SourceTvPoll().fetch(client)
    const ids = [
      new Long(-1, 0),
      new Long(-1, 2_097_151),
      new Long(1, 2_097_152),
      new Long(-1, -1),
      Long.MIN_VALUE,
      Long.MAX_VALUE,
    ]
    const games = ids.map((id, index) => ({ ...game(index, 0), match_id: id, server_steam_id: id }))
    client.emit({ game_list: games, league_id: 0, specific_games: false, start_game: 90 })
    const rows = await pending
    expect(rows.map((row) => [row.match_id, row.server_steam_id])).toStrictEqual(
      ids.map((id) => [id.toString(), id.toString()])
    )
  })

  it('preserves the stagger, ignores malformed replies and clears every timer on success', async () => {
    const poll = new SourceTvPoll()
    const client = fakeClient()
    const pending = poll.fetch(client)
    client.emit(null)
    const row = game(3, 5)
    client.emit({ game_list: [row], league_id: 0, specific_games: false, start_game: 0 })
    client.emit({ game_list: [], league_id: 4, specific_games: false, start_game: 90 })
    await vi.advanceTimersByTimeAsync(4499)
    expect(client.requestSourceTVGames).toHaveBeenCalledTimes(9)
    await vi.advanceTimersByTimeAsync(1)
    expect(client.requestSourceTVGames).toHaveBeenLastCalledWith({ start_game: 90 })
    client.emit({ game_list: [], league_id: 0, specific_games: false, start_game: 90 })
    await expect(pending).resolves.toMatchObject([{ match_id: '8589934597' }])
    expect(client.listeners.size).toBe(0)
    expect(vi.getTimerCount()).toBe(0)
  })

  it('rejects malformed rows through the poll and cleans up the listener', async () => {
    const client = fakeClient()
    const pending = new SourceTvPoll().fetch(client)
    const malformed = game(1, 1)
    Reflect.deleteProperty(malformed, 'players')
    client.emit({ game_list: [malformed], league_id: 0, specific_games: false, start_game: 0 })
    await expect(pending).rejects.toThrow(TypeError)
    expect(client.listeners.size).toBe(0)
    expect(vi.getTimerCount()).toBe(0)
  })

  it('drops a partial poll on timeout and allows the next poll', async () => {
    const client = fakeClient()
    const poll = new SourceTvPoll()
    const pending = poll.fetch(client)
    client.emit({ game_list: [game(1, 2)], league_id: 0, specific_games: false, start_game: 0 })
    await expect(poll.fetch(client)).resolves.toStrictEqual([])
    expect(client.listeners.size).toBe(1)
    await vi.advanceTimersByTimeAsync(30_000)
    await expect(pending).resolves.toStrictEqual([])
    expect(client.listeners.size).toBe(0)
  })

  it('cancels outstanding pages when the client exits', async () => {
    const client = fakeClient()
    const poll = new SourceTvPoll()
    const next = poll.fetch(client)
    expect(client.listeners.size).toBe(1)
    poll.cancel()
    await expect(next).resolves.toStrictEqual([])
    expect(vi.getTimerCount()).toBe(0)
    expect(client.listeners.size).toBe(0)
  })
})
