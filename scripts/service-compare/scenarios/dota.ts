import { asText } from '../json.js'
import type { Scenario } from '../stage.js'
import { seedBot } from './accounts.js'
import { commands } from './dota-commands.js'
import { intake } from './dota-intake.js'
import { matches } from './dota-matches.js'
import { service } from './dota-service.js'
import { PORT, snapshot } from './dota-stage.js'
import type { Suite } from './index.js'

const RANKS = [53, 71, 0, 80]
const CARD = { createdAt: '2026-12-01T00:00:00.000Z', leaderboard_rank: 0 }

const scenarios: Scenario[] = [...matches, ...intake, ...commands, ...service]

export const dota: Suite = {
  isReady: async (host) => {
    const response = await fetch(`http://${host}:${PORT}/`)
    return response.ok
  },
  isSettled: ({ chat, events, realtime, steam }) =>
    [chat, events, steam].every((other) => other.isConnected()) && realtime.joinCount() > 0,
  prepare: async ({ mongo }) => {
    await mongo?.collection('medals').insertMany([
      { name: 'Uncalibrated', rank_tier: 0 },
      { name: 'Legend☆3', rank_tier: 53 },
      { name: 'Divine☆1', rank_tier: 71 },
      { name: 'Immortal', rank_tier: 80 },
    ])
    await mongo?.collection('gameModes').insertOne({ id: 22, name: 'All Pick' })
  },
  scenarios,
  seed: (fakes) => {
    seedBot(fakes)
    // Admins may use every command without waiting.
    fakes.database.seed('users', { id: 'boss', name: 'boss' })
    fakes.database.seed('admin', { role: 'admin', userId: 'boss' })
    const cardOf = (account: number) => {
      const rank = RANKS[account % RANKS.length]
      const standing = rank === 80 ? 1200 : 0
      const games = (account % 7) * 1000
      const card = { account_id: account, leaderboard_rank: standing, lifetime_games: games }
      return { ...CARD, ...card, rank_tier: rank }
    }
    fakes.steam.answers.set('getCard', ([account]) => [null, cardOf(Number(account))])
    // Unanswered calls run into a timeout, and their late replies would disturb later steps.
    fakes.steam.answers.set('getRealTimeStats', () => ['Match not found', null])
    fakes.steam.answers.set('getMatchMinimalDetails', () => [null, { matches: [] }])
    fakes.steam.answers.set('getCards', ([accounts]) => [
      null,
      Array.isArray(accounts) ? accounts.map((account) => cardOf(Number(account))) : [],
    ])
    fakes.steam.answers.set('getPlayerSummaries', ([accounts]) => [
      null,
      Array.isArray(accounts)
        ? accounts.map((account) => ({
            account_id: account,
            country_code: Number(account) % 3 === 0 ? null : 'SE',
            persona_name: Number(account) % 5 === 0 ? null : `Player ${asText(account)}`,
          }))
        : [],
    ])
  },
  snapshot,
}
