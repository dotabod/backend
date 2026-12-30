import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { z } from 'zod'

import cases from '../../../../../dota-rs/data/command_effects.json' with { type: 'json' }
import { flushAsync } from '../../../__tests__/shared-mocks.ts'
import { commandHandler, makeMessage, resetState, state } from './setup-mocks.ts'

const NOW = '1970-01-01T00:00:00.000Z'
const settingsSchema = z.record(z.string(), z.json())

type Shared = Omit<(typeof cases)[number], 'effects'>

const run = async function run({ beta, live, settings, text }: Shared) {
  resetState()
  commandHandler.cooldowns.clear()
  vi.useFakeTimers({ now: new Date(NOW), toFake: ['Date'] })
  await commandHandler.handleMessage(
    makeMessage({
      clientOverrides: {
        beta_tester: beta,
        settings: Object.entries(settingsSchema.parse(settings)).map(([key, value]) => ({
          key,
          value,
        })),
        stream_online: live,
      },
      content: text,
    })
  )
  await flushAsync()
  return {
    overlay: state.socketEmitCalls.map(({ args, event }) => [event, ...args]),
    records: state.emitWLUpdateCalls,
    said: state.chatSayCalls.map((call) => [call.message, call.messageId !== undefined]),
    settings: state.upsertCalls.map(({ values }) => [values.key, values.value]),
    switched: state.commandDisableCalls.map((call) =>
      call.kind === 'disable' ? [call.kind, call.reason, call.metadata] : [call.kind]
    ),
    user: state.updateCalls.map(({ values }) => {
      const columns = { ...values }
      delete columns.updated_at
      return columns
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
