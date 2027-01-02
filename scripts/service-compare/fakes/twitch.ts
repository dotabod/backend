import { createHmac, randomBytes } from 'node:crypto'

import { z } from 'zod'

import { asText, rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import type { Recorder } from '../recorder.js'
import type { Call, Reply } from './http.js'

export const EXTENSION_SECRET = randomBytes(24).toString('hex')

interface Prediction {
  [key: string]: Json
  id: string
  status: string
}

const accepted = (...data: Json[]): Reply => ({ body: { data }, status: 200 })
export const twitchError = (status: number, message: string): Reply => ({
  body: { error: 'Error', message, status },
  status,
})

const decode = (part: string): Json =>
  z.json().parse(JSON.parse(Buffer.from(part, 'base64url').toString()))

/** Extension calls carry a signed token, whose contents matter more than its text. */
const readToken = (token: string): Json => {
  const [header, claims, signature] = token.split('.')
  if (signature === undefined) {
    return token
  }
  const expected = createHmac('sha256', EXTENSION_SECRET).update(`${header}.${claims}`)
  return {
    claims: decode(claims),
    header: decode(header),
    isSigned: signature === expected.digest('base64url'),
  }
}

// Twitch sends these with every reply, and clients stop sending requests without them.
const rateLimit = () => ({
  'Ratelimit-Limit': '800',
  'Ratelimit-Remaining': '799',
  'Ratelimit-Reset': String(Math.ceil(Date.now() / 1000) + 1),
})

const readBody = (call: Call): Row =>
  call.body.startsWith('{')
    ? rowSchema.parse(JSON.parse(call.body))
    : Object.fromEntries(new URLSearchParams(call.body))

/** Twitch Helix and OAuth with predictions, clips and EventSub subscriptions kept in memory. */
export class Twitch {
  /** Replies to give before the usual ones, by method, path and channel. */
  private readonly planned = new Map<string, Reply[]>()
  private readonly predictions = new Map<string, Prediction[]>()
  private readonly counters = new Map<string, number>()
  private readonly recorder: Recorder
  conduits: Row[] = [{ id: 'conduit-000000000001', shard_count: 1 }]
  readonly live = new Map<string, string>()
  /** Names that differ from `User<ID>`, by ID. */
  readonly names = new Map<string, { displayName: string; login: string }>()
  /** What a refreshed token may do, by refresh token. */
  readonly scopes = new Map<string, string[]>()
  /** Called for every request, for example to measure how long a service takes. */
  onCall: ((route: string, channel: string) => void) | null = null
  pageSize = 100
  readonly subscriberMode = new Set<string>()
  subscriptions: Row[] = []

  constructor(recorder: Recorder) {
    this.recorder = recorder
  }

  /** Gives these replies first, for example `plan('POST chat/messages', '123', [...])`. */
  plan(route: string, channel: string, replies: Reply[]): void {
    this.planned.set(`${route} ${channel}`, replies)
  }

  /** Puts a prediction in place that was opened before the start. */
  seedPrediction(channel: string, id: string, titles: string[]): void {
    const outcomes = titles.map((title, index) => ({
      channel_points: 100,
      color: index === 0 ? 'BLUE' : 'PINK',
      id: `${id}-${index}`,
      title,
      top_predictors: [],
      users: 2,
    }))
    const times = { created_at: new Date().toISOString(), ended_at: null, locked_at: null }
    const names = { broadcaster_id: channel, broadcaster_login: 'user', broadcaster_name: 'User' }
    const state = {
      prediction_window: 240,
      status: 'LOCKED',
      title: 'Win?',
      winning_outcome_id: null,
    }
    this.predictions.set(channel, [{ ...names, ...times, ...state, id, outcomes }])
  }

  answerAuth(call: Call): Reply {
    const values: Row = { ...Object.fromEntries(call.query), ...readBody(call) }
    const grant = asText(values.grant_type ?? '')
    const refresh = asText(values.refresh_token ?? '')
    this.recorder.add('oauth', `${call.method} ${call.path}`, { grant, refresh }, [refresh])
    if (call.path.endsWith('/validate')) {
      return { body: { client_id: 'client', expires_in: 5000, scopes: [] }, status: 200 }
    }
    const planned = this.planned.get(`POST token ${refresh}`)?.shift()
    if (planned !== undefined) {
      return planned
    }
    const token = { access_token: 'app-token', expires_in: 5_000_000, token_type: 'bearer' }
    const scope = this.scopes.get(refresh) ?? []
    const user = { ...token, access_token: `${refresh}-new`, refresh_token: refresh, scope }
    return { body: grant === 'refresh_token' ? user : token, status: 200 }
  }

  answer(call: Call): Reply {
    const route = call.path.replace('/helix/', '')
    const body = readBody(call)
    const query = Object.fromEntries(call.query)
    const condition = rowSchema.safeParse(body.condition).data ?? {}
    const ids = [
      query.broadcaster_id,
      body.broadcaster_id,
      condition.broadcaster_user_id,
      condition.user_id,
      query.user_id,
      query.id,
    ]
    const channel = asText(ids.find((id) => id !== undefined) ?? '')
    const bearer = readToken((call.headers.authorization ?? '').replace('Bearer ', ''))
    this.recorder.add('helix', `${call.method} ${route}`, { bearer, body, query }, [channel])
    this.onCall?.(`${call.method} ${route}`, channel)
    const planned = this.planned.get(`${call.method} ${route} ${channel}`)?.shift()
    const reply = planned ?? this.usualReply(`${call.method} ${route}`, channel, body, query)
    return { ...reply, headers: { ...rateLimit(), ...reply.headers } }
  }

  private next(name: string): number {
    const count = (this.counters.get(name) ?? 0) + 1
    this.counters.set(name, count)
    return count
  }

  private usualReply(
    route: string,
    channel: string,
    body: Row,
    query: Record<string, string>
  ): Reply {
    switch (route) {
      case 'POST chat/messages': {
        const id = `message-${channel}-${this.next(channel)}`
        return accepted({ drop_reason: null, is_sent: true, message_id: id })
      }
      case 'GET chat/settings':
      case 'PATCH chat/settings': {
        if (body.subscriber_mode === true) {
          this.subscriberMode.add(channel)
        } else if (body.subscriber_mode === false) {
          this.subscriberMode.delete(channel)
        }
        return accepted({
          broadcaster_id: channel,
          emote_mode: false,
          follower_mode: false,
          follower_mode_duration: null,
          slow_mode: false,
          slow_mode_wait_time: null,
          subscriber_mode: this.subscriberMode.has(channel),
          unique_chat_mode: false,
        })
      }
      case 'GET channels/followers': {
        return { body: { data: [], pagination: {}, total: 0 }, status: 200 }
      }
      case 'GET clips': {
        const clip = { broadcaster_id: channel, created_at: new Date().toISOString(), duration: 60 }
        return accepted({ ...clip, id: query.id, url: `https://clips.twitch.tv/${query.id}` })
      }
      case 'POST clips': {
        const count = this.next(`clip ${channel}`)
        const id = `clip-${channel}-${count}`
        return { ...accepted({ edit_url: `https://clips.twitch.tv/${id}/edit`, id }), status: 202 }
      }
      case 'GET streams': {
        const started = this.live.get(channel)
        return started === undefined
          ? accepted()
          : accepted({
              game_id: '29595',
              game_name: 'Dota 2',
              id: `stream-${channel}`,
              is_mature: false,
              language: 'en',
              started_at: started,
              tags: [],
              thumbnail_url: '',
              title: 'Dota',
              type: 'live',
              user_id: channel,
              user_login: `user${channel}`,
              user_name: `User${channel}`,
              viewer_count: 10,
            })
      }
      case 'POST streams/markers': {
        const marker = { created_at: new Date().toISOString(), position_seconds: 1 }
        return accepted({ ...marker, description: body.description, id: `marker-${channel}` })
      }
      case 'GET users': {
        return accepted(this.describeUser(channel))
      }
      case 'POST moderation/bans': {
        return accepted({ broadcaster_id: channel, created_at: new Date().toISOString() })
      }
      case 'POST extensions/pubsub':
      case 'POST moderation/moderators':
      case 'POST whispers': {
        return { status: 204 }
      }
      default: {
        return route.includes('predictions')
          ? this.answerPrediction(route, channel, body, query)
          : this.answerEventSub(route, body, query)
      }
    }
  }

  private describeUser(channel: string): Row {
    const { displayName = `User${channel}`, login = `user${channel}` } =
      this.names.get(channel) ?? {}
    return {
      broadcaster_type: 'partner',
      created_at: '2016-12-14T20:32:28Z',
      description: '',
      display_name: displayName,
      id: channel,
      login,
      offline_image_url: '',
      profile_image_url: '',
      type: '',
    }
  }

  private answerPrediction(
    route: string,
    channel: string,
    body: Row,
    query: Record<string, string>
  ): Reply {
    const predictions = this.predictions.get(channel) ?? []
    this.predictions.set(channel, predictions)
    if (route === 'GET predictions') {
      const data = predictions.slice(0, Number(query.first ?? 20))
      return { body: { data, pagination: {} }, status: 200 }
    }
    if (route === 'POST predictions') {
      const id = `prediction-${channel}-${predictions.length + 1}`
      const outcomes = z.array(z.object({ title: z.string() })).parse(body.outcomes)
      const prediction = {
        broadcaster_id: channel,
        broadcaster_login: `user${channel}`,
        broadcaster_name: `User${channel}`,
        created_at: new Date().toISOString(),
        ended_at: null,
        id,
        locked_at: null,
        outcomes: outcomes.map(({ title }, index) => ({
          channel_points: 100,
          color: index === 0 ? 'BLUE' : 'PINK',
          id: `${id}-${index}`,
          title,
          top_predictors: [],
          users: 2,
        })),
        prediction_window: body.prediction_window,
        status: 'ACTIVE',
        title: body.title,
        winning_outcome_id: null,
      }
      predictions.unshift(prediction)
      return accepted(prediction)
    }
    const prediction = predictions.find(({ id }) => id === body.id)
    if (prediction === undefined) {
      return twitchError(404, 'prediction not found')
    }
    prediction.status = asText(body.status)
    prediction.winning_outcome_id = body.winning_outcome_id ?? null
    return accepted(prediction)
  }

  private answerEventSub(route: string, body: Row, query: Record<string, string>): Reply {
    switch (route) {
      case 'GET eventsub/conduits': {
        return accepted(...this.conduits)
      }
      case 'POST eventsub/conduits': {
        this.conduits = [{ id: 'conduit-000000000002', shard_count: 1 }]
        return accepted(...this.conduits)
      }
      case 'PATCH eventsub/conduits/shards': {
        return { body: { data: [], errors: [] }, status: 202 }
      }
      case 'GET eventsub/subscriptions': {
        const start = Number(query.after ?? 0)
        const end = start + this.pageSize
        const pagination: Row = end < this.subscriptions.length ? { cursor: String(end) } : {}
        const counts = { max_total_cost: 10_000, total: this.subscriptions.length, total_cost: 0 }
        const data = this.subscriptions.slice(start, end)
        return { body: { ...counts, data, pagination }, status: 200 }
      }
      case 'POST eventsub/subscriptions': {
        const id = `subscription-${asText(body.type)}-${asText(body.condition)}`
        const subscription = { ...body, cost: 0, created_at: new Date().toISOString(), id }
        const data = [{ ...subscription, status: 'enabled' }]
        return { body: { data, max_total_cost: 10_000, total: 1, total_cost: 0 }, status: 202 }
      }
      case 'DELETE eventsub/subscriptions': {
        return { status: 204 }
      }
      default: {
        throw new Error(`The Twitch fake has no ${route}`)
      }
    }
  }
}
