import { z } from 'zod'

import { asText, rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import { readLines } from './data.js'
import type { Stack } from './stack.js'

/** One message between two services: seconds since 1970, the way it went, and its text. */
export const messageSchema = z.tuple([z.number(), z.string(), z.string()])
const listSchema = z.array(z.json())
const matchesSchema = z.object({ matches: z.array(rowSchema) })

/** A match with the second since 1970 from which Valve knows it. */
interface Result {
  at: number
  match: Row
}
/** By match ID. */
export type Results = Map<string, Result>

/** What Valve answered while the packets were recorded. */
interface Answers {
  cards: Map<number, Row>
  results: Results
}

const readAnswer = (
  { cards, results }: Answers,
  at: number,
  matchId: string,
  answer: Json
): void => {
  const fields = rowSchema.safeParse(answer).data ?? {}
  if (fields.account_id !== undefined) {
    cards.set(Number(fields.account_id), fields)
  }
  const match = matchesSchema.safeParse(answer).data?.matches[0]
  if (match !== undefined && !results.has(matchId)) {
    results.set(matchId, { at, match })
  }
}

const readAnswers = async (path: string | undefined): Promise<Answers> => {
  const answers: Answers = { cards: new Map(), results: new Map() }
  if (path === undefined) {
    return answers
  }
  // Socket.IO numbers each question, and the answer carries the same number.
  const asked = new Map<string, string>()
  for await (const line of readLines(path)) {
    const [at, way, text] = messageSchema.parse(JSON.parse(line))
    const parts = /^4(?<kind>[23])(?<number>\d+)(?<list>\[.*)$/su.exec(text)?.groups
    if (parts !== undefined && way.includes('5035')) {
      const [first, second] = listSchema.parse(JSON.parse(parts.list))
      if (parts.kind === '3') {
        readAnswer(answers, at, asked.get(parts.number) ?? '', second)
      } else if (first === 'getMatchMinimalDetails') {
        asked.set(parts.number, asText(rowSchema.parse(second).match_id))
      }
    }
  }
  return answers
}

const gamesSchema = z.array(
  z.object({
    average_mmr: z.number(),
    match: z.object({
      game_mode: z.number(),
      lobby_type: z.number(),
      match_id: z.string(),
      server_steam_id: z.string(),
    }),
    players: z.array(z.object({ accountid: z.number(), heroid: z.number() })).default([]),
    spectators: z.number(),
  })
)

/** The live games that Valve lists, as the clone knows them. */
const readLiveGames = async ({ mongo }: Stack): Promise<Row[]> => {
  const known = mongo.collection('delayedGames').find({ average_mmr: { $gt: 0 } })
  const latest = await known.sort({ createdAt: -1 }).limit(100).toArray()
  return gamesSchema.parse(latest).map(({ average_mmr, match, players, spectators }, index) => ({
    ...match,
    average_mmr,
    lobby_id: String(26_000_000_000_000_000n + BigInt(index)),
    players: players.map(({ accountid, heroid }) => ({ account_id: accountid, hero_id: heroid })),
    spectators,
  }))
}

/**
 * Answers for Valve and Vision with what they really said, and with something plausible for
 * players and matches that nobody asked about. Returns the results, for steps to add more.
 */
export const answerAsValve = async (
  stack: Stack,
  recorded: string | undefined,
  shift: number
): Promise<Results> => {
  const { steamNetwork, upstreams } = stack.fakes
  const { cards, results } = await readAnswers(recorded)
  upstreams.steamDirectory = steamNetwork.directory
  steamNetwork.answers.set('CMsgClientToGCGetProfileCard', ({ account_id }) => {
    const id = Number(account_id)
    const known = cards.get(id)
    return {
      account_id,
      badge_points: 5,
      leaderboard_rank: known?.leaderboard_rank ?? (id % 5 === 0 ? 1 + (id % 5000) : 0),
      lifetime_games: 100 + (id % 5000),
      rank_tier: known?.rank_tier ?? 10 * (1 + (id % 8)) + 1 + (id % 5),
    }
  })
  steamNetwork.answers.set('CMsgClientToGCMatchesMinimalRequest', ({ match_ids }) => {
    const [id] = Array.isArray(match_ids) ? match_ids : []
    const known = results.get(asText(id ?? ''))
    const isKnown = known !== undefined && Date.now() >= known.at * 1000 + shift
    return { last_match: true, matches: isKnown ? [{ ...known.match, match_id: id }] : [] }
  })
  const games = await readLiveGames(stack)
  steamNetwork.answers.set('CMsgClientToGCFindTopSourceTVGames', ({ start_game }) => {
    const start = Number(start_game)
    const page = games.slice(start, start + 10)
    const rest = { game_list_index: 0, hero_id: 0, league_id: 0, num_games: page.length }
    return { ...rest, game_list: page, search_key: '', specific_games: false, start_game: start }
  })
  const visionSchema = z.object({ match_id: z.string(), results: rowSchema })
  for await (const line of readLines('vision.jsonl')) {
    const { match_id: matchId, results: found } = visionSchema.parse(JSON.parse(line))
    const body = { ...found, match_id: matchId, status: 'completed' }
    upstreams.visionMatches.set(matchId, [{ body, status: 200 }])
  }
  return results
}
