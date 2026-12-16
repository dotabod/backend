import assert from 'node:assert/strict'

import { Long } from 'mongodb'

import { begin, measure, report } from '../../../../.github/scripts/resource-sample.js'
import type { SourceTvListener } from '../source-tv-games.js'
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
    lobby_id: new Long(lobby, 42),
    lobby_type: 7,
    match_id: new Long(match, 2),
    players: Array.from({ length: 10 }, (_, i) => ({ account_id: i, hero_id: i + 1 })),
    radiant_lead: 0,
    radiant_score: 0,
    series_id: 0,
    server_steam_id: new Long(1234, 22_222_222),
    sort_score: 0,
    spectators: 5,
    team_name_dire: null,
    team_name_radiant: null,
  }
}

const sourceTv = await import('../source-tv-games.js')
const poll = new sourceTv.SourceTvPoll()
let page: SourceTvListener
const client = {
  on: (_event: string, listener: SourceTvListener) => {
    page = listener
  },
  removeListener: (_event: string, listener: SourceTvListener) => {
    assert.equal(listener, page)
  },
  requestSourceTVGames: () => {
    assert.fail('The simulated pages must settle before network timers fire')
  },
}

// Before streaming projection, the caller deduplicated the result of fetch.
type Games = Awaited<ReturnType<typeof poll.fetch>>
const api: {
  SourceTvPoll: typeof sourceTv.SourceTvPoll
  uniqueSourceTvGames?: (rows: Games) => Games
} = sourceTv
const run = async function run(): Promise<Games> {
  const pending = poll.fetch(client)
  for (let offset = 0; offset < 100; offset += 10) {
    const games = Array.from({ length: 10 }, (_, index) =>
      game(offset + index, (offset + index) % 90)
    )
    page({ game_list: games, league_id: 0, specific_games: false, start_game: offset })
  }
  const rows = await pending
  return api.uniqueSourceTvGames?.(rows) ?? rows
}

const repeat = async function repeat(count: number): Promise<Games> {
  const rows = await run()
  if (count === 1) {
    return rows
  }
  return await repeat(count - 1)
}

await repeat(100)
begin()
const rows = await repeat(1000)
assert.equal(rows.length, 90)
report(measure(1000, rows))
