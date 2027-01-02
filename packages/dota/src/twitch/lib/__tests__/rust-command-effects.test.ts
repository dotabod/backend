import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { z } from 'zod'

import cases from '../../../../../dota-rs/data/command_effects.json' with { type: 'json' }
import { flushAsync } from '../../../__tests__/shared-mocks.ts'
import { commandHandler, makeMessage, resetState, state } from './setup-mocks.ts'

const NOW = '1970-01-01T00:00:00.000Z'
const settingsSchema = z.record(z.string(), z.json())

type Shared = Omit<(typeof cases)[number], 'effects'>

const run = async function run({
  accounts,
  beta,
  live,
  multiAccount,
  rows,
  settings,
  steamId,
  text,
}: Shared) {
  resetState()
  commandHandler.cooldowns.clear()
  Object.assign(state, { recentList: rows })
  vi.useFakeTimers({ now: new Date(NOW), toFake: ['Date'] })
  await commandHandler.handleMessage(
    makeMessage({
      clientOverrides: {
        SteamAccount: accounts.map(([steam32Id, mmr]) => ({
          leaderboard_rank: null,
          mmr,
          name: null,
          steam32Id,
        })),
        beta_tester: beta,
        multiAccount: multiAccount ? 1 : undefined,
        settings: Object.entries(settingsSchema.parse(settings)).map(([key, value]) => ({
          key,
          value,
        })),
        steam32Id: steamId,
        stream_online: live,
      },
      content: text,
    })
  )
  await flushAsync()
  return {
    notables: state.notablePlayerCalls.map(({ kind, player }) => {
      const fields = { ...player }
      delete fields.createdAt
      return [kind, fields]
    }),
    overlay: state.socketEmitCalls.map(({ args, event }) => [event, ...args]),
    rated: state.updateMmrCalls.map((call) => [
      call.currentMmr,
      Number(call.newMmr),
      call.steam32Id,
      call.tellChat,
      call.force ?? false,
    ]),
    records: state.emitWLUpdateCalls,
    said: state.chatSayCalls.map((call) => [call.message, call.messageId !== undefined]),
    settings: state.upsertCalls.map(({ values }) => [values.key, values.value]),
    switched: state.commandDisableCalls.map((call) =>
      call.kind === 'disable' ? [call.kind, call.reason, call.metadata] : [call.kind]
    ),
    updates: state.updateCalls.map(({ values, whereId }) => {
      const columns = { ...values }
      delete columns.updated_at
      return [whereId, columns]
    }),
  }
}

// The Rust port has to do the same.
describe('command effects shared with the Rust service', () => {
  beforeEach(resetState)

  afterEach(() => {
    vi.useRealTimers()
  })

  it.each(cases)('runs $text', async ({ effects, ...shared }) => {
    await expect(run(shared)).resolves.toStrictEqual(effects)
  })
})
