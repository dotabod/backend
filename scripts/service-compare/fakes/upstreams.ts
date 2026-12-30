import { z } from 'zod'

import { asText, rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import type { Recorder } from '../recorder.js'
import type { Call, Reply } from './http.js'

const ok = (body: Json): Reply => ({ body, status: 200 })
const notFound: Reply = { body: { detail: 'Not found' }, status: 404 }
const textsSchema = z.union([z.array(z.string()), z.string().transform((text) => [text])])

const readFields = (call: Call): Row => {
  if (call.body.startsWith('{')) {
    return rowSchema.parse(JSON.parse(call.body))
  }
  const fields = new URLSearchParams(call.body)
  return { ...Object.fromEntries(fields), text: fields.getAll('text') }
}

/** Takes the next planned reply and keeps repeating the last one. */
const takeReply = (replies: Reply[] | undefined): Reply | null =>
  (replies !== undefined && replies.length > 1 ? replies.shift() : replies?.[0]) ?? null

/** DeepL, OpenAI, Vision, the Steam web API, Last.fm and the Dota patch list. */
export class Upstreams {
  private readonly recorder: Recorder
  /** Words that the moderation service flags. */
  readonly flagged = new Set<string>()
  patches: Json[] = [{ patch_name: '7.40', patch_number: '7.40', patch_timestamp: 1_765_000_000 }]
  /** What Steam reports about a live match, by server ID. */
  readonly realtimeStats = new Map<string, Reply[]>()
  /** The reply to a request for Steam's servers, or null to leave it unanswered. */
  steamDirectory: Reply | null = { status: 503 }
  /** Last.fm replies by user name. */
  readonly tracks = new Map<string, Json>()
  /** Vision replies by match ID. */
  readonly visionMatches = new Map<string, Reply[]>()

  constructor(recorder: Recorder) {
    this.recorder = recorder
  }

  /** Returns null for a request that stays unanswered. */
  answer(call: Call): Reply | null {
    const [, service, ...rest] = call.path.split('/')
    const path = rest.join('/')
    const query = Object.fromEntries(call.query)
    switch (service) {
      case 'deepl': {
        const { text, ...options } = readFields(call)
        const texts = textsSchema.parse(text)
        this.recorder.add('deepl', path, { ...options, text: texts })
        const translations = texts.map((part) => ({
          billed_characters: part.length,
          detected_source_language: 'RU',
          text: `translated ${part}`,
        }))
        return ok({ translations })
      }
      case 'openai': {
        const { input } = readFields(call)
        const text = asText(input)
        this.recorder.add('openai', path, { input })
        const flagged = [...this.flagged].some((word) => text.includes(word))
        const result = { categories: {}, category_scores: {}, flagged }
        return ok({ id: 'moderation', model: 'omni-moderation-latest', results: [result] })
      }
      case 'vision': {
        this.recorder.add('vision', path, { key: call.headers['x-api-key'] ?? null, query }, [
          query.match_id ?? '',
          rest.at(-1) ?? '',
        ])
        if (rest[0] !== 'match') {
          return ok({ queued: true })
        }
        return takeReply(this.visionMatches.get(rest[1])) ?? notFound
      }
      case 'steam': {
        return this.answerSteam(path, query)
      }
      case 'lastfm': {
        this.recorder.add('lastfm', query.method, query, [query.user])
        return ok(this.tracks.get(query.user) ?? { error: 6, message: 'User not found' })
      }
      case 'patches': {
        this.recorder.add('patches', 'list', query)
        return ok({ patches: this.patches, success: true })
      }
      default: {
        this.recorder.add('unexpected', `${call.method} ${call.path}`, call.body)
        return { status: 404 }
      }
    }
  }

  private answerSteam(path: string, query: Record<string, string>): Reply | null {
    this.recorder.add('steam-api', path, query, [query.server_steam_id])
    if (path.startsWith('ISteamUser/GetPlayerSummaries')) {
      const players = query.steamids.split(',').map((steamid) => ({
        loccountrycode: 'us',
        personaname: ` Player ${steamid.slice(-3)} `,
        steamid,
      }))
      return ok({ response: { players } })
    }
    if (path.startsWith('IDOTA2MatchStats_570/GetRealtimeStats')) {
      return takeReply(this.realtimeStats.get(query.server_steam_id)) ?? { status: 400 }
    }
    // Without a server list the Steam client cannot log in.
    return this.steamDirectory
  }
}
