import { beforeEach, describe, expect, it } from 'vitest'

import { resetUtilsState, utilsState } from './setup-mocks.ts'

const { commandDisable } = await import('../src/disableReason/command-disable')

beforeEach(() => {
  resetUtilsState()
})

describe('commandDisable.disable', () => {
  it.each(['returned', 'thrown'])('surfaces a %s write error to a strict caller', async (kind) => {
    utilsState.upsertError = new Error('write rejected')
    utilsState.upsertThrows = kind === 'thrown'
    await expect(
      commandDisable.disable('user-1', 'CHAT_PERMISSION_DENIED', {}, { throwOnError: true })
    ).rejects.toThrow(/write rejected|Could not persist disable setting/u)
    expect(utilsState.inserts).toHaveLength(0)
    expect(utilsState.loggerInfoCalls).toHaveLength(0)
    expect(utilsState.loggerErrorCalls).toHaveLength(1)
  })

  it('keeps best-effort callers nonthrowing when persistence fails', async () => {
    utilsState.upsertError = new Error('write rejected')
    await expect(commandDisable.disable('user-1', 'MANUAL_DISABLE')).resolves.toBeUndefined()
    expect(utilsState.inserts).toHaveLength(0)
    expect(utilsState.loggerErrorCalls).toHaveLength(1)
  })

  it('reports a failed audit insert separately from a confirmed disable', async () => {
    utilsState.insertError = new Error('private audit detail')
    await commandDisable.disable(
      'user-1',
      'CHAT_PERMISSION_DENIED',
      { drop_reason_message: 'private detail' },
      { throwOnError: true }
    )
    expect(utilsState.upserts).toHaveLength(1)
    expect(utilsState.inserts).toHaveLength(1)
    expect(utilsState.loggerErrorCalls[0].message).toContain('Failed to record disable')
    expect(utilsState.loggerInfoCalls[0].message).toContain('Tracked disable reason')
    const logs = [...utilsState.loggerErrorCalls, ...utilsState.loggerInfoCalls]
    expect(JSON.stringify(logs)).not.toMatch(/private|user-1/u)
  })

  it('upserts settings.value=true (inverted: true = disabled) + audit row', async () => {
    await commandDisable.disable('user-1', 'MANUAL_DISABLE', { disabled_by: 'mod1' })

    expect(utilsState.upserts).toHaveLength(1)
    expect(utilsState.upserts[0]).toMatchObject({
      table: 'settings',
      values: {
        disable_reason: 'MANUAL_DISABLE',
        key: 'commandDisable',
        userId: 'user-1',
        value: true,
      },
    })
    expect(utilsState.inserts).toHaveLength(1)
    expect(utilsState.inserts[0]).toMatchObject({
      table: 'disable_notifications',
      values: { reason: 'MANUAL_DISABLE', setting_key: 'commandDisable', user_id: 'user-1' },
    })
  })
})

describe('commandDisable.enable', () => {
  it('writes settings.value=false in the same UPDATE that clears disable_* (single write)', async () => {
    await commandDisable.enable('user-1')

    const settingsUpdate = utilsState.updates.find((u) => u.table === 'settings')
    expect(settingsUpdate?.values).toMatchObject({
      auto_disabled_at: null,
      disable_reason: null,
      value: false,
    })
    // No separate settings upsert — the value flip is folded in.
    expect(utilsState.upserts.filter((u) => u.table === 'settings')).toHaveLength(0)
  })

  it('passes opts.reason through to narrow the audit-row resolve', async () => {
    await commandDisable.enable('user-1', { reason: 'ACCOUNT_SHARING' })

    const notifUpdate = utilsState.updates.find((u) => u.table === 'disable_notifications')
    expect(
      notifUpdate?.filters.some(
        (f) => f.method === 'eq' && f.col === 'reason' && f.val === 'ACCOUNT_SHARING'
      )
    ).toBeTruthy()
  })
})

describe('commandDisable.recordNotification', () => {
  it('inserts an audit row without touching settings', async () => {
    await commandDisable.recordNotification('user-1', 'ACCOUNT_SHARING', { foo: 'bar' })

    expect(utilsState.upserts).toHaveLength(0)
    expect(utilsState.updates).toHaveLength(0)
    expect(utilsState.inserts).toHaveLength(1)
    expect(utilsState.inserts[0]).toMatchObject({
      table: 'disable_notifications',
      values: { reason: 'ACCOUNT_SHARING', setting_key: 'commandDisable', user_id: 'user-1' },
    })
  })
})
