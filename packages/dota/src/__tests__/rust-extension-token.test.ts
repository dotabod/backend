import { createExternalJwt } from '@twurple/ebs-helper'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import data from '../../../common-rs/data/extension-token.json' with { type: 'json' }

// The Rust port is tested against the same token.
describe('extension token shared with the Rust services', () => {
  beforeEach(() => {
    // The token is valid for a minute after this.
    vi.useFakeTimers({ now: 1_798_623_566_000 })
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it.each([data.secret, data.urlSafeSecret])('is signed the same with %s', async (secret) => {
    const token = await createExternalJwt({
      additionalData: { channel_id: '40754777', pubsub_perms: { send: ['broadcast'] } },
      clientId: 'client',
      ownerId: '843245458',
      secret,
    })

    expect(token).toBe(data.token)
  })
})
