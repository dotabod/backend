import axios from 'axios'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { moderateText } from '../src/utils/moderation'

const text = 'Hello world, this is a normal text.'

describe('OpenAI moderation', () => {
  afterEach(() => {
    vi.restoreAllMocks()
    vi.unstubAllEnvs()
  })

  it('checks text that passes the word lists when OPENAI_API_KEY is set', async () => {
    vi.stubEnv('OPENAI_API_KEY', 'test-key')
    const post = vi
      .spyOn(axios, 'post')
      .mockResolvedValue({ data: { results: [{ flagged: true }] } })
    await expect(moderateText(text)).resolves.toBe('***')
    expect(post).toHaveBeenCalledOnce()
  })

  it('stays local without a key', async () => {
    vi.stubEnv('OPENAI_API_KEY', '')
    const post = vi.spyOn(axios, 'post')
    await expect(moderateText(text)).resolves.toBe(text)
    expect(post).not.toHaveBeenCalled()
  })
})
