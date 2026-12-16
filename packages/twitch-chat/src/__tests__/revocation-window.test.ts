import { describe, expect, it } from 'vitest'

import { acceptRevocation, expireRevocations } from '../revocation-window.js'

describe(acceptRevocation, () => {
  it('suppresses repeats through the boundary without extending the window', () => {
    const recent = new Map<string, number>()
    expect(acceptRevocation(recent, 'alice', 0)).toBeTruthy()
    expect(acceptRevocation(recent, 'alice', 3000)).toBeFalsy()
    expect(acceptRevocation(recent, 'alice', 3001)).toBeTruthy()
  })

  it('removes a burst of old revocations and keeps the latest ones', () => {
    const recent = new Map<string, number>()
    for (let index = 0; index < 8000; index += 1) {
      acceptRevocation(recent, String(index), 0)
    }
    acceptRevocation(recent, 'fresh', 1000)
    expireRevocations(recent, 4000)
    expect([...recent.keys()]).toStrictEqual(['fresh'])
    expireRevocations(recent, 4001)
    expect(recent.size).toBe(0)
  })
})
