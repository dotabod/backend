import { readdirSync, readFileSync } from 'node:fs'

import i18next from 'i18next'
import { describe, expect, it } from 'vitest'
import { z } from 'zod'

import cases from '../../../../../dota-rs/data/command_replies.json' with { type: 'json' }
import medals from '../../../../../dota-rs/data/medals.json' with { type: 'json' }
import { commandHandler, makeMessage, resetState, state } from './setup-mocks.ts'

await import('../../command-loader.ts')

const ADMIN = 4
// By language: each line, and whether it replies to the viewer.
const settingsSchema = z.record(z.string(), z.json())
const repliesSchema = z.record(z.string(), z.array(z.tuple([z.string(), z.boolean()])))
const locales = new URL('../../../../locales/', import.meta.url)

for (const locale of readdirSync(locales)) {
  const file = new URL(`${locale}/translation.json`, locales)
  i18next.addResourceBundle(locale, 'translation', JSON.parse(readFileSync(file, 'utf-8')))
}

type Shared = Omit<(typeof cases)[number], 'replies'>

const ask = async function ask(
  { game, history, mmr, multiAccount, packet, realtime, rows, settings, steamId, text }: Shared,
  locale: string
) {
  resetState()
  commandHandler.cooldowns.clear()
  Object.assign(state, {
    delayedGame: game ?? null,
    gameHistory: history ?? [],
    medals,
    recentList: rows ?? [],
    steamCards: realtime ?? [],
    steamPlayerSummaries: realtime ?? [],
    steamSocketResponse: realtime ?? null,
  })
  const message = makeMessage({
    clientOverrides: {
      locale,
      mmr: mmr ?? 5000,
      multiAccount: multiAccount === true ? 1 : undefined,
      settings: Object.entries(settingsSchema.parse(settings ?? {})).map(([key, value]) => ({
        key,
        value,
      })),
      steam32Id: steamId === false ? null : 99_999,
    },
    content: text,
    permission: ADMIN,
  })
  Object.assign(message.channel.client, { gsi: packet, gsiUpdatedAt: Date.now() })
  await commandHandler.handleMessage(message)
  return state.chatSayCalls.map((call) => [call.message, call.messageId !== undefined])
}

const questions = cases.flatMap(({ replies, ...shared }) =>
  Object.entries(repliesSchema.parse(replies)).map(([locale, expected]) => ({
    expected,
    locale,
    shared,
  }))
)

// The Rust port has to give the same replies.
describe('command replies shared with the Rust service', () => {
  it.each(questions)('answers $shared.text in $locale', async ({ expected, locale, shared }) => {
    await expect(ask(shared, locale)).resolves.toStrictEqual(expected)
  })
})
