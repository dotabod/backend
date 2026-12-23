import type { TargetLanguageCode } from 'deepl-node'
import { describe, expect, it, vi } from 'vitest'

import { mergeChatLines, translateChatMessage } from '../translate-chat-message.js'

type TranslateText = Parameters<typeof translateChatMessage>[2]

const createTranslator = (text: string) => vi.fn<TranslateText>().mockResolvedValue({ text })

const translate = async (
  message: string,
  translateText: TranslateText,
  target: TargetLanguageCode = 'en-US'
): Promise<string | null> =>
  await translateChatMessage({ heroNames: [], message, recentMessages: [] }, target, translateText)

describe(translateChatMessage, () => {
  it.each(['го', '中', '开雾', 'no tiene bkb', 'voy a rosh', 'ok vamos mid', 'was machst du'])(
    'sends short foreign message %s',
    async (message) => {
      await expect(translate(message, createTranslator('translated'))).resolves.toBe('translated')
    }
  )

  it.each(['gg wp', 'bkb pls', 'report pudge', 'sf no bkb', 'we need wards', 'why no tp', '???'])(
    'skips %s without calling DeepL',
    async (message) => {
      const translateText = createTranslator('translated')
      await expect(translate(message, translateText)).resolves.toBeNull()
      expect(translateText).not.toHaveBeenCalled()
    }
  )

  it.each<[TargetLanguageCode, string]>([
    ['ru', 'у него нет бкб'],
    ['zh', '他没有BKB'],
    ['ja', 'ない'],
    ['ko', '없어'],
    ['el', 'δεν έχει'],
  ])('keeps translations into %s', async (target, translated) => {
    await expect(translate('no tiene bkb', createTranslator(translated), target)).resolves.toBe(
      translated
    )
  })

  it('drops a translation that only changes case and punctuation', async () => {
    await expect(
      translate('bitte wards kaufen', createTranslator('Bitte, Wards kaufen!'))
    ).resolves.toBeNull()
  })

  it.each<[string, TargetLanguageCode]>([
    ['ахахаха', 'en-US'],
    ['xdd', 'ru'],
    ['-gold 1000', 'ru'],
    ['у них нет бкб', 'ru'],
    ['zachem ruinit', 'ru'],
    ['他没有bkb', 'zh'],
  ])('does not pay to translate %s into %s', async (message, target) => {
    const translateText = createTranslator('translated')
    await expect(translate(message, translateText, target)).resolves.toBeNull()
    expect(translateText).not.toHaveBeenCalled()
  })

  it('translates English for a streamer who reads another language', async () => {
    const translateText = createTranslator('нам нужны варды')
    await expect(translate('we need wards', translateText, 'ru')).resolves.toBe('нам нужны варды')
    const [[text, sourceLanguage, targetLanguage]] = translateText.mock.calls
    expect([text, sourceLanguage, targetLanguage]).toStrictEqual(['we need wards', 'en', 'ru'])
  })

  it('sends expanded slang, the source language, heroes and earlier chat', async () => {
    const translateText = createTranslator('The courier died')
    const request = {
      heroNames: ['Pudge', 'Lina'],
      message: 'кура сдохла',
      recentMessages: ['где кура?', 'gg'],
    }
    await translateChatMessage(request, 'en-US', translateText)
    expect(translateText).toHaveBeenCalledOnce()
    const [[text, sourceLanguage, targetLanguage, { context }]] = translateText.mock.calls
    expect([text, sourceLanguage, targetLanguage]).toStrictEqual(['курьер сдохла', 'ru', 'en-US'])
    expect(context).toMatch(
      /^Dota 2 match chat\..*\nHeroes in this match: Pudge, Lina\.\nгде кура\?\ngg$/u
    )
  })
})

describe(mergeChatLines, () => {
  it('joins each speaker, with earlier chat and earlier speakers as context', () => {
    const lines = [
      { playerId: 1, text: 'приду' },
      { playerId: 2, text: 'где' },
      { playerId: 1, text: 'в бот' },
    ]
    expect(mergeChatLines(lines, ['a', 'b', 'c', 'd', 'e', 'f'])).toStrictEqual([
      { message: 'приду в бот', playerId: 1, recentMessages: ['b', 'c', 'd', 'e', 'f'] },
      { message: 'где', playerId: 2, recentMessages: ['c', 'd', 'e', 'f', 'приду в бот'] },
    ])
  })
})
