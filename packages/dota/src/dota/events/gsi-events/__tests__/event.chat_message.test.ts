import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const moderateText = vi.fn(async (text: string) => await Promise.resolve(text))
const translateText = vi.fn(async () => await Promise.resolve({ text: 'push mid' }))
const resolveRoster = vi.fn(async () => await Promise.resolve({ players: [] }))
const sayChatReplies = vi.fn()
const emit = vi.fn()
const options = { autoTranslate: false, translateOnOverlay: false, translationLanguage: 'en' }

vi.doMock('@dotabod/profanity-filter', () => ({ moderateText }))
vi.doMock('@dotabod/shared-utils', () => ({ logger: { error: vi.fn() } }))
vi.doMock('deepl-node', () => ({
  DeepLClient: class {
    translateText = translateText
  },
}))
vi.doMock('franc', () => ({ franc: () => 'rus' }))
vi.doMock('../../../../settings', () => ({
  DBSettings: {
    autoTranslate: 'autoTranslate',
    translateOnOverlay: 'translateOnOverlay',
    translationLanguage: 'translationLanguage',
  },
  getValueOrDefault: (key: keyof typeof options) => options[key],
}))
vi.doMock('../../../../twitch/chat-client', () => ({
  chatClient: { say: vi.fn() },
  sayChatReplies,
}))
vi.doMock('../../../../utils/index', () => ({ is8500Plus: () => false }))
vi.doMock('../../../lib/heroes', () => ({ getHeroNameOrColor: () => 'Lina' }))
vi.doMock('../../../lib/is-playing-match', () => ({ isPlayingMatch: () => true }))
vi.doMock('../../../lib/matchData', () => ({
  MatchDataService: class {
    resolveRoster = resolveRoster
  },
}))
vi.doMock('../../../server', () => ({ server: { io: { to: () => ({ emit }) } } }))
vi.doMock('../translation-message-format', () => ({
  formatTranslatedInGameChatMessages: (text: string) => [text],
  formatTranslatedSpeakerLabel: (name: string) => name,
  resolveTranslatedHeroName: () => 'Lina',
}))

type ChatHandler = (
  handler: unknown,
  event: { message: string; player_id: number }
) => Promise<void>
let handleChat: ChatHandler
vi.doMock('../../event-handler', () => ({
  default: {
    registerEvent: (_name: string, { handler }: { handler: ChatHandler }) => {
      handleChat = handler
    },
  },
}))
vi.stubEnv('DEEPL_KEY', 'test-key')
await import('../event.chat_message')
vi.unstubAllEnvs()

const send = async (playerId: number) => {
  await handleChat(
    {
      client: {
        gsi: { player: { player_slot: 1 } },
        locale: 'en',
        name: 'streamer',
        stream_online: true,
        token: 'room',
      },
    },
    { message: '  идём мид  ', player_id: playerId }
  )
}

describe('in-game chat moderation', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.clearAllMocks()
    options.autoTranslate = false
    options.translateOnOverlay = false
    options.translationLanguage = 'en'
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('skips unused local and teammate messages and unsupported translation targets', async () => {
    await send(1)
    await send(2)
    options.autoTranslate = true
    options.translationLanguage = 'th-TH'
    await send(2)

    expect(moderateText).not.toHaveBeenCalled()
    expect(resolveRoster).not.toHaveBeenCalled()
    expect(vi.getTimerCount()).toBe(0)
  })

  it('rejects moderated input before any roster lookup or translation', async () => {
    options.autoTranslate = true
    moderateText.mockResolvedValueOnce('***')
    await send(2)

    expect(moderateText).toHaveBeenCalledExactlyOnceWith('идём мид')
    expect(resolveRoster).not.toHaveBeenCalled()
    expect(vi.getTimerCount()).toBe(0)
  })

  it('moderates the translation before sending it to the selected output', async () => {
    options.translateOnOverlay = true
    await send(2)
    moderateText.mockResolvedValueOnce('***')
    await vi.advanceTimersByTimeAsync(5000)

    expect(moderateText).toHaveBeenNthCalledWith(1, 'идём мид')
    expect(translateText).toHaveBeenCalledExactlyOnceWith('идём мид', null, 'en-US')
    expect(moderateText).toHaveBeenNthCalledWith(2, 'push mid')
    expect(emit).toHaveBeenCalledExactlyOnceWith(
      'chatMessage',
      expect.objectContaining({ message: 'Lina: ***' })
    )
    expect(sayChatReplies).not.toHaveBeenCalled()
  })

  it('starts a new batch while the previous translation is in flight', async () => {
    options.autoTranslate = true
    const pending = Promise.withResolvers<{ text: string }>()
    translateText.mockReturnValueOnce(pending.promise)
    await send(1)
    await vi.advanceTimersByTimeAsync(5000)
    await send(2)
    pending.resolve({ text: 'first translation' })
    await vi.advanceTimersByTimeAsync(5000)

    expect(sayChatReplies).toHaveBeenNthCalledWith(1, 'streamer', ['Lina: first translation'])
    expect(sayChatReplies).toHaveBeenNthCalledWith(2, 'streamer', ['Lina: push mid'])
    expect(emit).not.toHaveBeenCalled()
  })
})
