import { z } from 'zod'

import { asText, rowSchema } from '../json.js'
import type { Json, Row } from '../json.js'
import { readLines } from './data.js'
import type { Period } from './data.js'
import type { Stack } from './stack.js'
import type { Streamers } from './streamers.js'
import { messageSchema } from './valve.js'

/** Something to do besides sending packets. */
export interface Act {
  /** Seconds since 1970, on the clock of the recording. */
  at: number
  run: () => void
  /** Set if all it does is to run this. */
  sql?: string
}

/** The names that twitch-chat gives these events when it passes them on to dota. */
const KINDS = new Map([
  ['subscribeToChannelPollBeginEvents', 'channel.poll.begin'],
  ['subscribeToChannelPollEndEvents', 'channel.poll.end'],
  ['subscribeToChannelPollProgressEvents', 'channel.poll.progress'],
  ['subscribeToChannelPredictionBeginEvents', 'channel.prediction.begin'],
  ['subscribeToChannelPredictionEndEvents', 'channel.prediction.end'],
  ['subscribeToChannelPredictionLockEvents', 'channel.prediction.lock'],
  ['subscribeToChannelPredictionProgressEvents', 'channel.prediction.progress'],
])

export const badge = (name: string): Row => ({ id: '1', info: '', set_id: name })

/** A channel in the words of an EventSub event. */
export const describeChannel = (id: string, login: string): Row => ({
  broadcaster_user_id: id,
  broadcaster_user_login: login,
  broadcaster_user_name: login,
})

const metaSchema = z.object({
  channelId: z.string(),
  commandMessageId: z.string(),
  messageId: z.string(),
  userInfo: z.object({ isMod: z.boolean(), isSubscriber: z.boolean(), userId: z.string() }),
})
const chatSchema = z.tuple([z.string(), z.string(), z.string(), metaSchema])

interface Notification {
  channel: string
  event: Row
  type: string
}

const readChat = (args: Json[]): Notification => {
  const [login, chatter, text, meta] = chatSchema.parse(args)
  const { channelId, commandMessageId, messageId, userInfo } = meta
  const badges = [
    ...(userInfo.isMod ? [badge('moderator')] : []),
    ...(userInfo.isSubscriber ? [badge('subscriber')] : []),
  ]
  const event = {
    ...describeChannel(channelId, login),
    badges,
    chatter_user_id: userInfo.userId,
    chatter_user_login: chatter,
    chatter_user_name: chatter,
    color: '',
    message: { fragments: [], text },
    message_id: commandMessageId,
    message_type: 'text',
    reply: messageId === commandMessageId ? null : { parent_message_id: messageId },
    source_message_id: null,
  }
  return { channel: channelId, event, type: 'channel.chat.message' }
}

const voteSchema = z.object({
  choices: z.array(z.object({ title: z.string(), totalVotes: z.number() })).default([]),
  endDate: z.string().default(''),
  outcomes: z
    .array(
      z.object({
        title: z.string(),
        topUsers: z
          .array(
            z.object({
              channelPointsUsed: z.number(),
              channelPointsWon: z.number().nullish(),
              userDisplayName: z.string(),
            })
          )
          .optional(),
        totalUsers: z.number().default(0),
        totalVotes: z.number().default(0),
      })
    )
    .default([]),
  title: z.string(),
})
type Vote = z.infer<typeof voteSchema>

const describeOutcomes = ({ outcomes }: Vote): Row[] =>
  outcomes.map(({ title, topUsers, totalUsers, totalVotes }, index) => {
    const outcome = { color: 'blue', id: String(index), title }
    if (topUsers === undefined) {
      return outcome
    }
    const predictors = topUsers.map((user) => ({
      channel_points_used: user.channelPointsUsed,
      channel_points_won: user.channelPointsWon ?? null,
      user_name: user.userDisplayName,
    }))
    return {
      ...outcome,
      channel_points: totalVotes,
      top_predictors: predictors,
      users: totalUsers,
    }
  })

const endField = (type: string): string => {
  if (type.endsWith('end')) {
    return 'ended_at'
  }
  if (type.endsWith('lock')) {
    return 'locked_at'
  }
  return type.includes('poll') ? 'ends_at' : 'locks_at'
}

/** A prediction or a poll. */
const readVote = ([kind, channel, details]: Json[], shift: number): Notification | null => {
  const type = KINDS.get(asText(kind))
  if (type === undefined) {
    return null
  }
  const vote = voteSchema.parse(details)
  const isOver = vote.endDate !== ''
  const end = isOver ? new Date(Date.parse(vote.endDate) + shift).toISOString() : ''
  const parts: Row = type.includes('poll')
    ? {
        choices: vote.choices.map(({ title, totalVotes }, index) => ({
          id: String(index),
          title,
          votes: totalVotes,
        })),
      }
    : { outcomes: describeOutcomes(vote) }
  const event = { ...parts, broadcaster_user_id: asText(channel), title: vote.title }
  return { channel: asText(channel), event: { ...event, [endField(type)]: end }, type }
}

const changeSchema = z.tuple([
  z.literal('user'),
  z.string(),
  z.string(),
  z.enum(['true', 'false']),
  z.string(),
])
/** PostgreSQL writes a time in UTC as `2026-12-31 11:00:26.98+00`, with or without the zone. */
const readTime = (text: string): number =>
  Date.parse(`${text.replace(' ', 'T').replace(/\+00$/u, '')}Z`)

/** Streams that began or ended, as the database showed it once a minute. */
const readStreams = async (streamers: Streamers, shift: number) => {
  const found: (Notification & { at: number })[] = []
  const live = new Map([...streamers].map(([token, { isLive }]) => [token, isLive]))
  for await (const line of readLines('online-changes.txt')) {
    const change = changeSchema.safeParse(line.split('|')).data
    const streamer = streamers.get(change?.[2] ?? '')
    if (change !== undefined && streamer !== undefined) {
      const [, seen, token, online, started] = change
      const isOnline = online === 'true'
      if (live.get(token) !== isOnline) {
        live.set(token, isOnline)
        const at = readTime(seen) / 1000
        const names = describeChannel(streamer.id, streamer.login)
        const startedAt = new Date((started === '' ? at * 1000 : readTime(started)) + shift)
        const details = {
          id: `stream-${streamer.id}`,
          started_at: startedAt.toISOString(),
          type: 'live',
        }
        const event = isOnline ? { ...names, ...details } : names
        const type = isOnline ? 'stream.online' : 'stream.offline'
        found.push({ at, channel: streamer.id, event, type })
      }
    }
  }
  return found
}

const callSchema = z.array(z.json())

/** Chat, predictions, polls and streams as Twitch sent them, from what dota received. */
export const readEvents = async (
  { fakes }: Stack,
  streamers: Streamers,
  recorded: string,
  { from, until }: Period,
  shift: number
): Promise<Act[]> => {
  const found = await readStreams(streamers, shift)
  for await (const line of readLines(recorded)) {
    const [at, way, text] = messageSchema.parse(JSON.parse(line))
    if (way === '5005>dota' && text.startsWith('42[')) {
      const [name, ...args] = callSchema.parse(JSON.parse(text.slice(2)))
      const notification = name === 'msg' ? readChat(args) : readVote(args, shift)
      if (notification !== null) {
        found.push({ at, ...notification })
      }
    }
  }
  return found
    .filter(({ at }) => at >= from && at < until)
    .map(({ at, channel, event, type }) => ({
      at,
      run: () => {
        const condition = { broadcaster_user_id: channel }
        fakes.eventsub.notify(type, condition, rowSchema.parse(event))
      },
    }))
}
