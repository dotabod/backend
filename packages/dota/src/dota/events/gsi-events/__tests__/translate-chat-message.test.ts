import type { TargetLanguageCode } from 'deepl-node'
import { describe, expect, it, vi } from 'vitest'

import { translateChatMessage } from '../translate-chat-message.js'

type TranslateText = Parameters<typeof translateChatMessage>[2]

const createTranslator = (text: string) => vi.fn<TranslateText>().mockResolvedValue({ text })

const translate = async (
  message: string,
  translateText: TranslateText,
  target: TargetLanguageCode = 'en-US'
): Promise<string | null> =>
  await translateChatMessage({ message, recentMessages: [] }, target, translateText)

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
    await expect(translate('го рош', createTranslator('Го, рош!'), 'ru')).resolves.toBeNull()
  })

  it('sends expanded slang, the source language and earlier chat as context', async () => {
    const translateText = createTranslator('The courier died')
    const request = { message: 'кура сдохла', recentMessages: ['где кура?', 'gg'] }
    await translateChatMessage(request, 'en-US', translateText)
    expect(translateText).toHaveBeenCalledOnce()
    const [text, sourceLanguage, targetLanguage, { context }] = translateText.mock.calls[0]
    expect([text, sourceLanguage, targetLanguage]).toStrictEqual(['курьер сдохла', 'ru', 'en-US'])
    expect(context).toMatch(/^Dota 2 match chat\..*\nгде кура\?\ngg$/u)
  })
})
