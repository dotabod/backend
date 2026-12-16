/// <reference lib="es2024.promise" />
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { z } from 'zod'

import {
  disableCommand,
  disableUserCache,
  handleChatMessage,
  resetState,
  sendSocketChat,
  sendTwitchChatMessage,
  state,
} from './shared-mocks.ts'

interface EventOverrides {
  text?: string
  messageId?: string
  badges?: { set_id: string }[]
  chatterId?: string
  channelId?: string
  reply?: { parent_message_id: string } | undefined
  sourceMessageId?: string | null
}

const makeMessage = function makeMessage(overrides: EventOverrides = {}) {
  return {
    payload: {
      event: {
        badges: overrides.badges ?? [],
        broadcaster_user_id: overrides.channelId ?? 'chan-1',
        broadcaster_user_login: 'streamer',
        chatter_user_id: overrides.chatterId ?? 'user-1',
        chatter_user_login: 'viewer',
        message: { text: overrides.text ?? 'hello' },
        message_id: overrides.messageId ?? 'msg-1',
        reply: overrides.reply,
        source_message_id: overrides.sourceMessageId ?? null,
      },
      subscription: { type: 'channel.chat.message' },
    },
  }
}

const threadedReply = {
  broadcaster_id: 'b1',
  message: 'private reply text',
  reply_parent_message_id: 'parent-1',
  sender_id: 's1',
}

const duplicate = {
  json: async () =>
    await Promise.resolve({
      data: [
        {
          drop_reason: { code: 'msg_duplicate', message: 'duplicate' },
          is_sent: false,
          message_id: '',
        },
      ],
    }),
  ok: true,
}

const sent = {
  json: async () => await Promise.resolve({ data: [{ is_sent: true, message_id: 'retry-id' }] }),
  ok: true,
}

const requestSchema = z.looseObject({ message: z.string() })
const requestAt = function requestAt(index: number) {
  const body = z.string().parse(state.fetchCalls[index].options?.body)
  return requestSchema.parse(JSON.parse(body))
}

describe(handleChatMessage, () => {
  beforeEach(() => {
    vi.restoreAllMocks()
    resetState()
  })

  it('ignores payloads without a subscription/event', async () => {
    await handleChatMessage({ payload: {} })
    expect(state.emitCalls).toHaveLength(0)
  })

  it('ignores shared-chat messages (non-null source_message_id)', async () => {
    await handleChatMessage(makeMessage({ sourceMessageId: 'other-chan' }))
    expect(state.emitCalls).toHaveLength(0)
  })

  it('emits the chat message over the socket when connected', async () => {
    await handleChatMessage(makeMessage({ text: 'hi there' }))
    expect(state.emitCalls).toHaveLength(1)
    expect(state.emitCalls[0]).toMatchObject({
      broadcasterLogin: 'streamer',
      chatterLogin: 'viewer',
      text: 'hi there',
    })
  })

  it('strips the leading @mention from a reply that contains a command', async () => {
    await handleChatMessage({
      ...makeMessage({ text: '@streamer !mmr' }),
    })
    expect(state.emitCalls[0].text).toBe('!mmr')
  })

  it('uses the reply parent message id as the message id when present', async () => {
    await handleChatMessage(makeMessage({ reply: { parent_message_id: 'parent-99' } }))
    expect(state.emitCalls[0].opts.messageId).toBe('parent-99')
    expect(state.emitCalls[0].opts.commandMessageId).toBe('msg-1')
  })

  it('distinguishes commands in one thread and suppresses a replay', async () => {
    const receive = async (messageId: string) => {
      await handleChatMessage(
        makeMessage({ messageId, reply: { parent_message_id: 'parent-1' }, text: '!today' })
      )
    }
    await receive('cmd-1')
    await receive('cmd-2')
    await receive('cmd-1')
    await Promise.all(
      state.emitCalls.map(async ({ opts }) => {
        await sendSocketChat(
          { ...threadedReply, reply_parent_message_id: opts.messageId },
          opts.commandMessageId
        )
      })
    )
    expect(state.fetchCalls).toHaveLength(2)
    expect(requestAt(0)).toStrictEqual(threadedReply)
    expect(requestAt(1)).toStrictEqual(threadedReply)
  })

  it('derives mod/broadcaster/subscriber flags from badges', async () => {
    await handleChatMessage(
      makeMessage({
        badges: [{ set_id: 'moderator' }, { set_id: 'subscriber' }],
        channelId: 'chan-1',
        chatterId: 'chan-1',
      })
    )
    expect(state.emitCalls[0].opts.userInfo).toStrictEqual({
      isBroadcaster: true,
      isMod: true,
      isSubscriber: true,
      userId: 'chan-1',
    })
  })

  it('does not emit and does not message when the bot is banned (offline)', async () => {
    state.hasSocket = false
    state.isBanned = true
    await handleChatMessage(makeMessage({ text: '!ping' }))
    expect(state.emitCalls).toHaveLength(0)
    expect(state.fetchCalls).toHaveLength(0)
    expect(state.logInfo[0].meta).toStrictEqual({ reason: 'bot_banned' })
  })

  it('replies to !ping over the API when offline and not banned', async () => {
    state.hasSocket = false
    state.isBanned = false
    await handleChatMessage(makeMessage({ text: '!ping' }))
    expect(state.fetchCalls).toHaveLength(1)
    expect(state.fetchCalls[0].url).toBe('https://api.twitch.tv/helix/chat/messages')
  })

  it('reports an offline !ping rejection without logging the reply or Twitch detail', async () => {
    state.hasSocket = false
    vi.spyOn(state, 'fetchImpl').mockResolvedValue({
      json: async () =>
        await Promise.resolve({
          data: [
            {
              drop_reason: { code: 'msg_rejected', message: 'private Twitch detail' },
              is_sent: false,
              message_id: '',
            },
          ],
        }),
      ok: true,
    })
    await handleChatMessage(makeMessage({ text: '!ping' }))

    expect(requestAt(0)).toMatchObject({
      message: 'Servers are rebooting...Try again soon PauseChamp',
      reply_parent_message_id: 'msg-1',
    })
    expect(state.logWarn).toHaveLength(1)
    expect(state.logWarn[0].meta).toMatchObject({
      attempts: 1,
      http_status: 200,
      reason: 'msg_rejected',
      threaded: true,
    })
    expect(JSON.stringify(state.logWarn)).not.toMatch(
      /private Twitch detail|Servers are rebooting/u
    )
  })
})

describe(sendSocketChat, () => {
  beforeEach(() => {
    vi.restoreAllMocks()
    resetState()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  const blocked = {
    ok: true,
    rawBody: JSON.stringify({
      data: [
        {
          drop_reason: { code: 'followers_only_mode', message: 'private reply text' },
          is_sent: false,
          message_id: '',
        },
      ],
    }),
  }

  it('orders totals after a slow retry without holding another command', async () => {
    const started = Promise.withResolvers<true>()
    const finish = Promise.withResolvers<typeof sent>()
    vi.spyOn(state, 'fetchImpl')
      .mockResolvedValueOnce(duplicate)
      .mockImplementationOnce(async () => {
        started.resolve(true)
        return await finish.promise
      })
      .mockResolvedValue(sent)

    const first = sendSocketChat({ ...threadedReply, message: 'Lina 1W' }, 'today-1')
    const summary = { broadcaster_id: 'b1', message: 'Pudge 1L · 1W 1L (2 games)', sender_id: 's1' }
    const totals = sendSocketChat(summary, 'today-1', 1)
    await started.promise
    await sendSocketChat({ ...threadedReply, message: 'Pong' }, 'ping-2')
    expect(state.fetchCalls.map((_, index) => requestAt(index).message)).toStrictEqual([
      'Lina 1W',
      'Lina 1W \u034F',
      'Pong',
    ])
    finish.resolve(sent)
    await Promise.all([first, totals])
    expect(requestAt(3)).toStrictEqual(summary)
    await sendSocketChat(summary, 'today-1', 1)
    expect(state.fetchCalls).toHaveLength(4)
    await sendSocketChat(summary, 'today-2', 1)
    expect(state.fetchCalls).toHaveLength(5)
    expect(requestAt(4)).toStrictEqual(summary)
  })

  it('delivers repeated lines in order and skips only replays at the same position', async () => {
    const a = { broadcaster_id: 'b1', message: 'Lina: go mid', sender_id: 's1' }
    const b = { ...a, message: 'Pudge: on my way' }
    const batch = 'batch:translation-1'
    await Promise.all([
      sendSocketChat(a, batch, 0),
      sendSocketChat(b, batch, 1),
      sendSocketChat(a, batch, 2),
      sendSocketChat(a, batch, 2),
    ])
    expect(state.logInfo[0].meta).toStrictEqual({ reason: 'reply_in_flight' })
    await sendSocketChat(a, batch, 2)
    expect(state.logInfo[1].meta).toStrictEqual({ reason: 'reply_already_sent' })
    expect(state.fetchCalls).toHaveLength(3)
    expect([requestAt(0), requestAt(1), requestAt(2)]).toStrictEqual([a, b, a])
  })

  it('does not turn an overlapping replay into a new POST after a 429', async () => {
    vi.spyOn(state, 'fetchImpl')
      .mockResolvedValueOnce({ ok: false, status: 429 })
      .mockResolvedValueOnce(sent)
    await Promise.all([
      sendSocketChat(threadedReply, 'today-1'),
      sendSocketChat(threadedReply, 'today-1'),
    ])
    expect(state.fetchCalls).toHaveLength(1)
    expect(state.logWarn[0].meta).toMatchObject({ reason: 'rate_limited' })
    expect(disableCommand).not.toHaveBeenCalled()
    await sendSocketChat(threadedReply, 'today-1')
    expect(state.fetchCalls).toHaveLength(2)
    expect(requestAt(1)).toStrictEqual(threadedReply)
  })

  it('checks replays on arrival before a slow continuation outlasts the window', async () => {
    vi.useFakeTimers({ toFake: ['Date'] })
    vi.setSystemTime(0)
    const started = Promise.withResolvers<true>()
    const finish = Promise.withResolvers<typeof sent>()
    vi.spyOn(state, 'fetchImpl')
      .mockResolvedValueOnce(sent)
      .mockImplementationOnce(async () => {
        started.resolve(true)
        return await finish.promise
      })
      .mockResolvedValueOnce(sent)
    await sendSocketChat(threadedReply, 'today-1', 0)
    const summary = { broadcaster_id: 'b1', message: 'Totals', sender_id: 's1' }
    const totals = sendSocketChat(summary, 'today-1', 1)
    await started.promise
    vi.setSystemTime(1000)
    const replay = sendSocketChat(threadedReply, 'today-1', 0)
    vi.setSystemTime(6000)
    finish.resolve(sent)
    await Promise.all([totals, replay])
    expect(state.fetchCalls).toHaveLength(2)
    expect(requestAt(1)).toStrictEqual(summary)
    await sendSocketChat(threadedReply, 'today-1', 0)
    expect(state.fetchCalls).toHaveLength(3)
  })

  it('clears suppression on failure and confirms a later successful disable', async () => {
    vi.spyOn(state, 'fetchImpl').mockResolvedValue(blocked)
    disableCommand.mockRejectedValueOnce(new Error('private write failure'))
    await sendSocketChat(threadedReply)
    expect([disableUserCache.size, state.logInfo.length, state.logError[0].message]).toStrictEqual([
      0,
      0,
      expect.stringContaining('Could not confirm chat disable'),
    ])
    expect(disableCommand).toHaveBeenCalledWith(
      'user-1',
      'CHAT_PERMISSION_DENIED',
      expect.objectContaining({ drop_reason: 'followers_only_mode' }),
      { throwOnError: true }
    )
    expect(JSON.stringify(disableCommand.mock.calls)).not.toContain('private')

    await sendSocketChat(threadedReply)
    await sendSocketChat(threadedReply)
    expect([
      disableCommand.mock.calls.length,
      state.fetchCalls.length,
      disableUserCache.size,
    ]).toStrictEqual([2, 2, 1])
    expect(state.logInfo[0].message).toBe('Disabled chat after blocking rejection')
  })

  it('does not clear a newer reservation when an older write fails', async () => {
    const replacement = {
      dropReason: 'followers_only_mode',
      providerAccountId: 'b1',
      timestamp: Date.now(),
    }
    vi.spyOn(state, 'fetchImpl').mockResolvedValue(blocked)
    disableCommand.mockImplementationOnce(async () => {
      disableUserCache.set('user-1:followers_only_mode', replacement)
      await Promise.reject(new Error('write failed'))
    })
    await sendSocketChat(threadedReply)
    expect(disableUserCache.get('user-1:followers_only_mode')).toBe(replacement)
  })

  it('releases a queued continuation when a disable write stalls', async () => {
    vi.useFakeTimers()
    const started = Promise.withResolvers<true>()
    const write = Promise.withResolvers<true>()
    disableCommand.mockImplementationOnce(async () => {
      started.resolve(true)
      await write.promise
    })
    vi.spyOn(state, 'fetchImpl').mockResolvedValueOnce(blocked).mockResolvedValueOnce(sent)
    const first = sendSocketChat(threadedReply, 'today-1')
    const summary = { broadcaster_id: 'b1', message: 'Totals', sender_id: 's1' }
    const next = sendSocketChat(summary, 'today-1', 1)
    await started.promise
    expect([state.fetchCalls.length, disableUserCache.size]).toStrictEqual([1, 1])

    await vi.advanceTimersByTimeAsync(15_000)
    await Promise.all([first, next])
    expect([disableUserCache.size, state.fetchCalls.length, requestAt(1)]).toStrictEqual([
      0,
      2,
      summary,
    ])
    write.resolve(true)
    await vi.advanceTimersByTimeAsync(0)
    expect(state.logInfo).toHaveLength(0)
    expect(state.logError[0].message).toContain('Could not confirm chat disable')
  })
})

describe(sendTwitchChatMessage, () => {
  beforeEach(() => {
    vi.restoreAllMocks()
    resetState()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('drops the message when the broadcaster is being disabled', async () => {
    disableUserCache.set('user-1:b1', {
      dropReason: 'manual',
      providerAccountId: 'b1',
      timestamp: Date.now(),
    })
    const res = await sendTwitchChatMessage({
      broadcaster_id: 'b1',
      message: 'disabled-case',
      sender_id: 's1',
    })
    expect(res.data[0].is_sent).toBeFalsy()
    expect(res.data[0].drop_reason?.code).toBe('user_being_disabled')
    expect(state.fetchCalls).toHaveLength(0)
  })

  it('drops a duplicate message sent within the dedupe window', async () => {
    const params = {
      broadcaster_id: 'b-dupe',
      message: 'dupe-case',
      reply_parent_message_id: 'same-command',
      sender_id: 's1',
    }
    await sendTwitchChatMessage(params)
    const res = await sendTwitchChatMessage(params)
    expect(res.data[0].drop_reason?.code).toBe('duplicate_message')
    expect(state.fetchCalls).toHaveLength(1)
  })

  it('dedupes during a slow retry and for five seconds after delivery', async () => {
    vi.useFakeTimers({ toFake: ['Date'] })
    vi.setSystemTime(0)
    const started = Promise.withResolvers<true>()
    const finish = Promise.withResolvers<typeof sent>()
    vi.spyOn(state, 'fetchImpl')
      .mockResolvedValueOnce(duplicate)
      .mockImplementationOnce(async () => {
        started.resolve(true)
        return await finish.promise
      })
      .mockResolvedValueOnce(sent)
    const prefix = 'x'.repeat(510)
    const first = sendTwitchChatMessage({ ...threadedReply, message: `${prefix}one` })
    await started.promise
    vi.setSystemTime(6000)
    const sameVisibleReply = { ...threadedReply, message: `${prefix}two` }
    const overlap = await sendTwitchChatMessage(sameVisibleReply)
    finish.resolve(sent)
    const firstResult = await first
    expect([firstResult.data[0].is_sent, overlap.data[0].drop_reason?.code]).toStrictEqual([
      true,
      'duplicate_message',
    ])
    expect(state.fetchCalls.map((_, index) => requestAt(index))).toStrictEqual([
      { ...threadedReply, message: `${'x'.repeat(499)}…` },
      { ...threadedReply, message: `${'x'.repeat(497)}… \u034F` },
    ])
    expect(state.logInfo.map(({ meta }) => meta)).toStrictEqual([
      { reason: 'reply_in_flight' },
      {
        attempts: 2,
        http_status: 200,
        input_length: 513,
        message_length: 500,
        stage: 'response',
        threaded: true,
      },
    ])

    vi.setSystemTime(10_999)
    const recent = await sendTwitchChatMessage(sameVisibleReply)
    expect(recent.data[0].drop_reason?.code).toBe('duplicate_message')
    vi.setSystemTime(11_000)
    const fresh = await sendTwitchChatMessage(sameVisibleReply)
    expect([fresh.data[0].is_sent, state.fetchCalls.length]).toStrictEqual([true, 3])
  })

  it('stops before retry if the channel was disabled during the first POST', async () => {
    state.fetchImpl = async () => {
      disableUserCache.set('user:b1', {
        dropReason: 'manual',
        providerAccountId: 'b1',
        timestamp: Date.now(),
      })
      return await Promise.resolve(duplicate)
    }

    const res = await sendTwitchChatMessage(threadedReply)
    expect(res.data[0].drop_reason?.code).toBe('user_being_disabled')
    expect(state.fetchCalls).toHaveLength(1)
    expect(state.logInfo[0].meta).toStrictEqual({ attempts: 1, reason: 'user_being_disabled' })
  })

  it('stops before the first POST if disabled while waiting for headers', async () => {
    const gate = Promise.withResolvers<true>()
    state.headerWait = gate.promise
    const pending = sendTwitchChatMessage(threadedReply)
    disableUserCache.set('user:b1', {
      dropReason: 'manual',
      providerAccountId: 'b1',
      timestamp: Date.now(),
    })
    gate.resolve(true)
    const settled = await pending
    expect(settled.data[0].drop_reason?.code).toBe('user_being_disabled')
    expect(state.fetchCalls).toHaveLength(0)
  })

  it('releases a stalled header lookup and never posts its late result', async () => {
    vi.useFakeTimers()
    const gate = Promise.withResolvers<true>()
    state.headerWait = gate.promise
    const pending = sendTwitchChatMessage(threadedReply)
    await vi.advanceTimersByTimeAsync(15_000)
    const settled = await pending
    expect(settled.data[0].drop_reason?.code).toBe('send_error')
    gate.resolve(true)
    await vi.advanceTimersByTimeAsync(0)
    expect(state.fetchCalls).toHaveLength(0)
    const retryResult = await sendTwitchChatMessage(threadedReply)
    expect(retryResult.data[0].is_sent).toBeTruthy()
    expect(state.fetchCalls).toHaveLength(1)
  })

  it('aborts a stalled POST and ignores a late duplicate response', async () => {
    vi.useFakeTimers()
    const started = Promise.withResolvers<true>()
    const late = Promise.withResolvers<typeof duplicate>()
    vi.spyOn(state, 'fetchImpl')
      .mockImplementationOnce(async () => {
        started.resolve(true)
        return await late.promise
      })
      .mockResolvedValueOnce(sent)
    const pending = sendTwitchChatMessage(threadedReply)
    await started.promise
    await vi.advanceTimersByTimeAsync(15_000)
    const settled = await pending
    expect(settled.data[0].drop_reason?.code).toBe('send_error')
    expect(state.fetchCalls[0].options?.signal?.aborted).toBeTruthy()
    const retryResult = await sendTwitchChatMessage(threadedReply)
    expect(retryResult.data[0].is_sent).toBeTruthy()
    late.resolve(duplicate)
    await vi.advanceTimersByTimeAsync(0)
    expect(state.fetchCalls).toHaveLength(2)
  })

  it('sends identical unthreaded messages when no source command can be identified', async () => {
    const params = { broadcaster_id: 'b-unthreaded', message: 'same text', sender_id: 's1' }

    await sendTwitchChatMessage(params)
    const res = await sendTwitchChatMessage(params)

    expect(res.data[0].is_sent).toBeTruthy()
    expect(state.fetchCalls).toHaveLength(2)
  })

  it('treats a null reply parent message id as an unthreaded message', async () => {
    const res = await sendTwitchChatMessage({
      broadcaster_id: 'b-null-reply',
      message: 'null reply case',
      reply_parent_message_id: null,
      sender_id: 's1',
    })

    expect(res.data[0].is_sent).toBeTruthy()
    expect(state.fetchCalls[0].options?.body).toBe(
      '{"broadcaster_id":"b-null-reply","message":"null reply case","sender_id":"s1"}'
    )
  })

  it('sends identical replies to different chat messages', async () => {
    const base = { broadcaster_id: 'b-replies', message: 'Game was not found', sender_id: 's1' }

    await sendTwitchChatMessage({ ...base, reply_parent_message_id: 'message-1' })
    const res = await sendTwitchChatMessage({ ...base, reply_parent_message_id: 'message-2' })

    expect(res.data[0].is_sent).toBeTruthy()
    expect(state.fetchCalls).toHaveLength(2)
  })

  it('keeps distinct hero links for the same parent even when the descriptions match', async () => {
    const prefix = 'x'.repeat(520)
    await sendTwitchChatMessage({ ...threadedReply, message: `${prefix} · dota2.com/hero/lina` })
    await sendTwitchChatMessage({ ...threadedReply, message: `${prefix} · dota2.com/hero/bane` })
    expect(state.fetchCalls).toHaveLength(2)
    expect(requestAt(0).message).toBe('… · dota2.com/hero/lina'.padStart(500, 'x'))
    expect(requestAt(1).message).toBe('… · dota2.com/hero/bane'.padStart(500, 'x'))
  })

  it('retains the last hero URL when a previous URL precedes a long description', async () => {
    const prefix = `See a.co · ${'x'.repeat(500)}`
    const link = ' · dota2.com/hero/lina'
    vi.spyOn(state, 'fetchImpl').mockResolvedValueOnce(duplicate).mockResolvedValueOnce(sent)
    await sendTwitchChatMessage({ ...threadedReply, message: prefix + link })
    expect(requestAt(0).message).toBe(`${prefix.slice(0, 499 - link.length)}…${link}`)
    expect(requestAt(1).message).toBe(`${prefix.slice(0, 497 - link.length)}…${link} \u034F`)
  })

  it('keeps answer text that ends in a command but is not a suggestion', async () => {
    const answer = `Damage · ${'x'.repeat(500)} !hero`
    await sendTwitchChatMessage({ ...threadedReply, message: answer })
    expect(requestAt(0).message).toBe(`${answer.slice(0, 499)}…`)
  })

  it('backs up before a split emoji on both the original POST and the retry', async () => {
    const prefix = 'x'.repeat(496)
    vi.spyOn(state, 'fetchImpl').mockResolvedValueOnce(duplicate).mockResolvedValueOnce(sent)
    await sendTwitchChatMessage({ ...threadedReply, message: `${prefix}😀😀a` })
    expect(requestAt(0).message).toBe(`${prefix}😀…`)
    expect(requestAt(1).message).toBe(`${prefix}… \u034F`)
    expect(requestAt(1).message).toHaveLength(499)
  })

  const heroLink = ' · dota2.com/hero/invoker'
  const linkWithSuggestion = `${heroLink} · Also try !hero`
  const cosmeticsLink = ' → https://example.com/items/123'
  const plainLink = ' dotabod.com/dashboard/features'
  const exactFitLink = ' · example.com/'.padEnd(497, 'x')
  const longLinkPrefix = 'x · example.com/'.padEnd(496, 'x')

  it.each([
    {
      expected: 'Same command response',
      kind: 'short reply',
      message: 'Same command response',
    },
    {
      expected: `${'x'.repeat(496)}…`,
      kind: 'reply with an emoji spanning the retry cutoff',
      message: `${'x'.repeat(496)}😀ab`,
    },
    {
      expected: `${longLinkPrefix}…`,
      kind: 'reply with an emoji at the cutoff inside an oversized link',
      message: `${longLinkPrefix}😀a`,
    },
    {
      expected: `…${exactFitLink}`,
      kind: 'link that fits exactly beside the ellipsis',
      message: `abc${exactFitLink}`,
    },
    {
      expected: `…${heroLink}`.padStart(498, 'x'),
      kind: '500-character hero reply',
      message: heroLink.padStart(500, 'x'),
    },
    {
      expected: `…${linkWithSuggestion}`.padStart(498, 'x'),
      kind: 'oversized reply with a link and suggestion',
      message: linkWithSuggestion.padStart(600, 'x'),
    },
    {
      expected: `…${cosmeticsLink}`.padStart(498, 'x'),
      kind: 'cosmetics reply with an arrow link',
      message: cosmeticsLink.padStart(600, 'x'),
    },
    {
      expected: `…${plainLink}`.padStart(498, 'x'),
      kind: 'translated reply ending in a bare URL',
      message: plainLink.padStart(600, 'x'),
    },
  ])('retries a duplicate $kind with an invisible marker', async ({ expected, message }) => {
    vi.spyOn(state, 'fetchImpl').mockResolvedValueOnce(duplicate).mockResolvedValueOnce(sent)
    const res = await sendTwitchChatMessage({ ...threadedReply, message })

    expect(res.data[0]).toStrictEqual({ is_sent: true, message_id: 'retry-id' })
    expect(state.fetchCalls).toHaveLength(2)
    const retry = requestAt(1)
    expect(retry).toStrictEqual({ ...threadedReply, message: `${expected} \u034F` })
    expect(retry.message).toHaveLength(expected.length + 2)
  })

  it('returns the API response on success', async () => {
    state.fetchImpl = async () =>
      await Promise.resolve({
        json: async () =>
          await Promise.resolve({ data: [{ is_sent: true, message_id: 'real-id' }] }),
        ok: true,
      })
    const res = await sendTwitchChatMessage({
      broadcaster_id: 'b-ok',
      message: 'success-case',
      sender_id: 's1',
    })
    expect(res.data[0]).toStrictEqual({ is_sent: true, message_id: 'real-id' })
  })

  it.each([undefined, ' ', 42])('does not cache success with message_id %s', async (id) => {
    const rawBody = JSON.stringify({ data: [{ is_sent: true, message_id: id }] })
    vi.spyOn(state, 'fetchImpl')
      .mockResolvedValueOnce({ ok: true, rawBody })
      .mockResolvedValueOnce(sent)
    const malformed = await sendTwitchChatMessage(threadedReply)
    expect(malformed.data[0].drop_reason?.code).toBe('invalid_response')
    const retryResult = await sendTwitchChatMessage(threadedReply)
    expect(retryResult.data[0].is_sent).toBeTruthy()
    expect(state.fetchCalls).toHaveLength(2)
  })

  it('fits long replies within Twitch limits while preserving a trailing link', async () => {
    const link = ' · dota2.com/hero/invoker · Also try !hero'
    await sendTwitchChatMessage({
      broadcaster_id: 'b-long',
      message: `Invoker innate: ${'x'.repeat(600)}${link}`,
      sender_id: 's1',
    })

    const request = requestAt(0)
    expect(request.message).toHaveLength(500)
    expect(request.message).toContain('…')
    expect(request.message.endsWith(link)).toBeTruthy()
  })

  it('flags rate limiting on a 429 response', async () => {
    state.fetchImpl = async () =>
      await Promise.resolve({
        ok: false,
        status: 429,
        statusText: 'Too Many Requests',
        text: async () => await Promise.resolve(''),
      })
    const res = await sendTwitchChatMessage({
      broadcaster_id: 'b-429',
      message: 'rate-case',
      sender_id: 's1',
    })
    expect(res.data[0].drop_reason?.code).toBe('rate_limited')
    expect(state.fetchCalls).toHaveLength(1)
  })

  it.each([
    {
      code: 'msg_duplicate',
      reply: duplicate,
      status: 200,
    },
    {
      code: 'rate_limited',
      reply: { ok: false, rawBody: 'private HTTP detail', status: 429 },
      status: 429,
    },
    {
      code: 'invalid_response',
      reply: { ok: true, rawBody: '{"data":[]}' },
      status: 200,
    },
  ])('releases the reply after a failed retry ($code)', async ({ code, reply, status }) => {
    vi.spyOn(state, 'fetchImpl')
      .mockResolvedValueOnce(duplicate)
      .mockResolvedValueOnce(reply)
      .mockResolvedValueOnce(sent)

    const res = await sendTwitchChatMessage(threadedReply)
    expect(res.data[0].drop_reason?.code).toBe(code)
    expect([state.fetchCalls.length, state.logWarn.length]).toStrictEqual([2, 1])
    expect(state.logWarn[0].meta).toMatchObject({
      attempts: 2,
      http_status: status,
      reason: code,
      stage: 'response',
    })
    expect(JSON.stringify(state.logWarn)).not.toContain('private')

    // No automatic third attempt. A fresh caller can recover immediately.
    const recovered = await sendTwitchChatMessage(threadedReply)
    expect([recovered.data[0].is_sent, requestAt(2)]).toStrictEqual([true, threadedReply])
  })

  it('reports malformed retry JSON without logging response content', async () => {
    vi.spyOn(state, 'fetchImpl')
      .mockResolvedValueOnce(duplicate)
      .mockResolvedValueOnce({ ok: true, rawBody: 'private invalid JSON' })
    const res = await sendTwitchChatMessage(threadedReply)

    expect(res.data[0].drop_reason?.code).toBe('send_error')
    expect(state.fetchCalls).toHaveLength(2)
    expect(state.logError[0].meta).toMatchObject({
      attempts: 2,
      http_status: 200,
      stage: 'response',
    })
    expect(JSON.stringify(state.logError)).not.toContain('private')
  })

  it('allows a fresh send after request preparation fails before any POST', async () => {
    state.headerError = new Error('private failure detail')
    const failed = await sendTwitchChatMessage(threadedReply)
    expect(failed.data[0].drop_reason?.code).toBe('send_error')
    expect(state.fetchCalls).toHaveLength(0)
    expect(state.logError[0].meta).toMatchObject({ attempts: 0, stage: 'headers' })
    expect(JSON.stringify(state.logError)).not.toContain('private')

    state.headerError = null
    const recovered = await sendTwitchChatMessage(threadedReply)
    expect([recovered.data[0].is_sent, requestAt(0)]).toStrictEqual([true, threadedReply])
  })

  it('includes the error body for a non-429 failure', async () => {
    state.fetchImpl = async () =>
      await Promise.resolve({
        ok: false,
        status: 400,
        statusText: 'Bad Request',
        text: async () => await Promise.resolve('invalid sender'),
      })
    const res = await sendTwitchChatMessage({
      broadcaster_id: 'b-400',
      message: 'badreq-case',
      sender_id: 's1',
    })
    expect(res.data[0].drop_reason?.code).toBe('send_error')
    expect(res.data[0].drop_reason?.message).toContain('invalid sender')
    expect(state.logWarn[0].meta).toMatchObject({ http_status: 400, reason: 'send_error' })
    expect(JSON.stringify(state.logWarn)).not.toContain('invalid sender')
  })

  it('handles a thrown fetch error and logs it', async () => {
    state.fetchThrows = new Error('network down')
    const res = await sendTwitchChatMessage({
      broadcaster_id: 'b-throw',
      message: 'throw-case',
      sender_id: 's1',
    })
    expect(res.data[0].drop_reason?.code).toBe('send_error')
    expect(res.data[0].drop_reason?.message).toBe('network down')
    expect(state.logError).toHaveLength(1)
    expect(state.logError[0].meta).toMatchObject({ attempts: 1, stage: 'request' })
    expect(JSON.stringify(state.logError)).not.toContain('network down')
  })
})
