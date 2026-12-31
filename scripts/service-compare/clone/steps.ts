import { z } from 'zod'

import { asText, rowSchema } from '../json.js'
import type { Row } from '../json.js'
import { readLines } from './data.js'
import { badge, describeChannel } from './events.js'
import type { Act } from './events.js'
import type { Stack } from './stack.js'
import type { Streamer, Streamers } from './streamers.js'
import type { Results } from './valve.js'

const repliesSchema = z.array(z.object({ body: z.json(), status: z.number() }))
const NOBODY: Streamer = { id: '', isLive: false, login: '', token: '' }

const sendChat = ({ fakes }: Stack, { id, login }: Streamer, { at, role, text }: Row): void => {
  const isOwner = role === 'broadcaster'
  const names = isOwner ? { id, login } : { id: '555', login: 'someone' }
  fakes.eventsub.notify('channel.chat.message', describeChannel(id, login), {
    ...describeChannel(id, login),
    badges: role === 'viewer' ? [] : [badge(isOwner ? 'broadcaster' : 'moderator')],
    chatter_user_id: names.id,
    chatter_user_login: names.login,
    chatter_user_name: names.login,
    color: '',
    message: { fragments: [], text },
    message_id: `chat-${asText(at)}-${id}`,
    message_type: 'text',
    reply: null,
    source_message_id: null,
  })
}

const setLive = ({ fakes }: Stack, { id, login }: Streamer, isLive: boolean): void => {
  const names = describeChannel(id, login)
  const started = { id: `stream-${id}`, started_at: new Date().toISOString(), type: 'live' }
  const type = isLive ? 'stream.online' : 'stream.offline'
  fakes.eventsub.notify(type, names, isLive ? { ...names, ...started } : names)
}

/** Picks another name on Twitch. */
const rename = ({ fakes }: Stack, streamer: Streamer, displayName: string): void => {
  const { id } = streamer
  const login = displayName.toLowerCase()
  streamer.login = login
  fakes.twitch.names.set(id, { displayName, login })
  const names = { user_id: id, user_login: login, user_name: displayName }
  fakes.eventsub.notify('user.update', { user_id: id }, { ...names, description: '' })
}

/** Sends something that no game would, and keeps the answer. */
const sendRaw = async ({ container, fakes }: Stack, body: string, title: string): Promise<void> => {
  const headers = { 'Content-Type': 'application/json' }
  try {
    const url = `http://${container('dota')}:5120/`
    const reply = await fetch(url, { body, headers, method: 'POST' })
    const answer = { body: await reply.text(), status: reply.status }
    fakes.recorder.add('odd posts', title, answer)
  } catch {
    fakes.recorder.add('odd posts', title, 'no reply')
  }
}

const runSql = async ({ sql }: Stack, statement: string): Promise<void> => {
  try {
    await sql(statement)
  } catch (error) {
    console.log(`could not run SQL: ${String(error)}`)
  }
}

const RESULT = { dire_score: 28, duration: 2400, game_mode: 22, lobby_type: 7, radiant_score: 35 }

const doStep = (stack: Stack, step: Row, streamer: Streamer, results: Results): void => {
  const { twitch } = stack.fakes
  switch (asText(step.do)) {
    case 'chat': {
      sendChat(stack, streamer, step)
      break
    }
    case 'offline':
    case 'online': {
      setLive(stack, streamer, step.do === 'online')
      break
    }
    case 'own prediction': {
      twitch.seedPrediction(streamer.id, `by-hand-${streamer.id}`, ['First', 'Second'])
      break
    }
    case 'plan': {
      twitch.plan(asText(step.route), streamer.id, repliesSchema.parse(step.replies))
      break
    }
    case 'post': {
      void sendRaw(stack, asText(step.body), asText(step.title))
      break
    }
    case 'rename': {
      rename(stack, streamer, asText(step.name))
      break
    }
    case 'result': {
      const match = { match_id: step.match, match_outcome: step.outcome }
      results.set(asText(step.match), {
        at: Number(step.at),
        match: { ...RESULT, ...match, players: [], start_time: 1 },
      })
      break
    }
    case 'sql': {
      void runSql(stack, asText(step.sql))
      break
    }
    default: {
      throw new Error(`Cannot do ${asText(step.do)}`)
    }
  }
}

/** The steps that make.ts wrote next to its packets. */
export const readSteps = async (
  stack: Stack,
  streamers: Streamers,
  path: string,
  results: Results
): Promise<Act[]> => {
  const acts: Act[] = []
  for await (const line of readLines(path)) {
    const step = rowSchema.parse(JSON.parse(line))
    const streamer = streamers.get(asText(step.token ?? '')) ?? NOBODY
    acts.push({
      at: Number(step.at),
      run: () => {
        doStep(stack, step, streamer, results)
      },
      ...(step.do === 'sql' ? { sql: asText(step.sql) } : null),
    })
  }
  return acts
}
